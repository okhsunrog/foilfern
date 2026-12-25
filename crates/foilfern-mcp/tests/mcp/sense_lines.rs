//! A saved requirement for a sense line, which is on the net of the power
//! copper and still may meet it at one pad only.

use foilfern_mcp::Session;
use foilfern_mcp::tools::{board_edit, board_requirements, routing, schematic_edit};
use serde_json::{Value, json};

use crate::pours::{apply, copper};
use crate::routing_candidates::{args, board_session};

/// Requires a line from R1 to R2, which may serve the taps.
fn require(session: &mut Session, taps: &[&str]) -> Value {
    let current = board_requirements::get(session).unwrap().result;
    let rule = json!({"id":"sense","source":"Datasheet","severity":"hard","board":"default",
        "check":{"kind":"sense_line","from":"R1.1","to":"R2.1","taps":taps}});
    let document = json!({"version":1,"requirements":[rule]});
    let request = json!({"document":document,"expected_revision":current["revision"]});
    let stored = board_requirements::set(session, args(request)).unwrap();
    stored.result["document"]["requirements"][0]["check"].clone()
}

fn finding(candidate: &Value) -> &Value {
    &candidate["validation"]["board_requirements_after"][0]
}

/// A trace at a height above the pads, so that nothing else is touched.
fn line(points: &[(f64, f64)], ends: [&str; 2]) -> Vec<Value> {
    let mut places = vec![json!(ends[0])];
    places.extend(points.iter().map(|(x, y)| json!({"x":x,"y":y})));
    places.push(json!(ends[1]));
    let pair = |w: &[Value]| json!({"net":"A","from":w[0],"to":w[1],"layer":"top","width":0.3});
    places.windows(2).map(pair).collect()
}

fn pour(left: f64, right: f64) -> Value {
    let corners = [(left, 6.5), (right, 6.5), (right, 9.8), (left, 9.8)];
    let outline: Vec<_> = corners.iter().map(|(x, y)| json!({"x":x,"y":y})).collect();
    json!({"net":"A","layer":"top","outline":outline,"connect_style":"solid","keep_islands":true})
}

/// Distance of the nearest stitching via from the line, which goes from R1 at
/// x = 5 down to y = 5 and over to R2 at x = 15.
fn nearest_via(candidate: &Value) -> f64 {
    let vias = &candidate["copper"]["stitching"][0]["positions_mm"];
    let vias = vias.as_array().unwrap().iter();
    let away = vias.map(|at| {
        let [x, y] = [0, 1].map(|i| at[i].as_f64().unwrap());
        let level = (y - 5.).hypot((x - x.clamp(5., 15.)).abs());
        let upright = |of: f64| (x - of).hypot((y - y.clamp(5., 9.)).abs());
        level.min(upright(5.)).min(upright(15.))
    });
    away.fold(f64::INFINITY, f64::min)
}

#[test]
fn stitching_vias_stay_off_a_sense_line_of_their_net() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let traces = line(&[(5., 5.), (15., 5.)], ["R1.1", "R2.1"]);
    let drawn = copper(&mut session, json!({ "traces": traces }));
    apply(&mut session, &drawn);
    let pour = |layer: &str| json!({"net":"A","layer":layer,"keep_islands":true});
    let plan = json!({
        "planes":[pour("top"),pour("bottom")],
        "stitching":[{"net":"A","reach_mm":1.5,"drill":0.3,"size":0.6}]
    });
    let free = nearest_via(&copper(&mut session, plan.clone()));
    assert!(free < 0.45, "the test needs a via on the line: {free}");
    require(&mut session, &[]);
    let kept = nearest_via(&copper(&mut session, plan));
    // Half the via, half the line and the clearance.
    assert!(kept.is_finite() && kept > 0.6 - 0.001, "{kept}");
}

#[test]
fn a_sense_line_meets_its_net_at_one_pad_only() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    schematic_edit::component_add(
        &mut session,
        args(json!({"part":"R-0805","designator":"R3"})),
    )
    .unwrap();
    let place = json!({"component":"R3","position":{"x":10,"y":3},"rotation":90});
    board_edit::device_place(&mut session, args(place)).unwrap();
    schematic_edit::connect(&mut session, args(json!({"net":"A","pins":["R3.2"]}))).unwrap();
    let check = require(&mut session, &[]);
    assert_eq!(check["max_contact_mm"], 1.5);

    // Nothing is drawn yet.
    let open = copper(&mut session, json!({"planes":[pour(13., 17.)]}));
    assert_eq!(finding(&open)["status"], "pending", "{open:#}");
    assert_eq!(open["validation"]["acceptable"], true, "{open:#}");

    // The line comes from above, the pour surrounds the pad and more.
    let way = [(5., 8.), (13.5, 8.)];
    let traces = line(&way, ["R1.1", "R2.1"]);
    let near = json!({"traces":traces,"planes":[pour(14., 17.)]});
    let near = copper(&mut session, near);
    assert_eq!(finding(&near)["status"], "pass", "{:#}", finding(&near));
    let wide = json!({"traces":traces,"planes":[pour(11., 17.)]});
    let wide = copper(&mut session, wide);
    let found = finding(&wide);
    assert_eq!(
        (&found["status"], &found["severity"]),
        (&json!("fail"), &json!("hard"))
    );
    let contact = &found["measured"]["contacts"][0];
    assert_eq!(contact["with"], "pour", "{found:#}");
    let at = contact["at_mm"][0].as_f64().unwrap();
    assert!((at - 11.).abs() < 0.01, "{contact}");
    assert_eq!(wide["validation"]["new_error_count"], 0);
    assert_eq!(wide["validation"]["acceptable"], false);
    let request = json!({"candidate":wide["candidate"]});
    let refused = routing::routing_apply(&mut session, args(request)).err();
    let refused = refused.unwrap().message;
    assert!(
        refused.contains("sense (touches a pour at (11.00,"),
        "{refused}"
    );

    // The third part is on the way: a mistake, unless it is named.
    let tapped = [
        line(&[(5., 8.), (10., 8.)], ["R1.1", "R3.2"]),
        line(&[(10.6, 8.), (13.5, 8.)], ["R3.2", "R2.1"]),
    ];
    let tapped = json!({"traces":tapped.concat(),"planes":[pour(14., 17.)]});
    let candidate = copper(&mut session, tapped.clone());
    let contacts = &finding(&candidate)["measured"]["contacts"];
    assert_eq!(
        (&contacts[0]["with"], &contacts[0]["pad"]),
        (&json!("pad"), &json!("R3.2"))
    );
    require(&mut session, &["R3.2"]);
    let without = copper(&mut session, json!({"traces":traces}));
    let missing = &finding(&without)["measured"]["missing_taps"];
    assert_eq!(missing, &json!(["R3.2"]), "{:#}", finding(&without));
    assert_eq!(finding(&without)["status"], "pending");
    let candidate = copper(&mut session, tapped);
    assert_eq!(
        finding(&candidate)["status"],
        "pass",
        "{:#}",
        finding(&candidate)
    );
    apply(&mut session, &candidate);

    // A branch is part of the line, and the check sees a pour which is not
    // filled yet.
    let branch = json!({"net":"A","from":{"x":7,"y":8},"to":{"x":7,"y":14},
        "layer":"top","width":0.3});
    board_edit::trace_add(&mut session, args(branch)).unwrap();
    let blocking = |session: &Session| {
        let checked = board_requirements::evaluate(session).unwrap().result;
        checked["blocking_requirements"].clone()
    };
    assert_eq!(blocking(&session), json!([]));
    let everywhere = json!({"net":"A","layer":"top","keep_islands":true});
    board_edit::plane_add(&mut session, args(everywhere)).unwrap();
    assert_eq!(blocking(&session), json!(["sense"]));
}
