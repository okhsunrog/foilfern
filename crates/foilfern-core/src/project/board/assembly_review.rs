//! Read-only assembly artwork review. No upstream check covers all of these
//! contacts. Use the same placed primitives and mask openings as the board
//! plotter, before negative mask polarity removes parts of the legend.
//! Integer envelopes select candidate pairs. Intersections use exact regions
//! after arc flattening. Only display measurements round to the board grid.

use std::collections::{BTreeMap, BTreeSet};

use rstar::{
    RTree,
    primitives::{GeomWithData, Rectangle},
};

use super::drc::{BoardDrcData, DrcHole, DrcPad, DrcVia, GeometryGenerator, Result};
use crate::export::BoardSide;
use crate::geometry::NonEmptyPath;
use crate::types::{Layer, Length, Point, PositiveLength, Uuid};
use crate::utils::{
    rational_union::{Point as ExactPoint, Region},
    transform::Transform,
};

/// A drill contact is a positive-area intersection with a surface object.
/// A via's own mask opening is counted separately from other artwork.
#[derive(Debug, Default)]
pub struct AssemblyReview {
    pub vias: usize,
    pub buried_vias: usize,
    pub invalid_spans: Vec<Uuid>,
    pub open_vias: usize,
    pub land_vias: usize,
    pub mask_vias: usize,
    pub mask_center_vias: usize,
    pub paste_vias: usize,
    pub legend_objects: usize,
    pub clipped_objects: usize,
    pub drill_contacts: Vec<DrillContact>,
    pub legend_clips: Vec<LegendClip>,
    pub truncated: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum ArtworkKind {
    Pad,
    Via,
    Hole,
    Polygon,
    Circle,
    StrokeText,
}

/// The parent distinguishes identical library UUIDs in different instances.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Artwork {
    pub kind: ArtworkKind,
    pub id: Uuid,
    pub device: Option<Uuid>,
    pub segment: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct Overlap {
    pub bounds: [Point; 2],
    pub area_mm2: f64,
}

#[derive(Debug)]
pub struct DrillContact {
    pub segment: Uuid,
    pub via: Uuid,
    pub side: BoardSide,
    pub source: Artwork,
    pub nominal_land: bool,
    pub mask: bool,
    pub mask_center: bool,
    pub paste: bool,
}

#[derive(Debug)]
pub struct LegendClip {
    pub side: BoardSide,
    pub layer: Layer,
    pub legend: Artwork,
    pub mask: Artwork,
    pub overlap: Overlap,
}

struct Feature {
    source: Artwork,
    layer: Layer,
    area: Region,
}

#[derive(Default)]
struct Surface {
    openings: Vec<Feature>,
    legend: Vec<Feature>,
}

struct Face<'a> {
    side: BoardSide,
    copper: Layer,
    mask: Layer,
    paste: Layer,
    printing: &'a [Layer],
}

type Index = RTree<GeomWithData<Rectangle<[i128; 2]>, usize>>;

/// Limit stored details on pathological boards with stacked footprints.
/// Incomplete results are reported explicitly and never used as a gate.
const MAX_CONTACTS: usize = 4096;

impl AssemblyReview {
    pub fn arc_tolerance() -> PositiveLength {
        PositiveLength::new(Length::new(500)).expect("positive tolerance")
    }

    /// The review uses surface geometry only. No plane rebuild or editing is
    /// required. It checks intended apertures irrespective of file job flags.
    pub fn inspect(data: &BoardDrcData) -> Result<Self> {
        let faces = [
            Face {
                side: BoardSide::Top,
                copper: Layer::TOP_COPPER,
                mask: Layer::TOP_STOP_MASK,
                paste: Layer::TOP_SOLDER_PASTE,
                printing: &data.silkscreen_layers_top,
            },
            Face {
                side: BoardSide::Bottom,
                copper: Layer::BOT_COPPER,
                mask: Layer::BOT_STOP_MASK,
                paste: Layer::BOT_SOLDER_PASTE,
                printing: &data.silkscreen_layers_bot,
            },
        ];
        let mut report = Self::default();
        for segment in data.segments.values() {
            for via in segment.vias.values() {
                report.vias += 1;
                if via.drill_layer_span.is_none() {
                    report.invalid_spans.push(via.uuid);
                }
                if via.is_buried {
                    report.buried_vias += 1;
                }
                if via.stop_mask_diameter_top.is_some() || via.stop_mask_diameter_bot.is_some() {
                    report.open_vias += 1;
                }
            }
        }
        for face in &faces {
            let surface = Surface::collect(data, face)?;
            let index = surface.index()?;
            report.legend_objects += surface.legend.len();
            report.inspect_legend(&surface, &index, face)?;
            if report.truncated {
                break;
            }
            for segment in data.segments.values() {
                for via in segment.vias.values() {
                    if !reaches(via, face.side) {
                        continue;
                    }
                    report.inspect_drill(&surface, &index, face, segment.uuid, via)?;
                    if report.truncated {
                        break;
                    }
                }
                if report.truncated {
                    break;
                }
            }
            if report.truncated {
                break;
            }
        }
        let count = |select: fn(&DrillContact) -> bool| {
            report
                .drill_contacts
                .iter()
                .filter(|item| select(item))
                .map(|item| (item.segment, item.via))
                .collect::<BTreeSet<_>>()
                .len()
        };
        report.land_vias = count(|c| c.nominal_land);
        report.mask_vias = count(|c| c.mask);
        report.mask_center_vias = count(|c| c.mask_center);
        report.paste_vias = count(|c| c.paste);
        Ok(report)
    }

    fn inspect_drill(
        &mut self,
        surface: &Surface,
        index: &Index,
        face: &Face<'_>,
        segment: Uuid,
        via: &DrcVia,
    ) -> Result<()> {
        let mut generator = GeometryGenerator::new(Self::arc_tolerance());
        generator.add_hole(
            via.drill_diameter,
            &NonEmptyPath::from_point(via.position),
            &Transform::default(),
            Length::ZERO,
        )?;
        let hole = generator.take_region()?;
        let center = ExactPoint::from_nm(via.position.x.to_nm(), via.position.y.to_nm());
        let mut contacts = BTreeMap::new();
        for object in surface.nearby(&hole, index)? {
            if object.source.kind == ArtworkKind::Via
                && object.source.segment == Some(segment)
                && object.source.id == via.uuid
            {
                continue;
            }
            if hole.intersection(&object.area)?.is_empty() {
                continue;
            }
            let hit = contacts.entry(object.source).or_insert(DrillContact {
                segment,
                via: via.uuid,
                side: face.side,
                source: object.source,
                nominal_land: false,
                mask: false,
                mask_center: false,
                paste: false,
            });
            hit.nominal_land |= object.layer == face.copper;
            hit.paste |= object.layer == face.paste;
            if object.layer == face.mask {
                hit.mask = true;
                hit.mask_center |= object.area.covers(&center);
            }
            if self.drill_contacts.len() + contacts.len() > MAX_CONTACTS {
                self.truncated = true;
                break;
            }
        }
        self.drill_contacts.extend(
            contacts
                .into_values()
                .take(MAX_CONTACTS - self.drill_contacts.len()),
        );
        Ok(())
    }

    fn inspect_legend(&mut self, surface: &Surface, index: &Index, face: &Face<'_>) -> Result<()> {
        for ink in &surface.legend {
            let mut clipped = false;
            for aperture in surface
                .nearby(&ink.area, index)?
                .filter(|v| v.layer == face.mask)
            {
                let shared = ink.area.intersection(&aperture.area)?;
                let Some(bounds) = shared.envelope()? else {
                    continue;
                };
                if self.legend_clips.len() >= MAX_CONTACTS {
                    self.truncated = true;
                    return Ok(());
                }
                if !clipped {
                    self.clipped_objects += 1;
                    clipped = true;
                }
                let area = shared
                    .rounded_paths()?
                    .iter()
                    .map(|path| clipper::area(path))
                    .sum::<f64>()
                    .abs();
                // Intersection is inside the integer range of both source geometries.
                let bounds = [bounds.lower(), bounds.upper()]
                    .map(|[x, y]| Point::from_nm(x as i64, y as i64));
                self.legend_clips.push(LegendClip {
                    side: face.side,
                    layer: ink.layer,
                    legend: ink.source,
                    mask: aperture.source,
                    overlap: Overlap {
                        bounds,
                        area_mm2: area / 1e12,
                    },
                });
            }
        }
        Ok(())
    }
}

fn reaches(via: &DrcVia, side: BoardSide) -> bool {
    via.drill_layer_span.is_some_and(|(start, end)| match side {
        BoardSide::Top => start.is_top(),
        BoardSide::Bottom => end.is_bottom(),
    })
}

impl Surface {
    fn index(&self) -> Result<Index> {
        let mut entries = Vec::new();
        for (i, obj) in self.openings.iter().enumerate() {
            if let Some(bounds) = obj.area.envelope()? {
                entries.push(GeomWithData::new(Rectangle::from_aabb(bounds), i));
            }
        }
        Ok(RTree::bulk_load(entries))
    }

    fn nearby(&self, area: &Region, index: &Index) -> Result<impl Iterator<Item = &Feature>> {
        let mut matches = Vec::new();
        if let Some(bounds) = area.envelope()? {
            matches.extend(
                index
                    .locate_in_envelope_intersecting(bounds)
                    .map(|item| item.data),
            );
            matches.sort_unstable();
        }
        Ok(matches.into_iter().map(|i| &self.openings[i]))
    }

    fn collect(data: &BoardDrcData, face: &Face<'_>) -> Result<Self> {
        let mut surface = Self::default();
        for dev in data.devices.values() {
            let transform = dev.transform();
            for pad in dev.pads.values() {
                surface.pad(face, Some(dev.uuid), None, pad)?;
            }
            surface.artwork(
                face,
                Some(dev.uuid),
                &transform,
                &dev.polygons,
                &dev.circles,
                &dev.stroke_texts,
            )?;
            surface.holes(face, Some(dev.uuid), &transform, &dev.holes)?;
        }
        surface.artwork(
            face,
            None,
            &Transform::default(),
            &data.polygons,
            &[],
            &data.stroke_texts,
        )?;
        surface.holes(face, None, &Transform::default(), &data.holes)?;
        for segment in data.segments.values() {
            for pad in segment.pads.values() {
                surface.pad(face, None, Some(segment.uuid), pad)?;
            }
            for via in segment.vias.values() {
                let diameter = match face.side {
                    BoardSide::Top => via.stop_mask_diameter_top,
                    BoardSide::Bottom => via.stop_mask_diameter_bot,
                };
                if let Some(diameter) = diameter {
                    let source = Artwork {
                        kind: ArtworkKind::Via,
                        id: via.uuid,
                        device: None,
                        segment: Some(segment.uuid),
                    };
                    surface.add(face, source, face.mask, |g| {
                        g.add_hole(
                            diameter,
                            &NonEmptyPath::from_point(via.position),
                            &Transform::default(),
                            Length::ZERO,
                        )
                    })?;
                }
            }
        }
        Ok(surface)
    }

    fn pad(
        &mut self,
        face: &Face<'_>,
        device: Option<Uuid>,
        segment: Option<Uuid>,
        pad: &DrcPad,
    ) -> Result<()> {
        let source = Artwork {
            kind: ArtworkKind::Pad,
            id: pad.uuid,
            device,
            segment,
        };
        for layer in [face.copper, face.mask, face.paste] {
            if pad
                .geometries
                .get(&layer)
                .is_some_and(|shapes| !shapes.is_empty())
            {
                self.add(face, source, layer, |g| g.add_pad(pad, layer, Length::ZERO))?;
            }
        }
        Ok(())
    }

    fn holes(
        &mut self,
        face: &Face<'_>,
        device: Option<Uuid>,
        transform: &Transform,
        holes: &[DrcHole],
    ) -> Result<()> {
        for hole in holes {
            if let Some(offset) = hole.stop_mask_offset {
                let source = Artwork {
                    kind: ArtworkKind::Hole,
                    id: hole.uuid,
                    device,
                    segment: None,
                };
                self.add(face, source, face.mask, |g| {
                    g.add_hole(
                        PositiveLength::new(hole.diameter + offset * 2)?,
                        &hole.path,
                        transform,
                        Length::ZERO,
                    )
                })?;
            }
        }
        Ok(())
    }

    fn artwork(
        &mut self,
        face: &Face<'_>,
        device: Option<Uuid>,
        transform: &Transform,
        polygons: &[super::drc::DrcPolygon],
        circles: &[super::drc::DrcCircle],
        texts: &[super::drc::DrcStrokeText],
    ) -> Result<()> {
        let source = |kind, id| Artwork {
            kind,
            id,
            device,
            segment: None,
        };
        for polygon in polygons {
            self.add(
                face,
                source(ArtworkKind::Polygon, polygon.uuid),
                transform.map(&polygon.layer),
                |g| {
                    g.add_polygon(
                        &transform.map(&polygon.path),
                        polygon.line_width,
                        polygon.filled,
                        Length::ZERO,
                    )
                },
            )?;
        }
        for circle in circles {
            self.add(
                face,
                source(ArtworkKind::Circle, circle.uuid),
                transform.map(&circle.layer),
                |g| g.add_circle(circle, transform, Length::ZERO),
            )?;
        }
        // Instance texts already contain the absolute layer and transform.
        for text in texts {
            self.add(
                face,
                source(ArtworkKind::StrokeText, text.uuid),
                text.layer,
                |g| g.add_stroke_text(text, Length::ZERO),
            )?;
        }
        Ok(())
    }

    fn add(
        &mut self,
        face: &Face<'_>,
        source: Artwork,
        layer: Layer,
        draw: impl FnOnce(&mut GeometryGenerator) -> Result<()>,
    ) -> Result<()> {
        let open = layer == face.mask
            || layer == face.paste
            || (layer == face.copper && source.kind == ArtworkKind::Pad);
        let print = face.printing.contains(&layer);
        if !open && !print {
            return Ok(());
        }
        let mut generator = GeometryGenerator::new(AssemblyReview::arc_tolerance());
        draw(&mut generator)?;
        let area = generator.take_region()?;
        if !area.is_empty() {
            let feature = Feature {
                source,
                layer,
                area,
            };
            if open {
                self.openings.push(feature);
            } else {
                self.legend.push(feature);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
