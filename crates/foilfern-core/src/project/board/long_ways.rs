//! Nets whose traces take a long way around (original, no upstream
//! counterpart).
//!
//! A route which finds no short way takes any other one, for example around
//! the whole board. DRC accepts it at any length. But the line gets slower,
//! picks up more noise and takes the room of others.

use std::collections::BTreeMap;

use super::{BoardExportResult, centerline_length_mm};
use crate::project::error::{EntityKind, Error};
use crate::project::{BoardId, NetSignalId, Project};
use crate::types::Point;

/// A way is long from this multiple of the direct one on, if it is also that
/// much longer. Around a chip a short line easily doubles.
const FACTOR: f64 = 2.;
const MORE_MM: f64 = 15.;

/// A net with much more trace than its pads need.
#[derive(Debug, Clone, PartialEq)]
pub struct LongWay {
    pub net: NetSignalId,
    /// Length of all its traces.
    pub length_mm: f64,
    /// Length of the shortest tree over its pads, in steps of 45°.
    pub direct_mm: f64,
}

/// Length of a trace without obstacles.
fn octile_mm(a: Point, b: Point) -> f64 {
    let ((ax, ay), (bx, by)) = (a.to_mm(), b.to_mm());
    let (x, y) = ((ax - bx).abs(), (ay - by).abs());
    x.max(y) + (std::f64::consts::SQRT_2 - 1.) * x.min(y)
}

/// Length of the shortest tree over some places.
fn tree_mm(places: &[Point]) -> f64 {
    let Some((first, rest)) = places.split_first() else {
        return 0.;
    };
    // The distance of each place from the tree so far.
    let mut left: Vec<_> = rest.iter().map(|p| (octile_mm(*first, *p), *p)).collect();
    let mut length = 0.;
    while let Some(i) = (0..left.len()).min_by(|a, b| left[*a].0.total_cmp(&left[*b].0)) {
        let (near, place) = left.swap_remove(i);
        length += near;
        for (distance, other) in &mut left {
            *distance = distance.min(octile_mm(place, *other));
        }
    }
    length
}

impl Project {
    /// Nets whose traces are much longer than the shortest tree over their
    /// pads, the worst first. Nets with pours are left out, since their pads
    /// need no traces between them.
    pub fn long_ways(&self, board: BoardId) -> BoardExportResult<Vec<LongWay>> {
        let model = self.board(board).ok_or(Error::NotFound {
            kind: EntityKind::Board,
            uuid: board.0,
        })?;
        let mut lengths = BTreeMap::<_, f64>::new();
        for segment in model.net_segments().values() {
            let Some(net) = segment.net() else {
                continue;
            };
            if model.planes().values().any(|p| p.net() == Some(net)) {
                continue;
            }
            let place =
                |anchor| model.anchor_position(segment, anchor, self.library(), self.circuit());
            for trace in segment.traces().values() {
                if let (Some(a), Some(b)) = (place(trace.p1()), place(trace.p2())) {
                    *lengths.entry(net).or_default() += centerline_length_mm(a, b);
                }
            }
        }
        let mut pads = BTreeMap::<_, Vec<_>>::new();
        for device in model.devices().values() {
            for pad in device.pads(self.library(), self.circuit())? {
                if let Some(net) = pad.net().filter(|net| lengths.contains_key(net)) {
                    pads.entry(net).or_default().push(pad.position());
                }
            }
        }
        let ways = lengths.into_iter().filter_map(|(net, length_mm)| {
            let direct_mm = tree_mm(pads.get(&net).filter(|pads| pads.len() > 1)?);
            Some(LongWay {
                net,
                length_mm,
                direct_mm,
            })
        });
        let long = |way: &LongWay| {
            way.length_mm >= FACTOR * way.direct_mm && way.length_mm >= way.direct_mm + MORE_MM
        };
        let mut ways: Vec<_> = ways.filter(long).collect();
        let more = |way: &LongWay| way.length_mm - way.direct_mm;
        ways.sort_by(|a, b| more(b).total_cmp(&more(a)));
        Ok(ways)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_has_the_shortest_branches() {
        let at = |x, y| Point::from_mm(x, y).unwrap();
        assert_eq!(tree_mm(&[]), 0.);
        assert_eq!(tree_mm(&[at(1., 1.)]), 0.);
        // The last place lies between the first two.
        let places = [at(0., 0.), at(10., 0.), at(4., 0.), at(4., 3.)];
        assert!((tree_mm(&places) - 13.).abs() < 1e-9);
        let slant = tree_mm(&[at(0., 0.), at(5., 5.)]);
        assert!((slant - 5. * std::f64::consts::SQRT_2).abs() < 1e-9);
    }
}
