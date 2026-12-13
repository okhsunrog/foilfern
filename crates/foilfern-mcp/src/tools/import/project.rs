//! Copy selected native devices into an editable workspace library. Only an
//! absent variant symbol may come from the workspace. Its exact UUID and pin
//! set must match. Native serialization excludes unrelated project files.
use super::{LibraryImportArgs, MAX_LISTED, library, parse_uuid, target_library};
use crate::{ErrorKind, Session, ToolError, ToolOutput, ToolResult};
use foilfern_core::{
    fileio::{FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem},
    library::{LibraryBaseElement, dev::Device},
    project::ProjectLibrary,
    types::Uuid,
    workspace::{ElementKind, Workspace},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};

fn conflict(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorKind::Conflict, message)
}

fn select(lib: &ProjectLibrary, keys: Option<&[String]>) -> ToolResult<BTreeSet<Uuid>> {
    let Some(keys) = keys else {
        return Ok(lib.devices().keys().copied().collect());
    };
    if keys.is_empty() {
        return Err(ToolError::invalid(
            "Select a device or omit elements for all devices.",
        ));
    }
    let mut ids = BTreeSet::new();
    for key in keys {
        let key = key.trim();
        if key.is_empty() {
            return Err(ToolError::invalid("Expected a nonempty device selector."));
        }
        let matches: Vec<_> = if let Some(id) = parse_uuid(key) {
            lib.device(&id).map(|_| id).into_iter().collect()
        } else {
            lib.devices()
                .iter()
                .filter_map(|(&id, d)| {
                    (d.metadata().name().as_str() == key
                        || d.parts().iter().any(|p| p.mpn().as_str() == key))
                    .then_some(id)
                })
                .collect()
        };
        match matches.as_slice() {
            [id] => {
                ids.insert(*id);
            }
            [] => {
                return Err(ToolError::not_found(format!(
                    "No device {key:?} in the open project."
                )));
            }
            _ => {
                return Err(conflict(format!(
                    "Multiple devices match {key:?}. Use a device UUID: {matches:?}."
                )));
            }
        }
    }
    Ok(ids)
}

/// The temporary directory is a memory-only transaction. We hold no write
/// lock and create no target before the last dependency has been checked.
struct Plan<'a> {
    ws: Option<&'a Workspace>,
    root: Option<FilePath>,
    staged: TransactionalDirectory,
    visited: BTreeSet<(ElementKind, Uuid)>,
    workspace_symbols: BTreeSet<Uuid>,
    pending: Vec<String>,
    devices: Vec<Value>,
}

impl Plan<'_> {
    fn element<E: LibraryBaseElement>(
        &mut self,
        kind: ElementKind,
        src: &E,
        models: &[String],
    ) -> ToolResult<bool> {
        let id = src.metadata().uuid();
        if !self.visited.insert((kind, id)) {
            return Ok(false);
        }
        let sub = format!("{}/{id}", E::SHORT_ELEMENT_NAME);
        let document = src.to_sexpression();
        let data = models
            .iter()
            .map(|name| {
                let bytes = src.directory().read(name).map_err(|e| {
                    conflict(format!("Cannot copy referenced model {sub}/{name}: {e}"))
                })?;
                Ok((name, bytes))
            })
            .collect::<ToolResult<Vec<_>>>()?;
        if let Some(ws) = self.ws
            && let Some(path) = ws.library_db().latest(kind, id)?
        {
            let fs = Arc::new(TransactionalFileSystem::open_ro(&path)?);
            let existing = E::open(TransactionalDirectory::new(fs, ""))?;
            if existing.to_sexpression() != document {
                return Err(conflict(format!(
                    "Workspace {kind} {id} differs from the project. Review it or use a clean workspace."
                )));
            }
            for (file, bytes) in data {
                if existing.directory().read(file)? != bytes {
                    return Err(conflict(format!(
                        "Different STEP model in workspace {sub}/{file}."
                    )));
                }
            }
            return Ok(false);
        }
        if let Some(root) = &self.root {
            vacant(root, &sub)?;
        }
        let mut copy = E::load(self.staged.subdir(&sub), &document)?;
        for (file, bytes) in data {
            copy.directory_mut().write(file, &bytes)?;
        }
        copy.save()?;
        self.pending.push(sub);
        Ok(true)
    }

    fn device(&mut self, lib: &ProjectLibrary, d: &Device) -> ToolResult<()> {
        let missing = |id| {
            conflict(format!(
                "Missing embedded dependency {id} for device {}.",
                d.metadata().uuid()
            ))
        };
        let cmp = lib
            .component(&d.component_uuid())
            .ok_or_else(|| missing(d.component_uuid()))?;
        let source = library::ElementSource::for_project(lib, self.ws);
        for variant in cmp.symbol_variants().iter() {
            for gate in variant.symbol_items().iter() {
                let id = gate.symbol_uuid();
                let Some((sym, origin)) = source.symbol(id)? else {
                    return Err(conflict(format!(
                        "Device {} needs symbol {id} for variant {}. Install that symbol in the workspace or use a project with all variants.",
                        d.metadata().uuid(),
                        variant.uuid()
                    )));
                };
                let pins: BTreeSet<_> = sym.pins().iter().map(|p| p.uuid()).collect();
                if pins != gate.pin_signal_map().iter().map(|m| m.pin_uuid()).collect() {
                    return Err(conflict(format!(
                        "Symbol {id} has a different pin set for device {}.",
                        d.metadata().uuid()
                    )));
                }
                if origin == "workspace" {
                    self.workspace_symbols.insert(id);
                    self.visited.insert((ElementKind::Symbol, id));
                } else {
                    self.element(ElementKind::Symbol, &*sym, &[])?;
                }
            }
        }
        self.element(ElementKind::Component, cmp, &[])?;
        let pkg = lib
            .package(&d.package_uuid())
            .ok_or_else(|| missing(d.package_uuid()))?;
        let models = pkg
            .models()
            .iter()
            .map(|m| m.file_name())
            .collect::<Vec<_>>();
        self.element(ElementKind::Package, pkg, &models)?;
        let new = self.element(ElementKind::Device, d, &[])?;
        if self.devices.len() < MAX_LISTED {
            self.devices.push(json!({
                "uuid":d.metadata().uuid(), "name": d.metadata().name().as_str(),
                "component": d.component_uuid(), "package":d.package_uuid(),
                "mpns": d.parts().iter().map(|p| p.mpn().as_str()).collect::<Vec<_>>(),
                "reused":!new,
            }));
        }
        Ok(())
    }

    fn commit(&self) -> ToolResult<()> {
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| ToolError::invalid("Expected a local workspace target."))?;
        let (mut dir, create) = library::local::open_for_install(
            root,
            "Project Parts",
            "Devices reused from native projects.",
        )?;
        if let Some(mut library) = create {
            library.save_to(&mut dir)?;
        }
        for sub in &self.pending {
            vacant(root, sub)?;
        }
        self.staged.copy_to(&mut dir)?;
        dir.file_system().save()?;
        Ok(())
    }
}

fn vacant(root: &FilePath, sub: &str) -> ToolResult<()> {
    let path = root.path_to(sub);
    if path.as_path().is_symlink()
        || path
            .as_path()
            .try_exists()
            .map_err(|e| conflict(e.to_string()))?
    {
        return Err(conflict(format!(
            "Refusing to overwrite {sub}. Rescan the workspace or review the existing files."
        )));
    }
    Ok(())
}

pub(super) fn import(session: &Session, args: &LibraryImportArgs) -> ToolResult<ToolOutput> {
    if args.source != "project"
        || args.shapes_3d.is_some()
        || args.add_name_prefix.is_some()
        || args.add_to_category.is_some()
        || args.package_category.is_some()
        || args.component_category.is_some()
    {
        return Err(ToolError::invalid(
            "Use source=project for LibrePCB devices. Conversion and category options do not apply.",
        ));
    }
    let lib = session.project()?.project().library();
    let ids = select(lib, args.elements.as_deref())?;
    let ws = session.workspace.as_deref();
    if !args.dry_run || args.library.is_some() {
        session.workspace()?;
    }
    let root = match (&args.library, ws) {
        (Some(key), Some(ws)) => {
            let path = target_library(Some(ws), key)?;
            if path.parent_dir().as_ref() != Some(&ws.local_libraries_path()) {
                return Err(ToolError::invalid("Use a local library in this workspace."));
            }
            Some(path)
        }
        (_, ws) => ws.map(|w| w.local_libraries_path().path_to("ProjectParts.lplib")),
    };
    let mut plan = Plan {
        ws,
        root,
        staged: TransactionalDirectory::new_temporary()?,
        visited: BTreeSet::new(),
        workspace_symbols: BTreeSet::new(),
        pending: Vec::new(),
        devices: Vec::new(),
    };
    for (id, dev) in lib.devices() {
        if ids.contains(id) {
            plan.device(lib, dev)?;
        }
    }
    let count = plan.visited.len();
    let add = plan.pending.len();
    let write = !args.dry_run && add > 0;
    let verb = if args.dry_run { "Would add" } else { "Added" };
    let mut out = ToolOutput::new(
        format!(
            "{verb} {add} of {count} library elements for {} project devices.",
            ids.len()
        ),
        json!({
            "source":"project","dry_run":args.dry_run,
            "library":plan.root.as_ref().map(FilePath::to_native),
            "device_count":ids.len(), "devices":plan.devices,
            "workspace_symbols":plan.workspace_symbols,
            "elements":count,"new":add,"reused":count-add,"installed": if write {add} else {0},
            "truncated":ids.len()>MAX_LISTED,
        }),
    )?;
    if write {
        let ws = session.workspace()?;
        plan.commit()?;
        match library::rescan(ws) {
            Ok(scan) => {
                if let Some(warning) = scan.warning() {
                    out.result["skipped"] = scan.skipped_json();
                    out = out.partial().warn(warning);
                }
            }
            Err(error) => {
                out = out.partial().warn(format!(
                    "Installed the library elements but failed to refresh the workspace: {error}"
                ));
            }
        }
    }
    Ok(out)
}
