//! Complete documents, connectivity-driven placement and error recovery.

use foilfern_mcp::tools::{design, library, project};
use foilfern_mcp::{Session, ToolError};
use serde_json::{Value, json};
use std::path::Path;

fn setup(root: &Path) -> (Session, Value) {
    let mut session = Session::new();
    let ws = project::workspace_open(
        &mut session,
        serde_json::from_value(json!({"path":root.join("workspace")})).unwrap(),
        true,
    )
    .unwrap();
    crate::common::install_populated_library(Path::new(
        ws.result["libraries_path"].as_str().unwrap(),
    ));
    library::library_rescan(&session).unwrap();
    project::project_create(
        &mut session,
        serde_json::from_value(json!({"name":"Anchor checks"})).unwrap(),
    )
    .unwrap();
    let dev = library::library_search(
        &session,
        serde_json::from_value(json!({"query":"R-0805","kind":"device"})).unwrap(),
    )
    .unwrap();
    (session, dev.result["elements"][0]["uuid"].clone())
}

fn part(device: &Value, n: usize, nets: Value) -> Value {
    json!({"device":device,"designator":format!("R{n}"),"value":"1k","connections":nets})
}

fn preview(session: &mut Session, mut doc: Value) -> Result<Value, ToolError> {
    doc["include_images"] = json!(false);
    design::preview(session, serde_json::from_value(doc).unwrap()).map(|r| r.result)
}

#[test]
fn explicit_positions_can_use_the_connections_as_the_net_list() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, device) = setup(dir.path());
    let mut fixed = part(&device, 1, json!({"1":"V3_3","2":"GND"}));
    fixed["position"] = json!({"x":50.8,"y":50.8});
    let mut doc = json!({"version":1,"schematic":"Main","add_components":{"r1":fixed}});
    let trial = preview(&mut session, doc.clone()).unwrap();
    assert_eq!(
        trial["diff"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["field"] == "add_net")
            .count(),
        2
    );
    assert!(
        session
            .project()
            .unwrap()
            .project()
            .circuit()
            .net_signals()
            .is_empty()
    );
    doc["add_nets"] = json!(["GND"]);
    let err = preview(&mut session, doc.clone()).unwrap_err();
    assert!(err.message.contains("V3_3") && err.message.contains("add_nets"));
    design::apply(
        &mut session,
        serde_json::from_value(json!({"preview":trial["preview"]})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        session
            .project()
            .unwrap()
            .project()
            .circuit()
            .net_signals()
            .len(),
        2
    );
    assert_eq!(preview(&mut session, doc).unwrap()["diff"], json!([]));
}
