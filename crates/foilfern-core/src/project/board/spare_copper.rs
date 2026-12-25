//! Traces which no connection needs (original, no upstream counterpart).
//!
//! A dead end leads from used copper to nowhere, and a second way joins what
//! another way of the net joins already. Both are left over when a route goes
//! another way than an earlier one. DRC accepts them, as in LibrePCB: they
//! need not be wrong. But they take the room of others, and a long dead end
//! is an antenna.

use std::collections::{BTreeMap, BTreeSet};

use petgraph::unionfind::UnionFind;

use super::plane_fragments_builder::max_arc_tolerance;
use super::{Board, BoardExportResult, FootprintPadView, centerline_length_mm};
use crate::geometry::TraceAnchor;
use crate::project::error::{EntityKind, Error};
use crate::project::{BoardId, NetSegmentId, NetSignalId, Project};
use crate::types::{Layer, Point, PositiveLength, Uuid};
use crate::utils::clipper_helpers::{self as ch, ClipperPaths};

/// Shorter ones belong to the shape of a joint.
const DEAD_END_MM: f64 = 0.5;
const SECOND_WAY_MM: f64 = 3.;
/// Distance of the points where a trace is compared with a pour.
const SAMPLE_MM: f64 = 0.1;

/// Copper of a net which could go without opening a connection.
#[derive(Debug, Clone, PartialEq)]
pub struct SpareCopper {
    pub net: NetSignalId,
    /// It joins what is joined already, instead of ending nowhere.
    pub second_way: bool,
    /// Where it leaves the used copper.
    pub from: Point,
    /// Its farthest end, or where it meets the used copper again.
    pub to: Point,
    pub length_mm: f64,
    pub traces: Vec<Uuid>,
    pub vias: Vec<Uuid>,
}

type Node = (Option<NetSegmentId>, TraceAnchor);

pub(super) struct Edge {
    pub ends: [usize; 2],
    pub trace: Uuid,
    pub layer: Layer,
    pub width: PositiveLength,
    length_mm: f64,
}

/// The traces of a net between their anchors.
pub(super) struct Network<'a> {
    nodes: Vec<Node>,
    pub places: Vec<Point>,
    pub edges: Vec<Edge>,
    /// Edges at each node.
    at: Vec<Vec<usize>>,
    pads: Vec<FootprintPadView<'a>>,
    pours: BTreeMap<Layer, ClipperPaths>,
}

impl<'a> Network<'a> {
    pub fn new(p: &'a Project, board: &'a Board, net: NetSignalId) -> BoardExportResult<Self> {
        let mut own = Self {
            nodes: Vec::new(),
            places: Vec::new(),
            edges: Vec::new(),
            at: Vec::new(),
            pads: Vec::new(),
            pours: BTreeMap::new(),
        };
        let mut known = BTreeMap::new();
        for (id, segment) in board.net_segments() {
            if segment.net() != Some(net) {
                continue;
            }
            for trace in segment.traces().values() {
                let mut ends = [0; 2];
                for (end, anchor) in ends.iter_mut().zip([trace.p1(), trace.p2()]) {
                    let own_segment = !matches!(anchor, TraceAnchor::FootprintPad { .. });
                    let node = (own_segment.then_some(*id), anchor);
                    let position = board.anchor_position(segment, anchor, p.library(), p.circuit());
                    let position = position.ok_or(super::BoardExportError::Logic(
                        "Trace endpoint could not be resolved.",
                    ))?;
                    *end = *known.entry(node).or_insert_with(|| {
                        own.nodes.push(node);
                        own.places.push(position);
                        own.at.push(Vec::new());
                        own.nodes.len() - 1
                    });
                }
                for end in ends {
                    own.at[end].push(own.edges.len());
                }
                own.edges.push(Edge {
                    ends,
                    trace: trace.uuid(),
                    layer: trace.layer(),
                    width: trace.width(),
                    length_mm: centerline_length_mm(own.places[ends[0]], own.places[ends[1]]),
                });
            }
        }
        if own.edges.is_empty() {
            return Ok(own);
        }
        for device in board.devices().values() {
            let pads = device.pads(p.library(), p.circuit())?;
            own.pads
                .extend(pads.into_iter().filter(|pad| pad.net() == Some(net)));
        }
        for plane in board.planes().values().filter(|p| p.net() == Some(net)) {
            let filled = board.derived().fragments_of(plane.id());
            let filled = ch::paths_to_clipper(filled, max_arc_tolerance());
            own.pours.entry(plane.layer()).or_default().extend(filled);
        }
        Ok(own)
    }

    /// The node of an anchor with a trace.
    pub fn find(&self, anchor: TraceAnchor) -> Option<usize> {
        self.nodes.iter().position(|(_, own)| *own == anchor)
    }

    pub fn anchor(&self, node: usize) -> TraceAnchor {
        self.nodes[node].1
    }

    pub fn edges_at(&self, node: usize) -> &[usize] {
        &self.at[node]
    }

    pub fn is_pad(&self, node: usize) -> bool {
        matches!(
            self.anchor(node),
            TraceAnchor::Pad(_) | TraceAnchor::FootprintPad { .. }
        )
    }

    fn in_pour(&self, layer: Layer, at: Point) -> bool {
        let at = ch::point_to_clipper(at);
        let mut pours = self.pours.get(&layer).into_iter().flatten();
        pours.any(|pour| clipper::point_in_polygon(at, pour) != 0)
    }

    /// Whether an end which has only this trace left lies in other copper.
    fn joins_other_copper(&self, node: usize, edge: usize) -> bool {
        if self.is_pad(node) {
            return true;
        }
        let at = self.places[node];
        let layer = self.edges[edge].layer;
        if matches!(self.nodes[node].1, TraceAnchor::Via(_)) {
            return self.pours.keys().any(|layer| self.in_pour(*layer, at));
        }
        let in_pad = |pad: &FootprintPadView| {
            let own = at.rotated(-pad.rotation(), pad.position()) - pad.position();
            let (x, y) = own.to_mm();
            let size = pad.properties();
            let (width, height) = (size.width().to_mm(), size.height().to_mm());
            pad.is_on_layer(layer) && x.abs() <= width / 2. && y.abs() <= height / 2.
        };
        let on_trace = |(i, other): (usize, &Edge)| {
            let [a, b] = other.ends.map(|end| self.places[end]);
            i != edge
                && other.layer == layer
                && !other.ends.contains(&node)
                && distance_mm(at, a, b) < other.width.to_mm() / 2.
        };
        self.pads.iter().any(in_pad) || self.edges.iter().enumerate().any(on_trace)
    }

    /// Whether a trace meets a pour of its net.
    fn meets_pour(&self, edge: &Edge) -> bool {
        if !self.pours.contains_key(&edge.layer) {
            return false;
        }
        let [a, b] = edge.ends.map(|end| self.places[end]);
        let steps = (edge.length_mm / SAMPLE_MM).ceil().max(1.) as i64;
        (0..=steps).any(|i| {
            let along = |a: i64, b: i64| a + (b - a) * i / steps;
            let x = along(a.x.to_nm(), b.x.to_nm());
            let y = along(a.y.to_nm(), b.y.to_nm());
            self.in_pour(edge.layer, Point::new(x.into(), y.into()))
        })
    }

    /// Edges of dead ends, found from their tips.
    fn dead(&self) -> BTreeSet<usize> {
        let mut left: Vec<_> = self.at.iter().map(Vec::len).collect();
        let mut dead = BTreeSet::new();
        let mut tips: Vec<_> = (0..self.nodes.len()).filter(|i| left[*i] == 1).collect();
        while let Some(tip) = tips.pop() {
            let rest = self.at[tip].iter().find(|edge| !dead.contains(*edge));
            let Some(&edge) = rest else {
                continue;
            };
            if self.joins_other_copper(tip, edge) || self.meets_pour(&self.edges[edge]) {
                continue;
            }
            dead.insert(edge);
            for end in self.edges[edge].ends {
                left[end] -= 1;
                if left[end] == 1 {
                    tips.push(end);
                }
            }
        }
        dead
    }

    /// Whether a node has a purpose without the dead edges.
    fn is_used(&self, node: usize, dead: &BTreeSet<usize>) -> bool {
        let (_, anchor) = self.nodes[node];
        let in_pour = |layer: &Layer| self.in_pour(*layer, self.places[node]);
        self.is_pad(node)
            || self.at[node].iter().any(|edge| !dead.contains(edge))
            || matches!(anchor, TraceAnchor::Via(_)) && self.pours.keys().any(in_pour)
    }

    /// Joins dead edges to pieces which hang on the used copper.
    fn pieces(&self, dead: &BTreeSet<usize>) -> Vec<Vec<usize>> {
        let mut sets = UnionFind::<usize>::new(self.edges.len());
        for (node, at) in self.at.iter().enumerate() {
            if !self.is_used(node, dead) {
                for pair in at.windows(2) {
                    sets.union(pair[0], pair[1]);
                }
            }
        }
        let mut pieces = BTreeMap::<_, Vec<_>>::new();
        for edge in dead {
            pieces.entry(sets.find(*edge)).or_default().push(*edge);
        }
        pieces.into_values().collect()
    }

    fn dead_ends(&self, net: NetSignalId, dead: &BTreeSet<usize>) -> Vec<SpareCopper> {
        let mut found = Vec::new();
        for piece in self.pieces(dead) {
            let ends: BTreeSet<_> = piece.iter().flat_map(|e| self.edges[*e].ends).collect();
            let used = |node: &&usize| self.is_used(**node, dead);
            let root = ends.iter().find(used);
            let root = *root.unwrap_or(&self.edges[piece[0]].ends[0]);
            let from = self.places[root];
            let far = |node: &usize| centerline_length_mm(from, self.places[*node]);
            let tip = ends.iter().max_by(|a, b| far(a).total_cmp(&far(b)));
            let inside = ends.iter().filter(|node| !used(node)).copied();
            let to = self.places[*tip.unwrap_or(&root)];
            found.push(self.describe(net, false, [from, to], &piece, inside));
        }
        found.retain(|end| end.length_mm > DEAD_END_MM);
        found
    }

    /// The longest way of each loop, without the pours. Pads and branches
    /// are the places where ways meet.
    fn second_ways(&self, net: NetSignalId, dead: &BTreeSet<usize>) -> Vec<SpareCopper> {
        let at = |node: usize| self.at[node].iter().filter(|edge| !dead.contains(*edge));
        let meets = |node: usize| self.is_pad(node) || at(node).count() != 2;
        let mut seen = dead.clone();
        let mut ways = Vec::new();
        for start in (0..self.nodes.len()).filter(|node| meets(*node)) {
            for &first in at(start) {
                let mut way = Vec::new();
                let mut inside = Vec::new();
                let mut node = start;
                let mut next = Some(first);
                while let Some(edge) = next.filter(|edge| seen.insert(*edge)) {
                    way.push(edge);
                    let [a, b] = self.edges[edge].ends;
                    node = if a == node { b } else { a };
                    if meets(node) {
                        break;
                    }
                    inside.push(node);
                    next = at(node).copied().find(|other| *other != edge);
                }
                if !way.is_empty() {
                    let ends = [start, node].map(|end| self.places[end]);
                    let spare = self.describe(net, true, ends, &way, inside.into_iter());
                    ways.push(([start, node], spare));
                }
            }
        }
        ways.sort_by(|a, b| a.1.length_mm.total_cmp(&b.1.length_mm));
        let mut joined = UnionFind::<usize>::new(self.nodes.len());
        ways.retain(|([a, b], way)| !joined.union(*a, *b) && way.length_mm > SECOND_WAY_MM);
        ways.into_iter().map(|(_, way)| way).collect()
    }

    fn describe(
        &self,
        net: NetSignalId,
        second_way: bool,
        [from, to]: [Point; 2],
        edges: &[usize],
        inside: impl Iterator<Item = usize>,
    ) -> SpareCopper {
        let via = |node| match self.nodes[node] {
            (_, TraceAnchor::Via(via)) => Some(via),
            _ => None,
        };
        SpareCopper {
            net,
            second_way,
            from,
            to,
            length_mm: edges.iter().map(|e| self.edges[*e].length_mm).sum(),
            traces: edges.iter().map(|e| self.edges[*e].trace).collect(),
            vias: inside.filter_map(via).collect(),
        }
    }
}

/// Distance of a point from a line between two others.
pub(super) fn distance_mm(at: Point, a: Point, b: Point) -> f64 {
    let [(x, y), (ax, ay), (bx, by)] = [at, a, b].map(Point::to_mm);
    let (dx, dy) = (bx - ax, by - ay);
    let square = dx * dx + dy * dy;
    let along = if square > 0. {
        (((x - ax) * dx + (y - ay) * dy) / square).clamp(0., 1.)
    } else {
        0.
    };
    libm::hypot(x - ax - along * dx, y - ay - along * dy)
}

impl Project {
    /// Dead ends and second ways among the traces of all nets. Loops in nets
    /// with pours are no second ways, they carry more current. The planes
    /// have to be filled.
    pub fn spare_copper(&self, board: BoardId) -> BoardExportResult<Vec<SpareCopper>> {
        let model = self.board(board).ok_or(Error::NotFound {
            kind: EntityKind::Board,
            uuid: board.0,
        })?;
        let segments = model.net_segments().values();
        let nets: BTreeSet<_> = segments.filter_map(|s| s.net()).collect();
        let mut found = Vec::new();
        for net in nets {
            let network = Network::new(self, model, net)?;
            let dead = network.dead();
            found.extend(network.dead_ends(net, &dead));
            if !model.planes().values().any(|p| p.net() == Some(net)) {
                found.extend(network.second_ways(net, &dead));
            }
        }
        Ok(found)
    }
}
