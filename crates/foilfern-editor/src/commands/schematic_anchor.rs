//! Placement of a symbol beside a pin of another placed symbol (original
//! code, no upstream counterpart).
//!
//! Typical use is support circuitry around an IC: a decoupling capacitor at
//! a supply pin, a crystal load capacitor at an oscillator pin, a series
//! resistor in a signal line. The placed symbol is rotated so that one of
//! its pins faces the target pin and moved onto the target pin's outward
//! axis, so a straight wire connects the two. The target stays fixed.

use std::collections::BTreeSet;

use foilfern_core::project::{
    Mutation, NetSegmentId, NetSegmentRef, SchematicId, SchematicMutation, SymbolId, SymbolRef,
};
use foilfern_core::types::{Alignment, Angle, HAlign, Layer, Length, Point, Uuid};

use super::component::MoveSymbol;
use super::placement::{
    Rect, describe_blockers, named_obstacles, placed_symbol_obstacles, placed_symbol_rect,
    schematic_obstacles_except, sheet_annotation_obstacles,
};
use super::schematic_tidy::arrange_symbol_fields;
use crate::{Command, Error, Result, Transaction};

/// Places `symbol` so that its pin `pin` faces the placed pin `target` at
/// `distance` along the target pin's outward direction. If the symbol, its
/// fields or the straight connection would touch other schematic items, the
/// distance grows in page grid steps, at most `max_steps` times. A wire
/// stub of the target pin that connects nothing else (for example a net
/// label stub) is removed to make room; other wiring at the target pin is
/// an error. Ordinary fields stay upright. Series fields follow the wire axis.
#[derive(Debug, Clone)]
pub struct PlaceAtPin {
    pub schematic: SchematicId,
    /// The symbol to place. It must have no wires yet.
    pub symbol: SymbolId,
    /// Library pin UUID of `symbol` which faces the target.
    pub pin: Uuid,
    /// The fixed target: placed symbol and library pin UUID.
    pub target: (SymbolId, Uuid),
    /// Initial distance between the two pins.
    pub distance: Length,
    /// Additional grid steps tried when the initial distance is blocked.
    pub max_steps: usize,
    /// How the part sits at the connection.
    pub orientation: AnchorOrientation,
    /// Parts already placed at the same target pin. They block this part but
    /// not the straight connection, which runs through their facing pins.
    pub group: BTreeSet<SymbolId>,
}

/// How [`PlaceAtPin`] orients the part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorOrientation {
    /// In line with the target pin: the facing pin points back at it.
    Inline,
    /// Series element with labels aligned along its wire.
    Series,
    /// Across the connection: the facing pin sits on the straight wire from
    /// the target pin and points back at it from `side`, a unit direction
    /// perpendicular to the target pin (for example `(0, -1)`: the part hangs
    /// below a horizontal wire).
    Across { side: (i64, i64) },
    /// Face a row of parts toward parallel pins. The caller routes the
    /// perpendicular bends separately after placing the whole row.
    Row { side: (i64, i64), offset: Length },
}

/// Where [`PlaceAtPin`] put the symbol.
#[derive(Debug, Clone, PartialEq)]
pub struct PinPlacement {
    pub position: Point,
    pub rotation: Angle,
    /// The distance used between the two pins.
    pub distance: Length,
    /// Positions of the facing pin and the target pin.
    pub pin: Point,
    pub target: Point,
    /// A removed single-pin stub segment of the target pin.
    pub removed_stub: Option<NetSegmentId>,
}

/// Shrinks the straight connection at both ends so the touching pins do
/// not count as obstacles.
const CORRIDOR_END: Length = Length::new(100_000);

impl Command for PlaceAtPin {
    type Output = PinPlacement;

    fn text(&self) -> String {
        foilfern_i18n::tr!("CmdMoveSelectedSchematicItems", "Move Schematic Items")
    }

    fn execute(self, tx: &mut Transaction<'_>) -> Result<PinPlacement> {
        self.place(tx, &BTreeSet::new())
    }
}

struct PendingPlacement<'a>(PlaceAtPin, &'a BTreeSet<SymbolId>);

impl Command for PendingPlacement<'_> {
    type Output = PinPlacement;
    fn text(&self) -> String {
        self.0.text()
    }
    fn execute(self, tx: &mut Transaction<'_>) -> Result<PinPlacement> {
        self.0.place(tx, self.1)
    }
}

impl PlaceAtPin {
    /// Ignore only temporary positions of new symbols scheduled to move
    /// later in the same transaction. Their final positions are checked
    /// against all previously placed parts.
    pub fn with_pending(
        self,
        pending: &BTreeSet<SymbolId>,
    ) -> impl Command<Output = PinPlacement> + '_ {
        PendingPlacement(self, pending)
    }

    fn place(self, tx: &mut Transaction<'_>, pending: &BTreeSet<SymbolId>) -> Result<PinPlacement> {
        if self.symbol == self.target.0 {
            return Err(Error::InvalidArgument(
                "A symbol cannot be placed beside its own pin.".into(),
            ));
        }
        let sheet = tx
            .project()
            .schematic(self.schematic)
            .ok_or_else(|| Error::not_found("Schematic", self.schematic))?;
        let grid = *sheet.grid_interval();
        if self.distance <= Length::ZERO || self.distance > Length::new(1_000_000_000) {
            return Err(Error::InvalidArgument(
                "The pin distance must be positive and at most 1 m.".into(),
            ));
        }
        if sheet.net_segments().values().any(|segment| {
            segment
                .connected_pins()
                .iter()
                .any(|(owner, _)| *owner == self.symbol)
        }) {
            return Err(Error::InvalidArgument(format!(
                "Symbol {} already has wires; place it before wiring.",
                self.symbol
            )));
        }
        let target_symbol = sheet
            .symbols()
            .get(&self.target.0)
            .ok_or_else(|| Error::not_found("Symbol", self.target.0))?;
        let target = target_symbol
            .pins(tx.project().view())?
            .into_iter()
            .find(|pin| pin.uuid() == self.target.1)
            .ok_or_else(|| Error::not_found("Pin", self.target.1))?;
        let (target_position, target_rotation) = (target.position(), target.rotation());
        let outward = direction(target_rotation + Angle::DEG180).ok_or_else(|| {
            Error::InvalidArgument("The target pin is not horizontal or vertical.".into())
        })?;

        // Make room at the target pin: drop a stub which connects only it.
        let mut removed_stub = None;
        if let Some(segment) = sheet.pin_net_segment(self.target.0, self.target.1) {
            let pins = sheet.net_segments()[&segment].connected_pins();
            if pins.len() > 1
                || !sheet.net_segments()[&segment]
                    .connected_bus_junctions()
                    .is_empty()
            {
                return Err(Error::InvalidArgument(
                    "The target pin is already wired to other pins. Place the part before wiring the pin, or wire it explicitly.".into(),
                ));
            }
            tx.apply(Mutation::Schematic(SchematicMutation::RemoveNetSegment(
                NetSegmentRef {
                    schematic: self.schematic,
                    segment,
                },
            )))?;
            removed_stub = Some(segment);
        }

        // Orient the facing pin: in line it points back at the target pin,
        // across it points back at the wire from the chosen side.
        let facing = match self.orientation {
            AnchorOrientation::Inline | AnchorOrientation::Series => (-outward.0, -outward.1),
            AnchorOrientation::Across { side } | AnchorOrientation::Row { side, .. } => {
                if side.0.abs() + side.1.abs() != 1 || side.0 * outward.0 + side.1 * outward.1 != 0
                {
                    return Err(Error::InvalidArgument(
                        "The side of an across anchor must be perpendicular to the target pin."
                            .into(),
                    ));
                }
                (-side.0, -side.1)
            }
        };
        let mut excluded = BTreeSet::from([self.symbol, self.target.0]);
        excluded.extend(self.group.iter().copied());
        excluded.extend(pending.iter().copied());
        let mut group_bounds = Vec::new();
        for member in &self.group {
            group_bounds.push(placed_symbol_rect(
                tx.project(),
                self.schematic,
                *member,
                true,
            )?);
        }
        // Stubs of pending symbols move with them later and do not block.
        let pending_segments: BTreeSet<NetSegmentId> = tx
            .project()
            .schematic(self.schematic)
            .ok_or_else(|| Error::not_found("Schematic", self.schematic))?
            .net_segments()
            .values()
            .filter(|segment| {
                let pins = segment.connected_pins();
                !pins.is_empty()
                    && pins.iter().all(|(owner, _)| pending.contains(owner))
                    && segment.connected_bus_junctions().is_empty()
            })
            .map(|segment| segment.id())
            .collect();
        let mut obstacles = schematic_obstacles_except(
            tx.project(),
            self.schematic,
            &excluded,
            &pending_segments,
            false,
        )?;
        let sheet = tx
            .project()
            .schematic(self.schematic)
            .ok_or_else(|| Error::not_found("Schematic", self.schematic))?;
        obstacles.extend(sheet_annotation_obstacles(tx.project(), sheet));
        // The target body (graphics and pins) only blocks the part; the
        // connection leaves from its pin. Its fields block both.
        let (target_body, target_fields) =
            placed_symbol_obstacles(tx.project(), self.schematic, self.target.0, true)?;
        obstacles.extend(target_fields.iter().copied());
        // Names for exactly what the checks below treat as obstacles: other
        // items, the target's fields and body, and earlier bank members.
        // A bank member's own pin lies on the shared wire, so it is not
        // named for the connection alone.
        let mut named =
            named_obstacles(tx.project(), self.schematic, &excluded, &pending_segments)?;
        let target_label = target_name(tx, self.target.0);
        named.extend(
            target_fields
                .iter()
                .map(|rect| (*rect, format!("{target_label} field"))),
        );
        let members: Vec<(Rect, String)> = self
            .group
            .iter()
            .zip(&group_bounds)
            .map(|(member, rect)| (*rect, target_name(tx, *member)))
            .collect();
        let name_blockers = |bounds: Rect, corridor: Rect| {
            let mut names = describe_blockers(&named, &[bounds, corridor]);
            if target_body.intersects(&bounds) {
                names.push(format!("{target_label} body"));
            }
            for (rect, name) in &members {
                if rect.intersects(&bounds) && !names.contains(name) {
                    names.push(name.clone());
                }
            }
            names
        };
        let row = match self.orientation {
            AnchorOrientation::Row { side, offset } => {
                if offset <= Length::ZERO || offset > Length::new(1_000_000_000) {
                    return Err(Error::InvalidArgument("Invalid support row offset.".into()));
                }
                Some(Point::new(offset * side.0, offset * side.1))
            }
            _ => None,
        };
        let mut blockers = Vec::new();
        // What blocked the nearest and the farthest attempt, by distance.
        let mut attempts: Vec<(Length, Vec<String>)> = Vec::new();
        // A mirrored part can move a second pin of the facing edge beyond
        // the end of its connection. Try it only after such a conflict.
        for mirrored in [false, true] {
            let mut own_pin_conflict = false;
            tx.run(MoveSymbol {
                symbol: self.symbol,
                position: None,
                rotation: Some(Angle::DEG0),
                mirrored: Some(mirrored),
            })?;
            let (_, unrotated) = self.facing_pin(tx)?;
            // A placed pin's outward direction is its rotation plus 180 degrees.
            let rotation = (angle_of(facing) + Angle::DEG180 - unrotated)
                .rounded(Angle::DEG90)
                .mapped_to_0_360deg();
            // Arrange in a horizontal frame, then rotate the symbol and fields
            // together. Upright text beside a vertical part can block the next
            // parallel branch even when both symbol bodies fit.
            let vertical_series =
                matches!(self.orientation, AnchorOrientation::Series) && outward.0 == 0;
            tx.run(MoveSymbol {
                symbol: self.symbol,
                position: None,
                rotation: Some(if vertical_series {
                    rotation - Angle::DEG90
                } else {
                    rotation
                }),
                mirrored: None,
            })?;
            arrange_symbol_fields(tx, self.schematic, self.symbol)?;
            if vertical_series {
                tx.run(MoveSymbol {
                    symbol: self.symbol,
                    position: None,
                    rotation: Some(rotation),
                    mirrored: None,
                })?;
            }
            if matches!(self.orientation, AnchorOrientation::Across { .. }) {
                fields_away_from(tx, self.schematic, self.symbol, outward)?;
            }

            for step in 0..=self.max_steps {
                let distance = self.distance + grid * step as i64;
                let wanted = Point::new(
                    target_position.x + distance * outward.0,
                    target_position.y + distance * outward.1,
                );
                let wanted = row.map_or(wanted, |delta| wanted + delta);
                let (current, _) = self.facing_pin(tx)?;
                let position = self.symbol_position(tx)? + (wanted - current);
                tx.run(MoveSymbol {
                    symbol: self.symbol,
                    position: Some(position),
                    rotation: None,
                    mirrored: None,
                })?;
                let bounds = placed_symbol_rect(tx.project(), self.schematic, self.symbol, true)?;
                // A row has no straight connection. Check its body here and
                // let the wire router check the actual path around obstacles.
                let corridor = if row.is_some() {
                    bounds
                } else {
                    corridor(target_position, wanted, outward)
                };
                // The straight connection must not run over another pin of
                // this part, e.g. the second pin on a tactile switch edge.
                let own_pin = if row.is_some() {
                    None
                } else {
                    self.other_pin_on(tx, target_position, wanted)?
                };
                if let Some(name) = &own_pin {
                    own_pin_conflict = true;
                    let note = format!("its own pin {name} on the connection");
                    if !blockers.contains(&note) {
                        blockers.push(note);
                    }
                }
                let blocked = own_pin.is_some()
                    || target_body.intersects(&bounds)
                    || group_bounds.iter().any(|member| member.intersects(&bounds))
                    || obstacles.iter().any(|obstacle| {
                        obstacle.intersects(&bounds) || obstacle.intersects(&corridor)
                    });
                if blocked {
                    if step == 0 || step == self.max_steps {
                        let names = name_blockers(bounds, corridor);
                        if !names.is_empty() {
                            attempts.push((distance, names));
                        }
                    }
                    continue;
                }
                return Ok(PinPlacement {
                    position,
                    rotation,
                    distance,
                    pin: wanted,
                    target: target_position,
                    removed_stub,
                });
            }
            if !own_pin_conflict {
                break;
            }
        }
        let last = self.distance + grid * self.max_steps as i64;
        // Distinct findings in attempt order: "at 10.16 mm C2 field; at
        // 40.64 mm net GND wiring of C5".
        let mut found: Vec<(Length, Vec<String>)> = Vec::new();
        for (distance, names) in attempts {
            match found.iter_mut().find(|(_, seen)| *seen == names) {
                Some(_) => {}
                None => found.push((distance, names)),
            }
        }
        let mut parts: Vec<String> = found
            .iter()
            .map(|(distance, names)| format!("at {} mm {}", distance.to_mm(), names.join(", ")))
            .collect();
        if parts.len() == 1 {
            parts = vec![found[0].1.join(", ")];
        }
        parts.extend(blockers);
        Err(Error::InvalidArgument(format!(
            "No clear position from {} to {} mm beside the target pin; the part, its fields or its straight connection touch {}. Free that space, move the target, or choose another distance.",
            self.distance.to_mm(),
            last.to_mm(),
            if parts.is_empty() {
                "other items".to_owned()
            } else {
                parts.join("; ")
            }
        )))
    }
}

impl PlaceAtPin {
    fn facing_pin(&self, tx: &Transaction<'_>) -> Result<(Point, Angle)> {
        let sheet = tx
            .project()
            .schematic(self.schematic)
            .ok_or_else(|| Error::not_found("Schematic", self.schematic))?;
        let symbol = sheet
            .symbols()
            .get(&self.symbol)
            .ok_or_else(|| Error::not_found("Symbol", self.symbol))?;
        symbol
            .pins(tx.project().view())?
            .into_iter()
            .find(|pin| pin.uuid() == self.pin)
            .map(|pin| (pin.position(), pin.rotation()))
            .ok_or_else(|| Error::not_found("Pin", self.pin))
    }

    /// Name of a pin of the placed symbol other than the facing pin which
    /// lies on the straight connection from `from` to `to`, ends included.
    fn other_pin_on(&self, tx: &Transaction<'_>, from: Point, to: Point) -> Result<Option<String>> {
        let segment = Rect::bounding([from, to]).unwrap_or(Rect { min: from, max: to });
        let sheet = tx
            .project()
            .schematic(self.schematic)
            .ok_or_else(|| Error::not_found("Schematic", self.schematic))?;
        let symbol = sheet
            .symbols()
            .get(&self.symbol)
            .ok_or_else(|| Error::not_found("Symbol", self.symbol))?;
        Ok(symbol
            .pins(tx.project().view())?
            .into_iter()
            .filter(|pin| pin.uuid() != self.pin)
            .find(|pin| {
                // Inclusive: a pin on the target pin end also touches.
                let at = pin.position();
                (segment.min.x..=segment.max.x).contains(&at.x)
                    && (segment.min.y..=segment.max.y).contains(&at.y)
            })
            .map(|pin| {
                let name = pin.name().to_string();
                if name.is_empty() {
                    pin.uuid().to_string()
                } else {
                    name
                }
            }))
    }

    fn symbol_position(&self, tx: &Transaction<'_>) -> Result<Point> {
        tx.project()
            .schematic(self.schematic)
            .and_then(|sheet| sheet.symbols().get(&self.symbol))
            .map(|symbol| symbol.position())
            .ok_or_else(|| Error::not_found("Symbol", self.symbol))
    }
}

/// Angle of a unit direction along an axis.
fn angle_of((dx, dy): (i64, i64)) -> Angle {
    match (dx, dy) {
        (1, _) => Angle::DEG0,
        (_, 1) => Angle::DEG90,
        (-1, _) => Angle::DEG180,
        _ => Angle::DEG270,
    }
}

/// Unit direction of an orthogonal angle, `None` otherwise.
fn direction(angle: Angle) -> Option<(i64, i64)> {
    match angle.mapped_to_0_360deg() {
        a if a == Angle::DEG0 => Some((1, 0)),
        a if a == Angle::DEG90 => Some((0, 1)),
        a if a == Angle::DEG180 => Some((-1, 0)),
        a if a == Angle::DEG270 => Some((0, -1)),
        _ => None,
    }
}

/// The straight connection between two pins on one axis, without its ends.
fn corridor(from: Point, to: Point, (dx, dy): (i64, i64)) -> Rect {
    let shrink = Point::new(CORRIDOR_END * dx, CORRIDOR_END * dy);
    Rect::bounding([from + shrink, to - shrink]).unwrap_or(Rect { min: from, max: to })
}

fn target_name(tx: &Transaction<'_>, symbol: SymbolId) -> String {
    tx.project()
        .schematics()
        .iter()
        .find_map(|sheet| sheet.symbols().get(&symbol))
        .map_or_else(
            || symbol.to_string(),
            |symbol| super::resolve::component_name(tx.project(), symbol.component()),
        )
}

/// Moves fields arranged at the side of an across part which faces the
/// target pin (`outward` points from the target to the part) to the other
/// side, mirrored about the body, so they do not reach back towards the
/// target. Fields above or below the body stay.
fn fields_away_from(
    tx: &mut Transaction<'_>,
    schematic: SchematicId,
    symbol: SymbolId,
    outward: (i64, i64),
) -> Result<()> {
    if outward.0 == 0 {
        return Ok(());
    }
    let body = placed_symbol_rect(tx.project(), schematic, symbol, false)?;
    let placed = tx
        .project()
        .schematic(schematic)
        .and_then(|sheet| sheet.symbols().get(&symbol))
        .ok_or_else(|| Error::not_found("Symbol", symbol))?;
    let mut updates = Vec::new();
    for text in placed.texts().values() {
        if text.locked() || ![Layer::SYMBOL_NAMES, Layer::SYMBOL_VALUES].contains(&text.layer()) {
            continue;
        }
        let toward_target = if outward.0 < 0 {
            text.position().x >= body.max.x
        } else {
            text.position().x <= body.min.x
        };
        if !toward_target {
            continue;
        }
        let mut text = text.clone();
        let gap = if outward.0 < 0 {
            text.position().x - body.max.x
        } else {
            body.min.x - text.position().x
        };
        let x = if outward.0 < 0 {
            body.min.x - gap
        } else {
            body.max.x + gap
        };
        let halign = if outward.0 < 0 {
            HAlign::Right
        } else {
            HAlign::Left
        };
        text.set_position(Point::new(x, text.position().y));
        text.set_align(Alignment::new(halign, text.align().v));
        updates.push(Mutation::Schematic(SchematicMutation::UpdateSymbolText {
            symbol: SymbolRef { schematic, symbol },
            text,
        }));
    }
    tx.apply_all(updates)
}
