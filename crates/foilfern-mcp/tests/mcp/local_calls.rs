//! Process-level acceptance for local tool execution, persistence and failures.

use base64::Engine;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"))
        .args(args)
        .output()
        .unwrap()
}

fn records(output: &Output) -> Vec<Value> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn batch(path: &Path, calls: Value, extra: &[&str]) -> Output {
    std::fs::write(path, serde_json::to_vec(&calls).unwrap()).unwrap();
    let mut args = vec!["batch", path.to_str().unwrap()];
    args.extend_from_slice(extra);
    run(&args)
}

#[test]
fn call_uses_the_registry_and_rejects_invalid_arguments() {
    let output = run(&["call", "server_info", "{}"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let values = records(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(
        values[0]["response"]["structuredContent"]["outcome"],
        "complete"
    );
    for args in [
        vec!["call", "server_info", r#"{"unknown":true}"#],
        vec!["call", "unknown_tool", "{}"],
        vec!["call", "server_info", "not JSON"],
        vec!["call", "server_info", "[]"],
    ] {
        let output = run(&args);
        assert!(!output.status.success(), "{args:?}");
    }
    let output = run(&["call", "server_info", r#"{"unknown":true}"#]);
    assert_eq!(
        records(&output)[0]["response"]["structuredContent"]["error"]["kind"],
        "invalid_argument"
    );
}

#[test]
fn file_and_stdin_inputs_are_supported() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("arguments.json");
    std::fs::write(&file, "{}").unwrap();
    let output = run(&["call", "server_info", &format!("@{}", file.display())]);
    assert!(output.status.success());
    std::fs::write(&file, r#"[{"tool":"server_info"}]"#).unwrap();
    for path in [file.display().to_string(), format!("@{}", file.display())] {
        let output = run(&["batch", &path]);
        assert!(output.status.success());
        assert_eq!(records(&output).len(), 1);
    }
    for (args, input) in [
        (vec!["call", "server_info", "-"], "{}"),
        (vec!["batch", "-"], r#"[{"tool":"server_info"}]"#),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(records(&output).len(), 1);
    }
}

#[test]
fn batch_shares_a_session_resolves_results_and_persists_only_explicitly() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("calls.json");
    let directory = tmp.path().join("project");
    let output = batch(
        &file,
        json!([
            {"tool":"project_create","arguments":{"name":"Local calls","directory":directory}},
            {"tool":"board_add","arguments":{"name":"Extra"}},
            {"tool":"project_save"},
            {"tool":"project_close"},
            {"tool":"project_open","arguments":{"path":{"$ref":"0#/structuredContent/result/path"}}},
            {"tool":"project_summary"}
        ]),
        &[],
    );
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let values = records(&output);
    assert_eq!(values.len(), 6);
    let path = values[0]["response"]["structuredContent"]["result"]["path"]
        .as_str()
        .unwrap();
    let output = run(&[
        "--project",
        path,
        "call",
        "board_add",
        r#"{"name":"Saved by flag"}"#,
        "--save",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(records(&output).last().unwrap()["tool"], "project_save");
    let output = run(&[
        "--project",
        path,
        "call",
        "board_add",
        r#"{"name":"Ephemeral"}"#,
    ]);
    // Every call succeeded, yet the edit is discarded: a distinct status.
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsaved changes"));
    let output = run(&[
        "--project",
        path,
        "call",
        "board_get",
        r#"{"board":"Ephemeral"}"#,
    ]);
    assert!(!output.status.success());
    let output = run(&[
        "--project",
        path,
        "call",
        "board_get",
        r#"{"board":"Saved by flag"}"#,
    ]);
    assert!(output.status.success());
    let output = batch(
        &file,
        json!([
            {"tool":"board_add","arguments":{"name":"Must not be saved"}},
            {"tool":"unknown"}
        ]),
        &["--save", "--project", path],
    );
    assert!(!output.status.success());
    assert!(records(&output).iter().all(|r| r["tool"] != "project_save"));
    let output = run(&[
        "--project",
        path,
        "call",
        "board_get",
        r#"{"board":"Must not be saved"}"#,
    ]);
    assert!(!output.status.success());
}

#[test]
fn batch_stops_or_continues_and_validates_before_execution() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("calls.json");
    let calls = json!([{"tool":"unknown"},{"tool":"server_info"}]);
    let output = batch(&file, calls.clone(), &[]);
    assert!(!output.status.success());
    assert_eq!(records(&output).len(), 1);
    let output = batch(&file, calls, &["--continue-on-error"]);
    assert!(!output.status.success());
    assert_eq!(records(&output).len(), 2);
    let project = tmp.path().join("must-not-exist");
    let output = batch(
        &file,
        json!([
            {"tool":"project_create","arguments":{"name":"Invalid batch","directory":project}},
            {"tool":"server_info","unexpected":true}
        ]),
        &[],
    );
    assert!(!output.status.success());
    assert!(!project.exists());
    assert!(output.stdout.is_empty());
    let output = batch(
        &file,
        json!([
            {"tool":"project_open","arguments":{"path":{"$ref":"1#/path"}}},
            {"tool":"server_info"}
        ]),
        &[],
    );
    assert!(!output.status.success());
    assert_eq!(records(&output).len(), 1);
}

#[test]
fn long_help_includes_schematic_and_routing_patch_workflows() {
    let output = run(&["--help"]);
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let example = help
        .split("\n\n")
        .find(|paragraph| paragraph.trim_start().starts_with('{'))
        .unwrap();
    serde_json::from_str::<foilfern_mcp::tools::design::DesignDocument>(example).unwrap();
    let commands: Vec<_> = help
        .lines()
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix("foilfern-mcp --project project call ")
        })
        .collect();
    assert_eq!(
        commands,
        [
            "design_preview @design.json --patch layout.ffpatch --png draft.png",
            "design_apply @apply.json --patch layout.ffpatch --save &&",
            "design_review @review.json --png saved.png",
            "routing_compare @routes.json --patch board.ffpatch",
            "routing_apply --patch board.ffpatch --save",
        ]
    );
    assert!(
        !String::from_utf8(run(&["-h"]).stdout)
            .unwrap()
            .contains("add_components")
    );
}

#[test]
fn local_discovery_matches_the_server_catalog_and_embedded_guides() {
    use foilfern_mcp::{FoilfernMcp, Session};

    let server = FoilfernMcp::new(Session::new());
    let output = run(&["tools"]);
    assert!(output.status.success());
    let catalog: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(catalog["instructions"], server.instructions());
    let mut names: Vec<_> = catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    let mut expected = server.tool_names();
    expected.sort();
    assert_eq!(names, expected);
    let output = run(&["tools", "design_preview"]);
    assert!(output.status.success());
    let selected: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(selected["tools"].as_array().unwrap().len(), 1);
    assert_eq!(selected["tools"][0]["name"], "design_preview");
    assert!(selected["tools"][0]["inputSchema"]["properties"]["version"].is_object());
    let output = run(&["tools", "part_create_preview"]);
    assert!(output.status.success());
    let preview: Value = serde_json::from_slice(&output.stdout).unwrap();
    let schema = &preview["tools"][0]["inputSchema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    let properties = &schema["properties"];
    for field in [
        "document",
        "signals",
        "grid",
        "footprint",
        "reference",
        "include_images",
    ] {
        assert!(properties[field].is_object(), "{field}");
    }
    assert_eq!(properties["parts"]["minItems"], 1);
    assert_eq!(properties["parts"]["maxItems"], 64);
    let item = properties["parts"]["items"]["$ref"].as_str().unwrap();
    let spec = schema.pointer(item.strip_prefix('#').unwrap()).unwrap();
    assert!(
        spec["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "mpn")
    );
    assert!(spec["properties"].get("parts").is_none());
    for topic in ["schematic", "rc-lowpass", "board", "esp32-c3-devboard"] {
        let output = run(&["guide", topic]);
        assert!(output.status.success(), "{topic}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim_end(),
            FoilfernMcp::guide(topic).unwrap().trim_end()
        );
    }
    for (alias, topic) in [("schematic-design", "schematic"), ("board-design", "board")] {
        assert_eq!(run(&["guide", alias]).stdout, run(&["guide", topic]).stdout);
    }
    for args in [
        vec!["tools", "unknown"],
        vec!["guide", "unknown"],
        vec!["tools", "--save"],
        vec!["guide", "schematic", "--save"],
    ] {
        assert!(!run(&args).status.success(), "{args:?}");
    }
}

#[test]
fn design_review_extracts_one_png_without_overwriting_files() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    let created = batch(
        &tmp.path().join("setup.json"),
        json!([
            {"tool":"project_create","arguments":{"directory":project,"name":"Review","create_board":false}},
            {"tool":"project_save"}
        ]),
        &[],
    );
    assert!(created.status.success());
    let png = tmp.path().join("sheet.png");
    let args = [
        "--project",
        project.to_str().unwrap(),
        "call",
        "design_review",
        r#"{"schematic":"Main","width":320,"height":240}"#,
        "--png",
        png.to_str().unwrap(),
    ];
    let output = run(&args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response = &records(&output)[0]["response"];
    assert_eq!(response["content"].as_array().unwrap().len(), 1);
    let result = &response["structuredContent"]["result"];
    assert_eq!(result["png_path"], json!(png));
    assert_eq!(result["unsaved_changes"], false);
    assert_eq!(result["page"], "Main");
    // Empty page, 10 mm fallback with 20 px margins.
    assert_eq!(
        result["render"]["images"][0]["mm_to_px"],
        json!([20.0, 0.0, 0.0, -20.0, 160.0, 120.0])
    );
    let bytes = std::fs::read(&png).unwrap();
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(
        bytes.len(),
        result["render"]["bytes"].as_u64().unwrap() as usize
    );
    std::fs::write(&png, b"keep").unwrap();
    assert!(!run(&args).status.success());
    assert_eq!(std::fs::read(&png).unwrap(), b"keep");
    assert!(
        !run(&["call", "server_info", "--png", png.to_str().unwrap()])
            .status
            .success()
    );
}

#[test]
fn routing_patch_applies_the_selected_copper_in_a_new_process() {
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name).to_str().unwrap().to_owned();
    let pcb = path("pair.kicad_pcb");
    let project = path("board");
    let patch = path("routing.ffpatch");
    std::fs::write(
        &pcb,
        r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts"))
      (footprint "Test:Port" (layer "F.Cu") (at 15 10) (attr smd)
        (property "Reference" "J1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "1" smd rect (at -5 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "DATA"))
        (pad "2" smd rect (at 5 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "DATA"))))"#,
    )
    .unwrap();
    let setup = batch(
        &tmp.path().join("input.json"),
        json!([
            {"tool":"project_create","arguments":{"directory":project,"name":"Route","create_board":false,"kicad_board":pcb}},
            {"tool":"project_save"}
        ]),
        &[],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stdout)
    );
    let prepare = |tool: &str, options: &str, target: &str| {
        run(&[
            "--project",
            &project,
            "call",
            tool,
            options,
            "--patch",
            target,
        ])
    };
    let compare = prepare("routing_compare", r#"{"automatic":{}}"#, &patch);
    assert!(
        compare.status.success(),
        "{} {}",
        String::from_utf8_lossy(&compare.stderr),
        String::from_utf8_lossy(&compare.stdout)
    );
    let result = &records(&compare)[0]["response"]["structuredContent"]["result"];
    assert_eq!(result["patch_path"], patch);
    assert!(result["recommended"].is_string());
    let single = path("single.ffpatch");
    assert!(prepare("routing_prepare", "{}", &single).status.success());
    assert!(!prepare("routing_prepare", "{}", &patch).status.success());
    let apply =
        |tool: &str, p: &str| run(&["--project", &project, "call", tool, "--patch", p, "--save"]);
    assert!(!apply("design_apply", &patch).status.success());
    let mut broken = std::fs::read(&patch).unwrap();
    let start = broken.iter().position(|&b| b == b'\n').unwrap() + 33;
    let payload: Value = serde_json::from_slice(&broken[start..]).unwrap();
    let mutations = &payload["patch"]["mutations"];
    assert!(!mutations.as_array().unwrap().is_empty());
    let bad = path("bad.ffpatch");
    *broken.last_mut().unwrap() ^= 1;
    std::fs::write(&bad, broken).unwrap();
    let wrong = apply("routing_apply", &bad);
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("checksum"));
    let inspect = || {
        let out = run(&["--project", &project, "call", "board_get"]);
        records(&out)[0]["response"]["structuredContent"]["result"].clone()
    };
    assert_eq!(inspect()["traces"], json!([]));
    let applied = apply("routing_apply", &patch);
    assert!(
        applied.status.success(),
        "{} {}",
        String::from_utf8_lossy(&applied.stderr),
        String::from_utf8_lossy(&applied.stdout)
    );
    let rows = records(&applied);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0]["response"]["structuredContent"]["result"]["validation"]["acceptable"],
        true
    );
    let b = inspect();
    assert_eq!(b["air_wires"], json!([]));
    let traces = b["traces"].as_array().unwrap();
    assert!(!traces.is_empty());
    let ops = mutations.to_string();
    assert!(
        traces
            .iter()
            .all(|t| ops.contains(t["uuid"].as_str().unwrap()))
    );
    let stale = apply("routing_apply", &single);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("Stale routing patch"));
    assert_eq!(inspect(), b);
    // A complete board has no recommendation. The trial is still printed.
    let none = path("none.ffpatch");
    let empty = prepare("routing_compare", r#"{"automatic":{}}"#, &none);
    assert_eq!(empty.status.code(), Some(1));
    let rows = records(&empty);
    assert_eq!(rows.len(), 1, "{}", String::from_utf8_lossy(&empty.stdout));
    let result = &rows[0]["response"]["structuredContent"]["result"];
    assert!(result["recommended"].is_null(), "{result}");
    assert!(result["patch_path"].is_null());
    assert!(
        result["patch_error"]
            .as_str()
            .unwrap()
            .contains("no patch was written")
    );
    assert!(result["automatic"].is_object(), "{result}");
    assert!(!std::path::Path::new(&none).exists());
    // An existing file is refused before the search, not after it.
    std::fs::write(&none, b"keep").unwrap();
    let taken = prepare("routing_compare", r#"{"automatic":{}}"#, &none);
    assert!(!taken.status.success());
    assert!(taken.stdout.is_empty());
    assert!(String::from_utf8_lossy(&taken.stderr).contains("the file exists"));
    assert_eq!(std::fs::read(&none).unwrap(), b"keep");
}

/// Copper drawn by hand moves a part, pours and opens a pad as well. The patch
/// keeps all of it, with the report as it was printed.
#[test]
fn hand_copper_is_kept_for_a_later_process() {
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name).to_str().unwrap().to_owned();
    let (pcb, project, patch) = (path("pair.kicad_pcb"), path("board"), path("hand.ffpatch"));
    std::fs::write(&pcb, PAIR_PCB).unwrap();
    let setup = batch(
        &tmp.path().join("setup.json"),
        json!([
            {"tool":"project_create","arguments":{"directory":project,"name":"Route","create_board":false,"kicad_board":pcb}},
            {"tool":"project_save"}
        ]),
        &[],
    );
    assert!(setup.status.success());
    let copper = json!({
        "placements":[{"component":"J1","position":{"x":14,"y":10}}],
        "pad_apertures":[{"pads":["J1.1"],"stop_mask":0.1}],
        "planes":[{"net":"DATA","layer":"bot_cu"}],
        "vias":[{"label":"a","net":"DATA","position":{"x":14,"y":6}}],
        "traces":[
            {"from":"J1.1","to":{"via":"a"},"points":[{"x":9,"y":6}],"width":0.5},
            {"from":{"via":"a"},"to":"J1.2","points":[{"x":19,"y":6}],"width":0.5}
        ]
    });
    let stored = batch(
        &tmp.path().join("store.json"),
        json!([
            {"tool":"routing_copper_prepare","arguments":copper},
            {"tool":"routing_preview","arguments":{"candidate":{"$ref":"0#/structuredContent/result/candidate"}}}
        ]),
        &["--project", &project, "--patch", &patch],
    );
    assert!(
        stored.status.success(),
        "{} {}",
        String::from_utf8_lossy(&stored.stderr),
        String::from_utf8_lossy(&stored.stdout)
    );
    let rows = records(&stored);
    let prepared = &rows[0]["response"]["structuredContent"]["result"];
    assert_eq!(prepared["patch_path"], patch);
    assert_eq!(prepared["copper"]["placements"], 1);
    let board = || {
        let out = run(&["--project", &project, "call", "board_get"]);
        records(&out)[0]["response"]["structuredContent"]["result"].clone()
    };
    assert_eq!(board()["traces"], json!([]));
    let applied = run(&[
        "--project",
        &project,
        "call",
        "routing_apply",
        "--patch",
        &patch,
        "--save",
    ]);
    assert!(
        applied.status.success(),
        "{} {}",
        String::from_utf8_lossy(&applied.stderr),
        String::from_utf8_lossy(&applied.stdout)
    );
    let result = &records(&applied)[0]["response"]["structuredContent"]["result"];
    assert_eq!(result["copper"], prepared["copper"]);
    assert_eq!(result["mutation_count"], prepared["mutation_count"]);
    assert_eq!(result["validation"]["acceptable"], true);
    let after = board();
    assert_eq!(after["traces"].as_array().unwrap().len(), 4);
    assert_eq!(after["vias"].as_array().unwrap().len(), 1);
    assert_eq!(after["planes"].as_array().unwrap().len(), 1);
    assert_eq!(after["devices"][0]["position"], json!({"x":14.0,"y":10.0}));
    // The hole for a peg moves with the part.
    assert_eq!(
        after["devices"][0]["bare_holes"],
        json!([{"diameter":1.2,"points":[{"x":14.0,"y":17.0}]}])
    );
}

const PAIR_PCB: &str = r#"(kicad_pcb (version 20260206)
      (general (thickness 1.6))
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts"))
      (footprint "Test:Port" (layer "F.Cu") (at 15 10) (attr smd)
        (property "Reference" "J1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
        (pad "" np_thru_hole circle (at 0 -7) (size 1.2 1.2) (drill 1.2) (layers "*.Cu" "*.Mask"))
        (pad "1" smd rect (at -5 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "DATA"))
        (pad "2" smd rect (at 5 0) (size 1 1) (layers "F.Cu" "F.Mask") (net "DATA"))))"#;

#[test]
fn batch_patch_keeps_a_routing_candidate_for_a_later_batch() {
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name).to_str().unwrap().to_owned();
    let (pcb, project, patch) = (path("pair.kicad_pcb"), path("board"), path("route.ffpatch"));
    std::fs::write(&pcb, PAIR_PCB).unwrap();
    let file = |name: &str| tmp.path().join(name);
    let setup = batch(
        &file("setup.json"),
        json!([
            {"tool":"project_create","arguments":{"directory":project,"name":"Route","create_board":false,"kicad_board":pcb}},
            {"tool":"project_save"}
        ]),
        &[],
    );
    assert!(setup.status.success());
    let lives_only = |row: &Value| {
        row["response"]["structuredContent"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("lives only in this process"))
    };
    // Without --patch the candidate dies with the process, and says so.
    let lost = batch(
        &file("lost.json"),
        json!([{"tool":"routing_compare","arguments":{"automatic":{}}}]),
        &["--project", &project],
    );
    assert!(lost.status.success());
    assert!(lives_only(&records(&lost)[0]));
    // Applied in the same batch, the warning does not apply.
    let same = batch(
        &file("same.json"),
        json!([
            {"tool":"routing_compare","arguments":{"automatic":{}}},
            {"tool":"routing_discard","arguments":{"candidate":{"$ref":"0#/structuredContent/result/recommended"}}}
        ]),
        &["--project", &project],
    );
    assert!(!lives_only(&records(&same)[0]));
    // A batch without a call to store or replay is refused before any call.
    let none = batch(
        &file("none.json"),
        json!([{"tool":"board_get"}]),
        &["--project", &project, "--patch", &patch],
    );
    assert!(!none.status.success());
    assert!(records(&none).is_empty());
    assert!(String::from_utf8_lossy(&none.stderr).contains("has none"));
    // Earlier calls may save the project; the last routing call is stored.
    let stored = batch(
        &file("store.json"),
        json!([
            {"tool":"project_save"},
            {"tool":"board_get"},
            {"tool":"routing_compare","arguments":{"automatic":{}}}
        ]),
        &["--project", &project, "--patch", &patch],
    );
    assert!(
        stored.status.success(),
        "{}",
        String::from_utf8_lossy(&stored.stderr)
    );
    let rows = records(&stored);
    let result = &rows[2]["response"]["structuredContent"]["result"];
    assert_eq!(result["patch_path"], patch);
    assert!(!lives_only(&rows[2]));
    // Replay needs exactly one apply call with {}.
    let twice = batch(
        &file("twice.json"),
        json!([{"tool":"routing_apply"},{"tool":"routing_apply"}]),
        &["--project", &project, "--patch", &patch, "--save"],
    );
    assert!(!twice.status.success());
    assert!(records(&twice).is_empty());
    let applied = batch(
        &file("apply.json"),
        json!([
            {"tool":"unrouted"},
            {"tool":"routing_apply"},
            {"tool":"unrouted"}
        ]),
        &["--project", &project, "--patch", &patch, "--save"],
    );
    assert!(
        applied.status.success(),
        "{} {}",
        String::from_utf8_lossy(&applied.stderr),
        String::from_utf8_lossy(&applied.stdout)
    );
    let rows = records(&applied);
    // Three calls and the final save.
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[1]["response"]["structuredContent"]["result"]["validation"]["acceptable"],
        true
    );
    assert_eq!(
        rows[2]["response"]["structuredContent"]["result"]["count"],
        0
    );
    let board = run(&["--project", &project, "call", "board_get"]);
    let board = &records(&board)[0]["response"]["structuredContent"]["result"];
    assert!(!board["traces"].as_array().unwrap().is_empty());
}

#[test]
fn saved_patch_replays_reviewed_geometry_without_workspace_and_rejects_stale_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let (ws, project, patch, png) = (
        path("ws"),
        path("project"),
        path("layout.ffpatch"),
        path("preview.png"),
    );
    let info = run(&["--workspace", &ws, "call", "server_info"]);
    let info = &records(&info)[0]["response"]["structuredContent"]["result"];
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    let output = batch(
        &dir.path().join("setup.json"),
        json!([
            {"tool":"library_rescan"},
            {"tool":"library_search","arguments":{"kind":"device","query":"R-0805"}},
            {"tool":"project_create","arguments":{"directory":project,"name":"Patch","create_board":false}},
            {"tool":"project_save"}
        ]),
        &["--workspace", &ws],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let dev = &records(&output)[1]["response"]["structuredContent"]["result"]["elements"][0];
    let doc=json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{
            "r1":{"device":dev["uuid"],"designator":"R1","value":"1k","position":{"x":50.8,"y":50.8},"connections":{"2":"MID"}},
            "r2":{"device":dev["uuid"],"designator":"R2","value":"2k","connections":{"1":"MID","2":"GND"}}
        }
    }).to_string();
    let preview = run(&[
        "--workspace",
        &ws,
        "--project",
        &project,
        "call",
        "design_preview",
        &doc,
        "--patch",
        &patch,
        "--png",
        &png,
    ]);
    assert!(
        preview.status.success(),
        "{} {}",
        String::from_utf8_lossy(&preview.stderr),
        String::from_utf8_lossy(&preview.stdout)
    );
    let preview = &records(&preview)[0]["response"]["structuredContent"]["result"];
    assert_eq!(preview["patch_path"], patch);
    let apply = || {
        run(&[
            "--project",
            &project,
            "call",
            "design_apply",
            "--patch",
            &patch,
            "--save",
        ])
    };
    let original = std::fs::read(&patch).unwrap();
    let mut broken = original.clone();
    *broken.last_mut().unwrap() ^= 1;
    std::fs::write(&patch, broken).unwrap();
    let bad = apply();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("checksum"));
    std::fs::write(&patch, original).unwrap();
    let metadata = Path::new(&project).join("project/metadata.lp");
    let base = std::fs::read(&metadata).unwrap();
    let mut changed = base.clone();
    changed.push(b'\n');
    std::fs::write(&metadata, &changed).unwrap();
    let stale = apply();
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("Stale design patch"));
    assert_eq!(std::fs::read(&metadata).unwrap(), changed);
    std::fs::write(&metadata, base).unwrap();
    let applied = apply();
    assert!(
        applied.status.success(),
        "{} {}",
        String::from_utf8_lossy(&applied.stderr),
        String::from_utf8_lossy(&applied.stdout)
    );
    assert_eq!(records(&applied)[0]["tool"], "design_apply");
    assert!(!apply().status.success());
    let saved = path("saved.png");
    let report = run(&[
        "--project",
        &project,
        "call",
        "design_review",
        "--png",
        &saved,
    ]);
    assert!(report.status.success());
    assert_eq!(std::fs::read(png).unwrap(), std::fs::read(saved).unwrap());
    assert_eq!(
        records(&report)[0]["response"]["structuredContent"]["result"]["components"][0]["device"],
        dev["uuid"]
    );
}

#[test]
fn profile_reports_closed_and_zero_margin_pad_escapes_separately_from_drc() {
    use super::docs::{call, grid_spec};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut spec = grid_spec(root);
    spec["grid"] = json!({"rows":"ABC","columns":3,"pitch_mm":0.5,"body_mm":[1.8,1.8],
        "copper_mm":0.2,"mask_mm":0.3});
    spec["variant"] = json!("Sample-9");
    spec["signals"] = json!([
        {"name":"SIG","pads":"B2","side":"left","role":"input","required":false},
        {"name":"OUTER","pads":"A1:A3,B1,B3,C1:C3","side":"right","role":"passive","required":false}
    ]);
    let preview = call(root, "part_create_preview", spec, 0);
    assert_eq!(preview["outcome"], "complete", "{preview}");
    let installed = call(
        root,
        "part_create_apply",
        preview["result"]["apply"].clone(),
        0,
    );
    let device = installed["result"]["device"].as_str().unwrap();
    let output = batch(
        &root.join("grid.json"),
        json!([
            {"tool":"project_create","arguments":{"name":"Grid","directory":root.join("board")}},
            {"tool":"component_add","arguments":{"part":device,"designator":"U1","position":{"x":35.56,"y":35.56}}},
            {"tool":"component_add","arguments":{"part":device,"designator":"U2","position":{"x":86.36,"y":35.56}}},
            {"tool":"connect","arguments":{"pins":["U1.SIG","U2.SIG","U2.OUTER"],"net":"SENSE","assign_only":true}},
            {"tool":"device_place","arguments":{"component":"U1","device":device,"position":{"x":30,"y":15},"side":"bottom","rotation":90}},
            {"tool":"device_place","arguments":{"component":"U2","device":device,"position":{"x":50,"y":15}}},
            {"tool":"design_rules_set","arguments":{"min_copper_width":0.2,"min_copper_clearance":0.2,"min_drill_diameter":0.3,"min_annular_ring":0.2}},
            {"tool":"design_rules_get"},
            {"tool":"design_rules_preview","arguments":{"min_copper_width":0.1,"min_copper_clearance":0.1}},
            {"tool":"design_rules_preview","arguments":{"min_copper_width":0.09,"min_copper_clearance":0.1}},
            {"tool":"design_rules_preview","arguments":{"min_annular_ring":0.07,"min_drill_diameter":0.15}},
            {"tool":"design_rules_preview","arguments":{"solder_resist":"none"}},
            {"tool":"design_rules_get"},
            {"tool":"project_save"}
        ]),
        &["--workspace", root.join("ws").to_str().unwrap()],
    );
    let rows = records(&output);
    assert!(
        output.status.success(),
        "{:?} {}",
        rows.last(),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = |i: usize| &rows[i]["response"]["structuredContent"]["result"];
    assert_eq!(report(7), report(12));
    let base = &report(7)["pad_escape"];
    assert_eq!(base, &report(6)["pad_escape"]);
    assert_eq!(base, &report(8)["pad_escape"]["before"]);
    assert_eq!(base["checked_rings"], 1, "{base}");
    assert_eq!(base["trace_blocked_and_via_center_excluded"], 1);
    let pad = &base["findings"][0];
    assert_eq!(pad["pad"], "U1.B2");
    assert_eq!(pad["net"], "SENSE");
    assert_eq!(pad["layer"], "bot_cu");
    assert_eq!(pad["position"], json!({"x":30.0,"y":15.0}));
    assert_eq!(pad["neighbors"].as_array().unwrap().len(), 8);
    assert_eq!(pad["best_trace_margin_mm"], -0.3);
    assert_eq!(pad["mask_to_trace_upper_bound_mm"], 0.0);
    assert_eq!(base["mask_to_trace"]["tightest_upper_bound_mm"], 0.0);
    assert_eq!(pad["via_diameter_margin_upper_bound_mm"], -0.3);
    let tangent = &report(8)["pad_escape"]["after"];
    assert_eq!(tangent["zero_trace_margin"], 1);
    assert_eq!(tangent["trace_blocked"], 0);
    assert_eq!(tangent["findings"][0]["best_trace_margin_mm"], 0.0);
    let spare = &report(9)["pad_escape"]["after"];
    assert_eq!(spare["checked_rings"], 1);
    assert_eq!(tangent["findings"][0]["mask_to_trace_upper_bound_mm"], 0.05);
    assert_eq!(spare["findings"], json!([]));
    let mask = &spare["mask_to_trace"];
    assert_eq!(mask["checked_rings"], 1);
    assert_eq!(mask["tightest_upper_bound_mm"], 0.055);
    assert_eq!(mask["pads_at_limit"], json!(["U1.B2"]));
    let bare = &report(11)["pad_escape"]["after"];
    assert_eq!(bare["mask_to_trace"]["checked_rings"], 0);
    assert!(bare["mask_to_trace"]["tightest_upper_bound_mm"].is_null());
    assert!(bare["findings"][0]["mask_to_trace_upper_bound_mm"].is_null());
    assert_eq!(bare["trace_blocked"], 1);
    let via = &report(10)["pad_escape"]["after"];
    assert_eq!(via["trace_blocked"], 1);
    assert_eq!(via["trace_blocked_and_via_center_excluded"], 0);
    assert_eq!(via["findings"][0]["via_center_excluded"], false);
}

#[test]
fn a_project_in_use_can_be_read_but_not_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let project = crate::common::copy_test_project("Gerber Test", tmp.path());
    let lpp = project.to_str().unwrap();
    let workspace = tmp.path().join("ws");
    let workspace = workspace.to_str().unwrap();
    // A server which has the project open until its input ends.
    let mut server = Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"))
        .args(["--workspace", workspace, "--project", lpp])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let lock = project.with_file_name(".lock");
    for _ in 0..600 {
        if lock.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let call = |tool: &str, arguments: &str, more: &[&str]| {
        let mut args = vec!["--workspace", workspace, "--project", lpp];
        args.extend_from_slice(more);
        args.extend(["call", tool, arguments]);
        run(&args)
    };
    let refused = call("board_get", "{}", &[]);
    let read = call("board_get", "{}", &["--read-only"]);
    let written = call("schematic_add", r#"{"name":"New"}"#, &["--read-only"]);
    let both = call("board_get", "{}", &["--read-only", "--save"]);
    drop(server.stdin.take());
    server.wait().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("locked"));
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert!(records(&read)[0]["response"]["structuredContent"]["result"]["devices"].is_array());
    // An edit lives only in this process.
    assert_eq!(written.status.code(), Some(3));
    assert!(!both.status.success());
}

#[test]
fn undo_and_checkpoints_span_command_line_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let project = crate::common::copy_test_project("Gerber Test", tmp.path());
    let lpp = project.to_str().unwrap();
    // Each call is a process of its own.
    let call = |tool: &str, arguments: Value, save: bool| {
        let arguments = arguments.to_string();
        let mut args = vec!["call", tool, &arguments, "--project", lpp];
        if save {
            args.push("--save");
        }
        let output = run(&args);
        let mut rows = records(&output);
        (
            output.status.code().unwrap(),
            rows.remove(0)["response"]["structuredContent"].take(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let pages = || {
        call("project_summary", json!({}), false).1["result"]["schematics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let names = pages();
    let with = |more: &[&str]| {
        let mut all = names.clone();
        all.extend(more.iter().map(|s| (*s).to_owned()));
        all
    };
    assert_eq!(call("schematic_add", json!({"name":"First"}), true).0, 0);
    let (status, kept, _) = call(
        "checkpoint_create",
        json!({"name":"first","note":"One page added"}),
        false,
    );
    // A checkpoint is on disk without a save.
    assert_eq!(status, 0, "{kept}");
    assert_eq!(call("schematic_add", json!({"name":"Second"}), true).0, 0);
    assert_eq!(pages(), with(&["First", "Second"]));

    let history = call("history", json!({}), false).1;
    let entries = history["result"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{history}");
    assert_eq!(entries[1]["text"], "AI: schematic_add");
    assert_eq!(history["result"]["checkpoints"][0]["name"], "first");
    assert_eq!(
        history["result"]["checkpoints"][0]["note"],
        "One page added"
    );

    // Without a save the undo ends with the process and says so.
    assert_eq!(call("undo", json!({}), false).0, 3);
    assert_eq!(pages(), with(&["First", "Second"]));
    assert_eq!(call("undo", json!({}), true).0, 0);
    assert_eq!(pages(), with(&["First"]));
    assert_eq!(call("redo", json!({}), true).0, 0);
    let (_, restored, _) = call("checkpoint_restore", json!({"name":"first"}), true);
    assert_eq!(restored["outcome"], "complete", "{restored}");
    assert_eq!(pages(), with(&["First"]));
    // Restoring is a step as well.
    assert_eq!(call("undo", json!({}), true).0, 0);
    assert_eq!(pages(), with(&["First", "Second"]));

    let (status, missing, _) = call("checkpoint_restore", json!({"name":"other"}), false);
    assert_eq!(status, 1);
    let message = missing["error"]["message"].as_str().unwrap();
    assert!(message.contains("Checkpoints: first"), "{message}");

    // An edit of another program is reported and can be undone.
    let sheet = project.parent().unwrap().join("project/metadata.lp");
    let text = std::fs::read_to_string(&sheet).unwrap();
    std::fs::write(&sheet, text.replace("(author \"", "(author \"Other ")).unwrap();
    let (_, seen, stderr) = call("history", json!({}), false);
    assert!(stderr.contains("Another program changed"), "{stderr}");
    let warning = seen["warnings"][0].as_str().unwrap();
    assert!(warning.contains("Another program changed 1 file"), "{seen}");
    assert_eq!(call("undo", json!({}), true).0, 0);
    assert_eq!(std::fs::read_to_string(&sheet).unwrap(), text);
    assert_eq!(call("undo", json!({"steps":10}), true).0, 0);
    assert_eq!(pages(), names);
    let (_, left, _) = call("checkpoint_remove", json!({"name":"first"}), false);
    assert_eq!(left["result"]["checkpoints"], json!([]));
}

#[test]
fn design_review_one_snapshot_for_ordered_pages_with_geometry_and_optional_images() {
    // Includes an embedded image. The other page uses the canvas renderer.
    let tmp = tempfile::tempdir().unwrap();
    let project = crate::common::copy_test_project("Gerber Test", tmp.path());
    let path = tmp.path().join("review.json");
    let output = batch(
        &path,
        json!([
            {"tool":"schematic_add","arguments":{"name":"Extra"}},
            {"tool":"history"},
            {"tool":"schematic_get","arguments":{"schematic":"Main"}},
            {"tool":"design_review","arguments":{"schematic":"Main","check_export_fields":true,"width":320,"height":240}},
            {"tool":"design_review","arguments":{"schematics":["Extra","0"],"check_export_fields":true,"include_geometry":true,"include_images":true,"width":320,"height":240}},
            {"tool":"design_review","arguments":{"schematics":["Main","Extra"]}},
            {"tool":"design_review","arguments":{"include_images":false,"include_geometry":true}},
            {"tool":"history"},
            {"tool":"render","arguments":{"schematic":"1","width":320,"height":240}},
            {"tool":"project_save"},
            {"tool":"design_review","arguments":{"schematics":["Extra"]}}
        ]),
        &["--project", project.to_str().unwrap()],
    );
    let rows = records(&output);
    assert!(
        output.status.success(),
        "{:?} {}",
        rows.last(),
        String::from_utf8_lossy(&output.stderr)
    );
    let response = |i: usize| &rows[i]["response"];
    let result = |i: usize| &rows[i]["response"]["structuredContent"]["result"];
    assert_eq!(result(1), result(7));
    assert_eq!(
        response(1)["structuredContent"]["revision"],
        response(7)["structuredContent"]["revision"]
    );
    let group = result(4);
    assert_eq!(group["unsaved_changes"], true);
    assert_eq!(result(10)["unsaved_changes"], false);
    assert_eq!(result(10)["pages"].as_array().unwrap().len(), 1);
    let extra = &group["pages"][0];
    let main = &group["pages"][1];
    assert_eq!(extra["page"], "Extra");
    assert_eq!(extra["render"], *result(8));
    assert_eq!(extra["layout_outcome"], "complete");
    assert_eq!(main["page"], "Main");
    assert_eq!(main["geometry"], *result(2));
    assert_eq!(group["erc"], result(3)["erc"]);
    assert_eq!(group["erc"]["scope"], "project");
    assert!(group["partial_reasons"].is_array());
    assert!(main.get("erc").is_none());
    assert_eq!(main["render"]["images"][0]["index"], 1);
    assert_eq!(response(4)["content"].as_array().unwrap().len(), 3);
    assert_eq!(response(4)["content"][1], response(8)["content"][1]);
    assert_eq!(response(4)["content"][2], response(3)["content"][1]);
    let mut copy = main.clone();
    copy["render"]["images"][0]["index"] = json!(0);
    for (k, v) in result(3).as_object().unwrap() {
        // Review-level fields; pages carry layout_outcome instead.
        if !["erc", "unsaved_changes", "partial_reasons"].contains(&k.as_str()) {
            assert_eq!(copy[k], *v, "Changed field {k}");
        }
    }
    for i in [5, 6] {
        assert_eq!(response(i)["content"].as_array().unwrap().len(), 1);
    }
    let lite = &result(5)["pages"][0];
    assert!(lite.get("render").is_none() && lite.get("geometry").is_none());
    assert_eq!(lite["connectivity"], main["connectivity"]);
    assert!(result(6).get("render").is_none());
    assert_eq!(result(6)["geometry"], *result(2));

    let refused = batch(
        &path,
        json!([
            {"tool":"design_review","arguments":{"schematics":[]}},
            {"tool":"design_review","arguments":{"schematics":["Main"],"schematic":"Main"}},
            {"tool":"design_review","arguments":{"schematics":["Main","0"]}},
            {"tool":"design_review","arguments":{"schematics":[" "]}},
            {"tool":"design_review","arguments":{"schematics":["Main"],"width":300}},
            {"tool":"design_review","arguments":{"schematics":["Main","Extra","A","B","C"],"include_images":true,"width":4096,"height":4096}},
            {"tool":"design_review","arguments":{"schematics":vec!["Main";65]}},
            {"tool":"design_review","arguments":{"schematics":["Main","unknown"]}},
            {"tool":"history"}
        ]),
        &[
            "--project",
            project.to_str().unwrap(),
            "--continue-on-error",
        ],
    );
    assert!(!refused.status.success());
    let errors = records(&refused);
    assert_eq!(errors.len(), 9);
    for (i, row) in errors[..8].iter().enumerate() {
        let body = &row["response"]["structuredContent"];
        assert_eq!(
            body["error"]["kind"],
            if i == 7 {
                "not_found"
            } else {
                "invalid_argument"
            },
            "{body}"
        );
        assert_eq!(body["revision"], 0);
        assert!(body.get("result").is_none());
    }
    assert_eq!(errors[8]["response"]["structuredContent"]["revision"], 0);

    let out = tmp.path().join("first.png");
    let multiple = run(&[
        "--project",
        project.to_str().unwrap(),
        "call",
        "design_review",
        r#"{"schematics":["0","1"],"include_images":true,"width":200,"height":120}"#,
        "--png",
        out.to_str().unwrap(),
    ]);
    assert!(!multiple.status.success());
    assert!(String::from_utf8_lossy(&multiple.stderr).contains("single review page"));
    assert!(!out.exists());
}

#[test]
fn png_directory_follows_image_indices_and_reserves_batch_paths_before_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let project = crate::common::copy_test_project("Gerber Test", tmp.path());
    let path = tmp.path().join("calls.json");
    let single = tmp.path().join("sheets");
    let all = tmp.path().join("batch");
    let input =
        json!({"schematics":["Extra","Main"], "include_images":true,"width":320,"height":240});
    let source = batch(
        &path,
        json!([
            {"tool":"schematic_add","arguments":{"name":"Extra"}},
            {"tool":"project_save"},
            {"tool":"design_review","arguments": input}
        ]),
        &["--project", project.to_str().unwrap()],
    );
    assert!(source.status.success());
    let reference = &records(&source)[2]["response"];
    let bytes = |n: usize| {
        base64::engine::general_purpose::STANDARD
            .decode(reference["content"][n + 1]["data"].as_str().unwrap())
            .unwrap()
    };
    assert_ne!(bytes(0), bytes(1));
    let check = |row: &Value, root: &Path, prefix: &str| {
        let response = &row["response"];
        assert_eq!(response["content"], json!([reference["content"][0]]));
        let mut result = response["structuredContent"]["result"].clone();
        let paths = result.as_object_mut().unwrap().remove("png_paths").unwrap();
        assert_eq!(result, reference["structuredContent"]["result"]);
        assert_eq!(paths.as_array().unwrap().len(), 2);
        for n in 0..2 {
            let path = root.join(format!("{prefix}{n:03}.png"));
            assert_eq!(result["pages"][n]["render"]["images"][0]["index"], n);
            assert_eq!(paths[n], json!(path));
            assert_eq!(std::fs::read(path).unwrap(), bytes(n));
        }
    };
    let one = |args: &Value| {
        run(&[
            "--project",
            project.to_str().unwrap(),
            "call",
            "design_review",
            &args.to_string(),
            "--png-dir",
            single.to_str().unwrap(),
        ])
    };
    for args in [
        json!({"schematics":["Extra"]}),
        json!({"schematic":"unknown"}),
    ] {
        assert!(!one(&args).status.success());
        assert!(!single.exists());
    }
    // An empty directory will do.
    std::fs::create_dir(&single).unwrap();
    let output = one(&input);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    check(&records(&output)[0], &single, "");
    std::fs::write(single.join("000.png"), b"keep").unwrap();
    assert!(!one(&input).status.success());
    assert_eq!(std::fs::read(single.join("000.png")).unwrap(), b"keep");

    let args = [
        "--project",
        project.to_str().unwrap(),
        "--png-dir",
        all.to_str().unwrap(),
    ];
    let output = batch(
        &path,
        json!([
            {"tool":"history"},
            {"tool":"design_review","arguments":input},
            {"tool":"render","arguments":{
                "schematic":{"$ref":"1#/structuredContent/result/pages/1/page"},
                "width":320,"height":240
            }}
        ]),
        &args,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = records(&output);
    assert!(
        rows[0]["response"]["structuredContent"]["result"]
            .get("png_paths")
            .is_none()
    );
    check(&rows[1], &all, "001-");
    let third = all.join("002-000.png");
    assert_eq!(
        rows[2]["response"]["structuredContent"]["result"]["png_paths"],
        json!([third])
    );
    assert_eq!(std::fs::read(third).unwrap(), bytes(1));

    let refused = batch(
        &path,
        json!([
            {"tool":"schematic_add","arguments":{"name":"Blocked"}},
            {"tool":"project_save"}
        ]),
        &args,
    );
    assert!(!refused.status.success() && refused.stdout.is_empty());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("is not empty"));
    let missing = run(&[
        "--project",
        project.to_str().unwrap(),
        "call",
        "schematic_get",
        r#"{"schematic":"Blocked"}"#,
    ]);
    assert_eq!(
        records(&missing)[0]["response"]["structuredContent"]["error"]["kind"],
        "not_found"
    );
}

#[test]
fn png_directory_rejects_ambiguous_destinations_and_installing_a_part() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("images");
    let target = dir.to_str().unwrap();
    for args in [
        vec!["call", "render", "--png", "first.png", "--png-dir", target],
        vec![
            "call",
            "part_import",
            r#"{"lcsc":"C1"}"#,
            "--png-dir",
            target,
        ],
        vec!["call", "project_save", "--png-dir", target],
    ] {
        let output = run(&args);
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{args:?}"
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("--png-dir"));
        assert!(!dir.exists());
    }
}

#[test]
fn reopening_the_startup_workspace_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let ws = ws.to_str().unwrap();
    let output = batch(
        &dir.path().join("calls.json"),
        serde_json::json!([
            {"tool":"workspace_create","arguments":{"path":ws}},
            {"tool":"workspace_open","arguments":{"path":ws}}
        ]),
        &["--workspace", ws],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    for record in records(&output) {
        assert_eq!(record["response"]["isError"], false, "{record}");
    }
}
