//! Tests of `ComposeSchematic`: drawing a page from its circuit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use foilfern_core::fileio::FilePath;
use foilfern_core::project::{ComponentInstanceId, ComponentSignalRef, NetSignalId, Project};
use foilfern_core::types::{CircuitIdentifier, ElementName, Layer, Uuid};
use foilfern_editor::commands::*;
use foilfern_editor::{DirectoryLibrarySource, ProjectEditor};
use foilfern_scene::{ColorScheme, SchematicScene, annotation_overlaps};

use crate::helpers::{
    copy_dir, create_editor, create_project, lib, mm, run_cli_erc, test_data_dir,
};

/// Symbol "Demo Symbol" and its component.
const DEMO_SYMBOL: &str = "35aad2af-5cd4-42ae-8576-fe7febad0d8a";
const DEMO_COMPONENT: &str = "45022bef-9310-4aa2-92ef-acec1b95aa4e";

/// A resistor or capacitor between two nets, placed on top of the others.
fn part(editor: &mut ProjectEditor, component: Uuid, name: &str, nets: [&str; 2]) -> Uuid {
    let added = editor
        .execute(AddComponent {
            name: Some(CircuitIdentifier::new(name).unwrap()),
            value: Some("100nF".into()),
            place: Some(SymbolPlacement {
                schematic: None,
                position: mm(0.0, 0.0),
                rotation: Default::default(),
                mirrored: false,
                gate_offset: None,
            }),
            ..AddComponent::new(component)
        })
        .unwrap();
    let p = editor.project();
    let instance = p.circuit().component_instance(added.component).unwrap();
    let signals: Vec<Uuid> = p
        .library()
        .component(&instance.lib_component())
        .unwrap()
        .signals()
        .iter()
        .map(|s| s.uuid())
        .collect();
    for (signal, net) in signals.into_iter().zip(nets) {
        editor
            .execute(AssignNet(ConnectNet {
                net: Some(CircuitIdentifier::new(net).unwrap()),
                signals: vec![ComponentSignalRef {
                    component: added.component,
                    signal,
                }],
                max_wire_length: None,
            }))
            .unwrap();
    }
    added.component.0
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
    // A divider with filter, a decoupling bank and an indicator chain.
    part(&mut editor, lib::resistor(), "R1", ["VIN", "SENSE"]);
    part(&mut editor, lib::resistor(), "R2", ["SENSE", "GND"]);
    part(&mut editor, lib::capacitor(), "C1", ["SENSE", "GND"]);
    part(&mut editor, lib::resistor(), "R3", ["SENSE", "ADC"]);
    part(&mut editor, lib::capacitor(), "C2", ["+3V3", "GND"]);
    part(&mut editor, lib::capacitor(), "C3", ["+3V3", "GND"]);
    part(&mut editor, lib::resistor(), "R4", ["+3V3", "MID"]);
    part(&mut editor, lib::resistor(), "R5", ["MID", "GND"]);
    (tmp, editor)
}

type Nets = BTreeMap<(ComponentInstanceId, Uuid), Option<NetSignalId>>;

/// The nets of all components which are not supply symbols.
fn nets(p: &Project) -> Nets {
    p.circuit()
        .component_instances()
        .iter()
        .filter(|(_, c)| {
            !p.library()
                .component(&c.lib_component())
                .unwrap()
                .schematic_only()
        })
        .flat_map(|(id, c)| c.signals().iter().map(|(s, v)| ((*id, *s), v.net())))
        .collect()
}

#[test]
fn a_page_is_drawn_from_its_circuit_with_supply_symbols() {
    let (tmp, mut editor) = setup();
    let before = nets(editor.project());
    let done = editor.execute(ComposeSchematic::default()).unwrap();
    let p = editor.project();
    assert_eq!(nets(p), before);
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    let sheet = &p.schematics()[0];
    // Every pin is drawn, and all wires are horizontal or vertical.
    let mut grounds = 0;
    for (id, symbol) in sheet.symbols() {
        for pin in symbol.pins(p.view()).unwrap() {
            assert!(
                sheet.pin_net_segment(*id, pin.uuid()).is_some(),
                "{} is not wired",
                symbol.name(p.view()).unwrap()
            );
        }
        let component = p.circuit().component_instance(symbol.component()).unwrap();
        grounds += usize::from(component.value() == "GND");
    }
    assert!(
        grounds > 0 && done.supplies > grounds,
        "{grounds} grounds of {done:?}"
    );
    let scene = SchematicScene::build(p, sheet.id(), &ColorScheme::SCHEMATIC_LIGHT).unwrap();
    assert!(annotation_overlaps(&scene, None).is_empty());
    // Parts on one supply share a block.
    let block = |name: &str| {
        done.blocks
            .iter()
            .position(|(_, parts)| parts.iter().any(|p| p == name))
    };
    assert_eq!(block("C2"), block("C3"));
    assert_ne!(block("C2"), block("C1"));
    let mut wires = Vec::new();
    for (id, segment) in sheet.net_segments() {
        for line in segment.lines().values() {
            let a = sheet
                .net_line_anchor_position(*id, line.p1(), p.view())
                .unwrap();
            let b = sheet
                .net_line_anchor_position(*id, line.p2(), p.view())
                .unwrap();
            assert!(a.x == b.x || a.y == b.y, "{a:?} {b:?}");
            wires.push((segment.net(), a, b));
        }
    }
    // Wires of different nets do not touch.
    for (i, (net, a, b)) in wires.iter().enumerate() {
        for (other, c, d) in &wires[i + 1..] {
            if net == other {
                continue;
            }
            let apart = a.x.max(b.x) < c.x.min(d.x)
                || c.x.max(d.x) < a.x.min(b.x)
                || a.y.max(b.y) < c.y.min(d.y)
                || c.y.max(d.y) < a.y.min(b.y);
            assert!(apart, "{a:?} {b:?} meets {c:?} {d:?}");
        }
    }
    // Grounds and rails need no labels; decoupling shares one ground.
    for segment in sheet.net_segments().values() {
        let name = p
            .circuit()
            .net_signal(segment.net())
            .unwrap()
            .name()
            .as_str();
        assert!(
            segment.labels().is_empty() || !["GND", "VIN", "+3V3"].contains(&name),
            "{name} is labeled"
        );
    }
    editor.save().unwrap();
    // Two nets of this circuit end at a single pin. Nothing else is wrong.
    if let Some((_, output)) = run_cli_erc(tmp.path()) {
        assert!(output.contains("Non-approved messages: 2"), "{output}");
        for net in ["ADC", "VIN"] {
            let finding = format!("Less than two pins in net: '{net}'");
            assert!(output.contains(&finding), "{output}");
        }
    }
}

#[test]
fn composing_again_replaces_the_drawing_and_undo_restores_it() {
    let (_tmp, mut editor) = setup();
    let ids: BTreeMap<String, ComponentInstanceId> = editor
        .project()
        .circuit()
        .component_instances()
        .iter()
        .map(|(id, c)| (c.name().to_string(), *id))
        .collect();
    let command = ComposeSchematic {
        blocks: vec![
            ComposeBlock {
                title: "Input".into(),
                components: ["R1", "R2", "C1", "R3"].map(|n| ids[n]).to_vec(),
            },
            ComposeBlock {
                title: "Supply".into(),
                components: ["C2", "C3", "R4", "R5"].map(|n| ids[n]).to_vec(),
            },
        ],
        ..Default::default()
    };
    let start = editor.project().schematics()[0].clone();
    let first = editor.execute(command.clone()).unwrap();
    let count = |editor: &ProjectEditor| {
        let s = &editor.project().schematics()[0];
        let frames = s
            .polygons()
            .values()
            .filter(|p| p.layer() == Layer::SCHEMATIC_GUIDE)
            .count();
        let titles: BTreeSet<String> = s.texts().values().map(|t| t.text().clone()).collect();
        (s.symbols().len(), s.net_segments().len(), frames, titles)
    };
    let counts = count(&editor);
    assert_eq!(counts.2, 2);
    assert_eq!(counts.3, ["Input", "Supply"].map(String::from).into());
    let second = editor.execute(command.clone()).unwrap();
    assert_eq!(count(&editor), counts);
    assert_eq!(first, second);
    editor.undo().unwrap();
    editor.undo().unwrap();
    assert_eq!(editor.project().schematics()[0], start);

    let twice = ComposeSchematic {
        blocks: vec![ComposeBlock {
            title: "Twice".into(),
            components: vec![ids["R1"], ids["R1"]],
        }],
        ..Default::default()
    };
    let error = editor.execute(twice).unwrap_err().to_string();
    assert!(
        error.contains("R1 is listed in more than one block"),
        "{error}"
    );
}

/// Whether composing moves the pins of an eight-pin box whose component
/// shows them as `text` ("signal" or "none").
fn box_is_regrouped(text: &str) -> bool {
    let tmp = tempfile::tempdir().unwrap();
    // The demo symbol without its artwork is a plain box.
    let library = tmp.path().join("lib");
    for (kind, id) in [("sym", DEMO_SYMBOL), ("cmp", DEMO_COMPONENT)] {
        let source = test_data_dir()
            .join("libraries/Populated Library.lplib")
            .join(kind)
            .join(id);
        copy_dir(&source, &library.join(kind).join(id));
    }
    let rewrite = |path: PathBuf, edit: &dyn Fn(String) -> String| {
        let content = edit(std::fs::read_to_string(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, content).unwrap();
    };
    rewrite(
        library.join("sym").join(DEMO_SYMBOL).join("symbol.lp"),
        &|content| {
            let artwork = content.find(" (circle ").unwrap();
            format!("{})\n", &content[..artwork])
                .replace("(angle 75.0)", "(angle 0.0)")
                .replace("(angle -180.0)", "(angle 0.0)")
        },
    );
    rewrite(
        library
            .join("cmp")
            .join(DEMO_COMPONENT)
            .join("component.lp"),
        &|content| content.replace("(text signal)", &format!("(text {text})")),
    );
    // On equal versions the first library wins.
    let source = DirectoryLibrarySource::from_libraries([
        &FilePath::new(&library).unwrap(),
        &FilePath::new(test_data_dir().join("libraries/Populated Library.lplib")).unwrap(),
    ])
    .unwrap();

    let mut editor = ProjectEditor::with_source(
        create_project(&tmp.path().join("project")),
        Arc::new(source),
    );
    editor
        .execute(AddSchematic {
            name: ElementName::new("Main").unwrap(),
            index: None,
        })
        .unwrap();
    let added = editor
        .execute(AddComponent {
            symbol_variant: Some("33ab3786-b0b4-426b-9177-44b103f272ab".parse().unwrap()),
            place: Some(SymbolPlacement {
                schematic: None,
                position: mm(50.8, 50.8),
                rotation: Default::default(),
                mirrored: false,
                gate_offset: None,
            }),
            ..AddComponent::new(DEMO_COMPONENT.parse().unwrap())
        })
        .unwrap();
    let signals: Vec<Uuid> = editor
        .project()
        .library()
        .component(&DEMO_COMPONENT.parse().unwrap())
        .unwrap()
        .signals()
        .iter()
        .map(|s| s.uuid())
        .collect();
    for (signal, net) in signals.into_iter().zip(["VIN", "GND", "SDA", "SCL"]) {
        editor
            .execute(AssignNet(ConnectNet {
                net: Some(CircuitIdentifier::new(net).unwrap()),
                signals: vec![ComponentSignalRef {
                    component: added.component,
                    signal,
                }],
                max_wire_length: None,
            }))
            .unwrap();
    }
    let pins = |editor: &ProjectEditor| {
        editor
            .project()
            .library()
            .symbol(&DEMO_SYMBOL.parse().unwrap())
            .unwrap()
            .pins()
            .clone()
    };
    let before = pins(&editor);
    editor.execute(ComposeSchematic::default()).unwrap();
    pins(&editor) != before
}

#[test]
fn pins_without_a_visible_name_keep_their_places() {
    assert!(box_is_regrouped("signal"));
    assert!(!box_is_regrouped("none"));
}

#[test]
fn the_drawing_stays_inside_the_sheet_frame() {
    let (_tmp, mut editor) = setup();
    let frame = editor
        .execute(AddComponent {
            place: Some(SymbolPlacement {
                schematic: None,
                position: mm(50.8, 25.4),
                rotation: Default::default(),
                mirrored: false,
                gate_offset: None,
            }),
            ..AddComponent::new(lib::frame())
        })
        .unwrap();
    let done = editor.execute(ComposeSchematic::default()).unwrap();
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    let p = editor.project();
    let sheet = &p.schematics()[0];
    let symbol = &sheet.symbols()[&frame.symbols[0]];
    assert_eq!(symbol.position(), mm(50.8, 25.4));
    let lib = symbol.resolve(p.view()).unwrap().lib_symbol;
    let area = library_symbol_rect(lib, false).translated(symbol.position());
    for polygon in sheet.polygons().values() {
        for vertex in polygon.path().vertices() {
            let at = vertex.pos;
            assert!(
                area.min.x < at.x && at.x < area.max.x && area.min.y < at.y && at.y < area.max.y,
                "{at:?} is outside {area:?}"
            );
        }
    }
}
