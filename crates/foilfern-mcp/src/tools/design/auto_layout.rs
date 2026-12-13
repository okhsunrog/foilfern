//! Infer local schematic connections around one fixed symbol, then compare
//! detached layouts using the same measurements as schematic review.

use std::collections::BTreeMap;

use super::{AnchorStyle, DesignDocument, LocalWireGroup, PinAnchor, ToolError, ToolResult};

#[derive(Debug, Default, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(super) struct Score {
    pub blockers: usize,
    pub defects: usize,
    pub overlaps: usize,
    pub crossings: usize,
    pub wire_um: u64,
    pub bends: usize,
    pub off_grid_anchors: usize,
}

pub(super) struct Plan {
    pub anchors: Vec<PinAnchor>,
    pub flip: bool,
}

fn anchor(component: &str, pin: &str, target: &str, orientation: AnchorStyle) -> PinAnchor {
    PinAnchor {
        component: component.into(),
        pin: pin.into(),
        target: target.into(),
        distance: None,
        wire: true,
        orientation: Some(orientation),
        side: None,
    }
}

pub(super) fn infer(doc: &mut DesignDocument) -> ToolResult<Vec<Plan>> {
    if doc.schematic.is_none()
        || doc.board_layout.is_some()
        || doc.block.is_some()
        || !doc.anchors.is_empty()
        || !doc.wire_groups.is_empty()
    {
        return Err(ToolError::invalid(
            "auto_layout requires a schematic without board_layout, block, anchors or wire_groups.",
        ));
    }
    let parts = &doc.add_components;
    let mut fixed = parts.iter().filter(|(_, part)| part.position.is_some());
    let Some((root, ic)) = fixed.next().filter(|_| parts.len() >= 2) else {
        return Err(ToolError::invalid(
            "auto_layout needs one fixed symbol and at least one support part in add_components.",
        ));
    };
    if fixed.next().is_some()
        || parts
            .values()
            .any(|part| part.assign_only || (part.position.is_none() && part.rotation.is_some()))
    {
        return Err(ToolError::invalid(
            "For auto_layout give only the fixed symbol a position or rotation and omit assign_only.",
        ));
    }

    // A series part spans two local nets. Shunt parts have one local net
    // and optionally GND. Never guess a rail from a designator or value.
    let mut bridges = Vec::new();
    let mut leaves = Vec::new();
    let mut nets: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (key, part) in parts {
        let mut local = Vec::new();
        for (pin, net) in &part.connections {
            nets.entry(net).or_default().push(format!("{key}.{pin}"));
            if net != "GND" {
                local.push((pin, net));
            }
        }
        if key == root {
            continue;
        }
        match local.as_slice() {
            [(pin, net)] => leaves.push((key, *pin, *net)),
            [a, b] if a.1 != b.1 => bridges.push((key, [*a, *b])),
            _ => {
                return Err(ToolError::invalid(format!(
                    "Cannot infer a unique support chain at {key}. Use explicit anchors and wire_groups."
                )));
            }
        }
    }

    let mut root_pins = BTreeMap::new();
    let mut root_counts = BTreeMap::new();
    for (pin, net) in &ic.connections {
        *root_counts.entry(net.as_str()).or_insert(0usize) += 1;
        root_pins
            .entry(net.as_str())
            .or_insert_with(|| format!("{root}.{pin}"));
    }
    let mut targets = root_pins.clone();
    // Independent series branches share only the fixed component and GND.
    // Prefer the less populated net (e.g. the switch node, not feedback)
    // for all branches, then try the opposite ends together. This keeps
    // the candidate count bounded without changing single-part tie order.
    let multiple = bridges.len() > 1;
    let mut primary = Vec::new();
    let mut alternate = Vec::new();
    let mut reversible = false;
    for (key, mut pins) in bridges {
        if multiple && nets[pins[0].1.as_str()].len() > nets[pins[1].1.as_str()].len() {
            pins.swap(0, 1);
        }
        let mut choices = Vec::new();
        for (pin, net) in pins {
            if targets.get(net.as_str()) != root_pins.get(net.as_str()) {
                return Err(ToolError::invalid(format!(
                    "Series parts share {net} at {key}. Use explicit anchors and wire_groups."
                )));
            }
            if let Some(target) = root_pins.get(net.as_str()) {
                choices.push(anchor(key, pin, target, AnchorStyle::Inline));
            }
            targets.insert(net.as_str(), format!("{key}.{pin}"));
        }
        let Some(first) = choices.first() else {
            return Err(ToolError::invalid(format!(
                "No signal connects {key} to {root}."
            )));
        };
        primary.push(first.clone());
        reversible |= choices.len() == 2;
        alternate.push(choices.get(1).unwrap_or(first).clone());
    }
    let mut starts = vec![primary];
    if reversible {
        starts.push(alternate);
    }
    let mut branches = Vec::new();
    for (key, pin, net) in leaves {
        let target = targets.get(net.as_str()).ok_or_else(|| {
            ToolError::invalid(format!("No path from {key}.{pin} on {net} to {root}."))
        })?;
        let bank = nets[net.as_str()].len() > 2 && root_counts.get(net.as_str()) == Some(&1);
        let series = root_pins.get(net.as_str()) != Some(target);
        let row = multiple && !series && nets[net.as_str()].len() == 2;
        let across = bank || series;
        branches.push(anchor(
            key,
            pin,
            target,
            if row {
                AnchorStyle::Row
            } else if multiple
                && series
                && nets[net.as_str()].len() == 3
                && root_counts.contains_key(net.as_str())
            {
                // Leave the feedback channel free between adjacent inductors.
                AnchorStyle::Inline
            } else if across {
                AnchorStyle::Across
            } else {
                AnchorStyle::Inline
            },
        ));
    }
    for (net, pins) in nets {
        if !doc.add_nets.iter().any(|name| name == net) {
            doc.add_nets.push(net.into());
        }
        // Direct connections and banks are drawn by the anchors themselves.
        // Feedback and branches on series parts need a single routed group.
        if net != "GND"
            && pins.len() > 1
            && (multiple && root_pins.contains_key(net) && pins.len() == 2
                || root_counts.get(net).is_some_and(|count| *count > 1)
                || (targets.get(net) != root_pins.get(net)
                    && (root_pins.contains_key(net) || pins.len() > 2)))
        {
            doc.wire_groups.push(LocalWireGroup {
                net: net.into(),
                pins: Some(pins),
                paths: None,
                label: None,
            });
        }
    }
    let mut plans = Vec::new();
    for mut anchors in starts {
        anchors.extend_from_slice(&branches);
        plans.push(Plan {
            anchors: anchors.clone(),
            flip: false,
        });
        if branches
            .iter()
            .any(|a| matches!(a.orientation, Some(AnchorStyle::Across | AnchorStyle::Row)))
        {
            plans.push(Plan {
                anchors,
                flip: true,
            });
        }
    }
    Ok(plans)
}

/// Sort direct shunts by physical pin order, independently of document
/// keys. The pin nearest the row turns first so the bends do not cross.
pub(super) fn support_rows<'a>(
    p: &super::Project,
    page: super::SchematicId,
    bindings: &BTreeMap<&str, super::ComponentInstanceId>,
    anchors: &'a [PinAnchor],
    flip: bool,
) -> ToolResult<BTreeMap<&'a str, (super::Length, super::Length)>> {
    use super::{Angle, Length};
    let mut edges = BTreeMap::<_, Vec<_>>::new();
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    let grid = i128::from(sheet.grid_interval().to_nm());
    for a in anchors
        .iter()
        .filter(|a| a.orientation == Some(AnchorStyle::Row))
    {
        let target = super::placed_pin(p, page, bindings, &a.target)?;
        let pins = sheet.symbols()[&target.symbol].pins(p.view())?;
        let pin = pins
            .into_iter()
            .find(|pin| pin.uuid() == target.pin)
            .ok_or_else(|| ToolError::internal("Target pin is missing."))?;
        let rotation = pin.rotation().mapped_to_0_360deg();
        let pos = pin.position();
        let axis = if rotation == Angle::DEG0 || rotation == Angle::DEG180 {
            i128::from(pos.y.to_nm())
        } else {
            -i128::from(pos.x.to_nm())
        };
        edges
            .entry(rotation.to_micro_deg())
            .or_default()
            .push((if flip { -axis } else { axis }, a.target.as_str()));
    }
    let mut rows = BTreeMap::new();
    for pins in edges.values_mut() {
        pins.sort_unstable();
        let edge = pins[0].0;
        for (i, &(along, name)) in pins.iter().enumerate() {
            // Reserve four grid steps for the first label and each part
            // with its fields. Leave two steps for the perpendicular bend.
            let distance = grid * 4 * (i as i128 + 1);
            let offset = along - edge + grid * 2;
            if distance.max(offset) > 1_000_000_000 {
                return Err(ToolError::invalid(
                    "Support row exceeds the 1 m placement limit.",
                ));
            }
            rows.insert(
                name,
                (Length::new(distance as i64), Length::new(offset as i64)),
            );
        }
    }
    Ok(rows)
}
