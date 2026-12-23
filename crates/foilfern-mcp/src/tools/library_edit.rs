//! Reviewable edits of local native library elements. One transaction spans
//! the library directory, with element locks for desktop editor coexistence.
//! The digest binds the reviewed patch to the files, identities and sharing
//! observed at preview time. No pending state is kept in the MCP session.

use foilfern_core::{
    fileio::{
        DirectoryLock, FilePath, FileSystem, RestoreMode, TransactionalDirectory,
        TransactionalFileSystem,
    },
    library::{LibraryBaseElement, cmp::Component, dev::Device, pkg::Package},
    project::LibraryElementKind,
    types::{SignalRole, Uuid},
    workspace::ElementKind,
};
use foilfern_editor::library_editor::{ElementCommand, commands::EditComponentSignal};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::{ErrorKind, Session, ToolError, ToolOutput, ToolResult, resolve::required_uuid};

mod model;
mod pads;
pub(crate) use pads::{aperture_id, inscribed_mask_margin};

/// Exact changes to the workspace library. Omitted fields are preserved.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    /// Local library device UUID, e.g. parts_acquire.parts[i].device.
    device: String,
    /// Signal name to electrical intent.
    #[serde(default)]
    signals: BTreeMap<String, SignalEdit>,
    /// Footprint UUID. Required for pad and model edits on multi-footprint
    /// packages.
    footprint: Option<String>,
    /// Unique physical pad number to geometry in the native footprint frame.
    #[serde(default)]
    pads: BTreeMap<String, pads::PadEdit>,
    /// Placement of the 3D model, e.g. {"on_pads":true} when it stands
    /// beside its pads.
    model: Option<model::ModelEdit>,
    /// Also replace the copy in the open project, as one undo step. The
    /// whole edited element is replaced by the library version. Without
    /// other edits, both the component and the package are.
    #[serde(default)]
    update_project: bool,
}

/// Elements to copy into the open project.
type Copies = Vec<(LibraryElementKind, Uuid, FilePath)>;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SignalEdit {
    /// passive, power, input, output, inout or opendrain.
    role: Option<String>,
    /// Whether this signal must be connected.
    required: Option<bool>,
}

/// Pass the preview's apply object verbatim.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    edit: Edit,
    digest: String,
}

/// Compute the diff without acquiring a write lock or saving any files.
pub fn preview(session: &Session, edit: Edit) -> ToolResult<ToolOutput> {
    Ok(run(session, edit, None)?.0)
}

/// Reopen and verify the preconditions under the write lock.
pub fn apply(session: &mut Session, args: Apply) -> ToolResult<ToolOutput> {
    let (mut out, copies) = run(session, args.edit, Some(args.digest))?;
    if copies.is_empty() {
        return Ok(out);
    }
    let open = session.project_mut()?;
    match open.update_library_elements(&copies, "Update library elements") {
        Ok(count) => {
            out.result["project_files_updated"] = json!(count);
        }
        Err(error) => {
            out = out.partial().warn(format!(
                "The library is saved, but the project keeps its old copy: {error}"
            ));
        }
    }
    Ok(out)
}

fn footprint(package: &Package, id: Option<&str>) -> ToolResult<Uuid> {
    match id {
        Some(id) => required_uuid(id, "footprint"),
        None if package.footprints().len() == 1 => Ok(package
            .footprints()
            .first()
            .ok_or_else(|| ToolError::not_found("No footprint."))?
            .uuid()),
        None => Err(ToolError::invalid(
            "Select a footprint UUID for this package.",
        )),
    }
}

fn conflict(message: &str) -> ToolError {
    ToolError::new(ErrorKind::Conflict, message)
}

// A local index entry cannot redirect writes through symlinks or outside
// the workspace. Only standard, current-format native directories qualify.
fn checked_path(path: &FilePath) -> ToolResult<()> {
    if path.as_path().canonicalize().ok().as_deref() != Some(path.as_path()) {
        return Err(conflict(
            "Expected an existing local path without symbolic links.",
        ));
    }
    Ok(())
}

struct LocalLibrary {
    root: FilePath,
    fs: Arc<TransactionalFileSystem>,
    locks: Vec<DirectoryLock>,
    digest: Sha256,
}

impl LocalLibrary {
    fn load<E: LibraryBaseElement>(&mut self, uuid: Uuid) -> ToolResult<E> {
        let sub = format!("{}/{uuid}", E::SHORT_ELEMENT_NAME);
        let path = self.root.path_to(&sub);
        checked_path(&path)?;
        if self.fs.is_writable() {
            let mut lock = DirectoryLock::new(&path);
            lock.try_lock(None)?;
            self.locks.push(lock);
        }
        if path.path_to(".backup").is_existing_dir() || path.path_to(".autosave").is_existing_dir()
        {
            return Err(conflict(
                "Resolve pending element recovery data before editing.",
            ));
        }
        let dir = TransactionalDirectory::new(self.fs.clone(), &sub);
        for name in [
            format!(".librepcb-{}", E::SHORT_ELEMENT_NAME),
            format!("{}.lp", E::LONG_ELEMENT_NAME),
        ] {
            checked_path(&path.path_to(&name))?;
            self.digest.update(Sha256::digest(dir.read(&name)?));
        }
        E::open(dir).map_err(Into::into)
    }
}

pub(crate) fn local_root(session: &Session, id: Uuid) -> ToolResult<FilePath> {
    let ws = session.workspace()?;
    let db = ws.library_db();
    let embedded = || {
        let project = session.project.as_ref();
        project.is_some_and(|p| p.project().library().device(&id).is_some())
    };
    let path = db.latest(ElementKind::Device, id)?.ok_or_else(|| {
        ToolError::not_found(if embedded() {
            "Only the open project has this device, not the workspace library. Import the same part first (part_import with its LCSC ID). Then update_project:true puts the library version into the project."
        } else {
            "No installed device with this UUID."
        })
    })?;
    let root = path
        .parent_dir()
        .and_then(|dir| dir.parent_dir())
        .ok_or_else(|| ToolError::invalid("Invalid device directory."))?;
    if root.parent_dir().as_ref() != Some(&ws.local_libraries_path())
        || !root.file_name().ends_with(".lplib")
        || path != root.path_to(&format!("dev/{id}"))
    {
        return Err(ToolError::invalid(
            "Only devices from a local workspace library can be edited.",
        ));
    }
    Ok(root)
}

fn run(
    session: &Session,
    edit: Edit,
    expected: Option<String>,
) -> ToolResult<(ToolOutput, Copies)> {
    let ws = session.workspace()?;
    let db = ws.library_db();
    let id = required_uuid(&edit.device, "device")?;
    let root = local_root(session, id)?;
    checked_path(&root)?;
    checked_path(&root.path_to("library.lp"))?;
    if root.path_to(".backup").is_existing_dir() {
        return Err(conflict("Resolve library recovery data before editing."));
    }
    let fs = Arc::new(TransactionalFileSystem::open(
        &root,
        expected.is_some(),
        RestoreMode::Abort,
        None,
    )?);
    let mut local = LocalLibrary {
        root,
        fs,
        locks: Vec::new(),
        digest: Sha256::new(),
    };
    let dev = local.load::<Device>(id)?;
    let cmp = dev.component_uuid();
    let pkg = dev.package_uuid();
    let mut component = local.load::<Component>(cmp)?;
    let mut package = local.load::<Package>(pkg)?;
    if !local.fs.check_for_modifications()?.is_empty() {
        return Err(conflict("Migrate the library before editing."));
    }
    let edits_component = !edit.signals.is_empty();
    let edits_package = !edit.pads.is_empty() || edit.model.is_some();
    let mut shared = BTreeSet::new();
    if edits_component {
        shared.extend(db.component_devices(cmp)?);
    }
    if edits_package {
        shared.extend(db.package_devices(pkg)?);
    }
    let whole = !edits_component && !edits_package;
    let mut copies = Copies::new();
    if let Some(open) = &session.project {
        let used = open.project().library();
        if (edits_component || whole) && used.component(&cmp).is_some() {
            let path = local.root.path_to(&format!("cmp/{cmp}"));
            copies.push((LibraryElementKind::Component, cmp, path));
        }
        if (edits_package || whole) && used.package(&pkg).is_some() {
            let path = local.root.path_to(&format!("pkg/{pkg}"));
            copies.push((LibraryElementKind::Package, pkg, path));
        }
    }
    let embedded = !copies.is_empty();
    if !edit.update_project {
        copies.clear();
    } else if !embedded {
        return Err(ToolError::invalid(
            "update_project needs an open project which uses this part.",
        ));
    }
    // The copy replaces a project element, so the project must be the
    // one seen in the preview.
    let revision = match &session.project {
        Some(open) if edit.update_project => Some(open.project().revision()),
        _ => None,
    };
    local.digest.update(serde_json::to_vec(&(
        local.root.to_native(),
        &edit,
        &shared,
        embedded,
        revision,
    ))?);
    let digest: String = local
        .digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if expected.as_ref().is_some_and(|token| *token != digest) {
        return Err(conflict(
            "Library, sharing or requested changes differ from preview. Preview again.",
        ));
    }
    let mut changes = Vec::new();
    for (name, patch) in &edit.signals {
        let signal = component
            .signals()
            .iter()
            .find(|s| s.name().as_str() == name)
            .ok_or_else(|| ToolError::not_found(format!("Unknown signal {name}.")))?;
        let role = patch
            .role
            .as_deref()
            .map(str::parse::<SignalRole>)
            .transpose()?
            .unwrap_or(signal.role());
        let required = patch.required.unwrap_or(signal.is_required());
        if (role, required) != (signal.role(), signal.is_required()) {
            changes.push(json!({"signal":name,"before":{"role":signal.role().to_str(),"required":signal.is_required()},
                "after":{"role":role.to_str(),"required":required}}));
            EditComponentSignal {
                role: Some(role),
                required: Some(required),
                ..EditComponentSignal::new(signal.uuid())
            }
            .execute(&mut component)?;
        }
    }
    let signal_count = changes.len();
    let mut independent = BTreeMap::new();
    if edits_package {
        let footprint = footprint(&package, edit.footprint.as_deref())?;
        independent = pads::edit(&mut package, footprint, &edit.pads, &mut changes)?;
        if let Some(model) = &edit.model {
            model::edit(&mut package, footprint, model, &mut changes)?;
        }
    }
    let count = changes.len();
    let stays = embedded && !edit.update_project;
    let mut result = json!({"device":id,"component":cmp,"package":pkg,"changes":changes,
        "affected_devices":shared,"embedded_copy_unchanged":stays,"applied":false});
    if expected.is_some() && count > 0 {
        if signal_count > 0 {
            component.save()?;
        }
        if count > signal_count {
            package.save()?;
        }
        local.fs.save()?;
        result["applied"] = json!(true);
    } else if expected.is_none() && (count > 0 || !copies.is_empty()) {
        result["apply"] = json!({"digest":digest,"edit":edit});
    }
    let verb = if expected.is_some() {
        "Applied"
    } else {
        "Previewed"
    };
    let scope = if copies.is_empty() {
        "Existing project copies are unchanged."
    } else {
        "The open project gets the library version."
    };
    let mut out = ToolOutput::new(
        format!("{verb} {count} local library changes. {scope}"),
        result,
    )?;
    if expected.is_some()
        && count > 0
        && let Err(err) = super::library::rescan(ws)
    {
        out = out.partial().warn(format!(
            "Files saved, index refresh failed: {err}. Run library_rescan."
        ));
    }
    if !independent.is_empty() && count > signal_count {
        out.result["independent_aperture_artwork"] = json!(independent);
        out = out.warn(
            "This footprint has independent mask or paste artwork. Pad edits leave it in place. Inspect independent_aperture_artwork, library_element and manufacturing output before use.",
        );
    }
    if stays {
        out = out.warn(
            "The open project keeps its own copy of the part. Preview with update_project:true to replace it too.",
        );
    }
    if shared.len() > 1 {
        out = out.warn("Shared library elements: inspect affected_devices before applying.");
    }
    Ok((out, copies))
}
