//! A* path search on the routing grid.
//!
//! A search state is `(node, layer, direction)`: the direction of the move
//! that entered the node (8 compass directions, or "none" at the start and
//! after a via). Keeping the direction in the state allows
//!
//! - bend costs (45° and 90° turns cost extra, so paths have few corners
//!   instead of the staircases that ties on an 8-connected grid produce),
//! - forbidding acute angles (turns of more than 90°).
//!
//! Costs are integers: 100 per straight step, 141 per diagonal step, scaled
//! by the preferred direction factor of the layer. Layer changes (vias) cost
//! the configured via cost. The heuristic is the octile distance to the
//! bounding box of the targets. It is weighted to reduce expansions.
//! States sufficiently above the best cost at the same node are pruned.
//! For a long search, a small reverse flood can prove the target unreachable
//! on this grid without expanding every direction in the source component.
//!
//! The search is multi-source and multi-target: sources and targets carry an
//! initial/final cost (the stub from a terminal anchor to the grid node) and
//! the search finishes when no open state can beat the best target reached.
//!
//! Soft mode (rip-up): nodes occupied only by routes of other nets are
//! passable at a high penalty. Optional history discourages crossing locations
//! where previous paths already displaced other routes.
//!
//! The implementation is a hand-written A* over dense arrays (with a
//! generation stamp instead of clearing them) because generic crates such as
//! `pathfinding` keep the visited set in hash maps, which is several times
//! slower for the ~10⁵ states a search visits, and do not support multiple
//! sources with initial costs.

mod edges;
use edges::Edge;
pub(crate) use edges::Edges;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use foilfern_core::types::Length;

use crate::congestion::Congestion;
use crate::grid::{Grid, usable};
use crate::problem::RoutingRegion;

/// Direction deltas `(dx, dy)`, counter-clockwise starting east.
const DIRS: [(i64, i64); 8] = [
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
    (1, -1),
];
/// Direction value for "no previous move".
const NO_DIR: usize = 8;
const STATES_PER_NODE: usize = 9;
const NONE: u32 = u32::MAX;

/// Cost of a straight step.
pub(crate) const STEP: u32 = 100;
const DIAG: u32 = 141;
pub(crate) const TURN_45: u32 = 30;
const TURN_90: u32 = 90;
/// Penalty for using a node occupied by another route (soft mode).
const CONFLICT: u32 = 3000;
/// Upper bound of states expanded by one search.
const MAX_EXPANSIONS: usize = 3_000_000;
/// Check the destination only on searches large enough to amortize a probe.
const REVERSE_PROBE_AT: usize = 16_384;
/// Prefer progress toward the target during the initial routing pass.
const HEURISTIC_WEIGHT: u32 = 2;

/// Preferred direction cost factors (percent) per direction index.
pub(crate) type DirFactors = [u32; 8];

/// Neutral factors.
pub(crate) const NEUTRAL: DirFactors = [100; 8];

/// Everything a search needs besides the reusable buffers.
pub(crate) struct Query<'a> {
    /// Trace layers plus the via plane of otherwise free mask openings.
    pub exposure: Option<&'a [bool]>,
    pub reference: Option<crate::router::reference::Cost<'a>>,
    pub pours: Option<crate::router::pours::Cost<'a>>,
    pub lane: Option<crate::router::corridors::LaneCosts<'a>>,
    pub guide: Option<&'a crate::router::regions::Guide<'a>>,
    pub edges: Option<Edges<'a>>,
    pub grid: &'a Grid,
    pub layers: usize,
    /// Routing layers reachable via a new via. Zero disables new vias.
    pub via_layers: u64,
    /// Trace map of the net's width (fixed and routes), `layers * cells`.
    pub trace_fixed: &'a [u32],
    pub trace_routes: &'a [u32],
    /// Via map (fixed and routes), `cells`.
    pub via_fixed: &'a [u32],
    pub via_routes: &'a [u32],
    /// Optional per-net limits, with trace and via radii respectively.
    pub region: Option<(RoutingRegion, Length, Length)>,
    /// Map value of the net (`net + 1`).
    pub owner: u32,
    pub via_cost: u32,
    pub bend_cost: Option<u32>,
    pub factors: &'a [DirFactors],
    pub soft: bool,
    /// Present only for a soft search after learning a conflict.
    pub congestion: Option<&'a Congestion>,
    /// Source nodes (`layer * cells + cell`) with initial cost.
    pub sources: &'a [(u32, u32)],
    /// Target nodes with final cost.
    pub targets: &'a HashMap<u32, u32>,
}

impl Query<'_> {
    fn within_region(&self, cell: usize, via: bool) -> bool {
        self.region
            .is_none_or(|(region, trace_radius, via_radius)| {
                region.contains(
                    self.grid.point(cell).to_point(),
                    if via { via_radius } else { trace_radius },
                )
            })
    }
    fn trace_free(&self, node: usize) -> bool {
        usable(self.trace_fixed[node], self.owner)
            && (self.soft || usable(self.trace_routes[node], self.owner))
            && self.within_region(node % self.grid.cells(), false)
    }

    /// Reverse edges of the forward search, with heading constraints relaxed.
    /// Both the bounded component check and the detour heuristic need the
    /// same via, region and occupancy semantics.
    fn predecessors(
        &self,
        node: usize,
        mut visit: impl FnMut(usize, u32),
        mut blocked: impl FnMut(BlockedStep),
    ) {
        let grid = self.grid;
        let cells = grid.cells();
        let (layer, cell) = (node / cells, node % cells);
        let (x, y) = ((cell % grid.nx) as i64, (cell / grid.nx) as i64);
        let mut step = |to: usize, movement: u32, dir: Option<usize>| {
            let via = dir.is_none();
            let free = self.trace_free(to);
            let edge = match (&self.edges, dir) {
                (Some(edges), Some(d)) if free => edges.edge(self, node, to, d),
                _ => Edge::Clear,
            };
            if free && edge != Edge::Fixed && (self.soft || edge != Edge::Routed) {
                visit(to, movement);
            } else {
                blocked(BlockedStep {
                    from: node,
                    to,
                    via,
                    generated: edge != Edge::Fixed
                        && usable(self.trace_fixed[to], self.owner)
                        && self.within_region(to % cells, false),
                });
            }
        };
        for (dir, (dx, dy)) in DIRS.iter().copied().enumerate() {
            let (x, y) = (x + dx, y + dy);
            if x >= 0 && y >= 0 && x < grid.nx as i64 && y < grid.ny as i64 {
                let base = if dir % 2 == 0 { STEP } else { DIAG };
                step(
                    layer * cells + y as usize * grid.nx + x as usize,
                    base * self.factors[layer][(dir + 4) % DIRS.len()] / 100,
                    Some(dir),
                );
            }
        }
        if self.via_layers & (1 << layer) == 0 {
            return;
        }
        let fixed_clear =
            usable(self.via_fixed[cell], self.owner) && self.within_region(cell, true);
        if fixed_clear && (self.soft || usable(self.via_routes[cell], self.owner)) {
            for other in 0..self.layers {
                if other != layer && self.via_layers & (1 << other) != 0 {
                    step(other * cells + cell, self.via_cost, None);
                }
            }
        } else {
            blocked(BlockedStep {
                from: node,
                to: node,
                via: true,
                generated: fixed_clear,
            });
        }
    }
}

/// Grid-coordinate distance to a terminal set's bounding box.
fn octile_to_bounds(grid: &Grid, nodes: impl Iterator<Item = u32>) -> impl Fn(usize) -> u32 {
    let cells = grid.cells();
    let nx = grid.nx;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for node in nodes {
        let cell = node as usize % cells;
        let (x, y) = (cell % nx, cell / nx);
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    move |node| {
        let cell = node % cells;
        let (x, y) = (cell % nx, cell / nx);
        let dx = x0.saturating_sub(x).max(x.saturating_sub(x1)) as u32;
        let dy = y0.saturating_sub(y).max(y.saturating_sub(y1)) as u32;
        STEP * dx.abs_diff(dy) + DIAG * dx.min(dy)
    }
}

/// A target inside a small isolated pocket can cost millions of forward A*
/// expansions. Flood backwards without turn restrictions once a search has
/// already done substantial work. Only a *fully drained* component proves
/// disconnection. Reaching the limit leaves the forward search untouched.
fn isolated_targets(
    q: &Query<'_>,
    collect: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Frontier>, SearchFailure> {
    const LIMIT: usize = 4096;
    if q.targets.len() > LIMIT {
        return Ok(None);
    }
    let mut queue: Vec<_> = q.targets.keys().map(|&node| node as usize).collect();
    // Stable ordering also makes the diagnostic samples deterministic.
    queue.sort_unstable();
    let mut seen = vec![false; q.grid.cells() * q.layers];
    for &node in &queue {
        seen[node] = true;
    }
    let toward_sources = octile_to_bounds(q.grid, q.sources.iter().map(|&(n, _)| n));
    let mut frontier = Frontier::default();
    let mut head = 0;
    while head < queue.len() {
        if head % 1024 == 0 && cancelled() {
            return Err(SearchFailure::Cancelled);
        }
        q.predecessors(
            queue[head],
            |to, _| {
                if !seen[to] {
                    seen[to] = true;
                    queue.push(to);
                }
            },
            |block| {
                if collect {
                    frontier.record_spread(q.grid, toward_sources(block.to), block);
                }
            },
        );
        if queue.len() > LIMIT {
            return Ok(None);
        }
        head += 1;
    }
    Ok((!q.sources.iter().any(|&(node, _)| seen[node as usize])).then_some(frontier))
}

/// Lower bound over the same occupancy, without heading constraints. Walking
/// the grid backwards from the target estimates the cost of going around
/// fixed walls rather than drawing the search repeatedly towards them.
fn detour_distances(
    q: &Query<'_>,
    mut evidence: Option<&mut Frontier>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u32>, SearchFailure> {
    if cancelled() {
        return Err(SearchFailure::Cancelled);
    }
    let cells = q.grid.cells();
    let mut distance = vec![u32::MAX; q.layers * cells];
    let mut queue = BinaryHeap::new();
    for (&node, &cost) in q.targets {
        if q.trace_free(node as usize) {
            distance[node as usize] = cost;
            queue.push(Reverse((cost, node as usize)));
        }
    }
    let toward_sources = octile_to_bounds(q.grid, q.sources.iter().map(|&(node, _)| node));
    let mut visited = 0;
    while let Some(Reverse((cost, node))) = queue.pop() {
        if cost != distance[node] {
            continue;
        }
        visited += 1;
        if visited % 1024 == 0 && cancelled() {
            return Err(SearchFailure::Cancelled);
        }
        q.predecessors(
            node,
            |target, movement| {
                let next = cost.saturating_add(movement);
                if next < distance[target] {
                    distance[target] = next;
                    queue.push(Reverse((next, target)));
                }
            },
            |block| {
                if let Some(frontier) = evidence.as_deref_mut() {
                    frontier.record_spread(q.grid, toward_sources(block.to), block);
                }
            },
        );
    }
    Ok(distance)
}

/// A found path.
#[derive(Debug, Clone)]
pub(crate) struct Found {
    /// Nodes (`layer * cells + cell`) from source to target.
    pub nodes: Vec<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SearchFailure {
    Exhausted,
    DisconnectedGrid,
    Budget,
    Cancelled,
}

/// A rejected grid step, indexed in the same coordinates as the query maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockedStep {
    pub from: usize,
    pub to: usize,
    pub via: bool,
    pub generated: bool,
}

const FRONTIER_SAMPLES_PER_KIND: usize = 8;
const FRONTIER_TILES_PER_KIND: usize = 16;
const FRONTIER_TILE_NM: i64 = 750_000;

#[derive(Debug)]
struct FrontierTile {
    score: u32,
    key: (usize, i64, i64),
    step: BlockedStep,
}

#[derive(Debug, Default)]
struct Frontier {
    samples: [Vec<(u32, BlockedStep)>; 4],
    spread: [Vec<FrontierTile>; 2],
}

impl Frontier {
    fn clear(&mut self) {
        for samples in &mut self.samples {
            samples.clear();
        }
        for samples in &mut self.spread {
            samples.clear();
        }
    }

    fn record(&mut self, score: u32, step: BlockedStep) {
        let kind = 2 * usize::from(step.via) + usize::from(step.generated);
        let samples = &mut self.samples[kind];
        if samples.len() == FRONTIER_SAMPLES_PER_KIND && score >= samples.last().unwrap().0 {
            return;
        }
        if samples.iter().any(|(_, seen)| seen.to == step.to) {
            return;
        }
        let index = samples.partition_point(|(value, _)| *value <= score);
        samples.insert(index, (score, step));
        samples.truncate(FRONTIER_SAMPLES_PER_KIND);
    }

    fn record_spread(&mut self, grid: &Grid, score: u32, step: BlockedStep) {
        self.record(score, step);
        if step.generated {
            return;
        }
        // Nearby rejected steps often name the same object. Retain one per
        // location and layer alongside the closest steps.
        let samples = &mut self.spread[usize::from(step.via)];
        let cells = grid.cells();
        let p = grid.point(step.to % cells);
        let tile = (
            step.to / cells,
            p.x.div_euclid(FRONTIER_TILE_NM),
            p.y.div_euclid(FRONTIER_TILE_NM),
        );
        if let Some(existing) = samples.iter().position(|sample| sample.key == tile) {
            if samples[existing].score <= score {
                return;
            }
            samples.remove(existing);
        } else if samples.len() == FRONTIER_TILES_PER_KIND
            && samples.last().is_some_and(|sample| score >= sample.score)
        {
            return;
        }
        let index = samples.partition_point(|sample| sample.score <= score);
        samples.insert(
            index,
            FrontierTile {
                score,
                key: tile,
                step,
            },
        );
        samples.truncate(FRONTIER_TILES_PER_KIND);
    }
}

/// Reusable search buffers.
#[derive(Debug, Default)]
pub(crate) struct Search {
    g: Vec<u32>,
    parent: Vec<u32>,
    stamp: Vec<u32>,
    /// Best cost per node (any direction), for dominance pruning.
    node_g: Vec<u32>,
    node_stamp: Vec<u32>,
    generation: u32,
    frontier: Frontier,
}

impl Search {
    pub fn run(
        &mut self,
        q: &Query<'_>,
        collect_evidence: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Found, SearchFailure> {
        self.run_with_limit(
            q,
            MAX_EXPANSIONS,
            collect_evidence,
            cancelled,
            None,
            HEURISTIC_WEIGHT,
        )
    }

    /// Finds the cheapest path, not only a good one, also through a long and
    /// winding corridor. The distances around the obstacles come first, and
    /// so it takes longer than [`run`](Self::run) in a free area.
    pub fn cheapest(
        &mut self,
        q: &Query<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Found, SearchFailure> {
        debug_assert!(!q.soft);
        self.frontier.clear();
        let distances = detour_distances(q, None, cancelled)?;
        let mut starts = q.sources.iter();
        if starts.all(|&(node, _)| distances[node as usize] == u32::MAX) {
            return Err(SearchFailure::DisconnectedGrid);
        }
        let mut search = |weight| {
            let distances = Some(&distances[..]);
            self.run_with_limit(q, MAX_EXPANSIONS, false, cancelled, distances, weight)
        };
        match search(1) {
            Err(SearchFailure::Budget) => search(HEURISTIC_WEIGHT),
            result => result,
        }
    }

    /// Optional cleanup cannot spend a full connection search budget.
    pub fn optimize(
        &mut self,
        q: &Query<'_>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Found, SearchFailure> {
        // A single-layer bypass is cheap. A multi-via branch may need
        // to cross a long obstacle twice before the saving becomes clear.
        let (limit, weight) = if q.via_layers == 0 {
            // An unweighted heuristic can recover shorter paths missed
            // by the first weighted search, even on a via-free board.
            (64_000, 1)
        } else {
            (MAX_EXPANSIONS / 4, HEURISTIC_WEIGHT)
        };
        self.run_with_limit(q, limit, false, stop, None, weight)
    }

    pub fn retry_around_obstacles(
        &mut self,
        query: &Query<'_>,
        collect_evidence: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Found, SearchFailure> {
        debug_assert!(!query.soft);
        self.frontier.clear();
        let evidence = collect_evidence.then_some(&mut self.frontier);
        let distances = detour_distances(query, evidence, cancelled)?;
        if query
            .sources
            .iter()
            .all(|&(node, _)| distances[node as usize] == u32::MAX)
        {
            return Err(SearchFailure::DisconnectedGrid);
        }
        self.run_with_limit(
            query,
            MAX_EXPANSIONS,
            collect_evidence,
            cancelled,
            Some(&distances),
            HEURISTIC_WEIGHT,
        )
    }

    pub fn frontier(&self) -> impl Iterator<Item = BlockedStep> + '_ {
        self.frontier
            .samples
            .iter()
            .flatten()
            .map(|(_, step)| *step)
            .chain(
                self.frontier
                    .spread
                    .iter()
                    .enumerate()
                    .flat_map(move |(kind, samples)| {
                        samples.iter().filter_map(move |sample| {
                            let step = sample.step;
                            (!self.frontier.samples[2 * kind]
                                .iter()
                                .any(|&(_, local)| local.to == step.to))
                            .then_some(step)
                        })
                    }),
            )
    }

    fn run_with_limit(
        &mut self,
        q: &Query<'_>,
        limit: usize,
        collect_evidence: bool,
        cancelled: &dyn Fn() -> bool,
        distances: Option<&[u32]>,
        weight: u32,
    ) -> Result<Found, SearchFailure> {
        if cancelled() {
            return Err(SearchFailure::Cancelled);
        }
        self.frontier.clear();
        let cells = q.grid.cells();
        let nodes = cells * q.layers;
        let states = nodes * STATES_PER_NODE;
        if self.g.len() != states {
            self.g = vec![0; states];
            self.parent = vec![NONE; states];
            self.stamp = vec![0; states];
            self.node_g = vec![0; nodes];
            self.node_stamp = vec![0; nodes];
            self.generation = 0;
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.iter_mut().for_each(|s| *s = 0);
            self.node_stamp.iter_mut().for_each(|s| *s = 0);
            self.generation = 1;
        }
        if q.sources.is_empty() || q.targets.is_empty() {
            return Err(SearchFailure::Exhausted);
        }

        let nx = q.grid.nx;
        let octile = octile_to_bounds(q.grid, q.targets.keys().copied());
        let turn_45 = q.bend_cost.unwrap_or(TURN_45);
        let turn_90 = q.bend_cost.map_or(TURN_90, |cost| cost.saturating_mul(2));
        let heuristic = |node: usize| -> u32 {
            distances
                .map_or_else(|| octile(node), |distances| distances[node])
                .saturating_mul(weight)
        };

        let generation = self.generation;
        let mut heap: BinaryHeap<Reverse<(u32, u32, u32)>> = BinaryHeap::new();
        for &(node, cost) in q.sources {
            if distances.is_some_and(|distance| distance[node as usize] == u32::MAX) {
                continue;
            }
            let s = node as usize * STATES_PER_NODE + NO_DIR;
            if self.stamp[s] == generation && self.g[s] <= cost {
                continue;
            }
            self.stamp[s] = generation;
            self.g[s] = cost;
            self.parent[s] = NONE;
            let f = cost.saturating_add(heuristic(node as usize));
            heap.push(Reverse((f, u32::MAX - cost, s as u32)));
        }

        let mut best: Option<(u32, u32)> = None; // (total cost, state)
        let mut expansions = 0;
        while let Some(Reverse((f, inv_g, s))) = heap.pop() {
            if best.is_some_and(|(cost, _)| f >= cost) {
                break;
            }
            let s = s as usize;
            let g = u32::MAX - inv_g;
            if self.g[s] != g {
                continue; // stale
            }
            let node = s / STATES_PER_NODE;
            let dir = s % STATES_PER_NODE;
            // Give another arrival direction room to avoid one bend. Using a
            // fixed tolerance here would prune straight continuations even
            // when the caller puts a high cost on turning.
            if distances.is_none() && self.node_stamp[node] == generation {
                if g > self.node_g[node].saturating_add(turn_45) {
                    continue;
                }
                self.node_g[node] = self.node_g[node].min(g);
            } else {
                self.node_stamp[node] = generation;
                self.node_g[node] = g;
            }
            expansions += 1;
            if expansions % 1024 == 0 && cancelled() {
                return Err(SearchFailure::Cancelled);
            }
            if expansions > limit {
                break;
            }
            if expansions == REVERSE_PROBE_AT
                && best.is_none()
                && distances.is_none()
                && let Some(boundary) = isolated_targets(q, collect_evidence, cancelled)?
            {
                self.frontier = boundary;
                return Err(SearchFailure::DisconnectedGrid);
            }
            if let Some(&extra) = q.targets.get(&(node as u32)) {
                let total = g.saturating_add(extra);
                if best.is_none_or(|(cost, _)| total < cost) {
                    best = Some((total, s as u32));
                }
            }
            let layer = node / cells;
            let c = node % cells;
            let (x, y) = ((c % nx) as i64, (c / nx) as i64);
            let mut record_block = |to, via, generated| {
                if collect_evidence {
                    self.frontier.record_spread(
                        q.grid,
                        heuristic(to),
                        BlockedStep {
                            from: node,
                            to,
                            via,
                            generated,
                        },
                    );
                }
            };

            let mut relax = |heap: &mut BinaryHeap<_>, ns: usize, ng: u32| {
                let nn = ns / STATES_PER_NODE;
                if distances.is_some_and(|distance| distance[nn] == u32::MAX) {
                    return;
                }
                if distances.is_none()
                    && self.node_stamp[nn] == generation
                    && ng > self.node_g[nn].saturating_add(turn_45)
                {
                    return;
                }
                if self.stamp[ns] != generation || ng < self.g[ns] {
                    self.stamp[ns] = generation;
                    self.g[ns] = ng;
                    self.parent[ns] = s as u32;
                    heap.push(Reverse((
                        ng.saturating_add(heuristic(nn)),
                        u32::MAX - ng,
                        ns as u32,
                    )));
                }
            };

            // Moves within the layer.
            for (k, (dx, dy)) in DIRS.iter().enumerate() {
                let turn = if dir == NO_DIR {
                    0
                } else {
                    match (k + 8 - dir) % 8 {
                        0 => 0,
                        1 | 7 => turn_45,
                        2 | 6 => turn_90,
                        _ => continue,
                    }
                };
                let (nx_, ny_) = (x + dx, y + dy);
                if nx_ < 0 || ny_ < 0 || nx_ >= nx as i64 || ny_ >= q.grid.ny as i64 {
                    continue;
                }
                let nc = ny_ as usize * nx + nx_ as usize;
                let idx = layer * cells + nc;
                if !usable(q.trace_fixed[idx], q.owner) || !q.within_region(nc, false) {
                    record_block(idx, false, false);
                    continue;
                }
                let step = if k % 2 == 0 { STEP } else { DIAG };
                let mut cost = step * q.factors[layer][k] / 100;
                let mut routed = !usable(q.trace_routes[idx], q.owner);
                if let Some(edges) = &q.edges
                    && (!routed || q.soft)
                {
                    match edges.edge(q, node, idx, k) {
                        Edge::Fixed => {
                            record_block(idx, false, false);
                            continue;
                        }
                        Edge::Routed => routed = true,
                        Edge::Clear => {}
                    }
                }
                if routed {
                    if !q.soft {
                        record_block(idx, false, true);
                        continue;
                    }
                    cost += CONFLICT;
                }
                if let Some(history) = q.congestion {
                    cost += history.cost(history.tile(layer, nc));
                }
                // Prefer a small detour to claiming an entire aperture.
                // Reusing the current net's exposure is free.
                if q.exposure.is_some_and(|map| map[idx]) && q.trace_routes[idx] != q.owner {
                    cost = cost.saturating_add(STEP / 4);
                }
                if let Some(reference) = q.reference {
                    // By length, so that a diagonal crossing is not cheaper.
                    let opening = reference.trace(layer, nc);
                    cost = cost.saturating_add(opening.saturating_mul(step) / STEP);
                }
                if let Some(pours) = q.pours {
                    cost = cost.saturating_add(pours.trace(layer, nc, step));
                }
                if let Some(lane) = q.lane {
                    cost = cost.saturating_add(lane.cost(idx, step));
                }
                if let Some(guide) = q.guide {
                    cost = cost.saturating_add(guide.cost(layer, c, nc));
                }
                let ng = g.saturating_add(cost).saturating_add(turn);
                relax(&mut heap, idx * STATES_PER_NODE + k, ng);
            }

            // Layer changes.
            if q.via_layers != 0 && (!usable(q.via_fixed[c], q.owner) || !q.within_region(c, true))
            {
                record_block(node, true, false);
            } else if q.via_layers != 0 {
                let mut cost = q.via_cost;
                if q.exposure.is_some_and(|map| map[cells * q.layers + c])
                    && q.via_routes[c] != q.owner
                {
                    cost = cost.saturating_add(STEP);
                }
                if let Some(pours) = q.pours {
                    cost = cost.saturating_add(pours.via(c));
                }
                if let Some(guide) = q.guide {
                    cost = cost.saturating_add(guide.via(c));
                }
                let via_free = usable(q.via_routes[c], q.owner);
                if !via_free && !q.soft {
                    record_block(node, true, true);
                } else {
                    if !via_free {
                        cost = cost.saturating_add(CONFLICT);
                    }
                    if let Some(history) = q.congestion {
                        cost = cost.saturating_add(history.cost(history.via_tile(c)));
                    }
                    for l in (0..q.layers).filter(|&l| l != layer && q.via_layers & (1 << l) != 0) {
                        let idx = l * cells + c;
                        if !usable(q.trace_fixed[idx], q.owner) {
                            record_block(idx, true, false);
                            continue;
                        }
                        let mut extra = 0;
                        if !usable(q.trace_routes[idx], q.owner) {
                            if !q.soft {
                                record_block(idx, true, true);
                                continue;
                            }
                            extra = CONFLICT;
                        }
                        if let Some(history) = q.congestion {
                            extra += history.cost(history.tile(l, c));
                        }
                        if let Some(reference) = q.reference {
                            extra = extra.saturating_add(reference.transition(layer, l, c));
                        }
                        relax(
                            &mut heap,
                            idx * STATES_PER_NODE + NO_DIR,
                            g.saturating_add(cost).saturating_add(extra),
                        );
                    }
                }
            }
        }

        let Some((_, goal)) = best else {
            return Err(if expansions > limit {
                SearchFailure::Budget
            } else {
                SearchFailure::Exhausted
            });
        };
        let mut nodes = Vec::new();
        let mut s = goal;
        while s != NONE {
            let node = s / STATES_PER_NODE as u32;
            if nodes.last() != Some(&node) {
                nodes.push(node);
            }
            s = self.parent[s as usize];
        }
        nodes.reverse();
        Ok(Found { nodes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::P;
    use crate::grid::{BLOCKED, FREE};

    #[test]
    fn failed_frontier_preserves_samples_away_from_the_closest_cluster() {
        let pitch = 50_000;
        let grid = Grid::new(P::new(0, 0), P::new(4_000_000, 0), pitch);
        let mut search = Search::default();
        for to in 1..12 {
            search.frontier.record_spread(
                &grid,
                to as u32,
                BlockedStep {
                    from: to - 1,
                    to,
                    via: false,
                    generated: false,
                },
            );
        }
        let far = BlockedStep {
            from: 59,
            to: 60,
            via: false,
            generated: false,
        };
        search.frontier.record_spread(&grid, 60, far);
        let samples: Vec<_> = search.frontier().collect();
        assert_eq!(samples.len(), FRONTIER_SAMPLES_PER_KIND + 1);
        assert!(samples.contains(&far));
    }

    #[test]
    fn long_search_reports_the_boundary_of_a_trapped_target() {
        let grid = Grid::new(P::new(0, 0), P::new(159, 159), 1);
        let cells = grid.cells();
        let free = vec![FREE; cells];
        let mut fixed = free.clone();
        let goal = cells - 1;
        // A diagonal step would get around two orthogonal neighbours.
        for i in [goal - 1, goal - grid.nx, goal - grid.nx - 1] {
            fixed[i] = BLOCKED;
        }
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &fixed,
            trace_routes: &free,
            via_fixed: &free,
            via_routes: &free,
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: false,
            congestion: None,
            sources: &[(0, 0)],
            targets: &HashMap::from([(goal as u32, 0)]),
        };
        let mut search = Search::default();
        assert_eq!(
            search.run(&query, true, &|| false).unwrap_err(),
            SearchFailure::DisconnectedGrid
        );
        assert!(
            search
                .frontier()
                .any(|b| b.from == goal && b.to == goal - 1)
        );
        // No proof may survive a change of occupancy.
        query.trace_fixed = &free;
        assert!(search.run(&query, true, &|| false).is_ok());
    }

    #[test]
    fn prefer_an_unclaimed_exit_unless_the_opening_already_belongs_to_this_net() {
        let grid = Grid::new(P::new(0, 0), P::new(2, 0), 1);
        let mut query = Query {
            reference: None,
            pours: None,
            lane: None,
            exposure: Some(&[true, false, false, false, false, false]),
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &[FREE; 3],
            trace_routes: &[FREE; 3],
            via_fixed: &[FREE; 3],
            via_routes: &[FREE; 3],
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: false,
            congestion: None,
            sources: &[(1, 0)],
            targets: &HashMap::from([(0, 0), (2, 10)]),
        };
        let mut search = Search::default();
        assert_eq!(search.run(&query, false, &|| false).unwrap().nodes, [1, 2]);
        query.trace_routes = &[1, FREE, FREE];
        assert_eq!(search.run(&query, false, &|| false).unwrap().nodes, [1, 0]);
        query.trace_routes = &[FREE; 3];
        let required = HashMap::from([(0, 0)]);
        query.targets = &required;
        assert_eq!(search.run(&query, false, &|| false).unwrap().nodes, [1, 0]);
    }

    #[test]
    fn bend_cost_can_favour_a_straight_entry_over_a_cheaper_bent_entry() {
        let grid = Grid::new(P::new(0, 0), P::new(4, 2), 1);
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &[FREE; 15],
            trace_routes: &[FREE; 15],
            via_fixed: &[FREE; 15],
            via_routes: &[FREE; 15],
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: false,
            congestion: None,
            sources: &[(0, 0), (10, 240)],
            targets: &HashMap::from([(14, 0)]),
        };
        let mut search = Search::default();
        assert_eq!(search.run(&query, false, &|| false).unwrap().nodes[0], 0);
        for cost in [1000, u32::MAX] {
            query.bend_cost = Some(cost);
            assert_eq!(
                search.run(&query, false, &|| false).unwrap().nodes,
                [10, 11, 12, 13, 14]
            );
        }
    }

    #[test]
    fn reverse_probe_requires_a_cut_at_every_possible_target() {
        let grid = Grid::new(P::new(0, 0), P::new(9, 0), 1);
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &[FREE; 10],
            trace_routes: &[FREE, FREE, FREE, FREE, 2, FREE, FREE, FREE, FREE, FREE],
            via_fixed: &[FREE; 10],
            via_routes: &[FREE; 10],
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: false,
            congestion: None,
            sources: &[(0, 0)],
            targets: &HashMap::from([(9, 0)]),
        };
        let boundary = isolated_targets(&query, true, &|| false).unwrap().unwrap();
        assert!(boundary.samples[1].iter().any(|(_, step)| step.to == 4));
        // A soft search may still displace the blocking route.
        query.soft = true;
        assert!(isolated_targets(&query, true, &|| false).unwrap().is_none());
        query.soft = false;
        let both_sides = HashMap::from([(9, 0), (3, 5)]);
        let far_side = query.targets;
        query.targets = &both_sides;
        assert!(
            isolated_targets(&query, false, &|| false)
                .unwrap()
                .is_none()
        );
        query.sources = &[(0, 0), (6, 0)];
        query.targets = far_side;
        assert!(
            isolated_targets(&query, false, &|| false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn reverse_probe_obeys_via_occupancy_and_layer_permissions() {
        let grid = Grid::new(P::new(0, 0), P::new(2, 0), 1);
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 3,
            grid: &grid,
            layers: 2,
            trace_fixed: &[FREE; 6],
            trace_routes: &[FREE; 6],
            via_fixed: &[BLOCKED, FREE, BLOCKED],
            via_routes: &[FREE, 2, FREE],
            region: None,
            owner: 1,
            via_cost: 300,
            bend_cost: None,
            factors: &[NEUTRAL; 2],
            soft: false,
            congestion: None,
            sources: &[(0, 0)],
            targets: &HashMap::from([(5, 0)]),
        };
        assert!(
            isolated_targets(&query, false, &|| false)
                .unwrap()
                .is_some()
        );
        query.soft = true;
        assert!(
            isolated_targets(&query, false, &|| false)
                .unwrap()
                .is_none()
        );
        query.via_layers = 0;
        assert!(
            isolated_targets(&query, false, &|| false)
                .unwrap()
                .is_some()
        );
        query.via_layers = 3;
        query.via_fixed = &[BLOCKED; 3];
        assert!(
            isolated_targets(&query, false, &|| false)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn bounded_probe_never_mistakes_its_limit_for_disconnection() {
        let grid = Grid::new(P::new(0, 0), P::new(4999, 0), 1);
        let mut fixed = vec![FREE; 5000];
        fixed[1] = BLOCKED;
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &fixed,
            trace_routes: &[FREE; 5000],
            via_fixed: &[FREE; 5000],
            via_routes: &[FREE; 5000],
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: false,
            congestion: None,
            sources: &[(0, 0)],
            targets: &HashMap::from([(4999, 0)]),
        };
        assert!(
            isolated_targets(&query, false, &|| false)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            isolated_targets(&query, false, &|| true),
            Err(SearchFailure::Cancelled)
        ));
        query.trace_fixed = &[FREE; 5000];
        let path = Search::default().run(&query, false, &|| false).unwrap();
        assert_eq!(path.nodes.len(), 5000);
    }

    #[test]
    fn distinguishes_search_budget_from_exhausted_frontier() {
        let grid = Grid::new(P::new(0, 0), P::new(2, 0), 1);
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &[FREE; 3],
            trace_routes: &[FREE; 3],
            via_fixed: &[FREE; 3],
            via_routes: &[FREE; 3],
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: false,
            congestion: None,
            sources: &[(0, 0)],
            targets: &HashMap::from([(2, 0)]),
        };
        let mut search = Search::default();
        assert_eq!(
            search
                .run_with_limit(&query, 1, false, &|| false, None, HEURISTIC_WEIGHT)
                .unwrap_err(),
            SearchFailure::Budget
        );
        assert_eq!(
            search.run(&query, false, &|| false).unwrap().nodes,
            vec![0, 1, 2]
        );
        assert_eq!(
            search.run(&query, false, &|| true).unwrap_err(),
            SearchFailure::Cancelled
        );
        query.trace_fixed = &[FREE, BLOCKED, FREE];
        assert_eq!(
            search
                .run_with_limit(&query, 1, true, &|| false, None, HEURISTIC_WEIGHT)
                .unwrap_err(),
            SearchFailure::Exhausted
        );
        assert_eq!(
            search
                .frontier()
                .map(|sample| sample.to)
                .collect::<Vec<_>>(),
            [1]
        );
    }

    #[test]
    fn detour_retry_finds_an_exit_around_a_wall_and_detects_disconnection() {
        let grid = Grid::new(P::new(0, 0), P::new(10, 8), 1);
        let node = |x, y| y * grid.nx + x;
        let mut fixed = vec![FREE; grid.cells()];
        for y in 0..8 {
            fixed[node(4, y)] = BLOCKED;
        }
        let routes = vec![FREE; grid.cells()];
        let targets = HashMap::from([(node(8, 1) as u32, 0)]);
        let sources = [(node(2, 1) as u32, 0)];
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &fixed,
            trace_routes: &routes,
            via_fixed: &routes,
            via_routes: &routes,
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: false,
            congestion: None,
            sources: &sources,
            targets: &targets,
        };
        let mut search = Search::default();
        assert_eq!(
            search
                .run_with_limit(&query, 5, false, &|| false, None, HEURISTIC_WEIGHT)
                .unwrap_err(),
            SearchFailure::Budget
        );
        let path = search
            .retry_around_obstacles(&query, true, &|| false)
            .unwrap();
        assert_eq!(path.nodes.first(), Some(&sources[0].0));
        assert_eq!(path.nodes.last(), Some(&(node(8, 1) as u32)));
        assert!(path.nodes.contains(&(node(4, 8) as u32)));

        let mut closed = fixed.clone();
        closed[node(4, 8)] = BLOCKED;
        query.trace_fixed = &closed;
        assert_eq!(
            search
                .retry_around_obstacles(&query, true, &|| false)
                .unwrap_err(),
            SearchFailure::DisconnectedGrid
        );
        assert!(search.frontier().any(|step| step.to == node(4, 1)));
        assert_eq!(
            search
                .retry_around_obstacles(&query, true, &|| true)
                .unwrap_err(),
            SearchFailure::Cancelled
        );
    }

    #[test]
    fn soft_search_switches_to_a_fresh_crossing_after_learning_contention() {
        let grid = Grid::new(P::new(0, 0), P::new(16, 8), 1);
        let cell = |x, y| y * grid.nx + x;
        let (hot, alternative) = (cell(8, 3), cell(8, 5));
        let mut fixed = vec![FREE; grid.cells()];
        for y in 0..grid.ny {
            let i = cell(8, y);
            if i != hot && i != alternative {
                fixed[i] = BLOCKED;
            }
        }
        let mut routes = vec![FREE; grid.cells()];
        routes[hot] = 2;
        routes[alternative] = 3;
        let vias = vec![FREE; grid.cells()];
        let mut query = Query {
            exposure: None,
            reference: None,
            pours: None,
            lane: None,
            guide: None,
            edges: None,
            via_layers: 0,
            grid: &grid,
            layers: 1,
            trace_fixed: &fixed,
            trace_routes: &routes,
            via_fixed: &vias,
            via_routes: &vias,
            region: None,
            owner: 1,
            via_cost: 0,
            bend_cost: None,
            factors: &[NEUTRAL],
            soft: true,
            congestion: None,
            sources: &[(cell(1, 3) as u32, 0)],
            targets: &HashMap::from([(cell(15, 3) as u32, 0)]),
        };
        let mut search = Search::default();
        let path = search.run(&query, false, &|| false).unwrap();
        assert!(path.nodes.contains(&(hot as u32)));
        let mut history = Congestion::new(grid, 1);
        for _ in 0..3 {
            history.record(vec![history.tile(0, hot)]);
        }
        query.congestion = Some(&history);
        let path = search.run(&query, false, &|| false).unwrap();
        assert!(path.nodes.contains(&(alternative as u32)));
        assert!(!path.nodes.contains(&(hot as u32)));
        query.soft = false;
        query.congestion = None;
        assert_eq!(
            search.run(&query, false, &|| false).unwrap_err(),
            SearchFailure::Exhausted
        );
    }
}
