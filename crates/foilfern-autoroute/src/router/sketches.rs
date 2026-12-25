//! Lines along a rough way given by the caller.
//!
//! The way of a sketch becomes the corridor of its nets. If several lines run
//! side by side, one trace as wide as all of them looks for the trunk first.
//! Where it fits, its lines fit too. Each line then has a lane beside the
//! middle of the trunk, and the ordinary search draws it there from pad to
//! pad. If something does not fit, the narrowest place on the way and its
//! neighbors are named, which says more than a failed search.
//! Original routing code, no LibrePCB counterpart.

use std::collections::{BTreeSet, HashMap, VecDeque};

use super::corridors::{Area, Line};
use super::lanes::{Lane, last_direction, side_by_side, turn_out};
use super::{P, Router, merge_collinear, nm};
use crate::grid::{BLOCKED, FREE, owner_of, usable};
use crate::search::{Query, STEP};
use crate::{
    CorridorLeg, FrontierBlocker, LayerScope, Shortage, Sketch, SketchReport, TerminalId, Wall,
};
use foilfern_core::types::{Layer, Length, Point};

/// Owner of nothing, for which all copper is in the way.
const NOBODY: u32 = FREE;
/// A line leaves its pads within this distance.
const LAUNCH: f64 = 500_000.;
/// Step of the measured widths in nanometers.
const FINE: i64 = 10_000;

/// Where a way starts or stops, and the routing layers for that.
#[derive(Clone, Copy)]
struct End {
    at: P,
    slots: u64,
}

/// A path of one width between two places inside a corridor.
struct Passage<'a> {
    area: &'a Area,
    ends: [Vec<End>; 2],
    /// How far from the ends it may start and stop.
    reach: f64,
    clearance: Length,
    owner: u32,
}

/// What a way needs of its surroundings.
#[derive(Clone, Copy)]
struct Section {
    half: i64,
    /// Radius of the free place for a change of the layer.
    change: i64,
}

/// The lines beside the middle of a trunk.
struct Lanes {
    places: Vec<Lane>,
    /// All lines and gaps.
    width: i64,
    /// Distance from the middle to the outer edges. On the grid the lines
    /// take a little more place.
    half: i64,
    /// The same for a row of vias, where the lines change the layer.
    vias: Vec<Lane>,
    change: i64,
    clearance: Length,
}

fn diagonal(a: f64, b: f64) -> f64 {
    (a * a + b * b).sqrt()
}

/// Position of a point to the left of a direction.
fn side(direction: (i64, i64), from: P, at: P) -> f64 {
    let (dx, dy) = (direction.0 as f64, direction.1 as f64);
    let length = diagonal(dx, dy).max(1.);
    (dx * (at.y - from.y) as f64 - dy * (at.x - from.x) as f64) / length
}

fn center(points: &[P]) -> P {
    let count = points.len().max(1) as i64;
    let sum = |of: fn(&P) -> i64| points.iter().map(of).sum::<i64>() / count;
    P::new(sum(|p| p.x), sum(|p| p.y))
}

impl Router<'_> {
    /// Prepares the corridors and lanes of all sketches.
    pub(super) fn plan_sketches(&mut self, stop: &dyn Fn() -> bool) {
        let problem = self.problem;
        let mut reports = Vec::with_capacity(problem.sketches.len());
        for sketch in &problem.sketches {
            let report = self.plan_sketch(sketch, stop);
            reports.push(report);
        }
        // Lanes are as close as allowed, which the coarse maps deny.
        if reports.iter().any(|report| !report.trunk.is_empty()) {
            self.exact_edges = true;
            self.trace_maps.clear();
        }
        self.sketch_reports = reports;
    }

    fn slot(&self, layer: Layer) -> Option<usize> {
        let own = |i: &usize| self.problem.copper_layers[*i] == layer;
        self.routing.iter().position(own)
    }

    fn slots(&self, layers: &LayerScope) -> u64 {
        match layers {
            LayerScope::All => u64::MAX,
            LayerScope::Only(layers) => layers
                .iter()
                .filter_map(|layer| self.slot(*layer))
                .fold(0, |slots, slot| slots | 1 << slot),
        }
    }

    /// The layers on which a trunk may begin or stop. With `inside` these are
    /// also the ones of further legs which begin within `reach` of the pads.
    fn trunk_slots(&self, sketch: &Sketch, end: usize, at: P, reach: f64, inside: bool) -> u64 {
        let near = |point: &Point| {
            let p = P::from(*point);
            diagonal((p.x - at.x) as f64, (p.y - at.y) as f64) <= reach
        };
        let last = sketch.legs.len().saturating_sub(1);
        let legs = sketch.legs.iter().enumerate();
        let legs = legs.map(|(i, leg)| (if end == 0 { i } else { last - i }, leg));
        let usable = legs.filter(|(place, leg)| {
            let begins = if end == 0 {
                leg.path.first()
            } else {
                leg.path.last()
            };
            *place == 0 || inside && begins.is_some_and(near)
        });
        usable
            .map(|(_, leg)| self.slots(&LayerScope::Only(leg.layers.clone())))
            .fold(0, |all, slots| all | slots)
    }

    fn area(&self, legs: &[CorridorLeg], margin: f64) -> Area {
        Area::new(self.grid, self.routing.len(), legs, margin, |layer| {
            self.slot(layer)
        })
    }

    /// The corridor of a line. Around the terminals it may use their layers
    /// as well, and so change to a way on another layer.
    fn line_area(&self, sketch: &Sketch) -> Area {
        let mut legs = sketch.legs.clone();
        for (end, leg) in [(0, sketch.legs.first()), (1, sketch.legs.last())] {
            let Some(leg) = leg else {
                continue;
            };
            let mut launch = leg.clone();
            launch.path.clear();
            for line in &sketch.lines {
                let terminal = &self.problem.terminals[line[end].0];
                launch.path.push(terminal.position);
                if let LayerScope::Only(own) = &terminal.layers {
                    let more = own.iter().filter(|layer| !leg.layers.contains(layer));
                    launch.layers.extend(more);
                }
            }
            launch.path.sort();
            legs.push(launch);
        }
        self.area(&legs, 0.)
    }

    fn net_of(&self, terminal: TerminalId) -> Option<u32> {
        let net = self.problem.terminals.get(terminal.0)?.net;
        self.nets.binary_search(&net).ok().map(|i| i as u32)
    }

    fn pads(&self, sketch: &Sketch, end: usize) -> Vec<P> {
        let at = |line: &[TerminalId; 2]| P::from(self.problem.terminals[line[end].0].position);
        sketch.lines.iter().map(at).collect()
    }

    fn plan_sketch(&mut self, sketch: &Sketch, stop: &dyn Fn() -> bool) -> SketchReport {
        let mut report = SketchReport {
            order: (0..sketch.lines.len()).collect(),
            ..SketchReport::default()
        };
        let nets: Vec<_> = sketch
            .lines
            .iter()
            .map(|line| self.net_of(line[0]))
            .collect();
        let Some(nets) = nets.into_iter().collect::<Option<Vec<u32>>>() else {
            return report;
        };
        if nets.len() > 1 {
            let lanes = self.lanes(sketch, &nets);
            report.width = Length::new(lanes.width);
            let widest = nets.iter().map(|net| self.width_of(*net).to_nm() / 2).max();
            let margin = lanes.half - widest.unwrap_or_default();
            let area = self.area(&sketch.legs, margin as f64);
            let starts = self.pads(sketch, 0);
            let ends = self.pads(sketch, 1);
            let (Some(first), Some(last)) = (sketch.legs.first(), sketch.legs.last()) else {
                return report;
            };
            let reach = nm(first.reach.max(last.reach)) + 2. * lanes.half as f64;
            let at = [center(&starts), center(&ends)];
            // Close to the pads there is often no room for all lines. Then
            // the trunk may begin behind the first change of the layer, and
            // each line finds its own way there.
            let passage = |inside: bool| {
                let slots = |end: usize| self.trunk_slots(sketch, end, at[end], reach, inside);
                Passage {
                    area: &area,
                    ends: [0, 1].map(|end| {
                        vec![End {
                            at: at[end],
                            slots: slots(end),
                        }]
                    }),
                    reach,
                    clearance: lanes.clearance,
                    owner: NOBODY,
                }
            };
            let (passage, inner) = (passage(false), passage(true));
            let section = Section {
                half: lanes.half,
                change: lanes.change,
            };
            let narrow = sketch
                .legs
                .iter()
                .find(|leg| nm(leg.reach) <= margin as f64);
            let trunk = match narrow {
                Some(_) => None,
                None => self
                    .trunk(&passage, section, stop)
                    .or_else(|| self.trunk(&inner, section, stop)),
            };
            let Some(trunk) = trunk else {
                report.shortage = match narrow {
                    // The caller's own corridor cannot hold the lines.
                    Some(leg) => leg.path.first().zip(leg.layers.first()).map(|(at, layer)| {
                        let widest = 2 * widest.unwrap_or_default();
                        Shortage {
                            needed: Length::new(2 * lanes.half),
                            available: leg.reach * 2 + Length::new(widest),
                            at: *at,
                            layer: *layer,
                            neighbors: vec![FrontierBlocker::RegionBoundary; 2],
                            walls: Vec::new(),
                        }
                    }),
                    None => self.shortage(&passage, section, stop),
                };
                if let Some(shortage) = &mut report.shortage {
                    // The caller counts lines and gaps, not grid lines.
                    let extra = Length::new(2 * lanes.half - lanes.width);
                    shortage.needed -= extra;
                    shortage.available = (shortage.available - extra).max(Length::ZERO);
                }
                // Without a trunk the lines still have their corridor.
                for net in nets {
                    self.areas.insert(net, self.line_area(sketch));
                }
                return report;
            };
            (report.order, report.crossed) = self.order(sketch, &trunk, &starts, &ends);
            // Offsets belong to the places in the order, not to the lines.
            let lanes = if report.order.is_sorted() {
                lanes
            } else {
                let sorted = Sketch {
                    lines: report.order.iter().map(|i| sketch.lines[*i]).collect(),
                    ..sketch.clone()
                };
                let nets: Vec<_> = report.order.iter().map(|i| nets[*i]).collect();
                self.lanes(&sorted, &nets)
            };
            let beside = |lane: &Lane| -> Vec<Line> {
                let own = |(slot, line): &Line| (*slot, lane.beside(line, &self.grid));
                trunk.iter().map(own).collect()
            };
            let mut lines: Vec<_> = lanes.places.iter().map(beside).collect();
            for change in 1..trunk.len() {
                self.set_vias(&trunk, change, &lanes, &mut lines);
            }
            for (place, line) in report.order.iter().enumerate() {
                let net = nets[*line];
                let others = lines.iter().enumerate().filter(|(i, _)| *i != place);
                let others = others.map(|(i, lines)| {
                    let other = nets[report.order[i]];
                    let gap = self.clearance_of(net).max(self.clearance_of(other));
                    let widths = self.width_of(net).to_nm() + self.width_of(other).to_nm();
                    // Its own lane is at least this far away.
                    (&lines[..], (widths / 2 + gap.to_nm() - FINE) as f64)
                });
                let mut area = self.line_area(sketch);
                area.follow(&lines[place], others);
                self.areas.insert(net, area);
            }
            let named = |(layer, line): &(usize, Vec<P>)| {
                let layer = self.problem.copper_layers[self.routing[*layer]];
                (
                    layer,
                    line.iter().map(|p| p.to_point()).collect::<Vec<Point>>(),
                )
            };
            report.trunk = trunk.iter().map(named).collect();
            return report;
        }
        for net in nets {
            self.areas.insert(net, self.line_area(sketch));
        }
        report
    }

    /// Leads the lines to a row of vias where the trunk goes over to its
    /// piece `next`, and back together if it goes straight on there. If a
    /// piece is too short for that, the search finds places for the vias.
    fn set_vias(&self, trunk: &[Line], next: usize, lanes: &Lanes, lines: &mut [Vec<Line>]) {
        let [before, after] = [&trunk[next - 1].1, &trunk[next].1];
        let straight = (self.rules.via_radius / self.grid.pitch as f64).ceil() as i64;
        let pitch = self.grid.pitch;
        let pairs = lanes.places.iter().zip(&lanes.vias);
        let ends = pairs.map(|(lane, via)| via.end_of(before, *lane, &self.grid));
        let Some(ends) = ends.collect::<Option<Vec<_>>>() else {
            return;
        };
        // All of them or none, single ones would stand in the way.
        let mut lead = |piece: usize, sign: i64| {
            let mut led = Vec::with_capacity(lines.len());
            for (line, (via, left)) in lines.iter().zip(&ends) {
                let mut own = line[piece].1.clone();
                if sign < 0 {
                    own.reverse();
                }
                if !turn_out(&mut own, *via, sign * left, straight, pitch) {
                    return false;
                }
                if sign < 0 {
                    own.reverse();
                }
                led.push(own);
            }
            for (line, own) in lines.iter_mut().zip(led) {
                line[piece].1 = own;
            }
            true
        };
        let ahead: Vec<_> = after.iter().take(2).rev().copied().collect();
        let back = last_direction(&ahead).map(|(dx, dy)| (-dx, -dy));
        if lead(next - 1, 1) && back == last_direction(before) {
            lead(next, -1);
        }
    }

    /// Places the lines beside each other, the first one on the left.
    fn lanes(&self, sketch: &Sketch, nets: &[u32]) -> Lanes {
        let half = |net: &u32| self.width_of(*net).to_nm() / 2;
        let step = |pair: &[u32]| {
            let gap = self
                .clearance_of(pair[0])
                .max(self.clearance_of(pair[1]))
                .max(sketch.gap.unwrap_or_default());
            half(&pair[0]) + gap.to_nm() + half(&pair[1])
        };
        let steps: Vec<_> = nets.windows(2).map(step).collect();
        let edges = [half(&nets[0]), half(&nets[nets.len() - 1])];
        let (places, half) = side_by_side(&steps, edges, self.grid.pitch);
        let clearance = nets.iter().map(|net| self.clearance_of(*net)).max();
        let clearance = clearance.unwrap_or_default();
        // The map of the vias blocks those at the exact distance.
        let radius = self.rules.via_radius.ceil() as i64;
        let apart = 2 * radius + clearance.to_nm() + 4;
        let rows: Vec<_> = steps.iter().map(|step| apart.max(*step)).collect();
        let (vias, change) =
            side_by_side(&rows, edges.map(|edge| edge.max(radius)), self.grid.pitch);
        Lanes {
            places,
            vias,
            width: edges.iter().chain(&steps).sum(),
            half,
            change: change.max(half),
            clearance,
        }
    }

    /// The order of the lines from left to right along the trunk, and the
    /// lines which have to cross because their pads disagree.
    fn order(
        &self,
        sketch: &Sketch,
        trunk: &[Line],
        starts: &[P],
        ends: &[P],
    ) -> (Vec<usize>, Vec<[usize; 2]>) {
        let direction = |line: &[P], last: bool| {
            let pair = if last {
                [line[line.len() - 2], line[line.len() - 1]]
            } else {
                [line[0], line[1]]
            };
            (pair[1].x - pair[0].x, pair[1].y - pair[0].y)
        };
        let long = |(_, line): &&(usize, Vec<P>)| line.len() > 1;
        let given: Vec<_> = (0..sketch.lines.len()).collect();
        let (Some((_, first)), Some((_, last))) =
            (trunk.iter().find(long), trunk.iter().rev().find(long))
        else {
            return (given, Vec::new());
        };
        let sides = |direction, pads: &[P]| -> Vec<f64> {
            let middle = center(pads);
            pads.iter()
                .map(|pad| side(direction, middle, *pad))
                .collect()
        };
        let at = [
            sides(direction(first, false), starts),
            sides(direction(last, true), ends),
        ];
        let spread = |sides: &[f64]| {
            let highest = sides.iter().copied().fold(f64::MIN, f64::max);
            highest - sides.iter().copied().fold(f64::MAX, f64::min)
        };
        let mut order = given;
        if !sketch.keep_order {
            // The end with the wider row of pads decides. In the other one
            // there is less difference to make up for.
            let wide = usize::from(spread(&at[1]) > spread(&at[0]));
            order.sort_by(|a, b| at[wide][*b].total_cmp(&at[wide][*a]));
        }
        let mut crossed = Vec::new();
        for (i, a) in order.iter().enumerate() {
            for b in &order[i + 1..] {
                // Pads one behind the other do not tell an order.
                let wrong = |sides: &[f64]| sides[*b] - sides[*a] > nm(Length::new(FINE));
                if at.iter().any(|sides| wrong(sides)) {
                    crossed.push([*a, *b]);
                }
            }
        }
        (order, crossed)
    }

    /// Maps for a path with this section inside a corridor: the nodes of the
    /// layers and the places for a change between them.
    fn passage_maps(&mut self, passage: &Passage<'_>, section: Section) -> [Vec<u32>; 2] {
        let cells = self.grid.cells();
        let clearance = passage.clearance;
        let merged = |fixed: &[u32], routes: &[u32]| -> Vec<u32> {
            let used = fixed.iter().zip(routes);
            used.map(|(fixed, route)| {
                let free = usable(*fixed, passage.owner) && usable(*route, passage.owner);
                if free { FREE } else { BLOCKED }
            })
            .collect()
        };
        self.ensure_via_map(clearance);
        let via = &self.via_maps[&clearance];
        let mut change = merged(&via.fixed, &via.routes);
        if section.change > section.half {
            self.ensure_trace_map(section.change, clearance);
            let map = &self.trace_maps[&(section.change, clearance)];
            for (node, wide) in merged(&map.fixed, &map.routes).into_iter().enumerate() {
                if wide == BLOCKED {
                    change[node % cells] = BLOCKED;
                }
            }
        }
        self.ensure_trace_map(section.half, clearance);
        let map = &self.trace_maps[&(section.half, clearance)];
        let mut nodes = merged(&map.fixed, &map.routes);
        passage.area.confine(&mut nodes);
        [nodes, change]
    }

    /// Free nodes around an end. Their distance costs twice a way of this
    /// length, so that the lines come together soon.
    fn around(&self, nodes: &[u32], ends: &[End], reach: f64) -> Vec<(u32, u32)> {
        let cells = self.grid.cells();
        let pitch = self.grid.pitch as f64;
        let near = |(node, state): (usize, &u32)| {
            if *state != FREE {
                return None;
            }
            let p = self.grid.point(node % cells);
            let on_layer = ends.iter().filter(|e| e.slots & (1 << (node / cells)) != 0);
            let distance = on_layer
                .map(|end| diagonal((p.x - end.at.x) as f64, (p.y - end.at.y) as f64))
                .fold(f64::INFINITY, f64::min);
            let cost = (2. * distance / pitch * f64::from(STEP)).round() as u32;
            (distance <= reach).then_some((node as u32, cost))
        };
        nodes.iter().enumerate().filter_map(near).collect()
    }

    /// The cheapest path with a wide section, as straight pieces.
    fn trunk(
        &mut self,
        passage: &Passage<'_>,
        section: Section,
        stop: &dyn Fn() -> bool,
    ) -> Option<Vec<Line>> {
        let [nodes, change] = self.passage_maps(passage, section);
        let ends = passage.ends.each_ref();
        let [sources, targets] = ends.map(|end| self.around(&nodes, end, passage.reach));
        let targets: HashMap<u32, u32> = targets.into_iter().collect();
        if sources.is_empty() || targets.is_empty() {
            return None;
        }
        let none = vec![FREE; nodes.len()];
        let layers = self.routing.len();
        let query = Query {
            exposure: None,
            reference: None,
            pours: self.pours.as_ref().map(super::pours::Pours::cost_for_all),
            lane: None,
            guide: None,
            edges: None,
            grid: &self.grid,
            layers,
            via_layers: if layers > 1 { (1 << layers) - 1 } else { 0 },
            trace_fixed: &nodes,
            trace_routes: &none,
            via_fixed: &change,
            via_routes: &none[..self.grid.cells()],
            region: None,
            owner: NOBODY,
            via_cost: self.via_cost,
            bend_cost: self.bend_cost,
            factors: &self.factors,
            soft: false,
            congestion: None,
            sources: &sources,
            targets: &targets,
        };
        let found = self.search.cheapest(&query, stop).ok()?;
        let cells = self.grid.cells() as u32;
        let mut path: Vec<Line> = Vec::new();
        for node in found.nodes {
            let layer = (node / cells) as usize;
            let p = self.grid.point((node % cells) as usize);
            match path.last_mut() {
                Some((own, line)) if *own == layer => line.push(p),
                _ => path.push((layer, vec![p])),
            }
        }
        for (_, line) in &mut path {
            merge_collinear(line);
        }
        Some(path)
    }

    /// The shortest way from one end to the other over the nodes which are
    /// `open`. Among these it crosses as few blocked ones as possible.
    fn flood(
        &self,
        passage: &Passage<'_>,
        open: &[u32],
        [nodes, change]: &[Vec<u32>; 2],
    ) -> Option<Vec<usize>> {
        let cells = self.grid.cells();
        let (nx, ny) = (self.grid.nx as i64, self.grid.ny as i64);
        let ends = passage.ends.each_ref();
        let [starts, targets] = ends.map(|end| self.around(open, end, passage.reach));
        let targets: BTreeSet<_> = targets.into_iter().map(|(node, _)| node).collect();
        let mut from = vec![usize::MAX; nodes.len()];
        let mut queue = VecDeque::new();
        // Blocked nodes wait until all others are done.
        let mut later: VecDeque<_> = starts
            .into_iter()
            .map(|(node, _)| (node as usize, node as usize))
            .collect();
        loop {
            let Some(node) = queue.pop_front() else {
                let (node, before) = later.pop_front()?;
                if from[node] == usize::MAX {
                    from[node] = before;
                    queue.push_back(node);
                }
                continue;
            };
            if targets.contains(&(node as u32)) {
                let mut path = vec![node];
                let mut at = node;
                while from[at] != at {
                    at = from[at];
                    path.push(at);
                }
                path.reverse();
                return Some(path);
            }
            let (layer, cell) = (node / cells, node % cells);
            let (x, y) = (cell as i64 % nx, cell as i64 / nx);
            let beside = (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (x + dx, y + dy)));
            let beside = beside
                .filter(|(x, y)| (0..nx).contains(x) && (0..ny).contains(y))
                .map(|(x, y)| layer * cells + (y * nx + x) as usize);
            let other = (0..nodes.len() / cells)
                .filter(|_| change[cell] == FREE)
                .map(|layer| layer * cells + cell);
            for next in beside.chain(other) {
                if open[next] != FREE || from[next] != usize::MAX {
                    continue;
                }
                if nodes[next] == FREE {
                    from[next] = node;
                    queue.push_back(next);
                } else {
                    later.push_back((next, node));
                }
            }
        }
    }

    /// What closes a corridor even for the thinnest trace.
    fn walls(
        &self,
        passage: &Passage<'_>,
        needed: Section,
        maps: &[Vec<u32>; 2],
    ) -> Option<Shortage> {
        const SHOWN: usize = 4;
        let cells = self.grid.cells();
        let mut open = vec![FREE; maps[0].len()];
        passage.area.confine(&mut open);
        let way = self.flood(passage, &open, maps)?;
        let mut walls = Vec::<Wall>::new();
        let pieces = way.chunk_by(|a, b| maps[0][*a] == maps[0][*b] && a / cells == b / cells);
        for piece in pieces.filter(|piece| maps[0][piece[0]] != FREE) {
            let node = piece[piece.len() / 2];
            let (at, slot) = (self.grid.point(node % cells), node / cells);
            let layer = self.problem.copper_layers[self.routing[slot]];
            let object = self.neighbors(at, slot, passage).first().copied()?;
            if walls.len() < SHOWN && walls.iter().all(|wall| wall.object != object) {
                walls.push(Wall {
                    at: at.to_point(),
                    layer,
                    object,
                });
            }
        }
        let first = walls.first()?;
        Some(Shortage {
            needed: Length::new(2 * needed.half),
            available: Length::ZERO,
            layer: first.layer,
            at: first.at,
            neighbors: Vec::new(),
            walls,
        })
    }

    /// The narrowest place for a passage which is too wide for its way, or
    /// what closes the way. `None` if it would fit, or if the corridor does
    /// not lead from one end to the other.
    fn shortage(
        &mut self,
        passage: &Passage<'_>,
        needed: Section,
        stop: &dyn Fn() -> bool,
    ) -> Option<Shortage> {
        let of = |half: i64| Section {
            half,
            change: needed.change * half / needed.half.max(1),
        };
        let mut way = None;
        let (mut fits, mut fails) = (0, needed.half);
        let maps = self.passage_maps(passage, of(needed.half));
        if self.flood(passage, &maps[0], &maps).is_some() {
            return None;
        }
        while fails - fits > FINE / 2 || way.is_none() {
            if stop() {
                return None;
            }
            // The narrowest section comes first, it tells whether there is a
            // way at all.
            let half = if way.is_none() {
                1
            } else {
                fits.midpoint(fails)
            };
            let maps = self.passage_maps(passage, of(half));
            match self.flood(passage, &maps[0], &maps) {
                Some(path) => {
                    way = Some(path);
                    fits = half;
                }
                None if way.is_none() => return self.walls(passage, needed, &maps),
                None => fails = half,
            }
        }
        let cells = self.grid.cells();
        let [tight, _] = self.passage_maps(passage, of(fails));
        let way = way?;
        // The first piece of the way which a wider section cannot pass. If
        // only a change of the layer is too tight, it is at that change.
        let blocked = |node: &usize| tight[*node] == BLOCKED;
        let first = way.iter().position(blocked).or_else(|| {
            let changes = |pair: &[usize]| pair[0] / cells != pair[1] / cells;
            way.windows(2).position(changes)
        })?;
        let length = way[first..].iter().take_while(|node| blocked(node)).count();
        let node = way[first + length / 2];
        let at = self.grid.point(node % cells);
        let layer = node / cells;
        self.ensure_trace_map(of(fails).half, passage.clearance);
        let map = &self.trace_maps[&(of(fails).half, passage.clearance)];
        let neighbors =
            if usable(map.fixed[node], passage.owner) && usable(map.routes[node], passage.owner) {
                vec![FrontierBlocker::RegionBoundary]
            } else {
                self.neighbors(at, layer, passage)
            };
        Some(Shortage {
            needed: Length::new(2 * needed.half),
            available: Length::new(2 * fits),
            layer: self.problem.copper_layers[self.routing[layer]],
            at: at.to_point(),
            neighbors,
            walls: Vec::new(),
        })
    }

    /// The nearest copper at a point, and the nearest on its other side.
    fn neighbors(&self, at: P, layer: usize, passage: &Passage<'_>) -> Vec<FrontierBlocker> {
        let bit = self.layer_bits[layer];
        let clearance = nm(passage.clearance);
        let room = |item: &crate::items::Item, p: P| {
            let keep = item.trace_keep(clearance)?;
            Some(item.core.distance_to_segment(p, p) - keep)
        };
        let mut near: Vec<_> = self
            .items
            .indexed()
            .filter(|(_, item)| item.layers & bit != 0 && owner_of(item.net) != passage.owner)
            .filter_map(|(index, item)| Some((room(item, at)?, index, item)))
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let away = |item: &crate::items::Item| {
            let step = self.grid.pitch;
            let slope = |a: P, b: P| {
                item.core.distance_to_segment(a, a) - item.core.distance_to_segment(b, b)
            };
            (
                slope(P::new(at.x + step, at.y), P::new(at.x - step, at.y)),
                slope(P::new(at.x, at.y + step), P::new(at.x, at.y - step)),
            )
        };
        let Some((_, _, first)) = near.first() else {
            return Vec::new();
        };
        let (x, y) = away(first);
        let opposite = near.iter().skip(1).find(|(_, _, item)| {
            let (u, v) = away(item);
            x * u + y * v < 0.
        });
        let name = |(_, index, item): &(f64, usize, &crate::items::Item)| match item.route {
            Some(id) => {
                let route = self.routes[id].as_ref()?;
                Some(FrontierBlocker::Generated {
                    request: self.wires[route.wire].request,
                    net: self.nets[route.net as usize],
                })
            }
            None => Some(FrontierBlocker::Existing(self.blocker(*index))),
        };
        near.first()
            .into_iter()
            .chain(opposite)
            .filter_map(name)
            .collect()
    }

    /// Names the narrowest place for each line of a sketch which stays open.
    pub(super) fn explain_sketches(&mut self, stop: &dyn Fn() -> bool) {
        let problem = self.problem;
        if std::mem::replace(&mut self.exact_edges, false) {
            self.trace_maps.clear();
        }
        let mut reports = std::mem::take(&mut self.sketch_reports);
        for (sketch, report) in problem.sketches.iter().zip(&mut reports) {
            for (i, line) in sketch.lines.iter().enumerate() {
                let own = |wire: &super::Wire| {
                    let ends = [TerminalId(wire.a), TerminalId(wire.b)];
                    ends == *line || [ends[1], ends[0]] == *line
                };
                let open = self.wires.iter().position(own);
                let Some(net) = self.net_of(line[0]) else {
                    continue;
                };
                if open.is_none_or(|wire| self.is_connected(wire)) || stop() {
                    continue;
                }
                let area = self.line_area(sketch);
                // From all copper which is joined to an end already.
                let joined = self.components();
                let end = |end: TerminalId| {
                    let own = problem.terminals.iter().zip(&joined);
                    let own = own.filter(|(_, part)| **part == joined[end.0]);
                    own.map(|(terminal, _)| End {
                        at: terminal.position.into(),
                        slots: self.slots(&terminal.layers),
                    })
                    .collect()
                };
                let passage = Passage {
                    area: &area,
                    ends: line.map(end),
                    reach: LAUNCH,
                    clearance: self.clearance_of(net),
                    owner: owner_of(net),
                };
                let half = self.width_of(net).to_nm() / 2;
                let section = Section { half, change: 0 };
                let shortage = self.shortage(&passage, section, stop);
                report.open.push((i, shortage));
            }
        }
        self.sketch_reports = reports;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_are_seen_along_the_direction() {
        let at = P::new(0, 0);
        assert_eq!(side((10, 0), at, P::new(5, 3)), 3.);
        assert_eq!(side((0, 10), at, P::new(5, 3)), -5.);
    }
}
