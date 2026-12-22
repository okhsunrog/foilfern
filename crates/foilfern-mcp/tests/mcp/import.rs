//! Tests of `library_import` and the EAGLE project import of
//! `project_create` (upstream test data).

mod kicad;
use std::path::Path;

use foilfern_mcp::tools::import::{self, ImportFormat, LibraryImportArgs};
use foilfern_mcp::tools::library::{self, LibKind, LibrarySearchArgs};
use foilfern_mcp::tools::project::{self, ProjectCreateArgs, WorkspacePathArgs};
use foilfern_mcp::{ErrorKind, Session};

use crate::common::test_data_dir;

fn data(path: &str) -> String {
    test_data_dir()
        .join("unittests")
        .join(path)
        .to_string_lossy()
        .into_owned()
}

fn args(format: ImportFormat, source: &str) -> LibraryImportArgs {
    LibraryImportArgs {
        format,
        source: data(source),
        official_release: None,
        official_footprint: None,
        source_cache: None,
        shapes_3d: None,
        library: None,
        dry_run: true,
        elements: None,
        add_name_prefix: None,
        add_to_category: None,
        component_category: None,
        package_category: None,
    }
}

/// A session with a new workspace containing the "Populated Library".
fn workspace(dir: &Path) -> Session {
    let mut session = Session::new();
    let out = project::workspace_open(
        &mut session,
        WorkspacePathArgs {
            path: dir.join("workspace").to_string_lossy().into_owned(),
        },
        true,
    )
    .unwrap();
    let libraries_path = out.result["libraries_path"].as_str().unwrap().to_owned();
    crate::common::install_populated_library(Path::new(&libraries_path));
    library::library_rescan(&session).unwrap();
    session
}

#[tokio::test]
async fn library_install_retains_independent_successes_and_reports_dependency_failures() {
    use serde_json::{Value, json};
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};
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
    let server = MockServer::start().await;
    let raw = std::fs::read_to_string(test_data_dir().join("server/api/v1/libraries/v2"))
        .unwrap()
        .replace("http://localhost:50080", &server.uri());
    let mut list: Value = serde_json::from_str(&raw).unwrap();
    // No test failure can fall back to a live repository clone.
    for library in list["results"].as_array_mut().unwrap() {
        library["url"] = Value::Null;
    }
    let mount_list = || {
        Mock::given(path("/api/v1/libraries/v2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(list.clone()))
    };
    mount_list().mount(&server).await;
    Mock::given(path("/blobs/LibrePCB_Base.zip"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(
            std::fs::read(test_data_dir().join("server/blobs/LibrePCB_Base.zip")).unwrap(),
        ))
        .mount(&server)
        .await;
    let mut target = library::install_target(&session).unwrap();
    target.api_url = server.uri();
    let batch =
        library::install_download(&target, &["LibrePCB Base".into(), "missing library".into()])
            .await
            .unwrap();
    let output = library::install_finish(&session, batch).unwrap();
    assert_eq!(output.outcome, foilfern_mcp::outcome::Outcome::Partial);
    assert_eq!(output.result["installed"].as_array().unwrap().len(), 1);
    assert_eq!(output.result["requests"][0]["outcome"], "complete");
    assert_eq!(output.result["requests"][1]["outcome"], "failed");
    let suggestions = library::library_search(
        &session,
        serde_json::from_value(json!({"query":"usb type c","kind":"device"})).unwrap(),
    )
    .unwrap();
    assert_eq!(suggestions.result["elements"], json!([]));
    assert_eq!(
        suggestions.result["suggested_libraries"][0]["name"],
        "LibrePCB Connectors"
    );
    // A vendor description mentioning connectors must not outrank the
    // library named for them.
    let headers = library::library_search(
        &session,
        serde_json::from_value(json!({"query":"pin header","kind":"device"})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        headers.result["suggested_libraries"][0]["name"], "LibrePCB Connectors",
        "{}",
        headers.result
    );
    assert_eq!(output.result["failures"][0]["kind"], "not_found");
    assert!(output.result["element_count"].as_u64().unwrap() > 0);

    server.reset().await;
    mount_list().mount(&server).await;
    Mock::given(path("/blobs/LibrePCB_Connectors.zip"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(
            std::fs::read(test_data_dir().join("server/blobs/LibrePCB_Connectors.zip")).unwrap(),
        ))
        .mount(&server)
        .await;
    let mut target = library::install_target(&session).unwrap();
    target.api_url = server.uri();
    let batch = library::install_download(&target, &["LibrePCB Connectors".into()])
        .await
        .unwrap();
    let output = library::install_finish(&session, batch).unwrap();
    // The dependency is installed from the same archive, which the server
    // does not even offer any more.
    assert_eq!(output.outcome, foilfern_mcp::outcome::Outcome::Complete);
    assert_eq!(output.result["installed"].as_array().unwrap().len(), 1);
    assert_eq!(output.result["up_to_date"][0]["name"], "LibrePCB Base");
    assert_eq!(output.result["requests"][0]["outcome"], "complete");

    // Another archive of the same version is an update. This one fails.
    list["results"][0]["download_sha256"] = json!("00".repeat(32));
    server.reset().await;
    Mock::given(path("/api/v1/libraries/v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list.clone()))
        .mount(&server)
        .await;
    let mut target = library::install_target(&session).unwrap();
    target.api_url = server.uri();
    let batch = library::install_download(&target, &["LibrePCB Connectors".into()])
        .await
        .unwrap();
    let output = library::install_finish(&session, batch).unwrap();
    assert_eq!(output.outcome, foilfern_mcp::outcome::Outcome::Partial);
    assert_eq!(output.result["installed"], json!([]));
    assert_eq!(
        output.result["up_to_date"][0]["name"],
        "LibrePCB Connectors"
    );
    assert_eq!(output.result["failures"].as_array().unwrap().len(), 1);
    assert_eq!(
        output.result["dependency_failures"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        output.result["dependency_failures"][0]["reason"],
        "install_failed"
    );
    assert_eq!(output.result["requests"][0]["outcome"], "partial");
    assert_ne!(output.result["element_count"], json!(0));
}

#[test]
fn eagle_library_import() {
    let tmp = tempfile::tempdir().unwrap();
    let session = workspace(tmp.path());

    // Dry run: everything selected by default, nothing written.
    let out = import::library_import(
        &session,
        args(ImportFormat::Eagle, "eagleimport/resistor.lbr"),
    )
    .unwrap();
    let count = out.result["element_count"].as_u64().unwrap();
    assert_eq!(count, out.result["selected_count"].as_u64().unwrap());
    let elements = out.result["elements"].as_array().unwrap();
    let device = elements.iter().find(|e| e["kind"] == "device").unwrap()["name"]
        .as_str()
        .unwrap()
        .to_owned();

    // Unknown elements and libraries.
    let err = import::library_import(
        &session,
        LibraryImportArgs {
            elements: Some(vec!["nope".into()]),
            ..args(ImportFormat::Eagle, "eagleimport/resistor.lbr")
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    let err = import::library_import(
        &session,
        LibraryImportArgs {
            library: Some("Unknown Library".into()),
            dry_run: false,
            ..args(ImportFormat::Eagle, "eagleimport/resistor.lbr")
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);

    // Import one device (with its dependencies) into a workspace library.
    let out = import::library_import(
        &session,
        LibraryImportArgs {
            library: Some("Populated Library".into()),
            dry_run: false,
            elements: Some(vec![device.clone()]),
            add_name_prefix: Some(true),
            ..args(ImportFormat::Eagle, "eagleimport/resistor.lbr")
        },
    )
    .unwrap();
    // Device, component, package and symbol (categories are not counted).
    assert_eq!(out.result["imported"], 4, "{}", out.summary);
    assert_eq!(out.result["failed"], 0);
    assert!(out.result["index_element_count"].as_u64().is_some());

    // The imported device is in the index.
    let out = library::library_search(
        &session,
        LibrarySearchArgs {
            exact: false,
            query: "EAGLE".into(),
            kind: Some(LibKind::Device),
            limit: None,
        },
    )
    .unwrap();
    let names: Vec<&str> = out.result["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(names.contains(&"EAGLE_R-EU_R0805"), "{names:?}");
}

#[test]
fn kicad_library_import() {
    let tmp = tempfile::tempdir().unwrap();
    let session = workspace(tmp.path());

    let out = import::library_import(&session, args(ImportFormat::Kicad, "kicadimport")).unwrap();
    // 3 symbols and 3 footprints.
    assert_eq!(6, out.result["element_count"], "{}", out.result);

    // Target library by path.
    let lib = tmp
        .path()
        .join("workspace/data/libraries/local/Populated Library.lplib");
    let out = import::library_import(
        &session,
        LibraryImportArgs {
            library: Some(lib.to_string_lossy().into_owned()),
            dry_run: false,
            add_name_prefix: Some(true),
            ..args(ImportFormat::Kicad, "kicadimport")
        },
    )
    .unwrap();
    assert_eq!(out.result["failed"], 0, "{:?}", out.warnings);
    assert_eq!(out.result["imported"], out.result["total"]);
    assert!(out.result["imported"].as_u64().unwrap() > 6);

    // Importing again: the elements are known from the index now.
    let out = import::library_import(&session, args(ImportFormat::Kicad, "kicadimport")).unwrap();
    let elements = out.result["elements"].as_array().unwrap();
    assert!(
        elements.iter().all(|e| e["already_imported"] == true),
        "{elements:?}"
    );
}

#[test]
fn eagle_project_import() {
    let tmp = tempfile::tempdir().unwrap();
    let mut session = workspace(tmp.path());
    let out = project::project_create(
        &mut session,
        ProjectCreateArgs {
            name: "Imported".into(),
            directory: None,
            author: None,
            create_schematic: true,
            schematic_name: None,
            create_board: true,
            board_name: None,
            eagle_schematic: Some(data("eagleimport/testproject/testproject.sch")),
            eagle_board: Some(data("eagleimport/testproject/testproject.brd")),
            kicad_schematic: None,
            kicad_board: None,
            kicad_routing: None,
        },
    )
    .unwrap();
    let open = session.project().unwrap();
    assert_eq!(1, open.project().schematics().len(), "{}", out.summary);
    assert_eq!(1, open.project().boards().len());
    assert_eq!(4, open.project().circuit().buses().len());
    assert!(!open.has_unsaved_changes());
}

#[test]
fn kicad_project_import_preserves_numbered_unnamed_pins_and_direct_labels() {
    use foilfern_mcp::tools::{circuit, output};
    use serde_json::json;

    let temp = tempfile::tempdir().unwrap();
    let schematic = temp.path().join("bench.kicad_sch");
    std::fs::write(
        &schematic,
        r#"
(kicad_sch (version 20260306) (generator "eeschema")
  (lib_symbols
    (symbol "Fixture:Part"
      (property "Reference" "U" (at 0 0 0) (effects (font (size 1 1))))
      (symbol "Part_1_1"
        (pin passive line (at 0 2 270) (length 1)
          (name "" (effects (font (size 1 0)))) (number "1" (effects (font (size 1 0.8)))))
        (pin passive line (at 0 -2 90) (length 1)
          (name "~" (effects (font (size 1 1)))) (number "2" (effects (font (size 1 1))))))))
  (symbol (lib_id "Fixture:Part") (at 20 20 270) (mirror x) (unit 1)
    (property "Reference" "U1" (at 20 20 90) (effects (font (size 1 1)))))
  (symbol (lib_id "Fixture:Part") (at 40 20 0) (unit 1) (dnp yes)
    (property "Reference" "U2" (at 40 20 0) (effects (font (size 1 1)))))
  (global_label "LINK" (shape input) (at 18 20 0) (effects (font (size 1 1))))
  (global_label "LINK" (shape input) (at 40 18 0) (effects (font (size 1 1))))
  (no_connect (at 22 20))
  (no_connect (at 40 22)))
"#,
    )
    .unwrap();
    let mut session = Session::new();
    let request = serde_json::from_value(json!({
        "name":"KiCad test", "directory":temp.path().join("native"),
        "kicad_schematic":schematic, "create_board":false
    }))
    .unwrap();
    let created = project::project_create(&mut session, request).unwrap();
    assert!(created.warnings.is_empty(), "{:?}", created.warnings);
    let netlist = circuit::netlist(&session).unwrap().result;
    assert_eq!(netlist["nets"], json!({"LINK":["U1.2","U2.1"]}));
    assert_eq!(netlist["unconnected_pins"], json!(["U1.1", "U2.2"]));
    let open = session.project().unwrap();
    let native = open.project();
    let sheet = &native.schematics()[0];
    let appearance =
        foilfern_core::project::schematic::import_appearance::ImportAppearance::load(native, sheet);
    assert_eq!(appearance.global_labels.len(), 2);
    assert_eq!(
        appearance
            .no_connects
            .values()
            .map(|pins| pins.len())
            .sum::<usize>(),
        2
    );
    assert_eq!(appearance.unpopulated.len(), 1);
    assert_eq!(
        appearance
            .pin_numbers
            .values()
            .map(|pins| pins.len())
            .sum::<usize>(),
        4
    );
    for (symbol, pins) in &appearance.pin_numbers {
        for (pin, number) in pins {
            assert!(appearance.pin_names[symbol][pin].is_empty());
            let heights = appearance.pin_text_heights(*symbol, *pin);
            let (name_height, number_height) = match number.as_str() {
                "1" => (0, 1_200_000),
                "2" => (1_500_000, 1_500_000),
                other => panic!("unexpected pin number {other}"),
            };
            assert_eq!(heights.name.unwrap().to_nm(), name_height);
            assert_eq!(heights.number.unwrap().to_nm(), number_height);
        }
    }
    let rotated = sheet
        .symbols()
        .values()
        .find(|symbol| symbol.name(native.view()).unwrap() == "U1")
        .unwrap();
    let transform = rotated.transform();
    for pin in rotated.pins(native.view()).unwrap() {
        let legend = appearance.pin_number_position(&pin, &transform);
        let midpoint = pin.position()
            + foilfern_core::types::Point::from_nm(500_000, 0)
                .rotated(pin.rotation(), foilfern_core::types::Point::ORIGIN);
        assert_eq!(legend.position.x, midpoint.x);
        assert_eq!((legend.position.y - midpoint.y).to_nm(), 355_600);
        assert_eq!(legend.alignment.h, foilfern_core::types::HAlign::Center);
    }
    assert_eq!(
        rotated.texts().values().next().unwrap().rotation(),
        foilfern_core::types::Angle::DEG0
    );
    let erc = output::erc_run(&mut session, Default::default())
        .unwrap()
        .result;
    assert_eq!(erc["warnings"], 0, "{erc}");
    assert_eq!(erc["errors"], 0, "{erc}");

    let board_path = temp.path().join("bench.kicad_pcb");
    std::fs::write(
        &board_path,
        r#"
(kicad_pcb (version 20260206)
  (general (thickness 1.6))
  (layers (0 "F.Cu" signal) (4 "In1.Cu" power) (6 "In2.Cu" signal) (2 "B.Cu" signal))
  (gr_line (start 0 0) (end 50 0) (layer "Edge.Cuts"))
  (gr_line (start 50 0) (end 50 40) (layer "Edge.Cuts"))
  (gr_line (start 50 40) (end 0 40) (layer "Edge.Cuts"))
  (gr_line (start 0 40) (end 0 0) (layer "Edge.Cuts"))
  (footprint "Fixture:Part" (layer "F.Cu") (at 20 20) (attr smd)
    (property "Reference" "U1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
    (pad "1" smd rect (at -1 0) (size 0.6 0.8) (layers "F.Cu" "F.Mask"))
    (pad "2" smd rect (at 1 0) (size 0.6 0.8) (layers "F.Cu" "F.Mask") (net "LINK")))
  (footprint "Fixture:Part" (layer "B.Cu") (at 30 20 90) (attr smd)
    (property "Reference" "U2" (at 0 2 90) (layer "B.SilkS") (effects (font (size 1 1))))
    (pad "1" smd rect (at -1 0 90) (size 0.6 0.8) (layers "B.Cu" "B.Mask") (net "LINK"))
    (pad "2" smd rect (at 1 0 90) (size 0.6 0.8) (layers "B.Cu" "B.Mask")))
  (segment (start 21 20) (end 30 21) (width 0.5) (layer "F.Cu") (net "LINK")))
"#,
    )
    .unwrap();
    std::fs::write(
        temp.path().join("bench.kicad_pro"),
        r#"{
        "net_settings": {
          "classes":[{"name":"Default","track_width":0.2},{"name":"Power","track_width":0.5}],
          "netclass_patterns":[{"pattern":"LINK","netclass":"Power"}]
        }
    }"#,
    )
    .unwrap();
    let mut session = Session::new();
    let request = serde_json::from_value(json!({
        "name":"KiCad routing setup", "directory":temp.path().join("native-board"),
        "kicad_schematic":schematic, "kicad_board":board_path
    }))
    .unwrap();
    project::project_create(&mut session, request).unwrap();
    let out = foilfern_mcp::tools::layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let device = out["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["designator"] == "U2")
        .unwrap();
    let pad = device["pads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "1")
        .unwrap();
    assert_eq!(device["side"], "bottom");
    assert_eq!(pad["position"], json!({"x":30.0, "y":-21.0}));
    assert_eq!(pad["net"], "LINK");
    assert_eq!(out["traces"], json!([]));
    let p = session.project().unwrap().project();
    let class = p.circuit().net_class_by_name("Power").unwrap().1;
    assert_eq!(class.default_trace_width().unwrap().to_nm(), 500_000);
    assert_eq!(p.boards()[0].copper_layers().len(), 4);
}

#[test]
fn schematic_review_identifies_overlapping_imported_pin_names() {
    use foilfern_mcp::tools::layout;
    use serde_json::json;

    let temp = tempfile::tempdir().unwrap();
    let schematic = temp.path().join("overlap.kicad_sch");
    std::fs::write(
        &schematic,
        r#"
(kicad_sch (version 20260306) (generator "eeschema")
  (lib_symbols
    (symbol "Fixture:Part" (pin_names (offset 0)) (pin_numbers hide)
      (property "Reference" "U" (at 0 0 0) (effects (font (size 1 1))))
      (symbol "Part_1_1"
        (pin passive line (at -2 0 0) (length 1)
          (name "SAME1" (effects (font (size 2 2)))) (number "1" (effects (font (size 1 1)))))
        (pin passive line (at -2 0.3 0) (length 1)
          (name "SAME2" (effects (font (size 2 2)))) (number "2" (effects (font (size 1 1))))))))
  (symbol (lib_id "Fixture:Part") (at 20 20 0) (unit 1)
    (property "Reference" "U1" (at 20 15 0) (effects (font (size 1 1))))))
"#,
    )
    .unwrap();
    let mut session = Session::new();
    let request = serde_json::from_value(json!({
        "name":"Overlapping legends", "directory":temp.path().join("native"),
        "kicad_schematic":schematic, "create_board":false
    }))
    .unwrap();
    project::project_create(&mut session, request).unwrap();
    let native = session.project().unwrap().project();
    let sheet = &native.schematics()[0];
    let appearance =
        foilfern_core::project::schematic::import_appearance::ImportAppearance::load(native, sheet);
    let symbol = sheet.symbols().values().next().unwrap();
    assert!(appearance.outside_pin_names.contains(&symbol.uuid()));
    for pin in symbol.pins(native.view()).unwrap() {
        let transform = symbol.transform();
        let name = appearance.pin_name_position(&pin, &transform);
        let number = appearance.pin_number_position(&pin, &transform);
        assert_eq!(name.position.x, number.position.x);
        assert_eq!((name.position.y - number.position.y).to_nm(), 711_200);
    }
    let review = layout::schematic_review(&session, Default::default()).unwrap();
    let overlaps = review.result["annotation_overlaps"].as_array().unwrap();
    assert_eq!(overlaps.len(), 1, "{overlaps:?}");
    let finding = &overlaps[0];
    assert_eq!(finding["first"]["kind"], "pin_name");
    assert_eq!(finding["second"]["kind"], "pin_name");
    assert_eq!(finding["first"]["component"], "U1");
    assert_eq!(finding["first"]["symbol"], finding["second"]["symbol"]);
    assert_ne!(finding["first"]["pin_uuid"], finding["second"]["pin_uuid"]);
    assert_eq!(finding["bounds_mm"].as_array().unwrap().len(), 4);
    assert_eq!(review.envelope()["outcome"], "partial");
    assert_eq!(review.result["next_action"]["tool"], "schematic_tidy");
    assert_eq!(review.result["next_action"]["connectivity_preserved"], true);
    let metrics = &review.result["metrics"];
    assert_eq!(metrics["symbols"], 1, "{metrics}");
    assert_eq!(metrics["defect_count"], 0);
    assert_eq!(metrics["readability_issues"], 1);
    assert_eq!(metrics["defects"]["symbol_overlaps"], json!([]));
    assert!(metrics["content"]["width_mm"].as_f64().unwrap() > 0.0);
    assert!(metrics["symbol_fill"].as_f64().unwrap() > 0.0);
    for key in ["junctions", "labels", "pins", "symbols"] {
        assert!(metrics["off_grid"][key].is_u64(), "{metrics}");
    }
    assert!(!session.project().unwrap().has_unsaved_changes());
    // Imported legends may have fixed external appearance overrides. A failed
    // layout repair must restore its field, artwork and placement mutations.
    use foilfern_core::serialization::{List, SerializeObject};
    let before = session.project().unwrap().project();
    let revision = before.revision();
    let circuit = before.circuit().clone();
    let sheets = before.schematics().to_vec();
    let mut before_artwork = List::new("symbols");
    for symbol in before.library().symbols().values() {
        symbol.serialize(&mut before_artwork);
    }
    let error =
        foilfern_mcp::tools::schematic_edit::schematic_tidy(&mut session, Default::default())
            .unwrap_err();
    assert!(error.to_string().contains("rolled back"));
    let after = session.project().unwrap().project();
    assert_eq!(after.circuit(), &circuit);
    assert_eq!(after.schematics(), sheets);
    let mut after_artwork = List::new("symbols");
    for symbol in after.library().symbols().values() {
        symbol.serialize(&mut after_artwork);
    }
    assert_eq!(after_artwork, before_artwork);
    assert_eq!(after.revision(), revision);
}

#[test]
fn kicad_import_routes_coincident_same_net_pads_and_reports_different_net_overlap() {
    use foilfern_mcp::tools::{board_edit, layout, output, routing, write};
    use serde_json::json;

    let temp = tempfile::tempdir().unwrap();
    let schematic = temp.path().join("shared.kicad_sch");
    std::fs::write(
        &schematic,
        r#"
(kicad_sch (version 20260306) (generator "eeschema")
  (lib_symbols
    (symbol "Fixture:Connector"
      (property "Reference" "J" (at 0 0 0) (effects (font (size 1 1))))
      (symbol "Connector_1_1"
        (pin passive line (at -2 0 0) (length 1)
          (name "A" (effects (font (size 1 1)))) (number "A" (effects (font (size 1 1)))))
        (pin passive line (at 2 0 180) (length 1)
          (name "B" (effects (font (size 1 1)))) (number "B" (effects (font (size 1 1))))))))
  (symbol (lib_id "Fixture:Connector") (at 20 20 0) (unit 1)
    (property "Reference" "J1" (at 20 15 0) (effects (font (size 1 1)))))
  (global_label "LINK" (shape input) (at 18 20 0) (effects (font (size 1 1))))
  (global_label "LINK" (shape input) (at 22 20 0) (effects (font (size 1 1)))))
"#,
    )
    .unwrap();
    let pcb = temp.path().join("shared.kicad_pcb");
    let board = r#"
(kicad_pcb (version 20260206)
  (general (thickness 1.6))
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
  (gr_line (start 0 0) (end 40 0) (layer "Edge.Cuts"))
  (gr_line (start 40 0) (end 40 40) (layer "Edge.Cuts"))
  (gr_line (start 40 40) (end 0 40) (layer "Edge.Cuts"))
  (gr_line (start 0 40) (end 0 0) (layer "Edge.Cuts"))
  (footprint "Fixture:Connector" (layer "F.Cu") (at 20 20) (attr smd)
    (property "Reference" "J1" (at 0 2 0) (layer "F.SilkS") (effects (font (size 1 1))))
    (pad "A" smd roundrect (at 0 0) (size 0.6 1.45) (roundrect_rratio 0.25)
      (layers "F.Cu" "F.Mask") (net "LINK"))
    (pad "B" smd roundrect (at 0 0) (size 0.6 1.45) (roundrect_rratio 0.25)
      (layers "F.Cu" "F.Mask") (net "LINK"))))
"#;
    std::fs::write(&pcb, board).unwrap();
    let open = |session: &mut Session, name: &str| {
        project::project_create(
            session,
            serde_json::from_value(json!({
                "name":name, "directory":temp.path().join(name),
                "kicad_schematic":schematic,"kicad_board":pcb
            }))
            .unwrap(),
        )
        .unwrap()
    };

    let mut session = Session::new();
    let created = open(&mut session, "shared");
    let path = created.result["path"].clone();
    let before = layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let wires = before["air_wires"].as_array().unwrap();
    assert_eq!(wires.len(), 1, "{before}");
    assert_eq!(wires[0]["length"], 0.0);
    let history = write::history(&session).unwrap().result;
    let trace = |layer, width| {
        serde_json::from_value(json!({"from":"J1.A","to":"J1.B","layer":layer,"width":width}))
            .unwrap()
    };
    assert!(board_edit::trace_add(&mut session, trace("bottom", 0.2)).is_err());
    assert!(board_edit::trace_add(&mut session, trace("top", 0.7)).is_err());
    assert_eq!(write::history(&session).unwrap().result, history);

    let result = routing::routing_prepare(
        &mut session,
        serde_json::from_value(json!({"nets":["LINK"],"layers":["top"]})).unwrap(),
    )
    .unwrap()
    .result;
    assert_eq!(result["validation"]["acceptable"], true, "{result}");
    assert_eq!(result["validation"]["after"]["unrouted"], 0);
    assert_eq!(
        layout::board_get(&session, Default::default())
            .unwrap()
            .result,
        before
    );
    let args = serde_json::from_value(json!({"candidate":result["candidate"]})).unwrap();
    routing::routing_apply(&mut session, args).unwrap();

    let after = layout::board_get(&session, Default::default())
        .unwrap()
        .result;
    let traces = after["traces"].as_array().unwrap();
    assert_eq!(traces.len(), 1);
    let link = &traces[0];
    assert_eq!(link["from"]["position"], link["to"]["position"]);
    assert_ne!(link["from"]["pad_uuid"], link["to"]["pad_uuid"]);
    assert_eq!(after["devices"], before["devices"]);
    assert_eq!(after["air_wires"], json!([]));
    write::undo_redo(
        &mut session,
        serde_json::from_value(json!({})).unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(
        layout::board_get(&session, Default::default())
            .unwrap()
            .result,
        before
    );
    write::undo_redo(
        &mut session,
        serde_json::from_value(json!({})).unwrap(),
        true,
    )
    .unwrap();
    project::project_save(&mut session, serde_json::from_value(json!({})).unwrap()).unwrap();
    project::project_close(&mut session, serde_json::from_value(json!({})).unwrap()).unwrap();
    project::project_open(
        &mut session,
        serde_json::from_value(json!({"path":path})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        layout::board_get(&session, Default::default())
            .unwrap()
            .result,
        after
    );
    assert_eq!(
        output::drc_run(&mut session, Default::default())
            .unwrap()
            .result["errors"],
        0
    );

    // Preserve the overlapping copper while giving the second pin another net.
    let short = std::fs::read_to_string(&schematic).unwrap().replace(
        r#"global_label "LINK" (shape input) (at 22"#,
        r#"global_label "OTHER" (shape input) (at 22"#,
    );
    std::fs::write(&schematic, short).unwrap();
    let (prefix, _) = board.rsplit_once(r#"(net "LINK")"#).unwrap();
    std::fs::write(&pcb, format!(r#"{prefix}(net "OTHER"))))"#)).unwrap();
    let mut session = Session::new();
    open(&mut session, "short");
    assert!(board_edit::trace_add(&mut session, trace("top", 0.2)).is_err());
    let result = routing::routing_prepare(
        &mut session,
        serde_json::from_value(json!({"nets":["LINK","OTHER"]})).unwrap(),
    )
    .unwrap()
    .result;
    assert_eq!(result["mutation_count"], 0, "{result}");
    let drc = output::drc_run(&mut session, Default::default())
        .unwrap()
        .result;
    assert!(
        drc["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["kind"] == "CopperCopperClearanceViolation"),
        "{drc}"
    );
}

fn native_args(dry_run: bool) -> LibraryImportArgs {
    LibraryImportArgs {
        source: "project".into(),
        dry_run,
        ..args(ImportFormat::Librepcb, "")
    }
}

fn native_workspace(dir: &Path, name: &str) -> (Session, std::path::PathBuf) {
    let mut session = Session::new();
    project::workspace_open(
        &mut session,
        WorkspacePathArgs {
            path: dir.join("ws").to_string_lossy().into_owned(),
        },
        true,
    )
    .unwrap();
    let path = crate::common::copy_test_project(name, dir);
    project::project_open(
        &mut session,
        project::ProjectOpenArgs {
            path: path.to_string_lossy().into_owned(),
        },
    )
    .unwrap();
    let dest = session
        .workspace()
        .unwrap()
        .local_libraries_path()
        .path_to("ProjectParts.lplib");
    (session, dest.as_path().into())
}

// Upstream projects only embed the active resistor symbol. Supply the
// alternate variant from an upstream library, leaving all devices absent.
fn install_alternate_symbol(session: &Session) {
    let source = test_data_dir().join("libraries/Populated Library.lplib");
    let local = session
        .workspace()
        .unwrap()
        .local_libraries_path()
        .path_to("Symbols.lplib");
    std::fs::create_dir_all(local.as_path()).unwrap();
    for file in [".librepcb-lib", "library.lp"] {
        std::fs::copy(source.join(file), local.as_path().join(file)).unwrap();
    }
    let sym = "sym/193ef70d-8dab-4a6c-a672-274c5bf09b68";
    crate::common::copy_dir(&source.join(sym), &local.as_path().join(sym));
    library::library_rescan(session).unwrap();
}

#[test]
fn native_devices_are_editable_copies_with_dependencies_and_step_files() {
    let tmp = tempfile::tempdir().unwrap();
    let (session, dest) = native_workspace(tmp.path(), "DRC");
    let id = "483a71eb-318e-448e-82ff-f02efc4821aa";
    let pkg = "pkg/5d9abd1b-cf0b-4cf7-8666-20a1add9971e";
    let model = format!("{pkg}/2d9f20e6-c3dc-422c-ae1e-e278f6ae8328.step");
    let src = tmp.path().join("DRC/library");
    std::fs::write(src.join(pkg).join("unrelated.txt"), "not a model").unwrap();
    let one = |dry_run| LibraryImportArgs {
        elements: Some(vec!["Resistor 1608 (0603)".into(), id.into()]),
        ..native_args(dry_run)
    };
    let absent = import::library_import(&session, one(false)).unwrap_err();
    assert_eq!(absent.kind, ErrorKind::Conflict);
    assert!(
        absent
            .message
            .contains("193ef70d-8dab-4a6c-a672-274c5bf09b68")
    );
    assert!(!dest.exists());
    install_alternate_symbol(&session);
    let preview = import::library_import(&session, one(true)).unwrap().result;
    assert_eq!(
        preview["workspace_symbols"][0],
        "193ef70d-8dab-4a6c-a672-274c5bf09b68"
    );
    assert_eq!(preview["device_count"], 1);
    assert_eq!(preview["devices"][0]["uuid"], id);
    assert_eq!(preview["installed"], 0);
    assert!(!dest.exists());
    let first = import::library_import(&session, one(false)).unwrap().result;
    assert_eq!(first["installed"], preview["new"]);
    assert!(first["installed"].as_u64().unwrap() >= 4);
    for kind in ["sym", "cmp", "pkg", "dev"] {
        assert!(dest.join(kind).is_dir());
    }
    assert_eq!(
        std::fs::read(src.join(&model)).unwrap(),
        std::fs::read(dest.join(&model)).unwrap()
    );
    assert!(!dest.join(pkg).join("unrelated.txt").exists());
    // An identical request must not even need a writable target.
    std::fs::create_dir(dest.join(".autosave")).unwrap();
    let second = import::library_import(&session, one(false)).unwrap().result;
    assert_eq!(second["installed"], 0);
    assert_eq!(second["reused"], first["elements"]);
    assert_eq!(second["devices"][0]["reused"], true);
    std::fs::remove_dir(dest.join(".autosave")).unwrap();
    // Different model bytes under the same UUID must block unrelated additions too.
    std::fs::write(dest.join(&model), "locally edited model").unwrap();
    let err = import::library_import(&session, native_args(false)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(err.message.contains("STEP"), "{err:?}");
    assert_eq!(std::fs::read_dir(dest.join("dev")).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(dest.join(&model)).unwrap(),
        "locally edited model"
    );
}

#[test]
fn native_device_import_deduplicates_and_preserves_local_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let (session, dest) = native_workspace(tmp.path(), "Nested Planes");
    install_alternate_symbol(&session);
    let bad = LibraryImportArgs {
        elements: Some(vec!["R-1206".into(), "unavailable".into()]),
        ..native_args(false)
    };
    let err = import::library_import(&session, bad).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(!dest.exists());
    let all = import::library_import(&session, native_args(false))
        .unwrap()
        .result;
    assert_eq!(all["device_count"], 5);
    assert_eq!(all["installed"], 12);
    assert_eq!(all["reused"], 1);
    assert_eq!(std::fs::read_dir(dest.join("cmp")).unwrap().count(), 1);
    let path = dest.join("dev/a6a6744d-7d3b-450a-b782-feca43939ca5/device.lp");
    let changed = std::fs::read_to_string(&path)
        .unwrap()
        .replace("R-1206", "Edited device");
    std::fs::write(&path, &changed).unwrap();
    for dry in [true, false] {
        let err = import::library_import(&session, native_args(dry)).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Conflict);
        assert!(err.message.contains("differs"));
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), changed);
}
