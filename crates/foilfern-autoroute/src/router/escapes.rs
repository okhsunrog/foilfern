//! Joint breakout planning for crowded pad rows. No upstream counterpart.
//! Reserve compatible local geometry in a single priority tier. The board
//! receives only complete connections checked by the ordinary router.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use super::{Ep, Item, LayerScope, P, Progress, Router, Run, TerminalId, UnroutedReason};
use crate::{EscapePlan, EscapeState};

mod allocation;
mod probes;

const MAX_GROUP: usize = 8;
const MAX_PADS: usize = 96;
const MAX_CANDIDATES: usize = 8;

#[derive(Clone, Debug)]
pub(super) struct Exit {
    net: u32,
    lead: Run,
    /// Optional layer change, followed by a short receiving-layer stub
    /// if the via center is not itself a grid node.
    via: Option<P>,
    tail: Option<Run>,
    cost: i64,
}

impl Exit {
    pub(super) fn access(&self) -> (usize, P) {
        let run = self.tail.as_ref().unwrap_or(&self.lead);
        // Every sampled run contains at least its end point.
        (run.layer, *run.points.last().expect("nonempty escape"))
    }

    pub(super) fn attach(&self, runs: &mut Vec<Run>, vias: &mut Vec<P>, front: bool) {
        let mut lead = self.lead.clone();
        let launch = self.tail.as_ref().unwrap_or(&self.lead);
        if front {
            let first = &mut runs[0];
            first.points.splice(..1, launch.points.iter().copied());
            if let Some(via) = self.via {
                vias.insert(0, via);
                runs.insert(0, lead);
            }
        } else {
            // There is always a run for a nonempty search path.
            let last = runs.last_mut().expect("search path");
            last.points.pop();
            last.points.extend(launch.points.iter().rev().copied());
            if let Some(via) = self.via {
                lead.points.reverse();
                vias.push(via);
                runs.push(lead);
            }
        }
    }

    fn occupied(&self, router: &Router<'_>) -> Vec<Item> {
        let mut runs = vec![self.lead.clone()];
        runs.extend(self.tail.clone());
        router.route_items(usize::MAX, self.net, &runs, self.via.as_slice())
    }

    fn clear(&self, router: &Router<'_>) -> bool {
        std::iter::once(&self.lead).chain(&self.tail).all(|run| {
            run.points.windows(2).all(|p| {
                router.check_segment_strict(p[0], p[1], run.layer, self.net, run.half_width())
            })
        }) && self.via.is_none_or(|v| {
            router
                .items
                .check_via(v, self.net, None, &mut |_| false)
                .is_ok()
        })
    }
}

struct Pad {
    terminal: usize,
    wire: usize,
    center: P,
    choices: Vec<Exit>,
    /// Fixed objects encountered while sampling the pad's exits.
    blockers: Vec<crate::AccessBlocker>,
}

impl Router<'_> {
    pub(super) fn joint_escapes(
        &mut self,
        order: &[usize],
        critical: bool,
        progress: &mut dyn FnMut(Progress) -> ControlFlow<()>,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<()> {
        let mut pending = self.crowded_pads(order, critical, stop)?;
        if pending.is_empty() {
            return ControlFlow::Continue(());
        }
        let mut temporary = Vec::new();
        let mut first = BTreeSet::new();
        let mut queue = Vec::new();
        let first_report = self.escape_plans.len();
        let max_distance =
            (self.problem.rules.via_diameter.to_nm().saturating_mul(4)).max(2_000_000);
        while !pending.is_empty() {
            if stop() {
                break;
            }
            // Choose the least flexible pad first. Nearby pads contend
            // for the same local resources even on opposite faces.
            let origin = pending.remove(0);
            let mut group = vec![origin];
            let mut i = 0;
            while i < pending.len() && group.len() < MAX_GROUP {
                let v = pending[i].center;
                let near = group.iter().any(|other| {
                    other
                        .center
                        .x
                        .abs_diff(v.x)
                        .max(other.center.y.abs_diff(v.y))
                        <= max_distance as u64
                });
                if near {
                    group.push(pending.remove(i));
                } else {
                    i += 1;
                }
            }
            let plan = allocation::assign(self, &group, stop);
            for (idx, (p, choice)) in group.iter().zip(plan.chosen).enumerate() {
                let selected = choice.map(|index| p.choices[index].clone());
                let state = if selected.is_some() {
                    EscapeState::Assigned
                } else if p.choices.is_empty() {
                    EscapeState::NoSite
                } else if plan.limited {
                    EscapeState::Budget
                } else {
                    EscapeState::Contested
                };
                self.stats.escape_pads += 1;
                self.stats.escape_sites += p.choices.len();
                if self.problem.rules.search_evidence && self.escape_plans.len() < MAX_PADS {
                    self.escape_plans.push(EscapePlan {
                        terminal: TerminalId(p.terminal),
                        state,
                        sites: p.choices.len(),
                        via: selected.as_ref().and_then(|c| c.via.map(P::to_point)),
                        exit: selected.as_ref().map(|c| c.access().1.to_point()),
                        blockers: p.blockers.clone(),
                        competing: if state == EscapeState::Contested {
                            plan.conflicts[idx].clone()
                        } else {
                            Vec::new()
                        },
                    });
                }
                let Some(exit) = selected else { continue };
                self.stats.escape_assignments += 1;
                if first.insert(p.wire) {
                    queue.push(p.wire);
                }
                for mut item in exit.occupied(self) {
                    // There is no physical hole until the full route commits.
                    item.route = None;
                    item.via_keep_own = None;
                    temporary.push(self.items.insert(item));
                }
                self.exits.insert(p.terminal, exit);
            }
        }
        // One raster rebuild for the whole tier. No soft rip-up runs
        // while speculative obstacles are present.
        if temporary.is_empty() {
            return if stop() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            };
        }
        self.trace_maps.clear();
        self.via_maps.clear();
        let mut outcome = ControlFlow::Continue(());
        for w in queue {
            if stop() || self.report(progress).is_break() {
                outcome = ControlFlow::Break(());
                break;
            }
            if self.is_connected(w) {
                continue;
            }
            match self.try_route(w, false, &mut Vec::new(), stop).0 {
                Ok(()) => {
                    self.stats.escape_connections += 1;
                    if let Some(id) = self.wire_route[w]
                        && let Some(route) = &self.routes[id]
                    {
                        for end in [route.start, route.end] {
                            if let Ep::Terminal(t, _) = end
                                && let Some(report) = self.escape_plans[first_report..]
                                    .iter_mut()
                                    .find(|r| r.terminal.0 == t && r.state == EscapeState::Assigned)
                            {
                                report.state = EscapeState::Routed;
                            }
                        }
                    }
                }
                Err(UnroutedReason::Cancelled) => {
                    outcome = ControlFlow::Break(());
                    break;
                }
                Err(_) => {}
            }
        }
        for item in temporary {
            self.items.remove(item);
        }
        self.exits.clear();
        self.trace_maps.clear();
        self.via_maps.clear();
        outcome
    }

    fn crowded_pads(
        &self,
        order: &[usize],
        critical: bool,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<(), Vec<Pad>> {
        let comps = self.components();
        let mut members = vec![0usize; comps.len()];
        for &c in &comps {
            members[c] += 1;
        }
        let mut requested = BTreeMap::new();
        for &w in order {
            let wire = self.wires[w];
            if self.is_critical(wire.net) != critical
                || comps[wire.a] == comps[wire.b]
                || self.package_link(wire).is_some()
            {
                continue;
            }
            for (t, other) in [(wire.a, wire.b), (wire.b, wire.a)] {
                if members[comps[t]] == 1
                    && self.problem.pad_terminals.contains(&TerminalId(t))
                    && self.net_region(wire.net).is_none()
                {
                    requested.entry(t).or_insert((w, other));
                }
            }
        }
        if requested.is_empty() {
            return ControlFlow::Continue(Vec::new());
        }
        let neighbors = rstar::RTree::bulk_load(
            self.problem
                .pad_terminals
                .iter()
                .filter_map(|id| {
                    let p = P::from(self.problem.terminals.get(id.0)?.position);
                    Some([p.x, p.y])
                })
                .collect(),
        );
        let mut pads = Vec::new();
        for (t, (w, other)) in requested {
            if stop() {
                return ControlFlow::Break(());
            }
            let term = &self.problem.terminals[t];
            let LayerScope::Only(layers) = &term.layers else {
                continue;
            };
            let [side] = layers.as_slice() else { continue };
            let net = self.wires[w].net;
            let Some(layer) = self
                .routing
                .iter()
                .position(|&i| self.problem.copper_layers[i] == *side)
                .filter(|&layer| self.layer_allowed(net, layer))
            else {
                continue;
            };
            if let Some(pad) = self.sample_exits(t, w, other, layer, &neighbors, stop) {
                pads.push(pad);
            }
        }
        let key = |a: &Pad| (a.choices.len(), a.center.y, a.center.x, a.wire);
        pads.sort_by_key(&key);
        // Isolated cases with no site need evidence, not a reservation slot.
        let mut free = 0;
        pads.retain(|p| {
            if p.choices.is_empty() {
                free += 1;
                free <= 16
            } else {
                true
            }
        });
        pads.truncate(MAX_PADS);
        ControlFlow::Continue(pads)
    }
}

#[cfg(test)]
mod tests;
