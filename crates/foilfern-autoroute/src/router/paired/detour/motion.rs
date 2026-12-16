//! Exact octilinear motion of two trace centers, including an optional
//! through-via pair. The search stores poses, not two independent paths.

use super::{Context, P, distance};

const DIRECTIONS: [(i64, i64); 8] = [
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
    (1, -1),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Pose {
    pub p: P,
    pub layer: usize,
    pub heading: u8,
    /// Sign of the normal pointing from the first net to the second.
    pub hand: i64,
}

impl Pose {
    pub fn reversed(self) -> Self {
        Self {
            heading: (self.heading + 4) % 8,
            hand: -self.hand,
            ..self
        }
    }
    pub fn axis(self) -> bool {
        self.heading.is_multiple_of(2)
    }
    pub fn point(self, along: i64, across: i64) -> P {
        let (x, y) = DIRECTIONS[self.heading as usize];
        P::new(
            self.p.x + x * along - y * across,
            self.p.y + y * along + x * across,
        )
    }
    pub fn centers(self, ctx: &Context<'_, '_>) -> [P; 2] {
        let half = if self.axis() { ctx.half } else { ctx.diagonal };
        [
            self.point(0, -self.hand * half),
            self.point(0, self.hand * half),
        ]
    }
    pub fn advance(self, turn: i8, step: i64) -> Self {
        let heading = (i16::from(self.heading) + i16::from(turn)).rem_euclid(8) as u8;
        let mut next = Self {
            p: self.point(step, 0),
            heading,
            ..self
        };
        if turn != 0 {
            next.p = next.point(step, 0);
        }
        next
    }
    pub fn switch(self, layer: usize, run: i64) -> Self {
        Self {
            p: self.point(2 * run, 0),
            layer,
            ..self
        }
    }
}

/// A lane consists of one step, a mitered bend or a spread and return
/// across a pair of through holes. Identical endpoints are skipped.
pub(super) struct Move {
    lanes: [[P; 7]; 2],
    pub change: bool,
    via_index: [usize; 2],
    count: usize,
}

impl Move {
    pub fn new(ctx: &Context<'_, '_>, a: Pose, b: Pose) -> Self {
        let start = a.centers(ctx);
        let end = b.centers(ctx);
        if a.layer != b.layer {
            let k = ctx.via_run;
            let s = ctx.via_offset;
            let flare = s - ctx.half;
            let lanes = [0usize, 1].map(|i| {
                let side = if i == 0 { -a.hand } else { a.hand };
                [
                    start[i],
                    a.point(k - flare, side * ctx.half),
                    a.point(k, side * s),
                    a.point(k + flare, side * ctx.half),
                    end[i],
                    end[i],
                    end[i],
                ]
            });
            Self {
                lanes,
                change: true,
                via_index: [2, 2],
                count: 5,
            }
        } else if a.heading != b.heading {
            let (dx, dy) = DIRECTIONS[a.heading as usize];
            let (ex, ey) = DIRECTIONS[b.heading as usize];
            // Adjacent axial and diagonal directions have determinant ±1.
            // Their offset lines intersect at whole-nanometer coordinates.
            let det = dx * ey - dy * ex;
            let lanes = [0usize, 1].map(|i| {
                let (s, t) = (start[i], end[i]);
                let d = ((t.x - s.x) * ey - (t.y - s.y) * ex) * det;
                let corner = P::new(s.x + dx * d, s.y + dy * d);
                [s, corner, t, t, t, t, t]
            });
            Self {
                lanes,
                change: false,
                via_index: [0, 0],
                count: 3,
            }
        } else {
            Self {
                lanes: [0usize, 1]
                    .map(|i| [start[i], end[i], end[i], end[i], end[i], end[i], end[i]]),
                change: false,
                via_index: [0, 0],
                count: 2,
            }
        }
    }

    /// Change the order of the lanes without interchanging nets. The
    /// earlier via takes one lane to the new layer before the crossing.
    /// The other lane stays on the original layer through the crossing.
    /// Both lanes have the same lengths and the same number of bends.
    pub fn crossover(ctx: &Context<'_, '_>, a: Pose, b: Pose, early: usize) -> Self {
        let side = if early == 0 { -a.hand } else { a.hand };
        let h = ctx.half;
        let s = ctx.cross_offset;
        let f = s - h;
        let k = ctx.cross_run;
        let spread = s + ctx.width.to_nm();
        let point = |u, v| a.point(k + u, side * v);
        let mut lanes = [[a.p; 7]; 2];
        lanes[early] = [
            point(-k, h),
            point(-spread - f, h),
            point(-spread, s),
            point(-spread + f, h),
            point(-h, h),
            point(h, -h),
            point(k, -h),
        ];
        lanes[1 - early] = [
            point(-k, -h),
            point(-h, -h),
            point(h, h),
            point(spread - f, h),
            point(spread, s),
            point(spread + f, h),
            point(k, h),
        ];
        debug_assert_eq!(lanes.each_ref().map(|p| p[0]), a.centers(ctx));
        debug_assert_eq!(lanes.each_ref().map(|p| p[6]), b.centers(ctx));
        let mut via_index = [4, 4];
        via_index[early] = 2;
        Self {
            lanes,
            change: true,
            via_index,
            count: 7,
        }
    }

    pub fn entry(&self, lane: usize) -> &[P] {
        &self.path(lane)[..=self.via_index[lane]]
    }

    pub fn exit(&self, lane: usize) -> &[P] {
        &self.path(lane)[self.via_index[lane]..]
    }

    pub fn path(&self, lane: usize) -> &[P] {
        &self.lanes[lane][..self.count]
    }

    pub fn lengths(&self) -> [i64; 2] {
        [0usize, 1].map(|i| self.path(i).windows(2).map(|p| distance(p[0], p[1])).sum())
    }
}
