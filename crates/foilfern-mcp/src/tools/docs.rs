//! Project documentation lives beside the native project, outside its undo
//! history. Capture the selected project and library resources under the
//! session lock. All filesystem, network and OCR work runs after releasing it.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::{Path, PathBuf},
    sync::Arc,
};

use foilfern_core::library::{LibraryBaseElement, LibraryElement};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ErrorKind, Session, ToolError, ToolOutput, ToolResult};

mod catalog;
mod extract;
mod query;
mod store;
mod sync;
mod transfer;
pub mod validate;
use catalog::Index;
pub use query::Query;

/// The largest local extraction budget of one call, in pages.
pub const MAX_EXTRACT_PAGES: u32 = extract::MAX_PAGES;

/// Local programs behind datasheet extraction and OCR, for `server_info`.
/// Only the search path and environment are read; nothing is executed.
pub fn host_tools() -> Value {
    let program = |name: &std::ffi::OsStr| {
        which::which(name)
            .ok()
            .map(|path| path.display().to_string())
    };
    let pdftotext = program("pdftotext".as_ref());
    let pdftoppm = program("pdftoppm".as_ref());
    let ocr_pages = transfer::budget(None);
    let ocr_key = transfer::has_key();
    let ocr_path = program(&transfer::program());
    json!({
        "pdf_extraction": {
            "available": pdftotext.is_some() && pdftoppm.is_some(),
            "pdftotext": pdftotext,
            "pdftoppm": pdftoppm,
            "used_by": ["docs_sync extract_missing", "parts_acquire docs \"extract\""],
            "install": "Poppler (pdftotext and pdftoppm), for example the poppler-utils package",
        },
        "ocr": {
            "available": ocr_pages > 0 && ocr_key && ocr_path.is_some(),
            "max_pages": ocr_pages,
            "api_key": ocr_key,
            "program": ocr_path,
            "used_by": ["docs_sync ocr_missing and ocr_pages", "parts_acquire docs \"ensure\""],
        },
    })
}

/// Whether this host recognizes pages (see [`transfer::budget`]).
pub(crate) fn can_recognize() -> bool {
    transfer::budget(None) > 0
}

/// The datasheet cache shared by all workspaces of the user:
/// `FOILFERN_DOCS_CACHE`, or `foilfern` in the user's cache directory. PDFs
/// and recognized pages are stored by the hash of the PDF, so a page is
/// uploaded once however many projects cite it.
pub fn user_docs_cache() -> Option<PathBuf> {
    match env::var_os("FOILFERN_DOCS_CACHE") {
        Some(dir) if dir.is_empty() => None,
        Some(dir) => Some(dir.into()),
        None => dirs::cache_dir().map(|dir| dir.join("foilfern")),
    }
}

/// A single document can cover several orderable variants. All paths are
/// relative to docs, with no parent components.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// Stable filename stem. Keep distinct revisions under distinct IDs.
    pub id: String,
    /// Exact MPNs or family names.
    #[serde(default)]
    pub parts: BTreeSet<String>,
    /// Original public HTTPS PDF, if known.
    pub url: Option<String>,
    /// Informational designation from the manufacturer.
    pub revision: Option<String>,
    /// Default datasheets/<id>/<id>.pdf.
    pub pdf: Option<String>,
    /// Default ocr/<id>.md. Existing relative image references are retained.
    pub ocr: Option<String>,
}
impl Source {
    fn pdf(&self) -> String {
        self.pdf
            .clone()
            .unwrap_or_else(|| format!("datasheets/{0}/{0}.pdf", self.id))
    }
    fn ocr(&self) -> String {
        self.ocr
            .clone()
            .unwrap_or_else(|| format!("ocr/{}.md", self.id))
    }
    fn binds(&self, part: &str) -> bool {
        self.parts.iter().any(|p| p.eq_ignore_ascii_case(part))
    }
    fn validate(&self) -> ToolResult<()> {
        if self.id.is_empty()
            || self.id.len() > 160
            || self.id.starts_with('.')
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_+.".contains(&b))
        {
            return Err(ToolError::invalid(format!(
                "Invalid document ID {:?}",
                self.id
            )));
        }
        if let Some(url) = &self.url {
            transfer::validate_url(url)?;
        }
        store::relative(&self.pdf(), "datasheets", "pdf")?;
        store::relative(&self.ocr(), "ocr", "md")?;
        Ok(())
    }
}

/// Project documentation synchronization. Omitting both catalog and
/// documents scans existing PDFs and the open project's selected parts.
#[derive(Default, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct SyncArgs {
    /// Project directory containing docs, defaults to the open .lpp's parent.
    pub directory: Option<String>,
    /// Optional project Markdown file with a table of PDF and OCR links.
    /// Limits this pass to those rows and explicit documents.
    pub catalog: Option<String>,
    /// Optional exact document bindings. Can also supply a missing URL.
    pub documents: Vec<Source>,
    /// Allow missing public HTTPS PDFs to be fetched. Local files win.
    pub download_missing: bool,
    /// Use local Poppler tools on PDFs with embedded text. Saves the original
    /// page image alongside the text. Cannot be combined with ocr_missing.
    pub extract_missing: bool,
    /// Cap new local page renders across the call (1–500, default 128).
    pub max_extract_pages: Option<u32>,
    /// Recognize pages with the installed mistral_ocr as Markdown with
    /// images, also where only the text layer is present. Documents over 150
    /// pages get their text layer for searching; pick their pages with
    /// ocr_pages. Recognized pages are cached and never uploaded again.
    pub ocr_missing: bool,
    /// Pages to recognize by document ID, such as {"rm0091":"512-530,540"}.
    /// Find them with docs_query first.
    pub ocr_pages: BTreeMap<String, String>,
    /// Additional per-call cap (cannot raise the configured host limit).
    pub max_ocr_pages: Option<u32>,
    /// Return per-document paths and status in addition to the summary.
    pub details: bool,
}

/// Paths captured from a project; no references to live model objects.
pub(crate) struct Target {
    root: PathBuf,
    /// Cache directories. All are read, the first one is written.
    caches: Vec<PathBuf>,
    parts: BTreeMap<String, Option<String>>,
    batch_only: bool,
}

impl Target {
    pub(crate) fn root_path(&self) -> &Path {
        &self.root
    }

    pub fn for_parts(mut self, parts: BTreeMap<String, Option<String>>) -> Self {
        self.parts = parts;
        self.batch_only = true;
        self
    }
}

pub(crate) fn resource(element: &impl LibraryElement) -> Option<String> {
    element
        .element_metadata()
        .resources()
        .iter()
        .find(|r| r.media_type() == "application/pdf" && r.url().starts_with("https://"))
        .map(|r| r.url().clone())
}

/// Synchronization discovers the active design's documentation. Other
/// operations only need paths and should not walk every component per part.
pub(crate) fn target(session: &Session, directory: Option<&str>) -> ToolResult<Target> {
    let mut target = lookup_target(session, directory)?;
    if directory.is_none() {
        let project = session.project()?.project();
        for instance in project.circuit().component_instances().values() {
            let component = project.library().component(&instance.lib_component());
            if component.is_some_and(|c| c.schematic_only()) {
                continue;
            }
            for option in instance.assembly_options().iter() {
                let device = project.library().device(&option.device());
                let url = device
                    .and_then(resource)
                    .or_else(|| component.and_then(resource))
                    .or_else(|| {
                        let url = instance
                            .attributes()
                            .by_name(foilfern_import::kicad::FOOTPRINT_DATASHEET, true)?
                            .value()
                            .trim();
                        url.starts_with("https://").then(|| url.replace(' ', "%20"))
                    });
                if option.parts().is_empty() {
                    if let Some(device) = device {
                        target
                            .parts
                            .insert(device.metadata().name().as_str().to_owned(), url);
                    }
                } else {
                    for part in option.parts().iter() {
                        target
                            .parts
                            .insert(part.mpn().as_str().to_string(), url.clone());
                    }
                }
            }
        }
    }
    Ok(target)
}

pub(crate) fn lookup_target(session: &Session, directory: Option<&str>) -> ToolResult<Target> {
    let root = if let Some(dir) = directory {
        if dir.trim().is_empty() {
            return Err(ToolError::invalid("Empty project directory."));
        }
        PathBuf::from(dir)
    } else {
        let open = session.project()?;
        Path::new(&open.file_path())
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| ToolError::invalid("Project has no local directory."))?
            .to_owned()
    };
    Ok(Target {
        root,
        batch_only: false,
        caches: session
            .docs_cache
            .iter()
            .cloned()
            .chain(
                session
                    .workspace
                    .as_ref()
                    .map(|w| w.data_path().as_path().join("cache")),
            )
            .collect(),
        parts: BTreeMap::new(),
    })
}

fn io(e: std::io::Error) -> ToolError {
    ToolError::new(ErrorKind::Io, e.to_string())
}
fn conflict(msg: impl Into<String>) -> ToolError {
    ToolError::new(ErrorKind::Conflict, msg)
}
fn directory(target: &Target, create: bool) -> ToolResult<PathBuf> {
    let root = target.root.canonicalize().map_err(io)?;
    store::dir(&root, "docs", create)
}
pub(crate) async fn synchronize(target: Target, args: SyncArgs) -> ToolResult<ToolOutput> {
    tokio::task::spawn_blocking(move || sync::run(target, args))
        .await
        .map_err(|e| ToolError::internal(e.to_string()))?
}
pub(crate) async fn search(target: Target, args: Query) -> ToolResult<ToolOutput> {
    tokio::task::spawn_blocking(move || query::run(&directory(&target, false)?, args))
        .await
        .map_err(|e| ToolError::internal(e.to_string()))?
}

pub(crate) struct Citation {
    root: PathBuf,
    index: Arc<Index>,
    doc: catalog::Entry,
}

impl Citation {
    fn new(root: PathBuf, index: Arc<Index>, document: &str, sha256: &str) -> ToolResult<Self> {
        let doc = original(&root, &index, document, sha256)?.clone();
        Ok(Self { root, index, doc })
    }

    pub(crate) fn url(&self) -> Option<&str> {
        self.doc.source.url.as_deref()
    }

    pub(crate) fn binds(&self, mpn: &str) -> bool {
        self.doc.source.binds(mpn) || self.doc.source.id.eq_ignore_ascii_case(mpn)
    }
}

fn original<'a>(
    root: &Path,
    index: &'a Index,
    document: &str,
    sha256: &str,
) -> ToolResult<&'a catalog::Entry> {
    let doc = index
        .documents
        .get(document)
        .ok_or_else(|| ToolError::not_found("Unknown document. Run docs_sync first."))?;
    if doc.sha256 != sha256
        || store::sha(&store::read(root, &doc.source.pdf(), store::PDF_LIMIT)?) != sha256
    {
        return Err(conflict(
            "Original PDF and cited SHA-256 differ. Review the document again.",
        ));
    }
    Ok(doc)
}

/// A short-lived reader for one preview or apply. Share only the last
/// directory's index across consecutive parts. Check every original again
/// and never carry a snapshot from preview into installation.
#[derive(Default)]
pub(crate) struct CitationReader {
    last: Option<(PathBuf, Arc<Index>)>,
}

impl CitationReader {
    pub(crate) fn cited_pdf(
        &mut self,
        target: &Target,
        document: &str,
        sha256: &str,
        pages: &BTreeSet<u32>,
    ) -> ToolResult<Citation> {
        let root = directory(target, false)?;
        let index = match &self.last {
            Some((path, index)) if *path == root => Arc::clone(index),
            _ => {
                let index = Arc::new(Index::load(&root)?);
                self.last = Some((root.clone(), Arc::clone(&index)));
                index
            }
        };
        let citation = Citation::new(root, index, document, sha256)?;
        if pages.is_empty()
            || pages
                .iter()
                .any(|page| !(1..=citation.doc.pages).contains(page))
        {
            return Err(ToolError::invalid(
                "Cite one or more original PDF pages in range.",
            ));
        }
        Ok(citation)
    }
}
