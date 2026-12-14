//! Same-side footprint courtyard review for placement. Native LibrePCB DRC
//! compares bodies to courtyards. This supplemental check compares the
//! courtyard areas themselves and leaves native messages/approvals intact.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::Path;
use foilfern_core::project::board::drc::{GeometryGenerator, Result};
use foilfern_core::project::board::{Board, BoardPhysicalGeometry};
use foilfern_core::project::{ComponentInstanceId, Project};
use foilfern_core::types::{Layer, Point};
use foilfern_core::utils::rational_union::Region;

/// A stable identity for one pair on a physical side. A footprint can
/// reserve space on both sides, so the layer is part of the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CourtyardPair {
    pub layer: Layer,
    pub devices: [ComponentInstanceId; 2],
}

#[derive(Default, Debug)]
pub struct CourtyardReview {
    /// Area intersection, with the envelope rounded to nominal board nm.
    pub overlaps: BTreeMap<CourtyardPair, [Point; 2]>,
    /// Devices without an area on their mounting face.
    pub missing: BTreeSet<ComponentInstanceId>,
    /// A large stack of unplaced parts can otherwise give quadratic output.
    pub truncated: bool,
}

struct Courtyard {
    device: ComponentInstanceId,
    layer: Layer,
    region: Region,
}

impl CourtyardReview {
    /// Test actual courtyard artwork. Do not silently substitute body bounds.
    pub fn inspect(project: &Project, board: &Board) -> Result<Self> {
        let mut areas = Vec::new();
        let mut missing = BTreeSet::new();
        for (&id, dev) in board.devices() {
            let footprint = dev.footprint(project.library())?;
            let transform = dev.transform();
            for layer in [Layer::TOP_COURTYARD, Layer::BOT_COURTYARD] {
                let mut geometry = GeometryGenerator::new(BoardPhysicalGeometry::arc_tolerance());
                for polygon in footprint
                    .polygons()
                    .iter()
                    .filter(|p| transform.map(&p.layer()) == layer)
                {
                    geometry.add_device_outline(&transform.map(polygon.path()));
                }
                for circle in footprint
                    .circles()
                    .iter()
                    .filter(|c| transform.map(&c.layer()) == layer)
                {
                    geometry.add_device_outline(
                        &Path::circle(circle.diameter())
                            .translated(transform.map(&circle.center())),
                    );
                }
                let region = geometry.take_region()?;
                if !region.is_empty() {
                    areas.push(Courtyard {
                        device: id,
                        layer,
                        region,
                    });
                } else if layer == transform.map(&Layer::TOP_COURTYARD) {
                    missing.insert(id);
                }
            }
        }
        let mut result = Self {
            missing,
            ..Default::default()
        };
        result.find_overlaps(&areas)?;
        Ok(result)
    }

    fn find_overlaps(&mut self, areas: &[Courtyard]) -> Result<()> {
        const MAX_PAIRS: usize = 128;
        // A sweep over the minimum x coordinate prunes disjoint rows.
        // Narrow-phase intersection requires positive area, so touching
        // edges and tangencies never count as a conflict.
        let mut spans: Vec<_> = areas
            .iter()
            .filter_map(|a| {
                let bounds = a.region.path_bounds();
                let min = bounds.iter().map(|(p, _)| &p.x).min()?;
                let max = bounds.iter().map(|(_, p)| &p.x).max()?;
                Some((a, min, max))
            })
            .collect();
        spans.sort_by_key(|(a, min, _)| (a.layer, *min, a.device));
        for (i, &(a, _, max)) in spans.iter().enumerate() {
            for &(b, min, _) in &spans[i + 1..] {
                if a.layer != b.layer || min >= max {
                    break;
                }
                let shared = a.region.intersection(&b.region)?;
                if shared.is_empty() {
                    continue;
                }
                if self.overlaps.len() >= MAX_PAIRS {
                    self.truncated = true;
                    return Ok(());
                }
                let mut ids = [a.device, b.device];
                ids.sort();
                let mut limits = shared.path_bounds().iter();
                let Some((lo, hi)) = limits.next() else {
                    continue;
                };
                let (mut lo, mut hi) = (lo.rounded()?, hi.rounded()?);
                for (p, q) in limits {
                    let p = p.rounded()?;
                    let q = q.rounded()?;
                    lo.x = lo.x.min(p.x);
                    lo.y = lo.y.min(p.y);
                    hi.x = hi.x.max(q.x);
                    hi.y = hi.y.max(q.y);
                }
                self.overlaps.insert(
                    CourtyardPair {
                        layer: a.layer,
                        devices: ids,
                    },
                    [Point::from_nm(lo.x, lo.y), Point::from_nm(hi.x, hi.y)],
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foilfern_core::types::{Length, PositiveLength, Uuid};

    fn circle(x: i64, y: i64, layer: Layer) -> Courtyard {
        let mut geometry = GeometryGenerator::new(BoardPhysicalGeometry::arc_tolerance());
        let diameter = PositiveLength::new(Length::new(2_000_000)).unwrap();
        geometry.add_device_outline(&Path::circle(diameter).translated(Point::from_nm(x, y)));
        Courtyard {
            device: ComponentInstanceId(Uuid::new_random()),
            layer,
            region: geometry.take_region().unwrap(),
        }
    }

    #[test]
    fn circular_courtyards_need_a_positive_intersection_on_the_same_side() {
        let top = Layer::TOP_COURTYARD;
        for (x, y, layer, expected) in [
            (1_500_000, 1_500_000, top, 0), // boxes overlap, disks do not
            (2_000_000, 0, top, 0),         // tangent
            (0, 0, Layer::BOT_COURTYARD, 0),
            (1_900_000, 0, top, 1),
        ] {
            let areas = [circle(0, 0, top), circle(x, y, layer)];
            let mut r = CourtyardReview::default();
            r.find_overlaps(&areas).unwrap();
            assert_eq!(r.overlaps.len(), expected);
            assert!(!r.truncated);
        }
    }

    #[test]
    fn dense_overlaps_report_truncation_instead_of_an_unbounded_list() {
        let areas: Vec<_> = (0..17)
            .map(|_| circle(0, 0, Layer::TOP_COURTYARD))
            .collect();
        let mut r = CourtyardReview::default();
        r.find_overlaps(&areas).unwrap();
        assert!(r.truncated);
        assert_eq!(r.overlaps.len(), 128);
    }
}
