//! Joint breakouts must be real, reversible paths on the requested layers.
use super::*;
use crate::{LayerScope, RoutingOrder, RoutingProblem, Shape, Terminal};
use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};

fn pt(x: i64, y: i64) -> Point {
    Point::from_nm(x * 1_000, y * 1_000)
}
fn size(um: i64) -> PositiveLength {
    PositiveLength::new(Length::new(um * 1_000)).unwrap()
}

fn board() -> RoutingProblem {
    let mut p = RoutingProblem::new(
        vec![vec![pt(0, 0), pt(10000, 0), pt(10000, 10000), pt(0, 10000)]],
        vec![Layer::TOP_COPPER, Layer::BOT_COPPER],
        Default::default(),
    );
    p.rules.trace_width = size(200);
    p.rules.grid_pitch = Some(size(200));
    p.rules.clearance = Length::new(130_000);
    p.rules.via_diameter = size(400);
    p.rules.via_drill = size(200);
    p.rules.negotiated = true;
    p.rules.search_evidence = true;
    p.rules.order = RoutingOrder::JointEscapes;
    p
}

fn ball(p: &mut RoutingProblem, net: Uuid, pos: Point, layer: Layer) -> TerminalId {
    let t = p.add_terminal(Terminal {
        position: pos,
        net,
        layers: LayerScope::single(layer),
        clearance: None,
        shape: Shape::Circle {
            center: pos,
            diameter: size(300),
        },
    });
    p.pad_terminals.insert(t);
    t
}

fn array() -> RoutingProblem {
    let mut p = board();
    let net = Uuid::new_random();
    let a = ball(&mut p, net, pt(5000, 5000), Layer::TOP_COPPER);
    let b = ball(&mut p, net, pt(8500, 8500), Layer::BOT_COPPER);
    for x in -1..=1 {
        for y in -1..=1 {
            if x != 0 || y != 0 {
                ball(
                    &mut p,
                    Uuid::new_random(),
                    pt(5000 + x * 700, 5000 + y * 700),
                    Layer::TOP_COPPER,
                );
            }
        }
    }
    p.connect(a, b);
    p
}

#[test]
fn off_grid_interstitial_breakout_reaches_the_other_face_in_both_directions() {
    for reversed in [false, true] {
        let mut p = array();
        if reversed {
            p.connections[0] = crate::Connection::Terminals(TerminalId(1), TerminalId(0));
        }
        let mut ordinary = p.clone();
        ordinary.rules.order = RoutingOrder::ShortestFirst;
        assert!(!crate::route(&ordinary).unwrap().is_complete());
        let r = crate::route(&p).unwrap();
        assert!(r.is_complete(), "{r:?}");
        assert_eq!(r.stats.escape_connections, 1);
        assert_eq!(r.routes[0].vias.len(), 1);
        assert_eq!(r.escape_plans[0].state, EscapeState::Routed);
        let via = r.routes[0].vias[0].position;
        for coord in [via.x, via.y] {
            assert_eq!((coord.to_nm() - 5_000_000).abs(), 350_000);
        }
        let start = if reversed {
            pt(8500, 8500)
        } else {
            pt(5000, 5000)
        };
        assert_eq!(r.routes[0].segments[0].start, start);
        assert_eq!(
            r.routes[0]
                .segments
                .iter()
                .filter(|s| s.start == via || s.end == via)
                .count(),
            2
        );
    }
}

#[test]
fn sample_failures_never_bypass_region_and_via_permissions() {
    for mode in 0..4 {
        let mut p = array();
        let net = p.terminals[0].net;
        match mode {
            0 => {
                p.rules.no_vias.insert(net);
            }
            1 => {
                p.rules.net_layers.insert(net, [Layer::TOP_COPPER].into());
            }
            2 => {
                p.rules.via_diameter = size(450);
            }
            _ => {
                p.region = crate::RoutingRegion::new(pt(4900, 4900), pt(5400, 5400));
            }
        }
        let r = crate::route(&p).unwrap();
        assert!(!r.is_complete(), "{mode}: {r:?}");
        assert!(r.routes.is_empty());
        assert_eq!(r.escape_plans[0].state, EscapeState::NoSite);
        if mode != 3 {
            assert!(!r.escape_plans[0].blockers.is_empty());
        }
    }
}

#[test]
fn matching_backtracks_to_preserve_a_neighbors_only_channel() {
    let mut p = board();
    for x in [4000, 6000] {
        ball(&mut p, Uuid::new_random(), pt(x, 5000), Layer::TOP_COPPER);
    }
    let mut r = Router::new(&p).unwrap();
    let pad = |t: usize, points: &[Point]| {
        let net = r.nets.binary_search(&p.terminals[t].net).unwrap() as u32;
        let center = p.terminals[t].position.into();
        let choices = points
            .iter()
            .enumerate()
            .map(|(i, &point)| Exit {
                net,
                lead: Run {
                    layer: 0,
                    points: vec![center, point.into()],
                    width: p.rules.trace_width,
                },
                via: None,
                tail: None,
                cost: i as i64,
            })
            .collect();
        Pad {
            terminal: t,
            wire: t,
            center,
            choices,
            blockers: vec![],
        }
    };
    let mut inputs = [
        pad(0, &[pt(5000, 5000), pt(4000, 6000)]),
        pad(1, &[pt(5000, 5000)]),
    ];
    let count = r.items.iter().count();
    let result = allocation::assign(&mut r, &inputs, &|| false);
    assert_eq!(result.chosen, [Some(1), Some(0)]);
    assert!(!result.limited);
    assert_eq!(r.items.iter().count(), count);
    inputs[0].choices.pop();
    let result = allocation::assign(&mut r, &inputs, &|| false);
    assert_eq!(result.chosen, [Some(0), None]);
    assert_eq!(result.conflicts[1], [TerminalId(0)]);
    assert_eq!(r.items.iter().count(), count);
}

#[test]
fn cancelling_a_reserved_group_leaves_no_speculative_objects() {
    let p = array();
    let mut r = Router::new(&p).unwrap();
    let count = r.items.iter().count();
    assert!(
        r.joint_escapes(&[0], false, &mut |_| ControlFlow::Break(()), &|| false)
            .is_break()
    );
    assert_eq!(r.items.iter().count(), count);
    assert!(r.routes.is_empty() && r.exits.is_empty());
    assert_eq!(r.wire_route, [None]);
    assert_eq!(r.stats.escape_assignments, 1);
}
