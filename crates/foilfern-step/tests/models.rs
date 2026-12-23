//! Upstream OccModelTest inputs through the guarded application API.
use foilfern_step::StepModel;
use std::path::Path;

#[test]
fn board_only_export_is_read_only() {
    use foilfern_core::{
        fileio::{FilePath, TransactionalDirectory, TransactionalFileSystem, ZipArchive},
        project::ProjectLoader,
    };
    use std::{collections::BTreeMap, sync::Arc};
    fn contents(bytes: Vec<u8>) -> BTreeMap<String, Vec<u8>> {
        let mut archive = ZipArchive::from_bytes(bytes).unwrap();
        (0..archive.len())
            .map(|i| (archive.file_name(i).unwrap(), archive.read_file(i).unwrap()))
            .collect()
    }
    let root = Path::new(env!("LIBREPCB_UPSTREAM_DIR"))
        .join("tests/data/projects/Project With Two Boards");
    let fs = Arc::new(TransactionalFileSystem::open_ro(&FilePath::new(root).unwrap()).unwrap());
    let name = fs
        .files("")
        .into_iter()
        .find(|name| name.ends_with(".lpp"))
        .unwrap();
    let project = ProjectLoader::new()
        .open(TransactionalDirectory::new(fs.clone(), ""), &name)
        .unwrap();
    let before = contents(fs.export_to_zip(None).unwrap());
    let revision = project.revision();
    let model = StepModel::from_board(&project, &project.boards()[0], None).unwrap();
    assert!(model.solid_count() > 0);
    assert_eq!(
        StepModel::from_step(&model.to_step().unwrap())
            .unwrap()
            .solid_count(),
        model.solid_count()
    );
    // A selected but empty model cannot count as represented in an assembly.
    let mut data = foilfern_core::project::board::BoardPhysicalGeometry::from_project(
        &project,
        &project.boards()[0],
        None,
    )
    .unwrap();
    data.devices
        .push(foilfern_core::project::board::PhysicalDevice {
            component: foilfern_core::project::ComponentInstanceId(
                foilfern_core::types::Uuid::new_random(),
            ),
            name: "U-empty".into(),
            package: foilfern_core::types::Uuid::new_random(),
            model: foilfern_core::types::Uuid::new_random(),
            transform: Default::default(),
            model_position: Default::default(),
            model_rotation: Default::default(),
            marking: Vec::new(),
        });
    let source = std::fs::read_to_string(
        Path::new(env!("LIBREPCB_UPSTREAM_DIR"))
            .join("tests/data/unittests/librepcbcommon/OccModelTest/model.step"),
    )
    .unwrap();
    let header = source.split_once("DATA;").unwrap().0;
    let empty = format!("{header}DATA;\n#1=(LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.));\n#2=(GEOMETRIC_REPRESENTATION_CONTEXT(3) GLOBAL_UNIT_ASSIGNED_CONTEXT((#1)) REPRESENTATION_CONTEXT('',''));\nENDSEC;\nEND-ISO-10303-21;").into_bytes();
    assert!(StepModel::from_step(&empty).is_err());
    let error = StepModel::from_component_source(&data, |_, _| Ok(empty.to_vec()))
        .err()
        .unwrap();
    assert!(error.to_string().contains("U-empty"));
    assert!(error.to_string().contains("no supported solids"));
    let error = StepModel::from_component_source(&data, |_, _| {
        Err(foilfern_step::Error::Geometry(
            "unavailable resource".into(),
        ))
    })
    .err()
    .unwrap();
    assert!(error.to_string().contains("U-empty"));
    assert_eq!(project.revision(), revision);
    assert_eq!(contents(fs.export_to_zip(None).unwrap()), before);
}

#[test]
fn a_placement_listed_beside_its_solid_is_no_loss() {
    let step = include_str!("data/placement-beside-solid.step");
    assert_eq!(
        StepModel::from_step(step.as_bytes()).unwrap().solid_count(),
        1
    );
    // A point is neither a solid nor a placement, so something may be missing.
    let items = "ADVANCED_BREP_SHAPE_REPRESENTATION('',(#167,#163)";
    assert!(step.contains(items));
    let point = step.replace(items, &items.replace("#167", "#164"));
    assert!(point.contains("#164=CARTESIAN_POINT"));
    let error = StepModel::from_step(point.as_bytes()).err().unwrap();
    assert!(error.to_string().contains("#164"), "{error}");
}

#[test]
fn a_part_stands_the_same_whichever_side_its_placement_begins_with() {
    // A box of 2 x 1 x 0.5 mm, turned by 90 degrees and moved to (10, 20, 3).
    let part_first = include_str!("data/part-in-assembly.step").to_owned();
    let swap = |text: String, from: &str, to: &str| {
        assert!(text.contains(from));
        text.replace(from, to)
    };
    // SolidWorks writes the assembly first.
    let assembly_first = swap(part_first.clone(), "('','',#167,#181)", "('','',#181,#167)");
    let assembly_first = swap(assembly_first, "('','',#168,#182)", "('','',#182,#168)");
    for step in [part_first, assembly_first] {
        let model = StepModel::from_step(step.as_bytes()).unwrap();
        let surfaces = model.triangle_surfaces(0.01).unwrap();
        let mut low = [f32::INFINITY; 3];
        let mut high = [f32::NEG_INFINITY; 3];
        for point in surfaces.iter().flat_map(|s| &s.positions) {
            for axis in 0..3 {
                low[axis] = low[axis].min(point[axis]);
                high[axis] = high[axis].max(point[axis]);
            }
        }
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4);
        assert!(near(low, [9.5, 19., 3.]), "{low:?}");
        assert!(near(high, [10.5, 21., 3.5]), "{high:?}");
    }
}

#[test]
fn upstream_models_export_and_mesh_without_a_display() {
    let root = Path::new(env!("LIBREPCB_UPSTREAM_DIR"))
        .join("tests/data/unittests/librepcbcommon/OccModelTest");
    for (name, solids) in [("colors.step", 5), ("model.step", 1)] {
        let original = std::fs::read(root.join(name)).unwrap();
        let model = StepModel::from_step(&original).unwrap();
        let minified = foilfern_step::minify_step(&original).unwrap();
        assert!(minified.len() < original.len());
        if name == "model.step" {
            assert_eq!(minified.len(), 18_336);
        }
        assert_eq!(foilfern_step::minify_step(&minified).unwrap(), minified);
        let compact = StepModel::from_step(&minified).unwrap();
        assert_eq!(compact.solid_count(), solids);
        assert_eq!(
            compact.tessellation_stats(0.01).unwrap(),
            model.tessellation_stats(0.01).unwrap()
        );
        assert_eq!(model.solid_count(), solids);
        let bytes = model.to_step().unwrap();
        let again = StepModel::from_step(&bytes).unwrap();
        assert_eq!(again.solid_count(), solids);
        let (obj, mtl) = again.to_obj(0.01).unwrap();
        let (meshes, materials) = tobj::load_obj_buf(
            &mut std::io::Cursor::new(obj),
            &tobj::LoadOptions::default(),
            |_| tobj::load_mtl_buf(&mut std::io::Cursor::new(mtl.as_bytes())),
        )
        .unwrap();
        assert!(meshes.iter().any(|mesh| !mesh.mesh.indices.is_empty()));
        let materials = materials.unwrap();
        assert!(materials.len() >= 2);
        let stats = again.tessellation_stats(0.01).unwrap();
        assert_eq!(
            stats.vertices,
            meshes.iter().map(|m| m.mesh.indices.len()).sum::<usize>()
        );
        assert!(stats.colors >= 2);
        let surfaces = again.triangle_surfaces(0.01).unwrap();
        let vertices: usize = surfaces.iter().map(|s| s.positions.len()).sum();
        assert_eq!(vertices, stats.vertices);
        for surface in &surfaces {
            assert_eq!(surface.positions.len(), surface.normals.len());
            assert_eq!(surface.positions.len() % 3, 0);
            assert!(surface.positions.iter().flatten().all(|v| v.is_finite()));
            for normal in &surface.normals {
                let length: f32 = normal.iter().map(|v| v * v).sum();
                assert!((length - 1.).abs() < 1e-4);
            }
            assert!(materials.iter().any(|material| {
                material.diffuse == Some(surface.material.color.map(|v| v as f32))
                    && material.dissolve == Some(surface.material.opacity as f32)
            }));
        }
        if name == "colors.step" {
            assert_eq!(stats.colors, 5);
        }
        assert!(again.tessellation_stats(0.).is_err());
        assert!(again.to_obj(f64::NAN).is_err());
        assert!(again.triangle_surfaces(f64::NAN).is_err());
    }
}
