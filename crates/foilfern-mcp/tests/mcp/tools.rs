//! In-process tests of the tool implementations on a session (no MCP
//! transport), using the upstream test data.

use std::path::Path;

use foilfern_mcp::tools::circuit::{self, ComponentGetArgs, NetListArgs};
use foilfern_mcp::tools::layout::{self, BoardGetArgs, SchematicGetArgs};
use foilfern_mcp::tools::library::{self, LibKind, LibraryElementArgs, LibrarySearchArgs};
use foilfern_mcp::tools::mutation::{self, MutationApplyArgs, MutationSchemaArgs};
use foilfern_mcp::tools::output::{
    self, ErcArgs, ExportBomArgs, ExportFabricationArgs, ExportNetlistArgs, ExportPickPlaceArgs,
    RenderArgs, RenderTarget, SideArg,
};
use foilfern_mcp::tools::project::{
    self, ProjectCloseArgs, ProjectCreateArgs, ProjectOpenArgs, ProjectSaveArgs, WorkspacePathArgs,
};
use foilfern_mcp::{ErrorKind, Session, resolve};
use serde_json::{Value, json};

fn open_project(dir: &Path, name: &str) -> (Session, std::path::PathBuf) {
    let lpp = crate::common::copy_test_project(name, dir);
    let mut session = Session::new();
    project::project_open(
        &mut session,
        ProjectOpenArgs {
            path: lpp.to_string_lossy().into_owned(),
        },
    )
    .unwrap();
    (session, lpp)
}

fn names(list: &Value, key: &str) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|v| v[key].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn render_inspects_one_copper_layer_without_changing_visible_layers() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut session, _) = open_project(tmp.path(), "DRC");
    let revision = session.project().unwrap().project().revision();
    // At (12.7, 17.4625) checkVias has a buried via from in1 to in2.
    let request = json!({
        "board":"checkVias", "width":200, "height":200,
        "image_region":{"min":{"x":12.2,"y":16.9625},"max":{"x":13.2,"y":17.9625}}
    });
    let render = |args: Value| output::render(&session, serde_json::from_value(args).unwrap());
    let default = render(request.clone()).unwrap();
    assert_eq!(
        default.result["images"][0]["layer_selection"],
        "board_visible_layers"
    );
    let mut with_values = request.clone();
    with_values["show_values"] = json!(true);
    let shown = render(with_values).unwrap();
    assert_eq!(
        shown.result["images"][0]["value_layers"],
        json!(["top_values", "bot_values"])
    );
    assert!(render(json!({"target":"schematic","show_values":true})).is_err());
    assert!(render(json!({"board":"checkVias","copper_layer":"top","show_values":true})).is_err());
    for (layer, canonical, has_ring) in [
        ("top", "top_cu", false),
        ("inner1", "in1_cu", true),
        ("in2_cu", "in2_cu", true),
        ("bot_cu", "bot_cu", false),
    ] {
        let mut args = request.clone();
        args["copper_layer"] = json!(layer);
        let out = render(args).unwrap();
        let metadata = &out.result["images"][0];
        assert_eq!(metadata["layer_selection"], "single_copper_layer");
        assert_eq!(metadata["copper_layer"], canonical);
        assert_eq!(metadata["view_from"], "top");
        let image = image::load_from_memory(&out.images[0]).unwrap().to_rgb8();
        let bg = image.get_pixel(1, 1);
        assert_eq!(image.get_pixel(100, 100), bg, "center must be unpainted");
        assert_eq!(image.get_pixel(150, 100) != bg, has_ring, "{layer}");
        if !has_ring {
            assert!(image.pixels().all(|p| p == bg), "{layer}");
        }
    }
    for bad in [
        json!({"copper_layer":"in3_cu","board":"checkVias"}),
        json!({"copper_layer":"top_names"}),
        json!({"copper_layer":"top","side":"both"}),
        json!({"copper_layer":"top","target":"schematic"}),
        json!({"copper_layer":"top","schematic":"0"}),
    ] {
        assert_eq!(render(bad).unwrap_err().kind, ErrorKind::InvalidArgument);
    }
    assert_eq!(render(request.clone()).unwrap().images, default.images);
    assert_eq!(session.project().unwrap().project().revision(), revision);

    // Cover the buried via with solid copper on the top only. Its hidden
    // drill must not erase the middle of the square in the top view.
    foilfern_mcp::tools::board_edit::board_polygon_add(
        &mut session,
        serde_json::from_value(json!({
            "board":"checkVias", "layer":"top_cu", "filled":true,
            "vertices":[{"x":12.3,"y":17.06},{"x":13.1,"y":17.06},
                        {"x":13.1,"y":17.86},{"x":12.3,"y":17.86}]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut args = request;
    args["copper_layer"] = json!("top_cu");
    let out = output::render(&session, serde_json::from_value(args).unwrap()).unwrap();
    let image = image::load_from_memory(&out.images[0]).unwrap().to_rgb8();
    assert_ne!(image.get_pixel(100, 100), image.get_pixel(1, 1));
    assert_eq!(image.get_pixel(100, 100), image.get_pixel(150, 100));
}

#[test]
fn default_plane_copies_the_native_contour_and_fill_respects_cutouts() {
    use foilfern_mcp::tools::{board_edit, design};
    let tmp = tempfile::tempdir().unwrap();
    let mut session = Session::new();
    project::workspace_open(
        &mut session,
        serde_json::from_value(json!({"path":tmp.path().join("workspace")})).unwrap(),
        true,
    )
    .unwrap();
    project::project_create(
        &mut session,
        serde_json::from_value(json!({"name":"Contour plane"})).unwrap(),
    )
    .unwrap();
    let net = design::preview(
        &mut session,
        serde_json::from_value(
            json!({"version":1,"schematic":"Main","create_schematic":true,"add_nets":["GND"]}),
        )
        .unwrap(),
    )
    .unwrap();
    design::apply(
        &mut session,
        serde_json::from_value(json!({"preview":net.result["preview"]})).unwrap(),
    )
    .unwrap();
    board_edit::board_set_outline(&mut session,serde_json::from_value(json!({"polygon":[
        {"x":0,"y":0},{"x":30,"y":0},{"x":30,"y":10},{"x":10,"y":10},{"x":10,"y":30},{"x":0,"y":30}
    ]})).unwrap()).unwrap();
    board_edit::board_polygon_add(
        &mut session,
        serde_json::from_value(json!({"layer":"brd_cutouts","vertices":[
            {"x":3,"y":13},{"x":7,"y":13},{"x":7,"y":17},{"x":3,"y":17}
        ]}))
        .unwrap(),
    )
    .unwrap();
    let outline = layout::board_get(&session, Default::default())
        .unwrap()
        .result["outlines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outline| outline["layer"] == "brd_outlines")
        .unwrap()["path"]
        .clone();
    let plane = board_edit::plane_add(
        &mut session,
        serde_json::from_value(json!({"net":"GND","keep_islands":true})).unwrap(),
    )
    .unwrap();
    assert_eq!(plane.result["outline"], outline);
    for (x, y, filled) in [(5, 5, true), (20, 20, false), (5, 15, false)] {
        let job = board_edit::prepare_plane_diagnostic(
            &session,
            serde_json::from_value(json!({"plane":plane.result["uuid"],"probe":{"x":x,"y":y}}))
                .unwrap(),
        )
        .unwrap();
        let report = board_edit::run_plane_diagnostic(job).unwrap();
        assert_eq!(
            report.result["probe"]["status"].is_string(),
            filled,
            "{report:?}"
        );
    }
    // The automatic editor drawing gesture keeps its upstream behavior;
    // this MCP default copies arcs exactly instead of making a bounding box.
    board_edit::board_set_outline(
        &mut session,
        serde_json::from_value(json!({"width":20,"height":15,"corner_radius":2})).unwrap(),
    )
    .unwrap();
    let outline = layout::board_get(&session, Default::default())
        .unwrap()
        .result["outlines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outline| outline["layer"] == "brd_outlines")
        .unwrap()["path"]
        .clone();
    let plane = board_edit::plane_add(
        &mut session,
        serde_json::from_value(json!({"net":"GND"})).unwrap(),
    )
    .unwrap();
    assert_eq!(plane.result["outline"], outline);
    assert!(
        outline
            .as_array()
            .unwrap()
            .iter()
            .any(|vertex| vertex["arc_deg"].as_f64().is_some_and(|angle| angle != 0.0))
    );
}

#[test]
fn board_legend_addresses_instances_and_reports_transformed_ink_bounds() {
    use foilfern_mcp::tools::{board_edit, schematic_edit};
    let tmp = tempfile::tempdir().unwrap();
    let mut session = Session::new();
    let ws = project::workspace_open(
        &mut session,
        serde_json::from_value(json!({
            "path":tmp.path().join("workspace")
        }))
        .unwrap(),
        true,
    )
    .unwrap();
    crate::common::install_populated_library(Path::new(
        ws.result["libraries_path"].as_str().unwrap(),
    ));
    library::library_rescan(&session).unwrap();
    project::project_create(
        &mut session,
        serde_json::from_value(json!({"name":"Legend bounds"})).unwrap(),
    )
    .unwrap();
    for (name, side) in [("R1", "top"), ("R2", "bottom")] {
        schematic_edit::component_add(
            &mut session,
            serde_json::from_value(json!({"part":"R-0805","designator":name,"value":"10k"}))
                .unwrap(),
        )
        .unwrap();
        board_edit::device_place(
            &mut session,
            serde_json::from_value(
                json!({"component":name,"position":{"x":12,"y":34},"rotation":90,"side":side}),
            )
            .unwrap(),
        )
        .unwrap();
    }
    let list = |session: &Session| {
        board_edit::board_legend_list(session, serde_json::from_value(json!({})).unwrap())
            .unwrap()
            .result["texts"]
            .as_array()
            .unwrap()
            .clone()
    };
    let before = list(&session);
    let first = before
        .iter()
        .find(|v| v["component"] == "R1" && v["rendered_text"] == "R1")
        .unwrap();
    let second = before
        .iter()
        .find(|v| v["component"] == "R2" && v["uuid"] == first["uuid"])
        .unwrap();
    assert_ne!(first["target"], second["target"]);
    assert_ne!(first["component_uuid"], second["component_uuid"]);
    assert!(first["bbox"]["min"]["x"].is_number());
    let pos = &first["position"];
    let board_before = session.project().unwrap().project().boards()[0].clone();
    let moved = board_edit::board_text_move(&mut session, serde_json::from_value(json!({
        "target":first["target"],"position":{"x":pos["x"].as_f64().unwrap()+7.0,"y":pos["y"].as_f64().unwrap()-3.0}
    })).unwrap()).unwrap();
    assert_eq!(
        moved.result["edit"]["before"]["position"],
        first["position"]
    );
    assert_eq!(
        moved.result["edit"]["after"]["position"],
        moved.result["position"]
    );
    assert_eq!(moved.result["edit"]["target"], first["target"]);
    assert_eq!(moved.result["edit"]["component"], "R1");
    assert_eq!(moved.result["edit"]["changed"], true);
    assert_eq!(
        moved.result["changes"][0]["Board"]["change"]["DeviceTextsChanged"]["texts"],
        json!([first["uuid"]])
    );
    let board_after = &session.project().unwrap().project().boards()[0];
    assert_eq!(board_after.net_segments(), board_before.net_segments());
    for (id, old) in board_before.devices() {
        let mut after = board_after.device(*id).unwrap().clone();
        for text in old.stroke_texts().values() {
            after.insert_stroke_text(text.clone());
        }
        assert_eq!(&after, old);
    }
    for (axis, delta) in [("x", 7.0), ("y", -3.0)] {
        for edge in ["min", "max"] {
            assert!(
                (moved.result["bbox"][edge][axis].as_f64().unwrap()
                    - first["bbox"][edge][axis].as_f64().unwrap()
                    - delta)
                    .abs()
                    < 1e-8
            );
        }
    }
    assert_eq!(
        list(&session)
            .iter()
            .find(|v| v["target"] == second["target"])
            .unwrap(),
        second
    );
    assert!(
        board_edit::board_text_move(
            &mut session,
            serde_json::from_value(json!({
                "target":first["target"],"uuid":first["uuid"],"position":{"x":0,"y":0}
            }))
            .unwrap()
        )
        .is_err()
    );
    foilfern_mcp::tools::write::undo_redo(&mut session, Default::default(), false).unwrap();
    assert_eq!(list(&session), before);
    foilfern_mcp::tools::write::undo_redo(&mut session, Default::default(), true).unwrap();
    let after_redo = list(&session);
    let restored = after_redo
        .iter()
        .find(|v| v["target"] == first["target"])
        .unwrap();
    for (key, value) in restored.as_object().unwrap() {
        assert_eq!(&moved.result[key], value);
    }
    // Legacy scoped calls remain supported, including mirrored text.
    let legacy = board_edit::board_text_move(
        &mut session,
        serde_json::from_value(json!({
            "uuid":second["uuid"],"component":"R2","position":second["position"]
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(legacy.result["bbox"], second["bbox"]);
    assert_eq!(legacy.result["edit"]["changed"], false);
    assert_eq!(legacy.result["change_count"], 0);

    board_edit::board_set_outline(
        &mut session,
        serde_json::from_value(json!({"width":60.0,"height":60.0})).unwrap(),
    )
    .unwrap();
    let audit = |s: &Session| {
        board_edit::board_legend_list(
            s,
            serde_json::from_value(json!({"include_values":true})).unwrap(),
        )
        .unwrap()
        .result["texts"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert!(
        list(&session)
            .iter()
            .all(|t| t["printed"] == true && t["outside_board"] == false)
    );
    let values = audit(&session);
    let value = values.iter().find(|t| t["printed"] == false).unwrap();
    assert!(matches!(
        value["layer"].as_str(),
        Some("top_values" | "bot_values")
    ));
    assert!(
        !list(&session)
            .iter()
            .any(|t| t["target"] == value["target"])
    );
    let render = |show_values| {
        output::render(
            &session,
            output::RenderArgs {
                target: Some(output::RenderTarget::Board),
                show_values,
                width: Some(520),
                height: Some(520),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let default = render(None);
    assert_eq!(default.result["images"][0]["value_layers"], json!([]));
    assert!(default.images == render(Some(false)).images);
    assert!(default.images != render(Some(true)).images);
    let off_board = board_edit::board_text_move(
        &mut session,
        serde_json::from_value(json!({"target": first["target"], "position":{"x":-4.0,"y":12.0}}))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(off_board.result["outside_board"], true);
    assert_eq!(off_board.result["printed"], true);
    let outside = list(&session)
        .into_iter()
        .filter(|t| t["outside_board"] == true)
        .map(|t| t["target"].clone())
        .collect::<Vec<_>>();
    assert_eq!(outside, vec![first["target"].clone()]);
    let checked = output::drc_run(&mut session, Default::default()).unwrap();
    assert_eq!(checked.result["legend_outside_board"], json!(outside));
    assert!(
        checked
            .warnings
            .iter()
            .any(|s| s.contains("legend_outside_board"))
    );
    assert!(
        !checked.result["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["kind"] == "legend_outside_board")
    );
    let same = output::drc_run(&mut session, Default::default()).unwrap();
    assert_eq!(checked.result, same.result);
}

#[test]
fn erc_diagnostics_resolve_hidden_pins_without_changing_native_approvals() {
    use foilfern_core::project::circuit::NetSignal;
    use foilfern_core::project::erc::{ErcMessageKind, run_erc};
    use foilfern_core::project::{Mutation, NetSignalId};
    use foilfern_core::types::Uuid;
    use foilfern_mcp::tools::{board_edit, schematic_edit};
    let tmp = tempfile::tempdir().unwrap();
    let mut session = Session::new();
    let ws = project::workspace_open(
        &mut session,
        serde_json::from_value(json!({"path":tmp.path().join("workspace")})).unwrap(),
        true,
    )
    .unwrap();
    crate::common::install_populated_library(Path::new(
        ws.result["libraries_path"].as_str().unwrap(),
    ));
    library::library_rescan(&session).unwrap();
    project::project_create(
        &mut session,
        serde_json::from_value(json!({"name":"ERC subjects"})).unwrap(),
    )
    .unwrap();
    schematic_edit::component_add(
        &mut session,
        serde_json::from_value(json!({"part":"R-0805","designator":"R1"})).unwrap(),
    )
    .unwrap();
    board_edit::device_place(
        &mut session,
        serde_json::from_value(json!({"component":"R1","position":{"x":10,"y":10}})).unwrap(),
    )
    .unwrap();
    let p = session.project().unwrap().project();
    let schematic = &p.schematics()[0];
    let symbol = schematic.symbols().values().next().unwrap();
    let pins = symbol.pins(p.view()).unwrap();
    let pin = pins
        .iter()
        .find(|p| p.name().is_empty())
        .expect("resistor pin label is hidden");
    let (signal, pin_id, symbol_id, schematic_id, signal_name) = (
        pin.signal(),
        pin.uuid(),
        symbol.id(),
        schematic.id(),
        pin.lib_signal().name().as_str().to_owned(),
    );
    let net = NetSignal::new(
        Uuid::new_random(),
        *p.circuit().net_classes().keys().next().unwrap(),
        "TEST".parse().unwrap(),
        false,
    );
    let net_id = NetSignalId(net.uuid());
    session
        .project_mut()
        .unwrap()
        .editor
        .execute_atomic("Connect hidden pin", |tx| -> foilfern_editor::Result<()> {
            tx.apply(Mutation::AddNetSignal(net))?;
            tx.apply(Mutation::SetComponentSignalNet {
                signal,
                net: Some(net_id),
            })?;
            Ok(())
        })
        .unwrap();
    let kind = ErcMessageKind::ConnectedPinWithoutWire {
        schematic: schematic_id,
        symbol: symbol_id,
        pin: pin_id,
    };
    let messages = run_erc(session.project().unwrap().project());
    let canonical = messages.iter().find(|m| m.kind() == kind).unwrap();
    assert_eq!(
        canonical.message().message(),
        "Connected pin without wire: 'R1:'"
    );
    let approval = canonical.approval().clone();
    let output = output::erc_run(&mut session, Default::default()).unwrap();
    let message = output.result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["objects"][0]["pin"] == json!(pin_id))
        .unwrap();
    assert_eq!(message["canonical_message"], canonical.message().message());
    assert_eq!(
        message["message"],
        format!("Connected pin without wire: 'R1:{signal_name}'")
    );
    let object = &message["objects"][0];
    assert_eq!(object["designator"], "R1");
    assert_eq!(object["component"], json!(signal.component));
    assert_eq!(object["signal"], json!(signal.signal));
    assert_eq!(object["signal_name"], signal_name);
    assert_eq!(object["net_name"], "TEST");
    assert!(!object["pads"].as_array().unwrap().is_empty());
    session
        .project_mut()
        .unwrap()
        .editor
        .execute_atomic("Approve pin", |tx| -> foilfern_editor::Result<()> {
            tx.apply(Mutation::SetErcApproval {
                approval: approval.clone(),
                approved: true,
            })?;
            Ok(())
        })
        .unwrap();
    project::project_save(&mut session, Default::default()).unwrap();
    let path = session.project().unwrap().file_path();
    project::project_close(&mut session, Default::default()).unwrap();
    project::project_open(&mut session, ProjectOpenArgs { path }).unwrap();
    let output = output::erc_run(
        &mut session,
        ErcArgs {
            include_approved: true,
        },
    )
    .unwrap();
    let message = output.result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["objects"][0]["pin"] == json!(pin_id))
        .unwrap();
    assert_eq!(message["approved"], true);
    assert!(
        session
            .project()
            .unwrap()
            .project()
            .erc_approvals()
            .contains(&approval)
    );
}

#[test]
fn declared_connector_axes_follow_rotation_mirroring_and_instance_overrides() {
    use foilfern_core::attribute::{Attribute, AttributeKey, AttributeType};
    use foilfern_core::fileio::{TransactionalDirectory, TransactionalFileSystem};
    use foilfern_core::library::{LibraryBaseElement, dev::Device};
    use foilfern_mcp::tools::{board_edit, schematic_edit};
    let temporary = tempfile::tempdir().unwrap();
    let mut session = Session::new();
    project::workspace_open(
        &mut session,
        WorkspacePathArgs {
            path: temporary
                .path()
                .join("workspace")
                .to_string_lossy()
                .into_owned(),
        },
        true,
    )
    .unwrap();
    let root = session
        .workspace()
        .unwrap()
        .libraries_path()
        .as_path()
        .to_owned();
    crate::common::install_populated_library(&root);
    library::library_rescan(&session).unwrap();
    let part = library::library_search(
        &session,
        LibrarySearchArgs {
            query: "R-0805".into(),
            kind: Some(LibKind::Device),
            exact: true,
            limit: None,
        },
    )
    .unwrap();
    let uuid = part.result["elements"][0]["uuid"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    {
        let path = session
            .workspace()
            .unwrap()
            .library_db()
            .latest(foilfern_core::workspace::ElementKind::Device, uuid)
            .unwrap()
            .unwrap();
        let fs = std::sync::Arc::new(TransactionalFileSystem::open_rw(&path).unwrap());
        let mut device = Device::open(TransactionalDirectory::new(fs.clone(), "")).unwrap();
        device.attributes_mut().push(
            Attribute::new(
                AttributeKey::new("FOILFERN_CONNECTOR_MATING_DIRECTION").unwrap(),
                AttributeType::String,
                "+x",
                None,
            )
            .unwrap(),
        );
        device.save().unwrap();
        fs.save().unwrap();
    }
    library::library_rescan(&session).unwrap();
    project::project_create(
        &mut session,
        serde_json::from_value(json!({"name":"Declared connector axes"})).unwrap(),
    )
    .unwrap();
    for (name, side, expected) in [
        ("R1", "top", json!({"x":0.0,"y":1.0})),
        ("R2", "bottom", json!({"x":0.0,"y":-1.0})),
    ] {
        schematic_edit::component_add(
            &mut session,
            serde_json::from_value(json!({"part":"R-0805","designator":name})).unwrap(),
        )
        .unwrap();
        let output = board_edit::device_place(
            &mut session,
            serde_json::from_value(
                json!({"component":name,"position":{"x":12,"y":34},"rotation":90,"side":side}),
            )
            .unwrap(),
        )
        .unwrap();
        // Read through board_get as well as the placement reply; direction
        // vectors must not accidentally include the device translation.
        let board = layout::board_get(
            &session,
            BoardGetArgs {
                board: None,
                include_pads: Some(false),
            },
        )
        .unwrap();
        let device = board.result["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|device| device["designator"] == name)
            .unwrap();
        assert_eq!(
            device["connector_orientation"]["board_vector"], expected,
            "{output:?}"
        );
        assert_eq!(
            device["connector_orientation"]["source"],
            "device_attribute"
        );
    }
    for (value, status) in [("-y", "declared"), ("front", "invalid_metadata")] {
        schematic_edit::component_update(&mut session,serde_json::from_value(json!({"component":"R2","attributes":{"FOILFERN_CONNECTOR_MATING_DIRECTION":value}})).unwrap()).unwrap();
        let board = layout::board_get(
            &session,
            BoardGetArgs {
                board: None,
                include_pads: Some(false),
            },
        )
        .unwrap();
        let device = board.result["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|device| device["designator"] == "R2")
            .unwrap();
        assert_eq!(device["connector_orientation"]["status"], status);
        assert_eq!(
            device["connector_orientation"]["source"],
            "instance_attribute"
        );
        if status == "declared" {
            assert_eq!(
                device["connector_orientation"]["board_vector"],
                json!({"x":1.0,"y":0.0})
            );
        }
    }
}

#[test]
fn exact_library_resolution_checks_all_candidates_and_returns_details() {
    let tmp = tempfile::tempdir().unwrap();
    let mut session = Session::new();
    let ws = project::workspace_open(
        &mut session,
        WorkspacePathArgs {
            path: tmp.path().join("workspace").to_string_lossy().into_owned(),
        },
        true,
    )
    .unwrap();
    let libraries = Path::new(ws.result["libraries_path"].as_str().unwrap());
    crate::common::install_populated_library(libraries);
    library::library_rescan(&session).unwrap();
    let query = |name: &str| LibrarySearchArgs {
        query: name.into(),
        exact: true,
        kind: Some(LibKind::Device),
        limit: Some(1),
    };
    let result = library::library_search(&session, query("R-0805")).unwrap();
    assert_eq!(
        result.result["elements"][0]["pads"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(result.result["elements"][0]["footprints"].is_array());
    let result = library::library_search(&session, query("demo1")).unwrap();
    let device = &result.result["elements"][0];
    assert_eq!(device["matched_parts"][0]["mpn"], "DEMO1");
    assert_eq!(device["matched_parts"][0]["manufacturer"], "MANU1");
    assert!(device["models"].is_array());
    assert_eq!(
        library::library_search(&session, query("R-080"))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );

    // Give another real device the same exact name. limit=1 must not hide it.
    let file = libraries
        .join("local/Populated Library.lplib/dev/4f5ee784-4b1b-407c-802b-44625163d90f/device.lp");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("(name \"Demo Device\")"));
    std::fs::write(
        &file,
        text.replace("(name \"Demo Device\")", "(name \"R-0805\")"),
    )
    .unwrap();
    library::library_rescan(&session).unwrap();
    let error = library::library_search(&session, query("R-0805")).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert!(error.message.contains("2 exact library matches"), "{error}");
    let result =
        library::library_search(&session, query("4f5ee784-4b1b-407c-802b-44625163d90f")).unwrap();
    assert_eq!(result.result["elements"][0]["name"], "R-0805");
}

#[test]
fn workspace_library_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_dir = tmp.path().join("workspace");
    let mut session = Session::new();

    // No workspace yet.
    let err = library::library_list(&session).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NoWorkspace);

    let out = project::workspace_open(
        &mut session,
        WorkspacePathArgs {
            path: ws_dir.to_string_lossy().into_owned(),
        },
        true,
    )
    .unwrap();
    let libraries_path = out.result["libraries_path"].as_str().unwrap().to_owned();
    crate::common::install_populated_library(Path::new(&libraries_path));

    let out = library::library_rescan(&session).unwrap();
    assert_eq!(out.result["library_count"], 1);
    assert!(out.result["element_count"].as_u64().unwrap() > 10);

    let out = library::library_list(&session).unwrap();
    assert_eq!(
        names(&out.result["libraries"], "name"),
        ["Populated Library"]
    );
    assert_eq!(out.result["libraries"][0]["source"], "local");

    // Search devices.
    let out = library::library_search(
        &session,
        LibrarySearchArgs {
            exact: false,
            query: "R-0805".into(),
            kind: Some(LibKind::Device),
            limit: None,
        },
    )
    .unwrap();
    let elements = out.result["elements"].as_array().unwrap();
    assert_eq!(elements.len(), 1, "{elements:#?}");
    let device = &elements[0];
    assert_eq!(device["kind"], "device");
    assert!(device["component"]["name"].is_string());
    assert!(device["package"]["name"].is_string());
    assert_eq!(device["match"], "whole");

    // Multi-word queries: all words (here: component name + device name).
    let out = library::library_search(
        &session,
        LibrarySearchArgs {
            exact: false,
            query: "resistor 0805".into(),
            kind: Some(LibKind::Device),
            limit: None,
        },
    )
    .unwrap();
    let elements = out.result["elements"].as_array().unwrap();
    assert_eq!(elements[0]["uuid"], device["uuid"], "{elements:#?}");
    assert_eq!(elements[0]["match"], "all_words");

    // A whole-string match is not evidence of the physical package size.
    // Warn even with a one-result limit, before the caller selects a device.
    let ambiguous = library::library_search(
        &session,
        LibrarySearchArgs {
            exact: false,
            query: "resistor 0603".into(),
            kind: Some(LibKind::Device),
            limit: Some(1),
        },
    )
    .unwrap();
    assert!(
        ambiguous
            .warnings
            .iter()
            .any(|w| { w.contains("0603") && w.contains("1608") && w.contains("library_element") })
    );
    assert!(out.warnings.is_empty());

    // Device details: pad-signal map and footprints with pads.
    let out = library::library_element(
        &session,
        LibraryElementArgs {
            uuid: Some(device["uuid"].as_str().unwrap().into()),
            uuids: None,
            kind: None,
            full_description: false,
        },
    )
    .unwrap();
    let d = &out.result;
    assert_eq!(d["kind"], "device");
    let pads = d["pads"].as_array().unwrap();
    assert_eq!(pads.len(), 2);
    assert!(pads.iter().all(|p| p["pad_name"].is_string()));
    assert!(pads.iter().all(|p| p["signal_name"].is_string()));
    // With the geometry of the default footprint.
    assert!(
        pads.iter()
            .all(|p| p["size"]["width"].as_f64().unwrap() > 0.0)
    );
    assert!(pads.iter().all(|p| p["position"]["x"].is_number()));
    assert!(pads.iter().all(|p| p["shape"].is_string()));
    let footprint_pads = d["footprints"][0]["pads"].as_array().unwrap();
    assert_eq!(footprint_pads.len(), 2);
    assert!(footprint_pads[0]["width"].as_f64().unwrap() > 0.0);
    assert!(footprint_pads[0]["position"]["x"].is_number());
    assert!(footprint_pads[0]["rotation"].is_number());
    assert!(footprint_pads[0]["height"].as_f64().unwrap() > 0.0);
    assert!(footprint_pads[0].get("drill").is_some());

    // Component details: signals and gates with pin names.
    let component = d["component"]["uuid"].as_str().unwrap().to_owned();
    let out = library::library_element(
        &session,
        LibraryElementArgs {
            uuid: Some(component),
            uuids: None,
            kind: Some(LibKind::Component),
            full_description: false,
        },
    )
    .unwrap();
    let c = &out.result;
    assert_eq!(c["kind"], "component");
    assert!(!c["signals"].as_array().unwrap().is_empty());
    let gate = &c["symbol_variants"][0]["gates"][0];
    assert!(gate["symbol"]["name"].is_string());
    assert!(gate["pins"][0]["pin_name"].is_string());
    assert!(!c["devices"].as_array().unwrap().is_empty());

    // Unknown element.
    let err = library::library_element(
        &session,
        LibraryElementArgs {
            uuid: Some("00000000-0000-4000-8000-000000000000".into()),
            uuids: None,
            kind: None,
            full_description: false,
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);

    let batch = |args| library::library_element(&session, serde_json::from_value(args).unwrap());
    let read = batch(json!({"uuids":[c["uuid"], d["uuid"]]})).unwrap();
    assert_eq!(read.outcome, foilfern_mcp::outcome::Outcome::Complete);
    assert_eq!(read.result, json!({"found":2,"failed":0,"elements":[c,d]}));
    let read = batch(json!({"kind":"device","uuids":[c["uuid"], d["uuid"]]})).unwrap();
    assert_eq!(read.outcome, foilfern_mcp::outcome::Outcome::Partial);
    assert_eq!(read.result["found"], 1);
    assert_eq!(read.result["failed"], 1);
    assert_eq!(read.result["elements"][0]["uuid"], c["uuid"]);
    assert_eq!(read.result["elements"][0]["error"]["kind"], "not_found");
    assert_eq!(&read.result["elements"][1], d);
    for bad in [
        json!({}),
        json!({"uuid":d["uuid"],"uuids":[c["uuid"]]}),
        json!({"uuids":[]}),
        json!({"uuids":[d["uuid"],d["uuid"]]}),
        json!({"uuids":[c["uuid"],"malformed"]}),
        json!({"uuids":vec![d["uuid"].clone();65]}),
    ] {
        assert_eq!(batch(bad).unwrap_err().kind, ErrorKind::InvalidArgument);
    }

    // New project in the workspace: like upstream's wizard.
    let out = project::project_create(
        &mut session,
        ProjectCreateArgs {
            name: "My Board".into(),
            directory: None,
            author: Some("Agent".into()),
            create_schematic: true,
            schematic_name: None,
            create_board: true,
            board_name: None,
            eagle_schematic: None,
            eagle_board: None,
            kicad_schematic: None,
            kicad_board: None,
            kicad_routing: None,
        },
    )
    .unwrap();
    assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    let lpp = ws_dir.join("projects/My_Board/My_Board.lpp");
    assert!(lpp.is_file(), "{}", out.summary);
    assert_eq!(out.result["name"], "My Board");
    assert_eq!(out.result["author"], "Agent");
    assert_eq!(names(&out.result["schematics"], "name"), ["Main"]);
    assert_eq!(names(&out.result["boards"], "name"), ["default"]);
    assert_eq!(out.result["unsaved_changes"], false);
    // The stroke font: from LIBREPCB_SHARE if set, else embedded into the
    // binary (identical to upstream's).
    let font =
        std::fs::read(ws_dir.join("projects/My_Board/resources/fontobene/newstroke.bene")).unwrap();
    if std::env::var_os("LIBREPCB_SHARE").is_none() {
        assert_eq!(
            font,
            std::fs::read(
                Path::new(env!("LIBREPCB_UPSTREAM_DIR"))
                    .join("share/librepcb/fontobene/newstroke.bene")
            )
            .unwrap()
        );
    }
    let out = layout::board_get(&session, BoardGetArgs::default()).unwrap();
    let outline = &out.result["outlines"][0]["path"];
    assert_eq!(outline.as_array().unwrap().len(), 5);
    assert_eq!(outline[2], json!({ "x": 100.0, "y": 80.0 }));

    // A second project cannot be opened while one is open.
    let err = project::project_create(
        &mut session,
        ProjectCreateArgs {
            name: "Other".into(),
            directory: None,
            author: None,
            create_schematic: false,
            schematic_name: None,
            create_board: false,
            board_name: None,
            eagle_schematic: None,
            eagle_board: None,
            kicad_schematic: None,
            kicad_board: None,
            kicad_routing: None,
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    project::project_close(&mut session, ProjectCloseArgs::default()).unwrap();

    // The created project opens in upstream LibrePCB.
    if let Some(cli) = crate::common::upstream_cli() {
        let (ok, output) =
            crate::common::run_cli(&cli, &["open-project", "--erc", lpp.to_str().unwrap()]);
        assert!(ok, "{output}");
    }
}

#[test]
fn project_read_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let (session, _) = open_project(tmp.path(), "Nested Planes");

    let out = project::project_summary(&session).unwrap();
    assert_eq!(out.result["counts"]["components"], 9);
    assert_eq!(out.result["revision"], 0);
    assert_eq!(out.result["unsaved_changes"], false);

    let out = circuit::component_list(&session).unwrap();
    let designators = names(&out.result["components"], "designator");
    assert_eq!(
        designators,
        ["R1", "R2", "R3", "R4", "R5", "R6", "R7", "SUP1", "SUP2"]
    );

    let out = circuit::component_get(
        &session,
        ComponentGetArgs {
            component: "R1".into(),
        },
    )
    .unwrap();
    let c = &out.result;
    assert_eq!(c["designator"], "R1");
    let signals = c["signals"].as_array().unwrap();
    assert_eq!(signals.len(), 2);
    assert!(
        signals
            .iter()
            .all(|s| s["pin"].as_str().unwrap().starts_with("R1."))
    );
    assert_eq!(c["symbols"].as_array().unwrap().len(), 1);
    assert_eq!(c["symbols"][0]["pins"].as_array().unwrap().len(), 2);
    let device = &c["devices"][0];
    assert_eq!(device["side"], "top");
    let pads = device["pads"].as_array().unwrap();
    assert_eq!(pads.len(), 2);
    assert!(
        pads.iter()
            .all(|p| p["pad"].as_str().unwrap().starts_with("R1."))
    );

    // Case-insensitive designator and UUID addressing.
    let uuid = c["uuid"].as_str().unwrap().to_owned();
    for key in ["r1", uuid.as_str()] {
        let out = circuit::component_get(
            &session,
            ComponentGetArgs {
                component: key.into(),
            },
        )
        .unwrap();
        assert_eq!(out.result["designator"], "R1");
    }
    let err = circuit::component_get(
        &session,
        ComponentGetArgs {
            component: "X99".into(),
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);

    // Pin references by signal name and by pad name.
    let p = &session.project.as_ref().unwrap().project();
    let signal_name = signals[0]["name"].as_str().unwrap();
    let by_signal = resolve::pin(p, &format!("R1.{signal_name}")).unwrap();
    let pad_name = pads[0]["name"].as_str().unwrap();
    let by_pad = resolve::pin(p, &format!("R1.{pad_name}")).unwrap();
    assert_eq!(by_pad.signal.component, by_signal.signal.component);
    assert_eq!(
        resolve::pin(p, "R1.nonexistent").unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        resolve::pin(p, "R1").unwrap_err().kind,
        ErrorKind::InvalidArgument
    );
    assert_eq!(resolve::net(p, "GND").unwrap().1.name().as_str(), "GND");
    assert_eq!(resolve::board(p, Some("0")).unwrap().0, 0);
    assert_eq!(resolve::schematic(p, None).unwrap().0, 0);
    assert_eq!(
        resolve::board(p, Some("nope")).unwrap_err().kind,
        ErrorKind::NotFound
    );

    let out = circuit::net_list(
        &session,
        NetListArgs {
            net: Some("GND".into()),
        },
    )
    .unwrap();
    let gnd = &out.result["nets"][0];
    assert_eq!(gnd["name"], "GND");
    assert!(!gnd["pins"].as_array().unwrap().is_empty());
    assert!(gnd["planes"].as_u64().unwrap() > 0);

    let out = circuit::netlist(&session).unwrap();
    assert!(out.result["nets"]["VCC"].is_array());
    assert!(out.summary.contains("VCC: "));

    let out = layout::schematic_list(&session).unwrap();
    assert_eq!(out.result["schematics"].as_array().unwrap().len(), 1);
    let out = layout::schematic_get(&session, SchematicGetArgs::default()).unwrap();
    assert_eq!(out.result["symbols"].as_array().unwrap().len(), 9);
    let segments = out.result["net_segments"].as_array().unwrap();
    assert!(!segments.is_empty());
    let line = &segments
        .iter()
        .find(|s| !s["lines"].as_array().unwrap().is_empty())
        .unwrap()["lines"][0];
    assert!(line["from"]["position"]["x"].is_number());

    let out = layout::board_get(&session, BoardGetArgs::default()).unwrap();
    let b = &out.result;
    assert_eq!(b["copper_layers"], 2);
    assert_eq!(b["planes"].as_array().unwrap().len(), 9);
    assert!(!b["devices"].as_array().unwrap().is_empty());
    assert!(
        b["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|device| device["connector_orientation"]["status"] == "unknown")
    );
    assert!(
        b["connector_orientation_hint"]
            .as_str()
            .unwrap()
            .contains("FOILFERN_CONNECTOR_MATING_DIRECTION")
    );
    assert!(!b["traces"].as_array().unwrap().is_empty());
    assert!(!b["outlines"].as_array().unwrap().is_empty());
    let trace = &b["traces"][0];
    assert!(trace["from"]["position"]["x"].is_number());
    assert!(b["air_wires"].is_array());

    let out = output::jobs_list(&session).unwrap();
    assert!(out.result["jobs"].is_array());
}

#[test]
fn repeated_drc_preserves_revision_clean_state_and_write_freshness() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut session, lpp) = open_project(tmp.path(), "Nested Planes");
    // Initial check may legitimately prune obsolete stored approvals.
    output::drc_run(&mut session, Default::default()).unwrap();
    project::project_save(&mut session, Default::default()).unwrap();
    for reopened in [false, true] {
        if reopened {
            project::project_save(&mut session, Default::default()).unwrap();
            project::project_close(&mut session, Default::default()).unwrap();
            project::project_open(
                &mut session,
                ProjectOpenArgs {
                    path: lpp.to_string_lossy().into_owned(),
                },
            )
            .unwrap();
        }
        let first = output::drc_run(&mut session, Default::default()).unwrap();
        let revision = session.project().unwrap().project().revision();
        assert!(!session.project().unwrap().has_unsaved_changes());
        for _ in 0..2 {
            let next = output::drc_run(&mut session, Default::default()).unwrap();
            assert_eq!(first.result, next.result);
            assert_eq!(session.project().unwrap().project().revision(), revision);
            assert!(!session.project().unwrap().has_unsaved_changes());
        }
        // An actual guarded write succeeds with the revision from before DRC.
        let mut metadata = session.project().unwrap().project().metadata().clone();
        metadata.author.push('x');
        let mutation = serde_json::to_value(foilfern_core::project::Mutation::SetProjectMetadata(
            metadata,
        ))
        .unwrap();
        mutation::mutation_apply(
            &mut session,
            MutationApplyArgs {
                mutation: mutation.clone(),
                expected_revision: Some(revision),
            },
        )
        .unwrap();
        assert!(session.project().unwrap().has_unsaved_changes());
        let err = mutation::mutation_apply(
            &mut session,
            MutationApplyArgs {
                mutation,
                expected_revision: Some(revision),
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::StaleRevision);
    }
}

#[test]
fn checks_exports_and_render() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut session, lpp) = open_project(tmp.path(), "Nested Planes");
    let project_dir = lpp.parent().unwrap().to_owned();

    let out = output::erc_run(&mut session, ErcArgs::default()).unwrap();
    assert_eq!(out.result["ran"], true);
    assert!(out.result["messages"].is_array());

    let gerber_dir = tmp.path().join("gerber");
    let out = output::export_fabrication(
        &mut session,
        ExportFabricationArgs {
            board: None,
            output_dir: Some(gerber_dir.to_string_lossy().into_owned()),
        },
    )
    .unwrap();
    let files = out.result["files"].as_array().unwrap();
    assert!(files.len() >= 8, "{files:?}");
    for f in files {
        assert!(Path::new(f.as_str().unwrap()).is_file(), "{f}");
        assert!(
            f.as_str()
                .unwrap()
                .starts_with(gerber_dir.to_str().unwrap())
        );
    }

    // The plane rebuild changes derived data only: nothing to save.
    assert!(!session.project.as_ref().unwrap().has_unsaved_changes());

    let out = output::export_bom(&session, ExportBomArgs::default()).unwrap();
    let bom = Path::new(out.result["file"].as_str().unwrap()).to_owned();
    assert!(bom.is_file());
    assert!(bom.starts_with(&project_dir));
    assert!(out.result["csv"].as_str().unwrap().contains("R1"));

    let explicit = output::export_bom(
        &session,
        ExportBomArgs {
            board: Some("0".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(out.result["board"].is_string());
    assert_eq!(out.result["board"], explicit.result["board"]);
    assert_eq!(out.result["csv"], explicit.result["csv"]);
    let schematic = output::export_bom(
        &session,
        ExportBomArgs {
            schematic_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(schematic.result["board"].is_null());
    assert!(
        output::export_bom(
            &session,
            ExportBomArgs {
                board: Some("0".into()),
                schematic_only: true,
                ..Default::default()
            },
        )
        .is_err()
    );

    let pnp = tmp.path().join("pnp.csv");
    let out = output::export_pick_place(
        &session,
        ExportPickPlaceArgs {
            side: Some(SideArg::Top),
            output: Some(pnp.to_string_lossy().into_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(pnp.is_file());
    assert!(out.result["csv"].as_str().unwrap().contains("R1"));

    let d356 = tmp.path().join("netlist.d356");
    output::export_netlist(
        &session,
        ExportNetlistArgs {
            board: None,
            output: Some(d356.to_string_lossy().into_owned()),
        },
    )
    .unwrap();
    assert!(d356.is_file());

    for target in [RenderTarget::Schematic, RenderTarget::Board] {
        let out = output::render(
            &session,
            RenderArgs {
                target: Some(target),
                width: Some(400),
                height: Some(300),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.images.len(), 1);
        assert!(out.images[0].starts_with(b"\x89PNG"));
    }
    // Without target, `side` or `board` select the board.
    let out = output::render(
        &session,
        RenderArgs {
            side: Some(SideArg::Bottom),
            width: Some(200),
            height: Some(150),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(out.summary.contains("board"), "{}", out.summary);
    let out = output::render(
        &session,
        RenderArgs {
            width: Some(200),
            height: Some(150),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(out.summary.contains("schematic"), "{}", out.summary);
    let err = output::export_bom(
        &session,
        ExportBomArgs {
            assembly_variant: Some("nope".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
}

#[test]
fn mutations_revisions_and_locking() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut session, lpp) = open_project(tmp.path(), "Nested Planes");

    // The examples of mutation_schema are valid Mutation JSON.
    let out = mutation::mutation_schema(&session, MutationSchemaArgs::default()).unwrap();
    for example in out.result["examples"].as_array().unwrap() {
        let m: foilfern_core::project::Mutation =
            serde_json::from_value(example["mutation"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), example["mutation"]);
    }

    // Prefilled update of a net, renamed through mutation_apply.
    let out = mutation::mutation_schema(
        &session,
        MutationSchemaArgs {
            entity: Some("N1".into()),
        },
    )
    .unwrap();
    assert_eq!(out.result["entity"]["kind"], "net");
    let mut update = out.result["entity"]["update_mutation"].clone();
    update["UpdateNetSignal"]["name"] = json!("MY_NET");
    update["UpdateNetSignal"]["has_auto_name"] = json!(false);

    // Wrong revision: nothing changes.
    let err = mutation::mutation_apply(
        &mut session,
        MutationApplyArgs {
            mutation: update.clone(),
            expected_revision: Some(42),
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::StaleRevision);

    // Malformed mutation.
    let err = mutation::mutation_apply(
        &mut session,
        MutationApplyArgs {
            mutation: json!({ "NoSuchMutation": 1 }),
            expected_revision: None,
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidArgument);

    // Removing a used net fails (validated by the core, nothing changes).
    let gnd = circuit::net_list(
        &session,
        NetListArgs {
            net: Some("GND".into()),
        },
    )
    .unwrap();
    let err = mutation::mutation_apply(
        &mut session,
        MutationApplyArgs {
            mutation: json!({ "RemoveNetSignal": gnd.result["nets"][0]["uuid"] }),
            expected_revision: None,
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict, "{err}");
    assert_eq!(session.project.as_ref().unwrap().project().revision(), 0);

    let out = mutation::mutation_apply(
        &mut session,
        MutationApplyArgs {
            mutation: update,
            expected_revision: Some(0),
        },
    )
    .unwrap();
    assert!(!out.result["changes"].as_array().unwrap().is_empty());
    let open = session.project.as_ref().unwrap();
    assert!(open.project().revision() > 0);
    assert_eq!(open.editor.undo_stack().history().len(), 1);
    assert!(open.has_unsaved_changes());
    let out = circuit::net_list(
        &session,
        NetListArgs {
            net: Some("MY_NET".into()),
        },
    )
    .unwrap();
    assert_eq!(out.result["nets"][0]["auto_name"], false);

    // The project is locked: a second session cannot open it.
    let mut other = Session::new();
    let err = project::project_open(
        &mut other,
        ProjectOpenArgs {
            path: lpp.to_string_lossy().into_owned(),
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict, "{err}");

    // Closing with unsaved changes needs discard or save.
    let err = project::project_close(&mut session, ProjectCloseArgs::default()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    let err = project::project_save(
        &mut session,
        ProjectSaveArgs {
            expected_revision: Some(0),
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::StaleRevision);
    project::project_save(&mut session, ProjectSaveArgs::default()).unwrap();
    project::project_close(&mut session, ProjectCloseArgs::default()).unwrap();
    assert_eq!(
        project::project_summary(&session).unwrap_err().kind,
        ErrorKind::NoProject
    );

    // After closing, the lock is released and the change is on disk.
    project::project_open(
        &mut other,
        ProjectOpenArgs {
            path: lpp.parent().unwrap().to_string_lossy().into_owned(),
        },
    )
    .unwrap();
    let out = circuit::net_list(
        &other,
        NetListArgs {
            net: Some("MY_NET".into()),
        },
    )
    .unwrap();
    assert_eq!(out.result["nets"].as_array().unwrap().len(), 1);
}

/// `board_add` with `copy_from` copies a board with all its items.
#[test]
fn board_add_copy() {
    use foilfern_mcp::tools::board_edit::{self, BoardAddArgs};
    let tmp = tempfile::tempdir().unwrap();
    let (mut session, _) = open_project(tmp.path(), "Nested Planes");
    let p = session.project().unwrap().project();
    let original = p.boards()[0].name().to_string();
    let planes = p.boards()[0].planes().len();
    assert!(planes > 0);
    let out = board_edit::board_add(
        &mut session,
        BoardAddArgs {
            name: "copy".into(),
            copy_from: Some(original),
            expected_revision: None,
        },
    )
    .unwrap();
    assert_eq!(out.result["planes"], planes);
    let p = session.project().unwrap().project();
    assert_eq!(p.boards().len(), 2);
    assert_eq!(p.boards()[1].devices(), p.boards()[0].devices());
    let err = board_edit::board_add(
        &mut session,
        BoardAddArgs {
            name: "other".into(),
            copy_from: Some("no such board".into()),
            expected_revision: None,
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound, "{err:?}");
}

#[test]
fn migrated_project_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let lpp = crate::common::copy_test_project("v0.1", tmp.path());
    let mut session = Session::new();
    let out = project::project_open(
        &mut session,
        ProjectOpenArgs {
            path: lpp.to_string_lossy().into_owned(),
        },
    )
    .unwrap();
    assert_eq!(out.warnings.len(), 1, "{:?}", out.warnings);
    assert_eq!(out.result["unsaved_changes"], true);
    let out = project::server_info(&session).unwrap();
    assert_eq!(out.result["project"]["unsaved_changes"], true);
    project::project_close(
        &mut session,
        ProjectCloseArgs {
            discard_changes: true,
        },
    )
    .unwrap();
}
