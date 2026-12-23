//! What is printed on a chip. Models of packages are shared by hundreds of
//! parts, so they carry no name. The text belongs to the part and is put onto
//! the top of its body, turned so that pin 1 is at the lower left.

use anyhow::{Context, Result};
use bevy::math::{Vec2, Vec3};
use foilfern_core::font::StrokeFont;
use foilfern_core::types::{Angle, Length, PositiveLength};
use foilfern_render3d::{MeshPart, SurfaceRole};
use serde::Deserialize;

use crate::board::{Pose, bounds};
use crate::shapes::Triangles;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marking {
    /// Lines as in the datasheet.
    pub lines: Vec<String>,
    /// Date code, at the lower right of a large package.
    #[serde(default)]
    pub date: String,
}

/// Everything this close to the highest point is on the top face, millimeters.
const TOP: f32 = 0.05;
/// The mark of a laser on epoxy.
const LASER: [f32; 4] = [0.53, 0.54, 0.54, 1.];
/// Distance of the grains of the epoxy.
const GRAIN: f32 = 0.055;

/// The top of a body in the coordinates of its footprint: middle, half of its
/// size and height above the board.
struct Face {
    middle: Vec2,
    half: Vec2,
    z: f32,
    color: [f32; 4],
}

/// Finds the top face of a body on a board of this thickness.
fn top(body: &[&MeshPart], pose: Pose, board: f32) -> Option<Face> {
    let local = |p: &[f32; 3]| Vec3::from(pose.back(*p, board));
    let points = body.iter().flat_map(|p| &p.positions);
    let z = points.map(|p| local(p).z).fold(f32::MIN, f32::max);
    // The largest color up there is the body, others are prints of a supplier.
    body.iter()
        .filter_map(|part| {
            let mut corners = Vec::new();
            let mut area = 0.;
            for t in part.positions.as_chunks::<3>().0 {
                let t = t.each_ref().map(local);
                if t.iter().all(|p| p.z > z - TOP) {
                    let [a, b, c] = t.map(Vec3::truncate);
                    area += (b - a).perp_dot(c - a).abs();
                    corners.extend([a, b, c]);
                }
            }
            let (low, high) = bounds(corners)?;
            let face = Face {
                middle: (low + high) / 2.,
                half: (high - low) / 2.,
                z,
                color: part.color,
            };
            Some((area, face))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, face)| face)
}

/// The quarter turn which brings pin 1 to the lower left of the text.
fn turn(pin: Option<Vec2>, face: &Face) -> f32 {
    let Some(pin) = pin.map(|p| p - face.middle) else {
        // Along the longer side.
        return if face.half.y > face.half.x { 90. } else { 0. };
    };
    [0_f32, 90., 180., 270.]
        .into_iter()
        .max_by(|a, b| {
            let low = |turn: f32| {
                let p = Vec2::from_angle(-turn.to_radians()).rotate(pin);
                (-p.x).min(-p.y)
            };
            low(*a).total_cmp(&low(*b))
        })
        .unwrap_or(0.)
}

/// Text as lines with round ends, and its width.
fn text(font: &StrokeFont, line: &str, height: f32) -> Result<(Vec<(Vec2, Vec2)>, f32)> {
    let size = PositiveLength::new(Length::from_mm(f64::from(height))?)?;
    let gap = Length::from_mm(f64::from(height) * 0.3)?;
    let stroked = font.stroke_line(line, size, gap);
    let tolerance = PositiveLength::new(Length::from_mm(0.005)?)?;
    let mut out = Vec::new();
    for path in stroked.paths {
        let path = path.flattened_arcs(tolerance);
        let points: Vec<Vec2> = path
            .vertices()
            .iter()
            .map(|v| Vec2::new(v.pos.x.to_mm() as f32, v.pos.y.to_mm() as f32))
            .collect();
        debug_assert!(path.vertices().iter().all(|v| v.angle == Angle::DEG0));
        out.extend(points.windows(2).map(|w| (w[0], w[1])));
    }
    Ok((out, stroked.width.to_mm() as f32))
}

/// A flat rectangle of cast epoxy. Its normals tremble like the grain of the
/// mold, so that light does not slide over it as over glass.
fn epoxy(half: Vec2, z: f32) -> Triangles {
    let cells = (half * 2. / GRAIN)
        .ceil()
        .clamp(Vec2::ONE, Vec2::splat(160.));
    let (columns, rows) = (cells.x as usize, cells.y as usize);
    let mut seed = 0x9e37_79b9_u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as f32 / u32::MAX as f32 - 0.5) * 0.16
    };
    let normals: Vec<[f32; 3]> = (0..(columns + 1) * (rows + 1))
        .map(|_| Vec3::new(noise(), noise(), 1.).normalize().to_array())
        .collect();
    let mut out = Triangles::default();
    for y in 0..rows {
        for x in 0..columns {
            for (dx, dy) in [(0, 0), (1, 0), (1, 1), (0, 0), (1, 1), (0, 1)] {
                let (i, k) = (x + dx, y + dy);
                let at = Vec2::new(i as f32, k as f32) / cells * half * 2. - half;
                out.positions.push([at.x, at.y, z]);
                out.normals.push(normals[k * (columns + 1) + i]);
            }
        }
    }
    out
}

/// The mark of pin 1: flat, but with the normals of a shallow bowl.
fn bowl(middle: Vec2, radius: f32, z: f32) -> Triangles {
    const SIDES: usize = 40;
    const RINGS: usize = 6;
    let point = |ring: usize, side: usize| {
        let out = Vec2::from_angle(side as f32 / SIDES as f32 * std::f32::consts::TAU);
        let share = ring as f32 / RINGS as f32;
        // Steep at the edge, even at the bottom.
        let slope = 1.1 * share.powi(4);
        let normal = (-out * slope).extend(1.).normalize();
        let at = middle + out * radius * share;
        ([at.x, at.y, z], normal.to_array())
    };
    let mut out = Triangles::default();
    for ring in 0..RINGS {
        for side in 0..SIDES {
            for (dr, ds) in [(0, 0), (1, 0), (1, 1), (0, 0), (1, 1), (0, 1)] {
                let (position, normal) = point(ring + dr, side + ds);
                out.positions.push(position);
                out.normals.push(normal);
            }
        }
    }
    out
}

/// The marking of a part whose model is `body`, on a board of this thickness.
/// `pin` is pin 1 in the coordinates of the footprint.
pub fn build(
    marking: &Marking,
    body: &[&MeshPart],
    pose: Pose,
    board: f32,
    pin: Option<Vec2>,
    font: &StrokeFont,
) -> Result<Vec<MeshPart>> {
    let name = &body.first().context("the part has no 3D model")?.name;
    let face = top(body, pose, board).context("the model has no top face")?;
    let quarter = turn(pin, &face);
    // Size of the face as the reader of the text sees it.
    let size = if quarter % 180. == 0. {
        face.half
    } else {
        Vec2::new(face.half.y, face.half.x)
    } * 2.;
    let large = size.y > 4.;
    let longest = marking
        .lines
        .iter()
        .map(|l| Ok(text(font, l, 1.)?.1))
        .collect::<Result<Vec<f32>>>()?
        .into_iter()
        .fold(0.5, f32::max);
    let rows = marking.lines.len().max(1) as f32;
    let (wide, high) = if large { (0.66, 0.4) } else { (0.62, 0.5) };
    let height = (size.x * wide / longest)
        .min(size.y * high / (rows * 1.45 - 0.45))
        .min(1.1);
    let step = height * 1.45;
    let mut print = Triangles::default();
    let mut write = |line: &str, height: f32, at: Vec2, from: f32| -> Result<()> {
        let (strokes, width) = text(font, line, height)?;
        let start = at - Vec2::new(width * from, 0.);
        for (a, b) in strokes {
            print.capsule(start + a, start + b, height * 0.14, face.z + 0.006, 1.);
        }
        Ok(())
    };
    for (i, line) in marking.lines.iter().enumerate() {
        // Large packages are filled from the upper left, small ones centered.
        let (at, from) = if large {
            let top = size.y * 0.4 - height;
            (Vec2::new(-size.x * 0.36, top - step * i as f32), 0.)
        } else {
            let block = step * (rows - 1.) + height;
            (Vec2::new(0., block / 2. - height - step * i as f32), 0.5)
        };
        write(line, height, at, from)?;
    }
    if large && !marking.date.is_empty() {
        let at = Vec2::new(size.x * 0.36, -size.y * 0.16);
        write(&marking.date, height * 0.85, at, 1.)?;
    }
    // A clean face covers prints of the supplier and the flat mark of pin 1.
    let half = size / 2.;
    let cover = epoxy(half, face.z + 0.002);
    let dimple = if pin.is_some() {
        let radius = (size.min_element() * 0.055).clamp(0.09, 0.45);
        let inset = radius + size.min_element() * if large { 0.09 } else { 0.07 };
        bowl(-half + inset, radius, face.z + 0.004)
    } else {
        Triangles::default()
    };
    let around = Vec2::from_angle(quarter.to_radians());
    let part = |triangles: Triangles, color: [f32; 4], roughness: f32| MeshPart {
        name: name.clone(),
        role: SurfaceRole::Device,
        color,
        metallic: 0.,
        roughness,
        positions: triangles
            .positions
            .into_iter()
            .map(|[x, y, z]| {
                let p = around.rotate(Vec2::new(x, y)) + face.middle;
                pose.place([p.x, p.y, z], board)
            })
            .collect(),
        normals: triangles
            .normals
            .into_iter()
            .map(|[x, y, z]| {
                let n = around.rotate(Vec2::new(x, y));
                pose.turn([n.x, n.y, z])
            })
            .collect(),
    };
    let [r, g, b, a] = face.color;
    let deep = [r * 0.62, g * 0.62, b * 0.62, a];
    let parts = [
        part(cover, face.color, 0.62),
        part(dimple, deep, 0.5),
        part(print, LASER, 0.9),
    ];
    Ok(parts
        .into_iter()
        .filter(|p| !p.positions.is_empty())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The top of a package, seen from above.
    fn body(half: Vec2, color: f32) -> MeshPart {
        let mut triangles = Triangles::default();
        let (a, b) = (-half, half);
        for [x, y] in [
            [a.x, a.y],
            [b.x, a.y],
            [b.x, b.y],
            [a.x, a.y],
            [b.x, b.y],
            [a.x, b.y],
        ] {
            triangles.positions.push([x, y, 1.4]);
            triangles.normals.push([0., 0., 1.]);
        }
        MeshPart {
            name: "U1".into(),
            role: SurfaceRole::Device,
            color: [color, color, color, 1.],
            metallic: 0.,
            roughness: 0.5,
            positions: triangles.positions,
            normals: triangles.normals,
        }
    }

    fn marking(lines: &[&str]) -> Marking {
        Marking {
            lines: lines.iter().map(|l| (*l).to_owned()).collect(),
            date: String::new(),
        }
    }

    fn at(x: f32, y: f32) -> Pose {
        Pose {
            at: Vec2::new(x, y),
            angle: 0.,
            bottom: false,
        }
    }

    /// An A as in NewStroke is enough.
    fn font() -> StrokeFont {
        let font = StrokeFont::new(
            b"[format]\nformat = FontoBene\nformat_version = 1.0\n[font]\nid = a\nletter_spacing = 1.8\nline_spacing = 16\n---\n\n[0041] A\n.86,2.57;5.14,2.57\n0,0;3,9;6,0\n"
                .to_vec(),
        );
        assert!(font.load_error().is_none(), "{:?}", font.load_error());
        font
    }

    #[test]
    fn pin_one_is_at_the_lower_left_of_the_text() {
        let face = Face {
            middle: Vec2::ZERO,
            half: Vec2::splat(3.5),
            z: 1.4,
            color: LASER,
        };
        for (pin, expected) in [
            // A quad package has it at the left, near the top.
            (Vec2::new(-4.2, 2.8), 270.),
            (Vec2::new(-0.95, -1.3), 0.),
            (Vec2::new(1.3, -0.95), 90.),
            (Vec2::new(0.95, 1.3), 180.),
        ] {
            assert_eq!(turn(Some(pin), &face), expected, "{pin}");
        }
        assert_eq!(turn(None, &face), 0.);
    }

    #[test]
    fn the_print_stays_on_the_body_and_above_it() {
        let font = font();
        for (half, lines) in [
            (Vec2::splat(3.5), &["AAAAAA", "AAAAAAA"][..]),
            (Vec2::new(1.45, 0.8), &["AAAA"][..]),
            (Vec2::new(1.45, 0.8), &["A"][..]),
        ] {
            let body = body(half, 0.1);
            let pin = Some(Vec2::new(-1., -1.));
            let place = at(0., 0.);
            let parts = build(&marking(lines), &[&body], place, 0., pin, &font).unwrap();
            assert_eq!(parts.len(), 3);
            assert!(parts.iter().all(|p| p.name == "U1"));
            let print = &parts[2];
            assert!(print.positions.len() > 100);
            for [x, y, z] in &print.positions {
                assert!(x.abs() < half.x * 0.9 && y.abs() < half.y * 0.9, "{x} {y}");
                assert!(*z > 1.4);
            }
        }
    }

    #[test]
    fn below_the_board_the_print_faces_down() {
        let pose = Pose {
            at: Vec2::new(20., 10.),
            angle: 90.,
            bottom: true,
        };
        let mut body = body(Vec2::new(1.45, 0.8), 0.1);
        let place = |p: &mut [f32; 3]| *p = pose.place(*p, 1.6);
        body.positions.iter_mut().for_each(place);
        let pin = Vec2::new(-1., -1.);
        let text = marking(&["AAA"]);
        let parts = build(&text, &[&body], pose, 1.6, Some(pin), &font()).unwrap();
        for part in &parts {
            assert!(part.positions.iter().all(|p| p[2] < -1.4));
            assert!(part.normals.iter().all(|n| n[2] < 0.));
        }
        // The dimple is still at pin 1.
        let dimple = Vec3::from(parts[1].positions[0]).truncate();
        let [x, y, _] = pose.place([pin.x, pin.y, 0.], 1.6);
        assert!(dimple.distance(Vec2::new(x, y)) < 0.6, "{dimple}");
    }

    #[test]
    fn a_print_of_the_supplier_does_not_count_as_the_body() {
        let dark = body(Vec2::splat(2.), 0.1);
        let mut logo = body(Vec2::splat(0.5), 0.9);
        logo.positions.iter_mut().for_each(|p| p[2] += 0.02);
        let face = top(&[&logo, &dark], at(0., 0.), 0.).unwrap();
        assert_eq!(face.color[0], 0.1);
        assert_eq!(face.half, Vec2::splat(2.));
        assert!((face.z - 1.42).abs() < 1e-5);
    }
}
