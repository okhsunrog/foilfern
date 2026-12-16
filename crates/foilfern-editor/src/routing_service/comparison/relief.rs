//! Protect thermal reliefs supplied by opposing surface pours. Probe
//! ordinary rectangular SMD lands in the actual fill on both snapshots.
//! A pad with explicit leads, a custom shape or ambiguous zone membership
//! needs the source CAD's spoke check. This is a conservative trial
//! selection heuristic, not a replacement for that check.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::{PadShape, TraceAnchor};
use foilfern_core::project::{
    BoardId, ComponentInstanceId, NetSignalId, PlaneId, Project,
    board::{Board, BoardPhysicalGeometry, PlaneConnectStyle, RoutingPreferences},
};
use foilfern_core::types::{Layer, Point, Uuid};
use foilfern_core::utils::clipper_helpers::{self as ch, ClipperPaths};
use serde::Serialize;

use super::{ProjectEditor, RoutingError, Search};
use crate::commands::{EditRoutingGeometry, resolve_board};
use crate::routing_service::{rebuild_connectivity, region};
use crate::routing_validation::{RoutingSnapshot, RoutingValidation, capture_routing_state};

mod slide;

#[derive(Debug, Clone, Serialize)]
pub struct Review {
    pub minimum_spokes: u32,
    /// Lands meeting the minimum on the source fill.
    pub supported_on_input: usize,
    /// Previously supported, now short of spokes before local repairs.
    pub initially_at_risk: usize,
    pub unresolved: usize,
    pub moved_runs: usize,
    pub trials: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<Example>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Example {
    pub pad: String,
    pub layer: String,
    pub input_spokes: u32,
    pub trial_spokes: u32,
    pub final_spokes: u32,
}

pub(super) struct Plan {
    minimum: u32,
    sites: Vec<Site>,
}

struct Site {
    plane: PlaneId,
    layer: Layer,
    net: NetSignalId,
    component: ComponentInstanceId,
    pad: Uuid,
    name: String,
    position: Point,
    half: [i64; 2],
    gap: i64,
    plane_width: i64,
    clearance: i64,
    input: u8,
}

fn filled(board: &Board, id: PlaneId) -> ClipperPaths {
    ch::paths_to_clipper(
        board.derived().fragments_of(id),
        BoardPhysicalGeometry::arc_tolerance(),
    )
}

fn inside(copper: &ClipperPaths, p: Point) -> bool {
    let q = [ch::point_to_clipper(p)];
    copper.iter().any(|path| ch::any_points_inside(&q, path))
}

impl Site {
    /// Each spoke must cross the inner, middle and outer quarters of the
    /// clearance gap. Keep the four directions separate for obstruction
    /// selection. The coordinate frame is the same on the bottom face.
    fn directions(&self, copper: &ClipperPaths) -> u8 {
        let [x, y] = [self.position.x.to_nm(), self.position.y.to_nm()];
        let mut mask = 0;
        for (i, [u, v]) in [[1, 0], [-1, 0], [0, 1], [0, -1]].into_iter().enumerate() {
            let half = self.half[i / 2];
            if (1..=3).all(|n| {
                let r = half + self.gap * n / 4;
                inside(copper, Point::from_nm(x + u * r, y + v * r))
            }) {
                mask |= 1 << i;
            }
        }
        mask
    }
    fn wired(&self, board: &Board) -> bool {
        board
            .footprint_pad_segment(self.component, self.pad)
            .and_then(|id| board.net_segment(id))
            .is_some_and(|s| {
                s.traces_at(TraceAnchor::FootprintPad {
                    device: self.component.0,
                    pad: self.pad,
                })
                .next()
                .is_some()
            })
    }
}

impl Plan {
    pub(super) fn capture(project: &Project, board: &Board) -> Result<Option<Self>, RoutingError> {
        let prefs = RoutingPreferences::read(project, board).map_err(crate::Error::from)?;
        let Some(minimum @ 2..=4) = prefs.min_resolved_spokes else {
            return Ok(None);
        };
        let outlines = board
            .planes()
            .iter()
            .map(|(&id, plane)| {
                (
                    id,
                    plane,
                    ch::path_to_clipper(plane.outline(), BoardPhysicalGeometry::arc_tolerance()),
                )
            })
            .collect::<Vec<_>>();
        let mut sites = vec![];
        let mut pours = BTreeMap::new();
        for device in board.devices().values() {
            let Some(component) = project.circuit().component_instance(device.component()) else {
                continue;
            };
            for pad in device
                .pads(project.library(), project.circuit())
                .map_err(crate::Error::from)?
            {
                let Some(net) = pad.net() else {
                    continue;
                };
                let land = pad.properties();
                if land.is_tht()
                    || land.shape() != PadShape::RoundedRect
                    || (land.width() == land.height() && land.radius().to_ppm() == 500_000)
                {
                    continue;
                }
                let mut half = [land.width().to_nm() / 2, land.height().to_nm() / 2];
                match pad.rotation().to_micro_deg().rem_euclid(180_000_000) {
                    0 => {}
                    90_000_000 => half.reverse(),
                    _ => continue,
                }
                let center = [ch::point_to_clipper(pad.position())];
                for (id, plane, outline) in &outlines {
                    if plane.net() != Some(net)
                        || plane.connect_style() != PlaneConnectStyle::ThermalRelief
                        || !pad.is_on_layer(plane.layer())
                        || !ch::any_points_inside(&center, outline)
                        || outlines.iter().any(|(other, q, path)| {
                            other != id
                                && q.layer() == plane.layer()
                                && q.priority() >= plane.priority()
                                && ch::any_points_inside(&center, path)
                        })
                    {
                        continue;
                    }
                    let mut site = Site {
                        plane: *id,
                        layer: plane.layer(),
                        net,
                        component: device.component(),
                        pad: pad.uuid(),
                        name: format!("{}.{}", component.name(), pad.name_or_uuid()),
                        position: pad.position(),
                        half,
                        gap: plane.thermal_gap().to_nm(),
                        plane_width: plane.min_width().to_nm(),
                        clearance: plane.min_clearance_to_copper().to_nm(),
                        input: 0,
                    };
                    if site.wired(board) {
                        continue;
                    }
                    site.input =
                        site.directions(pours.entry(*id).or_insert_with(|| filled(board, *id)));
                    if site.input.count_ones() >= minimum {
                        sites.push(site);
                    }
                }
            }
        }
        sites.sort_by_key(|s| (s.position, s.layer, s.name.clone()));
        Ok((!sites.is_empty()).then_some(Self { minimum, sites }))
    }

    pub(super) fn feeds_opposite_face(&self, layer: Layer, net: NetSignalId) -> bool {
        self.sites.iter().any(|s| s.layer != layer && s.net != net)
    }

    fn measure(&self, board: &Board) -> Vec<u8> {
        let mut pours = BTreeMap::new();
        self.sites
            .iter()
            .map(|s| {
                if s.wired(board) {
                    return s.input;
                }
                s.directions(
                    pours
                        .entry(s.plane)
                        .or_insert_with(|| filled(board, s.plane)),
                )
            })
            .collect()
    }
    fn risks(&self, masks: &[u8]) -> BTreeSet<usize> {
        masks
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                // No contact at all belongs to the connectivity check.
                (m.count_ones() > 0 && m.count_ones() < self.minimum).then_some(i)
            })
            .collect()
    }
    pub(super) fn review(
        &self,
        search: &Search,
        protected: &BTreeSet<NetSignalId>,
        editor: &mut ProjectEditor,
        board: BoardId,
        after: &mut RoutingSnapshot,
    ) -> Result<Review, RoutingError> {
        let original = self.measure(resolve_board(editor.project(), Some(board))?);
        let initial = self.risks(&original);
        let mut remaining = initial.clone();
        let mut masks = original.clone();
        let mut trials = 0;
        let mut moved_runs = 0;
        if after.checks.complete && after.checks.unrouted == 0 {
            for &i in &initial {
                if !remaining.contains(&i) {
                    continue;
                }
                if !search.has_time() || trials >= 4 {
                    break;
                }
                let p = editor.project();
                let b = resolve_board(p, Some(board))?;
                let before = region::copper(p, b)?;
                for slide in self.sites[i].alternatives(search, protected, b, &before, masks[i]) {
                    if !search.has_time() || trials >= 4 {
                        break;
                    }
                    let changed = slide.traces.into_iter().collect();
                    if region::check_rip_up_permissions(editor.project(), board, &changed).is_err()
                    {
                        continue;
                    }
                    trials += 1;
                    editor.execute(EditRoutingGeometry {
                        board,
                        vias: Vec::new(),
                        moves: slide.moves.to_vec(),
                        replacements: Vec::new(),
                    })?;
                    let updated = capture_routing_state(editor, board)?;
                    let p = editor.project();
                    let b = resolve_board(p, Some(board))?;
                    region::ensure_preserved_copper(&before, &region::copper(p, b)?, &changed)?;
                    let validation = RoutingValidation::compare_candidate(after, &updated);
                    if validation.acceptable
                        && validation.new_warning_count == 0
                        && updated.checks.unrouted == 0
                    {
                        let next = self.measure(b);
                        let risks = self.risks(&next);
                        if next[i].count_ones() >= self.minimum && risks.is_subset(&remaining) {
                            *after = updated;
                            remaining = risks;
                            masks = next;
                            moved_runs += 1;
                            break;
                        }
                    }
                    editor.undo()?;
                    rebuild_connectivity(editor, board)?;
                }
            }
        }
        let examples = initial
            .iter()
            .take(6)
            .map(|&i| {
                let site = &self.sites[i];
                Example {
                    pad: site.name.clone(),
                    layer: site.layer.id().to_owned(),
                    input_spokes: site.input.count_ones(),
                    trial_spokes: original[i].count_ones(),
                    final_spokes: masks[i].count_ones(),
                }
            })
            .collect();
        Ok(Review {
            minimum_spokes: self.minimum,
            supported_on_input: self.sites.len(),
            initially_at_risk: initial.len(),
            unresolved: remaining.len(),
            trials,
            moved_runs,
            examples,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use foilfern_core::geometry::Path;
    use foilfern_core::types::Length;

    pub(super) fn site() -> Site {
        Site {
            plane: PlaneId(Uuid::new_random()),
            layer: Layer::TOP_COPPER,
            net: NetSignalId(Uuid::new_random()),
            component: ComponentInstanceId(Uuid::new_random()),
            pad: Uuid::new_random(),
            name: "pin".into(),
            position: Point::ORIGIN,
            half: [300_000, 300_000],
            gap: 300_000,
            plane_width: 200_000,
            clearance: 250_000,
            input: 15,
        }
    }

    #[test]
    fn count_only_spokes_crossing_the_thermal_gap() {
        let p = Point::from_nm;
        let s = site();
        let strip = |x: i64, y: i64| {
            let path = Path::obround_line(
                Point::ORIGIN,
                p(x, y),
                foilfern_core::types::PositiveLength::new(Length::new(100_000)).unwrap(),
            );
            ch::path_to_clipper(&path, BoardPhysicalGeometry::arc_tolerance())
        };
        let mut fill = vec![strip(700_000, 0), strip(0, -700_000), strip(-420_000, 0)];
        assert_eq!(s.directions(&fill), 0b1001);
        fill.push(strip(0, 800_000));
        assert_eq!(s.directions(&fill), 0b1101);
        let plan = Plan {
            minimum: 2,
            sites: vec![s],
        };
        assert!(!plan.feeds_opposite_face(Layer::TOP_COPPER, NetSignalId(Uuid::new_random())));
        assert!(!plan.feeds_opposite_face(Layer::BOT_COPPER, plan.sites[0].net));
        assert!(plan.feeds_opposite_face(Layer::BOT_COPPER, NetSignalId(Uuid::new_random())));
        assert!(plan.risks(&[0b1001]).is_empty());
        assert_eq!(plan.risks(&[0b1000]), BTreeSet::from([0]));
    }

    #[test]
    fn parallel_shoulders_shift_on_either_axis_without_moving_the_endpoints() {
        for swap in [true, false] {
            for sign in [1, -1] {
                let p = |x: i64, y: i64| {
                    if swap {
                        Point::from_nm(y, x * sign)
                    } else {
                        Point::from_nm(x * sign, y)
                    }
                };
                let mut s = site();
                let mut before = [
                    p(2_000_000, 1_000_000),
                    p(500_000, -500_000),
                    p(500_000, -2_000_000),
                    p(-1_500_000, -4_000_000),
                ];
                // Project the pad center onto the straight segment.
                s.position = p(0, -1_000_000);
                let mut after = before;
                let [a, b] = s.shift(before, 150_000, 0).unwrap();
                after[1] = a;
                after[2] = b;
                let length = |pts: [Point; 4]| {
                    pts.windows(2)
                        .map(|p| (p[1] - p[0]).length().to_nm())
                        .sum::<i64>()
                };
                assert!(length(after).abs_diff(length(before)) <= 1);
                assert_eq!(
                    (a - s.position)
                        .x
                        .to_nm()
                        .abs()
                        .max((a - s.position).y.to_nm().abs()),
                    1_135_000
                );
                before.reverse();
                assert_eq!(s.shift(before, 150_000, 0), Some([b, a]));
                assert_eq!(s.shift(before, 150_000, 15), None);
                s.input = 0;
                assert_eq!(s.shift(before, 150_000, 0), None);
                s.input = 15;
                before[0] = p(1_000_000, -2_500_000);
                assert_eq!(s.shift(before, 150_000, 0), None);
                before.reverse();
                before[0] = p(700_000, -300_000);
                assert_eq!(s.shift(before, 150_000, 0), None);
            }
        }
    }
}
