//! Joint launches and octilinear trunks for explicit pairs.
//! No upstream counterpart. The lanes share their turns and are checked
//! as one proposal before either is committed to the board.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use foilfern_core::types::PositiveLength;

use super::{Ep, LayerScope, P, PadStub, Router, Run, Wire, merge_collinear};
use crate::geometry::segment_segment_distance;
use crate::{PairPreference, PairedRoute, TerminalId};

mod detour;
mod transition;

/// A frame where travel is toward +X and the second lane lies above
/// the first. Only swap and negate coordinates, preserving whole nm.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Frame {
    swap: bool,
    along: i64,
    across: i64,
}

impl Frame {
    fn map(self, p: P) -> P {
        let (u, v) = if self.swap { (p.y, p.x) } else { (p.x, p.y) };
        P::new(u * self.along, v * self.across)
    }

    fn unmap(self, p: P) -> P {
        let (u, v) = (p.x * self.along, p.y * self.across);
        if self.swap {
            P::new(v, u)
        } else {
            P::new(u, v)
        }
    }
}

struct Layout {
    frame: Frame,
    reversed: bool,
    start: [P; 2],
    end: [P; 2],
    span: i64,
    pitch: i64,
    advance: i64,
}

impl Layout {
    fn new([a, b, u, v]: [P; 4], width: PositiveLength, gap: PositiveLength) -> Option<Self> {
        // Bound additions, subtractions and interpolation even for synthetic
        // requests outside the coordinate range of a physical board.
        let safe = i64::MAX / 128;
        let pitch = width.to_nm().checked_add(gap.to_nm())?;
        if pitch > safe
            || [a, b, u, v]
                .iter()
                .any(|p| p.x.unsigned_abs() > safe as u64 || p.y.unsigned_abs() > safe as u64)
        {
            return None;
        }
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let swap = dx.abs() < dy.abs();
        let along = if swap { dy.signum() } else { dx.signum() };
        let mut frame = Frame {
            swap,
            along,
            across: 1,
        };
        let reversed = frame.map(u).x > frame.map(v).x;
        let (u, v) = if reversed { (v, u) } else { (u, v) };
        frame.across = (frame.map(u).y - frame.map(a).y + frame.map(v).y - frame.map(b).y).signum();
        if frame.across == 0 || along == 0 {
            return None;
        }
        let [a, b, u, v] = [a, b, u, v].map(|p| frame.map(p));
        let span = b.x.min(v.x) - a.x.max(u.x);
        if span < 2 * pitch {
            return None;
        }
        // Offset parallel 45-degree lines by at least the requested pitch.
        // Advancing the inside corner by ceil((sqrt(2)-1)*pitch) keeps
        // perpendicular separation through the diagonal as well.
        let squared = 2 * (pitch as u128).pow(2);
        let advance = (squared - 1).isqrt() as i64 + 1 - pitch;
        Some(Self {
            frame,
            reversed,
            start: [a, u],
            end: [b, v],
            span,
            pitch,
            advance,
        })
    }

    fn offsets(&self) -> [(i64, i64); 14] {
        let [a, u] = self.start;
        let [b, v] = self.end;
        let d = self.pitch;
        let from = (a.y + u.y - d) / 2;
        let to = (b.y + v.y - d) / 2;
        let mid = (from + to) / 2;
        [
            (from, to),
            (mid, mid),
            (from, from),
            (to, to),
            (a.y, b.y),
            (u.y - d, v.y - d),
            (a.y, a.y),
            (u.y - d, u.y - d),
            (b.y, b.y),
            (v.y - d, v.y - d),
            (from - d, to - d),
            (from + d, to + d),
            (mid - d, mid - d),
            (mid + d, mid + d),
        ]
    }

    /// A wide connector can require straight leads past its exposed
    /// lands. For a widely spaced launch, also sample the half-spacing
    /// and adjacent pitches instead of stopping after three pitches.
    fn advances(&self, ends: [P; 2]) -> Vec<i64> {
        let d = self.pitch;
        let half = (ends[0].y - ends[1].y).abs() / 2;
        let mut advances = vec![0, d, 2 * d, 3 * d];
        if half > 3 * d {
            advances.extend([half, half + d, half + 2 * d]);
        }
        advances
    }

    /// Check midpoint and pad-aligned entries first. Wide launches also
    /// allow a few off-center lanes around blocked center lines.
    fn visit(&self, stop: &dyn Fn() -> bool, mut candidate: impl FnMut([Vec<P>; 2], i64)) {
        let d = self.pitch;
        let mut offsets = BTreeSet::new();
        let starts = self.advances(self.start);
        let ends = self.advances(self.end);
        let wide = starts.len() > 4 || ends.len() > 4;
        let usual = self.offsets();
        let (from, to) = usual[0];
        let mid = (from + to) / 2;
        let extra = [2 * d, -2 * d, 3 * d, -3 * d]
            .into_iter()
            .filter(|_| wide)
            .flat_map(|k| [(from + k, to + k), (mid + k, mid + k)]);
        for (from, to) in usual.into_iter().chain(extra) {
            if !offsets.insert((from, to)) {
                continue;
            }
            if stop() {
                return;
            }
            for &lead in &starts {
                for &tail in &ends {
                    let positions: &[i64] = if from == to { &[5] } else { &[5, 1, 9] };
                    for &position in positions {
                        if let Some((lanes, trunk)) = self.paths(from, to, lead, tail, position) {
                            self.trim(&lanes, trunk, lead, tail, &mut candidate);
                            candidate(lanes, trunk);
                        }
                    }
                }
            }
        }
    }

    /// Fit at most one shallow trapezoid on a straight escape of the
    /// short lane. Replacing two axial lengths h by two 45 degree
    /// diagonals adds 2*(floor(sqrt(2)*h)-h) nm. Pick h by inverting
    /// that expression, with a possible 1 nm residual for odd skew.
    fn trim(
        &self,
        lanes: &[Vec<P>; 2],
        trunk: i64,
        lead: i64,
        tail: i64,
        test: &mut impl FnMut([Vec<P>; 2], i64),
    ) {
        // Leave at least one pitch of uninterrupted straight copper
        // before, between and after the two diagonal legs.
        if lead.max(tail) < self.pitch * 5 {
            return;
        }
        let lengths = lanes
            .each_ref()
            .map(|lane| lane.windows(2).map(|w| distance(w[0], w[1])).sum::<i64>());
        let half = u128::from(lengths[0].abs_diff(lengths[1]) / 2);
        if half == 0 {
            return;
        }
        let h = half + (2 * half * half - 1).isqrt() + 1;
        let d = self.pitch;
        if h < d as u128 || h > lead.max(tail) as u128 / 2 {
            return;
        }
        let h = h as i64;
        let i = usize::from(lengths[1] < lengths[0]);
        for (finish, available) in [(false, lead), (true, tail)] {
            if available < 2 * h + 3 * d {
                continue;
            }
            let flip = finish ^ (i == 1 && self.reversed);
            let line = &lanes[i];
            let origin = self
                .frame
                .map(if flip { line[line.len() - 1] } else { line[0] });
            let advance = if finish { -1 } else { 1 };
            let u = origin.x + advance * ((available - 2 * h - d) / 2);
            for side in [-1, 1] {
                let offset = origin.y + side * h;
                let mut bend = [
                    P::new(u, origin.y),
                    P::new(u + advance * h, offset),
                    P::new(u + advance * (h + d), offset),
                    P::new(u + advance * (2 * h + d), origin.y),
                ]
                .map(|p| self.frame.unmap(p));
                if flip {
                    bend.reverse();
                }
                let mut trial = lanes.clone();
                let index = if flip { line.len() - 1 } else { 1 };
                trial[i].splice(index..index, bend);
                test(trial, trunk);
            }
        }
    }

    /// The launch extends straight from each pad before its diagonal.
    /// The two parallel sections can shift sideways once in the trunk.
    fn paths(
        &self,
        from: i64,
        to: i64,
        lead: i64,
        tail: i64,
        position: i64,
    ) -> Option<([Vec<P>; 2], i64)> {
        let fan = |p: P, step: i64, y: i64, dir: i64| {
            let elbow = P::new(p.x + step, p.y);
            [p, elbow, P::new(elbow.x + dir * (p.y - y).abs(), y)]
        };
        let d = self.pitch;
        let start = [
            fan(self.start[0], lead, from, 1),
            fan(self.start[1], lead, from + d, 1),
        ];
        let end = [
            fan(self.end[0], -tail, to, -1),
            fan(self.end[1], -tail, to + d, -1),
        ];
        let lo = start[0][2].x.max(start[1][2].x);
        let hi = end[0][2].x.min(end[1][2].x);
        let shift = (to - from).abs();
        let free = hi - lo - shift - if shift > 0 { self.advance } else { 0 };
        if free < 0 {
            return None;
        }
        let trunk = hi - lo - shift + distance(P::new(0, 0), P::new(shift, shift));
        // A pair of mostly independent breakouts is a poor substitute
        // for ordinary routing. Require a useful parallel trunk.
        if trunk < self.span / 3 {
            return None;
        }
        let mut lanes = [0usize, 1].map(|i| {
            let mut points = Vec::with_capacity(8);
            points.extend(start[i]);
            if shift > 0 {
                let offset = if (i == 0) == (to > from) {
                    self.advance
                } else {
                    0
                };
                let x = lo + offset + position * free / 10;
                points.push(P::new(x, from + i as i64 * d));
                points.push(P::new(x + shift, to + i as i64 * d));
            }
            points.extend(end[i].into_iter().rev());
            points.dedup();
            merge_collinear(&mut points);
            for p in &mut points {
                *p = self.frame.unmap(*p);
            }
            points
        });
        if lanes.iter().any(|line| line.len() < 2) {
            return None;
        }
        if self.reversed {
            lanes[1].reverse();
        }
        Some((lanes, trunk))
    }
}

fn distance(a: P, b: P) -> i64 {
    (b.to_point() - a.to_point()).length().to_nm()
}

fn separate(lanes: &[Vec<P>; 2], minimum: i64) -> bool {
    lanes[0].windows(2).all(|a| {
        lanes[1]
            .windows(2)
            .all(|b| segment_segment_distance(a[0], a[1], b[0], b[1]) >= minimum as f64)
    })
}

struct Candidate {
    crossovers: Vec<bool>,
    runs: [Vec<Run>; 2],
    /// The second route may have been requested in the reverse direction.
    reverse_n: bool,
    lengths: [i64; 2],
    trunk: i64,
    score: i128,
}

impl Candidate {
    fn vias(&self) -> [Vec<P>; 2] {
        self.runs.each_ref().map(|lane| {
            lane.windows(2)
                .map(|w| *w[0].points.last().expect("routed run has endpoints"))
                .collect()
        })
    }

    fn changes(&self, router: &Router<'_>, vias: &[Vec<P>; 2]) -> Vec<crate::PairTransition> {
        self.runs[0]
            .windows(2)
            .enumerate()
            .map(|(i, steps)| {
                let j = if self.reverse_n {
                    vias[1].len() - 1 - i
                } else {
                    i
                };
                crate::PairTransition {
                    crossover: self.crossovers.get(i).copied().unwrap_or_default(),
                    layers: std::array::from_fn(|k| {
                        router.problem.copper_layers[router.routing[steps[k].layer]]
                    }),
                    centers: [vias[0][i].to_point(), vias[1][j].to_point()],
                }
            })
            .collect()
    }
}

impl Router<'_> {
    pub(super) fn paired(&self, net: u32) -> bool {
        self.pairs
            .iter()
            .any(|pair| pair.nets.contains(&self.nets[net as usize]))
    }

    fn reference_loss(&self, wires: [Wire; 2], runs: &[Vec<Run>; 2]) -> i128 {
        let mut loss = 0i128;
        for (wire, lane) in wires.iter().zip(runs) {
            let Some(cost) = self.reference_cost(wire.net) else {
                continue;
            };
            for r in lane {
                loss += i128::from(cost.trace_nm(r.layer, &r.points));
            }
            for w in lane.windows(2) {
                if let Some(end) = w[0].points.last() {
                    loss += i128::from(cost.transition_nm(w[0].layer, w[1].layer, *end));
                }
            }
        }
        loss
    }

    fn reference_pair_score(&self, wires: [Wire; 2], c: &Candidate) -> i128 {
        self.reference_loss(wires, &c.runs)
            + i128::from(c.lengths[0])
            + i128::from(c.lengths[1])
            + 4 * i128::from(c.lengths[0].abs_diff(c.lengths[1]))
            + 2 * (c.runs[0].len() - 1) as i128 * i128::from(self.problem.rules.via_cost.to_nm())
    }

    /// Only single, complete pad-to-pad spans qualify. A branch of a
    /// larger net must never be reported as a matched electrical path.
    /// On a fresh chain (e.g. connector, ESD package, termination)
    /// select the one long inter-package connection, keeping local
    /// straps as ordinary requests. Ambiguous forks and prewired nets
    /// are left to independent routing.
    fn pair_wire(&self, net: crate::NetId) -> Option<usize> {
        let mut incident = std::collections::BTreeMap::<usize, usize>::new();
        let mut choices = Vec::new();
        for (i, w) in self
            .wires
            .iter()
            .enumerate()
            .filter(|(_, w)| self.nets[w.net as usize] == net)
        {
            if self.is_connected(i)
                || self.net_region(w.net).is_some()
                || self.wire_route[i].is_some()
            {
                return None;
            }
            for t in [w.a, w.b] {
                if !self.problem.pad_terminals.contains(&TerminalId(t)) {
                    return None;
                }
                let degree = incident.entry(t).or_default();
                *degree += 1;
                if *degree > 2 {
                    return None;
                }
            }
            let at = |idx: usize| P::from(self.problem.terminals[idx].position);
            choices.push((distance(at(w.a), at(w.b)), i));
        }
        let total = self
            .problem
            .terminals
            .iter()
            .filter(|t| t.net == net)
            .count();
        if total != incident.len() || total != choices.len() + 1 {
            return None;
        }
        choices.sort_unstable_by(|a, b| b.cmp(a));
        let &(length, index) = choices.first()?;
        if choices
            .get(1)
            .is_some_and(|(next, _)| length < next.saturating_mul(2))
        {
            return None;
        }
        Some(index)
    }

    fn multipoint_pair(&self, wires: [Wire; 2]) -> bool {
        wires.iter().any(|w| {
            self.wires
                .iter()
                .filter(|v| w.net == v.net)
                .nth(1)
                .is_some()
        })
    }

    fn aligned_sections(&self, [p, n]: [Wire; 2]) -> bool {
        let at = |idx: usize| P::from(self.problem.terminals[idx].position);
        let limit = distance(at(p.a), at(p.b)).min(distance(at(n.a), at(n.b))) / 3;
        [[n.a, n.b], [n.b, n.a]]
            .into_iter()
            .any(|[a, b]| distance(at(a), at(p.a)) <= limit && distance(at(b), at(p.b)) <= limit)
    }

    pub(super) fn seed_pairs(
        &mut self,
        critical: bool,
        stop: &dyn Fn() -> bool,
    ) -> ControlFlow<()> {
        if self.problem.region.is_some() {
            return ControlFlow::Continue(());
        }
        let mut jobs = Vec::new();
        let mut bank = Vec::new();
        for &pair in &self.problem.pair_preferences {
            if stop() {
                return ControlFlow::Break(());
            }
            let [p, n] = pair.nets;
            let (Some(i), Some(j)) = (self.pair_wire(p), self.pair_wire(n)) else {
                continue;
            };
            let wires = [self.wires[i], self.wires[j]];
            if i == j
                || (self.multipoint_pair(wires) && !self.aligned_sections(wires))
                || wires
                    .iter()
                    .any(|wire| self.is_critical(wire.net) != critical)
            {
                continue;
            }
            let transition = transition::Span::new(self, wires, pair).map(|span| {
                bank.push(span);
                bank.len() - 1
            });
            jobs.push((pair, [i, j], transition));
        }
        let mut pending = Vec::new();
        for (pair, keys, transition) in jobs {
            if stop() {
                return ControlFlow::Break(());
            }
            if keys.iter().any(|&i| self.wire_route[i].is_some()) {
                continue;
            }
            let wires = keys.map(|i| self.wires[i]);
            let chosen = match transition {
                Some(index) => bank[index].search(self, wires, &bank, stop),
                None => self.coupled(wires, pair, stop),
            };
            if stop() {
                return ControlFlow::Break(());
            }
            if let Some(chosen) = chosen {
                // A clear direct trunk can span a notch in the ground pour.
                // Give the joint pathfinder the same loss function and retain
                // the direct solution until it finds a better alternative.
                if self.problem.rules.pair_detours
                    && self.reference_loss(wires, &chosen.runs) > 0
                    && let Some(alternative) = self.search_pair(wires, pair, stop)
                    && self.reference_pair_score(wires, &alternative)
                        < self.reference_pair_score(wires, &chosen)
                {
                    if stop() {
                        return ControlFlow::Break(());
                    }
                    self.commit_pair(pair, keys, alternative, true);
                    self.stats.pair_detours += 1;
                } else {
                    if stop() {
                        return ControlFlow::Break(());
                    }
                    self.commit_pair(pair, keys, chosen, false);
                }
            } else if self.problem.rules.pair_detours {
                pending.push((pair, keys));
            }
        }
        // Keep simple shared runs and coordinated via rows ahead of the
        // more expensive joint search. The expansion cap is board-wide.
        for (pair, keys) in pending {
            if self.stats.pair_expansions >= detour::BOARD_BUDGET {
                break;
            }
            if stop() {
                return ControlFlow::Break(());
            }
            if keys.iter().any(|&i| self.wire_route[i].is_some()) {
                continue;
            }
            let wires = keys.map(|i| self.wires[i]);
            let chosen = self.search_pair(wires, pair, stop);
            if stop() {
                return ControlFlow::Break(());
            }
            if let Some(chosen) = chosen {
                self.commit_pair(pair, keys, chosen, true);
                self.stats.pair_detours += 1;
            }
        }
        ControlFlow::Continue(())
    }

    fn search_pair(
        &mut self,
        wires: [Wire; 2],
        pair: PairPreference,
        stop: &dyn Fn() -> bool,
    ) -> Option<Candidate> {
        let mut budget = detour::BOARD_BUDGET.saturating_sub(self.stats.pair_expansions);
        if budget == 0 {
            return None;
        }
        let before = budget;
        let choice = detour::search(self, wires, pair, &mut budget, stop);
        self.stats.pair_searches += 1;
        self.stats.pair_expansions += before - budget;
        choice
    }

    fn commit_pair(
        &mut self,
        pair: PairPreference,
        keys: [usize; 2],
        chosen: Candidate,
        detour: bool,
    ) {
        let layer = self.problem.copper_layers[self.routing[chosen.runs[0][0].layer]];
        let vias = chosen.vias();
        let transitions = chosen.changes(self, &vias);
        for (k, (runs, holes)) in keys.into_iter().zip(chosen.runs.into_iter().zip(vias)) {
            let w = self.wires[k];
            self.commit(
                k,
                runs,
                holes,
                Ep::Terminal(w.a, PadStub::default()),
                Ep::Terminal(w.b, PadStub::default()),
            );
            self.rip_count[k] = self.problem.rules.max_rip_ups;
        }
        let wires = keys.map(|i| self.wires[i]);
        self.pairs.push(PairedRoute {
            requests: wires.map(|w| w.request),
            section_ends: self
                .multipoint_pair(wires)
                .then(|| wires.map(|w| [w.a, w.b].map(|i| self.problem.terminals[i].position))),
            detour,
            nets: pair.nets,
            layer,
            lengths_nm: chosen.lengths,
            trunk_nm: chosen.trunk,
            via_centers: match transitions.as_slice() {
                [change] => Some(change.centers),
                _ => None,
            },
            transitions,
        });
    }

    fn coupled(
        &self,
        wires: [Wire; 2],
        pair: PairPreference,
        stop: &dyn Fn() -> bool,
    ) -> Option<Candidate> {
        let [p, n] = wires;
        let width = self.width_of(p.net);
        let clear = pair.nets.map(|id| self.problem.rules.clearance_of(&id));
        let clearance = clear[0].max(clear[1]).to_nm();
        if width != self.width_of(n.net) || pair.gap.to_nm() < clearance {
            return None;
        }
        let indices = [p.a, p.b, n.a, n.b];
        let terminals = &self.problem.terminals;
        let layout = Layout::new(
            indices.map(|i| terminals[i].position.into()),
            width,
            pair.gap,
        )?;
        let layers:Vec<_>=self.routing.iter().copied().enumerate()
            .filter_map(|(layer,cu)|{
                let physical=self.problem.copper_layers[cu];
                if wires.iter().any(|w|!self.layer_allowed(w.net,layer))
                    || indices.iter().any(|&i|matches!(&terminals[i].layers,LayerScope::Only(layers) if !layers.contains(&physical))) {
                    return None;
                }
                let weight=self.problem.rules.layer_cost_percent.get(&physical).copied().unwrap_or(100);
                Some((layer,cu,weight))
            }).collect();
        if layers.is_empty() {
            return None;
        }
        let bend = self.problem.rules.bend_cost.map_or_else(
            || {
                self.grid
                    .pitch
                    .saturating_mul(2 * i64::from(super::TURN_45))
                    / i64::from(super::STEP)
            },
            |l| l.to_nm(),
        );
        let mut best = None;
        layout.visit(stop, |lanes, trunk| {
            if !separate(&lanes, width.to_nm() + clearance) {
                return;
            }
            let lengths = lanes
                .each_ref()
                .map(|line| line.windows(2).map(|w| distance(w[0], w[1])).sum::<i64>());
            let longest = lengths[0].max(lengths[1]);
            let bends = lanes[0].len() + lanes[1].len() - 4;
            // Minimize the longer path plus the caller's bend cost for
            // both lanes. Penalize unequal lengths and long breakouts.
            let base = 2 * i128::from(longest)
                + 5 * i128::from(lengths[0].abs_diff(lengths[1]))
                + i128::from(longest - trunk)
                + bends as i128 * i128::from(bend);
            for &(layer, cu, weight) in &layers {
                let loss: i128 = wires
                    .iter()
                    .zip(&lanes)
                    .filter_map(|(w, line)| {
                        self.reference_cost(w.net)
                            .map(|cost| i128::from(cost.trace_nm(layer, line)))
                    })
                    .sum();
                let score = base * i128::from(weight) + 100 * loss;
                if best.as_ref().is_some_and(|c: &Candidate| c.score <= score) {
                    continue;
                }
                let valid = wires.iter().zip(&lanes).all(|(wire, line)| {
                    line.windows(2).all(|w| {
                        self.items
                            .check_segment(
                                (w[0], w[1]),
                                cu,
                                wire.net,
                                width.to_nm() as f64 / 2.,
                                None,
                                &mut |_| false,
                            )
                            .is_ok()
                    })
                });
                if !valid {
                    continue;
                }
                let runs = lanes.clone().map(|points| Run {
                    layer,
                    width,
                    points,
                });
                // Both checks above saw the same original board. Do not
                // let the lanes occupy the same otherwise empty aperture.
                if self.vacant_masks.iter().any(|window| {
                    runs.iter()
                        .all(|r| self.exposes(window, std::slice::from_ref(r), &[]))
                }) {
                    continue;
                }
                best = Some(Candidate {
                    crossovers: Vec::new(),
                    runs: runs.map(|run| vec![run]),
                    reverse_n: false,
                    lengths,
                    trunk,
                    score,
                });
            }
        });
        best
    }
}

#[cfg(test)]
mod tests;
