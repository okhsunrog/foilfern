//! Values that change over time. Actions write keyframes here, and scripts can
//! write any of them directly with `animate`.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};

use crate::script::Ease;

/// Layers of the board from top to bottom, with the height each takes per
/// millimeter of `explode`.
pub const LAYERS: [(&str, f32); 8] = [
    ("parts", 2.4),
    ("silk.top", 1.75),
    ("mask.top", 1.3),
    ("copper.top", 0.7),
    ("body", 0.),
    ("copper.bottom", -0.7),
    ("mask.bottom", -1.3),
    ("silk.bottom", -1.75),
];

/// Properties beside those of the layers, with their values at the start.
const OTHERS: [(&str, f32); 20] = [
    // 1 is gold, 0 is dull, so that the traces stand out.
    ("pads.shade", 1.),
    // How far the board makes room for texts on the left, 0 to 1.
    ("camera.aside", 0.),
    // How full the generated music is, 0 to 1.
    ("music.energy", 0.2),
    // 1 is open, 0 sounds as if under water.
    ("music.filter", 1.),
    ("music.volume", 1.),
    ("effects.volume", 1.),
    ("camera.yaw", -24.),
    ("camera.pitch", 47.),
    ("camera.zoom", 1.12),
    // The film sets these to the middle of the board.
    ("camera.x", 0.),
    ("camera.y", 0.),
    ("explode", 0.),
    ("board.flip", 0.),
    ("board.tilt", 0.),
    ("board.turn", 0.),
    ("board.lift", 0.),
    ("vias.opacity", 1.),
    ("table.opacity", 1.),
    ("log.opacity", 1.),
    ("counters.opacity", 1.),
];

/// The board is see-through until its pours are there.
const GLASS: f32 = 0.42;

fn initial(name: &str) -> Option<f32> {
    if let Some((_, value)) = OTHERS.iter().find(|(n, _)| *n == name) {
        return Some(*value);
    }
    let (layer, property) = name.rsplit_once('.')?;
    LAYERS.iter().find(|(l, _)| *l == layer)?;
    match property {
        "opacity" if layer == "body" => Some(GLASS),
        "opacity" => Some(1.),
        "lift" | "glow" => Some(0.),
        _ => None,
    }
}

/// All property names, for error messages.
pub fn names() -> String {
    let layers: Vec<_> = LAYERS.iter().map(|(n, _)| *n).collect();
    let others: Vec<_> = OTHERS.iter().map(|(n, _)| *n).collect();
    format!(
        "{} and lift, opacity or glow of {}",
        others.join(", "),
        layers.join(", ")
    )
}

#[derive(Debug, Clone, Copy)]
struct Key {
    start: f32,
    time: f32,
    to: f32,
    ease: Ease,
}

#[derive(Debug, Default)]
pub struct Tracks(BTreeMap<String, Vec<Key>>);

pub fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * t * (t * (t * 6. - 15.) + 10.)
}

/// How far `t` is from `start` to `start + length`, 0 to 1.
pub fn part(t: f32, start: f32, length: f32) -> f32 {
    ((t - start) / length.max(1e-3)).clamp(0., 1.)
}

impl Ease {
    pub fn at(self, t: f32) -> f32 {
        match self {
            Self::Smooth => smooth(t),
            Self::Linear => t,
            Self::Out => 1. - (1. - t).powi(3),
            Self::Back => {
                let u = t - 1.;
                1. + 2.4 * u * u * u + 1.4 * u * u
            }
        }
    }
}

impl Tracks {
    /// Moves a property to a value. Later keys start from the value the
    /// earlier ones have reached, so keys can overlap without a jump.
    pub fn push(&mut self, name: &str, start: f32, time: f32, to: f32, ease: Ease) -> Result<()> {
        ensure!(
            initial(name).is_some(),
            "unknown property {name:?}. Known: {}",
            names()
        );
        let keys = self.0.entry(name.to_owned()).or_default();
        let at = keys.partition_point(|k| k.start <= start);
        keys.insert(
            at,
            Key {
                start,
                time,
                to,
                ease,
            },
        );
        Ok(())
    }

    pub fn get(&self, name: &str, t: f32) -> f32 {
        let first = initial(name).unwrap_or_default();
        let keys = self.0.get(name).map_or(&[][..], Vec::as_slice);
        keys.iter()
            .take_while(|k| k.start < t)
            .fold(first, |value, k| {
                value + (k.to - value) * k.ease.at(part(t, k.start, k.time))
            })
    }

    /// Height of a layer over its place in the closed board.
    pub fn lift(&self, layer: &str, t: f32) -> f32 {
        let spread = LAYERS
            .iter()
            .find(|(n, _)| *n == layer)
            .map_or(0., |(_, s)| *s);
        self.get(&format!("{layer}.lift"), t) + spread * self.get("explode", t)
    }

    pub fn opacity(&self, layer: &str, t: f32) -> f32 {
        self.get(&format!("{layer}.opacity"), t).clamp(0., 1.)
    }

    pub fn glow(&self, layer: &str, t: f32) -> f32 {
        self.get(&format!("{layer}.glow"), t).max(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_keys_never_jump() {
        let mut tracks = Tracks::default();
        for (start, to) in [(1., 10.), (1.5, 0.), (4., 3.)] {
            tracks.push("explode", start, 1., to, Ease::Smooth).unwrap();
        }
        let mut last = tracks.get("explode", 0.);
        assert_eq!(last, 0.);
        for i in 1..700 {
            let now = tracks.get("explode", i as f32 / 100.);
            assert!((now - last).abs() < 0.4, "{i}: {last} {now}");
            last = now;
        }
        assert_eq!(last, 3.);
        assert_eq!(tracks.lift("copper.top", 7.), 3. * 0.7);
    }

    #[test]
    fn unknown_properties_list_the_known_ones() {
        let error = Tracks::default()
            .push("body.color", 0., 1., 1., Ease::Smooth)
            .unwrap_err()
            .to_string();
        assert!(error.contains("explode") && error.contains("mask.bottom"));
        assert_eq!(Tracks::default().get("body.opacity", 0.), GLASS);
    }
}
