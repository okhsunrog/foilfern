//! Names of placed parts: arranged all at once, hidden and shown.

use foilfern_core::project::board::BoardStrokeTextData;
use foilfern_core::project::{BoardId, BoardMutation, Mutation};
use foilfern_core::types::Uuid;
use foilfern_mcp::Session;
use foilfern_mcp::outcome::ToolOutput;
use foilfern_mcp::tools::{board_edit, legend_arrange, texts};
use serde_json::{Value, json};

use crate::routing_candidates::{args, board_session, board_value};

fn arrange(session: &mut Session, request: Value) -> ToolOutput {
    legend_arrange::legend_arrange(session, args(request)).unwrap()
}

fn edit(session: &mut Session, request: Value) -> ToolOutput {
    texts::board_text_edit(session, args(request)).unwrap()
}

/// The printed names, with their places.
fn names(session: &Session) -> Vec<(String, Value)> {
    let list = board_edit::board_legend_list(session, args(json!({}))).unwrap();
    let texts = list.result["texts"].as_array().unwrap().iter();
    let names = texts.filter(|text| text["text"] == "{{NAME}}");
    let name = |text: &Value| text["rendered_text"].as_str().unwrap().to_owned();
    let mut names: Vec<_> = names.map(|t| (name(t), t["position"].clone())).collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    names
}

/// R1 and R2 side by side, with a label where a name would like to be.
fn crowded(dir: &std::path::Path) -> Session {
    let mut session = board_session(dir);
    for (part, x) in [("R1", 14.0), ("R2", 16.2)] {
        let place = json!({"component": part, "position": {"x": x, "y": 10}});
        board_edit::device_place(&mut session, args(place)).unwrap();
    }
    let label = json!({"text": "SUPPLY", "position": {"x": 15, "y": 12.5}});
    edit(&mut session, json!({"add": [label]}));
    session
}

#[test]
fn names_of_placed_parts_find_clear_places_in_one_step() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = crowded(temp.path());
    let before = board_value(&session);
    let steps = session.project().unwrap().editor.undo_stack().index();
    let done = arrange(&mut session, json!({}));
    assert_eq!(done.result["without_place"], json!([]), "{:#}", done.result);
    assert_eq!(done.result["placed"].as_array().unwrap().len(), 2);
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    let index = session.project().unwrap().editor.undo_stack().index();
    assert_eq!(index, steps + 1);
    // The check of the texts agrees that they are clear.
    let placed = names(&session);
    let targets = board_edit::board_legend_list(&session, args(json!({}))).unwrap();
    for text in targets.result["texts"].as_array().unwrap() {
        if text["text"] == "{{NAME}}" {
            let same = json!({"target": text["target"], "position": text["position"]});
            let checked = edit(&mut session, json!({"change": [same]}));
            assert_eq!(
                checked.result["texts"][0]["check"]["clear"], true,
                "{checked:?}"
            );
        }
    }
    // A second run finds nothing to do for one part, and leaves the other.
    let again = arrange(&mut session, json!({"parts": ["R1"]}));
    assert_eq!(again.result["placed"].as_array().unwrap().len(), 1);
    assert_eq!(names(&session)[1], placed[1]);
    while session.project().unwrap().editor.undo_stack().index() > steps {
        session.project_mut().unwrap().editor.undo().unwrap();
    }
    assert_eq!(board_value(&session), before);
}

#[test]
fn names_without_a_place_are_listed_or_hidden() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = crowded(temp.path());
    let around = [(6, 10), (14, 18), (24, 10)];
    let label = |(x, y)| json!({"text": "WALL", "position": {"x": x, "y": y}, "height_mm": 4});
    edit(&mut session, json!({"add": around.map(label)}));
    let large = |hide: bool| {
        json!({"height_mm": 9, "stroke_width_mm": 0.5, "except": ["R2"],
            "hide_without_place": hide})
    };
    let kept = names(&session);
    let listed = arrange(&mut session, large(false));
    let row = &listed.result["without_place"][0];
    assert_eq!(
        (&row["part"], &row["hidden"]),
        (&json!("R1"), &json!(false))
    );
    assert!(!row["between"].as_array().unwrap().is_empty(), "{row}");
    assert!(listed.warnings[0].contains("No clear place for R1"));
    assert_eq!(names(&session), kept);

    let hidden = arrange(&mut session, large(true));
    assert_eq!(hidden.result["without_place"][0]["hidden"], true);
    assert_eq!(names(&session), kept[1..]);
    // A hidden name has nothing to arrange, until it is shown again.
    let request = args(json!({"parts": ["R1"]}));
    let error = legend_arrange::legend_arrange(&mut session, request).unwrap_err();
    assert!(error.message.contains("unlocked, printed name"));
    edit(&mut session, json!({"show": ["R1"]}));
    assert_eq!(names(&session).len(), 2);
    // Or it is arranged together with the others, at a usual height.
    edit(&mut session, json!({"hide": ["R1"]}));
    let shown = arrange(&mut session, json!({"include_hidden": true}));
    let placed = shown.result["placed"].as_array().unwrap();
    assert_eq!(placed.len(), 2, "{:#}", shown.result);
}

/// Imported footprints can print the name twice, for example once more in the
/// middle of the part.
#[test]
fn a_part_with_two_names_is_skipped_and_the_others_are_arranged() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = crowded(temp.path());
    let open = session.project_mut().unwrap();
    let project = open.project();
    let (r1, _) = foilfern_mcp::resolve::component(project, "R1").unwrap();
    let board = &project.boards()[0];
    let mut device = board.device(r1).unwrap().clone();
    let name = device
        .stroke_texts()
        .values()
        .find(|t| t.text() == "{{NAME}}");
    let name = name.unwrap();
    device.insert_stroke_text(BoardStrokeTextData::new(
        Uuid::new_random(),
        name.layer(),
        name.text(),
        device.position(),
        name.rotation(),
        name.height(),
        name.stroke_width(),
        name.letter_spacing(),
        name.line_spacing(),
        name.align(),
        name.mirrored(),
        name.auto_rotate(),
        false,
    ));
    let twice = BoardMutation::UpdateDevice {
        board: BoardId(board.uuid()),
        device,
    };
    open.editor
        .apply_mutations("Print the name twice", vec![Mutation::Board(twice)])
        .unwrap();
    let done = arrange(&mut session, json!({}));
    assert_eq!(done.result["placed"].as_array().unwrap().len(), 1);
    assert_eq!(done.result["placed"][0]["part"], "R2");
    assert_eq!(
        done.result["skipped"],
        json!([{"part": "R1", "reason": "unusual_name_field"}])
    );
}

#[test]
fn single_names_are_hidden_and_shown() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = crowded(temp.path());
    let all = names(&session);
    let done = edit(&mut session, json!({"hide": ["R2"]}));
    assert!(
        done.summary.contains("Hid 1 and showed 0"),
        "{}",
        done.summary
    );
    assert_eq!(names(&session), all[..1]);
    // Once more changes nothing, and showing gives the default place back.
    edit(&mut session, json!({"hide": ["R2"], "show": ["R1"]}));
    assert_eq!(names(&session), all[..1]);
    let done = edit(&mut session, json!({"show": ["R2"]}));
    assert_eq!(names(&session).len(), 2);
    assert_eq!(done.result["texts"][0]["rendered_text"], "R2");
    let missing = texts::board_text_edit(&mut session, args(json!({"hide": ["R9"]})));
    assert!(missing.unwrap_err().message.contains("R9"));
}
