//! Detours for copper which opens the pour below critical nets.

use foilfern_core::geometry::ZoneRules;
use foilfern_core::types::{Layer, Point};
use foilfern_editor::commands::{AddZone, closed_path};
use foilfern_mcp::Session;
use foilfern_mcp::outcome::ToolOutput;
use foilfern_mcp::tools::{board_edit, board_requirements, routing, schematic_edit};
use serde_json::{Value, json};

use crate::pours::{apply, copper, cut_below_a, session_with_a_pour};
use crate::routing_candidates::{args, automatic_comparison, board_value};

fn detour(session: &mut Session, params: Value) -> ToolOutput {
    let job = routing::prepare_detour_job(session, args(params)).unwrap();
    routing::finish_prepare(session, routing::run_job(job).unwrap()).unwrap()
}

/// A runs on the top of the board.
fn route_a(session: &mut Session) {
    let a = routing::routing_prepare(
        session,
        args(json!({"nets":["A"],"layers":["top"],"trace_width":0.2})),
    )
    .unwrap()
    .result;
    apply(session, &a);
}

fn covered(report: &Value, when: &str) -> f64 {
    report[when][0]["covered_percent"].as_f64().unwrap()
}

#[test]
fn a_trace_below_a_critical_net_moves_out_of_the_way() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = session_with_a_pour(temp.path());
    route_a(&mut session);
    // Nothing to do yet.
    let clear = detour(&mut session, json!({"signal_nets":["A"]}));
    assert_eq!(clear.result["mutation_count"], 0, "{}", clear.result);
    assert!(clear.summary.contains("nothing moved"), "{}", clear.summary);

    let cut = copper(&mut session, cut_below_a());
    // A candidate can be improved before it is applied.
    let combined = detour(
        &mut session,
        json!({"signal_nets":["A"],"candidate":cut["candidate"]}),
    );
    assert_eq!(combined.result["validation"]["acceptable"], true);
    assert_eq!(
        combined.result["validation"]["after"]["unrouted"],
        cut["validation"]["after"]["unrouted"]
    );
    assert_eq!(combined.result["detours"]["moved"][0]["net"], "C");

    apply(&mut session, &cut);
    let before = board_value(&session);
    let output = detour(&mut session, json!({"signal_nets":["A"]}));
    let result = &output.result;
    assert_eq!(board_value(&session), before);
    assert_eq!(result["validation"]["acceptable"], true, "{result}");
    let report = &result["detours"];
    assert!(covered(report, "before") < 60., "{report}");
    assert!(covered(report, "after") > 95., "{report}");
    let moved = &report["moved"][0];
    assert_eq!(moved["net"], "C");
    assert!(moved["opened_mm"][0].as_f64().unwrap() > 6., "{moved}");
    assert!(moved["opened_mm"][1].as_f64().unwrap() < 0.5, "{moved}");
    for part in ["A has B under", "before", "moved C:"] {
        assert!(output.summary.contains(part), "{}", output.summary);
    }
    // The frozen patch is measured independently as well.
    let measured = &result["return_path"]["by_net"]["A"];
    assert!(
        measured["uncovered_nm"].as_u64().unwrap() < 500_000,
        "{measured}"
    );
    apply(&mut session, result);
    assert_ne!(board_value(&session), before);
    session.project_mut().unwrap().editor.undo().unwrap();
    assert_eq!(board_value(&session), before);
}

#[test]
fn copper_which_may_not_move_is_named_with_the_reason() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = session_with_a_pour(temp.path());
    route_a(&mut session);
    let cut = copper(&mut session, cut_below_a());
    apply(&mut session, &cut);
    let reason = |session: &mut Session, params: Value| {
        let output = detour(session, params);
        assert_eq!(output.result["mutation_count"], 0, "{}", output.result);
        assert!(
            output.summary.contains("C still opens"),
            "{}",
            output.summary
        );
        let opening = &output.result["detours"]["remaining"][0];
        assert_eq!(opening["net"], "C");
        assert_eq!(opening["below"], json!(["A"]));
        opening["reason"].clone()
    };
    // Only B may move.
    assert_eq!(
        reason(&mut session, json!({"signal_nets":["A"],"nets":["B"]})),
        "fixed"
    );
    // A critical net does not make room for another one.
    let output = detour(&mut session, json!({"signal_nets":["A","C"]}));
    assert_eq!(output.result["mutation_count"], 0);
    let remaining = output.result["detours"]["remaining"].as_array().unwrap();
    assert!(
        remaining
            .iter()
            .any(|opening| opening["net"] == "C" && opening["reason"] == "critical_net"),
        "{remaining:?}"
    );
    // The board requirements protect all of its traces on the bottom.
    let requirements: Vec<Value> = session.project().unwrap().project().boards()[0]
        .net_segments()
        .values()
        .flat_map(|segment| segment.traces().values())
        .filter(|trace| trace.layer() == Layer::BOT_COPPER)
        .enumerate()
        .map(|(i, trace)| {
            json!({"id":format!("keep-{i}"),"source":"Test","severity":"hard","board":"default",
                "check":{"kind":"protected_copper","object":trace.uuid()}})
        })
        .collect();
    let revision = session.project().unwrap().project().revision();
    board_requirements::set(
        &mut session,
        args(json!({"expected_revision":revision,
            "document":{"version":1,"requirements":requirements}})),
    )
    .unwrap();
    assert_eq!(reason(&mut session, json!({"signal_nets":["A"]})), "fixed");
}

#[test]
fn a_pin_behind_a_line_through_its_own_part_is_named() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = session_with_a_pour(temp.path());
    schematic_edit::component_add(
        &mut session,
        args(json!({"part":"Demo Device","designator":"U1"})),
    )
    .unwrap();
    // Pins 2 and 6 at (18.62, 15.94) and (28.78, 15.94), pin 5 above 6.
    board_edit::device_place(
        &mut session,
        args(json!({"component":"U1","position":{"x":11,"y":-12}})),
    )
    .unwrap();
    for (net, pins) in [("LINE", ["U1.2", "U1.6"]), ("POWER", ["U1.5", "R3.1"])] {
        schematic_edit::connect(&mut session, args(json!({"net":net,"pins":pins}))).unwrap();
    }
    let copper = copper(
        &mut session,
        json!({"vias":[
            {"label":"in","net":"POWER","position":{"x":24,"y":18}},
            {"label":"out","net":"POWER","position":{"x":24,"y":14}}],
        "traces":[
            {"from":"U1.2","to":"U1.6","layer":"top","width":0.2},
            {"from":"U1.5","to":{"via":"in"},"layer":"top","width":0.3},
            {"from":{"via":"in"},"to":{"via":"out"},"layer":"bottom","width":0.3}]}),
    );
    let output = detour(
        &mut session,
        json!({"signal_nets":["LINE"],"nets":["B"],"candidate":copper["candidate"]}),
    );
    let remaining = output.result["detours"]["remaining"].as_array().unwrap();
    let power = remaining.iter().find(|opening| opening["net"] == "POWER");
    assert_eq!(
        power.unwrap()["enclosed"],
        json!([{"pin":"U1.5","joined":["U1.2","U1.6"]}])
    );
    let advice = "U1.5 is shut in by the trace from U1.2 to U1.6";
    assert!(output.summary.contains(advice), "{}", output.summary);
}

#[test]
fn an_automatic_comparison_clears_the_pour_below_critical_nets() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = session_with_a_pour(temp.path());
    route_a(&mut session);
    // The shortest way left for C is right below A.
    session
        .project_mut()
        .unwrap()
        .editor
        .execute(AddZone {
            board: None,
            layers: [Layer::TOP_COPPER, Layer::BOT_COPPER].into_iter().collect(),
            rules: ZoneRules::NO_COPPER,
            outline: closed_path(&[
                Point::from_nm(8_000_000, 0),
                Point::from_nm(12_000_000, 0),
                Point::from_nm(12_000_000, 8_900_000),
                Point::from_nm(8_000_000, 8_900_000),
            ]),
        })
        .unwrap();
    let before = board_value(&session);
    let result = automatic_comparison(
        &mut session,
        json!({"automatic":{},"options":{"nets":["C"],"critical_nets":["A"],"trace_width":0.3}}),
    );
    let best = &result["candidates"][0];
    assert_eq!(result["recommended"], best["candidate"], "{result}");
    assert_eq!(board_value(&session), before);
    let report = &best["detours"];
    assert_eq!(report["moved"][0]["net"], "C", "{best}");
    assert!(covered(report, "after") > covered(report, "before") + 10.);
    assert_eq!(best["critical_return"], report["after"]);
    apply(&mut session, best);
    let left = detour(&mut session, json!({"signal_nets":["A"]}));
    assert_eq!(left.result["mutation_count"], 0, "{}", left.result);
}
