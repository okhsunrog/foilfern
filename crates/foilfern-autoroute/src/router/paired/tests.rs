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
fn dominant_sections_stay_distinct_from_unpaired_straps_and_forks() {
    let mut p = pair_board(0);
    for (i, y) in [(0, 5), (3, 6)] {
        let t = p.terminals[i].clone();
        let position = pt(1, y);
        let id = p.add_terminal(Terminal {
            position,
            shape: Shape::rect(position, Length::new(700_000), Length::new(400_000)),
            ..t
        });
        p.pad_terminals.insert(id);
        p.connect(id, TerminalId(i));
    }
    let trial = crate::route(&p).unwrap();
    assert!(trial.is_complete(), "{trial:?}");
    let pair = &trial.paired[0];
    assert_eq!(pair.requests, [0, 1]);
    let ends = pair.section_ends.unwrap();
    for (lane, request) in pair.requests.into_iter().enumerate() {
        let path = trial.routes.iter().find(|r| r.request == request).unwrap();
        assert_eq!(
            ends[lane],
            [path.segments[0].start, path.segments.last().unwrap().end]
        );
        assert_eq!(
            pair.lengths_nm[lane],
            path.segments
                .iter()
                .map(|s| (s.end - s.start).length().to_nm())
                .sum::<i64>()
        );
    }
    let fork = pt(3, 3);
    let branch = p.add_terminal(Terminal {
        position: fork,
        shape: Shape::rect(fork, Length::new(700_000), Length::new(400_000)),
        ..p.terminals[0].clone()
    });
    p.pad_terminals.insert(branch);
    p.connect(TerminalId(0), branch);
    assert!(crate::route(&p).unwrap().paired.is_empty());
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

fn opposite_faces() -> RoutingProblem {
    let mut p = pair_board(0);
    for (i, position) in [pt(4, 3), pt(18, 12), pt(18, 13), pt(4, 4)]
        .into_iter()
        .enumerate()
    {
        let t = &mut p.terminals[i];
        t.position = position;
        t.shape = Shape::rect(position, Length::new(1_200_000), Length::new(400_000));
        if i == 1 || i == 2 {
            t.layers = LayerScope::single(Layer::BOT_COPPER);
        }
    }
    p
}

#[test]
fn mirrored_crossings_keep_both_through_vias_and_their_own_net_endpoints() {
    for vertical in [false, true] {
        let mut p = opposite_faces();
        if vertical {
            for t in &mut p.terminals {
                t.position = Point::new(t.position.y, t.position.x);
                t.shape = Shape::rect(t.position, Length::new(400_000), Length::new(1_200_000));
            }
            p.outline = vec![vec![pt(0, 0), pt(16, 0), pt(16, 25), pt(0, 25)]];
        }
        let r = crate::route(&p).unwrap();
        assert!(r.is_complete());
        assert_eq!(r.paired.len(), 1);
        assert_eq!(r.vias().count(), 2);
        let pair = &r.paired[0];
        let vias = pair.via_centers.unwrap();
        assert!((vias[0] - vias[1]).length().get() >= *p.rules.via_diameter + p.rules.clearance);
        assert!(pair.lengths_nm[0].abs_diff(pair.lengths_nm[1]) <= 1);
        assert!(pair.trunk_nm > 0 && pair.trunk_nm < pair.lengths_nm[0]);
        for (i, track) in r.routes.iter().enumerate() {
            assert_eq!(track.net, pair.nets[i]);
            assert_eq!(track.vias[0].position, vias[i]);
            assert_eq!(
                track.segments[0].start,
                p.terminals[track.terminals.0.0].position
            );
            assert_eq!(
                track.segments.last().unwrap().end,
                p.terminals[track.terminals.1.0].position
            );
            let mut layers = BTreeSet::new();
            for step in &track.segments {
                assert!(super::super::is_octilinear(
                    step.start.into(),
                    step.end.into()
                ));
                if step.start == vias[i] || step.end == vias[i] {
                    layers.insert(step.layer);
                }
            }
            assert_eq!(layers, [Layer::TOP_COPPER, Layer::BOT_COPPER].into());
            assert_eq!(
                pair.lengths_nm[i],
                track
                    .segments
                    .iter()
                    .map(|s| (s.end - s.start).length().to_nm())
                    .sum::<i64>()
            );
        }
    }
}

#[test]
fn via_pair_cannot_bypass_net_layer_keepout_or_drill_constraints() {
    for case in 0..5 {
        let mut p = opposite_faces();
        let second = p.pair_preferences[0].nets[1];
        match case {
            0 => {
                p.rules.no_vias.insert(second);
            }
            1 => {
                p.rules
                    .net_layers
                    .insert(second, [Layer::TOP_COPPER].into());
            }
            2 => {
                p.rules.allowed_layers = Some(vec![Layer::BOT_COPPER]);
            }
            3 => {
                p.rules.drill_clearance = Length::new(30_000_000);
            }
            _ => {
                p.add_obstacle(Obstacle::keepout(
                    Shape::rect(pt(11, 8), Length::new(25_000_000), Length::new(18_000_000)),
                    LayerScope::All,
                ));
            }
        }
        let mut r = Router::new(&p).unwrap();
        assert!(r.seed_pairs(false, &|| false).is_continue());
        assert!(r.pairs.is_empty() && r.routes.is_empty());
        assert_eq!(r.wire_route, [None, None]);
    }
}

#[test]
fn pair_transition_cancellation_keeps_the_occupancy_empty() {
    let p = opposite_faces();
    let mut r = Router::new(&p).unwrap();
    let calls = std::cell::Cell::new(0);
    assert!(
        r.seed_pairs(false, &|| {
            calls.set(calls.get() + 1);
            calls.get() > 4
        })
        .is_break()
    );
    assert!(r.routes.is_empty());
    assert_eq!(r.wire_route, [None, None]);
    assert!(r.items.iter().all(|i| i.route.is_none()));
}

#[test]
fn via_pair_accepts_the_nominal_lane_gap_but_still_guards_drills() {
    let mut p = opposite_faces();
    p.rules.copper_margin = Length::new(10_000);
    p.pair_preferences[0].gap = PositiveLength::new(p.rules.clearance).unwrap();
    let result = crate::route(&p).unwrap();
    assert!(result.is_complete());
    let [a, b] = result.paired[0].via_centers.unwrap();
    assert!((a - b).length().get() >= *p.rules.via_diameter + p.rules.guarded(p.rules.clearance));
}

#[test]
fn aligned_pin_rows_prefer_distinct_transition_columns() {
    let p = opposite_faces();
    let r = Router::new(&p).unwrap();
    let make =
        || transition::Span::new(&r, [r.wires[0], r.wires[1]], p.pair_preferences[0]).unwrap();
    let left = make();
    let mut shifted = p.clone();
    for terminal in &mut shifted.terminals {
        terminal.position.y += Length::new(1_500_000);
        terminal.shape = Shape::rect(
            terminal.position,
            Length::new(1_200_000),
            Length::new(400_000),
        );
    }
    let right_router = Router::new(&shifted).unwrap();
    let right = transition::Span::new(
        &right_router,
        [right_router.wires[0], right_router.wires[1]],
        p.pair_preferences[0],
    )
    .unwrap();
    let bank = [left, right];
    let a = bank[0]
        .search(&r, [r.wires[0], r.wires[1]], &bank, &|| false)
        .unwrap();
    let b = bank[1]
        .search(
            &right_router,
            [right_router.wires[0], right_router.wires[1]],
            &bank,
            &|| false,
        )
        .unwrap();
    assert!(a.vias()[1][0].x > b.vias()[0][0].x);
}

fn obstacle_pair(changes: usize) -> RoutingProblem {
    let mut p = pair_board(0);
    let add = |p: &mut RoutingProblem, x, face| {
        p.add_obstacle(Obstacle::keepout(
            Shape::rect(pt(x, 8), Length::new(1_000_000), Length::new(17_000_000)),
            face,
        ))
    };
    match changes {
        0 => {
            p.rules.no_vias.extend(p.pair_preferences[0].nets);
            p.add_obstacle(Obstacle::keepout(
                Shape::rect(pt(12, 7), Length::new(3_000_000), Length::new(9_000_000)),
                LayerScope::All,
            ));
        }
        2 => add(&mut p, 12, LayerScope::single(Layer::TOP_COPPER)),
        3 => {
            let first = Layer::inner_copper(1).unwrap();
            let second = Layer::inner_copper(2).unwrap();
            p.copper_layers = vec![Layer::TOP_COPPER, first, second, Layer::BOT_COPPER];
            add(
                &mut p,
                9,
                LayerScope::Only(vec![Layer::TOP_COPPER, second, Layer::BOT_COPPER]),
            );
            add(
                &mut p,
                17,
                LayerScope::Only(vec![Layer::TOP_COPPER, first, Layer::BOT_COPPER]),
            );
        }
        _ => unreachable!(),
    }
    p
}

fn verify_detour(changes: usize) {
    let mut p = obstacle_pair(changes);
    p.rules.pair_detours = false;
    let ordinary = crate::route(&p).unwrap();
    assert!(ordinary.paired.is_empty());
    p.rules.pair_detours = true;
    let solved = crate::route(&p).unwrap();
    assert_eq!(solved.stats.pair_searches, 1);
    assert_eq!(solved.paired.len(), 1, "{changes}: {:?}", solved.stats);
    assert!(solved.is_complete());
    let pair = &solved.paired[0];
    assert_eq!(pair.transitions.len(), changes);
    assert_eq!(solved.vias().count(), 2 * changes);
    assert_eq!(solved.stats.pair_detours, 1);
    assert!(pair.trunk_nm > 8_000_000);
    let mut current = Layer::TOP_COPPER;
    for change in &pair.transitions {
        assert_eq!(change.layers[0], current);
        assert_ne!(change.layers[1], current);
        current = change.layers[1];
        for i in [0, 1] {
            assert!(
                solved.routes[i]
                    .vias
                    .iter()
                    .any(|v| v.position == change.centers[i])
            );
        }
    }
    assert_eq!(current, Layer::TOP_COPPER);
    for (i, route) in solved.routes.iter().enumerate() {
        assert_eq!(route.net, pair.nets[i]);
        assert_eq!(
            route.segments[0].start,
            p.terminals[route.terminals.0.0].position
        );
        assert_eq!(
            route.segments.last().unwrap().end,
            p.terminals[route.terminals.1.0].position
        );
        let mut length = 0;
        for seg in &route.segments {
            assert!(super::super::is_octilinear(
                seg.start.into(),
                seg.end.into()
            ));
            length += (seg.end - seg.start).length().to_nm();
        }
        assert_eq!(length, pair.lengths_nm[i]);
    }
}

#[test]
fn paired_paths_steer_around_a_slot_on_one_face() {
    verify_detour(0);
}
#[test]
fn tight_pad_banks_can_start_and_end_on_paired_vias() {
    let mut p = pair_board(0);
    // Only the narrow areas at the two ends of the top face are
    // accessible. The trunk must start on the other face.
    p.add_obstacle(Obstacle::keepout(
        Shape::rect(
            Point::from_nm(12_500_000, 8_000_000),
            Length::new(15_400_000),
            Length::new(18_000_000),
        ),
        LayerScope::single(Layer::TOP_COPPER),
    ));
    let trial = crate::route(&p).unwrap();
    assert!(trial.is_complete(), "{trial:?}");
    assert_eq!(trial.paired.len(), 1, "{trial:?}");
    let pair = &trial.paired[0];
    assert_eq!(pair.transitions.len(), 2);
    assert!(
        pair.transitions[0]
            .centers
            .iter()
            .all(|via| via.x.to_nm() < 4_800_000)
    );
    assert!(
        pair.transitions[1]
            .centers
            .iter()
            .all(|via| via.x.to_nm() > 20_200_000)
    );
    assert!(pair.trunk_nm > 12_000_000);
    for route in &trial.routes {
        assert_eq!(route.segments[0].layer, Layer::TOP_COPPER);
        assert_eq!(route.segments.last().unwrap().layer, Layer::TOP_COPPER);
        assert!(route.segments.iter().any(|s| s.layer == Layer::BOT_COPPER));
        assert_eq!(route.vias.len(), 2);
    }
    p.rules.no_vias.insert(pair.nets[1]);
    assert!(crate::route(&p).unwrap().paired.is_empty());
}

#[test]
fn paired_paths_cross_a_barrier_and_come_back() {
    verify_detour(2);
}
#[test]
fn paired_paths_follow_the_permitted_internal_corridors() {
    verify_detour(3);
}

#[test]
fn one_layer_restriction_on_either_member_prevents_a_partial_bypass() {
    for member in [0, 1] {
        let mut p = obstacle_pair(2);
        let id = p.pair_preferences[0].nets[member];
        p.rules.net_layers.insert(id, [Layer::TOP_COPPER].into());
        let mut r = Router::new(&p).unwrap();
        assert!(r.seed_pairs(false, &|| false).is_continue());
        assert!(r.pairs.is_empty() && r.routes.is_empty());
    }
}

#[test]
fn cancelling_a_coupled_bypass_leaves_no_transition_in_the_router() {
    let p = obstacle_pair(3);
    let mut r = Router::new(&p).unwrap();
    let before = r.items.iter().count();
    let checks = std::cell::Cell::new(0);
    let outcome = r.seed_pairs(false, &|| {
        checks.set(checks.get() + 1);
        checks.get() > 150
    });
    assert!(outcome.is_break());
    assert!(r.stats.pair_expansions > 0);
    assert_eq!(r.items.iter().count(), before);
    assert!(r.pairs.is_empty() && r.routes.is_empty());
    assert_eq!(r.wire_route, [None, None]);
}

#[test]
fn a_pair_search_with_one_expansion_returns_the_ordinary_fallback() {
    let p = obstacle_pair(3);
    let r = Router::new(&p).unwrap();
    let mut budget = 1;
    let found = detour::search(
        &r,
        [r.wires[0], r.wires[1]],
        p.pair_preferences[0],
        &mut budget,
        &|| false,
    );
    assert!(found.is_none());
    assert_eq!(budget, 0);
}
