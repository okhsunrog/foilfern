//! Produce all four editable native elements from the same checked pad map.
use super::{BTreeMap, Side, Spec, ToolError, ToolResult, lands::Layout};
use crate::tools::library_edit::aperture_id;
use foilfern_core::{
    attribute::AttributeList,
    geometry::{
        Circle, ComponentSide, NonEmptyPath, Pad, PadHole, PadHoleList, PadShape, Path, Polygon,
        StrokeText, Text,
    },
    library::{
        BaseMetadata, LibraryBaseElement, LibraryElement, Resource,
        cat::{ComponentCategory, PackageCategory},
        cmp::{
            CmpSigPinDisplayType, Component, ComponentPinSignalMapItem, ComponentPrefix,
            ComponentSignal, ComponentSymbolVariant, ComponentSymbolVariantItem,
            NormDependentPrefixMap,
        },
        dev::{Device, DevicePadSignalMapItem, Part},
        pkg::{Footprint, FootprintPad, Package, PackagePad},
        sym::{Symbol, SymbolPin},
    },
    types::{
        Alignment, Angle, CircuitIdentifier, ElementName, HAlign, Layer, Length, MaskConfig, Point,
        PositiveLength, SimpleString, UnsignedLength, Uuid, VAlign,
    },
};
use foilfern_import::{UuidGenerator, easyeda::NativePart};

pub(super) struct Built {
    pub part: NativePart,
    pub component_category: ComponentCategory,
    pub package_category: PackageCategory,
    pub labels: BTreeMap<Uuid, String>,
    pub physical_count: usize,
    pub mask_count: usize,
    pub window_count: usize,
    pub mapping: BTreeMap<String, Option<String>>,
}

fn width(nm: i64) -> ToolResult<UnsignedLength> {
    Ok(UnsignedLength::new(Length::new(nm))?)
}
fn size(nm: i64) -> ToolResult<PositiveLength> {
    Ok(PositiveLength::new(Length::new(nm))?)
}

pub(super) fn metadata(id: Uuid, name: &str, description: &str) -> ToolResult<BaseMetadata> {
    Ok(BaseMetadata::new(
        id,
        "0.1"
            .parse()
            .map_err(|e| ToolError::internal(format!("Library version: {e}")))?,
        "Foilfern",
        std::time::SystemTime::now().into(),
        ElementName::new(name)?,
        description,
        "",
    ))
}

pub(super) fn build(
    spec: &Spec,
    namespace: &str,
    url: Option<&str>,
    template: Option<&super::template::Artwork>,
) -> ToolResult<Built> {
    let layout = spec.layout()?;
    if spec.signals.is_empty() || spec.signals.len() > layout.pads.len() {
        return Err(ToolError::invalid("Supply one group per distinct signal."));
    }
    let ids = UuidGenerator::stable(format!("{namespace}/"));
    let mut description = format!(
        "{} {} · {} · {} pp. {:?} · SHA-256 {}",
        spec.manufacturer, spec.mpn, spec.variant, spec.document, spec.pages, spec.sha256
    );
    if let Some(artwork) = template {
        description.push_str(&format!(
            " · vector symbol {} ({}) SHA-256 {}",
            artwork.name, artwork.id, artwork.sha256
        ));
    }
    let symbol_id = ids.generate();
    let component_id = ids.generate();
    let package_id = ids.generate();
    let device_id = ids.generate();
    let mut symbol = Symbol::new(metadata(symbol_id, &spec.mpn, &description)?)?;
    let mut component = Component::new(metadata(component_id, &spec.mpn, &description)?)?;
    let mut package = Package::new(
        metadata(package_id, &spec.variant, &description)?,
        layout.assembly,
    )?;
    let mut device = Device::new(
        metadata(device_id, &spec.mpn, &description)?,
        component_id,
        package_id,
    )?;
    let (family, components, packages) = if spec.grid.is_some() {
        ("FoilfernGrid", "Ball Grid ICs", "Ball Grid Arrays")
    } else {
        ("FoilfernLands", "Discrete Parts and ICs", "Land Patterns")
    };
    let categories = UuidGenerator::stable(format!("{family}/v1/categories/"));
    let component_category =
        ComponentCategory::new(metadata(categories.generate(), components, "")?)?;
    let package_category = PackageCategory::new(metadata(categories.generate(), packages, "")?)?;
    let category = component_category.metadata().uuid();
    symbol
        .element_metadata_mut()
        .set_categories([category].into());
    component
        .element_metadata_mut()
        .set_categories([category].into());
    device
        .element_metadata_mut()
        .set_categories([category].into());
    package
        .element_metadata_mut()
        .set_categories([package_category.metadata().uuid()].into());
    symbol
        .element_metadata_mut()
        .set_generated_by(format!("{namespace}/symbol"));
    component
        .element_metadata_mut()
        .set_generated_by(format!("{namespace}/component"));
    package
        .element_metadata_mut()
        .set_generated_by(format!("{namespace}/package"));
    device
        .element_metadata_mut()
        .set_generated_by(format!("{namespace}/device"));
    if let Some(url) = url {
        let mut resources = foilfern_core::library::ResourceList::new();
        resources.push(Resource::new(
            ElementName::new("Datasheet")?,
            "application/pdf",
            url,
        ));
        device.element_metadata_mut().set_resources(resources);
    }
    device.parts_mut().push(Part::new(
        SimpleString::new(&spec.mpn)?,
        SimpleString::new(&spec.manufacturer)?,
        AttributeList::new(),
    ));
    component.set_prefixes(NormDependentPrefixMap::new(ComponentPrefix::new(
        spec.prefix.as_deref().unwrap_or("U"),
    )?));
    component.set_default_value("{{ MPN or DEVICE }}".to_owned());
    let mut variant =
        ComponentSymbolVariant::new(ids.generate(), "", ElementName::new("default")?, "");
    let mut gate = ComponentSymbolVariantItem::new(
        ids.generate(),
        symbol_id,
        Point::ORIGIN,
        Angle::DEG0,
        true,
        Default::default(),
    );
    let mut footprint = Footprint::new(ids.generate(), ElementName::new("default")?, String::new());

    let mut labels = BTreeMap::new();
    let mut mapping = BTreeMap::new();
    let mut assign = |pads: &str, name: Option<&str>| -> ToolResult<()> {
        for ball in spec.expand(pads)? {
            if !layout.pads.contains_key(&ball) {
                return Err(ToolError::invalid(format!("Pad {ball} is absent.")));
            }
            if mapping
                .insert(ball.clone(), name.map(str::to_owned))
                .is_some()
            {
                return Err(ToolError::invalid(format!(
                    "Pad {ball} assigned more than once."
                )));
            }
        }
        Ok(())
    };
    if let Some(pads) = &spec.no_connect {
        assign(pads, None)?;
    }
    let mut signal_ids = BTreeMap::new();
    let mut counts = [0i64; 2];
    let mut longest = [0i64; 2];
    for group in &spec.signals {
        let i = group.side as usize;
        counts[i] += 1;
        longest[i] = longest[i].max(group.name.chars().count() as i64);
    }
    let rows = counts[0].max(counts[1]);
    let half_height = (rows / 2 + 1) * STEP;
    let half_width = (((longest[0] + longest[1] + 4) * 1_000_000 + STEP - 1) / STEP).max(4) * STEP;
    let mut slots = [0i64; 2];
    let name_length = width(3 * STEP)?;
    for group in &spec.signals {
        let signal = ids.generate();
        let pin = ids.generate();
        let name = CircuitIdentifier::new(&group.name)?;
        if signal_ids.insert(group.name.clone(), signal).is_some() {
            return Err(ToolError::invalid(format!(
                "Duplicate signal {}. Combine its pad groups.",
                group.name
            )));
        }
        assign(&group.pads, Some(&group.name))?;
        let i = group.side as usize;
        let y = (counts[i] / 2 - slots[i]) * STEP;
        slots[i] += 1;
        let (x, rotation) = match group.side {
            Side::Left => (-half_width - 3 * STEP, Angle::DEG0),
            Side::Right => (half_width + 3 * STEP, Angle::DEG180),
        };
        // Long, non-contiguous lists would dominate the drawing bounds.
        // Keep the full assignment in the structured mapping.
        let label = group
            .pads
            .split(',')
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(",");
        let label = if label.len() > 10 {
            format!("{}…", &label[..9]) // expand() validated ASCII pad names.
        } else {
            label
        };
        labels.insert(pin, label);
        let display = if let (Some(t), Some(source)) = (&spec.symbol_template, template) {
            let from = t
                .pins
                .get(&group.name)
                .and_then(|pin| source.pins.get(pin))
                .ok_or_else(|| ToolError::internal("Missing reviewed symbol pin."))?;
            symbol.pins_mut().push(from.with_uuid(pin));
            if t.show_signal_names {
                CmpSigPinDisplayType::ComponentSignal
            } else {
                CmpSigPinDisplayType::None
            }
        } else {
            symbol.pins_mut().push(SymbolPin::new(
                pin,
                name.clone(),
                Point::from_nm(x, y),
                name_length,
                rotation,
                SymbolPin::default_name_position(name_length),
                Angle::DEG0,
                SymbolPin::default_name_height(),
                SymbolPin::default_name_alignment(),
            ));
            CmpSigPinDisplayType::ComponentSignal
        };
        component.signals_mut().push(ComponentSignal::new(
            signal,
            name,
            group.role.parse()?,
            "",
            group.required,
            group.negated,
            false,
        ));
        gate.pin_signal_map_mut()
            .push(ComponentPinSignalMapItem::new(pin, Some(signal), display));
    }
    variant.symbol_items_mut().push(gate);
    component.symbol_variants_mut().push(variant);
    if let Some(artwork) = template {
        artwork.draw(&mut symbol, &ids);
    } else {
        symbol_art(&mut symbol, &ids, half_width, half_height)?;
    }
    let mut window_count = 0;
    let mut mask_count = 0;
    for (name, sites) in &layout.pads {
        let signal = mapping
            .get(name)
            .ok_or_else(|| ToolError::invalid(format!("Missing signal for pad {name}.")))?
            .as_ref()
            .map(|s| {
                signal_ids
                    .get(s)
                    .copied()
                    .ok_or_else(|| ToolError::internal("Generated signal is absent."))
            })
            .transpose()?;
        let pad = ids.generate();
        package
            .pads_mut()
            .push(PackagePad::new(pad, CircuitIdentifier::new(name)?));
        for site in sites {
            let mut holes = PadHoleList::new();
            if let Some(drill) = site.drill {
                holes.push(PadHole::new(
                    ids.generate(),
                    drill,
                    NonEmptyPath::from_point(Point::ORIGIN),
                ));
            }
            let copper = Pad::new(
                ids.generate(),
                site.position,
                Angle::DEG0,
                if site.outline.is_some() {
                    PadShape::Custom
                } else {
                    PadShape::RoundedRect
                },
                site.size[0],
                site.size[1],
                site.radius,
                site.outline.clone().unwrap_or_default(),
                MaskConfig::Manual(site.mask),
                site.paste,
                width(0)?,
                ComponentSide::Top,
                site.function,
                holes,
            );
            if let Some([w, h]) = site.mask_window {
                let layer = Layer::TOP_STOP_MASK;
                let id = aperture_id(footprint.uuid(), copper.uuid(), layer)?;
                let path =
                    Path::centered_rect(w, h, UnsignedLength::ZERO).translated(site.position);
                footprint.polygons_mut().push(Polygon::new(
                    id,
                    layer,
                    width(0)?,
                    true,
                    false,
                    path,
                ));
                mask_count += 1;
            }
            let single_window = if site.windows.len() == 1 && site.outline.is_none() {
                Some(aperture_id(
                    footprint.uuid(),
                    copper.uuid(),
                    Layer::TOP_SOLDER_PASTE,
                )?)
            } else {
                None
            };
            footprint
                .pads_mut()
                .push(FootprintPad::new(copper, Some(pad)));
            for path in &site.windows {
                footprint.polygons_mut().push(Polygon::new(
                    single_window.unwrap_or_else(|| ids.generate()),
                    Layer::TOP_SOLDER_PASTE,
                    width(0)?,
                    true,
                    false,
                    path.clone(),
                ));
                window_count += 1;
            }
        }
        device
            .pad_signal_map_mut()
            .push(DevicePadSignalMapItem::new(pad, signal, false));
    }
    footprint_art(&mut footprint, &ids, &layout)?;
    let physical_count = footprint.pads().len();
    package.footprints_mut().push(footprint);
    Ok(Built {
        component_category,
        package_category,
        part: NativePart {
            symbol,
            component,
            package,
            device,
            warnings: Vec::new(),
        },
        labels,
        mapping,
        physical_count,
        mask_count,
        window_count,
    })
}

const STEP: i64 = 2_540_000;

fn symbol_art(symbol: &mut Symbol, ids: &UuidGenerator, w: i64, h: i64) -> ToolResult<()> {
    symbol.polygons_mut().push(Polygon::new(
        ids.generate(),
        Layer::SYMBOL_OUTLINES,
        width(254_000)?,
        false,
        true,
        Path::rect(Point::from_nm(-w, -h), Point::from_nm(w, h)),
    ));
    for (layer, label, y, align) in [
        (Layer::SYMBOL_NAMES, "{{NAME}}", h + 500_000, VAlign::Bottom),
        (Layer::SYMBOL_VALUES, "{{VALUE}}", -h - 500_000, VAlign::Top),
    ] {
        symbol.texts_mut().push(Text::new(
            ids.generate(),
            layer,
            label,
            Point::from_nm(0, y),
            Angle::DEG0,
            size(2_540_000)?,
            Alignment::new(HAlign::Center, align),
            false,
        ));
    }
    Ok(())
}

fn footprint_art(fp: &mut Footprint, ids: &UuidGenerator, layout: &Layout) -> ToolResult<()> {
    for (layer, [w, h], margin, line) in [
        (Layer::TOP_DOCUMENTATION, layout.body, 0, 100_000),
        (Layer::TOP_PACKAGE_OUTLINES, layout.body, 0, 0),
        (Layer::TOP_COURTYARD, layout.envelope, 250_000, 0),
    ] {
        fp.polygons_mut().push(Polygon::new(
            ids.generate(),
            layer,
            width(line)?,
            false,
            layer == Layer::TOP_DOCUMENTATION,
            Path::rect(
                Point::from_nm(-w - margin, -h - margin),
                Point::from_nm(w + margin, h + margin),
            ),
        ));
    }
    if let Some(marker) = layout.marker {
        fp.circles_mut().push(Circle::new(
            ids.generate(),
            Layer::TOP_LEGEND,
            width(0)?,
            true,
            false,
            marker,
            size(300_000)?,
        ));
    }
    let h = layout.envelope[1];
    for (layer, label, y, align) in [
        (Layer::TOP_NAMES, "{{NAME}}", h + 550_000, VAlign::Bottom),
        (Layer::TOP_VALUES, "{{VALUE}}", -h - 550_000, VAlign::Top),
    ] {
        fp.stroke_texts_mut().push(StrokeText::new(
            ids.generate(),
            layer,
            label,
            Point::from_nm(0, y),
            Angle::DEG0,
            size(1_000_000)?,
            width(180_000)?,
            Default::default(),
            Default::default(),
            Alignment::new(HAlign::Center, align),
            false,
            true,
            false,
        ));
    }
    Ok(())
}
