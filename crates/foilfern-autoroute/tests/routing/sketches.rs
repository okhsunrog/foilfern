//! Lines along a rough way, alone and side by side.

use std::collections::BTreeSet;

use foilfern_autoroute::{
    AccessBlocker, CorridorLeg, FrontierBlocker, LayerScope, NetId, Obstacle, RoutingProblem,
    RoutingResult, RoutingRules, Segment, Shape, Sketch, SketchReport, TerminalId, route,
};
use foilfern_core::types::{Layer, Point};

use crate::{assert_clean, assert_connected, mm, net, pos, pt, rect_outline, smd, two_layers, v};

const TOP: Layer = Layer::TOP_COPPER;
const BOTTOM: Layer = Layer::BOT_COPPER;

fn board() -> RoutingProblem {
    let rules = RoutingRules {
        trace_width: pos(0.2),
        clearance: mm(0.2),
        via_drill: pos(0.3),
        via_diameter: pos(0.6),
        ..RoutingRules::default()
    };
    RoutingProblem::new(rect_outline(40.0, 30.0), two_layers(), rules)
}

fn leg(layer: Layer, reach: f64, path: &[(f64, f64)]) -> CorridorLeg {
    CorridorLeg {
        layers: vec![layer],
        path: path.iter().map(|(x, y)| pt(*x, *y)).collect(),
        reach: mm(reach),
    }
}

/// Connects pads of the nets 1, 2, ... at these places.
fn sketch(p: &mut RoutingProblem, pads: &[[(f64, f64); 2]], legs: Vec<CorridorLeg>) {
    let mut lines = Vec::new();
    for (i, ends) in pads.iter().enumerate() {
        let own = net(i as u32 + 1);
        let [a, b] = ends.map(|(x, y)| smd(p, own, x, y, 0.4, 0.4));
        p.connect(a, b);
        lines.push([a, b]);
    }
    p.sketches.push(Sketch {
        lines,
        legs,
        gap: None,
        keep_order: false,
    });
}

fn solved(p: &RoutingProblem) -> (RoutingResult, SketchReport) {
    let r = route(p).unwrap();
    assert_clean(p, &r);
    assert_connected(p, &r);
    let report = r.sketches[0].clone();
    assert_eq!((report.open.len(), report.shortage.is_none()), (0, true));
    (r, report)
}

fn segments(r: &RoutingResult, of: NetId) -> impl Iterator<Item = &Segment> {
    let own = r.routes.iter().filter(move |route| route.net == of);
    own.flat_map(|route| &route.segments)
}

fn distance(a: Point, b: Point) -> f64 {
    let ((ax, ay), (bx, by)) = (v(a), v(b));
    (ax - bx).hypot(ay - by)
}

/// A wall on both layers from `(x, 0)` up to `to`, with a gap in it.
fn wall(p: &mut RoutingProblem, x: f64, gap: [f64; 2], to: f64) {
    for (low, high) in [(0.5, gap[0]), (gap[1], to)] {
        let middle = pt(x, (low + high) / 2.);
        let shape = Shape::rect(middle, mm(1.), mm(high - low));
        p.add_obstacle(Obstacle::copper(shape, LayerScope::All, Some(net(90))));
    }
}

#[test]
fn a_line_takes_the_given_way_and_changes_the_layer_where_told() {
    let mut p = board();
    let legs = vec![
        leg(TOP, 1., &[(5., 5.), (5., 20.), (20., 20.)]),
        leg(BOTTOM, 1., &[(20., 20.), (35., 20.)]),
        leg(TOP, 1., &[(35., 20.), (35., 5.)]),
    ];
    sketch(&mut p, &[[(5., 5.), (35., 5.)]], legs);
    let (r, report) = solved(&p);
    assert!(report.trunk.is_empty());
    let vias: Vec<_> = r.vias().map(|via| via.position).collect();
    assert_eq!(vias.len(), 2, "{vias:?}");
    // In the corridors of both legs, so up to the corner at the turn.
    assert!(distance(vias[0], pt(20., 20.)) <= 1.01);
    assert!(distance(vias[1], pt(35., 20.)) <= 1.42);
    for s in r.segments() {
        for end in [s.start, s.end] {
            let (x, y) = v(end);
            let near = |a: f64, b: f64| (a - b).abs() <= 1.001;
            assert!(near(x, 5.) || near(x, 35.) || near(y, 20.), "{s:?}");
        }
        assert_eq!(
            s.layer == BOTTOM,
            v(s.start).0.max(v(s.end).0) > 21. && v(s.start).0.min(v(s.end).0) < 34.
        );
    }
}

#[test]
fn a_way_which_is_too_narrow_names_the_place_and_its_neighbors() {
    let mut p = board();
    // 0.55 mm between two walls take 0.15 mm of copper with its clearance.
    wall(&mut p, 20., [14.7, 15.25], 29.5);
    let way = leg(TOP, 3., &[(5., 15.), (35., 15.)]);
    sketch(&mut p, &[[(5., 15.), (35., 15.)]], vec![way]);
    p.rules.net_trace_widths.insert(net(1), pos(0.3));
    let r = route(&p).unwrap();
    assert_eq!(r.unrouted.len(), 1);
    let [(0, Some(shortage))] = &r.sketches[0].open[..] else {
        panic!("{:?}", r.sketches);
    };
    assert_eq!(shortage.needed, mm(0.3));
    let available = shortage.available.to_mm();
    assert!((0.05..=0.16).contains(&available), "{shortage:?}");
    assert!((v(shortage.at).0 - 20.).abs() < 1., "{shortage:?}");
    assert_eq!(shortage.layer, TOP);
    let wall_of = |neighbor: &FrontierBlocker| match neighbor {
        FrontierBlocker::Existing(AccessBlocker::Obstacle(i)) => *i,
        other => panic!("{other:?}"),
    };
    let walls: BTreeSet<_> = shortage.neighbors.iter().map(wall_of).collect();
    assert_eq!(walls, BTreeSet::from([0, 1]));

    // The same trace fits a wider gap.
    let mut p = board();
    wall(&mut p, 20., [14.6, 15.4], 29.5);
    let way = leg(TOP, 3., &[(5., 15.), (35., 15.)]);
    sketch(&mut p, &[[(5., 15.), (35., 15.)]], vec![way]);
    p.rules.net_trace_widths.insert(net(1), pos(0.3));
    solved(&p);
}

#[test]
fn walls_across_a_way_are_named_one_after_the_other() {
    let mut p = board();
    for x in [15., 25.] {
        wall(&mut p, x, [29., 29.], 29.5);
    }
    let way = leg(TOP, 3., &[(5., 15.), (35., 15.)]);
    sketch(&mut p, &[[(5., 15.), (35., 15.)]], vec![way]);
    let r = route(&p).unwrap();
    let [(0, Some(shortage))] = &r.sketches[0].open[..] else {
        panic!("{:?}", r.sketches);
    };
    assert_eq!(shortage.available, mm(0.));
    let walls: Vec<_> = shortage
        .walls
        .iter()
        .map(|wall| (v(wall.at).0.round(), wall.object))
        .collect();
    let object = |i| FrontierBlocker::Existing(AccessBlocker::Obstacle(i));
    assert_eq!(walls, [(15., object(0)), (25., object(2))]);
}

/// Pads of four lines, 1 mm apart, from the left edge to the upper one.
fn bus() -> Vec<[(f64, f64); 2]> {
    let line = |i: i32| {
        let i = f64::from(i);
        [(4., 4. + i), (33. - i, 26.)]
    };
    (0..4).map(line).collect()
}

/// Length of the horizontal and vertical pieces of a net which have another
/// one beside them at this distance.
fn beside(r: &RoutingResult, a: NetId, b: NetId, pitch: f64) -> f64 {
    let mut shared = 0.;
    for s in segments(r, a) {
        for t in segments(r, b).filter(|t| t.layer == s.layer) {
            let ([a, b], [c, d]) = ([s.start, s.end].map(v), [t.start, t.end].map(v));
            let along = |a: f64, b: f64, c: f64, d: f64| {
                (a.max(b).min(c.max(d)) - a.min(b).max(c.min(d))).max(0.)
            };
            if a.1 == b.1 && c.1 == d.1 && ((a.1 - c.1).abs() - pitch).abs() < 0.11 {
                shared += along(a.0, b.0, c.0, d.0);
            }
            if a.0 == b.0 && c.0 == d.0 && ((a.0 - c.0).abs() - pitch).abs() < 0.11 {
                shared += along(a.1, b.1, c.1, d.1);
            }
        }
    }
    shared
}

#[test]
fn lines_of_a_bus_run_side_by_side_in_the_order_of_their_pads() {
    let mut p = board();
    let way = leg(TOP, 3., &[(4., 5.5), (31.5, 5.5), (31.5, 26.)]);
    sketch(&mut p, &bus(), vec![way]);
    let (r, report) = solved(&p);
    // From left to right, seen from the start.
    assert_eq!(report.order, [3, 2, 1, 0]);
    assert!(report.crossed.is_empty());
    // Four lines of 0.2 mm with 0.2 mm between them.
    assert_eq!(report.width, mm(1.4));
    assert_eq!(r.vias().count(), 0);
    let lines = lines(&r);
    for i in 1..4 {
        let shared = beside(&r, net(i), net(i + 1), 0.4);
        assert!(shared > 35., "{i}: {shared} mm side by side, {lines}");
    }
    // Straight ahead, around the corner and into the pads, without steps.
    assert!(r.routes.iter().all(|r| r.segments.len() <= 9), "{lines}");
}

fn lines(r: &RoutingResult) -> String {
    let line = |route: &foilfern_autoroute::Route| {
        let points = route
            .segments
            .iter()
            .map(|s| (s.layer, v(s.start), v(s.end)));
        format!("{:?}\n", points.collect::<Vec<_>>())
    };
    r.routes.iter().map(line).collect()
}

#[test]
fn lines_of_a_bus_change_the_layer_together() {
    let mut p = board();
    let legs = vec![
        leg(TOP, 3., &[(4., 5.5), (18., 5.5)]),
        leg(BOTTOM, 3., &[(18., 5.5), (31.5, 5.5), (31.5, 20.)]),
        leg(TOP, 3., &[(31.5, 20.), (31.5, 26.)]),
    ];
    sketch(&mut p, &bus(), legs);
    let (r, report) = solved(&p);
    assert_eq!(report.trunk.len(), 3);
    let lines = lines(&r);
    let vias: Vec<_> = r.vias().map(|via| v(via.position)).collect();
    assert_eq!(vias.len(), 8, "{lines}");
    // The first row stands across the way to the right, the second one across
    // the way up.
    let (first, second): (Vec<(f64, f64)>, Vec<_>) = vias.iter().partition(|(x, _)| *x < 25.);
    assert!(first.iter().all(|via| via.0 == first[0].0), "{first:?}");
    assert!(second.iter().all(|via| via.1 == second[0].1), "{second:?}");
    assert!((first[0].0 - 18.).abs() < 3. && (second[0].1 - 20.).abs() < 3.);
    for i in 1..4 {
        let shared = beside(&r, net(i), net(i + 1), 0.4);
        assert!(shared > 25., "{i}: {shared} mm side by side, {lines}");
    }
    // Three more pieces on each side of a via for the way out and back.
    assert!(r.routes.iter().all(|r| r.segments.len() <= 17), "{lines}");
}

#[test]
fn a_bus_comes_together_behind_crowded_pads() {
    let mut p = board();
    // Between these bars there is room for each line, but not for the bus.
    for y in 0..7 {
        let bar = Shape::rect(pt(7., 2.5 + f64::from(y)), mm(4.4), mm(0.2));
        let top = LayerScope::Only(vec![TOP]);
        p.add_obstacle(Obstacle::copper(bar, top, Some(net(90))));
    }
    let legs = vec![
        leg(TOP, 3., &[(4., 5.5), (5.8, 5.5)]),
        leg(BOTTOM, 3., &[(5.8, 5.5), (31.5, 5.5), (31.5, 20.)]),
        leg(TOP, 3., &[(31.5, 20.), (31.5, 26.)]),
    ];
    sketch(&mut p, &bus(), legs);
    let (r, report) = solved(&p);
    assert_eq!(report.trunk[0].0, BOTTOM);
    assert_eq!(r.vias().count(), 8);
    let lines = lines(&r);
    for i in 1..4 {
        let shared = beside(&r, net(i), net(i + 1), 0.4);
        assert!(shared > 25., "{i}: {shared} mm side by side, {lines}");
    }
}

#[test]
fn a_bus_tells_what_it_needs_and_what_there_is() {
    let mut p = board();
    // Room for three lines, not for four.
    wall(&mut p, 18., [5., 6.6], 29.5);
    let way = leg(TOP, 3., &[(4., 5.5), (31.5, 5.5), (31.5, 26.)]);
    sketch(&mut p, &bus(), vec![way]);
    let r = route(&p).unwrap();
    let shortage = r.sketches[0].shortage.as_ref().unwrap();
    assert_eq!(shortage.needed, mm(1.4));
    let available = shortage.available.to_mm();
    assert!((1.0..1.25).contains(&available), "{shortage:?}");
    assert!((v(shortage.at).0 - 18.).abs() < 1.);
    assert_eq!(shortage.neighbors.len(), 2);

    // A corridor of 0.4 mm to each side cannot hold them at all.
    let mut p = board();
    let way = leg(TOP, 0.4, &[(4., 5.5), (31.5, 5.5), (31.5, 26.)]);
    sketch(&mut p, &bus(), vec![way]);
    let r = route(&p).unwrap();
    let shortage = r.sketches[0].shortage.as_ref().unwrap();
    assert_eq!(shortage.needed, mm(1.4));
    assert!(
        (0.9..=1.0).contains(&shortage.available.to_mm()),
        "{shortage:?}"
    );
    assert_eq!(shortage.neighbors, [FrontierBlocker::RegionBoundary; 2]);
}

#[test]
fn a_bus_with_pads_in_another_order_names_the_lines_which_cross() {
    let mut pads = bus();
    let last = pads[0][1];
    pads[0][1] = pads[1][1];
    pads[1][1] = last;
    let mut p = board();
    let way = leg(TOP, 3., &[(4., 5.5), (31.5, 5.5), (31.5, 26.)]);
    sketch(&mut p, &pads, vec![way]);
    let r = route(&p).unwrap();
    assert_clean(&p, &r);
    let crossed = &r.sketches[0].crossed;
    let crossed: Vec<BTreeSet<_>> = crossed.iter().map(|pair| (*pair).into()).collect();
    assert_eq!(crossed, [BTreeSet::from([0, 1])]);
}

#[test]
fn other_nets_do_not_care_about_a_sketch() {
    let mut p = board();
    let way = leg(TOP, 1., &[(5., 5.), (5., 20.), (35., 20.), (35., 5.)]);
    sketch(&mut p, &[[(5., 5.), (35., 5.)]], vec![way]);
    let free = net(50);
    let ends: [TerminalId; 2] =
        [(10., 5.), (30., 5.)].map(|(x, y)| smd(&mut p, free, x, y, 0.4, 0.4));
    p.connect(ends[0], ends[1]);
    let (r, _) = solved(&p);
    let length: f64 = segments(&r, free).map(|s| distance(s.start, s.end)).sum();
    assert_eq!(length, 20.);
}
