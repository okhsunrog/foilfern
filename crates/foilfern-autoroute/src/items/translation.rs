//! Translation of one fixed blocker relative to a rejected trace or via.
//! Only a starting point for a placement trial. Other geometry, connectivity,
//! permissions and the rest of the route must be checked on the actual board.

use super::{Core, Items, P};
use crate::grid::Grid;

impl Items {
    /// Return a shift of the obstacle, keeping the attempted move fixed.
    /// Include the raster margin so the grid can use the cleared node.
    pub(crate) fn clearance_shift(
        &self,
        index: usize,
        net: u32,
        edge: [P; 2],
        trace_half_width: Option<i64>,
        grid: Grid,
    ) -> Option<P> {
        let item = self.items.get(index)?;
        let clearance = self.clearance(net);
        let keep = if let Some(h) = trace_half_width {
            grid.trace_distance(item.trace_keep(clearance)?, h as f64)
        } else if net == item.net {
            item.via_keep_own?
        } else {
            item.via_keep_other(clearance)?
        };
        first_clear(&item.core, edge, keep)
    }
}

/// Search the eight compass directions to one micrometer resolution.
/// A local edit is bounded to 5 mm per axis. The first free interval can
/// be missed on concave outlines, so verify every proposed displacement.
fn first_clear(core: &Core, edge: [P; 2], keep: f64) -> Option<P> {
    const LIMIT: i64 = 5_000_000;
    const RESOLUTION: i64 = 1_000;
    let [a, b] = edge;
    if keep <= 0. || core.distance_to_segment(a, b) >= keep {
        return None;
    }
    let mut best: Option<(i64, P)> = None;
    for (x, y) in [
        (0, 1),
        (1, 0),
        (0, -1),
        (-1, 0),
        (1, 1),
        (1, -1),
        (-1, -1),
        (-1, 1),
    ] {
        let shift = |d| P::new(x * d, y * d);
        let clear = |d| {
            let v = shift(d);
            let relative = |p: P| P::new(p.x.saturating_sub(v.x), p.y.saturating_sub(v.y));
            core.distance_to_segment(relative(a), relative(b)) >= keep
        };
        let norm = x * x + y * y;
        let mut hi = best.map_or(LIMIT, |(d, _)| (d / norm).isqrt());
        if hi <= 0 || !clear(hi) {
            continue;
        }
        let mut lo = 0;
        while hi - lo > RESOLUTION {
            let mid = (hi + lo) / 2;
            if clear(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let distance = hi * hi * norm;
        if best.is_none_or(|(d, _)| distance < d) {
            best = Some((distance, shift(hi)));
        }
    }
    best.map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_is_in_the_blockers_frame_and_clears_the_entire_step() {
        let face = Core::Segment(P::new(-1_000_000, 0), P::new(1_000_000, 0));
        let path = [P::new(0, 200_000), P::new(100_000, 100_000)];
        let delta = first_clear(&face, path, 300_000.).unwrap();
        assert_eq!(delta.x, 0);
        assert!((-201_000..=-200_000).contains(&delta.y));
        assert!(first_clear(&face, path, 100_000.).is_none());
        let point = P::new(200_000, 200_000);
        let delta = first_clear(&Core::Point(P::new(0, 0)), [point; 2], 400_000.).unwrap();
        assert_eq!(delta.x, delta.y);
        assert!((-84_000..=-82_842).contains(&delta.x));
    }
}
