//! Rough ways for the router, given by landmarks of the board.

use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::board::Board;
use foilfern_core::project::{ComponentInstanceId, NetSignalId, Project};
use foilfern_core::types::{Layer, Length, Point};
use foilfern_editor::commands::autoroute::{
    RouteSketch, SketchLeg, SketchLine, SketchResult, pad_box, part_box,
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error::{ToolError, ToolResult};
use crate::resolve;
use crate::tools::board_edit::{copper_layer, positive, unsigned};
use crate::tools::trace_path::{PadAddress, footprint_pad_id};

/// How far lines may go from the way to each side by default.
const CORRIDOR_MM: f64 = 2.5;
/// Distance of a waypoint from the part it is beside.
const BESIDE_MM: f64 = 1.;

/// A rough way for one line, or for several which run side by side. The
/// router finds the exact path inside, or names the place where it is too
/// narrow.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SketchArgs {
    /// One line, or up to 16 which run side by side as a bus.
    pub lines: Vec<SketchLineArgs>,
    /// Rough way between the ends, in order. Straight lines join the places,
    /// so give one for each turn. Omit it for a straight way.
    #[serde(default)]
    pub path: Vec<WaypointArgs>,
    /// Copper layer from the start on. Default: the layer of the first pad.
    pub layer: Option<String>,
    /// How far the lines may go to each side of the way, in mm (default 2.5).
    /// It has to hold all lines side by side.
    pub corridor_mm: Option<f64>,
    /// Copper gap between neighboring lines in mm, if larger than the rules.
    pub gap: Option<f64>,
    /// Keep the given order of the lines, from left to right along the way.
    /// By default the order of the pads decides.
    #[serde(default)]
    pub keep_order: bool,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SketchLineArgs {
    /// Pad where the line starts, e.g. U1.15.
    pub from: SketchEnd,
    /// Pad where it ends, on the same net.
    pub to: SketchEnd,
    /// Trace width in mm. Default: the width of the net class. Use neck_down
    /// for narrow launches from fine pads.
    pub width: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SketchEnd {
    Via(SketchVia),
    Pad(PadAddress),
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SketchVia {
    /// UUID of an existing via.
    pub via: String,
}

/// A place on the way. Give exactly one of x with y, pad, via, between,
/// left_of, right_of, above or below.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaypointArgs {
    pub x: Option<f64>,
    pub y: Option<f64>,
    /// A pad, e.g. C3.1.
    pub pad: Option<PadAddress>,
    /// UUID of an existing via.
    pub via: Option<String>,
    /// The middle between two parts or pads, e.g. ["C503", "C504.2"].
    pub between: Option<[String; 2]>,
    /// Beside a part, seen from the top of the board.
    pub left_of: Option<String>,
    pub right_of: Option<String>,
    pub above: Option<String>,
    pub below: Option<String>,
    /// Distance from the courtyard of that part in mm (default 1).
    pub distance: Option<f64>,
    /// Change to this copper layer here. The lines can only change the layer
    /// near such a place, and near their pads.
    pub layer: Option<String>,
}

type Box2 = [Point; 2];

fn middle([from, to]: Box2) -> Point {
    let half = |a: Length, b: Length| Length::new(a.to_nm().midpoint(b.to_nm()));
    Point::new(half(from.x, to.x), half(from.y, to.y))
}

/// A part such as C503, or one of its pads such as C503.1.
fn named_box(p: &Project, board: &Board, name: &str) -> ToolResult<Box2> {
    if let Ok((part, _)) = resolve::component(p, name) {
        return part_box(p, board, part)
            .ok_or_else(|| ToolError::not_found(format!("{name} is not on this board.")));
    }
    let (part, pad) = footprint_pad_id(p, board, &PadAddress::Label(name.to_owned()))?;
    let device = board.device(part);
    let pad = match device {
        Some(device) => device.pad(&pad, p.library(), p.circuit())?,
        None => None,
    };
    let pad = pad.ok_or_else(|| ToolError::not_found(format!("{name} is not on this board.")))?;
    Ok(pad_box(&pad))
}

/// The middle of the gap between two boxes.
fn between([a, b]: [Box2; 2]) -> Point {
    let axis = |of: fn(&Point) -> Length| {
        // The facing edges, or the edges of the part they share.
        let low = of(&a[0]).max(of(&b[0]));
        let high = of(&a[1]).min(of(&b[1]));
        Length::new(low.to_nm().midpoint(high.to_nm()))
    };
    Point::new(axis(|p| p.x), axis(|p| p.y))
}

impl WaypointArgs {
    fn place(&self, p: &Project, board: &Board) -> ToolResult<Point> {
        let distance = positive(self.distance.unwrap_or(BESIDE_MM), "path[].distance")?;
        let beside = [
            (&self.left_of, -1, 0),
            (&self.right_of, 1, 0),
            (&self.above, 0, 1),
            (&self.below, 0, -1),
        ];
        let mut found = Vec::new();
        for (name, dx, dy) in beside {
            let Some(name) = name else {
                continue;
            };
            let [low, high] = named_box(p, board, name)?;
            let center = middle([low, high]);
            let edge = |side: i64, low: Length, center: Length, high: Length| match side {
                1 => high + *distance,
                -1 => low - *distance,
                _ => center,
            };
            found.push(Point::new(
                edge(dx, low.x, center.x, high.x),
                edge(dy, low.y, center.y, high.y),
            ));
        }
        if let Some([a, b]) = &self.between {
            found.push(between([named_box(p, board, a)?, named_box(p, board, b)?]));
        }
        if let Some(pad) = &self.pad {
            let (part, pad) = footprint_pad_id(p, board, pad)?;
            let pad = TraceAnchor::FootprintPad {
                device: part.0,
                pad,
            };
            found.extend(anchor_position(p, board, pad));
        }
        if let Some(via) = &self.via {
            let via = TraceAnchor::Via(resolve::required_uuid(via, "via")?);
            let place = anchor_position(p, board, via);
            found.push(place.ok_or_else(|| ToolError::not_found("Via not found on this board."))?);
        }
        match (self.x, self.y) {
            (Some(x), Some(y)) => {
                found.push(Point::from_mm(x, y)?);
            }
            (None, None) => {}
            _ => return Err(ToolError::invalid("A place needs both x and y.")),
        }
        match found[..] {
            [place] => Ok(place),
            _ => Err(ToolError::invalid(
                "Each place on the path needs exactly one of x with y, pad, via, between, left_of, right_of, above or below.",
            )),
        }
    }
}

fn anchor_position(p: &Project, board: &Board, anchor: TraceAnchor) -> Option<Point> {
    let mut segments = board.net_segments().values();
    match anchor {
        TraceAnchor::FootprintPad { device, pad } => {
            let device = board.device(ComponentInstanceId(device))?;
            let pad = device.pad(&pad, p.library(), p.circuit()).ok()??;
            Some(pad.position())
        }
        _ => segments.find_map(|s| board.anchor_position(s, anchor, p.library(), p.circuit())),
    }
}

/// An end with its net, its place and its only layer, if it has one.
struct End {
    anchor: TraceAnchor,
    net: NetSignalId,
    place: Point,
    layer: Option<Layer>,
}

impl SketchEnd {
    fn resolve(&self, p: &Project, board: &Board) -> ToolResult<End> {
        let none = || ToolError::invalid("An end of a sketched line has no net.");
        match self {
            Self::Pad(address) => {
                let (part, id) = footprint_pad_id(p, board, address)?;
                let missing = || ToolError::not_found("Pad not found on this board.");
                let device = board.device(part).ok_or_else(missing)?;
                let pad = device.pad(&id, p.library(), p.circuit())?;
                let pad = pad.ok_or_else(missing)?;
                Ok(End {
                    anchor: pad.trace_anchor(),
                    net: pad.net().ok_or_else(none)?,
                    place: pad.position(),
                    layer: (!pad.properties().is_tht()).then(|| pad.solder_layer()),
                })
            }
            Self::Via(SketchVia { via }) => {
                let id = resolve::required_uuid(via, "via")?;
                let own = |segment: &&foilfern_core::project::board::BoardNetSegment| {
                    segment.vias().contains_key(&id)
                };
                let segment = board.net_segments().values().find(own);
                let segment =
                    segment.ok_or_else(|| ToolError::not_found("Via not found on this board."))?;
                Ok(End {
                    anchor: TraceAnchor::Via(id),
                    net: segment.net().ok_or_else(none)?,
                    place: segment.vias()[&id].position(),
                    layer: None,
                })
            }
        }
    }
}

impl SketchArgs {
    pub(super) fn resolve(&self, p: &Project, board: &Board) -> ToolResult<RouteSketch> {
        if !(1..=16).contains(&self.lines.len()) {
            return Err(ToolError::invalid("A sketch needs 1 to 16 lines."));
        }
        let reach = positive(self.corridor_mm.unwrap_or(CORRIDOR_MM), "corridor_mm")?;
        let mut lines = Vec::new();
        let mut ends = [Vec::new(), Vec::new()];
        let mut layer = self.layer.as_deref().map(copper_layer).transpose()?;
        for line in &self.lines {
            let from = line.from.resolve(p, board)?;
            let to = line.to.resolve(p, board)?;
            if from.net != to.net {
                return Err(ToolError::invalid(format!(
                    "A sketched line has to stay on one net, but it leads from {} to {}.",
                    resolve::net_name(p, from.net),
                    resolve::net_name(p, to.net)
                )));
            }
            layer = layer.or(from.layer);
            let width = line.width.map(|width| positive(width, "lines[].width"));
            lines.push(SketchLine {
                net: from.net,
                from: from.anchor,
                to: to.anchor,
                width: width.transpose()?,
            });
            ends[0].push(from.place);
            ends[1].push(to.place);
        }
        let [start, end] = ends.map(|places| {
            let count = places.len() as i64;
            let sum = |of: fn(&Point) -> i64| places.iter().map(of).sum::<i64>() / count;
            Point::new(
                Length::new(sum(|p| p.x.to_nm())),
                Length::new(sum(|p| p.y.to_nm())),
            )
        });
        let mut leg = SketchLeg {
            layer: layer.unwrap_or(Layer::TOP_COPPER),
            path: vec![start],
            reach: *reach,
        };
        let mut legs = Vec::new();
        for waypoint in &self.path {
            let place = waypoint.place(p, board)?;
            leg.path.push(place);
            if let Some(name) = &waypoint.layer {
                let layer = copper_layer(name)?;
                if layer != leg.layer {
                    let next = SketchLeg {
                        layer,
                        path: vec![place],
                        reach: *reach,
                    };
                    legs.push(std::mem::replace(&mut leg, next));
                }
            }
        }
        leg.path.push(end);
        legs.push(leg);
        for leg in &legs {
            if !board.copper_layers().contains(&leg.layer) {
                return Err(ToolError::invalid(format!(
                    "Layer {} of the sketch is not enabled on this board.",
                    leg.layer.id()
                )));
            }
        }
        let gap = self.gap.map(|gap| unsigned(gap, "gap")).transpose()?;
        Ok(RouteSketch {
            lines,
            legs,
            gap: gap.map(|gap| gap.get()),
            keep_order: self.keep_order,
        })
    }
}

/// Says in words what did not work out.
pub(super) fn warnings(sketches: &[SketchResult]) -> Vec<String> {
    let mut warnings = Vec::new();
    for sketch in sketches {
        let names: Vec<_> = sketch.lines.iter().map(|line| line.net.as_str()).collect();
        let names = names.join(", ");
        if let Some(closed) = sketch.shortage.as_ref().filter(|s| !s.walls.is_empty()) {
            warnings.push(format!(
                "{names} have no way side by side: they {closed}. Lead the path around these or below them on another layer."
            ));
            let open: Vec<_> = sketch.lines.iter().filter(|line| !line.routed).collect();
            let open: Vec<_> = open.iter().map(|line| line.net.as_str()).collect();
            if !open.is_empty() {
                warnings.push(format!("No way for {} in the corridor.", open.join(", ")));
            }
            continue;
        }
        if let Some(shortage) = &sketch.shortage {
            warnings.push(format!(
                "{names} do not fit side by side. The bundle {shortage}. They were routed one by one inside the corridor. Move the way or a neighbor, widen corridor_mm, or take fewer or narrower lines."
            ));
        } else if sketch.side_by_side == Some(false) {
            warnings.push(format!(
                "{names} found no common way, so they were routed one by one inside the corridor. Check that the path leads from one end to the other on layers which are free there."
            ));
        } else if !sketch.crossed.is_empty() {
            let pairs: Vec<_> = sketch
                .crossed
                .iter()
                .map(|pair| pair.join(" and "))
                .collect();
            warnings.push(format!(
                "The ends of {} lie in another order at one side, so these lines have to cross there. Swap their pins, or change the layer near that side.",
                pairs.join(", ")
            ));
        }
        for line in sketch.lines.iter().filter(|line| !line.routed) {
            warnings.push(match &line.shortage {
                Some(shortage) => format!("No way for {} in its corridor: it {shortage}.", line.net),
                None => format!(
                    "No way for {} in its corridor. A trace would fit, but no exact path was found. Widen corridor_mm, or place its via or launch with routing_copper_prepare first.",
                    line.net
                ),
            });
        }
    }
    warnings
}
