//! Groups the pins of plain rectangular symbols by function: supplies on
//! top, grounds at the bottom, pins of one net and buses side by side.
//! Imported symbols often list the pins in package order instead.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::{Path, Polygon};
use foilfern_core::library::LibraryBaseElement;
use foilfern_core::library::sym::Symbol;
use foilfern_core::project::schematic::import_appearance::ImportAppearance;
use foilfern_core::project::{
    Mutation, NetSignalId, SchematicId, SymbolGeometry, SymbolPinGeometry,
};
use foilfern_core::types::{
    Alignment, Angle, HAlign, Layer, Length, Point, UnsignedLength, Uuid, VAlign,
};

use super::layout::Role;
use super::tile::{Bounds, G, P, up};
use super::{is_ground, nm, point, symbols_by_library};
use crate::editor::Transaction;
use crate::error::Result;

/// Smaller symbols keep their pins.
const MIN_PINS: usize = 5;
/// Artwork up to this size decorates a box (a pin 1 dot, contact marks).
const DECORATION: i64 = 3_200_000;

struct PinInfo {
    uuid: Uuid,
    name: String,
    at: P,
    vertical: bool,
    net: Option<NetSignalId>,
}

pub(super) fn arrange(
    tx: &mut Transaction<'_>,
    schematic: SchematicId,
    roles: &BTreeMap<NetSignalId, Role>,
) -> Result<Vec<Uuid>> {
    let mut changed = Vec::new();
    for (library, symbols) in symbols_by_library(tx.project(), schematic)? {
        let p = tx.project();
        // The embedded symbol is shared by all its users in the project.
        let users = p
            .schematics()
            .iter()
            .flat_map(|s| s.symbols().values())
            .filter(|s| {
                s.resolve(p.view())
                    .is_ok_and(|r| r.lib_symbol.metadata().uuid() == library)
            })
            .count();
        let [id] = symbols.as_slice() else { continue };
        if users != 1 {
            continue;
        }
        let Some(sheet) = p.schematic(schematic) else {
            continue;
        };
        let Some(symbol) = sheet.symbols().get(id) else {
            continue;
        };
        let lib = symbol.resolve(p.view())?.lib_symbol;
        // Without a visible name only its place tells which pin is which.
        let appearance = ImportAppearance::load(p, sheet);
        let captions = appearance.pin_names.get(&symbol.uuid());
        let unnamed = symbol.pins(p.view())?.iter().any(|pin| {
            let caption = captions.and_then(|names| names.get(&pin.uuid()));
            pin.net().is_some()
                && caption
                    .map_or_else(|| pin.name(), String::as_str)
                    .trim()
                    .is_empty()
        });
        if unnamed {
            continue;
        }
        let nets: BTreeMap<Uuid, NetSignalId> = symbol
            .pins(p.view())?
            .iter()
            .filter_map(|pin| Some((pin.uuid(), pin.net()?)))
            .collect();
        let name = |net: &NetSignalId| {
            p.circuit()
                .net_signal(*net)
                .map(|n| n.name().to_string())
                .unwrap_or_default()
        };
        let pins: Vec<PinInfo> = lib
            .pins()
            .iter()
            .map(|pin| PinInfo {
                uuid: pin.uuid(),
                name: pin.name().to_string(),
                at: nm(pin.position()),
                vertical: matches!(
                    pin.rotation().mapped_to_0_360deg(),
                    Angle::DEG90 | Angle::DEG270
                ),
                net: nets.get(&pin.uuid()).copied(),
            })
            .collect();
        if pins.len() < MIN_PINS || !is_box(lib) {
            continue;
        }
        let connector = matches!(
            symbol
                .name(p.view())?
                .trim_end_matches(|c: char| c.is_ascii_digit()),
            "J" | "P" | "CN" | "CON" | "X"
        );
        let Some((left, right)) = sides(&pins, connector, &name, roles) else {
            continue;
        };
        let geometry = geometry(library, &pins, &left, &right);
        tx.apply(Mutation::SetLibrarySymbolGeometry(geometry))?;
        changed.push(library);
    }
    Ok(changed)
}

/// A rectangle with nothing but small marks in it.
fn is_box(symbol: &Symbol) -> bool {
    let sizes: Vec<(bool, Bounds)> = symbol
        .polygons()
        .iter()
        .filter(|p| p.layer() == Layer::SYMBOL_OUTLINES)
        .filter_map(|p| {
            let points: BTreeSet<P> = p.path().vertices().iter().map(|v| nm(v.pos)).collect();
            let straight = p.path().vertices().iter().all(|v| v.angle == Angle::DEG0);
            let b = Bounds::of(points.iter().copied())?;
            let corners = [(b.x0, b.y0), (b.x0, b.y1), (b.x1, b.y0), (b.x1, b.y1)];
            let rectangle =
                straight && points.len() == 4 && corners.iter().all(|c| points.contains(c));
            Some((rectangle, b))
        })
        .collect();
    let large: Vec<_> = sizes
        .iter()
        .filter(|(_, b)| b.width() > DECORATION || b.height() > DECORATION)
        .collect();
    symbol.images().is_empty()
        && matches!(large.as_slice(), [(true, _)])
        && symbol
            .circles()
            .iter()
            .all(|c| c.diameter().to_nm() <= DECORATION)
}

type Rows = Vec<Vec<usize>>;

/// Pins of the left and right side in groups from the top, or `None` to
/// keep the symbol.
fn sides(
    pins: &[PinInfo],
    connector: bool,
    name: &dyn Fn(&NetSignalId) -> String,
    roles: &BTreeMap<NetSignalId, Role>,
) -> Option<(Rows, Rows)> {
    // Contacts known by number only keep the order of the part.
    let number = |pin: &PinInfo| pin.name.parse::<u32>().ok();
    if pins.iter().all(|pin| number(pin).is_some()) {
        if !pins.iter().any(|pin| pin.vertical) {
            return None;
        }
        let mut order: Vec<usize> = (0..pins.len()).collect();
        order.sort_by_key(|i| number(&pins[*i]));
        return Some((Vec::new(), vec![order]));
    }
    let mut order: Vec<usize> = (0..pins.len()).collect();
    order.sort_by_key(|i| (pins[*i].at.0, -pins[*i].at.1));
    let mut nets: Vec<(NetSignalId, Vec<usize>)> = Vec::new();
    let mut unused = Vec::new();
    for i in order {
        match pins[i].net {
            None => unused.push(i),
            Some(net) => match nets.iter_mut().find(|(n, _)| *n == net) {
                Some((_, list)) => list.push(i),
                None => nets.push((net, vec![i])),
            },
        }
    }
    let role = |net: &NetSignalId| roles.get(net).copied().unwrap_or(Role::Signal);
    let mut rails: Rows = Vec::new();
    let mut outputs: Rows = Vec::new();
    let mut grounds = Vec::new();
    let mut families: Vec<(String, Vec<String>, Vec<usize>)> = Vec::new();
    for (net, list) in nets {
        let label = name(&net);
        match role(&net) {
            Role::Ground => grounds.extend(list),
            Role::Rail => {
                let output = list
                    .iter()
                    .any(|i| pins[*i].name.to_ascii_uppercase().contains("OUT"));
                if output { &mut outputs } else { &mut rails }.push(list);
            }
            Role::Signal => {
                let key = family(&label);
                match families.iter_mut().find(|(k, ..)| *k == key) {
                    Some((_, labels, all)) => {
                        labels.push(label);
                        all.extend(list);
                    }
                    None => families.push((key, vec![label], list)),
                }
            }
        }
    }
    let mut left: Rows = Vec::new();
    let mut right: Rows = Vec::new();
    if connector {
        right.extend(rails);
        right.extend(outputs);
        right.extend(families.into_iter().map(|(_, _, list)| list));
        right.push(unused);
        right.push(grounds);
    } else {
        left.extend(rails);
        right.extend(outputs);
        for (_, labels, list) in families {
            let control = labels.iter().any(|l| is_control(l))
                || list.iter().any(|i| is_control(&pins[*i].name));
            if control { &mut left } else { &mut right }.push(list);
        }
        // Unused pins fill the shorter side.
        let rows = |side: &Rows| side.iter().map(|g| g.len() + 1).sum::<usize>();
        let (l, r) = (rows(&left) + grounds.len(), rows(&right));
        let on_left = (r + unused.len())
            .saturating_sub(l)
            .div_ceil(2)
            .min(unused.len());
        let rest = unused.split_off(on_left);
        left.push(unused);
        right.push(rest);
        left.push(grounds);
    }
    left.retain(|g| !g.is_empty());
    right.retain(|g| !g.is_empty());
    Some((left, right))
}

/// Nets of one bus or port share a family: `USB_DP`/`USB_DM`,
/// `I2C_SDA`/`I2C_SCL`, `CC1`/`CC2`.
fn family(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    let mut base = upper.trim_end_matches(['+', '-']);
    for suffix in [
        "_DP", "_DM", "_DN", "_D", "_P", "_N", "_SDA", "_SCL", "SWDIO", "SWCLK", "SWDCLK", "SWO",
        "_TX", "_RX", "_TXD", "_RXD", "_MOSI", "_MISO", "_SCK", "_CS", "_INT",
    ] {
        if let Some(rest) = base.strip_suffix(suffix) {
            base = rest;
            break;
        }
    }
    base.trim_end_matches(|c: char| c.is_ascii_digit())
        .trim_end_matches('_')
        .to_owned()
}

fn is_control(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    ["RST", "RESET", "BOOT", "OSC", "XTAL", "SHDN"]
        .iter()
        .any(|key| name.contains(key))
        || ["EN", "FB", "CE"].contains(&name.as_str())
        || ["XC", "XL"].iter().any(|key| {
            name.strip_prefix(key)
                .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
        })
}

fn geometry(symbol: Uuid, pins: &[PinInfo], left: &Rows, right: &Rows) -> SymbolGeometry {
    let height =
        |side: &Rows| side.iter().map(Vec::len).sum::<usize>() + side.len().saturating_sub(1);
    let rows = height(left).max(height(right)) as i64;
    let widest = |side: &Rows| {
        side.iter()
            .flatten()
            .map(|i| pins[*i].name.chars().count() as i64)
            .max()
            .unwrap_or(0)
    };
    let mut half = up((widest(left) + widest(right)) * 600_000 + 2_500_000).max(2 * G);
    if left.is_empty() || right.is_empty() {
        half = up((widest(left) + widest(right)) * 600_000 + 2_000_000).max(2 * G);
    }
    let top = rows / 2 * G;
    let mut moved = BTreeMap::new();
    let length = UnsignedLength::new(Length::new(G)).unwrap_or(UnsignedLength::ZERO);
    for (side, s) in [(left, -1), (right, 1)] {
        let mut row = 0;
        for (k, group) in side.iter().enumerate() {
            // Grounds sit at the bottom edge.
            let ground = k + 1 == side.len() && k > 0 && {
                group.iter().all(|i| pins[*i].net.is_some()) && is_ground_group(pins, group)
            };
            if ground {
                row = row.max(rows - group.len() as i64);
            }
            for i in group {
                moved.insert(
                    pins[*i].uuid,
                    SymbolPinGeometry {
                        position: point((s * (half + G), top - row * G)),
                        rotation: if s < 0 { Angle::DEG0 } else { Angle::DEG180 },
                        length,
                        name_position: Point::new(Length::new(G + 762_000), Length::ZERO),
                        name_rotation: Angle::DEG0,
                        name_alignment: Alignment::new(HAlign::Left, VAlign::Center),
                    },
                );
                row += 1;
            }
            row += 1;
        }
    }
    let outline = Path::rect(point((-half, top - rows * G)), point((half, top + G)));
    SymbolGeometry {
        symbol,
        pins: moved,
        polygons: vec![Polygon::new(
            Uuid::new_random(),
            Layer::SYMBOL_OUTLINES,
            UnsignedLength::new(Length::new(254_000)).unwrap_or(UnsignedLength::ZERO),
            false,
            true,
            outline,
        )]
        .into(),
        circles: Default::default(),
    }
}

/// Whether a group of pins is a ground by its pin names (`GND`, `VSS`) or
/// a shared net of several such pins.
fn is_ground_group(pins: &[PinInfo], group: &[usize]) -> bool {
    group.iter().any(|i| {
        let name = pins[*i].name.to_ascii_uppercase();
        is_ground(&name) || name.starts_with("GND") || name.starts_with("VSS") || name == "EP"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nets_of_one_bus_are_one_family() {
        for (a, b) in [
            ("USB_DP", "USB_DM"),
            ("I2C_SDA", "I2C_SCL"),
            ("CC1", "CC2"),
            ("SWDIO", "SWCLK"),
            ("PA0", "PA7"),
        ] {
            assert_eq!(family(a), family(b), "{a} {b}");
        }
        assert_ne!(family("LED_USER"), family("I2C_SDA"));
    }

    #[test]
    fn control_inputs_are_told_from_ports() {
        for name in ["NRST", "BOOT0", "EN", "XC1", "OSC_IN"] {
            assert!(is_control(name), "{name}");
        }
        for name in ["PA0", "LED_EN_A", "SDA", "XCLK"] {
            assert!(!is_control(name), "{name}");
        }
    }
}
