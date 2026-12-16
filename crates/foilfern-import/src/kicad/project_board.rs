//! Native board import from a placed or routed KiCad project.
//! Format reference: <https://dev-docs.kicad.org/en/file-formats/sexpr-pcb/>.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::attribute::{Attribute, AttributeKey, AttributeList, AttributeType};
use foilfern_core::fileio::{FilePath, file_utils};
use foilfern_core::geometry::{Path, Vertex, ZoneRules};
use foilfern_core::library::LibraryBaseElement;
use foilfern_core::library::dev::PartList;
use foilfern_core::project::board::{
    Board, BoardDevice, BoardItem, BoardPlane, BoardPolygonData, BoardSettings, BoardZoneData,
    PlaneConnectStyle,
};
use foilfern_core::project::circuit::{ComponentAssemblyOption, NetClass};
use foilfern_core::project::{
    AssemblyVariantId, BoardId, Mutation, NetClassId, NetSignalId, Project,
};
use foilfern_core::serialization::{FromSExpression, SExpression};
use foilfern_core::types::{
    Angle, BoundedUnsignedRatio, CircuitIdentifier, ElementName, Layer, Length, Point,
    PositiveLength, Ratio, UnsignedLength, UnsignedRatio, Uuid,
};
use foilfern_core::utils::message_logger::MessageLogger;
use serde_json::Value;

use super::project_import::{ImportedSymbol, Instance, angle, invalid, point, property, read_root};
use super::types::{KiCadCustomPadAnchor, KiCadEdge, KiCadFootprint, KiCadLayer, KiCadPadShape};
use super::{Error, KiCadLibraryConverter, KiCadTypeConverter, Result};

mod copper;
mod copper_text;
mod legacy;
mod standalone;
mod surface;

pub(super) type PadNets = BTreeMap<(String, String), String>;

pub(super) struct BoardSource {
    path: FilePath,
    root: SExpression,
    codes: BTreeMap<String, String>,
    assigned_names: Vec<String>,
    rules: Value,
    pub(super) routing: super::BoardRouting,
}

impl BoardSource {
    pub fn open(path: FilePath) -> Result<Self> {
        let mut root = read_root(&path, "kicad_pcb")?;
        legacy::normalize(&mut root)?;
        let assigned_names = normalize_placeholders(&mut root)?;
        let rules_path = path.as_path().with_extension("kicad_pro");
        let rules = if rules_path.is_file() {
            let rules_path = FilePath::new(rules_path)
                .ok_or_else(|| invalid("Invalid KiCad project rules path."))?;
            serde_json::from_slice(&file_utils::read_file(&rules_path)?)
                .map_err(|error| invalid(format!("Invalid KiCad project settings: {error}")))?
        } else {
            legacy::rules(&root, &path)?
        };
        let mut codes = BTreeMap::new();
        for net in root.children_named("net") {
            codes.insert(
                net.required_child("@0")?.value()?.to_owned(),
                net.required_child("@1")?.value()?.to_owned(),
            );
        }
        Ok(Self {
            path,
            root,
            codes,
            assigned_names,
            rules,
            routing: super::BoardRouting::Reroute,
        })
    }

    fn net_name<'a>(&'a self, node: &'a SExpression) -> Result<Option<&'a str>> {
        let Some(net) = node.child("net/@0") else {
            return Ok(None);
        };
        let value = net.value()?;
        if !net.is_string() && value == "0" {
            return Ok(None);
        }
        let name = if net.is_string() {
            value
        } else {
            self.codes
                .get(value)
                .map(String::as_str)
                .ok_or_else(|| invalid(format!("Unknown KiCad net code {value}.")))?
        };
        Ok((!name.is_empty() && !name.starts_with("unconnected-(")).then_some(name))
    }

    pub fn pad_nets(&self) -> Result<PadNets> {
        let mut nets = BTreeMap::new();
        for footprint in self.root.children_named("footprint") {
            let reference = property(footprint, "Reference")
                .ok_or_else(|| invalid("KiCad footprint has no reference."))?;
            for pad in footprint.children_named("pad") {
                let number = pad.required_child("@0")?.value()?;
                if let Some(net) = self.net_name(pad)?
                    && !number.is_empty()
                {
                    let key = (reference.to_owned(), number.to_owned());
                    if let Some(previous) = nets.insert(key, net.to_owned())
                        && previous != net
                    {
                        return Err(invalid(format!(
                            "KiCad pad {reference}.{number} has multiple nets."
                        )));
                    }
                }
            }
        }
        Ok(nets)
    }

    pub fn net_classes(
        &self,
        project: &mut Project,
        log: &MessageLogger<'_>,
    ) -> Result<BTreeMap<String, NetClassId>> {
        let settings = &self.rules["net_settings"];
        let mut classes = BTreeMap::new();
        if let Some(entries) = settings["classes"].as_array() {
            for entry in entries {
                let Some(name) = entry["name"].as_str() else {
                    continue;
                };
                // KiCad's board-wide copper floor can be zero while
                // the default net class carries the actual clearance.
                let existing = if name == "Default" {
                    project
                        .circuit()
                        .net_class_by_name("default")
                        .or_else(|| project.circuit().net_class_by_name("Default"))
                } else {
                    None
                };
                let mut class = if let Some((_, class)) = existing {
                    class.clone()
                } else {
                    NetClass::new(Uuid::new_random(), ElementName::new(name)?)
                };
                class.set_default_trace_width(optional_length(entry, "track_width")?);
                class.set_default_via_drill(optional_length(entry, "via_drill")?);
                if let Some(clearance) = entry["clearance"].as_f64() {
                    class.set_min_copper_copper_clearance(unsigned(clearance)?);
                }
                let id = if let Some((id, _)) = existing {
                    project.apply(Mutation::UpdateNetClass(class))?;
                    id
                } else {
                    project.add_net_class(class)?
                };
                if classes.insert(name.to_owned(), id).is_some() {
                    return Err(invalid(format!("Duplicate KiCad net class '{name}'.")));
                }
            }
        }
        let mut by_net = BTreeMap::new();
        if let Some(patterns) = settings["netclass_patterns"].as_array() {
            for entry in patterns {
                let (Some(pattern), Some(class)) =
                    (entry["pattern"].as_str(), entry["netclass"].as_str())
                else {
                    continue;
                };
                if pattern.contains(['*', '?']) {
                    log.warning(&format!("Skipped KiCad net class wildcard '{pattern}'."));
                    continue;
                }
                if let Some(id) = classes.get(class) {
                    by_net.entry(pattern.to_owned()).or_insert(*id);
                }
            }
        }
        Ok(by_net)
    }

    pub fn import(
        &self,
        project: &mut Project,
        converter: &mut KiCadLibraryConverter<'_>,
        library: &BTreeMap<String, ImportedSymbol>,
        instances: &BTreeMap<String, Instance>,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        if !self.assigned_names.is_empty() {
            log.warning(&format!(
                "Assigned unused references to {} unannotated mechanical or board-only footprints ({}).",
                self.assigned_names.len(),
                self.assigned_names.join(", ")
            ));
        }
        let mut board = Board::new(Uuid::new_random(), ElementName::new("default")?, "default");
        let mut settings = board.settings().clone();
        settings.inner_layer_count = self
            .root
            .required_child("layers")?
            .children()
            .iter()
            .filter_map(|node| node.child("@0"))
            .filter_map(|node| node.value().ok())
            .filter(|name| name.starts_with("In") && name.ends_with(".Cu"))
            .count() as u32;
        if let Some(thickness) = self.root.child("general/thickness/@0") {
            settings.pcb_thickness = positive(f64::from_sexpression(thickness)?)?;
        }
        // Standard KiCad through-hole padstacks retain the complete land
        // on every copper layer. LibrePCB otherwise shrinks unconnected
        // inner layers to the minimum annulus around the drill.
        if settings.inner_layer_count != 0 {
            settings.design_rules.set_pad_inner_auto_annular_ring(false);
        }
        self.apply_rules(&mut settings, log)?;
        self.apply_surface_rules(&mut settings, log)?;
        board.set_settings(settings);
        let prefs = self.routing_preferences(project)?;
        if prefs != foilfern_core::project::board::RoutingPreferences::default() {
            let bytes = serde_json::to_vec(&prefs)
                .map_err(|e| invalid(format!("Cannot encode routing preferences: {e}")))?;
            let path = foilfern_core::project::board::RoutingPreferences::asset_path(&board);
            project.replace_asset(&path, Some(&bytes))?;
        }
        let board = project.add_board(board, None)?;
        self.add_outline(project, board)?;
        self.add_apertures(project, board)?;
        self.add_copper_text(project, board, log)?;
        let mut counts = BTreeMap::new();
        for node in self.root.children_named("footprint") {
            let reference = property(node, "Reference")
                .ok_or_else(|| invalid("KiCad footprint has no reference."))?;
            if let Some(part) = instances.get(reference).filter(|_| !board_only(node)) {
                let symbol = library
                    .get(&part.library_id)
                    .ok_or(Error::Logic("component source symbol missing"))?;
                self.add_footprint(
                    project,
                    converter,
                    board,
                    node,
                    part,
                    symbol,
                    &mut counts,
                    log,
                )?;
            } else {
                if !instances.is_empty() && !board_only(node) {
                    for pad in node.children_named("pad") {
                        if self.net_name(pad)?.is_some() {
                            return Err(invalid(format!(
                                "Footprint {reference} is missing from the schematic."
                            )));
                        }
                    }
                }
                let (part, symbol) =
                    self.create_board_component(project, converter, node, reference, log)?;
                self.add_footprint(
                    project,
                    converter,
                    board,
                    node,
                    &part,
                    &symbol,
                    &mut counts,
                    log,
                )?;
            }
        }
        if !counts.is_empty() {
            let summary = counts
                .into_iter()
                .map(|(n, count)| format!("User.{n} ({count})"))
                .collect::<Vec<_>>()
                .join(", ");
            log.warning(&format!(
                "Combined graphics from {summary} on the board documentation layer."
            ));
        }
        self.add_net_ties(project, board, log)?;
        self.add_zones(project, board, log)?;
        if matches!(
            self.routing,
            super::BoardRouting::Preserve | super::BoardRouting::RerouteThermal
        ) {
            self.import_copper(project, board, log)?;
        } else if ["via", "segment", "arc"]
            .iter()
            .any(|k| self.root.child(k).is_some())
        {
            log.warning("KiCad tracks and vias omitted for rerouting.");
        }
        Ok(())
    }

    fn add_net_ties(
        &self,
        project: &mut Project,
        board: BoardId,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        use foilfern_core::project::board::net_tie::NetTieGroup;
        let model = project
            .board(board)
            .ok_or(Error::Logic("missing imported board"))?;
        let mut groups = Vec::new();
        for fp in self
            .root
            .children_named("footprint")
            .filter(|n| n.child("net_tie_pad_groups").is_some())
        {
            let reference = property(fp, "Reference").ok_or(Error::Logic("missing reference"))?;
            let (component, _) = project
                .circuit()
                .component_instances()
                .iter()
                .find(|(_, c)| c.name().as_str() == CircuitIdentifier::clean(reference))
                .ok_or(Error::Logic("no net tie component"))?;
            let dev = model
                .devices()
                .get(component)
                .ok_or(Error::Logic("no net tie device"))?;
            let footprint = dev.footprint(project.library())?;
            let pads = dev.pads(project.library(), project.circuit())?;
            let mut used = BTreeSet::new();
            for raw in fp
                .required_child("net_tie_pad_groups")?
                .children()
                .iter()
                .filter(|v| !v.is_line_break())
            {
                let mut members = BTreeSet::new();
                let mut count = 0;
                for name in net_tie_names(raw.value()?)? {
                    if !used.insert(name.clone()) {
                        return Err(invalid(format!(
                            "Repeated net-tie pad '{reference}.{name}'."
                        )));
                    }
                    let native = KiCadTypeConverter::convert_circuit_identifier(&name);
                    let old = members.len();
                    members.extend(
                        pads.iter()
                            .filter(|p| {
                                p.package_pad()
                                    .is_some_and(|pkg| pkg.name().as_str() == native.as_str())
                            })
                            .map(|p| p.uuid()),
                    );
                    if old == members.len() {
                        return Err(invalid(format!(
                            "Unknown net-tie pad '{reference}.{name}'."
                        )));
                    }
                    count += 1;
                }
                if count < 2 {
                    return Err(invalid(format!(
                        "Net tie {reference} needs two different pad numbers."
                    )));
                }
                let mut group = NetTieGroup {
                    component: *component,
                    footprint: dev.lib_footprint(),
                    pads: members,
                    polygons: footprint
                        .polygons()
                        .iter()
                        .filter(|p| p.layer().is_copper())
                        .map(|p| p.uuid())
                        .collect(),
                };
                let bridges = group.bridges(project, model)?;
                group.polygons = bridges.iter().filter_map(|b| b.polygon).collect();
                if bridges.is_empty() {
                    log.warning(&format!(
                        "Net tie {reference} has no verified bridge. Its copper stays blocked."
                    ));
                }
                groups.push(group);
            }
        }
        if !groups.is_empty() {
            let data = serde_json::to_vec(&groups)
                .map_err(|e| invalid(format!("Net tie serialization failed: {e}")))?;
            project.replace_asset(&NetTieGroup::asset_path(model), Some(&data))?;
        }
        Ok(())
    }

    fn routing_preferences(
        &self,
        project: &Project,
    ) -> Result<foilfern_core::project::board::RoutingPreferences> {
        let optional = |v: &Value| v.as_f64().filter(|n| *n > 0.).map(positive).transpose();
        let connection_width =
            optional(&self.rules["board"]["design_settings"]["rules"]["min_connection"])?;
        let mut pair_gaps = BTreeMap::new();
        if let Some(classes) = self.rules["net_settings"]["classes"].as_array() {
            for c in classes {
                let Some(name) = c["name"].as_str() else {
                    continue;
                };
                let class = if name == "Default" {
                    project
                        .circuit()
                        .net_class_by_name("default")
                        .or_else(|| project.circuit().net_class_by_name(name))
                } else {
                    project.circuit().net_class_by_name(name)
                };
                if let Some((id, _)) = class
                    && let Some(gap) = optional(&c["diff_pair_gap"])?
                {
                    pair_gaps.insert(id, gap);
                }
            }
        }
        let settings = &self.rules["board"]["design_settings"];
        let min_resolved_spokes = settings["rules"]["min_resolved_spokes"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0 && settings["rule_severities"]["starved_thermal"] != "ignore");
        Ok(foilfern_core::project::board::RoutingPreferences {
            min_resolved_spokes,
            connection_width,
            pair_gaps,
        })
    }

    fn apply_rules(&self, settings: &mut BoardSettings, log: &MessageLogger<'_>) -> Result<()> {
        if self.rules.is_null() {
            log.warning(
                "No sibling KiCad project settings file. Board design rules use LibrePCB defaults.",
            );
        }
        let defaults = self.rules["net_settings"]["classes"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["name"] == "Default"));
        if let Some(defaults) = defaults {
            if let Some(width) = optional_length(defaults, "track_width")? {
                settings.design_rules.set_default_trace_width(width);
            }
            if let Some(drill) = optional_length(defaults, "via_drill")? {
                settings.design_rules.set_default_via_drill_diameter(drill);
            }
        }
        let rules = &self.rules["board"]["design_settings"]["rules"];
        let drc = &mut settings.drc_settings;
        for (key, setter) in [
            ("min_clearance", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_copper_copper_clearance as fn(&mut _, _) -> _),
            ("min_copper_edge_clearance", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_copper_board_clearance),
            ("min_hole_clearance", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_copper_npth_clearance),
            ("min_hole_to_hole", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_drill_drill_clearance),
            ("min_track_width", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_copper_width),
            ("min_through_hole_diameter", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_pth_drill_diameter),
            ("min_via_annular_width", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_pth_annular_ring),
            ("min_text_height", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_silkscreen_text_height),
            ("min_text_thickness", foilfern_core::library::org::BoardDesignRuleCheckSettings::set_min_silkscreen_width),
        ] {
            if let Some(value) = rules[key].as_f64() {
                setter(drc, unsigned(value)?);
            }
        }
        // KiCad stores a preferred drill/diameter pair. Express the
        // Default class in native annular-ring rules, so it survives
        // save/reopen without a hidden width override in the router.
        if let Some(class) = defaults
            && let Some(drill) = optional_length(class, "via_drill")?
            && let Some(size) = optional_length(class, "via_diameter")?
        {
            if size <= drill {
                log.warning("Skipped a KiCad via diameter no larger than its drill.");
            } else {
                let bore = drill.to_nm();
                let minimum = rules["min_via_diameter"]
                    .as_f64()
                    .map(unsigned)
                    .transpose()?
                    .unwrap_or_default();
                let difference = size.to_nm().max(minimum.to_nm()) - bore;
                let ring = UnsignedLength::new(Length::new(difference / 2 + difference % 2))?
                    .max(drc.min_pth_annular_ring());
                // Round down in ppm and let the minimum reproduce the
                // original diameter, rounding odd nanometers outward.
                let ppm = i128::from(ring.to_nm()) * 1_000_000 / i128::from(bore);
                let ratio = UnsignedRatio::new(Ratio::new(ppm.min(i128::from(i32::MAX)) as i32))?;
                let upper = settings
                    .design_rules
                    .via_annular_ring()
                    .max_value()
                    .max(ring);
                settings
                    .design_rules
                    .set_via_annular_ring(BoundedUnsignedRatio::new(ratio, ring, upper)?);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn add_footprint(
        &self,
        project: &mut Project,
        converter: &mut KiCadLibraryConverter<'_>,
        board: BoardId,
        node: &SExpression,
        part: &Instance,
        symbol: &ImportedSymbol,
        drawings: &mut BTreeMap<u8, usize>,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        let reference =
            property(node, "Reference").ok_or(Error::Logic("missing footprint reference"))?;
        let log = MessageLogger::child(log, reference);
        let mut footprint = KiCadFootprint::parse(node, &log)?;
        import_drawing_layers(&mut footprint, drawings);
        // An explicit one-sided mask polygon cannot inherit a margin at
        // render time. Resolve the KiCad board fallback during import.
        if footprint.solder_mask_margin == 0.0
            && let Some(v) = self.root.child("setup/pad_to_mask_clearance/@0")
        {
            let default = f64::from_sexpression(v)?;
            for pad in &mut footprint.pads {
                if pad.pad_type == super::types::KiCadPadType::ThruHole
                    && pad.solder_mask_margin == 0.0
                    && !pad.layers.contains(&KiCadLayer::AllSolderMask)
                    && (pad.layers.contains(&KiCadLayer::FrontSolderMask)
                        != pad.layers.contains(&KiCadLayer::BackSolderMask))
                {
                    pad.solder_mask_margin = default;
                }
            }
        }
        // A custom pad with an explicitly empty primitive list has just
        // its anchor. Never simplify an unrecognized nonempty list.
        for (pad, raw) in footprint.pads.iter_mut().zip(node.children_named("pad")) {
            if pad.shape == KiCadPadShape::Custom
                && raw
                    .child("primitives")
                    .is_some_and(|p| p.children().iter().all(SExpression::is_line_break))
            {
                pad.shape = match pad.custom_pad_anchor {
                    Some(KiCadCustomPadAnchor::Circle) if pad.size.width == pad.size.height => {
                        KiCadPadShape::Circle
                    }
                    Some(KiCadCustomPadAnchor::Rect) => KiCadPadShape::Rect,
                    _ => pad.shape,
                };
            }
        }
        let rotation = angle(node, "at/@2")?;
        let mirrored = footprint.layer == KiCadLayer::BackCopper;
        normalize_footprint(&mut footprint, rotation, mirrored)?;
        // LibrePCB serializes %20 as a space (PrettyDecoded) but reads
        // resources in StrictMode, which rejects the resulting URL. Preserve
        // the original property as ordinary text on the owning instance.
        let datasheet = footprint
            .properties
            .iter()
            .position(|p| {
                p.key.eq_ignore_ascii_case("datasheet")
                    && (p.value.trim().contains(' ') || p.value.contains("%20"))
            })
            .map(|i| footprint.properties.remove(i).value);
        let key = format!("KiCadProject::Footprint::{reference}");
        let package =
            converter.create_package(&self.path, &footprint, &key, &BTreeMap::new(), &log)?;
        let gates: Vec<_> = symbol.gates.iter().map(|(gate, _)| gate.clone()).collect();
        let mut device = converter.create_device(
            &self.path,
            &symbol.definition,
            &gates,
            &format!("{key}::Device"),
            &symbol.key,
            &key,
            &log,
        )?;
        if symbol.gates.is_empty() {
            standalone::map_device(project, part.id, &package, &mut device)?;
        }
        let device_uuid = device.metadata().uuid();
        let fp_id = package
            .footprints()
            .first()
            .ok_or(Error::Logic("converted footprint missing"))?
            .uuid();
        let locked = node
            .child("locked/@0")
            .is_some_and(|node| node.value() == Ok("yes"));
        let placed = BoardDevice::from_library(
            part.id,
            &device,
            &package,
            fp_id,
            point(node, "at")?,
            rotation,
            mirrored,
            locked,
            false,
            true,
        )?;
        project.add_library_package(package)?;
        project.add_library_device(device)?;
        let component = project
            .circuit()
            .component_instance(part.id)
            .ok_or(Error::Logic("component missing"))?;
        let mut properties = component.properties();
        if let Some(url) = datasheet {
            properties.attributes.push(
                Attribute::new(
                    AttributeKey::new(super::FOOTPRINT_DATASHEET)
                        .map_err(|e| invalid(e.to_string()))?,
                    AttributeType::String,
                    url,
                    None,
                )
                .map_err(|e| invalid(e.to_string()))?,
            );
        }
        let variants = if part.populate {
            project
                .circuit()
                .assembly_variants()
                .iter()
                .map(|variant| AssemblyVariantId(variant.uuid()))
                .collect()
        } else {
            BTreeSet::new()
        };
        properties
            .assembly_options
            .push(ComponentAssemblyOption::new(
                device_uuid,
                AttributeList::new(),
                variants,
                PartList::new(),
            ));
        project.apply(Mutation::UpdateComponentInstance(properties))?;
        self.check_pad_nets(project, node, &placed, reference)?;
        project.add_board_device(board, placed)?;
        Ok(())
    }

    fn check_pad_nets(
        &self,
        project: &Project,
        source: &SExpression,
        placed: &BoardDevice,
        reference: &str,
    ) -> Result<()> {
        let mut expected = BTreeMap::new();
        for pad in source.children_named("pad") {
            let number = pad.required_child("@0")?.value()?;
            let Some(net) = self.net_name(pad)? else {
                continue;
            };
            if !number.is_empty() {
                expected.insert(number, find_net(project, net)?);
            }
        }
        let pads = placed.pads(project.library(), project.circuit())?;
        let actual: BTreeMap<_, _> = pads
            .iter()
            .filter_map(|pad| Some((pad.package_pad()?.name().as_str(), pad.net()?)))
            .collect();
        if let Some(number) = expected
            .keys()
            .chain(actual.keys())
            .find(|number| expected.get(*number) != actual.get(*number))
        {
            return Err(invalid(format!(
                "Imported net assignment differs on KiCad pad {reference}.{number}."
            )));
        }
        Ok(())
    }

    fn add_outline(&self, project: &mut Project, board: BoardId) -> Result<()> {
        let mut edges = Vec::new();
        for node in self.root.children().iter().filter(|n| {
            n.child("layer/@0")
                .is_some_and(|l| l.value() == Ok("Edge.Cuts"))
        }) {
            let path = graphic_path(node)?;
            for pair in path.vertices().windows(2) {
                edges.push((pair[0].pos, pair[1].pos, pair[0].angle));
            }
        }
        let Some((first, mut end, angle)) = edges.pop() else {
            return Err(invalid("KiCad board has no Edge.Cuts outline."));
        };
        let mut vertices = vec![Vertex::new(first, angle)];
        while end != first {
            let index = edges
                .iter()
                .position(|(a, b, _)| *a == end || *b == end)
                .ok_or_else(|| invalid("KiCad Edge.Cuts does not form a closed outline."))?;
            let (a, b, angle) = edges.remove(index);
            let (next, angle) = if a == end { (b, angle) } else { (a, -angle) };
            vertices.push(Vertex::new(end, angle));
            end = next;
        }
        if !edges.is_empty() {
            return Err(invalid(
                "KiCad board with multiple Edge.Cuts contours is unsupported.",
            ));
        }
        vertices.push(Vertex::at(first));
        project.add_board_item(
            board,
            BoardItem::Polygon(BoardPolygonData::new(
                Uuid::new_random(),
                Layer::BOARD_OUTLINES,
                UnsignedLength::ZERO,
                Path::new(vertices),
                false,
                false,
                false,
            )),
        )?;
        Ok(())
    }

    /// KiCad can draw a mask or stencil aperture as board graphics
    /// instead of a zone. Neither form is an electrical copper shape.
    fn add_apertures(&self, project: &mut Project, board: BoardId) -> Result<()> {
        for node in self.root.children().iter().filter(|n| {
            matches!(
                n.name(),
                Ok("gr_poly" | "gr_rect" | "gr_circle" | "gr_line" | "gr_arc")
            )
        }) {
            let Some(layer) = aperture_layer(node) else {
                continue;
            };
            let path = graphic_path(node)?;
            let width = node
                .child("stroke/width/@0")
                .or_else(|| node.child("width/@0"))
                .map(f64::from_sexpression)
                .transpose()?
                .unwrap_or_default();
            let fill = path.is_closed()
                && node
                    .child("fill/@0")
                    .is_some_and(|v| matches!(v.value(), Ok("yes" | "solid")));
            project.add_board_item(
                board,
                BoardItem::Polygon(BoardPolygonData::new(
                    Uuid::new_random(),
                    layer,
                    unsigned(width)?,
                    path,
                    fill,
                    false,
                    false,
                )),
            )?;
        }
        Ok(())
    }

    fn add_zones(
        &self,
        project: &mut Project,
        board: BoardId,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        use foilfern_core::project::board::ZonePadPermissions;
        let mut pad_rules = ZonePadPermissions::default();
        let mut mixed_relief = false;
        for node in self.root.children_named("zone") {
            if let Some(layer) = aperture_layer(node) {
                for path in zone_outlines(node)? {
                    project.add_board_item(
                        board,
                        BoardItem::Polygon(BoardPolygonData::new(
                            Uuid::new_random(),
                            layer,
                            UnsignedLength::ZERO,
                            path,
                            true,
                            false,
                            false,
                        )),
                    )?;
                }
                continue;
            }
            let outlines = zone_outlines(node)?;
            let mut layers = BTreeSet::new();
            if let Some(layer) = node.child("layer/@0") {
                layers.insert(copper_layer(layer.value()?)?);
            } else if let Some(list) = node.child("layers") {
                for layer in list.children().iter().filter(|child| child.is_string()) {
                    if layer.value()? == "*.Cu" {
                        let model = project.board(board).ok_or(Error::Logic("board missing"))?;
                        layers.extend(model.copper_layers());
                    } else {
                        layers.insert(copper_layer(layer.value()?)?);
                    }
                }
            }
            if let Some(keepout) = node.child("keepout") {
                let prohibited = |path| {
                    keepout
                        .child(path)
                        .is_some_and(|node| node.value() == Ok("not_allowed"))
                };
                let mut rules = ZoneRules::empty();
                rules.set(
                    ZoneRules::NO_COPPER,
                    ["tracks/@0", "vias/@0", "pads/@0"]
                        .iter()
                        .any(|path| prohibited(path)),
                );
                rules.set(ZoneRules::NO_PLANES, prohibited("copperpour/@0"));
                rules.set(ZoneRules::NO_DEVICES, prohibited("footprints/@0"));
                for outline in outlines {
                    let zone = BoardZoneData::new(
                        Uuid::new_random(),
                        layers.clone(),
                        rules,
                        outline,
                        false,
                    )?;
                    if prohibited("tracks/@0")
                        && prohibited("vias/@0")
                        && keepout
                            .child("pads/@0")
                            .is_some_and(|p| p.value() == Ok("allowed"))
                    {
                        pad_rules.allow_pads(&zone);
                    }
                    project.add_board_item(board, BoardItem::Zone(zone))?;
                }
                continue;
            }
            if self.routing == super::BoardRouting::Placement {
                continue;
            }
            let net = self
                .net_name(node)?
                .map(|name| find_net(project, name))
                .transpose()?;
            for outline in outlines {
                for &layer in &layers {
                    let mut plane =
                        BoardPlane::new(Uuid::new_random(), layer, net, outline.clone());
                    let style = match node.child("connect_pads/@0").and_then(|n| n.value().ok()) {
                        Some("yes") => PlaneConnectStyle::Solid,
                        Some("no") => PlaneConnectStyle::None,
                        Some("thru_hole_only") => {
                            mixed_relief = true;
                            PlaneConnectStyle::Solid
                        }
                        _ => PlaneConnectStyle::ThermalRelief,
                    };
                    plane.set_connect_style(style);
                    if let Some(value) = node.child("connect_pads/clearance/@0") {
                        plane.set_min_clearance_to_copper(unsigned(f64::from_sexpression(value)?)?);
                    }
                    if let Some(value) = node.child("min_thickness/@0") {
                        plane.set_min_width(unsigned(f64::from_sexpression(value)?)?);
                    }
                    if let Some(value) = node.child("priority/@0") {
                        plane.set_priority(i32::from_sexpression(value)?);
                    }
                    if let Some(value) = node.child("fill/thermal_gap/@0") {
                        plane.set_thermal_gap(positive(f64::from_sexpression(value)?)?);
                    }
                    if let Some(value) = node.child("fill/thermal_bridge_width/@0") {
                        plane.set_thermal_spoke_width(positive(f64::from_sexpression(value)?)?);
                    }
                    let drc = &project
                        .board(board)
                        .ok_or(Error::Logic("board missing"))?
                        .settings()
                        .drc_settings;
                    plane.set_min_clearance_to_board(drc.min_copper_board_clearance());
                    plane.set_min_clearance_to_npth(drc.min_copper_npth_clearance());
                    project.add_board_plane(board, plane)?;
                }
            }
        }
        if !pad_rules.is_empty() {
            let model = project.board(board).ok_or(Error::Logic("missing board"))?;
            let data = serde_json::to_vec(&pad_rules)
                .map_err(|e| invalid(format!("Cannot encode board keepout permissions: {e}")))?;
            project.replace_asset(&ZonePadPermissions::asset_path(model), Some(&data))?;
            log.info("The imported track/via keepout allows pads. LibrePCB applies its broader copper restriction.");
        }
        if mixed_relief {
            log.warning("KiCad THT-only thermal relief was mapped to solid plane connections.");
        }
        Ok(())
    }
}

// KiCad FOOTPRINT::ParseNetTiePadGroup escapes commas and
// backslashes in pad numbers. Reject incomplete or duplicate members.
fn net_tie_names(raw: &str) -> Result<Vec<String>> {
    let mut names = vec![];
    let mut name = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.push(
                chars
                    .next()
                    .ok_or_else(|| invalid("Invalid net-tie pad escape."))?,
            ),
            ',' => {
                names.push(name.trim().to_owned());
                name.clear();
            }
            _ => name.push(c),
        }
    }
    names.push(name.trim().to_owned());
    if names.iter().any(String::is_empty) {
        return Err(invalid("Empty net-tie pad number."));
    }
    Ok(names)
}

fn board_only(node: &SExpression) -> bool {
    node.children_named("attr").any(|attr| {
        attr.children()
            .iter()
            .any(|v| v.value() == Ok("board_only"))
    })
}

fn unassigned(pad: &SExpression) -> bool {
    pad.child("net/@0")
        .is_none_or(|net| net.value() == Ok("") || (!net.is_string() && net.value() == Ok("0")))
}

/// Resolve placeholders in the private parsed tree, before indexing nets.
/// Only a mechanical hole or a footprint explicitly designated board-only
/// can be renamed. Duplicate electrical component references stay errors.
fn normalize_placeholders(root: &mut SExpression) -> Result<Vec<String>> {
    let mut used: BTreeSet<_> = root
        .children_named("footprint")
        .filter_map(|f| property(f, "Reference"))
        .map(CircuitIdentifier::clean)
        .collect();
    let mut seen = BTreeSet::new();
    let mut assigned = Vec::new();
    let (mut hole, mut local) = (1, 1);
    for footprint in root
        .as_list_mut()
        .ok_or_else(|| invalid("Invalid KiCad board root."))?
        .children_mut()
        .iter_mut()
        .filter(|n| n.name() == Ok("footprint"))
    {
        // A standalone tilde on an unconnected land is a placeholder for
        // mechanical copper. Keep its actual mask, paste and copper intact.
        for pad in footprint
            .as_list_mut()
            .ok_or(Error::Logic("missing footprint list"))?
            .children_mut()
            .iter_mut()
            .filter(|n| n.name() == Ok("pad"))
        {
            if unassigned(pad)
                && let Some(number) = pad.child_mut("@0")
                && number.value() == Ok("~")
            {
                number.set_value("")?;
            }
        }
        let Some(reference) = property(footprint, "Reference") else {
            continue;
        };
        let placeholder = matches!(reference, "" | "REF**" | "REF*") || reference.ends_with('?');
        let mechanical = footprint.child("pad").is_some()
            && footprint.children_named("pad").all(|pad| {
                pad.child("@1")
                    .is_some_and(|kind| kind.value() == Ok("np_thru_hole"))
                    && unassigned(pad)
            });
        let (prefix, next) = if placeholder && mechanical {
            ("H", &mut hole)
        } else if placeholder && board_only(footprint) {
            ("PCB", &mut local)
        } else {
            if !seen.insert(CircuitIdentifier::clean(reference)) {
                return Err(invalid(format!(
                    "Duplicate KiCad footprint reference '{reference}'."
                )));
            }
            continue;
        };
        let name = loop {
            let name = format!("{prefix}{next}");
            *next += 1;
            if used.insert(name.clone()) {
                break name;
            }
        };
        if let Some(id) = footprint.child_mut("@0")
            && id.value() == Ok("")
        {
            id.set_value(&name)?;
        }
        let field = footprint
            .as_list_mut()
            .ok_or_else(|| invalid("Invalid unannotated footprint."))?
            .children_mut()
            .iter_mut()
            .find(|field| {
                let key = field.child("@0").and_then(|v| v.value().ok());
                match field.name() {
                    Ok("property") => key == Some("Reference"),
                    Ok("fp_text") => key.is_some_and(|k| k.eq_ignore_ascii_case("reference")),
                    _ => false,
                }
            })
            .and_then(|field| field.child_mut("@1"))
            .ok_or_else(|| invalid("Invalid footprint reference."))?;
        field.set_value(&name)?;
        assigned.push(name);
    }
    Ok(assigned)
}

fn aperture_layer(node: &SExpression) -> Option<Layer> {
    match node.child("layer/@0")?.value().ok()? {
        "F.Mask" => Some(Layer::TOP_STOP_MASK),
        "B.Mask" => Some(Layer::BOT_STOP_MASK),
        "F.Paste" => Some(Layer::TOP_SOLDER_PASTE),
        "B.Paste" => Some(Layer::BOT_SOLDER_PASTE),
        _ => None,
    }
}

fn graphic_path(node: &SExpression) -> Result<Path> {
    let kind = node.name()?;
    match kind {
        "gr_rect" => Ok(Path::rect(point(node, "start")?, point(node, "end")?)),
        "gr_circle" => {
            let center = point(node, "center")?;
            let radius = (point(node, "end")? - center).length().get();
            Ok(Path::circle(PositiveLength::new(radius * 2)?).translated(center))
        }
        "gr_poly" => closed_polygon(node),
        "gr_line" | "gr_arc" => {
            let a = point(node, "start")?;
            let b = point(node, "end")?;
            if kind == "gr_line" {
                Ok(Path::line(a, b, Angle::DEG0))
            } else if node.child("mid").is_some() {
                Ok(Path::line(
                    a,
                    b,
                    KiCadTypeConverter::convert_arc(a, point(node, "mid")?, b),
                ))
            } else {
                let turn = -angle(node, "angle/@0")?;
                Ok(Path::line(b, b.rotated(turn, a), turn))
            }
        }
        other => Err(invalid(format!(
            "Unsupported KiCad outline item '{other}'."
        ))),
    }
}

fn closed_polygon(node: &SExpression) -> Result<Path> {
    let mut points = vec![];
    for child in node
        .required_child("pts")?
        .children()
        .iter()
        .filter(|n| !n.is_line_break())
    {
        if child.name()? != "xy" {
            return Err(invalid("Unsupported curved KiCad polygon edge."));
        }
        points.push(Vertex::at(Point::from_mm(
            child.child_value("@0")?,
            -child.child_value::<f64>("@1")?,
        )?));
    }
    if points.len() < 3 {
        return Err(invalid("Incomplete KiCad polygon."));
    }
    let mut path = Path::new(points);
    path.close();
    Ok(path)
}

// Subsequent contours in a KiCad zone are voids. Native planes accept
// one path, so use the same zero-width cut-ins as native plane fragments.
fn zone_outlines(node: &SExpression) -> Result<Vec<Path>> {
    use clipper::PolyFillType::NonZero;
    use foilfern_core::utils::clipper_helpers as ch;
    let mut contours = node.children_named("polygon").map(closed_polygon);
    let Some(outer) = contours.next() else {
        return Err(invalid("KiCad zone without an outline."));
    };
    let outer = outer?;
    let voids = contours.collect::<Result<Vec<_>>>()?;
    if voids.is_empty() {
        return Ok(vec![outer]);
    }
    let tolerance = foilfern_core::project::board::BoardPhysicalGeometry::arc_tolerance();
    let tree = ch::subtract_to_tree(
        &[ch::path_to_clipper(&outer, tolerance)],
        &ch::paths_to_clipper(&voids, tolerance),
        NonZero,
        NonZero,
        true,
    )?;
    Ok(ch::paths_from_clipper(&ch::flatten_tree(tree.root())?))
}

fn optional_length(obj: &Value, key: &str) -> Result<Option<PositiveLength>> {
    obj[key].as_f64().map(positive).transpose()
}

fn positive(mm: f64) -> Result<PositiveLength> {
    Ok(PositiveLength::new(Length::from_mm(mm)?)?)
}

fn unsigned(mm: f64) -> Result<UnsignedLength> {
    Ok(UnsignedLength::new(Length::from_mm(mm)?)?)
}

fn find_net(project: &Project, name: &str) -> Result<NetSignalId> {
    let native = KiCadTypeConverter::convert_circuit_identifier(name);
    project
        .circuit()
        .net_signal_by_name(native.as_str())
        .map(|(id, _)| id)
        .ok_or_else(|| {
            invalid(format!(
                "Board net '{name}' is missing in the imported schematic."
            ))
        })
}

fn copper_layer(name: &str) -> Result<Layer> {
    match name {
        "F.Cu" => Some(Layer::TOP_COPPER),
        "B.Cu" => Some(Layer::BOT_COPPER),
        other => other
            .strip_prefix("In")
            .and_then(|n| n.strip_suffix(".Cu"))
            .and_then(|n| n.parse().ok())
            .and_then(Layer::inner_copper),
    }
    .ok_or_else(|| invalid(format!("Unsupported KiCad board copper layer '{name}'.")))
}

/// Numbered user layers are non-electrical drawing layers. Project their
/// linework onto native board documentation, reporting the lost separation
/// once per board even for drawings with thousands of vectors.
fn import_drawing_layers(footprint: &mut KiCadFootprint, counts: &mut BTreeMap<u8, usize>) {
    for layer in footprint
        .lines
        .iter_mut()
        .map(|g| &mut g.layer)
        .chain(footprint.arcs.iter_mut().map(|g| &mut g.layer))
        .chain(footprint.circles.iter_mut().map(|g| &mut g.layer))
        .chain(footprint.polygons.iter_mut().map(|g| &mut g.layer))
        .chain(footprint.rectangles.iter_mut().map(|g| &mut g.layer))
    {
        if let KiCadLayer::User(n) = *layer {
            *counts.entry(n).or_insert(0usize) += 1;
            *layer = KiCadLayer::UserDrawing;
        }
    }
}

fn normalize_footprint(
    footprint: &mut KiCadFootprint,
    rotation: Angle,
    mirrored: bool,
) -> Result<()> {
    let rotation = rotation.to_deg();
    let local_angle = |absolute: f64| {
        if mirrored {
            rotation - absolute
        } else {
            absolute - rotation
        }
    };
    for pad in &mut footprint.pads {
        pad.rotation = local_angle(pad.rotation);
    }
    for text in &mut footprint.texts {
        text.rotation = local_angle(text.rotation);
    }
    for property in &mut footprint.properties {
        property.rotation = local_angle(property.rotation);
    }
    if !mirrored {
        return Ok(());
    }

    // The board file stores local geometry already flipped and pad angles
    // relative to the board. Undo the flip so BoardDevice mirrors once.
    footprint.layer = KiCadLayer::FrontCopper;
    for pad in &mut footprint.pads {
        pad.position.x = -pad.position.x;
        pad.offset.x = -pad.offset.x;
        // KiCad stores the left/right height difference in rect_delta.x.
        // Mirroring swaps those heights while preserving the top/bottom widths.
        pad.rect_delta.width = -pad.rect_delta.width;
        for edge in &mut pad.chamfer_edges {
            *edge = match *edge {
                KiCadEdge::TopLeft => KiCadEdge::TopRight,
                KiCadEdge::TopRight => KiCadEdge::TopLeft,
                KiCadEdge::BottomLeft => KiCadEdge::BottomRight,
                KiCadEdge::BottomRight => KiCadEdge::BottomLeft,
                KiCadEdge::Unknown => {
                    return Err(invalid("Unknown chamfer corner on flipped pad."));
                }
            };
        }
        // Primitive vertices are pad-local. Undo the same reflection before
        // converting their union, including the middle point of each arc.
        for line in &mut pad.graphical_lines {
            line.start.x = -line.start.x;
            line.end.x = -line.end.x;
        }
        for arc in &mut pad.graphical_arcs {
            arc.start.x = -arc.start.x;
            arc.mid.x = -arc.mid.x;
            arc.end.x = -arc.end.x;
        }
        for circle in &mut pad.graphical_circles {
            circle.center.x = -circle.center.x;
            circle.end.x = -circle.end.x;
        }
        for polygon in &mut pad.graphical_polygons {
            for position in &mut polygon.coordinates {
                position.x = -position.x;
            }
        }
        for layer in &mut pad.layers {
            *layer = flip(*layer);
        }
    }
    for line in &mut footprint.lines {
        line.start.x = -line.start.x;
        line.end.x = -line.end.x;
        line.layer = flip(line.layer);
    }
    for arc in &mut footprint.arcs {
        arc.start.x = -arc.start.x;
        arc.mid.x = -arc.mid.x;
        arc.end.x = -arc.end.x;
        arc.layer = flip(arc.layer);
    }
    for circle in &mut footprint.circles {
        circle.center.x = -circle.center.x;
        circle.end.x = -circle.end.x;
        circle.layer = flip(circle.layer);
    }
    for rect in &mut footprint.rectangles {
        rect.start.x = -rect.start.x;
        rect.end.x = -rect.end.x;
        rect.layer = flip(rect.layer);
    }
    for polygon in &mut footprint.polygons {
        for position in &mut polygon.coordinates {
            position.x = -position.x;
        }
        polygon.layer = flip(polygon.layer);
    }
    for zone in &mut footprint.zones {
        for position in &mut zone.polygon {
            position.x = -position.x;
        }
        for layer in &mut zone.layers {
            *layer = flip(*layer);
        }
    }
    for text in &mut footprint.texts {
        text.position.x = -text.position.x;
        text.layer = flip(text.layer);
        text.mirror = !text.mirror;
    }
    for property in &mut footprint.properties {
        property.position.x = -property.position.x;
        let layer = match property.layer.strip_prefix("B.") {
            Some(layer) => format!("F.{layer}"),
            None => property
                .layer
                .strip_prefix("F.")
                .map(|layer| format!("B.{layer}"))
                .unwrap_or_else(|| property.layer.clone()),
        };
        property.layer = layer;
        property.mirror = !property.mirror;
    }
    Ok(())
}

fn flip(layer: KiCadLayer) -> KiCadLayer {
    use KiCadLayer::*;
    match layer {
        FrontCopper => BackCopper,
        BackCopper => FrontCopper,
        FrontAdhesion => BackAdhesion,
        BackAdhesion => FrontAdhesion,
        FrontCourtyard => BackCourtyard,
        BackCourtyard => FrontCourtyard,
        FrontFabrication => BackFabrication,
        BackFabrication => FrontFabrication,
        FrontPaste => BackPaste,
        BackPaste => FrontPaste,
        FrontSilkscreen => BackSilkscreen,
        BackSilkscreen => FrontSilkscreen,
        FrontSolderMask => BackSolderMask,
        BackSolderMask => FrontSolderMask,
        other => other,
    }
}
