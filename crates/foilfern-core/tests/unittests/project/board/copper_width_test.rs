//! The narrowest copper between two parts (no upstream counterpart).

use std::collections::BTreeSet;

use foilfern_core::geometry::{Junction, Path, Trace, TraceAnchor, Via};
use foilfern_core::project::NetSignalId;
use foilfern_core::project::board::{
    BoardNetSegment, BoardPadData, BoardPlane, CopperWidth, PlaneConnectStyle, WIDEST_MM,
};
use foilfern_core::types::{Layer, MaskConfig, Point, UnsignedLength, Uuid};

use super::{Fixture, pos_mm, pt};

const TOP: Layer = Layer::TOP_COPPER;
const BOTTOM: Layer = Layer::BOT_COPPER;

fn line(layer: Layer, width: f64, a: TraceAnchor, b: TraceAnchor) -> Trace {
    Trace::new(Uuid::new_random(), layer, pos_mm(width), a, b)
}

fn via(at: Point) -> Via {
    let drill = Some(pos_mm(0.3));
    let size = Some(pos_mm(0.6));
    Via::new(
        Uuid::new_random(),
        TOP,
        BOTTOM,
        at,
        drill,
        size,
        MaskConfig::Off,
    )
    .unwrap()
}

fn add(
    f: &mut Fixture,
    net: NetSignalId,
    vias: Vec<Via>,
    bends: Vec<Junction>,
    traces: Vec<Trace>,
) {
    let segment = BoardNetSegment::with_elements(
        Uuid::new_random(),
        Some(net),
        Vec::<BoardPadData>::new(),
        vias,
        bends,
        traces,
    );
    f.p.add_board_net_segment(f.board, segment).unwrap();
}

/// A trace of VCC, 0.5 mm wide.
fn add_foreign(f: &mut Fixture, layer: Layer, from: Point, to: Point) {
    let ends = [from, to].map(|at| Junction::new(Uuid::new_random(), at));
    let [a, b] = [0, 1].map(|i| TraceAnchor::Junction(ends[i].uuid()));
    let vcc = f.vcc;
    add(f, vcc, vec![], ends.to_vec(), vec![line(layer, 0.5, a, b)]);
}

fn add_pour(f: &mut Fixture) {
    let area = Path::rect(pt(-2., -2.), pt(11., 2.));
    let mut pour = BoardPlane::new(Uuid::new_random(), TOP, Some(f.gnd), area);
    pour.set_min_clearance_to_board(UnsignedLength::ZERO);
    pour.set_connect_style(PlaneConnectStyle::Solid);
    f.p.add_board_plane(f.board, pour).unwrap();
}

fn measure(f: &mut Fixture) -> CopperWidth {
    f.p.rebuild_planes(f.board, None).unwrap();
    let to = BTreeSet::from([f.r2]);
    let found = f.p.copper_widths(f.board, f.gnd, Some(f.r1), &to);
    found.unwrap().unwrap().to.remove(&f.r2).unwrap()
}

#[track_caller]
fn assert_width(found: &CopperWidth, expected: f64) {
    // Half a cell of the grid at least.
    let error = (found.width_mm - expected).abs();
    let allowed = (0.12 * expected).max(0.026);
    assert!(error < allowed, "{found:?} instead of {expected} mm");
}

#[test]
fn a_trace_is_as_wide_as_it_is() {
    for width in [0.15, 0.4, 0.9] {
        let mut f = Fixture::with_devices();
        assert_eq!(measure(&mut f).width_mm, 0.);
        // Slanted, so the cut has no direction of the grid.
        let bend = Junction::new(Uuid::new_random(), pt(4., 2.));
        let [a, b] = [f.pad_anchor(f.r1, 0), f.pad_anchor(f.r2, 0)];
        let j = TraceAnchor::Junction(bend.uuid());
        let traces = vec![line(TOP, 1., a, j), line(TOP, width, j, b)];
        let gnd = f.gnd;
        add(&mut f, gnd, vec![], vec![bend], traces);
        let found = measure(&mut f);
        assert_width(&found, width);
        assert_eq!(found.layers, BTreeSet::from([TOP]));
        let (x, _) = found.at_mm.unwrap();
        assert!((4. ..9.).contains(&x), "{found:?}");
    }
}

#[test]
fn a_foreign_trace_narrows_a_pour() {
    let mut f = Fixture::with_devices();
    add_pour(&mut f);
    // Between pads of R1: 0.5 mm above VCC and 1.25 mm below.
    let whole = measure(&mut f);
    assert_width(&whole, 1.75);
    add_foreign(&mut f, TOP, pt(4., -4.), pt(4., 1.));
    let cut = measure(&mut f);
    assert_width(&cut, 0.5);
    let (x, y) = cut.at_mm.unwrap();
    assert!((x - 4.).abs() < 0.3 && (y - 1.75).abs() < 0.2, "{cut:?}");

    // The same trace below the pour changes nothing.
    let mut f = Fixture::with_devices();
    add_pour(&mut f);
    add_foreign(&mut f, BOTTOM, pt(4., -4.), pt(4., 1.));
    assert_eq!(measure(&mut f), whole);
}

#[test]
fn parallel_vias_add_up() {
    for count in 1..=3 {
        let mut f = Fixture::with_devices();
        let [a, b] = [f.pad_anchor(f.r1, 0), f.pad_anchor(f.r2, 0)];
        let gnd = f.gnd;
        // All of it goes to the bottom at x = 3 and comes back at x = 8.
        let mut vias = Vec::new();
        let mut traces = Vec::new();
        let mut rows = Vec::new();
        for x in [3., 8.] {
            let row: Vec<_> = (0..count).map(|i| via(pt(x, f64::from(i)))).collect();
            let ends: Vec<_> = row.iter().map(|v| TraceAnchor::Via(v.uuid())).collect();
            for pair in ends.windows(2) {
                traces.push(line(TOP, 1.5, pair[0], pair[1]));
                traces.push(line(BOTTOM, 1.5, pair[0], pair[1]));
            }
            vias.extend(row);
            rows.push(ends);
        }
        traces.push(line(TOP, 3., a, rows[0][0]));
        traces.push(line(TOP, 3., rows[1][0], b));
        traces.push(line(BOTTOM, 3., rows[0][0], rows[1][0]));
        add(&mut f, gnd, vias, vec![], traces);
        let found = measure(&mut f);
        // Twice the drill each.
        assert_width(&found, 0.6 * f64::from(count));
        assert_eq!(found.layers, BTreeSet::from([TOP, BOTTOM]));
    }
}

#[test]
fn the_parts_of_a_pour_are_measured_from_the_largest_one() {
    let mut f = Fixture::with_devices();
    let nets = BTreeSet::from([f.gnd, f.vcc]);
    // No pour, no parts on it.
    f.p.rebuild_planes(f.board, None).unwrap();
    let found = f.p.pour_widths(f.board, &nets).unwrap();
    assert!(found.iter().all(|net| net.net != f.gnd), "{found:?}");
    add_pour(&mut f);
    let expected = measure(&mut f);
    let found = f.p.pour_widths(f.board, &nets).unwrap();
    let [net] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!(net.net, f.gnd);
    let (to, width) = net.to.first_key_value().unwrap();
    assert_eq!(
        BTreeSet::from([net.from, *to]),
        BTreeSet::from([f.r1, f.r2])
    );
    assert_width(width, expected.width_mm);
    assert!(expected.width_mm < WIDEST_MM);
    // The same without a choice of parts, or to one of them.
    let none = BTreeSet::new();
    let same = f.p.copper_widths(f.board, f.gnd, None, &none).unwrap();
    assert_eq!(same.as_ref(), Some(net));
    let back = BTreeSet::from([net.from]);
    let back = f.p.copper_widths(f.board, f.gnd, None, &back).unwrap();
    let back = back.unwrap();
    assert_eq!((back.from, back.to.len()), (*to, 1));
    // VCC has one part and no pour here.
    let vcc = f.p.copper_widths(f.board, f.vcc, None, &none).unwrap();
    assert_eq!(vcc, None);
    let to = BTreeSet::from([f.r2]);
    let vcc = f.p.copper_widths(f.board, f.vcc, Some(f.r1), &to).unwrap();
    assert!(vcc.unwrap().to.is_empty());
}
