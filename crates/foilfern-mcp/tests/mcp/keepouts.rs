//! Areas which pours, traces or parts stay out of.

use foilfern_mcp::Session;
use foilfern_mcp::tools::{board_edit, keepout, layout, output};
use serde_json::{Value, json};

use crate::pours::copper;
use crate::routing_candidates::{args, board_session};

fn add(session: &mut Session, request: Value) -> Value {
    keepout::keepout_add(session, args(request)).unwrap().result
}

fn board(session: &Session) -> Value {
    layout::board_get(session, Default::default())
        .unwrap()
        .result
}

#[test]
fn copper_and_pours_stay_out_of_an_area() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    // Right on the way of A, between R1 at x = 5 and R2 at x = 15.
    let circle = add(&mut session, json!({"center":{"x":10,"y":9},"diameter":5}));
    let area = &circle["keepouts"][0];
    assert_eq!(area["forbid"], json!(["copper", "planes"]));
    assert_eq!(area["layers"], json!(["top_cu", "bot_cu"]));
    assert_eq!(board(&session)["keepouts"], circle["keepouts"]);

    let routed = copper(
        &mut session,
        json!({
            "planes":[{"net":"B","layer":"top"}],
            "traces":[{"from":"R1.1","to":{"x":5,"y":6},"layer":"top","width":0.3}],
            "route":{"nets":["A"],"layers":["top"]}
        }),
    );
    assert_eq!(routed["validation"]["acceptable"], true, "{routed:#}");
    assert_eq!(routed["validation"]["after"]["unrouted"], 0);
    crate::pours::apply(&mut session, &routed);
    let after = board(&session);
    let far = |at: &Value| {
        let of = |axis: &str| at[axis].as_f64().unwrap();
        (of("x") - 10.).hypot(of("y") - 9.)
    };
    for trace in after["traces"].as_array().unwrap() {
        for end in ["from", "to"] {
            assert!(far(&trace[end]["position"]) >= 2.5, "{trace}");
        }
    }
    let drc = output::drc_run(&mut session, Default::default()).unwrap();
    assert_eq!(drc.result["errors"], 0, "{:#}", drc.result);

    // What is there already is found by the check.
    let uuid = area["uuid"].as_str().unwrap().to_owned();
    add(
        &mut session,
        json!({"around":["R1"],"diameter":6,"forbid":["copper"]}),
    );
    let drc = output::drc_run(&mut session, Default::default()).unwrap();
    assert_ne!(drc.result["errors"], 0);
    let all: Vec<String> = board(&session)["keepouts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|area| area["uuid"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(all.len(), 2);
    let other: Vec<_> = all.iter().filter(|id| **id != uuid).collect();
    let left = keepout::keepout_remove(&mut session, args(json!({"uuids":other}))).unwrap();
    assert_eq!(left.result["keepouts"].as_array().unwrap().len(), 1);
    let drc = output::drc_run(&mut session, Default::default()).unwrap();
    assert_eq!(drc.result["errors"], 0);
}

#[test]
fn a_keepout_needs_one_clear_shape() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::design_rules_set(&mut session, args(json!({"inner_layers":2}))).unwrap();
    let corner = |x: f64, y: f64| json!({"x":x,"y":y});
    let outline = json!([corner(1., 1.), corner(4., 1.), corner(4., 4.)]);
    for bad in [
        json!({}),
        json!({"diameter":5}),
        json!({"around":["R1"]}),
        json!({"around":["R9"],"diameter":5}),
        json!({"outline":outline,"diameter":5}),
        json!({"outline":[corner(1., 1.), corner(4., 1.)]}),
        json!({"outline":outline,"layers":["top_legend"]}),
    ] {
        let refused = keepout::keepout_add(&mut session, args(bad.clone()));
        assert!(refused.is_err(), "{bad}");
    }
    let area = add(
        &mut session,
        json!({"outline":outline,"layers":["inner1"],"forbid":["devices","exposure"]}),
    );
    assert_eq!(area["keepouts"][0]["layers"], json!(["in1_cu"]));
    assert_eq!(
        area["keepouts"][0]["forbid"],
        json!(["exposure", "devices"])
    );
    let missing = json!({"uuids":["0f7a5d2e-8d1c-4c1b-9d55-0c1f3a5b7c9d"]});
    assert!(keepout::keepout_remove(&mut session, args(missing)).is_err());
    assert_eq!(board(&session)["keepouts"].as_array().unwrap().len(), 1);
}
