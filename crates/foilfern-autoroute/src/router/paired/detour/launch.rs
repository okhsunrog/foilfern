//! Via pairs at the pad launches. A long surface run may otherwise use
//! the only space for adjacent pads before it can even change layer.

use super::{Context, P, Port, Pose, distance, merge_collinear, point_segment_distance};
use crate::LayerScope;
use std::collections::BTreeMap;

const LANES: [usize; 2] = [0, 1];

impl Context<'_, '_> {
    /// Check short leads from the two fixed pads, including drill and
    /// annular clearance to the other lane. A via may be close to one pad
    /// and further from the other when escaping a staggered row.
    fn launch(&self, ids: [usize; 2], face: usize, pose: Pose) -> Option<Port> {
        let holes = LANES.map(|i| {
            let side = if i == 0 { -pose.hand } else { pose.hand };
            pose.point(-self.via_run, side * self.via_offset)
        });
        let mut leads = [vec![], vec![]];
        let pad = |i: usize| P::from(self.router.problem.terminals[ids[i]].position);
        for i in LANES {
            let from = pad(i);
            let at = holes[i];
            let net = self.wires[i].net;
            if from == at
                || distance(from, at) > 3_000_000
                || self
                    .router
                    .items
                    .check_via(at, net, None, &mut |_| false)
                    .is_err()
            {
                return None;
            }
            let elbow = self
                .router
                .local_via_lead(from, at, face, net, self.width.to_nm() / 2)?;
            leads[i].push(from);
            leads[i].extend(elbow);
            leads[i].push(at);
        }
        let keep =
            self.router.rules.via_radius + self.width.to_nm() as f64 / 2.0 + self.clearance as f64;
        if !self.lanes_clear(face, &leads[0], &leads[1])
            || LANES.iter().any(|&i| {
                leads[1 - i]
                    .windows(2)
                    .any(|w| point_segment_distance(holes[i], w[0], w[1]) < keep)
            })
        {
            return None;
        }
        let flare = self.via_offset - self.half;
        let lanes = LANES.map(|i| {
            let side = if i == 0 { -pose.hand } else { pose.hand };
            let mut line = vec![
                holes[i],
                pose.point(-self.via_run + flare, side * self.half),
                pose.centers(self)[i],
            ];
            line.dedup();
            merge_collinear(&mut line);
            line
        });
        if !self.lanes_clear(pose.layer, &lanes[0], &lanes[1]) {
            return None;
        }
        let lengths = LANES.map(|i| {
            [&leads[i], &lanes[i]]
                .iter()
                .flat_map(|l| l.windows(2))
                .map(|w| distance(w[0], w[1]))
                .sum()
        });
        Some(Port {
            lanes,
            lengths,
            surface: Some((face, leads)),
        })
    }

    /// Retain the best two checked leads for each layer, direction and
    /// lane order. Keep direct ports intact. The global search pays for
    /// endpoint vias, and validates both complete paths on reconstruction.
    pub(super) fn add_via_ports(
        &self,
        ids: [usize; 2],
        destination: bool,
        ports: &mut BTreeMap<Pose, Port>,
    ) {
        if !self.allow_vias {
            return;
        }
        let terminals = &self.router.problem.terminals;
        let axis = |i: usize| P::from(terminals[i].position);
        let midpoint =
            |[a, b]: [usize; 2]| P::new((axis(a).x + axis(b).x) / 2, (axis(a).y + axis(b).y) / 2);
        let start = midpoint(ids);
        let end = midpoint(LANES.map(|i| {
            if self.wires[i].a == ids[i] {
                self.wires[i].b
            } else {
                self.wires[i].a
            }
        }));
        let step = self.step;
        if distance(start, end) < 8 * self.via_run {
            return;
        }
        let snap = |v: i64| (v + step / 2).div_euclid(step) * step;
        for &face in &self.layers {
            let layer = self.router.problem.copper_layers[self.router.routing[face]];
            if !ids.iter().all(
                |&i| matches!(&terminals[i].layers,LayerScope::Only(ls) if ls.as_slice()==[layer]),
            ) {
                continue;
            }
            for heading in [0, 2, 4, 6] {
                for hand in [-1, 1] {
                    let root = Pose {
                        p: P::new(snap(start.x), snap(start.y)),
                        heading,
                        hand,
                        layer: face,
                    };
                    let forward = root.point(step, 0);
                    if distance(forward, end) >= distance(root.p, end) {
                        continue;
                    }
                    for &target in self.layers.iter().filter(|&&l| l != face) {
                        let mut options = Vec::new();
                        for k in 1..=12 {
                            if k * step > 3_000_000 {
                                break;
                            }
                            for shift in [0, -1, 1, -2, 2, -3, 3, -4, 4] {
                                let mut pose = Pose {
                                    p: root.point(k * step + self.via_run, shift * step),
                                    layer: target,
                                    ..root
                                };
                                let Some(mut port) = self.launch(ids, face, pose) else {
                                    continue;
                                };
                                let extra = self
                                    .port_price(pose, &port)
                                    .saturating_add(distance(pose.p, end))
                                    .saturating_add(
                                        port.lengths[0].abs_diff(port.lengths[1]) as i64
                                    );
                                if destination {
                                    pose = pose.reversed();
                                    for lane in &mut port.lanes {
                                        lane.reverse();
                                    }
                                    if let Some((_, leads)) = &mut port.surface {
                                        for lead in leads {
                                            lead.reverse();
                                        }
                                    }
                                }
                                options.push((extra, pose, port));
                            }
                        }
                        options.sort_by_key(|(score, pose, _)| (*score, *pose));
                        for (_, pose, port) in options.into_iter().take(2) {
                            ports.entry(pose).or_insert(port);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn port_price(&self, pose: Pose, port: &Port) -> i64 {
        let Some((layer, leads)) = &port.surface else {
            return self.cost(pose.layer, port.lengths[0].max(port.lengths[1]));
        };
        let mut price = 0;
        for i in LANES {
            let lane = &port.lanes[i];
            let lead = &leads[i];
            let length = |p: &[P]| p.windows(2).map(|w| distance(w[0], w[1])).sum();
            let at = if lead.last() == lane.first() {
                lead[lead.len() - 1]
            } else {
                lead[0]
            };
            let mut cost = self
                .cost(*layer, length(lead))
                .saturating_add(self.cost(pose.layer, length(lane)));
            if let Some(reference) = self.router.reference_cost(self.wires[i].net) {
                cost = cost
                    .saturating_add(reference.trace_nm(*layer, lead))
                    .saturating_add(reference.trace_nm(pose.layer, lane))
                    .saturating_add(reference.transition_nm(*layer, pose.layer, at));
            }
            price = price.max(cost);
        }
        price.saturating_add(self.via_cost)
    }
}
