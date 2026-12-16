//! Use failed routes on the unchanged placement to seed bounded moves.
//! Every probe starts on the same board. Refine successful rays by
//! bisection, retaining only rechecked gains over the stationary route.

use std::collections::{BTreeSet, HashSet, VecDeque};

use foilfern_core::project::{BoardId, NetSignalId, Project};
use foilfern_core::types::Point;
use serde::Serialize;

use super::{PlacementRequest, PlacementSites, PlacementTrial, Pose, RoutingCandidateDetails};
use crate::Result;
use crate::commands::{
    RoutingPlacementHint, UnroutedAirWire, placement_hints, resolve_board, resolve_net,
};
use crate::routing_validation::{RoutingImprovement, RoutingSnapshot, RoutingValidation};

#[derive(Debug, Default, Serialize)]
pub struct MoveReview {
    pub total_shift_mm: f64,
    pub refinement: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub leads: Vec<RoutingPlacementHint>,
    pub stationary_unrouted: Option<usize>,
    pub selected_unrouted: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub improvements: Vec<RoutingImprovement>,
}

#[derive(Debug)]
struct Ray {
    end: Vec<Pose>,
    leads: Vec<RoutingPlacementHint>,
    probe: u32,
    low: u32,
    high: Option<u32>,
}

const SCALE: u32 = 4096;
const TOLERANCE_MM: f64 = 0.005;

impl Ray {
    fn new(end: Vec<Pose>, leads: Vec<RoutingPlacementHint>) -> Self {
        Self {
            end,
            leads,
            probe: SCALE,
            low: 0,
            high: None,
        }
    }

    fn interpolate(&self, bases: &[Pose]) -> Vec<Pose> {
        let lerp = |a: i64, b: i64| {
            let at = i128::from(self.probe);
            let scale = i128::from(SCALE);
            // Convex combination of the original coordinates and a checked
            // end. Truncate the displacement towards the origin.
            (i128::from(a) + (i128::from(b) - i128::from(a)) * at / scale) as i64
        };
        bases
            .iter()
            .zip(&self.end)
            .map(|(&base, end)| {
                let a = base.position;
                let b = end.position;
                Pose {
                    position: Point::from_nm(
                        lerp(a.x.to_nm(), b.x.to_nm()),
                        lerp(a.y.to_nm(), b.y.to_nm()),
                    ),
                    ..base
                }
            })
            .collect()
    }
}

fn travel(original: &[Pose], trial: &[Pose]) -> f64 {
    original
        .iter()
        .zip(trial)
        .map(|(a, b)| {
            let (x, y) = (b.position - a.position).to_mm();
            x.hypot(y)
        })
        .sum()
}

pub(super) struct Feedback {
    origins: Vec<Pose>,
    limits: Vec<f64>,
    nets: BTreeSet<NetSignalId>,
    stationary: Option<RoutingSnapshot>,
    pending: VecDeque<Ray>,
    current: Option<Ray>,
    tested: HashSet<Vec<Pose>>,
    best_complete: f64,
}

impl Feedback {
    pub(super) fn new(req: &PlacementRequest, project: &Project) -> Result<Option<Self>> {
        if !req.feedback() {
            return Ok(None);
        }
        let mut origins = vec![];
        let mut limits = vec![];
        for target in &req.targets {
            let PlacementSites::Nearby { center, max_shift } = target.sites else {
                return Err(super::invalid(
                    "Choose a movement radius for every feedback target.",
                ));
            };
            origins.push(Pose {
                component: target.component,
                position: center,
                rotation: target.rotations[0],
            });
            limits.push(max_shift.to_mm());
        }
        let nets = req
            .route
            .iter()
            .flat_map(|r| r.nets.iter().flatten())
            .map(|n| resolve_net(project, n))
            .collect::<Result<_>>()?;
        Ok(Some(Self {
            pending: VecDeque::from([Ray::new(origins.clone(), vec![])]),
            current: None,
            tested: HashSet::new(),
            origins,
            limits,
            nets,
            stationary: None,
            best_complete: f64::INFINITY,
        }))
    }

    fn refine(&mut self, trial: &PlacementTrial) {
        let Some(mut ray) = self.current.take() else {
            return;
        };
        let Some(motion) = &trial.movement else {
            return;
        };
        if ray.leads.is_empty() {
            return;
        }
        if trial.rejection.is_none() && motion.selected_unrouted == Some(0) {
            self.best_complete = self.best_complete.min(motion.total_shift_mm);
            ray.high = Some(ray.probe);
        } else {
            ray.low = ray.probe;
        }
        if let Some(high) = ray.high {
            let width =
                travel(&self.origins, &ray.end) * f64::from(high - ray.low) / f64::from(SCALE);
            if high - ray.low > 1 && width > TOLERANCE_MM {
                ray.probe = (ray.low + high) / 2;
                self.pending.push_front(ray);
            }
        }
    }

    pub(super) fn next(
        &mut self,
        previous: Option<&PlacementTrial>,
    ) -> Option<(Vec<Pose>, MoveReview)> {
        if let Some(trial) = previous {
            self.refine(trial);
        }
        while let Some(ray) = self.pending.pop_front() {
            let centers = ray.interpolate(&self.origins);
            let total_shift_mm = travel(&self.origins, &centers);
            if total_shift_mm >= self.best_complete || !self.tested.insert(centers.clone()) {
                continue;
            }
            let movement = MoveReview {
                total_shift_mm,
                leads: ray.leads.clone(),
                refinement: ray.high.is_some(),
                ..Default::default()
            };
            self.current = Some(ray);
            return Some((centers, movement));
        }
        None
    }

    /// Compare to *routing at the current pose*, not just the input air wires.
    pub(super) fn measure(
        &mut self,
        movement: &mut MoveReview,
        project: &Project,
        board: BoardId,
        details: &RoutingCandidateDetails,
        after: &RoutingSnapshot,
    ) -> Result<Option<&'static str>> {
        let gaps = after.unrouted_on(&self.nets);
        movement.selected_unrouted = Some(gaps);
        if let Some(stationary) = &self.stationary {
            let before = stationary.unrouted_on(&self.nets);
            movement.stationary_unrouted = Some(before);
            let delta = RoutingValidation::compare_candidate(stationary, after);
            if !delta.unrouted_regressions.is_empty() {
                return Ok(Some("stationary_route_regressed"));
            }
            movement.improvements = delta.unrouted_improvements;
            return Ok((gaps >= before).then_some("no_route_gain"));
        }
        movement.stationary_unrouted = Some(gaps);
        if gaps > 0
            && after.checks.complete
            && let RoutingCandidateDetails::Copper {
                route: Some(route), ..
            } = details
        {
            let targets = self.origins.iter().map(|p| p.component).collect();
            let failures = &route.routing.failed_requests;
            let leads = placement_hints(
                project,
                resolve_board(project, Some(board))?,
                failures,
                Some(&targets),
            );
            let mut plans = Vec::new();
            for lead in leads {
                let failure = &failures[lead.failure];
                if after.unrouted_for(failure.net) == 0 {
                    continue;
                }
                let Some(i) = self
                    .origins
                    .iter()
                    .position(|p| p.component == lead.component)
                else {
                    continue;
                };
                plans.push((i, lead.clone(), self.centers(i, &lead, failure)));
            }
            // Interleave distinct components before trying joint translations.
            for round in 0..plans.iter().map(|p| p.2.len()).max().unwrap_or_default() {
                for (i, lead, moves) in &plans {
                    if let Some(&next) = moves.get(round) {
                        let mut poses = self.origins.clone();
                        poses[*i].position = next;
                        self.pending.push_back(Ray::new(poses, vec![lead.clone()]));
                    }
                }
                if round == 2
                    && let [(i, a, left), (j, b, right)] = plans.as_slice()
                {
                    for &p in left.iter().take(3) {
                        for &q in right.iter().take(3) {
                            let mut poses = self.origins.clone();
                            poses[*i].position = p;
                            poses[*j].position = q;
                            self.pending
                                .push_back(Ray::new(poses, vec![a.clone(), b.clone()]));
                        }
                    }
                }
            }
        }
        self.stationary = Some(after.clone());
        Ok(None)
    }

    fn centers(
        &self,
        index: usize,
        lead: &RoutingPlacementHint,
        failure: &UnroutedAirWire,
    ) -> Vec<Point> {
        let limit = self.limits[index];
        let origin = self.origins[index].position;
        let mut moves = Vec::new();
        let mut push = |dx: f64, dy: f64, distance: f64| {
            let length = dx.hypot(dy);
            if length <= 0. {
                return;
            }
            // Round offsets toward zero. Rounding each endpoint to the
            // nearest nanometer can put a diagonal outside its radius.
            let scale = distance.min(limit) * 1e6 / length;
            let (dx, dy) = ((dx * scale) as i64, (dy * scale) as i64);
            let (Some(x), Some(y)) = (
                origin.x.to_nm().checked_add(dx),
                origin.y.to_nm().checked_add(dy),
            ) else {
                return;
            };
            let p = Point::from_nm(x, y);
            let square = |v: i64| i128::from(v) * i128::from(v);
            if p != origin
                && !moves.contains(&p)
                && square(dx) + square(dy) <= square((limit * 1e6).round() as i64)
            {
                moves.push(p);
            }
        };
        if let Some(delta) = lead.clearance_shift_nm {
            let (dx, dy) = delta.to_mm();
            push(dx, dy, dx.hypot(dy));
        }
        // Freeing the first blocked edge may simply move a wall one step
        // down the path. Also try freeing a corridor on either side.
        let (dx, dy) = (failure.p2_position - failure.p1_position).to_mm();
        let (u, v) = (origin - failure.p1_position).to_mm();
        let side = if dx * v - dy * u < 0. { -1. } else { 1. };
        for r in [limit, limit / 2.] {
            push(-side * dy, side * dx, r);
            push(side * dy, -side * dx, r);
        }
        if let Some(delta) = lead.clearance_shift_nm {
            let (dx, dy) = delta.to_mm();
            push(dx, dy, limit);
            push(-dx, -dy, limit);
        }
        for (u, v) in [
            (0., 1.),
            (0., -1.),
            (1., 0.),
            (-1., 0.),
            (1., 1.),
            (-1., 1.),
            (-1., -1.),
            (1., -1.),
        ] {
            push(u, v, limit);
        }
        moves
    }
}
