//! Lines beside the middle of a trunk, on the nodes of the grid.
//!
//! A line at a fixed distance from another one misses the nodes, and a search
//! would follow it in small steps. So a lane has one offset for the pieces
//! along the axes and another one for those at 45°, each a whole number of
//! grid lines. Both are at least as far apart as asked. The corners then lie
//! on nodes as well.
//! Original routing code, no LibrePCB counterpart.

use super::merge_collinear;
use crate::geometry::P;
use crate::grid::Grid;

/// Offset of a lane to the left of the middle, in grid lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Lane {
    /// Rows or columns.
    straight: i64,
    /// Diagonals. They are closer to each other by the square root of two.
    slanted: i64,
}

/// A grid line with its direction, and the value which its nodes share.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Rail {
    direction: (i64, i64),
    value: i64,
}

fn value((dx, dy): (i64, i64), (x, y): (i64, i64)) -> i64 {
    match (dx, dy) {
        (_, 0) => y,
        (0, _) => x,
        _ if dx == dy => x - y,
        _ => x + y,
    }
}

impl Rail {
    /// Nodes where a path along this rail goes over to the next one. Two
    /// diagonals can meet between the nodes, one step apart.
    fn meet(self, next: Self) -> Vec<(i64, i64)> {
        let (a, b) = (self.value, next.value);
        let kind = |rail: Self| match rail.direction {
            (_, 0) => 0,
            (0, _) => 1,
            (dx, dy) if dx == dy => 2,
            _ => 3,
        };
        let one = match (kind(self), kind(next)) {
            (0, 1) => (b, a),
            (1, 0) => (a, b),
            (0, 2) => (b + a, a),
            (2, 0) => (a + b, b),
            (0, 3) => (b - a, a),
            (3, 0) => (a - b, b),
            (1, 2) => (a, a - b),
            (2, 1) => (b, b - a),
            (1, 3) => (a, b - a),
            (3, 1) => (b, a - b),
            (2, 3) | (3, 2) => {
                let (down, up) = if kind(self) == 2 { (a, b) } else { (b, a) };
                let x = (down + up).div_euclid(2);
                let on = |rail: Self, x: i64| (x, if kind(rail) == 2 { x - down } else { up - x });
                if (down + up).rem_euclid(2) == 0 {
                    return vec![on(self, x)];
                }
                // One step in the direction which both share.
                let shared = self.direction.0 == next.direction.0;
                let first = if shared && self.direction.0 < 0 {
                    x + 1
                } else {
                    x
                };
                let second = if shared { 2 * x + 1 - first } else { first };
                return vec![on(self, first), on(next, second)];
            }
            _ => return Vec::new(),
        };
        vec![one]
    }
}

/// Lanes for lines with these distances between neighbors, the first one on
/// the left. `edges` are the half widths of the first and the last line. The
/// second value is the distance from the middle to the outer edges.
pub(super) fn side_by_side(steps: &[i64], edges: [i64; 2], pitch: i64) -> (Vec<Lane>, i64) {
    let slant = pitch as f64 * std::f64::consts::FRAC_1_SQRT_2;
    let place = |unit: f64| {
        let mut at = vec![0];
        for step in steps {
            let lines = (*step as f64 / unit - 1e-6).ceil() as i64;
            at.push(at[at.len() - 1] - lines);
        }
        let left = edges[0] as f64 / unit;
        let right = at[at.len() - 1] as f64 - edges[1] as f64 / unit;
        let middle = ((left + right) / 2.).round();
        let half = (left - middle).max(middle - right) * unit;
        let at: Vec<_> = at.iter().map(|lane| lane - middle as i64).collect();
        (at, half)
    };
    let (straight, half) = place(pitch as f64);
    let (slanted, slanted_half) = place(slant);
    let lanes = straight.into_iter().zip(slanted);
    let lanes = lanes.map(|(straight, slanted)| Lane { straight, slanted });
    (lanes.collect(), half.max(slanted_half).ceil() as i64)
}

/// The direction of the last piece of a path.
pub(super) fn last_direction(path: &[P]) -> Option<(i64, i64)> {
    let [.., from, to] = path else {
        return None;
    };
    Some(((to.x - from.x).signum(), (to.y - from.y).signum()))
}

/// Leads the end of a lane aside to a via, `left` grid lines to the left.
/// The last grid lines in front of the via are straight again. Vias need
/// more room than lines, so those of a bus stand in a row this way. False if
/// the last piece of the lane is too short.
pub(super) fn turn_out(lane: &mut Vec<P>, via: P, left: i64, straight: i64, pitch: i64) -> bool {
    let (Some((dx, dy)), Some(&corner)) = (last_direction(lane), lane.iter().nth_back(1)) else {
        return false;
    };
    let side = left.signum();
    let aside = if dx == 0 || dy == 0 {
        (dx - dy * side, dy + dx * side)
    } else if dx * dy * side > 0 {
        (0, dy)
    } else {
        (dx, 0)
    };
    let back = |p: P, (x, y): (i64, i64), count: i64| {
        P::new(p.x - x * count * pitch, p.y - y * count * pitch)
    };
    let end = back(via, (dx, dy), straight);
    let start = back(end, aside, left.abs());
    let (x, y) = (start.x - corner.x, start.y - corner.y);
    if dx * x + dy * y < 0 || dx * y != dy * x {
        return false;
    }
    lane.pop();
    lane.extend([start, end, via]);
    merge_collinear(lane);
    true
}

impl Lane {
    /// The lane beside a path of nodes with corners of 45° and 90°.
    pub(super) fn beside(self, path: &[P], grid: &Grid) -> Vec<P> {
        let node = |p: &P| ((p.x - grid.x0) / grid.pitch, (p.y - grid.y0) / grid.pitch);
        let nodes: Vec<_> = path.iter().map(node).collect();
        let (Some(&start), Some(&end)) = (nodes.first(), nodes.last()) else {
            return Vec::new();
        };
        let mut rails: Vec<_> = nodes
            .windows(2)
            .map(|ends| {
                let (from, to) = (ends[0], ends[1]);
                let direction = ((to.0 - from.0).signum(), (to.1 - from.1).signum());
                Rail {
                    direction,
                    value: value(direction, from) + self.shift(direction),
                }
            })
            .collect();
        let lane = loop {
            let (Some(&first), Some(&last)) = (rails.first(), rails.last()) else {
                return path.to_vec();
            };
            let mut lane = vec![vec![self.foot(start, first)]];
            lane.extend(rails.windows(2).map(|pair| pair[0].meet(pair[1])));
            lane.push(vec![self.foot(end, last)]);
            // On the inner side a short piece can turn around. The lane then
            // goes on from its neighbors directly.
            let turned = rails.iter().enumerate().position(|(i, rail)| {
                let (Some(from), Some(to)) = (lane[i].last(), lane[i + 1].first()) else {
                    return true;
                };
                let (dx, dy) = rail.direction;
                dx * (to.0 - from.0) + dy * (to.1 - from.1) < 0
            });
            match turned {
                Some(i) if rails.len() > 1 => rails.remove(i),
                _ => break lane,
            };
        };
        let point = |(x, y): (i64, i64)| P::new(grid.x0 + x * grid.pitch, grid.y0 + y * grid.pitch);
        let mut lane: Vec<_> = lane.into_iter().flatten().map(point).collect();
        lane.dedup();
        merge_collinear(&mut lane);
        lane
    }

    /// The node of the lane at the end of a path, and how many grid lines it
    /// lies to the left of another lane there.
    pub(super) fn end_of(self, path: &[P], beside: Self, grid: &Grid) -> Option<(P, i64)> {
        let direction = last_direction(path)?;
        let end = path.last()?;
        let end = (
            (end.x - grid.x0) / grid.pitch,
            (end.y - grid.y0) / grid.pitch,
        );
        let rail = Rail {
            direction,
            value: 0,
        };
        let (x, y) = self.foot(end, rail);
        let node = P::new(grid.x0 + x * grid.pitch, grid.y0 + y * grid.pitch);
        let left = if direction.0 == 0 || direction.1 == 0 {
            self.straight - beside.straight
        } else {
            self.slanted - beside.slanted
        };
        Some((node, left))
    }

    /// What the offset adds to the value of a rail with this direction.
    fn shift(self, direction: (i64, i64)) -> i64 {
        let (dx, dy) = direction;
        // The left is a quarter turn ahead.
        let left = (-dy, dx);
        if dx == 0 || dy == 0 {
            value(direction, left) * self.straight
        } else {
            value(direction, left) / 2 * self.slanted
        }
    }

    /// The node of the lane beside an end of the path.
    fn foot(self, (x, y): (i64, i64), rail: Rail) -> (i64, i64) {
        let (dx, dy) = rail.direction;
        if dx == 0 || dy == 0 {
            return (x - dy * self.straight, y + dx * self.straight);
        }
        // Half a diagonal step for each line, and the rest along the rail.
        let odd = self.slanted.rem_euclid(2);
        let half =
            |v: i64, side: i64, along: i64| v + (side * self.slanted + along * odd).div_euclid(2);
        (half(x, -dy, dx), half(y, dx, dy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: Grid = Grid {
        x0: -5_000,
        y0: -5_000,
        pitch: 100,
        nx: 100,
        ny: 100,
    };

    fn distance(p: P, a: P, b: P) -> f64 {
        crate::geometry::point_segment_distance(p, a, b)
    }

    /// Whether all points are nodes joined by lines of 45° or 90°.
    fn is_on_grid(line: &[P]) -> bool {
        let straight = |ends: &[P]| {
            let (dx, dy) = (ends[1].x - ends[0].x, ends[1].y - ends[0].y);
            dx == 0 || dy == 0 || dx.abs() == dy.abs()
        };
        line.iter().all(|p| GRID.cell_at(*p).is_some()) && line.windows(2).all(straight)
    }

    #[test]
    fn lanes_keep_their_distance_in_all_directions() {
        // All eight directions, turns to both sides, and a sharp zigzag.
        let path = [
            (0, 0),
            (1000, 0),
            (1500, 500),
            (1500, 1500),
            (1000, 2000),
            (-500, 2000),
            (-1000, 1500),
            (-1000, 1000),
            (-1500, 500),
            (-2000, 1000),
            (-2600, 400),
            (-2600, -1000),
            (-2000, -1600),
            (2000, -1600),
        ];
        let path = path.map(|(x, y)| P::new(x, y));
        let (lanes, half) = side_by_side(&[210, 170, 170], [50, 50], GRID.pitch);
        // 650 wide, and up to one grid line more for each distance.
        assert!((325..=475).contains(&half), "{half}");
        let lines: Vec<_> = lanes.iter().map(|lane| lane.beside(&path, &GRID)).collect();
        assert!(lines.iter().all(|line| is_on_grid(line)), "{lines:?}");
        for (pair, step) in lines.windows(2).zip([210., 170., 170.]) {
            for (from, to) in [(0, 1), (1, 0)] {
                for p in &pair[from] {
                    let near = pair[to]
                        .windows(2)
                        .map(|ends| distance(*p, ends[0], ends[1]));
                    let near = near.fold(f64::INFINITY, f64::min);
                    assert!(near >= step - 1., "{near} at {p:?} of {pair:?}");
                }
            }
        }
        for line in &lines {
            for p in line {
                let near = path.windows(2).map(|ends| distance(*p, ends[0], ends[1]));
                let near = near.fold(f64::INFINITY, f64::min);
                assert!(near <= half as f64 * 1.42, "{near} at {p:?}");
            }
        }
    }

    #[test]
    fn a_short_piece_disappears_on_the_inner_side() {
        let path = [(0, 0), (1000, 0), (1100, 100), (1100, 1000)].map(|(x, y)| P::new(x, y));
        let lane = Lane {
            straight: 4,
            slanted: 6,
        };
        let inner = lane.beside(&path, &GRID);
        assert_eq!(
            inner,
            [(0, 400), (700, 400), (700, 1000)].map(|(x, y)| P::new(x, y))
        );
        let outer = Lane {
            straight: -4,
            slanted: -6,
        };
        let outer = outer.beside(&path, &GRID);
        let expected = [(0, -400), (1200, -400), (1500, -100), (1500, 1000)];
        assert_eq!(outer, expected.map(|(x, y)| P::new(x, y)));
    }

    #[test]
    fn lanes_turn_out_to_a_row_of_vias() {
        for (dx, dy) in [(1, 0), (0, -1), (1, 1), (-1, 1), (1, -1), (-1, -1)] {
            let path = [P::new(0, 0), P::new(2000 * dx, 2000 * dy)];
            let (lanes, _) = side_by_side(&[200; 3], [50, 50], GRID.pitch);
            let (vias, _) = side_by_side(&[500; 3], [150, 150], GRID.pitch);
            let mut row = Vec::new();
            let mut lines = Vec::new();
            for (lane, via) in lanes.iter().zip(&vias) {
                let mut line = lane.beside(&path, &GRID);
                let (at, left) = via.end_of(&path, *lane, &GRID).unwrap();
                assert!(turn_out(&mut line, at, left, 2, GRID.pitch), "{line:?}");
                assert_eq!(line.last(), Some(&at));
                assert!(is_on_grid(&line) && line.len() <= 4, "{line:?}");
                assert_eq!(last_direction(&line), Some((dx, dy)));
                row.push(at);
                lines.push(line);
                // The end of the path is too close for a short lane.
                let mut short = lane.beside(&[path[1], P::new(2100 * dx, 2100 * dy)], &GRID);
                let (at, left) = via.end_of(&path, *lane, &GRID).unwrap();
                let from = short.clone();
                assert!(!turn_out(&mut short, at, left, 2, GRID.pitch) && short == from);
            }
            for i in 0..3 {
                assert!(distance(row[i], row[i + 1], row[i + 1]) >= 500., "{row:?}");
                // Vias and lines of the neighbors.
                for (via, line) in [(row[i], &lines[i + 1]), (row[i + 1], &lines[i])] {
                    let near = line.windows(2).map(|ends| distance(via, ends[0], ends[1]));
                    assert!(near.fold(f64::INFINITY, f64::min) >= 400., "{lines:?}");
                }
                for (a, b) in [(i, i + 1), (i + 1, i)] {
                    for p in &lines[a] {
                        let near = lines[b].windows(2).map(|e| distance(*p, e[0], e[1]));
                        assert!(near.fold(f64::INFINITY, f64::min) >= 199., "{lines:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn different_widths_get_different_distances() {
        // 0.8 mm beside 0.2 mm with 0.2 mm between them.
        let (lanes, half) = side_by_side(&[700_000], [400_000, 100_000], 100_000);
        assert_eq!(lanes[0].straight - lanes[1].straight, 7);
        assert_eq!(lanes[0].slanted - lanes[1].slanted, 10);
        // 1.2 mm in all, a little more on the diagonal.
        assert!((600_000..=640_000).contains(&half), "{half}");
        // The edges are as far from the middle, not the centers.
        assert_eq!((lanes[0].straight, lanes[1].straight), (2, -5));
    }
}
