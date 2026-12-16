//! Infer local schematic connections around one fixed symbol, then compare
//! detached layouts using the same measurements as schematic review.

use std::collections::{BTreeMap, BTreeSet};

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
    pub finish_pair: bool,
}

/// Parts without a unique support role, such as connectors. They keep the
/// ordinary automatic placement and labeled stubs.
fn peripheral(key: &str, root: &str, part: &super::NewComponent) -> bool {
    if key == root {
        return false;
    }
    let local: BTreeSet<_> = part
        .connections
        .values()
        .filter(|net| *net != "GND")
        .collect();
    let signals = part
        .connections
        .values()
        .filter(|net| *net != "GND")
        .count();
    local.is_empty() || local.len() > 2 || signals != local.len()
}

fn anchor(component: &str, pin: &str, target: &str, orientation: AnchorStyle) -> PinAnchor {
    PinAnchor {
        component: component.into(),
        pin: pin.into(),
        target: target.into(),
        bank_targets: vec![],
        distance: None,
        wire: true,
        orientation: Some(orientation),
        side: None,
        flexible: true,
    }
}

impl Score {
    pub fn clean(&self) -> bool {
        self.blockers == 0 && self.defects == 0 && self.overlaps == 0 && self.crossings == 0
    }
}

// Exhaust all combinations of up to four independent directions, trying
// the fewest changes first. For larger sets, cap the search at 16 choices
// including the original all-reversed fallback.
fn reversals(n: usize) -> Vec<Vec<usize>> {
    if n <= 4 {
        let mut masks = (0..1usize << n).collect::<Vec<_>>();
        masks.sort_by_key(|mask| mask.count_ones());
        return masks
            .into_iter()
            .map(|mask| (0..n).filter(|i| mask & (1 << i) != 0).collect())
            .collect();
    }
    std::iter::once(Vec::new())
        .chain((0..n.min(14)).map(|i| vec![i]))
        .chain(std::iter::once((0..n).collect()))
        .collect()
}

/// Also returns the parts drawn with labels. `labeled` names support
/// parts that failed placement in an earlier inference.
pub(super) fn infer(
    doc: &mut DesignDocument,
    labeled: &BTreeSet<String>,
) -> ToolResult<(impl Iterator<Item = Plan> + use<>, Vec<String>)> {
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
    // Other parts are drawn with labels and do not join local wiring.
    let peripherals: Vec<String> = parts
        .iter()
        .filter(|(key, part)| peripheral(key, root, part) && !labeled.contains(*key))
        .map(|(key, _)| key.clone())
        .collect();
    let mut bridges = Vec::new();
    let mut leaves = Vec::new();
    let mut nets: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (key, part) in parts
        .iter()
        .filter(|(key, _)| !peripherals.contains(key) && !labeled.contains(*key))
    {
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
    // A series part is not automatically a valid attachment point
    // for other parts on a shared IC rail. An isolated two-ended
    // branch with one load at either fixed pin (a crystal) is distinct.
    let mut used_by_bridge = BTreeSet::new();
    let mut targets = root_pins.clone();
    // Independent series branches share only the fixed component and GND.
    // Prefer the less populated net (e.g. the switch node, not feedback)
    // without changing single-part tie order.
    let multiple = bridges.len() > 1;
    let mut primary = Vec::new();
    let mut alternate = Vec::new();

    for (key, mut pins) in bridges {
        if multiple && nets[pins[0].1.as_str()].len() > nets[pins[1].1.as_str()].len() {
            pins.swap(0, 1);
        }
        let between_root_pins = pins
            .iter()
            .all(|(_, net)| root_pins.contains_key(net.as_str()));
        let loaded_pair = between_root_pins
            && pins.iter().all(|(_, net)| {
                root_counts.get(net.as_str()) == Some(&1)
                    && nets[net.as_str()].len() == 3
                    && leaves.iter().filter(|(_, _, n)| *n == *net).count() == 1
            });
        if between_root_pins && !loaded_pair {
            return Err(ToolError::invalid(format!(
                "{key} spans two fixed nets {} and {} on {root}. Use explicit anchors and wire_groups, or position all parts and use schematic_tidy.",
                pins[0].1, pins[1].1
            )));
        }
        let mut choices = Vec::new();
        for (pin, net) in pins {
            if !used_by_bridge.insert(net.as_str()) {
                return Err(ToolError::invalid(format!(
                    "Series parts share {net} at {key}. Use explicit anchors and wire_groups."
                )));
            }
            if let Some(target) = root_pins.get(net.as_str()) {
                choices.push(anchor(
                    key,
                    pin,
                    target,
                    if multiple {
                        AnchorStyle::Series
                    } else {
                        AnchorStyle::Inline
                    },
                ));
            }
            if loaded_pair || !root_pins.contains_key(net.as_str()) {
                targets.insert(net.as_str(), format!("{key}.{pin}"));
            }
        }
        let mut choices = choices.into_iter();
        let Some(first) = choices.next() else {
            return Err(ToolError::invalid(format!(
                "No signal connects {key} to {root}."
            )));
        };
        primary.push(first);
        if let Some(other) = choices.next() {
            alternate.push((primary.len() - 1, other));
        }
    }
    let mut branches = Vec::new();
    for (key, pin, net) in leaves {
        let target = targets.get(net.as_str()).ok_or_else(|| {
            ToolError::invalid(format!("No path from {key}.{pin} on {net} to {root}."))
        })?;
        let bank = nets[net.as_str()].len() > 2 && root_pins.contains_key(net.as_str());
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
                AnchorStyle::Series
            } else if across {
                AnchorStyle::Across
            } else {
                AnchorStyle::Inline
            },
        ));
    }
    let peripheral_nets: BTreeSet<String> = peripherals
        .iter()
        .chain(labeled)
        .flat_map(|key| parts[key].connections.values().cloned())
        .collect();
    for net in peripheral_nets {
        if !doc.add_nets.contains(&net) {
            doc.add_nets.push(net);
        }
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
    let plans = reversals(alternate.len())
        .into_iter()
        .flat_map(move |swaps| {
            let mut anchors = primary.clone();
            for index in swaps {
                let (i, other) = &alternate[index];
                anchors[*i] = other.clone();
            }
            let facing: BTreeSet<_> = anchors
                .iter()
                .map(|a| format!("{}.{}", a.component, a.pin))
                .collect();
            anchors.extend(branches.iter().cloned().map(|mut branch| {
                // A shunt at the near end must hang across the gap. Extending
                // it inline would send it back into the IC.
                if branch.orientation == Some(AnchorStyle::Series)
                    && facing.contains(&branch.target)
                {
                    branch.orientation = Some(AnchorStyle::Across);
                }
                branch
            }));
            // A bridge and a shunt on the same fixed pin form a
            // single bank. Inline placement would collide with its peer.
            let mut shared = BTreeMap::<String, usize>::new();
            for a in &anchors {
                *shared.entry(a.target.clone()).or_default() += 1;
            }
            for a in &mut anchors {
                if shared[&a.target] > 1 {
                    a.orientation = Some(AnchorStyle::Across);
                }
            }
            let reflect = anchors
                .iter()
                .any(|a| matches!(a.orientation, Some(AnchorStyle::Across | AnchorStyle::Row)));
            let first = Plan {
                anchors: anchors.clone(),
                flip: false,
                finish_pair: multiple && !reflect,
            };
            let second = reflect.then_some(Plan {
                anchors,
                flip: true,
                finish_pair: multiple,
            });
            std::iter::once(first).chain(second)
        });
    Ok((plans, peripherals))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn topology(ic: serde_json::Value, pins: serde_json::Value) -> DesignDocument {
        serde_json::from_value(serde_json::json!({
            "version":1,"schematic":"Main","auto_layout":true,
            "add_components":{
                "ic":{"designator":"U1","value":"controller","position":{"x":50,"y":50},"connections":ic},
                "link":{"designator":"R1","value":"series","connections":pins},
                "load":{"designator":"C1","value":"1u","connections":{"1":"VCC","2":"GND"}}
            }
        })).unwrap()
    }

    #[test]
    fn fixed_ic_rail_remains_the_target_of_a_shunt() {
        let mut doc = topology(
            serde_json::json!({"1":"VCC","2":"VCC"}),
            serde_json::json!({"1":"VCC","2":"OUT"}),
        );
        let p = infer(&mut doc, &BTreeSet::new()).unwrap().0.next().unwrap();
        assert!(
            p.anchors
                .iter()
                .all(|a| a.target == "ic.1" && a.orientation == Some(AnchorStyle::Across))
        );
        // Inferred anchors may hang across when the inline position is taken.
        assert!(p.anchors.iter().all(|a| a.flexible));
        assert_eq!(
            doc.wire_groups
                .iter()
                .find(|g| g.net == "VCC")
                .unwrap()
                .pins
                .as_ref()
                .unwrap()
                .len(),
            4
        );
    }

    #[test]
    fn a_switch_across_two_fixed_nets_needs_explicit_intent() {
        let mut doc = topology(
            serde_json::json!({"1":"VCC","2":"BOOT","3":"VCC"}),
            serde_json::json!({"1":"VCC","2":"BOOT"}),
        );
        let error = infer(&mut doc, &BTreeSet::new()).err().unwrap();
        for token in ["link", "VCC", "BOOT", "explicit"] {
            assert!(error.message.contains(token));
        }
    }

    #[test]
    fn two_independent_loads_allow_a_crystal_between_root_pins() {
        let mut doc = topology(
            serde_json::json!({"1":"VCC","2":"XT"}),
            serde_json::json!({"1":"VCC","2":"XT"}),
        );
        doc.add_components.insert(
            "other".into(),
            serde_json::from_value(serde_json::json!({
                "designator":"C2","value":"15p","connections":{"1":"XT","2":"GND"}
            }))
            .unwrap(),
        );
        let plan = infer(&mut doc, &BTreeSet::new()).unwrap().0.next().unwrap();
        assert_eq!(plan.anchors.len(), 3);
        assert!(
            plan.anchors
                .iter()
                .skip(1)
                .all(|a| a.target.starts_with("link."))
        );
    }

    #[test]
    fn a_connector_keeps_labels_outside_the_local_wiring() {
        let mut doc = topology(
            serde_json::json!({"1":"VCC","2":"VCC","3":"IO"}),
            serde_json::json!({"1":"IO","2":"OUT"}),
        );
        doc.add_components.insert(
            "header".into(),
            serde_json::from_value(serde_json::json!({
                "designator":"J1","value":"pins",
                "connections":{"1":"VCC","2":"IO","3":"SPARE","4":"GND"}
            }))
            .unwrap(),
        );
        let (mut plans, labeled) = infer(&mut doc, &BTreeSet::new()).unwrap();
        assert_eq!(labeled, ["header"]);
        let plan = plans.next().unwrap();
        assert!(plan.anchors.iter().all(|a| a.component != "header"));
        assert!(
            plan.anchors
                .iter()
                .all(|a| !a.target.starts_with("header."))
        );
        assert!(
            doc.wire_groups
                .iter()
                .flat_map(|g| g.pins.iter().flatten())
                .all(|pin| !pin.starts_with("header."))
        );
        assert!(doc.add_nets.iter().any(|net| net == "SPARE"));

        // A support part that failed placement is labeled on the next pass.
        let mut retry = topology(
            serde_json::json!({"1":"VCC","2":"VCC"}),
            serde_json::json!({"1":"VCC","2":"OUT"}),
        );
        let labeled = BTreeSet::from(["load".to_owned()]);
        let (mut plans, _) = infer(&mut retry, &labeled).unwrap();
        assert!(
            plans
                .next()
                .unwrap()
                .anchors
                .iter()
                .all(|a| a.component != "load")
        );
        assert!(retry.add_nets.iter().any(|net| net == "GND"));
    }

    #[test]
    fn direction_sets_are_unique_bounded_and_prefer_fewer_changes() {
        for n in 0..=20 {
            let sets = reversals(n);
            assert_eq!(sets.len(), if n <= 4 { 1 << n } else { n.min(14) + 2 });
            assert!(sets.first().unwrap().is_empty());
            assert_eq!(sets.last().unwrap(), &(0..n).collect::<Vec<_>>());
            assert!(sets.windows(2).all(|pair| pair[0].len() <= pair[1].len()));
            assert_eq!(sets.iter().collect::<BTreeSet<_>>().len(), sets.len());
            assert!(sets.iter().flatten().all(|i| *i < n));
        }
    }
}
