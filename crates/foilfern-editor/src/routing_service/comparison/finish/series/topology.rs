//! Resolve two neighboring series resistors and the two signal paths
//! continuing to the same load. Reject ambiguous topologies and old copper.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct SeriesPart {
    pub pads: [Point; 2],
    pub anchors: [TraceAnchor; 2],
    pub signal: NetSignalId,
    pub size: [i64; 2],
    pub layer: Layer,
}

pub(super) fn parts(p: &Project, board: &Board, nets: [NetSignalId; 2]) -> Option<[SeriesPart; 2]> {
    let mut found = [None; 2];
    for dev in board.devices().values() {
        let c = p.circuit().component_instance(dev.component())?;
        let Some(number) = c.name().as_str().strip_prefix('R') else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|n| n.is_ascii_digit()) {
            continue;
        }
        let pads = dev.pads(p.library(), p.circuit()).ok()?;
        let [a, b] = pads.as_slice() else {
            continue;
        };
        for [input, output] in [[a, b], [b, a]] {
            let Some(i) = nets.iter().position(|&n| Some(n) == input.net()) else {
                continue;
            };
            if found[i].is_some() || input.properties().is_tht() || output.properties().is_tht() {
                return None;
            }
            let layer = [Layer::TOP_COPPER, Layer::BOT_COPPER]
                .into_iter()
                .find(|&l| input.is_on_layer(l) && output.is_on_layer(l))?;
            let mut size = [
                input.properties().width().to_nm(),
                input.properties().height().to_nm(),
            ];
            match input.rotation().to_micro_deg().rem_euclid(180_000_000) {
                0 => {}
                90_000_000 => size.reverse(),
                _ => return None,
            }
            let signal = output.net()?;
            if nets.contains(&signal) {
                return None;
            }
            found[i] = Some(SeriesPart {
                pads: [input.position(), output.position()],
                anchors: [input.trace_anchor(), output.trace_anchor()],
                signal,
                size,
                layer,
            });
        }
    }
    let [a, b] = found;
    let (a, b) = (a?, b?);
    if a.size != b.size || a.layer != b.layer || a.signal == b.signal {
        return None;
    }
    Some([a, b])
}

pub(super) struct Load {
    pub anchor: TraceAnchor,
    pub pin: Point,
    pub chains: Vec<Chain>,
    pub length: i64,
    pub device: Uuid,
}

pub(super) fn load(
    net: NetSignalId,
    part: SeriesPart,
    copper: &Copper,
    search: &Search,
) -> Option<Load> {
    let chains = chains(copper, net, search)?;
    let mut load = None;
    let mut resistor = 0;
    let mut length = 0_i64;
    let mut vias = BTreeMap::<Uuid, usize>::new();
    for c in &chains {
        if !c.path.editable {
            return None;
        }
        length = length.checked_add(distance(&c.path.points))?;
        for (i, &a) in c.ends.iter().enumerate() {
            if a == part.anchors[1] {
                resistor += 1;
            } else if let TraceAnchor::Via(id) = a {
                if search.existing(id) {
                    return None;
                }
                *vias.entry(id).or_default() += 1;
            } else if let TraceAnchor::FootprintPad { device, .. } = a {
                if load.is_some() || c.path.layer != part.layer {
                    return None;
                }
                let pos = if i == 0 {
                    *c.path.points.first()?
                } else {
                    *c.path.points.last()?
                };
                load = Some((a, pos, device));
            } else {
                return None;
            }
        }
    }
    let (anchor, pin, device) = load?;
    if resistor != 1
        || !matches!(vias.len(), 0 | 2)
        || vias.values().any(|&count| count != 2)
        || chains.len() != vias.len() + 1
    {
        return None;
    }
    Some(Load {
        anchor,
        pin,
        chains,
        length,
        device,
    })
}

pub(super) fn blockers(
    copper: &Copper,
    problem: &foilfern_autoroute::RoutingProblem,
    primary: &Chain,
    tail: [Point; 3],
    diameter: i64,
    skip: NetSignalId,
) -> Option<BTreeSet<NetSignalId>> {
    let rules = &problem.rules;
    let mut blocked = BTreeSet::new();
    for item in copper.values() {
        let Some(net) = item.net() else {
            continue;
        };
        if net == skip || net.0 == primary.path.net {
            continue;
        }
        let Some((trace, ends)) = item.trace() else {
            continue;
        };
        let space = rules
            .guarded(
                rules
                    .clearance_of(&net.0)
                    .max(rules.clearance_of(&primary.path.net)),
            )
            .to_nm();
        let hits = |a, b, w| {
            foilfern_autoroute::segment_clearance([a, b], ends).to_nm()
                < space + (trace.width().to_nm() + w + 1) / 2
        };
        if hits(tail[2], tail[2], diameter)
            || (trace.layer() == primary.path.layer
                && tail
                    .windows(2)
                    .any(|p| hits(p[0], p[1], primary.path.width.to_nm())))
        {
            blocked.insert(net);
            if blocked.len() > 1 || rules.critical_nets.contains(&net.0) {
                return None;
            }
        }
    }
    Some(blocked)
}
