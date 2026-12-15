//! Separating-axis tests for launches from a row of 45° lands.
//! No upstream counterpart. The pad pitch in footprint coordinates is
//! more precise than subtracting two separately rotated board points.
//! A launch must stay on its own side of the pin centerline. This proof
//! cannot be used for vias, holes, unrelated copper or another layer.

use super::{Core, Item, Items, P};
use crate::{RoutingProblem, TerminalId};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub(super) struct Lane {
    obstacle: usize,
    layers: u64,
    normal: (i128, i128),
    first: i128,
    second: i128,
    pitch: f64,
    half_span: f64,
    margin: f64,
}

pub(super) type Lanes = BTreeMap<(u32, u32), Vec<Lane>>;

impl Lane {
    fn project(&self, point: P) -> i128 {
        i128::from(point.x) * self.normal.0 + i128::from(point.y) * self.normal.1
    }

    fn accepts(&self, index: usize, item: &Item, a: P, b: P, required: f64) -> bool {
        if self.layers & item.layers == 0 || self.project(a).max(self.project(b)) > self.first {
            return false;
        }
        let separation = if index == self.obstacle {
            self.pitch - self.half_span
        } else if item.route.is_some()
            && let Core::Segment(c, d) = item.core
        {
            // Generated copper already includes its own half width in
            // 'required'. Both ends must stay beyond the opposite axis.
            if self.project(c).min(self.project(d)) < self.second {
                return false;
            }
            self.pitch
        } else {
            return false;
        };
        separation >= required - self.margin
    }
}

impl Items {
    pub(crate) fn register_diagonals(&mut self, problem: &RoutingProblem, start: usize) {
        for pair in &problem.diagonal_pairs {
            let [TerminalId(i), TerminalId(j)] = pair.pads;
            let (Some(a), Some(b)) = (problem.terminals.get(i), problem.terminals.get(j)) else {
                continue;
            };
            let left = &self.items[start + i];
            let right = &self.items[start + j];
            if left.net == right.net
                || left.layers != right.layers
                || left.layers.count_ones() != 1
                || !pair
                    .pads
                    .iter()
                    .all(|id| problem.pad_terminals.contains(id))
            {
                continue;
            }
            let delta = b.position - a.position;
            let dx = i128::from(delta.x.to_nm());
            let dy = i128::from(delta.y.to_nm());
            // Each transformed center is rounded once per Cartesian
            // coordinate. Reject metadata unrelated to the board geometry.
            if dx == 0 || dy == 0 || dx.abs().abs_diff(dy.abs()) > 2 {
                continue;
            }
            let pitch = pair.pitch.to_nm() as f64;
            let board_pitch = (dx.abs() + dy.abs()) as f64 * std::f64::consts::FRAC_1_SQRT_2;
            let projection_rounding = std::f64::consts::SQRT_2;
            let fit = if pair.fitted { 1.0 } else { 0.0 };
            if pitch <= 0.0 || (pitch - board_pitch).abs() > projection_rounding + fit {
                continue;
            }
            for (p, q, from, to, obstacle, span, sense) in [
                (
                    a.position,
                    b.position,
                    left,
                    right,
                    start + j,
                    pair.spans[1],
                    1i128,
                ),
                (
                    b.position,
                    a.position,
                    right,
                    left,
                    start + i,
                    pair.spans[0],
                    -1,
                ),
            ] {
                let mut lane = Lane {
                    obstacle,
                    layers: to.layers,
                    normal: (sense * dx.signum(), sense * dy.signum()),
                    first: 0,
                    second: 0,
                    pitch,
                    half_span: span.to_nm() as f64 * 0.5,
                    margin: problem.rules.copper_margin.to_nm() as f64,
                };
                lane.first = lane.project(p.into());
                lane.second = lane.project(q.into());
                // Only accept an actual pad outline enclosed by the stated
                // support planes, including vertex rounding to nanometers.
                let Core::Polygon(ref points) = to.core else {
                    continue;
                };
                if points.is_empty()
                    || points.iter().any(|&v| {
                        lane.project(v).abs_diff(lane.second) as f64
                            > lane.half_span * std::f64::consts::SQRT_2 + 1.
                    })
                {
                    continue;
                }
                self.diagonal
                    .entry((from.net, to.net))
                    .or_default()
                    .push(lane);
            }
        }
    }

    pub(super) fn diagonal_clear(&self, index: usize, net: u32, a: P, b: P, required: f64) -> bool {
        let item = &self.items[index];
        self.diagonal.get(&(net, item.net)).is_some_and(|lanes| {
            lanes
                .iter()
                .any(|lane| lane.accepts(index, item, a, b, required))
        })
    }
}
