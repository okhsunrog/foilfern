//! Drawing primitives of the composer: positioned symbols, wires, labels
//! and supply markers in nanometers relative to a local origin.

use foilfern_core::project::{NetSignalId, SymbolId};

/// Grid of the composition (2.54 mm).
pub(super) const G: i64 = 2_540_000;

/// A point in nanometers.
pub(super) type P = (i64, i64);

/// An axis aligned box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Bounds {
    pub x0: i64,
    pub y0: i64,
    pub x1: i64,
    pub y1: i64,
}

impl Bounds {
    pub fn new(a: P, b: P) -> Self {
        Self {
            x0: a.0.min(b.0),
            y0: a.1.min(b.1),
            x1: a.0.max(b.0),
            y1: a.1.max(b.1),
        }
    }

    pub fn of(points: impl IntoIterator<Item = P>) -> Option<Self> {
        points
            .into_iter()
            .map(|p| Self::new(p, p))
            .reduce(Self::union)
    }

    pub fn union(self, o: Self) -> Self {
        Self {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    pub fn moved(self, d: P) -> Self {
        Self {
            x0: self.x0 + d.0,
            y0: self.y0 + d.1,
            x1: self.x1 + d.0,
            y1: self.y1 + d.1,
        }
    }

    pub fn width(&self) -> i64 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> i64 {
        self.y1 - self.y0
    }
}

/// Horizontal alignment of a symbol field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Left,
    Center,
    Right,
}

/// A symbol with its pose and the positions of its name and value.
#[derive(Debug, Clone)]
pub(super) struct Placed {
    pub symbol: SymbolId,
    pub at: P,
    /// Quarter turns counter-clockwise.
    pub turns: u8,
    pub mirrored: bool,
    pub name: (P, Side),
    pub value: (P, Side),
}

/// A label at a wire end; its text runs in the unit direction `along`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Label {
    pub net: NetSignalId,
    pub at: P,
    pub along: P,
}

/// A piece of the drawing that moves as one.
#[derive(Debug, Clone, Default)]
pub(super) struct Tile {
    pub symbols: Vec<Placed>,
    pub wires: Vec<(NetSignalId, Vec<P>)>,
    pub labels: Vec<Label>,
    /// Supply symbols by net and connection point.
    pub supplies: Vec<(NetSignalId, P)>,
    pub notes: Vec<(String, P)>,
    pub frames: Vec<Bounds>,
    pub boxes: Vec<Bounds>,
}

impl Tile {
    pub fn bounds(&self) -> Bounds {
        self.boxes
            .iter()
            .copied()
            .reduce(Bounds::union)
            .unwrap_or(Bounds::new((0, 0), (0, 0)))
    }

    pub fn wire(&mut self, net: NetSignalId, points: &[P]) {
        if points.windows(2).any(|w| w[0] != w[1]) {
            self.wires.push((net, points.to_vec()));
        }
    }

    /// Adds `other`, moved by `d`.
    pub fn add(&mut self, other: Tile, d: P) {
        let mv = |p: P| (p.0 + d.0, p.1 + d.1);
        self.symbols.extend(other.symbols.into_iter().map(|mut s| {
            s.at = mv(s.at);
            s.name.0 = mv(s.name.0);
            s.value.0 = mv(s.value.0);
            s
        }));
        self.wires.extend(
            other
                .wires
                .into_iter()
                .map(|(net, p)| (net, p.into_iter().map(mv).collect())),
        );
        self.labels.extend(other.labels.into_iter().map(|mut l| {
            l.at = mv(l.at);
            l
        }));
        self.supplies
            .extend(other.supplies.into_iter().map(|(n, p)| (n, mv(p))));
        self.notes
            .extend(other.notes.into_iter().map(|(t, p)| (t, mv(p))));
        self.frames
            .extend(other.frames.into_iter().map(|b| b.moved(d)));
        self.boxes
            .extend(other.boxes.into_iter().map(|b| b.moved(d)));
    }
}

pub(super) fn up(v: i64) -> i64 {
    v.div_euclid(G) * G + if v.rem_euclid(G) == 0 { 0 } else { G }
}

pub(super) fn down(v: i64) -> i64 {
    v.div_euclid(G) * G
}

pub(super) fn nearest(v: i64) -> i64 {
    down(v + G / 2)
}

/// Estimated width of a text (fields, labels and titles of 2.5 mm).
pub(super) fn text(value: &str) -> i64 {
    value.chars().count() as i64 * 1_050_000 + 600_000
}

/// The lower median.
pub(super) fn median(values: &[i64]) -> i64 {
    let mut v = values.to_vec();
    v.sort_unstable();
    v[(v.len() - 1) / 2]
}

/// Keeps `wanted` heights (sorted downwards) at least `gap[i]` below their
/// predecessor with little total movement, on the grid.
pub(super) fn spread(wanted: &[i64], gaps: &[i64]) -> Vec<i64> {
    let mut sum = 0;
    let offsets: Vec<i64> = gaps
        .iter()
        .enumerate()
        .map(|(i, gap)| {
            sum += if i == 0 { 0 } else { *gap };
            sum
        })
        .collect();
    let mut pools: Vec<Vec<i64>> = Vec::new();
    for (y, offset) in wanted.iter().zip(&offsets) {
        pools.push(vec![y + offset]);
        while pools.len() > 1 && median(&pools[pools.len() - 2]) < median(&pools[pools.len() - 1]) {
            let last = pools.pop().unwrap_or_default();
            if let Some(pool) = pools.last_mut() {
                pool.extend(last);
            }
        }
    }
    pools
        .iter()
        .flat_map(|pool| std::iter::repeat_n(median(pool), pool.len()))
        .zip(offsets)
        .map(|(y, offset)| y - offset)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_keeps_free_lanes_and_separates_crowded_ones() {
        assert_eq!(spread(&[30 * G, 0], &[0, 5 * G]), [30 * G, 0]);
        let y = spread(&[2 * G, G, 0], &[0, 5 * G, 5 * G]);
        assert!(y.windows(2).all(|w| w[0] - w[1] >= 5 * G), "{y:?}");
        assert!(y.iter().all(|y| y % G == 0));
    }

    #[test]
    fn rounding_works_below_zero() {
        assert_eq!((up(-1), down(-1), nearest(-G / 4)), (0, -G, 0));
    }
}
