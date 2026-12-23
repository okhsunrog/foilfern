//! Triangles for flat copper, mask and print.

use anyhow::Result;
use bevy::math::{Vec2, Vec3};
use clipper::PolyFillType::{EvenOdd, NonZero};
use clipper::{IntPoint, PolyNode};
use foilfern_core::utils::clipper_helpers as ch;

use crate::board::Polygons;

#[derive(Debug, Default, Clone)]
pub struct Triangles {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
}

impl Triangles {
    /// The same triangles at another place.
    pub fn moved(mut self, by: Vec3) -> Self {
        for p in &mut self.positions {
            *p = (Vec3::from(*p) + by).into();
        }
        self
    }

    fn push(&mut self, p: [Vec2; 3], z: f32, up: f32) {
        let turn = (p[1] - p[0]).perp_dot(p[2] - p[0]) * up < 0.;
        let order = if turn { [0, 2, 1] } else { [0, 1, 2] };
        for i in order {
            self.positions.push([p[i].x, p[i].y, z]);
            self.normals.push([0., 0., up]);
        }
    }

    pub fn disc(&mut self, at: Vec2, radius: f32, z: f32, up: f32) {
        self.ring(at, 0., radius, z, up);
    }

    pub fn ring(&mut self, at: Vec2, inner: f32, outer: f32, z: f32, up: f32) {
        const N: usize = 28;
        let point = |i: usize, r: f32| {
            at + Vec2::from_angle(i as f32 / N as f32 * std::f32::consts::TAU) * r
        };
        for i in 0..N {
            self.push(
                [point(i, inner), point(i, outer), point(i + 1, outer)],
                z,
                up,
            );
            if inner > 0. {
                self.push(
                    [point(i, inner), point(i + 1, outer), point(i + 1, inner)],
                    z,
                    up,
                );
            }
        }
    }

    /// The outside of a round pillar from height `low` to `high`.
    pub fn tube(&mut self, at: Vec2, radius: f32, low: f32, high: f32) {
        const N: usize = 20;
        let side = |i: usize| Vec2::from_angle(i as f32 / N as f32 * std::f32::consts::TAU);
        for i in 0..N {
            let (a, b) = (side(i), side(i + 1));
            for (n, z) in [
                (a, low),
                (b, low),
                (b, high),
                (a, low),
                (b, high),
                (a, high),
            ] {
                let p = at + n * radius;
                self.positions.push([p.x, p.y, z]);
                self.normals.push([n.x, n.y, 0.]);
            }
        }
    }

    /// A trace with round ends.
    pub fn capsule(&mut self, a: Vec2, b: Vec2, width: f32, z: f32, up: f32) {
        const N: usize = 7;
        let r = width / 2.;
        let along = (b - a).normalize_or(Vec2::X);
        let side = along.perp() * r;
        self.push([a + side, a - side, b - side], z, up);
        self.push([a + side, b - side, b + side], z, up);
        for (center, first) in [(a, side), (b, -side)] {
            let turn = |i: usize| {
                center + Vec2::from_angle(i as f32 / N as f32 * std::f32::consts::PI).rotate(first)
            };
            for i in 0..N {
                self.push([center, turn(i), turn(i + 1)], z, up);
            }
        }
    }

    pub fn polygons(&mut self, paths: &Polygons, z: f32, up: f32) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let tree = ch::unite_to_tree(paths, EvenOdd)?;
        for node in tree.root().children() {
            self.node(node, z, up)?;
        }
        Ok(())
    }

    fn node(&mut self, node: PolyNode<'_>, z: f32, up: f32) -> Result<()> {
        if !node.is_hole() {
            let (mut points, mut holes) = (Vec::new(), Vec::new());
            for (i, ring) in std::iter::once(node).chain(node.children()).enumerate() {
                if i > 0 {
                    holes.push(points.len() / 2);
                }
                for p in ring.contour() {
                    points.extend([p.x as f64 / 1e6, p.y as f64 / 1e6]);
                }
            }
            let at = |i: usize| Vec2::new(points[i * 2] as f32, points[i * 2 + 1] as f32);
            let indices = earcutr::earcut(&points, &holes, 2)
                .map_err(|e| anyhow::anyhow!("triangulation: {e}"))?;
            for t in indices.as_chunks::<3>().0 {
                self.push([at(t[0]), at(t[1]), at(t[2])], z, up);
            }
        }
        for child in node.children() {
            self.node(child, z, up)?;
        }
        Ok(())
    }
}

fn int(p: Vec2) -> IntPoint {
    IntPoint::new((p.x * 1e6) as i64, (p.y * 1e6) as i64)
}

/// The union of discs around `centers`.
pub fn discs(centers: &[Vec2], radius: f32) -> Result<Polygons> {
    if radius <= 0. {
        return Ok(Vec::new());
    }
    let mut paths: Polygons = centers
        .iter()
        .map(|c| {
            (0..48)
                .map(
                    |i| int(*c + Vec2::from_angle(i as f32 / 48. * std::f32::consts::TAU) * radius),
                )
                .collect()
        })
        .collect();
    ch::unite(&mut paths, NonZero)?;
    Ok(paths)
}

pub fn rectangle(min: Vec2, max: Vec2) -> Polygons {
    vec![vec![
        int(min),
        int(Vec2::new(max.x, min.y)),
        int(max),
        int(Vec2::new(min.x, max.y)),
    ]]
}

pub fn common(paths: &Polygons, area: &Polygons) -> Result<Polygons> {
    let mut out = paths.clone();
    if area.is_empty() {
        out.clear();
    } else {
        ch::intersect(&mut out, area, EvenOdd, NonZero)?;
    }
    Ok(out)
}

pub fn without(paths: &Polygons, area: &Polygons) -> Result<Polygons> {
    let mut out = paths.clone();
    if !area.is_empty() && !out.is_empty() {
        ch::subtract(&mut out, area, EvenOdd, NonZero)?;
    }
    Ok(out)
}
