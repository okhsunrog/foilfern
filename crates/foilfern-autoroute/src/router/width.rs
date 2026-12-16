//! Recover width on generated pad launches after the other routes are
//! fixed. Reuse the exact clearance index and check all paths again.
//! No upstream counterpart.

use foilfern_core::types::{Length, PositiveLength};

use super::directed::turns_back;
use super::{Ep, P, Router, Run, escape_elbows, merge_collinear};

impl Router<'_> {
    pub(super) fn restore_widths(&mut self, stop: &dyn Fn() -> bool) {
        let rules = &self.problem.rules;
        if rules.neck_downs.is_empty() || self.problem.region.is_some() {
            return;
        }
        let fixed = self.trace_parents();
        for id in 0..self.routes.len() {
            if stop() {
                return;
            }
            let Some(route) = &self.routes[id] else {
                continue;
            };
            let net = route.net;
            let name = self.nets[net as usize];
            let Some(neck) = rules.neck_downs.get(&name) else {
                continue;
            };
            if self.net_region(net).is_some() || self.paired(net) {
                continue;
            }
            let nominal = self.width_of(net);
            let mut changes = Vec::new();
            for (index, run) in route.runs.iter().enumerate() {
                if run.width != neck.width || run.width >= nominal {
                    continue;
                }
                let paths = if fixed.contains(&id) || self.reference_signal(net) {
                    vec![run.points.clone()]
                } else {
                    launch_paths(&route.runs, route.start, route.end, index)
                };
                let candidates = launch_widths(nominal, rules.trace_width);
                'width: for width in candidates {
                    if width <= run.width || stop() {
                        break;
                    }
                    let radius = width.to_nm() / 2 + width.to_nm() % 2;
                    for points in &paths {
                        if !points
                            .windows(2)
                            .all(|p| self.check_segment_strict(p[0], p[1], run.layer, net, radius))
                        {
                            continue;
                        }
                        let trial = Run {
                            width,
                            points: points.clone(),
                            layer: run.layer,
                        };
                        if self
                            .vacant_masks
                            .iter()
                            .any(|w| self.exposes(w, std::slice::from_ref(&trial), &[]))
                        {
                            continue;
                        }
                        changes.push((index, trial));
                        break 'width;
                    }
                }
            }
            if !changes.is_empty()
                && let Some(mut route) = self.routes[id].take()
            {
                for (index, replacement) in changes {
                    route.runs[index] = replacement;
                }
                self.reindex_route(id, &mut route);
                self.routes[id] = Some(route);
            }
        }
    }
}

/// Restore the class width first. For wide rails try intermediate
/// widths in quarter-trace increments down to the normal board width.
fn launch_widths(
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

fn launch_paths(runs: &[Run], start: Ep, end: Ep, index: usize) -> Vec<Vec<P>> {
    let run = &runs[index];
    let front = index == 0 && matches!(start, Ep::Terminal(..));
    let back = index + 1 == runs.len() && matches!(end, Ep::Terminal(..));
    let reshape = front || back;
    let mut paths = vec![run.points.clone()];
    if reshape {
        // Start at the pad, even when the path is stored backwards.
        for mut path in alternate_launches(&run.points, !front) {
            if !front {
                path.reverse();
            }

            let n = path.len();
            let bad_entry = index
                .checked_sub(1)
                .and_then(|i| runs.get(i))
                .filter(|r| r.layer == run.layer && r.points.last() == path.first())
                .and_then(|r| r.points.iter().rev().nth(1))
                .is_some_and(|&prev| turns_back(prev, path[0], path[1]));
            let bad_exit = runs
                .get(index + 1)
                .filter(|r| r.layer == run.layer && r.points.first() == path.last())
                .and_then(|r| r.points.get(1))
                .is_some_and(|&next| turns_back(path[n - 2], path[n - 1], next));
            if !bad_entry && !bad_exit && path != run.points {
                paths.push(path);
            }
        }
    }
    paths
}

/// A straight run plus one diagonal has a whole family of equal-length
/// paths. Slide the diagonal past the neighboring pad before giving up on
/// the requested width. Do not lengthen arbitrary-angle direct launches.
fn alternate_launches(points: &[P], reverse: bool) -> Vec<Vec<P>> {
    let &[mut a, bend, mut b] = points else {
        return Vec::new();
    };
    if reverse {
        std::mem::swap(&mut a, &mut b);
    }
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
    fn intermediate_diagonals_do_not_lengthen_the_launch() {
        use super::super::is_octilinear;
        for (x, y) in [(1_200_003, 175_000), (-175_000, -1_000_001)] {
            let (a, b) = (P::new(10, 12), P::new(x, y));
            let original = [a, escape_elbows(a, b)[0], b];
            for points in alternate_launches(&original, false) {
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
