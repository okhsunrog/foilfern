//! Nominal escape limits for square arrays of round SMD pads. This is a
//! Foilfern design aid, independent of the upstream DRC and the route search.
//! Compare exact distances on a regular lattice in integer nanometers. A
//! polygon approximation of these circles would obscure the equality case.

use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
};

use crate::{resolve, views};
use foilfern_core::{
    geometry::PadShape,
    project::{
        Project,
        board::{Board, BoardSettings, FootprintPadView},
    },
    types::{Length, Ratio},
};
use serde::Serialize;
use serde_json::{Value, json};

const MAX_SAMPLES: usize = 64;

// These are board coordinates, so pad rotations, flips and side changes
// are resolved before finding neighbors. Widen before taking differences.
type Key = (&'static str, i128, i128); // layer, y, x
type Sites = BTreeMap<Key, Option<usize>>;

fn nm(value: impl Into<Length>) -> i128 {
    i128::from(value.into().to_nm())
}
fn mm(value: i128) -> f64 {
    value as f64 / 1e6
}

fn sites(pads: &[FootprintPadView<'_>]) -> Sites {
    let mut sites = Sites::new();
    for (i, pad) in pads.iter().enumerate() {
        let p = pad.properties();
        if p.is_tht()
            || p.shape() != PadShape::RoundedRect
            || p.width() != p.height()
            || p.radius().to_ppm() != Ratio::ONE.to_ppm()
        {
            continue;
        }
        let pt = pad.position();
        let k = (pad.solder_layer().id(), nm(pt.y), nm(pt.x));
        // Coincident pads are ambiguous, including stacked footprint lands.
        sites
            .entry(k)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(i));
    }
    sites
}

fn ring(sites: &Sites, key: Key) -> Option<(i128, [usize; 8])> {
    let (layer, y, x) = key;
    let (&(other_layer, other_y, right), _) = sites.range((Excluded(key), Unbounded)).next()?;
    if other_layer != layer || other_y != y {
        return None;
    }
    let p = right - x;
    let at = |dx: i128, dy: i128| {
        sites
            .get(&(layer, y + dy * p, x + dx * p))
            .copied()
            .flatten()
    };
    Some((
        p,
        [
            at(1, 0)?,
            at(1, 1)?,
            at(0, 1)?,
            at(-1, 1)?,
            at(-1, 0)?,
            at(-1, -1)?,
            at(0, -1)?,
            at(1, -1)?,
        ],
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    width: i128,
    clearance: i128,
    via_diameter: i128,
}
impl Limits {
    fn new(project: &Project, settings: &BoardSettings, pad: &FootprintPadView<'_>) -> Self {
        let rules = &settings.drc_settings;
        let mut width = rules.min_copper_width();
        let mut clearance = rules.min_copper_copper_clearance();
        let mut drill = rules.min_pth_drill_diameter();
        if let Some(class) = pad
            .net()
            .and_then(|id| project.circuit().net_signal(id))
            .and_then(|net| project.circuit().net_class(net.net_class()))
        {
            width = width.max(class.min_copper_width());
            clearance = clearance.max(class.min_copper_copper_clearance());
            drill = drill.max(class.min_via_drill_diameter());
        }
        Self {
            width: nm(width),
            clearance: nm(clearance),
            via_diameter: nm(drill) + 2 * nm(rules.min_pth_annular_ring()),
        }
    }

    /// The eight segments between neighbors form a closed square. A
    /// centerline from the center pad must cross at least one segment.
    /// Each segment loses one radius and one clearance at each end.
    fn trace_margin(self, gap: i128, clearances: [i128; 8]) -> i128 {
        let mut best = i128::MIN;
        for i in 0..8 {
            let pair = clearances[i] + clearances[(i + 1) % 8];
            best = best.max(gap - self.width - pair);
        }
        best
    }

    /// Every point inside the square is at most one pitch from some
    /// neighbor. In the sector 0 <= y <= x <= pitch, the squared distance
    /// to (pitch,0) is at most (pitch-x)^2+x^2 <= pitch^2. The other seven
    /// sectors follow by symmetry. Only a negative bound excludes every via center.
    fn via_diameter_margin_bound(self, pitch: i128, diameter: i128, clearances: [i128; 8]) -> i128 {
        let min = clearances.into_iter().fold(i128::MAX, i128::min);
        2 * pitch - diameter - 2 * min - self.via_diameter
    }
}

#[derive(Serialize)]
pub(super) struct Report {
    scope: &'static str,
    checked_rings: usize,
    skipped_devices: usize,
    trace_blocked: usize,
    trace_blocked_and_via_center_excluded: usize,
    zero_trace_margin: usize,
    truncated: bool,
    findings: Vec<Value>,
}

impl Report {
    pub(super) fn summary(&self, action: &str) -> String {
        if self.checked_rings == 0 && self.skipped_devices == 0 {
            return action.to_owned();
        }
        format!(
            "{action} Nominal pad escape for {} square rings: {} blocked trace exits ({} also exclude a via center), {} with zero trace margin. Skipped {} unresolved devices.",
            self.checked_rings,
            self.trace_blocked,
            self.trace_blocked_and_via_center_excluded,
            self.zero_trace_margin,
            self.skipped_devices,
        )
    }
}

/// A positive gap is not a routing result. Never label this report as DRC
/// or change acceptance, approvals or the set of missing connections.
pub(super) fn analyze(project: &Project, board: &Board, settings: &BoardSettings) -> Report {
    let mut skipped_devices = 0;
    let mut rings = 0;
    let mut closed = 0;
    let mut both = 0;
    let mut tangent = 0;
    let mut findings = Vec::new();
    let mut devices = board.devices().values().collect::<Vec<_>>();
    devices.sort_by_cached_key(|d| resolve::designator(project, d.component()));
    for d in devices {
        let Ok(pads) = d.pads(project.library(), project.circuit()) else {
            skipped_devices += 1;
            continue;
        };
        if pads.len() < 9 {
            continue;
        }
        let coords = sites(&pads);
        for (&key, &idx) in &coords {
            let Some(i) = idx else {
                continue;
            };
            let source = &pads[i];
            let Some(net) = source.net() else {
                continue;
            };
            let Some((pitch, neighbors)) = ring(&coords, key) else {
                continue;
            };
            let diameter = nm(source.properties().width());
            if diameter >= pitch
                || neighbors.iter().any(|&j| {
                    pads[j].net() == Some(net) || nm(pads[j].properties().width()) != diameter
                })
            {
                continue;
            }
            rings += 1;
            let limits = Limits::new(project, settings, source);
            let clearances = neighbors.map(|j| {
                let other = &pads[j];
                limits
                    .clearance
                    .max(Limits::new(project, settings, other).clearance)
                    .max(nm(other.properties().copper_clearance()))
            });
            let margin = limits.trace_margin(pitch - diameter, clearances);
            if margin > 0 {
                continue;
            }
            let via_bound = limits.via_diameter_margin_bound(pitch, diameter, clearances);
            let status = if margin == 0 {
                tangent += 1;
                "zero_trace_margin"
            } else {
                closed += 1;
                if via_bound < 0 {
                    both += 1;
                }
                "trace_blocked"
            };
            if findings.len() == MAX_SAMPLES {
                continue;
            }
            let name = resolve::designator(project, d.component());
            let label = |p: &FootprintPadView<'_>| format!("{name}.{}", p.name_or_uuid());
            findings.push(json!({
                "pad":label(source),"pad_uuid":source.uuid(),"component":d.component(),
                "net":resolve::net_name(project,net),"net_uuid":net,
                "position":views::point(source.position()), "layer":key.0,
                "neighbors":neighbors.map(|j|label(&pads[j])),
                "pitch_mm":mm(pitch), "pad_diameter_mm":mm(diameter),
                "copper_gap_mm":mm(pitch-diameter),
                "min_trace_width_mm":mm(limits.width),
                "clearances_mm":clearances.map(mm),
                "best_trace_margin_mm":mm(margin),"status":status,
                "min_via_diameter_mm":mm(limits.via_diameter),
                "via_diameter_margin_upper_bound_mm":mm(via_bound),
                "via_center_excluded":via_bound<0,
            }));
        }
    }
    Report {
        scope: "axis_aligned_square_rings_of_equal_round_smd_pads",
        checked_rings: rings,
        skipped_devices,
        trace_blocked: closed,
        trace_blocked_and_via_center_excluded: both,
        zero_trace_margin: tangent,
        truncated: closed + tangent > findings.len(),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        width: 100_000,
        clearance: 100_000,
        via_diameter: 600_000,
    };

    #[test]
    fn exact_tangency_and_one_nanometer_either_side() {
        let c = [LIMITS.clearance; 8];
        for extra in -1..=1 {
            let diameter = 200_000 - extra;
            assert_eq!(LIMITS.trace_margin(500_000 - diameter, c), extra);
            assert_eq!(
                LIMITS.via_diameter_margin_bound(500_000, diameter, c),
                extra
            );
        }
    }

    #[test]
    fn the_best_gap_must_be_between_consecutive_neighbors() {
        let (lo, hi) = (100_000, 140_000);
        let mut c = [lo, hi, lo, hi, lo, hi, lo, hi];
        assert_eq!(LIMITS.trace_margin(300_000, c), -40_000);
        assert_eq!(LIMITS.via_diameter_margin_bound(500_000, 200_000, c), 0);
        // Keep only the gap from the last neighbor to the first.
        c[6] = hi;
        c[7] = lo;
        assert_eq!(LIMITS.trace_margin(300_000, c), 0);
    }

    #[test]
    fn all_eight_positions_must_be_unambiguous_and_on_the_same_layer() {
        let x = i128::from(i64::MAX) - 25;
        let y = i128::from(i64::MIN) + 25;
        let center = ("top_cu", y, x);
        let mut sites = Sites::new();
        for row in 0..3 {
            for col in 0..3 {
                let key = ("top_cu", y - 25 + row * 25, x - 25 + col * 25);
                sites.insert(key, Some((3 * row + col) as usize));
            }
        }
        assert_eq!(ring(&sites, center), Some((25, [5, 8, 7, 6, 3, 0, 1, 2])));
        let top_right = ("top_cu", y + 25, x + 25);
        sites.insert(top_right, None);
        assert_eq!(ring(&sites, center), None);
        sites.remove(&top_right);
        sites.insert(("bot_cu", y + 25, x + 25), Some(8));
        assert_eq!(ring(&sites, center), None);
    }
}
