//! Generate exact checked escape choices on the land's own face. Also
//! try vias between neighboring lands, including sites off the main grid.

use std::collections::{BTreeMap, BTreeSet};

use super::{Exit, MAX_CANDIDATES, P, Pad, Router, Run};
use crate::items::Violation;
use crate::router::{core_of, escape_elbows, is_octilinear};
use crate::{AccessBlocker, LayerScope};
use foilfern_core::types::Length;

fn manhattan(a: P, b: P) -> i64 {
    a.x.abs_diff(b.x)
        .saturating_add(a.y.abs_diff(b.y))
        .min(i64::MAX as u64) as i64
}

fn length(points: &[P]) -> i64 {
    points
        .windows(2)
        .map(|p| (p[1].to_point() - p[0].to_point()).length().to_nm())
        .fold(0, i64::saturating_add)
}

fn sector(from: P, to: P) -> (i64, i64) {
    let (x, y) = (to.x - from.x, to.y - from.y);
    let dominant = x.abs().max(y.abs());
    let sign = |d: i64| {
        if d.abs() < dominant / 3 {
            0
        } else {
            d.signum()
        }
    };
    (sign(x), sign(y))
}

impl Router<'_> {
    fn snapped(&self, p: P) -> Option<P> {
        let pitch = self.grid.pitch;
        let round = |x: i64| {
            x.saturating_add(pitch / 2)
                .div_euclid(pitch)
                .saturating_mul(pitch)
        };
        let point = P::new(round(p.x), round(p.y));
        self.grid.cell_at(point).map(|_| point)
    }

    fn note_blocker(&self, evidence: &mut Vec<AccessBlocker>, v: Violation) {
        if !self.problem.rules.search_evidence || evidence.len() >= 8 {
            return;
        }
        let Violation::Static(index) = v else {
            return;
        };
        let object = index.map_or(AccessBlocker::BoardEdge, |i| self.blocker(i));
        if matches!(object,AccessBlocker::Terminal(t) if t.0>=self.problem.terminals.len()) {
            return;
        }
        if !evidence.contains(&object) {
            evidence.push(object);
        }
    }

    fn escape_lead(
        &self,
        net: u32,
        layer: usize,
        from: P,
        to: P,
        blockers: &mut Vec<AccessBlocker>,
    ) -> Option<Run> {
        let width = self.width_of(net);
        let h = width.to_nm() / 2;
        let within = |p: P| {
            self.problem
                .region
                .is_none_or(|r| r.contains(p.to_point(), Length::new(h + 1)))
        };
        if !within(from) || !within(to) {
            return None;
        }
        let mut clear = |a: P, b: P| match self.items.check_segment(
            (a, b),
            self.routing[layer],
            net,
            h as f64,
            None,
            &mut |_| false,
        ) {
            Ok(()) => true,
            Err(v) => {
                self.note_blocker(blockers, v);
                false
            }
        };
        let mut points = vec![from];
        if from != to {
            if is_octilinear(from, to) {
                if !clear(from, to) {
                    return None;
                }
            } else {
                let elbow = escape_elbows(from, to)
                    .into_iter()
                    .find(|&v| within(v) && clear(from, v) && clear(v, to))?;
                points.push(elbow);
            }
            points.push(to);
        }
        Some(Run {
            layer,
            width,
            points,
        })
    }

    pub(super) fn sample_exits(
        &self,
        t: usize,
        w: usize,
        target: usize,
        layer: usize,
        neighbors: &rstar::RTree<[i64; 2]>,
        stop: &dyn Fn() -> bool,
    ) -> Option<Pad> {
        let terminal = &self.problem.terminals[t];
        let goal = &self.problem.terminals[target];
        let net = self.wires[w].net;
        let from = P::from(terminal.position);
        let to = P::from(goal.position);
        let pitch = self.grid.pitch;
        let clearance = self.clearance_of(net).to_nm();
        let width = self.width_of(net).to_nm();
        let (core, radius) = core_of(&terminal.shape);
        let (a, b) = core.bounds();
        let ext = radius.ceil() as i64;
        let beyond = clearance.saturating_add(width).max(pitch.saturating_mul(3));
        let extent = |min: i64, mid: i64, max: i64| {
            let distance = mid.abs_diff(min).max(mid.abs_diff(max));
            (distance.min(i64::MAX as u64) as i64).saturating_add(ext)
        };
        let x = extent(a.x, from.x, b.x);
        let y = extent(a.y, from.y, b.y);
        if x.max(y) > 3_000_000 || beyond > 2_000_000 || manhattan(from, to) <= x.min(y) + beyond {
            return None;
        }
        let mut blockers = Vec::new();
        let mut via_sites = BTreeSet::new();
        let mut direct = BTreeMap::new();
        let mut via_options = BTreeMap::new();
        let score = |r: &Run, p: P| {
            let cost = length(&r.points).saturating_add(manhattan(p, to));
            cost.saturating_add(if r.points.len() > 2 { pitch } else { 0 })
        };
        let retain = |options: &mut BTreeMap<_, Exit>, exit: Exit| {
            let key = sector(from, exit.access().1);
            if options.get(&key).is_none_or(|prior| prior.cost > exit.cost) {
                options.insert(key, exit);
            }
        };
        for dx in -2i64..=2 {
            for dy in -2i64..=2 {
                if dx.abs().max(dy.abs()) != 2 {
                    continue;
                }
                let edge = |v: i64, k: i64, dist: i64| v.saturating_add(k * dist / 2);
                let Some(tip) = self.snapped(P::new(
                    edge(from.x, dx, x + beyond),
                    edge(from.y, dy, y + beyond),
                )) else {
                    continue;
                };
                if tip == from {
                    continue;
                }
                via_sites.insert(tip);
                if let Some(lead) = self.escape_lead(net, layer, from, tip, &mut blockers) {
                    let cost = score(&lead, tip);
                    retain(
                        &mut direct,
                        Exit {
                            net,
                            lead,
                            via: None,
                            tail: None,
                            cost,
                        },
                    );
                }
            }
        }
        // An open pad can use ordinary routing. Keep the allocation
        // budget for pads with very few distinct launch directions.
        if direct.len() > 4 {
            return None;
        }
        let via_radius = self.rules.via_radius.ceil() as i64;
        let destinations: Vec<_> = (0..self.routing.len())
            .filter(|&i| i != layer && self.layer_allowed(net, i))
            .collect();
        if !destinations.is_empty() && !self.problem.rules.no_vias.contains(&terminal.net) {
            // Short off-grid leads can reach the center between two lands
            // even when a coarse grid misses the entire feasible interval.
            let reach = x
                .max(y)
                .saturating_add(via_radius)
                .saturating_add(beyond)
                .min(1_500_000);
            let bounds = rstar::AABB::from_corners(
                [
                    from.x.saturating_sub(2 * reach),
                    from.y.saturating_sub(2 * reach),
                ],
                [
                    from.x.saturating_add(2 * reach),
                    from.y.saturating_add(2 * reach),
                ],
            );
            for &[x, y] in neighbors.locate_in_envelope(bounds) {
                let point = P::new(x, y);
                if point == from {
                    continue;
                }
                let site = P::new(
                    from.x + (point.x - from.x) / 2,
                    from.y + (point.y - from.y) / 2,
                );
                via_sites.insert(site);
            }
            let mut candidates = via_sites.into_iter().collect::<Vec<_>>();
            candidates.sort_by_key(|&v| (manhattan(from, v), v.x, v.y));
            for site in candidates.into_iter().take(72) {
                if stop() {
                    return None;
                }
                if self
                    .problem
                    .region
                    .is_some_and(|r| !r.contains(site.to_point(), Length::new(via_radius + 1)))
                {
                    continue;
                }
                let Some(tip) = self.snapped(site) else {
                    continue;
                };
                if let Err(v) = self.items.check_via(site, net, None, &mut |_| false) {
                    self.note_blocker(&mut blockers, v);
                    continue;
                }
                let Some(lead) = self.escape_lead(net, layer, from, site, &mut blockers) else {
                    continue;
                };
                for &receiver in &destinations {
                    let Some(tail) = self.escape_lead(net, receiver, site, tip, &mut blockers)
                    else {
                        continue;
                    };
                    let mut cost =
                        score(&lead, site).saturating_add(self.problem.rules.via_cost.to_nm());
                    let face = self.problem.copper_layers[self.routing[receiver]];
                    if matches!(&goal.layers,LayerScope::Only(layers) if !layers.contains(&face)) {
                        cost = cost.saturating_add(self.problem.rules.via_cost.to_nm());
                    }
                    cost = cost.saturating_add(length(&tail.points));
                    retain(
                        &mut via_options,
                        Exit {
                            net,
                            lead: lead.clone(),
                            via: Some(site),
                            tail: Some(tail),
                            cost,
                        },
                    );
                }
            }
        }
        let mut choices = direct
            .into_values()
            .chain(via_options.into_values())
            .collect::<Vec<_>>();
        choices.sort_by_key(|x| (x.cost, x.access().1.y, x.access().1.x));
        choices.truncate(MAX_CANDIDATES);
        Some(Pad {
            terminal: t,
            wire: w,
            center: from,
            choices,
            blockers,
        })
    }
}
