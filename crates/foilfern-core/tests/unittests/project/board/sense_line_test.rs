//! Contacts of sense lines (no upstream counterpart).

use std::collections::BTreeSet;

use foilfern_core::geometry::{Path, TraceAnchor, Via};
use foilfern_core::project::board::{OtherCopper, SenseLine, SenseLineCopper};
use foilfern_core::types::{Layer, MaskConfig, Uuid};

use super::spare_copper_test::{add, add_pour, segment};
use super::{Fixture, pt, trace, trace_on};

const TOP: Layer = Layer::TOP_COPPER;
const BOTTOM: Layer = Layer::BOT_COPPER;

/// Follows the line from R1 to R2. The pours are not filled before.
fn follow(f: &Fixture) -> SenseLineCopper {
    let line = SenseLine {
        net: f.gnd,
        from: (f.r1, f.fpt_pads[0]),
        to: (f.r2, f.fpt_pads[0]),
        taps: BTreeSet::new(),
    };
    let found = f.p.sense_lines(f.board, &[line]).unwrap();
    found.into_iter().next().unwrap()
}

/// A line from R1 at (-1, 0) to R2 at (9, 0), 3 mm above both.
fn with_line() -> (Fixture, Vec<Uuid>) {
    let mut f = Fixture::with_devices();
    let lines = [(0, 2), (2, 3), (3, 1)];
    let traces = add(&mut f, &[(-1., 3.), (9., 3.)], &lines);
    (f, traces)
}

#[test]
fn a_line_may_meet_the_pour_at_its_pad_only() {
    let (mut f, traces) = with_line();
    let alone = follow(&f);
    assert!(alone.reaches && alone.missing.is_empty(), "{alone:?}");
    assert_eq!(alone.traces, traces.into_iter().collect());
    assert_eq!(alone.contacts, []);

    // The pour reaches 0.5 mm beyond the pad where the line comes in.
    add_pour(&mut f, TOP, Path::rect(pt(8., -2.), pt(10., 1.)));
    let [contact] = &follow(&f).contacts[..] else {
        panic!("{:?}", follow(&f));
    };
    assert_eq!((contact.with, contact.layer), (OtherCopper::Pour, TOP));
    assert!((contact.away_mm - 0.5).abs() < 0.01, "{contact:?}");

    // A second one lies across the line.
    add_pour(&mut f, TOP, Path::rect(pt(3., 2.), pt(5., 4.)));
    let [far, near] = &follow(&f).contacts[..] else {
        panic!("{:?}", follow(&f));
    };
    assert_eq!(near, contact);
    let expected = libm::hypot(8.5 - 3., 3.25 - 0.5);
    assert!((far.away_mm - expected).abs() < 0.01, "{far:?}");
}

/// The pads are on the top side only, and still are what the distance is
/// measured from.
#[test]
fn a_contact_on_another_layer_has_a_distance() {
    let mut f = Fixture::with_devices();
    let via = |x: f64| {
        let id = Uuid::new_random();
        Via::new(id, TOP, BOTTOM, pt(x, 3.), None, None, MaskConfig::Off).unwrap()
    };
    let vias = [via(-1.), via(9.)];
    let [a, b] = vias.each_ref().map(|via| TraceAnchor::Via(via.uuid()));
    let traces = vec![
        trace(f.pad_anchor(f.r1, 0), a),
        trace_on(BOTTOM, a, b),
        trace(b, f.pad_anchor(f.r2, 0)),
    ];
    let line = segment(&f, vias.to_vec(), vec![], traces);
    f.p.add_board_net_segment(f.board, line).unwrap();
    add_pour(&mut f, BOTTOM, Path::rect(pt(3., 2.), pt(5., 4.)));
    let found = follow(&f);
    let [contact] = &found.contacts[..] else {
        panic!("{found:?}");
    };
    assert_eq!((contact.with, contact.layer), (OtherCopper::Pour, BOTTOM));
    let expected = libm::hypot(8.5 - 3., 3.25 - 0.5);
    assert!((contact.away_mm - expected).abs() < 0.01, "{contact:?}");
}

#[test]
fn other_traces_count_unless_they_are_part_of_the_line() {
    let mut f = Fixture::with_devices();
    // One leaves the last pad, the other lies on the line without a joint.
    let at = [(-1., 3.), (9., 3.), (9., -4.)];
    add(&mut f, &at, &[(0, 2), (2, 3), (3, 1), (1, 4)]);
    let loose = add(&mut f, &[(2., 3.), (2., 6.)], &[(2, 3)]);
    let found = follow(&f);
    let far: Vec<_> = found.contacts.iter().filter(|c| c.away_mm > 0.).collect();
    let [contact] = &far[..] else {
        panic!("{found:?}");
    };
    assert_eq!(contact.with, OtherCopper::Trace(loose[0]));
    assert_eq!(found.traces.len(), 3);
}

#[test]
fn a_line_which_ends_early_does_not_reach_the_pad() {
    let mut f = Fixture::with_devices();
    add(&mut f, &[(-1., 3.)], &[(0, 2)]);
    let found = follow(&f);
    assert!(!found.reaches);
    assert_eq!((found.traces.len(), found.contacts.len()), (1, 0));
}
