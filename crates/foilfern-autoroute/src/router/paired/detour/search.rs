//! Bounded weighted A* on center, heading, handedness and layer. A node
//! stands for a physical cross section of the pair. Every accepted edge
//! checks the swept shape of both lanes on the layers they use.

use super::*;

struct Step {
    pose: Pose,
    parent: Option<usize>,
    cost: i64,
}

fn estimate(p: Pose, goals: &[(Pose, i64)], via_cost: i64) -> i64 {
    goals
        .iter()
        .map(|(other, tail)| {
            let dx = p.p.x.abs_diff(other.p.x) as i64;
            let dy = p.p.y.abs_diff(other.p.y) as i64;
            let octile = dx.max(dy) + dx.min(dy) * 414 / 1000;
            let via = if p.layer != other.layer {
                via_cost
            } else if p.hand != other.hand {
                2 * via_cost
            } else {
                0
            };
            // Only bias the spatial distance. Overpricing future vias in
            // the heuristic makes an immediate change back to the original
            // face artificially attractive, before reaching an obstacle.
            let remaining = octile.saturating_add(*tail);
            remaining.saturating_add(remaining / 2).saturating_add(via)
        })
        .min()
        .unwrap_or(i64::MAX)
}

#[derive(Default)]
struct Queue {
    heap: BinaryHeap<Reverse<(i64, i64, usize)>>,
    steps: Vec<Step>,
    best: HashMap<Pose, usize>,
}

impl Queue {
    fn improves(&self, pose: Pose, cost: i64) -> bool {
        self.best
            .get(&pose)
            .is_none_or(|&prior| self.steps[prior].cost > cost)
    }

    fn push(&mut self, step: Step, goals: &[(Pose, i64)], via_cost: i64) {
        let remaining = estimate(step.pose, goals, via_cost);
        if remaining == i64::MAX {
            return;
        }
        let total = step.cost.saturating_add(remaining);
        let index = self.steps.len();
        self.best.insert(step.pose, index);
        self.steps.push(step);
        self.heap.push(Reverse((total, remaining, index)));
    }

    fn path(&self, mut index: usize) -> Vec<Pose> {
        let mut path = Vec::new();
        loop {
            path.push(self.steps[index].pose);
            let Some(parent) = self.steps[index].parent else {
                break;
            };
            index = parent;
        }
        path.reverse();
        path
    }
}

impl Context<'_, '_> {
    /// Both stagger directions reach the same pose. The search world
    /// stays immutable until the whole candidate passes final checking,
    /// so reconstruction can repeat this deterministic choice.
    pub(super) fn crossover(&self, from: Pose, to: Pose) -> Option<Move> {
        [0, 1]
            .into_iter()
            .map(|early| Move::crossover(self, from, to, early))
            .filter(|edge| self.allows(from, to, edge))
            .min_by_key(|edge| self.reference_price(edge, from, to))
    }

    fn reference_price(&self, movement: &Move, from: Pose, to: Pose) -> i64 {
        let mut penalty = 0i64;
        for i in [0, 1] {
            let Some(cost) = self.router.reference_cost(self.wires[i].net) else {
                continue;
            };
            let path = movement.path(i);
            let extra = if movement.change {
                cost.trace_nm(from.layer, movement.entry(i))
                    .saturating_add(cost.trace_nm(to.layer, movement.exit(i)))
                    .saturating_add(cost.transition_nm(from.layer, to.layer, movement.exit(i)[0]))
            } else {
                cost.trace_nm(from.layer, path)
            };
            penalty = penalty.saturating_add(extra);
        }
        penalty / 2
    }

    fn walk(
        &self,
        reverse_n: bool,
        budget: &mut usize,
        stop: &dyn Fn() -> bool,
    ) -> Option<Candidate> {
        let [p, n] = self.wires;
        let (u, v) = if reverse_n { (n.b, n.a) } else { (n.a, n.b) };
        let mut starts = self.ports([p.a, u], false);
        self.add_via_ports([p.a, u], false, &mut starts);
        if starts.is_empty() || stop() {
            return None;
        }
        let mut goals = self.ports([p.b, v], true);
        self.add_via_ports([p.b, v], true, &mut goals);
        if goals.is_empty() {
            return None;
        }
        let estimates = goals
            .iter()
            .map(|(pose, port)| (*pose, self.port_price(*pose, port)))
            .collect::<Vec<_>>();
        let mut queue = Queue::default();
        for (&pose, port) in &starts {
            if !self.allow_vias
                && !goals
                    .keys()
                    .any(|g| g.hand == pose.hand && g.layer == pose.layer)
            {
                continue;
            }
            let cost = self.port_price(pose, port);
            queue.push(
                Step {
                    pose,
                    cost,
                    parent: None,
                },
                &estimates,
                self.via_cost,
            );
        }
        let mut best = None;
        let mut tries = 0;
        let mut extra = None;
        while let Some(Reverse((_, _, index))) = queue.heap.pop() {
            let from = queue.steps[index].pose;
            if queue.best.get(&from) != Some(&index) {
                continue;
            }
            // Bound queued as well as expanded states on deep stacks.
            if *budget == 0 || queue.steps.len() >= 4 * MAX_NODES || extra == Some(0) || stop() {
                break;
            }
            *budget -= 1;
            if let Some(count) = &mut extra {
                *count -= 1;
            }
            if let Some(goal) = goals.get(&from) {
                let poses = queue.path(index);
                if let Some(choice) = self.choice(&poses, &starts[&poses[0]], goal, reverse_n)
                    && best
                        .as_ref()
                        .is_none_or(|prior: &Candidate| prior.score > choice.score)
                {
                    best = Some(choice);
                    extra.get_or_insert(128);
                }
                tries += 1;
                if tries >= 16 {
                    break;
                }
            }
            let cost = queue.steps[index].cost;
            let mut visit = |pose: Pose, price: i64| {
                let next = cost.saturating_add(price);
                if !queue.improves(pose, next) {
                    return;
                }
                let crossed = from.hand != pose.hand;
                let edge = if crossed {
                    let Some(edge) = self.crossover(from, pose) else {
                        return;
                    };
                    edge
                } else {
                    Move::new(self, from, pose)
                };
                let next = next.saturating_add(self.reference_price(&edge, from, pose));
                if queue.improves(pose, next) && (crossed || self.allows(from, pose, &edge)) {
                    queue.push(
                        Step {
                            pose,
                            parent: Some(index),
                            cost: next,
                        },
                        &estimates,
                        self.via_cost,
                    );
                }
            };
            for turn in [0, -1, 1] {
                let next = from.advance(turn, self.step);
                let travel = if turn == 0 {
                    distance(from.p, next.p)
                } else {
                    self.step + distance(P::new(0, 0), P::new(self.step, self.step))
                };
                let price = self.cost(from.layer, travel).saturating_add(if turn == 0 {
                    0
                } else {
                    self.bend
                });
                visit(next, price);
            }
            if self.allow_vias && from.axis() {
                for &layer in &self.layers {
                    if layer == from.layer {
                        continue;
                    }
                    let spread = self.via_offset - self.half;
                    let travel = self.via_run + spread * 414 / 1000;
                    let price = self
                        .via_cost
                        .saturating_add(self.cost(from.layer, travel))
                        .saturating_add(self.cost(layer, travel))
                        .saturating_add(if spread > 0 { self.bend } else { 0 });
                    visit(from.switch(layer, self.via_run), price);
                    let mut crossing = from.switch(layer, self.cross_run);
                    crossing.hand = -crossing.hand;
                    let travel = self.cross_run + self.cross_offset * 414 / 1000;
                    let price = self
                        .via_cost
                        .saturating_add(self.cost(from.layer, travel))
                        .saturating_add(self.cost(layer, travel))
                        .saturating_add(self.bend.saturating_mul(3));
                    visit(crossing, price);
                }
            }
        }
        best
    }
}

pub(in crate::router::paired) fn search(
    router: &Router<'_>,
    wires: [Wire; 2],
    pair: PairPreference,
    budget: &mut usize,
    stop: &dyn Fn() -> bool,
) -> Option<Candidate> {
    let ctx = Context::new(router, wires, pair)?;
    let terminals = &router.problem.terminals;
    let [p, n] = wires;
    let apart =
        |i: usize, j: usize| distance(terminals[i].position.into(), terminals[j].position.into());
    let reverse_n = apart(p.a, n.b) + apart(p.b, n.a) < apart(p.a, n.a) + apart(p.b, n.b);
    // Check both possible endpoint assignments. The closer pad pair
    // can lie on different faces at one end of a skewed connector.
    let mut left = MAX_NODES.min(*budget);
    let initial = left;
    let mut result = None;
    for reverse in [reverse_n, !reverse_n] {
        if left == 0 || stop() {
            break;
        }
        result = ctx.walk(reverse, &mut left, stop);
        if result.is_some() {
            break;
        }
    }
    *budget -= initial - left;
    result
}
