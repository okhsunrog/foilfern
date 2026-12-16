//! Recover width on generated pad launches after the other routes are
//! fixed. Reuse the exact clearance index and check all paths again.
//! No upstream counterpart.

use super::{Router, Run};

impl Router<'_> {
    pub(super) fn restore_widths(&mut self, stop: &dyn Fn() -> bool) {
        let rules = &self.problem.rules;
        if rules.neck_downs.is_empty() || self.problem.region.is_some() {
            return;
        }
        // Grid caches will not be queried again. Leave the old, narrower
        // geometry in the index as a subset and register each enlargement
        // before considering another run on a different net.
        for id in 0..self.routes.len() {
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
                if stop() {
                    return;
                }
                let widths = [nominal, nominal.min(rules.trace_width)];
                for width in widths {
                    if width <= run.width {
                        continue;
                    }
                    let radius = width.to_nm() / 2 + width.to_nm() % 2;
                    if !run
                        .points
                        .windows(2)
                        .all(|p| self.check_segment_strict(p[0], p[1], run.layer, net, radius))
                    {
                        continue;
                    }
                    let trial = Run {
                        width,
                        ..run.clone()
                    };
                    if self
                        .vacant_masks
                        .iter()
                        .any(|w| self.exposes(w, std::slice::from_ref(&trial), &[]))
                    {
                        continue;
                    }
                    let items = self.route_items(id, net, std::slice::from_ref(&trial), &[]);
                    changes.push((index, width, items));
                    break;
                }
            }
            if let Some(route) = &mut self.routes[id] {
                for (index, width, items) in changes {
                    route.runs[index].width = width;
                    route
                        .items
                        .extend(items.into_iter().map(|item| self.items.insert(item)));
                }
            }
        }
    }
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
