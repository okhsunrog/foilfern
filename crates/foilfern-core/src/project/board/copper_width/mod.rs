//! How much copper joins two parts on a net (original, no upstream
//! counterpart).
//!
//! DRC and connectivity are content with a hair. A trace through the pour of
//! a supply leaves them clean while the current has to take a thin way around.
//! This measures the narrowest cross-section on the way: the least width of
//! copper which one had to cut, over all layers and parallel vias, to separate
//! the parts. It is a width and no calculation of current or heat.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Mutex, PoisonError};

use clipper::PolyFillType::{EvenOdd, NonZero};
use rayon::prelude::*;

use super::drc::{BoardDrcData, DrcPad};
use super::plane_fragments_builder::max_arc_tolerance;
use super::{BoardExportResult, BoardPlane};
use crate::geometry::{PadGeometry, Path};
use crate::project::error::{EntityKind, Error};
use crate::project::{BoardId, ComponentInstanceId, NetSignalId, Project};
use crate::types::{Layer, Point};
use crate::utils::clipper_helpers::{self as ch, ClipperPaths};
use crate::utils::transform::Transform;

mod cut;
mod raster;
use raster::Raster;

/// Widths from here on are all the same: wide.
pub const WIDEST_MM: f64 = 20.;
/// Limits of the grid in nanometers.
const FINEST: f64 = 50_000.;
const COARSEST: f64 = 200_000.;
/// About how many cells the grid has, and that for the narrow places.
const CELLS: f64 = 10_000.;
const FINE_CELLS: f64 = 50_000.;
/// A place is narrow below this number of cells.
const NARROW: f64 = 8.;
/// More parts of a net are not compared, the smallest are left out.
const MAX_PARTS: usize = 16;

/// The widths of the last nets by the key of their copper. A change of a
/// board is measured before and after it, and again once it is applied, and
/// most copper is the same each time.
static KNOWN: Mutex<VecDeque<(u64, NetWidths)>> = Mutex::new(VecDeque::new());
const KNOWN_NETS: usize = 64;

/// The narrowest copper between two parts.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CopperWidth {
    /// At most [`WIDEST_MM`], and 0 without a connection.
    pub width_mm: f64,
    /// Middle of the widest piece which would have to be cut.
    pub at_mm: Option<(f64, f64)>,
    /// Layers with a piece, for a via all it passes.
    pub layers: BTreeSet<Layer>,
}

/// The parts on the pours of a net, seen from the one with the most copper.
#[derive(Debug, Clone, PartialEq)]
pub struct NetWidths {
    pub net: NetSignalId,
    pub from: ComponentInstanceId,
    pub to: BTreeMap<ComponentInstanceId, CopperWidth>,
}

/// Copper of a net on each layer.
pub(super) type Sheets = BTreeMap<Layer, ClipperPaths>;

/// A plated hole.
struct Barrel {
    at: Point,
    drill: f64,
    /// Distance to copper which belongs to it.
    reach: f64,
}

/// The pads of a part on a net.
#[derive(Default)]
struct Part {
    pads: usize,
    area: f64,
    /// Whether a pad is in a pour.
    poured: bool,
}

/// All copper of a net.
#[derive(Default)]
struct Copper {
    sheets: Sheets,
    barrels: Vec<Barrel>,
    pads: Vec<(ComponentInstanceId, Sheets)>,
    parts: BTreeMap<ComponentInstanceId, Part>,
}

fn area(paths: &ClipperPaths) -> f64 {
    paths.iter().map(|p| clipper::area(p)).sum::<f64>().abs()
}

fn pad_copper(pad: &DrcPad) -> BoardExportResult<Sheets> {
    let place = Transform::new(pad.position, pad.rotation, pad.mirror);
    copper_at(&pad.geometries, &place)
}

/// The copper of a pad at its place on each layer.
pub(super) fn copper_at(
    geometries: &BTreeMap<Layer, Vec<PadGeometry>>,
    place: &Transform,
) -> BoardExportResult<Sheets> {
    let mut sheets = Sheets::new();
    // Mask and paste have outlines too.
    let copper = geometries.iter().filter(|(layer, _)| layer.is_copper());
    for (layer, shapes) in copper {
        let mut outlines = Vec::new();
        for shape in shapes {
            let shape = shape.to_outlines().map_err(Error::from)?;
            outlines.extend(shape.iter().map(|path| place.map(path)));
        }
        let mut copper = ch::paths_to_clipper(&outlines, max_arc_tolerance());
        ch::unite(&mut copper, NonZero).map_err(Error::from)?;
        // A pad on one side has an empty list for the others.
        if !copper.is_empty() {
            sheets.insert(*layer, copper);
        }
    }
    Ok(sheets)
}

impl Copper {
    /// Collects the copper of a net. `planes` are its planes with their
    /// filled areas.
    fn new<'a>(
        data: &BoardDrcData,
        net: NetSignalId,
        planes: impl Iterator<Item = (&'a BoardPlane, &'a [Path])>,
    ) -> BoardExportResult<Self> {
        let tolerance = max_arc_tolerance();
        let mut own = Self::default();
        let mut pours = Sheets::new();
        for (plane, filled) in planes {
            let filled = ch::paths_to_clipper(filled, tolerance);
            pours.entry(plane.layer()).or_default().extend(filled);
        }
        for pour in pours.values_mut() {
            ch::unite(pour, NonZero).map_err(Error::from)?;
        }
        own.sheets.clone_from(&pours);
        let mut drills = Vec::new();
        for segment in data.segments.values().filter(|s| s.net == Some(net.0)) {
            for trace in &segment.traces {
                let line = Path::obround_line(trace.p1, trace.p2, trace.width);
                let line = ch::path_to_clipper(&line, tolerance);
                own.sheets.entry(trace.layer).or_default().push(line);
            }
            for via in segment.vias.values() {
                let Some((top, bottom)) = via.drill_layer_span else {
                    continue;
                };
                let round =
                    |d| ch::path_to_clipper(&Path::circle(d).translated(via.position), tolerance);
                let span = top.copper_number()..=bottom.copper_number();
                for layer in &data.copper_layers {
                    if span.contains(&layer.copper_number()) {
                        let sheet = own.sheets.entry(*layer).or_default();
                        sheet.push(round(via.size));
                    }
                }
                drills.push(round(via.drill_diameter));
                own.barrels.push(Barrel {
                    at: via.position,
                    drill: via.drill_diameter.to_nm() as f64,
                    reach: via.size.to_nm() as f64 / 2.,
                });
            }
        }
        for device in data.devices.values() {
            let id = ComponentInstanceId(device.uuid);
            for pad in device.pads.values().filter(|p| p.net == Some(net.0)) {
                let copper = pad_copper(pad)?;
                let size = copper.values().map(area).fold(0., f64::max);
                let place = Transform::new(pad.position, pad.rotation, pad.mirror);
                for hole in &pad.holes {
                    let line = hole.path.to_outline_strokes(hole.diameter);
                    let line: Vec<_> = line.iter().map(|path| place.map(path)).collect();
                    drills.extend(ch::paths_to_clipper(&line, tolerance));
                    own.barrels.push(Barrel {
                        at: pad.position,
                        drill: hole.diameter.to_nm() as f64,
                        reach: (size / std::f64::consts::PI).sqrt(),
                    });
                }
                let part = own.parts.entry(id).or_default();
                part.pads += 1;
                part.area += size;
                for (layer, paths) in &copper {
                    let sheet = own.sheets.entry(*layer).or_default();
                    sheet.extend(paths.iter().cloned());
                }
                own.pads.push((id, copper));
            }
        }
        own.find_poured(&pours)?;
        for sheet in own.sheets.values_mut() {
            ch::unite(sheet, NonZero).map_err(Error::from)?;
            ch::subtract(sheet, &drills, EvenOdd, NonZero).map_err(Error::from)?;
        }
        Ok(own)
    }

    /// Marks the parts with a pad in a pour. All pads of a layer are cut with
    /// the pour at once, since a large one has thousands of corners.
    fn find_poured(&mut self, pours: &Sheets) -> BoardExportResult<()> {
        for (layer, pour) in pours {
            let on_layer = self.pads.iter().filter_map(|(_, copper)| copper.get(layer));
            let mut shared: ClipperPaths = on_layer.flatten().cloned().collect();
            ch::intersect(&mut shared, pour, NonZero, NonZero).map_err(Error::from)?;
            for (id, copper) in &self.pads {
                let Some(paths) = copper.get(layer) else {
                    continue;
                };
                let has = |p| {
                    paths
                        .iter()
                        .any(|path| clipper::point_in_polygon(p, path) != 0)
                };
                if let Some(part) = self.parts.get_mut(id)
                    && !part.poured
                {
                    part.poured = shared.iter().flatten().any(|p| has(*p));
                }
            }
        }
        Ok(())
    }

    /// Stands for all the widths depend on.
    fn key(&self, net: NetSignalId) -> u64 {
        let mut key = DefaultHasher::new();
        net.hash(&mut key);
        self.sheets.hash(&mut key);
        self.pads.hash(&mut key);
        for barrel in &self.barrels {
            barrel.at.hash(&mut key);
            key.write_u64(barrel.drill.to_bits());
            key.write_u64(barrel.reach.to_bits());
        }
        let poured = self.parts.iter().filter(|(_, part)| part.poured);
        poured.for_each(|(id, _)| id.hash(&mut key));
        key.finish()
    }

    /// Widths between the largest parts on the pours.
    fn pour_widths(&self, net: NetSignalId) -> Option<NetWidths> {
        let mut parts = self.poured_parts();
        parts.truncate(MAX_PARTS + 1);
        let from = *parts.first()?;
        let key = self.key(net);
        let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        let found = known().iter().find(|(old, _)| *old == key).cloned();
        if let Some((_, widths)) = found {
            return Some(widths);
        }
        let widths = self.widths(net, from, parts);
        let mut known = known();
        known.truncate(KNOWN_NETS - 1);
        known.push_front((key, widths.clone()));
        Some(widths)
    }

    /// Parts on the pours, those with the largest pads first.
    fn poured_parts(&self) -> Vec<ComponentInstanceId> {
        let mut parts: Vec<_> = self.parts.iter().filter(|(_, p)| p.poured).collect();
        parts.sort_by(|a, b| b.1.area.total_cmp(&a.1.area));
        parts.into_iter().map(|(id, _)| *id).collect()
    }

    /// Widths between a part and others, for those which are on the net. A
    /// finer grid follows for the narrow places.
    fn widths(
        &self,
        net: NetSignalId,
        from: ComponentInstanceId,
        to: impl IntoIterator<Item = ComponentInstanceId>,
    ) -> NetWidths {
        let to: Vec<_> = to.into_iter().filter(|id| *id != from).collect();
        let mut near = vec![from];
        let mut widths = BTreeMap::new();
        let area: f64 = self.sheets.values().map(area).sum();
        let pitch = |cells: f64| (area / cells).sqrt().clamp(FINEST, COARSEST);
        let known = self.parts.contains_key(&from);
        let raster = |pitch| Raster::new(self, pitch).filter(|_| known);
        if let Some(raster) = raster(pitch(CELLS)) {
            widths = raster.widths(self, &mut near, &to);
        }
        let limit = NARROW * pitch(CELLS) / 1e6;
        let narrow = |id: &ComponentInstanceId| widths.get(id).is_some_and(|w| w.width_mm < limit);
        let narrow: Vec<_> = to.iter().copied().filter(narrow).collect();
        if pitch(FINE_CELLS) < 0.8 * pitch(CELLS)
            && !narrow.is_empty()
            && let Some(raster) = raster(pitch(FINE_CELLS))
        {
            widths.extend(raster.widths(self, &mut near, &narrow));
        }
        NetWidths {
            net,
            from,
            to: widths,
        }
    }
}

impl Project {
    /// The narrowest copper on a net from one part to others. Without `from`
    /// it is the part on a pour with the largest pads, and without `to` they
    /// are the largest others on a pour. Parts without a pad on the net are
    /// left out. The planes have to be filled.
    pub fn copper_widths(
        &self,
        board: BoardId,
        net: NetSignalId,
        from: Option<ComponentInstanceId>,
        to: &BTreeSet<ComponentInstanceId>,
    ) -> BoardExportResult<Option<NetWidths>> {
        let copper = self.net_copper(board, &self.copper_data(board)?, net)?;
        let mut parts = copper.poured_parts();
        let from = from.or_else(|| parts.iter().copied().find(|part| !to.contains(part)));
        Ok(from.map(|from| {
            if to.is_empty() {
                parts.retain(|part| *part != from);
                parts.truncate(MAX_PARTS);
                copper.widths(net, from, parts)
            } else {
                copper.widths(net, from, to.iter().copied())
            }
        }))
    }

    /// The narrowest copper from the part with the largest pads to the
    /// largest others on the pours of each net. The planes have to be filled.
    pub fn pour_widths(
        &self,
        board: BoardId,
        nets: &BTreeSet<NetSignalId>,
    ) -> BoardExportResult<Vec<NetWidths>> {
        if nets.is_empty() {
            return Ok(Vec::new());
        }
        let data = self.copper_data(board)?;
        let measure = |&net: &NetSignalId| Ok(self.net_copper(board, &data, net)?.pour_widths(net));
        let nets: Vec<_> = nets.iter().collect();
        let found: BoardExportResult<Vec<_>> = nets.into_par_iter().map(measure).collect();
        Ok(found?.into_iter().flatten().collect())
    }

    fn net_copper(
        &self,
        board: BoardId,
        data: &BoardDrcData,
        net: NetSignalId,
    ) -> BoardExportResult<Copper> {
        let model = self.board(board).ok_or(Error::NotFound {
            kind: EntityKind::Board,
            uuid: board.0,
        })?;
        let planes = model.planes().values().filter(|p| p.net() == Some(net));
        let filled = planes.map(|p| (p, model.derived().fragments_of(p.id())));
        Copper::new(data, net, filled)
    }

    fn copper_data(&self, board: BoardId) -> BoardExportResult<BoardDrcData> {
        let model = self.board(board).ok_or(Error::NotFound {
            kind: EntityKind::Board,
            uuid: board.0,
        })?;
        let settings = model.settings().drc_settings.clone();
        Ok(BoardDrcData::new(self, board, &settings, true)?)
    }
}
