//! Repair connections split by a new pour. Only the current filled copper
//! participates. The editor must refill and compare connectivity before
//! retaining any of these proposals. No upstream counterpart.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    Layer, LayerScope, NetId, P, Point, PositiveLength, Result, Router, RoutingProblem, Run,
    TerminalId, connect, representative,
};
use crate::geometry::{bounds_of, point_in_polygon};

#[derive(Debug)]
pub struct FilledRegion {
    pub net: NetId,
    pub layer: Layer,
    pub outline: Vec<Point>,
}

/// Via between two fragments, or from one terminal to another fragment.
#[derive(Debug)]
pub struct PlaneTap {
    pub net: NetId,
    pub position: Point,
    pub lead: Option<TapLead>,
}

#[derive(Debug)]
pub struct TapLead {
    pub from: TerminalId,
    pub layer: Layer,
    pub elbow: Option<Point>,
    pub width: PositiveLength,
}

struct Island {
    layer: Layer,
    boundary: Vec<P>,
    bounds: (P, P),
    terminal: usize,
}

impl Island {
    fn contains(&self, point: P) -> bool {
        let (lo, hi) = self.bounds;
        (lo.x..=hi.x).contains(&point.x)
            && (lo.y..=hi.y).contains(&point.y)
            && point_in_polygon(&self.boundary, point)
    }
}

fn on(layers: &LayerScope, layer: Layer) -> bool {
    match layers {
        LayerScope::All => true,
        LayerScope::Only(layers) => layers.contains(&layer),
    }
}

/// A temporary connectivity forest joins terminals in a common fragment.
/// Taps only join different components of the same selected net. A caller
/// can limit total work by limiting the fragments to nets with air wires.
pub fn plane_taps(problem: &RoutingProblem, regions: &[FilledRegion]) -> Result<Vec<PlaneTap>> {
    plane_taps_for(problem, regions, None)
}

/// As [`plane_taps`], but only taps from groups containing one of `only`
/// and only leads from those terminals, e.g. lands a caller wants to fan
/// out to an opposite pour before signal routing boxes them in.
pub fn plane_taps_for(
    problem: &RoutingProblem,
    regions: &[FilledRegion],
    only: Option<&BTreeSet<TerminalId>>,
) -> Result<Vec<PlaneTap>> {
    if regions.is_empty() || problem.region.is_some() {
        return Ok(Vec::new());
    }
    let mut router = Router::new(problem)?;
    if router.routing.len() < 2 {
        return Ok(Vec::new());
    }
    let mut taps = vec![];
    let nets: BTreeSet<_> = regions.iter().map(|f| f.net).collect();
    for net in nets {
        if problem.rules.no_vias.contains(&net) || problem.net_regions.contains_key(&net) {
            continue;
        }
        let Ok(id) = router.nets.binary_search(&net) else {
            continue;
        };
        let id = id as u32;
        let allowed: Vec<_> = (0..router.routing.len())
            .filter(|&i| router.layer_allowed(id, i))
            .collect();
        if allowed.len() < 2 {
            continue;
        }
        let terminals: Vec<_> = problem
            .terminals
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (t.net == net).then_some((i, t)))
            .collect();
        let mut components = router.fixed_components.clone();
        let mut islands = vec![];
        for plane in regions.iter().filter(|r| {
            r.net == net && r.outline.len() >= 3 && problem.copper_layers.contains(&r.layer)
        }) {
            let boundary: Vec<P> = plane.outline.iter().copied().map(P::from).collect();
            let mut island = Island {
                layer: plane.layer,
                bounds: bounds_of(&boundary),
                boundary,
                terminal: usize::MAX,
            };
            for &(i, t) in &terminals {
                if on(&t.layers, plane.layer) && island.contains(t.position.into()) {
                    if island.terminal == usize::MAX {
                        island.terminal = i;
                    } else {
                        connect(&mut components, island.terminal, i);
                    }
                }
            }
            if island.terminal != usize::MAX {
                islands.push(island);
            }
        }
        if islands.is_empty() {
            continue;
        }
        let mut groups = BTreeMap::<usize, Vec<usize>>::new();
        for &(i, _) in &terminals {
            groups
                .entry(representative(&mut components, i))
                .or_default()
                .push(i);
        }
        // Try small detached islands first. The largest region is usually
        // the ground backbone, with many terminals but no need for a lead.
        let mut groups = groups.into_values().collect::<Vec<_>>();
        let key = |i: usize| P::from(problem.terminals[i].position);
        for group in &mut groups {
            group.sort_by_key(|&i| key(i));
        }
        groups.sort_by_key(|g| (g.len(), key(g[0])));
        let mut candidates = 0;
        for group in groups {
            if taps.len() >= 64 || candidates >= 256 {
                break;
            }
            let root = representative(&mut components, group[0]);
            let (own, other): (Vec<_>, Vec<_>) = islands
                .iter()
                .partition(|island| representative(&mut components, island.terminal) == root);
            if other.is_empty() {
                continue;
            }
            // A through via joins the entire stack. Do not use a layer
            // excluded by a hard net requirement as its target.
            let eligible = |l: &Layer| {
                problem
                    .rules
                    .net_layers
                    .get(&net)
                    .is_none_or(|ls| ls.contains(l))
            };
            let other: Vec<_> = other
                .into_iter()
                .filter(|island| eligible(&island.layer))
                .collect();
            if other.is_empty() {
                continue;
            }
            if only.is_some_and(|only| !group.iter().any(|&i| only.contains(&TerminalId(i)))) {
                continue;
            }
            let mut best = None;
            for i in group
                .into_iter()
                .filter(|&i| only.is_none_or(|only| only.contains(&TerminalId(i))))
                .take(32)
            {
                candidates += 1;
                let t = &problem.terminals[i];
                let layers: Vec<_> = allowed
                    .iter()
                    .copied()
                    .filter(|&l| on(&t.layers, problem.copper_layers[router.routing[l]]))
                    .collect();
                if layers.is_empty() {
                    continue;
                }
                if let Some(tap) = router.tap_site(id, i, &layers, &own, &other)
                    && best.as_ref().is_none_or(|old: &Choice| tap.cost < old.cost)
                {
                    best = Some(tap);
                }
            }
            if let Some(choice) = best {
                let vias = [choice.at];
                let (lead, runs) = if let Some((i, run)) = choice.run {
                    (
                        Some(TapLead {
                            from: TerminalId(i),
                            layer: problem.copper_layers[router.routing[run.layer]],
                            elbow: (run.points.len() == 3).then(|| run.points[1].to_point()),
                            width: run.width,
                        }),
                        vec![run],
                    )
                } else {
                    (None, vec![])
                };
                for item in router.route_items(usize::MAX, id, &runs, &vias) {
                    router.items.insert(item);
                }
                connect(&mut components, root, choice.destination);
                for island in &other {
                    if island.contains(choice.at) {
                        connect(&mut components, root, island.terminal);
                    }
                }
                taps.push(PlaneTap {
                    net,
                    position: choice.at.to_point(),
                    lead,
                });
            }
        }
    }
    Ok(taps)
}

struct Choice {
    at: P,
    destination: usize,
    run: Option<(usize, Run)>,
    cost: (bool, u64, P),
}

impl Router<'_> {
    /// Reuse the requested neck-down limits for an otherwise inaccessible
    /// pad. A nearby full-width grid node is not required for a direct tap
    /// because the via already reaches the filled copper.
    fn tap_lead(
        &self,
        net: u32,
        i: usize,
        origin: P,
        at: P,
        layer: usize,
        nominal: PositiveLength,
    ) -> Option<Run> {
        let lead = |width: PositiveLength| {
            let half = width.to_nm() / 2 + width.to_nm() % 2;
            let elbow = self.local_via_lead(origin, at, layer, net, half)?;
            let mut points = vec![origin];
            points.extend(elbow);
            points.push(at);
            Some(Run {
                points,
                layer,
                width,
            })
        };
        if let Some(run) = lead(nominal) {
            return Some(run);
        }
        let rules = &self.problem.rules;
        let neck = rules.neck_downs.get(&self.nets[net as usize])?;
        if !self.problem.pad_terminals.contains(&TerminalId(i))
            || self.check_segment_strict(
                origin,
                origin,
                layer,
                net,
                nominal.to_nm() / 2 + nominal.to_nm() % 2,
            )
        {
            return None;
        }
        let limit = neck.max_length.to_nm() as f64;
        if super::width::length(&[origin, at]) > limit {
            return None;
        }
        super::width::launch_widths(nominal, rules.trace_width)
            .skip(1)
            .chain([neck.width])
            .filter(|&w| w >= neck.width && w < nominal)
            .find_map(|width| {
                let run = lead(width)?;
                (super::width::length(&run.points) <= limit
                    && !self
                        .vacant_masks
                        .iter()
                        .any(|w| self.exposes(w, std::slice::from_ref(&run), &[])))
                .then_some(run)
            })
    }

    /// Check short octilinear leads or via-only contacts. Search from
    /// terminal coordinates, including when those are off the global grid.
    fn tap_site(
        &self,
        net: u32,
        i: usize,
        layers: &[usize],
        own: &[&Island],
        other: &[&Island],
    ) -> Option<Choice> {
        let origin = P::from(self.problem.terminals[i].position);
        let width = self.width_of(net);
        let mut best = None;
        let mut explored = 0;
        for radius in 1..=48i64 {
            for (dx, dy) in [
                (0, 2),
                (2, 0),
                (0, -2),
                (-2, 0),
                (2, 2),
                (2, -2),
                (-2, -2),
                (-2, 2),
                (1, 2),
                (-1, 2),
                (1, -2),
                (-1, -2),
                (2, 1),
                (-2, 1),
                (2, -1),
                (-2, -1),
            ] {
                let step = radius * 25_000;
                let at = P::new(
                    origin.x.saturating_add(dx * step),
                    origin.y.saturating_add(dy * step),
                );
                if self.items.check_via(at, net, None, &mut |_| false).is_err() {
                    continue;
                }
                let delta = at.x.abs_diff(origin.x).max(at.y.abs_diff(origin.y));
                let Some(to) = other.iter().find(|f| f.contains(at)) else {
                    continue;
                };
                let direct = own.iter().any(|f| f.layer != to.layer && f.contains(at));
                let plan = if direct {
                    None
                } else {
                    let Some(run) = layers.iter().find_map(|&layer| {
                        if self.problem.copper_layers[self.routing[layer]] == to.layer {
                            return None;
                        }
                        self.tap_lead(net, i, origin, at, layer, width)
                    }) else {
                        continue;
                    };
                    Some((i, run))
                };
                let cost = (
                    !direct,
                    delta + at.x.abs_diff(origin.x).min(at.y.abs_diff(origin.y)) * 2 / 5,
                    at,
                );
                if best.as_ref().is_none_or(|c: &Choice| cost < c.cost) {
                    best = Some(Choice {
                        at,
                        destination: to.terminal,
                        run: plan,
                        cost,
                    });
                }
                explored += 1;
            }
            if explored >= 8 || best.as_ref().is_some_and(|c| c.run.is_none()) {
                break;
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RoutingRules, Shape, Terminal};
    use foilfern_core::types::Uuid;

    fn point(x: i64, y: i64) -> Point {
        Point::from_nm(x * 1_000_000, y * 1_000_000)
    }
    fn shape(x0: i64, x1: i64) -> Vec<Point> {
        vec![point(x0, 1), point(x1, 1), point(x1, 9), point(x0, 9)]
    }

    fn example() -> (RoutingProblem, Vec<FilledRegion>) {
        let net = Uuid::new_random();
        let top = Layer::TOP_COPPER;
        let bottom = Layer::BOT_COPPER;
        let mut p = RoutingProblem::new(
            vec![shape(0, 20)],
            vec![top, bottom],
            RoutingRules::default(),
        );
        let [a, b] = [(point(5, 5), top), (point(15, 5), bottom)].map(|(position, layer)| {
            let id = p.add_terminal(Terminal {
                net,
                position,
                layers: LayerScope::single(layer),
                shape: Shape::Circle {
                    center: position,
                    diameter: p.rules.trace_width,
                },
                clearance: None,
            });
            p.pad_terminals.insert(id);
            id
        });
        p.connect(a, b);
        (
            p,
            vec![FilledRegion {
                net,
                layer: bottom,
                outline: shape(2, 18),
            }],
        )
    }

    #[test]
    fn plane_lead_uses_the_widest_approved_escape_from_a_crowded_finger() {
        use foilfern_core::types::Length;
        let size = |n| PositiveLength::new(Length::new(n)).unwrap();
        let (mut p, regions) = example();
        let net = regions[0].net;
        p.rules.negotiated = true;
        p.rules.clearance = Length::new(127_000);
        p.rules.copper_margin = Length::new(10_000);
        p.rules.trace_width = size(300_000);
        p.rules.net_trace_widths.insert(net, size(500_000));
        p.rules.via_diameter = size(419_000);
        p.rules.via_drill = size(200_000);
        let finger = |x| {
            Shape::rect(
                Point::from_nm(x, 5_000_000),
                Length::new(300_000),
                Length::new(1_900_000),
            )
        };
        p.terminals[0].shape = finger(5_000_000);
        for x in [4_500_000, 5_500_000] {
            p.add_obstacle(crate::Obstacle::keepout(
                finger(x),
                LayerScope::single(Layer::TOP_COPPER),
            ));
        }
        let mut neck = crate::NeckDown {
            width: size(225_000),
            max_length: size(1_000_000),
        };
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
        p.rules.neck_downs.insert(net, neck);
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
        neck.max_length = size(1_337_000);
        p.rules.neck_downs.insert(net, neck);
        let taps = plane_taps(&p, &regions).unwrap();
        assert_eq!(taps.len(), 1);
        let lead = taps[0].lead.as_ref().unwrap();
        assert_eq!(lead.width, size(375_000));
        assert!(lead.elbow.is_none());
        let delta = taps[0].position - point(5, 5);
        assert_eq!(delta.x.to_nm(), 0);
        assert!((1_160_000..=1_337_000).contains(&delta.length().to_nm()));
        neck.width = size(450_000);
        p.rules.neck_downs.insert(net, neck);
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
        p.rules.neck_downs.insert(
            net,
            crate::NeckDown {
                width: size(225_000),
                ..neck
            },
        );
        p.pad_terminals.clear();
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
    }
    #[test]
    fn tap_requires_a_foreign_component_on_the_same_net_and_a_permitted_via() {
        let (mut p, mut regions) = example();
        let net = regions[0].net;
        let taps = plane_taps(&p, &regions).unwrap();
        assert_eq!(taps.len(), 1);
        let lead = taps[0].lead.as_ref().unwrap();
        assert_eq!(lead.from, TerminalId(0));
        assert_eq!(lead.layer, Layer::TOP_COPPER);
        assert!(taps[0].position != point(5, 5));
        p.rules.no_vias.insert(net);
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
        p.rules.no_vias.clear();
        p.rules.allowed_layers = Some(vec![Layer::TOP_COPPER]);
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
        p.rules.allowed_layers = None;
        p.rules.net_layers.insert(net, [Layer::BOT_COPPER].into());
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
        p.rules.net_layers.clear();
        p.existing_connections.push((TerminalId(0), TerminalId(1)));
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
        p.existing_connections.clear();
        regions[0].net = Uuid::new_random();
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
    }
    #[test]
    fn overlapping_connected_fragments_need_a_via_but_no_lead() {
        let (p, mut regions) = example();
        regions.push(FilledRegion {
            net: regions[0].net,
            layer: Layer::TOP_COPPER,
            outline: shape(2, 8),
        });
        let taps = plane_taps(&p, &regions).unwrap();
        assert_eq!(taps.len(), 1);
        assert!(taps[0].lead.is_none());
        assert!(taps[0].position.x < point(8, 0).x);
        regions[0].outline = shape(12, 18);
        assert!(plane_taps(&p, &regions).unwrap().is_empty());
    }
}
