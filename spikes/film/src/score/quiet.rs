//! Few sounds. With a sound for every trace, via, number and line of text a
//! board of a thousand traces turns into noise. Here one voice plays at a
//! time: the melody belongs to the copper while it grows and to the music
//! otherwise. Only what moves the whole picture has a sound of its own, a
//! soft one.

use bevy::math::Vec2;

use super::{KEY, Score};
use crate::board::bounds;
use crate::film::LANDING;
use crate::plates::Book;
use crate::script::Action;
use crate::synth::{self, pitch};
use crate::xray;

/// Half beats of two bars on which the melody of the copper may play.
const RHYTHM: [bool; 16] = [
    true, false, true, true, false, true, true, false, true, false, false, true, true, false, true,
    false,
];

impl Score<'_> {
    pub(super) fn few(&mut self) {
        let film = self.film;
        if let Some((pages, span)) = &film.sheet {
            let each = span.time / pages.len() as f32;
            for page in 0..pages.len() {
                self.turn(span.start + each * page as f32);
            }
        }
        for book in &film.books {
            self.pages(book);
        }
        self.steps();
        self.melody();
        for (at, line) in &film.script.log {
            let steps: &[usize] = match line.kind.as_str() {
                "good" => &[4, 6],
                "bad" => &[0],
                _ => &[],
            };
            for (k, step) in steps.iter().enumerate() {
                let t = self.near(*at, 2.) + k as f32 * self.beat / 2.;
                let tone = if steps.len() > 1 {
                    self.note(t, *step)
                } else {
                    pitch((KEY - 12) as f32)
                };
                self.play(&synth::mallet(tone, 1.6, 0.4), t, 0.24, -0.2, 0.7);
            }
        }
        for scene in &film.script.scenes {
            self.motion(&scene.action, scene.start, scene.time);
        }
    }

    /// A page comes.
    fn turn(&mut self, at: f32) {
        let air = synth::whoosh(&mut self.noise, 0.3, 300., 1_500., 0.5);
        self.play(&air, (at - 0.1).max(0.), 0.12, 0.1, 0.3);
    }

    /// Each layer has its note, from high to low.
    fn pages(&mut self, book: &Book) {
        let count = book.pages.len();
        for page in 0..count {
            let at = book.span.start + book.each() * page as f32;
            self.turn(at);
            let t = self.near(at, 2.);
            let note = synth::mallet(self.note(t, (count - page) * 2), 2., 0.5);
            self.play(&note, t, 0.26, 0., 0.8);
        }
    }

    /// Only the parts one can see fall, and never two at once.
    fn steps(&mut self) {
        let film = self.film;
        let state = film.state(film.state_at(f32::MAX));
        let area = |name: &str| {
            let bodies = state.device_parts().filter(|p| p.name == *name);
            let points = bodies.flat_map(|p| p.positions.iter().map(|q| Vec2::new(q[0], q[1])));
            bounds(points).map_or(0., |(low, high)| (high - low).element_product())
        };
        let again = film.cards.iter().flat_map(|c| &c.land);
        let drops = film.drops.iter().chain(again);
        let mut drops: Vec<_> = drops
            .map(|(name, span)| (area(name), span.start + span.time * LANDING, name))
            .collect();
        drops.sort_by(|a, b| b.0.total_cmp(&a.0));
        let largest = drops.first().map_or(1., |d| d.0.max(1.));
        let mut taken: Vec<f32> = Vec::new();
        for (area, at, name) in drops {
            let weight = (area / largest).sqrt();
            let free = |t: &f32| (t - at).abs() >= self.beat / 4.;
            if weight < 0.3 || !taken.iter().all(free) {
                continue;
            }
            taken.push(at);
            let place = state.poses.get(name).map_or(Vec2::ZERO, |p| p.at);
            let pan = self.pan(place, at) * 0.6;
            let thud = synth::thud(&mut self.noise, weight.max(0.6));
            self.play(&thud, at, 0.1 + 0.16 * weight, pan, 0.25);
        }
    }

    /// One note at a time, from the place where copper begins to grow.
    fn melody(&mut self) {
        let film = self.film;
        let mut starts = Vec::new();
        for change in &film.changes {
            let plan = &change.plan;
            starts.extend(plan.runs.iter().map(|r| (change.grow + r.start, r.from)));
            if plan.runs.is_empty() {
                let vias = plan.vias.iter();
                starts.extend(vias.map(|v| (change.grow + v.start, v.via.at)));
            }
        }
        starts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let grid = self.beat / 2.;
        let mut last = None;
        for (i, plays) in RHYTHM.iter().cycle().enumerate() {
            let t = i as f32 * grid;
            if t > film.duration() {
                break;
            }
            let from = starts.partition_point(|s| s.0 < t - grid + 0.04);
            let to = starts.partition_point(|s| s.0 < t + 0.04);
            if !plays || from == to {
                continue;
            }
            let at = starts[from + (to - from) / 2].1;
            let mut step = self.step(at) + 1;
            // The same note twice in a row sounds like a mistake.
            if last == Some(step) {
                step += 2;
            }
            last = Some(step);
            let note = synth::mallet(self.note(t, step), 1.5, 0.5);
            self.play(&note, t, 0.2, self.pan(at, t) * 0.7, 0.7);
        }
        for change in film.changes.iter().filter(|c| c.burn > 0.) {
            let fire = synth::fizz(&mut self.noise, change.burn);
            self.play(&fire, change.start, 0.14, 0., 0.3);
        }
    }

    /// The whole picture moves.
    fn motion(&mut self, action: &Action, start: f32, time: f32) {
        let end = start + time;
        let mut air = |from: f32, seconds: f32, high: f32, peak: f32, gain: f32| {
            let sound = synth::whoosh(&mut self.noise, seconds, 140., high, peak);
            self.out.mix(&sound, from, gain, 0.);
            self.send.mix(&sound, from, gain * 0.5, 0.);
        };
        let closing = match action {
            Action::Explode { by } if *by > 0. => {
                air(start, time, 1_600., 0.3, 0.32);
                None
            }
            Action::Explode { .. } => {
                air(start, time, 1_400., 0.8, 0.28);
                Some((end, 0.22))
            }
            Action::Spread { .. } => {
                air(start, time * 0.9, 1_800., 0.45, 0.34);
                None
            }
            Action::Gather => {
                air(start, time * 0.4, 1_500., 0.85, 0.3);
                Some((start + time * 0.4, 0.2))
            }
            Action::Flip { .. } => {
                air(start, time, 1_200., 0.5, 0.36);
                None
            }
            Action::Pour { .. } => {
                air(start, time * 1.1, 1_000., 0.75, 0.3);
                None
            }
            Action::Mask => {
                air(start, time * 0.9, 2_200., 0.55, 0.26);
                None
            }
            Action::Xray(x) => {
                if x.to.is_some() {
                    let turn = start + time * xray::TURN;
                    air(turn, xray::WIPE, 1_800., 0.5, 0.3);
                }
                None
            }
            Action::Tease { .. } => Some((start, 0.28)),
            Action::End { .. } => Some((start, 0.3)),
            _ => None,
        };
        if let Some((at, gain)) = closing {
            let hit = synth::impact(&mut self.noise, 2.);
            self.play(&hit, at, gain, 0., 0.6);
        }
    }
}
