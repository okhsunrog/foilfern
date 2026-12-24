//! Copper left for the current of the supplies.
//!
//! A trace through the pour of a supply keeps DRC and connectivity clean,
//! while the current has to take a thin way around it.

use std::collections::BTreeMap;
use std::fmt::{self, Display};

use foilfern_core::project::board::{CopperWidth, NetWidths};
use foilfern_core::project::{BoardId, ComponentInstanceId, Project};
use foilfern_core::types::Layer;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::commands::autoroute::pours::supply_planes;

/// A place is narrow if less than this share of its copper is left.
const NARROWED: f64 = 0.7;
/// Parts with their narrow places this close to each other share one.
const SAME_PLACE_MM: f64 = 1.;
/// The same copper can differ by this share on another grid.
const NOISE: f64 = 0.05;

/// The narrowest copper between parts in the pours of a supply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SupplyWidth {
    pub net: String,
    /// The part with the largest pads in the pours.
    pub from: String,
    /// Parts behind this place.
    pub to: Vec<String>,
    /// Width before the change, for the part which has lost most.
    pub before_mm: f64,
    pub width_mm: f64,
    pub at_mm: Option<(f64, f64)>,
    pub layers: Vec<Layer>,
}

impl Display for SupplyWidth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (net, from, to) = (&self.net, &self.from, self.to.join(", "));
        let (width, before) = (self.width_mm, self.before_mm);
        write!(f, "{net} {from} to {to}: {width} mm of copper")?;
        if let Some((x, y)) = self.at_mm {
            write!(f, " at ({x:.2}, {y:.2})")?;
        }
        write!(f, ", before {before} mm")
    }
}

/// The widths of one supply with the names of its parts.
#[derive(Debug, Clone)]
pub(super) struct Supply {
    name: String,
    parts: BTreeMap<ComponentInstanceId, String>,
    widths: NetWidths,
}

impl Supply {
    fn part(&self, id: &ComponentInstanceId) -> &str {
        self.parts.get(id).map_or("?", String::as_str)
    }
}

pub(super) fn capture(p: &Project, board: BoardId) -> Result<Vec<Supply>> {
    let Some(model) = p.board(board) else {
        return Ok(Vec::new());
    };
    let nets = supply_planes(model).into_iter().map(|(_, net)| net);
    let measured = p.pour_widths(board, &nets.collect());
    let circuit = p.circuit();
    let supply = |widths: NetWidths| {
        let ids = widths.to.keys().chain([&widths.from]);
        let name = |id| {
            Some((
                id,
                circuit.component_instance(id)?.name().as_str().to_owned(),
            ))
        };
        Some(Supply {
            name: circuit.net_signal(widths.net)?.name().as_str().to_owned(),
            parts: ids.copied().filter_map(name).collect(),
            widths,
        })
    };
    let measured = measured.map_err(crate::Error::from_export)?;
    Ok(measured.into_iter().filter_map(supply).collect())
}

/// The narrowest copper of each supply whose widths differ, in words.
pub(super) fn changed(before: &[Supply], after: &[Supply]) -> BTreeMap<String, String> {
    let same = |a: &NetWidths, b: &NetWidths| {
        let close = |(part, a): (&ComponentInstanceId, &CopperWidth)| {
            let b = b.to.get(part).map(|b| b.width_mm);
            b.is_some_and(|b| (a.width_mm - b).abs() <= NOISE * b)
        };
        a.net == b.net && a.from == b.from && a.to.len() == b.to.len() && a.to.iter().all(close)
    };
    let words = |supply: &Supply| {
        let by_width =
            |a: &(_, &CopperWidth), b: &(_, &CopperWidth)| a.1.width_mm.total_cmp(&b.1.width_mm);
        let (part, width) = supply.widths.to.iter().min_by(by_width)?;
        let place = width
            .at_mm
            .map_or_else(String::new, |(x, y)| format!(" at ({x:.2}, {y:.2})"));
        let (from, to) = (supply.part(&supply.widths.from), supply.part(part));
        let text = format!("{} mm from {from} to {to}{place}", width.width_mm);
        Some((supply.name.clone(), text))
    };
    let differs = |supply: &&Supply| !before.iter().any(|old| same(&supply.widths, &old.widths));
    after.iter().filter(differs).filter_map(words).collect()
}

/// Places where parts have lost much of the copper between them. A part
/// without any is an open connection and reported as such.
pub(super) fn narrowed(before: &[Supply], after: &[Supply]) -> Vec<SupplyWidth> {
    let mut found = Vec::new();
    for supply in after {
        let same = |old: &&Supply| {
            old.widths.net == supply.widths.net && old.widths.from == supply.widths.from
        };
        let Some(old) = before.iter().find(same) else {
            continue;
        };
        let mut lost: Vec<(ComponentInstanceId, f64, &CopperWidth)> = Vec::new();
        for (&part, width) in &supply.widths.to {
            let old = old.widths.to.get(&part).map_or(0., |old| old.width_mm);
            if width.width_mm > 0. && width.width_mm < NARROWED * old {
                lost.push((part, old, width));
            }
        }
        lost.sort_by(|a, b| a.2.width_mm.total_cmp(&b.2.width_mm));
        let own = found.len();
        for (part, before_mm, width) in lost {
            let name = supply.part(&part).to_owned();
            let near = |place: &&mut SupplyWidth| match (place.at_mm, width.at_mm) {
                (Some(a), Some(b)) => (a.0 - b.0).hypot(a.1 - b.1) < SAME_PLACE_MM,
                _ => false,
            };
            if let Some(place) = found[own..].iter_mut().find(near) {
                place.to.push(name);
                place.before_mm = place.before_mm.max(before_mm);
                continue;
            }
            found.push(SupplyWidth {
                net: supply.name.clone(),
                from: supply.part(&supply.widths.from).to_owned(),
                to: vec![name],
                before_mm,
                width_mm: width.width_mm,
                at_mm: width.at_mm,
                layers: width.layers.iter().copied().collect(),
            });
        }
    }
    found
}
