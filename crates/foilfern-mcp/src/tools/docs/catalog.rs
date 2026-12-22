//! Sidecar catalog, legacy Markdown adoption and original PDF page numbers.
use super::{
    BTreeMap, BTreeSet, Deserialize, Path, Serialize, Source, ToolError, ToolResult, conflict, io,
    store,
};
use pulldown_cmark::{Event, Parser, Tag};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Index {
    pub version: u32,
    pub documents: BTreeMap<String, Entry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending: BTreeMap<String, Source>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub source: Source,
    pub sha256: String,
    pub pages: u32,
    pub files: Vec<Output>,
    pub status: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Output {
    pub markdown: String,
    pub offset: u32,
    pub sha256: String,
    pub images: BTreeMap<String, String>,
}

impl Index {
    pub fn load(root: &Path) -> ToolResult<Self> {
        if !store::path(root, "index.json")?.exists() {
            return Ok(Self {
                version: 1,
                ..Default::default()
            });
        }
        let data = store::text(root, "index.json")?;
        let index: Self = serde_json::from_str(&data)?;
        if index.version != 1 {
            return Err(conflict("Unknown docs/index.json version. File preserved."));
        }
        for (id, entry) in &index.documents {
            if id != &entry.source.id {
                return Err(conflict("Document key differs from ID."));
            }
            entry.validate()?;
        }
        for (id, source) in &index.pending {
            if id != &source.id || index.documents.contains_key(id) {
                return Err(conflict("Inconsistent pending document ID."));
            }
            source.validate()?;
        }
        Ok(index)
    }
    pub fn save(&self, root: &Path) -> ToolResult<()> {
        store::write(root, "index.json", &serde_json::to_vec_pretty(self)?, true)
    }
}
impl Entry {
    pub fn validate(&self) -> ToolResult<()> {
        self.source.validate()?;
        if self.sha256.len() != 64
            || !self.sha256.bytes().all(|c| c.is_ascii_hexdigit())
            || !(1..=100_000).contains(&self.pages)
        {
            return Err(conflict("Invalid PDF hash or page count."));
        }
        self.files.iter().try_for_each(Output::validate)
    }
}
impl Output {
    pub fn validate(&self) -> ToolResult<()> {
        store::relative(&self.markdown, "ocr", "md")?;
        self.images.keys().try_for_each(|key| image_path(key))
    }

    /// Original page numbers in the Markdown, read from `root`.
    pub fn pages(&self, root: &Path) -> ToolResult<BTreeSet<u32>> {
        let md = store::text(root, &self.markdown)?;
        Ok(pages(&md, self.offset)?.iter().map(|p| p.number).collect())
    }
}

fn links(md: &str, images: bool) -> Vec<String> {
    Parser::new(md)
        .filter_map(|event| match event {
            Event::Start(Tag::Image { dest_url, .. }) if images => Some(dest_url.to_string()),
            Event::Start(Tag::Link { dest_url, .. }) if !images => Some(dest_url.to_string()),
            _ => None,
        })
        .collect()
}

/// Markdown tables are an explicit selection. Never infer a preferred
/// revision by sorting manufacturer part names or modification dates.
pub fn table(project: &Path, name: &str) -> ToolResult<Vec<Source>> {
    if !name.ends_with(".md") {
        return Err(ToolError::invalid("Expected a Markdown catalog."));
    }
    let mut list = Vec::new();
    for row in store::text(project, name)?
        .lines()
        .filter(|l| l.contains("docs/datasheets/"))
    {
        let urls = links(row, false);
        let Some(pdf) = urls.iter().find(|p| {
            p.starts_with("docs/datasheets/") && p.to_ascii_lowercase().ends_with(".pdf")
        }) else {
            continue;
        };
        let ocr = urls
            .iter()
            .find_map(|s| s.strip_prefix("docs/ocr/").map(|v| format!("ocr/{v}")));
        let id = stem(ocr.as_deref().unwrap_or(pdf))?;
        let label = row
            .trim()
            .trim_start_matches('|')
            .split('|')
            .next()
            .unwrap_or_default()
            .trim();
        let (part, revision) = label.split_once(',').unwrap_or((label, ""));
        let parts = part
            .split(" / ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if let Some((base, suffix)) =
                    part.split(" / ").next().and_then(|v| v.rsplit_once('-'))
                    && !suffix.is_empty()
                    && s.starts_with(suffix)
                    && s.len() > suffix.len()
                {
                    format!("{base}-{s}")
                } else {
                    s.to_owned()
                }
            })
            .collect();
        list.push(Source {
            id,
            parts,
            revision: (!revision.is_empty()).then(|| revision.trim().to_owned()),
            url: urls.iter().find(|s| s.starts_with("https://")).cloned(),
            pdf: Some(pdf[5..].to_string()),
            ocr,
        });
    }
    if list.is_empty() {
        return Err(ToolError::invalid(
            "No docs/datasheets PDF links in the catalog.",
        ));
    }
    Ok(list)
}
fn stem(name: &str) -> ToolResult<String> {
    Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .ok_or_else(|| ToolError::invalid("Invalid document filename."))
}

pub fn discover(root: &Path) -> ToolResult<Vec<Source>> {
    let mut files = Vec::new();
    let mut dirs = vec!["datasheets".to_string()];
    while let Some(dir) = dirs.pop() {
        for item in std::fs::read_dir(store::dir(root, &dir, false)?).map_err(io)? {
            let item = item.map_err(io)?;
            let name = format!("{dir}/{}", item.file_name().to_string_lossy());
            let kind = item.file_type().map_err(io)?;
            if kind.is_dir() && dir == "datasheets" {
                dirs.push(name);
            } else if kind.is_file() && name.to_ascii_lowercase().ends_with(".pdf") {
                let id = stem(&name)?;
                files.push(Source {
                    id,
                    pdf: Some(name),
                    ..Default::default()
                });
            }
        }
    }
    // A legacy manual may have a descriptive PDF suffix but just its
    // publication number as the Markdown stem. Require a unique prefix
    // across the PDF set and the publication number on its title page.
    for i in 0..files.len() {
        let s = &files[i];
        if store::path(root, &s.ocr())?.is_file() {
            continue;
        }
        let Some((prefix, _)) = s.id.split_once('-') else {
            continue;
        };
        if prefix.len() < 5
            || !prefix.bytes().any(|b| b.is_ascii_digit())
            || files
                .iter()
                .filter(|f| f.id.split('-').next() == Some(prefix))
                .count()
                != 1
        {
            continue;
        }
        let short = format!("ocr/{prefix}.md");
        if store::path(root, &short)?.is_file()
            && store::text(root, &short)?
                .split("# Page 2")
                .next()
                .unwrap_or_default()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|s| s.eq_ignore_ascii_case(prefix))
        {
            files[i].ocr = Some(short);
        }
    }
    Ok(files)
}

pub fn outputs(
    root: &Path,
    source: &Source,
    old: Option<&Entry>,
) -> ToolResult<Vec<(String, u32)>> {
    let mut files = BTreeMap::new();
    for output in old.into_iter().flat_map(|e| &e.files) {
        files.insert(output.markdown.clone(), output.offset);
    }
    if store::path(root, &source.ocr())?.is_file() {
        files.insert(source.ocr(), 0);
    }
    // Old split PDFs were recognized independently, each starting at page 1.
    if files.is_empty() && source.ocr.is_none() {
        let prefix = source.id.split('-').next().unwrap_or_default();
        let re = Regex::new(&format!(r"^{}-(\d+)-(\d+)\.md$", regex::escape(prefix)))
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        for file in std::fs::read_dir(store::dir(root, "ocr", false)?).map_err(io)? {
            let file = file.map_err(io)?;
            let name = file.file_name().to_string_lossy().to_string();
            if let Some(cap) = re.captures(&name) {
                let (Ok(first), Ok(last)) = (cap[1].parse::<u32>(), cap[2].parse::<u32>()) else {
                    continue;
                };
                if first > 0
                    && last >= first
                    && store::path(root, &format!("ocr/chunks/{}.pdf", stem(&name)?))?.is_file()
                {
                    files.insert(format!("ocr/{name}"), first - 1);
                }
            }
        }
    }
    Ok(files.into_iter().collect())
}

pub struct Page<'a> {
    pub number: u32,
    pub text: &'a str,
}
pub fn pages(md: &str, offset: u32) -> ToolResult<Vec<Page<'_>>> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^# Page ([0-9]+)[ \t]*\r?$").expect("fixed page header regex")
    });
    let mut sections = Vec::new();
    let mut prev = None;
    for capture in HEADER.captures_iter(md) {
        let number = capture[1]
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .and_then(|n| n.checked_add(offset))
            .ok_or_else(|| ToolError::invalid("Invalid OCR page number."))?;
        let matched = capture
            .get(0)
            .ok_or_else(|| ToolError::internal("Missing page header."))?;
        if let Some((number, start)) = prev {
            sections.push(Page {
                number,
                text: &md[start..matched.start()],
            });
        }
        prev = Some((number, matched.end()));
    }
    let (number, start) = prev.unwrap_or((offset.saturating_add(1), 0));
    sections.push(Page {
        number,
        text: &md[start..],
    });
    Ok(sections)
}

fn image_path(key: &str) -> ToolResult<()> {
    let ext = key
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "tif" | "tiff"
    ) {
        return Err(ToolError::invalid("Unsupported OCR image path."));
    }
    store::relative(key, "ocr", &ext)
}
pub fn images(file: &str, text: &str) -> ToolResult<Vec<String>> {
    let parent = file.rsplit_once('/').map_or("ocr", |(parent, _)| parent);
    links(text, true)
        .into_iter()
        .map(|name| {
            let key = format!("{parent}/{name}");
            image_path(&key)?;
            Ok(key)
        })
        .collect()
}

/// First line of Markdown generated from the text layer of a PDF.
pub const TEXT_LAYER: &str = "<!-- Local PDF text";

/// Whether Markdown holds the text layer rather than recognized or
/// reviewed pages. Recognized pages of the same document take precedence.
pub fn is_text_layer(md: &str) -> bool {
    md.starts_with(TEXT_LAYER)
}

/// Page selection such as `3-7,10`, numbered from 1.
pub fn selection(text: &str, count: u32) -> ToolResult<BTreeSet<u32>> {
    let invalid = || {
        ToolError::invalid(format!(
            "Invalid page selection {text:?}. Use numbers and ranges such as 3-7,10 within 1-{count}."
        ))
    };
    let mut pages = BTreeSet::new();
    for item in text.split(',').map(str::trim) {
        let (first, last) = item.split_once('-').unwrap_or((item, item));
        let first: u32 = first.trim().parse().map_err(|_| invalid())?;
        let last: u32 = last.trim().parse().map_err(|_| invalid())?;
        if first == 0 || first > last || last > count {
            return Err(invalid());
        }
        pages.extend(first..=last);
    }
    Ok(pages)
}

pub struct Scan {
    pub files: Vec<Output>,
    pub covered: BTreeSet<u32>,
    /// Pages which are more than the text layer of the PDF.
    pub recognized: BTreeSet<u32>,
    pub missing_images: usize,
    pub modified: bool,
}
pub fn scan(
    root: &Path,
    files: Vec<(String, u32)>,
    count: u32,
    old: Option<&Entry>,
) -> ToolResult<Scan> {
    let mut scan = Scan {
        files: Vec::new(),
        covered: BTreeSet::new(),
        recognized: BTreeSet::new(),
        missing_images: 0,
        modified: false,
    };
    let mut layer = BTreeSet::new();
    for (markdown, offset) in files {
        let md = store::text(root, &markdown)?;
        if md.trim().is_empty() {
            return Err(conflict(format!("Empty OCR file: {markdown}")));
        }
        let mut output = Output {
            sha256: store::sha(md.as_bytes()),
            markdown,
            offset,
            images: BTreeMap::new(),
        };
        let known = if is_text_layer(&md) {
            &mut layer
        } else {
            &mut scan.recognized
        };
        for page in pages(&md, offset)? {
            if page.number > count || !known.insert(page.number) {
                return Err(conflict(format!(
                    "Unexpected or duplicate page {} in {}",
                    page.number, output.markdown
                )));
            }
        }
        for key in images(&output.markdown, &md)? {
            if store::path(root, &key)?.is_file() {
                let bytes = store::read(root, &key, store::IMAGE_LIMIT)?;
                if bytes.is_empty() {
                    scan.missing_images += 1;
                } else {
                    output.images.insert(key, store::sha(&bytes));
                }
            } else {
                scan.missing_images += 1;
            }
        }
        if let Some(saved) =
            old.and_then(|e| e.files.iter().find(|f| f.markdown == output.markdown))
        {
            scan.modified |= saved.sha256 != output.sha256
                || output
                    .images
                    .iter()
                    .any(|(path, hash)| saved.images.get(path).is_some_and(|s| s != hash));
        }
        scan.files.push(output);
    }
    scan.covered = scan.recognized.union(&layer).copied().collect();
    scan.files
        .sort_by(|a, b| (a.offset, &a.markdown).cmp(&(b.offset, &b.markdown)));
    Ok(scan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_selections_name_ranges_within_the_document() {
        let pages = |text| selection(text, 20).map(|p| p.into_iter().collect::<Vec<_>>());
        assert_eq!(pages("3-5, 10").unwrap(), [3, 4, 5, 10]);
        for bad in ["", "0", "5-3", "19-21", "a", "1,,2"] {
            assert!(pages(bad).is_err(), "{bad}");
        }
    }
}
