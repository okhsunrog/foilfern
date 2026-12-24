//! The routing result: new traces and vias per routed connection, and the
//! connections which could not be routed.

use foilfern_core::types::{Layer, Point, PositiveLength};

use crate::problem::{NetId, TerminalId};

/// A straight trace segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    /// Copper layer.
    pub layer: Layer,
    /// Start point.
    pub start: Point,
    /// End point.
    pub end: Point,
    /// Trace width.
    pub width: PositiveLength,
}

/// A through via (spanning all copper layers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Via {
    /// Center.
    pub position: Point,
    /// Drill diameter.
    pub drill: PositiveLength,
    /// Outer diameter.
    pub diameter: PositiveLength,
}

/// Where a route starts or ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// At the position of a terminal.
    Terminal(TerminalId),
    /// On a via of another route of this result (at its position).
    Via(Point),
    /// On a trace of another route of this result (T-junction). The segment
    /// of the other route is split at this point, so it is always a segment
    /// endpoint.
    Junction {
        /// Layer of the joined trace.
        layer: Layer,
        /// The junction point.
        position: Point,
    },
}

/// A routed connection.
///
/// Segments and vias of all routes of a net form a graph whose nodes are
/// identified by their coordinates (and layer, except for vias): segment
/// endpoints at a terminal position attach to the terminal, endpoints at a
/// via position attach to the via, all other shared endpoints are junctions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// Index of the request in [`RoutingProblem::connections`](crate::RoutingProblem::connections).
    pub request: usize,
    /// The net.
    pub net: NetId,
    /// The terminals of the air wire this route connects. The route may
    /// actually start or end on copper already connected to them (see
    /// [`start`](Self::start) and [`end`](Self::end)).
    pub terminals: (TerminalId, TerminalId),
    /// Where the route starts.
    pub start: Endpoint,
    /// Where the route ends.
    pub end: Endpoint,
    /// The new trace segments.
    pub segments: Vec<Segment>,
    /// The new vias.
    pub vias: Vec<Via>,
}

/// Why a connection was not routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UnroutedReason {
    /// A terminal has no free access point on an allowed layer.
    NoAccess,
    /// The heuristic grid search exhausted its frontier.
    NoPath,
    /// No path even without heading constraints on the current strict grid.
    DisconnectedGrid,
    /// The grid search reached the expansion limit without finding a path.
    SearchBudget,
    /// The proposed route failed the exact geometry checks.
    GeometryRejected,
    /// A conflicting route reached its rip-up limit.
    RipUpLimit,
    /// The soft path would displace a higher priority route.
    ProtectedRoute,
    /// The soft path did not intersect any routes that could be ripped up.
    NoRipUpConflict,
    /// The route was attached to a route removed by final geometry checks.
    AttachmentRemoved,
    /// The connection is open and no failed attempt was recorded for it.
    NotRouted,
    /// Routing was cancelled before the connection was routed.
    Cancelled,
}

/// Object confirmed by checking the rejected move against exact geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontierBlocker {
    Existing(crate::AccessBlocker),
    RegionBoundary,
    Generated { request: usize, net: NetId },
}

/// The narrowest place on a way which is too narrow for its lines. Both
/// widths are those of the copper, the clearance beside it is extra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortage {
    pub needed: foilfern_core::types::Length,
    pub available: foilfern_core::types::Length,
    pub at: Point,
    pub layer: Layer,
    /// The nearest object, and the nearest one on the other side.
    pub neighbors: Vec<FrontierBlocker>,
    /// What closes the way, if not even the thinnest trace gets through. It
    /// would have to cross these, one after the other.
    pub walls: Vec<Wall>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wall {
    pub at: Point,
    pub layer: Layer,
    pub object: FrontierBlocker,
}

/// What the router made of a [`Sketch`](crate::Sketch). Lines are indices in
/// [`Sketch::lines`](crate::Sketch::lines).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SketchReport {
    /// The lines from left to right along the way.
    pub order: Vec<usize>,
    /// Lines whose ends lie the other way around at one side of the way.
    pub crossed: Vec<[usize; 2]>,
    /// Width of all lines with the gaps between them.
    pub width: foilfern_core::types::Length,
    /// The middle of the lines side by side.
    pub trunk: Vec<(Layer, Vec<Point>)>,
    /// Why there is no trunk. The lines then run through the corridor alone.
    pub shortage: Option<Shortage>,
    /// Lines which stay open, with their narrowest place if a narrower trace
    /// would get through.
    pub open: Vec<(usize, Option<Shortage>)>,
}

/// Bounded evidence from a strict search that found no path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontierSample {
    pub layer: Layer,
    pub from: Point,
    pub to: Point,
    pub via: bool,
    /// Which occupancy map rejected the move.
    pub generated: bool,
    /// None when the conservative grid rejection has no exact hit.
    pub blocker: Option<FrontierBlocker>,
    /// A local translation of this fixed blocker which clears this edge.
    /// No assumption that the blocker is movable or the whole path opens.
    pub clearance_shift: Option<Point>,
}

/// A connection which could not be routed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unrouted {
    /// Index of the request in [`RoutingProblem::connections`](crate::RoutingProblem::connections).
    pub request: usize,
    /// The net.
    pub net: NetId,
    /// The terminals of the air wire.
    pub terminals: (TerminalId, TerminalId),
    /// Last strict attempt failure or the outcome of final verification.
    pub reason: UnroutedReason,
    /// Last attempt allowing rip-up since the connection was last routed.
    pub soft_reason: Option<UnroutedReason>,
    /// Sampled moves rejected by the last strict grid search.
    pub frontier: Vec<FrontierSample>,
}

/// Statistics of a routing run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RoutingStats {
    pub pair_searches: usize,
    pub pair_expansions: usize,
    pub pair_detours: usize,
    /// Contested pad ends considered for joint assignment.
    pub escape_pads: usize,
    /// Distinct lead choices submitted to the matching solver.
    pub escape_sites: usize,
    /// Pad exits reserved for the initial tier.
    pub escape_assignments: usize,
    /// Complete connections installed during the joint launch stage.
    pub escape_connections: usize,
    /// Grid pitch used (nanometers).
    pub grid_pitch: i64,
    /// Number of air wires (after splitting nets).
    pub air_wires: usize,
    /// Number of path searches.
    pub searches: usize,
    /// Searches launched from the target because it had fewer access sites.
    pub reversed_searches: usize,
    /// Exact tests on the boundary of the conservative grid.
    pub edge_checks: usize,
    /// Previously tested edges reused within a search.
    pub edge_cache_hits: usize,
    /// Residual requests closed using exact edge checks.
    pub edge_recoveries: usize,
    /// Terminal launches aligned without an extra bend after the search.
    pub straightened_launches: usize,
    /// Checked same-package links committed, including reroute work.
    pub package_links: usize,
    /// Strict probes for reducing vias after a complete routing pass.
    pub via_trials: usize,
    /// Generated vias eliminated by retained probes.
    pub removed_vias: usize,
    /// Attempts to shorten detours without any layer changes.
    pub shortcut_trials: usize,
    /// Accepted shorter paths on via-free branches.
    pub shortened_branches: usize,
    /// Requests allocated a corridor before detailed routing.
    pub regional_paths: usize,
    /// Coarse crossings or via regions fully reserved by the plan.
    pub saturated_boundaries: usize,
    /// Strict fallback searches using obstacle-aware distances.
    pub detour_searches: usize,
    /// Isolated pad-exit searches against the original geometry.
    pub exit_probes: usize,
    /// Priority-first passes repeated with temporary exit sites.
    pub exit_retries: usize,
    /// Repeated passes retained after checking all existing connections.
    pub exit_recoveries: usize,
    /// Detached local attempts including rolled back work.
    pub negotiation_trials: usize,
    /// Local attempts that restored every displaced connection.
    pub negotiation_recoveries: usize,
    /// Successful strict links around an unreachable intermediate island.
    pub island_links: usize,
    /// Number of routes ripped up for rerouting.
    pub rip_ups: usize,
    /// Trace-layer and via tiles recorded as contested by successful rip-up.
    pub congestion_tiles: usize,
}

/// Outcome of local sampling and assignment, before general rip-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeState {
    NoSite,
    Contested,
    Budget,
    Assigned,
    Routed,
}

/// Checked options for one pad. An unassigned pad remains eligible for
/// the normal search. NoSite is relative to the sampled launch geometry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscapePlan {
    pub terminal: TerminalId,
    pub state: EscapeState,
    pub sites: usize,
    pub exit: Option<Point>,
    pub via: Option<Point>,
    pub blockers: Vec<crate::AccessBlocker>,
    pub competing: Vec<TerminalId>,
}

/// One coordinated layer change, in traversal order of the first net.
/// Both nets use through vias, including between internal routing layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairTransition {
    /// Staggered vias swap relative lane order across two copper layers.
    pub crossover: bool,
    pub layers: [Layer; 2],
    pub centers: [Point; 2],
}

/// A pair committed together. The trunk excludes the independent
/// launches. Lengths refer to the full tracks including both launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedRoute {
    /// Original requests identifying exactly these two trunks on readback.
    pub requests: [usize; 2],
    /// Present only on multi-terminal chains. Other branches are not
    /// included in the lengths or layer-change evidence.
    pub section_ends: Option<[[Point; 2]; 2]>,
    /// True for a successful coupled graph search around obstacles.
    pub detour: bool,
    pub nets: [NetId; 2],
    pub layer: Layer,
    pub lengths_nm: [i64; 2],
    pub trunk_nm: i64,
    /// Optional through vias in net order. Layer names the starting
    /// face of the first lane. Lengths exclude both via barrels.
    pub via_centers: Option<[Point; 2]>,
    pub transitions: Vec<PairTransition>,
}

/// Result of [`route()`](crate::route).
///
/// Air wires which got connected by other routes (e.g. a route of the same
/// net passing a T-junction) appear in neither list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoutingResult {
    /// Bounded assignment evidence when requested.
    pub escape_plans: Vec<EscapePlan>,
    /// Successfully paired routes, also present in the ordinary route list.
    pub paired: Vec<PairedRoute>,
    /// The routed connections, in routing order.
    pub routes: Vec<Route>,
    /// The connections which could not be routed.
    pub unrouted: Vec<Unrouted>,
    /// One report for each sketch of the problem.
    pub sketches: Vec<SketchReport>,
    /// Statistics.
    pub stats: RoutingStats,
}

impl RoutingResult {
    /// Returns whether all connections were routed.
    pub fn is_complete(&self) -> bool {
        self.unrouted.is_empty()
    }

    /// Iterates over all new segments.
    pub fn segments(&self) -> impl Iterator<Item = &Segment> {
        self.routes.iter().flat_map(|r| &r.segments)
    }

    /// Iterates over all new vias.
    pub fn vias(&self) -> impl Iterator<Item = &Via> {
        self.routes.iter().flat_map(|r| &r.vias)
    }
}

/// Progress report passed to the callback of
/// [`route_with_progress()`](crate::route_with_progress).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// Air wires currently connected.
    pub connected: usize,
    /// Total number of air wires.
    pub total: usize,
    /// Path searches done so far.
    pub searches: usize,
}
