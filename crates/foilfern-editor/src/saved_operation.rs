//! Reversible operations in a form that outlives the process: for reviewed
//! patches of the CLI and for the undo history of a project. Library
//! elements own transactional directories, so their files are stored
//! instead of resolving them again against a potentially changed workspace.

use std::collections::BTreeMap;

use foilfern_core::fileio::{FileSystem, TransactionalDirectory};
use foilfern_core::library::{
    LibraryBaseElement, cmp::Component, dev::Device, pkg::Package, sym::Symbol,
};
use foilfern_core::project::{LibraryElementKind, Mutation, ProjectFiles};
use foilfern_core::types::Uuid;
use serde::{Deserialize, Serialize};

use crate::{Error, LibraryElement, Operation, Result};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum SavedOperation {
    Mutation(Box<Mutation>),
    Add(LibraryElementKind, Uuid, BTreeMap<String, Vec<u8>>),
    Remove(LibraryElementKind, Uuid),
    Write(String, Option<Vec<u8>>),
    Files(ProjectFiles),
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

/// A path below the project directory, as the operations write it.
fn check_path(path: &str) -> Result<()> {
    let safe = !path.is_empty()
        && !path.contains(['\\', ':'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."));
    if safe {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "Invalid project file path {path:?} in a saved operation."
        )))
    }
}

impl SavedOperation {
    pub(crate) fn save(operation: &Operation) -> Result<Self> {
        Ok(match operation {
            Operation::Mutation(m) => Self::Mutation(Box::new(m.clone())),
            Operation::RemoveLibraryElement { kind, uuid } => Self::Remove(*kind, *uuid),
            Operation::WriteFile { path, content } => Self::Write(path.clone(), content.clone()),
            Operation::ReplaceFiles(files) => Self::Files(files.clone()),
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

    /// Whether the operation writes a file which a declarative design may
    /// change. Everything else about a patch is checked by the model.
    pub(crate) fn is_design_change(&self) -> bool {
        match self {
            Self::Write(path, _) => {
                path == foilfern_core::project::board_requirements::PATH
                    || matches!(path.split('/').collect::<Vec<_>>().as_slice(),
                        ["schematics", page, "import-appearance.json"]
                            if !matches!(*page, "" | "." | "..") && !page.contains('\\'))
            }
            Self::Files(_) => false,
            _ => true,
        }
    }

    pub(crate) fn restore(self) -> Result<Operation> {
        Ok(match self {
            Self::Mutation(m) => Operation::Mutation(*m),
            Self::Remove(kind, uuid) => Operation::RemoveLibraryElement { kind, uuid },
            Self::Write(path, content) => {
                check_path(&path)?;
                Operation::WriteFile { path, content }
            }
            Self::Files(files) => {
                files.keys().try_for_each(|path| check_path(path))?;
                Operation::ReplaceFiles(files)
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
                        "Unexpected library element UUID in a saved operation.".into(),
                    ));
                }
                Operation::AddLibraryElement(Box::new(element))
            }
        })
    }
}
