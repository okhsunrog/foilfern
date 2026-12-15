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
