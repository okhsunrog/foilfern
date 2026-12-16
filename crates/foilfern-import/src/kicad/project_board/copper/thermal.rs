//! Conservative retention of existing thermal via arrays during KiCad
//! rerouting. KiCad does not label their intent. This opt-in heuristic
//! works on transformed copper, never on a reference designator or name.

use std::collections::{BTreeMap, BTreeSet};

use clipper::PolyFillType::NonZero;
use foilfern_core::geometry::Path;
use foilfern_core::project::NetSignalId;
use foilfern_core::types::{Length, Point, PositiveLength};
use foilfern_core::utils::clipper_helpers::{ClipperPaths, path_to_clipper, subtract};

use super::Result;

#[derive(Default)]
pub(super) struct PadArrays {
    pads: BTreeMap<NetSignalId, Vec<Land>>,
}

struct Land {
    copper: ClipperPaths,
    min: Point,
    max: Point,
    centers: BTreeSet<Point>,
}

fn tolerance() -> Result<PositiveLength> {
    Ok(PositiveLength::new(Length::new(500))?)
}

impl PadArrays {
    pub(super) fn add_pad(&mut self, net: NetSignalId, paths: &[Path]) -> Result<()> {
        let tol = tolerance()?;
        let copper: Vec<_> = paths.iter().map(|p| path_to_clipper(p, tol)).collect();
        let mut points = copper.iter().flatten();
        let Some(p) = points.next() else {
            return Ok(());
        };
        let (mut left, mut right, mut bottom, mut top) = (p.x, p.x, p.y, p.y);
        for p in points {
            left = left.min(p.x);
            right = right.max(p.x);
            bottom = bottom.min(p.y);
            top = top.max(p.y);
        }
        self.pads.entry(net).or_default().push(Land {
            copper,
            min: Point::from_nm(left, bottom),
            max: Point::from_nm(right, top),
            centers: BTreeSet::new(),
        });
        Ok(())
    }

    pub(super) fn record(
        &mut self,
        net: NetSignalId,
        position: Point,
        size: PositiveLength,
    ) -> Result<()> {
        let Some(pads) = self.pads.get_mut(&net) else {
            return Ok(());
        };
        let tol = tolerance()?;
        for pad in pads {
            if position.x < pad.min.x
                || position.x > pad.max.x
                || position.y < pad.min.y
                || position.y > pad.max.y
            {
                continue;
            }
            // Round outward by the error of both flattened curves.
            let Some(diameter) = size.to_nm().checked_add(4 * tol.to_nm()) else {
                continue;
            };
            let outline =
                Path::circle(PositiveLength::new(Length::new(diameter))?).translated(position);
            let mut rest = vec![path_to_clipper(&outline, tol)];
            subtract(&mut rest, &pad.copper, NonZero, NonZero)?;
            if rest.is_empty() {
                pad.centers.insert(position);
            }
        }
        Ok(())
    }

    pub(super) fn retained(self) -> BTreeSet<(NetSignalId, Point)> {
        self.pads
            .into_iter()
            .flat_map(|(net, lands)| {
                lands
                    .into_iter()
                    .filter(|land| land.centers.len() >= 2)
                    .flat_map(move |land| land.centers.into_iter().map(move |p| (net, p)))
            })
            .collect()
    }
}
