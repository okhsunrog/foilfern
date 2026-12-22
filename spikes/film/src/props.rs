//! Stand-ins for parts whose library has no 3D model.

use anyhow::{Result, bail};
use bevy::math::{Vec2, Vec3};
use foilfern_render3d::{MeshPart, SurfaceRole};

use crate::board::Pose;

struct Builder {
    part: MeshPart,
    pose: Pose,
}

impl Builder {
    fn new(name: &str, pose: Pose, color: [f32; 4]) -> Self {
        Self {
            part: MeshPart {
                name: name.to_owned(),
                role: SurfaceRole::Device,
                color,
                metallic: 0.,
                roughness: 0.5,
                positions: Vec::new(),
                normals: Vec::new(),
            },
            pose,
        }
    }

    fn vertex(&mut self, p: [f32; 3], n: [f32; 3]) {
        let turn = Vec2::from_angle(self.pose.angle.to_radians());
        let at = turn.rotate(Vec2::new(p[0], p[1])) + self.pose.at;
        let normal = turn.rotate(Vec2::new(n[0], n[1]));
        self.part.positions.push([at.x, at.y, p[2]]);
        self.part.normals.push([normal.x, normal.y, n[2]]);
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
    let (front, rear, middle) = (-4.2, 3.15, board + 1.62);
    let mut shell = Builder::new(name, pose, [0.70, 0.72, 0.75, 1.]);
    let mut dark = Builder::new(name, pose, [0.03, 0.03, 0.035, 1.]);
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

pub fn build(kind: &str, name: &str, pose: Pose, board: f32) -> Result<Vec<MeshPart>> {
    match kind {
        "usb-c" => Ok(usb_c(name, pose, board)),
        _ => bail!("Unknown stand-in {kind:?} for {name}. Known: usb-c."),
    }
}
