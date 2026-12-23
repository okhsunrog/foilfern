//! Sounds made from nothing: oscillators, noise, a filter, a room. Everything
//! is computed once for the whole film, so there is no need for real time.

use std::f32::consts::{PI, TAU};

pub const RATE: usize = 48_000;
const R: f32 = RATE as f32;

/// Sample number of a time in seconds.
fn index(seconds: f32) -> usize {
    (seconds.max(0.) * R) as usize
}

/// Frequency of a note, 69 is A at 440 Hz.
pub fn pitch(note: f32) -> f32 {
    440. * ((note - 69.) / 12.).exp2()
}

#[derive(Debug, Clone, Default)]
pub struct Stereo {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

impl Stereo {
    pub fn new(seconds: f32) -> Self {
        let silence = vec![0.; index(seconds)];
        Self {
            left: silence.clone(),
            right: silence,
        }
    }

    /// Adds a sound at a time. `pan` is -1 for left and 1 for right.
    pub fn mix(&mut self, sound: &[f32], at: f32, gain: f32, pan: f32) {
        self.sweep(sound, at, gain, pan, pan);
    }

    /// Adds a sound which moves from one side to the other.
    pub fn sweep(&mut self, sound: &[f32], at: f32, gain: f32, from: f32, to: f32) {
        let start = index(at);
        let steps = sound.len().max(1) as f32;
        let ends = self.left.len().saturating_sub(start);
        for (i, s) in sound.iter().take(ends).enumerate() {
            let pan = (from + (to - from) * i as f32 / steps).clamp(-1., 1.);
            let angle = (pan + 1.) * PI / 4.;
            self.left[start + i] += s * gain * angle.cos();
            self.right[start + i] += s * gain * angle.sin();
        }
    }

    pub fn add(&mut self, other: &Self, gain: f32) {
        for (a, b) in [
            (&mut self.left, &other.left),
            (&mut self.right, &other.right),
        ] {
            for (a, b) in a.iter_mut().zip(b) {
                *a += b * gain;
            }
        }
    }

    /// Multiplies by a value which changes slowly over the time.
    pub fn shape(&mut self, gain: impl Fn(f32) -> f32) {
        const STEP: usize = 64;
        let count = self.left.len();
        let mut now = gain(0.);
        for start in (0..count).step_by(STEP) {
            let next = gain((start + STEP) as f32 / R);
            for i in start..(start + STEP).min(count) {
                let g = now + (next - now) * (i - start) as f32 / STEP as f32;
                self.left[i] *= g;
                self.right[i] *= g;
            }
            now = next;
        }
    }

    /// Low pass with a cutoff which changes over the time.
    pub fn low_pass(&mut self, cutoff: impl Fn(f32) -> f32) {
        for side in [&mut self.left, &mut self.right] {
            let mut filter = Filter::default();
            for (block, samples) in side.chunks_mut(64).enumerate() {
                filter.set(cutoff((block * 64) as f32 / R), 0.7);
                for s in samples {
                    *s = filter.run(*s).0;
                }
            }
        }
    }

    /// Loudness over the time, in steps of 256 samples. It rises at once and
    /// falls within `fall` seconds.
    pub fn envelope(&self, fall: f32) -> Vec<f32> {
        let keep = (-256. / (fall * R)).exp();
        let mut now = 0_f32;
        self.left
            .chunks(256)
            .zip(self.right.chunks(256))
            .map(|(a, b)| {
                let power: f32 = a.iter().chain(b).map(|s| s * s).sum();
                now = (now * keep).max((power / (2 * a.len()) as f32).sqrt());
                now
            })
            .collect()
    }

    /// Repeats which jump between the sides.
    pub fn echo(&self, delay: f32, feedback: f32) -> Self {
        let step = index(delay).max(1);
        let count = self.left.len();
        let mut out = Self {
            left: vec![0.; count],
            right: vec![0.; count],
        };
        for i in step..count {
            let dry = (self.left[i - step] + self.right[i - step]) * 0.5;
            out.left[i] = dry + out.right[i - step] * feedback;
            out.right[i] = out.left[i - step] * feedback;
        }
        out
    }

    pub fn peak(&self) -> f32 {
        let all = self.left.iter().chain(&self.right);
        all.fold(0., |m, s| m.max(s.abs()))
    }
}

/// State variable filter.
#[derive(Debug, Default)]
pub struct Filter {
    a: [f32; 3],
    k: f32,
    s: [f32; 2],
}

impl Filter {
    pub fn set(&mut self, cutoff: f32, q: f32) {
        let g = (PI * cutoff.clamp(20., R * 0.45) / R).tan();
        self.k = 1. / q;
        let a = 1. / (1. + g * (g + self.k));
        self.a = [a, g * a, g * g * a];
    }

    /// The low, middle and high part.
    pub fn run(&mut self, x: f32) -> (f32, f32, f32) {
        let [a1, a2, a3] = self.a;
        let [s1, s2] = self.s;
        let v3 = x - s2;
        let band = a1 * s1 + a2 * v3;
        let low = s2 + a2 * s1 + a3 * v3;
        self.s = [2. * band - s1, 2. * low - s2];
        (low, band, x - self.k * band - low)
    }
}

/// The same noise on every run.
#[derive(Debug)]
pub struct Noise(u32);

impl Default for Noise {
    fn default() -> Self {
        Self(0x9e37_79b9)
    }
}

impl Noise {
    /// -1 to 1.
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2. - 1.
    }

    /// 0 to 1.
    pub fn unit(&mut self) -> f32 {
        (self.next() + 1.) / 2.
    }
}

/// Samples of a sound, from its time in seconds.
fn make(seconds: f32, mut f: impl FnMut(f32) -> f32) -> Vec<f32> {
    let count = index(seconds);
    // The last few milliseconds fade, so that no sound ends with a click.
    let tail = index(0.006).min(count).max(1);
    (0..count)
        .map(|i| f(i as f32 / R) * ((count - i) as f32 / tail as f32).min(1.))
        .collect()
}

fn attack(t: f32, time: f32) -> f32 {
    (t / time).min(1.)
}

/// A wooden bar with a soft hammer, like a kalimba.
pub fn mallet(frequency: f32, seconds: f32, bright: f32) -> Vec<f32> {
    let fall = 5. / seconds;
    let partials = [
        (1., 1., 1.),
        (2., 0.18 * bright, 1.6),
        (4.01, 0.3 * bright, 3.6),
        (9.9, 0.1 * bright, 9.),
    ];
    make(seconds, |t| {
        let tone: f32 = partials
            .iter()
            .filter(|(ratio, ..)| ratio * frequency < R * 0.4)
            .map(|(ratio, level, speed)| {
                level * (-t * fall * speed).exp() * (TAU * frequency * ratio * t).sin()
            })
            .sum();
        tone * attack(t, 0.003) * 0.7
    })
}

/// Metal, for vias.
pub fn bell(frequency: f32, seconds: f32) -> Vec<f32> {
    let fall = 5.5 / seconds;
    let partials = [
        (1., 1., 1.),
        (2., 0.4, 1.3),
        (2.76, 0.32, 2.),
        (5.4, 0.2, 3.4),
        (8.93, 0.08, 6.),
    ];
    make(seconds, |t| {
        let tone: f32 = partials
            .iter()
            .filter(|(ratio, ..)| ratio * frequency < R * 0.4)
            .map(|(ratio, level, speed)| {
                level * (-t * fall * speed).exp() * (TAU * frequency * ratio * t).sin()
            })
            .sum();
        tone * attack(t, 0.0015) * 0.55
    })
}

/// A short click of noise around a frequency.
pub fn tick(noise: &mut Noise, frequency: f32, seconds: f32) -> Vec<f32> {
    let mut filter = Filter::default();
    filter.set(frequency, 2.5);
    make(seconds, |t| {
        filter.run(noise.next()).1 * (-t * 6. / seconds).exp() * 1.6
    })
}

/// A part that touches down. `weight` from 0 to 1.
pub fn thud(noise: &mut Noise, weight: f32) -> Vec<f32> {
    let seconds = 0.07 + 0.2 * weight;
    let (high, low) = (420. - 230. * weight, 180. - 125. * weight);
    let mut filter = Filter::default();
    filter.set(2_600. - 1_300. * weight, 1.2);
    let mut phase = 0.;
    make(seconds, |t| {
        let f = low + (high - low) * (-t * 38.).exp();
        phase += f / R;
        let body = (TAU * phase).sin() * (-t * 5. / seconds).exp();
        let knock = filter.run(noise.next()).1 * (-t * 150.).exp();
        (body + knock * 0.8) * attack(t, 0.001)
    })
}

/// A tone that glides from one frequency to another.
pub fn glide(from: f32, to: f32, seconds: f32) -> Vec<f32> {
    let mut phase = 0.;
    make(seconds, |t| {
        let f = t / seconds;
        phase += from * (to / from).powf(f) / R;
        let tone = (TAU * phase).sin() + 0.25 * (2. * TAU * phase).sin();
        tone * (PI * f).sin().powf(0.6) * 0.6
    })
}

/// Noise whose color moves from `low` to `high` hertz and back by the end.
/// `peak` is the loudest moment as a share of the length.
pub fn whoosh(noise: &mut Noise, seconds: f32, low: f32, high: f32, peak: f32) -> Vec<f32> {
    let mut filter = Filter::default();
    let mut i = 0;
    make(seconds, |t| {
        let f = t / seconds;
        let swell = if f < peak {
            f / peak
        } else {
            (1. - f) / (1. - peak)
        };
        if i % 32 == 0 {
            filter.set(low * (high / low).powf(swell), 1.1);
        }
        i += 1;
        filter.run(noise.next()).1 * swell * swell
    })
}

/// Noise that rises and stops, before something new begins.
pub fn riser(noise: &mut Noise, seconds: f32) -> Vec<f32> {
    let mut filter = Filter::default();
    let mut i = 0;
    make(seconds, |t| {
        let f = t / seconds;
        if i % 32 == 0 {
            filter.set(500. * 14_f32.powf(f), 1.4);
        }
        i += 1;
        filter.run(noise.next()).1 * f * f
    })
}

/// Copper that burns: crackling noise that sinks.
pub fn fizz(noise: &mut Noise, seconds: f32) -> Vec<f32> {
    let mut filter = Filter::default();
    let (mut spark, mut i) = (0_f32, 0);
    make(seconds, |t| {
        let f = t / seconds;
        if i % 32 == 0 {
            filter.set(5_200. * 0.12_f32.powf(f), 0.9);
        }
        i += 1;
        if noise.unit() > 0.9985 {
            spark = 1.;
        }
        spark *= 0.992;
        let x = noise.next() * (0.35 + 1.6 * spark);
        filter.run(x).1 * attack(t, 0.02) * (1. - f).powf(1.3)
    })
}

/// Something heavy closes.
pub fn impact(noise: &mut Noise, seconds: f32) -> Vec<f32> {
    let mut filter = Filter::default();
    let (mut phase, mut i) = (0., 0);
    make(seconds, |t| {
        phase += (38. + 75. * (-t * 14.).exp()) / R;
        let deep = (TAU * phase).sin() * (-t * 4.5 / seconds).exp();
        if i % 32 == 0 {
            filter.set(250. + 3_800. * (-t * 9.).exp(), 0.8);
        }
        i += 1;
        let air = filter.run(noise.next()).0 * (-t * 7. / seconds).exp();
        (deep + air * 0.55) * attack(t, 0.002)
    })
}

/// Two low notes that do not fit together, twice.
pub fn buzz(frequency: f32) -> Vec<f32> {
    let mut filter = Filter::default();
    filter.set(700., 1.);
    let saw = |f: f32, t: f32| 2. * (f * t).fract() - 1.;
    make(0.42, |t| {
        let on = if t < 0.13 {
            attack(t, 0.006) * (1. - t / 0.13).powf(0.3)
        } else if t > 0.19 {
            attack(t - 0.19, 0.006) * (1. - (t - 0.19) / 0.23).max(0.)
        } else {
            0.
        };
        filter.run(saw(frequency, t) + saw(frequency * 1.0595, t)).0 * on * 0.5
    })
}

pub fn kick() -> Vec<f32> {
    let mut phase = 0.;
    make(0.32, |t| {
        phase += (46. + 120. * (-t * 32.).exp()) / R;
        ((TAU * phase).sin() * (-t * 11.).exp() * 1.3).tanh() * attack(t, 0.001)
    })
}

pub fn hat(noise: &mut Noise, seconds: f32) -> Vec<f32> {
    let mut filter = Filter::default();
    filter.set(7_800., 0.8);
    make(seconds, |t| {
        filter.run(noise.next()).2 * (-t * 7. / seconds).exp()
    })
}

pub fn clap(noise: &mut Noise) -> Vec<f32> {
    let mut filter = Filter::default();
    filter.set(1_700., 1.1);
    make(0.22, |t| {
        // Three hands, then the room.
        let hands: f32 = [0., 0.011, 0.023]
            .iter()
            .filter(|s| t >= **s)
            .map(|s| (-(t - s) * 170.).exp())
            .sum();
        filter.run(noise.next()).1 * (hands * 0.7 + (-t * 22.).exp() * 0.5)
    })
}

pub fn bass(frequency: f32, seconds: f32) -> Vec<f32> {
    make(seconds, |t| {
        let x = (TAU * frequency * t).sin() + 0.22 * (2. * TAU * frequency * t).sin();
        let end = ((seconds - t) / 0.05).min(1.);
        (x * 1.4).tanh() * attack(t, 0.006) * end * (0.6 + 0.4 * (-t * 5.).exp())
    })
}

/// One held note of a wide chord, for both sides.
pub fn string(frequency: f32, seconds: f32, rise: f32, fall: f32) -> [Vec<f32>; 2] {
    [(0.9977, 0.13), (1.0021, 0.57)].map(|(detune, shift)| {
        let (a, b) = (frequency * detune, frequency * (2. - detune) * 1.0009);
        make(seconds, |t| {
            let saw = |f: f32, p: f32| 2. * (f * t + p).fract() - 1.;
            let level = attack(t, rise) * ((seconds - t) / fall).clamp(0., 1.);
            (saw(a, shift) + saw(b, shift * 0.7 + 0.2)) * level * level * 0.3
        })
    })
}

/// The echo of a large room, after the well-known Freeverb.
pub fn room(dry: &Stereo, size: f32, damp: f32) -> Stereo {
    const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
    const PASSES: [usize; 4] = [556, 441, 341, 225];
    let scale = |n: usize| (n as f32 * R / 44_100.) as usize;
    let input: Vec<f32> = dry
        .left
        .iter()
        .zip(&dry.right)
        .map(|(a, b)| (a + b) * 0.015)
        .collect();
    let side = |spread: usize| {
        let mut out = vec![0.; input.len()];
        for comb in COMBS {
            let mut line = vec![0.; scale(comb + spread)];
            let (mut at, mut store) = (0, 0.);
            for (x, y) in input.iter().zip(&mut out) {
                let old = line[at];
                store = old * (1. - damp) + store * damp;
                line[at] = x + store * size;
                at = (at + 1) % line.len();
                *y += old;
            }
        }
        for pass in PASSES {
            let mut line = vec![0.; scale(pass + spread)];
            let mut at = 0;
            for y in &mut out {
                let old: f32 = line[at];
                line[at] = *y + old * 0.5;
                at = (at + 1) % line.len();
                *y = old - *y;
            }
        }
        out
    };
    Stereo {
        left: side(0),
        right: side(23),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How strong a frequency is in a sound.
    fn strength(sound: &[f32], frequency: f32) -> f32 {
        let (mut a, mut b) = (0., 0.);
        for (i, s) in sound.iter().enumerate() {
            let w = TAU * frequency * i as f32 / R;
            a += s * w.cos();
            b += s * w.sin();
        }
        a.hypot(b) / sound.len() as f32
    }

    fn power(sound: &[f32]) -> f32 {
        (sound.iter().map(|s| s * s).sum::<f32>() / sound.len() as f32).sqrt()
    }

    #[test]
    fn notes_have_their_pitch() {
        assert!((pitch(57.) - 220.).abs() < 0.01);
        for sound in [mallet(440., 0.6, 1.), bell(440., 0.6), bass(440., 0.6)] {
            for other in [370., 415., 466., 523.] {
                assert!(strength(&sound, 440.) > 4. * strength(&sound, other));
            }
        }
    }

    #[test]
    fn a_sound_starts_at_its_time_and_on_its_side() {
        let mut out = Stereo::new(1.);
        out.mix(&mallet(500., 0.2, 1.), 0.5, 1., -1.);
        assert!(out.left[..index(0.5)].iter().all(|s| *s == 0.));
        assert!(power(&out.left[index(0.5)..index(0.6)]) > 0.1);
        assert!(power(&out.right) < 1e-6);
        // A sound over the end is cut, not a panic.
        out.mix(&mallet(500., 0.2, 1.), 0.95, 1., 0.);
    }

    #[test]
    fn a_closed_filter_takes_the_high_notes() {
        let mut noise = Noise::default();
        let mut out = Stereo::new(1.);
        let sound: Vec<f32> = (0..RATE).map(|_| noise.next()).collect();
        out.mix(&sound, 0., 1., 0.);
        let before = strength(&out.left, 6_000.) / strength(&out.left, 200.);
        out.low_pass(|_| 500.);
        let after = strength(&out.left, 6_000.) / strength(&out.left, 200.);
        assert!(after < before * 0.05, "{before} {after}");
    }

    #[test]
    fn the_room_rings_and_then_is_quiet() {
        let mut dry = Stereo::new(6.);
        dry.mix(&[1.; 48], 0., 1., 0.);
        let wet = room(&dry, 0.84, 0.3);
        let at = |t: f32| power(&wet.left[index(t)..index(t + 0.2)]);
        assert!(at(0.1) > 10. * at(2.5), "{} {}", at(0.1), at(2.5));
        assert!(at(5.5) < 1e-4 * wet.peak().max(1e-9) + 1e-6);
    }

    #[test]
    fn every_sound_is_finite_and_ends_quietly() {
        let mut noise = Noise::default();
        let mut sounds = vec![
            thud(&mut noise, 0.),
            thud(&mut noise, 1.),
            tick(&mut noise, 3_000., 0.02),
            glide(300., 600., 0.3),
            whoosh(&mut noise, 1., 300., 4_000., 0.6),
            riser(&mut noise, 1.),
            fizz(&mut noise, 1.),
            impact(&mut noise, 1.2),
            buzz(73.),
            kick(),
            hat(&mut noise, 0.05),
            clap(&mut noise),
        ];
        sounds.extend(string(220., 1., 0.2, 0.4));
        for (i, sound) in sounds.iter().enumerate() {
            assert!(sound.iter().all(|s| s.is_finite() && s.abs() < 3.), "{i}");
            assert!(power(sound) > 0.005, "{i} is silent");
            assert!(sound.last().unwrap().abs() < 0.05, "{i} ends with a click");
        }
    }
}
