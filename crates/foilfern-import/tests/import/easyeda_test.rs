//! Native supplier import vectors are synthetic; live snapshots stay outside the repository.

use foilfern_core::fileio::FileSystem;
use foilfern_core::library::LibraryBaseElement;
use foilfern_import::easyeda;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[test]
fn electrical_source_types_survive_native_fallback_and_roundtrip() {
    use foilfern_core::fileio::{TransactionalDirectory, TransactionalFileSystem};
    use foilfern_core::library::cmp::Component;
    use foilfern_core::library::electrical_metadata::{self, ElectricalMetadata, RoleMapping};
    use std::sync::Arc;
    for (code, role) in [
        ("0", "passive"),
        ("1", "input"),
        ("2", "output"),
        ("3", "inout"),
        ("4", "power"),
    ] {
        let mut raw = source();
        for shape in raw["dataStr"]["shape"].as_array_mut().unwrap() {
            if let Some(text) = shape.as_str().filter(|s| s.starts_with("P~")) {
                *shape = json!(text.replacen("P~show~0~", &format!("P~show~{code}~"), 1));
            }
        }
        let mut native = easyeda::convert(&raw, "C123", &"a".repeat(64)).unwrap();
        let metadata = ElectricalMetadata::read(&native.component)
            .unwrap()
            .unwrap();
        assert_eq!(metadata.source_format, "easyeda_std");
        assert_eq!(metadata.pins.len(), 2);
        for pin in &metadata.pins {
            assert_eq!(pin.source_type, code);
            assert_eq!(pin.imported_role, role);
            assert_eq!(
                pin.mapping,
                if code == "0" {
                    RoleMapping::Unspecified
                } else {
                    RoleMapping::Exact
                }
            );
            let signal = native.component.signals().by_uuid(&pin.signal).unwrap();
            assert_eq!(signal.role().to_str(), role);
            assert!(
                !signal.is_required(),
                "No datasheet connection requirement is supplied"
            );
        }
        let summary = electrical_metadata::review(&native.component).summary;
        assert_eq!(summary.has_gaps, code == "0");
        assert_eq!(summary.unspecified_pins, if code == "0" { 2 } else { 0 });
        assert_eq!(
            summary.source_required_connections,
            foilfern_core::library::electrical_metadata::RequiredConnectionEvidence::NotProvided
        );
        assert_eq!(
            native
                .warnings
                .iter()
                .any(|w| w.contains("Electrical source metadata")),
            code == "0"
        );
        let tmp = super::helpers::TempDir::new();
        let library = super::helpers::create_library(&tmp);
        let id = native.component.metadata().uuid();
        native.install(&library).unwrap();
        let fs = Arc::new(
            TransactionalFileSystem::open_ro(&library.path_to(&format!("cmp/{id}"))).unwrap(),
        );
        let reopened = Component::open(TransactionalDirectory::new(fs, "")).unwrap();
        assert_eq!(
            ElectricalMetadata::read(&reopened).unwrap().unwrap().pins[0].source_type,
            code
        );
    }
}

#[test]
fn electrical_evidence_detects_native_edits_missing_and_corrupt_sidecars() {
    use foilfern_core::library::electrical_metadata::{self, FILE};
    use foilfern_core::types::SignalRole;
    let mut native = easyeda::convert(&source(), "C123", &"b".repeat(64)).unwrap();
    let id = native.component.signals().get(0).unwrap().uuid();
    native
        .component
        .signals_mut()
        .by_uuid_mut(&id)
        .unwrap()
        .set_role(SignalRole::Power);
    let review = electrical_metadata::review(&native.component);
    assert_eq!(
        review.summary.status,
        foilfern_core::library::electrical_metadata::ReviewStatus::Modified
    );
    assert!(review.summary.modified_signals.contains(&id));
    assert!(review.summary.has_gaps);
    native
        .component
        .directory_mut()
        .write(FILE, b"invalid json")
        .unwrap();
    let summary = electrical_metadata::review(&native.component).summary;
    assert_eq!(
        summary.status,
        foilfern_core::library::electrical_metadata::ReviewStatus::Invalid
    );
    assert!(summary.has_gaps);
    native.component.directory_mut().remove_file(FILE).unwrap();
    let summary = electrical_metadata::review(&native.component).summary;
    assert_eq!(
        summary.status,
        foilfern_core::library::electrical_metadata::ReviewStatus::Missing
    );
    assert_eq!(summary.unrecorded_signals, 2);
}

fn source() -> Value {
    json!({
        "dataStr":{"head":{"x":100,"y":100,"c_para":{"pre":"R?","Manufacturer Part":"TEST-123","Manufacturer":"Test maker","Supplier Part":"C123"}},
            "shape":[
                "P~show~0~1~90.25~100~180~pin1~0^^90.25~100^^M90.25,100h5~#000^^1~90~100~0~A~start",
                "P~show~0~2~110~100~0~pin2~0^^110~100^^M110,100h-5~#000^^1~110~100~0~B~start",
                "R~95~95~0~0~10~10~#000~0.5~0~none~box"
            ]},
        "packageDetail":{"dataStr":{"head":{"x":200,"y":200,"license":"Source metadata must be retained"},
            "shape":[
                "PAD~RECT~195.125~200~2~3~1~~1~0~~0~pad1~0",
                "PAD~OVAL~205~200~2~3~1~~2~0~~0~pad2~0"
            ]}}
    })
}

#[test]
fn native_mapping_preserves_fractional_geometry_and_source_identity() {
    let raw = source();
    let hash = "a".repeat(64);
    let mut part = easyeda::convert(&raw, "C123", &hash).unwrap();
    let repeated = easyeda::convert(&raw, "C123", &hash).unwrap();
    assert_eq!(
        part.device.metadata().uuid(),
        repeated.device.metadata().uuid()
    );
    assert_eq!(part.symbol.pins().len(), 2);
    assert_eq!(part.package.pads().len(), 2);
    assert_eq!(part.device.pad_signal_map().len(), 2);
    let fields = part
        .symbol
        .texts()
        .iter()
        .map(|text| text.position())
        .collect::<Vec<_>>();
    assert_eq!(fields.len(), 2);
    assert_ne!(fields[0], fields[1]);
    assert!(fields.iter().all(|position| position.y.to_mm() > 1.27));
    let footprint = part.package.footprints().get(0).unwrap();
    assert!(
        footprint
            .stroke_texts()
            .iter()
            .any(|text| text.text() == "{{NAME}}")
    );
    assert!(
        !footprint
            .stroke_texts()
            .iter()
            .any(|text| text.text() == "REF**")
    );
    assert!(
        part.symbol
            .pins()
            .iter()
            .any(|pin| pin.position().x.to_nm() == -2_476_500)
    );
    assert!(
        part.package
            .footprints()
            .get(0)
            .unwrap()
            .pads()
            .iter()
            .any(|pad| pad.pad().position().x.to_nm() == -1_238_250)
    );
    let selected = part.device.parts().get(0).unwrap();
    assert_eq!(selected.mpn().as_str(), "TEST-123");
    assert_eq!(selected.manufacturer().as_str(), "Test maker");
    assert_eq!(
        selected.attributes().by_name("LCSC", true).unwrap().value(),
        "C123"
    );
    let saved: Value =
        serde_json::from_slice(&part.device.directory().read("easyeda-source.json").unwrap())
            .unwrap();
    assert_eq!(saved, raw);
    let temporary = super::helpers::TempDir::new();
    let library = super::helpers::create_library(&temporary);
    part.install(&library).unwrap();
    let counts = super::helpers::open_all_elements(&library);
    for kind in ["sym", "cmp", "pkg", "dev"] {
        assert_eq!(counts[kind], 1);
    }
    assert!(part.install(&library).is_err());
    super::helpers::check_library_with_upstream_cli(&library);
}

#[test]
fn drawing_labels_do_not_rename_hidden_pins_on_reopen() {
    use foilfern_core::fileio::{TransactionalDirectory, TransactionalFileSystem};
    use foilfern_core::library::cmp::{CmpSigPinDisplayType, Component};
    use foilfern_core::library::electrical_metadata::ElectricalMetadata;
    use foilfern_core::library::sym::Symbol;
    use foilfern_core::types::{Alignment, Angle, HAlign, Layer, Point, VAlign};
    use std::sync::Arc;

    let mut raw = source();
    let shapes = raw["dataStr"]["shape"].as_array_mut().unwrap();
    shapes[1] =
        json!("P~show~4~2~110~100~0~pin2~0^^110~100^^M110,100h-5~#000^^0~110~100~0~VSS~end");
    shapes.push(json!(
        "T~L~102~103~0~#000~~10~ ~ ~ ~comment~IO~1~start~label1~0~pinpart"
    ));
    shapes.push(json!(
        "T~L~99~97~90~#00F~~9pt~bold~normal~middle~comment~Node A~1~end~label2"
    ));
    shapes.push(json!(
        "T~L~99~97~~#00F~~12px~~~~comment~Invisible~0~middle~label3"
    ));
    let hash = "b".repeat(64);
    let mut native = easyeda::convert(&raw, "C123", &hash).unwrap();
    assert!(
        native
            .warnings
            .iter()
            .any(|w| w.contains("VSS") && w.contains("pin 2"))
    );
    assert!(native.warnings.iter().any(|w| w.contains("Drawing labels")));
    let repeated = easyeda::convert(&raw, "C123", &hash).unwrap();
    assert_eq!(native.symbol.texts(), repeated.symbol.texts());
    let temporary = super::helpers::TempDir::new();
    let library = super::helpers::create_library(&temporary);
    native.install(&library).unwrap();
    let reopen = |path: String| {
        let fs = TransactionalFileSystem::open_ro(&library.path_to(&path)).unwrap();
        TransactionalDirectory::new(Arc::new(fs), "")
    };
    let symbol = Symbol::open(reopen(format!("sym/{}", native.symbol.metadata().uuid()))).unwrap();
    let component = Component::open(reopen(format!(
        "cmp/{}",
        native.component.metadata().uuid()
    )))
    .unwrap();
    let metadata = ElectricalMetadata::read(&component).unwrap().unwrap();
    let hidden = metadata.pins.iter().find(|p| p.number == "2").unwrap();
    assert_eq!(hidden.name, "VSS");
    assert_eq!(hidden.source_type, "4");
    let signal = component.signals().by_uuid(&hidden.signal).unwrap();
    assert_eq!(signal.name().as_str(), "VSS");
    let gate = component
        .symbol_variants()
        .get(0)
        .unwrap()
        .symbol_items()
        .by_uuid(&hidden.gate)
        .unwrap();
    let map = gate.pin_signal_map();
    let entry = map.by_uuid(&hidden.pin).unwrap();
    assert_eq!(entry.display_type(), CmpSigPinDisplayType::None);
    assert_eq!(entry.signal_uuid(), Some(hidden.signal));
    assert!(
        map.iter()
            .any(|p| p.display_type() == CmpSigPinDisplayType::ComponentSignal)
    );
    assert_eq!(symbol.texts().len(), 4);
    let label = symbol.texts().iter().find(|t| t.text() == "IO").unwrap();
    assert_eq!(label.layer(), Layer::SYMBOL_OUTLINES);
    assert!(label.locked());
    assert_eq!(label.position(), Point::from_mm(0.508, -0.762).unwrap());
    assert_eq!(label.height().to_nm(), 2_540_000);
    assert_eq!(label.align(), Alignment::new(HAlign::Left, VAlign::Bottom));
    let rotated = symbol
        .texts()
        .iter()
        .find(|t| t.text() == "Node A")
        .unwrap();
    assert_eq!(rotated.rotation(), Angle::from_deg(-90.0).unwrap());
    assert_eq!(rotated.height().to_nm(), 3_048_000);
    assert_eq!(
        rotated.align(),
        Alignment::new(HAlign::Right, VAlign::Center)
    );
    super::helpers::check_library_with_upstream_cli(&library);
}

#[test]
fn literal_comments_reject_ambiguous_text_and_bad_geometry() {
    let literal = "T~L~99~97~~#00F~~12px~~~~comment~Label~1~middle~label1";
    let import = |shape: &str| {
        let mut raw = source();
        raw["dataStr"]["shape"]
            .as_array_mut()
            .unwrap()
            .push(json!(shape));
        easyeda::convert(&raw, "C123", &"b".repeat(64))
    };
    let good = import(literal).unwrap();
    let native = good
        .symbol
        .texts()
        .iter()
        .find(|t| t.text() == "Label")
        .unwrap();
    assert_eq!(native.height().to_nm(), 3_048_000);
    assert_eq!(native.align().h, foilfern_core::types::HAlign::Center);
    for (was, now) in [
        ("~99~", "~NaN~"),
        ("12px", "0pt"),
        ("12px", "-5px"),
        ("12px", "10em"),
        ("~1~", "~x~"),
        ("middle", "near"),
        ("comment", "spice"),
        ("Label", "{{NAME}}"),
        ("Label", "two\nlines"),
        ("Label", ""),
        ("~~~~comment", "~~~invalid~comment"),
    ] {
        assert!(import(&literal.replace(was, now)).is_err(), "{now}");
    }
    assert!(import("T~L~0").is_err());
}

#[test]
fn malformed_geometry_and_incomplete_mapping_are_rejected() {
    for (area, index, value) in [
        (
            "symbol",
            0,
            "P~show~0~1~90.25~100~180~pin1~0^^90.25~100^^M90.25,100h5~#000^^unknown~90~100~0~A~start",
        ),
        (
            "symbol",
            0,
            "P~show~0~1~NaN~100~180~pin1~0^^90.25~100^^M90.25,100h5~#000^^1~90~100~0~A~start",
        ),
        (
            "symbol",
            1,
            "P~show~0~1~110~100~0~pin2~0^^110~100^^M110,100h-5~#000^^1~110~100~0~B~start",
        ),
        ("footprint", 0, "PAD~RECT~195~200~0~3~1~~1~0~~0~pad1~0"),
        ("footprint", 1, "PAD~OVAL~205~200~2~3~1~~3~0~~0~pad2~0"),
        ("footprint", 0, "UNSUPPORTED~something"),
    ] {
        let mut raw = source();
        if area == "symbol" {
            raw["dataStr"]["shape"][index] = json!(value);
        } else {
            raw["packageDetail"]["dataStr"]["shape"][index] = json!(value);
        }
        assert!(
            easyeda::convert(&raw, "C123", &"a".repeat(64)).is_err(),
            "{area} {value}"
        );
    }
}

#[test]
fn reversed_pin_paths_retain_connection_and_filled_svg_paths_retain_arrows() {
    let baseline = easyeda::convert(&source(), "C123", &"a".repeat(64)).unwrap();
    let mut raw = source();
    raw["dataStr"]["shape"][0] =
        json!("P~show~0~1~90.25~100~180~pin1~0^^90.25~100^^M95.25,100h-5~#000^^1~90~100~0~A~start");
    raw["dataStr"]["shape"].as_array_mut().unwrap().push(json!(
        "PT~M95,95L100,100L95,105Z~#880000~1~0~#880000~arrow~0"
    ));
    let converted = easyeda::convert(&raw, "C123", &"a".repeat(64)).unwrap();
    for (old, new) in baseline
        .symbol
        .pins()
        .iter()
        .zip(converted.symbol.pins().iter())
    {
        assert_eq!(old.position(), new.position());
        assert_eq!(old.length(), new.length());
        assert_eq!(old.rotation(), new.rotation());
    }
    assert_eq!(
        converted
            .symbol
            .polygons()
            .iter()
            .filter(|p| p.is_filled())
            .count(),
        1
    );
    raw["dataStr"]["shape"][0] =
        json!("P~show~0~1~90.25~100~180~pin1~0^^90.25~100^^M95.25,100h-4~#000^^1~90~100~0~A~start");
    assert!(easyeda::convert(&raw, "C123", &"a".repeat(64)).is_err());
}

#[test]
fn arcs_keep_their_width_beside_the_helper_points() {
    let mut raw = source();
    // The coils of an inductor, C5366013.
    let shapes = raw["dataStr"]["shape"].as_array_mut().unwrap();
    shapes.push(json!(
        "A~M 92 99.98 A 4 4 0 1 1 100 100.02~~#880000~1~0~none~gge12~0"
    ));
    shapes.push(json!(
        "A~M 100 99.98 A 4 4 0 1 1 108 100.02~100,100~#880000~2~0~none~gge18~0"
    ));
    let baseline = easyeda::convert(&source(), "C123", &"a".repeat(64)).unwrap();
    let converted = easyeda::convert(&raw, "C123", &"a".repeat(64)).unwrap();
    let old = baseline.symbol.polygons().iter().count();
    let coils: Vec<_> = converted.symbol.polygons().iter().skip(old).collect();
    let widths: Vec<_> = coils.iter().map(|p| p.line_width().to_mm()).collect();
    assert_eq!(widths, [0.254, 0.508]);
    assert!(coils.iter().all(|p| !p.is_filled()));
    assert!(coils.iter().all(|p| p.path().vertices().len() > 8));
}

#[test]
#[ignore = "requires an externally cached real EasyEDA source file"]
fn external_source_converts_to_native_library() {
    let path = std::env::var("FOILFERN_EASYEDA_SOURCE").expect("set FOILFERN_EASYEDA_SOURCE");
    let bytes = std::fs::read(path).unwrap();
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    let raw = &envelope["result"];
    let lcsc = raw["dataStr"]["head"]["c_para"]["Supplier Part"]
        .as_str()
        .unwrap();
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut part = easyeda::convert(raw, lcsc, &hash).unwrap();
    if let Ok(file) = std::env::var("FOILFERN_EASYEDA_MODEL") {
        let file = foilfern_core::fileio::FilePath::new(file).unwrap();
        let bytes = std::fs::read(file.as_path()).unwrap();
        let hash: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let reference = easyeda::model_reference(raw).unwrap().unwrap();
        part.attach_step(lcsc, &reference, &file, &hash).unwrap();
        assert_eq!(part.package.models().len(), 1);
    }
    let temporary = super::helpers::TempDir::new();
    let library = super::helpers::create_library(&temporary);
    part.install(&library).unwrap();
    assert_eq!(part.symbol.pins().len(), part.package.pads().len());
    eprintln!(
        "{lcsc}: {} symbol pins, {} package pads, {} mapping entries; warnings {:?}",
        part.symbol.pins().len(),
        part.package.pads().len(),
        part.device.pad_signal_map().len(),
        part.warnings
    );
    super::helpers::open_all_elements(&library);
    super::helpers::check_library_with_upstream_cli(&library);
}

#[test]
fn step_attachment_checks_geometry_hash_and_native_pose() {
    let mut raw = source();
    // High above the board, so that no pad can suggest another position.
    let node = json!({"attrs":{"uuid":"a4b96ad857dc48c08dab3d0efdf20aec","title":"Test model","c_origin":"201,202","c_rotation":"10,20,30","z":"1000"}});
    raw["packageDetail"]["dataStr"]["shape"]
        .as_array_mut()
        .unwrap()
        .push(json!(format!("SVGNODE~{node}")));
    let reference = easyeda::model_reference(&raw).unwrap().unwrap();
    assert_eq!(reference.position_mm, [0.254, -0.508, 25.4]);
    assert_eq!(reference.rotation_deg, [10.0, 20.0, 30.0]);
    let mut malformed = raw.clone();
    let shapes = malformed["packageDetail"]["dataStr"]["shape"]
        .as_array_mut()
        .unwrap();
    shapes.push(shapes.last().unwrap().clone());
    assert!(easyeda::model_reference(&malformed).is_err());
    let mut malformed = raw.clone();
    let mut missing_origin = node.clone();
    missing_origin["attrs"]
        .as_object_mut()
        .unwrap()
        .remove("c_origin");
    *malformed["packageDetail"]["dataStr"]["shape"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap() = json!(format!("SVGNODE~{missing_origin}"));
    assert!(easyeda::model_reference(&malformed).is_err());
    let mut part = easyeda::convert(&raw, "C123", &"a".repeat(64)).unwrap();
    let file = foilfern_core::fileio::FilePath::new(
        super::helpers::test_data_dir().join("unittests/librepcbcommon/OccModelTest/model.step"),
    )
    .unwrap();
    let bytes = std::fs::read(file.as_path()).unwrap();
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(
        part.attach_step("C123", &reference, &file, &"0".repeat(64))
            .is_err()
    );
    assert!(part.package.models().is_empty());
    part.attach_step("C123", &reference, &file, &hash).unwrap();
    assert_eq!(part.package.models().len(), 1);
    let fp = part.package.footprints().get(0).unwrap();
    assert_eq!(fp.model_position().0.to_nm(), 254_000);
    assert_eq!(fp.model_position().1.to_nm(), -508_000);
    assert_eq!(fp.model_position().2.to_nm(), 25_400_000);
    assert_eq!(fp.model_rotation().2.to_deg(), 30.0);
    let model = part.package.models().get(0).unwrap();
    assert_eq!(
        part.package.directory().read(&model.file_name()).unwrap(),
        bytes
    );
    let temporary = super::helpers::TempDir::new();
    let library = super::helpers::create_library(&temporary);
    part.install(&library).unwrap();
    super::helpers::open_all_elements(&library);
}

#[test]
fn a_model_beside_its_pads_is_moved_onto_them() {
    // The model covers both pads at the footprint origin. Its position is
    // given as `x` units of 0.254 mm from there.
    let attach = |x: i32| {
        let mut raw = source();
        let node = json!({"attrs":{"uuid":"a4b96ad857dc48c08dab3d0efdf20aec","title":"Test model","c_origin":format!("{},200", 200 + x)}});
        raw["packageDetail"]["dataStr"]["shape"]
            .as_array_mut()
            .unwrap()
            .push(json!(format!("SVGNODE~{node}")));
        let reference = easyeda::model_reference(&raw).unwrap().unwrap();
        let mut part = easyeda::convert(&raw, "C123", &"a".repeat(64)).unwrap();
        let file = foilfern_core::fileio::FilePath::new(
            super::helpers::test_data_dir()
                .join("unittests/librepcbcommon/OccModelTest/model.step"),
        )
        .unwrap();
        let hash: String = Sha256::digest(std::fs::read(file.as_path()).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let fit = part
            .attach_step("C123", &reference, &file, &hash)
            .unwrap()
            .unwrap();
        let x = part.package.footprints().get(0).unwrap().model_position().0;
        (fit, x.to_mm())
    };
    let (fit, x) = attach(80);
    assert_eq!((fit.given.contact.touched, fit.given.contact.pads), (0, 2));
    assert!(fit.is_improved() && fit.best.contact.is_complete());
    assert_eq!(x, 0.0);
    // A small offset which still covers both pads is the supplier's choice.
    let (fit, x) = attach(1);
    assert!(!fit.is_improved() && fit.given.contact.is_complete());
    assert_eq!(x, 0.254);
}

#[test]
fn polygon_lands_keep_the_actual_rotated_copper_and_explicit_paste() {
    use foilfern_core::geometry::PadShape;
    use foilfern_core::types::{MaskConfig, Point};
    let mut raw = source();
    // Absolute EasyEDA points, including a notch and duplicate corners.
    raw["packageDetail"]["dataStr"]["shape"][0] = json!(
        "PAD~POLYGON~195~200~4~6~1~~1~0~192 198 198 198 198 202 196 202 196 201 196 201 192 201 192 198~90~p1~0~~Y~0~-393.7~0.2"
    );
    let part = easyeda::convert(&raw, "C123", &"a".repeat(64)).unwrap();
    let footprint = part.package.footprints().first().unwrap();
    let pad = footprint.pads().first().unwrap().pad();
    assert_eq!(pad.shape(), PadShape::Custom);
    assert_eq!(pad.custom_shape_outline().vertices().len(), 6);
    assert_eq!(pad.solder_paste_config(), MaskConfig::Off);
    assert_eq!(pad.width().to_nm(), 1_016_000);
    assert_eq!(pad.height().to_nm(), 1_524_000);
    let absolute = pad
        .custom_shape_outline()
        .rotated(pad.rotation(), Point::ORIGIN)
        .translated(pad.position());
    assert!(
        absolute
            .vertices()
            .iter()
            .any(|v| v.pos == Point::from_nm(-1_016_000, -254_000))
    );
    assert_eq!(part.device.pad_signal_map().len(), 2);
    for points in [
        "191 199 192 200 191 201",
        "191 199 196 202 196 199 191 201",
        "195 199 195 200 195 201",
    ] {
        raw["packageDetail"]["dataStr"]["shape"][0] =
            json!(format!("PAD~POLYGON~195~200~4~6~1~~1~0~{points}~0~p1~0"));
        assert!(
            easyeda::convert(&raw, "C123", &"a".repeat(64)).is_err(),
            "{points}"
        );
    }
}

#[test]
fn multi_unit_symbols_share_one_pin_map_and_reject_ambiguous_units() {
    let mut raw = source();
    let pins = raw["dataStr"]["shape"].clone();
    let mut a = raw["dataStr"].clone();
    a["shape"] = json!([pins[0], pins[2]]);
    a["BBox"] = json!({"x":90,"y":94,"width":20,"height":12});
    let mut b = a.clone();
    b["shape"] = json!([pins[1], pins[2]]);
    raw["dataStr"] = a.clone();
    raw["subparts"] = json!([{"dataStr":a},{"dataStr":b}]);
    let hash = "b".repeat(64);
    let part = easyeda::convert(&raw, "C123", &hash).unwrap();
    assert_eq!(part.symbol.pins().len(), 2);
    assert_eq!(part.device.pad_signal_map().len(), 2);
    let mut pins = part.symbol.pins().iter();
    assert!(pins.next().unwrap().position().y > pins.next().unwrap().position().y);
    assert!(
        part.device
            .pad_signal_map()
            .iter()
            .all(|m| m.signal_uuid().is_some())
    );
    let mut duplicate = raw.clone();
    duplicate["subparts"][1] = raw["subparts"][0].clone();
    assert!(easyeda::convert(&duplicate, "C123", &hash).is_err());
    raw["subparts"][1]["dataStr"]["BBox"] = Value::Null;
    assert!(easyeda::convert(&raw, "C123", &hash).is_err());
}

#[test]
fn pins_half_a_grid_step_off_the_source_origin_land_on_the_grid() {
    let mut raw = source();
    // A body centered on the origin puts both pins 1.27 mm off the grid.
    raw["dataStr"]["shape"] = json!([
        "P~show~0~1~85~105~180~pin1~0^^85~105^^M85,105h5~#000^^1~90~105~0~A~start",
        "P~show~0~2~115~105~0~pin2~0^^115~105^^M115,105h-5~#000^^1~110~105~0~B~start",
        "R~90~100~0~0~20~10~#000~0.5~0~none~box"
    ]);
    let hash = "c".repeat(64);
    let part = easyeda::convert(&raw, "C123", &hash).unwrap();
    let on_grid = |nm: i64| nm % 2_540_000 == 0;
    let pins: Vec<_> = part.symbol.pins().iter().map(|p| p.position()).collect();
    assert_eq!(pins.len(), 2);
    assert!(
        pins.iter()
            .all(|p| on_grid(p.x.to_nm()) && on_grid(p.y.to_nm())),
        "{pins:?}"
    );
    // The drawing keeps its geometry: the pins stay 30 units apart.
    assert_eq!((pins[0].x.to_nm() - pins[1].x.to_nm()).abs(), 7_620_000);
    assert!(
        !part
            .warnings
            .iter()
            .any(|w| w.contains("off the 2.54 mm grid"))
    );
    // Pins that disagree keep the source origin and are reported.
    let mixed = easyeda::convert(&source(), "C123", &hash).unwrap();
    assert!(
        mixed
            .warnings
            .iter()
            .any(|w| w.contains("1 source pin(s) stay off the 2.54 mm grid")),
        "{:?}",
        mixed.warnings
    );
}

#[test]
fn a_supplier_pdf_named_for_the_part_becomes_its_datasheet() {
    use foilfern_core::library::LibraryElement;
    let datasheet = |part: &easyeda::NativePart| -> Vec<String> {
        part.component
            .element_metadata()
            .resources()
            .iter()
            .chain(part.device.element_metadata().resources().iter())
            .filter(|r| r.media_type() == "application/pdf")
            .map(|r| r.url().clone())
            .collect()
    };
    let hash = "d".repeat(64);
    let own = "https://atta.szlcsc.com/upload/public/pdf/source/20191118/C123_205392910665CE42.pdf";
    let mut raw = source();
    raw["packageDetail"]["dataStr"]["head"]["c_para"] = json!({"link": own});
    let part = easyeda::convert(&raw, "C123", &hash).unwrap();
    assert!(
        datasheet(&part).contains(&own.to_owned()),
        "{:?}",
        datasheet(&part)
    );
    // The PDF of another part that shares the footprint, or a product page,
    // is not this part's datasheet.
    for link in [
        "https://atta.szlcsc.com/upload/public/pdf/source/20180521/C216647_DB6DD3A9.pdf",
        "https://item.szlcsc.com/347874.html",
        "http://example.com/C123.pdf",
    ] {
        raw["packageDetail"]["dataStr"]["head"]["c_para"] = json!({"link": link});
        let part = easyeda::convert(&raw, "C123", &hash).unwrap();
        assert!(
            datasheet(&part).is_empty(),
            "{link}: {:?}",
            datasheet(&part)
        );
    }
}

#[test]
fn metric_land_rows_lose_the_rounding_of_the_source_units() {
    let mut raw = source();
    // A 0.5 mm row of 0.25 mm lands and a 0.6 mm slot as EasyEDA stores them.
    raw["packageDetail"]["dataStr"]["shape"] = json!([
        "PAD~ELLIPSE~198.0315~200~0.9843~0.9843~1~~1~0~~0~pad1~0",
        "PAD~ELLIPSE~200~200~0.9843~0.9843~1~~2~0~~0~pad2~0",
        "PAD~OVAL~201.968~200~3.937~7.874~11~~2~1.1811~~0~pad3~6.2992",
    ]);
    let part = easyeda::convert(&raw, "C123", &"a".repeat(64)).unwrap();
    let footprint = part.package.footprints().get(0).unwrap();
    let mut lands: Vec<_> = footprint
        .pads()
        .iter()
        .map(|pad| {
            let p = pad.pad();
            let drill = p.holes().iter().next().map(|h| h.diameter().to_nm());
            (p.position().x.to_nm(), p.width().to_nm(), drill)
        })
        .collect();
    lands.sort();
    assert_eq!(
        lands,
        [
            (-500_000, 250_000, None),
            (0, 250_000, None),
            (500_000, 1_000_000, Some(600_000)),
        ]
    );
}
