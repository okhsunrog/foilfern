//! Slide an axial segment between two parallel 45-degree shoulders.
//! Equal and opposite shoulder changes preserve the exact route length.
//! All three segments must be new, unbranched copper of the same width.

use super::{
    BTreeMap, BTreeSet, Board, NetSignalId, Point, Search, Site, TraceAnchor, Uuid, region,
};
use crate::commands::{CLEARANCE_MARGIN, RoutingAnchorMove};

pub(super) struct Slide {
    pub traces: [Uuid; 3],
    pub moves: [RoutingAnchorMove; 2],
}

impl Site {
    pub(super) fn alternatives(
        &self,
        search: &Search,
        protected: &BTreeSet<NetSignalId>,
        board: &Board,
        copper: &BTreeMap<Uuid, region::Copper>,
        mask: u8,
    ) -> Vec<Slide> {
        let mut choices = vec![];
        for (&id, c) in copper {
            if search.existing(id) || c.net() == Some(self.net) {
                continue;
            }
            let Some((middle, [b, cpos])) = c.trace() else {
                continue;
            };
            let Some(net) = c.net() else {
                continue;
            };
            if middle.layer() != self.layer || protected.contains(&net) {
                continue;
            }
            let Some(segment) = board.net_segment(c.segment()) else {
                continue;
            };
            let arm = |anchor| {
                let TraceAnchor::Junction(_) = anchor else {
                    return None;
                };
                let mut adjacent = segment.traces_at(anchor).filter(|t| t.uuid() != id);
                let t = adjacent.next()?;
                if adjacent.next().is_some()
                    || search.existing(t.uuid())
                    || t.width() != middle.width()
                    || t.layer() != middle.layer()
                {
                    return None;
                }
                let (_, ends) = copper.get(&t.uuid())?.trace()?;
                Some((t.uuid(), ends[usize::from(t.p1() == anchor)]))
            };
            let (left, right) = (middle.p1(), middle.p2());
            let (Some((first, a)), Some((last, d))) = (arm(left), arm(right)) else {
                continue;
            };
            if first == last {
                continue;
            }
            let width = middle.width().to_nm();
            let Some([q, r]) = self.shift([a, b, cpos, d], width, mask) else {
                continue;
            };
            let cost = (q - b).length().to_nm();
            choices.push((
                (cost, q.min(r), q.max(r)),
                Slide {
                    traces: [first, id, last],
                    moves: [
                        RoutingAnchorMove {
                            anchor: left,
                            position: q,
                        },
                        RoutingAnchorMove {
                            anchor: right,
                            position: r,
                        },
                    ],
                },
            ));
        }
        choices.sort_by_key(|(score, _)| *score);
        choices.into_iter().map(|(_, slide)| slide).collect()
    }

    pub(super) fn shift(&self, points: [Point; 4], width: i64, mask: u8) -> Option<[Point; 2]> {
        let vertical = points[1].x == points[2].x;
        let local = |p: Point| {
            let x = p.x.to_nm();
            let y = p.y.to_nm();
            if vertical { (x, y) } else { (y, x) }
        };
        let [(a, f), (b, g), (c, h), (d, j)] = points.map(local);
        let (x, y) = local(self.position);
        if b != c || x == b || g == h || y < g.min(h) || y > g.max(h) {
            return None;
        }
        let axis = usize::from(!vertical);
        let direction = 2 * axis + usize::from(b < x);
        if mask & (1 << direction) != 0 || self.input & (1 << direction) == 0 {
            return None;
        }
        let (u, v) = ((b - a).signum(), (h - g).signum());
        if u == 0 || u * (b - a) != v * (g - f) || u * (d - c) != v * (j - h) || u * (d - c) <= 0 {
            return None;
        }
        // Preserve room for one strip of real plane copper beyond the
        // relief gap. The foreign track needs its own half width and
        // plane clearance in addition to the fabrication margin.
        let room = [
            self.half[axis],
            self.gap,
            self.plane_width,
            self.clearance,
            (width + 1) / 2,
            CLEARANCE_MARGIN.to_nm(),
        ]
        .into_iter()
        .try_fold(0i64, i64::checked_add)?;
        let extra = room.checked_sub((x - b).abs())?;
        if extra <= 0 || extra > self.gap.saturating_mul(4) {
            return None;
        }
        let delta = extra * (b - x).signum();
        let change = delta * u;
        if u * (b - a) + change < width || u * (d - c) - change < width {
            return None;
        }
        let new_g = g + change * v;
        let new_h = h + change * v;
        if y < new_g.min(new_h) || y > new_g.max(new_h) {
            return None;
        }
        Some([new_g, new_h].map(|p| {
            if vertical {
                Point::from_nm(b + delta, p)
            } else {
                Point::from_nm(p, b + delta)
            }
        }))
    }
}
