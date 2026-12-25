//! MCP arguments for a checked batch of explicit copper.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::board::Board;
use foilfern_core::project::{BoardId, PadApertures, Project};
use foilfern_core::types::MaskConfig;
use foilfern_editor::commands::{AddVia, Autoroute, NetRef};
use foilfern_editor::routing_service::{
    BundleLine, CopperEndpoint, CopperPlan, LonePads, PlannedBundle, PlannedPadFanout,
    PlannedPlacement, PlannedPlane, PlannedStitching, PlannedTrace, PlannedViasBeside, RoutingJob,
};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{RoutingEditRouteArgs, board_edit, candidate_id, routing_error, write};
use crate::error::{ToolError, ToolResult};
use crate::resolve;
use crate::session::Session;
use crate::tools::output::SchematicRegion;
use crate::tools::trace_path::{PadAddress, footprint_pad_id};
use crate::units::{PointMm, angle, length};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingCopperArgs {
    /// Extra checked passes on selected plane nets. Requires route (0–3, default 0).
    #[serde(default)]
    pub refill_passes: usize,
    /// Board name, index or UUID; defaults to the primary board.
    pub board: Option<String>,
    /// Refine an existing candidate on the same unchanged board, even if it
    /// failed validation. Review and apply the combined patch separately.
    pub base_candidate: Option<String>,
    /// Through vias. Labels may be used by traces in the same request.
    #[serde(default)]
    pub vias: Vec<PlannedViaArg>,
    /// Native pours, filled with the other edits before candidate validation.
    #[serde(default)]
    pub planes: Vec<PlannedPlaneArg>,
    /// Edit native stop-mask or paste offsets of embedded SMT pads. List every
    /// placement sharing the footprint pad with identical settings.
    #[serde(default)]
    pub pad_apertures: Vec<PadApertureArg>,
    /// Escape SMT pads through vias. Each pad uses two edits plus one for an
    /// optional exit. Check fabrication and assembly support for vias in pads.
    #[serde(default)]
    pub pad_fanouts: Vec<PadFanoutArg>,
    /// Vias near SMT pads, each at the nearest free place, with a straight
    /// trace. {"net":"GND",...} takes all pads of a net without a trace or
    /// via. Use it before the other traces take the room.
    #[serde(default)]
    pub vias_beside: Vec<ViasBesideArg>,
    /// Explicit same-layer paths, with optional corners in board mm.
    #[serde(default)]
    pub traces: Vec<PlannedTraceArg>,
    /// Lines side by side along one exact way with given widths and gaps, e.g.
    /// gate drives. Corners and the fans to the pins are worked out.
    #[serde(default)]
    pub bundles: Vec<BundleArg>,
    /// UUIDs of existing traces to replace in the same checked candidate.
    #[serde(default)]
    pub remove_traces: Vec<String>,
    /// UUIDs of existing vias to replace. List all their traces in remove_traces.
    #[serde(default)]
    pub remove_vias: Vec<String>,
    /// Moves and rotations of explicitly selected, unlocked board devices.
    #[serde(default)]
    pub placements: Vec<PlannedPlacementArg>,
    /// Vias that join the pours of a net on all its layers, placed evenly in
    /// the free copper after all other edits, e.g. [{"net":"GND"}].
    #[serde(default)]
    pub stitching: Vec<StitchingArg>,
    /// Continue builtin routing on the staged copper for these explicit target nets.
    pub route: Option<RoutingEditRouteArgs>,
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StitchingArg {
    /// Net with pours on two or more copper layers.
    pub net: String,
    /// No free place of the pours stays farther than this from a via or
    /// plated pad of the net, in mm (default 5).
    pub reach_mm: Option<f64>,
    /// Drill and copper diameter in mm (default: the board's automatic via).
    pub drill: Option<f64>,
    pub size: Option<f64>,
    /// Limit to a rectangle in board mm.
    pub region: Option<SchematicRegion>,
    /// Allow vias inside courtyards (default false). Mask openings, print
    /// and other holes are always avoided.
    #[serde(default)]
    pub under_parts: bool,
    /// Pieces of a pour without a connection, which the fill drops, get a via
    /// from this area in mm² on, if another layer has the net there (default
    /// 2, 0 for none).
    pub min_island_mm2: Option<f64>,
    /// Most vias to add (default 100, at most 400).
    pub max_vias: Option<usize>,
}

impl StitchingArg {
    fn plan(self, project: &Project) -> ToolResult<PlannedStitching> {
        let limit = self.max_vias.unwrap_or(100);
        if !(1..=400).contains(&limit) {
            return Err(ToolError::invalid("max_vias must be 1-400."));
        }
        let dimension =
            |value: Option<f64>, name| value.map(|v| board_edit::positive(v, name)).transpose();
        let reach = self.reach_mm.unwrap_or(5.0);
        if !(0.5..=100.0).contains(&reach) {
            return Err(ToolError::invalid("reach_mm must be 0.5-100."));
        }
        let least = self.min_island_mm2.unwrap_or(2.0);
        if !(0.0..=1e6).contains(&least) {
            return Err(ToolError::invalid("min_island_mm2 must be 0 or more."));
        }
        Ok(PlannedStitching {
            net: resolve::net(project, &self.net)?.0,
            reach: board_edit::positive(reach, "reach_mm")?,
            drill: dimension(self.drill, "drill")?,
            size: dimension(self.size, "size")?,
            area: self.region.map(SchematicRegion::points).transpose()?,
            under_parts: self.under_parts,
            islands: (least > 0.0).then_some(least),
            limit,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApertureMode {
    Auto,
    Off,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ApertureArg {
    Offset(f64),
    Mode(ApertureMode),
}

impl ApertureArg {
    fn config(self) -> ToolResult<MaskConfig> {
        Ok(match self {
            Self::Offset(mm) => MaskConfig::Manual(length(mm)?),
            Self::Mode(ApertureMode::Auto) => MaskConfig::Automatic,
            Self::Mode(ApertureMode::Off) => MaskConfig::Off,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PadApertureArg {
    /// Physical SMT pads by name or UUID, e.g. ["U1.B2", "U1.B3"].
    pub pads: Vec<PadAddress>,
    /// Signed offset per side in mm (positive grows the window), auto or off.
    pub stop_mask: Option<ApertureArg>,
    /// Signed offset per side in mm (positive shrinks the stencil), auto or off.
    pub solder_paste: Option<ApertureArg>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannedPlaneArg {
    #[serde(flatten)]
    pub plane: board_edit::PlaneSpec,
    /// Pad centers that must all land in one surviving fragment of this pour.
    /// Use solid connections for power pads. A split or missed pad blocks apply.
    #[serde(default)]
    pub require_pads: Vec<PadAddress>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PadFanoutArg {
    /// Unique connected SMT pads, e.g. ["U1.B2", "U1.B3"]. Each keeps its own net.
    pub pads: Vec<PadAddress>,
    /// Via center relative to each pad in board mm. Omit for a centered via in pad.
    pub via_offset: Option<PointMm>,
    /// Optional exit trace. Omit to let the builtin continuation pick a path.
    pub exit: Option<PadFanoutExitArg>,
    /// Through drill diameter in mm.
    pub drill: f64,
    /// Via copper diameter in mm.
    pub size: f64,
    /// Width in mm of both the pad link and any escape trace.
    pub width: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PadFanoutExitArg {
    /// Enabled copper layer different from the pad layer.
    pub layer: String,
    /// Nonzero board-axis offset from via center to escape endpoint in mm.
    pub offset: PointMm,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViasBesideArg {
    /// Net whose SMT pads without a trace or via each get one.
    pub net: Option<String>,
    /// Pads to leave out, with net, e.g. ["U5.41"].
    #[serde(default)]
    pub except: Vec<PadAddress>,
    /// Certain pads, instead of net, e.g. ["C4.2", "U1.B3"].
    #[serde(default)]
    pub pads: Vec<PadAddress>,
    /// Longest distance from the edge of a pad to its via in mm (default 1.5,
    /// at most 3).
    pub reach_mm: Option<f64>,
    /// Through drill diameter in mm.
    pub drill: f64,
    /// Via copper diameter in mm.
    pub size: f64,
    /// Width of the trace in mm.
    pub width: f64,
}

impl ViasBesideArg {
    fn plan(self, project: &Project, board: &Board) -> ToolResult<PlannedViasBeside> {
        let ids = |pads: Vec<PadAddress>| {
            let ids = pads.iter().map(|pad| footprint_pad_id(project, board, pad));
            ids.collect::<ToolResult<Vec<_>>>()
        };
        let pads = match (&self.net, self.pads.is_empty()) {
            (Some(net), true) => {
                let net = resolve::net(project, net)?.0;
                LonePads::OfNet(net, ids(self.except)?.into_iter().collect())
            }
            (None, false) if self.except.is_empty() => {
                let pads = ids(self.pads)?;
                if pads.iter().collect::<BTreeSet<_>>().len() < pads.len() {
                    return Err(ToolError::invalid("Supply each pad only once."));
                }
                LonePads::These(pads)
            }
            _ => {
                return Err(ToolError::invalid(
                    "Supply net, optionally with except, or pads for each vias_beside entry.",
                ));
            }
        };
        let reach = self.reach_mm.unwrap_or(1.5);
        if !(0.1..=3.0).contains(&reach) {
            return Err(ToolError::invalid("reach_mm must be 0.1-3."));
        }
        Ok(PlannedViasBeside {
            pads,
            reach: board_edit::positive(reach, "reach_mm")?,
            drill: board_edit::positive(self.drill, "drill")?,
            size: board_edit::positive(self.size, "size")?,
            width: board_edit::positive(self.width, "width")?,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannedPlacementArg {
    /// Component designator or UUID.
    pub component: String,
    /// Absolute board position in mm.
    pub position: Option<PointMm>,
    /// Absolute board rotation in degrees.
    pub rotation: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannedViaArg {
    pub label: String,
    pub net: String,
    /// Absolute board coordinates, or footprint-local coordinates for a via rule attached to a moving device.
    pub position: PointMm,
    pub drill: Option<f64>,
    pub size: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannedViaRef {
    pub via: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PlannedEndpointArg {
    /// A via label declared in this request, e.g. {"via":"launch"}.
    NewVia(PlannedViaRef),
    /// Pad name, existing anchor UUID or coordinate in mm.
    Existing(board_edit::EndpointArg),
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannedTraceArg {
    pub from: PlannedEndpointArg,
    pub to: PlannedEndpointArg,
    #[serde(default)]
    pub points: Vec<PointMm>,
    pub layer: Option<String>,
    pub width: Option<f64>,
    /// One positive width in mm per segment from start to end (points + 1).
    /// Omit width and consecutive duplicate points when using segment_widths.
    pub segment_widths: Option<Vec<f64>>,
    /// Net name or UUID; required when both ends are coordinates.
    pub net: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleLineArg {
    /// Pad name, via label or place at the start. Omit it to end the line
    /// there with the bundle.
    pub from: Option<PlannedEndpointArg>,
    /// The same for the end of the way.
    pub to: Option<PlannedEndpointArg>,
    /// Width in mm.
    pub width: f64,
    /// Distance to the line before this one in mm, copper to copper, instead
    /// of the one of the bundle.
    pub gap: Option<f64>,
    /// Net name or UUID; required without a pad or via at an end.
    pub net: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleArg {
    /// Corners of the middle of the bundle in board mm. The first and the last
    /// part should lead straight away from the pins and leave as much length
    /// as the fan is wide.
    pub path: Vec<PointMm>,
    pub layer: String,
    /// Distance between neighbors in mm, copper to copper.
    pub gap: f64,
    /// Lines from left to right, seen along the way.
    pub lines: Vec<BundleLineArg>,
    /// Largest width in mm from the pins at the start to where the lines join
    /// the bundle, for pins closer together than the lines.
    pub from_width: Option<f64>,
    /// The same for the pins at the end.
    pub to_width: Option<f64>,
}

pub fn prepare_copper_job(session: &Session, args: RoutingCopperArgs) -> ToolResult<RoutingJob> {
    let open = session.project()?;
    let project = open.project();
    write::check_revision(project, args.expected_revision)?;
    let board = board_edit::board_id(project, args.board.as_deref())?;
    let base_candidate = args
        .base_candidate
        .as_deref()
        .map(candidate_id)
        .transpose()?;
    let passes = args.refill_passes;
    let (plan, route) = args.into_plan(project, board)?;
    if plan.vias.is_empty()
        && plan.planes.is_empty()
        && plan.pad_apertures.is_empty()
        && plan.pad_fanouts.is_empty()
        && plan.vias_beside.is_empty()
        && plan.bundles.is_empty()
        && plan.traces.is_empty()
        && plan.remove_vias.is_empty()
        && plan.remove_traces.is_empty()
        && plan.placements.is_empty()
        && plan.stitching.is_empty()
        && (base_candidate.is_none() || route.is_none())
    {
        return Err(ToolError::invalid(
            "Supply a copper edit or a base_candidate with an explicit route.",
        ));
    }
    open.routing
        .prepare_copper_and_route(&open.editor, plan, base_candidate, route)
        .and_then(|job| job.with_refill_passes(passes))
        .map_err(routing_error)
}

impl RoutingCopperArgs {
    pub(super) fn into_plan(
        self,
        project: &Project,
        board: BoardId,
    ) -> ToolResult<(CopperPlan, Option<Autoroute>)> {
        let args = self;
        let total = args.vias.len()
            + args
                .pad_apertures
                .iter()
                .map(|g| g.pads.len())
                .sum::<usize>()
            + args
                .planes
                .iter()
                .map(|p| 1 + p.plane.outline.as_ref().map_or(0, Vec::len) + p.require_pads.len())
                .sum::<usize>()
            + args
                .pad_fanouts
                .iter()
                .map(|g| g.pads.len() * (2 + usize::from(g.exit.is_some())))
                .sum::<usize>()
            + args.vias_beside.iter().map(|v| v.pads.len()).sum::<usize>()
            + args
                .bundles
                .iter()
                .map(|b| b.lines.len() * (b.path.len() + 2))
                .sum::<usize>()
            + args.traces.len()
            + args.remove_traces.len()
            + args.remove_vias.len()
            + args.placements.len()
            + args
                .traces
                .iter()
                .map(|trace| trace.points.len())
                .sum::<usize>();
        // The power copper of one board needs several hundred.
        const MAX_ITEMS: usize = 4096;
        if total > MAX_ITEMS {
            return Err(ToolError::invalid(format!(
                "Supply at most {MAX_ITEMS} placements, vias, traces, removals, intermediate points, planes, outline vertices, required pads and aperture pad selections combined, not {total}. Each fanout pad counts as two plus one for an optional exit.",
            )));
        }
        let native_board = project
            .board(board)
            .ok_or_else(|| ToolError::not_found("Candidate board is missing."))?;
        let mut pad_apertures = BTreeMap::new();
        for group in args.pad_apertures {
            if group.pads.is_empty() || (group.stop_mask.is_none() && group.solder_paste.is_none())
            {
                return Err(ToolError::invalid(
                    "Supply pads and at least one of stop_mask or solder_paste for each aperture group.",
                ));
            }
            let settings = PadApertures {
                stop_mask: group.stop_mask.map(ApertureArg::config).transpose()?,
                solder_paste: group.solder_paste.map(ApertureArg::config).transpose()?,
            };
            for name in group.pads {
                let id = footprint_pad_id(project, native_board, &name)?;
                if pad_apertures.insert(id, settings).is_some() {
                    return Err(ToolError::invalid(
                        "Supply each pad in only one aperture group.",
                    ));
                }
            }
        }
        let mut planes = Vec::with_capacity(args.planes.len());
        for entry in args.planes {
            let (add, net, layer) = board_edit::plane_command(project, board, &entry.plane)?;
            let mut seen = BTreeSet::new();
            let mut require_pads = Vec::with_capacity(entry.require_pads.len());
            for address in entry.require_pads {
                let id = footprint_pad_id(project, native_board, &address)?;
                if !seen.insert(id) {
                    return Err(ToolError::invalid(
                        "Supply each required pad only once per plane.",
                    ));
                }
                let pad = native_board
                    .device(id.0)
                    .ok_or_else(|| ToolError::not_found("Plane pad device is missing."))?
                    .pad(&id.1, project.library(), project.circuit())?
                    .ok_or_else(|| ToolError::not_found("Plane pad is missing."))?;
                if pad.net() != Some(net) || !pad.is_on_layer(layer) {
                    return Err(ToolError::invalid(format!(
                        "Required pad {} must be on net {} and layer {}.",
                        pad.name_or_uuid(),
                        entry.plane.net,
                        layer.id()
                    )));
                }
                require_pads.push(id);
            }
            planes.push(PlannedPlane { add, require_pads });
        }
        let mut pad_fanouts = Vec::new();
        let mut seen = BTreeSet::new();
        for group in args.pad_fanouts {
            if group.pads.is_empty() {
                return Err(ToolError::invalid(
                    "Supply at least one pad per fanout group.",
                ));
            }
            let via_offset = group
                .via_offset
                .map(PointMm::to_point)
                .transpose()?
                .unwrap_or_default();
            let exit = group
                .exit
                .map(|e| -> ToolResult<_> {
                    Ok((board_edit::copper_layer(&e.layer)?, e.offset.to_point()?))
                })
                .transpose()?;
            let drill = board_edit::positive(group.drill, "drill")?;
            let size = board_edit::positive(group.size, "size")?;
            let width = board_edit::positive(group.width, "width")?;
            for address in group.pads {
                let pad = footprint_pad_id(project, native_board, &address)?;
                if !seen.insert(pad) {
                    return Err(ToolError::invalid(
                        "Supply only one fanout per footprint pad.",
                    ));
                }
                pad_fanouts.push(PlannedPadFanout {
                    pad,
                    via_offset,
                    exit,
                    drill,
                    size,
                    width,
                });
            }
        }
        let route = args
            .route
            .map(|args| args.command(project, board))
            .transpose()?;
        let remove_traces = args
            .remove_traces
            .iter()
            .map(|id| resolve::required_uuid(id, "trace"))
            .collect::<ToolResult<_>>()?;
        let remove_vias = args
            .remove_vias
            .iter()
            .map(|id| resolve::required_uuid(id, "via"))
            .collect::<ToolResult<_>>()?;
        let placements = args
            .placements
            .into_iter()
            .map(|arg| {
                Ok(PlannedPlacement {
                    component: resolve::component(project, &arg.component)?.0,
                    position: arg.position.map(PointMm::to_point).transpose()?,
                    rotation: arg.rotation.map(angle).transpose()?,
                })
            })
            .collect::<ToolResult<_>>()?;
        let net = |name: &str| resolve::net(project, name).map(|(id, _)| NetRef::Id(id));
        let mut labels = BTreeMap::new();
        let mut vias = Vec::with_capacity(args.vias.len());
        for via in args.vias {
            if via.label.trim().is_empty() || labels.insert(via.label.clone(), vias.len()).is_some()
            {
                return Err(ToolError::invalid(format!(
                    "Invalid or duplicate via label: {:?}",
                    via.label
                )));
            }
            vias.push(AddVia {
                board: Some(board),
                position: via.position.to_point()?,
                net: Some(net(&via.net)?),
                start_layer: None,
                end_layer: None,
                drill_diameter: via
                    .drill
                    .map(|d| board_edit::positive(d, "drill"))
                    .transpose()?,
                size: via
                    .size
                    .map(|s| board_edit::positive(s, "size"))
                    .transpose()?,
                exposure: None,
            });
        }
        let endpoint = |arg| match arg {
            PlannedEndpointArg::NewVia(arg) => labels
                .get(&arg.via)
                .copied()
                .map(CopperEndpoint::NewVia)
                .ok_or_else(|| ToolError::invalid(format!("Unknown via label: {}", arg.via))),
            PlannedEndpointArg::Existing(arg) => {
                board_edit::endpoint(project, board, &arg).map(CopperEndpoint::Existing)
            }
        };
        let mut bundles = Vec::with_capacity(args.bundles.len());
        for bundle in args.bundles {
            if bundle.path.len() < 2 || bundle.lines.is_empty() {
                return Err(ToolError::invalid(
                    "A bundle needs a path of two or more points and at least one line.",
                ));
            }
            let points = bundle.path.into_iter().map(PointMm::to_point);
            let lines = bundle.lines.into_iter().map(|line| {
                let end = |limit: Option<f64>, name| {
                    let width = limit.map_or(line.width, |limit| limit.min(line.width));
                    board_edit::positive(width, name)
                };
                Ok(BundleLine {
                    ends: [
                        end(bundle.from_width, "from_width")?,
                        end(bundle.to_width, "to_width")?,
                    ],
                    width: board_edit::positive(line.width, "width")?,
                    from: line.from.map(endpoint).transpose()?,
                    to: line.to.map(endpoint).transpose()?,
                    net: line.net.as_deref().map(net).transpose()?,
                    gap: line
                        .gap
                        .map(|gap| board_edit::unsigned(gap, "gap"))
                        .transpose()?,
                })
            });
            bundles.push(PlannedBundle {
                layer: board_edit::copper_layer(&bundle.layer)?,
                path: points.collect::<ToolResult<_>>()?,
                gap: board_edit::unsigned(bundle.gap, "gap")?,
                lines: lines.collect::<ToolResult<_>>()?,
            });
        }
        let traces = args
            .traces
            .into_iter()
            .map(|t| {
                let segment_widths = match t.segment_widths {
                    Some(widths) if t.width.is_some() || widths.len() != t.points.len() + 1 => {
                        return Err(ToolError::invalid(
                            "Supply either width or segment_widths with one entry per segment (points + 1).",
                        ));
                    }
                    Some(widths) => widths.into_iter()
                        .map(|w| board_edit::positive(w, "segment_widths"))
                        .collect::<ToolResult<Vec<_>>>()?,
                    None => Vec::new(),
                };
                Ok(PlannedTrace {
                    segment_widths,
                    start: endpoint(t.from)?,
                    end: endpoint(t.to)?,
                    points: t
                        .points
                        .into_iter()
                        .map(PointMm::to_point)
                        .collect::<ToolResult<_>>()?,
                    layer: t
                        .layer
                        .as_deref()
                        .map(board_edit::copper_layer)
                        .transpose()?,
                    width: t
                        .width
                        .map(|w| board_edit::positive(w, "width"))
                        .transpose()?,
                    net: t.net.as_deref().map(net).transpose()?,
                })
            })
            .collect::<ToolResult<_>>()?;
        Ok((
            CopperPlan {
                board,
                remove_traces,
                remove_vias,
                placements,
                planes,
                pad_apertures,
                pad_fanouts,
                bundles,
                vias_beside: args
                    .vias_beside
                    .into_iter()
                    .map(|v| v.plan(project, native_board))
                    .collect::<ToolResult<_>>()?,
                vias,
                traces,
                stitching: args
                    .stitching
                    .into_iter()
                    .map(|s| s.plan(project))
                    .collect::<ToolResult<_>>()?,
            },
            route,
        ))
    }
}
