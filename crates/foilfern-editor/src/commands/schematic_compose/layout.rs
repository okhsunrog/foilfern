//! Placement of the composer (hand-written, deterministic, no upstream
//! counterpart). Parts between two nets are drawn on *lanes*: a horizontal
//! wire from a pin of a larger part with pull-ups above, loads below and
//! series parts inline. Lanes are stacked beside the part in pin order and
//! joined to their pins by nested bends, so they never cross. A lane that
//! would need a long bend is drawn apart and joined by its net label.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::{NetSignalId, SymbolId};
use foilfern_core::types::{Angle, Length, Point};
use foilfern_core::utils::transform::Transform;

use super::tile::{Bounds, G, Label, P, Placed, Side, Tile, down, nearest, spread, text, up};

mod legs;

/// Longest vertical bend between a pin and its lane.
const MAX_BEND: i64 = 9 * G;
/// Height of a supply symbol with its text.
const SUPPLY: i64 = 5_600_000;
/// Most capacitors drawn on the supply lane of a small part.
const LANE_CAPACITORS: usize = 3;
/// Parts with more pins get their decoupling capacitors as a bank.
const SMALL_PART: usize = 8;

/// A pin in symbol coordinates.
#[derive(Debug, Clone)]
pub(super) struct Pin {
    pub at: P,
    /// Unit direction from the body outwards.
    pub out: P,
    pub net: Option<NetSignalId>,
}

/// One symbol of a part.
#[derive(Debug, Clone)]
pub(super) struct Gate {
    pub symbol: SymbolId,
    pub pins: Vec<Pin>,
    /// Outline without pins.
    pub body: Bounds,
    /// Outline with pins.
    pub full: Bounds,
}

impl Gate {
    /// The gate after quarter turns.
    fn turned(&self, turns: u8) -> Self {
        let bounds = |b: Bounds| {
            Bounds::new(
                map((b.x0, b.y0), turns, false),
                map((b.x1, b.y1), turns, false),
            )
        };
        Self {
            symbol: self.symbol,
            pins: self
                .pins
                .iter()
                .map(|pin| Pin {
                    at: map(pin.at, turns, false),
                    out: map(pin.out, turns, false),
                    net: pin.net,
                })
                .collect(),
            body: bounds(self.body),
            full: bounds(self.full),
        }
    }
}

/// A component on the page.
#[derive(Debug, Clone)]
pub(super) struct Part {
    pub name: String,
    pub value: String,
    pub gates: Vec<Gate>,
}

impl Part {
    fn prefix(&self) -> &str {
        self.name.trim_end_matches(|c: char| c.is_ascii_digit())
    }

    /// A crystal or transistor serves a larger part but has parts of its own.
    fn is_companion(&self) -> bool {
        matches!(self.prefix(), "Y" | "XTAL" | "Q")
    }

    fn pins(&self) -> usize {
        self.gates.iter().map(|g| g.pins.len()).sum()
    }

    fn nets(&self) -> BTreeSet<NetSignalId> {
        self.gates
            .iter()
            .flat_map(|g| g.pins.iter().filter_map(|p| p.net))
            .collect()
    }

    /// A two-terminal part, possibly with doubled pads (a push button).
    fn two_terminal(&self) -> Option<[NetSignalId; 2]> {
        let large = ["U", "IC", "J", "P", "CN", "CON", "X", "K", "TP", "H", "BT"];
        if self.gates.len() != 1 || self.pins() > 4 || large.contains(&self.prefix()) {
            return None;
        }
        <[NetSignalId; 2]>::try_from(self.nets().into_iter().collect::<Vec<_>>()).ok()
    }
}

/// How a net is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Signal,
    /// Supply symbol above.
    Rail,
    /// Supply symbol below.
    Ground,
}

/// The circuit of the page.
#[derive(Debug, Clone, Default)]
pub(super) struct Circuit {
    pub parts: Vec<Part>,
    pub names: BTreeMap<NetSignalId, String>,
    pub roles: BTreeMap<NetSignalId, Role>,
}

/// A titled group of parts (indices into [`Circuit::parts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Group {
    pub title: String,
    pub parts: Vec<usize>,
}

/// Parts on one net, sorted by their direction.
#[derive(Debug, Default, Clone)]
struct Branches {
    up: Vec<usize>,
    down: Vec<usize>,
    series: Vec<usize>,
}

impl Branches {
    fn is_empty(&self) -> bool {
        self.up.is_empty() && self.down.is_empty() && self.series.is_empty()
    }
}

/// A wire from a pin to parts beside the symbol.
#[derive(Debug, Clone)]
struct Lane {
    from: P,
    net: NetSignalId,
    /// Decoupling capacitors of a supply pin.
    capacitors: Vec<usize>,
}

/// Lanes moving together: the tile and the lanes with their heights in it.
struct Bundle {
    tile: Tile,
    lanes: Vec<(Lane, i64)>,
    shape: (usize, usize, usize),
}

pub(super) struct Composer<'a> {
    circuit: &'a Circuit,
    two: BTreeMap<usize, [NetSignalId; 2]>,
    /// Larger parts by net.
    reached: BTreeMap<NetSignalId, BTreeSet<usize>>,
    supply_symbols: bool,
    frames: bool,
    /// Width and height of the page, for its proportions.
    page: (i64, i64),
    used: BTreeSet<usize>,
    members: BTreeSet<usize>,
    /// Pins of parts on a net which are wired to the next part of a leg.
    joined: BTreeSet<(usize, NetSignalId)>,
}

impl<'a> Composer<'a> {
    pub fn new(circuit: &'a Circuit, supply_symbols: bool, frames: bool, page: (i64, i64)) -> Self {
        let two: BTreeMap<_, _> = circuit
            .parts
            .iter()
            .enumerate()
            .filter_map(|(i, part)| Some((i, part.two_terminal()?)))
            .collect();
        let mut reached: BTreeMap<_, BTreeSet<usize>> = BTreeMap::new();
        for (i, part) in circuit.parts.iter().enumerate() {
            if !two.contains_key(&i) {
                for net in part.nets() {
                    reached.entry(net).or_default().insert(i);
                }
            }
        }
        Self {
            circuit,
            two,
            reached,
            supply_symbols,
            frames,
            page,
            used: BTreeSet::new(),
            members: BTreeSet::new(),
            joined: BTreeSet::new(),
        }
    }

    fn role(&self, net: NetSignalId) -> Role {
        self.circuit
            .roles
            .get(&net)
            .copied()
            .unwrap_or(Role::Signal)
    }

    fn signal(&self, net: NetSignalId) -> bool {
        self.role(net) == Role::Signal
    }

    fn label_width(&self, net: NetSignalId) -> i64 {
        text(self.circuit.names.get(&net).map_or("", String::as_str))
    }

    fn stub(&self, net: NetSignalId) -> i64 {
        up(self.label_width(net) + 600_000).max(2 * G)
    }

    fn other(&self, part: usize, net: NetSignalId) -> NetSignalId {
        let [a, b] = self.two[&part];
        if a == net { b } else { a }
    }

    /// Two-terminal parts of the block which are not drawn yet.
    fn branches(&self, net: NetSignalId) -> Branches {
        let mut result = Branches::default();
        for (&part, nets) in &self.two {
            if !nets.contains(&net) || self.used.contains(&part) || !self.members.contains(&part) {
                continue;
            }
            match self.role(self.other(part, net)) {
                Role::Ground => result.down.push(part),
                Role::Rail => result.up.push(part),
                Role::Signal => result.series.push(part),
            }
        }
        result
    }

    /// Marks a supply at a wire end.
    fn supply(&self, t: &mut Tile, net: NetSignalId, at: P) {
        let ground = self.role(net) == Role::Ground;
        let s = if ground { -1 } else { 1 };
        if self.supply_symbols {
            t.supplies.push((net, at));
            let w = (self.label_width(net) / 2).max(2_000_000);
            t.boxes
                .push(Bounds::new((at.0 - w, at.1), (at.0 + w, at.1 + s * SUPPLY)));
        } else {
            self.vertical_label(t, net, at, s);
        }
    }

    /// A vertical wire with a label from `at` upwards (`s` = 1) or
    /// downwards.
    fn vertical_label(&self, t: &mut Tile, net: NetSignalId, at: P, s: i64) {
        let end = (at.0, at.1 + s * self.stub(net));
        t.wire(net, &[at, end]);
        t.labels.push(Label {
            net,
            at: end,
            along: (0, -s),
        });
        t.boxes.push(Bounds::new(
            (at.0 - 2_000_000, at.1),
            (at.0 + 500_000, end.1),
        ));
    }

    /// The pose in which the pins of `net` and the other net follow each
    /// other in the direction `dir`: turns, mirrored and both pins.
    fn orient(&self, part: usize, net: NetSignalId, dir: P) -> (u8, bool, P, P) {
        let gate = &self.circuit.parts[part].gates[0];
        type Key = (bool, i64, i64, i64, bool, u8);
        let mut best: Option<(Key, u8, bool, P, P)> = None;
        for mirrored in [false, true] {
            for turns in 0..4 {
                let map = |p: P| map(p, turns, mirrored);
                for a in gate.pins.iter().filter(|p| p.net == Some(net)) {
                    for b in gate
                        .pins
                        .iter()
                        .filter(|p| p.net.is_some() && p.net != Some(net))
                    {
                        let (pa, pb, out) = (map(a.at), map(b.at), map(a.out));
                        let d = (pb.0 - pa.0, pb.1 - pa.1);
                        let along = d.0 * dir.0 + d.1 * dir.1;
                        let aside = (d.0 * dir.1).abs() + (d.1 * dir.0).abs();
                        // Pin lines leave the body against `dir`. A push
                        // button hangs upright, its contacts to the sides.
                        let facing = out.0 * dir.0 + out.1 * dir.1;
                        let facing = if gate.pins.len() == 4 && dir.0 == 0 {
                            facing.abs()
                        } else {
                            facing
                        };
                        let key = (along <= 0, facing, aside, -along, mirrored, turns);
                        if best.is_none_or(|(k, ..)| key < k) {
                            best = Some((key, turns, mirrored, pa, pb));
                        }
                    }
                }
            }
        }
        best.map_or((0, false, (0, 0), (0, 0)), |(_, t, m, a, b)| (t, m, a, b))
    }

    /// A two-terminal part whose pin on `net` is at the origin, and the
    /// position of its other pin.
    fn part(&mut self, part: usize, net: NetSignalId, dir: P) -> (Tile, P) {
        let (tile, end, _) = self.part_with_twins(part, net, dir);
        (tile, end)
    }

    /// As [`part()`](Self::part), with the positions of doubled pads: those
    /// beside the pin on `net` and those beside the other pin.
    fn part_with_twins(&mut self, part: usize, net: NetSignalId, dir: P) -> (Tile, P, [Vec<P>; 2]) {
        self.used.insert(part);
        let (turns, mirrored, a, b) = self.orient(part, net, dir);
        let p = &self.circuit.parts[part];
        let gate = &p.gates[0];
        let full = Bounds::new(
            map((gate.full.x0, gate.full.y0), turns, mirrored),
            map((gate.full.x1, gate.full.y1), turns, mirrored),
        );
        let (cx, cy) = ((full.x0 + full.x1) / 2, (full.y0 + full.y1) / 2);
        let w = text(&p.name).max(text(&p.value));
        let (name, value, boxes) = if dir.0 == 0 {
            let x = full.x1 + 1_000_000;
            (
                ((x, cy + 1_300_000), Side::Left),
                ((x, cy - 1_300_000), Side::Left),
                full.union(Bounds::new((x, cy - 2_600_000), (x + w, cy + 2_600_000))),
            )
        } else {
            let above = full.y1 + 1_600_000;
            let below = full.y0 - 1_600_000;
            (
                ((cx, above), Side::Center),
                ((cx, below), Side::Center),
                full.union(Bounds::new(
                    (cx - w / 2, below - 1_300_000),
                    (cx + w / 2, above + 1_300_000),
                )),
            )
        };
        let mut t = Tile::default();
        t.symbols.push(Placed {
            symbol: gate.symbol,
            at: (0, 0),
            turns,
            mirrored,
            name,
            value,
        });
        t.boxes.push(boxes);
        let mut moved = Tile::default();
        moved.add(t, (-a.0, -a.1));
        let twins = [(a, true), (b, false)].map(|(at, near)| {
            gate.pins
                .iter()
                .filter(|p| p.net.is_some_and(|n| (n == net) == near))
                .map(|p| map(p.at, turns, mirrored))
                .filter(|p| *p != at && p.1 == at.1)
                .map(|p| (p.0 - a.0, p.1 - a.1))
                .collect()
        });
        (moved, (b.0 - a.0, b.1 - a.1), twins)
    }

    /// A part hanging from the origin on `net` with everything behind it.
    fn hanging(&mut self, part: usize, net: NetSignalId, upwards: bool) -> Tile {
        let s = if upwards { 1 } else { -1 };
        let other = self.other(part, net);
        let mut t = Tile::default();
        let (drawn, end, [near, far]) = self.part_with_twins(part, net, (0, s));
        t.wire(net, &[(0, 0), (0, s * G)]);
        t.add(drawn, (0, s * G));
        let end = (end.0, end.1 + s * G);
        let tail = (end.0, end.1 + s * G);
        // Doubled pads are tied in line with the wires of the part.
        for x in near.into_iter().map(|p| p.0) {
            t.wire(net, &[(x, s * G), (x, 0), (0, 0)]);
        }
        for x in far.into_iter().map(|p| p.0) {
            t.wire(other, &[(x, end.1), (x, tail.1), tail]);
        }
        match self.role(other) {
            role if (role == Role::Ground && !upwards) || (role == Role::Rail && upwards) => {
                t.wire(other, &[end, tail]);
                self.supply(&mut t, other, tail);
            }
            Role::Signal if !self.reached.contains_key(&other) => {
                let next = self.branches(other);
                let count = next.up.len() + next.down.len() + next.series.len();
                let ahead = if upwards { next.up } else { next.down };
                if count > 1 || (count == 1 && ahead.is_empty()) {
                    self.side_label(&mut t, other, end, tail);
                }
                if let Some(&next) = ahead.first() {
                    let chain = self.hanging(next, other, upwards);
                    t.add(chain, end);
                }
            }
            _ => self.side_label(&mut t, other, end, tail),
        }
        t
    }

    /// A short vertical wire ending in a horizontal label.
    fn side_label(&self, t: &mut Tile, net: NetSignalId, from: P, to: P) {
        t.wire(net, &[from, to]);
        t.labels.push(Label {
            net,
            at: to,
            along: (1, 0),
        });
        t.boxes.push(Bounds::new(
            (to.0 - 500_000, to.1 - 500_000),
            (to.0 + self.label_width(net), to.1 + 2_000_000),
        ));
    }

    /// The lane of `net` from the origin in the direction `s` along x. Its
    /// first part starts behind `lead`.
    fn lane(&mut self, net: NetSignalId, s: i64, lead: i64, capacitors: &[usize]) -> Tile {
        let mut t = Tile::default();
        let width = self.label_width(net);
        let rail = !self.signal(net);
        let mut branches = if rail {
            Branches {
                down: capacitors.to_vec(),
                ..Default::default()
            }
        } else {
            self.branches(net)
        };
        for part in branches
            .up
            .iter()
            .chain(&branches.down)
            .chain(&branches.series)
        {
            self.used.insert(*part);
        }
        let mut cursor = lead;
        if rail {
            let at = (s * (lead + 2 * G), 0);
            self.supply(&mut t, net, at);
            cursor += 2 * G;
        } else {
            t.labels.push(Label {
                net,
                at: (0, 0),
                along: (s, 0),
            });
            t.boxes.push(Bounds::new((0, 0), (s * width, 2_000_000)));
            cursor = cursor.max(self.stub(net));
        }
        let mut end = cursor;
        let mut first = true;
        branches.up.reverse();
        branches.down.reverse();
        while !branches.up.is_empty() || !branches.down.is_empty() {
            let mut pair = Tile::default();
            if let Some(part) = branches.up.pop() {
                let part = self.hanging(part, net, true);
                pair.add(part, (0, 0));
            }
            if let Some(part) = branches.down.pop() {
                let part = self.hanging(part, net, false);
                pair.add(part, (0, 0));
            }
            let b = pair.bounds();
            let (near, far) = if s > 0 { (-b.x0, b.x1) } else { (b.x1, -b.x0) };
            // A tie of doubled pads runs along the lane and clears its label.
            let tie = pair
                .wires
                .iter()
                .flat_map(|(_, points)| points)
                .filter(|p| p.1 == 0)
                .map(|p| -s * p.0)
                .max()
                .unwrap_or(0);
            let x = if first {
                up((cursor + tie).max(lead + near + 800_000))
            } else {
                up(cursor + near + 800_000)
            };
            first = false;
            t.add(pair, (s * x, 0));
            end = x;
            cursor = x + far;
        }
        if let Some(&part) = branches.series.first() {
            // Further series parts get lanes of their own.
            for other in &branches.series[1..] {
                self.used.remove(other);
            }
            let (drawn, far) = self.part(part, net, (s, 0));
            let b = drawn.bounds();
            let near = if s > 0 { -b.x0 } else { b.x1 };
            let x = if first {
                cursor
            } else {
                up(cursor + near.max(0))
            };
            t.add(drawn, (s * x, 0));
            end = x;
            let next = self.other(part, net);
            let rest = self.lane(next, s, 0, &[]);
            t.add(rest, (s * x + far.0, far.1));
        }
        t.wire(net, &[(0, 0), (s * end, 0)]);
        t.boxes.push(Bounds::new((0, -400_000), (s * end, 400_000)));
        t
    }

    /// Capacitors between two supplies on common rails.
    fn bank(&mut self, rail: NetSignalId, capacitors: &[usize]) -> Tile {
        let mut t = Tile::default();
        let ground = self.other(capacitors[0], rail);
        let mut x = 0;
        let mut ends = Vec::new();
        for (i, &part) in capacitors.iter().enumerate() {
            let (drawn, far) = self.part(part, rail, (0, -1));
            let b = drawn.bounds();
            if i > 0 {
                x = up(x - b.x0 + 1_000_000);
            }
            t.add(drawn, (x, 0));
            ends.push((x, (x + far.0, far.1)));
            x += b.x1;
        }
        let bottom = ends.iter().map(|(_, e)| e.1).min().unwrap_or(0) - G;
        for &(x, end) in &ends {
            t.wire(rail, &[(x, 0), (x, G)]);
            t.wire(ground, &[end, (end.0, bottom)]);
        }
        let (first, last) = (ends[0], ends[ends.len() - 1]);
        t.wire(rail, &[(first.0, G), (last.0, G)]);
        t.wire(ground, &[(first.1.0, bottom), (last.1.0, bottom)]);
        self.supply(&mut t, rail, (first.0, G));
        self.supply(&mut t, ground, (first.1.0, bottom));
        t
    }

    /// A larger part with the lanes beside it. Lanes without room follow as
    /// separate tiles.
    fn anchor(
        &mut self,
        part: usize,
        gate: usize,
        capacitors: &BTreeMap<NetSignalId, Vec<usize>>,
    ) -> (Tile, Vec<NetSignalId>) {
        let p = &self.circuit.parts[part];
        // The label of a test pad reads horizontally.
        let turns = match p.gates[gate].pins.as_slice() {
            [pin] => (0..4)
                .find(|turns| map(pin.out, *turns, false) == (1, 0))
                .unwrap_or(0),
            _ => 0,
        };
        let turned = p.gates[gate].turned(turns);
        let gate = &turned;
        let origin = origin(gate);
        let mv = |p: P| (p.0 + origin.0, p.1 + origin.1);
        let body = gate.body.moved(origin);
        let mut t = Tile::default();
        t.boxes.push(gate.full.moved(origin));
        let mut titled_aside = false;
        for pin in gate.pins.iter().filter(|p| p.out.0 == 0) {
            let Some(net) = pin.net else { continue };
            let at = mv(pin.at);
            let s = pin.out.1;
            titled_aside |= s > 0;
            if self.joined.contains(&(part, net)) {
                continue;
            }
            match self.role(net) {
                Role::Ground if s > 0 => self.vertical_label(&mut t, net, at, s),
                Role::Rail if s < 0 => self.vertical_label(&mut t, net, at, s),
                Role::Signal => self.vertical_label(&mut t, net, at, s),
                Role::Ground | Role::Rail => {
                    let end = (at.0, at.1 + s * G);
                    t.wire(net, &[at, end]);
                    self.supply(&mut t, net, end);
                }
            }
        }
        let mut apart = Vec::new();
        for s in [1, -1] {
            let mut pins: Vec<(P, Option<NetSignalId>)> = gate
                .pins
                .iter()
                .filter(|p| p.out.0 == s)
                .map(|p| (mv(p.at), p.net))
                .collect();
            pins.sort_by_key(|(at, _)| -at.1);
            apart.extend(self.side(&mut t, &pins, s, capacitors));
        }
        let w = text(&p.name).max(text(&p.value));
        let cx = (body.x0 + body.x1) / 2;
        if gate.pins.len() == 1 {
            // The label of a pad starts at its pin, so its name goes to the
            // other side.
            let x = body.x0 - 600_000;
            let y = (body.y0 + body.y1) / 2;
            t.boxes
                .push(Bounds::new((x - w, y - 2_600_000), (x, y + 2_600_000)));
            t.symbols.push(Placed {
                symbol: gate.symbol,
                at: origin,
                turns,
                mirrored: false,
                name: ((x, y + 1_300_000), Side::Right),
                value: ((x, y - 1_300_000), Side::Right),
            });
            return (t, apart);
        }
        let (x, side, area) = if titled_aside {
            let x = body.x1 + 600_000;
            (x, Side::Left, (x, x + w))
        } else {
            (cx, Side::Center, (cx - w / 2, cx + w / 2))
        };
        t.boxes.push(Bounds::new(
            (area.0, body.y1),
            (area.1, body.y1 + 5_000_000),
        ));
        t.symbols.push(Placed {
            symbol: gate.symbol,
            at: origin,
            turns,
            mirrored: false,
            name: ((x, body.y1 + 3_800_000), side),
            value: ((x, body.y1 + 1_500_000), side),
        });
        (t, apart)
    }

    /// Draws the pins of one side. Returns nets whose parts found no room.
    fn side(
        &mut self,
        t: &mut Tile,
        pins: &[(P, Option<NetSignalId>)],
        s: i64,
        capacitors: &BTreeMap<NetSignalId, Vec<usize>>,
    ) -> Vec<NetSignalId> {
        // Neighbors on one net are joined at the symbol.
        let mut groups: Vec<(Option<NetSignalId>, Vec<P>)> = Vec::new();
        for &(at, net) in pins {
            match groups.last_mut() {
                Some((n, points))
                    if net.is_some()
                        && *n == net
                        && points
                            .last()
                            .is_some_and(|p| p.1 - at.1 < 4 * G && p.0 == at.0) =>
                {
                    points.push(at);
                }
                _ => groups.push((net, vec![at])),
            }
        }
        let groups: Vec<(NetSignalId, Vec<P>)> = groups
            .into_iter()
            .filter_map(|(net, points)| Some((net?, points)))
            .collect();
        let Some(outer) = pins.iter().map(|(at, _)| at.0 * s).max() else {
            return Vec::new();
        };
        let before = self.used.clone();
        let mut apart: Vec<NetSignalId> = Vec::new();
        loop {
            self.used.clone_from(&before);
            let mut drawn = Tile::default();
            // Room of stubs and supplies beside the pins.
            let mut zone = 0;
            let mut lanes = Vec::new();
            let mut served = BTreeSet::new();
            for (i, (net, points)) in groups.iter().enumerate() {
                let net = *net;
                let (first, last) = (points[0], points[points.len() - 1]);
                let role = self.role(net);
                let edge = match role {
                    Role::Ground => i + 1 == groups.len(),
                    Role::Rail => i == 0,
                    Role::Signal => false,
                };
                let caps = capacitors.get(&net).cloned().unwrap_or_default();
                let lane = served.insert(net)
                    && !apart.contains(&net)
                    && match role {
                        Role::Signal => !self.branches(net).is_empty(),
                        Role::Rail => edge && caps.iter().any(|c| !self.used.contains(c)),
                        Role::Ground => false,
                    };
                let tie = if points.len() > 1 { G } else { 0 };
                if edge && self.supply_symbols && !lane {
                    let x = first.0 + s * 2 * G;
                    for p in points {
                        drawn.wire(net, &[*p, (x, p.1)]);
                    }
                    drawn.wire(net, &[(x, first.1), (x, last.1)]);
                    let end = if role == Role::Ground { last } else { first };
                    self.supply(&mut drawn, net, (x, end.1));
                    zone = zone.max(first.0 * s - outer + 2 * G + 3_000_000);
                    continue;
                }
                let from = (first.0 + s * tie, first.1);
                for p in points {
                    drawn.wire(net, &[*p, (from.0, p.1)]);
                }
                drawn.wire(net, &[from, (from.0, last.1)]);
                if lane {
                    lanes.push(Lane {
                        from,
                        net,
                        capacitors: caps,
                    });
                    zone = zone.max(from.0 * s - outer);
                } else {
                    let end = (from.0 + s * self.stub(net), from.1);
                    drawn.wire(net, &[from, end]);
                    drawn.labels.push(Label {
                        net,
                        at: end,
                        along: (-s, 0),
                    });
                    drawn.boxes.push(Bounds::new(
                        (from.0, from.1 - 300_000),
                        (end.0, from.1 + 2_000_000),
                    ));
                    zone = zone.max(end.0 * s - outer);
                }
            }
            if lanes.is_empty() {
                t.add(drawn, (0, 0));
                return apart;
            }
            let bundles = self.bundles(lanes, s);
            // An earlier lane can reach the parts of a later one, such as a
            // crystal between two pins. The later pin only needs its label.
            let empty: Vec<NetSignalId> = bundles
                .iter()
                .filter(|b| b.tile.symbols.is_empty())
                .flat_map(|b| b.lanes.iter().map(|(lane, _)| lane.net))
                .collect();
            if !empty.is_empty() {
                apart.extend(empty);
                continue;
            }
            let bounds: Vec<Bounds> = bundles.iter().map(|b| b.tile.bounds()).collect();
            let wanted: Vec<i64> = bundles.iter().map(|b| b.lanes[0].0.from.1).collect();
            let gaps: Vec<i64> = bounds
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    if i == 0 {
                        0
                    } else {
                        up(b.y1 - bounds[i - 1].y0 + 1_000_000)
                    }
                })
                .collect();
            let heights = spread(&wanted, &gaps);
            let far: Vec<usize> = (0..bundles.len())
                .filter(|i| (heights[*i] - wanted[*i]).abs() > MAX_BEND)
                .collect();
            if let (Some(&lo), Some(&hi)) = (far.first(), far.last()) {
                // Draw the tallest of the crowded lanes apart, together with
                // equal ones, so that alike circuits look alike.
                let tallest = (lo..=hi)
                    .max_by_key(|i| (bounds[*i].height(), std::cmp::Reverse(*i)))
                    .unwrap_or(lo);
                let shape = bundles[tallest].shape;
                let alike = bundles.iter().filter(|b| b.shape == shape).count() > 2;
                for (i, bundle) in bundles.iter().enumerate() {
                    if i == tallest || (alike && bundle.shape == shape) {
                        apart.extend(bundle.lanes.iter().map(|(lane, _)| lane.net));
                    }
                }
                continue;
            }
            // Nested bends: of the lanes going up the lowest bends last, of
            // those going down the highest.
            let mut ups = Vec::new();
            let mut downs = Vec::new();
            for (i, bundle) in bundles.iter().enumerate() {
                for l in 0..bundle.lanes.len() {
                    match heights[i].cmp(&wanted[i]) {
                        std::cmp::Ordering::Greater => ups.push((i, l)),
                        std::cmp::Ordering::Less => downs.insert(0, (i, l)),
                        std::cmp::Ordering::Equal => {}
                    }
                }
            }
            let start = up(outer + zone) + if zone > 0 { G } else { 0 };
            let start = if zone == 0 { outer } else { start };
            let tracks = ups.len().max(downs.len()) as i64;
            let begin = start
                + if tracks > 0 {
                    tracks * G + if zone == 0 { G } else { 0 }
                } else {
                    0
                };
            for (i, bundle) in bundles.into_iter().enumerate() {
                for (l, (lane, dy)) in bundle.lanes.iter().enumerate() {
                    let y = heights[i] + dy;
                    let track = ups
                        .iter()
                        .position(|k| *k == (i, l))
                        .or_else(|| downs.iter().position(|k| *k == (i, l)));
                    let end = (s * begin, y);
                    match track {
                        Some(k) => {
                            let x = s * (start + (k as i64 + i64::from(zone == 0)) * G);
                            drawn.wire(lane.net, &[lane.from, (x, lane.from.1), (x, y), end]);
                        }
                        None => drawn.wire(lane.net, &[lane.from, end]),
                    }
                }
                drawn.add(bundle.tile, (s * begin, heights[i]));
            }
            t.add(drawn, (0, 0));
            return apart;
        }
    }

    /// Joins neighboring lanes whose parts all hang to the same side: each
    /// starts behind the previous one, so they keep the pitch of the pins.
    fn bundles(&mut self, lanes: Vec<Lane>, s: i64) -> Vec<Bundle> {
        let mut result: Vec<Bundle> = Vec::new();
        let mut run: Vec<(Lane, bool)> = Vec::new();
        let shapes: Vec<(usize, usize, usize)> = lanes
            .iter()
            .map(|lane| {
                let b = self.branches(lane.net);
                (b.up.len(), b.down.len(), b.series.len())
            })
            .collect();
        for (lane, shape) in lanes.into_iter().zip(shapes) {
            let direction = match shape {
                (1.., 0, 0) if lane.capacitors.is_empty() => Some(true),
                (0, 1.., 0) if lane.capacitors.is_empty() => Some(false),
                _ => None,
            };
            let joins = direction.is_some_and(|d| {
                run.last()
                    .is_some_and(|(last, up)| *up == d && last.from.1 - lane.from.1 <= 2 * G)
                    && run.len() < 4
            });
            if !joins {
                result.extend(self.bundle(std::mem::take(&mut run), s));
            }
            if let Some(direction) = direction {
                run.push((lane, direction));
            } else {
                let tile = self.lane(lane.net, s, 0, &lane.capacitors);
                result.push(Bundle {
                    tile,
                    lanes: vec![(lane, 0)],
                    shape,
                });
            }
        }
        result.extend(self.bundle(run, s));
        result
    }

    fn bundle(&mut self, run: Vec<(Lane, bool)>, s: i64) -> Option<Bundle> {
        let (first, upwards) = run.first().cloned()?;
        let shape = {
            let b = self.branches(first.net);
            (b.up.len(), b.down.len(), b.series.len())
        };
        let mut tile = Tile::default();
        let mut lead = 0;
        // Pull-ups of the top lane come first, loads of the bottom lane.
        let order: Vec<usize> = if upwards {
            (0..run.len()).collect()
        } else {
            (0..run.len()).rev().collect()
        };
        for i in order {
            let lane = &run[i].0;
            let drawn = self.lane(lane.net, s, lead, &[]);
            let b = drawn.bounds();
            lead = if s > 0 { b.x1 } else { -b.x0 };
            tile.add(drawn, (0, lane.from.1 - first.from.1));
        }
        Some(Bundle {
            tile,
            lanes: run
                .iter()
                .map(|(lane, _)| (lane.clone(), lane.from.1 - first.from.1))
                .collect(),
            shape,
        })
    }

    /// Draws the tiles of one block and tells how many belong to its larger
    /// parts.
    fn block(&mut self, group: &Group) -> (Vec<Tile>, usize) {
        self.members = group.parts.iter().copied().collect();
        let anchors: Vec<usize> = group
            .parts
            .iter()
            .copied()
            .filter(|i| !self.two.contains_key(i))
            .collect();
        let mut capacitors: BTreeMap<NetSignalId, Vec<usize>> = BTreeMap::new();
        for &i in &group.parts {
            let Some(&[a, b]) = self.two.get(&i) else {
                continue;
            };
            if self.circuit.parts[i].prefix() != "C" {
                continue;
            }
            match (self.role(a), self.role(b)) {
                (Role::Rail, Role::Ground) => capacitors.entry(a).or_default().push(i),
                (Role::Ground, Role::Rail) => capacitors.entry(b).or_default().push(i),
                _ => {}
            }
        }
        // Input and output capacitors stay at a small part (a regulator)
        // unless a larger one shares the supply.
        let local: BTreeMap<_, _> = capacitors
            .iter()
            .filter(|(net, caps)| {
                caps.len() <= LANE_CAPACITORS
                    && self.supply_symbols
                    && anchors
                        .iter()
                        .filter(|a| self.circuit.parts[**a].nets().contains(net))
                        .all(|a| self.circuit.parts[*a].pins() <= SMALL_PART)
            })
            .map(|(net, caps)| (*net, caps.clone()))
            .collect();
        let mut tiles = Vec::new();
        let mut apart = Vec::new();
        // Load capacitors belong to their crystal, not to the pins it feeds.
        let mut order: Vec<usize> = (0..anchors.len()).collect();
        order.sort_by_key(|i| !self.circuit.parts[anchors[*i]].is_companion());
        let mut drawn = BTreeMap::new();
        let mut stacked = BTreeSet::new();
        for leg in self.legs(&anchors) {
            let (tile, nets) = self.leg(&leg, &local);
            let place = anchors.iter().position(|part| *part == leg[0]);
            drawn.insert((place.unwrap_or_default(), 0), tile);
            apart.extend(nets);
            stacked.extend(leg);
        }
        for i in order {
            let part = anchors[i];
            if stacked.contains(&part) {
                continue;
            }
            for gate in 0..self.circuit.parts[part].gates.len() {
                let (tile, nets) = self.anchor(part, gate, &local);
                drawn.insert((i, gate), tile);
                apart.extend(nets);
            }
        }
        tiles.extend(drawn.into_values());
        let fixed = tiles.len();
        for net in apart {
            if !self.branches(net).is_empty() {
                tiles.push(self.lane(net, 1, 0, &[]));
            }
        }
        for (rail, caps) in capacitors {
            let caps: Vec<usize> = caps
                .into_iter()
                .filter(|c| !self.used.contains(c))
                .collect();
            if !caps.is_empty() {
                tiles.push(self.bank(rail, &caps));
            }
        }
        for &part in &group.parts {
            if self.used.contains(&part) || !self.two.contains_key(&part) {
                continue;
            }
            tiles.push(self.loose(part));
        }
        (tiles, fixed)
    }

    /// A two-terminal part that no lane of the block reaches.
    fn loose(&mut self, part: usize) -> Tile {
        let [a, b] = self.two[&part];
        let supply = [a, b]
            .into_iter()
            .find(|n| self.role(*n) == Role::Rail)
            .or_else(|| [a, b].into_iter().find(|n| self.role(*n) == Role::Ground));
        if let Some(net) = supply {
            let other = self.other(part, net);
            let upwards = self.role(net) == Role::Ground;
            let next = self.branches(other);
            // Between supplies, or the start of a chain to the other supply.
            if !self.signal(other)
                || (!self.reached.contains_key(&other)
                    && next.series.is_empty()
                    && next.up.len() + next.down.len() == 2)
            {
                let mut t = self.hanging(part, net, upwards);
                self.supply(&mut t, net, (0, 0));
                return t;
            }
            return self.lane(other, 1, 0, &[]);
        }
        // Start at the end which leads elsewhere.
        let (start, _) = if self.reached.contains_key(&a) || !self.reached.contains_key(&b) {
            (a, b)
        } else {
            (b, a)
        };
        self.lane(start, 1, 0, &[])
    }

    /// Draws all blocks and arranges them on the sheet.
    pub fn compose(&mut self, groups: &[Group]) -> Tile {
        let blocks: Vec<(String, Vec<Tile>, usize)> = groups
            .iter()
            .map(|group| {
                let (tiles, fixed) = self.block(group);
                (group.title.clone(), tiles, fixed)
            })
            .collect();
        // Wide or tall blocks: whichever fill the page best.
        [(3, 2), (1, 1), (5, 4), (2, 1), (5, 2), (3, 4)]
            .into_iter()
            .map(|shape| {
                let packed = blocks
                    .iter()
                    .map(|(title, tiles, fixed)| {
                        (title.clone(), pack(tiles.clone(), *fixed, shape))
                    })
                    .collect();
                sheet(packed, self.frames, self.page)
            })
            .min_by_key(|(cost, _)| *cost)
            .map(|(_, tile)| tile)
            .unwrap_or_default()
    }

    /// Completes the blocks given by the caller: parts not mentioned join
    /// the block they are wired to; larger parts without one get their own.
    pub fn groups(&self, given: &[Group]) -> Vec<Group> {
        let parts = &self.circuit.parts;
        let mut groups = given.to_vec();
        let mut owner: BTreeMap<usize, usize> = BTreeMap::new();
        for (g, group) in groups.iter().enumerate() {
            for &part in &group.parts {
                owner.entry(part).or_insert(g);
            }
        }
        let mut pads = Vec::new();
        let mut companions = Vec::new();
        for i in (0..parts.len()).filter(|i| !self.two.contains_key(i)) {
            if owner.contains_key(&i) {
                continue;
            }
            if parts[i].pins() == 1 {
                pads.push(i);
            } else if parts[i].is_companion() {
                companions.push(i);
            } else {
                owner.insert(i, groups.len());
                let title = if parts[i].value.trim().is_empty() {
                    &parts[i].name
                } else {
                    &parts[i].value
                };
                groups.push(Group {
                    title: title.clone(),
                    parts: vec![i],
                });
            }
        }
        // A small companion joins the largest part it is wired to.
        for i in companions {
            let nets = parts[i].nets();
            let partner = nets
                .iter()
                .filter(|n| self.signal(**n))
                .flat_map(|n| &self.reached[n])
                .filter(|p| owner.contains_key(*p))
                .max_by_key(|p| (parts[**p].pins(), std::cmp::Reverse(**p)));
            let group = partner.map_or(groups.len(), |p| owner[p]);
            if group == groups.len() {
                groups.push(Group {
                    title: parts[i].value.clone(),
                    parts: vec![],
                });
            }
            groups[group].parts.push(i);
            owner.insert(i, group);
        }
        // Two-terminal parts joined by nets of their own stay together.
        let mut open: BTreeSet<usize> = self
            .two
            .keys()
            .copied()
            .filter(|i| !owner.contains_key(i))
            .collect();
        while let Some(&start) = open.iter().next() {
            let mut chain = vec![start];
            let mut nets: BTreeSet<NetSignalId> = BTreeSet::new();
            let mut home = None;
            let mut k = 0;
            while k < chain.len() {
                for net in self.two[&chain[k]] {
                    if !self.signal(net) || !nets.insert(net) || self.reached.contains_key(&net) {
                        continue;
                    }
                    for (&other, ends) in &self.two {
                        if ends.contains(&net) && !chain.contains(&other) {
                            if let Some(&g) = owner.get(&other) {
                                home = home.or(Some(g));
                            } else {
                                chain.push(other);
                            }
                        }
                    }
                }
                k += 1;
            }
            let rank = |p: &usize| {
                let kind = match parts[*p].prefix() {
                    _ if parts[*p].is_companion() => 0,
                    "U" | "IC" => 1,
                    _ => 2,
                };
                (kind, parts[*p].pins() < 3, parts[*p].pins(), *p)
            };
            let near = |nets: &mut dyn Iterator<Item = NetSignalId>| {
                nets.filter_map(|n| self.reached.get(&n))
                    .flatten()
                    .filter(|p| owner.contains_key(*p))
                    .min_by_key(|p| rank(p))
                    .map(|p| owner[p])
            };
            let supplies: BTreeSet<NetSignalId> = chain
                .iter()
                .flat_map(|i| self.two[i])
                .filter(|n| self.role(*n) == Role::Rail)
                .collect();
            let group = home
                .or_else(|| near(&mut nets.iter().copied()))
                .or_else(|| {
                    supplies
                        .iter()
                        .filter_map(|n| self.reached.get(n))
                        .flatten()
                        .filter(|p| owner.contains_key(*p))
                        .max_by_key(|p| (parts[**p].pins(), std::cmp::Reverse(**p)))
                        .map(|p| owner[p])
                })
                .or_else(|| {
                    // Without a larger part, parts on one supply stay together.
                    self.two
                        .iter()
                        .filter(|(_, ends)| ends.iter().any(|n| supplies.contains(n)))
                        .find_map(|(i, _)| owner.get(i).copied())
                })
                .unwrap_or(groups.len());
            if group == groups.len() {
                groups.push(Group {
                    title: String::new(),
                    parts: vec![],
                });
            }
            for part in chain {
                open.remove(&part);
                owner.insert(part, group);
                groups[group].parts.push(part);
            }
        }
        if !pads.is_empty() {
            groups.push(Group {
                title: "Pads".into(),
                parts: pads,
            });
        }
        groups.retain(|g| !g.parts.is_empty());
        groups
    }
}

/// Moves the pins of a gate onto the grid.
fn origin(gate: &Gate) -> P {
    gate.pins.first().map_or((0, 0), |pin| {
        (-pin.at.0.rem_euclid(G), -pin.at.1.rem_euclid(G))
    })
}

/// Maps a symbol point by a pose at the origin.
fn map(p: P, turns: u8, mirrored: bool) -> P {
    let t = Transform::new(Point::ORIGIN, Angle::DEG90 * i32::from(turns), mirrored)
        .map(&Point::new(Length::new(p.0), Length::new(p.1)));
    (t.x.to_nm(), t.y.to_nm())
}

/// Packs tiles as rectangles, the first `fixed` ones first, choosing the
/// width closest to the proportions `shape`.
fn pack(tiles: Vec<Tile>, fixed: usize, shape: (i64, i64)) -> Tile {
    let gap = (G + G / 2, G);
    let mut order: Vec<usize> = (0..tiles.len()).collect();
    let bounds: Vec<Bounds> = tiles.iter().map(Tile::bounds).collect();
    // Large detached tiles first; keep the order of equal ones.
    order.sort_by_key(|&i| {
        (
            i >= fixed,
            if i >= fixed {
                -bounds[i].height() / (4 * G)
            } else {
                0
            },
        )
    });
    let widest = bounds.iter().map(Bounds::width).max().unwrap_or(0);
    let mut best: Option<(i64, Vec<Bounds>)> = None;
    for step in 0..40 {
        let limit = widest + step * 2 * G;
        let mut placed: Vec<Bounds> = Vec::new();
        for &i in &order {
            let (w, h) = (bounds[i].width(), bounds[i].height());
            let xs: BTreeSet<i64> = std::iter::once(0)
                .chain(placed.iter().flat_map(|q| [q.x0, q.x1 + gap.0]))
                .collect();
            let tops: BTreeSet<i64> = std::iter::once(0)
                .chain(placed.iter().map(|q| q.y0 - gap.1))
                .collect();
            let spot = tops
                .iter()
                .rev()
                .flat_map(|top| xs.iter().map(move |x| (*x, *top)))
                .map(|(x, top)| Bounds::new((x, top - h), (x + w, top)))
                .find(|r| {
                    r.x1 <= limit
                        && placed.iter().all(|q| {
                            r.x1 + gap.0 <= q.x0
                                || q.x1 + gap.0 <= r.x0
                                || r.y1 + gap.1 <= q.y0
                                || q.y1 + gap.1 <= r.y0
                        })
                });
            if let Some(spot) = spot {
                placed.push(spot);
            }
        }
        if placed.len() < order.len() {
            continue;
        }
        let width = placed.iter().map(|r| r.x1).max().unwrap_or(0);
        let height = -placed.iter().map(|r| r.y0).min().unwrap_or(0);
        let cost = (width * shape.1 / shape.0).max(height) * 100 + width + height;
        if best.as_ref().is_none_or(|(c, _)| cost < *c) {
            best = Some((cost, placed));
        }
    }
    let mut result = Tile::default();
    let mut tiles: Vec<Option<Tile>> = tiles.into_iter().map(Some).collect();
    for (i, spot) in order
        .into_iter()
        .zip(best.map(|(_, p)| p).unwrap_or_default())
    {
        if let Some(tile) = tiles[i].take() {
            let b = bounds[i];
            result.add(tile, (nearest(spot.x0 - b.x0), nearest(spot.y1 - b.y1)));
        }
    }
    result
}

/// Margin inside a frame.
const MARGIN: i64 = 3_000_000;
/// Height of the title line.
const TITLE: i64 = 6_000_000;

/// Arranges the blocks in rows of columns, in their order, with aligned
/// frames in the proportions of the page. Returns the cost and the drawing.
fn sheet(blocks: Vec<(String, Tile)>, frames: bool, page: (i64, i64)) -> (i64, Tile) {
    let sizes: Vec<(i64, i64)> = blocks
        .iter()
        .map(|(title, tile)| {
            let b = tile.bounds();
            (
                up(b.width().max(text(title) * 5 / 4) + 2 * MARGIN),
                up(b.height() + 2 * MARGIN + TITLE),
            )
        })
        .collect();
    let n = blocks.len();
    let limits: BTreeSet<i64> = (0..n)
        .flat_map(|a| {
            let sizes = &sizes;
            (a..n).map(move |e| sizes[a..=e].iter().map(|s| s.0).sum::<i64>() + G * (e - a) as i64)
        })
        .collect();
    let mut best: Option<(i64, Vec<Row>)> = None;
    for limit in limits {
        let Some(rows) = rows(&sizes, limit) else {
            continue;
        };
        let width = rows.iter().map(|r| r.width).max().unwrap_or(0);
        let height = rows.iter().map(|r| r.height + G).sum::<i64>() - G;
        let page = (page.0 / 1000, page.1 / 1000);
        let cost = (width / page.0 * page.1).max(height) * 100 + width + height;
        if best.as_ref().is_none_or(|(c, _)| cost < *c) {
            best = Some((cost, rows));
        }
    }
    let (cost, rows) = best.unwrap_or_default();
    let width = rows.iter().map(|r| r.width).max().unwrap_or(0);
    let mut out = Tile::default();
    let mut tiles: Vec<Option<(String, Tile)>> = blocks.into_iter().map(Some).collect();
    let mut top = 0;
    for row in rows {
        let columns = row.columns.len() as i64;
        let extra = down((width - row.width) / columns.max(1));
        let mut x = 0;
        for (c, column) in row.columns.iter().enumerate() {
            let last = c + 1 == row.columns.len();
            let right = if last {
                width
            } else {
                x + column.width + extra
            };
            let mut y = top;
            for (k, &block) in column.blocks.iter().enumerate() {
                let bottom = if k + 1 == column.blocks.len() {
                    top - row.height
                } else {
                    y - sizes[block].1
                };
                let Some((title, tile)) = tiles[block].take() else {
                    continue;
                };
                let b = tile.bounds();
                let free = (right - x) - b.width() - 2 * MARGIN;
                let dx = nearest(x + MARGIN + free / 2 - b.x0);
                let dy = down(y - TITLE - MARGIN - b.y1);
                out.add(tile, (dx, dy));
                let frame = Bounds::new((x, y), (right, bottom));
                if frames {
                    out.frames.push(frame);
                }
                out.boxes.push(frame);
                if !title.is_empty() {
                    out.notes.push((title, (x + 2_000_000, y - 4_200_000)));
                }
                y = bottom - G;
            }
            x = right + G;
        }
        top -= row.height + G;
    }
    (cost, out)
}

#[derive(Debug, Default)]
struct Column {
    blocks: Vec<usize>,
    width: i64,
    height: i64,
}

#[derive(Debug, Default)]
struct Row {
    columns: Vec<Column>,
    width: i64,
    height: i64,
}

/// Fills rows up to `limit`; a block that fits below the previous one
/// without making the row taller goes there.
fn rows(sizes: &[(i64, i64)], limit: i64) -> Option<Vec<Row>> {
    let mut rows: Vec<Row> = vec![Row::default()];
    for (i, &(w, h)) in sizes.iter().enumerate() {
        if w > limit {
            return None;
        }
        let row = rows.last_mut()?;
        if let Some(column) = row.columns.last_mut()
            && column.height + G + h <= row.height
            && row.width - column.width + w.max(column.width) <= limit
        {
            row.width += (w - column.width).max(0);
            column.width = column.width.max(w);
            column.height += G + h;
            column.blocks.push(i);
            continue;
        }
        let column = Column {
            blocks: vec![i],
            width: w,
            height: h,
        };
        if row.columns.is_empty() {
            *row = Row {
                columns: vec![column],
                width: w,
                height: h,
            };
        } else if row.width + G + w <= limit {
            row.width += G + w;
            row.height = row.height.max(h);
            row.columns.push(column);
        } else {
            rows.push(Row {
                columns: vec![column],
                width: w,
                height: h,
            });
        }
    }
    Some(rows)
}
