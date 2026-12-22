//! Incremental synchronization. The project owns its files. The caches of
//! the user and the workspace only supply missing content, never
//! replacements for user files. A cache bucket is named by the hash of its
//! PDF and holds the original, the first complete set of pages
//! (`ready.json`) and every recognized page (`ocr.json`), so no page is
//! uploaded twice.

use super::{
    BTreeMap, BTreeSet, ErrorKind, Index, Path, PathBuf, Source, SyncArgs, Target, ToolError,
    ToolOutput, ToolResult, Value,
    catalog::{self, Entry, Output},
    conflict, directory, extract, io, json, store, transfer,
};
use foilfern_core::fileio::{DirectoryLock, FilePath};
use serde::Serialize;

/// Documents up to this size are recognized as a whole. In larger ones (a
/// reference manual) the caller picks the pages.
const WHOLE_PAGES: u32 = 150;

#[derive(Default, Serialize)]
struct Stats {
    downloaded: usize,
    reused: usize,
    restored: usize,
    /// Recognized pages taken from a cache.
    restored_pages: usize,
    extract_calls: usize,
    extracted_pages: usize,
    extract_deferred: usize,
    needs_ocr: usize,
    ocr_calls: usize,
    ocr_pages: usize,
    ocr_deferred: usize,
    /// Large documents with pages that have only their text layer.
    text_layer_only: usize,
    ready: usize,
    pages: u64,
    images: usize,
}

fn pdf_pages(bytes: &[u8]) -> ToolResult<u32> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(ToolError::invalid("Expected PDF content."));
    }
    let pdf = lopdf::Document::load_mem(bytes)
        .map_err(|e| ToolError::invalid(format!("PDF parse failed: {e}")))?;
    let count = pdf.get_pages().len();
    if !(1..=100_000).contains(&count) {
        return Err(ToolError::invalid("Unsupported PDF page count."));
    }
    Ok(count as u32)
}

fn copy(from: &Path, to: &Path, file: &str, hash: &str, limit: u64) -> ToolResult<()> {
    let bytes = store::read(from, file, limit)?;
    if store::sha(&bytes) != hash {
        return Err(conflict(format!("Content changed for {file}.")));
    }
    store::write(to, file, &bytes, false)
}
fn copy_images(from: &Path, to: &Path, output: &Output) -> ToolResult<()> {
    output
        .images
        .iter()
        .try_for_each(|(name, hash)| copy(from, to, name, hash, store::IMAGE_LIMIT))
}
fn copy_output(from: &Path, to: &Path, output: &Output) -> ToolResult<()> {
    copy_images(from, to, output)?;
    copy(
        from,
        to,
        &output.markdown,
        &output.sha256,
        store::TEXT_LIMIT,
    )
}

// Both external tools write into private staging directories. Check
// original page identities and all image links before publishing any file.
fn publish(stage: &Path, root: &Path, markdown: &str, count: u32, pages: &[u32]) -> ToolResult<()> {
    let result = catalog::scan(stage, vec![(markdown.into(), 0)], count, None)?;
    if result.covered.iter().copied().ne(pages.iter().copied()) || result.missing_images != 0 {
        return Err(conflict(
            "Generated text omitted pages or referenced missing images.",
        ));
    }
    let [output] = result.files.as_slice() else {
        return Err(conflict("Expected one generated Markdown file."));
    };
    // Fail on a conflicting pre-existing figure before publishing any
    // of its siblings. The final writes still use no-clobber semantics.
    for (name, hash) in &output.images {
        if store::path(root, name)?.exists()
            && store::sha(&store::read(root, name, store::IMAGE_LIMIT)?) != *hash
        {
            return Err(conflict(format!("Preserved different local file {name}.")));
        }
    }
    copy_output(stage, root, output)
}

fn lookup(caches: &[PathBuf], key: &str) -> ToolResult<Option<Entry>> {
    let file = format!("keys/{}.json", store::sha(key.as_bytes()));
    for cache in caches {
        if store::path(cache, &file)?.is_file() {
            let entry: Entry =
                serde_json::from_slice(&store::read(cache, &file, store::TEXT_LIMIT)?)?;
            entry.validate()?;
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// Recognized Markdown files in a cache bucket.
fn recognized(bucket: &Path) -> ToolResult<Vec<Output>> {
    if !store::path(bucket, "ocr.json")?.is_file() {
        return Ok(Vec::new());
    }
    let files: Vec<Output> =
        serde_json::from_slice(&store::read(bucket, "ocr.json", store::TEXT_LIMIT)?)?;
    files.iter().try_for_each(Output::validate)?;
    Ok(files)
}

/// Adds the recognized pages of a document to its cache bucket.
fn remember_pages(bucket: &Path, entry: &Entry, root: &Path) -> ToolResult<()> {
    let mut known = recognized(bucket)?;
    let mut covered = BTreeSet::new();
    for file in &known {
        covered.extend(file.pages(bucket)?);
    }
    let before = known.len();
    for file in &entry.files {
        if catalog::is_text_layer(&store::text(root, &file.markdown)?) {
            continue;
        }
        let pages = file.pages(root)?;
        if !pages.is_disjoint(&covered) {
            continue;
        }
        match copy_output(root, bucket, file) {
            Ok(()) => {
                covered.extend(pages);
                known.push(file.clone());
            }
            // Another project uses the name for other pages.
            Err(e) if e.kind == ErrorKind::Conflict => {}
            Err(e) => return Err(e),
        }
    }
    if known.len() > before {
        store::write(bucket, "ocr.json", &serde_json::to_vec(&known)?, true)?;
    }
    Ok(())
}
fn remember(cache: &Path, entry: &Entry, pdf: &[u8], root: &Path) -> ToolResult<()> {
    let bucket = store::dir(cache, &entry.sha256, true)?;
    let meta = serde_json::to_vec(entry)?;
    if !store::path(&bucket, "original.pdf")?.is_file() {
        store::write(&bucket, "original.pdf", pdf, false)?;
    }
    if entry.status == "ready" && !store::path(&bucket, "ready.json")?.exists() {
        for file in &entry.files {
            copy_output(root, &bucket, file)?;
        }
        store::write(&bucket, "ready.json", &meta, false)?;
    }
    if entry.status != "missing_images" {
        remember_pages(&bucket, entry, root)?;
    }
    let mut keys = Vec::new();
    if let Some(url) = &entry.source.url {
        keys.push(format!("url:{url}"));
    }
    for part in &entry.source.parts {
        keys.push(format!("part:{}", part.to_uppercase()));
    }
    for key in keys {
        let file = format!("keys/{}.json", store::sha(key.as_bytes()));
        // Never silently move a revision pin when a manufacturer reuses a URL.
        if !store::path(cache, &file)?.exists() {
            store::write(cache, &file, &meta, false)?;
        }
    }
    Ok(())
}

struct Sync<'a> {
    root: &'a Path,
    /// All are read, the first one is written.
    caches: &'a [PathBuf],
    args: &'a SyncArgs,
    remaining: u32,
    local_remaining: u32,
    stats: Stats,
    warnings: Vec<String>,
    seen: BTreeMap<String, Entry>,
    /// Set once local extraction cannot run on this host; later documents
    /// skip it instead of repeating the same failure.
    extract_unavailable: Option<String>,
    /// Why a document still misses pages, by source ID.
    reasons: BTreeMap<String, String>,
}

impl Sync<'_> {
    fn pdf(&mut self, source: &Source, old: Option<&Entry>) -> ToolResult<(Vec<u8>, String, u32)> {
        let name = source.pdf();
        let mut bytes = None;
        if store::path(self.root, &name)?.exists() {
            bytes = Some(store::read(self.root, &name, store::PDF_LIMIT)?);
            self.stats.reused += 1;
        } else {
            let url = source.url.as_ref();
            let found = self
                .seen
                .values()
                .find(|e| url.is_some() && e.source.url.as_ref() == url);
            if let Some(existing) = found {
                bytes = Some(store::read(
                    self.root,
                    &existing.source.pdf(),
                    store::PDF_LIMIT,
                )?);
            } else {
                let record = if let Some(old) = old {
                    Some(old.clone())
                } else if let Some(url) = url {
                    lookup(self.caches, &format!("url:{url}"))?
                } else {
                    let mut matched = None;
                    for part in &source.parts {
                        if let Some(record) =
                            lookup(self.caches, &format!("part:{}", part.to_uppercase()))?
                            && record.source.id == source.id
                            && record.source.binds(part)
                        {
                            matched = Some(record);
                            break;
                        }
                    }
                    matched
                };
                if let Some(saved) = record {
                    let path = format!("{}/original.pdf", saved.sha256);
                    for cache in self.caches {
                        if store::path(cache, &path)?.is_file() {
                            let data = store::read(cache, &path, store::PDF_LIMIT)?;
                            if store::sha(&data) != saved.sha256 {
                                return Err(conflict("Cached PDF checksum failed."));
                            }
                            bytes = Some(data);
                            break;
                        }
                    }
                }
            }
            if bytes.is_some() {
                self.stats.restored += 1;
            } else if self.args.download_missing
                && let Some(url) = url
            {
                bytes = Some(transfer::download(url)?);
                self.stats.downloaded += 1;
            }
        }
        let bytes = bytes.ok_or_else(|| {
            ToolError::not_found("Missing PDF. Supply a document URL and enable download_missing.")
        })?;
        let sha = store::sha(&bytes);
        if old.is_some_and(|e| e.sha256 != sha) {
            return Err(conflict(
                "PDF changed. Preserve the previous OCR and use a separate revision ID and filename.",
            ));
        }
        let pages = if let Some(e) = old {
            e.pages
        } else {
            pdf_pages(&bytes)?
        };
        if !store::path(self.root, &name)?.exists() {
            store::write(self.root, &name, &bytes, false)?;
        }
        Ok((bytes, sha, pages))
    }

    fn local_pages(
        &mut self,
        source: &Source,
        bytes: &[u8],
        count: u32,
        scan: &catalog::Scan,
    ) -> ToolResult<extract::Selection> {
        let stage = tempfile::tempdir().map_err(io)?;
        self.stats.extract_calls += 1;
        let selection = extract::extract(
            stage.path(),
            bytes,
            source,
            count,
            &scan.covered,
            &mut self.local_remaining,
        )?;
        if let Some(markdown) = &selection.markdown {
            if store::path(self.root, markdown)?.exists() {
                return Err(conflict(format!("Preserved existing file {markdown}.")));
            }
            publish(stage.path(), self.root, markdown, count, &selection.pages)?;
            self.stats.extracted_pages += selection.pages.len();
        }
        Ok(selection)
    }

    /// Copies recognized pages among `wanted` from the caches into the
    /// project and lists their files. Returns the pages.
    fn restore_pages(
        &mut self,
        sha: &str,
        mut wanted: BTreeSet<u32>,
        files: &mut Vec<(String, u32)>,
    ) -> ToolResult<BTreeSet<u32>> {
        let mut restored = BTreeSet::new();
        for cache in self.caches {
            let bucket = store::path(cache, sha)?;
            for saved in recognized(&bucket)? {
                let pages = saved.pages(&bucket)?;
                let (Some(first), Some(last)) = (pages.first(), pages.last()) else {
                    continue;
                };
                if !pages.is_subset(&wanted) {
                    continue;
                }
                // The text layer can already have the name of the document.
                let mut name = saved.markdown.clone();
                if store::path(self.root, &name)?.exists() {
                    let stem = name.trim_end_matches(".md");
                    name = format!("{stem}-pages-{first}-{last}.md");
                    if store::path(self.root, &name)?.exists() {
                        continue;
                    }
                }
                let md = store::read(&bucket, &saved.markdown, store::TEXT_LIMIT)?;
                if store::sha(&md) != saved.sha256 {
                    return Err(conflict("Cached OCR checksum failed."));
                }
                match copy_images(&bucket, self.root, &saved) {
                    Ok(()) => store::write(self.root, &name, &md, false)?,
                    // A local figure has the name of a cached one.
                    Err(e) if e.kind == ErrorKind::Conflict => continue,
                    Err(e) => return Err(e),
                }
                files.push((name, saved.offset));
                wanted.retain(|page| !pages.contains(page));
                restored.extend(pages);
            }
        }
        self.stats.restored_pages += restored.len();
        Ok(restored)
    }

    /// All recognized pages of a PDF in the caches.
    fn cached_pages(&self, sha: &str) -> ToolResult<BTreeSet<u32>> {
        let mut pages = BTreeSet::new();
        for cache in self.caches {
            let bucket = store::path(cache, sha)?;
            for saved in recognized(&bucket)? {
                pages.extend(saved.pages(&bucket)?);
            }
        }
        Ok(pages)
    }

    /// The first complete set of pages of a PDF, with its directory.
    fn complete(&self, sha: &str) -> ToolResult<Option<(Entry, PathBuf)>> {
        for cache in self.caches {
            let bucket = store::path(cache, sha)?;
            if store::path(&bucket, "ready.json")?.is_file() {
                let entry: Entry = serde_json::from_slice(&store::read(
                    &bucket,
                    "ready.json",
                    store::TEXT_LIMIT,
                )?)?;
                entry.validate()?;
                if entry.sha256 != sha {
                    return Err(conflict("OCR cache and PDF differ."));
                }
                return Ok(Some((entry, bucket)));
            }
        }
        Ok(self
            .seen
            .get(sha)
            .filter(|e| e.status == "ready")
            .map(|e| (e.clone(), self.root.to_owned())))
    }

    fn document(&mut self, source: Source, old: Option<&Entry>) -> ToolResult<(Entry, Vec<u32>)> {
        let (bytes, sha, count) = self.pdf(&source, old)?;
        let whole = count <= WHOLE_PAGES;
        let mut files = catalog::outputs(self.root, &source, old)?;
        let need_restore = files.is_empty()
            || files
                .iter()
                .any(|(name, _)| !self.root.join(name).is_file())
            || old.is_some_and(|e| {
                e.status == "missing_images"
                    || e.files
                        .iter()
                        .any(|f| f.images.keys().any(|i| !self.root.join(i).is_file()))
            });
        let all: BTreeSet<u32> = (1..=count).collect();
        if need_restore && files.is_empty() && self.cached_pages(&sha)? == all {
            self.restore_pages(&sha, all.clone(), &mut files)?;
        } else if need_restore && let Some((saved, from)) = self.complete(&sha)? {
            for file in &saved.files {
                copy_output(&from, self.root, file)?;
            }
            files = saved
                .files
                .iter()
                .map(|f| (f.markdown.clone(), f.offset))
                .collect();
        }
        files.retain(|(file, _)| self.root.join(file).is_file());
        let mut scan = catalog::scan(self.root, files.clone(), count, old)?;
        let mut status = if scan.modified || old.is_some_and(|e| e.status == "modified") {
            "modified"
        } else {
            "ready"
        };
        // Preserve the negative result of a complete text-layer scan until
        // a file goes missing. Repeated syncs then need no local subprocess.
        let mut needs_ocr = old.is_some_and(|e| {
            e.status == "needs_ocr"
                && e.files.iter().all(|saved| {
                    scan.files
                        .iter()
                        .any(|f| f.markdown == saved.markdown && f.sha256 == saved.sha256)
                })
        });
        // Recognized pages of any project cost nothing, so they are used
        // whenever this one lacks them.
        if status == "ready" && scan.recognized != all {
            let wanted = all.difference(&scan.recognized).copied().collect();
            if !self.restore_pages(&sha, wanted, &mut files)?.is_empty() {
                scan = catalog::scan(self.root, files.clone(), count, old)?;
            }
        }
        if status == "ready"
            && scan.covered.len() < count as usize
            && (self.args.extract_missing || (self.args.ocr_missing && !whole))
            && !needs_ocr
        {
            if let Some(reason) = &self.extract_unavailable {
                self.reasons.insert(source.id.clone(), reason.clone());
            } else if self.local_remaining == 0 {
                self.stats.extract_deferred += 1;
            } else {
                match self.local_pages(&source, &bytes, count, &scan) {
                    Ok(selection) => {
                        if let Some(markdown) = selection.markdown {
                            files.push((markdown, 0));
                            scan = catalog::scan(self.root, files.clone(), count, old)?;
                        }
                        if selection.limited {
                            self.stats.extract_deferred += 1;
                        } else {
                            needs_ocr = true;
                        }
                    }
                    Err(e) if e.kind == crate::error::ErrorKind::NotAvailable => {
                        let reason = format!(
                            "Local text extraction is unavailable on this host: {}. Install Poppler (pdftotext and pdftoppm, e.g. the poppler-utils package) or use ocr_missing.",
                            e.message
                        );
                        self.warnings.push(reason.clone());
                        self.reasons.insert(source.id.clone(), reason.clone());
                        self.extract_unavailable = Some(reason);
                    }
                    Err(e) => {
                        self.reasons
                            .insert(source.id.clone(), format!("Local extraction failed: {e}"));
                        self.warnings.push(format!("{}: {e}", source.id));
                    }
                }
            }
        }
        let mut wanted = match self.args.ocr_pages.get(&source.id) {
            Some(selection) => catalog::selection(selection, count)?,
            None => BTreeSet::new(),
        };
        if self.args.ocr_missing && whole {
            wanted.extend(&all);
        }
        if status == "ready" {
            // Pages without any text come first when the budget is short.
            let (layer, blank): (Vec<u32>, Vec<u32>) = wanted
                .difference(&scan.recognized)
                .partition(|page| scan.covered.contains(page));
            // One upload while both parts fit in it.
            let mut batches: Vec<Vec<u32>> = Vec::new();
            if blank.len() + layer.len() <= (self.remaining as usize).min(500) {
                let mut pages = [blank, layer].concat();
                pages.sort_unstable();
                batches.push(pages);
            } else {
                batches.extend(
                    blank
                        .chunks(500)
                        .chain(layer.chunks(500))
                        .map(<[u32]>::to_vec),
                );
            }
            for pages in batches.iter().filter(|pages| !pages.is_empty()) {
                let take = pages.len().min(self.remaining as usize);
                if take == 0 {
                    self.stats.ocr_deferred += 1;
                    break;
                }
                let limited = take < pages.len();
                let pages = &pages[..take];
                let markdown = if files.is_empty() && pages[0] == 1 {
                    source.ocr()
                } else {
                    format!(
                        "ocr/{}-pages-{}-{}.md",
                        source.id,
                        pages[0],
                        pages[take - 1]
                    )
                };
                let stage = tempfile::tempdir().map_err(io)?;
                if store::path(self.root, &markdown)?.exists() {
                    return Err(conflict(format!("Preserved existing OCR file {markdown}.")));
                }
                let generated = transfer::recognize(stage.path(), &bytes, &markdown, pages, || {
                    self.remaining -= take as u32;
                    self.stats.ocr_calls += 1;
                    self.stats.ocr_pages += take;
                })
                .and_then(|()| publish(stage.path(), self.root, &markdown, count, pages));
                if let Err(e) = generated {
                    self.warnings.push(format!("{}: {e}", source.id));
                    break;
                }
                files.push((markdown, 0));
                scan = catalog::scan(self.root, files.clone(), count, old)?;
                if limited {
                    self.stats.ocr_deferred += 1;
                    break;
                }
            }
        }
        if status == "ready" && scan.missing_images > 0 {
            status = "missing_images";
        }
        if status == "ready" && scan.covered.len() != count as usize {
            status = if needs_ocr {
                "needs_ocr"
            } else {
                "missing_pages"
            };
        }
        let missing = if scan.covered.len() == count as usize {
            Vec::new()
        } else {
            (1..=count).filter(|n| !scan.covered.contains(n)).collect()
        };
        let entry = Entry {
            source,
            sha256: sha,
            pages: count,
            files: scan.files,
            status: status.into(),
        };
        if self.args.ocr_missing && !whole && scan.recognized.len() < count as usize {
            self.stats.text_layer_only += 1;
        }
        if let Some(cache) = self.caches.first()
            && status != "modified"
            && let Err(e) = remember(cache, &entry, &bytes, self.root)
        {
            self.warnings
                .push(format!("{} cache: {e}", entry.source.id));
        }
        self.stats.pages += u64::from(count);
        self.stats.images += entry.files.iter().map(|f| f.images.len()).sum::<usize>();
        if status == "ready" {
            self.stats.ready += 1;
        } else if status == "needs_ocr" {
            self.stats.needs_ocr += 1;
        }
        self.seen.insert(entry.sha256.clone(), entry.clone());
        Ok((entry, missing))
    }
}

fn merge(sources: &mut BTreeMap<String, Source>, spec: Source) -> ToolResult<()> {
    spec.validate()?;
    if let Some(previous) = sources.get_mut(&spec.id) {
        if previous.pdf() != spec.pdf()
            || previous.ocr() != spec.ocr()
            || matches!((&previous.url,&spec.url),(Some(a),Some(b)) if a!=b)
            || matches!((&previous.revision,&spec.revision),(Some(a),Some(b)) if a!=b)
        {
            return Err(conflict(format!(
                "Conflicting document bindings for {}.",
                spec.id
            )));
        }
        previous.parts.extend(spec.parts);
        previous.url = previous.url.take().or(spec.url);
        previous.revision = previous.revision.take().or(spec.revision);
    } else {
        sources.insert(spec.id.clone(), spec);
    }
    Ok(())
}

pub(super) fn run(target: Target, args: SyncArgs) -> ToolResult<ToolOutput> {
    if args.extract_missing && args.ocr_missing {
        return Err(ToolError::invalid(
            "Use extract_missing or ocr_missing in separate calls. Local extraction never falls back to paid OCR.",
        ));
    }
    let local_remaining = args.max_extract_pages.unwrap_or(extract::DEFAULT_PAGES);
    if args.max_extract_pages.is_some()
        && (!args.extract_missing || !(1..=extract::MAX_PAGES).contains(&local_remaining))
    {
        return Err(ToolError::invalid(
            "max_extract_pages requires extract_missing and a value from 1 to 500.",
        ));
    }
    let root = directory(&target, true)?;
    let mut lock = DirectoryLock::new(
        &FilePath::new(&root).ok_or_else(|| ToolError::invalid("Invalid docs directory."))?,
    );
    lock.try_lock(None)?;
    let mut index = Index::load(&root)?;
    for folder in ["datasheets", "ocr", "reference", "analysis"] {
        store::dir(&root, folder, true)?;
    }
    let mut caches = Vec::new();
    let mut warnings = Vec::new();
    for dir in &target.caches {
        // The first cache is written, so only that one is created. A host
        // without write access to it still synchronizes the project.
        match store::dir(dir, "datasheets/v1", caches.is_empty()) {
            Ok(path) => caches.push(path),
            Err(_) if !caches.is_empty() => {}
            Err(e) => warnings.push(format!(
                "Datasheet cache {} is unavailable: {}",
                dir.display(),
                e.message
            )),
        }
    }
    let mut sources = BTreeMap::new();
    let mut missing = BTreeSet::new();
    // Page requests alone concern just their documents.
    let limited = args.catalog.is_some()
        || !args.documents.is_empty()
        || (!args.ocr_pages.is_empty() && !args.ocr_missing);
    if let Some(name) = &args.catalog {
        for spec in catalog::table(&target.root, name)? {
            merge(&mut sources, spec)?;
        }
    }
    for spec in &args.documents {
        // A caller adding an exact MPN need only know the document ID. A
        // missing field is not a request to move a flat or custom catalog
        // path to the default location. Explicit path changes still conflict.
        let mut spec = spec.clone();
        if let Some(known) = sources
            .get(&spec.id)
            .or_else(|| index.documents.get(&spec.id).map(|d| &d.source))
            .or_else(|| index.pending.get(&spec.id))
        {
            spec.pdf = spec.pdf.or_else(|| known.pdf.clone());
            spec.ocr = spec.ocr.or_else(|| known.ocr.clone());
        }
        merge(&mut sources, spec)?;
    }
    for (id, old) in &index.documents {
        if !limited || sources.contains_key(id) || args.ocr_pages.contains_key(id) {
            merge(&mut sources, old.source.clone())?;
        }
    }
    for (id, pending) in &index.pending {
        if !limited || sources.contains_key(id) || args.ocr_pages.contains_key(id) {
            let mut binding = pending.clone();
            if sources.get(id).is_some_and(|s| s.url.is_some()) {
                binding.url = None;
            }
            merge(&mut sources, binding)?;
        }
    }
    if !limited {
        for spec in catalog::discover(&root)? {
            if let Some(known) = sources.values_mut().find(|s| s.pdf() == spec.pdf()) {
                if known.id == spec.id
                    && known.ocr.is_none()
                    && index
                        .documents
                        .get(&known.id)
                        .is_none_or(|e| e.files.is_empty())
                {
                    known.ocr = spec.ocr;
                }
            } else {
                merge(&mut sources, spec)?;
            }
        }
        let mut selected = BTreeSet::new();
        for (part, url) in &target.parts {
            let bound = sources.values().any(|s| s.binds(part));
            let mut found = false;
            for source in sources.values_mut().filter(|s| {
                if bound {
                    s.binds(part)
                } else {
                    s.id.eq_ignore_ascii_case(part)
                }
            }) {
                if source.url.is_none() {
                    source.url.clone_from(url);
                }
                source.parts.insert(part.clone());
                selected.insert(source.id.clone());
                found = true;
            }
            if found {
                continue;
            }
            if let Some(s) = sources
                .values_mut()
                .find(|s| url.is_some() && s.url == *url)
            {
                s.parts.insert(part.clone());
                selected.insert(s.id.clone());
                continue;
            }
            if let Some(record) = lookup(&caches, &format!("part:{}", part.to_uppercase()))?
                && (url.is_none() || record.source.url == *url)
                && record.source.binds(part)
            {
                selected.insert(record.source.id.clone());
                merge(&mut sources, record.source)?;
            } else if let Some(url) = url {
                let id = part.to_ascii_lowercase().replace(
                    |c: char| !c.is_ascii_alphanumeric() && !"-_.".contains(c),
                    "-",
                );
                selected.insert(id.clone());
                merge(
                    &mut sources,
                    Source {
                        id,
                        url: Some(url.clone()),
                        parts: [part.clone()].into(),
                        ..Default::default()
                    },
                )?;
            } else {
                missing.insert(part);
            }
        }
        if target.batch_only {
            sources.retain(|id, _| selected.contains(id));
        }
    }
    if let Some(id) = args.ocr_pages.keys().find(|id| !sources.contains_key(*id)) {
        return Err(ToolError::not_found(format!(
            "Unknown document {id:?} in ocr_pages. Known documents: {}.",
            sources.keys().cloned().collect::<Vec<_>>().join(", ")
        )));
    }
    let mut job = Sync {
        root: &root,
        caches: &caches,
        args: &args,
        remaining: transfer::budget(args.max_ocr_pages),
        local_remaining,
        stats: Stats::default(),
        warnings,
        seen: BTreeMap::new(),
        extract_unavailable: None,
        reasons: BTreeMap::new(),
    };
    let total = sources.len();
    let mut details = Vec::<Value>::new();
    for (id, source) in sources {
        match job.document(source.clone(), index.documents.get(&id)) {
            Ok((entry, pages)) => {
                if args.details || entry.status != "ready" {
                    let mut detail = json!({
                        "id":id, "status":entry.status, "parts":entry.source.parts,
                        "pdf":entry.source.pdf(), "pages":entry.pages,
                        "missing_page_count":pages.len(), "missing_pages":&pages[..pages.len().min(20)],
                        "ocr":entry.files.iter().map(|f|&f.markdown).collect::<Vec<_>>()
                    });
                    if !pages.is_empty()
                        && let Some(reason) = job.reasons.get(&id)
                    {
                        detail["reason"] = json!(reason);
                    }
                    details.push(detail);
                }
                index.pending.remove(&id);
                index.documents.insert(id, entry);
            }
            Err(e) => {
                details.push(json!({"id":id, "parts":source.parts, "status":"failed",
                    "error":{"kind":e.kind,"message":e.message}}));
                if !index.documents.contains_key(&id) && source.url.is_some() {
                    index.pending.insert(id, source);
                }
            }
        }
    }
    index.save(&root)?;
    // The per-document details already list missing pages. Report the shared
    // budget once so callers can tell a continuable batch from a textless PDF.
    if job.stats.extract_deferred != 0 {
        job.warnings.push(
            "Local page budget exhausted. Repeat docs_sync with extract_missing for deferred documents.".into(),
        );
    }
    if job.stats.ocr_deferred != 0 {
        job.warnings.push(if transfer::budget(None) == 0 {
            "OCR is disabled on this host. It needs mistral_ocr on PATH, MISTRAL_API_KEY and FOILFERN_DOCS_OCR_MAX_PAGES unset or positive.".into()
        } else {
            "OCR page budget exhausted. Repeat the call for the remaining pages.".into()
        });
    }
    let partial = job.stats.ready < total || !missing.is_empty() || !job.warnings.is_empty();
    let mut summary = format!(
        "{}/{} documents ready. {} parts without a source.",
        job.stats.ready,
        total,
        missing.len()
    );
    if job.stats.text_layer_only > 0 {
        summary.push_str(&format!(
            " {} document(s) over {WHOLE_PAGES} pages have only their text layer on some pages: find the ones you need with docs_query and recognize them with ocr_pages.",
            job.stats.text_layer_only
        ));
    }
    let out = ToolOutput::new(
        summary,
        json!({"documents":total, "stats":job.stats, "index":root.join("index.json"),
            "missing":missing, "details":details}),
    )?
    .warnings(job.warnings);
    Ok(if partial { out.partial() } else { out })
}
