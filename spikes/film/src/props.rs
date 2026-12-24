//! Bodies for parts whose library has no 3D model.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use bevy::math::{Vec2, Vec3};
use foilfern_render3d::{MeshPart, Pose};
use foilfern_step::{Lands, ModelFootprint, ModelPose, PlacedModel, StepModel};

/// Heights are above the side of the part.
struct Builder {
    part: MeshPart,
    pose: Pose,
    board: f32,
}

impl Builder {
    fn new(name: &str, pose: Pose, board: f32, color: [f32; 4]) -> Self {
        Self {
            part: MeshPart::body(name.to_owned(), color),
            pose,
            board,
        }
    }

    fn vertex(&mut self, p: [f32; 3], n: [f32; 3]) {
        self.part.positions.push(self.pose.place(p, self.board));
        self.part.normals.push(self.pose.turn(n));
    }

    /// Both sides are lit, by the winding; it has to agree with the normals.
    fn triangle(&mut self, p: [[f32; 3]; 3], n: [[f32; 3]; 3]) {
        let [a, b, c] = p.map(Vec3::from);
        let turned = (b - a).cross(c - a).dot(Vec3::from(n[0])) < 0.;
        for i in if turned { [0, 2, 1] } else { [0, 1, 2] } {
            self.vertex(p[i], n[i]);
        }
    }

    fn quad(&mut self, p: [[f32; 3]; 4], n: [[f32; 3]; 4]) {
        self.triangle([p[0], p[1], p[2]], [n[0], n[1], n[2]]);
        self.triangle([p[0], p[2], p[3]], [n[0], n[2], n[3]]);
    }

    fn cuboid(&mut self, low: [f32; 3], high: [f32; 3]) {
        for axis in 0..3 {
            for (side, sign) in [(low, -1.), (high, 1.)] {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let corner = |a: f32, b: f32| {
                    let mut p = [0.; 3];
                    p[axis] = side[axis];
                    p[u] = a;
                    p[v] = b;
                    p
                };
                let mut n = [0.; 3];
                n[axis] = sign;
                self.quad(
                    [
                        corner(low[u], low[v]),
                        corner(high[u], low[v]),
                        corner(high[u], high[v]),
                        corner(low[u], high[v]),
                    ],
                    [n; 4],
                );
            }
        }
    }
}

/// A rounded slot shape in the X/Z plane with its outward normals.
fn slot(width: f32, height: f32, middle: f32) -> Vec<([f32; 2], [f32; 2])> {
    const N: usize = 14;
    let r = height / 2.;
    let mut out = Vec::new();
    for (side, first) in [(1., -90f32), (-1., 90.)] {
        for i in 0..=N {
            let a = (first + 180. * i as f32 / N as f32).to_radians();
            let n = [a.cos(), a.sin()];
            out.push(([side * (width / 2. - r) + n[0] * r, middle + n[1] * r], n));
        }
    }
    out
}

/// A 16-pin USB-C receptacle, 8.94 x 7.35 x 3.16 mm. It mates toward -Y of
/// the footprint.
fn usb_c(name: &str, pose: Pose, board: f32) -> Vec<MeshPart> {
    let (front, rear, middle) = (-4.2, 3.15, 1.62);
    let mut shell = Builder::new(name, pose, board, [0.70, 0.72, 0.75, 1.]);
    let mut dark = Builder::new(name, pose, board, [0.03, 0.03, 0.035, 1.]);
    let (outer, inner) = (slot(8.94, 3.16, middle), slot(8.34, 2.56, middle));
    let count = outer.len();
    for i in 0..count {
        let j = (i + 1) % count;
        let at = |s: &[([f32; 2], [f32; 2])], k: usize, y: f32| [s[k].0[0], y, s[k].0[1]];
        let n = |s: &[([f32; 2], [f32; 2])], k: usize, sign: f32| {
            [s[k].1[0] * sign, 0., s[k].1[1] * sign]
        };
        shell.quad(
            [
                at(&outer, i, front),
                at(&outer, j, front),
                at(&outer, j, rear),
                at(&outer, i, rear),
            ],
            [
                n(&outer, i, 1.),
                n(&outer, j, 1.),
                n(&outer, j, 1.),
                n(&outer, i, 1.),
            ],
        );
        shell.quad(
            [
                at(&inner, i, front),
                at(&inner, j, front),
                at(&inner, j, 1.6),
                at(&inner, i, 1.6),
            ],
            [
                n(&inner, i, -1.),
                n(&inner, j, -1.),
                n(&inner, j, -1.),
                n(&inner, i, -1.),
            ],
        );
        shell.quad(
            [
                at(&outer, i, front),
                at(&outer, j, front),
                at(&inner, j, front),
                at(&inner, i, front),
            ],
            [[0., -1., 0.]; 4],
        );
        // The closed rear and the bottom of the opening.
        for (part, ring, y) in [(&mut shell, &outer, rear), (&mut dark, &inner, 1.6)] {
            let up = if y == rear { 1. } else { -1. };
            part.triangle(
                [[0., y, middle], at(ring, i, y), at(ring, j, y)],
                [[0., up, 0.]; 3],
            );
        }
    }
    dark.cuboid(
        [-3.35, front + 0.9, middle - 0.35],
        [3.35, 1.6, middle + 0.35],
    );
    vec![shell.part, dark.part]
}

/// A STEP file on the pads of the part. The file can be drawn in any of four
/// directions; the one which covers the pads best is the right one.
fn step(
    file: &Path,
    name: &str,
    pose: Pose,
    board: f32,
    lands: &Lands,
) -> Result<(Vec<MeshPart>, usize)> {
    let model = StepModel::from_step(&std::fs::read(file)?)?;
    let outline = ModelFootprint::new(&model)?;
    let best = [0., 90., 180., 270.]
        .map(|turn| {
            let start = ModelPose {
                position_mm: [0.; 3],
                rotation_deg: [0., 0., turn],
            };
            outline.fit(start, lands).best
        })
        .into_iter()
        .map(|placed| {
            (
                placed,
                outline.standing_on(placed.pose, lands).unwrap_or(0.),
            )
        })
        .reduce(|a: (PlacedModel, f64), b| {
            // The board of a module covers its pads in either direction.
            // Then the file knows better than a small difference.
            let (old, new) = (a.0.contact, b.0.contact);
            let better = new.touched > old.touched
                || new.touched == old.touched
                    && (b.1 > a.1 + 0.1 || b.1 > a.1 - 0.1 && new.covered > old.covered + 0.03);
            if better { b } else { a }
        })
        .map(|(best, _)| best)
        .context("no direction")?;
    ensure!(
        best.contact.touched > 0,
        "{} does not fit on the pads",
        file.display()
    );
    let own = Vec2::from_angle((best.pose.rotation_deg[2] as f32).to_radians());
    let [dx, dy, dz] = best.pose.position_mm.map(|v| v as f32);
    let place = |[x, y, z]: [f32; 3]| {
        let p = own.rotate(Vec2::new(x, y)) + Vec2::new(dx, dy);
        pose.place([p.x, p.y, z + dz], board)
    };
    // Suppliers lay a white plate with their name on the lid. It has no
    // height and reaches over the edge of small parts.
    let is_label = |positions: &[[f32; 3]]| {
        let heights = positions.iter().map(|p| p[2]);
        let low = heights.clone().fold(f32::MAX, f32::min);
        let high = heights.fold(f32::MIN, f32::max);
        high - low < 0.005 && low > 0.1
    };
    let surfaces = model.triangle_surfaces(0.02)?;
    let parts = surfaces
        .into_iter()
        .filter(|s| !is_label(&s.positions))
        .map(|s| {
            let [r, g, b] = s.material.color.map(|c| c as f32);
            MeshPart {
                positions: s.positions.into_iter().map(place).collect(),
                normals: s
                    .normals
                    .into_iter()
                    .map(|[x, y, z]| {
                        let n = own.rotate(Vec2::new(x, y));
                        pose.turn([n.x, n.y, z])
                    })
                    .collect(),
                ..MeshPart::body(name.to_owned(), [r, g, b, s.material.opacity as f32])
            }
        })
        .collect();
    Ok((parts, best.contact.touched))
}

/// The body `model` for the part `name`: a STEP file or the name of a drawn
/// one. Also tells how many pads it covers.
pub fn build(
    model: &Path,
    name: &str,
    pose: Pose,
    board: f32,
    lands: &Lands,
) -> Result<(Vec<MeshPart>, usize)> {
    match model.to_str() {
        Some("usb-c") => Ok((usb_c(name, pose, board), lands.pads.len())),
        _ if model.extension().is_some() => step(model, name, pose, board, lands),
        _ => bail!(
            "unknown model {:?}. Use a STEP file or usb-c",
            model.display()
        ),
    }
}
