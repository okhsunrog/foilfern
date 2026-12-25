//! Turns a script and its board states into a timeline: which copper grows
//! when, the keyframes of all tracks, and the texts. `paint` draws it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::thread;

use anyhow::{Context, Result, bail, ensure};
use bevy::math::Vec2;
use foilfern_render3d::Pose;

use crate::board::{Spot, State, Trace, Via, bounds, um};
use crate::growth::{Plan, Settings, follow, plan};
use crate::overlay::Layout;
use crate::plates::{self, Book, Page};
use crate::script::{
    Action, Ease, Face, Feed, Focus, Format, LayerPage, Order, Place, Scene, Script, Shot, Style,
    listed,
};
use crate::sheet::Sheet;
use crate::spec::Spec;
use crate::titles;
use crate::tracks::{Tracks, part, smooth};
use crate::xray::{GROUND, Tint, View, bytes};

/// Seconds in which removed copper burns, and in which moved parts travel.
const BURN: f32 = 1.15;
const TRAVEL: f32 = 0.6;
/// Seconds a part falls.
const FALL: f32 = 0.62;
/// Seconds a via takes to grow through the board.
const VIA: f32 = 0.3;
/// When a falling part first touches the board, as a share of its fall.
pub const LANDING: f32 = 0.72;

/// Copper which changes in one scene.
pub struct Change {
    pub start: f32,
    pub burn: f32,
    /// When new copper starts to grow.
    pub grow: f32,
    pub end: f32,
    pub kept: Vec<Trace>,
    pub kept_vias: Vec<Via>,
    pub gone: Vec<Trace>,
    pub gone_vias: Vec<Via>,
    pub plan: Plan,
    /// States with the parts before and after.
    pub from: String,
    pub to: String,
}

impl Change {
    pub fn traces(&self) -> impl Iterator<Item = &Trace> {
        self.kept
            .iter()
            .chain(self.plan.traces.iter().map(|g| &g.trace))
    }
    pub fn vias(&self) -> impl Iterator<Item = &Via> {
        self.kept_vias
            .iter()
            .chain(self.plan.vias.iter().map(|p| &p.via))
    }
}

/// Copper of some nets which stands out for a while.
pub struct Spotlight {
    pub start: f32,
    pub time: f32,
    pub nets: BTreeSet<String>,
    pub color: [f32; 3],
    pub glow: f32,
    pub others: f32,
    /// Light which runs along the copper.
    pub pulse: Option<Plan>,
}

impl Spotlight {
    /// Strength from 0 to 1.
    pub fn at(&self, t: f32) -> f32 {
        let edge = 0.3_f32.min(self.time / 2.);
        smooth(part(t, self.start, edge))
            * (1. - smooth(part(t, self.start + self.time - edge, edge)))
    }
}

/// A time in which the board looks as it does later.
pub struct Tease {
    pub span: Span,
    /// The later scene.
    of: Span,
}

/// The copper layers side by side, like cards on a table.
pub struct Cards {
    /// The layers slide out and back.
    out: Span,
    back: Option<Span>,
    /// Names of the layers from above.
    pub labels: Vec<String>,
    /// When each part flies off and falls down again.
    leave: Vec<(String, Span)>,
    pub land: Vec<(String, Span)>,
}

/// Where a part is on its way off the board or back.
pub enum Flight {
    Leaving(f32),
    Away,
    Falling(Span),
}

impl Cards {
    /// How far the layers are out, 0 to 1.
    pub fn apart(&self, t: f32) -> f32 {
        self.out.at(t) * (1. - self.back.map_or(0., |b| b.at(t)))
    }

    /// When they lie still. The camera then decides what is above.
    pub fn settled(&self) -> f32 {
        self.out.end()
    }

    /// How much of the label `i` is there, 0 to 1.
    pub fn label(&self, i: usize, t: f32) -> f32 {
        let come = part(t, self.out.end() - 0.2 + 0.2 * i as f32, 0.35);
        let go = self.back.map_or(0., |b| part(t, b.start - 0.1, 0.25));
        smooth(come) * (1. - smooth(go))
    }

    /// `None` while the part lies on the board as before.
    pub fn flight(&self, name: &str, t: f32) -> Option<Flight> {
        let of = |spans: &[(String, Span)]| {
            let own = spans.iter().find(|(n, s)| n == name && t >= s.start);
            own.map(|(_, span)| *span)
        };
        let leave = of(&self.leave)?;
        Some(match of(&self.land) {
            Some(land) => Flight::Falling(land),
            None if leave.at(t) < 1. => Flight::Leaving(leave.at(t)),
            None => Flight::Away,
        })
    }
}

/// A scene with a start and a length.
#[derive(Debug, Clone, Copy)]
pub struct Span {
    pub start: f32,
    pub time: f32,
}

impl Span {
    fn of(scene: &Scene) -> Self {
        Self {
            start: scene.start,
            time: scene.time,
        }
    }
    /// 0 before the scene, 1 after it.
    pub fn at(self, t: f32) -> f32 {
        part(t, self.start, self.time)
    }
    pub fn end(self) -> f32 {
        self.start + self.time
    }
}

/// How full the music is during a scene. `None` leaves it as it is.
fn energy(action: &Action) -> Option<f32> {
    Some(match action {
        Action::Spec(_) => 0.15,
        Action::Sheet => 0.35,
        Action::Outline => 0.42,
        Action::Parts { .. } => 0.5,
        Action::Route(_) => 0.75,
        Action::Fly(_) => 0.62,
        Action::Light(l) if l.pulse => 0.7,
        // A fault takes the drums away.
        Action::Light(_) => 0.3,
        Action::Pour { .. } => 0.95,
        Action::Mask => 1.,
        Action::Explode { by } if *by > 0. => 0.55,
        Action::Explode { .. } => 1.,
        Action::Spread { .. } => 0.6,
        Action::Gather => 1.,
        Action::Flip { .. } => 0.65,
        Action::End { .. } => 0.4,
        Action::Tease { .. } => 0.55,
        // Something is examined.
        Action::Xray(_) => 0.35,
        Action::Layers(_) => 0.5,
        Action::Camera(_)
        | Action::Animate(_)
        | Action::Caption(_)
        | Action::Title(_)
        | Action::Stats(_)
        | Action::Measure
        | Action::Pause => {
            return None;
        }
    })
}

pub struct Film {
    pub script: Script,
    pub states: BTreeMap<String, State>,
    pub tracks: Tracks,
    pub spec: Option<(Spec, Span)>,
    pub changes: Vec<Change>,
    pub lights: Vec<Spotlight>,
    /// Schematic pages, one after the other in their time.
    pub sheet: Option<(Vec<Sheet>, Span)>,
    pub outline: Option<Span>,
    /// Drop order: name, start and length.
    pub drops: Vec<(String, Span)>,
    pub pour: Option<(String, Span)>,
    /// Distance the pour flows from its vias.
    pub reach: f32,
    pub mask: Option<Span>,
    pub cards: Option<Cards>,
    pub ending: Option<Span>,
    pub teases: Vec<Tease>,
    pub measures: Vec<Span>,
    pub xrays: Vec<View>,
    pub books: Vec<Book>,
    /// State on the board at the start.
    pub base: String,
    pub notes: Vec<String>,
}

fn color(text: &str) -> Result<[f32; 3]> {
    let digits = text
        .strip_prefix('#')
        .filter(|d| d.len() == 6 && d.is_ascii())
        .with_context(|| format!("color {text:?} is not #rrggbb"))?;
    let mut out = [0.; 3];
    for (i, c) in out.iter_mut().enumerate() {
        let value = u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16)
            .with_context(|| format!("color {text:?} is not #rrggbb"))?;
        *c = (f32::from(value) / 255.).powf(2.2);
    }
    Ok(out)
}

/// A scene in the words of the script, for messages.
fn place(i: usize, scene: &Scene) -> String {
    format!("scene {} ({})", i + 1, scene.name)
}

impl Film {
    pub fn new(script: Script) -> Result<Self> {
        // Most of the time goes into 3D models, for each state again.
        let states = thread::scope(|scope| {
            let load = |(name, file): (&String, &PathBuf)| {
                let state = State::load(file, &script)
                    .with_context(|| format!("state {name:?}, {}", file.display()))?;
                Ok((name.clone(), state))
            };
            let loads: Vec<_> = script
                .states
                .iter()
                .map(|state| scope.spawn(move || load(state)))
                .collect();
            loads
                .into_iter()
                .map(|l| l.join().unwrap_or_else(|_| bail!("loading a state failed")))
                .collect::<Result<BTreeMap<_, _>>>()
        })?;
        let models = script.models.keys().map(|name| ("models", name));
        let markings = script.markings.keys().map(|name| ("markings", name));
        let metal = script.metal.keys().map(|name| ("metal", name));
        for text in script.metal.values() {
            color(text)?;
        }
        for (field, name) in models.chain(markings).chain(metal) {
            ensure!(
                states.values().any(|s| s.poses.contains_key(name)),
                "{field}: no part {name:?} on the board"
            );
        }
        let shown = script.scenes.iter().find_map(|s| match &s.action {
            Action::Parts { state } => Some(state.clone()),
            Action::Route(r) => Some(r.to.clone()),
            Action::Fly(f) => Some(f.to.clone()),
            Action::Pour { state } => state.clone(),
            _ => None,
        });
        let base = shown
            .or_else(|| states.keys().next().cloned())
            .context("no states")?;
        let mut film = Self {
            states,
            tracks: Tracks::default(),
            spec: None,
            changes: Vec::new(),
            lights: Vec::new(),
            sheet: None,
            outline: None,
            drops: Vec::new(),
            pour: None,
            reach: 1.,
            mask: None,
            cards: None,
            ending: None,
            teases: Vec::new(),
            measures: Vec::new(),
            xrays: Vec::new(),
            books: Vec::new(),
            base,
            notes: Vec::new(),
            script,
        };
        let (center, _) = film.center();
        film.key("camera.x", -1., 0., center.x, Ease::Linear)?;
        film.key("camera.y", -1., 0., center.y, Ease::Linear)?;
        let scenes = film.script.scenes.clone();
        let directed = scenes.iter().any(|s| matches!(s.action, Action::Camera(_)));
        let mut side = -1.;
        for (i, scene) in scenes.iter().enumerate() {
            film.add(scene).with_context(|| place(i, scene))?;
            if !directed {
                film.direct(scene, side)?;
            }
            if matches!(scene.action, Action::Route(_)) {
                side = -side;
            }
        }
        for i in 0..film.script.log.len() {
            let (at, mut line) = film.script.log[i].clone();
            for text in &mut line.text {
                *text = film
                    .fill(text, at)
                    .with_context(|| format!("log line {:?}", line.tool))?;
            }
            film.script.log[i].1 = line;
        }
        // Bad news stops the drums until the next scene of its own.
        for (at, line) in film.script.log.clone() {
            let begins = |s: &Scene| (s.start - at).abs() < 0.3 && energy(&s.action).is_some();
            if line.kind == "bad" && !scenes.iter().any(begins) {
                film.key("music.energy", at, 0.05, 0.3, Ease::Linear)?;
            }
        }
        film.review();
        Ok(film)
    }

    fn key(&mut self, name: &str, start: f32, time: f32, to: f32, ease: Ease) -> Result<()> {
        self.tracks.push(name, start, time, to, ease)
    }

    /// Length of the `part`-th part of a beat, if the film has a tempo.
    fn note(&self, part: f32) -> Option<f32> {
        self.script.audio.as_ref().map(|a| a.beat() / part)
    }

    pub fn state(&self, name: &str) -> &State {
        &self.states[name]
    }

    /// The time whose board is in the picture at `t`. It differs from `t` only
    /// while a later scene is shown.
    pub fn world(&self, t: f32) -> f32 {
        let tease = self.teasing(t);
        tease.map_or(t, |x| x.of.start + (t - x.span.start).min(x.of.time - 0.02))
    }

    pub fn teasing(&self, t: f32) -> Option<&Tease> {
        let within = |s: Span| t >= s.start && t < s.end();
        self.teases.iter().find(|x| within(x.span))
    }

    /// The board makes room on the left until `end`.
    fn step_aside(&mut self, span: Span, back: bool) -> Result<()> {
        let time = 0.8_f32.min(span.time * 0.4);
        self.key("camera.aside", span.start, time, 1., Ease::Smooth)?;
        if back {
            let start = span.end() - time * 0.6;
            self.key("camera.aside", start, time, 0., Ease::Smooth)?;
        }
        Ok(())
    }

    /// The state the board has after the last copper scene before `t`.
    pub fn state_at(&self, t: f32) -> &str {
        self.changes
            .iter()
            .rfind(|c| c.start <= t)
            .map_or(&self.base, |c| &c.to)
    }

    /// Middle of the board and its size, as a width in a wide picture.
    pub fn center(&self) -> (Vec2, f32) {
        let outline = self.state(&self.base).outline.iter().copied();
        let (low, high) = bounds(outline).unwrap_or_default();
        let size = high - low;
        ((low + high) / 2., size.x.max(size.y * 1.5))
    }

    fn check_nets(&self, nets: &[String], state: &str) -> Result<()> {
        let state = self.state(state);
        for net in nets {
            if !state.has_net(net) {
                let known: BTreeSet<_> = state.traces.iter().map(|t| t.net.as_str()).collect();
                bail!(
                    "no copper of net {net:?}. Known: {}",
                    Vec::from_iter(known).join(", ")
                );
            }
        }
        Ok(())
    }

    /// Middle and zoom which show the listed things.
    fn aim(&self, focus: &Focus, state: &str) -> Result<(Vec2, f32)> {
        self.check_nets(&focus.nets, state)?;
        let state = self.state(state);
        let mut points = Vec::new();
        points.extend(focus.at.map(Vec2::from));
        for name in &focus.parts {
            ensure!(
                state.poses.contains_key(name),
                "no part {name:?} on the board"
            );
            points.push(state.poses[name].at);
            for body in state.device_parts().filter(|p| p.name == *name) {
                let corners = body.positions.iter().map(|p| Vec2::new(p[0], p[1]));
                points.extend(bounds(corners).map(|(a, b)| [a, b]).into_iter().flatten());
            }
        }
        let traces = state.traces.iter().filter(|t| focus.nets.contains(&t.net));
        points.extend(traces.flat_map(|t| [t.a, t.b]));
        let (center, width) = self.center();
        let Some((low, high)) = bounds(points) else {
            return Ok((center, 1.));
        };
        let size = high - low;
        let zoom = if focus.at.is_some() && size.max_element() < 0.1 {
            0.5
        } else {
            (size.x.max(size.y * 1.5) * 1.5 / width).clamp(0.16, 1.)
        };
        Ok(((low + high) / 2., zoom))
    }

    /// Moves the camera. Omitted values stay as they are.
    fn shoot(&mut self, shot: &Shot, span: Span, state: &str) -> Result<()> {
        let mut zoom = shot.zoom;
        if let Some(focus) = &shot.focus {
            let (at, fitting) = self.aim(focus, state)?;
            self.key("camera.x", span.start, span.time, at.x, Ease::Smooth)?;
            self.key("camera.y", span.start, span.time, at.y, Ease::Smooth)?;
            zoom = zoom.or(Some(fitting));
        }
        for (name, value) in [
            ("camera.yaw", shot.yaw),
            ("camera.pitch", shot.pitch),
            ("camera.zoom", zoom),
        ] {
            if let Some(value) = value {
                self.key(name, span.start, span.time, value, Ease::Smooth)?;
            }
        }
        Ok(())
    }

    /// Camera moves of a script without any of its own.
    fn direct(&mut self, scene: &Scene, side: f32) -> Result<()> {
        let whole = Some(Focus::default());
        let shot = |yaw, pitch, zoom| Shot {
            yaw: Some(yaw),
            pitch: Some(pitch),
            zoom: Some(zoom),
            focus: whole.clone(),
        };
        let shot = match &scene.action {
            Action::Parts { .. } => shot(7., 55., 1.02),
            Action::Route(_) => shot(side * 5., 60., 0.94),
            Action::Explode { by } if *by > 0. => shot(-28., 24., 1.12),
            Action::Explode { .. } => shot(-8., 52., 1.),
            Action::Spread { .. } => shot(0., 84., 2.4),
            Action::Gather => shot(-8., 52., 1.),
            Action::Flip { .. } => shot(side * 8., 56., 1.),
            Action::Pour { .. } => shot(-8., 60., 1.),
            Action::Mask => shot(14., 50., 1.),
            Action::End { .. } => shot(47., 37., 1.16),
            _ => return Ok(()),
        };
        let state = self.base.clone();
        self.shoot(&shot, Span::of(scene), &state)
    }

    fn add(&mut self, scene: &Scene) -> Result<()> {
        let span = Span::of(scene);
        let current = self.state_at(span.start).to_owned();
        if let Some(energy) = energy(&scene.action) {
            self.key("music.energy", span.start, 0.05, energy, Ease::Linear)?;
        }
        match &scene.action {
            Action::Spec(task) => {
                ensure!(self.spec.is_none(), "there can be only one");
                let format = self.script.format;
                let spec = Spec::load(task, format, span.time, self.note(2.))?;
                self.spec = Some((spec, span));
            }
            Action::Sheet => {
                let files = &self.script.sheets;
                ensure!(!files.is_empty(), "the script has no `sheet` file");
                let load =
                    |file: &PathBuf| Sheet::load(file).with_context(|| file.display().to_string());
                let pages = files.iter().map(load).collect::<Result<_>>()?;
                self.sheet = Some((pages, span));
            }
            Action::Outline => self.outline = Some(span),
            Action::Parts { .. } => self.drops = self.rain(span),
            Action::Route(r) => {
                let nets = r.nets.iter().chain(&r.skip).chain(&r.first);
                self.check_nets(&nets.cloned().collect::<Vec<_>>(), &r.to)?;
                let takes = |net: &str| {
                    (r.nets.is_empty() || r.nets.iter().any(|n| n == net))
                        && !r.skip.iter().any(|n| n == net)
                };
                let settings = Settings {
                    time: 0.,
                    style: r.style,
                    order: r.order,
                    first: &r.first,
                    via: r.via.unwrap_or(VIA),
                    below: 1.,
                    grid: self.note(4.),
                };
                self.change(span, &r.to, takes, settings)?;
            }
            Action::Fly(f) => {
                ensure!(!f.nets.is_empty(), "`nets` is empty");
                self.check_nets(&f.nets, &f.to)?;
                let settings = Settings {
                    time: 0.,
                    style: Style::Pierce,
                    order: Order::Single,
                    first: &f.nets,
                    via: f.via.unwrap_or(VIA * 1.5),
                    below: if f.dive.unwrap_or(true) { 2.4 } else { 1. },
                    grid: self.note(4.),
                };
                self.change(span, &f.to, |net| f.nets.iter().any(|n| n == net), settings)?;
                self.chase(
                    span,
                    f.zoom.unwrap_or(0.34),
                    f.yaw,
                    f.pitch.unwrap_or(50.),
                    f.dive.unwrap_or(true),
                )?;
            }
            Action::Explode { by } => {
                let ease = if *by > 0. { Ease::Out } else { Ease::Smooth };
                self.key("explode", span.start, span.time, *by, ease)?;
            }
            Action::Spread { labels } => {
                ensure!(self.cards.is_none(), "there can be only one");
                ensure!(
                    self.pour.is_some(),
                    "the layers have no copper before `pour`"
                );
                let layers = self.state(&self.base).inner.len() + 2;
                ensure!(
                    labels.len() <= layers,
                    "{} labels for {layers} layers",
                    labels.len()
                );
                let share = |from: f32, time: f32| Span {
                    start: span.start + from * span.time,
                    time: time * span.time,
                };
                // The last one to land is the first one to go.
                let lift = share(0., 0.42);
                let mut leave = self.rain(lift);
                for (_, own) in &mut leave {
                    own.start = (lift.start + lift.end() - own.end()).max(lift.start);
                }
                let fade = share(0.3, 0.14);
                self.coat(fade, 0.)?;
                self.cards = Some(Cards {
                    out: share(0.44, 0.56),
                    back: None,
                    labels: labels.clone(),
                    leave,
                    land: Vec::new(),
                });
            }
            Action::Gather => {
                let share = |from: f32, time: f32| Span {
                    start: span.start + from * span.time,
                    time: time * span.time,
                };
                self.coat(share(0.38, 0.14), 1.)?;
                let land = self.rain(share(0.46, 0.54));
                let cards = self.cards.as_mut().context("no `spread` before it")?;
                ensure!(cards.back.is_none(), "there can be only one");
                (cards.back, cards.land) = (Some(share(0., 0.4)), land);
            }
            Action::Flip { by } => {
                let to = self.tracks.get("board.flip", span.start) + by;
                self.key("board.flip", span.start, span.time, to, Ease::Smooth)?;
            }
            Action::Pour { state } => {
                let state = state.clone().unwrap_or(current);
                let last = self.state(&state);
                ensure!(
                    !last.seeds.is_empty(),
                    "state {state:?} has no pour with a via"
                );
                self.reach = last
                    .sides
                    .iter()
                    .flat_map(|s| s.copper.iter().flatten())
                    .map(|p| {
                        let p = Vec2::new(p.x as f32 / 1e6, p.y as f32 / 1e6);
                        let distances = last.seeds.iter().map(|s| s.distance(p));
                        distances.fold(f32::MAX, f32::min)
                    })
                    .fold(1., f32::max);
                self.pour = Some((state, span));
                self.key("body.opacity", span.start, span.time, 1., Ease::Smooth)?;
            }
            Action::Mask => self.mask = Some(span),
            Action::Camera(shot) => self.shoot(shot, span, &current)?,
            Action::Animate(a) => {
                let values = match a.to {
                    Some(to) if a.values.is_empty() => vec![to],
                    None if !a.values.is_empty() => a.values.clone(),
                    _ => bail!("give either `to` or `values`"),
                };
                let step = span.time / values.len() as f32;
                for name in &a.what {
                    for (i, value) in values.iter().enumerate() {
                        let start = span.start + step * i as f32;
                        self.key(name, start, step, *value, a.ease)?;
                    }
                }
            }
            Action::Light(l) => {
                self.check_nets(&l.nets, &current)?;
                let lit = |net: &str| l.nets.iter().any(|n| n == net);
                let pulse = l.pulse.then(|| {
                    let traces: Vec<_> = self
                        .copper_at(span.start)
                        .0
                        .into_iter()
                        .filter(|t| lit(&t.net))
                        .collect();
                    // Vias join the sides, they do not appear again.
                    let vias = self.copper_at(span.start).1;
                    let settings = Settings {
                        time: span.time * 0.8,
                        style: Style::Flow,
                        order: Order::Together,
                        first: &[],
                        via: 0.,
                        below: 1.,
                        grid: self.note(4.),
                    };
                    plan(&traces, &vias, &settings)
                });
                self.lights.push(Spotlight {
                    start: span.start,
                    time: span.time,
                    nets: l.nets.iter().cloned().collect(),
                    color: color(l.color.as_deref().unwrap_or("#ffd27a"))?,
                    glow: l.glow.unwrap_or(5.),
                    others: l.others.unwrap_or(1.).clamp(0., 1.),
                    pulse,
                });
            }
            Action::Caption(c) => {
                for line in &c.text {
                    self.fill(line, span.start)?;
                }
            }
            Action::Title(t) => {
                for line in &t.text {
                    self.fill(line, span.start)?;
                }
                if t.place == Place::Left {
                    self.step_aside(span, true)?;
                }
            }
            Action::Stats(s) => {
                let texts = s.items.iter().flat_map(|i| [&i.value, &i.label]);
                for text in texts.chain(&s.text) {
                    self.fill(text, span.start)?;
                }
                self.step_aside(span, true)?;
            }
            Action::Measure => self.measures.push(span),
            Action::Tease { of } => {
                let mut later = self.script.scenes.iter().filter(|s| s.start > span.start);
                let scene = match of {
                    Some(name) => later
                        .find(|s| s.name == *name)
                        .with_context(|| format!("no later scene {name:?}"))?,
                    None => later
                        .find(|s| matches!(s.action, Action::End { .. }))
                        .context("no `end` to show; name a later scene with `of`")?,
                };
                let of = Span::of(scene);
                self.teases.push(Tease { span, of });
            }
            Action::Xray(x) => {
                ensure!(!x.nets.is_empty(), "`nets` is empty");
                let groups: Vec<_> = x.nets.iter().map(|n| listed(&n.net)).collect();
                let known = |net: &String, state: &String| self.state(state).has_net(net);
                for net in groups.concat() {
                    // A net can be split or get another name in between.
                    if !x.to.as_ref().is_some_and(|to| known(&net, to)) {
                        self.check_nets(&[net], &x.from)?;
                    }
                }
                let first = || Focus {
                    nets: groups[0]
                        .iter()
                        .filter(|n| known(n, &x.from))
                        .cloned()
                        .collect(),
                    ..Default::default()
                };
                let focus = x.focus.clone().unwrap_or_else(first);
                let (center, fitting) = self.aim(&focus, &x.from)?;
                let (_, width) = self.center();
                let mut nets = Vec::new();
                let mut legend = Vec::new();
                for (n, group) in x.nets.iter().zip(&groups) {
                    color(&n.color)?;
                    let label = n.label.as_ref().unwrap_or(&n.net);
                    legend.push((n.color.clone(), label.clone()));
                    nets.push(Tint {
                        nets: group.clone(),
                        color: bytes(&n.color),
                    });
                }
                let ground = x.ground.as_deref().unwrap_or("ground");
                legend.push((GROUND.to_owned(), ground.to_owned()));
                self.xrays.push(View {
                    span,
                    from: x.from.clone(),
                    to: x.to.clone(),
                    nets,
                    top: x.side == Face::Top,
                    center,
                    width: width * 1.3 * x.zoom.unwrap_or(fitting).max(0.05),
                    legend,
                });
            }
            Action::Layers(l) => {
                let shown = l.state.clone();
                let shown = shown.unwrap_or_else(|| self.state_at(span.start).to_owned());
                let count = self.state(&shown).inner.len() + 2;
                let pages = if l.pages.is_empty() {
                    let all = (1..=count).map(|layer| LayerPage {
                        layer: Some(layer),
                        ..Default::default()
                    });
                    all.collect()
                } else {
                    l.pages.clone()
                };
                let pages = pages.iter().map(|p| self.page(p, &shown, count));
                let pages = pages.collect::<Result<_>>()?;
                // Titles stand below the board and not on it.
                let titled = self.script.scenes.iter().any(|s| {
                    matches!(&s.action, Action::Title(t) if t.place == Place::Bottom)
                        && s.start < span.end()
                        && s.end() > span.start
                });
                self.books.push(Book {
                    span,
                    pages,
                    titled,
                });
            }
            Action::End { lines } => {
                for line in lines {
                    self.fill(line, span.start)?;
                }
                self.ending = Some(span);
                self.step_aside(span, false)?;
            }
            Action::Pause => {}
        }
        Ok(())
    }

    /// A picture of the scene `layers`, for a board with `count` layers.
    fn page(&self, page: &LayerPage, shown: &str, count: usize) -> Result<Page> {
        let state = page.state.as_deref().unwrap_or(shown);
        let layer = page.layer.map(|layer| {
            ensure!(
                (1..=count).contains(&layer),
                "`layer` is a number from 1 to {count}"
            );
            Ok(layer - 1)
        });
        let layer = layer.transpose()?;
        if let Some(own) = &page.color {
            color(own)?;
        }
        let own = page.color.as_deref().map(bytes);
        let mut legend = Vec::new();
        if let Some(layer) = layer {
            let shade = own.unwrap_or_else(|| plates::color(layer));
            let label = page.label.clone();
            let label = label.unwrap_or_else(|| format!("Layer {}", layer + 1));
            legend.push((plates::hex(shade), label));
        } else if let Some(label) = &page.label {
            legend.push((
                plates::hex(own.unwrap_or_else(|| plates::color(0))),
                label.clone(),
            ));
        } else {
            let board = self.state(state);
            let used: BTreeSet<_> = board.traces.iter().map(|t| board.layer(t)).collect();
            for layer in used {
                let shade = own.unwrap_or_else(|| plates::color(layer));
                legend.push((plates::hex(shade), format!("Layer {}", layer + 1)));
            }
        }
        let mut nets = Vec::new();
        for n in &page.nets {
            color(&n.color)?;
            let group = listed(&n.net);
            self.check_nets(&group, state)?;
            legend.push((
                n.color.clone(),
                n.label.clone().unwrap_or_else(|| n.net.clone()),
            ));
            nets.push(Tint {
                nets: group,
                color: bytes(&n.color),
            });
        }
        Ok(Page {
            state: state.to_owned(),
            layer,
            color: own,
            nets,
            across: page.width,
            legend,
        })
    }

    /// Shows or hides solder mask and print.
    fn coat(&mut self, span: Span, to: f32) -> Result<()> {
        for layer in ["mask.top", "mask.bottom", "silk.top", "silk.bottom"] {
            let name = format!("{layer}.opacity");
            self.key(&name, span.start, span.time, to, Ease::Smooth)?;
        }
        Ok(())
    }

    /// Large parts fall first, the small ones rain down after them.
    fn rain(&self, span: Span) -> Vec<(String, Span)> {
        let mut sizes: BTreeMap<String, f32> = BTreeMap::new();
        for p in self.states[&self.base].device_parts() {
            let corners = p.positions.iter().map(|q| Vec2::new(q[0], q[1]));
            if let Some((low, high)) = bounds(corners) {
                let entry = sizes.entry(p.name.clone()).or_default();
                *entry = entry.max((high - low).element_product());
            }
        }
        let mut order: Vec<_> = sizes.into_iter().collect();
        order.sort_by(|a, b| b.1.total_cmp(&a.1));
        let fall = FALL.min(span.time * 0.4);
        let steps = order.len().max(2) as f32 - 1.;
        let grid = self.note(4.);
        order
            .into_iter()
            .enumerate()
            .map(|(i, (name, _))| {
                let start = span.start + (span.time - fall) * (i as f32 / steps).powf(0.8);
                // Parts touch down on a sixteenth note.
                let landing = start + fall * LANDING;
                let landing = grid.map_or(landing, |g| (landing / g).round() * g);
                let start = landing - fall * LANDING;
                (name, Span { start, time: fall })
            })
            .collect()
    }

    /// All copper at a time between changes.
    pub fn copper_at(&self, t: f32) -> (Vec<Trace>, Vec<Via>) {
        self.changes
            .iter()
            .rfind(|c| c.start <= t)
            .map_or_else(Default::default, |c| {
                (c.traces().cloned().collect(), c.vias().cloned().collect())
            })
    }

    /// Adds the way from the current copper to that of state `to`, for the
    /// nets which `takes` accepts.
    fn change(
        &mut self,
        span: Span,
        to: &str,
        takes: impl Fn(&str) -> bool,
        settings: Settings<'_>,
    ) -> Result<()> {
        if let Some(last) = self.changes.last() {
            ensure!(
                span.start >= last.end - 1e-3,
                "it starts at {:.1} s, before the copper scene which ends at {:.1} s",
                span.start,
                last.end
            );
        }
        ensure!(
            self.pour
                .as_ref()
                .is_none_or(|(_, p)| p.start >= span.end()),
            "copper cannot change after the pour"
        );
        let from = self.state_at(span.start).to_owned();
        let (traces, vias) = self.copper_at(span.start);
        let target = self.state(to);
        let wanted: BTreeSet<_> = target.traces.iter().map(Trace::key).collect();
        let holes: BTreeSet<Spot> = target.vias.iter().map(|v| um(v.at)).collect();
        let stays = |t: &Trace| !takes(&t.net) || wanted.contains(&t.key());
        let via_stays = |v: &Via| !takes(&v.net) || holes.contains(&um(v.at));
        let (kept, gone): (Vec<_>, Vec<_>) = traces.into_iter().partition(stays);
        let (kept_vias, gone_vias): (Vec<_>, Vec<_>) = vias.into_iter().partition(via_stays);
        let known: BTreeSet<_> = kept.iter().map(Trace::key).collect();
        let known_holes: BTreeSet<Spot> = kept_vias.iter().map(|v| um(v.at)).collect();
        let added: Vec<_> = target
            .traces
            .iter()
            .filter(|t| takes(&t.net) && !known.contains(&t.key()))
            .cloned()
            .collect();
        let added_vias: Vec<_> = target
            .vias
            .iter()
            .filter(|v| takes(&v.net) && !known_holes.contains(&um(v.at)))
            .cloned()
            .collect();
        ensure!(
            !(added.is_empty() && added_vias.is_empty() && gone.is_empty() && gone_vias.is_empty()),
            "state {to:?} has no other copper there"
        );
        let old = self.state(&from);
        let moved = old.poses.iter().any(|(name, p)| {
            target
                .poses
                .get(name)
                .is_some_and(|q| p.at.distance(q.at) > 0.01 || p.angle != q.angle)
        });
        let new: Vec<String> = target
            .poses
            .keys()
            .filter(|name| !old.poses.contains_key(*name))
            .cloned()
            .collect();
        let burn = if gone.is_empty() && gone_vias.is_empty() {
            0.
        } else {
            BURN.min(span.time * 0.3)
        };
        let travel = if moved {
            TRAVEL.min(span.time * 0.15)
        } else {
            0.
        };
        let grow = burn + travel;
        let grow = self.note(4.).map_or(grow, |g| (grow / g).ceil() * g);
        self.notes.push(format!(
            "{to}: {} traces and {} vias added, {} and {} removed{}",
            added.len(),
            added_vias.len(),
            gone.len(),
            gone_vias.len(),
            if moved { ", parts moved" } else { "" }
        ));
        if !new.is_empty() {
            self.notes
                .push(format!("{to}: new parts {}", new.join(", ")));
        }
        self.drops.extend(new.into_iter().map(|name| {
            let start = span.start + grow;
            (name, Span { start, time: FALL })
        }));
        let settings = Settings {
            time: span.time - grow,
            ..settings
        };
        let plan = if settings.style == Style::Flash {
            // Everything is there at once.
            let mut plan = plan(&added, &added_vias, &settings);
            plan.traces
                .iter_mut()
                .for_each(|g| (g.start, g.end) = (0., 0.));
            plan.vias.iter_mut().for_each(|v| v.start = 0.);
            plan
        } else {
            plan(&added, &added_vias, &settings)
        };
        self.changes.push(Change {
            start: span.start,
            burn,
            grow: span.start + grow,
            end: span.end(),
            kept,
            kept_vias,
            gone,
            gone_vias,
            plan,
            from,
            to: to.to_owned(),
        });
        Ok(())
    }

    /// Keyframes of a camera which follows the head of the last change.
    fn chase(
        &mut self,
        span: Span,
        zoom: f32,
        yaw: Option<f32>,
        pitch: f32,
        dive: bool,
    ) -> Result<()> {
        const STEP: f32 = 0.2;
        let change = self.changes.last().context("no change")?;
        let (grow, way) = (change.grow, change.plan.way.clone());
        ensure!(!way.is_empty(), "these nets have no new traces");
        let enter = 0.9_f32.min(span.time * 0.25);
        self.key("camera.zoom", span.start, enter, zoom, Ease::Smooth)?;
        let start = self.tracks.get("camera.yaw", span.start);
        let yaw = yaw.unwrap_or(start + 24.);
        self.key("camera.yaw", span.start, span.time, yaw, Ease::Smooth)?;
        // A key at the very end would override the next camera move.
        let steps = (span.time / STEP - 0.01).ceil() as usize;
        for i in 0..steps {
            let at = span.start + STEP * i as f32;
            let ahead = at + STEP - grow;
            let Some((place, below)) = follow(&way, ahead) else {
                continue;
            };
            let below = if dive { below } else { 0. };
            // The first keys ease in from wherever the camera was.
            let hold = STEP.max(enter - STEP * i as f32);
            let pitch = pitch + (-34. - pitch) * below;
            self.key("camera.x", at, hold, place.x, Ease::Linear)?;
            self.key("camera.y", at, hold, place.y, Ease::Linear)?;
            self.key("camera.pitch", at, hold, pitch, Ease::Linear)?;
        }
        Ok(())
    }

    /// Notes about what the viewer would miss.
    fn review(&mut self) {
        let last = self
            .pour
            .as_ref()
            .map_or(self.state_at(f32::MAX), |(s, _)| s)
            .to_owned();
        self.notes.extend(self.states[&last].notes.iter().cloned());
        let bare = &self.states[&last].bare;
        if !bare.is_empty() {
            self.notes.push(format!(
                "no 3D model for {}; set `models` or leave them bare",
                bare.join(", ")
            ));
        }
        let end = self.script.end;
        for (i, scene) in self.script.scenes.iter().enumerate() {
            if scene.start >= end {
                self.notes.push(format!(
                    "{} starts after the end of the film",
                    place(i, scene)
                ));
            }
        }
        for (at, line) in &self.script.log {
            if *at >= end {
                self.notes
                    .push(format!("the log line {:?} comes too late", line.tool));
            }
        }
        let panel = self.has_panel();
        if self.script.format != Format::Wide && panel {
            self.notes.push(
                "the log takes the lower part of this format; keep its lines short".to_owned(),
            );
        }
        let layout = Layout::new(self.script.format, panel);
        for (i, scene) in self.script.scenes.iter().enumerate() {
            let Action::Title(title) = &scene.action else {
                continue;
            };
            let size = self.type_size(title.size);
            let (_, room) = titles::room(title.place, &layout, panel);
            for line in &title.text {
                let filled = self.fill(line, scene.start).unwrap_or_default();
                if titles::width(&filled, size) > room {
                    self.notes.push(format!(
                        "{}: {line:?} is too wide; break it or make it smaller",
                        place(i, scene)
                    ));
                }
            }
        }
    }

    /// Whether the log has a column of its own.
    pub fn has_panel(&self) -> bool {
        self.script.feed == Feed::Panel && !self.script.log.is_empty()
    }

    /// Letter height of a title.
    pub fn type_size(&self, size: Option<f32>) -> f32 {
        let wide = self.script.format == Format::Wide;
        size.unwrap_or(if wide { 72. } else { 60. })
    }

    /// Position of a part. It moves in the change which brings it elsewhere.
    pub fn pose(&self, name: &str, t: f32) -> Option<Pose> {
        let Some(c) = self.changes.iter().rfind(|c| c.start <= t) else {
            return self.state(&self.base).poses.get(name).copied();
        };
        let b = self.state(&c.to).poses.get(name).copied()?;
        let Some(a) = self.state(&c.from).poses.get(name).copied() else {
            // A part which this change brings. It falls where it belongs.
            return Some(b);
        };
        let start = c.start + c.burn;
        let f = smooth(part(t, start, c.grow - start));
        Some(Pose {
            at: a.at.lerp(b.at, f),
            angle: a.angle + (b.angle - a.angle) * f,
            bottom: b.bottom,
        })
    }

    /// Whether a part lies on its pads, 1, or is on the way to others, 0.
    pub fn rest(&self, name: &str, t: f32) -> f32 {
        let (Some(c), Some(now)) = (
            self.changes.iter().rfind(|c| c.start <= t),
            self.pose(name, t),
        ) else {
            return 1.;
        };
        let away = [&c.from, &c.to]
            .into_iter()
            .filter_map(|state| self.state(state).poses.get(name))
            .map(|p| p.at.distance(now.at))
            .fold(f32::INFINITY, f32::min);
        1. - (away / 0.3).min(1.)
    }

    /// Traces and vias on the board, as a viewer counts them.
    pub fn counts(&self, t: f32) -> (usize, usize) {
        if let Some((state, span)) = &self.pour
            && t >= span.start
        {
            let state = self.state(state);
            return (state.traces.len(), state.vias.len());
        }
        let Some(c) = self.changes.iter().rfind(|c| c.start <= t) else {
            return (0, 0);
        };
        let own = t - c.grow;
        let burning = if t < c.start + c.burn * 0.5 {
            (c.gone.len(), c.gone_vias.len())
        } else {
            (0, 0)
        };
        let traces = c.plan.traces.iter().filter(|g| own > g.start).count();
        let vias = c.plan.vias.iter().filter(|p| own > p.start).count();
        (
            c.kept.len() + burning.0 + traces,
            c.kept_vias.len() + burning.1 + vias,
        )
    }

    /// Real time of the run in seconds.
    pub fn clock(&self, t: f32) -> f32 {
        let scenes = self.script.scenes.iter().filter(|s| s.start <= t);
        scenes
            .filter_map(|s| s.clock.map(|[a, b]| a + (b - a) * part(t, s.start, s.time)))
            .fold(0., f32::max)
    }

    /// Whether any scene has a real time.
    pub fn has_clock(&self) -> bool {
        self.script.scenes.iter().any(|s| s.clock.is_some())
    }

    /// Replaces `{vias}`, `{vias:state}` and the like by recorded numbers.
    pub fn fill(&self, text: &str, t: f32) -> Result<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some((before, after)) = rest.split_once('{') {
            let (name, after) = after
                .split_once('}')
                .with_context(|| format!("no closing brace in {text:?}"))?;
            out.push_str(before);
            if let Some(what) = name.strip_prefix("covered:") {
                let (net, state) = what
                    .split_once(':')
                    .with_context(|| format!("{{{name}}}: write covered:NET:state"))?;
                ensure!(
                    self.states.contains_key(state),
                    "{{{name}}}: no state {state:?}"
                );
                let nets = listed(net);
                self.check_nets(&nets, state)?;
                let share = self.state(state).covered(&nets) * 100.;
                out.push_str(&format!("{share:.0}%"));
                rest = after;
                continue;
            }
            let (what, state) = match name.split_once(':') {
                Some((what, state)) => {
                    ensure!(
                        self.states.contains_key(state),
                        "{{{name}}}: no state {state:?}"
                    );
                    (what, Some(self.state(state)))
                }
                None => (name, None),
            };
            let now = || state.unwrap_or(self.state(self.state_at(t)));
            let nets = |s: &State| {
                let nets: BTreeSet<_> = s.traces.iter().map(|t| &t.net).collect();
                nets.len()
            };
            let value = match what {
                "traces" => state.map_or(self.counts(t).0, |s| s.traces.len()),
                "vias" => state.map_or(self.counts(t).1, |s| s.vias.len()),
                "parts" => now().poses.len(),
                "nets" => nets(now()),
                "length" => now().length().round() as usize,
                "time" => {
                    let clock = self.clock(t) as u32;
                    out.push_str(&format!("{:02}:{:02}", clock / 60, clock % 60));
                    rest = after;
                    continue;
                }
                _ => bail!(
                    "unknown {{{name}}}. Known: traces, vias, parts, nets, length, time, each also with :state, and covered:NET:state"
                ),
            };
            out.push_str(&value.to_string());
            rest = after;
        }
        out.push_str(rest);
        Ok(out)
    }

    pub fn duration(&self) -> f32 {
        self.script.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_leave_before_the_layers_spread_and_return_after() {
        let span = |start, time| Span { start, time };
        let part = |start, time| vec![("U1".to_owned(), span(start, time))];
        let cards = Cards {
            out: span(2., 2.),
            back: Some(span(8., 2.)),
            labels: Vec::new(),
            leave: part(0., 1.),
            land: part(11., 1.),
        };
        assert!(cards.flight("U1", -0.1).is_none());
        assert!(cards.flight("U2", 5.).is_none());
        assert!(matches!(cards.flight("U1", 0.5), Some(Flight::Leaving(f)) if f == 0.5));
        assert!(matches!(cards.flight("U1", 5.), Some(Flight::Away)));
        assert!(matches!(cards.flight("U1", 11.5), Some(Flight::Falling(_))));
        // It stays where it fell.
        assert!(matches!(cards.flight("U1", 60.), Some(Flight::Falling(s)) if s.at(60.) == 1.));
        let apart = [1., 3., 5., 9., 12.].map(|t| cards.apart(t));
        assert_eq!(apart, [0., 0.5, 1., 0.5, 0.]);
        assert_eq!([cards.label(0, 5.), cards.label(0, 9.)], [1., 0.]);
    }
}
