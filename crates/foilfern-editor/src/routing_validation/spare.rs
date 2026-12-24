//! Traces left over by a route which went another way.

use std::fmt::{self, Display};

use foilfern_core::project::board::SpareCopper;
use foilfern_core::project::{BoardId, Project};
use foilfern_core::types::Uuid;
use serde::{Deserialize, Serialize};

use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpareKind {
    /// It leads from used copper to nowhere.
    DeadEnd,
    /// It joins what a shorter way joins already.
    SecondWay,
}

/// Copper which a finished net does not need. DRC and connectivity do not see
/// it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpareTrace {
    pub net: String,
    pub kind: SpareKind,
    pub length_mm: f64,
    /// Where it leaves the used copper.
    pub from_mm: (f64, f64),
    pub to_mm: (f64, f64),
    /// Remove these to get rid of it.
    pub traces: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vias: Vec<Uuid>,
}

impl SpareTrace {
    fn is_same(&self, other: &Self) -> bool {
        let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1) < 0.01;
        let ends = (self.from_mm, self.to_mm);
        self.net == other.net
            && self.kind == other.kind
            && near(ends.1, other.to_mm)
            && (self.kind == SpareKind::DeadEnd || near(ends.0, other.from_mm))
    }
}

impl Display for SpareTrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            SpareKind::DeadEnd => "dead end",
            SpareKind::SecondWay => "second way",
        };
        let ((x, y), (u, v)) = (self.from_mm, self.to_mm);
        let (net, length) = (&self.net, self.length_mm);
        write!(
            f,
            "{net} {kind} of {length:.1} mm from ({x:.2}, {y:.2}) to ({u:.2}, {v:.2})"
        )
    }
}

/// Spare copper of all nets without open connections. An unfinished one can
/// still get a use. The planes have to be filled.
pub fn spare_traces(p: &Project, board: BoardId) -> Result<Vec<SpareTrace>> {
    let Some(model) = p.board(board) else {
        return Ok(Vec::new());
    };
    let spare = p.spare_copper(board).map_err(crate::Error::from_export)?;
    let is_open = |spare: &SpareCopper| {
        let wires = model.derived().air_wires().get(&Some(spare.net));
        wires.is_some_and(|wires| !wires.is_empty())
    };
    let describe = |spare: SpareCopper| {
        Some(SpareTrace {
            net: p
                .circuit()
                .net_signal(spare.net)?
                .name()
                .as_str()
                .to_owned(),
            kind: if spare.second_way {
                SpareKind::SecondWay
            } else {
                SpareKind::DeadEnd
            },
            length_mm: spare.length_mm,
            from_mm: spare.from.to_mm(),
            to_mm: spare.to.to_mm(),
            traces: spare.traces,
            vias: spare.vias,
        })
    };
    let spare = spare.into_iter().filter(|spare| !is_open(spare));
    Ok(spare.filter_map(describe).collect())
}

pub(super) fn added(before: &[SpareTrace], after: &[SpareTrace]) -> Vec<SpareTrace> {
    let is_new = |spare: &&SpareTrace| !before.iter().any(|old| old.is_same(spare));
    after.iter().filter(is_new).cloned().collect()
}
