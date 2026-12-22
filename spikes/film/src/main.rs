//! Films the work of an agent: board states recorded during a run become one
//! continuous shot. Parts drop, traces grow from their pads, removed copper
//! burns away, pours flow out of their vias. See README.md.

mod board;
mod overlay;
mod props;
mod shapes;
mod sheet;
mod stage;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use bevy::math::{Quat, Vec2, Vec3};
use bevy::prelude::Transform;
use foilfern_render3d::SurfaceRole;
use serde::Deserialize;

use board::{Growth, Pop, Pose, State, Trace, Via};
use overlay::{Line, Moment, Overlay};
use shapes::Triangles;
use sheet::Sheet;
use stage::{Look, Stage};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    title: String,
    end: Vec<String>,
    /// The schematic page as SVG. It draws itself before the board appears.
    sheet: Option<PathBuf>,
    states: Vec<Shot>,
    finish: Finish,
    /// Bodies for parts without a 3D model, by designator (see `props`).
    #[serde(default)]
    stand_ins: BTreeMap<String, String>,
    /// Corrections of wrongly placed 3D models in board millimeters.
    #[serde(default)]
    shifts: BTreeMap<String, [f32; 2]>,
}

/// One recorded state and how the film gets there.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shot {
    project: PathBuf,
    /// Seconds in which new copper grows.
    #[serde(default)]
    grow: f32,
    #[serde(default)]
    hold: f32,
    /// Real time of the run at the start and end of the shot, in seconds.
    clock: [f32; 2],
    /// Board position and zoom of a close-up.
    focus: Option<[f32; 3]>,
    #[serde(default)]
    lines: Vec<Line>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    clock: [f32; 2],
    lines: Vec<Line>,
}

/// A shot with its copper changes. Times of its fields are relative.
struct Change {
    start: f32,
    burn: f32,
    travel: f32,
    end: f32,
    kept: Vec<Trace>,
    kept_vias: Vec<Via>,
    gone: Vec<Trace>,
    gone_vias: Vec<Via>,
    growth: Vec<Growth>,
    pops: Vec<Pop>,
}

const OUTLINE: f32 = 1.4;
const DROP: f32 = 3.4;
const FLOOD: f32 = 2.8;
const MASK: f32 = 2.0;
const ENDING: f32 = 6.5;

const COPPER: Look = Look::metal([0.90, 0.58, 0.30, 1.]);
const GOLD: Look = Look::metal([0.96, 0.78, 0.44, 1.]);
const TOP: Look = Look::flat([0.92, 0.40, 0.22, 1.]);
const BOTTOM: Look = Look::flat([0.16, 0.42, 0.95, 1.]);
/// Light of finished traces. The bottom ones shine through the board.
const CALM: [f32; 2] = [0.10, 1.5];
const TOP_LIGHT: [f32; 3] = [1.0, 0.42, 0.18];
const BOTTOM_LIGHT: [f32; 3] = [0.20, 0.52, 1.0];
const FIRE: [f32; 3] = [1.0, 0.07, 0.04];

/// How long ago the head passed, with the glow of that piece.
const TRAIL: [(f32, f32, f32); 4] = [
    (0., 0.06, 16.),
    (0.06, 0.2, 6.),
    (0.2, 0.5, 2.),
    (0.5, 1.1, 0.6),
];
/// The spark at the end of a growing trace.
const SPARK: f32 = 42.;

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * t * (t * (t * 6. - 15.) + 10.)
}

fn part(t: f32, start: f32, length: f32) -> f32 {
    ((t - start) / length.max(1e-3)).clamp(0., 1.)
}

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
    if t < 0.72 {
        1. - (t / 0.72).powi(2)
    } else {
        let u = (t - 0.72) / 0.28;
        0.045 * 4. * u * (1. - u)
    }
}

/// Seconds of the schematic before the board starts, and of their overlap.
const PROLOGUE: f32 = sheet::DRAWING + 1.5;
const HANDOVER: f32 = 0.7;

struct Film {
    script: Script,
    sheet: Option<Sheet>,
    /// All other times count from the end of the prologue.
    prologue: f32,
    states: Vec<State>,
    changes: Vec<Change>,
    lines: Vec<(f32, Line)>,
    /// Drop order: name, start time.
    drops: Vec<(String, f32)>,
    reach: f32,
    flood: f32,
    mask: f32,
    ending: f32,
}

#[derive(Clone, Copy)]
struct Key {
    at: f32,
    yaw: f32,
    pitch: f32,
    distance: f32,
    target: Vec2,
    /// How far right of the middle the target stands, relative to the
    /// distance. The log is on the left.
    aside: f32,
}

impl Film {
    fn new(script: Script) -> Result<Self> {
        let sheet = script.sheet.as_deref().map(Sheet::load).transpose()?;
        let prologue = if sheet.is_some() { PROLOGUE } else { 0. };
        let mut states = script
            .states
            .iter()
            .map(|s| State::load(&s.project).with_context(|| s.project.display().to_string()))
            .collect::<Result<Vec<_>>>()?;
        let last = states.last_mut().context("no states")?;
        for (name, [x, y]) in &script.shifts {
            for part in last.mesh.parts.iter_mut().filter(|p| p.name == *name) {
                for p in &mut part.positions {
                    p[0] += x;
                    p[1] += y;
                }
            }
        }
        for (name, kind) in &script.stand_ins {
            let pose = *last
                .poses
                .get(name)
                .with_context(|| format!("{name} is not on the board"))?;
            let bodies = props::build(kind, name, pose, last.thickness)?;
            last.mesh.parts.extend(bodies);
        }
        let states = states;
        let mut at = OUTLINE + DROP + script.states[0].hold;
        let mut changes = Vec::new();
        let mut lines: Vec<(f32, Line)> = script.states[0]
            .lines
            .iter()
            .map(|l| (l.at - prologue, l.clone()))
            .collect();
        for (i, shot) in script.states.iter().enumerate().skip(1) {
            let (old, new) = (&states[i - 1], &states[i]);
            let (traces, vias) = board::added(old, new);
            let (gone, gone_vias) = board::added(new, old);
            let (added, _) = (traces.len(), vias.len());
            let (growth, pops) = board::grow(&traces, &vias, shot.grow);
            let burn = if gone.is_empty() { 0. } else { 1.15 };
            let moved = old.poses.iter().any(|(name, p)| {
                new.poses
                    .get(name)
                    .is_some_and(|q| p.at.distance(q.at) > 0.01 || p.angle != q.angle)
            });
            let travel = if moved { 0.6 } else { 0. };
            let known = board::added(new, old);
            let is_gone = |t: &Trace| {
                known
                    .0
                    .iter()
                    .any(|g| g.a == t.a && g.b == t.b && g.top == t.top && g.width == t.width)
            };
            let end = at + burn + travel + shot.grow + shot.hold;
            eprintln!(
                "shot {i}: {:.1}-{end:.1} s, {added} traces and {} vias added, {} and {} removed, moved {moved}",
                at,
                vias.len(),
                gone.len(),
                gone_vias.len()
            );
            changes.push(Change {
                start: at,
                burn,
                travel,
                end,
                kept: old.traces.iter().filter(|t| !is_gone(t)).cloned().collect(),
                kept_vias: old
                    .vias
                    .iter()
                    .filter(|v| !gone_vias.iter().any(|g| g.at == v.at))
                    .cloned()
                    .collect(),
                gone,
                gone_vias,
                growth,
                pops,
            });
            lines.extend(shot.lines.iter().map(|l| (at + l.at, l.clone())));
            at = end;
        }
        lines.extend(script.finish.lines.iter().map(|l| (at + l.at, l.clone())));
        let (flood, mask) = (at, at + FLOOD);
        let ending = mask + MASK;

        // Large parts first, the small ones rain down after them.
        let last = states.last().context("no states")?;
        let mut sizes: BTreeMap<String, f32> = BTreeMap::new();
        for p in last.device_parts() {
            let (mut low, mut high) = (Vec2::MAX, Vec2::MIN);
            for q in &p.positions {
                low = low.min(Vec2::new(q[0], q[1]));
                high = high.max(Vec2::new(q[0], q[1]));
            }
            let area = (high - low).element_product();
            let entry = sizes.entry(p.name.clone()).or_default();
            *entry = entry.max(area);
        }
        let mut order: Vec<_> = sizes.into_iter().collect();
        order.sort_by(|a, b| b.1.total_cmp(&a.1));
        let count = order.len().max(1) as f32;
        let drops = order
            .into_iter()
            .enumerate()
            .map(|(i, (name, _))| {
                (
                    name,
                    OUTLINE * 0.75 + (DROP - 0.75) * (i as f32 / count).powf(0.8),
                )
            })
            .collect();
        let reach = last.sides[0]
            .copper
            .iter()
            .flatten()
            .map(|p| {
                let p = Vec2::new(p.x as f32 / 1e6, p.y as f32 / 1e6);
                last.seeds
                    .iter()
                    .map(|s| s.distance(p))
                    .fold(f32::MAX, f32::min)
            })
            .filter(|d| *d < 1e6)
            .fold(1., f32::max);
        let named: Vec<&str> = last.poses.keys().map(String::as_str).collect();
        let bodies: Vec<&str> = last.device_parts().map(|p| p.name.as_str()).collect();
        let missing: Vec<_> = named.iter().filter(|n| !bodies.contains(n)).collect();
        eprintln!("parts without a 3D model: {missing:?}; flood reach {reach:.1} mm");
        Ok(Self {
            script,
            sheet,
            prologue,
            states,
            changes,
            lines,
            drops,
            reach,
            flood,
            mask,
            ending,
        })
    }

    fn duration(&self) -> f32 {
        self.ending + ENDING
    }

    /// The finished picture `at` seconds after the start of the film.
    fn picture(&self, stage: &mut Stage, overlay: &Overlay, at: f32) -> Result<Vec<u8>> {
        let t = at - self.prologue;
        self.apply(stage, t)?;
        let mut frame = stage.frame()?;
        if let Some(sheet) = &self.sheet {
            let leave = smooth(part(t, -HANDOVER, HANDOVER + 0.25));
            sheet.draw(&mut frame, stage.size(), at - 0.4, leave);
        }
        overlay.draw(&mut frame, &self.moment(t))?;
        // Fine grain hides the steps of the dark gradients after encoding.
        let mut noise = (at * 1000.) as u32 | 1;
        for pixel in frame.as_chunks_mut::<4>().0 {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let grain = (noise % 4) as i16 - 1;
            for c in &mut pixel[..3] {
                *c = (i16::from(*c) + grain).clamp(0, 255) as u8;
            }
        }
        Ok(frame)
    }

    fn center(&self) -> (Vec2, f32) {
        let (mut low, mut high) = (Vec2::MAX, Vec2::MIN);
        for p in &self.states[0].outline {
            low = low.min(*p);
            high = high.max(*p);
        }
        ((low + high) / 2., (high - low).x.max((high - low).y * 1.5))
    }

    fn camera(&self, t: f32) -> (Vec3, Vec3) {
        let (center, width) = self.center();
        let d = width * 1.78;
        let key = |at, yaw: f32, pitch: f32, zoom: f32, target| Key {
            at,
            yaw: (yaw - 90.).to_radians(),
            pitch: pitch.to_radians(),
            distance: d * zoom,
            target,
            aside: 0.15,
        };
        let mut keys = vec![
            key(0., -24., 47., 1.12, center),
            key(OUTLINE + DROP, 7., 55., 1.02, center),
        ];
        let mut side = -1.;
        for (change, shot) in self.changes.iter().zip(self.script.states.iter().skip(1)) {
            let middle = change.start + change.burn + change.travel + 0.35;
            if let Some([x, y, zoom]) = shot.focus {
                keys.push(key(middle, side * 3., 66., zoom, Vec2::new(x, y)));
                keys.push(key(change.end - 0.2, side * 5., 64., zoom, Vec2::new(x, y)));
            } else {
                keys.push(key(middle + 0.8, side * 3., 74., 0.94, center));
                keys.push(key(change.end, side * 6., 71., 0.97, center));
            }
            side = -side;
        }
        keys.push(key(self.flood + 1.6, -8., 62., 1., center));
        keys.push(key(self.ending, 14., 50., 1., center));
        keys.push(Key {
            aside: 0.205,
            ..key(self.duration(), 47., 37., 1.16, center)
        });
        keys.dedup_by(|b, a| b.at <= a.at);
        let i = keys
            .iter()
            .rposition(|k| k.at <= t)
            .unwrap_or(0)
            .min(keys.len() - 2);
        let (a, b) = (keys[i], keys[i + 1]);
        let f = smooth(part(t, a.at, b.at - a.at));
        let l = |x: f32, y: f32| x + (y - x) * f;
        let (yaw, pitch, distance) = (
            l(a.yaw, b.yaw),
            l(a.pitch, b.pitch),
            l(a.distance, b.distance),
        );
        let back = Vec3::new(
            yaw.cos() * pitch.cos(),
            yaw.sin() * pitch.cos(),
            pitch.sin(),
        );
        // The board stands right of the log.
        let right = (-back).cross(Vec3::Z).normalize();
        let aside = distance * l(a.aside, b.aside);
        let target = a.target.lerp(b.target, f).extend(0.) - right * aside;
        (target + back * distance, target)
    }

    /// Index of the shot in progress, `None` before the first one.
    fn shot(&self, t: f32) -> Option<usize> {
        self.changes.iter().rposition(|c| t >= c.start)
    }

    fn pose(&self, name: &str, t: f32) -> Option<Pose> {
        let Some(i) = self.shot(t) else {
            return self.states[0].poses.get(name).copied();
        };
        let c = &self.changes[i];
        let (a, b) = (
            self.states[i].poses.get(name).copied()?,
            self.states[i + 1].poses.get(name).copied()?,
        );
        let f = smooth(part(t, c.start + c.burn, c.travel));
        Some(Pose {
            at: a.at.lerp(b.at, f),
            angle: a.angle + (b.angle - a.angle) * f,
        })
    }

    fn cast(&self, stage: &mut Stage) {
        for p in self.states.last().unwrap().device_parts() {
            stage.body(&p.name, p);
        }
    }

    fn apply(&self, stage: &mut Stage, t: f32) -> Result<()> {
        let (from, to) = self.camera(t);
        stage.look(from, to);
        let last = self.states.last().unwrap();
        let top = last.thickness;
        let shot = self.shot(t);
        let now = shot.map_or(0, |i| {
            let c = &self.changes[i];
            i + usize::from(t >= c.start + c.burn + c.travel * 0.5)
        });
        let state = &self.states[now];

        // Parts.
        for (name, start) in &self.drops {
            let f = part(t, *start, 0.62);
            let (Some(pose), Some(model)) = (self.pose(name, t), last.poses.get(name)) else {
                continue;
            };
            let turn = Quat::from_rotation_z((pose.angle - model.angle).to_radians());
            let up = fall(f) * 34.;
            let at = pose.at.extend(up) - turn * model.at.extend(0.);
            stage.pose(
                name,
                Transform::from_translation(at).with_rotation(turn),
                f > 0.,
            );
        }

        // Outline and body.
        let shown = smooth(part(t, OUTLINE * 0.45, 0.9));
        let flood = part(t, self.flood, FLOOD);
        let mask = part(t, self.mask, MASK);
        self.outline(stage, t, top);
        let body = if t < self.flood {
            &self.states[0]
        } else {
            last
        };
        let triangles = |role| {
            let mut out = Triangles::default();
            for p in body.mesh.parts.iter().filter(|p| p.role == role) {
                out.positions.extend(&p.positions);
                out.normals.extend(&p.normals);
            }
            out
        };
        let mut table = Triangles::default();
        table.capsule(Vec2::splat(-400.), Vec2::splat(400.), 1200., -9., 1.);
        stage.surface(
            "table",
            table,
            Look {
                roughness: 0.95,
                ..Look::flat([0.13, 0.16, 0.2, 1.])
            },
        );
        let dark = Look::flat([0.10, 0.135, 0.18, 0.42 * shown]);
        let board = Look::flat([0.20, 0.25, 0.19, 1.]);
        stage.surface(
            "body",
            triangles(SurfaceRole::Substrate),
            mix(dark, board, smooth(flood)),
        );
        stage.surface("barrels", triangles(SurfaceRole::Copper), GOLD.alpha(shown));
        for (i, name) in ["pads top", "pads bottom"].into_iter().enumerate() {
            let (z, up) = level(i == 0, top, 0.02);
            let mut pads = Triangles::default();
            if shown > 0. {
                pads.polygons(&state.sides[i].pads, z, up)?;
            }
            stage.surface(name, pads, GOLD.alpha(shown));
        }

        self.copper(stage, t, top, flood)?;
        self.pour(stage, flood, top)?;
        self.print(stage, mask, top)?;
        Ok(())
    }

    fn outline(&self, stage: &mut Stage, t: f32, top: f32) {
        let points = &self.states[0].outline;
        let total: f32 = points.windows(2).map(|w| w[0].distance(w[1])).sum();
        let head = smooth(part(t, 0.1, OUTLINE)) * total;
        let fade = 1. - part(t, OUTLINE + 0.4, 1.4);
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
        let rest = 1. - part(t, self.flood, 1.);
        stage.surface("outline", line, look.alpha(rest));
    }

    fn copper(&self, stage: &mut Stage, t: f32, top: f32, flood: f32) -> Result<()> {
        let names = [
            ["trail top 0", "trail bottom 0"],
            ["trail top 1", "trail bottom 1"],
            ["trail top 2", "trail bottom 2"],
            ["trail top 3", "trail bottom 3"],
        ];
        let mut settled = [Triangles::default(), Triangles::default()];
        let mut trail: [[Triangles; 2]; 4] = Default::default();
        let mut sparks = [Triangles::default(), Triangles::default()];
        let mut burning = Triangles::default();
        let (mut rings, mut fresh, mut holes) = (
            Triangles::default(),
            Triangles::default(),
            Triangles::default(),
        );
        let mut burn_look = Look::flat([0.6, 0.05, 0.03, 1.]);
        let mut via = |v: &Via, scale: f32, hot: bool| {
            let r = v.size / 2. * scale;
            for is_top in [true, false] {
                let (z, up) = level(is_top, top, 0.05);
                if hot { &mut fresh } else { &mut rings }.disc(v.at, r, z, up);
                holes.disc(v.at, r * 0.48, z + up * 0.01, up);
            }
        };
        let line = |out: &mut Triangles, a, b, width, is_top| {
            let (z, up) = level(is_top, top, 0.04);
            out.capsule(a, b, width, z, up);
        };
        if let Some(i) = self.shot(t).filter(|_| flood < 1.) {
            let c = &self.changes[i];
            for t in &c.kept {
                line(&mut settled[usize::from(!t.top)], t.a, t.b, t.width, t.top);
            }
            for v in &c.kept_vias {
                via(v, 1., false);
            }
            let burn = part(t, c.start, c.burn);
            if c.burn > 0. && burn < 1. {
                let width = 1. + 0.5 * (1. - part(burn, 0., 0.3)) - part(burn, 0.35, 0.65);
                for t in &c.gone {
                    line(&mut burning, t.a, t.b, t.width * width.max(0.02), t.top);
                }
                for v in &c.gone_vias {
                    via(v, width.clamp(0.02, 1.), false);
                }
                let heat = part(burn, 0., 0.12) * (1. - part(burn, 0.4, 0.6));
                burn_look = burn_look.glowing(FIRE, 0.6 + 9. * heat);
            }
            let own = t - c.start - c.burn - c.travel;
            for g in &c.growth {
                let side = usize::from(!g.trace.top);
                let time = (g.end - g.start).max(1e-3);
                let (a, b) = (g.trace.a, g.trace.b);
                let piece = |young: f32, old: f32, out: &mut Triangles| {
                    let from = ((own - old - g.start) / time).clamp(0., 1.);
                    let to = ((own - young - g.start) / time).clamp(0., 1.);
                    if to > from {
                        line(
                            out,
                            a.lerp(b, from),
                            a.lerp(b, to),
                            g.trace.width,
                            g.trace.top,
                        );
                    }
                };
                if own > g.start && own < g.end {
                    let at = a.lerp(b, (own - g.start) / time);
                    let (z, up) = level(g.trace.top, top, 0.06);
                    let flicker = 1. + 0.18 * (own * 47. + a.x * 9.).sin();
                    let r = (g.trace.width * 0.62).max(0.17) * flicker;
                    sparks[side].disc(at, r, z, up);
                }
                piece(TRAIL[3].1, 1e6, &mut settled[side]);
                for (bin, (young, old, _)) in TRAIL.iter().enumerate() {
                    piece(*young, *old, &mut trail[bin][side]);
                }
            }
            for p in c.pops.iter().filter(|p| own > p.start) {
                let age = own - p.start;
                via(
                    &p.via,
                    part(age, 0., 0.1) * (1. + 1.3 * (-7. * age).exp()),
                    age < 0.35,
                );
            }
        }
        // The pour turns the drawing colors into copper.
        let to_copper = smooth(flood);
        for (side, (look, light)) in [(TOP, TOP_LIGHT), (BOTTOM, BOTTOM_LIGHT)]
            .into_iter()
            .enumerate()
        {
            let name = ["traces top", "traces bottom"][side];
            let calm = look.glowing(light, CALM[side]);
            stage.surface(
                name,
                std::mem::take(&mut settled[side]),
                mix(calm, COPPER, to_copper),
            );
            stage.surface(
                ["sparks top", "sparks bottom"][side],
                std::mem::take(&mut sparks[side]),
                look.glowing(light, SPARK),
            );
            for (bin, (_, _, glow)) in TRAIL.iter().enumerate() {
                stage.surface(
                    names[bin][side],
                    std::mem::take(&mut trail[bin][side]),
                    look.glowing(light, *glow),
                );
            }
        }
        stage.surface("burning", burning, burn_look);
        stage.surface("vias", rings, GOLD);
        stage.surface("new vias", fresh, GOLD.glowing([1., 0.7, 0.3], 3.2));
        stage.surface("holes", holes, Look::flat([0.02, 0.025, 0.03, 1.]));
        Ok(())
    }

    fn pour(&self, stage: &mut Stage, flood: f32, top: f32) -> Result<()> {
        let last = self.states.last().unwrap();
        let mut copper = [Triangles::default(), Triangles::default()];
        let mut edge = Triangles::default();
        if flood > 0. {
            let radius = self.reach * (0.25 * flood + 0.75 * flood * flood) + 0.2;
            let area = shapes::discs(&last.seeds, radius)?;
            let inner = shapes::discs(&last.seeds, radius - 0.35)?;
            for (i, side) in last.sides.iter().enumerate() {
                let (z, up) = level(i == 0, top, 0.015);
                if flood >= 1. {
                    copper[i].polygons(&side.copper, z, up)?;
                    continue;
                }
                let wet = shapes::common(&side.copper, &area)?;
                copper[i].polygons(&wet, z, up)?;
                if i == 0 {
                    edge.polygons(&shapes::without(&wet, &inner)?, z + up * 0.01, up)?;
                }
            }
        }
        let [a, b] = copper;
        stage.surface("copper top", a, COPPER);
        stage.surface("copper bottom", b, COPPER);
        let glow = 5. * (1. - flood).sqrt();
        stage.surface("pour edge", edge, COPPER.glowing([1., 0.5, 0.18], glow));
        Ok(())
    }

    fn print(&self, stage: &mut Stage, progress: f32, top: f32) -> Result<()> {
        let last = self.states.last().unwrap();
        let (mut low, mut high) = (Vec2::MAX, Vec2::MIN);
        for p in &last.outline {
            low = low.min(*p - 1.);
            high = high.max(*p + 1.);
        }
        let wipe = |from: f32, to: f32| {
            let f = smooth(part(progress, from, to - from));
            low.x + (high.x - low.x) * f
        };
        let (mask_x, silk_x) = (wipe(0., 0.72), wipe(0.28, 1.));
        let mask = Look {
            color: [0.0, 0.27, 0.175, 0.95],
            glow: [0.; 3],
            metallic: 0.05,
            roughness: 0.3,
        };
        let white = Look::flat([0.86, 0.88, 0.87, 1.]);
        for (i, side) in last.sides.iter().enumerate() {
            let (mut resist, mut silk, mut front) = (
                Triangles::default(),
                Triangles::default(),
                Triangles::default(),
            );
            let (z, up) = level(i == 0, top, 0.05);
            if progress > 0. {
                let part = |paths, x: f32| {
                    shapes::common(paths, &shapes::rectangle(low, Vec2::new(x, high.y)))
                };
                resist.polygons(&part(&side.mask, mask_x)?, z, up)?;
                silk.polygons(&part(&side.silk, silk_x)?, z + up * 0.02, up)?;
                if progress < 0.72 {
                    let strip = shapes::rectangle(
                        Vec2::new(mask_x - 0.3, low.y),
                        Vec2::new(mask_x, high.y),
                    );
                    front.polygons(&shapes::common(&side.mask, &strip)?, z + up * 0.01, up)?;
                }
            }
            let names = [
                ["mask top", "silk top", "front top"],
                ["mask bottom", "silk bottom", "front bottom"],
            ][i];
            stage.surface(names[0], resist, mask);
            stage.surface(names[1], silk, white);
            stage.surface(names[2], front, mask.glowing([0.15, 1., 0.6], 4.));
        }
        Ok(())
    }

    fn moment(&self, t: f32) -> Moment<'_> {
        let shots = &self.script.states;
        let (clock, traces, vias) = if t >= self.flood {
            let [a, b] = self.script.finish.clock;
            let last = self.states.last().unwrap();
            (
                a + (b - a) * part(t, self.flood, FLOOD + MASK),
                last.traces.len(),
                last.vias.len(),
            )
        } else if let Some(i) = self.shot(t) {
            let c = &self.changes[i];
            let [a, b] = shots[i + 1].clock;
            let own = t - c.start - c.burn - c.travel;
            let burning = if part(t, c.start, c.burn) < 0.5 && c.burn > 0. {
                (c.gone.len(), c.gone_vias.len())
            } else {
                (0, 0)
            };
            (
                a + (b - a) * part(t, c.start, c.end - c.start),
                c.kept.len() + burning.0 + c.growth.iter().filter(|g| own > g.start).count(),
                c.kept_vias.len() + burning.1 + c.pops.iter().filter(|p| own > p.start).count(),
            )
        } else {
            let [a, b] = shots[0].clock;
            (
                a + (b - a)
                    * part(
                        t,
                        -self.prologue,
                        self.prologue + OUTLINE + DROP + shots[0].hold,
                    ),
                0,
                0,
            )
        };
        Moment {
            time: t,
            lines: &self.lines,
            clock,
            traces,
            vias,
            closing: smooth(part(t, self.ending + 1.2, 1.1)),
            title: &self.script.title,
            end: &self.script.end,
        }
    }
}

/// Height of a surface above (or below) the board and its normal.
fn level(top: bool, thickness: f32, offset: f32) -> (f32, f32) {
    if top {
        (thickness + offset, 1.)
    } else {
        (-offset, -1.)
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage =
        "film SCRIPT.json OUT.mp4 [WIDTHxHEIGHT] [FPS]\nfilm SCRIPT.json still OUT_DIR SECONDS...";
    let [script, output, rest @ ..] = args.as_slice() else {
        bail!("{usage}");
    };
    let film = Film::new(serde_json::from_slice(&std::fs::read(script)?)?)?;
    eprintln!(
        "{:.1} s: flood {:.1}, mask {:.1}, ending {:.1}",
        film.duration(),
        film.flood,
        film.mask,
        film.ending
    );
    if output == "still" {
        let [dir, times @ ..] = rest else {
            bail!("{usage}");
        };
        let (w, h) = (1280, 720);
        let mut stage = Stage::new(w, h)?;
        let overlay = Overlay::new(w, h);
        film.cast(&mut stage);
        for time in times {
            let t: f32 = time.parse()?;
            let frame = film.picture(&mut stage, &overlay, t)?;
            let size = resvg::tiny_skia::IntSize::from_wh(w, h).unwrap();
            resvg::tiny_skia::Pixmap::from_vec(frame, size)
                .context("frame")?
                .save_png(format!("{dir}/still-{t:05.1}.png"))?;
        }
        return Ok(());
    }
    let (w, h) = match rest.first() {
        Some(size) => {
            let (w, h) = size.split_once('x').context(usage)?;
            (w.parse()?, h.parse()?)
        }
        None => (1920, 1080),
    };
    let fps: u32 = rest.get(1).map_or(Ok(30), |f| f.parse())?;
    let mut stage = Stage::new(w, h)?;
    let overlay = Overlay::new(w, h);
    film.cast(&mut stage);
    let mut encoder = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt"])
        .args(["rgba", "-s", &format!("{w}x{h}"), "-r", &fps.to_string()])
        .args(["-i", "-", "-c:v", "libx264", "-preset", "medium", "-crf"])
        .args(["17", "-pix_fmt", "yuv420p", "-movflags", "+faststart"])
        .arg(output)
        .stdin(Stdio::piped())
        .spawn()
        .context("ffmpeg")?;
    let mut pipe = encoder.stdin.take().context("ffmpeg input")?;
    let count = ((film.prologue + film.duration()) * fps as f32) as u32;
    let start = Instant::now();
    for i in 0..count {
        let t = i as f32 / fps as f32;
        pipe.write_all(&film.picture(&mut stage, &overlay, t)?)?;
        if i % 100 == 0 {
            eprintln!("{i}/{count} frames, {:.0} s", start.elapsed().as_secs_f32());
        }
    }
    drop(pipe);
    if !encoder.wait()?.success() {
        bail!("ffmpeg failed");
    }
    Ok(())
}
