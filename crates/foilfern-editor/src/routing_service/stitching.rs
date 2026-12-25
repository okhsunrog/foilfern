//! Places vias which join the pours of a net on all their layers.
//!
//! The free area is the common fill of these layers, minus everything a via
//! should not touch. Vias are then added one by one at the free place which
//! is farthest from the next connection, until every place is within reach.
//! This spreads them evenly and needs no grid. Last, the islands of these
//! pours get a via each, which the fill would drop without a connection.

use clipper::PolyFillType::{EvenOdd, NonZero};
use clipper::{IntPoint, JoinType};
use foilfern_core::export::BoardSide;
use foilfern_core::geometry::{Path, Via};
use foilfern_core::project::board::{Board, BoardPhysicalGeometry};
use foilfern_core::project::{BoardId, NetSignalId, Project};
use foilfern_core::types::{Layer, Length, MaskConfig, Point, PositiveLength, Uuid};
use foilfern_core::utils::clipper_helpers as ch;
use foilfern_core::utils::transform::Transform;
use serde::Serialize;

use crate::board_requirements::sense_traces;
use crate::commands::{AddVia, NetRef, net_name, resolve_board};
use crate::{Error, ProjectEditor, Result};

mod islands;

type Paths = Vec<clipper::Path>;

/// Distance to mask openings and print, for a closed ring of mask.
const MASK_MARGIN: Length = Length::new(100_000);
/// Most places looked at.
const MAX_PLACES: i64 = 60_000;
const ISLAND_ROUNDS: usize = 4;

/// Stitching vias for the pours of one net.
#[derive(Debug, Clone)]
pub struct PlannedStitching {
    pub net: NetSignalId,
    /// Largest distance from a free place to the next connection.
    pub reach: PositiveLength,
    pub drill: Option<PositiveLength>,
    pub size: Option<PositiveLength>,
    /// Two opposite corners. The whole board if omitted.
    pub area: Option<(Point, Point)>,
    /// Also use the courtyards of parts.
    pub under_parts: bool,
    /// Also join islands of the pours from this area on, in mm².
    pub islands: Option<f64>,
    pub limit: usize,
}

/// What stitching did.
#[derive(Debug, Clone, Serialize)]
pub struct Stitching {
    pub net: String,
    pub layers: Vec<Layer>,
    pub vias: usize,
    pub positions_mm: Vec<(f64, f64)>,
    /// Farthest free place from a connection before and after.
    pub distance_before_mm: Option<f64>,
    pub distance_after_mm: f64,
    /// Islands which the fill had dropped and which have a via now, and those
    /// without a place for one.
    #[serde(skip_serializing_if = "is_zero")]
    pub islands: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub islands_left: usize,
    /// The limit stopped it before every place was within reach.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub limited: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(count: &usize) -> bool {
    *count == 0
}

fn grow(mut paths: Paths, by: Length) -> Result<Paths> {
    if !paths.is_empty() {
        ch::offset(
            &mut paths,
            by,
            BoardPhysicalGeometry::arc_tolerance(),
            JoinType::Round,
        )?;
    }
    Ok(paths)
}

/// Even-odd test against all contours.
fn inside(paths: &Paths, x: i64, y: i64) -> bool {
    let mut inside = false;
    for path in paths {
        let mut b = path.last().copied().unwrap_or(IntPoint::new(0, 0));
        for &a in path {
            if (a.y > y) != (b.y > y) {
                let t = (y - a.y) as f64 / (b.y - a.y) as f64;
                if (x as f64) < a.x as f64 + t * (b.x - a.x) as f64 {
                    inside = !inside;
                }
            }
            b = a;
        }
    }
    inside
}

impl PlannedStitching {
    /// Adds the vias to the sandbox, whose planes were filled just now.
    pub(super) fn run(self, sandbox: &mut ProjectEditor, board: BoardId) -> Result<Stitching> {
        let project = sandbox.project();
        let native = resolve_board(project, Some(board))?;
        let mut layers: Vec<Layer> = native
            .planes()
            .values()
            .filter(|p| p.net() == Some(self.net))
            .map(|p| p.layer())
            .collect();
        layers.sort_by_key(|layer| layer.copper_number());
        layers.dedup();
        let name = net_name(project, Some(self.net));
        if layers.len() < 2 {
            return Err(Error::InvalidArgument(format!(
                "Stitching needs pours of {name} on at least two copper layers."
            )));
        }
        let template = AddVia {
            board: Some(board),
            position: Point::default(),
            net: Some(NetRef::Id(self.net)),
            start_layer: None,
            end_layer: None,
            drill_diameter: self.drill,
            size: self.size,
            exposure: None,
        };
        let sample = Via::new(
            Uuid::new_random(),
            Layer::TOP_COPPER,
            Layer::BOT_COPPER,
            Point::default(),
            self.drill,
            self.size,
            MaskConfig::Off,
        )
        .map_err(|e| Error::InvalidArgument(e.to_string()))?;
        let via = native.via_properties(&sample, Some(self.net), project.circuit());
        let free = self.free_area(project, native, &layers, *via.drill_diameter, *via.size)?;
        let mut taken: Vec<(f64, f64)> = Vec::new();
        for segment in native.net_segments().values() {
            if segment.net() == Some(self.net) {
                taken.extend(segment.vias().values().map(|v| v.position().to_mm()));
            }
        }
        for device in native.devices().values() {
            for pad in device.pads(project.library(), project.circuit())? {
                if pad.net() == Some(self.net) && pad.properties().is_tht() {
                    taken.push(pad.position().to_mm());
                }
            }
        }
        let reach = self.reach.to_mm();
        // The distance of every free place to the next connection.
        let mut places: Vec<((f64, f64), f64)> = self
            .places(&free)
            .into_iter()
            .map(|at| {
                let distance = taken
                    .iter()
                    .map(|t| libm::hypot(t.0 - at.0, t.1 - at.1))
                    .fold(f64::INFINITY, f64::min);
                (at, distance)
            })
            .collect();
        let farthest = |places: &[((f64, f64), f64)]| {
            places
                .iter()
                .copied()
                .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.partial_cmp(&a.0).unwrap()))
        };
        let before = farthest(&places).map(|(_, d)| d);
        let mut positions = Vec::new();
        let mut limited = false;
        while let Some((at, distance)) = farthest(&places)
            && distance > reach
        {
            if positions.len() == self.limit {
                limited = true;
                break;
            }
            positions.push(at);
            for (place, distance) in &mut places {
                *distance = distance.min(libm::hypot(at.0 - place.0, at.1 - place.1));
            }
        }
        let round = |v: f64| (v * 1000.).round() / 1000.;
        let hole = (*via.drill_diameter, *via.size);
        for at in &positions {
            sandbox.execute(AddVia {
                position: Point::new(Length::from_mm(at.0)?, Length::from_mm(at.1)?),
                ..template.clone()
            })?;
        }
        let mut islands = Vec::new();
        let mut islands_left = 0;
        // An island can only be joined once the pour below it is.
        for _ in 0..ISLAND_ROUNDS {
            let Some(least) = self.islands.filter(|_| !limited) else {
                break;
            };
            let joined = islands.len();
            islands_left = 0;
            for place in self.island_places(sandbox, board, &layers, hole, least)? {
                match place {
                    Some(position) if positions.len() + islands.len() < self.limit => {
                        sandbox.execute(AddVia {
                            position,
                            ..template.clone()
                        })?;
                        islands.push(position.to_mm());
                    }
                    place => {
                        limited |= place.is_some();
                        islands_left += 1;
                    }
                }
            }
            if islands_left == 0 || islands.len() == joined {
                break;
            }
        }
        positions.extend(&islands);
        Ok(Stitching {
            net: name,
            layers,
            vias: positions.len(),
            distance_before_mm: before.filter(|d| d.is_finite()).map(round),
            distance_after_mm: farthest(&places).map_or(0., |(_, d)| round(d)),
            islands: islands.len(),
            islands_left,
            positions_mm: positions,
            limited,
        })
    }

    /// Where the center of a via may be.
    fn free_area(
        &self,
        project: &Project,
        board: &Board,
        layers: &[Layer],
        drill: Length,
        size: Length,
    ) -> Result<Paths> {
        let tolerance = BoardPhysicalGeometry::arc_tolerance();
        let radius = Length::new(size.to_nm() / 2);
        let mut free: Option<Paths> = None;
        for layer in layers {
            let mut fill = Paths::new();
            for (id, plane) in board.planes() {
                if plane.net() == Some(self.net) && plane.layer() == *layer {
                    let fragments = board.derived().fragments_of(*id);
                    fill.extend(ch::paths_to_clipper(fragments, tolerance));
                }
            }
            ch::unite(&mut fill, NonZero)?;
            // A little less than the via, against rounding.
            let fill = grow(fill, Length::new(-radius.to_nm() - 10_000))?;
            free = Some(match free {
                None => fill,
                Some(mut common) => {
                    ch::intersect(&mut common, &fill, NonZero, NonZero)?;
                    common
                }
            });
        }
        let mut free = free.unwrap_or_default();
        let settings = &board.settings().drc_settings;
        let mut blocked = openings_and_holes(project, board, drill, size)?;
        // Copper on layers without this pour, such as inner signals.
        for segment in board.net_segments().values() {
            for trace in segment.traces().values() {
                if layers.contains(&trace.layer()) {
                    continue;
                }
                let at = |anchor| {
                    board.anchor_position(segment, anchor, project.library(), project.circuit())
                };
                let (Some(from), Some(to)) = (at(trace.p1()), at(trace.p2())) else {
                    continue;
                };
                let outline = Path::obround_line(from, to, trace.width());
                blocked.extend(grow(
                    ch::paths_to_clipper(&[outline], tolerance),
                    radius + *settings.min_copper_copper_clearance() + Length::new(50_000),
                )?);
            }
        }
        if !self.under_parts {
            blocked.extend(grow(courtyards(project, board)?, radius)?);
        }
        ch::unite(&mut blocked, NonZero)?;
        if !blocked.is_empty() {
            ch::subtract(&mut free, &blocked, NonZero, NonZero)?;
        }
        Ok(free)
    }

    /// Evenly spaced places in the free area.
    fn places(&self, free: &Paths) -> Vec<(f64, f64)> {
        let points = || free.iter().flatten();
        let range =
            |of: fn(&IntPoint) -> i64| Some((points().map(of).min()?, points().map(of).max()?));
        let (Some((mut left, mut right)), Some((mut low, mut high))) =
            (range(|p| p.x), range(|p| p.y))
        else {
            return Vec::new();
        };
        if let Some((a, b)) = self.area {
            left = left.max(a.x.to_nm().min(b.x.to_nm()));
            right = right.min(a.x.to_nm().max(b.x.to_nm()));
            low = low.max(a.y.to_nm().min(b.y.to_nm()));
            high = high.min(a.y.to_nm().max(b.y.to_nm()));
        }
        if left > right || low > high {
            return Vec::new();
        }
        // Multiples of 0.05 mm keep the positions readable.
        let mut step = (self.reach.to_nm() / 8).clamp(100_000, 1_000_000) / 50_000 * 50_000;
        while (right - left) / step * ((high - low) / step) > MAX_PLACES {
            step += 50_000;
        }
        let first = |value: i64| value.div_euclid(step) * step + step;
        let mut out = Vec::new();
        let mut y = first(low);
        while y <= high {
            let mut x = first(left);
            while x <= right {
                if inside(free, x, y) {
                    out.push((x as f64 / 1e6, y as f64 / 1e6));
                }
                x += step;
            }
            y += step;
        }
        out
    }
}

/// Where a via would touch an opening in the mask, print, another hole or a
/// sense line.
fn openings_and_holes(
    project: &Project,
    board: &Board,
    drill: Length,
    size: Length,
) -> Result<Paths> {
    let tolerance = BoardPhysicalGeometry::arc_tolerance();
    let radius = Length::new(size.to_nm() / 2);
    let hole = Length::new(drill.to_nm() / 2);
    let data = BoardPhysicalGeometry::from_project(project, board, None)?;
    let settings = &board.settings().drc_settings;
    let mut blocked = Paths::new();
    for side in [BoardSide::Top, BoardSide::Bottom] {
        let surface = data.surface(side);
        let mut openings = ch::paths_to_clipper(&surface.body, tolerance);
        let mask = ch::paths_to_clipper(&surface.solder_resist, tolerance);
        ch::subtract(&mut openings, &mask, EvenOdd, EvenOdd)?;
        blocked.extend(grow(openings, radius + MASK_MARGIN)?);
        let mut print = ch::paths_to_clipper(&surface.silkscreen, tolerance);
        ch::unite(&mut print, EvenOdd)?;
        blocked.extend(grow(print, radius + MASK_MARGIN)?);
    }
    for other in &data.holes {
        // Between the drills, and from the via copper to a bare hole.
        let distance = (hole + *settings.min_drill_drill_clearance())
            .max(radius + *settings.min_copper_npth_clearance());
        let outline = other.path.to_outline_strokes(other.diameter);
        blocked.extend(grow(ch::paths_to_clipper(&outline, tolerance), distance)?);
    }
    // A sense line on the net of the pour, which may not touch it.
    for line in sense_traces(project, board)? {
        let outline = Path::obround_line(line.from, line.to, line.width);
        let distance = radius + *settings.min_copper_copper_clearance();
        blocked.extend(grow(ch::paths_to_clipper(&[outline], tolerance), distance)?);
    }
    Ok(blocked)
}

/// The areas of all parts. A footprint without courtyard counts with the
/// box around its pads.
fn courtyards(project: &Project, board: &Board) -> Result<Paths> {
    let tolerance = BoardPhysicalGeometry::arc_tolerance();
    let mut out = Paths::new();
    for device in board.devices().values() {
        let footprint = device.footprint(project.library())?;
        let transform: Transform = device.transform();
        let yard = [Layer::TOP_COURTYARD, Layer::BOT_COURTYARD];
        let count = out.len();
        for polygon in footprint.polygons().iter() {
            if yard.contains(&polygon.layer()) {
                out.push(ch::path_to_clipper(
                    &transform.map(polygon.path()),
                    tolerance,
                ));
            }
        }
        for circle in footprint.circles().iter() {
            if yard.contains(&circle.layer()) {
                let path =
                    Path::circle(circle.diameter()).translated(transform.map(&circle.center()));
                out.push(ch::path_to_clipper(&path, tolerance));
            }
        }
        if out.len() > count {
            continue;
        }
        let pads = device.pads(project.library(), project.circuit())?;
        let bounds = pads
            .iter()
            .map(|pad| pad.position())
            .fold(None, |bounds, at| match bounds {
                None => Some((at, at)),
                Some((low, high)) => Some((
                    Point::new(low.x.min(at.x), low.y.min(at.y)),
                    Point::new(high.x.max(at.x), high.y.max(at.y)),
                )),
            });
        if let Some((low, high)) = bounds {
            let margin = Point::new(Length::new(700_000), Length::new(700_000));
            let path = Path::rect(low - margin, high + margin);
            out.push(ch::path_to_clipper(&path, tolerance));
        }
    }
    Ok(out)
}
