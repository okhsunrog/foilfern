//! Port of libs/librepcb/core/3d/scenedata3d.{h,cpp}, Board::buildScene3D()
//! and the geometric preparation in project/board/realisticboardpainter.cpp.
//!
//! An owned, renderer-independent snapshot feeds vector/2D renderers and
//! future 3D mesh builders. Existing pad rules, stroke fonts and Clipper 1
//! reproduce LibrePCB's physical geometry; there is no toolkit or GPU state.
mod extract;
mod surface;
#[cfg(test)]
mod tests;

use crate::{
    export::BoardSide,
    geometry::{NonEmptyPath, Path},
    library::dev::Part,
    project::{
        BoardId, ComponentInstanceId, Project, ProjectAttributeLookup, Result,
        board::{Board, BoardDevice},
    },
    types::{Angle3D, Layer, PcbColor, Point, Point3D, PositiveLength, Uuid},
    utils::transform::Transform,
};
use std::collections::{BTreeMap, BTreeSet};

/// A drill's requested layer span, retained independently of the flat view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PhysicalHoleDepth {
    Through,
    Layers { start: Layer, end: Layer },
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysicalHole {
    pub path: NonEmptyPath,
    pub diameter: PositiveLength,
    pub plated: bool,
    pub via: bool,
    pub depth: PhysicalHoleDepth,
    /// Resolved physical span on enabled copper layers. Invalid via spans
    /// have no drill; flat exports still follow the requested source span.
    pub drill_layer_span: Option<(Layer, Layer)>,
}
/// A model reference and placement, without reading or tessellating STEP.
#[derive(Debug, Clone)]
pub struct PhysicalDevice {
    pub component: ComponentInstanceId,
    pub name: String,
    pub package: Uuid,
    pub model: Uuid,
    pub transform: Transform,
    pub model_position: Point3D,
    pub model_rotation: Angle3D,
    /// Lines printed on the assembled part, see [`Self::printed`].
    pub marking: Vec<String>,
}
fn marking_lines(text: &str) -> Vec<String> {
    let lines = text.split('|').map(str::trim);
    lines.filter(|l| !l.is_empty()).map(str::to_owned).collect()
}
impl PhysicalDevice {
    /// Key of the attribute with the text printed on a part, as its datasheet
    /// shows it: `STM32F|042K6T6` has two lines. It belongs to a part, or to a
    /// component to cover all its parts. This is a convention of Foilfern;
    /// LibrePCB keeps it like any other attribute.
    pub const MARKING: &str = "MARKING";

    /// The lines printed on a device in an assembly variant. Alternative
    /// parts can be marked differently, the first one counts.
    pub fn printed(
        project: &Project,
        board: &Board,
        device: &BoardDevice,
        parts: &[Part],
    ) -> Result<Vec<String>> {
        for part in parts {
            let lookup = ProjectAttributeLookup::for_device(project, board, device, Some(part));
            let Some(text) = lookup.try_value(Self::MARKING)? else {
                continue;
            };
            let lines = marking_lines(&lookup.try_substitute(&text)?);
            if !lines.is_empty() {
                return Ok(lines);
            }
        }
        Ok(Vec::new())
    }
}
/// A pad of a device which gets solder, with or without the device assembled.
/// Paths are in board coordinates.
#[derive(Debug, Clone)]
pub struct PhysicalPad {
    pub component: ComponentInstanceId,
    /// Designator of the component.
    pub device: String,
    /// Where the device is. A mirrored one is on the bottom side.
    pub placement: Transform,
    /// It belongs to pin 1, or A1 of a grid.
    pub first: bool,
    pub position: Point,
    /// Outlines of the copper on the top and on the bottom side.
    pub copper: [Vec<Path>; 2],
    /// Drills with their diameters.
    pub holes: Vec<(NonEmptyPath, PositiveLength)>,
}
/// Prepared flat material regions in board coordinates (nm, Y up).
/// Contours use even-odd winding, retaining holes as separate contours.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardSurfaceGeometry {
    pub body: Vec<Path>,
    /// Copper by layer, clipped using this projection's drill visibility.
    pub copper: BTreeMap<Layer, Vec<Path>>,
    pub solder_resist: Vec<Path>,
    pub silkscreen: Vec<Path>,
    pub solder_paste: BTreeMap<Layer, Vec<Path>>,
}
/// Physical board data shared by flat exports and future 3D consumers.
/// Canonical outlines/drill spans remain available for extrusion; flat
/// material regions reproduce upstream's top/bottom projection rules.
#[derive(Debug, Clone)]
pub struct BoardPhysicalGeometry {
    pub board: BoardId,
    pub project_revision: u64,
    pub thickness: PositiveLength,
    pub inner_layer_count: u32,
    pub solder_resist: Option<PcbColor>,
    pub silkscreen: PcbColor,
    pub outlines: Vec<Path>,
    pub cutouts: Vec<Path>,
    pub holes: Vec<PhysicalHole>,
    pub devices: Vec<PhysicalDevice>,
    pub pads: Vec<PhysicalPad>,
    pub areas: BTreeMap<Layer, Vec<Path>>,
    pub surfaces: [BoardSurfaceGeometry; 2],
    silkscreen_layers: [BTreeSet<Layer>; 2],
}
static_assertions::assert_impl_all!(BoardPhysicalGeometry: Send, Sync);

impl BoardPhysicalGeometry {
    pub fn surface(&self, side: BoardSide) -> &BoardSurfaceGeometry {
        &self.surfaces[usize::from(side == BoardSide::Bottom)]
    }
    /// Source tolerance for physical polygon clipping: 5 micrometres.
    pub fn arc_tolerance() -> PositiveLength {
        PositiveLength::new(crate::types::Length::new(5_000)).expect("positive constant")
    }
}
