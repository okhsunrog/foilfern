//! Lines side by side along one exact way, such as the gate drives of a motor
//! controller.
//!
//! The way is the middle of the bundle. Each line follows it at its own
//! distance, so the gaps stay the same around each corner. At the ends the
//! lines leave the bundle one after the other at 45° to the height of their
//! pins. An outer line has its corner before the inner ones or after them, as
//! needed to keep the gap there as well.

use foilfern_core::project::board::Board;
use foilfern_core::project::{ComponentInstanceId, Project};
use foilfern_core::types::{Layer, Length, Point, PositiveLength, UnsignedLength, Uuid};
use serde::Serialize;

use super::{CopperEndpoint, PlannedTrace};
use crate::commands::{AddVia, NetRef, TraceEndpoint, resolve_pad};
use crate::{Error, Result};

/// Shift of a corner of 45° for each unit of distance: tan(22.5°).
const CORNER: f64 = std::f64::consts::SQRT_2 - 1.;
/// Ends closer than this to the axis of their lane need no corner, in mm.
const STRAIGHT: f64 = 1e-3;

/// One line of a bundle.
#[derive(Debug, Clone)]
pub struct BundleLine {
    /// Pins at the start and the end. Without one, the line ends there with
    /// the bundle.
    pub from: Option<CopperEndpoint>,
    pub to: Option<CopperEndpoint>,
    pub net: Option<NetRef>,
    pub width: PositiveLength,
    /// Width from the pin to where the line joins the bundle, and from where
    /// it leaves it to the other pin.
    pub ends: [PositiveLength; 2],
    /// Distance to the line before this one, instead of that of the bundle.
    pub gap: Option<UnsignedLength>,
}

/// Lines from left to right as seen on the way.
#[derive(Debug, Clone)]
pub struct PlannedBundle {
    pub layer: Layer,
    pub path: Vec<Point>,
    pub gap: UnsignedLength,
    pub lines: Vec<BundleLine>,
}

/// The corners of a line as drawn, in mm.
#[derive(Debug, Clone, Serialize)]
pub struct BundleWay {
    pub width_mm: f64,
    pub points_mm: Vec<(f64, f64)>,
    pub length_mm: f64,
}

type V = [f64; 2];

fn add(a: V, b: V, by: f64) -> V {
    [a[0] + by * b[0], a[1] + by * b[1]]
}

fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn unit(a: V, b: V) -> Option<V> {
    let v = add(b, a, -1.);
    let length = libm::hypot(v[0], v[1]);
    (length > STRAIGHT).then(|| [v[0] / length, v[1] / length])
}

/// To the left of a direction.
fn left(t: V) -> V {
    [-t[1], t[0]]
}

fn refused(reason: String) -> Error {
    Error::InvalidArgument(reason)
}

/// The way of a line `offset` to the left of `path`.
fn lane(path: &[V], offset: f64) -> Result<Vec<V>> {
    let directions: Option<Vec<V>> = path.windows(2).map(|w| unit(w[0], w[1])).collect();
    let directions = directions
        .filter(|all| !all.is_empty())
        .ok_or_else(|| refused("The way of a bundle needs two or more different points.".into()))?;
    let mut points = Vec::with_capacity(path.len());
    for (i, at) in path.iter().enumerate() {
        let before = directions[i.saturating_sub(1)];
        let after = directions[i.min(directions.len() - 1)];
        let turn = dot(before, after);
        if turn < -1e-9 {
            return Err(refused(format!(
                "The way of a bundle turns by more than 90° at ({:.2}, {:.2}) mm.",
                at[0], at[1]
            )));
        }
        let normal = add(left(before), left(after), 1.);
        points.push(add(*at, normal, offset / (1. + turn)));
    }
    for (i, way) in points.windows(2).enumerate() {
        if dot(add(way[1], way[0], -1.), directions[i]) <= 0. {
            return Err(refused(format!(
                "The way of a bundle is too short between ({:.2}, {:.2}) and ({:.2}, {:.2}) mm for its width.",
                path[i][0],
                path[i][1],
                path[i + 1][0],
                path[i + 1][1]
            )));
        }
    }
    Ok(points)
}

/// The corners from a pin to the start of its lane at `start`, which lies
/// `offset` to the left of the way. `t` leads into the bundle.
fn fan(pin: V, start: V, t: V, n: V, offset: f64) -> std::result::Result<Vec<V>, f64> {
    let way = add(start, pin, -1.);
    let (along, across) = (dot(way, t), dot(way, n));
    if across.abs() < STRAIGHT {
        return if along > 0. {
            Ok(vec![start])
        } else {
            Err(-along)
        };
    }
    let shift = CORNER * across.signum() * offset;
    let missing = across.abs() - (along - shift);
    if missing > 1e-6 {
        return Err(missing);
    }
    let joint = add(start, t, -shift);
    let leave = add(add(joint, t, -across.abs()), n, -across);
    Ok(vec![leave, joint])
}

fn mm(p: Point) -> V {
    let (x, y) = p.to_mm();
    [x, y]
}

fn point(p: V) -> Result<Point> {
    let nm = |v: f64| Length::new((v * 1e6).round() as i64);
    if p.iter().any(|v| !v.is_finite() || v.abs() > 1e4) {
        return Err(refused("A bundle leaves the drawing area.".into()));
    }
    Ok(Point::new(nm(p[0]), nm(p[1])))
}

/// A corner with the width of the line up to it.
type Corner = (V, PositiveLength);

/// Leaves out corners on a straight line between their neighbors, unless the
/// width changes there.
fn corners(points: Vec<Corner>) -> Vec<Corner> {
    let mut out: Vec<Corner> = Vec::with_capacity(points.len());
    for (p, width) in points {
        if out.last().is_some_and(|(last, _)| unit(*last, p).is_none()) {
            continue;
        }
        if let [.., (a, _), (b, before)] = out[..]
            && before == width
            && let (Some(first), Some(second)) = (unit(a, b), unit(b, p))
            && dot(first, second) > 1. - 1e-9
        {
            out.pop();
        }
        out.push((p, width));
    }
    out
}

impl CopperEndpoint {
    /// Where an end lies, before any trace of the request exists.
    fn position(&self, project: &Project, board: &Board, vias: &[AddVia]) -> Result<Point> {
        let missing = || refused("An end of a bundle line does not exist.".into());
        let end = match self {
            Self::NewVia(index) => return vias.get(*index).map(|v| v.position).ok_or_else(missing),
            Self::Existing(end) => end,
        };
        let mut segments = board.net_segments().values();
        match end {
            TraceEndpoint::Point(at) => Ok(*at),
            TraceEndpoint::Pad(pad) => {
                let found = resolve_pad(project, board, pad)?;
                pad_position(project, board, (found.component, found.pad))
            }
            TraceEndpoint::FootprintPad { component, pad } => {
                pad_position(project, board, (*component, *pad))
            }
            TraceEndpoint::Via(id) => segments
                .find_map(|s| s.vias().get(id).map(|v| v.position()))
                .ok_or_else(missing),
            TraceEndpoint::BoardPad(id) => segments
                .find_map(|s| s.pads().get(id).map(|p| p.pad().position()))
                .ok_or_else(missing),
            TraceEndpoint::Junction(id) => segments
                .find_map(|s| s.junctions().get(id).map(|j| j.position()))
                .ok_or_else(missing),
            TraceEndpoint::Trace { .. } => Err(refused(
                "A bundle line cannot end on a trace. Give a pad, via or place.".into(),
            )),
        }
    }
}

fn pad_position(
    project: &Project,
    board: &Board,
    (component, pad): (ComponentInstanceId, Uuid),
) -> Result<Point> {
    let device = board
        .device(component)
        .ok_or_else(|| Error::not_found("Device", component))?;
    let pad = device
        .pad(&pad, project.library(), project.circuit())?
        .ok_or_else(|| Error::not_found("Pad", pad))?;
    Ok(pad.position())
}

impl PlannedBundle {
    /// The traces of the lines. `vias` are those of the same request.
    pub(super) fn expand(
        self,
        project: &Project,
        board: &Board,
        vias: &[AddVia],
        traces: &mut Vec<PlannedTrace>,
    ) -> Result<Vec<BundleWay>> {
        let path: Vec<V> = self.path.iter().map(|p| mm(*p)).collect();
        // The distances of the lines from each other, then from the middle.
        let mut places = Vec::with_capacity(self.lines.len());
        let mut at = 0.;
        let mut last = 0.;
        for (i, line) in self.lines.iter().enumerate() {
            let width = line.width.to_mm();
            if i > 0 {
                at += last / 2. + line.gap.unwrap_or(self.gap).to_mm() + width / 2.;
            } else {
                at = width / 2.;
            }
            places.push(at);
            last = width;
        }
        let middle = (at + last / 2.) / 2.;
        let mut ways = Vec::with_capacity(self.lines.len());
        for (i, (line, place)) in self.lines.into_iter().zip(places).enumerate() {
            let offset = middle - place;
            let lane = lane(&path, offset)?;
            let [first, .., end] = lane[..] else {
                return Err(refused("The way of a bundle needs two points.".into()));
            };
            let room = |missing: f64, side: &str| {
                refused(format!(
                    "Line {} of a bundle needs {missing:.2} mm more between its pin and the {side} of the way.",
                    i + 1
                ))
            };
            let mut points: Vec<Corner> = Vec::new();
            let [first_width, last_width] = line.ends;
            if let Some(from) = &line.from {
                let pin = mm(from.position(project, board, vias)?);
                let t = unit(path[0], path[1]).unwrap_or([1., 0.]);
                let start = fan(pin, first, t, left(t), offset);
                points.push((pin, first_width));
                let start = start.map_err(|by| room(by, "start"))?;
                points.extend(start.into_iter().map(|p| (p, first_width)));
            } else {
                points.push((first, line.width));
            }
            points.extend(lane[1..lane.len() - 1].iter().map(|p| (*p, line.width)));
            if let Some(to) = &line.to {
                let pin = mm(to.position(project, board, vias)?);
                let t = unit(path[path.len() - 2], path[path.len() - 1]).unwrap_or([1., 0.]);
                let stop = fan(pin, end, [-t[0], -t[1]], left(t), offset);
                let mut stop = stop.map_err(|by| room(by, "end"))?;
                // The first one of these is where the line leaves its lane.
                points.extend(stop.pop().map(|p| (p, line.width)));
                points.extend(stop.into_iter().rev().map(|p| (p, last_width)));
                points.push((pin, last_width));
            } else {
                points.push((end, line.width));
            }
            // A joint behind the next corner would lead back.
            let folds = |w: &[Corner]| matches!((unit(w[0].0, w[1].0), unit(w[1].0, w[2].0)), (Some(a), Some(b)) if dot(a, b) < -1e-6);
            if points.windows(3).any(folds) {
                return Err(refused(format!(
                    "Line {} of a bundle has no room to leave it. Make the first or last straight part of the way longer.",
                    i + 1
                )));
            }
            let points = corners(points);
            let length = points.windows(2).map(|w| {
                let v = add(w[1].0, w[0].0, -1.);
                libm::hypot(v[0], v[1])
            });
            let length = length.sum::<f64>();
            let round = |v: f64| (v * 1000.).round() / 1000.;
            ways.push(BundleWay {
                width_mm: line.width.to_mm(),
                points_mm: points
                    .iter()
                    .map(|(p, _)| (round(p[0]), round(p[1])))
                    .collect(),
                length_mm: round(length),
            });
            let exact: Vec<Point> = points
                .iter()
                .map(|(p, _)| point(*p))
                .collect::<Result<_>>()?;
            let [start, inner @ .., stop] = &exact[..] else {
                return Err(refused(format!(
                    "Line {} of a bundle has no length.",
                    i + 1
                )));
            };
            let place = |at: &Point| CopperEndpoint::Existing(TraceEndpoint::Point(*at));
            traces.push(PlannedTrace {
                start: line.from.unwrap_or_else(|| place(start)),
                end: line.to.unwrap_or_else(|| place(stop)),
                points: inner.to_vec(),
                layer: Some(self.layer),
                width: None,
                segment_widths: points[1..].iter().map(|(_, width)| *width).collect(),
                net: line.net,
            });
        }
        Ok(ways)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distance(p: V, a: V, b: V) -> f64 {
        let t = add(b, a, -1.);
        let along = (dot(add(p, a, -1.), t) / dot(t, t)).clamp(0., 1.);
        let d = add(p, add(a, t, along), -1.);
        libm::hypot(d[0], d[1])
    }

    /// The least distance between two lines with bends.
    fn between(a: &[V], b: &[V]) -> f64 {
        let ends = |a: &[V], b: &[V]| {
            let each = a.iter().map(|p| {
                let to = b.windows(2).map(|w| distance(*p, w[0], w[1]));
                to.fold(f64::INFINITY, f64::min)
            });
            each.fold(f64::INFINITY, f64::min)
        };
        ends(a, b).min(ends(b, a))
    }

    #[test]
    fn lines_keep_their_distance_around_corners() {
        let path = [[0., 0.], [10., 0.], [14., 4.], [14., 12.]];
        let lanes: Vec<_> = [1.5, 0.75, 0., -0.75]
            .map(|offset| lane(&path, offset).unwrap())
            .into();
        for pair in lanes.windows(2) {
            assert!((between(&pair[0], &pair[1]) - 0.75).abs() < 1e-9);
        }
        assert!(lane(&[[0., 0.], [5., 0.], [1., 0.5]], 0.).is_err());
        assert!(lane(&[[0., 0.], [5., 0.], [5., 0.5], [1., 0.5]], 1.).is_err());
    }

    /// From pins closer together than the lanes, and from others farther
    /// apart.
    #[test]
    fn a_fan_keeps_the_distance_of_the_lanes() {
        for pitch in [0.5, 1.4] {
            let offsets = [1.5, 0.75, 0., -0.75, -1.5];
            let ways: Vec<Vec<V>> = offsets
                .iter()
                .map(|offset| {
                    let pin = [0., offset / 0.75 * pitch];
                    let mut way = vec![pin];
                    let start = [4., *offset];
                    way.extend(fan(pin, start, [1., 0.], [0., 1.], *offset).unwrap());
                    way.push([12., *offset]);
                    let width = PositiveLength::new(Length::new(200_000)).unwrap();
                    let way = way.into_iter().map(|p| (p, width)).collect();
                    corners(way).into_iter().map(|(p, _)| p).collect()
                })
                .collect();
            for pair in ways.windows(2) {
                let least = between(&pair[0], &pair[1]);
                assert!(least > pitch.min(0.75) - 1e-9, "{least} at {pitch}");
            }
            // The outer ones have corners, the middle one has none.
            assert_eq!(
                ways.iter().map(Vec::len).collect::<Vec<_>>(),
                [4, 4, 2, 4, 4]
            );
        }
        // Not enough length for 45°.
        let missing = fan([0., 0.], [0.5, 2.], [1., 0.], [0., 1.], 0.).unwrap_err();
        assert!((missing - 1.5).abs() < 1e-9);
    }
}
