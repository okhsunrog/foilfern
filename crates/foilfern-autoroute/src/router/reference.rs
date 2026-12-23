//! Soft search costs for a signal crossing a void in its reference
//! copper, or a later route cutting through that signal's return area.
//! The editor measures actual connected pours again after board refill.

use super::{Core, Grid, P, Run};
use crate::grid::FREE;
use crate::search::STEP;
use crate::{Connection, NetId, RoutingProblem};
use std::collections::BTreeSet;

struct Plane {
    /// Covered cells before any new routes. Cut-ins represent actual voids.
    support: Vec<bool>,
    /// Projected cuts from copper added to this plane's layer.
    cuts: Vec<u32>,
    /// Backing needed by already routed signals on either adjacent layer.
    protected: Vec<u32>,
    fixed: Vec<bool>,
    clearance: i64,
}

pub(crate) struct Guide {
    reference: NetId,
    signals: BTreeSet<NetId>,
    planes: Vec<Plane>,
    /// Index or indexes in planes for each permitted routing layer.
    adjacent: Vec<Vec<usize>>,
    /// The reference plane, if any, on each routing layer.
    same: Vec<Option<usize>>,
    /// Holes and annuli cut the stack even on unselected internal layers.
    via_cuts: Vec<u32>,
    via_protected: Vec<u32>,
    via_fixed: Vec<bool>,
    original_contacts: Vec<u32>,
    contacts: Vec<u32>,
    via_radius: f64,
    signal_radius: f64,
    /// Half of the widest trace which can cut below a signal.
    cutter_radius: f64,
    reach: i64,
    via_cost: u32,
    /// Extra cost of one grid step over an opening or below a signal.
    void_cost: u32,
    grid: Grid,
}

#[derive(Clone, Copy)]
pub(crate) struct Cost<'a> {
    guide: &'a Guide,
    signal: bool,
}

/// A center sample alone misses diagonals grazing the edge of a slot.
/// Distance to the nearest unsupported cell in grid steps, in two scans.
/// Use the widest selected signal for this shared, conservative search hint.
/// Final clipping uses each individual segment's actual width.
fn support_mask(cells: &mut [u32], columns: usize, margin: u32) -> Vec<bool> {
    for cell in &mut *cells {
        if *cell != FREE {
            *cell = u32::MAX;
        }
    }
    for i in 0..cells.len() {
        let left = !i.is_multiple_of(columns);
        if left {
            cells[i] = cells[i].min(cells[i - 1].saturating_add(1));
        }
        if i >= columns {
            let from = i - columns - usize::from(left);
            let to = i - columns + usize::from(!(i + 1).is_multiple_of(columns));
            for j in from..=to {
                cells[i] = cells[i].min(cells[j].saturating_add(1));
            }
        }
    }
    for i in (0..cells.len()).rev() {
        let right = !(i + 1).is_multiple_of(columns);
        if right {
            cells[i] = cells[i].min(cells[i + 1].saturating_add(1));
        }
        if i + columns < cells.len() {
            let from = i + columns - usize::from(!i.is_multiple_of(columns));
            let to = i + columns + usize::from(right);
            for j in from..=to {
                cells[i] = cells[i].min(cells[j].saturating_add(1));
            }
        }
    }
    cells.iter().map(|&distance| distance > margin).collect()
}

impl Guide {
    pub(super) fn new(problem: &RoutingProblem, grid: Grid, routing: &[usize]) -> Option<Self> {
        let target = problem.return_path.as_ref()?;
        let cells = grid.cells();
        let mut planes = Vec::new();
        let mut adjacent = vec![Vec::new(); routing.len()];
        let mut same = vec![None; routing.len()];
        let mut mask = vec![FREE; cells];
        let via_radius = problem.rules.via_diameter.to_nm() as f64 / 2.;
        let signal_radius = target
            .signal_nets
            .iter()
            .map(|n| problem.rules.trace_width_of(n).to_nm())
            .max()
            .unwrap_or_default() as f64
            / 2.;
        let cutter_radius = problem
            .connections
            .iter()
            .filter_map(|c| match c {
                Connection::Terminals(from, _) => problem.terminals.get(from.0).map(|t| t.net),
                Connection::Net(net) => Some(*net),
            })
            .filter(|n| *n != target.reference_net && !target.signal_nets.contains(n))
            .map(|n| problem.rules.trace_width_of(&n).to_nm())
            .max()
            .unwrap_or_default() as f64
            / 2.;
        let margin_cells = (signal_radius / grid.pitch as f64).ceil() as u32;
        let mut via_fixed = vec![FREE; cells];
        let fixed: Vec<_> = problem
            .obstacles
            .iter()
            .filter_map(|o| {
                let crate::Shape::Segment { start, end, width } = o.shape else {
                    return None;
                };
                let net = o.net?;
                target.signal_nets.contains(&net).then(|| {
                    (
                        &o.layers,
                        Core::Segment(start.into(), end.into()),
                        width.to_nm() as f64 / 2.,
                        problem.rules.clearance_of(&net).to_nm(),
                    )
                })
            })
            .collect();
        for (&layer, plane) in &target.planes {
            let Some(index) = problem.copper_layers.iter().position(|&l| l == layer) else {
                continue;
            };
            if routing.iter().all(|i| i.abs_diff(index) > 1) {
                continue;
            }
            for (slot, &i) in routing.iter().enumerate() {
                if i == index {
                    same[slot] = Some(planes.len());
                }
                if i.abs_diff(index) == 1 {
                    adjacent[slot].push(planes.len());
                }
            }
            mask.fill(FREE);
            for path in &plane.fragments {
                if path.len() < 3 {
                    continue;
                }
                let core = Core::Polygon(path.iter().copied().map(P::from).collect());
                grid.rasterize(&mut mask, &core, 0., 1);
            }
            let support = support_mask(&mut mask, grid.nx, margin_cells);
            mask.fill(FREE);
            // A later search may only be allowed to edit the aggressor.
            // Retain the projection of fixed signal traces during rollback.
            for (scope, segment, h, clearance) in &fixed {
                let adjacent = problem.copper_layers.iter().enumerate().any(|(i, l)| {
                    index.abs_diff(i) == 1
                        && match scope {
                            crate::LayerScope::All => true,
                            crate::LayerScope::Only(layers) => layers.contains(l),
                        }
                });
                if adjacent {
                    let margin = h + plane.clearance.to_nm().max(*clearance) as f64;
                    grid.rasterize(&mut mask, segment, margin + cutter_radius, 1);
                    grid.rasterize(&mut via_fixed, segment, margin + via_radius, 1);
                }
            }
            planes.push(Plane {
                support,
                fixed: mask.iter().map(|&value| value != FREE).collect(),
                cuts: vec![FREE; cells],
                protected: vec![FREE; cells],
                clearance: plane.clearance.to_nm().max(0),
            });
        }
        if planes.is_empty() {
            return None;
        }
        mask.fill(FREE);
        let reach = target.contact_radius.to_nm();
        for point in &target.contacts {
            grid.rasterize(&mut mask, &Core::Point((*point).into()), reach as f64, 1);
        }
        let via_cost = (reach as f64 / grid.pitch as f64 * f64::from(STEP)).round() as u32;
        Some(Self {
            reference: target.reference_net,
            signals: target.signal_nets.clone(),
            planes,
            adjacent,
            same,
            via_cuts: vec![FREE; cells],
            via_protected: vec![FREE; cells],
            via_fixed: via_fixed.into_iter().map(|v| v != FREE).collect(),
            original_contacts: mask.clone(),
            contacts: mask,
            via_radius,
            signal_radius,
            cutter_radius,
            reach,
            via_cost,
            void_cost: target.weight.saturating_mul(STEP),
            grid,
        })
    }

    pub(super) fn reset(&mut self) {
        for plane in &mut self.planes {
            plane.cuts.fill(FREE);
            plane.protected.fill(FREE);
        }
        self.via_cuts.fill(FREE);
        self.via_protected.fill(FREE);
        self.contacts.copy_from_slice(&self.original_contacts);
    }

    pub(super) fn add(&mut self, net: NetId, runs: &[Run], vias: &[P], clearance: i64) {
        if net == self.reference {
            for &p in vias {
                self.grid
                    .rasterize(&mut self.contacts, &Core::Point(p), self.reach as f64, 1);
            }
            return;
        }
        let signal = self.signals.contains(&net);
        for run in runs {
            let h = run.width.to_nm() as f64 / 2.;
            for points in run.points.windows(2) {
                let shape = Core::Segment(points[0], points[1]);
                if let Some(id) = self.same[run.layer] {
                    let plane = &mut self.planes[id];
                    self.grid.rasterize(
                        &mut plane.cuts,
                        &shape,
                        h + plane.clearance.max(clearance) as f64 + self.signal_radius,
                        1,
                    );
                }
                if signal {
                    for &id in &self.adjacent[run.layer] {
                        let plane = &mut self.planes[id];
                        let margin = plane.clearance.max(clearance) as f64;
                        self.grid.rasterize(
                            &mut plane.protected,
                            &shape,
                            h + margin + self.cutter_radius,
                            1,
                        );
                        self.grid.rasterize(
                            &mut self.via_protected,
                            &shape,
                            h + margin + self.via_radius,
                            1,
                        );
                    }
                }
            }
        }
        for &p in vias {
            self.grid.rasterize(
                &mut self.via_cuts,
                &Core::Point(p),
                self.via_radius + clearance as f64 + self.signal_radius,
                1,
            );
        }
    }

    pub(super) fn cost(&self, net: NetId) -> Option<Cost<'_>> {
        (net != self.reference).then_some(Cost {
            guide: self,
            signal: self.signals.contains(&net),
        })
    }
}

impl Cost<'_> {
    pub(super) fn selected(self) -> bool {
        self.signal
    }

    pub(super) fn trace_nm(self, layer: usize, points: &[P]) -> i64 {
        if !self.signal && self.guide.same[layer].is_none() {
            return 0;
        }
        let units = points
            .windows(2)
            .map(|p| self.segment(layer, p[0], p[1]))
            .fold(0u64, u64::saturating_add);
        (i128::from(units) * i128::from(self.guide.grid.pitch) / i128::from(STEP))
            .min(i128::from(i64::MAX)) as i64
    }

    pub(super) fn transition_nm(self, from: usize, to: usize, at: P) -> i64 {
        let pitch = self.guide.grid.pitch;
        let snap = |v: i64| {
            v.saturating_add(pitch / 2)
                .div_euclid(pitch)
                .saturating_mul(pitch)
        };
        self.guide
            .grid
            .cell_at(P::new(snap(at.x), snap(at.y)))
            .map_or(0, |cell| {
                i64::from(self.transition(from, to, cell)).saturating_mul(pitch) / i64::from(STEP)
            })
    }

    pub(crate) fn trace(self, layer: usize, cell: usize) -> u32 {
        let g = self.guide;
        let crosses = g.same[layer]
            .is_some_and(|id| g.planes[id].protected[cell] != FREE || g.planes[id].fixed[cell]);
        let over_void = self.signal
            && (g.via_cuts[cell] != FREE
                || !g.adjacent[layer]
                    .iter()
                    .any(|&id| g.planes[id].support[cell] && g.planes[id].cuts[cell] == FREE));
        if crosses || over_void { g.void_cost } else { 0 }
    }

    pub(crate) fn transition(self, source: usize, dest: usize, cell: usize) -> u32 {
        let g = self.guide;
        if g.via_protected[cell] != FREE || g.via_fixed[cell] {
            return g.via_cost.saturating_mul(2);
        }
        if self.signal
            && g.contacts[cell] == FREE
            && !g.adjacent[source]
                .iter()
                .any(|id| g.adjacent[dest].contains(id))
        {
            return g.via_cost;
        }
        0
    }

    /// The grid hint is also used for off-grid shortcuts and analytic
    /// pair paths. Do not lose the benefit of a detour during cleanup.
    pub(super) fn segment(self, layer: usize, a: P, b: P) -> u64 {
        let g = self.guide;
        if !self.signal && g.same[layer].is_none() {
            return 0;
        }
        let step = g.grid.pitch;
        let count =
            a.x.abs_diff(b.x)
                .max(a.y.abs_diff(b.y))
                .div_ceil(step as u64)
                .clamp(1, 8192) as i64;
        let mut score = 0u64;
        for i in 1..=count {
            let at = |s: i64, e: i64| {
                let v = s as i128 + (e as i128 - s as i128) * i as i128 / count as i128;
                ((v as i64).saturating_add(step / 2))
                    .div_euclid(step)
                    .saturating_mul(step)
            };
            let p = P::new(at(a.x, b.x), at(a.y, b.y));
            if let Some(cell) = g.grid.cell_at(p) {
                score += u64::from(self.trace(layer, cell));
            }
        }
        // By length like the grid search. A diagonal has fewer cells.
        let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
        let length = (dx * dx + dy * dy).sqrt();
        (score as f64 * length / (count * step) as f64).round() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LayerScope, ReferencePlane, ReturnPath, RoutingRules, Shape, Terminal, route};
    use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};

    fn pt(x: i64, y: i64) -> Point {
        Point::from_nm(x * 1_000_000, y * 1_000_000)
    }

    #[test]
    fn edges_of_a_reference_void_have_a_width_margin_without_row_wrap() {
        for columns in 1..=7 {
            let count = columns * 5;
            for hole in 0..count {
                for radius in 1..=3u32 {
                    let mut fill = vec![1; count];
                    fill[hole] = FREE;
                    let mask = support_mask(&mut fill, columns, radius);
                    for (i, &covered) in mask.iter().enumerate() {
                        assert_eq!(
                            covered,
                            (i / columns)
                                .abs_diff(hole / columns)
                                .max((i % columns).abs_diff(hole % columns))
                                > radius as usize
                        );
                    }
                }
            }
        }
    }

    fn example() -> (RoutingProblem, NetId) {
        let net = Uuid::new_random();
        let top = Layer::TOP_COPPER;
        let bottom = Layer::BOT_COPPER;
        let mut p = RoutingProblem::new(
            vec![vec![pt(0, 0), pt(20, 0), pt(20, 18), pt(0, 18)]],
            vec![top, bottom],
            RoutingRules {
                allowed_layers: Some(vec![top]),
                ..Default::default()
            },
        );
        let [a, b] = [pt(2, 8), pt(18, 8)].map(|position| {
            p.add_terminal(Terminal {
                position,
                net,
                layers: LayerScope::single(top),
                shape: Shape::Circle {
                    center: position,
                    diameter: p.rules.trace_width,
                },
                clearance: None,
            })
        });
        p.connect(a, b);
        p.return_path = Some(ReturnPath {
            reference_net: Uuid::new_random(),
            signal_nets: [net].into(),
            planes: [(
                bottom,
                ReferencePlane {
                    clearance: Length::new(200_000),
                    fragments: vec![vec![
                        pt(0, 0),
                        pt(8, 0),
                        pt(8, 11),
                        pt(12, 11),
                        pt(12, 0),
                        pt(20, 0),
                        pt(20, 18),
                        pt(0, 18),
                    ]],
                },
            )]
            .into(),
            contacts: vec![pt(4, 4)],
            contact_radius: PositiveLength::new(Length::new(1_500_000)).unwrap(),
            weight: ReturnPath::DEFAULT_WEIGHT,
        });
        (p, net)
    }

    #[test]
    fn a_signal_avoids_a_void_even_if_the_reference_layer_cannot_carry_tracks() {
        let (p, _) = example();
        let mut ordinary = p.clone();
        ordinary.return_path = None;
        let unguided = route(&ordinary).unwrap();
        assert_eq!(unguided.segments().count(), 1);
        let r = route(&p).unwrap();
        assert!(r.is_complete());
        assert_eq!(r.vias().count(), 0);
        assert!(r.segments().all(|s| s.layer == Layer::TOP_COPPER));
        assert!(r.segments().any(|s| s.end.y >= pt(0, 11).y), "{r:?}");
        let mut blank = p;
        blank
            .return_path
            .as_mut()
            .unwrap()
            .planes
            .get_mut(&Layer::BOT_COPPER)
            .unwrap()
            .fragments
            .clear();
        // A missing plane changes cost, never routability.
        assert!(route(&blank).unwrap().is_complete());
    }

    #[test]
    fn a_pair_keeps_both_tracks_together_around_a_reference_slot() {
        let (mut p, signal) = example();
        let other = Uuid::new_random();
        let top = Layer::TOP_COPPER;
        let [a, b] = [pt(2, 9), pt(18, 9)].map(|position| {
            p.add_terminal(Terminal {
                position,
                net: other,
                layers: LayerScope::single(top),
                clearance: None,
                shape: Shape::Circle {
                    center: position,
                    diameter: p.rules.trace_width,
                },
            })
        });
        p.pad_terminals.extend((0..4).map(crate::TerminalId));
        p.connect(a, b);
        p.pair_preferences.push(crate::PairPreference {
            nets: [signal, other],
            gap: PositiveLength::new(Length::new(250_000)).unwrap(),
        });
        p.return_path.as_mut().unwrap().signal_nets.insert(other);
        let r = route(&p).unwrap();
        assert_eq!(r.paired.len(), 1);
        assert!(r.paired[0].detour, "{:?}", r.paired);
        assert!(r.is_complete());
        for track in &r.routes {
            assert!(
                track.segments.iter().any(|s| s.end.y >= pt(0, 11).y),
                "{:?}",
                track.segments
            );
        }
    }

    #[test]
    fn protected_fixed_signals_survive_a_route_map_rebuild() {
        let (mut p, signal) = example();
        let other = Uuid::new_random();
        p.add_obstacle(crate::Obstacle::copper(
            Shape::Segment {
                start: pt(3, 5),
                end: pt(7, 5),
                width: p.rules.trace_width,
            },
            LayerScope::single(Layer::TOP_COPPER),
            Some(signal),
        ));
        let grid = Grid::new(pt(0, 0).into(), pt(20, 18).into(), 100_000);
        // Only the ground layer is available for this other connection.
        let mut g = Guide::new(&p, grid, &[1]).unwrap();
        g.reset();
        let cost = g.cost(other).unwrap();
        assert!(cost.trace(0, grid.cell_at(pt(5, 5).into()).unwrap()) > 0);
        assert_eq!(cost.trace(0, grid.cell_at(pt(5, 8).into()).unwrap()), 0);
    }

    #[test]
    fn a_wide_trace_keeps_its_own_half_width_away_from_a_fixed_signal() {
        let (mut p, signal) = example();
        p.add_obstacle(crate::Obstacle::copper(
            Shape::Segment {
                start: pt(3, 5),
                end: pt(7, 5),
                width: p.rules.trace_width,
            },
            LayerScope::single(Layer::TOP_COPPER),
            Some(signal),
        ));
        p.return_path.as_mut().unwrap().weight = 7;
        let grid = Grid::new(pt(0, 0).into(), pt(20, 18).into(), 100_000);
        let power = Uuid::new_random();
        let at = |guide: &Guide, y: i64| {
            let point = Point::from_nm(5_000_000, y / grid.pitch * grid.pitch);
            let cell = grid.cell_at(point.into()).unwrap();
            guide.cost(power).unwrap().trace(0, cell)
        };
        // The pour starts 0.2 mm beside the trace.
        let edge = 5_000_000 + p.rules.trace_width.to_nm() / 2 + 200_000;
        let narrow = Guide::new(&p, grid, &[1]).unwrap();
        assert_eq!(at(&narrow, 5_000_000), 7 * STEP);
        assert_eq!(at(&narrow, edge + 300_000), 0);
        let ends = [pt(2, 15), pt(18, 15)].map(|position| {
            p.add_terminal(Terminal {
                position,
                net: power,
                layers: LayerScope::single(Layer::BOT_COPPER),
                shape: Shape::Circle {
                    center: position,
                    diameter: p.rules.trace_width,
                },
                clearance: None,
            })
        });
        p.connect(ends[0], ends[1]);
        p.rules
            .net_trace_widths
            .insert(power, PositiveLength::new(Length::new(1_000_000)).unwrap());
        let wide = Guide::new(&p, grid, &[1]).unwrap();
        assert_eq!(at(&wide, edge + 300_000), 7 * STEP);
        assert_eq!(at(&wide, edge + 700_000), 0);
    }

    #[test]
    fn a_route_crosses_below_a_signal_at_a_right_angle() {
        let (mut p, signal) = example();
        p.rules.allowed_layers = None;
        p.add_obstacle(crate::Obstacle::copper(
            Shape::Segment {
                start: pt(0, 9),
                end: pt(20, 9),
                width: p.rules.trace_width,
            },
            LayerScope::single(Layer::TOP_COPPER),
            Some(signal),
        ));
        p.connections.clear();
        let bottom = Layer::BOT_COPPER;
        let power = Uuid::new_random();
        // Straight across is as long as a diagonal and a straight piece.
        let ends = [pt(6, 7), pt(13, 11)].map(|position| {
            p.add_terminal(Terminal {
                position,
                net: power,
                layers: LayerScope::single(bottom),
                shape: Shape::Circle {
                    center: position,
                    diameter: p.rules.trace_width,
                },
                clearance: None,
            })
        });
        p.connect(ends[0], ends[1]);
        p.return_path.as_mut().unwrap().weight = 10;
        let r = route(&p).unwrap();
        assert!(r.is_complete());
        let y = pt(0, 9).y;
        let crossing: Vec<_> = r
            .segments()
            .filter(|s| (s.start.y < y) != (s.end.y < y))
            .collect();
        assert_eq!(crossing.len(), 1, "{r:?}");
        assert_eq!(crossing[0].start.x, crossing[0].end.x, "{r:?}");
    }

    #[test]
    fn reference_penalties_follow_new_copper_and_roll_back_with_it() {
        let (mut p, signal) = example();
        p.rules.allowed_layers = None;
        let gnd = p.return_path.as_ref().unwrap().reference_net;
        let other = Uuid::new_random();
        let grid = Grid::new(pt(0, 0).into(), pt(20, 18).into(), 100_000);
        let mut guide = Guide::new(&p, grid, &[0, 1]).unwrap();
        let idx = |x, y| grid.cell_at(pt(x, y).into()).unwrap();
        assert!(guide.cost(gnd).is_none());
        let cost = guide.cost(signal).unwrap();
        assert!(cost.trace(0, idx(10, 8)) > 0);
        assert_eq!(cost.trace(0, idx(4, 8)), 0);
        assert_eq!(cost.transition(0, 1, idx(4, 4)), 0);
        assert!(cost.transition(0, 1, idx(10, 12)) > 0);
        let line = |layer| Run {
            layer,
            width: p.rules.trace_width,
            points: vec![pt(4, 6).into(), pt(4, 10).into()],
        };
        guide.add(signal, &[line(0)], &[], 200_000);
        assert!(guide.cost(other).unwrap().trace(1, idx(4, 8)) > 0);
        assert!(guide.cost(other).unwrap().transition(0, 1, idx(4, 8)) > 0);
        guide.reset();
        assert_eq!(guide.cost(other).unwrap().trace(1, idx(4, 8)), 0);
        guide.add(other, &[line(1)], &[], 200_000);
        assert!(guide.cost(signal).unwrap().trace(0, idx(4, 8)) > 0);
        guide.reset();
        guide.add(gnd, &[], &[pt(10, 12).into()], 200_000);
        assert_eq!(guide.cost(signal).unwrap().transition(0, 1, idx(10, 12)), 0);
        guide.reset();
        assert!(guide.cost(signal).unwrap().transition(0, 1, idx(10, 12)) > 0);
    }
}
