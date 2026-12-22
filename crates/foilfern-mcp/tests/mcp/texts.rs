//! Board texts, page notes and the text checks of design previews.

use std::path::Path;

use foilfern_mcp::Session;
use foilfern_mcp::error::ErrorKind;
use foilfern_mcp::tools::{board_edit, design, layout, library, project, texts};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Package of the library device C-0805.
const C0805_PACKAGE: &str = "60b715fa-bd1d-4d96-b153-2a28208f32fb";

fn args<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

/// An empty project; `edit` can change the library before it is scanned.
fn session(dir: &Path, edit: impl FnOnce(&Path)) -> Session {
    let mut session = Session::new();
    let ws =
        project::workspace_open(&mut session, args(json!({"path":dir.join("ws")})), true).unwrap();
    let libraries = Path::new(ws.result["libraries_path"].as_str().unwrap()).to_owned();
    crate::common::install_populated_library(&libraries);
    edit(&libraries.join("local/Populated Library.lplib"));
    library::library_rescan(&session).unwrap();
    project::project_create(&mut session, args(json!({"name":"Texts"}))).unwrap();
    session
}

fn preview(session: &mut Session, mut doc: Value) -> Value {
    doc["version"] = json!(1);
    doc["include_images"] = json!(false);
    design::preview(session, args(doc)).unwrap().result
}

fn device(session: &Session, name: &str) -> Value {
    library::library_search(session, args(json!({"query":name,"kind":"device"})))
        .unwrap()
        .result["elements"][0]["uuid"]
        .clone()
}

/// Adds two parts at the given sheet positions, without applying them.
fn two_parts(session: &mut Session, name: &str, positions: [(f64, f64); 2]) -> Value {
    let device = device(session, name);
    let part = |designator: &str, (x, y): (f64, f64)| {
        json!({"device":device,"designator":designator,"value":"1k",
            "position":{"x":x,"y":y},"connections":{"1":"A","2":"B"}})
    };
    preview(
        session,
        json!({"schematic":"Main","add_components":{
            "p1":part("P1",positions[0]),"p2":part("P2",positions[1])}}),
    )
}

#[test]
fn board_texts_are_added_changed_and_removed_in_one_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session(dir.path(), |_| ());
    let parts = two_parts(&mut session, "C-0805", [(50.8, 50.8), (76.2, 50.8)]);
    design::apply(&mut session, args(json!({"preview":parts["preview"]}))).unwrap();
    board_edit::board_set_outline(&mut session, args(json!({"width":30,"height":20}))).unwrap();
    board_edit::device_place(
        &mut session,
        args(json!({"component":"P1","position":{"x":10,"y":10}})),
    )
    .unwrap();
    let before = session.project().unwrap().project().boards()[0].clone();

    let added = texts::board_text_edit(
        &mut session,
        args(json!({"add":[
            {"text":"3V3","position":{"x":22,"y":15}},
            {"text":"GND","position":{"x":22,"y":5},"layer":"bot_legend","height_mm":1.2},
            {"text":"ON PADS","position":{"x":10,"y":10}}
        ]})),
    )
    .unwrap();
    let rows = added.result["texts"].as_array().unwrap();
    assert_eq!(rows[0]["check"]["clear"], true, "{rows:?}");
    assert_eq!(rows[1]["check"]["clear"], true, "{rows:?}");
    assert_eq!(rows[2]["check"]["clear"], false, "{rows:?}");
    assert_eq!(rows[2]["check"]["courtyards"], json!(["P1"]));
    assert_eq!(added.warnings.len(), 1);
    assert!(
        added.warnings[0].contains("ON PADS") && !added.warnings[0].contains("3V3"),
        "{:?}",
        added.warnings
    );
    {
        let board = &session.project().unwrap().project().boards()[0];
        assert_eq!(board.stroke_texts().len(), before.stroke_texts().len() + 3);
        let bottom = board
            .stroke_texts()
            .values()
            .find(|t| t.text() == "GND")
            .unwrap();
        assert!(bottom.mirrored() && bottom.layer().is_bottom());
    }

    // A board text, a footprint text and a deletion share one undo step.
    let labels = board_edit::board_legend_list(&session, args(json!({})))
        .unwrap()
        .result;
    let name = labels["texts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["component"] == "P1")
        .unwrap()
        .clone();
    let changed = texts::board_text_edit(
        &mut session,
        args(json!({
            "change":[
                {"target":rows[0]["target"],"text":"5V","position":{"x":24,"y":15}},
                {"target":name["target"],"position":{"x":10,"y":14},"height_mm":0.8}
            ],
            "remove":[rows[2]["target"]["uuid"]]
        })),
    )
    .unwrap();
    assert!(changed.warnings.is_empty(), "{:?}", changed.warnings);
    let after = changed.result["texts"].as_array().unwrap();
    assert_eq!(after[0]["rendered_text"], "5V");
    assert_eq!(after[0]["position"], json!({"x":24.0,"y":15.0}));
    assert_eq!(after[1]["rendered_text"], "P1");
    assert_eq!(after[1]["height"], 0.8);
    assert_eq!(changed.result["removed"][0]["text"], "ON PADS");

    // Refusals leave the board alone.
    let revision = session.project().unwrap().project().revision();
    for (edit, message) in [
        (json!({}), "Supply 1-256 texts"),
        (
            json!({"add":[{"text":" ","position":{"x":1,"y":1}}]}),
            "visible characters",
        ),
        (
            json!({"add":[{"text":"A","position":{"x":1,"y":1},"layer":"silk"}]}),
            "Unknown board layer",
        ),
        (json!({"remove":[name["target"]["uuid"]]}), "not found"),
    ] {
        let error = texts::board_text_edit(&mut session, args(edit)).unwrap_err();
        assert!(error.message.contains(message), "{}", error.message);
    }
    assert_eq!(session.project().unwrap().project().revision(), revision);

    let editor = &mut session.project_mut().unwrap().editor;
    editor.undo().unwrap();
    editor.undo().unwrap();
    assert_eq!(session.project().unwrap().project().boards()[0], before);
}

#[test]
fn page_notes_are_found_by_text_or_uuid() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session(dir.path(), |_| ());
    preview_page(&mut session);
    let added = texts::schematic_note_edit(
        &mut session,
        args(json!({"add":[
            {"text":"Fit R1 only for 5 V","position":{"x":50.8,"y":25.4}},
            {"text":"Same","position":{"x":50.8,"y":30.48}},
            {"text":"Same","position":{"x":50.8,"y":35.56},"height_mm":3.0}
        ]})),
    )
    .unwrap()
    .result;
    let notes = |session: &Session| {
        layout::schematic_get(session, args(json!({})))
            .unwrap()
            .result["texts"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(notes(&session).len(), 3);

    let error = texts::schematic_note_edit(&mut session, args(json!({"remove":["Same"]})))
        .unwrap_err()
        .message;
    assert!(error.contains("Several notes"), "{error}");
    let error = texts::schematic_note_edit(&mut session, args(json!({"remove":["Other"]})))
        .unwrap_err()
        .message;
    assert!(error.contains("Fit R1 only for 5 V"), "{error}");
    let twice = json!({"change":[{"note":"Fit R1 only for 5 V","text":"A"}],
        "remove":["Fit R1 only for 5 V"]});
    assert!(texts::schematic_note_edit(&mut session, args(twice)).is_err());
    assert_eq!(notes(&session).len(), 3);

    let edited = texts::schematic_note_edit(
        &mut session,
        args(json!({
            "change":[{"note":"Fit R1 only for 5 V","text":"Fit R1 for 3.3 V","position":{"x":60.96,"y":25.4}}],
            "remove":[added["notes"][2]["uuid"]]
        })),
    )
    .unwrap()
    .result;
    assert_eq!(edited["notes"][0]["uuid"], added["notes"][0]["uuid"]);
    assert_eq!(
        edited["notes"][0]["position"],
        json!({"x":60.96,"y":25.4}),
        "{edited}"
    );
    assert_eq!(edited["removed"][0]["height"], 3.0);
    let texts: Vec<_> = notes(&session)
        .iter()
        .map(|t| t["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(texts.len(), 2);
    assert!(texts.contains(&"Fit R1 for 3.3 V".to_owned()), "{texts:?}");
}

/// Makes sure that the project has the page "Main".
fn preview_page(session: &mut Session) {
    let page = preview(
        session,
        json!({"schematic":"Main","create_schematic":true,"add_nets":["A"]}),
    );
    design::apply(session, args(json!({"preview":page["preview"]}))).unwrap();
}

#[test]
fn applying_a_preview_reports_or_refuses_new_overlaps() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session(dir.path(), |_| ());
    let crowded = two_parts(&mut session, "R-0805", [(50.8, 50.8), (50.8, 53.34)]);
    let count = crowded["annotation_changes"]["introduced"]
        .as_array()
        .unwrap()
        .len();
    assert!(count > 0, "{crowded}");
    let revision = session.project().unwrap().project().revision();
    let error = design::apply(
        &mut session,
        args(json!({"preview":crowded["preview"],"refuse_overlaps":true})),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Refused);
    assert!(
        error.message.contains(&format!("{count} text overlap")),
        "{}",
        error.message
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    // The refused preview stays available.
    let applied = design::apply(&mut session, args(json!({"preview":crowded["preview"]}))).unwrap();
    assert_eq!(applied.result["new_overlaps"], count);
    assert_eq!(applied.warnings.len(), 1, "{:?}", applied.warnings);

    let clean = preview(
        &mut session,
        json!({"schematic":"Main","add_nets":["SPARE"]}),
    );
    let applied = design::apply(
        &mut session,
        args(json!({"preview":clean["preview"],"refuse_overlaps":true})),
    )
    .unwrap();
    assert_eq!(applied.result["new_overlaps"], 0);
    assert!(applied.warnings.is_empty(), "{:?}", applied.warnings);
}

#[test]
fn packed_names_do_not_need_a_courtyard() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session(dir.path(), |library| {
        let file = library.join(format!("pkg/{C0805_PACKAGE}/package.lp"));
        let text = std::fs::read_to_string(&file).unwrap();
        let bare = text.replace("(layer top_courtyard)", "(layer top_documentation)");
        assert_ne!(bare, text);
        std::fs::write(&file, bare).unwrap();
    });
    let parts = two_parts(&mut session, "C-0805", [(50.8, 50.8), (76.2, 50.8)]);
    design::apply(&mut session, args(json!({"preview":parts["preview"]}))).unwrap();
    board_edit::board_set_outline(&mut session, args(json!({"width":30,"height":20}))).unwrap();
    let mut doc = json!({"board_layout":{
        "placements":{"P1":{"position":{"x":8,"y":10}},"P2":{"position":{"x":20,"y":10}}},
        "pack_legend":{"height_mm":0.8,"stroke_width_mm":0.15}}});
    let placed = preview(&mut session, doc.clone());
    let report = &placed["board_layout"];
    assert_eq!(report["applicable"], true, "{report}");
    assert_eq!(
        report["estimated_courtyards"]["components"],
        json!(["P1", "P2"])
    );
    design::apply(&mut session, args(json!({"preview":placed["preview"]}))).unwrap();
    session.project_mut().unwrap().editor.undo().unwrap();
    // A real conflict still stops the placement and names its part.
    doc["board_layout"]["pack_legend"]["labels"] = json!({"P2":{"position":{"x":20,"y":10}}});
    let blocked = preview(&mut session, doc);
    let report = &blocked["board_layout"];
    assert_eq!(report["applicable"], false, "{report}");
    let error = design::apply(&mut session, args(json!({"preview":blocked["preview"]})))
        .unwrap_err()
        .message;
    assert!(error.contains("for the name of P2"), "{error}");
}
