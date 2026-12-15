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

#[test]
fn independent_anchor_conflicts_are_reported_together_without_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, device) = setup(dir.path());
    let mut fixed = part(&device, 1, json!({"1":"IN","2":"OUT"}));
    fixed["position"] = json!({"x":50.8,"y":50.8});
    let doc = json!({"version":1,"schematic":"Main","add_components":{
        "root":fixed,"left":part(&device,2,json!({"1":"IN"})),
        "right":part(&device,3,json!({"1":"OUT"}))},
        "anchors":[{"component":"left","pin":"1","target":"root.1","distance":1200.0},
                   {"component":"right","pin":"1","target":"root.2","distance":1300.0}]
    });
    let before = session.project().unwrap().project().revision();
    let err = preview(&mut session, doc).unwrap_err();
    let details = err.details.unwrap();
    let groups = details["anchor_conflicts"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{details}");
    assert_eq!(groups[0]["target"], "root.1");
    assert_eq!(groups[1]["target"], "root.2");
    assert!(
        groups
            .iter()
            .all(|v| v["message"].is_string() && v["suggestion"].is_string())
    );
    assert_eq!(session.project().unwrap().project().revision(), before);
    assert!(
        session
            .project()
            .unwrap()
            .project()
            .circuit()
            .component_instances()
            .is_empty()
    );
}

#[test]
fn a_series_part_and_two_shunts_share_the_facing_pin_without_a_predeclared_wire() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, dev) = setup(dir.path());
    let mut root = part(&dev, 1, json!({"2":"MID"}));
    root["position"] = json!({"x":76.2,"y":76.2});
    let doc = json!({"version":1,"schematic":"Main","add_components":{
        "root":root,"series":part(&dev,2,json!({"1":"MID","2":"OUT"})),
        "near":part(&dev,3,json!({"1":"MID","2":"GND"})),
        "far":part(&dev,4,json!({"1":"OUT","2":"GND"}))},
        "anchors":[{"component":"series","pin":"1","target":"root.2"},
                   {"component":"near","pin":"1","target":"series.1"},
                   {"component":"far","pin":"1","target":"series.2"}]
    });
    let proposed = preview(&mut session, doc.clone()).unwrap();
    let nets = proposed["connectivity"].as_array().unwrap();
    for net in ["MID", "OUT"] {
        assert!(
            nets.iter()
                .any(|v| v["net"] == net && v["drawn"] == "continuous"),
            "{nets:?}"
        );
    }
    design::apply(
        &mut session,
        serde_json::from_value(json!({"preview":proposed["preview"]})).unwrap(),
    )
    .unwrap();
    assert_eq!(preview(&mut session, doc).unwrap()["diff"], json!([]));
}

#[test]
fn an_explicit_bank_checks_all_declared_pin_nets() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, dev) = setup(dir.path());
    let mut root = part(&dev, 1, json!({"1":"VDD","2":"VDD"}));
    root["position"] = json!({"x":101.6,"y":76.2});
    let mut doc = json!({"version":1,"schematic":"Main","add_components":{
        "root":root,"c1":part(&dev,2,json!({"1":"VDD","2":"GND"})),
        "c2":part(&dev,3,json!({"1":"VDD","2":"GND"}))},
        "anchors":[{"component":"c1","pin":"1","target":"root.2","bank_targets":["root.1"]},
                   {"component":"c2","pin":"1","target":"root.2"}]
    });
    let proposed = preview(&mut session, doc.clone()).unwrap();
    let nets = proposed["connectivity"].as_array().unwrap();
    let vdd = nets.iter().find(|v| v["net"] == "VDD").unwrap();
    assert_eq!(vdd["drawn"], "continuous", "{vdd}");
    assert_eq!(vdd["segments"][0]["pins"].as_array().unwrap().len(), 4);
    doc["add_components"]["root"]["connections"]["1"] = json!("OTHER");
    assert!(preview(&mut session, doc).is_err());
}
