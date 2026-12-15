//! Resolve geometric contacts at off-centre pads and overlapping ends.
//! A native trace must terminate at an anchor. Add only links fully
//! contained in the original copper of two same-net sites.

use std::collections::{BTreeMap, HashMap};

use clipper::PolyFillType::NonZero;
use foilfern_core::geometry::{Path, TraceAnchor, Vertex};
use foilfern_core::types::{Length, Point, PositiveLength};
use foilfern_core::utils::clipper_helpers::{ClipperPaths, path_to_clipper, subtract};
use petgraph::unionfind::UnionFind;

use super::{Copper, Key, Result};

#[derive(Default)]
pub(super) struct Contacts {
    pads: BTreeMap<Key, BTreeMap<Point, Vec<Path>>>,
    ends: BTreeMap<Key, BTreeMap<Point, PositiveLength>>,
    edges: Vec<(TraceAnchor, TraceAnchor)>,
}

struct Site {
    position: Point,
    anchor: TraceAnchor,
    node: usize,
    paths: ClipperPaths,
    left: i64,
    right: i64,
    bottom: i64,
    top: i64,
}

impl Contacts {
    pub(super) fn pad(&mut self, key: Key, position: Point, paths: Vec<Path>) {
        self.pads
            .entry(key)
            .or_default()
            .entry(position)
            .or_default()
            .extend(paths);
    }
    pub(super) fn end(&mut self, key: Key, position: Point, width: PositiveLength) {
        self.ends
            .entry(key)
            .or_default()
            .entry(position)
            .and_modify(|w| *w = (*w).max(width))
            .or_insert(width);
    }
    pub(super) fn edge(&mut self, a: TraceAnchor, b: TraceAnchor) {
        self.edges.push((a, b));
    }

    pub(super) fn connect(mut self, copper: &mut Copper, width: PositiveLength) -> Result<usize> {
        let tolerance = PositiveLength::new(Length::new(500))?;
        let mut sets = UnionFind::new_empty();
        let mut ids = HashMap::new();
        for (a, b) in self.edges {
            let a = *ids.entry(a).or_insert_with(|| sets.new_set());
            let b = *ids.entry(b).or_insert_with(|| sets.new_set());
            sets.union(a, b);
        }
        let mut links = vec![];
        for (&key, anchors) in &copper.anchors {
            // Net 0 has no declared electrical connectivity.
            if key.0.is_none() {
                continue;
            }
            let mut candidates = Vec::new();
            let mut sites = vec![];
            let mut pads = self.pads.remove(&key).unwrap_or_default();
            let ends = self.ends.remove(&key).unwrap_or_default();
            for (&position, &anchor) in anchors {
                let mut shapes = pads.remove(&position).unwrap_or_default();
                if let Some(&size) = ends.get(&position) {
                    shapes.push(Path::circle(size).translated(position));
                }
                let paths: ClipperPaths = shapes
                    .iter()
                    .map(|p| path_to_clipper(p, tolerance))
                    .collect();
                let mut points = paths.iter().flatten();
                let Some(first) = points.next() else { continue };
                let (mut left, mut right, mut bottom, mut top) =
                    (first.x, first.x, first.y, first.y);
                for p in points {
                    left = left.min(p.x);
                    right = right.max(p.x);
                    bottom = bottom.min(p.y);
                    top = top.max(p.y);
                }
                let node = *ids.entry(anchor).or_insert_with(|| sets.new_set());
                sites.push(Site {
                    position,
                    anchor,
                    node,
                    paths,
                    left,
                    right,
                    bottom,
                    top,
                });
            }
            sites.sort_by_key(|s| s.left);
            for (i, a) in sites.iter().enumerate() {
                for b in sites[i + 1..].iter().take_while(|b| b.left < a.right) {
                    if a.bottom < b.top && b.bottom < a.top && !sets.equiv(a.node, b.node) {
                        candidates.push(((a.position - b.position).length(), a, b));
                    }
                }
            }
            candidates.sort_by_key(|v| v.0);
            for (_, a, b) in candidates {
                if sets.equiv(a.node, b.node) {
                    continue;
                }
                // A perpendicular landing on a pad edge can be fully
                // covered even when a diagonal end would nick a corner.
                let turns = [
                    Point::new(a.position.x, b.position.y),
                    Point::new(b.position.x, a.position.y),
                ];
                let choices = std::iter::once(None).chain(
                    turns
                        .into_iter()
                        .filter(|p| {
                            *p != a.position && *p != b.position && !anchors.contains_key(p)
                        })
                        .map(Some),
                );
                for turn in choices {
                    if covered(a, b, turn, &ends, width, tolerance)? {
                        sets.union(a.node, b.node);
                        links.push((key, a.anchor, b.anchor, turn));
                        break;
                    }
                }
            }
        }
        let count = links.len();
        for (key, a, b, turn) in links {
            if let Some(pos) = turn {
                let junction = copper.anchor(key, pos);
                copper.line(key, a, junction, width);
                copper.line(key, junction, b, width);
            } else {
                copper.line(key, a, b, width);
            }
        }
        Ok(count)
    }
}

// Prove the rectangular body and end disks separately. A disk already
// on a trace end or via is exact, regardless of curve discretization.
fn covered(
    a: &Site,
    b: &Site,
    turn: Option<Point>,
    ends: &BTreeMap<Point, PositiveLength>,
    width: PositiveLength,
    tolerance: PositiveLength,
) -> Result<bool> {
    let mut remainder = vec![];
    let mut previous = None;
    for p in [Some(a.position), turn, Some(b.position)]
        .into_iter()
        .flatten()
    {
        if let Some(prior) = previous {
            let outline = Path::obround_line(prior, p, width);
            let body = Path::new(
                outline
                    .vertices()
                    .iter()
                    .map(|v| Vertex::at(v.pos))
                    .collect(),
            );
            remainder.push(path_to_clipper(&body, tolerance));
        }
        if ends.get(&p).is_none_or(|s| *s < width) {
            remainder.push(path_to_clipper(
                &Path::circle(width).translated(p),
                tolerance,
            ));
        }
        previous = Some(p);
    }
    subtract(&mut remainder, &a.paths, NonZero, NonZero)?;
    subtract(&mut remainder, &b.paths, NonZero, NonZero)?;
    Ok(remainder.is_empty())
}
