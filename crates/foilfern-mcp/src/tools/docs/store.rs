//! Bounded reads, confined paths and same-directory atomic publication.
use super::{ToolError, ToolResult, conflict, io};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

pub(super) const PDF_LIMIT: u64 = 128 * 1024 * 1024;
pub(super) const TEXT_LIMIT: u64 = 32 * 1024 * 1024;
pub(super) const IMAGE_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn relative(name: &str, folder: &str, ext: &str) -> ToolResult<()> {
    if !name.starts_with(&format!("{folder}/"))
        || !name.to_ascii_lowercase().ends_with(&format!(".{ext}"))
    {
        return Err(ToolError::invalid(format!("Expected {folder}/*.{ext}.")));
    }
    validate(name)
}
fn validate(name: &str) -> ToolResult<()> {
    if name.is_empty()
        || name.contains(['\\', ':'])
        || name.chars().any(char::is_control)
        || Path::new(name)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ToolError::invalid(
            "Expected a nonempty relative path without traversal.",
        ));
    }
    Ok(())
}
pub(super) fn path(root: &Path, name: &str) -> ToolResult<PathBuf> {
    validate(name)?;
    let mut p = root.to_owned();
    for part in Path::new(name).components() {
        p.push(part);
        match p.symlink_metadata() {
            Ok(meta) if meta.is_symlink() || !(meta.is_dir() || meta.is_file()) => {
                return Err(conflict(format!("Unsafe entry: {}", p.display())));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(e)),
            _ => {}
        }
    }
    Ok(p)
}
pub(super) fn dir(root: &Path, name: &str, create: bool) -> ToolResult<PathBuf> {
    let p = path(root, name)?;
    if create {
        fs::create_dir_all(&p).map_err(io)?;
    }
    if !p.is_dir() {
        return Err(ToolError::not_found(format!(
            "Missing directory {}",
            p.display()
        )));
    }
    Ok(p)
}
pub(super) fn read(root: &Path, name: &str, limit: u64) -> ToolResult<Vec<u8>> {
    let p = path(root, name)?;
    let read_error = |error: std::io::Error| {
        ToolError::new(
            super::ErrorKind::Io,
            format!("Cannot read '{name}': {error}"),
        )
    };
    let mut bytes = Vec::new();
    fs::File::open(&p)
        .map_err(read_error)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > limit {
        return Err(ToolError::invalid(format!("{name} exceeds {limit} bytes.")));
    }
    Ok(bytes)
}
pub(super) fn text(root: &Path, name: &str) -> ToolResult<String> {
    String::from_utf8(read(root, name, TEXT_LIMIT)?)
        .map_err(|_| ToolError::invalid(format!("Invalid UTF-8 in {name}.")))
}
pub(super) fn write(root: &Path, name: &str, data: &[u8], replace: bool) -> ToolResult<()> {
    let p = path(root, name)?;
    let parent = p
        .parent()
        .ok_or_else(|| ToolError::invalid("Missing parent."))?;
    fs::create_dir_all(parent).map_err(io)?;
    if p.exists() {
        if fs::metadata(&p).map_err(io)?.len() == data.len() as u64
            && fs::read(&p).map_err(io)? == data
        {
            return Ok(());
        }
        if !replace {
            return Err(conflict(format!("Preserved different local file {name}.")));
        }
    }
    let mut f = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
    f.write_all(data).map_err(io)?;
    if replace {
        f.persist(p)
    } else {
        f.persist_noclobber(p)
    }
    .map_err(|e| io(e.error))?;
    Ok(())
}
