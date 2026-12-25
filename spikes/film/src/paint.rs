//! Draws the film at one moment onto the stage.

use std::f32::consts::FRAC_PI_2;

use anyhow::Result;
use bevy::math::{Quat, Vec2, Vec3};
use bevy::prelude::Transform;
use foilfern_render3d::SurfaceRole;

use crate::board::{Trace, Via, bounds};
use crate::film::{Cards, Film, Flight, LANDING};
use crate::growth::{Growth, Pierce};
use crate::overlay::{Layout, Moment, Overlay, Shown};
use crate::plates::Plates;
use crate::script::{Action, Format, Place, Scene};
use crate::shapes::{self, Triangles};
use crate::stage::{LENS, Look, Stage};
use crate::titles::{Age, Stats, Title};
use crate::tracks::{part, smooth};
use crate::xray::{self, Xray};

const COPPER: Look = Look::metal([0.90, 0.58, 0.30, 1.]);
const GOLD: Look = Look::metal([0.96, 0.78, 0.44, 1.]);
/// Pads which leave the picture to the traces.
const DULL: Look = Look::flat([0.36, 0.33, 0.27, 1.]);
/// Drawing colors of the two sides, until the pour turns them into copper.
const SIDES: [Look; 2] = [
    Look::flat([0.92, 0.40, 0.22, 1.]),
    Look::flat([0.16, 0.42, 0.95, 1.]),
];
/// Light of finished traces. The bottom ones shine through the board.
const CALM: [f32; 2] = [0.10, 1.5];
const LIGHTS: [[f32; 3]; 2] = [[1.0, 0.42, 0.18], [0.20, 0.52, 1.0]];
const FIRE: [f32; 3] = [1.0, 0.07, 0.04];
const EMBER: [f32; 3] = [1., 0.7, 0.3];

/// How long ago the head passed, with the glow of that piece.
const TRAIL: [(f32, f32, f32); 4] = [
    (0., 0.06, 16.),
    (0.06, 0.2, 6.),
    (0.2, 0.5, 2.),
    (0.5, 1.1, 0.6),
];
/// The spark at the end of a growing trace.
const SPARK: f32 = 42.;

const SIDE_NAMES: [&str; 2] = ["top", "bottom"];

fn mix(a: Look, b: Look, t: f32) -> Look {
    let f = |x: f32, y: f32| x + (y - x) * t;
    Look {
        color: std::array::from_fn(|i| f(a.color[i], b.color[i])),
        glow: std::array::from_fn(|i| f(a.glow[i], b.glow[i])),
        metallic: f(a.metallic, b.metallic),
        roughness: f(a.roughness, b.roughness),
    }
}

/// Falls, touches down and bounces once.
fn fall(t: f32) -> f32 {
    if t < LANDING {
        1. - (t / LANDING).powi(2)
    } else {
        let u = (t - LANDING) / (1. - LANDING);
        0.045 * 4. * u * (1. - u)
    }
}

/// Heights of all layers at one moment.
struct Levels {
    thickness: f32,
    copper: [f32; 2],
    mask: [f32; 2],
    silk: [f32; 2],
    body: f32,
    parts: f32,
    /// Copper layers inside the board, and the distance between these and the
    /// slabs of the board while the layers are apart.
    inner: usize,
    gap: f32,
}

impl Levels {
    /// Height `offset` above the board on one side, moved by the lift of a
    /// layer, and the normal there.
    fn at(&self, side: usize, lift: [f32; 2], offset: f32) -> (f32, f32) {
        if side == 0 {
            (self.thickness + offset + lift[0], 1.)
        } else {
            (-offset + lift[1], -1.)
        }
    }

    /// Like [`Self::at`] for a trace, which can be inside the board.
    fn of(&self, trace: &Trace, lift: [f32; 2], offset: f32) -> (f32, f32) {
        let (z, up) = self.at(usize::from(!trace.top), lift, offset);
        (z + trace.inside, up)
    }

    /// The copper layer of a trace, counted from above.
    fn layer(&self, trace: &Trace) -> usize {
        if trace.top {
            return 0;
        }
        let depth = 1. - trace.inside / self.thickness;
        (depth * (self.inner + 1) as f32).round() as usize
    }

    /// The slabs between the copper layers from above: their lower and upper
    /// height in the closed board and how far they moved.
    fn slabs(&self) -> impl Iterator<Item = [f32; 3]> {
        let count = self.inner + 1;
        let height = move |i: usize| self.thickness * (1. - i as f32 / count as f32);
        (0..count).map(move |i| {
            let lift = self.gap * (self.inner as f32 - 2. * i as f32);
            [height(i + 1), height(i), self.body + lift]
        })
    }
}

#[derive(Default)]
struct Vias {
    rings: [Triangles; 2],
    fresh: [Triangles; 2],
    holes: [Triangles; 2],
    barrels: Triangles,
    heads: Triangles,
    waves: Triangles,
}

impl Vias {
    fn ring(&mut self, v: &Via, side: usize, scale: f32, hot: bool, levels: &Levels) {
        if scale <= 0. {
            return;
        }
        let r = v.size / 2. * scale;
        let (z, up) = levels.at(side, levels.copper, 0.05);
        let rings = if hot {
            &mut self.fresh
        } else {
            &mut self.rings
        };
        rings[side].disc(v.at, r, z, up);
        self.holes[side].disc(v.at, r * v.hole / v.size, z + up * 0.01, up);
    }

    fn whole(&mut self, v: &Via, levels: &Levels) {
        for side in [0, 1] {
            self.ring(v, side, 1., false, levels);
        }
        let ends = [0, 1].map(|side| levels.at(side, levels.copper, 0.04).0);
        self.barrels.tube(v.at, v.hole * 0.62, ends[1], ends[0]);
    }

    /// A via `age` seconds after it started to grow.
    fn growing(&mut self, p: &Pierce, age: f32, levels: &Levels) {
        let pop = |age: f32| part(age, 0., 0.1) * (1. + 1.3 * (-7. * age).exp());
        if p.time <= 0. {
            let scale = pop(age);
            for side in [0, 1] {
                self.ring(&p.via, side, scale, age < 0.35, levels);
            }
            if age > 0.1 {
                let ends = [0, 1].map(|side| levels.at(side, levels.copper, 0.04).0);
                self.barrels
                    .tube(p.via.at, p.via.hole * 0.62, ends[1], ends[0]);
            }
            return;
        }
        let (enter, exit) = if p.from_top { (0, 1) } else { (1, 0) };
        let f = age / p.time;
        self.ring(&p.via, enter, pop(age), age < p.time + 0.15, levels);
        // The barrel runs through the board.
        let (from, to) = (
            levels.at(enter, levels.copper, 0.04).0,
            levels.at(exit, levels.copper, 0.04).0,
        );
        let head = from + (to - from) * smooth(part(f, 0.08, 0.84));
        let radius = p.via.hole * 0.62;
        self.barrels
            .tube(p.via.at, radius, from.min(head), from.max(head));
        if f < 1. {
            let tail = head - (head - from).clamp(-0.5, 0.5);
            self.heads
                .tube(p.via.at, radius * 1.12, tail.min(head), tail.max(head));
            let (_, up) = levels.at(exit, levels.copper, 0.);
            self.heads.disc(p.via.at, radius * 1.12, head, up);
        }
        // The other side lights up where it comes out.
        let out = age - p.time * 0.9;
        if out > 0. {
            self.ring(&p.via, exit, pop(out), out < 0.4, levels);
            let u = out / 0.5;
            if u < 1. {
                let r = p.via.size * (0.5 + 1.5 * u);
                let (z, up) = levels.at(exit, levels.copper, 0.07);
                self.waves
                    .ring(p.via.at, r, r + 0.16 * (1. - u) * (1. - u), z, up);
            }
        }
    }
}

/// Growing traces: settled copper, the glowing trail and the spark.
#[derive(Default)]
struct Front {
    settled: [Triangles; 2],
    trail: [[Triangles; 2]; 4],
    sparks: [Triangles; 2],
}

impl Front {
    fn grow(&mut self, g: &Growth, own: f32, settles: bool, line: impl Fn(&mut Triangles, &Trace)) {
        let side = usize::from(!g.trace.top);
        let time = (g.end - g.start).max(1e-3);
        let (a, b) = (g.trace.a, g.trace.b);
        let piece = |young: f32, old: f32, out: &mut Triangles| {
            let from = ((own - old - g.start) / time).clamp(0., 1.);
            let to = ((own - young - g.start) / time).clamp(0., 1.);
            if to > from {
                let mut trace = g.trace.clone();
                (trace.a, trace.b) = (a.lerp(b, from), a.lerp(b, to));
                line(out, &trace);
            }
        };
        if settles {
            piece(TRAIL[3].1, 1e6, &mut self.settled[side]);
        }
        for (bin, (young, old, _)) in TRAIL.iter().enumerate() {
            piece(*young, *old, &mut self.trail[bin][side]);
        }
    }

    fn spark(&mut self, g: &Growth, own: f32, levels: &Levels) {
        if own <= g.start || own >= g.end {
            return;
        }
        let side = usize::from(!g.trace.top);
        let at = g
            .trace
            .a
            .lerp(g.trace.b, (own - g.start) / (g.end - g.start));
        let (z, up) = levels.of(&g.trace, levels.copper, 0.06);
        let flicker = 1. + 0.18 * (own * 47. + g.trace.a.x * 9.).sin();
        self.sparks[side].disc(at, (g.trace.width * 0.62).max(0.17) * flicker, z, up);
    }
}

/// Seconds solder takes to rise at a part.
const WETTING: f32 = 0.4;

/// Name of the solder of a part on one side.
fn solder(part: &str, top: bool) -> String {
    format!("{part} solder {}", SIDE_NAMES[usize::from(!top)])
}

/// Distance between an inner copper layer and the next slab of the board per
/// millimeter of `explode`, like that of the outer layers.
const SLAB_GAP: f32 = 0.7;

/// Room between the layers side by side, more in height for their names, and
/// the distance of a name from its layer.
const CARD_GAP: Vec2 = Vec2::new(7., 13.);
const CARD_NAME: f32 = 5.2;
/// Copper of the layers side by side: darker, so that its traces stand out.
const CARD_COPPER: Look = Look {
    color: [0.70, 0.42, 0.20, 1.],
    glow: [0.; 3],
    metallic: 0.55,
    roughness: 0.46,
};
/// Traces on the copper of the top and of the other layers.
const CARD_TRACES: [Look; 2] = [
    Look::flat([0.80, 0.08, 0.03, 1.]),
    Look::flat([0.02, 0.17, 0.66, 1.]),
];
/// Their width, which leaves the gaps between neighbors open.
const CARD_TRACE: f32 = 0.8;
/// How high parts fly before they are gone.
const AWAY: f32 = 95.;

/// The card of an outer side, if the layers lie side by side.
fn outer(cards: &[Vec3], side: usize) -> Option<Vec3> {
    if side == 0 {
        cards.first().copied()
    } else {
        cards.last().copied()
    }
}

/// Seconds of a cut through black on each side.
const DIP: f32 = 0.24;
/// Distance of the measures from the edge of the board, and of their texts.
const RULE: f32 = 2.;
const RULE_TEXT: f32 = 4.2;

pub struct Painter<'a> {
    film: &'a Film,
    layout: Layout,
    overlay: Overlay,
    xrays: Vec<Xray>,
    plates: Vec<Plates>,
}

impl<'a> Painter<'a> {
    pub fn new(film: &'a Film, stage: &mut Stage) -> Result<Self> {
        let panel = film.has_panel();
        let format = film.script.format;
        let mut layout = Layout::new(format, panel);
        // Texts on the left push the schematic aside.
        let beside = |s: &&Scene| match &s.action {
            Action::Stats(_) => true,
            Action::Title(t) => t.place == Place::Left,
            _ => false,
        };
        if let Some((_, span)) = &film.sheet
            && film
                .script
                .scenes
                .iter()
                .filter(beside)
                .any(|s| s.start < span.end() && s.end() > span.start)
        {
            layout.page = Layout::new(format, true).page;
        }
        let last = film.state(film.state_at(f32::MAX));
        for p in last.device_parts() {
            stage.body(&p.name, p);
        }
        for p in last.joints() {
            stage.body(&solder(&p.name, p.normals[0][2] > 0.), p);
        }
        let size = stage.size();
        let xrays = film.xrays.iter();
        let xrays = xrays.map(|view| Xray::new(view, &film.states, size));
        let plates = film.books.iter();
        let plates = plates.map(|book| Plates::new(book, &film.states, size));
        Ok(Self {
            film,
            layout,
            overlay: Overlay::new(size, layout, panel),
            xrays: xrays.collect::<Result<_>>()?,
            plates: plates.collect::<Result<_>>()?,
        })
    }

    /// The finished picture `t` seconds after the start of the film.
    pub fn picture(&self, stage: &mut Stage, t: f32) -> Result<Vec<u8>> {
        self.apply(stage, t)?;
        self.finish(stage.frame()?, t)
    }

    /// Puts schematic and texts over the board.
    pub fn finish(&self, mut frame: Vec<u8>, t: f32) -> Result<Vec<u8>> {
        let size = self.overlay.size();
        if let Some((pages, span)) = &self.film.sheet
            && t > span.start
            && t < span.end() + 0.25
        {
            let each = span.time.max(0.1) / pages.len() as f32;
            let now = (((t - span.start) / each) as usize).min(pages.len() - 1);
            let own = t - span.start - each * now as f32;
            let (drawn, leave) = if pages.len() == 1 {
                let leave = part(t, span.end() - 0.7, 0.95);
                (own * 5.4 / each - 0.4, leave)
            } else {
                // Each page is complete for half of its time, so that a
                // viewer can stop the film and read it.
                let leave = if now + 1 < pages.len() {
                    part(own, each - 0.12, 0.12)
                } else {
                    part(t, span.end() - 0.15, 0.4)
                };
                (own * 9.5 / each, leave)
            };
            pages[now].draw(&mut frame, size, &self.layout, drawn, smooth(leave));
        }
        for xray in &self.xrays {
            xray.draw(&mut frame, size.0, t);
        }
        for plates in &self.plates {
            plates.draw(&mut frame, size.0, t);
        }
        self.overlay.draw(&mut frame, &self.moment(t)?)?;
        // Fine grain hides the steps of the dark gradients after encoding.
        let mut noise = (t * 1000.) as u32 | 1;
        for pixel in frame.as_chunks_mut::<4>().0 {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let grain = (noise % 4) as i16 - 1;
            for c in &mut pixel[..3] {
                *c = (i16::from(*c) + grain).clamp(0, 255) as u8;
            }
            pixel[3] = 255;
        }
        Ok(frame)
    }

    fn levels(&self, t: f32) -> Levels {
        let tracks = &self.film.tracks;
        let base = self.film.state(&self.film.base);
        let inner = base.inner.len();
        // Layers inside the board need room between the outer ones.
        let gap = if inner > 0 {
            SLAB_GAP * tracks.get("explode", t)
        } else {
            0.
        };
        let more = gap * inner as f32;
        let both = |layer: &str| {
            let lift = |side: &str| tracks.lift(&format!("{layer}.{side}"), t);
            [lift("top") + more, lift("bottom") - more]
        };
        Levels {
            thickness: base.thickness,
            copper: both("copper"),
            mask: both("mask"),
            silk: both("silk"),
            body: tracks.lift("body", t),
            parts: tracks.lift("parts", t) + more,
            inner,
            gap,
        }
    }

    /// Place of the whole board. It keeps clear of the table.
    fn board(&self, t: f32, levels: &Levels) -> Transform {
        let get = |name: &str| self.film.tracks.get(name, t);
        let turn = Quat::from_rotation_z(get("board.turn").to_radians())
            * Quat::from_rotation_x(get("board.tilt").to_radians())
            // Like a page, so that the print on the other side is upright.
            * Quat::from_rotation_y(get("board.flip").to_radians());
        let (center, _) = self.film.center();
        let pivot = center.extend(levels.thickness / 2.);
        let outline = &self.film.state(&self.film.base).outline;
        let (low, high) = bounds(outline.iter().copied()).unwrap_or_default();
        let bottom = levels.silk[1].min(levels.copper[1]).min(levels.body) - 0.5;
        let top = levels.thickness + 4. + levels.parts.max(levels.silk[0]);
        let mut deepest = f32::MAX;
        for x in [low.x, high.x] {
            for y in [low.y, high.y] {
                for z in [bottom, top] {
                    let p = pivot + turn * (Vec3::new(x, y, z) - pivot);
                    deepest = deepest.min(p.z);
                }
            }
        }
        let lift = get("board.lift") + (-6. - deepest).max(0.);
        Transform::from_translation(pivot - turn * pivot + Vec3::Z * lift).with_rotation(turn)
    }

    /// Where a point of the board is in the picture, in units of the layout.
    fn project(&self, p: Vec3, t: f32) -> [f32; 2] {
        let levels = self.levels(t);
        let board = self.board(t, &levels);
        let (from, to) = self.camera(t, &board, levels.thickness);
        let ahead = (to - from).normalize_or(Vec3::NEG_Z);
        let right = ahead.cross(Vec3::Z).normalize_or(Vec3::X);
        let up = right.cross(ahead);
        let away = board.transform_point(p) - from;
        let Layout { width, height, .. } = self.layout;
        let scale = height / 2. / (LENS / 2.).to_radians().tan() / away.dot(ahead).max(0.1);
        [
            width / 2. + away.dot(right) * scale,
            height / 2. - away.dot(up) * scale,
        ]
    }

    /// The board, as far as its size counts: two corners.
    fn extent(&self) -> (Vec2, Vec2) {
        let outline = &self.film.state(&self.film.base).outline;
        bounds(outline.iter().copied()).unwrap_or_default()
    }

    /// The look of a copper layer.
    fn plate(&self, t: f32) -> Look {
        let apart = self.film.cards.as_ref().map_or(0., |c| c.apart(t));
        mix(COPPER, CARD_COPPER, smooth(apart))
    }

    /// The direction on the board which is to the right in the picture, for
    /// texts and lines beside the board. Quarters of a turn only.
    fn right(&self, t: f32) -> Vec2 {
        let yaw = self.film.tracks.get("camera.yaw", t);
        let quarters = (yaw / 90.).round() * FRAC_PI_2;
        Vec2::from_angle(quarters).round()
    }

    /// Where the top of each copper layer is while they lie side by side,
    /// from above and row by row. Empty while the board is in one piece.
    fn cards(&self, t: f32) -> Vec<Vec3> {
        let film = self.film;
        let apart = film.cards.as_ref().map_or(0., |c| c.apart(t));
        if apart <= 0. {
            return Vec::new();
        }
        let base = film.state(&film.base);
        let count = base.inner.len() + 2;
        let columns = (count as f32).sqrt().ceil() as usize;
        let rows = count.div_ceil(columns);
        let (low, high) = self.extent();
        let settled = film.cards.as_ref().map_or(t, Cards::settled);
        let right = self.right(settled);
        let up = right.perp();
        let size = high - low;
        let across = right * (size.dot(right.abs()) + CARD_GAP.x);
        let along = up * (size.dot(up.abs()) + CARD_GAP.y);
        let middle = |count: usize| (count - 1) as f32 / 2.;
        (0..count)
            .map(|i| {
                let (column, row) = ((i % columns) as f32, (i / columns) as f32);
                let place = across * (column - middle(columns)) + along * (middle(rows) - row);
                // One card after the other, from the top of the pile.
                let late = 0.08 * i as f32;
                let way = smooth(part(apart, late, 1. - 0.08 * (count - 1) as f32));
                let z = base.thickness * (1. - i as f32 / count as f32);
                (place * way).extend(z)
            })
            .collect()
    }

    /// How much of the measures is drawn at a time, 0 to 1.
    fn measured(&self, t: f32) -> f32 {
        let spans = self.film.measures.iter();
        let grown = spans
            .map(|s| smooth(part(t, s.start, 0.7)) * (1. - smooth(part(t, s.end() - 0.4, 0.4))));
        grown.fold(0., f32::max)
    }

    /// The lower and the right edge of the board as seen in the picture, moved
    /// outward: the middle, the way to a corner and the length.
    fn rules(&self, t: f32, away: [f32; 2]) -> [(Vec2, Vec2, f32); 2] {
        let (low, high) = self.extent();
        let (size, middle) = (high - low, (low + high) / 2.);
        let right = self.right(t);
        let up = right.perp();
        let (width, height) = (size.dot(right.abs()), size.dot(up.abs()));
        [
            (
                middle - up * (height / 2. + away[0]),
                right * width / 2.,
                width,
            ),
            (
                middle + right * (width / 2. + away[1]),
                up * height / 2.,
                height,
            ),
        ]
    }

    /// Lines along two edges of the board which tell its size.
    fn measure(&self, stage: &mut Stage, t: f32, levels: &Levels) {
        let grown = self.measured(t);
        let mut lines = Triangles::default();
        if grown > 0. {
            const WIDTH: f32 = 0.16;
            let z = levels.thickness;
            let ends = self.rules(t, [RULE, RULE]).map(|(middle, half, _)| {
                // The line runs along the edge, from one corner to the other.
                [middle - half, middle + half]
            });
            for [a, b] in ends {
                // From the middle outward, with a mark at each end.
                let middle = (a + b) / 2.;
                let across = (b - a).normalize_or(Vec2::X).perp() * 0.7;
                for end in [a, b] {
                    let tip = middle.lerp(end, grown);
                    lines.capsule(middle, tip, WIDTH, z, 1.);
                    lines.capsule(tip - across, tip + across, WIDTH, z, 1.);
                }
            }
        }
        let look = Look::flat([0.51, 0.94, 0.71, 1.]).glowing([0.35, 1., 0.6], 0.9);
        stage.surface("measures", lines, look);
    }

    /// Camera position and target.
    fn camera(&self, t: f32, board: &Transform, thickness: f32) -> (Vec3, Vec3) {
        let get = |name: &str| self.film.tracks.get(name, t);
        let (_, width) = self.film.center();
        let distance = width * self.layout.distance * get("camera.zoom").max(0.05);
        let yaw = (get("camera.yaw") - 90.).to_radians();
        let pitch = get("camera.pitch").clamp(-88., 88.).to_radians();
        let back = Vec3::new(
            yaw.cos() * pitch.cos(),
            yaw.sin() * pitch.cos(),
            pitch.sin(),
        );
        let focus = Vec3::new(get("camera.x"), get("camera.y"), thickness / 2.);
        let right = (-back).cross(Vec3::Z).normalize_or(Vec3::X);
        let up = right.cross(-back);
        // The board makes room for the log. Other texts on the left need more.
        let room = get("camera.aside").clamp(0., 1.);
        let Layout {
            width: across,
            height: tall,
            aside,
            rise,
            ..
        } = self.layout;
        let (aside, rise) = if across > tall {
            (aside + (0.205 - aside) * room, rise)
        } else {
            (aside, rise + (0.11 - rise).max(0.) * room)
        };
        let target = board.transform_point(focus) - right * distance * aside - up * distance * rise;
        (target + back * distance, target)
    }

    /// Puts the scene into its state at a time.
    pub fn apply(&self, stage: &mut Stage, t: f32) -> Result<()> {
        let film = self.film;
        let t = film.world(t);
        let tracks = &film.tracks;
        let levels = self.levels(t);
        let board = self.board(t, &levels);
        stage.board(board);
        let (from, to) = self.camera(t, &board, levels.thickness);
        stage.look(from, to);

        // How much of the board has appeared.
        let shown = match (&film.outline, &film.sheet) {
            (Some(o), _) => smooth(part(t, o.start + o.time * 0.45, 0.9)),
            (None, Some((_, s))) => smooth(part(t, s.end() - 0.6, 0.8)),
            (None, None) => 1.,
        };
        let mut table = Triangles::default();
        table.capsule(Vec2::splat(-400.), Vec2::splat(400.), 1200., -9., 1.);
        let look = Look {
            roughness: 0.95,
            ..Look::flat([0.13, 0.16, 0.2, 1.])
        };
        let above = smooth(part(from.z, -8., 14.));
        stage.surface(
            "table",
            table,
            look.alpha(above * tracks.opacity("table", t)),
        );

        self.parts(stage, t, shown, &levels);
        let flood = film.pour.as_ref().map_or(0., |(_, span)| span.at(t));
        self.body(stage, t, shown, &levels)?;
        self.outline(stage, t, levels.thickness + levels.body);
        self.copper(stage, t, flood, &levels)?;
        self.pour(stage, t, flood, &levels)?;
        self.measure(stage, t, &levels);
        self.print(stage, t, &levels)
    }

    fn parts(&self, stage: &mut Stage, t: f32, shown: f32, levels: &Levels) {
        let film = self.film;
        let last = film.state(film.state_at(f32::MAX));
        let hidden = film.tracks.opacity("parts", t) < 0.5;
        for (name, model) in &last.poses {
            let Some(pose) = film.pose(name, t) else {
                // A later state brings it. The teaser may have shown it.
                stage.pose(name, Transform::default(), false);
                for top in [true, false] {
                    stage.pose(&solder(name, top), Transform::default(), false);
                }
                continue;
            };
            let drop = film.drops.iter().find(|(n, _)| n == name);
            let mut f = drop.map_or(1., |(_, span)| span.at(t));
            let mut landed = drop.map_or(1., |(_, span)| part(t, span.end(), WETTING));
            let mut there = f > 0. && (drop.is_some() || shown > 0.);
            let mut rise = 0.;
            match film.cards.as_ref().and_then(|c| c.flight(name, t)) {
                Some(Flight::Leaving(gone)) => {
                    (rise, landed) = (AWAY * gone * gone, 1. - part(gone, 0., 0.1));
                }
                Some(Flight::Away) => there = false,
                Some(Flight::Falling(span)) => {
                    (f, landed) = (span.at(t), part(t, span.end(), WETTING));
                }
                None => {}
            }
            let visible = there && !hidden;
            let turn = Quat::from_rotation_z((pose.angle - model.angle).to_radians());
            let up = fall(f) * 34. + rise + levels.parts;
            let at = pose.at.extend(up) - turn * model.at.extend(0.);
            let place = Transform::from_translation(at).with_rotation(turn);
            stage.pose(name, place, visible);
            // Solder rises when the part lies on its pads and is gone as
            // soon as it leaves them.
            let lying = 1. - (levels.parts.abs() / 0.4).min(1.);
            let wet = smooth(landed) * lying * film.rest(name, t);
            for top in [true, false] {
                // The film draws copper a little higher than the mesh does.
                let (ground, over) = if top {
                    (levels.thickness, 0.012)
                } else {
                    (0., -0.012)
                };
                let at = place.translation.with_z(ground * (1. - wet) + over);
                let place = place
                    .with_translation(at)
                    .with_scale(Vec3::new(1., 1., wet.max(0.01)));
                stage.pose(&solder(name, top), place, visible && wet > 0.01);
            }
        }
    }

    fn body(&self, stage: &mut Stage, t: f32, shown: f32, levels: &Levels) -> Result<()> {
        let film = self.film;
        let state = match &film.pour {
            Some((state, span)) if t >= span.start => state,
            _ => &film.base,
        };
        // The pieces of the board: how thick they are and where they lie. It
        // stays in one piece until its layers move apart.
        let cards = self.cards(t);
        let slabs: Vec<(f32, Vec3)> = if !cards.is_empty() {
            let thick = levels.thickness / cards.len() as f32;
            let lower = cards.iter().map(|top| *top - Vec3::Z * thick);
            lower.map(|at| (thick, at)).collect()
        } else if levels.gap > 0. {
            let slabs = levels.slabs();
            let slabs = slabs.map(|[low, high, lift]| (high - low, Vec3::Z * (low + lift)));
            slabs.collect()
        } else {
            vec![(levels.thickness, Vec3::Z * levels.body)]
        };
        let triangles = |role| {
            let mut out = Triangles::default();
            for p in film
                .state(state)
                .mesh
                .parts
                .iter()
                .filter(|p| p.role == role)
            {
                for (thick, at) in &slabs {
                    let share = thick / levels.thickness;
                    let raised = p.positions.iter();
                    let raised = raised.map(|[x, y, z]| [x + at.x, y + at.y, z * share + at.z]);
                    out.positions.extend(raised);
                    out.normals.extend(&p.normals);
                }
            }
            out
        };
        // Where the copper inside the board is while it can be seen.
        let places: Vec<Vec3> = if cards.is_empty() {
            let slabs = levels.slabs().take(levels.inner);
            let below = slabs.map(|[low, _, lift]| Vec3::Z * (low + lift - levels.gap));
            below.filter(|_| levels.gap > 0.).collect()
        } else {
            cards[1..=levels.inner].to_vec()
        };
        for (i, copper) in film.state(state).inner.iter().enumerate() {
            let mut plate = Triangles::default();
            if let Some(place) = places.get(i) {
                plate.polygons(copper, 0.015, 1.)?;
                plate = plate.moved(*place);
            }
            stage.surface(&format!("copper inside {i}"), plate, self.plate(t));
        }
        // On copper only its color shows a trace.
        for i in 0..levels.inner + 2 {
            let mut lines = Triangles::default();
            let shown = film.cards.as_ref().map_or(0., |c| c.label(i, t));
            if let Some(card) = cards.get(i).filter(|_| shown > 0.) {
                let traces = &film.state(state).traces;
                for trace in traces.iter().filter(|t| levels.layer(t) == i) {
                    let width = trace.width * CARD_TRACE;
                    lines.capsule(trace.a, trace.b, width, 0.035, 1.);
                }
                lines = lines.moved(*card);
            }
            let look = CARD_TRACES[usize::from(i > 0)].alpha(shown);
            stage.surface(&format!("traces of layer {i}"), lines, look);
        }
        let opacity = film.tracks.opacity("body", t);
        let dark = Look::flat([0.10, 0.135, 0.18, 1.]);
        let board = Look::flat([0.20, 0.25, 0.19, 1.]);
        let look = mix(dark, board, smooth(part(opacity, 0.42, 0.58)));
        stage.surface(
            "body",
            triangles(SurfaceRole::Substrate),
            look.alpha(opacity * shown),
        );
        stage.surface(
            "holes in the body",
            triangles(SurfaceRole::Copper),
            GOLD.alpha(shown),
        );
        let now = film.state(film.state_at(t));
        for (i, side) in SIDE_NAMES.iter().enumerate() {
            let layer = format!("copper.{side}");
            let (z, up) = levels.at(i, levels.copper, 0.02);
            let mut pads = Triangles::default();
            if let Some(card) = outer(&cards, i) {
                pads.polygons(&now.sides[i].pads, 0.02, 1.)?;
                pads = pads.moved(card);
            } else if shown > 0. {
                pads.polygons(&now.sides[i].pads, z, up)?;
            }
            let shade = film.tracks.get("pads.shade", t).clamp(0., 1.);
            let look = mix(DULL, GOLD, shade)
                .glowing(EMBER, film.tracks.glow(&layer, t))
                .alpha(shown * film.tracks.opacity(&layer, t));
            stage.surface(&format!("pads {side}"), pads, look);
        }
        Ok(())
    }

    fn outline(&self, stage: &mut Stage, t: f32, top: f32) {
        let Some(span) = self.film.outline else {
            return;
        };
        let points = &self.film.state(&self.film.base).outline;
        let total: f32 = points.windows(2).map(|w| w[0].distance(w[1])).sum();
        let head = smooth(span.at(t)) * total;
        let fade = 1. - part(t, span.end() + 0.4, 1.4);
        let mut line = Triangles::default();
        let mut done = 0.;
        for w in points.windows(2) {
            let length = w[0].distance(w[1]);
            let f = ((head - done) / length.max(1e-4)).clamp(0., 1.);
            if f > 0. {
                line.capsule(w[0], w[0].lerp(w[1], f), 0.22, top + 0.03, 1.);
            }
            done += length;
        }
        let look = Look::flat([0.9, 0.95, 1., 1.]).glowing([0.55, 0.8, 1.], 0.4 + 5. * fade);
        let pour = self.film.pour.as_ref();
        let rest = 1. - pour.map_or(0., |(_, p)| part(t, p.start, 1.));
        stage.surface("outline", line, look.alpha(rest));
    }

    fn copper(&self, stage: &mut Stage, t: f32, flood: f32, levels: &Levels) -> Result<()> {
        let film = self.film;
        let line = |out: &mut Triangles, t: &Trace| {
            let (z, up) = levels.of(t, levels.copper, 0.04);
            out.capsule(t.a, t.b, t.width, z, up);
        };
        // Copper of a net in the light is drawn on its own.
        let light = |net: &str| {
            let lit = |l: &&crate::film::Spotlight| l.nets.contains(net) && l.at(t) > 0.;
            film.lights.iter().position(|l| lit(&l))
        };
        let mut lit = vec![[Triangles::default(), Triangles::default()]; film.lights.len()];
        let mut front = Front::default();
        let mut vias = Vias::default();
        let mut burning = Triangles::default();
        let mut burn_look = Look::flat([0.6, 0.05, 0.03, 1.]);
        let change = film.changes.iter().rfind(|c| c.start <= t);
        if let Some(c) = change.filter(|_| flood < 1.) {
            for trace in &c.kept {
                let side = usize::from(!trace.top);
                match light(&trace.net) {
                    Some(i) => line(&mut lit[i][side], trace),
                    None => line(&mut front.settled[side], trace),
                }
            }
            for v in &c.kept_vias {
                vias.whole(v, levels);
            }
            let burn = part(t, c.start, c.burn);
            if c.burn > 0. && burn < 1. {
                let width = 1. + 0.5 * (1. - part(burn, 0., 0.3)) - part(burn, 0.35, 0.65);
                for trace in &c.gone {
                    let mut trace = trace.clone();
                    trace.width *= width.max(0.02);
                    line(&mut burning, &trace);
                }
                for v in &c.gone_vias {
                    for side in [0, 1] {
                        vias.ring(v, side, width.clamp(0.02, 1.), false, levels);
                    }
                }
                let heat = part(burn, 0., 0.12) * (1. - part(burn, 0.4, 0.6));
                burn_look = burn_look.glowing(FIRE, 0.6 + 9. * heat);
            }
            let own = t - c.grow;
            for g in &c.plan.traces {
                match light(&g.trace.net) {
                    Some(i) if own > g.end + TRAIL[3].1 => {
                        line(&mut lit[i][usize::from(!g.trace.top)], &g.trace);
                    }
                    _ => {
                        front.grow(g, own, true, line);
                        front.spark(g, own, levels);
                    }
                }
            }
            for p in c.plan.vias.iter().filter(|p| own > p.start) {
                vias.growing(p, own - p.start, levels);
            }
        }
        // On a finished board the light is drawn over mask and print.
        if flood >= 1. {
            // Vias hold the layers together while they are apart.
            let ends = [0, 1].map(|side| levels.at(side, levels.copper, 0.).0);
            if ends[0] - ends[1] > levels.thickness + 0.3 {
                for v in change.iter().flat_map(|c| c.vias()) {
                    vias.barrels.tube(v.at, v.hole * 0.62, ends[1], ends[0]);
                }
            }
            let covered = film.mask.is_some_and(|m| t > m.end());
            for trace in change.iter().flat_map(|c| c.traces()) {
                if let Some(i) = light(&trace.net) {
                    let side = usize::from(!trace.top);
                    let lift = if covered { levels.mask } else { levels.copper };
                    let (z, up) = levels.of(trace, lift, 0.09);
                    lit[i][side].capsule(trace.a, trace.b, trace.width, z, up);
                }
            }
        }

        // The pour turns the drawing colors into copper.
        let to_copper = smooth(flood);
        let dim = film
            .lights
            .iter()
            .map(|l| 1. - (1. - l.others) * l.at(t))
            .product::<f32>();
        for (side, name) in SIDE_NAMES.into_iter().enumerate() {
            let layer = format!("copper.{name}");
            let opacity = film.tracks.opacity(&layer, t);
            let (look, color) = (SIDES[side], LIGHTS[side]);
            let glow = CALM[side] + film.tracks.glow(&layer, t);
            let base = mix(look.glowing(color, glow), COPPER, to_copper);
            stage.surface(
                &format!("traces {name}"),
                std::mem::take(&mut front.settled[side]),
                base.alpha(opacity * dim),
            );
            stage.surface(
                &format!("sparks {name}"),
                std::mem::take(&mut front.sparks[side]),
                look.glowing(color, SPARK).alpha(opacity),
            );
            for (bin, (_, _, glow)) in TRAIL.iter().enumerate() {
                stage.surface(
                    &format!("trail {name} {bin}"),
                    std::mem::take(&mut front.trail[bin][side]),
                    look.glowing(color, *glow).alpha(opacity),
                );
            }
            for (i, l) in film.lights.iter().enumerate() {
                let [r, g, b] = l.color;
                let target = Look::flat([r, g, b, 1.]).glowing(l.color, l.glow);
                let strength = if l.pulse.is_some() { 0.25 } else { 1. } * l.at(t);
                stage.surface(
                    &format!("lit {i} {name}"),
                    std::mem::take(&mut lit[i][side]),
                    mix(base, target, strength).alpha(opacity),
                );
            }
            let fresh = GOLD.glowing(EMBER, 3.2);
            let visible = opacity * film.tracks.opacity("vias", t);
            let holes = Look::flat([0.02, 0.025, 0.03, 1.]);
            for (what, triangles, look) in [
                ("vias", std::mem::take(&mut vias.rings[side]), GOLD),
                ("new vias", std::mem::take(&mut vias.fresh[side]), fresh),
                ("drills", std::mem::take(&mut vias.holes[side]), holes),
            ] {
                stage.surface(&format!("{what} {name}"), triangles, look.alpha(visible));
            }
        }
        self.pulses(stage, t, levels);
        let visible = film.tracks.opacity("vias", t);
        stage.surface("burning", burning, burn_look);
        stage.surface(
            "barrels",
            vias.barrels,
            GOLD.glowing(EMBER, 0.12).alpha(visible),
        );
        stage.surface("barrel heads", vias.heads, GOLD.glowing(EMBER, 14.));
        stage.surface("waves", vias.waves, GOLD.glowing(EMBER, 9.));
        Ok(())
    }

    /// Light which runs along finished copper.
    fn pulses(&self, stage: &mut Stage, t: f32, levels: &Levels) {
        for (i, l) in self.film.lights.iter().enumerate() {
            let Some(plan) = &l.pulse else {
                continue;
            };
            let mut front = Front::default();
            let own = t - l.start;
            if own < l.time + TRAIL[3].1 {
                let line = |out: &mut Triangles, t: &Trace| {
                    let (z, up) = levels.of(t, levels.copper, 0.1);
                    out.capsule(t.a, t.b, t.width * 1.25, z, up);
                };
                for g in &plan.traces {
                    front.grow(g, own, false, line);
                }
            }
            let [r, g, b] = l.color;
            for (side, name) in SIDE_NAMES.into_iter().enumerate() {
                for (bin, (_, _, glow)) in TRAIL.iter().enumerate() {
                    stage.surface(
                        &format!("pulse {i} {name} {bin}"),
                        std::mem::take(&mut front.trail[bin][side]),
                        Look::flat([r, g, b, 1.]).glowing(l.color, glow * l.glow / 5.),
                    );
                }
            }
        }
    }

    fn pour(&self, stage: &mut Stage, t: f32, flood: f32, levels: &Levels) -> Result<()> {
        let film = self.film;
        let Some((state, _)) = &film.pour else {
            return Ok(());
        };
        let last = film.state(state);
        let mut copper = [Triangles::default(), Triangles::default()];
        let mut edges = [Triangles::default(), Triangles::default()];
        if flood > 0. {
            let radius = film.reach * (0.25 * flood + 0.75 * flood * flood) + 0.2;
            let area = shapes::discs(&last.seeds, radius)?;
            let inner = shapes::discs(&last.seeds, radius - 0.35)?;
            let cards = self.cards(t);
            for (i, side) in last.sides.iter().enumerate() {
                let (z, up) = levels.at(i, levels.copper, 0.015);
                if let Some(card) = outer(&cards, i) {
                    copper[i].polygons(&side.copper, 0.015, 1.)?;
                    copper[i] = std::mem::take(&mut copper[i]).moved(card);
                    continue;
                }
                if flood >= 1. {
                    copper[i].polygons(&side.copper, z, up)?;
                    continue;
                }
                let wet = shapes::common(&side.copper, &area)?;
                copper[i].polygons(&wet, z, up)?;
                edges[i].polygons(&shapes::without(&wet, &inner)?, z + up * 0.01, up)?;
            }
        }
        let glow = 5. * (1. - flood).sqrt();
        for ((side, copper), edge) in SIDE_NAMES.iter().zip(copper).zip(edges) {
            let layer = format!("copper.{side}");
            let opacity = film.tracks.opacity(&layer, t);
            let look = self.plate(t);
            let look = look.glowing(EMBER, film.tracks.glow(&layer, t));
            stage.surface(&format!("copper {side}"), copper, look.alpha(opacity));
            let look = COPPER.glowing([1., 0.5, 0.18], glow);
            stage.surface(&format!("pour edge {side}"), edge, look.alpha(opacity));
        }
        Ok(())
    }

    fn print(&self, stage: &mut Stage, t: f32, levels: &Levels) -> Result<()> {
        let film = self.film;
        let Some(span) = film.mask else {
            return Ok(());
        };
        let progress = span.at(t);
        let state = film.pour.as_ref().map(|(s, _)| s.as_str());
        let last = film.state(state.unwrap_or(film.state_at(t)));
        let (low, high) = bounds(last.outline.iter().copied()).unwrap_or_default();
        let (low, high) = (low - 1., high + 1.);
        let wipe =
            |from: f32, to: f32| low.x + (high.x - low.x) * smooth(part(progress, from, to - from));
        let (mask_x, silk_x) = (wipe(0., 0.72), wipe(0.28, 1.));
        let mask = Look {
            color: [0.0, 0.27, 0.175, 0.95],
            glow: [0.; 3],
            metallic: 0.05,
            roughness: 0.3,
        };
        let white = Look::flat([0.86, 0.88, 0.87, 1.]);
        for (i, name) in SIDE_NAMES.into_iter().enumerate() {
            let side = &last.sides[i];
            let (mut resist, mut silk, mut front) = (
                Triangles::default(),
                Triangles::default(),
                Triangles::default(),
            );
            let (z, up) = levels.at(i, levels.mask, 0.05);
            if progress > 0. {
                let cut = |paths, x: f32| {
                    shapes::common(paths, &shapes::rectangle(low, Vec2::new(x, high.y)))
                };
                resist.polygons(&cut(&side.mask, mask_x)?, z, up)?;
                let (print_z, _) = levels.at(i, levels.silk, 0.07);
                silk.polygons(&cut(&side.silk, silk_x)?, print_z, up)?;
                if progress < 0.72 {
                    let start = Vec2::new(mask_x - 0.3, low.y);
                    let strip = shapes::rectangle(start, Vec2::new(mask_x, high.y));
                    front.polygons(&shapes::common(&side.mask, &strip)?, z + up * 0.01, up)?;
                }
            }
            let state = |layer: &str| {
                let layer = format!("{layer}.{name}");
                (film.tracks.opacity(&layer, t), film.tracks.glow(&layer, t))
            };
            let (opacity, glow) = state("mask");
            let green = [0.15, 1., 0.6];
            stage.surface(
                &format!("mask {name}"),
                resist,
                mask.glowing(green, glow).alpha(opacity),
            );
            stage.surface(&format!("front {name}"), front, mask.glowing(green, 4.));
            let (opacity, glow) = state("silk");
            stage.surface(
                &format!("silk {name}"),
                silk,
                white.glowing([1.; 3], glow).alpha(opacity),
            );
        }
        Ok(())
    }

    fn moment(&self, t: f32) -> Result<Moment<'_>> {
        let film = self.film;
        let (traces, vias) = film.counts(t);
        let mut counters = Vec::new();
        if film.has_clock() {
            counters.push(("elapsed", film.fill("{time}", t)?));
        }
        if !film.changes.is_empty() {
            counters.push(("traces", traces.to_string()));
            counters.push(("vias", vias.to_string()));
        }
        let mut captions = Vec::new();
        for scene in &film.script.scenes {
            let Action::Caption(c) = &scene.action else {
                continue;
            };
            let edge = 0.35_f32.min(scene.time / 2.);
            let opacity = smooth(part(t, scene.start, edge))
                * (1. - smooth(part(t, scene.end() - edge, edge)));
            if opacity > 0. {
                let text = c.text.iter().map(|l| film.fill(l, t));
                captions.push(Shown {
                    text: text.collect::<Result<_>>()?,
                    place: c.place,
                    size: c.size.unwrap_or(if film.script.format == Format::Wide {
                        44.
                    } else {
                        40.
                    }),
                    opacity,
                });
            }
        }
        let mut end = Vec::new();
        let (mut titles, mut stats) = (Vec::new(), Vec::new());
        for scene in &film.script.scenes {
            let age = Age {
                since: t - scene.start,
                left: scene.end() - t,
            };
            let fill = |lines: &[String]| -> Result<Vec<String>> {
                lines.iter().map(|l| film.fill(l, t)).collect()
            };
            match &scene.action {
                Action::End { lines } => end.extend(fill(lines)?),
                Action::Title(title) if age.visible() => titles.push(Title {
                    lines: fill(&title.text)?,
                    place: title.place,
                    size: film.type_size(title.size),
                    tone: title.tone,
                    age,
                }),
                Action::Stats(s) if age.visible() => {
                    let items = s.items.iter().map(|i| {
                        let label = film.fill(&i.label, t)?;
                        Ok((film.fill(&i.value, t)?, label, i.tone))
                    });
                    stats.push(Stats {
                        items: items.collect::<Result<_>>()?,
                        note: fill(&s.text)?,
                        age,
                    });
                }
                _ => {}
            }
        }
        let grown = self.measured(t);
        let mut measures = Vec::new();
        if grown > 0. {
            let z = self.levels(t).thickness;
            for (at, _, length) in self.rules(t, [RULE_TEXT, RULE_TEXT + 5.]) {
                // Whole millimeters as such, others with one digit.
                let length = (length * 10.).round() / 10.;
                let at = self.project(at.extend(z), t);
                measures.push((format!("{length} mm"), at, grown));
            }
        }
        // Flat pictures lie over the board and what is written beside it.
        let covered = film.books.iter().map(|b| b.strength(t)).fold(0., f32::max);
        if let Some(cards) = &film.cards {
            let [(below, ..), _] = self.rules(cards.settled(), [CARD_NAME, 0.]);
            for (i, (label, card)) in cards.labels.iter().zip(self.cards(t)).enumerate() {
                let at = self.project(below.extend(0.) + card, t);
                measures.push((label.clone(), at, cards.label(i, t) * (1. - covered)));
            }
            measures.retain(|(_, _, opacity)| *opacity > 0.);
        }
        // Cuts between the later scene and the story go through black.
        let mut veil = 0_f32;
        for x in &film.teases {
            for cut in [x.span.start, x.span.end()] {
                veil = veil.max(1. - (t - cut).abs() / DIP);
            }
        }
        let xray = film.xrays.iter().find(|x| xray::strength(x.span, t) > 0.);
        let xray = xray.map(|x| (x.legend.as_slice(), xray::strength(x.span, t)));
        let book = film.books.iter().find(|b| b.strength(t) > 0.);
        let book = book.map(|b| (b.pages[b.at(t).0].legend.as_slice(), b.strength(t)));
        let closing = film
            .ending
            .map_or(0., |e| smooth(part(t, e.start + e.time * 0.18, 1.1)));
        // The page of the task stands where log and counters come later.
        let spec = film.spec.as_ref();
        let free = spec.map_or(1., |(_, s)| {
            1. - part(t, s.start - 0.5, 0.5) + part(t, s.end() - 0.35, 0.5)
        });
        // They belong to the story, not to the look ahead.
        let free = if film.teasing(t).is_some() { 0. } else { free };
        Ok(Moment {
            time: t,
            lines: &film.script.log,
            log: film.tracks.opacity("log", t) * free,
            counters,
            counting: film.tracks.opacity("counters", t) * free,
            captions,
            titles,
            stats,
            measures,
            legend: book.or(xray),
            veil,
            closing,
            title: &film.script.title,
            end,
            spec: spec
                .filter(|(_, s)| t >= s.start && t <= s.end())
                .map(|(spec, s)| (spec, t - s.start)),
        })
    }
}
