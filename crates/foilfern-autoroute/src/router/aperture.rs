//! Keep a mask aperture on one net without treating it as copper.
//! Resolve fixed contacts against the original geometry. Otherwise each
//! generated branch touching the aperture supplies a temporary obstacle
//! that follows it through edits, rollback and rip-up. No upstream counterpart.

use super::{Core, Item, P, Router, Run, core_of};
use crate::geometry::{point_in_polygon, polygon_edges};
use crate::{LayerScope, Obstacle, RoutingProblem, Shape};
use foilfern_core::types::{Layer, Point};

impl RoutingProblem {
    /// Call after adding all existing copper. If several nets already
    /// share a window its ownership is ambiguous. An opening never
    /// supplies electrical connectivity.
    pub fn add_mask_opening(&mut self, outline: Vec<Point>, layer: Layer) -> bool {
        if outline.len() < 3 {
            return false;
        }
        let window = Core::Polygon(outline.iter().copied().map(P::from).collect());
        let (lo, hi) = window.bounds();
        let mut owner = None;
        let terminals = self.terminals.iter().map(|t| (&t.shape, &t.layers, t.net));
        let copper = self
            .obstacles
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.mask_openings.contains(i))
            .filter_map(|(_, o)| Some((&o.shape, &o.layers, o.net?)));
        for (shape, layers, net) in terminals.chain(copper) {
            if matches!(layers, LayerScope::Only(layers) if !layers.contains(&layer)) {
                continue;
            }
            let (land, radius) = core_of(shape);
            let (a, b) = land.bounds();
            let gap = radius.ceil() as i64;
            if a.x > hi.x + gap || a.y > hi.y + gap || b.x < lo.x - gap || b.y < lo.y - gap {
                continue;
            }
            let touches = match land {
                Core::Point(p) => window.distance_to_segment(p, p) <= radius,
                Core::Segment(a, b) => window.distance_to_segment(a, b) <= radius,
                Core::Polygon(points) => {
                    point_in_polygon(&points, outline[0].into())
                        || polygon_edges(&points)
                            .any(|(a, b)| window.distance_to_segment(a, b) == 0.0)
                }
            };
            if touches && owner.replace(net).is_some_and(|prior| prior != net) {
                return false;
            }
        }
        self.mask_openings.insert(self.obstacles.len());
        self.add_obstacle(Obstacle::copper(
            Shape::Polygon(outline),
            LayerScope::single(layer),
            owner,
        ));
        true
    }
}

/// A route through an unused opening reserves the whole opening for
/// one net. Price this loss of space before it is occupied. The cost
/// map is only a search hint. The final claims use the actual copper.
pub(super) fn exposure_map(
    grid: &super::Grid,
    layers: &[u64],
    windows: &[Item],
    trace_radius: f64,
    via_radius: f64,
) -> Option<Vec<bool>> {
    if windows.is_empty() {
        return None;
    }
    let mut map = Vec::with_capacity(grid.cells() * (layers.len() + 1));
    let mut cells = vec![crate::grid::FREE; grid.cells()];
    // The final plane is shared by through vias on all routing layers.
    for layer in layers.iter().copied().map(Some).chain([None]) {
        cells.fill(crate::grid::FREE);
        for window in windows {
            if layer.is_some_and(|bit| window.layers & bit == 0) {
                continue;
            }
            let radius = if layer.is_some() {
                trace_radius
            } else {
                via_radius
            };
            grid.rasterize(&mut cells, &window.core, radius, crate::grid::BLOCKED);
        }
        map.extend(cells.iter().map(|&c| c != crate::grid::FREE));
    }
    Some(map)
}

impl Router<'_> {
    /// Each exposed trace or via claims the complete window, not just
    /// its own intersection with the window. Multiple branches of the
    /// same net can supply independent claims.
    pub(super) fn exposes(&self, window: &Item, runs: &[Run], vias: &[P]) -> bool {
        runs.iter().any(|run| {
            self.layer_bits[run.layer] & window.layers != 0
                && run.points.windows(2).any(|w| {
                    window.core.distance_to_segment(w[0], w[1]) <= run.width.to_nm() as f64 / 2.
                })
        }) || vias
            .iter()
            .any(|&v| window.core.distance_to_segment(v, v) <= self.rules.via_radius)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Terminal;
    use foilfern_core::types::{Length, Uuid};

    fn pt(x: i64, y: i64) -> Point {
        Point::from_nm(x * 1_000_000, y * 1_000_000)
    }
    fn window() -> Vec<Point> {
        vec![pt(4, 4), pt(8, 4), pt(8, 6), pt(4, 6)]
    }
    fn board() -> RoutingProblem {
        RoutingProblem::new(
            vec![vec![pt(0, 0), pt(12, 0), pt(12, 12), pt(0, 12)]],
            vec![Layer::TOP_COPPER, Layer::BOT_COPPER],
            Default::default(),
        )
    }
    fn add_pad(p: &mut RoutingProblem, point: Point, side: Layer, net: Uuid) {
        let t = p.add_terminal(Terminal {
            net,
            position: point,
            layers: LayerScope::single(side),
            shape: Shape::rect(point, Length::new(1_000_000), Length::new(1_000_000)),
            clearance: None,
        });
        p.pad_terminals.insert(t);
    }

    #[test]
    fn only_a_single_owner_on_the_mask_side_can_claim_a_window() {
        let mut p = board();
        let top = Layer::TOP_COPPER;
        let net = Uuid::new_random();
        add_pad(&mut p, pt(5, 5), Layer::BOT_COPPER, Uuid::new_random());
        let mut unused = p.clone();
        assert!(unused.add_mask_opening(window(), top));
        assert_eq!(unused.obstacles[0].net, None);
        // The pad touches the opening, but its center is outside it.
        add_pad(&mut p, Point::from_nm(3_750_000, 5_000_000), top, net);
        let mut ambiguous = p.clone();
        add_pad(&mut ambiguous, pt(7, 5), top, Uuid::new_random());
        assert!(!ambiguous.add_mask_opening(window(), top));
        assert!(ambiguous.obstacles.is_empty());
        add_pad(&mut p, pt(7, 5), top, net);
        assert!(p.add_mask_opening(window(), top));
        assert_eq!(p.obstacles[0].net, Some(net));
        assert!(p.connections.is_empty() && p.existing_connections.is_empty());
    }

    #[test]
    fn temporary_mask_claims_follow_their_routes_through_rip_up() {
        let mut p = board();
        let top = Layer::TOP_COPPER;
        let owner = Uuid::new_random();
        let other = Uuid::new_random();
        for net in [owner, other] {
            let y = if net == owner { 5 } else { 9 };
            let [a, b] = [pt(1, y), pt(11, y)].map(|position| {
                p.add_terminal(Terminal {
                    net,
                    position,
                    clearance: None,
                    layers: LayerScope::single(top),
                    shape: Shape::rect(position, Length::new(500_000), Length::new(500_000)),
                })
            });
            p.connect(a, b);
        }
        assert!(p.add_mask_opening(window(), top));
        let mut r = Router::new(&p).unwrap();
        let test = |router: &Router<'_>, id| {
            router
                .items
                .check_segment(
                    (P::new(5_000_000, 5_900_000), P::new(7_000_000, 5_900_000)),
                    0,
                    router.nets.binary_search(&id).unwrap() as u32,
                    75_000.,
                    None,
                    &mut |_| false,
                )
                .is_ok()
        };
        assert!(test(&r, other));
        let exposure = r.exposure.as_ref().unwrap();
        let c = r.grid.cell_at(pt(6, 5).into()).unwrap();
        assert!(exposure[c]);
        assert!(!exposure[c + r.grid.cells()]);
        assert!(exposure[c + 2 * r.grid.cells()]);
        r.try_route(0, false, &mut vec![], &|| false).0.unwrap();
        assert!(test(&r, owner));
        assert!(!test(&r, other));
        r.rip_up([r.wire_route[0].unwrap()].into(), &mut vec![]);
        assert!(test(&r, other));
    }

    #[test]
    fn only_foreign_copper_must_stay_out_of_the_opening() {
        let mut p = board();
        let top = Layer::TOP_COPPER;
        let owner = Uuid::new_random();
        let foreign = Uuid::new_random();
        add_pad(&mut p, pt(4, 5), top, owner);
        add_pad(&mut p, pt(10, 9), top, foreign);
        assert!(p.add_mask_opening(window(), top));
        let r = Router::new(&p).unwrap();
        let net = |id| r.nets.binary_search(&id).unwrap() as u32;
        let check = |id, layer, y| {
            r.items
                .check_segment(
                    (P::new(6_000_000, y), P::new(7_000_000, y)),
                    layer,
                    net(id),
                    100_000.0,
                    None,
                    &mut |_| false,
                )
                .is_ok()
        };
        assert!(check(owner, 0, 5_000_000));
        assert!(!check(foreign, 0, 5_000_000));
        assert!(check(foreign, 1, 5_000_000));
        assert!(!check(foreign, 0, 6_100_000));
        assert!(check(foreign, 0, 6_100_001));
        let via = |id| {
            r.items
                .check_via(pt(6, 5).into(), net(id), None, &mut |_| false)
                .is_ok()
        };
        assert!(via(owner));
        assert!(!via(foreign));
    }
}
