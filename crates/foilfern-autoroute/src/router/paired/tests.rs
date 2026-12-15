//! Paired launch, clearance and independent fallback checks.

use super::*;
use crate::{LayerScope, Obstacle, RoutingOrder, RoutingProblem, Shape, Terminal};
use foilfern_core::types::{Layer, Length, Point, Uuid};

fn pt(x: i64, y: i64) -> Point {
    Point::from_nm(x * 1_000_000, y * 1_000_000)
}

fn pair_board(negative_shift: i64) -> RoutingProblem {
    let mut p = RoutingProblem::new(
        vec![vec![pt(0, 0), pt(25, 0), pt(25, 16), pt(0, 16)]],
        vec![Layer::TOP_COPPER, Layer::BOT_COPPER],
        Default::default(),
    );
    p.rules.negotiated = true;
    p.rules.optimize_vias = true;
    p.rules.order = RoutingOrder::ConstrainedFirst;
    let nets = [Uuid::new_random(), Uuid::new_random()];
    // The second request runs backwards. Both launches must remain
    // assigned to their own terminals, including after optimization.
    for (net, ends) in nets.into_iter().zip([
        [pt(3, 5), pt(22, 8)],
        [pt(22, 9 + negative_shift), pt(3, 6)],
    ]) {
        let [a, b] = ends.map(|position| {
            let id = p.add_terminal(Terminal {
                net,
                position,
                shape: Shape::rect(position, Length::new(1_200_000), Length::new(400_000)),
                layers: LayerScope::single(Layer::TOP_COPPER),
                clearance: None,
            });
            p.pad_terminals.insert(id);
            id
        });
        p.connect(a, b);
    }
    p.pair_preferences.push(PairPreference {
        nets,
        gap: PositiveLength::new(Length::new(250_000)).unwrap(),
    });
    p
}

#[test]
fn matched_turns_and_launches_survive_cleanup_in_both_orientations() {
    for vertical in [false, true] {
        let mut p = pair_board(0);
        if vertical {
            for t in &mut p.terminals {
                t.position = Point::new(t.position.y, t.position.x - Length::new(3_000_000));
                t.shape = Shape::rect(t.position, Length::new(400_000), Length::new(1_200_000));
            }
            p.outline = vec![vec![pt(0, -5), pt(16, -5), pt(16, 25), pt(0, 25)]];
        }
        let r = Router::new(&p)
            .unwrap()
            .run(&mut |_| ControlFlow::Continue(()), &|| false)
            .unwrap();
        assert!(r.is_complete());
        assert_eq!(r.paired.len(), 1);
        assert_eq!(r.routes.len(), 2);
        let pair = &r.paired[0];
        assert_eq!(pair.lengths_nm[0], pair.lengths_nm[1]);
        assert!(pair.trunk_nm > 16_000_000);
        for (i, route) in r.routes.iter().enumerate() {
            let (a, b) = route.terminals;
            assert_eq!(route.net, pair.nets[i]);
            assert_eq!(route.segments[0].start, p.terminals[a.0].position);
            assert_eq!(
                route.segments.last().unwrap().end,
                p.terminals[b.0].position
            );
            assert!(route.vias.is_empty());
            let mut length = 0;
            for step in &route.segments {
                assert_ne!(step.start, step.end);
                assert!(super::super::is_octilinear(
                    step.start.into(),
                    step.end.into()
                ));
                length += (step.end - step.start).length().to_nm();
            }
            assert_eq!(length, pair.lengths_nm[i]);
        }
    }
}

#[test]
fn diagonal_corner_offset_keeps_the_requested_perpendicular_pitch() {
    let width = PositiveLength::new(Length::new(150_000)).unwrap();
    let gap = PositiveLength::new(Length::new(200_000)).unwrap();
    for shift in [-2, 2] {
        let layout = Layout::new(
            [pt(0, 0), pt(10, shift), pt(0, 1), pt(10, shift + 1)].map(P::from),
            width,
            gap,
        )
        .unwrap();
        let (from, to) = layout.offsets()[0];
        let (lanes, _) = layout.paths(from, to, 350_000, 350_000, 5).unwrap();
        assert!(separate(&lanes, 350_000));
        assert!(!separate(&lanes, 350_001));
    }
}

#[test]
fn unmatched_requests_never_leave_half_a_pair() {
    for scenario in 0..7 {
        let mut p = pair_board(0);
        let [first, second] = p.pair_preferences[0].nets;
        match scenario {
            0 => {
                p.rules.net_layers.insert(first, [Layer::BOT_COPPER].into());
            }
            1 => {
                p.rules.critical_nets.insert(second);
            }
            2 => {
                p.rules.net_clearances.insert(first, Length::new(300_000));
            }
            3 => {
                p.rules
                    .net_trace_widths
                    .insert(second, PositiveLength::new(Length::new(210_000)).unwrap());
            }
            4 => {
                p.add_obstacle(Obstacle::keepout(
                    Shape::rect(pt(11, 8), Length::new(1_000_000), Length::new(18_000_000)),
                    LayerScope::All,
                ));
            }
            5 => {
                assert!(p.add_mask_opening(
                    vec![pt(11, 1), pt(12, 1), pt(12, 15), pt(11, 15)],
                    Layer::TOP_COPPER
                ));
            }
            _ => {
                p.connections.pop();
            }
        }
        let mut r = Router::new(&p).unwrap();
        for tier in [true, false] {
            assert!(r.seed_pairs(tier, &|| false).is_continue());
        }
        assert!(r.pairs.is_empty() && r.routes.is_empty());
        assert!(r.rip_count.iter().all(|n| *n == 0));
    }
}

#[test]
fn cancellation_cannot_commit_a_single_lane() {
    let p = pair_board(0);
    let mut r = Router::new(&p).unwrap();
    let calls = std::cell::Cell::new(0);
    let status = r.seed_pairs(false, &|| {
        calls.set(calls.get() + 1);
        calls.get() > 2
    });
    assert!(status.is_break());
    assert!(r.routes.is_empty() && r.pairs.is_empty());
    assert_eq!(r.wire_route, [None, None]);
}

#[test]
fn one_trim_on_a_free_breakout_corrects_the_shorter_lane_in_either_direction() {
    let width = PositiveLength::new(Length::new(185_000)).unwrap();
    let gap = PositiveLength::new(Length::new(150_000)).unwrap();
    let length = |line: &[P]| line.windows(2).map(|w| distance(w[0], w[1])).sum::<i64>();
    for reversed in [false, true] {
        let mut pins = [pt(0, 0), pt(45, 0), pt(0, 11), pt(45, 11)].map(P::from);
        if reversed {
            pins.swap(2, 3);
        }
        let layout = Layout::new(pins, width, gap).unwrap();
        let shift = layout.offsets()[0].0 + 2 * layout.pitch;
        let (lanes, trunk) = layout.paths(shift, shift, 5_500_000, 5_500_000, 5).unwrap();
        assert!(length(&lanes[0]) - length(&lanes[1]) > 1_000_000);
        let mut options = 0;
        layout.trim(&lanes, trunk, 5_500_000, 5_500_000, &mut |adjusted, run| {
            assert_eq!(trunk, run);
            assert_eq!(lanes[0], adjusted[0]);
            assert_eq!(lanes[1].first(), adjusted[1].first());
            assert_eq!(lanes[1].last(), adjusted[1].last());
            assert!(length(&adjusted[0]).abs_diff(length(&adjusted[1])) <= 1);
            assert!(
                adjusted[1]
                    .windows(2)
                    .all(|p| super::super::is_octilinear(p[0], p[1]))
            );
            options += 1;
        });
        assert_eq!(options, 4);
        layout.trim(&lanes, trunk, 0, layout.pitch, &mut |_, _| {
            panic!("no space on either lead")
        });
    }
}
