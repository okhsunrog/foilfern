//! Routing candidates are isolated previews and exact, revision-bound transactions.

use std::path::Path;

use foilfern_core::project::Mutation;
use foilfern_editor::ProjectEditor;
use foilfern_mcp::Session;
use foilfern_mcp::error::ErrorKind;
use foilfern_mcp::tools::{board_edit, circuit, library, project, routing, schematic_edit, write};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub(crate) fn args<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

pub(crate) fn board_session(dir: &Path) -> Session {
    let mut session = Session::new();
    let ws =
        project::workspace_open(&mut session, args(json!({"path": dir.join("ws")})), true).unwrap();
    crate::common::install_populated_library(Path::new(
        ws.result["libraries_path"].as_str().unwrap(),
    ));
    library::library_rescan(&session).unwrap();
    project::project_create(&mut session, args(json!({"name": "Candidates"}))).unwrap();
    for (name, x) in [("R1", 5), ("R2", 15)] {
        schematic_edit::component_add(
            &mut session,
            args(json!({
                "part": "R-0805", "designator": name, "value": "1k"
            })),
        )
        .unwrap();
        board_edit::device_place(
            &mut session,
            args(json!({
                "component": name, "position": {"x": x, "y": 10}, "rotation": 90
            })),
        )
        .unwrap();
    }
    for (net, pins) in [("A", ["R1.1", "R2.1"]), ("B", ["R1.2", "R2.2"])] {
        schematic_edit::connect(&mut session, args(json!({"net": net, "pins": pins}))).unwrap();
    }
    board_edit::board_set_outline(&mut session, args(json!({"width": 30, "height": 20}))).unwrap();
    board_edit::design_rules_set(&mut session, args(json!({"min_copper_width": 0.2}))).unwrap();
    session
}

fn edit_author(session: &mut Session) {
    let mut metadata = session.project().unwrap().project().metadata().clone();
    metadata.author.push_str(" changed");
    session
        .project_mut()
        .unwrap()
        .editor
        .apply_mutations(
            "Change author",
            vec![Mutation::SetProjectMetadata(metadata)],
        )
        .unwrap();
}

pub(crate) fn board_value(session: &Session) -> Value {
    serde_json::to_value(session.project().unwrap().project().boards()).unwrap()
}

#[test]
fn courtyard_review_distinguishes_clearance_from_body_and_copper_conflicts() {
    use foilfern_mcp::tools::{design, layout};

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let read = |s: &Session| {
        layout::board_get(s, Default::default()).unwrap().result["courtyard_review"].clone()
    };
    assert_eq!(read(&session)["pairs"], json!([]));
    // At 90 degrees the 0805 courtyards are 1.75 mm wide, the bodies
    // 1.25 mm. A 1.7 mm pitch gives a 0.05 mm overlap of courtyards only.
    let preview = |s: &mut Session, x: f64, previous: f64| {
        design::preview(s,args(json!({
        "version":1,"include_images":false,"board_layout":{"placements":{
            "R2":{"position":{"x":x,"y":10.0},"expected":{"position":{"x":previous,"y":10.0}}}
        }}
    }))).unwrap().result["board_layout"].clone()
    };
    let edge = preview(&mut session, 6.75, 15.0);
    assert_eq!(edge["courtyard_review"]["pairs"], json!([]));
    let planned = preview(&mut session, 6.7, 15.0);
    assert_eq!(planned["applicable"], true, "{planned}");
    let report = &planned["courtyard_review"];
    assert_eq!(report["introduced_count"], 1, "{report}");
    assert_eq!(report["pairs"][0]["layer"], "top_courtyard");
    assert_eq!(report["pairs"][0]["introduced"], true);
    assert_eq!(read(&session)["pairs"], json!([]));
    let move_to = |s: &mut Session, side: &str| {
        board_edit::device_place(
            s,
            args(json!({
                "component":"R2","position":{"x":6.7,"y":10.0},"side":side
            })),
        )
        .unwrap()
        .result
    };
    let moved = move_to(&mut session, "top");
    let live = read(&session);
    assert_eq!(moved["courtyard_review"], live);
    let mut refs = live["pairs"][0]["designators"].as_array().unwrap().clone();
    refs.sort_by_key(Value::to_string);
    assert_eq!(refs, [json!("R1"), json!("R2")]);
    assert_eq!(
        live["pairs"][0]["bounds_mm"],
        json!([
            {"x":5.825,"y":8.4},{"x":5.875,"y":11.6}
        ])
    );
    let inherited = preview(&mut session, 6.65, 6.7);
    assert_eq!(inherited["courtyard_review"]["introduced_count"], 0);
    assert_eq!(
        inherited["courtyard_review"]["pairs"][0]["introduced"],
        false
    );
    move_to(&mut session, "bottom");
    assert_eq!(read(&session)["pairs"], json!([]));
}

#[test]
fn segment_widths_follow_path_order_through_apply_reopen_and_undo() {
    use foilfern_mcp::tools::layout::board_get;
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let read = |s: &Session| board_get(s, Default::default()).unwrap().result;
    let before = read(&session);
    let y = before["devices"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|d| d["pads"].as_array().unwrap())
        .find(|p| p["pad"] == "R1.1")
        .unwrap()["position"]["y"]
        .clone();
    let args_ = args(json!({
        "traces":[{"from":"R1.1","to":"R2.1","points":[{"x":7,"y":y},{"x":13,"y":y}],
                   "segment_widths":[0.21,0.51,0.25]}]
    }));
    let job = routing::prepare_copper_job(&session, args_).unwrap();
    let plan = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(plan["validation"]["acceptable"], true, "{plan:#}");
    assert_eq!(plan["copper"]["trace_segments"], 3);
    assert_eq!(read(&session), before);
    routing::routing_apply(&mut session, args(json!({"candidate":plan["candidate"]}))).unwrap();
    let check = |board: &Value| {
        let mut segments = board["traces"].as_array().unwrap().clone();
        // Native trace endpoints can be reversed on save by UUID ordering.
        // Orient this horizontal path from R1 to R2 before walking it.
        let x = |p: &Value| p["position"]["x"].as_f64().unwrap();
        for segment in &mut segments {
            if x(&segment["from"]) > x(&segment["to"]) {
                let from = segment["from"].take();
                segment["from"] = segment["to"].take();
                segment["to"] = from;
            }
        }
        segments.sort_by(|a, b| x(&a["from"]).total_cmp(&x(&b["from"])));
        assert_eq!(
            segments
                .iter()
                .map(|t| t["width"].clone())
                .collect::<Vec<_>>(),
            [json!(0.21), json!(0.51), json!(0.25)]
        );
        assert_eq!(segments[0]["to"], segments[1]["from"]);
        assert_eq!(segments[1]["to"], segments[2]["from"]);
    };
    check(&read(&session));
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(read(&session), before);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    let path = session.project().unwrap().file_path();
    project::project_save(&mut session, Default::default()).unwrap();
    project::project_close(&mut session, Default::default()).unwrap();
    project::project_open(&mut session, args(json!({"path":path}))).unwrap();
    check(&read(&session));
}

#[test]
fn segment_widths_reject_ambiguous_or_invalid_paths_without_edits() {
    let temp = tempfile::tempdir().unwrap();
    let session = board_session(temp.path());
    let before = board_value(&session);
    for fields in [
        json!({"width":0.2,"segment_widths":[0.3]}),
        json!({"segment_widths":[]}),
        json!({"segment_widths":[0.3,0.4]}),
        json!({"segment_widths":[0.0]}),
        json!({"segment_widths":[0.2],"points":[{"x":9,"y":8}]}),
        json!({"segment_widths":[0.2,0.5,0.3],"points":[{"x":9,"y":8},{"x":9,"y":8}]}),
    ] {
        let mut path = fields.clone();
        path["from"] = json!("R1.1");
        path["to"] = json!("R2.1");
        let result = routing::prepare_copper_job(&session, args(json!({"traces":[path]})))
            .and_then(routing::run_job);
        assert!(result.is_err(), "{fields}");
    }
    assert_eq!(board_value(&session), before);
}

#[test]
fn pad_apertures_share_a_plane_candidate_preserve_copper_and_round_trip() {
    use foilfern_mcp::tools::layout::board_get;
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let read = |s: &Session| board_get(s, Default::default()).unwrap().result;
    let before = read(&session);
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().index();
    let job = routing::prepare_copper_job(&session,args(json!({
        "pad_apertures":[{"pads":["R1.1","R2.1"],"stop_mask":0,"solder_paste":0.05}],
        "planes":[{"net":"A","layer":"top","connect_style":"solid","require_pads":["R1.1","R2.1"]}],
        "expected_revision":revision
    }))).unwrap();
    let output = routing::finish_prepare(&mut session, routing::run_job(job).unwrap()).unwrap();
    assert!(
        output
            .warnings
            .iter()
            .any(|w| w.contains("embedded footprint"))
    );
    let plan = output.result;
    assert_eq!(plan["validation"]["acceptable"], true, "{plan:#}");
    assert_eq!(plan["copper"]["pad_apertures"], 2);
    assert_eq!(plan["copper"]["planes"][0]["single_fragment"], true);
    assert_eq!(read(&session), before);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    routing::routing_apply(&mut session, args(json!({"candidate":plan["candidate"]}))).unwrap();
    let after = read(&session);
    let mut expected = before["devices"].clone();
    for device in expected.as_array_mut().unwrap() {
        for pad in device["pads"].as_array_mut().unwrap() {
            if pad["name"] == "1" {
                pad["stop_mask"] = json!(0.0);
                pad["solder_paste"] = json!(0.05);
            }
        }
    }
    assert_ne!(expected, before["devices"]);
    assert_eq!(after["devices"], expected);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(read(&session), before);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    let path = session.project().unwrap().file_path();
    project::project_save(&mut session, Default::default()).unwrap();
    project::project_close(&mut session, Default::default()).unwrap();
    project::project_open(&mut session, args(json!({"path":path}))).unwrap();
    assert_eq!(read(&session), after);
}

#[test]
fn pad_apertures_refuse_unselected_shared_pads_and_invalid_offsets() {
    let temp = tempfile::tempdir().unwrap();
    let session = board_session(temp.path());
    let before = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    for edits in [
        json!([{"pads":["R1.1"],"stop_mask":0}]),
        json!([{"pads":["R1.1"],"stop_mask":0},{"pads":["R2.1"],"stop_mask":"off"}]),
        json!([{"pads":["R1.1","R2.1"],"stop_mask":-100}]),
        json!([{"pads":["R1.1","R2.1"],"solder_paste":100}]),
        json!([{"pads":["R1.1","R1.1"],"solder_paste":"auto"}]),
        json!([{"pads":["R1.1","R2.1"]}]),
        json!([{"pads":[],"stop_mask":0}]),
    ] {
        let request = args(json!({"pad_apertures":edits}));
        let result = routing::prepare_copper_job(&session, request).and_then(routing::run_job);
        assert!(result.is_err(), "{edits}");
    }
    assert_eq!(
        foilfern_mcp::tools::layout::board_get(&session, Default::default())
            .unwrap()
            .result,
        before
    );
}

#[test]
fn courtyard_avoidance_follows_a_bottom_device_and_reports_the_blocker() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    schematic_edit::component_add(
        &mut session,
        args(json!({"part":"R-0805","designator":"R3","value":"1k"})),
    )
    .unwrap();
    let before = board_value(&session);
    for name in ["missing", "R3"] {
        let error = routing::routing_prepare(
            &mut session,
            args(json!({"nets":["A"],"avoid_courtyards":[name]})),
        )
        .unwrap_err()
        .to_string();
        if name == "R3" {
            assert!(
                error.contains("'R3'") && error.contains("courtyard"),
                "{error}"
            );
        }
    }
    assert_eq!(board_value(&session), before);
    // The resistor is on the other side. Rotating its courtyard makes
    // the long axis extend along Y across the direct path of A.
    board_edit::device_place(
        &mut session,
        args(json!({"component":"R3","position":{"x":10,"y":10},"side":"bottom","rotation":90})),
    )
    .unwrap();
    let before = board_get(&session, Default::default()).unwrap().result;
    let device = before["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["designator"] == "R3")
        .unwrap();
    let id = &device["component"];
    let result = routing::routing_diagnose(
        &session,
        args(json!({
            "net":"A","probe_length":4.8,"avoid_courtyards":["R3",id]
        })),
    )
    .unwrap()
    .result;
    for endpoint in result["endpoints"].as_array().unwrap() {
        assert!(
            endpoint["straight_probes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|probe| {
                    let obj = &probe["blocker"]["object"];
                    probe["layer"] == "top_cu"
                        && obj["kind"] == "courtyard"
                        && &obj["device_uuid"] == id
                        && obj["uuid"].is_string()
                }),
            "{endpoint:#}"
        );
    }
    let direct =
        routing::routing_prepare(&mut session, args(json!({"nets":["A"],"layers":["top"]})))
            .unwrap()
            .result;
    let options = json!({"nets":["A"],"layers":["top"],"avoid_courtyards":[id]});
    // R3 is mounted on the opposite face. Restricting its own surface
    // leaves A's direct top route available.
    let surface = json!({"nets":["A"],"layers":["top"],"avoid_surface_courtyards":["R3",id]});
    let across = routing::routing_prepare(&mut session, args(surface.clone()))
        .unwrap()
        .result;
    assert_eq!(across["routing"]["traces"], direct["routing"]["traces"]);
    assert_eq!(across["routing"]["routed"], 1);
    let protected = routing::routing_prepare(&mut session, args(options.clone()))
        .unwrap()
        .result;
    assert_eq!(protected["validation"]["acceptable"], true, "{protected:#}");
    assert_eq!(protected["routing"]["routed"], 1);
    assert!(
        protected["routing"]["traces"].as_u64().unwrap()
            > direct["routing"]["traces"].as_u64().unwrap()
    );
    let mut both = surface.clone();
    both["avoid_courtyards"] = json!(["R3"]);
    let blocked = routing::routing_prepare(&mut session, args(both))
        .unwrap()
        .result;
    assert_eq!(blocked["routing"]["traces"], protected["routing"]["traces"]);
    let access = routing::routing_diagnose(
        &session,
        args(json!({"net":"A","probe_length":4.8,"avoid_surface_courtyards":["R3"]})),
    )
    .unwrap()
    .result;
    for endpoint in access["endpoints"].as_array().unwrap() {
        assert!(
            endpoint["straight_probes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|probe| {
                    probe["layer"] != "top_cu" || probe["blocker"]["object"]["kind"] != "courtyard"
                })
        );
    }
    // Resolve the courtyard after the candidate's placement change.
    let job = routing::prepare_copper_job(
        &session,
        args(json!({
            "placements":[{"component":"R3","position":{"x":10,"y":16}}],
            "route":options
        })),
    )
    .unwrap();
    let moved = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(
        moved["route"]["routing"]["traces"],
        direct["routing"]["traces"]
    );
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":protected["candidate"]})),
    )
    .unwrap();
    let after = board_get(&session, Default::default()).unwrap().result;
    assert_eq!(after["devices"], before["devices"]);
    assert!(
        after["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["net"] == "A")
            .flat_map(|t| [&t["from"], &t["to"]])
            .any(|end| !(8.4..=11.6).contains(&end["position"]["y"].as_f64().unwrap()))
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
}

#[test]
fn avoided_plane_outlines_protect_other_layers_and_explain_detours() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let options = json!({"nets":["A"],"layers":["top"],"avoid_plane_nets":["B"]});
    let before = board_value(&session);
    for net in ["B", "Unknown"] {
        let error = routing::routing_prepare(
            &mut session,
            args(json!({"nets":["A"],"avoid_plane_nets":[net]})),
        )
        .unwrap_err()
        .to_string();
        if net == "B" {
            assert!(error.contains("plane") && error.contains("'B'"), "{error}");
        }
    }
    assert_eq!(board_value(&session), before);
    let mut request = json!({
        "planes":[{"net":"B","layer":"bottom","connect_style":"solid",
            "outline":[{"x":8,"y":6},{"x":12,"y":6},{"x":12,"y":14},{"x":8,"y":14}]}],
        "vias":[{"label":"feed","net":"B","position":{"x":10,"y":12.5}}],
        "traces":[{"layer":"top","from":"R1.2","to":{"via":"feed"},"width":0.25}],
        "route":options
    });
    let job = routing::prepare_copper_job(&session, args(request.clone())).unwrap();
    let staged = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(staged["route"]["routing"]["routed"], 1, "{staged:#}");
    // Also route on an already saved outline. Search and diagnostics must
    // agree on the object being protected, independent of the current fill.
    request.as_object_mut().unwrap().remove("route");
    let job = routing::prepare_copper_job(&session, args(request)).unwrap();
    let base = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(base["validation"]["acceptable"], true, "{base:#}");
    routing::routing_apply(&mut session, args(json!({"candidate":base["candidate"]}))).unwrap();
    let plane = &base["copper"]["planes"][0]["uuid"];
    let report = routing::routing_diagnose(
        &session,
        args(json!({"net":"A","probe_length":4.0,"avoid_plane_nets":["B"]})),
    )
    .unwrap()
    .result;
    assert!(
        report["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .all(|endpoint| {
                endpoint["straight_probes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|probe| {
                        let object = &probe["blocker"]["object"];
                        object["kind"] == "plane" && &object["uuid"] == plane
                    })
            }),
        "{report:#}"
    );
    let direct =
        routing::routing_prepare(&mut session, args(json!({"nets":["A"],"layers":["top"]})))
            .unwrap()
            .result;
    let protected = routing::routing_prepare(&mut session, args(options))
        .unwrap()
        .result;
    assert_eq!(protected["validation"]["acceptable"], true, "{protected:#}");
    assert_eq!(protected["routing"]["routed"], 1);
    assert!(
        protected["routing"]["traces"].as_u64().unwrap()
            > direct["routing"]["traces"].as_u64().unwrap()
    );
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":protected["candidate"]})),
    )
    .unwrap();
    let after = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    assert!(
        after["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["net"] == "A")
            .flat_map(|t| [&t["from"], &t["to"]])
            .any(|end| !(6.0..=14.0).contains(&end["position"]["y"].as_f64().unwrap()))
    );
}

#[test]
fn planned_planes_use_the_final_fill_and_commit_with_other_copper() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    let history = session.project().unwrap().editor.undo_stack().index();
    let request = json!({
        "planes":[
            {"net":"A","layer":"top","connect_style":"solid","require_pads":["R1.1","R2.1"]},
            {"net":"B","layer":"bottom","connect_style":"solid"}
        ],
        "pad_fanouts":[{"pads":["R1.2","R2.2"],"via_offset":{"x":0,"y":1.8},
                        "drill":0.3,"size":0.8,"width":0.25}],
        "route":{"nets":["A","B"],"layers":["top","bottom"],"trace_width":0.2}
    });
    let job = routing::prepare_copper_job(&session, args(request)).unwrap();
    let plan = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(plan["validation"]["acceptable"], true, "{plan:#}");
    assert_eq!(plan["validation"]["after"]["unrouted"], 0);
    assert_eq!(plan["route"]["routing"]["routed"], 0);
    assert_eq!(plan["copper"]["vias"], 2);
    let pours = &plan["copper"]["planes"];
    assert_eq!(pours[0]["fragments"], 1);
    assert_eq!(pours[0]["pad_fragments"], json!([0, 0]));
    assert_eq!(pours[0]["single_fragment"], true);
    assert_eq!(pours[1]["fragments"], 1);
    assert!(pours[1].get("single_fragment").is_none());
    let key = json!({"candidate":plan["candidate"]});
    let preview = routing::routing_preview(&session, args(key.clone()))
        .unwrap()
        .result;
    assert_eq!(&preview["copper"]["planes"], pours);
    assert_eq!(board_value(&session), before);
    let applied = routing::routing_apply(&mut session, args(key))
        .unwrap()
        .result;
    assert_eq!(&applied["copper"]["planes"], pours);
    let after = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    for plane in pours.as_array().unwrap() {
        assert!(
            after["planes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["uuid"] == plane["uuid"])
        );
    }
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    assert!(session.project_mut().unwrap().editor.undo().unwrap());
    assert_eq!(board_value(&session), before);
    assert!(session.project_mut().unwrap().editor.redo().unwrap());
    assert_eq!(
        foilfern_mcp::tools::layout::board_get(&session, Default::default())
            .unwrap()
            .result,
        after
    );
}

#[test]
fn planned_planes_recheck_inherited_pads_even_when_a_trace_masks_the_split() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    let job = routing::prepare_copper_job(&session,args(json!({
        "planes":[{"net":"A","layer":"top","connect_style":"solid","require_pads":["R1.1","R2.1"],
            "outline":[{"x":2,"y":7},{"x":18,"y":7},{"x":18,"y":10},{"x":2,"y":10}]}],
        "traces":[{"from":"R1.1","to":"R2.1","layer":"top","width":0.25,
            "points":[{"x":5,"y":5},{"x":15,"y":5}]}]
    }))).unwrap();
    let base = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(base["validation"]["acceptable"], true, "{base:#}");
    assert_eq!(base["copper"]["planes"][0]["single_fragment"], true);
    let job = routing::prepare_copper_job(
        &session,
        args(json!({
            "base_candidate":base["candidate"],
            "traces":[{"from":"R1.2","to":{"x":10,"y":6},"layer":"top","width":0.25,
                "points":[{"x":10,"y":10.975}]}]
        })),
    )
    .unwrap();
    let split = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(split["validation"]["new_error_count"], 0, "{split:#}");
    assert_eq!(split["validation"]["after"]["unrouted"], 1);
    let fill = &split["copper"]["planes"][0];
    assert_eq!(fill["uuid"], base["copper"]["planes"][0]["uuid"]);
    assert_eq!(fill["fragments"], 2, "{split:#}");
    assert_eq!(fill["single_fragment"], false);
    assert_ne!(fill["pad_fragments"][0], fill["pad_fragments"][1]);
    assert_eq!(split["validation"]["acceptable"], false);
    let error = routing::routing_apply(&mut session, args(json!({"candidate":split["candidate"]})))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Refused);
    assert_eq!(board_value(&session), before);
    let job = routing::prepare_copper_job(
        &session,
        args(json!({
            "base_candidate":base["candidate"],
            "planes":[{"net":"B","layer":"top","connect_style":"solid","priority":10,
                "outline":[{"x":12,"y":6},{"x":18,"y":6},{"x":18,"y":13},{"x":12,"y":13}]}]
        })),
    )
    .unwrap();
    let second = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    // The applied pad clearance protects the other net. The actual fill, not
    // the polygon outlines, decides if both centers still share a fragment.
    assert_eq!(second["copper"]["planes"].as_array().unwrap().len(), 2);
    assert_eq!(second["copper"]["planes"][0]["single_fragment"], false);
    assert_eq!(board_value(&session), before);
}

#[test]
fn planned_planes_reject_missed_pads_and_invalid_requests() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    for plane in [
        json!({"net":"A","layer":"inner1"}),
        json!({"net":"A","layer":"bottom","require_pads":["R1.1"]}),
        json!({"net":"A","layer":"top","require_pads":["R1.2"]}),
        json!({"net":"A","layer":"top","require_pads":["R1.1","R1.1"]}),
        json!({"net":"A","outline":[{"x":0,"y":0},{"x":1,"y":0}]}),
        json!({"net":"A","require_pads":vec!["R1.1";512]}),
    ] {
        let error =
            routing::prepare_copper_job(&session, args(json!({"planes":[plane]}))).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidArgument);
    }
    let invalid = json!({"planes":[{"net":"A","board":"other"}]});
    assert!(serde_json::from_value::<routing::RoutingCopperArgs>(invalid).is_err());
    let job = routing::prepare_copper_job(&session,args(json!({
        "planes":[{"net":"A","layer":"top","connect_style":"solid","require_pads":["R1.1","R2.1"],
            "outline":[{"x":2,"y":7},{"x":8,"y":7},{"x":8,"y":10},{"x":2,"y":10}]}]
    }))).unwrap();
    let plan = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(plan["validation"]["acceptable"], false);
    assert_eq!(
        plan["copper"]["planes"][0]["pad_fragments"],
        json!([0, null])
    );
    assert_eq!(board_value(&session), before);
}

#[test]
fn explicit_escape_and_builtin_continuation_share_one_candidate() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_get(&session, Default::default()).unwrap().result;
    let y = before["devices"][0]["pads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pad| pad["net"] == "A")
        .unwrap()["position"]["y"]
        .as_f64()
        .unwrap();
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().index();
    let input = json!({
        "traces":[{"from":"R1.1","to":{"x":7,"y":y},"layer":"top","width":0.2}],
        "route":{"nets":["A"],"layers":["top"],"trace_width":0.2},
        "expected_revision":revision
    });
    let job = routing::prepare_copper_job(&session, args(input)).unwrap();
    let candidate = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(candidate["copper"]["trace_segments"], 1);
    assert_eq!(candidate["route"]["routing"]["routed"], 1);
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate:#}");
    assert_eq!(candidate["validation"]["after"]["unrouted"], 1);
    assert_eq!(
        candidate["validation"]["finding_delta"]["errors"],
        json!({
            "before":2,"after":1,"added":0,"resolved":1,"unchanged":1
        })
    );
    assert_eq!(
        candidate["validation"]["finding_delta"]["missing_connections"],
        candidate["validation"]["finding_delta"]["errors"]
    );
    assert_eq!(candidate["validation"]["resolved_error_count"], 0);
    assert_eq!(candidate["validation"]["drc_status"], "errors_present");
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    let candidate = json!({"candidate":candidate["candidate"]});
    let preview = routing::routing_preview(
        &session,
        args(json!({
            "candidate":candidate["candidate"],
            "trace_paths":[{"from":"R1.1","to":"R2.1"}]
        })),
    )
    .unwrap()
    .result;
    assert_eq!(preview["route"]["routing"]["routed"], 1);
    assert_eq!(
        preview["trace_paths"][0]["before"]["status"],
        "not_measured"
    );
    let path = &preview["trace_paths"][0]["after"];
    assert_eq!(path["status"], "measured");
    assert_eq!(path["length_mm"], 10.0);
    assert_eq!(path["layer_changes"], 0);
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
    routing::routing_apply(&mut session, args(candidate)).unwrap();
    let after = board_get(&session, Default::default()).unwrap().result;
    assert_eq!(after["air_wires"][0]["net"], "B");
    assert!(after["traces"].as_array().unwrap().iter().any(|trace| {
        trace["net"] == "A"
            && [trace["from"].clone(), trace["to"].clone()]
                .iter()
                .any(|end| end["position"] == json!({"x":7.0,"y":y}))
    }));
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
}

#[test]
fn pad_fanouts_follow_trial_placements_and_keep_each_pad_on_its_net() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    let history = session.project().unwrap().editor.undo_stack().index();
    let job = routing::prepare_copper_job(
        &session,
        args(json!({
            "placements":[{"component":"R1","position":{"x":6,"y":10}}],
            "pad_fanouts":[
                {"pads":["R1.1","R1.2"],"drill":0.3,"size":0.7,"width":0.2,
                 "exit":{"layer":"bot_cu","offset":{"x":1,"y":0}}},
                {"pads":["R2.1","R2.2"],"drill":0.3,"size":0.7,"width":0.2,
                 "via_offset":{"x":-1.5,"y":0},
                 "exit":{"layer":"bot_cu","offset":{"x":-1,"y":0}}}
            ],
            "route":{"nets":["A","B"],"layers":["bot_cu"],"trace_width":0.2}
        })),
    )
    .unwrap();
    let trial = routing::run_job(job).unwrap();
    let prepared = routing::finish_prepare(&mut session, trial).unwrap();
    assert!(prepared.warnings.iter().any(|w| w.contains("via-in-pad")));
    let candidate = prepared.result;
    assert_eq!(board_value(&session), before);
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate:#}");
    assert_eq!(
        candidate["validation"]["after"]["unrouted"], 0,
        "{candidate:#}"
    );
    assert_eq!(candidate["copper"]["pad_fanouts"], 4);
    assert_eq!(candidate["copper"]["vias"], 4);
    assert_eq!(candidate["copper"]["trace_segments"], 8);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":candidate["candidate"]})),
    )
    .unwrap();
    let after = board_get(&session, Default::default()).unwrap().result;
    assert_eq!(after["air_wires"], json!([]));
    for net in ["A", "B"] {
        let vias = after["vias"].as_array().unwrap();
        for x in [6.0, 13.5] {
            assert!(
                vias.iter()
                    .any(|v| v["net"] == net && v["position"]["x"] == x)
            );
        }
        assert!(after["traces"].as_array().unwrap().iter().any(|t| {
            t["net"] == net
                && t["layer"] == "top_cu"
                && t["width"] == 0.2
                && t["from"]["position"]["x"] == 6.0
                && t["from"]["position"] == t["to"]["position"]
        }));
    }
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), before);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    let path = session.project().unwrap().file_path();
    project::project_save(&mut session, Default::default()).unwrap();
    project::project_close(&mut session, Default::default()).unwrap();
    project::project_open(&mut session, args(json!({"path":path}))).unwrap();
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        after
    );
}

#[test]
fn vias_beside_pads_find_their_places_and_name_pads_without_one() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let sizes = |mut entry: Value| {
        for (field, value) in [("drill", 0.3), ("size", 0.7), ("width", 0.3)] {
            entry[field] = json!(value);
        }
        json!({"vias_beside":[entry]})
    };
    let mut prepare = |entry: Value| {
        let job = routing::prepare_copper_job(&session, args(sizes(entry)))?;
        let trial = routing::run_job(job)?;
        routing::finish_prepare(&mut session, trial)
    };
    for bad in [
        json!({}),
        json!({"net":"A","pads":["R1.1"]}),
        json!({"pads":["R1.1"],"except":["R1.1"]}),
        json!({"pads":["R1.1","R1.1"]}),
        json!({"net":"A","reach_mm":5}),
    ] {
        assert!(prepare(bad.clone()).is_err(), "{bad}");
    }
    // Too short for a via off the pad.
    let near = prepare(json!({"pads":["R1.2"],"reach_mm":0.1})).unwrap();
    assert_eq!(
        near.result["copper"]["vias_beside"],
        json!([{"vias":0,"no_place":["R1.2"]}])
    );
    assert!(near.warnings.iter().any(|w| w.contains("beside R1.2")));
    let except = prepare(json!({"net":"A","except":["R2.1"]})).unwrap();
    assert_eq!(except.result["copper"]["vias"], 1);
    let both = prepare(json!({"net":"A"})).unwrap().result;
    assert_eq!(both["copper"]["vias_beside"], json!([{"vias":2}]));
    assert_eq!(both["copper"]["vias"], 2);
    assert_eq!(both["copper"]["trace_segments"], 2);
    assert_eq!(both["validation"]["acceptable"], true, "{both:#}");
    assert_eq!(both["validation"]["new_error_count"], 0, "{both:#}");
    routing::routing_apply(&mut session, args(json!({"candidate":both["candidate"]}))).unwrap();
    let board = board_get(&session, Default::default()).unwrap().result;
    let place = |at: &Value| (at["x"].as_f64().unwrap(), at["y"].as_f64().unwrap());
    let vias = board["vias"].as_array().unwrap();
    assert_eq!(vias.len(), 2);
    for via in vias {
        assert_eq!(via["net"], "A");
        let (x, y) = place(&via["position"]);
        for device in board["devices"].as_array().unwrap() {
            for pad in device["pads"].as_array().unwrap() {
                // The parts stand upright.
                let (px, py) = place(&pad["position"]);
                let half = |side: &str| pad[side].as_f64().unwrap() / 2.;
                let dx = ((x - px).abs() - half("height")).max(0.);
                let dy = ((y - py).abs() - half("width")).max(0.);
                assert!(dx.hypot(dy) >= 0.4 - 1e-6, "{via} on {pad}");
            }
        }
    }
    // All pads of the net have a via now.
    let job = routing::prepare_copper_job(&session, args(sizes(json!({"net":"A"})))).unwrap();
    let again = routing::run_job(job).unwrap();
    assert_eq!(again.info().mutation_count, 0);
}

#[test]
fn pad_fanout_checks_ambiguous_edits_and_layer_geometry_without_touching_the_board() {
    let temp = tempfile::tempdir().unwrap();
    let session = board_session(temp.path());
    let before = board_value(&session);
    let group = json!({"pads":["R1.1"],"drill":0.3,"size":0.7,"width":0.2});
    for (field, value, message) in [
        ("pads", json!([]), "at least one"),
        (
            "pads",
            json!(["R1.1",{"component":"R1","pad":"1"}]),
            "only one fanout",
        ),
        ("pads", json!(vec!["R1.1"; 2049]), "at most 4096"),
        ("pads", json!(["R1.missing"]), "does not exist"),
        ("size", json!(0.3), "exceed"),
        ("width", json!(0.71), "contain the trace"),
        (
            "exit",
            json!({"layer":"top","offset":{"x":1,"y":0}}),
            "different enabled",
        ),
        (
            "exit",
            json!({"layer":"in1_cu","offset":{"x":1,"y":0}}),
            "different enabled",
        ),
        (
            "exit",
            json!({"layer":"bottom","offset":{"x":0,"y":0}}),
            "nonzero",
        ),
    ] {
        let mut bad = group.clone();
        bad[field] = value;
        let request = json!({"pad_fanouts":[bad]});
        let error = match routing::prepare_copper_job(&session, args(request)) {
            Ok(job) => routing::run_job(job).unwrap_err().to_string(),
            Err(error) => error.to_string(),
        };
        assert!(error.contains(message), "{error}");
    }
    let job = routing::prepare_copper_job(&session, args(json!({"pad_fanouts":[group]}))).unwrap();
    let trial = routing::run_job(job).unwrap();
    assert_eq!(trial.info().validation.after.unrouted, 2);
    assert_eq!(board_value(&session), before);
}

#[test]
fn restricted_layer_routes_from_attached_vias_even_when_air_wires_end_at_smt_pads() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    // Both fanouts point away from the destination. The shortest air wire
    // still joins the two top pads even though the vias reach the bottom.
    let job = routing::prepare_copper_job(
        &session,
        args(json!({"pad_fanouts":[
            {"pads":["R1.1"],"via_offset":{"x":-1.5,"y":0},"width":0.2,"size":0.7,"drill":0.3},
            {"pads":["R2.1"],"via_offset":{"x": 1.5,"y":0},"width":0.2,"size":0.7,"drill":0.3}
        ]})),
    )
    .unwrap();
    let trial = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    routing::routing_apply(&mut session, args(json!({"candidate":trial["candidate"]}))).unwrap();
    let before = board_get(&session, Default::default()).unwrap().result;
    let air_wire = before["air_wires"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["net"] == "A")
        .unwrap();
    assert!(air_wire["from"]["pad"].is_string() && air_wire["to"]["pad"].is_string());
    let request = json!({"nets":["A","B"],"layers":["bottom"],"trace_width":0.2});
    let bounded = routing::prepare_regional_job(
        &session,
        args(json!({
            "region":{"min":{"x":4,"y":5},"max":{"x":16,"y":15}}, "route":request
        })),
    )
    .unwrap();
    let bounded = routing::finish_prepare(&mut session, routing::run_job(bounded).unwrap())
        .unwrap()
        .result;
    assert_eq!(bounded["routing"]["routed"], 0);
    assert_eq!(bounded["mutation_count"], 0);

    let full = routing::routing_prepare(&mut session, args(request))
        .unwrap()
        .result;
    assert_eq!(full["routing"]["routed"], 1, "{}", full["routing"]);
    assert_eq!(full["routing"]["failed_requests"][0]["net_name"], "B");
    assert_eq!(full["routing"]["failed_requests"][0]["reason"], "no_access");
    assert_eq!(full["validation"]["after"]["unrouted"], 1);
    routing::routing_apply(&mut session, args(json!({"candidate":full["candidate"]}))).unwrap();
    let after = board_get(&session, Default::default()).unwrap().result;
    // The two via segments were merged. Both physical vias must be preserved.
    let vias = after["vias"].as_array().unwrap();
    assert_eq!(vias.len(), 2);
    for old in before["vias"].as_array().unwrap() {
        assert!(vias.iter().any(|v| v["uuid"] == old["uuid"]
            && v["position"] == old["position"]
            && v["net"] == old["net"]));
    }
    assert_eq!(after["air_wires"][0]["net"], "B");
    assert!(
        after["traces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["net"] == "A" && t["layer"] == "bot_cu")
    );
}

#[test]
fn centered_via_links_check_both_anchors_and_allow_reverse_order() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let original = board_get(&session, Default::default()).unwrap().result;
    let r1 = original["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dev| dev["designator"] == "R1")
        .unwrap();
    let pad = r1["pads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["net"] == "A")
        .unwrap();
    let via = board_edit::via_add(
        &mut session,
        args(json!({
            "net":"A","position":pad["position"]
        })),
    )
    .unwrap()
    .result["uuid"]
        .clone();
    let before = board_value(&session);
    for patch in [
        json!({"width":1.8}),
        json!({"layer":"bot_cu"}),
        json!({"net":"B"}),
        json!({"to":via}),
        json!({"to":pad["position"]}),
    ] {
        let mut input = json!({"from":via,"to":"R1.1","width":0.2});
        input
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            board_edit::trace_add(&mut session, args(input)).is_err(),
            "{patch}"
        );
        assert_eq!(board_value(&session), before);
    }
    board_edit::trace_add(
        &mut session,
        args(json!({"from":via,"to":"R1.1","width":0.2})),
    )
    .unwrap();
    let board = board_get(&session, Default::default()).unwrap().result;
    let trace = &board["traces"][0];
    assert_eq!(trace["net"], "A");
    assert_eq!(trace["from"]["position"], pad["position"]);
    assert_eq!(trace["to"]["position"], pad["position"]);
}

#[test]
fn board_get_reports_effective_dimensions_for_automatic_vias() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::design_rules_set(&mut session, args(json!({"default_via_drill":0.4}))).unwrap();
    board_edit::via_add(
        &mut session,
        args(json!({"net":"A","position":{"x":10,"y":10}})),
    )
    .unwrap();
    let board = board_get(&session, Default::default()).unwrap().result;
    let via = &board["vias"][0];
    assert!(via["drill"].is_null());
    assert!(via["size"].is_null());
    assert_eq!(via["effective_drill"], 0.4);
    assert_eq!(via["effective_size"], 0.8);
}

#[test]
fn explicit_copper_requires_authorization_for_via_attachments() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let via = board_edit::via_add(
        &mut session,
        args(json!({"net":"A","position":{"x":8,"y":9.025}})),
    )
    .unwrap()
    .result["uuid"]
        .clone();
    let trace = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1","to":via,"layer":"top","width":0.2})),
    )
    .unwrap()
    .result["traces"][0]["uuid"]
        .clone();
    let before = board_value(&session);
    let mut plan = json!({
        "remove_vias":[via],
        "traces":[{"from":"R1.1","to":"R2.1","layer":"top","width":0.2}]
    });
    let job = routing::prepare_copper_job(&session, args(plan.clone())).unwrap();
    let error = routing::run_job(job).unwrap_err();
    assert!(error.to_string().contains("attached trace"), "{error}");
    plan["remove_traces"] = json!([trace]);
    let job = routing::prepare_copper_job(&session, args(plan)).unwrap();
    let trial = routing::run_job(job).unwrap();
    assert!(trial.info().validation.acceptable);
    assert_eq!(trial.info().validation.after.unrouted, 1);
    assert_eq!(board_value(&session), before);
    let candidate = routing::finish_prepare(&mut session, trial).unwrap().result;
    assert_eq!(candidate["copper"]["removed_vias"], 1);
    let validation = &candidate["validation"];
    assert_eq!(validation["connectivity_progress"], "improved");
    assert_eq!(validation["unrouted_improvements"][0]["name"], "A");
    assert_eq!(validation["unrouted_improvements"][0]["before"], 1);
    assert_eq!(validation["unrouted_improvements"][0]["after"], 0);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":candidate["candidate"]})),
    )
    .unwrap();
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result["vias"],
        json!([])
    );
}

#[test]
fn placement_and_copper_share_preview_apply_and_undo() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let trace = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1","to":"R2.1","layer":"top","width":0.2})),
    )
    .unwrap()
    .result["traces"][0]["uuid"]
        .clone();
    let before = board_value(&session);
    let mut plan = json!({"placements":[{"component":"R1","position":{"x":6,"y":10}}]});
    let job = routing::prepare_copper_job(&session, args(plan.clone())).unwrap();
    let error = routing::run_job(job).unwrap_err();
    assert!(error.to_string().contains("protected copper"), "{error}");
    plan["remove_traces"] = json!([trace]);
    plan["traces"] = json!([{"from":"R1.1","to":"R2.1","layer":"top","width":0.2}]);
    let job = routing::prepare_copper_job(&session, args(plan)).unwrap();
    let trial = routing::run_job(job).unwrap();
    assert!(trial.info().validation.acceptable);
    assert_eq!(board_value(&session), before);
    let candidate = routing::finish_prepare(&mut session, trial).unwrap().result;
    assert_eq!(candidate["copper"]["placements"], 1);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":candidate["candidate"]})),
    )
    .unwrap();
    let board = board_get(&session, Default::default()).unwrap().result;
    let r1 = board["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["designator"] == "R1")
        .unwrap();
    assert_eq!(r1["position"], json!({"x":6.0,"y":10.0}));
    let trace = &board["traces"][0];
    let moved_anchor = [&trace["from"], &trace["to"]]
        .into_iter()
        .find(|anchor| anchor["pad"] == "R1.1")
        .unwrap();
    assert_eq!(moved_anchor["position"]["x"], 6.0);
    session.project_mut().unwrap().editor.undo().unwrap();
    assert_eq!(board_value(&session), before);
}

#[test]
fn explicit_copper_resolves_via_labels_and_applies_as_one_step() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::design_rules_set(&mut session, args(json!({"min_drill_diameter":0.3}))).unwrap();
    let original = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1","to":"R2.1","width":0.2})),
    )
    .unwrap()
    .result["traces"][0]["uuid"]
        .clone();
    let before = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let plan = json!({
        "expected_revision": revision,
        "remove_traces":[original],
        "vias":[
            {"label":"entry","net":"A","position":{"x":7,"y":9.025},"size":0.75,"drill":0.3},
            {"label":"exit","net":"A","position":{"x":13,"y":9.025},"size":0.75,"drill":0.3}
        ],
        "traces":[
            {"from":"R1.1","to":{"via":"entry"},"layer":"top","width":0.2},
            {"from":{"via":"entry"},"to":{"via":"exit"},"layer":"bottom","width":0.2},
            {"from":{"via":"exit"},"to":"R2.1","layer":"top","width":0.2}
        ]
    });
    let mut invalid = plan.clone();
    invalid["traces"][1]["to"]["via"] = json!("absent");
    assert!(routing::prepare_copper_job(&session, args(invalid)).is_err());
    let mut undersized = plan.clone();
    undersized["vias"][0]["drill"] = json!(0.25);
    let job = routing::prepare_copper_job(&session, args(undersized)).unwrap();
    let trial = routing::run_job(job).unwrap();
    assert!(trial.info().validation.acceptable);
    assert_eq!(trial.info().validation.new_warning_count, 1);
    assert_eq!(
        trial.info().validation.new_warnings[0].kind,
        "MinimumDrillDiameterViolation"
    );
    let job = routing::prepare_copper_job(&session, args(plan)).unwrap();
    let candidate = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(
        candidate["copper"],
        json!({"vias":2,"trace_segments":3,"removed_traces":1})
    );
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate}");
    assert_eq!(candidate["validation"]["before"]["unrouted"], 1);
    assert_eq!(candidate["validation"]["after"]["unrouted"], 1);
    assert_eq!(
        candidate["validation"]["connectivity_progress"],
        "unchanged"
    );
    assert!(candidate["validation"]["new_warning_count"].is_null());
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(board_value(&session), before);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":candidate["candidate"]})),
    )
    .unwrap();
    assert_ne!(board_value(&session), before);
    assert!(session.project_mut().unwrap().editor.undo().unwrap());
    assert_eq!(board_value(&session), before);
}

#[test]
fn explicit_copper_at_a_pad_centre_joins_the_pad() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let job = routing::prepare_copper_job(
        &session,
        args(json!({"traces":[
            {"from":{"x":5,"y":9.025},"to":{"x":15,"y":9.025},"net":"A","width":0.2},
            {"from":"R1.2","to":{"x":15,"y":10.975},"width":0.2}
        ]})),
    )
    .unwrap();
    let candidate = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(
        candidate["validation"]["after"]["unrouted"], 0,
        "{candidate}"
    );
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":candidate["candidate"]})),
    )
    .unwrap();
    let board = &session.project().unwrap().project().boards()[0];
    for segment in board.net_segments().values() {
        assert_eq!(segment.traces().len(), 1);
        assert!(segment.junctions().is_empty(), "{:?}", segment.junctions());
    }
}

fn plane_crossing_session(dir: &Path) -> (Session, Vec<Value>) {
    let mut session = board_session(dir);
    board_edit::design_rules_set(&mut session, args(json!({"inner_layers":1}))).unwrap();
    let mut plane_contacts = Vec::new();
    for (net, pad, x, y) in [
        ("A", "R1.1", 7.0, 9.025),
        ("A", "R2.1", 14.0, 9.025),
        ("B", "R1.2", 12.5, 7.0),
        ("B", "R2.2", 12.5, 11.0),
    ] {
        let via = board_edit::via_add(
            &mut session,
            args(json!({
                "position":{"x":x,"y":y},"net":net,"drill":0.3,"size":0.8
            })),
        )
        .unwrap()
        .result["uuid"]
            .clone();
        if net == "A" {
            plane_contacts.push(via.clone());
        }
        board_edit::trace_add(
            &mut session,
            args(json!({
                "from":pad,"to":via,"layer":"top","width":0.2
            })),
        )
        .unwrap();
    }
    board_edit::plane_add(
        &mut session,
        args(json!({
            "net":"A","layer":"bottom","connect_style":"solid","outline":[
                {"x":6.0,"y":8.5},{"x":15.0,"y":8.5},{"x":15.0,"y":9.5},{"x":6.0,"y":9.5}
            ]
        })),
    )
    .unwrap();
    (session, plane_contacts)
}

#[test]
fn board_render_uses_the_same_refill_and_air_wires_as_board_get() {
    use foilfern_mcp::tools::{layout, output};
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    let snapshot = |s: &Session| {
        let p = s.project().unwrap().project();
        let state = p.boards()[0].derived();
        (
            p.revision(),
            state.dirty_plane_layers().clone(),
            state.dirty_air_wire_nets().clone(),
            state.all_air_wires().count(),
            s.project().unwrap().editor.undo_stack().index(),
        )
    };
    let render = |s: &Session| {
        output::render(s, args(json!({"target":"board","width":740,"height":480})))
            .unwrap()
            .images
            .remove(0)
    };
    let unwarmed = snapshot(&session);
    let board = layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let expected = board["air_wires"].as_array().unwrap().len();
    assert_eq!(expected, 1);
    let before = render(&session);
    assert_eq!(snapshot(&session), unwarmed);
    board_edit::planes_rebuild(&mut session, Default::default()).unwrap();
    let filled = snapshot(&session);
    assert_eq!(filled.3, expected);
    assert!(filled.2.is_empty());
    assert_eq!(filled.4, unwarmed.4);
    assert_eq!(before, render(&session));
    assert_eq!(snapshot(&session), filled);
    // A trace on B cuts the A pour. A stale preview would keep showing
    // the old air wire even though the number of open nets stays one.
    let vias = board["vias"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["net"] == "B")
        .collect::<Vec<_>>();
    board_edit::trace_add(
        &mut session,
        args(json!({"from":vias[0]["uuid"],"to":vias[1]["uuid"],
        "width":0.2,"layer":"bottom"})),
    )
    .unwrap();
    let pending = snapshot(&session);
    let check = layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    assert_eq!(check["air_wires"][0]["net"], "A");
    let changed = render(&session);
    assert_eq!(snapshot(&session), pending);
    assert_ne!(before, changed);
    board_edit::planes_rebuild(&mut session, Default::default()).unwrap();
    assert_eq!(changed, render(&session));
}

#[test]
fn refill_repairs_only_selected_plane_nets_in_the_same_undo_step() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    let before = board_value(&session);
    let options = json!({
        "nets":["B"], "layers":["bottom"], "grid_pitch":0.2, "trace_width":0.2,
        "order":"longest_first", "refill_passes":2, "cross_pours":true
    });
    for nets in [json!(["B"]), json!([])] {
        let mut restricted = options.clone();
        restricted["nets"] = nets;
        let blocked = routing::routing_prepare(&mut session, args(restricted))
            .unwrap()
            .result;
        assert_eq!(blocked["refill"]["trials"], json!([]));
        assert_eq!(blocked["validation"]["acceptable"], false);
        assert_eq!(
            blocked["validation"]["unrouted_regression_details"][0]["name"],
            "A"
        );
    }
    let mut selected = options;
    selected["nets"] = json!(["A", "B"]);
    let prepared = routing::routing_prepare(&mut session, args(selected))
        .unwrap()
        .result;
    assert_eq!(prepared["request"]["order"], "longest_first");
    let trials = prepared["refill"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 1, "{prepared}");
    assert_eq!(trials[0]["before"]["unrouted"], 1);
    assert_eq!(trials[0]["after"]["unrouted"], 0);
    assert_eq!(trials[0]["retained"], true);
    assert_eq!(prepared["validation"]["acceptable"], true);
    assert_eq!(prepared["validation"]["after"]["unrouted"], 0);
    assert_eq!(board_value(&session), before);
    let id = json!({"candidate":prepared["candidate"]});
    let preview = routing::routing_preview(&session, args(id.clone()))
        .unwrap()
        .result;
    assert_eq!(preview["refill"], prepared["refill"]);
    routing::routing_apply(&mut session, args(id)).unwrap();
    let after = board_value(&session);
    assert_ne!(after, before);
    assert_eq!(
        board_edit::unrouted(&session, Default::default())
            .unwrap()
            .result["air_wires"],
        json!([])
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), before);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    assert_eq!(board_value(&session), after);
}

#[test]
fn automatic_refill_can_bridge_a_cut_plane_to_a_surviving_inner_region() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    board_edit::plane_add(
        &mut session,
        args(json!({
            "net":"A","layer":"inner1","connect_style":"solid","outline":[
                {"x":6.0,"y":6.0},{"x":13.6,"y":6.0},{"x":13.6,"y":13.0},{"x":6.0,"y":13.0}]
        })),
    )
    .unwrap();
    let original = board_value(&session);
    // B cuts the bottom pour. The right via of A sits outside its
    // inner pour. A tap into both pours can restore the missing link.
    let result = automatic_comparison(
        &mut session,
        json!({"options":{
        "layers":["bottom","inner1"],"layer_cost_percent":{"inner1":400},
        "grid_pitch":0.1,"trace_width":0.2,"refill_passes":1,"cross_pours":true
    },"automatic":{"max_trials":1}}),
    );
    assert!(result["recommended"].is_string(), "{result}");
    let id = json!({"candidate":result["recommended"]});
    let view = routing::routing_preview(&session, args(id.clone()))
        .unwrap()
        .result;
    let trial = &view["refill"]["trials"][0];
    assert_eq!(trial["plane_taps"], 1, "{view}");
    assert_eq!(trial["retained"], true);
    assert_eq!(view["validation"]["after"]["unrouted"], 0);
    assert_eq!(view["validation"]["new_error_count"], 0);
    assert_eq!(board_value(&session), original);
    routing::routing_apply(&mut session, args(id)).unwrap();
    assert_eq!(
        board_edit::unrouted(&session, Default::default())
            .unwrap()
            .result["air_wires"],
        json!([])
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), original);
    let params = json!({"automatic":{"max_trials":1,"plane_fanout":true},"options":{
        "layers":["bottom","inner1"],"layer_cost_percent":{"inner1":400},
        "grid_pitch":0.1,"trace_width":0.2,"refill_passes":1,"cross_pours":true
    }});
    for (field, override_value) in [("nets", json!(["B"])), ("refill_passes", json!(0))] {
        let mut bad = params.clone();
        bad["options"][field] = override_value;
        assert!(routing::prepare_comparison_job(&session, args(bad)).is_err());
    }
    let early = automatic_comparison(&mut session, params);
    assert_eq!(
        early["automatic"]["attempts"][0]["initial_plane_taps"], 1,
        "{early}"
    );
    let applied = routing::routing_apply(
        &mut session,
        args(json!({"candidate":early["recommended"]})),
    )
    .unwrap()
    .result;
    assert_eq!(applied["refill"]["initial_plane_taps"], 1);
    assert_eq!(applied["validation"]["after"]["unrouted"], 0);
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), original);
}

#[test]
fn refill_stops_on_no_progress_and_keeps_unreachable_pads_unconnected() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::plane_add(
        &mut session,
        args(json!({
            "net":"A","layer":"bottom","connect_style":"solid","outline":[
                {"x":6.0,"y":8.5},{"x":15.0,"y":8.5},{"x":15.0,"y":9.5},{"x":6.0,"y":9.5}
            ]
        })),
    )
    .unwrap();
    let before = board_value(&session);
    // Both SMT pads are on top. A pour on the other side cannot give them
    // an exit and the retry must respect the original layer restriction.
    let candidate = routing::routing_prepare(
        &mut session,
        args(json!({"nets":["A"],"layers":["bottom"],"refill_passes":3})),
    )
    .unwrap()
    .result;
    let trials = candidate["refill"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 1);
    assert_eq!(trials[0]["retained"], false);
    assert_eq!(trials[0]["before"], trials[0]["after"]);
    assert_eq!(candidate["mutation_count"], 0);
    assert_eq!(candidate["validation"]["after"]["unrouted"], 2);
    assert_eq!(board_value(&session), before);
}

#[test]
fn comparison_checks_refills_independently_and_rejects_invalid_budgets() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    let before = board_value(&session);
    let options = json!({
        "nets":["A","B"], "layers":["bottom"], "grid_pitch":0.2, "trace_width":0.2,
        "refill_passes":1, "cross_pours":true
    });
    let job = routing::prepare_comparison_job(
        &session,
        args(json!({
            "options":options,"orders":["shortest_first","constrained_first"]
        })),
    )
    .unwrap();
    let compared =
        routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
            .unwrap()
            .result;
    let entries = compared["candidates"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for entry in entries {
        assert_eq!(entry["after"]["unrouted"], 0);
        let preview =
            routing::routing_preview(&session, args(json!({"candidate":entry["candidate"]})))
                .unwrap()
                .result;
        assert_eq!(preview["refill"]["trials"][0]["retained"], true);
    }
    assert!(routing::prepare_job(&session, args(json!({"refill_passes":4}))).is_err());
    assert!(
        routing::prepare_comparison_job(
            &session,
            args(json!({"options":{"order":"longest_first"}}))
        )
        .is_err()
    );
    assert!(routing::prepare_staged_job(&session, args(json!({"options":options}))).is_err());
    assert_eq!(board_value(&session), before);
}

#[test]
fn explicit_gap_acknowledgement_is_exact_noncritical_and_undoable() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(dir.path());
    let before = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let prepare = |s: &mut Session, critical: bool| {
        let priority = if critical { json!(["A"]) } else { json!([]) };
        let out = routing::routing_prepare(
            s,
            args(json!({
                "nets":["A","B"],"layers":["bottom"],"grid_pitch":0.2,"trace_width":0.2,
                "critical_nets":priority,"cross_pours":true
            })),
        )
        .unwrap()
        .result;
        assert_eq!(
            out["validation"]["unrouted_regression_details"][0]["name"], "A",
            "{out}"
        );
        out["candidate"].clone()
    };
    let apply = |s: &mut Session, key: &Value, accept: Value| {
        routing::routing_apply(
            s,
            args(json!({
                "candidate":key,"expected_revision":revision,"accept_unrouted":accept
            })),
        )
    };
    let priority = prepare(&mut session, true);
    assert_eq!(
        apply(&mut session, &priority, json!(["A"]))
            .unwrap_err()
            .kind,
        ErrorKind::Refused
    );
    let candidate = prepare(&mut session, false);
    for wrong in [
        json!([]),
        json!(["B"]),
        json!(["a"]),
        json!(["A", "B"]),
        json!(["A", "A"]),
    ] {
        assert_eq!(
            apply(&mut session, &candidate, wrong).unwrap_err().kind,
            ErrorKind::Refused
        );
        assert_eq!(session.project().unwrap().project().revision(), revision);
    }
    assert_eq!(board_value(&session), before);
    let out = apply(&mut session, &candidate, json!(["A"])).unwrap();
    assert_eq!(out.result["accepted_unrouted"], json!(["A"]));
    assert_eq!(out.result["validation"]["acceptable"], false);
    assert_eq!(
        out.result["validation"]["connectivity_progress"],
        "regressed"
    );
    assert_eq!(out.result["validation"]["new_error_count"], 0);
    assert_eq!(out.result["applied"], true);
    assert!(out.warnings.iter().any(|w| w.contains("acknowledged")));
    assert_eq!(
        board_edit::unrouted(&session, Default::default())
            .unwrap()
            .result["air_wires"][0]["net"],
        "A"
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), before);
    assert!(apply(&mut session, &priority, json!(["A"])).is_err());
}

#[test]
fn builtin_candidate_cannot_break_another_nets_plane_connection() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let (mut session, plane_contacts) = plane_crossing_session(temp.path());
    let revision = session.project().unwrap().project().revision();
    let gaps = board_edit::unrouted(&session, Default::default())
        .unwrap()
        .result["air_wires"]
        .clone();
    assert_eq!(gaps.as_array().unwrap().len(), 1, "{gaps}");
    assert_eq!(gaps[0]["net"], "B");
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result["air_wires"],
        gaps
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);

    let mut request = json!({
        "nets":["B"],"layers":["bottom"],"grid_pitch":0.2,"trace_width":0.2
    });
    // On its own the router goes around the pour of A.
    let around = routing::routing_prepare(&mut session, args(request.clone())).unwrap();
    let validation = &around.result["validation"];
    assert_eq!(validation["connectivity_progress"], "improved");
    assert_eq!(validation["after"]["unrouted"], 0);
    assert!(validation.get("narrowed_supplies").is_none());
    let discard = json!({"candidate":around.result["candidate"]});
    routing::routing_discard(&mut session, args(discard)).unwrap();

    request["cross_pours"] = json!(true);
    let candidate = routing::routing_prepare(&mut session, args(request))
        .unwrap()
        .result;
    let validation = &candidate["validation"];
    assert!(candidate.get("refill").is_none());
    assert_eq!(validation["new_copper_error_count"], 0, "{candidate:#}");
    assert_eq!(validation["connectivity_progress"], "regressed");
    assert_eq!(validation["unrouted_improvements"][0]["name"], "B");
    assert_eq!(
        validation["unrouted_regressions"].as_array().unwrap().len(),
        1,
        "{candidate:#}"
    );
    let split = &validation["unrouted_regression_details"][0];
    assert_eq!(split["net"], validation["unrouted_regressions"][0]);
    assert_eq!(split["name"], "A");
    assert_eq!(split["before"], 0);
    assert_eq!(split["after"], 1);
    let gap = &split["air_wires"][0];
    let ends = [&gap["from_mm"], &gap["to_mm"]];
    assert!(ends.contains(&&json!([7.0, 9.025])), "{gap}");
    assert!(ends.contains(&&json!([14.0, 9.025])), "{gap}");
    assert_eq!(validation["acceptable"], false, "{candidate:#}");
    let rejected = routing::routing_apply(
        &mut session,
        args(json!({
            "candidate":candidate["candidate"]
        })),
    )
    .unwrap_err();
    assert_eq!(rejected.kind, ErrorKind::Refused);
    assert_eq!(session.project().unwrap().project().revision(), revision);

    let job = routing::prepare_copper_job(
        &session,
        args(json!({
            "base_candidate":candidate["candidate"],
            "traces":[{"from":plane_contacts[0],"to":plane_contacts[1],"layer":"inner1","width":0.2}]
        })),
    )
    .unwrap();
    let repaired = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(repaired["copper"]["base_candidate"], candidate["candidate"]);
    assert_eq!(repaired["validation"]["acceptable"], true, "{repaired}");
    assert_eq!(repaired["validation"]["before"]["unrouted"], 1);
    assert_eq!(repaired["validation"]["after"]["unrouted"], 0);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":repaired["candidate"]})),
    )
    .unwrap();
    assert!(
        board_edit::unrouted(&session, Default::default())
            .unwrap()
            .result["air_wires"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn staged_routing_discards_a_plane_cut_and_keeps_the_other_net() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    for (name, x) in [("R3", 21), ("R4", 27)] {
        schematic_edit::component_add(
            &mut session,
            args(json!({"part":"R-0805","designator":name})),
        )
        .unwrap();
        board_edit::device_place(
            &mut session,
            args(json!({"component":name,"position":{"x":x,"y":10},"rotation":90})),
        )
        .unwrap();
    }
    schematic_edit::connect(
        &mut session,
        args(json!({"net":"C","pins":["R3.1","R4.1"]})),
    )
    .unwrap();
    for (net, pad, x, y) in [
        ("A", "R1.1", 7.0, 9.025),
        ("A", "R2.1", 14.0, 9.025),
        ("B", "R1.2", 12.5, 7.0),
        ("B", "R2.2", 12.5, 11.0),
        ("C", "R3.1", 21.0, 8.0),
        ("C", "R4.1", 27.0, 8.0),
    ] {
        let via = board_edit::via_add(
            &mut session,
            args(json!({"position":{"x":x,"y":y},"net":net,"drill":0.3,"size":0.8})),
        )
        .unwrap()
        .result["uuid"]
            .clone();
        board_edit::trace_add(
            &mut session,
            args(json!({"from":pad,"to":via,"layer":"top","width":0.2})),
        )
        .unwrap();
    }
    board_edit::plane_add(
        &mut session,
        args(json!({
            "net":"A","layer":"bottom","connect_style":"solid","outline":[
                {"x":6.0,"y":8.5},{"x":15.0,"y":8.5},{"x":15.0,"y":9.5},{"x":6.0,"y":9.5}
            ]
        })),
    )
    .unwrap();
    let board = board_value(&session);
    let open = session.project().unwrap();
    let revision = open.project().revision();
    let index = open.editor.undo_stack().index();
    let job = routing::prepare_staged_job(
        &session,
        args(json!({"options":{
            "nets":["B","C"],"layers":["bottom"],"grid_pitch":0.2,"trace_width":0.2,
            "expected_revision":revision,"cross_pours":true
        }})),
    )
    .unwrap();
    let result = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(result["validation"]["before"]["unrouted"], 2);
    assert_eq!(result["validation"]["after"]["unrouted"], 1);
    assert_eq!(result["validation"]["acceptable"], true);
    let trials = result["staged"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 3, "{result}");
    assert_eq!(trials[0]["outcome"], "rejected");
    assert_eq!(trials[0]["validation"]["acceptable"], false);
    assert_eq!(
        trials[0]["validation"]["unrouted_regression_details"][0]["name"],
        "A"
    );
    assert_eq!(trials[1]["outcome"], "rejected");
    assert_eq!(trials[2]["outcome"], "retained");
    assert_eq!(trials[2]["validation"]["before"]["unrouted"], 2);
    assert_eq!(board_value(&session), board);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    routing::routing_apply(&mut session, args(json!({"candidate":result["candidate"]}))).unwrap();
    let gaps = board_edit::unrouted(&session, Default::default())
        .unwrap()
        .result;
    assert_eq!(gaps["count"], 1);
    assert_eq!(gaps["air_wires"][0]["net"], "B");
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        index + 1
    );
    assert!(session.project_mut().unwrap().editor.undo().unwrap());
    assert_eq!(board_value(&session), board);
}

#[test]
fn staged_routing_reports_pending_and_deferred_nets() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let job = routing::prepare_staged_job(
        &session,
        args(json!({
            "options":{"nets":["A","B"],"critical_nets":["B"]},
            "batch_size":1,"max_trials":1
        })),
    )
    .unwrap();
    let result = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    let a = foilfern_mcp::resolve::net(session.project().unwrap().project(), "A")
        .unwrap()
        .0;
    assert_eq!(result["staged"]["stop_reason"], "trial_limit");
    let pending = &result["staged"]["pending_nets"][0];
    assert_eq!(pending["net"], json!(a));
    assert_eq!(pending["name"], "A");
    assert_eq!(pending["unrouted"], 1);
    assert!(pending["initial_max_gap_mm"].as_f64().unwrap() > 1.0);
    assert_eq!(result["staged"]["remaining_nets"], json!([pending]));
    assert_eq!(result["staged"]["trials"][0]["outcome"], "retained");
    let job = routing::prepare_staged_job(
        &session,
        args(json!({"options":{"nets":["A","B"],"critical_nets":["B"]},"max_gap_mm":1})),
    )
    .unwrap();
    let result = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(result["staged"]["stop_reason"], "completed");
    assert_eq!(result["staged"]["deferred_nets"][0]["net"], json!(a));
    assert_eq!(result["staged"]["deferred_nets"][0]["name"], "A");
    assert_eq!(result["validation"]["after"]["unrouted"], 1);
    assert_eq!(
        routing::prepare_staged_job(&session, args(json!({"options":{}})))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidArgument
    );
}

#[test]
fn return_path_reports_layer_changes_and_unbacked_layers() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    board_edit::plane_add(
        &mut session,
        args(json!({"net":"A","layer":"inner1","connect_style":"solid"})),
    )
    .unwrap();
    let original = board_value(&session);
    // On this three-layer board Top and Bottom share the middle plane.
    // Selecting only the bottom pour leaves neither signal layer backed.
    for (layer, radius, common, distant) in [
        ("inner1", 0.5, true, 0),
        ("bottom", 0.5, false, 2),
        ("bottom", 3.0, false, 0),
    ] {
        let options = json!({
            "nets":["B"], "layers":["bottom"], "grid_pitch":0.2, "trace_width":0.2,
            "return_path":{"reference_net":"A","signal_nets":["B"],
                "reference_layers":[layer],"contact_radius":radius,"guide":false,
                "full_width":true}
        });
        let result = routing::routing_prepare(&mut session, args(options))
            .unwrap()
            .result;
        let review = &result["return_path"];
        let summary = &review["summary"];
        assert_eq!(summary["signal_vias"], 2, "{review}");
        assert_eq!(summary["distant_changes"], distant);
        assert_eq!(
            summary["changes_without_common_plane"],
            if common { 0 } else { 2 }
        );
        assert_eq!(
            summary["nonadjacent_nm"],
            if common {
                json!(0)
            } else {
                summary["total_nm"].clone()
            }
        );
        assert_eq!(
            summary["penalty_nm"].as_u64().unwrap(),
            summary["uncovered_nm"].as_u64().unwrap() + distant as u64 * (radius * 1e6) as u64
        );
        assert_eq!(review["transitions"].as_array().unwrap().len(), 2);
        for transition in review["transitions"].as_array().unwrap() {
            assert_eq!(transition["common_plane"], common);
            assert!(transition["distance_nm"].as_u64().unwrap() > 2_000_000);
        }
        assert_eq!(review["by_net"]["B"], *summary);
        assert_eq!(board_value(&session), original);
    }
}

#[test]
fn return_path_comparison_avoids_a_slot_and_remeasures_after_refill() {
    use foilfern_core::geometry::ZoneRules;
    use foilfern_core::types::{Layer, Point};
    use foilfern_editor::commands::{AddZone, closed_path};
    use foilfern_mcp::tools::ground_reference;
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::plane_add(
        &mut session,
        args(json!({"net":"B","layer":"bottom","keep_islands":true,"min_width":0})),
    )
    .unwrap();
    let via = board_edit::via_add(
        &mut session,
        args(json!({"position":{"x":17,"y":10.975},"net":"B","drill":0.3,"size":0.8})),
    )
    .unwrap()
    .result["uuid"]
        .clone();
    for (from, to) in [("R2.2", via), ("R1.2", json!("R2.2"))] {
        board_edit::trace_add(
            &mut session,
            args(json!({"from":from,"to":to,"layer":"top","width":0.2})),
        )
        .unwrap();
    }
    session
        .project_mut()
        .unwrap()
        .editor
        .execute(AddZone {
            board: None,
            layers: [Layer::BOT_COPPER].into_iter().collect(),
            rules: ZoneRules::NO_PLANES,
            outline: closed_path(&[
                Point::from_nm(9_000_000, 8_000_000),
                Point::from_nm(11_000_000, 8_000_000),
                Point::from_nm(11_000_000, 10_500_000),
                Point::from_nm(9_000_000, 10_500_000),
            ]),
        })
        .unwrap();
    let original = board_value(&session);
    let params = json!({"automatic":{"max_trials":2,"keep":2},"options":{
        "nets":["A"],"layers":["top"],"trace_width":0.2,"critical_nets":["A"],
        "return_path":{"reference_net":"B"}
    }});
    let result = automatic_comparison(&mut session, params.clone());
    let steps = result["automatic"]["attempts"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{result}");
    let (guided, ordinary) = (&steps[0]["return_path"], &steps[1]["return_path"]);
    assert_eq!(guided["guided"], true);
    assert_eq!(ordinary["guided"], false);
    assert_eq!(ordinary["uncovered_nm"], 2_000_000, "{result}");
    assert!(
        guided["uncovered_nm"].as_u64().unwrap() < 100_000,
        "{result}"
    );
    assert_eq!(guided["nonadjacent_nm"], 0);
    assert_eq!(result["candidates"][0]["return_path"], *guided);
    assert_eq!(board_value(&session), original);
    let selected = result["recommended"].clone();
    let view = routing::routing_preview(&session, args(json!({"candidate":selected})))
        .unwrap()
        .result;
    assert_eq!(view["return_path"]["summary"], *guided);
    let applied = routing::routing_apply(&mut session, args(json!({"candidate":selected})))
        .unwrap()
        .result;
    assert_eq!(applied["validation"]["after"]["unrouted"], 0);
    assert_eq!(applied["return_path"]["summary"], *guided);
    let independent = ground_reference::run(
        ground_reference::prepare(
            &session,
            args(json!({
                "reference":{"signal_nets":["A"],"reference_net":"B","reference_layer":"bottom"}
            })),
        )
        .unwrap(),
    )
    .unwrap()
    .result;
    let length = independent["coverage"]["nets"][0]["gaps"]["length_mm"]
        .as_f64()
        .unwrap();
    assert!((guided["uncovered_nm"].as_f64().unwrap() - length * 1e6).abs() < 3.);
    session.project_mut().unwrap().editor.undo().unwrap();
    assert_eq!(board_value(&session), original);
    for invalid in [
        json!({"reference_net":"A","signal_nets":["B"]}),
        json!({"reference_net":"B","signal_nets":["B"]}),
        json!({"reference_net":"B","signal_nets":["A"],"reference_layers":["top"]}),
        json!({"reference_net":"B","signal_nets":["A"],"contact_radius":0}),
    ] {
        assert!(routing::prepare_job(&session, args(json!({"return_path":invalid}))).is_err());
    }
}

#[test]
fn reference_coverage_finds_a_hole_and_previews_a_reroute_with_no_air_wires() {
    use foilfern_core::geometry::ZoneRules;
    use foilfern_core::types::{Layer, Point};
    use foilfern_editor::commands::{AddZone, closed_path};
    use foilfern_mcp::tools::ground_reference;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let signal = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1","to":"R2.1","layer":"top","width":0.2})),
    )
    .unwrap()
    .result["traces"][0]["uuid"]
        .clone();
    // Keep the rectangular cutouts exact. The default minimum-width
    // cleanup would round their corners before we test the trace inset.
    board_edit::plane_add(
        &mut session,
        args(json!({"net":"B","layer":"bottom","keep_islands":true,"min_width":0})),
    )
    .unwrap();
    let reference = json!({
        "signal_nets":["A"], "reference_net":"B", "reference_layer":"bottom"
    });
    let check = |session: &Session| {
        ground_reference::run(
            ground_reference::prepare(session, args(json!({"reference":reference}))).unwrap(),
        )
        .unwrap()
        .result["coverage"]
            .clone()
    };
    let floating = check(&session);
    assert_eq!(floating["connected_reference_fragments"], 0);
    assert_eq!(floating["nets"][0]["covered_fraction"], 0.0);

    let via = board_edit::via_add(
        &mut session,
        args(json!({"position":{"x":17,"y":10.975},"net":"B","drill":0.3,"size":0.8})),
    )
    .unwrap()
    .result["uuid"]
        .clone();
    board_edit::trace_add(
        &mut session,
        args(json!({"from":"R2.2","to":via,"layer":"top","width":0.2})),
    )
    .unwrap();
    board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.2","to":"R2.2","layer":"top","width":0.2})),
    )
    .unwrap();
    assert_eq!(check(&session)["nets"][0]["covered_fraction"], 1.0);

    // The bottom keepout misses the axis by 50 µm but cuts under one
    // side of the 200 µm trace. The default must keep reporting no gap.
    let mut full = reference.clone();
    full["full_width"] = json!(true);
    session
        .project_mut()
        .unwrap()
        .editor
        .execute(AddZone {
            board: None,
            layers: [Layer::BOT_COPPER].into_iter().collect(),
            rules: ZoneRules::NO_PLANES,
            outline: closed_path(&[
                Point::from_nm(7_000_000, 9_075_000),
                Point::from_nm(8_000_000, 9_075_000),
                Point::from_nm(8_000_000, 9_800_000),
                Point::from_nm(7_000_000, 9_800_000),
            ]),
        })
        .unwrap();
    assert_eq!(check(&session)["nets"][0]["gaps"]["count"], 0);
    let edge = ground_reference::run(
        ground_reference::prepare(&session, args(json!({"reference":full}))).unwrap(),
    )
    .unwrap()
    .result;
    assert_eq!(edge["full_width"], true);
    let edge_gaps = &edge["coverage"]["nets"][0]["gaps"];
    assert_eq!(edge_gaps["count"], 1, "{edge:#}");
    assert_eq!(edge_gaps["items"][0]["trace"], signal);
    let gap_mm = edge_gaps["length_mm"].as_f64().unwrap();
    // One mm plus the two round corners at 50 µm from the axis.
    assert!(
        (gap_mm - (1.0 + 2.0 * (0.1_f64.powi(2) - 0.05_f64.powi(2)).sqrt())).abs() < 0.001,
        "{edge:#}"
    );

    let outline = closed_path(&[
        Point::from_nm(9_000_000, 8_500_000),
        Point::from_nm(11_000_000, 8_500_000),
        Point::from_nm(11_000_000, 9_500_000),
        Point::from_nm(9_000_000, 9_500_000),
    ]);
    session
        .project_mut()
        .unwrap()
        .editor
        .execute(AddZone {
            board: None,
            layers: [Layer::BOT_COPPER].into_iter().collect(),
            rules: ZoneRules::NO_PLANES,
            outline,
        })
        .unwrap();
    let before = check(&session);
    let gap = &before["nets"][0]["gaps"]["items"][0];
    assert_eq!(gap["trace"], signal);
    assert_eq!(gap["from"], json!({"x":9.0,"y":9.025}));
    assert_eq!(gap["to"], json!({"x":11.0,"y":9.025}));
    assert_eq!(gap["length_mm"], 2.0);
    let revision = session.project().unwrap().project().revision();
    let job = routing::prepare_edit_job(
        &session,
        args(json!({
            "replacements":[{"traces":[signal],"points":[{"x":8,"y":7},{"x":12,"y":7}]}]
        })),
    )
    .unwrap();
    let candidate = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(candidate["validation"]["before"]["unrouted"], 0);
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate:#}");
    let key = &candidate["candidate"];
    let preview = routing::routing_preview(
        &session,
        args(json!({"candidate":key, "reference":reference})),
    )
    .unwrap()
    .result;
    let coverage = &preview["reference_coverage"];
    assert!(coverage.get("full_width").is_none());
    assert_eq!(coverage["before"], before);
    assert_eq!(coverage["changes"][0]["resolved_gaps"]["length_mm"], 2.0);
    assert_eq!(coverage["changes"][0]["new_gaps"]["count"], 0);
    let wide_preview =
        routing::routing_preview(&session, args(json!({"candidate":key, "reference":full})))
            .unwrap()
            .result;
    let wide = &wide_preview["reference_coverage"];
    assert_eq!(wide["full_width"], true);
    assert_eq!(wide["before"]["nets"][0]["gaps"]["count"], 2);
    assert_eq!(wide["changes"][0]["resolved_gaps"]["count"], 2);
    assert_eq!(wide["after"]["nets"][0]["gaps"]["count"], 0);
    assert_eq!(wide["changes"][0]["new_gaps"]["count"], 0);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    routing::routing_apply(&mut session, args(json!({"candidate":key}))).unwrap();
    assert_eq!(check(&session), coverage["after"]);
}

#[test]
fn plane_diagnostic_distinguishes_discarded_and_kept_islands_without_editing() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    for keep_islands in [false, true] {
        let plane = board_edit::plane_add(
            &mut session,
            args(json!({
                "net":"A", "layer":"bottom", "keep_islands":keep_islands
            })),
        )
        .unwrap()
        .result["uuid"]
            .clone();
        let before = board_value(&session);
        let revision = session.project().unwrap().project().revision();
        let job = board_edit::prepare_plane_diagnostic(
            &session,
            args(json!({
                "plane":plane, "probe":{"x":10,"y":10}, "expected_revision":revision
            })),
        )
        .unwrap();
        let report = board_edit::run_plane_diagnostic(job).unwrap();
        let report = board_edit::finish_plane_diagnostic(&session, report)
            .unwrap()
            .result;
        let status = if keep_islands {
            "island_kept"
        } else {
            "island_discarded"
        };
        assert_eq!(report["probe"]["status"], status);
        assert_eq!(report["totals"][status]["count"], 1);
        assert!(report["totals"][status]["area_mm2"].as_f64().unwrap() > 0.0);

        // Without a plane all of them are looked at.
        let all = |request: Value| {
            let job = board_edit::prepare_plane_diagnostic(&session, args(request)).unwrap();
            board_edit::run_plane_diagnostic(job).unwrap().result
        };
        let report = all(json!({"probe":{"x":10,"y":10}}));
        let islands = report["islands"].as_array().unwrap();
        assert_eq!(report["island_count"], islands.len());
        for listed in [islands, report["probe"]["fragments"].as_array().unwrap()] {
            let own = listed.iter().find(|island| island["plane"] == plane);
            let own = own.unwrap_or_else(|| panic!("{report:#}"));
            assert_eq!(
                (&own["net"], &own["layer"]),
                (&json!("A"), &json!("bot_cu"))
            );
            assert_eq!(own["status"], status);
        }
        let large = all(json!({"min_area_mm2":5000}));
        assert_eq!(large["islands"], json!([]));
        assert_eq!(board_value(&session), before);
        assert_eq!(session.project().unwrap().project().revision(), revision);
    }
}

#[test]
fn plane_stitch_previews_and_restores_discarded_copper_with_one_undo() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let plane = board_edit::plane_add(&mut session, args(json!({"net":"A", "layer":"bottom"})))
        .unwrap()
        .result["uuid"]
        .clone();
    let board = board_get(&session, Default::default()).unwrap().result;
    let pads = board["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["designator"] == "R1")
        .unwrap()["pads"]
        .as_array()
        .unwrap();
    let pad_y = pads.iter().find(|pad| pad["net"] == "A").unwrap()["position"]["y"].clone();
    let foreign_pad = pads.iter().find(|pad| pad["net"] == "B").unwrap();
    let position = json!({"x":8, "y":pad_y});
    let diagnose = |session: &Session| {
        board_edit::run_plane_diagnostic(
            board_edit::prepare_plane_diagnostic(
                session,
                args(json!({"plane":plane, "probe":position})),
            )
            .unwrap(),
        )
        .unwrap()
        .result["probe"]["status"]
            .clone()
    };
    assert_eq!(diagnose(&session), "island_discarded");
    let before = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let request = json!({
        "plane":plane, "from":"R1.1", "from_layer":"top", "position":position,
        "trace_width":0.2, "via_drill":0.3, "via_size":0.8, "expected_revision":revision
    });
    let mut blocked = request.clone();
    blocked["position"] = foreign_pad["position"].clone();
    let job = routing::prepare_plane_stitch_job(&session, args(blocked)).unwrap();
    let rejected = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(rejected["validation"]["acceptable"], false);
    assert!(
        rejected["validation"]["new_copper_error_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(
        routing::routing_apply(
            &mut session,
            args(json!({"candidate":rejected["candidate"]}))
        )
        .unwrap_err()
        .kind,
        ErrorKind::Refused
    );

    let job = routing::prepare_plane_stitch_job(&session, args(request)).unwrap();
    let candidate = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate:#}");
    assert_eq!(candidate["validation"]["new_copper_error_count"], 0);
    assert_eq!(candidate["plane_stitch"]["net_name"], "A");
    assert!(
        candidate["plane_stitch"]["connected_fragment_area_after_mm2"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    let selected = candidate["candidate"].clone();
    let preview = routing::routing_preview(
        &session,
        args(json!({"candidate":selected,"plane_probes":{"plane":plane,"points":[position]}})),
    )
    .unwrap()
    .result;
    assert_eq!(preview["plane_probes"]["plane"], plane);
    assert_eq!(
        preview["plane_probes"]["points"][0],
        json!({"point":{"x":8.0,"y":pad_y},"before":"island_discarded","after":"connected"})
    );
    assert_eq!(preview["plane_stitch"], candidate["plane_stitch"]);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(board_value(&session), before);
    let applied = routing::routing_apply(&mut session, args(json!({"candidate":selected})))
        .unwrap()
        .result;
    assert_eq!(applied["validation"], candidate["validation"]);
    assert_eq!(diagnose(&session), "connected");
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), before);
    assert_eq!(diagnose(&session), "island_discarded");
}

#[test]
fn local_via_rejects_blocked_site_and_applies_a_checked_alternative() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::device_place(
        &mut session,
        args(json!({"component":"R2","position":{"x":8,"y":10},"side":"bottom","rotation":90})),
    )
    .unwrap();
    let before = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let board = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let foreign_pad = board["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dev| dev["designator"] == "R1")
        .unwrap()["pads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pad| pad["net"] == "B")
        .unwrap();
    let request = json!({
        "from":"R1.1", "from_layer":"top", "to":"R2.1", "to_layer":"bottom",
        "trace_width":0.2, "via_drill":0.3, "via_size":0.6, "expected_revision":revision,
    });
    let mut blocked = request.clone();
    blocked["position"] = foreign_pad["position"].clone();
    let blocked = routing::prepare_via_job(&session, args(blocked)).unwrap();
    assert_eq!(
        routing::run_job(blocked).unwrap_err().kind,
        ErrorKind::InvalidArgument
    );

    let job = routing::prepare_via_job(&session, args(request)).unwrap();
    let trial = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(board_value(&session), before);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(trial["validation"]["before"]["unrouted"], 2);
    assert_eq!(trial["validation"]["after"]["unrouted"], 1);
    assert_eq!(trial["validation"]["acceptable"], true);
    let selected = trial["candidate"].clone();
    let preview = routing::routing_preview(&session, args(json!({"candidate":selected})))
        .unwrap()
        .result;
    assert_eq!(preview["via_connection"], trial["via_connection"]);
    let applied = routing::routing_apply(&mut session, args(json!({"candidate":selected})))
        .unwrap()
        .result;
    assert_eq!(applied["validation"], trial["validation"]);
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), before);
}

#[test]
fn add_graphic_polygon_closes_path_and_supports_undo() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let revision = session.project().unwrap().project().revision();
    let before = board_value(&session);
    let request = json!({
        "layer":"top_legend", "expected_revision":revision,
        "vertices":[{"x":2,"y":2},{"x":4,"y":2},{"x":4,"y":4},{"x":2,"y":2}],
    });
    let result = board_edit::board_polygon_add(&mut session, args(request.clone()))
        .unwrap()
        .result;
    assert_eq!(result["line_width"], 0.2);
    assert_eq!(result["path"].as_array().unwrap().len(), 4);
    assert_eq!(result["path"][0], result["path"][3]);
    let board = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    assert!(
        board["polygons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|poly| poly["uuid"] == result["uuid"])
    );
    assert_eq!(
        board_edit::board_polygon_add(&mut session, args(request))
            .unwrap_err()
            .kind,
        ErrorKind::StaleRevision
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), before);
}

#[test]
fn preparation_and_paginated_preview_leave_live_state_and_redo_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    edit_author(&mut session);
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    let open = session.project().unwrap();
    let revision = open.project().revision();
    let history = open.editor.undo_stack().history();
    let history_index = open.editor.undo_stack().index();
    let filesystem = open.file_system.save_state();
    let dirty = open.has_unsaved_changes();
    let board = board_value(&session);
    let netlist = circuit::netlist(&session).unwrap().result;
    assert!(open.editor.undo_stack().can_redo());

    let net = foilfern_mcp::resolve::net(open.project(), "A").unwrap().0;
    let prepared = routing::routing_prepare(
        &mut session,
        args(json!({
            "expected_revision":revision, "pad_escape":true, "critical_nets":["A"], "via_cost":0
        })),
    )
    .unwrap();
    assert_eq!(prepared.result["base_revision"], revision);
    assert_eq!(prepared.result["request"]["pad_escape"], true);
    assert_eq!(prepared.result["request"]["via_cost"], 0);
    assert_eq!(
        prepared.result["request"]["critical_nets"],
        json!([foilfern_editor::commands::NetRef::Id(net)])
    );
    assert_eq!(
        prepared.result["validation"]["acceptable"], true,
        "{prepared:?}"
    );
    assert_eq!(prepared.result["validation"]["after"]["unrouted"], 0);
    let candidate = prepared.result["candidate"].clone();
    let count = prepared.result["mutation_count"].as_u64().unwrap() as usize;
    assert!(count > 1);
    let mut mutations = Vec::new();
    let mut offset = 0;
    loop {
        let preview = routing::routing_preview(
            &session,
            args(json!({
                "candidate": candidate, "offset": offset, "limit": 1
            })),
        )
        .unwrap();
        assert_eq!(preview.result["stale"], false);
        assert_eq!(preview.result["offset"], offset);
        let page = preview.result["mutations"].as_array().unwrap();
        assert!(page.len() <= 1);
        mutations.extend(page.iter().cloned());
        match preview.result["next_offset"].as_u64() {
            Some(next) => {
                assert!(next > offset as u64);
                offset = next as usize;
            }
            None => break,
        }
    }
    assert_eq!(mutations.len(), count);
    let open = session.project().unwrap();
    assert_eq!(open.project().revision(), revision);
    assert_eq!(open.editor.undo_stack().history(), history);
    assert_eq!(open.editor.undo_stack().index(), history_index);
    assert!(open.editor.undo_stack().can_redo());
    assert_eq!(open.file_system.save_state(), filesystem);
    assert_eq!(open.has_unsaved_changes(), dirty);
    assert_eq!(board_value(&session), board);
    assert_eq!(circuit::netlist(&session).unwrap().result, netlist);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    assert!(
        session
            .project()
            .unwrap()
            .project()
            .metadata()
            .author
            .ends_with(" changed")
    );
}

#[test]
fn apply_replays_exact_preview_with_one_undo_group_and_consumes_candidate() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let baseline = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let history = session
        .project()
        .unwrap()
        .editor
        .undo_stack()
        .history()
        .len();
    let prepared = routing::routing_prepare(&mut session, args(json!({}))).unwrap();
    let candidate = prepared.result["candidate"].clone();
    let preview = routing::routing_preview(
        &session,
        args(json!({"candidate": candidate, "limit": 200})),
    )
    .unwrap();
    assert!(preview.result["next_offset"].is_null());
    let mutations: Vec<Mutation> =
        serde_json::from_value(preview.result["mutations"].clone()).unwrap();
    let mut expected = ProjectEditor::new(session.project().unwrap().project().snapshot().unwrap());
    expected
        .apply_mutations("Exact preview", mutations)
        .unwrap();
    let expected_board = serde_json::to_value(expected.project().boards()).unwrap();
    let applied = routing::routing_apply(
        &mut session,
        args(json!({
            "candidate": candidate, "expected_revision": revision
        })),
    )
    .unwrap();
    assert_eq!(
        applied.result["validation"]["acceptable"], true,
        "{applied:?}"
    );
    assert_eq!(applied.result["revision_before"], revision);
    assert_eq!(board_value(&session), expected_board);
    assert_eq!(
        session
            .project()
            .unwrap()
            .editor
            .undo_stack()
            .history()
            .len(),
        history + 1
    );
    assert_eq!(
        board_edit::unrouted(&session, Default::default())
            .unwrap()
            .result["count"],
        0
    );
    assert_eq!(
        routing::routing_apply(&mut session, args(json!({"candidate": candidate})))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), baseline);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    assert_eq!(board_value(&session), expected_board);
}

#[test]
fn edit_then_undo_still_invalidates_candidate_and_failed_apply_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let prepared = routing::routing_prepare(&mut session, args(json!({}))).unwrap();
    let candidate = prepared.result["candidate"].clone();
    edit_author(&mut session);
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    let preview =
        routing::routing_preview(&session, args(json!({"candidate": candidate}))).unwrap();
    assert_eq!(preview.result["stale"], true);
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().history();
    let filesystem = session.project().unwrap().file_system.save_state();
    let board = board_value(&session);
    assert_eq!(
        routing::routing_apply(
            &mut session,
            args(json!({
                "candidate": candidate, "expected_revision": revision
            }))
        )
        .unwrap_err()
        .kind,
        ErrorKind::StaleRevision
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().history(),
        history
    );
    assert_eq!(
        session.project().unwrap().file_system.save_state(),
        filesystem
    );
    assert_eq!(board_value(&session), board);
}

#[test]
fn candidate_storage_is_bounded_and_discard_releases_capacity() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let mut candidates = Vec::new();
    for _ in 0..8 {
        candidates.push(
            routing::routing_prepare(&mut session, args(json!({})))
                .unwrap()
                .result["candidate"]
                .clone(),
        );
    }
    assert_eq!(
        routing::routing_prepare(&mut session, args(json!({})))
            .unwrap_err()
            .kind,
        ErrorKind::Refused
    );
    let discarded = candidates.remove(0);
    routing::routing_discard(&mut session, args(json!({"candidate": discarded}))).unwrap();
    assert_eq!(
        routing::routing_preview(&session, args(json!({"candidate": discarded})))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        routing::routing_discard(&mut session, args(json!({"candidate": discarded})))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    routing::routing_prepare(&mut session, args(json!({}))).unwrap();
    let invalid = routing::routing_preview(
        &session,
        args(json!({"candidate": candidates[0], "limit": 201})),
    )
    .unwrap_err();
    assert_eq!(invalid.kind, ErrorKind::InvalidArgument);
}

#[test]
fn candidate_arguments_are_strict_and_revision_is_checked_before_preparation() {
    assert!(
        serde_json::from_value::<routing::RoutingPrepareArgs>(json!({"backend": "freerouting"}))
            .is_err()
    );
    assert!(
        serde_json::from_value::<routing::RoutingPreviewArgs>(
            json!({"candidate": "bad", "unknown": true})
        )
        .is_err()
    );
    assert!(serde_json::from_value::<routing::RoutingCandidateArgs>(json!({})).is_err());
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let revision = session.project().unwrap().project().revision();
    assert_eq!(
        routing::routing_prepare(
            &mut session,
            args(json!({"expected_revision": revision + 1}))
        )
        .unwrap_err()
        .kind,
        ErrorKind::StaleRevision
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        routing::routing_preview(&session, args(json!({"candidate": "malformed"})))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidArgument
    );
}

#[test]
fn comparison_previews_independent_patches_and_applies_only_the_chosen_order() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    let open = session.project().unwrap();
    let revision = open.project().revision();
    let history = open.editor.undo_stack().index();
    let job = routing::prepare_comparison_job(
        &session,
        args(json!({
            "options":{"pad_escape":true,"expected_revision":revision,"via_cost":2},
            "trials":[
                {"order":"constrained_first"},
                {"order":"constrained_first","via_cost":10},
                {"order":"shortest_first","via_cost":5},
            ],
            "trace_preferences":[
                {"path":{"from":"R1.1","to":"R2.1"},"max_length_mm":12,"max_layer_changes":0},
                {"path":{"from":"R1.1","to":"R2.1"},"max_length_mm":5}
            ]
        })),
    )
    .unwrap();
    let result =
        routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
            .unwrap()
            .result;
    assert_eq!(result["before"]["unrouted"], 2);
    assert_eq!(result["base_revision"], revision);
    assert_eq!(result["trace_preferences"][0]["max_length_mm"], 12.0);
    let entries = result["candidates"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(result["recommended"], entries[0]["candidate"]);
    for entry in entries {
        assert_eq!(entry["after"]["unrouted"], 0);
        assert_eq!(entry["new_error_count"], 0);
        let preferences = entry["trace_preferences"].as_array().unwrap();
        assert_eq!(preferences[0]["met"], true);
        assert_eq!(preferences[0]["layer_changes"], 0);
        assert_eq!(preferences[1]["met"], false);
        let preview =
            routing::routing_preview(&session, args(json!({"candidate":entry["candidate"]})))
                .unwrap()
                .result;
        assert_eq!(preview["request"]["order"], entry["order"]);
        assert_eq!(
            preview["request"]["via_cost"].as_i64().unwrap() as f64 / 1e6,
            entry["via_cost_mm"].as_f64().unwrap(),
        );
        assert_eq!(preview["request"]["pad_escape"], true);
        assert_eq!(preview["validation"]["before"], result["before"]);
        assert_eq!(preview["stale"], false);
        assert!(!preview["mutations"].as_array().unwrap().is_empty());
    }
    assert_eq!(board_value(&session), before);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history
    );

    // A caller can select an alternative even when it is not recommended.
    let chosen = &entries[1];
    routing::routing_apply(&mut session, args(json!({"candidate":chosen["candidate"]}))).unwrap();
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    let board = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    assert_eq!(board["air_wires"], json!([]));
    assert_eq!(
        board["vias"].as_array().unwrap().len(),
        chosen["vias"].as_u64().unwrap() as usize
    );
    let traces = board["traces"].as_array().unwrap();
    let length: f64 = traces
        .iter()
        .map(|trace| {
            let from = &trace["from"]["position"];
            let to = &trace["to"]["position"];
            let dx = from["x"].as_f64().unwrap() - to["x"].as_f64().unwrap();
            let dy = from["y"].as_f64().unwrap() - to["y"].as_f64().unwrap();
            dx.hypot(dy)
        })
        .sum();
    assert!(length > 0.0);
    assert!(
        (length - chosen["trace_length_mm"].as_f64().unwrap()).abs()
            < traces.len() as f64 * 0.000001
    );
    assert_eq!(
        routing::routing_apply(
            &mut session,
            args(json!({"candidate":result["recommended"]}))
        )
        .unwrap_err()
        .kind,
        ErrorKind::StaleRevision
    );
}

#[test]
fn comparison_publication_is_atomic_when_capacity_changes() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let orders = || args(json!({"orders":["longest_first","shortest_first"]}));
    for params in [
        json!({
            "orders":["longest_first","shortest_first"],
            "trials":[{"order":"longest_first"},{"order":"shortest_first"}],
        }),
        json!({"trials":[{"order":"shortest_first"},{"order":"shortest_first","via_cost":2}]}),
        json!({"trace_preferences":[{"path":{"from":"R1.1","to":"R2.1"}}]}),
    ] {
        assert_eq!(
            routing::prepare_comparison_job(&session, args(params))
                .unwrap_err()
                .kind,
            ErrorKind::InvalidArgument,
        );
    }
    let invalid = routing::prepare_comparison_job(
        &session,
        args(json!({"orders":["shortest_first","shortest_first"]})),
    )
    .unwrap_err();
    assert_eq!(invalid.kind, ErrorKind::InvalidArgument);
    let trials =
        routing::run_comparison_job(routing::prepare_comparison_job(&session, orders()).unwrap())
            .unwrap();
    let mut last = Value::Null;
    for _ in 0..7 {
        last = routing::routing_prepare(&mut session, args(json!({})))
            .unwrap()
            .result["candidate"]
            .clone();
    }
    assert_eq!(
        routing::finish_comparison(&mut session, trials)
            .unwrap_err()
            .kind,
        ErrorKind::Refused
    );
    routing::routing_discard(&mut session, args(json!({"candidate":last}))).unwrap();
    let job = routing::prepare_comparison_job(&session, orders()).unwrap();
    let result =
        routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
            .unwrap();
    assert_eq!(result.result["candidates"].as_array().unwrap().len(), 2);
}

#[test]
fn detached_job_completion_rejects_concurrent_edits_without_publishing_candidate() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let job = routing::prepare_job(&session, args(json!({}))).unwrap();
    edit_author(&mut session);
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().history();
    let candidate = routing::run_job(job).unwrap();
    assert_eq!(
        routing::finish_prepare(&mut session, candidate)
            .unwrap_err()
            .kind,
        ErrorKind::StaleRevision
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().history(),
        history
    );
    // The stale completion did not reserve a storage slot.
    for _ in 0..8 {
        routing::routing_prepare(&mut session, args(json!({}))).unwrap();
    }
}

#[test]
fn detached_job_cannot_be_published_into_reopened_project_with_same_uuid() {
    use foilfern_editor::{NoLibrarySource, OpenProject};
    use std::sync::Arc;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let job = routing::prepare_job(&session, args(json!({}))).unwrap();
    let snapshot = session.project().unwrap().project().snapshot().unwrap();
    let filesystem = Arc::clone(snapshot.directory().file_system());
    let source = Arc::new(NoLibrarySource);
    project::project_close(&mut session, args(json!({"discard_changes": true}))).unwrap();
    session
        .attach_project(OpenProject::new(snapshot, filesystem, false, source).into_shared())
        .unwrap();
    let revision = session.project().unwrap().project().revision();
    let board = board_value(&session);
    let candidate = routing::run_job(job).unwrap();
    assert_eq!(
        routing::finish_prepare(&mut session, candidate)
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(board_value(&session), board);
    assert!(
        session
            .project()
            .unwrap()
            .editor
            .undo_stack()
            .history()
            .is_empty()
    );
}

#[test]
fn already_routed_board_produces_empty_candidate_without_spurious_history() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::autoroute(&mut session, args(json!({"backend": "builtin"}))).unwrap();
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().history();
    let prepared = routing::routing_prepare(&mut session, args(json!({}))).unwrap();
    assert_eq!(prepared.result["mutation_count"], 0);
    assert_eq!(prepared.result["validation"]["after"]["unrouted"], 0);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate": prepared.result["candidate"]})),
    )
    .unwrap();
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().history(),
        history
    );
}

#[test]
fn save_time_change_invalidates_physical_text_context_without_a_model_edit() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let prepared = routing::routing_prepare(&mut session, Default::default()).unwrap();
    assert_eq!(prepared.result["baseline_reused"], false);
    let cached = routing::routing_prepare(&mut session, Default::default()).unwrap();
    assert_eq!(cached.result["baseline_reused"], true);
    assert_eq!(cached.result["validation"], prepared.result["validation"]);
    let id = prepared.result["candidate"].clone();
    let revision = session.project().unwrap().project().revision();
    project::project_save(&mut session, args(json!({}))).unwrap();
    assert_eq!(session.project().unwrap().project().revision(), revision);
    let preview = routing::routing_preview(&session, args(json!({"candidate":id}))).unwrap();
    assert_eq!(preview.result["stale"], true);
    let board = board_value(&session);
    let history = session.project().unwrap().editor.undo_stack().history();
    let error = routing::routing_apply(&mut session, args(json!({"candidate":id}))).unwrap_err();
    assert_eq!(error.kind, ErrorKind::StaleRevision);
    assert_eq!(board_value(&session), board);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().history(),
        history
    );
    let fresh = routing::routing_prepare(&mut session, Default::default()).unwrap();
    assert_eq!(fresh.result["baseline_reused"], false);
}

#[test]
fn diagnostics_report_grid_access_and_local_blockers_without_edits() {
    let temp = tempfile::tempdir().unwrap();
    let session = board_session(temp.path());
    let open = session.project().unwrap();
    let revision = open.project().revision();
    let before = board_value(&session);
    let report = routing::routing_diagnose(
        &session,
        args(json!({
            "net":"A", "grid_pitch":0.1, "trace_width":0.2, "probe_length":2.0,
            "image":{"endpoint":0, "layer":"top"},
        })),
    )
    .unwrap();
    assert_eq!(report.result["endpoint_count"], 2);
    for endpoint in report.result["endpoints"].as_array().unwrap() {
        assert!(endpoint["access_count"].as_u64().unwrap() > 0);
        assert_eq!(endpoint["grid_pitch_mm"], 0.1);
        assert_eq!(endpoint["width_mm"], 0.2);
        let blocker = endpoint["straight_probes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|probe| &probe["blocker"])
            .find(|blocker| blocker["kind"] == "terminal" && blocker["net"] == "B")
            .unwrap_or_else(|| panic!("No adjacent pad blocker: {endpoint:#}"));
        assert_eq!(blocker["object"]["kind"], "pad");
        assert_eq!(blocker["object"]["uuid"], blocker["anchor"]["pad_uuid"]);
        let device: foilfern_core::types::Uuid =
            serde_json::from_value(blocker["object"]["device_uuid"].clone()).unwrap();
        assert!(
            open.project()
                .boards()
                .iter()
                .any(|b| b.device(device.into()).is_some())
        );
    }
    assert_eq!(report.result["image"]["endpoint"], 0);
    assert_eq!(report.result["image"]["layer"], "top_cu");
    assert_eq!(report.images.len(), 1);
    assert!(report.images[0].starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(&report.images[0][16..24], &[0, 0, 2, 128, 0, 0, 2, 128]);
    let escape = routing::routing_diagnose(
        &session,
        args(json!({"net":"A","grid_pitch":0.1,"trace_width":0.2,"pad_escape":true})),
    )
    .unwrap();
    for (with, baseline) in escape.result["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .zip(report.result["endpoints"].as_array().unwrap())
    {
        assert_eq!(with["anchor"], baseline["anchor"]);
        assert!(with["escape_count"].as_u64().unwrap() > 0);
        assert!(
            with["access_count"].as_u64().unwrap() > baseline["access_count"].as_u64().unwrap()
        );
    }
    assert_eq!(open.project().revision(), revision);
    assert_eq!(board_value(&session), before);
}

#[test]
fn diagnostics_suggest_bounded_chain_and_prepare_it_for_review() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let chain = board_edit::trace_add(
        &mut session,
        args(json!({
            "from":"R1.2","to":"R2.2","layer":"top","width":0.2,
            "points":[{"x":7,"y":10.975},{"x":12,"y":10.975}],
        })),
    )
    .unwrap()
    .result;
    let before = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let original = json!({
        "net":"A","layers":["top"],"probe_length":2.0,
        "repair":{
            "region":{"min":{"x":3,"y":7},"max":{"x":17,"y":13}},
            "rip_up_region":{"min":{"x":4,"y":10.5},"max":{"x":16,"y":12}},
            "editable_nets":["B"],
        }
    });
    let diagnose = |request: Value| {
        routing::routing_diagnose(&session, args(request))
            .unwrap()
            .result["repair"]
            .clone()
    };
    let proposed = diagnose(original.clone());
    assert_eq!(proposed["outcome"], "suggested", "{proposed:#}");
    assert_eq!(proposed["proposal_count"], 1);
    let proposal = &proposed["proposals"][0];
    let mut requested = proposal["remove_traces"].as_array().unwrap().clone();
    let mut expected: Vec<_> = chain["traces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|trace| trace["uuid"].clone())
        .collect();
    requested.sort_by_key(Value::to_string);
    expected.sort_by_key(Value::to_string);
    assert_eq!(requested, expected);
    assert_eq!(proposal["retained_anchors"].as_array().unwrap().len(), 2);
    assert_eq!(proposal["neighbor_anchors"][0]["group"], 0);
    assert!(proposal["neighbor_anchors"][0]["from"]["pad"].is_object());
    assert!(proposal["neighbor_anchors"][0]["to"]["pad"].is_object());
    assert_eq!(proposal["region_request"]["expected_revision"], revision);
    let mut protected = original.clone();
    protected["repair"]["editable_nets"] = json!([]);
    assert_eq!(diagnose(protected)["outcome"], "no_eligible_blockers");
    let mut limited = original.clone();
    limited["repair"]["max_objects"] = json!(2);
    assert_eq!(diagnose(limited)["outcome"], "no_eligible_blockers");
    let mut outside = original.clone();
    outside["repair"]["region"]["max"]["x"] = json!(14);
    outside["repair"]["rip_up_region"]["max"]["x"] = json!(14);
    assert_eq!(diagnose(outside)["outcome"], "outside_region");
    let job =
        routing::prepare_regional_job(&session, args(proposal["region_request"].clone())).unwrap();
    let prepared = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(prepared["validation"]["acceptable"], true, "{prepared:#}");
    assert_eq!(
        prepared["validation"]["after"]["unrouted"], 0,
        "{prepared:#}"
    );
    assert_eq!(board_value(&session), before);

    let mut unchanged_goal = proposal["region_request"].clone();
    unchanged_goal["improve_net"] = json!("B");
    let job = routing::prepare_regional_job(&session, args(unchanged_goal)).unwrap();
    let unchanged = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(
        unchanged["validation"]["acceptable"], false,
        "{unchanged:#}"
    );
    assert_eq!(unchanged["validation"]["after"]["unrouted"], 0);

    let base = routing::routing_prepare(&mut session, args(json!({"nets":["B"]})))
        .unwrap()
        .result;
    let follow_up = routing::prepare_copper_job(
        &session,
        args(json!({"base_candidate":base["candidate"],"route":{"nets":["A"],"layers":["top"]}})),
    )
    .unwrap();
    let follow_up = routing::finish_prepare(&mut session, routing::run_job(follow_up).unwrap())
        .unwrap()
        .result;
    assert_eq!(follow_up["route"]["routing"]["routed"], 1);
    assert_eq!(follow_up["validation"]["acceptable"], true);
    assert_eq!(board_value(&session), before);

    let evidence = routing::routing_prepare(
        &mut session,
        args(json!({"nets":["A"],"layers":["top"],"search_evidence":true})),
    )
    .unwrap()
    .result;
    let mut with_evidence = original;
    with_evidence["repair"]["evidence_candidate"] = evidence["candidate"].clone();
    assert!(routing::routing_diagnose(&session, args(with_evidence.clone())).is_ok());
    edit_author(&mut session);
    let error = routing::routing_diagnose(&session, args(with_evidence)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::StaleRevision);
}

#[test]
fn diagnostics_follow_additive_escape_to_its_failed_continuation() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::trace_add(
        &mut session,
        args(json!({
            "from":{"x":10,"y":-2},"to":{"x":10,"y":22},"layer":"bottom",
            "net":"B","width":0.2,
        })),
    )
    .unwrap();
    let before = board_value(&session);
    let index = session.project().unwrap().editor.undo_stack().index();
    let staged = routing::prepare_copper_job(
        &session,
        args(json!({
            "vias":[
                {"label":"escape","net":"A","position":{"x":6,"y":9.025}},
                {"label":"arrival","net":"A","position":{"x":14,"y":9.025}}
            ],
            "traces":[
                {"from":"R1.1","to":{"via":"escape"},"layer":"top","width":0.2},
                {"from":"R2.1","to":{"via":"arrival"},"layer":"top","width":0.2}
            ],
            "route":{"nets":["A"],"layers":["bottom"],"search_evidence":true}
        })),
    )
    .unwrap();
    let result = routing::finish_prepare(&mut session, routing::run_job(staged).unwrap())
        .unwrap()
        .result;
    assert_eq!(
        result["route"]["routing"]["failed_requests"][0]["reason"],
        "no_path"
    );
    let request = json!({
        "net":"A","layers":["bottom"],
        "repair":{
            "region":{"min":{"x":0,"y":-3},"max":{"x":23,"y":23}},
            "rip_up_region":{"min":{"x":9,"y":-3},"max":{"x":11,"y":23}},
            "editable_nets":["B"],
            "evidence_candidate":result["candidate"]
        }
    });
    let response = routing::routing_diagnose(&session, args(request.clone()))
        .unwrap()
        .result;
    let repair = &response["repair"];
    let failed = &repair["continuation_failures"][0];
    assert!(failed["anchors"][0]["via"].is_string(), "{response:#}");
    assert!(failed["anchors"][1]["via"].is_string(), "{response:#}");
    assert_eq!(failed["reason"], "no_path");
    assert_eq!(repair["proposal_count"], 1);
    assert!(!repair["search_blockers"].as_array().unwrap().is_empty());
    assert_eq!(board_value(&session), before);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        index
    );
    edit_author(&mut session);
    let error = routing::routing_diagnose(&session, args(request)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::StaleRevision);
}

#[test]
fn trace_preferences_resolve_layer_aliases_and_keep_the_original_bounds() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    for bad in [
        json!({"layer_cost_percent":{"top":99}}),
        json!({"layer_cost_percent":{"top":200,"front":200}}),
        json!({"layer_cost_percent":{"silkscreen":200}}),
        json!({"bend_cost":-0.25}),
        json!({"layers":["top"],"layer_cost_percent":{"bottom":200}}),
        json!({"layer_cost_percent":{"inner1":200}}),
    ] {
        assert!(
            routing::routing_prepare(&mut session, args(bad.clone())).is_err(),
            "{bad}"
        );
    }
    let request = json!({
        "nets":["A"],"layers":["top","bottom"],"layer_cost_percent":{"back":200},
        "bend_cost":0.15,"order":"shortest_first"
    });
    let out = routing::routing_prepare(&mut session, args(request))
        .unwrap()
        .result;
    assert_eq!(out["request"]["layer_cost_percent"], json!({"bot_cu":200}));
    assert_eq!(out["request"]["bend_cost"], 150000);
    assert_eq!(out["request"]["order"], "shortest_first");
    assert_eq!(out["validation"]["acceptable"], true);
    assert_eq!(board_value(&session), before);
}

#[test]
fn prepare_reports_dimensions_raised_to_rule_minimums() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::design_rules_set(
        &mut session,
        args(json!({"default_via_drill":0.3, "min_annular_ring":0.2})),
    )
    .unwrap();
    let rules = foilfern_mcp::tools::design_rules::get(&session, args(json!({})))
        .unwrap()
        .result;
    assert_eq!(rules["default_via"]["drill"], 0.3);
    assert_eq!(rules["default_via"]["min_diameter"], 0.7);
    assert!(rules["default_via"]["diameter"].as_f64().unwrap() >= 0.7);

    let out = routing::routing_prepare(
        &mut session,
        args(json!({"trace_width":0.15, "via_drill":0.3, "via_size":0.6})),
    )
    .unwrap();
    let adjustments = &out.result["routing"]["rule_adjustments"];
    assert_eq!(
        adjustments,
        &json!([
            {"field":"trace_width","requested":true,"base_nm":150000,"effective_nm":200000,
             "rule":"min_copper_width","rule_nm":200000},
            {"field":"via_size","requested":true,"base_nm":600000,"effective_nm":700000,
             "rule":"min_pth_annular_ring","rule_nm":200000}
        ])
    );
    assert!(
        out.warnings
            .iter()
            .any(|w| w.contains("via_size 0.6 mm was raised to 0.7 mm")
                && w.contains("min_annular_ring 0.2 mm")),
        "{:?}",
        out.warnings
    );

    let fitting = routing::routing_prepare(
        &mut session,
        args(json!({"trace_width":0.25, "via_drill":0.3, "via_size":0.8})),
    )
    .unwrap();
    assert!(fitting.result["routing"].get("rule_adjustments").is_none());
    assert!(!fitting.warnings.iter().any(|w| w.contains("was raised")));
}

#[test]
fn diagnostics_report_rule_precedence_and_effective_dimensions() {
    use foilfern_core::types::{Length, UnsignedLength};

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::design_rules_set(
        &mut session,
        args(json!({
            "default_trace_width":0.42, "min_copper_width":0.2, "min_copper_clearance":0.21,
            "default_via_drill":0.3, "min_drill_diameter":0.35, "min_annular_ring":0.23
        })),
    )
    .unwrap();
    schematic_edit::net_class_set(
        &mut session,
        args(json!({
            "net_class":"Signal", "nets":["A"], "default_trace_width":0.15, "default_via_drill":0.7
        })),
    )
    .unwrap();
    schematic_edit::net_class_set(
        &mut session,
        args(json!({"net_class":"Power", "nets":["B"]})),
    )
    .unwrap();
    let circuit = session.project().unwrap().project().circuit();
    let mut signal = circuit.net_class_by_name("Signal").unwrap().1.clone();
    let mut power = circuit.net_class_by_name("Power").unwrap().1.clone();
    let signal_id = signal.uuid();
    let power_id = power.uuid();
    let unsigned = |nm| UnsignedLength::new(Length::new(nm)).unwrap();
    signal.set_min_copper_width(unsigned(350_000));
    signal.set_min_via_drill_diameter(unsigned(450_000));
    power.set_min_copper_copper_clearance(unsigned(330_000));
    session
        .project_mut()
        .unwrap()
        .editor
        .apply_mutations(
            "Set net class limits",
            vec![
                Mutation::UpdateNetClass(signal),
                Mutation::UpdateNetClass(power),
            ],
        )
        .unwrap();

    let diagnose = |args| routing::routing_diagnose(&session, args).unwrap().result;
    let automatic = diagnose(args(json!({"net":"A"})));
    let rule = &automatic["rules"];
    assert_eq!(
        rule["trace_width"]["base"]["source"],
        json!({
            "kind":"net_class","uuid":signal_id,"field":"default_trace_width"
        })
    );
    assert_eq!(rule["trace_width"]["base"]["mm"], 0.15);
    assert_eq!(rule["trace_width"]["effective_mm"], 0.35);
    assert_eq!(
        rule["trace_width"]["minimum"]["source"],
        json!({"kind":"net_class","uuid":signal_id,"field":"min_copper_width"})
    );
    assert_eq!(rule["trace_width"]["clamped"], true);
    assert_eq!(
        automatic["endpoints"][0]["width_mm"],
        rule["trace_width"]["effective_mm"]
    );
    assert_eq!(rule["net_class_drc"]["min_copper_width_mm"], 0.35);
    assert_eq!(rule["net_class_drc"]["min_via_drill_diameter_mm"], 0.45);
    assert_eq!(rule["via_drill"]["base"]["source"]["kind"], "board_design");
    assert_eq!(rule["via_drill"]["effective_mm"], 0.35);
    assert_eq!(
        rule["via_diameter"]["base"]["source"]["field"],
        "via_annular_ring"
    );
    assert_eq!(rule["via_diameter"]["effective_mm"], 0.81);
    assert_eq!(rule["via_storage"]["inherited_drill"]["mm"], 0.7);
    assert_eq!(rule["via_storage"]["explicit"], true);
    assert_eq!(rule["board_copper_minimum"]["mm"], 0.21);
    assert_eq!(
        rule["copper_clearance"]["base"]["source"]["kind"],
        "board_drc"
    );
    assert_eq!(rule["copper_clearance"]["margin_mm"], 0.01);
    assert_eq!(rule["copper_clearance"]["effective_mm"], 0.22);
    assert_eq!(
        rule["largest_class_copper_minimum"]["source"]["uuid"],
        json!(power_id)
    );
    assert_eq!(rule["grid_pitch"]["source"]["kind"], "builtin_auto");
    assert_eq!(
        rule["grid_pitch"]["effective_mm"],
        automatic["endpoints"][0]["grid_pitch_mm"]
    );
    assert_eq!(
        diagnose(args(json!({"net":"B"})))["rules"]["trace_width"]["effective_mm"],
        0.42
    );
    assert_eq!(
        diagnose(args(json!({"net":"B"})))["rules"]["copper_clearance"]["effective_mm"],
        0.34
    );

    let requested = diagnose(args(json!({
        "net":"A","trace_width":0.32,"via_drill":0.2,"via_size":0.5,"grid_pitch":0.15,"layers":["top"],
        "via_cost":4.5, "bend_cost":0.25, "layer_cost_percent":{"front":185}
    })));
    let rule = &requested["rules"];
    for (key, effective) in [
        ("trace_width", 0.35),
        ("via_drill", 0.35),
        ("via_diameter", 0.81),
        ("grid_pitch", 0.15),
    ] {
        assert_eq!(rule[key]["effective_mm"], effective);
    }
    assert_eq!(rule["trace_width"]["base"]["source"]["kind"], "request");
    assert_eq!(rule["via_drill"]["base"]["mm"], 0.2);
    assert_eq!(rule["via_diameter"]["base"]["mm"], 0.5);
    assert_eq!(rule["trace_layers"]["effective"], json!(["top_cu"]));
    assert_eq!(rule["layer_cost_percent"], json!({"top_cu":185}));
    assert_eq!(
        rule["bend_cost"],
        json!({"mm":0.25,"source":{"kind":"request","field":"bend_cost"}})
    );
    assert_eq!(
        rule["via_cost"],
        json!({"mm":4.5,"source":{"kind":"request","field":"via_cost"}})
    );
    let invalid = routing::routing_diagnose(&session, args(json!({"net":"A","via_cost":-1})));
    assert_eq!(invalid.unwrap_err().kind, ErrorKind::InvalidArgument);

    let candidate = routing::routing_prepare(
        &mut session,
        args(json!({"nets":["A"],"layers":["top"],"trace_width":0.22})),
    )
    .unwrap()
    .result;
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate:#}");
    assert_eq!(candidate["validation"]["after"]["unrouted"], 1);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":candidate["candidate"]})),
    )
    .unwrap();
    let board = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let traces = board["traces"].as_array().unwrap();
    assert!(!traces.is_empty());
    assert!(traces.iter().all(|trace| trace["width"] == 0.35));
}

#[test]
fn candidate_preserves_failed_request_and_unchanged_air_wire() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let prepared = routing::routing_prepare(
        &mut session,
        args(json!({"nets": ["A"], "layers": ["bottom"]})),
    )
    .unwrap();
    assert_eq!(prepared.result["mutation_count"], 0);
    let report = &prepared.result["routing"];
    let failed = report["failed_requests"].as_array().unwrap();
    assert_eq!(report["unrouted"], 1);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["net_name"], "A");
    assert_eq!(failed[0]["reason"], "no_access");
    assert!(failed[0].get("soft_reason").is_none());
    assert_eq!(report["remaining_air_wires"], report["failed_requests"]);
}

#[test]
fn reviewed_edit_preserves_anchors_and_rejects_new_clearance_errors() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let board = board_get(&session, Default::default()).unwrap().result;
    let pad = |net: &str| {
        board["devices"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|device| device["pads"].as_array().unwrap())
            .find(|pad| pad["net"] == net)
            .unwrap()["position"]
            .clone()
    };
    let y = pad("A")["y"].as_f64().unwrap();
    let via = board_edit::via_add(
        &mut session,
        args(json!({
            "position":{"x":10.0,"y":y}, "net":"A", "drill":0.3,"size":0.6
        })),
    )
    .unwrap()
    .result["uuid"]
        .clone();
    board_edit::trace_add(
        &mut session,
        args(json!({
            "from":"R1.1","to":via,"points":[{"x":8.0,"y":y}],"width":0.2
        })),
    )
    .unwrap();
    board_edit::trace_add(
        &mut session,
        args(json!({
            "from":via,"to":"R2.1","width":0.2
        })),
    )
    .unwrap();
    let before = board_get(&session, Default::default()).unwrap().result;
    let junction = before["traces"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|trace| [&trace["from"], &trace["to"]])
        .find_map(|anchor| anchor["junction"].as_str())
        .unwrap();
    let prepare = |session: &mut Session, request| {
        let job = routing::prepare_edit_job(session, args(request)).unwrap();
        routing::finish_prepare(session, routing::run_job(job).unwrap())
            .unwrap()
            .result
    };
    let baseline_revision = session.project().unwrap().project().revision();
    let bad = prepare(
        &mut session,
        json!({
            "moves":[{"kind":"via","uuid":via,"position":pad("B")}]
        }),
    );
    assert_eq!(bad["validation"]["acceptable"], false, "{bad:#}");
    assert!(
        bad["validation"]["new_copper_error_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    let error = routing::routing_apply(
        &mut session,
        args(json!({
            "candidate":bad["candidate"]
        })),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Refused);
    assert_eq!(
        session.project().unwrap().project().revision(),
        baseline_revision
    );
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );

    let planned = prepare(
        &mut session,
        json!({
            "vias":[{"uuid":via,"drill":0.3,"size":0.7}],
            "moves":[
                {"kind":"via","uuid":via,"position":{"x":10.25,"y":y}},
                {"kind":"junction","uuid":junction,"position":{"x":8.25,"y":y}}
            ]
        }),
    );
    assert_eq!(planned["validation"]["acceptable"], true, "{planned:#}");
    let preview = routing::routing_preview(
        &session,
        args(json!({
            "candidate":planned["candidate"]
        })),
    )
    .unwrap()
    .result;
    assert_eq!(preview["mutation_count"], 1);
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
    let history = session.project().unwrap().editor.undo_stack().index();
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":planned["candidate"]})),
    )
    .unwrap();
    let after = board_get(&session, Default::default()).unwrap().result;
    assert_eq!(after["vias"][0]["uuid"], via);
    assert_eq!(after["vias"][0]["size"], 0.7);
    assert_eq!(after["vias"][0]["position"]["x"], 10.25);
    assert_eq!(after["air_wires"], before["air_wires"]);
    for (a, b) in after["traces"]
        .as_array()
        .unwrap()
        .iter()
        .zip(before["traces"].as_array().unwrap())
    {
        assert_eq!(a["uuid"], b["uuid"]);
    }
    let mut ends = after["traces"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|trace| [&trace["from"], &trace["to"]]);
    assert!(ends.any(|end| end["junction"] == junction && end["position"]["x"] == 8.25));
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        after
    );
}

#[test]
fn reviewed_replacement_preserves_connections_and_rejects_branches_and_drc_errors() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let layout = |session: &Session| board_get(session, Default::default()).unwrap().result;
    let board = layout(&session);
    let pads = board["devices"][0]["pads"].as_array().unwrap();
    let y = |net| {
        pads.iter().find(|pad| pad["net"] == net).unwrap()["position"]["y"]
            .as_f64()
            .unwrap()
    };
    let (y_a, y_b) = (y("A"), y("B"));
    let away = (y_a - y_b).signum();
    let add_trace = |session: &mut Session, request| {
        board_edit::trace_add(session, args(request))
            .unwrap()
            .result
    };
    let old = add_trace(
        &mut session,
        json!({
            "from":"R1.1","to":"R2.1","width":0.2,"points":[{"x":10,"y":y_a}]
        }),
    );
    add_trace(&mut session, json!({"from":"R1.2","to":"R2.2","width":0.2}));
    let traces: Vec<_> = old["traces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["uuid"].clone())
        .collect();
    let before = layout(&session);
    let junction = before["traces"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|trace| [&trace["from"], &trace["to"]])
        .find_map(|end| end.get("junction"))
        .unwrap();
    let request = |points| json!({"replacements":[{"traces":traces,"points":points}]});
    let prepare = |session: &mut Session, points| {
        let job = routing::prepare_edit_job(session, args(request(points)))?;
        let candidate = routing::run_job(job)?;
        routing::finish_prepare(session, candidate).map(|out| out.result)
    };
    let waypoints = json!([{"x":8,"y":y_a+away},{"x":12,"y":y_a+away}]);
    add_trace(
        &mut session,
        json!({
            "from":junction,"to":{"x":10,"y":y_a+away},"width":0.2
        }),
    );
    let branched = layout(&session);
    let error = prepare(&mut session, waypoints.clone()).unwrap_err();
    assert!(error.message.contains("branch"), "{error}");
    assert_eq!(layout(&session), branched);
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(layout(&session), before);
    let history = session.project().unwrap().editor.undo_stack().index();
    let revision = session.project().unwrap().project().revision();

    let collision = prepare(&mut session, json!([{"x":10,"y":y_b}])).unwrap();
    assert_eq!(
        collision["validation"]["acceptable"], false,
        "{collision:#}"
    );
    assert!(
        collision["validation"]["new_copper_error_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(
        routing::routing_apply(
            &mut session,
            args(json!({
                "candidate":collision["candidate"]
            }))
        )
        .unwrap_err()
        .kind,
        ErrorKind::Refused
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(layout(&session), before);

    let prepared = prepare(&mut session, waypoints).unwrap();
    assert_eq!(prepared["validation"]["acceptable"], true, "{prepared:#}");
    assert_eq!(prepared["validation"]["after"]["unrouted"], 0);
    let candidate = prepared["candidate"].clone();
    let preview = routing::routing_preview(&session, args(json!({"candidate":candidate})))
        .unwrap()
        .result;
    assert_eq!(preview["mutation_count"], 2);
    let patch: Vec<Mutation> = serde_json::from_value(preview["mutations"].clone()).unwrap();
    let [
        Mutation::Board(foilfern_core::project::BoardMutation::AddNetSegmentElements {
            elements,
            ..
        }),
        ..,
    ] = patch.as_slice()
    else {
        panic!("Preview must contain the replacement geometry");
    };
    let new_ids: Vec<_> = elements
        .traces
        .iter()
        .map(|trace| json!(trace.uuid()))
        .collect();
    assert_eq!(layout(&session), before);
    routing::routing_apply(&mut session, args(json!({"candidate":candidate}))).unwrap();
    let after = layout(&session);
    assert_eq!(after["air_wires"], json!([]));
    for trace in after["traces"].as_array().unwrap() {
        assert!(!traces.contains(&trace["uuid"]));
        if trace["net"] == "A" {
            assert!(new_ids.contains(&trace["uuid"]));
            assert_eq!(trace["segment"], old["segment"]);
            assert_eq!(trace["width"], 0.2);
            assert_eq!(trace["layer"], old["layer"]);
        } else {
            assert!(before["traces"].as_array().unwrap().contains(trace));
        }
    }
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(layout(&session), before);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    assert_eq!(layout(&session), after);
}

#[test]
fn edit_and_route_freezes_both_patches_and_applies_them_together() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let trace = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1","to":"R2.1","width":0.2})),
    )
    .unwrap()
    .result["traces"][0]
        .clone();
    let before = board_get(&session, Default::default()).unwrap().result;
    let y_a = trace["from"]["y"].as_f64().unwrap();
    let y_b = before["air_wires"][0]["from"]["position"]["y"]
        .as_f64()
        .unwrap();
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().index();
    let job = routing::prepare_edit_job(
        &session,
        args(json!({
            "expected_revision":revision,
            "replacements":[{"traces":[trace["uuid"]],"points":[{"x":10,"y":y_a+(y_a-y_b).signum()}]}],
            "route":{"nets":["B"],"layers":["top"],"trace_width":0.2}
        })),
    ).unwrap();
    let prepared = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(prepared["validation"]["acceptable"], true, "{prepared:#}");
    assert_eq!(prepared["validation"]["before"]["unrouted"], 1);
    assert_eq!(prepared["validation"]["after"]["unrouted"], 0);
    assert_eq!(prepared["route"]["routing"]["routed"], 1);
    let candidate = prepared["candidate"].clone();
    let preview = routing::routing_preview(&session, args(json!({"candidate":candidate})))
        .unwrap()
        .result;
    assert!(preview["mutation_count"].as_u64().unwrap() > 2);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );

    let applied =
        routing::routing_apply(&mut session, args(json!({"candidate":candidate}))).unwrap();
    assert_eq!(applied.result["validation"]["after"]["unrouted"], 0);
    let after = board_get(&session, Default::default()).unwrap().result;
    let traces = after["traces"].as_array().unwrap();
    assert!(traces.iter().any(|t| t["net"] == "B"));
    assert_eq!(traces.iter().filter(|t| t["net"] == "A").count(), 2);
    assert!(traces.iter().all(|t| t["uuid"] != trace["uuid"]));
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(
        board_get(&session, Default::default()).unwrap().result,
        before
    );
}

#[test]
fn regional_reroute_replaces_only_authorized_copper_and_preserves_connectivity() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let layout = |session: &Session| board_get(session, Default::default()).unwrap().result;
    let board = layout(&session);
    let y = board["devices"][0]["pads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pad| pad["net"] == "A")
        .unwrap()["position"]["y"]
        .as_f64()
        .unwrap();
    let added = board_edit::trace_add(
        &mut session,
        args(json!({
            "from":"R1.1","to":"R2.1","width":0.2,"points":[{"x":8,"y":y},{"x":12,"y":y}]
        })),
    )
    .unwrap()
    .result;
    board_edit::trace_add(
        &mut session,
        args(json!({
            "from":"R1.2","to":"R2.2","width":0.2
        })),
    )
    .unwrap();
    let selected = &added["traces"][1]["uuid"];
    let before = layout(&session);
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().index();
    let request = |min_x, targets| {
        json!({
            "region":{"min":{"x":min_x,"y":y-0.6},"max":{"x":13,"y":y+0.6}},
            "route":{"nets":targets,"layers":["top"],"trace_width":0.2},
            "rip_up":[selected],
            "expected_revision":revision,
        })
    };
    for (min_x, targets, reason) in [(8.0, ["A"], "outside"), (7.0, ["B"], "target net")] {
        let job = routing::prepare_regional_job(&session, args(request(min_x, targets))).unwrap();
        let error = routing::run_job(job).unwrap_err();
        assert!(error.message.contains(reason), "{error}");
    }
    let mut narrow = request(7.0, ["A"]);
    narrow["rip_up_region"] = json!({"min":{"x":8,"y":y-0.3},"max":{"x":12,"y":y+0.3}});
    let job = routing::prepare_regional_job(&session, args(narrow)).unwrap();
    let error = routing::run_job(job).unwrap_err();
    assert!(
        error.message.contains("outside the rip-up region"),
        "{error}"
    );
    let mut separated = request(7.0, ["A"]);
    separated["rip_up_region"] = json!({"min":{"x":7.8,"y":y-0.3},"max":{"x":12.2,"y":y+0.3}});
    let job = routing::prepare_regional_job(&session, args(separated)).unwrap();
    let prepared = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(prepared["validation"]["acceptable"], true, "{prepared:#}");
    assert_eq!(prepared["validation"]["after"]["unrouted"], 0);
    let candidate = prepared["candidate"].clone();
    let preview = routing::routing_preview(&session, args(json!({"candidate":candidate})))
        .unwrap()
        .result;
    assert!(preview["mutation_count"].as_u64().unwrap() > 1);
    assert_eq!(layout(&session), before);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    routing::routing_apply(&mut session, args(json!({"candidate":candidate}))).unwrap();
    let after = layout(&session);
    let traces = after["traces"].as_array().unwrap();
    assert_eq!(after["air_wires"], json!([]));
    assert!(traces.iter().all(|trace| trace["uuid"] != *selected));
    for trace in before["traces"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["uuid"] != *selected)
    {
        let next = traces.iter().find(|t| t["uuid"] == trace["uuid"]).unwrap();
        for key in ["from", "to", "width", "layer", "net"] {
            assert_eq!(trace[key], next[key]);
        }
    }
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(layout(&session), before);
}

#[test]
fn regional_routing_identifies_connections_outside_the_search_area() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let revision = session.project().unwrap().project().revision();
    let job = routing::prepare_regional_job(
        &session,
        args(json!({
            "region":{"min":{"x":4,"y":4},"max":{"x":7,"y":7}},
            "route":{"nets":["A"]}
        })),
    )
    .unwrap();
    let prepared = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    let routing = &prepared["routing"];
    assert_eq!(routing["air_wires"], 0);
    assert_eq!(routing["routed"], 0);
    assert_eq!(routing["failed_requests"], json!([]));
    assert_eq!(routing["skipped_outside_region"][0]["net_name"], "A");
    assert_eq!(
        routing["remaining_air_wires"][0]["reason"],
        "outside_region"
    );
    assert_eq!(
        routing["skipped_outside_region"],
        routing["remaining_air_wires"]
    );
    assert_eq!(prepared["mutation_count"], 0);
    assert_eq!(session.project().unwrap().project().revision(), revision);
}

#[test]
fn reviewed_edit_rejects_losing_a_plane_connection() {
    use foilfern_mcp::tools::layout::board_get;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let board = board_get(&session, Default::default()).unwrap().result;
    let y = board["devices"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|device| device["pads"].as_array().unwrap())
        .find(|pad| pad["net"] == "A")
        .unwrap()["position"]["y"]
        .as_f64()
        .unwrap();
    let mut vias = Vec::new();
    for (pad, x) in [("R1.1", 7.0), ("R2.1", 13.0)] {
        let via = board_edit::via_add(
            &mut session,
            args(json!({
                "position":{"x":x,"y":y},"net":"A","drill":0.3,"size":0.6
            })),
        )
        .unwrap()
        .result["uuid"]
            .clone();
        board_edit::trace_add(
            &mut session,
            args(json!({
                "from":pad,"to":via,"layer":"top","width":0.2
            })),
        )
        .unwrap();
        vias.push(via);
    }
    board_edit::plane_add(
        &mut session,
        args(json!({
            "net":"A","layer":"bottom","connect_style":"solid","outline":[
                {"x":6.0,"y":y-1.0},{"x":14.0,"y":y-1.0},
                {"x":14.0,"y":y+1.0},{"x":6.0,"y":y+1.0}
            ]
        })),
    )
    .unwrap();
    let baseline = routing::routing_prepare(&mut session, args(json!({"nets":["A"]}))).unwrap();
    assert_eq!(baseline.result["baseline_reused"], false);
    let job = routing::prepare_edit_job(
        &session,
        args(json!({
            "moves":[{"kind":"via","uuid":vias[0],"position":{"x":5.5,"y":y}}]
        })),
    )
    .unwrap();
    let prepared = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(prepared["baseline_reused"], true);
    let validation = &prepared["validation"];
    assert_eq!(validation["before"]["unrouted"], 1, "{prepared:#}");
    assert_eq!(validation["after"]["unrouted"], 2, "{prepared:#}");
    assert_eq!(validation["new_copper_error_count"], 0, "{prepared:#}");
    assert_eq!(
        validation["unrouted_regressions"].as_array().unwrap().len(),
        1
    );
    assert_eq!(validation["acceptable"], false);
    let before = board_value(&session);
    let error = routing::routing_apply(
        &mut session,
        args(json!({
            "candidate":prepared["candidate"]
        })),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Refused);
    assert_eq!(board_value(&session), before);
}

#[test]
fn trace_path_measurement_distinguishes_instances_and_selects_shortest_branch() {
    use foilfern_mcp::tools::{layout, trace_path};
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let board = layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let pads: Vec<_> = board["devices"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["designator"] == "R1" || d["designator"] == "R2")
        .map(|d| {
            d["pads"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == "1")
                .unwrap()
        })
        .collect();
    assert_eq!(
        pads[0]["uuid"], pads[1]["uuid"],
        "shared package pad UUID must not merge device instances"
    );
    board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1", "to":"R2.1", "width":0.2,
        "points":[{"x":5,"y":7},{"x":15,"y":7}]})),
    )
    .unwrap();
    let query = || args(json!({"from":"R1.1", "to":"R2.1"}));
    let measured = trace_path::trace_path_measure(&session, query())
        .unwrap()
        .result;
    assert_eq!(measured["status"], "measured");
    assert!(
        (measured["length_mm"].as_f64().unwrap() - 14.05).abs() < 1e-9,
        "{measured}"
    );
    assert_eq!(measured["direct_mm"], 10.0);
    assert_eq!(measured["via_count"], 0);
    assert_eq!(measured["layers"], json!(["top_cu"]));
    let from = measured["from"].clone();
    let to = measured["to"].clone();
    let identities = args(
        json!({"from":{"component":from["component"], "pad":from["pad"]},
        "to":{"component":to["component"], "pad":to["pad"]}}),
    );
    assert_eq!(
        trace_path::trace_path_measure(&session, identities)
            .unwrap()
            .result,
        measured
    );
    board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1", "to":"R2.1", "width":0.2})),
    )
    .unwrap();
    let revision = session.project().unwrap().project().revision();
    let before = board_value(&session);
    let measured = trace_path::trace_path_measure(&session, query())
        .unwrap()
        .result;
    assert_eq!(measured["length_mm"], 10.0);
    assert_eq!(measured["traces"].as_array().unwrap().len(), 1);
    assert_eq!(measured["base_revision"], revision);
    assert_eq!(board_value(&session), before);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    let stale = trace_path::trace_path_measure(
        &session,
        args(json!({"from":"R1.1", "to":"R2.1", "expected_revision":revision-1})),
    )
    .unwrap_err();
    assert_eq!(stale.kind, ErrorKind::StaleRevision);
}

#[test]
fn trace_path_measurement_reports_plane_length_as_unmeasured_and_rejects_bad_endpoints() {
    use foilfern_mcp::tools::trace_path;
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::plane_add(&mut session, args(json!({"net":"A", "layer":"top"}))).unwrap();
    let measured =
        trace_path::trace_path_measure(&session, args(json!({"from":"R1.1", "to":"R2.1"})))
            .unwrap()
            .result;
    assert_eq!(measured["status"], "not_measured");
    assert!(measured["length_mm"].is_null());
    assert_eq!(measured["same_net_plane_present"], true);
    assert_eq!(measured["plane_copper_measured"], false);
    assert!(
        measured["reason"]
            .as_str()
            .unwrap()
            .contains("not a connectivity verdict")
    );
    let different =
        trace_path::trace_path_measure(&session, args(json!({"from":"R1.1", "to":"R2.2"})))
            .unwrap_err();
    assert_eq!(different.kind, ErrorKind::InvalidArgument);
    let missing =
        trace_path::trace_path_measure(&session, args(json!({"from":"R1.99", "to":"R2.1"})))
            .unwrap_err();
    assert_eq!(missing.kind, ErrorKind::NotFound);
    let same = trace_path::trace_path_measure(&session, args(json!({"from":"R1.1", "to":"R1.1"})))
        .unwrap()
        .result;
    assert_eq!(same["status"], "measured");
    assert_eq!(same["length_mm"], 0.0);
}

#[test]
fn trace_path_measurement_counts_real_vias_and_both_layers() {
    use foilfern_mcp::tools::trace_path;
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let mut vias = Vec::new();
    for x in [7, 13] {
        vias.push(
            board_edit::via_add(
                &mut session,
                args(json!({"net":"A", "position":{"x":x,"y":9.025},
            "drill":0.3,"size":0.6})),
            )
            .unwrap()
            .result["uuid"]
                .clone(),
        );
    }
    for (from, to, layer) in [
        (json!("R1.1"), vias[0].clone(), "top"),
        (vias[0].clone(), vias[1].clone(), "bottom"),
        (vias[1].clone(), json!("R2.1"), "top"),
    ] {
        board_edit::trace_add(
            &mut session,
            args(json!({"from":from,"to":to,"layer":layer,"width":0.2})),
        )
        .unwrap();
    }
    let measured =
        trace_path::trace_path_measure(&session, args(json!({"from":"R1.1", "to":"R2.1"})))
            .unwrap()
            .result;
    assert_eq!(measured["length_mm"], 10.0);
    assert_eq!(measured["via_count"], 2);
    assert_eq!(measured["layer_changes"], 2);
    assert_eq!(measured["layers"], json!(["bot_cu", "top_cu"]));
    let ids: std::collections::BTreeSet<_> = measured["vias"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["uuid"].as_str().unwrap())
        .collect();
    assert!(vias.iter().all(|v| ids.contains(v.as_str().unwrap())));
    assert_eq!(measured["via_barrel_length_measured"], false);

    let query = || {
        args(json!({
            "from":"R1.1", "to":"R2.1", "suggest_via_reduction":true,
        }))
    };
    let before = board_value(&session);
    let suggestions = trace_path::trace_path_measure(&session, query())
        .unwrap()
        .result;
    let [proposal] = suggestions["via_reduction"].as_array().unwrap().as_slice() else {
        panic!("Expected one branch-free excursion: {suggestions}");
    };
    let request = &proposal["region_request"];
    assert_eq!(request["route"]["layers"], json!(["top_cu"]));
    assert_eq!(request["rip_up"].as_array().unwrap().len(), 5);
    let job = routing::prepare_regional_job(&session, args(request.clone())).unwrap();
    let candidate = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(candidate["validation"]["acceptable"], true, "{candidate}");
    assert_eq!(candidate["routing"]["vias"], 0);
    assert_eq!(board_value(&session), before);
    board_edit::trace_add(
        &mut session,
        args(json!({
            "from":vias[0], "to":{"x":7,"y":7}, "layer":"bottom", "width":0.2,
        })),
    )
    .unwrap();
    let branched = trace_path::trace_path_measure(&session, query())
        .unwrap()
        .result;
    assert_eq!(branched["via_count"], 2);
    assert_eq!(branched["via_reduction"], json!([]));
}

fn narrow_passage(dir: &Path) -> Session {
    use foilfern_core::geometry::ZoneRules;
    use foilfern_core::types::{Layer, Point};
    use foilfern_editor::commands::{AddZone, closed_path};
    let mut session = board_session(dir);
    schematic_edit::component_add(
        &mut session,
        args(json!({"part":"R-0805","designator":"R3","value":"1k"})),
    )
    .unwrap();
    board_edit::device_place(
        &mut session,
        args(json!({"component":"R3","position":{"x":10.975,"y":9.025},"rotation":0})),
    )
    .unwrap();
    // Two copper exclusions leave a narrow channel across R3's first
    // pad. The stationary pose passes DRC but neither side fits a track.
    for (lo, hi) in [(0, 8_000_000), (10_050_000, 20_000_000)] {
        session
            .project_mut()
            .unwrap()
            .editor
            .execute(AddZone {
                board: None,
                layers: [Layer::TOP_COPPER].into_iter().collect(),
                rules: ZoneRules::NO_COPPER,
                outline: closed_path(&[
                    Point::from_nm(9_800_000, lo),
                    Point::from_nm(10_200_000, lo),
                    Point::from_nm(10_200_000, hi),
                    Point::from_nm(9_800_000, hi),
                ]),
            })
            .unwrap();
    }
    session
}

#[test]
fn placement_feedback_opens_a_channel_and_refines_the_verified_shift() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = narrow_passage(temp.path());
    let before = board_value(&session);
    let unchanged=routing::routing_prepare(&mut session,args(json!({"nets":["A"],"layers":["top"],"trace_width":0.2,"grid_pitch":0.05,"search_evidence":true}))).unwrap().result;
    let routing = &unchanged["routing"];
    assert_eq!(routing["unrouted"], 1, "{routing}");
    let lead = &routing["placement_hints"][0];
    assert_eq!(lead["name"], "R3", "{routing}");
    assert_eq!(lead["role"], "blocker");
    assert!(lead["clearance_shift_nm"].is_object());
    let request = json!({
        "targets":[{"component":"R3","max_shift_mm":0.33}],
        "copper":{"route":{"nets":["A"],"layers":["top"],"trace_width":0.2,"grid_pitch":0.05}},
        "max_candidates":1
    });
    let job = routing::prepare_placement(&session, args(request)).unwrap();
    let result = routing::finish_placement(&mut session, routing::run_placement(job).unwrap())
        .unwrap()
        .result;
    let trials = result["trials"].as_array().unwrap();
    assert_eq!(trials[0]["movement"]["total_shift_mm"], 0.);
    assert_eq!(trials[0]["movement"]["stationary_unrouted"], 1);
    assert!(trials.len() <= 16);
    assert!(result["recommended"].is_string(), "{result}");
    let kept = trials
        .iter()
        .find(|t| t["candidate"] == result["recommended"])
        .unwrap();
    let movement = &kept["movement"];
    let distance = movement["total_shift_mm"].as_f64().unwrap();
    assert!(distance > 0. && distance < 0.33, "{movement}");
    assert_eq!(movement["refinement"], true);
    assert_eq!(movement["selected_unrouted"], 0);
    assert_eq!(movement["improvements"][0]["name"], "A");
    assert_eq!(movement["leads"][0]["name"], "R3");
    assert_eq!(kept["validation"]["new_error_count"], 0);
    for trial in trials {
        assert!(trial["movement"]["total_shift_mm"].as_f64().unwrap() <= 0.33);
        if trial["rejection"].is_null() {
            assert!(trial["movement"]["total_shift_mm"].as_f64().unwrap() >= distance);
        }
    }
    assert_eq!(board_value(&session), before);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":result["recommended"]})),
    )
    .unwrap();
    let after = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let moved = after["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["designator"] == "R3")
        .unwrap();
    let dx = moved["position"]["x"].as_f64().unwrap() - 10.975;
    let dy = moved["position"]["y"].as_f64().unwrap() - 9.025;
    assert!((dx.hypot(dy) - distance).abs() < 0.000002);
    assert!(
        after["air_wires"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["net"] != "A")
    );
    session.project_mut().unwrap().editor.undo().unwrap();
    assert_eq!(board_value(&session), before);
}

#[test]
fn placement_feedback_never_moves_without_a_permitted_connectivity_gain() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = narrow_passage(temp.path());
    let before = board_value(&session);
    let request = json!({
        "targets":[{"component":"R3","max_shift_mm":0.01}],
        "copper":{"route":{"nets":["A"],"layers":["top"],"trace_width":0.2,"grid_pitch":0.05}},
        "max_candidates":1
    });
    for targets in [
        json!([{"component":"R3","max_shift_mm":0}]),
        json!([{"component":"R3","max_shift_mm":0.5,"rotations":[90]}]),
        json!([{"component":"R3","max_shift_mm":0.5,"positions":[{"x":3,"y":4}]}]),
        json!([{"component":"R3","max_shift_mm":0.5},{"component":"R1","positions":[{"x":5,"y":5}]}]),
    ] {
        let mut bad = request.clone();
        bad["targets"] = targets;
        assert!(routing::prepare_placement(&session, args(bad)).is_err());
    }
    let mut no_route = request.clone();
    no_route["copper"] = json!({});
    assert!(routing::prepare_placement(&session, args(no_route)).is_err());
    let job = routing::prepare_placement(&session, args(request)).unwrap();
    let result = routing::finish_placement(&mut session, routing::run_placement(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(result["recommended"], Value::Null, "{result}");
    assert!(
        result["trials"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
            .any(|trial| trial["rejection"] == "no_route_gain")
    );
    assert_eq!(board_value(&session), before);
}

#[test]
fn placement_comparison_rejects_copper_collisions_and_ranks_checked_paths() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let history = session.project().unwrap().editor.undo_stack().index();
    let request = json!({
        "targets":[{"component":"R2","positions":[
            {"x":5.2,"y":8.1},{"x":13,"y":10},{"x":11,"y":10},{"x":9,"y":10}
        ]}],
        "copper":{"route":{"nets":["A","B"],"layers":["top"]},"expected_revision":revision},
        "max_candidates":1,
        "trace_requirements":[
            {"requirement":{
                "path":{"from":"R1.1","to":"R2.1"},
                "max_length_mm":7,
                "max_layer_changes":0
            },"minimize":true}
        ]
    });

    let job = routing::prepare_placement(&session, args(request.clone())).unwrap();
    let result = routing::finish_placement(&mut session, routing::run_placement(job).unwrap())
        .unwrap()
        .result;
    assert_eq!(result["total_poses"], 4);
    assert_eq!(result["timed_out"], false);
    assert_eq!(
        result["trials"][0]["rejection"], "staged_copper_clearance",
        "{result:#}"
    );
    let conflicts = result["trials"][0]["clearance_conflicts"]
        .as_array()
        .unwrap();
    let conflict = conflicts
        .iter()
        .find(|conflict| conflict["kind"] == "CopperCopperClearanceViolation")
        .unwrap();
    assert_eq!(conflict["layers"], json!(["top_cu"]));
    assert_eq!(conflict["location_bounds_mm"].as_array().unwrap().len(), 2);
    assert_eq!(conflict["objects"].as_array().unwrap().len(), 2);
    assert!(
        conflict["objects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|object| {
                object["kind"] == "pad"
                    && object["uuid"].is_string()
                    && object["component"].is_string()
            })
    );
    assert_eq!(result["trials"][0]["status"], "rejected");
    assert_eq!(result["trials"][2]["status"], "valid_unretained");
    assert_eq!(result["trials"][3]["status"], "retained");
    assert_eq!(result["clearance_rejections"], 1);
    assert_eq!(result["full_checks"], 3);
    assert_eq!(result["trials"][1]["rejection"], "trace_requirement");
    assert_eq!(result["trials"][2]["objective_length_mm"], 6.0);
    assert_eq!(result["trials"][3]["objective_length_mm"], 4.0);
    assert_eq!(result["recommended"], result["trials"][3]["candidate"]);
    assert_ne!(result["trials"][2]["candidate"], result["recommended"]);
    assert_eq!(result["before_traces"][0]["length_mm"], Value::Null);
    assert_eq!(board_value(&session), before);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history
    );

    let preview =
        routing::routing_preview(&session, args(json!({"candidate":result["recommended"]})))
            .unwrap()
            .result;
    let candidate = args(json!({"candidate":result["recommended"],"expected_revision":revision}));
    let applied = routing::routing_apply(&mut session, candidate)
        .unwrap()
        .result;
    assert_eq!(applied["validation"], preview["validation"]);
    assert_eq!(applied["validation"]["after"]["unrouted"], 0);
    let editor = &mut session.project_mut().unwrap().editor;
    assert_eq!(editor.undo_stack().index(), history + 1);
    assert!(editor.undo().unwrap());
    assert_eq!(board_value(&session), before);
}

#[test]
fn placement_comparison_rejects_scope_and_stale_publication() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let request = json!({
        "targets":[{"component":"R2","positions":[{"x":14,"y":10}]}],
        "copper":{},
        "max_candidates":1
    });
    let mut duplicate = request.clone();
    duplicate["targets"][0]["rotations"] = json!([0, 360]);
    assert!(routing::prepare_placement(&session, args(duplicate)).is_err());
    let mut fixed_moves = request.clone();
    fixed_moves["copper"]["placements"] = json!([{"component":"R1","position":{"x":6,"y":10}}]);
    assert!(routing::prepare_placement(&session, args(fixed_moves)).is_err());
    let mut wrong_via = request.clone();
    wrong_via["via_rules"] = json!([{"via":"missing","component":"R2"}]);
    assert!(routing::prepare_placement(&session, args(wrong_via)).is_err());

    let results =
        routing::run_placement(routing::prepare_placement(&session, args(request)).unwrap())
            .unwrap();
    edit_author(&mut session);
    assert_eq!(
        routing::finish_placement(&mut session, results)
            .unwrap_err()
            .kind,
        ErrorKind::StaleRevision
    );
}

pub(crate) fn automatic_comparison(session: &mut Session, params: Value) -> Value {
    let job = routing::prepare_comparison_job(session, args(params)).unwrap();
    let trials = routing::run_comparison_job(job).unwrap();
    routing::finish_comparison(session, trials).unwrap().result
}

#[test]
fn automatic_comparison_stops_at_the_selected_target_and_applies_one_patch() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    let history = session.project().unwrap().editor.undo_stack().index();
    let args_in = json!({"automatic":{},"options":{"nets":["A"]}});
    let result = automatic_comparison(&mut session, args_in.clone());
    assert_eq!(board_value(&session), before);
    let info = &result["automatic"];
    assert_eq!(info["stop_reason"], "target_reached");
    assert_eq!(info["attempts"].as_array().unwrap().len(), 1);
    let attempt = &info["attempts"][0];
    assert_eq!(attempt["selected_unrouted"], 0);
    assert_eq!(attempt["unrouted"], 1);
    assert_eq!(attempt["added"]["vias"], 0);
    assert!(attempt["added"]["length_mm"]["top_cu"].as_f64().unwrap() > 0.);
    assert_eq!(result["candidates"][0]["attempt"], 1);
    let chosen = &result["recommended"];
    let preview = routing::routing_preview(&session, args(json!({"candidate":chosen})))
        .unwrap()
        .result;
    assert_eq!(preview["refill"]["max_passes"], 1);
    for key in ["pad_escape", "detour_search", "congestion_history"] {
        assert_eq!(preview["request"][key], true);
    }
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":chosen,"expected_revision":result["base_revision"]})),
    )
    .unwrap();
    assert_eq!(
        session.project().unwrap().editor.undo_stack().index(),
        history + 1
    );
    let done = automatic_comparison(&mut session, args_in);
    assert!(done["recommended"].is_null());
    assert_eq!(done["automatic"]["stop_reason"], "no_selected_gaps");
    assert!(session.project_mut().unwrap().editor.undo().unwrap());
    assert_eq!(board_value(&session), before);
}

#[test]
fn automatic_comparison_respects_explicit_costs_switches_and_retention() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let before = board_value(&session);
    let result = automatic_comparison(
        &mut session,
        json!({
            "options":{"grid_pitch":0.2,"via_cost":3.0,"bend_cost":0.0,
                "layer_cost_percent":{"bottom":125},"pad_escape":false,"congestion_history":false,
                "detour_search":false,"refill_passes":0},
            "automatic":{"max_trials":8,"keep":2},
            "trace_preferences":[{"path":{"from":"R1.1","to":"R2.1"},"max_length_mm":1}]
        }),
    );
    assert_eq!(result["automatic"]["stop_reason"], "exhausted");
    let attempts = result["automatic"]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 4);
    assert!(attempts.iter().all(|a| a["order"] != "deferred_repair"));
    assert_eq!(attempts[0]["order"], "shortest_first");
    assert_eq!(attempts[1]["order"], "regional");
    assert_eq!(attempts[1]["effort"]["regional_paths"], 2);
    for attempt in attempts {
        assert_eq!(attempt["grid_pitch_mm"], 0.2);
        assert_eq!(attempt["bend_cost_mm"], 0.0);
        assert_eq!(attempt["via_cost_mm"], 3.0);
        assert_eq!(attempt["layer_cost_percent"], json!({"bot_cu":125}));
        assert_eq!(attempt["unmet_preferences"], 1);
        assert!(attempt.get("candidate").is_none());
    }
    let entries = result["candidates"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for entry in entries {
        let n = entry["attempt"].as_u64().unwrap() as usize;
        assert_eq!(entry["order"], attempts[n - 1]["order"]);
        let preview =
            routing::routing_preview(&session, args(json!({"candidate":entry["candidate"]})))
                .unwrap()
                .result;
        assert!(preview.get("refill").is_none());
        for key in ["pad_escape", "detour_search", "congestion_history"] {
            assert!(preview["request"].get(key).is_none());
        }
    }
    // Discarded attempts did not consume any session slots.
    for _ in entries.len()..foilfern_editor::routing_service::MAX_CANDIDATES {
        routing::routing_prepare(&mut session, Default::default()).unwrap();
    }
    assert!(routing::routing_prepare(&mut session, Default::default()).is_err());
    assert_eq!(board_value(&session), before);
}

#[test]
fn candidates_name_connections_left_open_by_the_final_plane_fill() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    // Routing B straight on the bottom layer cuts the strip pour of A.
    let options = json!({"nets":["B"],"layers":["bottom"],"grid_pitch":0.2,"trace_width":0.2,
        "cross_pours":true});
    let out = routing::routing_prepare(&mut session, args(options.clone())).unwrap();
    let open = out.result["validation"]["open_connections"]
        .as_array()
        .unwrap();
    let a = open
        .iter()
        .find(|net| net["name"] == "A")
        .unwrap_or_else(|| panic!("{open:?}"));
    assert!(a["after"].as_u64().unwrap() > 0);
    let gap = &a["air_wires"][0];
    for end in ["from_name", "to_name"] {
        let name = gap[end].as_str().unwrap();
        assert!(name == "via" || name.starts_with('R'), "{gap}");
    }
    assert!(
        out.warnings
            .iter()
            .any(|w| w.contains("stay open after the final plane fill") && w.contains("A ")),
        "{:?}",
        out.warnings
    );
    // The selected net reports the air wires of the frozen copper.
    let remaining = out.result["routing"]["remaining_air_wires"]
        .as_array()
        .unwrap();
    assert!(
        remaining.iter().all(|w| w["net_name"] == "B"),
        "{remaining:?}"
    );
    assert_eq!(
        remaining.len() as u64,
        open.iter()
            .filter(|n| n["name"] == "B")
            .map(|n| n["after"].as_u64().unwrap())
            .sum::<u64>()
    );

    let job = routing::prepare_comparison_job(
        &session,
        args(json!({"options":options,"automatic":{"max_trials":1}})),
    )
    .unwrap();
    let compared =
        routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
            .unwrap()
            .result;
    let row = &compared["candidates"][0];
    assert!(
        row["open_connections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["name"] == "A"),
        "{row}"
    );
}

#[test]
fn automatic_comparison_checks_filled_planes_without_authorizing_other_nets() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    let before = board_value(&session);
    let mut params = json!({"options":{"nets":["B"],"layers":["bottom"],"grid_pitch":0.2,
        "trace_width":0.2,"cross_pours":true},"automatic":{"max_trials":2}});
    let refused = automatic_comparison(&mut session, params.clone());
    assert!(refused["recommended"].is_null());
    assert_eq!(refused["automatic"]["stop_reason"], "trial_limit");
    for attempt in refused["automatic"]["attempts"].as_array().unwrap() {
        assert_eq!(attempt["regressed_nets"], 1);
        assert_eq!(attempt["acceptable"], false);
    }
    params["options"]["nets"] = json!(["A", "B"]);
    let repaired = automatic_comparison(&mut session, params);
    assert!(repaired["recommended"].is_string());
    let preview =
        routing::routing_preview(&session, args(json!({"candidate":repaired["recommended"]})))
            .unwrap()
            .result;
    assert_eq!(preview["refill"]["trials"][0]["retained"], true);
    assert_eq!(repaired["candidates"][0]["after"]["unrouted"], 0);
    let attempt = &repaired["automatic"]["attempts"][0];
    assert_eq!(
        attempt["effort"]["searches"],
        preview["routing"]["effort"]["searches"].as_u64().unwrap()
            + preview["refill"]["trials"][0]["effort"]["searches"]
                .as_u64()
                .unwrap()
    );
    assert_eq!(board_value(&session), before);
}

#[test]
fn automatic_comparison_rejects_mixed_modes_and_unbounded_budgets() {
    let temp = tempfile::tempdir().unwrap();
    let session = board_session(temp.path());
    for params in [
        json!({"automatic":{},"orders":[]}),
        json!({"automatic":{},"trials":[]}),
        json!({"automatic":{},"options":{"order":"shortest_first"}}),
        json!({"automatic":{"max_trials":0}}),
        json!({"automatic":{"max_trials":9}}),
        json!({"automatic":{"max_trials":1,"keep":2}}),
        json!({"automatic":{"keep":4}}),
        json!({"automatic":{"keep":0}}),
        json!({"automatic":{"max_time_ms":0}}),
        json!({"automatic":{"max_time_ms":300001}}),
        json!({"automatic":{},"options":{"refill_passes":4}}),
    ] {
        assert_eq!(
            routing::prepare_comparison_job(&session, args(params))
                .unwrap_err()
                .kind,
            ErrorKind::InvalidArgument
        );
    }
}

#[test]
fn assembly_review_compares_the_retained_patch_without_touching_live_copper() {
    use foilfern_mcp::tools::assembly;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let board = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let job = routing::prepare_copper_job(
        &session,
        args(json!({
            "pad_fanouts":[{"pads":["R1.1","R1.2"],"drill":0.3,"size":0.7,"width":0.2,
                "exit":{"layer":"bot_cu","offset":{"x":1,"y":0}}}],
            "pad_apertures":[{"pads":["R1.1","R2.1"],"stop_mask":"off","solder_paste":"off"}]
        })),
    )
    .unwrap();
    let candidate = routing::finish_prepare(&mut session, routing::run_job(job).unwrap())
        .unwrap()
        .result["candidate"]
        .clone();
    let review = |session: &Session, params: Value| {
        let job = assembly::prepare(session, args(params)).unwrap();
        assembly::finish(session, assembly::run(job).unwrap())
            .unwrap()
            .result
    };
    let first = review(
        &session,
        json!({"candidate":candidate,"limit":1,"expected_revision":revision}),
    );
    assert_eq!(first["summary"]["complete"], true);
    assert_eq!(first["before"]["vias"], 0);
    assert_eq!(first["summary"]["vias"], 2);
    assert_eq!(first["summary"]["land_vias"], 2);
    assert_eq!(first["summary"]["mask_vias"], 1);
    assert_eq!(first["summary"]["paste_vias"], 1);
    assert_eq!(first["summary"]["mask_center_vias"], 1);
    assert_eq!(
        first["changes"]["land_vias"],
        json!({"added":2,"removed":0})
    );
    assert_eq!(
        first["changes"]["paste_vias"],
        json!({"added":1,"removed":0})
    );
    assert_eq!(first["drill_contacts"]["next_offset"], 1);
    let next = review(
        &session,
        json!({"candidate":candidate,"offset":1,"limit":1}),
    );
    assert!(next["drill_contacts"]["next_offset"].is_null());
    let a = &first["drill_contacts"]["items"][0];
    let b = &next["drill_contacts"]["items"][0];
    assert_ne!(a["via"], b["via"]);
    for row in [a, b] {
        assert_eq!(row["new_or_changed"], true);
        assert_eq!(row["side"], "top");
        assert_eq!(row["source"]["designator"], "R1");
        assert_eq!(row["source"]["kind"], "pad");
        assert_eq!(row["nominal_land"], true);
        assert_eq!(row["drill_mm"], 0.3);
        assert_eq!(row["mask"], row["source"]["pad"] == "2");
        assert_eq!(row["paste"], row["mask"]);
    }
    assert_eq!(board_value(&session), board);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    let inflight =
        assembly::run(assembly::prepare(&session, args(json!({"candidate":candidate}))).unwrap())
            .unwrap();
    routing::routing_discard(&mut session, args(json!({"candidate":candidate}))).unwrap();
    assert!(assembly::finish(&session, inflight).is_err());
    assert_eq!(review(&session, json!({}))["summary"]["vias"], 0);
}

#[test]
fn assembly_review_rejects_stale_results_and_invalid_pages() {
    use foilfern_mcp::tools::assembly;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    for params in [
        json!({"limit":0}),
        json!({"limit":201}),
        json!({"candidate":"broken"}),
    ] {
        assert!(assembly::prepare(&session, args(params)).is_err());
    }
    let job = assembly::prepare(&session, Default::default()).unwrap();
    edit_author(&mut session);
    assert_eq!(
        assembly::finish(&session, assembly::run(job).unwrap())
            .unwrap_err()
            .kind,
        ErrorKind::StaleRevision
    );
}

#[test]
fn board_get_includes_standalone_pads_in_the_fabrication_inventory() {
    use foilfern_core::geometry::{ComponentSide, Pad, PadFunction, PadHoleList, PadShape};
    use foilfern_core::project::{
        BoardMutation,
        board::{BoardNetSegment, BoardPadData},
    };
    use foilfern_core::types::{
        Angle, Length, MaskConfig, Point, PositiveLength, Ratio, UnsignedLimitedRatio, Uuid,
    };
    use foilfern_mcp::tools::layout;

    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let board = session.project().unwrap().project().boards()[0].id();
    let id = Uuid::new_random();
    let width = PositiveLength::new(Length::new(1_000_000)).unwrap();
    let pad = Pad::new(
        id,
        Point::from_nm(10_000_000, 4_000_000),
        Angle::DEG0,
        PadShape::RoundedRect,
        width,
        width,
        UnsignedLimitedRatio::new(Ratio::ZERO).unwrap(),
        Default::default(),
        MaskConfig::Automatic,
        MaskConfig::Off,
        Default::default(),
        ComponentSide::Bottom,
        PadFunction::StandardPad,
        PadHoleList::new(),
    );
    let segment = BoardNetSegment::with_elements(
        Uuid::new_random(),
        None,
        vec![BoardPadData::new(pad, true)],
        vec![],
        vec![],
        vec![],
    );
    session
        .project_mut()
        .unwrap()
        .editor
        .apply_mutations(
            "Standalone pad",
            vec![Mutation::Board(BoardMutation::AddNetSegment {
                board,
                segment,
            })],
        )
        .unwrap();
    let result = layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let item = &result["standalone_pads"][0];
    assert_eq!(item["uuid"], json!(id));
    assert_eq!(item["position"], json!({"x":10.0,"y":4.0}));
    assert_eq!(item["side"], "bottom");
    assert_eq!(item["locked"], true);
    assert!(item["net"].is_null());
    let compact = layout::board_get(&session, args(json!({"include_pads":false})))
        .unwrap()
        .result;
    assert!(compact["standalone_pads"].is_null());
}

#[test]
fn negotiation_is_reviewable_and_automatic_only_on_a_bare_board() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let base = board_value(&session);
    let revision = session.project().unwrap().project().revision();
    let run = |session: &mut Session, options: Value| {
        let result = automatic_comparison(
            session,
            json!({"options":options,"automatic":{"max_trials":1}}),
        );
        let id = result["candidates"][0]["candidate"].clone();
        let preview = routing::routing_preview(session, args(json!({"candidate":id})))
            .unwrap()
            .result;
        routing::routing_discard(session, args(json!({"candidate":id}))).unwrap();
        preview["request"].clone()
    };
    let whole = routing::routing_prepare(&mut session, Default::default())
        .unwrap()
        .result;
    assert_eq!(whole["request"]["negotiated"], true);
    assert_eq!(whole["request"]["via_cost"], 3_000_000);
    routing::routing_discard(&mut session, args(json!({"candidate":whole["candidate"]}))).unwrap();
    for negotiated in [None, Some(false)] {
        let reply = routing::routing_prepare(
            &mut session,
            args(json!({"order":"deferred_repair","negotiated":negotiated})),
        )
        .unwrap()
        .result;
        assert_eq!(reply["request"]["order"], "deferred_repair");
        assert_eq!(
            reply["request"]["negotiated"].as_bool().unwrap_or(false),
            negotiated.unwrap_or(true)
        );
        routing::routing_discard(&mut session, args(json!({"candidate":reply["candidate"]})))
            .unwrap();
    }
    let whole = run(&mut session, json!({}));
    assert_eq!(whole["negotiated"], true);
    assert_eq!(whole["via_cost"], 3_000_000);
    assert_eq!(whole["order"], "shortest_first");
    let enabled = run(&mut session, json!({"nets":["A"]}));
    assert_eq!(enabled["negotiated"], true);
    let disabled = run(&mut session, json!({"negotiated":false,"via_cost":3.25}));
    assert!(disabled.get("negotiated").is_none());
    assert_eq!(disabled["via_cost"], 3_250_000);
    let plan = routing::routing_prepare(
        &mut session,
        args(json!({
            "nets":["A"],"negotiated":true,"via_cost":4.0,"expected_revision":revision
        })),
    )
    .unwrap()
    .result;
    assert_eq!(plan["request"]["negotiated"], true);
    assert_eq!(plan["validation"]["after"]["unrouted"], 1);
    assert_eq!(board_value(&session), base);
    routing::routing_apply(&mut session, args(json!({"candidate":plan["candidate"]}))).unwrap();
    let partial = run(&mut session, json!({"nets":["B"]}));
    assert!(partial.get("negotiated").is_none());
    let manual = run(&mut session, json!({"nets":["B"],"negotiated":true}));
    assert_eq!(manual["negotiated"], true);
    assert!(session.project_mut().unwrap().editor.undo().unwrap());
    assert_eq!(board_value(&session), base);
}

// Native traces canonicalize anchor order.
fn anchor_at<'a>(added: &'a Value, point: &Value) -> &'a Value {
    let t = &added["traces"][0];
    if t["from"] == *point {
        &t["from_anchor"]
    } else {
        assert_eq!(t["to"], *point);
        &t["to_anchor"]
    }
}

#[test]
fn coordinate_trace_ends_attach_to_existing_copper_and_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = board_session(dir.path());
    let read = |s: &Session| {
        foilfern_mcp::tools::layout::board_get(s, Default::default())
            .unwrap()
            .result
    };
    let board = read(&session);
    let at = |name: &str| {
        board["devices"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|d| d["pads"].as_array().unwrap())
            .find(|p| p["pad"] == name)
            .unwrap()["position"]
            .clone()
    };
    let site = json!({"x":10.0,"y":7.5});
    let via = board_edit::via_add(
        &mut session,
        args(json!({"net":"A","position":site,"size":0.8,"drill":0.3})),
    )
    .unwrap()
    .result;
    let before = board_value(&session);
    let mismatched = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.2","to":site,"width":0.2})),
    );
    assert!(mismatched.is_err());
    assert_eq!(board_value(&session), before);
    let lead = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1","to":site,"width":0.2})),
    )
    .unwrap()
    .result;
    assert_eq!(anchor_at(&lead, &site)["via"], via["uuid"]);
    let tail = board_edit::trace_add(
        &mut session,
        args(json!({"from":site,"to":at("R2.1"),"net":"A","width":0.2})),
    )
    .unwrap()
    .result;
    assert_eq!(anchor_at(&tail, &site)["via"], via["uuid"]);
    assert_eq!(anchor_at(&tail, &at("R2.1"))["pad"], "R2.1");
    assert_eq!(lead["segment"], tail["segment"]);
    let placed = read(&session);
    assert_eq!(placed["air_wires"].as_array().unwrap().len(), 1);
    write::undo_redo(&mut session, args(json!({})), false).unwrap();
    assert_eq!(read(&session)["traces"].as_array().unwrap().len(), 1);
    write::undo_redo(&mut session, args(json!({})), true).unwrap();
    assert_eq!(read(&session), placed);
    let path = session.project().unwrap().file_path();
    project::project_save(&mut session, Default::default()).unwrap();
    project::project_close(&mut session, Default::default()).unwrap();
    project::project_open(&mut session, args(json!({"path":path}))).unwrap();
    assert_eq!(read(&session), placed);
}

#[test]
fn coordinate_trace_ends_reuse_only_exact_points_on_the_same_layer() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = board_session(dir.path());
    let point = json!({"x":10.0,"y":5.0});
    let via = board_edit::via_add(&mut session, args(json!({"net":"A","position":point})))
        .unwrap()
        .result;
    let free = json!({"x":10.000001,"y":5.0});
    let bottom = board_edit::trace_add(
        &mut session,
        args(json!({"from":point,"to":free,"net":"A","layer":"bottom"})),
    )
    .unwrap()
    .result;
    assert_eq!(anchor_at(&bottom, &point)["via"], via["uuid"]);
    let joint = anchor_at(&bottom, &free)["junction"].clone();
    assert!(joint.is_string());
    let top = board_edit::trace_add(
        &mut session,
        args(json!({"from":"R1.1","to":free,"layer":"top"})),
    )
    .unwrap()
    .result;
    assert_ne!(anchor_at(&top, &free)["junction"], joint);
    let ambiguous = board_edit::trace_add(
        &mut session,
        args(json!({"from":free,"to":{"x":14,"y":7},"net":"A"})),
    );
    assert!(ambiguous.is_err());
    let reuse = board_edit::trace_add(
        &mut session,
        args(json!({"from":free,"to":{"x":14,"y":7},"net":"A","layer":"bottom"})),
    )
    .unwrap()
    .result;
    assert_eq!(anchor_at(&reuse, &free)["junction"], joint);
}
#[test]
fn automatic_whole_board_refills_a_plane_cut_by_its_own_traces() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, _) = plane_crossing_session(temp.path());
    let before = board_value(&session);
    let result = automatic_comparison(
        &mut session,
        json!({"options":{"layers":["bottom"],"grid_pitch":0.2,"trace_width":0.2,"cross_pours":true},
            "automatic":{"max_trials":1}}),
    );
    let attempt = &result["automatic"]["attempts"][0];
    assert_eq!(attempt["regressed_nets"], 0, "{result}");
    assert_eq!(attempt["unrouted"], 0, "{result}");
    let review =
        routing::routing_preview(&session, args(json!({"candidate":result["recommended"]})))
            .unwrap()
            .result;
    let trial = &review["refill"]["trials"][0];
    assert_eq!(trial["retained"], true, "{review}");
    assert_eq!(trial["before"]["unrouted"], 1);
    assert_eq!(board_value(&session), before);
    routing::routing_apply(
        &mut session,
        args(json!({"candidate":result["recommended"]})),
    )
    .unwrap();
    assert_eq!(
        board_edit::unrouted(&session, Default::default())
            .unwrap()
            .result["air_wires"],
        json!([])
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(board_value(&session), before);
}

#[test]
fn automatic_comparison_keeps_full_inner_planes_free_when_not_overridden() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::design_rules_set(&mut session, args(json!({"inner_layers":2}))).unwrap();
    for (net, layer) in [("A", "inner1"), ("B", "inner2")] {
        board_edit::plane_add(
            &mut session,
            args(json!({"net":net,"layer":layer,"connect_style":"solid"})),
        )
        .unwrap();
    }
    let before = board_value(&session);
    let result = automatic_comparison(
        &mut session,
        json!({"automatic":{"max_trials":5}, "trace_preferences":[{"path":{"from":"R1.1","to":"R2.1"},"max_length_mm":1}]}),
    );
    let attempt = &result["automatic"]["attempts"][0];
    assert_eq!(attempt["layers"], json!(["top_cu", "bot_cu"]), "{attempt}");
    let planes = attempt["added"]["plane_layers"].as_array().unwrap();
    assert_eq!(planes.len(), 2);
    assert!(planes.iter().all(|p| p["foreign_trace_mm"] == 0.0));
    let restricted = automatic_comparison(
        &mut session,
        json!({"options":{"layers":["top","inner1"]},"automatic":{"max_trials":1}}),
    );
    let attempt = &restricted["automatic"]["attempts"][0];
    assert_eq!(attempt["layers"], json!(["top_cu", "in1_cu"]), "{attempt}");
    assert_eq!(board_value(&session), before);
}

#[test]
fn automatic_comparison_can_protect_a_large_outer_pour_with_a_soft_cost() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::plane_add(
        &mut session,
        args(json!({"net":"A","layer":"bottom","connect_style":"solid"})),
    )
    .unwrap();
    let params = json!({"automatic":{"max_trials":2},"trace_preferences":[{"path":{"from":"R1.1","to":"R2.1"},"max_length_mm":1}]});
    let result = automatic_comparison(&mut session, params.clone());
    let trials = result["automatic"]["attempts"].as_array().unwrap();
    assert_eq!(trials.len(), 2);
    assert_eq!(trials[1]["layer_cost_percent"], json!({"bot_cu":180}));
    let mut pinned = params;
    pinned["options"] = json!({"layer_cost_percent":{"bottom":145}});
    let restricted = automatic_comparison(&mut session, pinned);
    assert!(
        restricted["automatic"]["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|attempt| attempt["layer_cost_percent"] == json!({"bot_cu":145}))
    );
}

#[test]
fn automatic_via_cleanup_competes_with_the_checked_original() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    board_edit::device_place(
        &mut session,
        args(json!({"component":"R2","position":{"x":15,"y":10},"side":"bottom","rotation":90})),
    )
    .unwrap();
    let before = board_value(&session);
    let params = json!({"automatic":{"max_trials":3},"options":{"grid_pitch":0.2,"via_size":0.8,"via_drill":0.3}});
    let trial = automatic_comparison(&mut session, params.clone());
    let attempts = trial["automatic"]["attempts"].as_array().unwrap();
    // The remaining slot samples another order at a higher via price.
    assert_eq!(attempts.len(), 3, "{attempts:?}");
    assert_eq!(attempts[0]["optimize_vias"], false);
    assert_eq!(attempts[1]["optimize_vias"], true);
    assert_eq!(attempts[1]["effort"]["via_trials"], 2);
    assert_eq!(attempts[2]["optimize_vias"], true);
    assert_eq!(attempts[2]["order"], "constrained_first");
    assert_eq!(attempts[2]["via_cost_mm"], 6.0);
    assert!(
        attempts
            .iter()
            .all(|a| a["unrouted"] == 0 && a["acceptable"] == true)
    );
    assert_eq!(board_value(&session), before);
    for explicit in [true, false] {
        let mut request = params.clone();
        request["options"]["optimize_vias"] = json!(explicit);
        let second = automatic_comparison(&mut session, request);
        let attempts = second["automatic"]["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["optimize_vias"], explicit);
    }
    assert_eq!(board_value(&session), before);
}

#[test]
fn drc_messages_are_approved_by_their_approval_text_and_saved() {
    use foilfern_mcp::tools::output;
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    let drc = |session: &mut Session| output::drc_run(session, Default::default()).unwrap().result;
    let before = drc(&mut session);
    let errors = before["errors"].as_u64().unwrap();
    assert!(errors > 0, "{before}");
    let message = &before["messages"][0];
    let approval = message["approval"].as_str().unwrap().to_owned();
    assert!(approval.starts_with("(approved "), "{approval}");
    // Unknown text is refused without edits.
    let revision = session.project().unwrap().project().revision();
    let refused = output::drc_approve(
        &mut session,
        args(json!({"approvals":["(approved nothing)"]})),
    );
    assert!(refused.is_err());
    assert_eq!(session.project().unwrap().project().revision(), revision);
    // Whitespace does not matter; one undo step approves.
    let spaced = approval.replace(' ', "\n  ");
    let approved = output::drc_approve(&mut session, args(json!({"approvals":[spaced]})))
        .unwrap()
        .result;
    assert_eq!(approved["changed"], 1, "{approved}");
    assert_eq!(approved["approved"], 1);
    let after = drc(&mut session);
    let severity = message["severity"].as_str().unwrap();
    let count = |report: &Value| report[format!("{severity}s")].as_u64().unwrap();
    assert_eq!(count(&after) + 1, count(&before), "{after}");
    assert_eq!(after["approved"], 1);
    // Repeating is a no-op; undo removes the approval.
    let again = output::drc_approve(&mut session, args(json!({"approvals":[approval.clone()]})))
        .unwrap()
        .result;
    assert_eq!(again["changed"], 0);
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(drc(&mut session)["approved"], 0);
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    // The approval is saved with the board.
    let path = session.project().unwrap().file_path();
    project::project_save(&mut session, Default::default()).unwrap();
    project::project_close(&mut session, Default::default()).unwrap();
    project::project_open(&mut session, args(json!({"path":path}))).unwrap();
    assert_eq!(drc(&mut session)["approved"], 1);
    // And can be removed again.
    let removed = output::drc_approve(
        &mut session,
        args(json!({"approvals":[approval],"approved":false})),
    )
    .unwrap()
    .result;
    assert_eq!(removed["changed"], 1);
    assert_eq!(drc(&mut session)["approved"], 0);
}

#[test]
fn erc_messages_are_approved_by_their_approval_text() {
    use foilfern_mcp::tools::output;
    let temp = tempfile::tempdir().unwrap();
    let mut session = board_session(temp.path());
    // A net with a single pin produces an ERC finding.
    schematic_edit::component_add(
        &mut session,
        args(json!({"part":"R-0805","designator":"R9","value":"1k"})),
    )
    .unwrap();
    schematic_edit::connect(&mut session, args(json!({"net":"LONELY","pins":["R9.1"]}))).unwrap();
    let erc = |session: &mut Session| output::erc_run(session, Default::default()).unwrap().result;
    let before = erc(&mut session);
    // clean counts unapproved errors and warnings; the open net is one.
    assert_eq!(before["clean"], false, "{before}");
    assert!(before.get("partial_reason").is_some());
    let Some(message) = before["messages"].as_array().unwrap().first().cloned() else {
        panic!("no ERC message to approve: {before}");
    };
    let approval = message["approval"].as_str().unwrap().to_owned();
    let approved = output::erc_approve(&mut session, args(json!({"approvals":[approval.clone()]})))
        .unwrap()
        .result;
    assert_eq!(approved["changed"], 1, "{approved}");
    assert_eq!(erc(&mut session)["approved"], 1);
    assert!(
        output::erc_approve(
            &mut session,
            args(json!({"approvals":[approval],"board":"default"}))
        )
        .is_err()
    );
}
