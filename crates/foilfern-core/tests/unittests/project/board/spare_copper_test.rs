//! Dead ends and second ways (no upstream counterpart).

use std::collections::BTreeSet;

use foilfern_core::geometry::{Junction, Path, Trace, TraceAnchor, Via};
use foilfern_core::project::board::{BoardNetSegment, BoardPadData, BoardPlane, SpareCopper};
use foilfern_core::types::{Layer, MaskConfig, UnsignedLength, Uuid};

use super::{Fixture, pt, trace, trace_on};

const TOP: Layer = Layer::TOP_COPPER;
const BOTTOM: Layer = Layer::BOT_COPPER;

/// Adds a GND segment. The lines run between the pads of R1 (0) and R2 (1)
/// and the points of `at`, counted from 2.
pub fn add(f: &mut Fixture, at: &[(f64, f64)], lines: &[(usize, usize)]) -> Vec<Uuid> {
    let at = at.iter().map(|(x, y)| pt(*x, *y));
    let bends: Vec<_> = at.map(|at| Junction::new(Uuid::new_random(), at)).collect();
    let mut ends = vec![f.pad_anchor(f.r1, 0), f.pad_anchor(f.r2, 0)];
    ends.extend(bends.iter().map(|bend| TraceAnchor::Junction(bend.uuid())));
    let traces: Vec<_> = lines
        .iter()
        .map(|(a, b)| trace(ends[*a], ends[*b]))
        .collect();
    let ids = traces.iter().map(Trace::uuid).collect();
    let segment = segment(f, vec![], bends, traces);
    f.p.add_board_net_segment(f.board, segment).unwrap();
    ids
}

pub fn segment(
    f: &Fixture,
    vias: Vec<Via>,
    bends: Vec<Junction>,
    traces: Vec<Trace>,
) -> BoardNetSegment {
    let pads = Vec::<BoardPadData>::new();
    BoardNetSegment::with_elements(Uuid::new_random(), Some(f.gnd), pads, vias, bends, traces)
}

pub fn add_pour(f: &mut Fixture, layer: Layer, area: Path) {
    let mut pour = BoardPlane::new(Uuid::new_random(), layer, Some(f.gnd), area);
    pour.set_min_clearance_to_board(UnsignedLength::ZERO);
    pour.set_keep_islands(true);
    f.p.add_board_plane(f.board, pour).unwrap();
}

fn find(f: &mut Fixture) -> Vec<SpareCopper> {
    f.p.rebuild_planes(f.board, None).unwrap();
    f.p.spare_copper(f.board).unwrap()
}

#[test]
fn a_dead_end_is_found_with_all_its_branches() {
    let mut f = Fixture::with_devices();
    let at = [(4., 0.), (4., 3.), (4., 5.), (6., 3.), (4., -0.4)];
    // R1 to R2, a branch which forks, and a stub within the joint.
    let lines = [(0, 2), (2, 1), (2, 3), (3, 4), (3, 5), (2, 6)];
    let traces = add(&mut f, &at, &lines);
    let found = find(&mut f);
    let [end] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!((end.net, end.second_way), (f.gnd, false));
    assert_eq!((end.from, end.to), (pt(4., 0.), pt(4., 5.)));
    assert!((end.length_mm - 7.).abs() < 1e-9, "{end:?}");
    let mut own = end.traces.clone();
    own.sort();
    let mut expected = traces[2..5].to_vec();
    expected.sort();
    assert_eq!(own, expected);
}

#[test]
fn an_end_in_other_copper_of_the_net_is_not_dead() {
    // On the pad of R2, on the middle of a trace, and in a pour.
    let mut f = Fixture::with_devices();
    add(&mut f, &[(8.8, 0.3)], &[(0, 2)]);
    assert_eq!(find(&mut f), []);
    let mut f = Fixture::with_devices();
    add(&mut f, &[], &[(0, 1)]);
    add(
        &mut f,
        &[(4., 0.), (4., 3.), (6., 3.), (6., 0.1)],
        &[(2, 3), (3, 4), (4, 5)],
    );
    assert_eq!(find(&mut f), []);
    let mut f = Fixture::with_devices();
    add(&mut f, &[(4., 0.), (4., 3.)], &[(0, 2), (2, 1), (2, 3)]);
    assert_eq!(find(&mut f).len(), 1);
    add_pour(&mut f, TOP, Path::rect(pt(3., 2.), pt(6., 6.)));
    assert_eq!(find(&mut f), []);
}

#[test]
fn a_via_is_dead_without_a_pour() {
    let mut f = Fixture::with_devices();
    let via = |x: f64| {
        let id = Uuid::new_random();
        Via::new(id, TOP, BOTTOM, pt(x, 3.), None, None, MaskConfig::Off).unwrap()
    };
    let vias = [via(4.), via(7.)];
    let bend = Junction::new(Uuid::new_random(), pt(4., 0.));
    let [a, b] = [0, 1].map(|i| TraceAnchor::Via(vias[i].uuid()));
    let j = TraceAnchor::Junction(bend.uuid());
    let traces = vec![
        trace(f.pad_anchor(f.r1, 0), j),
        trace(j, f.pad_anchor(f.r2, 0)),
        trace(j, a),
        trace_on(BOTTOM, a, b),
    ];
    let own = segment(&f, vias.to_vec(), vec![bend], traces);
    f.p.add_board_net_segment(f.board, own).unwrap();
    let found = find(&mut f);
    let [end] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!((end.length_mm, end.to), (6., pt(7., 3.)));
    let mut gone = vias.each_ref().map(Via::uuid);
    gone.sort();
    let mut named = end.vias.clone();
    named.sort();
    assert_eq!(named, gone);
    // The pour below keeps the first via, and all which leads there.
    add_pour(&mut f, BOTTOM, Path::rect(pt(3., 2.), pt(5., 4.)));
    assert_eq!(find(&mut f), []);
}

#[test]
fn the_longer_way_is_the_second_one() {
    let mut f = Fixture::with_devices();
    // The detour starts and ends at branches of the first way.
    let at = [(1., 0.), (7., 0.), (1., 4.), (7., 4.)];
    let lines = [(0, 2), (2, 3), (3, 1), (2, 4), (4, 5), (5, 3)];
    let traces = add(&mut f, &at, &lines);
    let found = find(&mut f);
    let [way] = &found[..] else {
        panic!("{found:?}");
    };
    assert!(way.second_way);
    assert_eq!(way.length_mm, 14.);
    let own: BTreeSet<_> = way.traces.iter().collect();
    assert_eq!(own, traces[3..].iter().collect());
    let ends = [way.from, way.to];
    assert!(ends == [pt(1., 0.), pt(7., 0.)] || ends == [pt(7., 0.), pt(1., 0.)]);
    // More copper is no mistake for a net with a pour.
    add_pour(&mut f, BOTTOM, Path::rect(pt(3., 6.), pt(5., 8.)));
    assert_eq!(find(&mut f), []);
}
