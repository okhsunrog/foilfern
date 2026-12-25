//! The cheapest set of edges which separates two groups of nodes, found as
//! the maximum flow between them (shortest augmenting paths, Ahuja and
//! Orlin). The pour of a supply takes hundreds of paths, so the distances
//! are corrected where the flow has changed them and not measured anew.

/// The distance of a node without a way to a sink.
const NEVER: u32 = u32::MAX;

/// An edge which costs `capacity` to cut, in either direction.
#[derive(Debug, Clone, Copy)]
pub(super) struct Edge {
    pub ends: [u32; 2],
    pub capacity: u32,
}

/// An edge as seen from one of its ends.
#[derive(Debug, Clone, Copy)]
struct Arc {
    to: u32,
    edge: u32,
    forward: bool,
}

pub(super) struct Network {
    pub edges: Vec<Edge>,
    arcs: Vec<Arc>,
    /// The arcs of node `i` are `first[i]..first[i + 1]`.
    first: Vec<u32>,
}

/// Flow through each edge, positive from its first end to the second.
struct Flow<'a> {
    net: &'a Network,
    through: Vec<i64>,
    /// At most the number of steps to the nearest sink, along edges which can
    /// take more. A path goes down by one with each step.
    distance: Vec<u32>,
    /// Arcs of a node before this one lead to no nearer node.
    next: Vec<u32>,
    sink: &'a [bool],
    /// How many distances were corrected since all were measured.
    corrected: usize,
}

impl Network {
    pub fn new(nodes: usize, edges: Vec<Edge>) -> Self {
        let mut first = vec![0u32; nodes + 1];
        for end in edges.iter().flat_map(|e| e.ends) {
            first[end as usize + 1] += 1;
        }
        for i in 0..nodes {
            first[i + 1] += first[i];
        }
        let empty = Arc {
            to: 0,
            edge: 0,
            forward: true,
        };
        let mut arcs = vec![empty; edges.len() * 2];
        let mut free = first.clone();
        for (i, edge) in edges.iter().enumerate() {
            for (from, forward) in [(0, true), (1, false)] {
                let slot = &mut free[edge.ends[from] as usize];
                arcs[*slot as usize] = Arc {
                    to: edge.ends[1 - from],
                    edge: i as u32,
                    forward,
                };
                *slot += 1;
            }
        }
        Self { edges, arcs, first }
    }

    /// Cost of the cheapest cut between `from` and all nodes in `sink`, and
    /// its edges. `None` if they touch or the cut costs `limit` or more. Of
    /// several cuts it is the one closest to `from`.
    pub fn cut(&self, from: &[u32], sink: &[bool], limit: u64) -> Option<(u64, Vec<Edge>)> {
        if from.iter().any(|node| sink[*node as usize]) {
            return None;
        }
        let mut flow = Flow {
            net: self,
            through: vec![0; self.edges.len()],
            distance: Vec::new(),
            next: Vec::new(),
            sink,
            corrected: 0,
        };
        flow.measure();
        let mut total = 0;
        for &source in from {
            if !flow.fill(source, &mut total, limit) {
                return None;
            }
        }
        // What the sources cannot reach any more lies behind the cut.
        let near = flow.reached(from);
        let cut = self
            .edges
            .iter()
            .filter(|e| near[e.ends[0] as usize] != near[e.ends[1] as usize]);
        Some((total, cut.copied().collect()))
    }

    fn arcs(&self, node: u32) -> &[Arc] {
        let node = node as usize;
        &self.arcs[self.first[node] as usize..self.first[node + 1] as usize]
    }
}

impl Flow<'_> {
    /// What an arc can still take.
    fn rest(&self, arc: Arc) -> i64 {
        let capacity = i64::from(self.net.edges[arc.edge as usize].capacity);
        let through = self.through[arc.edge as usize];
        capacity - if arc.forward { through } else { -through }
    }

    /// Measures the distances of all nodes, starting at the sinks.
    fn measure(&mut self) {
        self.corrected = 0;
        self.next.clone_from(&self.net.first);
        self.distance.clear();
        let start = |sink: &bool| if *sink { 0 } else { NEVER };
        self.distance.extend(self.sink.iter().map(start));
        let nodes = 0..self.sink.len() as u32;
        let mut queue: Vec<u32> = nodes.filter(|node| self.sink[*node as usize]).collect();
        let mut done = 0;
        while let Some(&node) = queue.get(done) {
            done += 1;
            for &arc in self.net.arcs(node) {
                // The flow would come from the other end.
                let back = Arc {
                    forward: !arc.forward,
                    ..arc
                };
                let to = arc.to as usize;
                if self.distance[to] == NEVER && self.rest(back) > 0 {
                    self.distance[to] = self.distance[node as usize] + 1;
                    queue.push(arc.to);
                }
            }
        }
    }

    /// Sends as much from `source` to the sinks as possible and adds it to
    /// `total`. False once that is `limit` or more.
    fn fill(&mut self, source: u32, total: &mut u64, limit: u64) -> bool {
        let mut path: Vec<(u32, Arc)> = Vec::new();
        let mut node = source;
        while self.distance[source as usize] != NEVER {
            if self.sink[node as usize] {
                let least = path.iter().map(|(_, arc)| self.rest(*arc)).min();
                let more = least.unwrap_or(0);
                for (_, arc) in &path {
                    self.through[arc.edge as usize] += if arc.forward { more } else { -more };
                }
                *total += more.unsigned_abs();
                if *total >= limit {
                    return false;
                }
                // The way up to the first full edge can be used again.
                let full = path.iter().position(|(_, arc)| self.rest(*arc) == 0);
                let full = full.unwrap_or(0);
                node = path[full].0;
                path.truncate(full);
                continue;
            }
            let here = node as usize;
            let mut found = None;
            while self.next[here] < self.net.first[here + 1] {
                let arc = self.net.arcs[self.next[here] as usize];
                let to = self.distance[arc.to as usize];
                if to != NEVER && to + 1 == self.distance[here] && self.rest(arc) > 0 {
                    found = Some(arc);
                    break;
                }
                self.next[here] += 1;
            }
            if let Some(arc) = found {
                path.push((node, arc));
                node = arc.to;
                continue;
            }
            // A dead end: the sinks are farther away than they were.
            let open = self.net.arcs(node).iter();
            let open = open.filter(|arc| self.rest(**arc) > 0);
            let nearest = open.map(|arc| self.distance[arc.to as usize]).min();
            self.distance[here] = nearest.map_or(NEVER, |d| d.saturating_add(1));
            self.next[here] = self.net.first[here];
            self.corrected += 1;
            if self.corrected > self.sink.len() {
                // Copper which is cut off would count up step by step.
                self.measure();
                path.clear();
                node = source;
            } else if let Some((back, _)) = path.pop() {
                node = back;
            }
        }
        true
    }

    /// The nodes which the sources can still send something to.
    fn reached(&self, from: &[u32]) -> Vec<bool> {
        let mut near = vec![false; self.sink.len()];
        let mut open = from.to_vec();
        for node in from {
            near[*node as usize] = true;
        }
        while let Some(node) = open.pop() {
            for &arc in self.net.arcs(node) {
                if !near[arc.to as usize] && self.rest(arc) > 0 {
                    near[arc.to as usize] = true;
                    open.push(arc.to);
                }
            }
        }
        near
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(nodes: usize, edges: &[(u32, u32, u32)]) -> Network {
        let edge = |&(a, b, capacity): &(u32, u32, u32)| Edge {
            ends: [a, b],
            capacity,
        };
        Network::new(nodes, edges.iter().map(edge).collect())
    }

    fn cut(net: &Network, from: &[u32], to: u32, limit: u64) -> Option<(u64, Vec<Edge>)> {
        let nodes = net.first.len() as u32 - 1;
        let sink: Vec<_> = (0..nodes).map(|node| node == to).collect();
        net.cut(from, &sink, limit)
    }

    #[test]
    fn the_cut_takes_the_weakest_edges_of_all_ways() {
        // Two ways from 0 to 3, weak at different ends, and a bridge.
        let net = network(4, &[(0, 1, 9), (1, 3, 2), (0, 2, 3), (2, 3, 8), (1, 2, 1)]);
        let (cost, edges) = cut(&net, &[0], 3, 100).unwrap();
        // 2 at the end of the first way, 3 at the start of the second and
        // the bridge between them.
        assert_eq!(cost, 6);
        assert_eq!(edges.len(), 3);
        let sum: u64 = edges.iter().map(|e| u64::from(e.capacity)).sum();
        assert_eq!(sum, cost);
        assert!(cut(&net, &[0], 3, 6).is_none());
    }

    #[test]
    fn groups_without_a_way_cost_nothing_and_touching_ones_have_no_cut() {
        let net = network(4, &[(0, 1, 5), (2, 3, 5)]);
        assert_eq!(cut(&net, &[0], 3, 100).unwrap().0, 0);
        assert!(cut(&net, &[0, 1], 1, 100).is_none());
    }

    #[test]
    fn a_way_back_through_an_edge_is_found() {
        // The short way 0-1-2-3 has to give way for two disjoint ones.
        let net = network(
            6,
            &[
                (0, 1, 1),
                (1, 2, 1),
                (2, 3, 1),
                (0, 4, 1),
                (4, 2, 1),
                (1, 5, 1),
                (5, 3, 1),
            ],
        );
        assert_eq!(cut(&net, &[0], 3, 100).unwrap().0, 2);
    }
}
