//! Coarse allocation is deterministic and advisory.

use super::*;
use crate::{LayerScope, RoutingProblem, Shape, Terminal};
use foilfern_core::types::{Layer, Length, Point, Uuid};

fn sample() -> RoutingProblem {
    let pt = |x: i64, y: i64| Point::from_nm(x * 1_000_000, y * 1_000_000);
    let mut p = RoutingProblem::new(
        vec![vec![pt(0, 0), pt(8, 0), pt(8, 4), pt(0, 4)]],
        vec![Layer::TOP_COPPER],
        Default::default(),
    );
    for y in 1..=2 {
        let net = Uuid::new_random();
        let [a, b] = [1, 7].map(|x| {
            let position = pt(x, y);
            p.add_terminal(Terminal {
                net,
                position,
                shape: Shape::rect(position, Length::new(500_000), Length::new(500_000)),
                layers: LayerScope::All,
                clearance: None,
            })
        });
        p.connect(a, b);
    }
    p
}

#[test]
fn separate_openings_provide_separate_lanes() {
    assert_eq!(
        lanes([true, true, false, true, true, true, true].into_iter(), 3),
        3
    );
    assert_eq!(lanes([false; 10].into_iter(), 2), 0);
    assert_eq!(lanes([true; 10].into_iter(), 4), 3);
}

#[test]
fn two_nets_choose_different_passages_while_one_net_reuses_its_trunk() {
    let p = sample();
    let router = Router::new(&p).unwrap();
    let layout = Layout::new(router.grid, 1, 30);
    assert_eq!((layout.cols, layout.rows), (3, 2));
    let mut graph = Network {
        layout,
        links: vec![
            Link {
                capacity: 1,
                used: 0
            };
            3 * layout.area()
        ],
        pitch: 450_000,
        owners: BTreeSet::new(),
    };
    let mut budget = 1000;
    let a = router.wires[0];
    let b = router.wires[1];
    let mut reserve = |wire| {
        assert_eq!(
            graph.allocate(&router, wire, &mut budget, &|| false),
            ControlFlow::Continue(true)
        );
        graph.owners.clone()
    };
    let first = reserve(a);
    assert_eq!(first.len(), 2);
    assert_eq!(first, reserve(a));
    let second = reserve(b);
    for &(edge, owner) in &first {
        assert_eq!(owner, a.net);
        assert!(!second.contains(&(edge, b.net)));
    }
    assert_eq!(second.len(), 6);
    assert_eq!(graph.links[layout.link(0, 1)].used, 1);
    // A planning timeout cannot retain a partial path.
    let before = graph.owners.clone();
    assert_eq!(
        graph.allocate(&router, b, &mut 1, &|| false),
        ControlFlow::Continue(false)
    );
    assert_eq!(graph.owners, before);
}

#[test]
fn guidance_prices_only_crossings_and_shares_both_directions() {
    let mut costs = vec![0; 10];
    let layout = Layout {
        nx: 4,
        side: 2,
        cols: 2,
        rows: 1,
        layers: 2,
    };
    let boundary = layout.link(0, 1);
    costs[boundary] = 300;
    costs[layout.link(0, 2)] = 100;
    let guide = Guide {
        layout,
        costs,
        by_cell: &[0, 0, 1, 1],
    };
    assert_eq!(guide.cost(0, 0, 1), 0);
    assert_eq!(guide.cost(0, 1, 2), 300);
    assert_eq!(guide.cost(0, 2, 1), 300);
    assert_eq!(guide.cost(1, 1, 2), 0);
    assert_eq!(guide.via(1), 100);
    assert_eq!(guide.via(2), 0);
}

#[test]
fn the_plan_respects_layer_and_via_permissions_and_cancellation() {
    let mut p = sample();
    p.copper_layers.push(Layer::BOT_COPPER);
    p.terminals[0].layers = LayerScope::single(Layer::TOP_COPPER);
    p.terminals[1].layers = LayerScope::single(Layer::BOT_COPPER);
    let net = p.terminals[0].net;
    let can_plan = |p: &RoutingProblem| {
        let mut router = Router::new(p).unwrap();
        assert!(Plan::build(&mut router, &|| true).is_break());
        let mut graph = Network::new(&mut router, &|| false).unwrap();
        graph.allocate(&router, router.wires[0], &mut 1000, &|| false)
    };
    assert_eq!(can_plan(&p), ControlFlow::Continue(true));
    p.rules.no_vias.insert(net);
    assert_eq!(can_plan(&p), ControlFlow::Continue(false));
    p.rules.no_vias.clear();
    p.rules
        .net_layers
        .insert(net, BTreeSet::from([Layer::TOP_COPPER]));
    assert_eq!(can_plan(&p), ControlFlow::Continue(false));
}

#[test]
fn the_effective_net_class_controls_the_capacity_estimate() {
    let mut p = sample();
    p.rules.clearance = Length::ZERO;
    for t in &p.terminals {
        p.rules.net_clearances.insert(t.net, Length::new(200_000));
    }
    let mut router = Router::new(&p).unwrap();
    let graph = Network::new(&mut router, &|| false).unwrap();
    assert_eq!(graph.pitch, 450_000);
    assert_eq!(graph.layout.side, 20);
}
