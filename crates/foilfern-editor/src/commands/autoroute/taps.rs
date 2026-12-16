//! Via contacts for isolated pieces of a refilled plane. The routing
//! service compares fully rebuilt boards before accepting these edits.

use super::*;
use crate::ProjectEditor;
use foilfern_autoroute::{FilledRegion, PlaneTap, plane_taps, plane_taps_for};

pub(crate) fn reconnect_planes(
    editor: &mut ProjectEditor,
    board: BoardId,
    nets: &BTreeSet<NetSignalId>,
    request: &Autoroute,
    inner_only: bool,
) -> Result<(usize, usize)> {
    let project = editor.project();
    let b = resolve::board(project, Some(board))?;
    // Refill passes on a two-layer board also tap the opposite surface
    // pour: an SMD land boxed in by signal leads reaches it through a via.
    if request.region.is_some()
        || (inner_only && !b.copper_layers().iter().any(|l| l.is_inner()))
        || request.layers.as_ref().is_some_and(|ls| ls.len() < 2)
    {
        return Ok((0, 0));
    }
    let mut regions = vec![];
    for (&id, plane) in b.planes() {
        // Surface fills can be split by signal escape. In the early
        // alternative require a connection to an internal layer instead.
        if inner_only && !plane.layer().is_inner() {
            continue;
        }
        let Some(net) = plane.net().filter(|n| nets.contains(n)) else {
            continue;
        };
        for fragment in b.derived().fragments_of(id) {
            regions.push(FilledRegion {
                net: net.0,
                layer: plane.layer(),
                outline: polygon_points(fragment),
            });
        }
    }
    if regions.is_empty() {
        return Ok((0, 0));
    }
    let extracted = extract_problem(project, board, request, Some(nets))?;
    let taps = plane_taps(&extracted.problem, &regions)?;
    place_taps(editor, board, &extracted, taps)
}

/// Before routing a two-layer board, give SMD lands of the pour `nets` that
/// sit between lands of other nets of the same footprint (the GND pin of an
/// ESD array between D+ and D-) a via into the opposite pour of their net.
/// Signal leads would otherwise box them in and cut them off the pour.
pub(crate) fn fanout_boxed_lands(
    editor: &mut ProjectEditor,
    board: BoardId,
    nets: &BTreeSet<NetSignalId>,
    request: &Autoroute,
) -> Result<(usize, usize)> {
    let project = editor.project();
    let b = resolve::board(project, Some(board))?;
    if nets.is_empty()
        || request.region.is_some()
        || b.copper_layers().iter().any(|l| l.is_inner())
        || request.layers.as_ref().is_some_and(|ls| ls.len() < 2)
    {
        return Ok((0, 0));
    }
    let extracted = extract_problem(project, board, request, Some(nets))?;
    let mut taps = Vec::new();
    for layer in [Layer::TOP_COPPER, Layer::BOT_COPPER] {
        let boxed = boxed_lands(project, b, &extracted, nets, layer)?;
        if boxed.is_empty() {
            continue;
        }
        // Only pours on the other side: the land must not count as joined
        // through the pour it is about to be cut off from.
        let mut regions = vec![];
        for (&id, plane) in b.planes() {
            let Some(net) = plane.net().filter(|n| nets.contains(n)) else {
                continue;
            };
            if plane.layer() == layer {
                continue;
            }
            for fragment in b.derived().fragments_of(id) {
                regions.push(FilledRegion {
                    net: net.0,
                    layer: plane.layer(),
                    outline: polygon_points(fragment),
                });
            }
        }
        taps.extend(plane_taps_for(&extracted.problem, &regions, Some(&boxed))?);
    }
    place_taps(editor, board, &extracted, taps)
}

/// Single-layer lands of `nets` on `layer` with at least two lands of other
/// nets of the same footprint within 1.3 mm, centre to centre.
fn boxed_lands(
    project: &Project,
    board: &Board,
    extracted: &ExtractedProblem,
    nets: &BTreeSet<NetSignalId>,
    layer: Layer,
) -> Result<BTreeSet<foilfern_autoroute::TerminalId>> {
    const NEIGHBOUR: i64 = 1_300_000;
    let mut boxed = BTreeSet::new();
    for (i, terminal) in extracted.problem.terminals.iter().enumerate() {
        if !nets.contains(&NetSignalId(terminal.net)) {
            continue;
        }
        let single = matches!(&terminal.layers, foilfern_autoroute::LayerScope::Only(ls) if ls.as_slice() == [layer]);
        let TraceAnchor::FootprintPad { device, pad } = extracted.terminal_anchors[i] else {
            continue;
        };
        if !single {
            continue;
        }
        let Some(footprint) = board.device(ComponentInstanceId(device)) else {
            continue;
        };
        let pads = footprint.pads(project.library(), project.circuit())?;
        let Some(own) = pads.iter().find(|view| view.uuid() == pad) else {
            continue;
        };
        let at = own.position();
        let neighbours = pads
            .iter()
            .filter(|view| {
                view.uuid() != pad
                    && view.net().is_some_and(|net| net.0 != terminal.net)
                    && (view.position() - at).length().to_nm() <= NEIGHBOUR
            })
            .count();
        if neighbours >= 2 {
            boxed.insert(foilfern_autoroute::TerminalId(i));
        }
    }
    Ok(boxed)
}

fn place_taps(
    editor: &mut ProjectEditor,
    board: BoardId,
    extracted: &ExtractedProblem,
    taps: Vec<PlaneTap>,
) -> Result<(usize, usize)> {
    if taps.is_empty() {
        return Ok((0, 0));
    }
    editor.execute_atomic(tr!("Autorouter", "Reconnect copper planes"), |tx| {
        let mut leads = vec![];
        let vias = taps.len();
        for tap in taps {
            let net = NetSignalId(tap.net);
            let (drill, size) = extracted.via_sizes.get(&net).copied().unwrap_or_default();
            let via = Via::new(
                Uuid::new_random(),
                Layer::TOP_COPPER,
                Layer::BOT_COPPER,
                tap.position,
                drill,
                size,
                MaskConfig::Off,
            )
            .map_err(|e| Error::InvalidArgument(e.to_string()))?;
            let added = add_via_connected(tx, board, via, Some(net))?;
            if let Some(lead) = tap.lead {
                leads.push((net, lead, added.via));
            }
        }
        let mut traces = 0;
        for (net, lead, via) in leads {
            let start = match extracted.terminal_anchors[lead.from.0] {
                TraceAnchor::FootprintPad { device, pad } => TraceEndpoint::FootprintPad {
                    component: ComponentInstanceId(device),
                    pad,
                },
                TraceAnchor::Pad(uuid) => TraceEndpoint::BoardPad(uuid),
                TraceAnchor::Via(uuid) => TraceEndpoint::Via(uuid),
                TraceAnchor::Junction(uuid) => TraceEndpoint::Junction(uuid),
            };
            let result = tx.run(AddTrace {
                board: Some(board),
                start,
                end: TraceEndpoint::Via(via),
                points: lead.elbow.into_iter().collect(),
                layer: Some(lead.layer),
                width: Some(lead.width),
                net: Some(NetRef::Id(net)),
            })?;
            traces += result.traces.len();
        }
        Ok((traces, vias))
    })
}
