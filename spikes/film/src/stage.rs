//! Bevy scene without a window: named surfaces that are replaced per frame,
//! part bodies that only move, and the readback of finished frames. The
//! setup follows `foilfern_render3d::renderer`, with HDR and bloom on top.

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use bevy::app::PluginsState;
use bevy::asset::RenderAssetUsages;
use bevy::camera::RenderTarget;
use bevy::core_pipeline::tonemapping::Tonemapping;
use bevy::light::{CascadeShadowConfigBuilder, GlobalAmbientLight};
use bevy::mesh::PrimitiveTopology;
use bevy::post_process::bloom::Bloom;
use bevy::prelude::*;
use bevy::render::RenderPlugin;
use bevy::render::gpu_readback::{Readback, ReadbackComplete};
use bevy::render::render_resource::{
    Extent3d, PipelineCache, TextureDimension, TextureFormat, TextureUsages,
};
use bevy::window::ExitCondition;
use foilfern_render3d::MeshPart;

use crate::shapes::Triangles;

/// Surface look. `glow` is linear light; above 1 it blooms.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub color: [f32; 4],
    pub glow: [f32; 3],
    pub metallic: f32,
    pub roughness: f32,
}

impl Look {
    pub const fn flat(color: [f32; 4]) -> Self {
        Self {
            color,
            glow: [0.; 3],
            metallic: 0.,
            roughness: 0.6,
        }
    }
    pub const fn metal(color: [f32; 4]) -> Self {
        Self {
            color,
            glow: [0.; 3],
            metallic: 0.55,
            roughness: 0.38,
        }
    }
    pub fn glowing(mut self, color: [f32; 3], strength: f32) -> Self {
        self.glow = color.map(|c| c * strength);
        self
    }
    pub fn alpha(mut self, alpha: f32) -> Self {
        self.color[3] *= alpha;
        self
    }
    fn apply(self, m: &mut StandardMaterial) {
        let [r, g, b, a] = self.color;
        m.base_color = Color::srgba(r, g, b, a);
        m.emissive = LinearRgba::rgb(self.glow[0], self.glow[1], self.glow[2]);
        m.metallic = self.metallic;
        m.perceptual_roughness = self.roughness;
        m.alpha_mode = if a < 0.995 {
            AlphaMode::Blend
        } else {
            AlphaMode::Opaque
        };
        m.double_sided = true;
        m.cull_mode = None;
    }
}

struct Surface {
    entity: Entity,
    material: Handle<StandardMaterial>,
}

pub struct Stage {
    app: App,
    camera: Entity,
    /// Parent of everything that belongs to the board.
    board: Entity,
    /// Lights the bottom side while the camera is below the board.
    below: Entity,
    surfaces: BTreeMap<String, Surface>,
    parts: BTreeMap<String, Entity>,
    output: mpsc::Receiver<Vec<u8>>,
    size: (u32, u32),
}

impl Stage {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let mut app = App::new();
        app.add_plugins(
            DefaultPlugins
                .build()
                .set(WindowPlugin {
                    primary_window: None,
                    exit_condition: ExitCondition::DontExit,
                    ..default()
                })
                .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>()
                .set(RenderPlugin {
                    synchronous_pipeline_compilation: true,
                    ..default()
                }),
        );
        let start = Instant::now();
        while app.plugins_state() != PluginsState::Ready {
            if start.elapsed() > Duration::from_secs(30) {
                bail!("GPU initialization timed out");
            }
            bevy::tasks::tick_global_task_pools_on_main_thread();
            std::thread::yield_now();
        }
        app.finish();
        app.cleanup();
        app.insert_resource(GlobalAmbientLight {
            brightness: 230.,
            ..default()
        });
        let shadows = CascadeShadowConfigBuilder {
            num_cascades: 2,
            minimum_distance: 1.,
            maximum_distance: 220.,
            first_cascade_far_bound: 70.,
            ..default()
        }
        .build();
        app.world_mut().spawn((
            DirectionalLight {
                illuminance: 5_200.,
                shadow_maps_enabled: true,
                ..default()
            },
            shadows,
            Transform::from_xyz(-60., -50., 150.).looking_at(Vec3::ZERO, Vec3::Z),
        ));
        app.world_mut().spawn((
            DirectionalLight {
                illuminance: 1_700.,
                color: Color::srgb(0.62, 0.76, 1.),
                ..default()
            },
            Transform::from_xyz(90., 70., 60.).looking_at(Vec3::ZERO, Vec3::Z),
        ));
        // A pool of light on the table; the edges of the picture stay dark.
        app.world_mut().spawn((
            PointLight {
                intensity: 6.0e7,
                range: 500.,
                color: Color::srgb(0.75, 0.86, 1.),
                ..default()
            },
            Transform::from_xyz(26., 20., 58.),
        ));
        let below = app
            .world_mut()
            .spawn((
                DirectionalLight {
                    illuminance: 0.,
                    color: Color::srgb(0.86, 0.92, 1.),
                    ..default()
                },
                Transform::from_xyz(-40., -70., -110.).looking_at(Vec3::ZERO, Vec3::Z),
            ))
            .id();
        let board = app
            .world_mut()
            .spawn((Transform::default(), Visibility::Visible))
            .id();
        let mut image = Image::new_uninit(
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.usage = TextureUsages::TEXTURE_BINDING
            | TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::COPY_SRC;
        let target = app.world_mut().resource_mut::<Assets<Image>>().add(image);
        let camera = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Camera {
                    clear_color: Color::srgb_u8(12, 15, 20).into(),
                    ..default()
                },
                RenderTarget::Image(target.clone().into()),
                Tonemapping::AcesFitted,
                Bloom {
                    intensity: 0.22,
                    ..Bloom::NATURAL
                },
                Projection::Perspective(PerspectiveProjection {
                    fov: 32_f32.to_radians(),
                    near: 0.5,
                    far: 2_000.,
                    ..default()
                }),
                Transform::default(),
                Msaa::Sample4,
            ))
            .id();
        let (sender, output) = mpsc::sync_channel(4);
        app.world_mut().spawn(Readback::texture(target)).observe(
            move |event: On<ReadbackComplete>| {
                let row = width as usize * 4;
                let rgba: Vec<u8> = event
                    .data
                    .chunks(row.div_ceil(256) * 256)
                    .take(height as usize)
                    .flat_map(|r| r[..row].iter().copied())
                    .collect();
                let _ = sender.try_send(rgba);
            },
        );
        Ok(Self {
            app,
            camera,
            board,
            below,
            surfaces: BTreeMap::new(),
            parts: BTreeMap::new(),
            output,
            size: (width, height),
        })
    }

    fn mesh(&mut self, triangles: Triangles) -> Handle<Mesh> {
        let mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, triangles.positions)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, triangles.normals);
        self.app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(mesh)
    }

    fn material(&mut self, look: Look) -> Handle<StandardMaterial> {
        let mut material = StandardMaterial::default();
        look.apply(&mut material);
        self.app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(material)
    }

    /// Moves the whole board.
    pub fn board(&mut self, transform: Transform) {
        let board = self.board;
        self.app.world_mut().entity_mut(board).insert(transform);
    }

    /// Replaces the surface `name` of the board. Without triangles it
    /// disappears. The surface `table` does not move with the board.
    pub fn surface(&mut self, name: &str, triangles: Triangles, look: Look) {
        let visible = !triangles.positions.is_empty() && look.color[3] > 0.004;
        if !visible {
            if let Some(s) = self.surfaces.get(name) {
                let entity = s.entity;
                self.app
                    .world_mut()
                    .entity_mut(entity)
                    .insert(Visibility::Hidden);
            }
            return;
        }
        let mesh = self.mesh(triangles);
        if let Some(s) = self.surfaces.get(name) {
            let (entity, material) = (s.entity, s.material.clone());
            let old = self.app.world().get::<Mesh3d>(entity).map(|m| m.0.id());
            self.app
                .world_mut()
                .entity_mut(entity)
                .insert((Mesh3d(mesh), Visibility::Visible));
            if let Some(old) = old {
                self.app
                    .world_mut()
                    .resource_mut::<Assets<Mesh>>()
                    .remove(old);
            }
            if let Some(mut m) = self
                .app
                .world_mut()
                .resource_mut::<Assets<StandardMaterial>>()
                .get_mut(&material)
            {
                look.apply(&mut m);
            }
        } else {
            let material = self.material(look);
            let entity = self
                .app
                .world_mut()
                .spawn((Mesh3d(mesh), MeshMaterial3d(material.clone())))
                .id();
            if name != "table" {
                let board = self.board;
                self.app
                    .world_mut()
                    .entity_mut(entity)
                    .insert(ChildOf(board));
            }
            self.surfaces
                .insert(name.to_owned(), Surface { entity, material });
        }
    }

    /// Adds a body to the part `name`; [`Self::pose`] moves the part.
    pub fn body(&mut self, name: &str, part: &MeshPart) {
        let mesh = self.mesh(Triangles {
            positions: part.positions.clone(),
            normals: part.normals.clone(),
        });
        let material = self.material(Look {
            color: part.color,
            glow: [0.; 3],
            metallic: 0.2,
            roughness: 0.42,
        });
        let board = self.board;
        let world = self.app.world_mut();
        let root = *self.parts.entry(name.to_owned()).or_insert_with(|| {
            world
                .spawn((Transform::default(), Visibility::Hidden, ChildOf(board)))
                .id()
        });
        world.spawn((Mesh3d(mesh), MeshMaterial3d(material), ChildOf(root)));
    }

    pub fn pose(&mut self, name: &str, transform: Transform, visible: bool) {
        if let Some(entity) = self.parts.get(name) {
            self.app.world_mut().entity_mut(*entity).insert((
                transform,
                if visible {
                    Visibility::Visible
                } else {
                    Visibility::Hidden
                },
            ));
        }
    }

    pub fn look(&mut self, from: Vec3, to: Vec3) {
        let transform = Transform::from_translation(from).looking_at(to, Vec3::Z);
        let (camera, below) = (self.camera, self.below);
        let world = self.app.world_mut();
        world.entity_mut(camera).insert(transform);
        // The lamps are above the table, so the bottom side needs its own.
        let down = (-(from - to).normalize_or(Vec3::Z).z * 2.5).clamp(0., 1.);
        if let Some(mut light) = world.get_mut::<DirectionalLight>(below) {
            light.illuminance = 6_500. * down;
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn frame(&mut self) -> Result<Vec<u8>> {
        let start = Instant::now();
        let mut frames = 0;
        loop {
            while self.output.try_recv().is_ok() {}
            self.app.update();
            frames += 1;
            let ready = self
                .app
                .sub_app(bevy::render::RenderApp)
                .world()
                .resource::<PipelineCache>()
                .waiting_pipelines()
                .next()
                .is_none();
            // A frame arrives up to two updates after it was drawn.
            if frames >= 4 && ready {
                let bytes = (self.size.0 * self.size.1 * 4) as usize;
                if let Some(frame) = self.output.try_iter().last().filter(|f| f.len() == bytes) {
                    return Ok(frame);
                }
            }
            if start.elapsed() > Duration::from_secs(30) {
                bail!("GPU frame readback timed out");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
