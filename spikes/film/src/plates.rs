//! Copper layers one after the other over the whole picture, flat and from
//! above. In a view of the finished board parts and mask hide the traces,
//! and in the pours they do not stand out. Here the traces of a layer are
//! bright, its filled areas are dark, and nothing lies above them.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use bevy::math::Vec2;
use resvg::tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

use crate::board::{Polygons, State, Trace, bounds};
use crate::film::Span;
use crate::tracks::{part, smooth};
use crate::xray::{BACK, Tint, paint};

/// Colors of the layers from the top one on, unless a script has its own.
const COLORS: [[u8; 3]; 4] = [
    [255, 138, 92],
    [104, 214, 160],
    [246, 204, 84],
    [96, 170, 255],
];
/// The board where it has no copper.
const BODY: [u8; 3] = [17, 26, 34];
const EDGE: [u8; 3] = [96, 116, 130];
/// Seconds from one page to the next.
const FADE: f32 = 0.4;
/// Share of a page during which its traces draw themselves, and the most
/// seconds this takes.
const DRAWN: f32 = 0.5;
const SLOWEST: f32 = 2.4;
/// Texts stand above the board.
const ABOVE: f32 = 0.18;
const BELOW: f32 = 0.03;
/// The same with a title there.
const TITLED: f32 = 0.2;
const SIDE: f32 = 0.03;

/// A layer, or all of them without their filled areas.
#[derive(Debug, Clone)]
pub struct Page {
    pub state: String,
    /// 0 is the top side.
    pub layer: Option<usize>,
    pub color: Option<[u8; 3]>,
    /// Nets with a color of their own.
    pub nets: Vec<Tint>,
    pub legend: Vec<(String, String)>,
    /// Width of the picture in millimeters. Default: the board fills it.
    pub across: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct Book {
    pub span: Span,
    pub pages: Vec<Page>,
    /// Whether a title stands below the board.
    pub titled: bool,
}

pub fn color(layer: usize) -> [u8; 3] {
    COLORS[layer % COLORS.len()]
}

pub fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn mix(a: [u8; 3], b: [u8; 3], share: f32) -> [u8; 3] {
    [0, 1, 2].map(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * share) as u8)
}

/// The color of filled areas on a layer.
pub fn filled(color: [u8; 3]) -> [u8; 3] {
    mix(BACK, color, 0.3)
}

impl Book {
    pub fn each(&self) -> f32 {
        self.span.time / self.pages.len().max(1) as f32
    }

    /// The page at a time, and the seconds since it came.
    pub fn at(&self, t: f32) -> (usize, f32) {
        let own = (t - self.span.start).max(0.);
        let page = ((own / self.each()) as usize).min(self.pages.len().saturating_sub(1));
        (page, own - self.each() * page as f32)
    }

    /// How much of the pictures there is, 0 to 1.
    pub fn strength(&self, t: f32) -> f32 {
        let (start, end) = (self.span.start, self.span.end());
        smooth(part(t, start, FADE)) * (1. - smooth(part(t, end - FADE, FADE)))
    }
}

/// Where the board lies in the picture. One which is taller than wide is
/// turned in a wide picture, so that it fills it. With `across` the picture
/// is that many millimeters wide instead. `below` is the share of the height
/// which stays free there.
pub fn place(
    outline: &[Vec2],
    size: (u32, u32),
    below: f32,
    across: Option<f32>,
) -> (Transform, f32) {
    let (low, high) = bounds(outline.iter().copied()).unwrap_or_default();
    let (middle, board) = ((low + high) / 2., (high - low).max(Vec2::ONE));
    let (width, height) = (size.0 as f32, size.1 as f32);
    let room = Vec2::new(width * (1. - 2. * SIDE), height * (1. - ABOVE - below));
    let turned = (board.y > board.x) == (width > height) && board.x != board.y;
    let shape = if turned {
        Vec2::new(board.y, board.x)
    } else {
        board
    };
    let scale = across.map_or_else(|| (room / shape).min_element(), |across| width / across);
    let at = Vec2::new(width / 2., height * (ABOVE + (1. - ABOVE - below) / 2.));
    let place = Transform::from_translate(-middle.x, -middle.y);
    // Pixels count downward. Neither way is a mirror image.
    let place = if turned {
        place.post_concat(Transform::from_row(0., scale, scale, 0., at.x, at.y))
    } else {
        place.post_concat(Transform::from_row(scale, 0., 0., -scale, at.x, at.y))
    };
    (place, scale)
}

struct Drawing {
    /// Board, filled areas, pads and vias.
    ground: Pixmap,
    /// Traces which the page before has too.
    old: Pixmap,
    new: Pixmap,
}

struct Pen {
    place: Transform,
    scale: f32,
}

impl Pen {
    fn fill(&self, map: &mut Pixmap, copper: &Polygons, color: [u8; 3]) {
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
            map.fill_path(&shape, &paint(color), FillRule::EvenOdd, self.place, None);
        }
    }

    fn line(&self, map: &mut Pixmap, points: &[Vec2], width: f32, color: &Paint) {
        let mut line = PathBuilder::new();
        for (i, p) in points.iter().enumerate() {
            if i == 0 {
                line.move_to(p.x, p.y);
            } else {
                line.line_to(p.x, p.y);
            }
        }
        let stroke = Stroke {
            width: width.max(2. / self.scale),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        if let Some(line) = line.finish() {
            map.stroke_path(&line, color, &stroke, self.place, None);
        }
    }

    fn dot(&self, map: &mut Pixmap, at: Vec2, radius: f32, color: [u8; 3]) {
        if let Some(circle) = PathBuilder::from_circle(at.x, at.y, radius) {
            map.fill_path(&circle, &paint(color), FillRule::Winding, self.place, None);
        }
    }
}

impl Drawing {
    fn new(
        page: &Page,
        state: &State,
        before: Option<&State>,
        size: (u32, u32),
        below: f32,
    ) -> Result<Self> {
        let (place, scale) = self::place(&state.outline, size, below, page.across);
        let pen = Pen { place, scale };
        let clear = || Pixmap::new(size.0, size.1).context("size");
        let mut ground = clear()?;
        let [r, g, b] = BACK;
        ground.fill(resvg::tiny_skia::Color::from_rgba8(r, g, b, 255));
        let body: clipper::Path = state
            .outline
            .iter()
            .map(|p| clipper::IntPoint::new((p.x * 1e6) as i64, (p.y * 1e6) as i64))
            .collect();
        pen.fill(&mut ground, &vec![body], BODY);
        pen.line(&mut ground, &state.outline, 0.12, &paint(EDGE));
        let own = |layer| page.color.unwrap_or_else(|| color(layer));
        if let Some(layer) = page.layer {
            pen.fill(&mut ground, state.copper(layer), filled(own(layer)));
        }
        let last = state.inner.len() + 1;
        let sides = [(1, last), (0, 0)];
        for (side, layer) in sides {
            if page.layer.is_none_or(|l| l == layer) {
                // Pads are where parts sit. They tell what a trace leads to.
                let share = if page.layer.is_some() { 0.62 } else { 0.4 };
                let pads = mix(BODY, own(layer), share);
                pen.fill(&mut ground, &state.sides[side].pads, pads);
            }
        }
        let known: BTreeSet<_> = before
            .into_iter()
            .flat_map(|state| state.traces.iter().map(Trace::key))
            .collect();
        let (mut old, mut new) = (clear()?, clear()?);
        let mut traces: Vec<_> = state
            .traces
            .iter()
            .map(|trace| (state.layer(trace), trace))
            .filter(|(layer, _)| page.layer.is_none_or(|l| l == *layer))
            .collect();
        // The top side lies above the others, and colored nets above all.
        let tint = |trace: &Trace| page.nets.iter().find(|t| t.nets.contains(&trace.net));
        traces.sort_by_key(|(layer, trace)| (tint(trace).is_some(), std::cmp::Reverse(*layer)));
        for (layer, trace) in traces {
            let color = tint(trace).map_or_else(|| own(layer), |t| t.color);
            let map = if known.contains(&trace.key()) {
                &mut old
            } else {
                &mut new
            };
            pen.line(map, &[trace.a, trace.b], trace.width, &paint(color));
        }
        for via in &state.vias {
            let ring = page
                .layer
                .map_or([150, 164, 172], |l| mix(own(l), [255; 3], 0.45));
            pen.dot(&mut ground, via.at, via.size / 2., ring);
            pen.dot(&mut ground, via.at, via.hole / 2., BACK);
        }
        Ok(Self { ground, old, new })
    }
}

pub struct Plates {
    book: Book,
    drawings: Vec<Drawing>,
}

impl Plates {
    pub fn new(book: &Book, states: &BTreeMap<String, State>, size: (u32, u32)) -> Result<Self> {
        let mut drawings = Vec::new();
        for (i, page) in book.pages.iter().enumerate() {
            let before = i.checked_sub(1).map(|i| &book.pages[i]);
            // Only the same look at another state shows what is new.
            let before = before.filter(|b| b.layer == page.layer);
            let before = before.map(|b| &states[&b.state]);
            let below = if book.titled { TITLED } else { BELOW };
            let state = &states[&page.state];
            drawings.push(Drawing::new(page, state, before, size, below)?);
        }
        Ok(Self {
            book: book.clone(),
            drawings,
        })
    }

    /// Lays the picture over the frame.
    pub fn draw(&self, frame: &mut [u8], width: u32, t: f32) {
        let strength = self.book.strength(t);
        if strength <= 0. {
            return;
        }
        let share = (strength * 256.) as u32;
        let (page, own) = self.book.at(t);
        let now = &self.drawings[page];
        let last = page.checked_sub(1).map(|i| &self.drawings[i]);
        let turn = (smooth(part(own, 0., FADE)) * 256.) as u32;
        let wide = width as f32;
        let time = (self.book.each() * DRAWN).min(SLOWEST);
        let front = wide * 1.08 * smooth(part(own, FADE * 0.6, time));
        let row = width as usize;
        let over = |pixel: &mut [u32; 3], map: &Pixmap, i: usize, hot: u32| {
            let color = &map.data()[i * 4..i * 4 + 4];
            let cover = u32::from(color[3]);
            if cover == 0 {
                return;
            }
            for (p, c) in pixel.iter_mut().zip(color) {
                let c = u32::from(*c);
                let c = c + (cover - c.min(cover)) * hot / 256;
                *p = c + *p * (255 - cover) / 255;
            }
        };
        for (i, out) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = (i % row) as f32;
            let base = |map: &Pixmap| [0, 1, 2].map(|c| u32::from(map.data()[i * 4 + c]));
            let mut pixel = base(&now.ground);
            over(&mut pixel, &now.old, i, 0);
            if x < front {
                // The front is white-hot and cools down behind it.
                let away = ((front - x) / (wide * 0.07)).min(1.);
                over(&mut pixel, &now.new, i, ((1. - away).powi(2) * 230.) as u32);
            }
            if turn < 256
                && let Some(last) = last
            {
                let mut old = base(&last.ground);
                over(&mut old, &last.old, i, 0);
                over(&mut old, &last.new, i, 0);
                for (p, o) in pixel.iter_mut().zip(old) {
                    *p = (*p * turn + o * (256 - turn)) / 256;
                }
            }
            for (o, p) in out.iter_mut().zip(pixel) {
                *o = ((p.min(255) * share + u32::from(*o) * (256 - share)) / 256) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use resvg::tiny_skia::Point;

    #[test]
    fn a_tall_board_is_turned_and_not_mirrored() {
        let outline = |x: f32, y: f32| {
            let corners = [(0., 0.), (x, 0.), (x, y), (0., y), (0., 0.)];
            corners.map(|(x, y)| Vec2::new(x, y)).to_vec()
        };
        let size = (1920, 1080);
        for (board, turned) in [((60., 100.), true), ((120., 100.), false)] {
            let (_, fixed) = place(&outline(board.0, board.1), size, BELOW, Some(192.));
            assert_eq!(fixed, 10.);
            let (place, scale) = place(&outline(board.0, board.1), size, BELOW, None);
            let at = |x, y| {
                let mut p = Point::from_xy(x, y);
                place.map_point(&mut p);
                Vec2::new(p.x, p.y)
            };
            let (zero, right, up) = (at(0., 0.), at(board.0, 0.), at(0., board.1));
            // Counterclockwise on the board is counterclockwise in the picture.
            assert!((right - zero).perp_dot(up - zero) < 0.);
            assert_eq!((up - zero).x.abs() > 1., turned);
            for corner in [zero, right, up, at(board.0, board.1)] {
                assert!(corner.x > 50. && corner.x < 1870., "{corner}");
                assert!(corner.y > 190. && corner.y < 1060., "{corner}");
            }
            // It fills one direction.
            let shown = (at(board.0, board.1) - zero).abs();
            assert!(shown.x > 1750. || shown.y > 840., "{shown} {scale}");
        }
    }

    #[test]
    fn pages_share_the_time_of_the_scene() {
        let page = |layer| Page {
            state: "a".to_owned(),
            layer: Some(layer),
            color: None,
            nets: Vec::new(),
            legend: Vec::new(),
            across: None,
        };
        let book = Book {
            span: Span {
                start: 10.,
                time: 8.,
            },
            pages: vec![page(0), page(1)],
            titled: false,
        };
        assert_eq!(book.at(10.5), (0, 0.5));
        assert_eq!(book.at(15.), (1, 1.));
        assert_eq!(book.at(18.).0, 1);
        assert_eq!((book.strength(9.9), book.strength(14.)), (0., 1.));
    }
}
