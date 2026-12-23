//! What light finds on the surfaces: the fine grain of molded plastic and a
//! photo studio around the board, without which metal has nothing to reflect.
//! Both are computed at the start, there are no image files. Every renderer
//! of [`MeshPart`]s takes its meshes and materials from here.
use crate::{Finish, MeshPart};
use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    light::EnvironmentMapLight,
    math::{Vec2, Vec3},
    mesh::PrimitiveTopology,
    prelude::*,
    render::render_resource::{
        Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
    },
};
use half::f16;
use std::f32::consts::TAU;

/// Millimetres and pixels after which the grain repeats.
const TILE: f32 = 2.4;
const GRAIN: usize = 256;
/// Pixels of a side of the studio at full sharpness, and of its diffuse light.
/// Nothing on a board is a mirror, so this is enough.
const STUDIO: usize = 32;
const DIFFUSE: usize = 8;
const SAMPLES: usize = 96;

/// Textures shared by all materials of a scene.
#[derive(Debug, Clone)]
pub struct Looks {
    grain: Handle<Image>,
}

impl Looks {
    pub fn new(images: &mut Assets<Image>) -> Self {
        Self {
            grain: images.add(grain()),
        }
    }

    /// The material of a part, seen from its front only.
    pub fn material(&self, part: &MeshPart) -> StandardMaterial {
        let [r, g, b, a] = part.color;
        StandardMaterial {
            base_color: Color::srgba(r, g, b, a),
            metallic: part.metallic,
            perceptual_roughness: part.roughness,
            normal_map_texture: (part.finish == Finish::Molded).then(|| self.grain.clone()),
            alpha_mode: if a < 1. {
                AlphaMode::Blend
            } else {
                AlphaMode::Opaque
            },
            ..default()
        }
    }
}

/// The triangles of a part, with what its finish needs.
pub fn mesh(part: &MeshPart) -> Mesh {
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, part.positions.clone())
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, part.normals.clone());
    if part.finish == Finish::Even {
        return mesh;
    }
    let (uvs, tangents): (Vec<[f32; 2]>, Vec<[f32; 4]>) = part
        .positions
        .as_chunks::<3>()
        .0
        .iter()
        .zip(part.normals.as_chunks::<3>().0)
        .flat_map(|(t, normals)| {
            // The grain is laid onto the side the triangle faces most.
            let [a, b, c] = t.map(Vec3::from);
            let facing = (b - a).cross(c - a).abs();
            let (u, v) = if facing.z >= facing.x.max(facing.y) {
                (Vec3::X, Vec3::Y)
            } else if facing.x >= facing.y {
                (Vec3::Y, Vec3::Z)
            } else {
                (Vec3::X, Vec3::Z)
            };
            [0, 1, 2].map(|i| {
                let (p, normal) = (Vec3::from(t[i]), Vec3::from(normals[i]));
                let tangent = (u - normal * normal.dot(u)).normalize_or(u);
                (
                    [p.dot(u) / TILE, p.dot(v) / TILE],
                    tangent.extend(1.).to_array(),
                )
            })
        })
        .unzip();
    mesh.with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
        .with_inserted_attribute(Mesh::ATTRIBUTE_TANGENT, tangents)
}

/// A repeatable sequence of numbers from 0 to 1.
struct Noise(u32);
impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }
}

/// The normal map of cast epoxy. Its smaller versions get smoother, so the
/// grain fades with the distance instead of flickering.
fn grain() -> Image {
    let mut noise = Noise(0x9e37_79b9);
    // Bumps of two sizes, about 0.08 and 0.04 mm.
    let mut height = vec![0.; GRAIN * GRAIN];
    for (cell, strength) in [(8, 1.), (4, 0.6)] {
        let count = GRAIN / cell;
        let lattice: Vec<f32> = (0..count * count).map(|_| noise.next()).collect();
        for (i, h) in height.iter_mut().enumerate() {
            let at = Vec2::new((i % GRAIN) as f32, (i / GRAIN) as f32) / cell as f32;
            let (low, share) = (at.floor(), at.fract());
            let share = share * share * (3. - 2. * share);
            let value = |dx: usize, dy: usize| {
                let (x, y) = (low.x as usize + dx, low.y as usize + dy);
                lattice[y % count * count + x % count]
            };
            let row = |dy| value(0, dy) + (value(1, dy) - value(0, dy)) * share.x;
            *h += (row(0) + (row(1) - row(0)) * share.y) * strength;
        }
    }
    let mut level: Vec<Vec3> = (0..GRAIN * GRAIN)
        .map(|i| {
            let (x, y) = (i % GRAIN, i / GRAIN);
            let at = |x: usize, y: usize| height[y % GRAIN * GRAIN + x % GRAIN];
            let slope = Vec2::new(
                at(x + 1, y) - at(x + GRAIN - 1, y),
                at(x, y + 1) - at(x, y + GRAIN - 1),
            );
            (slope * -0.24).extend(1.).normalize()
        })
        .collect();
    let mut data = Vec::new();
    let (mut size, mut levels) = (GRAIN, 0);
    loop {
        for n in &level {
            let [x, y, z] = n.normalize().to_array().map(|v| (v * 127.5 + 127.5) as u8);
            data.extend([x, y, z, 255]);
        }
        levels += 1;
        if size == 1 {
            break;
        }
        let half = size / 2;
        level = (0..half * half)
            .map(|i| {
                let k = i / half * 2 * size + i % half * 2;
                (level[k] + level[k + 1] + level[k + size] + level[k + size + 1]) / 4.
            })
            .collect();
        size = half;
    }
    let mut image = image(GRAIN, 1, levels, data, TextureFormat::Rgba8Unorm);
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..default()
    });
    image
}

fn image(size: usize, layers: u32, levels: u32, data: Vec<u8>, format: TextureFormat) -> Image {
    let mut image = Image::new_uninit(
        Extent3d {
            width: size as u32,
            height: size as u32,
            depth_or_array_layers: layers,
        },
        TextureDimension::D2,
        format,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.data = Some(data);
    image
}

/// Light that comes from the direction `d`: a large soft box above, a strip
/// at the side, a dim one below for boards seen from there, and a room which
/// gets darker toward the floor.
fn studio(d: Vec3) -> Vec3 {
    // 1 in the middle of a rectangular lamp, 0 outside, soft at the edge.
    let lamp = |to: Vec3, half: Vec2, soft: f32| {
        let to = to.normalize();
        let side = to.cross(Vec3::Y).normalize();
        let ahead = d.dot(to);
        if ahead <= 0. {
            return 0.;
        }
        let at = Vec2::new(d.dot(side), d.dot(side.cross(to))) / ahead;
        let out = (at.abs() - half) / soft;
        let edge = |v: f32| 1. - v.clamp(0., 1.);
        edge(out.x) * edge(out.y)
    };
    // White walls up to the ceiling, a dark floor.
    let height = (d.z * 1.4 + 0.3).clamp(0., 1.);
    let room = Vec3::new(0.12, 0.13, 0.15).lerp(Vec3::new(0.82, 0.84, 0.88), height);
    room + Vec3::new(1., 0.98, 0.94) * 3.4 * lamp(Vec3::new(-0.45, -0.3, 1.), Vec2::splat(0.5), 0.3)
        + Vec3::new(0.8, 0.9, 1.) * 2.6 * lamp(Vec3::new(1., 0.35, 0.45), Vec2::new(0.6, 0.16), 0.2)
        + Vec3::new(0.95, 0.97, 1.)
            * 2.2
            * lamp(Vec3::new(-0.4, -0.5, -1.), Vec2::splat(0.45), 0.35)
}

/// The direction of a pixel of a cube face. Bevy's cubes are left-handed.
fn toward(face: usize, u: f32, v: f32) -> Vec3 {
    let [x, y, z] = match face {
        0 => [1., -v, -u],
        1 => [-1., -v, u],
        2 => [u, 1., v],
        3 => [u, -1., -v],
        4 => [u, -v, 1.],
        _ => [-u, -v, -1.],
    };
    Vec3::new(x, y, -z).normalize()
}

/// The `i`-th of evenly spread points in a unit square.
fn spread(i: usize) -> Vec2 {
    let second = (i as u32).reverse_bits() as f32 / 4_294_967_296.;
    Vec2::new((i as f32 + 0.5) / SAMPLES as f32, second)
}

/// The mean light around `n`. `lean` turns a random number into the cosine of
/// the angle between a sample and `n`.
fn gather(n: Vec3, lean: impl Fn(f32) -> f32) -> Vec3 {
    let side = n.any_orthonormal_vector();
    let other = n.cross(side);
    let light = (0..SAMPLES).map(|i| {
        let at = spread(i);
        let cos = lean(at.x);
        let around = Vec2::from_angle(at.y * TAU) * (1. - cos * cos).max(0.).sqrt();
        studio(side * around.x + other * around.y + n * cos)
    });
    light.sum::<Vec3>() / SAMPLES as f32
}

fn cube(size: usize, levels: usize, light: impl Fn(Vec3, usize) -> Vec3) -> Image {
    let mut data = Vec::new();
    for face in 0..6 {
        for level in 0..levels {
            let pixels = size >> level;
            for i in 0..pixels * pixels {
                let at = |k: usize| (k as f32 + 0.5) / pixels as f32 * 2. - 1.;
                let light = light(toward(face, at(i % pixels), at(i / pixels)), level);
                for v in light.extend(1.).to_array() {
                    data.extend(f16::from_f32(v).to_le_bytes());
                }
            }
        }
    }
    let mut image = image(size, 6, levels as u32, data, TextureFormat::Rgba16Float);
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::Cube),
        ..default()
    });
    image
}

/// The studio as light for a camera, in cd/m²: `mirrored` is what shining
/// surfaces reflect, `diffuse` lights all others from everywhere. The lamps of
/// a scene do most of that already, but metal cannot reflect them.
///
/// Rough surfaces see the studio blurred: level by level as wide as the
/// highlight of a surface of that roughness.
pub fn environment(images: &mut Assets<Image>, mirrored: f32, diffuse: f32) -> EnvironmentMapLight {
    let share = diffuse / mirrored;
    let levels = STUDIO.ilog2() as usize + 1;
    let specular = cube(STUDIO, levels, |n, level| {
        let alpha = (level as f32 / (levels - 1) as f32).powi(2);
        if level == 0 {
            return studio(n);
        }
        // GGX lobe of the normals; reflections lean twice as far.
        gather(n, |u| {
            let half = ((1. - u) / (1. + (alpha * alpha - 1.) * u)).sqrt();
            (2. * half * half - 1.).max(0.)
        })
    });
    let diffuse = cube(DIFFUSE, 1, |n, _| gather(n, |u| (1. - u).sqrt()) * share);
    EnvironmentMapLight {
        diffuse_map: images.add(diffuse),
        specular_map: images.add(specular),
        intensity: mirrored,
        ..default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SurfaceRole;

    #[test]
    fn textures_have_all_their_levels() {
        let grain = grain();
        let pixels: usize = (0..=8).map(|level| (GRAIN >> level).pow(2)).sum();
        assert_eq!(grain.texture_descriptor.mip_level_count, 9);
        assert_eq!(grain.data.unwrap().len(), pixels * 4);
        let mut images = Assets::<Image>::default();
        let light = environment(&mut images, 1000., 300.);
        let pixels: usize = (0..=5).map(|level| (STUDIO >> level).pow(2)).sum();
        let specular = images.get(&light.specular_map).unwrap();
        assert_eq!(specular.data.as_ref().unwrap().len(), 6 * pixels * 8);
    }

    #[test]
    fn the_studio_is_brightest_above_and_evens_out_with_roughness() {
        let above = Vec3::new(-0.45, -0.3, 1.).normalize();
        assert!(studio(above).x > studio(Vec3::X).x * 3.);
        assert!(studio(above).x > studio(Vec3::NEG_Z).x);
        let mirror = gather(above, |_| 1.);
        assert!(mirror.distance(studio(above)) < 1e-4);
        let rough = gather(above, |u| (1. - u).sqrt());
        assert!(rough.x < mirror.x && rough.x > studio(Vec3::X).x);
        // Faces of a cube cover every direction once.
        let sum: Vec3 = (0..6).map(|face| toward(face, 0., 0.)).sum();
        assert!(sum.length() < 1e-6);
        assert_eq!(toward(4, 0., 0.), Vec3::NEG_Z);
    }

    #[test]
    fn molded_parts_get_tangents_along_their_faces() {
        let part = MeshPart {
            name: "U1".into(),
            role: SurfaceRole::Device,
            color: [0.1, 0.1, 0.1, 1.],
            metallic: 0.,
            roughness: 0.6,
            finish: Finish::Molded,
            positions: vec![[0., 0., 0.], [0., TILE, 0.], [0., 0., TILE]],
            normals: vec![[1., 0., 0.]; 3],
        };
        let mesh = mesh(&part);
        let uvs = mesh.attribute(Mesh::ATTRIBUTE_UV_0).unwrap();
        assert_eq!(uvs.len(), 3);
        let tangents = mesh.attribute(Mesh::ATTRIBUTE_TANGENT).unwrap();
        let tangents = tangents.get_bytes();
        // Y, at right angles to the normal.
        assert_eq!(
            tangents[..12],
            [0., 1., 0_f32].map(f32::to_le_bytes).concat()
        );
        let even = MeshPart {
            finish: Finish::Even,
            ..part
        };
        assert!(super::mesh(&even).attribute(Mesh::ATTRIBUTE_UV_0).is_none());
    }
}
