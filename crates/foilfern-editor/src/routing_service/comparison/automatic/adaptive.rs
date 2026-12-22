//! Infer a starting strategy from an unwired board with congested pad
//! rows and internal reference pours. Explicit requests, regional repairs
//! and existing inter-device traces keep their original settings.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::{
    BoardId, NetSignalId, Project,
    board::{Board, RoutingPreferences},
};
use foilfern_core::types::{Layer, Length, Point, PositiveLength};
use serde::Serialize;

use super::{AutomaticRouting, Pours};
use crate::commands::{
    Autoroute, NetRef, PadNeckDown, ReturnPathPreference, RoutingPairPreference, resolve_board,
};
use crate::routing_service::RoutingError;

#[derive(Debug, Serialize)]
pub struct InferredSettings {
    crowded_rows: usize,
    reference_net: String,
    reference_layers: Vec<String>,
    pairs: Vec<[String; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    neck_down_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_neck_length_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection_width_mm: Option<f64>,
}

#[derive(Clone, Copy)]
struct Land {
    position: Point,
    short: i64,
    size: Option<[i64; 2]>,
    nominal: i64,
    clearance: i64,
    net: NetSignalId,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Pressure {
    rows: usize,
    reach: i64,
}

/// Full-width copper cannot start between these fingers. A bounded
/// launch needs room to pass the end of the neighboring land before
/// the first normal-width cap. Actual copper is still checked exactly.
fn exit_length(pair: &[Land], pitch: i128, vertical: bool) -> i64 {
    let cross = usize::from(vertical);
    let mut length = 0;
    for (pad, neighbor) in [(pair[0], pair[1]), (pair[1], pair[0])] {
        let Some(size) = neighbor.size else {
            continue;
        };
        let space = pad
            .clearance
            .max(neighbor.clearance)
            .saturating_add(crate::commands::CLEARANCE_MARGIN.to_nm());
        let center = i128::from(size[cross]) + i128::from(pad.nominal) + 2 * i128::from(space);
        if pitch * 2 < center && size[1 - cross] > size[cross] {
            let end =
                (i128::from(size[1 - cross]) + i128::from(pad.nominal) + 1) / 2 + i128::from(space);
            length = length.max(end.min(1_500_000) as i64);
        }
    }
    length
}

/// Gap between adjacent lands versus one trace plus two clearances.
/// Three consecutive obstructed intervals constitute a congested row.
/// Counting only axis-aligned rows and the shorter pad dimension avoids
/// inferring pressure from a long pad oriented along the other axis.
fn rows(lands: &mut [Land], space: i64) -> Pressure {
    let mut pressure = Pressure::default();
    for vertical in [false, true] {
        let coordinates = |p: Point| if vertical { (p.x, p.y) } else { (p.y, p.x) };
        lands.sort_by_key(|p| coordinates(p.position));
        let mut run = 0usize;
        let mut length = 0;
        for pair in lands.windows(2) {
            let (line, a) = coordinates(pair[0].position);
            let (other, b) = coordinates(pair[1].position);
            let pitch = i128::from(b.to_nm()) - i128::from(a.to_nm());
            let lands = i128::from(pair[0].short) + i128::from(pair[1].short);
            if line == other
                && pitch > 0
                && pair[0].net != pair[1].net
                && 2 * pitch < lands + 2 * i128::from(space)
            {
                run += 1;
                length = length.max(exit_length(pair, pitch, vertical));
                if run == 3 {
                    pressure.rows += 1;
                }
                if run >= 3 {
                    pressure.reach = pressure.reach.max(length);
                }
            } else {
                run = 0;
                length = 0;
            }
        }
    }
    pressure
}

// A KiCad placement can contain coincident pad links, internal land
// connections or a retained thermal via. A trace between two parts or a
// routed branch takes the board out of the automatic placement path,
// unless its net is finished: a printed antenna with its feed or a fixed
// power path is an obstacle like any footprint copper.
fn placement(project: &Project, board: &Board) -> bool {
    let mut open: Vec<(NetSignalId, BTreeSet<TraceAnchor>)> = Vec::new();
    for seg in board.net_segments().values() {
        if seg.junctions().is_empty()
            && local_links(seg.traces().values().map(|trace| [trace.p1(), trace.p2()]))
        {
            continue;
        }
        let Some(net) = seg.net() else { continue };
        let anchors = seg
            .traces()
            .values()
            .flat_map(|trace| [trace.p1(), trace.p2()])
            .collect();
        open.push((net, anchors));
    }
    if open.is_empty() {
        return true;
    }
    // Every land of the net is reached by this one copper segment.
    board.devices().iter().all(|(id, device)| {
        let Ok(pads) = device.pads(project.library(), project.circuit()) else {
            return false;
        };
        pads.into_iter().all(|pad| {
            open.iter().all(|(net, anchors)| {
                pad.net() != Some(*net)
                    || anchors.contains(&TraceAnchor::FootprintPad {
                        device: id.0,
                        pad: pad.uuid(),
                    })
            })
        })
    })
}

fn local_links(links: impl Iterator<Item = [TraceAnchor; 2]>) -> bool {
    let mut owner = None;
    for link in links {
        let local = match link {
            [
                TraceAnchor::FootprintPad { device: a, .. },
                TraceAnchor::FootprintPad { device: b, .. },
            ] if a == b => a,
            [
                TraceAnchor::FootprintPad { device, .. },
                TraceAnchor::Via(_),
            ]
            | [
                TraceAnchor::Via(_),
                TraceAnchor::FootprintPad { device, .. },
            ] => device,
            _ => return false,
        };
        // A shared via can itself be the connection between two parts.
        if owner.replace(local).is_some_and(|id| id != local) {
            return false;
        }
    }
    true
}

/// Restrict inference to USB data pairs. Generic P/N, rail, LED and
/// connector names are ambiguous. Keep the hierarchical prefix intact.
fn companion(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    let leaf = upper.rsplit('/').next()?;
    for (plus, minus) in [("D+", "D-"), ("DP", "DM"), ("D_P", "D_N")] {
        if let Some(prefix) = leaf.strip_suffix(plus)
            && ((prefix.is_empty() && plus == "D+") || prefix.starts_with("USB"))
        {
            return Some(format!("{}{minus}", upper.strip_suffix(plus)?));
        }
    }
    None
}

pub(super) fn eligible(
    options: &AutomaticRouting,
    request: &Autoroute,
    project: &Project,
    board: &Board,
) -> bool {
    if !options.adapt
        || request.nets.is_some()
        || request.region.is_some()
        || request.layers.is_some()
        || !request.layer_cost_percent.is_empty()
        || !request.critical_nets.is_empty()
        || !request.pair_preferences.is_empty()
        || request.return_path.is_some()
        || request.trace_width.is_some()
        || request.neck_down.is_some()
        || !request.avoid_courtyards.is_empty()
        || !request.avoid_surface_courtyards.is_empty()
        || !request.avoid_plane_nets.is_empty()
        || options.plane_fanout == Some(false)
    {
        return false;
    }
    placement(project, board)
}

pub(super) fn configure(
    options: &mut AutomaticRouting,
    project: &Project,
    id: BoardId,
    request: &mut Autoroute,
) -> Result<Option<InferredSettings>, RoutingError> {
    let board = resolve_board(project, Some(id))?;
    if !eligible(options, request, project, board) {
        return Ok(None);
    }
    let pours = Pours::inspect(board);
    let mut grounds = BTreeMap::<NetSignalId, BTreeSet<Layer>>::new();
    for (&layer, &net) in &pours.large {
        if layer.is_inner()
            && project.circuit().net_signal(net).is_some_and(|s| {
                matches!(
                    s.name()
                        .as_str()
                        .trim_start_matches('/')
                        .to_ascii_uppercase()
                        .as_str(),
                    "GND" | "0V" | "VSS"
                )
            })
        {
            grounds.entry(net).or_default().insert(layer);
        }
    }
    if grounds.len() != 1 {
        return Ok(None);
    }
    let Some((ground, reference_layers)) = grounds.pop_first() else {
        return Ok(None);
    };
    let design = board.design_rules();
    let drc = &board.settings().drc_settings;
    let base = design.default_trace_width().to_nm();
    let spacing = drc.min_copper_copper_clearance().to_nm();
    let space = base.saturating_add(spacing.saturating_mul(2));
    let mut dense = 0;
    let mut reach = 0;
    let mut owners = BTreeMap::<NetSignalId, BTreeSet<_>>::new();
    let mut names = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for device in board.devices().values() {
        let mut lands = vec![];
        for pad in device
            .pads(project.library(), project.circuit())
            .map_err(crate::Error::from)?
        {
            let Some(net) = pad.net() else { continue };
            let Some(signal) = project.circuit().net_signal(net) else {
                continue;
            };
            let key = signal.name().as_str().to_ascii_uppercase();
            if names
                .insert(key.clone(), net)
                .is_some_and(|prev| prev != net)
            {
                ambiguous.insert(key);
            }
            owners.entry(net).or_default().insert(device.component());
            let pad_data = pad.properties();
            if !pad_data.is_tht() {
                let (w, h) = (pad_data.width().to_nm(), pad_data.height().to_nm());
                let class = project.circuit().net_class(signal.net_class());
                lands.push(Land {
                    size: match pad.rotation().to_micro_deg().rem_euclid(180_000_000) {
                        0 => Some([w, h]),
                        90_000_000 => Some([h, w]),
                        _ => None,
                    },
                    nominal: class
                        .and_then(|c| c.default_trace_width())
                        .map_or(base, |v| v.to_nm()),
                    clearance: class.map_or(spacing, |c| {
                        spacing.max(c.min_copper_copper_clearance().to_nm())
                    }),
                    net,
                    position: pad.position(),
                    short: w.min(h),
                });
            }
        }
        let pressure = rows(&mut lands, space);
        dense += pressure.rows;
        reach = reach.max(pressure.reach);
    }
    if dense == 0 {
        return Ok(None);
    }
    let prefs = RoutingPreferences::read(project, board).map_err(crate::Error::from)?;
    let mut pairs = Vec::new();
    let mut selected = BTreeSet::new();
    for (name, &a) in &names {
        let Some(mate) = companion(name) else {
            continue;
        };
        let Some(&b) = names.get(&mate) else { continue };
        if ambiguous.contains(name)
            || ambiguous.contains(&mate)
            || owners[&a].len() < 2
            || owners[&b].len() < 2
            || owners[&a].is_disjoint(&owners[&b])
        {
            continue;
        }
        let (Some(first), Some(second)) = (
            project.circuit().net_signal(a),
            project.circuit().net_signal(b),
        ) else {
            continue;
        };
        if first.net_class() != second.net_class() {
            continue;
        }
        let class = project.circuit().net_class(first.net_class());
        let width = class
            .and_then(|c| c.default_trace_width())
            .unwrap_or_else(|| design.default_trace_width());
        let minimum = class.map_or(spacing, |c| {
            spacing.max(c.min_copper_copper_clearance().to_nm())
        });
        let target = prefs
            .pair_gaps
            .get(&first.net_class())
            .copied()
            .unwrap_or(width);
        let gap = PositiveLength::new(Length::new(target.to_nm().max(minimum)))
            .map_err(crate::Error::from)?;
        request
            .pair_preferences
            .push(RoutingPairPreference { nets: [a, b], gap });
        selected.extend([a, b]);
        pairs.push([first, second].map(|s| s.name().to_string()));
    }
    let drill = request
        .via_drill
        .unwrap_or_else(|| design.default_via_drill_diameter());
    let floor = drc.min_copper_width().to_nm();
    if floor > 0 && floor < base {
        let width = PositiveLength::new(Length::new(floor.max(base - base / 4)))
            .map_err(crate::Error::from)?;
        let max_length = PositiveLength::new(Length::new(
            drill.to_nm().saturating_mul(5).max(reach).min(1_500_000),
        ))
        .map_err(crate::Error::from)?;
        request.neck_down = Some(PadNeckDown { width, max_length });
    }
    if !selected.is_empty() {
        request.critical_nets = selected.iter().copied().map(NetRef::Id).collect();
        request.pair_detours.get_or_insert(false);
        request.return_path = Some(Box::new(ReturnPathPreference {
            reference_net: ground,
            reference_layers: reference_layers.clone(),
            signal_nets: selected,
            contact_radius: PositiveLength::new(Length::new(1_500_000))
                .map_err(crate::Error::from)?,
            full_width: true,
            guide: Some(true),
        }));
    }
    request.negotiated = true;
    request.via_cost.get_or_insert(Length::new(3_000_000));
    let mut layers = board.copper_layers().into_iter().collect::<Vec<_>>();
    layers.sort_by_key(|l| l.copper_number());
    request.layers = Some(layers);
    options.plane_fanout = Some(true);
    Ok(Some(InferredSettings {
        crowded_rows: dense,
        reference_net: crate::commands::net_name(project, Some(ground)),
        reference_layers: reference_layers.iter().map(|l| l.id().to_owned()).collect(),
        pairs,
        neck_down_mm: request.neck_down.map(|n| n.width.to_mm()),
        max_neck_length_mm: request.neck_down.map(|n| n.max_length.to_mm()),
        connection_width_mm: prefs.connection_width.map(|w| w.to_mm()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use foilfern_core::types::Uuid;
    #[test]
    fn sharing_a_via_between_packages_is_routed_copper() {
        let pad = |device| TraceAnchor::FootprintPad {
            device,
            pad: Uuid::new_random(),
        };
        let first = Uuid::new_random();
        let other = Uuid::new_random();
        let via = TraceAnchor::Via(Uuid::new_random());
        assert!(local_links(
            [[pad(first), via], [via, pad(first)]].into_iter()
        ));
        assert!(!local_links(
            [[via, pad(other)], [pad(first), via]].into_iter()
        ));
        assert!(!local_links([[pad(first), pad(other)]].into_iter()));
        assert!(!local_links(
            [[via, TraceAnchor::Via(Uuid::new_random())]].into_iter()
        ));
    }

    #[test]
    fn usb_detection_does_not_promote_supply_and_generic_pairs() {
        for (name, expected) in [
            ("D+", "D-"),
            ("USB_DP", "USB_DM"),
            ("/I/O/usb1_d+", "/I/O/USB1_D-"),
            ("USBD_P", "USBD_N"),
        ] {
            assert_eq!(companion(name).as_deref(), Some(expected));
        }
        for name in ["D-", "DP", "LED+", "V+", "AUX_P", "/USB/CAN_P", "USB_VBUS+"] {
            assert!(companion(name).is_none());
        }
    }
    #[test]
    fn pressure_is_geometric_and_rows_require_distinct_neighbors() {
        for vertical in [false, true] {
            let mut pads: Vec<_> = (0..4)
                .map(|i| {
                    let p = i * 500_000;
                    Land {
                        position: if vertical {
                            Point::from_nm(0, p)
                        } else {
                            Point::from_nm(p, 0)
                        },
                        short: 250_000,
                        size: Some(if vertical {
                            [1_900_000, 250_000]
                        } else {
                            [250_000, 1_900_000]
                        }),
                        nominal: 300_000,
                        clearance: 127_000,
                        net: NetSignalId(Uuid::new_random()),
                    }
                })
                .collect();
            assert_eq!(rows(&mut pads, 250_000), Pressure::default());
            assert_eq!(rows(&mut pads, 500_000), Pressure { rows: 1, reach: 0 });
            pads[1].nominal = 500_000;
            assert_eq!(
                rows(&mut pads, 500_000),
                Pressure {
                    rows: 1,
                    reach: 1_337_000
                }
            );
            pads[0].size = Some([4_000_000; 2]);
            pads[2].size = Some(if vertical {
                [5_000_000, 250_000]
            } else {
                [250_000, 5_000_000]
            });
            assert_eq!(rows(&mut pads, 500_000).reach, 1_500_000);
            pads[3].net = pads[2].net;
            assert_eq!(rows(&mut pads, 500_000), Pressure::default());
        }
    }
}
