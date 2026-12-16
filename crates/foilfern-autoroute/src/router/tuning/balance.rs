//! Correct unequal breakout lengths next to a via without changing the
//! parallel trunk. Use one bounded, chamfered excursion, with the turn
//! on the shorter path. Do not put an accordion on the shared diagonal.

use super::{Context, P, PairMeasure, Path, path_length, projections};
use crate::geometry::segment_segment_distance;

/// Minimize the worse of the main section and the complete two trees.
/// If those disagree on which lane is longer, adding copper cannot help
/// both. Keep a minimum significant improvement of one trace width.
fn target(m: PairMeasure) -> Option<(usize, i64)> {
    let [a, b] = m.lengths_nm;
    let [u, v] = m.section_nm;
    if u == 0 || v == 0 || (a - b).signum() != (u - v).signum() {
        return None;
    }
    let whole = a.abs_diff(b);
    let trunk = u.abs_diff(v);
    let balance = whole.midpoint(trunk);
    if balance >= whole.min(trunk).saturating_mul(2) {
        return None;
    }
    Some((usize::from(b < a), balance as i64))
}

/// In local coordinates the via is the origin and the old lead the X
/// axis. Three chamfers replace 6*k of Manhattan distance by 3*sqrt(2)*k.
/// The last chamfer rejoins the old lead on its original line.
fn excursion(a: P, b: P, side: i64, k: i64, add: i64, run: i64) -> Option<[P; 5]> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    if (dx == 0) == (dy == 0) {
        return None;
    }
    let span = dx.abs().max(dy.abs());
    let h = (add as f64 / 2.0 + (3.0 - 1.5 * std::f64::consts::SQRT_2) * k as f64).round() as i64;
    if run > span || run < 4 * k || h < 2 * k || (run < span && span - run < k / 2) {
        return None;
    }
    let map = |x: i64, y: i64| {
        let (u, v) = (dx.signum(), dy.signum());
        P::new(a.x + u * x - v * y * side, a.y + v * x + u * y * side)
    };
    Some([
        map(0, h - k),
        map(k, h),
        map(run - 2 * k, h),
        map(run - k, h - k),
        map(run - k, k),
    ])
}

fn trial(path: &Path, reverse: bool, bends: [P; 5], run: i64) -> Option<Path> {
    let mut points = path.points.clone();
    if reverse {
        points.reverse();
    }
    let a = points[0];
    let b = points[1];
    let join = P::new(
        a.x + (b.x - a.x).signum() * run,
        a.y + (b.y - a.y).signum() * run,
    );
    points.splice(1..1, bends.into_iter().chain((join != b).then_some(join)));
    // Keep the original joint at the start of the parallel section,
    // including when it becomes collinear with the last chamfer.
    let d = |a: P, b: P| ((b.x - a.x).signum(), (b.y - a.y).signum());
    let can_turn = |p: &[P]| {
        let (x, y) = d(p[0], p[1]);
        let (u, v) = d(p[1], p[2]);
        x * u + y * v > 0
    };
    if points.windows(3).take(6).any(|p| !can_turn(p)) {
        return None;
    }
    // No tight same-net folds on either leg. Consecutive chamfers can
    // be closer than this, but remote parts of the path may not touch.
    for (i, p) in points.windows(2).take(6).enumerate() {
        let (x, y) = d(p[0], p[1]);
        if points.windows(2).skip(i + 3).any(|q| {
            let (u, v) = d(q[0], q[1]);
            x * u + y * v <= 0
                && segment_segment_distance(p[0], p[1], q[0], q[1])
                    < 2.0 * path.width.to_nm() as f64
        }) {
            return None;
        }
    }
    if reverse {
        points.reverse();
    }
    Some(Path {
        points,
        ..path.clone()
    })
}

impl Context<'_, '_> {
    pub(super) fn balance(&self, paths: &mut [Path], state: PairMeasure, stop: &dyn Fn() -> bool) {
        let Some((lane, add)) = target(state) else {
            return;
        };
        let mut best = None;
        for (i, path) in paths.iter().enumerate() {
            if path.lane != lane || !path.section || !path.vias.iter().any(|&v| v) || !path.editable
            {
                continue;
            }
            let step = path.width.to_nm();
            // The correction is local. Large topological detours call
            // for a different route, not a compensating loop.
            if add < step || add > step * 14 || add > state.lengths_nm[lane] / 5 {
                continue;
            }
            let old = path_length(&path.points);
            let aligned = projections(path, paths, self.gap);
            let reference = |p: &Path| {
                self.router
                    .reference_cost(self.nets[lane])
                    .map_or(0, |c| c.trace_nm(p.layer, &p.points))
            };
            let original_cost = reference(path);
            for end in 0..2 {
                if !path.vias[end] {
                    continue;
                }
                let n = path.points.len();
                let (a, b) = if end == 0 {
                    (path.points[0], path.points[1])
                } else {
                    (path.points[n - 1], path.points[n - 2])
                };
                let span = (b.x - a.x).abs().max((b.y - a.y).abs());
                if span < 3 * step {
                    continue;
                }
                for k in [step, 3 * step / 4, step / 2] {
                    let travel = (span.min(10 * step) - 3 * step).max(0);
                    for frac in [8, 6, 4, 2, 0] {
                        let run = 3 * step + travel * frac / 8;
                        // Space opposite legs by at least the requested
                        // pair pitch and a further half track.
                        if run - k < (step * 3 / 2 + self.gap).max(step * 3) {
                            continue;
                        }
                        for side in [-1, 1] {
                            if stop() {
                                return;
                            }
                            let Some(bends) = excursion(a, b, side, k, add, run) else {
                                continue;
                            };
                            let Some(trial) = trial(path, end == 1, bends, run) else {
                                continue;
                            };
                            if !self.clear(paths, i, &trial) {
                                continue;
                            }
                            let actual = path_length(&trial.points) - old;
                            if actual.abs_diff(add) > 8
                                || projections(&trial, paths, self.gap) < aligned
                            {
                                continue;
                            }
                            let cost = reference(&trial).saturating_sub(original_cost);
                            // Prefer broad corners, well separated legs
                            // and fewer bends when the reference is equal.
                            let score = (cost, -k, -run, trial.points.len());
                            if best.as_ref().is_none_or(|(s, _, _)| score < *s) {
                                best = Some((score, i, trial));
                            }
                        }
                    }
                }
            }
        }
        if let Some((_, i, path)) = best {
            paths[i] = path;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn balance_accounts_for_both_breakouts_and_branches() {
        let m = |lengths_nm, section_nm| PairMeasure {
            lengths_nm,
            section_nm,
            parallel_nm: 0,
        };
        assert_eq!(target(m([100, 96], [80, 78])), Some((1, 3)));
        assert_eq!(target(m([96, 100], [78, 80])), Some((0, 3)));
        assert_eq!(target(m([100, 96], [78, 80])), None);
        assert_eq!(target(m([100, 96], [81, 80])), None);
        assert_eq!(target(m([100, 100], [90, 90])), None);
    }
    #[test]
    fn added_length_is_independent_of_orientation_and_side() {
        let a = P::new(1_000_000, 1_000_000);
        for b in [
            P::new(1_800_000, a.y),
            P::new(200_000, a.y),
            P::new(a.x, 1_800_000),
            P::new(a.x, 200_000),
        ] {
            for side in [-1, 1] {
                for add in [700_000, 1_323_145, 2_000_000] {
                    let mut points = vec![a];
                    points.extend(excursion(a, b, side, 200_000, add, 800_000).unwrap());
                    points.push(b);
                    assert!(path_length(&points).abs_diff(800_000 + add) <= 6);
                }
            }
        }
    }
}
