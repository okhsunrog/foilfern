//! Exact clipping to a query box before building a boolean arrangement.
//!
//! Sutherland-Hodgman clipping retains the signed winding of each contour,
//! including holes and the cancelling boundary bridges of disconnected pieces.
//! The arrangement resolves those bridges; no rounded polygon is constructed.

use super::{Operand, Point, Region};
use clipper::PolyFillType;
use dashu_ratio::RBig;

/// The lower left and the upper right corner of a box in nanometres.
pub(crate) type IntBox = ((i64, i64), (i64, i64));

impl Region {
    /// The boxes of the contours which reach into the open `query` box, holes
    /// included. They are rounded outwards to nanometres.
    pub(crate) fn boxes_near(&self, query: &IntBox) -> Vec<IntBox> {
        let min = Point::from_nm(query.0.0, query.0.1);
        let max = Point::from_nm(query.1.0, query.1.1);
        let floor = |v: &RBig| i64::try_from(v.floor()).unwrap_or(i64::MIN);
        let ceil = |v: &RBig| i64::try_from(v.ceil()).unwrap_or(i64::MAX);
        self.path_bounds
            .iter()
            .filter(|(a, b)| a.x < max.x && min.x < b.x && a.y < max.y && min.y < b.y)
            .map(|(a, b)| ((floor(&a.x), floor(&a.y)), (ceil(&b.x), ceil(&b.y))))
            .collect()
    }

    /// Whether the region fills the box, as far as it can be told without
    /// an arrangement. `false` can also mean that a contour comes near.
    pub(crate) fn surely_covers(&self, min: &Point, max: &Point) -> bool {
        let clear = |a: &Point, b: &Point| {
            (a.x < min.x && b.x < min.x)
                || (a.x > max.x && b.x > max.x)
                || (a.y < min.y && b.y < min.y)
                || (a.y > max.y && b.y > max.y)
        };
        self.paths
            .iter()
            .zip(&self.path_bounds)
            .filter(|(_, (a, b))| !clear(a, b))
            .all(|(path, _)| {
                path.iter()
                    .zip(path.iter().cycle().skip(1))
                    .all(|(a, b)| clear(a, b))
            })
            && self.contains_strict(min)
    }

    pub(super) fn operand_within(&self, min: &Point, max: &Point) -> Operand {
        if self
            .bounds
            .as_ref()
            .is_some_and(|(a, b)| a.x >= min.x && a.y >= min.y && b.x <= max.x && b.y <= max.y)
        {
            return self.operand();
        }
        let mut paths = Vec::new();
        for (original, (a, b)) in self.paths.iter().zip(&self.path_bounds) {
            if a.x >= max.x || b.x <= min.x || a.y >= max.y || b.y <= min.y {
                continue;
            }
            let mut path = original.clone();
            for (x_axis, limit, lower, bound) in [
                (true, &min.x, true, &a.x),
                (true, &max.x, false, &b.x),
                (false, &min.y, true, &a.y),
                (false, &max.y, false, &b.y),
            ] {
                if (lower && bound >= limit) || (!lower && bound <= limit) {
                    continue;
                }

                let mut clipped = Vec::with_capacity(path.len());
                if let Some(mut prev) = path.last() {
                    let mut prev_coord = if x_axis { &prev.x } else { &prev.y };
                    let mut prev_inside = if lower {
                        prev_coord >= limit
                    } else {
                        prev_coord <= limit
                    };
                    for current in &path {
                        let current_coord = if x_axis { &current.x } else { &current.y };
                        let current_inside = if lower {
                            current_coord >= limit
                        } else {
                            current_coord <= limit
                        };
                        if prev_inside != current_inside {
                            let t = (limit - prev_coord) / (current_coord - prev_coord);
                            clipped.push(if x_axis {
                                Point::new(limit.clone(), &prev.y + (&current.y - &prev.y) * t)
                            } else {
                                Point::new(&prev.x + (&current.x - &prev.x) * t, limit.clone())
                            });
                        }
                        if current_inside {
                            clipped.push(current.clone());
                        }
                        prev = current;
                        prev_coord = current_coord;
                        prev_inside = current_inside;
                    }
                }
                clipped.dedup();
                path = clipped;
            }
            paths.push(path);
        }
        paths.retain(|p| p.len() >= 3);
        Operand {
            paths,
            fill: PolyFillType::NonZero,
        }
    }
}
