//! Recover width on generated pad launches after the other routes are
//! fixed. Reuse the exact clearance index and check all paths again.
//! No upstream counterpart.

use std::collections::BTreeMap;

use foilfern_core::types::{Length, PositiveLength};

use super::directed::turns_back;
use super::{Ep, P, RouteState, Router, Run, escape_elbows, merge_collinear};
use crate::NeckDown;
use crate::geometry::point_on_segment;

mod channel;

impl Router<'_> {
    pub(super) fn restore_widths(&mut self, stop: &dyn Fn() -> bool) {
        let rules = &self.problem.rules;
        if rules.neck_downs.is_empty() || self.problem.region.is_some() {
            return;
        }
        let mut taps = BTreeMap::<_, Vec<_>>::new();
        for r in self.routes.iter().flatten() {
            for ep in [r.start, r.end] {
                if let Ep::Route {
                    route,
                    layer: Some(layer),
                    p,
                } = ep
                {
                    taps.entry(route).or_default().push((layer, p));
                }
            }
        }
        for id in 0..self.routes.len() {
            if stop() {
                return;
            }
            let Some(route) = &self.routes[id] else {
                continue;
            };
            let net = route.net;
            let name = self.nets[net as usize];
            let Some(&neck) = rules.neck_downs.get(&name) else {
                continue;
            };
            if self.net_region(net).is_some()
                || self.paired(net)
                || !route.runs.iter().any(|r| r.width == neck.width)
            {
                continue;
            }
            let Some(mut route) = self.routes[id].take() else {
                continue;
            };
            let mut changed = false;
            for (endpoint, at_end) in [(route.start, false), (route.end, true)] {
                if !matches!(endpoint, Ep::Terminal(..)) {
                    continue;
                }
                // Orient the launch from the terminal to the trunk.
                if at_end {
                    reverse(&mut route.runs);
                }
                changed |= self.restore_launch(
                    &mut route,
                    neck,
                    taps.get(&id).map_or(&[], Vec::as_slice),
                    stop,
                );
                if at_end {
                    reverse(&mut route.runs);
                }
            }
            if changed {
                self.reindex_route(id, &mut route);
            }
            self.routes[id] = Some(route);
        }
    }

    fn fits_run(&self, run: &Run, net: u32) -> bool {
        let radius = run.width.to_nm() / 2 + run.width.to_nm() % 2;
        run.points
            .windows(2)
            .all(|p| self.check_segment_strict(p[0], p[1], run.layer, net, radius))
            && !self
                .vacant_masks
                .iter()
                .any(|w| self.exposes(w, std::slice::from_ref(run), &[]))
    }

    fn restore_launch(
        &self,
        route: &mut RouteState,
        neck: NeckDown,
        taps: &[(usize, P)],
        stop: &dyn Fn() -> bool,
    ) -> bool {
        let net = route.net;
        let nominal = self.width_of(net);
        let Some(run) = route.runs.first() else {
            return false;
        };
        if run.width != neck.width || run.width >= nominal || stop() {
            return false;
        }
        // A branch on another layer or on the far side of a via must
        // not freeze this launch. Never move a trace carrying a tap.
        let free = |r: &Run| {
            !self.reference_signal(net)
                && !taps.iter().any(|&(layer, at)| {
                    layer == r.layer
                        && r.points
                            .windows(2)
                            .any(|p| point_on_segment(at, p[0], p[1]))
                })
        };
        let movable = free(run);
        let next = route
            .runs
            .get(1)
            .filter(|n| n.layer == run.layer && n.points.first() == run.points.last());
        let mut paths = vec![run.points.clone()];
        if movable {
            for path in alternate_launches(&run.points) {
                if path != run.points
                    && !next
                        .and_then(|n| n.points.get(1))
                        .is_some_and(|&p| turns_back(path[path.len() - 2], path[path.len() - 1], p))
                {
                    paths.push(path);
                }
            }
        }
        for width in launch_widths(nominal, self.problem.rules.trace_width) {
            if width <= run.width || stop() {
                break;
            }
            for points in &paths {
                let trial = Run {
                    width,
                    points: points.clone(),
                    layer: run.layer,
                };
                if self.fits_run(&trial, net) {
                    route.runs[0] = trial;
                    return true;
                }
            }
            if width == nominal
                && movable
                && let Some(n) = next.filter(|n| n.width == nominal && free(n))
                && let Some(replacement) = self.widen_to_trunk(run, n, net, neck, stop)
            {
                route.runs.splice(..2, replacement);
                return true;
            }
        }
        false
    }

    /// The neck can end just inside a blocked corridor. Look past the
    /// width change, leaving vias, layers and the far end of the trunk fixed.
    fn widen_to_trunk(
        &self,
        run: &Run,
        next: &Run,
        net: u32,
        neck: NeckDown,
        stop: &dyn Fn() -> bool,
    ) -> Option<Vec<Run>> {
        let a = run.points[0];
        let mut limit = length(&run.points);
        let mut best = None;
        let mut channel = None;
        for i in 1..next.points.len().min(5) {
            let b = next.points[i];
            limit += length(&next.points[i - 1..=i]);
            if limit > 2.0 * neck.max_length.to_nm() as f64 {
                break;
            }
            if stop() {
                return None;
            }
            if a == b {
                continue;
            }
            let [early, late] = escape_elbows(a, b);
            for bend in [late, early] {
                let mut points = vec![a, bend, b];
                points.dedup();
                if length(&points) > limit + 0.5
                    || next
                        .points
                        .get(i + 1)
                        .is_some_and(|&p| turns_back(points[points.len() - 2], b, p))
                {
                    continue;
                }
                let mut trial = Run {
                    width: next.width,
                    layer: run.layer,
                    points,
                };
                if self.fits_run(&trial, net) {
                    trial.points.extend_from_slice(&next.points[i + 1..]);
                    merge_collinear(&mut trial.points);
                    best = Some(vec![trial]);
                    break;
                }
            }
            if i + 1 == next.points.len()
                && best.is_none()
                && next.width > self.problem.rules.trace_width
            {
                channel = self.through_channel(run, next, net, neck, stop);
            }
        }
        best.or(channel)
    }
}

fn reverse(runs: &mut [Run]) {
    runs.reverse();
    for run in runs {
        run.points.reverse();
    }
}

pub(super) fn length(points: &[P]) -> f64 {
    points
        .windows(2)
        .map(|p| {
            let dx = (p[1].x - p[0].x) as f64;
            let dy = (p[1].y - p[0].y) as f64;
            (dx * dx + dy * dy).sqrt()
        })
        .sum()
}

/// Restore the class width first. For wide rails try intermediate
/// widths in quarter-trace increments down to the normal board width.
pub(super) fn launch_widths(
    nominal: PositiveLength,
    normal: PositiveLength,
) -> impl Iterator<Item = PositiveLength> {
    let base = nominal.min(normal).to_nm();
    let step = (base / 4).max(1);
    let steps = ((nominal.to_nm() - base) / step).min(16);
    std::iter::once(nominal).chain(
        (0..=steps)
            .rev()
            .filter_map(move |i| PositiveLength::new(Length::new(base + i * step)).ok())
            .filter(move |&w| w < nominal),
    )
}

/// A straight run plus one diagonal has a whole family of equal-length
/// paths. Slide the diagonal past the neighboring pad before giving up on
/// the requested width. Do not lengthen arbitrary-angle direct launches.
fn alternate_launches(points: &[P]) -> Vec<Vec<P>> {
    let &[a, bend, b] = points else {
        return Vec::new();
    };
    let [early, late] = escape_elbows(a, b);
    if ![early, late].contains(&bend) || late == a || early == a {
        return Vec::new();
    }
    let dx = late.x - a.x;
    let dy = late.y - a.y;
    // Keep integer nanometre coordinates. The two translated corners
    // use exactly the same offset, so diagonal and axial slopes are exact.
    let mut paths = Vec::with_capacity(9);
    for i in [8, 0, 4, 6, 2, 7, 5, 3, 1] {
        let offset = |span: i64| (i128::from(span) * i / 8) as i64;
        let shift = |p: P| P::new(p.x + offset(dx), p.y + offset(dy));
        let mut path = vec![a, shift(a), shift(early), b];
        merge_collinear(&mut path);
        paths.push(path);
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::{Ep, PadStub};
    use crate::{LayerScope, NeckDown, RoutingProblem, RoutingRules, Shape, Terminal};
    use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};

    fn width(nm: i64) -> PositiveLength {
        PositiveLength::new(Length::new(nm)).unwrap()
    }

    #[test]
    fn slide_the_exit_diagonal_only_when_the_launch_has_no_taps() {
        let p = Point::from_nm;
        let mut problem = RoutingProblem::new(
            vec![vec![
                p(0, 0),
                p(6_000_000, 0),
                p(6_000_000, 5_000_000),
                p(0, 5_000_000),
            ]],
            vec![Layer::TOP_COPPER],
            RoutingRules {
                clearance: Length::new(150_000),
                trace_width: width(200_000),
                ..Default::default()
            },
        );
        let net = Uuid::new_random();
        problem.rules.neck_downs.insert(
            net,
            NeckDown {
                width: width(150_000),
                max_length: width(1_500_000),
            },
        );
        let points = [
            p(2_000_000, 2_000_000),
            p(3_200_000, 2_150_000),
            p(2_500_000, 1_000_000),
        ];
        let [a, b, c] = points.map(|position| {
            problem.add_terminal(Terminal {
                net,
                position,
                layers: LayerScope::All,
                shape: Shape::Circle {
                    center: position,
                    diameter: width(250_000),
                },
                clearance: None,
            })
        });
        problem.connect(a, b);
        problem.connect(a, c);
        // Early diagonal passes 0.235 mm from the neighboring pad. A
        // 0.15 mm line fits. A 0.20 mm one needs a different path.
        problem.add_obstacle(crate::Obstacle::keepout(
            Shape::rect(
                p(2_000_000, 2_510_000),
                Length::new(800_000),
                Length::new(250_000),
            ),
            LayerScope::All,
        ));
        let source = vec![
            points[0].into(),
            P::new(2_150_000, 2_150_000),
            points[1].into(),
        ];
        let terminal = |index| Ep::Terminal(index, Default::default());
        let stub = Run {
            points: source.clone(),
            layer: 0,
            width: width(150_000),
        };
        for tapped in [true, false] {
            let mut r = Router::new(&problem).unwrap();
            r.commit(0, vec![stub.clone()], vec![], terminal(a.0), terminal(b.0));
            if tapped {
                let tap = P::new(2_500_000, 2_150_000);
                r.commit(
                    1,
                    vec![Run {
                        points: vec![tap, points[2].into()],
                        layer: 0,
                        width: width(200_000),
                    }],
                    vec![],
                    Ep::Route {
                        route: 0,
                        layer: Some(0),
                        p: tap,
                    },
                    terminal(c.0),
                );
            }
            r.restore_widths(&|| false);
            let result = &r.routes[0].as_ref().unwrap().runs[0];
            if tapped {
                assert_eq!(result.points, source);
                assert_eq!(result.width, stub.width);
            } else {
                assert_eq!(
                    result.points,
                    [
                        points[0].into(),
                        P::new(3_050_000, 2_000_000),
                        points[1].into()
                    ]
                );
                assert_eq!(result.width, width(200_000));
            }
        }
    }

    #[test]
    fn short_rail_recovers_width_between_a_via_and_a_pad_in_both_directions() {
        let board = |x, y| Point::from_nm(x, y);
        let mut p = RoutingProblem::new(
            vec![vec![
                board(0, 0),
                board(6_000_000, 0),
                board(6_000_000, 6_000_000),
                board(0, 6_000_000),
            ]],
            vec![Layer::TOP_COPPER],
            RoutingRules {
                clearance: Length::new(150_000),
                copper_margin: Length::new(10_000),
                trace_width: width(200_000),
                ..Default::default()
            },
        );
        let at = |x: i64, y: i64| Point::from_nm(2_000_000 + x, 2_000_000 + y);
        let net = Uuid::new_random();
        let neck = NeckDown {
            width: width(150_000),
            max_length: width(1_500_000),
        };
        p.rules.neck_downs.insert(net, neck);
        p.rules.net_trace_widths.insert(net, width(400_000));
        let [a, b] = [at(0, 0), at(950_000, 1_437_500)].map(|position| {
            p.add_terminal(Terminal {
                net,
                position,
                layers: LayerScope::All,
                shape: Shape::Circle {
                    center: position,
                    diameter: width(250_000),
                },
                clearance: None,
            })
        });
        p.connect(a, b);
        for obstacle in [
            Shape::rect(at(500_000, 0), Length::new(250_000), Length::new(675_000)),
            Shape::Circle {
                center: at(200_000, 1_257_500),
                diameter: width(600_000),
            },
        ] {
            p.add_obstacle(crate::Obstacle::keepout(obstacle, LayerScope::All));
        }
        let short = Run {
            width: neck.width,
            layer: 0,
            points: vec![
                at(0, 0).into(),
                at(0, 287_500).into(),
                at(850_000, 1_137_500).into(),
            ],
        };
        let long = Run {
            width: width(400_000),
            layer: 0,
            points: vec![
                at(850_000, 1_137_500).into(),
                at(950_000, 1_237_500).into(),
                at(950_000, 1_437_500).into(),
            ],
        };
        let terminal = |index| Ep::Terminal(index, Default::default());
        for backwards in [true, false] {
            let mut r = Router::new(&p).unwrap();
            let mut runs = vec![short.clone(), long.clone()];
            let mut pins = [terminal(a.0), terminal(b.0)];
            if backwards {
                reverse(&mut runs);
                pins.reverse();
            }
            r.commit(0, runs, vec![], pins[0], pins[1]);
            assert!(
                r.through_channel(&short, &long, 0, neck, &|| true)
                    .is_none()
            );
            assert!(
                r.through_channel(
                    &short,
                    &long,
                    0,
                    NeckDown {
                        max_length: width(300_000),
                        ..neck
                    },
                    &|| false
                )
                .is_none()
            );
            r.restore_widths(&|| false);
            let mut runs = r.routes[0].as_ref().unwrap().runs.clone();
            if backwards {
                reverse(&mut runs);
            }
            assert_eq!(runs.len(), 2);
            assert!(runs[0].width >= width(200_000), "{runs:?}");
            assert_eq!(runs[1].width, long.width);
            assert_eq!(runs[0].points.first(), short.points.first());
            assert_eq!(runs[0].points.last(), runs[1].points.first());
            assert_eq!(runs[1].points.last(), long.points.last());
            assert!(length(&runs[0].points) <= neck.max_length.to_nm() as f64);
            assert!(runs.iter().all(|trial| r.fits_run(trial, 0)));
        }
    }

    #[test]
    fn intermediate_diagonals_do_not_lengthen_the_launch() {
        use super::super::is_octilinear;
        for (x, y) in [(1_200_003, 175_000), (-175_000, -1_000_001)] {
            let (a, b) = (P::new(10, 12), P::new(x, y));
            let original = [a, escape_elbows(a, b)[0], b];
            for points in alternate_launches(&original) {
                assert_eq!((points[0], *points.last().unwrap()), (a, b));
                let mut length = [0; 2];
                for seg in points.windows(2) {
                    let dx = (seg[1].x - seg[0].x).abs();
                    let dy = (seg[1].y - seg[0].y).abs();
                    assert!(is_octilinear(seg[0], seg[1]));
                    length[usize::from(dx == dy)] += dx.max(dy);
                }
                let (dx, dy) = ((b.x - a.x).abs(), (b.y - a.y).abs());
                assert_eq!(length, [(dx - dy).abs(), dx.min(dy)]);
            }
        }
    }

    #[test]
    fn two_launches_may_fit_separately_but_not_both_at_full_width() {
        let top = Layer::TOP_COPPER;
        let mut p = RoutingProblem::new(
            vec![vec![
                Point::from_nm(0, 0),
                Point::from_nm(8_000_000, 0),
                Point::from_nm(8_000_000, 6_000_000),
                Point::from_nm(0, 6_000_000),
            ]],
            vec![top],
            RoutingRules {
                clearance: Length::new(150_000),
                trace_width: width(200_000),
                ..Default::default()
            },
        );
        let nets = [Uuid::new_random(), Uuid::new_random()];
        for (i, &net) in nets.iter().enumerate() {
            p.rules.neck_downs.insert(
                net,
                NeckDown {
                    width: width(150_000),
                    max_length: width(5_000_000),
                },
            );
            let [a, b] = [2_000_000, 6_000_000].map(|x| {
                let position = Point::from_nm(x, 2_000_000 + 330_000 * i as i64);
                p.add_terminal(Terminal {
                    net,
                    position,
                    layers: LayerScope::single(top),
                    shape: Shape::Circle {
                        center: position,
                        diameter: width(100_000),
                    },
                    clearance: None,
                })
            });
            p.connect(a, b);
        }
        let mut router = Router::new(&p).unwrap();
        for i in [0, 1] {
            let w = router.wires[i];
            router.commit(
                i,
                vec![Run {
                    points: [w.a, w.b]
                        .map(|id| p.terminals[id].position.into())
                        .to_vec(),
                    layer: 0,
                    width: width(150_000),
                }],
                Vec::new(),
                Ep::Terminal(w.a, PadStub::default()),
                Ep::Terminal(w.b, PadStub::default()),
            );
        }
        router.restore_widths(&|| true);
        assert!(
            router
                .routes
                .iter()
                .flatten()
                .all(|r| r.runs[0].width == width(150_000))
        );
        router.restore_widths(&|| false);
        let mut widths: Vec<_> = router
            .routes
            .iter()
            .flatten()
            .map(|r| r.runs[0].width)
            .collect();
        widths.sort();
        assert_eq!(widths, [width(150_000), width(200_000)]);
    }
}
