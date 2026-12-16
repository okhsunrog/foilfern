//! Optional packing of the printed name on each newly placed device.
//!
//! The search order is specific to board legends: reserve fixed labels, then
//! give scarce perimeter positions to the most constrained names. Envelope
//! tests only prune candidates. Native stroke and DRC geometry decide the
//! chosen pose, including at rounded board edges and cutouts.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::board::{Board, BoardDevice, BoardStrokeTextData};
use foilfern_core::project::{BoardId, BoardMutation, ComponentInstanceId, Mutation, Project};
use foilfern_core::types::{
    Alignment, Angle, HAlign, Layer, Length, Point, PositiveLength, UnsignedLength, Uuid, VAlign,
};
use foilfern_core::utils::rational_union::{Point as Vertex, Region};
use foilfern_i18n::tr;

use super::initial::{self, InitialLegendReport, InitialLegendStatus};
use super::{LegendCheck, LegendObstacles};
use crate::commands::placement::Rect;
use crate::{Error, Transaction};

/// Explicitly requested size and separation for new name fields only.
#[derive(Clone, Copy)]
pub struct Style {
    pub height: PositiveLength,
    pub stroke_width: PositiveLength,
    /// Margin for conservative box pruning, independent of the DRC minimum.
    pub gap: UnsignedLength,
}

/// A label override can be anchored at an exact center in board coordinates.
#[derive(Debug, Default)]
pub struct Label {
    pub template: Option<String>,
    pub fixed: Option<(Point, Angle)>,
}

/// Conservative envelope conflicts. They can reject a location even where
/// the actual ink would have been clear. A mask is a union without pad IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BoxConflict {
    BoardEdge,
    StopMask,
    Body(ComponentInstanceId),
    Text(Option<ComponentInstanceId>, Uuid),
    Reserved(ComponentInstanceId),
}

/// Keep one example per failed search, never the whole candidate lattice.
#[derive(Debug)]
pub struct PackingFailure {
    pub fixed: bool,
    /// The fixed request, last exact trial, first reserved candidate or
    /// nearest rejected box. Absent when the footprint cannot be evaluated.
    pub proposed: Option<BoardStrokeTextData>,
    pub box_conflicts: BTreeSet<BoxConflict>,
    pub exact_checks: Option<LegendCheck>,
}

struct Task {
    component: ComponentInstanceId,
    name: String,
    original: BoardStrokeTextData,
    proposed: BoardStrokeTextData,
    fixed: bool,
    fixed_conflicts: BTreeSet<BoxConflict>,
    candidates: Vec<Candidate>,
}

struct Candidate {
    score: i32,
    position: Point,
    rotation: Angle,
    bounds: Rect,
}

fn geometry(e: impl std::fmt::Display) -> Error {
    Error::InvalidArgument(e.to_string())
}

// Round outwards; exact rational contours are retained for the final test.
fn envelope((min, max): &(Vertex, Vertex)) -> Result<Rect, Error> {
    let overflow = |_| geometry(foilfern_core::utils::rational_union::Error::CoordinateOutOfRange);
    Ok(Rect {
        min: Point::from_nm(
            i64::try_from(min.x.floor()).map_err(overflow)?,
            i64::try_from(min.y.floor()).map_err(overflow)?,
        ),
        max: Point::from_nm(
            i64::try_from(max.x.ceil()).map_err(overflow)?,
            i64::try_from(max.y.ceil()).map_err(overflow)?,
        ),
    })
}

fn bounds(region: &Region) -> Result<Option<Rect>, Error> {
    let rectangles = region
        .path_bounds()
        .iter()
        .map(envelope)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Rect::bounding(
        rectangles.into_iter().flat_map(|r| [r.min, r.max]),
    ))
}

struct Space {
    board: Rect,
    fixed: Vec<(Rect, BoxConflict)>,
    reserved: Vec<(Rect, ComponentInstanceId)>,
    gap: Length,
}

impl Space {
    fn new(obstacles: &LegendObstacles, gap: Length) -> Result<Self, Error> {
        let board = bounds(&obstacles.board)?.ok_or_else(|| {
            Error::InvalidArgument(tr!(
                "librepcb::editor::CmdAddDeviceToBoard",
                "No board area for legend placement."
            ))
        })?;
        let mut fixed = Vec::new();
        for &(uuid, ref region) in &obstacles.courtyards {
            for path in region.path_bounds() {
                fixed.push((
                    envelope(path)?.expanded(gap),
                    BoxConflict::Body(ComponentInstanceId(uuid)),
                ));
            }
        }
        let edge = obstacles.clearance.max(gap);
        for path in obstacles.mask.path_bounds() {
            fixed.push((envelope(path)?.expanded(edge), BoxConflict::StopMask));
        }
        for (&(owner, uuid), region) in &obstacles.other_texts {
            if let Some(b) = bounds(region)? {
                fixed.push((
                    b.expanded(gap),
                    BoxConflict::Text(owner.map(ComponentInstanceId), uuid),
                ));
            }
        }
        Ok(Self {
            board: board.expanded(-edge),
            fixed,
            reserved: Vec::new(),
            gap,
        })
    }

    fn accepts(&self, area: &Rect) -> bool {
        self.board.contains(area) && !self.fixed.iter().any(|(b, _)| b.intersects(area))
    }
}

fn local_ink(
    project: &Project,
    board: &Board,
    device: &BoardDevice,
    text: &mut BoardStrokeTextData,
    rotation: Angle,
) -> Result<Rect, Error> {
    text.set_position(Point::ORIGIN);
    text.set_rotation(rotation);
    let source = super::stroke(project, board, text, Some(device)).map_err(geometry)?;
    let ink = super::text_region(&source, Length::ZERO).map_err(geometry)?;
    bounds(&ink)?.ok_or_else(|| {
        Error::InvalidArgument(tr!(
            "librepcb::editor::CmdAddDeviceToBoard",
            "The requested legend label has no visible strokes."
        ))
    })
}

impl Task {
    fn prepare(
        &mut self,
        project: &Project,
        board: &Board,
        device: &BoardDevice,
        space: &Space,
        body: Rect,
    ) -> Result<(), Error> {
        if self.fixed {
            let position = self.proposed.position();
            let rotation = self.proposed.rotation();
            let local = local_ink(project, board, device, &mut self.proposed, rotation)?;
            self.proposed.set_position(position);
            let area = local.translated(position);
            if !space.board.contains(&Rect {
                min: position,
                max: position,
            }) || !space.board.contains(&area)
            {
                self.fixed_conflicts.insert(BoxConflict::BoardEdge);
            }
            for (bounds, conflict) in &space.fixed {
                if bounds.intersects(&area) {
                    self.fixed_conflicts.insert(*conflict);
                }
            }
            if self.fixed_conflicts.is_empty() {
                self.candidates.push(Candidate {
                    score: 0,
                    position,
                    rotation,
                    bounds: area,
                });
            }
            return Ok(());
        }
        let center = |p: Rect| (p.min + p.max) / 2;
        let device_center = center(body);
        let margin = space.gap;
        // Refine the original lattice to 0.25 mm to find narrow slots.
        // Keep the search radius at 6 mm and cap the retained options.
        let mut nearest = None::<Candidate>;
        for rotation in [Angle::DEG0, Angle::DEG90] {
            let ink = local_ink(project, board, device, &mut self.proposed, rotation)?;
            let aligned = device_center - center(ink);
            let edges = [
                Point::new(aligned.x, body.max.y + margin - ink.min.y),
                Point::new(aligned.x, body.min.y - margin - ink.max.y),
                Point::new(body.max.x + margin - ink.min.x, aligned.y),
                Point::new(body.min.x - margin - ink.max.x, aligned.y),
            ];
            for (edge, anchor) in edges.into_iter().enumerate() {
                let horizontal = edge < 2;
                let penalty = i32::from(horizontal != (rotation == Angle::DEG0)) * 12
                    + i32::from(rotation != Angle::DEG0);
                for normal in 0i32..=24 {
                    for along in -24i32..=24 {
                        let distance = normal * normal + along * along;
                        if distance > 576 {
                            continue;
                        }
                        let delta = if edge % 2 == 0 { normal } else { -normal };
                        let (x, y) = if horizontal {
                            (along, delta)
                        } else {
                            (delta, along)
                        };
                        let position =
                            anchor + Point::from_nm(i64::from(x) * 250_000, i64::from(y) * 250_000);
                        let area = ink.translated(position);
                        let option = Candidate {
                            score: distance + penalty,
                            position,
                            rotation,
                            bounds: area,
                        };
                        if space.accepts(&area) {
                            self.candidates.push(option);
                        } else if self.candidates.is_empty()
                            && nearest
                                .as_ref()
                                .is_none_or(|first| option.score < first.score)
                        {
                            nearest = Some(option);
                        }
                    }
                }
            }
        }
        self.candidates.sort_by_key(|c| c.score);
        // Keep spatially distinct alternatives ahead of the cap. A dense
        // cluster of near-identical translations can otherwise hide an
        // available slot on a different edge of the footprint.
        let mut cells = BTreeSet::new();
        self.candidates.retain(|candidate| {
            cells.insert((
                candidate.position.x.to_nm().div_euclid(500_000),
                candidate.position.y.to_nm().div_euclid(500_000),
                candidate.rotation,
            ))
        });
        self.candidates.truncate(256);
        if self.candidates.is_empty()
            && let Some(example) = nearest
        {
            self.proposed.set_position(example.position);
            self.proposed.set_rotation(example.rotation);
            if !space.board.contains(&example.bounds) {
                self.fixed_conflicts.insert(BoxConflict::BoardEdge);
            }
            for (bounds, owner) in &space.fixed {
                if bounds.intersects(&example.bounds) {
                    self.fixed_conflicts.insert(*owner);
                }
            }
        }
        Ok(())
    }
}

fn task(
    project: &Project,
    board: &Board,
    component: ComponentInstanceId,
    style: Style,
    label: Label,
) -> Result<Task, Error> {
    let device = board
        .device(component)
        .ok_or_else(|| Error::not_found("Device", component))?;
    let name = project
        .circuit()
        .component_instance(component)
        .ok_or_else(|| Error::not_found("Component", component))?
        .name()
        .as_str()
        .to_owned();
    let top = !device.mirrored();
    let layer = if top {
        Layer::TOP_NAMES
    } else {
        Layer::BOT_NAMES
    };
    let settings = board.settings();
    let mut names = device
        .stroke_texts()
        .values()
        .filter(|t| t.layer() == layer && t.text() == "{{NAME}}");
    let Some(text) = names
        .next()
        .filter(|t| {
            !t.locked()
                && !device.locked()
                && settings.silkscreen_layers_top.contains(&layer) == top
                && settings.silkscreen_layers_bot.contains(&layer) != top
        })
        .filter(|_| names.next().is_none())
    else {
        return Err(Error::InvalidArgument(tr!(
            "librepcb::editor::CmdAddDeviceToBoard",
            "Compact legend placement requires one unlocked, printed name field on {0}.",
            name
        )));
    };
    let mut proposed = text.clone();
    proposed.set_height(style.height);
    proposed.set_stroke_width(style.stroke_width.into());
    proposed.set_align(Alignment::new(HAlign::Center, VAlign::Center));
    if let Some(template) = label.template {
        proposed.set_text(template);
    }
    if let Some((position, rotation)) = label.fixed {
        proposed.set_position(position);
        proposed.set_rotation(rotation);
    }
    Ok(Task {
        component,
        name,
        original: text.clone(),
        proposed,
        fixed: label.fixed.is_some(),
        fixed_conflicts: BTreeSet::new(),
        candidates: Vec::new(),
    })
}

/// Assign the most constrained labels first. If one automatic label blocks a
/// later name, try a bounded relocation in the same list of legal boxes.
/// The result only sets the order for the full ink checks below.
fn reservations<E>(
    choices: &[(&[Candidate], bool)],
    gap: Length,
    mut checkpoint: impl FnMut() -> Result<(), E>,
) -> Result<Vec<Option<usize>>, E> {
    const MAX_RELOCATIONS: usize = 2048;
    let mut placed = vec![None; choices.len()];
    let mut taken = vec![None::<Rect>; choices.len()];
    // Update the number of available choices after each placement: one
    // reserved slot may be the last usable slot of a neighbour.
    let mut free: Vec<Vec<usize>> = choices
        .iter()
        .map(|(options, _)| (0..options.len()).collect())
        .collect();
    loop {
        checkpoint()?;
        let Some(i) = (0..choices.len())
            .filter(|&j| !free[j].is_empty())
            .min_by_key(|&j| (!choices[j].1, free[j].len(), j))
        else {
            break;
        };
        let j = free[i][0];
        let bounds = choices[i].0[j].bounds.expanded(gap);
        taken[i] = Some(bounds);
        placed[i] = Some(j);
        free[i].clear();
        for (k, options) in free.iter_mut().enumerate() {
            options.retain(|&s| !bounds.intersects(&choices[k].0[s].bounds));
        }
    }
    for (i, &(options, fixed)) in choices.iter().enumerate() {
        if fixed || placed[i].is_some() {
            continue;
        }
        checkpoint()?;
        let mut budget = MAX_RELOCATIONS;
        'candidate: for (j, candidate) in options.iter().enumerate() {
            let mut owners = taken.iter().enumerate().filter_map(|(id, r)| {
                r.is_some_and(|b| b.intersects(&candidate.bounds))
                    .then_some(id)
            });
            if let Some(owner) = owners.next() {
                if choices[owner].1 || owners.next().is_some() {
                    continue;
                }
                let mut replacement = None;
                for (idx, alternative) in choices[owner].0.iter().enumerate() {
                    if budget == 0 {
                        break 'candidate;
                    }
                    budget -= 1;
                    if alternative
                        .bounds
                        .intersects(&candidate.bounds.expanded(gap))
                        || taken.iter().enumerate().any(|(id, r)| {
                            id != owner && r.is_some_and(|b| b.intersects(&alternative.bounds))
                        })
                    {
                        continue;
                    }
                    replacement = Some((idx, alternative.bounds.expanded(gap)));
                    break;
                }
                let Some((idx, bounds)) = replacement else {
                    continue;
                };
                placed[owner] = Some(idx);
                taken[owner] = Some(bounds);
            }
            placed[i] = Some(j);
            taken[i] = Some(candidate.bounds.expanded(gap));
            break;
        }
    }
    Ok(placed)
}

/// Called only for devices added in this transaction. Retain all other
/// artwork and unselected texts as obstacles. One report per new name.
pub fn place<E: From<Error>>(
    tx: &mut Transaction<'_>,
    board_id: BoardId,
    labels: BTreeMap<ComponentInstanceId, Label>,
    style: Style,
    mut checkpoint: impl FnMut() -> Result<(), E>,
) -> Result<Vec<InitialLegendReport>, E> {
    let project = tx.project();
    let board = project
        .board(board_id)
        .ok_or_else(|| Error::not_found("Board", board_id))?;
    let mut sides = [Vec::new(), Vec::new()];
    for (component, label) in labels {
        let task = task(project, board, component, style, label)?;
        sides[usize::from(task.original.layer() == Layer::TOP_NAMES)].push(task);
    }
    let mut reports = Vec::new();
    for (side, mut tasks) in sides.into_iter().enumerate() {
        if tasks.is_empty() {
            continue;
        }
        checkpoint()?;
        let project = tx.project();
        let board = project
            .board(board_id)
            .ok_or_else(|| Error::not_found("Board", board_id))?;
        let mut obstacles =
            LegendObstacles::build(project, board, side == 1, None).map_err(geometry)?;
        let mut before = BTreeMap::new();
        for t in &tasks {
            checkpoint()?;
            let device = board
                .device(t.component)
                .ok_or_else(|| Error::not_found("Device", t.component))?;
            before.insert(
                t.component,
                obstacles
                    .check(project, board, &t.original, Some(device))
                    .map_err(geometry)?,
            );
        }
        let mut original_ink = BTreeMap::new();
        for t in &tasks {
            let key = (Some(t.component.0), t.original.uuid());
            if let Some(ink) = obstacles.other_texts.remove(&key) {
                original_ink.insert(key, ink);
            }
        }
        let mut space = Space::new(&obstacles, *style.gap)?;
        for t in &mut tasks {
            checkpoint()?;
            let device = board
                .device(t.component)
                .ok_or_else(|| Error::not_found("Device", t.component))?;
            if let Some((_, region)) = obstacles
                .courtyards
                .iter()
                .find(|(uuid, _)| *uuid == t.component.0)
                && let Some(body) = bounds(region)?
            {
                t.prepare(project, board, device, &space, body)?;
            }
        }
        // Stable across regenerated projects, independent of instance UUIDs.
        tasks.sort_by(|a, b| {
            let rank = |t: &Task| {
                (
                    !t.fixed,
                    t.candidates.partition_point(|c| c.score <= 64),
                    t.candidates.len(),
                )
            };
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        });
        let chosen = reservations(
            &tasks
                .iter()
                .map(|task| (task.candidates.as_slice(), task.fixed))
                .collect::<Vec<_>>(),
            space.gap,
            &mut checkpoint,
        )?;
        // A failed name retains its footprint default. Let the other
        // exact trials see that ink, including defaults outside any body.
        for (task, selected) in tasks.iter_mut().zip(chosen) {
            if let Some(i) = selected {
                task.candidates[..=i].rotate_right(1);
            } else {
                let key = (Some(task.component.0), task.original.uuid());
                if let Some(ink) = original_ink.remove(&key) {
                    obstacles.other_texts.insert(key, ink);
                }
            }
        }
        // Try the proposed reservations first. A name with no reservation
        // may still use a slot if an exact trial vacated it.
        tasks.sort_by_key(|t| {
            obstacles
                .other_texts
                .contains_key(&(Some(t.component.0), t.original.uuid()))
        });
        for mut task in tasks {
            checkpoint()?;
            let project = tx.project();
            let board = project
                .board(board_id)
                .ok_or_else(|| Error::not_found("Board", board_id))?;
            let component = task.component;
            let device = board
                .device(component)
                .ok_or_else(|| Error::not_found("Device", component))?;
            let text = task.original.uuid();
            let mut status = InitialLegendStatus::NoFit;
            let mut attempts = 0;
            let mut last_check = None;
            let mut first_reserved = None;
            if obstacles.unknown_devices.is_empty() {
                for candidate in task.candidates {
                    if space
                        .reserved
                        .iter()
                        .any(|(b, _)| b.intersects(&candidate.bounds))
                    {
                        first_reserved.get_or_insert(candidate);
                        continue;
                    }
                    checkpoint()?;
                    attempts += 1;
                    task.proposed.set_position(candidate.position);
                    task.proposed.set_rotation(candidate.rotation);
                    let (check, ink) = obstacles
                        .check_with_ink(project, board, &task.proposed, Some(device))
                        .map_err(geometry)?;
                    if check.clear() {
                        space
                            .reserved
                            .push((candidate.bounds.expanded(space.gap), component));
                        obstacles.other_texts.insert((Some(component.0), text), ink);
                        status = InitialLegendStatus::Unchanged;
                        if task.proposed != task.original {
                            let mut device = device.clone();
                            device.insert_stroke_text(task.proposed.clone());
                            tx.apply(Mutation::Board(BoardMutation::UpdateDevice {
                                board: board_id,
                                device,
                            }))?;
                            status = InitialLegendStatus::Moved;
                        }
                        break;
                    }
                    last_check = Some(check);
                    if attempts >= 32 {
                        status = InitialLegendStatus::BudgetExhausted;
                        break;
                    }
                }
            } else {
                status = InitialLegendStatus::Unverified;
            }
            let packing_failure = (!matches!(
                status,
                InitialLegendStatus::Moved | InitialLegendStatus::Unchanged
            ))
            .then(|| {
                let mut conflicts = task.fixed_conflicts;
                let proposed = if attempts == 0
                    && let Some(candidate) = first_reserved
                {
                    task.proposed.set_position(candidate.position);
                    task.proposed.set_rotation(candidate.rotation);
                    for (rect, owner) in &space.reserved {
                        if rect.intersects(&candidate.bounds) {
                            conflicts.insert(BoxConflict::Reserved(*owner));
                        }
                    }
                    Some(task.proposed)
                } else {
                    (task.fixed || attempts > 0 || !conflicts.is_empty()).then_some(task.proposed)
                };
                Box::new(PackingFailure {
                    fixed: task.fixed,
                    proposed,
                    box_conflicts: conflicts,
                    exact_checks: last_check,
                })
            });
            reports.push(InitialLegendReport {
                board: board_id,
                component,
                text,
                before: task.original,
                status,
                attempts,
                before_checks: before.remove(&component),
                final_checks: None,
                packing_failure,
                unknown_devices: obstacles.unknown_devices.clone(),
                estimated_courtyards: obstacles.estimated_courtyards.clone(),
                outline_fallbacks: obstacles.outline_fallbacks.clone(),
                error: None,
            });
        }
    }
    initial::review(tx.project(), &mut reports);
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(x: i64) -> Candidate {
        let min = Point::from_nm(x, 0);
        Candidate {
            score: 0,
            position: min,
            rotation: Angle::DEG0,
            bounds: Rect {
                min,
                max: Point::from_nm(x + 1000, 1000),
            },
        }
    }

    #[test]
    fn scarce_slot_can_be_freed_without_displacing_a_fixed_name() {
        let flexible = [slot(0), slot(3000)];
        let pair = [slot(0), slot(1500)];
        let plan = |locked| {
            reservations(
                &[(&flexible, locked), (&pair, false), (&pair, false)],
                Length::new(100),
                || Ok::<_, ()>(()),
            )
            .unwrap()
        };
        assert_eq!(plan(false), [Some(1), Some(1), Some(0)]);
        assert_eq!(plan(true), [Some(0), Some(1), None]);
    }

    #[test]
    fn competing_labels_keep_the_configured_gap_and_respect_cancellation() {
        let options = [slot(0), slot(1100)];
        let tight = [slot(0)];
        let jobs: [(&[Candidate], bool); 2] = [(&options, false), (&tight, false)];
        let plan = |gap| reservations(&jobs, Length::new(gap), || Ok::<_, ()>(())).unwrap();
        assert_eq!(plan(100), [Some(1), Some(0)]);
        assert_eq!(plan(101), [None, Some(0)]);
        let mut budget = 2;
        let stop = reservations(&jobs, Length::ZERO, || {
            if budget == 0 {
                return Err("cancelled");
            }
            budget -= 1;
            Ok(())
        });
        assert_eq!(stop.unwrap_err(), "cancelled");
    }
}
