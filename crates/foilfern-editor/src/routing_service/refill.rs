//! Bounded, additive repair of plane-fed nets on the detached routing board.
//! The grid sees the pre-route pours. Only a fresh fill can reveal contacts
//! lost to new traces and vias. No upstream counterpart.

use std::collections::BTreeSet;

use foilfern_core::project::{BoardId, NetSignalId};
use foilfern_i18n::tr;
use serde::Serialize;

use super::{
    RoutingCandidateDetails, RoutingError, RoutingJob, RoutingSource, RoutingWork,
    rebuild_connectivity, region,
};
use crate::Error;
use crate::commands::{Autoroute, NetRef, RoutingEffort, resolve_board, resolve_net};
use crate::routing_validation::{
    RoutingCheckSummary, RoutingSnapshot, RoutingValidation, capture_routing_state,
};

const MAX_PASSES: usize = 3;

/// Rejected trials are visible for review but leave no mutations in the patch.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct RefillReport {
    pub max_passes: usize,
    /// Early access to inner pours before surface signal routing.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub initial_plane_taps: usize,
    pub trials: Vec<RefillTrial>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct RefillTrial {
    pub nets: BTreeSet<NetSignalId>,
    pub before: RoutingCheckSummary,
    pub after: RoutingCheckSummary,
    pub traces: usize,
    pub vias: usize,
    /// Included in vias. The original request never grants new rip-up permissions.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub plane_taps: usize,
    pub effort: RoutingEffort,
    pub retained: bool,
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

impl RoutingJob {
    /// Permit additional searches only within the original request's scope.
    pub fn with_refill_passes(mut self, passes: usize) -> Result<Self, RoutingError> {
        if passes != 0
            && !matches!(
                &self.work,
                RoutingWork::Builtin(_)
                    | RoutingWork::Edit { route: Some(_), .. }
                    | RoutingWork::Copper { route: Some(_), .. }
            )
        {
            return Err(Error::InvalidArgument(tr!(
                "Autorouter",
                "Refill passes require a builtin route."
            ))
            .into());
        }
        self.source.set_refill_passes(passes)?;
        Ok(self)
    }
}

impl RoutingSource {
    pub(super) fn set_refill_passes(&mut self, passes: usize) -> Result<(), RoutingError> {
        if passes > MAX_PASSES {
            return Err(Error::InvalidArgument(tr!(
                "Autorouter",
                "Choose at most {0} refill passes.",
                MAX_PASSES
            ))
            .into());
        }
        self.refill = (passes > 0).then(|| RefillReport {
            max_passes: passes,
            initial_plane_taps: 0,
            trials: Vec::new(),
        });
        Ok(())
    }

    pub(super) fn anchor_inner_planes(
        &mut self,
        board: BoardId,
        request: &Autoroute,
        targets: BTreeSet<NetSignalId>,
    ) -> Result<(), RoutingError> {
        let Some(report) = &mut self.refill else {
            return Ok(());
        };
        if targets.is_empty() || request.nets.is_some() {
            return Ok(());
        }
        let editor = &mut self.sandbox;
        let existing = |p: &foilfern_core::project::Project| -> Result<_, RoutingError> {
            Ok(region::copper(p, resolve_board(p, Some(board))?)?)
        };
        let protected = existing(editor.project())?;
        let (_, taps) = crate::commands::reconnect_planes(editor, board, &targets, request, true)?;
        if taps > 0 {
            region::ensure_preserved_copper(
                &protected,
                &existing(editor.project())?,
                &BTreeSet::new(),
            )?;
            rebuild_connectivity(editor, board)?;
            report.initial_plane_taps = taps;
        }
        Ok(())
    }

    /// Two-layer counterpart of [`Self::anchor_inner_planes`]: vias from
    /// boxed-in SMD lands of `targets` into the opposite surface pour.
    pub(super) fn anchor_surface_lands(
        &mut self,
        board: BoardId,
        request: &Autoroute,
        targets: BTreeSet<NetSignalId>,
    ) -> Result<(), RoutingError> {
        let Some(report) = &mut self.refill else {
            return Ok(());
        };
        if targets.is_empty() || request.nets.is_some() {
            return Ok(());
        }
        let editor = &mut self.sandbox;
        let existing = |p: &foilfern_core::project::Project| -> Result<_, RoutingError> {
            Ok(region::copper(p, resolve_board(p, Some(board))?)?)
        };
        let protected = existing(editor.project())?;
        let (_, taps) = crate::commands::fanout_boxed_lands(editor, board, &targets, request)?;
        if taps > 0 {
            region::ensure_preserved_copper(
                &protected,
                &existing(editor.project())?,
                &BTreeSet::new(),
            )?;
            rebuild_connectivity(editor, board)?;
            report.initial_plane_taps += taps;
        }
        Ok(())
    }

    pub(super) fn check_after(
        &mut self,
        board: BoardId,
        before: &RoutingSnapshot,
        details: &RoutingCandidateDetails,
        automatic: bool,
    ) -> Result<RoutingSnapshot, RoutingError> {
        let editor = &mut self.sandbox;
        let mut current = capture_routing_state(editor, board)?;
        let Some(report) = &mut self.refill else {
            return Ok(current);
        };
        let request = match details {
            RoutingCandidateDetails::Builtin { request, .. } => request.as_ref(),
            RoutingCandidateDetails::Edit {
                route: Some(trial), ..
            }
            | RoutingCandidateDetails::Copper {
                route: Some(trial), ..
            } => &trial.request,
            _ => return Ok(current),
        };
        let project = editor.project();
        let selected = request
            .nets
            .as_ref()
            .map(|nets| {
                nets.iter()
                    .map(|n| resolve_net(project, n))
                    .collect::<Result<BTreeSet<_>, _>>()
            })
            .transpose()?;
        // A whole-board automatic search can restore contacts it
        // severed itself. Explicit subsets and manually scoped repairs
        // retain their original authority, including on complete rails.
        let allowed: BTreeSet<_> = resolve_board(project, Some(board))?
            .planes()
            .values()
            .filter_map(|plane| plane.net())
            .filter(|net| {
                selected.as_ref().map_or_else(
                    || automatic || before.unrouted_for(*net) > 0,
                    |nets| nets.contains(net),
                )
            })
            .collect();
        for _ in 0..report.max_passes {
            if !current.checks.complete || current.checks.unrouted == 0 {
                break;
            }
            let nets: BTreeSet<_> = allowed
                .iter()
                .copied()
                .filter(|net| current.unrouted_for(*net) != 0)
                .collect();
            if nets.is_empty() {
                break;
            }
            let protected = region::copper(
                editor.project(),
                resolve_board(editor.project(), Some(board))?,
            )?;
            let prior_index = editor.undo_stack().index();
            // The plane is only a target for this trial. Its contacts
            // are never copied into the permanent routing graph. A fresh
            // fill and normal continuation still decide whether to retain it.
            let (leads, taps) = if automatic && selected.is_none() {
                crate::commands::reconnect_planes(editor, board, &nets, request, false)?
            } else {
                (0, 0)
            };
            if taps != 0 {
                rebuild_connectivity(editor, board)?;
            }
            let result = editor.execute(Autoroute {
                nets: Some(nets.iter().copied().map(NetRef::Id).collect()),
                ..request.clone()
            })?;
            let changed = editor.undo_stack().index() != prior_index;
            let after = if changed {
                let p = editor.project();
                region::ensure_preserved_copper(
                    &protected,
                    &region::copper(p, resolve_board(p, Some(board))?)?,
                    &BTreeSet::new(),
                )?;
                capture_routing_state(editor, board)?
            } else {
                current.clone()
            };
            let validation = RoutingValidation::compare_candidate(&current, &after);
            let retained = validation.acceptable
                && validation.new_warning_count == 0
                && after.unrouted_on(&nets) < current.unrouted_on(&nets);
            report.trials.push(RefillTrial {
                before: current.checks.clone(),
                after: after.checks.clone(),
                nets,
                traces: result.traces + leads,
                vias: result.vias + taps,
                plane_taps: taps,
                effort: result.effort,
                retained,
            });
            if !retained {
                if changed {
                    for _ in prior_index..editor.undo_stack().index() {
                        editor.undo()?;
                    }
                    rebuild_connectivity(editor, board)?;
                }
                break;
            }
            current = after;
        }
        Ok(current)
    }
}
