//! Straight launches from elongated surface lands. The long axis is a
//! preference. Existing access points remain available when a channel
//! bends, a nearby pad blocks the preferred way out, or the pad is rotated.
//! No upstream counterpart.

use std::collections::BTreeSet;

use foilfern_core::types::Length;

use super::{Core, Ep, P, Router, Run, core_of, escape_elbows, is_octilinear, merge_collinear};
use crate::problem::TerminalId;

/// Up to two grid lanes per end. Start in the centre of the land, keep
/// the first bend beyond the copper edge, then meet the grid at 45°.
/// Only bias the initial search for genuinely slender lands. Broader
/// pads can still get a straight departure during final refinement.
pub(super) fn lanes(
    core: &Core,
    radius: i64,
    start: P,
    half: i64,
    pitch: i64,
) -> Vec<(P, Option<P>)> {
    let (a, b) = core.bounds();
    let w = b.x - a.x + 2 * radius;
    let h = b.y - a.y + 2 * radius;
    if w.min(h) <= 0 || w.max(h) < w.min(h) * 4 {
        return Vec::new();
    }
    // The local u direction is the longer dimension. The grid origin
    // is always an integral multiple of its pitch on both axes.
    let map = |p: P| if w >= h { p } else { P::new(p.y, p.x) };
    let (a, b, s) = (map(a), map(b), map(start));
    let mut exits = Vec::with_capacity(4);
    let lane = s.y.div_euclid(pitch) * pitch;
    for v in [lane, lane + pitch] {
        let offset = (v - s.y).abs();
        if offset >= pitch {
            continue;
        }
        for (edge, direction) in [(a.x - radius, -1), (b.x + radius, 1)] {
            let target = edge + direction * (half + offset);
            let u = if direction > 0 {
                -(-target).div_euclid(pitch) * pitch
            } else {
                target.div_euclid(pitch) * pitch
            };
            let bend = u - direction * offset;
            if (bend - s.x) * direction <= 0 {
                continue;
            }
            exits.push((
                map(P::new(u, v)),
                (offset > 0).then(|| map(P::new(bend, s.y))),
            ));
        }
    }
    exits
}

impl Router<'_> {
    /// Preserve branch taps and every via. Update the obstacle index
    /// after each change so later refinements must clear the new copper.
    /// No more searches can consult the raster after this point.
    pub(super) fn straighten_launches(&mut self, stop: &dyn Fn() -> bool) {
        let attached: BTreeSet<_> = self
            .routes
            .iter()
            .flatten()
            .flat_map(|r| [r.start, r.end])
            .filter_map(|ep| match ep {
                Ep::Route {
                    route,
                    layer: Some(_),
                    ..
                } => Some(route),
                _ => None,
            })
            .collect();
        for id in 0..self.routes.len() {
            if stop() {
                return;
            }
            if attached.contains(&id)
                || self.routes[id]
                    .as_ref()
                    .is_some_and(|r| self.paired(r.net) || self.reference_signal(r.net))
            {
                continue;
            }
            let Some(mut route) = self.routes[id].take() else {
                continue;
            };
            let mut changed = false;
            for (ep, front) in [(route.start, true), (route.end, false)] {
                let Ep::Terminal(t, stub) = ep else { continue };
                if stub.neck_width.is_some() || !self.problem.pad_terminals.contains(&TerminalId(t))
                {
                    continue;
                }
                let run = if front {
                    route.runs.first_mut()
                } else {
                    route.runs.last_mut()
                };
                let Some(run) = run else { continue };
                if !front {
                    run.points.reverse();
                }
                if self.improve_launch(run, t, route.net) {
                    self.stats.straightened_launches += 1;
                    changed = true;
                }
                if !front {
                    run.points.reverse();
                }
            }
            if changed {
                for item in route.items.drain(..) {
                    self.items.remove(item);
                }
                for item in self.route_items(id, route.net, &route.runs, &route.vias) {
                    route.items.push(self.items.insert(item));
                }
            }
            self.routes[id] = Some(route);
        }
    }

    fn improve_launch(&self, run: &mut Run, t: usize, net: u32) -> bool {
        let terminal = &self.problem.terminals[t];
        let pos = P::from(terminal.position);
        let points = &run.points;
        if points.len() < 3 || points[0] != pos {
            return false;
        }
        let (core, radius) = core_of(&terminal.shape);
        let (lo, hi) = core.bounds();
        let diameter = (radius * 2.) as i64;
        let (w, h) = (hi.x - lo.x + diameter, hi.y - lo.y + diameter);
        let direction_ok = |p: P| {
            if w.min(h) > 0 && w.max(h) * 4 >= w.min(h) * 5 {
                if w >= h { p.y == pos.y } else { p.x == pos.x }
            } else {
                is_octilinear(pos, p)
            }
        };
        if direction_ok(points[1]) {
            return false;
        }
        let distance = |a: P, b: P| {
            let x = (b.x - a.x) as f64;
            let y = (b.y - a.y) as f64;
            (x * x + y * y).sqrt()
        };
        let clear = |a, b| self.check_segment_strict(a, b, run.layer, net, run.half_width());
        // Remove a short, arbitrary-angle landing. Keep both anchors
        // fixed, never add a bend, and allow at most half a pitch of
        // additional travel to align a lead with the grid.
        for j in (2..=3.min(points.len() - 1)).rev() {
            let end = points[j];
            if end == pos {
                continue;
            }
            let limit = points[..=j]
                .windows(2)
                .map(|p| distance(p[0], p[1]))
                .sum::<f64>()
                + self.grid.pitch as f64 / 2.;
            for bend in escape_elbows(pos, end) {
                let first = if bend == pos { end } else { bend };
                let last = if bend == end { pos } else { bend };
                if !direction_ok(first)
                    || distance(pos, bend) + distance(bend, end) > limit
                    || points.get(j + 1).is_some_and(|&p| turns_back(last, end, p))
                    || [self.problem.region, self.net_region(net)]
                        .into_iter()
                        .flatten()
                        .any(|r| !r.contains(bend.to_point(), Length::new(run.half_width() + 1)))
                    || (bend != pos && !clear(pos, bend))
                    || (bend != end && !clear(bend, end))
                {
                    continue;
                }
                run.points
                    .splice(1..j, (bend != pos && bend != end).then_some(bend));
                merge_collinear(&mut run.points);
                return true;
            }
        }
        false
    }
}

fn turns_back(a: P, b: P, c: P) -> bool {
    i128::from(b.x - a.x) * i128::from(c.x - b.x) + i128::from(b.y - a.y) * i128::from(c.y - b.y)
        < 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LayerScope, RoutingProblem, RoutingRules, Shape, Terminal};
    use foilfern_core::types::{Layer, Point, PositiveLength, Uuid};

    #[test]
    fn an_off_grid_finger_turns_only_beyond_its_edge_on_both_axes() {
        for vertical in [false, true] {
            let map = |x, y| if vertical { P::new(y, x) } else { P::new(x, y) };
            let start = map(-170, -30);
            let shape = Core::Polygon(vec![
                map(-970, -180),
                map(630, -180),
                map(630, 120),
                map(-970, 120),
            ]);
            let exits = lanes(&shape, 0, start, 100, 100);
            assert_eq!(exits.len(), 4);
            for (p, elbow) in exits {
                assert_eq!((p.x % 100, p.y % 100), (0, 0));
                let bend = elbow.unwrap();
                assert!(is_octilinear(start, bend));
                assert!(is_octilinear(bend, p));
                let u = map(bend.x, bend.y);
                assert!(u.x <= -1070 || u.x >= 730);
                assert_eq!(u.y, -30);
            }
        }
        assert!(lanes(&Core::Point(P::new(0, 0)), 200, P::new(0, 0), 100, 100).is_empty());
    }

    #[test]
    fn final_alignment_stops_at_branches_and_preserves_endpoints() {
        let pos = |x, y| Point::from_nm(x, y);
        let width = PositiveLength::new(Length::new(200_000)).unwrap();
        let mut p = RoutingProblem::new(
            vec![vec![
                pos(0, 0),
                pos(8_000_000, 0),
                pos(8_000_000, 6_000_000),
                pos(0, 6_000_000),
            ]],
            vec![Layer::TOP_COPPER],
            RoutingRules {
                trace_width: width,
                negotiated: true,
                ..Default::default()
            },
        );
        let net = Uuid::new_random();
        let points = [
            pos(1_025_000, 3_025_000),
            pos(5_000_000, 3_000_000),
            pos(3_000_000, 5_000_000),
        ];
        let [a, b, c] = points.map(|position| {
            let t = p.add_terminal(Terminal {
                net,
                position,
                layers: LayerScope::All,
                shape: Shape::rect(position, Length::new(1_200_000), Length::new(300_000)),
                clearance: None,
            });
            p.pad_terminals.insert(t);
            t
        });
        p.connect(a, b);
        p.connect(b, c);
        let mut r = Router::new(&p).unwrap();
        let tap = P::new(3_000_000, 3_000_000);
        let source = vec![
            points[0].into(),
            P::new(1_400_000, 3_000_000),
            points[1].into(),
        ];
        let path = Run {
            points: source.clone(),
            layer: 0,
            width,
        };
        let terminal = |index| Ep::Terminal(index, Default::default());
        r.commit(0, vec![path], vec![], terminal(a.0), terminal(b.0));
        let mut independent = r.routes[0].as_ref().unwrap().runs[0].clone();
        assert!(r.improve_launch(&mut independent, a.0, 0));
        assert_eq!(independent.points.first(), source.first());
        assert_eq!(independent.points.last(), source.last());
        assert_eq!(independent.points[1].y, source[0].y);
        assert!(
            independent
                .points
                .windows(2)
                .all(|p| is_octilinear(p[0], p[1]))
        );
        r.commit(
            1,
            vec![Run {
                points: vec![tap, points[2].into()],
                layer: 0,
                width,
            }],
            vec![],
            Ep::Route {
                route: 0,
                layer: Some(0),
                p: tap,
            },
            terminal(c.0),
        );
        r.straighten_launches(&|| false);
        assert_eq!(r.routes[0].as_ref().unwrap().runs[0].points, source);
    }
}
