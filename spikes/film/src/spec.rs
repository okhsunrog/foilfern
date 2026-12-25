//! The text the work started from: a page that fills with lines, a marker
//! over the passages that matter, and a list of them beside the page.

use std::fmt::Write;

use anyhow::{Context, Result, ensure};

use crate::overlay::{Layout, escape};
use crate::script::{Format, Task};
use crate::tracks::{part, smooth};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Title,
    Heading,
    Bullet,
    Text,
}

#[derive(Debug)]
struct Row {
    text: String,
    kind: Kind,
    /// First row of its bullet or paragraph.
    first: bool,
    /// Distance from the top of the text in lines.
    y: f32,
}

#[derive(Debug)]
struct Passage {
    label: String,
    /// Row, first column and number of columns.
    parts: Vec<(usize, usize, usize)>,
    /// Seconds after the start of the scene.
    at: f32,
}

#[derive(Debug)]
pub struct Spec {
    rows: Vec<Row>,
    marks: Vec<Passage>,
    name: String,
    columns: usize,
    time: f32,
}

/// Width of a letter of the font, relative to its size.
const ADVANCE: f32 = 0.6;
/// Seconds the marker takes, and in which the page goes away.
const STROKE: f32 = 0.3;
const LEAVE: f32 = 0.6;

/// The row of a table as a sentence, `None` for the line below its head.
fn table_row(line: &str) -> Option<String> {
    let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
    let rule = |cell: &&str| cell.chars().all(|c| matches!(c, '-' | ':' | ' '));
    let (first, others) = cells.split_first()?;
    let others: Vec<_> = others.iter().copied().filter(|c| !c.is_empty()).collect();
    match others.is_empty() {
        _ if cells.iter().all(rule) => None,
        true => Some((*first).to_owned()),
        false => Some(format!("{first}: {}", others.join(", "))),
    }
}

/// Paragraphs, headings, bullets and rows of tables with their lines joined.
fn blocks(text: &str) -> Vec<(Kind, String)> {
    let mut out: Vec<(Kind, String)> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        let line = line.replace("**", "").replace('`', "");
        let words = line.trim();
        if words.starts_with('|') {
            out.extend(table_row(words).map(|row| (Kind::Bullet, row)));
            open = false;
            continue;
        }
        let deeper = words.trim_start_matches('#');
        let start = if words.is_empty() {
            open = false;
            continue;
        } else if let Some(title) = words.strip_prefix("# ") {
            Some((Kind::Title, title))
        } else if words.starts_with("##") && deeper.starts_with(' ') {
            Some((Kind::Heading, deeper.trim_start()))
        } else {
            let bullet = words.strip_prefix("- ").or(words.strip_prefix("* "));
            bullet.map(|b| (Kind::Bullet, b))
        };
        match start {
            Some((kind, words)) => {
                out.push((kind, words.to_owned()));
                open = kind == Kind::Bullet;
            }
            None if open => {
                let (_, text) = out.last_mut().expect("an open block");
                text.push(' ');
                text.push_str(words);
            }
            None => {
                out.push((Kind::Text, words.to_owned()));
                open = true;
            }
        }
    }
    out
}

/// Breaks a text into rows. Returns the first letter of each and its text.
fn wrap(text: &str, columns: usize) -> Vec<(usize, String)> {
    let mut rows: Vec<(usize, String)> = vec![(0, String::new())];
    let mut at = 0;
    for word in text.split(' ') {
        let length = word.chars().count();
        let row = &mut rows.last_mut().expect("a row").1;
        let used = row.chars().count();
        if used > 0 && used + 1 + length > columns {
            rows.push((at, word.to_owned()));
        } else {
            if used > 0 {
                row.push(' ');
            }
            row.push_str(word);
        }
        at += length + 1;
    }
    rows
}

impl Spec {
    /// `grid` is the length of a half beat; marks fall on it.
    pub fn load(task: &Task, format: Format, time: f32, grid: Option<f32>) -> Result<Self> {
        let text =
            std::fs::read_to_string(&task.file).with_context(|| task.file.display().to_string())?;
        let name = task.file.file_name().unwrap_or_default();
        let name = name.to_string_lossy().into_owned();
        Self::new(&text, name, task, format, time, grid)
    }

    fn new(
        text: &str,
        name: String,
        task: &Task,
        format: Format,
        time: f32,
        grid: Option<f32>,
    ) -> Result<Self> {
        let columns = match format {
            Format::Wide => 74,
            Format::Tall => 46,
            Format::Square => 60,
        };
        let blocks = blocks(text);
        ensure!(!blocks.is_empty(), "{name} is empty");
        let mut rows = Vec::new();
        // First letter, text and first row of each block.
        let mut places = Vec::new();
        let mut y = 0.;
        for (i, (kind, text)) in blocks.iter().enumerate() {
            y += match kind {
                _ if i == 0 => 0.,
                Kind::Title | Kind::Heading => 0.9,
                Kind::Text => 0.5,
                Kind::Bullet => 0.12,
            };
            let lines = wrap(text, columns - 2);
            places.push((rows.len(), lines.clone()));
            for (k, (_, text)) in lines.into_iter().enumerate() {
                rows.push(Row {
                    text,
                    kind: *kind,
                    first: k == 0,
                    y,
                });
                y += 1.;
            }
            if matches!(kind, Kind::Title | Kind::Heading) {
                y += 0.35;
            }
        }
        let mut marks = Vec::new();
        // Marks follow the text, so the search goes on where the last one was.
        let (mut block, mut letter) = (0, 0);
        let count = task.marks.len();
        for (i, mark) in task.marks.iter().enumerate() {
            let words = mark.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let found = (block..blocks.len()).find_map(|b| {
                let text = &blocks[b].1;
                let from = if b == block { letter } else { 0 };
                let skipped: String = text.chars().skip(from).collect();
                let at = skipped.find(&words)?;
                Some((b, from + skipped[..at].chars().count()))
            });
            let (b, start) = found
                .with_context(|| format!("{name} has no {words:?} after the mark before it"))?;
            let end = start + words.chars().count();
            (block, letter) = (b, end);
            let (first, lines) = &places[b];
            let parts = lines
                .iter()
                .enumerate()
                .filter_map(|(k, (from, text))| {
                    let length = text.chars().count();
                    let a = start.max(*from);
                    let b = end.min(from + length);
                    (a < b).then(|| (first + k, a - from, b - a))
                })
                .collect();
            let steps = count.max(2) as f32 - 1.;
            let at = time * (0.2 + 0.55 * i as f32 / steps);
            marks.push(Passage {
                label: mark.label.clone().unwrap_or(words),
                parts,
                at: grid.map_or(at, |g| (at / g).round() * g),
            });
        }
        Ok(Self {
            rows,
            marks,
            name,
            columns,
            time,
        })
    }

    /// When the row appears.
    fn reveal(&self, row: usize) -> f32 {
        0.15 + self.time * 0.32 * row as f32 / self.rows.len() as f32
    }

    /// When lines appear, for their sound.
    pub fn lines(&self) -> impl Iterator<Item = f32> {
        (0..self.rows.len()).map(|i| self.reveal(i))
    }

    /// When passages are marked.
    pub fn marked(&self) -> impl Iterator<Item = f32> {
        self.marks.iter().map(|m| m.at)
    }

    /// When the page goes away.
    pub fn leaves(&self) -> f32 {
        self.time - LEAVE
    }

    /// Draws the page `t` seconds after the start of its scene.
    pub fn draw(&self, svg: &mut String, layout: &Layout, t: f32) -> Result<()> {
        let leave = smooth(part(t, self.leaves(), LEAVE));
        if leave >= 1. {
            return Ok(());
        }
        let [left, top, width, height] = layout.task;
        let enter = smooth(part(t, 0., 0.35));
        let inset = 44.;
        let size = (width - 2. * inset) / (self.columns as f32 * ADVANCE);
        let line = size * 1.42;
        let head = 74.;
        // The marked passage stays in the middle of the page.
        let view = height - head - 30.;
        // The last line ends above the shade at the lower edge.
        let total = (self.rows.last().map_or(0., |r| r.y) + 3.2) * line;
        let deepest = (total - view).max(0.);
        let scroll = self.marks.iter().fold(0., |now: f32, m| {
            let y = self.rows[m.parts[0].0].y * line;
            let to = (y - view * 0.5).clamp(0., deepest);
            now + (to - now) * smooth(part(t, m.at - 0.45, 0.55))
        });
        let shift = -170. * leave + 40. * (1. - enter);
        write!(
            svg,
            r##"<g opacity="{}" transform="translate({shift} 0)"><defs><clipPath id="p"><rect x="{left}" y="{}" width="{width}" height="{view}"/></clipPath><linearGradient id="f" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#0f151c" stop-opacity="0"/><stop offset="1" stop-color="#0f151c"/></linearGradient></defs><rect x="{left}" y="{top}" width="{width}" height="{height}" rx="14" fill="#0f151c" stroke="#263340" stroke-width="1.5"/><text x="{}" y="{}" font-size="22" font-weight="700" fill="#ffb38a">{}</text><path d="M{left} {} h{width}" stroke="#1e2933"/><g clip-path="url(#p)">"##,
            enter * (1. - leave),
            top + head,
            left + inset,
            top + 45.,
            escape(&self.name),
            top + head - 6.,
        )?;
        let place = |row: usize, column: usize| {
            let indent = if matches!(self.rows[row].kind, Kind::Bullet) {
                2
            } else {
                0
            };
            let x = left + inset + (column + indent) as f32 * size * ADVANCE;
            (
                x,
                top + head + 14. + (self.rows[row].y + 0.8) * line - scroll,
            )
        };
        for (i, row) in self.rows.iter().enumerate() {
            let f = part(t, self.reveal(i), 0.22);
            let (x, y) = place(i, 0);
            if f <= 0. || y < top || y > top + height + line {
                continue;
            }
            let (color, weight) = match row.kind {
                Kind::Title => ("#f2f6f8", 700),
                Kind::Heading => ("#79dcb2", 700),
                Kind::Bullet | Kind::Text => ("#aebcc8", 400),
            };
            let x = x + 14. * (1. - smooth(f));
            if row.kind == Kind::Bullet && row.first {
                write!(
                    svg,
                    r##"<circle cx="{}" cy="{}" r="3.4" fill="#ff9a72" opacity="{f}"/>"##,
                    x - 1.3 * size * ADVANCE,
                    y - size * 0.32
                )?;
            }
            write!(
                svg,
                r#"<text x="{x}" y="{y}" font-size="{size}" font-weight="{weight}" fill="{color}" opacity="{f}">{}</text>"#,
                escape(&row.text)
            )?;
        }
        for mark in &self.marks {
            let drawn = part(t, mark.at, STROKE);
            if drawn <= 0. {
                continue;
            }
            let letters: usize = mark.parts.iter().map(|p| p.2).sum();
            let mut done = 0;
            for (row, column, count) in &mark.parts {
                let f = ((drawn * letters as f32 - done as f32) / *count as f32).clamp(0., 1.);
                done += count;
                let (x, y) = place(*row, *column);
                let full = *count as f32 * size * ADVANCE;
                let text: String = self.rows[*row]
                    .text
                    .chars()
                    .skip(*column)
                    .take((*count as f32 * f).round() as usize)
                    .collect();
                write!(
                    svg,
                    r##"<rect x="{}" y="{}" width="{}" height="{}" rx="4" fill="#ff9a72" opacity=".3"/><text x="{x}" y="{y}" font-size="{size}" font-weight="700" fill="#fff4ee">{}</text>"##,
                    x - 5.,
                    y - size * 0.98,
                    (full + 10.) * f,
                    size * 1.32,
                    escape(&text)
                )?;
            }
        }
        // Lines fade out at the lower edge.
        write!(
            svg,
            r#"</g><rect x="{}" y="{}" width="{}" height="70" fill="url(#f)"/>"#,
            left + 2.,
            top + head + view - 56.,
            width - 4.
        )?;
        self.list(svg, layout, t)?;
        svg.push_str("</g>");
        Ok(())
    }

    /// The marked passages as a list beside the page.
    fn list(&self, svg: &mut String, layout: &Layout, t: f32) -> Result<()> {
        let [left, top, step, columns] = layout.list;
        let columns = columns as usize;
        for (i, mark) in self.marks.iter().enumerate() {
            let age = t - mark.at - STROKE * 0.6;
            if age <= 0. {
                continue;
            }
            let f = part(age, 0., 0.4);
            // Jumps in with a little too much way.
            let u = f - 1.;
            let jump = 1. + 2.2 * u * u * u + 1.2 * u * u;
            let x = left + (i % columns) as f32 * 470. - 70. * (1. - jump);
            let y = top + (i / columns) as f32 * step;
            let flash = 1. - part(age, 0.1, 0.7);
            write!(
                svg,
                r##"<g opacity="{}"><circle cx="{}" cy="{}" r="{}" fill="#ff9a72" opacity="{}"/><circle cx="{}" cy="{}" r="9" fill="none" stroke="#ff9a72" stroke-width="3"/><text x="{}" y="{y}" font-size="30" font-weight="700" fill="#f2f6f8">{}</text></g>"##,
                part(age, 0., 0.15),
                x + 9.,
                y - 10.,
                9. + 26. * (1. - flash),
                0.5 * flash,
                x + 9.,
                y - 10.,
                x + 38.,
                escape(&mark.label)
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::Mark;

    const TEXT: &str = "# Task: adapter\n\nBuild a board\nfrom scratch.\n\n## Board\n\n- Two layers, not larger\n  than 45 × 30 mm.\n- GND pour.\n";

    fn spec(marks: &[&str]) -> Result<Spec> {
        let marks = marks.iter().map(|m| Mark {
            text: (*m).to_owned(),
            label: None,
        });
        let task = Task {
            file: "SPEC.md".into(),
            marks: marks.collect(),
        };
        Spec::new(TEXT, "SPEC.md".into(), &task, Format::Tall, 6., Some(0.3))
    }

    #[test]
    fn lines_of_a_block_are_joined_and_wrapped_again() {
        let spec = spec(&[]).unwrap();
        let rows: Vec<_> = spec.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            rows,
            [
                "Task: adapter",
                "Build a board from scratch.",
                "Board",
                "Two layers, not larger than 45 × 30 mm.",
                "GND pour."
            ]
        );
    }

    #[test]
    fn rows_of_a_table_become_sentences() {
        let text = "### Targets\n\n| Item | Rev A |\n|---|---:|\n| Battery | **12S** | 50.4 V |\n| PCB | |\nEnd.";
        let expected = [
            (Kind::Heading, "Targets"),
            (Kind::Bullet, "Item: Rev A"),
            (Kind::Bullet, "Battery: 12S, 50.4 V"),
            (Kind::Bullet, "PCB"),
            (Kind::Text, "End."),
        ];
        let found = blocks(text);
        let found: Vec<_> = found.iter().map(|(k, t)| (*k, t.as_str())).collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn marks_are_found_in_order_and_fall_on_the_beat() {
        let spec = spec(&["Two layers", "than 45 × 30 mm", "GND"]).unwrap();
        assert_eq!(spec.marks[1].parts, [(3, 23, 15)]);
        for at in spec.marked() {
            assert!(((at / 0.3).round() * 0.3 - at).abs() < 1e-4, "{at}");
        }
        assert!(spec.marks.windows(2).all(|m| m[0].at < m[1].at));
        assert!(spec.marks[2].at + STROKE < spec.leaves());
    }

    #[test]
    fn a_missing_mark_is_named() {
        let error = |marks: &[&str]| spec(marks).unwrap_err().to_string();
        assert!(error(&["USB-C"]).contains("has no \"USB-C\""));
        // This one is there, but before the other.
        assert!(error(&["GND", "Two layers"]).contains("Two layers"));
    }

    #[test]
    fn long_marks_span_rows() {
        let rows = wrap("one two three four", 9);
        assert_eq!(
            rows,
            [
                (0, "one two".into()),
                (8, "three".into()),
                (14, "four".into())
            ]
        );
    }
}
