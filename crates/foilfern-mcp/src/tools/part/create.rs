//! Review and install a native device when a supplier has no CAD. The
//! original is checked on both calls. No pending state is kept in the server.
use super::{
    FilePath, Library, LibraryBaseElement, Session, ToolError, ToolOutput, ToolResult, library,
    preview,
};
use crate::tools::docs;
use foilfern_core::{
    fileio::{FileSystem, RestoreMode, TransactionalDirectory, TransactionalFileSystem},
    rule_check::Severity,
    workspace::ElementKind,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

mod build;
mod grid;
mod lands;
mod template;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// Existing project directory containing docs, defaults to the open project.
    directory: Option<String>,
    /// Document ID, PDF hash and original page numbers from docs_query.
    document: String,
    sha256: String,
    pages: BTreeSet<u32>,
    manufacturer: String,
    mpn: String,
    /// Exact package or drawing identifier.
    variant: String,
    /// Ball grid or explicit footprint. Supply exactly one.
    #[serde(skip_serializing_if = "Option::is_none")]
    grid: Option<grid::Grid>,
    /// Top-view land rows for leaded packages, modules and exposed pads.
    #[serde(skip_serializing_if = "Option::is_none")]
    footprint: Option<lands::Footprint>,
    /// Designator prefix, defaults to U.
    #[serde(skip_serializing_if = "Option::is_none")]
    prefix: Option<String>,
    /// Reuse vector artwork and pin positions from a local symbol.
    /// Signal side and ordering affect only the default box symbol.
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol_template: Option<template::Template>,
    /// Physical pads intentionally left without a signal or schematic pin.
    /// Same notation as signals[].pads. For missing balls use grid.omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    no_connect: Option<String>,
    /// One pin per logical signal. List in top-to-bottom order on each side.
    signals: Vec<Group>,
    /// Optional independent part_validate reference. If supplied, only a
    /// complete match on pins and copper enables installation.
    #[serde(skip_serializing_if = "Option::is_none")]
    reference: Option<docs::validate::Reference>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Side {
    Left,
    Right,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Group {
    name: String,
    /// Comma-separated pads, numeric ranges (1:8) or ball rectangles (A1:B9).
    pads: String,
    side: Side,
    /// passive, power, input, output, inout or opendrain. Choose from the datasheet.
    role: String,
    /// Explicit circuit connection requirement for ERC.
    required: bool,
    #[serde(default)]
    negated: bool,
}

/// Use exactly the apply object from part_create_preview.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Review {
    spec: Spec,
    digest: String,
}

/// Install one reviewed spec and digest, or a list of complete reviews.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    spec: Option<Spec>,
    digest: Option<String>,
    /// One to 64 part_create_preview.result.apply objects in input order.
    /// Omit the top-level spec and digest when using this form.
    parts: Option<Vec<Review>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Preview,
    Install,
    InstallBatch,
}

pub(crate) struct Batch<T> {
    action: Action,
    items: Vec<T>,
}

impl Action {
    fn context(self, index: usize, mut error: ToolError) -> ToolError {
        if self == Self::InstallBatch {
            error.message = format!("parts[{index}]: {}", error.message);
        }
        error
    }
}

pub(crate) struct Request {
    data: FilePath,
    target: docs::Target,
    spec: Spec,
    digest: Option<String>,
    artwork: Option<template::Artwork>,
}

fn conflict(message: impl Into<String>) -> ToolError {
    ToolError::new(crate::ErrorKind::Conflict, message)
}
fn hash(data: &impl Serialize) -> ToolResult<String> {
    Ok(fingerprint(&serde_json::to_vec(data)?))
}

fn fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn capture(session: &Session, spec: Spec, digest: Option<String>) -> ToolResult<Request> {
    Ok(Request {
        data: session.workspace()?.data_path().clone(),
        target: docs::target(session, spec.directory.as_deref())?,
        artwork: spec
            .symbol_template
            .as_ref()
            .map(|t| t.capture(session, &spec.signals))
            .transpose()?,
        spec,
        digest,
    })
}

pub(crate) fn capture_preview(session: &Session, spec: Spec) -> ToolResult<Batch<Request>> {
    Ok(Batch {
        action: Action::Preview,
        items: vec![capture(session, spec, None)?],
    })
}

pub(crate) fn capture_apply(session: &Session, args: Apply) -> ToolResult<Batch<Request>> {
    let (action, reviews) = match (args.spec, args.digest, args.parts) {
        (Some(spec), Some(digest), None) => (Action::Install, vec![Review { spec, digest }]),
        (None, None, Some(parts)) if (1..=64).contains(&parts.len()) => {
            (Action::InstallBatch, parts)
        }
        _ => {
            return Err(ToolError::invalid(
                "Supply one reviewed spec and digest, or parts with 1 to 64 complete reviews.",
            ));
        }
    };
    let items = reviews
        .into_iter()
        .enumerate()
        .map(|(i, r)| capture(session, r.spec, Some(r.digest)).map_err(|e| action.context(i, e)))
        .collect::<ToolResult<_>>()?;
    Ok(Batch { action, items })
}

pub(crate) struct Prepared {
    data: FilePath,
    native: build::Built,
    output: ToolOutput,
}

fn checks(element: &impl LibraryBaseElement, list: &mut Vec<Value>) -> ToolResult<()> {
    for check in element.run_checks()? {
        let msg = check.to_message();
        if msg.severity() == Severity::Error {
            return Err(ToolError::invalid(format!(
                "{}: {}",
                element.metadata().name().as_str(),
                msg.message()
            )));
        }
        list.push(json!({
            "element":element.metadata().name().as_str(),
            "severity":format!("{:?}",msg.severity()),
            "message":msg.message()
        }));
    }
    Ok(())
}

impl Batch<Request> {
    pub(crate) async fn prepare(self) -> ToolResult<Batch<Prepared>> {
        tokio::task::spawn_blocking(move || {
            let action = self.action;
            let items = self
                .items
                .into_iter()
                .enumerate()
                .map(|(i, r)| r.build().map_err(|e| action.context(i, e)))
                .collect::<ToolResult<_>>()?;
            Ok(Batch { action, items })
        })
        .await
        .map_err(|e| ToolError::internal(e.to_string()))?
    }
}

impl Request {
    fn build(self) -> ToolResult<Prepared> {
        let spec = self.spec;
        if [&spec.manufacturer, &spec.mpn, &spec.variant]
            .iter()
            .any(|v| v.trim().is_empty() || v.trim() != v.as_str())
        {
            return Err(ToolError::invalid(
                "Supply exact nonempty manufacturer, MPN and package variant.",
            ));
        }
        let citation = docs::cited_pdf(&self.target, &spec.document, &spec.sha256, &spec.pages)?;
        let url = citation.url();
        let bound = citation.binds(&spec.mpn);
        let digest = hash(&(
            if spec.grid.is_some() {
                "grid-v1"
            } else {
                "lands-v1"
            },
            self.data.to_native(),
            self.target.root_path(),
            &spec,
            &url,
            bound,
        ))?;
        let digest = match &self.artwork {
            Some(template) => hash(&(&digest, &template.sha256, template.source))?,
            None => digest,
        };
        if self.digest.as_ref().is_some_and(|d| *d != digest) {
            return Err(conflict(
                "Creation request, workspace or source changed. Preview again.",
            ));
        }
        let key = hash(&(spec.manufacturer.to_uppercase(), spec.mpn.to_uppercase()))?;
        let family = if spec.grid.is_some() {
            "FoilfernGrid"
        } else {
            "FoilfernLands"
        };
        let native = build::build(
            &spec,
            &format!("{family}/v1/{key}"),
            url,
            self.artwork.as_ref(),
        )?;
        let part = &native.part;
        let mut messages = Vec::new();
        checks(&part.symbol, &mut messages)?;
        checks(&part.component, &mut messages)?;
        checks(&part.package, &mut messages)?;
        checks(&part.device, &mut messages)?;
        let id = part.device.metadata().uuid();
        let mut output = ToolOutput::new(
            format!(
                "{}: {} signals, {} package pads. Review pinout and top copper against the cited PDF.",
                spec.mpn,
                spec.signals.len(),
                native.mapping.len()
            ),
            json!({
                "device":id, "symbol":part.symbol.metadata().uuid(),
                "component":part.component.metadata().uuid(), "package":part.package.metadata().uuid(),
                "mpn":spec.mpn, "variant":spec.variant,
                "signal_count":spec.signals.len(), "pad_count":native.mapping.len(),
                "physical_pad_count":native.physical_count, "stencil_window_count":native.window_count,
                "mask_window_count":native.mask_count,
                "no_connect":native.mapping.iter().filter_map(|(n,s)|s.is_none().then_some(n)).collect::<Vec<_>>(),
                "installed":false, "checks":messages,
                "assumptions":{
                    "courtyard_margin_mm":0.25, "step_model":false
                }
            }),
        )?;
        if let Some(grid) = &spec.grid {
            output.result["ball_count"] = json!(native.mapping.len());
            output.result["assumptions"]["pitch_axes"] =
                json!("uniform, first row at top, column 1 at left");
            if let Some(aperture) = grid.paste_mm {
                output.result["paste_diameter_mm"] = json!(aperture);
            } else {
                output.result["assumptions"]["paste"] = json!("automatic");
            }
        } else {
            output.result["assumptions"]["axes"] = json!("top view, center of body, positive Y up");
            if native.window_count != 0 {
                output = output.warn("Stencil windows use separate top paste polygons. Check the paste export after any edit to pad positions or sizes.");
            }
        }
        if let Some(artwork) = &self.artwork {
            output.result["symbol_template"] = json!({"uuid":artwork.id,"name":artwork.name,"sha256":artwork.sha256,"source":artwork.source});
        }
        if !bound {
            output = output.warn(
                "The index has no exact MPN binding. Verify the order table and bind the MPN with docs_sync before part_validate.",
            );
        }
        let mut approved = true;
        if let Some(reference) = &spec.reference {
            let comparison = reference.review(&citation, &spec.variant, part)?;
            approved = comparison.result["status"] == "matches_reference";
            if !approved && self.digest.is_some() {
                return Err(conflict(
                    "Generated part did not pass the independent reference check.",
                ));
            }
            if !approved {
                output.summary = format!("Installation blocked. {}", comparison.summary);
                output = output.partial();
            }
            output = output.warnings(comparison.warnings);
            output.result["validation"] = comparison.result;
        }
        if self.digest.is_none() {
            let artwork = preview::artwork(part, Some(&native.labels))?;
            output.result["mapping"] = json!(native.mapping);
            output.result["images"] = json!(["symbol", "footprint_top"]);
            if approved {
                output.result["apply"] = json!(Review { spec, digest });
            }
            output = output
                .image(artwork.symbol_image)
                .image(artwork.package_image);
        }
        Ok(Prepared {
            data: self.data,
            native,
            output,
        })
    }
}

impl Batch<Prepared> {
    pub(crate) fn finish(mut self, session: &Session) -> ToolResult<ToolOutput> {
        let ws = session.workspace()?;
        if self.items.iter().any(|item| ws.data_path() != &item.data) {
            return Err(conflict("Workspace changed during part creation."));
        }
        if self.action != Action::Preview {
            library::rescan(ws)?;
        }
        let db = ws.library_db();
        let mut seen = BTreeSet::new();
        for (i, item) in self.items.iter().enumerate() {
            let part = &item.native.part;
            let id = part.device.metadata().uuid();
            for (kind, uuid) in [
                (ElementKind::Device, id),
                (ElementKind::Component, part.component.metadata().uuid()),
                (ElementKind::Package, part.package.metadata().uuid()),
                (ElementKind::Symbol, part.symbol.metadata().uuid()),
            ] {
                if !seen.insert(uuid) {
                    return Err(self.action.context(
                        i,
                        conflict(format!("Repeated element {uuid} in this request.")),
                    ));
                }
                if db.latest(kind, uuid)?.is_some() {
                    return Err(self.action.context(i, conflict(format!(
                        "Element {uuid} already exists. Reuse device {id} or review the existing library."
                    ))));
                }
            }
        }
        if self.action == Action::Preview {
            return self.into_output();
        }
        let root = ws.local_libraries_path().path_to("CreatedParts.lplib");
        let path = root.as_path();
        if path.ancestors().any(|p| p.is_symlink())
            || [
                "sym",
                "cmp",
                "pkg",
                "dev",
                "cmpcat",
                "pkgcat",
                ".lock",
                ".backup",
                ".autosave",
            ]
            .iter()
            .any(|dir| path.join(dir).is_symlink())
        {
            return Err(conflict("Expected a local library without symbolic links."));
        }
        if path.join(".backup").exists() || path.join(".autosave").exists() {
            return Err(conflict(
                "Resolve library recovery data before installing a device.",
            ));
        }
        let existing = root.is_existing_dir();
        let fs = Arc::new(TransactionalFileSystem::open(
            &root,
            true,
            RestoreMode::Abort,
            None,
        )?);
        let mut directory = TransactionalDirectory::new(Arc::clone(&fs), "");
        let mut create = if existing {
            Library::open(directory.subdir(""))?;
            if !fs.check_for_modifications()?.is_empty() {
                return Err(conflict("Migrate the library before creating a device."));
            }
            None
        } else {
            Some(Library::new(build::metadata(
                foilfern_core::types::Uuid::new_random(),
                "Created Parts",
                "Parts created from reviewed datasheets.",
            )?)?)
        };
        for (i, item) in self.items.iter_mut().enumerate() {
            item.stage(&mut directory, create.take())
                .map_err(|e| self.action.context(i, e))?;
        }
        let output = self.into_output()?;
        fs.save()?;
        match library::rescan(ws) {
            Ok(scan) => Ok(output.warnings(scan.warning())),
            Err(e) => Ok(output
                .partial()
                .warn(format!("Installed but library scan failed: {e}"))),
        }
    }

    fn into_output(self) -> ToolResult<ToolOutput> {
        let mut parts = Vec::new();
        let mut warnings = Vec::new();
        for (i, item) in self.items.into_iter().enumerate() {
            if self.action != Action::InstallBatch {
                return Ok(item.output);
            }
            warnings.extend(
                item.output
                    .warnings
                    .into_iter()
                    .map(|w| format!("parts[{i}]: {w}")),
            );
            parts.push(item.output.result);
        }
        Ok(ToolOutput::new(
            format!("Installed {} devices in Created Parts.", parts.len()),
            json!({"installed":true, "parts":parts}),
        )?
        .warnings(warnings))
    }
}

impl Prepared {
    fn stage(
        &mut self,
        directory: &mut TransactionalDirectory,
        create: Option<Library>,
    ) -> ToolResult<()> {
        let part = &mut self.native.part;
        part.stage(directory, create)
            .map_err(|e| conflict(e.to_string()))?;
        stage_category(directory, &mut self.native.component_category)?;
        stage_category(directory, &mut self.native.package_category)?;
        let id = part.device.metadata().uuid();
        let selected = part
            .device
            .parts()
            .iter()
            .next()
            .ok_or_else(|| ToolError::internal("Generated device lost its part."))?;
        self.output.result["installed"] = json!(true);
        self.output.result["add_component"] =
            json!({"part":id,"selected_part":super::part_details(selected)});
        self.output.summary = format!(
            "Created {} in Created Parts ({id}).",
            part.device.metadata().name().as_str()
        );
        Ok(())
    }
}

fn stage_category<C: LibraryBaseElement>(
    directory: &mut TransactionalDirectory,
    category: &mut C,
) -> ToolResult<()> {
    let id = category.metadata().uuid();
    let kind = C::SHORT_ELEMENT_NAME;
    let mut dest = directory.subdir(&format!("{kind}/{id}"));
    if directory.dirs(kind).contains(&id.to_string()) {
        if C::open(dest)?.metadata().uuid() != id {
            return Err(conflict(format!("Unexpected category in {kind}/{id}.")));
        }
    } else {
        category.save_to(&mut dest)?;
    }
    Ok(())
}
