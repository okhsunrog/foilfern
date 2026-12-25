//! Where a sense line meets other copper of its net (original, no upstream
//! counterpart).
//!
//! A sense line (Kelvin connection) carries no current and has to measure at
//! one pad. It is on the same net as the power copper there, so DRC accepts a
//! second contact anywhere, and the search for a route even makes one if it is
//! shorter. The line then measures somewhere else, or carries current.

use std::collections::{BTreeMap, BTreeSet};

use clipper::PolyFillType::NonZero;

use super::copper_width::{Sheets, copper_at};
use super::plane_fragments_builder::max_arc_tolerance;
use super::spare_copper::{Network, distance_mm};
use super::{Board, BoardExportResult, FootprintPadView, ViaView};
use crate::geometry::{Path, TraceAnchor};
use crate::project::error::{EntityKind, Error};
use crate::project::{BoardId, ComponentInstanceId, NetSignalId, PlaneId, Project};
use crate::types::{Layer, Point, Uuid};
use crate::utils::clipper_helpers::{self as ch, ClipperPaths};
use crate::utils::transform::Transform;

/// A pad of a footprint, by its device and UUID.
pub type PadAddress = (ComponentInstanceId, Uuid);

/// A line to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenseLine {
    pub net: NetSignalId,
    pub from: PadAddress,
    /// The pad where the line has to meet the other copper.
    pub to: PadAddress,
    /// Pads which the line may serve on its way.
    pub taps: BTreeSet<PadAddress>,
}

/// Copper of the net which is not part of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OtherCopper {
    Pour,
    Trace(Uuid),
    Via(Uuid),
    Pad(PadAddress),
}

/// A place where the line touches other copper of its net.
#[derive(Debug, Clone, PartialEq)]
pub struct SenseContact {
    pub with: OtherCopper,
    pub layer: Layer,
    /// Its point farthest from the pad.
    pub at: Point,
    /// Distance of that point from the outline of the pad.
    pub away_mm: f64,
}

/// The copper from the first pad of a line, up to its last one.
#[derive(Debug, Clone, PartialEq)]
pub struct SenseLineCopper {
    /// Whether it leads to the last pad.
    pub reaches: bool,
    pub traces: BTreeSet<Uuid>,
    /// Taps which it does not reach.
    pub missing: BTreeSet<PadAddress>,
    /// The farthest from the last pad first.
    pub contacts: Vec<SenseContact>,
}

fn address(pad: &FootprintPadView) -> PadAddress {
    (pad.device().component(), pad.uuid())
}

/// The copper of a pad on each layer.
fn pad_copper(board: &Board, pad: &FootprintPadView) -> BoardExportResult<Sheets> {
    let joined = board.anchor_trace_layers(pad.trace_anchor());
    let shapes = pad.geometries(&board.copper_layers(), board.design_rules(), &joined);
    let place = Transform::new(pad.position(), pad.rotation(), pad.mirrored());
    copper_at(&shapes, &place)
}

/// The copper of a via on each layer.
fn via_copper(board: &Board, via: &ViaView) -> Sheets {
    let circle = Path::circle(via.size()).translated(via.via().position());
    let circle = ch::path_to_clipper(&circle, max_arc_tolerance());
    let layers = board.copper_layers().into_iter();
    let layers = layers.filter(|layer| via.via().is_on_layer(*layer));
    layers.map(|layer| (layer, vec![circle.clone()])).collect()
}

/// Distance of a point from copper.
fn away_mm(at: Point, copper: &ClipperPaths) -> f64 {
    let place = ch::point_to_clipper(at);
    if copper
        .iter()
        .any(|path| clipper::point_in_polygon(place, path) != 0)
    {
        return 0.;
    }
    let sides = copper.iter().flat_map(|path| {
        let next = path.iter().cycle().skip(1);
        path.iter().zip(next)
    });
    sides
        .map(|(a, b)| {
            let [a, b] = [a, b].map(|p| ch::point_from_clipper(*p));
            distance_mm(at, a, b)
        })
        .fold(f64::INFINITY, f64::min)
}

/// The least rectangle around paths.
fn bounds(paths: &ClipperPaths) -> Option<[i64; 4]> {
    let points = || paths.iter().flatten();
    Some([
        points().map(|p| p.x).min()?,
        points().map(|p| p.y).min()?,
        points().map(|p| p.x).max()?,
        points().map(|p| p.y).max()?,
    ])
}

fn may_touch(a: &ClipperPaths, b: &ClipperPaths) -> bool {
    let (Some(a), Some(b)) = (bounds(a), bounds(b)) else {
        return false;
    };
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

/// Collects the contacts of a line.
struct Contacts<'a> {
    line: &'a Sheets,
    /// The last pad.
    pad: &'a Sheets,
    found: Vec<SenseContact>,
}

impl Contacts<'_> {
    fn add(&mut self, with: OtherCopper, layer: Layer, other: &ClipperPaths) -> Result<(), Error> {
        let Some(line) = self.line.get(&layer).filter(|line| may_touch(line, other)) else {
            return Ok(());
        };
        let mut shared = line.clone();
        ch::intersect(&mut shared, other, NonZero, NonZero)?;
        // A pad has copper on one layer or on all.
        let Some(pad) = self.pad.get(&layer).or(self.pad.values().next()) else {
            return Ok(());
        };
        for place in shared {
            let points = place.iter().map(|p| ch::point_from_clipper(*p));
            let points = points.map(|at| (away_mm(at, pad), at));
            let far = points.max_by(|a, b| a.0.total_cmp(&b.0));
            self.found.extend(far.map(|(away_mm, at)| SenseContact {
                with,
                layer,
                at,
                away_mm,
            }));
        }
        Ok(())
    }

    fn add_all(&mut self, with: OtherCopper, copper: &Sheets) -> Result<(), Error> {
        copper
            .iter()
            .try_for_each(|(layer, copper)| self.add(with, *layer, copper))
    }
}

impl Project {
    /// Follows lines from their first pad along traces, vias and the taps up
    /// to the last pad, and looks where they touch other copper of their net.
    /// Pours with changes since the last fill are filled for this.
    pub fn sense_lines(
        &self,
        board: BoardId,
        lines: &[SenseLine],
    ) -> BoardExportResult<Vec<SenseLineCopper>> {
        let model = self.board(board).ok_or(Error::NotFound {
            kind: EntityKind::Board,
            uuid: board.0,
        })?;
        let nets: BTreeSet<_> = lines.iter().map(|line| line.net).collect();
        let planes = model.planes().values();
        let planes = planes.filter(|plane| plane.net().is_some_and(|net| nets.contains(&net)));
        let layers: BTreeSet<_> = planes.map(|plane| plane.layer()).collect();
        let fills = self.current_fills(board, &layers)?;
        lines
            .iter()
            .map(|line| self.sense_line(model, line, &fills))
            .collect()
    }

    fn sense_line(
        &self,
        board: &Board,
        line: &SenseLine,
        fills: &BTreeMap<PlaneId, Vec<Path>>,
    ) -> BoardExportResult<SenseLineCopper> {
        let tolerance = max_arc_tolerance();
        let network = Network::new(self, board, line.net)?;
        let anchor = |(device, pad): PadAddress| TraceAnchor::FootprintPad {
            device: device.0,
            pad,
        };
        let mut left: Vec<_> = network.find(anchor(line.from)).into_iter().collect();
        let mut seen: BTreeSet<_> = left.iter().copied().collect();
        let mut own = BTreeSet::new();
        let mut reaches = false;
        while let Some(node) = left.pop() {
            for &edge in network.edges_at(node) {
                own.insert(edge);
                for end in network.edges[edge].ends {
                    let at = network.anchor(end);
                    if at == anchor(line.to) {
                        reaches = true;
                    } else if (!network.is_pad(end)
                        || line.taps.iter().any(|tap| at == anchor(*tap)))
                        && seen.insert(end)
                    {
                        left.push(end);
                    }
                }
            }
        }
        let has = |anchor| {
            network
                .find(anchor)
                .is_some_and(|node| seen.contains(&node))
        };

        let mut copper = Sheets::new();
        let mut others = Vec::new();
        let mut last = Sheets::new();
        let mut missing = line.taps.clone();
        let mut sort = |is_own: bool, with: OtherCopper, sheets: Sheets| {
            if is_own {
                for (layer, paths) in sheets {
                    copper.entry(layer).or_default().extend(paths);
                }
            } else {
                others.push((with, sheets));
            }
        };
        for device in board.devices().values() {
            for pad in device.pads(self.library(), self.circuit())? {
                if pad.net() != Some(line.net) {
                    continue;
                }
                let sheets = pad_copper(board, &pad)?;
                let id = address(&pad);
                if id == line.to {
                    last = sheets;
                    continue;
                }
                let is_own = id == line.from || line.taps.contains(&id) && has(anchor(id));
                if is_own {
                    missing.remove(&id);
                }
                sort(is_own, OtherCopper::Pad(id), sheets);
            }
        }
        for (i, edge) in network.edges.iter().enumerate() {
            let [a, b] = edge.ends.map(|end| network.places[end]);
            let path = ch::path_to_clipper(&Path::obround_line(a, b, edge.width), tolerance);
            let sheets = Sheets::from([(edge.layer, vec![path])]);
            sort(own.contains(&i), OtherCopper::Trace(edge.trace), sheets);
        }
        let segments = board.net_segments().values();
        for segment in segments.filter(|segment| segment.net() == Some(line.net)) {
            for via in segment.vias().values() {
                let sheets = via_copper(
                    board,
                    &ViaView::new(via, board, segment.net(), self.circuit())?,
                );
                let id = via.uuid();
                sort(has(TraceAnchor::Via(id)), OtherCopper::Via(id), sheets);
            }
        }
        for sheet in copper.values_mut() {
            ch::unite(sheet, NonZero).map_err(Error::from)?;
        }
        let mut contacts = Contacts {
            line: &copper,
            pad: &last,
            found: Vec::new(),
        };
        for (with, sheets) in &others {
            contacts.add_all(*with, sheets)?;
        }
        let planes = board.planes().values();
        let mut pours = Sheets::new();
        for plane in planes.filter(|plane| plane.net() == Some(line.net)) {
            let filled = fills.get(&plane.id()).map_or(&[][..], Vec::as_slice);
            let filled = ch::paths_to_clipper(filled, tolerance);
            pours.entry(plane.layer()).or_default().extend(filled);
        }
        contacts.add_all(OtherCopper::Pour, &pours)?;
        let mut contacts = contacts.found;
        contacts.sort_by(|a, b| b.away_mm.total_cmp(&a.away_mm));
        Ok(SenseLineCopper {
            reaches,
            traces: own.iter().map(|edge| network.edges[*edge].trace).collect(),
            missing,
            contacts,
        })
    }
}
