//! Recorded board states and what changed between them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use bevy::math::Vec2;
use clipper::PolyFillType::{EvenOdd, NonZero};
use foilfern_core::export::BoardSide;
use foilfern_core::fileio::{
    FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem,
};
use foilfern_core::geometry::{Path as Outline, TraceAnchor};
use foilfern_core::library::pkg::Footprint;
use foilfern_core::project::board::{
    Board, BoardDevice, BoardPhysicalGeometry, ReferenceSelection,
};
use foilfern_core::project::{AssemblyVariantId, BoardId, Project, ProjectLoader};
use foilfern_core::types::{Layer, Point};
use foilfern_core::utils::clipper_helpers as ch;
use foilfern_core::utils::transform::Transform as Placement;
use foilfern_render3d::{BoardMesh, BoardSnapshot, Marking, MeshPart, Pose, SurfaceRole};
use foilfern_step::{Lands, ModelFootprint, StepModel};

use crate::props;
use crate::script::Script;
use crate::xray::bytes;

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
    /// Height above the bottom side of a trace inside the board, otherwise 0.
    pub inside: f32,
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

/// Flat regions of one board side.
#[derive(Debug, Default, Clone)]
pub struct Side {
    pub copper: Polygons,
    pub pads: Polygons,
    pub mask: Polygons,
    pub silk: Polygons,
}

/// The copper of a plane on one of the two sides.
#[derive(Debug, Clone)]
pub struct Pour {
    pub net: String,
    pub top: bool,
    pub copper: Polygons,
}

pub struct State {
    pub traces: Vec<Trace>,
    pub vias: Vec<Via>,
    pub poses: BTreeMap<String, Pose>,
    pub sides: [Side; 2],
    /// Copper inside the board, from above.
    pub inner: Vec<Polygons>,
    pub pours: Vec<Pour>,
    pub outline: Vec<Vec2>,
    pub thickness: f32,
    /// Where the pours start to flow.
    pub seeds: Vec<Vec2>,
    /// Trace length of each net with a pour next to it, and in total.
    covered: BTreeMap<String, [f64; 2]>,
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

/// Trace lengths of some nets with a pour next to them and in total, for
/// [`State::covered`].
fn coverage(
    project: &Project,
    id: BoardId,
    nets: &BTreeSet<String>,
) -> Result<BTreeMap<String, [f64; 2]>> {
    if nets.is_empty() {
        return Ok(BTreeMap::new());
    }
    let board = project.board(id).context("no board")?;
    let mut signals = project.circuit().net_signals().clone();
    signals.retain(|_, net| nets.contains(net.name().as_str()));
    let pours = board.planes().values();
    let pours: BTreeSet<_> = pours.filter_map(|p| Some((p.layer(), p.net()?))).collect();
    let mut lengths = BTreeMap::<_, [f64; 2]>::new();
    for (reference_layer, reference_net) in pours {
        let selection = ReferenceSelection {
            signal_nets: signals.keys().copied().collect(),
            reference_net,
            reference_layer,
        };
        let found = project.full_width_reference_coverage(id, &selection)?;
        for (net, measured) in found.nets {
            let gaps: f64 = measured.gaps.iter().map(|g| g.length_mm()).sum();
            let sum = lengths.entry(net).or_default();
            sum[0] += measured.checked_mm - gaps;
            sum[1] += measured.checked_mm;
        }
    }
    let named = |(net, lengths)| Some((signals.get(&net)?.name().to_string(), lengths));
    Ok(lengths.into_iter().filter_map(named).collect())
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

/// All copper of a layer inside the board. No view of a finished board shows
/// it, so [`BoardPhysicalGeometry`] leaves it out.
fn inner_copper(project: &Project, board: &Board, layer: Layer) -> Result<Polygons> {
    let planes = board.planes().iter().filter(|(_, p)| p.layer() == layer);
    let mut shapes: Vec<_> = planes
        .flat_map(|(id, _)| board.derived().fragments_of(*id).iter().cloned())
        .collect();
    let mut drills = Vec::new();
    for segment in board.net_segments().values() {
        let at =
            |anchor| board.anchor_position(segment, anchor, project.library(), project.circuit());
        for trace in segment.traces().values().filter(|t| t.layer() == layer) {
            if let (Some(a), Some(b)) = (at(trace.p1()), at(trace.p2())) {
                shapes.push(Outline::obround_line(a, b, trace.width()));
            }
        }
        for via in segment.vias().values() {
            let real = board.via_properties(via, segment.net(), project.circuit());
            let round = |diameter| Outline::circle(diameter).translated(via.position());
            shapes.push(round(real.size));
            drills.push(round(real.drill_diameter));
        }
    }
    let (layers, rules) = (board.copper_layers(), board.design_rules());
    for device in board.devices().values() {
        for pad in device.pads(project.library(), project.circuit())? {
            let joined = board.anchor_trace_layers(pad.trace_anchor());
            let place = Placement::new(pad.position(), pad.rotation(), pad.mirrored());
            let copper = pad.geometries(&layers, rules, &joined);
            for shape in copper.get(&layer).into_iter().flatten() {
                shapes.extend(shape.to_outlines()?.iter().map(|path| place.map(path)));
            }
            for hole in pad.properties().holes().iter() {
                let lines = hole.path().to_outline_strokes(hole.diameter());
                drills.extend(lines.iter().map(|path| place.map(path)));
            }
        }
    }
    let tolerance = BoardPhysicalGeometry::arc_tolerance();
    let mut copper = ch::paths_to_clipper(&shapes, tolerance);
    ch::unite(&mut copper, NonZero)?;
    let drills = ch::paths_to_clipper(&drills, tolerance);
    ch::subtract(&mut copper, &drills, EvenOdd, NonZero)?;
    Ok(copper)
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
        let fit = outline.fit(footprint.into(), &footprint.into());
        if fit.given.pose == fit.best.pose {
            continue;
        }
        let (old, new) = (fit.given.pose.position_mm, fit.best.pose.position_mm);
        let mut shift = Vec2::new((new[0] - old[0]) as f32, (new[1] - old[1]) as f32);
        if device.mirrored() {
            shift.x = -shift.x;
        }
        let shift = Vec2::from_angle(device.rotation().to_rad() as f32).rotate(shift);
        let name = component.name().as_str();
        let up = fit.raised_mm() as f32;
        notes.push(format!(
            "{name}: moved the 3D model by {:.2} mm and up by {up:.2} mm onto its pads",
            shift.length()
        ));
        let up = if device.mirrored() { -up } else { up };
        for part in mesh.parts.iter_mut().filter(|p| p.name == name) {
            for p in &mut part.positions {
                p[0] += shift.x;
                p[1] += shift.y;
                p[2] += up;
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
    /// Loads the project `file` with what the script adds to it.
    pub fn load(file: &Path, script: &Script) -> Result<Self> {
        let markings = &script.markings;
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
        let snapshot = BoardSnapshot::from_project(&project, id, variant)?;
        let mut bodies = BoardMesh::placed(&snapshot)?;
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
        let slabs = data.inner_layer_count as f32 + 1.;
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
                    inside: if trace.layer().is_inner() {
                        thickness * (1. - trace.layer().copper_number() as f32 / slabs)
                    } else {
                        0.
                    },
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
            let pose = Pose::from(&device.transform());
            if !mesh.parts.iter().any(|p| p.name == name) {
                if let Some(model) = script.models.get(&name) {
                    let lands =
                        footprint(&project, device).map_or_else(Lands::default, Lands::from);
                    let (body, covered) = props::build(model, &name, pose, thickness, &lands)
                        .with_context(|| format!("the model of {name}"))?;
                    mesh.parts.extend(body);
                    if covered < lands.pads.len() {
                        let count = lands.pads.len();
                        notes.push(format!(
                            "{name}: its model covers {covered} of {count} pads"
                        ));
                    }
                } else {
                    bare.push(name.clone());
                }
            }
            poses.insert(name, pose);
        }
        // Only now all bodies are where they stay.
        mesh.solder(&data);
        for part in &mut mesh.parts {
            let Some(color) = script.metal.get(&part.name) else {
                continue;
            };
            let own = [0, 1, 2].map(|i| (part.color[i] * 255.).round() as u8);
            if own == bytes(color) {
                // Tinned sheet, darker than the paint it has in the model.
                part.color = [0.72, 0.73, 0.74, 1.];
                (part.metallic, part.roughness) = (0.9, 0.36);
            }
        }
        let mut prints = snapshot.markings;
        for (name, marking) in markings.iter().filter(|(n, _)| poses.contains_key(*n)) {
            let font = &board.settings().default_font;
            let font = project.stroke_fonts().font(font)?;
            let print = Marking::new(font, &marking.lines, &marking.date);
            prints.insert(name.clone(), print);
        }
        for (name, print) in &prints {
            let done = mesh.mark(&data, name, print);
            ensure!(
                done || !markings.contains_key(name),
                "the marking of {name}: it has no 3D model with a flat top"
            );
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
        let inner = (1..=data.inner_layer_count as usize)
            .filter_map(Layer::inner_copper)
            .map(|layer| inner_copper(&project, board, layer))
            .collect::<Result<_>>()?;
        let outer = board.planes().iter().filter(|(_, p)| !p.layer().is_inner());
        let pours = outer
            .map(|(id, plane)| Pour {
                net: net_name(plane.net()),
                top: plane.layer() == Layer::TOP_COPPER,
                copper: clip(board.derived().fragments_of(*id)),
            })
            .collect();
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
            inner,
            pours,
            outline,
            thickness,
            seeds,
            covered: coverage(&project, id, &script.measured)?,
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

    /// The solder of parts, one mesh per part and side.
    pub fn joints(&self) -> impl Iterator<Item = &MeshPart> {
        self.mesh
            .parts
            .iter()
            .filter(|p| p.role == SurfaceRole::SolderJoint)
    }

    /// Length of all traces in millimeters.
    pub fn length(&self) -> f32 {
        self.traces.iter().map(Trace::length).sum()
    }

    /// Share of the traces of some nets which have a pour below or above them
    /// over their whole width, 0 to 1. The current of fast signals returns
    /// there. The same measurement as `reference_coverage` with `full_width`.
    pub fn covered(&self, nets: &[String]) -> f32 {
        let lengths = nets.iter().filter_map(|net| self.covered.get(net));
        let [with, all] = lengths.fold([0.; 2], |sum, l| [sum[0] + l[0], sum[1] + l[1]]);
        if all > 0. { (with / all) as f32 } else { 0. }
    }

    /// The number of the copper layer of a trace, 0 is the top side.
    pub fn layer(&self, trace: &Trace) -> usize {
        let slabs = self.inner.len() + 1;
        if trace.top {
            0
        } else if trace.inside > 0. {
            ((1. - trace.inside / self.thickness) * slabs as f32).round() as usize
        } else {
            slabs
        }
    }

    /// All copper of a layer, 0 is the top side.
    pub fn copper(&self, layer: usize) -> &Polygons {
        match layer.checked_sub(1) {
            None => &self.sides[0].copper,
            Some(inner) => self.inner.get(inner).unwrap_or(&self.sides[1].copper),
        }
    }

    pub fn has_net(&self, net: &str) -> bool {
        self.traces.iter().any(|t| t.net == net) || self.vias.iter().any(|v| v.net == net)
    }
}

type Key = (bool, String, Spot, Spot, Spot);

impl Trace {
    pub fn key(&self) -> Key {
        let (a, b) = (um(self.a), um(self.b));
        let form = um(Vec2::new(self.width, self.inside));
        (self.top, self.net.clone(), a.min(b), a.max(b), form)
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
    use super::substrate_z;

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
