//! Transistors one above the other. In a half bridge the upper transistor
//! ends where the lower one begins, and the shunt follows below. Drawn apart
//! and joined by labels nobody recognizes it.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::NetSignalId;

use super::{Composer, origin};
use crate::commands::schematic_compose::tile::{G, P, Tile, down};

/// Space between the parts of a leg and what branches off between them.
const GAP: i64 = 1_000_000;
/// Most pins of a part below a transistor: another one, or a shunt.
const PINS: usize = 6;

impl Composer<'_> {
    /// The only pin which leaves a part upwards (`s` = 1) or downwards, if it
    /// is on a signal, with its place in the tile of the part.
    fn facing(&self, part: usize, s: i64) -> Option<(NetSignalId, P)> {
        let [gate] = self.circuit.parts[part].gates.as_slice() else {
            return None;
        };
        let mut pins = gate.pins.iter().filter(|pin| pin.out == (0, s));
        let (Some(pin), None) = (pins.next(), pins.next()) else {
            return None;
        };
        let net = pin.net.filter(|net| self.signal(*net))?;
        let shift = origin(gate);
        Some((net, (pin.at.0 + shift.0, pin.at.1 + shift.1)))
    }

    /// Parts to draw one above the other, from above down. Parallel
    /// transistors have no single partner and stay as they are.
    pub(super) fn legs(&self, anchors: &[usize]) -> Vec<Vec<usize>> {
        let faces = |s: i64| -> Vec<(NetSignalId, usize)> {
            let face = |part: &usize| Some((self.facing(*part, s)?.0, *part));
            anchors.iter().filter_map(face).collect()
        };
        let (ends, begins) = (faces(-1), faces(1));
        let only = |faces: &[(NetSignalId, usize)], net| {
            let mut parts = faces.iter().filter(|(own, _)| *own == net);
            let part = parts.next().map(|(_, part)| *part);
            part.filter(|_| parts.next().is_none())
        };
        let parts = &self.circuit.parts;
        let below = |part: usize| {
            let (net, _) = self.facing(part, -1)?;
            only(&ends, net)?;
            let next = only(&begins, net)?;
            let fits = parts[part].prefix() == "Q" && parts[next].pins() <= PINS;
            (next != part && fits).then_some(next)
        };
        let links = anchors
            .iter()
            .filter_map(|part| Some((*part, below(*part)?)));
        let links: BTreeMap<usize, usize> = links.collect();
        let lower: BTreeSet<usize> = links.values().copied().collect();
        let first = links.keys().filter(|part| !lower.contains(part));
        first
            .map(|first| {
                let mut leg = vec![*first];
                while let Some(next) = links.get(&leg[leg.len() - 1]) {
                    leg.push(*next);
                }
                leg
            })
            .collect()
    }

    /// Draws a leg. What else is on a net between two parts branches off to
    /// the right. Returns nets whose parts found no room.
    pub(super) fn leg(
        &mut self,
        parts: &[usize],
        capacitors: &BTreeMap<NetSignalId, Vec<usize>>,
    ) -> (Tile, Vec<NetSignalId>) {
        for pair in parts.windows(2) {
            if let Some((net, _)) = self.facing(pair[0], -1) {
                self.joined.extend([(pair[0], net), (pair[1], net)]);
            }
        }
        let mut apart = Vec::new();
        let mut tiles = Vec::with_capacity(parts.len());
        for part in parts {
            let (tile, nets) = self.anchor(*part, 0, capacitors);
            tiles.push(tile);
            apart.extend(nets);
        }
        let mut leg = Tile::default();
        let mut tiles = tiles.into_iter();
        let mut at = (0, 0);
        let mut low = 0;
        if let Some(first) = tiles.next() {
            low = first.bounds().y0;
            leg.add(first, at);
        }
        for (pair, tile) in parts.windows(2).zip(tiles) {
            let faces = (self.facing(pair[0], -1), self.facing(pair[1], 1));
            let (Some((net, from)), Some((_, to))) = faces else {
                continue;
            };
            let from = (from.0 + at.0, from.1 + at.1);
            let branch = self.lane(net, 1, 0, &[]);
            let (room, bounds) = (branch.bounds(), tile.bounds());
            let y = down((low - GAP - room.y1.max(0)).min(from.1 - G));
            let edge = y + room.y0.min(0) - GAP;
            at = (from.0 - to.0, down((edge - bounds.y1).min(y - G - to.1)));
            leg.add(branch, (from.0, y));
            leg.wire(net, &[from, (from.0, y)]);
            leg.wire(net, &[(from.0, y), (to.0 + at.0, to.1 + at.1)]);
            low = at.1 + bounds.y0;
            leg.add(tile, at);
        }
        (leg, apart)
    }
}

#[cfg(test)]
mod tests {
    use foilfern_core::project::SymbolId;
    use foilfern_core::types::Uuid;

    use super::super::{Circuit, Gate, Group, Part, Pin, Role};
    use super::*;
    use crate::commands::schematic_compose::tile::Bounds;

    fn net(circuit: &mut Circuit, name: &str) -> NetSignalId {
        let known = circuit.names.iter().find(|(_, own)| *own == name);
        if let Some((id, _)) = known {
            return *id;
        }
        let id = NetSignalId(Uuid::new_random());
        circuit.names.insert(id, name.to_owned());
        let role = match name {
            "GND" => Role::Ground,
            "VBUS" => Role::Rail,
            _ => Role::Signal,
        };
        circuit.roles.insert(id, role);
        id
    }

    /// A part with a pin to the left, one upwards and one downwards.
    fn part(circuit: &mut Circuit, name: &str, nets: [&str; 3]) {
        let ends = [
            ((-2 * G, 0), (-1, 0)),
            ((G, 2 * G), (0, 1)),
            ((G, -2 * G), (0, -1)),
        ];
        let pins = ends.into_iter().zip(nets);
        let pins = pins.map(|((at, out), name)| Pin {
            at,
            out,
            net: Some(net(circuit, name)),
        });
        let gate = Gate {
            symbol: SymbolId(Uuid::new_random()),
            pins: pins.collect(),
            body: Bounds::new((-G, -G), (2 * G, G)),
            full: Bounds::new((-2 * G, -2 * G), (2 * G, 2 * G)),
        };
        circuit.parts.push(Part {
            name: name.into(),
            value: "NMOS".into(),
            gates: vec![gate],
        });
    }

    fn drawn(circuit: &Circuit) -> Tile {
        let all = Group {
            title: "Bridge".into(),
            parts: (0..circuit.parts.len()).collect(),
        };
        Composer::new(circuit, true, false, (200 * G, 100 * G)).compose(&[all])
    }

    #[test]
    fn a_half_bridge_with_its_shunt_stands_one_above_the_other() {
        let mut circuit = Circuit::default();
        // Not in the order of the drawing.
        part(&mut circuit, "RS1", ["SENSE", "LOW", "GND"]);
        part(&mut circuit, "Q2", ["GL", "PHASE", "LOW"]);
        part(&mut circuit, "Q1", ["GH", "VBUS", "PHASE"]);
        let tile = drawn(&circuit);
        let at = |part: usize| {
            let symbol = circuit.parts[part].gates[0].symbol;
            tile.symbols.iter().find(|s| s.symbol == symbol).unwrap().at
        };
        let [shunt, low, high] = [0, 1, 2].map(at);
        assert!(
            high.0 == low.0 && low.0 == shunt.0,
            "{high:?} {low:?} {shunt:?}"
        );
        assert!(high.1 > low.1 && low.1 > shunt.1);
        // Wires lead from pin to pin, and the phase has one label.
        for (name, upper, lower) in [("PHASE", high, low), ("LOW", low, shunt)] {
            let own = *circuit.names.iter().find(|(_, n)| *n == name).unwrap().0;
            let wires = tile.wires.iter().filter(|(net, _)| *net == own);
            let points: Vec<_> = wires.flat_map(|(_, points)| points).collect();
            for pin in [
                (upper.0 + G, upper.1 - 2 * G),
                (lower.0 + G, lower.1 + 2 * G),
            ] {
                assert!(points.contains(&&pin), "{name} misses {pin:?}: {points:?}");
            }
            let labels = tile.labels.iter().filter(|label| label.net == own);
            assert_eq!(labels.count(), 1, "{name}");
        }
    }

    #[test]
    fn parallel_transistors_are_no_leg() {
        let mut circuit = Circuit::default();
        part(&mut circuit, "Q1", ["GH", "VBUS", "PHASE"]);
        part(&mut circuit, "Q2", ["GL", "PHASE", "GND"]);
        part(&mut circuit, "Q3", ["GL", "PHASE", "GND"]);
        let composer = Composer::new(&circuit, true, false, (200 * G, 100 * G));
        assert!(composer.legs(&[0, 1, 2]).is_empty());
        assert_eq!(composer.legs(&[0, 1]), [[0, 1]]);
    }
}
