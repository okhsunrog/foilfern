//! Whether a 3D model stands on the pads of its footprint. Suppliers ship
//! models whose placement data is wrong, which no 2D view shows.

use foilfern_core::library::pkg::Footprint;
use foilfern_core::types::{self, Angle, Angle3D, Length, Point3D};

use crate::{Result, StepModel};

/// Everything of a body below this height above the board can touch a pad.
const CONTACT_HEIGHT: f64 = 0.35;
/// Tolerance of the tessellation. Leads are flat, so it can be coarse.
const TOLERANCE: f64 = 0.05;
const SAMPLES: usize = 7;

/// A pad as rectangle, in footprint coordinates (millimetres, degrees).
#[derive(Debug, Clone, Copy)]
pub struct PadArea {
    pub center: [f64; 2],
    pub size: [f64; 2],
    pub rotation_deg: f64,
}

/// The pads of a footprint a part is soldered to.
pub fn pad_areas(footprint: &Footprint) -> Vec<PadArea> {
    footprint
        .pads()
        .iter()
        .map(|pad| pad.pad())
        .filter(|pad| pad.function_needs_soldering())
        .map(|pad| {
            let (x, y) = pad.position().to_mm();
            PadArea {
                center: [x, y],
                size: [pad.width().to_mm(), pad.height().to_mm()],
                rotation_deg: pad.rotation().to_deg(),
            }
        })
        .collect()
}

/// Placement of a model in its footprint, applied like in the 3D view:
/// rotation about X, Y and Z, then the translation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPose {
    pub position_mm: [f64; 3],
    pub rotation_deg: [f64; 3],
}

impl From<&Footprint> for ModelPose {
    /// The placement stored in a footprint.
    fn from(footprint: &Footprint) -> Self {
        let (x, y, z) = footprint.model_position();
        let (a, b, c) = footprint.model_rotation();
        Self {
            position_mm: [x, y, z].map(|v| v.to_mm()),
            rotation_deg: [a, b, c].map(|v| v.to_deg()),
        }
    }
}

impl ModelPose {
    /// The pose in the units of a footprint.
    pub fn to_native(&self) -> std::result::Result<(Point3D, Angle3D), types::Error> {
        let [x, y, z] = self.position_mm;
        let [a, b, c] = self.rotation_deg;
        Ok((
            (
                Length::from_mm(x)?,
                Length::from_mm(y)?,
                Length::from_mm(z)?,
            ),
            (
                Angle::from_deg(a)?,
                Angle::from_deg(b)?,
                Angle::from_deg(c)?,
            ),
        ))
    }

    fn at(self, [x, y]: [f64; 2]) -> Self {
        Self {
            position_mm: [x, y, self.position_mm[2]],
            ..self
        }
    }

    fn rotate(&self, [mut x, mut y, mut z]: [f64; 3]) -> [f64; 3] {
        let [a, b, c] = self.rotation_deg.map(f64::to_radians);
        let turn = |u: f64, v: f64, angle: f64| {
            let (sin, cos) = (libm::sin(angle), libm::cos(angle));
            (u * cos - v * sin, u * sin + v * cos)
        };
        (y, z) = turn(y, z, a);
        (z, x) = turn(z, x, b);
        (x, y) = turn(x, y, c);
        [x, y, z]
    }
}

/// The part of the pads below which a model has material near the board.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadContact {
    /// Pads with a lead or the body above them.
    pub touched: usize,
    pub pads: usize,
    /// Mean covered share of the pad areas, 0 to 1. A body above the pads
    /// covers more than leads do, so this alone does not tell a good pose.
    pub covered: f64,
}

impl PadContact {
    /// Every pad has a lead or the body above it.
    pub fn is_complete(&self) -> bool {
        self.touched == self.pads
    }
}

/// A pose and what it covers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedModel {
    pub pose: ModelPose,
    pub contact: PadContact,
}

/// A checked model placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelFit {
    pub given: PlacedModel,
    /// The placement to use, equal to `given` without a better one.
    pub best: PlacedModel,
}

impl ModelFit {
    /// Another pose puts the model above more pads.
    pub fn is_improved(&self) -> bool {
        self.best.contact.touched > self.given.contact.touched
    }
}

/// A model as seen from its pads.
pub struct ModelFootprint {
    triangles: Vec<[[f64; 3]; 3]>,
}

/// The smallest rectangle around `points`, as minimum and maximum corner.
fn bounds(points: impl Iterator<Item = [f64; 3]>) -> [[f64; 2]; 2] {
    points.fold([[f64::MAX; 2], [f64::MIN; 2]], |[lo, hi], [x, y, _]| {
        [[lo[0].min(x), lo[1].min(y)], [hi[0].max(x), hi[1].max(y)]]
    })
}

impl ModelFootprint {
    pub fn new(model: &StepModel) -> Result<Self> {
        let mut triangles = Vec::new();
        for surface in model.triangle_surfaces(TOLERANCE)? {
            for t in surface.positions.as_chunks::<3>().0 {
                triangles.push(t.map(|p| p.map(f64::from)));
            }
        }
        Ok(Self { triangles })
    }

    /// Measures the contact with `pads` in the given pose.
    pub fn contact(&self, pose: ModelPose, pads: &[PadArea]) -> PadContact {
        let [dx, dy, dz] = pose.position_mm;
        let place = |p| {
            let [x, y, z] = pose.rotate(p);
            [x + dx, y + dy, z + dz]
        };
        let near: Vec<_> = self
            .triangles
            .iter()
            .map(|t| t.map(place))
            .filter(|t| t.iter().any(|p| p[2] < CONTACT_HEIGHT))
            .map(|t| (bounds(t.into_iter()), t))
            .collect();
        let mut touched = 0;
        let mut covered = 0.;
        for pad in pads {
            let angle = pad.rotation_deg.to_radians();
            let (sin, cos) = (libm::sin(angle), libm::cos(angle));
            let step = |i: usize| (i as f64 + 0.5) / SAMPLES as f64 - 0.5;
            let hits = (0..SAMPLES * SAMPLES)
                .filter(|i| {
                    let x = step(i % SAMPLES) * pad.size[0];
                    let y = step(i / SAMPLES) * pad.size[1];
                    let at = [
                        pad.center[0] + x * cos - y * sin,
                        pad.center[1] + x * sin + y * cos,
                    ];
                    near.iter().any(|([lo, hi], t)| {
                        (0..2).all(|i| (lo[i]..=hi[i]).contains(&at[i])) && contains(t, at)
                    })
                })
                .count();
            touched += usize::from(hits > 0);
            covered += hits as f64 / (SAMPLES * SAMPLES) as f64;
        }
        PadContact {
            touched,
            pads: pads.len(),
            covered: covered / pads.len().max(1) as f64,
        }
    }

    /// Checks `pose` and corrects it when the model misses pads. Suppliers
    /// store the position of a model in several ways: of its origin, of its
    /// center, or of something unrelated while the model belongs in the center
    /// of the footprint. The given reading stays unless another one puts
    /// material above more pads. Rotation and height are never changed.
    pub fn fit(&self, pose: ModelPose, pads: &[PadArea]) -> ModelFit {
        let place = |pose| PlacedModel {
            pose,
            contact: self.contact(pose, pads),
        };
        let given = place(pose);
        let mut best = given;
        if given.contact.is_complete() || self.triangles.is_empty() {
            return ModelFit { given, best };
        }
        let [lo, hi] = bounds(self.triangles.iter().flatten().map(|p| pose.rotate(*p)));
        // The tessellation is not exact, so more digits have no meaning.
        let center = [0, 1].map(|i| libm::round((lo[i] + hi[i]) * 500.) / 1000.);
        let [x, y, _] = pose.position_mm;
        for position in [
            [x - center[0], y - center[1]],
            [0., 0.],
            [-center[0], -center[1]],
        ] {
            let other = place(pose.at(position));
            let rank = |placed: &PlacedModel| (placed.contact.touched, placed.contact.covered);
            if other.contact.touched > given.contact.touched && rank(&other) > rank(&best) {
                best = other;
            }
        }
        ModelFit { given, best }
    }
}

fn contains(t: &[[f64; 3]; 3], p: [f64; 2]) -> bool {
    let side =
        |a: [f64; 3], b: [f64; 3]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let s = [side(t[0], t[1]), side(t[1], t[2]), side(t[2], t[0])];
    s.iter().all(|v| *v >= 0.) && s.iter().any(|v| *v > 0.)
        || s.iter().all(|v| *v <= 0.) && s.iter().any(|v| *v < 0.)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two leads around `center`, 1 mm to its left and right, flat on the board.
    fn leads(center: f64) -> ModelFootprint {
        let lead = |x: f64| {
            let (a, b, c, d) = (
                [x - 0.2, -0.2, 0.],
                [x + 0.2, -0.2, 0.],
                [x + 0.2, 0.2, 0.],
                [x - 0.2, 0.2, 0.],
            );
            [[a, b, c], [a, c, d]]
        };
        ModelFootprint {
            triangles: [lead(center - 1.), lead(center + 1.)].concat(),
        }
    }

    fn pad(x: f64, y: f64) -> PadArea {
        PadArea {
            center: [x, y],
            size: [0.6, 0.6],
            rotation_deg: 0.,
        }
    }

    fn pose(x: f64, turn: f64) -> ModelPose {
        ModelPose {
            position_mm: [x, 0., 0.],
            rotation_deg: [0., 0., turn],
        }
    }

    #[test]
    fn contact_follows_the_pose() {
        let model = leads(0.);
        let right = model.contact(pose(0., 0.), &[pad(-1., 0.), pad(1., 0.)]);
        assert!(right.is_complete() && right.covered > 0.3);
        let turned = model.contact(pose(0., 90.), &[pad(0., -1.), pad(0., 1.)]);
        assert!(turned.is_complete());
        let beside = model.contact(pose(1.5, 0.), &[pad(-1., 0.), pad(1., 0.)]);
        assert_eq!(beside.touched, 0);
        // A body high above the board touches nothing.
        let mut high = pose(0., 0.);
        high.position_mm[2] = 1.;
        assert_eq!(model.contact(high, &[pad(1., 0.)]).touched, 0);
    }

    #[test]
    fn rotation_follows_the_3d_view() {
        let close = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-9);
        let turned = |rotation_deg, p| {
            ModelPose {
                position_mm: [0.; 3],
                rotation_deg,
            }
            .rotate(p)
        };
        assert!(close(turned([90., 0., 0.], [0., 1., 0.]), [0., 0., 1.]));
        assert!(close(turned([0., 90., 0.], [0., 0., 1.]), [1., 0., 0.]));
        assert!(close(turned([0., 0., 90.], [1., 0., 0.]), [0., 1., 0.]));
        assert!(close(turned([90., 0., 90.], [0., 1., 0.]), [0., 0., 1.]));
    }

    #[test]
    fn a_pose_off_the_pads_is_corrected() {
        let pads = [pad(-1., 0.), pad(1., 0.)];
        // Wrong offset of a centered model.
        let fit = leads(0.).fit(pose(0.8, 0.), &pads);
        assert!(fit.is_improved());
        assert_eq!(fit.given.contact.touched, 0);
        assert_eq!(fit.best.contact.touched, 2);
        assert_eq!(fit.best.pose, pose(0., 0.));
        // The model is drawn beside its origin.
        let fit = leads(1.5).fit(pose(0., 0.), &pads);
        assert!(fit.best.contact.is_complete());
        assert!((fit.best.pose.position_mm[0] + 1.5).abs() < 1e-9);
        // The position names the center of such a model.
        let moved = [pad(2., 0.), pad(4., 0.)];
        let fit = leads(1.5).fit(pose(3., 0.), &moved);
        assert!(fit.best.contact.is_complete());
        assert!((fit.best.pose.position_mm[0] - 1.5).abs() < 1e-9);
    }

    #[test]
    fn a_pose_stays_without_a_better_one() {
        // Complete, although the center would cover more.
        let model = leads(0.);
        let fit = model.fit(pose(0.3, 0.), &[pad(-1., 0.), pad(1., 0.)]);
        assert_eq!(fit.best.pose, pose(0.3, 0.));
        // No reading reaches these pads.
        let fit = model.fit(pose(0.3, 0.), &[pad(-9., 0.), pad(9., 0.)]);
        assert_eq!(fit.best.pose, pose(0.3, 0.));
        assert!(!fit.is_improved());
        assert_eq!(fit.best.contact.touched, 0);
    }
}
