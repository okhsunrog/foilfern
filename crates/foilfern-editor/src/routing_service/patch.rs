//! Trusted local routing patches. The caller verifies the exact source
//! file fingerprint before restoring. Recheck the replay on a fresh isolated
//! board before returning a new session-bound candidate ID.

use foilfern_core::project::{BoardId, BoardMutation, Mutation};
use foilfern_core::types::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{
    Autoroute, AutorouteResult, MAX_CANDIDATE_MUTATIONS, RefillReport, RoutingCandidateDetails,
    RoutingError, RoutingService, capture_routing_state,
};
use crate::ProjectEditor;
use crate::board_requirements::RoutingGuard;
use crate::commands::ReturnPathPreference;

/// The exact operations of a checked candidate, including retained refill
/// changes. No stored validation verdict is trusted.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingPatch {
    project: Uuid,
    board: BoardId,
    details: PatchDetails,
    refill: Option<RefillReport>,
    mutations: Vec<Mutation>,
}

#[derive(Serialize, Deserialize)]
enum PatchDetails {
    Builtin {
        request: Box<Autoroute>,
        routing: Box<AutorouteResult>,
    },
    Restored {
        text: String,
        report: Map<String, Value>,
        request: Option<Box<Autoroute>>,
        reference: Option<Box<ReturnPathPreference>>,
    },
}

/// A candidate of any other preparation, replayed from a patch file. Its
/// report is kept as it was printed. Conditions of the request itself (a net
/// that must improve, pads that must share one fill) held when the patch was
/// saved, and the same copper on the same source gives the same answer.
#[derive(Debug, Clone, Serialize)]
pub struct RestoredDetails {
    #[serde(flatten)]
    report: Map<String, Value>,
    #[serde(skip)]
    pub(super) text: String,
    #[serde(skip)]
    pub(super) request: Option<Box<Autoroute>>,
    #[serde(skip)]
    pub(super) reference: Option<Box<ReturnPathPreference>>,
}

impl PatchDetails {
    fn of(details: &RoutingCandidateDetails) -> Result<Self, RoutingError> {
        if let RoutingCandidateDetails::Builtin {
            request, routing, ..
        } = details
        {
            return Ok(Self::Builtin {
                request: request.clone(),
                routing: routing.clone(),
            });
        }
        let report = match serde_json::to_value(details) {
            Ok(Value::Object(report)) => report,
            Ok(_) => Map::new(),
            Err(error) => {
                return Err(RoutingError::Refused(format!(
                    "Cannot store the report of the candidate: {error}"
                )));
            }
        };
        Ok(Self::Restored {
            text: details.undo_text(),
            report,
            request: details.request().cloned().map(Box::new),
            reference: details.reference().cloned().map(Box::new),
        })
    }

    fn restore(self) -> RoutingCandidateDetails {
        match self {
            Self::Builtin { request, routing } => RoutingCandidateDetails::Builtin {
                backend: "builtin",
                request,
                routing,
            },
            Self::Restored {
                text,
                report,
                request,
                reference,
            } => RoutingCandidateDetails::Restored(RestoredDetails {
                report,
                text,
                request,
                reference,
            }),
        }
    }
}

impl RoutingPatch {
    fn check_scope(&self) -> Result<(), RoutingError> {
        let own_board = match &self.details {
            PatchDetails::Builtin { request, .. } => request.board == Some(self.board),
            PatchDetails::Restored { .. } => true,
        };
        if !own_board
            || self.mutations.len() > MAX_CANDIDATE_MUTATIONS
            || !self.mutations.iter().all(|change| self.is_expected(change))
        {
            return Err(RoutingError::Refused(
                "Routing patch must contain only routing changes on the selected board.".into(),
            ));
        }
        Ok(())
    }

    /// The router changes only traces and vias. Explicit copper also places
    /// parts, pours and sets the openings of pads.
    fn is_expected(&self, mutation: &Mutation) -> bool {
        let explicit = matches!(self.details, PatchDetails::Restored { .. });
        let change = match mutation {
            Mutation::Board(change) => change,
            Mutation::SetLibraryPadApertures(_) => return explicit,
            _ => return false,
        };
        match change {
            BoardMutation::AddNetSegment { board, .. } => *board == self.board,
            BoardMutation::RemoveNetSegment(segment)
            | BoardMutation::AddNetSegmentElements { segment, .. }
            | BoardMutation::RemoveNetSegmentElements { segment, .. }
            | BoardMutation::UpdateNetSegmentElements { segment, .. } => {
                segment.board == self.board
            }
            BoardMutation::UpdateDevice { board, .. }
            | BoardMutation::AddPlane { board, .. }
            | BoardMutation::UpdatePlane { board, .. } => explicit && *board == self.board,
            BoardMutation::RemovePlane(plane) => explicit && plane.board == self.board,
            _ => false,
        }
    }
}

impl RoutingService {
    /// Freeze a validated, still-current candidate for the local CLI.
    pub fn export_patch(
        &self,
        editor: &ProjectEditor,
        id: Uuid,
    ) -> Result<RoutingPatch, RoutingError> {
        let candidate = self.candidate(id)?;
        self.check_source(editor.project(), candidate)?;
        let info = candidate.info();
        if !info.validation.acceptable {
            return Err(RoutingError::Refused(format!(
                "Cannot save a routing patch that failed validation. {}",
                info.validation.refusal()
            )));
        }
        let patch = RoutingPatch {
            project: info.project,
            board: info.board,
            details: PatchDetails::of(&info.details)?,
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
        let candidate = source.freeze(board, patch.details.restore(), before, after)?;
        if !candidate.info().validation.acceptable {
            return Err(RoutingError::Refused(
                "Routing patch failed fresh board validation.".into(),
            ));
        }
        Ok(self.retain(editor.project(), candidate)?.candidate)
    }
}
