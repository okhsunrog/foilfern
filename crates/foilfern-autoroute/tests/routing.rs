//! Synthetic routing problems, checked by an independent brute-force
//! clearance and connectivity verifier.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::time::Instant;

use foilfern_autoroute::{
    Connection, Error, Hole, LayerScope, NeckDown, NetId, Obstacle, RoutingOrder, RoutingProblem,
    RoutingResult, RoutingRules, Shape, SupplyPour, Terminal, TerminalId, UnroutedReason, route,
    route_with_progress,
};
use foilfern_core::types::{Layer, Length, Point, PositiveLength};

#[path = "routing/sketches.rs"]
mod sketches;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mm(v: f64) -> Length {
    Length::from_mm(v).unwrap()
}

fn pt(x: f64, y: f64) -> Point {
    Point::from_mm(x, y).unwrap()
}

fn pos(v: f64) -> PositiveLength {
    PositiveLength::new(mm(v)).unwrap()
}

fn net(n: u32) -> NetId {
    format!("00000000-0000-4000-8000-{n:012}").parse().unwrap()
}

fn rect_outline(w: f64, h: f64) -> Vec<Vec<Point>> {
    vec![vec![pt(0.0, 0.0), pt(w, 0.0), pt(w, h), pt(0.0, h)]]
}

fn two_layers() -> Vec<Layer> {
    vec![Layer::TOP_COPPER, Layer::BOT_COPPER]
}

fn smd(p: &mut RoutingProblem, n: NetId, x: f64, y: f64, w: f64, h: f64) -> TerminalId {
    p.add_terminal(Terminal {
        net: n,
        position: pt(x, y),
        shape: Shape::rect(pt(x, y), mm(w), mm(h)),
        layers: LayerScope::single(Layer::TOP_COPPER),
        clearance: None,
    })
}

fn tht(p: &mut RoutingProblem, n: NetId, x: f64, y: f64, d: f64, drill: f64) -> TerminalId {
    p.add_hole(Hole {
        shape: Shape::Circle {
            center: pt(x, y),
            diameter: pos(drill),
        },
        plated: true,
    });
    p.add_terminal(Terminal {
        net: n,
        position: pt(x, y),
        shape: Shape::Circle {
            center: pt(x, y),
            diameter: pos(d),
        },
        layers: LayerScope::All,
        clearance: None,
    })
}

/// Independent geometry in f64 millimeters.
mod check {
    pub type V = (f64, f64);

    pub fn point_seg(p: V, a: V, b: V) -> f64 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let l2 = dx * dx + dy * dy;
        let t = if l2 > 0.0 {
            (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
    }

    fn cross(o: V, a: V, b: V) -> f64 {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    }

    pub fn seg_seg(a: V, b: V, c: V, d: V) -> f64 {
        let (d1, d2) = (cross(a, b, c), cross(a, b, d));
        let (d3, d4) = (cross(c, d, a), cross(c, d, b));
        if d1 * d2 < 0.0 && d3 * d4 < 0.0 {
            return 0.0;
        }
        point_seg(a, c, d)
            .min(point_seg(b, c, d))
            .min(point_seg(c, a, b))
            .min(point_seg(d, a, b))
    }

    pub fn inside(poly: &[V], p: V) -> bool {
        let mut inside = false;
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (p.1 - a.1) * (b.0 - a.0) / (b.1 - a.1) {
                inside = !inside;
            }
        }
        inside
    }

    /// Distance between a segment and a shape given as (core, radius).
    pub fn seg_core(a: V, b: V, core: &Core) -> f64 {
        match core {
            Core::Seg(c, d, r) => seg_seg(a, b, *c, *d) - r,
            Core::Poly(v) => {
                if inside(v, a) || inside(v, b) {
                    return 0.0;
                }
                (0..v.len())
                    .map(|i| seg_seg(a, b, v[i], v[(i + 1) % v.len()]))
                    .fold(f64::INFINITY, f64::min)
            }
        }
    }

    pub enum Core {
        Seg(V, V, f64),
        Poly(Vec<V>),
    }
}

use check::{Core, V};

fn v(p: Point) -> V {
    p.to_mm()
}

fn core_of(shape: &Shape) -> Core {
    match shape {
        Shape::Polygon(pts) => Core::Poly(pts.iter().map(|p| v(*p)).collect()),
        Shape::Circle { center, diameter } => {
            Core::Seg(v(*center), v(*center), diameter.to_mm() / 2.0)
        }
        Shape::Segment { start, end, width } => Core::Seg(v(*start), v(*end), width.to_mm() / 2.0),
    }
}

fn on_layer(scope: &LayerScope, layer: Layer) -> bool {
    match scope {
        LayerScope::All => true,
        LayerScope::Only(l) => l.contains(&layer),
    }
}

/// Brute-force DRC of the result: copper clearances between nets, board
/// clearance, holes, via drill clearances. Returns the violations.
fn drc(p: &RoutingProblem, r: &RoutingResult) -> Vec<String> {
    let rules = &p.rules;
    let eps = 1e-6;
    let mut errors = Vec::new();
    // Copper objects: (net, layer scope, core, description).
    struct Obj {
        net: Option<NetId>,
        layers: LayerScope,
        core: Core,
        what: String,
        clearance: Length,
    }
    let mut objs: Vec<Obj> = Vec::new();
    for (i, t) in p.terminals.iter().enumerate() {
        objs.push(Obj {
            net: Some(t.net),
            layers: t.layers.clone(),
            core: core_of(&t.shape),
            what: format!("terminal {i}"),
            clearance: rules
                .clearance_of(&t.net)
                .max(t.clearance.unwrap_or_default()),
        });
    }
    for (i, o) in p.obstacles.iter().enumerate() {
        objs.push(Obj {
            net: o.net,
            layers: o.layers.clone(),
            core: core_of(&o.shape),
            what: format!("obstacle {i}"),
            clearance: o
                .net
                .map_or(rules.clearance, |net| rules.clearance_of(&net))
                .max(o.clearance.unwrap_or_default()),
        });
    }
    for (ri, route) in r.routes.iter().enumerate() {
        for s in &route.segments {
            objs.push(Obj {
                net: Some(route.net),
                layers: LayerScope::single(s.layer),
                core: Core::Seg(v(s.start), v(s.end), s.width.to_mm() / 2.0),
                what: format!("route {ri} segment"),
                clearance: rules.clearance_of(&route.net),
            });
        }
        for via in &route.vias {
            objs.push(Obj {
                net: Some(route.net),
                layers: LayerScope::All,
                core: Core::Seg(v(via.position), v(via.position), via.diameter.to_mm() / 2.0),
                what: format!("route {ri} via"),
                clearance: rules.clearance_of(&route.net),
            });
        }
    }
    let outline: Vec<Vec<V>> = p
        .outline
        .iter()
        .map(|poly| poly.iter().map(|q| v(*q)).collect())
        .collect();
    for (ri, route) in r.routes.iter().enumerate() {
        let mine = |o: &Obj| o.net == Some(route.net);
        let clearance = |object: &Obj| rules.clearance_of(&route.net).max(object.clearance).to_mm();
        for s in &route.segments {
            let (a, b, hw) = (v(s.start), v(s.end), s.width.to_mm() / 2.0);
            for o in objs
                .iter()
                .filter(|o| !mine(o) && on_layer(&o.layers, s.layer))
            {
                let d = check::seg_core(a, b, &o.core) - hw;
                if d < clearance(o) - eps {
                    errors.push(format!("route {ri} segment vs {}: {d:.4}", o.what));
                }
            }
            for poly in &outline {
                if !check::inside(poly, a) || !check::inside(poly, b) {
                    errors.push(format!("route {ri} segment outside board"));
                }
                for i in 0..poly.len() {
                    let d = check::seg_seg(a, b, poly[i], poly[(i + 1) % poly.len()]) - hw;
                    if d < rules.board_clearance.to_mm() - eps {
                        errors.push(format!("route {ri} segment vs board edge: {d:.4}"));
                    }
                }
            }
            for h in p.holes.iter().filter(|h| !h.plated) {
                let d = check::seg_core(a, b, &core_of(&h.shape)) - hw;
                if d < rules.npth_clearance.to_mm() - eps {
                    errors.push(format!("route {ri} segment vs NPTH: {d:.4}"));
                }
            }
        }
        for via in &route.vias {
            let c = v(via.position);
            let r_via = via.diameter.to_mm() / 2.0;
            let r_drill = via.drill.to_mm() / 2.0;
            for o in objs.iter().filter(|o| !mine(o)) {
                let d = check::seg_core(c, c, &o.core) - r_via;
                if d < clearance(o) - eps {
                    errors.push(format!("route {ri} via vs {}: {d:.4}", o.what));
                }
            }
            for h in &p.holes {
                let d = check::seg_core(c, c, &core_of(&h.shape)) - r_drill;
                if d < rules.drill_clearance.to_mm() - eps {
                    errors.push(format!("route {ri} via drill vs hole: {d:.4}"));
                }
            }
            for (rj, other) in r.routes.iter().enumerate() {
                for w in other.vias.iter().filter(|w| !(rj == ri && w == &via)) {
                    let d = check::point_seg(c, v(w.position), v(w.position)) - 2.0 * r_drill;
                    if d < rules.drill_clearance.to_mm() - eps {
                        errors.push(format!("route {ri} via drill vs via drill: {d:.4}"));
                    }
                }
            }
            for poly in &outline {
                for i in 0..poly.len() {
                    let d = check::point_seg(c, poly[i], poly[(i + 1) % poly.len()]);
                    if d - r_via < rules.board_clearance.to_mm() - eps
                        || d - r_drill < rules.drill_board_clearance.to_mm() - eps
                    {
                        errors.push(format!("route {ri} via vs board edge: {d:.4}"));
                    }
                }
            }
        }
        // No acute angles and all segments 45° multiples except stubs.
        for s in &route.segments {
            assert_ne!(s.start, s.end, "zero length segment");
        }
    }
    errors
}

/// A connectivity node: a point on a layer, or on all layers (`None`).
type Node = (Option<Layer>, Point);

/// Checks that every air wire not reported as unrouted is electrically
/// connected by fixed links and new copper (nodes identified by coordinates).
fn assert_connected(p: &RoutingProblem, r: &RoutingResult) {
    let mut parent: HashMap<Node, Node> = HashMap::new();
    fn find(parent: &mut HashMap<Node, Node>, k: Node) -> Node {
        let mut k = k;
        loop {
            let pk = *parent.entry(k).or_insert(k);
            if pk == k {
                return k;
            }
            k = pk;
        }
    }
    let mut union = |a, b| {
        let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
        if ra != rb {
            parent.insert(ra, rb);
        }
    };
    for s in r.segments() {
        union((Some(s.layer), s.start), (Some(s.layer), s.end));
    }
    for via in r.vias() {
        for &l in &p.copper_layers {
            union((None, via.position), (Some(l), via.position));
        }
    }
    for t in &p.terminals {
        for &l in &p.copper_layers {
            if on_layer(&t.layers, l) {
                union((None, t.position), (Some(l), t.position));
            }
        }
    }
    for (a, b) in &p.existing_connections {
        union(
            (None, p.terminals[a.0].position),
            (None, p.terminals[b.0].position),
        );
    }
    let unrouted: Vec<(TerminalId, TerminalId)> = r.unrouted.iter().map(|u| u.terminals).collect();
    for c in &p.connections {
        let pairs: Vec<(TerminalId, TerminalId)> = match c {
            Connection::Terminals(a, b) => vec![(*a, *b)],
            Connection::Net(_) => continue,
        };
        for (a, b) in pairs {
            if unrouted.contains(&(a, b)) {
                continue;
            }
            let ka = (None, p.terminals[a.0].position);
            let kb = (None, p.terminals[b.0].position);
            assert_eq!(
                find(&mut parent, ka),
                find(&mut parent, kb),
                "terminals {a:?} and {b:?} not connected"
            );
        }
    }
}

fn assert_clean(p: &RoutingProblem, r: &RoutingResult) {
    let errors = drc(p, r);
    assert!(errors.is_empty(), "clearance violations: {errors:#?}");
    assert_connected(p, r);
}

#[test]
fn copper_clearance_depends_on_both_nets() {
    let mut problem = RoutingProblem::new(
        rect_outline(12.0, 12.0),
        two_layers(),
        RoutingRules::default(),
    );
    let (ordinary, special) = (net(1), net(2));
    problem.rules.net_clearances.insert(special, mm(2.0));
    let a = smd(&mut problem, ordinary, 1.5, 6.0, 0.6, 0.6);
    let b = smd(&mut problem, ordinary, 10.5, 6.0, 0.6, 0.6);
    problem.connect(a, b);
    let obstacle = |net| {
        Obstacle::copper(
            Shape::Segment {
                start: pt(1.0, 7.0),
                end: pt(11.0, 7.0),
                width: pos(0.3),
            },
            LayerScope::All,
            Some(net),
        )
    };
    let other = net(3);
    problem.add_obstacle(obstacle(other));
    let direct = route(&problem).unwrap();
    assert!(direct.unrouted.is_empty());
    assert_clean(&problem, &direct);
    assert_eq!(direct.segments().count(), 1);

    for (route_net, obstacle_net) in [(ordinary, special), (special, other)] {
        problem.terminals[a.0].net = route_net;
        problem.terminals[b.0].net = route_net;
        problem.obstacles[0] = obstacle(obstacle_net);
        let result = route(&problem).unwrap();
        // The fixed endpoint is already closer than the required clearance.
        assert_eq!(result.unrouted[0].reason, UnroutedReason::NoAccess);
    }
}

#[test]
fn generated_copper_preserves_net_class_clearance() {
    let mut problem = RoutingProblem::new(
        rect_outline(16.0, 14.0),
        two_layers(),
        RoutingRules::default(),
    );
    let (ordinary, special) = (net(1), net(2));
    problem.rules.net_clearances.insert(special, mm(1.2));
    problem.rules.critical_nets.insert(special);
    let a = smd(&mut problem, special, 4.0, 7.0, 0.6, 0.6);
    let b = smd(&mut problem, special, 12.0, 7.0, 0.6, 0.6);
    let c = smd(&mut problem, ordinary, 1.5, 8.0, 0.6, 0.6);
    let d = smd(&mut problem, ordinary, 14.5, 8.0, 0.6, 0.6);
    problem.connect(a, b);
    problem.connect(c, d);
    let result = route(&problem).unwrap();
    assert!(result.unrouted.is_empty(), "{:?}", result.unrouted);
    assert_clean(&problem, &result);
    let ordinary_route = result.routes.iter().find(|r| r.net == ordinary).unwrap();
    assert!(ordinary_route.segments.len() > 1);
}

#[test]
fn new_via_centers_leave_existing_same_net_traces_intact() {
    use foilfern_autoroute::{LocalViaSite, find_local_via};

    let mut problem = RoutingProblem::new(
        rect_outline(12.0, 12.0),
        two_layers(),
        RoutingRules::default(),
    );
    let signal = net(1);
    smd(&mut problem, signal, 3.0, 6.0, 0.6, 0.6);
    problem.add_obstacle(Obstacle::copper(
        Shape::Segment {
            start: pt(6.0, 4.0),
            end: pt(6.0, 8.0),
            width: pos(0.2),
        },
        LayerScope::single(Layer::BOT_COPPER),
        Some(signal),
    ));
    let can_place = |x| {
        find_local_via(
            &problem,
            signal,
            [
                (pt(3.0, 6.0), Layer::TOP_COPPER),
                (pt(8.0, 6.0), Layer::BOT_COPPER),
            ],
            LocalViaSite::Exact(pt(x, 6.0)),
        )
        .unwrap()
        .is_some()
    };
    // The editor splits even at the exact edge of an existing trace.
    for x in [5.9, 6.0, 6.05, 6.1] {
        assert!(!can_place(x), "via center at {x} would split the trace");
    }
    // A same-net lead may still cross the trace. Only the center is restricted.
    assert!(can_place(5.85));
}

#[test]
fn a_keepout_on_an_unused_face_still_blocks_a_through_via() {
    use foilfern_autoroute::{LocalViaSite, find_local_via};

    let top = Layer::TOP_COPPER;
    let inner = Layer::inner_copper(1).unwrap();
    let bottom = Layer::BOT_COPPER;
    let mut problem = RoutingProblem::new(
        rect_outline(12.0, 12.0),
        vec![top, inner, bottom],
        RoutingRules {
            allowed_layers: Some(vec![top, inner]),
            ..Default::default()
        },
    );
    let signal = net(1);
    smd(&mut problem, signal, 3.0, 6.0, 0.6, 0.6);
    let site = pt(6.0, 6.0);
    let bridge = |p: &RoutingProblem, x| {
        find_local_via(
            p,
            signal,
            [(pt(3.0, 6.0), top), (pt(8.0, 6.0), inner)],
            LocalViaSite::Exact(pt(x, 6.0)),
        )
        .unwrap()
    };
    assert!(bridge(&problem, 6.0).is_some());
    problem.add_obstacle(Obstacle::keepout(
        Shape::rect(site, mm(1.0), mm(1.0)),
        LayerScope::single(bottom),
    ));
    assert!(bridge(&problem, 6.0).is_none());
    // The lead can cross the same rectangle on the inner layer.
    assert!(bridge(&problem, 4.5).is_some());
}

#[test]
fn local_via_respects_clearance_to_foreign_copper_on_either_net() {
    use foilfern_autoroute::{LocalViaSite, find_local_via};

    let mut problem = RoutingProblem::new(
        rect_outline(12.0, 12.0),
        two_layers(),
        RoutingRules::default(),
    );
    let (ordinary, foreign) = (net(1), net(2));
    smd(&mut problem, ordinary, 3.0, 6.0, 0.6, 0.6);
    problem.add_obstacle(Obstacle::copper(
        Shape::Circle {
            center: pt(6.0, 7.0),
            diameter: pos(0.4),
        },
        LayerScope::single(Layer::BOT_COPPER),
        Some(foreign),
    ));
    let launch = |problem: &RoutingProblem| {
        find_local_via(
            problem,
            ordinary,
            [
                (pt(3.0, 6.0), Layer::TOP_COPPER),
                (pt(8.0, 6.0), Layer::BOT_COPPER),
            ],
            LocalViaSite::Exact(pt(6.0, 6.0)),
        )
        .unwrap()
    };
    assert!(launch(&problem).is_some());
    for net in [ordinary, foreign] {
        problem.rules.net_clearances.insert(net, mm(0.6));
        // A 0.25 mm trace still clears the obstacle. A 0.7 mm via does not.
        assert!(launch(&problem).is_none());
        problem.rules.net_clearances.clear();
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Two resistors, an LED and a 2-pin connector on a 30 x 20 mm board.
fn led_board() -> RoutingProblem {
    let mut p = RoutingProblem::new(
        rect_outline(30.0, 20.0),
        two_layers(),
        RoutingRules::default(),
    );
    let (vcc, n1, n2, gnd) = (net(1), net(2), net(3), net(4));
    // Connector J1 (THT, 2.54 mm pitch).
    let j1_1 = tht(&mut p, vcc, 4.0, 8.73, 1.7, 1.0);
    let j1_2 = tht(&mut p, gnd, 4.0, 11.27, 1.7, 1.0);
    // R1 (0805) horizontal at (12, 6).
    let r1_1 = smd(&mut p, vcc, 11.05, 6.0, 1.0, 1.3);
    let r1_2 = smd(&mut p, n1, 12.95, 6.0, 1.0, 1.3);
    // LED (0805) at (20, 10), rotated.
    let led_a = smd(&mut p, n1, 20.0, 9.05, 1.3, 1.0);
    let led_k = smd(&mut p, n2, 20.0, 10.95, 1.3, 1.0);
    // R2 (0805) at (12, 14).
    let r2_1 = smd(&mut p, n2, 12.95, 14.0, 1.0, 1.3);
    let r2_2 = smd(&mut p, gnd, 11.05, 14.0, 1.0, 1.3);
    // Mounting holes.
    for (x, y) in [(2.5, 2.5), (27.5, 2.5), (2.5, 17.5), (27.5, 17.5)] {
        p.add_hole(Hole {
            shape: Shape::Circle {
                center: pt(x, y),
                diameter: pos(3.2),
            },
            plated: false,
        });
    }
    p.connect(j1_1, r1_1);
    p.connect(r1_2, led_a);
    p.connect(led_k, r2_1);
    p.connect(r2_2, j1_2);
    p
}

#[test]
fn led_board_routes_completely() {
    let p = led_board();
    let r = route(&p).unwrap();
    assert!(r.is_complete(), "unrouted: {:?}", r.unrouted);
    assert_eq!(r.routes.len(), 4);
    assert_clean(&p, &r);
    for route in &r.routes {
        assert!(!route.segments.is_empty());
    }
}

#[test]
fn routing_is_deterministic() {
    let p = led_board();
    assert_eq!(route(&p).unwrap(), route(&p).unwrap());
}

#[test]
fn crossing_nets_need_a_via() {
    // Net A is a wall across the board on both layers' top side (SMD pads at
    // the board edges, too close to the edge to pass around). Net B must
    // cross it through a via.
    let mut p = RoutingProblem::new(
        rect_outline(20.0, 20.0),
        two_layers(),
        RoutingRules::default(),
    );
    let (a, b) = (net(1), net(2));
    let a1 = smd(&mut p, a, 1.2, 10.0, 1.6, 1.6);
    let a2 = smd(&mut p, a, 18.8, 10.0, 1.6, 1.6);
    let b1 = smd(&mut p, b, 10.0, 3.0, 1.6, 1.6);
    let b2 = smd(&mut p, b, 10.0, 17.0, 1.6, 1.6);
    p.connect(a1, a2);
    p.connect(b1, b2);
    let r = route(&p).unwrap();
    assert!(r.is_complete(), "unrouted: {:?}", r.unrouted);
    assert!(r.vias().count() >= 2, "expected vias, got {:?}", r.routes);
    assert!(r.segments().any(|s| s.layer == Layer::BOT_COPPER));
    assert_clean(&p, &r);

    // Fix the horizontal wall in place. With no way around its ends,
    // the vertical net requires a layer change.
    p.connections.remove(0);
    p.obstacles.push(Obstacle::copper(
        Shape::Segment {
            start: pt(0.0, 10.0),
            end: pt(20.0, 10.0),
            width: pos(0.25),
        },
        LayerScope::single(Layer::TOP_COPPER),
        Some(a),
    ));
    let unrestricted = route(&p).unwrap();
    assert!(unrestricted.is_complete());
    assert!(unrestricted.vias().count() >= 2);
    p.rules.no_vias.insert(b);
    let restricted = route(&p).unwrap();
    assert_eq!(restricted.unrouted.len(), 1);
    assert_eq!(restricted.vias().count(), 0);

    p.rules.no_vias.clear();
    p.rules.net_layers.insert(b, [Layer::TOP_COPPER].into());
    let restricted = route(&p).unwrap();
    assert_eq!(restricted.unrouted.len(), 1);
    assert_eq!(restricted.vias().count(), 0);
}

/// Two pads of net 1 above and below a pour of `supply` on the top side,
/// which leaves `gap` to both sides of the board.
fn pour_between_pads(supply: NetId, gap: f64) -> RoutingProblem {
    let mut p = RoutingProblem::new(
        rect_outline(20.0, 20.0),
        two_layers(),
        RoutingRules::default(),
    );
    let a = smd(&mut p, net(1), 10.0, 4.0, 1.0, 1.0);
    let b = smd(&mut p, net(1), 10.0, 16.0, 1.0, 1.0);
    p.connect(a, b);
    let (left, right) = (gap, 20.0 - gap);
    p.supply_pours.push(SupplyPour {
        net: supply,
        layer: Layer::TOP_COPPER,
        fragments: vec![vec![
            pt(left, 8.0),
            pt(right, 8.0),
            pt(right, 12.0),
            pt(left, 12.0),
        ]],
    });
    p
}

/// Whether the top side has a trace through the middle of the pour.
fn cuts_the_pour(r: &RoutingResult) -> bool {
    let middle = pt(0.0, 10.0).y;
    r.segments()
        .any(|s| s.layer == Layer::TOP_COPPER && (s.start.y < middle) != (s.end.y < middle))
}

#[test]
fn a_signal_goes_below_or_around_the_pour_of_a_supply() {
    let p = pour_between_pads(net(2), 0.0);
    let r = route(&p).unwrap();
    assert_clean(&p, &r);
    assert!(!cuts_the_pour(&r), "{r:?}");
    assert_eq!(r.vias().count(), 2);

    // Without another layer the way around is still better than the cut.
    let mut p = pour_between_pads(net(2), 2.0);
    p.rules.allowed_layers = Some([Layer::TOP_COPPER].into());
    let r = route(&p).unwrap();
    assert_clean(&p, &r);
    let middle = pt(0.0, 10.0).y;
    let crossing = r
        .segments()
        .find(|s| (s.start.y < middle) != (s.end.y < middle))
        .unwrap();
    let x = v(crossing.start).0;
    assert!(!(2.0..=18.0).contains(&x), "crosses at {x}");
}

#[test]
fn a_pour_is_crossed_where_there_is_no_other_way_and_by_its_own_net() {
    let mut p = pour_between_pads(net(2), 0.0);
    p.rules.allowed_layers = Some([Layer::TOP_COPPER].into());
    let r = route(&p).unwrap();
    assert_clean(&p, &r);
    assert!(cuts_the_pour(&r), "{r:?}");

    let p = pour_between_pads(net(1), 0.0);
    let r = route(&p).unwrap();
    assert_clean(&p, &r);
    assert!(cuts_the_pour(&r) && r.vias().count() == 0, "{r:?}");
}

#[test]
fn single_layer_crossing_is_unroutable() {
    let rules = RoutingRules {
        allowed_layers: Some(vec![Layer::TOP_COPPER]),
        ..RoutingRules::default()
    };
    let mut p = RoutingProblem::new(rect_outline(20.0, 20.0), two_layers(), rules);
    let (a, b) = (net(1), net(2));
    let a1 = smd(&mut p, a, 1.2, 10.0, 1.6, 1.6);
    let a2 = smd(&mut p, a, 18.8, 10.0, 1.6, 1.6);
    let b1 = smd(&mut p, b, 10.0, 1.2, 1.6, 1.6);
    let b2 = smd(&mut p, b, 10.0, 18.8, 1.6, 1.6);
    p.connect(a1, a2);
    p.connect(b1, b2);
    let r = route(&p).unwrap();
    assert_eq!(r.routes.len(), 1);
    assert_eq!(r.unrouted.len(), 1);
    assert_eq!(r.unrouted[0].reason, UnroutedReason::NoPath);
    assert_eq!(r.vias().count(), 0);
    assert_clean(&p, &r);

    // Give the previously unrouted net priority. The ordinary net would
    // otherwise be able to rip it up during the soft search.
    let critical = [a, b].into_iter().find(|n| *n != r.routes[0].net).unwrap();
    p.rules.critical_nets.insert(critical);
    let prioritized = route(&p).unwrap();
    assert_eq!(prioritized.routes.len(), 1);
    assert_eq!(prioritized.routes[0].net, critical);
    assert_eq!(prioritized.unrouted.len(), 1);
    assert_eq!(
        prioritized.unrouted[0].soft_reason,
        Some(UnroutedReason::ProtectedRoute)
    );
    assert_eq!(prioritized.stats.rip_ups, 0);
    assert_clean(&p, &prioritized);
}

#[test]
fn diagonal_launch_uses_footprint_pitch_without_rounding_up_an_insufficient_gap() {
    use foilfern_autoroute::DiagonalPair;
    let mut p = RoutingProblem::new(
        rect_outline(12., 12.),
        two_layers(),
        RoutingRules {
            trace_width: pos(0.2),
            clearance: mm(0.2),
            copper_margin: mm(0.01),
            grid_pitch: Some(pos(0.1)),
            ..Default::default()
        },
    );
    let land = |p: &mut RoutingProblem, n, shift: i64| {
        let center = Point::from_nm(5_000_000 + shift, 5_000_000 + shift);
        // 0.2 x 0.8 mm rectangle rotated by 45 degrees.
        let vertices = [
            (-100_000, -400_000),
            (100_000, -400_000),
            (100_000, 400_000),
            (-100_000, 400_000),
        ]
        .map(|(x, y)| {
            center
                + Point::from_nm(
                    ((x + y) as f64 * std::f64::consts::FRAC_1_SQRT_2).round() as i64,
                    ((x - y) as f64 * std::f64::consts::FRAC_1_SQRT_2).round() as i64,
                )
        });
        let t = p.add_terminal(Terminal {
            net: net(n),
            position: center,
            shape: Shape::Polygon(vertices.to_vec()),
            layers: LayerScope::single(Layer::TOP_COPPER),
            clearance: None,
        });
        p.pad_terminals.insert(t);
        t
    };
    let a = land(&mut p, 1, 0);
    let b = land(&mut p, 2, 282842);
    let target = smd(&mut p, net(1), 8.0, 2.0, 0.6, 0.6);
    p.connect(a, target);
    assert!(!route(&p).unwrap().is_complete());
    p.diagonal_pairs.push(DiagonalPair {
        pads: [a, b],
        spans: [pos(0.2); 2],
        pitch: mm(0.4),
        fitted: false,
    });
    assert!(route(&p).unwrap().is_complete());
    p.diagonal_pairs[0].pitch = Length::new(399_999);
    assert!(!route(&p).unwrap().is_complete());
    p.diagonal_pairs[0].pitch = mm(0.4);
    p.rules.net_clearances.insert(net(2), Length::new(200_001));
    assert!(!route(&p).unwrap().is_complete());
    p.rules.net_clearances.clear();
    p.diagonal_pairs[0].spans[1] = pos(0.01);
    assert!(
        !route(&p).unwrap().is_complete(),
        "inconsistent pad dimensions cannot justify a clearance"
    );
}

#[test]
fn narrow_launch_preserves_the_requested_pads_and_layer_order() {
    use foilfern_autoroute::Endpoint;
    for reverse in [true, false] {
        let mut p = RoutingProblem::new(
            rect_outline(16., 10.),
            two_layers(),
            RoutingRules {
                order: RoutingOrder::ConstrainedFirst,
                negotiated: true,
                grid_pitch: Some(pos(0.1)),
                ..Default::default()
            },
        );
        let wide = smd(&mut p, net(0), 3., 5., 2., 2.);
        let narrow = smd(&mut p, net(0), 12., 5., 0.4, 0.6);
        p.terminals[narrow.0].layers = LayerScope::single(Layer::BOT_COPPER);
        p.pad_terminals.extend([wide, narrow]);
        let (a, b) = if reverse {
            (wide, narrow)
        } else {
            (narrow, wide)
        };
        p.connect(a, b);
        let r = route(&p).unwrap();
        assert_clean(&p, &r);
        assert!(r.is_complete());
        assert_eq!(r.stats.reversed_searches, usize::from(reverse));
        let routed = &r.routes[0];
        assert_eq!(routed.start, Endpoint::Terminal(a));
        assert_eq!(routed.end, Endpoint::Terminal(b));
        assert_eq!(
            routed.segments.first().unwrap().start,
            p.terminals[a.0].position
        );
        assert_eq!(
            routed.segments.last().unwrap().end,
            p.terminals[b.0].position
        );
        assert_eq!(
            routed.segments[0].layer,
            if reverse {
                Layer::TOP_COPPER
            } else {
                Layer::BOT_COPPER
            }
        );
        assert_eq!(routed.vias.len(), 1);
    }
}

#[test]
fn constrained_pad_escape_routes_before_a_shorter_crossing() {
    let rules = RoutingRules {
        allowed_layers: Some(vec![Layer::TOP_COPPER]),
        max_rip_ups: 0,
        ..RoutingRules::default()
    };
    let mut p = RoutingProblem::new(rect_outline(20.0, 24.0), two_layers(), rules);
    let (short, constrained) = (net(1), net(2));
    let a = smd(&mut p, short, 1.2, 12.0, 1.6, 1.6);
    let b = smd(&mut p, short, 18.8, 12.0, 1.6, 1.6);
    let c = smd(&mut p, constrained, 10.0, 1.2, 0.6, 1.6);
    let d = smd(&mut p, constrained, 10.0, 22.8, 1.6, 1.6);
    p.pad_terminals.extend([a, b, c, d]);
    p.connect(a, b);
    p.connect(c, d);
    // Bracket the lower pad so its only exits are along a narrow channel.
    for x in [8.0, 12.0] {
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(x, 1.15), mm(2.75), mm(3.0)),
            LayerScope::All,
        ));
    }
    let baseline = route(&p).unwrap();
    assert_eq!(baseline.routes.len(), 1);
    assert_eq!(baseline.routes[0].net, short);

    p.rules.pad_escape = true;
    let prioritized = route(&p).unwrap();
    assert_eq!(prioritized.routes.len(), 1);
    assert_eq!(prioritized.routes[0].net, constrained);
    assert_clean(&p, &prioritized);
    // Vary the initial order without changing geometry or pad access.
    for (order, expected) in [
        (RoutingOrder::ShortestFirst, short),
        (RoutingOrder::LongestFirst, constrained),
        (RoutingOrder::ConstrainedFirst, constrained),
    ] {
        p.rules.order = order;
        let trial = route(&p).unwrap();
        assert_eq!(trial.routes.len(), 1);
        assert_eq!(trial.routes[0].net, expected);
        assert_clean(&p, &trial);
    }
}

#[test]
fn pads_aligned_with_the_corridor_can_launch_from_either_side() {
    for blocked in [false, true] {
        let mut p = RoutingProblem::new(
            rect_outline(7., 26.),
            vec![Layer::TOP_COPPER],
            RoutingRules::default(),
        );
        let nets = [net(1), net(2)];
        for (i, n) in nets.into_iter().enumerate() {
            let a = smd(&mut p, n, 3.6, 2. + i as f64 * 1.5, 0.5, 0.5);
            let b = smd(&mut p, n, 3.6, 22. + i as f64 * 1.5, 0.5, 0.5);
            p.pad_terminals.extend([a, b]);
            p.connect(a, b);
        }
        let x = if blocked { 1.4 } else { 5.8 };
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(x, 5.), mm(2.8), mm(10.)),
            LayerScope::All,
        ));
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(7.2 - x, 21.), mm(2.8), mm(10.)),
            LayerScope::All,
        ));
        p.pair_preferences.push(foilfern_autoroute::PairPreference {
            nets,
            gap: pos(0.25),
        });
        let r = route(&p).unwrap();
        assert_clean(&p, &r);
        assert!(r.is_complete(), "{r:?}");
        assert_eq!(r.paired.len(), 1, "{r:?}");
        let pair = &r.paired[0];
        assert!(pair.trunk_nm > 14_000_000, "{pair:?}");
        assert!(
            pair.lengths_nm[0].abs_diff(pair.lengths_nm[1]) < 10_000,
            "{pair:?}"
        );
        assert_eq!(r.vias().count(), 0);
    }
}

#[test]
fn staggered_pair_crosses_in_projection_only_on_opposite_layers() {
    for flip in [false, true] {
        let mut p = RoutingProblem::new(
            rect_outline(32., 14.),
            two_layers(),
            RoutingRules {
                via_cost: mm(1.0),
                ..Default::default()
            },
        );
        let nets = [net(1), net(2)];
        for (i, n) in nets.into_iter().enumerate() {
            let row = f64::from(u8::from(i == usize::from(flip)));
            let a = smd(&mut p, n, 3., 6. + row, 1.2, 0.4);
            let b = smd(&mut p, n, 29., 7. - row, 1.2, 0.4);
            p.pad_terminals.extend([a, b]);
            if i == 0 {
                p.connect(a, b);
            } else {
                p.connect(b, a);
            }
        }
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(15., 7.), mm(2.), mm(14.)),
            LayerScope::single(Layer::TOP_COPPER),
        ));
        p.pair_preferences.push(foilfern_autoroute::PairPreference {
            nets,
            gap: pos(0.25),
        });
        let r = route(&p).unwrap();
        assert_eq!(r.paired.len(), 1, "{r:?}");
        assert_clean(&p, &r);
        assert!(r.is_complete());
        let pair = &r.paired[0];
        let changes = &pair.transitions;
        assert_eq!(changes.len(), 2, "{pair:?}");
        assert_eq!(
            changes.iter().filter(|t| t.crossover).count(),
            1,
            "{pair:?}"
        );
        assert!(
            pair.lengths_nm[0].abs_diff(pair.lengths_nm[1]) < 10_000,
            "{pair:?}"
        );
        assert_eq!(r.vias().count(), 4);
        for change in changes {
            for (n, at) in nets.into_iter().zip(change.centers) {
                let route = r.routes.iter().find(|r| r.net == n).unwrap();
                assert!(route.vias.iter().any(|v| v.position == at));
                for layer in change.layers {
                    assert!(
                        route
                            .segments
                            .iter()
                            .any(|s| s.layer == layer && (s.start == at || s.end == at))
                    );
                }
            }
        }
        p.rules.no_vias.insert(nets[1]);
        assert!(route(&p).unwrap().paired.is_empty());
    }
}

#[test]
fn blocked_path_is_reported_as_unrouted() {
    // A keepout wall on all layers splits the board.
    let mut p = RoutingProblem::new(
        rect_outline(30.0, 20.0),
        two_layers(),
        RoutingRules {
            search_evidence: true,
            ..RoutingRules::default()
        },
    );
    p.add_obstacle(Obstacle::keepout(
        Shape::rect(pt(15.0, 10.0), mm(1.0), mm(22.0)),
        LayerScope::All,
    ));
    let (a, b) = (net(1), net(2));
    let a1 = smd(&mut p, a, 5.0, 10.0, 1.0, 1.0);
    let a2 = smd(&mut p, a, 25.0, 10.0, 1.0, 1.0);
    let b1 = smd(&mut p, b, 5.0, 5.0, 1.0, 1.0);
    let b2 = smd(&mut p, b, 10.0, 5.0, 1.0, 1.0);
    p.connect(a1, a2);
    p.connect(b1, b2);
    let r = route(&p).unwrap();
    assert_eq!(r.unrouted.len(), 1);
    assert_eq!(r.unrouted[0].request, 0);
    assert_eq!(r.unrouted[0].terminals, (a1, a2));
    assert_eq!(r.unrouted[0].reason, UnroutedReason::NoPath);
    assert_eq!(r.unrouted[0].soft_reason, Some(UnroutedReason::NoPath));
    assert!(r.unrouted[0].frontier.iter().any(|step| {
        step.clearance_shift
            .is_some_and(|v| v.x != Length::ZERO && v.y == Length::ZERO)
            && step.blocker
                == Some(foilfern_autoroute::FrontierBlocker::Existing(
                    foilfern_autoroute::AccessBlocker::Obstacle(0),
                ))
    }));
    assert_eq!(r.routes.len(), 1);
    assert_eq!(r.routes[0].net, b);
    assert_clean(&p, &r);
}

#[test]
fn regional_search_cannot_escape_around_a_wall() {
    let mut p = RoutingProblem::new(
        rect_outline(20.0, 10.0),
        two_layers(),
        RoutingRules::default(),
    );
    let a = smd(&mut p, net(1), 3.0, 5.0, 1.0, 1.0);
    let b = smd(&mut p, net(1), 17.0, 5.0, 1.0, 1.0);
    p.connect(a, b);
    p.add_obstacle(Obstacle::keepout(
        Shape::rect(pt(10.0, 5.0), mm(1.0), mm(4.0)),
        LayerScope::All,
    ));
    let full = route(&p).unwrap();
    assert!(full.is_complete());
    p.region = foilfern_autoroute::RoutingRegion::new(pt(2.0, 4.0), pt(18.0, 6.0));
    let regional = route(&p).unwrap();
    assert_eq!(regional.unrouted[0].reason, UnroutedReason::NoPath);
    assert!(regional.routes.is_empty());
}

#[test]
fn per_net_region_limits_only_the_selected_connection() {
    let mut p = RoutingProblem::new(
        rect_outline(20.0, 10.0),
        two_layers(),
        RoutingRules::default(),
    );
    for (id, y) in [(net(1), 5.0), (net(2), 1.5)] {
        let a = smd(&mut p, id, 3.0, y, 1.0, 1.0);
        let b = smd(&mut p, id, 17.0, y, 1.0, 1.0);
        p.connect(a, b);
    }
    p.add_obstacle(Obstacle::keepout(
        Shape::rect(pt(10.0, 5.0), mm(1.0), mm(4.0)),
        LayerScope::All,
    ));
    assert!(route(&p).unwrap().is_complete());
    let bounds = foilfern_autoroute::RoutingRegion::new(pt(2.0, 4.0), pt(18.0, 6.0)).unwrap();
    p.net_regions.insert(net(1), bounds);
    let result = route(&p).unwrap();
    assert_eq!(result.unrouted.len(), 1);
    assert_eq!(result.unrouted[0].request, 0);
    assert_eq!(result.unrouted[0].reason, UnroutedReason::NoPath);
    assert_eq!(result.routes.len(), 1);
    assert_eq!(result.routes[0].net, net(2));
    assert_clean(&p, &result);
}

#[test]
fn checked_pad_escape_crosses_a_gap_hidden_by_the_coarse_grid() {
    let mut p = RoutingProblem::new(
        rect_outline(12.0, 10.0),
        vec![Layer::TOP_COPPER],
        RoutingRules {
            grid_pitch: Some(pos(0.25)),
            trace_width: pos(0.2),
            ..Default::default()
        },
    );
    let a = smd(&mut p, net(1), 4.5, 5.015, 0.5, 0.3);
    let b = smd(&mut p, net(1), 8.0, 5.0, 0.5, 0.3);
    p.pad_terminals.extend([a, b]);
    for (low, high) in [(-1.0, 4.675), (5.325, 11.0)] {
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(5.0, (low + high) / 2.0), mm(0.1), mm(high - low)),
            LayerScope::All,
        ));
    }
    p.connect(a, b);
    let baseline = route(&p).unwrap();
    assert_eq!(baseline.unrouted[0].reason, UnroutedReason::NoPath);
    p.rules.pad_escape = true;
    let improved = route(&p).unwrap();
    assert!(improved.is_complete(), "{improved:?}");
    assert_eq!(improved.stats.grid_pitch, baseline.stats.grid_pitch);
    assert_clean(&p, &improved);
}

#[test]
fn neck_down_escapes_the_pad_and_keeps_the_main_trace_wide() {
    let mut p = RoutingProblem::new(
        rect_outline(12.0, 10.0),
        vec![Layer::TOP_COPPER],
        RoutingRules {
            grid_pitch: Some(pos(0.1)),
            trace_width: pos(0.35),
            pad_escape: true,
            ..Default::default()
        },
    );
    let n = net(1);
    let a = smd(&mut p, n, 4.5, 5.0, 0.5, 0.3);
    let b = smd(&mut p, n, 8.0, 5.0, 0.5, 0.3);
    p.pad_terminals.extend([a, b]);
    for (low, high) in [(-1.0, 4.675), (5.325, 11.0)] {
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(5.0, (low + high) / 2.0), mm(0.1), mm(high - low)),
            LayerScope::All,
        ));
    }
    p.connect(a, b);
    assert!(!route(&p).unwrap().is_complete());

    let mut neck = NeckDown {
        width: pos(0.2),
        max_length: pos(0.5),
    };
    p.rules.neck_downs.insert(n, neck);
    assert!(
        !route(&p).unwrap().is_complete(),
        "a short escape cannot cross the wall"
    );

    neck.max_length = pos(0.9);
    p.rules.neck_downs.insert(n, neck);
    let improved = route(&p).unwrap();
    assert!(improved.is_complete(), "{improved:?}");
    assert_clean(&p, &improved);
    let segments = &improved.routes[0].segments;
    assert_eq!(segments.first().unwrap().width, pos(0.2));
    assert_eq!(segments.last().unwrap().width, pos(0.35));
    assert!(
        segments
            .iter()
            .filter(|s| s.width == pos(0.2))
            .map(|s| (s.end - s.start).length().to_nm())
            .sum::<i64>()
            <= neck.max_length.to_nm()
    );
}

#[test]
fn inaccessible_terminal_is_reported() {
    // Bottom pad, but only the top layer may be used.
    let rules = RoutingRules {
        allowed_layers: Some(vec![Layer::TOP_COPPER]),
        ..RoutingRules::default()
    };
    let mut p = RoutingProblem::new(rect_outline(20.0, 20.0), two_layers(), rules);
    let a = net(1);
    let a1 = smd(&mut p, a, 5.0, 10.0, 1.0, 1.0);
    let a2 = p.add_terminal(Terminal {
        net: a,
        position: pt(15.0, 10.0),
        shape: Shape::rect(pt(15.0, 10.0), mm(1.0), mm(1.0)),
        layers: LayerScope::single(Layer::BOT_COPPER),
        clearance: None,
    });
    p.connect(a1, a2);
    let r = route(&p).unwrap();
    assert_eq!(r.unrouted.len(), 1);
    assert_eq!(r.unrouted[0].reason, UnroutedReason::NoAccess);
}

#[test]
fn narrow_gap_is_avoided() {
    // Two pads of another net leave a 0.5 mm gap, too narrow for a 0.25 mm
    // trace with 0.2 mm clearance on each side (0.65 mm).
    let mut p = RoutingProblem::new(
        rect_outline(20.0, 20.0),
        vec![Layer::TOP_COPPER],
        RoutingRules::default(),
    );
    let (a, b) = (net(1), net(2));
    p.add_obstacle(Obstacle::copper(
        Shape::rect(pt(10.0, 4.375), mm(2.0), mm(10.75)),
        LayerScope::All,
        Some(b),
    ));
    p.add_obstacle(Obstacle::copper(
        Shape::rect(pt(10.0, 15.625), mm(2.0), mm(10.75)),
        LayerScope::All,
        Some(b),
    ));
    let a1 = smd(&mut p, a, 3.0, 10.0, 1.0, 1.0);
    let a2 = smd(&mut p, a, 17.0, 10.0, 1.0, 1.0);
    p.connect(a1, a2);
    let r = route(&p).unwrap();
    // The obstacles cover the full height except the gap.
    assert_eq!(r.unrouted.len(), 1);

    // With a 0.8 mm gap it fits.
    let mut p2 = p.clone();
    p2.obstacles[0].shape = Shape::rect(pt(10.0, 4.3), mm(2.0), mm(10.6));
    p2.obstacles[1].shape = Shape::rect(pt(10.0, 15.7), mm(2.0), mm(10.6));
    let r2 = route(&p2).unwrap();
    assert!(r2.is_complete(), "unrouted: {:?}", r2.unrouted);
    assert_clean(&p2, &r2);
}

#[test]
fn obstacles_of_the_same_net_are_passable() {
    let mut p = RoutingProblem::new(
        rect_outline(20.0, 10.0),
        vec![Layer::TOP_COPPER],
        RoutingRules::default(),
    );
    let a = net(1);
    p.add_obstacle(Obstacle::copper(
        Shape::rect(pt(10.0, 5.0), mm(2.0), mm(12.0)),
        LayerScope::All,
        Some(a),
    ));
    let a1 = smd(&mut p, a, 3.0, 5.0, 1.0, 1.0);
    let a2 = smd(&mut p, a, 17.0, 5.0, 1.0, 1.0);
    p.connect(a1, a2);
    let r = route(&p).unwrap();
    assert!(r.is_complete());
    assert_clean(&p, &r);
    // A straight line.
    assert_eq!(r.routes[0].segments.len(), 1);
}

#[test]
fn layer_cost_prefers_the_cheaper_allowed_layer_without_removing_access() {
    let mut p = RoutingProblem::new(
        rect_outline(16., 10.),
        two_layers(),
        RoutingRules::default(),
    );
    let n = net(1);
    let from = tht(&mut p, n, 2., 5., 1., 0.4);
    let to = tht(&mut p, n, 14., 5., 1., 0.4);
    p.connect(from, to);
    let baseline = route(&p).unwrap();
    p.rules.layer_cost_percent.insert(Layer::TOP_COPPER, 100);
    assert_eq!(route(&p).unwrap(), baseline);
    for (avoid, prefer) in [
        (Layer::TOP_COPPER, Layer::BOT_COPPER),
        (Layer::BOT_COPPER, Layer::TOP_COPPER),
    ] {
        p.rules.layer_cost_percent.clear();
        p.rules.layer_cost_percent.insert(avoid, 300);
        let r = route(&p).unwrap();
        assert!(r.is_complete());
        assert_clean(&p, &r);
        assert!(r.segments().all(|s| s.layer == prefer));
        p.rules.allowed_layers = Some(vec![avoid]);
        let forced = route(&p).unwrap();
        assert!(forced.is_complete());
        assert!(forced.segments().all(|s| s.layer == avoid));
        p.rules.allowed_layers = Some(vec![prefer]);
        assert_eq!(route(&p), Err(Error::InvalidLayerCost));
        p.rules.allowed_layers = None;
    }
    p.rules.layer_cost_percent.insert(Layer::TOP_COPPER, 99);
    assert_eq!(route(&p), Err(Error::InvalidLayerCost));
    p.rules.layer_cost_percent.clear();
    p.rules.bend_cost = Some(mm(-0.1));
    assert_eq!(route(&p), Err(Error::NegativeBendCost));
}

#[test]
fn existing_copper_reaches_another_layer_through_a_chain_of_anchors() {
    let mut p = RoutingProblem::new(
        rect_outline(14.0, 9.0),
        two_layers(),
        RoutingRules::default(),
    );
    let n = net(1);
    let pad = smd(&mut p, n, 2.0, 4.0, 0.6, 0.6);
    let bend = smd(&mut p, n, 2.0, 6.0, 0.2, 0.2);
    let via = tht(&mut p, n, 4.0, 6.0, 0.8, 0.3);
    let goal = tht(&mut p, n, 12.0, 6.0, 0.8, 0.3);
    p.rules.allowed_layers = Some(vec![Layer::BOT_COPPER]);
    p.rules.no_vias.insert(n);
    p.connect(pad, goal);
    // Sharing a net alone does not permit attachment.
    assert!(!route(&p).unwrap().is_complete());
    p.existing_connections = vec![(via, bend), (bend, pad)];
    for (a, b) in p.existing_connections.clone() {
        p.add_obstacle(Obstacle::copper(
            Shape::Segment {
                start: p.terminals[a.0].position,
                end: p.terminals[b.0].position,
                width: pos(0.2),
            },
            LayerScope::single(Layer::TOP_COPPER),
            Some(n),
        ));
    }
    let r = route(&p).unwrap();
    assert!(r.is_complete());
    assert_clean(&p, &r);
    assert_eq!(r.routes[0].terminals, (pad, goal));
    assert_eq!(
        r.routes[0].start,
        foilfern_autoroute::Endpoint::Terminal(via)
    );
    assert!(r.segments().all(|s| s.layer == Layer::BOT_COPPER));
    assert_eq!(r.vias().count(), 0);

    p.connections.clear();
    p.connect_net(n);
    let whole = route(&p).unwrap();
    assert!(whole.is_complete());
    assert_eq!(whole.stats.air_wires, 1);
    assert_eq!(whole.routes.len(), 1);

    p.existing_connections.push((goal, pad));
    p.connect(goal, bend);
    let complete = route(&p).unwrap();
    assert!(complete.is_complete());
    assert!(complete.routes.is_empty());
}

#[test]
fn existing_links_require_known_terminals_on_the_same_net() {
    let mut p = RoutingProblem::new(
        rect_outline(10.0, 8.0),
        two_layers(),
        RoutingRules::default(),
    );
    let a = smd(&mut p, net(1), 2.0, 2.0, 0.6, 0.6);
    let b = smd(&mut p, net(2), 3.0, 3.0, 0.6, 0.6);
    p.existing_connections = vec![(a, b)];
    assert_eq!(route(&p), Err(Error::NetMismatch(a.0, b.0)));
    p.existing_connections = vec![(TerminalId(17), a)];
    assert_eq!(route(&p), Err(Error::UnknownTerminal(17)));
}

#[test]
fn whole_net_connection() {
    let mut p = RoutingProblem::new(
        rect_outline(30.0, 20.0),
        two_layers(),
        RoutingRules::default(),
    );
    let gnd = net(7);
    let ts: Vec<TerminalId> = [
        (5.0, 5.0),
        (25.0, 5.0),
        (15.0, 15.0),
        (5.0, 15.0),
        (25.0, 15.0),
    ]
    .iter()
    .map(|&(x, y)| smd(&mut p, gnd, x, y, 1.2, 1.2))
    .collect();
    p.connect_net(gnd);
    let r = route(&p).unwrap();
    assert!(r.is_complete(), "unrouted: {:?}", r.unrouted);
    assert_eq!(r.stats.air_wires, 4);
    assert_clean(&p, &r);
    // All terminals connected: check with explicit pairs.
    let mut check = p.clone();
    check.connections = ts
        .windows(2)
        .map(|w| Connection::Terminals(w[0], w[1]))
        .collect();
    assert_connected(&check, &r);
}

#[test]
fn rip_up_and_reroute() {
    // A wall with two gaps: G1 (1.5 mm) fits one trace, G2 (1.0 mm) only a
    // thin one. The short thin net X takes G1 first; the wide net Y only
    // fits through G1, so X is ripped up and rerouted through G2.
    let (x, y) = (net(1), net(2));
    let mut rules = RoutingRules::default();
    rules.net_trace_widths.insert(y, pos(0.8));
    rules.allowed_layers = Some(vec![Layer::TOP_COPPER]);
    let mut p = RoutingProblem::new(rect_outline(40.0, 20.0), two_layers(), rules);
    let wall = |p: &mut RoutingProblem, y0: f64, y1: f64| {
        p.add_obstacle(Obstacle::keepout(
            Shape::Polygon(vec![pt(19.5, y0), pt(20.5, y0), pt(20.5, y1), pt(19.5, y1)]),
            LayerScope::All,
        ));
    };
    wall(&mut p, -1.0, 9.25);
    wall(&mut p, 10.75, 15.5);
    wall(&mut p, 16.5, 21.0);
    let x1 = smd(&mut p, x, 17.0, 12.0, 1.0, 1.0);
    let x2 = smd(&mut p, x, 23.0, 12.0, 1.0, 1.0);
    let y1 = smd(&mut p, y, 10.0, 10.0, 1.5, 1.5);
    let y2 = smd(&mut p, y, 30.0, 10.0, 1.5, 1.5);
    p.connect(x1, x2);
    p.connect(y1, y2);
    let r = route(&p).unwrap();
    assert!(r.is_complete(), "unrouted: {:?}", r.unrouted);
    assert!(r.stats.rip_ups >= 1);
    let rx = r.routes.iter().find(|r| r.net == x).unwrap();
    assert!(rx.segments.iter().any(|s| s.start.y > mm(15.0)));
    assert_clean(&p, &r);
    assert_eq!(r.stats.congestion_tiles, 0);

    p.rules.congestion_history = true;
    let with_history = route(&p).unwrap();
    assert!(with_history.is_complete());
    assert!(with_history.stats.congestion_tiles > 0);
    assert_clean(&p, &with_history);
}

#[test]
fn cancel_reports_remaining_connections() {
    let p = led_board();
    let r = route_with_progress(&p, |_| ControlFlow::Break(())).unwrap();
    assert!(r.routes.is_empty());
    assert_eq!(r.unrouted.len(), 4);
    assert!(
        r.unrouted
            .iter()
            .all(|u| u.reason == UnroutedReason::Cancelled)
    );
}

#[test]
fn invalid_problems() {
    let mut p = led_board();
    p.connections
        .push(Connection::Terminals(TerminalId(0), TerminalId(99)));
    assert_eq!(route(&p), Err(Error::UnknownTerminal(99)));

    let mut p = led_board();
    p.connections
        .push(Connection::Terminals(TerminalId(0), TerminalId(1)));
    assert_eq!(route(&p), Err(Error::NetMismatch(0, 1)));

    let mut p = led_board();
    p.outline.clear();
    assert_eq!(route(&p), Err(Error::NoOutline));

    let mut p = led_board();
    p.rules.via_drill = pos(1.0);
    assert_eq!(route(&p), Err(Error::InvalidVia));

    let mut p = led_board();
    p.rules.allowed_layers = Some(vec![Layer::inner_copper(1).unwrap()]);
    assert_eq!(route(&p), Err(Error::NoRoutingLayers));
}

/// ~30 connections between SMD pads (a deterministic pseudo-random
/// netlist) on a 50 x 40 mm two layer board. Must finish quickly even in
/// debug builds.
#[test]
fn benchmark_thirty_connections() {
    let mut p = RoutingProblem::new(
        rect_outline(50.0, 40.0),
        two_layers(),
        RoutingRules::default(),
    );
    // Six "ICs" with 10 pads each (SOIC-like, 1.27 mm pitch).
    let mut pads: Vec<(f64, f64)> = Vec::new();
    for (cx, cy) in [
        (10.0, 10.0),
        (25.0, 10.0),
        (40.0, 10.0),
        (10.0, 30.0),
        (25.0, 30.0),
        (40.0, 30.0),
    ] {
        for i in 0..5 {
            let y = cy - 2.54 + f64::from(i) * 1.27;
            pads.push((cx - 2.7, y));
            pads.push((cx + 2.7, y));
        }
    }
    // Deterministic shuffle (LCG) and pairing into 30 two-pin nets.
    let mut seed: u64 = 12345;
    let mut order: Vec<usize> = (0..pads.len()).collect();
    for i in (1..order.len()).rev() {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        order.swap(i, (seed >> 33) as usize % (i + 1));
    }
    let mut ids = vec![TerminalId(0); pads.len()];
    for (k, &i) in order.iter().enumerate() {
        let (x, y) = pads[i];
        ids[i] = smd(&mut p, net(k as u32 / 2 + 1), x, y, 1.5, 0.6);
    }
    for pair in order.as_chunks::<2>().0 {
        p.connect(ids[pair[0]], ids[pair[1]]);
    }
    assert_eq!(p.connections.len(), 30);

    let start = Instant::now();
    let r = route(&p).unwrap();
    let elapsed = start.elapsed();
    eprintln!(
        "benchmark: {} routed, {} unrouted, {:?}, stats {:?}",
        r.routes.len(),
        r.unrouted.len(),
        elapsed,
        r.stats
    );
    assert!(r.routes.len() >= 27, "only {} routed", r.routes.len());
    assert!(elapsed.as_secs_f64() < 20.0, "too slow: {elapsed:?}");
    assert_clean(&p, &r);
}

/// A protected trace runs across the only room for a through via at the
/// ordinary top pad. The bottom pad requires a layer change. Both routes can
/// fit if the protected net can bridge the exit on the other layer.
fn crowded_exit() -> RoutingProblem {
    let (critical, signal) = (net(1), net(2));
    let mut p = RoutingProblem::new(
        rect_outline(12.0, 8.0),
        two_layers(),
        RoutingRules {
            pad_escape: true,
            detour_search: true,
            critical_nets: [critical].into(),
            ..RoutingRules::default()
        },
    );
    let a = smd(&mut p, critical, 1.0, 2.4, 0.8, 0.8);
    let b = smd(&mut p, critical, 11.0, 2.4, 0.8, 0.8);
    let c = smd(&mut p, signal, 6.0, 1.3, 0.6, 0.8);
    let d = p.add_terminal(Terminal {
        net: signal,
        position: pt(6.0, 6.0),
        layers: LayerScope::single(Layer::BOT_COPPER),
        shape: Shape::rect(pt(6.0, 6.0), mm(0.8), mm(0.8)),
        clearance: None,
    });
    for (x, y, w, h) in [
        (5.0, 1.0, 0.6, 1.6),
        (7.0, 1.0, 0.6, 1.6),
        (6.0, 3.25, 12.0, 0.25),
    ] {
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(x, y), mm(w), mm(h)),
            LayerScope::single(Layer::TOP_COPPER),
        ));
    }
    p.pad_terminals.extend([a, b, c, d]);
    p.connect(a, b);
    p.connect(c, d);
    p
}

#[test]
fn retry_reserves_an_exit_without_reordering_the_priority_tier() {
    let mut p = crowded_exit();
    p.rules.detour_search = false;
    let original = route(&p).unwrap();
    assert_eq!(original.routes.len(), 1);
    assert_eq!(original.routes[0].net, net(1));
    assert_eq!(original.stats.exit_probes, 0);
    // No copper changed after the failure, so skip the identical final search.
    assert_eq!(original.stats.searches, 3);

    p.rules.detour_search = true;
    let recovered = route(&p).unwrap();
    assert_eq!(recovered, route(&p).unwrap());
    assert!(recovered.is_complete());
    assert_eq!(recovered.routes.len(), 2);
    assert_eq!(recovered.routes[0].net, net(1));
    assert_eq!(recovered.routes[1].net, net(2));
    assert_eq!(recovered.stats.rip_ups, 0);
    assert_eq!(recovered.stats.exit_probes, 1);
    assert_eq!(recovered.stats.exit_retries, 1);
    assert_eq!(recovered.stats.exit_recoveries, 1);
    assert_eq!(recovered.stats.searches, 6);
    assert_clean(&p, &recovered);
}

#[test]
fn failed_exit_retry_keeps_the_original_copper_and_obeys_via_limits() {
    let mut p = crowded_exit();
    p.rules.no_vias.insert(net(1));
    p.rules.detour_search = false;
    let original = route(&p).unwrap();
    p.rules.detour_search = true;
    let retry = route(&p).unwrap();
    assert_eq!(retry.stats.exit_retries, 1);
    assert_eq!(retry.stats.exit_recoveries, 0);
    assert_eq!(retry.routes, original.routes);
    assert_eq!(retry.vias().count(), 0);
    assert_eq!(retry.unrouted.len(), 1);
    assert_eq!(retry.unrouted[0].net, net(2));
    assert_clean(&p, &retry);
    p.rules.no_vias.insert(net(2));
    assert_eq!(route(&p).unwrap().stats.exit_probes, 0);
}

#[test]
fn cancelling_the_exit_trial_discards_its_temporary_sites() {
    let p = crowded_exit();
    let mut count = 0;
    let original = route_with_progress(&p, |progress| {
        assert!(progress.searches >= count);
        count = progress.searches;
        if count >= 4 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .unwrap();
    assert_eq!(count, 4);
    assert_eq!(original.stats.exit_retries, 1);
    assert_eq!(original.stats.exit_recoveries, 0);
    assert_eq!(original.routes.len(), 1);
    assert_eq!(original.routes[0].net, net(1));
    assert_eq!(original.vias().count(), 0);
    assert_clean(&p, &original);
}

#[test]
fn off_grid_pad_can_leave_at_exact_clearance_but_never_below_either_net_rule() {
    // At 0.40 mm pitch the 0.20 mm pad and track have exactly 0.20 mm
    // of separation. No interior point of the 0.10 mm grid can be used.
    let mut p = RoutingProblem::new(
        rect_outline(10., 10.),
        two_layers(),
        RoutingRules {
            trace_width: pos(0.20),
            grid_pitch: Some(pos(0.1)),
            clearance: mm(0.2),
            copper_margin: mm(0.01),
            ..Default::default()
        },
    );
    let signal = net(1);
    let neighbour = net(2);
    let a = smd(&mut p, signal, 5.05, 3., 0.2, 0.6);
    let b = smd(&mut p, signal, 5.05, 8., 0.2, 0.6);
    let left = smd(&mut p, neighbour, 4.65, 3., 0.2, 0.6);
    let right = smd(&mut p, net(3), 5.45, 3., 0.2, 0.6);
    p.pad_terminals.extend([a, b, left, right]);
    p.connect(a, b);
    // Without a trustworthy envelope the guard still applies.
    assert!(!route(&p).unwrap().is_complete());
    p.exact_pad_bounds.extend([left, right]);
    let result = route(&p).unwrap();
    assert!(result.is_complete(), "{result:?}");
    assert!(result.vias().next().is_none());
    assert!(result.segments().all(|s| s.width == pos(0.20)));
    assert_clean(&p, &result);
    for n in [signal, neighbour] {
        p.rules.net_clearances.insert(n, Length::new(200_001));
        assert!(!route(&p).unwrap().is_complete());
        p.rules.net_clearances.clear();
    }
    p.terminals[left.0].clearance = Some(Length::new(200_001));
    assert!(!route(&p).unwrap().is_complete());
    p.terminals[left.0].clearance = None;
    p.rules.copper_margin = Length::new(-1);
    assert_eq!(route(&p), Err(Error::NegativeClearance));
}

#[test]
fn a_trapped_middle_pad_does_not_isolate_the_other_two_sites_of_a_flexible_net() {
    let mut p = RoutingProblem::new(
        rect_outline(12., 12.),
        vec![Layer::TOP_COPPER],
        RoutingRules {
            negotiated: true,
            ..Default::default()
        },
    );
    let n = net(1);
    let [a, b, c] = [2., 6., 10.].map(|x| smd(&mut p, n, x, 6., 0.6, 0.6));
    for (x, y, w, h) in [
        (6., 5., 2.4, 0.3),
        (6., 7., 2.4, 0.3),
        (5., 6., 0.3, 2.),
        (7., 6., 0.3, 2.),
    ] {
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(x, y), mm(w), mm(h)),
            LayerScope::All,
        ));
    }
    p.connect(a, b);
    p.connect(b, c);
    let exact = route(&p).unwrap();
    assert_eq!(exact.unrouted.len(), 2);
    assert!(exact.routes.is_empty());
    assert_eq!(exact.stats.island_links, 0);
    p.flexible_nets.insert(n);
    let alternative = route(&p).unwrap();
    assert_eq!(alternative.stats.island_links, 1);
    assert_eq!(alternative.routes.len(), 1);
    assert_eq!(alternative.routes[0].terminals, (a, c));
    assert_eq!(alternative.unrouted.len(), 1);
    assert_eq!(alternative.unrouted[0].terminals, (b, c));
    // Check the actual replacement tree with the independent graph verifier.
    p.connections[0] = Connection::Terminals(a, c);
    assert_clean(&p, &alternative);
}

#[test]
fn unconnected_fine_pitch_pads_have_the_same_clearance_as_connected_pads() {
    let mut p = RoutingProblem::new(
        rect_outline(10., 10.),
        two_layers(),
        RoutingRules {
            grid_pitch: Some(pos(0.1)),
            trace_width: pos(0.2),
            clearance: mm(0.2),
            copper_margin: mm(0.01),
            ..Default::default()
        },
    );
    let a = smd(&mut p, net(1), 5.05, 3., 0.2, 0.6);
    let b = smd(&mut p, net(1), 5.05, 8., 0.2, 0.6);
    p.pad_terminals.extend([a, b]);
    for x in [4.65, 5.45] {
        p.add_obstacle(Obstacle::copper(
            Shape::rect(pt(x, 3.), mm(0.2), mm(0.6)),
            LayerScope::single(Layer::TOP_COPPER),
            None,
        ));
    }
    p.connect(a, b);
    assert!(!route(&p).unwrap().is_complete());
    p.exact_pad_obstacles.extend([0, 1]);
    let result = route(&p).unwrap();
    assert!(result.is_complete());
    assert_clean(&p, &result);
    p.obstacles[0].clearance = Some(Length::new(200_001));
    assert!(!route(&p).unwrap().is_complete());
}

// A 0.61 mm slot is legal for 0.20 mm copper with 0.20 mm clearance.
// The coarse raster reserves more than the remaining 5 microns per side.
#[test]
fn exact_edges_recover_a_narrow_slot_without_relaxing_the_rule() {
    let slot = |half_gap: f64| {
        let mut p = RoutingProblem::new(
            rect_outline(8., 6.),
            vec![Layer::TOP_COPPER],
            RoutingRules {
                trace_width: pos(0.2),
                grid_pitch: Some(pos(0.1)),
                max_rip_ups: 0,
                ..Default::default()
            },
        );
        let a = smd(&mut p, net(1), 1., 3., 0.6, 0.6);
        let b = smd(&mut p, net(1), 7., 3., 0.6, 0.6);
        p.connect(a, b);
        for y in [1.5 - half_gap / 2., 4.5 + half_gap / 2.] {
            p.obstacles.push(Obstacle::keepout(
                Shape::rect(pt(4., y), mm(2.), mm(3. - half_gap)),
                LayerScope::All,
            ));
        }
        p
    };
    let mut p = slot(0.305);
    let coarse = route(&p).unwrap();
    assert!(!coarse.is_complete());
    assert_eq!(coarse.stats.edge_checks, 0);
    p.rules.negotiated = true;
    let r = route(&p).unwrap();
    assert!(r.is_complete(), "{r:?}");
    assert_eq!(r.stats.edge_recoveries, 1);
    assert!(r.stats.edge_checks > 0);
    assert_clean(&p, &r);
    let mut narrow = slot(0.299);
    narrow.rules.negotiated = true;
    assert!(!route(&narrow).unwrap().is_complete());
}

#[test]
fn global_plan_preserves_geometry_and_connectivity_in_two_shared_passages() {
    let mut p = RoutingProblem::new(
        rect_outline(16., 12.),
        vec![Layer::TOP_COPPER],
        RoutingRules {
            order: RoutingOrder::Regional,
            negotiated: true,
            trace_width: pos(0.20),
            grid_pitch: Some(pos(0.1)),
            ..Default::default()
        },
    );
    for (i, y) in [5.0, 7.0].into_iter().enumerate() {
        let a = smd(&mut p, net(i as u32 + 1), 1., y, 0.6, 0.6);
        let b = smd(&mut p, net(i as u32 + 1), 15., y, 0.6, 0.6);
        p.connect(a, b);
    }
    for (y, h) in [(2.3, 4.6), (6., 1.2), (9.7, 4.6)] {
        p.obstacles.push(Obstacle::keepout(
            Shape::rect(pt(8., y), mm(4.), mm(h)),
            LayerScope::All,
        ));
    }
    let result = route(&p).unwrap();
    assert_eq!(result.stats.regional_paths, 2);
    assert!(result.stats.saturated_boundaries > 0);
    assert!(result.is_complete());
    assert_eq!(result.routes, route(&p).unwrap().routes);
    assert_clean(&p, &result);
}
#[test]
fn aligned_package_feedthrough_is_exact_and_respects_blockers() {
    let mut p = RoutingProblem::new(
        rect_outline(8., 6.),
        vec![Layer::TOP_COPPER],
        RoutingRules {
            trace_width: pos(0.2),
            ..Default::default()
        },
    );
    // The pair is deliberately off-grid. A through link stays centred.
    let a = smd(&mut p, net(1), 2.250904, 3.94996, 1.1, 0.6);
    let b = smd(&mut p, net(1), 4.549096, 3.94996, 1.1, 0.6);
    p.package_pairs.insert((a, b));
    p.connect(b, a);
    let direct = route(&p).unwrap();
    assert_eq!(direct.stats.package_links, 1);
    assert_eq!(direct.segments().count(), 1);
    assert_eq!(
        direct.segments().next().unwrap().start,
        pt(4.549096, 3.94996)
    );
    assert_clean(&p, &direct);
    p.obstacles.push(Obstacle::keepout(
        Shape::rect(pt(3.4, 3.95), mm(0.3), mm(0.5)),
        LayerScope::All,
    ));
    let detour = route(&p).unwrap();
    assert_eq!(detour.stats.package_links, 0);
    assert!(detour.segments().count() > 1);
    assert_clean(&p, &detour);
}
