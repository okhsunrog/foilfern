//! Large type: titles whose lines rise from behind an edge, numbers which
//! count up, and names of colors. Drawn as SVG over the picture.

use std::fmt::Write;

use anyhow::Result;

use crate::overlay::{Layout, escape};
use crate::script::{Place, Tone};

/// The type of titles. The log and the counters keep their typewriter.
const FACE: &str = "Inter Display, Inter, Helvetica Neue, Arial, sans-serif";
const PAPER: &str = "#f3f7f9";
const SOFT: &str = "#a9bac8";
/// Seconds a line takes to rise, and between two lines.
const RISE: f32 = 0.5;
const STEP: f32 = 0.12;
/// Seconds a text takes to leave.
const LEAVE: f32 = 0.3;
/// Mean width of a letter by the size of the type.
const LETTER: f32 = 0.54;
/// Left edge of everything on the left.
const LEFT: f32 = 72.;

impl Tone {
    pub fn color(self) -> &'static str {
        match self {
            Self::Good => "#83f0b6",
            Self::Bad => "#ff8159",
            Self::Plain => PAPER,
        }
    }
}

/// When a text is seen: seconds since it came and until it goes.
#[derive(Debug, Clone, Copy)]
pub struct Age {
    pub since: f32,
    pub left: f32,
}

impl Age {
    pub fn visible(self) -> bool {
        self.since > 0. && self.left > 0.
    }
    /// 0 while it is away, 1 while it stands.
    pub fn strength(self) -> f32 {
        (self.since / RISE).min(self.left / LEAVE).clamp(0., 1.)
    }
}

pub struct Title {
    pub lines: Vec<String>,
    pub place: Place,
    pub size: f32,
    pub tone: Tone,
    pub age: Age,
}

pub struct Stats {
    /// Value, label and tone.
    pub items: Vec<(String, String, Tone)>,
    pub note: Vec<String>,
    pub age: Age,
}

/// Text in parts; those between asterisks stand out.
fn parts(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let parts = text.split('*').enumerate();
    parts
        .map(|(i, part)| (part, i % 2 == 1))
        .filter(|(part, _)| !part.is_empty())
}

/// Text without its marks.
pub fn plain(text: &str) -> String {
    text.replace('*', "")
}

/// About how wide a line is.
pub fn width(text: &str, size: f32) -> f32 {
    plain(text).chars().count() as f32 * size * LETTER
}

/// Left edge or middle of a text and the width it can take.
pub fn room(place: Place, layout: &Layout, panel: bool) -> (f32, f32) {
    let wide = layout.width > layout.height;
    match place {
        Place::Left if wide => (LEFT, layout.width * 0.46),
        Place::Left => (LEFT, layout.width - 2. * LEFT),
        // Beside the log, if there is one on the left.
        _ if panel && wide => (1290., 1140.),
        _ => (layout.width / 2., layout.width - 2. * LEFT),
    }
}

/// A line that comes up from behind an edge.
struct Rising<'a> {
    text: &'a str,
    at: [f32; 2],
    middle: bool,
    size: f32,
    weight: u32,
    color: &'a str,
    accent: &'a str,
    /// Seconds since it started.
    since: f32,
    opacity: f32,
}

impl Rising<'_> {
    fn draw(&self, svg: &mut String) -> Result<()> {
        if self.since <= 0. || self.opacity <= 0.01 {
            return Ok(());
        }
        let Self { size, .. } = *self;
        let [x, y] = self.at;
        let rest = (1. - self.since / RISE).max(0.).powi(4);
        // Every line needs a window of its own.
        let id = format!("w{}", svg.len());
        write!(
            svg,
            r#"<clipPath id="{id}"><rect x="-4000" y="{}" width="12000" height="{}"/></clipPath><g clip-path="url(#{id})" opacity="{}"><text x="{x}" y="{}" text-anchor="{}" font-family="{FACE}" font-size="{size}" font-weight="{}" letter-spacing="{}" fill="{}">"#,
            y - size * 1.02,
            size * 1.34,
            self.opacity,
            y + rest * size * 1.4,
            if self.middle { "middle" } else { "start" },
            self.weight,
            size * -0.012,
            self.color,
        )?;
        for (part, stands_out) in parts(self.text) {
            let color = if stands_out { self.accent } else { self.color };
            write!(svg, r#"<tspan fill="{color}">{}</tspan>"#, escape(part))?;
        }
        svg.push_str("</text></g>");
        Ok(())
    }
}

/// Dark ground for texts at the bottom.
pub fn ground(svg: &mut String, layout: &Layout, strength: f32) -> Result<()> {
    let Layout { width, height, .. } = *layout;
    if strength <= 0.01 {
        return Ok(());
    }
    write!(
        svg,
        r##"<linearGradient id="b" x1="0" y1="1" x2="0" y2="0"><stop offset="0" stop-color="#0a0e13" stop-opacity=".96"/><stop offset=".5" stop-color="#0a0e13" stop-opacity=".78"/><stop offset="1" stop-color="#0a0e13" stop-opacity="0"/></linearGradient><rect y="{}" width="{width}" height="{}" fill="url(#b)" opacity="{strength}"/>"##,
        height * 0.62,
        height * 0.38,
    )?;
    Ok(())
}

impl Title {
    pub fn draw(&self, svg: &mut String, layout: &Layout, panel: bool) -> Result<()> {
        if !self.age.visible() {
            return Ok(());
        }
        let Self { size, .. } = *self;
        let (x, _) = room(self.place, layout, panel);
        let step = size * 1.14;
        let block = step * self.lines.len() as f32;
        let wide = layout.width > layout.height;
        let top = match self.place {
            Place::Bottom => layout.height - 128. - block,
            Place::Top => 170.,
            Place::Center => (layout.height - block) / 2.,
            Place::Left if wide => (layout.height - block) / 2. - 10.,
            // Tall pictures have their room below the board.
            Place::Left => layout.height * 0.62,
        };
        for (i, line) in self.lines.iter().enumerate() {
            Rising {
                text: line,
                at: [x, top + size * 0.95 + step * i as f32],
                middle: self.place != Place::Left,
                size,
                weight: 600,
                color: PAPER,
                accent: self.tone.color(),
                since: self.age.since - STEP * i as f32,
                opacity: (self.age.left / LEAVE).min(1.),
            }
            .draw(svg)?;
        }
        Ok(())
    }
}

/// A number on its way from zero. Whatever is around it stays.
fn counted(value: &str, progress: f32) -> String {
    let digits: String = value.chars().filter(char::is_ascii_digit).collect();
    let start = value.find(|c: char| c.is_ascii_digit());
    let (Some(start), Ok(number)) = (start, digits.parse::<u32>()) else {
        return value.to_owned();
    };
    // Only whole numbers count, 27.5 or 42 × 25 stay as they are.
    if value.get(start..start + digits.len()) != Some(&digits) {
        return value.to_owned();
    }
    let now = (number as f32 * progress).round() as u32;
    value.replacen(&digits, &now.to_string(), 1)
}

impl Stats {
    pub fn draw(&self, svg: &mut String, layout: &Layout) -> Result<()> {
        if !self.age.visible() {
            return Ok(());
        }
        const NUMBER: f32 = 148.;
        const NOTE: f32 = 40.;
        let wide = layout.width > layout.height;
        // A square has no room for a column, there they stand side by side.
        let beside = layout.width == layout.height;
        let label_size = if beside { 34. } else { 42. };
        let opacity = (self.age.left / LEAVE).min(1.);
        let row = NUMBER * 0.86 + label_size * 2.6;
        let rows = if beside { 1 } else { self.items.len() };
        let notes = NOTE * 1.35 * self.note.len() as f32;
        let block = row * rows as f32 + notes;
        let top = if wide {
            (layout.height - block) / 2.
        } else {
            layout.height * 0.6
        };
        let (mut x, mut y) = (LEFT, top + NUMBER * 0.8);
        for (i, (value, label, tone)) in self.items.iter().enumerate() {
            let since = self.age.since - 0.3 * i as f32;
            let progress = 1. - (1. - (since / 0.9).clamp(0., 1.)).powi(3);
            for (text, y, size, weight, color, since) in [
                (
                    counted(value, progress),
                    y,
                    NUMBER,
                    700,
                    tone.color(),
                    since,
                ),
                (
                    label.clone(),
                    y + label_size * 1.35,
                    label_size,
                    500,
                    PAPER,
                    since - STEP,
                ),
            ] {
                Rising {
                    text: &text,
                    at: [x, y],
                    middle: false,
                    size,
                    weight,
                    color,
                    accent: color,
                    since,
                    opacity,
                }
                .draw(svg)?;
            }
            if beside {
                x += width(value, NUMBER * 1.1).max(width(label, label_size)) + 48.;
            } else {
                y += row;
            }
        }
        for (i, line) in self.note.iter().enumerate() {
            Rising {
                text: line,
                at: [LEFT, top + block - notes + NOTE * (1.1 + 1.35 * i as f32)],
                middle: false,
                size: NOTE,
                weight: 500,
                color: SOFT,
                accent: Tone::Bad.color(),
                since: self.age.since - 0.3 * self.items.len() as f32 - STEP * i as f32,
                opacity,
            }
            .draw(svg)?;
        }
        Ok(())
    }
}

/// The closing card: a title and the lines below it.
pub fn card(svg: &mut String, lines: &[String], top: f32, strength: f32) -> Result<()> {
    for (i, line) in lines.iter().enumerate() {
        let (size, weight, color, y) = if i == 0 {
            (76., 600, PAPER, 0.)
        } else {
            (32., 500, SOFT, 44. + 50. * i as f32)
        };
        Rising {
            text: line,
            at: [LEFT, top + y],
            middle: false,
            size,
            weight,
            color,
            accent: Tone::Good.color(),
            since: strength * (RISE + STEP * lines.len() as f32) - STEP * i as f32,
            opacity: 1.,
        }
        .draw(svg)?;
    }
    Ok(())
}

/// What the colors of a picture mean, in a row below the name of the film.
pub fn legend(
    svg: &mut String,
    names: &[(String, String)],
    layout: &Layout,
    opacity: f32,
) -> Result<()> {
    let mut x = LEFT;
    // In narrow pictures the counters have a row between them.
    let y = if layout.width > layout.height {
        150.
    } else {
        192.
    };
    write!(
        svg,
        r##"<linearGradient id="t" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#0a0e13" stop-opacity=".95"/><stop offset=".7" stop-color="#0a0e13" stop-opacity=".85"/><stop offset="1" stop-color="#0a0e13" stop-opacity="0"/></linearGradient><rect width="4000" height="{}" fill="url(#t)" opacity="{opacity}"/>"##,
        y + 80.
    )?;
    for (color, name) in names {
        write!(
            svg,
            r#"<g opacity="{opacity}"><rect x="{x}" y="{}" width="44" height="12" rx="6" fill="{color}"/><text x="{}" y="{y}" font-family="{FACE}" font-size="28" font-weight="500" fill="{PAPER}">{}</text></g>"#,
            y - 16.,
            x + 60.,
            escape(name)
        )?;
        x += 60. + width(name, 28.) + 60.;
    }
    Ok(())
}

/// A measure of the board at its line.
pub fn measure(svg: &mut String, text: &str, [x, y]: [f32; 2], opacity: f32) -> Result<()> {
    write!(
        svg,
        r##"<text x="{x}" y="{}" text-anchor="middle" font-family="{FACE}" font-size="46" font-weight="600" fill="{PAPER}" stroke="#0a0e13" stroke-opacity=".7" stroke-width="7" stroke-linejoin="round" paint-order="stroke" opacity="{opacity}">{}</text>"##,
        y + 16.,
        escape(text)
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asterisks_mark_the_words_which_stand_out() {
        let of = |text| parts(text).collect::<Vec<_>>();
        assert_eq!(of("17 vias → *9*"), [("17 vias → ", false), ("9", true)]);
        assert_eq!(of("*all*"), [("all", true)]);
        assert_eq!(plain("a *b* c"), "a b c");
    }

    #[test]
    fn numbers_count_and_other_values_stay() {
        assert_eq!(counted("143", 0.5), "72");
        assert_eq!(counted("84%", 1.), "84%");
        assert_eq!(counted("~200 ms", 0.), "~0 ms");
        assert_eq!(counted("42 × 25", 0.1), "42 × 25");
        assert_eq!(counted("none", 0.1), "none");
    }
}
