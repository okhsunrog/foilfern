//! Free a surface corridor after a matched pair of series parts. A
//! generated via inside the corridor can force one continuation down
//! and back. Try moving the exit of the inner diagonal between the two
//! resistors, replacing those two transitions by one planar lead. Never
//! reroute existing work, critical neighbors or a distribution network.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::board::{assembly_review::AssemblyReview, drc::BoardDrcData};
use foilfern_core::project::{BoardId, ComponentInstanceId, NetSignalId, Project, board::Board};
use foilfern_core::types::{Layer, Point, Uuid};

use super::{Chain, ProjectEditor, RoutingCandidateDetails, RoutingError, Search, chains};
use crate::commands::{
    AddVia, AlignedSpan, Autoroute, NetRef, RoutingPairPreference, SeriesAdjustment, TraceEndpoint,
    extract_problem, net_name, resolve_board,
};
use crate::routing_service::{
    CopperEndpoint, CopperPlan, PlannedTrace, rebuild_connectivity, region,
};
use crate::routing_validation::{RoutingSnapshot, RoutingValidation, capture_routing_state};

mod shape;
mod topology;

pub(super) fn inputs(
    p: &Project,
    board: &Board,
    nets: [NetSignalId; 2],
) -> Option<[(TraceAnchor, Point); 2]> {
    Some(topology::parts(p, board, nets)?.map(|part| (part.anchors[0], part.pads[0])))
}

type Copper = BTreeMap<Uuid, region::Copper>;

pub(super) fn distance(points: &[Point]) -> i64 {
    points
        .windows(2)
        .map(|p| (p[1] - p[0]).length().to_nm())
        .fold(0, i64::saturating_add)
}

fn endpoint(a: TraceAnchor) -> Option<CopperEndpoint> {
    Some(CopperEndpoint::Existing(match a {
        TraceAnchor::Via(id) => TraceEndpoint::Via(id),
        TraceAnchor::FootprintPad { device, pad } => TraceEndpoint::FootprintPad {
            component: ComponentInstanceId(device),
            pad,
        },
        _ => return None,
    }))
}

struct Proposal {
    plan: CopperPlan,
    blockers: BTreeSet<NetSignalId>,
    span: AlignedSpan,
    report: SeriesAdjustment,
}

struct Layout<'a> {
    p: &'a Project,
    board: &'a Board,
    search: &'a Search,
    pair: RoutingPairPreference,
    span: &'a AlignedSpan,
    request: &'a Autoroute,
    copper: &'a Copper,
}

impl Layout<'_> {
    fn proposal(&self) -> Option<Proposal> {
        let parts = topology::parts(self.p, self.board, self.pair.nets)?;
        let signals = parts.map(|p| p.signal);
        let [Some(a), Some(b)] =
            parts.map(|part| topology::load(part.signal, part, self.copper, self.search))
        else {
            return None;
        };
        if a.device != b.device {
            return None;
        }
        let loads = [a, b];
        let flat = match loads.each_ref().map(|l| l.chains.len()) {
            [1, 3] => 0,
            [3, 1] => 1,
            _ => return None,
        };
        let other = 1 - flat;
        let (near, far) = (parts[flat], parts[other]);
        let frame = shape::Frame::new([near.pads, far.pads])?;
        let planar = &loads[flat].chains[0].path;
        let width = planar.width;
        let w = width.to_nm();
        if loads
            .iter()
            .flat_map(|l| &l.chains)
            .any(|c| c.path.width != width)
        {
            return None;
        }
        let new_lead = frame.lead(
            loads[other].pin,
            far.pads[1],
            &planar.points,
            w,
            self.pair.gap.to_nm(),
        )?;
        let old_lengths = loads.each_ref().map(|l| l.length);
        let mut lengths = old_lengths;
        let lead_length = distance(&new_lead);
        if lead_length >= lengths[other]
            || lengths[flat].abs_diff(lead_length) >= lengths[0].abs_diff(lengths[1])
        {
            return None;
        }
        lengths[other] = lead_length;

        let net = self.pair.nets[flat];
        let paths = chains(self.copper, net, self.search)?;
        let lead = paths.iter().find(|c| {
            c.ends.contains(&near.anchors[0])
                && c.path.layer == near.layer
                && c.path.editable
                && c.path.section
        })?;
        let via = lead.ends.iter().find_map(|&a| {
            if let TraceAnchor::Via(v) = a {
                Some(v)
            } else {
                None
            }
        })?;
        if self.search.existing(via) {
            return None;
        }
        let via_anchor = TraceAnchor::Via(via);
        let diagonal = paths.iter().find(|c| {
            c.path.layer == self.span.layer
                && c.path.editable
                && c.path.vias == [true; 2]
                && c.ends.contains(&via_anchor)
        })?;
        let (pos, diameter, drill) = self.copper.get(&via)?.through_via()?;
        let mut ends = diagonal.ends;
        let mut inner = diagonal.path.points.clone();
        if ends[0] == via_anchor {
            inner.reverse();
            ends.reverse();
        }
        if inner.pop()? != pos {
            return None;
        }
        let from = *inner.last()?;
        let mut span = self.span.clone();
        let line = &mut span.ends_nm[flat];
        if !line.contains(&from) || !line.contains(&pos) {
            return None;
        }
        // Require an extension beyond both ends of the existing
        // projected overlap, so the recorded common length stays exact.
        let direction = pos - from;
        let beyond = |a: Point| {
            let v = a - pos;
            i128::from(direction.x.to_nm()) * i128::from(v.x.to_nm())
                + i128::from(direction.y.to_nm()) * i128::from(v.y.to_nm())
                > 0
        };
        if self.span.ends_nm[other].iter().copied().any(beyond) {
            return None;
        }
        let board = self.board.id();
        let extracted = extract_problem(self.p, board, self.request, None).ok()?;
        let rules = &extracted.problem.rules;
        if self
            .pair
            .nets
            .into_iter()
            .chain(signals)
            .any(|n| rules.trace_width_of(&n.0) != width)
            || signals.iter().any(|n| rules.critical_nets.contains(&n.0))
        {
            return None;
        }
        let clearance = rules
            .guarded(
                rules
                    .clearance_of(&net.0)
                    .max(rules.clearance_of(&self.pair.nets[other].0)),
            )
            .to_nm();
        let (site, bend) = frame.via(
            [near.pads[0], far.pads[0]],
            near.size,
            [drill.to_nm(), diameter.to_nm()],
            clearance,
            w,
        )?;
        let extended = shape::extend(from, pos, site)?;
        line[usize::from(line[1] == pos)] = extended;
        if extended != site {
            inner.push(extended);
        }
        let blockers = topology::blockers(
            self.copper,
            &extracted.problem,
            diagonal,
            [pos, extended, site],
            diameter.to_nm(),
            signals[other],
        )?;
        let mut remove_traces: BTreeSet<_> =
            diagonal.ids.iter().chain(&lead.ids).copied().collect();
        let mut remove_vias = BTreeSet::from([via]);
        for &id in &blockers {
            if self.pair.nets.contains(&id)
                || signals.contains(&id)
                || self.board.planes().values().any(|p| p.net() == Some(id))
            {
                return None;
            }
            let chains = chains(self.copper, id, self.search)?;
            let pads = chains
                .iter()
                .flat_map(|c| c.ends)
                .filter(|a| matches!(a, TraceAnchor::FootprintPad { .. }))
                .count();
            if pads != 2
                || chains.len() > 3
                || chains.iter().any(|c| {
                    !c.path.editable || c.ends.iter().any(|a| matches!(a, TraceAnchor::Junction(_)))
                })
            {
                return None;
            }
        }
        let mut target = blockers.clone();
        target.insert(signals[other]);
        for (&id, c) in self.copper {
            if c.net().is_some_and(|n| target.contains(&n)) {
                if self.search.existing(id) {
                    return None;
                }
                if c.is_via() {
                    remove_vias.insert(id);
                } else {
                    remove_traces.insert(id);
                }
            }
        }
        // Keep all unaffected copper, including the opposite end of the
        // primary via pair. The ordinary copper command checks permissions.
        let via = AddVia {
            board: Some(board),
            position: site,
            net: Some(NetRef::Id(net)),
            start_layer: None,
            end_layer: None,
            drill_diameter: Some(drill),
            size: Some(diameter),
            exposure: None,
        };
        let trace = |start, end, layer, points| PlannedTrace {
            start,
            end,
            points,
            layer: Some(layer),
            width: Some(width),
            segment_widths: vec![],
            net: None,
        };
        let traces = vec![
            trace(
                endpoint(ends[0])?,
                CopperEndpoint::NewVia(0),
                self.span.layer,
                inner[1..].to_vec(),
            ),
            trace(
                CopperEndpoint::NewVia(0),
                endpoint(near.anchors[0])?,
                near.layer,
                vec![bend],
            ),
            trace(
                endpoint(loads[other].anchor)?,
                endpoint(far.anchors[1])?,
                far.layer,
                new_lead[1..new_lead.len() - 1].to_vec(),
            ),
        ];
        let report = SeriesAdjustment {
            nets: signals.map(|n| net_name(self.p, Some(n))),
            before_lengths_nm: old_lengths,
            lengths_nm: lengths,
            moved_via_nm: [pos, site],
            rerouted: blockers
                .iter()
                .map(|&n| net_name(self.p, Some(n)))
                .collect(),
        };
        let plan = CopperPlan {
            board,
            remove_traces,
            remove_vias,
            placements: vec![],
            planes: vec![],
            pad_apertures: BTreeMap::new(),
            pad_fanouts: vec![],
            bundles: vec![],
            vias_beside: vec![],
            vias: vec![via],
            traces,
            stitching: vec![],
        };
        Some(Proposal {
            plan,
            blockers,
            report,
            span,
        })
    }
}

pub(super) fn polish(
    search: &Search,
    editor: &mut ProjectEditor,
    board: BoardId,
    details: &mut RoutingCandidateDetails,
    after: &mut RoutingSnapshot,
) -> Result<(), RoutingError> {
    if !search.inferred() || !after.checks.complete || after.checks.unrouted != 0 {
        return Ok(());
    }
    let RoutingCandidateDetails::Builtin {
        request, routing, ..
    } = details
    else {
        return Ok(());
    };
    for (&pair, result) in request
        .pair_preferences
        .iter()
        .zip(&mut routing.pair_results)
    {
        let Some(span) = result.aligned_span.as_deref() else {
            continue;
        };
        if !search.has_time() {
            break;
        }
        let p = editor.project();
        let b = resolve_board(p, Some(board))?;
        let initial = region::copper(p, b)?;
        let layout = Layout {
            p,
            board: b,
            search,
            pair,
            span,
            request,
            copper: &initial,
        };
        let Some(Proposal {
            plan,
            blockers,
            report,
            span,
        }) = layout.proposal()
        else {
            continue;
        };
        let Some(reference) = request.return_path.as_ref() else {
            continue;
        };
        let before = reference.review(p, b)?.summary;
        let prior = editor.undo_stack().index();
        let removed = plan
            .remove_traces
            .union(&plan.remove_vias)
            .copied()
            .collect();
        let via_count = |c: &Copper| c.values().filter(|x| x.is_via()).count();
        let trial = || -> Result<Option<RoutingSnapshot>, RoutingError> {
            plan.run(editor)?;
            rebuild_connectivity(editor, board)?;
            if !blockers.is_empty() {
                let continuation = Autoroute {
                    nets: Some(blockers.iter().copied().map(NetRef::Id).collect()),
                    critical_nets: vec![],
                    pair_preferences: vec![],
                    return_path: None,
                    negotiated: false,
                    ..request.as_ref().clone()
                };
                editor.execute(continuation)?;
            }
            let updated = capture_routing_state(editor, board)?;
            let validation = RoutingValidation::compare_candidate(after, &updated);
            if !validation.acceptable
                || !validation.has_no_drawback()
                || updated.checks.unrouted != 0
            {
                return Ok(None);
            }
            let p = editor.project();
            let b = resolve_board(p, Some(board))?;
            let actual = region::copper(p, b)?;
            region::ensure_preserved_copper(&initial, &actual, &removed)?;
            if via_count(&actual) + 2 > via_count(&initial) {
                return Ok(None);
            }
            // Copper clearance alone does not detect a drill cutting
            // into a mask opening on its own net. Check every new via,
            // including those added while restoring the displaced signal.
            let data = BoardDrcData::new(p, board, &b.settings().drc_settings, true)
                .map_err(|e| crate::Error::InvalidArgument(e.to_string()))?;
            let assembly = AssemblyReview::inspect(&data)
                .map_err(|e| crate::Error::InvalidArgument(e.to_string()))?;
            if assembly.truncated
                || assembly
                    .drill_contacts
                    .iter()
                    .any(|c| !initial.contains_key(&c.via))
                || assembly
                    .invalid_spans
                    .iter()
                    .any(|id| !initial.contains_key(id))
            {
                return Ok(None);
            }
            let cost = reference.review(p, b)?.summary;
            if cost.changes_without_common_plane > before.changes_without_common_plane
                || cost.distant_changes > before.distant_changes
                || cost.penalty_nm.saturating_sub(before.penalty_nm) > pair.gap.to_nm() as u64 * 4
            {
                return Ok(None);
            }
            Ok(Some(updated))
        };
        // This is an optional shortcut. Refused or unrouteable proposals
        // leave the previously validated candidate unchanged.
        let outcome = trial();
        if matches!(&outcome,Err(RoutingError::Editor(e)) if e.rollback_failed()) {
            return outcome.map(|_| ());
        }
        if let Ok(Some(updated)) = outcome {
            *after = updated;
            result.aligned_span = Some(Box::new(span));
            result.series = Some(Box::new(report));
        } else {
            for _ in prior..editor.undo_stack().index() {
                editor.undo()?;
            }
            rebuild_connectivity(editor, board)?;
            let p = editor.project();
            region::ensure_preserved_copper(
                &initial,
                &region::copper(p, resolve_board(p, Some(board))?)?,
                &BTreeSet::new(),
            )?;
        }
    }
    Ok(())
}
