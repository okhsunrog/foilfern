//! Transactional rip-up on a fully blocked crossing.

use super::*;
use crate::{LayerScope, RoutingProblem, Shape, Terminal};
use foilfern_core::types::{Layer, Length, Point, Uuid};

fn crossing(allow_detour: bool) -> RoutingProblem {
    let point = |x: i64, y: i64| Point::from_nm(x * 1_000_000, y * 1_000_000);
    let mut problem = RoutingProblem::new(
        vec![vec![point(0, 0), point(12, 0), point(12, 12), point(0, 12)]],
        vec![Layer::TOP_COPPER, Layer::BOT_COPPER],
        Default::default(),
    );
    problem.rules.negotiated = true;
    problem.rules.max_rip_ups = 1;
    for (index, ends) in [[point(1, 6), point(11, 6)], [point(6, 1), point(6, 11)]]
        .into_iter()
        .enumerate()
    {
        let net = Uuid::new_random();
        if index == 1 || !allow_detour {
            problem.rules.no_vias.insert(net);
        }
        let [a, b] = ends.map(|position| {
            problem.add_terminal(Terminal {
                position,
                net,
                layers: LayerScope::single(Layer::TOP_COPPER),
                clearance: None,
                shape: Shape::rect(position, Length::new(1_200_000), Length::new(1_200_000)),
            })
        });
        problem.connect(a, b);
    }
    problem
}

fn obstructed(problem: &RoutingProblem) -> Router<'_> {
    let mut r = Router::new(problem).unwrap();
    r.try_route(0, false, &mut vec![], &|| false).0.unwrap();
    assert!(r.try_route(1, false, &mut vec![], &|| false).0.is_err());
    assert_eq!(r.missing(), vec![1]);
    r
}

#[test]
fn a_displaced_wire_must_be_restored_and_counts_toward_its_budget() {
    let p = crossing(true);
    let mut r = obstructed(&p);
    let mut failures = vec![AttemptFailures::default(); 2];
    assert!(
        r.negotiate(&mut failures, &mut |_| ControlFlow::Continue(()), &|| false)
            .is_continue()
    );
    r.verify_all(&mut failures);
    assert!(r.missing().is_empty());
    assert_eq!(r.stats.negotiation_trials, 1);
    assert_eq!(r.stats.negotiation_recoveries, 1);
    assert_eq!(r.rip_count, [1, 0]);
    let result = r.into_result(&failures, false);
    assert_eq!(result.vias().count(), 2);
}

#[test]
fn a_failed_or_cancelled_chain_restores_occupancy_and_original_copper() {
    for cancel in [false, true] {
        let p = crossing(false);
        let mut r = obstructed(&p);
        let mut failures = vec![AttemptFailures::default(); 2];
        let snapshot = r.wire_route.clone();
        let expected = obstructed(&p).into_result(&failures, false);
        let mut calls = 0;
        let status = r.negotiate(
            &mut failures,
            &mut |_| {
                calls += 1;
                if cancel && calls == 2 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
            &|| false,
        );
        assert_eq!(status.is_break(), cancel);
        assert_eq!(calls, 2);
        assert_eq!(r.stats.negotiation_recoveries, 0);
        assert_eq!(r.stats.rip_ups, 1);
        assert_eq!(r.wire_route, snapshot);
        assert_eq!(r.rip_count, [0, 0]);
        assert!(r.try_route(1, false, &mut Vec::new(), &|| false).0.is_err());
        r.verify_all(&mut failures);
        assert_eq!(r.into_result(&failures, false).routes, expected.routes);
    }
}

#[test]
fn deferring_repeated_displacements_avoids_a_ping_pong_on_blocked_wires() {
    use crate::RoutingOrder;
    let run = |order, limit| {
        let mut p = crossing(false);
        p.rules.max_rip_ups = limit;
        p.rules.order = order;
        let result = Router::new(&p)
            .unwrap()
            .run(&mut |_| ControlFlow::Continue(()), &|| false)
            .unwrap();
        assert_eq!(result.unrouted.len(), 1);
        result.stats
    };
    let normal = run(RoutingOrder::ShortestFirst, 3);
    let deferred = run(RoutingOrder::DeferredRepair, 3);
    assert!(deferred.rip_ups < normal.rip_ups);
    assert!(deferred.negotiation_trials > 0);
    assert_eq!(run(RoutingOrder::DeferredRepair, 0).rip_ups, 0);
}

// Two horizontal barriers leave the same top-to-bottom demand blocked
// on both layers. The cheaper top conflict cannot be restored. The other
// barrier can cross the demand using a pair of vias on the bottom route.
fn two_barriers() -> RoutingProblem {
    let point = |x: i64, y: i64| Point::from_nm(x * 1_000_000, y * 1_000_000);
    let mut p = RoutingProblem::new(
        vec![vec![point(0, 0), point(12, 0), point(12, 12), point(0, 12)]],
        vec![Layer::TOP_COPPER, Layer::BOT_COPPER],
        Default::default(),
    );
    p.rules.negotiated = true;
    p.rules.max_rip_ups = 1;
    p.rules.layer_cost_percent.insert(Layer::BOT_COPPER, 175);
    for (ends, layers, allow_vias) in [
        (
            [point(1, 9), point(11, 9)],
            LayerScope::single(Layer::TOP_COPPER),
            false,
        ),
        (
            [point(1, 3), point(11, 3)],
            LayerScope::single(Layer::BOT_COPPER),
            true,
        ),
        ([point(6, 1), point(6, 11)], LayerScope::All, false),
    ] {
        let net = Uuid::new_random();
        if !allow_vias {
            p.rules.no_vias.insert(net);
        }
        let [a, b] = ends.map(|position| {
            p.add_terminal(Terminal {
                position,
                net,
                layers: layers.clone(),
                clearance: None,
                shape: Shape::rect(position, Length::new(1_200_000), Length::new(1_200_000)),
            })
        });
        p.connect(a, b);
    }
    p
}

#[test]
fn retry_keeps_the_displaced_branch_that_could_not_be_restored() {
    let p = two_barriers();
    let mut r = Router::new(&p).unwrap();
    let mut failures = vec![AttemptFailures::default(); 3];
    for i in [0, 1] {
        r.try_route(i, false, &mut vec![], &|| false).0.unwrap();
    }
    let before = r.wire_route[0];
    assert_eq!(r.missing(), vec![2]);
    assert!(
        r.negotiate(&mut failures, &mut |_| ControlFlow::Continue(()), &|| false)
            .is_continue()
    );
    r.verify_all(&mut failures);
    assert!(r.missing().is_empty());
    assert_eq!(r.stats.negotiation_trials, 2);
    assert_eq!(r.stats.negotiation_recoveries, 1);
    assert_eq!(r.wire_route[0], before);
    assert_eq!(r.rip_count, [0, 1, 0]);
    assert_eq!(r.into_result(&failures, false).vias().count(), 2);
}

#[test]
fn cancellation_during_a_constrained_retry_restores_the_original_budgets() {
    let p = two_barriers();
    let mut r = Router::new(&p).unwrap();
    let mut failures = vec![AttemptFailures::default(); 3];
    for i in [0, 1] {
        r.try_route(i, false, &mut vec![], &|| false).0.unwrap();
    }
    let before = r.wire_route.clone();
    let mut calls = 0;
    let result = r.negotiate(
        &mut failures,
        &mut |_| {
            calls += 1;
            if calls == 4 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
        &|| false,
    );
    assert!(result.is_break());
    assert_eq!(r.stats.negotiation_trials, 2);
    assert_eq!(r.wire_route, before);
    assert_eq!(r.rip_count, [0, 0, 0]);
    r.verify_all(&mut failures);
    assert_eq!(r.missing(), vec![2]);
}

#[test]
fn negotiation_respects_the_critical_tier_and_exhausted_rip_up_counts() {
    for critical in [false, true] {
        let mut p = crossing(true);
        if critical {
            p.rules.critical_nets.insert(p.terminals[0].net);
        }
        let mut r = obstructed(&p);
        if !critical {
            r.rip_count[0] = 1;
        }
        let mut failures = vec![AttemptFailures::default(); 2];
        assert!(
            r.negotiate(&mut failures, &mut |_| ControlFlow::Continue(()), &|| false)
                .is_continue()
        );
        assert_eq!(r.stats.rip_ups, 0);
        assert_eq!(r.missing(), vec![1]);
    }
}
