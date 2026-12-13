//! Compare reviewed, page-cited observations against a snapshot of native CAD.
//! The caller interprets drawings and tables. Do not derive expected pin names
//! or dimensions from the device being tested, or silently pick a package variant.

use super::{
    BTreeMap, BTreeSet, Deserialize, Index, JsonSchema, Serialize, Session, Target, ToolError,
    ToolOutput, ToolResult, Value, conflict, directory, json, store,
};
use crate::{
    resolve::required_uuid,
    tools::library::ElementSource,
    units::{length, mm},
};
use foilfern_core::{
    geometry::{ComponentSide, PadShape},
    library::{
        LibraryBaseElement,
        cmp::Component,
        dev::Device,
        pkg::{Footprint, Package},
    },
    types::Uuid,
};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Device UUID from parts_acquire. Embedded project elements take priority.
    device: String,
    /// Existing project directory containing docs, defaults to the open project.
    directory: Option<String>,
    /// Required for packages with more than one footprint.
    footprint: Option<String>,
    /// Independently transcribed evidence. Omit to replay docs/analysis/part-<device>-<footprint>.json.
    reference: Option<Reference>,
    /// Explicitly save the supplied evidence for replay. Never overwrites different bytes.
    #[serde(default)]
    save_reference: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    /// Exact native orderable MPN. Also check the manufacturer's order table.
    mpn: String,
    /// Indexed document ID and original PDF checksum from docs_query.
    document: String,
    sha256: String,
    /// Manufacturer package variant or drawing identifier.
    variant: String,
    /// Original PDF pages supporting the part choice and mapping, numbered from 1.
    pin_pages: BTreeSet<u32>,
    /// Complete package pad name to signal name. null means explicitly unmapped.
    pins: BTreeMap<String, Option<String>>,
    /// Optional dimension checks. Use only a single compatible drawing.
    land_pattern: Option<Pattern>,
    /// Explain assumptions, aliases and unnumbered exposed pads.
    notes: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Pattern {
    page: u32,
    /// Counterclockwise rotation from native footprint axes to drawing axes about (0,0).
    /// Use a multiple of 90 degrees. Both views are from above with positive Y upwards.
    rotation_deg: i32,
    /// Explicit comparison tolerance per coordinate and size in millimeters.
    tolerance_mm: f64,
    /// Pad number to [center x, center y, copper width, copper height] in drawing axes, mm.
    pads: BTreeMap<String, [f64; 4]>,
}

struct Pin {
    signal: Option<String>,
    role: Option<&'static str>,
    required: Option<bool>,
    copper: Result<Geometry, CopperIssue>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum CopperIssue {
    MissingPhysicalPad,
    MultiplePhysicalPads,
    UnsupportedGeometry,
}

#[derive(Clone, Copy)]
struct Geometry {
    rect: [f64; 4],
    turns: i32,
}

impl Geometry {
    fn in_drawing(self, turns: i32) -> [f64; 4] {
        let [x, y, w, h] = self.rect;
        let (x, y) = rotate(x, y, turns);
        let (w, h) = dimensions(w, h, turns + self.turns);
        [x, y, w, h]
    }

    fn in_native(self, expected: [f64; 4], turns: i32) -> Value {
        let [x, y, w, h] = expected;
        let (x, y) = rotate(x, y, -turns);
        let (width, height) = dimensions(w, h, turns + self.turns);
        json!({"position":{"x":x,"y":y},"width":width,"height":height})
    }
}
fn rotate(x: f64, y: f64, turns: i32) -> (f64, f64) {
    match turns.rem_euclid(4) {
        0 => (x, y),
        1 => (-y, x),
        2 => (-x, -y),
        _ => (y, -x),
    }
}
fn dimensions(w: f64, h: f64, turns: i32) -> (f64, f64) {
    if turns % 2 == 0 { (w, h) } else { (h, w) }
}

pub(crate) struct Check {
    args: Args,
    target: Target,
    snapshot: Snapshot,
}

/// The same native view is checked before installation and after reopening.
struct Snapshot {
    device: Uuid,
    footprint: Uuid,
    source: &'static str,
    editable: bool,
    parts: BTreeSet<String>,
    pins: BTreeMap<String, Pin>,
}

/// Resolve native references once under the session lock. File checks,
/// PDF hashing, comparison and optional persistence happen after release.
pub(crate) fn capture(session: &Session, args: Args) -> ToolResult<Check> {
    let target = super::target(session, args.directory.as_deref())?;
    let src = ElementSource::new(session);
    let device = required_uuid(&args.device, "device")?;
    let (dev, source) = src
        .device(device)?
        .ok_or_else(|| ToolError::not_found("Device not found."))?;
    let (cmp, cmp_source) = src
        .component(dev.component_uuid())?
        .ok_or_else(|| ToolError::not_found("Missing component."))?;
    let (pkg, pkg_source) = src
        .package(dev.package_uuid())?
        .ok_or_else(|| ToolError::not_found("Missing package."))?;
    if source != cmp_source || source != pkg_source {
        return Err(conflict(
            "Device, component and package must come from the same project or workspace scope.",
        ));
    }
    let fp = match &args.footprint {
        Some(id) => pkg.footprints().by_uuid(&required_uuid(id, "footprint")?),
        None if pkg.footprints().len() == 1 => pkg.footprints().iter().next(),
        None => return Err(ToolError::invalid("Select a footprint UUID.")),
    }
    .ok_or_else(|| ToolError::not_found("Missing footprint."))?;
    let editable =
        source == "workspace" && crate::tools::library_edit::local_root(session, device).is_ok();
    let snapshot = Snapshot::capture(&dev, &cmp, &pkg, fp, source, editable)?;
    Ok(Check {
        args,
        target,
        snapshot,
    })
}

impl Snapshot {
    fn capture(
        dev: &Device,
        cmp: &Component,
        pkg: &Package,
        fp: &Footprint,
        source: &'static str,
        editable: bool,
    ) -> ToolResult<Self> {
        let parts = dev
            .parts()
            .iter()
            .map(|p| p.mpn().as_str().to_owned())
            .collect();
        let mut pins = BTreeMap::new();
        for pad in pkg.pads().iter() {
            let name = pad.name().as_str();
            let mut maps = dev
                .pad_signal_map()
                .iter()
                .filter(|m| m.pad_uuid() == pad.uuid());
            let mapping = maps
                .next()
                .ok_or_else(|| conflict(format!("Missing device mapping for pad {name}.")))?;
            if maps.next().is_some() || pins.contains_key(name) {
                return Err(conflict(format!("Ambiguous pad {name}.")));
            }
            let signal = mapping
                .signal_uuid()
                .map(|id| {
                    cmp.signals()
                        .by_uuid(&id)
                        .ok_or_else(|| conflict(format!("Broken signal for pad {name}.")))
                })
                .transpose()?;
            let mut items = fp
                .pads()
                .iter()
                .filter(|p| p.package_pad_uuid() == Some(pad.uuid()));
            let copper = match (items.next(), items.next()) {
                (None, _) => Err(CopperIssue::MissingPhysicalPad),
                (_, Some(_)) => Err(CopperIssue::MultiplePhysicalPads),
                (Some(item), None) => {
                    let p = item.pad();
                    let angle = p.rotation().to_micro_deg();
                    if p.shape() == PadShape::Custom
                        || p.is_tht()
                        || p.component_side() != ComponentSide::Top
                        || angle % 90_000_000 != 0
                    {
                        Err(CopperIssue::UnsupportedGeometry)
                    } else {
                        Ok(Geometry {
                            rect: [
                                mm(p.position().x),
                                mm(p.position().y),
                                mm(p.width()),
                                mm(p.height()),
                            ],
                            turns: angle / 90_000_000,
                        })
                    }
                }
            };
            pins.insert(
                name.to_owned(),
                Pin {
                    signal: signal.map(|s| s.name().as_str().to_owned()),
                    role: signal.map(|s| s.role().to_str()),
                    required: signal.map(|s| s.is_required()),
                    copper,
                },
            );
        }
        if dev.pad_signal_map().len() != pins.len() {
            return Err(conflict("Device maps pads absent from its package."));
        }
        Ok(Self {
            device: dev.metadata().uuid(),
            footprint: fp.uuid(),
            source,
            editable,
            parts,
            pins,
        })
    }
}

impl Check {
    pub(crate) async fn run(self) -> ToolResult<ToolOutput> {
        tokio::task::spawn_blocking(move || self.compare())
            .await
            .map_err(|e| ToolError::internal(e.to_string()))?
    }

    fn compare(mut self) -> ToolResult<ToolOutput> {
        let root = directory(&self.target, false)?;
        let index = Index::load(&root)?;
        let file = format!(
            "analysis/part-{}-{}.json",
            self.snapshot.device, self.snapshot.footprint
        );
        let mut result = json!({"device":self.snapshot.device,"source":self.snapshot.source,"footprint":self.snapshot.footprint,
            "reference_path":file});
        let reference = if let Some(r) = self.args.reference.take() {
            r
        } else if self.args.save_reference {
            return Err(ToolError::invalid("Supply a reference to save."));
        } else if store::path(&root, &file)?.is_file() {
            serde_json::from_slice(&store::read(&root, &file, store::TEXT_LIMIT)?)?
        } else {
            // Keep the extraction step independent of the imported names and dimensions.
            result["status"] = json!("needs_reference");
            result["parts"] = json!(self.snapshot.parts);
            result["documents"] = json!(
                index
                    .documents
                    .values()
                    .filter(|e| self
                        .snapshot
                        .parts
                        .iter()
                        .any(|m| e.source.binds(m) || e.source.id.eq_ignore_ascii_case(m)))
                    .map(
                        |e| json!({"document":e.source.id,"pdf":e.source.pdf(),"sha256":e.sha256,
                    "revision":e.source.revision,"pages":e.pages})
                    )
                    .collect::<Vec<_>>()
            );
            return Ok(ToolOutput::new("No saved reference. Read the selected datasheet with docs_query and supply independent evidence.",result)?.partial());
        };
        let doc = super::original(&root, &index, &reference.document, &reference.sha256)?;
        let out = self.snapshot.evaluate(&reference, doc, result)?;
        if self.args.save_reference {
            store::write(&root, &file, &serde_json::to_vec_pretty(&reference)?, false)?;
        }
        Ok(out)
    }
}

impl Reference {
    pub(crate) fn review(
        &self,
        citation: &super::Citation,
        variant: &str,
        native: &foilfern_import::easyeda::NativePart,
    ) -> ToolResult<ToolOutput> {
        let doc = &citation.0;
        if self.variant != variant || self.document != doc.source.id || self.sha256 != doc.sha256 {
            return Err(conflict(
                "Reference and creation must cite the same variant and original PDF.",
            ));
        }
        let fp = native
            .package
            .footprints()
            .get(0)
            .ok_or_else(|| ToolError::internal("Generated device has no footprint."))?;
        let snapshot = Snapshot::capture(
            &native.device,
            &native.component,
            &native.package,
            fp,
            "preview",
            false,
        )?;
        let result = json!({"device":snapshot.device,"footprint":snapshot.footprint,"source":snapshot.source});
        snapshot.evaluate(self, doc, result)
    }
}

impl Snapshot {
    fn compare_copper(
        &self,
        r: &Reference,
        result: &mut Value,
        differences: &mut Vec<Value>,
        unchecked: &mut Vec<Value>,
    ) -> ToolResult<(usize, BTreeMap<String, Value>)> {
        let mut patch = BTreeMap::new();
        let mut checked_pads = 0;
        if let Some(pattern) = &r.land_pattern {
            let turns = pattern.rotation_deg / 90;
            let tolerance = length(pattern.tolerance_mm)?.to_nm();
            if pattern.rotation_deg % 90 != 0
                || pattern.tolerance_mm < 0.
                || pattern.pads.is_empty()
            {
                return Err(ToolError::invalid(
                    "Expected quarter turns, non-negative tolerance and a nonempty copper reference.",
                ));
            }
            for (name, expected) in &pattern.pads {
                if !r.pins.contains_key(name)
                    || length(expected[2])?.to_nm() <= 0
                    || length(expected[3])?.to_nm() <= 0
                {
                    return Err(ToolError::invalid(
                        "Dimensioned pads need a pin mapping and positive copper dimensions.",
                    ));
                }
                let Some(pin) = self.pins.get(name) else {
                    continue;
                };
                match pin.copper {
                    Err(CopperIssue::MissingPhysicalPad) => continue,
                    Err(kind) => unchecked.push(json!({"pad":name,"kind":kind})),
                    Ok(geometry) => {
                        let actual = geometry.in_drawing(turns);
                        let mut fields = Vec::new();
                        let mut proposed = actual;
                        for (i, key) in ["x", "y", "width", "height"].iter().enumerate() {
                            if length(actual[i])?
                                .to_nm()
                                .abs_diff(length(expected[i])?.to_nm())
                                > tolerance as u64
                            {
                                fields.push(key);
                                proposed[i] = expected[i];
                            }
                        }
                        checked_pads += 1;
                        if !fields.is_empty() {
                            differences.push(json!({"pad":name,"kind":"copper","fields":fields,"actual":actual,"expected":expected,"page":pattern.page}));
                            patch.insert(name.clone(), geometry.in_native(proposed, turns));
                        }
                    }
                }
            }
            for number in r.pins.keys().filter(|n| !pattern.pads.contains_key(*n)) {
                unchecked.push(json!({"pad":number,"kind":"no_dimensions"}));
            }
            result["copper"] = json!({"checked":checked_pads,"rotation_deg":pattern.rotation_deg,
                "page":pattern.page,"tolerance_mm":pattern.tolerance_mm});
        } else {
            unchecked.push(json!({"kind":"no_land_pattern"}));
        }
        Ok((checked_pads, patch))
    }

    fn evaluate(
        &self,
        r: &Reference,
        doc: &super::catalog::Entry,
        mut result: Value,
    ) -> ToolResult<ToolOutput> {
        if r.mpn.trim().is_empty() || !self.parts.contains(&r.mpn) {
            return Err(conflict(
                "Reference MPN does not match an exact orderable part on this device.",
            ));
        }
        if r.variant.trim().is_empty()
            || r.pins.is_empty()
            || r.pin_pages.is_empty()
            || r.pins.iter().any(|(n, s)| {
                n.trim().is_empty() || s.as_ref().is_some_and(|s| s.trim().is_empty())
            })
            || r.pin_pages
                .iter()
                .copied()
                .chain(r.land_pattern.iter().map(|p| p.page))
                .any(|p| !(1..=doc.pages).contains(&p))
        {
            return Err(ToolError::invalid(
                "Supply a variant, named pins and valid original PDF pages.",
            ));
        }
        let mut differences = Vec::new();
        let mut unchecked = Vec::new();
        let mut matched = 0;
        for (number, expected) in &r.pins {
            match self.pins.get(number) {
                None => {
                    differences.push(json!({"pad":number,"kind":"missing_pad","expected":expected}))
                }
                Some(pin) if &pin.signal != expected => differences.push(
                    json!({"pad":number,"kind":"signal","expected":expected,"actual":pin.signal}),
                ),
                Some(_) => matched += 1,
            }
        }
        for (number, pin) in &self.pins {
            if !r.pins.contains_key(number) {
                unchecked
                    .push(json!({"pad":number,"kind":"absent_from_reference","signal":pin.signal}));
            }
            if matches!(pin.copper, Err(CopperIssue::MissingPhysicalPad)) {
                differences.push(json!({"pad":number,"kind":"missing_physical_pad"}));
            }
        }
        let (checked_pads, patch) =
            self.compare_copper(r, &mut result, &mut differences, &mut unchecked)?;
        if !doc.source.binds(&r.mpn) && !doc.source.id.eq_ignore_ascii_case(&r.mpn) {
            unchecked.push(json!({"kind":"no_exact_document_binding","parts":doc.source.parts}));
        }
        let status = if !differences.is_empty() {
            "differences"
        } else if !unchecked.is_empty() {
            "incomplete"
        } else {
            "matches_reference"
        };
        result["status"] = json!(status);
        result["evidence"] = json!({"document":r.document,"sha256":r.sha256,"pdf":doc.source.pdf(),"revision":doc.source.revision,
            "variant":r.variant,"mpn":r.mpn,"pin_pages":r.pin_pages,"notes":r.notes});
        result["pins"] =
            json!({"matched":matched,"expected":r.pins.len(),"package":self.pins.len()});
        result["differences"] = json!(differences);
        result["unchecked"] = json!(unchecked);
        result["scope"] = json!(
            "Pad-to-signal names and specified top SMT copper centers and sizes only. No verification of transcription, variant choice, symbol artwork, electrical intent, pad shape, mask, paste or 3D model."
        );
        if self.editable
            && matched == self.pins.len()
            && matched == r.pins.len()
            && unchecked.is_empty()
            && !patch.is_empty()
        {
            result["library_edit_preview"] =
                json!({"device":self.device,"footprint":self.footprint,"pads":patch});
        }
        let mut out = ToolOutput::new(
            format!(
                "{status}. {matched}/{} pin names matched, {checked_pads} copper pads compared, {} differences.",
                r.pins.len(),
                differences.len()
            ),
            result,
        )?;
        if out.result["library_edit_preview"].is_object() {
            out=out.warn("Review copper changes and resulting mask and paste apertures before applying any preview.");
        }
        if status != "matches_reference" {
            out = out.partial();
        }
        if self
            .pins
            .values()
            .all(|p| p.role == Some("passive") && p.required == Some(false))
        {
            out = out
                .warn("Every signal is passive and optional. Review electrical intent separately.");
        }
        Ok(out)
    }
}
