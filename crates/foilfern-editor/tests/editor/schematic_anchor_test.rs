//! Tests of `PlaceAtPin`: placing a part beside a pin of a fixed symbol.

use foilfern_core::geometry::NetLineAnchor;
use foilfern_core::geometry::Text;
use foilfern_core::project::{ComponentSignalRef, Mutation, Project, SchematicMutation};
use foilfern_core::types::{
    Alignment, Angle, CircuitIdentifier, ElementName, Layer, Point, PositiveLength, Uuid,
};
use foilfern_editor::ProjectEditor;
use foilfern_editor::commands::*;

use crate::helpers::{create_editor, lib, mm};

fn add(editor: &mut ProjectEditor, component: Uuid, device: Uuid, at: Point) -> AddedComponent {
    editor
        .execute(AddComponent {
            device: Some(device),
            place: Some(SymbolPlacement {
                schematic: None,
                position: at,
                rotation: Default::default(),
                mirrored: false,
                gate_offset: None,
            }),
            ..AddComponent::new(component)
        })
        .unwrap()
}

/// (position, rotation, library pin UUID) of the placed pin of a component
/// signal.
fn pin(p: &Project, component: &AddedComponent, name: &str) -> (Point, Angle, Uuid) {
    let wanted = signal(p, component, name);
    let sheet = &p.schematics()[0];
    let pin = sheet.symbols()[&component.symbols[0]]
        .pins(p.view())
        .unwrap()
        .into_iter()
        .find(|pin| pin.signal() == wanted)
        .unwrap();
    (pin.position(), pin.rotation(), pin.uuid())
}

fn signal(p: &Project, component: &AddedComponent, name: &str) -> ComponentSignalRef {
    let instance = p.circuit().component_instance(component.component).unwrap();
    let lib = p.library().component(&instance.lib_component()).unwrap();
    ComponentSignalRef {
        component: component.component,
        signal: lib.signals().by_name(name, true).unwrap().uuid(),
    }
}

fn setup() -> (tempfile::TempDir, ProjectEditor) {
    let tmp = tempfile::tempdir().unwrap();
    let mut editor = create_editor(tmp.path());
    editor
        .execute(AddSchematic {
            name: ElementName::new("Main").unwrap(),
            index: None,
        })
        .unwrap();
    (tmp, editor)
}

#[test]
fn test_place_at_pin_aligns_the_facing_pin_on_the_target_axis() {
    let (_tmp, mut editor) = setup();
    let r1 = add(&mut editor, lib::resistor(), lib::r0805(), mm(0.0, 0.0));
    let c1 = add(&mut editor, lib::capacitor(), lib::c0805(), mm(50.8, 50.8));
    let schematic = editor.project().schematics()[0].id();
    let (target, target_rotation, target_pin) = pin(editor.project(), &r1, "2");
    let (_, _, facing) = pin(editor.project(), &c1, "1");
    let placed = editor
        .execute(PlaceAtPin {
            schematic,
            symbol: c1.symbols[0],
            pin: facing,
            target: (r1.symbols[0], target_pin),
            distance: mm(5.08, 0.0).x,
            max_steps: 4,
            orientation: AnchorOrientation::Inline,
            group: Default::default(),
        })
        .unwrap();
    assert_eq!(placed.target, target);
    let (position, rotation, _) = pin(editor.project(), &c1, "1");
    assert_eq!(position, placed.pin);
    // On the target pin's outward axis at the requested distance.
    let delta = position - target;
    assert!(delta.x.to_nm() == 0 || delta.y.to_nm() == 0, "{delta:?}");
    assert_eq!(delta.x.abs() + delta.y.abs(), mm(5.08, 0.0).x);
    // The facing pin points back at the target.
    assert_eq!(
        (rotation + Angle::DEG180).mapped_to_0_360deg(),
        target_rotation.mapped_to_0_360deg()
    );
    assert_eq!(placed.distance, mm(5.08, 0.0).x);

    // A straight automatic wire connects the two pins.
    let pins = vec![
        signal(editor.project(), &r1, "2"),
        signal(editor.project(), &c1, "1"),
    ];
    let net = editor
        .execute(AssignNet(ConnectNet {
            net: Some(CircuitIdentifier::new("DEC").unwrap()),
            signals: pins.clone(),
            max_wire_length: None,
        }))
        .unwrap()
        .net
        .unwrap();
    editor
        .execute(WireGroup {
            schematic,
            net,
            pins,
        })
        .unwrap();
    let sheet = &editor.project().schematics()[0];
    let segment = sheet.net_segments().values().next().unwrap();
    assert_eq!(segment.lines().len(), 1);
    let line = segment.lines().values().next().unwrap();
    assert!(matches!(line.p1(), NetLineAnchor::Pin { .. }));
    assert!(matches!(line.p2(), NetLineAnchor::Pin { .. }));

    // One undo step restores the original placement.
    editor.undo().unwrap();
    editor.undo().unwrap();
    editor.undo().unwrap();
    let (back, _, _) = pin(editor.project(), &c1, "1");
    assert_ne!(back, placed.pin);
}

#[test]
fn test_place_at_pin_steps_past_obstacles_and_reports_failure() {
    let (_tmp, mut editor) = setup();
    let r1 = add(&mut editor, lib::resistor(), lib::r0805(), mm(0.0, 0.0));
    let c1 = add(&mut editor, lib::capacitor(), lib::c0805(), mm(50.8, 50.8));
    let schematic = editor.project().schematics()[0].id();
    let (target, target_rotation, target_pin) = pin(editor.project(), &r1, "2");
    let (before, _, facing) = pin(editor.project(), &c1, "1");
    let outward = (target_rotation + Angle::DEG180).mapped_to_0_360deg();
    let step = |d: f64| {
        let d = mm(d, 0.0).x;
        if outward == Angle::DEG0 {
            Point::new(target.x + d, target.y)
        } else if outward == Angle::DEG180 {
            Point::new(target.x - d, target.y)
        } else if outward == Angle::DEG90 {
            Point::new(target.x, target.y + d)
        } else {
            Point::new(target.x, target.y - d)
        }
    };
    let request = |max_steps| PlaceAtPin {
        schematic,
        symbol: c1.symbols[0],
        pin: facing,
        target: (r1.symbols[0], target_pin),
        distance: mm(5.08, 0.0).x,
        max_steps,
        orientation: AnchorOrientation::Inline,
        group: Default::default(),
    };
    // A page note beside the axis blocks the part at the initial distance
    // but not the straight connection, so the part moves further out.
    let side = |p: Point, d: f64| {
        let d = mm(d, 0.0).x;
        if outward == Angle::DEG0 || outward == Angle::DEG180 {
            Point::new(p.x, p.y + d)
        } else {
            Point::new(p.x + d, p.y)
        }
    };
    editor
        .apply_mutations(
            "Add note",
            vec![Mutation::Schematic(SchematicMutation::AddText {
                schematic,
                text: Text::new(
                    Uuid::new_random(),
                    Layer::SCHEMATIC_COMMENTS,
                    "NOTE",
                    side(step(6.35), 2.54),
                    Angle::DEG0,
                    PositiveLength::new(mm(2.54, 0.0).x).unwrap(),
                    Alignment::default(),
                    false,
                ),
            })],
        )
        .unwrap();
    assert!(editor.execute(request(0)).is_err());
    // The failed attempt changed nothing.
    let (unchanged, _, _) = pin(editor.project(), &c1, "1");
    assert_eq!(unchanged, before);
    let placed = editor.execute(request(16)).unwrap();
    assert!(placed.distance > mm(5.08, 0.0).x, "{placed:?}");
    assert_eq!(placed.pin, step(placed.distance.to_mm()));
    editor.undo().unwrap();

    // A resistor on the axis blocks the connection at every distance.
    let blocker = add(&mut editor, lib::resistor(), lib::r0805(), step(20.32));
    let error = editor.execute(request(16)).unwrap_err().to_string();
    assert!(error.contains("No clear position"), "{error}");
    // The message names the blocking part.
    assert!(error.contains(&blocker.name), "{error}");
    // A symbol still awaiting placement can be ignored without ignoring
    // the note. Once placed, it blocks the corridor again.
    let pending = [blocker.symbols[0]].into_iter().collect();
    assert!(editor.execute(request(0).with_pending(&pending)).is_err());
    let retry = editor.execute(request(16).with_pending(&pending)).unwrap();
    assert_eq!(retry.distance, placed.distance);
    editor.undo().unwrap();
    assert!(editor.execute(request(16)).is_err());
}

#[test]
fn test_wire_group_failure_names_the_blocking_parts() {
    let (_tmp, mut editor) = setup();
    let r1 = add(&mut editor, lib::resistor(), lib::r0805(), mm(0.0, 0.0));
    let r2 = add(&mut editor, lib::resistor(), lib::r0805(), mm(30.48, 0.0));
    let schematic = editor.project().schematics()[0].id();
    let pins = vec![
        signal(editor.project(), &r1, "1"),
        signal(editor.project(), &r2, "1"),
    ];
    let net = editor
        .execute(AssignNet(ConnectNet {
            net: Some(CircuitIdentifier::new("N").unwrap()),
            signals: pins.clone(),
            max_wire_length: None,
        }))
        .unwrap()
        .net
        .unwrap();
    // A large page note covers both resistors, so every route leaving a pin
    // runs into it.
    let mutations = vec![Mutation::Schematic(SchematicMutation::AddText {
        schematic,
        text: Text::new(
            Uuid::new_random(),
            Layer::SCHEMATIC_COMMENTS,
            "WWWWWWWWWWWW",
            mm(-25.4, -20.32),
            Angle::DEG0,
            PositiveLength::new(mm(40.64, 0.0).x).unwrap(),
            Alignment::default(),
            false,
        ),
    })];
    // A third resistor sits between the two pins.
    let wall = add(&mut editor, lib::resistor(), lib::r0805(), mm(15.24, 0.0));
    editor.apply_mutations("Walls", mutations).unwrap();
    let error = editor
        .execute(WireGroup {
            schematic,
            net,
            pins,
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("No clear route"), "{error}");
    assert!(error.contains("nearest unconnected pins"), "{error}");
    assert!(error.contains(&wall.name), "{error}");
    assert!(error.contains("page note"), "{error}");
}

#[test]
fn test_place_at_pin_across_hangs_the_part_beside_the_wire() {
    let (_tmp, mut editor) = setup();
    let r1 = add(&mut editor, lib::resistor(), lib::r0805(), mm(0.0, 0.0));
    let c1 = add(&mut editor, lib::capacitor(), lib::c0805(), mm(50.8, 50.8));
    let schematic = editor.project().schematics()[0].id();
    let (target, target_rotation, target_pin) = pin(editor.project(), &r1, "2");
    let (_, _, facing) = pin(editor.project(), &c1, "1");
    let outward = (target_rotation + Angle::DEG180).mapped_to_0_360deg();
    let horizontal = outward == Angle::DEG0 || outward == Angle::DEG180;
    // Perpendicular to the target pin: below a horizontal wire, right of a
    // vertical one.
    let side = if horizontal { (0, -1) } else { (1, 0) };
    let request = |side| PlaceAtPin {
        schematic,
        symbol: c1.symbols[0],
        pin: facing,
        target: (r1.symbols[0], target_pin),
        distance: mm(7.62, 0.0).x,
        max_steps: 8,
        orientation: AnchorOrientation::Across { side },
        group: Default::default(),
    };
    // A side parallel to the target pin is rejected.
    let parallel = if horizontal { (1, 0) } else { (0, 1) };
    assert!(editor.execute(request(parallel)).is_err());
    let placed = editor.execute(request(side)).unwrap();
    let (position, rotation, _) = pin(editor.project(), &c1, "1");
    assert_eq!(position, placed.pin);
    let delta = position - target;
    assert!(delta.x.to_nm() == 0 || delta.y.to_nm() == 0, "{delta:?}");
    // The facing pin points back at the wire from the chosen side: its
    // outward direction is opposite to `side`.
    let facing_out = (rotation + Angle::DEG180).mapped_to_0_360deg();
    let expected = if side == (0, -1) {
        Angle::DEG90
    } else {
        Angle::DEG180
    };
    assert_eq!(facing_out, expected);
    // The other pin lies further on the chosen side.
    let (other, _, _) = pin(editor.project(), &c1, "2");
    let away = other - position;
    assert!(
        (away.x.to_nm() * side.0 + away.y.to_nm() * side.1) > 0,
        "{away:?}"
    );
}

#[test]
fn support_row_offsets_the_facing_pin_and_undo_restores_it() {
    let (_tmp, mut editor) = setup();
    let root = add(&mut editor, lib::resistor(), lib::r0805(), mm(0.0, 0.0));
    let cap = add(&mut editor, lib::capacitor(), lib::c0805(), mm(50.8, 50.8));
    let (target, angle, target_pin) = pin(editor.project(), &root, "2");
    let original = pin(editor.project(), &cap, "1");
    let horizontal = angle.mapped_to_0_360deg().to_micro_deg() % 180_000_000 == 0;
    let side = if horizontal { (0, -1) } else { (1, 0) };
    let schematic = editor.project().schematics()[0].id();
    let request = |offset| PlaceAtPin {
        schematic,
        symbol: cap.symbols[0],
        pin: original.2,
        target: (root.symbols[0], target_pin),
        distance: mm(10.16, 0.0).x,
        max_steps: 0,
        orientation: AnchorOrientation::Row { side, offset },
        group: Default::default(),
    };
    assert!(editor.execute(request(mm(0.0, 0.0).x)).is_err());
    assert_eq!(pin(editor.project(), &cap, "1"), original);
    let offset = mm(5.08, 0.0).x;
    let placed = editor.execute(request(offset)).unwrap();
    let delta = placed.pin - target;
    assert_eq!(delta.x * side.0 + delta.y * side.1, offset);
    assert_eq!((delta.x * side.1 - delta.y * side.0).abs(), placed.distance);
    editor.undo().unwrap();
    assert_eq!(pin(editor.project(), &cap, "1"), original);
}

fn add_demo(editor: &mut ProjectEditor) -> AddedComponent {
    // Single-gate variant of the upstream Demo Component.
    editor
        .execute(AddComponent {
            symbol_variant: Some("33ab3786-b0b4-426b-9177-44b103f272ab".parse().unwrap()),
            place: Some(SymbolPlacement {
                schematic: None,
                position: mm(0.0, 0.0),
                rotation: Angle::DEG0,
                mirrored: false,
                gate_offset: None,
            }),
            ..AddComponent::new("45022bef-9310-4aa2-92ef-acec1b95aa4e".parse().unwrap())
        })
        .unwrap()
}

#[test]
fn anchor_fields_clear_an_external_pin_name() {
    let (_tmp, mut editor) = setup();
    let schematic = editor.project().schematics()[0].id();
    let demo = add_demo(&mut editor);
    let r = add(&mut editor, lib::resistor(), lib::r0805(), mm(-50.8, 0.0));
    let (_, _, facing) = pin(editor.project(), &demo, "2");
    let (_, _, target) = pin(editor.project(), &r, "2");
    let symbol = demo.symbols[0];
    let instance = &editor.project().schematics()[0].symbols()[&symbol];
    let resolved = instance.resolve(editor.project().view()).unwrap();
    // A pin legend extends past the right edge of the tall symbol.
    let artwork = foilfern_core::project::SymbolArtwork {
        symbol: resolved.gate.symbol_uuid(),
        polygons: resolved.lib_symbol.polygons().clone(),
        pin_name_positions: [(facing, mm(30.48, 0.0))].into(),
    };
    editor
        .apply_mutations(
            "Offset pin name",
            vec![Mutation::SetLibrarySymbolArtwork(artwork)],
        )
        .unwrap();
    let placed = editor
        .execute(PlaceAtPin {
            schematic,
            symbol,
            pin: facing,
            target: (r.symbols[0], target),
            distance: mm(10.16, 0.0).x,
            max_steps: 4,
            orientation: AnchorOrientation::Inline,
            group: Default::default(),
        })
        .unwrap();
    let symbol = &editor.project().schematics()[0].symbols()[&symbol];
    let value = symbol
        .texts()
        .values()
        .find(|t| t.layer() == Layer::SYMBOL_VALUES)
        .unwrap();
    assert!(value.position().x > placed.pin.x + mm(30.48, 0.0).x);
}

#[test]
fn wire_group_escapes_both_pins_around_a_symbol_corner() {
    let (_tmp, mut editor) = setup();
    let schematic = editor.project().schematics()[0].id();
    // Pin 3 blocks
    // the left pin column and a note blocks the row through bottom pin 4.
    let demo = add_demo(&mut editor);
    let pins = vec![
        signal(editor.project(), &demo, "2"),
        signal(editor.project(), &demo, "4"),
    ];
    let net = editor
        .execute(AssignNet(ConnectNet {
            net: Some(CircuitIdentifier::new("DEC").unwrap()),
            signals: pins.clone(),
            max_wire_length: None,
        }))
        .unwrap()
        .net
        .unwrap();
    editor
        .apply_mutations(
            "Note",
            vec![Mutation::Schematic(SchematicMutation::AddText {
                schematic,
                text: Text::new(
                    Uuid::new_random(),
                    Layer::SCHEMATIC_COMMENTS,
                    "X",
                    mm(-5.08, -23.36),
                    Angle::DEG0,
                    PositiveLength::new(mm(1.0, 0.0).x).unwrap(),
                    Alignment::default(),
                    false,
                ),
            })],
        )
        .unwrap();
    editor
        .execute(WireGroup {
            schematic,
            net,
            pins,
        })
        .unwrap();
    let sheet = &editor.project().schematics()[0];
    let segment = sheet.net_segments().values().next().unwrap();
    assert_eq!(segment.lines().len(), 4);
    assert_eq!(segment.junctions().len(), 3);
    editor.undo().unwrap();
    assert!(editor.project().schematics()[0].net_segments().is_empty());
}

#[test]
fn across_part_keeps_its_other_pins_off_the_connection() {
    // The Demo Component has several pins on one edge, like a tactile
    // switch. Hanging it across a wire must not put a second pin of that
    // edge on the straight connection, on either side of the wire.
    for side in [(0, 1), (0, -1)] {
        let (_tmp, mut editor) = setup();
        let schematic = editor.project().schematics()[0].id();
        let demo = add_demo(&mut editor);
        let r = add(&mut editor, lib::resistor(), lib::r0805(), mm(-50.8, 0.0));
        // Pin 1 ends a column of pins, so the others can lie beyond it.
        let (_, _, facing) = pin(editor.project(), &demo, "1");
        let (target, _, target_pin) = pin(editor.project(), &r, "2");
        let placed = editor
            .execute(PlaceAtPin {
                schematic,
                symbol: demo.symbols[0],
                pin: facing,
                target: (r.symbols[0], target_pin),
                distance: mm(7.62, 0.0).x,
                max_steps: 12,
                orientation: AnchorOrientation::Across { side },
                group: Default::default(),
            })
            .unwrap_or_else(|e| panic!("side {side:?}: {e}"));
        let (min_x, max_x) = (target.x.min(placed.pin.x), target.x.max(placed.pin.x));
        let (min_y, max_y) = (target.y.min(placed.pin.y), target.y.max(placed.pin.y));
        let sheet = &editor.project().schematics()[0];
        for other in sheet.symbols()[&demo.symbols[0]]
            .pins(editor.project().view())
            .unwrap()
            .into_iter()
            .filter(|p| p.uuid() != facing)
        {
            let at = other.position();
            let on_connection = (min_x..=max_x).contains(&at.x) && (min_y..=max_y).contains(&at.y);
            assert!(
                !on_connection,
                "side {side:?}: pin {} at {at:?}",
                other.name()
            );
        }
    }
}

#[test]
fn across_middle_pin_reports_its_own_pins_on_the_connection() {
    // A pin between two pins of the same edge cannot hang across a wire.
    let (_tmp, mut editor) = setup();
    let schematic = editor.project().schematics()[0].id();
    let demo = add_demo(&mut editor);
    let r = add(&mut editor, lib::resistor(), lib::r0805(), mm(-50.8, 0.0));
    let (_, _, facing) = pin(editor.project(), &demo, "2");
    let (_, _, target_pin) = pin(editor.project(), &r, "2");
    let error = editor
        .execute(PlaceAtPin {
            schematic,
            symbol: demo.symbols[0],
            pin: facing,
            target: (r.symbols[0], target_pin),
            distance: mm(7.62, 0.0).x,
            max_steps: 4,
            orientation: AnchorOrientation::Across { side: (0, 1) },
            group: Default::default(),
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("its own pin"), "{error}");
}
