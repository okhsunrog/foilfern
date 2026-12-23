//! When each piece of new copper grows. A connection starts at one of its pads
//! and spreads along its own copper. Each layer has its own front, so a trace
//! on the other side waits until the via has grown through the board.

use std::collections::{BTreeMap, BTreeSet};

use bevy::math::Vec2;

use crate::board::{Spot, Trace, Via, um};
use crate::script::{Order, Style};
use crate::tracks::smooth;

/// A trace which grows from `trace.a` to `trace.b`.
#[derive(Debug, Clone)]
pub struct Growth {
    pub trace: Trace,
    pub start: f32,
    pub end: f32,
}

/// A via which grows from one side of the board to the other.
#[derive(Debug, Clone)]
pub struct Pierce {
    pub via: Via,
    pub start: f32,
    pub time: f32,
    pub from_top: bool,
}

/// Where the head of a connection is, for a camera which follows it.
#[derive(Debug, Clone, Copy)]
pub struct Way {
    pub time: f32,
    pub at: Vec2,
    pub top: bool,
}

/// A connection as a whole, for its sound.
#[derive(Debug, Clone, Copy)]
pub struct Run {
    pub start: f32,
    pub end: f32,
    pub from: Vec2,
    pub to: Vec2,
}

#[derive(Debug, Default, Clone)]
pub struct Plan {
    pub traces: Vec<Growth>,
    pub vias: Vec<Pierce>,
    pub way: Vec<Way>,
    pub runs: Vec<Run>,
}

pub struct Settings<'a> {
    pub time: f32,
    pub style: Style,
    pub order: Order,
    /// Nets to begin with.
    pub first: &'a [String],
    /// Seconds for one via.
    pub via: f32,
    /// How many times slower traces grow on the bottom side.
    pub below: f32,
    /// Length of a sixteenth note; connections start on one.
    pub grid: Option<f32>,
}

/// A place on one side of the board.
type Node = (Spot, bool);

/// What growing costs, in millimeters of a trace on the top side.
struct Costs<'a> {
    vias: BTreeMap<Spot, &'a Via>,
    /// Price of a via.
    via: f32,
    /// Factor for the bottom side.
    below: f32,
}

struct Edge {
    trace: Trace,
    from: f32,
    to: f32,
    before: Option<usize>,
}

/// A connected piece of a net.
struct Piece {
    root: Node,
    length: f32,
    edges: Vec<Edge>,
    /// Cost of each place and the edge which led there.
    nodes: BTreeMap<Node, (f32, Option<usize>)>,
}

impl Piece {
    /// Takes all traces out of `left` which `root` is connected to.
    fn walk(root: Node, left: &mut Vec<Trace>, costs: &Costs<'_>) -> Self {
        let mut piece = Self {
            root,
            length: 0.1,
            edges: Vec::new(),
            nodes: BTreeMap::new(),
        };
        piece.reach(root, 0., None, false, costs);
        loop {
            // The next trace which its front reaches.
            let next = left
                .iter()
                .enumerate()
                .flat_map(|(i, t)| {
                    [(t.a, false), (t.b, true)].map(|(p, turned)| {
                        let (cost, before) = piece.nodes.get(&(um(p), t.top))?;
                        Some((*cost, i, turned, *before))
                    })
                })
                .flatten()
                .min_by(|x, y| x.0.total_cmp(&y.0));
            let Some((from, index, turned, before)) = next else {
                return piece;
            };
            let mut trace = left.remove(index);
            if turned {
                trace = trace.turned();
            }
            let slow = if trace.top { 1. } else { costs.below };
            let to = from + trace.length() * slow;
            let (end, through) = ((um(trace.b), trace.top), trace.b_through);
            piece.edges.push(Edge {
                trace,
                from,
                to,
                before,
            });
            let last = Some(piece.edges.len() - 1);
            piece.reach(end, to, last, through, costs);
        }
    }

    /// Reaches a place, and the other side of the board where a via or a
    /// plated hole leads there.
    fn reach(
        &mut self,
        (spot, top): Node,
        cost: f32,
        before: Option<usize>,
        through: bool,
        costs: &Costs<'_>,
    ) {
        let is_via = costs.vias.contains_key(&spot);
        let via = costs.via;
        let mut set = |side: bool, cost: f32| {
            let node = self.nodes.entry((spot, side)).or_insert((cost, before));
            if cost < node.0 {
                *node = (cost, before);
            }
        };
        set(top, cost);
        if through {
            set(!top, cost);
        } else if is_via {
            set(!top, cost + via);
        }
        // A via at the very end also needs its time.
        let end = if is_via { cost + via } else { cost };
        self.length = self.length.max(end);
    }

    fn net(&self) -> &str {
        &self.edges[0].trace.net
    }

    /// Walks the piece again at other costs.
    fn again(mut self, costs: &Costs<'_>) -> Self {
        let mut left = self.edges.drain(..).map(|e| e.trace).collect();
        Self::walk(self.root, &mut left, costs)
    }

    /// The longest way from the root.
    fn way(&self, time: impl Fn(f32) -> f32) -> Vec<Way> {
        let mut at = self
            .edges
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.to.total_cmp(&b.1.to))
            .map(|(i, _)| i);
        let mut out = Vec::new();
        while let Some(i) = at {
            let edge = &self.edges[i];
            for (cost, at) in [(edge.to, edge.trace.b), (edge.from, edge.trace.a)] {
                out.push(Way {
                    time: time(cost),
                    at,
                    top: edge.trace.top,
                });
            }
            at = edge.before;
        }
        out.reverse();
        out
    }
}

/// Splits the traces into connected pieces, each starting at its leftmost pad.
fn pieces(traces: &[Trace], costs: &Costs<'_>) -> Vec<Piece> {
    let mut nets: BTreeMap<&str, Vec<Trace>> = BTreeMap::new();
    for t in traces {
        nets.entry(&t.net).or_default().push(t.clone());
    }
    let mut out = Vec::new();
    for mut left in nets.into_values() {
        while !left.is_empty() {
            let (_, root, side) = left
                .iter()
                .flat_map(|t| [(!t.a_pad, t.a, t.top), (!t.b_pad, t.b, t.top)])
                .min_by(|x, y| x.0.cmp(&y.0).then(x.1.x.total_cmp(&y.1.x)))
                .unwrap();
            out.push(Piece::walk((um(root), side), &mut left, costs));
        }
    }
    out
}

/// Seconds between two connections which a camera follows.
const TRAVEL: f32 = 0.55;

/// Plans the growth of `traces` and `vias`. Times count from its start.
pub fn plan(traces: &[Trace], vias: &[Via], settings: &Settings<'_>) -> Plan {
    let mut costs = Costs {
        vias: vias.iter().map(|v| (um(v.at), v)).collect(),
        via: 0.,
        below: settings.below,
    };
    let mut pieces = pieces(traces, &costs);
    let rank = |p: &Piece| {
        let listed = settings.first.iter().position(|n| n == p.net());
        listed.unwrap_or(usize::MAX)
    };
    let key = |p: &Piece| match settings.order {
        Order::Left | Order::Single | Order::Together => p.root.0.0 as f32,
        Order::Right => -p.root.0.0 as f32,
        Order::Short => p.length,
        Order::Long => -p.length,
    };
    pieces.sort_by(|a, b| rank(a).cmp(&rank(b)).then(key(a).total_cmp(&key(b))));
    let count = pieces.len();
    let steps = count.max(2) as f32 - 1.;
    let total = settings.time.max(0.01);
    let gap = if settings.order == Order::Single && count > 1 {
        TRAVEL.min(total * 0.4 / steps)
    } else {
        0.
    };
    let pause = if settings.style == Style::Pierce {
        settings.via
    } else {
        0.
    };
    // The share of the time each piece gets depends on its length, and the
    // price of a via in millimeters on that time.
    let mut own = vec![total; count];
    for round in 0..5 {
        let longest = pieces.iter().map(|p| p.length).fold(0.1, f32::max);
        let sum: f32 = pieces.iter().map(|p| p.length.powf(0.8)).sum();
        for (p, own) in pieces.iter().zip(&mut own) {
            let share = (p.length / longest).sqrt();
            *own = match settings.order {
                Order::Single => (total - gap * (count as f32 - 1.)) * p.length.powf(0.8) / sum,
                Order::Together => total * (0.3 + 0.7 * share),
                _ => total * (0.14 + 0.46 * share),
            };
        }
        if pause == 0. || round == 4 {
            break;
        }
        pieces = pieces
            .into_iter()
            .zip(&own)
            .map(|(p, own)| {
                costs.via = pause * p.length / own;
                p.again(&costs)
            })
            .collect();
    }
    let mut out = Plan::default();
    let mut cursor = 0.;
    let mut placed = BTreeSet::new();
    for (i, (piece, own)) in pieces.iter().zip(&own).enumerate() {
        let delay = match settings.order {
            Order::Together => 0.,
            Order::Single => cursor,
            _ => (total - own) * i as f32 / steps,
        };
        // Rounded down, so that nothing ends after the scene.
        let delay = settings.grid.map_or(delay, |g| (delay / g).floor() * g);
        cursor += own + gap;
        let time = |cost: f32| delay + own * cost / piece.length;
        for edge in &piece.edges {
            out.traces.push(Growth {
                trace: edge.trace.clone(),
                start: time(edge.from),
                end: time(edge.to),
            });
        }
        let way = piece.way(time);
        if let (Some(first), Some(last)) = (way.first(), way.last()) {
            out.runs.push(Run {
                start: first.time,
                end: last.time,
                from: first.at,
                to: last.at,
            });
        }
        out.way.extend(way);
        for (spot, via) in costs.vias.iter().filter(|(_, v)| v.net == piece.net()) {
            let cost = |side| piece.nodes.get(&(*spot, side)).map(|n| n.0);
            let (top, bottom) = (cost(true), cost(false));
            if let Some(first) = top.into_iter().chain(bottom).reduce(f32::min)
                && placed.insert(*spot)
            {
                out.vias.push(Pierce {
                    via: (*via).clone(),
                    start: time(first),
                    time: pause,
                    from_top: top.is_some_and(|t| t <= first),
                });
            }
        }
    }
    // Vias without a trace, such as ground stitching, follow as a wave.
    let mut lone: Vec<&Via> = vias
        .iter()
        .filter(|v| !placed.contains(&um(v.at)))
        .collect();
    lone.sort_by(|a, b| (a.at.x + a.at.y * 0.4).total_cmp(&(b.at.x + b.at.y * 0.4)));
    let time = (pause * 1.3).min(total * 0.5);
    let steps = lone.len().max(2) as f32 - 1.;
    out.vias.extend(lone.iter().enumerate().map(|(i, via)| {
        let start = (total - time) * i as f32 / steps;
        // They come out on the other side on the note.
        let out = start + time * 0.9;
        let out = settings.grid.map_or(out, |g| (out / g).floor() * g);
        Pierce {
            via: (*via).clone(),
            start: (out - time * 0.9).max(0.),
            time,
            from_top: true,
        }
    }));
    out
}

/// Where the head of a trace is, and whether on the top side.
pub fn head(way: &[Way], t: f32) -> Option<(Vec2, bool)> {
    let i = way.partition_point(|w| w.time <= t);
    Some(match (i.checked_sub(1).map(|i| way[i]), way.get(i)) {
        (Some(a), Some(b)) => {
            let f = (t - a.time) / (b.time - a.time).max(1e-4);
            (a.at.lerp(b.at, f), if f < 0.5 { a.top } else { b.top })
        }
        (Some(a), None) => (a.at, a.top),
        (None, first) => first.map(|w| (w.at, w.top))?,
    })
}

/// Smooth position of a camera which follows `way`, and how far it is on the
/// bottom side, 0 to 1.
pub fn follow(way: &[Way], t: f32) -> Option<(Vec2, f32)> {
    let last = way.last()?;
    const N: i32 = 12;
    let (mut place, mut below) = (Vec2::ZERO, 0.);
    for i in -N..=N {
        let u = i as f32 / N as f32;
        let weight = 1. - u.abs();
        place += head(way, (t + u * 0.6).min(last.time))?.0 * weight;
        let top = head(way, t + 0.15 + u * 0.5)?.1;
        below += if top { 0. } else { weight };
    }
    Some((place / N as f32, smooth(below / N as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace(a: (f32, f32), b: (f32, f32), top: bool, pads: (bool, bool)) -> Trace {
        Trace {
            a: a.into(),
            b: b.into(),
            width: 0.2,
            top,
            inside: 0.,
            net: "N".into(),
            a_pad: pads.0,
            b_pad: pads.1,
            a_through: false,
            b_through: false,
        }
    }

    fn via(x: f32) -> Via {
        Via {
            at: Vec2::new(x, 0.),
            size: 0.6,
            hole: 0.3,
            net: "N".into(),
        }
    }

    fn settings(style: Style, first: &[String]) -> Settings<'_> {
        Settings {
            time: 4.,
            style,
            order: Order::Together,
            first,
            via: 0.5,
            below: 1.,
            grid: None,
        }
    }

    /// Pad, 4 mm on top, via, 4 mm on the bottom, via, 4 mm on top, pad.
    fn hop() -> (Vec<Trace>, Vec<Via>) {
        let traces = vec![
            trace((12., 0.), (8., 0.), true, (true, false)),
            trace((8., 0.), (4., 0.), false, (false, false)),
            trace((0., 0.), (4., 0.), true, (true, false)),
        ];
        (traces, vec![via(4.), via(8.)])
    }

    #[test]
    fn a_trace_waits_for_its_via_and_goes_on_below() {
        let (traces, vias) = hop();
        let plan = plan(&traces, &vias, &settings(Style::Pierce, &[]));
        let [a, b, c] = &plan.traces[..] else {
            panic!("{plan:?}")
        };
        assert_eq!((a.start, a.trace.a.x, b.trace.top), (0., 0., false));
        assert!((b.start - a.end - 0.5).abs() < 0.02, "{plan:?}");
        assert!((c.start - b.end - 0.5).abs() < 0.02, "{plan:?}");
        assert!((c.end - 4.).abs() < 0.01);
        let [v, w] = &plan.vias[..] else { panic!() };
        assert!((v.start - a.end).abs() < 0.01 && v.from_top);
        assert!((w.start - b.end).abs() < 0.01 && !w.from_top);
        // The way of the camera is the same path with its pauses.
        assert_eq!(plan.way.len(), 6);
        assert_eq!(follow(&plan.way, 0.).unwrap().1, 0.);
        assert!(follow(&plan.way, 2.).unwrap().1 > 0.9);
    }

    #[test]
    fn a_camera_gets_more_time_below() {
        let (traces, vias) = hop();
        let slow = Settings {
            below: 2.,
            ..settings(Style::Pierce, &[])
        };
        let plan = plan(&traces, &vias, &slow);
        let time = |i: usize| plan.traces[i].end - plan.traces[i].start;
        assert!((time(1) / time(0) - 2.).abs() < 0.01, "{plan:?}");
        assert!((plan.traces[2].end - 4.).abs() < 0.01);
    }

    #[test]
    fn flow_does_not_stop() {
        let (traces, vias) = hop();
        let plan = plan(&traces, &vias, &settings(Style::Flow, &[]));
        assert!((plan.traces[1].start - plan.traces[0].end).abs() < 1e-4);
        assert!(plan.vias.iter().all(|v| v.time == 0.));
    }

    #[test]
    fn single_nets_follow_each_other_in_the_given_order() {
        let mut traces = Vec::new();
        for (i, net) in ["A", "B", "C"].iter().enumerate() {
            let x = i as f32 * 3.;
            traces.push(Trace {
                net: (*net).into(),
                ..trace((x, 1.), (x, 9.), true, (true, true))
            });
        }
        let first = ["C".to_owned()];
        let plan = plan(
            &traces,
            &[],
            &Settings {
                order: Order::Single,
                ..settings(Style::Pierce, &first)
            },
        );
        let nets: Vec<_> = plan.traces.iter().map(|g| g.trace.net.as_str()).collect();
        assert_eq!(nets, ["C", "A", "B"]);
        assert!(plan.traces.windows(2).all(|w| w[0].end < w[1].start));
        assert!(plan.traces[2].end <= 4.01);
    }
}
