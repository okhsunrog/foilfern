//! Bounded placement of an ordered group on an existing schematic.

use std::collections::BTreeSet;

use foilfern_core::project::{
    Mutation, NetSegmentId, NetSegmentRef, SchematicId, SchematicMutation, SymbolId,
};
use foilfern_core::types::{Length, Point, UnsignedLength};
use foilfern_scene::{ColorScheme, SchematicObject, SchematicScene};

use super::component::MoveSymbol;
use super::placement::{
    Rect, describe_blockers, is_frame, named_obstacles, placed_symbol_rect,
    schematic_obstacles_except, segment_obstacles, sheet_annotation_obstacles,
};
use crate::{Command, Error, Result, Transaction};

/// The direction in which to place successive members.
#[derive(Debug, Clone, Copy)]
pub enum BlockDirection {
    Row,
    Column,
}

/// Packs symbols into a single row or column inside an explicit rectangle.
/// Single-symbol wire segments move together with their symbols.
pub struct PlaceSchematicBlock {
    pub schematic: SchematicId,
    pub symbols: Vec<SymbolId>,
    pub area: Rect,
    pub direction: BlockDirection,
    pub gap: UnsignedLength,
    /// Shared Y (row) or X (column) coordinate for member origins.
    pub baseline: Option<Length>,
    /// Segments owned by explicit wire groups in the same transaction.
    pub redrawn_segments: BTreeSet<NetSegmentId>,
}

struct Member {
    symbol: SymbolId,
    origin: Point,
    bounds: Rect,
    segments: Vec<NetSegmentId>,
}

/// Where a member was last tried and what was placed before it.
struct Attempt<'a> {
    bounds: Rect,
    direction: BlockDirection,
    baseline: Option<Length>,
    gap: Length,
    grid: Length,
    earlier: &'a [String],
}

/// Names the member, where it would land and by how much it misses the
/// area, what took the space, and the area edge that would make it fit.
#[allow(clippy::too_many_arguments)]
fn no_room(
    project: &foilfern_core::project::Project,
    schematic: SchematicId,
    area: &Rect,
    member: &Member,
    attempt: &Attempt<'_>,
    selected: &BTreeSet<SymbolId>,
    moving: &BTreeSet<NetSegmentId>,
    blocked: &[Rect],
) -> Error {
    let name = symbol_name(project, schematic, member.symbol);
    let mm = |length: Length| format!("{:.2}", length.to_mm());
    let size = format!(
        "{} x {} mm",
        mm(member.bounds.width()),
        mm(member.bounds.height())
    );
    let area_size = format!("{} x {} mm", mm(area.width()), mm(area.height()));
    let tried = &attempt.bounds;
    let outward = |v: Length, up: bool| {
        let step = attempt.grid.to_nm().max(1);
        let n = v.to_nm().div_euclid(step) * step;
        Length::new(if up && n < v.to_nm() { n + step } else { n })
    };
    // Edges the member crosses, with the area bound that would contain it.
    let mut misses = Vec::new();
    let mut fixes = Vec::new();
    for (over, edge, field, bound) in [
        (
            area.min.x - tried.min.x,
            "left",
            "min.x",
            outward(tried.min.x, false),
        ),
        (
            tried.max.x - area.max.x,
            "right",
            "max.x",
            outward(tried.max.x, true),
        ),
        (
            area.min.y - tried.min.y,
            "bottom",
            "min.y",
            outward(tried.min.y, false),
        ),
        (
            tried.max.y - area.max.y,
            "top",
            "max.y",
            outward(tried.max.y, true),
        ),
    ] {
        if over > Length::new(0) {
            misses.push(format!("{} mm past the {edge} edge", mm(over)));
            fixes.push(format!("{field} {}", mm(bound)));
        }
    }
    let after = if attempt.earlier.is_empty() {
        "As the first member".to_owned()
    } else {
        format!(
            "After {} and the {} mm gap",
            attempt.earlier.join(", "),
            mm(attempt.gap)
        )
    };
    let along = match (attempt.direction, attempt.baseline) {
        (BlockDirection::Row, Some(y)) => format!(" on the baseline y {}", mm(y)),
        (BlockDirection::Column, Some(x)) => format!(" on the baseline x {}", mm(x)),
        (BlockDirection::Row, None) => " along the top of the area".to_owned(),
        (BlockDirection::Column, None) => " along the left of the area".to_owned(),
    };
    let landing = format!(
        "{after}{along} it would span x {}..{}, y {}..{} mm",
        mm(tried.min.x),
        mm(tried.max.x),
        mm(tried.min.y),
        mm(tried.max.y)
    );
    let blockers = named_obstacles(project, schematic, selected, moving)
        .map(|named| describe_blockers(&named, blocked))
        .unwrap_or_default();
    let mut cause = if misses.is_empty() {
        format!("{landing}.")
    } else {
        format!("{landing}, {}.", misses.join(" and "))
    };
    if !blockers.is_empty() {
        cause.push_str(&format!(
            " Earlier positions were taken by {}.",
            blockers.join(", ")
        ));
    } else if !blocked.is_empty() {
        cause.push_str(" Earlier positions were taken by rendered graphics.");
    }
    cause.push_str(&format!(
        " Members keep their pins on the {} mm grid, which can shift each by up to one step.",
        mm(attempt.grid)
    ));
    if !fixes.is_empty() {
        let mut alternatives = Vec::new();
        if !attempt.earlier.is_empty() {
            alternatives.push("a smaller gap");
        }
        if !blockers.is_empty() {
            alternatives.push("moving those items out of the area");
        }
        cause.push_str(&format!(
            " The member fits with {}{}.",
            fixes.join(" and "),
            if alternatives.is_empty() {
                String::new()
            } else {
                format!(", or after {}", alternatives.join(" or "))
            }
        ));
    }
    Error::InvalidArgument(format!(
        "{name} (symbol {}) does not fit in the requested block area: it needs {size} with its fields and wire stubs, the area is {area_size}. {cause}",
        member.symbol
    ))
}

fn symbol_name(
    project: &foilfern_core::project::Project,
    schematic: SchematicId,
    symbol: SymbolId,
) -> String {
    project
        .schematic(schematic)
        .and_then(|sheet| sheet.symbols().get(&symbol))
        .map_or_else(
            || symbol.to_string(),
            |placed| super::resolve::component_name(project, placed.component()),
        )
}

impl Command for PlaceSchematicBlock {
    type Output = Vec<(SymbolId, Point, Point)>;

    fn text(&self) -> String {
        foilfern_i18n::tr!("CmdMoveSelectedSchematicItems", "Move Schematic Items")
    }

    fn execute(self, tx: &mut Transaction<'_>) -> Result<Self::Output> {
        let project = tx.project();
        let sheet = project
            .schematic(self.schematic)
            .ok_or_else(|| Error::not_found("Schematic", self.schematic))?;
        let selected: BTreeSet<_> = self.symbols.iter().copied().collect();
        if selected.is_empty() || selected.len() != self.symbols.len() {
            return Err(Error::InvalidArgument(
                "A block requires distinct movable symbols.".into(),
            ));
        }
        let limit = Length::new(10_000_000_000);
        if [
            self.area.min.x,
            self.area.min.y,
            self.area.max.x,
            self.area.max.y,
        ]
        .into_iter()
        .any(|v| v < -limit || v > limit)
            || self.area.min.x >= self.area.max.x
            || self.area.min.y >= self.area.max.y
            || *self.gap > limit
            || *sheet.grid_interval() > limit
            || self.baseline.is_some_and(|v| v < -limit || v > limit)
        {
            return Err(Error::InvalidArgument(
                "Expected a nonempty block area and layout parameters within 10 m.".into(),
            ));
        }

        let scene = SchematicScene::build(project, self.schematic, &ColorScheme::SCHEMATIC_LIGHT)?;
        let mut rendered = Vec::new();
        for (id, item) in scene.scene().items() {
            if !scene
                .scene()
                .layer(item.layer)
                .is_some_and(|layer| layer.visible)
            {
                continue;
            }
            if let Some(object) = scene.object(id) {
                let bounds = item.bounding_box();
                rendered.push((
                    object,
                    Rect {
                        min: Point::new(Length::from_mm(bounds.x0)?, Length::from_mm(bounds.y0)?),
                        max: Point::new(Length::from_mm(bounds.x1)?, Length::from_mm(bounds.y1)?),
                    },
                ));
            }
        }
        let mut members = Vec::new();
        let mut moving_segments = self.redrawn_segments.clone();
        for symbol in self.symbols {
            let instance = sheet
                .symbols()
                .get(&symbol)
                .ok_or_else(|| Error::not_found("Symbol", symbol))?;
            if is_frame(project, self.schematic, symbol)? {
                return Err(Error::InvalidArgument(format!(
                    "Keep schematic frame {symbol} outside the movable members."
                )));
            }
            let mut bounds = placed_symbol_rect(project, self.schematic, symbol, true)?;
            for (_, rect) in rendered.iter().filter(|(object, _)| {
                matches!(object, SchematicObject::Symbol(owner) | SchematicObject::SymbolPin(owner, _) | SchematicObject::SymbolText(owner, _) if *owner == symbol)
            }) {
                bounds = Rect::bounding([bounds.min, bounds.max, rect.min, rect.max]).unwrap_or(bounds);
            }
            let mut segments = Vec::new();
            for segment in sheet.net_segments().values() {
                if self.redrawn_segments.contains(&segment.id()) {
                    continue;
                }
                let pins = segment.connected_pins();
                if !pins.iter().any(|(owner, _)| *owner == symbol) {
                    continue;
                }
                if pins.iter().any(|(owner, _)| *owner != symbol)
                    || !segment.connected_bus_junctions().is_empty()
                {
                    return Err(Error::InvalidArgument(format!(
                        "Symbol {symbol} shares wire segment {}. Keep it fixed or choose a group with independent wire stubs.",
                        segment.id()
                    )));
                }
                for rect in segment_obstacles(project, sheet, segment) {
                    bounds = Rect::bounding([bounds.min, bounds.max, rect.min, rect.max])
                        .unwrap_or(bounds);
                }
                for (_, rect) in rendered.iter().filter(|(object, _)| {
                    matches!(object, SchematicObject::NetLine(owner, _) | SchematicObject::NetJunction(owner, _) | SchematicObject::NetLabel(owner, _) if *owner == segment.id())
                }) {
                    bounds = Rect::bounding([bounds.min, bounds.max, rect.min, rect.max]).unwrap_or(bounds);
                }
                segments.push(segment.id());
                moving_segments.insert(segment.id());
            }
            members.push(Member {
                symbol,
                origin: instance.position(),
                bounds,
                segments,
            });
        }
        let mut obstacles = schematic_obstacles_except(
            project,
            self.schematic,
            &selected,
            &moving_segments,
            false,
        )?;
        obstacles.extend(sheet_annotation_obstacles(project, sheet));
        let mut frames = BTreeSet::new();
        for id in sheet.symbols().keys() {
            if is_frame(project, self.schematic, *id)? {
                frames.insert(*id);
            }
        }
        obstacles.extend(rendered.into_iter().filter_map(|(object, rect)| {
            let excluded = match object {
                SchematicObject::Symbol(owner)
                | SchematicObject::SymbolPin(owner, _)
                | SchematicObject::SymbolText(owner, _) => {
                    selected.contains(&owner) || frames.contains(&owner)
                }
                SchematicObject::NetLine(owner, _)
                | SchematicObject::NetJunction(owner, _)
                | SchematicObject::NetLabel(owner, _) => moving_segments.contains(&owner),
                _ => false,
            };
            (!excluded).then_some(rect)
        }));
        let mut cursor = match self.direction {
            BlockDirection::Row => self.area.min.x,
            BlockDirection::Column => -self.area.max.y,
        };
        let gap = *self.gap;
        let grid = sheet.grid_interval().to_nm();
        let floor_grid = |length: Length| Length::new(length.to_nm().div_euclid(grid) * grid);
        let ceil_grid = |length: Length| -floor_grid(-length);
        let nearest_grid = |length: Length| floor_grid(length + Length::new(grid / 2));
        let clearance = (gap / 2).max(Length::new(1));
        let mut placements = Vec::new();
        let mut earlier = Vec::new();
        for member in &members {
            // Positions rejected by an obstacle, to name what is in the way.
            let mut blocked = Vec::new();
            let position = loop {
                // Translate on the existing grid phase to keep wire geometry
                // and make repeated placement stable.
                let delta = match self.direction {
                    BlockDirection::Row => Point::new(
                        ceil_grid(cursor - member.bounds.min.x),
                        self.baseline.map_or_else(
                            || floor_grid(self.area.max.y - member.bounds.max.y),
                            |y| nearest_grid(y - member.origin.y),
                        ),
                    ),
                    BlockDirection::Column => Point::new(
                        self.baseline.map_or_else(
                            || ceil_grid(self.area.min.x - member.bounds.min.x),
                            |x| nearest_grid(x - member.origin.x),
                        ),
                        floor_grid(-cursor - member.bounds.max.y),
                    ),
                };
                let bounds = member.bounds.translated(delta);
                if !self.area.contains(&bounds) {
                    let attempt = Attempt {
                        bounds,
                        direction: self.direction,
                        baseline: self.baseline,
                        gap,
                        grid: Length::new(grid),
                        earlier: &earlier,
                    };
                    return Err(no_room(
                        project,
                        self.schematic,
                        &self.area,
                        member,
                        &attempt,
                        &selected,
                        &moving_segments,
                        &blocked,
                    ));
                }
                let past_obstacles = obstacles
                    .iter()
                    .filter(|obstacle| obstacle.intersects(&bounds.expanded(clearance)))
                    .map(|obstacle| match self.direction {
                        BlockDirection::Row => obstacle.max.x,
                        BlockDirection::Column => -obstacle.min.y,
                    })
                    .max();
                let Some(past_obstacles) = past_obstacles else {
                    break (member.origin + delta, bounds);
                };
                blocked.push(bounds.expanded(clearance));
                cursor = past_obstacles + clearance;
            };
            cursor = match self.direction {
                BlockDirection::Row => position.1.max.x + gap,
                BlockDirection::Column => -position.1.min.y + gap,
            };
            placements.push(position.0);
            earlier.push(symbol_name(project, self.schematic, member.symbol));
        }

        let mut moved = Vec::new();
        for (member, position) in members.into_iter().zip(placements) {
            let delta = position - member.origin;
            if delta.is_origin() {
                continue;
            }
            tx.run(MoveSymbol {
                symbol: member.symbol,
                position: Some(position),
                rotation: None,
                mirrored: None,
            })?;
            for id in member.segments {
                let segment = NetSegmentRef {
                    schematic: self.schematic,
                    segment: id,
                };
                let current = tx
                    .project()
                    .schematic(self.schematic)
                    .and_then(|sheet| sheet.net_segments().get(&id))
                    .ok_or_else(|| Error::not_found("Net segment", id))?;
                let mutations: Vec<_> = current
                    .junctions()
                    .values()
                    .map(|junction| SchematicMutation::SetNetPointPosition {
                        segment,
                        junction: junction.uuid(),
                        position: junction.position() + delta,
                    })
                    .chain(current.labels().values().cloned().map(|mut label| {
                        label.set_position(label.position() + delta);
                        SchematicMutation::UpdateNetLabel { segment, label }
                    }))
                    .map(Mutation::Schematic)
                    .collect();
                tx.apply_all(mutations)?;
            }
            moved.push((member.symbol, member.origin, position));
        }
        Ok(moved)
    }
}
