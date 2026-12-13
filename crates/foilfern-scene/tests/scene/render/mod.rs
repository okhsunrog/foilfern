//! Renders every schematic page and board (both sides) of the upstream test
//! projects and checks that the images show something. The PNGs are
//! written to `<CARGO_TARGET_TMPDIR>/renders/` for visual inspection.

mod export;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use foilfern_core::application::file_format_version;
use foilfern_core::fileio::{FilePath, TransactionalDirectory, TransactionalFileSystem};
use foilfern_core::project::{Project, ProjectLoader};
use foilfern_scene::foilfern_canvas::peniko::Color;
use foilfern_scene::{
    BoardScene, BoardSceneLayer, BoardSide, ColorScheme, RenderOptions, RenderSize, RgbaImage,
    SchematicScene, render_board_png, render_board_scene, render_schematic_png,
    render_schematic_scene,
};

fn projects_dir() -> PathBuf {
    Path::new(env!("LIBREPCB_UPSTREAM_DIR")).join("tests/data/projects")
}

fn output_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("renders");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Opens a project (upgrading older formats in memory); returns whether it
/// has the current file format.
fn open(dir: &Path) -> (Project, bool) {
    let version = std::fs::read(dir.join(".librepcb-project")).unwrap();
    let is_current =
        version.split(|&b| b == b'\n').next() == Some(file_format_version().to_string().as_bytes());
    let lpp = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.ends_with(".lpp"))
        .expect("*.lpp file");
    let fs = TransactionalFileSystem::open_ro(&FilePath::new(dir).unwrap()).unwrap();
    let directory = TransactionalDirectory::new(Arc::new(fs), "");
    let project = ProjectLoader::new()
        .open(directory, &lpp)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    (project, is_current)
}

fn projects() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(projects_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join(".librepcb-project").exists())
        .collect();
    dirs.sort();
    dirs
}

/// Number of pixels differing from the background.
fn painted_pixels(img: &RgbaImage, background: Color) -> usize {
    let bg = background.to_rgba8();
    img.data
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| {
            px.iter()
                .zip([bg.r, bg.g, bg.b, bg.a])
                .any(|(a, b)| a.abs_diff(b) > 8)
        })
        .count()
}

fn slug(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

const OPTIONS: RenderOptions = RenderOptions {
    size: RenderSize::Fit {
        width: 1200,
        height: 900,
    },
    margin: 20.0,
    background: None,
};

#[test]
fn render_all_test_projects() {
    let out = output_dir();
    let mut current = 0;
    let mut rendered = 0;
    for dir in projects() {
        let (project, is_current) = open(&dir);
        current += usize::from(is_current);
        let name = slug(&dir.file_name().unwrap().to_string_lossy());
        for (index, sch) in project.schematics().iter().enumerate() {
            let scene =
                SchematicScene::build(&project, sch.id(), &ColorScheme::SCHEMATIC_LIGHT).unwrap();
            assert!(
                scene.warnings().is_empty(),
                "{name} schematic {index}: {:?}",
                scene.warnings()
            );
            let img = render_schematic_scene(&scene, &OPTIONS).unwrap();
            assert_eq!(img.data.len(), 1200 * 900 * 4);
            if !scene.scene().is_empty() {
                let painted = painted_pixels(&img, scene.background());
                assert!(painted > 500, "{name} schematic {index}: {painted} pixels");
            }
            std::fs::write(
                out.join(format!("{name}-sch{index}.png")),
                img.to_png().unwrap(),
            )
            .unwrap();
            rendered += 1;
        }
        for (index, board) in project.boards().iter().enumerate() {
            // Both sides of the first board, the top of the others (the DRC
            // project has 30 boards).
            let sides: &[BoardSide] = if index == 0 {
                &[BoardSide::Top, BoardSide::Bottom]
            } else {
                &[BoardSide::Top]
            };
            for &side in sides {
                let mut scene =
                    BoardScene::build(&project, board.id(), side, &ColorScheme::BOARD_DARK)
                        .unwrap();
                assert!(
                    scene.warnings().is_empty(),
                    "{name} board {index}: {:?}",
                    scene.warnings()
                );
                let img = render_board_scene(&mut scene, &OPTIONS).unwrap();
                if !scene.scene().is_empty() {
                    let painted = painted_pixels(&img, scene.background());
                    assert!(painted > 500, "{name} board {index}: {painted} pixels");
                }
                std::fs::write(
                    out.join(format!("{name}-brd{index}-{side:?}.png")),
                    img.to_png().unwrap(),
                )
                .unwrap();
                rendered += 1;
            }
        }
    }
    assert!(current >= 5, "only {current} current-format projects");
    assert!(rendered >= 10, "only {rendered} images");
}

#[test]
fn png_api() {
    let (project, _) = open(&projects_dir().join("Nested Planes"));
    let sch = project.schematics()[0].id();
    let png = render_schematic_png(&project, sch, &RenderOptions::default()).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let decoder = png::Decoder::new(std::io::Cursor::new(&png));
    let reader = decoder.read_info().unwrap();
    assert_eq!(reader.info().width, 1600);
    assert_eq!(reader.info().height, 1200);

    let board = project.boards()[0].id();
    let png = render_board_png(
        &project,
        board,
        BoardSide::Bottom,
        &RenderOptions {
            size: RenderSize::Dpi(300.0),
            margin: 10.0,
            background: Some(Color::WHITE),
        },
    )
    .unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(&png));
    let reader = decoder.read_info().unwrap();
    // A few centimetres at 300 DPI.
    assert!(reader.info().width > 100 && reader.info().width < 16384);
}

#[test]
fn layer_visibility() {
    let (project, _) = open(&projects_dir().join("Gerber Test"));
    let board = project.boards()[0].id();
    let mut scene =
        BoardScene::build(&project, board, BoardSide::Top, &ColorScheme::BOARD_DARK).unwrap();
    let full = render_board_scene(&mut scene, &OPTIONS).unwrap();
    for layer in scene.layers().to_vec() {
        if layer != BoardSceneLayer::Board(foilfern_core::types::Layer::BOARD_OUTLINES) {
            scene.set_scene_layer_visible(layer, false);
        }
    }
    let outline_only = render_board_scene(&mut scene, &OPTIONS).unwrap();
    let bg = scene.background();
    assert!(painted_pixels(&outline_only, bg) > 0);
    assert!(painted_pixels(&outline_only, bg) < painted_pixels(&full, bg));
}

#[test]
fn device_symbols_respect_hidden_pin_names_without_hiding_pad_numbers() {
    use foilfern_scene::{SymbolScene, SymbolSceneObject, default_stroke_font};
    use std::collections::BTreeMap;
    let (project, _) = open(&projects_dir().join("DRC"));
    let symbol = project
        .library()
        .symbols()
        .values()
        .find(|s| !s.pins().is_empty())
        .unwrap();
    let pin = symbol.pins().iter().next().unwrap();
    let key = SymbolSceneObject::Pin(pin.uuid());
    let font = default_stroke_font();
    let count = |numbers, names| {
        SymbolScene::build_with_pin_labels(
            symbol,
            font.as_ref(),
            &ColorScheme::SCHEMATIC_LIGHT,
            numbers,
            names,
        )
        .items_of(key)
        .len()
    };
    let empty = BTreeMap::new();
    let numbers = BTreeMap::from([(pin.uuid(), "1".to_string())]);
    let names = BTreeMap::from([(pin.uuid(), "ALIAS".to_string())]);
    let line = count(&empty, &empty);
    let numbered = count(&numbers, &empty);
    let named = count(&numbers, &names);
    assert!(numbered > line);
    assert!(named > numbered);
}

#[test]
fn mm_to_px_matches_drawn_centers_in_fitted_cropped_and_mirrored_images() {
    use foilfern_core::types::Point;
    use foilfern_scene::foilfern_canvas::{
        Item, Layer, LayerId, Scene, Style,
        kurbo::{Affine, Circle, Point as P},
    };
    use foilfern_scene::{
        render_board_region_with_transform, render_board_scene_with_transform,
        render_schematic_region_with_transform, render_schematic_scene_with_transform,
    };
    let markers = [
        (P::new(1.13, 9.84), [252, 50, 0]),
        (P::new(16.74, 3.28), [12, 14, 244]),
    ];
    let place = |scene: &mut Scene| {
        scene.clear();
        for (i, (p, [r, g, b])) in markers.into_iter().enumerate() {
            let layer = LayerId(1000 + i as u16);
            scene.set_layer(layer, Layer::new(Color::from_rgba8(r, g, b, 255)));
            scene.insert(Item::new(layer, Circle::new(p, 0.6), Style::fill()));
        }
    };
    let check = |(image, map): (RgbaImage, Affine), mirrored: bool| {
        let png = image.to_png().unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        let [a, b, c, d, tx, ty] = map.as_coeffs();
        assert_eq!((b, c, tx.fract(), ty.fract()), (0., 0., 0., 0.));
        assert_eq!(a < 0., mirrored);
        assert!(d < 0.);
        for (p, color) in markers {
            let (mut x, mut y, mut count) = (0., 0., 0.);
            for (px, py, rgb) in image.enumerate_pixels() {
                if rgb.0 == color {
                    x += f64::from(px) + 0.5;
                    y += f64::from(py) + 0.5;
                    count += 1.;
                }
            }
            assert!(count > 40., "Missing marker at {p:?}");
            let actual = P::new(x / count, y / count);
            let expected = map * p;
            assert!(
                actual.distance(expected) < 0.2,
                "{actual:?} vs {expected:?}"
            );
        }
    };
    let (project, _) = open(&projects_dir().join("Nested Planes"));
    let options = RenderOptions {
        size: RenderSize::Fit {
            width: 509,
            height: 385,
        },
        margin: 19.2,
        background: None,
    };
    let mut scene = SchematicScene::build(
        &project,
        project.schematics()[0].id(),
        &ColorScheme::SCHEMATIC_LIGHT,
    )
    .unwrap();
    place(scene.scene_mut());
    check(
        render_schematic_scene_with_transform(&scene, &options).unwrap(),
        false,
    );
    check(
        render_schematic_region_with_transform(
            &scene,
            Point::from_nm(-1_000_000, 1_000_000),
            Point::from_nm(22_000_000, 12_000_000),
            405,
            353,
        )
        .unwrap(),
        false,
    );
    for side in [BoardSide::Top, BoardSide::Bottom] {
        let mut scene = BoardScene::build(
            &project,
            project.boards()[0].id(),
            side,
            &ColorScheme::BOARD_DARK,
        )
        .unwrap();
        place(scene.scene_mut());
        check(
            render_board_scene_with_transform(&mut scene, &options).unwrap(),
            side == BoardSide::Bottom,
        );
        check(
            render_board_region_with_transform(
                &scene,
                Point::from_nm(-1_000_000, 1_000_000),
                Point::from_nm(22_000_000, 12_000_000),
                405,
                353,
            )
            .unwrap(),
            side == BoardSide::Bottom,
        );
        // The second marker falls in a letterbox bar, first horizontally
        // and then vertically. Drawing over the full frame would leak it.
        for (min, max, width, height) in [
            (
                Point::from_nm(0, 1_000_000),
                Point::from_nm(14_000_000, 12_000_000),
                560,
                220,
            ),
            (
                Point::from_nm(-1_000_000, 7_000_000),
                Point::from_nm(22_000_000, 12_000_000),
                460,
                360,
            ),
        ] {
            let (image, _) =
                render_board_region_with_transform(&scene, min, max, width, height).unwrap();
            let (colors, _) = image.data.as_chunks::<4>();
            assert!(colors.iter().any(|p| p[..3] == markers[0].1));
            assert!(!colors.iter().any(|p| p[..3] == markers[1].1));
            assert!(matches!(
                render_board_region_with_transform(&scene, max, min, width, height),
                Err(foilfern_scene::Error::InvalidRegion),
            ));
        }
    }
}
