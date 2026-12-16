//! Close a gap between parallel diagonals after independent routing.
//! This is an optional alternative on the trial board. No existing copper
//! or via moves. A complete new validation decides whether to keep it.

use super::automatic::Search;
use super::{ProjectEditor, RoutingCandidateDetails, RoutingError};
use crate::commands::{AlignedSpan, EditRoutingGeometry, TraceReplacement, resolve_board};
use crate::routing_service::{rebuild_connectivity, region};
use crate::routing_validation::{RoutingSnapshot, RoutingValidation, capture_routing_state};
use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::{BoardId, NetSignalId, board::Board};
use foilfern_core::types::{Layer, Point, Uuid};

/// A generated axial leg and a diagonal between two existing via
/// centers. Only the junction between them is free to move.
#[derive(Clone, Copy)]
struct Elbow {
    layer: Layer,
    traces: [Uuid; 2],
    path: [Point; 3],
    width: i64,
}

fn elbows(board: &Board, net: NetSignalId, search: &Search) -> Vec<Elbow> {
    let mut list = vec![];
    for seg in board
        .net_segments()
        .values()
        .filter(|s| s.net() == Some(net))
    {
        for (&id, junction) in seg.junctions() {
            let mut attached = seg.traces_at(TraceAnchor::Junction(id));
            let (Some(a), Some(b), None) = (attached.next(), attached.next(), attached.next())
            else {
                continue;
            };
            if a.width() != b.width()
                || a.layer() != b.layer()
                || !a.layer().is_inner()
                || [a, b].iter().any(|t| search.existing(t.uuid()))
            {
                continue;
            }
            let via = |t: &foilfern_core::geometry::Trace| {
                let endpoint = if t.p1() == TraceAnchor::Junction(id) {
                    t.p2()
                } else {
                    t.p1()
                };
                let TraceAnchor::Via(v) = endpoint else {
                    return None;
                };
                if seg
                    .traces_at(endpoint)
                    .any(|s| s.uuid() != t.uuid() && s.layer() == t.layer())
                {
                    return None;
                }
                seg.vias().get(&v).map(|p| p.position())
            };
            let (Some(start), Some(end)) = (via(a), via(b)) else {
                continue;
            };
            let mut path = [start, junction.position(), end];
            let mut traces = [a.uuid(), b.uuid()];
            if start.x != path[1].x && start.y != path[1].y {
                path.reverse();
                traces.reverse();
            }
            list.push(Elbow {
                layer: a.layer(),
                traces,
                path,
                width: a.width().to_nm(),
            });
        }
    }
    list
}

fn vector(a: Point, b: Point) -> (i128, i128) {
    (
        i128::from(b.x.to_nm()) - i128::from(a.x.to_nm()),
        i128::from(b.y.to_nm()) - i128::from(a.y.to_nm()),
    )
}

fn slide(first: Elbow, other: Elbow, gap: i64) -> Option<AlignedSpan> {
    if first.layer != other.layer || first.width != other.width || gap <= 0 {
        return None;
    }
    let [start, a, b] = first.path;
    let [_, c, d] = other.path;
    let (x, y) = vector(a, b);
    let (u, v) = vector(c, d);
    let (hx, hy) = vector(start, a);
    let (dx, dy) = (x.signum(), y.signum());
    let (ax, ay) = (hx.signum(), hy.signum());
    if x == 0
        || x.abs() != y.abs()
        || u == 0
        || u.abs() != v.abs()
        || dx * v != dy * u
        || ax.abs() + ay.abs() != 1
        || dx * ax + dy * ay != 1
    {
        return None;
    }
    let pitch = first.width.checked_add(gap)?;
    let square = 2 * (pitch as u128).pow(2);
    // Project on the integer normal and round the required spacing out.
    let target = ((square.checked_sub(1)?).isqrt() + 1) as i128;
    let (cx, cy) = vector(a, c);
    let offset = dx * cy - dy * cx;
    if offset.abs() <= target {
        return None;
    }
    // Move the entire diagonal toward the other lane along the axis
    // of its lead. Add exactly as much to the far end as is removed
    // from the near end. The copper length is therefore unchanged.
    let delta = (offset.signum() * target - offset) / (dx * ay - dy * ax);
    let width = i128::from(first.width);
    if delta < width || delta + width > hx.abs() + hy.abs() || delta > 2 * i128::from(pitch) {
        return None;
    }
    let project = |p: Point| {
        let (x, y) = vector(a, p);
        dx * x + dy * y + delta
    };
    let overlap = project(c).max(project(d)).min(2 * x.abs()) - project(c).min(project(d)).max(0);
    if overlap < 4 * target {
        return None;
    }
    // The elbow only slides back along its axial leg, so both new
    // endpoints stay inside the original coordinate range.
    let slide = |p: Point| {
        Point::from_nm(
            (i128::from(p.x.to_nm()) - delta * ax) as i64,
            (i128::from(p.y.to_nm()) - delta * ay) as i64,
        )
    };
    let (left, right) = (slide(a), slide(b));
    let before = vector(start, a);
    let after = vector(start, left);
    if before.0.signum() != after.0.signum()
        || before.1.signum() != after.1.signum()
        || vector(left, right) != vector(a, b)
    {
        return None;
    }
    let projected = u64::try_from(overlap).ok()?;
    Some(AlignedSpan {
        layer: first.layer,
        ends_nm: [[left, right], [c, d]],
        overlap_nm: ((u128::from(projected).pow(2) / 2).isqrt())
            .try_into()
            .ok()?,
    })
}

pub(super) fn polish(
    search: &Search,
    editor: &mut ProjectEditor,
    board: BoardId,
    details: &mut RoutingCandidateDetails,
    after: &mut RoutingSnapshot,
) -> Result<(), RoutingError> {
    let RoutingCandidateDetails::Builtin {
        request, routing, ..
    } = details
    else {
        return Ok(());
    };
    if request.pair_preferences.is_empty()
        || request.region.is_some()
        || !request.avoid_courtyards.is_empty()
        || !request.avoid_surface_courtyards.is_empty()
        || !request.avoid_plane_nets.is_empty()
        || !after.checks.complete
        || after.checks.unrouted != 0
    {
        return Ok(());
    }
    let project = editor.project();
    let b = resolve_board(project, Some(board))?;
    let mut edits = vec![];
    let mut evidence = vec![];
    for (index, (pair, result)) in request
        .pair_preferences
        .iter()
        .zip(&routing.pair_results)
        .enumerate()
    {
        if result.coupled.is_some() || result.section.is_some() {
            continue;
        }
        let banks = pair.nets.map(|n| elbows(b, n, search));
        let mut best = None;
        for i in [0, 1] {
            for &first in &banks[i] {
                for &other in &banks[1 - i] {
                    let Some(mut span) = slide(first, other, pair.gap.to_nm()) else {
                        continue;
                    };
                    let points = span.ends_nm[0].to_vec();
                    if i == 1 {
                        span.ends_nm.swap(0, 1);
                    }
                    let score = (span.overlap_nm, span.ends_nm);
                    if best.as_ref().is_none_or(|(prev, _, _)| score > *prev) {
                        best = Some((
                            score,
                            TraceReplacement {
                                traces: first.traces.to_vec(),
                                points,
                            },
                            span,
                        ));
                    }
                }
            }
        }
        if let Some((_, edit, span)) = best {
            edits.push(edit);
            evidence.push((index, span));
        }
    }
    if edits.is_empty() {
        return Ok(());
    }
    let before = region::copper(project, b)?;
    let removed = edits
        .iter()
        .flat_map(|e| e.traces.iter().copied())
        .collect();
    let score = |p: &foilfern_core::project::Project| -> crate::Result<u64> {
        if let Some(target) = &request.return_path {
            Ok(target
                .review(p, resolve_board(p, Some(board))?)?
                .summary
                .penalty_nm)
        } else {
            Ok(0)
        }
    };
    let reference = score(project)?;
    editor.execute(EditRoutingGeometry {
        board,
        vias: Vec::new(),
        moves: Vec::new(),
        replacements: edits,
    })?;
    let updated = capture_routing_state(editor, board)?;
    let p = editor.project();
    region::ensure_preserved_copper(
        &before,
        &region::copper(p, resolve_board(p, Some(board))?)?,
        &removed,
    )?;
    let validation = RoutingValidation::compare_candidate(after, &updated);
    // Compare the recovered shared length to additional loss of reference
    // copper, using the same fourfold penalty as the initial grid search.
    let gain: u128 = evidence
        .iter()
        .map(|(_, span)| u128::from(span.overlap_nm))
        .sum();
    let loss = score(p)?.saturating_sub(reference);
    if validation.acceptable
        && validation.new_warning_count == 0
        && updated.checks.unrouted == 0
        && u128::from(loss) * 4 < gain
    {
        for (index, span) in evidence {
            routing.pair_results[index].aligned_span = Some(Box::new(span));
        }
        *after = updated;
    } else {
        editor.undo()?;
        rebuild_connectivity(editor, board)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(x: i64, y: i64) -> Point {
        Point::from_nm(x * 100_000, y * 100_000)
    }
    fn path(points: [Point; 3]) -> Elbow {
        Elbow {
            layer: Layer::inner_copper(1).unwrap(),
            traces: [Uuid::new_random(), Uuid::new_random()],
            path: points,
            width: 200_000,
        }
    }
    fn length(pts: &[Point]) -> i64 {
        pts.windows(2).map(|w| (w[1] - w[0]).length().to_nm()).sum()
    }
    #[test]
    fn slide_preserves_length_and_vias_in_all_orientations() {
        for (u, v) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
            for swap in [true, false] {
                let map = |x: i64, y: i64| {
                    if swap {
                        p(v * y, u * x)
                    } else {
                        p(u * x, v * y)
                    }
                };
                let lane = path([map(0, 0), map(12, 0), map(83, 71)]);
                let other = path([map(4, 7), map(9, 7), map(82, 80)]);
                let span = slide(lane, other, 200_000).unwrap();
                assert!(span.overlap_nm > 9_000_000);
                assert_eq!(span.ends_nm[1], [other.path[1], other.path[2]]);
                let [a, b] = span.ends_nm[0];
                assert_eq!(
                    length(&lane.path),
                    length(&[lane.path[0], a, b, lane.path[2]])
                );
                let (x, y) = vector(a, b);
                let (dx, dy) = vector(a, other.path[1]);
                let offset = (x.signum() * dy - y.signum() * dx).abs();
                assert_eq!(offset, 565_686);
                assert!(slide(other, lane, 200_000).is_none());
            }
        }
    }

    #[test]
    fn slide_rejects_missing_overlap_wrong_angle_and_insufficient_room() {
        let main = path([p(0, 0), p(12, 0), p(83, 71)]);
        let other = path([p(4, 7), p(9, 7), p(82, 80)]);
        let cases = [
            path([p(90, 97), p(99, 97), p(172, 170)]),
            path([p(4, 7), p(9, 7), p(82, 79)]),
            path([p(0, 0), p(12, 0), p(83, 71)]),
            Elbow {
                layer: Layer::inner_copper(2).unwrap(),
                ..other
            },
            Elbow {
                width: 250_000,
                ..other
            },
        ];
        for partner in cases {
            assert!(slide(main, partner, 200_000).is_none());
        }
        let short = path([p(7, 0), p(12, 0), p(83, 71)]);
        assert!(slide(short, other, 200_000).is_none());
        assert!(slide(main, other, 600_000).is_none());
    }
}
