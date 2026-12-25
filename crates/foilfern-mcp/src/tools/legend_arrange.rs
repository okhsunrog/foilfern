//! Names of placed parts on the silkscreen: finding places for them, and
//! leaving them out.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::board::{Board, BoardDevice, BoardStrokeTextData};
use foilfern_core::project::{BoardMutation, ComponentInstanceId, Mutation, Project};
use foilfern_core::types::Layer;
use foilfern_editor::legend_placement::compact::{
    self, BoxConflict, Label, PackingFailure, Unplaced,
};
use foilfern_editor::legend_placement::initial::InitialLegendStatus as Status;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve;
use crate::session::Session;
use crate::tools::design::{legend_designators, legend_style};
use crate::tools::write::write;
use crate::views;

/// Text of a printed name.
pub(super) const NAME: &str = "{{NAME}}";

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct LegendArrangeArgs {
    /// Board name, index or UUID (default: first board).
    pub board: Option<String>,
    /// Designators of the parts whose names may move. Default: all parts
    /// with a printed name.
    pub parts: Vec<String>,
    /// Parts whose names stay as they are, e.g. those placed by hand.
    pub except: Vec<String>,
    /// Text height of these names in mm (default 0.8, at least the board's minimum).
    #[serde(alias = "height")]
    pub height_mm: Option<f64>,
    /// Stroke width in mm (default 0.15, at least the board's minimum).
    pub stroke_width_mm: Option<f64>,
    /// Space to other texts and bodies in mm (default 0.15).
    pub gap_mm: Option<f64>,
    /// Take the names off the board which find no clear place beside their
    /// part, first those of resistors, capacitors and inductors. By default
    /// they stay where they are and are listed.
    pub hide_without_place: bool,
    /// Also find places for names which were hidden before.
    pub include_hidden: bool,
    /// Fail with `stale_revision` if the project revision differs.
    pub expected_revision: Option<u64>,
}

/// The printed name of a part, if it has one.
fn printed_name<'a>(board: &Board, device: &'a BoardDevice) -> Option<&'a BoardStrokeTextData> {
    let settings = board.settings();
    let mut texts = device.stroke_texts().values();
    texts.find(|text| {
        let layer = text.layer();
        text.text() == NAME
            && (settings.silkscreen_layers_top.contains(&layer)
                || settings.silkscreen_layers_bot.contains(&layer))
    })
}

fn parts(p: &Project, keys: &[String]) -> ToolResult<BTreeSet<ComponentInstanceId>> {
    let part = |key: &String| resolve::component(p, key).map(|(id, _)| id);
    keys.iter().map(part).collect()
}

/// What stands around a name which found no place.
fn obstacles(p: &Project, failure: &PackingFailure) -> Vec<String> {
    let name = |id: &ComponentInstanceId| resolve::designator(p, *id);
    let conflicts = failure.box_conflicts.iter();
    let named = conflicts.map(|conflict| match conflict {
        BoxConflict::BoardEdge => "the board edge".to_owned(),
        BoxConflict::StopMask => "a pad or mask opening".to_owned(),
        BoxConflict::Body(id) => name(id),
        BoxConflict::Text(Some(id), _) => format!("a text of {}", name(id)),
        BoxConflict::Text(None, _) => "a board text".to_owned(),
        BoxConflict::Reserved(id) => format!("the name of {}", name(id)),
        BoxConflict::Nearer(id) => format!("a clear place nearer to {}", name(id)),
    });
    let mut named: BTreeSet<_> = named.collect();
    if let Some(check) = &failure.exact_checks {
        let hits = [
            (check.outside_board, "the board edge"),
            (check.mask_overlap, "a pad or mask opening"),
            (check.text_overlap, "another text"),
        ];
        named.extend(hits.iter().filter(|hit| hit.0).map(|hit| hit.1.to_owned()));
        named.extend(legend_designators(p, &check.courtyard_overlaps));
    }
    named.into_iter().collect()
}

/// `legend_arrange`.
pub fn legend_arrange(session: &mut Session, args: LegendArrangeArgs) -> ToolResult<ToolOutput> {
    let project = session.project()?.project();
    let (_, id, board) = resolve::board(project, args.board.as_deref())?;
    let style = legend_style(board, args.height_mm, args.stroke_width_mm, args.gap_mm)?;
    let except = parts(project, &args.except)?;
    let mut chosen = parts(project, &args.parts)?;
    let every = chosen.is_empty();
    if every {
        chosen = board.devices().keys().copied().collect();
    }
    let mut labels = BTreeMap::new();
    let mut skipped = Vec::new();
    let mut shown = Vec::new();
    for part in chosen.difference(&except) {
        let reason = match board.device(*part) {
            None => Some("not_placed"),
            Some(device) => match printed_name(board, device) {
                None if args.include_hidden => {
                    let key = resolve::designator(project, *part);
                    match show_names(project, board, &[key], true) {
                        Ok(mut device) if !device.is_empty() => {
                            shown.append(&mut device);
                            None
                        }
                        _ => Some("no_name_to_show"),
                    }
                }
                None if every => continue,
                None => Some("no_printed_name"),
                Some(text) if text.locked() || device.locked() => Some("locked"),
                // Imported footprints can have it twice or on another layer.
                Some(_) if compact::name_field(board, device).is_none() => {
                    Some("unusual_name_field")
                }
                Some(_) => None,
            },
        };
        match reason {
            Some(reason) => skipped.push((*part, reason)),
            None => {
                labels.insert(*part, Label::default());
            }
        }
    }
    if labels.is_empty() {
        return Err(ToolError::invalid(
            "None of these parts has an unlocked, printed name on this board.",
        ));
    }
    let count = labels.len();
    let unplaced = if args.hide_without_place {
        Unplaced::IsHidden
    } else {
        Unplaced::Stays
    };
    let done = write(session, "legend_arrange", args.expected_revision, |tx| {
        for device in shown {
            let shown = BoardMutation::UpdateDevice { board: id, device };
            tx.apply(Mutation::Board(shown))?;
        }
        compact::place::<ToolError>(tx, id, labels, style, unplaced, || Ok(()))
    })?;
    let open = session.project()?;
    let p = open.project();
    let board = p.board(id);
    let board = board.ok_or_else(|| ToolError::not_found("Board not found."))?;
    let mut placed = Vec::new();
    let mut without = Vec::new();
    let mut astray = Vec::new();
    for report in &done.value {
        let part = resolve::designator(p, report.component);
        let text = board.device(report.component);
        let text = text.and_then(|device| device.stroke_texts().get(&report.text));
        if matches!(report.status, Status::Moved | Status::Unchanged) {
            let mut row = json!({"part": part, "moved": report.status == Status::Moved,
                "position": text.map(|text| views::point(text.position())),
                "rotation": text.map(|text| views::angle(text.rotation()))});
            if let Some(other) = report.nearer {
                let other = resolve::designator(p, other);
                astray.push(format!("{part} (at {other})"));
                row["nearer_to"] = json!(other);
            }
            placed.push(row);
        } else {
            let around = report.packing_failure.as_deref().map(|f| obstacles(p, f));
            let mut row = json!({"part": part, "hidden": report.status == Status::Hidden,
                "between": around.unwrap_or_default()});
            if let Some(error) = &report.error {
                row["error"] = json!(error);
            }
            let unknown = legend_designators(p, &report.unknown_devices);
            if !unknown.is_empty() {
                row["unknown_size"] = json!(unknown);
            }
            without.push(row);
        }
    }
    let skipped: Vec<Value> = skipped
        .iter()
        .map(|(part, reason)| json!({"part": resolve::designator(p, *part), "reason": reason}))
        .collect();
    let (hidden, left): (Vec<&Value>, Vec<_>) = (without.iter()).partition(|r| r["hidden"] == true);
    let mut summary = format!(
        "{} of {count} names have a clear place beside their part.",
        placed.len()
    );
    if !hidden.is_empty() {
        summary.push_str(&format!(" {} without one are hidden.", hidden.len()));
    }
    let names: Vec<_> = left.iter().filter_map(|row| row["part"].as_str()).collect();
    let mut warnings = Vec::new();
    if !names.is_empty() {
        warnings.push(format!(
            "No clear place for {}. Try a smaller height_mm or gap_mm, hide them with hide_without_place, or place them with board_text_edit.",
            names.join(", ")
        ));
    }
    if !astray.is_empty() {
        warnings.push(format!(
            "These names are clear, but stand nearer to another part and read as its name: {}. hide_without_place hides such names too.",
            astray.join(", ")
        ));
    }
    let result = json!({"placed": placed, "without_place": without, "skipped": skipped});
    Ok(done.output(open, summary, result)?.warnings(warnings))
}

/// Takes the names of these parts off the silkscreen, or puts back those of
/// their footprints. `changed` holds devices with other edits.
pub(super) fn show_names(
    p: &Project,
    board: &Board,
    keys: &[String],
    show: bool,
) -> ToolResult<Vec<BoardDevice>> {
    let mut changed = Vec::new();
    for part in parts(p, keys)? {
        let name = resolve::designator(p, part);
        let device = board.device(part);
        let device =
            device.ok_or_else(|| ToolError::not_found(format!("{name} is not placed.")))?;
        let mut device = device.clone();
        let own: Vec<_> = device
            .stroke_texts()
            .values()
            .filter(|text| text.text() == NAME)
            .map(BoardStrokeTextData::uuid)
            .collect();
        if show {
            if !own.is_empty() {
                continue;
            }
            let footprint = device.footprint(p.library())?;
            let texts = device.default_stroke_texts(footprint);
            let layers = [Layer::TOP_NAMES, Layer::BOT_NAMES];
            let names = texts
                .iter()
                .filter(|text| text.text() == NAME && layers.contains(&text.layer()));
            let names: Vec<_> = names
                .map(|text| BoardStrokeTextData::from_stroke_text(text, device.locked()))
                .collect();
            if names.is_empty() {
                return Err(ToolError::invalid(format!(
                    "The footprint of {name} has no name to show."
                )));
            }
            for text in names {
                device.insert_stroke_text(text);
            }
        } else {
            for uuid in &own {
                device.remove_stroke_text(uuid);
            }
            if own.is_empty() {
                continue;
            }
        }
        changed.push(device);
    }
    Ok(changed)
}
