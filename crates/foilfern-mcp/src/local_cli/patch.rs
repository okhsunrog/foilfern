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
struct Archive<P> {
    source: [u8; 32],
    patch: P,
}

const ROUTING_HEADER: &[u8] = b"Foilfern routing patch 2\n";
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
        return Err("Save the project before the call that uses --patch (in a batch, add project_save before it).".into());
    }
    fingerprint(open.project())
}

fn encode<P: Serialize>(
    path: &str,
    source: [u8; 32],
    header: &[u8],
    patch: P,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(&Archive { source, patch })
        .map_err(|e| format!("Cannot encode patch: {e}"))?;
    let mut file =
        std::fs::File::create_new(path).map_err(|e| format!("Cannot create patch {path}: {e}"))?;
    file.write_all(header)
        .and_then(|_| file.write_all(&Sha256::digest(&bytes)))
        .and_then(|_| file.write_all(&bytes))
        .map_err(|e| format!("Cannot write patch {path}: {e}"))
}

fn decode<P: serde::de::DeserializeOwned>(
    path: &str,
    expected: [u8; 32],
    header: &[u8],
    kind: &str,
) -> Result<P, String> {
    let file = std::fs::read(path).map_err(|e| format!("Cannot read patch {path}: {e}"))?;
    let (checksum, bytes) = file
        .strip_prefix(header)
        .and_then(|b| b.split_at_checked(32))
        .ok_or_else(|| format!("Invalid or unsupported {kind} patch"))?;
    if checksum != &Sha256::digest(bytes)[..] {
        return Err(format!(
            "{} patch checksum mismatch.",
            if kind == "design" {
                "Design"
            } else {
                "Routing"
            }
        ));
    }
    let archive: Archive<P> =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid {kind} patch: {e}"))?;
    if archive.source != expected {
        return Err(format!(
            "Stale {kind} patch: project contents changed. Preview again."
        ));
    }
    Ok(archive.patch)
}

pub(super) fn save(
    runner: &LocalRunner,
    path: &str,
    expected: [u8; 32],
    candidate: Option<&str>,
) -> Result<(), String> {
    if source(runner)? != expected {
        return Err("Project changed while preparing the patch. Preview again.".into());
    }
    let shared = runner.state().project().ok_or("Project closed")?;
    let mut open = shared.lock();
    if let Some(id) = candidate {
        let id = id.parse().map_err(|_| "Invalid routing candidate UUID")?;
        let patch = open
            .routing
            .export_patch(&open.editor, id)
            .map_err(|e| e.to_string())?;
        encode(path, expected, ROUTING_HEADER, patch)
    } else {
        let preview = open.design_preview.take().ok_or("Missing design preview")?;
        encode(
            path,
            expected,
            HEADER,
            preview.into_patch().map_err(|e| e.to_string())?,
        )
    }
}

pub(super) fn restore(
    runner: &LocalRunner,
    path: &str,
    expected: [u8; 32],
) -> Result<String, String> {
    let patch: DesignPatch = decode(path, expected, HEADER, "design")?;
    let shared = runner.state().project().ok_or("Project closed")?;
    let mut open = shared.lock();
    let preview = patch.restore(open.project()).map_err(|e| e.to_string())?;
    let id = preview.id.to_string();
    open.design_preview = Some(preview);
    Ok(id)
}

pub(super) fn restore_routing(
    runner: &LocalRunner,
    path: &str,
    expected: [u8; 32],
) -> Result<String, String> {
    let patch = decode(path, expected, ROUTING_HEADER, "routing")?;
    let shared = runner.state().project().ok_or("Project closed")?;
    let mut open = shared.lock();
    let open = &mut *open;
    let id = open
        .routing
        .restore_patch(&open.editor, patch)
        .map_err(|e| e.to_string())?;
    Ok(id.to_string())
}
