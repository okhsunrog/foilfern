//! The routing driver: problem setup, air wire ordering, rip-up and reroute,
//! path simplification, verification and result assembly.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::ControlFlow;

use foilfern_core::algorithm::AirWiresBuilder;
use foilfern_core::types::{Layer, Length, Point, PositiveLength};

use crate::congestion::Congestion;
use crate::error::{Error, Result};
use crate::geometry::{Core, P, bounds_of};
use crate::grid::{Grid, Layered, owner_of, rasterize_trace_item, rasterize_via_item, usable};
use crate::items::{Item, Items, NO_NET, RouteId, Violation};
use crate::problem::{
    Connection, LayerScope, NetId, PreferredDirection, RoutingOrder, RoutingProblem, RoutingRegion,
    Shape, TerminalId,
};
use crate::result::{
    Endpoint, FrontierBlocker, FrontierSample, Progress, Route, RoutingResult, RoutingStats,
    Segment, Unrouted, UnroutedReason, Via,
};
use crate::search::{DirFactors, NEUTRAL, Query, STEP, Search, SearchFailure, TURN_45};

mod aperture;
mod taps;
mod tuning;
mod width;
pub use taps::{FilledRegion, PlaneTap, TapLead, plane_taps, plane_taps_for};
pub use tuning::{PairMeasure, PairPath, PairRefinement, measure_pair, refine_pair};
pub(crate) mod corridors;
mod directed;
mod lanes;
mod local_via;
mod minimize;
use minimize::Cleanup;
mod escapes;
mod negotiation;
mod pad_exit;
mod paired;
pub(crate) mod pours;
pub(crate) mod reference;
pub(crate) mod regions;
mod sketches;
pub use local_via::{
    LocalViaBridge, LocalViaSite, ViaPlaces, choose_escape_vias, find_escape_vias, find_local_via,
    find_spaced_escape_vias,
};

/// Default grid pitch (0.1 mm).
const DEFAULT_PITCH: i64 = 100_000;
/// Search states (nodes × layers × 9 directions) the automatic pitch
/// selection aims to stay below (~12 bytes each).
const AUTO_MAX_STATES: u64 = 16_000_000;
/// Hard limit for an explicitly configured pitch.
const MAX_STATES: u64 = 80_000_000;
/// Limit cached grids per copper geometry so varied net classes cannot
/// make memory use proportional to the number of nets.
const MAX_CACHED_MAPS: usize = 4;

/// An air wire to route.
#[derive(Debug, Clone, Copy)]
struct Wire {
    request: usize,
    net: u32,
    a: usize,
    b: usize,
}

/// Where a path starts or ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ep {
    Terminal(usize, PadStub),
    /// On a route: on a trace of routing layer `Some(l)`, or on a via.
    Route {
        route: RouteId,
        layer: Option<usize>,
        p: P,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PadStub {
    elbow: Option<P>,
    neck_width: Option<PositiveLength>,
}

#[derive(Debug, Clone, Copy)]
struct Access {
    node: usize,
    cost: u32,
    stub: PadStub,
    escape: bool,
}

/// A sequence of points on one routing layer.
#[derive(Debug, Clone)]
struct Run {
    layer: usize,
    width: PositiveLength,
    points: Vec<P>,
}

impl Run {
    fn half_width(&self) -> i64 {
        self.width.to_nm() / 2
    }
}

/// A committed route.
#[derive(Debug, Clone)]
struct RouteState {
    wire: usize,
    net: u32,
    runs: Vec<Run>,
    vias: Vec<P>,
    start: Ep,
    end: Ep,
    items: Vec<usize>,
}

#[derive(Debug, Default, Clone)]
struct AttemptFailures {
    strict: Option<UnroutedReason>,
    soft: Option<UnroutedReason>,
    frontier: Vec<FrontierSample>,
}

/// Numeric rules in nanometers.
#[derive(Debug, Clone, Copy)]
struct Rules {
    via_radius: f64,
    via_drill_radius: f64,
    drill_clearance: f64,
}

pub(crate) struct Router<'p> {
    problem: &'p RoutingProblem,
    grid: Grid,
    /// Copper layer index of each routing layer.
    routing: Vec<usize>,
    layer_bits: Vec<u64>,
    all_bits: u64,
    nets: Vec<NetId>,
    rules: Rules,
    via_cost: u32,
    bend_cost: Option<u32>,
    factors: Vec<DirFactors>,
    items: Items,
    vacant_masks: Vec<Item>,
    exposure: Option<Vec<bool>>,
    trace_maps: BTreeMap<(i64, Length), Layered>,
    edge_count: usize,
    exact_edges: bool,
    via_maps: BTreeMap<Length, Layered>,
    search: Search,
    congestion: Option<Congestion>,
    plan: Option<regions::Plan>,
    reference: Option<reference::Guide>,
    pours: Option<pours::Pours>,
    /// Corridors of the nets in a sketch.
    areas: BTreeMap<u32, corridors::Area>,
    sketch_reports: Vec<crate::SketchReport>,
    wires: Vec<Wire>,
    pairs: Vec<crate::PairedRoute>,
    exits: BTreeMap<usize, escapes::Exit>,
    escape_plans: Vec<crate::EscapePlan>,
    /// Connectivity at the start of the search, before any removable route.
    fixed_components: Vec<usize>,
    routes: Vec<Option<RouteState>>,
    wire_route: Vec<Option<RouteId>>,
    rip_count: Vec<u32>,
    stats: RoutingStats,
}

fn nm(l: Length) -> f64 {
    l.to_nm() as f64
}

/// Keep the smallest terminal index as a stable representative.
fn connect(parent: &mut [usize], a: usize, b: usize) {
    let a = representative(parent, a);
    let b = representative(parent, b);
    parent[a.max(b)] = a.min(b);
}

fn representative(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Core and radius of a shape.
fn core_of(shape: &Shape) -> (Core, f64) {
    match shape {
        Shape::Polygon(v) => (Core::Polygon(v.iter().map(|p| P::from(*p)).collect()), 0.0),
        Shape::Circle { center, diameter } => (Core::Point((*center).into()), nm(**diameter) / 2.0),
        Shape::Segment { start, end, width } => (
            Core::Segment((*start).into(), (*end).into()),
            nm(**width) / 2.0,
        ),
    }
}

/// Compute the pitch before allocating a search grid. The count on
/// each axis includes both grid indices and works across the origin.
fn automatic_pitch(lo: P, hi: P, layers: u64) -> i64 {
    let mut pitch = DEFAULT_PITCH;
    loop {
        let count = |a: i64, b: i64| a.div_euclid(pitch).abs_diff(b.div_euclid(pitch)) + 1;
        let cells = count(lo.x, hi.x).saturating_mul(count(lo.y, hi.y));
        if cells.saturating_mul(layers).saturating_mul(9) <= AUTO_MAX_STATES {
            return pitch;
        }
        pitch += pitch / 4;
        pitch -= pitch % 25_000;
    }
}

/// Estimate whether memory limits will increase the automatic grid pitch.
/// Returns the coarser pitch, or None for ordinary or missing bounds.
/// The actual routing problem still checks its complete outline and limits.
pub fn coarsened_grid_pitch(
    points: impl IntoIterator<Item = Point>,
    layers: usize,
) -> Option<Length> {
    if !(1..=64).contains(&layers) {
        return None;
    }
    let mut points = points.into_iter().map(P::from);
    let first = points.next()?;
    let (lo, hi) = points.fold((first, first), |(a, b), p| {
        (
            P::new(a.x.min(p.x), a.y.min(p.y)),
            P::new(b.x.max(p.x), b.y.max(p.y)),
        )
    });
    if lo.x >= hi.x || lo.y >= hi.y {
        return None;
    }
    let pitch = automatic_pitch(lo, hi, layers as u64);
    (pitch > DEFAULT_PITCH).then_some(Length::new(pitch))
}

impl<'p> Router<'p> {
    pub fn new(problem: &'p RoutingProblem) -> Result<Self> {
        let r = &problem.rules;
        if r.via_drill >= r.via_diameter {
            return Err(Error::InvalidVia);
        }
        if [
            r.clearance,
            r.copper_margin,
            r.board_clearance,
            r.npth_clearance,
            r.drill_clearance,
            r.drill_board_clearance,
            r.via_cost,
        ]
        .iter()
        .chain(r.net_clearances.values())
        .any(|l| *l < Length::ZERO)
        {
            return Err(Error::NegativeClearance);
        }

        // Layers.
        let copper: Vec<Layer> = problem.copper_layers.iter().copied().take(64).collect();
        let all_bits = if copper.len() >= 64 {
            u64::MAX
        } else {
            (1u64 << copper.len()) - 1
        };
        let routing: Vec<usize> = copper
            .iter()
            .enumerate()
            .filter(|(_, l)| r.allowed_layers.as_ref().is_none_or(|a| a.contains(l)))
            .map(|(i, _)| i)
            .collect();
        if routing.is_empty() {
            return Err(Error::NoRoutingLayers);
        }
        if r.layer_cost_percent
            .iter()
            .any(|(layer, percent)| *percent < 100 || !routing.iter().any(|&i| copper[i] == *layer))
        {
            return Err(Error::InvalidLayerCost);
        }
        if r.bend_cost.is_some_and(|cost| cost < Length::ZERO) {
            return Err(Error::NegativeBendCost);
        }
        let layer_bits: Vec<u64> = routing.iter().map(|i| 1u64 << i).collect();
        let bits_of = |scope: &LayerScope| -> u64 {
            match scope {
                LayerScope::All => all_bits,
                LayerScope::Only(layers) => layers
                    .iter()
                    .filter_map(|l| copper.iter().position(|c| c == l))
                    .fold(0, |acc, i| acc | 1u64 << i),
            }
        };

        // Outline and grid.
        let outline: Vec<Vec<P>> = problem
            .outline
            .iter()
            .filter(|poly| poly.len() >= 3)
            .map(|poly| poly.iter().map(|p| P::from(*p)).collect())
            .collect();
        if outline.is_empty() {
            return Err(Error::NoOutline);
        }
        let all_points: Vec<P> = outline.iter().flatten().copied().collect();
        let (lo, hi) = bounds_of(&all_points);
        if lo.x >= hi.x || lo.y >= hi.y {
            return Err(Error::NoOutline);
        }
        let (lo, hi) = if let Some(region) = problem.region {
            let (min, max) = region.bounds();
            let min = P::from(min);
            let max = P::from(max);
            let lo = P::new(lo.x.max(min.x), lo.y.max(min.y));
            let hi = P::new(hi.x.min(max.x), hi.y.min(max.y));
            if lo.x >= hi.x || lo.y >= hi.y {
                return Err(Error::RegionOutsideBoard);
            }
            (lo, hi)
        } else {
            (lo, hi)
        };
        let layers = routing.len() as u64;
        let states = |g: &Grid| g.cells() as u64 * layers * 9;
        let grid = match r.grid_pitch {
            Some(pitch) => {
                let grid = Grid::new(lo, hi, pitch.to_nm());
                if states(&grid) > MAX_STATES {
                    return Err(Error::GridTooLarge(grid.cells() as u64));
                }
                grid
            }
            None => Grid::new(lo, hi, automatic_pitch(lo, hi, layers)),
        };

        // Nets.
        let net_set: BTreeSet<NetId> = problem
            .terminals
            .iter()
            .map(|t| t.net)
            .chain(problem.obstacles.iter().filter_map(|o| o.net))
            .collect();
        let nets: Vec<NetId> = net_set.into_iter().collect();
        let net_index =
            |n: &NetId| -> u32 { nets.binary_search(n).map(|i| i as u32).unwrap_or(NO_NET) };

        let rules = Rules {
            via_radius: nm(*r.via_diameter) / 2.0,
            via_drill_radius: nm(*r.via_drill) / 2.0,
            drill_clearance: nm(r.drill_clearance),
        };

        // Static items.
        let mut items = Vec::new();
        let edge_via_keep = (nm(r.board_clearance) + rules.via_radius)
            .max(nm(r.drill_board_clearance) + rules.via_drill_radius);
        for poly in &outline {
            for (a, b) in crate::geometry::polygon_edges(poly) {
                items.push(Item {
                    core: Core::Segment(a, b),
                    net: NO_NET,
                    layers: all_bits,
                    copper_clearance: None,
                    trace_keep: Some(nm(r.board_clearance)),
                    trace_margin: 0.0,
                    via_keep_other: Some(edge_via_keep),
                    via_keep_own: None,
                    route: None,
                });
            }
        }
        let edge_count = items.len();
        let mut vacant_masks = Vec::new();
        for (index, o) in problem.obstacles.iter().enumerate() {
            let (core, radius) = core_of(&o.shape);
            if problem.mask_openings.contains(&index) {
                // A shared mask aperture can expose a solder bridge. Keep
                // foreign copper one nm beyond contact. The pads under the
                // mask retain all their own clearance and drill checks.
                let mut mask = Item {
                    core,
                    net: o.net.as_ref().map_or(NO_NET, net_index),
                    layers: bits_of(&o.layers),
                    copper_clearance: None,
                    trace_keep: Some(radius + 1.0),
                    trace_margin: 0.0,
                    via_keep_other: Some(radius + 1.0 + rules.via_radius),
                    via_keep_own: None,
                    route: None,
                };
                if o.net.is_none() {
                    vacant_masks.push(mask.clone());
                    // Preserve obstacle indices without blocking the first net.
                    mask.trace_keep = None;
                    mask.via_keep_other = None;
                }
                items.push(mask);
                continue;
            }
            let cl = nm(r.guarded(
                o.net
                    .as_ref()
                    .map_or(r.clearance, |net| r.clearance_of(net))
                    .max(o.clearance.unwrap_or_default()),
            ));
            items.push(Item {
                core,
                net: o.net.as_ref().map_or(NO_NET, net_index),
                layers: bits_of(&o.layers),
                copper_clearance: Some(cl),
                trace_keep: Some(radius + cl),
                trace_margin: if problem.exact_pad_obstacles.contains(&index) {
                    nm(r.copper_margin)
                } else {
                    0.0
                },
                via_keep_other: Some(radius + cl + rules.via_radius),
                // add_via_connected splits existing traces if the via
                // center is on the trace, including its edge or a rounded
                // end. Keep the center one nm beyond the inclusive radius.
                // This does not impose foreign-net clearance on the lead.
                via_keep_own: (o.net.is_some() && matches!(o.shape, Shape::Segment { .. }))
                    .then_some(radius + 1.0),
                route: None,
            });
        }
        for h in &problem.holes {
            let (core, radius) = core_of(&h.shape);
            let drill = radius + rules.drill_clearance + rules.via_drill_radius;
            let (trace_keep, via_keep) = if h.plated {
                (None, drill)
            } else {
                let npth = radius + nm(r.npth_clearance);
                (Some(npth), drill.max(npth + rules.via_radius))
            };
            items.push(Item {
                core,
                net: NO_NET,
                layers: all_bits,
                copper_clearance: None,
                trace_keep,
                trace_margin: 0.0,
                via_keep_other: Some(via_keep),
                via_keep_own: None,
                route: None,
            });
        }
        let exposure = aperture::exposure_map(
            &grid,
            &layer_bits,
            &vacant_masks,
            nm(*r.trace_width) / 2.,
            rules.via_radius,
        );
        let terminal_start = items.len();
        for (i, t) in problem.terminals.iter().enumerate() {
            let (core, radius) = core_of(&t.shape);
            let pad = t.clearance.unwrap_or_default();
            let cl = nm(r.guarded(r.clearance_of(&t.net).max(pad)));
            let via_keep = radius + cl + rules.via_radius;
            items.push(Item {
                core,
                net: net_index(&t.net),
                layers: bits_of(&t.layers),
                copper_clearance: Some(cl),
                trace_keep: Some(radius + cl),
                trace_margin: if problem.exact_pad_bounds.contains(&TerminalId(i)) {
                    nm(r.copper_margin)
                } else {
                    0.0
                },
                via_keep_other: Some(via_keep),
                // A same-net pad need not keep foreign-net clearance to a
                // via. Leave the full annulus off the land. The drill,
                // pad-specific clearance and foreign copper still apply.
                via_keep_own: Some(
                    radius
                        + rules.via_radius
                        + nm(r.guarded(
                            if r.negotiated && problem.pad_terminals.contains(&TerminalId(i)) {
                                pad
                            } else {
                                r.clearance.max(pad)
                            },
                        )),
                ),
                route: None,
            });
        }
        let clearances = nets
            .iter()
            .map(|net| nm(r.guarded(r.clearance_of(net))))
            .collect();
        let mut items = Items::new(outline, items, clearances, nm(r.guarded(r.clearance)));
        items.register_diagonals(problem, terminal_start);
        for (&index, members) in &problem.tie_pads {
            let Some(o) = problem.obstacles.get(index) else {
                continue;
            };
            if o.net.is_some() || members.len() < 2 {
                continue;
            }
            let (core, radius) = core_of(&o.shape);
            let sites: Vec<_> = members
                .iter()
                .filter_map(|id| {
                    let t = problem.terminals.get(id.0)?;
                    let point = P::from(t.position);
                    (problem.pad_terminals.contains(id)
                        && bits_of(&t.layers) & bits_of(&o.layers) != 0
                        && core.distance_to_segment(point, point) <= radius)
                        .then_some((net_index(&t.net), point))
                })
                .collect();
            if sites.len() == members.len() && sites.iter().any(|p| p.0 != sites[0].0) {
                items.register_tie(edge_count + index, sites);
            }
        }

        // Air wires.
        let mut wires = Vec::new();
        let terminal = |i: usize| problem.terminals.get(i).ok_or(Error::UnknownTerminal(i));
        let mut fixed_components: Vec<_> = (0..problem.terminals.len()).collect();
        for &(TerminalId(a), TerminalId(b)) in &problem.existing_connections {
            if terminal(a)?.net != terminal(b)?.net {
                return Err(Error::NetMismatch(a, b));
            }
            connect(&mut fixed_components, a, b);
        }
        for i in 0..fixed_components.len() {
            fixed_components[i] = representative(&mut fixed_components, i);
        }
        for (request, c) in problem.connections.iter().enumerate() {
            match c {
                Connection::Terminals(TerminalId(a), TerminalId(b)) => {
                    let (ta, tb) = (terminal(*a)?, terminal(*b)?);
                    if ta.net != tb.net {
                        return Err(Error::NetMismatch(*a, *b));
                    }
                    if fixed_components[*a] != fixed_components[*b] {
                        wires.push(Wire {
                            request,
                            net: net_index(&ta.net),
                            a: *a,
                            b: *b,
                        });
                    }
                }
                Connection::Net(net) => {
                    let ids: Vec<usize> = (0..problem.terminals.len())
                        .filter(|&i| problem.terminals[i].net == *net)
                        .collect();
                    let mut builder = AirWiresBuilder::new();
                    let mut first = BTreeMap::new();
                    for (local, &i) in ids.iter().enumerate() {
                        builder.add_point(problem.terminals[i].position);
                        if let Some(&other) = first.get(&fixed_components[i]) {
                            builder.add_edge(other, local);
                        } else {
                            first.insert(fixed_components[i], local);
                        }
                    }
                    let mut pairs: Vec<(usize, usize)> = builder
                        .build_air_wires()
                        .into_iter()
                        .map(|(a, b)| (ids[a.min(b)], ids[a.max(b)]))
                        .collect();
                    pairs.sort_unstable();
                    wires.extend(pairs.into_iter().map(|(a, b)| Wire {
                        request,
                        net: net_index(net),
                        a,
                        b,
                    }));
                }
            }
        }

        let pitch = grid.pitch as f64;
        let grid_cost = |l| (nm(l) / pitch * f64::from(STEP)).round() as u32;
        let via_cost = grid_cost(r.via_cost);
        let bend_cost = r.bend_cost.map(grid_cost);
        let factors = routing
            .iter()
            .map(|&i| {
                let layer = copper[i];
                let factors = match r.preferred_directions.get(&layer) {
                    None => NEUTRAL,
                    Some(PreferredDirection::Horizontal) => {
                        [100, 150, 250, 150, 100, 150, 250, 150]
                    }
                    Some(PreferredDirection::Vertical) => [250, 150, 100, 150, 250, 150, 100, 150],
                };
                let percent = u32::from(*r.layer_cost_percent.get(&layer).unwrap_or(&100));
                factors.map(|factor| factor * percent / 100)
            })
            .collect();

        let n_wires = wires.len();
        let reference = reference::Guide::new(problem, grid, &routing);
        let number = |net: NetId| nets.binary_search(&net).ok().map(|i| i as u32);
        let pours = pours::Pours::new(problem, grid, &routing, number);
        Ok(Self {
            problem,
            grid,
            routing,
            layer_bits,
            all_bits,
            nets,
            rules,
            via_cost,
            bend_cost,
            factors,
            items,
            vacant_masks,
            exposure,
            trace_maps: BTreeMap::new(),
            edge_count,
            exact_edges: false,
            via_maps: BTreeMap::new(),
            search: Search::default(),
            congestion: None,
            plan: None,
            reference,
            pours,
            areas: BTreeMap::new(),
            sketch_reports: Vec::new(),
            wires,
            pairs: Vec::new(),
            exits: BTreeMap::new(),
            escape_plans: Vec::new(),
            fixed_components,
            routes: Vec::new(),
            wire_route: vec![None; n_wires],
            rip_count: vec![0; n_wires],
            stats: RoutingStats {
                grid_pitch: grid.pitch,
                air_wires: n_wires,
                ..RoutingStats::default()
            },
        })
    }

    fn width_of(&self, net: u32) -> PositiveLength {
        self.problem.rules.trace_width_of(&self.nets[net as usize])
    }

    fn layer_allowed(&self, net: u32, layer: usize) -> bool {
        self.problem
            .rules
            .net_layers
            .get(&self.nets[net as usize])
            .is_none_or(|layers| layers.contains(&self.problem.copper_layers[self.routing[layer]]))
    }

    fn net_region(&self, net: u32) -> Option<RoutingRegion> {
        self.problem
            .net_regions
            .get(&self.nets[net as usize])
            .copied()
    }

    /// Whether the caller limits the place for new copper of a net. Steps
    /// which do not know these limits leave such nets alone.
    fn is_confined(&self, net: u32) -> bool {
        self.net_region(net).is_some() || self.areas.contains_key(&net)
    }

    fn reference_cost(&self, net: u32) -> Option<reference::Cost<'_>> {
        self.reference.as_ref()?.cost(self.nets[net as usize])
    }

    /// What a path costs beside its length: openings in the return path and
    /// crossings of supply pours, as a length.
    fn toll_nm(&self, net: u32, layer: usize, points: &[P]) -> i64 {
        let reference = self.reference_cost(net);
        let reference = reference.map_or(0, |c| c.trace_nm(layer, points));
        let pours = self.pours.as_ref();
        reference.saturating_add(pours.map_or(0, |p| p.cost(net).trace_nm(layer, points)))
    }

    fn reference_signal(&self, net: u32) -> bool {
        self.reference_cost(net).is_some_and(|cost| cost.selected())
    }

    fn clearance_of(&self, net: u32) -> Length {
        let rules = &self.problem.rules;
        rules.guarded(rules.clearance_of(&self.nets[net as usize]))
    }

    /// Keep a small cache shared by nets with the same width and clearance.
    fn ensure_trace_map(&mut self, h: i64, clearance: Length) {
        if self.trace_maps.contains_key(&(h, clearance)) {
            return;
        }
        let cells = self.grid.cells();
        let mut map = Layered::new(cells * self.routing.len());
        for layer in map.fixed.chunks_exact_mut(cells) {
            self.grid.block_outside(layer, self.items.outline());
            if let Some(region) = self.problem.region {
                // Round the possibly half-nanometer trace radius outward.
                self.grid
                    .block_outside_region(layer, region, Length::new(h + 1));
            }
        }
        if self.exact_edges {
            map.guard = vec![0; map.fixed.len()];
        }
        for item in self.items.iter() {
            map.mark_trace(&self.grid, &self.layer_bits, item, h as f64, nm(clearance));
        }
        if self.trace_maps.len() >= MAX_CACHED_MAPS {
            self.trace_maps.pop_first();
        }
        self.trace_maps.insert((h, clearance), map);
    }

    fn ensure_via_map(&mut self, clearance: Length) {
        if self.via_maps.contains_key(&clearance) {
            return;
        }
        let mut map = Layered::new(self.grid.cells());
        self.grid
            .block_outside(&mut map.fixed, self.items.outline());
        if let Some(region) = self.problem.region {
            self.grid.block_outside_region(
                &mut map.fixed,
                region,
                Length::new(self.rules.via_radius.ceil() as i64),
            );
        }
        for item in self.items.iter() {
            let target = if item.route.is_some() {
                &mut map.routes
            } else {
                &mut map.fixed
            };
            rasterize_via_item(&self.grid, target, item, nm(clearance));
        }
        if self.via_maps.len() >= MAX_CACHED_MAPS {
            self.via_maps.pop_first();
        }
        self.via_maps.insert(clearance, map);
    }

    /// Union-find representatives of the terminals, joined by the routes.
    fn components(&self) -> Vec<usize> {
        let mut parent = self.fixed_components.clone();
        for route in self.routes.iter().flatten() {
            let w = self.wires[route.wire];
            connect(&mut parent, w.a, w.b);
        }
        for i in 0..parent.len() {
            parent[i] = representative(&mut parent, i);
        }
        parent
    }

    fn connected_all(&self) -> bool {
        let components = self.components();
        self.wires
            .iter()
            .all(|w| components[w.a] == components[w.b])
    }

    fn is_connected(&self, w: usize) -> bool {
        let comps = self.components();
        let wire = self.wires[w];
        comps[wire.a] == comps[wire.b]
    }

    /// Anchor nodes of a component: terminal access nodes, then route vias,
    /// then route trace nodes.
    fn anchors(
        &self,
        comps: &[usize],
        comp: usize,
        allow_displacement: bool,
        wire: &Wire,
        h: i64,
    ) -> HashMap<u32, (u32, Ep)> {
        let cells = self.grid.cells();
        let map = &self.trace_maps[&(h, self.clearance_of(wire.net))];
        let owner = owner_of(wire.net);
        let usable_node = |node: usize| {
            usable(map.fixed[node], owner)
                && (allow_displacement || usable(map.routes[node], owner))
        };
        let mut out: HashMap<u32, (u32, Ep)> = HashMap::new();
        let add = |out: &mut HashMap<u32, (u32, Ep)>, node: usize, cost: u32, ep: Ep| {
            if !usable_node(node) || !self.layer_allowed(wire.net, node / cells) {
                return;
            }
            let e = out.entry(node as u32).or_insert((cost, ep));
            if cost < e.0 {
                *e = (cost, ep);
            }
        };
        for t in (0..self.problem.terminals.len()).filter(|&t| comps[t] == comp) {
            if let Some(exit) = self.exits.get(&t) {
                let (layer, tip) = exit.access();
                if let Some(c) = self.grid.cell_at(tip) {
                    add(
                        &mut out,
                        layer * cells + c,
                        0,
                        Ep::Terminal(t, PadStub::default()),
                    );
                }
                continue;
            }
            for access in self.terminal_access_impl(t, wire.net, h, allow_displacement) {
                add(
                    &mut out,
                    access.node,
                    access.cost,
                    Ep::Terminal(t, access.stub),
                );
            }
        }
        let route_ids: Vec<RouteId> = self
            .routes
            .iter()
            .enumerate()
            .filter_map(|(id, r)| {
                let r = r.as_ref()?;
                (comps[self.wires[r.wire].a] == comp).then_some(id)
            })
            .collect();
        for &id in &route_ids {
            let Some(route) = &self.routes[id] else {
                continue;
            };
            for &v in &route.vias {
                if let Some(c) = self.grid.cell_at(v) {
                    for l in 0..self.routing.len() {
                        add(
                            &mut out,
                            l * cells + c,
                            0,
                            Ep::Route {
                                route: id,
                                layer: None,
                                p: v,
                            },
                        );
                    }
                }
            }
        }
        for &id in &route_ids {
            let Some(route) = &self.routes[id] else {
                continue;
            };
            for run in &route.runs {
                for pair in run.points.windows(2) {
                    for p in self.grid_points_on(pair[0], pair[1]) {
                        if let Some(c) = self.grid.cell_at(p) {
                            add(
                                &mut out,
                                run.layer * cells + c,
                                0,
                                Ep::Route {
                                    route: id,
                                    layer: Some(run.layer),
                                    p,
                                },
                            );
                        }
                    }
                }
            }
        }
        out
    }

    /// Grid nodes on a 45° multiple segment with at least one endpoint on
    /// the grid.
    fn grid_points_on(&self, a: P, b: P) -> Vec<P> {
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        if !(dx == 0 || dy == 0 || dx.abs() == dy.abs()) {
            return Vec::new();
        }
        let (from, to) = if self.grid.cell_at(a).is_some() {
            (a, b)
        } else if self.grid.cell_at(b).is_some() {
            (b, a)
        } else {
            return Vec::new();
        };
        let pitch = self.grid.pitch;
        let step = P::new(
            (to.x - from.x).signum() * pitch,
            (to.y - from.y).signum() * pitch,
        );
        let n = ((to.x - from.x).abs().max((to.y - from.y).abs())) / pitch;
        (0..=n)
            .map(|k| P::new(from.x + k * step.x, from.y + k * step.y))
            .collect()
    }

    /// Access nodes of a terminal with the cost of the stub from the
    /// terminal position.
    fn terminal_access(&self, t: usize, net: u32, h: i64) -> Vec<Access> {
        self.terminal_access_impl(t, net, h, false)
    }

    /// A movable trace across a pad exit is a conflict to evaluate in
    /// soft mode. Static copper is checked in both modes.
    fn terminal_access_impl(
        &self,
        t: usize,
        net: u32,
        h: i64,
        allow_displacement: bool,
    ) -> Vec<Access> {
        let terminal = &self.problem.terminals[t];
        let pos = P::from(terminal.position);
        let is_pad = self.problem.pad_terminals.contains(&TerminalId(t));
        let net_region = self.net_region(net);
        let within_region = |p: P, half_width| {
            [self.problem.region, net_region]
                .into_iter()
                .flatten()
                .all(|region| region.contains(p.to_point(), Length::new(half_width + 1)))
        };
        let wide_inside = within_region(pos, h);
        let neck = self
            .problem
            .rules
            .neck_downs
            .get(&terminal.net)
            .filter(|neck| {
                let narrow = neck.width.to_nm() / 2;
                is_pad && narrow < h && within_region(pos, narrow)
            });
        if !wide_inside && neck.is_none() {
            return Vec::new();
        }
        let (core, radius) = core_of(&terminal.shape);
        let cells = self.grid.cells();
        let map = &self.trace_maps[&(h, self.clearance_of(net))];
        let owner = owner_of(net);
        let pitch = self.grid.pitch as f64;
        let scope_bits = match &terminal.layers {
            LayerScope::All => self.all_bits,
            LayerScope::Only(layers) => layers
                .iter()
                .filter_map(|l| self.problem.copper_layers.iter().position(|c| c == l))
                .filter(|&i| i < 64)
                .fold(0, |acc, i| acc | 1u64 << i),
        };
        let distance = |a: P, b: P| {
            let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
            (dx * dx + dy * dy).sqrt()
        };
        let cost_of =
            |a: P, b: P| -> u32 { (distance(a, b) / pitch * f64::from(STEP)).round() as u32 };
        let (lo, hi) = core.bounds();
        let r = radius.ceil() as i64;
        let collect =
            |stub: &dyn Fn(P, usize) -> Option<Option<P>>, lo: P, hi: P, escape| -> Vec<Access> {
                let g = &self.grid;
                let i0 = ((lo.x - g.x0) as f64 / pitch).ceil().max(0.0) as usize;
                let j0 = ((lo.y - g.y0) as f64 / pitch).ceil().max(0.0) as usize;
                let i1 =
                    (((hi.x - g.x0) as f64 / pitch).floor().max(-1.0) as i64).min(g.nx as i64 - 1);
                let j1 =
                    (((hi.y - g.y0) as f64 / pitch).floor().max(-1.0) as i64).min(g.ny as i64 - 1);
                let mut out = Vec::new();
                for (l, &cu) in self.routing.iter().enumerate() {
                    if scope_bits & (1u64 << cu) == 0 || !self.layer_allowed(net, l) {
                        continue;
                    }
                    for j in j0 as i64..=j1 {
                        for i in i0 as i64..=i1 {
                            let c = j as usize * g.nx + i as usize;
                            let node = l * cells + c;
                            if !usable(map.fixed[node], owner)
                                || (!allow_displacement && !usable(map.routes[node], owner))
                            {
                                continue;
                            }
                            let p = g.point(c);
                            if !within_region(p, h) {
                                continue;
                            }
                            if let Some(elbow) = stub(p, cu) {
                                let cost = elbow.map_or_else(
                                    || cost_of(pos, p),
                                    |e| cost_of(pos, e) + TURN_45 + cost_of(e, p),
                                );
                                out.push(Access {
                                    node,
                                    cost,
                                    stub: PadStub {
                                        elbow,
                                        neck_width: None,
                                    },
                                    escape,
                                });
                            }
                        }
                    }
                }
                out
            };
        let clear_at = |a, b, cu, half_width: i64| {
            self.items
                .check_segment((a, b), cu, net, half_width as f64, None, &mut |_| {
                    allow_displacement
                })
                .is_ok()
        };
        let clear = |a, b, cu| clear_at(a, b, cu, h);
        let inside_copper = |p: P| core.distance_to_segment(p, p) <= radius;
        let mut out = collect(
            &|p, cu| (wide_inside && inside_copper(p) && clear(pos, p, cu)).then_some(None),
            P::new(lo.x - r, lo.y - r),
            P::new(hi.x + r, hi.y + r),
            false,
        );
        let reach = 2 * self.grid.pitch;
        if wide_inside && out.is_empty() {
            // Small or off-grid terminal: nodes near the position.
            out = collect(
                &|p, cu| {
                    let (dx, dy) = ((p.x - pos.x) as f64, (p.y - pos.y) as f64);
                    ((dx * dx + dy * dy).sqrt() <= reach as f64 && clear(pos, p, cu))
                        .then_some(None)
                },
                P::new(pos.x - reach, pos.y - reach),
                P::new(pos.x + reach, pos.y + reach),
                false,
            );
        }
        // An off-grid fine-pitch pad may have no interior grid entry at
        // all. Search up to one via pitch beyond its copper for a checked
        // launch. Normal pads keep their original, cheaper access set.
        if wide_inside && is_pad && (self.problem.rules.pad_escape || out.is_empty()) {
            let reach = if out.is_empty() {
                reach.max(
                    self.problem
                        .rules
                        .via_diameter
                        .to_nm()
                        .saturating_add(self.problem.rules.drill_clearance.to_nm())
                        .min(self.grid.pitch.saturating_mul(12)),
                )
            } else {
                reach
            };
            let existing: BTreeSet<_> = out.iter().map(|a| a.node).collect();
            let escapes = collect(
                &|p, cu| {
                    if inside_copper(p) || core.distance_to_segment(p, p) > radius + reach as f64 {
                        return None;
                    }
                    if is_octilinear(pos, p) {
                        return clear(pos, p, cu).then_some(None);
                    }
                    escape_elbows(pos, p)
                        .into_iter()
                        .find(|&elbow| {
                            within_region(elbow, h) && clear(pos, elbow, cu) && clear(elbow, p, cu)
                        })
                        .map(Some)
                },
                P::new(lo.x - r - reach, lo.y - r - reach),
                P::new(hi.x + r + reach, hi.y + r + reach),
                true,
            );
            // Keep the nearest options in each direction on each layer.
            let mut by_direction: BTreeMap<_, Vec<Access>> = BTreeMap::new();
            for access in escapes.into_iter().filter(|a| !existing.contains(&a.node)) {
                let p = self.grid.point(access.node % cells);
                by_direction
                    .entry((access.node / cells, p.x.cmp(&pos.x), p.y.cmp(&pos.y)))
                    .or_default()
                    .push(access);
            }
            for mut exits in by_direction.into_values() {
                exits.sort_unstable_by_key(|a| (a.cost, a.node));
                out.extend(exits.into_iter().take(4));
            }
        }
        if is_pad && wide_inside && self.problem.rules.negotiated {
            for (p, elbow) in directed::lanes(&core, r, pos, h, self.grid.pitch) {
                let mut preferred = collect(
                    &|q, cu| {
                        let bend = elbow.unwrap_or(q);
                        (within_region(bend, h)
                            && clear(pos, bend, cu)
                            && (bend == q || clear(bend, q, cu)))
                        .then_some(elbow)
                    },
                    p,
                    p,
                    true,
                );
                for access in &mut preferred {
                    // Credit only the launch itself, never a later grid
                    // step or via. A blocked or long detour can lose to
                    // any of the unmodified alternatives above.
                    access.cost = access.cost.saturating_sub(STEP);
                }
                out.extend(preferred);
            }
        }
        if let Some(neck) = neck {
            // Look for a short, exact-checked connection to an already
            // usable full-width node. The main search stays full width.
            let reach = neck.max_length.to_nm().min(24 * self.grid.pitch);
            let half = neck.width.to_nm() / 2;
            let stub = |p, cu| {
                if p == pos {
                    return None;
                }
                let fits = |elbow: Option<P>, hw| {
                    if let Some(e) = elbow {
                        within_region(e, hw) && clear_at(pos, e, cu, hw) && clear_at(e, p, cu, hw)
                    } else {
                        clear_at(pos, p, cu, hw)
                    }
                };
                let eligible = |elbow: Option<P>| {
                    let length = elbow
                        .map_or_else(|| distance(pos, p), |e| distance(pos, e) + distance(e, p));
                    length <= reach as f64 && fits(elbow, half) && !(wide_inside && fits(elbow, h))
                };
                if is_octilinear(pos, p) {
                    eligible(None).then_some(None)
                } else {
                    escape_elbows(pos, p)
                        .into_iter()
                        .map(Some)
                        .find(|&e| eligible(e))
                }
            };
            let mut narrow = collect(
                &stub,
                P::new(pos.x - reach, pos.y - reach),
                P::new(pos.x + reach, pos.y + reach),
                true,
            );
            for access in &mut narrow {
                access.stub.neck_width = Some(neck.width);
                access.cost = access.cost.saturating_mul(2).saturating_add(2 * STEP);
            }
            out.extend(narrow);
        }
        out
    }

    pub(crate) fn diagnose_access(
        &mut self,
        id: TerminalId,
        reach: PositiveLength,
    ) -> Result<crate::TerminalAccess> {
        let t = self
            .problem
            .terminals
            .get(id.0)
            .ok_or(Error::UnknownTerminal(id.0))?;
        let net = self
            .nets
            .binary_search(&t.net)
            .map_err(|_| Error::UnknownTerminal(id.0))? as u32;
        let width = self.width_of(net);
        let h = (*width).to_nm() / 2;
        self.ensure_trace_map(h, self.clearance_of(net));
        let nodes = self.terminal_access(id.0, net, h);
        let cells = self.grid.cells();
        let point = |p: P| Point::new(Length::new(p.x), Length::new(p.y));
        let access_points = nodes
            .iter()
            .take(16)
            .map(|access| {
                (
                    self.problem.copper_layers[self.routing[access.node / cells]],
                    point(self.grid.point(access.node % cells)),
                )
            })
            .collect();
        let mut probes = Vec::new();
        for (index, &cu) in self.routing.iter().enumerate() {
            let layer = self.problem.copper_layers[cu];
            if !self.layer_allowed(net, index)
                || matches!(&t.layers, LayerScope::Only(layers) if !layers.contains(&layer))
            {
                continue;
            }
            for (dx, dy) in [
                (1, 0),
                (1, 1),
                (0, 1),
                (-1, 1),
                (-1, 0),
                (-1, -1),
                (0, -1),
                (1, -1),
            ] {
                let origin = P::from(t.position);
                let step = if dx != 0 && dy != 0 {
                    (nm(*reach) * std::f64::consts::FRAC_1_SQRT_2).round() as i64
                } else {
                    (*reach).to_nm()
                };
                let end = P::new(
                    origin.x.saturating_add(dx * step),
                    origin.y.saturating_add(dy * step),
                );
                let blocker = match self.items.check_segment(
                    (origin, end),
                    cu,
                    net,
                    h as f64,
                    None,
                    &mut |_| false,
                ) {
                    Ok(()) => None,
                    Err(Violation::Static(Some(index))) => Some(self.blocker(index)),
                    Err(_) => Some(crate::AccessBlocker::BoardEdge),
                };
                probes.push(crate::AccessProbe {
                    layer,
                    end: point(end),
                    blocker,
                });
            }
        }
        Ok(crate::TerminalAccess {
            grid_pitch: Length::new(self.grid.pitch),
            width,
            access_count: nodes.len(),
            escape_count: nodes.iter().filter(|access| access.escape).count(),
            access_points,
            probes,
        })
    }

    fn blocker(&self, index: usize) -> crate::AccessBlocker {
        let Some(index) = index.checked_sub(self.edge_count) else {
            return crate::AccessBlocker::BoardEdge;
        };
        if index < self.problem.obstacles.len() {
            return crate::AccessBlocker::Obstacle(index);
        }
        let index = index - self.problem.obstacles.len();
        if index < self.problem.holes.len() {
            return crate::AccessBlocker::Hole(index);
        }
        crate::AccessBlocker::Terminal(TerminalId(index - self.problem.holes.len()))
    }

    fn check_segment_strict(&self, a: P, b: P, layer: usize, net: u32, h: i64) -> bool {
        self.items
            .check_segment(
                (a, b),
                self.routing[layer],
                net,
                h as f64,
                None,
                &mut |_| false,
            )
            .is_ok()
    }

    /// Short through-package paths get a chance before a nearby route
    /// blocks them. Existing copper and keepouts still have full authority.
    fn package_link(&self, wire: Wire) -> Option<Run> {
        let pair = (
            TerminalId(wire.a.min(wire.b)),
            TerminalId(wire.a.max(wire.b)),
        );
        if !self.problem.package_pairs.contains(&pair) || self.areas.contains_key(&wire.net) {
            return None;
        }
        let a = &self.problem.terminals[wire.a];
        let b = &self.problem.terminals[wire.b];
        let (LayerScope::Only(la), LayerScope::Only(lb)) = (&a.layers, &b.layers) else {
            return None;
        };
        if la.len() != 1 || la != lb {
            return None;
        }
        let layer = self
            .routing
            .iter()
            .position(|&i| self.problem.copper_layers[i] == la[0])?;
        if !self.layer_allowed(wire.net, layer) {
            return None;
        }
        let width = self.width_of(wire.net);
        let half = width.to_nm() / 2;
        let inside = |p: P| {
            [self.problem.region, self.net_region(wire.net)]
                .into_iter()
                .flatten()
                .all(|region| region.contains(p.to_point(), Length::new(half + 1)))
        };
        let (start, end) = (P::from(a.position), P::from(b.position));
        if start == end || !inside(start) || !inside(end) {
            return None;
        }
        let clear = |p, q| self.check_segment_strict(p, q, layer, wire.net, half);
        let points = if is_octilinear(start, end) {
            if !clear(start, end) {
                return None;
            }
            vec![start, end]
        } else {
            let turn = escape_elbows(start, end)
                .into_iter()
                .find(|&p| inside(p) && clear(start, p) && clear(p, end))?;
            vec![start, turn, end]
        };
        if self.toll_nm(wire.net, layer, &points) > 0 {
            return None;
        }
        Some(Run {
            layer,
            width,
            points,
        })
    }

    /// Tries to route a wire. Returns the wires of ripped routes (soft mode)
    /// along with the outcome.
    fn try_route(
        &mut self,
        w: usize,
        soft: bool,
        frontier: &mut Vec<FrontierSample>,
        cancelled: &dyn Fn() -> bool,
    ) -> (Result<(), UnroutedReason>, Vec<usize>) {
        self.try_route_inner(w, soft, frontier, cancelled, None)
    }

    fn try_route_inner(
        &mut self,
        w: usize,
        soft: bool,
        frontier: &mut Vec<FrontierSample>,
        cancelled: &dyn Fn() -> bool,
        cleanup: Option<Cleanup>,
    ) -> (Result<(), UnroutedReason>, Vec<usize>) {
        let optimize = cleanup.is_some();
        let same_layer = cleanup == Some(Cleanup::SingleLayer);
        debug_assert!(!optimize || !soft);
        if !soft {
            frontier.clear();
        }
        let wire = self.wires[w];
        if !soft && let Some(run) = self.package_link(wire) {
            self.commit(
                w,
                vec![run],
                Vec::new(),
                Ep::Terminal(wire.a, PadStub::default()),
                Ep::Terminal(wire.b, PadStub::default()),
            );
            self.stats.package_links += 1;
            return (Ok(()), Vec::new());
        }
        let width = self.width_of(wire.net);
        let h = width.to_nm() / 2;
        let clearance = self.clearance_of(wire.net);
        self.ensure_trace_map(h, clearance);
        self.ensure_via_map(clearance);
        let comps = self.components();
        let negotiated = self.problem.rules.negotiated;
        let sources = self.anchors(&comps, comps[wire.a], soft && negotiated, &wire, h);
        let targets = self.anchors(&comps, comps[wire.b], soft && negotiated, &wire, h);
        if sources.is_empty() || targets.is_empty() {
            return (Err(UnroutedReason::NoAccess), Vec::new());
        }
        // The smaller frontier can be a single pad in a crowded row.
        // Launch there before a large tree fills the search budget trying
        // to enter that pad. Count live anchors after every displacement.
        let reverse = negotiated
            && self.problem.rules.order == RoutingOrder::ConstrainedFirst
            && targets.len() < sources.len();
        let (origin, destination) = if reverse {
            (&targets, &sources)
        } else {
            (&sources, &targets)
        };
        let mut source_list: Vec<(u32, u32)> = origin.iter().map(|(n, (c, _))| (*n, *c)).collect();
        source_list.sort_unstable();
        let target_costs: HashMap<u32, u32> =
            destination.iter().map(|(n, (c, _))| (*n, *c)).collect();
        // A single-layer bypass needs a common layer. Ignore starts
        // on other layers instead of searching them up to the budget.
        if same_layer {
            let cells = self.grid.cells();
            let target_layers = target_costs
                .keys()
                .fold(0u64, |mask, &node| mask | (1 << (node as usize / cells)));
            source_list.retain(|(node, _)| target_layers & (1 << (*node as usize / cells)) != 0);
            if source_list.is_empty() {
                return (Err(UnroutedReason::NoPath), Vec::new());
            }
        }
        let map = &self.trace_maps[&(h, clearance)];
        let via_map = &self.via_maps[&clearance];
        let mut via_layers = 0u64;
        if !self
            .problem
            .rules
            .no_vias
            .contains(&self.nets[wire.net as usize])
        {
            for layer in 0..self.routing.len() {
                if self.layer_allowed(wire.net, layer) {
                    via_layers |= 1 << layer;
                }
            }
        }
        // A lower tier cannot rip up critical routes. In escape recovery
        // make that restriction visible to both A* and its reverse probe.
        // Rasterize the actual items because overlapping inflated routes
        // may have lost their individual owners in the merged map.
        let mut fixed_traces = std::borrow::Cow::Borrowed(map.fixed.as_slice());
        let mut fixed_vias = std::borrow::Cow::Borrowed(via_map.fixed.as_slice());
        let protect_priority = !self.problem.rules.critical_nets.is_empty()
            && !self.is_critical(wire.net)
            && (negotiated || (self.problem.rules.pad_escape && self.problem.rules.detour_search));
        if soft && (negotiated || protect_priority) {
            for item in self.items.iter().filter(|item| {
                let Some(id) = item.route else {
                    return false;
                };
                (protect_priority && self.is_critical(item.net))
                    || (negotiated
                        && self.routes[id].as_ref().is_some_and(|route| {
                            self.rip_count[route.wire] >= self.problem.rules.max_rip_ups
                        }))
            }) {
                rasterize_trace_item(
                    &self.grid,
                    fixed_traces.to_mut(),
                    &self.layer_bits,
                    item,
                    h as f64,
                    nm(clearance),
                );
                rasterize_via_item(&self.grid, fixed_vias.to_mut(), item, nm(clearance));
            }
        }
        let area = self.areas.get(&wire.net);
        if let Some(area) = area {
            area.confine(fixed_traces.to_mut());
        }
        // A final exact retry must not inherit a coarse preference.
        let guide = self
            .plan
            .as_ref()
            .filter(|_| !self.exact_edges)
            .and_then(|p| p.guide(wire, w));
        let query = Query {
            exposure: self.exposure.as_deref(),
            reference: self
                .reference
                .as_ref()
                .and_then(|g| g.cost(self.nets[wire.net as usize])),
            pours: self.pours.as_ref().map(|p| p.cost(wire.net)),
            lane: area.and_then(corridors::Area::costs),
            guide: guide.as_ref(),
            edges: self.exact_edges.then(|| {
                crate::search::Edges::new(&map.guard, &self.items, &self.routing, wire.net, h)
            }),
            grid: &self.grid,
            layers: self.routing.len(),
            via_layers: if !same_layer && via_layers.count_ones() > 1 {
                via_layers
            } else {
                0
            },
            trace_fixed: &fixed_traces,
            trace_routes: &map.routes,
            via_fixed: &fixed_vias,
            via_routes: &via_map.routes,
            region: self.net_region(wire.net).map(|region| {
                (
                    region,
                    Length::new(h + 1),
                    Length::new(self.rules.via_radius.ceil() as i64),
                )
            }),
            owner: owner_of(wire.net),
            via_cost: if optimize {
                self.via_cost.saturating_mul(4)
            } else {
                self.via_cost
            },
            bend_cost: self.bend_cost,
            factors: &self.factors,
            soft,
            congestion: self
                .congestion
                .as_ref()
                .filter(|history| soft && history.used_tiles() > 0),
            sources: &source_list,
            targets: &target_costs,
        };
        self.stats.searches += 1;
        self.stats.reversed_searches += usize::from(reverse);
        let collect =
            self.problem.rules.search_evidence && !soft && !optimize && self.exits.is_empty();
        let result = if optimize {
            self.search.optimize(&query, cancelled)
        } else if area.is_some() && !soft {
            self.search.cheapest(&query, cancelled)
        } else {
            self.search.run(&query, collect, cancelled)
        };
        let retry = !optimize
            && self.problem.rules.detour_search
            && !soft
            && matches!(result, Err(SearchFailure::Budget));
        let result = if retry {
            self.stats.detour_searches += 1;
            self.search
                .retry_around_obstacles(&query, collect, cancelled)
        } else {
            result
        };
        if let Some(edges) = &query.edges {
            let (checked, reused) = edges.counts();
            self.stats.edge_checks += checked;
            self.stats.edge_cache_hits += reused;
        }
        let mut found = match result {
            Ok(path) => path,
            Err(failure) => {
                if collect && failure != SearchFailure::Cancelled {
                    self.collect_frontier(wire.net, h, frontier);
                }
                let reason = match failure {
                    SearchFailure::Exhausted => UnroutedReason::NoPath,
                    SearchFailure::DisconnectedGrid => UnroutedReason::DisconnectedGrid,
                    SearchFailure::Budget => UnroutedReason::SearchBudget,
                    SearchFailure::Cancelled => UnroutedReason::Cancelled,
                };
                return (Err(reason), Vec::new());
            }
        };

        // All subsequent operations, including attachment checks and neck
        // widths at each end, use the caller's original terminal order.
        if reverse {
            found.nodes.reverse();
        }
        // Path to runs.
        let cells = self.grid.cells() as u32;
        let (Some(&first), Some(&last)) = (found.nodes.first(), found.nodes.last()) else {
            return (Err(UnroutedReason::GeometryRejected), Vec::new());
        };
        let start = sources[&first].1;
        let end = targets[&last].1;
        let mut runs: Vec<Run> = Vec::new();
        let mut vias = Vec::new();
        for &node in &found.nodes {
            let layer = (node / cells) as usize;
            let p = self.grid.point((node % cells) as usize);
            match runs.last_mut() {
                Some(run) if run.layer == layer => run.points.push(p),
                Some(_) => {
                    vias.push(p);
                    runs.push(Run {
                        layer,
                        width,
                        points: vec![p],
                    });
                }
                None => runs.push(Run {
                    layer,
                    width,
                    points: vec![p],
                }),
            }
        }
        for (endpoint, front) in [(start, true), (end, false)] {
            if let Ep::Terminal(t, stub) = endpoint {
                if let Some(exit) = self.exits.get(&t) {
                    exit.attach(&mut runs, &mut vias, front);
                } else {
                    attach_pad_stub(
                        &mut runs,
                        self.problem.terminals[t].position.into(),
                        stub,
                        front,
                    );
                }
            }
        }
        for run in &mut runs {
            merge_collinear(&mut run.points);
        }

        // Soft mode: rip up the routes in the way.
        let mut ripped = Vec::new();
        let mut contested = Vec::new();
        if soft {
            let mut conflicts = BTreeSet::new();
            let mut collect = |route: RouteId| {
                conflicts.insert(route);
                true
            };
            let mut ok = true;
            for run in &runs {
                for pair in run.points.windows(2) {
                    ok &= self
                        .items
                        .check_segment(
                            (pair[0], pair[1]),
                            self.routing[run.layer],
                            wire.net,
                            run.half_width() as f64,
                            None,
                            &mut collect,
                        )
                        .is_ok();
                }
            }
            for &v in &vias {
                ok &= self
                    .items
                    .check_via(v, wire.net, None, &mut collect)
                    .is_ok();
            }
            if !ok {
                return (Err(UnroutedReason::GeometryRejected), ripped);
            }
            if conflicts.is_empty() {
                return (Err(UnroutedReason::NoRipUpConflict), ripped);
            }
            let mut retained = self.include_dependents(&mut conflicts);
            if !self.attached(&mut retained, &conflicts, start, wire.a)
                || !self.attached(&mut retained, &conflicts, end, wire.b)
            {
                return (Err(UnroutedReason::AttachmentRemoved), ripped);
            }
            let max = self.problem.rules.max_rip_ups;
            let locked = conflicts.iter().any(|&id| {
                self.routes[id]
                    .as_ref()
                    .is_some_and(|r| self.rip_count[r.wire] >= max)
            });
            if !self.is_critical(wire.net)
                && conflicts.iter().any(|&id| {
                    self.routes[id]
                        .as_ref()
                        .is_some_and(|route| self.is_critical(route.net))
                })
            {
                return (Err(UnroutedReason::ProtectedRoute), ripped);
            }
            if locked {
                return (Err(UnroutedReason::RipUpLimit), ripped);
            }
            if self.problem.rules.congestion_history {
                // Learn only after the exact check found generated copper to
                // remove. The search maps locate contention along that path.
                let history = self
                    .congestion
                    .get_or_insert_with(|| Congestion::new(self.grid, self.routing.len()));
                let routes = &self.trace_maps[&(h, clearance)].routes;
                for &node in &found.nodes {
                    if !usable(routes[node as usize], owner_of(wire.net)) {
                        contested
                            .push(history.tile((node / cells) as usize, (node % cells) as usize));
                    }
                }
                for pair in found.nodes.windows(2) {
                    let cell = (pair[0] % cells) as usize;
                    if pair[0] / cells != pair[1] / cells
                        && !usable(self.via_maps[&clearance].routes[cell], owner_of(wire.net))
                    {
                        contested.push(history.via_tile(cell));
                    }
                }
            }
            self.rip_up(conflicts, &mut ripped);
        }

        // Shortcuts along 45° lines.
        for run in &mut runs {
            let h = run.half_width();
            let pts = &run.points;
            if pts.len() <= 2 {
                continue;
            }
            let mut out = vec![pts[0]];
            let mut i = 0;
            while i < pts.len() - 1 {
                let mut next = i + 1;
                for j in (i + 2..pts.len()).rev() {
                    if is_octilinear(pts[i], pts[j])
                        && self.reference_cost(wire.net).is_none_or(|cost| {
                            let direct = cost.segment(run.layer, pts[i], pts[j]);
                            direct == 0
                                || direct
                                    <= pts[i..=j]
                                        .windows(2)
                                        .map(|p| cost.segment(run.layer, p[0], p[1]))
                                        .sum()
                        })
                        && self.pours.as_ref().is_none_or(|pours| {
                            let cost = pours.cost(wire.net);
                            let direct = cost.trace_nm(run.layer, &[pts[i], pts[j]]);
                            direct == 0 || direct <= cost.trace_nm(run.layer, &pts[i..=j])
                        })
                        && self.areas.get(&wire.net).is_none_or(|area| {
                            area.allows_shortcut(run.layer, [pts[i], pts[j]], &pts[i..=j])
                        })
                        && self.check_segment_strict(pts[i], pts[j], run.layer, wire.net, h)
                    {
                        next = j;
                        break;
                    }
                }
                out.push(pts[next]);
                i = next;
            }
            run.points = out;
            merge_collinear(&mut run.points);
        }

        // Exact verification.
        let ok_segments = runs.iter().all(|run| {
            run.points.windows(2).all(|pair| {
                self.check_segment_strict(pair[0], pair[1], run.layer, wire.net, run.half_width())
            })
        });
        let ok_vias = vias.iter().all(|&v| {
            self.items
                .check_via(v, wire.net, None, &mut |_| false)
                .is_ok()
        });
        let min_via_distance = self.rules.drill_clearance + 2.0 * self.rules.via_drill_radius;
        let ok_own_vias = vias.iter().enumerate().all(|(i, a)| {
            vias[i + 1..].iter().all(|b| {
                let (dx, dy) = ((a.x - b.x) as f64, (a.y - b.y) as f64);
                (dx * dx + dy * dy).sqrt() >= min_via_distance
            })
        });
        if !(ok_segments && ok_vias && ok_own_vias) {
            return (Err(UnroutedReason::GeometryRejected), ripped);
        }

        self.commit(w, runs, vias, start, end);
        if !contested.is_empty()
            && let Some(history) = &mut self.congestion
        {
            let previous = history.used_tiles();
            history.record(contested);
            self.stats.congestion_tiles += history.used_tiles() - previous;
        }
        (Ok(()), ripped)
    }

    fn collect_frontier(&self, net: u32, half_width: i64, out: &mut Vec<FrontierSample>) {
        let cells = self.grid.cells();
        for step in self.search.frontier() {
            let from = self.grid.point(step.from % cells);
            let to = self.grid.point(step.to % cells);
            let copper = self.routing[step.to / cells];
            let via_site = step.via && step.from == step.to;
            let radius = if via_site {
                self.rules.via_radius.ceil() as i64
            } else {
                half_width + 1
            };
            let blocker = if [self.problem.region, self.net_region(net)]
                .into_iter()
                .flatten()
                .any(|r| !r.contains(to.to_point(), Length::new(radius)))
            {
                Some(FrontierBlocker::RegionBoundary)
            } else {
                let mut allow_generated = |_| !step.generated;
                let hit = if via_site {
                    self.items.check_via(to, net, None, &mut allow_generated)
                } else {
                    self.items.check_segment(
                        (from, to),
                        copper,
                        net,
                        half_width as f64,
                        None,
                        &mut allow_generated,
                    )
                };
                match hit {
                    Err(Violation::Static(index)) if !step.generated => {
                        Some(FrontierBlocker::Existing(
                            index.map_or(crate::AccessBlocker::BoardEdge, |i| self.blocker(i)),
                        ))
                    }
                    Err(Violation::Route(id)) => {
                        self.routes[id]
                            .as_ref()
                            .map(|route| FrontierBlocker::Generated {
                                request: self.wires[route.wire].request,
                                net: self.nets[route.net as usize],
                            })
                    }
                    _ => None,
                }
            };
            out.push(FrontierSample {
                layer: self.problem.copper_layers[copper],
                from: from.to_point(),
                to: to.to_point(),
                via: step.via,
                generated: step.generated,
                blocker,
                clearance_shift: None,
            });
        }
    }

    // Only spend time finding local moves for samples on final failures.
    fn final_frontier(&self, net: u32, samples: &[FrontierSample]) -> Vec<FrontierSample> {
        use crate::AccessBlocker;
        let mut result = samples.to_vec();
        for entry in &mut result {
            let Some(FrontierBlocker::Existing(object)) = entry.blocker else {
                continue;
            };
            let index = self.edge_count
                + match object {
                    AccessBlocker::BoardEdge => continue,
                    AccessBlocker::Obstacle(i) => i,
                    AccessBlocker::Hole(i) => self.problem.obstacles.len() + i,
                    AccessBlocker::Terminal(t) => {
                        self.problem.obstacles.len() + self.problem.holes.len() + t.0
                    }
                };
            let site = entry.via && entry.from == entry.to;
            entry.clearance_shift = self
                .items
                .clearance_shift(
                    index,
                    net,
                    [entry.from.into(), entry.to.into()],
                    (!site).then_some(self.width_of(net).to_nm() / 2),
                    self.grid,
                )
                .map(P::to_point);
        }
        result
    }

    /// Trace taps cannot move, including taps into a different run of a route.
    fn trace_parents(&self) -> BTreeSet<RouteId> {
        self.routes
            .iter()
            .flatten()
            .flat_map(|r| [r.start, r.end])
            .filter_map(|ep| match ep {
                Ep::Route {
                    route,
                    layer: Some(_),
                    ..
                } => Some(route),
                _ => None,
            })
            .collect()
    }

    /// Final refinements run after raster search. Make each new outline
    /// visible to the exact checker before the next change.
    fn reindex_route(&mut self, id: RouteId, route: &mut RouteState) {
        for item in route.items.drain(..) {
            self.items.remove(item);
        }
        for item in self.route_items(id, route.net, &route.runs, &route.vias) {
            route.items.push(self.items.insert(item));
        }
    }

    fn route_items(&self, id: RouteId, net: u32, runs: &[Run], vias: &[P]) -> Vec<Item> {
        let r = self.rules;
        let clearance = self.items.clearance(net);
        let mut new_items = Vec::new();
        for run in runs {
            let hw = run.half_width() as f64;
            for pair in run.points.windows(2) {
                new_items.push(Item {
                    core: Core::Segment(pair[0], pair[1]),
                    net,
                    layers: self.layer_bits[run.layer],
                    copper_clearance: Some(clearance),
                    trace_keep: Some(hw + clearance),
                    trace_margin: nm(self.problem.rules.copper_margin),
                    via_keep_other: Some(hw + clearance + r.via_radius),
                    via_keep_own: None,
                    route: Some(id),
                });
            }
        }
        let drill_keep = r.drill_clearance + 2.0 * r.via_drill_radius;
        for &v in vias {
            new_items.push(Item {
                core: Core::Point(v),
                net,
                layers: self.all_bits,
                copper_clearance: Some(clearance),
                trace_keep: Some(r.via_radius + clearance),
                trace_margin: 0.0,
                via_keep_other: Some(2.0 * r.via_radius + clearance),
                via_keep_own: Some(drill_keep),
                route: Some(id),
            });
        }
        for window in &self.vacant_masks {
            if self.exposes(window, runs, vias) {
                new_items.push(Item {
                    net,
                    route: Some(id),
                    ..window.clone()
                });
            }
        }
        new_items
    }

    fn commit(&mut self, w: usize, runs: Vec<Run>, vias: Vec<P>, start: Ep, end: Ep) {
        let id = self.routes.len();
        let net = self.wires[w].net;
        let new_items = self.route_items(id, net, &runs, &vias);
        let mut indices = Vec::new();
        for item in new_items {
            for (&(mh, clearance), map) in &mut self.trace_maps {
                map.mark_trace(
                    &self.grid,
                    &self.layer_bits,
                    &item,
                    mh as f64,
                    nm(clearance),
                );
            }
            for (&clearance, map) in &mut self.via_maps {
                rasterize_via_item(&self.grid, &mut map.routes, &item, nm(clearance));
            }
            indices.push(self.items.insert(item));
        }
        let clear = self.clearance_of(net);
        if let Some(guide) = &mut self.reference {
            guide.add(self.nets[net as usize], &runs, &vias, clear.to_nm());
        }
        self.routes.push(Some(RouteState {
            wire: w,
            net,
            runs,
            vias,
            start,
            end,
            items: indices,
        }));
        self.wire_route[w] = Some(id);
    }

    /// Rebuild the connectivity proof in insertion order. Every branch
    /// starts on an existing terminal or on an earlier route. It may attach
    /// far from its requested endpoint, even directly to a different pad.
    /// Drop it if removing a bridge invalidates either attachment.
    fn include_dependents(&self, removed: &mut BTreeSet<RouteId>) -> Vec<usize> {
        let mut components = self.fixed_components.clone();
        for (id, route) in self.routes.iter().enumerate() {
            let Some(r) = route else { continue };
            if removed.contains(&id) {
                continue;
            }
            let w = self.wires[r.wire];
            if self.attached(&mut components, removed, r.start, w.a)
                && self.attached(&mut components, removed, r.end, w.b)
            {
                connect(&mut components, w.a, w.b);
            } else {
                removed.insert(id);
            }
        }
        components
    }

    fn attached(
        &self,
        components: &mut [usize],
        removed: &BTreeSet<RouteId>,
        ep: Ep,
        terminal: usize,
    ) -> bool {
        let other = match ep {
            Ep::Terminal(index, _) => index,
            Ep::Route { route, .. } => {
                if removed.contains(&route) {
                    return false;
                }
                let Some(parent) = self.routes[route].as_ref() else {
                    return false;
                };
                self.wires[parent.wire].a
            }
        };
        representative(components, other) == representative(components, terminal)
    }

    /// Remove one validated set and rebuild the occupancy maps only once.
    fn rip_up(&mut self, ids: BTreeSet<RouteId>, ripped: &mut Vec<usize>) {
        for id in ids {
            let Some(route) = self.routes[id].take() else {
                continue;
            };
            for &index in &route.items {
                self.items.remove(index);
            }
            self.wire_route[route.wire] = None;
            self.rip_count[route.wire] += 1;
            self.stats.rip_ups += 1;
            ripped.push(route.wire);
        }
        self.rebuild_route_maps();
    }

    fn rebuild_route_maps(&mut self) {
        if let Some(guide) = &mut self.reference {
            guide.reset();
            for route in self.routes.iter().flatten() {
                let id = self.nets[route.net as usize];
                let rules = &self.problem.rules;
                guide.add(
                    id,
                    &route.runs,
                    &route.vias,
                    rules.guarded(rules.clearance_of(&id)).to_nm(),
                );
            }
        }
        for map in self.via_maps.values_mut() {
            map.routes.fill(0);
        }
        for map in self.trace_maps.values_mut() {
            map.routes.iter_mut().for_each(|c| *c = 0);
        }
        for item in self.items.iter().filter(|i| i.route.is_some()) {
            for (&(mh, clearance), map) in &mut self.trace_maps {
                map.mark_trace(&self.grid, &self.layer_bits, item, mh as f64, nm(clearance));
            }
            for (&clearance, map) in &mut self.via_maps {
                rasterize_via_item(&self.grid, &mut map.routes, item, nm(clearance));
            }
        }
    }

    /// Final safety net: re-verifies every route against everything else.
    fn verify_all(&mut self, failures: &mut [AttemptFailures]) {
        loop {
            let bad = self.routes.iter().enumerate().find_map(|(id, r)| {
                let r = r.as_ref()?;
                let ok_seg = r.runs.iter().all(|run| {
                    run.points.windows(2).all(|pair| {
                        self.items
                            .check_segment(
                                (pair[0], pair[1]),
                                self.routing[run.layer],
                                r.net,
                                run.half_width() as f64,
                                Some(id),
                                &mut |_| false,
                            )
                            .is_ok()
                    })
                });
                let ok_via = r.vias.iter().all(|&v| {
                    self.items
                        .check_via(v, r.net, Some(id), &mut |_| false)
                        .is_ok()
                });
                (!(ok_seg && ok_via)).then_some(id)
            });
            match bad {
                Some(id) => {
                    let mut ripped = Vec::new();
                    let mut removed = BTreeSet::from([id]);
                    self.include_dependents(&mut removed);
                    self.rip_up(removed, &mut ripped);
                    // Rip-up removes the rejected route first, then its attachments.
                    for (i, wire) in ripped.into_iter().enumerate() {
                        failures[wire].strict = Some(if i == 0 {
                            UnroutedReason::GeometryRejected
                        } else {
                            UnroutedReason::AttachmentRemoved
                        });
                    }
                }
                None => break,
            }
        }
    }

    fn is_critical(&self, net: u32) -> bool {
        self.problem
            .rules
            .critical_nets
            .contains(&self.nets[net as usize])
    }

    /// Rank marked pads by exclusive and total grid entries on the initial
    /// board. With pad escape enabled count only exterior entries.
    fn pad_access_pressure(&mut self) -> BTreeMap<usize, (usize, usize)> {
        let terminals: BTreeMap<_, _> = self
            .wires
            .iter()
            .flat_map(|w| [(w.a, w.net), (w.b, w.net)])
            .filter(|&(t, _)| self.problem.pad_terminals.contains(&TerminalId(t)))
            .collect();
        let mut owners = HashMap::new();
        let mut entries = Vec::with_capacity(terminals.len());
        for (t, net) in terminals {
            let h = self.width_of(net).to_nm() / 2;
            self.ensure_trace_map(h, self.clearance_of(net));
            let nodes: Vec<_> = self
                .terminal_access(t, net, h)
                .into_iter()
                .filter(|a| !self.problem.rules.pad_escape || a.escape)
                .map(|a| a.node)
                .collect();
            for &node in &nodes {
                let owner = owners.entry(node).or_insert(Some(net));
                if *owner != Some(net) {
                    *owner = None;
                }
            }
            entries.push((t, net, nodes));
        }
        entries
            .into_iter()
            .map(|(t, net, nodes)| {
                let exclusive = nodes.iter().filter(|n| owners[n] == Some(net)).count();
                (t, (exclusive, nodes.len()))
            })
            .collect()
    }

    fn run_pass(
        mut self,
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
        reservations: Vec<Item>,
    ) -> (RoutingResult, bool) {
        let problem = self.problem;
        self.plan_sketches(stop);
        let policy = match problem.rules.order {
            RoutingOrder::Auto if problem.rules.pad_escape => RoutingOrder::ConstrainedFirst,
            RoutingOrder::Auto => RoutingOrder::ShortestFirst,
            explicit => explicit,
        };
        let pressure = if policy == RoutingOrder::ConstrainedFirst {
            self.pad_access_pressure()
        } else {
            BTreeMap::new()
        };
        let mut order: Vec<usize> = (0..self.wires.len()).collect();
        let rank = |w: &Wire| {
            let (a, b) = (
                P::from(problem.terminals[w.a].position),
                P::from(problem.terminals[w.b].position),
            );
            let (dx, dy) = ((a.x - b.x) as f64, (a.y - b.y) as f64);
            let access = |t| {
                pressure
                    .get(&t)
                    .copied()
                    .unwrap_or((usize::MAX, usize::MAX))
            };
            (
                !self.is_critical(w.net),
                self.package_link(*w).is_none(),
                access(w.a).min(access(w.b)),
                (dx * dx + dy * dy).sqrt(),
            )
        };
        let ranks: Vec<_> = self.wires.iter().map(rank).collect();
        order.sort_by(|&x, &y| {
            let (critical_x, local_x, access_x, length_x) = ranks[x];
            let (critical_y, local_y, access_y, length_y) = ranks[y];
            critical_x
                .cmp(&critical_y)
                .then_with(|| {
                    self.reference_signal(self.wires[y].net)
                        .cmp(&self.reference_signal(self.wires[x].net))
                })
                .then_with(|| local_x.cmp(&local_y))
                .then_with(|| access_x.cmp(&access_y))
                .then_with(|| match policy {
                    RoutingOrder::LongestFirst => length_y.total_cmp(&length_x),
                    _ => length_x.total_cmp(&length_y),
                })
                .then_with(|| x.cmp(&y))
        });

        // Preserve the exact order computed on the original board. Temporary
        // via sites only affect geometry during the critical tier.
        let mut reserved: Vec<_> = reservations
            .into_iter()
            .map(|item| self.items.insert(item))
            .collect();
        if !reserved.is_empty() {
            self.trace_maps.clear();
            self.via_maps.clear();
        }
        let mut failures = vec![AttemptFailures::default(); self.wires.len()];
        if policy == RoutingOrder::Regional {
            match regions::Plan::build(&mut self, stop) {
                ControlFlow::Continue(plan) => self.plan = plan,
                ControlFlow::Break(()) => return (self.into_result(&failures, true), true),
            }
        }
        let mut soft_tries = vec![0u32; self.wires.len()];
        // A newly displaced wire can immediately evict the same neighbor
        // again. Keep the remaining attempts for transactional repair, where
        // each restored connection stays pinned until its neighbors return.
        let max = if policy == RoutingOrder::DeferredRepair {
            self.problem.rules.max_rip_ups.min(1)
        } else {
            self.problem.rules.max_rip_ups
        };
        let mut queue: VecDeque<usize> = order.iter().copied().collect();
        let mut failed = Vec::new();
        let mut cancelled = false;
        let mut entered = [false; 2];
        while let Some(w) = queue.pop_front() {
            if stop() || self.report(progress).is_break() {
                cancelled = true;
                break;
            }
            if !reserved.is_empty() && !self.is_critical(self.wires[w].net) {
                for index in reserved.drain(..) {
                    self.items.remove(index);
                }
                self.trace_maps.clear();
                self.via_maps.clear();
            }
            let critical = self.is_critical(self.wires[w].net);
            if !std::mem::replace(&mut entered[usize::from(critical)], true)
                && ((!problem.pair_preferences.is_empty()
                    && self.seed_pairs(critical, stop).is_break())
                    || (policy == RoutingOrder::JointEscapes
                        && self
                            .joint_escapes(&order, critical, progress, stop)
                            .is_break()))
            {
                cancelled = true;
                break;
            }
            if self.wire_route[w].is_some() || self.is_connected(w) {
                continue;
            }
            let state = (w, self.routes.len(), self.stats.rip_ups);
            match self.try_route(w, false, &mut failures[w].frontier, stop).0 {
                Ok(()) => {
                    failures[w] = AttemptFailures::default();
                    continue;
                }
                Err(UnroutedReason::NoAccess) if !problem.rules.negotiated => {
                    failures[w].strict = Some(UnroutedReason::NoAccess);
                    failed.push(state);
                    continue;
                }
                Err(UnroutedReason::Cancelled) => {
                    cancelled = true;
                    break;
                }
                Err(reason) => failures[w].strict = Some(reason),
            }
            if soft_tries[w] < max {
                soft_tries[w] += 1;
                let (outcome, ripped) = self.try_route(w, true, &mut failures[w].frontier, stop);
                if problem.rules.negotiated {
                    for displaced in ripped.into_iter().rev() {
                        queue.push_front(displaced);
                    }
                } else {
                    queue.extend(ripped);
                }
                match outcome {
                    Ok(()) => {
                        failures[w] = AttemptFailures::default();
                        continue;
                    }
                    Err(UnroutedReason::Cancelled) => {
                        cancelled = true;
                        break;
                    }
                    Err(reason) => failures[w].soft = Some(reason),
                }
            }
            failed.push(state);
        }
        // Retry failed wires once, the situation may have changed.
        if !cancelled {
            for &(w, commits, removals) in &failed {
                // Both counters are monotone. With no change since the
                // strict attempt its deterministic search would be identical.
                if commits == self.routes.len() && removals == self.stats.rip_ups {
                    continue;
                }
                if stop() || self.report(progress).is_break() {
                    cancelled = true;
                    break;
                }
                if self.wire_route[w].is_none() && !self.is_connected(w) {
                    match self.try_route(w, false, &mut failures[w].frontier, stop).0 {
                        Ok(()) => failures[w] = AttemptFailures::default(),
                        Err(UnroutedReason::Cancelled) => {
                            cancelled = true;
                            break;
                        }
                        Err(reason) => failures[w].strict = Some(reason),
                    }
                }
            }
        }
        if !cancelled && problem.rules.negotiated {
            cancelled = self.negotiate(&mut failures, progress, stop).is_break()
                || self.finish_edges(&mut failures, progress, stop).is_break();
        }
        if !cancelled && problem.rules.optimize_vias && self.connected_all() {
            cancelled = self.minimize_vias(progress, stop).is_break();
        }
        if !cancelled && (problem.rules.negotiated || !problem.sketches.is_empty()) {
            self.straighten_launches(stop);
        }
        if !cancelled {
            self.restore_widths(stop);
        }
        self.verify_all(&mut failures);
        if !cancelled {
            self.explain_sketches(stop);
        }
        (self.into_result(&failures, cancelled), cancelled)
    }

    fn report(&self, progress: &mut dyn FnMut(Progress) -> ControlFlow<()>) -> ControlFlow<()> {
        let comps = self.components();
        let connected = self
            .wires
            .iter()
            .filter(|w| comps[w.a] == comps[w.b])
            .count();
        progress(Progress {
            connected,
            total: self.wires.len(),
            searches: self.stats.searches,
        })
    }

    fn into_result(self, failures: &[AttemptFailures], cancelled: bool) -> RoutingResult {
        let copper = &self.problem.copper_layers;
        let layer_of = |l: usize| copper[self.routing[l]];
        let rules = &self.problem.rules;
        let mut routes: Vec<Route> = Vec::new();
        for route in self.routes.iter().flatten() {
            let wire = self.wires[route.wire];
            let own_via = |p: P| route.vias.contains(&p);
            let endpoint = |ep: Ep| match ep {
                Ep::Terminal(t, _) => Endpoint::Terminal(TerminalId(t)),
                Ep::Route { layer: None, p, .. } => Endpoint::Via(p.to_point()),
                Ep::Route { p, .. } if own_via(p) => Endpoint::Via(p.to_point()),
                Ep::Route {
                    layer: Some(l), p, ..
                } => Endpoint::Junction {
                    layer: layer_of(l),
                    position: p.to_point(),
                },
            };
            let segments = route
                .runs
                .iter()
                .flat_map(|run| {
                    run.points.windows(2).map(move |pair| Segment {
                        layer: layer_of(run.layer),
                        start: pair[0].to_point(),
                        end: pair[1].to_point(),
                        width: run.width,
                    })
                })
                .collect();
            routes.push(Route {
                request: wire.request,
                net: self.nets[wire.net as usize],
                terminals: (TerminalId(wire.a), TerminalId(wire.b)),
                start: endpoint(route.start),
                end: endpoint(route.end),
                segments,
                vias: route
                    .vias
                    .iter()
                    .map(|v| Via {
                        position: v.to_point(),
                        drill: rules.via_drill,
                        diameter: rules.via_diameter,
                    })
                    .collect(),
            });
        }
        split_at_junctions(&mut routes);

        let comps = self.components();
        let unrouted = self
            .wires
            .iter()
            .enumerate()
            .filter(|(_, w)| comps[w.a] != comps[w.b])
            .map(|(i, w)| Unrouted {
                request: w.request,
                net: self.nets[w.net as usize],
                terminals: (TerminalId(w.a), TerminalId(w.b)),
                reason: match failures[i].strict {
                    Some(r) => r,
                    None if cancelled => UnroutedReason::Cancelled,
                    None => UnroutedReason::NotRouted,
                },
                soft_reason: failures[i].soft,
                frontier: if cancelled {
                    failures[i].frontier.clone()
                } else {
                    self.final_frontier(w.net, &failures[i].frontier)
                },
            })
            .collect();
        let paired = self
            .pairs
            .into_iter()
            .filter(|pair| {
                pair.nets.iter().zip(pair.requests).all(|(id, request)| {
                    routes.iter().any(|r| r.net == *id && r.request == request)
                })
            })
            .collect();
        RoutingResult {
            escape_plans: self.escape_plans,
            paired,
            routes,
            unrouted,
            sketches: self.sketch_reports,
            stats: self.stats,
        }
    }
}

fn is_octilinear(a: P, b: P) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    dx == 0 || dy == 0 || dx.abs() == dy.abs()
}

fn attach_pad_stub(runs: &mut Vec<Run>, pos: P, stub: PadStub, at_start: bool) {
    let index = if at_start { 0 } else { runs.len() - 1 };
    let run = &mut runs[index];
    let node = if at_start {
        run.points[0]
    } else {
        *run.points.last().unwrap()
    };
    if let Some(width) = stub.neck_width {
        let layer = run.layer;
        let mut points = vec![pos];
        points.extend(stub.elbow);
        points.push(node);
        if !at_start {
            points.reverse();
        }
        runs.insert(
            if at_start { 0 } else { index + 1 },
            Run {
                layer,
                width,
                points,
            },
        );
    } else if at_start {
        if let Some(elbow) = stub.elbow {
            run.points.insert(0, elbow);
        }
        if run.points[0] != pos {
            run.points.insert(0, pos);
        }
    } else {
        run.points.extend(stub.elbow);
        if run.points.last() != Some(&pos) {
            run.points.push(pos);
        }
    }
}

/// Both ways to join an off-grid anchor and a grid node with one 45° bend.
fn escape_elbows(a: P, b: P) -> [P; 2] {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let diagonal = dx.abs().min(dy.abs());
    let offset = P::new(dx.signum() * diagonal, dy.signum() * diagonal);
    [
        P::new(a.x + offset.x, a.y + offset.y),
        P::new(b.x - offset.x, b.y - offset.y),
    ]
}

/// Removes duplicate points and interior points of straight lines.
fn merge_collinear(points: &mut Vec<P>) {
    points.dedup();
    if points.len() < 3 {
        return;
    }
    let mut out: Vec<P> = Vec::with_capacity(points.len());
    for &p in points.iter() {
        if out.len() >= 2 {
            let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
            let cross = i128::from(b.x - a.x) * i128::from(p.y - b.y)
                - i128::from(b.y - a.y) * i128::from(p.x - b.x);
            let dot = i128::from(b.x - a.x) * i128::from(p.x - b.x)
                + i128::from(b.y - a.y) * i128::from(p.y - b.y);
            if cross == 0 && dot > 0 {
                out.pop();
            }
        }
        out.push(p);
    }
    *points = out;
}

/// Splits segments at endpoints and vias of the same net lying strictly
/// inside them, so all connections are at segment endpoints.
fn split_at_junctions(routes: &mut [Route]) {
    let mut points: BTreeMap<NetId, Vec<(Option<Layer>, P)>> = BTreeMap::new();
    for route in routes.iter() {
        let list = points.entry(route.net).or_default();
        for s in &route.segments {
            list.push((Some(s.layer), s.start.into()));
            list.push((Some(s.layer), s.end.into()));
        }
        list.extend(route.vias.iter().map(|v| (None, P::from(v.position))));
        // Two same-net trees can meet exactly inside both existing traces.
        // The connecting search then has no segment endpoints of its own.
        // Preserve the tap so the editor can attach all four arms.
        if route.segments.is_empty() {
            for endpoint in [route.start, route.end] {
                if let Endpoint::Junction { layer, position } = endpoint {
                    list.push((Some(layer), position.into()));
                }
            }
        }
    }
    for route in routes.iter_mut() {
        let list = &points[&route.net];
        let mut out = Vec::with_capacity(route.segments.len());
        for s in &route.segments {
            let (a, b) = (P::from(s.start), P::from(s.end));
            let mut cuts: Vec<P> = list
                .iter()
                .filter(|(layer, p)| {
                    layer.is_none_or(|l| l == s.layer)
                        && *p != a
                        && *p != b
                        && crate::geometry::point_on_segment(*p, a, b)
                })
                .map(|(_, p)| *p)
                .collect();
            let d2 = |p: &P| {
                let (dx, dy) = (i128::from(p.x - a.x), i128::from(p.y - a.y));
                dx * dx + dy * dy
            };
            cuts.sort_by_key(d2);
            cuts.dedup();
            let mut prev = a;
            for c in cuts.into_iter().chain([b]) {
                out.push(Segment {
                    start: prev.to_point(),
                    end: c.to_point(),
                    ..*s
                });
                prev = c;
            }
        }
        route.segments = out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Terminal;
    use foilfern_core::types::Uuid;

    #[test]
    fn zero_distance_join_splits_both_existing_trunks_without_adding_copper() {
        let mm = |x: i64, y: i64| Point::from_nm(x * 1_000_000, y * 1_000_000);
        let mut p = RoutingProblem::new(
            vec![vec![mm(0, 0), mm(12, 0), mm(12, 12), mm(0, 12)]],
            vec![Layer::TOP_COPPER, Layer::BOT_COPPER],
            Default::default(),
        );
        let net = Uuid::new_random();
        let [a, b, c, d] = [mm(1, 6), mm(11, 6), mm(6, 1), mm(6, 11)].map(|position| {
            p.add_terminal(Terminal {
                position,
                net,
                layers: LayerScope::single(Layer::TOP_COPPER),
                clearance: None,
                shape: Shape::Circle {
                    center: position,
                    diameter: p.rules.trace_width,
                },
            })
        });
        p.connect(a, b);
        p.connect(c, d);
        p.connect(a, c);
        let mut router = Router::new(&p).unwrap();
        for index in 0..3 {
            router
                .try_route(index, false, &mut Vec::new(), &|| false)
                .0
                .unwrap();
        }
        let result = router.into_result(&vec![AttemptFailures::default(); 3], false);
        assert!(result.is_complete());
        assert_eq!(result.routes.len(), 3);
        assert!(result.routes[2].segments.is_empty());
        let tap = Endpoint::Junction {
            layer: Layer::TOP_COPPER,
            position: mm(6, 6),
        };
        assert_eq!((result.routes[2].start, result.routes[2].end), (tap, tap));
        for route in &result.routes[..2] {
            assert_eq!(route.segments.len(), 2);
            assert_eq!(route.segments[0].end, mm(6, 6));
            assert_eq!(route.segments[1].start, mm(6, 6));
        }
        assert_eq!(
            result
                .segments()
                .map(|s| (s.end - s.start).length().to_nm())
                .sum::<i64>(),
            20_000_000
        );
        assert_eq!(result.vias().count(), 0);
    }

    #[test]
    fn rip_up_removes_indirect_attachments_but_keeps_independent_branches() {
        // A-B is a bridge. A later request B-C was actually drawn from
        // A, because A was already connected to B. Its endpoint is a pad,
        // so checking only direct references to route 0 would miss it.
        let mm = |x: i64, y: i64| Point::from_nm(x * 1_000_000, y * 1_000_000);
        let mut p = RoutingProblem::new(
            vec![vec![mm(0, 0), mm(18, 0), mm(18, 18), mm(0, 18)]],
            vec![Layer::TOP_COPPER],
            Default::default(),
        );
        let net = Uuid::new_random();
        let width = p.rules.trace_width;
        let points = [mm(6, 6), mm(6, 2), mm(10, 6), mm(2, 6), mm(10, 10)];
        let [a, b, c, d, e] = points.map(|position| {
            p.add_terminal(Terminal {
                net,
                position,
                shape: Shape::Circle {
                    center: position,
                    diameter: width,
                },
                layers: LayerScope::All,
                clearance: None,
            })
        });
        p.connect(a, b);
        p.connect(b, c);
        p.connect(a, d);
        p.connect(b, e);
        let mut router = Router::new(&p).unwrap();
        let end = |t: TerminalId| Ep::Terminal(t.0, PadStub::default());
        let path = |i: TerminalId, j: TerminalId| {
            vec![Run {
                width,
                layer: 0,
                points: vec![points[i.0].into(), points[j.0].into()],
            }]
        };
        router.commit(0, path(a, b), vec![], end(a), end(b));
        router.commit(1, path(a, c), vec![], end(a), end(c));
        router.commit(2, path(a, d), vec![], end(a), end(d));
        router.commit(3, path(c, e), vec![], end(c), end(e));
        let mut removed = BTreeSet::from([0]);
        router.include_dependents(&mut removed);
        assert_eq!(removed, BTreeSet::from([0, 1, 3]));
        let mut ripped = Vec::new();
        router.rip_up(removed, &mut ripped);
        assert_eq!(ripped, [0, 1, 3]);
        assert!(router.is_connected(2));
        for w in ripped {
            assert!(!router.is_connected(w));
        }
        let result = router
            .run(&mut |_| ControlFlow::Continue(()), &|| false)
            .unwrap();
        assert!(result.is_complete());
    }
}
