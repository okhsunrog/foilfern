//! Joint pathfinder for a pair that couldn't use an analytic trunk.
//! Each move advances both tracks. Orthogonal layer changes spread the
//! lanes at the vias, change layer and return to the requested pitch.

use super::{
    Candidate, P, PairPreference, PositiveLength, Router, Run, Wire, distance, merge_collinear,
};
use crate::geometry::{point_segment_distance, segment_segment_distance};
use motion::{Move, Pose};
use ports::Port;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, HashMap},
};

mod launch;
mod motion;
mod ports;
mod search;
pub(super) use search::search;

const MAX_NODES: usize = 24_000;
pub(super) const BOARD_BUDGET: usize = 120_000;
const LIMIT: i64 = i64::MAX / 2048;

struct Context<'a, 'p> {
    router: &'a Router<'p>,
    wires: [Wire; 2],
    width: PositiveLength,
    layers: Vec<usize>,
    half: i64,
    diagonal: i64,
    step: i64,
    clearance: i64,
    via_offset: i64,
    via_run: i64,
    cross_run: i64,
    cross_offset: i64,
    allow_vias: bool,
    bend: i64,
    via_cost: i64,
}

impl<'a, 'p> Context<'a, 'p> {
    fn new(router: &'a Router<'p>, wires: [Wire; 2], pair: PairPreference) -> Option<Self> {
        let rules = &router.problem.rules;
        let width = router.width_of(wires[0].net);
        let clearance = pair
            .nets
            .map(|id| rules.clearance_of(&id).to_nm())
            .into_iter()
            .max()?;
        if pair.gap.to_nm() < clearance || width != router.width_of(wires[1].net) {
            return None;
        }
        if wires.iter().flat_map(|w| [w.a, w.b]).any(|i| {
            let p = P::from(router.problem.terminals[i].position);
            p.x.unsigned_abs() > LIMIT as u64 || p.y.unsigned_abs() > LIMIT as u64
        }) {
            return None;
        }
        let d = width.to_nm().checked_add(pair.gap.to_nm())?;
        let half = d / 2 + d % 2;
        let min = rules
            .via_diameter
            .to_nm()
            .checked_add(
                rules
                    .guarded(foilfern_core::types::Length::new(clearance))
                    .to_nm(),
            )?
            .max(
                rules
                    .via_drill
                    .to_nm()
                    .checked_add(rules.drill_clearance.to_nm())?,
            );
        let grid = router.grid.pitch;
        if d > LIMIT || min > LIMIT || grid > LIMIT {
            return None;
        }
        // Outward rounding keeps diagonal centerline separation >= d.
        let diagonal = ((2 * (d as u128).pow(2) - 1).isqrt() + 1).div_ceil(4) as i64;
        let step = ((half + grid - 1) / grid) * grid;
        let via_offset = half.max(min / 2 + min % 2);
        let via_run = ((via_offset - half + width.to_nm() + step - 1) / step) * step;
        // Each staggered via also clears the opposite straight rail.
        // Leave one track width between a flare and the nearest bend.
        let margin = rules
            .guarded(foilfern_core::types::Length::new(clearance))
            .to_nm();
        let cross_offset = via_offset.max(
            router.rules.via_radius.ceil() as i64 + (width.to_nm() + 1) / 2 + margin - half + 1,
        );
        let span = cross_offset * 2 - half + width.to_nm() * 2;
        let cross_run = ((span + step - 1) / step) * step;
        let layers = (0..router.routing.len())
            .filter(|&layer| wires.iter().all(|w| router.layer_allowed(w.net, layer)))
            .collect::<Vec<_>>();
        let allow_vias = layers.len() > 1 && pair.nets.iter().all(|id| !rules.no_vias.contains(id));
        if layers.is_empty() {
            return None;
        }
        Some(Self {
            router,
            wires,
            width,
            layers,
            half,
            diagonal,
            step,
            clearance,
            via_offset,
            via_run,
            cross_run,
            cross_offset,
            allow_vias,
            bend: rules
                .bend_cost
                .map_or(step, |value| value.to_nm())
                .min(LIMIT),
            via_cost: rules.via_cost.to_nm().min(LIMIT),
        })
    }

    fn trace_clear(&self, lane: usize, layer: usize, p: &[P]) -> bool {
        p.windows(2).all(|s| {
            self.router
                .items
                .check_segment(
                    (s[0], s[1]),
                    self.router.routing[layer],
                    self.wires[lane].net,
                    self.width.to_nm() as f64 / 2.,
                    None,
                    &mut |_| false,
                )
                .is_ok()
        })
    }

    fn lanes_clear(&self, layer: usize, a: &[P], b: &[P]) -> bool {
        self.trace_clear(0, layer, a)
            && self.trace_clear(1, layer, b)
            && a.windows(2).all(|x| {
                b.windows(2).all(|y| {
                    segment_segment_distance(x[0], x[1], y[0], y[1])
                        >= (self.width.to_nm() + self.clearance) as f64
                })
            })
    }

    fn allows(&self, a: Pose, b: Pose, m: &Move) -> bool {
        if !m.change {
            return self.lanes_clear(a.layer, m.path(0), m.path(1));
        }
        let keep =
            self.router.rules.via_radius + self.width.to_nm() as f64 / 2. + self.clearance as f64;
        for i in [0, 1] {
            let via = m.exit(i)[0];
            if self
                .router
                .items
                .check_via(via, self.wires[i].net, None, &mut |_| false)
                .is_err()
                || m.path(1 - i)
                    .windows(2)
                    .any(|s| point_segment_distance(via, s[0], s[1]) < keep)
            {
                return false;
            }
        }
        self.lanes_clear(a.layer, m.entry(0), m.entry(1))
            && self.lanes_clear(b.layer, m.exit(0), m.exit(1))
    }

    fn cost(&self, layer: usize, length: i64) -> i64 {
        let id = self.router.problem.copper_layers[self.router.routing[layer]];
        let weight = self
            .router
            .problem
            .rules
            .layer_cost_percent
            .get(&id)
            .copied()
            .unwrap_or(100);
        length.saturating_mul(i64::from(weight)) / 100
    }

    fn choice(
        &self,
        poses: &[Pose],
        start: &Port,
        end: &Port,
        reverse_n: bool,
    ) -> Option<Candidate> {
        let mut runs = [0, 1].map(|i| {
            let mut lane = Vec::new();
            if let Some((layer, leads)) = &start.surface {
                lane.push(Run {
                    points: leads[i].clone(),
                    layer: *layer,
                    width: self.width,
                });
            }
            lane.push(Run {
                points: start.lanes[i].clone(),
                layer: poses[0].layer,
                width: self.width,
            });
            lane
        });
        let mut trunk = 0i64;
        let mut crossovers = Vec::new();
        if start.surface.is_some() {
            crossovers.push(false);
        }
        for w in poses.windows(2) {
            let crossed = w[0].hand != w[1].hand;
            let m = if crossed {
                self.crossover(w[0], w[1])?
            } else {
                Move::new(self, w[0], w[1])
            };
            if m.change {
                crossovers.push(crossed);
                let straight = if crossed {
                    self.cross_run
                        - (self.cross_offset + self.width.to_nm())
                        - (self.cross_offset - self.half)
                } else {
                    self.via_run - (self.via_offset - self.half)
                };
                trunk = trunk.saturating_add(2 * straight);
            } else {
                let [a, b] = m.lengths();
                trunk = trunk.saturating_add(a.min(b));
            }
            for (i, lane) in runs.iter_mut().enumerate() {
                if m.change {
                    lane.last_mut()?.points.extend_from_slice(&m.entry(i)[1..]);
                    lane.push(Run {
                        points: m.exit(i).to_vec(),
                        layer: w[1].layer,
                        width: self.width,
                    });
                } else {
                    lane.last_mut()?.points.extend_from_slice(&m.path(i)[1..]);
                }
            }
        }
        for (i, lane) in runs.iter_mut().enumerate() {
            lane.last_mut()?
                .points
                .extend_from_slice(&end.lanes[i][1..]);
            if let Some((layer, leads)) = &end.surface {
                lane.push(Run {
                    points: leads[i].clone(),
                    layer: *layer,
                    width: self.width,
                });
            }
            for r in lane.iter_mut() {
                r.points.dedup();
                merge_collinear(&mut r.points);
                if r.points.len() < 2 {
                    return None;
                }
            }
        }
        if end.surface.is_some() {
            crossovers.push(false);
        }
        if reverse_n {
            runs[1].reverse();
            for run in &mut runs[1] {
                run.points.reverse();
            }
        }
        let lengths = runs.each_ref().map(|lane| {
            lane.iter()
                .flat_map(|r| r.points.windows(2))
                .map(|p| distance(p[0], p[1]))
                .fold(0i64, i64::saturating_add)
        });
        if trunk <= 0
            || trunk < lengths[0].min(lengths[1]) / 3
            || trunk > lengths[0].min(lengths[1])
        {
            return None;
        }
        let cost = self.router.reference_loss(self.wires, &runs)
            + i128::from(lengths[0].max(lengths[1]))
            + 4 * i128::from(lengths[0].abs_diff(lengths[1]))
            + i128::from(self.via_cost) * (runs[0].len() - 1) as i128;
        let c = Candidate {
            crossovers,
            runs,
            reverse_n,
            lengths,
            trunk,
            score: cost,
        };
        self.complete(&c).then_some(c)
    }

    /// Check both full lanes against each other, not only consecutive
    /// moves. No geometry enters the live search during this check.
    fn complete(&self, candidate: &Candidate) -> bool {
        let mut items = self.router.items.clone();
        let vias = candidate.vias();
        let drill = self.router.rules.drill_clearance + 2. * self.router.rules.via_drill_radius;
        for (i, lane) in candidate.runs.iter().enumerate() {
            let net = self.wires[i].net;
            for (j, &v) in vias[i].iter().enumerate() {
                if items.check_via(v, net, None, &mut |_| false).is_err()
                    || vias[i][..j]
                        .iter()
                        .any(|&a| point_segment_distance(a, v, v) < drill)
                {
                    return false;
                }
            }
            for run in lane {
                for w in run.points.windows(2) {
                    if items
                        .check_segment(
                            (w[0], w[1]),
                            self.router.routing[run.layer],
                            net,
                            self.width.to_nm() as f64 / 2.,
                            None,
                            &mut |_| false,
                        )
                        .is_err()
                    {
                        return false;
                    }
                }
            }
            if i == 0 {
                for item in self.router.route_items(usize::MAX, net, lane, &vias[i]) {
                    items.insert(item);
                }
            }
        }
        true
    }
}
