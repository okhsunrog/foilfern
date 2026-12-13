//! One locked native workspace library for a staged, all-or-nothing install.
//! The caller decides when to write the native files and refresh the index.
use crate::{ErrorKind, ToolError, ToolResult};
use foilfern_core::{
    fileio::{FilePath, RestoreMode, TransactionalDirectory, TransactionalFileSystem},
    library::{BaseMetadata, Library, LibraryBaseElement},
    types::{ElementName, Uuid},
};
use std::sync::Arc;

fn conflict(message: &str) -> ToolError {
    ToolError::new(ErrorKind::Conflict, message)
}

pub(crate) fn metadata(id: Uuid, name: &str, description: &str) -> ToolResult<BaseMetadata> {
    Ok(BaseMetadata::new(
        id,
        "0.1"
            .parse()
            .map_err(|e| ToolError::internal(format!("Library version: {e}")))?,
        "Foilfern",
        std::time::SystemTime::now().into(),
        ElementName::new(name)?,
        description,
        "",
    ))
}

/// Opens the destination without committing. Return a new library to stage
/// only for a new directory. Existing data must pass the native loader.
pub(crate) fn open_for_install(
    root: &FilePath,
    name: &str,
    description: &str,
) -> ToolResult<(TransactionalDirectory, Option<Library>)> {
    let path = root.as_path();
    if path.ancestors().any(|p| p.is_symlink())
        || [
            "sym",
            "cmp",
            "pkg",
            "dev",
            "cmpcat",
            "pkgcat",
            ".lock",
            ".backup",
            ".autosave",
        ]
        .iter()
        .any(|dir| path.join(dir).is_symlink())
    {
        return Err(conflict("Expected a local library without symbolic links."));
    }
    if path.join(".backup").exists() || path.join(".autosave").exists() {
        return Err(conflict(
            "Resolve library recovery data before installing a device.",
        ));
    }
    let existing = root.is_existing_dir();
    let fs = Arc::new(TransactionalFileSystem::open(
        root,
        true,
        RestoreMode::Abort,
        None,
    )?);
    let mut directory = TransactionalDirectory::new(Arc::clone(&fs), "");
    let create = if existing {
        Library::open(directory.subdir(""))?;
        if !fs.check_for_modifications()?.is_empty() {
            return Err(conflict("Migrate the library before creating a device."));
        }
        None
    } else {
        Some(Library::new(metadata(
            Uuid::new_random(),
            name,
            description,
        )?)?)
    };
    Ok((directory, create))
}
