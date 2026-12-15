//! Local copper bridges imported from explicitly declared net-tie groups.
//! LibrePCB has no group field. Keep membership beside the board, keyed by
//! instance and footprint UUID. The footprint copper and the two or more
//! distinct circuit nets remain ordinary editable LibrePCB objects.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Board, BoardPhysicalGeometry};
use crate::fileio::FileSystem;
use crate::project::{ComponentInstanceId, Project, Result};
use crate::types::{Layer, Point, PositiveLength, Uuid};
use crate::utils::clipper_helpers::{ClipperPaths, intersect, paths_to_clipper};
use crate::utils::transform::Transform;
use clipper::PolyFillType::NonZero;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetTieGroup {
    pub component: ComponentInstanceId,
    pub footprint: Uuid,
    /// Physical pad IDs, not pin numbers shared between instances.
    pub pads: BTreeSet<Uuid>,
    /// Only the original copper shapes ever qualify for local contact.
    pub polygons: BTreeSet<Uuid>,
}

/// Live, revalidated contact permissions for a single footprint polygon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bridge {
    pub component: ComponentInstanceId,
    /// Absent for direct overlap of two declared pads.
    pub polygon: Option<Uuid>,
    pub layer: Layer,
    pub pads: BTreeMap<Uuid, (Uuid, Point)>,
}

/// The complete lead must stay in the pad's half of the bridge. Squared
/// distance differences are affine, so it suffices to test the other end.
/// Equality on a bisector does not authorize connecting the other net.
pub fn on_pad_side(start: Point, end: Point, others: impl Iterator<Item = Point>) -> bool {
    let d = |p: Point| {
        let dx = i128::from(p.x.to_nm()) - i128::from(end.x.to_nm());
        let dy = i128::from(p.y.to_nm()) - i128::from(end.y.to_nm());
        dx.unsigned_abs()
            .pow(2)
            .saturating_add(dy.unsigned_abs().pow(2))
    };
    let distance = d(start);
    others.into_iter().all(|p| distance < d(p))
}

impl NetTieGroup {
    pub fn asset_path(board: &Board) -> String {
        format!("boards/{}/net-ties.json", board.directory_name())
    }

    pub fn read(project: &Project, board: &Board) -> Result<Vec<Self>> {
        let Some(bytes) = project
            .directory()
            .read_if_exists(&Self::asset_path(board))?
        else {
            return Ok(Vec::new());
        };
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// A missing/replaced component, pad or bridge never relaxes a check.
    /// Resolve after moves and flips, and restrict every permission to
    /// participating physical pins on the actual layer.
    pub fn bridges(&self, project: &Project, board: &Board) -> Result<Vec<Bridge>> {
        let Some(dev) = board.devices().get(&self.component) else {
            return Ok(vec![]);
        };
        if dev.lib_footprint() != self.footprint || self.pads.len() < 2 {
            return Ok(vec![]);
        }
        let footprint = dev.footprint(project.library())?;
        let views = dev.pads(project.library(), project.circuit())?;
        if !self
            .pads
            .iter()
            .all(|id| views.iter().any(|v| v.uuid() == *id))
        {
            return Ok(vec![]);
        }
        let layers = board.copper_layers();
        let tolerance = BoardPhysicalGeometry::arc_tolerance();
        let mut result = Vec::new();
        for layer in layers.iter().copied() {
            // Validate actual contact, including polygon strokes and
            // off-centre pads. A footprint edit can invalidate a bridge.
            let mut lands = vec![];
            for view in views.iter().filter(|v| v.is_on_layer(layer)) {
                let t = Transform::new(view.position(), view.rotation(), view.mirrored());
                let geometries = view.geometries(
                    &layers,
                    &board.settings().design_rules,
                    &board.anchor_trace_layers(view.trace_anchor()),
                );
                let mut area = vec![];
                for geometry in geometries.get(&layer).into_iter().flatten() {
                    let paths = geometry
                        .to_outlines()?
                        .iter()
                        .map(|p| t.map(p))
                        .collect::<Vec<_>>();
                    area.extend(paths_to_clipper(&paths, tolerance));
                }
                lands.push((view, area));
            }
            for (index, (a, aa)) in lands.iter().enumerate() {
                let Some(na) = a.net().filter(|_| self.pads.contains(&a.uuid())) else {
                    continue;
                };
                for (b, bb) in &lands[index + 1..] {
                    let Some(nb) = b
                        .net()
                        .filter(|n| *n != na && self.pads.contains(&b.uuid()))
                    else {
                        continue;
                    };
                    if touches(aa, bb)? {
                        result.push(Bridge {
                            component: self.component,
                            polygon: None,
                            layer,
                            pads: BTreeMap::from([
                                (a.uuid(), (na.0, a.position())),
                                (b.uuid(), (nb.0, b.position())),
                            ]),
                        });
                    }
                }
            }
            for polygon in footprint.polygons().iter().filter(|p| {
                self.polygons.contains(&p.uuid()) && dev.transform().map(&p.layer()) == layer
            }) {
                let path = dev.transform().map(polygon.path());
                let mut shapes = if let Ok(width) = PositiveLength::new(polygon.line_width().get())
                {
                    path.to_outline_strokes(width)
                } else {
                    Vec::new()
                };
                if polygon.is_filled() && path.is_closed() {
                    shapes.push(path);
                }
                let bridge = paths_to_clipper(&shapes, tolerance);
                let mut pads = BTreeMap::new();
                for (view, area) in &lands {
                    if !touches(area, &bridge)? {
                        continue;
                    }
                    let Some(net) = view.net().filter(|_| self.pads.contains(&view.uuid())) else {
                        pads.clear();
                        break;
                    };
                    pads.insert(view.uuid(), (net.0, view.position()));
                }
                if pads
                    .values()
                    .map(|(net, _)| net)
                    .collect::<BTreeSet<_>>()
                    .len()
                    >= 2
                {
                    result.push(Bridge {
                        component: self.component,
                        polygon: Some(polygon.uuid()),
                        layer,
                        pads,
                    });
                }
            }
        }
        Ok(result)
    }
}

fn touches(a: &ClipperPaths, b: &ClipperPaths) -> Result<bool> {
    if a.is_empty() || b.is_empty() {
        return Ok(false);
    }
    let mut intersection = a.clone();
    intersect(&mut intersection, b, NonZero, NonZero)?;
    Ok(!intersection.is_empty())
}
