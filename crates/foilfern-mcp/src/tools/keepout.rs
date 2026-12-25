//! Keepout areas of a board, for example below the heads of screws.

use std::collections::BTreeSet;

use foilfern_core::geometry::{Path, ZoneRules};
use foilfern_core::project::board::{Board, BoardZoneData};
use foilfern_core::types::{Layer, Point, Uuid};
use foilfern_editor::commands::{AddZone, BoardSelection, RemoveBoardItems, closed_path};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::board_edit;
use super::write::write;
use crate::error::{ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve;
use crate::session::Session;
use crate::units::PointMm;
use crate::views;

/// What stays out of an area.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Forbid {
    /// Traces, vias and pads.
    Copper,
    /// Copper pours.
    Planes,
    /// Openings in the solder mask.
    Exposure,
    /// Parts.
    Devices,
}

const RULES: [(&str, ZoneRules); 4] = [
    ("copper", ZoneRules::NO_COPPER),
    ("planes", ZoneRules::NO_PLANES),
    ("exposure", ZoneRules::NO_EXPOSURE),
    ("devices", ZoneRules::NO_DEVICES),
];

impl Forbid {
    fn rule(self) -> ZoneRules {
        match self {
            Self::Copper => ZoneRules::NO_COPPER,
            Self::Planes => ZoneRules::NO_PLANES,
            Self::Exposure => ZoneRules::NO_EXPOSURE,
            Self::Devices => ZoneRules::NO_DEVICES,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct KeepoutAddArgs {
    /// Parts with a circle of diameter around the middle of each, such as
    /// mounting holes for the heads of their screws, e.g. ["H1", "H2"].
    pub around: Vec<String>,
    /// Middle of one circle in board mm, instead of around.
    pub center: Option<PointMm>,
    /// Diameter of the circles in mm.
    pub diameter: Option<f64>,
    /// Corners of a polygon in board mm, instead of circles.
    pub outline: Vec<PointMm>,
    /// Copper layers, e.g. ["top", "in1_cu"] (default: all).
    pub layers: Vec<String>,
    /// What stays out (default: copper and planes).
    pub forbid: Vec<Forbid>,
    /// Board name, index or UUID (default: first board).
    pub board: Option<String>,
    /// Fail with `stale_revision` if the project revision differs.
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct KeepoutRemoveArgs {
    /// UUIDs from keepout_add or board_get.
    pub uuids: Vec<String>,
    /// Board name, index or UUID (default: first board).
    pub board: Option<String>,
    /// Fail with `stale_revision` if the project revision differs.
    pub expected_revision: Option<u64>,
}

fn keepout_json(zone: &BoardZoneData) -> Value {
    let layers: Vec<_> = zone.layers().iter().map(|layer| layer.id()).collect();
    let rules = RULES
        .iter()
        .filter(|(_, rule)| zone.rules().contains(*rule));
    let forbid: Vec<_> = rules.map(|(name, _)| name).collect();
    json!({"uuid": zone.uuid(), "layers": layers, "forbid": forbid,
        "outline": views::path(zone.outline())})
}

/// The keepout areas of a board.
pub(super) fn keepouts(board: &Board) -> Vec<Value> {
    board.zones().values().map(keepout_json).collect()
}

/// `keepout_add`.
pub fn keepout_add(session: &mut Session, args: KeepoutAddArgs) -> ToolResult<ToolOutput> {
    let project = session.project()?.project();
    let (_, id, board) = resolve::board(project, args.board.as_deref())?;
    let mut centers: Vec<Point> = Vec::new();
    for key in &args.around {
        let (part, _) = resolve::component(project, key)?;
        let device = board
            .device(part)
            .ok_or_else(|| ToolError::not_found(format!("{key} is not placed.")))?;
        centers.push(device.position());
    }
    centers.extend(args.center.map(PointMm::to_point).transpose()?);
    let outlines = match (centers.is_empty(), args.outline.is_empty(), args.diameter) {
        (false, true, Some(diameter)) => {
            let circle = Path::circle(board_edit::positive(diameter, "diameter")?);
            centers.iter().map(|at| circle.translated(*at)).collect()
        }
        (true, false, None) => {
            let points = args.outline.iter().map(|p| p.to_point());
            let points: Vec<_> = points.collect::<ToolResult<_>>()?;
            if points.iter().collect::<BTreeSet<_>>().len() < 3 {
                return Err(ToolError::invalid(
                    "An outline needs at least three distinct points.",
                ));
            }
            vec![closed_path(&points)]
        }
        _ => {
            return Err(ToolError::invalid(
                "Supply around or center with a diameter, or an outline.",
            ));
        }
    };
    let layers: BTreeSet<Layer> = if args.layers.is_empty() {
        board.copper_layers().into_iter().collect()
    } else {
        let layers = args.layers.iter().map(|l| board_edit::copper_layer(l));
        layers.collect::<ToolResult<_>>()?
    };
    let mut rules = ZoneRules::empty();
    for forbid in &args.forbid {
        rules |= forbid.rule();
    }
    if rules.is_empty() {
        rules = ZoneRules::NO_COPPER | ZoneRules::NO_PLANES;
    }
    let done = write(session, "keepout_add", args.expected_revision, |tx| {
        let mut added = Vec::new();
        for outline in outlines {
            added.push(tx.run(AddZone {
                board: Some(id),
                layers: layers.clone(),
                rules,
                outline,
            })?);
        }
        Ok(added)
    })?;
    let open = session.project()?;
    let zones = open.project().board(id);
    let zones = zones.map(Board::zones);
    let added: Vec<_> = done
        .value
        .iter()
        .filter_map(|uuid| Some(keepout_json(zones?.get(uuid)?)))
        .collect();
    done.output(
        open,
        format!(
            "Added {} keepout area(s). Copper which is there already stays, drc_run finds it. Pours keep out from the next fill on.",
            added.len()
        ),
        json!({"keepouts": added}),
    )
}

/// `keepout_remove`.
pub fn keepout_remove(session: &mut Session, args: KeepoutRemoveArgs) -> ToolResult<ToolOutput> {
    let project = session.project()?.project();
    let (_, id, board) = resolve::board(project, args.board.as_deref())?;
    let uuids = args.uuids.iter();
    let zones: BTreeSet<Uuid> = uuids
        .map(|uuid| resolve::required_uuid(uuid, "keepout"))
        .collect::<ToolResult<_>>()?;
    if zones.is_empty() {
        return Err(ToolError::invalid("Supply the uuids of keepout areas."));
    }
    if let Some(missing) = zones.iter().find(|uuid| !board.zones().contains_key(uuid)) {
        return Err(ToolError::not_found(format!(
            "There is no keepout area {missing} on the board."
        )));
    }
    let count = zones.len();
    let done = write(session, "keepout_remove", args.expected_revision, |tx| {
        Ok(tx.run(RemoveBoardItems {
            board: Some(id),
            selection: BoardSelection {
                zones: zones.into_iter().collect(),
                ..Default::default()
            },
        })?)
    })?;
    let open = session.project()?;
    let left = open.project().board(id).map(keepouts).unwrap_or_default();
    done.output(
        open,
        format!("Removed {count} keepout area(s)."),
        json!({"keepouts": left}),
    )
}
