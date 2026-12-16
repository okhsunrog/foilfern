//! Refine generated differential-pair leads between fixed anchors.
//! No upstream counterpart. Reuse the router's exact obstacles and
//! measure actual overlapping centerlines at the requested edge gap.

mod balance;

use foilfern_core::types::{Layer, Point, PositiveLength};

use super::{P, Router, Run, merge_collinear};
use crate::geometry::{segment_segment_distance, segments_intersect};
use crate::{NetId, PairPreference, Result, RoutingProblem};

/// A uniform, unbranched path. The caller retains the original objects
/// and revalidates the proposed replacements on the filled board.
#[derive(Clone, Debug)]
pub struct PairPath {
    pub net: NetId,
    pub layer: Layer,
    pub width: PositiveLength,
    pub points: Vec<Point>,
    pub editable: bool,
    /// The path lies on the main point-to-point connection, if known.
    pub section: bool,
    /// Whether the first/last anchor is a via on that section.
    pub vias: [bool; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PairMeasure {
    pub lengths_nm: [i64; 2],
    pub section_nm: [i64; 2],
    /// Sum of disjoint projections at the requested pitch. Neither lane
    /// gets credit for a long line crossing the other at a shallow angle.
    pub parallel_nm: i64,
}

pub struct PairRefinement {
    pub before: PairMeasure,
    pub after: PairMeasure,
    /// Input path index, followed by its replacement (including both ends).
    pub replacements: Vec<(usize, Vec<Point>)>,
}

#[derive(Clone)]
struct Path {
    lane: usize,
    layer: usize,
    width: PositiveLength,
    points: Vec<P>,
    editable: bool,
    section: bool,
    vias: [bool; 2],
}

fn path_length(points: &[P]) -> i64 {
    points
        .windows(2)
        .map(|p| (p[1].to_point() - p[0].to_point()).length().to_nm())
        .fold(0, i64::saturating_add)
}

fn projections(path: &Path, paths: &[Path], gap: i64) -> i64 {
    let mut total = 0_i64;
    let mut intervals = vec![];
    for w in path.points.windows(2) {
        let (a, b) = (w[0], w[1]);
        if !super::is_octilinear(a, b) || a == b {
            continue;
        }
        let (dx, dy) = ((b.x - a.x).signum(), (b.y - a.y).signum());
        let dot = |p: P| dx * (p.x - a.x) + dy * (p.y - a.y);
        let normal = |p: P| dx * (p.y - a.y) - dy * (p.x - a.x);
        let span = dot(b);
        let scale = if dx != 0 && dy != 0 {
            std::f64::consts::SQRT_2
        } else {
            1.
        };
        intervals.clear();
        for other in paths
            .iter()
            .filter(|p| p.lane != path.lane && p.layer == path.layer)
        {
            let pitch = gap as f64 + (path.width.to_nm() as f64 + other.width.to_nm() as f64) / 2.;
            for v in other.points.windows(2) {
                let offset = normal(v[0]);
                if offset != normal(v[1]) || (offset.abs() as f64 / scale - pitch).abs() > 1.0 {
                    continue;
                }
                let (u, v) = (dot(v[0]), dot(v[1]));
                let lo = u.min(v).max(0);
                let hi = u.max(v).min(span);
                if hi > lo {
                    intervals.push((lo, hi));
                }
            }
        }
        intervals.sort_unstable();
        let mut end = 0;
        for &(lo, hi) in &intervals {
            if hi > end {
                total = total.saturating_add(((hi - lo.max(end)) as f64 / scale).round() as i64);
                end = hi;
            }
        }
    }
    total
}

/// Recompute geometric evidence from a changed pair without building
/// a search grid. Each trace must occur in exactly one input path.
pub fn measure_pair(
    pair: PairPreference,
    paths: impl IntoIterator<Item = PairPath>,
) -> Option<PairMeasure> {
    let mut geometry = vec![];
    for p in paths {
        let lane = pair.nets.iter().position(|&n| n == p.net)?;
        if p.points.len() < 2 || !p.layer.is_copper() {
            return None;
        }
        geometry.push(Path {
            lane,
            layer: p.layer.copper_number(),
            width: p.width,
            points: p.points.into_iter().map(P::from).collect(),
            editable: false,
            section: p.section,
            vias: p.vias,
        });
    }
    Some(measure(&geometry, pair.gap.to_nm()))
}

fn measure(paths: &[Path], gap: i64) -> PairMeasure {
    let mut m = PairMeasure::default();
    let mut parallel = [0_i64; 2];
    for p in paths {
        let len = path_length(&p.points);
        m.lengths_nm[p.lane] = m.lengths_nm[p.lane].saturating_add(len);
        if p.section {
            m.section_nm[p.lane] = m.section_nm[p.lane].saturating_add(len);
        }
        parallel[p.lane] = parallel[p.lane].saturating_add(projections(p, paths, gap));
    }
    m.parallel_nm = parallel[0].min(parallel[1]);
    m
}

struct Context<'a, 'p> {
    router: &'a Router<'p>,
    nets: [u32; 2],
    gap: i64,
}

impl Context<'_, '_> {
    /// The existing index checks all foreign nets, outlines and holes.
    /// Check other paths too, since an earlier refinement can move a
    /// neighboring lead without changing the original index.
    fn clear(&self, paths: &[Path], index: usize, trial: &Path) -> bool {
        let net = self.nets[trial.lane];
        let half = trial.width.to_nm() / 2 + trial.width.to_nm() % 2;
        for w in trial.points.windows(2) {
            if w[0] == w[1]
                || !self
                    .router
                    .check_segment_strict(w[0], w[1], trial.layer, net, half)
            {
                return false;
            }
            for (i, p) in paths.iter().enumerate() {
                if i == index || p.layer != trial.layer {
                    continue;
                }
                let radius = (p.width.to_nm() + trial.width.to_nm()) as f64 / 2.;
                for v in p.points.windows(2) {
                    if trial.lane == p.lane && (w.contains(&v[0]) || w.contains(&v[1])) {
                        continue;
                    }
                    // Don't short a same-net fold or introduce another
                    // branch against an existing same-net track.
                    let keep = if p.lane == trial.lane {
                        radius
                    } else {
                        radius
                            + self
                                .router
                                .items
                                .clearance(net)
                                .max(self.router.items.clearance(self.nets[p.lane]))
                    };
                    if segment_segment_distance(w[0], w[1], v[0], v[1]) < keep {
                        return false;
                    }
                }
            }
        }
        for (i, a) in trial.points.windows(2).enumerate() {
            if trial
                .points
                .windows(2)
                .skip(i + 2)
                .any(|b| segments_intersect(a[0], a[1], b[0], b[1]))
            {
                return false;
            }
        }
        let run = Run {
            width: trial.width,
            layer: trial.layer,
            points: trial.points.clone(),
        };
        !self
            .router
            .vacant_masks
            .iter()
            .any(|w| self.router.exposes(w, std::slice::from_ref(&run), &[]))
    }

    /// Keep a straight approach at each anchor and align the long
    /// central stretch with a corresponding axial run of the other lane.
    fn fit_lead(&self, paths: &[Path], index: usize) -> Option<Path> {
        let path = &paths[index];
        let (a, b) = (*path.points.first()?, *path.points.last()?);
        let vertical = (b.y - a.y).abs() > (b.x - a.x).abs();
        let map = |p: P| if vertical { P::new(p.y, p.x) } else { p };
        let (a, b) = (map(a), map(b));
        let span = (b.x - a.x).abs();
        let step = path.width.to_nm();
        if span < 4 * step || (b.y - a.y).abs() * 2 > span {
            return None;
        }
        let sign = (b.x - a.x).signum();
        let old = path_length(&path.points);
        let shared = projections(path, paths, self.gap);
        let mut offsets = std::collections::BTreeSet::new();
        for other in paths
            .iter()
            .filter(|p| p.lane != path.lane && p.layer == path.layer)
        {
            let pitch = self.gap + (step + other.width.to_nm() + 1) / 2;
            for w in other.points.windows(2) {
                let (p, q) = (map(w[0]), map(w[1]));
                let overlap = p.x.max(q.x).min(a.x.max(b.x)) - p.x.min(q.x).max(a.x.min(b.x));
                if p.y == q.y && overlap > step * 2 {
                    offsets.extend([p.y - pitch, p.y + pitch]);
                }
            }
        }
        let mut best = None;
        for y in offsets {
            let (left, right) = ((y - a.y).abs(), (y - b.y).abs());
            if left + right > span / 2 {
                continue;
            }
            for i in 0..=8 {
                for j in 0..=8 {
                    if (i > 0 && left == 0) || (j > 0 && right == 0) {
                        continue;
                    }
                    let (u, v) = (a.x + sign * i * step / 2, b.x - sign * j * step / 2);
                    if sign * (v - u) < left + right + step {
                        continue;
                    }
                    let mut points = [
                        a,
                        P::new(u, a.y),
                        P::new(u + sign * left, y),
                        P::new(v - sign * right, y),
                        P::new(v, b.y),
                        b,
                    ]
                    .map(map)
                    .to_vec();
                    merge_collinear(&mut points);
                    let length = path_length(&points);
                    if length > old + step / 2 {
                        continue;
                    }
                    let trial = Path {
                        points,
                        ..path.clone()
                    };
                    let gain = projections(&trial, paths, self.gap) - shared;
                    if gain < step * 2 {
                        continue;
                    }
                    let cost = length + step * (trial.points.len() as i64) / 4 - gain;
                    if best.as_ref().is_none_or(|(c, _)| cost < *c)
                        && self.clear(paths, index, &trial)
                    {
                        best = Some((cost, trial));
                    }
                }
            }
        }
        best.map(|(_, p)| p)
    }
}

/// Refine only paths the caller marks as generated. Do not change pads,
/// via rows, fixed traces or branches, even transiently.
pub fn refine_pair(
    problem: &RoutingProblem,
    pair: PairPreference,
    input: &[PairPath],
    stop: impl Fn() -> bool,
) -> Result<Option<PairRefinement>> {
    if problem.region.is_some()
        || pair
            .nets
            .iter()
            .any(|n| problem.net_regions.contains_key(n))
        || input.len() > 64
        || input.iter().map(|p| p.points.len()).sum::<usize>() > 512
        || stop()
    {
        return Ok(None);
    }
    let router = Router::new(problem)?;
    let [Some(a), Some(b)] = pair.nets.map(|n| router.nets.binary_search(&n).ok()) else {
        return Ok(None);
    };
    if a == b {
        return Ok(None);
    }
    let ctx = Context {
        router: &router,
        nets: [a as u32, b as u32],
        gap: pair.gap.to_nm(),
    };
    let mut paths = Vec::with_capacity(input.len());
    for path in input {
        let Some(lane) = pair.nets.iter().position(|&n| n == path.net) else {
            return Ok(None);
        };
        let Some(layer) = router
            .routing
            .iter()
            .position(|&l| problem.copper_layers[l] == path.layer)
        else {
            return Ok(None);
        };
        if path.points.len() < 2 || !router.layer_allowed(ctx.nets[lane], layer) {
            return Ok(None);
        }
        paths.push(Path {
            lane,
            layer,
            width: path.width,
            points: path.points.iter().map(|&p| p.into()).collect(),
            editable: path.editable,
            section: path.section,
            vias: path.vias,
        });
    }
    let before = measure(&paths, ctx.gap);
    for i in 0..paths.len() {
        if stop() {
            return Ok(None);
        }
        if paths[i].editable
            && paths[i].vias != [true; 2]
            && let Some(trial) = ctx.fit_lead(&paths, i)
        {
            paths[i] = trial;
        }
    }
    let aligned = measure(&paths, ctx.gap);
    ctx.balance(&mut paths, aligned, &stop);
    let after = measure(&paths, ctx.gap);
    let improved = after.lengths_nm[0].abs_diff(after.lengths_nm[1])
        < before.lengths_nm[0].abs_diff(before.lengths_nm[1]);
    if stop()
        || after.parallel_nm < before.parallel_nm
        || (!improved && after.parallel_nm == before.parallel_nm)
        || after.lengths_nm[0].abs_diff(after.lengths_nm[1])
            > before.lengths_nm[0].abs_diff(before.lengths_nm[1]) + pair.gap.to_nm() as u64
    {
        return Ok(None);
    }
    let replacements = paths
        .into_iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let points: Vec<_> = p.points.into_iter().map(P::to_point).collect();
            (points != input[i].points).then_some((i, points))
        })
        .collect();
    Ok(Some(PairRefinement {
        before,
        after,
        replacements,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LayerScope, RoutingRules, Shape, Terminal};
    use foilfern_core::types::{Length, Uuid};
    fn width(nm: i64) -> PositiveLength {
        PositiveLength::new(Length::new(nm)).unwrap()
    }

    fn sample() -> (RoutingProblem, PairPreference, [PairPath; 2]) {
        let p = Point::from_nm;
        let layer = Layer::TOP_COPPER;
        let mut problem = RoutingProblem::new(
            vec![vec![
                p(0, 0),
                p(8_000_000, 0),
                p(8_000_000, 8_000_000),
                p(0, 8_000_000),
            ]],
            vec![layer],
            RoutingRules {
                clearance: Length::new(150_000),
                trace_width: width(200_000),
                ..Default::default()
            },
        );
        let pair = PairPreference {
            nets: [Uuid::new_random(), Uuid::new_random()],
            gap: width(250_000),
        };
        let paths = [0, 1].map(|lane| {
            let net = pair.nets[lane];
            let points = if lane == 0 {
                vec![p(2_000_000, 2_000_000), p(6_000_000, 2_000_000)]
            } else {
                vec![
                    p(2_000_000, 2_800_000),
                    p(5_650_000, 2_800_000),
                    p(6_000_000, 2_450_000),
                ]
            };
            for &position in [points.first().unwrap(), points.last().unwrap()] {
                problem.add_terminal(Terminal {
                    net,
                    position,
                    layers: LayerScope::All,
                    shape: Shape::Circle {
                        center: position,
                        diameter: width(250_000),
                    },
                    clearance: None,
                });
            }
            PairPath {
                net,
                layer,
                width: width(200_000),
                points,
                editable: lane == 1,
                section: false,
                vias: [false; 2],
            }
        });
        (problem, pair, paths)
    }

    #[test]
    fn aligns_a_generated_lead_without_moving_either_anchor_or_extending_it() {
        let (p, pair, mut paths) = sample();
        let change = refine_pair(&p, pair, &paths, || false).unwrap().unwrap();
        assert_eq!(change.before.parallel_nm, 0);
        assert!(change.after.parallel_nm > 3_000_000);
        assert_eq!(change.before.lengths_nm, change.after.lengths_nm);
        assert_eq!(change.replacements.len(), 1);
        let (index, proposed) = &change.replacements[0];
        assert_eq!(*index, 1);
        assert_eq!(proposed.first(), paths[1].points.first());
        assert_eq!(proposed.last(), paths[1].points.last());
        assert!(refine_pair(&p, pair, &paths, || true).unwrap().is_none());
        paths[1].editable = false;
        assert!(refine_pair(&p, pair, &paths, || false).unwrap().is_none());
    }
    #[test]
    fn a_keepout_or_an_unrelated_layer_cannot_supply_a_parallel_lead() {
        let (mut p, pair, mut paths) = sample();
        p.add_obstacle(crate::Obstacle::keepout(
            Shape::Circle {
                center: Point::from_nm(4_000_000, 2_450_000),
                diameter: width(100_000),
            },
            LayerScope::All,
        ));
        assert!(refine_pair(&p, pair, &paths, || false).unwrap().is_none());
        p.obstacles.clear();
        p.copper_layers.push(Layer::BOT_COPPER);
        paths[1].layer = Layer::BOT_COPPER;
        assert!(refine_pair(&p, pair, &paths, || false).unwrap().is_none());
    }

    #[test]
    fn one_free_via_lead_can_balance_a_path_without_moving_its_ends() {
        let (p, pair, mut paths) = sample();
        paths[0].points = vec![
            Point::from_nm(1_400_000, 2_000_000),
            Point::from_nm(6_000_000, 2_000_000),
        ];
        paths[1].points = vec![
            Point::from_nm(2_000_000, 3_500_000),
            Point::from_nm(6_000_000, 3_500_000),
        ];
        for path in &mut paths {
            path.section = true;
            path.vias = [true; 2];
        }
        let plan = refine_pair(&p, pair, &paths, || false).unwrap().unwrap();
        assert_eq!(plan.before.section_nm, [4_600_000, 4_000_000]);
        assert!(plan.after.section_nm[0].abs_diff(plan.after.section_nm[1]) <= 6);
        assert_eq!(plan.replacements.len(), 1);
        let (index, proposed) = &plan.replacements[0];
        assert_eq!(*index, 1);
        assert_eq!(proposed.first(), paths[1].points.first());
        assert_eq!(proposed.last(), paths[1].points.last());
        paths[1].section = false;
        assert!(refine_pair(&p, pair, &paths, || false).unwrap().is_none());
    }

    #[test]
    fn overlapping_projections_are_merged_and_crossings_give_no_credit() {
        let path = |lane, ax, ay, bx, by| Path {
            lane,
            layer: 0,
            width: width(200_000),
            points: vec![P::new(ax, ay), P::new(bx, by)],
            editable: false,
            section: false,
            vias: [false; 2],
        };
        let lane = path(1, 0, 0, 5_000_000, 0);
        let neighbors = [
            path(0, -1_000_000, 450_000, 2_500_000, 450_000),
            path(0, 4_000_000, 450_000, 1_000_000, 450_000),
            path(0, 4_000_000, 450_000, 5_000_000, -550_000),
        ];
        assert_eq!(projections(&lane, &neighbors, 250_000), 4_000_000);
    }
}
