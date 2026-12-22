//! Library tools: `library_list`, `library_rescan`, `library_install`,
//! `library_search`, `library_element`.
//!
//! With a workspace, elements are found through the workspace library
//! database (the SQLite index shared with upstream); the project library
//! is searched as well. Without a workspace, only the project library is
//! available.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use foilfern_core::fileio::{
    FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem, file_utils,
};
use foilfern_core::library::LibraryBaseElement;
use foilfern_core::library::cmp::Component;
use foilfern_core::library::dev::Device;
use foilfern_core::library::pkg::Package;
use foilfern_core::library::sym::Symbol;
use foilfern_core::project::ProjectLibrary;
use foilfern_core::types::Uuid;
use foilfern_core::workspace::{
    ElementKind, LibraryDb, ScanOutcome, ScanSkip, SearchQuery, Workspace,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve::required_uuid;
use crate::session::Session;
use crate::units::{deg, mm};
use crate::views;

pub(super) mod local;

/// Kind of a library element, as used in tool arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibKind {
    /// Components (the circuit part: signals, symbols).
    Component,
    /// Devices (component + package + pad-signal map, what is placed on a
    /// board).
    Device,
    /// Packages (footprints and pads).
    Package,
    /// Symbols (schematic graphics and pins).
    Symbol,
}

impl From<LibKind> for ElementKind {
    fn from(k: LibKind) -> Self {
        match k {
            LibKind::Component => ElementKind::Component,
            LibKind::Device => ElementKind::Device,
            LibKind::Package => ElementKind::Package,
            LibKind::Symbol => ElementKind::Symbol,
        }
    }
}

/// Arguments of `library_search`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LibrarySearchArgs {
    /// Keyword searched in names and keywords of all languages (also in
    /// part numbers of devices); a UUID matches exactly. Whole-string
    /// matches come first (`match: "whole"`); if there are fewer than
    /// `limit`, elements containing all words of the query in their name,
    /// keywords, description or (devices) component/package name follow
    /// (`match: "all_words"`), e.g. "resistor 0805". These labels describe
    /// text matching, not package dimensions. Ambiguous size codes produce warnings.
    pub query: String,
    /// Resolve an exact name, device MPN or UUID and return full element details.
    /// Fails if zero or multiple elements match; limit never hides ambiguity.
    #[serde(default)]
    pub exact: bool,
    /// Restrict to one kind (default: components, devices, packages and
    /// symbols).
    #[serde(default)]
    pub kind: Option<LibKind>,
    /// Maximum number of results (default 25).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Arguments of `library_element`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LibraryElementArgs {
    /// UUID of one element. Use exactly one of uuid and uuids.
    pub uuid: Option<String>,
    /// Return details for 1 to 64 distinct UUIDs in request order.
    pub uuids: Option<Vec<String>>,
    /// Kind for all requested elements (default: detected per element).
    #[serde(default)]
    pub kind: Option<LibKind>,
    /// Return descriptions longer than 400 characters in full (default:
    /// shortened, with description_truncated and description_chars).
    #[serde(default)]
    pub full_description: bool,
}

/// Arguments of `library_install`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LibraryInstallArgs {
    /// Names or UUIDs of the official libraries to install (dependencies
    /// are installed too), e.g. `["LibrePCB Base"]`. Empty: only list the
    /// available libraries. If a ZIP download fails (e.g. blocked by a
    /// proxy), the library repository is cloned with `git` if available.
    #[serde(default)]
    pub libraries: Vec<String>,
}

fn locale_order(ws: &Workspace) -> Vec<String> {
    ws.settings().library_locale_order.get().clone()
}

/// `library_list`.
pub fn library_list(session: &Session) -> ToolResult<ToolOutput> {
    let ws = session.workspace()?;
    let db = ws.library_db();
    let locales = locale_order(ws);
    let mut libs = Vec::new();
    for (version, dir) in db.all(ElementKind::Library, None, None)? {
        let Some(info) = db.metadata(ElementKind::Library, &dir)? else {
            continue;
        };
        let tr = db
            .translations(ElementKind::Library, &dir, &locales)?
            .unwrap_or_default();
        let source = if dir.is_located_in_dir(&ws.remote_libraries_path()) {
            "remote"
        } else {
            "local"
        };
        libs.push(json!({
            "uuid": info.uuid,
            "name": tr.name,
            "description": tr.description,
            "version": version.to_string(),
            "deprecated": info.deprecated,
            "source": source,
            "directory": dir.to_native(),
        }));
    }
    libs.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    ToolOutput::new(
        format!("{} libraries installed.", libs.len()),
        json!({ "libraries": libs }),
    )
}

/// Result of a workspace library scan.
pub struct Rescan {
    /// Indexed library elements.
    pub element_count: usize,
    /// Library and element directories which could not be indexed.
    pub skipped: Vec<ScanSkip>,
}

impl Rescan {
    /// The skipped directories, with their kind and reason.
    pub fn skipped_json(&self) -> Value {
        json!(
            self.skipped
                .iter()
                .map(|skip| json!({"path":skip.path,"kind":skip.kind,"reason":skip.reason}))
                .collect::<Vec<_>>()
        )
    }

    /// Warning for skipped directories, if any.
    pub fn warning(&self) -> Option<String> {
        (!self.skipped.is_empty()).then(|| {
            format!(
                "{} library or element director{} could not be indexed; see skipped for paths and reasons.",
                self.skipped.len(),
                if self.skipped.len() == 1 { "y" } else { "ies" }
            )
        })
    }
}

/// Rescans the workspace libraries (blocking).
pub fn rescan(ws: &Workspace) -> ToolResult<Rescan> {
    let abort = AtomicBool::new(false);
    match ws.library_db().rescan(&abort, &mut |_| {})? {
        ScanOutcome::Succeeded {
            element_count,
            skipped,
        } => Ok(Rescan {
            element_count,
            skipped,
        }),
        ScanOutcome::Aborted => Err(ToolError::internal("library scan aborted")),
    }
}

/// `library_rescan`.
pub fn library_rescan(session: &Session) -> ToolResult<ToolOutput> {
    let ws = session.workspace()?;
    let scan = rescan(ws)?;
    let libraries = ws.library_db().all(ElementKind::Library, None, None)?.len();
    let output = ToolOutput::new(
        format!(
            "Scanned {libraries} libraries with {} elements; {} skipped.",
            scan.element_count,
            scan.skipped.len()
        ),
        json!({
            "library_count": libraries,
            "element_count": scan.element_count,
            "skipped": scan.skipped_json(),
        }),
    )?;
    Ok(match scan.warning() {
        Some(warning) => output.partial().warn(warning),
        None => output,
    })
}

/// What `library_install` needs from the session (taken before the async
/// download, so the session lock is not held while downloading).
#[derive(Debug, Clone)]
pub struct InstallTarget {
    /// API server URL.
    pub api_url: String,
    /// `<workspace>/data/libraries/remote`.
    pub remote_dir: FilePath,
    /// Installed library directories by UUID.
    pub existing: HashMap<Uuid, HashSet<FilePath>>,
    /// Which download each library of this workspace came from.
    pub sources: LibrarySources,
}

/// Downloads by library: the checksum of the archive, or its URL. The
/// version of a library does not tell, since many are updated without a
/// new one.
pub type LibrarySources = BTreeMap<Uuid, String>;

fn library_source(library: &foilfern_network::Library) -> Option<String> {
    if library.download_sha256.is_empty() {
        library.download_url.as_ref().map(ToString::to_string)
    } else {
        Some(library.download_sha256.clone())
    }
}

/// Settled requests, including installations that succeeded independently.
#[derive(Debug)]
pub struct InstallBatch {
    remote_dir: FilePath,
    /// Libraries which are installed from the same download already.
    current: Vec<Value>,
    sources: LibrarySources,
    available: Vec<Value>,
    installed: Vec<foilfern_network::InstalledLibrary>,
    requests: Vec<Value>,
    failures: Vec<Value>,
    dependency_failures: Vec<Value>,
}

/// Prepares `library_install`.
pub fn install_target(session: &Session) -> ToolResult<InstallTarget> {
    let ws = session.workspace()?;
    let api_url = ws
        .settings()
        .api_endpoints
        .get()
        .iter()
        .find(|e| e.use_for_libraries)
        .map(|e| e.url.clone())
        .unwrap_or_else(|| foilfern_core::workspace::OFFICIAL_API_URL.to_owned());
    Ok(InstallTarget {
        api_url,
        remote_dir: ws.remote_libraries_path(),
        existing: foilfern_network::installed_library_dirs(ws.library_db())?,
        // Without the record everything is downloaded once more.
        sources: file_utils::read_file(&sources_path(ws))
            .ok()
            .and_then(|content| serde_json::from_slice(&content).ok())
            .unwrap_or_default(),
    })
}

fn sources_path(ws: &Workspace) -> FilePath {
    ws.data_path().path_to("cache/library-downloads.json")
}

/// Downloads and installs libraries (async part of `library_install`).
/// Returns the available libraries (JSON) and the installed ones.
pub async fn install_download(
    target: &InstallTarget,
    queries: &[String],
) -> ToolResult<InstallBatch> {
    use foilfern_network::{ApiEndpoint, ClientInfo, NetworkAccessManager, Url};
    let url = Url::parse(&target.api_url)
        .map_err(|e| ToolError::invalid(format!("invalid API URL {}: {e}", target.api_url)))?;
    let nam = NetworkAccessManager::new(ClientInfo {
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        git_revision: String::new(),
        file_format_version: foilfern_core::application::file_format_version(),
        locale: "en_US".to_owned(),
    })?;
    let endpoint = ApiEndpoint::new(url);
    let available = foilfern_network::fetch_library_list(&nam, &endpoint).await?;
    let list: Vec<Value> = available
        .iter()
        .map(|l| {
            json!({
                "uuid": l.uuid,
                "name": l.name,
                "description": l.description,
                "version": l.version.to_string(),
                "recommended": l.recommended,
            })
        })
        .collect();
    let mut batch = InstallBatch {
        remote_dir: target.remote_dir.clone(),
        current: Vec::new(),
        sources: target.sources.clone(),
        available: list,
        installed: Vec::new(),
        requests: Vec::new(),
        failures: Vec::new(),
        dependency_failures: Vec::new(),
    };
    let mut wanted = HashSet::new();
    let mut resolved = Vec::new();
    for (index, query) in queries.iter().enumerate() {
        match foilfern_network::select_libraries(&available, &[query], true) {
            Ok(libraries) => {
                let mut required = HashSet::new();
                for library in libraries {
                    wanted.insert(library.uuid);
                    required.insert(library.uuid);
                    required.extend(library.dependencies.iter().copied());
                }
                batch.requests.push(json!({"query":query}));
                resolved.push((index, required));
            }
            Err(error) => {
                let failure = json!({"query":query,"kind":"not_found","message":error.to_string()});
                batch
                    .requests
                    .push(json!({"query":query,"outcome":"failed","error":failure}));
                batch.failures.push(failure);
            }
        }
    }
    let (current, selected): (Vec<_>, Vec<_>) = available
        .iter()
        .filter(|library| wanted.contains(&library.uuid))
        .partition(|library| {
            target.existing.contains_key(&library.uuid)
                && library_source(library)
                    .is_some_and(|source| target.sources.get(&library.uuid) == Some(&source))
        });
    batch.current = current
        .iter()
        .map(|l| json!({"uuid":l.uuid,"name":l.name,"version":l.version.to_string()}))
        .collect();
    // Downloads take minutes and return nothing until done. Say so on
    // stderr, which a command-line caller sees while it waits.
    let started = std::time::Instant::now();
    if !selected.is_empty() {
        let names: Vec<&str> = selected.iter().map(|l| l.name.as_str()).collect();
        eprintln!(
            "foilfern-mcp: library_install: downloading {} librar{} ({}); large libraries take a few minutes.",
            names.len(),
            if names.len() == 1 { "y" } else { "ies" },
            names.join(", ")
        );
    }
    let results = foilfern_network::install_libraries_report(
        &nam,
        &selected,
        &target.remote_dir,
        &target.existing,
    )
    .await;
    if !selected.is_empty() {
        eprintln!(
            "foilfern-mcp: library_install: downloads finished in {:.0} s; indexing.",
            started.elapsed().as_secs_f64()
        );
    }
    let mut failed = HashSet::new();
    for (library, result) in selected.iter().zip(results) {
        match result {
            Ok(installed) => {
                batch.installed.push(installed);
                if let Some(source) = library_source(library) {
                    batch.sources.insert(library.uuid, source);
                }
            }
            Err(error) => {
                failed.insert(library.uuid);
                batch.failures.push(json!({"uuid":library.uuid,"name":library.name,"kind":"network","message":error.to_string()}));
            }
        }
    }
    for library in current.into_iter().chain(selected) {
        for dependency in &library.dependencies {
            let missing = !available.iter().any(|l| l.uuid == *dependency)
                && !target.existing.contains_key(dependency);
            if failed.contains(dependency) || missing {
                batch.dependency_failures.push(json!({"library":library.uuid,"dependency":dependency,"reason":if missing {"unavailable"} else {"install_failed"}}));
            }
        }
    }
    for (index, required) in resolved {
        let mut unsuccessful = required
            .iter()
            .filter(|uuid| {
                failed.contains(uuid)
                    || (!wanted.contains(uuid) && !target.existing.contains_key(uuid))
            })
            .copied()
            .collect::<Vec<_>>();
        unsuccessful.sort();
        let mut libraries = required.into_iter().collect::<Vec<_>>();
        libraries.sort();
        let outcome = if unsuccessful.is_empty() {
            "complete"
        } else if unsuccessful.len() == libraries.len() {
            "failed"
        } else {
            "partial"
        };
        let request = batch
            .requests
            .get_mut(index)
            .ok_or_else(|| ToolError::internal("Library request report index disappeared."))?;
        *request = json!({"query":queries[index],"outcome":outcome,"libraries":libraries,"failed_libraries":unsuccessful});
    }
    Ok(batch)
}

// Reuse the catalog obtained by library_install. Empty searches must
// stay offline even after the workspace is reopened.
fn catalog_path(ws: &Workspace) -> FilePath {
    ws.data_path().path_to("cache/installable-libraries.json")
}

fn library_hints(ws: &Workspace, query: &str) -> Vec<Value> {
    let file = catalog_path(ws);
    if !std::fs::metadata(file.as_path()).is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024) {
        return vec![];
    }
    let Some(entries) = foilfern_core::fileio::file_utils::read_file(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok())
    else {
        return vec![];
    };
    let Ok(installed) = foilfern_network::installed_library_dirs(ws.library_db()) else {
        return vec![];
    };
    let lower = query.to_lowercase();
    let mut terms = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() >= 3)
        .collect::<BTreeSet<_>>();
    if terms
        .iter()
        .any(|s| matches!(*s, "usb" | "header" | "socket" | "jack" | "connector"))
    {
        terms.insert("connector");
    }
    if terms
        .iter()
        .any(|s| matches!(*s, "push" | "button" | "pushbutton" | "switch"))
    {
        terms.insert("switch");
    }
    let mut ranked = entries
        .into_iter()
        .filter_map(|row| {
            let id = row["uuid"].as_str()?.parse::<Uuid>().ok()?;
            if installed.contains_key(&id) {
                return None;
            }
            let name = row["name"].as_str()?;
            let text = format!("{name} {}", row["description"].as_str().unwrap_or_default())
                .to_lowercase();
            let rank = terms.iter().filter(|s| text.contains(**s)).count();
            // A term in the library name (LibrePCB Connectors for "header")
            // beats one in a vendor's description; official libraries break
            // the remaining ties before the name.
            let lower_name = name.to_lowercase();
            let in_name = terms.iter().filter(|s| lower_name.contains(**s)).count();
            let official = lower_name.starts_with("librepcb");
            (rank > 0).then(|| {
                (
                    (
                        std::cmp::Reverse(rank),
                        std::cmp::Reverse(in_name),
                        !official,
                    ),
                    name.to_owned(),
                    id,
                )
            })
        })
        .collect::<Vec<_>>();
    ranked.sort();
    ranked
        .into_iter()
        .take(3)
        .map(|(_, name, id)| json!({"uuid":id,"name":name}))
        .collect()
}

/// Finishes `library_install` (rescan, blocking).
pub fn install_finish(session: &Session, batch: InstallBatch) -> ToolResult<ToolOutput> {
    let ws = session.workspace()?;
    if ws.remote_libraries_path() != batch.remote_dir {
        return Err(ToolError::new(
            ErrorKind::Conflict,
            "Workspace changed during library installation; downloads remain in the original workspace.",
        ));
    }
    if let Ok(bytes) = serde_json::to_vec(&batch.available)
        && bytes.len() <= 4 * 1024 * 1024
    {
        // A best-effort hint cache must not invalidate an installation.
        let _ = foilfern_core::fileio::file_utils::write_file(&catalog_path(ws), &bytes);
    }
    if batch.requests.is_empty() {
        return ToolOutput::new(
            format!(
                "{} libraries available for installation.",
                batch.available.len()
            ),
            json!({ "available": batch.available, "installed": [] }),
        );
    }
    if !batch.installed.is_empty()
        && let Ok(bytes) = serde_json::to_vec(&batch.sources)
    {
        // Without this record the next call downloads the libraries again.
        let _ = file_utils::write_file(&sources_path(ws), &bytes);
    }
    let scan = rescan(ws)?;
    let count = scan.element_count;
    let installed: Vec<Value> = batch
        .installed
        .iter()
        .map(|l| {
            json!({
                "uuid": l.uuid,
                "name": l.name,
                "version": l.version.to_string(),
                "directory": l.directory.to_native(),
                // "zip" (download) or "git" (repository clone after a
                // failed download).
                "method": l.method.as_str(),
            })
        })
        .collect();
    let partial = !batch.failures.is_empty() || !batch.dependency_failures.is_empty();
    let output = ToolOutput::new(
        format!(
            "{} libraries installed, {} up to date already; {} failures; {} dependency failures; the index has {count} elements.",
            installed.len(),
            batch.current.len(),
            batch.failures.len(),
            batch.dependency_failures.len()
        ),
        json!({"installed":installed,"up_to_date":batch.current,"requests":batch.requests,"failures":batch.failures,"dependency_failures":batch.dependency_failures,"element_count":count,"skipped":scan.skipped_json()}),
    )?;
    let output = match scan.warning() {
        Some(warning) => output.partial().warn(warning),
        None if partial => output.partial(),
        None => output,
    };
    Ok(output)
}

/// `library_search`.
pub fn library_search(session: &Session, args: LibrarySearchArgs) -> ToolResult<ToolOutput> {
    if args.exact {
        return library_search_exact(session, args);
    }
    let limit = args.limit.unwrap_or(25).clamp(1, 500);
    let kinds: Vec<ElementKind> = match args.kind {
        Some(k) => vec![k.into()],
        None => vec![
            ElementKind::Component,
            ElementKind::Device,
            ElementKind::Package,
            ElementKind::Symbol,
        ],
    };
    let mut results = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(ws) = &session.workspace {
        let db = ws.library_db();
        let mut query = SearchQuery {
            keyword: args.query.clone(),
            kinds: kinds.clone(),
            include_parts: true,
            locale_order: locale_order(ws),
            limit: Some(limit),
        };
        // First pass: upstream semantics (the whole string), exact names
        // first.
        let mut summaries = db.search(&query)?;
        let needle = args.query.trim().to_lowercase();
        summaries.sort_by_key(|s| {
            let name = s.name.to_lowercase();
            if name == needle {
                0
            } else if name.contains(&needle) {
                1
            } else {
                2
            }
        });
        let mut matches: Vec<(&str, _)> = summaries.into_iter().map(|s| ("whole", s)).collect();
        // Second pass: all words of a multi-word query ("resistor 0805").
        if matches.len() < limit {
            query.limit = None;
            let whole: HashSet<(ElementKind, Uuid)> =
                matches.iter().map(|(_, s)| (s.kind, s.uuid)).collect();
            let more = db.search_all_tokens(&SearchQuery {
                limit: Some(limit + whole.len()),
                ..query
            })?;
            matches.extend(
                more.into_iter()
                    .filter(|s| !whole.contains(&(s.kind, s.uuid)))
                    .map(|s| ("all_words", s)),
            );
            matches.truncate(limit);
        }
        for (how, s) in matches {
            seen.insert((s.kind, s.uuid));
            let mut o = json!({
                "kind": s.kind,
                "uuid": s.uuid,
                "name": s.name,
                "description": first_line(&s.description),
                "keywords": s.keywords,
                "version": s.version.to_string(),
                "deprecated": s.deprecated,
                "source": "workspace",
                "match": how,
            });
            if let Some(dev) = s.device {
                o["component"] = element_ref(db, ElementKind::Component, dev.component_uuid, ws);
                o["package"] = element_ref(db, ElementKind::Package, dev.package_uuid, ws);
            }
            results.push(o);
        }
    }
    // Project library.
    if let Some(open) = &session.project {
        let lib = open.project().library();
        let needle = args.query.trim().to_lowercase();
        let tokens: Vec<&str> = needle.split_whitespace().collect();
        let matches = |uuid: &Uuid, name: &str, description: &str| {
            let text = format!("{name}\n{description}").to_lowercase();
            needle.is_empty()
                || name.to_lowercase().contains(&needle)
                || tokens.iter().all(|t| text.contains(t))
                || uuid.to_string() == needle
        };
        let mut push = |kind: ElementKind, uuid: Uuid, name: &str, description: &str| {
            if results.len() < limit
                && !seen.contains(&(kind, uuid))
                && matches(&uuid, name, description)
            {
                results.push(json!({
                    "kind": kind,
                    "uuid": uuid,
                    "name": name,
                    "description": first_line(description),
                    "source": "project",
                }));
            }
        };
        for kind in &kinds {
            match kind {
                ElementKind::Component => lib.components().values().for_each(|e| {
                    push(
                        *kind,
                        e.metadata().uuid(),
                        e.metadata().name().as_str(),
                        default_description(e),
                    )
                }),
                ElementKind::Device => lib.devices().values().for_each(|e| {
                    push(
                        *kind,
                        e.metadata().uuid(),
                        e.metadata().name().as_str(),
                        default_description(e),
                    )
                }),
                ElementKind::Package => lib.packages().values().for_each(|e| {
                    push(
                        *kind,
                        e.metadata().uuid(),
                        e.metadata().name().as_str(),
                        default_description(e),
                    )
                }),
                ElementKind::Symbol => lib.symbols().values().for_each(|e| {
                    push(
                        *kind,
                        e.metadata().uuid(),
                        e.metadata().name().as_str(),
                        default_description(e),
                    )
                }),
                _ => {}
            }
        }
    }
    let mut result = json!({"elements":results});
    let mut summary = format!("{} element(s) found for \"{}\".", results.len(), args.query);
    if results.is_empty()
        && let Some(ws) = &session.workspace
    {
        let hints = library_hints(ws, &args.query);
        if hints.is_empty() {
            summary.push_str(" Use library_install {} to list available libraries.");
        } else {
            summary.push_str(" See suggested_libraries from the cached catalog. Confirm the footprint after installing.");
            result["suggested_libraries"] = Value::Array(hints);
        }
    }
    let out = ToolOutput::new(summary, result)?;
    let out = out.warnings(package_size_warnings(&args.query));
    Ok(if session.workspace.is_none() {
        out.warn("No workspace is open: only the project library was searched.")
    } else {
        out
    })
}

fn library_search_exact(session: &Session, args: LibrarySearchArgs) -> ToolResult<ToolOutput> {
    let needle = args.query.trim().to_lowercase();
    if needle.is_empty() {
        return Err(ToolError::invalid("Exact library query must not be empty."));
    }
    let kinds: Vec<ElementKind> = args.kind.map(|kind| vec![kind.into()]).unwrap_or_else(|| {
        vec![
            ElementKind::Component,
            ElementKind::Device,
            ElementKind::Package,
            ElementKind::Symbol,
        ]
    });
    let mut candidates = BTreeMap::new();
    if let Some(ws) = &session.workspace {
        for item in ws.library_db().search(&SearchQuery {
            keyword: args.query.trim().to_owned(),
            kinds: kinds.clone(),
            include_parts: true,
            locale_order: locale_order(ws),
            limit: None,
        })? {
            candidates.insert((item.kind, item.uuid), item.name.to_lowercase() == needle);
        }
    }
    if let Some(open) = &session.project {
        let library = open.project().library();
        let mut insert = |kind, uuid, name: &str| {
            if kinds.contains(&kind) {
                candidates.insert((kind, uuid), name.to_lowercase() == needle);
            }
        };
        for item in library.components().values() {
            insert(
                ElementKind::Component,
                item.metadata().uuid(),
                item.metadata().name().as_str(),
            );
        }
        for item in library.devices().values() {
            insert(
                ElementKind::Device,
                item.metadata().uuid(),
                item.metadata().name().as_str(),
            );
        }
        for item in library.packages().values() {
            insert(
                ElementKind::Package,
                item.metadata().uuid(),
                item.metadata().name().as_str(),
            );
        }
        for item in library.symbols().values() {
            insert(
                ElementKind::Symbol,
                item.metadata().uuid(),
                item.metadata().name().as_str(),
            );
        }
    }
    let mut matches = Vec::new();
    for ((kind, uuid), name_matches) in candidates {
        let kind = match kind {
            ElementKind::Component => LibKind::Component,
            ElementKind::Device => LibKind::Device,
            ElementKind::Package => LibKind::Package,
            ElementKind::Symbol => LibKind::Symbol,
            _ => continue,
        };
        let mut detail = element(session, uuid, Some(kind))?.result;
        let parts: Vec<_> = detail["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| {
                part["mpn"]
                    .as_str()
                    .is_some_and(|mpn| mpn.to_lowercase() == needle)
            })
            .cloned()
            .collect();
        if name_matches || uuid.to_string() == needle || !parts.is_empty() {
            detail["match"] = json!("exact");
            if !parts.is_empty() {
                detail["matched_parts"] = json!(parts);
            }
            matches.push(detail);
        }
    }
    match matches.len() {
        0 => {
            return Err(ToolError::not_found(format!(
                "No exact library name, MPN or UUID matches {:?}.",
                args.query
            )));
        }
        1 => {}
        count => {
            let choices: Vec<_> = matches
                .iter()
                .take(12)
                .map(|m| json!({"kind":m["kind"],"uuid":m["uuid"],"name":m["name"]}))
                .collect();
            return Err(ToolError::new(
                ErrorKind::Conflict,
                format!(
                    "{count} exact library matches for {:?}; select a kind or UUID. Candidates: {}",
                    args.query,
                    json!(choices)
                ),
            ));
        }
    }
    ToolOutput::new(
        format!("Resolved one exact library element for {:?}.", args.query),
        json!({"elements":matches}),
    )
    .map(|out| out.warnings(package_size_warnings(&args.query)))
}

// These codes are used in both imperial and metric chip-size conventions.
// Search labels are textual evidence only; never infer physical dimensions
// from a match or silently pick a unit system for the caller.
fn package_size_warnings(query: &str) -> Vec<String> {
    let codes: BTreeSet<_> = query
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| matches!(*token, "0201" | "0402" | "0603"))
        .collect();
    codes.into_iter().map(|code| format!(
        "Package size code {code} is ambiguous between imperial and metric conventions. \
         For example, imperial 0603 is metric 1608 (about 1.6 x 0.8 mm), while metric \
         0603 is imperial 0201 (about 0.6 x 0.3 mm). Search match labels describe text \
         matching only. Inspect the package dimensions with library_element before selecting a device."
    )).collect()
}

fn default_description<E: LibraryBaseElement>(e: &E) -> &str {
    e.metadata().descriptions().default_value()
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn element_ref(db: &LibraryDb, kind: ElementKind, uuid: Uuid, ws: &Workspace) -> Value {
    let name = db
        .element_summary(kind, uuid, &locale_order(ws))
        .ok()
        .flatten()
        .map(|s| s.name);
    json!({ "uuid": uuid, "name": name })
}

/// A library element loaded from the workspace or the project library.
pub(crate) enum Loaded<'a, T> {
    Owned(T),
    Borrowed(&'a T),
}

impl<T> std::ops::Deref for Loaded<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self {
            Loaded::Owned(t) => t,
            Loaded::Borrowed(t) => t,
        }
    }
}

/// Element lookup in the workspace library database and the project
/// library.
pub struct ElementSource<'a> {
    project: Option<&'a ProjectLibrary>,
    workspace: Option<&'a Workspace>,
}

impl<'a> ElementSource<'a> {
    /// Creates a lookup over the session's workspace and project.
    pub fn new(session: &'a Session) -> Self {
        Self {
            project: session
                .project
                .as_ref()
                .map(|open| open.project().library()),
            workspace: session.workspace.as_deref(),
        }
    }

    pub(crate) fn for_project(
        project: &'a ProjectLibrary,
        workspace: Option<&'a Workspace>,
    ) -> Self {
        Self {
            project: Some(project),
            workspace,
        }
    }

    fn workspace_dir(&self, kind: ElementKind, uuid: Uuid) -> ToolResult<Option<FilePath>> {
        match self.workspace {
            Some(ws) => Ok(ws.library_db().element_dir(kind, uuid)?),
            None => Ok(None),
        }
    }

    fn open<E: LibraryBaseElement>(dir: &FilePath) -> ToolResult<E> {
        let fs = TransactionalFileSystem::open_ro(dir)?;
        Ok(E::open(TransactionalDirectory::new(Arc::new(fs), ""))?)
    }

    fn load<E: LibraryBaseElement>(
        &self,
        kind: ElementKind,
        uuid: Uuid,
        project: impl Fn(&'a ProjectLibrary) -> Option<&'a E>,
    ) -> ToolResult<Option<(Loaded<'a, E>, &'static str)>> {
        if let Some(e) = self.project.and_then(project) {
            return Ok(Some((Loaded::Borrowed(e), "project")));
        }
        match self.workspace_dir(kind, uuid)? {
            Some(dir) => {
                let element: E = Self::open(&dir)?;
                if element.metadata().uuid() != uuid {
                    return Err(ToolError::invalid(format!(
                        "The library element in {} has UUID {} instead of {uuid}.",
                        dir.to_native(),
                        element.metadata().uuid()
                    )));
                }
                Ok(Some((Loaded::Owned(element), "workspace")))
            }
            None => Ok(None),
        }
    }

    pub(crate) fn component(
        &self,
        uuid: Uuid,
    ) -> ToolResult<Option<(Loaded<'a, Component>, &'static str)>> {
        self.load(ElementKind::Component, uuid, move |l| l.component(&uuid))
    }
    pub(crate) fn device(
        &self,
        uuid: Uuid,
    ) -> ToolResult<Option<(Loaded<'a, Device>, &'static str)>> {
        self.load(ElementKind::Device, uuid, move |l| l.device(&uuid))
    }
    pub(crate) fn package(
        &self,
        uuid: Uuid,
    ) -> ToolResult<Option<(Loaded<'a, Package>, &'static str)>> {
        self.load(ElementKind::Package, uuid, move |l| l.package(&uuid))
    }
    pub(crate) fn symbol(
        &self,
        uuid: Uuid,
    ) -> ToolResult<Option<(Loaded<'a, Symbol>, &'static str)>> {
        self.load(ElementKind::Symbol, uuid, move |l| l.symbol(&uuid))
    }

    /// Name of an element (for references), if it can be found.
    fn name(&self, kind: ElementKind, uuid: Uuid) -> Option<String> {
        if let Some(lib) = self.project {
            let name = match kind {
                ElementKind::Component => lib
                    .component(&uuid)
                    .map(|e| e.metadata().name().as_str().to_owned()),
                ElementKind::Device => lib
                    .device(&uuid)
                    .map(|e| e.metadata().name().as_str().to_owned()),
                ElementKind::Package => lib
                    .package(&uuid)
                    .map(|e| e.metadata().name().as_str().to_owned()),
                ElementKind::Symbol => lib
                    .symbol(&uuid)
                    .map(|e| e.metadata().name().as_str().to_owned()),
                _ => None,
            };
            if name.is_some() {
                return name;
            }
        }
        let ws = self.workspace?;
        ws.library_db()
            .element_summary(kind, uuid, &locale_order(ws))
            .ok()
            .flatten()
            .map(|s| s.name)
    }
}

/// `library_element`.
/// Imported elements can carry long attribution notices in every
/// description. The library files keep them; responses show the start.
const DESCRIPTION_PREVIEW_CHARS: usize = 400;

fn shorten_descriptions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let long = map
                .get("description")
                .and_then(Value::as_str)
                .map(|text| text.chars().count())
                .filter(|&n| n > DESCRIPTION_PREVIEW_CHARS);
            if let Some(chars) = long {
                let text = map["description"].as_str().unwrap_or_default();
                let preview: String = text.chars().take(DESCRIPTION_PREVIEW_CHARS).collect();
                map.insert("description".into(), json!(format!("{preview}...")));
                map.insert("description_truncated".into(), json!(true));
                map.insert("description_chars".into(), json!(chars));
            }
            for (key, child) in map.iter_mut() {
                if key != "description" {
                    shorten_descriptions(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(shorten_descriptions),
        _ => {}
    }
}

pub fn library_element(session: &Session, args: LibraryElementArgs) -> ToolResult<ToolOutput> {
    let full = args.full_description;
    let mut out = library_element_full(session, args)?;
    if !full {
        shorten_descriptions(&mut out.result);
    }
    Ok(out)
}

fn library_element_full(session: &Session, args: LibraryElementArgs) -> ToolResult<ToolOutput> {
    let names = match (args.uuid, args.uuids) {
        (Some(id), None) => return element(session, required_uuid(&id, "element")?, args.kind),
        (None, Some(ids)) if (1..=64).contains(&ids.len()) => ids,
        _ => return Err(ToolError::invalid("Supply uuid or 1 to 64 uuids.")),
    };
    let mut ids = Vec::with_capacity(names.len());
    for name in names {
        let uuid = required_uuid(&name, "element")?;
        if ids.contains(&uuid) {
            return Err(ToolError::invalid(format!("Duplicate element {uuid}.")));
        }
        ids.push(uuid);
    }
    let mut failed = 0;
    let mut elements = Vec::with_capacity(ids.len());
    for uuid in ids {
        match element(session, uuid, args.kind) {
            Ok(out) => elements.push(out.result),
            Err(error) => {
                failed += 1;
                elements.push(json!({"uuid": uuid, "error": {
                    "kind": error.kind, "message": error.message
                }}));
            }
        }
    }
    let found = elements.len() - failed;
    let out = ToolOutput::new(
        format!("Read {found} library elements. {failed} failed."),
        json!({"elements": elements, "found": found, "failed": failed}),
    )?;
    Ok(if failed == 0 { out } else { out.partial() })
}

fn element(session: &Session, uuid: Uuid, kind: Option<LibKind>) -> ToolResult<ToolOutput> {
    let src = ElementSource::new(session);
    let kinds: Vec<LibKind> = match kind {
        Some(k) => vec![k],
        None => vec![
            LibKind::Component,
            LibKind::Device,
            LibKind::Package,
            LibKind::Symbol,
        ],
    };
    for kind in kinds {
        let detail = match kind {
            LibKind::Component => src
                .component(uuid)?
                .map(|(c, s)| component_detail(&src, &c, s)),
            LibKind::Device => src.device(uuid)?.map(|(d, s)| device_detail(&src, &d, s)),
            LibKind::Package => src.package(uuid)?.map(|(p, s)| {
                let mut v = element_header(&*p, "package", s);
                v["assembly_type"] = json!(p.assembly_type().to_str());
                v["pads"] = json!(
                    p.pads()
                        .iter()
                        .map(|pad| {
                            let mut o = default_pad_geometry(&p, pad.uuid());
                            o["uuid"] = json!(pad.uuid());
                            o["name"] = json!(pad.name().as_str());
                            o
                        })
                        .collect::<Vec<_>>()
                );
                v["footprints"] = footprints(&p);
                Ok(v)
            }),
            LibKind::Symbol => src.symbol(uuid)?.map(|(sym, s)| {
                let mut v = element_header(&*sym, "symbol", s);
                v["pins"] = symbol_pins(&sym);
                Ok(v)
            }),
        };
        if let Some(detail) = detail {
            let detail = detail?;
            let summary = format!(
                "{} \"{}\" ({uuid}).",
                detail["kind"].as_str().unwrap_or_default(),
                detail["name"].as_str().unwrap_or_default()
            );
            return ToolOutput::new(summary, detail);
        }
    }
    Err(ToolError::new(
        ErrorKind::NotFound,
        format!(
            "No library element with the UUID {uuid} found{}.",
            if session.workspace.is_none() {
                " (no workspace open: only the project library was searched)"
            } else {
                ""
            }
        ),
    ))
}

fn element_header<E: LibraryBaseElement>(e: &E, kind: &str, source: &str) -> Value {
    let md = e.metadata();
    json!({
        "kind": kind,
        "uuid": md.uuid(),
        "name": md.name().as_str(),
        "description": md.descriptions().default_value(),
        "keywords": md.keywords().default_value(),
        "version": md.version().to_string(),
        "author": md.author(),
        "deprecated": md.is_deprecated(),
        "source": source,
    })
}

fn symbol_pins(sym: &Symbol) -> Value {
    Value::Array(
        sym.pins()
            .iter()
            .map(|p| {
                json!({
                    "uuid": p.uuid(),
                    "name": p.name().as_str(),
                    "position": views::point(p.position()),
                    "rotation": deg(p.rotation()),
                    "length": mm(p.length()),
                })
            })
            .collect(),
    )
}

/// Bounds of actual copper lands in footprint coordinates, before
/// placement. Exclude courtyard, documentation, paste graphics and holes.
fn pad_bbox(fp: &foilfern_core::library::pkg::Footprint) -> Option<Value> {
    use foilfern_core::types::Point;
    let mut outlines = vec![];
    for land in fp.pads().iter() {
        let pad = land.pad();
        for path in pad.geometry().to_outlines().ok()? {
            outlines.push(
                path.rotated(pad.rotation(), Point::ORIGIN)
                    .translated(pad.position()),
            );
        }
    }
    if outlines.is_empty() {
        return None;
    }
    let rect = foilfern_core::utils::painter_path::bounding_rect_px(&outlines);
    let lo = Point::from_px(rect.left(), rect.bottom()).ok()?;
    let hi = Point::from_px(rect.right(), rect.top()).ok()?;
    let center = Point::new(
        foilfern_core::types::Length::new(lo.x.to_nm().midpoint(hi.x.to_nm())),
        foilfern_core::types::Length::new(lo.y.to_nm().midpoint(hi.y.to_nm())),
    );
    Some(
        json!({"min":views::point(lo),"max":views::point(hi),"center":views::point(center),
        "width":mm(hi.x-lo.x),"height":mm(hi.y-lo.y)}),
    )
}

/// A logical pin has no unique location when several lands share it.
fn default_pad_geometry(pkg: &Package, pad_uuid: Uuid) -> Value {
    let sites = pkg
        .footprints()
        .iter()
        .take(1)
        .flat_map(|fp| fp.pads().iter())
        .filter(|f| f.package_pad_uuid() == Some(pad_uuid))
        .collect::<Vec<_>>();
    let mut v = if let [site] = sites.as_slice() {
        let pad = site.pad();
        views::pad_geometry(pad, pad.position(), pad.rotation())
    } else {
        json!({})
    };
    v["footprint_pad_uuids"] = json!(sites.iter().map(|p| p.uuid()).collect::<Vec<_>>());
    v
}

fn footprints(pkg: &Package) -> Value {
    Value::Array(
        pkg.footprints()
            .iter()
            .map(|fp| {
                let pads: Vec<Value> = fp
                    .pads()
                    .iter()
                    .map(|fpad| {
                        let pad = fpad.pad();
                        let mut v = views::pad_geometry(pad, pad.position(), pad.rotation());
                        v["uuid"] = json!(fpad.uuid());
                        v["package_pad"]=json!(fpad.package_pad_uuid());
                        v["name"] = json!(
                            fpad.package_pad_uuid()
                                .and_then(|u| pkg.pads().by_uuid(&u))
                                .map(|p| p.name().as_str())
                        );
                        v
                    })
                    .collect();
                json!({
                    "uuid": fp.uuid(),
                    "pad_bbox":pad_bbox(fp),
                    "name": fp.names().default_value().as_str(),
                    "mask_polygons": fp.polygons().iter()
                        .filter(|p| p.layer().is_stop_mask() || p.layer().is_solder_paste())
                        .map(|p| json!({"uuid":p.uuid(),"layer":p.layer().id(),
                            "filled":p.is_filled(),"line_width":mm(p.line_width()),"path":views::path(p.path())}))
                        .collect::<Vec<_>>(),
                    "models": fp.models(),
                    "model_position": {"x":mm(fp.model_position().0),"y":mm(fp.model_position().1),"z":mm(fp.model_position().2)},
                    "model_rotation": {"x":deg(fp.model_rotation().0),"y":deg(fp.model_rotation().1),"z":deg(fp.model_rotation().2)},
                    "pads": pads,
                })
            })
            .collect(),
    )
}

fn component_detail(src: &ElementSource<'_>, c: &Component, source: &str) -> ToolResult<Value> {
    let mut v = element_header(c, "component", source);
    v["schematic_only"] = json!(c.schematic_only());
    v["default_value"] = json!(c.default_value());
    v["prefix"] = json!(c.prefixes().default_value().as_str());
    v["attributes"] = views::attributes(c.attributes());
    v["signals"] = Value::Array(
        c.signals()
            .iter()
            .map(|s| {
                json!({
                    "uuid": s.uuid(),
                    "name": s.name().as_str(),
                    "role": s.role().to_str(),
                    "required": s.is_required(),
                    "forced_net_name": (!s.forced_net_name().is_empty()).then(|| s.forced_net_name()),
                })
            })
            .collect(),
    );
    views::component_electrical(c, &mut v);
    let mut variants = Vec::new();
    for var in c.symbol_variants().iter() {
        let mut gates = Vec::new();
        for gate in var.symbol_items().iter() {
            let symbol = src.symbol(gate.symbol_uuid()).ok().flatten();
            let pins: Vec<Value> = gate
                .pin_signal_map()
                .iter()
                .map(|m| {
                    let pin_name = symbol.as_ref().and_then(|(s, _)| {
                        s.pins()
                            .by_uuid(&m.pin_uuid())
                            .map(|p| p.name().as_str().to_owned())
                    });
                    let signal_name = m
                        .signal_uuid()
                        .and_then(|u| c.signals().by_uuid(&u))
                        .map(|s| s.name().as_str().to_owned());
                    json!({
                        "pin": m.pin_uuid(),
                        "pin_name": pin_name,
                        "display": m.display_type().to_str(),
                        "signal": m.signal_uuid(),
                        "signal_name": signal_name,
                    })
                })
                .collect();
            gates.push(json!({
                "uuid": gate.uuid(),
                "symbol": {
                    "uuid": gate.symbol_uuid(),
                    "name": symbol.as_ref().map(|(s, _)| s.metadata().name().as_str().to_owned()),
                },
                "suffix": gate.suffix().as_str(),
                "position": views::point(gate.symbol_position()),
                "rotation": deg(gate.symbol_rotation()),
                "required": gate.is_required(),
                "pins": pins,
            }));
        }
        variants.push(json!({
            "uuid": var.uuid(),
            "name": var.name().as_str(),
            "norm": var.norm(),
            "gates": gates,
        }));
    }
    v["symbol_variants"] = Value::Array(variants);
    // Devices implementing this component.
    let mut devices = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(lib) = src.project {
        for d in lib.devices_of_component(&c.metadata().uuid()) {
            seen.insert(d.metadata().uuid());
            devices.push(json!({ "uuid": d.metadata().uuid(), "name": d.metadata().name().as_str(), "source": "project" }));
        }
    }
    if let Some(ws) = src.workspace {
        for uuid in ws.library_db().component_devices(c.metadata().uuid())? {
            if seen.insert(uuid) {
                devices.push(json!({
                    "uuid": uuid,
                    "name": src.name(ElementKind::Device, uuid),
                    "source": "workspace",
                }));
            }
        }
    }
    v["devices"] = Value::Array(devices);
    Ok(v)
}

/// Details of an acquired workspace device, independent of an older project
/// library copy with the same UUID. Acquisition never updates that project copy.
pub(crate) fn workspace_device_details(
    ws: &Workspace,
    device: &Device,
) -> ToolResult<(Value, Value)> {
    let src = ElementSource {
        project: None,
        workspace: Some(ws),
    };
    let (component, source) = src
        .component(device.component_uuid())?
        .ok_or_else(|| ToolError::not_found("Acquired component missing from workspace."))?;
    Ok((
        device_detail(&src, device, "workspace")?,
        component_detail(&src, &component, source)?,
    ))
}

fn device_detail(src: &ElementSource<'_>, d: &Device, source: &str) -> ToolResult<Value> {
    let mut v = element_header(d, "device", source);
    let component = src.component(d.component_uuid())?;
    let package = src.package(d.package_uuid())?;
    if let Some(url) = super::docs::resource(d).or_else(|| {
        component
            .as_ref()
            .and_then(|(c, _)| super::docs::resource(&**c))
    }) {
        v["datasheet_url"] = json!(url);
    }
    v["component"] = json!({
        "uuid": d.component_uuid(),
        "name": component.as_ref().map(|(c, _)| c.metadata().name().as_str().to_owned()),
    });
    v["package"] = json!({
        "uuid": d.package_uuid(),
        "name": package.as_ref().map(|(p, _)| p.metadata().name().as_str().to_owned()),
    });
    v["attributes"] = views::attributes(d.attributes());
    v["parts"] = Value::Array(
        d.parts()
            .iter()
            .map(|p| {
                json!({
                    "mpn": p.mpn().as_str(),
                    "manufacturer": p.manufacturer().as_str(),
                    "attributes": views::attributes(p.attributes()),
                })
            })
            .collect(),
    );
    v["pads"] = Value::Array(
        d.pad_signal_map()
            .iter()
            .map(|m| {
                let pad_name = package.as_ref().and_then(|(p, _)| {
                    p.pads()
                        .by_uuid(&m.pad_uuid())
                        .map(|p| p.name().as_str().to_owned())
                });
                let signal_name = m.signal_uuid().and_then(|u| {
                    component.as_ref().and_then(|(c, _)| {
                        c.signals()
                            .by_uuid(&u)
                            .map(|s| s.name().as_str().to_owned())
                    })
                });
                // Geometry of the default footprint (all footprints are
                // listed under `footprints`).
                let mut o = package
                    .as_ref()
                    .map(|(p, _)| default_pad_geometry(p, m.pad_uuid()))
                    .unwrap_or_else(|| json!({}));
                for (key, value) in [
                    ("pad", json!(m.pad_uuid())),
                    ("pad_name", json!(pad_name)),
                    ("signal", json!(m.signal_uuid())),
                    ("signal_name", json!(signal_name)),
                    ("optional", json!(m.is_optional())),
                ] {
                    o[key] = value;
                }
                o
            })
            .collect(),
    );
    if let Some((p, _)) = &package {
        let signals = v["pads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|pin| {
                Some((
                    pin["pad"].as_str()?,
                    (pin["signal"].clone(), pin["signal_name"].clone()),
                ))
            })
            .collect::<BTreeMap<_, _>>();
        let mut physical = footprints(p);
        for footprint in physical.as_array_mut().into_iter().flatten() {
            for land in footprint["pads"].as_array_mut().into_iter().flatten() {
                if let Some((id, name)) =
                    land["package_pad"].as_str().and_then(|id| signals.get(id))
                {
                    land["signal"] = id.clone();
                    land["signal_name"] = name.clone();
                }
            }
        }
        if let Some(first) = physical.as_array().and_then(|v| v.first()) {
            v["pad_bbox"] = first["pad_bbox"].clone();
            v["origin_to_pad_bbox_center"] = first["pad_bbox"]["center"].clone();
            v["physical_pad_count"] = json!(first["pads"].as_array().map(Vec::len));
        }
        v["footprints"] = physical;
        v["models"] = json!(
            p.models()
                .iter()
                .map(|model| json!({
                    "uuid":model.uuid(), "name":model.name().as_str(), "file":model.file_name(),
                    "available":p.directory().file_exists(&model.file_name()),
                }))
                .collect::<Vec<_>>()
        );
    }
    Ok(v)
}

#[cfg(test)]
mod description_tests {
    use super::*;

    #[test]
    fn long_descriptions_are_shortened_and_short_ones_kept() {
        let notice = "Imported. ".repeat(60);
        let mut value = json!({"description": notice, "component": {"description": "short"}});
        shorten_descriptions(&mut value);
        assert_eq!(value["description_truncated"], true);
        assert_eq!(value["description_chars"], notice.chars().count());
        assert!(value["description"].as_str().unwrap().chars().count() <= 403);
        assert_eq!(value["component"]["description"], "short");
        assert!(value["component"].get("description_truncated").is_none());
    }
}
