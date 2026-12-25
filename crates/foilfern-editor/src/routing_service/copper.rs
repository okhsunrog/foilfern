//! Explicit copper prepared and validated on a detached routing board.

mod apertures;
mod beside;
mod bundle;
pub use beside::{LonePads, PlannedViasBeside, ViasBeside};
pub use bundle::{BundleLine, BundleWay, PlannedBundle};

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::{BoardId, ComponentInstanceId, PadApertures, PlaneId, Project};
use foilfern_core::types::{Angle, Layer, Point, PositiveLength, Uuid};
use foilfern_core::utils::painter_path::PainterPathPx;
use foilfern_i18n::tr;
use serde::Serialize;

use crate::commands::{
    AddPlane, AddTrace, AddVia, Autoroute, BoardSelection, JoinLooseEnds, MoveDevice, NetRef,
    TraceEndpoint, resolve_board,
};
use crate::{Command, Error, ProjectEditor, Result};

use super::{
    CopperAddition, PlannedStitching, RoutingCandidateDetails, RoutingEditTrial, RoutingError,
    region,
};

#[derive(Debug, Clone)]
pub enum CopperEndpoint {
    Existing(TraceEndpoint),
    /// Index in the plan's via list, resolved after placement.
    NewVia(usize),
}

impl CopperEndpoint {
    fn resolve(self, vias: &[Uuid]) -> Result<TraceEndpoint> {
        match self {
            Self::Existing(endpoint) => Ok(endpoint),
            Self::NewVia(index) => vias
                .get(index)
                .copied()
                .map(TraceEndpoint::Via)
                .ok_or_else(|| Error::InvalidArgument(format!("Unknown planned via {index}"))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlannedTrace {
    pub start: CopperEndpoint,
    pub end: CopperEndpoint,
    pub points: Vec<Point>,
    pub layer: Option<Layer>,
    pub width: Option<PositiveLength>,
    pub segment_widths: Vec<PositiveLength>,
    pub net: Option<NetRef>,
}

#[derive(Debug, Clone)]
pub struct PlannedPlacement {
    pub component: ComponentInstanceId,
    pub position: Option<Point>,
    pub rotation: Option<Angle>,
}

/// A native pour and the pads whose centers must share one surviving fragment.
#[derive(Debug, Clone)]
pub struct PlannedPlane {
    pub add: AddPlane,
    pub require_pads: Vec<(ComponentInstanceId, Uuid)>,
}

/// Indices identify fragments within one fill only. Recompute after each DRC,
/// including after replay of a base candidate and after applying the patch.
#[derive(Debug, Clone, Serialize)]
pub struct PlaneFill {
    pub uuid: PlaneId,
    pub fragments: usize,
    #[serde(skip)]
    required: Vec<(ComponentInstanceId, Uuid)>,
    /// One fragment index per required pad in request order, or null if missed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pad_fragments: Vec<Option<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub single_fragment: Option<bool>,
}

impl RoutingCandidateDetails {
    pub(super) fn measure_planes(&mut self, project: &Project, board: BoardId) -> Result<()> {
        let Self::Copper { copper, .. } = self else {
            return Ok(());
        };
        let board = resolve_board(project, Some(board))?;
        for fill in &mut copper.planes {
            let fragments = board.derived().fragments_of(fill.uuid);
            fill.fragments = fragments.len();
            if fill.required.is_empty() {
                continue;
            }
            let plane = board
                .plane(fill.uuid)
                .ok_or_else(|| Error::not_found("Plane", fill.uuid))?;
            let mut centers = Vec::with_capacity(fill.required.len());
            for &(component, pad) in &fill.required {
                let view = board
                    .device(component)
                    .ok_or_else(|| Error::not_found("Device", component))?
                    .pad(&pad, project.library(), project.circuit())?
                    .ok_or_else(|| Error::not_found("Pad", pad))?;
                if view.net().is_none()
                    || view.net() != plane.net()
                    || !view.is_on_layer(plane.layer())
                {
                    return Err(Error::InvalidArgument(tr!(
                        "librepcb::editor::CmdBoardPlaneAdd",
                        "Required pad {0} must belong to the plane net and layer.",
                        view.name_or_uuid()
                    )));
                }
                centers.push(view.position().to_px());
            }
            // Same boundary and hole handling as the native air-wire builder.
            // A trace or another layer cannot disguise a split in this pour.
            fill.pad_fragments = vec![None; centers.len()];
            for (index, fragment) in fragments.iter().enumerate() {
                let path = PainterPathPx::from_paths([fragment]);
                for (center, contact) in centers.iter().zip(&mut fill.pad_fragments) {
                    if path.contains_point(*center) {
                        *contact = Some(index);
                    }
                }
            }
            let first = fill.pad_fragments[0];
            fill.single_fragment =
                Some(first.is_some() && fill.pad_fragments.iter().all(|f| *f == first));
        }
        Ok(())
    }
}

/// One SMT pad, a through via and an optional exit on another copper layer.
/// Offsets are board-axis vectors from the pad and the via respectively.
#[derive(Debug, Clone)]
pub struct PlannedPadFanout {
    pub pad: (ComponentInstanceId, Uuid),
    pub via_offset: Point,
    pub exit: Option<(Layer, Point)>,
    pub drill: PositiveLength,
    pub size: PositiveLength,
    pub width: PositiveLength,
}

impl PlannedPadFanout {
    /// Resolve against the trial board after any base candidate and placements.
    fn expand(
        &self,
        project: &Project,
        board_id: BoardId,
        vias: &mut Vec<AddVia>,
        traces: &mut Vec<PlannedTrace>,
    ) -> Result<()> {
        let board = resolve_board(project, Some(board_id))?;
        let (component, pad) = self.pad;
        let view = board
            .device(component)
            .ok_or_else(|| Error::not_found("Device", component))?
            .pad(&pad, project.library(), project.circuit())?
            .ok_or_else(|| Error::not_found("Pad", pad))?;
        let net = view.net().ok_or(Error::PadNotConnected)?;
        if view.properties().is_tht() {
            return Err(Error::InvalidArgument(tr!(
                "librepcb::editor::BoardEditorState_DrawTrace",
                "Pad fanout requires an SMT pad."
            )));
        }
        if self.size <= self.drill {
            return Err(Error::InvalidArgument(tr!(
                "librepcb::editor::BoardEditorState_AddVia",
                "Pad fanout via size must exceed its drill diameter."
            )));
        }
        let translated = |origin: Point, offset: Point| -> Result<Point> {
            let overflow = || {
                Error::InvalidArgument(tr!(
                    "librepcb::editor::BoardEditorState_DrawTrace",
                    "Pad fanout coordinate out of range."
                ))
            };
            Ok(Point::from_nm(
                origin
                    .x
                    .to_nm()
                    .checked_add(offset.x.to_nm())
                    .ok_or_else(overflow)?,
                origin
                    .y
                    .to_nm()
                    .checked_add(offset.y.to_nm())
                    .ok_or_else(overflow)?,
            ))
        };
        let position = translated(view.position(), self.via_offset)?;
        let via = CopperEndpoint::NewVia(vias.len());
        vias.push(AddVia {
            board: Some(board_id),
            position,
            net: Some(NetRef::Id(net)),
            start_layer: None,
            end_layer: None,
            drill_diameter: Some(self.drill),
            size: Some(self.size),
            exposure: None,
        });
        let link = |start, end, layer| PlannedTrace {
            start,
            end,
            layer: Some(layer),
            width: Some(self.width),
            segment_widths: Vec::new(),
            points: Vec::new(),
            net: None,
        };
        traces.push(link(
            CopperEndpoint::Existing(TraceEndpoint::FootprintPad { component, pad }),
            via.clone(),
            view.solder_layer(),
        ));
        if let Some((layer, offset)) = self.exit {
            if layer == view.solder_layer()
                || !board.copper_layers().contains(&layer)
                || offset.is_origin()
            {
                return Err(Error::InvalidArgument(tr!(
                    "librepcb::editor::BoardEditorState_DrawTrace",
                    "Pad fanout requires a nonzero exit on a different enabled copper layer."
                )));
            }
            let exit = translated(position, offset)?;
            traces.push(link(
                via,
                CopperEndpoint::Existing(TraceEndpoint::Point(exit)),
                layer,
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct CopperPlan {
    pub board: BoardId,
    pub remove_traces: BTreeSet<Uuid>,
    pub remove_vias: BTreeSet<Uuid>,
    pub placements: Vec<PlannedPlacement>,
    pub planes: Vec<PlannedPlane>,
    pub pad_apertures: BTreeMap<(ComponentInstanceId, Uuid), PadApertures>,
    pub pad_fanouts: Vec<PlannedPadFanout>,
    pub vias: Vec<AddVia>,
    pub traces: Vec<PlannedTrace>,
    /// Lines side by side, drawn like the traces above.
    pub bundles: Vec<PlannedBundle>,
    /// Places vias near pads, after the vias and traces above.
    pub vias_beside: Vec<PlannedViasBeside>,
    /// Joins the finished pours of these nets, after everything else.
    pub stitching: Vec<PlannedStitching>,
}

pub(super) struct StagedCopper {
    pub vias: Vec<Uuid>,
    pub trace_segments: usize,
    pub bundles: Vec<Vec<BundleWay>>,
    pub vias_beside: Vec<ViasBeside>,
    pub planes: Vec<PlaneFill>,
    /// Still to be done, after all other copper.
    pub stitching: Vec<PlannedStitching>,
}

impl CopperPlan {
    pub(super) fn run(
        mut self,
        sandbox: &mut ProjectEditor,
    ) -> std::result::Result<StagedCopper, RoutingError> {
        if !self.pad_apertures.is_empty() {
            let edits = apertures::mutations(sandbox.project(), self.board, &self.pad_apertures)?;
            sandbox.apply_mutations(
                tr!(
                    "librepcb::editor::CmdFootprintPadEdit",
                    "Edit pad apertures"
                ),
                edits,
            )?;
        }
        let mut removed: BTreeSet<_> = self
            .remove_traces
            .union(&self.remove_vias)
            .copied()
            .collect();
        let protection_baseline = if removed.is_empty() && self.placements.is_empty() {
            None
        } else {
            let project = sandbox.project();
            let board = resolve_board(project, Some(self.board))?;
            region::check_rip_up_permissions(project, self.board, &removed)?;
            let mut selection = BoardSelection::default();
            let before = region::copper(project, board)?;
            for &uuid in &self.remove_traces {
                let trace = before
                    .get(&uuid)
                    .filter(|item| !item.is_via())
                    .ok_or_else(|| Error::not_found("Trace", uuid))?;
                trace.select_trace(uuid, &mut selection);
            }
            for &uuid in &self.remove_vias {
                let via = before
                    .get(&uuid)
                    .filter(|item| item.is_via())
                    .ok_or_else(|| Error::not_found("Via", uuid))?;
                via.select_via(uuid, board, &self.remove_traces, &mut selection)?;
            }
            if !removed.is_empty() {
                sandbox.execute(region::RipUp {
                    board: self.board,
                    selection,
                })?;
            }
            Some(before)
        };
        let mut moved = BTreeSet::new();
        for placement in self.placements {
            let board = resolve_board(sandbox.project(), Some(self.board))?;
            let device = board
                .device(placement.component)
                .ok_or_else(|| Error::not_found("Device", placement.component))?;
            if device.locked() {
                return Err(RoutingError::Refused(format!(
                    "Cannot move locked device {}.",
                    placement.component
                )));
            }
            if !moved.insert(placement.component)
                || (placement.position.is_none() && placement.rotation.is_none())
            {
                return Err(Error::InvalidArgument(format!(
                    "Supply one position or rotation change for device {}.",
                    placement.component
                ))
                .into());
            }
            sandbox.execute(MoveDevice {
                component: placement.component.into(),
                board: Some(self.board),
                position: placement.position,
                rotation: placement.rotation,
                mirrored: None,
                locked: None,
            })?;
        }
        for fanout in self.pad_fanouts {
            fanout.expand(
                sandbox.project(),
                self.board,
                &mut self.vias,
                &mut self.traces,
            )?;
        }
        let mut bundles = Vec::with_capacity(self.bundles.len());
        for bundle in self.bundles {
            let project = sandbox.project();
            let board = resolve_board(project, Some(self.board))?;
            bundles.push(bundle.expand(project, board, &self.vias, &mut self.traces)?);
        }
        let mut vias = Vec::with_capacity(self.vias.len());
        for mut via in self.vias {
            via.board = Some(self.board);
            vias.push(sandbox.execute(via)?.via);
        }
        let mut segments = 0;
        let mut drawn = BTreeSet::new();
        for trace in self.traces {
            let cmd = AddTrace {
                board: Some(self.board),
                start: trace.start.resolve(&vias)?,
                end: trace.end.resolve(&vias)?,
                points: trace.points,
                layer: trace.layer,
                width: trace.width,
                net: trace.net,
            }
            // An end at the exact centre of a pad, via or junction means it.
            .attach_at_points(sandbox.project())?;
            let added = sandbox.execute_atomic(cmd.text(), |tx| {
                cmd.execute_with_widths(tx, &trace.segment_widths)
            })?;
            segments += added.traces.len();
            drawn.extend(added.net);
        }
        // A trace can end in the middle of one which was drawn before it, or
        // of one after it.
        let split = sandbox.execute(JoinLooseEnds {
            board: self.board,
            nets: drawn,
        })?;
        segments += split.len();
        removed.extend(split.iter().map(|(trace, _)| *trace));
        let mut vias_beside = Vec::with_capacity(self.vias_beside.len());
        for plan in self.vias_beside {
            let found = plan.run(sandbox, self.board)?;
            // Each via has one straight trace.
            segments += found.vias;
            vias_beside.push(found);
        }
        if let Some(before) = protection_baseline {
            let project = sandbox.project();
            let after = region::copper(project, resolve_board(project, Some(self.board))?)?;
            region::ensure_preserved_copper(&before, &after, &removed)?;
        }
        let mut planes = Vec::with_capacity(self.planes.len());
        for mut plane in self.planes {
            plane.add.board = Some(self.board);
            planes.push(PlaneFill {
                uuid: sandbox.execute(plane.add)?,
                fragments: 0,
                required: plane.require_pads,
                pad_fragments: Vec::new(),
                single_fragment: None,
            });
        }
        Ok(StagedCopper {
            vias,
            trace_segments: segments,
            bundles,
            vias_beside,
            planes,
            stitching: self.stitching,
        })
    }
}

pub(super) struct PlanCounts {
    removed_traces: usize,
    removed_vias: Option<usize>,
    placements: Option<usize>,
    pad_fanouts: Option<usize>,
    pad_apertures: Option<usize>,
}

impl From<&CopperPlan> for PlanCounts {
    fn from(plan: &CopperPlan) -> Self {
        Self {
            removed_traces: plan.remove_traces.len(),
            removed_vias: (!plan.remove_vias.is_empty()).then_some(plan.remove_vias.len()),
            placements: (!plan.placements.is_empty()).then_some(plan.placements.len()),
            pad_fanouts: (!plan.pad_fanouts.is_empty()).then_some(plan.pad_fanouts.len()),
            pad_apertures: (!plan.pad_apertures.is_empty()).then_some(plan.pad_apertures.len()),
        }
    }
}

/// Continue builtin routing while preserving all the staged copper as obstacles
/// or existing same-net connections.
pub(super) fn finish_copper(
    sandbox: &mut ProjectEditor,
    board: BoardId,
    base_candidate: Option<Uuid>,
    counts: PlanCounts,
    added: StagedCopper,
    route: Option<Autoroute>,
    cancelled: impl Fn() -> bool,
) -> std::result::Result<RoutingCandidateDetails, RoutingError> {
    let route = if let Some(mut request) = route {
        let existing = |editor: &ProjectEditor| {
            let project = editor.project();
            region::copper(project, resolve_board(project, Some(board))?)
        };
        let protected = existing(sandbox)?;
        request.board = Some(board);
        sandbox
            .update_derived_data(|project| project.rebuild_planes(board, None))?
            .map_err(Error::from_export)?;
        let routing = sandbox.execute_atomic(request.text(), |tx| {
            request.clone().execute_with_cancel(tx, cancelled)
        })?;
        region::ensure_preserved_copper(&protected, &existing(sandbox)?, &BTreeSet::new())?;
        Some(Box::new(RoutingEditTrial { request, routing }))
    } else {
        None
    };
    let mut stitched = Vec::with_capacity(added.stitching.len());
    for plan in added.stitching {
        sandbox
            .update_derived_data(|project| project.rebuild_planes(board, None))?
            .map_err(Error::from_export)?;
        stitched.push(plan.run(sandbox, board)?);
    }
    Ok(RoutingCandidateDetails::Copper {
        copper: CopperAddition {
            base_candidate,
            removed_traces: counts.removed_traces,
            removed_vias: counts.removed_vias,
            placements: counts.placements,
            pad_fanouts: counts.pad_fanouts,
            pad_apertures: counts.pad_apertures,
            planes: added.planes,
            vias: added.vias.len()
                + added.vias_beside.iter().map(|b| b.vias).sum::<usize>()
                + stitched.iter().map(|s| s.vias).sum::<usize>(),
            bundles: added.bundles,
            vias_beside: added.vias_beside,
            stitching: stitched,
            trace_segments: added.trace_segments,
        },
        route,
    })
}
