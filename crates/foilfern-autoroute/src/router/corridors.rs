//! Where the routes of a sketch may run. New traces of a confined net stay
//! inside its corridor on the layers given there, and so it can only change
//! the layer where two legs of the corridor meet. A lane draws the net to its
//! place beside others.
//! Original routing code, no LibrePCB counterpart.

use super::{Core, Grid, P};
use crate::CorridorLeg;
use crate::grid::BLOCKED;
use crate::search::STEP;
use foilfern_core::types::{Layer, Point};

/// Cost of a step beside the own lane, and of one in the way of another.
const BESIDE: u16 = STEP as u16 * 3 / 2;
const IN_THE_WAY: u16 = STEP as u16 * 5;

/// A line on a routing layer.
pub(super) type Line = (usize, Vec<P>);

/// The corridor of a net on the routing grid.
pub(crate) struct Area {
    /// Whether a trace may run over a cell, layer after layer.
    inside: Vec<bool>,
    /// Additional cost of a step onto each node, if the net has a lane.
    costs: Option<Vec<u16>>,
    grid: Grid,
}

#[derive(Clone, Copy)]
pub(crate) struct LaneCosts<'a>(&'a [u16]);

impl LaneCosts<'_> {
    #[inline]
    pub(crate) fn cost(self, node: usize, step: u32) -> u32 {
        u32::from(self.0[node]) * step / STEP
    }
}

impl Area {
    /// `slot` finds the routing layer of a copper layer. `margin` narrows the
    /// corridor on both sides.
    pub(super) fn new(
        grid: Grid,
        layers: usize,
        legs: &[CorridorLeg],
        margin: f64,
        slot: impl Fn(Layer) -> Option<usize>,
    ) -> Self {
        let cells = grid.cells();
        let mut map = vec![0; layers * cells];
        for leg in legs {
            let reach = leg.reach.to_nm() as f64 - margin;
            if reach <= 0. {
                continue;
            }
            for slot in leg.layers.iter().filter_map(|layer| slot(*layer)) {
                let layer = &mut map[slot * cells..(slot + 1) * cells];
                for core in cores(&leg.path) {
                    grid.rasterize(layer, &core, reach, BLOCKED);
                }
            }
        }
        Self {
            inside: map.into_iter().map(|cell| cell == BLOCKED).collect(),
            costs: None,
            grid,
        }
    }

    /// Draws the net to its lane. The other lanes come with the distance
    /// from which on a trace of this net is in their way.
    pub(super) fn follow<'a>(
        &mut self,
        lane: &[Line],
        others: impl IntoIterator<Item = (&'a [Line], f64)>,
    ) {
        let cells = self.grid.cells();
        let mut costs = vec![BESIDE; self.inside.len()];
        let mut mark = |lines: &[Line], reach: f64, cost: u16| {
            for (slot, line) in lines {
                let mut marked = vec![0; cells];
                for core in segments(line) {
                    self.grid.rasterize(&mut marked, &core, reach, BLOCKED);
                }
                let layer = &mut costs[slot * cells..(slot + 1) * cells];
                for (own, _) in layer
                    .iter_mut()
                    .zip(&marked)
                    .filter(|(_, m)| **m == BLOCKED)
                {
                    *own = cost;
                }
            }
        };
        for (lines, reach) in others {
            mark(lines, reach, IN_THE_WAY);
        }
        // Only the nodes on the lane itself.
        mark(lane, 1., 0);
        self.costs = Some(costs);
    }

    /// Blocks everything outside in a map of the search.
    pub(super) fn confine(&self, map: &mut [u32]) {
        for (cell, inside) in map.iter_mut().zip(&self.inside) {
            if !inside {
                *cell = BLOCKED;
            }
        }
    }

    pub(super) fn costs(&self) -> Option<LaneCosts<'_>> {
        self.costs.as_deref().map(LaneCosts)
    }

    /// Whether a straight line may replace a path between its ends: it stays
    /// inside and is not farther from the lane.
    pub(super) fn allows_shortcut(&self, layer: usize, line: [P; 2], instead_of: &[P]) -> bool {
        let first = layer * self.grid.cells();
        let nodes = |a: P, b: P| {
            let pitch = self.grid.pitch;
            let steps = ((b.x - a.x).abs().max((b.y - a.y).abs()) / pitch).max(1);
            (0..=steps).filter_map(move |i| {
                let at = |a: i64, b: i64| {
                    let v = a + (b - a) * i / steps;
                    (v + pitch / 2).div_euclid(pitch) * pitch
                };
                let p = P::new(at(a.x, b.x), at(a.y, b.y));
                self.grid.cell_at(p).map(|cell| first + cell)
            })
        };
        let cost = |a: P, b: P| -> u64 {
            let costs = self.costs.as_deref();
            nodes(a, b)
                .map(|node| u64::from(costs.map_or(0, |costs| costs[node])))
                .sum()
        };
        nodes(line[0], line[1]).all(|node| self.inside[node])
            && (self.costs.is_none()
                || cost(line[0], line[1]) <= instead_of.windows(2).map(|p| cost(p[0], p[1])).sum())
    }
}

fn segments(line: &[P]) -> impl Iterator<Item = Core> + '_ {
    line.windows(2).map(|ends| Core::Segment(ends[0], ends[1]))
}

/// The lines of a leg, or its only point.
fn cores(path: &[Point]) -> Vec<Core> {
    let path: Vec<_> = path.iter().map(|p| P::from(*p)).collect();
    match path[..] {
        [] => Vec::new(),
        [only] => vec![Core::Point(only)],
        _ => segments(&path).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foilfern_core::types::Length;

    const TOP: Layer = Layer::TOP_COPPER;
    const BOTTOM: Layer = Layer::BOT_COPPER;

    fn at(x: i64, y: i64) -> Point {
        Point::new(Length::new(x), Length::new(y))
    }

    /// Goes right on the top and then up on the bottom, 2 cells wide.
    fn area(margin: f64) -> Area {
        let grid = Grid::new(P::new(0, 0), P::new(190, 190), 10);
        let leg = |layer, path| CorridorLeg {
            layers: vec![layer],
            path,
            reach: Length::new(20),
        };
        let legs = [
            leg(TOP, vec![at(20, 50), at(120, 50)]),
            leg(BOTTOM, vec![at(120, 50), at(120, 150)]),
        ];
        let slot = |layer| [TOP, BOTTOM].iter().position(|own| *own == layer);
        Area::new(grid, 2, &legs, margin, slot)
    }

    #[test]
    fn a_corridor_changes_the_layer_only_where_its_legs_meet() {
        let area = area(0.);
        let cells = area.grid.cells();
        let both = |cell: &usize| area.inside[*cell] && area.inside[cells + *cell];
        let meet: Vec<_> = (0..cells)
            .filter(both)
            .map(|c| area.grid.point(c))
            .collect();
        assert!(!meet.is_empty());
        let near = |p: &P| (p.x - 120).abs() <= 21 && (p.y - 50).abs() <= 21;
        assert!(meet.iter().all(near));
        let mut map = vec![0; 2 * cells];
        area.confine(&mut map);
        let free = |layer: usize, p: P| map[layer * cells + area.grid.cell_at(p).unwrap()] == 0;
        assert!(free(0, P::new(60, 70)) && !free(0, P::new(60, 80)));
        assert!(!free(1, P::new(60, 50)) && free(1, P::new(120, 100)));
    }

    #[test]
    fn a_margin_narrows_the_corridor() {
        let wide = area(0.).inside.iter().filter(|c| **c).count();
        let narrow = area(12.).inside.iter().filter(|c| **c).count();
        assert!(narrow > 0 && narrow < wide);
        assert_eq!(area(20.).inside.iter().filter(|c| **c).count(), 0);
    }

    #[test]
    fn a_net_keeps_to_its_lane_and_out_of_the_others() {
        let mut area = area(0.);
        let line = |y| vec![(0, vec![P::new(20, y), P::new(120, y)])];
        let other = line(40);
        area.follow(&line(60), [(&other[..], 10.)]);
        let cost = |x, y| {
            let node = area.grid.cell_at(P::new(x, y)).unwrap();
            area.costs().unwrap().cost(node, STEP)
        };
        assert_eq!(cost(60, 60), 0);
        assert_eq!(cost(60, 70), u32::from(BESIDE));
        assert_eq!(cost(60, 40), u32::from(IN_THE_WAY));
        assert_eq!(cost(60, 50), u32::from(IN_THE_WAY));
        // Straight below the lane, or along it.
        let around = [
            P::new(30, 40),
            P::new(50, 60),
            P::new(80, 60),
            P::new(100, 40),
        ];
        let straight = [around[0], around[3]];
        assert!(!area.allows_shortcut(0, straight, &around));
        assert!(area.allows_shortcut(0, [P::new(30, 60), P::new(100, 60)], &around));
        // Out of the corridor.
        let up = [P::new(60, 60), P::new(60, 90)];
        assert!(!area.allows_shortcut(0, up, &up));
    }
}
