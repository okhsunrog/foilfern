//! Archiving the reviewed redo operations for a trusted local CLI session.

use foilfern_core::project::Project;
use foilfern_core::types::Uuid;
use serde::{Deserialize, Serialize};

use super::{BoardReview, DesignPreview, Requirements};
use crate::saved_operation::SavedOperation;
use crate::{Error, Result};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignPatch {
    id: Uuid,
    project: Uuid,
    operations: Vec<SavedOperation>,
    requirements: Requirements,
    blockers: Vec<String>,
    board_review: Option<BoardReview>,
    #[serde(default)]
    new_overlaps: usize,
}

impl DesignPreview {
    /// Consume the session preview without replaying the plan.
    pub fn into_patch(self) -> Result<DesignPatch> {
        Ok(DesignPatch {
            id: self.id,
            project: self.project_uuid,
            operations: self
                .operations
                .iter()
                .map(SavedOperation::save)
                .collect::<Result<_>>()?,
            requirements: self.requirements,
            blockers: self
                .requirement_findings
                .iter()
                .filter(|f| f.blocks_apply())
                .map(|f| f.requirement.id.clone())
                .collect(),
            board_review: self.board_review,
            new_overlaps: self.new_overlaps,
        })
    }
}

impl DesignPatch {
    /// Restore only after the caller has verified the saved project's content
    /// and identity. The normal apply path checks requirements again after replay.
    pub fn restore(self, project: &Project) -> Result<DesignPreview> {
        if self.project != project.uuid() {
            return Err(Error::InvalidArgument(
                "Different project UUID for saved preview.".into(),
            ));
        }
        if !self.blockers.is_empty() {
            return Err(Error::DesignRequirementsBlocked(self.blockers.join(", ")));
        }
        if !self.operations.iter().all(SavedOperation::is_design_change) {
            return Err(Error::InvalidArgument(
                "Unexpected project file in design patch.".into(),
            ));
        }
        Ok(DesignPreview {
            id: self.id,
            revision: project.revision(),
            project_uuid: self.project,
            path: project.file_path(),
            saved_at: project.date_time().timestamp_nanos_opt(),
            operations: self
                .operations
                .into_iter()
                .map(SavedOperation::restore)
                .collect::<Result<_>>()?,
            requirements: self.requirements,
            requirement_findings: Vec::new(),
            board_review: self.board_review,
            new_overlaps: self.new_overlaps,
        })
    }
}
