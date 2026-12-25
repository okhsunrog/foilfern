//! The sound of a film. Every sound comes from something in the picture and
//! starts with it: parts touch down, traces play notes from left to right,
//! vias ring where they come out. The generated music uses the same chords,
//! gets fuller with the board and sinks under water where the camera dives.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use bevy::math::Vec2;

use crate::board::bounds;
use crate::film::{Change, Film, LANDING};
use crate::growth::head;
use crate::script::{Action, Mood, Sounds, Tone};
use crate::synth::{self, Noise, RATE, Stereo, pitch};
use crate::tracks::{part, smooth};
use crate::xray;

mod quiet;

/// Chords of the four bars, in half tones over D, from low to high.
const CHORDS: [[i32; 5]; 4] = [
    [0, 3, 7, 10, 14],
    [-4, 0, 3, 7, 10],
    [-9, -5, -2, 5, 7],
    [-2, 2, 5, 12, 14],
];
const ROOTS: [i32; 4] = [0, -4, 3, -2];
/// The last chord is in major.
const HOME: [i32; 5] = [0, 4, 7, 14, 19];
/// D below the middle of the keyboard.
const KEY: i32 = 50;
const BEATS: usize = 4;

pub struct Mix {
    pub music: Stereo,
    pub effects: Stereo,
}

impl Mix {
    pub fn sum(&self) -> Stereo {
        let mut out = self.music.clone();
        out.add(&self.effects, 1.);
        out
    }
}

struct Score<'a> {
    film: &'a Film,
    beat: f32,
    /// When the last chord begins.
    home: f32,
    noise: Noise,
    out: Stereo,
    /// What the room answers to.
    send: Stereo,
    /// The music leaves the melody to the copper while it grows.
    few: bool,
}

/// The sound of the whole film.
pub fn mix(film: &Film) -> Result<Mix> {
    let audio = film.script.audio.clone().unwrap_or_default();
    let new = || Score {
        film,
        beat: audio.beat(),
        home: film.ending.map_or(f32::MAX, |e| e.start),
        noise: Noise::default(),
        out: Stereo::new(film.duration()),
        send: Stereo::new(film.duration()),
        few: audio.sounds == Sounds::Few,
    };
    let mut effects = new();
    match audio.sounds {
        Sounds::Few => effects.few(),
        Sounds::Many => effects.events(),
    }
    let effects = effects.finish(0.9, |t| {
        audio.effects * film.tracks.get("effects.volume", t).max(0.)
    });
    let mut music = new();
    if let Some(file) = &audio.file {
        music.out = track(file, audio.skip, film.duration())?;
    } else if audio.music > 0. {
        music.compose(audio.mood);
    }
    let mut music = music.finish(0.55, |t| {
        audio.music * film.tracks.get("music.volume", t).max(0.)
    });
    let below = |t: f32| smooth(-film.tracks.get("camera.pitch", t) / 14.);
    music.low_pass(|t| {
        let open = film.tracks.get("music.filter", t).clamp(0., 1.) * (1. - below(t));
        420. * 45_f32.powf(open)
    });
    // The music steps back under water and behind loud effects.
    let loud = effects.envelope(0.3);
    music.shape(|t| {
        let i = (t * loud.len() as f32 / film.duration()) as usize;
        let now = loud.get(i).copied().unwrap_or_default();
        (1. - 0.4 * below(t)) * (1. - 0.4 * (now / 0.16).min(1.))
    });
    Ok(Mix { music, effects })
}

/// A music file as samples from second `skip` on.
fn track(file: &Path, skip: f32, seconds: f32) -> Result<Stereo> {
    let mut decoder = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-ss", &skip.to_string(), "-i"])
        .arg(file)
        .args(["-t", &seconds.to_string(), "-f", "f32le", "-ac", "2"])
        .args(["-ar", &RATE.to_string(), "-"])
        .stdout(Stdio::piped())
        .spawn()
        .context("ffmpeg, which has to be on PATH")?;
    let mut bytes = Vec::new();
    let mut output = decoder.stdout.take().context("ffmpeg output")?;
    output.read_to_end(&mut bytes)?;
    ensure!(
        decoder.wait()?.success() && !bytes.is_empty(),
        "cannot read {}",
        file.display()
    );
    let mut out = Stereo::new(seconds);
    let sample = |b: &[u8; 4]| f32::from_le_bytes(*b);
    let sides = out.left.iter_mut().zip(&mut out.right);
    for ((left, right), pair) in sides.zip(bytes.as_chunks::<8>().0) {
        let [a, b] = pair.as_chunks::<4>().0 else {
            continue;
        };
        // Finished tracks are louder than the parts of this mix.
        (*left, *right) = (sample(a) * 0.5, sample(b) * 0.5);
    }
    Ok(out)
}

impl Score<'_> {
    /// Adds the room and fades out with the picture.
    fn finish(self, wet: f32, volume: impl Fn(f32) -> f32) -> Stereo {
        let mut out = self.out;
        out.add(&synth::room(&self.send, 0.84, 0.32), wet);
        let end = self.film.duration();
        out.shape(|t| volume(t) * (1. - part(t, end - 2., 1.95)));
        out
    }

    /// A sound with its share for the room.
    fn play(&mut self, sound: &[f32], at: f32, gain: f32, pan: f32, wet: f32) {
        self.out.mix(sound, at, gain, pan);
        self.send.mix(sound, at, gain * wet, pan * 0.6);
    }

    fn chord(&self, t: f32) -> [i32; 5] {
        if t >= self.home - 0.01 {
            HOME
        } else {
            // A hair later, so that a note on the bar line has the new chord.
            let bar = ((t + 0.02) / (self.beat * BEATS as f32)) as usize;
            CHORDS[bar % CHORDS.len()]
        }
    }

    /// Frequency of the `step`-th note upwards that fits at this time.
    fn note(&self, t: f32, step: usize) -> f32 {
        let chord = self.chord(t);
        let octave = 12 * (1 + step / chord.len()) as i32;
        pitch((KEY + octave + chord[step % chord.len()]) as f32)
    }

    /// The next `part`-th part of a beat, or the last one if it is just over.
    /// Eyes forgive a sound that is up to a tenth of a second late, but not
    /// one that is early.
    fn near(&self, t: f32, part: f32) -> f32 {
        let grid = self.beat / part;
        ((t - 0.04) / grid).ceil() * grid
    }

    /// Step for a place on the board: low on the left, high on the right.
    fn step(&self, at: Vec2) -> usize {
        let outline = &self.film.state(&self.film.base).outline;
        let (low, high) = bounds(outline.iter().copied()).unwrap_or_default();
        (part(at.x, low.x, high.x - low.x) * 9.).round() as usize
    }

    /// Where a place on the board is in the picture, -1 to 1.
    fn pan(&self, at: Vec2, t: f32) -> f32 {
        let get = |name: &str| self.film.tracks.get(name, t);
        let (_, width) = self.film.center();
        let yaw = get("camera.yaw").to_radians();
        let away = at - Vec2::new(get("camera.x"), get("camera.y"));
        let across = away.dot(Vec2::from_angle(yaw));
        (across / (width * get("camera.zoom").max(0.1) * 0.62)).clamp(-0.85, 0.85)
    }

    fn events(&mut self) {
        let film = self.film;
        self.log();
        if let Some((spec, span)) = &film.spec {
            for t in spec.lines() {
                let color = 2_200. + 2_600. * self.noise.unit();
                let click = synth::tick(&mut self.noise, color, 0.02);
                self.play(&click, span.start + t, 0.09, -0.25, 0.1);
            }
            for (i, t) in spec.marked().enumerate() {
                let at = span.start + t;
                let stroke = synth::whoosh(&mut self.noise, 0.32, 1_400., 4_200., 0.6);
                self.play(&stroke, at, 0.22, -0.2, 0.2);
                let note = synth::mallet(self.note(at, i + 2), 1.1, 0.8);
                self.play(&note, at, 0.34, 0.15, 0.5);
            }
            let page = synth::whoosh(&mut self.noise, 0.8, 300., 2_600., 0.55);
            self.play(&page, span.start + spec.leaves(), 0.3, -0.3, 0.3);
        }
        if let Some((pages, span)) = &film.sheet {
            let each = span.time / pages.len() as f32;
            let busy = each * if pages.len() == 1 { 0.66 } else { 0.42 };
            for page in 0..pages.len() {
                let start = span.start + each * page as f32;
                if page > 0 {
                    let turn = synth::whoosh(&mut self.noise, 0.24, 400., 3_200., 0.5);
                    self.play(&turn, start - 0.12, 0.3, 0.2, 0.25);
                    let note = synth::mallet(self.note(start, page + 1), 0.8, 0.8);
                    self.play(&note, start, 0.26, 0.1, 0.5);
                }
                // A pen that is never still.
                let mut t = 0.;
                while t < busy {
                    let length = 0.05 + 0.13 * self.noise.unit();
                    let color = 2_400. + 1_800. * self.noise.unit();
                    let line = synth::whoosh(&mut self.noise, length, color * 0.7, color, 0.4);
                    let pan = -0.2 + 0.9 * part(t, 0., busy);
                    self.play(&line, start + t, 0.11, pan, 0.15);
                    t += length + 0.04 * self.noise.unit();
                }
            }
        }
        if let Some(span) = film.outline {
            let (from, to) = (self.note(span.start, 0), self.note(span.start, 5));
            let line = synth::glide(from, to, span.time);
            self.play(&line, span.start, 0.12, 0.2, 0.6);
        }
        self.landings();
        for change in &film.changes {
            self.change(change);
        }
        self.dives();
        for light in &film.lights {
            if let Some(plan) = &light.pulse {
                for run in &plan.runs {
                    for (k, (t, at)) in [(run.start, run.from), (run.end, run.to)]
                        .into_iter()
                        .enumerate()
                    {
                        let at_time = self.near(light.start + t, 4.);
                        let step = self.step(at) + 2 + 3 * k;
                        let note = synth::mallet(self.note(at_time, step), 1.2, 1.2);
                        let pan = self.pan(at, at_time);
                        self.play(&note, at_time, 0.2, pan, 0.7);
                    }
                }
            }
        }
        for scene in film.script.scenes.clone() {
            self.scene(&scene.action, scene.start, scene.time);
        }
    }

    /// The camera goes below the board or comes up again.
    fn dives(&mut self) {
        const STEP: f32 = 0.04;
        let pitch = |t: f32| self.film.tracks.get("camera.pitch", t);
        let mut turns = Vec::new();
        let mut t = STEP;
        while t < self.film.duration() {
            let (old, new) = (pitch(t - STEP), pitch(t));
            if (old >= 0.) != (new >= 0.) {
                turns.push((t, new < 0.));
            }
            t += STEP;
        }
        for (t, down) in turns {
            let (from, to) = if down { (260., 62.) } else { (70., 240.) };
            let tone = synth::glide(from, to, 0.55);
            self.play(&tone, t - 0.25, 0.3, 0., 0.5);
            let water = synth::whoosh(&mut self.noise, 0.9, 140., 1_100., 0.4);
            self.play(&water, t - 0.35, 0.7, 0., 0.4);
        }
    }

    /// Ticks of the log, and what it says about good and bad.
    fn log(&mut self) {
        for (at, line) in &self.film.script.log {
            let click = synth::tick(&mut self.noise, 3_400., 0.014);
            self.play(&click, *at, 0.16, -0.5, 0.15);
            match line.kind.as_str() {
                "good" => {
                    for (k, step) in [4, 6].into_iter().enumerate() {
                        let t = at + 0.05 + k as f32 * self.beat / 4.;
                        let note = synth::mallet(self.note(t, step), 1.2, 1.);
                        self.play(&note, t, 0.24, -0.4, 0.6);
                    }
                }
                "bad" => {
                    let low = pitch((KEY - 12) as f32);
                    self.play(&synth::buzz(low), at + 0.03, 0.3, -0.35, 0.25);
                }
                _ => {}
            }
        }
    }

    /// Parts touch down: large ones low and heavy, small ones like rain.
    fn landings(&mut self) {
        let film = self.film;
        // Later changes can bring parts which the first state does not have.
        let state = film.state(film.state_at(f32::MAX));
        let area = |name: &str| {
            let bodies = state.device_parts().filter(|p| p.name == *name);
            let points = bodies.flat_map(|p| p.positions.iter().map(|q| Vec2::new(q[0], q[1])));
            bounds(points).map_or(1., |(low, high)| (high - low).element_product())
        };
        let again = film.cards.iter().flat_map(|c| &c.land);
        let drops: Vec<_> = film.drops.iter().chain(again).collect();
        let areas: Vec<f32> = drops.iter().map(|(name, _)| area(name)).collect();
        let largest = areas.iter().copied().fold(1., f32::max);
        for ((name, span), area) in drops.into_iter().zip(areas) {
            let at = span.start + span.time * LANDING;
            let weight = (area / largest).sqrt();
            let place = state.poses.get(name).map_or(Vec2::ZERO, |p| p.at);
            let pan = self.pan(place, at);
            let thud = synth::thud(&mut self.noise, weight);
            self.play(&thud, at, 0.2 + 0.42 * weight, pan, 0.18);
            if weight < 0.45 {
                let note = synth::mallet(self.note(at, self.step(place)), 0.5, 0.7);
                self.play(&note, at, 0.1, pan, 0.5);
            }
        }
    }

    fn change(&mut self, change: &Change) {
        if change.burn > 0. {
            let amount = (change.gone.len() as f32 / 40.).clamp(0.35, 1.);
            let fire = synth::fizz(&mut self.noise, change.burn);
            self.play(&fire, change.start, 0.62 * amount, 0.15, 0.25);
            let fall = synth::glide(320., 70., change.burn * 0.8);
            self.play(&fall, change.start, 0.16 * amount, 0.1, 0.3);
        }
        let moved = change.grow - change.start - change.burn;
        if moved > 0.2 {
            let slide = synth::whoosh(&mut self.noise, moved, 250., 900., 0.5);
            self.play(&slide, change.start + change.burn, 0.2, 0.2, 0.2);
        }
        // Many notes at once have to share the room.
        let plan = &change.plan;
        let seconds = (change.end - change.grow).max(0.5);
        let rate = (plan.runs.len() * 2) as f32 / seconds;
        let level = (3. / rate.max(1.3)).sqrt();
        // A few connections can play all the way.
        if plan.runs.len() <= 4 {
            let grid = self.beat / 4.;
            let mut last = None;
            for i in 1..(seconds / grid) as usize {
                let t = i as f32 * grid;
                let Some((at, top)) = head(&plan.way, t) else {
                    continue;
                };
                // Silent while the trace waits for its via.
                if last.is_some_and(|p: Vec2| p.distance(at) < 0.05) {
                    continue;
                }
                last = Some(at);
                let time = change.grow + t;
                let mut tone = self.note(time, self.step(at) + i % 3);
                if !top {
                    tone /= 2.;
                }
                let note = synth::mallet(tone, 0.4, 0.6);
                let pan = self.pan(at, time);
                self.play(&note, time, 0.2, pan, if top { 0.4 } else { 0.9 });
            }
        }
        for run in &plan.runs {
            for (k, (t, at)) in [(run.start, run.from), (run.end, run.to)]
                .into_iter()
                .enumerate()
            {
                let time = self.near(change.grow + t, 4.);
                let step = self.step(at) + 2 * k;
                let note = synth::mallet(self.note(time, step), 0.9, 1. - 0.3 * k as f32);
                let gain = level * if k == 0 { 0.36 } else { 0.24 };
                let pan = self.pan(at, time);
                self.play(&note, time, gain, pan, 0.5);
            }
        }
        let rate = plan.vias.len() as f32 / seconds;
        let level = (2.5 / rate.max(1.)).sqrt();
        for (i, pierce) in plan.vias.iter().enumerate() {
            let start = change.grow + pierce.start;
            let out = self.near(start + pierce.time * 0.9, 8.);
            let pan = self.pan(pierce.via.at, out);
            // A row of vias without traces climbs up the chord.
            let lone = plan.runs.is_empty();
            let step = if lone {
                i % 10
            } else {
                self.step(pierce.via.at)
            };
            let tone = self.note(out, step);
            if pierce.time > 0.05 {
                let (from, to) = if pierce.from_top {
                    (tone, tone / 2.)
                } else {
                    (tone / 2., tone)
                };
                let drill = synth::glide(from, to, (out - start).max(0.08));
                self.play(&drill, start, 0.2 * level, pan, 0.2);
            }
            let ring = synth::bell(tone * 2., 1.1);
            self.play(&ring, out, 0.26 * level, pan, 0.75);
            let knock = synth::thud(&mut self.noise, 0.15);
            self.play(&knock, out, 0.22 * level, pan, 0.2);
        }
    }

    fn scene(&mut self, action: &Action, start: f32, time: f32) {
        let end = start + time;
        match action {
            Action::Explode { by } if *by > 0. => {
                let air = synth::whoosh(&mut self.noise, time * 1.1, 180., 3_000., 0.3);
                self.play(&air, start, 1., 0.1, 0.45);
                for k in 0..5 {
                    let t = start + time * 0.09 * k as f32;
                    let note = synth::bell(self.note(t, k + 2), 1.6);
                    self.play(&note, t, 0.16, -0.4 + 0.2 * k as f32, 0.8);
                }
            }
            Action::Explode { .. } => {
                let air = synth::whoosh(&mut self.noise, time, 200., 2_600., 0.85);
                self.play(&air, start, 0.9, 0., 0.3);
                let close = synth::impact(&mut self.noise, 1.3);
                self.play(&close, end, 0.7, 0., 0.45);
            }
            Action::Spread { .. } => {
                // The parts go up, then the layers slide one by one.
                let lift = synth::whoosh(&mut self.noise, time * 0.5, 200., 4_200., 0.7);
                self.play(&lift, start, 0.9, 0., 0.4);
                let slide = synth::whoosh(&mut self.noise, time * 0.5, 140., 1_700., 0.4);
                self.out.sweep(&slide, start + time * 0.45, 1., -0.6, 0.6);
                for k in 0..4 {
                    let t = self.near(end - 0.2 + 0.2 * k as f32, 4.);
                    let note = synth::bell(self.note(t, k + 2), 1.4);
                    self.play(&note, t, 0.17, -0.45 + 0.3 * k as f32, 0.7);
                }
            }
            Action::Gather => {
                let slide = synth::whoosh(&mut self.noise, time * 0.4, 200., 2_600., 0.85);
                self.play(&slide, start, 0.9, 0., 0.3);
                let close = synth::impact(&mut self.noise, 1.2);
                self.play(&close, start + time * 0.4, 0.6, 0., 0.4);
            }
            Action::Flip { .. } => {
                let air = synth::whoosh(&mut self.noise, time, 160., 1_900., 0.5);
                self.out.sweep(&air, start, 1.3, -0.7, 0.7);
                self.send.mix(&air, start, 0.4, 0.);
            }
            Action::Pour { .. } => {
                let flow = synth::whoosh(&mut self.noise, time * 1.15, 120., 1_500., 0.8);
                self.play(&flow, start, 0.6, 0., 0.5);
                let rise = synth::glide(self.note(start, 0) / 4., self.note(end, 0) / 2., time);
                self.play(&rise, start, 0.26, 0., 0.3);
            }
            Action::Mask => {
                let air = synth::whoosh(&mut self.noise, time * 0.8, 500., 3_800., 0.55);
                self.out.sweep(&air, start, 1.1, -0.8, 0.8);
                self.send.mix(&air, start, 0.4, 0.);
                // The print follows the mask like sand.
                let print = synth::whoosh(&mut self.noise, time * 0.72, 5_000., 9_000., 0.7);
                self.out.sweep(&print, start + time * 0.28, 0.4, -0.8, 0.8);
            }
            Action::Caption(_) => {
                for (k, step) in [3, 5].into_iter().enumerate() {
                    let t = start + k as f32 * self.beat / 4.;
                    let note = synth::mallet(self.note(t, step), 1.3, 0.8);
                    self.play(&note, t, 0.26, 0.2, 0.6);
                }
            }
            Action::End { .. } => {
                let hit = synth::impact(&mut self.noise, 2.2);
                self.play(&hit, start, 0.6, 0., 0.6);
            }
            Action::Tease { .. } => {
                let hit = synth::impact(&mut self.noise, 2.6);
                self.play(&hit, start, 0.7, 0., 0.7);
                // Everything is drawn into the cut.
                let length = (time * 0.5).min(2.);
                let rise = synth::riser(&mut self.noise, length);
                self.play(&rise, end - length, 0.4, 0., 0.4);
            }
            Action::Title(title) => {
                let count = title.text.len().max(1);
                for k in 0..count {
                    let t = start + 0.12 * k as f32;
                    let air = synth::whoosh(&mut self.noise, 0.34, 700., 3_400., 0.35);
                    self.play(&air, t, 0.2, -0.2, 0.3);
                }
                let at = self.near(start, 4.);
                let step = if title.tone == Tone::Bad { 1 } else { 5 };
                let note = synth::mallet(self.note(at, step), 1.4, 0.7);
                self.play(&note, at, 0.24, 0., 0.7);
            }
            Action::Stats(stats) => {
                for (i, item) in stats.items.iter().enumerate() {
                    let begin = start + 0.3 * i as f32;
                    // The number runs fast at first and settles.
                    for k in 0..9 {
                        let t = begin + 0.9 * (k as f32 / 9.).powf(1.6);
                        let click = synth::tick(&mut self.noise, 2_600. + 160. * k as f32, 0.016);
                        self.play(&click, t, 0.11, -0.45, 0.15);
                    }
                    let at = self.near(begin + 0.85, 8.);
                    if item.tone == Tone::Bad {
                        let low = pitch((KEY - 12) as f32);
                        self.play(&synth::buzz(low), at, 0.26, -0.3, 0.3);
                    } else {
                        let note = synth::bell(self.note(at, 4 + 2 * i), 1.3);
                        self.play(&note, at, 0.24, -0.3, 0.7);
                    }
                }
            }
            Action::Measure => {
                let (low, high) = (self.note(start, 2), self.note(start, 7));
                self.play(&synth::glide(low, high, 0.7), start, 0.12, 0.2, 0.5);
                let stop = synth::tick(&mut self.noise, 3_000., 0.02);
                self.play(&stop, start + 0.68, 0.2, 0.2, 0.3);
            }
            Action::Xray(xray) => {
                let down = synth::glide(420., 90., 0.6);
                self.play(&down, start, 0.24, 0., 0.5);
                let scan = synth::whoosh(&mut self.noise, 1.5, 900., 2_400., 0.5);
                self.out.sweep(&scan, start + 0.2, 0.4, -0.8, 0.8);
                if xray.to.is_some() {
                    let turn = start + time * xray::TURN;
                    let air = synth::whoosh(&mut self.noise, xray::WIPE, 300., 3_600., 0.5);
                    self.out.sweep(&air, turn, 0.9, -0.8, 0.8);
                    self.send.mix(&air, turn, 0.3, 0.);
                    for (k, step) in [2, 4, 7].into_iter().enumerate() {
                        let t = self.near(turn + xray::WIPE, 4.) + k as f32 * self.beat / 4.;
                        let note = synth::mallet(self.note(t, step), 1.4, 0.9);
                        self.play(&note, t, 0.26, 0.3 * k as f32 - 0.3, 0.7);
                    }
                }
            }
            Action::Layers(l) => {
                let count = l.pages.len().max(1);
                for page in 0..count {
                    let t = start + time * page as f32 / count as f32;
                    let air = synth::whoosh(&mut self.noise, 0.5, 300., 2_800., 0.5);
                    self.play(&air, t, 0.4, 0., 0.3);
                }
            }
            Action::Spec(_)
            | Action::Sheet
            | Action::Outline
            | Action::Parts { .. }
            | Action::Route(_)
            | Action::Fly(_)
            | Action::Camera(_)
            | Action::Animate(_)
            | Action::Light(_)
            | Action::Pause => {}
        }
    }

    /// Fullness of the music, 0 to 1.
    fn energy(&self, t: f32) -> f32 {
        let last = self.film.duration();
        let t = (t + 0.06).min(last);
        self.film.tracks.get("music.energy", t).clamp(0., 1.)
    }

    /// Whether traces play at this time. The music leaves them room.
    fn growing(&self, t: f32) -> bool {
        let changes = &self.film.changes;
        changes.iter().any(|c| t >= c.grow - 0.05 && t < c.end)
    }

    fn compose(&mut self, mood: Mood) {
        let film = self.film;
        let beat = self.beat;
        let bar = beat * BEATS as f32;
        let last = film.duration();
        let home = self.home.min(last);
        let kicks = if mood == Mood::Drive {
            self.drums(home)
        } else {
            Vec::new()
        };

        // Chords.
        let mut pads = Stereo::new(last);
        let mut start = 0.;
        while start < last - 0.1 {
            let end = if start >= home - 0.01 {
                last
            } else {
                (start + bar).min(home)
            };
            for (k, tone) in self.chord(start).into_iter().enumerate() {
                let frequency = pitch((KEY + tone) as f32);
                let length = end - start + 0.7;
                let [left, right] = synth::string(frequency, length, 0.4, 0.9);
                let level = if k == 0 { 0.5 } else { 0.36 };
                pads.mix(&left, start, level, -0.8);
                pads.mix(&right, start, level, 0.8);
            }
            start = end;
        }
        let energy = |t: f32| self.energy(t);
        // The energy jumps with the scenes; the chords follow it softly.
        let soft = |t: f32| (energy(t - 0.3) + energy(t) + energy(t + 0.3)) / 3.;
        pads.low_pass(|t| 320. + 2_300. * soft(t).powf(1.4));
        pads.shape(|t| {
            let i = kicks.partition_point(|k| *k <= t);
            let since = i.checked_sub(1).map_or(9., |i| t - kicks[i]);
            (0.3 + 0.4 * soft(t)) * (1. - 0.5 * (-since * 8.).exp()) * part(t, 0., 1.2)
        });
        self.out.add(&pads, 0.62);
        self.send.add(&pads, 0.35);

        self.low_notes(mood, home);
        let notes = self.arpeggio(mood, home);
        self.out.add(&notes, 1.);
        let repeats = if self.few { 0.16 } else { 0.45 };
        self.out.add(&notes.echo(beat * 0.75, 0.42), repeats);
        self.send.add(&notes, 0.5);

        // Slow notes over the last chord.
        if home < last {
            for (k, step) in [0, 2, 4, 5, 7, 9].into_iter().enumerate() {
                let t = home + beat * 0.5 * (k + 1) as f32;
                let note = synth::mallet(self.note(t, step), 2.4, 0.9);
                self.play(&note, t, 0.2, -0.5 + 0.2 * k as f32, 0.8);
            }
        }
        if !self.few {
            self.rises();
        }
    }

    /// Kick, clap and hats. Returns the times of the kicks.
    fn drums(&mut self, home: f32) -> Vec<f32> {
        let (kick, clap) = (synth::kick(), synth::clap(&mut self.noise));
        let step = self.beat / 4.;
        let mut kicks = Vec::new();
        for i in 0.. {
            let t = i as f32 * step;
            if t >= home - 0.02 {
                return kicks;
            }
            let energy = self.energy(t);
            if i % 4 == 0 && energy >= 0.6 {
                kicks.push(t);
                let gain = 0.36 + 0.24 * energy;
                let gain = if self.few { gain * 0.6 } else { gain };
                self.play(&kick, t, gain, 0., 0.04);
            }
            if self.few {
                continue;
            }
            if i % 8 == 4 && energy >= 0.72 {
                self.play(&clap, t, 0.3 * energy, 0.05, 0.35);
            }
            let hat = match i % 4 {
                2 if energy >= 0.48 => 0.12,
                1 | 3 if energy >= 0.74 => 0.05,
                _ => 0.,
            };
            if hat > 0. {
                let sound = synth::hat(&mut self.noise, if i % 4 == 2 { 0.09 } else { 0.035 });
                self.play(&sound, t, hat, 0.3, 0.12);
            }
        }
        kicks
    }

    fn low_notes(&mut self, mood: Mood, home: f32) {
        let bar = self.beat * BEATS as f32;
        for b in 0.. {
            let start = b as f32 * bar;
            if start >= home - 0.02 {
                break;
            }
            let root = pitch((KEY - 12 + ROOTS[b % ROOTS.len()]) as f32);
            for (at, length) in [(0., 0.9), (1.5, 0.4), (2.5, 0.9), (3.5, 0.4)] {
                let t = start + at * self.beat;
                let energy = self.energy(t);
                if mood == Mood::Drive && energy >= 0.6 && t < home - 0.1 {
                    let note = synth::bass(root, length * self.beat);
                    self.play(&note, t, 0.3, 0., 0.02);
                }
            }
            let energy = self.energy(start);
            if (0.3..0.6).contains(&energy) || (mood == Mood::Calm && energy >= 0.3) {
                let length = (bar * 0.92).min(home - start);
                self.play(&synth::bass(root, length), start, 0.2, 0., 0.02);
            }
        }
        if home < self.film.duration() {
            let length = self.film.duration() - home;
            let note = synth::bass(pitch((KEY - 12) as f32), length);
            self.play(&note, home, 0.26, 0., 0.05);
        }
    }

    fn arpeggio(&mut self, mood: Mood, home: f32) -> Stereo {
        const PATTERN: [usize; 16] = [0, 2, 4, 5, 3, 7, 4, 2, 6, 4, 8, 5, 3, 7, 5, 4];
        let mut out = Stereo::new(self.film.duration());
        let step = self.beat / 4.;
        for i in 0.. {
            let t = i as f32 * step;
            if t >= home - 0.02 {
                break;
            }
            let energy = self.energy(t);
            let growing = self.growing(t);
            if self.few && growing {
                continue;
            }
            let every = match energy {
                e if self.few => {
                    if e < 0.25 {
                        8
                    } else {
                        4
                    }
                }
                e if e < 0.25 => 8,
                e if e < 0.6 || growing || mood == Mood::Calm => 2,
                _ => 1,
            };
            if i % every != 0 {
                continue;
            }
            let note = synth::mallet(self.note(t, PATTERN[i % 16]), 0.55, 0.45 + 0.6 * energy);
            let accent = if i % 4 == 0 { 1. } else { 0.72 };
            let gain = (0.13 + 0.09 * energy) * accent * if growing { 0.55 } else { 1. };
            out.mix(&note, t, gain, if i / every % 2 == 0 { -0.4 } else { 0.4 });
        }
        out
    }

    /// Noise that rises before the music gets fuller.
    fn rises(&mut self) {
        let scenes: Vec<f32> = self.film.script.scenes.iter().map(|s| s.start).collect();
        let length = self.beat * 2.;
        let mut last = 0.;
        for start in scenes {
            if start < length || start < last + length || start >= self.home {
                continue;
            }
            let jump = self.energy(start) - self.energy(start - 0.3);
            if jump >= 0.2 {
                let air = synth::riser(&mut self.noise, length);
                self.play(&air, start - length, 0.35 * (0.6 + jump), 0., 0.3);
                last = start;
            }
        }
    }
}
