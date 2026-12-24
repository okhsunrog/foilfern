//! Why a candidate cannot be applied, in words.

use super::RoutingValidation;
use crate::board_requirements::Finding;

/// Examples of each reason.
const SHOWN: usize = 3;

fn some_of(items: impl Iterator<Item = String>, count: usize) -> String {
    let shown: Vec<_> = items.take(SHOWN).collect();
    let more = count.saturating_sub(shown.len());
    let shown = shown.join("; ");
    if more == 0 {
        shown
    } else {
        format!("{shown}; and {more} more")
    }
}

impl RoutingValidation {
    /// The reasons why the candidate is not acceptable. Empty if it is.
    pub fn refusal(&self) -> String {
        if self.acceptable {
            return String::new();
        }
        let mut reasons = Vec::new();
        if !self.before.complete || !self.after.complete {
            let failures = [&self.before, &self.after].map(|checks| &checks.check_failures);
            let failures = failures.into_iter().flatten().cloned();
            reasons.push(format!(
                "The checks are incomplete: {}.",
                some_of(failures, 0)
            ));
        }
        if !self.netlist_preserved {
            reasons.push("The netlist would change.".to_owned());
        }
        if self.new_error_count > 0 {
            let errors = self.new_errors.iter().map(ToString::to_string);
            let errors = some_of(errors, self.new_error_count);
            reasons.push(format!("New errors: {errors}."));
        }
        if !self.unrouted_regressions.is_empty() {
            let nets = self.unrouted_regression_details.iter().map(|net| {
                let wires = net.air_wires.iter().take(SHOWN);
                let wires = wires.map(|wire| {
                    let (x, y) = wire.from_mm;
                    format!("{} to {} at ({x:.2}, {y:.2})", wire.from_name, wire.to_name)
                });
                let wires = wires.collect::<Vec<_>>().join(", ");
                let (name, before, after) = (&net.name, net.before, net.after);
                format!("{name} has {after} open connections instead of {before}, now {wires}")
            });
            let nets = some_of(nets, self.unrouted_regressions.len());
            reasons.push(format!("Nets lose connections: {nets}."));
        }
        let failed = self.board_requirements_after.iter();
        let failed: Vec<_> = failed.filter(|f| Finding::blocks_routing(f)).collect();
        if !failed.is_empty() {
            let names = failed.iter().map(|finding| finding.id.clone());
            let names = some_of(names, failed.len());
            reasons.push(format!("Board requirements fail: {names}."));
        }
        reasons.join(" ")
    }
}
