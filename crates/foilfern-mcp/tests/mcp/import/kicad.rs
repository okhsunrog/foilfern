//! Native board and multi-sheet imports, using intentionally small
//! KiCad records to isolate electrical and geometric failure modes.

use std::{fs, path::Path};

use foilfern_mcp::Session;
use foilfern_mcp::tools::{circuit, layout, output, project, routing};
use serde_json::{Value, json};

fn create(folder: &Path, name: &str, mut options: Value) -> Result<(Session, Value), String> {
    let mut session = Session::new();
    options["name"] = json!(name);
    options["directory"] = json!(folder.join(name));
    options["create_board"] = json!(false);
    let response = project::project_create(&mut session, serde_json::from_value(options).unwrap())
        .map_err(|e| e.to_string())?;
    Ok((session, response.result["path"].clone()))
}

fn reopen(session: &mut Session, path: Value) {
    project::project_save(session, serde_json::from_value(json!({})).unwrap()).unwrap();
    project::project_close(session, serde_json::from_value(json!({})).unwrap()).unwrap();
    project::project_open(
        session,
        serde_json::from_value(json!({"path":path})).unwrap(),
    )
    .unwrap();
}

fn board(session: &Session) -> Value {
    layout::board_get(session, Default::default())
        .unwrap()
        .result
}

fn violations(session: &mut Session) -> Vec<String> {
    let messages = output::drc_run(session, Default::default()).unwrap().result;
    messages["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["kind"] == "CopperCopperClearanceViolation")
        .map(|v| v["message"].to_string())
        .collect()
}

const PCB: &str = r#"(kicad_pcb (version 20260206)
  (general (thickness 1.6))
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
  (gr_rect (start 0 0) (end 40 20) (layer "Edge.Cuts"))
  (footprint "Test:Tie" (layer "F.Cu") (at 20 10) (attr smd)
    (property "Reference" "NT1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
    (net_tie_pad_groups "1, 2")
    (fp_poly (pts (xy -1 -0.2) (xy 1 -0.2) (xy 1 0.2) (xy -1 0.2))
      (stroke (width 0) (type solid)) (fill yes) (layer "F.Cu"))
    (pad "1" smd circle (at -1 0) (size 0.8 0.8) (layers "F.Cu" "F.Mask") (net "LEFT"))
    (pad "2" smd circle (at 1 0) (size 0.8 0.8) (layers "F.Cu" "F.Mask") (net "RIGHT")))
  (footprint "Test:Port" (layer "F.Cu") (at 20 10) (attr smd)
    (property "Reference" "J1" (at 0 3 0) (layer "F.SilkS") (effects (font (size 1 1))))
    (pad "A" smd rect (at -10 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "LEFT"))
    (pad "B" smd rect (at 10 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "RIGHT")))
  (segment (start 10.2 10.1) (end 15 10.1) (width 0.25) (layer "F.Cu") (net "LEFT"))
  (segment (start 15 10.1) (end 19 10) (width 0.25) (layer "F.Cu") (net "LEFT"))
  (segment (start 21 10) (end 30 10) (width 0.25) (layer "F.Cu") (net "RIGHT"))
  (via (at 25 10) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") (net "RIGHT"))
  (zone (net "RIGHT") (layer "B.Cu")
    (connect_pads yes (clearance 0.3)) (min_thickness 0.2)
    (polygon (pts (xy 22 5) (xy 34 5) (xy 34 15) (xy 22 15)))
    (polygon (pts (xy 30 7) (xy 31 7) (xy 31 8) (xy 30 8)))))"#;

#[test]
fn footprint_datasheet_survives_two_upstream_saves_without_decoding_separators() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("url.kicad_pcb");
    let link = "https://example.invalid/a%20b%2Fc%2520f.pdf?q=a%20b%2Fc%3F#my%20fragment";
    let key = r#"(property "Reference" "J1""#;
    let field = format!(
        r#"(property "Datasheet" "{link}" (at 0 0) (layer "F.Fab")
             (hide yes) (effects (font (size 1 1))))"#
    );
    fs::write(&pcb, PCB.replace(key, &format!("{field} {key}"))).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "url",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    project::project_save(&mut session, serde_json::from_value(json!({})).unwrap()).unwrap();
    project::project_close(&mut session, serde_json::from_value(json!({})).unwrap()).unwrap();
    if let Some(cli) = crate::common::upstream_cli() {
        for _ in 0..2 {
            let out = std::process::Command::new(&cli)
                .arg("open-project")
                .arg(path.as_str().unwrap())
                .args(["--strict", "--save"])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{} {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    project::project_open(
        &mut session,
        serde_json::from_value(json!({"path":path})).unwrap(),
    )
    .unwrap();
    let instance = circuit::component_get(
        &session,
        serde_json::from_value(json!({"component":"J1"})).unwrap(),
    )
    .unwrap();
    assert!(
        instance.result["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["key"] == "KICAD_DATASHEET" && a["value"] == link)
    );
}

#[test]
fn recovering_a_quantized_row_is_explicit_and_preserves_every_land() {
    use foilfern_mcp::tools::board_edit;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("diagonal.kicad_pcb");
    let mut source = String::from(
        r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Port" (layer "F.Cu") (at 14 6) (attr smd)
        (property "Reference" "J1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "D")))
      (footprint "Test:Row" (layer "F.Cu") (at 8 12 45) (attr smd)
        (property "Reference" "U1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))"#,
    );
    for (n, y, net) in [
        (1, "-0.6", "A"),
        (2, "-0.199999", "D"),
        (3, "0.2", "B"),
        (4, "0.6", "C"),
    ] {
        source.push_str(&format!(
            r#"
            (pad "{n}" smd roundrect (at 0 {y} 45) (size 0.8 0.2) (roundrect_rratio 0.25)
                (layers "F.Cu" "F.Mask") (net "{net}"))"#
        ));
    }
    source.push_str("))");
    fs::write(&pcb, source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "row",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    board_edit::design_rules_set(
        &mut session,
        serde_json::from_value(json!({"min_copper_clearance":0.2})).unwrap(),
    )
    .unwrap();
    let before = board(&session);
    let route = |s: &mut Session, fit: bool, width: f64| {
        routing::routing_prepare(
            s,
            serde_json::from_value(
                json!({"trace_width":width,"grid_pitch":0.1,"fit_pad_pitch":fit}),
            )
            .unwrap(),
        )
        .unwrap()
        .result
    };
    let strict = route(&mut session, false, 0.2);
    assert_eq!(strict["validation"]["after"]["unrouted"], 1);
    let too_wide = route(&mut session, true, 0.202);
    assert_eq!(too_wide["validation"]["after"]["unrouted"], 1);
    let trial = route(&mut session, true, 0.2);
    assert_eq!(trial["routing"]["fitted_pad_spacings"], 2, "{trial}");
    assert_eq!(trial["validation"]["after"]["unrouted"], 0, "{trial}");
    assert_eq!(trial["validation"]["new_error_count"], 0);
    routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":trial["candidate"]})).unwrap(),
    )
    .unwrap();
    reopen(&mut session, path);
    let after = board(&session);
    assert_eq!(before["devices"], after["devices"]);
    assert_eq!(after["air_wires"], json!([]));
    assert!(
        after["traces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["width"] == 0.2)
    );
}

#[test]
fn imported_board_mask_window_preserves_pad_ownership_after_reopen() {
    use foilfern_core::types::Layer;
    use foilfern_editor::commands::autoroute::extract_problem;

    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("mask.kicad_pcb");
    let source = PCB.replace(
        "(gr_rect",
        r#"
       (gr_poly (pts (xy 10 9) (xy 16 9) (xy 16 11) (xy 10 11))
         (stroke (width 0) (type solid)) (fill yes) (layer "F.Mask"))
       (gr_rect (start 9 9) (end 16 11) (stroke (width 0) (type solid))
         (fill yes) (layer "B.Mask"))
       (gr_circle (center 30 10) (end 31 10) (width 0) (fill yes) (layer "F.Paste"))
       (gr_rect"#,
    );
    fs::write(&pcb, source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "mask",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    reopen(&mut session, path);
    let p = session.project().unwrap().project();
    let (id, board) = p.boards_with_ids().next().unwrap();
    for layer in [
        Layer::TOP_STOP_MASK,
        Layer::BOT_STOP_MASK,
        Layer::TOP_SOLDER_PASTE,
    ] {
        assert!(
            board
                .polygons()
                .values()
                .any(|poly| poly.layer() == layer && poly.is_filled())
        );
    }
    let source = extract_problem(p, id, &Default::default(), None).unwrap();
    assert_eq!(
        source.obstacle_objects.len(),
        source.problem.obstacles.len()
    );
    let windows = &source.problem.mask_openings;
    assert_eq!(windows.len(), 2);
    let mut owned = windows
        .iter()
        .map(|&i| &source.problem.obstacles[i])
        .filter(|w| w.net.is_some());
    let window = owned.next().unwrap();
    assert!(owned.next().is_none());
    assert_eq!(
        window.net,
        Some(p.circuit().net_signal_by_name("LEFT").unwrap().0.0)
    );
}

#[test]
fn single_sided_plated_mask_preserves_the_physical_face_and_expansion() {
    use foilfern_core::types::Layer;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("mask.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (setup (pad_to_mask_clearance 0.1))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Mask" (layer "F.Cu") (at 10 10) (attr through_hole)
        (property "Reference" "SP1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" thru_hole rect (at 0 0) (size 2 2) (drill 1)
          (layers "*.Cu" "B.Mask") (net "DATA"))))"#;
    for (name, side, local, margin) in [
        ("front", "F.", Layer::BOT_STOP_MASK, 100_000),
        ("back", "B.", Layer::TOP_STOP_MASK, 200_000),
    ] {
        let (prefix, footprint) = source.split_once("(footprint").unwrap();
        let mut input = format!("{prefix}(footprint{}", footprint.replace("F.", side));
        if name == "back" {
            input = input.replace("(drill 1)", "(drill 1) (solder_mask_margin 0.2)");
        }
        fs::write(&pcb, input).unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        assert_eq!(board(&session)["devices"][0]["pads"][0]["stop_mask"], "off");
        let p = session.project().unwrap().project();
        let d = p.boards()[0].devices().values().next().unwrap();
        let masks = d
            .footprint(p.library())
            .unwrap()
            .polygons()
            .iter()
            .filter(|g| matches!(g.layer(), Layer::TOP_STOP_MASK | Layer::BOT_STOP_MASK))
            .collect::<Vec<_>>();
        assert_eq!(masks.len(), 1);
        assert_eq!(masks[0].layer(), local);
        let edge = masks[0]
            .path()
            .vertices()
            .iter()
            .map(|v| v.pos.x.to_nm())
            .max()
            .unwrap();
        assert_eq!(edge, 1_000_000 + margin);
    }
}

#[test]
fn shared_surface_contacts_need_matching_nets_face_and_a_fitting_width() {
    use foilfern_mcp::tools::board_edit;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("alternates.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:A" (layer "F.Cu") (at 10 10) (attr smd)
        (property "Reference" "R16" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" smd rect (at 0 0) (size 0.59 0.64) (layers "F.Cu" "F.Mask") (net "DATA")))
      (footprint "Test:B" (layer "F.Cu") (at 10 10) (attr smd)
        (property "Reference" "R17" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "2" smd rect (at 0 0 180) (size 0.64 0.59) (layers "F.Cu" "F.Mask") (net "DATA"))))"#;
    fs::write(&pcb, source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "shared",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let connect = |session: &mut Session, layer: &str, width: f64| {
        board_edit::trace_add(
            session,
            serde_json::from_value(json!({
                "from":"R16.1","to":"R17.2","layer":layer,"width":width
            }))
            .unwrap(),
        )
    };
    assert!(connect(&mut session, "bottom", 0.15).is_err());
    assert!(connect(&mut session, "top", 0.60).is_err());
    assert_eq!(board(&session)["air_wires"].as_array().unwrap().len(), 1);
    let trial = routing::routing_prepare(
        &mut session,
        serde_json::from_value(json!({
            "negotiated":true,"layers":["top"],"trace_width":0.15
        }))
        .unwrap(),
    )
    .unwrap()
    .result;
    assert_eq!(trial["routing"]["effort"]["searches"], 0);
    routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":trial["candidate"]})).unwrap(),
    )
    .unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    assert_eq!(b["air_wires"], json!([]));
    let traces = b["traces"].as_array().unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0]["from"]["position"], traces[0]["to"]["position"]);
    fs::write(
        &pcb,
        source.replacen("(net \"DATA\")", "(net \"OTHER\")", 1),
    )
    .unwrap();
    let (mut bad, _) = create(dir.path(), "foreign", json!({"kicad_board":pcb})).unwrap();
    assert!(connect(&mut bad, "top", 0.15).is_err());
    assert_eq!(board(&bad)["traces"], json!([]));
}

#[test]
fn shared_plated_pins_preserve_the_physical_drill_findings() {
    use foilfern_mcp::tools::board_edit;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("alternates.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Primary" (layer "F.Cu") (at 10 10) (attr through_hole)
        (property "Reference" "U4" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" thru_hole circle (at 0 0) (size 2.25 2.25) (drill 1.5)
          (layers "*.Cu" "*.Mask") (net "DATA")))
      (footprint "Test:Alternate" (layer "F.Cu") (at 10 10) (attr through_hole)
        (property "Reference" "U7" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" thru_hole circle (at 0 0) (size 2.25 2.25) (drill 1.5)
          (layers "*.Cu" "*.Mask") (net "DATA"))))"#;
    fs::write(&pcb, source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "shared",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let before = board(&session);
    assert_eq!(before["air_wires"].as_array().unwrap().len(), 1);
    let trial = routing::routing_prepare(
        &mut session,
        serde_json::from_value(json!({"negotiated":true,"layers":["bottom"],"trace_width":0.2}))
            .unwrap(),
    )
    .unwrap()
    .result;
    let checks = &trial["validation"];
    assert_eq!(checks["acceptable"], true, "{checks}");
    assert_eq!(checks["after"]["unrouted"], 0);
    assert_eq!(
        checks["before"]["non_connectivity_errors"],
        checks["after"]["non_connectivity_errors"]
    );
    assert_eq!(trial["routing"]["effort"]["searches"], 0);
    routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":trial["candidate"]})).unwrap(),
    )
    .unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    assert_eq!(b["devices"], before["devices"]);
    assert_eq!(b["air_wires"], json!([]));
    assert_eq!(b["traces"].as_array().unwrap().len(), 1);
    assert_eq!(b["traces"][0]["layer"], "bot_cu");
    assert_eq!(b["vias"], json!([]));
    for (name, input) in [
        (
            "different",
            source.replacen("(net \"DATA\")", "(net \"OTHER\")", 1),
        ),
        ("drills", source.replacen("(drill 1.5)", "(drill 1.4)", 1)),
        (
            "diameters",
            source.replacen("(size 2.25 2.25)", "(size 2 2)", 1),
        ),
    ] {
        fs::write(&pcb, input).unwrap();
        let (mut bad, _) = create(
            dir.path(),
            name,
            json!({"kicad_board":pcb,"kicad_routing":"placement"}),
        )
        .unwrap();
        assert!(
            board_edit::trace_add(
                &mut bad,
                serde_json::from_value(json!({
                    "from":"U4.1","to":"U7.1","layer":"top","width":0.2
                }))
                .unwrap()
            )
            .is_err()
        );
        assert_eq!(board(&bad)["traces"], json!([]));
    }
}

fn pair_source(side: &str, y: i32) -> String {
    let connector = |name: &str, side: &str, x, y| {
        format!(
            r#"
       (footprint "Test:J" (layer "{side}.Cu") (at {x} {y}) (attr smd)
        (property "Reference" "{name}" (at 0 2 0) (layer "{side}.SilkS") (effects (font (size 1 1))))
        (pad "1" smd rect (at 0 0) (size 1.2 0.4) (layers "{side}.Cu" "{side}.Mask") (net "D+"))
        (pad "2" smd rect (at 0 1) (size 1.2 0.4) (layers "{side}.Cu" "{side}.Mask") (net "D-")))"#
        )
    };
    format!(
        r#"(kicad_pcb (version 20260206)
        (general (thickness 1.6)) (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
        (gr_rect (start 0 0) (end 25 16) (layer "Edge.Cuts"))
        {} {})"#,
        connector("J1", "F", 3, 5),
        connector("J2", side, 22, y)
    )
}

#[test]
fn shared_escape_trial_replays_an_off_grid_bga_exit_and_explains_a_blocked_one() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("escapes.kicad_pcb");
    let mut pads = String::new();
    for x in -1..=1 {
        for y in -1..=1 {
            let net = if x == 0 && y == 0 {
                "LINK".to_owned()
            } else {
                format!("PAD_{}", x * 3 + y + 5)
            };
            pads.push_str(&format!(r#"
                (pad "{}" smd circle (at {} {}) (size 0.3 0.3) (layers "F.Cu" "F.Mask") (net "{net}"))"#,x*3+y+5,x as f64*0.7,y as f64*0.7));
        }
    }
    fs::write(&pcb,format!(r#"(kicad_pcb (version 20260206)
        (general (thickness 1.6)) (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
        (gr_rect (start 0 0) (end 10 10) (layer "Edge.Cuts"))
        (footprint "Test:Grid" (layer "F.Cu") (at 5 5) (attr smd)
            (property "Reference" "U1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1)))){pads})
        (footprint "Test:Port" (layer "B.Cu") (at 8.5 8.5) (attr smd)
            (property "Reference" "J1" (at 0 2 0) (layer "B.SilkS") (effects (font (size 1 1))))
            (pad "1" smd circle (at 0 0) (size 0.3 0.3) (layers "B.Cu" "B.Mask") (net "LINK"))))"#)).unwrap();
    fs::write(pcb.with_extension("kicad_pro"),r#"{
      "net_settings":{"classes":[{"name":"Default","clearance":0.13}]},
      "board":{"design_settings":{"rules":{"min_clearance":0.13,"min_through_hole_diameter":0.2,"min_via_annular_width":0.1}}}
    }"#).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "escapes",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let options = json!({"grid_pitch":0.2,"trace_width":0.2,"via_size":0.4,"via_drill":0.2,"search_evidence":true});
    let mut impossible = options.clone();
    impossible["order"] = json!("joint_escapes");
    impossible["via_size"] = json!(0.6);
    let fail = routing::routing_prepare(&mut session, serde_json::from_value(impossible).unwrap())
        .unwrap()
        .result;
    let blocked = &fail["routing"]["escape_plans"][0];
    assert_eq!(blocked["state"], "no_sampled_site", "{fail}");
    assert!(!blocked["fixed_blockers"].as_array().unwrap().is_empty());
    assert_eq!(board(&session)["traces"], json!([]));
    let comparison = routing::prepare_comparison_job(
        &session,
        serde_json::from_value(json!({"options":options,"automatic":{"max_trials":3}})).unwrap(),
    )
    .unwrap();
    let trials = routing::run_comparison_job(comparison).unwrap();
    let results = routing::finish_comparison(&mut session, trials)
        .unwrap()
        .result;
    let attempts = results["automatic"]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 3, "{results}");
    assert_eq!(attempts[2]["order"], "joint_escapes");
    assert_eq!(attempts[2]["effort"]["escape_assignments"], 1);
    assert_eq!(attempts[2]["unrouted"], 0, "{results}");
    let applied = routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":results["recommended"]})).unwrap(),
    )
    .unwrap()
    .result;
    let report = &applied["routing"]["escape_plans"][0];
    assert_eq!(report["net_name"], "LINK");
    assert_eq!(report["state"], "routed");
    reopen(&mut session, path);
    let b = board(&session);
    assert_eq!(b["air_wires"], json!([]));
    assert_eq!(b["vias"].as_array().unwrap().len(), 1);
    assert!(violations(&mut session).is_empty());
    for axis in ["x", "y"] {
        assert_eq!(
            report["via_nm"][axis],
            (b["vias"][0]["position"][axis].as_f64().unwrap() * 1e6).round() as i64
        );
    }
}

#[test]
fn coupled_search_uses_two_verified_transitions_to_bypass_a_top_side_keepout() {
    verify_pair_bypass(false);
}

#[test]
fn staggered_crossover_reverses_the_lane_order_and_preserves_net_identity() {
    verify_pair_bypass(true);
}

fn verify_pair_bypass(crossed: bool) {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("bypass.kicad_pcb");
    let mut source = pair_source("F", if crossed { 5 } else { 8 }).replace(
        "(gr_rect",
        r#"
       (zone (net 0) (layer "F.Cu") (hatch edge 0.508)
            (keepout (tracks not_allowed)(vias not_allowed)(pads not_allowed)
             (copperpour not_allowed)(footprints allowed))
            (polygon (pts (xy 10 0)(xy 12 0)(xy 12 16)(xy 10 16))))
       (gr_rect"#,
    );
    if crossed {
        let start = source.rfind("J2").unwrap();
        let second = source[start..]
            .replace("D+", "TEMP")
            .replace("D-", "D+")
            .replace("TEMP", "D-");
        source.replace_range(start.., &second);
    }
    fs::write(&pcb, source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "bypass",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let mut args = json!({"pair_preferences":[{"nets":["D-","D+"],"gap":0.35}],
        "trace_width":0.25,"via_size":0.7,"via_drill":0.3,"optimize_vias":true,"pair_detours":false});
    let off = routing::routing_prepare(&mut session, serde_json::from_value(args.clone()).unwrap())
        .unwrap()
        .result;
    assert!(off["routing"]["pair_results"][0].get("coupled").is_none());
    args["pair_detours"] = json!(true);
    let response = routing::routing_prepare(&mut session, serde_json::from_value(args).unwrap())
        .unwrap()
        .result;
    let geo = &response["routing"]["pair_results"][0]["coupled"];
    assert_eq!(geo["detour"], true, "{response}");
    assert_eq!(response["routing"]["effort"]["pair_detours"], 1);
    let changes = geo["transitions"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(
        changes.iter().filter(|t| t["crossover"] == true).count(),
        usize::from(crossed),
        "{geo}"
    );
    assert_eq!(changes[0]["layers"], json!(["top_cu", "bot_cu"]));
    assert_eq!(changes[1]["layers"], json!(["bot_cu", "top_cu"]));
    assert!(geo.get("via_centers_nm").is_none());
    assert_eq!(response["validation"]["acceptable"], true);
    assert_eq!(board(&session)["vias"], json!([]));
    routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":response["candidate"]})).unwrap(),
    )
    .unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    assert!(violations(&mut session).is_empty());
    assert_eq!(b["air_wires"], json!([]));
    let holes = b["vias"].as_array().unwrap();
    assert_eq!(holes.len(), 4);
    for change in changes {
        for (i, key) in ["D-", "D+"].into_iter().enumerate() {
            let location = &change["centers_nm"][i];
            assert!(holes.iter().any(|v| v["net"] == key
                && ["x", "y"].iter().all(|&axis| location[axis]
                    == (v["position"][axis].as_f64().unwrap() * 1e6).round() as i64)));
        }
    }
}

#[test]
fn paired_layer_changes_preserve_via_centers_in_net_order_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("paired-vias.kicad_pcb");
    fs::write(&pcb, pair_source("B", 12)).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "transitions",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let trial = routing::routing_prepare(
        &mut session,
        serde_json::from_value(json!({
            "pair_preferences":[{"nets":["D-","D+"],"gap":0.35}],
            "trace_width":0.25, "via_size":0.7,"via_drill":0.3,"optimize_vias":true
        }))
        .unwrap(),
    )
    .unwrap()
    .result;
    let pair = &trial["routing"]["pair_results"][0];
    assert_eq!(pair["nets"], json!(["D-", "D+"]));
    assert_eq!(pair["coupled"]["skew_nm"], 0, "{trial}");
    assert_eq!(trial["validation"]["after"]["unrouted"], 0);
    assert_eq!(board(&session)["vias"], json!([]));
    routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":trial["candidate"]})).unwrap(),
    )
    .unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    assert_eq!(b["air_wires"], json!([]));
    assert!(violations(&mut session).is_empty());
    let vias = b["vias"].as_array().unwrap();
    assert_eq!(vias.len(), 2);
    for (i, key) in ["D-", "D+"].into_iter().enumerate() {
        let via = vias.iter().find(|v| v["net"] == key).unwrap();
        for axis in ["x", "y"] {
            let nm = (via["position"][axis].as_f64().unwrap() * 1e6).round() as i64;
            assert_eq!(pair["coupled"]["via_centers_nm"][i][axis], nm);
        }
        let layers = b["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["net"] == key)
            .map(|t| t["layer"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(layers, ["top_cu", "bot_cu"].into());
    }
}

#[test]
fn multipoint_pairs_report_only_the_main_section_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("chain.kicad_pcb");
    let mut source = pair_source("F", 8);
    source.pop();
    source.push_str(
        r#"
        (footprint "Test:J" (layer "F.Cu") (at 1.2 5) (attr smd)
        (property "Reference" "J3" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" smd rect (at 0 0) (size 0.6 0.4) (layers "F.Cu" "F.Mask") (net "D+"))
        (pad "2" smd rect (at 0 1) (size 0.6 0.4) (layers "F.Cu" "F.Mask") (net "D-"))))"#,
    );
    fs::write(&pcb, source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "chain",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let trial = routing::routing_prepare(
        &mut session,
        serde_json::from_value(json!({
            "pair_preferences":[{"nets":["D+","D-"],"gap":0.35}],"trace_width":0.25
        }))
        .unwrap(),
    )
    .unwrap()
    .result;
    let pair = &trial["routing"]["pair_results"][0];
    assert!(pair.get("coupled").is_none());
    let section = &pair["section"];
    assert_eq!(section["geometry"]["skew_nm"], 0, "{trial}");
    assert_eq!(section["ends_nm"].as_array().unwrap().len(), 2);
    assert_eq!(trial["validation"]["after"]["unrouted"], 0);
    routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":trial["candidate"]})).unwrap(),
    )
    .unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    assert_eq!(b["air_wires"], json!([]));
    let coord = |p: &Value, k: &str| (p["position"][k].as_f64().unwrap() * 1e6).round() as i64;
    for (lane, name) in ["D+", "D-"].into_iter().enumerate() {
        let mut length = 0;
        let mut strap = false;
        for t in b["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["net"] == name)
        {
            let a = &t["from"];
            let b = &t["to"];
            if [a, b]
                .iter()
                .any(|e| e["pad"].as_str().is_some_and(|s| s.starts_with("J3.")))
            {
                strap = true;
                continue;
            }
            let dx = coord(a, "x") - coord(b, "x");
            let dy = coord(a, "y") - coord(b, "y");
            length += (dx * dx + dy * dy).isqrt();
        }
        assert!(strap);
        assert_eq!(section["geometry"]["lengths_nm"][lane], length);
    }
}

#[test]
fn paired_preferences_report_fallback_and_replay_both_matched_paths() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("pair.kicad_pcb");
    let source = pair_source("F", 8);
    fs::write(&pcb, source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "pair",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let before = board(&session);
    assert_eq!(before["air_wires"].as_array().unwrap().len(), 2);
    let pref = json!({"nets":["D+","D-"],"gap":0.35});
    for invalid in [
        json!({"pair_preferences":[pref,pref]}),
        json!({"pair_preferences":[{"nets":["D+","D+"],"gap":0.3}]}),
        json!({"pair_preferences":[{"nets":["D+","D-"],"gap":0}]}),
        json!({"pair_preferences":[pref],"nets":["D+"]}),
    ] {
        assert!(
            routing::routing_prepare(&mut session, serde_json::from_value(invalid).unwrap())
                .is_err()
        );
    }
    let trial = routing::routing_prepare(
        &mut session,
        serde_json::from_value(json!({
            "pair_preferences":[{"nets":["D+","D-"],"gap":0.001}],"trace_width":0.25
        }))
        .unwrap(),
    )
    .unwrap()
    .result;
    let fallback = &trial["routing"]["pair_results"][0];
    assert_eq!(fallback["nets"], pref["nets"]);
    assert!(fallback.get("coupled").is_none());
    assert_eq!(trial["validation"]["after"]["unrouted"], 0);
    let job = routing::prepare_comparison_job(
        &session,
        serde_json::from_value(json!({
            "options":{"pair_preferences":[pref],"trace_width":0.25,"optimize_vias":true},
            "automatic":{"max_trials":2}
        }))
        .unwrap(),
    )
    .unwrap();
    let trials = routing::run_comparison_job(job).unwrap();
    let result = routing::finish_comparison(&mut session, trials)
        .unwrap()
        .result;
    assert_eq!(result["automatic"]["attempts"][0]["unmet_preferences"], 0);
    let pairs = &result["candidates"][0]["pair_results"];
    assert_eq!(pairs[0]["nets"], pref["nets"]);
    assert_eq!(pairs[0]["gap_nm"], 350_000);
    let coupled = &pairs[0]["coupled"];
    assert_eq!(coupled["skew_nm"], 0, "{pairs}");
    assert_eq!(coupled["layer"], "top_cu");
    assert!(coupled["trunk_nm"].as_i64().unwrap() > 16_000_000);
    assert_eq!(board(&session), before);
    let applied = routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":result["recommended"]})).unwrap(),
    )
    .unwrap()
    .result;
    assert_eq!(applied["routing"]["pair_results"], *pairs);
    reopen(&mut session, path);
    let saved = board(&session);
    assert_eq!(saved["air_wires"], json!([]));
    assert_eq!(saved["vias"], json!([]));
    assert!(violations(&mut session).is_empty());
    for (i, key) in ["D+", "D-"].into_iter().enumerate() {
        let length = saved["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["net"] == key)
            .map(|t| {
                // Reconstruct whole nanometers independently. Each
                // segment length is truncated before summing the run.
                let nm = |end: &str, axis: &str| {
                    (t[end]["position"][axis].as_f64().unwrap() * 1e6).round() as i128
                };
                let square = |axis: &str| (nm("to", axis) - nm("from", axis)).pow(2);
                (square("x") + square("y")).isqrt() as i64
            })
            .sum::<i64>();
        assert_eq!(coupled["lengths_nm"][i], length);
    }
}

#[test]
fn fresh_imports_route_equal_length_connections_in_geometric_order() {
    // Two symmetric trees with both intra-net and inter-net distance ties.
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("ties.kicad_pcb");
    let mut previous = None;
    for run in 0..3 {
        let mut source = String::from(
            r#"(kicad_pcb (version 20260206)
            (general (thickness 1.6))
            (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
            (gr_rect (start 0 0) (end 28 20) (layer "Edge.Cuts"))"#,
        );
        for k in 0..8 {
            let i = if run == 1 { 7 - k } else { k };
            let net = if i < 4 { "A" } else { "B" };
            let x = 4 + 6 * (i % 2) + 3 * (i / 4);
            let y = 4 + 6 * ((i % 4) / 2) + 3 * (i / 4);
            source.push_str(&format!(r#"
                (footprint "Test:Port" (layer "F.Cu") (at {x} {y}) (attr smd)
                (property "Reference" "J{i}" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
                (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "{net}")))"#));
        }
        source.push(')');
        fs::write(&pcb, source).unwrap();
        let (mut session, _) = create(
            dir.path(),
            &format!("ties{run}"),
            json!({"kicad_board":pcb,"kicad_routing":"placement"}),
        )
        .unwrap();
        let trial = routing::routing_prepare(
            &mut session,
            serde_json::from_value(json!({"negotiated":true,"grid_pitch":0.2,"trace_width":0.2}))
                .unwrap(),
        )
        .unwrap()
        .result;
        assert_eq!(trial["validation"]["after"]["unrouted"], 0, "{trial}");
        routing::routing_apply(
            &mut session,
            serde_json::from_value(json!({"candidate":trial["candidate"]})).unwrap(),
        )
        .unwrap();
        let b = board(&session);
        let mut geometry = b["traces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                let mut ends = [
                    t["from"]["position"].to_string(),
                    t["to"]["position"].to_string(),
                ];
                ends.sort();
                json!([t["net"], t["layer"], t["width"], ends]).to_string()
            })
            .chain(b["vias"].as_array().unwrap().iter().map(|v| {
                json!([
                    v["net"],
                    v["position"],
                    v["effective_size"],
                    v["effective_drill"]
                ])
                .to_string()
            }))
            .collect::<Vec<_>>();
        geometry.sort();
        assert!(!geometry.is_empty());
        if let Some(last) = &previous {
            assert_eq!(last, &geometry);
        }
        previous = Some(geometry);
    }
}

#[test]
fn numbered_drawing_layers_retain_graphics_without_one_error_per_stroke() {
    use foilfern_core::types::Layer;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("drawings.kicad_pcb");
    let artwork = r#"
      (fp_line (start 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (layer "User.9"))
      (fp_line (start -2 0) (end -1 0) (stroke (width 0.1) (type solid)) (layer "User.9"))
      (fp_circle (center 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (fill no) (layer "User.5"))
      (pad "0" thru_hole custom (at 0 4) (size 2 2) (drill 0.8) (layers "*.Cu" "*.Mask")
        (options (clearance outline) (anchor circle)) (primitives))
    "#;
    fs::write(
        &pcb,
        PCB.replace("(pad \"A\"", &format!("{artwork}(pad \"A\"")),
    )
    .unwrap();
    let mut session = Session::new();
    let out = project::project_create(
        &mut session,
        serde_json::from_value(json!({
            "name":"graphics","directory":dir.path().join("graphics"),
            "create_board":false,"kicad_board":pcb,"kicad_routing":"placement"
        }))
        .unwrap(),
    )
    .unwrap();
    let grouped = out
        .warnings
        .iter()
        .filter(|w| w.contains("User.9"))
        .collect::<Vec<_>>();
    assert_eq!(grouped.len(), 1, "{:?}", out.warnings);
    assert!(grouped[0].contains("User.5 (1)") && grouped[0].contains("User.9 (2)"));
    assert!(
        !out.warnings.iter().any(|w| w.contains("critical:")),
        "{:?}",
        out.warnings
    );
    reopen(&mut session, out.result["path"].clone());
    let p = session.project().unwrap().project();
    let footprints = p.boards()[0]
        .devices()
        .values()
        .map(|d| d.footprint(p.library()).unwrap());
    assert_eq!(
        footprints
            .clone()
            .flat_map(|f| f.polygons().iter())
            .filter(|p| p.layer() == Layer::BOARD_DOCUMENTATION)
            .count(),
        2
    );
    assert_eq!(
        footprints
            .flat_map(|f| f.circles().iter())
            .filter(|c| c.layer() == Layer::BOARD_DOCUMENTATION)
            .count(),
        1
    );
}

#[test]
fn mounting_holes_can_share_placeholders_but_electrical_parts_cannot() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("holes.kicad_pcb");
    let mount = |x| {
        format!(
            r#"
      (footprint "Mechanical:Hole" (layer "F.Cu") (at {x} 3)
        (property "Reference" "REF**" (at 0 2 0) (layer "F.SilkS") (hide yes) (effects (font (size 1 1))))
        (pad "" np_thru_hole circle (at 0 0) (size 3.2 3.2) (drill 3.2)
          (layers "*.Cu" "*.Mask")))"#
        )
    };
    let source = PCB
        .replace("J1", "H1")
        .replace("(gr_rect", &format!("{} {} (gr_rect", mount(6), mount(32)));
    fs::write(&pcb, &source).unwrap();
    let (mut session, path) = create(dir.path(), "mechanical", json!({"kicad_board":pcb})).unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    for name in ["H1", "H2", "H3", "NT1"] {
        assert!(
            b["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["designator"] == name),
            "{name}"
        );
    }
    assert_eq!(fs::read_to_string(&pcb).unwrap(), source);
    fs::write(&pcb, PCB.replace("NT1", "REF**").replace("J1", "REF**")).unwrap();
    assert!(
        matches!(create(dir.path(),"duplicate",json!({"kicad_board":pcb})),Err(msg) if msg.contains("Duplicate KiCad footprint reference"))
    );
}

#[test]
fn anonymous_board_only_contacts_and_unnumbered_lands_keep_their_copper() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("anonymous.kicad_pcb");
    let contact = |x, net| {
        format!(
            r#"
      (footprint "" (layer "B.Cu") (at {x} 3)
        (property "Reference" "" (at 0 2 0) (layer "B.SilkS") (hide yes) (effects (font (size 1 1))))
        (attr board_only exclude_from_pos_files exclude_from_bom)
        (pad "1" smd circle (at 0 0) (size 0.75 0.75) (layers "B.Cu" "B.Mask") (net "{net}")))"#
        )
    };
    let source = PCB
        .replace("J1", "PCB1")
        .replace(
            "(gr_rect",
            &format!("{} {} (gr_rect", contact(4, "LEFT"), contact(30, "RIGHT")),
        )
        .replace(
            r#"(pad "A" smd"#,
            r#"
         (pad "~" smd rect (at 0 6) (size 1 1) (layers "F.Cu" "F.Mask" "F.Paste"))
         (pad "~" smd rect (at 0 -6) (size 1 1) (layers "F.Cu" "F.Mask" "F.Paste"))
         (pad "A" smd"#,
        );
    fs::write(&pcb, &source).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "anonymous",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    let device = |name: &str| {
        b["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["designator"] == name)
            .unwrap()
    };
    for (name, net) in [("PCB2", "LEFT"), ("PCB3", "RIGHT")] {
        assert_eq!(device(name)["side"], "bottom");
        assert_eq!(device(name)["pads"][0]["net"], net);
    }
    let pads = device("PCB1")["pads"].as_array().unwrap();
    assert_eq!(pads.len(), 4);
    assert_eq!(pads.iter().filter(|p| p["net"].is_null()).count(), 2);
    assert_eq!(fs::read_to_string(&pcb).unwrap(), source);
    let invalid = source.replace(
        r#"(layers "F.Cu" "F.Mask" "F.Paste"))"#,
        r#"(layers "F.Cu" "F.Mask" "F.Paste") (net "LEFT"))"#,
    );
    fs::write(&pcb, invalid).unwrap();
    assert!(create(dir.path(), "connected", json!({"kicad_board":pcb})).is_err());
}

#[test]
fn automatic_comparison_prices_existing_plated_access_and_respects_explicit_costs() {
    // All three pairs cross. With two layers one pair must change sides.
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("crossings.kicad_pcb");
    let mut source = String::from(
        r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 20 20) (layer "Edge.Cuts"))
      (footprint "Test:Port" (layer "F.Cu") (at 0 0) (attr through_hole)
        (property "Reference" "J1" (at 10 2 0) (layer "F.SilkS") (effects (font (size 1 1))))"#,
    );
    for (i, (x, y, net)) in [
        (2, 1.1, "A"),
        (10, 1.1, "B"),
        (18, 1.1, "C"),
        (18, 18.9, "A"),
        (10, 18.9, "B"),
        (2, 18.9, "C"),
    ]
    .into_iter()
    .enumerate()
    {
        source.push_str(&format!(
            r#"
            (pad "{i}" thru_hole circle (at {x} {y}) (size 1.4 1.4) (drill 0.6)
            (layers "*.Cu" "*.Mask") (net "{net}"))"#
        ));
    }
    source.push_str("))");
    fs::write(&pcb, source).unwrap();
    let (mut session, _) = create(
        dir.path(),
        "crossings",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let before = board(&session);
    for explicit in [false, true] {
        let mut options =
            json!({"trace_width":0.2,"grid_pitch":0.2,"via_size":0.6,"via_drill":0.3});
        if explicit {
            options["via_cost"] = json!(3.0);
        }
        let job = routing::prepare_comparison_job(
            &session,
            serde_json::from_value(json!({"options":options,"automatic":{"max_trials":2}}))
                .unwrap(),
        )
        .unwrap();
        let data =
            routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
                .unwrap()
                .result;
        let attempts = data["automatic"]["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2, "{data}");
        assert_eq!(attempts[0]["unrouted"], 0, "{attempts:?}");
        assert_eq!(attempts[1]["optimize_vias"], true, "{attempts:?}");
        assert_eq!(attempts[0]["via_cost_mm"], 3.0);
        assert_eq!(
            attempts[1]["via_cost_mm"].as_f64().unwrap() > 3.0,
            !explicit
        );
        assert!(data["recommended"].is_string());
    }
    assert_eq!(board(&session), before);
}

#[test]
fn automatic_routing_fans_out_a_boxed_ground_land_to_the_opposite_pour() {
    // An ESD array's GND land sits between D+ and D- lands. On two layers
    // with ground on both, signal leads can cut it off the top pour; a via
    // into the bottom pour keeps it connected.
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("esd.kicad_pcb");
    let mut source = String::from(
        r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 22 12) (layer "Edge.Cuts"))
      (zone (net "GND") (layer "F.Cu") (connect_pads yes (clearance 0.2)) (min_thickness 0.2)
        (polygon (pts (xy 0 0) (xy 22 0) (xy 22 12) (xy 0 12))))
      (zone (net "GND") (layer "B.Cu") (connect_pads yes (clearance 0.2)) (min_thickness 0.2)
        (polygon (pts (xy 0 0) (xy 22 0) (xy 22 12) (xy 0 12))))
      (footprint "Test:Port" (layer "F.Cu") (at 2 6) (attr through_hole)
        (fp_text reference "J1" (at 0 -4) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))"#,
    );
    for (i, (y, net)) in [(-2.54, "VBUS"), (-0.95, "DP"), (0.95, "DM"), (2.54, "GND")]
        .into_iter()
        .enumerate()
    {
        source.push_str(&format!(
            r#"(pad "{}" thru_hole circle (at 0 {y}) (size 1.2 1.2) (drill 0.7) (layers "*.Cu" "*.Mask") (net "{net}"))"#,
            i + 1
        ));
    }
    source.push_str(
        r#")
      (footprint "Test:SOT236" (layer "F.Cu") (at 9 6) (attr smd)
        (fp_text reference "U3" (at 0 -3) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))"#,
    );
    for (name, x, y, net) in [
        ("1", -1.14, -0.95, "DP"),
        ("2", -1.14, 0.0, "GND"),
        ("3", -1.14, 0.95, "DM"),
        ("4", 1.14, 0.95, "DM"),
        ("5", 1.14, 0.0, "VBUS"),
        ("6", 1.14, -0.95, "DP"),
    ] {
        source.push_str(&format!(
            r#"(pad "{name}" smd rect (at {x} {y}) (size 1.1 0.55) (layers "F.Cu" "F.Mask") (net "{net}"))"#
        ));
    }
    source.push_str(
        r#")
      (footprint "Test:Load" (layer "F.Cu") (at 18 6) (attr smd)
        (fp_text reference "U1" (at 0 -3) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
        (pad "1" smd rect (at 0 -0.95) (size 1 0.5) (layers "F.Cu" "F.Mask") (net "DP"))
        (pad "2" smd rect (at 0 0.95) (size 1 0.5) (layers "F.Cu" "F.Mask") (net "DM"))
        (pad "3" smd rect (at 0 2.5) (size 1 0.5) (layers "F.Cu" "F.Mask") (net "GND"))
        (pad "4" smd rect (at 0 -2.5) (size 1 0.5) (layers "F.Cu" "F.Mask") (net "VBUS"))))"#,
    );
    fs::write(&pcb, source).unwrap();
    let (mut session, _) = create(
        dir.path(),
        "esd",
        json!({"kicad_board":pcb,"kicad_routing":"reroute"}),
    )
    .unwrap();
    let before = board(&session);
    assert_eq!(before["planes"].as_array().unwrap().len(), 2, "{before}");
    let compare = |session: &mut Session, automatic: Value| {
        let job = routing::prepare_comparison_job(
            session,
            serde_json::from_value(json!({"automatic":automatic,"options":{
                "trace_width":0.2,"via_size":0.6,"via_drill":0.3,"refill_passes":2,
                "critical_nets":["DP","DM"]}}))
            .unwrap(),
        )
        .unwrap();
        routing::finish_comparison(session, routing::run_comparison_job(job).unwrap())
            .unwrap()
            .result
    };
    // Requested fanout taps the boxed land before the first search.
    let fanned = compare(&mut session, json!({"plane_fanout":true,"max_trials":1}));
    let first = &fanned["automatic"]["attempts"][0];
    assert!(
        first["initial_plane_taps"].as_u64().unwrap_or(0) >= 1,
        "{first}"
    );
    // By default the comparison closes the board, fanning out after a
    // trial that cut the land off its pour.
    let result = compare(&mut session, json!({}));
    let recommended = result["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["candidate"] == result["recommended"])
        .unwrap_or_else(|| panic!("{result}"));
    assert_eq!(recommended["after"]["unrouted"], 0, "{recommended}");
    assert!(
        recommended.get("open_connections").is_none(),
        "{recommended}"
    );
    assert_eq!(board(&session), before);
}

#[test]
fn reroute_thermal_keeps_only_complete_same_land_arrays_and_no_old_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("arrays.kicad_pcb");
    let mut source = String::from(
        r#"(kicad_pcb (version 20260206)
        (general (thickness 1.6))
        (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
        (gr_rect (start 0 0) (end 18 12) (layer "Edge.Cuts"))
        (zone (net "GND") (layer "B.Cu") (connect_pads yes (clearance 0.3)) (min_thickness 0.2)
          (polygon (pts (xy 0 0) (xy 18 0) (xy 18 12) (xy 0 12))))
        (footprint "Test:Thermal" (layer "F.Cu") (at 4 5) (attr smd)
          (property "Reference" "U1" (at 0 3 0) (layer "F.SilkS") (effects (font (size 1 1))))
          (pad "1" smd rect (at 0 0 90) (size 3 1.4) (layers "F.Cu" "F.Mask") (net "GND"))
          (pad "2" smd circle (at 5 0) (size 3 3) (layers "F.Cu" "F.Mask") (net "GND"))
          (pad "3" smd rect (at 10 0) (size 3 2) (layers "F.Cu" "F.Mask") (net "VDD")))
        (segment (start 4 4.2) (end 9 5) (width 0.25) (layer "F.Cu") (net "GND"))"#,
    );
    // Two fully enclosed vias. The others respectively overhang, belong
    // to another net, straddle a round corner, are isolated or free.
    for (x, y) in [
        (4., 4.2),
        (4., 5.8),
        (4.5, 5.),
        (14., 5.),
        (10., 6.),
        (9., 5.),
        (16., 9.),
    ] {
        source.push_str(&format!(
            r#"(via (at {x} {y}) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net "GND"))"#
        ));
    }
    source.push(')');
    fs::write(&pcb, source).unwrap();
    for (mode, expected) in [
        ("preserve", 7),
        ("reroute", 0),
        ("placement", 0),
        ("reroute_thermal", 2),
    ] {
        let (mut session, path) = create(
            dir.path(),
            mode,
            json!({"kicad_board":pcb,"kicad_routing":mode}),
        )
        .unwrap();
        reopen(&mut session, path);
        let b = board(&session);
        assert_eq!(
            b["planes"].as_array().unwrap().len(),
            usize::from(mode != "placement")
        );
        let vias = b["vias"].as_array().unwrap();
        assert_eq!(vias.len(), expected, "{mode}");
        let traces = b["traces"].as_array().unwrap();
        match mode {
            "reroute_thermal" => {
                let mut ys = vec![];
                for v in vias {
                    assert_eq!(v["net"], "GND");
                    assert_eq!(v["effective_size"], 0.6);
                    assert_eq!(v["effective_drill"], 0.3);
                    assert_eq!(v["position"]["x"], 4.0);
                    ys.push((v["position"]["y"].as_f64().unwrap() * 1000.).round() as i32);
                }
                ys.sort();
                assert_eq!(ys, [-5800, -4200]);
                assert_eq!(traces.len(), 2);
                for t in traces {
                    assert!(["from", "to"].iter().any(|k| t[*k]["pad"] == "U1.1"));
                }
            }
            "preserve" => assert!(traces.iter().any(|t| t["width"] == 0.25)),
            _ => assert!(traces.is_empty()),
        }
    }
}

#[test]
fn automatic_plane_launch_clears_the_row_and_remains_after_via_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("fingers.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
        (general (thickness 1.6))
        (layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (6 "In2.Cu" signal) (2 "B.Cu" signal))
        (gr_rect (start 0 0) (end 18 12) (layer "Edge.Cuts"))
        (zone (net "GND") (layer "In1.Cu") (connect_pads yes (clearance 0.3)) (min_thickness 0.2)
          (polygon (pts (xy 0 0) (xy 18 0) (xy 18 12) (xy 0 12))))
        (footprint "Test:J" (layer "F.Cu") (at 4 5) (attr smd)
          (property "Reference" "J1" (at 0 3 0) (layer "F.SilkS") (effects (font (size 1 1))))
          (pad "1" smd rect (at 0 0) (size 0.3 1.9) (layers "F.Cu" "F.Mask") (net "A"))
          (pad "2" smd rect (at 0.5 0) (size 0.3 1.9) (layers "F.Cu" "F.Mask") (net "GND"))
          (pad "3" smd rect (at 1.0 0) (size 0.3 1.9) (layers "F.Cu" "F.Mask") (net "B"))
          (pad "4" smd rect (at 1.5 0) (size 0.3 1.9) (layers "F.Cu" "F.Mask") (net "C"))
          (pad "5" thru_hole circle (at 10 0) (size 1.5 1.5) (drill 0.5) (layers "*.Cu" "*.Mask") (net "GND"))))"#;
    fs::write(&pcb, source).unwrap();
    let pro = json!({"net_settings":{"classes":[
        {"name":"Default","clearance":0.127,"track_width":0.3,"via_drill":0.2,"via_diameter":0.42},
        {"name":"Power","clearance":0.127,"track_width":0.5,"via_drill":0.2,"via_diameter":0.42}],
        "netclass_patterns":[{"netclass":"Power","pattern":"GND"}]},
        "board":{"design_settings":{"rules":{"min_track_width":0.127,"min_via_annular_width":0.1,"min_clearance":0.127}}}});
    fs::write(pcb.with_extension("kicad_pro"), pro.to_string()).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "fingers",
        json!({"kicad_board":pcb,"kicad_routing":"reroute_thermal"}),
    )
    .unwrap();
    reopen(&mut session, path.clone());
    let initial = board(&session);
    let job = routing::prepare_comparison_job(
        &session,
        serde_json::from_value(json!({"automatic":{"max_trials":2}})).unwrap(),
    )
    .unwrap();
    let data = routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
        .unwrap()
        .result;
    let attempts = data["automatic"]["attempts"].as_array().unwrap();
    assert_eq!(data["automatic"]["inferred"]["max_neck_length_mm"], 1.337);
    assert_eq!(attempts.len(), 2, "{data}");
    assert_eq!(attempts[0]["optimize_vias"], false);
    assert_eq!(attempts[1]["optimize_vias"], true);
    for a in attempts {
        assert_eq!(a["initial_plane_taps"], 1);
        assert_eq!(a["unrouted"], 0);
        assert_eq!(a["new_errors"], 0);
    }
    assert_eq!(board(&session), initial);
    routing::routing_apply(
        &mut session,
        serde_json::from_value(json!({"candidate":data["recommended"]})).unwrap(),
    )
    .unwrap();
    reopen(&mut session, path);
    let saved = board(&session);
    assert_eq!(saved["air_wires"], json!([]));
    assert_eq!(saved["vias"].as_array().unwrap().len(), 1);
    assert_eq!(saved["traces"].as_array().unwrap().len(), 1);
    assert_eq!(saved["traces"][0]["width"], 0.375);
    assert_eq!(saved["traces"][0]["net"], "GND");
}

#[test]
fn retained_surface_pours_probe_only_enabled_thermal_contacts() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("surface.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
        (general (thickness 1.6))
        (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
        (gr_rect (start 0 0) (end 18 12) (layer "Edge.Cuts"))
        (zone (net "PWR") (layer "F.Cu") (connect_pads (clearance 0.25)) (min_thickness 0.2)
          (fill yes (thermal_gap 0.3) (thermal_bridge_width 0.3))
          (polygon (pts (xy 0 0) (xy 12 0) (xy 12 12) (xy 0 12))))
        (zone (net "GND") (layer "B.Cu") (connect_pads yes (clearance 0.25)) (min_thickness 0.2)
          (polygon (pts (xy 0 0) (xy 18 0) (xy 18 12) (xy 0 12))))
        (footprint "Test:J" (layer "F.Cu") (at 4 5) (attr smd)
          (property "Reference" "J1" (at 0 3 0) (layer "F.SilkS") (effects (font (size 1 1))))
          (pad "1" smd rect (at 0 0) (size 1.2 1.3) (layers "F.Cu" "F.Mask") (net "PWR"))
          (pad "2" smd rect (at 0 3) (size 0.6 0.5) (layers "F.Cu" "F.Mask") (net "SIG"))
          (pad "3" smd rect (at 10 3) (size 0.6 0.5) (layers "F.Cu" "F.Mask") (net "SIG"))
          (pad "4" thru_hole circle (at 10 0) (size 1.5 1.5) (drill 0.5) (layers "*.Cu" "*.Mask") (net "GND"))
          (pad "5" smd rect (at 5 0) (size 0.8 1.5) (layers "F.Cu" "F.Mask") (net "PWR"))))"#;
    fs::write(&pcb, source).unwrap();
    for (name, severity, adapt, minimum, expected) in [
        ("guard", "error", true, 2, true),
        ("disabled", "error", false, 2, false),
        ("off", "ignore", true, 2, false),
        ("zero", "error", true, 0, false),
    ] {
        let pro = json!({"net_settings":{"classes":[{"name":"Default","clearance":0.127,"track_width":0.15,"via_drill":0.35,"via_diameter":0.6}]},
            "board":{"design_settings":{"rule_severities":{"starved_thermal":severity},
            "rules":{"min_resolved_spokes":minimum,"min_track_width":0.15,"min_clearance":0.127}}}});
        fs::write(pcb.with_extension("kicad_pro"), pro.to_string()).unwrap();
        let (mut session, path) = create(
            dir.path(),
            name,
            json!({"kicad_board":pcb,"kicad_routing":"reroute_thermal"}),
        )
        .unwrap();
        reopen(&mut session, path);
        let before = board(&session);
        let job = routing::prepare_comparison_job(
            &session,
            serde_json::from_value(json!({"automatic":{"max_trials":1,"adapt":adapt}})).unwrap(),
        )
        .unwrap();
        let data =
            routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
                .unwrap()
                .result;
        let review = &data["automatic"]["attempts"][0]["thermal_relief"];
        assert_eq!(review.is_object(), expected, "{name} {data}");
        if expected {
            assert_eq!(review["minimum_spokes"], 2);
            assert_eq!(review["supported_on_input"], 2);
            assert_eq!(review["unresolved"], 0);
            assert_eq!(data["candidates"][0]["thermal_relief"], *review);
        }
        assert_eq!(board(&session), before);
    }
}
#[test]
fn automatic_setup_follows_geometry_and_preserves_explicit_requests() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("dense.kicad_pcb");
    let mut source = String::from(
        r#"(kicad_pcb (version 20260206)
        (general (thickness 1.6))
        (layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (6 "In2.Cu" signal) (2 "B.Cu" signal))
        (gr_rect (start 0 0) (end 18 12) (layer "Edge.Cuts"))
        (zone (net "GND") (layer "In1.Cu")
          (connect_pads yes (clearance 0.3)) (min_thickness 0.2)
          (polygon (pts (xy 0 0) (xy 18 0) (xy 18 12) (xy 0 12))))"#,
    );
    for (name, x) in [("J1", 3), ("J2", 15)] {
        source.push_str(&format!(r#"
        (footprint "Test:J" (layer "F.Cu") (at {x} 5) (attr smd)
        (property "Reference" "{name}" (at 0 3 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" smd rect (at 0 0) (size 0.7 0.24) (layers "F.Cu" "F.Mask") (net "USB_DP"))
        (pad "2" smd rect (at 0 0.5) (size 0.7 0.24) (layers "F.Cu" "F.Mask") (net "USB_DM"))
        (pad "3" smd rect (at 0 1.0) (size 0.7 0.24) (layers "F.Cu" "F.Mask") (net "LED+"))
        (pad "4" smd rect (at 0 1.5) (size 0.7 0.24) (layers "F.Cu" "F.Mask") (net "LED-"))
        (pad "5" thru_hole circle (at 0 -2) (size 1.4 1.4) (drill 0.5) (layers "*.Cu" "*.Mask") (net "GND")))"#));
    }
    source.push(')');
    fs::write(&pcb, source).unwrap();
    fs::write(
        pcb.with_extension("kicad_pro"),
        r#"{
      "net_settings":{"classes":[{"name":"Default","clearance":0.15,"track_width":0.2,
        "via_drill":0.3,"via_diameter":0.6,"diff_pair_gap":0.24}]},
      "board":{"design_settings":{"rules":{"min_copper_edge_clearance":0.4,"min_clearance":0.15,
          "min_connection":0.2,"min_track_width":0.15,"min_via_annular_width":0.15}}}
    }"#,
    )
    .unwrap();
    let (mut session, path) = create(
        dir.path(),
        "dense",
        json!({"kicad_board":pcb,"kicad_routing":"reroute"}),
    )
    .unwrap();
    reopen(&mut session, path);
    let initial = board(&session);
    let compare = |session: &mut Session, opts: Value, automatic: Value| {
        let job = routing::prepare_comparison_job(
            session,
            serde_json::from_value(json!({"options":opts,"automatic":automatic})).unwrap(),
        )
        .unwrap();
        let data = routing::finish_comparison(session, routing::run_comparison_job(job).unwrap())
            .unwrap()
            .result;
        let candidate = &data["candidates"][0]["candidate"];
        let preview = routing::routing_preview(
            session,
            serde_json::from_value(json!({"candidate":candidate})).unwrap(),
        )
        .unwrap()
        .result;
        (data, preview["request"].clone())
    };
    let (data, request) = compare(&mut session, json!({}), json!({}));
    let inference = &data["automatic"]["inferred"];
    assert_eq!(inference["reference_net"], "GND", "{data}");
    assert_eq!(inference["pairs"], json!([["USB_DP", "USB_DM"]]));
    assert_eq!(inference["neck_down_mm"], 0.15);
    assert_eq!(inference["connection_width_mm"], 0.2);
    assert_eq!(request["pair_preferences"][0]["gap"], 240_000);
    assert_eq!(request["negotiated"], true);
    assert_eq!(request["layers"].as_array().unwrap().len(), 4);
    assert_eq!(request["critical_nets"].as_array().unwrap().len(), 2);
    assert!(data["recommended"].is_string());
    assert_eq!(data["automatic"]["attempts"].as_array().unwrap().len(), 1);
    let (manual, request) = compare(
        &mut session,
        json!({"trace_width":0.18,"negotiated":false,"layers":["top"]}),
        json!({"max_trials":1}),
    );
    assert!(manual["automatic"].get("inferred").is_none());
    assert_eq!(request["trace_width"], 180_000);
    assert_eq!(request["layers"], json!(["top_cu"]));
    assert_ne!(request["negotiated"], true);
    let (disabled, _) = compare(
        &mut session,
        json!({}),
        json!({"adapt":false,"max_trials":1}),
    );
    assert!(disabled["automatic"].get("inferred").is_none());
    let (local, _) = compare(
        &mut session,
        json!({"nets":["LED+"]}),
        json!({"max_trials":1}),
    );
    assert!(local["automatic"].get("inferred").is_none());
    assert_eq!(board(&session), initial);

    // Finished copper, like a printed antenna with its feed, is an obstacle.
    // A partly routed net shows that routing has begun.
    let trace = |session: &mut Session, from: &str, to: Value| {
        foilfern_mcp::tools::board_edit::trace_add(
            session,
            serde_json::from_value(json!({"from":from,"to":to,"layer":"top","width":0.2})).unwrap(),
        )
        .unwrap();
    };
    trace(&mut session, "J1.4", json!("J2.4"));
    let (kept, request) = compare(&mut session, json!({}), json!({"max_trials":1}));
    assert_eq!(kept["automatic"]["inferred"]["reference_net"], "GND");
    assert_eq!(request["negotiated"], true);
    let pad = initial["devices"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|d| d["pads"].as_array().unwrap())
        .find(|pad| pad["pad"] == "J1.3")
        .unwrap();
    let mut end = pad["position"].clone();
    end["x"] = json!(end["x"].as_f64().unwrap() + 2.0);
    trace(&mut session, "J1.3", end);
    let (begun, _) = compare(&mut session, json!({}), json!({"max_trials":1}));
    assert!(begun["automatic"].get("inferred").is_none());
}

#[test]
fn automatic_comparison_samples_fewer_vias_within_the_detour_budget() {
    // Three crossing surface pairs on two layers need layer changes.
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("surface.kicad_pcb");
    let mut source = String::from(
        r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 20 20) (layer "Edge.Cuts"))
      (footprint "Test:Lands" (layer "F.Cu") (at 0 0) (attr smd)
        (property "Reference" "U1" (at 10 10 0) (layer "F.SilkS") (effects (font (size 1 1))))"#,
    );
    for (i, (x, y, net)) in [
        (2, 1.5, "A"),
        (10, 1.5, "B"),
        (18, 1.5, "C"),
        (18, 18.5, "A"),
        (10, 18.5, "B"),
        (2, 18.5, "C"),
    ]
    .into_iter()
    .enumerate()
    {
        source.push_str(&format!(
            r#"
            (pad "{i}" smd rect (at {x} {y}) (size 1.2 1.2) (layers "F.Cu" "F.Mask") (net "{net}"))"#
        ));
    }
    source.push_str("))");
    fs::write(&pcb, source).unwrap();
    let (mut session, _) = create(
        dir.path(),
        "surface",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let before = board(&session);
    for explicit in [false, true] {
        let mut options =
            json!({"trace_width":0.2,"grid_pitch":0.2,"via_size":0.6,"via_drill":0.3});
        if explicit {
            options["via_cost"] = json!(3.0);
        }
        let job = routing::prepare_comparison_job(
            &session,
            serde_json::from_value(json!({"options":options,"automatic":{}})).unwrap(),
        )
        .unwrap();
        let data =
            routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
                .unwrap()
                .result;
        let attempts = data["automatic"]["attempts"].as_array().unwrap();
        assert_eq!(attempts[0]["unrouted"], 0, "{attempts:?}");
        assert!(attempts[0]["added"]["vias"].as_u64().unwrap() > 0);
        assert_eq!(attempts[1]["optimize_vias"], true, "{attempts:?}");
        if explicit {
            assert_eq!(attempts.len(), 2, "{attempts:?}");
        } else {
            assert!(attempts.len() > 2, "{attempts:?}");
            assert_eq!(attempts[2]["order"], "constrained_first");
            assert_eq!(attempts[2]["optimize_vias"], true);
            assert_eq!(attempts[2]["via_cost_mm"], 6.0);
            let base = attempts[0]["added"]["length_mm"]
                .as_object()
                .unwrap()
                .values()
                .map(|v| v.as_f64().unwrap())
                .sum::<f64>();
            let fewest = attempts
                .iter()
                .filter(|a| a["excessive_detour"] != true && a["acceptable"] == true)
                .map(|a| a["added"]["vias"].as_u64().unwrap())
                .min()
                .unwrap();
            let recommended = data["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["candidate"] == data["recommended"])
                .unwrap();
            assert_eq!(recommended["vias"].as_u64().unwrap(), fewest, "{data}");
            assert!(recommended["trace_length_mm"].as_f64().unwrap() <= base * 1.05 + 1.0);
        }
        assert!(data["recommended"].is_string());
    }

    // Several slots return labeled alternatives of the via/length tradeoff.
    let job = routing::prepare_comparison_job(
        &session,
        serde_json::from_value(json!({
            "options":{"trace_width":0.2,"grid_pitch":0.2,"via_size":0.6,"via_drill":0.3},
            "automatic":{"keep":3,"max_trials":8}
        }))
        .unwrap(),
    )
    .unwrap();
    let data = routing::finish_comparison(&mut session, routing::run_comparison_job(job).unwrap())
        .unwrap()
        .result;
    let attempts = data["automatic"]["attempts"].as_array().unwrap();
    assert_eq!(attempts[1]["order"], "constrained_first", "{attempts:?}");
    let candidates = data["candidates"].as_array().unwrap();
    assert!((2..=3).contains(&candidates.len()), "{data}");
    assert_eq!(candidates[0]["candidate"], data["recommended"]);
    assert!(candidates[0].get("excessive_detour").is_none());
    let role = |name: &str| {
        candidates
            .iter()
            .find(|c| c["tradeoff"].as_array().unwrap().iter().any(|r| r == name))
            .unwrap_or_else(|| panic!("no {name} candidate in {data}"))
    };
    let length = |c: &Value| c["trace_length_mm"].as_f64().unwrap();
    let vias = |c: &Value| c["vias"].as_u64().unwrap();
    let shortest = role("shortest");
    let fewest = role("fewest_vias");
    assert!(candidates.iter().all(|c| length(shortest) <= length(c)));
    assert!(candidates.iter().all(|c| vias(fewest) <= vias(c)));
    assert!(
        candidates
            .iter()
            .all(|c| !c["tradeoff"].as_array().unwrap().is_empty())
    );
    assert_eq!(board(&session), before);
}

#[test]
fn legend_search_estimates_the_extent_of_pad_only_footprints() {
    // Imported footprints often have no courtyard or package outline.
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("lands.kicad_pcb");
    fs::write(
        &pcb,
        r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts"))
      (footprint "Test:Lands" (layer "F.Cu") (at 10 10) (attr smd)
        (fp_text reference "U1" (at 0 -2) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
        (pad "1" smd rect (at -2 0) (size 1.2 1.2) (layers "F.Cu" "F.Mask"))
        (pad "2" smd rect (at 2 0) (size 1.2 1.2) (layers "F.Cu" "F.Mask")))
      (footprint "Test:Lands" (layer "F.Cu") (at 20 10) (attr smd)
        (fp_text reference "U2" (at 0 -2) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
        (pad "1" smd rect (at -2 0) (size 1.2 1.2) (layers "F.Cu" "F.Mask"))
        (pad "2" smd rect (at 2 0) (size 1.2 1.2) (layers "F.Cu" "F.Mask"))))"#,
    )
    .unwrap();
    let (mut session, _) = create(
        dir.path(),
        "lands",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let texts = foilfern_mcp::tools::board_edit::board_legend_list(
        &session,
        serde_json::from_value(json!({})).unwrap(),
    )
    .unwrap()
    .result;
    let target = texts["texts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["rendered_text"] == "U1")
        .unwrap_or_else(|| panic!("{texts}"))["target"]
        .clone();
    // The body between U2's lands is occupied; free board space is clear.
    // KiCad Y points down, so U2 lands at (20, -10).
    let doc = json!({"version":1,"include_images":false,"board_layout":{"legend_placements":[
        {"target":target,"candidates":[{"position":{"x":20,"y":-10}},{"position":{"x":15,"y":-17}}]}]}});
    let out =
        foilfern_mcp::tools::design::preview(&mut session, serde_json::from_value(doc).unwrap())
            .unwrap();
    let report = &out.result["board_layout"]["legend_placements"][0];
    let mut estimated: Vec<_> = report["estimated_courtyards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    estimated.sort_unstable();
    assert_eq!(estimated, ["U1", "U2"], "{report}");
    assert_eq!(report["unknown_designators"], json!([]));
    let attempts = report["attempts"].as_array().unwrap();
    assert!(
        attempts[0]["blocked_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "courtyard_overlap"),
        "{attempts:?}"
    );
    assert_eq!(report["applicable"], true, "{report}");
    assert!(
        attempts.last().unwrap()["blocked_by"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !out.warnings
            .iter()
            .any(|w| w.contains("unknown_device_geometry"))
    );
}

#[test]
fn inner_tracks_see_the_full_unconnected_plated_land_after_import() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("inner.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (6 "In2.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Spacer" (layer "F.Cu") (at 10 10) (attr through_hole)
        (property "Reference" "SP1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" thru_hole circle (at 0 0) (size 6 6) (drill 3.7)
          (layers "*.Cu" "*.Mask") (net "unconnected-(SP1-Pad1)"))
        (pad "2" smd rect (at 8 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "DATA")))
      (segment (start 7.5 6) (end 7.5 14) (width 0.2) (layer "In2.Cu") (net "DATA")))"#;
    for (name, x, clashes) in [("annulus", "7.5", true), ("outside", "6.0", false)] {
        fs::write(&pcb, source.replace("7.5", x)).unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        assert!(
            !session.project().unwrap().project().boards()[0]
                .design_rules()
                .pad_inner_auto_annular_ring()
        );
        assert_eq!(!violations(&mut session).is_empty(), clashes, "{name}");
    }
}

#[test]
fn copper_text_is_fixed_geometry_on_each_face_after_placement_import() {
    use foilfern_core::types::Layer;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("ink.kicad_pcb");
    let artwork = r#"
    (title_block (rev "ON"))
    (gr_text "VCC ${REVISION}" (at 14.5 10 0) (layer "F.Cu")
      (effects (font (size 2.032 1.524) (thickness 0.3048))))
    (gr_text "VCC ON" (at 14.5 10 90) (layer "B.Cu")
      (effects (font (size 2.032 1.524) (thickness 0.3048)) (justify mirror)))
    "#;
    fs::write(&pcb, PCB.replace("(gr_rect", &format!("{artwork}(gr_rect"))).unwrap();
    let (mut session, path) = create(
        dir.path(),
        "ink",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    reopen(&mut session, path);
    let b = &session.project().unwrap().project().boards()[0];
    // KiCad 10 TransformTextToPolySet, error tolerance 0.5 um. The back
    // uses the same lettering, reflected about its anchor then rotated.
    for (layer, expected) in [
        (
            Layer::TOP_COPPER,
            [-4_361_536, -1_076_591, 4_143_829, 1_260_209],
        ),
        (
            Layer::BOT_COPPER,
            [-1_260_209, -4_143_829, 1_076_591, 4_361_536],
        ),
    ] {
        let polygons = b
            .polygons()
            .values()
            .filter(|p| p.layer() == layer)
            .collect::<Vec<_>>();
        assert!(!polygons.is_empty());
        assert!(
            polygons
                .iter()
                .all(|p| p.locked() && p.is_filled() && p.path().is_closed())
        );
        let mut bounds = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for v in polygons.iter().flat_map(|p| p.path().vertices()) {
            let x = v.pos.x.to_nm() - 14_500_000;
            let y = v.pos.y.to_nm() + 10_000_000;
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x),
                bounds[3].max(y),
            ];
        }
        for (actual, reference) in bounds.into_iter().zip(expected) {
            assert!(actual.abs_diff(reference) <= 1500, "{layer:?} {bounds:?}");
        }
    }
    // A trace under a copper label must not survive as a clean crossing.
    let (mut routed, _) = create(dir.path(), "cross", json!({"kicad_board":pcb})).unwrap();
    assert!(!violations(&mut routed).is_empty());
    let unresolved = PCB
        .replace("(gr_rect", &format!("{artwork}(gr_rect"))
        .replace("${REVISION}", "${UNKNOWN}");
    fs::write(&pcb, unresolved).unwrap();
    assert!(
        matches!(create(dir.path(),"unknown",json!({"kicad_board":pcb})),Err(msg) if msg.contains("Unresolved field"))
    );
}

#[test]
fn preset_checks_finished_plated_slot_length_separately_from_width() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("slots.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Shield" (layer "F.Cu") (at 10 10) (attr through_hole)
        (property "Reference" "J1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" thru_hole oval (at 0 0) (size 1.2 2) (drill oval 0.6 1.2)
          (layers "*.Cu" "*.Mask") (net "GND"))
        (pad "2" thru_hole oval (at 4 0) (size 1.2 2) (drill oval 0.6 1.1)
          (layers "*.Cu" "*.Mask") (net "GND"))))"#;
    fs::write(&pcb, source).unwrap();
    let (mut session, _) = create(dir.path(), "slots", json!({"kicad_board":pcb})).unwrap();
    let out = foilfern_mcp::tools::design_rules::set(
        &mut session,
        serde_json::from_value(json!({"profile":"jlcpcb_2layer_standard"})).unwrap(),
    )
    .unwrap();
    let report = &out.result["applied_profile"];
    assert_eq!(report["plated_slots"], 2);
    let list = report["slot_review"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["component"], "J1");
    assert_eq!(list[0]["length_mm"], 1.1);
    assert_eq!(list[0]["min_length_mm"], 1.2);
}

#[test]
fn mixed_chamfer_and_rounding_retain_the_correct_corners_on_both_faces() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("corners.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Corners" (layer "F.Cu") (at 10 10) (attr smd)
        (property "Reference" "U1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" smd roundrect (at 0 0 90) (size 0.2 0.5)
          (layers "F.Cu" "F.Mask") (roundrect_rratio 0.25)
          (chamfer_ratio 0.2) (chamfer top_left) (net "DATA"))))"#;
    for (name, side, x) in [("front", "F.", -1.), ("back", "B.", 1.)] {
        let (prefix, footprint) = source.split_once("(footprint").unwrap();
        fs::write(
            &pcb,
            format!("{prefix}(footprint{}", footprint.replace("F.", side)),
        )
        .unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        let b = board(&session);
        let pad = &b["devices"][0]["pads"][0];
        let outline = pad["custom_outline"].as_array().unwrap();
        assert_eq!(
            outline.iter().filter(|v| v["arc_deg"] == -90.0).count(),
            3,
            "{pad}"
        );
        assert!(outline.contains(&json!({"x":x*0.06,"y":0.25})), "{pad}");
        assert!(outline.contains(&json!({"x":x*0.1,"y":0.21})), "{pad}");
    }
}

#[test]
fn thermal_land_and_its_plated_pin_share_one_native_connection() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("thermal.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Thermal" (layer "F.Cu") (at 10 10) (attr smd)
        (property "Reference" "U3" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "57" smd rect (at 0 0) (size 3.2 3.2) (layers "F.Cu" "F.Mask") (net "GND"))
        (pad "57" thru_hole circle (at 0 0) (size 0.6 0.6) (drill 0.35)
          (layers "*.Cu" "*.Mask") (net "GND"))))"#;
    for (name, side, layer, alias) in [
        ("front", "F.", "top_cu", "top"),
        ("back", "B.", "bot_cu", "bottom"),
    ] {
        let (prefix, footprint) = source.split_once("(footprint").unwrap();
        fs::write(
            &pcb,
            format!("{prefix}(footprint{}", footprint.replace("F.", side)),
        )
        .unwrap();
        let (mut session, path) = create(
            dir.path(),
            name,
            json!({"kicad_board":pcb, "kicad_routing":"placement"}),
        )
        .unwrap();
        let before = board(&session);
        assert_eq!(before["air_wires"].as_array().unwrap().len(), 1);
        let prepare = |s: &mut Session, layer: &str| {
            routing::routing_prepare(
                s,
                serde_json::from_value(json!({"nets":["GND"],"trace_width":0.2,"layers":[layer]}))
                    .unwrap(),
            )
            .unwrap()
            .result
        };
        let other = if alias == "top" { "bottom" } else { "top" };
        let denied = prepare(&mut session, other);
        assert_eq!(denied["validation"]["after"]["unrouted"], 1);
        let plan = prepare(&mut session, alias);
        assert_eq!(plan["validation"]["after"]["unrouted"], 0, "{plan}");
        assert_eq!(plan["validation"]["acceptable"], true);
        assert_eq!(board(&session), before);
        routing::routing_apply(
            &mut session,
            serde_json::from_value(json!({"candidate":plan["candidate"]})).unwrap(),
        )
        .unwrap();
        reopen(&mut session, path);
        let b = board(&session);
        assert_eq!(b["air_wires"], json!([]));
        assert_eq!(b["vias"], json!([]));
        let links = b["traces"].as_array().unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["layer"], layer);
        assert_eq!(links[0]["from"]["position"], links[0]["to"]["position"]);
        assert_ne!(links[0]["from"]["pad_uuid"], links[0]["to"]["pad_uuid"]);
    }
}

#[test]
fn mirrored_pad_primitives_reach_the_correct_neighbour_after_reopening() {
    // Triangle points east in the KiCad board. The challenge pad touches
    // the tip only if the asymmetric pad was reflected exactly once.
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("mirrored.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 24 20) (layer "Edge.Cuts"))
      (footprint "Test:Point" (layer "B.Cu") (at 10 10) (attr smd)
        (property "Reference" "JP1" (at 0 2 0) (layer "B.SilkS") (effects (font (size 1 1))))
        (pad "1" smd custom (at 1 0) (size 0.4 0.4) (layers "B.Cu" "B.Mask")
          (net "LEFT") (options (clearance outline) (anchor rect))
          (primitives (gr_poly (pts (xy -0.3 -0.6) (xy 1.5 0) (xy -0.3 0.6))
            (width 0) (fill yes))))
        (pad "2" smd circle (at 2.45 0) (size 0.2 0.2) (layers "B.Cu" "B.Mask") (net "RIGHT"))))"#;
    for (name, x, touches) in [("tip", "2.45", true), ("base", "-0.45", false)] {
        fs::write(&pcb, source.replace("2.45", x)).unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        let b = board(&session);
        let pad = b["devices"][0]["pads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "1")
            .unwrap();
        assert_eq!(pad["position"], json!({"x":11.0,"y":-10.0}));
        assert_eq!(pad["shape"], "custom");
        let outline = pad["custom_outline"].as_array().unwrap();
        assert!(outline.iter().any(|pt| pt["x"] == -1.5), "{outline:?}");
        assert_eq!(!violations(&mut session).is_empty(), touches, "{name}");
    }
}

#[test]
fn standalone_copper_and_verified_net_tie_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("input.kicad_pcb");
    fs::write(&pcb, PCB).unwrap();
    let (mut session, path) = create(dir.path(), "preserve", json!({"kicad_board":pcb})).unwrap();
    reopen(&mut session, path);
    let b = board(&session);
    assert_eq!(b["devices"].as_array().unwrap().len(), 2);
    assert_eq!(b["net_ties"][0]["active"], true);
    assert_eq!(b["net_ties"][0]["pads"].as_array().unwrap().len(), 2);
    assert_eq!(b["traces"].as_array().unwrap().len(), 5);
    assert_eq!(b["vias"].as_array().unwrap().len(), 1);
    assert_eq!(b["planes"].as_array().unwrap().len(), 1);
    assert_eq!(b["air_wires"], json!([]));
    let n = circuit::netlist(&session).unwrap().result;
    assert_eq!(n["nets"]["LEFT"].as_array().unwrap().len(), 2);
    assert_eq!(n["nets"]["RIGHT"].as_array().unwrap().len(), 2);
    assert_eq!(
        project::project_summary(&session).unwrap().result["schematics"],
        json!([])
    );
    assert_eq!(violations(&mut session), Vec::<String>::new());
    let (reroute, _) = create(
        dir.path(),
        "reroute",
        json!({"kicad_board":pcb,"kicad_routing":"reroute"}),
    )
    .unwrap();
    let b = board(&reroute);
    assert_eq!(b["vias"], json!([]));
    assert_eq!(b["traces"], json!([]));
    assert_eq!(b["planes"].as_array().unwrap().len(), 1);

    let (mut empty, _) = create(
        dir.path(),
        "placement",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let b = board(&empty);
    assert_eq!(b["planes"], json!([]));
    assert_eq!(b["traces"], json!([]));
    assert_eq!(b["air_wires"].as_array().unwrap().len(), 2);
    assert_eq!(b["net_ties"][0]["active"], true);
    let plan = routing::routing_prepare(
        &mut empty,
        serde_json::from_value(json!({"nets":["LEFT","RIGHT"],"layers":["top"]})).unwrap(),
    )
    .unwrap()
    .result;
    assert_eq!(plan["validation"]["after"]["unrouted"], 0, "{plan}");
    assert_eq!(plan["validation"]["acceptable"], true, "{plan}");
    let regional = routing::routing_prepare(
        &mut empty,
        serde_json::from_value(json!({
            "order":"regional","layers":["top"]
        }))
        .unwrap(),
    )
    .unwrap()
    .result;
    assert_eq!(regional["request"]["order"], "regional");
    assert_eq!(
        regional["routing"]["effort"]["regional_paths"], 2,
        "{regional}"
    );
    assert_eq!(regional["validation"]["after"]["unrouted"], 0);
    assert_eq!(regional["validation"]["acceptable"], true);
    assert_eq!(board(&empty)["traces"], json!([]));
}

#[test]
fn tie_permission_is_confined_to_declared_electrodes() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("input.kicad_pcb");
    let load = |name, content: String| {
        fs::write(&pcb, content).unwrap();
        create(
            dir.path(),
            name,
            json!({"kicad_board":pcb,"kicad_routing":"placement"}),
        )
    };
    let (mut plain, _) = load("plain", PCB.replace("(net_tie_pad_groups \"1, 2\")", "")).unwrap();
    assert_eq!(board(&plain)["net_ties"], json!([]));
    assert_eq!(violations(&mut plain).len(), 2);
    for (name, net) in [("third", "GUEST"), ("same", "LEFT")] {
        let text=PCB.replace("(pad \"B\"", &format!("(pad \"X\" smd circle (at 0 0) (size 0.3 0.3) (layers \"F.Cu\") (net \"{net}\")) (pad \"B\""));
        let (mut session, _) = load(name, text).unwrap();
        assert_eq!(violations(&mut session).len(), 1);
    }
    assert!(load("missing", PCB.replace("1, 2", "1, 99")).is_err());
    assert!(load("repeated", PCB.replace("1, 2", "1,2\" \"2,1")).is_err());
    assert!(load("one", PCB.replace("1, 2", "2")).is_err());

    // Overlap of two explicitly grouped electrodes is another KiCad
    // bridge representation. A stale/non-contacting polygon grants nothing.
    let direct = PCB
        .replace("(at -1 0)", "(at -0.3 0)")
        .replace("(at 1 0)", "(at 0.3 0)")
        .replace(
            "(fill yes) (layer \"F.Cu\")",
            "(fill yes) (layer \"F.SilkS\")",
        );
    let (mut paired, _) = load("paired", direct).unwrap();
    let b = board(&paired);
    assert_eq!(b["net_ties"][0]["active"], true);
    assert!(b["net_ties"][0]["bridges"][0]["polygon"].is_null());
    assert!(violations(&mut paired).is_empty());
}

fn legacy(folder: &Path) {
    fs::write(
        folder.join("main-cache.lib"),
        r#"EESchema-LIBRARY Version 2.4
#encoding utf-8
DEF Demo_R R 0 0 N Y 1 F N
F0 "R" 0 100 50 H V C CNN
F1 "R" 0 -100 50 H V C CNN
DRAW
S -50 50 50 -50 0 1 6 N
X ~ 1 -100 0 50 R 40 40 1 1 P
X ~ 2 100 0 50 L 40 40 1 1 P
ENDDRAW
ENDDEF
#End Library
"#,
    )
    .unwrap();
    fs::write(
        folder.join("main.sch"),
        r#"EESchema Schematic File Version 4
$Sheet
S 1200 1000 500 500
U A001
F0 "First" 50
F1 "part.sch" 50
F2 "IN" I L 1200 1200 50
$EndSheet
$Sheet
S 1200 2000 500 500
U A002
F0 "Second" 50
F1 "part.sch" 50
F2 "IN" I L 1200 2200 50
$EndSheet
Text GLabel 1200 1200 0 50 Input ~ 0
BUS_A
Text GLabel 1200 2200 0 50 Input ~ 0
BUS_B
$EndSCHEMATC
"#,
    )
    .unwrap();
    fs::write(
        folder.join("part.sch"),
        r#"EESchema Schematic File Version 4
$Comp
L Demo:R R?
U 1 1 B001
P 1000 1000
AR Path="/A001/B001" Ref="R1" Part="1"
AR Path="/A002/B001" Ref="R2" Part="1"
F 0 "R?" H 1000 900 50 0000 C CNN
F 1 "10k" H 1000 1100 50 0000 C CNN
 1 1000 1000
 1 0 0 -1
$EndComp
Text HLabel 800 1000 0 50 Input ~ 0
IN
Wire Wire Line
 800 1000 900 1000
Text Label 1100 1000 0 50 ~ 0
LOCAL
$EndSCHEMATC
"#,
    )
    .unwrap();
}

#[test]
fn legacy_sheets_resolve_instances_ports_and_local_scopes() {
    let dir = tempfile::tempdir().unwrap();
    legacy(dir.path());
    let sch = dir.path().join("main.sch");
    let (mut session, path) =
        create(dir.path(), "hierarchy", json!({"kicad_schematic":sch})).unwrap();
    reopen(&mut session, path);
    let summary = project::project_summary(&session).unwrap().result;
    assert_eq!(summary["schematics"].as_array().unwrap().len(), 3);
    let n = circuit::netlist(&session).unwrap().result;
    assert_eq!(n["nets"]["BUS_A"], json!(["R1.1"]), "{n}");
    assert_eq!(n["nets"]["BUS_B"], json!(["R2.1"]), "{n}");
    assert_eq!(n["nets"]["/First/LOCAL"], json!(["R1.2"]), "{n}");
    assert_eq!(n["nets"]["/Second/LOCAL"], json!(["R2.2"]), "{n}");
    fs::write(
        dir.path().join("part.sch"),
        fs::read_to_string(&sch).unwrap(),
    )
    .unwrap();
    let err = create(dir.path(), "cycle", json!({"kicad_schematic":sch}))
        .err()
        .unwrap();
    assert!(err.contains("Cyclic"), "{err}");
    fs::remove_file(dir.path().join("main-cache.lib")).unwrap();
    assert!(create(dir.path(), "missing", json!({"kicad_schematic":sch})).is_err());
}
#[test]
fn a_track_tip_can_touch_a_run_away_from_its_axis() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("tip.kicad_pcb");
    fs::write(
        dir.path().join("tip.kicad_pro"),
        r#"{"board":{"design_settings":{"rules":{"min_track_width":0.15}}}}"#,
    )
    .unwrap();
    let place = |name: &str, x: &str, layer: &str| {
        let contents = format!(
            r#"(kicad_pcb (version 20260206)
            (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
            (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts"))
            (footprint "Test:J" (layer "F.Cu") (at 5 10) (attr smd)
                (property "Reference" "J1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
                (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "DATA"))
                (pad "2" smd rect (at 10 -5) (size 1 1) (layers "F.Cu" "F.Mask") (net "DATA")))
            (segment (start 5 10) (end {x} 10) (width 0.2) (layer "{layer}") (net "DATA"))
            (segment (start 15 13) (end 15 5) (width 0.2) (layer "F.Cu") (net "DATA")))"#
        );
        fs::write(&pcb, contents).unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        board(&session)
    };
    let joined = place("side", "14.9497", "F.Cu");
    assert_eq!(joined["air_wires"], json!([]));
    let traces = joined["traces"].as_array().unwrap();
    assert_eq!(traces.len(), 4);
    let link = traces.iter().find(|t| t["width"] == 0.15).unwrap();
    let ends = ["from", "to"].map(|e| link[e]["position"].clone());
    assert!(ends.contains(&json!({"x":14.9497,"y":-10.0})));
    assert!(ends.contains(&json!({"x":15.0,"y":-10.0})));
    // Insufficient neck, a real gap and a different layer all stay open.
    for (name, x, layer) in [
        ("narrow", "14.82", "F.Cu"),
        ("gap", "14.79", "F.Cu"),
        ("other", "14.9497", "B.Cu"),
    ] {
        let open = place(name, x, layer);
        assert!(!open["air_wires"].as_array().unwrap().is_empty(), "{name}");
        assert!(
            open["traces"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["width"] == 0.2)
        );
    }
}

#[test]
fn a_plane_may_reach_only_the_edge_of_a_via() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("input.kicad_pcb");
    let place = |name, x: f64| {
        fs::write(
            &pcb,
            PCB.replace(
                "(zone (net",
                &format!(
                    r#"
            (via (at {x} 8) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") (net "RIGHT"))
            (zone (net"#
                ),
            ),
        )
        .unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        board(&session)
    };
    let touching = place("touching", 21.95);
    let detached = place("gap", 21.4);
    assert_eq!(touching["air_wires"], json!([]));
    assert_eq!(detached["air_wires"].as_array().unwrap().len(), 1);
    assert_eq!(
        touching["traces"].as_array().unwrap().len(),
        detached["traces"].as_array().unwrap().len() + 1
    );
}

#[test]
fn board_and_via_tenting_and_aperture_offsets_survive_reopening() {
    use foilfern_core::project::board::ViaView;
    use foilfern_core::types::Length;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("masks.kicad_pcb");
    let closed = "(tenting (front yes) (back yes))";
    let open = "(tenting (front no) (back no))";
    for (name, default, local, expected) in [
        ("board", closed, "", None),
        ("local", open, closed, None),
        ("uncovered", closed, open, Some(800_000)),
        ("inherit", closed, "(tenting (front yes) (back none))", None),
        ("older", "(tenting front back)", "", None),
        ("plot", "(pcbplotparams (viasonmask false))", "", None),
        ("both_open", "(tenting none)", "", Some(800_000)),
        ("asymmetric", "(tenting front)", "", Some(800_000)),
    ] {
        let source = PCB
            .replace(
                "(gr_rect",
                &format!("(setup (pad_to_mask_clearance 0) {default}) (gr_rect"),
            )
            .replace("(via (at 25 10)", &format!("(via (at 25 10) {local}"));
        fs::write(&pcb, source).unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        let p = session.project().unwrap().project();
        let b = &p.boards()[0];
        let rules = b.design_rules();
        for r in [rules.stop_mask_clearance(), rules.solder_paste_clearance()] {
            assert_eq!(r.calc_value(Length::new(1_000_000)).to_nm(), 0);
        }
        let mut count = 0;
        for seg in b.net_segments().values() {
            for v in seg.vias().values() {
                count += 1;
                let view = ViaView::new(v, b, seg.net(), p.circuit()).unwrap();
                for face in [
                    view.stop_mask_diameter_top(),
                    view.stop_mask_diameter_bottom(),
                ] {
                    assert_eq!(face.map(|l| l.to_nm()), expected, "{name}");
                }
            }
        }
        assert_eq!(count, 1);
    }
    fs::write(
        &pcb,
        PCB.replace(
            "(gr_rect",
            "(setup (pad_to_mask_clearance 0.045) (pad_to_paste_clearance -0.02)) (gr_rect",
        ),
    )
    .unwrap();
    let (mut session, path) = create(dir.path(), "nonzero", json!({"kicad_board":pcb})).unwrap();
    reopen(&mut session, path);
    let r = session.project().unwrap().project().boards()[0].design_rules();
    let size = Length::new(1_000_000);
    assert_eq!(r.stop_mask_clearance().calc_value(size).to_nm(), 45_000);
    assert_eq!(r.solder_paste_clearance().calc_value(size).to_nm(), 20_000);
}

#[test]
fn via_preferences_reopen_as_native_rules_without_weakening_board_minima() {
    use foilfern_core::geometry::Via;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("input.kicad_pcb");
    fs::write(&pcb, PCB).unwrap();
    for (name, diameter, minimum, annulus, expected) in [
        ("usual", 0.6, 0.6, 0.15, 600_000),
        ("ring", 0.6, 0.5, 0.2, 700_000),
        ("floor", 0.55, 0.65, 0.12, 650_000),
        ("larger", 0.8, 0.5, 0.12, 800_000),
        ("odd", 0.600001, 0.5, 0.12, 600_002),
        ("invalid", 0.3, 0.3, 0.12, 700_000),
    ] {
        let rules = json!({
            "net_settings":{"classes":[{"name":"Default","via_drill":0.3,"via_diameter":diameter}]},
            "board":{"design_settings":{"rules":{"min_via_diameter":minimum,"min_via_annular_width":annulus}}}
        });
        fs::write(pcb.with_extension("kicad_pro"), rules.to_string()).unwrap();
        let (mut session, path) = create(
            dir.path(),
            name,
            json!({"kicad_board":pcb,"kicad_routing":"placement"}),
        )
        .unwrap();
        reopen(&mut session, path);
        let b = &session.project().unwrap().project().boards()[0];
        let design = b.design_rules();
        let size = Via::calc_size_from_rules(
            design.default_via_drill_diameter(),
            &design.via_annular_ring(),
        );
        assert_eq!(size.to_nm(), expected, "{name}");
    }
}

#[test]
fn board_keepout_can_allow_pads_while_still_rejecting_vias_and_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("keepouts.kicad_pcb");
    let source = r#"(kicad_pcb (version 20260206)
        (general (thickness 1.6))
        (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
        (gr_rect (start 0 0) (end 18 12) (layer "Edge.Cuts"))
        (zone (layers "F.Cu" "B.Cu")
          (keepout (tracks not_allowed)(vias not_allowed)(pads allowed)(copperpour not_allowed)(footprints allowed))
          (polygon (pts (xy 2 2) (xy 12 2) (xy 12 10) (xy 2 10))))
        (footprint "Test:J" (layer "F.Cu") (at 4 5) (attr smd)
          (property "Reference" "J1" (at 0 3 0) (layer "F.SilkS") (effects (font (size 1 1))))
          (pad "1" smd rect (at 0 0) (size 1 1.5) (layers "F.Cu" "F.Mask") (net "GND")))
        (via (at 8 7) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net "GND"))
        (segment (start 8 7) (end 15 7) (width 0.25) (layer "F.Cu") (net "GND")))"#;
    for (name, rule, expected) in [("yes", "allowed", 2), ("no", "not_allowed", 3)] {
        fs::write(
            &pcb,
            source.replace("(pads allowed)", &format!("(pads {rule})")),
        )
        .unwrap();
        let (mut session, path) = create(dir.path(), name, json!({"kicad_board":pcb})).unwrap();
        reopen(&mut session, path);
        let result = output::drc_run(&mut session, Default::default())
            .unwrap()
            .result;
        let reports: Vec<_> = result["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["kind"] == "CopperInKeepoutZone")
            .map(|v| v["message"].to_string())
            .collect();
        assert_eq!(reports.len(), expected, "{reports:?}");
        assert_eq!(
            reports.iter().any(|m| m.contains("J1:1")),
            rule == "not_allowed"
        );
    }
}

#[test]
fn board_rules_and_mechanical_keepouts_survive_a_standalone_import() {
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("input.kicad_pcb");
    fs::write(
        &pcb,
        PCB.replace(
            "(pad \"B\"",
            r#"
      (pad "" np_thru_hole circle (at 0 7) (size 2 2) (drill 2)
        (layers "*.Cu" "*.Mask") (clearance 1.2))
      (pad "B""#,
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("input.kicad_pro"),
        r#"{
      "net_settings":{"classes":[{"name":"Default","clearance":0.127,"diff_pair_gap":0.22}]},
      "board":{"design_settings":{"rules":{"min_clearance":0,"min_connection":0.19,"min_track_width":0.13}}}
    }"#,
    )
    .unwrap();
    let (mut session, path) = create(
        dir.path(),
        "rules",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    reopen(&mut session, path);
    let p = session.project().unwrap().project();
    let class = p.circuit().net_class_by_name("default").unwrap().1;
    assert_eq!(class.min_copper_copper_clearance().to_nm(), 127_000);
    let prefs = foilfern_core::project::board::RoutingPreferences::read(p, &p.boards()[0]).unwrap();
    assert_eq!(prefs.connection_width.unwrap().to_nm(), 190_000);
    let (id, _) = p.circuit().net_class_by_name("default").unwrap();
    assert_eq!(prefs.pair_gaps[&id].to_nm(), 220_000);
    assert_eq!(
        p.boards()[0]
            .settings()
            .drc_settings
            .min_copper_width()
            .to_nm(),
        130_000
    );
    let footprints = p.boards()[0]
        .devices()
        .values()
        .map(|d| d.footprint(p.library()).unwrap());
    assert_eq!(footprints.map(|f| f.zones().len()).sum::<usize>(), 1);
}

#[test]
fn modern_instance_paths_separate_local_labels_and_preserve_port_captions() {
    use foilfern_core::project::schematic::import_appearance::ImportAppearance;
    let dir = tempfile::tempdir().unwrap();
    let sch = dir.path().join("control.kicad_sch");
    fs::write(
        &sch,
        r#"(kicad_sch (version 20260101) (uuid "root") (lib_symbols)
        (sheet (at 12 10) (size 15 10) (uuid "A")
          (property "Sheetname" "Left") (property "Sheetfile" "part.kicad_sch")
          (pin "IN" input (at 12 12 180)))
        (sheet (at 12 22) (size 15 10) (uuid "B")
          (property "Sheetname" "Right") (property "Sheetfile" "part.kicad_sch")
          (pin "IN" input (at 12 25 180)))
        (global_label "INPUT_A" (shape input) (at 12 12 180))
        (global_label "INPUT_B" (shape input) (at 12 25 180)))"#,
    )
    .unwrap();
    fs::write(dir.path().join("part.kicad_sch"),r#"(kicad_sch (version 20260101) (uuid "branch")
      (lib_symbols (symbol "Test:R" (property "Reference" "R" (at 0 5 0) (effects (font (size 1 1))))
        (symbol "R_1_1"
          (pin passive line (at -1 0 0) (length 1)
            (name "~" (effects (font (size 1 1)))) (number "1" (effects (font (size 1 1)))))
          (pin passive line (at 1 0 180) (length 1)
            (name "~" (effects (font (size 1 1)))) (number "2" (effects (font (size 1 1))))))))
      (symbol (lib_id "Test:R") (at 10 10 0) (unit 1)
        (property "Reference" "R?" (at 10 5 0) (effects (font (size 1 1))))
        (instances (project "control"
          (path "/root/A" (reference "R1") (unit 1))
          (path "/root/B" (reference "R2") (unit 1)))))
      (hierarchical_label "IN" (shape input) (at 9 10 180))
      (label "LOCAL" (at 11 10 0)))"#).unwrap();
    let (mut session, path) = create(dir.path(), "modern", json!({"kicad_schematic":sch})).unwrap();
    reopen(&mut session, path);
    let n = circuit::netlist(&session).unwrap().result;
    assert_eq!(n["nets"]["INPUT_A"], json!(["R1.1"]), "{n}");
    assert_eq!(n["nets"]["INPUT_B"], json!(["R2.1"]), "{n}");
    assert_eq!(n["nets"]["/Left/LOCAL"], json!(["R1.2"]), "{n}");
    assert_eq!(n["nets"]["/Right/LOCAL"], json!(["R2.2"]), "{n}");
    let p = session.project().unwrap().project();
    let child = &p.schematics()[1];
    let appearance = ImportAppearance::read(p, child).unwrap();
    let (net, _) = p.circuit().net_signal_by_name("INPUT_A").unwrap();
    let segment = child
        .net_segments()
        .values()
        .find(|s| s.net() == net)
        .unwrap();
    let label = *segment.labels().keys().next().unwrap();
    assert_eq!(appearance.label_caption(label, net.0, "INPUT_A"), "IN");
    assert_eq!(appearance.label_caption(label, net.0, "RENAMED"), "RENAMED");
}

#[test]
fn device_details_include_each_physical_land_and_rotated_copper_bounds() {
    use foilfern_mcp::tools::library;
    let dir = tempfile::tempdir().unwrap();
    let pcb = dir.path().join("input.kicad_pcb");
    let source = PCB.replace(
        "(pad \"B\"",
        r#"
        (pad "B" smd rect (at 10 6 90) (size 1 2) (layers "F.Cu" "F.Mask") (net "RIGHT"))
        (pad "B""#,
    );
    fs::write(&pcb, source).unwrap();
    let (session, _) = create(
        dir.path(),
        "lands",
        json!({"kicad_board":pcb,"kicad_routing":"placement"}),
    )
    .unwrap();
    let b = board(&session);
    let device = b["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["designator"] == "J1")
        .unwrap();
    let details = library::library_element(
        &session,
        serde_json::from_value(json!({"kind":"device","uuid":device["device"]["uuid"]})).unwrap(),
    )
    .unwrap()
    .result;
    let logical = details["pads"].as_array().unwrap();
    assert_eq!(logical.len(), 2);
    let b = logical.iter().find(|v| v["pad_name"] == "B").unwrap();
    assert!(b.get("position").is_none());
    assert_eq!(b["footprint_pad_uuids"].as_array().unwrap().len(), 2);
    assert_eq!(details["physical_pad_count"], 3);
    let physical = details["footprints"][0]["pads"].as_array().unwrap();
    assert_eq!(physical.len(), 3);
    assert_eq!(
        physical
            .iter()
            .filter(|v| v["signal"] == b["signal"])
            .count(),
        2
    );
    assert_eq!(details["pad_bbox"]["width"], 21.5);
    assert_eq!(details["pad_bbox"]["height"], 7.0);
    assert_eq!(
        details["origin_to_pad_bbox_center"],
        json!({"x":0.25,"y":-3.0})
    );
}
