//! A schematic page, exported as SVG by an output job, that draws itself:
//! symbols first, then wires, then texts, each from left to right.

use std::path::Path;

use anyhow::{Context, Result};
use resvg::{tiny_skia, usvg};
use tiny_skia::{Color, FillRule, Paint, PathSegment, Pixmap, Stroke, StrokeDash, Transform};
use usvg::Node;

use crate::overlay;

/// Seconds until the page is complete.
pub const DRAWING: f32 = 3.9;

struct Item {
    path: tiny_skia::Path,
    fill: Option<Color>,
    stroke: Option<(Color, f32)>,
    length: f32,
    start: f32,
}

pub struct Sheet {
    items: Vec<Item>,
    /// Drawn area of the page.
    area: tiny_skia::Rect,
}

/// The colors of a printed page on a dark table.
fn dark(paint: &usvg::Paint, wire: &mut bool) -> Color {
    let usvg::Paint::Color(c) = paint else {
        return Color::WHITE;
    };
    let (r, g, b) = match (c.red, c.green, c.blue) {
        (0x80, 0, 0) => (0xf0, 0x92, 0x70),
        (0, 0x80, 0) => {
            *wire = true;
            (0x66, 0xd9, 0xa6)
        }
        (0, 0x5a, 0xb4) => (0x74, 0xb8, 0xff),
        (0, 0, 0x80) => (0x9d, 0xb8, 0xff),
        (0x80, 0x80, 0) => (0x52, 0x63, 0x75),
        (0xff, 0xff, 0xe1) => (0x1a, 0x22, 0x2c),
        _ => (0xb6, 0xc5, 0xd2),
    };
    Color::from_rgba8(r, g, b, 255)
}

fn length(path: &tiny_skia::Path) -> f32 {
    let (mut at, mut total) = (tiny_skia::Point::zero(), 0.);
    let mut first = at;
    for s in path.segments() {
        let to = match s {
            PathSegment::MoveTo(p) => {
                (at, first) = (p, p);
                continue;
            }
            PathSegment::LineTo(p) | PathSegment::QuadTo(_, p) | PathSegment::CubicTo(_, _, p) => p,
            PathSegment::Close => first,
        };
        total += at.distance(to);
        at = to;
    }
    total
}

impl Sheet {
    pub fn load(file: &Path) -> Result<Self> {
        let mut options = usvg::Options::default();
        options.fontdb_mut().load_system_fonts();
        let tree = usvg::Tree::from_data(&std::fs::read(file)?, &options)?;
        let mut items = Vec::new();
        let width = tree.size().width();
        collect(tree.root(), false, width, &mut items);
        let bounds = items
            .iter()
            .map(|i| i.path.bounds())
            .reduce(|a, b| {
                tiny_skia::Rect::from_ltrb(
                    a.left().min(b.left()),
                    a.top().min(b.top()),
                    a.right().max(b.right()),
                    a.bottom().max(b.bottom()),
                )
                .unwrap_or(a)
            })
            .context("empty schematic page")?;
        Ok(Self {
            items,
            area: bounds,
        })
    }

    /// Draws the page at `t` seconds, `leave` of the way out.
    pub fn draw(&self, frame: &mut [u8], size: (u32, u32), t: f32, leave: f32) {
        if leave >= 1. {
            return;
        }
        let mut map = Pixmap::new(size.0, size.1).expect("frame size");
        let unit = size.0 as f32 / 1920.;
        // The place right of the log.
        let (left, top, width, height) = (705., 80., 1165., 920.);
        let fit = (width / self.area.width()).min(height / self.area.height());
        let zoom = fit * (0.965 + 0.035 * (t / 5.).min(1.)) * (1. + 0.10 * leave * leave);
        let transform = Transform::from_translate(
            -(self.area.left() + self.area.width() / 2.),
            -(self.area.top() + self.area.height() / 2.),
        )
        .post_scale(zoom, zoom)
        .post_translate(left + width / 2., top + height / 2.)
        .post_scale(unit, unit);
        for item in &self.items {
            let f = ((t - item.start) / 0.55).clamp(0., 1.);
            if f <= 0. {
                continue;
            }
            let f = 1. - (1. - f).powi(2);
            let paint = |mut color: Color, alpha: f32| {
                color.apply_opacity(alpha);
                let mut paint = Paint::default();
                paint.set_color(color);
                paint.anti_alias = true;
                paint
            };
            if let Some(color) = item.fill {
                map.fill_path(
                    &item.path,
                    &paint(color, f),
                    FillRule::Winding,
                    transform,
                    None,
                );
            }
            if let Some((color, width)) = item.stroke {
                let stroke = Stroke {
                    width: width.max(1.2 / zoom),
                    line_cap: tiny_skia::LineCap::Round,
                    line_join: tiny_skia::LineJoin::Round,
                    dash: (f < 1.)
                        .then(|| StrokeDash::new(vec![item.length * f, item.length + 1.], 0.))
                        .flatten(),
                    ..Default::default()
                };
                map.stroke_path(&item.path, &paint(color, 1.), &stroke, transform, None);
            }
        }
        overlay::blend(frame, &map, 1. - leave);
    }
}

fn collect(group: &usvg::Group, text: bool, width: f32, out: &mut Vec<Item>) {
    for node in group.children() {
        match node {
            Node::Group(g) => collect(g, text, width, out),
            Node::Text(t) => collect(t.flattened(), true, width, out),
            Node::Path(p) => {
                let Some(path) = p.data().clone().transform(p.abs_transform()) else {
                    continue;
                };
                let scale = p.abs_transform().get_scale().0;
                let mut wire = false;
                let fill = p.fill().map(|f| dark(f.paint(), &mut wire));
                let stroke = p
                    .stroke()
                    .map(|s| (dark(s.paint(), &mut wire), s.width().get() * scale));
                let wave = if text {
                    1.7
                } else if wire {
                    1.05
                } else {
                    0.1
                };
                let at = (path.bounds().left() / width).clamp(0., 1.);
                out.push(Item {
                    length: length(&path).max(0.01),
                    start: wave + 1.55 * at,
                    path,
                    fill,
                    stroke,
                });
            }
            Node::Image(_) => {}
        }
    }
}
