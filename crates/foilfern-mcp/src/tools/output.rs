//! Checks and outputs: `erc_run`, `drc_run`, `export_fabrication`,
//! `export_bom`, `export_pick_place`, `export_netlist`, `jobs_list`,
//! `jobs_run`, `render`.
//!
//! Output files default to `<project>/output/<version>/...` like the
//! default output jobs of upstream; tools return the written paths.
//! `drc_run`, `export_fabrication` and `jobs_run` rebuild planes and air
//! wires first (derived data outside the undo history, like upstream).

mod erc;
mod jobs;
mod plan;
pub use jobs::{
    JobsConfigureArgs, JobsListArgs, configure as jobs_configure, list as jobs_list_with,
};

use foilfern_core::export::{BomCsvWriter, PickPlaceSides, Timestamp};
use foilfern_core::fileio::FilePath;
use foilfern_core::job::OutputJobKind;
use foilfern_core::project::board::{
    BoardFabricationOutputSettings, ExportInfo, export_d356_netlist, export_fabrication_data,
    export_pick_place_csv,
};
use foilfern_core::project::erc::{ErcMessage, run_erc};
use foilfern_core::project::schematic::Schematic;
use foilfern_core::project::{
    AssemblyVariantId, BomGenerator, OutputJobEvent, OutputJobRunner, Project,
};
use foilfern_core::rule_check::Severity;
use foilfern_core::types::{Layer, Point};
use foilfern_editor::routing_validation::{drc_objects, long_nets, spare_traces};
use foilfern_scene::foilfern_canvas::kurbo::Affine;
use foilfern_scene::{BoardSide, RenderOptions, RenderSize, SchematicScene};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve;
use crate::session::{Session, absolute_path};
use crate::tools::routing::{long_net_warning, spare_copper_warning};
use crate::units::PointMm;
use crate::views;

/// Arguments of `erc_run`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ErcArgs {
    /// Also list approved (ignored) messages (default false).
    #[serde(default)]
    pub include_approved: bool,
}

/// Arguments of `export_fabrication`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportFabricationArgs {
    /// Board name, index or UUID (default: first board).
    #[serde(default)]
    pub board: Option<String>,
    /// Output directory (default: the board's fabrication output settings,
    /// normally `<project>/output/<version>/gerber/`).
    #[serde(default)]
    pub output_dir: Option<String>,
}

/// Arguments of `export_bom`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportBomArgs {
    /// Board name, index or UUID: BOM of the devices on this board;
    /// default: the first board, or generic BOM if the project has no boards.
    #[serde(default)]
    pub board: Option<String>,
    /// Export all schematic components without board package information.
    /// Cannot be combined with board.
    #[serde(default)]
    pub schematic_only: bool,
    /// Additional CSV attribute columns, appended to project settings.
    /// A [] suffix selects per-part attributes, e.g. LCSC[].
    #[serde(default)]
    pub additional_attributes: Vec<String>,
    /// Assembly variant name or UUID (default: the first one).
    #[serde(default)]
    pub assembly_variant: Option<String>,
    /// Output CSV file (default `<project>/output/<version>/<project>_BOM-<variant>.csv`).
    #[serde(default)]
    pub output: Option<String>,
}

/// Board side argument.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SideArg {
    /// Top side.
    #[default]
    Top,
    /// Bottom side.
    Bottom,
    /// Both sides.
    Both,
}

/// Arguments of `export_pick_place`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportPickPlaceArgs {
    /// Board name, index or UUID (default: first board).
    #[serde(default)]
    pub board: Option<String>,
    /// Assembly variant name or UUID (default: the first one).
    #[serde(default)]
    pub assembly_variant: Option<String>,
    /// Board side(s) (default both).
    #[serde(default)]
    pub side: Option<SideArg>,
    /// Output CSV file (default `<project>/output/<version>/assembly/<project>_PnP-<side>.csv`).
    #[serde(default)]
    pub output: Option<String>,
}

/// Arguments of `export_netlist`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportNetlistArgs {
    /// Board name, index or UUID (default: first board).
    #[serde(default)]
    pub board: Option<String>,
    /// Output file (default `<project>/output/<version>/<project>_netlist.d356`).
    #[serde(default)]
    pub output: Option<String>,
}

/// What to render.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RenderTarget {
    /// A schematic page.
    #[default]
    Schematic,
    /// A board side.
    Board,
}

/// Arguments of `render`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenderArgs {
    /// "schematic" or "board". Defaults to board when board, side or
    /// copper_layer or show_values is present.
    #[serde(default)]
    pub target: Option<RenderTarget>,
    /// Schematic page name, index or UUID (default: first page).
    #[serde(default)]
    pub schematic: Option<String>,
    /// Board name, index or UUID (default: first board).
    #[serde(default)]
    pub board: Option<String>,
    /// View from top (default), bottom (mirrored), or both (visible-layer overlay viewed from top).
    #[serde(default)]
    pub side: Option<SideArg>,
    /// Show one board copper layer (e.g. top_cu, in1_cu, bot_cu) with
    /// its pads, vias and drills. The viewing side is independent of the
    /// selected layer. Incompatible with a schematic or side:both.
    pub copper_layer: Option<String>,
    /// Show both component value layers. Defaults to hiding nonprinted
    /// value layers. Only available in board views without copper_layer.
    pub show_values: Option<bool>,
    /// Image width in pixels (default 1600, max 4096).
    #[serde(default)]
    pub width: Option<u32>,
    /// Image height in pixels (default 1200, max 4096).
    #[serde(default)]
    pub height: Option<u32>,
    /// Crop to a rectangle in native sheet or board millimeters. Use the
    /// same coordinates on both sides of the board.
    pub image_region: Option<SchematicRegion>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchematicRegion {
    /// Bottom-left corner in model millimeters, before mirroring.
    min: PointMm,
    /// Top-right corner in model millimeters, before mirroring.
    max: PointMm,
}

impl SchematicRegion {
    pub(super) fn points(self) -> ToolResult<(Point, Point)> {
        let min = self.min.to_point()?;
        let max = self.max.to_point()?;
        if min.x >= max.x || min.y >= max.y {
            return Err(ToolError::invalid(
                "The image region needs positive width and height.",
            ));
        }
        Ok((min, max))
    }
}

fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Hint => "hint",
        Severity::Warning => "warning",
        Severity::Error => "error",
    }
}

/// The native approval node of a check message as one line of text.
/// `drc_approve` and `erc_approve` accept it back; whitespace is not
/// significant when matching.
pub(crate) fn approval_text(approval: &foilfern_core::serialization::SExpression) -> String {
    approval
        .to_string_with_mode(Default::default())
        .map(|text| normalize_approval(&text))
        .unwrap_or_default()
}

fn normalize_approval(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn erc_message_json(p: &Project, message: &ErcMessage) -> Value {
    let msg = message.message();
    let title = message.diagnostic_title(p);
    let mut output = json!({
        "severity": severity_str(msg.severity()),
        "message": title,
        "objects": erc::objects(p, message.kind()),
        "description": msg.description(),
        "kind": format!("{:?}", message.kind()),
        "schematic": message.schematic().and_then(|id| p.schematic(id)).map(|s| s.name().as_str()),
        "approved": p.erc_approvals().contains(message.approval()),
        "approval": approval_text(message.approval()),
        "locations": msg.locations().iter().map(views::path).collect::<Vec<_>>(),
    });
    if title != msg.message() {
        output["canonical_message"] = json!(msg.message());
    }
    output
}

pub(crate) const ERC_METADATA_WARNING: &str = "Electrical import metadata is incomplete, lossy, missing or modified; inspect ERC coverage. Zero native ERC findings do not establish electrical correctness. Pin-role compatibility, power drivers and datasheet requirements were not verified.";

/// Names the components behind `has_metadata_gaps`. Two-signal parts whose
/// roles are all passive are listed apart: their role rarely matters.
fn erc_gap_detail(coverage: &serde_json::Value, unresolved: &[String]) -> Option<String> {
    let mut passive = Vec::new();
    let mut others = Vec::new();
    for entry in coverage["import_metadata"].as_array().into_iter().flatten() {
        let metadata = &entry["metadata"];
        if metadata["has_gaps"] != true {
            continue;
        }
        let name = entry["designator"].as_str().unwrap_or("?").to_owned();
        let roles = metadata["native_roles"].as_object();
        let only_passive = roles.is_some_and(|r| r.keys().all(|k| k == "passive"));
        if only_passive && metadata["signal_count"].as_u64().is_some_and(|n| n <= 2) {
            passive.push(name);
        } else {
            others.push(name);
        }
    }
    let list = |names: &[String]| {
        let shown = names
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if names.len() > 12 {
            format!("{shown}, ...")
        } else {
            shown
        }
    };
    let mut parts = Vec::new();
    if !others.is_empty() {
        parts.push(format!(
            "check pin roles of {} against their datasheets",
            list(&others)
        ));
    }
    if !passive.is_empty() {
        parts.push(format!(
            "two-pin passives {} have unspecified roles (usually harmless)",
            list(&passive)
        ));
    }
    if !unresolved.is_empty() {
        parts.push(format!(
            "{} have no resolved library part",
            unresolved.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| format!("Coverage gaps: {}.", parts.join("; ")))
}

/// `erc_run`.
pub fn erc_run(session: &mut Session, args: ErcArgs) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    let messages = run_erc(open.project());
    // Remove approvals of messages which disappeared (upstream
    // `ProjectEditor::runErc()`, not undoable).
    open.editor.update_erc_approvals(&messages)?;
    erc_report(open.project(), &messages, args.include_approved)
}

// Shared read-only reporting. Only erc_run reconciles project approvals.
pub(super) fn erc_report(
    p: &Project,
    messages: &[ErcMessage],
    include_approved: bool,
) -> ToolResult<ToolOutput> {
    let mut list = Vec::new();
    let (mut errors, mut warnings, mut hints, mut approved) = (0, 0, 0, 0);
    for m in messages {
        let is_approved = p.erc_approvals().contains(m.approval());
        let msg = m.message();
        if is_approved {
            approved += 1;
        } else {
            match msg.severity() {
                Severity::Error => errors += 1,
                Severity::Warning => warnings += 1,
                Severity::Hint => hints += 1,
            }
        }
        if is_approved && !include_approved {
            continue;
        }
        list.push(erc_message_json(p, m));
    }
    list.sort_by(|a, b| {
        let rank = |v: &Value| match v["severity"].as_str() {
            Some("error") => 0,
            Some("warning") => 1,
            _ => 2,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a["message"].as_str().cmp(&b["message"].as_str()))
    });
    let lines: Vec<String> = list
        .iter()
        .filter(|m| m["approved"] == json!(false))
        .map(|m| {
            format!(
                "[{}] {}",
                m["severity"].as_str().unwrap_or_default().to_uppercase(),
                m["message"].as_str().unwrap_or_default()
            )
        })
        .collect();
    let summary = format!(
        "Native structural ERC ran: {errors} error(s), {warnings} warning(s), {hints} hint(s), {approved} \
         approved.{}{}",
        if lines.is_empty() { "" } else { "\n" },
        lines.join("\n")
    );
    let coverage = foilfern_core::project::erc::erc_coverage(p);
    let has_gaps = coverage.has_metadata_gaps;
    let unresolved: Vec<String> = coverage
        .unresolved_components
        .iter()
        .map(|id| {
            p.circuit()
                .component_instance(*id)
                .map_or_else(|| id.0.to_string(), |c| c.name().as_str().to_owned())
        })
        .collect();
    let output = ToolOutput::new(
        summary,
        json!({
            "ran": true,
            "coverage":coverage,
            "errors": errors,
            "warnings": warnings,
            "hints": hints,
            "approved": approved,
            // No unapproved errors or warnings. The outcome can still be
            // partial: see partial_reason.
            "clean": errors == 0 && warnings == 0,
            "partial_reason": has_gaps.then_some("metadata_coverage"),
            "messages": list,
        }),
    )?;
    Ok(if has_gaps {
        let detail = erc_gap_detail(&output.result["coverage"], &unresolved);
        let mut output = output.partial().warn(ERC_METADATA_WARNING);
        if let Some(detail) = detail {
            output = output.warn(format!(
                "ERC found {errors} error(s) and {warnings} warning(s); the outcome is partial only because coverage is incomplete. {detail}"
            ));
        }
        output
    } else {
        output
    })
}

/// Default output directory `<project>/output/<version>`.
fn output_dir(p: &Project) -> ToolResult<FilePath> {
    let dir = p
        .path()
        .ok_or_else(|| ToolError::internal("the project has no directory on disk"))?;
    let version = FilePath::clean_file_name(
        p.metadata().version.as_str(),
        foilfern_core::fileio::CleanFileNameOptions::new(
            true,
            foilfern_core::fileio::FileNameCase::Keep,
        ),
        120,
    );
    Ok(dir.path_to(&format!("output/{version}")))
}

fn project_file_base(p: &Project) -> String {
    FilePath::clean_file_name(
        p.metadata().name.as_str(),
        foilfern_core::fileio::CleanFileNameOptions::new(
            true,
            foilfern_core::fileio::FileNameCase::Keep,
        ),
        120,
    )
}

fn assembly_variant(p: &Project, key: Option<&str>) -> ToolResult<(AssemblyVariantId, String)> {
    let variants = p.circuit().assembly_variants();
    let av = match key.map(str::trim).filter(|k| !k.is_empty()) {
        None => variants.iter().next(),
        Some(k) => variants.iter().find(|av| {
            av.name().as_str() == k || resolve::parse_uuid(k).is_some_and(|u| u == av.uuid())
        }),
    };
    av.map(|av| (AssemblyVariantId(av.uuid()), av.name().as_str().to_owned()))
        .ok_or_else(|| {
            ToolError::not_found(format!(
                "There is no assembly variant \"{}\".",
                key.unwrap_or_default()
            ))
        })
}

fn output_file(explicit: Option<&str>, default: FilePath) -> ToolResult<FilePath> {
    match explicit {
        Some(path) => absolute_path(path),
        None => Ok(default),
    }
}

/// `export_fabrication`.
pub fn export_fabrication(
    session: &mut Session,
    args: ExportFabricationArgs,
) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    let (_, board, b) = resolve::board(open.project(), args.board.as_deref())?;
    let settings: Option<BoardFabricationOutputSettings> = match &args.output_dir {
        Some(dir) => {
            let dir = absolute_path(dir)?;
            let mut s = b.settings().fabrication_output_settings.clone();
            s.output_base_path = format!("{}/{{{{PROJECT}}}}", dir.as_str());
            Some(s)
        }
        None => None,
    };
    let info = ExportInfo::now(env!("CARGO_PKG_VERSION"));
    // Exporting rebuilds the planes (derived data, not undoable).
    let files = open.editor.update_derived_data(|project| {
        export_fabrication_data(project, board, settings.as_ref(), &info)
    })??;
    let files: Vec<String> = files.iter().map(FilePath::to_native).collect();
    ToolOutput::new(
        format!(
            "Exported {} Gerber/Excellon file(s):\n{}",
            files.len(),
            files.join("\n")
        ),
        json!({ "files": files }),
    )
}

/// `export_bom`.
pub fn export_bom(session: &Session, args: ExportBomArgs) -> ToolResult<ToolOutput> {
    let p = session.project()?.project();
    if args.schematic_only && args.board.is_some() {
        return Err(ToolError::invalid(
            "board and schematic_only cannot be combined.",
        ));
    }
    let board = match &args.board {
        Some(b) => Some(resolve::board(p, Some(b))?.2),
        None if args.schematic_only => None,
        None => p.boards().first(),
    };
    let (variant, variant_name) = assembly_variant(p, args.assembly_variant.as_deref())?;
    let mut generator = BomGenerator::new(p);
    let mut attributes = p.settings().custom_bom_attributes.clone();
    for key in args.additional_attributes {
        let name = key.strip_suffix("[]").unwrap_or(&key);
        foilfern_core::attribute::AttributeKey::new(name)?;
        if !attributes.contains(&key) {
            attributes.push(key);
        }
    }
    generator.set_additional_attributes(attributes);
    let bom = generator.generate(board, variant);
    let csv = BomCsvWriter::new(&bom).generate_csv()?;
    let default = output_dir(p)?.path_to(&format!(
        "{}_BOM-{}.csv",
        project_file_base(p),
        variant_name
    ));
    let file = output_file(args.output.as_deref(), default)?;
    csv.save_to_file(&file)?;
    let content = csv.to_csv_string()?;
    let rows = content.lines().count().saturating_sub(1);
    ToolOutput::new(
        format!("Wrote BOM with {rows} line(s) to {}.", file.to_native()),
        json!({
            "file": file.to_native(),
            "assembly_variant": variant_name,
            "board": board.map(|b| b.uuid()),
            "csv": if content.len() <= 65536 { Some(content) } else { None },
        }),
    )
}

/// `export_pick_place`.
pub fn export_pick_place(session: &Session, args: ExportPickPlaceArgs) -> ToolResult<ToolOutput> {
    let p = session.project()?.project();
    let (_, board, _) = resolve::board(p, args.board.as_deref())?;
    let (variant, variant_name) = assembly_variant(p, args.assembly_variant.as_deref())?;
    let (sides, side_name) = match args.side.unwrap_or(SideArg::Both) {
        SideArg::Top => (PickPlaceSides::Top, "top"),
        SideArg::Bottom => (PickPlaceSides::Bottom, "bottom"),
        SideArg::Both => (PickPlaceSides::Both, "both"),
    };
    let default = output_dir(p)?.path_to(&format!(
        "assembly/{}_PnP-{}.csv",
        project_file_base(p),
        side_name
    ));
    let file = output_file(args.output.as_deref(), default)?;
    export_pick_place_csv(
        p,
        board,
        variant,
        sides,
        &file,
        env!("CARGO_PKG_VERSION"),
        Timestamp::now(),
    )?;
    let content = std::fs::read_to_string(file.as_path()).unwrap_or_default();
    ToolOutput::new(
        format!("Wrote pick&place data to {}.", file.to_native()),
        json!({
            "file": file.to_native(),
            "assembly_variant": variant_name,
            "side": side_name,
            "csv": if content.len() <= 65536 { Some(content) } else { None },
        }),
    )
}

/// `export_netlist`.
pub fn export_netlist(session: &Session, args: ExportNetlistArgs) -> ToolResult<ToolOutput> {
    let p = session.project()?.project();
    let (_, board, _) = resolve::board(p, args.board.as_deref())?;
    let default = output_dir(p)?.path_to(&format!("{}_netlist.d356", project_file_base(p)));
    let file = output_file(args.output.as_deref(), default)?;
    let info = ExportInfo::now(env!("CARGO_PKG_VERSION"));
    export_d356_netlist(p, board, &file, &info)?;
    ToolOutput::new(
        format!("Wrote IPC-D-356A netlist to {}.", file.to_native()),
        json!({ "file": file.to_native() }),
    )
}

/// `jobs_list`.
pub fn jobs_list(session: &Session) -> ToolResult<ToolOutput> {
    jobs_list_with(session, JobsListArgs::default())
}

fn job_type(kind: &OutputJobKind) -> String {
    let debug = format!("{kind:?}");
    debug
        .split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn render_dimensions(width: Option<u32>, height: Option<u32>) -> (u32, u32) {
    (
        width.unwrap_or(1600).clamp(64, 4096),
        height.unwrap_or(1200).clamp(64, 4096),
    )
}

/// Limit a throwaway render scene to one layer without changing the board.
/// Hole fills are shared across the stack. A blind or buried via must not
/// punch through unrelated copper on the selected layer.
fn isolate_copper(
    scene: &mut foilfern_scene::BoardScene,
    board: &foilfern_core::project::board::Board,
    layer: Layer,
) {
    use foilfern_scene::{BoardObject, BoardSceneLayer as S};

    for kind in scene.layers().to_vec() {
        let visible = match kind {
            S::Board(l) | S::ThtPads(l) | S::Vias(l) => l == layer,
            S::HoleFills => true,
            S::AirWires | S::Holes | S::Zones(_) => false,
        };
        scene.set_scene_layer_visible(kind, visible);
    }
    let holes = scene
        .scene()
        .items()
        .filter_map(|(id, item)| {
            if item.layer != S::HoleFills.id() {
                return None;
            }
            let BoardObject::Via(segment, uuid) = scene.object(id)? else {
                return None;
            };
            let via = board.net_segments().get(&segment)?.vias().get(&uuid)?;
            (!via.is_on_layer(layer)).then_some(id)
        })
        .collect::<Vec<_>>();
    for id in holes {
        scene.scene_mut().remove(id);
    }
    // Pours share the layer color with traces. Paint them translucent, as
    // in the editor's zone view, so traces and pads stand out on the layer.
    let copper = S::Board(layer).id();
    let pale = scene.scene().layer(copper).map(|l| {
        let [r, g, b, a] = l.color.components;
        foilfern_scene::foilfern_canvas::peniko::Color::new([r, g, b, a * 0.4])
    });
    let pours: Vec<_> = scene
        .scene()
        .items()
        .filter(|(id, item)| {
            item.layer == copper && matches!(scene.object(*id), Some(BoardObject::Plane(_)))
        })
        .map(|(id, item)| (id, item.clone()))
        .collect();
    if let Some(pale) = pale {
        use foilfern_scene::foilfern_canvas::Brush;
        for (id, mut item) in pours {
            if item.style.fill.is_some() {
                item.style.fill = Some(Brush::Solid(pale));
            }
            if let Some(stroke) = &mut item.style.stroke {
                stroke.brush = Brush::Solid(pale);
            }
            scene.scene_mut().update(id, item);
        }
    }
}

/// `render`.
pub fn render(session: &Session, args: RenderArgs) -> ToolResult<ToolOutput> {
    let p = session.project()?.project();
    let (width, height) = render_dimensions(args.width, args.height);
    let options = RenderOptions {
        size: RenderSize::Fit { width, height },
        ..RenderOptions::default()
    };
    let target = args.target.unwrap_or(
        if args.board.is_some()
            || args.side.is_some()
            || args.copper_layer.is_some()
            || args.show_values.is_some()
        {
            RenderTarget::Board
        } else {
            RenderTarget::Schematic
        },
    );
    let region = args.image_region.map(SchematicRegion::points).transpose()?;
    if args.show_values.is_some()
        && (target != RenderTarget::Board
            || args.schematic.is_some()
            || args.copper_layer.is_some())
    {
        return Err(ToolError::invalid(
            "show_values requires a board view without copper_layer.",
        ));
    }
    if args.copper_layer.is_some()
        && (target != RenderTarget::Board
            || args.schematic.is_some()
            || args.side == Some(SideArg::Both))
    {
        return Err(ToolError::invalid(
            "copper_layer requires a board and a single viewing side.",
        ));
    }
    if target == RenderTarget::Schematic {
        let (index, _, sheet) = resolve::schematic(p, args.schematic.as_deref())?;
        return render_sheet(p, index, sheet, None, (width, height), region);
    }
    let mut image =
        json!({"index":0,"target":target,"width":width,"height":height,"mime_type":"image/png"});
    let (png, what) = {
        let (index, id, b) = resolve::board(p, args.board.as_deref())?;
        let copper = args
            .copper_layer
            .as_deref()
            .map(super::board_edit::copper_layer)
            .transpose()?;
        if copper.is_some_and(|layer| !b.copper_layers().contains(&layer)) {
            return Err(ToolError::invalid(
                "The selected copper layer is not present on this board.",
            ));
        }
        let side = match args.side.unwrap_or(SideArg::Top) {
            SideArg::Bottom => BoardSide::Bottom,
            _ => BoardSide::Top,
        };
        let overlay = matches!(args.side, Some(SideArg::Both));
        image["board"] = json!(id);
        image["view"] = json!(if overlay {
            "layer_overlay"
        } else {
            "board_view"
        });
        image["side"] = json!(if overlay {
            "both"
        } else if side == BoardSide::Top {
            "top"
        } else {
            "bottom"
        });
        image["view_from"] = json!(if side == BoardSide::Top {
            "top"
        } else {
            "bottom"
        });
        image["mirrored"] = json!(side == BoardSide::Bottom);
        let (mut scene, values) =
            foilfern_scene::BoardScene::build_preview(p, id, side, args.show_values)?;
        if let Some(layer) = copper {
            isolate_copper(&mut scene, b, layer);
            image["layer_selection"] = json!("single_copper_layer");
            image["copper_layer"] = json!(layer.id());
        } else {
            image["layer_selection"] = json!("board_visible_layers");
            let shown: Vec<_> = values.into_iter().map(Layer::id).collect();
            image["value_layers"] = json!(shown);
        }
        let (frame, transform) = if let Some((min, max)) = region {
            foilfern_scene::render_board_region_with_transform(&scene, min, max, width, height)?
        } else {
            foilfern_scene::render_board_scene_with_transform(&mut scene, &options)?
        };
        image["mm_to_px"] = json!(transform.as_coeffs());
        (
            frame.to_png()?,
            format!(
                "board {index} \"{}\" ({}{})",
                b.name().as_str(),
                copper
                    .map(|layer| format!("{}, ", layer.id()))
                    .unwrap_or_default(),
                if overlay {
                    "visible-layer overlay viewed from top"
                } else if side == BoardSide::Top {
                    "top view"
                } else {
                    "bottom view, mirrored"
                }
            ),
        )
    };
    image_output(what, image, png, (width, height), region)
}

pub(super) fn render_sheet(
    project: &Project,
    index: usize,
    schematic: &Schematic,
    scene: Option<&SchematicScene>,
    size: (u32, u32),
    region: Option<(Point, Point)>,
) -> ToolResult<ToolOutput> {
    let (width, height) = size;
    let (png, transform) = schematic_png(project, schematic, scene, width, height, region)?;
    let image = json!({
        "index":0,"target":RenderTarget::Schematic,
        "width":width,"height":height,"mime_type":"image/png",
        "schematic":schematic.id(),"view":"schematic","mm_to_px":transform.as_coeffs(),
    });
    let what = format!(r#"schematic page {index} "{}""#, schematic.name().as_str());
    image_output(what, image, png, size, region)
}

fn image_output(
    what: String,
    image: Value,
    png: Vec<u8>,
    (width, height): (u32, u32),
    region: Option<(Point, Point)>,
) -> ToolResult<ToolOutput> {
    let mut result = json!({ "width": width, "height": height, "bytes": png.len(), "mime_type": "image/png", "images":[image] });
    if let Some((min, max)) = region {
        result["image_region"] = json!({"min":views::point(min),"max":views::point(max)});
    }
    Ok(ToolOutput::new(format!("Rendered {what} ({width}x{height} px)."), result)?.image(png))
}

pub(crate) fn render_schematic_preview(
    project: &Project,
    schematic: &Schematic,
    width: u32,
    height: u32,
    region: Option<(Point, Point)>,
) -> ToolResult<(Vec<u8>, Affine)> {
    schematic_png(project, schematic, None, width, height, region)
}

fn schematic_png(
    project: &Project,
    schematic: &Schematic,
    scene: Option<&SchematicScene>,
    width: u32,
    height: u32,
    region: Option<(Point, Point)>,
) -> ToolResult<(Vec<u8>, Affine)> {
    if schematic.images().is_empty() {
        let built;
        let scene = if let Some(scene) = scene {
            debug_assert_eq!(scene.schematic(), schematic.id());
            scene
        } else {
            built = SchematicScene::build(
                project,
                schematic.id(),
                &foilfern_scene::ColorScheme::SCHEMATIC_LIGHT,
            )?;
            &built
        };
        let (image, transform) = if let Some((min, max)) = region {
            foilfern_scene::render_schematic_region_with_transform(scene, min, max, width, height)?
        } else {
            let options = RenderOptions {
                size: RenderSize::Fit { width, height },
                ..RenderOptions::default()
            };
            foilfern_scene::render_schematic_scene_with_transform(scene, &options)?
        };
        return Ok((image.to_png()?, transform));
    }
    let settings = foilfern_graphics::GraphicsSettings {
        background: foilfern_core::types::Color::WHITE,
        ..Default::default()
    };
    let drawing = foilfern_graphics::schematic_drawing(project, schematic, &settings)
        .map_err(|error| ToolError::internal(error.to_string()))?;
    foilfern_graphics::GraphicsExport::default()
        .render_png_with_transform(&drawing, &settings, width, height, region)
        .map_err(|error| ToolError::internal(error.to_string()))
}

pub(super) fn render_schematic_comparison(
    before: &Project,
    after: &Project,
    schematic: &Schematic,
    size: (u32, u32),
    region: Option<(Point, Point)>,
    checkpoint: impl Fn() -> ToolResult<()>,
) -> ToolResult<Vec<Vec<u8>>> {
    let (width, height) = size;
    let old = before.schematic(schematic.id());
    if schematic.images().is_empty() && old.is_none_or(|sheet| sheet.images().is_empty()) {
        use foilfern_scene::{ColorScheme, SchematicScene, render_scene};
        let old_scene = old
            .map(|sheet| SchematicScene::build(before, sheet.id(), &ColorScheme::SCHEMATIC_LIGHT))
            .transpose()?;
        checkpoint()?;
        let new_scene =
            SchematicScene::build(after, schematic.id(), &ColorScheme::SCHEMATIC_LIGHT)?;
        checkpoint()?;
        let bounds = old_scene
            .as_ref()
            .and_then(SchematicScene::content_bounds)
            .into_iter()
            .chain(new_scene.content_bounds())
            .reduce(|a, b| a.union(b));
        let options = RenderOptions {
            size: RenderSize::Fit { width, height },
            ..Default::default()
        };
        let render = |scene: &SchematicScene| {
            if let Some((min, max)) = region {
                foilfern_scene::render_schematic_region(scene, min, max, width, height)
            } else {
                render_scene(
                    scene.scene(),
                    bounds,
                    false,
                    new_scene.background(),
                    &options,
                )
            }
        };
        let after_png = render(&new_scene)?.to_png()?;
        checkpoint()?;
        let before_png = if let Some(scene) = old_scene {
            render(&scene)?.to_png()?
        } else {
            foilfern_scene::RgbaImage {
                width,
                height,
                data: vec![255; width as usize * height as usize * 4],
            }
            .to_png()?
        };
        return Ok(vec![after_png, before_png]);
    }
    let settings = foilfern_graphics::GraphicsSettings {
        background: foilfern_core::types::Color::WHITE,
        ..Default::default()
    };
    let draw = |project, sheet| {
        foilfern_graphics::schematic_drawing(project, sheet, &settings)
            .map_err(|error| ToolError::internal(error.to_string()))
    };
    let original = old
        .map(|sheet| draw(before, sheet))
        .transpose()?
        .unwrap_or_default();
    checkpoint()?;
    let drawings = [draw(after, schematic)?, original];
    checkpoint()?;
    let exporter = foilfern_graphics::GraphicsExport::default();
    let map_error = |error: foilfern_graphics::Error| ToolError::internal(error.to_string());
    if let Some((min, max)) = region {
        drawings
            .iter()
            .map(|drawing| {
                checkpoint()?;
                exporter
                    .render_region_png(drawing, &settings, min, max, width, height)
                    .map_err(map_error)
            })
            .collect()
    } else {
        let renders = exporter
            .matched_pngs(&drawings, &settings, width, height)
            .map_err(map_error)?;
        checkpoint()?;
        renders
            .enumerate()
            .map(|(index, result)| {
                let png = result.map_err(map_error)?;
                if index + 1 < drawings.len() {
                    checkpoint()?;
                }
                Ok(png)
            })
            .collect()
    }
}

/// Arguments of `drc_run`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrcArgs {
    /// Board name, index or UUID (default: first board).
    #[serde(default)]
    pub board: Option<String>,
    /// Also list approved (ignored) messages (default false).
    #[serde(default)]
    pub include_approved: bool,
}

/// Arguments of `drc_approve` and `erc_approve`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveArgs {
    /// Board name, index or UUID (drc_approve only; default: first board).
    #[serde(default)]
    pub board: Option<String>,
    /// 1-64 `approval` strings from the messages of drc_run or erc_run.
    pub approvals: Vec<String>,
    /// true to approve (default), false to remove the approval.
    #[serde(default)]
    pub approved: Option<bool>,
    /// Revision the request was prepared against.
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

/// Resolves requested approval strings against current messages.
/// Every string must match exactly one current message.
fn resolve_approvals<'a, M>(
    requested: &[String],
    messages: &'a [M],
    approval: impl for<'b> Fn(&'b M) -> &'b foilfern_core::serialization::SExpression,
) -> ToolResult<Vec<&'a M>> {
    if !(1..=64).contains(&requested.len()) {
        return Err(ToolError::invalid("Supply 1 to 64 approval strings."));
    }
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for text in requested {
        let wanted = normalize_approval(text);
        match messages
            .iter()
            .find(|m| approval_text(approval(m)) == wanted)
        {
            Some(message) => found.push(message),
            None => missing.push(text.clone()),
        }
    }
    if !missing.is_empty() {
        return Err(ToolError::invalid(format!(
            "{} approval string(s) match no current message; run the check again and copy messages[].approval: {}",
            missing.len(),
            missing.join(" | ")
        )));
    }
    Ok(found)
}

/// `drc_approve`: approve or unapprove current DRC messages, as the
/// upstream message list does, in one undo step.
pub fn drc_approve(session: &mut Session, args: ApproveArgs) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    super::write::check_revision(open.project(), args.expected_revision)?;
    let (_, board, _) = resolve::board(open.project(), args.board.as_deref())?;
    let result = open
        .editor
        .update_derived_data(|p| p.run_drc(board, None, false, &|_| {}))?
        .map_err(|e| ToolError::internal(format!("The DRC could not run: {e}")))?;
    open.editor.update_drc_approvals(board, &result)?;
    let approved = args.approved.unwrap_or(true);
    let selected = resolve_approvals(&args.approvals, &result.messages, |m| m.approval())?;
    let current = open
        .project()
        .board(board)
        .map(|b| b.drc_approvals().clone())
        .unwrap_or_default();
    let mutations: Vec<_> = selected
        .iter()
        .filter(|m| current.contains(m.approval()) != approved)
        .map(|m| {
            foilfern_core::project::Mutation::Board(
                foilfern_core::project::BoardMutation::SetDrcApproval {
                    board,
                    approval: m.approval().clone(),
                    approved,
                },
            )
        })
        .collect();
    let changed = mutations.len();
    if changed > 0 {
        open.editor.apply_mutations(
            if approved {
                "Approve DRC messages"
            } else {
                "Remove DRC message approvals"
            },
            mutations,
        )?;
    }
    let p = open.project();
    let approvals = p
        .board(board)
        .map(|b| b.drc_approvals().clone())
        .unwrap_or_default();
    let (mut errors, mut warnings, mut hints, mut total_approved) = (0, 0, 0, 0);
    for m in &result.messages {
        if approvals.contains(m.approval()) {
            total_approved += 1;
            continue;
        }
        match m.message().severity() {
            Severity::Error => errors += 1,
            Severity::Warning => warnings += 1,
            Severity::Hint => hints += 1,
        }
    }
    let rows: Vec<_> = selected
        .iter()
        .map(|m| {
            json!({"severity":severity_str(m.message().severity()),"message":m.message().message(),
                "kind":format!("{:?}", m.kind()),"approved":approvals.contains(m.approval()),
                "approval":approval_text(m.approval())})
        })
        .collect();
    ToolOutput::new(
        format!(
            "{} DRC message(s) {}; {changed} changed. Remaining: {errors} error(s), {warnings} warning(s), {hints} hint(s), {total_approved} approved. Save the project to keep it.",
            selected.len(),
            if approved { "approved" } else { "unapproved" }
        ),
        json!({"board":board,"changed":changed,"messages":rows,"errors":errors,
            "warnings":warnings,"hints":hints,"approved":total_approved,
            "revision":p.revision()}),
    )
}

/// `erc_approve`: approve or unapprove current ERC messages in one undo step.
pub fn erc_approve(session: &mut Session, args: ApproveArgs) -> ToolResult<ToolOutput> {
    if args.board.is_some() {
        return Err(ToolError::invalid("erc_approve takes no board."));
    }
    let open = session.project_mut()?;
    super::write::check_revision(open.project(), args.expected_revision)?;
    let messages = run_erc(open.project());
    open.editor.update_erc_approvals(&messages)?;
    let approved = args.approved.unwrap_or(true);
    let selected = resolve_approvals(&args.approvals, &messages, |m| m.approval())?;
    let mutations: Vec<_> = selected
        .iter()
        .filter(|m| open.project().erc_approvals().contains(m.approval()) != approved)
        .map(|m| foilfern_core::project::Mutation::SetErcApproval {
            approval: m.approval().clone(),
            approved,
        })
        .collect();
    let changed = mutations.len();
    if changed > 0 {
        open.editor.apply_mutations(
            if approved {
                "Approve ERC messages"
            } else {
                "Remove ERC message approvals"
            },
            mutations,
        )?;
    }
    let mut out = erc_report(open.project(), &messages, false)?;
    out.result["changed"] = json!(changed);
    out.result["revision"] = json!(open.project().revision());
    Ok(out)
}

/// `drc_run`.
pub fn drc_run(session: &mut Session, args: DrcArgs) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    let (_, board, _) = resolve::board(open.project(), args.board.as_deref())?;
    // A full check rebuilds planes and air wires (derived data).
    let result = open
        .editor
        .update_derived_data(|p| p.run_drc(board, None, false, &|_| {}))?
        .map_err(|e| ToolError::internal(format!("The DRC could not run: {e}")))?;
    // Remove approvals of messages which disappeared (upstream
    // `Board::updateDrcMessageApprovals()`, not undoable).
    open.editor.update_drc_approvals(board, &result)?;
    let p = open.project();
    let approvals = p
        .board(board)
        .map(|b| b.drc_approvals().clone())
        .unwrap_or_default();
    let mut list = Vec::new();
    let (mut errors, mut warnings, mut hints, mut approved) = (0, 0, 0, 0);
    for m in &result.messages {
        let is_approved = approvals.contains(m.approval());
        let msg = m.message();
        if is_approved {
            approved += 1;
        } else {
            match msg.severity() {
                Severity::Error => errors += 1,
                Severity::Warning => warnings += 1,
                Severity::Hint => hints += 1,
            }
        }
        if is_approved && !args.include_approved {
            continue;
        }
        list.push(json!({
            "severity": severity_str(msg.severity()),
            "message": msg.message(),
            "description": msg.description(),
            "kind": format!("{:?}", m.kind()),
            "approved": is_approved,
            "approval": approval_text(m.approval()),
            "objects": drc_objects(m),
            "locations": msg.locations().iter().map(views::path).collect::<Vec<_>>(),
        }));
    }
    list.sort_by(|a, b| {
        let rank = |v: &Value| match v["severity"].as_str() {
            Some("error") => 0,
            Some("warning") => 1,
            _ => 2,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a["message"].as_str().cmp(&b["message"].as_str()))
    });
    let lines: Vec<String> = list
        .iter()
        .filter(|m| m["approved"] == json!(false))
        .take(50)
        .map(|m| {
            format!(
                "[{}] {}",
                m["severity"].as_str().unwrap_or_default().to_uppercase(),
                m["message"].as_str().unwrap_or_default()
            )
        })
        .collect();
    let summary = format!(
        "DRC ran: {errors} error(s), {warnings} warning(s), {hints} hint(s), {approved} \
         approved.{}{}",
        if lines.is_empty() { "" } else { "\n" },
        lines.join("\n")
    );
    // Keep the upstream DRC messages, counts and approvals intact. This
    // extra review considers only text layers actually printed on the board.
    let mut legend_warning = None;
    let outside =
        p.board(board).and_then(|b| {
            match foilfern_editor::legend_placement::outside_texts(p, b, false) {
                Ok(keys) => keys.map(|keys| {
                    keys.into_iter().map(|(component, uuid)| {
                json!({"board":board, "component":component, "uuid":uuid})
            }).collect::<Vec<_>>()
                }),
                Err(e) => {
                    legend_warning = Some(format!("Could not check the silkscreen outline: {e}"));
                    None
                }
            }
        });
    if let Some(keys) = &outside
        && !keys.is_empty()
    {
        legend_warning = Some(format!(
            "{} printed text(s) cross the board boundary. See legend_outside_board and board_legend_list.",
            keys.len()
        ));
    }
    // The same for traces without a use, which DRC accepts.
    let (spare, spare_warning) = match spare_traces(p, board) {
        Ok(spare) => {
            let warning = spare_copper_warning(&spare, "spare_copper");
            (Some(spare), warning)
        }
        Err(e) => (None, Some(format!("Could not look for unused traces: {e}"))),
    };
    let (long, long_warning) = match long_nets(p, board) {
        Ok(long) => {
            let warning = long_net_warning(&long, "long_nets");
            (Some(long), warning)
        }
        Err(e) => (
            None,
            Some(format!("Could not measure the length of the nets: {e}")),
        ),
    };
    let out = ToolOutput::new(
        summary,
        json!({
            "ran": true,
            "legend_outside_board":outside,
            "spare_copper": spare,
            "long_nets": long,
            "errors": errors,
            "warnings": warnings,
            "hints": hints,
            "approved": approved,
            "messages": list,
            "check_errors": result.errors,
        }),
    )?
    .warnings(
        legend_warning
            .into_iter()
            .chain(spare_warning)
            .chain(long_warning),
    );
    Ok(if result.errors.is_empty() {
        out
    } else {
        let text = format!("Some checks failed: {}", result.errors.join("; "));
        out.partial().warn(text)
    })
}

/// Arguments of `jobs_run`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobsRunArgs {
    /// Names or UUIDs of the output jobs to run (default: all).
    #[serde(default)]
    pub jobs: Vec<String>,
    /// Output directory (default: `<project>/output/<version>`).
    #[serde(default)]
    pub output_dir: Option<String>,
    /// Resolve output filenames/pages without rendering, rebuilding or writing.
    #[serde(default)]
    pub dry_run: bool,
    /// Refuse an export/review if the project changed since the reviewed revision.
    pub expected_revision: Option<u64>,
}

/// `jobs_run`.
pub fn jobs_run(session: &mut Session, args: JobsRunArgs) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    super::write::check_revision(open.project(), args.expected_revision)?;
    let all = open.project().output_jobs().clone();
    let skip_unsupported = args.jobs.is_empty();
    let jobs: Vec<_> = if args.jobs.is_empty() {
        all.iter().cloned().collect()
    } else {
        args.jobs
            .iter()
            .map(|key| jobs::resolve_job(open.project(), key).cloned())
            .collect::<ToolResult<_>>()?
    };
    let count = jobs.len();
    if count == 0 {
        return Ok(ToolOutput::new(
            "No output jobs to run (create one with jobs_configure).",
            json!({ "files": [] }),
        )?
        .warn("The project has no output jobs."));
    }
    let output_dir = args.output_dir.as_deref().map(absolute_path).transpose()?;
    let output_plan = plan::batch(open.project(), &jobs, output_dir.as_ref());
    if args.dry_run {
        let output = ToolOutput::new(
            "Resolved output paths without writing files.",
            json!({"files":output_plan["files"],"output_plan":output_plan,"dry_run":true}),
        )?;
        return Ok(
            if output.result["output_plan"]["complete"] != true
                || output.result["output_plan"]["conflicts"]
                    .as_array()
                    .is_some_and(|conflicts| !conflicts.is_empty())
            {
                output.partial().warn("Output planning is incomplete or contains path conflicts; inspect output_plan. No files were written.")
            } else {
                output
            },
        );
    }
    let info = ExportInfo::now(env!("CARGO_PKG_VERSION"));
    let written = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let warnings = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let (w, warn, written_in_run) = (
        std::sync::Arc::clone(&written),
        std::sync::Arc::clone(&warnings),
        std::sync::Arc::clone(&written),
    );
    let step_exports = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let reports = step_exports.clone();
    let result = open.editor.update_derived_data(move |project| {
        let mut runner = OutputJobRunner::new(project, info)?;
        runner.set_step_exporter(Some(foilfern_step::board_exporter()));
        runner.set_graphics_exporter(Some(std::sync::Arc::new(
            foilfern_graphics::ProjectGraphicsExporter::new(format!(
                "LibrePCB {}",
                env!("CARGO_PKG_VERSION")
            )),
        )));
        runner.set_observer(Some(Box::new(move |event| match event {
            OutputJobEvent::AboutToWriteFile(fp) => w.lock().push(fp.to_native()),
            OutputJobEvent::Warning(msg) => warn.lock().push(msg.to_string()),
            OutputJobEvent::StepExported {job, board, file, coverage} => reports.lock().push(json!({"job":job,"board":board,"file":file.to_native(),"scope":if coverage.assembly_variant.is_some() {"assembly"} else {"board_only"},"mechanical_validation":"not_performed","coverage":coverage})),
            _ => {}
        })));
        if let Some(dir) = &output_dir {
            runner.set_output_directory(dir);
        }
        let dir = runner.output_directory().to_native();
        // Job by job, so job types which are not ported yet can be skipped
        // (when running all jobs).
        let mut skipped = Vec::new();
        for job in &jobs {
            let written_before = written_in_run.lock().len();
            match runner.run(std::slice::from_ref(job)) {
                Err(foilfern_core::project::OutputJobError::Unsupported(_)) if skip_unsupported => {
                    // The announced files were not written.
                    written_in_run.lock().truncate(written_before);
                    skipped.push(format!(
                        "Skipped the output job \"{}\" ({} jobs are not supported yet).",
                        job.name().as_str(),
                        job.type_name()
                    ));
                }
                Err(foilfern_core::project::OutputJobError::ArchiveDependencyNotRun)
                    if skip_unsupported && !skipped.is_empty() =>
                {
                    skipped.push(format!(
                        "Skipped the output job \"{}\" (it archives files of a skipped job).",
                        job.name().as_str()
                    ));
                }
                other => other?,
            }
        }
        Ok::<_, foilfern_core::project::OutputJobError>((dir, skipped))
    })?;
    let (dir, skipped) =
        result.map_err(|e| ToolError::new(crate::error::ErrorKind::Io, e.to_string()))?;
    let mut files = written.lock().clone();
    files.sort();
    files.dedup();
    let mut warnings = warnings.lock().clone();
    warnings.extend(skipped);
    let step_exports = step_exports.lock().clone();
    let limited_assembly = step_exports.iter().any(|report| {
        report["coverage"]["missing_model_count"]
            .as_u64()
            .unwrap_or(0)
            > 0
            || report["coverage"]["alignment"] == "unverified"
    });
    let mut output = ToolOutput::new(
        format!(
            "Ran {count} output job(s) into {dir}: {} file(s).{}",
            files.len(),
            if limited_assembly {
                " STEP assembly has model/verification limitations; see step_exports and warnings."
            } else {
                ""
            }
        ),
        json!({ "output_dir": dir, "files": files, "step_exports":step_exports,
            "output_plan_matches":if output_plan["complete"]==true {json!(output_plan["files"]==json!(files))} else {Value::Null},
            "output_plan":output_plan }),
    )?
    .warnings(warnings);
    if limited_assembly {
        output = output.partial();
    }
    if output.result["output_plan_matches"] == false {
        output = output.partial().warn(
            "Written files differ from the resolved output plan; inspect files and output_plan.",
        );
    }
    Ok(output)
}
