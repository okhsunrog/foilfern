//! Infer local schematic connections around each fixed symbol, then
//! compare detached layouts using the same measurements as schematic review.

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
    // Several pads on one net (a four-pin switch, a regulator enable tied
    // to its input) are one connection of the part.
    let local: BTreeSet<_> = part
        .connections
        .values()
        .filter(|net| *net != "GND")
        .collect();
    local.is_empty() || local.len() > 2
}

/// Why a part is drawn with labeled stubs instead of local wiring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Labeled {
    /// Not a shunt or series part, such as a connector.
    NoSupportRole,
    /// Its nets reach the fixed part only through labeled parts.
    NoPath,
    /// A series part on a net another series part already uses.
    SharedSeriesNet,
}

impl Labeled {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::NoSupportRole => "no_support_role",
            Self::NoPath => "no_path",
            Self::SharedSeriesNet => "shared_series_net",
        }
    }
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

/// Candidate plans and the parts drawn with labels, with the reason.
pub(super) type Inferred = (Vec<Plan>, Vec<(String, Labeled)>);

/// Also returns the parts drawn with labels. `labeled` names support
/// parts that failed placement in an earlier inference.
///
/// Several positioned parts (an ESD array beside a USB-C receptacle) are
/// each the fixed part of their own support circuit: every other part
/// belongs to the fixed part it reaches first through nets other than GND,
/// and the circuits are inferred separately. Nets between fixed parts keep
/// labels.
pub(super) fn infer(doc: &mut DesignDocument, labeled: &BTreeSet<String>) -> ToolResult<Inferred> {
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
    let roots: Vec<String> = parts
        .iter()
        .filter(|(_, part)| part.position.is_some())
        .map(|(key, _)| key.clone())
        .collect();
    if roots.is_empty() || parts.len() < 2 {
        return Err(ToolError::invalid(
            "auto_layout needs at least one fixed symbol (with a position) and one support part in add_components.",
        ));
    }
    if parts
        .values()
        .any(|part| part.assign_only || (part.position.is_none() && part.rotation.is_some()))
    {
        return Err(ToolError::invalid(
            "For auto_layout give a rotation only to fixed symbols (with a position) and omit assign_only.",
        ));
    }
    if roots.len() == 1 {
        let (plans, labeled) = infer_one(doc, labeled)?;
        return Ok((plans.collect(), labeled));
    }
    // Every other part joins the fixed part it reaches first.
    let signals = |key: &str| -> BTreeSet<&str> {
        parts[key]
            .connections
            .values()
            .map(String::as_str)
            .filter(|net| *net != "GND")
            .collect()
    };
    let mut owner: BTreeMap<String, usize> = roots
        .iter()
        .enumerate()
        .map(|(index, key)| (key.clone(), index))
        .collect();
    let mut frontier = roots.clone();
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for key in &frontier {
            let nets = signals(key);
            let reached: Vec<String> = parts
                .keys()
                .filter(|other| !owner.contains_key(*other))
                .filter(|other| !signals(other).is_disjoint(&nets))
                .cloned()
                .collect();
            for other in reached {
                owner.insert(other.clone(), owner[key]);
                next.push(other);
            }
        }
        frontier = next;
    }
    // Parts without any path keep the first fixed part, which reports them.
    let mut circuits = vec![Vec::new(); roots.len()];
    for key in parts.keys() {
        circuits[owner.get(key).copied().unwrap_or(0)].push(key.clone());
    }
    let mut pool = std::mem::take(&mut doc.add_components);
    let mut per_root = Vec::new();
    let mut all_labeled = Vec::new();
    for keys in circuits.into_iter().filter(|keys| keys.len() > 1) {
        doc.add_components = keys
            .iter()
            .filter_map(|key| pool.remove(key).map(|part| (key.clone(), part)))
            .collect();
        let inferred =
            infer_one(doc, labeled).map(|(plans, labeled)| (plans.collect::<Vec<_>>(), labeled));
        pool.append(&mut doc.add_components);
        let (plans, labeled) = match inferred {
            Ok(inferred) => inferred,
            Err(error) => {
                doc.add_components = pool;
                return Err(error);
            }
        };
        per_root.push(plans);
        all_labeled.extend(labeled);
    }
    doc.add_components = pool;
    Ok((combine(per_root), all_labeled))
}

/// Joins the plans of separate circuits by index, keeping each reflection
/// together. A circuit with fewer choices repeats its last one.
fn combine(per_root: Vec<Vec<Plan>>) -> Vec<Plan> {
    let mut plans = Vec::new();
    let count = per_root
        .iter()
        .map(|plans| plans.iter().filter(|plan| !plan.flip).count())
        .max()
        .unwrap_or(0);
    for index in 0..count {
        let mut pair = Vec::new();
        for flip in [false, true] {
            let mut anchors = Vec::new();
            let mut any = false;
            for plans in &per_root {
                let same: Vec<&Plan> = plans.iter().filter(|plan| plan.flip == flip).collect();
                any |= !same.is_empty();
                // Without a reflected plan, the circuit has nothing to reflect.
                let chosen = same
                    .get(index.min(same.len().saturating_sub(1)))
                    .copied()
                    .or_else(|| {
                        let unreflected: Vec<&Plan> =
                            plans.iter().filter(|plan| !plan.flip).collect();
                        unreflected
                            .get(index.min(unreflected.len().saturating_sub(1)))
                            .copied()
                    });
                if let Some(plan) = chosen {
                    anchors.extend(plan.anchors.iter().cloned());
                }
            }
            if any {
                pair.push(Plan {
                    anchors,
                    flip,
                    finish_pair: false,
                });
            }
        }
        if let Some(last) = pair.last_mut() {
            last.finish_pair = true;
        }
        plans.extend(pair);
    }
    plans
}

/// The support circuit of the one positioned part in `doc`.
fn infer_one(
    doc: &mut DesignDocument,
    labeled: &BTreeSet<String>,
) -> ToolResult<(impl Iterator<Item = Plan> + use<>, Vec<(String, Labeled)>)> {
    let parts = &doc.add_components;
    // Parts that failed placement at another fixed part are not in this
    // circuit.
    let labeled = &labeled
        .iter()
        .filter(|key| parts.contains_key(*key))
        .cloned()
        .collect::<BTreeSet<_>>();
    let Some((root, ic)) = parts.iter().find(|(_, part)| part.position.is_some()) else {
        return Err(ToolError::invalid(
            "auto_layout needs one fixed symbol and at least one support part in add_components.",
        ));
    };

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
        let mut local: Vec<(&String, &String)> = Vec::new();
        for (pin, net) in &part.connections {
            // The fixed part keeps every pin. A support part joins each net
            // through its first pad on it; the others get labeled stubs.
            if key != root
                && (local.iter().any(|(_, n)| *n == net)
                    || (net == "GND"
                        && nets.get(net.as_str()).is_some_and(|pins| {
                            pins.iter().any(|p| p.starts_with(&format!("{key}.")))
                        })))
            {
                continue;
            }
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
    let mut targets = root_pins.clone();
    // Independent series branches share only the fixed component and GND.
    // Prefer the less populated net (e.g. the switch node, not feedback)
    // without changing single-part tie order.
    // A part between two nets of the fixed part (a pull-up, a boot switch)
    // hangs at the less populated signal pin; its rail end keeps a label.
    // An isolated two-ended branch with one load at either end stays a
    // series part (see loaded_pair below).
    let mut rail_pins = BTreeSet::new();
    let loaded = |net: &str| {
        root_counts.get(net) == Some(&1)
            && nets[net].len() == 3
            && leaves.iter().filter(|(_, _, n)| *n == net).count() == 1
    };
    let (ties, bridges): (Vec<_>, Vec<_>) = bridges.into_iter().partition(|(_, pins)| {
        pins.iter()
            .all(|(_, net)| root_pins.contains_key(net.as_str()))
            && !pins.iter().all(|(_, net)| loaded(net))
    });
    for (key, pins) in ties {
        let weight = |net: &str| (nets[net].len(), root_counts[net], net.to_owned());
        let [signal, rail] = if weight(pins[1].1) < weight(pins[0].1) {
            [pins[1], pins[0]]
        } else {
            pins
        };
        rail_pins.insert(format!("{key}.{}", rail.0));
        leaves.push((key, signal.0, signal.1));
    }
    // The first series part on a net, in key order, keeps it. A later
    // one keeps labels; its own branches follow as stranded parts.
    let mut claimed = BTreeSet::new();
    let mut shared = Vec::new();
    let bridges: Vec<_> = bridges
        .into_iter()
        .filter(|(key, pins)| {
            if pins.iter().any(|(_, net)| claimed.contains(net.as_str())) {
                shared.push((*key).clone());
                return false;
            }
            claimed.extend(pins.iter().map(|(_, net)| net.as_str()));
            true
        })
        .collect();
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
        let mut choices = Vec::new();
        for (pin, net) in pins {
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
    // Nets that labeled parts carry. A branch that reaches the fixed part
    // only through them is labeled as well instead of failing the page.
    let labeled_nets: BTreeSet<&str> = peripherals
        .iter()
        .chain(labeled)
        .chain(&shared)
        .flat_map(|key| parts[key].connections.values().map(String::as_str))
        .filter(|net| *net != "GND")
        .collect();
    let mut stranded = Vec::new();
    let mut branches = Vec::new();
    // Branches hanging from a labeled series part have no target either.
    for (key, pin, net) in leaves {
        let Some(target) = targets.get(net.as_str()) else {
            if labeled_nets.contains(net.as_str()) {
                stranded.push(key.clone());
                continue;
            }
            return Err(ToolError::invalid(format!(
                "No path from {key}.{pin} on {net} to {root}."
            )));
        };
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
        .chain(&stranded)
        .chain(&shared)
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
        let pins: Vec<String> = pins
            .into_iter()
            .filter(|pin| {
                !rail_pins.contains(pin)
                    && !stranded.iter().chain(&shared).any(|key| {
                        pin.strip_prefix(key.as_str())
                            .is_some_and(|r| r.starts_with('.'))
                    })
            })
            .collect();
        // Direct connections and banks are drawn by the anchors themselves.
        // Feedback and branches on series parts need a single routed group.
        // Pins of the fixed part alone (DP1 and DP2 of a USB-C receptacle,
        // around a pin of another net) keep labels: a loop between them
        // reads as if it joined the pins in between.
        let root_prefix = format!("{root}.");
        let support = pins.iter().any(|pin| !pin.starts_with(&root_prefix));
        if net != "GND"
            && support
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
    let labeled = peripherals
        .into_iter()
        .map(|key| (key, Labeled::NoSupportRole))
        .chain(stranded.into_iter().map(|key| (key, Labeled::NoPath)))
        .chain(
            shared
                .into_iter()
                .map(|key| (key, Labeled::SharedSeriesNet)),
        )
        .collect();
    Ok((plans, labeled))
}

/// Whether an inferred anchor places a shunt to GND: its part has a GND
/// connection besides the facing pin.
pub(super) fn grounded(
    anchor: &PinAnchor,
    components: &BTreeMap<String, super::NewComponent>,
) -> bool {
    anchor.flexible
        && components.get(&anchor.component).is_some_and(|part| {
            part.connections
                .get(&anchor.pin)
                .is_some_and(|net| net != "GND")
                && part.connections.values().any(|net| net == "GND")
        })
}

/// GND shunts hang below a horizontal pin. When the net has several pins
/// on that edge of the fixed part and the lowest is the bottom pin of the
/// edge (EN below VIN of a regulator), move the inferred shunts there,
/// where hanging down leaves the other pins free for their wire. Targets
/// with other anchors stay.
pub(super) fn lower_ground_targets(
    p: &super::Project,
    page: super::SchematicId,
    bindings: &BTreeMap<&str, super::ComponentInstanceId>,
    components: &BTreeMap<String, super::NewComponent>,
    anchors: &[PinAnchor],
) -> ToolResult<Vec<PinAnchor>> {
    use super::Angle;
    let mut out = anchors.to_vec();
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    let pin_of = |reference: &str| -> ToolResult<Option<(super::SymbolId, Angle, super::Length, super::Length)>> {
        let Ok(pin) = super::placed_pin(p, page, bindings, reference) else {
            return Ok(None);
        };
        Ok(sheet.symbols()[&pin.symbol]
            .pins(p.view())?
            .into_iter()
            .find(|view| view.uuid() == pin.pin)
            .map(|view| (pin.symbol, view.rotation().mapped_to_0_360deg(), view.position().x, view.position().y)))
    };
    let targets: BTreeSet<String> = anchors.iter().map(|a| a.target.clone()).collect();
    for target in &targets {
        let members: Vec<usize> = (0..anchors.len())
            .filter(|&i| &anchors[i].target == target)
            .collect();
        if !members.iter().all(|&i| grounded(&anchors[i], components)) {
            continue;
        }
        let Some((root, pad)) = target.split_once('.') else {
            continue;
        };
        let Some(net) = components
            .get(root)
            .and_then(|part| part.connections.get(pad))
        else {
            continue;
        };
        let Some((symbol, angle, x, y)) = pin_of(target)? else {
            continue;
        };
        if angle != Angle::DEG0 && angle != Angle::DEG180 {
            continue;
        }
        let mut lowest = (y, target.clone());
        for (other, other_net) in &components[root].connections {
            let reference = format!("{root}.{other}");
            if other_net != net || targets.contains(&reference) {
                continue;
            }
            if let Some((s, a, ox, oy)) = pin_of(&reference)?
                && s == symbol
                && a == angle
                && ox == x
                && oy < lowest.0
            {
                lowest = (oy, reference);
            }
        }
        // Only the bottom pin of the edge has free room below; a lower pin
        // with neighbours beneath would push the shunt into their parts.
        let bottom_of_edge = sheet.symbols()[&symbol]
            .pins(p.view())?
            .into_iter()
            .filter(|view| view.rotation().mapped_to_0_360deg() == angle && view.position().x == x)
            .all(|view| view.position().y >= lowest.0);
        if lowest.1 != *target && bottom_of_edge {
            for &i in &members {
                out[i].target = lowest.1.clone();
            }
        }
    }
    Ok(out)
}

/// Hang inferred banks at neighbouring pins of one symbol edge away from
/// each other: each across group takes the side of the larger gap to the
/// next anchored pin along that edge. Edges with one group, explicit
/// anchors and explicit sides keep the default.
pub(super) fn across_sides<'a>(
    p: &super::Project,
    page: super::SchematicId,
    bindings: &BTreeMap<&str, super::ComponentInstanceId>,
    anchors: &'a [PinAnchor],
) -> ToolResult<BTreeMap<&'a str, (i64, i64)>> {
    use super::Angle;
    let mut targets = BTreeMap::<&str, Vec<&PinAnchor>>::new();
    for a in anchors {
        targets.entry(a.target.as_str()).or_default().push(a);
    }
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    // Edge (symbol, pin angle) -> (position along the edge, target).
    let mut edges = BTreeMap::<_, Vec<(i64, &str)>>::new();
    for (target, members) in &targets {
        let across = members.iter().all(|a| {
            a.flexible
                && a.side.is_none()
                && match a.orientation {
                    Some(AnchorStyle::Across) => true,
                    None => members.len() > 1,
                    _ => false,
                }
        });
        if !across {
            continue;
        }
        let pin = super::placed_pin(p, page, bindings, target)?;
        let Some(view) = sheet.symbols()[&pin.symbol]
            .pins(p.view())?
            .into_iter()
            .find(|view| view.uuid() == pin.pin)
        else {
            continue;
        };
        let rotation = view.rotation().mapped_to_0_360deg();
        let horizontal = rotation == Angle::DEG0 || rotation == Angle::DEG180;
        let position = view.position();
        let along = if horizontal {
            position.y.to_nm()
        } else {
            position.x.to_nm()
        };
        edges
            .entry((pin.symbol, rotation.to_micro_deg()))
            .or_default()
            .push((along, *target));
    }
    let mut sides = BTreeMap::new();
    for ((_, angle), mut pins) in edges {
        if pins.len() < 2 {
            continue;
        }
        pins.sort_unstable();
        let horizontal = angle % 180_000_000 == 0;
        for (i, &(along, target)) in pins.iter().enumerate() {
            let below = i.checked_sub(1).map_or(i64::MAX, |j| along - pins[j].0);
            let above = pins.get(i + 1).map_or(i64::MAX, |next| next.0 - along);
            let positive = above >= below;
            let side = match (horizontal, positive) {
                (true, true) => (0, 1),
                (true, false) => (0, -1),
                (false, true) => (1, 0),
                (false, false) => (-1, 0),
            };
            sides.insert(target, side);
        }
    }
    Ok(sides)
}

/// One step of a staircase of inferred shunts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stair {
    /// Direction the parts hang from their wires.
    pub side: (i64, i64),
    /// Staircase of the step; steps of one staircase share an edge.
    pub flight: usize,
    /// Placement order within the staircase, from the pin nearest the side.
    pub rank: usize,
}

/// An inline shunt at a pin at most two grid steps from another anchored
/// pin collides with the fields of its neighbour. Single inferred shunts at
/// such pins of one symbol edge, inline or across, hang across on one side
/// instead (down for horizontal pins, right for vertical ones; the
/// reflected plan uses the other side) when at least one of them is inline.
/// The pin nearest that side goes first, and each next part steps outward
/// beyond the previous one, so no wire crosses a part. Neighbouring across
/// shunts alone keep hanging apart.
pub(super) fn stairs<'a>(
    p: &super::Project,
    page: super::SchematicId,
    bindings: &BTreeMap<&str, super::ComponentInstanceId>,
    anchors: &'a [PinAnchor],
    flip: bool,
) -> ToolResult<BTreeMap<&'a str, Stair>> {
    use super::Angle;
    let mut targets = BTreeMap::<&str, Vec<&PinAnchor>>::new();
    for a in anchors {
        targets.entry(a.target.as_str()).or_default().push(a);
    }
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    let grid = sheet.grid_interval().to_nm();
    // Edge (symbol, pin angle, offset across the edge) -> (along, target,
    // inline).
    let mut edges = BTreeMap::<_, Vec<(i64, &str, bool)>>::new();
    for (target, members) in &targets {
        let [a] = members.as_slice() else {
            continue;
        };
        let inline = a.orientation == Some(AnchorStyle::Inline);
        if !a.flexible || a.side.is_some() || !inline && a.orientation != Some(AnchorStyle::Across)
        {
            continue;
        }
        let Ok(pin) = super::placed_pin(p, page, bindings, target) else {
            continue;
        };
        let Some(view) = sheet.symbols()[&pin.symbol]
            .pins(p.view())?
            .into_iter()
            .find(|view| view.uuid() == pin.pin)
        else {
            continue;
        };
        let rotation = view.rotation().mapped_to_0_360deg();
        let horizontal = rotation == Angle::DEG0 || rotation == Angle::DEG180;
        let position = view.position();
        let (along, across) = if horizontal {
            (position.y.to_nm(), position.x.to_nm())
        } else {
            (position.x.to_nm(), position.y.to_nm())
        };
        edges
            .entry((pin.symbol, rotation.to_micro_deg(), across))
            .or_default()
            .push((along, *target, inline));
    }
    let mut stairs = BTreeMap::new();
    let mut flight = 0;
    for ((_, angle, _), mut pins) in edges {
        pins.sort_unstable();
        let horizontal = angle % 180_000_000 == 0;
        let side = match (horizontal, flip) {
            (true, false) => (0, -1),
            (true, true) => (0, 1),
            (false, false) => (1, 0),
            (false, true) => (-1, 0),
        };
        // Down and left start at the lowest coordinate along the edge.
        if side.0 + side.1 > 0 {
            pins.reverse();
        }
        let mut start = 0;
        while start < pins.len() {
            let mut end = start + 1;
            while end < pins.len() && (pins[end].0 - pins[end - 1].0).abs() <= grid * 2 {
                end += 1;
            }
            let steps = &pins[start..end];
            if steps.len() > 1 && steps.iter().any(|step| step.2) {
                for (rank, &(_, target, _)) in steps.iter().enumerate() {
                    stairs.insert(target, Stair { side, flight, rank });
                }
                flight += 1;
            }
            start = end;
        }
    }
    Ok(stairs)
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
        let p = infer(&mut doc, &BTreeSet::new())
            .unwrap()
            .0
            .into_iter()
            .next()
            .unwrap();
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
    fn a_switch_across_two_fixed_nets_hangs_at_the_signal_pin() {
        let mut doc = topology(
            serde_json::json!({"1":"VCC","2":"BOOT","3":"VCC"}),
            serde_json::json!({"1":"VCC","2":"BOOT"}),
        );
        let (plans, labeled) = infer(&mut doc, &BTreeSet::new()).unwrap();
        let mut plans = plans.into_iter();
        assert!(labeled.is_empty());
        let plan = plans.next().unwrap();
        let link = plan.anchors.iter().find(|a| a.component == "link").unwrap();
        assert_eq!((link.pin.as_str(), link.target.as_str()), ("2", "ic.2"));
        // The rail end keeps its own label instead of a wire to the IC rail.
        let vcc = doc.wire_groups.iter().find(|g| g.net == "VCC").unwrap();
        assert!(!vcc.pins.as_ref().unwrap().contains(&"link.1".to_owned()));
    }

    #[test]
    fn duplicate_pads_count_once_and_stranded_branches_are_labeled() {
        // A four-pin switch with two pads on each net is a GND shunt.
        let mut doc = topology(
            serde_json::json!({"1":"VCC","2":"RST"}),
            serde_json::json!({"1":"RST","2":"RST","3":"GND","4":"GND"}),
        );
        let (plans, labeled) = infer(&mut doc, &BTreeSet::new()).unwrap();
        let mut plans = plans.into_iter();
        assert!(labeled.is_empty());
        let plan = plans.next().unwrap();
        assert!(
            plan.anchors
                .iter()
                .any(|a| a.component == "link" && a.target == "ic.2")
        );

        // A pull-up on a connector-only net has no path to the IC.
        let mut doc = topology(
            serde_json::json!({"1":"VCC","2":"OUT"}),
            serde_json::json!({"1":"SENSE","2":"GND"}),
        );
        doc.add_components.insert(
            "header".into(),
            serde_json::from_value(serde_json::json!({
                "designator":"J1","value":"pins","connections":{"1":"SENSE","2":"VCC","3":"OUT"}
            }))
            .unwrap(),
        );
        let (_, labeled) = infer(&mut doc, &BTreeSet::new()).unwrap();
        assert!(
            labeled.contains(&("link".to_owned(), Labeled::NoPath)),
            "{labeled:?}"
        );
        assert!(doc.add_nets.contains(&"SENSE".to_owned()));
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
        let plan = infer(&mut doc, &BTreeSet::new())
            .unwrap()
            .0
            .into_iter()
            .next()
            .unwrap();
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
        let (plans, labeled) = infer(&mut doc, &BTreeSet::new()).unwrap();
        let mut plans = plans.into_iter();
        assert_eq!(labeled, [("header".to_owned(), Labeled::NoSupportRole)]);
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
        let (plans, _) = infer(&mut retry, &labeled).unwrap();
        let mut plans = plans.into_iter();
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
    fn each_fixed_part_anchors_its_own_support_parts() {
        let mut doc: DesignDocument = serde_json::from_value(serde_json::json!({
            "version":1,"schematic":"Main","auto_layout":true,
            "add_components":{
                "jack":{"designator":"J1","value":"usb","position":{"x":10,"y":50},
                    "connections":{"1":"CC1","2":"DP","3":"GND"}},
                "esd":{"designator":"U2","value":"esd","position":{"x":60,"y":50},
                    "connections":{"1":"DP","2":"GND","3":"VBUS"}},
                "pull":{"designator":"R1","value":"5k1","connections":{"1":"CC1","2":"GND"}},
                "cap":{"designator":"C1","value":"100n","connections":{"1":"VBUS","2":"GND"}}
            }
        }))
        .unwrap();
        let (plans, labeled) = infer(&mut doc, &BTreeSet::new()).unwrap();
        assert!(labeled.is_empty(), "{labeled:?}");
        let targets: BTreeMap<_, _> = plans[0]
            .anchors
            .iter()
            .map(|a| (a.component.as_str(), a.target.as_str()))
            .collect();
        assert_eq!(
            targets,
            BTreeMap::from([("cap", "esd.3"), ("pull", "jack.1")])
        );
        // DP joins only the fixed parts and keeps labels.
        assert!(doc.wire_groups.iter().all(|g| g.net != "DP"));
        // Every part is still created.
        assert_eq!(doc.add_components.len(), 4);
    }

    #[test]
    fn a_labeled_part_of_one_fixed_part_does_not_disturb_another() {
        let mut doc: DesignDocument = serde_json::from_value(serde_json::json!({
            "version":1,"schematic":"Main","auto_layout":true,
            "add_components":{
                "jack":{"designator":"J1","value":"usb","position":{"x":10,"y":50},
                    "connections":{"1":"CC1","2":"DP","3":"GND"}},
                "esd":{"designator":"U2","value":"esd","position":{"x":60,"y":50},
                    "connections":{"1":"DP","2":"GND","3":"VBUS"}},
                "pull":{"designator":"R1","value":"5k1","connections":{"1":"CC1","2":"GND"}},
                "cap":{"designator":"C1","value":"100n","connections":{"1":"VBUS","2":"GND"}}
            }
        }))
        .unwrap();
        // R1 found no room at J1 in the first pass; U2 does not know it.
        let (plans, _) = infer(&mut doc, &BTreeSet::from(["pull".to_owned()])).unwrap();
        let anchored: Vec<_> = plans[0]
            .anchors
            .iter()
            .map(|a| a.component.as_str())
            .collect();
        assert_eq!(anchored, ["cap"]);
        assert_eq!(doc.add_components.len(), 4);
    }

    #[test]
    fn pins_of_the_fixed_part_alone_keep_labels() {
        // Two receptacle pins share DP around another net, no support part.
        let mut doc = topology(
            serde_json::json!({"1":"DP","2":"DM","3":"DP","4":"VCC"}),
            serde_json::json!({"1":"VCC","2":"OUT"}),
        );
        let _plans = infer(&mut doc, &BTreeSet::new()).unwrap();
        assert!(
            doc.wire_groups.iter().all(|g| g.net != "DP"),
            "{:?}",
            doc.wire_groups
        );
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
