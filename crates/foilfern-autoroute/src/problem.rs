//! The routing problem: board outline, copper layers, obstacles, terminals,
//! connections to route and design rules.
//!
//! Everything is plain data in board coordinates (integer nanometers). The
//! problem does not know about the project model; the caller extracts it from
//! a board and applies the [`RoutingResult`](crate::RoutingResult).

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};

/// Identifier of a net (the UUID of the net signal).
pub type NetId = Uuid;

/// A copper (or keepout) shape.
///
/// Arcs are not supported; the caller flattens curved outlines to polygons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    /// A filled polygon (implicitly closed, the last vertex need not repeat
    /// the first one). Self-intersecting polygons use the even-odd rule.
    Polygon(Vec<Point>),
    /// A filled circle.
    Circle {
        /// Center of the circle.
        center: Point,
        /// Diameter of the circle.
        diameter: PositiveLength,
    },
    /// A straight line with round caps, e.g. a trace or an obround pad.
    Segment {
        /// Start point of the center line.
        start: Point,
        /// End point of the center line.
        end: Point,
        /// Width of the line (diameter of the caps).
        width: PositiveLength,
    },
}

impl Shape {
    /// Creates an axis-aligned rectangle centered at `center`.
    pub fn rect(center: Point, width: Length, height: Length) -> Self {
        let (hw, hh) = (width / 2, height / 2);
        Self::Polygon(vec![
            Point::new(center.x - hw, center.y - hh),
            Point::new(center.x + hw, center.y - hh),
            Point::new(center.x + hw, center.y + hh),
            Point::new(center.x - hw, center.y + hh),
        ])
    }
}

/// The copper layers an object is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerScope {
    /// All copper layers of the board (THT pads, holes, vias).
    All,
    /// Only the listed layers (layers which are not copper layers of the
    /// problem are ignored).
    Only(Vec<Layer>),
}

impl LayerScope {
    /// A single layer.
    pub fn single(layer: Layer) -> Self {
        Self::Only(vec![layer])
    }
}

/// Something the router must keep clear of: copper of existing traces,
/// vias, planes and pads which are not terminals, or keepout areas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Obstacle {
    /// The shape (including the width of traces).
    pub shape: Shape,
    /// The layers the obstacle is on.
    pub layers: LayerScope,
    /// The net of copper obstacles. Routes of this net may touch or cross it
    /// (without being considered connected to it). `None` blocks all nets
    /// (keepouts, copper without net).
    pub net: Option<NetId>,
    /// Clearance required around this obstacle if larger than
    /// [`RoutingRules::clearance`] (e.g. a pad specific copper clearance).
    pub clearance: Option<Length>,
}

impl Obstacle {
    /// Creates a copper obstacle on the given layers.
    pub fn copper(shape: Shape, layers: LayerScope, net: Option<NetId>) -> Self {
        Self {
            shape,
            layers,
            net,
            clearance: None,
        }
    }

    /// Creates a keepout area which blocks all nets on the given layers.
    pub fn keepout(shape: Shape, layers: LayerScope) -> Self {
        Self::copper(shape, layers, None)
    }
}

/// A drilled hole (always through all layers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hole {
    /// A [`Shape::Circle`] for round holes, a [`Shape::Segment`] for slots.
    pub shape: Shape,
    /// Whether the hole is plated. The copper around a plated hole must be
    /// given separately (as terminal or obstacle); the hole itself only keeps
    /// vias at the drill-to-drill clearance. Non-plated holes keep all copper
    /// at [`RoutingRules::npth_clearance`].
    pub plated: bool,
}

/// A point routes connect to: a pad, or a junction or via of an existing,
/// partially routed net.
///
/// Terminals are copper of their net: routes of other nets keep clear of
/// them, so they must not be added again as [`Obstacle`]s. Vias are never
/// placed on terminals (no via-in-pad).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    /// The net of the terminal.
    pub net: NetId,
    /// The anchor point where routes end (the pad position). It should lie
    /// inside `shape`.
    pub position: Point,
    /// The copper shape (pad shape in board coordinates).
    pub shape: Shape,
    /// The layers where routes may connect (THT: all, SMD: one).
    pub layers: LayerScope,
    /// Clearance required around this terminal if larger than
    /// [`RoutingRules::clearance`].
    pub clearance: Option<Length>,
}

/// Index of a terminal in [`RoutingProblem::terminals`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TerminalId(pub usize);

/// Adjacent surface pads on a diagonal row of one footprint. Only use
/// rectangular or round-rect copper with known local dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagonalPair {
    /// Distinct pad terminals in the same row.
    pub pads: [TerminalId; 2],
    /// Land sizes along the row in the footprint frame.
    pub spans: [PositiveLength; 2],
    /// Center spacing in that frame.
    pub pitch: Length,
    /// The caller explicitly requested recovery from a quantized row.
    pub fitted: bool,
}

/// A connection to route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// Connect two terminals of the same net (an air wire).
    Terminals(TerminalId, TerminalId),
    /// Connect all terminals of a net. It is split into air wires (minimum
    /// spanning tree) which are routed like [`Connection::Terminals`].
    Net(NetId),
}

/// Preferred trace direction of a layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreferredDirection {
    /// Along the x axis.
    Horizontal,
    /// Along the y axis.
    Vertical,
}

/// Design rules and router settings.
///
/// The defaults correspond to the upstream default DRC settings (copper
/// clearance 0.2 mm, board clearance 0.3 mm, NPTH clearance 0.25 mm,
/// drill-drill clearance 0.35 mm, drill-board clearance 0.5 mm, annular
/// ring 0.2 mm, PTH drill 0.3 mm).
#[derive(Debug, Clone, PartialEq)]
pub struct RoutingRules {
    /// Trace width of nets without entry in `net_trace_widths`.
    pub trace_width: PositiveLength,
    /// Trace widths of specific nets.
    pub net_trace_widths: BTreeMap<NetId, PositiveLength>,
    /// Optional reduced-width escapes from pads, by net.
    pub neck_downs: BTreeMap<NetId, NeckDown>,
    /// Board minimum copper clearance between different nets.
    pub clearance: Length,
    /// Extra reserve for discretized copper. This never changes the nominal
    /// clearance of either object. Exact pad launches may use the reserve.
    pub copper_margin: Length,
    /// Higher copper clearance required by individual nets.
    pub net_clearances: BTreeMap<NetId, Length>,
    /// Copper to board edge clearance.
    pub board_clearance: Length,
    /// Copper to non-plated hole clearance.
    pub npth_clearance: Length,
    /// Drill to drill clearance (vias to vias and holes).
    pub drill_clearance: Length,
    /// Drill to board edge clearance.
    pub drill_board_clearance: Length,
    /// Drill diameter of new vias.
    pub via_drill: PositiveLength,
    /// Outer diameter of new vias.
    pub via_diameter: PositiveLength,
    /// Cost of a via, expressed as the trace length it is worth.
    pub via_cost: Length,
    /// Cost of a 45° change of heading in grid search, as equivalent trace
    /// length. A 90° turn costs twice as much. None keeps the legacy costs.
    pub bend_cost: Option<Length>,
    /// Per-layer trace cost relative to the default 100%. Never enables layers.
    pub layer_cost_percent: BTreeMap<Layer, u16>,
    /// Layers routes may use; `None` allows all copper layers. Vias always go
    /// through all copper layers.
    pub allowed_layers: Option<Vec<Layer>>,
    /// Per-net restrictions, intersected with the globally allowed layers.
    pub net_layers: BTreeMap<NetId, BTreeSet<Layer>>,
    /// Nets for which the router may not create vias.
    pub no_vias: BTreeSet<NetId>,
    /// Preferred trace direction per layer. Moves against it cost more.
    pub preferred_directions: BTreeMap<Layer, PreferredDirection>,
    /// Pitch of the routing grid; `None` chooses 0.1 mm, coarser for large
    /// boards (to bound memory and time).
    pub grid_pitch: Option<PositiveLength>,
    /// How often a single connection may be ripped up to make room for
    /// another one (rip-up and reroute).
    pub max_rip_ups: u32,
    /// Penalize previously contested locations in later soft searches.
    pub congestion_history: bool,
    /// Enable bounded conflict negotiation and exact-checked exits from
    /// pads temporarily boxed in by other generated routes.
    pub negotiated: bool,
    /// Reconsider non-critical via-bearing leaves after closing every request.
    pub optimize_vias: bool,
    /// Search for a coupled bypass if the analytic launches do not fit.
    pub pair_detours: bool,
    /// Collect bounded rejected-move samples for failed strict searches.
    pub search_evidence: bool,
    /// Retry budget-limited strict searches with an obstacle-aware distance field.
    pub detour_search: bool,
    /// Initial air-wire order within each priority tier.
    pub order: RoutingOrder,
    /// Add exact-checked exits from pads to nearby grid nodes.
    pub pad_escape: bool,
    /// Route these nets first and protect their new copper from lower priority nets.
    pub critical_nets: BTreeSet<NetId>,
}

impl Default for RoutingRules {
    fn default() -> Self {
        Self {
            trace_width: positive(250_000),
            net_trace_widths: BTreeMap::new(),
            neck_downs: BTreeMap::new(),
            clearance: Length::new(200_000),
            copper_margin: Length::ZERO,
            net_clearances: BTreeMap::new(),
            board_clearance: Length::new(300_000),
            npth_clearance: Length::new(250_000),
            drill_clearance: Length::new(350_000),
            drill_board_clearance: Length::new(500_000),
            via_drill: positive(300_000),
            via_diameter: positive(700_000),
            via_cost: Length::new(2_000_000),
            allowed_layers: None,
            net_layers: BTreeMap::new(),
            no_vias: BTreeSet::new(),
            preferred_directions: BTreeMap::new(),
            bend_cost: None,
            layer_cost_percent: BTreeMap::new(),
            grid_pitch: None,
            max_rip_ups: 3,
            congestion_history: false,
            negotiated: false,
            optimize_vias: false,
            pair_detours: true,
            search_evidence: false,
            detour_search: false,
            order: RoutingOrder::Auto,
            pad_escape: false,
            critical_nets: BTreeSet::new(),
        }
    }
}

/// A bounded reduced-width pad escape before the regular grid route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeckDown {
    pub width: PositiveLength,
    pub max_length: PositiveLength,
}

/// Deterministic initial order. Critical nets come first in every order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RoutingOrder {
    /// Constrained first with pad escape enabled, otherwise shortest first.
    #[default]
    Auto,
    ShortestFirst,
    LongestFirst,
    ConstrainedFirst,
    /// Plan shared routing capacity before the detailed searches.
    Regional,
    /// Start with short connections. Try displacement only once per
    /// request in the first pass, leaving further moves for negotiation.
    DeferredRepair,
    /// Assign compatible exits to neighboring pads before the ordinary queue.
    JointEscapes,
}

impl RoutingRules {
    /// Clearance of new copper on this net before checking the other object.
    pub fn clearance_of(&self, net: &NetId) -> Length {
        self.clearance
            .max(self.net_clearances.get(net).copied().unwrap_or_default())
    }

    /// Search clearance including the extra reserve. Apply once, after
    /// taking the maximum of the two objects' physical requirements.
    pub fn guarded(&self, minimum: Length) -> Length {
        Length::new(minimum.to_nm().saturating_add(self.copper_margin.to_nm()))
    }

    /// Returns the trace width of a net.
    pub fn trace_width_of(&self, net: &NetId) -> PositiveLength {
        self.net_trace_widths
            .get(net)
            .copied()
            .unwrap_or(self.trace_width)
    }
}

fn positive(nm: i64) -> PositiveLength {
    // Invariant: only called with positive constants.
    PositiveLength::new(Length::new(nm)).expect("constant is positive")
}

/// Axis-aligned bounds on new copper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoutingRegion {
    min: Point,
    max: Point,
}

impl RoutingRegion {
    pub fn new(min: Point, max: Point) -> Option<Self> {
        (min.x < max.x && min.y < max.y).then_some(Self { min, max })
    }

    pub fn bounds(self) -> (Point, Point) {
        (self.min, self.max)
    }

    /// Whether a disk with this center and radius fits in the region.
    pub fn contains(self, point: Point, radius: Length) -> bool {
        let radius = i128::from(radius.to_nm());
        let inside = |p: Length, min: Length, max: Length| {
            let p = i128::from(p.to_nm());
            p - radius >= i128::from(min.to_nm()) && p + radius <= i128::from(max.to_nm())
        };
        inside(point.x, self.min.x, self.max.x) && inside(point.y, self.min.y, self.max.y)
    }
}

/// Prefer a joint run for two named pad-to-pad nets.
/// The gap is measured between the copper edges of the parallel trunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairPreference {
    pub nets: [NetId; 2],
    pub gap: PositiveLength,
}

/// Connected pour fragments on a physical reference layer. Holes are
/// represented by cut-ins, as in the board's native plane model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferencePlane {
    pub fragments: Vec<Vec<Point>>,
    pub clearance: Length,
}

/// A geometric routing preference. Slotted planes and missing return
/// contacts carry a search cost, without changing clearance permissions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnPath {
    pub reference_net: NetId,
    pub signal_nets: BTreeSet<NetId>,
    pub planes: BTreeMap<Layer, ReferencePlane>,
    pub contacts: Vec<Point>,
    pub contact_radius: PositiveLength,
    /// Cost of an opening as a multiple of its length. The search takes a
    /// detour up to this much longer to avoid the opening.
    pub weight: u32,
}

impl ReturnPath {
    pub const DEFAULT_WEIGHT: u32 = 4;
}

/// Connected copper of a net which carries more than a signal, such as a
/// supply. Traces of other nets can cross it, but go a long way around first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupplyPour {
    pub net: NetId,
    pub layer: Layer,
    pub fragments: Vec<Vec<Point>>,
}

/// A part of a rough way: lines between points on some layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorridorLeg {
    pub layers: Vec<Layer>,
    pub path: Vec<Point>,
    /// How far the center line of a trace may go from the path.
    pub reach: Length,
}

/// Lines along a rough way which the caller gives. New copper of their nets
/// stays inside, and changes the layer only where two legs meet. Several
/// lines run side by side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sketch {
    /// Both ends of each line. The connections have to be requested as well.
    pub lines: Vec<[TerminalId; 2]>,
    pub legs: Vec<CorridorLeg>,
    /// Copper gap between neighbors, if larger than their clearance.
    pub gap: Option<Length>,
    /// Place the lines from left to right as given, instead of like their
    /// terminals.
    pub keep_order: bool,
}

/// The complete description of a routing task.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoutingProblem {
    /// Board outline polygons (outer outline and cutouts, combined with the
    /// even-odd rule).
    pub outline: Vec<Vec<Point>>,
    /// Copper layers of the board, ordered from top to bottom.
    pub copper_layers: Vec<Layer>,
    /// Obstacles (existing copper, keepouts).
    pub obstacles: Vec<Obstacle>,
    /// Drilled holes.
    pub holes: Vec<Hole>,
    /// Terminals, referenced by [`TerminalId`] (index in this list).
    pub terminals: Vec<Terminal>,
    /// Terminals representing pads, eligible for extra local escapes.
    pub pad_terminals: BTreeSet<TerminalId>,
    /// Two distinct SMT pins of one package carrying the same signal.
    /// This hint never substitutes for the layer, region or copper checks.
    pub package_pairs: BTreeSet<(TerminalId, TerminalId)>,
    /// Pads whose flattened copper retains the true axis-aligned extrema.
    /// This permits an exact clearance proof using a separating axis.
    pub exact_pad_bounds: BTreeSet<TerminalId>,
    /// Additional separation proofs for diagonal pin launches.
    pub diagonal_pairs: Vec<DiagonalPair>,
    /// The same envelope guarantee for pads represented by obstacle
    /// indices, in particular unconnected pads beside fine-pitch signals.
    pub exact_pad_obstacles: BTreeSet<usize>,
    /// Mask aperture obstacle indices. A net owns each aperture while
    /// its copper touches it. Empty apertures are available to any one net.
    pub mask_openings: BTreeSet<usize>,
    /// Static bridge obstacles keyed by index. Only the listed pad sites
    /// may launch across their own side of the bridge.
    pub tie_pads: BTreeMap<usize, Vec<TerminalId>>,
    /// Pairs joined by fixed, already routed copper. Either end can be used
    /// when attaching to that connected component. Callers must also supply
    /// the copper geometry as obstacles. These links survive every rip-up.
    pub existing_connections: Vec<(TerminalId, TerminalId)>,
    /// Nets for which the requested pairs form a connectivity tree.
    /// Empty by default. Leave explicit branch endpoints out of this set.
    pub flexible_nets: BTreeSet<NetId>,
    /// Try explicit pairs before individual paths in their priority tier.
    pub pair_preferences: Vec<PairPreference>,
    pub return_path: Option<ReturnPath>,
    pub supply_pours: Vec<SupplyPour>,
    /// Ways for some of the connections. A net is in one of them at most.
    pub sketches: Vec<Sketch>,
    /// The connections to route.
    pub connections: Vec<Connection>,
    /// Design rules and settings.
    pub rules: RoutingRules,
    /// Optional bounds for new copper. Existing geometry still affects clearance.
    pub region: Option<RoutingRegion>,
    /// Tighter search bounds for selected nets, within the overall region.
    pub net_regions: BTreeMap<NetId, RoutingRegion>,
}

impl RoutingProblem {
    /// Creates a problem without obstacles, terminals and connections.
    pub fn new(outline: Vec<Vec<Point>>, copper_layers: Vec<Layer>, rules: RoutingRules) -> Self {
        Self {
            outline,
            copper_layers,
            rules,
            ..Self::default()
        }
    }

    /// Adds a terminal and returns its identifier.
    pub fn add_terminal(&mut self, terminal: Terminal) -> TerminalId {
        self.terminals.push(terminal);
        TerminalId(self.terminals.len() - 1)
    }

    /// Adds an obstacle.
    pub fn add_obstacle(&mut self, obstacle: Obstacle) {
        self.obstacles.push(obstacle);
    }

    /// Adds a hole.
    pub fn add_hole(&mut self, hole: Hole) {
        self.holes.push(hole);
    }

    /// Adds a connection between two terminals.
    pub fn connect(&mut self, a: TerminalId, b: TerminalId) {
        self.connections.push(Connection::Terminals(a, b));
    }

    /// Adds a connection of all terminals of a net.
    pub fn connect_net(&mut self, net: NetId) {
        self.connections.push(Connection::Net(net));
    }
}
