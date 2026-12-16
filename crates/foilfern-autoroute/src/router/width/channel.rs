//! A short power launch may be pinched between two obstacles even though
//! there is room across the channel. Test a bounded monotone path with a
//! straight middle section between two 45 degree bends. Recover full rail
//! width as soon as the second obstacle clears.

use super::{NeckDown, P, PositiveLength, Router, Run, launch_widths, length};

impl Router<'_> {
    pub(super) fn through_channel(
        &self,
        run: &Run,
        next: &Run,
        net: u32,
        neck: NeckDown,
        stop: &dyn Fn() -> bool,
    ) -> Option<Vec<Run>> {
        let start = *run.points.first()?;
        let end = *next.points.last()?;
        let (dx, dy) = (end.x - start.x, end.y - start.y);
        let vertical = dy.abs() > dx.abs();
        let pos = |x: i64, y: i64| {
            let (x, y) = if vertical { (x, y) } else { (y, x) };
            P::new(start.x + dx.signum() * x, start.y + dy.signum() * y)
        };
        let (across, along) = (dx.abs().min(dy.abs()), dx.abs().max(dy.abs()));
        let normal = self.problem.rules.trace_width;
        let step = (normal.to_nm() / 4).max(1);
        let samples = |distance: i64| (distance / step).clamp(1, 32);
        let (nx, ny) = (samples(across), samples(along));
        if nx < 3 || ny < 3 {
            return None;
        }
        // No backtracking, no acute corners, and at most one rail
        // width of additional travel over the existing local connection.
        let limit = length(&run.points) + length(&next.points) + next.width.to_nm() as f64;
        for width in launch_widths(next.width, normal) {
            if width <= run.width {
                break;
            }
            let mut best = None;
            for j in 1..ny {
                if stop() {
                    return None;
                }
                let y = along / ny * j;
                for u in 1..nx - 1 {
                    let x1 = across / nx * u;
                    if y - x1 < step {
                        continue;
                    }
                    for v in u + 1..nx {
                        let x2 = across / nx * v;
                        let y2 = y + across - x2;
                        if along - y2 < step {
                            continue;
                        }
                        let points = [
                            start,
                            pos(0, y - x1),
                            pos(x1, y),
                            pos(x2, y),
                            pos(across, y2),
                            end,
                        ];
                        let total = length(&points);
                        if total > limit {
                            continue;
                        }
                        let trial = Run {
                            width,
                            layer: run.layer,
                            points: points.to_vec(),
                        };
                        if !self.fits_run(&trial, net) {
                            continue;
                        }
                        let (length_narrow, runs) = if width == next.width {
                            (0.0, vec![trial])
                        } else if let Some((short, wide)) =
                            self.rail_transition(&trial, next.width, net, step)
                        {
                            (length(&short.points), vec![short, wide])
                        } else {
                            continue;
                        };
                        if length_narrow > neck.max_length.to_nm() as f64 {
                            continue;
                        }
                        let cost = (total + length_narrow).round() as i64;
                        if best.as_ref().is_none_or(|(c, _)| cost < *c) {
                            best = Some((cost, runs));
                        }
                    }
                }
            }
            if let Some((_, runs)) = best {
                return Some(runs);
            }
        }
        None
    }

    /// Grow the full-width tail towards the pad, checking the rounded
    /// end of the wider copper at every transition. Both pieces share
    /// the very same point, including on diagonals.
    fn rail_transition(
        &self,
        path: &Run,
        width: PositiveLength,
        net: u32,
        step: i64,
    ) -> Option<(Run, Run)> {
        let points = &path.points;
        for i in (0..points.len() - 1).rev() {
            let (a, b) = (points[i], points[i + 1]);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let span = dx.abs().max(dy.abs());
            let mut wide = Run {
                width,
                layer: path.layer,
                points: points[i..].to_vec(),
            };
            if self.fits_run(&wide, net) {
                continue;
            }
            for offset in 1..=(span / step).min(32) {
                let t = step * offset;
                let split = P::new(a.x + dx.signum() * t, a.y + dy.signum() * t);
                if split == b && wide.points.len() == 2 {
                    break;
                }
                wide.points[0] = split;
                if self.fits_run(&wide, net) {
                    wide.points.dedup();
                    let mut short = Run {
                        width: path.width,
                        layer: path.layer,
                        points: points[..=i].to_vec(),
                    };
                    short.points.push(split);
                    return Some((short, wide));
                }
            }
            // The following bend can still be the width change if the
            // segment length is not an integral number of steps.
            if i + 2 < points.len() {
                let short = Run {
                    width: path.width,
                    layer: path.layer,
                    points: points[..=i + 1].to_vec(),
                };
                wide.points.remove(0);
                return Some((short, wide));
            }
            return None;
        }
        None
    }
}
