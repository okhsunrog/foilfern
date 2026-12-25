//! Vias beside pads, each at the nearest free place.
//!
//! The small ground pads of a board each need a way down to the ground plane,
//! before the traces around them take the room. The router knows which places
//! are clear of foreign copper and holes. This picks the first one where the
//! via also stays off the openings in the solder mask, so no solder runs into
//! the hole.

use std::collections::{BTreeMap, BTreeSet};

use clipper::IntPoint;
use foilfern_autoroute::{LayerScope, Obstacle, Shape};
use foilfern_core::project::board::BoardPhysicalGeometry;
use foilfern_core::project::board::drc::{BoardDrcData, DrcPad};
use foilfern_core::project::{BoardId, ComponentInstanceId, NetSignalId};
use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};
use foilfern_core::utils::clipper_helpers as ch;
use foilfern_core::utils::transform::Transform;
use serde::Serialize;

use crate::board_requirements::sense_traces;
use crate::commands::autoroute::extract_problem;
use crate::commands::{AddTrace, AddVia, Autoroute, NetRef, TraceEndpoint, resolve_board};
use crate::{Error, ProjectEditor, Result};

/// Distance of the via to the copper of pads. The mask opening of a pad is
/// usually less wider than it.
const BESIDE: f64 = 50_000.;

type PadId = (ComponentInstanceId, Uuid);

/// The pads which get a via.
#[derive(Debug, Clone)]
pub enum LonePads {
    These(Vec<PadId>),
    /// All SMT pads of a net which have neither a trace nor a via, except
    /// some.
    OfNet(NetSignalId, BTreeSet<PadId>),
}

/// A via for each of several SMT pads, joined by a straight trace.
#[derive(Debug, Clone)]
pub struct PlannedViasBeside {
    pub pads: LonePads,
    /// Longest distance from the edge of a pad.
    pub reach: PositiveLength,
    pub drill: PositiveLength,
    pub size: PositiveLength,
    pub width: PositiveLength,
}

/// What was found for the pads.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ViasBeside {
    pub vias: usize,
    /// Pads without a free place within reach.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub no_place: Vec<String>,
}

/// An SMT pad with the outline of its copper.
struct Land<'a> {
    id: PadId,
    pad: &'a DrcPad,
    layer: Layer,
    outline: Vec<Vec<IntPoint>>,
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    libm::hypot(a[0] - b[0], a[1] - b[1])
}

fn at(p: Point) -> [f64; 2] {
    [p.x.to_nm() as f64, p.y.to_nm() as f64]
}

impl<'a> Land<'a> {
    fn new(component: Uuid, pad: &'a DrcPad) -> Result<Option<Self>> {
        if !pad.holes.is_empty() {
            return Ok(None);
        }
        let copper = pad.geometries.iter().find(|(layer, _)| layer.is_copper());
        let Some((&layer, shapes)) = copper else {
            return Ok(None);
        };
        let place = Transform::new(pad.position, pad.rotation, pad.mirror);
        let mut outline = Vec::new();
        for shape in shapes {
            let paths = shape.to_outlines()?;
            let paths: Vec<_> = paths.iter().map(|path| place.map(path)).collect();
            outline.extend(ch::paths_to_clipper(
                &paths,
                BoardPhysicalGeometry::arc_tolerance(),
            ));
        }
        Ok(Some(Self {
            id: (ComponentInstanceId(component), pad.uuid),
            pad,
            layer,
            outline,
        }))
    }

    /// Distance from the middle to the farthest corner.
    fn radius(&self) -> f64 {
        let corners = self.outline.iter().flatten();
        let far = corners.map(|p| distance(at(self.pad.position), [p.x as f64, p.y as f64]));
        far.fold(0., f64::max)
    }

    /// Distance of a place to the copper, 0 inside.
    fn distance_to(&self, place: [f64; 2]) -> f64 {
        let to = |path: &Vec<IntPoint>| {
            let mut inside = false;
            let mut least = f64::INFINITY;
            for (i, a) in path.iter().enumerate() {
                let b = path[(i + 1) % path.len()];
                let ([ax, ay], [bx, by]) =
                    ([a.x, a.y].map(|v| v as f64), [b.x, b.y].map(|v| v as f64));
                let (dx, dy) = (bx - ax, by - ay);
                if (ay > place[1]) != (by > place[1]) && place[0] < ax + (place[1] - ay) / dy * dx {
                    inside = !inside;
                }
                let along = (place[0] - ax) * dx + (place[1] - ay) * dy;
                let t = (along / (dx * dx + dy * dy).max(1.)).clamp(0., 1.);
                least = least.min(distance(place, [ax + t * dx, ay + t * dy]));
            }
            if inside { 0. } else { least }
        };
        self.outline.iter().map(to).fold(f64::INFINITY, f64::min)
    }
}

impl PlannedViasBeside {
    /// Adds the vias and traces to the sandbox.
    pub(super) fn run(self, sandbox: &mut ProjectEditor, board: BoardId) -> Result<ViasBeside> {
        if self.size <= self.drill {
            return Err(Error::InvalidArgument(
                "Pad fanout via size must exceed its drill diameter.".into(),
            ));
        }
        let project = sandbox.project();
        let settings = resolve_board(project, Some(board))?
            .settings()
            .drc_settings
            .clone();
        let data = BoardDrcData::new(project, board, &settings, true)
            .map_err(|e| Error::InvalidArgument(e.to_string()))?;
        let mut lands = Vec::new();
        for device in data.devices.values() {
            for pad in device.pads.values() {
                lands.extend(Land::new(device.uuid, pad)?);
            }
        }
        let chosen = self.chosen(&data, &lands)?;
        let mut groups = BTreeMap::<(Uuid, Layer), Vec<&Land>>::new();
        for land in chosen {
            let net = land.pad.net.ok_or(Error::PadNotConnected)?;
            groups.entry((net, land.layer)).or_default().push(land);
        }
        let mut found = ViasBeside::default();
        for ((net, layer), pads) in groups {
            let net = NetSignalId(net);
            let places = self.places(sandbox, board, (net, layer), &pads, &lands)?;
            for (land, place) in pads.into_iter().zip(places) {
                let Some(position) = place else {
                    let part = sandbox.project().circuit().component_instance(land.id.0);
                    let part = part.map_or("?", |part| part.name().as_str());
                    let pad = &land.pad.lib_pkg_pad_name;
                    found.no_place.push(format!("{part}.{pad}"));
                    continue;
                };
                self.connect(sandbox, board, net, land, position)?;
                found.vias += 1;
            }
        }
        Ok(found)
    }

    /// The pads to connect, in the order of the request.
    fn chosen<'l, 'a>(
        &self,
        data: &BoardDrcData,
        lands: &'l [Land<'a>],
    ) -> Result<Vec<&'l Land<'a>>> {
        match &self.pads {
            LonePads::These(pads) => pads
                .iter()
                .map(|id| {
                    lands.iter().find(|land| land.id == *id).ok_or_else(|| {
                        Error::InvalidArgument("Pad fanout requires an SMT pad.".into())
                    })
                })
                .collect(),
            LonePads::OfNet(net, except) => {
                let segments = data.segments.values().filter(|s| s.net == Some(net.0));
                let vias: Vec<_> = segments
                    .flat_map(|segment| segment.vias.values())
                    .map(|via| at(via.position))
                    .collect();
                let lone = |land: &&Land| {
                    land.pad.net == Some(net.0)
                        && !except.contains(&land.id)
                        && land.pad.layers_with_traces.is_empty()
                        && vias.iter().all(|via| land.distance_to(*via) > 0.)
                };
                Ok(lands.iter().filter(lone).collect())
            }
        }
    }

    /// A place for each of the pads, which are on one net and one layer.
    fn places(
        &self,
        sandbox: &ProjectEditor,
        board: BoardId,
        (net, layer): (NetSignalId, Layer),
        pads: &[&Land],
        lands: &[Land],
    ) -> Result<Vec<Option<Point>>> {
        let options = Autoroute {
            board: Some(board),
            trace_width: Some(self.width),
            via_drill: Some(self.drill),
            via_size: Some(self.size),
            // The leads run on the layer of the pads.
            layers: Some(vec![layer]),
            ..Default::default()
        };
        let nets = BTreeSet::from([net]);
        let mut extracted = extract_problem(sandbox.project(), board, &options, Some(&nets))?;
        if extracted.problem.rules.no_vias.contains(&net.0) {
            return Ok(vec![None; pads.len()]);
        }
        let own: Vec<_> = lands.iter().filter(|l| l.pad.net == Some(net.0)).collect();
        let off = self.size.to_nm() as f64 / 2. + BESIDE;
        let model = resolve_board(sandbox.project(), Some(board))?;
        // Neither the via nor its lead may touch a sense line of the net.
        for line in sense_traces(sandbox.project(), model)? {
            let shape = Shape::Segment {
                start: line.from,
                end: line.to,
                width: line.width,
            };
            if line.net == net {
                let copper = Obstacle::copper(shape, LayerScope::single(line.layer), None);
                extracted.problem.obstacles.push(copper);
            }
        }
        let web = *model.settings().drc_settings.min_drill_drill_clearance();
        let spacing = (*self.drill + web).to_nm() as f64;
        let mut taken: Vec<[f64; 2]> = Vec::new();
        let reach = self.reach.to_nm() as f64;
        let accept = |pad: usize, place: Point| {
            let place = at(place);
            let free = taken.iter().all(|via| distance(*via, place) >= spacing)
                && pads[pad].distance_to(place) <= reach
                && own.iter().all(|land| land.distance_to(place) >= off);
            if free {
                taken.push(place);
            }
            free
        };
        let mut anchors = Vec::with_capacity(pads.len());
        for land in pads {
            let radius = Length::new(land.radius() as i64) + *self.reach;
            anchors.push((land.pad.position, PositiveLength::new(radius)?));
        }
        let problem = &extracted.problem;
        let places =
            foilfern_autoroute::choose_escape_vias(problem, net.0, layer, &anchors, accept)?;
        Ok(places)
    }

    fn connect(
        &self,
        sandbox: &mut ProjectEditor,
        board: BoardId,
        net: NetSignalId,
        land: &Land,
        position: Point,
    ) -> Result<()> {
        let added = sandbox.execute(AddVia {
            board: Some(board),
            position,
            net: Some(NetRef::Id(net)),
            start_layer: None,
            end_layer: None,
            drill_diameter: Some(self.drill),
            size: Some(self.size),
            exposure: None,
        })?;
        let (component, pad) = land.id;
        sandbox.execute(AddTrace {
            board: Some(board),
            start: TraceEndpoint::FootprintPad { component, pad },
            end: TraceEndpoint::Via(added.via),
            points: Vec::new(),
            layer: Some(land.layer),
            width: Some(self.width),
            net: Some(NetRef::Id(net)),
        })?;
        Ok(())
    }
}
