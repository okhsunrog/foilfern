//! Detours for copper which opens the pour below critical nets.

use std::collections::BTreeSet;
use std::time::Duration;

use foilfern_core::project::NetSignalId;
use foilfern_editor::commands::{ReturnPathPreference, critical_signals};
use foilfern_editor::routing_service::{
    DetourReport, DetourRequest, Opening, OpeningReason, RoutingJob,
};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{candidate_id, routing_error};
use crate::error::{ToolError, ToolResult};
use crate::session::Session;
use crate::tools::{board_edit, write};

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingDetourArgs {
    /// Critical net names or UUIDs. Omit for the nets which the board
    /// requirements route first and all USB data pairs.
    #[serde(default)]
    pub signal_nets: Vec<String>,
    /// Net of the pour below them. Omit for the net with the most pours.
    pub reference_net: Option<String>,
    /// Layers of this pour, e.g. ["bottom"]. Omit for all of them.
    #[serde(default)]
    pub reference_layers: Vec<String>,
    /// Nets which may move. Omit for all but the critical nets.
    #[serde(default)]
    pub nets: Vec<String>,
    /// Copper layers for the new traces. Omit for all.
    #[serde(default)]
    pub layers: Vec<String>,
    /// Time budget in ms, 1–300000 (default 60000), checked between branches.
    pub max_time_ms: Option<u64>,
    /// Continue from a prepared routing candidate. The result contains its
    /// changes too. Omit for the copper on the board.
    pub candidate: Option<String>,
    /// Board name, index or UUID (default: first board).
    pub board: Option<String>,
    pub expected_revision: Option<u64>,
}

pub fn prepare_detour_job(session: &Session, args: RoutingDetourArgs) -> ToolResult<RoutingJob> {
    let open = session.project()?;
    let project = open.project();
    write::check_revision(project, args.expected_revision)?;
    let board = board_edit::board_id(project, args.board.as_deref())?;
    let nets = |names: &[String]| -> ToolResult<BTreeSet<NetSignalId>> {
        names
            .iter()
            .map(|name| crate::resolve::net(project, name).map(|(id, _)| id))
            .collect()
    };
    let layers = |names: &[String]| -> ToolResult<Vec<_>> {
        names
            .iter()
            .map(|name| board_edit::copper_layer(name))
            .collect()
    };
    let max_time = args.max_time_ms.unwrap_or(60_000);
    if !(1..=300_000).contains(&max_time) {
        return Err(ToolError::invalid(
            "max_time_ms must be between 1 and 300000.",
        ));
    }
    let signals = if args.signal_nets.is_empty() {
        critical_signals(project, board)?
    } else {
        nets(&args.signal_nets)?
    };
    if signals.is_empty() {
        return Err(ToolError::invalid(
            "Name the critical nets in signal_nets. The board requirements have none and there is no USB data pair.",
        ));
    }
    let model = project
        .board(board)
        .ok_or_else(|| ToolError::not_found("Board not found."))?;
    let mut reference =
        ReturnPathPreference::of_board(project, model, &signals)?.ok_or_else(|| {
            ToolError::invalid("The board has no pour which could run below these nets.")
        })?;
    if let Some(name) = &args.reference_net {
        reference.reference_net = crate::resolve::net(project, name)?.0;
        reference.signal_nets = signals;
        reference.reference_layers = model
            .planes()
            .values()
            .filter(|plane| plane.net() == Some(reference.reference_net))
            .map(|plane| plane.layer())
            .collect();
    }
    if !args.reference_layers.is_empty() {
        let selected: BTreeSet<_> = layers(&args.reference_layers)?.into_iter().collect();
        if !selected.is_subset(&reference.reference_layers) {
            return Err(ToolError::invalid(
                "Each reference layer needs a pour on the reference net.",
            ));
        }
        reference.reference_layers = selected;
    }
    if reference.reference_layers.is_empty()
        || reference.signal_nets.contains(&reference.reference_net)
    {
        return Err(ToolError::invalid(
            "The reference net needs a pour and must not be a critical net.",
        ));
    }
    open.routing
        .prepare_detours(
            &open.editor,
            DetourRequest {
                board,
                reference,
                nets: (!args.nets.is_empty())
                    .then(|| nets(&args.nets))
                    .transpose()?,
                layers: (!args.layers.is_empty())
                    .then(|| layers(&args.layers))
                    .transpose()?,
                time_budget: Duration::from_millis(max_time),
                base_candidate: args.candidate.as_deref().map(candidate_id).transpose()?,
            },
        )
        .map_err(routing_error)
}

fn opening(opening: &Opening) -> Option<String> {
    let why = match opening.reason {
        OpeningReason::BestRouteCrosses => "the best route found crosses here",
        OpeningReason::NoBetterRoute => "no better route found",
        OpeningReason::CriticalNet => "a critical net itself",
        OpeningReason::Fixed => "protected or not allowed to move",
        OpeningReason::NotTried => "not tried within the budget",
        // Ends of traces at pads always have these.
        OpeningReason::TooShort | OpeningReason::NoTrace => return None,
    };
    let at = opening
        .at_mm
        .map(|(x, y)| format!(" near ({x:.1}, {y:.1})"))
        .unwrap_or_default();
    Some(format!(
        "{} still opens {:.2} mm below {}{at}, {why}",
        opening.net.as_deref()?,
        opening.opened_mm,
        opening.below.join(" and "),
    ))
}

/// The gain for each net and the openings which stay.
pub(super) fn describe(report: &DetourReport) -> String {
    let mut parts: Vec<String> = report
        .after
        .iter()
        .map(|after| {
            let before = report.before.iter().find(|net| net.net == after.net);
            format!(
                "{} has {} under {:.0}% of its length, before {:.0}%",
                after.net,
                after.reference_net,
                after.covered_percent,
                before.map_or(after.covered_percent, |net| net.covered_percent),
            )
        })
        .collect();
    parts.extend(report.moved.iter().map(|moved| {
        let [vias_before, vias] = moved.vias;
        let vias = if vias == vias_before {
            "no more vias".to_owned()
        } else {
            format!("{vias} vias instead of {vias_before}")
        };
        format!(
            "moved {}: {:.1} mm of trace instead of {:.1} mm, {vias}",
            moved.net, moved.length_mm[1], moved.length_mm[0]
        )
    }));
    if report.moved.is_empty() {
        parts.push("nothing moved".into());
    }
    parts.extend(report.remaining.iter().filter_map(opening));
    parts.extend(report.remaining.iter().flat_map(way_out));
    parts.join("; ")
}

/// What a search for copper cannot know: a line may run through its part.
fn way_out(opening: &Opening) -> Vec<String> {
    let net = opening.net.as_deref().unwrap_or("the net");
    opening
        .enclosed
        .iter()
        .map(|pin| {
            let [from, to] = &pin.joined;
            format!(
                "{} is shut in by the trace from {from} to {to} below its own part. Look at the layout advice in the datasheet: if the part joins {from} and {to} inside, as arrays for ESD protection do, give the two sides of this line different net names, remove that trace and lead {net} out below the part",
                pin.pin
            )
        })
        .collect()
}
