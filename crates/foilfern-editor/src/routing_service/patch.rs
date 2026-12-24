//! Trusted local routing patches. The caller verifies the exact source
//! file fingerprint before restoring. Recheck the replay on a fresh isolated
//! board before returning a new session-bound candidate ID.

use foilfern_core::project::{BoardId, BoardMutation, Mutation};
use foilfern_core::types::Uuid;
use serde::{Deserialize, Serialize};

use super::{
    Autoroute, AutorouteResult, MAX_CANDIDATE_MUTATIONS, RefillReport, RoutingCandidateDetails,
    RoutingError, RoutingService, capture_routing_state,
};
use crate::ProjectEditor;
use crate::board_requirements::RoutingGuard;

/// The exact operations selected by a builtin routing trial, including
/// retained refill changes. No stored validation verdict is trusted.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingPatch {
    project: Uuid,
    board: BoardId,
    request: Box<Autoroute>,
    routing: Box<AutorouteResult>,
    refill: Option<RefillReport>,
    mutations: Vec<Mutation>,
}

impl RoutingPatch {
    fn check_scope(&self) -> Result<(), RoutingError> {
        if self.request.board != Some(self.board)
            || self.mutations.len() > MAX_CANDIDATE_MUTATIONS
            || !self
                .mutations
                .iter()
                .all(|change| matches_board(change, self.board))
        {
            return Err(RoutingError::Refused(
                "Routing patch must contain only routing changes on the selected board.".into(),
            ));
        }
        Ok(())
    }
}

fn matches_board(mutation: &Mutation, board: BoardId) -> bool {
    let Mutation::Board(change) = mutation else {
        return false;
    };
    match change {
        BoardMutation::AddNetSegment { board: id, .. } => *id == board,
        BoardMutation::RemoveNetSegment(segment)
        | BoardMutation::AddNetSegmentElements { segment, .. }
        | BoardMutation::RemoveNetSegmentElements { segment, .. }
        | BoardMutation::UpdateNetSegmentElements { segment, .. } => segment.board == board,
        _ => false,
    }
}

impl RoutingService {
    /// Freeze a validated, still-current builtin candidate for the local CLI.
    pub fn export_patch(
        &self,
        editor: &ProjectEditor,
        id: Uuid,
    ) -> Result<RoutingPatch, RoutingError> {
        let candidate = self.candidate(id)?;
        self.check_source(editor.project(), candidate)?;
        let info = candidate.info();
        let RoutingCandidateDetails::Builtin {
            request, routing, ..
        } = &info.details
        else {
            return Err(RoutingError::Refused(
                "Only builtin routing trials can be saved.".into(),
            ));
        };
        if !info.validation.acceptable {
            return Err(RoutingError::Refused(format!(
                "Cannot save a routing patch that failed validation. {}",
                info.validation.refusal()
            )));
        }
        let patch = RoutingPatch {
            project: info.project,
            board: info.board,
            request: request.clone(),
            routing: routing.clone(),
            refill: info.refill.clone(),
            mutations: candidate.mutations.clone(),
        };
        patch.check_scope()?;
        Ok(patch)
    }

    /// Replay and validate a trusted patch without running pathfinding.
    /// The caller still uses ordinary candidate apply with revision checks.
    pub fn restore_patch(
        &mut self,
        editor: &ProjectEditor,
        patch: RoutingPatch,
    ) -> Result<Uuid, RoutingError> {
        patch.check_scope()?;
        if editor.project().uuid() != patch.project {
            return Err(RoutingError::WrongSession);
        }
        let mut source = self.capture_source(editor, 1)?;
        let board = patch.board;
        let before = source.capture_before(board)?;
        source
            .sandbox
            .execute_atomic("Check routing patch", |tx| -> crate::Result<()> {
                let guard = RoutingGuard::capture(tx.project(), board)?;
                tx.apply_all(patch.mutations)?;
                guard.enforce(tx.project())
            })?;
        let after = capture_routing_state(&mut source.sandbox, board)?;
        source.refill = patch.refill;
        let details = RoutingCandidateDetails::Builtin {
            backend: "builtin",
            request: patch.request,
            routing: patch.routing,
        };
        let candidate = source.freeze(board, details, before, after)?;
        if !candidate.info().validation.acceptable {
            return Err(RoutingError::Refused(
                "Routing patch failed fresh board validation.".into(),
            ));
        }
        Ok(self.retain(editor.project(), candidate)?.candidate)
    }
}
