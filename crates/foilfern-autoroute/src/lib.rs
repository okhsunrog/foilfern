//! Built-in autorouter for simple boards (2–4 copper layers, a few dozen
//! nets).
//!
//! This is original code without upstream counterpart (upstream LibrePCB
//! only exports Specctra DSN for external autorouters). It is a pure
//! algorithm on an explicit [`RoutingProblem`]: it does not know the project
//! model. The caller extracts the problem from a board (outline, obstacles,
//! terminals from pads and air wires, design rules) and applies the
//! [`RoutingResult`] as traces and vias.
//!
//! # Algorithm
//!
//! 1. **Setup.** All copper, keepouts, holes and board edges become items
//!    with exact geometry (point/segment/polygon cores plus distances, see
//!    `items`) in an R*-tree ([`rstar`]). Nets given as whole
//!    ([`Connection::Net`]) are split into air wires with the upstream
//!    minimum spanning tree algorithm
//!    ([`AirWiresBuilder`](foilfern_core::algorithm::AirWiresBuilder)).
//! 2. **Grid.** A uniform grid (default pitch 0.1 mm, coarser for large
//!    boards) per routing layer. For each trace width a map marks the nodes
//!    a trace center line must not use: items inflated by clearance + half
//!    width (plus a margin that makes moves between free nodes safe), with
//!    the net that may still use them. A via map does the same for via
//!    centers (clearance + via radius, drill clearances, board edge).
//! 3. **Search.** Air wires are routed in a deterministic order with A* over
//!    `(node, layer, direction)` states: 8 directions (45° routing), bend
//!    costs, no acute angles, preferred layer directions, and vias as layer
//!    changes with a configurable cost. A search runs from all copper already
//!    connected to one terminal (its pads, and earlier routes including
//!    their vias, so T-junctions happen naturally) to the copper connected to
//!    the other one.
//! 4. **Rip-up and reroute.** If no path exists, the search is repeated
//!    with nodes used by other routes passable at a high penalty; the routes
//!    in the way are ripped up (with routes attached to them) and queued
//!    again. A branch may have chosen an existing pad because an earlier
//!    route connected it to the requested terminal. Before removing a
//!    bridge, replay those endpoint dependencies in insertion order. Apply
//!    priority and rip-up limits to the full dependent set. Each wire can
//!    be ripped up only
//!    [`max_rip_ups`](RoutingRules::max_rip_ups) times, which guarantees
//!    termination. Optional congestion history steers later soft searches
//!    away from grid tiles contested by earlier successful rip-ups.
//!    Retry a failed wire after the queue changes copper. With both
//!    pad escape and detour search enabled, one blocked signal may get
//!    a separate pass reserving its pad exit vias during the critical tier.
//!    Retain that pass only if the set of open connections strictly shrinks.
//! 5. **Simplification.** Collinear steps are merged, then points are
//!    removed greedily where a direct 45°/90° segment is free (checked
//!    exactly).
//! 6. **Verification.** Every segment and via is checked against the exact
//!    geometry of all other nets' copper, holes and the board edge before it
//!    is committed, and all routes are checked again at the end. The grid is
//!    only a search structure; no clearance violation is ever produced from
//!    rasterization errors.
//!
//! The router is deterministic: the same problem gives the same result.
//!
//! # Limitations
//!
//! - Through vias only (no blind/buried vias), one via size.
//! - Grid-based: gaps narrower than the grid pitch may be missed, and
//!   off-grid terminals are reached with a short stub from their position.
//! - Joint pair search supports obstacle detours and multiple coordinated
//!   through vias. It remains a bounded search on a lattice.
//! - No via-in-pad, general length tuning or plane connections.

mod congestion;
mod error;
mod geometry;
mod grid;
mod items;
mod problem;
mod result;
mod router;
mod search;

use std::ops::ControlFlow;

pub use error::{Error, Result};
pub use problem::{
    Connection, CorridorLeg, DiagonalPair, Hole, LayerScope, NeckDown, NetId, Obstacle,
    PairPreference, PreferredDirection, ReferencePlane, ReturnPath, RoutingOrder, RoutingProblem,
    RoutingRegion, RoutingRules, Shape, Sketch, SupplyPour, Terminal, TerminalId,
};
pub use result::{
    Endpoint, EscapePlan, EscapeState, FrontierBlocker, FrontierSample, PairTransition,
    PairedRoute, Progress, Route, RoutingResult, RoutingStats, Segment, Shortage, SketchReport,
    Unrouted, UnroutedReason, Via, Wall,
};
pub use router::{
    FilledRegion, PlaneTap, TapLead, coarsened_grid_pitch, plane_taps, plane_taps_for,
};
pub use router::{
    LocalViaBridge, LocalViaSite, PairMeasure, PairPath, PairRefinement, ViaPlaces,
    choose_escape_vias, find_escape_vias, find_local_via, find_spaced_escape_vias, measure_pair,
    refine_pair,
};

/// Centerline distance between two finite segments, rounded down to
/// nanometres for conservative blocker selection. A point is a valid
/// degenerate segment.
pub fn segment_clearance(
    a: [foilfern_core::types::Point; 2],
    b: [foilfern_core::types::Point; 2],
) -> foilfern_core::types::Length {
    foilfern_core::types::Length::new(geometry::segment_segment_distance(
        a[0].into(),
        a[1].into(),
        b[0].into(),
        b[1].into(),
    ) as i64)
}

static_assertions::assert_impl_all!(RoutingProblem: Send, Sync);
static_assertions::assert_impl_all!(RoutingResult: Send, Sync);

/// Routes all connections of the problem.
///
/// Returns an error only for invalid problems; connections which cannot be
/// routed are listed in [`RoutingResult::unrouted`].
pub fn route(problem: &RoutingProblem) -> Result<RoutingResult> {
    route_with_progress(problem, |_| ControlFlow::Continue(()))
}

/// Like [`route()`], reporting progress before each path search. Returning
/// [`ControlFlow::Break`] cancels routing; the routes found so far are
/// returned and the remaining connections are reported as
/// [`UnroutedReason::Cancelled`].
pub fn route_with_progress(
    problem: &RoutingProblem,
    progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<RoutingResult> {
    route_with_control(problem, progress, || false)
}

/// Like [route_with_progress], also polling for cancellation during A*.
pub fn route_with_control(
    problem: &RoutingProblem,
    mut progress: impl FnMut(Progress) -> ControlFlow<()>,
    cancelled: impl Fn() -> bool,
) -> Result<RoutingResult> {
    router::Router::new(problem)?.run(&mut progress, &cancelled)
}

/// An indexed input object blocking a local clearance probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessBlocker {
    BoardEdge,
    Obstacle(usize),
    Hole(usize),
    Terminal(TerminalId),
}

/// One straight-line clearance probe, independent of the path search.
#[derive(Debug, Clone)]
pub struct AccessProbe {
    pub layer: foilfern_core::types::Layer,
    pub end: foilfern_core::types::Point,
    pub blocker: Option<AccessBlocker>,
}

/// Actual grid access points and local probes for a terminal.
#[derive(Debug, Clone)]
pub struct TerminalAccess {
    pub grid_pitch: foilfern_core::types::Length,
    pub width: foilfern_core::types::PositiveLength,
    pub access_count: usize,
    /// Extra checked grid entries reachable by a short pad escape.
    pub escape_count: usize,
    pub access_points: Vec<(foilfern_core::types::Layer, foilfern_core::types::Point)>,
    pub probes: Vec<AccessProbe>,
}

/// Inspect the same terminal access rules used by builtin routing. Straight
/// probes report the first clearance blocker; they do not prove reachability.
pub fn diagnose_access(
    problem: &RoutingProblem,
    terminals: &[TerminalId],
    reach: foilfern_core::types::PositiveLength,
) -> Result<Vec<TerminalAccess>> {
    let mut router = router::Router::new(problem)?;
    terminals
        .iter()
        .map(|&id| router.diagnose_access(id, reach))
        .collect()
}
