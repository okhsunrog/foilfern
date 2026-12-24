//! The copper of a net as a grid of cells, joined to their eight neighbors
//! with weights which add up to the length of a cut in any direction.

use std::collections::{BTreeMap, BTreeSet};

use clipper::IntPoint;

use super::cut::{Edge, Network};
use super::{Barrel, Copper, CopperWidth, WIDEST_MM};
use crate::project::ComponentInstanceId;
use crate::types::Layer;
use crate::utils::clipper_helpers::ClipperPaths;

/// A plated hole carries about as much as a trace of twice its diameter,
/// with 25 µm of copper in the hole and 35 µm on the board.
const BARREL: f64 = 2.;
/// Weight of the edges to the side and across, as parts of the pitch. A
/// straight or diagonal cut costs its length within some percent.
const BESIDE: f64 = 0.414;
const ACROSS: f64 = 0.293;
/// Costs more than any cut that matters.
const SOLID: u32 = 1_000_000_000;
const EMPTY: u32 = u32::MAX;

struct Grid {
    low: [f64; 2],
    pitch: f64,
    columns: usize,
    rows: usize,
}

/// The copper of a net as a network.
pub(super) struct Raster {
    network: Network,
    /// Where each node is.
    places: Vec<(Layer, [f64; 2])>,
    /// The nodes in the pads of each part.
    parts: BTreeMap<ComponentInstanceId, Vec<u32>>,
    /// Nodes from here on belong to plated holes.
    holes: u32,
    pitch: f64,
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    libm::hypot(a[0] - b[0], a[1] - b[1])
}

impl Grid {
    /// Covers the copper on all layers. `None` without any.
    fn over<'a>(
        sheets: impl Iterator<Item = &'a ClipperPaths> + Clone,
        pitch: f64,
    ) -> Option<Self> {
        let range = |of: fn(&IntPoint) -> i64| {
            let values = sheets.clone().flatten().flatten().map(of);
            let (low, high) = (values.clone().min()?, values.max()?);
            Some((
                low as f64,
                ((high - low) as f64 / pitch).ceil() as usize + 1,
            ))
        };
        let (left, columns) = range(|p| p.x)?;
        let (bottom, rows) = range(|p| p.y)?;
        Some(Self {
            low: [left, bottom],
            pitch,
            columns,
            rows,
        })
    }

    /// Calls `mark` for each cell with its center in the region.
    fn fill(&self, region: &ClipperPaths, mut mark: impl FnMut(usize)) {
        let mut crossings = vec![Vec::new(); self.rows];
        let row = |y: f64| (y - self.low[1]) / self.pitch - 0.5;
        for path in region {
            for (i, a) in path.iter().enumerate() {
                let b = &path[(i + 1) % path.len()];
                let (a, b) = if a.y <= b.y { (a, b) } else { (b, a) };
                let ([ax, ay], [bx, by]) =
                    ([a.x, a.y].map(|v| v as f64), [b.x, b.y].map(|v| v as f64));
                let first = row(ay).ceil().max(0.) as usize;
                let last = row(by).ceil().clamp(0., self.rows as f64) as usize;
                for (j, line) in crossings.iter_mut().enumerate().take(last).skip(first) {
                    let y = self.low[1] + (j as f64 + 0.5) * self.pitch;
                    line.push(ax + (bx - ax) * (y - ay) / (by - ay));
                }
            }
        }
        for (j, line) in crossings.iter_mut().enumerate() {
            line.sort_by(f64::total_cmp);
            for ends in line.as_chunks::<2>().0 {
                let column = |x: f64| ((x - self.low[0]) / self.pitch - 0.5).ceil();
                let first = column(ends[0]).max(0.) as usize;
                let last = column(ends[1]).clamp(0., self.columns as f64) as usize;
                (first..last).for_each(|i| mark(j * self.columns + i));
            }
        }
    }

    fn center(&self, cell: usize) -> [f64; 2] {
        let at = [cell % self.columns, cell / self.columns];
        [0, 1].map(|i| self.low[i] + (at[i] as f64 + 0.5) * self.pitch)
    }

    /// Joins the cells of a layer with their neighbors.
    fn join_neighbors(&self, index: &[u32], edges: &mut Vec<Edge>) {
        let beside = (self.pitch * BESIDE) as u32;
        let across = (self.pitch * ACROSS) as u32;
        let columns = self.columns;
        for (cell, &node) in index.iter().enumerate().filter(|(_, n)| **n != EMPTY) {
            let (right, left) = (cell % columns + 1 < columns, cell % columns > 0);
            let up = cell + columns;
            for (near, other, capacity) in [
                (right, cell + 1, beside),
                (true, up, beside),
                (right, up + 1, across),
                (left, up - 1, across),
            ] {
                let other = index.get(other).copied().unwrap_or(EMPTY);
                if near && other != EMPTY {
                    edges.push(Edge {
                        ends: [node, other],
                        capacity,
                    });
                }
            }
        }
    }

    /// Joins the copper around a plated hole on all layers.
    fn join_layers(
        &self,
        barrel: &Barrel,
        cells: &BTreeMap<Layer, Vec<u32>>,
        places: &mut Vec<(Layer, [f64; 2])>,
        edges: &mut Vec<Edge>,
    ) {
        let at = [barrel.at.x, barrel.at.y].map(|v| v.to_nm() as f64);
        let reach = barrel.reach.max(barrel.drill / 2. + self.pitch);
        let range = |axis: usize, count: usize| {
            let cell = |v: f64| ((v - self.low[axis]) / self.pitch).clamp(0., count as f64);
            cell(at[axis] - reach) as usize..cell(at[axis] + reach).ceil() as usize
        };
        let mut above = None;
        let mut order: Vec<_> = cells.iter().collect();
        order.sort_by_key(|(layer, _)| layer.copper_number());
        for (layer, index) in order {
            let mut around = Vec::new();
            for row in range(1, self.rows) {
                for column in range(0, self.columns) {
                    let cell = row * self.columns + column;
                    if index[cell] != EMPTY && distance(self.center(cell), at) <= reach {
                        around.push(index[cell]);
                    }
                }
            }
            if around.is_empty() {
                continue;
            }
            let node = places.len() as u32;
            places.push((*layer, at));
            edges.extend(around.into_iter().map(|cell| Edge {
                ends: [node, cell],
                capacity: SOLID,
            }));
            if let Some(above) = above.replace(node) {
                edges.push(Edge {
                    ends: [above, node],
                    capacity: (barrel.drill * BARREL) as u32,
                });
            }
        }
    }
}

impl Raster {
    pub fn new(copper: &Copper, pitch: f64) -> Option<Self> {
        let grid = Grid::over(copper.sheets.values(), pitch)?;
        let mut places = Vec::new();
        let mut edges = Vec::new();
        let mut cells = BTreeMap::new();
        for (&layer, sheet) in &copper.sheets {
            let mut index = vec![EMPTY; grid.columns * grid.rows];
            grid.fill(sheet, |cell| {
                if index[cell] == EMPTY {
                    index[cell] = places.len() as u32;
                    places.push((layer, grid.center(cell)));
                }
            });
            grid.join_neighbors(&index, &mut edges);
            cells.insert(layer, index);
        }
        let holes = places.len() as u32;
        for barrel in &copper.barrels {
            grid.join_layers(barrel, &cells, &mut places, &mut edges);
        }
        let mut parts = BTreeMap::<_, Vec<u32>>::new();
        for (part, pad) in &copper.pads {
            let nodes = parts.entry(*part).or_default();
            for (layer, paths) in pad {
                let index = &cells[layer];
                grid.fill(paths, |cell| {
                    nodes.extend((index[cell] != EMPTY).then_some(index[cell]));
                });
            }
        }
        Some(Self {
            network: Network::new(places.len(), edges),
            places,
            parts,
            holes,
            pitch,
        })
    }

    /// Widths of the copper from each part `to` the nearest of the parts
    /// `near`. Parts with one pad and enough copper become one of these: no
    /// cut that matters comes between them, so ways of others can end there.
    /// With more pads one of them could be apart.
    pub fn widths(
        &self,
        copper: &Copper,
        near: &mut Vec<ComponentInstanceId>,
        to: &[ComponentInstanceId],
    ) -> BTreeMap<ComponentInstanceId, CopperWidth> {
        let mut reached = vec![false; self.places.len()];
        let mut join = |part: &ComponentInstanceId| {
            for node in self.parts.get(part).into_iter().flatten() {
                reached[*node as usize] = true;
            }
        };
        near.iter().for_each(&mut join);
        let limit = (WIDEST_MM * 1e6) as u64;
        let mut widths = BTreeMap::new();
        for id in to {
            let Some(nodes) = self.parts.get(id) else {
                continue;
            };
            let width = match self.network.cut(nodes, &reached, limit) {
                Some((cost, cut)) => self.describe(cost, &cut),
                None => {
                    if copper.parts.get(id).is_some_and(|part| part.pads == 1) {
                        near.push(*id);
                        for node in nodes {
                            reached[*node as usize] = true;
                        }
                    }
                    CopperWidth {
                        width_mm: WIDEST_MM,
                        at_mm: None,
                        layers: BTreeSet::new(),
                    }
                }
            };
            widths.insert(*id, width);
        }
        widths
    }

    /// Width, place and layers of a cut. The weights round the ends of thin
    /// copper off, so its pieces are measured from end to end.
    fn describe(&self, cost: u64, cut: &[Edge]) -> CopperWidth {
        let mut pieces: Vec<(Layer, Vec<[f64; 2]>)> = Vec::new();
        let mut width = 0.;
        let mut widest: Option<(f64, [f64; 2])> = None;
        let mut layers = BTreeSet::new();
        let mut keep = |size: f64, at: [f64; 2]| {
            if widest.is_none_or(|(old, _)| size > old) {
                widest = Some((size, at));
            }
        };
        for edge in cut {
            let [(layer, a), (below, b)] = edge.ends.map(|node| self.places[node as usize]);
            if edge.ends.iter().any(|node| *node >= self.holes) {
                width += f64::from(edge.capacity);
                layers.extend([layer, below]);
                keep(f64::from(edge.capacity), a);
                continue;
            }
            layers.insert(layer);
            let middle = [0, 1].map(|i| (a[i] + b[i]) / 2.);
            let near = |piece: &(Layer, Vec<[f64; 2]>)| {
                let close = |p: &[f64; 2]| distance(*p, middle) < 1.6 * self.pitch;
                piece.0 == layer && piece.1.iter().rev().any(close)
            };
            // An edge can join pieces which were apart so far.
            let (joined, rest): (Vec<_>, Vec<_>) = pieces.into_iter().partition(near);
            pieces = rest;
            let mut points: Vec<_> = joined.into_iter().flat_map(|(_, points)| points).collect();
            points.push(middle);
            pieces.push((layer, points));
        }
        for (_, points) in &pieces {
            // The two ends of a piece: the farthest point from any, and the
            // farthest from that.
            let far = |from: [f64; 2]| {
                let by = |a: &&[f64; 2], b: &&[f64; 2]| {
                    distance(from, **a).total_cmp(&distance(from, **b))
                };
                points.iter().max_by(by).copied().unwrap_or(from)
            };
            let a = far(points[0]);
            let b = far(a);
            let size = distance(a, b) + self.pitch;
            width += size;
            keep(size, [0, 1].map(|i| (a[i] + b[i]) / 2.));
        }
        // A bent cut is longer than the distance of its ends.
        let width = width.max(cost as f64).min(1.3 * cost as f64);
        CopperWidth {
            width_mm: ((width / 1e4).round() / 100.).min(WIDEST_MM),
            at_mm: widest.map(|(_, at)| (at[0] / 1e6, at[1] / 1e6)),
            layers,
        }
    }
}
