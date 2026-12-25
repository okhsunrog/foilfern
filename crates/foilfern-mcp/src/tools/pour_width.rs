//! Read-only measurement of the narrowest copper between the parts of a net.

use std::collections::BTreeSet;

use foilfern_core::project::board::{CopperWidth, NetWidths, WIDEST_MM};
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
    /// Net name or UUID, e.g. VSYS. Without it, all nets with a pour, which
    /// is much faster than one call for each.
    pub net: Option<String>,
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
    net: Option<NetSignalId>,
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
    if args.net.is_none() && (args.from.is_some() || !args.to.is_empty()) {
        return Err(ToolError::invalid("Give net together with from or to."));
    }
    let part = |key: &String| resolve::component(source, key).map(|(id, _)| id);
    let net = |name: &String| resolve::net(source, name).map(|(id, _)| id);
    Ok(PourWidthJob {
        snapshot: ProjectEditor::new(source.snapshot()?),
        revision: source.revision(),
        board: board_edit::board_id(source, args.board.as_deref())?,
        net: args.net.as_ref().map(net).transpose()?,
        from: args.from.as_ref().map(part).transpose()?,
        to: args.to.iter().map(part).collect::<ToolResult<_>>()?,
    })
}

pub fn run(mut job: PourWidthJob) -> ToolResult<ToolOutput> {
    let board = job.board;
    job.snapshot
        .update_derived_data(|p| p.rebuild_planes(board, None))??;
    let p = job.snapshot.project();
    let Some(net) = job.net else {
        return all(p, board, job.revision);
    };
    let name = resolve::net_name(p, net);
    let found = p.copper_widths(board, net, job.from, &job.to)?;
    let Some(found) = found else {
        return Err(ToolError::invalid(format!(
            "No part is in a pour of {name}. Give from and to to measure traces."
        )));
    };
    let missing = job.to.iter().filter(|part| !found.to.contains_key(part));
    let missing: Vec<_> = missing.map(|part| designator(p, *part)).collect();
    let Some((_, text)) = narrowest(p, &found).filter(|_| missing.is_empty()) else {
        let from = designator(p, found.from);
        return Err(ToolError::invalid(if missing.is_empty() {
            format!("{from} is the only part in a pour of {name}.")
        } else {
            let to = missing.join(", ");
            format!("No pad on {name} at {from} or at {to} on this board.")
        }));
    };
    let mut result = net_json(p, &found);
    result["project"] = json!(p.uuid());
    result["base_revision"] = json!(job.revision);
    result["board"] = json!(board);
    result["widest_reported_mm"] = json!(WIDEST_MM);
    ToolOutput::new(format!("Narrowest copper of {text}."), result)
}

/// Measures all nets with a pour, those with the narrowest copper first.
fn all(p: &Project, board: BoardId, revision: u64) -> ToolResult<ToolOutput> {
    let planes = p.board(board).into_iter().flat_map(|b| b.planes().values());
    let nets: BTreeSet<_> = planes.filter_map(|plane| plane.net()).collect();
    let found = p.pour_widths(board, &nets)?;
    let mut measured: Vec<_> = found
        .iter()
        .filter_map(|widths| Some((narrowest(p, widths)?, widths)))
        .collect();
    measured.sort_by(|a, b| a.0.0.total_cmp(&b.0.0));
    let text = match measured.first() {
        Some(((_, text), _)) => format!(
            "{} net(s) with parts in a pour. Narrowest copper of {text}.",
            measured.len()
        ),
        None => "No net has two parts in a pour.".to_owned(),
    };
    let nets: Vec<_> = measured.iter().map(|(_, w)| net_json(p, w)).collect();
    ToolOutput::new(
        text,
        json!({"project": p.uuid(), "base_revision": revision, "board": board,
            "nets": nets, "widest_reported_mm": WIDEST_MM}),
    )
}

/// The parts of a net, those behind the narrowest copper first.
fn sorted(widths: &NetWidths) -> Vec<(ComponentInstanceId, &CopperWidth)> {
    let mut to: Vec<_> = widths.to.iter().map(|(id, width)| (*id, width)).collect();
    to.sort_by(|a, b| a.1.width_mm.total_cmp(&b.1.width_mm));
    to
}

/// The least width on a net, also in words. `None` without a second part.
fn narrowest(p: &Project, widths: &NetWidths) -> Option<(f64, String)> {
    let (part, width) = *sorted(widths).first()?;
    let place = width
        .at_mm
        .map_or_else(String::new, |(x, y)| format!(", at ({x:.2}, {y:.2}) mm"));
    let text = format!(
        "{} from {}: {} mm to {}{place}",
        resolve::net_name(p, widths.net),
        designator(p, widths.from),
        width.width_mm,
        designator(p, part),
    );
    Some((width.width_mm, text))
}

fn net_json(p: &Project, widths: &NetWidths) -> Value {
    let to = sorted(widths).into_iter();
    let to: Vec<_> = to.map(|(id, width)| width_json(p, id, width)).collect();
    json!({"net": resolve::net_name(p, widths.net), "from": designator(p, widths.from), "to": to})
}
