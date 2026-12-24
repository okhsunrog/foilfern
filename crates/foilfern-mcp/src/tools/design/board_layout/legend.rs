//! Bounded legend searches inside the detached declarative board transaction.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::board::{Board, BoardItem};
use foilfern_core::project::{BoardId, BoardMutation, Mutation};
use foilfern_core::types::{PositiveLength, UnsignedLength};
use foilfern_editor::Transaction;
use foilfern_editor::legend_placement::{LegendObstacles, compact};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::tools::board_edit::BoardTextTarget;
use crate::units::{PointMm, angle, length};
use crate::{resolve, views};

/// Explicit reasons a legend pose is not clear, in the order of the checks.
pub(crate) fn blocked_by(
    check: &foilfern_editor::legend_placement::LegendCheck,
    unknown_devices: &[foilfern_core::types::Uuid],
) -> Vec<&'static str> {
    [
        (check.outside_board, "outside_board"),
        (check.mask_overlap, "mask_overlap"),
        (!check.courtyard_overlaps.is_empty(), "courtyard_overlap"),
        (check.text_overlap, "text_overlap"),
        (!unknown_devices.is_empty(), "unknown_device_geometry"),
    ]
    .into_iter()
    .filter_map(|(hit, reason)| hit.then_some(reason))
    .collect()
}

/// Designators of devices by component UUID, for readable diagnostics.
pub(crate) fn designators(
    project: &foilfern_core::project::Project,
    devices: &[foilfern_core::types::Uuid],
) -> Vec<String> {
    devices
        .iter()
        .map(|uuid| {
            project
                .circuit()
                .component_instance(foilfern_core::project::ComponentInstanceId(*uuid))
                .map_or_else(|| uuid.to_string(), |c| c.name().as_str().to_owned())
        })
        .collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PackLegend {
    /// Text height, at least the board's minimum and at most 10 mm.
    height_mm: f64,
    /// Positive stroke width respecting board rules and smaller than the height.
    stroke_width_mm: f64,
    /// Box separation from adjacent labels and bodies (default 0.2 mm, maximum 5 mm).
    gap_mm: Option<f64>,
    /// Optional overrides keyed exactly like placements. Applied only on initial placement.
    #[serde(default)]
    pub(super) labels: BTreeMap<String, NameLabel>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NameLabel {
    /// Single-line template. Omit for the native name. Use {{VALUE}} for a wire pad.
    text: Option<String>,
    /// Optional fixed center in board coordinates. Otherwise search around the footprint.
    position: Option<PointMm>,
    /// Absolute angle for a fixed center (default zero).
    rotation: Option<f64>,
}

impl PackLegend {
    pub(super) fn style(self, board: &Board) -> ToolResult<compact::Style> {
        if let Some(key) = self.labels.keys().next() {
            return Err(ToolError::invalid(format!(
                "Unknown pack_legend placement key {key:?}."
            )));
        }
        style(
            board,
            self.height_mm,
            self.stroke_width_mm,
            self.gap_mm.unwrap_or(0.2),
        )
    }
}

/// Checked dimensions of names, in millimeters.
pub(crate) fn style(
    board: &Board,
    height: f64,
    stroke_width: f64,
    gap: f64,
) -> ToolResult<compact::Style> {
    let height = PositiveLength::new(length(height)?)?;
    let stroke_width = PositiveLength::new(length(stroke_width)?)?;
    let gap = UnsignedLength::new(length(gap)?)?;
    let rules = &board.settings().drc_settings;
    if *height < *rules.min_silkscreen_text_height()
        || *stroke_width < *rules.min_silkscreen_width()
        || stroke_width >= height
        || height.to_mm() > 10.
        || gap.to_mm() > 5.
    {
        return Err(ToolError::invalid(
            "Invalid legend dimensions. Respect the board's minimum text height and stroke width, use a stroke narrower than the height, a height up to 10 mm and a gap up to 5 mm.",
        ));
    }
    Ok(compact::Style {
        height,
        stroke_width,
        gap,
    })
}

impl NameLabel {
    pub(super) fn resolve(self) -> ToolResult<compact::Label> {
        if self
            .text
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.chars().any(char::is_control))
        {
            return Err(ToolError::invalid(
                "A legend label must contain visible single-line text.",
            ));
        }
        let fixed = match self.position {
            Some(p) => Some((p.to_point()?, angle(self.rotation.unwrap_or(0.))?)),
            None if self.rotation.is_some() => {
                return Err(ToolError::invalid(
                    "Supply a fixed label position with rotation.",
                ));
            }
            None => None,
        };
        Ok(compact::Label {
            template: self.text,
            fixed,
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    /// Search up to 16 labels, with up to 32 ordered candidates each.
    #[default]
    Search,
    /// Stage up to 256 explicit positions and check their final geometry together.
    Joint,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LegendPlacement {
    /// Scoped target from board_legend_list, on this layout's board.
    target: BoardTextTarget,
    /// Up to 32 poses, tried in order; first geometrically clear pose wins.
    candidates: Vec<TextPose>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextPose {
    position: PointMm,
    /// Absolute angle; defaults to the current text rotation.
    rotation: Option<f64>,
}

fn geometry_error(error: foilfern_core::project::board::drc::Error) -> ToolError {
    ToolError::new(
        ErrorKind::Internal,
        format!("Legend geometry could not be checked: {error}"),
    )
}

pub(super) fn apply(
    requests: Vec<LegendPlacement>,
    mode: Mode,
    tx: &mut Transaction<'_>,
    id: BoardId,
    diff: &mut Vec<Value>,
    checkpoint: &mut impl FnMut() -> ToolResult<()>,
) -> ToolResult<Vec<Value>> {
    if mode == Mode::Search && requests.len() > 16 {
        return Err(ToolError::invalid(
            "At most 16 legend searches per document. Use legend_mode=joint for up to 256 single-pose targets.",
        ));
    }
    if mode == Mode::Joint
        && (!(1..=256).contains(&requests.len())
            || requests.iter().any(|r| r.candidates.len() != 1))
    {
        return Err(ToolError::invalid(
            "Joint placement requires 1–256 legend targets with exactly one candidate each.",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut reports = Vec::new();
    for request in requests {
        checkpoint()?;
        if !(1..=32).contains(&request.candidates.len()) {
            return Err(ToolError::invalid("Supply 1–32 legend candidate poses."));
        }
        let project = tx.project();
        let (_, target_board, board) = resolve::board(project, Some(&request.target.board))?;
        if target_board != id {
            return Err(ToolError::invalid(
                "Legend target belongs to a different board.",
            ));
        }
        let component = request
            .target
            .component
            .as_deref()
            .map(|key| resolve::component(project, key).map(|(id, _)| id))
            .transpose()?;
        let mut device = component
            .map(|key| {
                board
                    .device(key)
                    .cloned()
                    .ok_or_else(|| ToolError::not_found("Legend device is not placed."))
            })
            .transpose()?;
        let uuid = resolve::required_uuid(&request.target.uuid, "legend text")?;
        if !seen.insert((component, uuid)) {
            return Err(ToolError::invalid("Duplicate legend target."));
        }
        let old = device
            .as_ref()
            .map_or(board.stroke_texts(), |d| d.stroke_texts())
            .get(&uuid)
            .ok_or_else(|| ToolError::not_found("Legend text does not exist."))?;
        if old.locked() {
            return Err(ToolError::new(ErrorKind::Refused, "Legend text is locked."));
        }
        if !board
            .settings()
            .silkscreen_layers_top
            .contains(&old.layer())
            && !board
                .settings()
                .silkscreen_layers_bot
                .contains(&old.layer())
        {
            return Err(ToolError::invalid(
                "Target is not on a configured silkscreen layer.",
            ));
        }
        if board
            .settings()
            .silkscreen_layers_top
            .contains(&old.layer())
            && board
                .settings()
                .silkscreen_layers_bot
                .contains(&old.layer())
        {
            return Err(ToolError::invalid(
                "Legend layer is configured for both sides; select unambiguous silkscreen layers first.",
            ));
        }
        // Joint edits do not choose among alternatives. Only the detached
        // final state is meaningful: staging a swap must not collide with
        // the second label's old position. The final review is mandatory.
        let obstacles = (mode == Mode::Search)
            .then(|| LegendObstacles::new(project, board, old, device.as_ref()))
            .transpose()
            .map_err(geometry_error)?;
        let mut attempts = Vec::new();
        let mut chosen = None;
        for pose in request.candidates {
            checkpoint()?;
            let mut text = old.clone();
            text.set_position(pose.position.to_point()?);
            if let Some(rotation) = pose.rotation {
                text.set_rotation(angle(rotation)?);
            }
            let Some(obstacles) = &obstacles else {
                chosen = Some(text);
                break;
            };
            let check = obstacles
                .check(project, board, &text, device.as_ref())
                .map_err(geometry_error)?;
            let clear = check.clear() && obstacles.unknown_devices.is_empty();
            let blocked = blocked_by(&check, &obstacles.unknown_devices);
            attempts.push(json!({"position":views::point(text.position()),"rotation":text.rotation().to_deg(),"clear":clear,"blocked_by":blocked,"checks":check}));
            if clear {
                chosen = Some(text);
                break;
            }
        }
        let mut report = json!({"target":{"board":id,"component":component,"uuid":uuid},
            "applicable":false,"attempts":attempts});
        if let Some(obstacles) = obstacles {
            report["applicable"] = json!(chosen.is_some());
            report["outline_fallbacks"] = json!(obstacles.outline_fallbacks);
            report["estimated_courtyards"] =
                json!(designators(project, &obstacles.estimated_courtyards));
            report["unknown_devices"] = json!(obstacles.unknown_devices);
            report["unknown_designators"] = json!(designators(project, &obstacles.unknown_devices));
        } else {
            report["mode"] = json!("joint");
        }
        if let Some(text) = chosen {
            report["text"] =
                crate::tools::board_edit::legend_json(project, board, &text, device.as_ref())?;
            let before =
                crate::tools::board_edit::legend_json(project, board, old, device.as_ref())?;
            report["edit"] = crate::tools::board_edit::text_edit_json(&before, &report["text"]);
            if text != *old {
                diff.push(json!({"field":"board_legend","board":id,"component":component,"uuid":uuid,
                    "before":{"position":views::point(old.position()),"rotation":old.rotation().to_deg()},
                    "after":{"position":views::point(text.position()),"rotation":text.rotation().to_deg()},
                    "edit":report["edit"]}));
                let mutation = if let Some(device) = device.as_mut() {
                    device.insert_stroke_text(text);
                    BoardMutation::UpdateDevice {
                        board: id,
                        device: device.clone(),
                    }
                } else {
                    BoardMutation::UpdateItem {
                        board: id,
                        item: BoardItem::StrokeText(text),
                    }
                };
                tx.apply(Mutation::Board(mutation))?;
            }
        }
        reports.push(report);
    }
    Ok(reports)
}

/// Recheck the final board after any authorized routing repair changed mask openings.
pub(super) fn review(
    project: &foilfern_core::project::Project,
    id: BoardId,
    reports: &mut [Value],
    mut checkpoint: impl FnMut() -> ToolResult<()>,
) -> ToolResult<()> {
    let board = super::board(project, id)?;
    let mut sides = BTreeMap::new();
    for report in reports {
        checkpoint()?;
        let joint = report["mode"] == "joint";
        if !joint && report["applicable"] != true {
            continue;
        }
        let target: BoardTextTarget = serde_json::from_value(report["target"].clone())
            .map_err(|error| ToolError::new(ErrorKind::Internal, error.to_string()))?;
        let component = target
            .component
            .as_deref()
            .map(|key| resolve::component(project, key).map(|(id, _)| id))
            .transpose()?;
        let device = component
            .map(|id| {
                board
                    .device(id)
                    .ok_or_else(|| ToolError::not_found("Reviewed legend device disappeared."))
            })
            .transpose()?;
        let uuid = resolve::required_uuid(&target.uuid, "legend text")?;
        let text = device
            .map_or(board.stroke_texts(), |d| d.stroke_texts())
            .get(&uuid)
            .ok_or_else(|| ToolError::not_found("Reviewed legend text disappeared."))?;
        let top = board
            .settings()
            .silkscreen_layers_top
            .contains(&text.layer());
        let obstacles = match sides.entry(top) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry
                .insert(LegendObstacles::for_side(project, board, top).map_err(geometry_error)?),
        };
        let check = obstacles
            .check(project, board, text, device)
            .map_err(geometry_error)?;
        let clear = check.clear() && obstacles.unknown_devices.is_empty();
        if joint {
            report["attempts"] = json!([{"position":views::point(text.position()),
                "rotation":text.rotation().to_deg(),"clear":clear,
                "blocked_by":blocked_by(&check, &obstacles.unknown_devices),"checks":check}]);
            report["outline_fallbacks"] = json!(obstacles.outline_fallbacks);
            report["estimated_courtyards"] =
                json!(designators(project, &obstacles.estimated_courtyards));
            report["unknown_devices"] = json!(obstacles.unknown_devices);
            report["unknown_designators"] = json!(designators(project, &obstacles.unknown_devices));
        }
        report["applicable"] = json!(clear);
        report["final_checks"] = json!(check);
    }
    Ok(())
}

/// Explicit searches own the supplied device annotations in this document.
pub(super) fn explicit_components(
    requests: &[LegendPlacement],
    project: &foilfern_core::project::Project,
) -> ToolResult<BTreeSet<foilfern_core::project::ComponentInstanceId>> {
    requests
        .iter()
        .filter_map(|request| request.target.component.as_deref())
        .map(|key| resolve::component(project, key).map(|(id, _)| id))
        .collect()
}
