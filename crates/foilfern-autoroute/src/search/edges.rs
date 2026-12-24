//! Exact movement across the fringe of a rasterized obstacle.
//!
//! The coarse map proves most steps clear in constant time. Near its
//! boundary a diagonal can pass through an obstacle between two legal
//! centres. Resolve that segment once in either direction, including for
//! reverse probes. All entries expire together with the immutable search
//! query, before any route can be committed, removed or restored.

use std::cell::Cell;

use super::Query;
use crate::grid::usable;
use crate::items::Items;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(super) enum Edge {
    Clear = 1,
    Fixed = 2,
    Routed = 3,
}

pub(crate) struct Edges<'a> {
    guard: &'a [u32],
    items: &'a Items,
    routing: &'a [usize],
    net: u32,
    half_width: i64,
    states: Vec<Cell<u8>>,
    checked: Cell<usize>,
    reused: Cell<usize>,
}

impl<'a> Edges<'a> {
    pub fn new(
        guard: &'a [u32],
        items: &'a Items,
        routing: &'a [usize],
        net: u32,
        half_width: i64,
    ) -> Self {
        Self {
            guard,
            items,
            routing,
            net,
            half_width,
            states: vec![Cell::new(0); guard.len()],
            checked: Cell::new(0),
            reused: Cell::new(0),
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.checked.get(), self.reused.get())
    }

    #[inline]
    pub(super) fn edge(&self, q: &Query<'_>, from: usize, to: usize, dir: usize) -> Edge {
        if usable(self.guard[from], q.owner) && usable(self.guard[to], q.owner) {
            return Edge::Clear;
        }
        // Directions four places apart describe the same undirected edge.
        let slot = if dir < 4 { from } else { to };
        let shift = (dir % 4) * 2;
        let byte = self.states[slot].get();
        let state = match (byte >> shift) & 3 {
            1 => Edge::Clear,
            2 => Edge::Fixed,
            3 => Edge::Routed,
            _ => {
                let value = self.measure(q, from, to);
                self.states[slot].set(byte | ((value as u8) << shift));
                self.checked.set(self.checked.get() + 1);
                return value;
            }
        };
        self.reused.set(self.reused.get() + 1);
        state
    }

    #[inline(never)]
    fn measure(&self, q: &Query<'_>, from: usize, to: usize) -> Edge {
        let cells = q.grid.cells();
        let a = q.grid.point(from % cells);
        let b = q.grid.point(to % cells);
        let mut routed = false;
        let result = self.items.check_segment(
            (a, b),
            self.routing[from / cells],
            self.net,
            self.half_width as f64,
            None,
            &mut |_| {
                routed = true;
                true
            },
        );
        if result.is_err() {
            Edge::Fixed
        } else if routed {
            Edge::Routed
        } else {
            Edge::Clear
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Core, P};
    use crate::grid::{BLOCKED, FREE, Grid};
    use crate::items::{Item, NO_NET};
    use crate::search::NEUTRAL;
    use std::collections::HashMap;

    #[test]
    fn one_diagonal_is_shared_by_the_forward_and_reverse_search_on_one_layer() {
        // All four corners are legal. Only the diagonal crosses the post.
        let grid = Grid::new(P::new(0, 0), P::new(100, 100), 100);
        let mut items = Items::new(
            vec![vec![
                P::new(-100, -100),
                P::new(200, -100),
                P::new(200, 200),
                P::new(-100, 200),
            ]],
            vec![],
            vec![0.],
            0.,
        );
        let post = Item {
            core: Core::Point(P::new(50, 50)),
            net: NO_NET,
            layers: 1,
            copper_clearance: None,
            trace_keep: Some(10.),
            trace_margin: 0.,
            via_keep_other: None,
            via_keep_own: None,
            route: None,
        };
        let free = [FREE; 8];
        let guard = [BLOCKED; 8];
        let targets = HashMap::from([(3, 0)]);
        fn query<'a>(
            grid: &'a Grid,
            items: &'a Items,
            guard: &'a [u32],
            free: &'a [u32],
            targets: &'a HashMap<u32, u32>,
        ) -> Query<'a> {
            Query {
                exposure: None,
                reference: None,
                pours: None,
                lane: None,
                guide: None,
                edges: Some(Edges::new(guard, items, &[0, 1], 0, 10)),
                via_layers: 0,
                grid,
                layers: 2,
                trace_fixed: free,
                trace_routes: free,
                via_fixed: free,
                via_routes: free,
                region: None,
                owner: 1,
                via_cost: 0,
                bend_cost: None,
                factors: &[NEUTRAL; 2],
                soft: false,
                congestion: None,
                sources: &[(0, 0)],
                targets,
            }
        }
        let fixed = items.insert(post.clone());
        {
            let q = query(&grid, &items, &guard, &free, &targets);
            let edges = q.edges.as_ref().unwrap();
            assert_eq!(edges.edge(&q, 0, 3, 1), Edge::Fixed);
            assert_eq!(edges.edge(&q, 3, 0, 5), Edge::Fixed);
            assert_eq!(edges.counts(), (1, 1));
            assert_eq!(edges.edge(&q, 4, 7, 1), Edge::Clear);
            assert_eq!(edges.edge(&q, 0, 1, 0), Edge::Clear);
            let mut seen = vec![];
            q.predecessors(3, |p, _| seen.push(p), |_| {});
            assert!(!seen.contains(&0));
            let result = super::super::Search::default()
                .run(&q, false, &|| false)
                .unwrap();
            assert_eq!(result.nodes.len(), 3);
        }
        // A new query must not retain an edge after a geometry change.
        items.remove(fixed);
        let generated = items.insert(Item {
            route: Some(0),
            ..post
        });
        {
            let q = query(&grid, &items, &guard, &free, &targets);
            let edges = q.edges.as_ref().unwrap();
            assert_eq!(edges.edge(&q, 0, 3, 1), Edge::Routed);
        }
        items.remove(generated);
        let q = query(&grid, &items, &guard, &free, &targets);
        assert_eq!(q.edges.as_ref().unwrap().edge(&q, 0, 3, 1), Edge::Clear);
    }
}
