//! Copper left for the current of a supply when other copper cuts its pour.

use foilfern_mcp::Session;
use foilfern_mcp::outcome::ToolOutput;
use foilfern_mcp::tools::{board_edit, pour_width, routing};
use serde_json::{Value, json};

use crate::routing_candidates::{args, board_session};

/// R1 and R2 on a pour of A, 16 x 5 mm.
fn supply_session(dir: &std::path::Path) -> Session {
    let mut session = board_session(dir);
    let outline = [[2, 5], [18, 5], [18, 10], [2, 10]].map(|[x, y]| json!({"x": x, "y": y}));
    let pour = json!({"net": "A", "layer": "top", "connect_style": "solid", "outline": outline});
    board_edit::plane_add(&mut session, args(pour)).unwrap();
    session
}

fn copper(session: &mut Session, request: Value) -> ToolOutput {
    let job = routing::prepare_copper_job(session, args(request)).unwrap();
    routing::finish_prepare(session, routing::run_job(job).unwrap()).unwrap()
}

/// B from R1 to R2, with a dip into the pour which leaves 1.2 mm below it.
fn dip(layer: &str) -> Value {
    let points = [[10., 11.], [10., 6.5], [11., 6.5], [11., 11.]];
    let points = points.map(|[x, y]| json!({"x": x, "y": y}));
    let [from, to] = if layer == "top" {
        ["R1.2", "R2.2"].map(Value::from)
    } else {
        ["a", "b"].map(|label| json!({"via": label}))
    };
    json!({"from": from, "to": to, "points": points, "layer": layer, "width": 0.2})
}

fn measure(session: &Session, request: Value) -> ToolOutput {
    pour_width::run(pour_width::prepare(session, args(request)).unwrap()).unwrap()
}

#[test]
fn a_candidate_names_the_place_where_it_cuts_a_supply() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = supply_session(temp.path());
    let whole = measure(&session, json!({"net": "A"})).result;
    let before = whole["to"][0]["width_mm"].as_f64().unwrap();
    assert!(before > 2., "{whole}");
    // Without a net, all nets with a pour, here one.
    let all = measure(&session, json!({})).result;
    let net = |of: &Value| json!([of["net"], of["from"], of["to"]]);
    assert_eq!(all["nets"].as_array().unwrap().len(), 1, "{all}");
    assert_eq!(net(&all["nets"][0]), net(&whole));

    let cut = copper(&mut session, json!({"traces": [dip("top")]}));
    let validation = &cut.result["validation"];
    // Nothing else is wrong with it.
    assert_eq!(validation["acceptable"], true, "{validation:#}");
    let places = validation["narrowed_supplies"].as_array().unwrap();
    let [place] = &places[..] else {
        panic!("{places:?}");
    };
    assert_eq!(place["net"], "A");
    assert_eq!(place["before_mm"], before);
    let width = place["width_mm"].as_f64().unwrap();
    assert!((1.0..1.35).contains(&width), "{place}");
    let at = |i: usize| place["at_mm"][i].as_f64().unwrap();
    assert!(
        (9.5..11.5).contains(&at(0)) && (5.2..6.2).contains(&at(1)),
        "{place}"
    );
    let warning = cut.warnings.iter().find(|w| w.contains("Less copper"));
    let warning = warning.unwrap_or_else(|| panic!("{:?}", cut.warnings));
    assert!(
        warning.contains(&format!("{width} mm of copper at")),
        "{warning}"
    );
    assert!(
        warning.contains(&format!("before {before} mm")),
        "{warning}"
    );
    let named = validation["supply_widths"]["A"].as_str().unwrap();
    assert!(named.starts_with(&format!("{width} mm from R")), "{named}");

    // The applied board reports the same place when asked.
    let key = json!({"candidate": cut.result["candidate"]});
    routing::routing_apply(&mut session, args(key)).unwrap();
    let left = measure(&session, json!({"net": "A", "from": "R1", "to": ["R2"]}));
    assert_eq!(left.result["to"][0]["width_mm"], width, "{}", left.result);
    assert_eq!(left.result["to"][0]["layers"], json!(["top_cu"]));
    assert!(
        left.summary.contains(&format!("{width} mm to R2, at (")),
        "{}",
        left.summary
    );
}

#[test]
fn copper_below_a_supply_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = supply_session(temp.path());
    let via = |label: &str, x: f64| {
        json!({"label": label, "position": {"x": x, "y": 13},
        "net": "B", "drill": 0.3, "size": 0.75})
    };
    let below = copper(
        &mut session,
        json!({"vias": [via("a", 5.), via("b", 15.)], "traces": [
            {"from": "R1.2", "to": {"via": "a"}, "layer": "top", "width": 0.2},
            {"from": "R2.2", "to": {"via": "b"}, "layer": "top", "width": 0.2},
            dip("bottom")]}),
    );
    let validation = &below.result["validation"];
    assert_eq!(validation["acceptable"], true, "{validation:#}");
    assert_eq!(validation["after"]["unrouted"], 0);
    assert!(
        validation.get("narrowed_supplies").is_none(),
        "{validation:#}"
    );
    assert!(validation.get("supply_widths").is_none(), "{validation:#}");
}

#[test]
fn a_width_needs_parts_on_the_net() {
    let temp = tempfile::tempdir().unwrap();
    let session = supply_session(temp.path());
    let fails = |request: Value| {
        let job = pour_width::prepare(&session, args(request));
        let error = job.and_then(pour_width::run).unwrap_err();
        error.message
    };
    assert!(fails(json!({"from": "R1"})).contains("Give net"));
    // No pour of B, and only traces could join its parts.
    assert!(fails(json!({"net": "B"})).contains("No part is in a pour of B"));
    let none = measure(&session, json!({"net": "B", "from": "R1", "to": ["R2"]}));
    assert_eq!(none.result["to"][0]["width_mm"], 0.);
    assert!(fails(json!({"net": "A", "from": "R1", "to": ["R1"]})).contains("No pad on A"));
    assert!(fails(json!({"net": "A", "from": "R9"})).contains("R9"));
}
