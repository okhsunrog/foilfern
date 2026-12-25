//! Dead ends and second ways in candidates and in the check of a board.

use foilfern_mcp::Session;
use foilfern_mcp::outcome::ToolOutput;
use foilfern_mcp::tools::{output, routing};
use serde_json::{Value, json};

use crate::routing_candidates::{args, board_session};

fn copper(session: &mut Session, traces: Value) -> ToolOutput {
    let request = args(json!({ "traces": traces }));
    let job = routing::prepare_copper_job(session, request).unwrap();
    routing::finish_prepare(session, routing::run_job(job).unwrap()).unwrap()
}

fn apply(session: &mut Session, candidate: &ToolOutput) {
    let key = json!({"candidate": candidate.result["candidate"]});
    routing::routing_apply(session, args(key)).unwrap();
}

/// The unused lane of a net, given before it is routed another way.
fn lane() -> Value {
    json!({"from": "R1.1", "to": {"x": 5, "y": 4}, "net": "A", "layer": "top", "width": 0.2})
}

#[test]
fn a_lane_is_spare_once_its_net_goes_another_way() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let given = copper(&mut session, json!([lane()]));
    // The net is open, so the lane can still get its use.
    assert!(given.result["validation"].get("spare_copper").is_none());
    apply(&mut session, &given);

    let straight = json!({"from": "R1.1", "to": "R2.1", "layer": "top", "width": 0.2});
    let routed = copper(&mut session, json!([straight]));
    let spare = &routed.result["validation"]["spare_copper"];
    assert_eq!(spare.as_array().unwrap().len(), 1, "{spare}");
    let spare = &spare[0];
    assert_eq!(
        (&spare["net"], &spare["kind"]),
        (&json!("A"), &json!("dead_end"))
    );
    assert_eq!(spare["to_mm"], json!([5.0, 4.0]));
    assert_eq!(spare["traces"].as_array().unwrap().len(), 1);
    let warning = routed.warnings.iter().find(|w| w.contains("without a use"));
    let warning = warning.unwrap_or_else(|| panic!("{:?}", routed.warnings));
    assert!(warning.contains("A dead end of 5.0 mm from"), "{warning}");
    apply(&mut session, &routed);

    // The next change is not blamed for it, the check of the board names it.
    let other = json!({"from": "R1.2", "to": "R2.2", "layer": "top", "width": 0.2});
    let other = copper(&mut session, json!([other]));
    assert!(other.result["validation"].get("spare_copper").is_none());
    let checked = output::drc_run(&mut session, Default::default()).unwrap();
    assert_eq!(checked.result["spare_copper"], json!([spare]));
    let warned = |out: &ToolOutput| out.warnings.iter().any(|w| w.contains("without a use"));
    assert!(warned(&checked), "{:?}", checked.warnings);

    // Without the named traces nothing is left to report.
    let request = args(json!({"remove_traces": spare["traces"]}));
    let job = routing::prepare_copper_job(&session, request).unwrap();
    let clean = routing::finish_prepare(&mut session, routing::run_job(job).unwrap()).unwrap();
    assert_eq!(
        clean.result["validation"]["acceptable"], true,
        "{:#}",
        clean.result
    );
    apply(&mut session, &clean);
    let checked = output::drc_run(&mut session, Default::default()).unwrap();
    assert_eq!(checked.result["spare_copper"], json!([]));
    assert!(!warned(&checked));
}

/// The pads of A are 10 mm apart.
#[test]
fn a_way_around_the_board_is_reported_until_it_is_short() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let around = json!({"from": "R1.1", "to": "R2.1", "layer": "top", "width": 0.2,
        "points": [{"x": 5, "y": 3}, {"x": 25, "y": 3}, {"x": 25, "y": 9}]});
    let long = copper(&mut session, json!([around]));
    let nets = &long.result["validation"]["long_nets"];
    assert_eq!(
        (&nets[0]["net"], nets.as_array().unwrap().len()),
        (&json!("A"), 1)
    );
    let of = |field: &str| nets[0][field].as_f64().unwrap();
    assert!((of("direct_mm") - 10.).abs() < 0.01, "{nets}");
    assert!((42.0..42.2).contains(&of("length_mm")), "{nets}");
    let warned = |out: &ToolOutput| {
        let mut warnings = out.warnings.iter();
        warnings.any(|w| w.contains("A 42 mm, direct 10 mm"))
    };
    assert!(warned(&long), "{:?}", long.warnings);
    apply(&mut session, &long);

    // The next change is not blamed for it, the check of the board names it.
    let other = json!({"from": "R1.2", "to": "R2.2", "layer": "top", "width": 0.2});
    let other = copper(&mut session, json!([other]));
    assert!(other.result["validation"].get("long_nets").is_none());
    let checked = output::drc_run(&mut session, Default::default()).unwrap();
    assert_eq!(&checked.result["long_nets"], nets);
    assert!(warned(&checked), "{:?}", checked.warnings);
}

#[test]
fn a_net_which_is_routed_twice_has_a_second_way() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let twice = copper(
        &mut session,
        json!([
            {"from": "R1.1", "to": "R2.1", "layer": "top", "width": 0.2},
            {"from": "R1.1", "to": "R2.1", "layer": "top", "width": 0.2,
             "points": [{"x": 5, "y": 4}, {"x": 15, "y": 4}]},
        ]),
    );
    let spare = &twice.result["validation"]["spare_copper"];
    assert_eq!(spare.as_array().unwrap().len(), 1, "{spare}");
    assert_eq!(spare[0]["kind"], "second_way");
    assert_eq!(spare[0]["traces"].as_array().unwrap().len(), 3);
    let length = spare[0]["length_mm"].as_f64().unwrap();
    assert!((length - 20.05).abs() < 0.01, "{spare}");
}
