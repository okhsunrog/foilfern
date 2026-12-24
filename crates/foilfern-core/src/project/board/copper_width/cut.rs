//! The cheapest set of edges which separates two groups of nodes, found as
//! the maximum flow between them (Dinic's algorithm).

const UNSEEN: u32 = u32::MAX;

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
    /// Steps from the sources, along edges which can take more.
    level: Vec<u32>,
    /// Arcs of a node before this one lead nowhere on this level graph.
    next: Vec<u32>,
    sink: &'a [bool],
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
    /// its edges. `None` if they touch or the cut costs `limit` or more. The
    /// time depends on the copper around `from`, so give the smaller group
    /// there.
    pub fn cut(&self, from: &[u32], sink: &[bool], limit: u64) -> Option<(u64, Vec<Edge>)> {
        let mut flow = Flow {
            net: self,
            through: vec![0; self.edges.len()],
            level: vec![UNSEEN; sink.len()],
            next: Vec::new(),
            sink,
        };
        if from.iter().any(|node| flow.sink[*node as usize]) {
            return None;
        }
        let mut total = 0;
        while flow.spread(from) {
            flow.next.clone_from(&self.first);
            for &source in from {
                while let Some(more) = flow.push(source) {
                    total += more;
                    if total >= limit {
                        return None;
                    }
                }
            }
        }
        // What the last search could not reach lies behind the cut.
        let near = |node: u32| flow.level[node as usize] != UNSEEN;
        let cut = self
            .edges
            .iter()
            .filter(|e| near(e.ends[0]) != near(e.ends[1]));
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

    /// Finds the steps from the sources of all nodes which are not farther
    /// than the next sink. False if there is none.
    fn spread(&mut self, from: &[u32]) -> bool {
        self.level.fill(UNSEEN);
        let mut queue = from.to_vec();
        for node in from {
            self.level[*node as usize] = 0;
        }
        let mut end = UNSEEN;
        let mut done = 0;
        while let Some(&node) = queue.get(done) {
            done += 1;
            let level = self.level[node as usize] + 1;
            if level > end {
                break;
            }
            for &arc in self.net.arcs(node) {
                let to = arc.to as usize;
                if self.level[to] == UNSEEN && self.rest(arc) > 0 {
                    self.level[to] = level;
                    if self.sink[to] {
                        end = level;
                    } else {
                        queue.push(arc.to);
                    }
                }
            }
        }
        end != UNSEEN
    }

    /// Sends as much as one path from `source` to a sink takes.
    fn push(&mut self, source: u32) -> Option<u64> {
        let mut path: Vec<(u32, Arc)> = Vec::new();
        let mut node = source;
        while !self.sink[node as usize] {
            let here = node as usize;
            let level = self.level[here];
            let mut found = None;
            while self.next[here] < self.net.first[here + 1] {
                let arc = self.net.arcs[self.next[here] as usize];
                if self.level[arc.to as usize] == level + 1 && self.rest(arc) > 0 {
                    found = Some(arc);
                    break;
                }
                self.next[here] += 1;
            }
            if let Some(arc) = found {
                path.push((node, arc));
                node = arc.to;
            } else {
                let (back, _) = path.pop()?;
                node = back;
                self.next[node as usize] += 1;
            }
        }
        let more = path.iter().map(|(_, arc)| self.rest(*arc)).min()?;
        for (_, arc) in path {
            self.through[arc.edge as usize] += if arc.forward { more } else { -more };
        }
        Some(more.unsigned_abs())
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
