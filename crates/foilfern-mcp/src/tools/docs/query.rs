//! Page-level local search. No downloads, OCR calls or project writes.
use super::{
    BTreeSet, Deserialize, Index, JsonSchema, Path, ToolError, ToolOutput, ToolResult, catalog,
    conflict, json, store,
};

/// Search indexed Markdown and optionally read linked illustrations.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Query {
    /// Defaults to the active project's directory.
    pub directory: Option<String>,
    /// Exact document ID or part. Falls back to a literal MPN in OCR.
    pub part: Option<String>,
    /// Exact index key, even if a part alias selects another document. Exclusive with part.
    pub document: Option<String>,
    /// Comma-separated phrases. Case insensitive. The best page matches come first.
    pub query: Option<String>,
    /// Original PDF page numbers, counted from 1.
    pub pages: Vec<u32>,
    /// Maximum number of matches, default 5, maximum 20.
    pub limit: Option<usize>,
    /// Include up to four local PNG previews. Image paths are always returned.
    pub include_images: bool,
    /// Render 1–4 distinct original pages with pdftoppm. Requires an exact
    /// document ID and pages only. Also works on pages without indexed text.
    pub render_pages: bool,
}

fn png(root: &Path, path: &str, file: &catalog::Output) -> ToolResult<Vec<u8>> {
    let bytes = store::read(root, path, store::IMAGE_LIMIT)?;
    if file.images.get(path) != Some(&store::sha(&bytes)) {
        return Err(conflict("Figure changed or not indexed. Run docs_sync."));
    }
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(super::io)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    decoder.limits(limits);
    let img = decoder
        .decode()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.thumbnail(1280, 1280)
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    Ok(out.into_inner())
}

fn verified_pdf(root: &Path, entry: &catalog::Entry) -> ToolResult<Vec<u8>> {
    let pdf = store::read(root, &entry.source.pdf(), store::PDF_LIMIT)?;
    if store::sha(&pdf) != entry.sha256 {
        return Err(conflict(format!(
            "{} PDF changed. Check the revision before using this source.",
            entry.source.id
        )));
    }
    Ok(pdf)
}

fn original_pages(root: &Path, index: &Index, args: &Query) -> ToolResult<ToolOutput> {
    let Some(id) = &args.document else {
        return Err(ToolError::invalid("render_pages requires a document ID."));
    };
    if args.part.is_some() || args.query.is_some() || args.limit.is_some() || args.include_images {
        return Err(ToolError::invalid(
            "Use render_pages with only document, pages and an optional directory.",
        ));
    }
    let entry = index
        .documents
        .get(id)
        .ok_or_else(|| ToolError::not_found("Unknown document ID."))?;
    let mut seen = std::collections::BTreeSet::new();
    if !(1..=4).contains(&args.pages.len())
        || args
            .pages
            .iter()
            .any(|&n| !(1..=entry.pages).contains(&n) || !seen.insert(n))
    {
        return Err(ToolError::invalid(
            "Choose 1–4 distinct original PDF page numbers in range.",
        ));
    }
    // A verified original is useful even if the derived files are missing
    // or stale. Do not mix text or illustrations from them into this result.
    let bytes = verified_pdf(root, entry)?;
    let images = super::extract::previews(&bytes, &args.pages)?;
    let hits = args
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            json!({
                "id":id, "page":page, "pdf":entry.source.pdf(), "sha256":entry.sha256,
                "revision":entry.source.revision, "previews":[{"index":index,"source":"pdf"}],
            })
        })
        .collect::<Vec<_>>();
    let mut out = ToolOutput::new(
        format!("Rendered {} original PDF pages.", hits.len()),
        json!({"total":hits.len(),"hits":hits,"document_status":entry.status}),
    )?;
    out.images = images;
    Ok(out)
}

pub fn run(root: &Path, args: Query) -> ToolResult<ToolOutput> {
    if !store::path(root, "index.json")?.is_file() {
        return Err(ToolError::not_found(
            "Run docs_sync to index local documents.",
        ));
    }
    let index = Index::load(root)?;
    if args.render_pages {
        return original_pages(root, &index, &args);
    }
    let limit = args.limit.unwrap_or(5);
    let phrases: Vec<_> = args
        .query
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    let part = args
        .part
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(id) = &args.document {
        if part.is_some() {
            return Err(ToolError::invalid("Choose either document or part."));
        }
        if !index.documents.contains_key(id) {
            return Err(ToolError::not_found("Unknown document ID."));
        }
    }
    if !(1..=20).contains(&limit)
        || args.pages.contains(&0)
        || (phrases.is_empty()
            && args.pages.is_empty()
            && part.is_none()
            && args.document.is_none())
    {
        return Err(ToolError::invalid(
            "Supply a query, part or positive page numbers and limit 1–20.",
        ));
    }
    let alias = part.is_some_and(|p| index.documents.values().any(|e| e.source.binds(p)));
    let matches = |s: &super::Source| {
        part.is_some_and(|p| {
            if alias {
                s.binds(p)
            } else {
                s.id.eq_ignore_ascii_case(p)
            }
        })
    };
    let bound = index.documents.values().any(|e| matches(&e.source));
    let literal = part
        .map(|p| {
            regex::Regex::new(&format!(
                r"(?i)(?:^|[^a-z0-9]){}(?:$|[^a-z0-9])",
                regex::escape(p)
            ))
        })
        .transpose()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let mut results = Vec::new();
    let mut total = 0;
    let mut warnings = Vec::new();
    for (id, entry) in &index.documents {
        if args.document.as_ref().is_some_and(|d| d != id) || (bound && !matches(&entry.source)) {
            continue;
        }
        let mut files = Vec::new();
        let mut matched = bound || part.is_none();
        for file in &entry.files {
            let md = store::text(root, &file.markdown)?;
            if store::sha(md.as_bytes()) != file.sha256 {
                return Err(conflict(format!(
                    "{} changed. Run docs_sync.",
                    file.markdown
                )));
            }
            matched = matched || literal.as_ref().is_some_and(|re| re.is_match(&md));
            files.push((file, md));
        }
        if !matched {
            continue;
        }
        if entry.status != "ready" {
            warnings.push(format!("{id}: {}", entry.status));
        }
        // A recognized page replaces the text layer of the same page.
        let mut recognized = BTreeSet::new();
        for (file, md) in &files {
            if !catalog::is_text_layer(md) {
                recognized.extend(catalog::pages(md, file.offset)?.iter().map(|p| p.number));
            }
        }
        for (file, md) in files {
            let layer = catalog::is_text_layer(&md);
            for page in catalog::pages(&md, file.offset)? {
                if (!args.pages.is_empty() && !args.pages.contains(&page.number))
                    || (layer && recognized.contains(&page.number))
                {
                    continue;
                }
                let lower = page.text.to_lowercase();
                let score = phrases
                    .iter()
                    .filter(|s| lower.contains(s.as_str()))
                    .count();
                if score == 0 && !phrases.is_empty() {
                    continue;
                }
                total += 1;
                let rank = (std::cmp::Reverse(score), id, page.number);
                if results.len() == limit
                    && results
                        .last()
                        .is_some_and(|(key, _, _, _, _, _)| *key <= rank)
                {
                    continue;
                }
                let first = phrases
                    .iter()
                    .filter_map(|s| lower.find(s))
                    .min()
                    .unwrap_or_default();
                let start = page
                    .text
                    .floor_char_boundary(first.saturating_sub(180).min(page.text.len()));
                let end = page.text.floor_char_boundary(
                    (start + if args.pages.is_empty() { 1600 } else { 12000 }).min(page.text.len()),
                );
                let snippet = &page.text[start..end];
                results.push((
                    rank,
                    file,
                    entry,
                    snippet.to_owned(),
                    catalog::images(&file.markdown, page.text)?,
                    layer,
                ));
                results.sort_by_key(|r| r.0);
                results.truncate(limit);
            }
        }
    }

    let mut hits = Vec::new();
    let mut images = Vec::new();
    let mut checked = BTreeSet::new();
    for ((_, id, page), file, entry, text, paths, layer) in results {
        if checked.insert(id) {
            verified_pdf(root, entry)?;
        }
        let mut previews = Vec::new();
        if args.include_images {
            for path in &paths {
                if images.len() == 4 {
                    break;
                }
                match png(root, path, file) {
                    Ok(bytes) => {
                        previews.push(json!({"index":images.len(),"path":path}));
                        images.push(bytes);
                    }
                    Err(e) => warnings.push(format!("{path}: {e}")),
                }
            }
        }
        hits.push(
            json!({"id":id,"page":page,"pdf":entry.source.pdf(),"sha256":entry.sha256,"revision":entry.source.revision,
            "source":if layer { "text_layer" } else { "ocr" },
            "ocr":file.markdown,"text":text.trim(),"images":paths,"previews":previews}),
        );
    }
    let mut out = ToolOutput::new(
        format!("Showing {} of {total} page matches.", hits.len()),
        json!({"total":total,"hits":hits}),
    )?;
    out.images = images;
    if !warnings.is_empty() {
        out = out.partial().warnings(warnings);
    }
    Ok(out)
}
