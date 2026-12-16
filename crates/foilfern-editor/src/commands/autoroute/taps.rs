//! Via contacts for isolated pieces of a refilled plane. The routing
//! service compares fully rebuilt boards before accepting these edits.

use super::*;
use crate::ProjectEditor;
use foilfern_autoroute::{FilledRegion, plane_taps};

pub(crate) fn reconnect_planes(
    editor: &mut ProjectEditor,
    board: BoardId,
    nets: &BTreeSet<NetSignalId>,
    request: &Autoroute,
    inner_only: bool,
) -> Result<(usize, usize)> {
    let project = editor.project();
    let b = resolve::board(project, Some(board))?;
    if request.region.is_some()
        || !b.copper_layers().iter().any(|l| l.is_inner())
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
