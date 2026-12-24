//! Read-only measurement of the narrowest copper between the parts of a net.

use std::collections::BTreeSet;

use foilfern_core::project::board::{CopperWidth, WIDEST_MM};
use foilfern_core::project::{BoardId, ComponentInstanceId, NetSignalId, Project};
use foilfern_editor::ProjectEditor;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{board_edit, write};
use crate::error::{ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve;
use crate::session::Session;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PourWidthArgs {
    /// Net name or UUID, e.g. VSYS.
    pub net: String,
    /// Designator or UUID of the part to measure from. Without it, the part
    /// in a pour of the net with the largest pads.
    pub from: Option<String>,
    /// Designators or UUIDs of the parts to measure to. Without it, all
    /// other parts in the pours of the net.
    #[serde(default)]
    pub to: Vec<String>,
    /// Board name, index or UUID (default: first board).
    pub board: Option<String>,
    pub expected_revision: Option<u64>,
}

pub struct PourWidthJob {
    snapshot: ProjectEditor,
    revision: u64,
    board: BoardId,
    net: NetSignalId,
    from: Option<ComponentInstanceId>,
    to: BTreeSet<ComponentInstanceId>,
}

pub(super) fn designator(p: &Project, part: ComponentInstanceId) -> String {
    let part = p.circuit().component_instance(part);
    part.map_or_else(|| "?".to_owned(), |c| c.name().as_str().to_owned())
}

fn width_json(p: &Project, part: ComponentInstanceId, width: &CopperWidth) -> Value {
    let layers: Vec<_> = width.layers.iter().map(|layer| layer.id()).collect();
    json!({"to": designator(p, part), "width_mm": width.width_mm,
        "at_mm": width.at_mm, "layers": layers})
}

pub fn prepare(session: &Session, args: PourWidthArgs) -> ToolResult<PourWidthJob> {
    let source = session.project()?.project();
    write::check_revision(source, args.expected_revision)?;
    let part = |key: &String| resolve::component(source, key).map(|(id, _)| id);
    Ok(PourWidthJob {
        snapshot: ProjectEditor::new(source.snapshot()?),
        revision: source.revision(),
        board: board_edit::board_id(source, args.board.as_deref())?,
        net: resolve::net(source, &args.net)?.0,
        from: args.from.as_ref().map(part).transpose()?,
        to: args.to.iter().map(part).collect::<ToolResult<_>>()?,
    })
}

pub fn run(mut job: PourWidthJob) -> ToolResult<ToolOutput> {
    let board = job.board;
    job.snapshot
        .update_derived_data(|p| p.rebuild_planes(board, None))??;
    let p = job.snapshot.project();
    let name = resolve::net_name(p, job.net);
    let found = p.copper_widths(board, job.net, job.from, &job.to)?;
    let Some(found) = found else {
        return Err(ToolError::invalid(format!(
            "No part is in a pour of {name}. Give from and to to measure traces."
        )));
    };
    let missing = job.to.iter().filter(|part| !found.to.contains_key(part));
    let missing: Vec<_> = missing.map(|part| designator(p, *part)).collect();
    if found.to.is_empty() || !missing.is_empty() {
        let from = designator(p, found.from);
        return Err(ToolError::invalid(if missing.is_empty() {
            format!("{from} is the only part in a pour of {name}.")
        } else {
            let to = missing.join(", ");
            format!("No pad on {name} at {from} or at {to} on this board.")
        }));
    }
    let mut widths: Vec<_> = found.to.iter().collect();
    widths.sort_by(|a, b| a.1.width_mm.total_cmp(&b.1.width_mm));
    let (part, narrowest) = widths[0];
    let place = narrowest
        .at_mm
        .map_or_else(String::new, |(x, y)| format!(", at ({x:.2}, {y:.2}) mm"));
    let text = format!(
        "Narrowest copper of {name} from {}: {} mm to {}{place}.",
        designator(p, found.from),
        narrowest.width_mm,
        designator(p, *part),
    );
    let to: Vec<_> = widths
        .iter()
        .map(|(id, w)| width_json(p, **id, w))
        .collect();
    ToolOutput::new(
        text,
        json!({"project": p.uuid(), "base_revision": job.revision, "board": board,
            "net": name, "from": designator(p, found.from), "to": to,
            "widest_reported_mm": WIDEST_MM}),
    )
}
