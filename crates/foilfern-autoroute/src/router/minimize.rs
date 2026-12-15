//! Reconsider expensive layer changes after a complete detailed pass.
//! The mutable geometry is limited to generated leaves of the route tree.
//! A trial cannot move source copper or rip up a neighbour. The editor
//! still checks the filled board before choosing an optimized candidate.

use std::{cmp::Reverse, collections::BTreeSet, ops::ControlFlow};

use super::{Progress, RouteState, Router, UnroutedReason};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cleanup {
    SingleLayer,
    FewerVias,
}

const MAX_PROBES: usize = 32;

fn length(route: &RouteState) -> i128 {
    route
        .runs
        .iter()
        .flat_map(|run| run.points.windows(2))
        .map(|pair| i128::from((pair[0].to_point() - pair[1].to_point()).length().to_nm()))
        .sum()
}

/// Excess over the unobstructed horizontal/diagonal distance. Use it
/// only for prioritization. Acceptance always measures the actual copper.
fn detour(route: &RouteState) -> i128 {
    let Some(run) = route.runs.first() else {
        return 0;
    };
    let (Some(a), Some(b)) = (run.points.first(), run.points.last()) else {
        return 0;
    };
    let dx = i128::from(a.x.abs_diff(b.x));
    let dy = i128::from(a.y.abs_diff(b.y));
    length(route) - (dx.max(dy) + dx.min(dy) * 4142 / 10_000)
}

fn better(old: &RouteState, new: &RouteState, via_cost: i128) -> bool {
    let Some(saved) = old.vias.len().checked_sub(new.vias.len()) else {
        return false;
    };
    let extra = length(new) - length(old);
    if saved == 0 {
        // Avoid churn for a rounding difference or a one-cell jog.
        extra < -500_000
    } else {
        // Require an improvement in the original cost model, leaving
        // a quarter of the via credit as margin against long detours.
        extra * 4 <= 3 * via_cost * saved as i128
    }
}

impl Router<'_> {
    pub(super) fn minimize_vias(
        &mut self,
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<()> {
        let via_cost = i128::from(self.problem.rules.via_cost.to_nm());
        if via_cost <= 0 {
            return ControlFlow::Continue(());
        }
        let mut queue = BTreeSet::new();
        for (id, route) in self.routes.iter().enumerate() {
            let Some(r) = route else {
                continue;
            };
            if self.is_critical(r.net) || self.paired(r.net) || self.reference_signal(r.net) {
                continue;
            }
            let gain = if r.vias.is_empty() {
                let extra = detour(r);
                if extra < 500_000 {
                    continue;
                }
                extra
            } else {
                0
            };
            queue.insert((Reverse((r.vias.len(), gain)), id));
        }
        let mut via_budget = MAX_PROBES;
        let mut shortcut_budget = MAX_PROBES;
        for (Reverse((vias, _)), id) in queue.into_iter().take(8 * MAX_PROBES) {
            if (vias > 0 && via_budget == 0) || (vias == 0 && shortcut_budget == 0) {
                continue;
            }
            if stop() {
                return ControlFlow::Break(());
            }
            // A later wire can start on the opposite pad of this bridge
            // without referencing its route ID. Replay the proof after
            // each replacement, including indirect pad attachments.
            let mut removed = BTreeSet::from([id]);
            self.include_dependents(&mut removed);
            if removed.len() != 1 {
                continue;
            }
            self.report(progress)?;
            let Some(old) = self.routes[id].take() else {
                continue;
            };
            let w = old.wire;
            self.wire_route[w] = None;
            // Do not offer the old route as an anchor. Its geometry can
            // stay indexed during the search: it is same-net copper, and
            // the old drills conservatively exclude new drill locations.
            if vias == 0 {
                shortcut_budget -= 1;
                self.stats.shortcut_trials += 1;
            } else {
                via_budget -= 1;
                self.stats.via_trials += 1;
            }
            let goal = if vias <= 1 {
                Cleanup::SingleLayer
            } else {
                Cleanup::FewerVias
            };
            let (outcome, displaced) =
                self.try_route_inner(w, false, &mut Vec::new(), stop, Some(goal));
            debug_assert!(displaced.is_empty());
            if outcome.is_ok() {
                // Every successful strict search appends a single route.
                let new = self
                    .routes
                    .last()
                    .and_then(Option::as_ref)
                    .expect("just committed a strict route");
                if better(&old, new, via_cost) {
                    self.stats.removed_vias += old.vias.len() - new.vias.len();
                    self.stats.shortened_branches += usize::from(vias == 0);
                    for i in old.items {
                        self.items.remove(i);
                    }
                    self.rebuild_route_maps();
                    continue;
                }
                let replacement = self
                    .routes
                    .pop()
                    .flatten()
                    .expect("just inspected this route");
                for i in replacement.items {
                    self.items.remove(i);
                }
                self.rebuild_route_maps();
            }
            self.routes[id] = Some(old);
            self.wire_route[w] = Some(id);
            if outcome == Err(UnroutedReason::Cancelled) {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::{Ep, P, PadStub, Run};
    use crate::{LayerScope, RoutingProblem, Shape, Terminal};
    use foilfern_core::types::{Layer, Length, Point, Uuid};

    fn test_case(critical: bool) -> RoutingProblem {
        let at = |x: i64, y: i64| Point::from_nm(x * 1_000_000, y * 1_000_000);
        let mut p = RoutingProblem::new(
            vec![vec![at(0, 0), at(12, 0), at(12, 8), at(0, 8)]],
            vec![Layer::TOP_COPPER, Layer::BOT_COPPER],
            Default::default(),
        );
        let net = Uuid::new_random();
        if critical {
            p.rules.critical_nets.insert(net);
        }
        let [a, b] = [at(2, 4), at(10, 4)].map(|position| {
            p.add_terminal(Terminal {
                net,
                position,
                shape: Shape::rect(position, Length::new(1_000_000), Length::new(1_000_000)),
                layers: LayerScope::single(Layer::TOP_COPPER),
                clearance: None,
            })
        });
        p.connect(a, b);
        p
    }

    fn two_vias(p: &RoutingProblem) -> Router<'_> {
        let mut r = Router::new(p).unwrap();
        let [a, x, y, b] = [2, 4, 8, 10].map(|i| P::new(i * 1_000_000, 4_000_000));
        let run = |layer, start, end| Run {
            layer,
            width: p.rules.trace_width,
            points: vec![start, end],
        };
        let terminal = |i| Ep::Terminal(i, PadStub::default());
        r.commit(
            0,
            vec![run(0, a, x), run(1, x, y), run(0, y, b)],
            vec![x, y],
            terminal(0),
            terminal(1),
        );
        r
    }

    #[test]
    fn removes_a_redundant_pair_without_repricing_the_input() {
        let p = test_case(false);
        let mut r = two_vias(&p);
        let cost = r.via_cost;
        assert!(
            r.minimize_vias(&mut |_| ControlFlow::Continue(()), &|| false)
                .is_continue()
        );
        assert_eq!(r.via_cost, cost);
        assert!(r.connected_all());
        assert_eq!(r.stats.removed_vias, 2);
        let replacement = r.routes[r.wire_route[0].unwrap()].as_ref().unwrap();
        assert_eq!(replacement.runs.len(), 1);
        assert_eq!(replacement.runs[0].layer, 0);
        assert!(replacement.vias.is_empty());
        assert_eq!(length(replacement), 8_000_000);
        assert!(r.items.iter().all(|i| i.route != Some(0)));
        assert_eq!(r.rip_count, [0]);
    }

    #[test]
    fn preserves_critical_copper_and_rolls_back_cancelled_probes() {
        for critical in [true, false] {
            let p = test_case(critical);
            let mut r = two_vias(&p);
            let vias = r.routes[0].as_ref().unwrap().vias.clone();
            let status = r.minimize_vias(&mut |_| ControlFlow::Break(()), &|| false);
            assert_eq!(status.is_continue(), critical);
            assert_eq!(r.routes[0].as_ref().unwrap().vias, vias);
            assert_eq!(r.wire_route, [Some(0)]);
            assert_eq!(r.stats.via_trials, 0);
        }
    }

    #[test]
    fn keeps_the_only_via_if_no_terminal_layer_is_shared() {
        let mut p = test_case(false);
        p.terminals[1].layers = LayerScope::single(Layer::BOT_COPPER);
        let mut r = Router::new(&p).unwrap();
        let via = P::new(6_000_000, 4_000_000);
        let a = p.terminals[0].position.into();
        let b = p.terminals[1].position.into();
        let run = |layer, start, end| Run {
            layer,
            width: p.rules.trace_width,
            points: vec![start, end],
        };
        r.commit(
            0,
            vec![run(0, a, via), run(1, via, b)],
            vec![via],
            Ep::Terminal(0, PadStub::default()),
            Ep::Terminal(1, PadStub::default()),
        );
        let count = r.items.iter().count();
        assert!(
            r.minimize_vias(&mut |_| ControlFlow::Continue(()), &|| false)
                .is_continue()
        );
        assert_eq!(r.stats.searches, 0);
        assert_eq!(r.stats.via_trials, 1);
        assert_eq!(r.items.iter().count(), count);
        assert_eq!(r.wire_route, [Some(0)]);
        assert_eq!(r.routes[0].as_ref().unwrap().vias, [via]);
    }

    #[test]
    fn shortens_an_independent_single_layer_detour_without_new_drills() {
        let p = test_case(false);
        let mut r = Router::new(&p).unwrap();
        let start = p.terminals[0].position.into();
        let end = p.terminals[1].position.into();
        let run = Run {
            layer: 0,
            width: p.rules.trace_width,
            points: vec![
                start,
                P::new(4_000_000, 6_000_000),
                P::new(8_000_000, 6_000_000),
                end,
            ],
        };
        r.commit(
            0,
            vec![run],
            vec![],
            Ep::Terminal(0, PadStub::default()),
            Ep::Terminal(1, PadStub::default()),
        );
        assert!(
            r.minimize_vias(&mut |_| ControlFlow::Continue(()), &|| false)
                .is_continue()
        );
        let final_branch = r.routes[r.wire_route[0].unwrap()].as_ref().unwrap();
        assert_eq!(length(final_branch), 8_000_000);
        assert!(final_branch.vias.is_empty());
        assert_eq!(r.stats.shortcut_trials, 1);
        assert_eq!(r.stats.shortened_branches, 1);
        assert_eq!(r.stats.via_trials, 0);
        // A second pass owes no work on a direct octilinear segment.
        assert!(
            r.minimize_vias(&mut |_| ControlFlow::Continue(()), &|| false)
                .is_continue()
        );
        assert_eq!(r.stats.shortcut_trials, 1);
    }

    #[test]
    fn keeps_an_indirectly_used_bridge() {
        let mut p = test_case(false);
        let at = Point::from_nm(2_000_000, 6_000_000);
        let c = p.add_terminal(Terminal {
            net: p.terminals[0].net,
            position: at,
            shape: Shape::rect(at, Length::new(1_000_000), Length::new(1_000_000)),
            layers: LayerScope::single(Layer::TOP_COPPER),
            clearance: None,
        });
        // B-C was drawn from A because the two-via bridge joined A-B.
        p.connect(crate::TerminalId(1), c);
        let mut r = two_vias(&p);
        r.commit(
            1,
            vec![Run {
                layer: 0,
                width: p.rules.trace_width,
                points: vec![p.terminals[0].position.into(), at.into()],
            }],
            vec![],
            Ep::Terminal(0, PadStub::default()),
            Ep::Terminal(c.0, PadStub::default()),
        );
        assert!(
            r.minimize_vias(&mut |_| ControlFlow::Continue(()), &|| false)
                .is_continue()
        );
        assert_eq!(r.stats.via_trials, 0);
        assert!(r.connected_all());
        assert_eq!(r.wire_route, [Some(0), Some(1)]);
    }

    #[test]
    fn the_elimination_budget_rejects_long_detours() {
        let p = test_case(false);
        let r = two_vias(&p);
        let old = r.routes[0].as_ref().unwrap();
        let mut new = old.clone();
        new.vias.clear();
        new.runs[0].points.insert(1, P::new(3_000_000, 500_000));
        assert!(!better(old, &new, 2_000_000));
    }
}
