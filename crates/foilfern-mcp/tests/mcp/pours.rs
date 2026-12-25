//! What agents had to find by hand in earlier runs: stitching vias, breaks in
//! the return path, and the parts behind a refused change.

use std::path::Path;

use foilfern_mcp::Session;
use foilfern_mcp::tools::{board_edit, design, routing, schematic_edit};
use serde_json::{Value, json};

use crate::routing_candidates::{args, board_session, board_value};

fn pour(session: &mut Session, net: &str, layer: &str) {
    board_edit::plane_add(
        session,
        args(json!({"net":net,"layer":layer,"keep_islands":true})),
    )
    .unwrap();
}

pub(crate) fn copper(session: &mut Session, plan: Value) -> Value {
    let job = routing::prepare_copper_job(session, args(plan)).unwrap();
    routing::finish_prepare(session, routing::run_job(job).unwrap())
        .unwrap()
        .result
}

pub(crate) fn apply(session: &mut Session, candidate: &Value) {
    routing::routing_apply(session, args(json!({"candidate":candidate["candidate"]}))).unwrap();
}

#[test]
fn stitching_spreads_vias_over_the_common_pour_as_one_step() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    pour(&mut session, "B", "top");
    let plan = json!({"stitching":[{"net":"B","reach_mm":4}]});
    let refused = routing::prepare_copper_job(&session, args(plan.clone()))
        .and_then(routing::run_job)
        .err()
        .unwrap();
    assert_eq!(
        refused.message,
        "Stitching needs pours of B on at least two copper layers."
    );
    pour(&mut session, "B", "bottom");
    let before = board_value(&session);
    let candidate = copper(&mut session, plan);
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate}");
    let report = &candidate["copper"]["stitching"][0];
    assert_eq!(report["layers"], json!(["top_cu", "bot_cu"]));
    assert!(
        report["distance_after_mm"].as_f64().unwrap() <= 4.,
        "{report}"
    );
    let positions = report["positions_mm"].as_array().unwrap();
    assert_eq!(report["vias"], positions.len());
    assert!((4..30).contains(&positions.len()), "{report}");
    // The parts keep their courtyards of 1.75 by 3.2 mm at (5, 10) and (15, 10).
    for position in positions {
        let [x, y] = [0, 1].map(|i| position[i].as_f64().unwrap());
        for part in [5., 15.] {
            assert!(
                f64::abs(x - part) > 0.87 || f64::abs(y - 10.) > 1.6,
                "({x}, {y})"
            );
        }
    }
    assert_eq!(board_value(&session), before);
    apply(&mut session, &candidate);
    assert_ne!(board_value(&session), before);
    // Everything is within reach, so a second call has nothing to add.
    let again = copper(
        &mut session,
        json!({"stitching":[{"net":"B","reach_mm":4}]}),
    );
    assert_eq!(again["copper"]["stitching"][0]["vias"], 0, "{again}");
    session.project_mut().unwrap().editor.undo().unwrap();
    assert_eq!(board_value(&session), before);

    // The number and the area can be limited.
    let limited = copper(
        &mut session,
        json!({"stitching":[{"net":"B","reach_mm":4,"max_vias":2,
            "region":{"min":{"x":20,"y":0},"max":{"x":30,"y":20}}}]}),
    );
    let report = &limited["copper"]["stitching"][0];
    assert_eq!(report["vias"], 2);
    assert_eq!(report["limited"], true);
    for position in report["positions_mm"].as_array().unwrap() {
        assert!(position[0].as_f64().unwrap() >= 20.);
    }
}

/// The fill drops the pour on the bottom, which nothing joins, and the piece
/// of the one on top behind a trace. The first via joins the bottom, and only
/// then there is something to join the piece with.
#[test]
fn stitching_joins_the_islands_which_the_fill_drops() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let plan = |stitching: Value| {
        let pour = |layer: &str| json!({"net":"B","layer":layer});
        json!({
            "planes":[pour("top"),pour("bottom")],
            "traces":[{"from":{"x":22,"y":0.6},"to":{"x":22,"y":19.4},
                "layer":"top","width":0.5,"net":"A"}],
            "stitching":[stitching]
        })
    };
    let without = copper(&mut session, plan(json!({"net":"B","min_island_mm2":0})));
    let report = &without["copper"]["stitching"][0];
    assert_eq!(report["vias"], 0, "{report}");
    assert!(report.get("islands").is_none(), "{report}");
    let with = copper(&mut session, plan(json!({"net":"B"})));
    let report = &with["copper"]["stitching"][0];
    assert_eq!(report["islands"], 2, "{report}");
    assert_eq!(report["vias"], 2, "{report}");
    assert!(report.get("islands_left").is_none(), "{report}");
    let positions = report["positions_mm"].as_array().unwrap();
    assert!(positions[0][0].as_f64().unwrap() < 22.);
    assert!(positions[1][0].as_f64().unwrap() > 22.);
    assert_eq!(with["validation"]["new_copper_error_count"], 0, "{with}");
    // With a limit of one via the second island stays.
    let limited = copper(&mut session, plan(json!({"net":"B","max_vias":1})));
    let report = &limited["copper"]["stitching"][0];
    assert_eq!(
        (&report["islands"], &report["islands_left"]),
        (&json!(1), &json!(1))
    );
}

/// A and B from the pads of R1 to those of R2, around a corner in between.
#[test]
fn a_bundle_keeps_its_gap_from_pin_to_pin() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let bundle = |path: Value| {
        json!({"bundles":[{"layer":"top","gap":0.3,"path":path,"lines":[
            {"from":"R1.2","to":"R2.2","width":0.6},
            {"from":"R1.1","to":"R2.1","width":0.3}
        ]}]})
    };
    let at = |x: f64, y: f64| json!({"x":x,"y":y});
    let way = json!([at(8., 9.), at(9., 9.), at(10., 10.), at(12., 10.)]);
    let candidate = copper(&mut session, bundle(way));
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate:#}");
    assert_eq!(candidate["validation"]["after"]["unrouted"], 0);
    let lines = candidate["copper"]["bundles"][0].as_array().unwrap();
    let points = |line: &Value| -> Vec<[f64; 2]> {
        let points = line["points_mm"].as_array().unwrap().iter();
        points
            .map(|p| [0, 1].map(|i| p[i].as_f64().unwrap()))
            .collect()
    };
    let (b, a) = (points(&lines[0]), points(&lines[1]));
    // From middle to middle 0.75 mm, on the straight parts and the slope.
    let slope = |line: &[[f64; 2]]| {
        let slant = |w: &&[[f64; 2]]| (w[1][1] - w[0][1] - (w[1][0] - w[0][0])).abs() < 0.01;
        let part = line
            .windows(2)
            .filter(slant)
            .max_by(|v, w| (v[1][0] - v[0][0]).total_cmp(&(w[1][0] - w[0][0])));
        part.map(|w| w[0][1] - w[0][0]).unwrap()
    };
    let apart = (slope(&b) - slope(&a)) / std::f64::consts::SQRT_2;
    assert!((apart - 0.75).abs() < 0.01, "{apart}: {b:?} {a:?}");
    apply(&mut session, &candidate);

    let refused = |path: Value| {
        let job = routing::prepare_copper_job(&session, args(bundle(path)));
        job.and_then(routing::run_job).unwrap_err().message
    };
    let short = refused(json!([at(5.5, 10.), at(14.5, 10.)]));
    assert!(short.contains("mm more between its pin"), "{short}");
    let back = refused(json!([at(8., 9.), at(12., 9.), at(9., 10.)]));
    assert!(back.contains("turns by more than 90°"), "{back}");
}

/// Two short traces end in the middle of a long one, given by coordinates.
#[test]
fn a_trace_which_ends_on_another_one_is_joined_with_it() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let trace =
        |from: Value, to: Value| json!({"net":"A","from":from,"to":to,"layer":"top","width":0.3});
    let long = trace(json!({"x":4,"y":5}), json!({"x":16,"y":5}));
    // The second one is off by a rounded coordinate.
    let short = [
        trace(json!("R1.1"), json!({"x":5,"y":5})),
        trace(json!("R2.1"), json!({"x":15,"y":5.004})),
    ];
    let orders = [
        json!([long, short[0], short[1]]),
        json!([short[0], short[1], long]),
    ];
    for traces in orders {
        let candidate = copper(&mut session, json!({"traces":traces}));
        assert_eq!(candidate["validation"]["acceptable"], true, "{candidate}");
        // Only B is open.
        assert_eq!(candidate["validation"]["after"]["unrouted"], 1);
        assert_eq!(candidate["copper"]["trace_segments"], 5);
    }
    // The same one by one. The last call splits its own trace twice.
    let mut last = Value::Null;
    for trace in [&short[0], &short[1], &long] {
        last = board_edit::trace_add(&mut session, args(trace.clone()))
            .unwrap()
            .result;
    }
    assert_eq!(last["traces"].as_array().unwrap().len(), 3, "{last}");
    assert_eq!(last["unrouted"], 1, "{last}");
    // Traces that only cross are none of this.
    let across = trace(json!({"x":10,"y":3}), json!({"x":10,"y":7}));
    let crossing = copper(&mut session, json!({"traces":[across]}));
    assert_eq!(crossing["copper"]["trace_segments"], 1);
}

/// A pour of B on the bottom and the nets A and C still to be routed.
pub(crate) fn session_with_a_pour(dir: &Path) -> Session {
    let mut session = board_session(dir);
    for (name, x) in [("R3", 5), ("R4", 15)] {
        schematic_edit::component_add(
            &mut session,
            args(json!({"part":"R-0805","designator":name,"value":"1k"})),
        )
        .unwrap();
        board_edit::device_place(
            &mut session,
            args(json!({"component":name,"position":{"x":x,"y":4},"rotation":90})),
        )
        .unwrap();
    }
    schematic_edit::connect(
        &mut session,
        args(json!({"net":"C","pins":["R3.2","R4.2"]})),
    )
    .unwrap();
    // Only a connected pour carries a return current.
    let via = board_edit::via_add(
        &mut session,
        args(json!({"position":{"x":17,"y":10.975},"net":"B"})),
    )
    .unwrap()
    .result["uuid"]
        .clone();
    board_edit::trace_add(
        &mut session,
        args(json!({"from":"R2.2","to":via,"layer":"top","width":0.2})),
    )
    .unwrap();
    pour(&mut session, "B", "bottom");
    session
}

/// C runs on the bottom for 7 mm right below the way of A.
pub(crate) fn cut_below_a() -> Value {
    json!({"vias":[
        {"label":"in","net":"C","position":{"x":6.5,"y":7}},
        {"label":"out","net":"C","position":{"x":13.5,"y":7}}],
    "traces":[
        {"from":"R3.2","to":{"via":"in"},"layer":"top","width":0.3},
        {"from":{"via":"out"},"to":"R4.2","layer":"top","width":0.3},
        {"from":{"via":"in"},"to":{"via":"out"},"layer":"bottom","width":0.3,
        "points":[{"x":6.5,"y":9.025},{"x":13.5,"y":9.025}]}]})
}

#[test]
fn a_cut_below_a_critical_net_is_reported_without_a_request() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = session_with_a_pour(temp.path());
    let route = |session: &mut Session| {
        routing::routing_prepare(
            session,
            args(json!({"nets":["A"],"layers":["top"],"trace_width":0.2,"critical_nets":["A"]})),
        )
        .unwrap()
    };
    let warning = "Interrupted return path";
    let open = route(&mut session);
    assert!(
        !open.warnings.iter().any(|w| w.contains(warning)),
        "{:?}",
        open.warnings
    );
    let candidate = copper(&mut session, cut_below_a());
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate}");
    apply(&mut session, &candidate);
    let cut = route(&mut session);
    let text = cut
        .warnings
        .iter()
        .find(|w| w.contains(warning))
        .unwrap_or_else(|| panic!("{:?}", cut.warnings));
    assert!(text.contains("A has B under"), "{text}");
    assert!(text.contains("opened by C near ("), "{text}");
    let report = &cut.result["critical_return"][0];
    assert_eq!(report["net"], "A");
    assert_eq!(report["opened_by"], json!(["C"]));
    assert!(
        report["covered_percent"].as_f64().unwrap() < 60.,
        "{report}"
    );
}

#[test]
fn a_refused_placement_names_the_parts_and_the_place() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let preview = design::preview(
        &mut session,
        args(
            json!({"version":1,"include_images":false,"board_layout":{"placements":{
                "R2":{"position":{"x":5.6,"y":10.0},"expected":{"position":{"x":15.0,"y":10.0}}}
            }}}),
        ),
    )
    .unwrap()
    .result;
    assert_eq!(preview["board_layout"]["applicable"], false, "{preview}");
    let refused = design::apply(&mut session, args(json!({"preview":preview["preview"]})))
        .err()
        .unwrap();
    for part in ["board DRC introduced", "R1", "R2", " at ("] {
        assert!(refused.message.contains(part), "{}", refused.message);
    }
}
