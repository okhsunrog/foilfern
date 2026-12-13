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
    let mut bridge = None;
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
            [a, b] if a.1 != b.1 && bridge.is_none() => bridge = Some((key, [*a, *b])),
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
    let mut starts = Vec::new();
    if let Some((key, pins)) = bridge {
        for (pin, net) in pins {
            if let Some(target) = root_pins.get(net.as_str()) {
                starts.push(vec![anchor(key, pin, target, AnchorStyle::Inline)]);
            }
            targets.insert(net.as_str(), format!("{key}.{pin}"));
        }
        if starts.is_empty() {
            return Err(ToolError::invalid(format!(
                "No signal connects {key} to {root}."
            )));
        }
    } else {
        starts.push(Vec::new());
    }
    let mut branches = Vec::new();
    for (key, pin, net) in leaves {
        let target = targets.get(net.as_str()).ok_or_else(|| {
            ToolError::invalid(format!("No path from {key}.{pin} on {net} to {root}."))
        })?;
        let bank = nets[net.as_str()].len() > 2 && root_counts.get(net.as_str()) == Some(&1);
        let across = bank || root_pins.get(net.as_str()) != Some(target);
        branches.push(anchor(
            key,
            pin,
            target,
            if across {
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
            && (root_counts.get(net).is_some_and(|count| *count > 1)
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
            .any(|a| a.orientation == Some(AnchorStyle::Across))
        {
            plans.push(Plan {
                anchors,
                flip: true,
            });
        }
    }
    Ok(plans)
}
