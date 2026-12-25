//! Declarative schematic and board edits with a reviewed patch.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use foilfern_core::attribute::{Attribute, AttributeKey, AttributeList, AttributeType};
use foilfern_core::geometry::Text;
use foilfern_core::library::dev::PartList;
use foilfern_core::project::schematic::SchematicSymbol;
use foilfern_core::project::{
    ComponentInstanceId, ComponentSignalRef, LibraryElementKind, Mutation, NetSegmentRef,
    NetSignalId, Project, SchematicId, SchematicMutation, SymbolId, SymbolRef,
};
use foilfern_core::types::{
    Alignment, Angle, ElementName, Layer, Length, Point, PositiveLength, Uuid,
};
use foilfern_editor::commands::{
    AddComponent, AddLibraryElement, AddNet, AnchorOrientation, AutoPlaceSymbols, BlockDirection,
    DrawWirePaths, EditComponent, MoveSymbol, PIN_ROOM, PlaceAtPin, PlaceSchematicBlock, Rect,
    SymbolPlacement, SymbolStyle, WireCoordinate, WireGroup, WirePathPoint, WirePathSpec,
    WireWaypoint, assembly_with_population, connect_design_pin, is_populated, new_schematic,
};
use foilfern_editor::design_preview::{DesignEdit, DesignPreview, DesignPreviewJob};
use foilfern_editor::legend_placement::LegendCheck;
use foilfern_editor::{LibraryElementSource, OpenProject, Transaction};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::session::Session;
use crate::tools::write::Written;
use crate::{resolve, units, units::PointMm, views};

mod anchor_groups;
mod auto_layout;
mod board_layout;
mod erc;
mod no_connect;
mod parts;
mod text_placement;
mod topology;
mod work;
pub(crate) use parts::part_baseline;
use parts::{DesignPart, ManagedPart};
pub use work::CancelArgs;
pub(crate) use work::{Stage, WorkQueue};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedValue {
    /// Value at the last known baseline. A different current value is a conflict.
    expected: String,
    /// Desired value. If already present, the edit is a no-op.
    set: String,
}

// Unlike an ordinary optional field, an omitted key is never a request to
// remove a value (or to assume there was none).
fn required_nullable<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("required" = ["expected", "set"]))]
struct ManagedAttribute {
    /// Existing raw attribute value, or explicit null if absent.
    #[serde(deserialize_with = "required_nullable")]
    expected: Option<String>,
    /// New raw value, or explicit null to remove. Empty strings are values.
    #[serde(deserialize_with = "required_nullable")]
    set: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedPosition {
    /// Baseline position in millimeters.
    expected: PointMm,
    /// Desired position in millimeters.
    set: PointMm,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedRotation {
    /// Baseline angle in degrees.
    expected: f64,
    /// Desired angle in degrees.
    set: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExistingComponent {
    /// UUID of an existing component instance. Supply exactly one of uuid and designator.
    uuid: Option<String>,
    /// Designator of an existing component. Use uuid when the document must survive renames.
    designator: Option<String>,
    /// Managed designator. Bind by UUID to replay across the rename.
    name: Option<ManagedValue>,
    /// Managed value. Omission preserves the current value.
    value: Option<ManagedValue>,
    /// Managed instance attributes by key. Unlisted attributes are untouched.
    /// New values use string attributes. Updates preserve existing types and units.
    #[serde(default)]
    attributes: BTreeMap<String, ManagedAttribute>,
    /// Guarded orderable part on the existing device. Copy part_baseline
    /// from component_get or detailed component_list, then supply set.
    part: Option<ManagedPart>,
    /// Managed do-not-populate state: true removes the component from every
    /// assembly variant, false populates its selected device in all of them.
    /// Omission preserves the current assembly variants.
    do_not_populate: Option<ManagedFlag>,
    /// Managed position of its single symbol on this sheet.
    /// Omission preserves manual placement.
    position: Option<ManagedPosition>,
    /// Managed rotation of its single symbol on this sheet, in degrees.
    /// Omission preserves manual rotation.
    rotation: Option<ManagedRotation>,
    /// Managed transforms keyed by placed symbol UUID from schematic_get.
    #[serde(default)]
    symbols: BTreeMap<String, ManagedSymbol>,
    /// Managed absolute positions of symbol fields keyed by text UUID from schematic_get.
    #[serde(default)]
    text_positions: BTreeMap<String, ManagedPosition>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ManagedSymbol {
    position: Option<ManagedPosition>,
    rotation: Option<ManagedRotation>,
    mirrored: Option<ManagedMirror>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedFlag {
    /// State at the last known baseline. A different current state is a conflict.
    expected: bool,
    /// Desired state. If already present, the edit is a no-op.
    set: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ManagedMirror {
    expected: bool,
    set: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DesignDocument {
    /// Schema version. Currently 1.
    version: u32,
    /// Schematic name or UUID. Omit for a board-only document.
    schematic: Option<String>,
    /// If true, interpret schematic as an exact page name and create it if missing.
    #[serde(default)]
    create_schematic: bool,
    /// Optional time budget in milliseconds, checked between preview stages.
    pub(crate) budget_ms: Option<u64>,
    /// Include preview PNGs (default true). Disable for checked replay without
    /// drawing. Incompatible with compare_images:true or image_region.
    include_images: Option<bool>,
    /// Include before and after PNGs at a shared scale and origin.
    #[serde(default)]
    compare_images: bool,
    /// Optional crop for the paired preview images, in sheet millimeters, or board coordinates for a board-only document.
    image_region: Option<super::output::SchematicRegion>,
    /// Stable document keys bound to existing components by UUID or designator.
    #[serde(default)]
    components: BTreeMap<String, ExistingComponent>,
    /// Components to create if their stable document key has no instance.
    #[serde(default)]
    add_components: BTreeMap<String, NewComponent>,
    /// Nets to ensure before adding parts. On an empty sheet without a rename,
    /// infer new nets from add_components connections. Existing nets keep their class.
    #[serde(default)]
    add_nets: Vec<String>,
    /// Rename existing nets by UUID, preserving their connections and geometry.
    #[serde(default)]
    rename_nets: BTreeMap<String, ManagedValue>,
    /// Existing component UUIDs to remove. A missing UUID is already removed.
    #[serde(default)]
    remove_components: Vec<String>,
    /// Existing pins with explicit before and after net names; null means unconnected.
    #[serde(default)]
    pin_nets: BTreeMap<String, topology::ManagedNet>,
    /// Explicit intentional no-connect markers by key.pin. True marks an open
    /// pin, false clears its marker. Omitted pins keep their current markers.
    #[serde(default)]
    no_connects: BTreeMap<String, bool>,
    /// Required pin memberships, using `key.pin` (for example `pullup.2`).
    /// These are assertions against the existing circuit.
    #[serde(default)]
    nets: BTreeMap<String, Vec<String>>,
    /// Local physical connections on the selected sheet between existing members of a net.
    #[serde(default)]
    wire_groups: Vec<LocalWireGroup>,
    /// Add page notes. An identical note at the same position already satisfies the request.
    #[serde(default)]
    notes: Vec<PageNote>,
    /// Optional artwork for rectangular placeholders, keyed by embedded library
    /// symbol UUID (see component_get). All instances using that symbol change.
    #[serde(default)]
    symbol_styles: BTreeMap<String, Artwork>,
    /// Additional component keys to include in annotation review. Bound and
    /// newly created components are always reviewed.
    #[serde(default)]
    review_components: Vec<String>,
    /// Find a position for one symbol field within a caller-supplied area.
    place_text: Option<text_placement::PlaceText>,
    /// Bounded row/column placement of bound or newly added components.
    block: Option<SchematicBlock>,
    /// Infer anchors, local wires and missing nets from add_components.connections.
    /// Give one fixed IC a position. Supports GND shunts and independent series parts.
    /// Connectors and parts without room get labeled stubs (see auto_layout.labeled).
    /// Omit anchors, wire_groups and support coordinates.
    #[serde(default)]
    auto_layout: bool,
    /// Place newly added components beside pins of placed parts, for example
    /// a decoupling capacitor at an IC supply pin. Applied in order, only when
    /// the component is created; replay keeps later moves.
    #[serde(default)]
    anchors: Vec<PinAnchor>,
    /// Place components and establish board requirements in the same patch.
    board_layout: Option<board_layout::BoardLayout>,
    /// auto_layout fallback: labeled parts placed near the pin that their
    /// failed anchor targeted, by document key.
    #[serde(skip)]
    near_pins: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PinAnchor {
    /// add_components key of the part to place. Omit its position; it must not
    /// be a block member.
    component: String,
    /// Pin of that part which faces the target, as in wire_groups (for example "1").
    pin: String,
    /// Fixed target pin as key.pin of a bound or new component, for example "u2.DEC1".
    target: String,
    /// Optional additional key.pin targets on the same net. The primary
    /// target controls placement. The whole bank is wired together.
    #[serde(default)]
    bank_targets: Vec<String>,
    /// Initial distance between the two pins in mm (default 5.08). It grows in
    /// grid steps while the part, its fields or the straight connection would
    /// touch other items.
    distance: Option<f64>,
    /// Draw a straight automatic wire between the pins when both are on the
    /// same net and neither is listed in wire_groups (default true).
    #[serde(default = "default_true")]
    wire: bool,
    /// inline (default for one part at a pin): the part continues the pin's
    /// line. across (required when several anchors share a target): the part
    /// hangs beside the wire from the pin, its facing pin on the wire.
    orientation: Option<AnchorStyle>,
    /// Side of the wire for across parts (default down for horizontal pins,
    /// right for vertical pins). All anchors sharing a target use one side.
    side: Option<AnchorSide>,
    /// Inferred by auto_layout: a single inline part may hang across instead.
    #[serde(skip)]
    flexible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum AnchorStyle {
    #[serde(skip)]
    Series,
    #[serde(skip)]
    Row,
    Inline,
    Across,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum AnchorSide {
    Up,
    Down,
    Left,
    Right,
}

impl AnchorSide {
    fn direction(self) -> (i64, i64) {
        match self {
            Self::Up => (0, 1),
            Self::Down => (0, -1),
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SchematicBlock {
    /// Ordered bound or add_components keys. New members can specify initial
    /// rotation and fields; omit their position to let the block place them.
    members: Vec<String>,
    /// Bottom-left and top-right corners in sheet coordinates.
    min: PointMm,
    max: PointMm,
    direction: LayoutDirection,
    /// Minimum gap between members in millimeters.
    gap: f64,
    /// Optional Y (row) or X (column) coordinate in millimeters to align
    /// symbol origins, with each symbol retaining its current grid phase.
    baseline: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum LayoutDirection {
    Row,
    Column,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewComponent {
    /// Designator used on first creation.
    designator: String,
    /// Exact component UUID. Optional when device supplies it unambiguously.
    library_component: Option<String>,
    /// Exact device UUID. Omit for a schematic-only library component.
    device: Option<String>,
    /// Optional exact symbol variant UUID. Defaults to the project's norm.
    symbol_variant: Option<String>,
    value: String,
    /// Selected orderable part of this instance, not a change to the shared library.
    /// Requires a device. Omission preserves the existing assembly selection.
    part: Option<DesignPart>,
    /// Initial string attributes. Omitted keys preserve existing attributes on replay.
    #[serde(default)]
    attributes: BTreeMap<String, String>,
    /// Initial position in mm. Subsequent manual moves are retained.
    position: Option<PointMm>,
    /// Initial rotation in degrees.
    rotation: Option<f64>,
    /// Mirror the initial symbol placement.
    #[serde(default)]
    mirrored: bool,
    /// Initial fields of a single placed symbol, keyed by name, value, or text UUID.
    #[serde(default)]
    fields: BTreeMap<String, InitialField>,
    /// Maps exact physical package pads (or exact signal names for schematic-only parts) to nets.
    #[serde(default)]
    connections: BTreeMap<String, String>,
    /// Assign connections without stubs when the document supplies explicit wire groups.
    #[serde(default)]
    assign_only: bool,
    /// Create the component as do-not-populate (DNP) in every assembly variant.
    /// Initial state only; replay keeps later assembly changes.
    #[serde(default)]
    do_not_populate: bool,
}

fn design_attributes(values: &BTreeMap<String, String>) -> ToolResult<AttributeList> {
    let mut result = AttributeList::new();
    for (key, value) in values {
        if key == DESIGN_KEY {
            return Err(ToolError::invalid(
                "The design ownership attribute is reserved.",
            ));
        }
        result.push(
            Attribute::new(AttributeKey::new(key)?, AttributeType::String, value, None)
                .map_err(|e| ToolError::invalid(e.to_string()))?,
        );
    }
    Ok(result)
}

fn edit_attributes(
    key: &str,
    id: ComponentInstanceId,
    current: &AttributeList,
    edits: &BTreeMap<String, ManagedAttribute>,
    diff: &mut Vec<serde_json::Value>,
) -> ToolResult<Option<AttributeList>> {
    if edits.is_empty() {
        return Ok(None);
    }
    let mut list = current.clone();
    for (name, change) in edits {
        if name == DESIGN_KEY {
            return Err(ToolError::invalid(
                "The design ownership attribute is reserved.",
            ));
        }
        let attr_key = AttributeKey::new(name)?;
        let mut matches = list
            .iter()
            .enumerate()
            .filter(|(_, a)| a.key() == &attr_key);
        let found = matches.next();
        if matches.next().is_some() {
            return Err(ToolError::new(
                ErrorKind::Conflict,
                format!("{key}.attributes.{name} is ambiguous."),
            ));
        }
        let before = found.map(|(_, a)| a.value());
        if before == change.set.as_deref() {
            continue;
        }
        if before != change.expected.as_deref() {
            return Err(ToolError::new(
                ErrorKind::Conflict,
                format!(
                    "{key}.attributes.{name}: expected {:?}, found {before:?}, desired {:?}.",
                    change.expected, change.set
                ),
            ));
        }
        diff.push(
            json!({"component":key,"uuid":id,"field":"attributes","attribute":name,
            "before":before,"after":change.set}),
        );
        let (kind, unit) = found.map_or((AttributeType::String, None), |(_, a)| {
            (a.attribute_type(), a.unit())
        });
        let index = found.map(|(i, _)| i);
        if let Some(i) = index {
            list.take(i);
        }
        if let Some(value) = &change.set {
            let attr = Attribute::new(attr_key, kind, value, unit)
                .map_err(|e| ToolError::invalid(format!("{key}.attributes.{name}: {e}")))?;
            if let Some(i) = index {
                list.insert(i, attr);
            } else {
                list.push(attr);
            }
        }
    }
    Ok((&list != current).then_some(list))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InitialField {
    /// Offset from the final symbol origin in sheet axes, in mm.
    offset: Option<PointMm>,
    /// Absolute angle in degrees.
    rotation: Option<f64>,
    /// Text height in millimeters.
    #[serde(alias = "height_mm")]
    height: Option<f64>,
    /// Anchor of the text at its position, as reported by schematic_get
    /// texts[].align. Omit a part to keep the library value.
    align: Option<FieldAlign>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FieldAlign {
    h: Option<HorizontalAlign>,
    v: Option<VerticalAlign>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum HorizontalAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum VerticalAlign {
    Top,
    Center,
    Bottom,
}

impl FieldAlign {
    pub(crate) fn apply(
        self,
        current: foilfern_core::types::Alignment,
    ) -> foilfern_core::types::Alignment {
        use foilfern_core::types::{HAlign, VAlign};
        foilfern_core::types::Alignment {
            h: self.h.map_or(current.h, |h| match h {
                HorizontalAlign::Left => HAlign::Left,
                HorizontalAlign::Center => HAlign::Center,
                HorizontalAlign::Right => HAlign::Right,
            }),
            v: self.v.map_or(current.v, |v| match v {
                VerticalAlign::Top => VAlign::Top,
                VerticalAlign::Center => VAlign::Center,
                VerticalAlign::Bottom => VAlign::Bottom,
            }),
        }
    }
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, JsonSchema)]
#[serde(untagged)]
enum Artwork {
    Simple(SimpleArtwork),
    WithRoles(ArtworkWithRoles),
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum SimpleArtwork {
    Capacitor,
    NormallyOpenPushButton,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, JsonSchema)]
#[serde(tag = "style", rename_all = "snake_case", deny_unknown_fields)]
enum ArtworkWithRoles {
    Crystal {
        /// Two library symbol pin UUIDs for the resonator terminals.
        resonator_pins: [String; 2],
        /// Two library symbol pin UUIDs for the case terminals.
        case_pins: [String; 2],
    },
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalWireGroup {
    /// Name of an existing circuit net.
    net: String,
    /// Pins as `key.pin`, each with one symbol pin on this sheet. Required for
    /// automatic wiring. Explicit paths can infer pins from their string vertices.
    pins: Option<Vec<String>>,
    /// Optional explicit paths. Each vertex is a pin name from pins or {x,y}
    /// in mm (Y up). Use orthogonal edges. End a branch on another path to
    /// create a junction. Each group describes one connected segment.
    paths: Option<Vec<Vec<WireVertex>>>,
    /// Label position for explicit paths. With explicit paths, omit this field
    /// to draw no label. Automatic groups choose a label without this field.
    label: Option<PathWaypoint>,
}

#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
#[serde(untagged)]
enum WireVertex {
    Pin(String),
    Point(PathWaypoint),
}

#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PathWaypoint {
    x: PathCoordinate,
    y: PathCoordinate,
}

#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
#[serde(untagged)]
enum PathCoordinate {
    Absolute(f64),
    Relative(RelativeCoordinate),
}

#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RelativeCoordinate {
    /// Pin from this group's pins. This axis uses that pin's final position.
    pin: String,
    /// Optional signed offset in mm along this axis.
    #[serde(default)]
    offset: f64,
}

impl PathWaypoint {
    fn resolve(&self, pins: &[&str]) -> ToolResult<WireWaypoint> {
        let coordinate = |value: &PathCoordinate| -> ToolResult<WireCoordinate> {
            match value {
                PathCoordinate::Absolute(value) => {
                    Ok(WireCoordinate::Absolute(units::length(*value)?))
                }
                PathCoordinate::Relative(relative) => Ok(WireCoordinate::Relative {
                    pin: wire_pin_index(pins, &relative.pin)?,
                    offset: units::length(relative.offset)?,
                }),
            }
        };
        Ok(WireWaypoint {
            x: coordinate(&self.x)?,
            y: coordinate(&self.y)?,
        })
    }
}

impl LocalWireGroup {
    fn pin_names(&self) -> ToolResult<Vec<&str>> {
        if let Some(pins) = &self.pins {
            return Ok(pins.iter().map(String::as_str).collect());
        }
        let paths = self
            .paths
            .as_ref()
            .ok_or_else(|| ToolError::invalid("Automatic wire groups need a pins list."))?;
        let mut seen = BTreeSet::new();
        Ok(paths
            .iter()
            .flatten()
            .filter_map(|point| match point {
                WireVertex::Pin(pin) if seen.insert(pin.as_str()) => Some(pin.as_str()),
                _ => None,
            })
            .collect())
    }
}

fn wire_pin_index(pins: &[&str], pin: &str) -> ToolResult<usize> {
    pins.iter().position(|name| *name == pin).ok_or_else(|| {
        ToolError::invalid(format!(
            "Wire path pin {pin:?} is absent from the group pins."
        ))
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PageNote {
    text: String,
    /// Bottom-left anchor in sheet coordinates in mm.
    position: PointMm,
    /// Text height in mm.
    #[serde(alias = "height_mm")]
    height: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DesignPreviewArgs {
    /// The ID returned by design_preview in this open project.
    preview: String,
}

/// Arguments accepted by `design_apply`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DesignApplyArgs {
    /// The ID returned by design_preview in this open project.
    preview: String,
    /// Refuse a preview that adds text overlaps to the sheet. Set it in a
    /// batch, where nobody looks at the preview in between.
    #[serde(default)]
    refuse_overlaps: bool,
}

#[derive(Clone, Copy)]
enum PreviewImages {
    Omit,
    After,
    Compare(Option<(Point, Point)>),
}

impl DesignDocument {
    fn images(&self, region: Option<(Point, Point)>) -> PreviewImages {
        if self.include_images == Some(false) {
            PreviewImages::Omit
        } else if self.compare_images || region.is_some() {
            PreviewImages::Compare(region)
        } else {
            PreviewImages::After
        }
    }
}

pub(crate) struct PreviewJob {
    source_project: Weak<parking_lot::Mutex<OpenProject>>,
    source_library: Arc<dyn LibraryElementSource>,
    snapshot: DesignPreviewJob,
    document: DesignDocument,
}

pub(crate) struct PreparedPreview {
    source_project: Weak<parking_lot::Mutex<OpenProject>>,
    source_library: Arc<dyn LibraryElementSource>,
    preview: DesignPreview,
    output: ToolOutput,
    score: auto_layout::Score,
}

/// Synchronous entry point for clients which already own the session lock.
pub fn preview(session: &mut Session, doc: DesignDocument) -> ToolResult<ToolOutput> {
    let mut guard = Arc::new(WorkQueue::default()).try_start(doc.budget_ms)?;
    let job = capture(session, doc)?;
    let result = prepare(job, |stage| guard.work.checkpoint(stage)).and_then(|prepared| {
        guard.work.checkpoint(Stage::Publish)?;
        publish(session, prepared)
    });
    guard.record(&result);
    result
}

pub(crate) fn capture(session: &mut Session, doc: DesignDocument) -> ToolResult<PreviewJob> {
    if doc.version != 1 {
        return Err(ToolError::invalid("Expected design document version 1."));
    }
    if doc.include_images == Some(false) && (doc.compare_images || doc.image_region.is_some()) {
        return Err(ToolError::invalid(
            "include_images:false conflicts with compare_images:true or image_region.",
        ));
    }
    let project = session.shared_project().ok_or_else(ToolError::no_project)?;
    let editor = &session.project()?.editor;
    Ok(PreviewJob {
        source_project: Arc::downgrade(&project),
        source_library: editor.source().clone(),
        snapshot: DesignPreviewJob::capture(editor)?,
        document: doc,
    })
}

pub(crate) fn prepare(
    job: PreviewJob,
    checkpoint: impl Fn(Stage) -> ToolResult<()> + Sync,
) -> ToolResult<PreparedPreview> {
    checkpoint(Stage::Plan)?;
    let PreviewJob {
        source_project,
        source_library,
        snapshot,
        document: mut doc,
    } = job;
    if !doc.auto_layout {
        anchor_groups::expand(&mut doc)?;
        return prepare_one(
            source_project,
            source_library,
            snapshot,
            &mut doc,
            false,
            checkpoint,
        );
    }
    // A support part that cannot be placed is drawn with labels instead,
    // and the inference repeats without it. Each part degrades at most once.
    // The first inference rejects caller anchors and wire groups, so a
    // retry starts from empty ones and the caller's nets.
    let nets = doc.add_nets.clone();
    let mut degraded = BTreeMap::<String, String>::new();
    // Inferred wire groups that could not be drawn; their pins keep labels.
    let mut unwired = BTreeMap::<String, String>::new();
    let mut evidence = Vec::new();
    let mut placement_error: Option<ToolError> = None;
    loop {
        if !degraded.is_empty() || !unwired.is_empty() {
            doc.anchors.clear();
            doc.wire_groups.clear();
            doc.add_nets.clone_from(&nets);
        }
        let labeled: BTreeSet<String> = degraded.keys().cloned().collect();
        // Labeling a series part can strand its branches. Report the
        // placement failure that started the fallback instead.
        let (plans, peripherals) = match auto_layout::infer(&mut doc, &labeled) {
            Ok(inferred) => inferred,
            Err(err) => return Err(placement_error.unwrap_or(err)),
        };
        doc.wire_groups
            .retain(|group| !unwired.contains_key(&group.net));
        let mut best: Option<PreparedPreview> = None;
        let mut selected = 0;
        let mut error: Option<ToolError> = None;
        for plan in plans {
            let index = evidence.len();
            checkpoint(Stage::Plan)?;
            doc.anchors = plan.anchors;
            match prepare_one(
                source_project.clone(),
                source_library.clone(),
                snapshot.fork()?,
                &mut doc,
                plan.flip,
                &checkpoint,
            ) {
                Ok(result) => {
                    evidence.push(json!({"score":result.score}));
                    if best.as_ref().is_none_or(|old| result.score < old.score) {
                        selected = index;
                        best = Some(result);
                    }
                }
                Err(err) if err.kind == ErrorKind::InvalidArgument => {
                    evidence.push(json!({"error":err.message}));
                    error = Some(err);
                }
                Err(err) => return Err(err),
            }
            // Keep both reflections comparable. Mixed directions are recovery
            // candidates, not a reason to search past a clean placement.
            if plan.finish_pair && best.as_ref().is_some_and(|p| p.score.clean()) {
                break;
            }
        }
        if let Some(mut result) = best {
            let labeled: Vec<_> = peripherals
                .iter()
                .map(|(key, why)| json!({"component":key,"reason":why.reason()}))
                .chain(degraded.iter().map(|(key, message)| {
                    json!({"component":key,"reason":"no_clear_anchor","error":message})
                }))
                .collect();
            let unwired_nets: Vec<_> = unwired
                .iter()
                .map(|(net, message)| json!({"net":net,"error":message}))
                .collect();
            result.output.result["auto_layout"] = json!({"selected":selected,"candidates":evidence,
                "labeled":labeled,"unwired_nets":unwired_nets});
            if !unwired.is_empty() {
                let nets: Vec<_> = unwired.keys().map(String::as_str).collect();
                result.output = result.output.warn(format!(
                    "auto_layout could not draw the inferred wires of {} and labeled those pins instead. Inspect auto_layout.unwired_nets.",
                    nets.join(", ")
                ));
            }
            if !degraded.is_empty() {
                let keys: Vec<_> = degraded.keys().map(String::as_str).collect();
                result.output = result.output.warn(format!(
                    "auto_layout drew {} with labeled stubs because no clear anchor position was found. Inspect auto_layout.labeled.",
                    keys.join(", ")
                ));
            }
            return Ok(result);
        }
        let error = error.unwrap_or_else(|| ToolError::invalid("No automatic layout candidate."));
        if let Some(net) = error
            .details
            .as_ref()
            .and_then(|d| d["wire_group_net"].as_str())
            .filter(|net| !unwired.contains_key(*net))
            .map(str::to_owned)
        {
            unwired.insert(net, error.message.clone());
            placement_error.get_or_insert(error);
            continue;
        }
        // Remember where each failed part wanted to go.
        for conflict in error
            .details
            .as_ref()
            .and_then(|d| d["anchor_conflicts"].as_array())
            .into_iter()
            .flatten()
        {
            let Some(target) = conflict["target"].as_str() else {
                continue;
            };
            let keys: Vec<&str> = match conflict["failed"].as_str() {
                Some(key) => vec![key],
                None => conflict["components"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|key| key.as_str())
                    .collect(),
            };
            for key in keys {
                doc.near_pins
                    .entry(key.to_owned())
                    .or_insert_with(|| target.to_owned());
            }
        }
        // Placement conflicts list the parts of each failed anchor group.
        let failed: Vec<String> = error
            .details
            .as_ref()
            .and_then(|d| d["anchor_conflicts"].as_array())
            .into_iter()
            .flatten()
            .flat_map(|c| match c["failed"].as_str() {
                // Keep the members placed before the failed one.
                Some(key) => vec![key],
                None => c["components"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|key| key.as_str())
                    .collect(),
            })
            .filter(|key| !degraded.contains_key(*key))
            .map(str::to_owned)
            .collect();
        if failed.is_empty() {
            return Err(error);
        }
        for key in failed {
            degraded.insert(key, error.message.clone());
        }
        placement_error.get_or_insert(error);
    }
}

/// Moves the new symbols of `component` to free space just outside the
/// placed pin `target` (key.pin), where a failed anchor wanted them.
fn place_near_pin(
    tx: &mut Transaction<'_>,
    page: SchematicId,
    bindings: &BTreeMap<&str, ComponentInstanceId>,
    component: ComponentInstanceId,
    target: &str,
) -> ToolResult<()> {
    let p = tx.project();
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    let symbols: Vec<_> = sheet
        .symbols()
        .values()
        .filter(|symbol| symbol.component() == component)
        .map(|symbol| symbol.id())
        .collect();
    let near = near_pin_point(p, page, bindings, target)?;
    for symbol in symbols {
        tx.run(foilfern_editor::commands::PlaceSymbolNear { symbol, near })?;
    }
    Ok(())
}

/// Distance from `target` along its outward direction that clears the
/// wiring of other-net pins on the same symbol edge lying between `target`
/// and the other pins of `group` there, plus two grid steps for the group
/// wire. `None` if the group has no other pin on that edge or nothing lies
/// in between.
fn stub_channel(
    p: &Project,
    page: SchematicId,
    target: &PlacedPinRef,
    group: &[ComponentSignalRef],
    grid: Length,
) -> ToolResult<Option<Length>> {
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    let pins = sheet.symbols()[&target.symbol].pins(p.view())?;
    let Some(own) = pins.iter().find(|view| view.uuid() == target.pin) else {
        return Ok(None);
    };
    let rotation = own.rotation().mapped_to_0_360deg();
    let outward = (rotation + Angle::DEG180).mapped_to_0_360deg();
    let (dx, dy): (i64, i64) = if outward == Angle::DEG0 {
        (1, 0)
    } else if outward == Angle::DEG90 {
        (0, 1)
    } else if outward == Angle::DEG180 {
        (-1, 0)
    } else if outward == Angle::DEG270 {
        (0, -1)
    } else {
        return Ok(None);
    };
    let origin = own.position();
    let along = |point: Point| {
        if dx != 0 {
            point.y.to_nm()
        } else {
            point.x.to_nm()
        }
    };
    let across = |point: Point| {
        if dx != 0 {
            point.x.to_nm()
        } else {
            point.y.to_nm()
        }
    };
    let edge: Vec<_> = pins
        .iter()
        .filter(|view| {
            view.rotation().mapped_to_0_360deg() == rotation
                && across(view.position()) == across(origin)
        })
        .collect();
    let others: Vec<i64> = edge
        .iter()
        .filter(|view| view.uuid() != target.pin && group.contains(&view.signal()))
        .map(|view| along(view.position()))
        .collect();
    if others.is_empty() {
        return Ok(None);
    }
    let start = along(origin);
    let (lo, hi) = others
        .iter()
        .fold((start, start), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    let between: BTreeSet<Uuid> = edge
        .iter()
        .filter(|view| {
            let at = along(view.position());
            lo < at && at < hi && !group.contains(&view.signal())
        })
        .map(|view| view.uuid())
        .collect();
    let mut reach = 0i64;
    for segment in sheet.net_segments().values() {
        if !segment
            .connected_pins()
            .iter()
            .any(|(symbol, pin)| *symbol == target.symbol && between.contains(pin))
        {
            continue;
        }
        let points = segment
            .junctions()
            .values()
            .map(|junction| junction.position())
            .chain(segment.labels().values().map(|label| label.position()));
        for point in points {
            let delta = point - origin;
            reach = reach.max(delta.x.to_nm() * dx + delta.y.to_nm() * dy);
        }
    }
    Ok((reach > 0).then(|| Length::new(reach) + grid * 2))
}

/// A point just outside the placed pin `target` (key.pin), if it resolves.
fn near_pin_point(
    p: &Project,
    page: SchematicId,
    bindings: &BTreeMap<&str, ComponentInstanceId>,
    target: &str,
) -> ToolResult<Option<Point>> {
    let Ok(pin) = placed_pin(p, page, bindings, target) else {
        return Ok(None);
    };
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    let Some(view) = sheet.symbols()[&pin.symbol]
        .pins(p.view())?
        .into_iter()
        .find(|view| view.uuid() == pin.pin)
    else {
        return Ok(None);
    };
    // A pin points into its symbol; the free side is the opposite way.
    let outward = (view.rotation() + Angle::DEG180).mapped_to_0_360deg();
    let (dx, dy) = if outward == Angle::DEG0 {
        (1, 0)
    } else if outward == Angle::DEG90 {
        (0, 1)
    } else if outward == Angle::DEG180 {
        (-1, 0)
    } else if outward == Angle::DEG270 {
        (0, -1)
    } else {
        return Ok(None);
    };
    let reach = Length::new(10_160_000);
    Ok(Some(view.position() + Point::new(reach * dx, reach * dy)))
}

/// Reasons why a legend text is not clear, for other tool modules.
pub(crate) fn legend_blocked_by(
    check: &LegendCheck,
    unknown_devices: &[Uuid],
) -> Vec<&'static str> {
    board_layout::legend::blocked_by(check, unknown_devices)
}

/// Dimensions of names in mm, by default as small as is usual or as the
/// rules of the board allow.
pub(crate) fn legend_style(
    board: &foilfern_core::project::board::Board,
    height: Option<f64>,
    stroke_width: Option<f64>,
    gap: Option<f64>,
) -> ToolResult<foilfern_editor::legend_placement::compact::Style> {
    let rules = &board.settings().drc_settings;
    board_layout::legend::style(
        board,
        height.unwrap_or(0.8_f64.max(rules.min_silkscreen_text_height().to_mm())),
        stroke_width.unwrap_or(0.15_f64.max(rules.min_silkscreen_width().to_mm())),
        gap.unwrap_or(0.15),
    )
}

/// Designators for legend diagnostics in other tool modules.
pub(crate) fn legend_designators(
    project: &foilfern_core::project::Project,
    devices: &[foilfern_core::types::Uuid],
) -> Vec<String> {
    board_layout::legend::designators(project, devices)
}

/// Names devices that block every legend pose because nothing about their
/// extent is known, anywhere in a result.
pub(crate) fn unknown_geometry_warning(result: &serde_json::Value) -> Option<String> {
    fn collect(value: &serde_json::Value, names: &mut BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(list) = map.get("unknown_designators").and_then(|v| v.as_array()) {
                    names.extend(list.iter().filter_map(|n| n.as_str().map(str::to_owned)));
                }
                map.values().for_each(|v| collect(v, names));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| collect(v, names)),
            _ => {}
        }
    }
    let mut names = BTreeSet::new();
    collect(result, &mut names);
    (!names.is_empty()).then(|| {
        format!(
            "Legend checks cannot verify any pose near {}: they have no courtyard, package outline, pads or legend drawing on this side (blocked_by unknown_device_geometry). Add a courtyard to their footprints or place these texts with board_text_move and check DRC.",
            names.into_iter().collect::<Vec<_>>().join(", ")
        )
    })
}

fn prepare_one(
    source_project: Weak<parking_lot::Mutex<OpenProject>>,
    source_library: Arc<dyn LibraryElementSource>,
    snapshot: DesignPreviewJob,
    doc: &mut DesignDocument,
    flip: bool,
    checkpoint: impl Fn(Stage) -> ToolResult<()> + Sync,
) -> ToolResult<PreparedPreview> {
    let Some(schematic_selector) = &doc.schematic else {
        let layout = doc.board_layout.take().ok_or_else(|| {
            ToolError::invalid("Supply schematic or board_layout in the design document.")
        })?;
        if doc.create_schematic
            || !doc.components.is_empty()
            || !doc.add_components.is_empty()
            || !doc.add_nets.is_empty()
            || !doc.rename_nets.is_empty()
            || !doc.remove_components.is_empty()
            || !doc.pin_nets.is_empty()
            || !doc.no_connects.is_empty()
            || !doc.nets.is_empty()
            || !doc.wire_groups.is_empty()
            || !doc.notes.is_empty()
            || !doc.symbol_styles.is_empty()
            || !doc.review_components.is_empty()
            || doc.place_text.is_some()
            || doc.block.is_some()
        {
            return Err(ToolError::invalid(
                "Schematic edits require a schematic selector. For board-only placement use designators or component UUIDs.",
            ));
        }
        let region = doc
            .image_region
            .map(super::output::SchematicRegion::points)
            .transpose()?;
        let mut diff = Vec::new();
        let (mut preview, before, after, placement) = snapshot.prepare(|tx| {
            layout.apply(tx, &BTreeMap::new(), false, &mut diff, || {
                checkpoint(Stage::Plan)
            })
        })?;
        checkpoint(Stage::Check)?;
        let review = placement.review(
            &mut preview,
            &before,
            &after,
            doc.images(region),
            &checkpoint,
        )?;
        let mut summary = format!("{} board design changes.", diff.len());
        match review.images.len() {
            0 => {}
            1 => summary.push_str(" PNGs show board after."),
            _ => summary.push_str(" PNGs show board after, before."),
        }
        let mut output = ToolOutput::new(
            summary,
            json!({"preview":preview.id,"base_revision":preview.revision,"diff":diff,
                "board_layout":review.evidence}),
        )?;
        output.images = review.images;
        if review.blocked {
            output = output.warn("Board placement checks block apply.");
        }
        return Ok(PreparedPreview {
            source_project,
            source_library,
            preview,
            score: Default::default(),
            output: super::board_edit::initial_legend_outcome(output),
        });
    };
    let region = doc
        .image_region
        .map(super::output::SchematicRegion::points)
        .transpose()?;
    let p = snapshot.project();
    let mut new_page = None;
    let schematic = if doc.create_schematic {
        let name = ElementName::new(schematic_selector.trim())?;
        match p.schematic_by_name(name.as_str()) {
            Some(schematic) => schematic,
            None => new_page.insert(new_schematic(p, name)?),
        }
    } else {
        resolve::schematic(p, Some(schematic_selector))?.2
    };
    // A new document can declare its nets once, at the pins.
    // An explicit list or rename remains authoritative and catches typos.
    if schematic.symbols().is_empty()
        && schematic.net_segments().is_empty()
        && doc.add_nets.is_empty()
        && doc.rename_nets.is_empty()
    {
        doc.add_nets = doc
            .add_components
            .values()
            .flat_map(|part| part.connections.values().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    let page = schematic.id();
    let removals = doc
        .remove_components
        .iter()
        .map(|id| resolve::required_uuid(id, "component to remove").map(ComponentInstanceId))
        .collect::<ToolResult<BTreeSet<_>>>()?;
    let mut bindings = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut edits = Vec::new();
    let mut diff = Vec::new();
    for key in &doc.review_components {
        if !doc.components.contains_key(key) && !doc.add_components.contains_key(key) {
            return Err(ToolError::invalid(format!(
                "Unknown review component key {key:?}."
            )));
        }
    }
    let mut reviewed = BTreeSet::new();
    let mut target_names = BTreeSet::new();
    for key in doc.add_components.keys() {
        if key.is_empty() || key.contains('.') || doc.components.contains_key(key) {
            return Err(ToolError::invalid(format!(
                "Invalid or duplicate component key {key:?}."
            )));
        }
    }
    for (key, spec) in &doc.components {
        checkpoint(Stage::Plan)?;
        if key.is_empty() || key.contains('.') {
            return Err(ToolError::invalid(format!(
                "Invalid component key {key:?}."
            )));
        }
        let (id, component) = match (&spec.uuid, &spec.designator) {
            (Some(uuid), None) => {
                let id = ComponentInstanceId(resolve::required_uuid(uuid, "component")?);
                (
                    id,
                    p.circuit().component_instance(id).ok_or_else(|| {
                        ToolError::not_found(format!("Component {key} ({id}) not found."))
                    })?,
                )
            }
            (None, Some(name)) => resolve::component(p, name)?,
            _ => {
                return Err(ToolError::invalid(format!(
                    "Component {key:?} needs exactly one of uuid and designator."
                )));
            }
        };
        if !seen.insert(id) {
            return Err(ToolError::invalid(format!("Duplicate binding for {id}.")));
        }
        if removals.contains(&id) {
            return Err(ToolError::invalid(format!(
                "Component {key:?} is also listed for removal."
            )));
        }
        bindings.insert(key.as_str(), id);
        if doc.review_components.contains(key) {
            reviewed.insert(id);
        }
        let mut edit = EditComponent {
            component: id.into(),
            name: None,
            value: None,
            attributes: edit_attributes(
                key,
                id,
                component.attributes(),
                &spec.attributes,
                &mut diff,
            )?,
            assembly_options: None,
            lock_assembly: None,
        };
        if let Some(name) = &spec.name {
            if spec.uuid.is_none() {
                return Err(ToolError::invalid(format!(
                    "Component {key:?} must bind by UUID when managing its designator."
                )));
            }
            let desired = super::schematic_edit::identifier(&name.set, "designator")?;
            if !target_names.insert(desired.clone())
                || p.circuit()
                    .component_instance_by_name(desired.as_str())
                    .is_some_and(|(owner, _)| owner != id)
            {
                return Err(ToolError::new(
                    ErrorKind::Conflict,
                    format!(
                        "Designator {desired:?} is already in use or requested by more than one component."
                    ),
                ));
            }
            let current = component.name().as_str();
            if current != desired.as_str() {
                if current != name.expected {
                    return Err(ToolError::new(
                        ErrorKind::Conflict,
                        format!(
                            "{key}.name: expected {:?}, found {current:?}, desired {:?}.",
                            name.expected, name.set
                        ),
                    ));
                }
                diff.push(json!({"component":key,"uuid":id,"field":"name","before":current,"after":desired.as_str()}));
                edit.name = Some(desired);
            }
        }
        if let Some(value) = &spec.value
            && component.value() != &value.set
        {
            if component.value() != &value.expected {
                return Err(ToolError::new(
                    ErrorKind::Conflict,
                    format!(
                        "{key}.value: expected {:?}, found {:?}, desired {:?}.",
                        value.expected,
                        component.value(),
                        value.set
                    ),
                ));
            }
            diff.push(json!({"component":key,"uuid":id,"field":"value","before":component.value(),"after":value.set}));
            edit.value = Some(value.set.clone());
        }
        if let Some(flag) = spec.do_not_populate {
            let current = !is_populated(component);
            if current != flag.set {
                if current != flag.expected {
                    return Err(ToolError::new(
                        ErrorKind::Conflict,
                        format!(
                            "{key}.do_not_populate: expected {}, found {current}, desired {}.",
                            flag.expected, flag.set
                        ),
                    ));
                }
                diff.push(json!({"component":key,"uuid":id,"field":"do_not_populate","before":current,"after":flag.set}));
                edit.assembly_options = assembly_with_population(p, component, !flag.set)?;
            }
        }
        if let Some(part) = &spec.part {
            part.plan(key, component, &mut edit, &mut diff)?;
        }
        if edit.name.is_some()
            || edit.value.is_some()
            || edit.attributes.is_some()
            || edit.assembly_options.is_some()
        {
            edits.push(DesignEdit::Component(edit));
        }
        let shorthand = spec.position.is_some() || spec.rotation.is_some();
        if shorthand && !spec.symbols.is_empty() {
            return Err(ToolError::invalid(format!(
                "{key}: use either per-symbol or component-level placement fields."
            )));
        }
        if !spec.text_positions.is_empty() && shorthand {
            return Err(ToolError::invalid(format!(
                "{key}: preview symbol transforms and absolute text positions in separate edits."
            )));
        }
        let mut selected = BTreeMap::new();
        for (selector, managed) in &spec.symbols {
            let uuid = resolve::required_uuid(selector, "placed symbol")?;
            let symbol = schematic
                .symbols()
                .get(&uuid.into())
                .filter(|symbol| symbol.component() == id)
                .ok_or_else(|| {
                    ToolError::not_found(format!(
                        "Symbol {uuid} of {key} is not on the selected sheet."
                    ))
                })?;
            if selected.insert(symbol.id(), (symbol, *managed)).is_some() {
                return Err(ToolError::invalid(format!(
                    "{key}: duplicate symbol UUID {uuid}."
                )));
            }
        }
        for (text, position) in &spec.text_positions {
            let uuid = resolve::required_uuid(text, "symbol text")?;
            let (symbol, text) = schematic
                .symbols()
                .values()
                .filter(|symbol| symbol.component() == id)
                .find_map(|symbol| Some((symbol.id(), symbol.texts().get(&uuid)?)))
                .ok_or_else(|| {
                    ToolError::not_found(format!("Text {uuid} was not found on {key}."))
                })?;
            if selected.contains_key(&symbol) {
                return Err(ToolError::invalid(format!(
                    "{key}: preview symbol transforms and absolute text positions in separate edits for symbol {symbol}."
                )));
            }
            let desired = position.set.to_point()?;
            if text.position() == desired {
                continue;
            }
            if text.position() != position.expected.to_point()? {
                return Err(ToolError::new(
                    ErrorKind::Conflict,
                    format!("{key}: text {uuid} has moved since the expected position."),
                ));
            }
            diff.push(json!({"component":key,"field":"text_position","text":uuid,
                "before":views::point(text.position()),"after":views::point(desired)}));
            let mut text = text.clone();
            text.set_position(desired);
            edits.push(DesignEdit::SymbolText {
                symbol: SymbolRef {
                    schematic: page,
                    symbol,
                },
                text,
            });
        }
        if shorthand {
            let mut symbols = schematic.symbols().values().filter(|s| s.component() == id);
            let symbol = symbols
                .next()
                .filter(|_| symbols.next().is_none())
                .ok_or_else(|| {
                    ToolError::invalid(format!("{key} must have exactly one symbol on this sheet."))
                })?;
            plan_symbol_move(
                key,
                symbol,
                ManagedSymbol {
                    position: spec.position,
                    rotation: spec.rotation,
                    mirrored: None,
                },
                &mut diff,
                &mut edits,
            )?;
        }
        for (symbol, managed) in selected.into_values() {
            plan_symbol_move(key, symbol, managed, &mut diff, &mut edits)?;
        }
    }
    let (mut preview, before, project, (added, verified, topology, text_placement, placement)) = snapshot.prepare(
        |tx| -> ToolResult<_> {
            let mut added = Vec::new();
            if let Some(schematic) = new_page {
                added.push(
                    json!({"field":"add_schematic","name":schematic.name().as_str(),"uuid":page}),
                );
                tx.apply(Mutation::AddSchematic {
                    schematic,
                    index: None,
                })?;
            }
            for edit in edits {
                edit.execute(tx)?;
            }
            topology::rename_nets(tx, &doc.rename_nets, &mut added)?;
            let mut topology = topology::TopologyEdits::default();
            topology::remove_components(tx, &removals, &mut added, &mut topology)?;
            for name in &doc.add_nets {
                if tx.project().circuit().net_signal_by_name(name).is_none() {
                    let id = tx.run(AddNet {
                        name: Some(super::schematic_edit::identifier(name, "net name")?),
                        net_class: None,
                    })?;
                    added.push(json!({"field":"add_net","net":name,"uuid":id}));
                }
            }
            let anchored: BTreeSet<&str> =
                doc.anchors.iter().map(|anchor| anchor.component.as_str()).collect();
            let mut created = BTreeSet::new();
            // Fixed symbols first, so automatic placement avoids them.
            let (fixed, floating): (Vec<_>, Vec<_>) = doc
                .add_components
                .iter()
                .partition(|(_, spec)| spec.position.is_some());
            for (key, spec) in fixed.into_iter().chain(floating) {
                checkpoint(Stage::Plan)?;
                let (id, change) =
                    add_component(tx, page, key, spec, anchored.contains(key.as_str()))?;
                if change.is_some() {
                    created.insert(key.as_str());
                }
                bindings.insert(key.as_str(), id);
                if doc.review_components.contains(key) {
                    reviewed.insert(id);
                }
                if let Some(change) = change {
                    added.push(change);
                }
            }
            topology::set_pin_nets(
                tx,
                page,
                &bindings,
                &doc.pin_nets,
                &mut added,
                &mut topology,
            )?;
            style_symbols(tx, &doc.symbol_styles, &mut added)?;
            // Include new annotations in packing and report their edits after wiring.
            let mut annotation_edits = Vec::new();
            for note in &doc.notes {
                if note.text.trim().is_empty() {
                    return Err(ToolError::invalid("A page note needs text."));
                }
                let position = note.position.to_point()?;
                let height = PositiveLength::new(units::length(note.height)?)?;
                let sheet = tx
                    .project()
                    .schematic(page)
                    .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
                if sheet.texts().values().any(|text| {
                    text.layer() == Layer::SCHEMATIC_COMMENTS
                        && text.text() == &note.text
                        && text.position() == position
                        && text.height() == height
                        && text.rotation() == Angle::DEG0
                        && text.align() == Alignment::default()
                }) {
                    continue;
                }
                let uuid = Uuid::new_random();
                tx.apply(Mutation::Schematic(SchematicMutation::AddText {
                    schematic: page,
                    text: Text::new(
                        uuid,
                        Layer::SCHEMATIC_COMMENTS,
                        &note.text,
                        position,
                        Angle::DEG0,
                        height,
                        Alignment::default(),
                        false,
                    ),
                }))?;
                annotation_edits.push(
                json!({"field":"page_note","uuid":uuid,"text":note.text,"position":note.position,"height":note.height}),
            );
            }
            no_connect::update(tx, page, &bindings, &doc.no_connects, &mut annotation_edits)?;

            let mut block_members = BTreeSet::new();
            let mut block_designators = BTreeMap::new();
            let project = tx.project();
            let sheet = project.schematic(page).ok_or_else(|| ToolError::not_found("Schematic not found."))?;
            let mut block = if let Some(block) = &doc.block {
                let mut symbols = Vec::new();
                for member in &block.members {
                    let id = bindings.get(member.as_str()).ok_or_else(|| {
                        ToolError::invalid(format!(
                            "Block member {member:?} must be a bound or new component key."
                        ))
                    })?;
                    if !block_members.insert(*id) {
                        return Err(ToolError::invalid(format!(
                            "{member:?} appears more than once in the block."
                        )));
                    }
                    if let Some(spec) = doc.components.get(member)
                        && (spec.position.is_some()
                        || spec.rotation.is_some()
                        || !spec.text_positions.is_empty()
                        || !spec.symbols.is_empty())
                    {
                        return Err(ToolError::invalid(format!(
                            "{member:?} combines block placement with explicit symbol or text placement."
                        )));
                    }
                    if doc.add_components.get(member).is_some_and(|spec| spec.position.is_some()) {
                        return Err(ToolError::invalid(format!("Omit the initial position for block member {member:?}; the block places it.")));
                    }
                    let mut instances = sheet
                        .symbols()
                        .values()
                        .filter(|symbol| symbol.component() == *id);
                    let symbol = instances
                        .next()
                        .filter(|_| instances.next().is_none())
                        .ok_or_else(|| {
                            ToolError::invalid(format!(
                                "{member:?} must have exactly one symbol on this sheet."
                            ))
                        })?;
                    symbols.push(symbol.id());
                    block_designators.insert(symbol.id(), resolve::designator(project, *id));
                    reviewed.insert(*id);
                }
                Some(PlaceSchematicBlock {
                    schematic: page,
                    symbols,
                    area: Rect {
                        min: block.min.to_point()?,
                        max: block.max.to_point()?,
                    },
                    direction: match block.direction {
                        LayoutDirection::Row => BlockDirection::Row,
                        LayoutDirection::Column => BlockDirection::Column,
                    },
                    gap: foilfern_core::types::UnsignedLength::new(units::length(block.gap)?)?,
                    baseline: block.baseline.map(units::length).transpose()?,
                    redrawn_segments: BTreeSet::new(),
                })
            } else {
                None
            };
            let p = tx.project();
            let mut verified = BTreeSet::new();
            for (name, pins) in &doc.nets {
                let (_, signals) =
                    resolve_memberships(p, &bindings, name, pins.iter().map(String::as_str))?;
                verified.extend(signals);
            }
            let mut grouped = BTreeSet::new();
            let mut wire_edits = Vec::new();
            let mut explicit = Vec::new();
            let mut explicit_diffs = Vec::new();
            for group in &doc.wire_groups {
                checkpoint(Stage::Plan)?;
                let names = group.pin_names()?;
                if group.paths.is_none() && names.len() < 2 {
                    return Err(ToolError::invalid("Automatic wire groups need at least two pins. To draw a labeled stub for one pin, use connect. During creation set add_components.<key>.assign_only:false and omit that pin's automatic wire group."));
                }
                let (net, pins) =
                    resolve_memberships(p, &bindings, &group.net, names.iter().copied())?;
                for (pin, name) in pins.iter().zip(&names) {
                    if !grouped.insert(*pin) {
                        return Err(ToolError::invalid(format!(
                            "{name} appears more than once in wire groups."
                        )));
                    }
                }
                verified.extend(pins.iter().copied());
                let redraw_with_block = pins.iter().any(|pin| block_members.contains(&pin.component));
                let command = WireGroup {
                    schematic: page,
                    net,
                    pins,
                };
                if let Some(paths) = &group.paths {
                    let mut converted = Vec::new();
                    for path in paths {
                        let mut vertices = Vec::new();
                        for vertex in path {
                            vertices.push(match vertex {
                                WireVertex::Pin(pin) => {
                                    WirePathPoint::Pin(wire_pin_index(&names, pin)?)
                                }
                                WireVertex::Point(point) => {
                                    WirePathPoint::Waypoint(point.resolve(&names)?)
                                }
                            });
                        }
                        converted.push(vertices);
                    }
                    let spec = WirePathSpec {
                        group: command,
                        paths: converted,
                        label: group
                            .label
                            .as_ref()
                            .map(|point| point.resolve(&names))
                            .transpose()?,
                    };
                    if let Some(block) = &mut block
                        && spec
                            .group
                            .pins
                            .iter()
                            .any(|pin| block_members.contains(&pin.component))
                    {
                        block.redrawn_segments.extend(spec.replaceable_segments(p)?);
                    }
                    explicit.push(spec);
                    explicit_diffs.push(json!({"field":"wire_paths","net":group.net,"pins":names,
                    "paths":paths,"label":group.label}));
                } else if group.label.is_some() {
                    return Err(ToolError::invalid(
                        "A label position requires explicit wire paths.",
                    ));
                } else {
                    let segments = if redraw_with_block {
                        Some(command.replaceable_segments(p)?)
                    } else {
                        command.segments_to_replace(p)?
                    };
                    if let Some(segments) = segments {
                        if redraw_with_block && let Some(block) = &mut block {
                            block.redrawn_segments.extend(segments.iter().copied());
                        }
                        let change = json!({"field":"wire_group","net":group.net,"pins":names,"replaced_segments":segments});
                        wire_edits.push((command, change, segments, redraw_with_block));
                    }
                }
            }
            let mut block_moved = false;
            if let Some(block) = block {
                let moves = tx.run(block)?;
                block_moved = !moves.is_empty();
                for (symbol, before, after) in moves {
                    added.push(json!({"field":"block_position","symbol":symbol,
                    "component":block_designators[&symbol],
                    "before":views::point(before),"after":views::point(after)}));
                }
            }
            let existing_segments = if doc.auto_layout && !created.is_empty() {
                Some(tx.project().schematic(page).ok_or_else(|| ToolError::not_found("Schematic not found."))?
                    .net_segments().keys().copied().collect())
            } else { None };
            // With auto_layout, new parts without an anchor (connectors and
            // labeled fallbacks) make room for the anchors and are placed
            // after them: beside the pin a failed anchor targeted, or in the
            // first free row position.
            let anchored_keys: BTreeSet<&str> =
                doc.anchors.iter().map(|a| a.component.as_str()).collect();
            let floating: Vec<&str> = if doc.auto_layout {
                doc.add_components
                    .iter()
                    .filter(|(key, spec)| {
                        spec.position.is_none()
                            && created.contains(key.as_str())
                            && !anchored_keys.contains(key.as_str())
                    })
                    .map(|(key, _)| key.as_str())
                    .collect()
            } else {
                Vec::new()
            };
            let floating_ids: BTreeSet<_> = floating
                .iter()
                .filter_map(|key| bindings.get(key).copied())
                .collect();
            place_anchors(
                tx,
                page,
                &doc.anchors,
                flip,
                &doc.add_components,
                &bindings,
                &created,
                &block_members,
                &grouped,
                wire_edits.iter().map(|(command, ..)| command),
                &floating_ids,
                &mut reviewed,
                &mut added,
            )?;
            // Without a failed anchor, a floating part goes beside the first
            // pin of a fixed part that shares one of its signal nets.
            for key in &floating {
                let Some(&id) = bindings.get(key) else {
                    continue;
                };
                let shared = || -> Option<String> {
                    let nets: BTreeSet<&String> = doc.add_components[*key]
                        .connections
                        .values()
                        .filter(|net| *net != "GND")
                        .collect();
                    doc.add_components
                        .iter()
                        .filter(|(_, spec)| spec.position.is_some())
                        .find_map(|(root, spec)| {
                            spec.connections
                                .iter()
                                .find(|(_, net)| nets.contains(net))
                                .map(|(pad, _)| format!("{root}.{pad}"))
                        })
                };
                match doc.near_pins.get(*key).cloned().or_else(shared) {
                    Some(target) => place_near_pin(tx, page, &bindings, id, &target)?,
                    None => place_near_pin(tx, page, &bindings, id, "")?,
                }
            }
            // Clear all managed old routes before routing from the final block
            // positions. Their stretched geometry must not obstruct one another.
            // An anchor placed across a target pin may already have removed
            // that pin's stub, which the group listed before anchoring.
            if block_moved {
                let remaining = tx.project().schematic(page)
                    .ok_or_else(|| ToolError::not_found("Schematic not found."))?
                    .net_segments().keys().copied().collect::<BTreeSet<_>>();
                let segments: BTreeSet<_> = wire_edits.iter()
                    .filter(|(_, _, _, follows_block)| *follows_block)
                    .flat_map(|(_, _, segments, _)| segments.iter().copied())
                    .filter(|segment| remaining.contains(segment))
                    .collect();
                for segment in segments {
                    tx.apply(Mutation::Schematic(SchematicMutation::RemoveNetSegment(NetSegmentRef {
                        schematic: page, segment,
                    })))?;
                }
            }
            // A group without a clear route can be blocked only by the
            // labeled stubs of a later group, which that group replaces
            // with its wire. Draw such groups again after the others.
            let mut deferred = Vec::new();
            for (command, change, _, _) in wire_edits {
                if command.segments_to_replace(tx.project())?.is_some() {
                    let again = WireGroup {
                        schematic: command.schematic,
                        net: command.net,
                        pins: command.pins.clone(),
                    };
                    match tx.with_savepoint(|tx| tx.run(command)) {
                        Ok(_) => added.push(change),
                        Err(foilfern_editor::Error::InvalidArgument(_)) => {
                            deferred.push((again, change));
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            for (command, change) in deferred {
                if command.segments_to_replace(tx.project())?.is_some() {
                    // auto_layout can fall back to labels for an inferred
                    // group it cannot draw. Say which net failed.
                    let net = change["net"].clone();
                    tx.run(command).map_err(|error| {
                        let error = ToolError::from(error);
                        if doc.auto_layout {
                            error.with_details(json!({"wire_group_net": net}))
                        } else {
                            error
                        }
                    })?;
                    added.push(change);
                }
            }
            if let Some(existing) = existing_segments {
                checkpoint(Stage::Check)?;
                for (segment, label) in foilfern_editor::commands::slide_new_labels(tx, page, &existing)? {
                    added.push(json!({"field":"label_position","segment":segment,"label":label}));
                }
            }
            if !explicit.is_empty() {
                let changes = tx.run(DrawWirePaths {
                    schematic: page,
                    groups: explicit,
                })?;
                for (mut change, replaced) in explicit_diffs.into_iter().zip(changes) {
                    if let Some(replaced) = replaced {
                        change["replaced_segments"] = json!(replaced);
                        added.push(change);
                    }
                }
            }
            added.extend(annotation_edits);
            topology.remove_unused_nets(tx, &doc.add_nets)?;
            let text_placement = doc.place_text.as_ref().map(|placement| {
                checkpoint(Stage::Plan)?;
                let evidence = placement.place(tx, page, &bindings, &doc.components, || checkpoint(Stage::Plan), &mut added)?;
                if let Some(component) = bindings.get(placement.component()) {
                    reviewed.insert(*component);
                }
                Ok::<_, ToolError>(evidence)
            }).transpose()?;
            let placement = doc.board_layout.take().map(|layout| {
                layout.apply(tx, &bindings, true, &mut added, || checkpoint(Stage::Plan))
            }).transpose()?;
            Ok((added, verified.len(), topology, text_placement, placement))
        },
    )?;
    checkpoint(Stage::Check)?;
    diff.extend(added);
    let schematic = project
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Preview schematic not found."))?;
    let bound: BTreeSet<_> = bindings.values().copied().collect();
    reviewed.extend(schematic.symbols().values().filter_map(|symbol| {
        (bound.contains(&symbol.component()) || !doc.symbol_styles.is_empty())
            .then_some(symbol.component())
    }));
    let mut payload = json!({
        "preview": preview.id, "base_revision": preview.revision, "diff": diff,
        "verified_pins": verified, "erc": erc::compare(&before, &project), "schematic": page,
    });
    if let Some(placement) = text_placement {
        payload["text_placement"] = placement;
    }
    let copper = topology::copper_impact(&before, &project, &topology);
    if !copper.is_empty() {
        payload["board_impact"] = json!(copper);
    }
    {
        let after = super::layout::annotation_review(&project, schematic, &reviewed, true)?;
        checkpoint(Stage::Check)?;
        let baseline = before
            .schematic(page)
            .map(|sheet| super::layout::annotation_review(&before, sheet, &reviewed, false))
            .transpose()?;
        checkpoint(Stage::Check)?;
        payload["annotation_changes"] = after.changes_since(baseline);
        payload["annotation_overlaps"] = json!(after.overlaps().collect::<Vec<_>>());
    }
    let off_grid = off_grid_pins(&project, schematic, &reviewed)?;
    // Page measurements before and after, and how the reviewed nets are drawn.
    let (after_metrics, after_summary) = super::layout::page_metrics(&project, schematic)?;
    let before_metrics = before
        .schematic(page)
        .map(|sheet| super::layout::page_metrics(&before, sheet))
        .transpose()?;
    checkpoint(Stage::Check)?;
    let before_defects = before_metrics
        .as_ref()
        .map_or(0, |(metrics, _)| metrics.defects());
    let new_defects = after_metrics.defects().saturating_sub(before_defects);
    let mut layout_metrics = json!({"after": after_summary});
    if let Some((_, summary)) = &before_metrics {
        layout_metrics["before"] = summary.clone();
    }
    if after_metrics.defects() > 0 {
        layout_metrics["defects"] =
            super::layout::defects_json(&project, schematic, &after_metrics);
    }
    payload["layout_metrics"] = layout_metrics;
    payload["connectivity"] = json!(super::layout::connectivity_json(
        &project, schematic, &reviewed
    )?);
    let findings = preview.requirement_findings();
    let blockers = findings
        .iter()
        .filter(|finding| finding.blocks_apply())
        .count();
    if !findings.is_empty() {
        payload["requirements"] =
            super::requirements::evidence(&project, findings, preview.revision, Some(preview.id));
    }
    let mut summary = format!("{} design changes.", diff.len());
    let introduced_overlaps = payload["annotation_changes"]["introduced"]
        .as_array()
        .map_or(0, Vec::len);
    preview.new_overlaps = introduced_overlaps;
    let annotation_overlaps = payload["annotation_overlaps"]
        .as_array()
        .map_or(0, Vec::len);
    if annotation_overlaps > 0 {
        summary.push_str(&format!(" {annotation_overlaps} annotation overlap(s), including {introduced_overlaps} new, need layout repair before apply."));
    }
    if blockers > 0 {
        summary.push_str(&format!(
            " {blockers} schematic requirement(s) block apply."
        ));
    }
    let mut board_images = None;
    if let Some(placement) = placement {
        let review = placement.review(
            &mut preview,
            &before,
            &project,
            doc.images(None),
            &checkpoint,
        )?;
        if review.blocked {
            summary.push_str(" Board placement checks block apply.");
        }
        payload["board_layout"] = review.evidence;
        if !review.images.is_empty() {
            board_images = Some(review.images);
        }
    }
    let mut output = match doc.images(region) {
        PreviewImages::Omit => ToolOutput::new(summary, payload)?,
        PreviewImages::Compare(region) => {
            checkpoint(Stage::Render)?;
            let images = super::output::render_schematic_comparison(
                &before,
                &project,
                schematic,
                (1600, 1200),
                region,
                || checkpoint(Stage::Render),
            )?;
            payload["images"] = json!(["after", "before"]);
            if let Some((min, max)) = region {
                payload["image_region"] = json!({"min":views::point(min),"max":views::point(max)});
            }
            let mut output = ToolOutput::new(
                format!("{summary} PNGs are ordered after, before."),
                payload,
            )?;
            output.images = images;
            output
        }
        PreviewImages::After => {
            checkpoint(Stage::Render)?;
            let (image, _) =
                super::output::render_schematic_preview(&project, schematic, 1600, 1200, None)?;
            ToolOutput::new(summary, payload)?.image(image)
        }
    };
    if let Some(images) = board_images {
        output.result["board_layout"]["image"]["index"] = json!(output.images.len());
        if let Some(metadata) = output.result["board_layout"]["images"].as_array_mut() {
            for entry in metadata {
                entry["index"] =
                    json!(entry["index"].as_u64().unwrap_or(0) + output.images.len() as u64);
            }
        }
        output.images.extend(images);
    }
    if output.result["erc"]["coverage"]["after"]["has_metadata_gaps"] == true {
        output = output.warn(super::output::ERC_METADATA_WARNING);
    }
    if annotation_overlaps > 0 {
        output = output.partial().warn("Inspect the rendered overlap locations and adjust placement or fields in design_preview. schematic_tidy repairs an applied page while preserving circuit assignments.");
    }
    if new_defects > 0 {
        output = output.partial().warn(format!(
            "The preview adds {new_defects} layout defect(s): see layout_metrics.defects for overlapping symbols, wires through symbols and wires of different nets drawn as connected."
        ));
    }
    if !off_grid.is_empty() {
        let names: Vec<_> = off_grid
            .iter()
            .filter_map(|entry| entry["component"].as_str())
            .collect();
        const SHOWN: usize = 12;
        let mut listed = names
            .iter()
            .take(SHOWN)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        if names.len() > SHOWN {
            listed.push_str(&format!(" and {} more", names.len() - SHOWN));
        }
        output.result["off_grid_pins"] = json!(off_grid);
        output = output.warn(format!(
            "{} reviewed component(s) have pins off the {} mm page grid: {listed}. Wires and labels attached to those pins cannot stay on the grid; place symbols so their pins land on it. off_grid_pins[].move_mm, when present, is the shift that puts every pin of that component on the grid.",
            names.len(),
            schematic.grid_interval().get().to_mm(),
        ));
    }
    Ok(PreparedPreview {
        score: auto_layout::Score {
            blockers,
            defects: after_metrics.defects(),
            overlaps: annotation_overlaps,
            crossings: after_metrics.wires.crossings,
            wire_um: (after_metrics.wires.total_length_mm * 1000.0).round() as u64,
            bends: after_metrics.wires.bends,
            off_grid_anchors: after_metrics.off_grid.junctions + after_metrics.off_grid.labels,
        },
        source_project,
        source_library,
        preview,
        output: super::board_edit::initial_legend_outcome(output),
    })
}

pub(crate) fn publish(session: &mut Session, prepared: PreparedPreview) -> ToolResult<ToolOutput> {
    let stale = || {
        ToolError::new(
            ErrorKind::StaleRevision,
            "The project changed while the design preview was prepared. Retry design_preview.",
        )
    };
    let current = session.shared_project().ok_or_else(stale)?;
    if !Weak::ptr_eq(&prepared.source_project, &Arc::downgrade(&current)) {
        return Err(stale());
    }
    let open = session.project_mut()?;
    if !prepared.preview.matches(open.project())
        || !Arc::ptr_eq(&prepared.source_library, open.editor.source())
        || open.editor.undo_stack().is_group_active()
    {
        return Err(stale());
    }
    open.design_preview = Some(prepared.preview);
    Ok(prepared.output)
}

const DESIGN_KEY: &str = "FOILFERN_DESIGN_KEY";

fn plan_symbol_move(
    key: &str,
    symbol: &SchematicSymbol,
    managed: ManagedSymbol,
    diff: &mut Vec<serde_json::Value>,
    edits: &mut Vec<DesignEdit>,
) -> ToolResult<()> {
    let conflict = |field: &str, expected: serde_json::Value, found: serde_json::Value| {
        ToolError::new(
            ErrorKind::Conflict,
            format!(
                "{key} symbol {} {field}: expected {expected}, found {found}.",
                symbol.id()
            ),
        )
    };
    let mut record = |field: &str, before: serde_json::Value, after: serde_json::Value| {
        diff.push(json!({"component":key,"uuid":symbol.component(),"symbol":symbol.id(),"field":field,"before":before,"after":after}));
    };
    let mut command = MoveSymbol {
        symbol: symbol.id(),
        position: None,
        rotation: None,
        mirrored: None,
    };
    if let Some(position) = managed.position {
        let desired = position.set.to_point()?;
        let current = symbol.position();
        if current != desired {
            if current != position.expected.to_point()? {
                return Err(conflict(
                    "position",
                    json!(position.expected),
                    views::point(current),
                ));
            }
            record("position", views::point(current), views::point(desired));
            command.position = Some(desired);
        }
    }
    if let Some(rotation) = managed.rotation {
        let desired = units::angle(rotation.set)?.mapped_to_0_360deg();
        let current = symbol.rotation().mapped_to_0_360deg();
        if current != desired {
            if current != units::angle(rotation.expected)?.mapped_to_0_360deg() {
                return Err(conflict(
                    "rotation",
                    json!(rotation.expected),
                    json!(units::deg(current)),
                ));
            }
            record(
                "rotation",
                json!(units::deg(current)),
                json!(units::deg(desired)),
            );
            command.rotation = Some(desired);
        }
    }
    if let Some(mirrored) = managed.mirrored
        && symbol.mirrored() != mirrored.set
    {
        if symbol.mirrored() != mirrored.expected {
            return Err(conflict(
                "mirrored",
                json!(mirrored.expected),
                json!(symbol.mirrored()),
            ));
        }
        record("mirrored", json!(symbol.mirrored()), json!(mirrored.set));
        command.mirrored = Some(mirrored.set);
    }
    if command.position.is_some() || command.rotation.is_some() || command.mirrored.is_some() {
        edits.push(DesignEdit::Symbol(command));
    }
    Ok(())
}

fn style_symbols(
    tx: &mut Transaction<'_>,
    styles: &BTreeMap<String, Artwork>,
    diff: &mut Vec<serde_json::Value>,
) -> ToolResult<()> {
    let mut styled = BTreeSet::new();
    for (key, style) in styles {
        let p = tx.project();
        let id = resolve::required_uuid(key, "library symbol")?;
        if !styled.insert(id) {
            return Err(ToolError::invalid(format!(
                "Duplicate style for symbol {id}."
            )));
        }
        let symbol = p.library().symbol(&id).ok_or_else(|| {
            ToolError::not_found(format!("Project library symbol {id} not found."))
        })?;
        let template = match style {
            Artwork::Simple(SimpleArtwork::Capacitor) => SymbolStyle::Capacitor,
            Artwork::Simple(SimpleArtwork::NormallyOpenPushButton) => {
                SymbolStyle::NormallyOpenPushButton
            }
            Artwork::WithRoles(ArtworkWithRoles::Crystal {
                resonator_pins: [a, b],
                case_pins: [c, d],
            }) => SymbolStyle::Crystal {
                resonator_pins: [
                    resolve::required_uuid(a, "resonator pin")?,
                    resolve::required_uuid(b, "resonator pin")?,
                ],
                case_pins: [
                    resolve::required_uuid(c, "case pin")?,
                    resolve::required_uuid(d, "case pin")?,
                ],
            },
        };
        if let Some(mutation) = template.plan(symbol)? {
            let mut affected: Vec<_> = p
                .circuit()
                .component_instances()
                .values()
                .filter(|component| {
                    p.library()
                        .component(&component.lib_component())
                        .and_then(|lib| lib.symbol_variants().by_uuid(&component.lib_variant()))
                        .is_some_and(|variant| {
                            variant
                                .symbol_items()
                                .iter()
                                .any(|gate| gate.symbol_uuid() == id)
                        })
                })
                .map(|component| component.name().as_str())
                .collect();
            affected.sort_unstable();
            diff.push(json!({
                "field":"symbol_style", "library_symbol":id, "before":"box", "after":style,
                "affected_components":affected,
            }));
            tx.apply(Mutation::SetLibrarySymbolArtwork(mutation))?;
        }
    }
    Ok(())
}

fn add_component(
    tx: &mut Transaction<'_>,
    page: SchematicId,
    key: &str,
    spec: &NewComponent,
    defer_stubs: bool,
) -> ToolResult<(ComponentInstanceId, Option<serde_json::Value>)> {
    let attributes = design_attributes(&spec.attributes)?;
    let part = spec.part.as_ref().map(DesignPart::to_part).transpose()?;
    if part.is_some() && spec.device.is_none() {
        return Err(ToolError::invalid("A selected part requires a device."));
    }
    let device = spec
        .device
        .as_deref()
        .map(|id| resolve::required_uuid(id, "device"))
        .transpose()?;
    let component = match spec.library_component.as_deref() {
        Some(component) => resolve::required_uuid(component, "library component")?,
        None => {
            let device = device.ok_or_else(|| {
                ToolError::invalid("Supply device or library_component for a new component.")
            })?;
            tx.run(AddLibraryElement::new(LibraryElementKind::Device, device))?;
            tx.project()
                .library()
                .device(&device)
                .ok_or_else(|| ToolError::not_found(format!("Device {device} not found.")))?
                .component_uuid()
        }
    };
    let variant = spec
        .symbol_variant
        .as_deref()
        .map(|id| resolve::required_uuid(id, "symbol variant"))
        .transpose()?;
    let name = super::schematic_edit::identifier(&spec.designator, "designator")?;
    let p = tx.project();
    let mut bound = p
        .circuit()
        .component_instances()
        .values()
        .filter(|instance| {
            instance
                .attributes()
                .by_name(DESIGN_KEY, true)
                .is_some_and(|attribute| attribute.value() == key)
        });
    let existing = bound.next();
    let conflict = |message: String| ToolError::new(ErrorKind::Conflict, message);
    if bound.next().is_some() {
        return Err(conflict(format!(
            "More than one instance owns design key {key:?}."
        )));
    }
    let (id, created) = if let Some(instance) = existing {
        if instance.lib_component() != component
            || instance.default_device() != device
            || variant.is_some_and(|variant| variant != instance.lib_variant())
            || instance.value() != &spec.value
        {
            return Err(conflict(format!(
                "Component {key:?} differs in library identity or value."
            )));
        }
        if attributes
            .iter()
            .any(|attr| instance.attributes().by_name(attr.key(), true) != Some(attr))
            || part.as_ref().is_some_and(|part| {
                !instance.assembly_options().iter().any(|option| {
                    Some(option.device()) == device
                        && option.parts().len() == 1
                        && option.parts().get(0) == Some(part)
                })
            })
        {
            return Err(conflict(format!(
                "Component {key:?} differs in selected part or attributes."
            )));
        }
        if !p.component_uses(instance.id()).is_some_and(|uses| {
            uses.symbols
                .values()
                .any(|(schematic, _)| *schematic == page)
        }) {
            return Err(conflict(format!(
                "Component {key:?} is already bound to a different sheet or has no placed symbols."
            )));
        }
        (instance.id(), false)
    } else {
        if p.circuit()
            .component_instance_by_name(name.as_str())
            .is_some()
        {
            return Err(conflict(format!("Designator {name} is already in use.")));
        }
        if let Some(device) = device {
            tx.run(AddLibraryElement::new(LibraryElementKind::Device, device))?;
            let lib_device = tx
                .project()
                .library()
                .device(&device)
                .ok_or_else(|| ToolError::not_found(format!("Device {device} not found.")))?;
            if lib_device.component_uuid() != component {
                return Err(ToolError::invalid(format!(
                    "Device {device} does not implement component {component}."
                )));
            }
        } else {
            tx.run(AddLibraryElement::new(
                LibraryElementKind::Component,
                component,
            ))?;
        }
        let added = tx.run(AddComponent {
            component,
            device,
            name: Some(name),
            value: Some(spec.value.clone()),
            symbol_variant: variant,
            place: Some(SymbolPlacement {
                schematic: Some(page),
                position: spec
                    .position
                    .map(PointMm::to_point)
                    .transpose()?
                    .unwrap_or_default(),
                rotation: spec
                    .rotation
                    .map(units::angle)
                    .transpose()?
                    .unwrap_or_default(),
                mirrored: spec.mirrored,
                gate_offset: None,
            }),
        })?;
        if spec.position.is_none() {
            tx.run(AutoPlaceSymbols {
                symbols: added.symbols.clone(),
                margin: None,
            })?;
        }
        if !spec.fields.is_empty() {
            let [id] = added.symbols.as_slice() else {
                return Err(ToolError::invalid(format!(
                    "Initial fields of {key:?} require one placed symbol."
                )));
            };
            let symbol = tx
                .project()
                .schematic(page)
                .and_then(|sheet| sheet.symbols().get(id))
                .ok_or_else(|| {
                    ToolError::not_found(format!("Placed symbol for {key:?} not found."))
                })?;
            let origin = symbol.position();
            let reference = SymbolRef {
                schematic: page,
                symbol: *id,
            };
            let mut fields = BTreeSet::new();
            let mut edits = Vec::new();
            for (selector, field) in &spec.fields {
                let mut text = resolve::symbol_text(symbol, selector)?.clone();
                if !fields.insert(text.uuid()) {
                    return Err(ToolError::invalid(format!(
                        "Multiple selectors refer to the same field of {key:?}."
                    )));
                }
                if let Some(offset) = field.offset {
                    let offset = offset.to_point()?;
                    let add = |a: Length, b: Length| {
                        a.to_nm()
                            .checked_add(b.to_nm())
                            .map(Length::new)
                            .ok_or_else(|| {
                                ToolError::invalid(format!(
                                    "Field {selector:?} of {key:?} is out of range."
                                ))
                            })
                    };
                    text.set_position(Point::new(
                        add(origin.x, offset.x)?,
                        add(origin.y, offset.y)?,
                    ));
                }
                if let Some(rotation) = field.rotation {
                    text.set_rotation(units::angle(rotation)?);
                }
                if let Some(height) = field.height {
                    text.set_height(PositiveLength::new(units::length(height)?)?);
                }
                if let Some(align) = field.align {
                    text.set_align(align.apply(text.align()));
                }
                edits.push(DesignEdit::SymbolText {
                    symbol: reference,
                    text,
                });
            }
            for edit in edits {
                edit.execute(tx)?;
            }
        }
        let mut attrs = tx
            .project()
            .circuit()
            .component_instance(added.component)
            .ok_or_else(|| ToolError::internal("Added component is missing."))?
            .attributes()
            .clone();
        attrs = attributes.merged_with(&attrs);
        attrs.push(
            Attribute::new(
                AttributeKey::new(DESIGN_KEY)?,
                AttributeType::String,
                key,
                None,
            )
            .map_err(|e| ToolError::invalid(e.to_string()))?,
        );
        let assembly_options = if let Some(part) = &part {
            let mut options = tx
                .project()
                .circuit()
                .component_instance(added.component)
                .ok_or_else(|| ToolError::internal("Added component is missing."))?
                .assembly_options()
                .clone();
            let option = options
                .iter_mut()
                .find(|option| Some(option.device()) == device)
                .ok_or_else(|| ToolError::internal("Selected device has no assembly option."))?;
            let mut parts = PartList::new();
            parts.push(part.clone());
            *option.parts_mut() = parts;
            Some(options)
        } else {
            None
        };
        tx.run(EditComponent {
            component: added.component.into(),
            name: None,
            value: None,
            attributes: Some(attrs),
            assembly_options,
            lock_assembly: None,
        })?;
        if spec.do_not_populate {
            let p = tx.project();
            let instance = p
                .circuit()
                .component_instance(added.component)
                .ok_or_else(|| ToolError::internal("Added component is missing."))?;
            if let Some(options) = assembly_with_population(p, instance, false)? {
                tx.run(EditComponent {
                    component: added.component.into(),
                    name: None,
                    value: None,
                    attributes: None,
                    assembly_options: Some(options),
                    lock_assembly: None,
                })?;
            }
        }
        (added.component, true)
    };
    let p = tx.project();
    let library = p.library();
    let instance = p
        .circuit()
        .component_instance(id)
        .ok_or_else(|| ToolError::internal("Design component is missing."))?;
    let lib_component = resolve::lib_component(p, instance)?;
    if device.is_none() && !lib_component.schematic_only() {
        return Err(ToolError::invalid(format!(
            "Component {key:?} needs an exact device UUID."
        )));
    }
    let device_info = device
        .map(|id| {
            let device = library
                .device(&id)
                .ok_or_else(|| ToolError::not_found(format!("Device {id} not found.")))?;
            let package = library
                .package(&device.package_uuid())
                .ok_or_else(|| ToolError::not_found("Device package not found."))?;
            Ok::<_, ToolError>((device, package))
        })
        .transpose()?;
    let designator = instance.name().as_str().to_owned();
    let mut signals = BTreeMap::new();
    let mut endpoints = Vec::new();
    for (pad, net_name) in &spec.connections {
        let (signal, endpoint) = if let Some((device, package)) = device_info {
            let physical = package.pads().by_name(pad, true).ok_or_else(|| {
                // Connections use package pad names. List them with their
                // signals, and point at the pads of a signal of that name.
                let signal_of = |pad_uuid| {
                    device
                        .pad_signal_map()
                        .by_uuid(&pad_uuid)
                        .and_then(|mapping| mapping.signal_uuid())
                        .and_then(|signal| lib_component.signals().by_uuid(&signal))
                        .map(|signal| signal.name().as_str().to_owned())
                };
                let pads: Vec<(String, Option<String>)> = package
                    .pads()
                    .iter()
                    .map(|p| (p.name().as_str().to_owned(), signal_of(p.uuid())))
                    .collect();
                let listed: Vec<String> = pads
                    .iter()
                    .take(24)
                    .map(|(name, signal)| match signal {
                        Some(signal) if signal != name => format!("{name} ({signal})"),
                        _ => name.clone(),
                    })
                    .collect();
                let more = pads.len().saturating_sub(listed.len());
                let matching: Vec<&str> = pads
                    .iter()
                    .filter(|(_, signal)| {
                        signal.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(pad))
                    })
                    .map(|(name, _)| name.as_str())
                    .collect();
                let hint = if matching.is_empty() {
                    String::new()
                } else {
                    format!(
                        " {pad:?} is a signal name; use its pad {}.",
                        matching.join(" or ")
                    )
                };
                ToolError::not_found(format!(
                    "Pad {pad:?} not found on {designator}. Connections use package pad names; its pads are {}{} (signals in parentheses).{hint}",
                    listed.join(", "),
                    if more > 0 { format!(" and {more} more") } else { String::new() }
                ))
            })?;
            let signal = device
                .pad_signal_map()
                .by_uuid(&physical.uuid())
                .and_then(|mapping| mapping.signal_uuid())
                .ok_or_else(|| {
                    ToolError::invalid(format!("Pad {pad:?} has no component signal."))
                })?;
            (
                signal,
                json!({"pad":pad,"pad_uuid":physical.uuid(),"signal":signal,"net":net_name}),
            )
        } else {
            let signal = lib_component
                .signals()
                .by_name(pad, true)
                .ok_or_else(|| {
                    ToolError::not_found(format!("Signal {pad:?} not found on {designator}."))
                })?
                .uuid();
            (
                signal,
                json!({"signal_name":pad,"signal":signal,"net":net_name}),
            )
        };
        let (net, _) = p.circuit().net_signal_by_name(net_name).ok_or_else(|| {
            ToolError::not_found(format!(
                "Net {net_name:?} not found. Declare it in add_nets or correct the connection."
            ))
        })?;
        if signals
            .insert(signal, net)
            .is_some_and(|previous| previous != net)
        {
            return Err(conflict(format!(
                "Pads of {designator} assign one signal to different nets."
            )));
        }
        if !created && instance.signal(&signal).and_then(|signal| signal.net()) != Some(net) {
            return Err(conflict(format!(
                "{designator}.{pad} is no longer on {net_name}."
            )));
        }
        endpoints.push(endpoint);
    }
    if !created {
        return Ok((id, None));
    }
    let package = device_info.map(|(device, _)| device.package_uuid());
    for (signal, net) in signals {
        connect_design_pin(
            tx,
            page,
            ComponentSignalRef {
                component: id,
                signal,
            },
            net,
            spec.assign_only || defer_stubs,
        )?;
    }
    Ok((
        id,
        Some(
            json!({"field":"add_component","component":key,"designator":designator,
        "uuid":id,"library_component":component,"device":device,
        "package":package,"value":spec.value,"part":part,"attributes":spec.attributes,"connections":endpoints}),
        ),
    ))
}

fn resolve_memberships<'a>(
    p: &Project,
    bindings: &BTreeMap<&str, ComponentInstanceId>,
    name: &str,
    pins: impl IntoIterator<Item = &'a str>,
) -> ToolResult<(NetSignalId, Vec<ComponentSignalRef>)> {
    let (net, _) = p
        .circuit()
        .net_signal_by_name(name)
        .ok_or_else(|| ToolError::not_found(format!("Net {name} not found.")))?;
    let mut signals = Vec::new();
    for endpoint in pins {
        let (key, pin) = resolve::split_pin_ref(endpoint)?;
        let id = *bindings
            .get(key)
            .ok_or_else(|| ToolError::invalid(format!("Unknown component key {key:?}.")))?;
        let resolved = resolve::pin(p, &format!("{id}.{pin}"))?;
        let connected = p
            .circuit()
            .component_instance(id)
            .and_then(|c| c.signal(&resolved.signal.signal))
            .and_then(|s| s.net());
        if connected != Some(net) {
            return Err(ToolError::new(
                ErrorKind::Conflict,
                format!(
                    "{endpoint} ({}) is not connected to {name}.",
                    resolved.label
                ),
            ));
        }
        signals.push(resolved.signal);
    }
    Ok((net, signals))
}

pub fn apply(session: &mut Session, args: DesignApplyArgs) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    let id = resolve::required_uuid(&args.preview, "preview")?;
    let preview = open
        .design_preview
        .as_ref()
        .filter(|p| p.id == id)
        .ok_or_else(|| ToolError::not_found("Unknown design preview."))?;
    if !preview.matches(open.project()) {
        return Err(ToolError::new(
            ErrorKind::StaleRevision,
            "Recompute the design preview.",
        ));
    }
    let overlaps = preview.new_overlaps;
    if args.refuse_overlaps && overlaps > 0 {
        return Err(ToolError::new(
            ErrorKind::Refused,
            format!(
                "The preview adds {overlaps} text overlap(s), see its annotation_changes.introduced. Move the texts in a new design_preview or omit refuse_overlaps."
            ),
        ));
    }
    let count = preview.mutation_count();
    let operations = preview.operation_count();
    let revision_before = preview.revision;
    let preview = open
        .design_preview
        .take()
        .ok_or_else(|| ToolError::not_found("Unknown design preview."))?;
    preview.apply(&mut open.editor)?;
    let output = Written {
        value: (),
        revision_before,
    }
    .output(
        open,
        format!("Applied {operations} design operations."),
        json!({"mutation_count": count, "operation_count": operations, "new_overlaps": overlaps}),
    )?;
    Ok(if overlaps == 0 {
        output
    } else {
        output.warn(format!(
            "The applied preview added {overlaps} text overlap(s) to the sheet. Check design_review and move the texts."
        ))
    })
}

pub fn discard(session: &mut Session, args: DesignPreviewArgs) -> ToolResult<ToolOutput> {
    let id = resolve::required_uuid(&args.preview, "preview")?;
    let open = session.project_mut()?;
    if open
        .design_preview
        .take_if(|preview| preview.id == id)
        .is_none()
    {
        return Err(ToolError::not_found("Unknown design preview."));
    }
    ToolOutput::new("Discarded the design preview.", json!({"preview": id}))
}

/// Places the created anchor components beside their target pins, then
/// wires the facing pins straight to the target or draws the deferred stubs.
/// Anchors sharing a target are placed across the wire from that pin in
/// document order, each further out, and joined by one straight wire.
#[allow(clippy::too_many_arguments)]
fn place_anchors<'a>(
    tx: &mut Transaction<'_>,
    page: SchematicId,
    anchors: &[PinAnchor],
    flip: bool,
    components: &BTreeMap<String, NewComponent>,
    bindings: &BTreeMap<&str, ComponentInstanceId>,
    created: &BTreeSet<&str>,
    block_members: &BTreeSet<ComponentInstanceId>,
    grouped: &BTreeSet<ComponentSignalRef>,
    automatic_groups: impl Iterator<Item = &'a WireGroup> + Clone,
    floating: &BTreeSet<ComponentInstanceId>,
    reviewed: &mut BTreeSet<ComponentInstanceId>,
    added: &mut Vec<serde_json::Value>,
) -> ToolResult<()> {
    let lowered =
        auto_layout::lower_ground_targets(tx.project(), page, bindings, components, anchors)?;
    let anchors = lowered.as_slice();
    // Validate every anchor, then group them by target in document order.
    let mut seen = BTreeSet::new();
    let mut groups: Vec<(&str, Vec<&PinAnchor>)> = Vec::new();
    for anchor in anchors {
        let key = anchor.component.as_str();
        let spec = components.get(key).ok_or_else(|| {
            ToolError::invalid(format!(
                "Anchor component {key:?} must be an add_components key."
            ))
        })?;
        if !seen.insert(key) {
            return Err(ToolError::invalid(format!(
                "{key:?} has more than one anchor."
            )));
        }
        if spec.position.is_some() || spec.rotation.is_some() {
            return Err(ToolError::invalid(format!(
                "Omit the initial position and rotation of anchored component {key:?}; the anchor places it."
            )));
        }
        if block_members.contains(&bindings[key]) {
            return Err(ToolError::invalid(format!(
                "{key:?} combines block placement with a pin anchor."
            )));
        }
        match groups
            .iter_mut()
            .find(|(target, _)| *target == anchor.target)
        {
            Some((_, members)) => members.push(anchor),
            None => groups.push((anchor.target.as_str(), vec![anchor])),
        }
    }
    // Floating parts are placed after the anchors and do not block them.
    let awaiting: BTreeSet<_> = anchors
        .iter()
        .filter(|a| created.contains(a.component.as_str()))
        .map(|a| bindings[a.component.as_str()])
        .chain(floating.iter().copied())
        .collect();
    let mut pending: BTreeSet<_> = tx
        .project()
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?
        .symbols()
        .values()
        .filter(|s| awaiting.contains(&s.component()))
        .map(|s| s.id())
        .collect();
    let mut conflicts = vec![];
    let mut failed = BTreeSet::new();
    // An inferred bank ends at its last member, so parts with more pins
    // than a two-terminal shunt (a tactile switch) go last: their second
    // pin on the facing edge then lies beyond the end of the wire.
    {
        let p = tx.project();
        let sheet = p
            .schematic(page)
            .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
        let pin_count = |anchor: &PinAnchor| {
            bindings
                .get(anchor.component.as_str())
                .and_then(|component| {
                    sheet
                        .symbols()
                        .values()
                        .find(|symbol| symbol.component() == *component)
                })
                .and_then(|symbol| symbol.pins(p.view()).ok())
                .map_or(0, |pins| pins.len())
        };
        for (_, members) in &mut groups {
            if members.iter().all(|a| a.flexible) {
                members.sort_by_cached_key(|a| pin_count(a));
            }
        }
    }
    let rows = auto_layout::support_rows(tx.project(), page, bindings, anchors, flip)?;
    let balanced = auto_layout::across_sides(tx.project(), page, bindings, anchors)?;
    let stairs = auto_layout::stairs(tx.project(), page, bindings, anchors, flip)?;
    groups.sort_by_key(|(target, _)| rows.get(target).map(|r| r.0));
    // Steps of a staircase take the slots of their flight in rank order.
    let mut flights = BTreeMap::<usize, Vec<usize>>::new();
    for (index, (target, _)) in groups.iter().enumerate() {
        if let Some(stair) = stairs.get(target) {
            flights.entry(stair.flight).or_default().push(index);
        }
    }
    for slots in flights.values() {
        let mut steps: Vec<_> = slots.iter().map(|&i| groups[i].clone()).collect();
        steps.sort_by_key(|(target, _)| stairs[target].rank);
        for (&slot, step) in slots.iter().zip(steps) {
            groups[slot] = step;
        }
    }
    let mut reach = BTreeMap::<usize, Length>::new();
    let mut groups = groups.into_iter();
    while let Some((target_ref, members)) = groups.next() {
        let saved = pending.clone();
        let (mark, reviewed_before) = (added.len(), reviewed.clone());
        // A bank without a requested side that cannot hang on its default
        // side is placed again, whole, on the other side of its wire.
        let reversible = members.len() > 1
            && members.iter().all(|anchor| {
                anchor.side.is_none()
                    && matches!(anchor.orientation, None | Some(AnchorStyle::Across))
            });
        let mut place = |tx: &mut Transaction<'_>, reverse: bool| -> ToolResult<()> {
            pending.clone_from(&saved);
            added.truncate(mark);
            reviewed.clone_from(&reviewed_before);
            if let Some((parent, _)) = target_ref.split_once('.')
                && failed.contains(parent)
            {
                return Err(ToolError::invalid(format!(
                    "Placement depends on unresolved anchor {parent}."
                )));
            }
            let target = placed_pin(tx.project(), page, bindings, target_ref)?;
            let owns = members
                .iter()
                .map(|anchor| {
                    placed_pin(
                        tx.project(),
                        page,
                        bindings,
                        &format!("{}.{}", anchor.component, anchor.pin),
                    )
                })
                .collect::<ToolResult<Vec<_>>>()?;
            let fresh = members
                .iter()
                .filter(|anchor| created.contains(anchor.component.as_str()))
                .count();
            if fresh == 0 {
                return Ok(());
            }
            if fresh != members.len() {
                return Err(ToolError::invalid(format!(
                    "Create all parts anchored at {target_ref} in one document."
                )));
            }
            let several = members.len() > 1;
            let stair = stairs.get(target_ref).copied();
            let style = |anchor: &PinAnchor, several: bool| {
                if stair.is_some() {
                    return AnchorStyle::Across;
                }
                anchor.orientation.unwrap_or(if several {
                    AnchorStyle::Across
                } else {
                    AnchorStyle::Inline
                })
            };
            if several
                && members
                    .iter()
                    .any(|anchor| style(anchor, several) == AnchorStyle::Inline)
            {
                return Err(ToolError::invalid(format!(
                    "Several parts anchored at {target_ref} must be placed across; omit orientation or set it to across."
                )));
            }
            let sides: BTreeSet<_> = members.iter().filter_map(|anchor| anchor.side).collect();
            if sides.len() > 1 {
                return Err(ToolError::invalid(format!(
                    "Parts anchored at {target_ref} must use one side."
                )));
            }
            let p = tx.project();
            let sheet = p
                .schematic(page)
                .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
            let grid = *sheet.grid_interval();
            let target_rotation = sheet.symbols()[&target.symbol]
                .pins(p.view())?
                .into_iter()
                .find(|pin| pin.uuid() == target.pin)
                .map(|pin| pin.rotation())
                .ok_or_else(|| ToolError::internal("Target pin is missing."))?;
            let horizontal = matches!(
                (target_rotation.mapped_to_0_360deg().to_micro_deg() / 90_000_000) % 2,
                0
            );
            let side = sides
                .first()
                .map(|side| side.direction())
                .unwrap_or(if horizontal { (0, -1) } else { (1, 0) });
            // The default reflection hangs GND shunts below a horizontal pin;
            // the reflected plan is the fallback when that layout is blocked.
            let side = if flip { (-side.0, -side.1) } else { side };
            // Neighbouring inferred banks on one edge hang apart in both
            // reflections; the choice depends on geometry, not the flip.
            let mut side = balanced.get(target_ref).copied().unwrap_or(side);
            if let Some(stair) = stair {
                side = stair.side;
            }
            if reverse {
                side = (-side.0, -side.1);
            }
            let net_of = |signal: ComponentSignalRef| {
                p.circuit()
                    .component_instance(signal.component)
                    .and_then(|component| component.signal(&signal.signal))
                    .and_then(|signal| signal.net())
            };
            let target_net = net_of(target.signal);
            let wire = target_net.is_some()
                && !grouped.contains(&target.signal)
                && members.iter().all(|anchor| anchor.wire)
                && owns
                    .iter()
                    .all(|own| net_of(own.signal) == target_net && !grouped.contains(&own.signal));
            // A wired connection holds its net label between the target and the
            // first part: one grid step from the lower or left pin, then the text.
            // A shared automatic group also needs a channel between the IC and
            // its support part for the branch and label. Keep explicit distances.
            let branch = !several
                && members[0].distance.is_none()
                && automatic_groups.clone().any(|group| {
                    group.pins.len() > 2
                        && group.pins.contains(&target.signal)
                        && group.pins.contains(&owns[0].signal)
                });
            let label_room = target_net.filter(|_| wire || branch).map(|net| {
                let chars = p
                    .circuit()
                    .net_signal(net)
                    .map_or(8, |net| net.name().as_str().chars().count());
                let room = Length::new(LABEL_CHAR_NM * chars as i64 + LABEL_END_NM) + grid;
                let step = grid.to_nm();
                Length::new((room.to_nm() + step - 1).div_euclid(step) * step)
            });
            // An across part on the facing pin will grow back toward the IC.
            // Leave its starting offset plus a labeled pin stub in that gap.
            // A branch from the far pin grows away and needs no extra clearance.
            let mut clearance = label_room;
            if branch
                && matches!(
                    style(members[0], several),
                    AnchorStyle::Inline | AnchorStyle::Series
                )
            {
                for (next_target, children) in groups.as_slice() {
                    let child = children[0];
                    if style(child, children.len() > 1) == AnchorStyle::Across
                        && placed_pin(p, page, bindings, next_target)?.signal == owns[0].signal
                    {
                        let offset = units::length(child.distance.unwrap_or(5.08))?;
                        clearance = Some(
                            label_room
                                .map_or(offset, |room| room.max(offset))
                                .to_nm()
                                .checked_add(PIN_ROOM.to_nm())
                                .map(Length::new)
                                .ok_or_else(|| {
                                    ToolError::invalid("Anchor clearance exceeds the length range.")
                                })?,
                        );
                        break;
                    }
                }
            }
            // A series part with other assigned pins needs a lane for
            // their label stubs in addition to the facing shunt.
            if branch
                && members[0].distance.is_none()
                && components[&members[0].component].connections.len() > 2
            {
                clearance = clearance.map(|v| v + grid * 2);
            }
            // The group still has to reach other pins of this edge (EN to
            // VIN of a regulator). Its wire runs outside the stubs of the
            // pins in between, so the part stays beyond them.
            if branch
                && let Some(group) = automatic_groups.clone().find(|group| {
                    group.pins.contains(&target.signal) && group.pins.contains(&owns[0].signal)
                })
                && let Some(channel) = stub_channel(p, page, &target, &group.pins, grid)?
            {
                clearance = Some(clearance.map_or(channel, |c| c.max(channel)));
            }
            let mut placed_group = BTreeSet::new();
            let mut previous: Option<Length> = None;
            let mut points = Vec::new();
            for (anchor, own) in members.iter().zip(&owns) {
                let requested = units::length(anchor.distance.unwrap_or(5.08))?;
                let distance = match previous {
                    None => clearance.map_or(requested, |room| requested.max(room)),
                    Some(last) => requested.max(last + grid),
                };
                // A step starts beyond the previous one and its fields.
                let distance = match stair.and_then(|stair| reach.get(&stair.flight)) {
                    Some(&last) => distance.max(last + grid * 2),
                    None => distance,
                };
                let mut distance = distance;
                let orientation = match style(anchor, several) {
                    AnchorStyle::Row => {
                        let &(outward, offset) = rows
                            .get(target_ref)
                            .ok_or_else(|| ToolError::internal("Missing support row."))?;
                        distance = outward;
                        AnchorOrientation::Row { side, offset }
                    }
                    AnchorStyle::Inline => AnchorOrientation::Inline,
                    AnchorStyle::Series => AnchorOrientation::Series,
                    AnchorStyle::Across => AnchorOrientation::Across { side },
                };
                pending.remove(&own.symbol);
                let attempt = |orientation| PlaceAtPin {
                    schematic: page,
                    symbol: own.symbol,
                    pin: own.pin,
                    target: (target.symbol, target.pin),
                    distance,
                    max_steps: 12,
                    orientation,
                    group: placed_group.clone(),
                };
                let mut used = orientation;
                let mut result = tx.run(attempt(orientation).with_pending(&pending));
                if let Err(foilfern_editor::Error::InvalidArgument(_)) = &result {
                    if matches!(orientation, AnchorOrientation::Across { .. })
                        && sides.is_empty()
                        && placed_group.is_empty()
                    {
                        side = (-side.0, -side.1);
                        used = AnchorOrientation::Across { side };
                        result = tx.run(attempt(used).with_pending(&pending));
                    } else if matches!(orientation, AnchorOrientation::Inline)
                        && anchor.flexible
                        && !several
                    {
                        // An inferred shunt can hang beside its pin when the
                        // line beyond the pin is taken. Keep the inline error.
                        for across in [side, (-side.0, -side.1)] {
                            let alternative = AnchorOrientation::Across { side: across };
                            let placed = tx.run(attempt(alternative).with_pending(&pending));
                            if placed.is_ok() {
                                used = alternative;
                                result = placed;
                                break;
                            }
                        }
                    }
                }
                let placed = result.map_err(|error| {
                    ToolError::invalid(format!(
                        "Anchor {}.{} at {target_ref}: {error}",
                        anchor.component, anchor.pin
                    ))
                    .with_details(json!({"anchor_component":anchor.component}))
                })?;
                placed_group.insert(own.symbol);
                previous = Some(placed.distance);
                if let Some(stair) = stair {
                    reach.insert(stair.flight, placed.distance);
                }
                reviewed.insert(own.signal.component);
                points.push((placed.target, placed.pin));
                let mut change = json!({"field":"anchor_position","component":anchor.component,
                "pin":anchor.pin,"target":target_ref,"position":views::point(placed.position),
                "rotation":units::deg(placed.rotation),"distance_mm":placed.distance.to_mm(),
                "orientation":match used {
                    AnchorOrientation::Row { .. } => "row",
                    AnchorOrientation::Inline | AnchorOrientation::Series => "inline",
                    AnchorOrientation::Across { .. } => "across",
                },
                "wired":wire});
                if let Some(segment) = placed.removed_stub {
                    change["removed_target_stub"] = json!(segment);
                }
                added.push(change);
            }
            if let (true, Some(net)) = (wire, target_net) {
                let (start, first) = points[0];
                let low = start.min(first);
                let label = if start.y == first.y {
                    Point::new(low.x + grid, low.y)
                } else {
                    Point::new(low.x, low.y + grid)
                };
                let pins: Vec<_> = std::iter::once(target.signal)
                    .chain(owns.iter().map(|own| own.signal))
                    .collect();
                let paths = (0..owns.len())
                    .map(|i| vec![WirePathPoint::Pin(i), WirePathPoint::Pin(i + 1)])
                    .collect();
                tx.run(DrawWirePaths {
                    schematic: page,
                    groups: vec![WirePathSpec {
                        group: WireGroup {
                            schematic: page,
                            net,
                            pins,
                        },
                        paths,
                        label: Some(WireWaypoint {
                            x: WireCoordinate::Absolute(label.x),
                            y: WireCoordinate::Absolute(label.y),
                        }),
                    }],
                })?;
            }
            // Draw the stubs deferred at creation for the remaining pins.
            for (anchor, own) in members.iter().zip(&owns) {
                if components[&anchor.component].assign_only {
                    continue;
                }
                let id = own.signal.component;
                let instance = tx
                    .project()
                    .circuit()
                    .component_instance(id)
                    .ok_or_else(|| ToolError::internal("Anchored component is missing."))?;
                let pending: Vec<_> = instance
                    .signals()
                    .iter()
                    .filter_map(|(uuid, signal)| Some((*uuid, signal.net()?)))
                    .map(|(signal, net)| {
                        (
                            ComponentSignalRef {
                                component: id,
                                signal,
                            },
                            net,
                        )
                    })
                    .filter(|(signal, _)| {
                        !grouped.contains(signal) && !(wire && *signal == own.signal)
                    })
                    .collect();
                for (signal, net) in pending {
                    connect_design_pin(tx, page, signal, net, false)?;
                }
            }
            Ok(())
        };
        let mut outcome = tx.with_savepoint(|tx| place(tx, false));
        if let Err(first) = &mut outcome
            && reversible
        {
            match tx.with_savepoint(|tx| place(tx, true)) {
                Ok(()) => outcome = Ok(()),
                Err(other) => {
                    first.message = format!(
                        "{} On the other side of the wire: {}",
                        first.message, other.message
                    );
                }
            }
        }
        if let Err(err) = outcome {
            if !matches!(
                err.kind,
                ErrorKind::InvalidArgument | ErrorKind::Conflict | ErrorKind::NotFound
            ) {
                return Err(err);
            }
            pending = saved;
            // Forget what the rolled-back attempts reported.
            added.truncate(mark);
            *reviewed = reviewed_before;
            let keys = members
                .iter()
                .map(|anchor| anchor.component.as_str())
                .collect::<Vec<_>>();
            failed.extend(keys.iter().copied());
            let suggestion = match members[0].side {
                Some(AnchorSide::Left) => "Try side right.",
                Some(AnchorSide::Right) => "Try side left.",
                Some(AnchorSide::Up) => "Try side down.",
                Some(AnchorSide::Down) => "Try side up.",
                None if members.len() > 1 => {
                    "Move the bank to the opposite side or increase its distance."
                }
                None => "Try across placement or group same-net pins with bank_targets.",
            };
            let failed = err.details.as_ref().map(|d| d["anchor_component"].clone());
            conflicts.push(json!({"target":target_ref,"components":keys,"failed":failed,"message":err.message,"suggestion":suggestion}));
        }
    }
    if !conflicts.is_empty() {
        let text = if conflicts.len() == 1 {
            conflicts[0]["message"]
                .as_str()
                .unwrap_or("Anchor conflict.")
                .to_owned()
        } else {
            let targets = conflicts
                .iter()
                .filter_map(|v| v["target"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{} anchor groups could not be placed at {targets}. See error.details.anchor_conflicts.",
                conflicts.len()
            )
        };
        let mut err = ToolError::invalid(text);
        err.details = Some(json!({"anchor_conflicts":conflicts}));
        return Err(err);
    }
    Ok(())
}

/// Estimated net label width per character and end allowance (nm), as the
/// editor's label clearance estimate.
const LABEL_CHAR_NM: i64 = 900_000;
const LABEL_END_NM: i64 = 400_000;

/// A placed pin on the page, resolved from `key.pin`.
struct PlacedPinRef {
    signal: ComponentSignalRef,
    symbol: SymbolId,
    pin: Uuid,
}

fn placed_pin(
    p: &Project,
    page: SchematicId,
    bindings: &BTreeMap<&str, ComponentInstanceId>,
    reference: &str,
) -> ToolResult<PlacedPinRef> {
    let (key, pin) = resolve::split_pin_ref(reference)?;
    let id = *bindings
        .get(key)
        .ok_or_else(|| ToolError::invalid(format!("Unknown component key {key:?}.")))?;
    let signal = resolve::pin(p, &format!("{id}.{pin}"))?.signal;
    let sheet = p
        .schematic(page)
        .ok_or_else(|| ToolError::not_found("Schematic not found."))?;
    let mut found = Vec::new();
    for symbol in sheet.symbols().values().filter(|s| s.component() == id) {
        for view in symbol.pins(p.view())? {
            if view.signal() == signal {
                found.push((symbol.id(), view.uuid()));
            }
        }
    }
    match found.as_slice() {
        [(symbol, pin)] => Ok(PlacedPinRef {
            signal,
            symbol: *symbol,
            pin: *pin,
        }),
        [] => Err(ToolError::invalid(format!(
            "{reference} has no placed pin on this sheet."
        ))),
        _ => Err(ToolError::invalid(format!(
            "{reference} has more than one placed pin on this sheet."
        ))),
    }
}

/// Reviewed components whose placed symbols on `schematic` have pins off the
/// page grid, with the number of such pins.
fn off_grid_pins(
    project: &Project,
    schematic: &foilfern_core::project::schematic::Schematic,
    reviewed: &BTreeSet<ComponentInstanceId>,
) -> ToolResult<Vec<serde_json::Value>> {
    let grid = schematic.grid_interval();
    let step = grid.to_nm();
    // Off-grid pin count and, when every pin of every symbol of the
    // component shares one offset, the move that puts them on the grid.
    let mut counts: BTreeMap<ComponentInstanceId, (usize, Option<Point>)> = BTreeMap::new();
    for symbol in schematic.symbols().values() {
        if !reviewed.contains(&symbol.component()) {
            continue;
        }
        let pins = symbol.pins(project.view())?;
        let off = pins
            .iter()
            .filter(|pin| !pin.position().is_on_grid(grid))
            .count();
        if off == 0 {
            continue;
        }
        // The smaller of the two moves along each axis.
        let correction = |v: Length| {
            let r = v.to_nm().rem_euclid(step);
            Length::new(if r * 2 > step { step - r } else { -r })
        };
        let moves: BTreeSet<_> = pins
            .iter()
            .map(|pin| {
                let p = pin.position();
                (correction(p.x).to_nm(), correction(p.y).to_nm())
            })
            .collect();
        let shift = match moves.iter().collect::<Vec<_>>().as_slice() {
            [(x, y)] => Some(Point::new(Length::new(*x), Length::new(*y))),
            _ => None,
        };
        let entry = counts.entry(symbol.component()).or_insert((0, shift));
        entry.0 += off;
        if entry.1 != shift {
            entry.1 = None;
        }
    }
    let mut entries: Vec<_> = counts
        .into_iter()
        .map(|(component, pins)| (resolve::designator(project, component), pins))
        .collect();
    entries.sort_by(|a, b| natural_designator_order(&a.0, &b.0));
    Ok(entries
        .into_iter()
        .map(|(component, (pins, shift))| {
            let mut entry = json!({"component": component, "pins": pins});
            if let Some(shift) = shift {
                entry["move_mm"] = json!({"x": shift.x.to_mm(), "y": shift.y.to_mm()});
            }
            entry
        })
        .collect())
}

/// Orders designators by prefix, then number ("C2" before "C10").
fn natural_designator_order(a: &str, b: &str) -> std::cmp::Ordering {
    let split = |s: &str| {
        let digits = s.trim_end_matches(|c: char| c.is_ascii_digit());
        (digits.to_owned(), s[digits.len()..].parse::<u64>().ok())
    };
    split(a).cmp(&split(b)).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::project::{ProjectCreateArgs, project_create};

    #[test]
    fn managed_attributes_require_explicit_keys_and_preserve_units() {
        for invalid in [json!({"set": "x"}), json!({"expected":"x"}), json!({})] {
            assert!(serde_json::from_value::<ManagedAttribute>(invalid).is_err());
        }
        let id = ComponentInstanceId(Uuid::new_random());
        let mut attrs = AttributeList::new();
        let typed: Attribute = serde_json::from_value(json!({
            "key":"RESISTANCE", "type":"resistance", "unit":"ohm","value":"10"
        }))
        .unwrap();
        attrs.push(typed.clone());
        let update = |value: &str| {
            let edits = serde_json::from_value(json!({"RESISTANCE":{"expected":"10","set":value}}))
                .unwrap();
            edit_attributes("r", id, &attrs, &edits, &mut Vec::new())
        };
        assert!(update("10").unwrap().is_none());
        assert!(update("invalid").is_err());
        let changed = update("20").unwrap().unwrap();
        let new = changed.by_name("RESISTANCE", true).unwrap();
        assert_eq!(new.attribute_type(), typed.attribute_type());
        assert_eq!(new.unit(), typed.unit());
        assert_eq!(new.value(), "20");
    }

    #[test]
    fn schematic_preview_admission_is_shared_and_released() {
        let state = crate::McpState::new(Arc::new(crate::StandaloneHost));
        let client = state.clone();
        let permit = state.schematic_previews().try_start(None).unwrap();
        assert!(client.schematic_previews().try_start(None).is_err());
        drop(permit);
        assert!(client.schematic_previews().try_start(None).is_ok());
    }

    #[test]
    fn detached_preview_refuses_changed_and_reopened_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let mut session = Session::new();
        let args: ProjectCreateArgs = serde_json::from_value(json!({
            "name":"Preview source", "directory":tmp.path().join("project")
        }))
        .unwrap();
        let created = project_create(&mut session, args).unwrap();
        let path = created.result["path"].as_str().unwrap();
        let doc = || {
            serde_json::from_value(json!({"version":1,"schematic":"Main","notes":[
                {"text":"preview note","position":{"x":0,"y":0},"height":1.5}
            ]}))
            .unwrap()
        };

        let prepared = prepare(capture(&mut session, doc()).unwrap(), |_| Ok(())).unwrap();
        session
            .project_mut()
            .unwrap()
            .editor
            .execute_atomic("Edit net", |tx| {
                tx.run(AddNet::default())?;
                Ok::<_, foilfern_editor::Error>(())
            })
            .unwrap();
        assert_eq!(
            publish(&mut session, prepared).unwrap_err().kind,
            ErrorKind::StaleRevision
        );
        assert!(session.project().unwrap().design_preview.is_none());
        session.project_mut().unwrap().save().unwrap();
        session.project = None;
        session.open_project(path).unwrap();

        let prepared = prepare(capture(&mut session, doc()).unwrap(), |_| Ok(())).unwrap();
        session.project = None;
        session.open_project(path).unwrap();
        assert_eq!(
            prepared.preview.revision,
            session.project().unwrap().project().revision()
        );
        assert!(!Weak::ptr_eq(
            &prepared.source_project,
            &Arc::downgrade(&session.shared_project().unwrap())
        ));
        assert_eq!(
            publish(&mut session, prepared).unwrap_err().kind,
            ErrorKind::StaleRevision
        );
        assert!(session.project().unwrap().design_preview.is_none());

        let prepared = prepare(capture(&mut session, doc()).unwrap(), |_| Ok(())).unwrap();
        let output = publish(&mut session, prepared).unwrap();
        assert_eq!(output.result["diff"].as_array().unwrap().len(), 1);
        assert!(
            session.project().unwrap().project().schematics()[0]
                .texts()
                .is_empty()
        );
    }
}
