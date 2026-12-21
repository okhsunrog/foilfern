//! Automatic placement of schematic symbols without explicit coordinates.
//! Upstream places them interactively at the cursor. [`AutoPlaceSymbols`]
//! packs symbols on a grid, reserving room for graphics, pins, text and
//! labeled pin stubs. The search uses LibrePCB-specific symbol geometry.

use std::collections::BTreeSet;

use foilfern_core::library::sym::Symbol;
use foilfern_core::project::schematic::{Schematic, SchematicNetSegment};
use foilfern_core::project::{
    NetSegmentId, Project, ProjectAttributeLookup, SchematicId, SymbolId,
};
use foilfern_core::types::{
    Alignment, Angle, HAlign, Length, Point, PositiveLength, UnsignedLength, VAlign,
};
use foilfern_core::utils::transform::Transform;
use foilfern_i18n::tr;

use super::component::MoveSymbol;
use crate::editor::{Command, Transaction};
use crate::error::{Error, Result};

/// An axis aligned rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    /// Bottom left corner.
    pub min: Point,
    /// Top right corner.
    pub max: Point,
}

impl Rect {
    /// The rectangle containing all `points`, if any.
    pub fn bounding(points: impl IntoIterator<Item = Point>) -> Option<Self> {
        let mut it = points.into_iter();
        let first = it.next()?;
        let mut r = Rect {
            min: first,
            max: first,
        };
        for p in it {
            r.min.x = r.min.x.min(p.x);
            r.min.y = r.min.y.min(p.y);
            r.max.x = r.max.x.max(p.x);
            r.max.y = r.max.y.max(p.y);
        }
        Some(r)
    }

    /// Width.
    pub fn width(&self) -> Length {
        self.max.x - self.min.x
    }

    /// Height.
    pub fn height(&self) -> Length {
        self.max.y - self.min.y
    }

    /// The rectangle grown by `margin` on each side.
    pub fn expanded(&self, margin: Length) -> Self {
        Rect {
            min: Point::new(self.min.x - margin, self.min.y - margin),
            max: Point::new(self.max.x + margin, self.max.y + margin),
        }
    }

    /// The rectangle moved by `offset`.
    pub fn translated(&self, offset: Point) -> Self {
        Rect {
            min: self.min + offset,
            max: self.max + offset,
        }
    }

    /// Whether the rectangles overlap (touching edges do not overlap).
    pub fn intersects(&self, other: &Rect) -> bool {
        self.min.x < other.max.x
            && other.min.x < self.max.x
            && self.min.y < other.max.y
            && other.min.y < self.max.y
    }

    /// Whether `other` lies completely inside this rectangle.
    pub fn contains(&self, other: &Rect) -> bool {
        self.min.x <= other.min.x
            && self.min.y <= other.min.y
            && other.max.x <= self.max.x
            && other.max.y <= self.max.y
    }

    fn corners(&self) -> [Point; 4] {
        [
            self.min,
            Point::new(self.max.x, self.min.y),
            self.max,
            Point::new(self.min.x, self.max.y),
        ]
    }

    /// The bounding rectangle of this rectangle mapped by `transform`.
    pub(crate) fn mapped(&self, transform: &Transform) -> Self {
        // A rectangle has 4 corners, so the bounding rect always exists.
        Rect::bounding(self.corners().map(|c| transform.map(&c))).unwrap_or(*self)
    }
}

/// Rounds `v` to a multiple of `grid`.
fn snap(v: Length, grid: Length) -> Length {
    let g = grid.to_nm().max(1);
    let n = v.to_nm();
    Length::new((n as f64 / g as f64).round() as i64 * g)
}

/// Bounding rectangle of a library symbol in symbol coordinates: polygons,
/// circles, pins (with their length) and, if `with_texts`, the text
/// anchors.
pub fn library_symbol_rect(symbol: &Symbol, with_texts: bool) -> Rect {
    let mut points = Vec::new();
    for polygon in symbol.polygons().iter() {
        points.extend(polygon.path().vertices().iter().map(|v| v.pos));
    }
    for circle in symbol.circles().iter() {
        let r = *circle.diameter() / 2;
        points.push(Point::new(circle.center().x - r, circle.center().y - r));
        points.push(Point::new(circle.center().x + r, circle.center().y + r));
    }
    for pin in symbol.pins().iter() {
        points.push(pin.position());
        points.push(
            Point::new(pin.position().x + *pin.length(), pin.position().y)
                .rotated(pin.rotation(), pin.position()),
        );
    }
    if with_texts {
        for text in symbol.texts().iter() {
            points.push(text.position());
        }
    }
    Rect::bounding(points).unwrap_or(Rect {
        min: Point::new(Length::new(-2_540_000), Length::new(-2_540_000)),
        max: Point::new(Length::new(2_540_000), Length::new(2_540_000)),
    })
}

/// Estimated advance of a net label character (upstream draws net labels
/// with Noto Sans Mono of 4 px, about 0.85 mm per character; rounded up).
const LABEL_CHAR_WIDTH: Length = Length::new(900_000);
/// Estimated height of net label text above its line.
const LABEL_TEXT_HEIGHT: Length = Length::new(2_000_000);
/// Room reserved in the direction of each symbol pin for a stub wire
/// carrying a net label of about 8 characters.
pub const PIN_ROOM: Length = Length::new(12_700_000);

/// Estimated length of a net label with `chars` characters.
pub(crate) fn net_label_length(chars: usize) -> Length {
    LABEL_CHAR_WIDTH * chars.max(1) as i64 + Length::new(400_000)
}

/// Estimated rectangle of a net label with `chars` characters at `anchor`
/// whose text runs in `direction` (a unit direction `(dx, dy)`, along the
/// wire it sits on), with the text above horizontal lines and left of
/// vertical lines like upstream's rendering.
pub(crate) fn net_label_rect(anchor: Point, direction: (i64, i64), chars: usize) -> Rect {
    let len = net_label_length(chars);
    let (dx, dy) = direction;
    let margin = Length::new(300_000);
    let (a, b) = if dx != 0 {
        (
            Point::new(anchor.x, anchor.y - margin),
            Point::new(anchor.x + len * dx, anchor.y + LABEL_TEXT_HEIGHT),
        )
    } else {
        (
            Point::new(anchor.x - LABEL_TEXT_HEIGHT, anchor.y),
            Point::new(anchor.x + margin, anchor.y + len * dy),
        )
    };
    Rect::bounding([a, b]).unwrap_or(Rect { min: a, max: a })
}

/// The direction in which the text of a net label with `rotation` and
/// `mirrored` runs: along its wire, towards the point the wire continues
/// to (see [`net_label_orientation()`](super::schematic::net_label_orientation)).
pub(crate) fn net_label_direction(rotation: Angle, mirrored: bool) -> (i64, i64) {
    let unit = Length::new(1_000_000);
    let wanted = (rotation.mapped_to_0_360deg(), mirrored);
    [(1, 0), (-1, 0), (0, 1), (0, -1)]
        .into_iter()
        .find(|(dx, dy)| {
            let along_wire = Point::new(unit * *dx, unit * *dy);
            super::schematic::net_label_orientation(Point::ORIGIN, along_wire) == wanted
        })
        .unwrap_or((1, 0))
}

/// Estimated rectangle of a text of `chars` characters (height `height`,
/// about 0.6 x height per character), aligned at `anchor`.
pub(crate) fn text_rect(
    anchor: Point,
    height: Length,
    align: Alignment,
    rotation: Angle,
    chars: usize,
) -> Rect {
    let w = height * 6 * chars.max(1) as i64 / 10;
    let h = height;
    let (x0, x1) = match align.h {
        HAlign::Left => (Length::ZERO, w),
        HAlign::Center => (-w / 2, w / 2),
        HAlign::Right => (-w, Length::ZERO),
    };
    let (y0, y1) = match align.v {
        VAlign::Bottom => (Length::ZERO, h),
        VAlign::Center => (-h / 2, h / 2),
        VAlign::Top => (-h, Length::ZERO),
    };
    Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    }
    .mapped(&Transform::new(anchor, rotation, false))
}

/// Bounding rectangle of a placed symbol in schematic coordinates: the
/// library symbol graphics and pins, and if `with_texts` the estimated
/// extents of its texts (name, value, with attributes substituted).
pub(crate) fn placed_symbol_rect(
    p: &Project,
    schematic: SchematicId,
    symbol: SymbolId,
    with_texts: bool,
) -> Result<Rect> {
    let (body, texts) = placed_symbol_obstacles(p, schematic, symbol, with_texts)?;
    Ok(Rect::bounding(
        [body.min, body.max]
            .into_iter()
            .chain(texts.into_iter().flat_map(|r| [r.min, r.max])),
    )
    .unwrap_or(body))
}

/// Keep the symbol graphics and each text separate for wire clearance checks.
pub(crate) fn placed_symbol_obstacles(
    p: &Project,
    schematic: SchematicId,
    symbol: SymbolId,
    with_texts: bool,
) -> Result<(Rect, Vec<Rect>)> {
    let s = p
        .schematic(schematic)
        .ok_or_else(|| Error::not_found("Schematic", schematic))?;
    let sym = s
        .symbols()
        .get(&symbol)
        .ok_or_else(|| Error::not_found("Symbol", symbol))?;
    let resolved = sym.resolve(p.view())?;
    let body = library_symbol_rect(resolved.lib_symbol, false).mapped(&sym.transform());
    if !with_texts {
        return Ok((body, Vec::new()));
    }
    let lookup = ProjectAttributeLookup::for_symbol(p, s, sym, None, None, None);
    let mut texts = Vec::new();
    for text in sym.texts().values() {
        let value = lookup.substitute(text.text());
        // Unresolved attributes: assume a typical value length.
        let chars = if value.contains("{{") {
            8
        } else {
            value.chars().count()
        };
        if chars == 0 {
            continue;
        }
        texts.push(text_rect(
            text.position(),
            *text.height(),
            text.align(),
            text.rotation(),
            chars,
        ));
    }
    Ok((body, texts))
}

/// The rectangle a placed symbol needs for readable wiring: the symbol
/// with its texts (see [`placed_symbol_rect()`]), extended in the
/// direction of each pin by [`PIN_ROOM`] for a stub wire with a net label.
pub(crate) fn symbol_room_rect(
    p: &Project,
    schematic: SchematicId,
    symbol: SymbolId,
) -> Result<Rect> {
    let rect = placed_symbol_rect(p, schematic, symbol, true)?;
    let sym = p
        .schematic(schematic)
        .and_then(|s| s.symbols().get(&symbol))
        .ok_or_else(|| Error::not_found("Symbol", symbol))?;
    let mut points = vec![rect.min, rect.max];
    for pin in sym.pins(p.view())? {
        let pos = pin.position();
        let end = Point::new(pos.x + PIN_ROOM, pos.y).rotated(pin.rotation() + Angle::DEG180, pos);
        let dir = (
            (pos.x - end.x).to_nm().signum(),
            (pos.y - end.y).to_nm().signum(),
        );
        // A label on the stub, running back to the pin.
        let r = net_label_rect(end, dir, 8);
        points.extend([r.min, r.max, end]);
    }
    Ok(Rect::bounding(points).unwrap_or(rect))
}

/// Symbols larger than this (in both dimensions) are considered frames and
/// ignored as obstacles.
const FRAME_SIZE: (Length, Length) = (Length::new(150_000_000), Length::new(100_000_000));

/// Whether a placed symbol is a frame (see [`FRAME_SIZE`]).
pub(crate) fn is_frame(p: &Project, schematic: SchematicId, symbol: SymbolId) -> Result<bool> {
    let r = placed_symbol_rect(p, schematic, symbol, false)?;
    Ok(r.width() > FRAME_SIZE.0 && r.height() > FRAME_SIZE.1)
}

/// Obstacles on a schematic page: all symbols (except `exclude` and
/// frames; with texts, and with the room for pin labels if `room`), net
/// lines, junctions and net labels.
pub(crate) fn schematic_obstacles(
    p: &Project,
    schematic: SchematicId,
    exclude: &BTreeSet<SymbolId>,
    room: bool,
) -> Result<Vec<Rect>> {
    schematic_obstacles_except(p, schematic, exclude, &BTreeSet::new(), room)
}

pub(crate) fn schematic_obstacles_except(
    p: &Project,
    schematic: SchematicId,
    exclude: &BTreeSet<SymbolId>,
    excluded_segments: &BTreeSet<NetSegmentId>,
    room: bool,
) -> Result<Vec<Rect>> {
    let s = p
        .schematic(schematic)
        .ok_or_else(|| Error::not_found("Schematic", schematic))?;
    let mut rects = Vec::new();
    for id in s.symbols().keys() {
        if exclude.contains(id) || is_frame(p, schematic, *id)? {
            continue;
        }
        rects.push(if room {
            symbol_room_rect(p, schematic, *id)?
        } else {
            placed_symbol_rect(p, schematic, *id, true)?
        });
    }
    for (id, segment) in s.net_segments() {
        if excluded_segments.contains(id) {
            continue;
        }
        rects.extend(segment_obstacles(p, s, segment));
    }
    Ok(rects)
}

pub(crate) fn segment_obstacles(
    p: &Project,
    s: &Schematic,
    segment: &SchematicNetSegment,
) -> Vec<Rect> {
    let mut rects = Vec::new();
    for line in segment.lines().values() {
        let ends = [line.p1(), line.p2()]
            .map(|a| s.net_line_anchor_position(segment.id(), a, p.view()))
            .into_iter()
            .flatten();
        if let Some(r) = Rect::bounding(ends) {
            rects.push(r);
        }
    }
    for junction in segment.junctions().values() {
        rects.push(Rect {
            min: junction.position(),
            max: junction.position(),
        });
    }
    let chars = p
        .circuit()
        .net_signal(segment.net())
        .map_or(8, |n| n.name().as_str().chars().count());
    for l in segment.labels().values() {
        let direction = net_label_direction(l.rotation(), l.mirrored());
        rects.push(net_label_rect(l.position(), direction, chars));
    }
    rects
}

/// Obstacles on a schematic page with a short description for diagnostics:
/// symbols with their fields by designator, wires, junctions and labels by
/// net, and page notes. Excluded symbols and segments and frames are left out.
pub(crate) fn named_obstacles(
    p: &Project,
    schematic: SchematicId,
    exclude: &BTreeSet<SymbolId>,
    excluded_segments: &BTreeSet<NetSegmentId>,
) -> Result<Vec<(Rect, String)>> {
    let s = p
        .schematic(schematic)
        .ok_or_else(|| Error::not_found("Schematic", schematic))?;
    let mut named = Vec::new();
    for (id, symbol) in s.symbols() {
        if exclude.contains(id) || is_frame(p, schematic, *id)? {
            continue;
        }
        let name = super::resolve::component_name(p, symbol.component());
        let (body, texts) = placed_symbol_obstacles(p, schematic, *id, true)?;
        named.push((body, name.clone()));
        named.extend(
            texts
                .into_iter()
                .map(|rect| (rect, format!("{name} field"))),
        );
    }
    for (id, segment) in s.net_segments() {
        if excluded_segments.contains(id) {
            continue;
        }
        // A stub or short local net names its parts: "net GND wiring of C5".
        let mut owners: Vec<String> = segment
            .connected_pins()
            .iter()
            .filter_map(|(owner, _)| s.symbols().get(owner))
            .map(|symbol| super::resolve::component_name(p, symbol.component()))
            .collect();
        owners.sort();
        owners.dedup();
        let net = super::resolve::net_name(p, Some(segment.net()));
        let name = match owners.as_slice() {
            [] => format!("net {net} wiring"),
            few if few.len() <= 3 => format!("net {net} wiring of {}", few.join(", ")),
            _ => format!("net {net} wiring"),
        };
        named.extend(
            segment_obstacles(p, s, segment)
                .into_iter()
                .map(|rect| (rect, name.clone())),
        );
    }
    named.extend(named_sheet_annotations(p, s));
    Ok(named)
}

/// Unique descriptions of the obstacles touching any of `probes`, in order.
pub(crate) fn describe_blockers(named: &[(Rect, String)], probes: &[Rect]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    named
        .iter()
        .filter(|(rect, _)| probes.iter().any(|probe| rect.intersects(probe)))
        .filter(|(_, name)| seen.insert(name.clone()))
        .map(|(_, name)| name.clone())
        .collect()
}

/// Fixed page graphics and buses for bounded block placement.
pub(crate) fn sheet_annotation_obstacles(p: &Project, s: &Schematic) -> Vec<Rect> {
    named_sheet_annotations(p, s)
        .into_iter()
        .map(|(rect, _)| rect)
        .collect()
}

/// Page notes by their text, images, drawn graphics and buses by name.
fn named_sheet_annotations(p: &Project, s: &Schematic) -> Vec<(Rect, String)> {
    let mut rects = Vec::new();
    let lookup = ProjectAttributeLookup::for_schematic(p, s, None);
    for text in s.texts().values() {
        let value = lookup.substitute(text.text());
        if !value.is_empty() {
            let mut excerpt: String = value.chars().take(32).collect();
            if value.chars().count() > 32 {
                excerpt.push_str("...");
            }
            rects.push((
                text_rect(
                    text.position(),
                    *text.height(),
                    text.align(),
                    text.rotation(),
                    value.chars().count(),
                ),
                format!("page note \"{excerpt}\""),
            ));
        }
    }
    for image in s.images().values() {
        let rect = Rect {
            min: Point::ORIGIN,
            max: Point::new(*image.width(), *image.height()),
        };
        rects.push((
            rect.mapped(&Transform::new(image.position(), image.rotation(), false)),
            "page image".to_owned(),
        ));
    }
    let tolerance = PositiveLength::new(Length::new(10_000)).expect("constant is positive");
    for polygon in s.polygons().values() {
        let path = polygon.path().flattened_arcs(tolerance);
        let points = path.vertices().iter().map(|vertex| vertex.pos);
        let margin = *polygon.line_width() / 2 + *tolerance;
        let name = || "page graphics".to_owned();
        if polygon.is_filled() {
            rects.extend(Rect::bounding(points).map(|rect| (rect.expanded(margin), name())));
        } else {
            rects.extend(
                points
                    .clone()
                    .zip(points.skip(1))
                    .filter_map(|(from, to)| Rect::bounding([from, to]))
                    .map(|rect| (rect.expanded(margin), name())),
            );
        }
    }
    for segment in s.bus_segments().values() {
        let bus = p.circuit().bus(segment.bus()).map_or_else(
            || "bus".to_owned(),
            |bus| format!("bus {}", bus.name().as_str()),
        );
        for line in segment.lines().values() {
            if let (Some(from), Some(to)) = (
                segment.junction_position(line.p1()),
                segment.junction_position(line.p2()),
            ) && let Some(rect) = Rect::bounding([from, to])
            {
                rects.push((rect.expanded(*line.width() / 2), bus.clone()));
            }
        }
        let chars = p
            .circuit()
            .bus(segment.bus())
            .map_or(8, |bus| bus.name().as_str().chars().count());
        for label in segment.labels().values() {
            rects.push((
                net_label_rect(
                    label.position(),
                    net_label_direction(label.rotation(), label.mirrored()),
                    chars,
                ),
                format!("{bus} label"),
            ));
        }
    }
    rects
}

/// Area scanned for free schematic positions: from the top left corner
/// (x, y) to the right by the width, rows downwards.
pub(crate) const SCHEMATIC_AREA: (Length, Length, Length) = (
    Length::new(20_320_000),
    Length::new(160_020_000),
    Length::new(203_200_000),
);

/// Returns the first free position (symbol origin, on the 2.54 mm grid)
/// for a symbol whose rect relative to its origin is `local`, scanning
/// rows from the top left of the schematic area.
fn free_position(local: Rect, obstacles: &[Rect], margin: Length) -> Point {
    let grid = Length::new(2_540_000);
    let step = Length::new(5_080_000);
    let (left, top, width) = SCHEMATIC_AREA;
    let mut y = top;
    // Scan at most ~2.5 m downwards; afterwards place below everything.
    for _ in 0..500 {
        let mut x = left;
        while x + local.width() <= left + width || x == left {
            let origin = Point::new(snap(x - local.min.x, grid), snap(y - local.max.y, grid));
            let r = local.translated(origin).expanded(margin);
            if !obstacles.iter().any(|o| o.intersects(&r)) {
                return origin;
            }
            x += step;
        }
        y -= step;
    }
    let bottom = obstacles
        .iter()
        .map(|o| o.min.y)
        .min()
        .unwrap_or(Length::ZERO);
    Point::new(
        snap(left - local.min.x, grid),
        snap(bottom - margin - local.max.y, grid),
    )
}

/// Moves symbols to free positions on their schematic pages (no overlap
/// with other symbols, wires and labels), in the given order, filling rows
/// of about 200 mm from the top left; gates of a component end up next to
/// each other. Every symbol keeps room for a stub wire with a net label in
/// the direction of each pin (12.7 mm), so labels of neighbors do
/// not collide. Keeps rotation and mirroring.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AutoPlaceSymbols {
    /// The symbols to place.
    pub symbols: Vec<SymbolId>,
    /// Free space around each symbol and its pin room (default: 2.54 mm).
    #[serde(default)]
    pub margin: Option<UnsignedLength>,
}

impl Command for AutoPlaceSymbols {
    /// The new positions (in the order of the symbols).
    type Output = Vec<Point>;

    fn text(&self) -> String {
        tr!("CmdMoveSelectedSchematicItems", "Move Schematic Items")
    }

    fn execute(self, tx: &mut Transaction<'_>) -> Result<Vec<Point>> {
        let margin = self
            .margin
            .map_or(Length::new(2_540_000), |m| *m)
            .max(Length::ZERO);
        let exclude: BTreeSet<SymbolId> = self.symbols.iter().copied().collect();
        let mut positions = Vec::new();
        let mut obstacles: Vec<(SchematicId, Vec<Rect>)> = Vec::new();
        for symbol in self.symbols {
            let schematic = super::schematic::symbol_schematic(tx.project(), symbol)?;
            let index = match obstacles.iter().position(|(s, _)| *s == schematic) {
                Some(i) => i,
                None => {
                    let rects = schematic_obstacles(tx.project(), schematic, &exclude, true)?;
                    obstacles.push((schematic, rects));
                    obstacles.len() - 1
                }
            };
            let p = tx.project();
            let sym = p
                .schematic(schematic)
                .and_then(|s| s.symbols().get(&symbol))
                .ok_or_else(|| Error::not_found("Symbol", symbol))?;
            let placed = symbol_room_rect(p, schematic, symbol)?;
            let local = placed.translated(Point::ORIGIN - sym.position());
            let origin = free_position(local, &obstacles[index].1, margin);
            obstacles[index].1.push(local.translated(origin));
            tx.run(MoveSymbol {
                symbol,
                position: Some(origin),
                rotation: None,
                mirrored: None,
            })?;
            positions.push(origin);
        }
        Ok(positions)
    }
}

/// Moves one symbol with the wire stubs that connect only to it: to the
/// free position nearest to `near` (its room rect centre, on the 2.54 mm
/// grid, within about 100 mm), or without `near` to the first free row
/// position as [`AutoPlaceSymbols`] does. Keeps the pin room, margin,
/// rotation and mirroring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceSymbolNear {
    pub symbol: SymbolId,
    pub near: Option<Point>,
}

impl Command for PlaceSymbolNear {
    type Output = Point;

    fn text(&self) -> String {
        tr!("CmdMoveSelectedSchematicItems", "Move Schematic Items")
    }

    fn execute(self, tx: &mut Transaction<'_>) -> Result<Point> {
        let margin = Length::new(2_540_000);
        let schematic = super::schematic::symbol_schematic(tx.project(), self.symbol)?;
        let exclude = BTreeSet::from([self.symbol]);
        let p = tx.project();
        let sheet = p
            .schematic(schematic)
            .ok_or_else(|| Error::not_found("Schematic", schematic))?;
        let sym = sheet
            .symbols()
            .get(&self.symbol)
            .ok_or_else(|| Error::not_found("Symbol", self.symbol))?;
        // Wire stubs owned by this symbol alone move with it.
        let own: Vec<NetSegmentId> = sheet
            .net_segments()
            .values()
            .filter(|segment| {
                let pins = segment.connected_pins();
                !pins.is_empty()
                    && pins.iter().all(|(owner, _)| *owner == self.symbol)
                    && segment.connected_bus_junctions().is_empty()
            })
            .map(|segment| segment.id())
            .collect();
        let owned: BTreeSet<_> = own.iter().copied().collect();
        let obstacles = schematic_obstacles_except(p, schematic, &exclude, &owned, true)?;
        let mut placed = symbol_room_rect(p, schematic, self.symbol)?;
        for id in &own {
            for rect in segment_obstacles(p, sheet, &sheet.net_segments()[id]) {
                placed =
                    Rect::bounding([placed.min, placed.max, rect.min, rect.max]).unwrap_or(placed);
            }
        }
        let from = sym.position();
        let local = placed.translated(Point::ORIGIN - from);
        let origin = self
            .near
            .and_then(|near| nearest_free_position(local, &obstacles, margin, near))
            .unwrap_or_else(|| free_position(local, &obstacles, margin));
        let delta = origin - from;
        tx.run(MoveSymbol {
            symbol: self.symbol,
            position: Some(origin),
            rotation: None,
            mirrored: None,
        })?;
        for id in own {
            let segment = foilfern_core::project::NetSegmentRef {
                schematic,
                segment: id,
            };
            let current = tx
                .project()
                .schematic(schematic)
                .and_then(|sheet| sheet.net_segments().get(&id))
                .ok_or_else(|| Error::not_found("Net segment", id))?;
            let mutations: Vec<_> = current
                .junctions()
                .values()
                .map(
                    |junction| foilfern_core::project::SchematicMutation::SetNetPointPosition {
                        segment,
                        junction: junction.uuid(),
                        position: junction.position() + delta,
                    },
                )
                .chain(current.labels().values().cloned().map(|mut label| {
                    label.set_position(label.position() + delta);
                    foilfern_core::project::SchematicMutation::UpdateNetLabel { segment, label }
                }))
                .map(foilfern_core::project::Mutation::Schematic)
                .collect();
            tx.apply_all(mutations)?;
        }
        Ok(origin)
    }
}

/// The grid origin closest to `near` (by the rect centre) whose rect with
/// `margin` is clear, searching square rings outwards.
fn nearest_free_position(
    local: Rect,
    obstacles: &[Rect],
    margin: Length,
    near: Point,
) -> Option<Point> {
    let grid = Length::new(2_540_000);
    let centre = Point::new(
        (local.min.x + local.max.x) / 2,
        (local.min.y + local.max.y) / 2,
    );
    let base = near - centre;
    for ring in 0..=40i64 {
        let mut best: Option<(i128, Point)> = None;
        for dx in -ring..=ring {
            for dy in -ring..=ring {
                if dx.abs().max(dy.abs()) != ring {
                    continue;
                }
                let origin = Point::new(
                    snap(base.x + grid * dx, grid),
                    snap(base.y + grid * dy, grid),
                );
                let r = local.translated(origin).expanded(margin);
                if obstacles.iter().any(|o| o.intersects(&r)) {
                    continue;
                }
                let offset = origin + centre - near;
                let d = i128::from(offset.x.to_nm()).pow(2) + i128::from(offset.y.to_nm()).pow(2);
                if best.is_none_or(|(old, _)| d < old) {
                    best = Some((d, origin));
                }
            }
        }
        if let Some((_, origin)) = best {
            return Some(origin);
        }
    }
    None
}

/// Natural string order ("R2" < "R10").
pub(crate) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |s: &str| {
        let digits: String = s.chars().skip_while(|c| !c.is_ascii_digit()).collect();
        let prefix: String = s.chars().take_while(|c| !c.is_ascii_digit()).collect();
        (
            prefix,
            digits.parse::<u64>().unwrap_or(u64::MAX),
            s.to_owned(),
        )
    };
    key(a).cmp(&key(b))
}
