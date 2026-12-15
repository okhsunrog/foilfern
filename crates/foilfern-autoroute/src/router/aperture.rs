//! Pad ownership of filled stop-mask artwork. No upstream counterpart.
//! Reuse the routing geometry so that a pad need only touch the opening.
//! Its center can lie outside an elongated aperture.

use super::{Core, P, core_of};
use crate::geometry::{point_in_polygon, polygon_edges};
use crate::{LayerScope, Obstacle, RoutingProblem, Shape};
use foilfern_core::types::{Layer, Point};

impl RoutingProblem {
    /// Add a mask obstacle if the opening meets connected pads on exactly
    /// one net. The opening grants no electrical connectivity. Unassigned
    /// or ambiguous artwork supplies no evidence for a particular owner.
    pub fn add_mask_opening(&mut self, outline: Vec<Point>, layer: Layer) -> bool {
        if outline.len() < 3 {
            return false;
        }
        let window = Core::Polygon(outline.iter().copied().map(P::from).collect());
        let (lo, hi) = window.bounds();
        let mut owner = None;
        for id in &self.pad_terminals {
            let Some(pad) = self.terminals.get(id.0) else {
                continue;
            };
            if matches!(&pad.layers, LayerScope::Only(layers) if !layers.contains(&layer)) {
                continue;
            }
            let (land, radius) = core_of(&pad.shape);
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
            if touches && owner.replace(pad.net).is_some_and(|prior| prior != pad.net) {
                return false;
            }
        }
        let Some(net) = owner else {
            return false;
        };
        self.mask_openings.insert(self.obstacles.len());
        self.add_obstacle(Obstacle::copper(
            Shape::Polygon(outline),
            LayerScope::single(layer),
            Some(net),
        ));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Terminal, router::Router};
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
        assert!(!p.add_mask_opening(window(), top));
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
