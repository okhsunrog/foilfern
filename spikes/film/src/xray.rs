//! A flat look through the board from above: the copper of one side, a few
//! nets in their own colors, and what another state changed about it. It
//! shows what no view of the finished board can, such as a gap in the ground
//! below a fast trace.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use bevy::math::Vec2;
use resvg::tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

use crate::board::{Polygons, State, Trace};
use crate::film::Span;
use crate::tracks::{part, smooth};

pub const BACK: [u8; 3] = [11, 17, 23];
/// Copper without a color of its own, which is mostly ground.
pub const GROUND: &str = "#15554a";
const RING: [u8; 3] = [160, 200, 184];
/// Seconds the picture takes to come and to go.
const FADE: f32 = 0.35;
/// Share of the scene after which the second state comes, and its seconds.
pub const TURN: f32 = 0.47;
pub const WIPE: f32 = 1.1;
/// Seconds light takes along the whole picture.
const RUN: f32 = 1.9;

/// Nets with a common color.
#[derive(Debug, Clone)]
pub struct Tint {
    pub nets: Vec<String>,
    pub color: [u8; 3],
}

/// What an X-ray shows.
#[derive(Debug, Clone)]
pub struct View {
    pub span: Span,
    pub from: String,
    pub to: Option<String>,
    pub nets: Vec<Tint>,
    /// Look at the copper of the top side instead of the bottom.
    pub top: bool,
    /// Middle of the picture and its width in millimeters.
    pub center: Vec2,
    pub width: f32,
    pub legend: Vec<(String, String)>,
}

/// The copper of a state on the side the view is about, and the listed nets
/// on the other one.
struct Plate {
    side: Pixmap,
    across: Pixmap,
}

pub struct Xray {
    span: Span,
    before: Plate,
    after: Option<Plate>,
}

pub fn paint([r, g, b]: [u8; 3]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, 255));
    paint.anti_alias = true;
    paint
}

/// `#rrggbb` as bytes. The script has been checked before.
pub fn bytes(color: &str) -> [u8; 3] {
    let value = u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap_or(0xff_ff_ff);
    [value >> 16, value >> 8, value].map(|v| v as u8)
}

impl Plate {
    fn new(state: &State, view: &View, size: (u32, u32)) -> Result<Self> {
        let mut side = Pixmap::new(size.0, size.1).context("size")?;
        let mut across = side.clone();
        let [r, g, b] = BACK;
        side.fill(Color::from_rgba8(r, g, b, 255));
        // Millimeters with Y upward become pixels. Titles stand below, so the
        // middle is a little higher than that of the picture.
        let scale = size.0 as f32 / view.width;
        let place = Transform::from_translate(-view.center.x, -view.center.y)
            .post_scale(scale, -scale)
            .post_translate(size.0 as f32 / 2., size.1 as f32 * 0.45);
        let fill = |map: &mut Pixmap, copper: &Polygons, color| {
            let mut shape = PathBuilder::new();
            for path in copper {
                for (i, p) in path.iter().enumerate() {
                    let (x, y) = (p.x as f32 / 1e6, p.y as f32 / 1e6);
                    if i == 0 {
                        shape.move_to(x, y);
                    } else {
                        shape.line_to(x, y);
                    }
                }
                shape.close();
            }
            if let Some(shape) = shape.finish() {
                map.fill_path(&shape, &paint(color), FillRule::EvenOdd, place, None);
            }
        };
        let copper = &state.sides[usize::from(!view.top)].copper;
        fill(&mut side, copper, bytes(GROUND));
        // A pour has the color of its net, darker than the traces.
        for pour in state.pours.iter().filter(|p| p.top == view.top) {
            if let Some(tint) = view.nets.iter().find(|t| t.nets.contains(&pour.net)) {
                let color = tint.color.map(|c| (u16::from(c) * 5 / 8) as u8);
                fill(&mut side, &pour.copper, color);
            }
        }
        let draw = |map: &mut Pixmap, trace: &Trace, color| {
            let mut line = PathBuilder::new();
            line.move_to(trace.a.x, trace.a.y);
            line.line_to(trace.b.x, trace.b.y);
            let stroke = Stroke {
                width: trace.width.max(2. / scale),
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            if let Some(line) = line.finish() {
                map.stroke_path(&line, &paint(color), &stroke, place, None);
            }
        };
        // The first net is what the picture is about, it lies on top. Others
        // are pale where they run on the other side, they cut nothing here.
        for (i, tint) in view.nets.iter().enumerate().rev() {
            let own = state.traces.iter().filter(|t| tint.nets.contains(&t.net));
            let (near, far): (Vec<_>, Vec<_>) =
                own.partition(|t| t.top == view.top && t.inside == 0.);
            let ground = bytes(GROUND);
            let pale =
                |c: usize| ((u16::from(tint.color[c]) * 2 + u16::from(ground[c]) * 3) / 5) as u8;
            for trace in far {
                if i == 0 {
                    draw(&mut across, trace, tint.color);
                } else {
                    draw(&mut side, trace, [pale(0), pale(1), pale(2)]);
                }
            }
            for trace in near {
                draw(&mut side, trace, tint.color);
            }
        }
        for via in &state.vias {
            for (radius, color) in [(via.size / 2., RING), (via.hole / 2., BACK)] {
                if let Some(circle) = PathBuilder::from_circle(via.at.x, via.at.y, radius) {
                    side.fill_path(&circle, &paint(color), FillRule::Winding, place, None);
                }
            }
        }
        Ok(Self { side, across })
    }
}

impl Xray {
    pub fn new(view: &View, states: &BTreeMap<String, State>, size: (u32, u32)) -> Result<Self> {
        let film = |name: &String| Plate::new(&states[name], view, size);
        Ok(Self {
            span: view.span,
            before: film(&view.from)?,
            after: view.to.as_ref().map(film).transpose()?,
        })
    }

    /// Lays the picture over the frame.
    pub fn draw(&self, frame: &mut [u8], width: u32, t: f32) {
        let span = self.span;
        let strength = strength(span, t);
        if strength <= 0. {
            return;
        }
        let share = (strength * 256.) as u32;
        let wide = width as f32;
        // The nets above draw themselves from the left.
        let shown = wide * smooth(part(t, span.start + 0.2, (span.time * 0.22).min(1.4)));
        let turn = span.start + span.time * TURN;
        let cut = match &self.after {
            Some(_) => wide * smooth(part(t, turn, WIPE)),
            None => 0.,
        };
        let calm = if self.after.is_some() {
            turn + WIPE + 0.2
        } else {
            span.start + (span.time * 0.22).min(1.4) + 0.4
        };
        let light = (t > calm).then(|| (t - calm) % RUN / RUN * wide * 1.2 - wide * 0.1);
        let row = width as usize;
        let films = [Some(&self.before), self.after.as_ref()];
        for (i, out) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = (i % row) as f32;
            let done = x < cut;
            let film = films[usize::from(done)].unwrap_or(&self.before);
            let side = &film.side.data()[i * 4..i * 4 + 4];
            let across = &film.across.data()[i * 4..i * 4 + 4];
            let over = if x < shown { u32::from(across[3]) } else { 0 };
            let spark = match light {
                Some(at) if over > 0 && x < at => {
                    let away = (at - x) / (wide * 0.09);
                    ((1. - away).max(0.).powi(2) * 230.) as u32 * over / 255
                }
                _ => 0,
            };
            // The edge between the states.
            let edge = cut > 0. && cut < wide && (x - cut).abs() < 2.5;
            for c in 0..3 {
                let mut new = if edge {
                    240
                } else if over > 0 {
                    u32::from(across[c]) + u32::from(side[c]) * (255 - over) / 255
                } else {
                    u32::from(side[c])
                };
                new += (255_u32.saturating_sub(new)) * spark / 255;
                out[c] = ((new.min(255) * share + u32::from(out[c]) * (256 - share)) / 256) as u8;
            }
        }
    }
}

/// How much of the picture there is, 0 to 1.
pub fn strength(span: Span, t: f32) -> f32 {
    smooth(part(t, span.start, FADE)) * (1. - smooth(part(t, span.end() - FADE, FADE)))
}
