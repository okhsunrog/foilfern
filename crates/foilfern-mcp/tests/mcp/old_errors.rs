//! Errors which were on the board before do not block a candidate.

use foilfern_mcp::Session;
use foilfern_mcp::tools::{board_edit, output, routing};
use serde_json::{Value, json};

use crate::routing_candidates::{args, board_session};

fn vias(session: &mut Session, distance: f64) {
    for (net, y) in [("A", 10.0), ("B", 10.0 + distance)] {
        let via = json!({"net": net, "position": {"x": 10, "y": y}, "drill": 0.3, "size": 0.6});
        board_edit::via_add(session, args(via)).unwrap();
    }
}

fn copper(session: &mut Session, traces: Value) {
    let request = args(json!({ "traces": traces }));
    let job = routing::prepare_copper_job(session, request).unwrap();
    let candidate = routing::finish_prepare(session, routing::run_job(job).unwrap()).unwrap();
    let key = json!({"candidate": candidate.result["candidate"]});
    routing::routing_apply(session, args(key)).unwrap();
}

fn clearance_errors(session: &mut Session) -> usize {
    let drc = output::drc_run(session, args(json!({}))).unwrap().result;
    let messages = drc["messages"].as_array().unwrap().iter();
    let of_vias = messages.filter(|m| m["message"].as_str().unwrap().contains("Clearance on"));
    of_vias.count()
}

fn route(session: &mut Session) -> Value {
    let request = args(json!({"nets": ["A", "B"]}));
    routing::routing_prepare(session, request).unwrap().result
}

#[test]
fn an_old_error_stays_old_when_new_traces_join_its_copper() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    for (pad, net, y) in [("1", "A", 8), ("2", "B", 13)] {
        for (part, x) in [("R1", 5), ("R2", 15)] {
            let trace = json!({"from": format!("{part}.{pad}"), "to": {"x": x, "y": y},
                "net": net, "layer": "top", "width": 0.2});
            copper(&mut session, json!([trace]));
        }
    }
    vias(&mut session, 0.7);
    assert_eq!(clearance_errors(&mut session), 1);
    // The segments of a net become one, and the vias change to another ID.
    let result = route(&mut session);
    let validation = &result["validation"];
    let delta = &validation["finding_delta"]["copper_errors"];
    assert_eq!(delta["unchanged"], delta["before"], "{delta}");
    assert_eq!(delta["added"], 0);
    assert_eq!(validation["new_errors"], json!([]));
    assert_eq!(validation["acceptable"], true, "{validation:#}");
}
