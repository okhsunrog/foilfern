//! Solder between the pads and the bodies on them. A joint is the surface of
//! a liquid over its pad: it hangs between the metal that stands on the pad
//! and the edge of the copper, and is hollow because there is little of it.
//! The body itself tells where its lead is and how high solder can climb, so
//! every kind of lead gets its own joint.
use crate::{Finish, MeshPart, SurfaceRole, mesh::DARK};
use bevy::math::{Vec2, Vec3};
use foilfern_core::{
    geometry::Path,
    project::board::{BoardPhysicalGeometry, PhysicalPad},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    f32::consts::PI,
};

const COLOR: [f32; 4] = [0.77, 0.78, 0.79, 1.];
/// Joints start on the copper, below mask and paste.
const COPPER: f32 = 0.009;
/// Solder on a pad far away from the lead, and how wide it rises at the edge.
const FILM: f32 = 0.045;
const RIM: f32 = 0.1;
/// Models float or sink a bit. Within this distance they stand on the board.
const CONTACT: std::ops::RangeInclusive<f32> = -0.3..=0.25;
/// Metal this close above the lowest point of a body lies on the pad.
const SOLE: f32 = 0.08;
/// Solder does not climb higher than this on a lead or terminal, nor on a pin.
const CLIMB: f32 = 0.4;
const CONE: f32 = 1.2;
/// Nothing above this height matters for a joint.
const REACH: f32 = 4.;

/// A triangle of a body. Z is the height above a side of the board.
struct Facet {
    part: usize,
    points: [Vec3; 3],
    low: Vec2,
    high: Vec2,
}

impl Facet {
    fn new(part: usize, points: [Vec3; 3]) -> Self {
        let [a, b, c] = points.map(Vec3::truncate);
        Self {
            part,
            points,
            low: a.min(b).min(c),
            high: a.max(b).max(c),
        }
    }
    fn near(&self, [low, high]: [Vec2; 2]) -> bool {
        self.low.cmple(high).all() && self.high.cmpge(low).all()
    }
    /// The same triangle turned by `frame`.
    fn turned(&self, frame: Vec2) -> Self {
        let turn = |p: Vec3| frame.rotate(p.truncate()).extend(p.z);
        Self::new(self.part, self.points.map(turn))
    }
    /// The height above `p`, if the triangle is there.
    fn height(&self, p: Vec2) -> Option<f32> {
        let [a, b, c] = self.points.map(Vec3::truncate);
        let area = (b - a).perp_dot(c - a);
        if area.abs() < 1e-7 {
            return None;
        }
        let v = (p - a).perp_dot(c - a) / area;
        let w = (b - a).perp_dot(p - a) / area;
        let u = 1. - v - w;
        let [a, b, c] = self.points.map(|p| p.z);
        (u.min(v).min(w) >= -1e-4).then_some(u * a + v * b + w * c)
    }
}

/// The heights of a body above a point.
#[derive(Clone, Copy)]
struct Column {
    low: f32,
    high: f32,
}
const EMPTY: Column = Column {
    low: f32::INFINITY,
    high: f32::NEG_INFINITY,
};

/// A pad on one side of the board, sampled on a grid along its longest edge.
struct Site {
    /// The turn from the board to the grid.
    frame: Vec2,
    /// The smallest rectangle around the pad on the board.
    bounds: [Vec2; 2],
    holes: Vec<(Vec<Vec2>, f32)>,
    origin: Vec2,
    step: Vec2,
    columns: usize,
    rows: usize,
    /// Distance to the edge of the copper, negative outside.
    edge: Vec<f32>,
}

fn points(path: &Path) -> Vec<Vec2> {
    path.flattened_arcs(BoardPhysicalGeometry::arc_tolerance())
        .vertices()
        .iter()
        .map(|v| Vec2::new(v.pos.x.to_mm() as f32, v.pos.y.to_mm() as f32))
        .collect()
}

/// The turn which undoes `turn`.
fn back(turn: Vec2) -> Vec2 {
    Vec2::new(turn.x, -turn.y)
}

fn bounds(points: impl Iterator<Item = Vec2>) -> Option<[Vec2; 2]> {
    let pairs = points.map(|p| [p, p]);
    pairs.reduce(|[a, b], [c, d]| [a.min(c), b.max(d)])
}

fn to_segment(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let along = b - a;
    let share = (p - a).dot(along) / along.length_squared().max(1e-12);
    p.distance(a + along * share.clamp(0., 1.))
}

/// Distance to a closed outline, negative outside.
fn depth(p: Vec2, outline: &[Vec2]) -> f32 {
    let mut distance = f32::INFINITY;
    let mut inside = false;
    for (a, b) in outline.iter().zip(outline.iter().cycle().skip(1)) {
        distance = distance.min(to_segment(p, *a, *b));
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
    }
    // The grid runs along straight edges. Rounding must not break them up.
    if distance < 1e-4 {
        0.
    } else if inside {
        distance
    } else {
        -distance
    }
}

impl Site {
    fn new(pad: &PhysicalPad, side: usize) -> Option<Self> {
        let outlines: Vec<_> = pad.copper[side].iter().map(points).collect();
        let around = bounds(outlines.iter().flatten().copied())?;
        let edges = outlines
            .iter()
            .flat_map(|o| o.windows(2))
            .map(|w| w[1] - w[0]);
        let longest = edges.max_by(|a, b| a.length_squared().total_cmp(&b.length_squared()))?;
        let mut frame = back(longest.normalize_or(Vec2::X));
        if frame.x.abs().min(frame.y.abs()) < 1e-4 {
            frame = Vec2::X;
        }
        let turned = |points: Vec<Vec2>| -> Vec<Vec2> {
            points.into_iter().map(|p| frame.rotate(p)).collect()
        };
        let outlines: Vec<_> = outlines.into_iter().map(turned).collect();
        let [low, high] = bounds(outlines.iter().flatten().copied())?;
        let size = high - low;
        let step = (size.min_element() / 14.)
            .clamp(0.025, 0.2)
            .max(size.max_element() / 120.);
        let cells = (size / step).ceil().max(Vec2::ONE);
        let step = size / cells;
        // One more on every side, so that the edge can be cut out.
        let [columns, rows] = [cells.x, cells.y].map(|c| c as usize + 3);
        let mut site = Self {
            frame,
            bounds: around,
            holes: pad
                .holes
                .iter()
                .map(|(path, size)| (turned(points(path.get())), size.to_mm() as f32 / 2.))
                .collect(),
            origin: low - step,
            step,
            columns,
            rows,
            edge: Vec::new(),
        };
        site.edge = (0..columns * rows)
            .map(|i| {
                let p = site.at(i);
                let depths = outlines.iter().map(|o| depth(p, o));
                depths.fold(f32::NEG_INFINITY, f32::max)
            })
            .collect();
        Some(site)
    }
    fn at(&self, i: usize) -> Vec2 {
        let [x, y] = [i % self.columns, i / self.columns].map(|v| v as f32);
        self.origin + Vec2::new(x, y) * self.step
    }
    fn len(&self) -> usize {
        self.edge.len()
    }
    fn in_hole(&self, p: Vec2) -> bool {
        self.holes.iter().any(|(path, radius)| match path[..] {
            [single] => p.distance(single) < *radius,
            _ => path.windows(2).any(|w| to_segment(p, w[0], w[1]) < *radius),
        })
    }
    /// The bodies above every point of the grid, by part.
    fn bodies(&self, facets: &[Facet]) -> BTreeMap<usize, Vec<Column>> {
        let mut out = BTreeMap::new();
        let corner = Vec2::new(self.columns as f32 - 1., self.rows as f32 - 1.);
        for facet in facets {
            let grid = out
                .entry(facet.part)
                .or_insert_with(|| vec![EMPTY; self.len()]);
            let cell = |p: Vec2| (p - self.origin) / self.step;
            let first = cell(facet.low).ceil().max(Vec2::ZERO);
            let last = cell(facet.high).floor().min(corner);
            if last.cmplt(first).any() {
                continue;
            }
            for y in first.y as usize..=last.y as usize {
                for x in first.x as usize..=last.x as usize {
                    let i = y * self.columns + x;
                    if let Some(z) = facet.height(self.at(i)) {
                        grid[i].low = grid[i].low.min(z);
                        grid[i].high = grid[i].high.max(z);
                    }
                }
            }
        }
        out
    }
}

/// Where metal stands on a pad.
struct Lead {
    part: usize,
    /// How high solder climbs at the points of the grid below or in the metal.
    climb: Vec<Option<f32>>,
}

/// How likely a body of this color is metal. Black and white ones are plastic
/// or ceramic, but some models are drawn in a single color.
fn trust([r, g, b, _]: [f32; 4]) -> f32 {
    if r.max(g).max(b) < DARK {
        0.05
    } else if r.min(g).min(b) > 0.88 {
        0.3
    } else {
        1.
    }
}

/// The part which most points speak for.
fn elect(
    grids: &BTreeMap<usize, Vec<Column>>,
    bodies: &[MeshPart],
    touches: impl Fn(usize, &Column) -> bool,
) -> Option<usize> {
    let votes = |(part, grid): (&usize, &Vec<Column>)| {
        let all = grid.iter().enumerate();
        let count = all.filter(|(i, c)| touches(*i, c)).count();
        (count as f32 * trust(bodies[*part].color), *part)
    };
    grids
        .iter()
        .map(votes)
        .filter(|(votes, _)| *votes > 0.)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, part)| part)
}

/// The lowest point of all bodies at a point of the grid.
fn lowest(grids: &BTreeMap<usize, Vec<Column>>, i: usize) -> f32 {
    let all = grids.values().map(|g| g[i].low);
    all.fold(f32::INFINITY, f32::min)
}

/// The height below which there is no body on this side of the board.
fn ceiling(grids: &BTreeMap<usize, Vec<Column>>, i: usize) -> f32 {
    let above = grids.values().filter(|g| g[i].high > 0.);
    above.map(|g| g[i].low).fold(f32::INFINITY, f32::min)
}

/// Solder climbs from the sole of a lead, so it is only as high at its sides
/// as it gets on the way there.
fn level(site: &Site, climb: &mut [Option<f32>]) {
    const SLOPE: f32 = 0.8;
    let columns = site.columns;
    let mut pass = |i: usize, beside: [Option<usize>; 2]| {
        let [across, along] = [site.step.x * SLOPE, site.step.y * SLOPE];
        for (k, step) in beside.into_iter().zip([across, along]) {
            if let (Some(Some(next)), Some(own)) = (k.map(|k| climb[k]), climb[i].as_mut()) {
                *own = own.min(next + step);
            }
        }
    };
    let count = site.len();
    for _ in 0..2 {
        for i in 0..count {
            let left = (i % columns > 0).then(|| i - 1);
            pass(i, [left, i.checked_sub(columns)]);
        }
        for i in (0..count).rev() {
            let right = (i % columns < columns - 1).then_some(i + 1);
            pass(i, [right, Some(i + columns).filter(|k| *k < count)]);
        }
    }
}

/// A lead or terminal that stands on the pad.
fn standing(
    site: &Site,
    grids: &BTreeMap<usize, Vec<Column>>,
    bodies: &[MeshPart],
) -> Option<Lead> {
    let inside = |i: usize| site.edge[i] >= 0.;
    let base = (0..site.len())
        .filter(|i| inside(*i))
        .map(|i| lowest(grids, i))
        .fold(f32::INFINITY, f32::min);
    if !CONTACT.contains(&base) {
        return None;
    }
    let part = elect(grids, bodies, |i, c| {
        inside(i) && c.low < base + SOLE && c.low < lowest(grids, i) + 0.005
    })?;
    let climb = |c: &Column| (c.low < base + SOLE).then(|| (c.high * 0.85).clamp(0.02, CLIMB));
    let mut climb: Vec<_> = grids[&part].iter().map(climb).collect();
    level(site, &mut climb);
    Some(Lead { part, climb })
}

/// A pin through the hole of the pad. `far` is the side it comes out.
fn passing(
    site: &Site,
    grids: &BTreeMap<usize, Vec<Column>>,
    bodies: &[MeshPart],
    far: bool,
) -> Option<Lead> {
    let hole: Vec<bool> = (0..site.len()).map(|i| site.in_hole(site.at(i))).collect();
    let pin = |i: usize, c: &Column| hole[i] && if far { c.high > 0.02 } else { c.low < -0.1 };
    let part = elect(grids, bodies, pin)?;
    let climb = |(i, c): (usize, &Column)| {
        pin(i, c).then(|| {
            if far {
                (c.high * 0.7).min(site.edge[i] * 0.9).clamp(0., CONE)
            } else {
                0.12
            }
        })
    };
    Some(Lead {
        part,
        climb: grids[&part].iter().enumerate().map(climb).collect(),
    })
}

/// Height of the solder without a lead near it.
fn film(edge: f32) -> f32 {
    let rest = 1. - (edge / RIM).clamp(0., 1.);
    FILM * (1. - rest * rest)
}

/// Lets the solder come to rest. Between the lead and the edge of the copper
/// the surface of a small drop has the same bend everywhere: the sum of its
/// second derivatives is constant. `ceiling` is the body above.
///
/// Returns the heights and, for every point, the distances to its neighbors.
/// The copper can end before a neighbor, there the height is zero.
fn settle(site: &Site, lead: &Lead, ceiling: &[f32]) -> (Vec<f32>, Vec<[f32; 4]>) {
    let columns = site.columns;
    let edge = &site.edge;
    let steps = [site.step.x, site.step.x, site.step.y, site.step.y];
    let free = |i: usize| edge[i] > 0. && lead.climb[i].is_none();
    let arms: Vec<[f32; 4]> = (0..site.len())
        .map(|i| {
            if edge[i] < 0. {
                return steps;
            }
            let beside = [i - 1, i + 1, i - columns, i + columns];
            [0, 1, 2, 3].map(|k| {
                let next = edge[beside[k]];
                let share = if next < 0. {
                    edge[i] / (edge[i] - next)
                } else {
                    1.
                };
                steps[k] * share.max(0.05)
            })
        })
        .collect();
    let mut z: Vec<f32> = (0..site.len())
        .map(|i| match lead.climb[i] {
            Some(climb) if edge[i] > 0. => climb,
            _ if edge[i] > 0. => film(edge[i]),
            _ => 0.,
        })
        .collect();
    let climbs = lead.climb.iter().zip(edge).filter(|(_, e)| **e > 0.);
    let climb = climbs.filter_map(|(c, _)| *c).fold(0., f32::max);
    // The bend which brings a joint of this height down over about its width.
    let bend = 2. * climb / (climb * 0.9).max(0.08).powi(2);
    let short = site.columns.min(site.rows) as f32;
    let pace = 2. / (1. + PI / short);
    for _ in 0..400 {
        let mut change = 0_f32;
        for i in (0..site.len()).filter(|i| free(*i)) {
            let [left, right, down, up] = arms[i];
            let [a, b, c, d] = [i - 1, i + 1, i - columns, i + columns]
                .map(|k| if edge[k] < 0. { 0. } else { z[k] });
            let across = 2. / (left + right);
            let along = 2. / (down + up);
            let pull = across * (a / left + b / right) + along * (c / down + d / up);
            let weight = across * (1. / left + 1. / right) + along * (1. / down + 1. / up);
            let rest = (pull - bend) / weight;
            let next = z[i] + (rest - z[i]) * pace;
            let next = next.max(film(edge[i])).min(ceiling[i]);
            change = change.max((next - z[i]).abs());
            z[i] = next;
        }
        if change < 5e-5 {
            break;
        }
    }
    (z, arms)
}

/// The surface of the joint: points with their normals, three per triangle,
/// and the part it holds.
fn surface(
    site: &Site,
    facets: &[Facet],
    bodies: &[MeshPart],
    far: bool,
) -> Option<(usize, Vec<[Vec3; 2]>)> {
    let grids = site.bodies(facets);
    let lead = if site.holes.is_empty() {
        standing(site, &grids, bodies)?
    } else {
        passing(site, &grids, bodies, far)?
    };
    let metal = &grids[&lead.part];
    let ceiling: Vec<f32> = (0..site.len())
        .map(|i| ceiling(&grids, i) - 0.005)
        .collect();
    let (z, arms) = settle(site, &lead, &ceiling);
    let columns = site.columns;
    let vertices: Vec<[Vec3; 2]> = (0..site.len())
        .map(|i| {
            if site.edge[i] < 0. {
                return [site.at(i).extend(0.), Vec3::Z];
            }
            let at = |k: usize| if site.edge[k] < 0. { 0. } else { z[k] };
            let [left, right, down, up] = arms[i];
            let normal = Vec3::new(
                (at(i - 1) - at(i + 1)) / (left + right),
                (at(i - columns) - at(i + columns)) / (down + up),
                1.,
            );
            // The part of the surface inside a thin lead stays there.
            let inside = lead.climb[i].map_or(f32::INFINITY, |_| metal[i].high - 0.01);
            [site.at(i).extend(z[i].min(inside)), normal.normalize()]
        })
        .collect();
    let mut out = Vec::new();
    for y in 0..site.rows - 1 {
        for x in 0..columns - 1 {
            let i = y * columns + x;
            let quad = [i, i + 1, i + 1 + columns, i + columns];
            if quad.iter().all(|k| lead.climb[*k].is_some()) {
                continue;
            }
            // Across the slope, so that ridges stay whole.
            let fold = (z[quad[0]] - z[quad[2]]).abs() > (z[quad[1]] - z[quad[3]]).abs();
            let halves = if fold {
                [[0, 1, 3], [1, 2, 3]]
            } else {
                [[0, 1, 2], [0, 2, 3]]
            };
            for t in halves {
                cut(t.map(|k| quad[k]), &site.edge, &vertices, &mut out);
            }
        }
    }
    let frame = back(site.frame);
    for v in out.iter_mut().flatten() {
        *v = frame.rotate(v.truncate()).extend(v.z);
    }
    Some((lead.part, out))
}

/// Adds the part of a triangle which is inside the copper.
fn cut(triangle: [usize; 3], edge: &[f32], vertices: &[[Vec3; 2]], out: &mut Vec<[Vec3; 2]>) {
    let mut kept: Vec<[Vec3; 2]> = Vec::with_capacity(4);
    for k in 0..3 {
        let (a, b) = (triangle[k], triangle[(k + 1) % 3]);
        if edge[a] >= 0. {
            kept.push(vertices[a]);
        }
        if (edge[a] >= 0.) != (edge[b] >= 0.) {
            let share = edge[a] / (edge[a] - edge[b]);
            let p = vertices[a][0].lerp(vertices[b][0], share);
            let inside = if edge[a] >= 0. { a } else { b };
            kept.push([p.with_z(0.), vertices[inside][1]]);
        }
    }
    for k in 2..kept.len() {
        let t = [kept[0], kept[k - 1], kept[k]];
        let [a, b, c] = t.map(|[p, _]| p.truncate());
        // Where the grid runs along the edge nothing is left of some.
        if (b - a).perp_dot(c - a) > 1e-9 {
            out.extend(t);
        }
    }
}

/// The joints of all parts whose bodies are in `bodies`, one mesh per part and
/// side.
/// Also returns which bodies are the metal of leads and terminals.
pub(crate) fn joints(
    pads: &[PhysicalPad],
    bodies: &[MeshPart],
    thickness: f32,
) -> (Vec<MeshPart>, BTreeSet<usize>) {
    let mut parts = BTreeMap::<&str, Vec<usize>>::new();
    for (i, body) in bodies.iter().enumerate() {
        if body.role == SurfaceRole::Device {
            parts.entry(&body.name).or_default().push(i);
        }
    }
    let mut devices = BTreeMap::<&str, Vec<&PhysicalPad>>::new();
    for pad in pads {
        devices.entry(&pad.device).or_default().push(pad);
    }
    let mut metal = BTreeSet::new();
    let mut out = Vec::new();
    for (name, pads) in devices {
        let Some(own) = parts.get(name) else {
            continue;
        };
        for (side, up) in [(0, 1.), (1, -1.)] {
            let mut joint = MeshPart {
                name: name.to_owned(),
                role: SurfaceRole::SolderJoint,
                color: COLOR,
                metallic: 1.,
                roughness: 0.27,
                finish: Finish::Even,
                positions: Vec::new(),
                normals: Vec::new(),
            };
            let sites: Vec<_> = pads
                .iter()
                .filter_map(|pad| Some((pad, Site::new(pad, side)?)))
                .collect();
            if sites.is_empty() {
                continue;
            }
            let ground = if side == 0 { thickness } else { 0. };
            let mut facets = Vec::new();
            for part in own {
                for t in bodies[*part].positions.as_chunks::<3>().0 {
                    let points = t.map(|[x, y, z]| Vec3::new(x, y, (z - ground) * up));
                    if points.iter().any(|p| p.z < REACH) {
                        facets.push(Facet::new(*part, points));
                    }
                }
            }
            for (pad, site) in &sites {
                let near: Vec<Facet> = facets
                    .iter()
                    .filter(|f| f.near(site.bounds))
                    .map(|f| f.turned(site.frame))
                    .collect();
                let far = pad.placement.mirrored == (side == 0);
                let Some((lead, triangles)) = surface(site, &near, bodies, far) else {
                    continue;
                };
                metal.insert(lead);
                for t in triangles.as_chunks::<3>().0 {
                    let order = if up > 0. { [0, 1, 2] } else { [0, 2, 1] };
                    for [p, n] in order.map(|i| t[i]) {
                        let z = ground + (COPPER + p.z) * up;
                        joint.positions.push([p.x, p.y, z]);
                        joint.normals.push([n.x, n.y, n.z * up]);
                    }
                }
            }
            if !joint.positions.is_empty() {
                out.push(joint);
            }
        }
    }
    (out, metal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use foilfern_core::{
        geometry::NonEmptyPath,
        project::ComponentInstanceId,
        types::{Angle, Length, Orientation, Point, PositiveLength, Uuid},
        utils::transform::Transform,
    };

    const BOARD: f32 = 1.6;
    const TIN: [f32; 4] = [0.75, 0.75, 0.75, 1.];
    const EPOXY: [f32; 4] = [0.1, 0.1, 0.1, 1.];

    fn point(x: f64, y: f64) -> Point {
        Point::from_mm(x, y).unwrap()
    }

    /// A pad of 1 x 1 mm around the origin, turned by `angle`.
    fn pad(angle: f64, sides: [bool; 2], hole: Option<f64>) -> PhysicalPad {
        let angle = Angle::from_deg(angle).unwrap();
        let outline = Path::rect(point(-0.5, -0.5), point(0.5, 0.5)).rotated(angle, Point::ORIGIN);
        let drill = |mm| {
            let size = PositiveLength::new(Length::from_mm(mm).unwrap()).unwrap();
            (NonEmptyPath::from_point(Point::ORIGIN), size)
        };
        PhysicalPad {
            component: ComponentInstanceId(Uuid::new_random()),
            device: "U1".into(),
            placement: Transform::default(),
            first: true,
            position: Point::ORIGIN,
            copper: sides.map(|on| on.then(|| outline.clone()).into_iter().collect()),
            holes: hole.map(drill).into_iter().collect(),
        }
    }

    /// A box between two corners, turned by `angle` degrees.
    fn block(low: [f32; 3], high: [f32; 3], angle: f32, color: [f32; 4]) -> MeshPart {
        let corner = |x: usize, y: usize, z: usize| {
            let pick = |axis: usize, i: usize| [low, high][i][axis];
            let turn = Vec2::from_angle(angle.to_radians());
            let p = turn.rotate(Vec2::new(pick(0, x), pick(1, y)));
            [p.x, p.y, pick(2, z)]
        };
        let mut part = MeshPart::body("U1".into(), color);
        for (a, b, c, d) in [
            ((0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)),
            ((0, 0, 1), (1, 0, 1), (1, 1, 1), (0, 1, 1)),
            ((0, 0, 0), (1, 0, 0), (1, 0, 1), (0, 0, 1)),
            ((0, 1, 0), (1, 1, 0), (1, 1, 1), (0, 1, 1)),
            ((0, 0, 0), (0, 1, 0), (0, 1, 1), (0, 0, 1)),
            ((1, 0, 0), (1, 1, 0), (1, 1, 1), (1, 0, 1)),
        ] {
            for (x, y, z) in [a, b, c, a, c, d] {
                part.positions.push(corner(x, y, z));
                part.normals.push([0., 0., 1.]);
            }
        }
        part
    }

    /// Heights of a joint above its side, and its area as seen from above.
    fn measure(joint: &MeshPart) -> (f32, f32, f32) {
        let bottom = joint.normals[0][2] < 0.;
        let height = |p: &[f32; 3]| if bottom { -p[2] } else { p[2] - BOARD };
        let heights = joint.positions.iter().map(height);
        let area = joint.positions.as_chunks::<3>().0.iter().map(|t| {
            let [a, b, c] = t.map(|p| Vec3::from(p).truncate());
            (b - a).perp_dot(c - a) / 2. * if bottom { -1. } else { 1. }
        });
        let low = heights.clone().fold(f32::INFINITY, f32::min);
        (low, heights.fold(0., f32::max), area.sum())
    }

    #[test]
    fn a_terminal_gets_a_hollow_fillet_at_any_angle() {
        for angle in [0., 30., 45.] {
            // It covers the left part of the pad and is 0.5 mm high.
            let low = [-0.4, -0.35, BOARD];
            let body = block(low, [0.1, 0.35, BOARD + 0.5], angle, TIN);
            let pads = [pad(f64::from(angle), [true, false], None)];
            let (joints, metal) = joints(&pads, &[body], BOARD);
            assert_eq!(joints.len(), 1);
            assert_eq!(metal, BTreeSet::from([0]));
            let (low, high, area) = measure(&joints[0]);
            assert!((low - COPPER).abs() < 1e-4, "{low}");
            assert!((0.3..=CLIMB + FILM).contains(&high), "{high}");
            // All of the pad but what the terminal hides.
            assert!((0.65..0.85).contains(&area), "{area} at {angle}");
            // Halfway to the edge most of the height is gone.
            let turn = Vec2::from_angle(-angle.to_radians());
            let middle = joints[0].positions.iter().filter(|p| {
                let p = turn.rotate(Vec2::new(p[0], p[1]));
                (p.x - 0.3).abs() < 0.03 && p.y.abs() < 0.1
            });
            let middle: Vec<f32> = middle.map(|p| p[2] - BOARD).collect();
            assert!(!middle.is_empty());
            assert!(middle.iter().all(|z| *z < high * 0.5), "{middle:?}");
            assert!(joints[0].normals.iter().all(|n| n[2] > 0.));
        }
    }

    #[test]
    fn a_pad_without_a_lead_stays_bare() {
        let pads = [pad(0., [true, false], None)];
        let beside = block([2., 0., BOARD], [3., 1., BOARD + 1.], 0., TIN);
        assert!(joints(&pads, &[beside], BOARD).0.is_empty());
        let above = block([-1., -1., BOARD + 0.6], [1., 1., BOARD + 1.], 0., EPOXY);
        assert!(joints(&pads, &[above], BOARD).0.is_empty());
    }

    #[test]
    fn a_pin_gets_a_cone_on_the_far_side_only() {
        let pads = [pad(0., [true, true], Some(0.6))];
        let pin = block([-0.2, -0.2, -1.5], [0.2, 0.2, BOARD + 5.], 0., TIN);
        // The housing stands on the pad and hides the solder there.
        let housing = block([-2., -2., BOARD], [2., 2., BOARD + 2.], 0., EPOXY);
        let (joints, metal) = joints(&pads, &[housing, pin], BOARD);
        assert_eq!(metal, BTreeSet::from([1]));
        let far = joints.iter().find(|j| j.normals[0][2] < 0.).unwrap();
        let (_, high, area) = measure(far);
        assert!((0.25..0.6).contains(&high), "{high}");
        assert!((0.8..0.95).contains(&area), "{area}");
        let near = joints.iter().find(|j| j.normals[0][2] > 0.);
        let above = |p: &[f32; 3]| {
            let outside = p[0].abs().max(p[1].abs()) > 0.25;
            outside && p[2] > BOARD + COPPER
        };
        assert!(near.is_none_or(|j| !j.positions.iter().any(above)));
    }

    #[test]
    fn plastic_beside_a_terminal_is_not_taken_for_metal() {
        let white = [0.95, 0.95, 0.95, 1.];
        let gold = [0.9, 0.8, 0.1, 1.];
        let pads = [pad(0., [true, false], None)];
        // The housing covers more of the pad than the terminal.
        let housing = block([-0.5, -0.5, BOARD], [0.1, 0.5, BOARD + 1.], 0., white);
        let terminal = block([0.1, -0.5, BOARD], [0.3, 0.5, BOARD + 0.3], 0., gold);
        let bodies = [housing, terminal];
        assert_eq!(joints(&pads, &bodies, BOARD).1, BTreeSet::from([1]));
        // Without another candidate even a white body is a terminal.
        assert_eq!(joints(&pads, &bodies[..1], BOARD).1, BTreeSet::from([0]));
    }

    #[test]
    fn parts_below_the_board_are_soldered_there() {
        let mut pad = pad(0., [false, true], None);
        pad.placement.mirrored = true;
        pad.copper[1][0] = pad.copper[1][0].mirrored(Orientation::Horizontal, Point::ORIGIN);
        let body = block([-0.3, -0.3, -0.5], [0.1, 0.3, 0.], 0., TIN);
        let (joints, _) = joints(&[pad], &[body], BOARD);
        let (low, high, _) = measure(&joints[0]);
        assert!((low - COPPER).abs() < 1e-4 && high > 0.3);
        // The front of its triangles is outside, whichever way pads are drawn.
        for (t, n) in joints[0]
            .positions
            .as_chunks::<3>()
            .0
            .iter()
            .zip(joints[0].normals.iter().step_by(3))
        {
            let [a, b, c] = t.map(Vec3::from);
            assert!((b - a).cross(c - a).z < 0. && n[2] < 0.);
        }
    }

    #[test]
    fn solder_climbs_a_bent_lead_slowly() {
        let pads = [pad(0., [true, false], None)];
        // A foot 0.1 mm thick and a riser behind it.
        let foot = block([-0.2, -0.15, BOARD], [0.3, 0.15, BOARD + 0.1], 0., TIN);
        let mut lead = block([-0.3, -0.15, BOARD], [-0.2, 0.15, BOARD + 1.], 0., TIN);
        lead.positions.extend(foot.positions);
        lead.normals.extend(foot.normals);
        let (joints, _) = joints(&pads, &[lead], BOARD);
        let (_, high, _) = measure(&joints[0]);
        assert!((0.1..0.25).contains(&high), "{high}");
    }
}
