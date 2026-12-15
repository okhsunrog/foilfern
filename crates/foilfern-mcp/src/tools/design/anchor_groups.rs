//! Prepare anchor dependencies before the first wire is drawn.
//! A branch on a new series pin must be wired as a single group.

use super::{AnchorStyle, DesignDocument, LocalWireGroup, ToolError, ToolResult};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn expand(doc: &mut DesignDocument) -> ToolResult<()> {
    if doc.anchors.is_empty() {
        return Ok(());
    }
    let explicit = doc
        .wire_groups
        .iter()
        .map(LocalWireGroup::pin_names)
        .collect::<ToolResult<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<BTreeSet<_>>();
    let mut groups = BTreeMap::<String, Vec<(Vec<String>, bool)>>::new();
    let own_pins = doc
        .anchors
        .iter()
        .filter(|a| a.wire)
        .map(|a| format!("{}.{}", a.component, a.pin))
        .collect::<BTreeSet<_>>();
    for a in &mut doc.anchors {
        let bank = !a.bank_targets.is_empty();
        if bank && !a.wire {
            return Err(ToolError::invalid("bank_targets requires a wired anchor."));
        }
        let own = format!("{}.{}", a.component, a.pin);
        let mut names = vec![a.target.clone(), own];
        names.extend(a.bank_targets.iter().cloned());
        if !a.wire {
            continue;
        }
        if names.iter().any(|name| explicit.contains(name.as_str())) {
            if bank {
                return Err(ToolError::invalid(
                    "Use either bank_targets or a wire group for these pins.",
                ));
            }
            continue;
        }
        let Some(net) = doc
            .add_components
            .get(&a.component)
            .and_then(|c| c.connections.get(&a.pin))
        else {
            if bank {
                return Err(ToolError::invalid(format!(
                    "{} needs a connection for pin {} to establish the bank net.",
                    a.component, a.pin
                )));
            }
            continue;
        };
        // A load on the facing pin must leave room for the first wire.
        let branch = own_pins.contains(&a.target);
        if branch || bank {
            a.orientation.get_or_insert(AnchorStyle::Across);
        }
        let mut grouped = branch || bank;
        let families = groups.entry(net.clone()).or_default();
        let mut index = 0;
        while index < families.len() {
            if families[index].0.iter().any(|name| names.contains(name)) {
                let (mut prior, needed) = families.remove(index);
                grouped |= needed;
                for name in names {
                    if !prior.contains(&name) {
                        prior.push(name);
                    }
                }
                names = prior;
            } else {
                index += 1;
            }
        }
        families.push((names, grouped));
    }
    for (net, families) in groups {
        for (pins, needed) in families {
            if needed {
                doc.wire_groups.push(LocalWireGroup {
                    net: net.clone(),
                    pins: Some(pins),
                    paths: None,
                    label: None,
                });
            }
        }
    }
    Ok(())
}
