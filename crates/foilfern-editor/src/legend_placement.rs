//! Geometric placement checks for board legend text (no upstream counterpart).
//!
//! Uses the native DRC extractor and exact regions, including native stroke
//! fonts and mask openings. Search callers provide bounded poses and checkpoints;
//! they still run full DRC on the selected patch before publishing it.

use foilfern_core::geometry::Path;
use foilfern_core::project::board::drc::{BoardDrcData, DrcStrokeText, GeometryGenerator, Result};
use foilfern_core::project::board::{
    Board, BoardDevice, BoardPhysicalGeometry, BoardStrokeTextData,
};
use foilfern_core::project::{BoardId, Project};
use foilfern_core::types::{Layer, Length, UnsignedLength, Uuid};
use foilfern_core::utils::rational_union::Region;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

// Footprints can reuse the same local text UUID on different devices.
pub type TextKey = (Option<Uuid>, Uuid);

/// Cached board obstacles for a single text search. Coordinates are board nm.
pub struct LegendObstacles {
    board: Region,
    mask: Region,
    courtyards: Vec<(Uuid, Region)>,
    other_texts: BTreeMap<TextKey, Region>,
    clearance: Length,
    /// Devices without courtyard geometry; outlines are used as a fallback.
    pub outline_fallbacks: Vec<Uuid>,
    /// Devices without courtyard or outline geometry whose area was
    /// estimated from their pads and own legend drawing plus a margin.
    pub estimated_courtyards: Vec<Uuid>,
    /// Devices without courtyard, outline, pad or legend geometry.
    pub unknown_devices: Vec<Uuid>,
}

/// Nominal IPC-7351 courtyard excess around an estimated device body.
const ESTIMATED_COURTYARD_MARGIN: Length = Length::new(250_000);

#[derive(Debug, Serialize)]
pub struct LegendCheck {
    pub outside_board: bool,
    pub mask_overlap: bool,
    pub courtyard_overlaps: Vec<Uuid>,
    pub text_overlap: bool,
}

impl LegendCheck {
    pub fn clear(&self) -> bool {
        !self.outside_board
            && !self.mask_overlap
            && self.courtyard_overlaps.is_empty()
            && !self.text_overlap
    }
}

/// Bounding box of the device's pads on `copper` and its own legend
/// polygons and circles on `legend`, expanded by the nominal margin.
fn estimated_courtyard(
    d: &foilfern_core::project::board::drc::DrcDevice,
    copper: Layer,
    legend: &[Layer],
) -> Result<Region> {
    let mut lo = (i64::MAX, i64::MAX);
    let mut hi = (i64::MIN, i64::MIN);
    let mut include = |x: i64, y: i64| {
        lo = (lo.0.min(x), lo.1.min(y));
        hi = (hi.0.max(x), hi.1.max(y));
    };
    let mut pads = generator();
    for pad in d.pads.values() {
        pads.add_pad(pad, copper, Length::ZERO)?;
    }
    for (min, max) in pads.take_region()?.path_bounds() {
        for corner in [min, max] {
            let p = corner.rounded()?;
            include(p.x, p.y);
        }
    }
    let transform = d.transform();
    for polygon in &d.polygons {
        if legend.contains(&transform.map(&polygon.layer)) {
            for vertex in transform.map(&polygon.path).vertices() {
                include(vertex.pos.x.to_nm(), vertex.pos.y.to_nm());
            }
        }
    }
    for circle in &d.circles {
        if legend.contains(&transform.map(&circle.layer)) {
            let center = transform.map(&circle.center);
            let r = circle.diameter.to_nm() / 2;
            include(center.x.to_nm() - r, center.y.to_nm() - r);
            include(center.x.to_nm() + r, center.y.to_nm() + r);
        }
    }
    if lo.0 > hi.0 {
        return Ok(Region::default());
    }
    let m = ESTIMATED_COURTYARD_MARGIN.to_nm();
    let mut geometry = generator();
    geometry.add_device_outline(&Path::rect(
        foilfern_core::types::Point::from_nm(lo.0 - m, lo.1 - m),
        foilfern_core::types::Point::from_nm(hi.0 + m, hi.1 + m),
    ));
    geometry.take_region()
}

fn generator() -> GeometryGenerator {
    GeometryGenerator::new(BoardPhysicalGeometry::arc_tolerance())
}

fn text_region(text: &DrcStrokeText, offset: Length) -> Result<Region> {
    let mut geometry = generator();
    geometry.add_stroke_text(text, offset)?;
    geometry.take_region()
}

fn add_area(geometry: &mut GeometryGenerator, path: &Path) -> Result<()> {
    geometry.add_polygon(path, UnsignedLength::ZERO, true, Length::ZERO)
}

fn board_area(data: &BoardDrcData) -> Result<Region> {
    let mut body = generator();
    let mut cutouts = generator();
    let mut add_boundary = |layer, path: &Path| -> Result<()> {
        if layer == Layer::BOARD_OUTLINES {
            add_area(&mut body, path)?;
        }
        if matches!(layer, Layer::BOARD_CUTOUTS | Layer::BOARD_PLATED_CUTOUTS) {
            add_area(&mut cutouts, path)?;
        }
        Ok(())
    };
    for polygon in &data.polygons {
        add_boundary(polygon.layer, &polygon.path)?;
    }
    for d in data.devices.values() {
        for polygon in &d.polygons {
            add_boundary(
                d.transform().map(&polygon.layer),
                &d.transform().map(&polygon.path),
            )?;
        }
        for circle in &d.circles {
            add_boundary(
                d.transform().map(&circle.layer),
                &Path::circle(circle.diameter).translated(d.transform().map(&circle.center)),
            )?;
        }
    }
    Ok(body.take_region()?.difference(&cutouts.take_region()?)?)
}

/// Check a proposed text position even before applying a board mutation.
pub fn text_outside(
    project: &Project,
    board: &Board,
    text: &BoardStrokeTextData,
    device: Option<&BoardDevice>,
) -> Result<Option<bool>> {
    let data = BoardDrcData::new(
        project,
        BoardId(board.uuid()),
        &board.settings().drc_settings,
        false,
    )?;
    let area = board_area(&data)?;
    if area.is_empty() {
        return Ok(None);
    }
    let ink = text_region(&stroke(project, board, text, device)?, Length::ZERO)?;
    Ok(Some(!ink.difference(&area)?.is_empty()))
}

/// Scoped text keys whose physical ink crosses the board outline or a
/// cutout. No outline means unknown. Unlike placement, this audit applies
/// no additional clearance to the ink.
pub fn outside_texts(
    project: &Project,
    board: &Board,
    include_values: bool,
) -> Result<Option<BTreeSet<TextKey>>> {
    let data = BoardDrcData::new(
        project,
        BoardId(board.uuid()),
        &board.settings().drc_settings,
        false,
    )?;
    let area = board_area(&data)?;
    if area.is_empty() {
        return Ok(None);
    }
    let mut outside = BTreeSet::new();
    let mut visit = |component: Option<Uuid>, text: &DrcStrokeText| -> Result<()> {
        if (data.silkscreen_layers_top.contains(&text.layer)
            || data.silkscreen_layers_bot.contains(&text.layer)
            || (include_values && matches!(text.layer, Layer::TOP_VALUES | Layer::BOT_VALUES)))
            && !text_region(text, Length::ZERO)?
                .difference(&area)?
                .is_empty()
        {
            outside.insert((component, text.uuid));
        }
        Ok(())
    };
    for text in &data.stroke_texts {
        visit(None, text)?;
    }
    for device in data.devices.values() {
        for text in &device.stroke_texts {
            visit(Some(device.uuid), text)?;
        }
    }
    Ok(Some(outside))
}

/// The nanometre box around every contour of `region`.
fn region_box(region: &Region) -> Option<((i64, i64), (i64, i64))> {
    let mut corners = region.path_bounds().iter().flat_map(|(lo, hi)| [lo, hi]);
    let first = corners.next()?.rounded().ok()?;
    let mut lo = (first.x, first.y);
    let mut hi = lo;
    for corner in corners {
        let p = corner.rounded().ok()?;
        lo = (lo.0.min(p.x), lo.1.min(p.y));
        hi = (hi.0.max(p.x), hi.1.max(p.y));
    }
    Some((lo, hi))
}

impl LegendObstacles {
    /// Whether text ink reads as belonging to `owner`: no other device's
    /// courtyard is nearer to its center than the owner's. A name placed
    /// closer to a neighbour labels the wrong part. Without owner geometry
    /// any position passes.
    pub(crate) fn owned_by(&self, ink: &Region, owner: Uuid) -> bool {
        let Some((lo, hi)) = region_box(ink) else {
            return true;
        };
        let center = (
            (i128::from(lo.0) + i128::from(hi.0)) / 2,
            (i128::from(lo.1) + i128::from(hi.1)) / 2,
        );
        let distance = |region: &Region| {
            region_box(region).map(|(lo, hi)| {
                let gap =
                    |c: i128, lo: i64, hi: i64| (i128::from(lo) - c).max(0).max(c - i128::from(hi));
                let (dx, dy) = (gap(center.0, lo.0, hi.0), gap(center.1, lo.1, hi.1));
                dx * dx + dy * dy
            })
        };
        let Some(own) = self
            .courtyards
            .iter()
            .filter(|(uuid, _)| *uuid == owner)
            .filter_map(|(_, region)| distance(region))
            .min()
        else {
            return true;
        };
        self.courtyards
            .iter()
            .filter(|(uuid, _)| *uuid != owner)
            .filter_map(|(_, region)| distance(region))
            .all(|other| own <= other)
    }

    /// Full immutable side for checking several texts in a final layout.
    /// Each check skips only the matching scoped text. Rebuild after edits.
    pub fn for_side(project: &Project, board: &Board, top: bool) -> Result<Self> {
        Self::build(project, board, top, None)
    }

    pub fn new(
        project: &Project,
        board: &Board,
        text: &BoardStrokeTextData,
        device: Option<&BoardDevice>,
    ) -> Result<Self> {
        let top = board
            .settings()
            .silkscreen_layers_top
            .contains(&text.layer());
        Self::build(
            project,
            board,
            top,
            Some((device.map(|d| d.component().0), text.uuid())),
        )
    }

    fn build(
        project: &Project,
        board: &Board,
        top: bool,
        exclude: Option<TextKey>,
    ) -> Result<Self> {
        let data = BoardDrcData::new(
            project,
            BoardId(board.uuid()),
            &board.settings().drc_settings,
            false,
        )?;
        let (mask_layer, courtyard_layer, outline_layer, layers) = if top {
            (
                Layer::TOP_STOP_MASK,
                Layer::TOP_COURTYARD,
                Layer::TOP_PACKAGE_OUTLINES,
                &data.silkscreen_layers_top,
            )
        } else {
            (
                Layer::BOT_STOP_MASK,
                Layer::BOT_COURTYARD,
                Layer::BOT_PACKAGE_OUTLINES,
                &data.silkscreen_layers_bot,
            )
        };
        let board_area = board_area(&data)?;
        let mut mask = generator();
        mask.add_stop_mask_openings(&data, mask_layer, Length::ZERO)?;
        let mask = mask.take_region()?;
        let mut courtyards = Vec::new();
        let mut outline_fallbacks = Vec::new();
        let mut estimated_courtyards = Vec::new();
        let mut unknown_devices = Vec::new();
        let copper = if top {
            Layer::TOP_COPPER
        } else {
            Layer::BOT_COPPER
        };
        let mut other_texts = BTreeMap::new();
        for d in data.devices.values() {
            let area = |layer| -> Result<Region> {
                let mut geometry = generator();
                let transform = d.transform();
                for polygon in &d.polygons {
                    if transform.map(&polygon.layer) == layer {
                        geometry.add_device_outline(&transform.map(&polygon.path));
                    }
                }
                for circle in &d.circles {
                    if transform.map(&circle.layer) == layer {
                        geometry.add_device_outline(
                            &Path::circle(circle.diameter)
                                .translated(transform.map(&circle.center)),
                        );
                    }
                }
                geometry.take_region()
            };
            let mut region = area(courtyard_layer)?;
            if region.is_empty() {
                region = area(outline_layer)?;
                // Ignore opposite-side devices, whose geometry is on the other side.
                let same_side = d.mirror != top;
                if same_side {
                    if !region.is_empty() {
                        outline_fallbacks.push(d.uuid);
                    } else {
                        // Many imported footprints only draw pads and legend
                        // lines. Their bounding box approximates the body.
                        region = estimated_courtyard(d, copper, layers)?;
                        if region.is_empty() {
                            unknown_devices.push(d.uuid);
                        } else {
                            estimated_courtyards.push(d.uuid);
                        }
                    }
                }
            }
            if !region.is_empty() {
                courtyards.push((d.uuid, region));
            }
            for other in &d.stroke_texts {
                let key = (Some(d.uuid), other.uuid);
                if layers.contains(&other.layer) && exclude != Some(key) {
                    other_texts.insert(key, text_region(other, Length::ZERO)?);
                }
            }
        }
        for other in &data.stroke_texts {
            let key = (None, other.uuid);
            if layers.contains(&other.layer) && exclude != Some(key) {
                other_texts.insert(key, text_region(other, Length::ZERO)?);
            }
        }
        Ok(Self {
            board: board_area,
            mask,
            courtyards,
            other_texts,
            clearance: *data.settings.min_silkscreen_stopmask_clearance(),
            outline_fallbacks,
            estimated_courtyards,
            unknown_devices,
        })
    }

    pub fn check(
        &self,
        project: &Project,
        board: &Board,
        text: &BoardStrokeTextData,
        device: Option<&BoardDevice>,
    ) -> Result<LegendCheck> {
        self.check_with_ink(project, board, text, device)
            .map(|(check, _)| check)
    }

    fn check_with_ink(
        &self,
        project: &Project,
        board: &Board,
        text: &BoardStrokeTextData,
        device: Option<&BoardDevice>,
    ) -> Result<(LegendCheck, Region)> {
        let source = stroke(project, board, text, device)?;
        let target = (device.map(|d| d.component().0), text.uuid());
        self.check_stroke(&source, target)
    }

    /// Cheap, one-sided rejection during translation search. A shared
    /// interior point proves an overlap. No candidate can be accepted here.
    fn blocked_stroke(&self, source: &DrcStrokeText, target: TextKey) -> Result<bool> {
        let geometry = generator();
        if geometry.stroke_text_hits(source, Length::ZERO, |p| {
            self.courtyards.iter().any(|(_, r)| r.contains_strict(p))
                || self
                    .other_texts
                    .iter()
                    .any(|(&id, r)| id != target && r.contains_strict(p))
        })? {
            return Ok(true);
        }
        geometry.stroke_text_hits(source, self.clearance, |p| {
            !self.board.covers(p) || self.mask.contains_strict(p)
        })
    }

    fn check_stroke(
        &self,
        source: &DrcStrokeText,
        target: TextKey,
    ) -> Result<(LegendCheck, Region)> {
        let ink = text_region(source, Length::ZERO)?;
        let clearance = text_region(source, self.clearance)?;
        let mut courtyard_overlaps = Vec::new();
        for (uuid, region) in &self.courtyards {
            if !ink.intersection(region)?.is_empty() {
                courtyard_overlaps.push(*uuid);
            }
        }
        let mut text_overlap = false;
        for (&key, region) in &self.other_texts {
            if key != target && !ink.intersection(region)?.is_empty() {
                text_overlap = true;
                break;
            }
        }
        Ok((
            LegendCheck {
                outside_board: !clearance.difference(&self.board)?.is_empty(),
                mask_overlap: !clearance.intersection(&self.mask)?.is_empty(),
                courtyard_overlaps,
                text_overlap,
            },
            ink,
        ))
    }
}

fn stroke(
    project: &Project,
    board: &Board,
    text: &BoardStrokeTextData,
    device: Option<&BoardDevice>,
) -> Result<DrcStrokeText> {
    Ok(DrcStrokeText {
        uuid: text.uuid(),
        position: text.position(),
        rotation: text.rotation(),
        mirror: text.mirrored(),
        layer: text.layer(),
        stroke_width: text.stroke_width(),
        height: text.height(),
        paths: text.paths(project, board, device)?,
    })
}
pub mod compact;
pub mod initial;

#[cfg(test)]
mod tests {
    use super::*;
    use foilfern_core::types::Point;

    #[test]
    fn stroke_witness_never_replaces_the_full_check() {
        use foilfern_core::types::{Angle, PositiveLength};
        let origin = Point::ORIGIN;
        let mut obstacles = LegendObstacles {
            board: Region::default(),
            mask: Region::default(),
            courtyards: Vec::new(),
            other_texts: BTreeMap::new(),
            clearance: Length::new(100_000),
            outline_fallbacks: Vec::new(),
            estimated_courtyards: Vec::new(),
            unknown_devices: Vec::new(),
        };
        let region = |min, max| {
            let mut geometry = generator();
            add_area(&mut geometry, &Path::rect(min, max)).unwrap();
            geometry.take_region().unwrap()
        };
        obstacles.board = region(
            Point::from_nm(-5_000_000, -5_000_000),
            Point::from_nm(5_000_000, 5_000_000),
        );
        let stroke = DrcStrokeText {
            uuid: Uuid::new_random(),
            position: origin,
            rotation: Angle::DEG0,
            mirror: false,
            layer: Layer::TOP_LEGEND,
            stroke_width: UnsignedLength::new(Length::new(200_000)).unwrap(),
            height: PositiveLength::new(Length::new(1_000_000)).unwrap(),
            paths: vec![Path::line(
                origin,
                Point::from_nm(2_000_000, 0),
                Angle::DEG0,
            )],
        };
        let key = (None, stroke.uuid);
        let ink = text_region(&stroke, Length::ZERO).unwrap();
        obstacles.other_texts.insert(key, ink.clone());
        assert!(!obstacles.blocked_stroke(&stroke, key).unwrap());
        assert!(obstacles.check_stroke(&stroke, key).unwrap().0.clear());
        obstacles
            .other_texts
            .insert((None, Uuid::new_random()), ink);
        assert!(obstacles.blocked_stroke(&stroke, key).unwrap());
        assert!(obstacles.check_stroke(&stroke, key).unwrap().0.text_overlap);
        obstacles.other_texts.clear();
        // A collision between two sampled ends must still be found.
        obstacles.mask = region(
            Point::from_nm(900_000, -150_000),
            Point::from_nm(1_100_000, 150_000),
        );
        assert!(!obstacles.blocked_stroke(&stroke, key).unwrap());
        assert!(obstacles.check_stroke(&stroke, key).unwrap().0.mask_overlap);
        for rotation in [Angle::DEG0, Angle::DEG90, Angle::DEG180] {
            for mirror in [true, false] {
                for x in -12..=12 {
                    let t = DrcStrokeText {
                        rotation,
                        mirror,
                        position: Point::from_nm(x * 500_000, 0),
                        ..stroke.clone()
                    };
                    let blocked = obstacles.blocked_stroke(&t, key).unwrap();
                    let exact = obstacles.check_stroke(&t, key).unwrap().0;
                    assert!(!blocked || !exact.clear());
                }
            }
        }
    }

    #[test]
    fn initial_legend_uses_four_vertex_courtyards_but_requires_closed_board_areas() {
        let mut path = Path::rect(Point::ORIGIN, Point::from_mm(2.8, 1.3).unwrap());
        let mut geometry = generator();
        geometry.add_device_outline(&path);
        let closed = geometry.take_region().unwrap();
        assert!(!closed.is_empty());
        assert!(path.open());
        geometry.add_device_outline(&path);
        assert_eq!(geometry.take_region().unwrap(), closed);
        add_area(&mut geometry, &path).unwrap();
        assert!(geometry.take_region().unwrap().is_empty());
    }
}
