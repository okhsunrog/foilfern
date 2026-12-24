//! Supplier acquisition through a local HTTP source, native install and replay.

use foilfern_mcp::tools::part::{PartCache, PartImportArgs};
use foilfern_mcp::tools::{part, project};
use foilfern_mcp::{ErrorKind, Session};
use foilfern_network::part_source::EasyEdaProvider;
use serde_json::{Value, json};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The supplier's ID of the model the test server has.
const MODEL: &str = "a4b96ad857dc48c08dab3d0efdf20aec";

fn source() -> Value {
    json!({"success":true,"result":{
        "dataStr":{"head":{"x":100,"y":100,"c_para":{"pre":"R?","Manufacturer Part":"TEST-123","Manufacturer":"Test maker","Supplier Part":"C123"}},"shape":[
            "P~show~0~1~90.25~100~180~pin1~0^^90.25~100^^M90.25,100h5~#000^^1~90~100~0~A~start",
            "P~show~0~2~110~100~0~pin2~0^^110~100^^M110,100h-5~#000^^1~110~100~0~B~start",
            "R~95~95~0~0~10~10~#000~0.5~0~none~box"]},
        "packageDetail":{"dataStr":{"head":{"x":200,"y":200},"shape":[
            "PAD~RECT~195.125~200~2~3~1~~1~0~~0~pad1~0",
            "PAD~OVAL~205~200~2~3~1~~2~0~~0~pad2~0"]}}
    }})
}

fn args(cache: PartCache) -> PartImportArgs {
    PartImportArgs {
        lcsc: Some("C123".into()),
        mpn: None,
        manufacturer: None,
        cache,
        require_model: false,
        dry_run: false,
        expected_source_sha256: None,
        expected_model_sha256: None,
    }
}

async fn mount(server: &MockServer, data: Value) {
    Mock::given(path("/api/products/C123/components"))
        .respond_with(ResponseTemplate::new(200).set_body_json(data))
        .mount(server)
        .await;
}

#[tokio::test]
async fn acquisition_installs_once_replays_offline_and_refuses_changed_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let mut session = Session::new();
    project::workspace_open(
        &mut session,
        project::WorkspacePathArgs {
            path: tmp.path().join("workspace").to_string_lossy().into_owned(),
        },
        true,
    )
    .unwrap();
    let target = part::target(&session).unwrap();
    let server = MockServer::start().await;
    let mut supplied = source();
    let shapes = supplied["result"]["dataStr"]["shape"]
        .as_array_mut()
        .unwrap();
    shapes[1] =
        json!("P~show~0~2~110~100~0~pin2~0^^110~100^^M110,100h-5~#000^^0~110~100~0~B~start");
    shapes.push(json!(
        "T~L~100~100~0~#000~~8~~~~comment~OUT~1~middle~caption"
    ));
    mount(&server, supplied.clone()).await;
    Mock::given(path("/api/search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"components":[{"lcsc":123,"mfr":"TEST-123"}]})),
        )
        .mount(&server)
        .await;
    // Reuse the official HTTP client identity with a test endpoint.
    let provider = EasyEdaProvider::with_base(
        foilfern_network::NetworkAccessManager::new(foilfern_network::ClientInfo {
            app_version: "test".into(),
            git_revision: String::new(),
            file_format_version: foilfern_core::application::file_format_version(),
            locale: "en_US".into(),
        })
        .unwrap(),
        &server.uri(),
    )
    .unwrap()
    .with_model_base(&server.uri())
    .unwrap()
    .with_search_base(&server.uri())
    .unwrap();
    let acquired = part::acquire(
        &target,
        PartImportArgs {
            lcsc: None,
            mpn: Some("TEST-123".into()),
            dry_run: true,
            ..args(PartCache::PreferCache)
        },
        provider.clone(),
    )
    .await
    .unwrap();
    let preview = part::finish(&session, target.clone(), acquired).unwrap();
    assert_eq!(preview.result["electrical_metadata"]["unspecified_pins"], 2);
    assert_eq!(preview.images.len(), 2);
    assert!(
        preview
            .images
            .iter()
            .all(|png| png.starts_with(b"\x89PNG\r\n\x1a\n"))
    );
    let mapping = preview.result["mapping"].as_array().unwrap();
    assert_eq!(mapping.len(), 2);
    assert!(
        mapping
            .iter()
            .any(|m| m["pad_name"] == "2" && m["signal_name"] == "B")
    );
    let warns_hidden = |w: &String| w.contains("pin 2") && w.contains("\"B\"");
    assert!(preview.warnings.iter().any(warns_hidden));
    let mut numbers = preview.result["symbol_pin_numbers"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    numbers.sort();
    assert_eq!(numbers, ["1", "2"]);
    assert_eq!(
        preview.result["images"][0]["pin_numbers"],
        "device_package_mapping"
    );
    assert_eq!(preview.result["images"][1]["pad_names"], true);
    assert_eq!(preview.result["images"][1]["view_from"], "top");
    assert!(
        !session
            .workspace()
            .unwrap()
            .local_libraries_path()
            .path_to("SupplierParts.lplib")
            .is_existing_dir()
    );
    let install: PartImportArgs =
        serde_json::from_value(preview.result["install"].clone()).unwrap();
    let error = part::acquire(
        &target,
        PartImportArgs {
            expected_source_sha256: Some("0".repeat(64)),
            ..args(PartCache::Offline)
        },
        provider.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    let acquired = part::acquire(
        &target,
        PartImportArgs {
            cache: PartCache::Offline,
            ..install
        },
        provider.clone(),
    )
    .await
    .unwrap();
    let out = part::finish(&session, target.clone(), acquired).unwrap();
    assert_eq!(out.result["reused"], false);
    assert!(out.warnings.iter().any(warns_hidden));
    assert_eq!(out.result["device"]["pads"].as_array().unwrap().len(), 2);
    assert_eq!(
        out.result["add_component"]["selected_part"]["mpn"],
        "TEST-123"
    );
    assert_eq!(
        out.result["add_component"]["selected_part"]["attributes"]["LCSC"],
        "C123"
    );
    assert_eq!(out.result["model"]["available"], false);
    let device = out.result["device"]["uuid"].clone();
    assert_eq!(out.outcome, foilfern_mcp::outcome::Outcome::Partial);
    // A user edit to the native selected part survives a replay and is what
    // the returned ready-to-use entry describes.
    {
        use foilfern_core::fileio::{TransactionalDirectory, TransactionalFileSystem};
        use foilfern_core::library::{LibraryBaseElement, dev::Device};
        let uuid = device.as_str().unwrap().parse().unwrap();
        let path = session
            .workspace()
            .unwrap()
            .library_db()
            .latest(foilfern_core::workspace::ElementKind::Device, uuid)
            .unwrap()
            .unwrap();
        let fs = std::sync::Arc::new(TransactionalFileSystem::open_rw(&path).unwrap());
        let mut device = Device::open(TransactionalDirectory::new(fs.clone(), "")).unwrap();
        device
            .parts_mut()
            .get_mut(0)
            .unwrap()
            .set_mpn(foilfern_core::types::SimpleString::new("TEST-MANUAL").unwrap());
        device.save().unwrap();
        fs.save().unwrap();
    }
    server.reset().await;
    let acquired = part::acquire(&target, args(PartCache::Offline), provider.clone())
        .await
        .unwrap();
    let again = part::finish(&session, target.clone(), acquired).unwrap();
    assert_eq!(again.result["reused"], true);
    assert_eq!(again.result["device"]["uuid"], device);
    assert_eq!(
        again.result["add_component"]["selected_part"]["mpn"],
        "TEST-MANUAL"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    let invalid = part::acquire(
        &target,
        PartImportArgs {
            mpn: Some("TEST-123".into()),
            ..args(PartCache::Offline)
        },
        provider.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid.kind, ErrorKind::InvalidArgument);
    let mut changed = supplied;
    changed["result"]["dataStr"]["head"]["c_para"]["Manufacturer Part"] = json!("TEST-CHANGED");
    mount(&server, changed).await;
    let acquired = part::acquire(&target, args(PartCache::Refresh), provider.clone())
        .await
        .unwrap();
    let error = part::finish(&session, target.clone(), acquired).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        session
            .workspace()
            .unwrap()
            .library_db()
            .all(foilfern_core::workspace::ElementKind::Device, None, None)
            .unwrap()
            .len(),
        1
    );
    let error = part::acquire(
        &target,
        PartImportArgs {
            require_model: true,
            ..args(PartCache::Offline)
        },
        provider,
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
}

#[tokio::test]
#[ignore = "requires the live EasyEDA source and model endpoints"]
async fn c8734_imports_through_registry_with_step_and_replays_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let runner =
        foilfern_mcp::local::LocalRunner::new(foilfern_mcp::FoilfernMcp::new(Session::new()));
    let created = runner
        .call(
            "workspace_create",
            json!({"path":tmp.path().join("workspace")})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    assert_ne!(created.is_error, Some(true), "{created:?}");
    let preview = runner
        .call(
            "part_import",
            json!({"mpn":"STM32F103C8T6","require_model":true,"dry_run":true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    assert_ne!(preview.is_error, Some(true), "{preview:?}");
    assert_eq!(
        preview
            .content
            .iter()
            .filter(|content| content.as_image().is_some())
            .count(),
        2
    );
    if let Ok(directory) = std::env::var("FOILFERN_PART_PREVIEW_DIR") {
        use base64::Engine;
        std::fs::create_dir_all(&directory).unwrap();
        for (index, image) in preview
            .content
            .iter()
            .filter_map(|content| content.as_image())
            .enumerate()
        {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&image.data)
                .unwrap();
            std::fs::write(
                std::path::Path::new(&directory).join(format!("C8734-{index}.png")),
                bytes,
            )
            .unwrap();
        }
    }
    let install = preview.structured_content.unwrap()["result"]["install"]
        .as_object()
        .unwrap()
        .clone();
    let imported = runner.call("part_import", install).await.unwrap();
    assert_ne!(imported.is_error, Some(true), "{imported:?}");
    let envelope = imported.structured_content.unwrap();
    assert_eq!(
        envelope["result"]["device"]["pads"]
            .as_array()
            .unwrap()
            .len(),
        48
    );
    assert_eq!(envelope["result"]["model"]["available"], true);
    assert_eq!(
        envelope["result"]["add_component"]["selected_part"]["mpn"],
        "STM32F103C8T6"
    );
    let replay = runner
        .call(
            "part_import",
            json!({"lcsc":"C8734","cache":"offline","require_model":true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    assert_ne!(replay.is_error, Some(true), "{replay:?}");
    let replay = replay.structured_content.unwrap();
    assert_eq!(replay["result"]["reused"], true);
    assert_eq!(
        replay["result"]["device"]["uuid"],
        envelope["result"]["device"]["uuid"]
    );
    runner.close().await.unwrap();
}

#[tokio::test]
async fn acquired_part_handoff_selects_identity_without_design_documents() {
    use foilfern_core::fileio::{TransactionalDirectory, TransactionalFileSystem};
    use foilfern_core::library::{LibraryBaseElement, dev::Device};
    use foilfern_mcp::tools::{board_edit, output, schematic_edit, write};
    let tmp = tempfile::tempdir().unwrap();
    let mut session = Session::new();
    project::workspace_open(
        &mut session,
        serde_json::from_value(json!({"path":tmp.path().join("ws")})).unwrap(),
        true,
    )
    .unwrap();
    let target = part::target(&session).unwrap();
    let mock = MockServer::start().await;
    mount(&mock, source()).await;
    let provider = EasyEdaProvider::with_base(
        foilfern_network::NetworkAccessManager::new(foilfern_network::ClientInfo {
            app_version: "test".into(),
            git_revision: String::new(),
            file_format_version: foilfern_core::application::file_format_version(),
            locale: "en_US".into(),
        })
        .unwrap(),
        &mock.uri(),
    )
    .unwrap();
    let acquired = part::acquire(&target, args(PartCache::PreferCache), provider)
        .await
        .unwrap();
    let imported = part::finish(&session, target, acquired).unwrap();
    assert_eq!(
        imported.result["component"]["electrical_metadata"]["source_format"],
        "easyeda_std"
    );
    assert_eq!(
        imported.result["component"]["electrical_metadata"]["unspecified_pins"],
        2
    );
    let device = imported.result["device"]["uuid"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = project::project_create(
        &mut session,
        serde_json::from_value(
            json!({"name":"Procurement","directory":tmp.path().join("project")}),
        )
        .unwrap(),
    )
    .unwrap();
    let project_path = created.result["path"].as_str().unwrap().to_owned();
    // The import's advertised arguments are executable as-is, with only the
    // optional instance name added by the caller.
    let mut ready = imported.result["add_component"].clone();
    ready["designator"] = json!("U1");
    let added = schematic_edit::component_add(&mut session, serde_json::from_value(ready).unwrap())
        .unwrap();
    assert_eq!(added.result["electrical_metadata"]["status"], "recorded");
    assert_eq!(
        added.result["signals"][0]["source_pins"][0]["source_type"],
        "0"
    );
    assert!(!added.warnings.is_empty());
    let erc = output::erc_run(&mut session, Default::default()).unwrap();
    assert_eq!(erc.result["errors"], 0);
    assert_eq!(erc.result["warnings"], 0);
    assert_eq!(erc.outcome, foilfern_mcp::outcome::Outcome::Partial);
    assert!(!erc.warnings.is_empty());
    assert_eq!(erc.result["coverage"]["has_metadata_gaps"], true);
    // The warning says ERC itself was clean and names the affected parts.
    assert!(
        erc.warnings
            .iter()
            .any(|w| w.contains("partial only because coverage") && w.contains("U1")),
        "{:?}",
        erc.warnings
    );
    assert_eq!(
        erc.result["coverage"]["pin_role_compatibility_checked"],
        false
    );
    assert_eq!(erc.result["coverage"]["datasheet_verified"], false);
    assert_eq!(
        added.result["part_selection"]["selected"]["mpn"],
        "TEST-123"
    );
    assert_eq!(
        added.result["part_selection"]["selected"]["attributes"]["LCSC"],
        "C123"
    );
    write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert!(
        session
            .project()
            .unwrap()
            .project()
            .circuit()
            .component_instances()
            .is_empty()
    );
    write::undo_redo(&mut session, Default::default(), true).unwrap();
    // One library part needs no explicit selector and still selects purchasing data.
    let automatic = schematic_edit::component_add(
        &mut session,
        serde_json::from_value(json!({"part":device,"designator":"U2"})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        automatic.result["part_selection"]["selected"],
        added.result["part_selection"]["selected"]
    );
    // Another manufacturer with the same MPN must never be chosen arbitrarily.
    let path = session
        .workspace()
        .unwrap()
        .library_db()
        .latest(
            foilfern_core::workspace::ElementKind::Device,
            device.parse().unwrap(),
        )
        .unwrap()
        .unwrap();
    let fs = std::sync::Arc::new(TransactionalFileSystem::open_rw(&path).unwrap());
    let mut native = Device::open(TransactionalDirectory::new(fs.clone(), "")).unwrap();
    let mut alternative = native.parts().get(0).unwrap().clone();
    alternative.set_manufacturer(foilfern_core::types::SimpleString::new("Other maker").unwrap());
    native.parts_mut().push(alternative);
    native.save().unwrap();
    fs.save().unwrap();
    drop(native);
    drop(fs);
    let revision = session.project().unwrap().project().revision();
    let failed = schematic_edit::component_add(
        &mut session,
        serde_json::from_value(
            json!({"part":device,"designator":"U3","selected_part":{"mpn":"TEST-123"}}),
        )
        .unwrap(),
    )
    .unwrap_err();
    assert_eq!(failed.kind, ErrorKind::InvalidArgument);
    assert!(failed.message.contains("matches 2"));
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert!(
        session
            .project()
            .unwrap()
            .project()
            .circuit()
            .component_instance_by_name("U3")
            .is_none()
    );
    let ambiguous = schematic_edit::component_add(
        &mut session,
        serde_json::from_value(json!({"part":device,"designator":"U3"})).unwrap(),
    )
    .unwrap();
    assert!(ambiguous.result["part_selection"]["selected"].is_null());
    assert_eq!(
        ambiguous.result["part_selection"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!ambiguous.warnings.is_empty());
    schematic_edit::component_update(&mut session, serde_json::from_value(json!({"component":"U3","selected_part":{"mpn":"TEST-123","manufacturer":"Test maker"}})).unwrap()).unwrap();
    let before_value = session
        .project()
        .unwrap()
        .project()
        .circuit()
        .component_instance_by_name("U3")
        .unwrap()
        .1
        .value()
        .to_owned();
    let revision = session.project().unwrap().project().revision();
    let error = schematic_edit::component_update(
        &mut session,
        serde_json::from_value(
            json!({"component":"U3","value":"must roll back","selected_part":{"mpn":"missing"}}),
        )
        .unwrap(),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidArgument);
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert_eq!(
        session
            .project()
            .unwrap()
            .project()
            .circuit()
            .component_instance_by_name("U3")
            .unwrap()
            .1
            .value(),
        &before_value
    );
    // Placement and board BOM preserve the exact selected native part.
    board_edit::device_place(
        &mut session,
        serde_json::from_value(json!({"component":"U1","position":{"x":15,"y":15}})).unwrap(),
    )
    .unwrap();
    let bom = output::export_bom(
        &session,
        serde_json::from_value(json!({"additional_attributes":["LCSC[]"]})).unwrap(),
    )
    .unwrap();
    let csv = bom.result["csv"].as_str().unwrap();
    assert!(
        csv.contains("TEST-123") && csv.contains("Test maker") && csv.contains("C123"),
        "{csv}"
    );
    project::project_save(&mut session, serde_json::from_value(json!({})).unwrap()).unwrap();
    project::project_close(&mut session, serde_json::from_value(json!({})).unwrap()).unwrap();
    project::project_open(
        &mut session,
        serde_json::from_value(json!({"path":project_path})).unwrap(),
    )
    .unwrap();
    let bom = output::export_bom(
        &session,
        serde_json::from_value(json!({"additional_attributes":["LCSC[]"]})).unwrap(),
    )
    .unwrap();
    assert!(bom.result["csv"].as_str().unwrap().contains("C123"));
    let revision = session.project().unwrap().project().revision();
    let erc = output::erc_run(&mut session, Default::default()).unwrap();
    assert_eq!(erc.outcome, foilfern_mcp::outcome::Outcome::Partial);
    assert_eq!(
        erc.result["coverage"]["import_metadata"][0]["metadata"]["status"],
        "recorded"
    );
    assert_eq!(
        erc.result["coverage"]["import_metadata"][0]["metadata"]["unspecified_pins"],
        2
    );
    assert_eq!(session.project().unwrap().project().revision(), revision);
    assert!(!session.project().unwrap().has_unsaved_changes());
    let schematic = session.project().unwrap().project().schematics()[0]
        .name()
        .as_str()
        .to_owned();
    let preview = foilfern_mcp::tools::design::preview(
        &mut session,
        serde_json::from_value(json!({"version":1,"schematic":schematic})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        preview.result["erc"]["coverage"]["after"]["has_metadata_gaps"],
        true
    );
    assert_eq!(
        preview.result["erc"]["coverage"]["after"]["import_metadata"][0]["metadata"]["status"],
        "recorded"
    );
    assert!(!preview.warnings.is_empty());
}

async fn seeded_runner(root: &std::path::Path) -> foilfern_mcp::local::LocalRunner {
    seeded_runner_with(root, source()).await
}

async fn seeded_runner_with(
    root: &std::path::Path,
    source: Value,
) -> foilfern_mcp::local::LocalRunner {
    let model =
        crate::common::test_data_dir().join("unittests/librepcbcommon/OccModelTest/model.step");
    seeded_runner_with_model(root, source, std::fs::read(model).unwrap()).await
}

async fn seeded_runner_with_model(
    root: &std::path::Path,
    source: Value,
    model: Vec<u8>,
) -> foilfern_mcp::local::LocalRunner {
    let mut session = Session::new();
    project::workspace_open(
        &mut session,
        serde_json::from_value(json!({"path":root.join("ws")})).unwrap(),
        true,
    )
    .unwrap();
    let mock = MockServer::start().await;
    mount(&mock, source).await;
    Mock::given(path(format!("/qAxj6KHrDKw4blvCG8QJPs7Y/{MODEL}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(model))
        .mount(&mock)
        .await;
    let provider = EasyEdaProvider::with_base(
        foilfern_network::NetworkAccessManager::new(foilfern_network::ClientInfo {
            app_version: "test".into(),
            git_revision: String::new(),
            file_format_version: foilfern_core::application::file_format_version(),
            locale: "en_US".into(),
        })
        .unwrap(),
        &mock.uri(),
    )
    .unwrap();
    part::acquire(
        &part::target(&session).unwrap(),
        args(PartCache::PreferCache),
        provider,
    )
    .await
    .unwrap();
    foilfern_mcp::local::LocalRunner::new(foilfern_mcp::FoilfernMcp::new(session))
}

async fn invoke(runner: &foilfern_mcp::local::LocalRunner, tool: &str, args: Value) -> Value {
    runner
        .call(tool, args.as_object().unwrap().clone())
        .await
        .unwrap()
        .structured_content
        .unwrap()
}

#[tokio::test]
async fn batch_acquisition_deduplicates_and_keeps_failures_visible() {
    let tmp = tempfile::tempdir().unwrap();
    let runner = seeded_runner(tmp.path()).await;
    for parts in [
        json!([]),
        json!([{"lcsc":"C123","native":"X"}]),
        json!([{"lcsc":"C123","footprint":"X:Y"}]),
        json!([{"lcsc":"C123","manufacturer":"Test maker"}]),
        json!([{"kicad":"Test:CHILD","footprint":""}]),
        json!([{"lcsc":"C123","designator":"U1"},{"lcsc":"C123","designator":"U1"}]),
    ] {
        let error = invoke(
            &runner,
            "parts_acquire",
            json!({"cache":"offline","parts":parts}),
        )
        .await;
        assert_eq!(error["outcome"], "failed", "{error}");
    }
    let out = invoke(
        &runner,
        "parts_acquire",
        json!({"cache":"offline","parts":[
            {"lcsc":"C123","designator":"R1"},{"lcsc":"C404","designator":"R2"},
            {"lcsc":"C123","designator":"R3","value":"1k"},{"native":"TEST-123","designator":"R4"},
            {"kicad":"Missing:Test"},{"native":"missing"}
        ]}),
    )
    .await;
    assert_eq!(out["outcome"], "partial", "{out}");
    let result = &out["result"];
    assert_eq!(result["ready"], 3, "{out}");
    assert_eq!(result["unique"], 5);
    assert_eq!(result["parts"][0]["reused"], false);
    assert_eq!(result["parts"][1]["error"]["kind"], "not_found");
    assert_eq!(result["parts"][4]["outcome"], "failed");
    assert_eq!(result["parts"][5]["outcome"], "failed");
    assert_eq!(result["parts"][2]["add_component"]["value"], "1k");
    assert_eq!(result["parts"][0]["device"], result["parts"][3]["device"]);
    let brief = &result["warning_summary"]["incomplete_pin_roles"];
    assert_eq!(brief["rows"], json!([0, 2]), "{result}");
    let detailed = invoke(
        &runner,
        "parts_acquire",
        json!({"cache":"offline","warning_details":true,
        "parts":[{"lcsc":"C123"},{"lcsc":"C123"}]}),
    )
    .await;
    assert!(detailed["result"].get("warning_summary").is_none());
    assert!(
        detailed["result"]["parts"][0]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("metadata is incomplete"))
    );
    let additions = &result["add_components"];
    assert_eq!(additions.as_object().unwrap().len(), 3);
    assert_eq!(additions["R1"]["part"], additions["R4"]["part"]);
    assert_eq!(additions["R1"]["part"]["mpn"], "TEST-123");
    assert_eq!(additions["R3"]["value"], "1k");
    invoke(&runner, "project_create", json!({"name":"Batch"})).await;
    let preview = invoke(
        &runner,
        "design_preview",
        json!({"version":1,"schematic":"Main","add_components":additions}),
    )
    .await;
    let apply = invoke(
        &runner,
        "design_apply",
        json!({"preview":preview["result"]["preview"]}),
    )
    .await;
    assert_eq!(apply["outcome"], "complete", "{preview} {apply}");
    // The supplier source names no datasheet of its own, so the call says
    // which rows need a datasheet_url instead of extracting nothing.
    let docs = invoke(
        &runner,
        "parts_acquire",
        json!({"cache":"offline","docs":"extract","parts":[{"lcsc":"C123","designator":"R9"}]}),
    )
    .await;
    assert!(
        docs["warnings"].as_array().unwrap().iter().any(|w| w
            .as_str()
            .unwrap()
            .contains("No datasheet URL is known for TEST-123")),
        "{docs}"
    );
    runner.close().await.unwrap();
}

#[tokio::test]
async fn local_edits_are_reviewed_atomic_and_persist_across_supplier_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let runner = seeded_runner(tmp.path()).await;
    let request = json!({"lcsc":"C123","cache":"offline"});
    let imported = invoke(&runner, "part_import", request.clone()).await;
    let device = &imported["result"]["device"]["uuid"];
    let patch = json!({"device":device,"signals":{"A":{"role":"power","required":true}},
        "pads":{"1":{"width":2.5,"height":3.5,"rotation":90,"position":{"x":1.0,"y":0.0},
            "stop_mask":{"width":2.0,"height":3.0},"solder_paste":{"width":1.0,"height":2.0}},
            "2":{"solder_paste":-0.01}}});
    let preview = invoke(&runner, "library_edit_preview", patch.clone()).await;
    assert_eq!(preview["outcome"], "complete", "{preview}");
    assert_eq!(preview["result"]["changes"].as_array().unwrap().len(), 3);
    let unchanged = invoke(&runner, "library_element", json!({"uuid":device})).await;
    assert_eq!(
        unchanged["result"]["footprints"],
        imported["result"]["device"]["footprints"]
    );
    let mut invalid = patch.clone();
    invalid["pads"]["2"]["width"] = json!(-1);
    let bad = invoke(&runner, "library_edit_preview", invalid).await;
    assert_eq!(bad["outcome"], "failed");
    // A native positive paste offset contracts the aperture. A stop mask
    // offset has the opposite sign. Width 0.5 closes at 0.25 per side.
    for (field, closing, expanding) in [("solder_paste", 0.25, -0.25), ("stop_mask", -0.25, 0.25)] {
        let input = |offset: f64| json!({"device":device,"pads":{"1":{"width":0.5,"height":1.0,(field):offset}}});
        let closed = invoke(&runner, "library_edit_preview", input(closing)).await;
        assert_eq!(closed["outcome"], "failed", "{closed}");
        let open = invoke(&runner, "library_edit_preview", input(expanding)).await;
        assert_eq!(open["outcome"], "complete", "{open}");
    }
    assert!(preview["result"]["independent_aperture_artwork"].is_null());
    let apply = &preview["result"]["apply"];
    let mut tampered = apply.clone();
    tampered["edit"]["pads"]["1"]["width"] = json!(9);
    assert_eq!(
        invoke(&runner, "library_edit_apply", tampered).await["error"]["kind"],
        "conflict"
    );
    let saved = invoke(&runner, "library_edit_apply", apply.clone()).await;
    assert_eq!(saved["result"]["applied"], true, "{saved}");
    assert_eq!(
        invoke(&runner, "library_edit_apply", apply.clone()).await["error"]["kind"],
        "conflict"
    );
    let reopened = invoke(&runner, "part_import", request).await;
    assert_eq!(reopened["result"]["reused"], true, "{reopened}");
    let sig = &reopened["result"]["component"]["signals"][0];
    assert_eq!(sig["role"], "power");
    assert_eq!(sig["required"], true);
    let footprint = &reopened["result"]["device"]["footprints"][0];
    let pad = &footprint["pads"][0];
    assert_eq!(pad["width"], 2.5);
    assert_eq!(pad["height"], 3.5);
    assert_eq!(pad["stop_mask"], "off");
    assert_eq!(pad["solder_paste"], "off");
    assert_eq!(footprint["pads"][1]["solder_paste"], -0.01);
    let windows = footprint["mask_polygons"].as_array().unwrap();
    assert_eq!(windows.len(), 2);
    let mask = windows
        .iter()
        .find(|p| p["layer"] == "top_stop_mask")
        .unwrap();
    assert_eq!(mask["path"][0]["x"], -0.5);
    assert_eq!(mask["path"][0]["y"], -1.0);
    let repeat = invoke(&runner, "library_edit_preview", patch).await;
    assert_eq!(repeat["result"]["changes"], json!([]), "{repeat}");
    let preview = invoke(
        &runner,
        "library_edit_preview",
        json!({"device":device,"pads":{"1":{"stop_mask":"auto","solder_paste":"off"}}}),
    )
    .await;
    let undo = invoke(
        &runner,
        "library_edit_apply",
        preview["result"]["apply"].clone(),
    )
    .await;
    assert_eq!(undo["result"]["applied"], true);
    let read = invoke(&runner, "library_element", json!({"uuid":device})).await;
    assert_eq!(read["result"]["footprints"][0]["mask_polygons"], json!([]));
    runner.close().await.unwrap();
}

#[tokio::test]
async fn workspace_edits_leave_embedded_copies_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let runner = seeded_runner(tmp.path()).await;
    let imported = invoke(
        &runner,
        "part_import",
        json!({"lcsc":"C123","cache":"offline"}),
    )
    .await;
    let request =
        json!({"device":imported["result"]["device"]["uuid"],"signals":{"A":{"required":true}}});
    let before = invoke(&runner, "library_edit_preview", request.clone()).await;
    invoke(&runner, "project_create", json!({"name":"Embedded"})).await;
    let added = invoke(
        &runner,
        "component_add",
        imported["result"]["add_component"].clone(),
    )
    .await;
    let designator = &added["result"]["designator"];
    assert_eq!(
        invoke(
            &runner,
            "library_edit_apply",
            before["result"]["apply"].clone()
        )
        .await["error"]["kind"],
        "conflict"
    );
    let reviewed = invoke(&runner, "library_edit_preview", request).await;
    assert_eq!(reviewed["result"]["embedded_copy_unchanged"], true);
    let saved = invoke(
        &runner,
        "library_edit_apply",
        reviewed["result"]["apply"].clone(),
    )
    .await;
    assert_eq!(saved["result"]["applied"], true);
    let project = invoke(&runner, "component_get", json!({"component":designator})).await;
    assert_eq!(project["result"]["signals"][0]["required"], false);
    let replay = invoke(
        &runner,
        "part_import",
        json!({"lcsc":"C123","cache":"offline"}),
    )
    .await;
    assert_eq!(
        replay["result"]["component"]["signals"][0]["required"],
        true
    );
    runner.close().await.unwrap();
}

/// Previews a library edit and applies it.
async fn edit_library(runner: &foilfern_mcp::local::LocalRunner, edit: Value) -> Value {
    let preview = invoke(runner, "library_edit_preview", edit).await;
    assert!(preview["result"]["apply"].is_object(), "{preview}");
    invoke(
        runner,
        "library_edit_apply",
        preview["result"]["apply"].clone(),
    )
    .await
}

#[tokio::test]
async fn a_turned_model_is_found_and_corrected() {
    // A bar of 3 x 0.4 mm over both pads. The file has a box of 2 x 1 mm,
    // turned and moved in an assembly.
    let file = include_str!("../../../foilfern-step/tests/data/part-in-assembly.step");
    let bar = |line: &str| {
        if !line.contains("=CARTESIAN_POINT") {
            // The direction of the box in the assembly.
            return line
                .replace("#180=DIRECTION('',(0.0", "#180=DIRECTION('',(1.0")
                .replace("(1.000000,1.000000,", "(1.000000,0.000000,");
        }
        line.replace("(10.000000,20.000000,3.", "(0.000000,0.000000,0.")
            .replace("1.000000,", "1.500000,")
            .replace("0.500000,0", "0.200000,0")
    };
    let model: Vec<_> = file.lines().map(bar).collect();
    let mut raw = source();
    let node = json!({"attrs":{"uuid":MODEL,"title":"Body","c_origin":"200,200"}});
    raw["result"]["packageDetail"]["dataStr"]["shape"]
        .as_array_mut()
        .unwrap()
        .push(json!(format!("SVGNODE~{node}")));
    let tmp = tempfile::tempdir().unwrap();
    let model = model.join("\n").into_bytes();
    let runner = seeded_runner_with_model(tmp.path(), raw, model).await;
    let import = json!({"lcsc":"C123","cache":"offline"});
    let imported = invoke(&runner, "part_import", import).await;
    let device = imported["result"]["device"]["uuid"].clone();
    invoke(&runner, "project_create", json!({"name":"Models"})).await;
    let part = imported["result"]["add_component"].clone();
    let added = invoke(&runner, "component_add", part).await;
    let place = json!({"component":added["result"]["designator"],"position":{"x":20,"y":20}});
    invoke(&runner, "device_place", place).await;
    let review = async || {
        let review = invoke(&runner, "board_assembly_review", json!({})).await;
        (
            review["result"]["models"].clone(),
            review["warnings"].clone(),
        )
    };
    let clean = json!({"parts":1,"missing":[],"off_pads":[],"unreadable":[]});
    assert_eq!(review().await.0, clean);

    let wrong = json!({"device":device,"model":{"rotation":{"z":90}},"update_project":true});
    edit_library(&runner, wrong).await;
    let (models, warnings) = review().await;
    assert!(warnings.to_string().contains("seems to be turned"));
    assert_eq!(models["off_pads"], json!([]), "{models}");
    let row = &models["turned"][0];
    assert_eq!(row["designator"], added["result"]["designator"], "{models}");
    edit_library(&runner, row["library_edit_preview"].clone()).await;
    assert_eq!(review().await.0, clean);

    // The same with a model in the board, and turned as well.
    for turn in [0, 90] {
        let model = json!({"rotation":{"z":turn},"position":{"z":-0.7}});
        let wrong = json!({"device":device,"model":model,"update_project":true});
        edit_library(&runner, wrong).await;
        let (models, warnings) = review().await;
        assert!(warnings.to_string().contains("partly inside the board"));
        assert_eq!(models["sunk"][0]["depth_mm"], 0.7, "{models}");
        let row = if turn == 0 { "sunk" } else { "turned" };
        let fix = models[row][0]["library_edit_preview"].clone();
        edit_library(&runner, fix).await;
        assert_eq!(review().await.0, clean);
    }
}

#[tokio::test]
async fn a_model_beside_its_pads_is_found_and_corrected_in_library_and_project() {
    let mut raw = source();
    // 20.32 mm right of the pads, which the model covers at the origin.
    let node = json!({"attrs":{"uuid":MODEL,"title":"Body","c_origin":"280,200"}});
    raw["result"]["packageDetail"]["dataStr"]["shape"]
        .as_array_mut()
        .unwrap()
        .push(json!(format!("SVGNODE~{node}")));
    let tmp = tempfile::tempdir().unwrap();
    let runner = seeded_runner_with(tmp.path(), raw).await;
    let warned = |out: &Value, text: &str| {
        let warnings = out["warnings"].as_array().unwrap();
        assert!(
            warnings.iter().any(|w| w.as_str().unwrap().contains(text)),
            "{text}: {out}"
        );
    };
    let import = json!({"lcsc":"C123","cache":"offline"});
    let imported = invoke(&runner, "part_import", import.clone()).await;
    warned(
        &imported,
        "above 0 of 2 pads. It was moved to (0.000, 0.000) mm",
    );
    let placement = &imported["result"]["model"]["placement"];
    assert_eq!(placement["moved_from_supplier_position"], true);
    assert_eq!(placement["pads_with_model"], 2);
    let device = imported["result"]["device"]["uuid"].clone();
    invoke(&runner, "project_create", json!({"name":"Models"})).await;
    let added = invoke(
        &runner,
        "component_add",
        imported["result"]["add_component"].clone(),
    )
    .await;
    let name = &added["result"]["designator"];
    invoke(
        &runner,
        "device_place",
        json!({"component":name,"position":{"x":20,"y":20}}),
    )
    .await;
    let review = invoke(&runner, "board_assembly_review", json!({})).await;
    assert_eq!(
        review["result"]["models"],
        json!({"parts":1,"missing":[],"off_pads":[],"unreadable":[]})
    );

    // A part from before this check still has the supplier's position.
    let wrong = json!({"device":device,"model":{"position":{"x":20.32}},"update_project":true});
    let saved = edit_library(&runner, wrong).await;
    assert_eq!(saved["result"]["applied"], true, "{saved}");
    assert_eq!(saved["result"]["project_files_updated"], 1, "{saved}");
    let change = &saved["result"]["changes"][0];
    assert_eq!(change["before"]["pads_with_model"], 2);
    assert_eq!(change["after"]["pads_with_model"], 0);
    let review = invoke(&runner, "board_assembly_review", json!({})).await;
    warned(&review, "(0 of 2 pads)");
    let row = &review["result"]["models"]["off_pads"][0];
    assert_eq!(row["designator"], *name);
    let again = invoke(&runner, "part_import", import.clone()).await;
    assert_eq!(again["result"]["reused"], true);
    warned(&again, "The library part still uses it.");
    assert_eq!(
        again["result"]["model"]["placement"]["library_edit_preview"],
        json!({"device":device,"model":{"on_pads":true}})
    );

    // The review names the call which corrects library and project.
    let fixed = edit_library(&runner, row["library_edit_preview"].clone()).await;
    assert_eq!(fixed["result"]["project_files_updated"], 1, "{fixed}");
    let clean = invoke(&runner, "board_assembly_review", json!({})).await;
    assert_eq!(clean["result"]["models"]["off_pads"], json!([]), "{clean}");
    let nothing = invoke(
        &runner,
        "library_edit_preview",
        json!({"device":device,"model":{"on_pads":true}}),
    )
    .await;
    assert_eq!(nothing["result"]["changes"], json!([]));

    // The update of the project is one undo step.
    invoke(&runner, "undo", json!({})).await;
    let undone = invoke(&runner, "board_assembly_review", json!({})).await;
    assert_eq!(
        undone["result"]["models"]["off_pads"][0]["pads_with_model"],
        0
    );
    // Without an edit, the project takes over the library version.
    let taken = edit_library(&runner, json!({"device":device,"update_project":true})).await;
    assert_eq!(taken["result"]["changes"], json!([]));
    assert_eq!(taken["result"]["project_files_updated"], 1, "{taken}");
    // A changed project needs a new preview.
    let stale = invoke(
        &runner,
        "library_edit_preview",
        json!({"device":device,"model":{"position":{"z":1}},"update_project":true}),
    )
    .await;
    invoke(&runner, "undo", json!({})).await;
    let refused = invoke(
        &runner,
        "library_edit_apply",
        stale["result"]["apply"].clone(),
    )
    .await;
    assert_eq!(refused["error"]["kind"], "conflict", "{refused}");

    // Chips are listed until they have a marking.
    let chip = json!({"component":name,"designator":"U7"});
    invoke(&runner, "component_update", chip).await;
    let unmarked = |review: &Value| review["result"]["models"]["unmarked"].clone();
    let review = invoke(&runner, "board_assembly_review", json!({})).await;
    assert_eq!(
        unmarked(&review)["designators"],
        json!(["U7"]),
        "{}",
        review["result"]["models"]
    );
    let marked = json!({"component":"U7","attributes":{"MARKING":"TEST|123"}});
    invoke(&runner, "component_update", marked).await;
    let review = invoke(&runner, "board_assembly_review", json!({})).await;
    assert_eq!(unmarked(&review), Value::Null);
    runner.close().await.unwrap();
}

#[tokio::test]
async fn boards_name_their_parts_without_a_3d_model() {
    let tmp = tempfile::tempdir().unwrap();
    let runner = seeded_runner(tmp.path()).await;
    let imported = invoke(
        &runner,
        "part_import",
        json!({"lcsc":"C123","cache":"offline"}),
    )
    .await;
    assert_eq!(imported["result"]["model"]["placement"], Value::Null);
    let no_project = json!({"device":imported["result"]["device"]["uuid"],"update_project":true});
    let refused = invoke(&runner, "library_edit_preview", no_project).await;
    assert_eq!(refused["error"]["kind"], "invalid_argument", "{refused}");
    invoke(&runner, "project_create", json!({"name":"Bare"})).await;
    let added = invoke(
        &runner,
        "component_add",
        imported["result"]["add_component"].clone(),
    )
    .await;
    let name = &added["result"]["designator"];
    invoke(
        &runner,
        "device_place",
        json!({"component":name,"position":{"x":20,"y":20}}),
    )
    .await;
    let review = invoke(&runner, "board_assembly_review", json!({})).await;
    assert_eq!(review["result"]["models"]["missing"], json!([name]));
    assert_eq!(
        review["warnings"][0],
        format!(
            "No 3D model: {}. 3D views and STEP exports show bare pads there.",
            name.as_str().unwrap()
        )
    );
    runner.close().await.unwrap();
}

#[tokio::test]
async fn validation_replays_independent_evidence_and_reviews_rotated_copper() {
    let tmp = tempfile::tempdir().unwrap();
    let runner = seeded_runner(tmp.path()).await;
    let imported = invoke(
        &runner,
        "part_import",
        json!({"lcsc":"C123","cache":"offline"}),
    )
    .await;
    let device = &imported["result"]["device"]["uuid"];
    let root = tmp.path().join("board");
    super::docs::pdf(&root, "vendor", 2);
    std::fs::create_dir(root.join("docs/ocr")).unwrap();
    std::fs::write(
        root.join("docs/ocr/vendor.md"),
        "# Page 1\nPin table\n# Page 2\nDrawing",
    )
    .unwrap();
    let synced = invoke(
        &runner,
        "docs_sync",
        json!({"directory":root,"documents":[
        {"id":"vendor","pdf":"datasheets/vendor.pdf","parts":["TEST-123"]}]}),
    )
    .await;
    assert_eq!(synced["outcome"], "complete", "{synced}");
    let base = json!({"directory":root,"device":device});
    let need = invoke(&runner, "part_validate", base.clone()).await;
    assert_eq!(need["result"]["status"], "needs_reference", "{need}");
    let hit = invoke(
        &runner,
        "docs_query",
        json!({"directory":root,"document":"vendor","pages":[2]}),
    )
    .await;
    let sha = &hit["result"]["hits"][0]["sha256"];
    assert_eq!(need["result"]["documents"][0]["sha256"], *sha);
    let mut args = base.clone();
    args["reference"] = json!({"document":"vendor","sha256":sha,"variant":"test","mpn":"TEST-123",
        "pin_pages":[1],"pins":{"1":"A","2":"B"},
        "land_pattern":{"page":2,"rotation_deg":-90,"tolerance_mm":0.001,
            "pads":{"1":[0.0,1.0,0.8,0.4],"2":[0.0,-1.0,0.8,0.4]}}});
    for (field, bad) in [
        ("pin_pages", json!([3])),
        ("mpn", json!("TEST-123.A")),
        ("sha256", json!("invalid")),
    ] {
        let mut wrong = args.clone();
        wrong["reference"][field] = bad;
        let denied = invoke(&runner, "part_validate", wrong).await;
        assert_eq!(denied["outcome"], "failed", "{denied}");
    }
    let mut wrong = args.clone();
    wrong["reference"]["pins"]["1"] = json!("B");
    let result = invoke(&runner, "part_validate", wrong).await;
    assert_eq!(
        result["result"]["differences"][0]["kind"], "signal",
        "{result}"
    );
    assert!(result["result"]["library_edit_preview"].is_null());
    let mut partial = args.clone();
    partial["reference"]["land_pattern"] = Value::Null;
    let report = invoke(&runner, "part_validate", partial).await;
    assert_eq!(report["result"]["status"], "incomplete", "{report}");
    assert!(
        !root
            .join("docs")
            .join(need["result"]["reference_path"].as_str().unwrap())
            .exists()
    );
    args["save_reference"] = json!(true);
    let check = invoke(&runner, "part_validate", args.clone()).await;
    assert_eq!(check["result"]["status"], "differences", "{check}");
    assert_eq!(check["result"]["pins"]["matched"], 2);
    let preview = &check["result"]["library_edit_preview"];
    assert_eq!(preview["pads"]["1"]["position"]["x"], -1.0, "{preview}");
    assert_eq!(preview["pads"]["1"]["width"], 0.4);
    let reviewed = invoke(&runner, "library_edit_preview", preview.clone()).await;
    assert_eq!(reviewed["result"]["changes"].as_array().unwrap().len(), 2);
    let replay = invoke(&runner, "part_validate", base.clone()).await;
    assert_eq!(check, replay);
    args["reference"]["notes"] = json!("Another interpretation");
    assert_eq!(
        invoke(&runner, "part_validate", args).await["error"]["kind"],
        "conflict"
    );
    let applied = invoke(
        &runner,
        "library_edit_apply",
        reviewed["result"]["apply"].clone(),
    )
    .await;
    assert_eq!(applied["result"]["applied"], true, "{applied}");
    let final_check = invoke(&runner, "part_validate", base.clone()).await;
    assert_eq!(
        final_check["result"]["status"], "matches_reference",
        "{final_check}"
    );
    assert_eq!(final_check["outcome"], "complete");
    super::docs::pdf(&root, "vendor", 3);
    assert_eq!(
        invoke(&runner, "part_validate", base).await["error"]["kind"],
        "conflict"
    );
}
