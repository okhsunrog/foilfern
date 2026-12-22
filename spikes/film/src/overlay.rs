//! The agent's log beside the board, drawn as SVG over each frame.

use std::fmt::Write;

use anyhow::Result;
use resvg::{tiny_skia, usvg};
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// Seconds after the start of the stage.
    pub at: f32,
    pub tool: String,
    pub text: Vec<String>,
    /// `bad`, `good` or empty.
    #[serde(default)]
    pub kind: String,
}

pub struct Overlay {
    options: usvg::Options<'static>,
    size: (u32, u32),
}

/// What the overlay shows at one moment.
pub struct Moment<'a> {
    pub time: f32,
    /// Lines with their absolute times.
    pub lines: &'a [(f32, Line)],
    pub clock: f32,
    pub traces: usize,
    pub vias: usize,
    /// Opacity of the closing card.
    pub closing: f32,
    pub title: &'a str,
    pub end: &'a [String],
}

const WIDTH: f32 = 1920.;
const HEIGHT: f32 = 1080.;
const CHARACTERS_PER_SECOND: f32 = 62.;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Lays `map` over the frame.
pub fn blend(frame: &mut [u8], map: &tiny_skia::Pixmap, opacity: f32) {
    let opacity = (opacity.clamp(0., 1.) * 256.) as u32;
    let pixels = frame.as_chunks_mut::<4>().0.iter_mut();
    for (out, over) in pixels.zip(map.data().as_chunks::<4>().0) {
        let rest = 255 - u32::from(over[3]) * opacity / 256;
        for i in 0..3 {
            let new = u32::from(over[i]) * opacity / 256 + u32::from(out[i]) * rest / 255;
            out[i] = new.min(255) as u8;
        }
        out[3] = 255;
    }
}

impl Overlay {
    pub fn new(width: u32, height: u32) -> Self {
        let mut options = usvg::Options::default();
        options.fontdb_mut().load_system_fonts();
        Self {
            options,
            size: (width, height),
        }
    }

    pub fn draw(&self, frame: &mut [u8], m: &Moment<'_>) -> Result<()> {
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {HEIGHT}" width="{WIDTH}" height="{HEIGHT}" font-family="JetBrainsMono Nerd Font, JetBrains Mono, monospace" xml:space="preserve">
<defs><linearGradient id="g"><stop offset="0" stop-color="#0a0e13" stop-opacity=".94"/><stop offset=".72" stop-color="#0a0e13" stop-opacity=".78"/><stop offset="1" stop-color="#0a0e13" stop-opacity="0"/></linearGradient></defs>
<rect width="800" height="{HEIGHT}" fill="url(#g)"/>
<circle cx="78" cy="83" r="7" fill="#ff9a72"/>
<text x="100" y="92" font-size="25" font-weight="700" fill="#f2f6f8">foilfern</text>
<text x="244" y="92" font-size="19" fill="#74879a">{}</text>"##,
            escape(m.title)
        );
        let feed = 1. - m.closing;
        if feed > 0.01 {
            self.feed(&mut svg, m, feed)?;
        }
        if m.closing > 0.01 {
            for (i, line) in m.end.iter().enumerate() {
                let (size, weight, color) = if i == 0 {
                    (54, 700, "#f2f6f8")
                } else {
                    (27, 400, "#a9bac8")
                };
                let y = 440. + if i == 0 { 0. } else { 34. + 46. * i as f32 };
                let shift = (1. - m.closing) * 26.;
                write!(
                    svg,
                    r#"<text x="72" y="{}" font-size="{size}" font-weight="{weight}" fill="{color}" opacity="{}">{}</text>"#,
                    y + shift,
                    m.closing,
                    escape(line)
                )?;
            }
        }
        let minutes = m.clock as u32 / 60;
        let seconds = m.clock as u32 % 60;
        for (x, label, value) in [
            (72, "elapsed", format!("{minutes:02}:{seconds:02}")),
            (262, "traces", m.traces.to_string()),
            (432, "vias", m.vias.to_string()),
        ] {
            write!(
                svg,
                r##"<text x="{x}" y="962" font-size="17" fill="#74879a">{label}</text><text x="{x}" y="1004" font-size="36" font-weight="700" fill="#f2f6f8">{value}</text>"##
            )?;
        }
        svg.push_str("</svg>");
        let tree = usvg::Tree::from_str(&svg, &self.options)?;
        let (w, h) = self.size;
        let mut map = tiny_skia::Pixmap::new(w, h).expect("frame size");
        let scale = w as f32 / WIDTH;
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut map.as_mut(),
        );
        blend(frame, &map, 1.);
        Ok(())
    }

    fn feed(&self, svg: &mut String, m: &Moment<'_>, opacity: f32) -> Result<()> {
        // The newest entry stands at the bottom and pushes the others up.
        let mut y = 850.;
        for (at, line) in m.lines.iter().rev().filter(|(at, _)| *at <= m.time) {
            let age = m.time - at;
            let enter = (age / 0.35).clamp(0., 1.);
            let enter = 1. - (1. - enter).powi(3);
            let height = 44. + 31. * line.text.len() as f32 + 22.;
            y -= height * enter;
            if y < 130. {
                break;
            }
            let fade = ((y - 130.) / 260.).clamp(0., 1.) * opacity * enter;
            let (color, mark) = match line.kind.as_str() {
                "bad" => ("#ff6a5c", "✗"),
                "good" => ("#79dcb2", "✓"),
                _ => ("#ffb38a", "›"),
            };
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
