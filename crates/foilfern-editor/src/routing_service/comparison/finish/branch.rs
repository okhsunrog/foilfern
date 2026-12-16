//! Resolve both pin orientations of a reversible USB data connection.
//! The shortest complete trace tree need not minimize either plug path.
//! Only a new three-arm junction with two local lands can move.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use foilfern_autoroute::{PairPreference, measure_pair};
use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::{BoardId, NetSignalId, Project, board::Board};
use foilfern_core::types::Point;

use super::{Chain, ProjectEditor, RoutingError, Search, chains, series};
use crate::commands::{
    Autoroute, EditRoutingGeometry, PlugPaths, RoutingAnchorMove, RoutingPairPreference,
    RoutingPairResult, TraceReplacement, resolve_board,
};
use crate::routing_service::{rebuild_connectivity, region};
use crate::routing_validation::{RoutingSnapshot, RoutingValidation, capture_routing_state};

#[derive(Clone, Copy)]
struct Contact {
    pad: TraceAnchor,
    point: Point,
    size: [i64; 2],
}

fn pins(p: &Project, board: &Board, nets: [NetSignalId; 2]) -> Option<[[Contact; 2]; 2]> {
    let mut found = None;
    for d in board.devices().values() {
        let mut contacts = [[None; 2]; 2];
        for pad in d.pads(p.library(), p.circuit()).ok()? {
            let Some(net) = nets.iter().position(|&n| Some(n) == pad.net()) else {
                continue;
            };
            let (side, polarity) = match pad.name_or_uuid().as_str() {
                "A6" => (0, 0),
                "B6" => (1, 0),
                "A7" => (0, 1),
                "B7" => (1, 1),
                _ => continue,
            };
            if net != polarity || pad.properties().is_tht() || contacts[side][net].is_some() {
                return None;
            }
            let mut size = [
                pad.properties().width().to_nm(),
                pad.properties().height().to_nm(),
            ];
            match pad.rotation().to_micro_deg().rem_euclid(180_000_000) {
                0 => {}
                90_000_000 => size.reverse(),
                _ => return None,
            }
            contacts[side][net] = Some(Contact {
                pad: pad.trace_anchor(),
                point: pad.position(),
                size,
            });
        }
        if let [[Some(a), Some(b)], [Some(c), Some(d)]] = contacts {
            if found.is_some() {
                return None;
            }
            found = Some([[a, b], [c, d]]);
        }
    }
    found
}

fn length(paths: &[Chain], from: TraceAnchor, to: TraceAnchor) -> Option<i64> {
    let mut graph = BTreeMap::<_, Vec<_>>::new();
    for p in paths {
        let [a, b] = p.ends;
        let l = series::distance(&p.path.points);
        graph.entry(a).or_default().push((b, l));
        graph.entry(b).or_default().push((a, l));
    }
    let mut answer = None;
    let mut seen = BTreeSet::from([from]);
    let mut pending = VecDeque::from([(from, None, 0i64)]);
    while let Some((a, last, dist)) = pending.pop_front() {
        if a == to {
            answer = Some(dist);
        }
        for &(b, l) in graph.get(&a)? {
            if Some(b) == last {
                continue;
            }
            if !seen.insert(b) {
                return None;
            }
            pending.push_back((b, Some(a), dist.checked_add(l)?));
        }
    }
    answer
}

struct Circuit {
    pins: [[Contact; 2]; 2],
    series: [TraceAnchor; 2],
    tails: [i64; 2],
}
impl Circuit {
    fn lengths(&self, paths: &[Vec<Chain>; 2]) -> Option<[[i64; 2]; 2]> {
        let mut out = [[0; 2]; 2];
        for (row, pins) in out.iter_mut().zip(self.pins) {
            for i in [0, 1] {
                row[i] =
                    length(&paths[i], pins[i].pad, self.series[i])?.checked_add(self.tails[i])?;
            }
        }
        Some(out)
    }
}

/// Shape in a frame with one land at the origin, the other at (0,h)
/// and the old tee at (x,y). Keep the exit of the outgoing trace fixed.
struct Fork {
    x: i64,
    y: i64,
    h: i64,
    span: i64,
    reach: i64,
    width: i64,
    clearance: i64,
}

impl Fork {
    fn bends(&self) -> Option<[(i64, i64); 6]> {
        let Self {
            x,
            y,
            h,
            span,
            reach,
            width: w,
            clearance: c,
        } = *self;
        let along = span + c + w / 2;
        let short = 3 * w / 4;
        let tail = h - w / 4;
        let turn = x - 3 * w / 2;
        let elbow = tail - (along - turn);
        if w < 4
            || h < 3 * w
            || h > 8 * w
            || x - along < w / 4
            || along - turn < w / 2
            || along - short < span
            || elbow - short < w
            || y - short < w
            || reach < y - short + w
            || turn <= w / 4
        {
            return None;
        }
        Some([
            (along, short),
            (along - short, 0),
            (along, elbow),
            (turn, tail),
            (w / 4, tail),
            (x + y - short, y),
        ])
    }
}

fn proposal(
    paths: &[Chain],
    ends: [Contact; 2],
    c: i64,
) -> Option<(RoutingAnchorMove, Vec<TraceReplacement>)> {
    let [near, far] = ends;
    let arm = |contact: Contact| {
        paths
            .iter()
            .find(|p| p.ends.contains(&contact.pad) && p.path.editable)
    };
    let (a, b) = (arm(near)?, arm(far)?);
    let &fork = a
        .ends
        .iter()
        .find(|e| matches!(e, TraceAnchor::Junction(_)))?;
    if !b.ends.contains(&fork) || near.size != far.size {
        return None;
    }
    let outgoing = paths.iter().find(|p| {
        p.ends.contains(&fork) && !p.ends.contains(&near.pad) && !p.ends.contains(&far.pad)
    })?;
    if !outgoing.path.editable
        || !outgoing
            .ends
            .iter()
            .any(|e| matches!(e, TraceAnchor::FootprintPad { .. }))
        || [a, b]
            .iter()
            .any(|p| p.path.layer != outgoing.path.layer || p.path.width != outgoing.path.width)
    {
        return None;
    }
    let mut main = outgoing.path.points.clone();
    if outgoing.ends[0] != fork {
        main.reverse();
    }
    let old = *main.first()?;
    let delta = far.point - near.point;
    let (dx, dy) = (delta.x.to_nm(), delta.y.to_nm());
    if (dx == 0) == (dy == 0) {
        return None;
    }
    let (u, v) = (
        (old.x - near.point.x).to_nm().signum(),
        (old.y - near.point.y).to_nm().signum(),
    );
    let (ux, uy) = if dx == 0 { (u, 0) } else { (0, v) };
    let (vx, vy) = (dx.signum(), dy.signum());
    let xy = |p: Point| {
        let p = p - near.point;
        (
            ux * p.x.to_nm() + uy * p.y.to_nm(),
            vx * p.x.to_nm() + vy * p.y.to_nm(),
        )
    };
    let map = |(x, y): (i64, i64)| near.point + Point::from_nm(ux * x + vx * y, uy * x + vy * y);
    let (x, y) = xy(old);
    let (end, axis) = xy(*main.get(1)?);
    if y != axis || ux == 0 && uy == 0 {
        return None;
    }
    let span = near.size[usize::from(dx != 0)] / 2;
    let shape = Fork {
        x,
        y,
        h: xy(far.point).1,
        reach: end - x,
        span,
        width: outgoing.path.width.to_nm(),
        clearance: c,
    };
    let bends = shape.bends()?;
    let [position, n, f1, f2, f3, exit] = bends.map(map);
    let mut lead = vec![map((x, bends[0].1)), exit];
    lead.extend_from_slice(&main[1..main.len() - 1]);
    let change = |p: &Chain, mut points: Vec<Point>| {
        if p.ends[0] != fork {
            points.reverse();
        }
        TraceReplacement {
            traces: p.ids.clone(),
            points,
        }
    };
    Some((
        RoutingAnchorMove {
            anchor: fork,
            position,
        },
        vec![
            change(a, vec![n]),
            change(b, vec![f1, f2, f3]),
            change(outgoing, lead),
        ],
    ))
}

fn skews(values: [[i64; 2]; 2]) -> [u64; 2] {
    values.map(|[a, b]| a.abs_diff(b))
}

pub(super) fn polish(
    search: &Search,
    editor: &mut ProjectEditor,
    board: BoardId,
    pair: RoutingPairPreference,
    request: &Autoroute,
    result: &mut RoutingPairResult,
    after: &mut RoutingSnapshot,
) -> Result<(), RoutingError> {
    let (Some(tails), Some(adjust), Some(reference)) =
        (&result.series, &mut result.adjustment, &request.return_path)
    else {
        return Ok(());
    };
    let p = editor.project();
    let b = resolve_board(p, Some(board))?;
    let Some(parts) = series::inputs(p, b, pair.nets) else {
        return Ok(());
    };
    let Some(pins) = pins(p, b, pair.nets) else {
        return Ok(());
    };
    let circuit = Circuit {
        pins,
        series: parts.map(|p| p.0),
        tails: tails.lengths_nm,
    };
    let initial = region::copper(p, b)?;
    let network = |c| -> Option<_> {
        Some([
            chains(c, pair.nets[0], search)?,
            chains(c, pair.nets[1], search)?,
        ])
    };
    let Some(paths) = network(&initial) else {
        return Ok(());
    };
    let Some(before) = circuit.lengths(&paths) else {
        return Ok(());
    };
    let evidence = |values| PlugPaths {
        starts_nm: pins.map(|row| row.map(|p| p.point)),
        ends_nm: parts.map(|p| p.1),
        before_lengths_nm: before,
        lengths_nm: values,
        skews_nm: skews(values),
    };
    result.plug_paths = Some(Box::new(evidence(before)));
    let old_skew = skews(before);
    let mut plan = None;
    for i in [0, 1] {
        let other = 1 - i;
        let mut ends = pins.map(|row| row[i]);
        if before[0][i] < before[0][other] {
            ends.reverse();
        }
        // Pull the fork closer to the electrically long arm only if
        // the two orientations need corrections of opposite sign.
        if (before[0][i] - before[0][other]).signum() == (before[1][i] - before[1][other]).signum()
        {
            continue;
        }
        let clearance = b
            .settings()
            .drc_settings
            .min_copper_copper_clearance()
            .to_nm()
            + 2 * crate::commands::CLEARANCE_MARGIN.to_nm();
        if let Some(proposed) = proposal(&paths[i], ends, clearance) {
            plan = Some(proposed);
            break;
        }
    }
    let Some((junction, edits)) = plan else {
        return Ok(());
    };
    let removed = edits
        .iter()
        .flat_map(|e| e.traces.iter().copied())
        .collect();
    let previous = reference.review(p, b)?.summary;
    editor.execute(EditRoutingGeometry {
        board,
        vias: Vec::new(),
        moves: vec![junction],
        replacements: edits,
    })?;
    let updated = capture_routing_state(editor, board)?;
    let p = editor.project();
    let b = resolve_board(p, Some(board))?;
    let actual = region::copper(p, b)?;
    region::ensure_preserved_copper(&initial, &actual, &removed)?;
    let validation = RoutingValidation::compare_candidate(after, &updated);
    if validation.acceptable
        && validation.new_warning_count == 0
        && updated.checks.unrouted == 0
        && let Some(paths) = network(&actual)
        && let Some(values) = circuit.lengths(&paths)
        && let Some(m) = measure_pair(
            PairPreference {
                nets: pair.nets.map(|n| n.0),
                gap: pair.gap,
            },
            paths.into_iter().flatten().map(|chain| chain.path),
        )
    {
        let new_skew = skews(values);
        let improvement = old_skew
            .into_iter()
            .max()
            .unwrap_or_default()
            .saturating_sub(new_skew.into_iter().max().unwrap_or_default());
        let loss = reference
            .review(p, b)?
            .summary
            .penalty_nm
            .saturating_sub(previous.penalty_nm);
        if improvement >= pair.gap.to_nm() as u64
            && loss <= improvement
            && new_skew.iter().zip(old_skew).all(|(&n, o)| n <= o)
            && m.lengths_nm[0].abs_diff(m.lengths_nm[1]) <= adjust.skew_nm
            && m.parallel_nm >= adjust.before_parallel_nm
        {
            adjust.paths += 3;
            adjust.lengths_nm = m.lengths_nm;
            adjust.skew_nm = m.lengths_nm[0].abs_diff(m.lengths_nm[1]);
            adjust.parallel_nm = m.parallel_nm;
            result.plug_paths = Some(Box::new(evidence(values)));
            *after = updated;
            return Ok(());
        }
    }
    editor.undo()?;
    rebuild_connectivity(editor, board)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bends_keep_the_trunk_fixed_and_the_three_arms_separate() {
        let mut f = Fork {
            x: 1000,
            y: 800,
            h: 1100,
            span: 600,
            reach: 2400,
            width: 200,
            clearance: 210,
        };
        let [(u, v), (s, t), (m, n), (a, b), (c, d), (end, axis)] = f.bends().unwrap();
        assert_eq!(u - s, v - t);
        assert!(u < f.x);
        assert_eq!(m, u);
        assert_eq!(m - a, b - n);
        assert_eq!(d, b);
        assert_eq!(f.h - d, c);
        assert_eq!(axis, f.y);
        assert_eq!(end - f.x, axis - v);
        f.reach = 600;
        assert!(f.bends().is_none());
        f.reach = 2400;
        f.clearance = 400;
        assert!(f.bends().is_none());
    }
}
