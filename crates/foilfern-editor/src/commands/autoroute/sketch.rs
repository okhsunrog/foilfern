//! Lines along a rough way given by the caller, alone or side by side.
//! No upstream counterpart.

use foilfern_autoroute::{
    AccessBlocker, CorridorLeg, FrontierBlocker, Route, RoutingProblem, RoutingRegion,
    RoutingResult, Shortage, Sketch, SketchReport, TerminalId,
};
use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::board::{AirWire, Board, FootprintPadView};
use foilfern_core::project::{ComponentInstanceId, NetSignalId, Project};
use foilfern_core::types::{Layer, Length, Point, PositiveLength};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{ExtractedProblem, RoutingObject, RoutingObjectKind, RoutingSearchBlocker};
use crate::commands::resolve;
use crate::{Error, Result};

/// Several lines which run side by side, or a single one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteSketch {
    pub lines: Vec<SketchLine>,
    /// The way between the ends of the lines, layer after layer.
    pub legs: Vec<SketchLeg>,
    /// Copper gap between neighbors, if larger than their clearance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<Length>,
    /// Keep the lines in the given order from left to right along the way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_order: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SketchLine {
    pub net: NetSignalId,
    pub from: TraceAnchor,
    pub to: TraceAnchor,
    /// Default: the width of the net class or of the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<PositiveLength>,
}

/// Rough points on a layer. The next leg begins where this one ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SketchLeg {
    pub layer: Layer,
    pub path: Vec<Point>,
    /// How far a center line may go from the path.
    pub reach: Length,
}

/// A length which is written in millimeters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mm(pub Length);

impl Serialize for Mm {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.0.to_mm())
    }
}

impl<'de> Deserialize<'de> for Mm {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mm = f64::deserialize(deserializer)?;
        Length::from_mm(mm)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

fn mm(p: Point) -> [Mm; 2] {
    [Mm(p.x), Mm(p.y)]
}

/// What became of a sketch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SketchResult {
    /// From left to right along the way.
    pub lines: Vec<SketchLineResult>,
    /// Width of all lines with their gaps, if there are several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_mm: Option<Mm>,
    /// Whether several lines have found a common way. If not, they were
    /// routed one by one inside the corridor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_by_side: Option<bool>,
    /// Lines whose ends lie the other way around at one side of the way.
    /// They cannot stay side by side to the end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crossed: Vec<[String; 2]>,
    /// The place where the lines do not fit side by side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortage: Option<SketchShortage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SketchLineResult {
    pub net: String,
    pub routed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_mm: Option<Mm>,
    /// The exact way, layer after layer. A via joins two pieces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<SketchPiece>,
    /// Why there is no way, if a narrower trace would get through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortage: Option<SketchShortage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SketchPiece {
    pub layer: Layer,
    pub points_mm: Vec<[Mm; 2]>,
}

/// The narrowest place on a way. Both widths are copper, the clearance to
/// the neighbors comes on top.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SketchShortage {
    pub needed_mm: Mm,
    pub available_mm: Mm,
    pub at_mm: [Mm; 2],
    pub layer: Layer,
    /// What bounds the place on its two sides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub between: Vec<String>,
    /// What closes the way across the whole corridor, one after the other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub walls: Vec<SketchWall>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SketchWall {
    pub object: String,
    pub at_mm: [Mm; 2],
    pub layer: Layer,
}

impl std::fmt::Display for SketchShortage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.walls.is_empty() {
            let wall = |wall: &SketchWall| {
                let [x, y] = wall.at_mm.map(|v| v.0.to_mm());
                format!("{} at ({x:.2}, {y:.2}) on {}", wall.object, wall.layer.id())
            };
            let walls: Vec<_> = self.walls.iter().map(wall).collect();
            return write!(f, "would have to cross {}", walls.join(", then "));
        }
        let [x, y] = self.at_mm.map(|v| v.0.to_mm());
        let [needed, available] = [self.needed_mm, self.available_mm].map(|v| v.0.to_mm());
        write!(
            f,
            "needs {needed:.2} mm, has {available:.2} mm at ({x:.2}, {y:.2})"
        )?;
        write!(f, " on {}", self.layer.id())?;
        match &self.between[..] {
            [] => Ok(()),
            [one] => write!(f, " beside {one}"),
            [one, other, ..] => write!(f, " between {one} and {other}"),
        }
    }
}

/// Pitch of the grid if nothing but sketches is routed.
pub(super) const GRID_PITCH: Length = Length::new(50_000);
/// Space around the corridors for the pads and the vias at their edges.
const MARGIN: Length = Length::new(2_000_000);

/// The part of the board with all sketches of a problem.
pub(super) fn region(problem: &RoutingProblem) -> Option<RoutingRegion> {
    let mut points = Vec::new();
    for sketch in &problem.sketches {
        let reach = sketch.legs.iter().map(|leg| leg.reach).max()? + MARGIN;
        let ends = sketch.lines.iter().flatten();
        let ends = ends.map(|end| problem.terminals[end.0].position);
        let path = sketch.legs.iter().flat_map(|leg| leg.path.iter().copied());
        for p in path.chain(ends) {
            points.push(Point::new(p.x - reach, p.y - reach));
            points.push(Point::new(p.x + reach, p.y + reach));
        }
    }
    let [low, high] = bounds(&points)?;
    RoutingRegion::new(low, high)
}

/// Opposite corners of the box around some points.
fn bounds(points: &[Point]) -> Option<[Point; 2]> {
    let x = || points.iter().map(|p| p.x);
    let y = || points.iter().map(|p| p.y);
    Some([
        Point::new(x().min()?, y().min()?),
        Point::new(x().max()?, y().max()?),
    ])
}

fn invalid(text: impl Into<String>) -> Error {
    Error::InvalidArgument(text.into())
}

/// The path of a route in its layers, joined at the corners.
fn pieces(route: &Route) -> Vec<SketchPiece> {
    let mut pieces: Vec<SketchPiece> = Vec::new();
    for segment in &route.segments {
        match pieces.last_mut() {
            Some(piece)
                if piece.layer == segment.layer
                    && piece.points_mm.last() == Some(&mm(segment.start)) =>
            {
                piece.points_mm.push(mm(segment.end));
            }
            _ => pieces.push(SketchPiece {
                layer: segment.layer,
                points_mm: vec![mm(segment.start), mm(segment.end)],
            }),
        }
    }
    pieces
}

/// A name for the object which a person finds on the board.
fn object_name(p: &Project, board: &Board, object: RoutingObject) -> String {
    use RoutingObjectKind as Kind;
    let part = |device| {
        let part = p.circuit().component_instance(ComponentInstanceId(device));
        part.map_or_else(|| "?".to_owned(), |part| part.name().as_str().to_owned())
    };
    let kind = match object.kind {
        Kind::Trace => "a trace",
        Kind::Via => "a via",
        Kind::Pad => "a pad",
        Kind::Junction => "a junction",
        Kind::Hole => "a hole",
        Kind::Polygon | Kind::Circle => "a drawing",
        Kind::StrokeText => "a text",
        Kind::Zone => "a zone",
        Kind::Plane => "a pour",
        Kind::Courtyard => "the courtyard",
    };
    if let Some(device) = object.device_uuid {
        let name = part(device);
        if object.kind != Kind::Pad {
            return format!("{kind} of {name}");
        }
        let pad = board
            .device(ComponentInstanceId(device))
            .and_then(|d| d.pad(&object.uuid, p.library(), p.circuit()).ok().flatten());
        return pad.map_or(name.clone(), |pad| format!("{name}.{}", pad.name_or_uuid()));
    }
    let segment = board.net_segments().values().find(|segment| {
        segment.traces().contains_key(&object.uuid) || segment.vias().contains_key(&object.uuid)
    });
    match segment.and_then(|segment| segment.net()) {
        Some(net) => format!("{kind} of {}", resolve::net_name(p, Some(net))),
        None => kind.to_owned(),
    }
}

impl RouteSketch {
    /// The connections of the lines as air wires.
    pub(super) fn wires(&self, p: &Project, board: &Board) -> Result<Vec<AirWire>> {
        let place = |net, anchor: TraceAnchor| {
            let mut segments = board.net_segments().values();
            let position = match anchor {
                TraceAnchor::FootprintPad { device, pad } => board
                    .device(ComponentInstanceId(device))
                    .and_then(|d| d.pad(&pad, p.library(), p.circuit()).ok().flatten())
                    .filter(|pad| pad.net() == Some(net))
                    .map(|pad| pad.position()),
                _ => segments.find_map(|segment| {
                    board
                        .anchor_position(segment, anchor, p.library(), p.circuit())
                        .filter(|_| segment.net() == Some(net))
                }),
            };
            let name = resolve::net_name(p, Some(net));
            position.ok_or_else(|| invalid(format!("An end of the sketch is not on net {name}.")))
        };
        let wire = |line: &SketchLine| {
            if line.from == line.to {
                return Err(invalid("A sketched line needs two different ends."));
            }
            let [from, to] = [place(line.net, line.from)?, place(line.net, line.to)?];
            Ok(AirWire::new(line.net, (line.from, from), (line.to, to)))
        };
        self.lines.iter().map(wire).collect()
    }

    /// Adds the sketch to a problem which has the terminals of its lines.
    pub(super) fn add_to(
        &self,
        problem: &mut RoutingProblem,
        terminal: impl Fn(TraceAnchor) -> Option<TerminalId>,
    ) -> Result<()> {
        let ends = |line: &SketchLine| Some([terminal(line.from)?, terminal(line.to)?]);
        let lines = self.lines.iter().map(ends).collect::<Option<Vec<_>>>();
        let lines = lines.ok_or_else(|| invalid("An end of the sketch cannot be routed."))?;
        let enabled = |layer: &Layer| {
            let rules = &problem.rules;
            let allowed = rules.allowed_layers.as_ref();
            problem.copper_layers.contains(layer) && allowed.is_none_or(|own| own.contains(layer))
        };
        if let Some(leg) = self.legs.iter().find(|leg| !enabled(&leg.layer)) {
            let layer = leg.layer.id();
            let text = format!("Layer {layer} of the sketch is not enabled for routing.");
            return Err(invalid(text));
        }
        let leg = |leg: &SketchLeg| CorridorLeg {
            layers: vec![leg.layer],
            path: leg.path.clone(),
            reach: leg.reach,
        };
        problem.sketches.push(Sketch {
            lines,
            legs: self.legs.iter().map(leg).collect(),
            gap: self.gap,
            keep_order: self.keep_order,
        });
        Ok(())
    }

    /// Puts the names of the board into a report of the router.
    pub(super) fn result(
        &self,
        p: &Project,
        board: &Board,
        extracted: &ExtractedProblem,
        report: &SketchReport,
        routed: &RoutingResult,
    ) -> SketchResult {
        let name = |line: usize| resolve::net_name(p, Some(self.lines[line].net));
        let neighbor = |neighbor: &FrontierBlocker| match *neighbor {
            FrontierBlocker::Existing(AccessBlocker::BoardEdge) => "the board edge".to_owned(),
            FrontierBlocker::Existing(object) => match extracted.access_object(object) {
                RoutingSearchBlocker::Existing { object } => object_name(p, board, object),
                _ => "the board edge".to_owned(),
            },
            FrontierBlocker::RegionBoundary => "the edge of the corridor".to_owned(),
            FrontierBlocker::Generated { net, .. } => {
                let net = resolve::net_name(p, Some(NetSignalId(net)));
                format!("the new trace of {net}")
            }
        };
        let shortage = |shortage: &Shortage| SketchShortage {
            needed_mm: Mm(shortage.needed),
            available_mm: Mm(shortage.available),
            at_mm: mm(shortage.at),
            layer: shortage.layer,
            between: shortage.neighbors.iter().map(neighbor).collect(),
            walls: shortage
                .walls
                .iter()
                .map(|wall| SketchWall {
                    object: neighbor(&wall.object),
                    at_mm: mm(wall.at),
                    layer: wall.layer,
                })
                .collect(),
        };
        let line = |&line: &usize| {
            let open = report.open.iter().find(|(open, _)| *open == line);
            let net = self.lines[line].net.0;
            let route = routed.routes.iter().find(|route| route.net == net);
            let length = |route: &Route| {
                let pieces = route.segments.iter();
                let nm = pieces.map(|s| (s.end - s.start).length().to_nm()).sum();
                Mm(Length::new(nm))
            };
            SketchLineResult {
                net: name(line),
                routed: open.is_none(),
                length_mm: route.map(length),
                path: route.map(pieces).unwrap_or_default(),
                shortage: open.and_then(|(_, place)| place.as_ref()).map(shortage),
            }
        };
        SketchResult {
            lines: report.order.iter().map(line).collect(),
            width_mm: (self.lines.len() > 1).then_some(Mm(report.width)),
            side_by_side: (self.lines.len() > 1).then_some(!report.trunk.is_empty()),
            crossed: report.crossed.iter().map(|pair| pair.map(name)).collect(),
            shortage: report.shortage.as_ref().map(shortage),
        }
    }
}

/// Opposite corners of the courtyard and the pads of a placed part.
pub fn part_box(p: &Project, board: &Board, part: ComponentInstanceId) -> Option<[Point; 2]> {
    let device = board.device(part)?;
    let transform = device.transform();
    let footprint = device.footprint(p.library()).ok()?;
    let mut points = Vec::new();
    for polygon in footprint.polygons().iter() {
        if polygon.layer().is_package_courtyard() {
            let outline = transform.map(polygon.path());
            points.extend(outline.vertices().iter().map(|vertex| vertex.pos));
        }
    }
    for circle in footprint.circles().iter() {
        if circle.layer().is_package_courtyard() {
            let (center, r) = (transform.map(&circle.center()), *circle.diameter() / 2);
            points.push(Point::new(center.x - r, center.y - r));
            points.push(Point::new(center.x + r, center.y + r));
        }
    }
    for pad in device.pads(p.library(), p.circuit()).ok()? {
        points.extend(pad_box(&pad));
    }
    bounds(&points)
}

/// Opposite corners of the box around a pad.
pub fn pad_box(pad: &FootprintPadView<'_>) -> [Point; 2] {
    let size = pad.properties();
    let [x, y] = [*size.width(), *size.height()].map(|side| side.to_nm() as f64 / 2.);
    let (sin, cos) = pad.rotation().to_rad().sin_cos();
    let reach = |a: f64, b: f64| Length::new((a.abs() + b.abs()).round() as i64);
    let (x, y) = (reach(x * cos, y * sin), reach(x * sin, y * cos));
    let center = pad.position();
    [
        Point::new(center.x - x, center.y - y),
        Point::new(center.x + x, center.y + y),
    ]
}
