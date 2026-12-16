//! Candidate shapes for two parallel, equally oriented series parts.
//! The frame is defined by the pads, not the board axes.

use foilfern_core::types::Point;

type Axis = (i64, i64);

#[derive(Clone, Copy)]
pub(super) struct Frame {
    along: Axis,
    across: Axis,
}
fn unit(a: Point, b: Point) -> Option<Axis> {
    let v = b - a;
    if (v.x.to_nm() == 0) == (v.y.to_nm() == 0) {
        return None;
    }
    Some((v.x.to_nm().signum(), v.y.to_nm().signum()))
}
fn dot(a: Point, u: Axis) -> i64 {
    a.x.to_nm() * u.0 + a.y.to_nm() * u.1
}
impl Frame {
    /// Along points from the load to the incoming pair. Across points
    /// from the lane whose via can move to the lane that crosses it.
    pub(super) fn new(pads: [[Point; 2]; 2]) -> Option<Self> {
        let [[a, b], [c, d]] = pads;
        let along = unit(b, a)?;
        let across = unit(a, c)?;
        if Some(along) != unit(d, c)
            || a - b != c - d
            || along.0 * across.0 + along.1 * across.1 != 0
        {
            return None;
        }
        Some(Self { along, across })
    }
    fn place(self, o: Point, x: i64, y: i64) -> Point {
        o + Point::from_nm(
            x * self.along.0 + y * self.across.0,
            x * self.along.1 + y * self.across.1,
        )
    }
    pub(super) fn half_span(self, size: [i64; 2]) -> i64 {
        (if self.across.0 != 0 { size[0] } else { size[1] }) / 2
    }
    /// Leave room for the mask opening beside the land. Move the
    /// drill toward a corner by the pad and lead half widths, and use
    /// three quarters of the room between the nominal drill edge limit
    /// and the opposite copper keepout. Check the real apertures later.
    pub(super) fn via(
        self,
        pads: [Point; 2],
        pad_size: [i64; 2],
        diameters: [i64; 2],
        clearance: i64,
        width: i64,
    ) -> Option<(Point, Point)> {
        let [a, b] = pads;
        let [drill, copper] = diameters;
        let half = self.half_span(pad_size);
        let lateral = (if self.along.0 != 0 {
            pad_size[0]
        } else {
            pad_size[1]
        } + width)
            / 2;
        let min = half + (drill + 1) / 2 + 10_000;
        let max = dot(b - a, self.across) - half - (copper + 1) / 2 - clearance;
        if max < min || min <= lateral {
            return None;
        }
        let offset = min.midpoint(max).midpoint(max);
        Some((
            self.place(a, -lateral, offset),
            self.place(a, 0, offset - lateral),
        ))
    }

    /// Follow the long straight of the already planar lane at nominal
    /// pitch. Fit the turn towards the second resistor with two 45 degree
    /// corners. Do not select an arbitrary net or add a new drill.
    pub(super) fn lead(
        self,
        from: Point,
        to: Point,
        mate: &[Point],
        width: i64,
        gap: i64,
    ) -> Option<Vec<Point>> {
        let coords = |p: Point| (dot(p - from, self.along), dot(p - from, self.across));
        let (w, h) = coords(to);
        if w < 7 * width || w > 32 * width || h <= 0 || h > w {
            return None;
        }
        let (_, offset) = mate
            .windows(2)
            .filter_map(|s| {
                let (x, y) = coords(s[0]);
                let (u, v) = coords(s[1]);
                let overlap = x.max(u).min(w) - x.min(u).max(0);
                (y == v && y < 0 && overlap >= 3 * width).then_some((overlap, y))
            })
            .max()?;
        let mid = offset + width + gap;
        let turn = w - 4 * width;
        let start = mid.abs();
        if start > 2 * width || h - mid < 3 * width || turn - start < 3 * width {
            return None;
        }
        let mut points = vec![from];
        if start != 0 {
            points.push(self.place(from, start, mid));
        }
        points.extend(
            [
                (turn - width, mid),
                (turn, mid + width),
                (turn, h - width),
                (turn + width, h),
            ]
            .map(|(x, y)| self.place(from, x, y)),
        );
        points.push(to);
        Some(points)
    }
}

/// Continue the existing diagonal as far as possible. Both lanes retain
/// their full projected overlap. Only the axial tail at the new via is free.
pub(super) fn extend(a: Point, b: Point, to: Point) -> Option<Point> {
    let v = b - a;
    let (x, y) = (v.x.to_nm(), v.y.to_nm());
    if x == 0 || x.abs() != y.abs() {
        return None;
    }
    let d = to - b;
    let distance = (d.x.to_nm() * x.signum()).min(d.y.to_nm() * y.signum());
    if distance <= 0 {
        return None;
    }
    Some(b + Point::from_nm(x.signum() * distance, y.signum() * distance))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_follows_pad_rows_under_rotation_and_mirroring() {
        for vertical in [true, false] {
            for dx in [-1, 1] {
                for dy in [-1, 1] {
                    let p = |x: i64, y: i64| {
                        if vertical {
                            Point::from_nm(y * dy, x * dx)
                        } else {
                            Point::from_nm(x * dx, y * dy)
                        }
                    };
                    let a = p(4_000_000, 0);
                    let b = p(4_000_000, 1_400_000);
                    let frame =
                        Frame::new([[a, p(3_000_000, 0)], [b, p(3_000_000, 1_400_000)]]).unwrap();
                    let size = if vertical {
                        [600_000, 500_000]
                    } else {
                        [500_000, 600_000]
                    };
                    assert_eq!(frame.half_span(size), 300_000);
                    let via = frame
                        .via([a, b], size, [300_000, 600_000], 160_000, 200_000)
                        .unwrap();
                    assert_eq!(via, (p(3_650_000, 595_000), p(4_000_000, 245_000)));
                    let mate = [p(300_000, 0), p(2_900_000, 0)];
                    let lead = frame
                        .lead(
                            p(0, 600_000),
                            p(3_000_000, 1_400_000),
                            &mate,
                            200_000,
                            250_000,
                        )
                        .unwrap();
                    assert_eq!(&lead[1..3], &[p(150_000, 450_000), p(2_000_000, 450_000)]);
                    assert!(lead.windows(2).all(|s| {
                        let d = s[1] - s[0];
                        let (x, y) = (d.x.to_nm(), d.y.to_nm());
                        (x != 0 || y != 0) && (x == 0 || y == 0 || x.abs() == y.abs())
                    }));
                    assert!(
                        frame
                            .via(
                                [a, p(4_000_000, 1_219_999)],
                                size,
                                [300_000, 600_000],
                                160_000,
                                200_000
                            )
                            .is_none()
                    );
                    assert!(
                        frame
                            .lead(
                                p(0, 600_000),
                                p(3_000_000, 1_400_000),
                                &[],
                                200_000,
                                250_000
                            )
                            .is_none()
                    );
                }
            }
        }
    }

    #[test]
    fn a_relocation_never_reverses_the_shared_span() {
        let p = Point::from_nm;
        let (a, b) = (p(100, 300), p(700, -300));
        assert_eq!(extend(a, b, p(900, -600)), Some(p(900, -500)));
        assert_eq!(extend(b, a, p(-300, 700)), Some(p(-300, 700)));
        assert_eq!(extend(b, a, p(50, 200)), None);
        assert!(Frame::new([[p(0, 0), p(1, 0)], [p(0, 3), p(-1, 3)]]).is_none());
    }
}
