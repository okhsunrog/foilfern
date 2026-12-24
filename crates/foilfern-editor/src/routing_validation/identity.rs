//! Which findings of two checks are one and the same.

use std::collections::BTreeMap;

use super::{FindingCounts, RoutingDrcFinding};

/// Two centers of one place, which is computed again for each check.
const SAME_PLACE_MM: f64 = 0.01;

/// The words of a message. Both objects of a clearance change places with
/// the order of their IDs.
fn words(finding: &RoutingDrcFinding) -> Vec<&str> {
    let mut words: Vec<_> = finding.message.split_whitespace().collect();
    words.sort_unstable();
    words
}

fn is_same(a: &RoutingDrcFinding, b: &RoutingDrcFinding) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() <= SAME_PLACE_MM;
    a.kind == b.kind
        && a.layers == b.layers
        && matches!((a.at_mm, b.at_mm), (Some(a), Some(b)) if near(a.0, b.0) && near(a.1, b.1))
        && words(a) == words(b)
}

/// Findings of `after` with another key than in `before`, and that key. A key
/// has the IDs of copper segments, and a segment gets another one when new
/// traces join it.
pub(super) fn same_findings(
    before: &BTreeMap<String, RoutingDrcFinding>,
    after: &BTreeMap<String, RoutingDrcFinding>,
) -> BTreeMap<String, String> {
    let gone = before.iter().filter(|(key, _)| !after.contains_key(*key));
    let mut gone: Vec<_> = gone.collect();
    let mut same = BTreeMap::new();
    for (key, finding) in after.iter().filter(|(key, _)| !before.contains_key(*key)) {
        let old = gone.iter().position(|(_, old)| is_same(old, finding));
        if let Some(old) = old {
            same.insert(key.clone(), gone.swap_remove(old).0.clone());
        }
    }
    same
}

impl FindingCounts {
    /// The counts with these keys replaced.
    pub(super) fn renamed(&self, names: &BTreeMap<String, String>) -> Self {
        let rename = |counts: &BTreeMap<String, usize>| {
            let mut renamed = BTreeMap::new();
            for (key, count) in counts {
                *renamed
                    .entry(names.get(key).unwrap_or(key).clone())
                    .or_default() += count;
            }
            renamed
        };
        Self {
            errors: rename(&self.errors),
            non_connectivity_errors: rename(&self.non_connectivity_errors),
            copper_errors: rename(&self.copper_errors),
            missing_connections: self.missing_connections.clone(),
            warnings: rename(&self.warnings),
        }
    }
}

#[cfg(test)]
mod tests {
    use foilfern_core::rule_check::Severity;
    use foilfern_core::types::Layer;

    use super::*;

    fn finding(message: &str, x: f64) -> RoutingDrcFinding {
        RoutingDrcFinding {
            kind: "CopperCopperClearanceViolation".into(),
            message: message.into(),
            approval: String::new(),
            copper: true,
            objects: Vec::new(),
            layers: vec![Layer::TOP_COPPER],
            parts: Vec::new(),
            at_mm: Some((x, 2.)),
        }
    }

    #[test]
    fn a_finding_is_known_again_under_another_key() {
        let findings = |list: &[(&str, &str, f64)]| {
            let list = list.iter();
            list.map(|(key, message, x)| ((*key).to_owned(), finding(message, *x)))
                .collect::<BTreeMap<_, _>>()
        };
        let before = findings(&[("a", "'A' via ↔ 'B' via", 1.), ("same", "'C' via", 5.)]);
        let after = findings(&[
            ("elsewhere", "'A' via ↔ 'B' via", 3.),
            ("other-net", "'A' via ↔ 'C' via", 1.),
            ("swapped", "'B' via ↔ 'A' via", 1.004),
            ("twice", "'B' via ↔ 'A' via", 1.),
            ("same", "'C' via", 5.),
        ]);
        let same = same_findings(&before, &after);
        assert_eq!(same, BTreeMap::from([("swapped".into(), "a".into())]));

        let count = |findings: &BTreeMap<String, RoutingDrcFinding>| {
            let mut counts = FindingCounts::default();
            for key in findings.keys() {
                counts.record(key, Severity::Error, false, true);
            }
            counts
        };
        let delta = count(&before).compare(&count(&after).renamed(&same));
        assert_eq!((delta.errors.unchanged, delta.errors.added), (2, 3));
        assert_eq!(delta.copper_errors.resolved, 0);
    }
}
