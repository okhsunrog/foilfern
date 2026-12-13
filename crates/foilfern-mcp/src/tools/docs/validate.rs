//! Compare reviewed, page-cited observations against a snapshot of native CAD.
//! The caller interprets drawings and tables. Do not derive expected pin names
//! or dimensions from the device being tested, or silently pick a package variant.

use super::{
    BTreeMap, BTreeSet, Deserialize, Index, JsonSchema, Serialize, Session, Target, ToolError,
    ToolOutput, ToolResult, Value, conflict, directory, json, store,
};
use crate::{resolve::required_uuid, tools::library::ElementSource};
use foilfern_core::{
    library::{
        LibraryBaseElement,
        cmp::Component,
        dev::Device,
        pkg::{Footprint, Package},
    },
    types::Uuid,
};
use std::{path::Path, sync::Arc};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Device UUID from parts_acquire. Embedded project elements take priority.
    device: Option<String>,
    /// Check 1–64 devices together, with optional per-item reference and footprint.
    /// Omit the top-level device, footprint and reference for this form.
    devices: Option<Vec<Selector>>,
    /// Existing project directory containing docs, defaults to the open project.
    directory: Option<String>,
    /// Required for packages with more than one footprint.
    footprint: Option<String>,
    /// Independently transcribed evidence. Omit to replay docs/analysis/part-<device>-<footprint>.json.
    reference: Option<Reference>,
    /// Save supplied evidence for replay, including inline references in devices.
    /// Writes are independent. Never replaces different bytes. Bare selectors stay read-only.
    #[serde(default)]
    save_reference: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum Selector {
    /// Device UUID for a package with exactly one footprint.
    Device(String),
    /// Select a specific footprint when there are alternatives.
    Footprint { device: String, footprint: String },
    /// Compare newly transcribed evidence. Use save_reference on the whole
    /// request to keep the supplied records. Omit footprint for a single choice.
    WithReference {
        device: String,
        footprint: Option<String>,
        reference: Box<Reference>,
    },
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

mod copper;
use copper::{CopperIssue, Geometry, Pattern};

struct Pin {
    signal: Option<String>,
    role: Option<&'static str>,
    required: Option<bool>,
    copper: Result<Vec<Geometry>, CopperIssue>,
}

pub(crate) struct Check {
    target: Target,
    mode: Mode,
}

enum Mode {
    One {
        snapshot: Snapshot,
        reference: Option<Box<Reference>>,
        save: bool,
    },
    Many {
        rows: Vec<Selected>,
        save: bool,
    },
}

struct Selected {
    device: Uuid,
    footprint: Option<Uuid>,
    snapshot: ToolResult<Snapshot>,
    reference: Option<Box<Reference>>,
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
    let target = super::lookup_target(session, args.directory.as_deref())?;
    let mode = match (args.device, args.devices) {
        (Some(id), None) => {
            let device = required_uuid(&id, "device")?;
            let footprint = args
                .footprint
                .as_deref()
                .map(|id| required_uuid(id, "footprint"))
                .transpose()?;
            Mode::One {
                snapshot: resolve(session, device, footprint)?,
                reference: args.reference.map(Box::new),
                save: args.save_reference,
            }
        }
        (None, Some(ids))
            if (1..=64).contains(&ids.len())
                && args.footprint.is_none()
                && args.reference.is_none() =>
        {
            let mut seen = BTreeSet::new();
            let mut rows = Vec::with_capacity(ids.len());
            for selector in ids {
                let (name, footprint, reference) = match selector {
                    Selector::Device(id) => (id, None, None),
                    Selector::Footprint { device, footprint } => (device, Some(footprint), None),
                    Selector::WithReference {
                        device,
                        footprint,
                        reference,
                    } => (device, footprint, Some(reference)),
                };
                let footprint = footprint
                    .as_deref()
                    .map(|id| required_uuid(id, "footprint"))
                    .transpose()?;
                let device = required_uuid(&name, "device")?;
                let snapshot = resolve(session, device, footprint);
                let footprint = snapshot.as_ref().ok().map(|s| s.footprint).or(footprint);
                if !seen.insert((device, footprint)) {
                    return Err(ToolError::invalid(format!(
                        "Duplicate device and footprint for {device}."
                    )));
                }
                rows.push(Selected {
                    device,
                    footprint,
                    snapshot,
                    reference,
                });
            }
            if args.save_reference && !rows.iter().any(|r| r.reference.is_some()) {
                return Err(ToolError::invalid(
                    "Supply at least one device reference to save.",
                ));
            }
            Mode::Many {
                rows,
                save: args.save_reference,
            }
        }
        _ => {
            return Err(ToolError::invalid(
                "Supply a device, or 1 to 64 devices with any footprint and reference on each selection.",
            ));
        }
    };
    Ok(Check { target, mode })
}

fn resolve(session: &Session, device: Uuid, footprint: Option<Uuid>) -> ToolResult<Snapshot> {
    let src = ElementSource::new(session);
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
    let fp = match footprint {
        Some(id) => pkg.footprints().by_uuid(&id),
        None if pkg.footprints().len() == 1 => pkg.footprints().iter().next(),
        None => return Err(ToolError::invalid("Select a footprint UUID.")),
    }
    .ok_or_else(|| ToolError::not_found("Missing footprint."))?;
    let editable =
        source == "workspace" && crate::tools::library_edit::local_root(session, device).is_ok();
    Snapshot::capture(&dev, &cmp, &pkg, fp, source, editable)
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
            let copper = Geometry::capture(fp, pad.uuid());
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

    fn compare(self) -> ToolResult<ToolOutput> {
        let root = directory(&self.target, false)?;
        let index = Arc::new(Index::load(&root)?);
        match self.mode {
            Mode::One {
                snapshot,
                reference,
                save,
            } => snapshot.compare(&root, &index, reference.map(|r| *r), save),
            Mode::Many { rows, save } => compare_many(rows, &root, &index, save),
        }
    }
}

fn compare_many(
    rows: Vec<Selected>,
    root: &Path,
    index: &Arc<Index>,
    save: bool,
) -> ToolResult<ToolOutput> {
    let total = rows.len();
    let mut results = Vec::with_capacity(total);
    let mut counts = BTreeMap::<String, usize>::new();
    let mut warnings = Vec::new();
    let mut saved = Vec::new();
    let mut supplied = false;
    for row in rows {
        let inline = row.reference.is_some();
        supplied |= inline;
        let persist = save && inline;
        let value = match row
            .snapshot
            .and_then(|s| s.compare(root, index, row.reference.map(|r| *r), persist))
        {
            Ok(out) => {
                if persist {
                    saved.push(out.result["reference_path"].clone());
                }
                warnings.extend(
                    out.warnings
                        .into_iter()
                        .map(|w| format!("{}: {w}", row.device)),
                );
                out.result
            }
            Err(error) => json!({
                "device":row.device,"footprint":row.footprint, "status":"failed",
                "error":{"kind":error.kind, "message":error.message}
            }),
        };
        let status = value["status"]
            .as_str()
            .ok_or_else(|| ToolError::internal("Missing validation status."))?;
        *counts.entry(status.to_owned()).or_default() += 1;
        results.push(value);
    }
    let matched = counts.get("matches_reference").copied().unwrap_or_default();
    let mut result = json!({"total":total,"counts":counts,"results":results});
    if save {
        result["saved_references"] = json!(saved);
    }
    let kind = if supplied {
        "references"
    } else {
        "saved references"
    };
    let output = ToolOutput::new(
        format!("{matched}/{total} devices match their {kind}."),
        result,
    )?
    .warnings(warnings);
    Ok(if matched == total {
        output
    } else {
        output.partial()
    })
}

impl Snapshot {
    fn compare(
        &self,
        root: &Path,
        index: &Arc<Index>,
        reference: Option<Reference>,
        save: bool,
    ) -> ToolResult<ToolOutput> {
        let file = format!("analysis/part-{}-{}.json", self.device, self.footprint);
        let mut result = json!({"device":self.device,"source":self.source,"footprint":self.footprint,
            "reference_path":file});
        let reference = if let Some(r) = reference {
            r
        } else if save {
            return Err(ToolError::invalid("Supply a reference to save."));
        } else if store::path(root, &file)?.is_file() {
            serde_json::from_slice(&store::read(root, &file, store::TEXT_LIMIT)?)?
        } else {
            // Keep the extraction step independent of the imported names and dimensions.
            result["status"] = json!("needs_reference");
            result["parts"] = json!(self.parts);
            result["documents"] = json!(
                index
                    .documents
                    .values()
                    .filter(|e| self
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
        let citation = super::Citation::new(
            root.to_owned(),
            Arc::clone(index),
            &reference.document,
            &reference.sha256,
        )?;
        let out = self.evaluate(&reference, &citation, result)?;
        if save {
            store::write(
                &citation.root,
                &file,
                &serde_json::to_vec_pretty(&reference)?,
                false,
            )?;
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
        let doc = &citation.doc;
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
        snapshot.evaluate(self, citation, result)
    }
}

impl Snapshot {
    fn evaluate(
        &self,
        r: &Reference,
        citation: &super::Citation,
        mut result: Value,
    ) -> ToolResult<ToolOutput> {
        let doc = &citation.doc;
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
            self.compare_copper(r, citation, &mut result, &mut differences, &mut unchecked)?;
        if !citation.binds(&r.mpn) {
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
            "Pad-to-signal names, specified top SMT copper centers and sizes, and any listed exact joined outlines. No verification of transcription, variant choice, symbol artwork, electrical intent, other pad shapes, mask, paste or 3D model."
        );
        if self.editable
            && matched == self.pins.len()
            && matched == r.pins.len()
            && unchecked.is_empty()
            && !patch.is_empty()
            && patch.len() == differences.len()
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
