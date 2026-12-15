//! Solve a bounded multiple-choice compatibility problem. Each pad can
//! claim at most one lead. Pair conflicts are tested by the same geometry
//! used for actual tracks, vias and stop-mask windows.

use super::{MAX_GROUP, Pad, Router};
use crate::TerminalId;

const NODE_LIMIT: usize = 4096;

pub(super) struct Plan {
    pub chosen: Vec<Option<usize>>,
    pub limited: bool,
    pub conflicts: Vec<Vec<TerminalId>>,
}

struct Solver<'a> {
    pads: &'a [Pad],
    // One forbidden-option bit set per remaining pad.
    conflicts: Vec<Vec<[u16; MAX_GROUP]>>,
    best: Vec<Option<usize>>,
    current: Vec<Option<usize>>,
    best_count: usize,
    best_cost: i128,
    remaining: usize,
    stop: &'a dyn Fn() -> bool,
}

impl Solver<'_> {
    fn visit(&mut self, p: usize, count: usize, cost: i128, blocked: [u16; MAX_GROUP]) {
        if self.remaining == 0 {
            return;
        }
        if self.remaining.is_multiple_of(64) && (self.stop)() {
            self.remaining = 0;
            return;
        }
        self.remaining -= 1;
        if p == self.pads.len() {
            if count > self.best_count || (count == self.best_count && cost < self.best_cost) {
                self.best_count = count;
                self.best_cost = cost;
                self.best.clone_from(&self.current);
            }
            return;
        }
        let mut upper = count;
        let mut lower = cost;
        for (i, pad) in self.pads.iter().enumerate().skip(p) {
            if let Some((_, choice)) = pad
                .choices
                .iter()
                .enumerate()
                .find(|(j, _)| blocked[i] & (1 << j) == 0)
            {
                upper += 1;
                lower += i128::from(choice.cost);
            }
        }
        if upper < self.best_count || (upper == self.best_count && lower >= self.best_cost) {
            return;
        }
        for (j, site) in self.pads[p].choices.iter().enumerate() {
            if self.remaining == 0 {
                break;
            }
            if blocked[p] & (1 << j) != 0 {
                continue;
            }
            let mut next = blocked;
            for (mask, denied) in next.iter_mut().zip(self.conflicts[p][j]) {
                *mask |= denied;
            }
            self.current[p] = Some(j);
            self.visit(p + 1, count + 1, cost + i128::from(site.cost), next);
        }
        self.current[p] = None;
        self.visit(p + 1, count, cost, blocked);
    }
}

pub(super) fn assign(router: &mut Router<'_>, pads: &[Pad], stop: &dyn Fn() -> bool) -> Plan {
    let mut blocked = [0u16; MAX_GROUP];
    let mut conflicts = pads
        .iter()
        .map(|p| vec![[0u16; MAX_GROUP]; p.choices.len()])
        .collect::<Vec<_>>();
    for (i, pad) in pads.iter().enumerate() {
        if stop() {
            return Plan {
                chosen: vec![None; pads.len()],
                limited: true,
                conflicts: vec![Vec::new(); pads.len()],
            };
        }
        for (j, site) in pad.choices.iter().enumerate() {
            if !site.clear(router) {
                blocked[i] |= 1 << j;
                continue;
            }
            let added = site
                .occupied(router)
                .into_iter()
                .map(|item| router.items.insert(item))
                .collect::<Vec<_>>();
            for (k, other) in pads.iter().enumerate().skip(i + 1) {
                for (s, c) in other.choices.iter().enumerate() {
                    if !c.clear(router) {
                        conflicts[i][j][k] |= 1 << s;
                        conflicts[k][s][i] |= 1 << j;
                    }
                }
            }
            for index in added {
                router.items.remove(index);
            }
        }
    }
    let mut solver = Solver {
        pads,
        conflicts,
        best: vec![None; pads.len()],
        current: vec![None; pads.len()],
        best_count: 0,
        best_cost: i128::MAX,
        remaining: NODE_LIMIT,
        stop,
    };
    solver.visit(0, 0, 0, blocked);
    let rivals = (0..pads.len())
        .map(|i| {
            solver
                .best
                .iter()
                .enumerate()
                .filter_map(|(k, chosen)| {
                    let option = (*chosen)?;
                    (solver.conflicts[k][option][i] != 0).then_some(TerminalId(pads[k].terminal))
                })
                .collect()
        })
        .collect();
    Plan {
        chosen: solver.best,
        limited: solver.remaining == 0,
        conflicts: rivals,
    }
}
