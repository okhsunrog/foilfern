//! End-to-end test over stdio: runs the `foilfern-mcp` binary as child
//! process and talks to it with the rmcp client.

use std::path::Path;

use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ReadResourceRequestParams,
    ResourceContents,
};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};

async fn call(client: &RunningService<RoleClient, ()>, tool: &str, args: Value) -> CallToolResult {
    let args = match args {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
        .await
        .unwrap_or_else(|e| panic!("{tool}: {e}"))
}

/// Calls a tool which must succeed; returns the `result` of the envelope.
async fn call_ok(
    client: &RunningService<RoleClient, ()>,
    tool: &'static str,
    args: Value,
) -> Value {
    let res = call(client, tool, args).await;
    let envelope = res.structured_content.clone().expect("structured content");
    assert_ne!(res.is_error, Some(true), "{tool} failed: {envelope:#}");
    let reviewed_layout = tool == "design_preview"
        && envelope["outcome"] == "partial"
        && envelope["result"]["annotation_overlaps"]
            .as_array()
            .is_some_and(|overlaps| !overlaps.is_empty());
    assert!(
        envelope["outcome"] == "complete" || reviewed_layout,
        "{tool}: {envelope:#}"
    );
    assert!(
        matches!(res.content.first(), Some(ContentBlock::Text(_))),
        "{tool}: text summary first"
    );
    envelope["result"].clone()
}

#[tokio::test]
async fn stdio_serves_modern_discovery_and_legacy_initialization() {
    use rmcp::model::ProtocolVersion;
    use rmcp::{ClientLifecycleMode, ClientServiceExt};
    let mut catalogs = Vec::new();
    for (lifecycle, expected) in [
        (
            ClientLifecycleMode::Initialize,
            ProtocolVersion::V_2025_11_25,
        ),
        (
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
            ProtocolVersion::V_2026_07_28,
        ),
    ] {
        let cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
        let client =
            ().serve_with_lifecycle(TokioChildProcess::new(cmd).unwrap(), lifecycle)
                .await
                .unwrap();
        assert_eq!(client.peer_info().unwrap().protocol_version, expected);
        let tools = client.list_all_tools().await.unwrap();
        assert!(tools.iter().any(|tool| tool.name == "jobs_configure"));
        let bytes = serde_json::to_vec(&tools).unwrap();
        let design_bytes = serde_json::to_vec(
            tools
                .iter()
                .find(|tool| tool.name == "design_preview")
                .unwrap(),
        )
        .unwrap()
        .len();
        eprintln!(
            "protocol={expected}, tools={}, catalog_bytes={}, design_preview_bytes={design_bytes}",
            tools.len(),
            bytes.len()
        );
        if expected == ProtocolVersion::V_2026_07_28
            && let Some(path) = std::env::var_os("FOILFERN_TOOL_CATALOG_FILE")
        {
            std::fs::write(path, &bytes).unwrap();
        }
        catalogs.push(bytes);
        let info = call_ok(&client, "server_info", json!({})).await;
        assert!(info["api_capability_version"].is_u64());
        let invalid = call(&client, "server_info", json!({"unknown":true})).await;
        assert_eq!(invalid.is_error, Some(true));
        assert_eq!(
            invalid.structured_content.unwrap()["error"]["kind"],
            "invalid_argument"
        );
        client.cancel().await.unwrap();
    }
    assert_eq!(catalogs[0], catalogs[1]);
}

#[tokio::test]
async fn stdio_configures_native_jobs_and_exports_a_fresh_project() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let project = call_ok(
        &client,
        "project_create",
        json!({"name":"Output jobs","directory":tmp.path().join("native")}),
    )
    .await;
    assert_eq!(
        call_ok(&client, "jobs_list", json!({})).await["jobs"],
        json!([])
    );
    let request =
        json!({"name":"Mechanical","preset":"step","output_path":"mechanical.step","board":"0"});
    let created = call_ok(&client, "jobs_configure", request.clone()).await;
    let uuid = created["job"]["uuid"].clone();
    let repeat = call_ok(&client, "jobs_configure", request).await;
    assert_eq!(repeat["changed"], false);
    assert_eq!(repeat["job"]["uuid"], uuid);
    assert_eq!(repeat["change_count"], 0);
    call_ok(
        &client,
        "jobs_configure",
        json!({"job":uuid,"output_path":"board.step"}),
    )
    .await;
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "jobs_list", json!({"job":uuid})).await["jobs"][0]["output_path"],
        "mechanical.step"
    );
    call_ok(&client, "redo", json!({})).await;
    let before = call_ok(&client, "jobs_list", json!({"include_settings":true})).await;
    let invalid = call(
        &client,
        "jobs_configure",
        json!({"job":uuid,"output_path":"wrong.svg"}),
    )
    .await;
    assert_eq!(invalid.is_error, Some(true));
    assert_eq!(
        call_ok(&client, "jobs_list", json!({"include_settings":true})).await,
        before
    );
    call_ok(&client,"jobs_configure",json!({"preset":"board_rendering_png","name":"Board image","output_path":"board.png","board":"0"})).await;
    let drawing = json!({"preset":"board_assembly_pdf","name":"Assembly",
        "output_path":"assembly.pdf","side":"top","include_values":false});
    let created = call_ok(&client, "jobs_configure", drawing.clone()).await;
    let pages = created["job"]["output_plan"]["files"][0]["pages"]
        .as_array()
        .unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0]["view_from"], "top");
    let inspect = json!({"job":"Assembly","include_settings":true});
    let hidden = call_ok(&client, "jobs_list", inspect.clone()).await;
    let layers = &hidden["jobs"][0]["settings"]["Graphics"]["content"][0]["layers"];
    assert!(layers.get("board_names_top").is_some());
    assert!(layers.get("board_values_top").is_none());
    let same = call_ok(&client, "jobs_configure", drawing.clone()).await;
    assert_eq!(same["changed"], false);
    call_ok(
        &client,
        "jobs_configure",
        json!({"job":"Assembly","include_values":true}),
    )
    .await;
    let restored = call_ok(&client, "jobs_list", inspect).await;
    let layers = &restored["jobs"][0]["settings"]["Graphics"]["content"][0]["layers"];
    assert!(layers.get("board_values_top").is_some());
    assert!(layers.get("board_values_bottom").is_none());
    assert_eq!(
        call_ok(&client, "jobs_configure", drawing).await["job"],
        created["job"]
    );
    let bottom = call_ok(
        &client,
        "jobs_configure",
        json!({"preset":"board_rendering_png",
        "name":"Bottom","side":"bottom","output_path":"bottom.png"}),
    )
    .await;
    let files = bottom["job"]["output_plan"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0]["path"].as_str().unwrap().ends_with("bottom.png"));
    assert_eq!(files[0]["pages"][0]["view_from"], "bottom");
    let html = json!({"preset":"interactive_bom","name":"Board parts","board":"0",
        "output_path":"parts_{{BOARD}}_{{VARIANT}}.html","custom_attributes":["MANUFACTURER"],
        "show_fabrication":false});
    let bom = call_ok(&client, "jobs_configure", html.clone()).await;
    let plan = &bom["job"]["output_plan"];
    assert_eq!(plan["complete"], true);
    assert_eq!(plan["output_count"], 1);
    let file = &plan["files"][0];
    assert_eq!(file["kind"], "interactive_bom");
    assert!(file["board"].is_string() && file["assembly_variant"].is_string());
    assert!(!file["path"].as_str().unwrap().contains("{{"));
    assert_eq!(
        call_ok(&client, "jobs_configure", html).await["changed"],
        false
    );
    let before = call_ok(&client, "jobs_list", json!({"include_settings":true})).await;
    for invalid in [
        json!({"job":"Board image","side":"top","name":"Truncated"}),
        json!({"job":"Assembly","side":"both"}),
        json!({"job":"Assembly","side":"bottom"}),
        json!({"job":"Bottom","include_values":true}),
        json!({"job":uuid,"side":"top"}),
        json!({"preset":"schematic_pdf","side":"top"}),
        json!({"job":"Board parts","output_path":"invalid.png"}),
        json!({"job":"Board parts","custom_attributes":["MPN","MPN"]}),
        json!({"job":"Board parts","custom_attributes":["bad key"]}),
        json!({"job":"Board parts","side":"bottom"}),
        json!({"job":"Board image","show_fabrication":false}),
        json!({"job":"Board parts","preset":"step"}),
    ] {
        assert_eq!(
            call(&client, "jobs_configure", invalid).await.is_error,
            Some(true)
        );
    }
    assert_eq!(
        call_ok(&client, "jobs_list", json!({"include_settings":true})).await,
        before
    );
    let files = call_ok(
        &client,
        "jobs_run",
        json!({"output_dir":tmp.path().join("exports")}),
    )
    .await;
    assert_eq!(files["output_plan_matches"], true);
    let files = files["files"].as_array().unwrap();
    assert!(files.iter().any(|file| {
        let path = Path::new(file.as_str().unwrap());
        path.extension().is_some_and(|ext| ext == "html")
            && std::fs::read_to_string(path).unwrap().contains("<script")
    }));
    assert!(files.iter().any(|file| {
        let path = Path::new(file.as_str().unwrap());
        path.extension().is_some_and(|ext| ext == "step")
            && std::fs::read(path).unwrap().starts_with(b"ISO-10303-21;")
    }));
    assert!(files.iter().any(|file| {
        let path = Path::new(file.as_str().unwrap());
        path.extension().is_some_and(|ext| ext == "png")
            && std::fs::read(path)
                .unwrap()
                .starts_with(b"\x89PNG\r\n\x1a\n")
    }));
    assert!(files.iter().any(|file| {
        let path = Path::new(file.as_str().unwrap());
        path.extension().is_some_and(|ext| ext == "pdf")
            && std::fs::read(path).unwrap().starts_with(b"%PDF-")
    }));
    let before = call_ok(&client, "jobs_list", json!({"include_settings":true})).await;
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    assert_eq!(
        call_ok(&client, "jobs_list", json!({"include_settings":true})).await,
        before
    );
    call_ok(&client, "project_close", json!({})).await;
    if let Some(cli) = crate::common::upstream_cli() {
        let (ok, text) = crate::common::run_cli(
            &cli,
            &[
                "open-project",
                "--strict",
                project["path"].as_str().unwrap(),
            ],
        );
        assert!(ok, "{text}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_legend_search_checks_obstacles_and_replays_one_patch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(
        &client,
        "project_create",
        json!({"name":"Legend search","directory":tmp.path().join("native")}),
    )
    .await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"R-0805","designator":"R1"}),
    )
    .await;
    call_ok(
        &client,
        "device_place",
        json!({"component":"R1","position":{"x":10,"y":10}}),
    )
    .await;
    call_ok(
        &client,
        "board_set_outline",
        json!({"width":30,"height":20}),
    )
    .await;
    call_ok(
        &client,
        "board_polygon_add",
        json!({"layer":"brd_cutouts","vertices":[
            {"x":3,"y":13},{"x":8,"y":13},{"x":8,"y":18},{"x":3,"y":18}
        ]}),
    )
    .await;
    let mut before = call_ok(&client, "board_legend_list", json!({})).await;
    let target = before["texts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["rendered_text"] == "R1")
        .unwrap()["target"]
        .clone();
    let board = call_ok(&client, "board_get", json!({"include_pads":true})).await;
    let pad = board["devices"][0]["pads"][0]["position"].clone();
    call_ok(
        &client,
        "board_text_move",
        json!({"target":target,"position":pad}),
    )
    .await;
    before = call_ok(&client, "board_legend_list", json!({})).await;
    let request = json!({"version":1,"compare_images":true,"board_layout":{"legend_placements":[{"target":target,"candidates":[
        {"position":{"x":-10,"y":10}}, {"position":pad}, {"position":{"x":10,"y":10}}, {"position":{"x":5,"y":15}}, {"position":{"x":25,"y":15},"rotation":0}
    ]}]}});
    let schematic_before = call_ok(&client, "schematic_get", json!({})).await;
    let preview_reply = call(&client, "design_preview", request.clone()).await;
    let images: Vec<_> = preview_reply
        .content
        .iter()
        .filter_map(|item| item.as_image())
        .collect();
    assert_eq!(images.len(), 2);
    assert_ne!(images[0].data, images[1].data);
    assert_eq!(
        call_ok(&client, "schematic_get", json!({})).await,
        schematic_before
    );
    let proposed = preview_reply.structured_content.unwrap()["result"].clone();
    let report = &proposed["board_layout"]["legend_placements"][0];
    let validation = &proposed["board_layout"]["validation"];
    assert!(
        validation["before"]["warnings"].as_u64().unwrap()
            > validation["after"]["warnings"].as_u64().unwrap(),
        "{validation:#}"
    );
    assert_eq!(report["applicable"], true, "{proposed:#}");
    assert_eq!(report["edit"]["target"], target);
    assert_eq!(report["edit"]["component"], "R1");
    assert_eq!(report["edit"]["rendered_text"], "R1");
    assert_eq!(report["edit"]["changed"], true);
    assert!(report["edit"]["before"]["bbox"].is_object());
    assert!(report["edit"]["after"]["bbox"].is_object());
    assert_eq!(
        report["attempts"].as_array().unwrap().len(),
        5,
        "{report:#}"
    );
    assert_eq!(report["attempts"][0]["checks"]["outside_board"], true);
    assert_eq!(report["attempts"][1]["checks"]["mask_overlap"], true);
    assert_eq!(report["attempts"][3]["checks"]["outside_board"], true);
    assert!(
        !report["attempts"][2]["checks"]["courtyard_overlaps"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        call_ok(&client, "board_legend_list", json!({})).await,
        before
    );
    call_ok(
        &client,
        "design_apply",
        json!({"preview":proposed["preview"]}),
    )
    .await;
    let after = call_ok(&client, "board_legend_list", json!({})).await;
    let moved = after["texts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["target"] == target)
        .unwrap();
    assert_eq!(moved["position"], json!({"x":25.0,"y":15.0}));
    assert_eq!(
        call_ok(&client, "board_get", json!({"include_pads":true})).await,
        board
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "board_legend_list", json!({})).await,
        before
    );
    call_ok(&client, "redo", json!({})).await;
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let repeated = call_ok(&client, "design_preview", request).await;
    assert_eq!(repeated["diff"], json!([]));
    assert_eq!(
        call_ok(&client, "board_legend_list", json!({})).await,
        after
    );
    let blocked = call_ok(&client,"design_preview",json!({"version":1,"board_layout":{"legend_placements":[{"target":target,"candidates":[{"position":{"x":-10,"y":10}}]}]}})).await;
    assert_eq!(blocked["board_layout"]["applicable"], false);
    let refused = call(
        &client,
        "design_apply",
        json!({"preview":blocked["preview"]}),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(
        call_ok(&client, "board_legend_list", json!({})).await,
        after
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_repair_search_deduplicates_groups_and_publishes_a_checked_candidate() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(&client, "project_create", json!({"name":"Repair search"})).await;
    for (designator, x) in [("R1", 5), ("R2", 15)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":designator}),
        )
        .await;
        call_ok(
            &client,
            "device_place",
            json!({"component":designator,"position":{"x":x,"y":10},"rotation":90}),
        )
        .await;
    }
    for (net, pins) in [("A", ["R1.1", "R2.1"]), ("B", ["R1.2", "R2.2"])] {
        call_ok(&client, "connect", json!({"net":net,"pins":pins})).await;
    }
    call_ok(
        &client,
        "board_set_outline",
        json!({"width":30,"height":20}),
    )
    .await;
    let trace = call_ok(
        &client,
        "trace_add",
        json!({"from":"R1.2","to":"R2.2","layer":"top","width":0.2}),
    )
    .await;
    let id = &trace["traces"][0]["uuid"];
    let before = call_ok(&client, "board_get", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let mut request = json!({
        "target":"A", "groups":[[id],[id]],
        "region":{"min":{"x":3,"y":7},"max":{"x":17,"y":13}},
        "rip_up_region":{"min":{"x":4,"y":10.5},"max":{"x":16,"y":12}},
        "route":{"layers":["top"]},"neighbor_route":{"layers":["top"]},
        "joint_route":{"layers":["top"]},
        "trace_requirements":[
            {"path":{"from":"R1.2","to":"R2.2"},"max_length_mm":10.1,"max_layer_changes":0},
            {"path":{"from":"R1.1","to":"R2.1"}}
        ],
    });
    let poll = |search: Value| {
        let client = &client;
        async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let status =
                        call_ok(client, "routing_repair_status", json!({"search":search})).await;
                    if status["phase"] == "finished" {
                        break status;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap()
        }
    };
    request["trace_requirements"][0]["max_length_mm"] = json!(9.9);
    let strict = call_ok(&client, "routing_repair_start", request.clone()).await;
    let rejected = poll(strict["search"].clone()).await;
    assert_eq!(rejected["candidates"], json!([]));
    assert_eq!(rejected["trials"][0]["target_unrouted"], 0);
    assert_eq!(rejected["trials"][0]["validation"]["acceptable"], false);
    assert_eq!(
        rejected["trials"][0]["trace_requirements"][0]["after"]["met"],
        false
    );
    assert_eq!(
        rejected["trials"][0]["trace_requirements"][1]["after"]["met"],
        true
    );

    request["trace_requirements"][0]["max_length_mm"] = json!(10.1);
    let started = call_ok(&client, "routing_repair_start", request).await;
    assert_eq!(started["planned_trials"], 2);
    let status = poll(started["search"].clone()).await;
    assert_eq!(status["stop_reason"], "completed", "{status:#}");
    assert_eq!(status["completed_trials"], 2);
    assert_eq!(status["trials"][0]["validation"]["acceptable"], true);
    assert_eq!(status["trials"][0]["strategy"], "sequential");
    assert_eq!(status["trials"][1]["strategy"], "joint");
    assert_eq!(
        status["trials"][1]["validation"]["acceptable"], true,
        "{status:#}"
    );
    assert_eq!(status["trials"][0]["rip_up"], status["trials"][1]["rip_up"]);
    assert_eq!(status["candidates"][0]["groups"], json!([0]));
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    let joint = status["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["strategy"] == "joint")
        .unwrap();
    let candidate = &joint["candidate"];
    let preview = call_ok(&client, "routing_preview", json!({"candidate":candidate})).await;
    assert!(preview["mutation_count"].as_u64().unwrap() > 0);
    assert_eq!(preview["repair"]["strategy"], "joint");
    let paths = &preview["repair"]["trace_requirements"];
    assert_eq!(paths[0]["before"]["length_mm"], 10.0);
    assert_eq!(paths[0]["after"]["length_mm"], 10.0);
    assert_eq!(paths[0]["after"]["met"], true);
    assert_eq!(paths[1]["before"]["met"], false);
    assert_eq!(paths[1]["after"]["met"], true);
    assert_eq!(preview["repair"]["joint"]["rip_up"], json!([id]));
    assert_eq!(
        call_ok(&client, "routing_apply", json!({"candidate":candidate})).await["validation"]["after"]
            ["unrouted"],
        0
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);

    let launch = |pad| json!({"from":pad,"layer":"top","radius":0.8,"max_sites":2});
    let mut paired = json!({
        "target":"A","groups":[[id]],
        "region":{"min":{"x":3,"y":7},"max":{"x":17,"y":13}},
        "rip_up_region":{"min":{"x":4,"y":8},"max":{"x":16,"y":12}},
        "neighbor_region":{"min":{"x":3,"y":7},"max":{"x":17,"y":13}},
        "joint_route":{"via_drill":0.3,"via_size":0.6,"layers":["top","bottom"]},
        "target_launch_search":launch("R1.1"),
        "neighbor_launch_search":launch("R2.1"),
        "max_trials":2,
    });
    let invalid = call(&client, "routing_repair_start", paired.clone()).await;
    assert_eq!(invalid.is_error, Some(true));
    paired["neighbor_launch_search"] = launch("R1.2");
    let started = call_ok(&client, "routing_repair_start", paired).await;
    let status = poll(started["search"].clone()).await;
    assert_eq!(status["completed_trials"], 2, "{status:#}");
    for trial in status["trials"].as_array().unwrap() {
        assert_eq!(trial["strategy"], "joint");
        assert_eq!(trial["rip_up"], json!([id]));
        assert_ne!(
            trial["target_launch"]["position"],
            trial["neighbor_launch"]["position"]
        );
    }
    let choice = &status["candidates"][0];
    let diagnosis = call_ok(
        &client,
        "routing_diagnose",
        json!({
            "net":"A", "repair":{
                "region":{"min":{"x":3,"y":7},"max":{"x":17,"y":13}},
                "rip_up_region":{"min":{"x":4,"y":8},"max":{"x":16,"y":12}},
                "editable_nets":["B"],"evidence_search":started["search"],
            }
        }),
    )
    .await;
    assert_eq!(
        diagnosis["repair"]["next_actions"],
        json!([]),
        "{diagnosis:#}"
    );
    let preview = call_ok(
        &client,
        "routing_preview",
        json!({"candidate":choice["candidate"]}),
    )
    .await;
    assert_eq!(
        preview["repair"]["neighbor_launch"],
        choice["neighbor_launch"]
    );
    assert_eq!(preview["validation"]["after"]["unrouted"], 0);
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);

    call_ok(&client, "trace_remove", json!({"uuids":[id]})).await;
    call_ok(
        &client,
        "trace_add",
        json!({
            "from":"R1.2","to":"R2.2","layer":"top","width":0.2,
            "points":[{"x":6,"y":11},{"x":14,"y":11}]
        }),
    )
    .await;
    let source = call_ok(&client, "board_get", json!({})).await;
    let traces = source["traces"].as_array().unwrap();
    let branch = traces
        .iter()
        .find(|trace| trace["from"]["junction"].is_string() && trace["to"]["junction"].is_string())
        .unwrap();
    let (a, b) = (&branch["from"]["junction"], &branch["to"]["junction"]);
    let mut anchored = json!({
        "target":"A", "groups":[[branch["uuid"]]],
        "neighbor_anchors":[{"group":0,"from":{"junction":a},"to":{"junction":b}}],
        "region":{"min":{"x":3,"y":7},"max":{"x":17,"y":13}},
        "rip_up_region":{"min":{"x":5,"y":10.5},"max":{"x":15,"y":12}},
        "route":{"layers":["top"]},"neighbor_route":{"layers":["top"]},
        "joint_route":{"layers":["top"]},
    });
    anchored["neighbor_anchors"][0]["to"] = json!({"pad":"R2.2"});
    let invalid = call(&client, "routing_repair_start", anchored.clone()).await;
    assert_eq!(invalid.is_error, Some(true));
    assert!(
        invalid.structured_content.unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("single branch")
    );
    anchored["neighbor_anchors"][0]["to"] = json!({"junction":b});
    let started = call_ok(&client, "routing_repair_start", anchored).await;
    let status = poll(started["search"].clone()).await;
    let selected = status["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["strategy"] == "joint")
        .unwrap_or_else(|| panic!("{status:#}"));
    assert_eq!(call_ok(&client, "board_get", json!({})).await, source);
    let preview = call_ok(
        &client,
        "routing_preview",
        json!({"candidate":selected["candidate"]}),
    )
    .await;
    let wire = &preview["repair"]["neighbor_branches"][0];
    assert_eq!(wire["p1"]["Junction"], *a);
    assert_eq!(wire["p2"]["Junction"], *b);
    call_ok(
        &client,
        "routing_apply",
        json!({"candidate":selected["candidate"]}),
    )
    .await;
    let after = call_ok(&client, "board_get", json!({})).await;
    let after_traces = after["traces"].as_array().unwrap();
    assert_eq!(after["air_wires"], json!([]));
    assert!(
        !after_traces
            .iter()
            .any(|trace| trace["uuid"] == branch["uuid"])
    );
    for anchor in [a, b] {
        assert!(after_traces.iter().any(|trace| {
            !traces.iter().any(|old| old["uuid"] == trace["uuid"])
                && (trace["from"]["junction"] == *anchor || trace["to"]["junction"] == *anchor)
        }));
    }
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, source);

    let mut auto = json!({
        "target":"A",
        "region":{"min":{"x":3,"y":7},"max":{"x":17,"y":13}},
        "neighbor_region":{"min":{"x":4,"y":8},"max":{"x":16,"y":12}},
        "route":{"via_drill":0.3,"via_size":0.6,"layers":["top","bottom"]},
        "target_launch_search":{"from":"R1.1","layer":"top","radius":0.8,"max_sites":2},
        "trace_requirements":[{"path":{"from":"R1.1","to":"R2.1"}}],
    });
    auto["target_launch_search"]["radius"] = json!(1.51);
    let invalid = call(&client, "routing_repair_start", auto.clone()).await;
    assert_eq!(invalid.is_error, Some(true));
    auto["target_launch_search"]["radius"] = json!(0.8);
    let history = call_ok(&client, "history", json!({})).await;
    let started = call_ok(&client, "routing_repair_start", auto).await;
    let status = poll(started["search"].clone()).await;
    let sites = status["launch_sites"].as_array().unwrap();
    assert_eq!(sites.len(), 2, "{status:#}");
    assert_ne!(sites[0]["position"], sites[1]["position"]);
    assert_eq!(status["planned_trials"], 2);
    assert_eq!(status["completed_trials"], 2);
    assert_eq!(status["trials"][0]["target_launch"], sites[0]);
    assert_eq!(status["trials"][1]["target_launch"], sites[1]);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(call_ok(&client, "board_get", json!({})).await, source);
    let selected = &status["candidates"][0];
    assert!(selected["candidate"].is_string(), "{status:#}");
    let preview = call_ok(
        &client,
        "routing_preview",
        json!({"candidate":selected["candidate"]}),
    )
    .await;
    assert_eq!(
        preview["repair"]["target_launch"],
        selected["target_launch"]
    );
    call_ok(
        &client,
        "routing_apply",
        json!({"candidate":selected["candidate"]}),
    )
    .await;
    assert_eq!(
        call_ok(&client, "board_get", json!({})).await["air_wires"],
        json!([])
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, source);

    call_ok(&client, "design_rules_set", json!({"min_copper_width":0.2})).await;
    // A neighboring trace crosses the only via search area. Its exact
    // UUID must be authorized before any launch can be generated.
    let blocker = call_ok(
        &client,
        "trace_add",
        json!({
            "from":{"x":4.2,"y":8.95},"to":{"x":5.8,"y":8.95},
            "layer":"bottom","net":"B","width":0.9,
        }),
    )
    .await;
    let blocker = &blocker["traces"][0]["uuid"];
    let source = call_ok(&client, "board_get", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let mut request = json!({
        "target":"A",
        "region":{"min":{"x":2,"y":6},"max":{"x":17,"y":13}},
        "target_launch_search":{"from":"R1.1","layer":"top","radius":0.8,"max_sites":1},
        "route":{"via_drill":0.3,"via_size":0.6},
    });
    let started = call_ok(&client, "routing_repair_start", request.clone()).await;
    let status = poll(started["search"].clone()).await;
    assert_eq!(status["launch_sites"], json!([]), "{status:#}");
    let screening = &status["screening_failures"][0];
    assert_eq!(screening["groups"], json!([]), "{status:#}");
    assert!(screening["from"][1].is_string(), "{status:#}");
    assert!(screening["target_launch"].is_null(), "{status:#}");
    assert_eq!(call_ok(&client, "board_get", json!({})).await, source);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    let diagnosed = call_ok(
        &client,
        "routing_diagnose",
        json!({
            "net":"A", "repair":{
                "region":request["region"],
                "rip_up_region":{"min":{"x":3.5,"y":7},"max":{"x":6.5,"y":10}},
                "editable_nets":["B"], "evidence_search":started["search"],
            }
        }),
    )
    .await;
    assert_eq!(
        diagnosed["repair"]["screening_failures"][0]["anchor"]["pad"],
        "R1.1"
    );
    assert_eq!(
        diagnosed["repair"]["screening_failures"][0]["reason"],
        "no_clear_escape_sites"
    );
    request["groups"] = json!([[blocker]]);
    request["rip_up_region"] = json!({"min":{"x":3.5,"y":7},"max":{"x":6.5,"y":10}});
    let started = call_ok(&client, "routing_repair_start", request).await;
    let status = poll(started["search"].clone()).await;
    assert_eq!(
        status["launch_sites"].as_array().unwrap().len(),
        1,
        "{status:#}"
    );
    assert_eq!(status["trials"][0]["rip_up"], json!([blocker]));
    assert_eq!(call_ok(&client, "board_get", json!({})).await, source);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    let region = json!({"min":{"x":2,"y":6},"max":{"x":17,"y":13}});
    let edits = json!({"min":{"x":3.5,"y":7},"max":{"x":16,"y":12}});
    let started = call_ok(
        &client,
        "routing_repair_start",
        json!({
            "target":"A","region":region,"rip_up_region":edits,
            "groups":[[branch["uuid"]]],
            "target_launch":{
                "from":"R1.1","layer":"top","position":{"x":5,"y":8.4},
                "width":0.2,"drill":0.3,"size":0.6
            }
        }),
    )
    .await;
    let status = poll(started["search"].clone()).await;
    assert_eq!(status["candidates"], json!([]), "{status:#}");
    let diagnosed = call_ok(
        &client,
        "routing_diagnose",
        json!({
            "net":"A","repair":{
                "region":region,"rip_up_region":edits,"editable_nets":["B"],
                "evidence_search":started["search"]
            }
        }),
    )
    .await;
    let repair = &diagnosed["repair"];
    let failure = &repair["validation_failures"][0];
    assert_eq!(
        failure["source_copper"],
        json!([blocker]),
        "{repair:#}\n{status:#}"
    );
    assert_eq!(
        failure["clearance_conflicts"][0]["layers"],
        json!(["bot_cu"])
    );
    assert_eq!(repair["proposals"][0]["remove_traces"], json!([blocker]));
    assert_eq!(
        repair["proposals"][0]["addresses_clearance_in_trials"],
        json!([0])
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, source);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    call_ok(&client, "undo", json!({})).await;

    let arrival = call_ok(
        &client,
        "via_add",
        json!({"net":"A","position":{"x":14,"y":8.5},"drill":0.3,"size":0.7}),
    )
    .await;
    call_ok(
        &client,
        "trace_add",
        json!({"from":"R2.1","to":arrival["uuid"],"layer":"top","width":0.2}),
    )
    .await;
    let wall = call_ok(
        &client,
        "trace_add",
        json!({
            "from":{"x":10,"y":-2},"to":{"x":10,"y":22},"layer":"bottom",
            "net":"B","width":0.2,
        }),
    )
    .await;
    let before = call_ok(&client, "board_get", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let region = json!({"min":{"x":0,"y":-3},"max":{"x":23,"y":23}});
    let started = call_ok(
        &client,
        "routing_repair_start",
        json!({
            "target":"A","region":region,
            "route":{
                "trace_width":0.2,"grid_pitch":0.1,"via_drill":0.3,"via_size":0.6,
                "layers":["bottom"],"search_evidence":true,
            },
            "target_launch_search":{"from":"R1.1","layer":"top","radius":0.8,"max_sites":1},
        }),
    )
    .await;
    let status = poll(started["search"].clone()).await;
    assert_eq!(status["stop_reason"], "completed", "{status:#}");
    assert_eq!(status["candidates"], json!([]), "{status:#}");
    let failed_route = &status["trials"][0]["target_failures"][0];
    assert_eq!(failed_route["anchors"].as_array().unwrap().len(), 2);
    assert_eq!(failed_route["positions"].as_array().unwrap().len(), 2);
    assert!(
        !failed_route["search_evidence"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{status:#}"
    );
    let request = json!({
        "net":"A","layers":["bottom"],
        "repair":{
            "region":region,
            "rip_up_region":{"min":{"x":9,"y":-3},"max":{"x":11,"y":23}},
            "editable_nets":["B"],
            "evidence_search":started["search"],
        }
    });
    let diagnosed = call_ok(&client, "routing_diagnose", request.clone()).await;
    let repair = &diagnosed["repair"];
    let sites = repair["escape_sites"].as_array().unwrap();
    let wall = &wall["traces"][0]["uuid"];
    assert_eq!(sites.len(), 1, "{repair:#}\n{status:#}");
    assert_eq!(repair["proposals"][0]["remove_traces"], json!([wall]));
    assert_eq!(repair["proposals"][0]["escape_sites"], json!([0]));
    for site in sites {
        assert_eq!(site["reason"], "no_path");
        assert!(site["blockers"].as_array().unwrap().contains(wall));
        let launch = &site["target_launch"];
        assert_eq!(launch["layer"], "top_cu");
        assert!(launch["from"]["pad"].is_string());
        assert!((4.0..6.0).contains(&launch["position"]["x"].as_f64().unwrap()));
    }
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    call_ok(&client, "undo", json!({})).await;
    let stale = call(&client, "routing_diagnose", request).await;
    assert_eq!(
        stale.structured_content.unwrap()["error"]["kind"],
        "stale_revision"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_server_info_reports_embedded_build_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.current_dir(tmp.path()).env_remove("PATH");
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    assert_eq!(info["api_capability_version"], 103);
    let build = &info["build"];
    let commit = env!("FOILFERN_SOURCE_COMMIT");
    assert_eq!(
        build["source_commit"],
        json!((!commit.is_empty()).then_some(commit))
    );
    assert_eq!(
        build["tracked_source_state"],
        env!("FOILFERN_TRACKED_SOURCE_STATE")
    );
    assert_eq!(build["cargo_profile"], env!("FOILFERN_CARGO_PROFILE"));
    assert_eq!(build["cargo_opt_level"], env!("FOILFERN_CARGO_OPT_LEVEL"));
    // Without a search path no datasheet extraction program is found.
    let tools = &info["host_tools"];
    assert_eq!(tools["pdf_extraction"]["available"], false, "{tools}");
    assert!(tools["pdf_extraction"]["pdftotext"].is_null());
    client.cancel().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_server_info_reports_datasheet_extraction_programs() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["pdftotext", "pdftoppm"] {
        let path = bin.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.current_dir(tmp.path()).env("PATH", &bin);
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call(&client, "server_info", json!({}))
        .await
        .structured_content
        .unwrap();
    let extraction = &info["result"]["host_tools"]["pdf_extraction"];
    assert_eq!(extraction["available"], true, "{info}");
    assert_eq!(
        extraction["pdftotext"],
        bin.join("pdftotext").display().to_string()
    );
    assert!(
        !info["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("Poppler")),
        "{info}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_connects_selected_device_pads_before_placement() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let created = call_ok(&client, "project_create", json!({"name":"Selected Device"})).await;
    let path = &created["path"];

    // Cache a different device of the same component by placing it first.
    call_ok(
        &client,
        "component_add",
        json!({"part":"PSMN5R8","designator":"Q1"}),
    )
    .await;
    let placed_q1 = call_ok(
        &client,
        "device_place",
        json!({"component":"Q1","position":{"x":10,"y":10}}),
    )
    .await;
    // This native footprint has neither courtyard nor package outline. Keep
    // the existing mask-clear label, while exposing the coverage limitation.
    assert_eq!(placed_q1["initial_legend"]["has_unresolved"], false);
    assert_eq!(placed_q1["initial_legend"]["has_unverified"], true);
    assert_eq!(
        placed_q1["initial_legend"]["texts"][0]["verified_clear"],
        false
    );
    assert_eq!(
        placed_q1["initial_legend"]["texts"][0]["edit"]["changed"],
        false
    );

    let added = call_ok(
        &client,
        "component_add",
        json!({"part":"PSMN022-30PL","designator":"Q2"}),
    )
    .await;
    let selected = &added["selected_device"];
    assert_eq!(added["devices"], json!([]));
    let detail = call_ok(
        &client,
        "library_element",
        json!({"kind":"device","uuid":selected}),
    )
    .await;
    assert_eq!(detail["source"], "workspace");
    assert!(
        detail["pads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pad| { pad["pad_name"] == "1" && pad["signal_name"] == "G" })
    );
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":path})).await;
    let reopened = call_ok(&client, "component_get", json!({"component":"Q2"})).await;
    assert_eq!(reopened["selected_device"], *selected);
    assert_eq!(reopened["devices"], json!([]));

    let invalid = call(&client, "connect", json!({"net":"WRONG","pins":["Q2.S@1"]})).await;
    assert_eq!(invalid.is_error, Some(true));
    assert_eq!(
        invalid.structured_content.unwrap()["error"]["kind"],
        "not_found"
    );

    let wiring = json!({"net":"GATE","pins":["Q2.1","Q1.G"]});
    let connected = call_ok(&client, "connect", wiring.clone()).await;
    assert_eq!(connected["pins"], json!(["Q1.G", "Q2.G"]));
    let disconnected = call_ok(&client, "disconnect", json!({"pins":["Q2.1"]})).await;
    assert_eq!(disconnected["disconnected"], 1);
    let net = call_ok(&client, "net_list", json!({"net":"GATE"})).await;
    assert_eq!(net["nets"][0]["pins"], json!(["Q1.G"]));
    call_ok(&client, "connect", wiring).await;
    let placed = call_ok(
        &client,
        "device_place",
        json!({"component":"Q2","position":{"x":20,"y":10}}),
    )
    .await;
    assert_eq!(placed["device"]["uuid"], *selected);
    assert!(
        placed["pads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pad| { pad["name"] == "1" && pad["signal"] == "G" && pad["net"] == "GATE" })
    );

    let position = json!({"x":25.0,"y":12.0});
    let response = call(
        &client,
        "device_place",
        json!({"component":"Q2","position":position,"rotation":90,"include_pads":false}),
    )
    .await;
    assert_ne!(response.is_error, Some(true));
    let envelope = response.structured_content.unwrap();
    assert_eq!(envelope["outcome"], "complete");
    assert_eq!(envelope["warnings"], json!([]));
    let moved = &envelope["result"];
    assert!(moved.get("pads").is_none());
    assert_eq!(moved["component"], placed["component"]);
    assert_eq!(moved["device"], placed["device"]);
    assert_eq!(moved["position"], position);
    assert_eq!(moved["rotation"], 90.0);
    assert!(envelope["revision"].as_u64().unwrap() > moved["revision_before"].as_u64().unwrap());
    assert!(moved["change_count"].as_u64().unwrap() > 0);
    let read_back = call_ok(&client, "component_get", json!({"component":"Q2"})).await;
    let full = call_ok(
        &client,
        "device_place",
        json!({"component":"Q2","include_pads":true}),
    )
    .await;
    assert_eq!(read_back["devices"][0]["position"], position);
    assert_eq!(full["pads"], read_back["devices"][0]["pads"]);
    assert_ne!(full["pads"], placed["pads"]);
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_symbol_variants_and_multisheet_four_layer_board() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let created = call_ok(&client, "project_create", json!({ "name": "Multisheet" })).await;
    let path = created["path"].as_str().unwrap();

    // Discover both representations of the upstream multi-gate fixture.
    let found = call_ok(
        &client,
        "library_search",
        json!({ "query": "Demo Component", "kind": "component" }),
    )
    .await;
    let part = found["elements"][0]["uuid"].as_str().unwrap();
    let detail = call_ok(&client, "library_element", json!({ "uuid": part })).await;
    let variants = detail["symbol_variants"].as_array().unwrap();
    for (name, count) in [("U1", 2), ("U2", 1)] {
        let variant = variants
            .iter()
            .find(|v| v["gates"].as_array().unwrap().len() == count)
            .unwrap();
        let added = call_ok(
            &client,
            "component_add",
            json!({
                "part": part, "designator": name, "symbol_variant": variant["uuid"],
                "selected_part": {"mpn":"DEMO1"}
            }),
        )
        .await;
        assert_eq!(added["symbol_variant"]["uuid"], variant["uuid"]);
        assert_eq!(added["symbols"].as_array().unwrap().len(), count);
        if count == 2 {
            let before = added["symbols"].clone();
            call_ok(
                &client,
                "symbol_move",
                json!({
                    "component": name, "gate": "A", "position": { "x": 80, "y": 30 }
                }),
            )
            .await;
            let moved = call_ok(&client, "component_get", json!({ "component": name })).await;
            for symbol in moved["symbols"].as_array().unwrap() {
                if symbol["gate_suffix"] == "A" {
                    assert_eq!(symbol["position"], json!({ "x": 80.0, "y": 30.0 }));
                } else {
                    let original = before
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|s| s["uuid"] == symbol["uuid"])
                        .unwrap();
                    assert_eq!(symbol["position"], original["position"]);
                }
            }
            call_ok(&client, "undo", json!({})).await;
            let restored = call_ok(&client, "component_get", json!({ "component": name })).await;
            assert_eq!(restored["symbols"], before);
            let symbols = before.as_array().unwrap();
            let gate = symbols
                .iter()
                .find(|symbol| symbol["gate_suffix"] == "A")
                .unwrap();
            let target = gate["uuid"].as_str().unwrap();
            let document = json!({"version":1,"schematic":"Main","components":{
                "opamp":{"uuid":added["uuid"],"symbols":{(target):{
                    "position":{"expected":gate["position"],"set":{"x":80,"y":30}},
                    "rotation":{"expected":gate["rotation"],"set":90},
                    "mirrored":{"expected":gate["mirrored"],"set":true}
                }}}
            }});
            let mut wrong_symbol = document.clone();
            wrong_symbol["components"]["opamp"]["symbols"] =
                json!({(part):{"rotation":{"expected":0,"set":90}}});
            assert_eq!(
                call(&client, "design_preview", wrong_symbol)
                    .await
                    .structured_content
                    .unwrap()["error"]["kind"],
                "not_found"
            );
            let mut conflicting = document.clone();
            conflicting["components"]["opamp"]["symbols"][target]["position"]["expected"] =
                json!({"x":999,"y":999});
            assert_eq!(
                call(&client, "design_preview", conflicting)
                    .await
                    .structured_content
                    .unwrap()["error"]["kind"],
                "conflict"
            );
            let preview = call_ok(&client, "design_preview", document.clone()).await;
            assert_eq!(preview["diff"].as_array().unwrap().len(), 3);
            assert!(
                preview["diff"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| row["symbol"] == target)
            );
            call_ok(
                &client,
                "design_apply",
                json!({"preview":preview["preview"]}),
            )
            .await;
            let moved = call_ok(&client, "component_get", json!({"component":name})).await;
            for symbol in moved["symbols"].as_array().unwrap() {
                if symbol["uuid"] == target {
                    assert_eq!(symbol["position"], json!({"x":80.0,"y":30.0}));
                    assert_eq!(symbol["rotation"], 90.0);
                    assert_eq!(symbol["mirrored"], true);
                } else {
                    assert!(symbols.contains(symbol));
                }
            }
            assert_eq!(
                call_ok(&client, "design_preview", document).await["diff"],
                json!([])
            );
            call_ok(&client, "undo", json!({})).await;
            assert_eq!(
                call_ok(&client, "component_get", json!({"component":name})).await["symbols"],
                before
            );
        }
    }
    // A malformed UUID and a UUID belonging to another entity must not add a component.
    for variant in ["invalid", part] {
        let failed = call(
            &client,
            "component_add",
            json!({
                "part": part, "designator": "U3", "symbol_variant": variant
            }),
        )
        .await;
        assert_eq!(failed.is_error, Some(true));
        let missing = call(&client, "component_get", json!({ "component": "U3" })).await;
        assert_eq!(
            missing.structured_content.unwrap()["error"]["kind"],
            "not_found"
        );
    }

    // Keep the selected multi-gate variant across a save/open cycle.
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({ "path": path })).await;
    let reopened = call_ok(&client, "component_get", json!({ "component": "U1" })).await;
    assert_eq!(reopened["symbols"].as_array().unwrap().len(), 2);
    for name in ["U1", "U2"] {
        call_ok(&client, "component_remove", json!({ "component": name })).await;
    }

    // A two-resistor network spans pages; both connections need visible labels.
    call_ok(&client, "schematic_add", json!({ "name": "IO" })).await;
    for (name, page) in [("R1", "Main"), ("R2", "IO")] {
        call_ok(
            &client,
            "component_add",
            json!({
                "part": "R-0805", "designator": name, "schematic": page, "value": "1k"
            }),
        )
        .await;
    }
    for (net, pins) in [("LINK", ["R1.1", "R2.1"]), ("RETURN", ["R1.2", "R2.2"])] {
        call_ok(&client, "connect", json!({ "net": net, "pins": pins })).await;
    }
    for page in ["Main", "IO"] {
        let schematic = call_ok(&client, "schematic_get", json!({ "schematic": page })).await;
        let pins = schematic["symbols"][0]["pins"].as_array().unwrap();
        assert!(pins.iter().all(|p| p["wired"] == true), "{schematic:#}");
        let segments = schematic["net_segments"].as_array().unwrap();
        assert_eq!(segments.len(), 2, "{schematic:#}");
        assert!(
            segments
                .iter()
                .all(|s| !s["labels"].as_array().unwrap().is_empty())
        );
    }
    let erc = call_ok(&client, "erc_run", json!({})).await;
    assert_eq!(erc["errors"], 0, "{erc:#}");
    call_ok(
        &client,
        "board_set_outline",
        json!({ "width": 30, "height": 20 }),
    )
    .await;
    let rules = call_ok(&client, "design_rules_set", json!({ "inner_layers": 2 })).await;
    assert_eq!(rules["copper_layers"], 4);
    for (component, y) in [("R1", 6), ("R2", 14)] {
        call_ok(
            &client,
            "device_place",
            json!({"component":component, "position":{"x":15,"y":y}}),
        )
        .await;
    }
    let routed = call_ok(&client, "autoroute", json!({ "backend": "builtin" })).await;
    assert_eq!(routed["unrouted"], 0, "{routed:#}");
    let edited = call_ok(
        &client,
        "trace_update",
        json!({"nets": ["LINK", "RETURN"], "width": 0.3}),
    )
    .await;
    assert_eq!(edited["validation"]["netlist_preserved"], true);
    assert_eq!(edited["validation"]["drc_clean"], true);
    let drc = call_ok(&client, "drc_run", json!({})).await;
    assert_eq!(drc["errors"], 0, "{drc:#}");
    let exported = call_ok(
        &client,
        "export_fabrication",
        json!({
            "output_dir": tmp.path().join("gerber")
        }),
    )
    .await;
    let files = exported["files"].as_array().unwrap();
    let copper = files
        .iter()
        .filter_map(Value::as_str)
        .filter(|f| f.contains("COPPER"))
        .count();
    assert_eq!(copper, 4, "{exported:#}");
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({ "path": path })).await;
    let board = call_ok(&client, "board_get", json!({})).await;
    assert_eq!(board["copper_layers"], 4);
    assert_eq!(board["devices"].as_array().unwrap().len(), 2);
    call_ok(&client, "project_close", json!({})).await;
    if let Some(cli) = crate::common::upstream_cli() {
        let copy = tempfile::tempdir().unwrap();
        crate::common::copy_dir(Path::new(path).parent().unwrap(), copy.path());
        let lpp = copy.path().join(Path::new(path).file_name().unwrap());
        let (ok, text) = crate::common::run_cli(
            &cli,
            &[
                "open-project",
                "--erc",
                "--drc",
                "--export-pcb-fabrication-data",
                lpp.to_str().unwrap(),
            ],
        );
        assert!(ok || text.contains("Finished with errors!"), "{text}");
        assert!(
            !text.contains("[ERROR]") && !text.contains("ERROR:"),
            "{text}"
        );
        assert!(text.contains("COPPER-IN1.gbr"), "{text}");
        eprintln!("{text}");
    } else {
        eprintln!("librepcb-cli not found, skipping the upstream check");
    }
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_exports_step_and_realistic_board_graphics() {
    let tmp = tempfile::tempdir().unwrap();
    let lpp = crate::common::copy_test_project("Project With Two Boards", tmp.path());
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--project").arg(lpp);
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let exported = call_ok(
        &client,
        "jobs_run",
        json!({
            "jobs": ["STEP Model", "Board Rendering PDF"],
            "output_dir": tmp.path().join("output")
        }),
    )
    .await;
    let files = exported["files"].as_array().unwrap();
    let step = files
        .iter()
        .filter_map(Value::as_str)
        .find(|file| file.ends_with(".step"))
        .unwrap();
    let model = foilfern_step::StepModel::from_step(&std::fs::read(step).unwrap()).unwrap();
    assert!(model.solid_count() > 0);
    let pdf = files
        .iter()
        .filter_map(Value::as_str)
        .find(|file| file.ends_with(".pdf"))
        .unwrap();
    assert!(std::fs::read(pdf).unwrap().starts_with(b"%PDF-"));
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(&ws);
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();

    // The bundled workflow is discoverable before a project is opened.
    assert!(client.peer_info().unwrap().capabilities.resources.is_some());
    let resources = client.list_all_resources().await.unwrap();
    let guide = resources
        .iter()
        .find(|r| r.uri == "librepcb://guides/board-design")
        .unwrap();
    assert_eq!(guide.mime_type.as_deref(), Some("text/markdown"));
    let read = client
        .read_resource(ReadResourceRequestParams::new(&guide.uri))
        .await
        .unwrap();
    let [
        ResourceContents::TextResourceContents {
            uri,
            text,
            mime_type,
            ..
        },
    ] = read.contents.as_slice()
    else {
        panic!("expected a Markdown guide: {read:?}");
    };
    assert_eq!(uri, &guide.uri);
    assert_eq!(mime_type.as_deref(), Some("text/markdown"));
    assert_eq!(guide.size, Some(text.len() as u64));
    assert!(text.contains("symbol_variant") && text.contains("expected_revision"));
    // The embedded guide needs no repository checkout.
    assert!(!text.contains("uv run") && !text.contains("](benchmarks/"));
    let example = resources
        .iter()
        .find(|resource| resource.uri == "librepcb://examples/esp32-c3-devboard")
        .unwrap();
    assert_eq!(example.mime_type.as_deref(), Some("application/json"));
    let missing = client
        .read_resource(ReadResourceRequestParams::new("librepcb://guides/missing"))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = missing else {
        panic!("expected a resource error: {missing:?}");
    };
    assert_eq!(error.code, rmcp::model::ErrorCode::RESOURCE_NOT_FOUND);

    let peer = client.peer_info().unwrap();
    let instructions = peer.instructions.as_deref().unwrap();
    assert!(instructions.contains("board_layout.placements"));
    assert!(text.contains("board_layout.placements"));
    assert!(!instructions.contains("device_auto_place"));
    assert!(!text.contains("device_auto_place"));

    // Tools.
    let tools = client.list_all_tools().await.unwrap();
    assert!(!tools.iter().any(|tool| tool.name == "device_auto_place"));
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for expected in [
        "server_info",
        "workspace_open",
        "workspace_create",
        "project_create",
        "project_open",
        "project_save",
        "project_close",
        "project_summary",
        "library_list",
        "library_rescan",
        "library_install",
        "library_search",
        "library_element",
        "component_list",
        "component_get",
        "net_list",
        "netlist",
        "schematic_list",
        "schematic_get",
        "board_get",
        "erc_run",
        "export_fabrication",
        "export_bom",
        "export_pick_place",
        "export_netlist",
        "jobs_list",
        "render",
        "mutation_apply",
        "mutation_schema",
        // Phase 2.
        "undo",
        "redo",
        "history",
        "checkpoint_create",
        "checkpoint_restore",
        "checkpoint_remove",
        "component_add",
        "component_remove",
        "component_update",
        "symbol_move",
        "connect",
        "disconnect",
        "net_rename",
        "net_class_set",
        "schematic_add",
        "board_add",
        "board_set_outline",
        "device_place",
        "trace_add",
        "trace_update",
        "via_add",
        "trace_remove",
        "plane_add",
        "design_rules_set",
        "planes_rebuild",
        "unrouted",
        "autoroute",
        "drc_run",
        "jobs_run",
        "schematic_compose",
        "schematic_tidy",
        "schematic_note_edit",
        "board_text_edit",
    ] {
        assert!(
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }
    for tool in &tools {
        assert!(tool.description.as_ref().is_some_and(|d| !d.is_empty()));
    }
    let search = tools.iter().find(|t| t.name == "library_search").unwrap();
    assert!(
        search
            .input_schema
            .get("properties")
            .unwrap()
            .get("query")
            .is_some()
    );
    let placement = tools.iter().find(|t| t.name == "device_place").unwrap();
    assert!(
        placement.input_schema["properties"]
            .get("include_pads")
            .is_some()
    );

    // Workspace from the command line; add the upstream test library.
    let info = call_ok(&client, "server_info", json!({})).await;
    assert_eq!(info["units"]["length"], "mm");
    let libraries_path = info["workspace"]["libraries_path"]
        .as_str()
        .unwrap()
        .to_owned();
    crate::common::install_populated_library(Path::new(&libraries_path));
    let scan = call_ok(&client, "library_rescan", json!({})).await;
    assert_eq!(scan["library_count"], 1);
    let found = call_ok(
        &client,
        "library_search",
        json!({ "query": "Diode", "kind": "component" }),
    )
    .await;
    let elements = found["elements"].as_array().unwrap();
    assert!(!elements.is_empty());
    let diode = elements[0]["uuid"].as_str().unwrap().to_owned();
    let detail = call_ok(&client, "library_element", json!({ "uuid": diode })).await;
    assert_eq!(detail["kind"], "component");
    let signals: Vec<&str> = detail["signals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(signals, ["A", "C"]);

    // New project in the workspace.
    let created = call_ok(&client, "project_create", json!({ "name": "E2E Test" })).await;
    assert_eq!(created["boards"][0]["name"], "default");
    let lpp = created["path"].as_str().unwrap().to_owned();
    assert!(Path::new(&lpp).is_file());
    call_ok(&client, "project_close", json!({})).await;

    // Upstream test project: read, ERC, Gerber, render.
    let project = crate::common::copy_test_project("Nested Planes", tmp.path());
    call_ok(
        &client,
        "project_open",
        json!({ "path": project.to_string_lossy() }),
    )
    .await;
    let summary = call_ok(&client, "project_summary", json!({})).await;
    assert_eq!(summary["counts"]["components"], 9);
    let component = call_ok(&client, "component_get", json!({ "component": "R1" })).await;
    assert_eq!(component["designator"], "R1");
    let compact = call_ok(&client, "component_list", json!({})).await;
    assert_eq!(compact["components"].as_array().unwrap().len(), 9);
    assert!(compact["components"][0].get("signals").is_none());
    let detailed = call_ok(&client, "component_list", json!({"include_details":true})).await;
    assert_eq!(detailed["components"].as_array().unwrap().len(), 9);
    assert_eq!(detailed["components"][0], component);
    let selection = call_ok(
        &client,
        "component_list",
        json!({"components":["R3",component["uuid"]],"include_details":true}),
    )
    .await;
    assert_eq!(
        selection["components"],
        json!([component, detailed["components"][2]])
    );
    let empty = call_ok(&client, "component_list", json!({"components":[]})).await;
    assert_eq!(empty["components"], json!([]));
    for keys in [json!(["R1", component["uuid"]]), json!(["R1", "missing"])] {
        assert_eq!(
            call(&client, "component_list", json!({"components":keys}))
                .await
                .is_error,
            Some(true)
        );
    }
    assert_eq!(
        call_ok(&client, "project_summary", json!({})).await,
        summary
    );

    let erc = call_ok(&client, "erc_run", json!({})).await;
    assert_eq!(erc["ran"], true);

    let gerber_dir = tmp.path().join("gerber");
    let fab = call_ok(
        &client,
        "export_fabrication",
        json!({ "output_dir": gerber_dir.to_string_lossy() }),
    )
    .await;
    let files = fab["files"].as_array().unwrap();
    assert!(files.iter().any(|f| f.as_str().unwrap().ends_with(".gbr")));
    assert!(
        files
            .iter()
            .all(|f| Path::new(f.as_str().unwrap()).is_file())
    );

    let res = call(
        &client,
        "render",
        json!({ "target": "board", "width": 320, "height": 240 }),
    )
    .await;
    assert_ne!(res.is_error, Some(true));
    let image = res
        .content
        .iter()
        .find_map(|c| match c {
            ContentBlock::Image(img) => Some(img.clone()),
            _ => None,
        })
        .expect("image content");
    assert_eq!(image.mime_type, "image/png");
    assert!(!image.data.is_empty());

    // Errors are tool results with a stable kind.
    let res = call(&client, "component_get", json!({ "component": "X99" })).await;
    assert_eq!(res.is_error, Some(true));
    let envelope = res.structured_content.unwrap();
    assert_eq!(envelope["outcome"], "failed");
    assert_eq!(envelope["error"]["kind"], "not_found");
    // Revision of the open project (the plane rebuild of the export
    // journals derived data changes).
    assert!(envelope["revision"].is_u64());

    call_ok(&client, "project_close", json!({})).await;
    let res = call(&client, "project_summary", json!({})).await;
    assert_eq!(
        res.structured_content.unwrap()["error"]["kind"],
        "no_project"
    );

    client.cancel().await.unwrap();
}

/// Links the libraries (`*.lplib`) of `LIBREPCB_TEST_LIBRARIES_DIR` into
/// the local libraries of a workspace; `false` if the variable is not set
/// or the platform has no symbolic links.
fn link_test_libraries(libraries_path: &Path) -> bool {
    let Some(source) = std::env::var_os("LIBREPCB_TEST_LIBRARIES_DIR") else {
        return false;
    };
    if !cfg!(unix) {
        return false;
    }
    let local = libraries_path.join("local");
    std::fs::create_dir_all(&local).unwrap();
    let mut count = 0;
    for entry in std::fs::read_dir(source).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "lplib") {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&path, local.join(path.file_name().unwrap())).unwrap();
            count += 1;
        }
    }
    count > 0
}

/// Replays the published dev-board schematic from a fresh project using
/// the official library cache, with an optional independent upstream ERC.
#[tokio::test]
async fn stdio_esp32_c3_schematic_acceptance() {
    let tmp = tempfile::tempdir().unwrap();
    let cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let workspace = call_ok(
        &client,
        "workspace_create",
        json!({"path":tmp.path().join("ws")}),
    )
    .await;
    if !link_test_libraries(Path::new(workspace["libraries_path"].as_str().unwrap())) {
        eprintln!("LIBREPCB_TEST_LIBRARIES_DIR not set, skipping ESP32-C3 acceptance replay");
        client.cancel().await.unwrap();
        return;
    }
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(
        &client,
        "project_create",
        json!({"name":"ESP32-C3 acceptance","create_schematic":false,"create_board":false}),
    )
    .await;
    let example = client
        .read_resource(ReadResourceRequestParams::new(
            "librepcb://examples/esp32-c3-devboard",
        ))
        .await
        .unwrap();
    let [
        ResourceContents::TextResourceContents {
            text, mime_type, ..
        },
    ] = example.contents.as_slice()
    else {
        panic!("expected one JSON resource: {example:?}");
    };
    assert_eq!(mime_type.as_deref(), Some("application/json"));
    let document: Value = serde_json::from_str(text).unwrap();
    let empty = call_ok(&client, "schematic_list", json!({})).await;
    assert_eq!(empty["schematics"], json!([]));
    let mut invalid = document.clone();
    invalid["no_connects"]["U1.EN"] = json!(true);
    let rejected = call(&client, "design_preview", invalid).await;
    assert_eq!(
        rejected.structured_content.unwrap()["error"]["kind"],
        "conflict"
    );
    assert_eq!(call_ok(&client, "schematic_list", json!({})).await, empty);
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    for kind in ["introduced", "inherited", "resolved"] {
        assert_eq!(preview["erc"][kind], json!([]), "{kind}");
    }
    for phase in ["before", "after"] {
        let coverage = &preview["erc"]["coverage"][phase];
        assert_eq!(coverage["scope"], "native_structural_erc");
        assert_eq!(coverage["has_metadata_gaps"], false);
        assert_eq!(coverage["datasheet_verified"], false);
    }
    assert_eq!(preview["diff"][0]["field"], "add_schematic");
    assert_eq!(call_ok(&client, "schematic_list", json!({})).await, empty);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let page = call_ok(&client, "schematic_get", json!({})).await;
    assert_eq!(page["uuid"], preview["schematic"]);
    assert_eq!(page["symbols"].as_array().unwrap().len(), 23);
    assert_eq!(page["net_segments"].as_array().unwrap().len(), 27);
    assert_eq!(page["texts"].as_array().unwrap().len(), 13);
    let marked_pins = |page: &Value| {
        page["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|symbol| symbol["pins"].as_array().unwrap())
            .filter(|pin| pin["no_connect"] == true)
            .map(|pin| {
                assert!(pin["net"].is_null());
                pin["pin"].as_str().unwrap().to_owned()
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let expected_marks: std::collections::BTreeSet<_> = [
        "U1.IO0/XTAL_32K_P",
        "U1.IO1/XTAL_32K_N",
        "U1.IO7/MTDO",
        "U1.IO18/USB_D-",
        "U1.IO19/USB_D+",
    ]
    .map(str::to_owned)
    .into();
    assert_eq!(marked_pins(&page), expected_marks);
    let netlist = call_ok(&client, "netlist", json!({})).await;
    assert_eq!(netlist["nets"].as_object().unwrap().len(), 14);
    assert_eq!(
        netlist["nets"]["EN"],
        json!(["C3.2", "R1.1", "S1.2", "U1.EN"])
    );
    assert_eq!(netlist["nets"]["GPIO9"], json!(["R2.1", "S2.2", "U1.IO9"]));
    let erc = call_ok(&client, "erc_run", json!({})).await;
    assert_eq!(erc["messages"], json!([]));

    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_list", json!({})).await, empty);
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, page);
    let conflicting = call(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main",
        "components":{"module":{"designator":"U1"}},"no_connects":{"module.EN":true}}),
    )
    .await;
    assert_eq!(
        conflicting.structured_content.unwrap()["error"]["kind"],
        "conflict"
    );
    let clear = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main",
        "components":{"module":{"designator":"U1"}},"no_connects":{"module.IO18/USB_D-":false}}),
    )
    .await;
    assert_eq!(clear["diff"][0]["field"], "no_connect");
    call_ok(&client, "design_apply", json!({"preview":clear["preview"]})).await;
    assert_eq!(
        marked_pins(&call_ok(&client, "schematic_get", json!({})).await).len(),
        4
    );
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, page);
    call_ok(
        &client,
        "symbol_text_move",
        json!({"component":"C3","text":"name","position":{"x":15.24,"y":29.45}}),
    )
    .await;
    let hand_edited = call_ok(&client, "schematic_get", json!({})).await;
    assert_ne!(hand_edited, page);
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    let path = project["path"].as_str().unwrap();
    if let Some(cli) = crate::common::upstream_cli() {
        let (ok, text) = crate::common::run_cli(&cli, &["open-project", path, "--erc"]);
        assert!(ok && text.contains("Non-approved messages: 0"), "{text}");
    }
    call_ok(&client, "project_open", json!({"path":path})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let replay = call_ok(&client, "design_preview", document).await;
    assert_eq!(replay["diff"], json!([]));
    assert_eq!(replay["schematic"], page["uuid"]);
    assert_eq!(replay["erc"]["introduced"], json!([]));
    let applied = call_ok(
        &client,
        "design_apply",
        json!({"preview":replay["preview"]}),
    )
    .await;
    assert_eq!(applied["operation_count"], 0);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(
        call_ok(&client, "schematic_get", json!({})).await,
        hand_edited
    );
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    client.cancel().await.unwrap();
}

/// The full agent workflow over stdio with the official libraries (LibrePCB
/// Base and Connectors, from `LIBREPCB_TEST_LIBRARIES_DIR`; skipped if not
/// set): a 2-pin connector powering a LED with a series resistor, supply
/// symbols, board outline, explicit placement, autorouting, GND plane,
/// ERC/DRC, Gerber export, save, and the official `librepcb-cli` opens the
/// result without errors.
#[tokio::test(flavor = "multi_thread")]
async fn stdio_design_led_board_with_official_libraries() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let instructions = client
        .peer_info()
        .and_then(|i| i.instructions.clone())
        .unwrap_or_default();
    assert!(
        instructions.contains("add_components, block and wire_groups"),
        "{instructions}"
    );

    let created = call_ok(
        &client,
        "workspace_create",
        json!({ "path": ws.to_string_lossy() }),
    )
    .await;
    let libraries_path = created["libraries_path"].as_str().unwrap().to_owned();
    if !link_test_libraries(Path::new(&libraries_path)) {
        eprintln!("LIBREPCB_TEST_LIBRARIES_DIR not set, skipping");
        client.cancel().await.unwrap();
        return;
    }
    let scan = call_ok(&client, "library_rescan", json!({})).await;
    assert!(scan["library_count"].as_u64().unwrap() >= 2, "{scan}");
    for (query, kind) in [
        ("LED", "device"),
        ("Pin Header", "device"),
        ("GND", "component"),
    ] {
        let found = call_ok(
            &client,
            "library_search",
            json!({ "query": query, "kind": kind, "limit": 5 }),
        )
        .await;
        assert!(!found["elements"].as_array().unwrap().is_empty(), "{query}");
    }

    call_ok(&client, "project_create", json!({ "name": "LED Board" })).await;
    let mut designators = Vec::new();
    for part in [
        "Generic Pin Header 2.54mm 1x02 ⌀1.0mm",
        "Resistor 2012 (0805)",
        "LED ⌀3.0x4.5/2.54mm Red",
        "Supply VCC",
        "Supply GND",
    ] {
        let added = call_ok(&client, "component_add", json!({ "part": part })).await;
        designators.push(added["designator"].as_str().unwrap().to_owned());
    }
    assert_eq!(designators, ["J1", "R1", "LED1", "VCC1", "GND1"]);
    call_ok(
        &client,
        "component_update",
        json!({ "component": "R1", "value": "330R" }),
    )
    .await;
    let summary = call_ok(&client, "project_summary", json!({})).await;
    let revision = summary["revision"].as_u64().unwrap();
    let vcc = call_ok(
        &client,
        "connect",
        json!({
            "net": "VCC",
            "pins": ["J1.1", "R1.1", "VCC1.Net"],
            "expected_revision": revision,
        }),
    )
    .await;
    assert_eq!(vcc["name"], "VCC");
    call_ok(
        &client,
        "connect",
        json!({ "net": "LED_A", "pins": ["R1.2", "LED1.A"] }),
    )
    .await;
    call_ok(
        &client,
        "connect",
        json!({ "pins": ["LED1.C", "J1.2", "GND1.Net"] }),
    )
    .await;
    let netlist = call_ok(&client, "netlist", json!({})).await;
    assert_eq!(
        netlist["nets"],
        json!({
            "GND": ["GND1.Net", "J1.2", "LED1.C"],
            "LED_A": ["LED1.A", "R1.2"],
            "VCC": ["J1.1", "R1.1", "VCC1.Net"],
        })
    );
    let erc = call_ok(&client, "erc_run", json!({})).await;
    assert_eq!(erc["errors"], 0, "{erc:#}");
    assert_eq!(erc["warnings"], 0, "{erc:#}");

    // Undo and redo the last connection.
    let undone = call_ok(&client, "undo", json!({})).await;
    assert_eq!(undone["done"][0], "AI: connect");
    let netlist = call_ok(&client, "netlist", json!({})).await;
    assert!(netlist["nets"].get("GND").is_none());
    call_ok(&client, "redo", json!({})).await;

    // Board.
    call_ok(
        &client,
        "board_set_outline",
        json!({ "width": 30.0, "height": 20.0, "corner_radius": 1.0 }),
    )
    .await;
    let placement = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"board_layout":{"placements":{
            "J1":{"position":{"x":4,"y":10}},
            "R1":{"position":{"x":13,"y":12}},
            "LED1":{"position":{"x":23,"y":10}}
        }}}),
    )
    .await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":placement["preview"]}),
    )
    .await;
    let placed = call_ok(&client, "board_get", json!({})).await;
    assert_eq!(placed["devices"].as_array().unwrap().len(), 3, "{placed:#}");
    let routed = call(&client, "autoroute", json!({})).await;
    let envelope = routed.structured_content.clone().unwrap();
    assert_ne!(routed.is_error, Some(true), "{envelope:#}");
    eprintln!(
        "autoroute: {} ({}): {:?}",
        envelope["result"]["backend"], envelope["outcome"], envelope["warnings"]
    );
    let unrouted = call_ok(&client, "unrouted", json!({})).await;
    assert_eq!(unrouted["count"], 0, "{unrouted:#}");
    call_ok(
        &client,
        "plane_add",
        json!({ "net": "GND", "layer": "bottom" }),
    )
    .await;
    let drc = call(&client, "drc_run", json!({})).await;
    let drc = drc.structured_content.unwrap()["result"].clone();
    eprintln!("DRC: {drc:#}");
    assert_eq!(drc["ran"], true);
    assert_eq!(drc["errors"], 0, "{drc:#}");
    let erc = call_ok(&client, "erc_run", json!({})).await;
    assert_eq!(erc["errors"], 0, "{erc:#}");
    let fab = call_ok(&client, "export_fabrication", json!({})).await;
    assert!(fab["files"].as_array().unwrap().len() >= 8);
    let saved = call_ok(&client, "project_save", json!({})).await;
    let lpp = saved["path"].as_str().unwrap().to_owned();
    let history = call_ok(&client, "history", json!({})).await;
    assert_eq!(history["unsaved_changes"], false);
    if let Some(out) = std::env::var_os("LIBREPCB_MCP_TEST_OUTPUT") {
        for (target, name) in [
            ("schematic", "led_schematic.png"),
            ("board", "led_board.png"),
        ] {
            let res = call(
                &client,
                "render",
                json!({ "target": target, "width": 1200, "height": 900 }),
            )
            .await;
            if let Some(ContentBlock::Image(img)) = res
                .content
                .iter()
                .find(|c| matches!(c, ContentBlock::Image(_)))
            {
                use base64::Engine;
                let png = base64::engine::general_purpose::STANDARD
                    .decode(&img.data)
                    .unwrap();
                std::fs::create_dir_all(&out).unwrap();
                std::fs::write(Path::new(&out).join(name), png).unwrap();
            }
        }
    }
    call_ok(&client, "project_close", json!({})).await;
    client.cancel().await.unwrap();

    match crate::common::upstream_cli() {
        Some(cli) => {
            let (ok, text) = crate::common::run_cli(
                &cli,
                &[
                    "open-project",
                    "--erc",
                    "--drc",
                    "--export-pcb-fabrication-data",
                    &lpp,
                ],
            );
            eprintln!("{text}");
            // Non-approved DRC warnings make the CLI exit with an error code.
            assert!(ok || text.contains("Finished with errors!"), "{text}");
            assert!(
                !text.contains("[ERROR]") && !text.contains("ERROR:"),
                "{text}"
            );
            assert!(text.contains("COPPER-BOTTOM.gbr"), "{text}");
        }
        None => eprintln!("librepcb-cli not found, skipping the upstream check"),
    }
}

/// Unknown arguments are rejected on every tool with `invalid_argument`
/// (naming the key and the valid ones) before anything runs.
#[tokio::test(flavor = "multi_thread")]
async fn stdio_unknown_arguments_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(&ws);
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();

    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.len() > 40);
    for tool in &tools {
        let res = call(&client, &tool.name, json!({ "bogus_argument": 1 })).await;
        assert_eq!(res.is_error, Some(true), "{}", tool.name);
        let envelope = res.structured_content.unwrap();
        assert_eq!(
            envelope["error"]["kind"], "invalid_argument",
            "{}: {envelope:#}",
            tool.name
        );
        let message = envelope["error"]["message"].as_str().unwrap();
        assert!(message.contains("\"bogus_argument\""), "{message}");
        assert!(message.contains("valid arguments:"), "{message}");
        let props = tool
            .input_schema
            .get("properties")
            .and_then(|p| p.as_object());
        for key in props.into_iter().flat_map(|p| p.keys()) {
            assert!(message.contains(key.as_str()), "{}: {message}", tool.name);
        }
    }

    // The case from practice: `path` instead of `directory`.
    let res = call(
        &client,
        "project_create",
        json!({ "name": "X", "path": tmp.path().join("x").to_string_lossy() }),
    )
    .await;
    let envelope = res.structured_content.unwrap();
    assert_eq!(envelope["error"]["kind"], "invalid_argument");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("\"path\"") && message.contains("directory"),
        "{message}"
    );
    assert!(!tmp.path().join("x").exists());

    // Unknown keys of nested objects and wrong types are tool errors too.
    let res = call(
        &client,
        "board_set_outline",
        json!({ "width": 10, "height": 10, "origin": { "x": 0, "y": 0, "z": 1 } }),
    )
    .await;
    let envelope = res.structured_content.unwrap();
    assert_eq!(
        envelope["error"]["kind"], "invalid_argument",
        "{envelope:#}"
    );
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(message.contains("`z`"), "{message}");
    let res = call(&client, "library_search", json!({ "query": 5 })).await;
    let envelope = res.structured_content.unwrap();
    assert_eq!(
        envelope["error"]["kind"], "invalid_argument",
        "{envelope:#}"
    );

    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_reviewed_builtin_routing_save_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    for name in [
        "routing_prepare",
        "routing_staged_prepare",
        "routing_preview",
        "routing_apply",
        "routing_discard",
    ] {
        assert!(tools.iter().any(|t| t.name == name), "missing {name}");
    }
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let created = call_ok(&client, "project_create", json!({"name":"Reviewed"})).await;
    for (name, x) in [("R1", 5), ("R2", 15)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":name}),
        )
        .await;
        call_ok(
            &client,
            "device_place",
            json!({"component":name,"position":{"x":x,"y":10},"rotation":90}),
        )
        .await;
    }
    for (net, pins) in [("A", ["R1.1", "R2.1"]), ("B", ["R1.2", "R2.2"])] {
        call_ok(&client, "connect", json!({"net":net,"pins":pins})).await;
    }
    call_ok(
        &client,
        "board_set_outline",
        json!({"width":30,"height":20}),
    )
    .await;
    let before = call(&client, "board_get", json!({}))
        .await
        .structured_content
        .unwrap();
    let prepared = call_ok(
        &client,
        "routing_staged_prepare",
        json!({
            "options":{"nets":["A","B"],"expected_revision":before["revision"]},
            "batch_size":1,
        }),
    )
    .await;
    assert_eq!(prepared["validation"]["acceptable"], true);
    assert_eq!(prepared["validation"]["after"]["unrouted"], 0);
    let trials = prepared["staged"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 2);
    assert!(trials.iter().all(|trial| trial["outcome"] == "retained"));
    let candidate = &prepared["candidate"];
    let preview = call_ok(&client, "routing_preview", json!({"candidate":candidate})).await;
    assert!(!preview["mutations"].as_array().unwrap().is_empty());
    let history = call_ok(&client, "history", json!({})).await;
    let rejected = call(
        &client,
        "mutation_apply",
        json!({"expected_revision":before["revision"], "mutation":{"Batch":[
            {"SetProjectSettings":foilfern_core::project::ProjectSettings::default()},
            {"RemoveBoard":foilfern_core::types::Uuid::new_random()}
        ]}}),
    )
    .await;
    let failure = rejected.structured_content.unwrap();
    assert_eq!(failure["outcome"], "failed");
    assert_eq!(failure["revision"], before["revision"]);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    let warm = call_ok(
        &client,
        "routing_prepare",
        json!({"expected_revision":before["revision"]}),
    )
    .await;
    assert_eq!(warm["baseline_reused"], true);
    call_ok(
        &client,
        "routing_discard",
        json!({"candidate":warm["candidate"]}),
    )
    .await;
    let unchanged = call(&client, "board_get", json!({}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(unchanged, before);
    let applied = call_ok(
        &client,
        "routing_apply",
        json!({"candidate":candidate,"expected_revision":before["revision"]}),
    )
    .await;
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["consumed"], true);
    assert_eq!(applied["validation"]["after"]["unrouted"], 0);
    let consumed = call(&client, "routing_apply", json!({"candidate":candidate})).await;
    assert_eq!(
        consumed.structured_content.unwrap()["error"]["kind"],
        "not_found"
    );
    call_ok(&client, "undo", json!({})).await;
    call_ok(&client, "redo", json!({})).await;
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":created["path"]})).await;
    let validation = call_ok(&client, "drc_run", json!({})).await;
    assert_eq!(validation["errors"], 0, "{validation:#}");
    call_ok(&client, "project_close", json!({})).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_preview_preserves_manual_placement() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Reset update"})).await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"R-0805","designator":"R1","value":"10k"}),
    )
    .await;
    call_ok(&client, "connect", json!({"net":"EN","pins":["R1.2"]})).await;
    let detail = call_ok(&client, "component_get", json!({"component":"R1"})).await;
    let document = json!({
        "version":1,"schematic":"Main",
        "components":{"pullup":{"uuid":detail["uuid"],"value":{"expected":"10k","set":"10 kΩ"}}},
        "nets":{"EN":["pullup.2"]}
    });
    let history = call_ok(&client, "history", json!({})).await;
    let response = call(&client, "design_preview", document.clone()).await;
    assert!(
        response
            .content
            .iter()
            .any(|item| matches!(item, ContentBlock::Image(_)))
    );
    let preview = response.structured_content.unwrap()["result"].clone();
    assert_eq!(preview["diff"].as_array().unwrap().len(), 1);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    let moved = json!({"x":40.64,"y":25.4});
    call_ok(
        &client,
        "symbol_move",
        json!({"component":"R1","position":moved}),
    )
    .await;
    let rejected = call(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    assert_eq!(
        rejected.structured_content.unwrap()["error"]["kind"],
        "stale_revision"
    );

    let preview = call_ok(&client, "design_preview", document.clone()).await;
    let applied = call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    assert_eq!(applied["mutation_count"], 1);
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["diff"], json!([]));
    let applied = call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    assert_eq!(applied["mutation_count"], 0);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    let after = call_ok(&client, "component_get", json!({"component":"R1"})).await;
    assert_eq!(after["uuid"], detail["uuid"]);
    assert_eq!(after["symbols"][0]["position"], moved);
    assert_eq!(after["value"], "10 kΩ");

    call_ok(
        &client,
        "component_update",
        json!({"component":"R1","value":"12k"}),
    )
    .await;
    let conflict = call(&client, "design_preview", document).await;
    assert_eq!(
        conflict.structured_content.unwrap()["error"]["kind"],
        "conflict"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_wire_group_keeps_other_connections() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(&client, "project_create", json!({"name":"Local wires"})).await;
    let mut bindings = json!({});
    for (name, x, y) in [("R1", 0, 0), ("R2", 25, 0), ("R3", 0, 25)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":name}),
        )
        .await;
        call_ok(
            &client,
            "symbol_move",
            json!({"component":name,"position":{"x":x,"y":y}}),
        )
        .await;
        let component = call_ok(&client, "component_get", json!({"component":name})).await;
        bindings[name] = json!({"uuid":component["uuid"]});
    }
    call_ok(
        &client,
        "connect",
        json!({
            "net":"EN","pins":["R1.2","R2.1","R3.2"],"max_wire_length":0,
        }),
    )
    .await;
    let document = json!({
        "version":1,"schematic":"Main","components":bindings,
        "wire_groups":[{"net":"EN","pins":["R1.2","R2.1"]}],
    });
    let before = call_ok(&client, "schematic_get", json!({})).await;
    let netlist = call_ok(&client, "netlist", json!({})).await;
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["diff"].as_array().unwrap().len(), 1);
    assert!(preview["annotation_overlaps"].is_array());
    assert!(preview["annotation_changes"]["introduced"].is_array());
    assert_eq!(preview["diff"][0]["field"], "wire_group");
    assert_eq!(preview["diff"][0]["net"], "EN");
    assert_eq!(preview["diff"][0]["pins"], json!(["R1.2", "R2.1"]));
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let after = call_ok(&client, "schematic_get", json!({})).await;
    let original_segments = before["net_segments"].as_array().unwrap();
    let new_segments = after["net_segments"].as_array().unwrap();
    assert_eq!(original_segments.len(), 3);
    assert_eq!(new_segments.len(), 2);
    let replaced: Vec<_> = original_segments
        .iter()
        .filter(|segment| !new_segments.contains(segment))
        .map(|segment| segment["uuid"].clone())
        .collect();
    assert_eq!(preview["diff"][0]["replaced_segments"], json!(replaced));
    assert_eq!(
        new_segments
            .iter()
            .filter(|s| original_segments.contains(s))
            .count(),
        1
    );
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);

    let mut unsafe_group = document.clone();
    unsafe_group["wire_groups"][0]["pins"] = json!(["R1.2", "R3.2"]);
    let denied = call(&client, "design_preview", unsafe_group).await;
    assert!(denied.is_error.unwrap_or(false));
    assert!(
        denied
            .structured_content
            .unwrap()
            .to_string()
            .contains("connections outside the group")
    );
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);

    let position = json!({"x":27.94,"y":0});
    call_ok(
        &client,
        "symbol_move",
        json!({"component":"R2","position":position}),
    )
    .await;
    let manual = call_ok(&client, "schematic_get", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let repeat = call_ok(&client, "design_preview", document).await;
    assert_eq!(repeat["diff"], json!([]));
    let applied = call_ok(
        &client,
        "design_apply",
        json!({"preview":repeat["preview"]}),
    )
    .await;
    assert_eq!(applied["mutation_count"], 0);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, manual);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_explicit_wire_paths_validate_and_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Wire paths"})).await;
    let mut bindings = json!({});
    for (name, x, y) in [("R1", 0, 0), ("R2", 40, 0), ("R3", 20, 20), ("R4", 0, -20)] {
        let added = call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":name}),
        )
        .await;
        bindings[name] = json!({"uuid":added["uuid"]});
        call_ok(
            &client,
            "symbol_move",
            json!({"component":name,"position":{"x":x,"y":y}}),
        )
        .await;
    }
    for (net, pins, assign) in [
        ("EN", json!(["R1.2", "R2.1", "R3.1"]), true),
        ("GND", json!(["R4.2"]), true),
        ("TEST", json!(["R4.1"]), false),
    ] {
        let result = call_ok(
            &client,
            "connect",
            json!({"net":net,"pins":pins,"assign_only":assign}),
        )
        .await;
        if assign {
            assert_eq!(result["wires"], 0);
            assert_eq!(result["labels"], 0);
        }
    }
    let before = call_ok(&client, "schematic_get", json!({})).await;
    let pin = |name: &str| {
        before["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["pins"].as_array().unwrap())
            .find(|pin| pin["pin"] == name)
            .unwrap()["position"]
            .clone()
    };
    let r4 = pin("R4.2");
    let document = json!({
        "version":1,"schematic":"Main","components":bindings,
        "wire_groups":[
            {"net":"EN","pins":["R1.2","R2.1","R3.1"],
             "paths":[["R1.2","R2.1"],["R3.1",{"x":{"pin":"R3.1"},"y":{"pin":"R2.1"}}]]},
            {"net":"GND","pins":["R4.2"],"paths":[["R4.2",{"x":20,"y":r4["y"]}]],
             "label":{"x":20,"y":r4["y"]}}
        ],
        "notes":[{"text":"RESET","position":{"x":20,"y":30},"height_mm":1.5}]
    });
    let summary = call_ok(&client, "project_summary", json!({})).await;
    let netlist = call_ok(&client, "netlist", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;

    for (paths, diagnostic) in [
        (json!([["R4.2",{"x":20,"y":-10}]]), "horizontal or vertical"),
        (
            json!([["R4.2",{"x":20,"y":r4["y"]},{"x":20,"y":10}]]),
            "crosses or overlaps",
        ),
        (
            json!([["R4.2",{"x":-2,"y":r4["y"]}]]),
            "passes through symbol R4",
        ),
        // A coordinate on a pin of the group names that pin.
        (
            json!([["R4.2",{"x":{"pin":"R4.2"},"y":{"pin":"R4.2"}}]]),
            "Vertex 2 of wire path 1 lies exactly on pin R4.2",
        ),
    ] {
        let mut invalid = document.clone();
        invalid["wire_groups"][1]["paths"] = paths;
        invalid["wire_groups"][1]
            .as_object_mut()
            .unwrap()
            .remove("label");
        let result = call(&client, "design_preview", invalid).await;
        assert_eq!(result.is_error, Some(true));
        let error = result.structured_content.unwrap();
        assert!(error.to_string().contains(diagnostic), "{error}");
    }
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["diff"].as_array().unwrap().len(), 3);
    assert_eq!(preview["diff"][0]["field"], "wire_paths");
    assert_eq!(
        call_ok(&client, "project_summary", json!({})).await,
        summary
    );
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let after = call_ok(&client, "schematic_get", json!({})).await;
    let mut expected_symbols = before["symbols"].clone();
    for symbol in expected_symbols.as_array_mut().unwrap() {
        for pin in symbol["pins"].as_array_mut().unwrap() {
            if matches!(pin["net"].as_str(), Some("EN" | "GND")) {
                pin["wired"] = json!(true);
            }
        }
    }
    assert_eq!(after["symbols"], expected_symbols);
    let segments = after["net_segments"].as_array().unwrap();
    assert!(segments.contains(&before["net_segments"][0]));
    let en = segments.iter().find(|s| s["net"] == "EN").unwrap();
    assert_eq!(en["junctions"].as_array().unwrap().len(), 1);
    assert_eq!(en["lines"].as_array().unwrap().len(), 3);
    let wire_text = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main","components":document["components"],
            "review_components":["R1"],
            "notes":[{"text":"DO NOT CROSS","position":{"x":15,"y":0},"height":3.0}]}),
    )
    .await;
    assert!(
        wire_text["annotation_changes"]["introduced"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| {
                finding["first"]["kind"] == "schematic_text"
                    && finding["second"]["kind"] == "wire"
                    && finding["second"]["net"] == "EN"
            }),
        "{wire_text}"
    );
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    let mut unsafe_edit = document.clone();
    unsafe_edit["wire_groups"][0]["pins"] = json!(["R1.2", "R2.1"]);
    unsafe_edit["wire_groups"][0]["paths"] = json!([["R1.2", "R2.1"]]);
    let denied = call(&client, "design_preview", unsafe_edit).await;
    assert!(
        denied
            .structured_content
            .unwrap()
            .to_string()
            .contains("connections outside the group")
    );

    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let repeated = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(repeated["diff"], json!([]));
    let applied = call_ok(
        &client,
        "design_apply",
        json!({"preview":repeated["preview"]}),
    )
    .await;
    assert_eq!(applied["operation_count"], 0);
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);

    let mut move_branch = document;
    move_branch["components"]["R3"] = json!({"designator":"R3"});
    move_branch["block"] = json!({"members":["R3"],"direction":"row","gap":2,
        "min":{"x":21,"y":15},"max":{"x":37,"y":28},"baseline":20});
    let preview = call_ok(&client, "design_preview", move_branch.clone()).await;
    assert_eq!(preview["diff"].as_array().unwrap().len(), 2);
    assert_eq!(preview["diff"][0]["field"], "block_position");
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let moved = call_ok(&client, "schematic_get", json!({})).await;
    for symbol in after["symbols"].as_array().unwrap() {
        if symbol["name"] != "R3" {
            assert!(moved["symbols"].as_array().unwrap().contains(symbol));
        }
    }
    for segment in segments.iter().filter(|s| s["net"] != "EN") {
        assert!(moved["net_segments"].as_array().unwrap().contains(segment));
    }
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    let repeat = call_ok(&client, "design_preview", move_branch).await;
    assert_eq!(repeat["diff"], json!([]));
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_block_moves_only_selected_symbols_and_stubs() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Bounded layout"})).await;
    let mut bindings = json!({});
    for (name, x, y) in [("R1", 0.0, 0.0), ("R2", 25.4, 0.0), ("R3", 0.0, 50.8)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":name}),
        )
        .await;
        call_ok(
            &client,
            "symbol_move",
            json!({"component":name,"position":{"x":x,"y":y}}),
        )
        .await;
        let component = call_ok(&client, "component_get", json!({"component":name})).await;
        bindings[name] = json!({"uuid":component["uuid"]});
    }
    call_ok(
        &client,
        "connect",
        json!({"net":"EN","pins":["R1.2","R2.1","R3.2"],"max_wire_length":0}),
    )
    .await;
    let before = call_ok(&client, "schematic_get", json!({})).await;
    let netlist = call_ok(&client, "netlist", json!({})).await;
    let board = call_ok(&client, "board_get", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let summary = call_ok(&client, "project_summary", json!({})).await;
    let document = json!({
        "version":1,"schematic":"Main","components":bindings,
        "block":{"members":["R2","R1"],"direction":"row","gap":5,
            "min":{"x":-10,"y":40},"max":{"x":100,"y":65},"baseline":50.8},
    });
    let mut invalid = document.clone();
    invalid["block"]["max"]["x"] = json!(1);
    assert!(
        call(&client, "design_preview", invalid)
            .await
            .is_error
            .unwrap_or(false)
    );
    let mut column = document.clone();
    column["block"]["direction"] = json!("column");
    column["block"]["min"] = json!({"x":35,"y":25});
    column["block"]["max"] = json!({"x":75,"y":65});
    column["block"]["baseline"] = json!(50.8);
    let preview = call_ok(&client, "design_preview", column).await;
    let diff = preview["diff"].as_array().unwrap();
    assert_eq!(diff.len(), 2);
    assert!(diff.iter().all(|d| d["after"]["x"] == 50.8));
    assert!(diff[0]["after"]["y"].as_f64().unwrap() > diff[1]["after"]["y"].as_f64().unwrap());

    let reply = call(&client, "design_preview", document.clone()).await;
    assert!(reply.content.iter().any(|item| item.as_image().is_some()));
    let preview = &reply.structured_content.unwrap()["result"];
    let diff = preview["diff"].as_array().unwrap();
    assert_eq!(diff.len(), 2);
    assert!(
        diff.iter()
            .all(|d| d["field"] == "block_position" && d["after"]["y"] == 50.8)
    );
    assert!(diff[0]["after"]["x"].as_f64().unwrap() > 0.0);
    assert!(diff[0]["after"]["x"].as_f64().unwrap() < diff[1]["after"]["x"].as_f64().unwrap());
    assert_eq!(
        call_ok(&client, "project_summary", json!({})).await,
        summary
    );
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let after = call_ok(&client, "schematic_get", json!({})).await;
    let original_segments = before["net_segments"].as_array().unwrap();
    let new_segments = after["net_segments"].as_array().unwrap();
    assert_eq!(original_segments.len(), 3);
    assert_eq!(new_segments.len(), original_segments.len());
    for segment in original_segments {
        let new = new_segments
            .iter()
            .find(|s| s["uuid"] == segment["uuid"])
            .unwrap();
        let line = &segment["lines"][0];
        let pin = line["from"]["pin"]
            .as_str()
            .or(line["to"]["pin"].as_str())
            .unwrap();
        if pin.starts_with("R3.") {
            assert_eq!(new, segment);
        } else {
            assert_ne!(
                new["junctions"][0]["position"],
                segment["junctions"][0]["position"]
            );
            assert_eq!(new["lines"][0]["uuid"], line["uuid"]);
            assert_eq!(new["labels"][0]["uuid"], segment["labels"][0]["uuid"]);
        }
    }
    let fixed = before["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "R3")
        .unwrap();
    assert!(after["symbols"].as_array().unwrap().contains(fixed));
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    assert_eq!(call_ok(&client, "board_get", json!({})).await, board);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);

    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let repeat = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(repeat["diff"], json!([]));
    let noop = call_ok(
        &client,
        "design_apply",
        json!({"preview":repeat["preview"]}),
    )
    .await;
    assert_eq!(noop["operation_count"], 0);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);

    let mut wire = document.clone();
    wire["wire_groups"] = json!([{"net":"EN","pins":["R3.2","R2.1"]}]);
    let preview = call_ok(&client, "design_preview", wire).await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let wired = call_ok(&client, "schematic_get", json!({})).await;
    let denied = call(&client, "design_preview", document).await;
    assert!(denied.is_error.unwrap_or(false));
    assert!(
        denied
            .structured_content
            .unwrap()
            .to_string()
            .contains("shares wire segment")
    );
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, wired);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_creates_nets_parts_and_paths_together() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"One document"})).await;
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await;
    let device = &device["elements"][0];
    let component = &device["component"]["uuid"];
    let spec = |name, x, mirrored| {
        json!({"designator":name,"library_component":component,"device":device["uuid"],
            "value":"10 kΩ","position":{"x":x,"y":0},"mirrored":mirrored,
            "assign_only":true,"connections":{"2":"EN"}})
    };
    let mut document = json!({
        "version":1,"schematic":"Main","add_nets":["EN"],
        "add_components":{"pullup":spec("R1",0,false),"load":spec("R2",25,true)},
        "wire_groups":[{"net":"EN","paths":[["pullup.2","load.2"]]}],
        "nets":{"EN":["load.2"]},
    });
    document["add_components"]["load"]["fields"] = json!({
        "name":{"offset":{"x":2,"y":3},"rotation":0,"height":1.5}
    });
    let before = call_ok(&client, "project_summary", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let mut invalid = document.clone();
    invalid["add_components"]["pullup"]["connections"] = json!({"missing":"EN"});
    assert_eq!(
        call(&client, "design_preview", invalid).await.is_error,
        Some(true)
    );
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["diff"].as_array().unwrap().len(), 4);
    assert_eq!(preview["diff"][0]["field"], "add_net");
    assert_eq!(preview["diff"][3]["field"], "wire_paths");
    assert_eq!(preview["diff"][3]["pins"], json!(["pullup.2", "load.2"]));
    assert_eq!(preview["verified_pins"], 2);
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let after = call_ok(&client, "schematic_get", json!({})).await;
    assert_eq!(after["net_segments"].as_array().unwrap().len(), 1);
    assert_eq!(
        after["net_segments"][0]["lines"].as_array().unwrap().len(),
        1
    );
    assert!(
        after["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "R2" && s["mirrored"] == true)
    );
    let resistor = after["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "R2")
        .unwrap();
    let name = resistor["texts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["layer"] == "sym_names")
        .unwrap();
    assert_eq!(name["position"], json!({"x":27.0,"y":3.0}));
    assert_eq!(name["rotation"], 0.0);
    assert_eq!(name["height"], 1.5);
    assert_eq!(
        call_ok(&client, "netlist", json!({})).await["nets"]["EN"],
        json!(["R1.2", "R2.2"])
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "project_summary", json!({})).await["counts"],
        before["counts"]
    );
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let repeated = call_ok(&client, "design_preview", document).await;
    assert_eq!(repeated["diff"], json!([]));
    assert_eq!(
        call_ok(
            &client,
            "design_apply",
            json!({"preview":repeated["preview"]})
        )
        .await["operation_count"],
        0
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_topology_edits_are_guarded_and_replayable() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Topology review"})).await;
    let r1 = call_ok(
        &client,
        "component_add",
        json!({"part":"R-0805","designator":"R1","position":{"x":0,"y":0}}),
    )
    .await;
    let r2 = call_ok(
        &client,
        "component_add",
        json!({"part":"R-0805","designator":"R2","position":{"x":40,"y":0}}),
    )
    .await;
    call_ok(
        &client,
        "connect",
        json!({"net":"EN","pins":["R1.2","R2.1"],"assign_only":true}),
    )
    .await;
    let prepared = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main","add_nets":["SPARE"],
            "components":{"R1":{"uuid":r1["uuid"]},"R2":{"uuid":r2["uuid"]}},
            "wire_groups":[{"net":"EN","paths":[["R1.2","R2.1"]]}]}),
    )
    .await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":prepared["preview"]}),
    )
    .await;
    let page = call_ok(&client, "schematic_get", json!({})).await;
    let netlist = call_ok(&client, "netlist", json!({})).await;
    let segments = page["net_segments"].as_array().unwrap();
    assert_eq!(segments.len(), 1);
    assert!(segments[0]["labels"].as_array().unwrap().is_empty());
    let removal = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main","remove_components":[r2["uuid"]]}),
    )
    .await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":removal["preview"]}),
    )
    .await;
    assert_eq!(
        call_ok(&client, "netlist", json!({})).await["nets"]["EN"],
        json!(["R1.2"])
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, page);
    let summary = call_ok(&client, "project_summary", json!({})).await;
    let document = json!({"version":1,"schematic":"Main",
        "components":{"r":{"uuid":r1["uuid"]}},"remove_components":[r2["uuid"]],
        "add_nets":["RESET"],"pin_nets":{"r.2":{"expected":"EN","set":"RESET"}}});
    for edit in [
        json!({"expected":"OTHER","set":"RESET"}),
        json!({"expected":"EN"}),
    ] {
        let mut invalid = document.clone();
        invalid["pin_nets"]["r.2"] = edit;
        assert_eq!(
            call(&client, "design_preview", invalid).await.is_error,
            Some(true)
        );
        assert_eq!(
            call_ok(&client, "project_summary", json!({})).await,
            summary
        );
    }
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["diff"].as_array().unwrap().len(), 3);
    let erc = &preview["erc"];
    let mentions = |group: &str, name: &str| {
        erc[group].as_array().unwrap().iter().any(|message| {
            message["kind"].as_str().unwrap().starts_with("OpenNet(")
                && message["message"].as_str().unwrap().contains(name)
        })
    };
    assert!(mentions("introduced", "RESET"));
    assert!(mentions("inherited", "SPARE"));
    assert!(!mentions("introduced", "SPARE"));
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, page);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let applied = call_ok(&client, "netlist", json!({})).await;
    assert_eq!(applied["nets"], json!({"RESET":["R1.2"],"SPARE":[]}));
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, page);
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "netlist", json!({})).await, applied);
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    assert_eq!(
        call_ok(&client, "design_preview", document).await["diff"],
        json!([])
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_preview_reports_resolved_erc_without_changing_approvals() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(&client, "project_create", json!({"name":"ERC review"})).await;
    for (name, x) in [("R1", 0), ("R2", 40)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":name,"position":{"x":x,"y":0}}),
        )
        .await;
    }
    call_ok(&client, "connect", json!({"net":"EN","pins":["R1.2"]})).await;
    let net = call_ok(&client, "net_list", json!({"net":"EN"})).await["nets"][0]["uuid"].clone();
    use foilfern_core::serialization::{List, SExpression};
    let mut approval = List::new("approved");
    approval.push(SExpression::token("open_net"));
    let net: foilfern_core::types::Uuid = net.as_str().unwrap().parse().unwrap();
    approval.append_child("net", &net);
    call_ok(
        &client,
        "mutation_apply",
        json!({"mutation":{"SetErcApprovals":[SExpression::List(approval)]}}),
    )
    .await;
    let erc = call_ok(&client, "erc_run", json!({"include_approved":true})).await;
    assert_eq!(erc["approved"], 1);
    let before = call_ok(&client, "project_summary", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let response = call(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main","image_region":{"min":{"x":20,"y":-10},"max":{"x":60,"y":10}},
        "components":{"r2":{"designator":"R2"}},"pin_nets":{"r2.1":{"expected":null,"set":"EN"}}}),
    )
    .await;
    assert_ne!(response.is_error, Some(true));
    let preview = &response.structured_content.as_ref().unwrap()["result"];
    assert_eq!(preview["images"], json!(["after", "before"]));
    assert_eq!(
        preview["image_region"],
        json!({"min":{"x":20.0,"y":-10.0},"max":{"x":60.0,"y":10.0}})
    );
    let images: Vec<_> = response
        .content
        .iter()
        .filter_map(|content| match content {
            ContentBlock::Image(image) => Some(image),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 2);
    assert_ne!(images[0].data, images[1].data);
    let render = call(
        &client,
        "render",
        json!({"schematic":"Main", "image_region":preview["image_region"]}),
    )
    .await;
    assert_ne!(render.is_error, Some(true));
    let result = &render.structured_content.as_ref().unwrap()["result"];
    assert_eq!(result["image_region"], preview["image_region"]);
    // The requested 40 x 20 mm crop is centered inside 1600 x 1200 px.
    assert_eq!(
        result["images"][0]["mm_to_px"],
        json!([40.0, 0.0, 0.0, -40.0, -800.0, 600.0])
    );
    let live_png = render.content.iter().find_map(|content| match content {
        ContentBlock::Image(image) => Some(image),
        _ => None,
    });
    assert_eq!(live_png.unwrap().data, images[1].data);
    let invalid = call(
        &client,
        "render",
        json!({"target":"board", "image_region":{"min":{"x":1,"y":0},"max":{"x":1,"y":10}}}),
    )
    .await;
    assert_eq!(invalid.is_error, Some(true));
    assert_eq!(
        invalid.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    assert_eq!(preview["erc"]["introduced"], json!([]));
    assert!(
        preview["erc"]["resolved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["approved"] == true
                && finding["kind"].as_str().unwrap().starts_with("OpenNet("))
    );
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(
        call_ok(&client, "erc_run", json!({"include_approved":true})).await,
        erc
    );
    let unknown = call(
        &client,
        "design_discard",
        json!({"preview":"00000000-0000-4000-8000-000000000000"}),
    )
    .await;
    assert_eq!(unknown.is_error, Some(true));
    assert_eq!(
        unknown.structured_content.unwrap()["error"]["kind"],
        "not_found"
    );
    let args = json!({"preview":preview["preview"]});
    assert_eq!(call_ok(&client, "design_discard", args.clone()).await, args);
    let refused = call(&client, "design_apply", args).await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "not_found"
    );
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_board_requirements_gate_routing_and_survive_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(
        &client,
        "project_create",
        json!({"name":"Board requirements"}),
    )
    .await;
    for (name, x) in [("R1", 5), ("R2", 15), ("R3", 23)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":name}),
        )
        .await;
        call_ok(
            &client,
            "device_place",
            json!({
                "component":name,"position":{"x":x,"y":10},"rotation":90
            }),
        )
        .await;
    }
    call_ok(
        &client,
        "connect",
        json!({"net":"A","pins":["R1.1","R2.1"]}),
    )
    .await;
    call_ok(
        &client,
        "connect",
        json!({"net":"B","pins":["R1.2","R3.2"]}),
    )
    .await;
    call_ok(
        &client,
        "board_set_outline",
        json!({"width":30,"height":20}),
    )
    .await;
    let protected = call_ok(
        &client,
        "trace_add",
        json!({
            "from":"R1.2","to":"R3.2","layer":"top","width":0.3
        }),
    )
    .await["traces"][0]["uuid"]
        .clone();
    let baseline = call_ok(&client, "board_get", json!({})).await;
    let stale = call_ok(&client, "routing_prepare", json!({"nets":["A"]})).await;
    let empty = call_ok(&client, "board_requirements_get", json!({})).await;
    assert_eq!(empty["document"]["requirements"], json!([]));
    let document = json!({"version":1,"requirements":[
        {"id":"placement","source":"Mechanical review","severity":"hard","board":"default",
         "check":{"kind":"device_region","component":"R2","min":{"x":11,"y":9},"max":{"x":15,"y":11}}},
        {"id":"distance","source":"Board layout","severity":"hard","board":"default",
         "check":{"kind":"pad_distance","from":"R1.1","to":"R2.1","max_distance_mm":10.1}},
        {"id":"short-path","source":"Board layout","severity":"hard","board":"default",
         "check":{"kind":"trace_path","from":"R1.1","to":"R2.1","max_length_mm":7,"max_layer_changes":0,"layers":["top"]}},
        {"id":"top-only","source":"Layer plan","severity":"hard","board":"default",
         "check":{"kind":"net_routing","net":"A","layers":["top"],"allow_vias":false,"priority":true}},
        {"id":"reference","source":"Board layout","severity":"hard","board":"default",
         "check":{"kind":"protected_copper","object":protected}},
        {"id":"distance-advisory","source":"Board layout","severity":"warning","board":"default",
         "check":{"kind":"pad_distance","from":"R1.1","to":"R2.1","max_distance_mm":5}}
    ]});
    let stored = call_ok(
        &client,
        "board_requirements_set",
        json!({
            "expected_revision":empty["revision"],"document":document
        }),
    )
    .await["document"]
        .clone();
    let status = call_ok(&client, "board_requirements_check", json!({})).await;
    assert_eq!(status["pending_requirements"], json!(["short-path"]));
    assert_eq!(status["blocking_requirements"], json!([]));
    let stale_apply = call(
        &client,
        "routing_apply",
        json!({"candidate":stale["candidate"]}),
    )
    .await;
    assert_eq!(
        stale_apply.structured_content.unwrap()["error"]["kind"],
        "stale_revision"
    );
    call_ok(
        &client,
        "routing_discard",
        json!({"candidate":stale["candidate"]}),
    )
    .await;
    let revision = status["revision"].clone();
    let unchanged = call_ok(
        &client,
        "board_requirements_set",
        json!({
            "expected_revision":revision,"document":stored
        }),
    )
    .await;
    assert_eq!(unchanged["change_count"], 0);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "board_requirements_get", json!({})).await["document"],
        empty["document"]
    );
    call_ok(&client, "redo", json!({})).await;
    let saved = call_ok(&client, "board_requirements_get", json!({})).await;
    assert_eq!(saved["document"], stored);

    let blocked = call(&client, "trace_remove", json!({"uuids":[protected]})).await;
    assert_eq!(
        blocked.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    let blocked = call(
        &client,
        "routing_repair_start",
        json!({
            "target":"A","groups":[[protected]],
            "region":{"min":{"x":0,"y":0},"max":{"x":30,"y":20}},
            "rip_up_region":{"min":{"x":0.5,"y":8},"max":{"x":27,"y":13}}
        }),
    )
    .await;
    let error = &blocked.structured_content.unwrap()["error"];
    assert_eq!(error["kind"], "refused", "{error:#}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("protected copper"),
        "{error:#}"
    );

    let denied = call(
        &client,
        "routing_prepare",
        json!({
            "nets":["A"],"layers":["bottom"]
        }),
    )
    .await
    .structured_content
    .unwrap()["result"]
        .clone();
    assert_eq!(denied["routing"]["traces"], 0, "{denied:#}");
    call_ok(
        &client,
        "routing_discard",
        json!({"candidate":denied["candidate"]}),
    )
    .await;
    let too_long = call(&client, "routing_prepare", json!({"nets":["A"]}))
        .await
        .structured_content
        .unwrap();
    let result = &too_long["result"];
    let findings = result["validation"]["board_requirements_after"]
        .as_array()
        .unwrap();
    let path = findings
        .iter()
        .find(|finding| finding["id"] == "short-path")
        .unwrap();
    assert_eq!(path["status"], "fail");
    assert_eq!(path["measured"]["layers"], json!(["top_cu"]));
    let refused = call(
        &client,
        "routing_apply",
        json!({"candidate":result["candidate"]}),
    )
    .await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    call_ok(
        &client,
        "routing_discard",
        json!({"candidate":result["candidate"]}),
    )
    .await;
    let direct = call(
        &client,
        "autoroute",
        json!({"backend":"builtin","nets":["A"]}),
    )
    .await;
    assert_eq!(
        direct.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, baseline);

    let compare = call_ok(
        &client,
        "routing_placement_compare",
        json!({
            "targets":[{"component":"R2","positions":[{"x":11,"y":10},{"x":10,"y":10}]}],
            "copper":{"route":{"nets":["A"]}}
        }),
    )
    .await;
    assert_eq!(
        compare["trials"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|trial| trial["candidate"].is_string())
            .count(),
        1,
        "{compare:#}"
    );
    assert!(
        compare["trials"].as_array().unwrap().iter().any(|trial| {
            trial["validation"]["board_requirements_after"]
                .as_array()
                .is_some_and(|findings| {
                    findings
                        .iter()
                        .any(|finding| finding["id"] == "placement" && finding["status"] == "fail")
                })
        }),
        "{compare:#}"
    );
    let applied = call_ok(
        &client,
        "routing_apply",
        json!({"candidate":compare["recommended"]}),
    )
    .await;
    assert_eq!(applied["validation"]["acceptable"], true, "{applied:#}");
    let status = call_ok(&client, "board_requirements_check", json!({})).await;
    assert_eq!(status["pending_requirements"], json!([]));
    assert_eq!(status["blocking_requirements"], json!([]));
    assert!(
        status["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["id"] == "distance-advisory" && finding["status"] == "fail")
    );
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    assert_eq!(
        call_ok(&client, "board_requirements_get", json!({})).await["document"],
        stored
    );
    assert_eq!(
        call_ok(&client, "board_requirements_check", json!({})).await["findings"],
        status["findings"]
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_schematic_requirements_persist_and_gate_design_apply() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(
        &client,
        "project_create",
        json!({"name":"Design requirements"}),
    )
    .await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"R-0805","designator":"R1","position":{"x":0,"y":0}}),
    )
    .await;
    call_ok(&client, "connect", json!({"net":"EN","pins":["R1.1"]})).await;
    let part = call_ok(&client, "component_get", json!({"component":"R1"})).await;
    let sheet = call_ok(&client, "schematic_get", json!({})).await;
    let net = call_ok(&client, "net_list", json!({"net":"EN"})).await["nets"][0]["uuid"].clone();
    let signal = part["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|signal| signal["net"] == "EN")
        .unwrap();
    let symbol = json!({"schematic":sheet["uuid"],"symbol":sheet["symbols"][0]["uuid"]});
    let empty = call_ok(&client, "requirements_get", json!({})).await;
    let stale = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main"}),
    )
    .await;
    let document = json!({"version":1,"requirements":[
        {"id":"anchor","source":"placement review","severity":"hard",
         "check":{"kind":"symbol_position","symbol":symbol,"position":{"x":0.0,"y":0.0}}},
        {"id":"region","source":"placement review","severity":"warning",
         "check":{"kind":"symbol_region","symbol":symbol,"min":{"x":-2.0,"y":-2.0},"max":{"x":-1.0,"y":-1.0}}},
        {"id":"rotation","source":"placement review","severity":"hard",
         "check":{"kind":"symbol_orientation","symbol":symbol,"rotation":360.0,"mirrored":false}},
        {"id":"enable","source":"EN/RESET circuit","severity":"hard",
         "check":{"kind":"pin_net","pin":{"component":part["uuid"],"signal":signal["uuid"]},"net":net}}
    ]});
    let mut invalid = document.clone();
    invalid["requirements"][3]["check"]
        .as_object_mut()
        .unwrap()
        .remove("net");
    assert_eq!(
        call(
            &client,
            "requirements_set",
            json!({"expected_revision":empty["revision"],"document":invalid})
        )
        .await
        .is_error,
        Some(true)
    );
    assert_eq!(call_ok(&client, "requirements_get", json!({})).await, empty);
    let set = call_ok(
        &client,
        "requirements_set",
        json!({"expected_revision":empty["revision"],"document":document}),
    )
    .await;
    assert_eq!(set["change_count"], 1);
    let error = call(&client, "design_apply", json!({"preview":stale["preview"]}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(error["error"]["kind"], "stale_revision");
    let saved = call_ok(&client, "requirements_get", json!({})).await;
    let mut reversed = document.clone();
    reversed["requirements"].as_array_mut().unwrap().reverse();
    let repeated = call_ok(
        &client,
        "requirements_set",
        json!({"expected_revision":saved["revision"],"document":reversed}),
    )
    .await;
    assert_eq!(repeated["change_count"], 0);
    assert_eq!(call_ok(&client, "requirements_get", json!({})).await, saved);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "requirements_get", json!({})).await["document"],
        empty["document"]
    );
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(
        call_ok(&client, "requirements_get", json!({})).await["document"],
        saved["document"]
    );
    let net_key = net.as_str().unwrap();
    let rename = json!({"version":1,"schematic":"Main","rename_nets":{(net_key):{"expected":"EN","set":"ENABLE"}},
        "components":{"r":{"uuid":part["uuid"]}},"nets":{"ENABLE":["r.1"]}});
    let mut conflict = rename.clone();
    conflict["rename_nets"][net_key]["expected"] = json!("WRONG");
    let before = call_ok(&client, "netlist", json!({})).await;
    let rejected = call(&client, "design_preview", conflict)
        .await
        .structured_content
        .unwrap();
    assert_eq!(rejected["error"]["kind"], "conflict");
    let renamed = call_ok(&client, "design_preview", rename.clone()).await;
    assert_eq!(
        renamed["diff"],
        json!([{"field":"net_name","uuid":net,"before":"EN","after":"ENABLE"}])
    );
    assert_eq!(renamed["erc"]["introduced"], json!([]));
    assert_eq!(renamed["erc"]["resolved"], json!([]));
    assert_eq!(call_ok(&client, "netlist", json!({})).await, before);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":renamed["preview"]}),
    )
    .await;
    assert_eq!(
        call_ok(&client, "net_list", json!({"net":"ENABLE"})).await["nets"][0]["uuid"],
        net
    );
    assert_eq!(
        call_ok(&client, "design_preview", rename).await["diff"],
        json!([])
    );
    let live = call_ok(&client, "requirements_check", json!({})).await;
    assert_eq!(live["findings"][0]["status"], "pass");
    assert_eq!(live["findings"][1]["status"], "pass");
    assert_eq!(live["findings"][1]["measured"]["net"], net);
    assert_eq!(live["findings"][2]["status"], "fail");
    assert_eq!(live["findings"][3]["status"], "pass");
    assert_eq!(
        live["findings"][3]["measured"],
        json!({"rotation":0.0,"mirrored":false})
    );
    assert_eq!(live["blocking_requirements"], json!([]));

    let allowed = call_ok(&client, "design_preview", json!({"version":1,"schematic":"Main","components":{"r":{"uuid":part["uuid"],"value":{"expected":part["value"],"set":"10k"}}}})).await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":allowed["preview"]}),
    )
    .await;
    let before = call_ok(&client, "project_summary", json!({})).await;
    let removal = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main","remove_components":[part["uuid"]]}),
    )
    .await;
    assert_eq!(
        removal["requirements"]["findings"][0]["missing_reference"],
        "symbol"
    );
    assert_eq!(
        removal["requirements"]["findings"][1]["missing_reference"],
        "component"
    );
    let moved = call_ok(&client, "design_preview", json!({"version":1,"schematic":"Main","components":{"r":{"uuid":part["uuid"],"position":{"expected":{"x":0,"y":0},"set":{"x":5,"y":5}}}}})).await;
    let evidence = &moved["requirements"];
    assert_eq!(
        evidence["artifact"],
        json!({"kind":"design_preview","base_revision":moved["base_revision"],"preview":moved["preview"]})
    );
    assert_eq!(evidence["blocking_requirements"], json!(["anchor"]));
    assert_eq!(
        evidence["findings"][0]["measured"]["position"],
        json!({"x":5.0,"y":5.0})
    );
    let refused = call(&client, "design_apply", json!({"preview":moved["preview"]}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(refused["error"]["kind"], "refused");
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);

    let oriented = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main",
        "components":{"r":{"uuid":part["uuid"],"symbols":{(symbol["symbol"].as_str().unwrap()):{
            "rotation":{"expected":0,"set":90},"mirrored":{"expected":false,"set":true}
        }}}}}),
    )
    .await;
    assert_eq!(
        oriented["requirements"]["blocking_requirements"],
        json!(["rotation"])
    );
    assert_eq!(
        oriented["requirements"]["findings"][3]["measured"],
        json!({"rotation":90.0,"mirrored":true})
    );
    let refused = call(
        &client,
        "design_apply",
        json!({"preview":oriented["preview"]}),
    )
    .await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);

    call_ok(&client, "project_save", json!({})).await;
    let path = Path::new(project["path"].as_str().unwrap());
    let asset = path
        .parent()
        .unwrap()
        .join(foilfern_core::project::schematic_requirements::PATH);
    let bytes = std::fs::read(&asset).unwrap();
    call_ok(&client, "project_close", json!({})).await;
    if let Some(cli) = crate::common::upstream_cli() {
        let (ok, output) =
            crate::common::run_cli(&cli, &["open-project", path.to_str().unwrap(), "--save"]);
        assert!(ok, "upstream save failed: {output}");
        assert_eq!(std::fs::read(&asset).unwrap(), bytes);
    }
    call_ok(&client, "project_open", json!({"path":path})).await;
    let reopened = call_ok(&client, "requirements_get", json!({})).await;
    assert_eq!(reopened["document"], saved["document"]);
    assert_eq!(
        call_ok(&client, "requirements_check", json!({})).await["findings"],
        live["findings"]
    );
    call_ok(
        &client,
        "requirements_set",
        json!({"expected_revision":reopened["revision"],"document":empty["document"]}),
    )
    .await;
    call_ok(&client, "project_save", json!({})).await;
    assert!(!asset.exists());
    call_ok(&client, "undo", json!({})).await;
    call_ok(&client, "project_save", json!({})).await;
    assert_eq!(std::fs::read(asset).unwrap(), bytes);

    let archive_job =
        foilfern_core::job::OutputJob::new_default::<foilfern_core::job::LppzOutputJob>();
    call_ok(
        &client,
        "mutation_apply",
        json!({"mutation":{"SetOutputJobs":[archive_job]}}),
    )
    .await;
    let archive_output = call_ok(
        &client,
        "jobs_run",
        json!({"output_dir":tmp.path().join("archive")}),
    )
    .await;
    let archive =
        foilfern_core::fileio::FilePath::new(archive_output["files"][0].as_str().unwrap()).unwrap();
    let directory = foilfern_core::fileio::TransactionalDirectory::new_temporary().unwrap();
    directory.file_system().load_from_zip(&archive).unwrap();
    let archived_project = foilfern_core::project::ProjectLoader::new()
        .open(directory, path.file_name().unwrap().to_str().unwrap())
        .unwrap();
    use foilfern_core::fileio::FileSystem;
    assert_eq!(
        archived_project
            .directory()
            .read(foilfern_core::project::schematic_requirements::PATH)
            .unwrap(),
        bytes
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_add_component_replays_library_and_keeps_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Design Add"})).await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"R-0805","designator":"R1"}),
    )
    .await;
    for (pin, net) in [("R1.1", "VCC"), ("R1.2", "GND")] {
        call_ok(&client, "connect", json!({"pins":[pin],"net":net})).await;
    }
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"C-0805","kind":"device"}),
    )
    .await["elements"][0]
        .clone();
    let document = json!({
        "version":1,"schematic":"Main","components":{},
        "add_components":{"decoupler":{
            "designator":"C1","device":device["uuid"],
            "part":{"mpn":"TEST-100N-0805","manufacturer":"Test Manufacturer","attributes":{"LCSC":"C12345"}},
            "attributes":{"PURPOSE":"decoupling"},
            "value":"100 nF","position":{"x":40.64,"y":40.64},"connections":{"1":"VCC","2":"GND"}
        }}
    });
    let before = call_ok(&client, "project_summary", json!({})).await;
    let mut invalid = document.clone();
    invalid["add_components"]["decoupler"]["connections"]["2"] = json!("missing");
    let rejected = call(&client, "design_preview", invalid).await;
    assert_eq!(
        rejected.structured_content.unwrap()["error"]["kind"],
        "not_found"
    );
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);

    for (field, value) in [
        ("part", json!({"mpn":""})),
        ("device", Value::Null),
        (
            "library_component",
            json!("00000000-0000-0000-0000-000000000001"),
        ),
        ("attributes", json!({"bad key":"no"})),
        ("attributes", json!({"FOILFERN_DESIGN_KEY":"stolen"})),
    ] {
        let mut invalid = document.clone();
        invalid["add_components"]["decoupler"][field] = value;
        assert!(
            call(&client, "design_preview", invalid)
                .await
                .is_error
                .unwrap_or(false)
        );
        assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);
    }

    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["diff"].as_array().unwrap().len(), 1);
    let change = &preview["diff"][0];
    let id = &change["uuid"];
    assert_eq!(change["connections"].as_array().unwrap().len(), 2);
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, before);
    let applied = call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    assert!(
        applied["operation_count"].as_u64().unwrap() > applied["mutation_count"].as_u64().unwrap()
    );
    let mut changed_part = document.clone();
    changed_part["add_components"]["decoupler"]["part"]["mpn"] = json!("DIFFERENT-PART");
    let rejected = call(&client, "design_preview", changed_part).await;
    assert_eq!(
        rejected.structured_content.unwrap()["error"]["kind"],
        "conflict"
    );
    let installed = call_ok(&client, "project_summary", json!({})).await;
    assert_eq!(
        installed["counts"]["library"]["devices"].as_u64().unwrap(),
        before["counts"]["library"]["devices"].as_u64().unwrap() + 1
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "project_summary", json!({})).await["counts"],
        before["counts"]
    );
    call_ok(&client, "redo", json!({})).await;
    call_ok(
        &client,
        "device_place",
        json!({"component":"C1","position":{"x":10,"y":10}}),
    )
    .await;
    let bom = call_ok(
        &client,
        "export_bom",
        json!({"additional_attributes":["LCSC[]","PURPOSE"]}),
    )
    .await;
    let csv = bom["csv"].as_str().unwrap();
    for value in [
        "TEST-100N-0805",
        "Test Manufacturer",
        "C12345",
        "decoupling",
    ] {
        assert!(csv.contains(value), "{csv}");
    }
    let rename = json!({"version":1,"schematic":"Main", "components":{
        "cap":{"uuid":id,"name":{"expected":"C1","set":"C7"}}
    }});
    let mut conflict = rename.clone();
    conflict["components"]["cap"]["name"]["expected"] = json!("C2");
    let refused = call(&client, "design_preview", conflict).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "conflict"
    );
    let before_rename = call_ok(&client, "schematic_get", json!({})).await;
    let renamed = call_ok(&client, "design_preview", rename.clone()).await;
    assert_eq!(
        renamed["diff"],
        json!([{"component":"cap","uuid":id,"field":"name","before":"C1","after":"C7"}])
    );
    assert_eq!(
        call_ok(&client, "schematic_get", json!({})).await,
        before_rename
    );
    call_ok(
        &client,
        "design_apply",
        json!({"preview":renamed["preview"]}),
    )
    .await;
    let moved = json!({"x":48.26,"y":40.64});
    call_ok(
        &client,
        "symbol_move",
        json!({"component":"C7","position":moved}),
    )
    .await;
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let repeat = call_ok(&client, "design_preview", document).await;
    assert_eq!(repeat["diff"], json!([]));
    let noop = call_ok(
        &client,
        "design_apply",
        json!({"preview":repeat["preview"]}),
    )
    .await;
    assert_eq!(noop["operation_count"], 0);
    let component = call_ok(&client, "component_get", json!({"component":"C7"})).await;
    assert_eq!(&component["uuid"], id);
    assert_eq!(
        component["assembly_options"][0]["parts"][0]["mpn"],
        "TEST-100N-0805"
    );
    assert_eq!(
        component["assembly_options"][0]["parts"][0]["manufacturer"],
        "Test Manufacturer"
    );
    assert_eq!(component["symbols"][0]["position"], moved);
    let renamed_again = call_ok(&client, "design_preview", rename).await;
    assert_eq!(renamed_again["diff"], json!([]));
    call_ok(
        &client,
        "component_add",
        json!({"part":"C-0805","designator":"C8"}),
    )
    .await;
    let mut target_text = Value::Null;
    for component in ["C7", "C8"] {
        call_ok(
            &client,
            "symbol_text_move",
            json!({
                "component":component,"text":"name","position":{"x":50,"y":48},"height":3.0,"rotation":0
            }),
        )
        .await.clone_into(&mut target_text);
    }
    let reviewed = call_ok(
        &client,
        "design_preview",
        json!({
            "version":1,"schematic":"Main","components":{"cap":{"uuid":id}}
        }),
    )
    .await;
    assert_eq!(reviewed["diff"], json!([]));
    let live = call(
        &client,
        "schematic_review",
        json!({"schematic":"Main","components":["C7"]}),
    )
    .await;
    assert_ne!(live.is_error, Some(true));
    let envelope = live.structured_content.unwrap();
    assert_eq!(envelope["outcome"], "partial");
    assert_eq!(envelope["result"]["next_action"]["tool"], "schematic_tidy");
    let live = &envelope["result"];
    assert_eq!(live["annotation_overlaps"], reviewed["annotation_overlaps"]);
    assert_eq!(reviewed["annotation_changes"]["introduced"], json!([]));
    assert_eq!(reviewed["annotation_changes"]["resolved"], json!([]));
    assert_eq!(
        reviewed["annotation_changes"]["inherited"],
        live["annotation_overlaps"]
    );
    assert!(
        reviewed["annotation_overlaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|overlap| {
                [
                    overlap["first"]["component"].as_str(),
                    overlap["second"]["component"].as_str(),
                ]
                .contains(&Some("C8"))
            }),
        "{reviewed}"
    );
    let component = call_ok(&client, "component_get", json!({"component":"C8"})).await;
    let moved = call_ok(
        &client,
        "design_preview",
        json!({
            "version":1,"schematic":"Main","review_components":["cap"],
            "components":{"cap":{"uuid":component["uuid"],
                "text_positions":{(target_text["uuid"].as_str().unwrap()):{
                    "expected":{"x":50,"y":48},"set":{"x":70,"y":70}
                }}
            }}
        }),
    )
    .await;
    assert_eq!(moved["diff"][0]["field"], "text_position");
    assert_eq!(moved["annotation_overlaps"], json!([]));
    assert_eq!(
        moved["annotation_changes"]["resolved"],
        live["annotation_overlaps"]
    );
    assert_eq!(moved["annotation_changes"]["introduced"], json!([]));
    call_ok(&client, "design_apply", json!({"preview":moved["preview"]})).await;
    let reverted = call_ok(
        &client,
        "design_preview",
        json!({
            "version":1,"schematic":"Main","review_components":["cap"],
            "components":{"cap":{"uuid":component["uuid"],
                "text_positions":{(target_text["uuid"].as_str().unwrap()):{
                    "expected":{"x":70,"y":70},"set":{"x":50,"y":48}
                }}
            }}
        }),
    )
    .await;
    assert_eq!(
        reverted["annotation_changes"]["introduced"],
        live["annotation_overlaps"]
    );
    assert_eq!(reverted["annotation_changes"]["inherited"], json!([]));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_places_one_symbol_field_within_bounds() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Field placement"})).await;
    for (name, x) in [("R1", 0), ("R2", 20)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":name,"position":{"x":x,"y":0}}),
        )
        .await;
        call_ok(&client, "symbol_text_move", json!({"component":name,"text":"name","position":{"x":10,"y":8},"height":3.0,"rotation":0})).await;
    }
    call_ok(
        &client,
        "connect",
        json!({"net":"LINK","pins":["R1.2","R2.1"]}),
    )
    .await;
    let before = call_ok(&client, "schematic_get", json!({})).await;
    let netlist = call_ok(&client, "netlist", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let request = json!({"version":1,"schematic":"Main","components":{"part":{"designator":"R1"}},
        "place_text":{"component":"part","text":"name","min":{"x":5,"y":4},"max":{"x":15,"y":12}}});
    let standard = call(&client, "schematic_review", json!({}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(standard["outcome"], "partial");
    assert!(standard["result"].get("export_fields").is_none());
    let grouped = call(&client, "design_review", json!({"schematics":["Main"]}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(grouped["outcome"], "partial");
    assert_eq!(grouped["result"]["pages"][0]["layout_outcome"], "partial");
    assert_eq!(
        grouped["result"]["pages"][0]["annotation_overlaps"],
        standard["result"]["annotation_overlaps"]
    );
    assert!(
        grouped["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message.as_str().unwrap().starts_with("Main: "))
    );
    let focused = call(
        &client,
        "schematic_review",
        json!({"components":["R1"],"check_export_fields":true}),
    )
    .await
    .structured_content
    .unwrap();
    assert_eq!(focused["outcome"], "partial");
    let contacts = focused["result"]["export_fields"]["contacts"]
        .as_array()
        .unwrap();
    assert!(!contacts.is_empty());
    assert!(contacts.iter().all(|contact| contact["component"] == "R1"));
    let active = contacts
        .iter()
        .find(|c| c["field"]["layer"] == "sym_names")
        .unwrap();
    assert_eq!(active["text_or_image"], true);
    assert_eq!(active["bounds_mm"].as_array().unwrap().len(), 4);
    let mut too_dense = request.clone();
    too_dense["place_text"]["step_mm"] = json!(0.001);
    let refused = call(&client, "design_preview", too_dense).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    let mut too_small = request.clone();
    too_small["place_text"]["max"] = json!({"x":5.01,"y":4.01});
    let no_fit = call_ok(&client, "design_preview", too_small).await;
    assert_eq!(no_fit["text_placement"]["status"], "no_fit");
    assert_eq!(no_fit["diff"], json!([]));
    let proposed = call_ok(&client, "design_preview", request.clone()).await;
    assert_eq!(proposed["text_placement"]["status"], "moved");
    assert_eq!(proposed["diff"].as_array().unwrap().len(), 1);
    assert_eq!(proposed["diff"][0]["field"], "text_position");
    assert_eq!(proposed["annotation_changes"]["introduced"], json!([]));
    assert_eq!(
        proposed["annotation_changes"]["resolved"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":proposed["preview"]}),
    )
    .await;
    let after = call_ok(&client, "schematic_get", json!({})).await;
    let mut expected = before.clone();
    let text = expected["symbols"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|symbol| symbol["component"] == "R1")
        .unwrap()["texts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|text| text["uuid"] == proposed["text_placement"]["text"])
        .unwrap();
    text["position"] = proposed["text_placement"]["position"].clone();
    assert_eq!(after, expected);
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, before);
    call_ok(&client, "redo", json!({})).await;
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let repeated = call_ok(&client, "design_preview", request).await;
    assert_eq!(repeated["text_placement"]["status"], "unchanged");
    let exported = call_ok(
        &client,
        "design_review",
        json!({"check_export_fields":true}),
    )
    .await;
    assert!(exported["export_fields"]["checked"].as_u64().unwrap() >= 2);
    assert!(
        exported["export_fields"]["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .all(
                |item| item["field"]["uuid"] != proposed["text_placement"]["text"]
                    || item["component"] != "R1"
            )
    );
    assert_eq!(repeated["diff"], json!([]));
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, after);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_placement_search_generates_poses_and_stops_on_budget_or_cancel() {
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Placement search"}),
    )
    .await;
    for (designator, x) in [("R1", 5), ("R2", 15)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"R-0805","designator":designator}),
        )
        .await;
        call_ok(
            &client,
            "device_place",
            json!({"component":designator,"position":{"x":x,"y":10},"rotation":90}),
        )
        .await;
    }
    call_ok(
        &client,
        "connect",
        json!({"net":"A","pins":["R1.1","R2.1"]}),
    )
    .await;
    call_ok(
        &client,
        "board_set_outline",
        json!({"width":30,"height":20}),
    )
    .await;
    let before = call_ok(&client, "board_get", json!({})).await;
    let mut request = json!({
        "targets":[{"component":"R2",
            "region":{"min":{"x":9,"y":10},"max":{"x":12,"y":10.5}}, "pitch_mm":1
        }],
        "trace_requirements":[{"requirement":{"path":{"from":"R1.1","to":"R2.1"}},"minimize":true}],
        "copper":{"route":{"nets":["A"],"layers":["top"]}},
        "max_trials":2
    });
    let started = call_ok(&client, "routing_placement_start", request.clone()).await;
    assert_eq!(started["total_poses"], 4);
    assert_eq!(started["planned_trials"], 2);
    let poll = |search: Value| {
        let client = &client;
        async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let status =
                        call_ok(client, "routing_placement_status", json!({"search":search})).await;
                    if status["phase"] == "finished" {
                        break status;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap()
        }
    };
    let finished = poll(started["search"].clone()).await;
    assert_eq!(finished["stop_reason"], "trial_limit", "{finished:#}");
    assert_eq!(finished["completed_trials"], 2);
    let result = &finished["comparison"];
    assert_eq!(
        result["trials"][0]["placements"][0]["position_mm"],
        json!([9.0, 10.0])
    );
    assert_eq!(
        result["trials"][1]["placements"][0]["position_mm"],
        json!([10.0, 10.0])
    );
    let candidate = &result["recommended"];
    let preview = call_ok(&client, "routing_preview", json!({"candidate":candidate})).await;
    assert_eq!(preview["validation"]["after"]["unrouted"], 0);
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);

    request["max_time_ms"] = json!(1);
    let started = call_ok(&client, "routing_placement_start", request.clone()).await;
    let finished = poll(started["search"].clone()).await;
    assert_eq!(finished["stop_reason"], "time_limit", "{finished:#}");
    assert_eq!(finished["completed_trials"], 0);

    request["targets"][0]["region"]["max"] = json!({"x":15,"y":16});
    request["max_trials"] = json!(49);
    request["max_time_ms"] = json!(10_000);
    let started = call_ok(&client, "routing_placement_start", request).await;
    let search = started["search"].clone();
    let acknowledgement = call_ok(
        &client,
        "routing_placement_status",
        json!({"search":search,"cancel":true}),
    )
    .await;
    assert_eq!(acknowledgement["cancel_requested"], true);
    let stopped = poll(search).await;
    assert_eq!(stopped["stop_reason"], "cancelled");
    assert!(stopped["completed_trials"].as_u64().unwrap() < 49);

    let applied = call_ok(&client, "routing_apply", json!({"candidate":candidate})).await;
    assert_eq!(applied["validation"]["after"]["unrouted"], 0);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    let guided = call_ok(
        &client,
        "routing_placement_start",
        json!({
            "targets":[{"component":"R2",
                "region":{"min":{"x":5.2,"y":10},"max":{"x":5.95,"y":10.2}},
                "pitch_mm":1,"rotations":[270]
            }],
            "copper":{}, "avoid_blockers":true, "max_trials":2
        }),
    )
    .await;
    assert_eq!(guided["total_poses"], 1);
    assert_eq!(guided["planned_trials"], 2);
    let stopped = poll(guided["search"].clone()).await;
    let trials = stopped["comparison"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 2, "{stopped:#}");
    assert_eq!(trials[0]["status"], "rejected");
    assert_eq!(
        trials[0]["clearance_conflicts"][0]["layers"],
        json!(["top_cu"])
    );
    assert_eq!(trials[1]["suggested_by"], json!([0, 0]));
    assert_eq!(
        trials[1]["placements"][0]["position_mm"],
        json!([5.7, 10.0])
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    let automatic = call_ok(
        &client,
        "routing_placement_start",
        json!({
            "targets":[{"component":"R2","max_shift_mm":0.4}],
            "copper":{"route":{"nets":["A"]}},"max_trials":5
        }),
    )
    .await;
    assert_eq!(automatic["planned_trials"], 5);
    let status = poll(automatic["search"].clone()).await;
    // Rerouting succeeds in place. There must be no speculative moves.
    assert_eq!(status["completed_trials"], 1, "{status}");
    assert_eq!(
        status["comparison"]["trials"][0]["movement"]["total_shift_mm"],
        0.
    );
    assert_eq!(
        status["comparison"]["trials"][0]["movement"]["stationary_unrouted"],
        0
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_manufacturing_profile_preview_apply_and_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let project = call_ok(
        &client,
        "project_create",
        json!({"name":"Manufacturing profile"}),
    )
    .await;
    let polygon = call_ok(
        &client,
        "board_polygon_add",
        json!({"layer":"top_legend","line_width":0.12,"vertices":[
            {"x":8,"y":8},{"x":9,"y":8},{"x":9,"y":9},{"x":8,"y":9}
        ]}),
    )
    .await;
    let drc = call_ok(&client, "drc_run", json!({})).await;
    let width = drc["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|warning| warning["kind"] == "MinimumWidthViolation")
        .unwrap();
    assert_eq!(
        width["objects"],
        json!([{"kind":"polygon","uuid":polygon["uuid"]}])
    );
    call_ok(&client, "project_save", json!({})).await;
    let before = call_ok(&client, "design_rules_get", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let patch = json!({
        "min_silkscreen_width":0.12, "min_pth_slot_width":0.6,
        "allowed_pth_slots":"single_segment_straight","allowed_npth_slots":"any",
        "allowed_pcb_thicknesses":[1.6,1.2,1.6],
        "allowed_solder_resist":["green","none"],"allowed_silkscreen":["white"],
        "min_board_size":{"width":10,"height":10},
        "via_annular_ring":{"ratio_ppm":250000,"min_mm":0.13,"max_mm":0.4},
        "default_via_drill":0.31,"pcb_thickness":1.6,
    });
    let preview = call_ok(&client, "design_rules_preview", patch.clone()).await;
    assert_eq!(preview["base_revision"], before["revision"]);
    assert_eq!(preview["board"], before["board"]);
    assert_eq!(
        preview["profile_changes"]["min_pth_slot_width"],
        json!({"before":0.7,"after":0.6})
    );
    assert_eq!(
        preview["profile_changes"]["min_silkscreen_width"],
        json!({"before":0.15,"after":0.12})
    );
    assert_eq!(
        preview["profile"]["allowed_pcb_thicknesses"],
        json!([1.2, 1.6])
    );
    assert_eq!(preview["drc"]["complete"], true);
    assert_eq!(
        preview["drc"]["resolved_by_kind"]["MinimumWidthViolation"], 1,
        "{preview:#}"
    );
    assert_eq!(preview["drc"]["introduced_by_kind"], json!({}));
    assert_eq!(
        call_ok(&client, "design_rules_get", json!({})).await,
        before
    );
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(
        call_ok(&client, "project_summary", json!({})).await["unsaved_changes"],
        false
    );

    let mut invalid = patch.clone();
    invalid["via_annular_ring"]["max_mm"] = json!(0.1);
    let invalid = call(&client, "design_rules_set", invalid).await;
    assert_eq!(
        invalid.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    assert_eq!(
        call_ok(&client, "design_rules_get", json!({})).await,
        before
    );
    let mut stale = patch.clone();
    stale["expected_revision"] = json!(0);
    let stale = call(&client, "design_rules_set", stale).await;
    assert_eq!(
        stale.structured_content.unwrap()["error"]["kind"],
        "stale_revision"
    );

    let mut apply = patch;
    apply["board"] = preview["board"].clone();
    apply["expected_revision"] = preview["base_revision"].clone();
    let applied = call_ok(&client, "design_rules_set", apply).await;
    assert_eq!(applied["profile"], preview["profile"]);
    assert_eq!(applied["default_via_drill"], 0.31);
    assert_eq!(applied["change_count"], 1);
    let checked = call_ok(&client, "drc_run", json!({})).await;
    assert_eq!(checked["warnings"], preview["drc"]["after"]["warnings"]);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "design_rules_get", json!({})).await["profile"],
        before["profile"]
    );
    call_ok(&client, "redo", json!({})).await;
    let mut copy = applied["profile"].clone();
    copy["board"] = preview["board"].clone();
    assert_eq!(
        call_ok(&client, "design_rules_set", copy).await["change_count"],
        0
    );
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let reopened = call_ok(&client, "design_rules_get", json!({})).await;
    assert_eq!(reopened["profile"], applied["profile"]);
    let mut preset = json!({"profile":"jlcpcb_2layer_standard","min_copper_clearance":0.16});
    let preview = call_ok(&client, "design_rules_preview", preset.clone()).await;
    assert_eq!(preview["profile"]["min_pth_slot_width"], 0.5);
    assert_eq!(preview["profile"]["min_npth_slot_width"], 1.0);
    assert_eq!(preview["profile"]["min_copper_width"], 0.1);
    assert_eq!(preview["profile"]["min_copper_clearance"], 0.16);
    assert_eq!(preview["profile"]["default_via_drill"], 0.31);
    assert_eq!(preview["applied_profile"]["plated_slots"], 0);
    assert_eq!(preview["applied_profile"]["slot_review"], json!([]));
    let bad = call(
        &client,
        "design_rules_preview",
        json!({"profile":"jlcpcb_2layer_standard","inner_layers":2}),
    )
    .await;
    assert_eq!(
        bad.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    assert_eq!(
        call_ok(&client, "design_rules_get", json!({})).await,
        reopened
    );
    preset["expected_revision"] = preview["base_revision"].clone();
    let applied = call_ok(&client, "design_rules_set", preset).await;
    assert_eq!(applied["profile"], preview["profile"]);
    assert_eq!(applied["applied_profile"], preview["applied_profile"]);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_declarative_board_placement_reviews_and_replays_one_patch() {
    let temp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(temp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Board layout"})).await;
    let part = call_ok(
        &client,
        "component_add",
        json!({"part":"R-0805","designator":"R3"}),
    )
    .await;
    let component = call_ok(&client, "component_get", json!({"component":"R3"})).await;
    let library_component = component["library_component"]["uuid"].clone();
    let device = component["selected_device"].clone();
    assert!(
        library_component.is_string() && device.is_string(),
        "{part:#}\n{component:#}"
    );
    call_ok(&client, "component_remove", json!({"component":"R3"})).await;

    let before = call_ok(&client, "board_get", json!({})).await;
    let history = call_ok(&client, "history", json!({})).await;
    let document = json!({
        "version":1, "schematic":"Main", "add_nets":["LINK"],
        "add_components":{
            "anchor":{"designator":"R1","library_component":library_component,"device":device,
                "value":"1k","connections":{"1":"LINK"}},
            "follower":{"designator":"R2","library_component":library_component,"device":device,
                "value":"1k","connections":{"1":"LINK"}}
        },
        "board_layout":{
            "image_side":"bottom",
            "regions":{"connector":{"min":{"x":10,"y":12},"max":{"x":10,"y":12}}},
            "placements":{
                "anchor":{"position":{"x":10,"y":12},"locked":true,"rotation":90,"region":"connector"},
                "follower":{"relative_to":{"component":"anchor","pad":"1","offset":{"x":8,"y":2}},
                    "side":"bottom"}
            },
            "requirements":[{"id":"fixed-connector","source":"Enclosure drawing","severity":"hard",
                "check":{"kind":"device_region","component":"anchor",
                    "min":{"x":10,"y":12},"max":{"x":10,"y":12}}}]
        }
    });
    let planned_reply = call(&client, "design_preview", document.clone()).await;
    assert_ne!(planned_reply.is_error, Some(true), "{planned_reply:?}");
    let images = planned_reply
        .content
        .iter()
        .filter_map(|content| content.as_image())
        .collect::<Vec<_>>();
    assert_eq!(images.len(), 2);
    let preview_board_png = images[1].data.clone();
    if let Ok(directory) = std::env::var("FOILFERN_BOARD_PREVIEW_DIR") {
        use base64::Engine;
        std::fs::create_dir_all(&directory).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&preview_board_png)
            .unwrap();
        std::fs::write(
            Path::new(&directory).join("board-placement-bottom.png"),
            bytes,
        )
        .unwrap();
    }
    let planned = planned_reply.structured_content.unwrap()["result"].clone();
    let review = &planned["board_layout"];
    assert_eq!(review["image"]["index"], 1);
    assert_eq!(review["image"]["side"], "bottom");
    assert_eq!(review["applicable"], true, "{planned:#}");
    assert_eq!(review["regions"][0]["met"], true);
    assert_eq!(review["validation"]["after"]["unrouted"], 1, "{review:#}");
    assert_eq!(
        review["validation"]["board_requirements_after"][0]["status"],
        "pass"
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":planned["preview"]}),
    )
    .await;
    let after = call_ok(&client, "board_get", json!({})).await;
    let devices = after["devices"].as_array().unwrap();
    let anchor = devices.iter().find(|d| d["designator"] == "R1").unwrap();
    let follower = devices.iter().find(|d| d["designator"] == "R2").unwrap();
    let pad = anchor["pads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "1")
        .unwrap();
    assert_eq!(
        follower["position"]["x"].as_f64().unwrap(),
        pad["position"]["x"].as_f64().unwrap() + 8.0
    );
    assert!(
        (follower["position"]["y"].as_f64().unwrap()
            - pad["position"]["y"].as_f64().unwrap()
            - 2.0)
            .abs()
            < 1e-9
    );
    assert_eq!(follower["side"], "bottom");
    assert_eq!(anchor["locked"], true);
    for actual in devices {
        let reviewed = review["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|device| device["component"] == actual["component"])
            .unwrap();
        assert_eq!(reviewed["pads"], actual["pads"]);
    }
    // Preview includes derived air wires from its fresh checks; compare the
    // committed image after refreshing that same derived state.
    call_ok(&client, "drc_run", json!({})).await;
    let rendered = call(&client, "render", json!({"target":"board","side":"bottom"})).await;
    if let Ok(directory) = std::env::var("FOILFERN_BOARD_PREVIEW_DIR") {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(
                &rendered
                    .content
                    .iter()
                    .find_map(|content| content.as_image())
                    .unwrap()
                    .data,
            )
            .unwrap();
        std::fs::write(
            Path::new(&directory).join("board-applied-bottom.png"),
            bytes,
        )
        .unwrap();
    }
    assert!(
        rendered
            .content
            .iter()
            .find_map(|content| content.as_image())
            .unwrap()
            .data
            == preview_board_png,
        "Candidate PNG differs from the applied board render."
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    assert_eq!(
        call_ok(&client, "board_requirements_get", json!({})).await["document"]["requirements"],
        json!([])
    );
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, after);

    let locked = call(
        &client,
        "design_preview",
        json!({"version":1,"board_layout":{"placements":{
            "R1":{"position":{"x":11,"y":12},"expected":{"position":{"x":10,"y":12}}}
        }}}),
    )
    .await;
    assert_eq!(
        locked.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    let cycle = call(
        &client,
        "design_preview",
        json!({"version":1,"board_layout":{"placements":{
            "R1":{"relative_to":{"component":"R2","offset":{"x":0,"y":1}}},
            "R2":{"relative_to":{"component":"R1","offset":{"x":0,"y":1}}}
        }}}),
    )
    .await;
    assert_eq!(
        cycle.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    let region_reply = call(
        &client,
        "design_preview",
        json!({"version":1,"compare_images":true,
            "image_region":{"min":{"x":0,"y":0},"max":{"x":30,"y":25}},"board_layout":{
            "placements":{"R2":{"region":"outside"}},
            "regions":{"outside":{"min":{"x":1,"y":1},"max":{"x":2,"y":2}}}
        }}),
    )
    .await;
    assert_eq!(
        region_reply
            .content
            .iter()
            .filter(|content| content.as_image().is_some())
            .count(),
        2
    );
    let region = region_reply.structured_content.unwrap()["result"].clone();
    assert_eq!(region["board_layout"]["image"]["index"], 0);
    assert_eq!(region["board_layout"]["applicable"], false);
    let metadata = &region["board_layout"]["images"];
    assert_eq!(metadata[0]["state"], "after");
    assert_eq!(metadata[1]["state"], "before");
    assert_eq!(metadata[1]["index"], 1);
    assert_eq!(metadata[0]["region"], metadata[1]["region"]);
    assert_eq!(metadata[0]["region"]["max"], json!({"x":30.0,"y":25.0}));
    let rejected = call(
        &client,
        "design_apply",
        json!({"preview":region["preview"]}),
    )
    .await;
    assert_eq!(
        rejected.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, after);

    let blocked = call(
        &client,
        "design_preview",
        json!({
            "version":1,"include_images":false,"board_layout":{
                "placements":{"R2":{"region":"outside"}},
                "regions":{"outside":{"min":{"x":1,"y":1},"max":{"x":2,"y":2}}}
            }
        }),
    )
    .await;
    assert!(
        blocked
            .content
            .iter()
            .all(|block| block.as_image().is_none())
    );
    let compact = &blocked.structured_content.unwrap()["result"];
    assert_eq!(compact["board_layout"]["applicable"], false);
    assert_eq!(
        compact["board_layout"]["blockers"],
        region["board_layout"]["blockers"]
    );
    assert!(compact["board_layout"].get("image").is_none());
    let refused = call(
        &client,
        "design_apply",
        json!({"preview":compact["preview"]}),
    )
    .await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, after);
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let mut unpictured = document.clone();
    unpictured["include_images"] = json!(false);
    let with_images = call_ok(&client, "design_preview", document).await;
    let response = call(&client, "design_preview", unpictured).await;
    assert!(
        response
            .content
            .iter()
            .all(|block| block.as_image().is_none())
    );
    let replay = response.structured_content.unwrap()["result"].clone();
    assert_eq!(replay["diff"], json!([]), "{replay:#}");
    assert!(replay["board_layout"].get("image").is_none());
    assert!(replay["board_layout"].get("images").is_none());
    for key in ["validation", "regions", "devices", "applicable", "blockers"] {
        assert_eq!(
            replay["board_layout"][key],
            with_images["board_layout"][key]
        );
    }
    assert_eq!(replay["layout_metrics"], with_images["layout_metrics"]);
    let history = call_ok(&client, "history", json!({})).await;
    assert_eq!(
        call_ok(
            &client,
            "design_apply",
            json!({"preview":replay["preview"]})
        )
        .await["operation_count"],
        0
    );
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    let via = call_ok(
        &client,
        "via_add",
        json!({"net":"LINK","position":{"x":18,"y":12.4},"drill":0.3,"size":0.7}),
    )
    .await;
    call_ok(
        &client,
        "trace_add",
        json!({
            "from":"R1.1","to":via["uuid"],"layer":"top_cu","width":0.2
        }),
    )
    .await;
    call_ok(
        &client,
        "trace_add",
        json!({
            "from":"R2.1","to":via["uuid"],"layer":"bot_cu","width":0.2
        }),
    )
    .await;
    let routed = call_ok(&client, "board_get", json!({})).await;
    assert_eq!(routed["air_wires"], json!([]), "{routed:#}");
    let current = routed["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["designator"] == "R2")
        .unwrap()["position"]
        .clone();
    let x = current["x"].as_f64().unwrap();
    let crowded = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"board_layout":{"placements":{
            "R2":{"position":{"x":x+0.1,"y":current["y"]},"expected":{"position":current}}
        }}}),
    )
    .await;
    assert_eq!(crowded["board_layout"]["applicable"], false, "{crowded:#}");
    assert_eq!(
        crowded["board_layout"]["validation"]["new_copper_error_count"],
        1
    );
    let position = json!({"x":x-0.1,"y":current["y"]});
    let mut move_doc = json!({"version":1,"compare_images":true,"board_layout":{"placements":{
        "R2":{"position":position}
    }}});
    let conflict = call(&client, "design_preview", move_doc.clone()).await;
    assert_eq!(
        conflict.structured_content.unwrap()["error"]["kind"],
        "conflict"
    );
    move_doc["board_layout"]["placements"]["R2"]["expected"] = json!({"position":current});
    let movement_reply = call(&client, "design_preview", move_doc).await;
    let images: Vec<_> = movement_reply
        .content
        .iter()
        .filter_map(|item| item.as_image())
        .collect();
    assert_eq!(images.len(), 2);
    assert_ne!(images[0].data, images[1].data);
    let movement = movement_reply.structured_content.unwrap()["result"].clone();
    let layout = &movement["board_layout"];
    assert_eq!(layout["applicable"], true, "{layout:#}");
    let changed = layout["changed_traces"].as_array().unwrap();
    assert!(!changed.is_empty());
    assert!(changed.iter().all(|t| t["before"] != t["after"]));
    assert_eq!(call_ok(&client, "board_get", json!({})).await, routed);
    let guarded_trace = changed[0]["uuid"].clone();
    let protect = json!({"version":1,"board_layout":{
        "placements":{"R2":{"position":position,"expected":{"position":current}}},
        "requirements":[{"id":"preserve-branch","source":"Reviewed routing","severity":"hard",
            "check":{"kind":"protected_copper","object":guarded_trace}}]
    }});
    let protected = call_ok(&client, "design_preview", protect).await;
    assert_eq!(
        protected["board_layout"]["applicable"], false,
        "{protected:#}"
    );
    assert!(
        protected["board_layout"]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "board requirement preserve-branch")
    );
    let rejected = call(
        &client,
        "design_apply",
        json!({"preview":protected["preview"]}),
    )
    .await;
    assert_eq!(
        rejected.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, routed);
    let movement = json!({"version":1,"compare_images":true,"board_layout":{"placements":{
        "R2":{"position":position,"expected":{"position":current}}
    }}});
    let stale = call_ok(&client, "design_preview", movement.clone()).await;
    call_ok(
        &client,
        "design_rules_set",
        json!({"min_pth_slot_width":0.65}),
    )
    .await;
    let refused = call(&client, "design_apply", json!({"preview":stale["preview"]})).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "stale_revision"
    );
    let movement = call_ok(&client, "design_preview", movement).await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":movement["preview"]}),
    )
    .await;
    let moved = call_ok(&client, "board_get", json!({})).await;
    assert_eq!(moved["air_wires"], json!([]));
    assert_eq!(
        moved["traces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| &t["uuid"])
            .collect::<Vec<_>>(),
        routed["traces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| &t["uuid"])
            .collect::<Vec<_>>()
    );
    let follower = moved["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["designator"] == "R2")
        .unwrap();
    let removal = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main","remove_components":[follower["component"]],
            "board_layout":{"placements":{},"requirements":[
                {"id":"preserve-branch","source":"Reviewed routing","severity":"hard",
                 "check":{"kind":"protected_copper","object":guarded_trace}}
            ]}
        }),
    )
    .await;
    assert_eq!(removal["board_layout"]["applicable"], false, "{removal:#}");
    assert_eq!(
        removal["board_layout"]["blockers"],
        json!(["board requirement preserve-branch"])
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, moved);

    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, routed);
    let history = call_ok(&client, "history", json!({})).await;
    let mut repair = json!({"version":1,"board_layout":{
        "placements":{"R2":{"position":{"x":x+0.1,"y":current["y"]},"expected":{"position":current}}},
        "repair":{"region":{"min":{"x":7,"y":9},"max":{"x":21,"y":17}},"editable_nets":["LINK"]}
    }});
    let review = call_ok(&client, "design_preview", repair.clone()).await;
    assert_eq!(review["board_layout"]["applicable"], false);
    let proposals = review["board_layout"]["repair"]["proposals"]
        .as_array()
        .unwrap();
    assert!(!proposals.is_empty(), "{review:#}");
    let blocker = crowded["board_layout"]["validation"]["new_errors"][0]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "via")
        .unwrap();
    let proposal = proposals
        .iter()
        .find(|proposal| {
            proposal["branch"]
                .as_array()
                .unwrap()
                .contains(&blocker["uuid"])
        })
        .expect("the actual via blocker has a two-anchor repair");
    assert_eq!(proposals[0], *proposal);
    repair["board_layout"]["repair"]["expected_revision"] = review["base_revision"].clone();
    repair["board_layout"]["repair"]["branches"] = json!([proposal["branch"]]);
    let mut incomplete = repair.clone();
    incomplete["board_layout"]["repair"]["branches"] = json!([[blocker["uuid"]]]);
    let refused = call(&client, "design_preview", incomplete).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    let mut protected = repair.clone();
    protected["board_layout"]["requirements"] = json!([{
        "id":"keep-via","source":"Review","severity":"hard",
        "check":{"kind":"protected_copper","object":blocker["uuid"]}
    }]);
    let refused = call(&client, "design_preview", protected).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "refused"
    );
    let mut stale_repair = repair.clone();
    stale_repair["board_layout"]["repair"]["expected_revision"] = json!(0);
    let refused = call(&client, "design_preview", stale_repair).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "stale_revision"
    );
    let fixed = call_ok(&client, "design_preview", repair.clone()).await;
    assert_eq!(fixed["board_layout"]["applicable"], true, "{fixed:#}");
    let evidence = &fixed["board_layout"]["repair"];
    assert_eq!(evidence["removed"], proposal["branch"]);
    assert!(!evidence["added"].as_array().unwrap().is_empty());
    assert_eq!(call_ok(&client, "history", json!({})).await, history);
    assert_eq!(call_ok(&client, "board_get", json!({})).await, routed);
    call_ok(&client, "design_apply", json!({"preview":fixed["preview"]})).await;
    let repaired = call_ok(&client, "board_get", json!({})).await;
    assert_eq!(repaired["air_wires"], json!([]));
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, routed);
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, repaired);
    let repeated = call_ok(&client, "design_preview", repair).await;
    assert_eq!(repeated["diff"], json!([]));
    assert_eq!(
        repeated["board_layout"]["repair"]["status"],
        "placement_unchanged"
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_step_reports_mixed_assembly_and_unverified_alignment() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(
        &client,
        "project_create",
        json!({"name":"Mixed assembly", "directory":tmp.path().join("native")}),
    )
    .await;
    for (part, designator, x) in [("R-0805", "R1", 10), ("C-0805", "C1", 20)] {
        call_ok(
            &client,
            "component_add",
            json!({"part":part,"designator":designator}),
        )
        .await;
        call_ok(
            &client,
            "device_place",
            json!({"component":designator,"position":{"x":x,"y":10}}),
        )
        .await;
    }
    call_ok(
        &client,
        "jobs_configure",
        json!({"preset":"step", "name":"Mechanical", "board":"0", "output_path":"assembly.step"}),
    )
    .await;
    let args = json!({"jobs":["Mechanical"],"output_dir":tmp.path().join("output")});
    let exported = call(&client, "jobs_run", args.clone()).await;
    assert_ne!(exported.is_error, Some(true), "{exported:?}");
    let envelope = exported.structured_content.unwrap();
    assert_eq!(envelope["outcome"], "partial");
    let report = &envelope["result"]["step_exports"][0];
    assert_eq!(report["scope"], "assembly");
    assert_eq!(report["mechanical_validation"], "not_performed");
    let coverage = &report["coverage"];
    assert_eq!(coverage["represented_count"], 1);
    assert_eq!(coverage["missing_model_count"], 1);
    assert_eq!(coverage["model_coverage_complete"], false);
    assert_eq!(coverage["alignment"], "unverified");
    assert_eq!(coverage["components"][0]["designator"], "C1");
    assert_eq!(coverage["components"][0]["representation"], "missing_model");
    assert_eq!(coverage["components"][1]["designator"], "R1");
    assert_eq!(coverage["components"][1]["alignment"], "unverified");
    let model = foilfern_step::StepModel::from_step(
        &std::fs::read(report["file"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(
        model.solid_count() > 1,
        "PCB and resistor must both be present"
    );
    assert!(
        envelope["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("C1"))
    );
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    let replay = call(&client, "jobs_run", args)
        .await
        .structured_content
        .unwrap();
    assert_eq!(replay["outcome"], "partial");
    assert_eq!(replay["result"]["step_exports"][0]["coverage"], *coverage);
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_initial_legend_clears_new_capacitors_and_preserves_manual_work() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    for side in ["top", "bottom"] {
        for rotation in [0, 90, 180, 270] {
            let project = call_ok(&client, "project_create", json!({"name":format!("Initial {side} {rotation}"),"directory":tmp.path().join(format!("{side}-{rotation}"))})).await;
            call_ok(
                &client,
                "component_add",
                json!({"part":"C-0805","designator":"C1"}),
            )
            .await;
            if side == "top" && rotation == 0 {
                call_ok(
                    &client,
                    "component_add",
                    json!({"part":"R-0805","designator":"R1"}),
                )
                .await;
                call_ok(
                    &client,
                    "device_place",
                    json!({"component":"R1","position":{"x":5,"y":5}}),
                )
                .await;
                let labels = call_ok(&client, "board_legend_list", json!({})).await;
                let target = labels["texts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|text| text["rendered_text"] == "R1")
                    .unwrap()["target"]
                    .clone();
                call_ok(
                    &client,
                    "board_text_move",
                    json!({"target":target,"position":{"x":7,"y":8}}),
                )
                .await;
                call_ok(&client, "board_polygon_add", json!({"layer":"top_cu","filled":true,"vertices":[{"x":35,"y":25},{"x":36,"y":25},{"x":36,"y":26},{"x":35,"y":26}]})).await;
            }
            let schematic = call_ok(&client, "schematic_get", json!({})).await;
            let before = call_ok(&client, "board_get", json!({})).await;
            let placed = call_ok(&client, "device_place", json!({"component":"C1","position":{"x":20,"y":20},"side":side,"rotation":rotation})).await;
            let report = &placed["initial_legend"]["texts"][0];
            assert_eq!(report["status"], "moved", "{placed:#}");
            assert_eq!(report["verified_clear"], true);
            assert_eq!(report["checks_before"]["mask_overlap"], true);
            assert_eq!(report["checks_after"]["mask_overlap"], false);
            assert_eq!(report["edit"]["rendered_text"], "C1");
            assert_eq!(
                report["edit"]["before"]["rotation"],
                report["edit"]["after"]["rotation"]
            );
            assert!(report["attempts"].as_u64().unwrap() <= 32);
            let after = call_ok(&client, "board_get", json!({})).await;
            assert_eq!(
                call_ok(&client, "schematic_get", json!({})).await,
                schematic
            );
            assert_eq!(after["polygons"], before["polygons"]);
            if side == "top" && rotation == 0 {
                let old = before["devices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|d| d["designator"] == "R1")
                    .unwrap();
                let new = after["devices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|d| d["designator"] == "R1")
                    .unwrap();
                assert_eq!(old, new);
            }
            let drc = call_ok(&client, "drc_run", json!({})).await;
            assert_eq!(drc["warnings"], 0, "{drc:#}");
            call_ok(&client, "undo", json!({})).await;
            assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
            call_ok(&client, "redo", json!({})).await;
            assert_eq!(call_ok(&client, "board_get", json!({})).await, after);
            // A later device_place call must preserve manually chosen text offsets.
            let target = report["edit"]["target"].clone();
            call_ok(
                &client,
                "board_text_move",
                json!({"target":target,"position":{"x":25,"y":25}}),
            )
            .await;
            let manual = call_ok(&client, "board_legend_list", json!({})).await;
            let repeated = call_ok(&client, "device_place", json!({"component":"C1"})).await;
            assert!(repeated.get("initial_legend").is_none());
            assert_eq!(
                call_ok(&client, "board_legend_list", json!({})).await,
                manual
            );
            call_ok(&client, "project_save", json!({})).await;
            call_ok(&client, "project_close", json!({})).await;
            call_ok(&client, "project_open", json!({"path":project["path"]})).await;
            assert_eq!(
                call_ok(&client, "board_legend_list", json!({})).await,
                manual
            );
            call_ok(&client, "project_close", json!({})).await;
        }
    }
    // A continuous mask opening leaves no admissible pose. Keep the default
    // and its actual DRC warning, rather than relaxing/suppressing the rule.
    call_ok(
        &client,
        "project_create",
        json!({"name":"No clear legend","directory":tmp.path().join("no-fit")}),
    )
    .await;
    call_ok(&client, "board_polygon_add", json!({"layer":"top_stop_mask","filled":true,"vertices":[{"x":0,"y":0},{"x":100,"y":0},{"x":100,"y":100},{"x":0,"y":100}]})).await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"C-0805","designator":"C1"}),
    )
    .await;
    let blocked = call(
        &client,
        "device_place",
        json!({"component":"C1","position":{"x":20,"y":20}}),
    )
    .await;
    let envelope = blocked.structured_content.unwrap();
    assert_eq!(envelope["outcome"], "partial", "{envelope:#}");
    let report = &envelope["result"]["initial_legend"]["texts"][0];
    assert_eq!(report["status"], "no_fit");
    assert_eq!(report["attempts"], 32);
    assert_eq!(report["edit"]["changed"], false);
    assert_eq!(report["verified_clear"], false);
    let drc = call_ok(&client, "drc_run", json!({})).await;
    assert!(
        drc["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["kind"] == "SilkscreenClearanceViolation")
    );
    call_ok(&client, "project_save", json!({})).await;
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_initial_legend_is_shared_by_declarative_and_single_device_placement() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Declarative initial legend","directory":tmp.path().join("native")}),
    )
    .await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"C-0805","designator":"C1"}),
    )
    .await;
    let before = call_ok(&client, "board_get", json!({})).await;
    let schematic = call_ok(&client, "schematic_get", json!({})).await;
    let document = json!({"version":1,"compare_images":true,"board_layout":{"placements":{"C1":{"position":{"x":20,"y":20},"locked":true}}}});
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    let report = &preview["board_layout"]["initial_legend"]["texts"][0];
    assert_eq!(report["status"], "moved", "{preview:#}");
    assert_eq!(report["verified_clear"], true);
    assert!(
        preview["diff"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diff| diff["field"] == "board_legend"
                && diff["edit"]["changed"] == true
                && diff["edit"]["before"]["bbox"].is_object())
    );
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    assert_eq!(
        call_ok(&client, "schematic_get", json!({})).await,
        schematic
    );
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let after = call_ok(&client, "board_get", json!({})).await;
    assert_eq!(call_ok(&client, "drc_run", json!({})).await["warnings"], 0);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, before);
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(call_ok(&client, "board_get", json!({})).await, after);
    let replay = call_ok(&client, "design_preview", document).await;
    assert_eq!(replay["diff"], json!([]));
    assert_eq!(replay["board_layout"]["initial_legend"]["texts"], json!([]));
    let labels = call_ok(&client, "board_legend_list", json!({})).await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"C-0805","designator":"C2"}),
    )
    .await;
    let placed = call_ok(
        &client,
        "device_place",
        json!({"component":"C2","position":{"x":10,"y":20}}),
    )
    .await;
    assert_eq!(
        placed["initial_legend"]["has_unresolved"], false,
        "{placed:#}"
    );
    assert_eq!(
        placed["initial_legend"]["texts"].as_array().unwrap().len(),
        1
    );
    let now = call_ok(&client, "board_legend_list", json!({})).await;
    let old_label = &labels["texts"][0];
    assert!(now["texts"].as_array().unwrap().contains(old_label));
    // Explicit targets on newly placed devices own their annotations.
    call_ok(
        &client,
        "component_add",
        json!({"part":"C-0805","designator":"C3"}),
    )
    .await;
    let explicit = call_ok(&client, "design_preview", json!({"version":1,"board_layout":{
        "placements":{"C3":{"position":{"x":35,"y":10}}},
        "legend_placements":[{"target":{"board":report["edit"]["target"]["board"],"component":"C3","uuid":report["edit"]["target"]["uuid"]},"candidates":[{"position":{"x":40,"y":15}}]}]
    }})).await;
    assert_eq!(
        explicit["board_layout"]["initial_legend"]["texts"],
        json!([])
    );
    assert_eq!(
        explicit["board_layout"]["legend_placements"][0]["applicable"], true,
        "{explicit:#}"
    );
    assert_eq!(
        explicit["board_layout"]["legend_placements"][0]["edit"]["before"]["position"],
        json!({"x":33.4125,"y":10.3175})
    );
    call_ok(&client, "project_save", json!({})).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_joint_legend_uses_all_final_poses_atomically() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(&client, "project_create", json!({"name":"Joint labels"})).await;
    let mut placements = json!({});
    let mut labels = json!({});
    for i in 0..17 {
        let name = format!("C{}", i + 1);
        let x = f64::from(10 + (i % 6) * 13);
        let y = f64::from(10 + (i / 6) * 13);
        call_ok(
            &client,
            "component_add",
            json!({"part":"C-0805","designator":name, "value":"1u"}),
        )
        .await;
        placements[&name] = json!({"position":{"x":x,"y":y}});
        labels[&name] = json!({"position":{"x":x,"y":y+4.0}});
    }
    let initial = call_ok(&client,"design_preview",json!({"version":1,"board_layout":{
        "placements":placements,"pack_legend":{"height_mm":0.8,"stroke_width_mm":0.15,"labels":labels}
    }})).await;
    assert_eq!(initial["board_layout"]["applicable"], true);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":initial["preview"]}),
    )
    .await;
    let before = call_ok(&client, "board_legend_list", json!({})).await;
    // Occupied destinations form a cycle. Every intermediate placement has a
    // collision; all 17 labels are clear after the entire set moves.
    let moves: Vec<_> = (0..17)
        .map(|i| {
            let name = format!("C{}", i + 1);
            let target = before["texts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["component"] == name && t["rendered_text"] == name)
                .unwrap();
            let other = format!("C{}", (i + 1) % 17 + 1);
            json!({"target":target["target"],"candidates":[labels[&other]]})
        })
        .collect();
    let doc = json!({"version":1,"board_layout":{"legend_mode":"joint","legend_placements":moves}});
    let mut invalid = doc.clone();
    invalid["board_layout"]["legend_mode"] = json!("search");
    let refused = call(&client, "design_preview", invalid).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    let mut invalid = doc.clone();
    invalid["board_layout"]["legend_placements"][0]["candidates"]
        .as_array_mut()
        .unwrap()
        .push(json!({"position":{"x":10,"y":20}}));
    let refused = call(&client, "design_preview", invalid).await;
    assert_eq!(
        refused.structured_content.unwrap()["error"]["kind"],
        "invalid_argument"
    );
    let mut blocked = doc.clone();
    blocked["board_layout"]["legend_placements"][1]["candidates"] = moves[0]["candidates"].clone();
    let blocked = call(&client, "design_preview", blocked)
        .await
        .structured_content
        .unwrap();
    let proposal = &blocked["result"]["board_layout"];
    assert_eq!(proposal["applicable"], false);
    for row in &proposal["legend_placements"].as_array().unwrap()[..2] {
        assert_eq!(row["applicable"], false);
        assert_eq!(row["attempts"][0]["checks"]["text_overlap"], true);
        assert_eq!(row["final_checks"]["text_overlap"], true);
    }
    let refused = call(
        &client,
        "design_apply",
        json!({"preview":blocked["result"]["preview"]}),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(
        call_ok(&client, "board_legend_list", json!({})).await,
        before
    );
    let ok = call_ok(&client, "design_preview", doc.clone()).await;
    assert_eq!(ok["board_layout"]["applicable"], true);
    assert_eq!(ok["diff"].as_array().unwrap().len(), 17);
    for row in ok["board_layout"]["legend_placements"].as_array().unwrap() {
        assert_eq!(row["applicable"], true);
        assert_eq!(row["attempts"][0]["clear"], true);
        assert_eq!(row["final_checks"], row["attempts"][0]["checks"]);
    }
    call_ok(&client, "design_apply", json!({"preview":ok["preview"]})).await;
    let after = call_ok(&client, "board_legend_list", json!({})).await;
    for item in moves {
        let t = after["texts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["target"] == item["target"])
            .unwrap();
        assert_eq!(t["position"], item["candidates"][0]["position"]);
    }
    let replay = call_ok(&client, "design_preview", doc).await;
    assert_eq!(replay["diff"], json!([]));
    assert_eq!(replay["board_layout"]["applicable"], true);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_compact_legend_checks_fixed_labels_and_preserves_existing_work() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Packed names"})).await;
    for name in ["C1", "C2", "C3", "C4"] {
        call_ok(
            &client,
            "component_add",
            json!({"part":"C-0805","designator":name, "value":"1u"}),
        )
        .await;
    }
    call_ok(
        &client,
        "device_place",
        json!({"component":"C4","position":{"x":35,"y":12}}),
    )
    .await;
    let old = call_ok(&client, "board_legend_list", json!({})).await;
    let doc = json!({"version":1,"board_layout":{
        "placements":{
            "C1":{"position":{"x":12,"y":12},"locked":true},
            "C2":{"position":{"x":17,"y":12}},
            "C3":{"position":{"x":12,"y":12},"side":"bottom"},
            "C4":{"position":{"x":35,"y":12}}
        },
        "pack_legend":{"height_mm":0.8, "stroke_width_mm":0.15,
            "labels":{"C1":{"text":"IN {{VALUE}}","position":{"x":12,"y":16}}}}
    }});
    for (field, value) in [
        ("stroke_width_mm", json!(0.01)),
        ("height_mm", json!(0.1)),
        ("labels", json!({"typo":{"text":"OUT"}})),
        ("labels", json!({"C1":{"rotation":20}})),
        ("labels", json!({"C1":{"text":" "}})),
    ] {
        let mut bad = doc.clone();
        bad["board_layout"]["pack_legend"][field] = value;
        let error = call(&client, "design_preview", bad)
            .await
            .structured_content
            .unwrap();
        assert_eq!(error["error"]["kind"], "invalid_argument", "{error:#}");
    }
    let mut blocked = doc.clone();
    blocked["board_layout"]["pack_legend"]["labels"]["C1"]["position"] = json!({"x":12,"y":12});
    let refusal = call(&client, "design_preview", blocked)
        .await
        .structured_content
        .unwrap();
    let candidate = &refusal["result"]["board_layout"];
    assert_eq!(candidate["applicable"], false, "{candidate:#}");
    let legend = &candidate["initial_legend"];
    assert_eq!(legend["has_unresolved"], true);
    assert_eq!(legend["has_unverified"], true);
    let row = legend["texts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["edit"]["component"] == "C1")
        .unwrap();
    assert_eq!(row["status"], "no_fit");
    assert_eq!(row["verified_clear"], false);
    assert_eq!(row["edit"]["changed"], false);
    assert_eq!(row["attempts"], 0);
    let failure = &row["packing_failure"];
    assert_eq!(failure["fixed"], true);
    assert_eq!(failure["proposed"]["position"], json!({"x":12.0,"y":12.0}));
    assert_eq!(failure["proposed"]["rendered_text"], "IN 1u");
    assert_eq!(failure["exact_checks"], Value::Null);
    assert!(
        failure["box_conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["kind"] == "device_body"
                && b["component"] == "C1"
                && b["component_uuid"] == failure["proposed"]["component_uuid"])
    );
    let rejected = call(
        &client,
        "design_apply",
        json!({"preview":refusal["result"]["preview"]}),
    )
    .await;
    assert_eq!(rejected.is_error, Some(true));
    // Both anchors are individually legal. The first fixed label owns the
    // shared position and the report must identify it even on a clear board.
    let mut collision = doc.clone();
    collision["board_layout"]["pack_legend"]["labels"]["C2"] = json!({"position":{"x":12,"y":16}});
    let refusal = call(&client, "design_preview", collision)
        .await
        .structured_content
        .unwrap();
    let reports = refusal["result"]["board_layout"]["initial_legend"]["texts"]
        .as_array()
        .unwrap();
    let row = reports
        .iter()
        .find(|r| r["edit"]["component"] == "C2")
        .unwrap();
    assert_eq!(row["status"], "no_fit");
    assert_eq!(row["verified_clear"], false);
    let conflict = &row["packing_failure"]["box_conflicts"][0];
    assert_eq!(conflict["kind"], "packed_label");
    assert_eq!(conflict["component"], "C1");
    let mut outside = doc.clone();
    outside["board_layout"]["pack_legend"]["labels"]["C1"] =
        json!({"position":{"x":-12,"y":16},"rotation":90});
    let refusal = call(&client, "design_preview", outside)
        .await
        .structured_content
        .unwrap();
    let row = refusal["result"]["board_layout"]["initial_legend"]["texts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["edit"]["component"] == "C1")
        .unwrap();
    let failure = &row["packing_failure"];
    assert_eq!(failure["proposed"]["rotation"], 90.0);
    assert_eq!(failure["proposed"]["position"], json!({"x":-12.0,"y":16.0}));
    assert_eq!(failure["box_conflicts"], json!([{"kind":"board_edge"}]));
    let preview = call_ok(&client, "design_preview", doc.clone()).await;
    let reports = preview["board_layout"]["initial_legend"]["texts"]
        .as_array()
        .unwrap();
    assert_eq!(reports.len(), 3);
    assert!(reports.iter().all(|r| r["verified_clear"] == true));
    assert!(reports.iter().all(|r| r.get("packing_failure").is_none()));
    let fixed = &reports
        .iter()
        .find(|r| r["edit"]["component"] == "C1")
        .unwrap()["edit"];
    assert_eq!(fixed["rendered_text"], "IN 1u");
    assert_eq!(fixed["after"]["height"], 0.8);
    assert_eq!(fixed["after"]["stroke_width"], 0.15);
    assert_eq!(fixed["after"]["position"], json!({"x":12.0,"y":16.0}));
    assert_eq!(call_ok(&client, "board_legend_list", json!({})).await, old);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let labels = call_ok(&client, "board_legend_list", json!({})).await;
    assert!(
        labels["texts"]
            .as_array()
            .unwrap()
            .contains(&old["texts"][0])
    );
    assert!(
        labels["texts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["component"] == "C3" && v["mirrored"] == true)
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "board_legend_list", json!({})).await, old);
    call_ok(&client, "redo", json!({})).await;
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    assert_eq!(
        call_ok(&client, "board_legend_list", json!({})).await,
        labels
    );
    let replay = call_ok(&client, "design_preview", doc).await;
    assert_eq!(replay["diff"], json!([]));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_render_distinguishes_layer_overlay_from_bottom_view() {
    let tmp = tempfile::tempdir().unwrap();
    let lpp = crate::common::copy_test_project("Project With Two Boards", tmp.path());
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--project").arg(lpp);
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let mut images = Vec::new();
    for side in ["top", "bottom", "both"] {
        let response = call(
            &client,
            "render",
            json!({"target":"board","side":side,"width":640,"height":480}),
        )
        .await;
        let envelope = response.structured_content.as_ref().unwrap();
        assert_eq!(envelope["outcome"], "complete");
        let metadata = &envelope["result"]["images"][0];
        assert_eq!(metadata["index"], 0);
        assert_eq!(metadata["target"], "board");
        assert_eq!(metadata["side"], side);
        assert_eq!(metadata["mirrored"], side == "bottom");
        let [a, b, c, d, _, _]: [f64; 6] =
            serde_json::from_value(metadata["mm_to_px"].clone()).unwrap();
        assert_eq!((b, c), (0., 0.));
        assert_eq!(a < 0., side == "bottom");
        assert!(d < 0. && a.abs() == d.abs());
        assert_eq!(
            metadata["view_from"],
            if side == "bottom" { "bottom" } else { "top" }
        );
        let text = response.content[0].as_text().unwrap();
        if side == "both" {
            assert_eq!(metadata["view"], "layer_overlay");
            assert!(text.text.contains("overlay"));
            assert!(!text.text.contains("top side"));
        }
        let pngs = response
            .content
            .iter()
            .filter_map(|c| c.as_image())
            .collect::<Vec<_>>();
        assert_eq!(pngs.len(), 1);
        images.push(pngs[0].data.clone());

        let region = json!({"min":{"x":5.0,"y":-2.0},"max":{"x":25.0,"y":8.0}});
        let crop = call(
            &client,
            "render",
            json!({
                "side": side, "image_region":region, "width":640, "height":480
            }),
        )
        .await;
        let cropped = &crop.structured_content.as_ref().unwrap()["result"];
        assert_eq!(cropped["image_region"], region);
        assert_eq!(cropped["images"][0]["side"], side);
        assert_eq!(cropped["images"][0]["target"], "board");
        // The same native rectangle maps to a centered 640 x 320 px viewport.
        assert_eq!(
            cropped["images"][0]["mm_to_px"],
            if side == "bottom" {
                json!([-32.0, 0.0, 0.0, -32.0, 800.0, 336.0])
            } else {
                json!([32.0, 0.0, 0.0, -32.0, -160.0, 336.0])
            }
        );
        let clipped_png = crop.content.iter().find_map(|c| c.as_image()).unwrap();
        assert_ne!(clipped_png.data, pngs[0].data);
    }
    assert_eq!(
        images[0], images[2],
        "Both preserves the configured layer overlay"
    );
    assert_ne!(
        images[0], images[1],
        "Bottom has its own mirrored coordinate frame"
    );
    let isolated = call_ok(
        &client,
        "render",
        json!({
            "copper_layer":"bottom", "width":320,"height":240
        }),
    )
    .await;
    let metadata = &isolated["images"][0];
    assert_eq!(metadata["target"], "board");
    assert_eq!(metadata["layer_selection"], "single_copper_layer");
    assert_eq!(metadata["copper_layer"], "bot_cu");
    assert_eq!(metadata["mirrored"], false);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_output_plans_match_numbered_files_and_do_not_write() {
    let tmp = tempfile::tempdir().unwrap();
    let lpp = crate::common::copy_test_project("Project With Two Boards", tmp.path());
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--project").arg(&lpp);
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let image = call_ok(&client,"jobs_configure",json!({"preset":"board_rendering_png","name":"Reviewed image","output_path":"board.png","board":"0"})).await;
    let plan = &image["job"]["output_plan"];
    assert_eq!(plan["complete"], true);
    assert_eq!(plan["output_count"], 2);
    assert!(
        plan["files"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("/board1.png")
    );
    assert!(
        plan["files"][1]["path"]
            .as_str()
            .unwrap()
            .ends_with("/board2.png")
    );
    assert_eq!(plan["files"][0]["pages"][0]["view_from"], "top");
    assert_eq!(plan["files"][1]["pages"][0]["view_from"], "bottom");
    assert_eq!(plan["files"][1]["pages"][0]["mirrored"], true);
    call_ok(&client,"jobs_configure",json!({"preset":"step","name":"Reviewed mechanical","output_path":"model_{{BOARD}}_{{VARIANT}}.step","board":"0"})).await;
    let pdf = call_ok(&client,"jobs_configure",json!({"preset":"board_assembly_pdf","name":"Reviewed PDF","output_path":"assembly.pdf","board":"0"})).await;
    let html = call_ok(&client,"jobs_configure",json!({"preset":"interactive_bom","name":"Reviewed BOM","output_path":"parts_{{BOARD}}_{{VARIANT}}.html","board":"1"})).await;
    let parts = &html["job"]["output_plan"]["files"];
    assert!(!parts.as_array().unwrap().is_empty());
    assert_ne!(
        parts[0]["board"],
        pdf["job"]["output_plan"]["files"][0]["pages"][0]["board"]
    );
    assert_eq!(pdf["job"]["output_plan"]["output_count"], 1);
    assert_eq!(
        pdf["job"]["output_plan"]["files"][0]["pages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let directory = tmp.path().join("reviewed-output");
    assert!(!directory.exists());
    let before = call(&client, "project_summary", json!({}))
        .await
        .structured_content
        .unwrap();
    let history = call_ok(&client, "history", json!({})).await;
    let board = call_ok(&client, "board_get", json!({})).await;
    let jobs = json!([
        "Reviewed image",
        "Reviewed mechanical",
        "Reviewed PDF",
        "Reviewed BOM"
    ]);
    let dry = call_ok(
        &client,
        "jobs_run",
        json!({"jobs":jobs,"output_dir":directory,"dry_run":true}),
    )
    .await;
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["output_plan"]["complete"], true);
    assert_eq!(dry["output_plan"]["writes"], false);
    assert_eq!(
        dry["output_plan"]["output_count"],
        4 + parts.as_array().unwrap().len()
    );
    assert_eq!(dry["output_plan"]["conflicts"], json!([]));
    assert!(
        !directory.exists(),
        "Review must not create an output directory/index"
    );
    let after = call(&client, "project_summary", json!({}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(before["revision"], after["revision"]);
    assert_eq!(history, call_ok(&client, "history", json!({})).await);
    assert_eq!(board, call_ok(&client, "board_get", json!({})).await);
    let list = call_ok(
        &client,
        "jobs_list",
        json!({"job":"Reviewed image","output_dir":directory}),
    )
    .await;
    assert_eq!(
        list["jobs"][0]["output_plan"],
        dry["output_plan"]["jobs"][0]
    );
    call_ok(
        &client,
        "jobs_configure",
        json!({"job":"Reviewed image","output_path":"changed.png"}),
    )
    .await;
    let stale = call(
        &client,
        "jobs_run",
        json!({"jobs":jobs,"output_dir":directory,"expected_revision":before["revision"]}),
    )
    .await
    .structured_content
    .unwrap();
    assert_eq!(stale["error"]["kind"], "stale_revision");
    assert!(!directory.exists());
    call_ok(
        &client,
        "jobs_configure",
        json!({"job":"Reviewed image","output_path":"board.png"}),
    )
    .await;
    let fresh = call(
        &client,
        "jobs_run",
        json!({"jobs":jobs,"output_dir":directory,"dry_run":true}),
    )
    .await
    .structured_content
    .unwrap();
    assert_eq!(fresh["result"]["files"], dry["files"]);
    let written = call_ok(
        &client,
        "jobs_run",
        json!({"jobs":jobs,"output_dir":directory,"expected_revision":fresh["revision"]}),
    )
    .await;
    assert_eq!(written["files"], dry["files"]);
    assert_eq!(written["output_plan_matches"], true);
    for path in written["files"].as_array().unwrap() {
        assert!(Path::new(path.as_str().unwrap()).is_file());
    }
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":lpp})).await;
    let reopened = call_ok(
        &client,
        "jobs_list",
        json!({"job":"Reviewed image","output_dir":directory}),
    )
    .await;
    assert_eq!(reopened, list);
    // Unsupported planning is explicit, not a claim to know every native job.
    let all = call(
        &client,
        "jobs_run",
        json!({"dry_run":true,"output_dir":tmp.path().join("all-review")}),
    )
    .await
    .structured_content
    .unwrap();
    assert_eq!(all["outcome"], "partial");
    assert_eq!(all["result"]["output_plan"]["complete"], false);
    assert!(!tmp.path().join("all-review").exists());
    call_ok(&client,"jobs_configure",json!({"preset":"board_rendering_png","name":"Collision","output_path":"board.png","board":"0"})).await;
    let conflict_dir = tmp.path().join("conflicting-review");
    let conflicts = call(
        &client,
        "jobs_run",
        json!({"jobs":["Reviewed image","Collision"],"output_dir":conflict_dir,"dry_run":true}),
    )
    .await
    .structured_content
    .unwrap();
    assert_eq!(conflicts["outcome"], "partial");
    assert_eq!(conflicts["result"]["output_plan"]["complete"], true);
    assert_eq!(
        conflicts["result"]["output_plan"]["conflicts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!conflict_dir.exists());
    call_ok(&client, "project_save", json!({})).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_creates_and_replays_an_automatically_wired_block() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"New Block", "create_board":false}),
    )
    .await;
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await["elements"][0]["uuid"]
        .clone();
    let document = json!({
        "version":1,"schematic":"Main","add_nets":["IN","MID","OUT"],
        "add_components":{
            "first":{"designator":"R1","device":device,"value":"1k","rotation":0,
                "connections":{"1":"IN","2":"MID"}},
            "second":{"designator":"R2","device":device,"value":"2k","rotation":0,
                "connections":{"1":"MID","2":"OUT"}}
        },
        "block":{"members":["first","second"],"direction":"row","gap":10,
            "min":{"x":20,"y":20},"max":{"x":180,"y":80},"baseline":50},
        "wire_groups":[{"net":"MID","pins":["first.2","second.1"]}]
    });
    let empty = call_ok(&client, "project_summary", json!({})).await;
    let mut wide = document.clone();
    wide["block"]["gap"] = json!(1);
    for key in ["first", "second"] {
        wide["add_components"][key]["value"] = json!("WMWMWMWMWMWMWMWM");
        wide["add_components"][key]["fields"] = json!({
            "value":{"offset":{"x":0,"y":-6},"height":3,"rotation":0}
        });
    }
    let wide_preview = call_ok(&client, "design_preview", wide).await;
    assert_eq!(wide_preview["annotation_overlaps"], json!([]));
    let mut invalid = document.clone();
    invalid["block"]["max"]["x"] = json!(21);
    assert_eq!(
        call(&client, "design_preview", invalid).await.is_error,
        Some(true)
    );
    assert_eq!(call_ok(&client, "project_summary", json!({})).await, empty);
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["annotation_overlaps"], json!([]));
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let netlist = call_ok(&client, "netlist", json!({})).await;
    let sheet = call_ok(&client, "schematic_get", json!({})).await;
    let connected: Vec<_> = sheet["net_segments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|segment| segment["net"] == "MID")
        .collect();
    assert_eq!(connected.len(), 1);
    assert!(
        connected[0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line["from"].get("pin").is_some() && line["to"].get("pin").is_some())
    );
    let repeated = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(repeated["diff"], json!([]));
    let noop = call_ok(
        &client,
        "design_apply",
        json!({"preview":repeated["preview"]}),
    )
    .await;
    assert_eq!(noop["operation_count"], 0);
    let mut moved = document.clone();
    moved["block"]["min"]["y"] = json!(70);
    moved["block"]["max"]["y"] = json!(130);
    moved["block"]["baseline"] = json!(100);
    let moved = call_ok(&client, "design_preview", moved).await;
    assert_eq!(moved["annotation_overlaps"], json!([]));
    call_ok(&client, "design_apply", json!({"preview":moved["preview"]})).await;
    assert_eq!(call_ok(&client, "netlist", json!({})).await, netlist);
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(call_ok(&client, "schematic_get", json!({})).await, sheet);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_automatic_bank_routes_around_fields_and_replays() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Parallel Bank", "create_board":false}),
    )
    .await;
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await["elements"][0]["uuid"]
        .clone();
    let mut document = json!({
        "version":1,"schematic":"Main","add_nets":["VCC","GND"],"add_components":{},
        "block":{"members":["r1","r2","r3"],"direction":"row","gap":10,
            "min":{"x":20,"y":20},"max":{"x":210,"y":100},"baseline":60},
        "wire_groups":[
            {"net":"VCC","pins":["r1.1","r2.1","r3.1"]},
            {"net":"GND","pins":["r1.2","r2.2","r3.2"]}
        ]
    });
    for index in 1..=3 {
        document["add_components"][format!("r{index}")] = json!({
            "designator":format!("R{index}"),"device":device,"value":"1k","rotation":270,
            "connections":{"1":"VCC","2":"GND"},"assign_only":true,
            "fields":{
                "name":{"offset":{"x":3.81,"y":4.5},"height":2,"rotation":0},
                "value":{"offset":{"x":3.81,"y":-4.5},"height":2,"rotation":0,
                    "align":{"h":"left","v":"top"}}
            }
        });
    }
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["annotation_overlaps"], json!([]));
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let sheet = call_ok(&client, "schematic_get", json!({})).await;
    // Field anchors are visible, and the requested one was applied.
    for symbol in sheet["symbols"].as_array().unwrap() {
        let value = symbol["texts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["text"] == "{{VALUE}}")
            .unwrap();
        assert_eq!(value["align"], json!({"h":"left","v":"top"}), "{value}");
    }
    let segments = sheet["net_segments"].as_array().unwrap();
    assert_eq!(segments.len(), 2);
    assert!(
        segments
            .iter()
            .all(|segment| segment["lines"].as_array().unwrap().len() >= 5)
    );
    let repeated = call_ok(&client, "design_preview", document).await;
    assert_eq!(repeated["diff"], json!([]));
    assert_eq!(repeated["annotation_overlaps"], json!([]));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_block_packs_new_notes_and_no_connect_markers_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Annotated Block", "create_board":false}),
    )
    .await;
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await["elements"][0]["uuid"]
        .clone();
    let document = json!({
        "version":1,"schematic":"Main",
        "add_components":{
            "r1":{"designator":"R1","device":device,"value":"1k"},
            "r2":{"designator":"R2","device":device,"value":"1k"}
        },
        "block":{"members":["r1","r2"],"direction":"row","gap":5,
            "min":{"x":20,"y":20},"max":{"x":180,"y":80},"baseline":50},
        "no_connects":{"r1.1":true,"r1.2":true,"r2.1":true,"r2.2":true},
        "notes":[{"text":"Occupied annotation","position":{"x":20,"y":50},"height":3}]
    });
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(preview["annotation_overlaps"], json!([]));
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let sheet = call_ok(&client, "schematic_get", json!({})).await;
    assert!(
        sheet["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .all(|symbol| symbol["position"]["x"].as_f64().unwrap() > 60.0)
    );
    let repeat = call_ok(&client, "design_preview", document).await;
    assert_eq!(repeat["diff"], json!([]));
    let noop = call_ok(
        &client,
        "design_apply",
        json!({"preview":repeat["preview"]}),
    )
    .await;
    assert_eq!(noop["operation_count"], 0);
    // A block that cannot fit names the member and what took the space.
    let cramped = json!({"version":1,"schematic":"Main",
        "components":{"r1":{"designator":"R1"},"r2":{"designator":"R2"}},
        "block":{"members":["r1","r2"],"direction":"row","gap":5,
            "min":{"x":10,"y":40},"max":{"x":45,"y":60},"baseline":50}});
    let refused = call(&client, "design_preview", cramped).await;
    assert_eq!(refused.is_error, Some(true));
    let message = refused.structured_content.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("does not fit"), "{message}");
    assert!(message.starts_with('R'), "{message}");
    assert!(message.contains("mm with its fields"), "{message}");
    assert!(
        message.contains("page note \"Occupied annotation\""),
        "{message}"
    );
    // It says where the member would land and which area bound fits it.
    assert!(
        message.contains("As the first member on the baseline y 50.00"),
        "{message}"
    );
    assert!(message.contains("past the right edge"), "{message}");
    assert!(message.contains("The member fits with max.x"), "{message}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_manages_instance_attributes_together() {
    let tmp = tempfile::tempdir().unwrap();
    let lpp = crate::common::copy_test_project("Nested Planes", tmp.path());
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--project").arg(&lpp);
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let read = json!({"components":["R1","R2"],"include_details":true});
    let before = call_ok(&client, "component_list", read.clone()).await;
    let doc = json!({"version":1,"schematic":"Main","components":{
        "first":{"designator":"R1","attributes":{"LIMITS":{"expected":null,"set":"0.1%"},"NOTE":{"expected":null,"set":""}}},
        "second":{"designator":"R2","attributes":{"LIMITS":{"expected":null,"set":"1%"}}}
    }});
    let preview = call_ok(&client, "design_preview", doc.clone()).await;
    assert_eq!(preview["diff"].as_array().unwrap().len(), 3);
    assert_eq!(preview["diff"][0]["attribute"], "LIMITS");
    assert!(preview["diff"][0]["before"].is_null());
    assert_eq!(
        call_ok(&client, "component_list", read.clone()).await,
        before
    );
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let after = call_ok(&client, "component_list", read.clone()).await;
    for (i, limits) in ["0.1%", "1%"].iter().enumerate() {
        let c = &after["components"][i];
        assert!(
            c["attributes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["key"] == "LIMITS" && a["value"] == *limits)
        );
        assert_eq!(
            c["assembly_options"],
            before["components"][i]["assembly_options"]
        );
        assert_eq!(c["signals"], before["components"][i]["signals"]);
    }
    assert_eq!(
        call_ok(&client, "design_preview", doc.clone()).await["diff"],
        json!([])
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "component_list", read.clone()).await,
        before
    );
    call_ok(&client, "redo", json!({})).await;
    let mut update = doc.clone();
    update["components"]["first"]["attributes"] = json!({"NOTE":{"expected":"","set":null}});
    for invalid in [
        json!({"LIMITS":{"expected":null,"set":"2%"}}),
        json!({"FOILFERN_DESIGN_KEY":{"expected":null,"set":"override"}}),
        json!({"bad key":{"expected":null,"set":""}}),
    ] {
        let mut conflict = update.clone();
        conflict["components"]["second"]["attributes"] = invalid;
        assert_eq!(
            call(&client, "design_preview", conflict).await.is_error,
            Some(true)
        );
        assert_eq!(
            call_ok(&client, "component_list", read.clone()).await,
            after
        );
    }
    let preview = call_ok(&client, "design_preview", update.clone()).await;
    assert_eq!(preview["diff"][0]["before"], "");
    assert!(preview["diff"][0]["after"].is_null());
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":lpp})).await;
    assert_eq!(
        call_ok(&client, "design_preview", update).await["diff"],
        json!([])
    );
    let saved = call_ok(&client, "component_list", read).await;
    assert!(
        !saved["components"][0]["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["key"] == "NOTE")
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_replaces_instance_parts_and_preserves_assembly() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    let project = call_ok(&client, "project_create", json!({"name":"Parts"})).await;
    let search = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await;
    let device = &search["elements"][0]["uuid"];
    let old = json!({"mpn":"M-0","manufacturer":"Test","attributes":{"SKU":"A"}});
    let new = json!({"mpn":"M-1","manufacturer":"Test","attributes":{"SKU":"B","BIN":"C"}});
    let create = json!({"version":1,"schematic":"Main","add_components":{
        "a":{"designator":"R1","value":"1k","device":device,"position":{"x":0,"y":0}},
        "b":{"designator":"R2","value":"1k","device":device,"part":old,
             "position":{"x":30.48,"y":0},"do_not_populate":true}
    }});
    let preview = call_ok(&client, "design_preview", create.clone()).await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let read = json!({"components":["R1","R2"],"include_details":true});
    let before = call_ok(&client, "component_list", read.clone()).await;
    let first = &before["components"][0];
    let second = &before["components"][1];
    assert_eq!(
        first["part_baseline"],
        json!({"device":device,"expected":null})
    );
    assert_eq!(
        second["part_baseline"],
        json!({"device":device,"expected":old})
    );
    assert_eq!(second["do_not_populate"], true);
    let managed = |c: &Value, set: &Value| {
        let mut baseline = c["part_baseline"].clone();
        baseline["set"] = set.clone();
        baseline
    };
    let document = json!({"version":1,"schematic":"Main","components":{
        "a":{"uuid":first["uuid"],"part":managed(first, &new),
            "attributes":{"SPEC":{"expected":null,"set":"1%"}},"do_not_populate":{"expected":false,"set":true}},
        "b":{"designator":"R2","part":managed(second, &new)}
    }});
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    let changes: Vec<_> = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["field"] == "part")
        .collect();
    assert_eq!(changes.len(), 2);
    assert!(changes[0]["before"].is_null());
    assert_eq!(changes[1]["before"], old);
    assert!(
        changes
            .iter()
            .all(|d| d["after"] == new && d["device"] == *device)
    );
    assert_eq!(
        call_ok(&client, "component_list", read.clone()).await,
        before
    );
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let after = call_ok(&client, "component_list", read.clone()).await;
    for (i, c) in after["components"].as_array().unwrap().iter().enumerate() {
        assert_eq!(c["part_baseline"], json!({"device":device,"expected":new}));
        assert_eq!(c["assembly_options"][0]["parts"][0]["mpn"], "M-1");
        assert_eq!(c["assembly_options"][0]["assembly_variants"], json!([]));
        assert_eq!(
            c["assembly_options"][0]["attributes"],
            before["components"][i]["assembly_options"][0]["attributes"]
        );
        assert_eq!(c["signals"], before["components"][i]["signals"]);
        assert_eq!(c["uuid"], before["components"][i]["uuid"]);
    }
    assert_eq!(
        call_ok(&client, "design_preview", document.clone()).await["diff"],
        json!([])
    );
    call_ok(&client, "undo", json!({})).await;
    assert_eq!(
        call_ok(&client, "component_list", read.clone()).await,
        before
    );
    call_ok(&client, "redo", json!({})).await;
    assert_eq!(
        call_ok(&client, "component_list", read.clone()).await,
        after
    );
    // Initial constraints still guard the selection on creation replay.
    assert_eq!(
        call(&client, "design_preview", create).await.is_error,
        Some(true)
    );

    let remove = json!({"version":1,"schematic":"Main","components":{
        "a":{"designator":"R1","part":managed(&after["components"][0],&Value::Null)},
        "b":{"designator":"R2","part":managed(&after["components"][1],&Value::Null),
            "do_not_populate":{"expected":true,"set":false}}
    }});
    let mut wrong_attributes = new.clone();
    wrong_attributes["attributes"]["SKU"] = json!("changed");
    for invalid in [
        json!({"device":device,"expected":null,"set":old}),
        json!({"device":device,"expected":wrong_attributes,"set":old}),
        json!({"device":device,"expected":new,"set":{"mpn":""}}),
        json!({"device":device,"expected":new,"set":{"mpn":"M","attributes":{"FOILFERN_DESIGN_KEY":"fake"}}}),
        json!({"device":"04c3a6dd-70fa-44af-9d8e-6ee754f40a91","expected":new,"set":new}),
    ] {
        let mut bad = remove.clone();
        bad["components"]["b"]["part"] = invalid;
        assert_eq!(
            call(&client, "design_preview", bad).await.is_error,
            Some(true)
        );
        assert_eq!(
            call_ok(&client, "component_list", read.clone()).await,
            after
        );
    }
    call_ok(&client, "project_save", json!({})).await;
    call_ok(&client, "project_close", json!({})).await;
    call_ok(&client, "project_open", json!({"path":project["path"]})).await;
    assert_eq!(
        call_ok(&client, "design_preview", document).await["diff"],
        json!([])
    );
    assert_eq!(
        call_ok(&client, "component_get", json!({"component":"R1"})).await["part_baseline"],
        after["components"][0]["part_baseline"]
    );
    let preview = call_ok(&client, "design_preview", remove.clone()).await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let cleared = call_ok(&client, "component_list", read).await;
    for c in cleared["components"].as_array().unwrap() {
        assert_eq!(c["part_baseline"], json!({"device":device,"expected":null}));
        assert_eq!(c["assembly_options"][0]["parts"], json!([]));
    }
    assert_eq!(cleared["components"][0]["do_not_populate"], true);
    assert_eq!(cleared["components"][1]["do_not_populate"], false);
    assert_eq!(
        call_ok(&client, "design_preview", remove).await["diff"],
        json!([])
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_and_update_manage_do_not_populate() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(&client, "project_create", json!({"name":"Assembly"})).await;
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await;
    let device = &device["elements"][0];
    let document = json!({"version":1,"schematic":"Main","add_components":{"r":{
        "designator":"R1","library_component":device["component"]["uuid"],
        "device":device["uuid"],"value":"10k","position":{"x":0,"y":0},
        "do_not_populate":true}}});
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let r1 = call_ok(&client, "component_get", json!({"component":"R1"})).await;
    assert_eq!(r1["do_not_populate"], true);
    assert!(
        r1["assembly_options"]
            .as_array()
            .unwrap()
            .iter()
            .all(|option| option["assembly_variants"] == json!([]))
    );
    // Replay keeps the state; a managed edit reports the change.
    let replay = call_ok(&client, "design_preview", document).await;
    assert_eq!(replay["diff"], json!([]));
    let managed = |expected: bool, set: bool| {
        json!({"version":1,"schematic":"Main","components":{"r":{
            "designator":"R1","do_not_populate":{"expected":expected,"set":set}}}})
    };
    let conflict = call(&client, "design_preview", managed(false, false)).await;
    assert_eq!(conflict.is_error, Some(true));
    let populate = call_ok(&client, "design_preview", managed(true, false)).await;
    assert_eq!(populate["diff"][0]["field"], "do_not_populate");
    assert_eq!(populate["diff"][0]["before"], true);
    assert_eq!(populate["diff"][0]["after"], false);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":populate["preview"]}),
    )
    .await;
    let r1 = call_ok(&client, "component_get", json!({"component":"R1"})).await;
    assert_eq!(r1["do_not_populate"], false);
    assert_ne!(r1["assembly_options"][0]["assembly_variants"], json!([]));
    call_ok(
        &client,
        "component_update",
        json!({"component":"R1","do_not_populate":true}),
    )
    .await;
    let r1 = call_ok(&client, "component_get", json!({"component":"R1"})).await;
    assert_eq!(r1["do_not_populate"], true);
    call_ok(&client, "undo", json!({})).await;
    let r1 = call_ok(&client, "component_get", json!({"component":"R1"})).await;
    assert_eq!(r1["do_not_populate"], false);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_library_rescan_reports_skipped_elements() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    let libraries = Path::new(info["workspace"]["libraries_path"].as_str().unwrap()).to_owned();
    crate::common::install_populated_library(&libraries);
    let clean = call(&client, "library_rescan", json!({})).await;
    let clean = clean.structured_content.unwrap();
    assert_eq!(clean["outcome"], "complete", "{clean}");
    assert_eq!(clean["result"]["skipped"], json!([]));
    // A copied symbol with an unreadable main file is skipped, not hidden.
    let symbols = libraries.join("local/Populated Library.lplib/sym");
    let source = std::fs::read_dir(&symbols)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let broken = symbols.join("00000000-0000-4000-8000-00000000beef");
    crate::common::copy_dir(&source, &broken);
    std::fs::write(broken.join("symbol.lp"), "(librepcb_symbol broken").unwrap();
    let scan = call(&client, "library_rescan", json!({})).await;
    let scan = scan.structured_content.unwrap();
    assert_eq!(scan["outcome"], "partial", "{scan}");
    let skipped = scan["result"]["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{scan}");
    assert_eq!(skipped[0]["kind"], "symbol");
    assert!(
        skipped[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("00000000beef")
    );
    assert!(!skipped[0]["reason"].as_str().unwrap().is_empty());
    assert_eq!(
        scan["result"]["element_count"].as_u64().unwrap(),
        clean["result"]["element_count"].as_u64().unwrap()
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_preview_warns_about_off_grid_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(&client, "project_create", json!({"name":"Grid"})).await;
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await;
    let device = &device["elements"][0];
    let document = |x: f64| {
        json!({"version":1,"schematic":"Main","add_components":{"r":{
            "designator":"R1","library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"10k","position":{"x":x,"y":0}}}})
    };
    let preview = |x| {
        let client = &client;
        let document = document(x);
        async move {
            call(client, "design_preview", document)
                .await
                .structured_content
                .unwrap()
        }
    };
    let aligned = preview(0.0).await;
    assert!(
        aligned["result"].get("off_grid_pins").is_none(),
        "{aligned}"
    );
    let shifted = preview(1.27).await;
    assert_eq!(shifted["result"]["off_grid_pins"][0]["component"], "R1");
    assert_eq!(shifted["result"]["off_grid_pins"][0]["pins"], 2);
    // Both pins share the offset, so one move puts the part on the grid.
    assert_eq!(
        shifted["result"]["off_grid_pins"][0]["move_mm"],
        json!({"x":-1.27,"y":0.0})
    );
    assert!(shifted["warnings"].as_array().unwrap().iter().any(|w| {
        w.as_str()
            .unwrap()
            .contains("off the 2.54 mm page grid: R1.")
    }));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_design_anchors_place_parts_beside_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(&client, "project_create", json!({"name":"Anchors"})).await;
    let device = call_ok(
        &client,
        "library_search",
        json!({"query":"R-0805","kind":"device"}),
    )
    .await;
    let device = &device["elements"][0];
    let part = |name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"1k","connections":connections})
    };
    let mut fixed = part("R1", json!({"1":"IN","2":"MID"}));
    fixed["position"] = json!({"x":50.8,"y":50.8});
    fixed["assign_only"] = json!(true);
    let document = json!({"version":1,"schematic":"Main","add_nets":["IN","MID","GND"],
        "add_components":{"r1":fixed,"r2":part("R2",json!({"1":"MID","2":"GND"}))},
        "anchors":[{"component":"r2","pin":"1","target":"r1.2"}]});
    // A branch to a third pin needs room between the first two pins. A
    // caller who supplies the initial distance still controls that spacing.
    let mut branch = document.clone();
    branch["add_components"]["r3"] = part("R3", json!({"1":"MID"}));
    branch["add_components"]["r3"]["position"] = json!({"x":76.2,"y":25.4});
    branch["wire_groups"] = json!([{"net":"MID","pins":["r1.2","r2.1","r3.1"]}]);
    for (distance, expected) in [(None, 7.62), (Some(5.08), 5.08)] {
        branch["anchors"][0]["distance"] = json!(distance);
        let candidate = call_ok(&client, "design_preview", branch.clone()).await;
        let placement = candidate["diff"]
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["field"] == "anchor_position")
            .unwrap();
        assert_eq!(placement["distance_mm"], expected, "{placement}");
        assert_eq!(candidate["layout_metrics"]["after"]["defect_count"], 0);
    }
    // R3 branches back into the R1-R2 gap from R2's facing pin.
    branch["add_components"]["r3"] = part("R3", json!({"1":"MID"}));
    branch["anchors"] = json!([
        {"component":"r2","pin":"1","target":"r1.2"},
        {"component":"r3","pin":"1","target":"r2.1","orientation":"across"}
    ]);
    for (distance, expected) in [(None, 20.32), (Some(25.4), 25.4)] {
        branch["anchors"][0]["distance"] = json!(distance);
        let candidate = call_ok(&client, "design_preview", branch.clone()).await;
        let placements: Vec<_> = candidate["diff"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|change| change["field"] == "anchor_position")
            .collect();
        assert_eq!(placements.len(), 2);
        assert_eq!(placements[0]["distance_mm"], expected, "{placements:?}");
        assert_eq!(
            candidate["layout_metrics"]["after"]["defect_count"], 0,
            "{candidate}"
        );
    }
    let preview = call_ok(&client, "design_preview", document.clone()).await;
    let anchor = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["field"] == "anchor_position")
        .unwrap()
        .clone();
    assert_eq!(anchor["component"], "r2");
    assert_eq!(anchor["wired"], true);
    assert!(anchor["distance_mm"].as_f64().unwrap() >= 5.08);
    assert_eq!(preview["annotation_overlaps"], json!([]), "{preview}");
    // The preview explains the layout: metrics before and after, and how
    // each reviewed net is drawn.
    assert_eq!(preview["layout_metrics"]["after"]["defect_count"], 0);
    assert_eq!(preview["layout_metrics"]["before"]["wire_length_mm"], 0.0);
    let connectivity = preview["connectivity"].as_array().unwrap();
    let mid = connectivity.iter().find(|net| net["net"] == "MID").unwrap();
    assert_eq!(mid["drawn"], "continuous", "{mid}");
    assert_eq!(mid["segments"][0]["pins"], json!(["R1.2", "R2.1"]));
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;

    // A preview drawing a new part over R1 reports the added defect.
    let overlap = json!({"version":1,"schematic":"Main","add_components":{
        "r9":{"designator":"R9","library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"1k","position":{"x":50.8,"y":50.8}}}});
    let overlapping = call(&client, "design_preview", overlap).await;
    let overlapping = overlapping.structured_content.unwrap();
    assert_eq!(overlapping["outcome"], "partial", "{overlapping}");
    assert!(
        overlapping["result"]["layout_metrics"]["after"]["defect_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        !overlapping["result"]["layout_metrics"]["defects"]["symbol_overlaps"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        overlapping["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("adds 1 layout defect"))
    );

    // R1.2 and R2.1 are joined by one straight wire carrying the MID label;
    // R2.2 has its own GND stub.
    let sheet = call_ok(&client, "schematic_get", json!({})).await;
    let segments = sheet["net_segments"].as_array().unwrap();
    let mid = segments.iter().find(|s| s["net"] == "MID").unwrap();
    assert_eq!(mid["lines"].as_array().unwrap().len(), 1, "{mid}");
    let line = &mid["lines"][0];
    let pins = [line["from"]["pin"].as_str(), line["to"]["pin"].as_str()];
    assert!(
        pins.contains(&Some("R1.2")) && pins.contains(&Some("R2.1")),
        "{line}"
    );
    let (a, b) = (&line["from"]["position"], &line["to"]["position"]);
    assert!(a["x"] == b["x"] || a["y"] == b["y"], "{line}");
    assert_eq!(mid["labels"].as_array().unwrap().len(), 1);
    assert!(segments.iter().any(|s| s["net"] == "GND"));
    let review = call_ok(&client, "schematic_review", json!({})).await;
    assert_eq!(review["metrics"]["defect_count"], 0);
    assert_eq!(review["annotation_overlaps"], json!([]));

    let report = call(
        &client,
        "design_review",
        json!({"schematic":"Main","width":400,"height":300}),
    )
    .await;
    assert_ne!(report.is_error, Some(true));
    assert!(matches!(
        report.content.get(1),
        Some(ContentBlock::Image(_))
    ));
    let envelope = report.structured_content.unwrap();
    let result = &envelope["result"];
    assert_eq!(result["metrics"], review["metrics"]);
    assert_eq!(result["unsaved_changes"], true);
    assert_eq!(result["components"][0]["device"], device["uuid"]);
    assert_eq!(
        result["components"][0]["symbols"][0]["position"],
        json!({"x":50.8,"y":50.8})
    );
    assert_eq!(result["erc"]["scope"], "project");
    let nets = result["connectivity"].as_array().unwrap();
    let gnd = nets.iter().find(|net| net["net"] == "GND").unwrap();
    assert_eq!(gnd["segments"], json!([{"pins":["R2.2"],"labels":1}]));
    let mid = nets.iter().find(|net| net["net"] == "MID").unwrap();
    assert_eq!(mid["drawn"], "continuous");
    assert_eq!(mid["segments"][0]["pins"], json!(["R1.2", "R2.1"]));

    // Replay keeps the placement. Omitting PNGs still checks the schematic.
    let replay = call_ok(&client, "design_preview", document.clone()).await;
    assert_eq!(replay["diff"], json!([]));
    let mut plain = document.clone();
    plain["include_images"] = json!(false);
    let response = call(&client, "design_preview", plain.clone()).await;
    assert!(
        response
            .content
            .iter()
            .all(|block| block.as_image().is_none())
    );
    let compact = &response.structured_content.unwrap()["result"];
    for field in [
        "diff",
        "erc",
        "connectivity",
        "layout_metrics",
        "annotation_overlaps",
    ] {
        assert!(replay.get(field).is_some());
        assert_eq!(compact[field], replay[field]);
    }
    for (field, option) in [
        ("compare_images", json!(true)),
        (
            "image_region",
            json!({"min":{"x":0,"y":0},"max":{"x":15,"y":10}}),
        ),
    ] {
        let mut conflict = plain.clone();
        conflict[field] = option;
        let error = call(&client, "design_preview", conflict).await;
        assert_eq!(
            error.structured_content.unwrap()["error"]["kind"],
            "invalid_argument"
        );
    }

    // Invalid combinations are rejected before any change.
    let mut positioned = document.clone();
    positioned["add_components"]["r3"] = part("R3", json!({"1":"IN"}));
    positioned["add_components"]["r3"]["position"] = json!({"x":0,"y":0});
    positioned["anchors"] = json!([{"component":"r3","pin":"1","target":"r1.1"}]);
    assert_eq!(
        call(&client, "design_preview", positioned).await.is_error,
        Some(true)
    );
    let mut unknown = document.clone();
    unknown["anchors"] = json!([{"component":"r2","pin":"1","target":"nope.1"}]);
    assert_eq!(
        call(&client, "design_preview", unknown).await.is_error,
        Some(true)
    );

    // Two parts at one pin hang across a single wire from it.
    let bank = json!({"version":1,"schematic":"Main","add_nets":["BUS"],
        "add_components":{
            "r4":{"designator":"R4","library_component":device["component"]["uuid"],
                "device":device["uuid"],"value":"1k","position":{"x":101.6,"y":101.6},
                "assign_only":true,"connections":{"1":"BUS"}},
            "r5":part("R5",json!({"1":"BUS","2":"GND"})),
            "r6":part("R6",json!({"1":"BUS","2":"GND"}))},
        "anchors":[{"component":"r5","pin":"1","target":"r4.1"},
                   {"component":"r6","pin":"1","target":"r4.1"}]});
    let mut inline = bank.clone();
    inline["anchors"][1]["orientation"] = json!("inline");
    assert_eq!(
        call(&client, "design_preview", inline).await.is_error,
        Some(true)
    );
    let preview = call_ok(&client, "design_preview", bank.clone()).await;
    let anchors: Vec<_> = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|change| change["field"] == "anchor_position")
        .collect();
    assert_eq!(anchors.len(), 2);
    assert!(anchors.iter().all(|a| a["orientation"] == "across"));
    assert!(anchors[1]["distance_mm"].as_f64() > anchors[0]["distance_mm"].as_f64());
    let net = preview["connectivity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|net| net["net"] == "BUS")
        .unwrap()
        .clone();
    assert_eq!(net["drawn"], "continuous", "{net}");
    assert_eq!(net["segments"][0]["pins"], json!(["R4.1", "R5.1", "R6.1"]));
    assert_eq!(net["segments"][0]["labels"], 1);
    assert_eq!(preview["annotation_overlaps"], json!([]), "{preview}");
    assert_eq!(preview["layout_metrics"]["after"]["defect_count"], 0);
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let replay = call_ok(&client, "design_preview", bank).await;
    assert_eq!(replay["diff"], json!([]));
    // Just one fixed position, a series part and a shunt. No net list,
    // groups, anchor hints or support coordinates are needed.
    let mut fixed = part("R7", json!({"2":"SRC"}));
    fixed["position"] = json!({"x":50.8,"y":152.4});
    let automatic = json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{"src":fixed,"link":part("R8",json!({"1":"SRC","2":"OUT"})),
        "load":part("R9",json!({"1":"OUT","2":"GND"}))}});
    let mut invalid = automatic.clone();
    invalid["anchors"] = json!([{"component":"link","pin":"1","target":"src.2"}]);
    assert_eq!(
        call(&client, "design_preview", invalid).await.is_error,
        Some(true)
    );
    let mut disconnected = automatic.clone();
    disconnected["add_components"]["load"]["connections"]["1"] = json!("OTHER");
    assert_eq!(
        call(&client, "design_preview", disconnected).await.is_error,
        Some(true)
    );
    let preview = call_ok(&client, "design_preview", automatic.clone()).await;
    let choices = &preview["auto_layout"];
    assert_eq!(choices["candidates"].as_array().unwrap().len(), 2);
    let selected = choices["selected"].as_u64().unwrap() as usize;
    assert_eq!(choices["candidates"][selected]["score"]["defects"], 0);
    for name in ["SRC", "OUT"] {
        assert!(
            preview["connectivity"]
                .as_array()
                .unwrap()
                .iter()
                .any(|net| net["net"] == name && net["drawn"] == "continuous"),
            "{preview}"
        );
    }
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let replay = call_ok(&client, "design_preview", automatic).await;
    assert_eq!(replay["diff"], json!([]));
    // Two series parts may connect to different pins on the same root.
    // Shared intermediate nets still require explicit topology.
    let mut root = part("R10", json!({"1":"LEFT","2":"RIGHT"}));
    root["position"] = json!({"x":101.6,"y":203.2});
    let mut pair = json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{"root":root,
        "left":part("R11",json!({"1":"LEFT","2":"A"})),
        "right":part("R12",json!({"1":"B","2":"RIGHT"})),
        "load_a":part("R13",json!({"1":"A","2":"GND"})),
        "load_b":part("R14",json!({"1":"B","2":"GND"}))}});
    let preview = call_ok(&client, "design_preview", pair.clone()).await;
    assert_eq!(
        preview["auto_layout"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for name in ["LEFT", "RIGHT", "A", "B"] {
        assert!(
            preview["connectivity"]
                .as_array()
                .unwrap()
                .iter()
                .any(|net| net["net"] == name && net["drawn"] == "continuous")
        );
    }
    pair["add_components"]["right"]["connections"]["1"] = json!("A");
    assert_eq!(
        call(&client, "design_preview", pair).await.is_error,
        Some(true)
    );
    // A part without a support role keeps labeled stubs. A support part
    // without room beside its pin falls back to labels instead of failing.
    let mut hub = part("R20", json!({"1":"HUB","2":"GND"}));
    hub["position"] = json!({"x":203.2,"y":50.8});
    let mut crowded = json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{"hub":hub,"spare":part("R21",json!({"1":"GND","2":"GND"}))}});
    for i in 0..12 {
        crowded["add_components"][format!("s{i:02}")] =
            part(&format!("R{}", 30 + i), json!({"1":"HUB","2":"GND"}));
    }
    let preview = call_ok(&client, "design_preview", crowded.clone()).await;
    let labeled = preview["auto_layout"]["labeled"].as_array().unwrap();
    assert!(
        labeled
            .iter()
            .any(|l| l["component"] == "spare" && l["reason"] == "no_support_role"),
        "{labeled:?}"
    );
    let hub = preview["connectivity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|net| net["net"] == "HUB")
        .unwrap()
        .clone();
    let pins: usize = hub["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["pins"].as_array().unwrap().len())
        .sum::<usize>()
        + hub["unwired"].as_array().map_or(0, Vec::len);
    assert_eq!(pins, 13, "{hub}");
    // Only the part without room falls back. The bank stays wired.
    let fallback: Vec<_> = labeled
        .iter()
        .filter(|l| l["reason"] == "no_clear_anchor")
        .map(|l| l["component"].as_str().unwrap())
        .collect();
    assert!((1..=3).contains(&fallback.len()), "{labeled:?}");
    let wired = hub["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["pins"].as_array().unwrap().len())
        .max()
        .unwrap();
    // The hub and every shunt that kept its anchor share one wired segment.
    assert_eq!(wired, 1 + 12 - fallback.len(), "{hub}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_auto_layout_labels_an_inferred_wire_group_it_cannot_draw() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Unwired","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap) = (find("Demo Device").await, find("C-0805").await);
    let part = |device: &Value, name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections})
    };
    // Pins 1 and 3 of the fixed part share X around pin 2 and its bank of
    // two shunts; the shunt R1 on X makes it a routed group rather than
    // two labels.
    let mut fixed = part(&demo, "U1", json!({"1":"X","2":"Y","3":"X"}));
    fixed["position"] = json!({"x":101.6,"y":101.6});
    let document = json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{"u":fixed,"c":part(&cap,"C1",json!({"1":"Y","2":"GND"})),
            "d":part(&cap,"C2",json!({"1":"Y","2":"GND"})),
            "r":part(&cap,"R1",json!({"1":"X","2":"GND"}))}});
    let reply = call(&client, "design_preview", document).await;
    assert_ne!(reply.is_error, Some(true), "{:?}", reply.content);
    let envelope = reply.structured_content.unwrap();
    let preview = &envelope["result"];
    let unwired = preview["auto_layout"]["unwired_nets"].as_array().unwrap();
    assert!(unwired.iter().any(|n| n["net"] == "X"), "{preview}");
    assert!(
        envelope["warnings"].as_array().unwrap().iter().any(|w| w
            .as_str()
            .unwrap()
            .contains("could not draw the inferred wires of X")),
        "{envelope}"
    );
    let x = preview["connectivity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|net| net["net"] == "X")
        .unwrap();
    let pins: usize = x["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["pins"].as_array().unwrap().len())
        .sum();
    assert_eq!(pins, 3, "{x}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_auto_layout_hangs_a_ground_shunt_below_the_lowest_pin_of_its_net() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Regulator","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap) = (find("Demo Device").await, find("C-0805").await);
    let part = |device: &Value, name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections})
    };
    // Like VIN, GND and EN of a regulator: one net on the top and bottom
    // pins of an edge, GND between them, and a GND shunt on that net.
    let mut fixed = part(&demo, "U1", json!({"1":"VIN","2":"GND","3":"VIN"}));
    fixed["position"] = json!({"x":101.6,"y":101.6});
    let document = json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{"u":fixed,"c":part(&cap,"C1",json!({"1":"VIN","2":"GND"}))}});
    let preview = call_ok(&client, "design_preview", document).await;
    assert_eq!(preview["auto_layout"]["labeled"], json!([]), "{preview}");
    assert_eq!(preview["auto_layout"]["unwired_nets"], json!([]));
    let anchor = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["field"] == "anchor_position")
        .unwrap()
        .clone();
    assert_eq!(anchor["target"], "u.3", "{anchor}");
    let vin = preview["connectivity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|net| net["net"] == "VIN")
        .unwrap()
        .clone();
    assert_eq!(vin["drawn"], "continuous", "{vin}");
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let sheet = call_ok(&client, "schematic_get", json!({})).await;
    let pin_y = |name: &str| {
        sheet["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["pins"].as_array().unwrap())
            .find(|p| p["pin"] == name)
            .unwrap()["position"]["y"]
            .as_f64()
            .unwrap()
    };
    // The GND end of the shunt points down.
    assert!(pin_y("C1.2") < pin_y("C1.1"));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_auto_layout_steps_ground_shunts_at_neighbouring_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Pulldowns","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap) = (find("Demo Device").await, find("C-0805").await);
    let part = |device: &Value, name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections})
    };
    // Like CC1 and CC2 pull-downs: one GND shunt at each of three
    // neighbouring pins, in document order from the top pin.
    let mut fixed = part(&demo, "U1", json!({"1":"A","2":"B","3":"C"}));
    fixed["position"] = json!({"x":101.6,"y":101.6});
    let document = json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{"u":fixed,
            "a":part(&cap,"C1",json!({"1":"A","2":"GND"})),
            "b":part(&cap,"C2",json!({"1":"B","2":"GND"})),
            "c":part(&cap,"C3",json!({"1":"C","2":"GND"}))}});
    let preview = call_ok(&client, "design_preview", document).await;
    assert_eq!(preview["auto_layout"]["labeled"], json!([]), "{preview}");
    assert_eq!(preview["auto_layout"]["unwired_nets"], json!([]));
    let anchors: Vec<_> = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["field"] == "anchor_position")
        .cloned()
        .collect();
    // The bottom pin goes first, nearest the IC; each next part stands
    // beyond the previous one.
    let order: Vec<_> = anchors.iter().map(|a| a["target"].clone()).collect();
    assert_eq!(order, ["u.3", "u.2", "u.1"], "{anchors:?}");
    assert!(anchors.iter().all(|a| a["orientation"] == "across"));
    let distances: Vec<_> = anchors
        .iter()
        .map(|a| a["distance_mm"].as_f64().unwrap())
        .collect();
    assert!(distances.windows(2).all(|w| w[0] < w[1]), "{distances:?}");
    for net in ["A", "B", "C"] {
        let drawn = preview["connectivity"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["net"] == net)
            .unwrap()["drawn"]
            .clone();
        assert_eq!(drawn, "continuous", "{net}");
    }
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let sheet = call_ok(&client, "schematic_get", json!({})).await;
    let pin_y = |name: &str| {
        sheet["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["pins"].as_array().unwrap())
            .find(|p| p["pin"] == name)
            .unwrap()["position"]["y"]
            .as_f64()
            .unwrap()
    };
    for c in ["C1", "C2", "C3"] {
        assert!(pin_y(&format!("{c}.2")) < pin_y(&format!("{c}.1")), "{c}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_device_place_keeps_legend_on_the_board_after_a_rotation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Rotated legend","directory":tmp.path().join("p")}),
    )
    .await;
    call_ok(
        &client,
        "board_set_outline",
        json!({"width":30,"height":20}),
    )
    .await;
    call_ok(
        &client,
        "component_add",
        json!({"part":"C-0805","designator":"C1"}),
    )
    .await;
    // Near the bottom edge, so a half turn swings the name below it.
    call_ok(
        &client,
        "device_place",
        json!({"component":"C1","position":{"x":15,"y":1.5}}),
    )
    .await;
    let outside = |drc: &Value| drc["legend_outside_board"].as_array().map_or(0, Vec::len);
    assert_eq!(outside(&call_ok(&client, "drc_run", json!({})).await), 0);
    let rotated = call_ok(
        &client,
        "device_place",
        json!({"component":"C1","rotation":180}),
    )
    .await;
    let texts = rotated["legend_refit"]["texts"].as_array().unwrap();
    assert!(
        texts.iter().any(|t| t["status"] == "moved"
            && t["checks_before"]["outside_board"] == true
            && t["checks_after"]["outside_board"] == false),
        "{rotated:#}"
    );
    assert_eq!(rotated["legend_refit"]["has_unresolved"], false);
    let drc = call_ok(&client, "drc_run", json!({})).await;
    assert_eq!(outside(&drc), 0, "{drc:#}");
    // One undo step restores the device pose and its texts.
    call_ok(&client, "undo", json!({})).await;
    let board = call_ok(&client, "board_get", json!({})).await;
    assert_eq!(board["devices"][0]["rotation"], 0.0, "{board:#}");
    assert_eq!(outside(&call_ok(&client, "drc_run", json!({})).await), 0);
    // A call that keeps the pose leaves the texts alone.
    let same = call_ok(
        &client,
        "device_place",
        json!({"component":"C1","position":{"x":15,"y":1.5}}),
    )
    .await;
    assert!(same.get("legend_refit").is_none(), "{same:#}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_block_groups_survive_an_anchor_that_replaced_their_target_stub() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Stub","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap, res) = (
        find("Demo Device").await,
        find("C-0805").await,
        find("R-0805").await,
    );
    let part = |device: &Value, name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections})
    };
    let mut fixed = part(&demo, "U1", json!({"1":"P"}));
    fixed["position"] = json!({"x":50.8,"y":101.6});
    // C1 hangs across U1.1 without its own wire, so placing it replaces
    // the stub of U1.1, which the P group had listed to redraw after the
    // block moved (the regulator VOUT of a run-4 power block).
    let document = json!({"version":1,"schematic":"Main",
        "add_components":{"u":fixed,
            "c":part(&cap,"C1",json!({"1":"P","2":"GND"})),
            "r":part(&res,"R1",json!({"1":"P","2":"X"})),
            "d":part(&res,"R2",json!({"1":"X","2":"GND"}))},
        "anchors":[{"component":"c","pin":"1","target":"u.1","orientation":"across","wire":false}],
        "block":{"members":["r","d"],"min":{"x":76.2,"y":63.5},"max":{"x":101.6,"y":101.6},
            "direction":"column","gap":1.27},
        "wire_groups":[{"net":"P","pins":["u.1","c.1","r.1"]},{"net":"X","pins":["r.2","d.1"]}]});
    let preview = call_ok(&client, "design_preview", document).await;
    let anchored = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["field"] == "anchor_position")
        .unwrap()
        .clone();
    assert!(anchored["removed_target_stub"].is_string(), "{anchored}");
    let p = preview["connectivity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|net| net["net"] == "P")
        .unwrap()
        .clone();
    assert_eq!(p["drawn"], "continuous", "{p}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_anchor_bank_moves_to_the_free_side_of_its_wire() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Bank","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap) = (find("Demo Device").await, find("C-0805").await);
    let part = |device: &Value, name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections})
    };
    let document_base = |demo: &Value, cap: &Value| {
        let mut fixed = part(demo, "U1", json!({"1":"P"}));
        fixed["position"] = json!({"x":101.6,"y":101.6});
        json!({"version":1,"schematic":"Main",
            "add_components":{"u":fixed,
                "a":part(cap,"C1",json!({"1":"P","2":"GND"})),
                "b":part(cap,"C2",json!({"1":"P","2":"GND"}))},
            "anchors":[{"component":"a","pin":"1","target":"u.1"},
                {"component":"b","pin":"1","target":"u.1"}]})
    };
    // The first capacitor fits below the wire from U1.1; a note keeps the
    // rest of that side, so the whole bank hangs above the wire instead.
    let document_with_notes = |base: &Value| {
        let mut document = base.clone();
        document["notes"] =
            json!([{"text":"KEEP OUT HERE","position":{"x":54,"y":103},"height":2.5}]);
        document
    };
    let document = document_with_notes(&document_base(&demo, &cap));
    let preview = call_ok(&client, "design_preview", document).await;
    let anchors: Vec<_> = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["field"] == "anchor_position")
        .cloned()
        .collect();
    assert_eq!(anchors.len(), 2, "{preview}");
    let wire = 106.68;
    for anchor in &anchors {
        assert_eq!(anchor["orientation"], "across");
        assert!(anchor["position"]["y"].as_f64().unwrap() > wire, "{anchor}");
    }
    // Only the placed attempt is reported.
    let components: Vec<_> = anchors.iter().map(|a| a["component"].clone()).collect();
    assert_eq!(components, ["a", "b"]);
    // With both sides taken, the error reports each side and names the
    // notes in the way rather than the first capacitor on the wire.
    let mut blocked = document_with_notes(&document_base(&demo, &cap));
    blocked["notes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"text":"AND HERE TOO","position":{"x":54,"y":109},"height":2.5}));
    let refused = call(&client, "design_preview", blocked).await;
    assert_eq!(refused.is_error, Some(true));
    let error = refused.structured_content.unwrap()["error"].to_string();
    assert!(error.contains("On the other side of the wire"), "{error}");
    assert!(error.contains("page note \\\"AND HERE TOO\\\""), "{error}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_wire_group_blocked_by_a_later_group_stub_is_drawn_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Order","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap) = (find("Demo Device").await, find("C-0805").await);
    let part = |device: &Value, name: &str, connections: Value, x: f64, y: f64| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections,
            "position":{"x":x,"y":y},"rotation":180})
    };
    let mut fixed = part(
        &demo,
        "U1",
        json!({"1":"A","2":"B","5":"A","6":"B"}),
        101.6,
        101.6,
    );
    fixed.as_object_mut().unwrap().remove("rotation");
    // Like the I2C pull-ups of a Qwiic connector: the B group comes first,
    // but the labeled stub of R2.1 hangs across its route until the A group
    // replaces that stub with its own wire.
    let document = json!({"version":1,"schematic":"Main",
        "add_components":{"u":fixed,
            "r1":part(&cap,"R1",json!({"1":"B","2":"VCC"}),78.74,119.38),
            "r2":part(&cap,"R2",json!({"1":"A","2":"VCC"}),88.9,109.22)},
        "wire_groups":[{"net":"B","pins":["r1.1","u.2"]},{"net":"A","pins":["r2.1","u.1"]}]});
    let preview = call_ok(&client, "design_preview", document).await;
    for (net, pins) in [("A", ["R2.1", "U1.1"]), ("B", ["R1.1", "U1.2"])] {
        let segments = preview["connectivity"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["net"] == net)
            .unwrap()["segments"]
            .clone();
        assert!(
            segments.as_array().unwrap().iter().any(|s| {
                pins.iter()
                    .all(|pin| s["pins"].as_array().unwrap().contains(&json!(pin)))
            }),
            "{net}: {segments}"
        );
    }
    let groups: Vec<_> = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["field"] == "wire_group")
        .map(|d| d["net"].clone())
        .collect();
    assert_eq!(groups, ["A", "B"]);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_auto_layout_anchors_support_parts_at_each_fixed_part() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Two roots","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap) = (find("Demo Device").await, find("C-0805").await);
    let part = |device: &Value, name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections})
    };
    // Like a USB-C receptacle and its ESD array: both have a position, they
    // share LINK, and each has its own support part.
    let mut jack = part(&demo, "J1", json!({"1":"CC","2":"LINK"}));
    jack["position"] = json!({"x":101.6,"y":101.6});
    let mut esd = part(&demo, "U2", json!({"1":"VBUS","2":"LINK"}));
    esd["position"] = json!({"x":177.8,"y":101.6});
    let document = json!({"version":1,"schematic":"Main","auto_layout":true,
        "add_components":{"j":jack,"u":esd,
            "r":part(&cap,"R1",json!({"1":"CC","2":"GND"})),
            "c":part(&cap,"C1",json!({"1":"VBUS","2":"GND"}))}});
    let preview = call_ok(&client, "design_preview", document).await;
    assert_eq!(preview["auto_layout"]["labeled"], json!([]), "{preview}");
    let targets: std::collections::BTreeMap<String, String> = preview["diff"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["field"] == "anchor_position")
        .map(|d| {
            (
                d["component"].as_str().unwrap().to_owned(),
                d["target"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        targets,
        std::collections::BTreeMap::from([("c".into(), "u.1".into()), ("r".into(), "j.1".into())])
    );
    for net in ["CC", "VBUS"] {
        let drawn = preview["connectivity"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["net"] == net)
            .unwrap()["drawn"]
            .clone();
        assert_eq!(drawn, "continuous", "{net}");
    }
    // A connection by an unknown pad name lists the package pads.
    let wrong = json!({"version":1,"schematic":"Main",
        "add_components":{"r":part(&cap,"R7",json!({"A":"CC"}))}});
    let refused = call(&client, "design_preview", wrong).await;
    let message = refused.structured_content.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.contains("Connections use package pad names; its pads are 1"),
        "{message}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_schematic_compose_draws_a_page_from_connections() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_foilfern-mcp"));
    cmd.arg("--workspace").arg(tmp.path().join("ws"));
    let client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let info = call_ok(&client, "server_info", json!({})).await;
    crate::common::install_populated_library(Path::new(
        info["workspace"]["libraries_path"].as_str().unwrap(),
    ));
    call_ok(&client, "library_rescan", json!({})).await;
    call_ok(
        &client,
        "project_create",
        json!({"name":"Composed","create_board":false}),
    )
    .await;
    let find = |query: &'static str| {
        let client = &client;
        async move {
            call_ok(
                client,
                "library_search",
                json!({"query":query,"kind":"device"}),
            )
            .await["elements"][0]
                .clone()
        }
    };
    let (demo, cap) = (find("Demo Device").await, find("C-0805").await);
    let part = |device: &Value, name: &str, connections: Value| {
        json!({"designator":name,"library_component":device["component"]["uuid"],
            "device":device["uuid"],"value":"x","connections":connections})
    };
    // No positions anywhere.
    let preview = call_ok(
        &client,
        "design_preview",
        json!({"version":1,"schematic":"Main","add_components":{
            "u":part(&demo,"U1",json!({"1":"VBUS","2":"OUT"})),
            "c1":part(&cap,"C1",json!({"1":"VBUS","2":"GND"})),
            "c2":part(&cap,"C2",json!({"1":"OUT","2":"GND"})),
            "c3":part(&cap,"C3",json!({"1":"RAIL_A","2":"GND"})),
            "c4":part(&cap,"C4",json!({"1":"RAIL_A","2":"GND"}))}}),
    )
    .await;
    call_ok(
        &client,
        "design_apply",
        json!({"preview":preview["preview"]}),
    )
    .await;
    let composed = call_ok(
        &client,
        "schematic_compose",
        json!({"rails":["RAIL_A"],
            "blocks":[{"title":"Converter","components":["U1","C1","C2"]},
                {"title":"Storage","components":["C3"]}]}),
    )
    .await;
    // C4 joins no block by wire except through the rail; it is still drawn.
    let drawn: Vec<&str> = composed["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|b| b["components"].as_array().unwrap())
        .map(|c| c.as_str().unwrap())
        .collect();
    assert_eq!(drawn.len(), 5, "{composed}");
    assert!(composed["supplies"].as_u64().unwrap() >= 4, "{composed}");
    let review = call_ok(&client, "design_review", json!({"schematic":"Main"})).await;
    assert_eq!(review["annotation_overlaps"], json!([]), "{review}");
    assert_eq!(review["metrics"]["defect_count"], 0, "{review}");
    assert_eq!(review["metrics"]["nets"]["unwired_pins"], 0, "{review}");
    assert_eq!(review["metrics"]["wires"]["crossings"], 0, "{review}");

    let twice = call(
        &client,
        "schematic_compose",
        json!({"blocks":[{"title":"A","components":["U1"]},{"title":"B","components":["U1"]}]}),
    )
    .await;
    assert_eq!(twice.is_error, Some(true));
    let error = twice.structured_content.unwrap()["error"]["message"].to_string();
    assert!(
        error.contains("U1 is listed in more than one block"),
        "{error}"
    );
}
