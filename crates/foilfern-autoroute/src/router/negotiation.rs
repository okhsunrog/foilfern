//! Bounded conflict negotiation on generated copper. No upstream counterpart.
//!
//! Try one missing link and its displaced neighbors in isolation. Commit only
//! if every old connection survives. A separate strict step can change the
//! spanning tree of a net when the caller permits connectivity-only routing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::ControlFlow;

use super::{AttemptFailures, Items, Progress, RouteId, RouteState, Router, UnroutedReason, Wire};

const MAX_TRIALS: usize = 24;
const MAX_TRIAL_WIRES: usize = 12;
/// Limit the number of displaced branches a single target can ask to keep.
/// All retries count against the same global trial and work limits.
const MAX_AVOIDED: usize = 3;
const MAX_TRIAL_WORK: usize = 96;
const MAX_ISLAND_SEARCHES: usize = 32;
const MAX_INCIDENT: usize = 16;

enum Repair {
    Complete,
    Blocked(usize),
    Exhausted,
}

/// Preserve generated geometry, connectivity and individual rip-up budgets.
/// Work counters and learned congestion survive even a rejected attempt.
/// The large grid and search buffers stay in place.
struct Checkpoint {
    items: Items,
    routes: Vec<Option<RouteState>>,
    wire_route: Vec<Option<RouteId>>,
    rip_count: Vec<u32>,
}

impl Checkpoint {
    fn capture(router: &Router<'_>) -> Self {
        Self {
            items: router.items.clone(),
            routes: router.routes.clone(),
            wire_route: router.wire_route.clone(),
            rip_count: router.rip_count.clone(),
        }
    }

    fn restore(self, router: &mut Router<'_>) {
        router.items = self.items;
        router.routes = self.routes;
        router.wire_route = self.wire_route;
        router.rip_count = self.rip_count;
        router.rebuild_route_maps();
    }
}

impl Router<'_> {
    fn missing(&self) -> Vec<usize> {
        let components = self.components();
        self.wires
            .iter()
            .enumerate()
            .filter_map(|(i, wire)| (components[wire.a] != components[wire.b]).then_some(i))
            .collect()
    }

    pub(super) fn negotiate(
        &mut self,
        failures: &mut [AttemptFailures],
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<()> {
        let mut budget = MAX_TRIAL_WORK;
        if self.problem.rules.max_rip_ups > 0 && self.routes.iter().any(Option::is_some) {
            let mut targets = self.missing();
            targets.sort_by_key(|&i| !self.is_critical(self.wires[i].net));
            let mut trials = MAX_TRIALS;
            for w in targets {
                if budget == 0 || trials == 0 {
                    break;
                }
                if self.is_connected(w) {
                    continue;
                }
                let mut avoid = Vec::new();
                while trials > 0 && budget > 0 {
                    trials -= 1;
                    let p = match self.trial(w, &avoid, &mut budget, progress, stop)? {
                        Repair::Complete => {
                            self.stats.negotiation_recoveries += 1;
                            failures[w] = AttemptFailures::default();
                            break;
                        }
                        Repair::Exhausted => break,
                        Repair::Blocked(p) => p,
                    };
                    if p == w
                        || self.wire_route[p].is_none()
                        || avoid.len() >= MAX_AVOIDED
                        || avoid.contains(&p)
                    {
                        break;
                    }
                    avoid.push(p);
                    // With no other movable branch the strict search has
                    // already ruled out this alternative.
                    if !self.routes.iter().flatten().any(|r| {
                        !avoid.contains(&r.wire)
                            && self.rip_count[r.wire] < self.problem.rules.max_rip_ups
                            && (self.is_critical(self.wires[w].net) || !self.is_critical(r.net))
                    }) {
                        break;
                    }
                }
            }
        }
        if !self.problem.flexible_nets.is_empty() {
            self.join_islands(failures, progress, stop)?;
        }
        ControlFlow::Continue(())
    }

    /// If one path displaced a neighbor we could not restore, try a
    /// different path around that neighbor's original copper. The pins
    /// expire after the trial without consuming the neighbor's budget.
    fn trial(
        &mut self,
        target: usize,
        avoid: &[usize],
        budget: &mut usize,
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<(), Repair> {
        if stop() {
            return ControlFlow::Break(());
        }
        self.report(progress)?;
        let before = self.missing();
        let saved = Checkpoint::capture(self);
        for &p in avoid {
            self.rip_count[p] = self.problem.rules.max_rip_ups;
        }
        self.stats.negotiation_trials += 1;
        let result = self.restore_neighborhood(target, budget, progress, stop);
        if stop() {
            saved.restore(self);
            return ControlFlow::Break(());
        }
        if matches!(result, ControlFlow::Continue(Repair::Complete)) {
            let after = self.missing();
            // A net's aggregate count could hide a lost branch.
            if after.len() < before.len() && after.iter().all(|i| before.binary_search(i).is_ok()) {
                for &p in avoid {
                    self.rip_count[p] = saved.rip_count[p];
                }
                return result;
            }
            saved.restore(self);
            return ControlFlow::Continue(Repair::Exhausted);
        }
        saved.restore(self);
        result
    }

    /// Keep every accepted connection. Only reconsider missing requests
    /// with exact edges, in the same priority order as negotiation.
    pub(super) fn finish_edges(
        &mut self,
        failures: &mut [AttemptFailures],
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<()> {
        let mut pending = self.missing();
        if pending.is_empty() {
            return ControlFlow::Continue(());
        }
        pending.sort_by_key(|&w| !self.is_critical(self.wires[w].net));
        self.exact_edges = true;
        self.trace_maps.clear();
        for w in pending.into_iter().take(MAX_TRIALS) {
            if self.is_connected(w) {
                continue;
            }
            if stop() {
                return ControlFlow::Break(());
            }
            self.report(progress)?;
            match self.try_route(w, false, &mut Vec::new(), stop).0 {
                Ok(()) => {
                    failures[w] = AttemptFailures::default();
                    self.stats.edge_recoveries += 1;
                }
                Err(UnroutedReason::Cancelled) => return ControlFlow::Break(()),
                Err(_) => {}
            }
        }
        ControlFlow::Continue(())
    }

    /// Pin each successful replacement until the other affected pairs have
    /// been restored. Never reset the caller's rip-up counts between trials.
    fn restore_neighborhood(
        &mut self,
        target: usize,
        budget: &mut usize,
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<(), Repair> {
        let mut queued = VecDeque::from([target]);
        let mut pinned = Vec::new();
        while let Some(w) = queued.pop_front() {
            if self.is_connected(w) {
                continue;
            }
            if *budget == 0 || pinned.len() >= MAX_TRIAL_WIRES {
                return ControlFlow::Continue(Repair::Exhausted);
            }
            if stop() {
                return ControlFlow::Break(());
            }
            if w != target {
                self.report(progress)?;
            }
            *budget -= 1;
            let mut scratch = Vec::new();
            let (strict, _) = self.try_route(w, false, &mut scratch, stop);
            if strict == Err(UnroutedReason::Cancelled) {
                return ControlFlow::Break(());
            }
            if strict.is_err() {
                let (result, displaced) = self.try_route(w, true, &mut scratch, stop);
                match result {
                    Ok(()) => queued.extend(displaced),
                    Err(UnroutedReason::Cancelled) => return ControlFlow::Break(()),
                    Err(_) => return ControlFlow::Continue(Repair::Blocked(w)),
                }
            }
            pinned.push((w, self.rip_count[w]));
            self.rip_count[w] = self.problem.rules.max_rip_ups;
        }
        for (w, previous) in pinned {
            self.rip_count[w] = previous;
        }
        ControlFlow::Continue(Repair::Complete)
    }

    /// If A-B and B-C are open, try A-C without removing any copper. Replace
    /// only A-B in the demand tree. B-C still records the missing island.
    /// Never manufacture a link for explicit endpoint or region repairs.
    fn join_islands(
        &mut self,
        failures: &mut [AttemptFailures],
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<()> {
        let mut tried = BTreeSet::new();
        while tried.len() < MAX_ISLAND_SEARCHES {
            let mut changed = false;
            for (_, _, i, a, b) in self.island_choices(&tried) {
                if tried.len() >= MAX_ISLAND_SEARCHES {
                    break;
                }
                if !tried.insert((a.min(b), a.max(b))) {
                    continue;
                }
                if stop() {
                    return ControlFlow::Break(());
                }
                self.report(progress)?;
                let original = self.wires[i];
                self.wires[i] = Wire { a, b, ..original };
                match self.try_route(i, false, &mut Vec::new(), stop).0 {
                    Ok(()) => {
                        self.stats.island_links += 1;
                        failures[i] = AttemptFailures::default();
                        changed = true;
                        break;
                    }
                    Err(reason) => {
                        self.wires[i] = original;
                        if reason == UnroutedReason::Cancelled {
                            return ControlFlow::Break(());
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        ControlFlow::Continue(())
    }

    fn island_choices(
        &self,
        tried: &BTreeSet<(usize, usize)>,
    ) -> BTreeSet<(bool, i64, usize, usize, usize)> {
        let components = self.components();
        let mut incident = BTreeMap::<_, Vec<(usize, usize)>>::new();
        let mut choices = BTreeSet::new();
        for (i, wire) in self.wires.iter().enumerate() {
            let net = self.nets[wire.net as usize];
            if components[wire.a] == components[wire.b]
                || !self.problem.flexible_nets.contains(&net)
            {
                continue;
            }
            for (mid, b) in [(wire.a, wire.b), (wire.b, wire.a)] {
                let edges = incident.entry((wire.net, components[mid])).or_default();
                for &(prior, a) in edges.iter() {
                    if components[a] != components[b] && !tried.contains(&(a.min(b), a.max(b))) {
                        let terminals = &self.problem.terminals;
                        let len = (terminals[a].position - terminals[b].position)
                            .length()
                            .to_nm();
                        choices.insert((!self.is_critical(wire.net), len, prior, a, b));
                        // A large star must not allocate every pair of leaves.
                        if choices.len() > MAX_ISLAND_SEARCHES {
                            choices.pop_last();
                        }
                    }
                }
                if edges.len() < MAX_INCIDENT {
                    edges.push((i, b));
                }
            }
        }
        choices
    }
}

#[cfg(test)]
mod tests;
