//! Texts over the picture: the agent's log, captions, counters and the
//! closing card, drawn as SVG.

use std::fmt::Write;

use anyhow::Result;
use resvg::{tiny_skia, usvg};
use serde::Deserialize;

use crate::script::{Format, Place};
use crate::spec::Spec;
use crate::titles::{self, Age, Stats, Title};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// Seconds after the start of the scene.
    #[serde(default)]
    pub at: f32,
    pub tool: String,
    #[serde(default)]
    pub text: Vec<String>,
    /// `bad`, `good` or empty.
    #[serde(default)]
    pub kind: String,
}

/// Where texts and board stand in a format.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    /// Size of the drawing in its own units.
    pub width: f32,
    pub height: f32,
    /// Top and bottom of the log.
    log: [f32; 2],
    /// How far right of the middle and above it the board stands, relative
    /// to the camera distance.
    pub aside: f32,
    pub rise: f32,
    /// Camera distance for a board of width 1.
    pub distance: f32,
    /// Left, top, width and height of the schematic page.
    pub page: [f32; 4],
    /// The same for the text the work started from.
    pub task: [f32; 4],
    /// Left and top of its list, distance of the lines, and columns.
    pub list: [f32; 4],
}

impl Layout {
    pub fn new(format: Format, log: bool) -> Self {
        let (width, height) = match format {
            Format::Wide => (1920., 1080.),
            Format::Tall => (1080., 1920.),
            Format::Square => (1080., 1080.),
        };
        let (aside, rise, distance) = match (format, log) {
            (Format::Wide, true) => (0.15, 0., 1.78),
            (Format::Wide, false) => (0., 0., 1.5),
            (Format::Tall, true) => (0., 0.11, 3.5),
            (Format::Tall, false) => (0., 0., 3.5),
            (Format::Square, true) => (0., 0.09, 2.3),
            (Format::Square, false) => (0., 0., 2.1),
        };
        let page = match (format, log) {
            (Format::Wide, true) => [705., 80., 1165., 920.],
            (Format::Wide, false) => [120., 130., 1680., 800.],
            (Format::Tall, true) => [60., 200., 960., 880.],
            (Format::Tall, false) => [60., 200., 960., 1480.],
            (Format::Square, true) => [60., 140., 960., 520.],
            (Format::Square, false) => [60., 140., 960., 760.],
        };
        let (task, list) = match format {
            Format::Wide => ([72., 130., 1130., 870.], [1290., 330., 88., 1.]),
            Format::Tall => ([60., 150., 960., 1130.], [80., 1390., 78., 1.]),
            Format::Square => ([60., 130., 960., 640.], [80., 840., 64., 2.]),
        };
        let log = match format {
            Format::Wide => [130., 850.],
            Format::Tall => [1190., 1660.],
            Format::Square => [690., 910.],
        };
        Self {
            width,
            height,
            log,
            aside,
            rise,
            distance,
            page,
            task,
            list,
        }
    }
}

/// A caption with its strength.
pub struct Shown {
    pub text: Vec<String>,
    pub place: Place,
    pub size: f32,
    pub opacity: f32,
}

/// What the overlay shows at one moment.
pub struct Moment<'a> {
    pub time: f32,
    /// Lines with their absolute times.
    pub lines: &'a [(f32, Line)],
    pub log: f32,
    pub counters: Vec<(&'static str, String)>,
    pub counting: f32,
    pub captions: Vec<Shown>,
    pub titles: Vec<Title>,
    pub stats: Vec<Stats>,
    /// Measures of the board: text, place and opacity.
    pub measures: Vec<(String, [f32; 2], f32)>,
    /// Colors with their names, and the opacity.
    pub legend: Option<(&'a [(String, String)], f32)>,
    /// How dark the whole picture is, for cuts.
    pub veil: f32,
    /// Opacity of the closing card.
    pub closing: f32,
    pub title: &'a str,
    pub end: Vec<String>,
    /// The text the work started from, and the time in its scene.
    pub spec: Option<(&'a Spec, f32)>,
}

pub struct Overlay {
    options: usvg::Options<'static>,
    size: (u32, u32),
    layout: Layout,
    has_log: bool,
}

const CHARACTERS_PER_SECOND: f32 = 62.;

/// Color and mark of a log entry.
fn look(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "bad" => ("#ff6a5c", "✗"),
        "good" => ("#79dcb2", "✓"),
        _ => ("#ffb38a", "›"),
    }
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Lays `map` over the frame.
pub fn blend(frame: &mut [u8], map: &tiny_skia::Pixmap, opacity: f32) {
    let opacity = (opacity.clamp(0., 1.) * 256.) as u32;
    let pixels = frame.as_chunks_mut::<4>().0.iter_mut();
    for (out, over) in pixels.zip(map.data().as_chunks::<4>().0) {
        if over[3] == 0 {
            continue;
        }
        let rest = 255 - u32::from(over[3]) * opacity / 256;
        for i in 0..3 {
            let new = u32::from(over[i]) * opacity / 256 + u32::from(out[i]) * rest / 255;
            out[i] = new.min(255) as u8;
        }
        out[3] = 255;
    }
}

impl Overlay {
    pub fn new(size: (u32, u32), layout: Layout, has_log: bool) -> Self {
        let mut options = usvg::Options::default();
        options.fontdb_mut().load_system_fonts();
        Self {
            options,
            size,
            layout,
            has_log,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn draw(&self, frame: &mut [u8], m: &Moment<'_>) -> Result<()> {
        let Layout { width, height, .. } = self.layout;
        let wide = width > height;
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" width="{width}" height="{height}" font-family="JetBrainsMono Nerd Font, JetBrains Mono, monospace" xml:space="preserve">
<defs><linearGradient id="g" {}><stop offset="0" stop-color="#0a0e13" stop-opacity=".94"/><stop offset=".72" stop-color="#0a0e13" stop-opacity=".78"/><stop offset="1" stop-color="#0a0e13" stop-opacity="0"/></linearGradient></defs>"##,
            if wide {
                ""
            } else {
                r#"x1="0" y1="1" x2="0" y2="0""#
            }
        );
        // The dark ground of the log also carries the closing card and all
        // other texts on the left.
        let strongest = |ages: &mut dyn Iterator<Item = Age>| {
            ages.filter(|a| a.visible())
                .map(Age::strength)
                .fold(0., f32::max)
        };
        let on = |place| m.titles.iter().filter(move |t| t.place == place);
        let left = strongest(
            &mut on(Place::Left)
                .map(|t| t.age)
                .chain(m.stats.iter().map(|s| s.age)),
        );
        let bottom = strongest(&mut on(Place::Bottom).map(|t| t.age));
        titles::ground(&mut svg, &self.layout, bottom)?;
        let ground = if self.has_log { m.log } else { 0. };
        let ground = ground.max(m.closing).max(left);
        if ground > 0.01 {
            let (y, w, h) = if wide {
                (0., 800., height)
            } else {
                let top = self.layout.log[0] - 160.;
                (top, width, height - top)
            };
            write!(
                svg,
                r#"<rect y="{y}" width="{w}" height="{h}" fill="url(#g)" opacity="{ground}"/>"#
            )?;
        }
        // Its dark ground lies below the name of the film.
        if let Some((names, opacity)) = &m.legend {
            titles::legend(&mut svg, names, &self.layout, *opacity)?;
        }
        write!(
            svg,
            r##"<circle cx="78" cy="83" r="7" fill="#ff9a72"/><text x="100" y="92" font-size="25" font-weight="700" fill="#f2f6f8">foilfern</text><text x="244" y="92" font-size="19" fill="#74879a">{}</text>"##,
            escape(m.title)
        )?;
        if let Some((spec, t)) = m.spec {
            spec.draw(&mut svg, &self.layout, t)?;
        }
        let feed = m.log * (1. - m.closing);
        if feed > 0.01 && self.has_log {
            self.feed(&mut svg, m, feed)?;
        } else if feed > 0.01 {
            self.line(&mut svg, m, feed)?;
        }
        for caption in m.captions.iter().filter(|c| c.opacity > 0.01) {
            self.caption(&mut svg, caption)?;
        }
        for (text, at, opacity) in &m.measures {
            titles::measure(&mut svg, text, *at, *opacity)?;
        }
        for title in &m.titles {
            title.draw(&mut svg, &self.layout, self.has_log)?;
        }
        for stats in &m.stats {
            stats.draw(&mut svg, &self.layout)?;
        }
        if m.closing > 0.01 {
            let top = if wide { 420. } else { self.layout.log[0] + 40. };
            titles::card(&mut svg, &m.end, top, m.closing)?;
        }
        if self.has_log {
            for (i, (label, value)) in m.counters.iter().enumerate() {
                let x = 72 + 180 * i;
                let (y, o) = (height - 118., m.counting);
                write!(
                    svg,
                    r##"<g opacity="{o}"><text x="{x}" y="{y}" font-size="17" fill="#74879a">{label}</text><text x="{x}" y="{}" font-size="36" font-weight="700" fill="#f2f6f8">{value}</text></g>"##,
                    y + 42.
                )?;
            }
        } else if !m.counters.is_empty() {
            // In one row at the top, out of the way of titles.
            let (x, y, anchor) = if wide {
                (width - 72., 92., "end")
            } else {
                (72., 140., "start")
            };
            write!(
                svg,
                r#"<text x="{x}" y="{y}" text-anchor="{anchor}" opacity="{}">"#,
                m.counting
            )?;
            for (i, (label, value)) in m.counters.iter().enumerate() {
                let gap = if i == 0 { "" } else { "   " };
                write!(
                    svg,
                    r##"<tspan font-size="19" fill="#74879a">{gap}{label} </tspan><tspan font-size="25" font-weight="700" fill="#f2f6f8">{value}</tspan>"##
                )?;
            }
            svg.push_str("</text>");
        }
        if m.veil > 0.004 {
            write!(
                svg,
                r##"<rect width="{width}" height="{height}" fill="#05070a" opacity="{}"/>"##,
                m.veil
            )?;
        }
        svg.push_str("</svg>");
        let tree = usvg::Tree::from_str(&svg, &self.options)?;
        let (w, h) = self.size;
        let mut map = tiny_skia::Pixmap::new(w, h).expect("frame size");
        let scale = w as f32 / width;
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut map.as_mut(),
        );
        blend(frame, &map, 1.);
        Ok(())
    }

    fn caption(&self, svg: &mut String, caption: &Shown) -> Result<()> {
        let height = self.layout.height;
        let (x, _) = titles::room(caption.place, &self.layout, self.has_log);
        let anchor = if caption.place == Place::Left {
            "start"
        } else {
            "middle"
        };
        let size = caption.size;
        let block = size * 1.35 * caption.text.len() as f32;
        let top = match caption.place {
            Place::Bottom => height - 150. - block,
            Place::Top => 170.,
            Place::Center | Place::Left => (height - block) / 2.,
        };
        for (i, line) in caption.text.iter().enumerate() {
            let y = top + size * (1. + 1.35 * i as f32) + (1. - caption.opacity) * 18.;
            let weight = if i == 0 { 700 } else { 400 };
            write!(
                svg,
                r##"<text x="{x}" y="{y}" text-anchor="{anchor}" font-size="{size}" font-weight="{weight}" fill="#f2f6f8" stroke="#0a0e13" stroke-width="{}" stroke-linejoin="round" paint-order="stroke" opacity="{}">{}</text>"##,
                size * 0.16,
                caption.opacity,
                escape(line)
            )?;
        }
        Ok(())
    }

    /// The newest entry of the log as one line at the bottom. It goes after a
    /// while, so that old news do not stay.
    fn line(&self, svg: &mut String, m: &Moment<'_>, opacity: f32) -> Result<()> {
        const STAY: f32 = 5.;
        let Some((at, line)) = m.lines.iter().rfind(|(at, _)| *at <= m.time) else {
            return Ok(());
        };
        let age = m.time - at;
        let opacity = opacity * (age / 0.2).min((STAY - age) / 0.4).clamp(0., 1.);
        if opacity <= 0.01 {
            return Ok(());
        }
        let (color, mark) = look(&line.kind);
        let text = line.text.join(" ");
        let typed = (age.max(0.) * CHARACTERS_PER_SECOND) as usize;
        let shown: String = text.chars().take(typed).collect();
        write!(
            svg,
            r##"<text x="72" y="{}" font-size="23" opacity="{opacity}"><tspan font-weight="700" fill="{color}">{mark} {}</tspan><tspan fill="#cfdbe4">  {}</tspan></text>"##,
            self.layout.height - 52.,
            escape(&line.tool),
            escape(&shown)
        )?;
        Ok(())
    }

    fn feed(&self, svg: &mut String, m: &Moment<'_>, opacity: f32) -> Result<()> {
        // The newest entry stands at the bottom and pushes the others up.
        let [top, bottom] = self.layout.log;
        let mut y = bottom;
        for (at, line) in m.lines.iter().rev().filter(|(at, _)| *at <= m.time) {
            let age = m.time - at;
            let enter = (age / 0.35).clamp(0., 1.);
            let enter = 1. - (1. - enter).powi(3);
            let height = 44. + 31. * line.text.len() as f32 + 22.;
            y -= height * enter;
            if y < top {
                break;
            }
            let fade = ((y - top) / (bottom - top) * 2.8).clamp(0., 1.) * opacity * enter;
            let (color, mark) = look(&line.kind);
            write!(
                svg,
                r#"<g opacity="{fade}"><text x="72" y="{}" font-size="22" font-weight="700" fill="{color}">{mark} {}</text>"#,
                y + 24.,
                escape(&line.tool)
            )?;
            let mut typed = ((age - 0.1).max(0.) * CHARACTERS_PER_SECOND) as usize;
            for (i, text) in line.text.iter().enumerate() {
                let shown: String = text.chars().take(typed).collect();
                typed = typed.saturating_sub(text.chars().count());
                write!(
                    svg,
                    r##"<text x="98" y="{}" font-size="21" fill="#cfdbe4">{}</text>"##,
                    y + 58. + 31. * i as f32,
                    escape(&shown)
                )?;
            }
            svg.push_str("</g>");
        }
        Ok(())
    }
}
