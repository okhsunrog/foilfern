//! Where a part is on the board.
use bevy::math::Vec2;
use foilfern_core::utils::transform::Transform;

/// Position and rotation (degrees) of a part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub at: Vec2,
    pub angle: f32,
    /// Below the board. The part is turned over its Y axis, then by `angle`.
    pub bottom: bool,
}

impl From<&Transform> for Pose {
    fn from(t: &Transform) -> Self {
        let (x, y) = t.position.to_mm();
        Self {
            at: Vec2::new(x as f32, y as f32),
            angle: t.rotation.to_deg() as f32,
            bottom: t.mirrored,
        }
    }
}

impl Pose {
    /// From the footprint to a board of this thickness. Heights in the
    /// footprint are above the side of the part.
    pub fn place(&self, p: [f32; 3], board: f32) -> [f32; 3] {
        let [x, y, z] = self.turn(p);
        let z = if self.bottom { z } else { z + board };
        [x + self.at.x, y + self.at.y, z]
    }

    /// A direction in the footprint as one on the board.
    pub fn turn(&self, [x, y, z]: [f32; 3]) -> [f32; 3] {
        let side = if self.bottom { -1. } else { 1. };
        let p = Vec2::from_angle(self.angle.to_radians()).rotate(Vec2::new(x * side, y));
        [p.x, p.y, z * side]
    }

    /// From the board to the footprint, the reverse of [`Self::place`].
    pub fn back(&self, [x, y, z]: [f32; 3], board: f32) -> [f32; 3] {
        let p = Vec2::new(x, y) - self.at;
        let p = Vec2::from_angle(-self.angle.to_radians()).rotate(p);
        if self.bottom {
            [-p.x, p.y, -z]
        } else {
            [p.x, p.y, z - board]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::math::Vec3;

    #[test]
    fn parts_below_the_board_are_turned_over_and_not_mirrored() {
        for bottom in [false, true] {
            let pose = Pose {
                at: Vec2::new(10., 5.),
                angle: 90.,
                bottom,
            };
            // To the right of the part and 1 mm away from the board.
            let place = pose.place([2., 0., 1.], 1.6);
            let expected = if bottom {
                [10., 3., -1.]
            } else {
                [10., 7., 2.6]
            };
            assert!(Vec3::from(place).distance(expected.into()) < 1e-5);
            let back = Vec3::from(pose.back(place, 1.6));
            assert!(back.distance(Vec3::new(2., 0., 1.)) < 1e-5);
            // Triangles keep their front.
            let [x, y, z] = [Vec3::X, Vec3::Y, Vec3::Z].map(|v| Vec3::from(pose.turn(v.into())));
            assert!(x.cross(y).distance(z) < 1e-5);
        }
    }
}
