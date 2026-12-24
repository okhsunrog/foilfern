//! Draws a whole schematic page from its circuit (no upstream counterpart:
//! upstream users arrange symbols by hand).
//!
//! [`ComposeSchematic`] keeps the circuit and replaces the drawing. Parts
//! are arranged in titled blocks, supplies are drawn with supply symbols
//! (rails above, grounds below), support parts hang at the pins they belong
//! to, decoupling capacitors share common rails, and pins of plain
//! rectangular symbols are grouped by function. No crate lays out circuit
//! diagrams with these conventions: general graph layout puts supplies and
//! grounds anywhere.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::{
    Junction, NetLabel, NetLine, NetLineAnchor, Path, Polygon, Text, Vertex,
};
use foilfern_core::library::LibraryBaseElement;
use foilfern_core::project::schematic::{Schematic, SchematicNetSegment};
use foilfern_core::project::{
    ComponentInstanceId, ComponentSignalRef, LibraryElementKind, Mutation, NetSegmentRef,
    NetSignalId, Project, SchematicId, SchematicMutation, SymbolId, SymbolRef,
};
use foilfern_core::types::{
    Alignment, Angle, CircuitIdentifier, HAlign, Layer, Length, Point, PositiveLength,
    UnsignedLength, Uuid, VAlign,
};
use foilfern_i18n::tr;

use super::component::{AddComponent, MoveSymbol, RemoveComponent, SymbolPlacement, ensure};
use super::placement::{is_frame, library_symbol_rect, natural_cmp, placed_symbol_rect};
use super::resolve;
use super::schematic::net_label_orientation;
use super::schematic_tidy::polish;
use super::wiring::{AssignNet, ConnectNet, supply_signal};
use crate::editor::{Command, Transaction};
use crate::error::{Error, Result};

mod layout;
mod pins;
mod tile;

use layout::{Circuit, Composer, Gate, Group, Part, Pin, Role};
use tile::{Bounds, G, P, Side, Tile, down};

/// Supply symbols of the official "LibrePCB Base" library.
const SUPPLY_GND: &str = "8076f6be-bfab-4fc1-9772-5d54465dd7e1";
const SUPPLY_VCC: &str = "58c3c6cd-11eb-4557-aa3f-d3e05874afde";

/// A titled group of components drawn together.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ComposeBlock {
    /// Title above the block.
    pub title: String,
    /// Its components.
    pub components: Vec<ComponentInstanceId>,
}

/// Replaces the drawing of a schematic page (see the
/// [module docs](self)). The circuit, its nets and the boards are kept.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ComposeSchematic {
    /// The page (default: the first one).
    #[serde(default)]
    pub schematic: Option<SchematicId>,
    /// Functional blocks in reading order. Components without a block join
    /// the one they are wired to.
    #[serde(default)]
    pub blocks: Vec<ComposeBlock>,
    /// Further supply nets drawn with a symbol above the circuit. Common
    /// names (`+3V3`, `VBUS`, `VCC`) are recognized.
    #[serde(default)]
    pub rails: Vec<NetSignalId>,
    /// Groups the pins of plain rectangular symbols by function. Changes
    /// the project's copy of symbols used by a single component.
    pub arrange_pins: bool,
    /// Draws a frame around each block.
    pub frames: bool,
}

impl Default for ComposeSchematic {
    fn default() -> Self {
        Self {
            schematic: None,
            blocks: Vec::new(),
            rails: Vec::new(),
            arrange_pins: true,
            frames: true,
        }
    }
}

/// Result of [`ComposeSchematic`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ComposedSchematic {
    /// The page.
    pub schematic: Option<SchematicId>,
    /// The blocks as drawn: title and component names.
    pub blocks: Vec<(String, Vec<String>)>,
    /// Number of supply symbols.
    pub supplies: usize,
    /// Number of net labels.
    pub labels: usize,
    /// Embedded symbols with rearranged pins.
    pub arranged_symbols: Vec<Uuid>,
    /// Width and height of the drawing.
    pub size: (Length, Length),
    /// Hints.
    pub warnings: Vec<String>,
}

/// Whether a net name is a ground.
fn is_ground(name: &str) -> bool {
    matches!(
        name.trim_start_matches('/').to_ascii_uppercase().as_str(),
        "GND" | "VSS" | "0V" | "AGND" | "DGND" | "PGND" | "GNDA" | "GNDD" | "GNDPWR" | "EARTH"
    )
}

/// Whether a net name is a common supply rail.
fn is_rail(name: &str) -> bool {
    let name = name.trim_start_matches('/').to_ascii_uppercase();
    if name.starts_with('+') {
        return true;
    }
    if let Some(digits) = name.split('V').next()
        && !digits.is_empty()
        && digits.len() < name.len()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    // A measured, detected or switched supply is a signal: VBUS_SENSE.
    let words = name.split(['_', '-', '.']).skip(1);
    let signal = [
        "SENSE", "SNS", "SEN", "DET", "DETECT", "DIV", "MON", "MEAS", "ADC", "FB", "EN", "PG",
        "GOOD", "OK", "FLT", "FAULT", "OVP", "UVLO", "ILIM",
    ];
    if words.clone().any(|word| signal.contains(&word)) {
        return false;
    }
    [
        "VBUS", "VCC", "VDD", "VIN", "VBAT", "VSYS", "VOUT", "VEXT", "VMOT",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

fn point(p: P) -> Point {
    Point::new(Length::new(p.0), Length::new(p.1))
}

fn nm(p: Point) -> P {
    (p.x.to_nm(), p.y.to_nm())
}

fn height(nanometers: i64) -> Result<PositiveLength> {
    Ok(PositiveLength::new(Length::new(nanometers))?)
}

impl Command for ComposeSchematic {
    type Output = ComposedSchematic;

    fn text(&self) -> String {
        tr!("CmdMoveSelectedSchematicItems", "Move Schematic Items")
    }

    fn execute(self, tx: &mut Transaction<'_>) -> Result<ComposedSchematic> {
        let schematic = resolve::schematic(tx.project(), self.schematic)?.id();
        let mut result = ComposedSchematic {
            schematic: Some(schematic),
            ..Default::default()
        };
        if !sheet(tx.project(), schematic)?.bus_segments().is_empty() {
            return Err(Error::InvalidArgument(
                "Pages with buses cannot be composed. Arrange them with design_preview.".into(),
            ));
        }
        let nets_before = signal_nets(tx.project());
        clear(tx, schematic)?;
        let roles = roles(tx.project(), &self.rails);
        if self.arrange_pins {
            result.arranged_symbols = pins::arrange(tx, schematic, &roles)?;
        }
        let supply_symbols = match supply_library(tx) {
            Ok(()) => true,
            Err(Error::NotInLibrarySource { .. }) => {
                result.warnings.push(
                    "Supply symbols need the \"LibrePCB Base\" library (library_install); supplies are drawn with net labels.".into(),
                );
                false
            }
            Err(error) => return Err(error),
        };
        let (circuit, components) = read(tx.project(), schematic, roles)?;
        if circuit.parts.is_empty() {
            return Err(Error::InvalidArgument(
                "The page has no components to arrange.".into(),
            ));
        }
        let given = self.given(tx.project(), &components)?;
        let page = page(tx.project(), schematic)?;
        let mut composer = Composer::new(
            &circuit,
            supply_symbols,
            self.frames,
            (page.width(), page.height()),
        );
        let groups = composer.groups(&given);
        let drawing = composer.compose(&groups);
        result.blocks = groups
            .iter()
            .map(|g| {
                let parts = g.parts.iter().map(|i| circuit.parts[*i].name.clone());
                (g.title.clone(), parts.collect())
            })
            .collect();
        let bounds = drawing.bounds();
        result.size = (Length::new(bounds.width()), Length::new(bounds.height()));
        if page.framed && (bounds.width() > page.width() || bounds.height() > page.height()) {
            let mm = |v: i64| v as f64 / 1e6;
            result.warnings.push(format!(
                "The drawing is {:.0} x {:.0} mm, but the sheet frame has room for {:.0} x {:.0} mm. Use a larger frame or move blocks to another page.",
                mm(bounds.width()),
                mm(bounds.height()),
                mm(page.width()),
                mm(page.height()),
            ));
        }
        let offset = (
            down(page.area.x0 - bounds.x0),
            down(page.area.y1 - bounds.y1),
        );
        draw(tx, schematic, drawing, offset, &mut result)?;
        let notes = move_notes(tx, schematic, bounds.moved(offset))?;
        if notes > 0 {
            result.warnings.push(format!(
                "Moved {notes} page note(s) below the drawing. Remove headings which the block titles replace."
            ));
        }
        finish(tx, schematic, &mut result)?;
        // The layout works with estimated text sizes. Repair what still
        // touches in the rendered page, such as legends within an imported
        // symbol. A conflict it cannot solve stays for the review.
        match tx.with_savepoint(|tx| polish(tx, schematic)) {
            Ok(symbols) if !symbols.is_empty() => result.warnings.push(format!(
                "Moved overlapping pin names of {} embedded symbol(s), shared by all their project instances.",
                symbols.len()
            )),
            Ok(_) | Err(Error::InvalidArgument(_)) => {}
            Err(error) => return Err(error),
        }
        let supplies: BTreeSet<ComponentInstanceId> = supply_components(tx.project());
        let kept = |nets: &BTreeMap<ComponentSignalRef, Option<NetSignalId>>| {
            nets.iter()
                .filter(|(s, _)| !supplies.contains(&s.component))
                .map(|(s, n)| (*s, *n))
                .collect::<BTreeMap<_, _>>()
        };
        let after = kept(&signal_nets(tx.project()));
        if nets_before
            .iter()
            .any(|(signal, net)| after.get(signal).is_some_and(|now| now != net))
        {
            return Err(Error::InvalidArgument(
                "Composing changed circuit connectivity; the operation was rolled back.".into(),
            ));
        }
        Ok(result)
    }
}

impl ComposeSchematic {
    fn given(&self, p: &Project, components: &[ComponentInstanceId]) -> Result<Vec<Group>> {
        let mut seen = BTreeSet::new();
        self.blocks
            .iter()
            .map(|block| {
                let parts = block
                    .components
                    .iter()
                    .map(|id| {
                        let name = || resolve::component_name(p, *id);
                        let index = components.iter().position(|c| c == id).ok_or_else(|| {
                            Error::InvalidArgument(format!(
                                "{} of block \"{}\" has no symbol on this page.",
                                name(),
                                block.title
                            ))
                        })?;
                        if !seen.insert(index) {
                            return Err(Error::InvalidArgument(format!(
                                "{} is listed in more than one block.",
                                name()
                            )));
                        }
                        Ok(index)
                    })
                    .collect::<Result<_>>()?;
                Ok(Group {
                    title: block.title.clone(),
                    parts,
                })
            })
            .collect()
    }
}

fn sheet(p: &Project, id: SchematicId) -> Result<&Schematic> {
    p.schematic(id)
        .ok_or_else(|| Error::not_found("Schematic", id))
}

fn signal_nets(p: &Project) -> BTreeMap<ComponentSignalRef, Option<NetSignalId>> {
    p.circuit()
        .component_instances()
        .iter()
        .flat_map(|(id, c)| {
            c.signals().iter().map(|(signal, s)| {
                (
                    ComponentSignalRef {
                        component: *id,
                        signal: *signal,
                    },
                    s.net(),
                )
            })
        })
        .collect()
}

fn supply_components(p: &Project) -> BTreeSet<ComponentInstanceId> {
    p.circuit()
        .component_instances()
        .keys()
        .copied()
        .filter(|id| supply_signal(p, *id).is_some())
        .collect()
}

/// Removes wires, supply symbols, frames and titles of an earlier
/// composition.
fn clear(tx: &mut Transaction<'_>, schematic: SchematicId) -> Result<()> {
    let s = sheet(tx.project(), schematic)?;
    let segments: Vec<_> = s.net_segments().keys().copied().collect();
    let frames: Vec<(Uuid, Bounds)> = s
        .polygons()
        .values()
        .filter(|p| p.layer() == Layer::SCHEMATIC_GUIDE)
        .filter_map(|p| {
            Some((
                p.uuid(),
                Bounds::of(p.path().vertices().iter().map(|v| nm(v.pos)))?,
            ))
        })
        .collect();
    // A title sits in the top left corner of its frame.
    let titles: Vec<Uuid> = s
        .texts()
        .values()
        .filter(|t| t.layer() == Layer::SCHEMATIC_COMMENTS)
        .filter(|t| {
            let at = nm(t.position());
            frames
                .iter()
                .any(|(_, f)| at == (f.x0 + 2_000_000, f.y1 - 4_200_000))
        })
        .map(Text::uuid)
        .collect();
    let supplies: BTreeSet<ComponentInstanceId> = s
        .symbols()
        .values()
        .map(|symbol| symbol.component())
        .filter(|id| supply_signal(tx.project(), *id).is_some())
        .collect();
    for segment in segments {
        tx.apply(Mutation::Schematic(SchematicMutation::RemoveNetSegment(
            NetSegmentRef { schematic, segment },
        )))?;
    }
    for (polygon, _) in frames {
        tx.apply(Mutation::Schematic(SchematicMutation::RemovePolygon {
            schematic,
            polygon,
        }))?;
    }
    for text in titles {
        tx.apply(Mutation::Schematic(SchematicMutation::RemoveText {
            schematic,
            text,
        }))?;
    }
    for component in supplies {
        tx.run(RemoveComponent {
            component: component.into(),
        })?;
    }
    Ok(())
}

fn roles(p: &Project, rails: &[NetSignalId]) -> BTreeMap<NetSignalId, Role> {
    p.circuit()
        .net_signals()
        .iter()
        .map(|(id, net)| {
            let name = net.name().as_str();
            let role = if is_ground(name) {
                Role::Ground
            } else if rails.contains(id) || is_rail(name) {
                Role::Rail
            } else {
                Role::Signal
            };
            (*id, role)
        })
        .collect()
}

/// Makes the supply components available in the project library.
fn supply_library(tx: &mut Transaction<'_>) -> Result<()> {
    for id in [SUPPLY_GND, SUPPLY_VCC] {
        let id = supply_uuid(id)?;
        if tx.project().library().component(&id).is_none() {
            ensure(tx, LibraryElementKind::Component, id, &mut Vec::new())?;
        }
    }
    Ok(())
}

fn supply_uuid(id: &str) -> Result<Uuid> {
    id.parse()
        .map_err(|_| Error::InvalidArgument("Invalid supply component UUID.".into()))
}

/// Reads the parts of the page, sorted by name.
fn read(
    p: &Project,
    schematic: SchematicId,
    roles: BTreeMap<NetSignalId, Role>,
) -> Result<(Circuit, Vec<ComponentInstanceId>)> {
    let s = sheet(p, schematic)?;
    let mut parts: BTreeMap<ComponentInstanceId, Part> = BTreeMap::new();
    for (id, symbol) in s.symbols() {
        if is_frame(p, schematic, *id)? {
            continue;
        }
        let component = p
            .circuit()
            .component_instance(symbol.component())
            .ok_or_else(|| Error::not_found("Component", symbol.component()))?;
        let resolved = symbol.resolve(p.view())?;
        let lib = resolved.lib_symbol;
        let nets: BTreeMap<Uuid, NetSignalId> = symbol
            .pins(p.view())?
            .iter()
            .filter_map(|pin| Some((pin.uuid(), pin.net()?)))
            .collect();
        let pins = lib
            .pins()
            .iter()
            .map(|pin| {
                let out = Point::new(Length::new(-1_000_000), Length::ZERO)
                    .rotated(pin.rotation(), Point::ORIGIN);
                Pin {
                    at: nm(pin.position()),
                    out: (out.x.to_nm().signum(), out.y.to_nm().signum()),
                    net: nets.get(&pin.uuid()).copied(),
                }
            })
            .collect();
        let rect = library_symbol_rect(lib, false);
        let full = Bounds::new(nm(rect.min), nm(rect.max));
        let body = Bounds::of(
            lib.polygons()
                .iter()
                .filter(|p| p.layer() == Layer::SYMBOL_OUTLINES)
                .flat_map(|p| p.path().vertices().iter().map(|v| nm(v.pos))),
        )
        .unwrap_or(full);
        parts
            .entry(symbol.component())
            .or_insert_with(|| Part {
                name: component.name().to_string(),
                value: component.value().to_owned(),
                gates: Vec::new(),
            })
            .gates
            .push(Gate {
                symbol: *id,
                pins,
                body,
                full,
            });
    }
    let mut parts: Vec<_> = parts.into_iter().collect();
    parts.sort_by(|a, b| natural_cmp(&a.1.name, &b.1.name));
    let (ids, parts) = parts.into_iter().unzip();
    let names = p
        .circuit()
        .net_signals()
        .iter()
        .map(|(id, net)| (*id, net.name().to_string()))
        .collect();
    Ok((
        Circuit {
            parts,
            names,
            roles,
        },
        ids,
    ))
}

/// The area for the drawing.
struct Page {
    area: Bounds,
    /// Whether the page has a sheet frame.
    framed: bool,
}

impl Page {
    fn width(&self) -> i64 {
        self.area.width()
    }

    fn height(&self) -> i64 {
        self.area.height()
    }
}

/// The room inside the sheet frame above its title block, or a landscape
/// page from the usual top left corner.
fn page(p: &Project, schematic: SchematicId) -> Result<Page> {
    for id in sheet(p, schematic)?.symbols().keys() {
        if is_frame(p, schematic, *id)? {
            let frame = placed_symbol_rect(p, schematic, *id, false)?;
            let frame = Bounds::new(nm(frame.min), nm(frame.max));
            return Ok(Page {
                area: Bounds {
                    x0: frame.x0 + 2 * G,
                    y0: frame.y0 + 8 * G,
                    x1: frame.x1 - 2 * G,
                    y1: frame.y1 - 2 * G,
                },
                framed: true,
            });
        }
    }
    Ok(Page {
        area: Bounds::new((5 * G, 80 * G), (5 * G + 141 * G, -20 * G)),
        framed: false,
    })
}

fn draw(
    tx: &mut Transaction<'_>,
    schematic: SchematicId,
    drawing: Tile,
    offset: P,
    result: &mut ComposedSchematic,
) -> Result<()> {
    let mut tile = Tile::default();
    tile.add(drawing, offset);
    for placed in &tile.symbols {
        tx.run(MoveSymbol {
            symbol: placed.symbol,
            position: Some(point(placed.at)),
            rotation: Some(Angle::DEG90 * i32::from(placed.turns)),
            mirrored: Some(placed.mirrored),
        })?;
        let s = sheet(tx.project(), schematic)?;
        let texts: Vec<Text> = s.symbols()[&placed.symbol]
            .texts()
            .values()
            .cloned()
            .collect();
        for mut text in texts {
            let (at, side) = match text.layer() {
                _ if text.locked() => continue,
                Layer::SYMBOL_NAMES => placed.name,
                Layer::SYMBOL_VALUES => placed.value,
                _ => continue,
            };
            text.set_position(point(at));
            text.set_rotation(Angle::DEG0);
            text.set_align(Alignment::new(
                match side {
                    Side::Left => HAlign::Left,
                    Side::Center => HAlign::Center,
                    Side::Right => HAlign::Right,
                },
                VAlign::Center,
            ));
            tx.apply(Mutation::Schematic(SchematicMutation::UpdateSymbolText {
                symbol: SymbolRef {
                    schematic,
                    symbol: placed.symbol,
                },
                text,
            }))?;
        }
    }
    for (net, at) in &tile.supplies {
        add_supply(tx, schematic, *net, *at)?;
    }
    result.supplies = tile.supplies.len();
    result.labels = wire(tx, schematic, &tile)?;
    for frame in &tile.frames {
        let corners = [
            (frame.x0, frame.y0),
            (frame.x1, frame.y0),
            (frame.x1, frame.y1),
            (frame.x0, frame.y1),
            (frame.x0, frame.y0),
        ];
        let path = Path::new(
            corners
                .into_iter()
                .map(|c| Vertex::new(point(c), Angle::DEG0))
                .collect(),
        );
        tx.apply(Mutation::Schematic(SchematicMutation::AddPolygon {
            schematic,
            polygon: Polygon::new(
                Uuid::new_random(),
                Layer::SCHEMATIC_GUIDE,
                UnsignedLength::new(Length::new(200_000))?,
                false,
                false,
                path,
            ),
        }))?;
    }
    for (title, at) in &tile.notes {
        tx.apply(Mutation::Schematic(SchematicMutation::AddText {
            schematic,
            text: Text::new(
                Uuid::new_random(),
                Layer::SCHEMATIC_COMMENTS,
                title.clone(),
                point(*at),
                Angle::DEG0,
                height(2_500_000)?,
                Alignment::new(HAlign::Left, VAlign::Bottom),
                false,
            ),
        }))?;
    }
    Ok(())
}

/// Places a supply symbol of `net` with its pin at `at`.
fn add_supply(
    tx: &mut Transaction<'_>,
    schematic: SchematicId,
    net: NetSignalId,
    at: P,
) -> Result<()> {
    let name = tx
        .project()
        .circuit()
        .net_signal(net)
        .ok_or_else(|| Error::not_found("Net", net))?
        .name()
        .clone();
    let id = supply_uuid(if is_ground(name.as_str()) {
        SUPPLY_GND
    } else {
        SUPPLY_VCC
    })?;
    let added = tx.run(AddComponent {
        value: Some(name.to_string()),
        place: Some(SymbolPlacement {
            schematic: Some(schematic),
            position: Point::ORIGIN,
            rotation: Angle::DEG0,
            mirrored: false,
            gate_offset: None,
        }),
        ..AddComponent::new(id)
    })?;
    let (signal, _) = supply_signal(tx.project(), added.component)
        .ok_or_else(|| Error::InvalidArgument("The supply component has no net name.".into()))?;
    let symbol = added
        .symbols
        .first()
        .copied()
        .ok_or(Error::ComponentWithoutSymbols(id))?;
    let pin = sheet(tx.project(), schematic)?.symbols()[&symbol]
        .pins(tx.project().view())?
        .first()
        .map(|pin| pin.position())
        .ok_or(Error::ComponentWithoutSymbols(id))?;
    tx.run(MoveSymbol {
        symbol,
        position: Some(point(at) - pin),
        rotation: None,
        mirrored: None,
    })?;
    assign(tx, name, signal)
}

fn assign(
    tx: &mut Transaction<'_>,
    net: CircuitIdentifier,
    signal: ComponentSignalRef,
) -> Result<()> {
    tx.run(AssignNet(ConnectNet {
        net: Some(net),
        signals: vec![signal],
        max_wire_length: None,
    }))?;
    Ok(())
}

/// Draws the wires and labels as net segments. Returns the number of labels.
fn wire(tx: &mut Transaction<'_>, schematic: SchematicId, tile: &Tile) -> Result<usize> {
    let p = tx.project();
    let s = sheet(p, schematic)?;
    let mut pins: BTreeMap<(NetSignalId, P), Vec<NetLineAnchor>> = BTreeMap::new();
    for symbol in s.symbols().values() {
        for pin in symbol.pins(p.view())? {
            if let Some(net) = pin.net() {
                pins.entry((net, nm(pin.position())))
                    .or_default()
                    .push(pin.anchor());
            }
        }
    }
    let mut lines: BTreeMap<NetSignalId, Vec<(P, P)>> = BTreeMap::new();
    for (net, path) in &tile.wires {
        let list = lines.entry(*net).or_default();
        list.extend(
            path.windows(2)
                .filter(|w| w[0] != w[1])
                .map(|w| (w[0], w[1])),
        );
    }
    let mut count = 0;
    let mut segments = Vec::new();
    for (net, lines) in lines {
        if let Some((a, b)) = lines.iter().find(|(a, b)| a.0 != b.0 && a.1 != b.1) {
            return Err(Error::InvalidArgument(format!(
                "Internal layout error: slanted wire {a:?} to {b:?}."
            )));
        }
        let labels: Vec<_> = tile.labels.iter().filter(|l| l.net == net).collect();
        // Split the wires where others end, at pins and at labels.
        let points: BTreeSet<P> = lines
            .iter()
            .flat_map(|(a, b)| [*a, *b])
            .chain(pins.keys().filter(|(n, _)| *n == net).map(|(_, at)| *at))
            .chain(labels.iter().map(|l| l.at))
            .collect();
        let mut edges: BTreeSet<(P, P)> = BTreeSet::new();
        for (a, b) in lines {
            let r = Bounds::new(a, b);
            let on: Vec<P> = points
                .iter()
                .copied()
                .filter(|p| r.x0 <= p.0 && p.0 <= r.x1 && r.y0 <= p.1 && p.1 <= r.y1)
                .collect();
            edges.extend(on.windows(2).map(|w| (w[0], w[1])));
        }
        let mut rest = edges;
        while let Some(first) = rest.pop_first() {
            let mut part = vec![first];
            let mut reached = BTreeSet::from([first.0, first.1]);
            loop {
                let next: Vec<_> = rest
                    .iter()
                    .copied()
                    .filter(|(a, b)| reached.contains(a) || reached.contains(b))
                    .collect();
                if next.is_empty() {
                    break;
                }
                for edge in next {
                    rest.remove(&edge);
                    reached.extend([edge.0, edge.1]);
                    part.push(edge);
                }
            }
            let mut segment = SchematicNetSegment::new(Uuid::new_random(), net);
            let mut anchors: BTreeMap<P, NetLineAnchor> = BTreeMap::new();
            for at in &reached {
                let here = pins.get(&(net, *at)).map_or(&[][..], Vec::as_slice);
                let anchor = if let [pin] = here {
                    *pin
                } else {
                    let junction = Junction::new(Uuid::new_random(), point(*at));
                    let anchor = NetLineAnchor::Junction(junction.uuid());
                    segment.insert_junction(junction);
                    for pin in here {
                        segment.insert_line(line(*pin, anchor));
                    }
                    anchor
                };
                anchors.insert(*at, anchor);
            }
            for (a, b) in part {
                segment.insert_line(line(anchors[&a], anchors[&b]));
            }
            for label in labels.iter().filter(|l| reached.contains(&l.at)) {
                let along = (
                    label.at.0 + label.along.0 * G,
                    label.at.1 + label.along.1 * G,
                );
                let (rotation, mirrored) = net_label_orientation(point(label.at), point(along));
                segment.insert_label(NetLabel::new(
                    Uuid::new_random(),
                    point(label.at),
                    rotation,
                    mirrored,
                ));
                count += 1;
            }
            segments.push(segment);
        }
    }
    for segment in segments {
        tx.apply(Mutation::Schematic(SchematicMutation::AddNetSegment {
            schematic,
            segment,
        }))?;
    }
    Ok(count)
}

fn line(a: NetLineAnchor, b: NetLineAnchor) -> NetLine {
    NetLine::new(
        Uuid::new_random(),
        SchematicNetSegment::default_line_width(),
        a,
        b,
    )
}

/// Connects pins the layout did not reach, such as the doubled pads of a
/// push button, and labels pieces of a net without a visible name.
fn finish(
    tx: &mut Transaction<'_>,
    schematic: SchematicId,
    result: &mut ComposedSchematic,
) -> Result<()> {
    let p = tx.project();
    let s = sheet(p, schematic)?;
    let mut open: BTreeMap<NetSignalId, Vec<ComponentSignalRef>> = BTreeMap::new();
    for (id, symbol) in s.symbols() {
        for pin in symbol.pins(p.view())? {
            if let Some(net) = pin.net()
                && s.pin_net_segment(*id, pin.uuid()).is_none()
            {
                open.entry(net).or_default().push(pin.signal());
            }
        }
    }
    for (net, mut signals) in open {
        let p = tx.project();
        let s = sheet(p, schematic)?;
        let owners: BTreeSet<ComponentInstanceId> = signals.iter().map(|s| s.component).collect();
        // Offer the drawn pins of the same parts as ends for a short wire.
        for symbol in s.symbols().values() {
            if owners.contains(&symbol.component()) {
                for pin in symbol.pins(p.view())? {
                    if pin.net() == Some(net) && !signals.contains(&pin.signal()) {
                        signals.push(pin.signal());
                    }
                }
            }
        }
        let name = p
            .circuit()
            .net_signal(net)
            .map(|n| n.name().clone())
            .ok_or_else(|| Error::not_found("Net", net))?;
        let drawn = ConnectNet {
            net: Some(name),
            signals,
            max_wire_length: UnsignedLength::new(Length::new(15_240_000)).ok(),
        }
        .redraw(tx, schematic)?;
        result.labels += drawn.labels;
        result.warnings.extend(drawn.warnings);
    }
    Ok(())
}

/// Moves page notes below the drawing. Returns their number.
fn move_notes(tx: &mut Transaction<'_>, schematic: SchematicId, area: Bounds) -> Result<usize> {
    let s = sheet(tx.project(), schematic)?;
    let titles: BTreeSet<P> = s
        .polygons()
        .values()
        .filter(|p| p.layer() == Layer::SCHEMATIC_GUIDE)
        .filter_map(|p| Bounds::of(p.path().vertices().iter().map(|v| nm(v.pos))))
        .map(|f| (f.x0 + 2_000_000, f.y1 - 4_200_000))
        .collect();
    let mut notes: Vec<Text> = s
        .texts()
        .values()
        .filter(|t| !t.locked() && !titles.contains(&nm(t.position())))
        .cloned()
        .collect();
    // Notes outside the drawing stay where they are.
    notes.retain(|t| {
        let at = nm(t.position());
        area.x0 - G <= at.0 && at.0 <= area.x1 && area.y0 - G <= at.1 && at.1 <= area.y1 + G
    });
    notes.sort_by_key(|t| {
        let at = nm(t.position());
        (-at.1, at.0)
    });
    let count = notes.len();
    let mut y = area.y0 - 2 * G;
    for mut text in notes {
        y -= text.height().to_nm();
        text.set_position(point((area.x0, y)));
        text.set_rotation(Angle::DEG0);
        text.set_align(Alignment::new(HAlign::Left, VAlign::Bottom));
        y -= G;
        tx.apply(Mutation::Schematic(SchematicMutation::UpdateText {
            schematic,
            text,
        }))?;
    }
    Ok(count)
}

/// The symbols of `schematic` by embedded library symbol.
fn symbols_by_library(
    p: &Project,
    schematic: SchematicId,
) -> Result<BTreeMap<Uuid, Vec<SymbolId>>> {
    let mut map: BTreeMap<Uuid, Vec<SymbolId>> = BTreeMap::new();
    for (id, symbol) in sheet(p, schematic)?.symbols() {
        let lib = symbol.resolve(p.view())?.lib_symbol;
        map.entry(lib.metadata().uuid()).or_default().push(*id);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supply_names_are_recognized_without_catching_signals() {
        for name in ["+3V3", "VBUS", "3V3", "5V", "VDDA", "VBAT_SW", "/VCC"] {
            assert!(is_rail(name), "{name}");
        }
        for name in ["VREF", "SDA", "3", "V", "EN_5V", "LED_USER", "NRST"]
            .into_iter()
            .chain(["VBUS_SENSE", "VBUS_FS_DET", "VBAT_DIV", "VOUT_FB", "VCC_EN"])
        {
            assert!(!is_rail(name), "{name}");
        }
        assert!(is_ground("GND") && is_ground("AGND") && !is_ground("GND_SENSE"));
    }
}
