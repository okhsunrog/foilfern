//! Trusted local patch files. The checksum detects corruption, not authorship.
//! No path or patch bytes are accepted over the MCP transport.

use std::io::Write;

use foilfern_core::fileio::FileSystem;
use foilfern_core::project::Project;
use foilfern_editor::design_preview::DesignPatch;
use foilfern_mcp::local::LocalRunner;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    source: [u8; 32],
    patch: DesignPatch,
}

const HEADER: &[u8] = b"Foilfern design patch 1\n";

// Hash length-delimited paths and bytes in stable order. Ignore lock files,
// output directories and unrelated user files at the project root.
fn fingerprint(project: &Project) -> Result<[u8; 32], String> {
    let dir = project.directory();
    let mut hash = Sha256::new();
    let mut add = |path: &str| -> Result<(), String> {
        let data = dir.read(path).map_err(|e| e.to_string())?;
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        hash.update((data.len() as u64).to_le_bytes());
        hash.update(data);
        Ok(())
    };
    add(".librepcb-project")?;
    add(project.file_name())?;
    let mut pending = [
        "project",
        "boards",
        "circuit",
        "schematics",
        "resources",
        "library",
    ]
    .map(String::from)
    .to_vec();
    while let Some(folder) = pending.pop() {
        for file in dir.files(&folder) {
            add(&format!("{folder}/{file}"))?;
        }
        pending.extend(
            dir.dirs(&folder)
                .into_iter()
                .map(|name| format!("{folder}/{name}")),
        );
    }
    Ok(hash.finalize().into())
}

pub(super) fn source(runner: &LocalRunner) -> Result<[u8; 32], String> {
    let shared = runner
        .state()
        .project()
        .ok_or("--patch needs an open project")?;
    let open = shared.lock();
    if open.has_unsaved_changes() {
        return Err("Save the project before using --patch.".into());
    }
    fingerprint(open.project())
}

pub(super) fn save(runner: &LocalRunner, path: &str, expected: [u8; 32]) -> Result<(), String> {
    if source(runner)? != expected {
        return Err("Project changed while preparing the patch. Preview again.".into());
    }
    let shared = runner.state().project().ok_or("Project closed")?;
    let preview = shared
        .lock()
        .design_preview
        .take()
        .ok_or("Missing design preview")?;
    let archive = Archive {
        source: expected,
        patch: preview.into_patch().map_err(|e| e.to_string())?,
    };
    let bytes =
        serde_json::to_vec(&archive).map_err(|e| format!("Cannot encode design patch: {e}"))?;
    let mut file =
        std::fs::File::create_new(path).map_err(|e| format!("Cannot create patch {path}: {e}"))?;
    file.write_all(HEADER)
        .and_then(|_| file.write_all(&Sha256::digest(&bytes)))
        .and_then(|_| file.write_all(&bytes))
        .map_err(|e| format!("Cannot write patch {path}: {e}"))
}

pub(super) fn restore(
    runner: &LocalRunner,
    path: &str,
    expected: [u8; 32],
) -> Result<String, String> {
    let file = std::fs::read(path).map_err(|e| format!("Cannot read patch {path}: {e}"))?;
    let (checksum, bytes) = file
        .strip_prefix(HEADER)
        .and_then(|b| b.split_at_checked(32))
        .ok_or("Invalid or unsupported design patch")?;
    if checksum != &Sha256::digest(bytes)[..] {
        return Err("Design patch checksum mismatch.".into());
    }
    let archive: Archive =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid design patch: {e}"))?;
    if archive.source != expected {
        return Err("Stale design patch: project contents changed. Preview again.".into());
    }
    let shared = runner.state().project().ok_or("Project closed")?;
    let mut open = shared.lock();
    let preview = archive
        .patch
        .restore(open.project())
        .map_err(|e| e.to_string())?;
    let id = preview.id.to_string();
    open.design_preview = Some(preview);
    Ok(id)
}
