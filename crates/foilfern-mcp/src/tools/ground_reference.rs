//! Read-only ground coverage and before/after checks of frozen routing patches.

use foilfern_core::project::board::{ReferenceCoverage, ReferenceGap, ReferenceSelection};
use foilfern_core::project::{BoardId, Mutation, Project};
use foilfern_core::types::Uuid;
use foilfern_editor::ProjectEditor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{board_edit, write};
use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve;
use crate::session::Session;
use crate::views;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReferenceArgs {
    /// Signal net names or UUIDs. Only traces adjacent to the reference layer are measured.
    pub signal_nets: Vec<String>,
    /// Net name or UUID of the reference pour, e.g. GND.
    pub reference_net: String,
    /// Copper layer of the reference pour, e.g. bottom or inner1.
    pub reference_layer: String,
    /// Require the entire trace width over the pour. Gaps are still measured
    /// along the trace axis. Defaults to checking only the centerline.
    #[serde(default)]
    pub full_width: bool,
    /// Fragment interval offset within each net's gap list.
    #[serde(default)]
    pub gap_offset: usize,
    /// Max intervals per gap list (1..200, default 64). Totals cover the entire list.
    pub gap_limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReferenceCoverageArgs {
    pub reference: ReferenceArgs,
    /// Board name, index or UUID (default: first board).
    pub board: Option<String>,
    pub expected_revision: Option<u64>,
}

pub struct ReferenceJob {
    snapshot: ProjectEditor,
    project: Uuid,
    revision: u64,
    board: BoardId,
    selection: ReferenceSelection,
    full_width: bool,
    offset: usize,
    limit: usize,
}

#[derive(Serialize)]
struct GapList {
    items: Vec<Value>,
    count: usize,
    length_mm: f64,
    next_offset: Option<usize>,
}

impl ReferenceJob {
    pub(super) fn new(
        snapshot: ProjectEditor,
        board: BoardId,
        args: ReferenceArgs,
        revision: u64,
    ) -> ToolResult<Self> {
        let source = snapshot.project();
        let (reference_net, _) = resolve::net(source, &args.reference_net)?;
        let reference_layer = board_edit::copper_layer(&args.reference_layer)?;
        if !source
            .board(board)
            .is_some_and(|board| board.copper_layers().contains(&reference_layer))
        {
            return Err(ToolError::invalid(
                "Reference layer is disabled on this board.",
            ));
        }
        let signal_nets = args
            .signal_nets
            .iter()
            .map(|key| resolve::net(source, key).map(|(net, _)| net))
            .collect::<ToolResult<_>>()?;
        if args.signal_nets.is_empty() {
            return Err(ToolError::invalid("Select at least one signal net."));
        }
        let limit = args.gap_limit.unwrap_or(64);
        if !(1..=200).contains(&limit) {
            return Err(ToolError::invalid("gap_limit must be between 1 and 200."));
        }
        Ok(Self {
            project: source.uuid(),
            snapshot,
            revision,
            board,
            selection: ReferenceSelection {
                signal_nets,
                reference_net,
                reference_layer,
            },
            full_width: args.full_width,
            offset: args.gap_offset,
            limit,
        })
    }

    fn measure(&self) -> ToolResult<ReferenceCoverage> {
        let project = self.snapshot.project();
        Ok(if self.full_width {
            project.full_width_reference_coverage(self.board, &self.selection)?
        } else {
            project.reference_coverage(self.board, &self.selection)?
        })
    }

    fn selection_json(&self) -> Value {
        let mut selection = json!({
            "project": self.project, "base_revision": self.revision, "board": self.board,
            "reference_net": resolve::net_name(self.snapshot.project(), self.selection.reference_net),
            "reference_layer": self.selection.reference_layer.id(),
        });
        if self.full_width {
            selection["full_width"] = json!(true);
        }
        selection
    }

    fn gap_list(&self, gaps: &[ReferenceGap]) -> GapList {
        let items: Vec<_> = gaps
            .iter()
            .skip(self.offset)
            .take(self.limit)
            .map(|gap| {
                json!({
                    "trace": gap.trace, "layer": gap.layer.id(),
                    "from": views::point(gap.from), "to": views::point(gap.to),
                    "length_mm": gap.length_mm(),
                })
            })
            .collect();
        let next = self.offset.saturating_add(items.len());
        GapList {
            items,
            count: gaps.len(),
            length_mm: gaps.iter().fold(0.0, |total, gap| total + gap.length_mm()),
            next_offset: (next < gaps.len()).then_some(next),
        }
    }

    fn coverage_json(&self, coverage: &ReferenceCoverage) -> Value {
        let nets: Vec<_> = coverage
            .nets
            .iter()
            .map(|(id, net)| {
                let unchecked: Vec<_> = net
                    .unchecked_layers
                    .iter()
                    .map(|(layer, count)| json!({"layer": layer.id(), "trace_count": count}))
                    .collect();
                let gaps = self.gap_list(&net.gaps);
                let uncovered = gaps.length_mm;
                json!({
                    "net": resolve::net_name(self.snapshot.project(), *id), "net_uuid": id,
                    "checked_traces": net.checked_traces, "checked_mm": net.checked_mm,
                    "unchecked_layers": unchecked,
                    "covered_fraction": (net.checked_mm > 0.0)
                        .then(|| (1.0 - uncovered / net.checked_mm).clamp(0.0, 1.0)),
                    "gaps": gaps,
                })
            })
            .collect();
        json!({"connected_reference_fragments": coverage.connected_fragments, "nets": nets})
    }

    pub(super) fn compare(
        mut self,
        patch: Vec<Mutation>,
        after_paths: impl FnOnce(&Project) -> ToolResult<()>,
    ) -> ToolResult<Value> {
        let before = self.measure()?;
        self.snapshot
            .apply_mutations("Preview reference coverage", patch)?;
        after_paths(self.snapshot.project())?;
        let after = self.measure()?;
        let changes: Vec<_> = before
            .nets
            .iter()
            .map(|(id, prior)| {
                let next = &after.nets[id];
                let diff = |a: &[ReferenceGap], b: &[ReferenceGap]| {
                    let gaps: Vec<_> = a.iter().flat_map(|gap| gap.difference(b)).collect();
                    self.gap_list(&gaps)
                };
                json!({
                    "net": resolve::net_name(self.snapshot.project(), *id), "net_uuid": id,
                    "resolved_gaps": diff(&prior.gaps, &next.gaps),
                    "new_gaps": diff(&next.gaps, &prior.gaps),
                })
            })
            .collect();
        let mut result = self.selection_json();
        result["before"] = self.coverage_json(&before);
        result["after"] = self.coverage_json(&after);
        result["changes"] = json!(changes);
        Ok(result)
    }
}

pub fn prepare(session: &Session, args: ReferenceCoverageArgs) -> ToolResult<ReferenceJob> {
    let source = session.project()?.project();
    write::check_revision(source, args.expected_revision)?;
    let board = board_edit::board_id(source, args.board.as_deref())?;
    ReferenceJob::new(
        ProjectEditor::new(source.snapshot()?),
        board,
        args.reference,
        source.revision(),
    )
}

pub fn run(job: ReferenceJob) -> ToolResult<ToolOutput> {
    let mut result = job.selection_json();
    result["coverage"] = job.coverage_json(&job.measure()?);
    ToolOutput::new(
        if job.full_width {
            "Measured full trace width coverage over the selected reference pour."
        } else {
            "Measured signal centerline coverage over the selected reference pour."
        },
        result,
    )
}

pub fn finish(session: &Session, report: ToolOutput) -> ToolResult<ToolOutput> {
    let project = session.project()?.project();
    if report.result["project"] != json!(project.uuid()) {
        return Err(ToolError::new(
            ErrorKind::StaleRevision,
            "The open project changed during reference analysis.",
        ));
    }
    write::check_revision(project, report.result["base_revision"].as_u64())?;
    Ok(report)
}
