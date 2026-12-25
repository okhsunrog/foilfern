//! Nets which take a long way around.

use std::fmt::{self, Display};

use foilfern_core::project::{BoardId, Project};
use serde::{Deserialize, Serialize};

use crate::Result;

/// A finished net with much more trace than its pads need. DRC accepts any
/// length.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LongNet {
    pub net: String,
    pub length_mm: f64,
    /// The shortest way over its pads, without obstacles.
    pub direct_mm: f64,
}

impl Display for LongNet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (net, length, direct) = (&self.net, self.length_mm, self.direct_mm);
        write!(f, "{net} {length:.0} mm, direct {direct:.0} mm")
    }
}

/// Long ways of all nets without open connections, the worst first.
pub fn long_nets(p: &Project, board: BoardId) -> Result<Vec<LongNet>> {
    let Some(model) = p.board(board) else {
        return Ok(Vec::new());
    };
    let ways = p.long_ways(board).map_err(crate::Error::from_export)?;
    let wires = model.derived().air_wires();
    let done = ways
        .into_iter()
        .filter(|way| wires.get(&Some(way.net)).is_none_or(|w| w.is_empty()));
    let named = done.filter_map(|way| {
        Some(LongNet {
            net: p.circuit().net_signal(way.net)?.name().as_str().to_owned(),
            length_mm: way.length_mm,
            direct_mm: way.direct_mm,
        })
    });
    Ok(named.collect())
}

/// Those which are new, or longer than before.
pub(super) fn added(before: &[LongNet], after: &[LongNet]) -> Vec<LongNet> {
    let known = |way: &&LongNet| {
        let same = before.iter().find(|old| old.net == way.net);
        same.is_none_or(|old| way.length_mm > old.length_mm + 1.)
    };
    after.iter().filter(known).cloned().collect()
}
