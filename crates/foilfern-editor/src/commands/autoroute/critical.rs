//! Nets whose return current matters although no request names them.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::{BoardId, NetSignalId, Project};

use super::Autoroute;
use crate::error::Result;

/// The other line of a USB data pair. Generic P/N, rail, LED and connector
/// names are ambiguous. Keep the hierarchical prefix intact.
pub(crate) fn usb_companion(name: &str) -> Option<String> {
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

/// The nets which the board requirements route first and all USB data pairs.
pub fn critical_signals(project: &Project, board: BoardId) -> Result<BTreeSet<NetSignalId>> {
    Autoroute::default().critical_signals(project, board)
}

impl Autoroute {
    /// The same nets together with the critical nets and the pairs of this
    /// request.
    pub(crate) fn critical_signals(
        &self,
        project: &Project,
        board: BoardId,
    ) -> Result<BTreeSet<NetSignalId>> {
        let mut signals = self.critical_net_ids(project, board)?;
        signals.extend(self.pair_preferences.iter().flat_map(|pair| pair.nets));
        let names: BTreeMap<_, _> = project
            .circuit()
            .net_signals()
            .iter()
            .map(|(&id, net)| (net.name().as_str().to_ascii_uppercase(), id))
            .collect();
        for (name, &plus) in &names {
            if let Some(&minus) = usb_companion(name).and_then(|mate| names.get(&mate)) {
                signals.extend([plus, minus]);
            }
        }
        Ok(signals)
    }
}

#[cfg(test)]
mod tests {
    use super::usb_companion;

    #[test]
    fn usb_detection_does_not_promote_supply_and_generic_pairs() {
        for (plus, minus) in [
            ("D+", "D-"),
            ("USB_DP", "USB_DM"),
            ("/I/O/usb1_d+", "/I/O/USB1_D-"),
            ("USBD_P", "USBD_N"),
        ] {
            assert_eq!(usb_companion(plus), Some(minus.to_ascii_uppercase()));
        }
        for name in ["D-", "DP", "LED+", "V+", "AUX_P", "/USB/CAN_P", "USB_VBUS+"] {
            assert_eq!(usb_companion(name), None, "{name}");
        }
    }
}
