//! Optional local extraction of embedded text. Poppler's pdftotext preserves
//! columns in this workflow and pdftoppm renders the original page, including
//! diagrams and tables. Neither program is an OCR engine. Work only on a
//! private copy and never pass project-controlled filenames to the programs.

use super::{
    BTreeSet, ErrorKind, Path, Source, ToolError, ToolResult, catalog::TEXT_LAYER, conflict, io,
    store,
};
use std::{fs, process::Stdio, time::Duration};
use tokio::{process::Command, runtime::Handle, time::timeout};

pub(super) const DEFAULT_PAGES: u32 = 128;
pub(super) const MAX_PAGES: u32 = 500;

pub(super) struct Selection {
    pub markdown: Option<String>,
    pub pages: Vec<u32>,
    pub limited: bool,
}

fn run(stage: &Path, binary: &str, args: &[&str]) -> ToolResult<()> {
    let status = Handle::current().block_on(async {
        let mut child = Command::new(binary)
            .current_dir(stage)
            .args(args)
            .env_remove("MISTRAL_API_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                ToolError::new(ErrorKind::NotAvailable, format!("Cannot run {binary}: {e}"))
            })?;
        timeout(Duration::from_secs(120), child.wait())
            .await
            .map_err(|_| ToolError::new(ErrorKind::Cancelled, format!("{binary} timed out.")))?
            .map_err(io)
    })?;
    if !status.success() {
        return Err(ToolError::new(
            ErrorKind::Io,
            format!("{binary} exited with {status}."),
        ));
    }
    Ok(())
}

fn text_layer(text: &str, count: u32) -> ToolResult<Vec<&str>> {
    let pages: Vec<_> = text.split_terminator('\u{c}').collect();
    if pages.len() != count as usize {
        return Err(conflict(
            "PDF page count and pdftotext page boundaries differ.",
        ));
    }
    Ok(pages)
}

fn render(stage: &Path, pages: &[u32], folder: &str) -> ToolResult<()> {
    // One command per continuous run of requested pages. Never expand gaps.
    store::dir(stage, "frames", true)?;
    for group in pages.chunk_by(|a, b| *b == *a + 1) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        run(
            stage,
            "pdftoppm",
            &[
                "-f",
                &first.to_string(),
                "-l",
                &last.to_string(),
                "-scale-to",
                "1800",
                "-png",
                "input.pdf",
                "frames/page",
            ],
        )?;
    }
    // Poppler pads the page numbers to a width determined by the PDF.
    let mut missing: BTreeSet<_> = pages.iter().copied().collect();
    store::dir(stage, folder, true)?;
    for entry in fs::read_dir(stage.join("frames")).map_err(io)? {
        let name = entry.map_err(io)?.file_name();
        let name = name.to_string_lossy();
        let n = name
            .strip_prefix("page-")
            .and_then(|s| s.strip_suffix(".png"))
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|n| missing.remove(n))
            .ok_or_else(|| conflict("Unexpected page from pdftoppm."))?;
        let path = format!("frames/{name}");
        let bytes = store::read(stage, &path, store::IMAGE_LIMIT)?;
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(1800);
        limits.max_image_height = Some(1800);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        // Reject a truncated PNG even when its header and dimensions survived.
        reader
            .decode()
            .map_err(|_| conflict("Unreadable page image from pdftoppm."))?;
        let dest = store::path(stage, &format!("{folder}/page-{n:03}.png"))?;
        fs::rename(store::path(stage, &path)?, dest).map_err(io)?;
    }
    if !missing.is_empty() {
        return Err(conflict("pdftoppm did not render every requested page."));
    }
    Ok(())
}

/// Render a small explicit selection even when the PDF has no text.
/// Group adjacent pages, but keep the caller's order in the response.
pub(super) fn previews(pdf: &[u8], pages: &[u32]) -> ToolResult<Vec<Vec<u8>>> {
    let stage = tempfile::tempdir().map_err(io)?;
    store::write(stage.path(), "input.pdf", pdf, false)?;
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    render(stage.path(), &sorted, "preview")?;
    let mut total = 0;
    pages
        .iter()
        .map(|n| {
            let png = store::read(
                stage.path(),
                &format!("preview/page-{n:03}.png"),
                store::IMAGE_LIMIT,
            )?;
            total += png.len() as u64;
            if total > store::IMAGE_LIMIT {
                return Err(ToolError::invalid(
                    "Page previews exceed 16 MiB. Request fewer pages.",
                ));
            }
            Ok(png)
        })
        .collect()
}

pub(super) fn extract(
    stage: &Path,
    pdf: &[u8],
    source: &Source,
    count: u32,
    covered: &BTreeSet<u32>,
    remaining: &mut u32,
) -> ToolResult<Selection> {
    store::write(stage, "input.pdf", pdf, false)?;
    run(
        stage,
        "pdftotext",
        &[
            "-layout",
            "-enc",
            "UTF-8",
            "-eol",
            "unix",
            "input.pdf",
            "layer.txt",
        ],
    )?;
    let text = store::text(stage, "layer.txt")?;
    let layer = text_layer(&text, count)?;
    let mut pages = Vec::new();
    let mut limited = false;
    let images = format!("{}_images", source.id);
    let mut out = format!(
        "{TEXT_LAYER} (pdftotext -layout) and page images (pdftoppm), no OCR. PDF SHA-256 {} -->\n",
        store::sha(pdf),
    );
    for (number, page) in (1..=count).zip(layer) {
        if covered.contains(&number) || page.trim().is_empty() {
            continue;
        }
        if *remaining == 0 {
            limited = true;
            break;
        }
        *remaining -= 1;
        pages.push(number);
        out.push_str(&format!(
            "\n# Page {number}\n\n![Page {number}]({images}/page-{number:03}.png)\n\n"
        ));
        // An indented code block keeps ordinary PDF text literal. A data
        // sheet can itself contain Markdown, headers or relative links.
        for line in page.lines() {
            out.push_str("    ");
            out.push_str(line.trim_end());
            out.push('\n');
        }
        if out.len() as u64 > store::TEXT_LIMIT {
            return Err(ToolError::invalid(
                "Extracted Markdown exceeds the document size limit.",
            ));
        }
    }
    let markdown = if let (Some(first), Some(last)) = (pages.first(), pages.last()) {
        let markdown = if covered.is_empty() {
            source.ocr()
        } else {
            format!("ocr/{}-text-{first}-{last}.md", source.id)
        };
        let (parent, _) = markdown
            .rsplit_once('/')
            .ok_or_else(|| ToolError::invalid("Missing OCR directory."))?;
        render(stage, &pages, &format!("{parent}/{images}"))?;
        store::write(stage, &markdown, out.as_bytes(), false)?;
        Some(markdown)
    } else {
        None
    };
    Ok(Selection {
        markdown,
        pages,
        limited,
    })
}
