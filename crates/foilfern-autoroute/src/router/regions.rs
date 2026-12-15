//! Coarse routing before the detailed, heading-aware grid searches.
//! Shared boundaries have capacity in trace pitches. A path claims each
//! boundary once per net, so branches can reuse their trunk. The resulting
//! corridors influence cost only. They never authorize a grid move.
//! Original routing code, no LibrePCB counterpart.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::ops::ControlFlow;

use super::{P, Router, Wire};
use crate::grid::{FREE, Grid};
use crate::search::STEP;

// At most 64 KiB of cell indices per 32k grid cells. Entries are
// shared across layers. Bound graph size and total A* visits separately.
const MAX_TILES: usize = 32768;
const MAX_VISITS: usize = 2_000_000;

#[derive(Clone, Copy, Debug)]
struct Layout {
    nx: usize,
    side: usize,
    cols: usize,
    rows: usize,
    layers: usize,
}

impl Layout {
    fn new(grid: Grid, layers: usize, mut side: usize) -> Self {
        loop {
            let cols = grid.nx.div_ceil(side);
            let rows = grid.ny.div_ceil(side);
            if cols * rows * layers <= MAX_TILES {
                return Self {
                    nx: grid.nx,
                    side,
                    cols,
                    rows,
                    layers,
                };
            }
            side *= 2;
        }
    }

    fn area(self) -> usize {
        self.cols * self.rows
    }

    #[inline]
    fn tile(self, cell: usize) -> usize {
        (cell / self.nx / self.side) * self.cols + cell % self.nx / self.side
    }

    fn distance(self, a: usize, b: usize) -> usize {
        let (a, b) = (a % self.area(), b % self.area());
        (a % self.cols).abs_diff(b % self.cols) + (a / self.cols).abs_diff(b / self.cols)
    }

    /// The east and north edges live on the lower indexed tile.
    /// A through-via consumes a shared resource on every copper layer.
    fn link(self, a: usize, b: usize) -> usize {
        if a / self.area() != b / self.area() {
            2 * self.area() * self.layers + a % self.area()
        } else {
            2 * a.min(b) + usize::from(a % self.cols == b % self.cols)
        }
    }
}

#[derive(Default, Debug, Clone, Copy)]
struct Link {
    capacity: u32,
    used: u32,
}

impl Link {
    /// Charge up to one fifth of a tile for contention. Going over
    /// capacity costs nearly two additional tiles per excess lane.
    fn penalty(self, width: u32) -> u32 {
        let load = self.used.saturating_add(width);
        let capacity = self.capacity.max(1);
        let overflow = load.saturating_sub(capacity);
        20 * load.min(capacity) / capacity + 180 * overflow.min(32) / capacity
    }
}

struct Network {
    layout: Layout,
    links: Vec<Link>,
    owners: BTreeSet<(usize, u32)>,
    pitch: i64,
}

fn lanes(free: impl Iterator<Item = bool>, spacing: usize) -> u32 {
    let mut count = 0;
    let mut run = 0usize;
    for open in free {
        if !open {
            run = 0;
            continue;
        }
        if run.is_multiple_of(spacing) {
            count += 1;
        }
        run += 1;
    }
    count
}

pub(super) struct Plan {
    layout: Layout,
    pairs: Vec<Option<(usize, usize)>>,
    reserved: Vec<Vec<usize>>,
    pressure: Vec<u16>,
    by_cell: Vec<u16>,
}

pub(crate) struct Guide<'a> {
    layout: Layout,
    costs: Vec<u16>,
    by_cell: &'a [u16],
}

impl Guide<'_> {
    #[inline]
    pub(crate) fn cost(&self, layer: usize, src: usize, dst: usize) -> u32 {
        let a = usize::from(self.by_cell[src]);
        let b = usize::from(self.by_cell[dst]);
        if a == b {
            return 0;
        }
        let first = layer * self.layout.area();
        if a / self.layout.cols == b / self.layout.cols
            || a % self.layout.cols == b % self.layout.cols
        {
            return u32::from(self.costs[self.layout.link(first + a, first + b)]);
        }
        // A diagonal crossing two boundaries pays for the less
        // congested of the two ways around the same corner.
        let corner = a / self.layout.cols * self.layout.cols + b % self.layout.cols;
        let other = b / self.layout.cols * self.layout.cols + a % self.layout.cols;
        let cost = |c| {
            u32::from(self.costs[self.layout.link(first + a, first + c)])
                + u32::from(self.costs[self.layout.link(first + c, first + b)])
        };
        cost(corner).min(cost(other))
    }
    #[inline]
    pub(crate) fn via(&self, cell: usize) -> u32 {
        let index = 2 * self.layout.area() * self.layout.layers + usize::from(self.by_cell[cell]);
        u32::from(self.costs[index])
    }
}

impl Network {
    fn new(router: &mut Router<'_>, stop: &dyn Fn() -> bool) -> Option<Self> {
        let grid = router.grid;
        let rules = &router.problem.rules;
        // A board-wide clearance floor can be zero when every net
        // class specifies a higher value. Estimate lanes using the most
        // common effective cross-section among the actual requests.
        let mut sections = BTreeMap::new();
        for w in &router.wires {
            let section = (router.width_of(w.net).to_nm(), router.clearance_of(w.net));
            *sections.entry(section).or_insert(0usize) += 1;
        }
        let ((width, clearance), _) = sections.into_iter().max_by_key(|(_, n)| *n)?;
        let pitch = width.saturating_add(clearance.to_nm()).max(1);
        let spacing = (pitch as usize).div_ceil(grid.pitch as usize).max(1);
        // Start at four nominal track pitches per side and allow a
        // coarser scale to keep the graph bounded on large boards.
        let span = spacing.saturating_mul(4).clamp(8, 32);
        let layout = Layout::new(grid, router.routing.len(), span);
        let mut links = vec![Link::default(); (2 * layout.layers + 1) * layout.area()];
        router.ensure_trace_map(width / 2, clearance);
        router.ensure_via_map(clearance);
        let trace = &router.trace_maps[&(width / 2, clearance)].fixed;
        let via = &router.via_maps[&clearance].fixed;
        let via_step = ((rules
            .via_diameter
            .get()
            .to_nm()
            .saturating_add(clearance.to_nm())) as usize)
            .div_ceil(grid.pitch as usize)
            .max(1);
        for y in 0..layout.rows {
            if stop() {
                return None;
            }
            let bottom = y * layout.side;
            let top = ((y + 1) * layout.side).min(grid.ny);
            for x in 0..layout.cols {
                let west = x * layout.side;
                let east = ((x + 1) * layout.side).min(grid.nx);
                let tile = y * layout.cols + x;
                for layer in 0..layout.layers {
                    let n = layer * layout.area() + tile;
                    let first = grid.cells() * layer;
                    let pair =
                        |a: usize, b: usize| trace[first + a] == FREE && trace[first + b] == FREE;
                    if east < grid.nx {
                        links[2 * n].capacity = lanes(
                            (bottom..top).map(|row| {
                                let cell = row * grid.nx + east;
                                pair(cell - 1, cell)
                            }),
                            spacing,
                        );
                    }
                    if top < grid.ny {
                        links[2 * n + 1].capacity = lanes(
                            (west..east).map(|column| {
                                let cell = top * grid.nx + column;
                                pair(cell - grid.nx, cell)
                            }),
                            spacing,
                        );
                    }
                }
                let room = (bottom..top)
                    .map(|row| {
                        via[row * grid.nx + west..row * grid.nx + east]
                            .iter()
                            .filter(|v| **v == FREE)
                            .count()
                    })
                    .sum::<usize>();
                links[2 * layout.layers * layout.area() + tile].capacity =
                    room.div_ceil(via_step.saturating_mul(via_step)) as u32;
            }
        }
        Some(Self {
            layout,
            links,
            owners: BTreeSet::new(),
            pitch,
        })
    }

    /// Reserve a simple path. Closed edges may be used for an endpoint
    /// inside its own land, but never as transit between other regions.
    fn allocate(
        &mut self,
        router: &Router<'_>,
        wire: Wire,
        budget: &mut usize,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<(), bool> {
        let layout = self.layout;
        let cells = layout.area();
        let grid = router.grid;
        let net = wire.net;
        // A per-net search window may clip a tile. Leave such requests
        // to the detailed region checker rather than reserving outside it.
        if router.net_region(net).is_some() {
            return ControlFlow::Continue(false);
        }
        let site = |t: usize| {
            let terminal = &router.problem.terminals[t];
            let p = P::from(terminal.position);
            let x = (p.x - grid.x0)
                .div_euclid(grid.pitch)
                .clamp(0, grid.nx as i64 - 1);
            let y = (p.y - grid.y0)
                .div_euclid(grid.pitch)
                .clamp(0, grid.ny as i64 - 1);
            let mut mask = 0u64;
            for (layer, &copper) in router.routing.iter().enumerate() {
                if router.layer_allowed(net, layer)
                    && match &terminal.layers {
                        super::LayerScope::All => true,
                        super::LayerScope::Only(layers) => {
                            layers.contains(&router.problem.copper_layers[copper])
                        }
                    }
                {
                    mask |= 1u64 << layer;
                }
            }
            (layout.tile(y as usize * grid.nx + x as usize), mask)
        };
        let (source, starts) = site(wire.a);
        let (target, ends) = site(wire.b);
        if starts == 0 || ends == 0 || layout.distance(source, target) < 2 {
            return ControlFlow::Continue(false);
        }
        let width = router
            .width_of(net)
            .get()
            .to_nm()
            .saturating_add(router.clearance_of(net).to_nm());
        let demand = (width as u64).div_ceil(self.pitch as u64).clamp(1, 32) as u32;
        let vias = !router
            .problem
            .rules
            .no_vias
            .contains(&router.nets[net as usize]);
        let via_cost = (router.via_cost / layout.side as u32).max(1);
        let mut best = vec![u32::MAX; cells * layout.layers];
        let mut parent = vec![usize::MAX; best.len()];
        let mut queue = BinaryHeap::new();
        let estimate = |n| layout.distance(n, target) as u32 * STEP;
        for l in 0..layout.layers {
            if starts & (1 << l) != 0 {
                let n = l * cells + source;
                best[n] = 0;
                queue.push(Reverse((estimate(n), 0, n)));
            }
        }
        while let Some(Reverse((_, cost, n))) = queue.pop() {
            if cost != best[n] {
                continue;
            }
            if *budget == 0 {
                return ControlFlow::Continue(false);
            }
            if budget.is_multiple_of(256) && stop() {
                return ControlFlow::Break(());
            }
            *budget -= 1;
            let layer = n / cells;
            let tile = n % cells;
            if tile == target && ends & (1 << layer) != 0 {
                let mut prev = n;
                while parent[prev] != usize::MAX {
                    let step = parent[prev];
                    let edge = layout.link(prev, step);
                    if self.owners.insert((edge, net)) {
                        let link = &mut self.links[edge];
                        link.used = link.used.saturating_add(demand);
                    }
                    prev = step;
                }
                return ControlFlow::Continue(true);
            }
            let mut step = |next: usize, base: u32| {
                let edge = layout.link(n, next);
                let link = self.links[edge];
                let near_pin = tile == source || next % cells == target;
                if link.capacity == 0 && (!near_pin || layer != next / cells) {
                    return;
                }
                let assigned = self.owners.contains(&(edge, net));
                let penalty = if assigned { 0 } else { link.penalty(demand) };
                let candidate = cost.saturating_add(base).saturating_add(penalty);
                if candidate < best[next] {
                    best[next] = candidate;
                    parent[next] = n;
                    queue.push(Reverse((
                        candidate.saturating_add(estimate(next)),
                        candidate,
                        next,
                    )));
                }
            };
            let horizontal = router.factors[layer][0];
            let vertical = router.factors[layer][2];
            if !tile.is_multiple_of(layout.cols) {
                step(n - 1, horizontal);
            }
            if tile % layout.cols + 1 < layout.cols {
                step(n + 1, horizontal);
            }
            if tile >= layout.cols {
                step(n - layout.cols, vertical);
            }
            if tile + layout.cols < cells {
                step(n + layout.cols, vertical);
            }
            if vias {
                for other in 0..layout.layers {
                    if layer != other && router.layer_allowed(net, other) {
                        step(other * cells + tile, via_cost);
                    }
                }
            }
        }
        ControlFlow::Continue(false)
    }
}

impl Plan {
    /// Allocate longer and critical connections first. Detailed routing
    /// keeps its own priority tiers and local wire order.
    pub(super) fn build(
        router: &mut Router<'_>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<(), Option<Self>> {
        if router.wires.len() < 2 {
            return ControlFlow::Continue(None);
        }
        let Some(mut network) = Network::new(router, stop) else {
            return ControlFlow::Break(());
        };
        let layout = network.layout;
        let mut order: Vec<usize> = (0..router.wires.len()).collect();
        order.sort_by_key(|&i| {
            let w = router.wires[i];
            let p = &router.problem.terminals;
            (
                !router.is_critical(w.net),
                Reverse((p[w.a].position - p[w.b].position).length()),
                i,
            )
        });
        let mut pairs = vec![None; order.len()];
        let mut budget = MAX_VISITS;
        for i in order {
            if stop() {
                return ControlFlow::Break(());
            }
            if budget == 0 {
                break;
            }
            let wire = router.wires[i];
            if network.allocate(router, wire, &mut budget, stop)? {
                pairs[i] = Some((wire.a, wire.b));
                router.stats.regional_paths += 1;
            }
        }
        let cost = (network.pitch as usize)
            .div_ceil(router.grid.pitch as usize)
            .clamp(1, 32) as u32
            * STEP;
        // Charge only for crossing a fully reserved boundary or via area.
        // No charge accumulates for moving inside a region.
        let pressure: Vec<u16> = network
            .links
            .iter()
            .map(|link| {
                if link.capacity == 0 || link.used < link.capacity {
                    return 0;
                }
                ((cost.saturating_mul(link.used) / link.capacity).min(4 * cost)) as u16
            })
            .collect();
        let saturated = pressure.iter().filter(|&&c| c != 0).count();
        router.stats.saturated_boundaries += saturated;
        if saturated == 0 {
            return ControlFlow::Continue(None);
        }
        let mut reserved = vec![vec![]; router.nets.len()];
        for (edge, net) in network.owners {
            if pressure[edge] > 0 {
                reserved[net as usize].push(edge);
            }
        }
        let by_cell = (0..router.grid.cells())
            .map(|c| layout.tile(c) as u16)
            .collect();
        ControlFlow::Continue(Some(Self {
            pairs,
            reserved,
            layout,
            pressure,
            by_cell,
        }))
    }

    pub(super) fn guide(&self, wire: Wire, i: usize) -> Option<Guide<'_>> {
        // A real island repair can have different endpoints. A
        // branch of an already allocated net can share its trunk.
        if self.pairs[i] != Some((wire.a, wire.b)) {
            return None;
        }
        let layout = self.layout;
        let mut costs = self.pressure.clone();
        for &edge in &self.reserved[wire.net as usize] {
            costs[edge] = 0;
        }
        Some(Guide {
            layout,
            costs,
            by_cell: &self.by_cell,
        })
    }
}

#[cfg(test)]
mod tests;
