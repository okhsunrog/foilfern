//! Retry one blocked pad escape without moving a lower-priority connection
//! ahead of a protected one. The probe is private to the grid router and
//! produces no board objects. No upstream counterpart.

use super::{Core, Ep, Item, Progress, Router, RoutingResult, Unrouted, UnroutedReason};
use crate::error::Result;
use crate::problem::TerminalId;
use std::ops::ControlFlow;

impl Router<'_> {
    pub fn run(
        self,
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> Result<RoutingResult> {
        let problem = self.problem;
        let rules = &problem.rules;
        let can_retry = rules.pad_escape
            && rules.detour_search
            && self.routing.len() > 1
            && !rules.critical_nets.is_empty();
        let (mut original, cancelled) = self.run_pass(progress, stop, Vec::new());
        if cancelled
            || !can_retry
            || original.is_complete()
            || stop()
            || !original
                .routes
                .iter()
                .any(|r| rules.critical_nets.contains(&r.net))
        {
            return Ok(original);
        }
        let Some(blocked) = original.unrouted.iter().find(|wire| {
            let (a, b) = wire.terminals;
            !rules.critical_nets.contains(&wire.net)
                && !rules.no_vias.contains(&wire.net)
                && (problem.pad_terminals.contains(&a) || problem.pad_terminals.contains(&b))
                && matches!(
                    wire.reason,
                    UnroutedReason::DisconnectedGrid | UnroutedReason::NoPath
                )
                && matches!(
                    wire.soft_reason,
                    Some(
                        UnroutedReason::ProtectedRoute
                            | UnroutedReason::DisconnectedGrid
                            | UnroutedReason::NoPath
                    )
                )
        }) else {
            return Ok(original);
        };

        // The first pass has released its grid buffers. A new search can use
        // the same memory budget, with cumulative effort for progress reports.
        let mut retry = Self::new(problem)?;
        retry.stats = original.stats;
        if retry.report(progress).is_break() || stop() {
            return Ok(original);
        }
        let reservations = retry.probe_pad_exits(blocked, stop);
        if reservations.is_empty() || stop() {
            original.stats = retry.stats;
            return Ok(original);
        }
        retry.stats.exit_retries += 1;
        let (mut alternative, cancelled) = retry.run_pass(progress, stop, reservations);
        // Fewer opens alone could conceal losing another branch. Compare the
        // original requests and terminal pairs, including split multi-pad nets.
        if !cancelled
            && alternative.unrouted.len() < original.unrouted.len()
            && alternative.unrouted.iter().all(|later| {
                original.unrouted.iter().any(|prior| {
                    prior.request == later.request
                        && prior.net == later.net
                        && prior.terminals == later.terminals
                })
            })
        {
            alternative.stats.exit_recoveries += 1;
            Ok(alternative)
        } else {
            original.stats = alternative.stats;
            Ok(original)
        }
    }

    /// Find a legal path against fixed geometry alone. Only its first and last
    /// via at a pad end can be reserved. Remove all speculative connectivity,
    /// trace geometry and occupancy before the priority tier runs.
    fn probe_pad_exits(&mut self, failed: &Unrouted, stop: &dyn Fn() -> bool) -> Vec<Item> {
        let Some(w) = self.wires.iter().position(|wire| {
            wire.request == failed.request
                && (TerminalId(wire.a), TerminalId(wire.b)) == failed.terminals
        }) else {
            return Vec::new();
        };
        self.stats.exit_probes += 1;
        if self.try_route(w, false, &mut Vec::new(), stop).0.is_err() {
            return Vec::new();
        }
        let Some(Some(route)) = self.routes.pop() else {
            return Vec::new();
        };
        let at_pad = |ep| matches!(ep, Ep::Terminal(t,_) if self.problem.pad_terminals.contains(&TerminalId(t)));
        let mut reserved = Vec::new();
        for item in self.items.iter().filter(|item| item.route.is_some()) {
            if let Core::Point(p) = item.core
                && ((at_pad(route.start) && route.vias.first() == Some(&p))
                    || (at_pad(route.end) && route.vias.last() == Some(&p)))
            {
                reserved.push(Item {
                    route: None,
                    ..item.clone()
                });
            }
        }
        for item in route.items {
            self.items.remove(item);
        }
        self.wire_route[w] = None;
        self.trace_maps.clear();
        self.via_maps.clear();
        self.rebuild_route_maps();
        reserved
    }
}
