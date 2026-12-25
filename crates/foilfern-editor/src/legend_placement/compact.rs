//! Optional packing of the printed name on each newly placed device.
//!
//! The search order is specific to board legends: reserve fixed labels, then
//! give scarce perimeter positions to the most constrained names. Envelope
//! tests only prune candidates. Native stroke and DRC geometry decide the
//! chosen pose, including at rounded board edges and cutouts.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use foilfern_core::project::board::drc::TextInk;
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
    /// The place is clear, but the name would read as the one of this part.
    Nearer(ComponentInstanceId),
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
    /// Another part which is nearer to the name than its own.
    nearer: Option<ComponentInstanceId>,
}

/// Added to the score of a name which reads as the one of a neighbour. Larger
/// than any distance in the search.
const ASTRAY: i32 = 10_000;

fn center(area: &Rect) -> Point {
    (area.min + area.max) / 2
}

/// Free space between two boxes, the larger of both directions.
fn space_between(a: &Rect, b: &Rect) -> Length {
    let x = (b.min.x - a.max.x).max(a.min.x - b.max.x);
    let y = (b.min.y - a.max.y).max(a.min.y - b.max.y);
    x.max(y).max(Length::ZERO)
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

fn ink_bounds(ink: &TextInk) -> Option<Rect> {
    ink.bounds().map(|(min, max)| Rect { min, max })
}

struct Space {
    board: Rect,
    fixed: Vec<(Rect, BoxConflict)>,
    reserved: Vec<(Rect, ComponentInstanceId)>,
    bodies: Vec<(Rect, ComponentInstanceId)>,
    gap: Length,
    unplaced: Unplaced,
}

impl Space {
    fn new(obstacles: &LegendObstacles, gap: Length, unplaced: Unplaced) -> Result<Self, Error> {
        let board = bounds(&obstacles.board)?.ok_or_else(|| {
            Error::InvalidArgument(tr!(
                "librepcb::editor::CmdAddDeviceToBoard",
                "No board area for legend placement."
            ))
        })?;
        let mut fixed = Vec::new();
        let mut bodies = Vec::new();
        for &(uuid, ref region) in &obstacles.courtyards {
            if let Some(body) = bounds(region)? {
                bodies.push((body, ComponentInstanceId(uuid)));
            }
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
        for (&(owner, uuid), ink) in &obstacles.other_texts {
            if let Some(b) = ink_bounds(ink) {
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
            bodies,
            gap,
            unplaced,
        })
    }

    /// The part to which a name here seems to belong, if it is not `owner`.
    fn nearer(&self, area: &Rect, owner: ComponentInstanceId) -> Option<ComponentInstanceId> {
        // The step of the search decides nothing between two parts.
        let step = Length::new(250_000);
        let bodies = self.bodies.iter();
        let own = bodies.clone().filter(|(_, id)| *id == owner);
        let own = own.map(|(body, _)| space_between(area, body)).min()?;
        let others = bodies.filter(|(_, id)| *id != owner);
        let others = others.map(|(body, id)| (space_between(area, body), *id));
        let (space, id) = others.min()?;
        (space + step < own).then_some(id)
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
    let ink = super::text_ink(&source, Length::ZERO).map_err(geometry)?;
    ink_bounds(&ink).ok_or_else(|| {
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
                    nearer: space.nearer(&area, self.component),
                });
            }
            return Ok(());
        }
        let device_center = center(&body);
        let margin = space.gap;
        // Refine the original lattice to 0.25 mm to find narrow slots.
        // Keep the search radius at 6 mm and cap the retained options.
        let mut nearest = None::<Candidate>;
        for rotation in [Angle::DEG0, Angle::DEG90] {
            let ink = local_ink(project, board, device, &mut self.proposed, rotation)?;
            let aligned = device_center - center(&ink);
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
                        let mut option = Candidate {
                            score: distance + penalty,
                            position,
                            rotation,
                            bounds: area,
                            nearer: None,
                        };
                        let clear = space.accepts(&area);
                        if clear {
                            option.nearer = space.nearer(&area, self.component);
                        }
                        // A hidden name is better than a misleading one.
                        if clear && (option.nearer.is_none() || space.unplaced == Unplaced::Stays) {
                            option.score += i32::from(option.nearer.is_some()) * ASTRAY;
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
            let nearer = example.nearer.map(BoxConflict::Nearer);
            self.fixed_conflicts.extend(nearer);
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

/// The name of a part which can be placed: the only one on the layer for
/// names, printed and not locked.
pub fn name_field<'a>(board: &Board, device: &'a BoardDevice) -> Option<&'a BoardStrokeTextData> {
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
    let name = names.next().filter(|t| {
        !t.locked()
            && !device.locked()
            && settings.silkscreen_layers_top.contains(&layer) == top
            && settings.silkscreen_layers_bot.contains(&layer) != top
    });
    name.filter(|_| names.next().is_none())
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
    let Some(text) = name_field(board, device) else {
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

/// Resistors, capacitors, inductors and ferrite beads. There are many of them,
/// and a reader rather misses their names than the one of a chip.
fn is_passive(name: &str) -> bool {
    let kind = name.split(|c: char| !c.is_ascii_alphabetic()).next();
    matches!(kind, Some("R" | "C" | "L" | "FB"))
}

/// The clear boxes of one name.
#[derive(Clone, Copy)]
struct Choice<'a> {
    options: &'a [Candidate],
    fixed: bool,
    /// Gives way to other names which find no place.
    yields: bool,
}

/// Assign the most constrained labels first. If one automatic label blocks a
/// later name, try a bounded relocation in the same list of legal boxes. A
/// name which still has no place takes one from names which yield.
/// The result only sets the order for the full ink checks below.
fn reservations<E>(
    choices: &[Choice<'_>],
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
        .map(|choice| (0..choice.options.len()).collect())
        .collect();
    loop {
        checkpoint()?;
        let Some(i) = (0..choices.len())
            .filter(|&j| !free[j].is_empty())
            .min_by_key(|&j| (!choices[j].fixed, free[j].len(), j))
        else {
            break;
        };
        let j = free[i][0];
        let bounds = choices[i].options[j].bounds.expanded(gap);
        taken[i] = Some(bounds);
        placed[i] = Some(j);
        free[i].clear();
        for (k, options) in free.iter_mut().enumerate() {
            options.retain(|&s| !bounds.intersects(&choices[k].options[s].bounds));
        }
    }
    let open = |yields: bool| {
        let open = choices.iter().enumerate();
        let open = open.filter(move |(_, choice)| !choice.fixed && choice.yields == yields);
        open.map(|(i, _)| i)
    };
    let mut waiting: VecDeque<usize> = open(false)
        .chain(open(true))
        .filter(|&i| placed[i].is_none())
        .collect();
    while let Some(i) = waiting.pop_front() {
        let options = choices[i].options;
        checkpoint()?;
        let mut budget = MAX_RELOCATIONS;
        'candidate: for (j, candidate) in options.iter().enumerate() {
            let mut owners = taken.iter().enumerate().filter_map(|(id, r)| {
                r.is_some_and(|b| b.intersects(&candidate.bounds))
                    .then_some(id)
            });
            if let Some(owner) = owners.next() {
                if choices[owner].fixed || owners.next().is_some() {
                    continue;
                }
                let mut replacement = None;
                for (idx, alternative) in choices[owner].options.iter().enumerate() {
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
        if placed[i].is_some() || choices[i].yields {
            continue;
        }
        let owners = |candidate: &Candidate| -> Vec<usize> {
            let hit = |r: &Option<Rect>| r.is_some_and(|b| b.intersects(&candidate.bounds));
            let taken = taken.iter().enumerate();
            taken.filter(|(_, r)| hit(r)).map(|(id, _)| id).collect()
        };
        let evictions = options.iter().enumerate().map(|(j, c)| (j, owners(c)));
        let cheapest = evictions
            .filter(|(_, owners)| owners.iter().all(|&id| choices[id].yields))
            .min_by_key(|(j, owners)| (owners.len(), *j));
        if let Some((j, owners)) = cheapest {
            for id in owners {
                placed[id] = None;
                taken[id] = None;
                waiting.push_back(id);
            }
            placed[i] = Some(j);
            taken[i] = Some(options[j].bounds.expanded(gap));
        }
    }
    Ok(placed)
}

/// What becomes of a name without a clear place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unplaced {
    /// It stays where it is, and the others keep clear of it.
    Stays,
    /// It is taken off the board.
    IsHidden,
}

/// Retain all other artwork and unselected texts as obstacles. One report per
/// name.
pub fn place<E: From<Error>>(
    tx: &mut Transaction<'_>,
    board_id: BoardId,
    labels: BTreeMap<ComponentInstanceId, Label>,
    style: Style,
    unplaced: Unplaced,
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
        let mut space = Space::new(&obstacles, *style.gap, unplaced)?;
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
                .map(|task| Choice {
                    options: &task.candidates,
                    fixed: task.fixed,
                    yields: is_passive(&task.name),
                })
                .collect::<Vec<_>>(),
            space.gap,
            &mut checkpoint,
        )?;
        // A failed name retains its footprint default. Let the other
        // trials see that ink, including defaults outside any body.
        let mut kept = BTreeMap::new();
        let mut open = BTreeSet::new();
        for (task, selected) in tasks.iter_mut().zip(chosen) {
            if let Some(i) = selected {
                task.candidates[..=i].rotate_right(1);
                continue;
            }
            open.insert(task.component);
            let key = (Some(task.component.0), task.original.uuid());
            if unplaced == Unplaced::Stays
                && let Some(ink) = original_ink.remove(&key)
            {
                if let Some(area) = ink_bounds(&ink) {
                    kept.insert(task.component, (area, task.original.uuid()));
                }
                obstacles.other_texts.insert(key, ink);
            }
        }
        // Try the proposed reservations first. A name with no reservation
        // may still use a slot if an exact trial vacated it.
        tasks.sort_by_key(|task| open.contains(&task.component));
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
            let mut edited = None;
            let mut nearer = None;
            // Its old place does not block a name which moves.
            let own = kept.remove(&component);
            if obstacles.unknown_devices.is_empty() {
                for candidate in task.candidates {
                    let names = space.reserved.iter().map(|(area, _)| area);
                    let mut names = names.chain(kept.values().map(|(area, _)| area));
                    if names.any(|area| area.intersects(&candidate.bounds)) {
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
                        nearer = candidate.nearer;
                        if task.proposed != task.original {
                            let mut device = device.clone();
                            device.insert_stroke_text(task.proposed.clone());
                            edited = Some(device);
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
                    for (owner, (rect, text)) in &kept {
                        if rect.intersects(&candidate.bounds) {
                            conflicts.insert(BoxConflict::Text(Some(*owner), *text));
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
            if packing_failure.is_some() && status != InitialLegendStatus::Unverified {
                match unplaced {
                    Unplaced::Stays => {
                        if let Some(own) = own {
                            kept.insert(component, own);
                        }
                    }
                    Unplaced::IsHidden => {
                        let mut device = device.clone();
                        device.remove_stroke_text(&text);
                        edited = Some(device);
                        status = InitialLegendStatus::Hidden;
                    }
                }
            }
            if let Some(device) = edited {
                tx.apply(Mutation::Board(BoardMutation::UpdateDevice {
                    board: board_id,
                    device,
                }))?;
            }
            reports.push(InitialLegendReport {
                board: board_id,
                component,
                text,
                before: task.original,
                status,
                attempts,
                before_checks: before.remove(&component),
                final_checks: None,
                nearer,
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
            nearer: None,
        }
    }

    fn choice(options: &[Candidate], fixed: bool) -> Choice<'_> {
        let yields = false;
        Choice {
            options,
            fixed,
            yields,
        }
    }

    #[test]
    fn scarce_slot_can_be_freed_without_displacing_a_fixed_name() {
        let flexible = [slot(0), slot(3000)];
        let pair = [slot(0), slot(1500)];
        let plan = |locked| {
            let pair = choice(&pair, false);
            let choices = [choice(&flexible, locked), pair, pair];
            reservations(&choices, Length::new(100), || Ok::<_, ()>(())).unwrap()
        };
        assert_eq!(plan(false), [Some(1), Some(1), Some(0)]);
        assert_eq!(plan(true), [Some(0), Some(1), None]);
    }

    #[test]
    fn a_name_takes_the_place_of_one_that_yields() {
        let only = [slot(0)];
        let plan = |yields: [bool; 2]| {
            let choices = yields.map(|yields| Choice {
                yields,
                ..choice(&only, false)
            });
            reservations(&choices, Length::ZERO, || Ok::<_, ()>(())).unwrap()
        };
        assert_eq!(plan([false, false]), [Some(0), None]);
        assert_eq!(plan([true, false]), [None, Some(0)]);
        assert_eq!(plan([true, true]), [Some(0), None]);
        let passive = [
            "R12", "C1", "FB2", "L3A", "Q1", "RN1", "CN2", "TP3", "U1", "LED1",
        ];
        assert_eq!(passive.map(is_passive).iter().filter(|&&p| p).count(), 4);
    }

    #[test]
    fn competing_labels_keep_the_configured_gap_and_respect_cancellation() {
        let options = [slot(0), slot(1100)];
        let tight = [slot(0)];
        let jobs = [choice(&options, false), choice(&tight, false)];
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
