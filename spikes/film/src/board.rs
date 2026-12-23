//! Recorded board states and what changed between them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use bevy::math::Vec2;
use clipper::PolyFillType::{EvenOdd, NonZero};
use foilfern_core::export::BoardSide;
use foilfern_core::fileio::{
    FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem,
};
use foilfern_core::geometry::TraceAnchor;
use foilfern_core::library::pkg::Footprint;
use foilfern_core::project::board::{Board, BoardDevice, BoardPhysicalGeometry};
use foilfern_core::project::{AssemblyVariantId, BoardId, Project, ProjectLoader};
use foilfern_core::types::{Layer, Point};
use foilfern_core::utils::clipper_helpers as ch;
use foilfern_render3d::{BoardMesh, MeshPart, SurfaceRole};
use foilfern_step::{ModelFootprint, StepModel, pad_areas};

use crate::marking::{self, Marking};
use crate::props;

pub type Polygons = Vec<clipper::Path>;

/// A position in whole micrometers, to compare.
pub type Spot = (i32, i32);

/// A straight piece of copper.
#[derive(Debug, Clone)]
pub struct Trace {
    pub a: Vec2,
    pub b: Vec2,
    pub width: f32,
    pub top: bool,
    pub net: String,
    pub a_pad: bool,
    pub b_pad: bool,
    /// The end is a plated hole, which joins both sides.
    pub a_through: bool,
    pub b_through: bool,
}

#[derive(Debug, Clone)]
pub struct Via {
    pub at: Vec2,
    pub size: f32,
    pub hole: f32,
    pub net: String,
}

/// Position and rotation (degrees) of a part.
#[derive(Debug, Clone, Copy)]
pub struct Pose {
    pub at: Vec2,
    pub angle: f32,
    /// Below the board. The part is turned over its Y axis, then by `angle`.
    pub bottom: bool,
}

impl Pose {
    /// From the footprint to a board of this thickness. Heights in the
    /// footprint are above the side of the part.
    pub fn place(&self, [x, y, z]: [f32; 3], board: f32) -> [f32; 3] {
        let [x, y, z] = self.turn([x, y, z]);
        let z = if self.bottom { z } else { z + board };
        [x + self.at.x, y + self.at.y, z]
    }

    /// A direction in the footprint as one on the board.
    pub fn turn(&self, [x, y, z]: [f32; 3]) -> [f32; 3] {
        let side = if self.bottom { -1. } else { 1. };
        let p = Vec2::from_angle(self.angle.to_radians()).rotate(Vec2::new(x * side, y));
        [p.x, p.y, z * side]
    }

    /// From the board to the footprint, the reverse of `place`.
    pub fn back(&self, [x, y, z]: [f32; 3], board: f32) -> [f32; 3] {
        let p = Vec2::new(x, y) - self.at;
        let p = Vec2::from_angle(-self.angle.to_radians()).rotate(p);
        if self.bottom {
            [-p.x, p.y, -z]
        } else {
            [p.x, p.y, z - board]
        }
    }
}

/// Flat regions of one board side.
#[derive(Debug, Default, Clone)]
pub struct Side {
    pub copper: Polygons,
    pub pads: Polygons,
    pub mask: Polygons,
    pub silk: Polygons,
}

pub struct State {
    pub traces: Vec<Trace>,
    pub vias: Vec<Via>,
    pub poses: BTreeMap<String, Pose>,
    pub sides: [Side; 2],
    pub outline: Vec<Vec2>,
    pub thickness: f32,
    /// Where the pours start to flow.
    pub seeds: Vec<Vec2>,
    pub mesh: BoardMesh,
    /// Parts without a 3D model.
    pub bare: Vec<String>,
    /// What was done to the 3D models.
    pub notes: Vec<String>,
}

fn vec(p: Point) -> Vec2 {
    Vec2::new(p.x.to_mm() as f32, p.y.to_mm() as f32)
}

pub fn um(p: Vec2) -> Spot {
    ((p.x * 1000.).round() as i32, (p.y * 1000.).round() as i32)
}

/// The smallest rectangle around `points`.
pub fn bounds(points: impl IntoIterator<Item = Vec2>) -> Option<(Vec2, Vec2)> {
    points
        .into_iter()
        .map(|p| (p, p))
        .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
}

fn footprint<'a>(project: &'a Project, device: &BoardDevice) -> Option<&'a Footprint> {
    let library = project.library();
    let element = library.device(&device.lib_device())?;
    let package = library.package(&element.package_uuid())?;
    package.footprints().by_uuid(&device.lib_footprint())
}

/// Pad 1 of a part, or A1, in the coordinates of its footprint.
fn pin_one(project: &Project, device: &BoardDevice) -> Option<Vec2> {
    let library = project.library();
    let element = library.device(&device.lib_device())?;
    let package = library.package(&element.package_uuid())?;
    let first = |name: &str| name == "1" || name == "A1";
    let pad = package.pads().iter().find(|p| first(p.name().as_str()))?;
    let footprint = package.footprints().by_uuid(&device.lib_footprint())?;
    let pads = footprint.pads().iter();
    let mut pads = pads.filter(|p| p.package_pad_uuid() == Some(pad.uuid()));
    pads.next().map(|p| vec(p.pad().position()))
}

/// Shifts bodies whose library places them beside their pads.
fn settle(project: &Project, board: &Board, mesh: &mut BoardMesh) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    for (component, device) in board.devices() {
        let (Some(footprint), Some(model), Some(component)) = (
            footprint(project, device),
            device.lib_model(),
            project.circuit().component_instance(*component),
        ) else {
            continue;
        };
        let package = project
            .library()
            .device(&device.lib_device())
            .map(|d| d.package_uuid())
            .context("library device")?;
        let bytes = project
            .directory()
            .read(&format!("library/pkg/{package}/{model}.step"))?;
        let Ok(outline) = StepModel::from_step(&bytes).and_then(|m| ModelFootprint::new(&m)) else {
            continue;
        };
        let fit = outline.fit(footprint.into(), &pad_areas(footprint));
        if !fit.is_improved() {
            continue;
        }
        let (old, new) = (fit.given.pose.position_mm, fit.best.pose.position_mm);
        let mut shift = Vec2::new((new[0] - old[0]) as f32, (new[1] - old[1]) as f32);
        if device.mirrored() {
            shift.x = -shift.x;
        }
        let shift = Vec2::from_angle(device.rotation().to_rad() as f32).rotate(shift);
        let name = component.name().as_str();
        notes.push(format!(
            "{name}: moved the 3D model by {:.2} mm onto its pads",
            shift.length()
        ));
        for part in mesh.parts.iter_mut().filter(|p| p.name == name) {
            for p in &mut part.positions {
                p[0] += shift.x;
                p[1] += shift.y;
            }
        }
    }
    Ok(notes)
}

/// The see-through substrate and a flush STEP housing otherwise compete for
/// the same depth when filmed from below. Inset the two faces by 2 µm in the
/// film mesh only. Scale the hole walls with them, keeping blind holes open.
fn substrate_z(z: f32, thickness: f32) -> f32 {
    if thickness <= 0. || !(0. ..=thickness).contains(&z) {
        return z;
    }
    let inset = 0.002_f32.min(thickness * 0.01);
    inset + z * (1. - 2. * inset / thickness)
}

impl State {
    /// `models` are the bodies for parts whose library has none.
    pub fn load(
        file: &Path,
        models: &BTreeMap<String, PathBuf>,
        markings: &BTreeMap<String, Marking>,
    ) -> Result<Self> {
        let file = FilePath::new(file.canonicalize()?).context("project path")?;
        let fs = TransactionalFileSystem::open_ro(&file.parent_dir().context("no parent")?)?;
        let dir = TransactionalDirectory::new(Arc::new(fs), "");
        let mut project = ProjectLoader::new().open(dir, file.file_name())?;
        let id = BoardId(project.boards().first().context("no board")?.uuid());
        project.rebuild_planes(id, None)?;
        let mut mesh = BoardMesh::from_project(&project, id, None)?;
        let board = project.board(id).context("no board")?;
        let data = BoardPhysicalGeometry::from_project(&project, board, None)?;
        let thickness = data.thickness.to_mm() as f32;
        for part in mesh.parts.iter_mut().take(2) {
            for [_, _, z] in &mut part.positions {
                *z = substrate_z(*z, thickness);
            }
        }
        // Component bodies need an assembly variant.
        let variant = project
            .circuit()
            .assembly_variants()
            .first()
            .map(|v| AssemblyVariantId(v.uuid()));
        let mut bodies = BoardMesh::from_project(&project, id, variant)?;
        let mut notes = settle(&project, board, &mut bodies)?;
        let mut mesh = BoardMesh {
            parts: mesh
                .parts
                .into_iter()
                .take(2)
                .chain(
                    bodies
                        .parts
                        .into_iter()
                        .filter(|p| p.role == SurfaceRole::Device),
                )
                .collect(),
            bounds: bodies.bounds,
            warnings: bodies.warnings,
        };

        let circuit = project.circuit();
        let net_name = |net| {
            Option::and_then(net, |n| circuit.net_signal(n))
                .map(|n| n.name().to_string())
                .unwrap_or_default()
        };
        let mut traces = Vec::new();
        let mut vias = Vec::new();
        for segment in board.net_segments().values() {
            let net = net_name(segment.net());
            let at = |anchor| board.anchor_position(segment, anchor, project.library(), circuit);
            // Whether the anchor is a pad, and one with a plated hole.
            let pad = |a: TraceAnchor| match a {
                TraceAnchor::Pad(_) => (true, false),
                TraceAnchor::FootprintPad { device, pad } => {
                    let through = board
                        .devices()
                        .iter()
                        .find(|(c, _)| c.0 == device)
                        .and_then(|(_, d)| footprint(&project, d))
                        .and_then(|f| f.pads().by_uuid(&pad))
                        .is_some_and(|p| p.pad().is_tht());
                    (true, through)
                }
                _ => (false, false),
            };
            for trace in segment.traces().values() {
                let (Some(a), Some(b)) = (at(trace.p1()), at(trace.p2())) else {
                    continue;
                };
                let ((a_pad, a_through), (b_pad, b_through)) = (pad(trace.p1()), pad(trace.p2()));
                traces.push(Trace {
                    a: vec(a),
                    b: vec(b),
                    width: trace.width().to_mm() as f32,
                    top: trace.layer() == Layer::TOP_COPPER,
                    net: net.clone(),
                    a_pad,
                    b_pad,
                    a_through,
                    b_through,
                });
            }
            for via in segment.vias().values() {
                let real = board.via_properties(via, segment.net(), circuit);
                vias.push(Via {
                    at: vec(via.position()),
                    size: real.size.to_mm() as f32,
                    hole: real.drill_diameter.to_mm() as f32,
                    net: net.clone(),
                });
            }
        }
        let mut poses = BTreeMap::new();
        let mut bare = Vec::new();
        for (component, device) in board.devices() {
            let Some(c) = circuit.component_instance(*component) else {
                continue;
            };
            let name = c.name().to_string();
            let pose = Pose {
                at: vec(device.position()),
                angle: device.rotation().to_deg() as f32,
                bottom: device.mirrored(),
            };
            if !mesh.parts.iter().any(|p| p.name == name) {
                if let Some(model) = models.get(&name) {
                    let areas = footprint(&project, device).map_or(Vec::new(), pad_areas);
                    let (body, covered) = props::build(model, &name, pose, thickness, &areas)
                        .with_context(|| format!("the model of {name}"))?;
                    mesh.parts.extend(body);
                    if covered < areas.len() {
                        let count = areas.len();
                        notes.push(format!(
                            "{name}: its model covers {covered} of {count} pads"
                        ));
                    }
                } else {
                    bare.push(name.clone());
                }
            }
            if let Some(marking) = markings.get(&name) {
                let body: Vec<_> = mesh.parts.iter().filter(|p| p.name == name).collect();
                let font = &board.settings().default_font;
                let font = project.stroke_fonts().font(font)?;
                let pin = pin_one(&project, device);
                let print = marking::build(marking, &body, pose, thickness, pin, font)
                    .with_context(|| format!("the marking of {name}"))?;
                mesh.parts.extend(print);
            }
            poses.insert(name, pose);
        }
        let tolerance = BoardPhysicalGeometry::arc_tolerance();
        let clip = |paths: &[_]| ch::paths_to_clipper(paths, tolerance);
        let mut sides: [Side; 2] = Default::default();
        for (side, out, layer) in [
            (BoardSide::Top, 0, Layer::TOP_COPPER),
            (BoardSide::Bottom, 1, Layer::BOT_COPPER),
        ] {
            let surface = data.surface(side);
            let copper = surface.copper.get(&layer).map_or(Vec::new(), |p| clip(p));
            let mask = clip(&surface.solder_resist);
            let mut openings = clip(&surface.body);
            ch::subtract(&mut openings, &mask, EvenOdd, EvenOdd)?;
            let mut pads = copper.clone();
            ch::intersect(&mut pads, &openings, EvenOdd, NonZero)?;
            sides[out] = Side {
                copper,
                pads,
                mask,
                silk: clip(&surface.silkscreen),
            };
        }
        let mut outline: Vec<Vec2> = data
            .outlines
            .first()
            .context("the board has no outline")?
            .flattened_arcs(tolerance)
            .vertices()
            .iter()
            .map(|v| vec(v.pos))
            .collect();
        if outline.first() != outline.last() {
            outline.push(outline[0]);
        }
        let poured: BTreeSet<String> = board.planes().values().map(|p| net_name(p.net())).collect();
        let seeds = vias
            .iter()
            .filter(|v| poured.contains(&v.net))
            .map(|v| v.at)
            .collect();
        Ok(Self {
            traces,
            vias,
            poses,
            sides,
            outline,
            thickness,
            seeds,
            mesh,
            bare,
            notes,
        })
    }

    pub fn device_parts(&self) -> impl Iterator<Item = &MeshPart> {
        self.mesh
            .parts
            .iter()
            .filter(|p| p.role == SurfaceRole::Device)
    }

    /// Length of all traces in millimeters.
    pub fn length(&self) -> f32 {
        self.traces.iter().map(Trace::length).sum()
    }

    pub fn has_net(&self, net: &str) -> bool {
        self.traces.iter().any(|t| t.net == net) || self.vias.iter().any(|v| v.net == net)
    }
}

type Key = (bool, String, Spot, Spot, i32);

impl Trace {
    pub fn key(&self) -> Key {
        let (a, b) = (um(self.a), um(self.b));
        let width = (self.width * 1000.) as i32;
        (self.top, self.net.clone(), a.min(b), a.max(b), width)
    }

    pub fn length(&self) -> f32 {
        self.a.distance(self.b)
    }

    /// The same copper from its other end.
    pub fn turned(self) -> Self {
        Self {
            a: self.b,
            b: self.a,
            a_pad: self.b_pad,
            b_pad: self.a_pad,
            a_through: self.b_through,
            b_through: self.a_through,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::math::{Vec2, Vec3};

    use super::{Pose, substrate_z};

    #[test]
    fn parts_below_the_board_are_turned_over_and_not_mirrored() {
        for bottom in [false, true] {
            let pose = Pose {
                at: Vec2::new(10., 5.),
                angle: 90.,
                bottom,
            };
            // To the right of the part and 1 mm away from the board.
            let place = pose.place([2., 0., 1.], 1.6);
            let expected = if bottom {
                [10., 3., -1.]
            } else {
                [10., 7., 2.6]
            };
            assert!(Vec3::from(place).distance(expected.into()) < 1e-5);
            let back = Vec3::from(pose.back(place, 1.6));
            assert!(back.distance(Vec3::new(2., 0., 1.)) < 1e-5);
            // Triangles keep their front.
            let [x, y, z] = [Vec3::X, Vec3::Y, Vec3::Z].map(|v| Vec3::from(pose.turn(v.into())));
            assert!(x.cross(y).distance(z) < 1e-5);
        }
    }

    #[test]
    fn substrate_clears_flush_models_on_both_sides() {
        for thickness in [0.01, 1.6] {
            let bottom = substrate_z(0., thickness);
            let top = substrate_z(thickness, thickness);
            assert!(0. < bottom && bottom < top && top < thickness);
            assert!((bottom + top - thickness).abs() < 1e-6);
            let inner = substrate_z(thickness / 4., thickness);
            assert!(bottom < inner && inner < top);
            for z in [-0.008, thickness + 0.008] {
                assert_eq!(substrate_z(z, thickness), z);
            }
        }
    }
}
