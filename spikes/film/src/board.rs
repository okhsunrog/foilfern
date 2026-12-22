//! Recorded board states and what changed between them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use bevy::math::Vec2;
use clipper::PolyFillType::{EvenOdd, NonZero};
use foilfern_core::export::BoardSide;
use foilfern_core::fileio::{FilePath, TransactionalDirectory, TransactionalFileSystem};
use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::board::BoardPhysicalGeometry;
use foilfern_core::project::{BoardId, ProjectLoader};
use foilfern_core::types::{Layer, Point};
use foilfern_core::utils::clipper_helpers as ch;
use foilfern_render3d::{BoardMesh, MeshPart, SurfaceRole};

pub type Polygons = Vec<clipper::Path>;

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
}

#[derive(Debug, Clone)]
pub struct Via {
    pub at: Vec2,
    pub size: f32,
    pub net: String,
}

/// Position and rotation (degrees) of a part.
#[derive(Debug, Clone, Copy)]
pub struct Pose {
    pub at: Vec2,
    pub angle: f32,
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
}

fn vec(p: Point) -> Vec2 {
    Vec2::new(p.x.to_mm() as f32, p.y.to_mm() as f32)
}

/// The number part of a net's place in the drawing order.
fn um(p: Vec2) -> (i32, i32) {
    ((p.x * 1000.).round() as i32, (p.y * 1000.).round() as i32)
}

impl State {
    pub fn load(file: &Path) -> Result<Self> {
        let file = FilePath::new(file.canonicalize()?).context("project path")?;
        let fs = TransactionalFileSystem::open_ro(&file.parent_dir().context("no parent")?)?;
        let dir = TransactionalDirectory::new(Arc::new(fs), "");
        let mut project = ProjectLoader::new().open(dir, file.file_name())?;
        let id = BoardId(project.boards().first().context("no board")?.uuid());
        project.rebuild_planes(id, None)?;
        let mesh = BoardMesh::from_project(&project, id, None)?;
        let data = BoardPhysicalGeometry::from_project(&project, project.board(id).unwrap(), None)?;
        // Component bodies need an assembly variant.
        let variant = project
            .circuit()
            .assembly_variants()
            .first()
            .map(|v| foilfern_core::project::AssemblyVariantId(v.uuid()));
        let bodies = BoardMesh::from_project(&project, id, variant)?;
        let mesh = BoardMesh {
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

        let board = project.board(id).unwrap();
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
            let pad = |a: TraceAnchor| {
                matches!(a, TraceAnchor::Pad(_) | TraceAnchor::FootprintPad { .. })
            };
            for trace in segment.traces().values() {
                let (Some(a), Some(b)) = (at(trace.p1()), at(trace.p2())) else {
                    continue;
                };
                traces.push(Trace {
                    a: vec(a),
                    b: vec(b),
                    width: trace.width().to_mm() as f32,
                    top: trace.layer() == Layer::TOP_COPPER,
                    net: net.clone(),
                    a_pad: pad(trace.p1()),
                    b_pad: pad(trace.p2()),
                });
            }
            for via in segment.vias().values() {
                let size = board.via_properties(via, segment.net(), circuit).size;
                vias.push(Via {
                    at: vec(via.position()),
                    size: size.to_mm() as f32,
                    net: net.clone(),
                });
            }
        }
        let mut poses = BTreeMap::new();
        for (component, device) in board.devices() {
            if let Some(c) = circuit.component_instance(*component) {
                poses.insert(
                    c.name().to_string(),
                    Pose {
                        at: vec(device.position()),
                        angle: device.rotation().to_deg() as f32,
                    },
                );
            }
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
        let outline = data
            .outlines
            .first()
            .map(|p| {
                let mut points: Vec<Vec2> = p
                    .flattened_arcs(tolerance)
                    .vertices()
                    .iter()
                    .map(|v| vec(v.pos))
                    .collect();
                if points.first() != points.last() {
                    points.push(points[0]);
                }
                points
            })
            .unwrap_or_default();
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
            thickness: data.thickness.to_mm() as f32,
            seeds,
            mesh,
        })
    }

    pub fn device_parts(&self) -> impl Iterator<Item = &MeshPart> {
        self.mesh
            .parts
            .iter()
            .filter(|p| p.role == SurfaceRole::Device)
    }
}

type Key = (bool, String, (i32, i32), (i32, i32), i32);

impl Trace {
    fn key(&self) -> Key {
        let (a, b) = (um(self.a), um(self.b));
        (
            self.top,
            self.net.clone(),
            a.min(b),
            a.max(b),
            (self.width * 1000.) as i32,
        )
    }
    pub fn length(&self) -> f32 {
        self.a.distance(self.b)
    }
}

/// Traces and vias of `new` which `old` does not have.
pub fn added(old: &State, new: &State) -> (Vec<Trace>, Vec<Via>) {
    let known: BTreeSet<Key> = old.traces.iter().map(Trace::key).collect();
    let holes: BTreeSet<_> = old.vias.iter().map(|v| um(v.at)).collect();
    (
        new.traces
            .iter()
            .filter(|t| !known.contains(&t.key()))
            .cloned()
            .collect(),
        new.vias
            .iter()
            .filter(|v| !holes.contains(&um(v.at)))
            .cloned()
            .collect(),
    )
}

/// A trace which grows from `trace.a` to `trace.b`. Times are relative to the
/// start of its stage.
#[derive(Debug, Clone)]
pub struct Growth {
    pub trace: Trace,
    pub start: f32,
    pub end: f32,
}

#[derive(Debug, Clone)]
pub struct Pop {
    pub via: Via,
    pub start: f32,
}

/// Lets every net grow from one of its pads along its own copper. The nets
/// start one after the other from left to right.
pub fn grow(traces: &[Trace], vias: &[Via], duration: f32) -> (Vec<Growth>, Vec<Pop>) {
    let mut nets: BTreeMap<&str, Vec<&Trace>> = BTreeMap::new();
    for t in traces {
        nets.entry(&t.net).or_default().push(t);
    }
    // Connected pieces of a net, each with the distances from its root.
    struct Piece<'a> {
        root: Vec2,
        far: f32,
        edges: Vec<(&'a Trace, f32, bool)>,
        nodes: BTreeMap<(i32, i32), f32>,
    }
    let mut pieces = Vec::new();
    for edges in nets.values() {
        let mut left: Vec<&Trace> = edges.clone();
        while !left.is_empty() {
            let root = left
                .iter()
                .flat_map(|t| [(t.a_pad, t.a), (t.b_pad, t.b)])
                .min_by(|x, y| (!x.0, x.1.x).partial_cmp(&(!y.0, y.1.x)).unwrap())
                .unwrap()
                .1;
            let mut nodes = BTreeMap::from([(um(root), 0f32)]);
            let mut taken = Vec::new();
            loop {
                // The unused trace which the wave reaches first.
                let next = left
                    .iter()
                    .enumerate()
                    .flat_map(|(i, t)| {
                        [
                            nodes.get(&um(t.a)).map(|d| (*d, i, false)),
                            nodes.get(&um(t.b)).map(|d| (*d, i, true)),
                        ]
                    })
                    .flatten()
                    .min_by(|x, y| x.0.total_cmp(&y.0));
                let Some((from, index, turned)) = next else {
                    break;
                };
                let trace = left.remove(index);
                let end = um(if turned { trace.a } else { trace.b });
                let there = from + trace.length();
                let known = nodes.entry(end).or_insert(there);
                *known = known.min(there);
                taken.push((trace, from, turned));
            }
            let far = taken
                .iter()
                .map(|(t, from, _)| from + t.length())
                .fold(0.1, f32::max);
            pieces.push(Piece {
                root,
                far,
                edges: taken,
                nodes,
            });
        }
    }
    pieces.sort_by(|a, b| a.root.x.total_cmp(&b.root.x));
    let longest = pieces.iter().map(|p| p.far).fold(0.1, f32::max);
    let count = pieces.len().max(1) as f32;
    let (mut growth, mut pops) = (Vec::new(), Vec::new());
    let mut placed = BTreeSet::new();
    for (i, piece) in pieces.iter().enumerate() {
        let own = duration * (0.12 + 0.43 * (piece.far / longest).sqrt());
        let delay = (duration - own) * (i as f32 / count);
        let time = |d: f32| delay + own * d / piece.far;
        for (trace, from, turned) in &piece.edges {
            let mut trace = (*trace).clone();
            if *turned {
                std::mem::swap(&mut trace.a, &mut trace.b);
            }
            growth.push(Growth {
                start: time(*from),
                end: time(from + trace.length()),
                trace,
            });
        }
        for via in vias.iter().filter(|v| v.net == piece.edges[0].0.net) {
            if let Some(d) = piece.nodes.get(&um(via.at))
                && placed.insert(um(via.at))
            {
                pops.push(Pop {
                    via: via.clone(),
                    start: time(*d),
                });
            }
        }
    }
    // Vias without a trace, such as ground stitching.
    let mut lone: Vec<&Via> = vias
        .iter()
        .filter(|v| !placed.contains(&um(v.at)))
        .collect();
    lone.sort_by(|a, b| (a.at.x + a.at.y * 0.4).total_cmp(&(b.at.x + b.at.y * 0.4)));
    let count = lone.len().max(1) as f32;
    pops.extend(lone.iter().enumerate().map(|(i, via)| Pop {
        via: (*via).clone(),
        start: duration * 0.8 * i as f32 / count,
    }));
    (growth, pops)
}
