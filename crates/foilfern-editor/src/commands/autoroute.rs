//! Autorouting of a board with the built-in router of
//! [`foilfern_autoroute`] (no upstream counterpart: upstream LibrePCB only
//! exports Specctra DSN for external autorouters).
//!
//! [`Autoroute`] extracts a [`RoutingProblem`] from a board, routes the
//! current air wires and applies the result as ordinary traces and vias
//! through [`AddTrace`] and the via logic of [`AddVia`](super::AddVia), so the result is
//! one undo group and indistinguishable from manually drawn copper.
//!
//! The problem is built from the design rule check input
//! ([`BoardDrcData`]), which already resolves all geometry the DRC checks
//! (pad shapes per layer, actual via sizes, footprint items):
//!
//! - outline: all polygons on board edge layers (board and footprints);
//! - terminals: all footprint pads with a net, all vias with a net and the
//!   junctions on the copper of requested, unfinished nets;
//! - obstacles: pads without net (and the pad shapes on further layers),
//!   traces, vias without net, copper polygons, circles and stroke texts,
//!   and "no copper" keepout zones; holes and via/pad drills as holes;
//! - planes normally refill around new copper. An explicit avoidance list
//!   projects selected plane outlines onto every layer for this search;
//! - rules: the board's DRC settings (clearances, minimum widths, drills),
//!   the design rules (default trace width, via drill and annular ring) and
//!   the net classes, plus a small safety margin on all clearances
//!   ([`CLEARANCE_MARGIN`]) which absorbs polygon approximations of arcs.

use std::collections::{BTreeMap, BTreeSet};

pub use foilfern_autoroute::{
    AccessBlocker, Connection as RoutingConnection, Shape as RoutingShape, TerminalAccess,
    TerminalId as RoutingTerminalId, diagnose_access,
};
use foilfern_autoroute::{
    Endpoint, FrontierBlocker, FrontierSample, Hole, LayerScope, NetId, Obstacle, RoutingProblem,
    RoutingRegion, RoutingResult, Shape, Terminal, TerminalId, UnroutedReason,
};
use foilfern_core::geometry::{
    NonEmptyPath, PadGeometry, Path, TraceAnchor, Via, ZoneLayers, ZoneRules,
};
use foilfern_core::project::board::drc::{BoardDrcData, DrcDevice, DrcHole, DrcPad, DrcStrokeText};
use foilfern_core::project::board::{AirWire, Board, BoardAirWiresBuilder};
use foilfern_core::project::{BoardId, ComponentInstanceId, NetSignalId, Project};
use foilfern_core::types::{Layer, Length, MaskConfig, Point, PositiveLength, Uuid};
use foilfern_core::utils::transform::Transform;
use foilfern_i18n::tr;

use super::board::{AddTrace, CenteredLand, TraceEndpoint, add_via_connected};
use super::{ComponentRef, NetRef, resolve};
use crate::editor::{Command, Transaction};
use crate::error::{Error, Result};
use foilfern_core::project::board_requirements::{Check, Requirements, Severity};

mod critical;
pub use critical::critical_signals;
pub(crate) use critical::usb_companion;
mod diagonal;
mod hints;
pub(crate) mod pours;
mod sketch;
pub(crate) use hints::hints as placement_hints;
pub use hints::{PlacementRole, RoutingPlacementHint};
pub use sketch::{
    Mm, RouteSketch, SketchLeg, SketchLine, SketchLineResult, SketchPiece, SketchResult,
    SketchShortage, SketchWall, pad_box, part_box,
};
mod reference;
pub use reference::{
    CriticalReturn, ReturnGap, ReturnPathPreference, ReturnPathReview, ReturnPathSummary,
    ReturnTransition,
};
pub(crate) use reference::{Cutters, critical_returns, longest_center};
mod rules;
pub use rules::RuleAdjustment;
mod taps;
pub(crate) use taps::{fanout_boxed_lands, reconnect_planes};

/// Safety margin added to all clearances of the routing problem (10 µm).
pub const CLEARANCE_MARGIN: Length = Length::new(10_000);

/// Tolerance for flattening arcs to polygons (5 µm).
const ARC_TOLERANCE: Length = Length::new(5_000);

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn positive(length: Length) -> Option<PositiveLength> {
    PositiveLength::new(length).ok()
}

/// Rectangular area of a regional routing request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingBounds {
    pub min: Point,
    pub max: Point,
}

impl RoutingBounds {
    pub fn region(self) -> Result<RoutingRegion> {
        RoutingRegion::new(self.min, self.max).ok_or_else(|| {
            Error::InvalidArgument("The routing region must have positive width and height.".into())
        })
    }
}

/// Prefer two jointly planned point-to-point routes at the specified
/// nominal edge gap. The preference grants no new routing permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingPairPreference {
    pub nets: [NetSignalId; 2],
    pub gap: PositiveLength,
}

/// Independently routed requests have no paired geometry. A trace length
/// includes the pad launches. The common trunk length excludes them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingPairResult {
    pub nets: [String; 2],
    pub gap_nm: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coupled: Option<CoupledGeometry>,
    /// For multi-terminal chains, only the selected inter-package path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<Box<CoupledSection>>,
    /// Exact inner-layer overlap after independent routing and validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aligned_span: Option<Box<AlignedSpan>>,
    /// Measured across all trace centerlines, including branches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjustment: Option<Box<PairAdjustment>>,
    /// A pair of planar continuations after matched series parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<Box<SeriesAdjustment>>,
    /// Centerline paths through the series pair, by plug orientation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plug_paths: Option<Box<PlugPaths>>,
}

/// Rows are the A and B contacts. Columns follow the requested net order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlugPaths {
    pub starts_nm: [[Point; 2]; 2],
    pub ends_nm: [Point; 2],
    pub before_lengths_nm: [[i64; 2]; 2],
    pub lengths_nm: [[i64; 2]; 2],
    pub skews_nm: [u64; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SeriesAdjustment {
    pub nets: [String; 2],
    pub before_lengths_nm: [i64; 2],
    pub lengths_nm: [i64; 2],
    pub moved_via_nm: [Point; 2],
    pub rerouted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PairAdjustment {
    pub paths: usize,
    pub before_lengths_nm: [i64; 2],
    /// Via-to-via path and its two leads. Zero if not uniquely identified.
    #[serde(default)]
    pub before_via_path_nm: [i64; 2],
    #[serde(default)]
    pub via_path_nm: [i64; 2],
    pub lengths_nm: [i64; 2],
    pub skew_nm: u64,
    pub before_parallel_nm: i64,
    pub parallel_nm: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AlignedSpan {
    pub layer: Layer,
    pub ends_nm: [[Point; 2]; 2],
    pub overlap_nm: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoupledSection {
    pub ends_nm: [[Point; 2]; 2],
    pub geometry: CoupledGeometry,
}

/// Through-via centers follow the request's net order. Layer changes
/// follow the traversal direction of the first net.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoupledTransition {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crossover: bool,
    pub layers: [Layer; 2],
    pub centers_nm: [Point; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoupledGeometry {
    /// Start layer of the first lane. A transition uses both outer layers.
    pub layer: Layer,
    /// Single-transition compatibility field in the caller's net order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_centers_nm: Option<[Point; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<CoupledTransition>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detour: bool,
    pub lengths_nm: [i64; 2],
    pub skew_nm: u64,
    pub trunk_nm: i64,
}

/// Autoroutes the air wires of a board (see the [module docs](self)).
///
/// Existing copper is kept; only unrouted connections (air wires) are
/// routed. Connections which cannot be routed are reported in the result
/// and stay air wires.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Autoroute {
    /// The board (default: the primary board).
    #[serde(default)]
    pub board: Option<BoardId>,
    /// Only route the air wires of these nets (default: all nets).
    #[serde(default)]
    pub nets: Option<Vec<NetRef>>,
    /// Copper layers traces may use (default: all copper layers of the
    /// board). Vias always span all layers.
    #[serde(default)]
    pub layers: Option<Vec<Layer>>,
    /// Trace width of all nets (default: per net class default trace width,
    /// else the design rules' default trace width, at least the DRC minimum
    /// copper width).
    #[serde(default)]
    pub trace_width: Option<PositiveLength>,
    /// Opt into bounded local escapes from pads using reduced trace width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neck_down: Option<PadNeckDown>,
    /// Drill diameter of new vias (default: the design rules' default via
    /// drill, at least the DRC minimum PTH drill diameter).
    #[serde(default)]
    pub via_drill: Option<PositiveLength>,
    /// Outer diameter of new vias (default: from the drill and the design
    /// rules' via annular ring, at least the DRC minimum annular ring).
    #[serde(default)]
    pub via_size: Option<PositiveLength>,
    /// Pitch of the routing grid (default: automatic, 0.1 mm for small
    /// boards).
    #[serde(default)]
    pub grid_pitch: Option<PositiveLength>,
    /// Cost of a via as trace length (default: 2 mm).
    #[serde(default)]
    pub via_cost: Option<Length>,
    /// Equivalent trace length for one 45° change of heading in grid search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bend_cost: Option<Length>,
    /// Relative trace length penalty per enabled layer, in percent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub layer_cost_percent: BTreeMap<Layer, u16>,
    /// Collect rejected grid steps for failed strict searches.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub search_evidence: bool,
    /// Use obstacle-aware distances after a strict search hits its budget.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detour_search: bool,
    /// Check additional ways to reach the grid from pads.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pad_escape: bool,
    /// Learn contested locations after successful rip-ups.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub congestion_history: bool,
    /// Retry crowded connections with bounded displacement and net-tree repair.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub negotiated: bool,
    /// Try reducing layer changes on a complete solution. Automatic
    /// comparison can try it after retaining the original candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimize_vias: Option<bool>,
    /// Recover a uniform pitch on diagonal rows from end-to-end dimensions
    /// if every center lies within one nanometer of the grid.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fit_pad_pitch: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pair_preferences: Vec<RoutingPairPreference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_detours: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_path: Option<Box<ReturnPathPreference>>,
    /// Initial order within each priority tier; omitted keeps builtin defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<RoutingOrder>,
    /// Nets routed first and protected from rip-up by other nets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub critical_nets: Vec<NetRef>,
    /// Keep grid routes and vias out of the projected outlines of these
    /// nets' planes on all layers, including the space below switch nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid_plane_nets: Vec<NetRef>,
    /// Let traces cross the pours of other nets like bare board. By default
    /// they go a long way around pours smaller than half of the board, which
    /// carry a supply rather than fill the layer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cross_pours: bool,
    /// Rough ways for some lines, alone or side by side. Without `nets` only
    /// these lines are routed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sketches: Vec<RouteSketch>,
    /// Project these placed components' courtyards onto every copper layer
    /// for new grid routes, including through vias.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid_courtyards: Vec<ComponentRef>,
    /// Keep new routes off each selected part's mounting face and keep
    /// through vias out of its courtyard. Inner layers remain available.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid_surface_courtyards: Vec<ComponentRef>,
    /// Limits new copper to a rectangular region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<RoutingBounds>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PadNeckDown {
    pub width: PositiveLength,
    pub max_length: PositiveLength,
}

/// Explicit builtin trial order, independent of the pad escape setting.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RoutingOrder {
    ShortestFirst,
    LongestFirst,
    ConstrainedFirst,
    /// Plan shared routing capacity before the detailed searches.
    Regional,
    /// Start with short connections. Try displacement only once per
    /// request in the first pass, leaving further moves for negotiation.
    DeferredRepair,
    /// Assign neighboring pad exits together before general routing.
    JointEscapes,
}

impl From<RoutingOrder> for foilfern_autoroute::RoutingOrder {
    fn from(order: RoutingOrder) -> Self {
        match order {
            RoutingOrder::ShortestFirst => Self::ShortestFirst,
            RoutingOrder::LongestFirst => Self::LongestFirst,
            RoutingOrder::ConstrainedFirst => Self::ConstrainedFirst,
            RoutingOrder::Regional => Self::Regional,
            RoutingOrder::DeferredRepair => Self::DeferredRepair,
            RoutingOrder::JointEscapes => Self::JointEscapes,
        }
    }
}

impl Autoroute {
    pub(crate) fn critical_net_ids(
        &self,
        project: &Project,
        board: BoardId,
    ) -> Result<BTreeSet<NetSignalId>> {
        self.critical_net_ids_with_requirements(project, board, &Requirements::load(project)?)
    }

    fn critical_net_ids_with_requirements(
        &self,
        project: &Project,
        board: BoardId,
        requirements: &Requirements,
    ) -> Result<BTreeSet<NetSignalId>> {
        let mut ids = self
            .critical_nets
            .iter()
            .map(|net| resolve::required_net(project, net))
            .collect::<Result<BTreeSet<_>>>()?;
        ids.extend(
            requirements
                .on_board(board)
                .filter_map(|rule| match rule.check {
                    Check::NetRouting {
                        net,
                        priority: true,
                        ..
                    } => Some(net),
                    _ => None,
                }),
        );
        Ok(ids)
    }
}

/// An air wire which was not routed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UnroutedAirWire {
    /// The net.
    pub net: NetSignalId,
    /// Name of the net.
    pub net_name: String,
    /// First anchor.
    pub p1: TraceAnchor,
    /// Position of the first anchor.
    pub p1_position: Point,
    /// Second anchor.
    pub p2: TraceAnchor,
    /// Position of the second anchor.
    pub p2_position: Point,
    /// Last strict failure, final verification outcome, or `unsupported_anchor`.
    pub reason: String,
    /// Last failure from an attempt allowing rip-up, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_reason: Option<String>,
    /// Bounded samples from the failed search on the original request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search_evidence: Vec<RoutingSearchSample>,
}

impl AutorouteResult {
    /// Replaces `remaining_air_wires` with the air wires of the final board,
    /// after other steps such as plane refills changed it. Endpoints seen by
    /// the search keep their reason; others are `plane_refill`.
    pub(crate) fn refresh_remaining(
        &mut self,
        p: &Project,
        board: BoardId,
        nets: Option<&BTreeSet<NetSignalId>>,
    ) -> Result<()> {
        let b = resolve::board(p, Some(board))?;
        let builder = BoardAirWiresBuilder::new(b, p.library(), p.circuit());
        let ids: Vec<NetSignalId> = match nets {
            Some(nets) => nets.iter().copied().collect(),
            None => p.circuit().net_signals().keys().copied().collect(),
        };
        let known: Vec<UnroutedAirWire> = std::mem::take(&mut self.remaining_air_wires)
            .into_iter()
            .chain(self.failed_requests.iter().cloned())
            .collect();
        self.remaining_air_wires = ids
            .into_iter()
            .flat_map(|net| builder.build_air_wires(net))
            .map(|wire| {
                let ends = (wire.p1(), wire.p2());
                let seen = known.iter().find(|k| {
                    k.net == wire.net() && (ends == (k.p1, k.p2) || ends == (k.p2, k.p1))
                });
                let mut remaining = UnroutedAirWire::new(
                    p,
                    &wire,
                    seen.map_or("plane_refill", |k| k.reason.as_str()),
                );
                if let Some(seen) = seen {
                    remaining.soft_reason = seen.soft_reason.clone();
                }
                remaining
            })
            .collect();
        Ok(())
    }
}

impl UnroutedAirWire {
    fn new(p: &Project, wire: &AirWire, reason: &str) -> Self {
        Self {
            net: wire.net(),
            net_name: resolve::net_name(p, Some(wire.net())),
            p1: wire.p1(),
            p1_position: wire.p1_position(),
            p2: wire.p2(),
            p2_position: wire.p2_position(),
            reason: reason.to_owned(),
            soft_reason: None,
            search_evidence: Vec::new(),
        }
    }
}

/// Evidence from the initial joint escape stage. Later negotiated
/// repairs may replace any of these complete connections.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingEscape {
    pub net: NetSignalId,
    pub net_name: String,
    pub pad: RoutingObject,
    pub state: String,
    pub sites: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_nm: Option<Point>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_nm: Option<Point>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed_blockers: Vec<RoutingSearchBlocker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub competing_pads: Vec<RoutingObject>,
}

/// Result of [`Autoroute`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AutorouteResult {
    /// The board.
    pub board: BoardId,
    /// Number of diagonal spacings adjusted during explicit row fitting.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fitted_pad_spacings: usize,
    /// One outcome per explicit pair, including independent fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pair_results: Vec<RoutingPairResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escape_plans: Vec<RoutingEscape>,
    /// Unlocked devices with exact frontier hits or a failed endpoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placement_hints: Vec<RoutingPlacementHint>,
    /// Board-wide trace and via dimensions raised to a rule minimum.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_adjustments: Vec<RuleAdjustment>,
    /// One result for each sketch of the request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sketches: Vec<SketchResult>,
    /// Number of air wires given to the router.
    pub air_wires: usize,
    /// Number of routed connections.
    pub routed: usize,
    /// Number of connections the router could not route.
    pub unrouted: usize,
    /// Number of new traces.
    pub traces: usize,
    /// Number of new vias.
    pub vias: usize,
    /// Grid pitch used by the router (nanometers).
    pub grid_pitch: i64,
    /// Work performed by the builtin search.
    #[serde(default)]
    pub effort: RoutingEffort,
    /// Lengths and exact reduced-width segments of the new copper, in nm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace_width_profile: Vec<TraceWidthProfile>,
    /// Original air wires left unresolved, with the router's attempt evidence.
    #[serde(default)]
    pub failed_requests: Vec<UnroutedAirWire>,
    /// Original air wires skipped because an endpoint was outside the region.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_outside_region: Vec<UnroutedAirWire>,
    /// The air wires of the routed nets which remain after routing
    /// (rebuilt from the new copper).
    pub remaining_air_wires: Vec<UnroutedAirWire>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TraceWidthProfile {
    pub net: NetSignalId,
    pub net_name: String,
    pub nominal_width_nm: i64,
    pub nominal_length_nm: i64,
    pub neck_down_length_nm: i64,
    pub neck_down_segments: Vec<NeckDownSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NeckDownSegment {
    pub layer: Layer,
    pub from: Point,
    pub to: Point,
    pub width_nm: i64,
    pub length_nm: i64,
}

fn trace_width_profile(
    project: &Project,
    problem: &RoutingProblem,
    result: &RoutingResult,
) -> Vec<TraceWidthProfile> {
    let mut profiles = BTreeMap::new();
    for route in &result.routes {
        let nominal = problem.rules.trace_width_of(&route.net);
        let profile = profiles
            .entry(route.net)
            .or_insert_with(|| TraceWidthProfile {
                net: NetSignalId(route.net),
                net_name: resolve::net_name(project, Some(NetSignalId(route.net))),
                nominal_width_nm: nominal.to_nm(),
                nominal_length_nm: 0,
                neck_down_length_nm: 0,
                neck_down_segments: Vec::new(),
            });
        for s in &route.segments {
            let length = (s.end - s.start).length().to_nm();
            if s.width == nominal {
                profile.nominal_length_nm += length;
            } else {
                profile.neck_down_length_nm += length;
                profile.neck_down_segments.push(NeckDownSegment {
                    layer: s.layer,
                    from: s.start,
                    to: s.end,
                    width_nm: s.width.to_nm(),
                    length_nm: length,
                });
            }
        }
    }
    profiles.into_values().collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingEffort {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pair_searches: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pair_expansions: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pair_detours: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub escape_pads: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub escape_sites: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub escape_assignments: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub escape_connections: usize,
    pub searches: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reversed_searches: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub edge_checks: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub edge_cache_hits: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub edge_recoveries: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub straightened_launches: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub package_links: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub via_trials: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub removed_vias: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shortcut_trials: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shortened_branches: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub regional_paths: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub saturated_boundaries: usize,

    #[serde(default, skip_serializing_if = "is_zero")]
    pub detour_searches: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub exit_probes: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub exit_retries: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub exit_recoveries: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub negotiation_trials: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub negotiation_recoveries: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub island_links: usize,
    pub rip_ups: usize,
    pub congestion_tiles: usize,
}

impl Command for Autoroute {
    type Output = AutorouteResult;

    fn text(&self) -> String {
        tr!("Autorouter", "Autoroute Board")
    }

    fn execute(self, tx: &mut Transaction<'_>) -> Result<AutorouteResult> {
        self.execute_with_cancel(tx, || false)
    }
}

impl Autoroute {
    pub(crate) fn execute_with_cancel(
        self,
        tx: &mut Transaction<'_>,
        cancelled: impl Fn() -> bool,
    ) -> Result<AutorouteResult> {
        self.execute_with_branches(tx, &[], None, cancelled)
    }

    pub(crate) fn execute_with_branches(
        self,
        tx: &mut Transaction<'_>,
        branches: &[AirWire],
        branch_region: Option<RoutingRegion>,
        cancelled: impl Fn() -> bool,
    ) -> Result<AutorouteResult> {
        let board = resolve::board(tx.project(), self.board)?.id();
        let sketched = self.sketched_wires(tx.project(), board)?;
        let branches = &[branches, &sketched].concat();
        let nets = match &self.nets {
            Some(refs) => Some(
                refs.iter()
                    .map(|r| resolve::required_net(tx.project(), r))
                    .chain(sketched.iter().map(|wire| Ok(wire.net())))
                    .collect::<Result<BTreeSet<_>>>()?,
            ),
            None if sketched.is_empty() => None,
            None => Some(sketched.iter().map(AirWire::net).collect()),
        };
        let started = std::time::Instant::now();
        let rule_adjustments = rules::Inputs::new(
            tx.project(),
            resolve::board(tx.project(), Some(board))?,
            &self,
        )
        .adjustments();
        let mut extracted =
            extract_with_branches(tx.project(), board, &self, nets.as_ref(), branches)?;
        let links =
            self.connect_coincident_pads(tx, board, &mut extracted, branches, &cancelled)?;
        if let Some(region) = branch_region {
            extracted
                .problem
                .net_regions
                .extend(branches.iter().map(|wire| (wire.net().0, region)));
        }
        log::debug!(
            "routing_stage extraction {} us",
            started.elapsed().as_micros()
        );
        let started = std::time::Instant::now();
        let result = foilfern_autoroute::route_with_control(
            &extracted.problem,
            |_| std::ops::ControlFlow::Continue(()),
            cancelled,
        )?;
        log::debug!("routing_stage search {} us", started.elapsed().as_micros());
        let (traces, vias) = apply_result(tx, board, &extracted, &result)?;

        let p = tx.project();
        let failed_requests: Vec<_> = result
            .unrouted
            .iter()
            .map(|u| {
                // The extractor adds one original air wire per request.
                let wire = &extracted.request_wires[u.request];
                let mut failure = UnroutedAirWire::new(p, wire, reason_name(u.reason));
                failure.soft_reason = u.soft_reason.map(|reason| reason_name(reason).to_owned());
                failure.search_evidence = u
                    .frontier
                    .iter()
                    .map(|sample| extracted.search_sample(sample))
                    .collect();
                failure
            })
            .chain(
                extracted
                    .unsupported
                    .iter()
                    .map(|wire| UnroutedAirWire::new(p, wire, "unsupported_anchor")),
            )
            .collect();

        // Only copy failure evidence when the rebuilt air wire has the same endpoints.
        let b = resolve::board(p, Some(board))?;
        let builder = BoardAirWiresBuilder::new(b, p.library(), p.circuit());
        let remaining_air_wires = extracted
            .nets
            .iter()
            .flat_map(|net| builder.build_air_wires(*net))
            .map(|wire| {
                let ends = (wire.p1(), wire.p2());
                let failure = failed_requests.iter().find(|f| {
                    f.net == wire.net() && (ends == (f.p1, f.p2) || ends == (f.p2, f.p1))
                });
                let reason = failure.map_or_else(
                    || {
                        if outside_region(extracted.problem.region, &wire) {
                            "outside_region"
                        } else {
                            "not_routed"
                        }
                    },
                    |f| f.reason.as_str(),
                );
                let mut remaining = UnroutedAirWire::new(p, &wire, reason);
                remaining.soft_reason = failure.and_then(|f| f.soft_reason.clone());
                remaining
            })
            .collect();
        let pair_results = self
            .pair_preferences
            .iter()
            .map(|request| {
                let nets = request.nets.map(|id| id.0);
                let matched = result.paired.iter().find(|pair| pair.nets == nets);
                let mut coupled = matched.map(|pair| CoupledGeometry {
                    layer: pair.layer,
                    via_centers_nm: pair.via_centers,
                    transitions: pair
                        .transitions
                        .iter()
                        .map(|change| CoupledTransition {
                            crossover: change.crossover,
                            layers: change.layers,
                            centers_nm: change.centers,
                        })
                        .collect(),
                    detour: pair.detour,
                    lengths_nm: pair.lengths_nm,
                    skew_nm: pair.lengths_nm[0].abs_diff(pair.lengths_nm[1]),
                    trunk_nm: pair.trunk_nm,
                });
                let section = matched
                    .and_then(|pair| pair.section_ends)
                    .and_then(|ends_nm| {
                        Some(Box::new(CoupledSection {
                            ends_nm,
                            geometry: coupled.take()?,
                        }))
                    });
                RoutingPairResult {
                    aligned_span: None,
                    adjustment: None,
                    series: None,
                    plug_paths: None,
                    section,
                    nets: request.nets.map(|id| resolve::net_name(p, Some(id))),
                    gap_nm: request.gap.to_nm(),
                    coupled,
                }
            })
            .collect();
        let sketches = self.sketches.iter().zip(&result.sketches);
        let sketches =
            sketches.map(|(sketch, report)| sketch.result(p, b, &extracted, report, &result));
        Ok(AutorouteResult {
            board,
            rule_adjustments,
            pair_results,
            sketches: sketches.collect(),
            escape_plans: result
                .escape_plans
                .iter()
                .map(|plan| extracted.escape_evidence(p, plan))
                .collect(),
            fitted_pad_spacings: extracted
                .problem
                .diagonal_pairs
                .iter()
                .filter(|p| p.fitted)
                .count(),
            air_wires: result.stats.air_wires + links,
            routed: result.routes.len() + links,
            unrouted: failed_requests.len(),
            traces: traces + links,
            vias,
            grid_pitch: result.stats.grid_pitch,
            effort: RoutingEffort {
                pair_searches: result.stats.pair_searches,
                pair_expansions: result.stats.pair_expansions,
                pair_detours: result.stats.pair_detours,
                escape_pads: result.stats.escape_pads,
                escape_sites: result.stats.escape_sites,
                escape_assignments: result.stats.escape_assignments,
                escape_connections: result.stats.escape_connections,
                searches: result.stats.searches,
                reversed_searches: result.stats.reversed_searches,
                edge_checks: result.stats.edge_checks,
                edge_cache_hits: result.stats.edge_cache_hits,
                edge_recoveries: result.stats.edge_recoveries,
                straightened_launches: result.stats.straightened_launches,
                package_links: result.stats.package_links,
                via_trials: result.stats.via_trials,
                removed_vias: result.stats.removed_vias,
                shortcut_trials: result.stats.shortcut_trials,
                shortened_branches: result.stats.shortened_branches,
                regional_paths: result.stats.regional_paths,
                saturated_boundaries: result.stats.saturated_boundaries,

                detour_searches: result.stats.detour_searches,
                exit_probes: result.stats.exit_probes,
                exit_retries: result.stats.exit_retries,
                exit_recoveries: result.stats.exit_recoveries,
                negotiation_trials: result.stats.negotiation_trials,
                negotiation_recoveries: result.stats.negotiation_recoveries,
                island_links: result.stats.island_links,
                rip_ups: result.stats.rip_ups,
                congestion_tiles: result.stats.congestion_tiles,
            },
            trace_width_profile: self.neck_down.map_or_else(Vec::new, |_| {
                trace_width_profile(p, &extracted.problem, &result)
            }),
            placement_hints: if self.search_evidence {
                placement_hints(p, b, &failed_requests, None)
            } else {
                Vec::new()
            },
            failed_requests,
            skipped_outside_region: extracted
                .outside_region
                .iter()
                .map(|wire| UnroutedAirWire::new(p, wire, "outside_region"))
                .collect(),
            remaining_air_wires,
        })
    }

    fn is_sketch_only(&self) -> bool {
        !self.sketches.is_empty() && self.nets.is_none() && self.region.is_none()
    }

    /// The lines of all sketches as requests. A net has one way only.
    fn sketched_wires(&self, p: &Project, board: BoardId) -> Result<Vec<AirWire>> {
        let b = resolve::board(p, Some(board))?;
        let mut wires = Vec::new();
        for sketch in &self.sketches {
            wires.extend(sketch.wires(p, b)?);
        }
        let mut nets = BTreeSet::new();
        if let Some(twice) = wires.iter().find(|wire| !nets.insert(wire.net())) {
            let name = resolve::net_name(p, Some(twice.net()));
            let text =
                format!("Net {name} is in more than one line. Route them one after another.");
            return Err(Error::InvalidArgument(text));
        }
        Ok(wires)
    }

    fn connect_coincident_pads(
        &self,
        tx: &mut Transaction<'_>,
        board: BoardId,
        extracted: &mut ExtractedProblem,
        branches: &[AirWire],
        cancelled: &impl Fn() -> bool,
    ) -> Result<usize> {
        let branch_nets: BTreeSet<_> = branches.iter().map(AirWire::net).collect();
        let mut open_pads = BTreeMap::<_, BTreeSet<_>>::new();
        for (component, pad) in extracted.request_wires[..extracted.first_branch]
            .iter()
            .filter(|wire| !branch_nets.contains(&wire.net()))
            .flat_map(|wire| [wire.p1(), wire.p2()])
            .filter_map(|anchor| match anchor {
                TraceAnchor::FootprintPad { device, pad } => {
                    Some((ComponentInstanceId(device), pad))
                }
                _ => None,
            })
        {
            open_pads.entry(component).or_default().insert(pad);
        }
        let project = tx.project();
        let layout = resolve::board(project, Some(board))?;
        let rules = &extracted.problem.rules;
        let mut links = Vec::new();
        #[derive(PartialEq, Eq, PartialOrd, Ord)]
        enum Contact {
            Surface(Layer),
            Plated(PositiveLength, PositiveLength),
        }
        let mut contacts = BTreeMap::new();
        for (component, open_pads) in open_pads {
            let Some(device) = layout.device(component) else {
                continue;
            };
            let mut groups = BTreeMap::<_, Vec<_>>::new();
            for pad in device.pads(project.library(), project.circuit())? {
                let (Some(net), Some(land)) = (pad.net(), CenteredLand::from_pad(&pad)) else {
                    continue;
                };
                let width = rules.trace_width_of(&net.0);
                if width > land.diameter
                    || extracted.problem.region.is_some_and(|region| {
                        let w = width.to_nm();
                        !region.contains(pad.position(), Length::new(w / 2 + w % 2))
                    })
                {
                    continue;
                }
                for layer in [Layer::TOP_COPPER, Layer::BOT_COPPER] {
                    if pad.is_on_layer(layer)
                        && rules
                            .allowed_layers
                            .as_ref()
                            .is_none_or(|ls| ls.contains(&layer))
                        && rules
                            .net_layers
                            .get(&net.0)
                            .is_none_or(|ls| ls.contains(&layer))
                    {
                        groups
                            .entry((net, layer, pad.position()))
                            .or_default()
                            .push((pad.uuid(), land));
                    }
                }
            }
            for ((net, layer, position), pads) in groups {
                // Alternate footprints can share a surface land on one
                // face or an identical plated hole. Register a shared hole
                // only once even if both outer layers are eligible.
                for &(id, land) in &pads {
                    if !open_pads.contains(&id) {
                        continue;
                    }
                    let site = match land.drill {
                        Some(drill) => Contact::Plated(drill, land.diameter),
                        None => Contact::Surface(layer),
                    };
                    let &(other, first, side) = &*contacts
                        .entry((net, position, site))
                        .or_insert((component, id, layer));
                    if other != component && side == layer {
                        links.push(((other, first), (component, id), net, layer));
                    }
                }
                if pads.len() < 2 || !pads.iter().any(|(id, _)| open_pads.contains(id)) {
                    continue;
                }
                // A thermal pad may share its center with one plated pin.
                // Root the connection at the widest surface land to reach
                // the annulus. Prefer an open anchor for equal sizes.
                let Some(&(anchor, base)) = pads
                    .iter()
                    .filter(|(_, p)| p.drill.is_none())
                    .max_by_key(|(id, p)| (p.diameter, open_pads.contains(id)))
                else {
                    continue;
                };
                for (id, land) in pads {
                    if id != anchor && base.overlaps(land) {
                        links.push(((component, anchor), (component, id), net, layer));
                    }
                }
            }
        }
        if links.is_empty() {
            return Ok(0);
        }
        let terminals: BTreeMap<_, _> = extracted
            .terminal_anchors
            .iter()
            .copied()
            .enumerate()
            .map(|(i, a)| (a, TerminalId(i)))
            .collect();
        let mut connected = 0;
        for ((component, from), (other, to), net, layer) in links {
            if cancelled() {
                break;
            }
            let layout = resolve::board(tx.project(), Some(board))?;
            if let Some(segment) = layout.footprint_pad_segment(component, from)
                && layout.footprint_pad_segment(other, to) == Some(segment)
            {
                continue;
            }
            let terminal = |device: ComponentInstanceId, pad| {
                terminals
                    .get(&TraceAnchor::FootprintPad {
                        device: device.0,
                        pad,
                    })
                    .copied()
            };
            let (Some(a), Some(b)) = (terminal(component, from), terminal(other, to)) else {
                continue;
            };
            tx.run(AddTrace {
                board: Some(board),
                start: TraceEndpoint::FootprintPad {
                    component,
                    pad: from,
                },
                end: TraceEndpoint::FootprintPad {
                    component: other,
                    pad: to,
                },
                points: Vec::new(),
                layer: Some(layer),
                width: Some(rules.trace_width_of(&net.0)),
                net: Some(NetRef::Id(net)),
            })?;
            // Each verified zero-length disk stays inside the original
            // copper. Only connectivity changed. Mark the anchors as joined
            // in the existing problem so that the planner retains the same
            // spanning tree and launch order as on the bare layout.
            extracted.problem.existing_connections.push((a, b));
            connected += 1;
        }
        Ok(connected)
    }
}

fn outside_region(region: Option<RoutingRegion>, wire: &AirWire) -> bool {
    region.is_some_and(|area| {
        !area.contains(wire.p1_position(), Length::ZERO)
            || !area.contains(wire.p2_position(), Length::ZERO)
    })
}

fn reason_name(reason: UnroutedReason) -> &'static str {
    match reason {
        UnroutedReason::NoAccess => "no_access",
        UnroutedReason::NoPath => "no_path",
        UnroutedReason::DisconnectedGrid => "disconnected_grid",
        UnroutedReason::SearchBudget => "search_budget",
        UnroutedReason::GeometryRejected => "geometry_rejected",
        UnroutedReason::RipUpLimit => "rip_up_limit",
        UnroutedReason::ProtectedRoute => "protected_route",
        UnroutedReason::NoRipUpConflict => "no_rip_up_conflict",
        UnroutedReason::AttachmentRemoved => "attachment_removed",
        UnroutedReason::NotRouted => "not_routed",
        UnroutedReason::Cancelled => "cancelled",
        _ => "unknown",
    }
}

/// Type of the board object that contributed routing geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingObjectKind {
    Trace,
    Via,
    Pad,
    Junction,
    Hole,
    Polygon,
    Circle,
    StrokeText,
    Zone,
    Plane,
    Courtyard,
}

/// Identity of routing geometry in the board or its placed footprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingObject {
    pub kind: RoutingObjectKind,
    pub uuid: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_uuid: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pad_uuid: Option<Uuid>,
}

/// Geometry confirmed by exact checking of a rejected grid step.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoutingSearchBlocker {
    BoardEdge,
    RegionBoundary,
    Existing { object: RoutingObject },
    Generated { request: usize, net: NetSignalId },
}

/// Search evidence on the same nanometer coordinates as the failed request.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingSearchSample {
    pub layer: Layer,
    pub from: Point,
    pub to: Point,
    /// True for a via transition or its landing clearance.
    pub via: bool,
    /// True when the occupancy was from a route generated in this run.
    pub generated: bool,
    pub blocker: Option<RoutingSearchBlocker>,
    /// Offset of the obstacle that clears this sample alone, in nanometers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clearance_shift_nm: Option<Point>,
}

impl RoutingObject {
    fn new(kind: RoutingObjectKind, uuid: Uuid, device_uuid: Option<Uuid>) -> Self {
        Self {
            kind,
            uuid,
            device_uuid,
            pad_uuid: None,
        }
    }

    /// Identifies the board object addressed by a trace anchor.
    pub fn from_anchor(anchor: TraceAnchor) -> Self {
        use RoutingObjectKind as Kind;
        match anchor {
            TraceAnchor::FootprintPad { device, pad } => Self::new(Kind::Pad, pad, Some(device)),
            TraceAnchor::Pad(uuid) => Self::new(Kind::Pad, uuid, None),
            TraceAnchor::Via(uuid) => Self::new(Kind::Via, uuid, None),
            TraceAnchor::Junction(uuid) => Self::new(Kind::Junction, uuid, None),
        }
    }
}

/// A routing problem with the mapping back to the board.
#[derive(Debug, Clone)]
pub struct ExtractedProblem {
    /// The problem.
    pub problem: RoutingProblem,
    /// The anchor of each terminal (index = [`TerminalId`]).
    pub terminal_anchors: Vec<TraceAnchor>,
    /// Source objects indexed by routing obstacle.
    pub obstacle_objects: Vec<RoutingObject>,
    /// Source objects indexed by routing hole.
    pub hole_objects: Vec<RoutingObject>,
    /// The nets whose air wires are routed.
    pub nets: BTreeSet<NetSignalId>,
    /// Original board air wires, indexed by routing connection request.
    request_wires: Vec<AirWire>,
    /// Explicit branch requests follow the ordinary air-wire requests.
    first_branch: usize,
    outside_region: Vec<AirWire>,
    /// Air wires which could not be given to the router (anchors which are
    /// not supported, e.g. standalone board pads).
    pub unsupported: Vec<AirWire>,
    /// Drill and size of new vias per net if they differ from the
    /// automatic values of the via (`None`: automatic).
    pub via_sizes: BTreeMap<NetSignalId, (Option<PositiveLength>, Option<PositiveLength>)>,
}

impl ExtractedProblem {
    fn access_object(&self, blocker: AccessBlocker) -> RoutingSearchBlocker {
        let object = match blocker {
            AccessBlocker::Obstacle(i) => self.obstacle_objects[i],
            AccessBlocker::Hole(i) => self.hole_objects[i],
            AccessBlocker::Terminal(t) => RoutingObject::from_anchor(self.terminal_anchors[t.0]),
            AccessBlocker::BoardEdge => return RoutingSearchBlocker::BoardEdge,
        };
        RoutingSearchBlocker::Existing { object }
    }

    fn escape_evidence(
        &self,
        project: &Project,
        plan: &foilfern_autoroute::EscapePlan,
    ) -> RoutingEscape {
        use foilfern_autoroute::EscapeState;
        let net = NetSignalId(self.problem.terminals[plan.terminal.0].net);
        let pad = |t: TerminalId| RoutingObject::from_anchor(self.terminal_anchors[t.0]);
        RoutingEscape {
            net,
            net_name: resolve::net_name(project, Some(net)),
            pad: pad(plan.terminal),
            state: match plan.state {
                EscapeState::NoSite => "no_sampled_site",
                EscapeState::Contested => "contested",
                EscapeState::Budget => "budget",
                EscapeState::Assigned => "assigned",
                EscapeState::Routed => "routed",
            }
            .to_owned(),
            sites: plan.sites,
            exit_nm: plan.exit,
            via_nm: plan.via,
            fixed_blockers: if matches!(plan.state, EscapeState::Routed) {
                Vec::new()
            } else {
                plan.blockers
                    .iter()
                    .copied()
                    .map(|b| self.access_object(b))
                    .collect()
            },
            competing_pads: plan.competing.iter().copied().map(pad).collect(),
        }
    }

    fn search_sample(&self, sample: &FrontierSample) -> RoutingSearchSample {
        let blocker = sample.blocker.map(|blocker| match blocker {
            FrontierBlocker::RegionBoundary => RoutingSearchBlocker::RegionBoundary,
            FrontierBlocker::Existing(blocker) => self.access_object(blocker),
            FrontierBlocker::Generated { request, net } => RoutingSearchBlocker::Generated {
                request,
                net: NetSignalId(net),
            },
        });
        RoutingSearchSample {
            layer: sample.layer,
            from: sample.from,
            to: sample.to,
            via: sample.via,
            generated: sample.generated,
            clearance_shift_nm: sample.clearance_shift,
            blocker,
        }
    }

    /// Explains the effective builtin rules for one net using the same board
    /// snapshot and options used to extract this problem.
    pub fn rule_report(
        &self,
        p: &Project,
        board: &Board,
        options: &Autoroute,
        net: NetSignalId,
        grid_pitch: Option<Length>,
    ) -> impl serde::Serialize {
        rules::Inputs::new(p, board, options).report(self, net, grid_pitch)
    }
}

/// Converts a path to polygons (arcs flattened, closing vertex removed).
fn polygon_points(path: &Path) -> Vec<Point> {
    let tolerance = positive(ARC_TOLERANCE).expect("constant is positive");
    let mut points: Vec<Point> = path
        .flattened_arcs(tolerance)
        .vertices()
        .iter()
        .map(|v| v.pos)
        .collect();
    if points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
    points
}

/// Converts a path to line segments (arcs flattened).
fn path_segments(path: &Path) -> Vec<(Point, Point)> {
    let tolerance = positive(ARC_TOLERANCE).expect("constant is positive");
    let points: Vec<Point> = path
        .flattened_arcs(tolerance)
        .vertices()
        .iter()
        .map(|v| v.pos)
        .collect();
    points.windows(2).map(|w| (w[0], w[1])).collect()
}

/// Returns the shapes of a stroke along `path` (a circle for single points).
fn stroke_shapes(path: &Path, width: PositiveLength) -> Vec<Shape> {
    let segments = path_segments(path);
    if segments.is_empty() {
        return path
            .vertices()
            .first()
            .map(|v| Shape::Circle {
                center: v.pos,
                diameter: width,
            })
            .into_iter()
            .collect();
    }
    segments
        .into_iter()
        .map(|(start, end)| Shape::Segment { start, end, width })
        .collect()
}

/// Returns the shapes of a drill along `path` (placed with `transform`).
fn hole_shapes(path: &NonEmptyPath, diameter: PositiveLength, transform: &Transform) -> Vec<Shape> {
    stroke_shapes(&transform.map(path.get()), diameter)
}

/// Returns the copper shapes of a pad geometry placed with `transform`.
fn pad_geometry_shapes(geometry: &PadGeometry, transform: &Transform) -> Vec<Shape> {
    let mut shapes: Vec<Shape> = geometry
        .to_outlines()
        .unwrap_or_default()
        .iter()
        .map(|outline| Shape::Polygon(polygon_points(&transform.map(outline))))
        .filter(|s| matches!(s, Shape::Polygon(p) if p.len() >= 3))
        .collect();
    // The copper around the holes (like the DRC's copper area).
    for hole in geometry.holes().iter() {
        shapes.extend(stroke_shapes(
            &transform.map(hole.path().get()),
            hole.diameter(),
        ));
    }
    shapes
}

/// Layers of a footprint zone on the board.
fn zone_layers(layers: ZoneLayers, mirrored: bool, copper_layers: &[Layer]) -> BTreeSet<Layer> {
    let (top, bottom) = if mirrored {
        (Layer::BOT_COPPER, Layer::TOP_COPPER)
    } else {
        (Layer::TOP_COPPER, Layer::BOT_COPPER)
    };
    let mut result = BTreeSet::new();
    if layers.contains(ZoneLayers::TOP) {
        result.insert(top);
    }
    if layers.contains(ZoneLayers::BOTTOM) {
        result.insert(bottom);
    }
    if layers.contains(ZoneLayers::INNER) {
        result.extend(copper_layers.iter().filter(|l| l.is_inner()));
    }
    result
}

/// Helper building the problem.
struct Builder<'a> {
    problem: RoutingProblem,
    terminal_anchors: Vec<TraceAnchor>,
    terminals_by_anchor: BTreeMap<TraceAnchor, TerminalId>,
    obstacle_objects: Vec<RoutingObject>,
    hole_objects: Vec<RoutingObject>,
    copper_layers: &'a [Layer],
}

impl Builder<'_> {
    /// Air wires minimize geometric distance without considering the layers
    /// selected for this run. An SMT pad on an excluded layer can still be
    /// reached through its existing fanout. Only follow an actual copper link,
    /// never a nearby via that merely shares the net name.
    fn air_wire_terminal(
        &self,
        board: &Board,
        anchor: TraceAnchor,
        target: Point,
    ) -> Option<TerminalId> {
        let id = *self.terminals_by_anchor.get(&anchor)?;
        let TraceAnchor::FootprintPad { device, pad } = anchor else {
            return Some(id);
        };
        let terminal = &self.problem.terminals[id.0];
        let rules = &self.problem.rules;
        let allowed = |layer: &Layer| {
            rules
                .allowed_layers
                .as_ref()
                .is_none_or(|ls| ls.contains(layer))
                && rules
                    .net_layers
                    .get(&terminal.net)
                    .is_none_or(|ls| ls.contains(layer))
        };
        let LayerScope::Only(layers) = &terminal.layers else {
            return Some(id);
        };
        if layers.iter().any(allowed) {
            return Some(id);
        }
        let Some(segment) = board
            .footprint_pad_segment(ComponentInstanceId(device), pad)
            .and_then(|s| board.net_segment(s))
        else {
            return Some(id);
        };
        let width = rules.trace_width_of(&terminal.net).to_nm();
        let radius = Length::new(width / 2 + width % 2);
        let via = segment
            .traces_at(anchor)
            .filter_map(|trace| {
                let other = if trace.p1() == anchor {
                    trace.p2()
                } else {
                    trace.p1()
                };
                let TraceAnchor::Via(uuid) = other else {
                    return None;
                };
                let via = segment.vias().get(&uuid)?;
                let position = via.position();
                if self
                    .problem
                    .region
                    .is_some_and(|r| !r.contains(position, radius))
                    || !self
                        .copper_layers
                        .iter()
                        .any(|l| allowed(l) && via.is_on_layer(*l))
                {
                    return None;
                }
                let terminal = *self.terminals_by_anchor.get(&other)?;
                Some(((target - position).length(), position, terminal))
            })
            .min();
        Some(via.map_or(id, |(_, _, terminal)| terminal))
    }

    fn layer_scope(&self, layers: impl IntoIterator<Item = Layer>) -> LayerScope {
        let layers: BTreeSet<Layer> = layers
            .into_iter()
            .filter(|l| self.copper_layers.contains(l))
            .collect();
        if layers.len() == self.copper_layers.len() {
            LayerScope::All
        } else {
            LayerScope::Only(layers.into_iter().collect())
        }
    }

    fn clearance(&self, clearance: Length) -> Option<Length> {
        (clearance > self.problem.rules.clearance).then_some(clearance)
    }

    fn add_obstacle(&mut self, obstacle: Obstacle, object: RoutingObject) {
        self.problem.add_obstacle(obstacle);
        self.obstacle_objects.push(object);
    }

    /// Reserve whole outlines, including voids in the current fill. Rebuilding
    /// a plane can move those voids, and other layers can couple to it.
    fn avoid_planes(&mut self, project: &Project, board: &Board, nets: &[NetRef]) -> Result<()> {
        let wanted = nets
            .iter()
            .map(|net| resolve::required_net(project, net))
            .collect::<Result<BTreeSet<_>>>()?;
        let mut found = BTreeSet::new();
        for plane in board.planes().values() {
            let Some(net) = plane.net().filter(|id| wanted.contains(id)) else {
                continue;
            };
            let points = polygon_points(plane.outline());
            if points.len() < 3 {
                return Err(Error::InvalidArgument(tr!(
                    "Autorouter",
                    "Cannot avoid plane {0} with an incomplete outline.",
                    plane.uuid()
                )));
            }
            let mut obstacle = Obstacle::keepout(Shape::Polygon(points), LayerScope::All);
            obstacle.clearance = self.clearance(*plane.min_clearance_to_copper());
            self.add_obstacle(
                obstacle,
                RoutingObject::new(RoutingObjectKind::Plane, plane.uuid(), None),
            );
            found.insert(net);
        }
        if let Some(net) = wanted.difference(&found).next() {
            return Err(Error::InvalidArgument(tr!(
                "Autorouter",
                "No plane to avoid on this board for net '{0}'.",
                resolve::net_name(project, Some(*net))
            )));
        }
        Ok(())
    }

    fn add_hole(&mut self, shapes: Vec<Shape>, plated: bool, object: RoutingObject) {
        for shape in shapes {
            self.problem.add_hole(Hole { shape, plated });
            self.hole_objects.push(object);
        }
    }

    /// Adds a pad: a terminal (first shape) plus same-net obstacles for the
    /// other shapes, or obstacles only if it has no net.
    fn add_pad(&mut self, pad: &DrcPad, anchor: TraceAnchor) {
        let object = RoutingObject::from_anchor(anchor);
        let transform = Transform::new(pad.position, pad.rotation, pad.mirror);
        let clearance = self.clearance(*pad.copper_clearance);
        let net = pad.net;
        // Only copper matters. Mask and paste changes must not alter
        // which pad bounds the router can use as a separation proof.
        let mut exact_bounds = pad.rotation.to_micro_deg() % 90_000_000 == 0;
        let first_obstacle = self.problem.obstacles.len();
        let mut shapes_per_layer: Vec<(Layer, Vec<Shape>)> = Vec::new();
        for (layer, geometries) in &pad.geometries {
            if !self.copper_layers.contains(layer) {
                continue;
            }
            exact_bounds &= geometries
                .iter()
                .all(|g| g.shape() == foilfern_core::geometry::PadGeometryShape::RoundedRect);
            let shapes: Vec<Shape> = geometries
                .iter()
                .flat_map(|g| pad_geometry_shapes(g, &transform))
                .collect();
            if !shapes.is_empty() {
                shapes_per_layer.push((*layer, shapes));
            }
        }
        // Plated drills.
        for hole in &pad.holes {
            let shapes = hole_shapes(&hole.path, hole.diameter, &transform);
            self.add_hole(
                shapes,
                true,
                RoutingObject {
                    kind: RoutingObjectKind::Hole,
                    uuid: hole.uuid,
                    device_uuid: object.device_uuid,
                    pad_uuid: Some(object.uuid),
                },
            );
        }
        let layers: Vec<Layer> = shapes_per_layer.iter().map(|(l, _)| *l).collect();
        if let (Some(net), Some((_, first))) = (net, shapes_per_layer.first()) {
            // The terminal: the first shape of the first layer, on all
            // layers of the pad.
            let shape = first[0].clone();
            let id = self.problem.add_terminal(Terminal {
                net,
                position: pad.position,
                shape: shape.clone(),
                layers: self.layer_scope(layers.iter().copied()),
                clearance,
            });
            self.problem.pad_terminals.insert(id);
            if exact_bounds {
                self.problem.exact_pad_bounds.insert(id);
            }
            self.terminal_anchors.push(anchor);
            self.terminals_by_anchor.insert(anchor, id);
            for (layer, shapes) in &shapes_per_layer {
                for s in shapes {
                    if *s != shape {
                        self.add_obstacle(
                            Obstacle {
                                shape: s.clone(),
                                layers: LayerScope::single(*layer),
                                net: Some(net),
                                clearance,
                            },
                            object,
                        );
                    }
                }
            }
        } else {
            for (layer, shapes) in shapes_per_layer {
                for shape in shapes {
                    self.add_obstacle(
                        Obstacle {
                            shape,
                            layers: LayerScope::single(layer),
                            net,
                            clearance,
                        },
                        object,
                    );
                }
            }
        }
        if exact_bounds {
            self.problem
                .exact_pad_obstacles
                .extend(first_obstacle..self.problem.obstacles.len());
        }
    }

    fn add_board_holes(&mut self, holes: &[DrcHole], transform: &Transform, device: Option<Uuid>) {
        for hole in holes {
            let shapes = hole_shapes(&hole.path, hole.diameter, transform);
            self.add_hole(
                shapes,
                false,
                RoutingObject::new(RoutingObjectKind::Hole, hole.uuid, device),
            );
        }
    }

    /// Use the actual footprint after placement edits. In particular, two
    /// separated power pads do not describe the body of an inductor.
    fn avoid_courtyard(&mut self, device: &DrcDevice, layers: LayerScope) -> Result<()> {
        let transform = device.transform();
        let mut found = false;
        let mut block = |shape, uuid, half_stroke| {
            let mut obstacle = Obstacle::keepout(shape, layers.clone());
            obstacle.clearance = Some(self.problem.rules.clearance + half_stroke);
            self.add_obstacle(
                obstacle,
                RoutingObject::new(RoutingObjectKind::Courtyard, uuid, Some(device.uuid)),
            );
            found = true;
        };
        for polygon in &device.polygons {
            if !polygon.layer.is_package_courtyard() {
                continue;
            }
            // Like Polygon::path_for_rendering, courtyard paths enclose an
            // area even when the last vertex is not a copy of the first.
            let mut path = transform.map(&polygon.path);
            path.close();
            let points = polygon_points(&path);
            if points.len() < 3 {
                return Err(Error::InvalidArgument(tr!(
                    "Autorouter",
                    "Incomplete courtyard polygon {0} on '{1}'.",
                    polygon.uuid,
                    device.cmp_instance_name
                )));
            }
            block(
                Shape::Polygon(points),
                polygon.uuid,
                *polygon.line_width / 2,
            );
        }
        for circle in &device.circles {
            if circle.layer.is_package_courtyard() {
                block(
                    Shape::Circle {
                        center: transform.map(&circle.center),
                        diameter: circle.diameter,
                    },
                    circle.uuid,
                    *circle.line_width / 2,
                );
            }
        }
        if !found {
            return Err(Error::InvalidArgument(tr!(
                "Autorouter",
                "No courtyard to avoid for '{0}'.",
                device.cmp_instance_name
            )));
        }
        Ok(())
    }

    fn add_keepout(
        &mut self,
        rules: ZoneRules,
        outline: &Path,
        layers: BTreeSet<Layer>,
        object: RoutingObject,
    ) {
        if !rules.contains(ZoneRules::NO_COPPER) || layers.is_empty() {
            return;
        }
        let points = polygon_points(outline);
        if points.len() >= 3 {
            let layers = self.layer_scope(layers);
            self.add_obstacle(Obstacle::keepout(Shape::Polygon(points), layers), object);
        }
    }

    fn add_copper_polygon(
        &mut self,
        path: &Path,
        line_width: Length,
        filled: bool,
        layer: Layer,
        object: RoutingObject,
    ) {
        if !self.copper_layers.contains(&layer) {
            return;
        }
        if let Some(width) = positive(line_width) {
            for shape in stroke_shapes(path, width) {
                self.add_obstacle(
                    Obstacle::copper(shape, LayerScope::single(layer), None),
                    object,
                );
            }
        }
        if filled && path.is_closed() {
            let points = polygon_points(path);
            if points.len() >= 3 {
                self.add_obstacle(
                    Obstacle::copper(Shape::Polygon(points), LayerScope::single(layer), None),
                    object,
                );
            }
        }
    }

    fn add_copper_text(&mut self, text: &DrcStrokeText, device: Option<Uuid>) {
        if self.copper_layers.contains(&text.layer)
            && let Some(width) = positive(*text.stroke_width)
        {
            let transform = Transform::new(text.position, text.rotation, text.mirror);
            let object = RoutingObject::new(RoutingObjectKind::StrokeText, text.uuid, device);
            for path in &text.paths {
                for shape in stroke_shapes(&transform.map(path), width) {
                    self.add_obstacle(
                        Obstacle::copper(shape, LayerScope::single(text.layer), None),
                        object,
                    );
                }
            }
        }
    }
}

/// Builds the routing problem of a board (see the [module docs](self)).
///
/// `nets` limits the routed air wires to these nets.
pub fn extract_problem(
    p: &Project,
    board: BoardId,
    options: &Autoroute,
    nets: Option<&BTreeSet<NetSignalId>>,
) -> Result<ExtractedProblem> {
    extract_with_branches(p, board, options, nets, &[])
}

fn extract_with_branches(
    p: &Project,
    board: BoardId,
    options: &Autoroute,
    nets: Option<&BTreeSet<NetSignalId>>,
    branches: &[AirWire],
) -> Result<ExtractedProblem> {
    use RoutingObjectKind as Kind;

    let b = resolve::board(p, Some(board))?;
    let settings = b.settings().drc_settings.clone();
    let data = BoardDrcData::new(p, board, &settings, true)
        .map_err(|e| Error::InvalidArgument(e.to_string()))?;

    // Copper layers, top to bottom.
    let mut copper_layers: Vec<Layer> = data.copper_layers.iter().copied().collect();
    copper_layers.sort_by_key(|l| l.copper_number());

    let inputs = rules::Inputs::new(p, b, options);
    let mut routing_rules = inputs.routing_rules();
    let requirements = Requirements::load(p)?;
    routing_rules.critical_nets = options
        .critical_net_ids_with_requirements(p, board, &requirements)?
        .into_iter()
        .map(|id| id.0)
        .collect();
    for rule in requirements
        .on_board(board)
        .filter(|rule| rule.severity == Severity::Hard)
    {
        if let Check::NetRouting {
            net,
            layers,
            allow_vias,
            ..
        } = &rule.check
        {
            if let Some(layers) = layers {
                routing_rules
                    .net_layers
                    .entry(net.0)
                    .and_modify(|allowed| allowed.retain(|layer| layers.contains(layer)))
                    .or_insert_with(|| layers.clone());
            }
            if *allow_vias == Some(false) {
                routing_rules.no_vias.insert(net.0);
            }
        }
    }
    let region = options.region.map(RoutingBounds::region).transpose()?;

    // Vias: keep both dimensions automatic only when they reproduce the
    // routing geometry. An explicit size requires an explicit drill, even
    // when that drill equals the inherited value (Via's file-format invariant).
    let mut via_sizes = BTreeMap::new();
    for net in p.circuit().net_signals().values() {
        let (auto_drill, auto_size) = inputs.inherited_via(net.net_class());
        let explicit =
            auto_drill != routing_rules.via_drill || auto_size != routing_rules.via_diameter;
        let drill = explicit.then_some(routing_rules.via_drill);
        let size = explicit.then_some(routing_rules.via_diameter);
        via_sizes.insert(NetSignalId(net.uuid()), (drill, size));
    }

    // Outline.
    let mut outline = Vec::new();
    for polygon in &data.polygons {
        if polygon.layer.is_board_edge() {
            outline.push(polygon_points(&polygon.path));
        }
    }
    for dev in data.devices.values() {
        let transform = dev.transform();
        for polygon in &dev.polygons {
            if transform.map(&polygon.layer).is_board_edge() {
                outline.push(polygon_points(&transform.map(&polygon.path)));
            }
        }
    }
    outline.retain(|p| p.len() >= 3);

    let mut builder = Builder {
        problem: RoutingProblem::new(outline, copper_layers.clone(), routing_rules),
        terminal_anchors: Vec::new(),
        terminals_by_anchor: BTreeMap::new(),
        obstacle_objects: Vec::new(),
        hole_objects: Vec::new(),
        copper_layers: &copper_layers,
    };
    builder.problem.region = region;
    if let Some(target) = options
        .return_path
        .as_ref()
        .filter(|target| target.guide != Some(false))
    {
        builder.problem.return_path = Some(target.guidance(p, b)?);
    }
    if branches.is_empty() && region.is_none() {
        builder.problem.pair_preferences = options
            .pair_preferences
            .iter()
            .filter(|pair| {
                nets.is_none_or(|selected| pair.nets.iter().all(|id| selected.contains(id)))
            })
            .map(|pair| foilfern_autoroute::PairPreference {
                nets: pair.nets.map(|id| id.0),
                gap: pair.gap,
            })
            .collect();
    }
    if !options.avoid_plane_nets.is_empty() {
        builder.avoid_planes(p, b, &options.avoid_plane_nets)?;
    }
    if !options.cross_pours {
        builder.problem.supply_pours = pours::supply_pours(b);
    }
    let components = |refs: &[ComponentRef]| {
        refs.iter()
            .map(|component| resolve::component(p, component))
            .collect::<Result<BTreeSet<_>>>()
    };
    let protected = components(&options.avoid_courtyards)?;
    let surface = components(&options.avoid_surface_courtyards)?;
    for &component in protected.union(&surface) {
        let device = data.devices.get(&component.0).ok_or_else(|| {
            Error::InvalidArgument(tr!(
                "Autorouter",
                "Place '{0}' on this board before avoiding its courtyard.",
                resolve::component_name(p, component)
            ))
        })?;
        let scope = if protected.contains(&component) {
            LayerScope::All
        } else {
            // Through vias check every obstacle, including a face outside
            // the list of layers selected for trace routing.
            LayerScope::single(device.transform().map(&Layer::TOP_COPPER))
        };
        builder.avoid_courtyard(device, scope)?;
    }

    // Board items.
    for polygon in &data.polygons {
        builder.add_copper_polygon(
            &polygon.path,
            *polygon.line_width,
            polygon.filled,
            polygon.layer,
            RoutingObject::new(Kind::Polygon, polygon.uuid, None),
        );
    }
    for text in &data.stroke_texts {
        builder.add_copper_text(text, None);
    }
    builder.add_board_holes(&data.holes, &Transform::default(), None);
    for zone in &data.zones {
        builder.add_keepout(
            zone.rules,
            &zone.outline,
            zone.board_layers.clone(),
            RoutingObject::new(Kind::Zone, zone.uuid, None),
        );
    }

    // Devices.
    for (device_uuid, dev) in &data.devices {
        let device = Some(*device_uuid);
        let transform = dev.transform();
        for (pad_uuid, pad) in &dev.pads {
            builder.add_pad(
                pad,
                TraceAnchor::FootprintPad {
                    device: *device_uuid,
                    pad: *pad_uuid,
                },
            );
        }
        if dev.rotation.to_micro_deg().rem_euclid(90_000_000) == 45_000_000
            && let Some(device) = b.device(ComponentInstanceId(*device_uuid))
        {
            builder.diagonal_rows(p, device, options.fit_pad_pitch)?;
        }
        // A two-pin signal on one package can run straight through
        // it, without fanning around a neighboring, still-open pin.
        // Repeated lands of the same numbered pin are a different case.
        let mut pairs = BTreeMap::<_, Vec<_>>::new();
        for (pad, site) in &dev.pads {
            if let Some(net) = site.net
                && let Some(&id) = builder.terminals_by_anchor.get(&TraceAnchor::FootprintPad {
                    device: *device_uuid,
                    pad: *pad,
                })
            {
                pairs.entry(net).or_default().push((id, site));
            }
        }
        for members in pairs.into_values() {
            if let [(a, p), (b, q)] = members.as_slice()
                && p.holes.is_empty()
                && q.holes.is_empty()
                && p.lib_pkg_pad_name != q.lib_pkg_pad_name
            {
                builder
                    .problem
                    .package_pairs
                    .insert(((*a).min(*b), (*a).max(*b)));
            }
        }
        for polygon in &dev.polygons {
            let first = builder.problem.obstacles.len();
            builder.add_copper_polygon(
                &transform.map(&polygon.path),
                *polygon.line_width,
                polygon.filled,
                transform.map(&polygon.layer),
                RoutingObject::new(Kind::Polygon, polygon.uuid, device),
            );
            if let Some(tie) = data
                .net_ties
                .iter()
                .find(|tie| tie.component.0 == *device_uuid && tie.polygon == Some(polygon.uuid))
            {
                let members: Vec<_> = tie
                    .pads
                    .keys()
                    .filter_map(|id| {
                        builder
                            .terminals_by_anchor
                            .get(&TraceAnchor::FootprintPad {
                                device: *device_uuid,
                                pad: *id,
                            })
                            .copied()
                    })
                    .collect();
                if members.len() == tie.pads.len() {
                    for obstacle in first..builder.problem.obstacles.len() {
                        builder.problem.tie_pads.insert(obstacle, members.clone());
                    }
                }
            }
        }
        for circle in &dev.circles {
            let layer = transform.map(&circle.layer);
            if !copper_layers.contains(&layer) {
                continue;
            }
            let center = transform.map(&circle.center);
            let outer = circle.diameter + *circle.line_width;
            if let Some(diameter) = positive(outer)
                && (circle.filled || *circle.line_width > Length::ZERO)
            {
                builder.add_obstacle(
                    Obstacle::copper(
                        Shape::Circle { center, diameter },
                        LayerScope::single(layer),
                        None,
                    ),
                    RoutingObject::new(Kind::Circle, circle.uuid, device),
                );
            }
        }
        for text in &dev.stroke_texts {
            builder.add_copper_text(text, device);
        }
        builder.add_board_holes(&dev.holes, &transform, device);
        for zone in &dev.zones {
            let layers = zone_layers(zone.footprint_layers, dev.mirror, &copper_layers);
            builder.add_keepout(
                zone.rules,
                &transform.map(&zone.outline),
                layers,
                RoutingObject::new(Kind::Zone, zone.uuid, device),
            );
        }
    }

    // Net segments.
    let mut air_wire_builder = BoardAirWiresBuilder::new(b, p.library(), p.circuit());
    // UUIDs of components, footprint pads and nets all change on a fresh
    // import. Resolve both MST ties and equal-priority routing requests
    // from geometry. Preserve explicit repair endpoints and caller scopes.
    let geometric_order =
        options.negotiated && nets.is_none() && region.is_none() && branches.is_empty();
    if geometric_order {
        air_wire_builder.order_for_routing();
    }
    let routed_nets: BTreeSet<NetSignalId> = p
        .circuit()
        .net_signals()
        .keys()
        .copied()
        .filter(|n| nets.is_none_or(|f| f.contains(n)))
        .collect();
    let mut air_wires = Vec::new();
    let mut outside_region_wires = Vec::new();
    let branch_nets = branches.iter().map(AirWire::net).collect::<BTreeSet<_>>();
    for net in routed_nets.difference(&branch_nets) {
        if options.negotiated && region.is_none() {
            builder.problem.flexible_nets.insert(net.0);
        }
        for wire in air_wire_builder.build_air_wires(*net) {
            if outside_region(region, &wire) {
                outside_region_wires.push(wire);
                continue;
            }
            air_wires.push(wire);
        }
    }
    if geometric_order {
        air_wires.sort_by_key(|wire| {
            let a = wire.p1_position();
            let b = wire.p2_position();
            let name = p
                .circuit()
                .net_signal(wire.net())
                .map(|n| n.name().as_str());
            (a.min(b), a.max(b), name)
        });
    }
    // The nearest air-wire endpoint can be trapped under a package even
    // though its fanout already reaches a free layer. Follow actual trace
    // endpoints, including chains of junctions. Plane contacts may disappear
    // on refill and do not establish a permanent connection here.
    // A sketched line may start anywhere on the copper of its pads.
    let lines = options.sketches.iter().flat_map(|sketch| &sketch.lines);
    let lines = lines
        .map(|line| line.net)
        .filter(|n| branch_nets.contains(n));
    let active: BTreeSet<_> = air_wires.iter().map(AirWire::net).chain(lines).collect();
    let branch_anchors: BTreeSet<_> = branches.iter().flat_map(|w| [w.p1(), w.p2()]).collect();
    let mut junctions = BTreeMap::<Uuid, (Layer, PositiveLength)>::new();
    let mut fixed_edges = Vec::new();
    for segment in b.net_segments().values() {
        let Some(net) = segment.net() else { continue };
        let ordinary = active.contains(&net);
        if !ordinary && !branch_nets.contains(&net) {
            continue;
        }
        for trace in segment.traces().values() {
            if ordinary {
                fixed_edges.push((trace.p1(), trace.p2()));
            }
            for anchor in [trace.p1(), trace.p2()] {
                if let TraceAnchor::Junction(id) = anchor
                    && (ordinary || branch_anchors.contains(&anchor))
                {
                    junctions
                        .entry(id)
                        .and_modify(|(_, width)| *width = (*width).max(trace.width()))
                        .or_insert((trace.layer(), trace.width()));
                }
            }
        }
    }
    for seg in data.segments.values() {
        let net = seg.net;
        for (uuid, pad) in &seg.pads {
            builder.add_pad(pad, TraceAnchor::Pad(*uuid));
        }
        for via in seg.vias.values() {
            let object = RoutingObject::new(Kind::Via, via.uuid, None);
            let layers = builder.layer_scope(
                copper_layers
                    .iter()
                    .copied()
                    .filter(|l| Via::is_on_layer_between(*l, via.start_layer, via.end_layer)),
            );
            let shape = Shape::Circle {
                center: via.position,
                diameter: via.size,
            };
            builder.add_hole(
                vec![Shape::Circle {
                    center: via.position,
                    diameter: via.drill_diameter,
                }],
                true,
                object,
            );
            match net {
                Some(net) => {
                    let anchor = TraceAnchor::Via(via.uuid);
                    let id = builder.problem.add_terminal(Terminal {
                        net,
                        position: via.position,
                        shape,
                        layers,
                        clearance: None,
                    });
                    builder.terminal_anchors.push(anchor);
                    builder.terminals_by_anchor.insert(anchor, id);
                }
                None => builder.add_obstacle(Obstacle::copper(shape, layers, None), object),
            }
        }
        for trace in &seg.traces {
            builder.add_obstacle(
                Obstacle::copper(
                    Shape::Segment {
                        start: trace.p1,
                        end: trace.p2,
                        width: trace.width,
                    },
                    LayerScope::single(trace.layer),
                    net,
                ),
                RoutingObject::new(Kind::Trace, trace.uuid, None),
            );
        }
        if let Some(net) = net {
            for junction in seg.junctions.values() {
                let Some(&(layer, diameter)) = junctions.get(&junction.uuid) else {
                    continue;
                };
                let anchor = TraceAnchor::Junction(junction.uuid);
                let id = builder.problem.add_terminal(Terminal {
                    net,
                    position: junction.position,
                    shape: Shape::Circle {
                        center: junction.position,
                        diameter,
                    },
                    layers: LayerScope::single(layer),
                    clearance: None,
                });
                builder.terminal_anchors.push(anchor);
                builder.terminals_by_anchor.insert(anchor, id);
            }
        }
    }

    // Resolve printed mask windows after all fixed copper is known.
    // These are drawings on the board, separate from ordinary pad openings.
    for polygon in &data.polygons {
        let copper = match polygon.layer {
            Layer::TOP_STOP_MASK => Layer::TOP_COPPER,
            Layer::BOT_STOP_MASK => Layer::BOT_COPPER,
            _ => continue,
        };
        if polygon.filled
            && polygon.path.is_closed()
            && builder
                .problem
                .add_mask_opening(polygon_points(&polygon.path), copper)
        {
            builder
                .obstacle_objects
                .push(RoutingObject::new(Kind::Polygon, polygon.uuid, None));
        }
    }

    // An explicit repair must still reach the exact requested anchors.
    for (a, b) in fixed_edges {
        if let (Some(&a), Some(&b)) = (
            builder.terminals_by_anchor.get(&a),
            builder.terminals_by_anchor.get(&b),
        ) {
            builder.problem.existing_connections.push((a, b));
        }
    }
    // Connections.
    let mut request_wires = Vec::new();
    let mut unsupported = Vec::new();
    for wire in air_wires {
        match (
            builder.air_wire_terminal(b, wire.p1(), wire.p2_position()),
            builder.air_wire_terminal(b, wire.p2(), wire.p1_position()),
        ) {
            (Some(a), Some(b)) if a != b => {
                // The native tree is undirected. Its endpoint order can
                // change when replay gives an identical stub new UUIDs.
                // A* breaks ties differently in reverse. Orient only the
                // grid request, keeping the board and reporting order intact.
                let position = |id: TerminalId| builder.problem.terminals[id.0].position;
                let (from, to) = if position(a) <= position(b) {
                    (a, b)
                } else {
                    (b, a)
                };
                builder.problem.connect(from, to);
                request_wires.push(wire);
            }
            (Some(_), Some(_)) => {}
            _ => unsupported.push(wire),
        }
    }
    let first_branch = request_wires.len();
    for wire in branches {
        let terminal = |anchor: TraceAnchor, position: Point| {
            builder
                .terminals_by_anchor
                .get(&anchor)
                .copied()
                .filter(|id| {
                    let terminal = &builder.problem.terminals[id.0];
                    terminal.net == wire.net().0 && terminal.position == position
                })
                .ok_or_else(|| {
                    Error::InvalidArgument(format!(
                        "Repair anchor {anchor:?} did not survive rip-up."
                    ))
                })
        };
        let a = terminal(wire.p1(), wire.p1_position())?;
        let b = terminal(wire.p2(), wire.p2_position())?;
        builder.problem.connect(a, b);
        request_wires.push(wire.clone());
    }
    for sketch in &options.sketches {
        // Only with the requests of its lines, not for a look at the rules.
        let requested = |line: &SketchLine| branches.iter().any(|wire| wire.net() == line.net);
        if sketch.lines.iter().all(requested) {
            let terminals = &builder.terminals_by_anchor;
            let terminal = |anchor| terminals.get(&anchor).copied();
            sketch.add_to(&mut builder.problem, terminal)?;
        }
    }
    if options.is_sketch_only() && builder.problem.sketches.len() == options.sketches.len() {
        // Nothing leaves the corridors, so a small grid with a fine pitch
        // does. Lines side by side come closer to their clearance on it.
        builder.problem.region = sketch::region(&builder.problem);
        let pitch = &mut builder.problem.rules.grid_pitch;
        *pitch = pitch.or_else(|| positive(sketch::GRID_PITCH));
    }
    Ok(ExtractedProblem {
        problem: builder.problem,
        terminal_anchors: builder.terminal_anchors,
        obstacle_objects: builder.obstacle_objects,
        hole_objects: builder.hole_objects,
        nets: routed_nets,
        request_wires,
        first_branch,
        outside_region: outside_region_wires,
        unsupported,
        via_sizes,
    })
}

/// Returns the trace endpoint for a route node at `position` on `layer`
/// of `net`, looked up in the current board: a via, a terminal pad or an
/// existing junction there, else a new junction.
fn endpoint_at(
    p: &Project,
    board: BoardId,
    extracted: &ExtractedProblem,
    net: NetId,
    position: Point,
    layer: Layer,
) -> Result<TraceEndpoint> {
    let b = resolve::board(p, Some(board))?;
    let net_id = NetSignalId(net);
    for seg in b.net_segments().values() {
        if seg.net() != Some(net_id) {
            continue;
        }
        if let Some(via) = seg
            .vias()
            .values()
            .find(|v| v.position() == position && v.is_on_layer(layer))
        {
            return Ok(TraceEndpoint::Via(via.uuid()));
        }
    }
    for (terminal, anchor) in extracted
        .problem
        .terminals
        .iter()
        .zip(&extracted.terminal_anchors)
    {
        let on_layer = match &terminal.layers {
            LayerScope::All => true,
            LayerScope::Only(layers) => layers.contains(&layer),
        };
        if terminal.net != net || terminal.position != position || !on_layer {
            continue;
        }
        if let TraceAnchor::FootprintPad { device, pad } = anchor {
            return Ok(TraceEndpoint::FootprintPad {
                component: ComponentInstanceId(*device),
                pad: *pad,
            });
        }
    }
    for seg in b.net_segments().values() {
        if seg.net() != Some(net_id) {
            continue;
        }
        for junction in seg.junctions().values() {
            if junction.position() == position
                && seg
                    .junction_layer(&junction.uuid())
                    .is_none_or(|l| l == layer)
            {
                return Ok(TraceEndpoint::Junction(junction.uuid()));
            }
        }
    }
    Ok(TraceEndpoint::Point(position))
}

/// Applies a routing result as traces and vias. Returns the number of new
/// traces and vias.
pub fn apply_result(
    tx: &mut Transaction<'_>,
    board: BoardId,
    extracted: &ExtractedProblem,
    result: &RoutingResult,
) -> Result<(usize, usize)> {
    let mut traces = 0;
    let mut vias = 0;
    // Install all vias before drawing any branch. Interactive via placement
    // snaps junctions within half a trace width, which would move a nearby
    // bend of a previously validated route on the same net. The router has
    // already split the new segments at every exact via and junction.
    for route in &result.routes {
        let net = NetSignalId(route.net);
        let (drill, size) = extracted.via_sizes.get(&net).copied().unwrap_or_default();
        for via in &route.vias {
            let via = Via::new(
                Uuid::new_random(),
                Layer::TOP_COPPER,
                Layer::BOT_COPPER,
                via.position,
                drill,
                size,
                MaskConfig::Off,
            )
            .map_err(|e| Error::InvalidArgument(e.to_string()))?;
            add_via_connected(tx, board, via, Some(net))?;
            vias += 1;
        }
    }
    for route in &result.routes {
        let net = NetSignalId(route.net);
        let branch_ends = (route.request >= extracted.first_branch)
            .then(|| {
                let (Endpoint::Terminal(a), Endpoint::Terminal(b)) = (route.start, route.end)
                else {
                    // Pair validation admits only one branch request per net.
                    return Err(Error::InvalidArgument(
                        "A repaired branch must reach its exact two terminals.".into(),
                    ));
                };
                let [first, last] = [a, b].map(|id| {
                    let terminal = &extracted.problem.terminals[id.0];
                    let endpoint = match extracted.terminal_anchors[id.0] {
                        TraceAnchor::FootprintPad { device, pad } => TraceEndpoint::FootprintPad {
                            component: ComponentInstanceId(device),
                            pad,
                        },
                        TraceAnchor::Pad(id) => TraceEndpoint::BoardPad(id),
                        TraceAnchor::Via(id) => TraceEndpoint::Via(id),
                        TraceAnchor::Junction(id) => TraceEndpoint::Junction(id),
                    };
                    (terminal, endpoint)
                });
                Ok([first, last])
            })
            .transpose()?;
        for segment in &route.segments {
            if segment.start == segment.end {
                continue;
            }
            let endpoint = |position| {
                if let Some((_, anchor)) = branch_ends.iter().flatten().find(|(terminal, _)| {
                    terminal.position == position
                        && match &terminal.layers {
                            LayerScope::All => true,
                            LayerScope::Only(layers) => layers.contains(&segment.layer),
                        }
                }) {
                    return Ok(anchor.clone());
                }
                endpoint_at(
                    tx.project(),
                    board,
                    extracted,
                    route.net,
                    position,
                    segment.layer,
                )
            };
            let (start, end) = (endpoint(segment.start)?, endpoint(segment.end)?);
            if start == end {
                continue;
            }
            tx.run(AddTrace {
                board: Some(board),
                start,
                end,
                points: Vec::new(),
                layer: Some(segment.layer),
                width: Some(segment.width),
                net: Some(NetRef::Id(net)),
            })?;
            traces += 1;
        }
    }
    Ok((traces, vias))
}
