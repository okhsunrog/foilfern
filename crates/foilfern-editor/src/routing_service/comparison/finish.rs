//! Apply local refinements to new differential pair paths only.
//! A branch, pad, via or width change always ends a path.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_autoroute::{PairPath, PairPreference, refine_pair};
use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::{BoardId, NetSignalId};
use foilfern_core::types::Uuid;

use super::{ProjectEditor, RoutingCandidateDetails, RoutingError, Search};
use crate::commands::{
    EditRoutingGeometry, PairAdjustment, TraceReplacement, extract_problem, resolve_board,
};
use crate::routing_service::{rebuild_connectivity, region};
use crate::routing_validation::{RoutingSnapshot, RoutingValidation, capture_routing_state};

mod branch;
mod series;

struct Chain {
    ends: [TraceAnchor; 2],
    ids: Vec<Uuid>,
    path: PairPath,
}

/// Keep all traces for the length and projection checks. A path containing
/// existing artwork is read-only, including its endpoint at a branch.
fn chains(
    copper: &BTreeMap<Uuid, region::Copper>,
    net: NetSignalId,
    search: &Search,
) -> Option<Vec<Chain>> {
    let traces: BTreeMap<_, _> = copper
        .iter()
        .filter(|(_, c)| c.net() == Some(net))
        .filter_map(|(&k, c)| Some((k, c.trace()?)))
        .collect();
    if traces.is_empty() || traces.len() > 256 {
        return None;
    }
    let mut at = BTreeMap::<_, Vec<_>>::new();
    for (&id, (t, _)) in &traces {
        at.entry(t.p1()).or_default().push(id);
        at.entry(t.p2()).or_default().push(id);
    }
    let interior = |a| {
        let edges = &at[&a];
        matches!(a, TraceAnchor::Junction(_)) && edges.len() == 2 && {
            let (x, y) = (traces[&edges[0]].0, traces[&edges[1]].0);
            x.layer() == y.layer() && x.width() == y.width()
        }
    };
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    for (&start, edges) in &at {
        if interior(start) {
            continue;
        }
        for &first in edges {
            if seen.contains(&first) {
                continue;
            }
            let mut ids = vec![];
            let mut points = vec![];
            let mut prev = start;
            let mut id = first;
            let end = loop {
                if !seen.insert(id) {
                    return None;
                }
                ids.push(id);
                let (t, [a, b]) = traces[&id];
                let (p, q, next) = if t.p1() == prev {
                    (a, b, t.p2())
                } else {
                    (b, a, t.p1())
                };
                if p == q {
                    return None;
                }
                if points.is_empty() {
                    points.push(p);
                }
                points.push(q);
                if !interior(next) {
                    break next;
                }
                prev = next;
                id = *at[&next].iter().find(|&&k| k != id)?;
            };
            let t = traces[&first].0;
            // A one-trace replacement uses trace order. Longer paths
            // can be canonically oriented by their physical positions.
            let via = |a| matches!(a, TraceAnchor::Via(_));
            let mut ends = [start, end];
            let mut vias = [via(start), via(end)];
            if (ids.len() == 1 && start != t.p1())
                || (ids.len() > 1 && points.first() > points.last())
            {
                points.reverse();
                ids.reverse();
                vias.reverse();
                ends.reverse();
            }
            let local = matches!((start,end),(TraceAnchor::FootprintPad{device:a,..},TraceAnchor::FootprintPad{device:b,..}) if a==b);
            let editable = !local && ids.iter().all(|&id| !search.existing(id));
            paths.push(Chain {
                ends,
                path: PairPath {
                    net: net.0,
                    layer: t.layer(),
                    width: t.width(),
                    points,
                    editable,
                    section: via(start) || via(end),
                    vias,
                },
                ids,
            });
        }
    }
    // Closed loops have no two distinct anchors.
    if seen.len() != traces.len() {
        return None;
    }
    // Only use a single unbranched two-via connection as timing
    // evidence. A fork on either via makes the main path ambiguous.
    let transitions: Vec<_> = at
        .iter()
        .filter(|(k, _)| matches!(k, TraceAnchor::Via(_)))
        .collect();
    if transitions.len() != 2
        || transitions.iter().any(|(_, t)| t.len() != 2)
        || paths.iter().filter(|p| p.path.vias == [true; 2]).count() != 1
        || paths
            .iter()
            .filter(|p| p.path.vias[0] != p.path.vias[1])
            .count()
            != 2
    {
        for p in &mut paths {
            p.path.section = false;
        }
    }
    paths.sort_by(|x, y| x.path.points.cmp(&y.path.points));
    Some(paths)
}

pub(super) fn polish(
    search: &Search,
    editor: &mut ProjectEditor,
    board: BoardId,
    details: &mut RoutingCandidateDetails,
    after: &mut RoutingSnapshot,
) -> Result<(), RoutingError> {
    series::polish(search, editor, board, details, after)?;
    let RoutingCandidateDetails::Builtin {
        request, routing, ..
    } = details
    else {
        return Ok(());
    };
    if request.region.is_some()
        || !request.avoid_courtyards.is_empty()
        || !request.avoid_surface_courtyards.is_empty()
        || !request.avoid_plane_nets.is_empty()
        || !after.checks.complete
        || after.checks.unrouted != 0
    {
        return Ok(());
    }
    for (pair, result) in request
        .pair_preferences
        .iter()
        .zip(&mut routing.pair_results)
    {
        if !search.has_time() || result.aligned_span.is_none() {
            continue;
        }
        let p = editor.project();
        let b = resolve_board(p, Some(board))?;
        let initial = region::copper(p, b)?;
        let [Some(a), Some(b)] = pair.nets.map(|id| chains(&initial, id, search)) else {
            continue;
        };
        let (ids, input): (Vec<_>, Vec<_>) =
            a.into_iter().chain(b).map(|p| (p.ids, p.path)).unzip();
        let extracted = extract_problem(p, board, request, None)?;
        let target = PairPreference {
            nets: pair.nets.map(|n| n.0),
            gap: pair.gap,
        };
        let Some(plan) = refine_pair(&extracted.problem, target, &input, || !search.has_time())
            .map_err(crate::Error::from)?
        else {
            continue;
        };
        let edits: Vec<_> = plan
            .replacements
            .into_iter()
            .map(|(i, points)| TraceReplacement {
                traces: ids[i].clone(),
                points: points[1..points.len() - 1].to_vec(),
            })
            .collect();
        if edits.is_empty() {
            continue;
        }
        let removed = edits
            .iter()
            .flat_map(|e| e.traces.iter().copied())
            .collect();
        let reference = |p: &foilfern_core::project::Project| -> crate::Result<u64> {
            if let Some(target) = &request.return_path {
                Ok(target
                    .review(p, resolve_board(p, Some(board))?)?
                    .summary
                    .penalty_nm)
            } else {
                Ok(0)
            }
        };
        let old_loss = reference(p)?;
        let count = edits.len();
        editor.execute(EditRoutingGeometry {
            board,
            vias: Vec::new(),
            moves: Vec::new(),
            replacements: edits,
        })?;
        let updated = capture_routing_state(editor, board)?;
        let p = editor.project();
        let final_copper = region::copper(p, resolve_board(p, Some(board))?)?;
        region::ensure_preserved_copper(&initial, &final_copper, &removed)?;
        let validation = RoutingValidation::compare_candidate(after, &updated);
        let gain = plan
            .after
            .parallel_nm
            .saturating_sub(plan.before.parallel_nm);
        let improvement =
            |a: [i64; 2], b: [i64; 2]| a[0].abs_diff(a[1]).saturating_sub(b[0].abs_diff(b[1]));
        let skew_gain = improvement(plan.before.lengths_nm, plan.after.lengths_nm)
            .min(improvement(plan.before.section_nm, plan.after.section_nm));
        let loss = reference(p)?.saturating_sub(old_loss);
        if validation.acceptable
            && validation.new_warning_count == 0
            && updated.checks.unrouted == 0
            && i128::from(loss) * 4 < i128::from(gain) + i128::from(skew_gain)
        {
            result.adjustment = Some(Box::new(PairAdjustment {
                paths: count,
                before_lengths_nm: plan.before.lengths_nm,
                before_via_path_nm: plan.before.section_nm,
                via_path_nm: plan.after.section_nm,
                lengths_nm: plan.after.lengths_nm,
                skew_nm: plan.after.lengths_nm[0].abs_diff(plan.after.lengths_nm[1]),
                before_parallel_nm: plan.before.parallel_nm,
                parallel_nm: plan.after.parallel_nm,
            }));
            *after = updated;
            if search.has_time() {
                branch::polish(search, editor, board, *pair, request, result, after)?;
            }
        } else {
            editor.undo()?;
            rebuild_connectivity(editor, board)?;
        }
    }
    Ok(())
}
