//! Supply pours which the traces of other nets should go around. Crossing one
//! costs as much as a long detour but stays possible, so that no board
//! becomes unroutable. How much copper is left of a pour can only be measured
//! after its refill, which is up to the caller.
//! Original routing code, no LibrePCB counterpart.

use super::{Core, Grid, P};
use crate::RoutingProblem;
use crate::grid::{BLOCKED, FREE, owner_of, usable};
use crate::search::STEP;

/// Detour in units of the crossing which the search accepts to avoid it.
const WEIGHT: u32 = 10;
/// The same for a via. It leaves a hole, but does not cut the pour. A high
/// cost here kept vias from the pads beside a pour and left them open.
const VIA_WEIGHT: u32 = 2;

pub(crate) struct Pours {
    /// Net of the pour at each cell, layer after layer.
    layers: Vec<u32>,
    /// The same for a via, which pierces the pours of all layers.
    through: Vec<u32>,
    via_cost: u32,
    grid: Grid,
}

#[derive(Clone, Copy)]
pub(crate) struct Cost<'a> {
    pours: &'a Pours,
    owner: u32,
}

impl Pours {
    /// `index` tells the number of a net in the router.
    pub(super) fn new(
        problem: &RoutingProblem,
        grid: Grid,
        routing: &[usize],
        index: impl Fn(crate::NetId) -> Option<u32>,
    ) -> Option<Self> {
        if problem.supply_pours.is_empty() {
            return None;
        }
        let cells = grid.cells();
        let mut layers = vec![FREE; cells * routing.len()];
        let mut through = vec![FREE; cells];
        for pour in &problem.supply_pours {
            // A net without connections has no traces which could stay free.
            let owner = index(pour.net).map_or(BLOCKED, owner_of);
            let slot = routing
                .iter()
                .position(|&i| problem.copper_layers.get(i) == Some(&pour.layer));
            for path in pour.fragments.iter().filter(|path| path.len() >= 3) {
                let core = Core::Polygon(path.iter().copied().map(P::from).collect());
                grid.rasterize(&mut through, &core, 0., owner);
                if let Some(slot) = slot {
                    let layer = &mut layers[slot * cells..(slot + 1) * cells];
                    grid.rasterize(layer, &core, 0., owner);
                }
            }
        }
        let diameter = problem.rules.via_diameter.to_nm() as f64;
        let via_cost = diameter / grid.pitch as f64 * f64::from(STEP * VIA_WEIGHT);
        Some(Self {
            layers,
            through,
            via_cost: via_cost.round() as u32,
            grid,
        })
    }

    pub(super) fn cost(&self, net: u32) -> Cost<'_> {
        Cost {
            pours: self,
            owner: owner_of(net),
        }
    }

    /// For copper to which every pour is foreign.
    pub(super) fn cost_for_all(&self) -> Cost<'_> {
        Cost {
            pours: self,
            owner: FREE,
        }
    }
}

impl Cost<'_> {
    /// Additional cost of a step onto a cell.
    pub(crate) fn trace(self, layer: usize, cell: usize, step: u32) -> u32 {
        let owner = self.pours.layers[layer * self.pours.grid.cells() + cell];
        if usable(owner, self.owner) {
            0
        } else {
            step * WEIGHT
        }
    }

    /// Additional cost of a via.
    pub(crate) fn via(self, cell: usize) -> u32 {
        if usable(self.pours.through[cell], self.owner) {
            0
        } else {
            self.pours.via_cost
        }
    }

    /// Additional cost of a path, as a length.
    pub(super) fn trace_nm(self, layer: usize, points: &[P]) -> i64 {
        let grid = &self.pours.grid;
        let pitch = grid.pitch;
        let mut crossed = 0.;
        for ends in points.windows(2) {
            let (a, b) = (ends[0], ends[1]);
            let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
            let length = (dx * dx + dy * dy).sqrt();
            let steps = (length / pitch as f64).ceil().max(1.) as usize;
            let inside = (0..steps).filter(|i| {
                let f = (*i as f64 + 0.5) / steps as f64;
                let at = |v: i64, d: f64| {
                    let v = v + (d * f).round() as i64;
                    (v + pitch / 2).div_euclid(pitch) * pitch
                };
                grid.cell_at(P::new(at(a.x, dx), at(a.y, dy)))
                    .is_some_and(|cell| self.trace(layer, cell, 1) > 0)
            });
            crossed += length * inside.count() as f64 / steps as f64;
        }
        (crossed * f64::from(WEIGHT)).round() as i64
    }
}
