//! Archiving the reviewed redo operations for a trusted local CLI session.
//! Workspace elements own transactional directories, so store their files
//! instead of resolving them again against a potentially changed workspace.

use std::collections::BTreeMap;

use foilfern_core::fileio::{FileSystem, TransactionalDirectory};
use foilfern_core::library::{
    LibraryBaseElement, cmp::Component, dev::Device, pkg::Package, sym::Symbol,
};
use foilfern_core::project::{LibraryElementKind, Mutation, Project};
use foilfern_core::types::Uuid;
use serde::{Deserialize, Serialize};

use super::{BoardReview, DesignPreview, Requirements};
use crate::{Error, LibraryElement, Operation, Result};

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

#[derive(Serialize, Deserialize)]
enum SavedOperation {
    Mutation(Box<Mutation>),
    Add(LibraryElementKind, Uuid, BTreeMap<String, Vec<u8>>),
    Remove(LibraryElementKind, Uuid),
    Write(String, Option<Vec<u8>>),
}

impl DesignPreview {
    /// Consume the session preview without replaying the plan.
    pub fn into_patch(self) -> Result<DesignPatch> {
        Ok(DesignPatch {
            id: self.id,
            project: self.project_uuid,
            operations: self
                .operations
                .into_iter()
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

fn collect(
    dir: &TransactionalDirectory,
    prefix: &str,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    for name in dir.files(prefix) {
        let path = format!("{prefix}{name}");
        files.insert(path.clone(), dir.read(&path)?);
    }
    for name in dir.dirs(prefix) {
        collect(dir, &format!("{prefix}{name}/"), files)?;
    }
    Ok(())
}

impl SavedOperation {
    fn save(operation: Operation) -> Result<Self> {
        Ok(match operation {
            Operation::Mutation(m) => Self::Mutation(Box::new(m)),
            Operation::RemoveLibraryElement { kind, uuid } => Self::Remove(kind, uuid),
            Operation::WriteFile { path, content } => Self::Write(path, content),
            Operation::AddLibraryElement(element) => {
                let dir = match element.as_ref() {
                    LibraryElement::Symbol(e) => e.directory(),
                    LibraryElement::Package(e) => e.directory(),
                    LibraryElement::Component(e) => e.directory(),
                    LibraryElement::Device(e) => e.directory(),
                };
                let mut files = BTreeMap::new();
                collect(dir, "", &mut files)?;
                Self::Add(element.kind(), element.uuid(), files)
            }
        })
    }

    fn restore(self) -> Result<Operation> {
        Ok(match self {
            Self::Mutation(m) => Operation::Mutation(*m),
            Self::Remove(kind, uuid) => Operation::RemoveLibraryElement { kind, uuid },
            Self::Write(path, content) => {
                if path != foilfern_core::project::board_requirements::PATH
                    && !matches!(path.split('/').collect::<Vec<_>>().as_slice(),
                        ["schematics", page, "import-appearance.json"] if !matches!(*page, ""|"."|"..") && !page.contains('\\'))
                {
                    return Err(Error::InvalidArgument(
                        "Unexpected project file in design patch.".into(),
                    ));
                }
                Operation::WriteFile { path, content }
            }
            Self::Add(kind, uuid, files) => {
                let mut dir = TransactionalDirectory::new_temporary()?.subdir(&uuid.to_string());
                for (path, data) in files {
                    dir.write(&path, &data)?;
                }
                let element = match kind {
                    LibraryElementKind::Symbol => LibraryElement::Symbol(Symbol::open(dir)?),
                    LibraryElementKind::Component => {
                        LibraryElement::Component(Component::open(dir)?)
                    }
                    LibraryElementKind::Device => LibraryElement::Device(Device::open(dir)?),
                    LibraryElementKind::Package => LibraryElement::Package(Package::open(dir)?),
                };
                if element.uuid() != uuid {
                    return Err(Error::InvalidArgument(
                        "Unexpected library element UUID in patch.".into(),
                    ));
                }
                Operation::AddLibraryElement(Box::new(element))
            }
        })
    }
}
