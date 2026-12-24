//! Copper items with their keepout distances, in an R*-tree for exact
//! clearance checks.
//!
//! An [`Item`] stores the distances from its core
//! (see [`geometry`](crate::geometry)) that the center line of a trace and
//! the center of a via must keep:
//!
//! - `trace_keep`: required distance to the center line of a trace, minus
//!   the trace half width (item radius + clearance);
//! - `via_keep_other`: required distance to the center of a via of another
//!   net (item radius + clearance + via radius, or the drill-to-drill
//!   distance for holes);
//! - `via_keep_own`: the same for vias of the item's own net (drill-to-drill
//!   distance of vias, pads which must not carry vias, existing traces
//!   which would be split by inserting a via at its center).
//!
//! For foreign copper, increase these distances by the difference when the
//! routing net requires more clearance than the item. Board edges, holes and
//! own-net via rules use their own distances. Grid rasterization and exact
//! verification use the same distances.

use rstar::{AABB, RTree, RTreeObject};

use crate::geometry::{Core, P};

mod diagonal;
mod translation;

/// Identifier of a committed route.
pub(crate) type RouteId = usize;

/// Owner value for "no net": blocks every net.
pub(crate) const NO_NET: u32 = u32::MAX;

/// A copper item, keepout, hole or board edge.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub core: Core,
    /// Net index, or [`NO_NET`].
    pub net: u32,
    /// Bit mask of copper layer indices.
    pub layers: u64,
    /// Clearance already included in the copper keep distances. Non-copper
    /// items retain their independent rules.
    pub copper_clearance: Option<f64>,
    pub trace_keep: Option<f64>,
    /// Part of trace_keep reserved for grid search alone. Nonzero only for
    /// pads with known extrema and analytically checked generated tracks.
    pub trace_margin: f64,
    pub via_keep_other: Option<f64>,
    pub via_keep_own: Option<f64>,
    /// The route this item belongs to (`None` for static items).
    pub route: Option<RouteId>,
}

impl Item {
    fn extra_clearance(&self, clearance: f64) -> f64 {
        self.copper_clearance
            .map_or(0.0, |own| (clearance - own).max(0.0))
    }

    pub fn trace_keep(&self, clearance: f64) -> Option<f64> {
        self.trace_keep
            .map(|keep| keep + self.extra_clearance(clearance))
    }

    pub fn via_keep_other(&self, clearance: f64) -> Option<f64> {
        self.via_keep_other.map(|keep| {
            (keep + self.extra_clearance(clearance)).max(self.via_keep_own.unwrap_or(0.0))
        })
    }

    /// The two closed boxes enclose their true centerline geometries.
    /// A separating axis proves the gap even at a rounded pad corner.
    /// Generated straight segments have an analytic distance instead.
    fn trace_clear(&self, a: P, b: P, required: f64) -> bool {
        let distance = self.core.distance_to_segment(a, b);
        if distance >= required {
            return true;
        }
        let nominal = required - self.trace_margin;
        if self.trace_margin <= 0.0 || distance < nominal {
            return false;
        }
        if self.route.is_some() && matches!(self.core, Core::Segment(_, _)) {
            return true;
        }
        let (lo, hi) = self.core.bounds();
        let gap = |p: i64, q: i64| i128::from(p) - i128::from(q);
        [
            gap(a.x.min(b.x), hi.x),
            gap(lo.x, a.x.max(b.x)),
            gap(a.y.min(b.y), hi.y),
            gap(lo.y, a.y.max(b.y)),
        ]
        .into_iter()
        .any(|d| d as f64 >= nominal)
    }

    fn max_keep(&self) -> f64 {
        [self.trace_keep, self.via_keep_other, self.via_keep_own]
            .into_iter()
            .flatten()
            .fold(0.0, f64::max)
    }
}

/// Entry of the R*-tree: index into the item list plus bounding box.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    index: usize,
    envelope: AABB<[i64; 2]>,
}

impl RTreeObject for Entry {
    type Envelope = AABB<[i64; 2]>;
    fn envelope(&self) -> Self::Envelope {
        self.envelope
    }
}

/// A clearance violation found by a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Violation {
    /// With a static item (obstacle, terminal, hole, board edge), or outside
    /// the board.
    Static(Option<usize>),
    /// With a route (which could be ripped up).
    Route(RouteId),
}

/// All items, spatially indexed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Items {
    items: Vec<Item>,
    alive: Vec<bool>,
    tree: RTree<Entry>,
    max_keep: f64,
    clearances: Vec<f64>,
    board_clearance: f64,
    outline: Vec<Vec<P>>,
    tie_pads: std::collections::BTreeMap<usize, Vec<(u32, P)>>,
    diagonal: diagonal::Lanes,
}

impl Items {
    pub fn new(
        outline: Vec<Vec<P>>,
        static_items: Vec<Item>,
        clearances: Vec<f64>,
        board_clearance: f64,
    ) -> Self {
        let entries = static_items
            .iter()
            .enumerate()
            .map(|(index, item)| Entry {
                index,
                envelope: envelope(&item.core),
            })
            .collect();
        let max_keep = static_items.iter().map(Item::max_keep).fold(0.0, f64::max);
        Self {
            alive: vec![true; static_items.len()],
            items: static_items,
            tree: RTree::bulk_load(entries),
            tie_pads: Default::default(),
            diagonal: Default::default(),
            max_keep,
            clearances,
            board_clearance,
            outline,
        }
    }

    pub fn register_tie(&mut self, index: usize, pads: Vec<(u32, P)>) {
        self.tie_pads.insert(index, pads);
    }

    /// The bridge remains blocked on the search grid, including for vias.
    /// Only an exact lead to a declared member may touch it.
    fn tie_lead(&self, index: usize, net: u32, a: P, b: P) -> bool {
        let Some(pads) = self.tie_pads.get(&index) else {
            return false;
        };
        pads.iter().any(|&(owner, start)| {
            if net != owner || (a != start && b != start) {
                return false;
            }
            let end = if start == a { b } else { a };
            foilfern_core::project::board::net_tie::on_pad_side(
                start.to_point(),
                end.to_point(),
                pads.iter()
                    .filter(|(n, _)| *n != net)
                    .map(|(_, p)| p.to_point()),
            )
        })
    }

    pub fn clearance(&self, net: u32) -> f64 {
        self.clearances
            .get(net as usize)
            .copied()
            .unwrap_or(self.board_clearance)
    }

    pub fn outline(&self) -> &[Vec<P>] {
        &self.outline
    }

    /// Iterates over the living items.
    pub fn iter(&self) -> impl Iterator<Item = &Item> {
        self.items
            .iter()
            .zip(&self.alive)
            .filter_map(|(item, alive)| alive.then_some(item))
    }

    /// The living items with their indices.
    pub fn indexed(&self) -> impl Iterator<Item = (usize, &Item)> {
        self.items
            .iter()
            .enumerate()
            .filter(|(index, _)| self.alive[*index])
    }

    /// Adds an item and returns its index.
    pub fn insert(&mut self, item: Item) -> usize {
        let index = self.items.len();
        self.tree.insert(Entry {
            index,
            envelope: envelope(&item.core),
        });
        self.max_keep = self.max_keep.max(item.max_keep());
        self.items.push(item);
        self.alive.push(true);
        index
    }

    /// Removes an item by index.
    pub fn remove(&mut self, index: usize) {
        if let Some(item) = self.items.get(index)
            && self.alive[index]
        {
            let entry = Entry {
                index,
                envelope: envelope(&item.core),
            };
            self.tree.remove(&entry);
            self.alive[index] = false;
        }
    }

    /// Whether a point is inside the board outline (even-odd over all
    /// outline polygons).
    pub fn inside_board(&self, p: P) -> bool {
        let mut inside = false;
        for poly in &self.outline {
            if crate::geometry::point_in_polygon(poly, p) {
                inside = !inside;
            }
        }
        inside
    }

    fn candidates(&self, lo: P, hi: P, extra: f64) -> impl Iterator<Item = (usize, &Item)> {
        let e = (self.max_keep + extra).ceil() as i64 + 1;
        let env = AABB::from_corners([lo.x - e, lo.y - e], [hi.x + e, hi.y + e]);
        self.tree
            .locate_in_envelope_intersecting(env)
            .map(|entry| (entry.index, &self.items[entry.index]))
    }

    /// Checks a trace segment of net `net` with half width `half_width` on
    /// copper layer index `layer`. Route violations are passed to
    /// `on_route`, which returns whether to continue checking; static
    /// violations stop the check.
    pub fn check_segment(
        &self,
        (a, b): (P, P),
        layer: usize,
        net: u32,
        half_width: f64,
        skip_route: Option<RouteId>,
        on_route: &mut dyn FnMut(RouteId) -> bool,
    ) -> Result<(), Violation> {
        if !self.inside_board(a) || !self.inside_board(b) {
            return Err(Violation::Static(None));
        }
        let bit = 1u64 << layer;
        let lo = P::new(a.x.min(b.x), a.y.min(b.y));
        let hi = P::new(a.x.max(b.x), a.y.max(b.y));
        let clearance = self.clearance(net);
        for (index, item) in self.candidates(lo, hi, half_width + clearance - self.board_clearance)
        {
            if item.layers & bit == 0 || (item.net == net && net != NO_NET) {
                continue;
            }
            if item.route.is_some() && item.route == skip_route {
                continue;
            }
            let Some(keep) = item.trace_keep(clearance) else {
                continue;
            };
            if !item.trace_clear(a, b, keep + half_width)
                && !self.diagonal_clear(index, net, a, b, keep + half_width)
                && !self.tie_lead(index, net, a, b)
            {
                match item.route {
                    None => return Err(Violation::Static(Some(index))),
                    Some(route) => {
                        if !on_route(route) {
                            return Err(Violation::Route(route));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Checks a via of net `net` at `p` (see [`check_segment`](Self::check_segment)).
    pub fn check_via(
        &self,
        p: P,
        net: u32,
        skip_route: Option<RouteId>,
        on_route: &mut dyn FnMut(RouteId) -> bool,
    ) -> Result<(), Violation> {
        self.check_via_with_own_keep(p, net, skip_route, on_route, |_, item| item.via_keep_own)
    }

    pub fn check_via_with_own_keep(
        &self,
        p: P,
        net: u32,
        skip_route: Option<RouteId>,
        on_route: &mut dyn FnMut(RouteId) -> bool,
        own_keep: impl Fn(usize, &Item) -> Option<f64>,
    ) -> Result<(), Violation> {
        if !self.inside_board(p) {
            return Err(Violation::Static(None));
        }
        let clearance = self.clearance(net);
        for (index, item) in self.candidates(p, p, clearance - self.board_clearance) {
            if item.route.is_some() && item.route == skip_route {
                continue;
            }
            let keep = if item.net == net && net != NO_NET {
                own_keep(index, item)
            } else {
                item.via_keep_other(clearance)
            };
            let Some(keep) = keep else {
                continue;
            };
            if item.core.distance_to_segment(p, p) < keep {
                match item.route {
                    None => return Err(Violation::Static(Some(index))),
                    Some(route) => {
                        if !on_route(route) {
                            return Err(Violation::Route(route));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn envelope(core: &Core) -> AABB<[i64; 2]> {
    let (lo, hi) = core.bounds();
    AABB::from_corners([lo.x, lo.y], [hi.x, hi.y])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(x: i64, y: i64, length: i64, route: Option<RouteId>) -> Item {
        Item {
            core: Core::Segment(P::new(x, y), P::new(x + length, y + length)),
            net: 0,
            layers: 1,
            copper_clearance: Some(200_000.0),
            trace_keep: Some(300_000.0),
            trace_margin: 0.0,
            via_keep_other: Some(300_000.0),
            via_keep_own: None,
            route,
        }
    }

    #[test]
    fn insert_and_rip_up_after_bulk_loading_board_obstacles() {
        // Mixed-depth bulk loads in rstar 0.13 could panic on insertion
        // before the router ever had a chance to check the resulting path.
        // Exercise the sizes around georust/rstar#256 with integer envelopes.
        for count in [25, 26, 27, 97, 111, 385] {
            let obstacles = (0..count)
                .map(|i| segment(i % 20 * 1_000_000, i / 20 * 1_000_000, 500_000, None))
                .collect();
            let mut items = Items::new(vec![], obstacles, vec![200_000.0], 200_000.0);
            for i in 0..50 {
                let at = i * 300_000;
                let id = items.insert(segment(at, at, 100_000, Some(0)));
                let point = P::new(at, at);
                let indexed =
                    |items: &Items| items.candidates(point, point, 0.0).any(|(j, _)| j == id);
                assert!(indexed(&items));
                if i % 3 == 2 {
                    items.remove(id);
                    assert!(!indexed(&items));
                }
            }
            assert_eq!(items.iter().count(), count as usize + 34);
        }
    }
}
