//! Finds the copper of other nets behind an opening in a reference pour.

use std::collections::BTreeSet;

use foilfern_core::project::board::{Board, ViaView};
use foilfern_core::project::{NetSignalId, Project};
use foilfern_core::types::{Layer, Point, Uuid};

use super::{ReturnGap, ReturnPathPreference};
use crate::error::Result;

/// A trace or via which keeps the reference pours away on `layers`.
#[derive(Debug, Clone)]
pub(crate) struct Cutter {
    pub(crate) object: Uuid,
    pub(crate) net: Option<NetSignalId>,
    layers: BTreeSet<Layer>,
    from: (f64, f64),
    to: (f64, f64),
    /// Distance from the center line where the pour can start.
    reach: f64,
}

/// All traces and vias of other nets on the layers of the reference pours.
#[derive(Debug, Default)]
pub(crate) struct Cutters(Vec<Cutter>);

impl Cutters {
    pub(crate) fn collect(target: &ReturnPathPreference, p: &Project, b: &Board) -> Result<Self> {
        // The pour retreats by its clearance. Its minimum width removes
        // slivers which would remain between this and the next opening.
        let margin = b
            .planes()
            .values()
            .filter(|plane| {
                plane.net() == Some(target.reference_net)
                    && target.reference_layers.contains(&plane.layer())
            })
            .map(|plane| plane.min_clearance_to_copper().to_mm() + plane.min_width().to_mm())
            .fold(0., f64::max);
        let mut cutters = Vec::new();
        for segment in b.net_segments().values() {
            if segment.net() == Some(target.reference_net) {
                continue;
            }
            for trace in segment.traces().values() {
                if !target.reference_layers.contains(&trace.layer()) {
                    continue;
                }
                let at = |anchor| b.anchor_position(segment, anchor, p.library(), p.circuit());
                let (Some(from), Some(to)) = (at(trace.p1()), at(trace.p2())) else {
                    continue;
                };
                cutters.push(Cutter {
                    object: trace.uuid(),
                    net: segment.net(),
                    layers: [trace.layer()].into(),
                    from: from.to_mm(),
                    to: to.to_mm(),
                    reach: trace.width().to_mm() / 2. + margin,
                });
            }
            for via in segment.vias().values() {
                let layers: BTreeSet<_> = target
                    .reference_layers
                    .iter()
                    .copied()
                    .filter(|&layer| via.is_on_layer(layer))
                    .collect();
                if layers.is_empty() {
                    continue;
                }
                let size = ViaView::new(via, b, segment.net(), p.circuit())?.size();
                let at = via.position().to_mm();
                cutters.push(Cutter {
                    object: via.uuid(),
                    net: segment.net(),
                    layers,
                    from: at,
                    to: at,
                    reach: size.to_mm() / 2. + margin,
                });
            }
        }
        Ok(Self(cutters))
    }

    /// The copper which opens the pour somewhere along `gap`.
    pub(crate) fn behind<'a>(&'a self, gap: &'a ReturnGap) -> impl Iterator<Item = &'a Cutter> {
        let (from, to) = (gap.from.to_mm(), gap.to.to_mm());
        let steps = (gap.length_mm() / 0.1).ceil().max(1.) as usize;
        self.0.iter().filter(move |cutter| {
            cutter.net != Some(gap.net_id)
                && gap
                    .reference
                    .is_some_and(|layer| cutter.layers.contains(&layer))
                && (0..=steps).any(|i| {
                    let t = i as f64 / steps as f64;
                    let at = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                    distance_mm(at, cutter.from, cutter.to) <= cutter.reach + gap.half_width_mm
                })
        })
    }
}

/// Distance from a point to a line segment.
fn distance_mm(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0. {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0., 1.)
    } else {
        0.
    };
    libm::hypot(p.0 - a.0 - t * dx, p.1 - a.1 - t * dy)
}

/// The middle of the longest of some gaps.
pub(crate) fn longest_center<'a>(gaps: impl IntoIterator<Item = &'a ReturnGap>) -> Option<Point> {
    gaps.into_iter()
        .max_by(|a, b| a.length_mm().total_cmp(&b.length_mm()))
        .map(|gap| {
            Point::from_nm(
                (gap.from.x.to_nm() + gap.to.x.to_nm()) / 2,
                (gap.from.y.to_nm() + gap.to.y.to_nm()) / 2,
            )
        })
}
