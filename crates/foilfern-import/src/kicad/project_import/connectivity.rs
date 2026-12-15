//! Resolve geometric wire islands first, then join only the label scopes,
//! hierarchical ports and power nets that KiCad explicitly connects.

use super::*;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Name {
    Global(String),
    Port(usize, String),
    Local(usize, String),
}

impl Name {
    fn text(&self) -> &str {
        match self {
            Self::Global(s) | Self::Port(_, s) | Self::Local(_, s) => s,
        }
    }
    fn qualified(&self, pages: &[super::hierarchy::Page]) -> String {
        match self {
            Self::Global(s) => s.clone(),
            Self::Local(i, s) | Self::Port(i, s) => format!("{}/{s}", pages[*i].scope),
        }
    }
}

struct Island {
    page: usize,
    positions: BTreeSet<Point>,
    labels: BTreeSet<Name>,
}

impl WireGraph {
    fn islands(&self, page: usize, pad_nets: &PadNets) -> Vec<Island> {
        let mut output = Vec::new();
        let mut visited = BTreeSet::new();
        for start in self
            .edges
            .keys()
            .chain(self.pins.keys())
            .chain(self.names.keys())
        {
            if visited.contains(start) {
                continue;
            }
            let mut positions = BTreeSet::new();
            let mut pending = vec![*start];
            while let Some(pos) = pending.pop() {
                if visited.insert(pos) {
                    positions.insert(pos);
                    pending.extend(self.edges.get(&pos).into_iter().flatten().copied());
                }
            }
            let labels: BTreeSet<_> = positions
                .iter()
                .flat_map(|p| self.names.get(p).into_iter().flatten())
                .cloned()
                .collect();
            let pins = self.pins.get(start).map_or(&[][..], Vec::as_slice);
            let assigned = pins.iter().any(|pin| {
                pin.numbers
                    .iter()
                    .any(|n| pad_nets.contains_key(&(pin.reference.clone(), n.clone())))
            });
            if !self.edges.contains_key(start)
                && pins.len() <= 1
                && !assigned
                && (labels.is_empty() || self.no_connects.contains(start))
            {
                continue;
            }
            output.push(Island {
                page,
                positions,
                labels,
            });
        }
        output
    }
}

pub(super) fn connect(
    project: &mut Project,
    pages: &[super::hierarchy::Page],
    graphs: &[(SchematicId, WireGraph)],
    pad_nets: &PadNets,
    classes: &BTreeMap<String, NetClassId>,
) -> Result<()> {
    let default = match project
        .circuit()
        .net_class_by_name("default")
        .or_else(|| project.circuit().net_class_by_name("Default"))
        .map(|(id, _)| id)
    {
        Some(id) => id,
        None => project.add_net_class(NetClass::new(
            Uuid::new_random(),
            ElementName::new("Default")?,
        ))?,
    };
    let islands: Vec<_> = graphs
        .iter()
        .enumerate()
        .flat_map(|(page, (_, graph))| graph.islands(page, pad_nets))
        .collect();
    let mut by_label: BTreeMap<&Name, Vec<usize>> = BTreeMap::new();
    for (idx, island) in islands.iter().enumerate() {
        for label in &island.labels {
            by_label.entry(label).or_default().push(idx);
        }
    }
    let mut seen = BTreeSet::new();
    let mut owned = BTreeMap::new();
    for start in 0..islands.len() {
        if seen.contains(&start) {
            continue;
        }
        let mut members = Vec::new();
        let mut pending = vec![start];
        let mut names = BTreeSet::new();
        let mut pins = Vec::new();
        while let Some(idx) = pending.pop() {
            if !seen.insert(idx) {
                continue;
            }
            let island = &islands[idx];
            members.push(island);
            let graph = &graphs[island.page].1;
            for label in &island.labels {
                if names.insert(label)
                    && let Some(others) = by_label.get(label)
                {
                    pending.extend(others.iter().copied());
                }
            }
            pins.extend(
                island
                    .positions
                    .iter()
                    .flat_map(|pos| graph.pins.get(pos).into_iter().flatten()),
            );
        }
        let global: BTreeSet<_> = names
            .iter()
            .filter_map(|n| {
                if let Name::Global(s) = n {
                    Some(s)
                } else {
                    None
                }
            })
            .collect();
        if global.len() > 1
            || (pages.len() == 1
                && names
                    .iter()
                    .map(|n| n.text())
                    .collect::<BTreeSet<_>>()
                    .len()
                    > 1)
        {
            return Err(invalid(format!(
                "KiCad wire group contains conflicting names {names:?}."
            )));
        }
        let board_names: BTreeSet<_> = pins
            .iter()
            .flat_map(|pin| {
                pin.numbers
                    .iter()
                    .filter_map(|num| pad_nets.get(&(pin.reference.clone(), num.clone())))
            })
            .collect();
        if board_names.len() > 1 {
            return Err(invalid(format!(
                "KiCad schematic and board disagree on nets {board_names:?} for {}.",
                describe(&pins)
            )));
        }
        let name = if let Some(name) = board_names.first() {
            if !names.is_empty()
                && !names
                    .iter()
                    .any(|v| v.text() == *name || v.qualified(pages) == **name)
            {
                return Err(invalid(format!(
                    "KiCad board net '{name}' differs from schematic labels {names:?} for {}.",
                    describe(&pins)
                )));
            }
            (*name).clone()
        } else if let Some(label) = names.first() {
            if pages.len() == 1 {
                label.text().to_owned()
            } else {
                label.qualified(pages)
            }
        } else if let Some(pin) = pins.first() {
            format!("Net-({}-{})", pin.reference, pin.numbers.join(","))
        } else {
            format!("N${}", start + 1)
        };
        if let Some(prev) = owned.insert(name.clone(), describe(&pins)) {
            return Err(invalid(format!(
                "KiCad board net '{name}' joins disconnected wire groups ({prev} and {}).",
                describe(&pins)
            )));
        }
        let native = KiCadTypeConverter::convert_circuit_identifier(&name);
        if project
            .circuit()
            .net_signal_by_name(native.as_str())
            .is_some()
        {
            return Err(invalid(format!(
                "KiCad net '{name}' collides with '{native}'."
            )));
        }
        let net = project.add_net_signal(NetSignal::new(
            Uuid::new_random(),
            classes.get(&name).copied().unwrap_or(default),
            native,
            names.is_empty(),
        ))?;
        for island in members {
            let (sheet, graph) = &graphs[island.page];
            graph.add_segment(project, *sheet, net, &island.positions)?;
        }
    }
    Ok(())
}

fn describe(pins: &[&BoundPin]) -> String {
    pins.iter()
        .take(6)
        .map(|p| format!("{}.{}", p.reference, p.numbers.join(",")))
        .collect::<Vec<_>>()
        .join(", ")
}
