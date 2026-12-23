//! Detours for copper which opens a reference pour below critical nets.
//!
//! The return current of a fast signal follows its trace on the pour below.
//! A trace of another net on that layer opens the pour and forces the current
//! around it. DRC cannot see this. Take out the offending branch, search
//! again with a price on the area below the critical nets and keep the result
//! only if the refilled pour carries more of them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::board::Board;
use foilfern_core::project::board_requirements::Requirements;
use foilfern_core::project::{
    BoardId, ComponentInstanceId, Mutation, NetSegmentId, NetSignalId, Project,
};
use foilfern_core::types::{Layer, Length, PositiveLength, Uuid};
use serde::Serialize;

use super::region::{self, Copper, RipUp};
use super::{RoutingError, freeze_mutations, rebuild_connectivity};
use crate::commands::autoroute::{Cutters, longest_center};
use crate::commands::{
    Autoroute, CriticalReturn, NetRef, PadNeckDown, ReturnPathPreference, ReturnPathReview,
    net_name, resolve_board,
};
use crate::routing_validation::{
    RoutingSnapshot, RoutingValidation, anchor_name, capture_routing_state,
};
use crate::{Error, ProjectEditor};

/// Copper worth taking to avoid one millimeter of an opening, in millimeters.
const EXCHANGE: f64 = 10.;
/// The same prices for the search. The higher one also separates routes which
/// the coarse price of the grid puts close together.
const WEIGHTS: [u32; 2] = [10, 30];
/// A via as trace length in the same comparison, in millimeters.
const VIA_MM: f64 = 2.;
/// A bend as trace length. The price below a signal ends abruptly, and a path
/// along that edge would otherwise follow every step of the grid.
const BEND_NM: i64 = 500_000;
/// Smaller improvements are not worth new copper.
const MIN_GAIN_MM: f64 = 0.2;
/// A via may move if its leads on the other layers are not longer than this.
const MAX_LEADS_MM: f64 = 4.;
/// Branches to reroute in one search.
const MAX_BRANCHES: usize = 8;

/// Finds detours for the copper of other nets below the target's signals.
#[derive(Debug, Clone, Serialize)]
pub struct DetourRequest {
    pub board: BoardId,
    /// The critical nets and the pour below them.
    pub reference: ReturnPathPreference,
    /// Nets which may move. All but the critical nets by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nets: Option<BTreeSet<NetSignalId>>,
    /// Copper layers for the new traces. All by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers: Option<Vec<Layer>>,
    /// Checked between the branches.
    #[serde(rename = "time_budget_ms", serialize_with = "serialize_ms")]
    pub time_budget: Duration,
    /// Continue from this candidate instead of the live board.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_candidate: Option<Uuid>,
}

fn serialize_ms<S: serde::Serializer>(time: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u128(time.as_millis())
}

impl DetourRequest {
    pub(super) fn run(
        &self,
        editor: &mut ProjectEditor,
        base: Vec<Mutation>,
        before: &RoutingSnapshot,
        started: Instant,
    ) -> Result<DetourReport, RoutingError> {
        let mut present = if base.is_empty() {
            before.clone()
        } else {
            editor.apply_mutations("Replay routing candidate", base)?;
            capture_routing_state(editor, self.board)?
        };
        DetourSearch {
            reference: &self.reference,
            nets: self.nets.as_ref(),
            layers: self.layers.as_deref(),
            fixed: &|_| false,
            min_opening_mm: MIN_GAIN_MM,
            deadline: started + self.time_budget,
        }
        .run(editor, self.board, &mut present)
    }
}

/// The coverage before and after, what moved and what stayed.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DetourReport {
    pub before: Vec<CriticalReturn>,
    pub after: Vec<CriticalReturn>,
    /// The rerouted branches, in the order of their openings.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<Detour>,
    /// The openings left below the critical nets.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remaining: Vec<Opening>,
    pub trials: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Detour {
    pub net: String,
    pub removed_traces: usize,
    pub removed_vias: usize,
    /// Open length below all critical nets, before and after this detour.
    pub opened_mm: [f64; 2],
    /// Trace length of the net, before and after.
    pub length_mm: [f64; 2],
    /// Vias of the net, before and after.
    pub vias: [usize; 2],
}

/// Why an opening stays, the most telling reason first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpeningReason {
    /// The best route found for this net still crosses here.
    BestRouteCrosses,
    /// Every other route is worse or fails the checks.
    NoBetterRoute,
    /// The net is critical itself.
    CriticalNet,
    /// The copper is protected or may not move in this search.
    Fixed,
    /// Too short to repay a longer trace.
    TooShort,
    /// The time or the number of branches was used up.
    NotTried,
    /// No trace or via of another net is responsible, for example a pad, a
    /// hole or the edge of the pour.
    NoTrace,
}

#[derive(Debug, Clone, Serialize)]
pub struct Opening {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub net: Option<String>,
    pub below: Vec<String>,
    pub opened_mm: f64,
    /// Middle of the longest opening.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_mm: Option<(f64, f64)>,
    pub reason: OpeningReason,
    /// Pins of this net which traces below their own part shut in.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub enclosed: Vec<EnclosedPin>,
}

/// A pin which can only be reached across a critical net because that net
/// joins two pins of the same part with a trace. Some parts join them inside,
/// so that the line can end at the pins and leave the space below the part to
/// the other pins. Others need the trace. Only the datasheet knows this.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct EnclosedPin {
    /// Such as `U2.5`.
    pub pin: String,
    /// The pins of the critical net, such as `["U2.3", "U2.4"]`.
    pub joined: [String; 2],
}

/// The connected traces of one net on a reference layer and the vias at the
/// ends of them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Branch {
    net: NetSignalId,
    segment: NetSegmentId,
    traces: BTreeSet<Uuid>,
    vias: BTreeSet<Uuid>,
}

impl Branch {
    fn objects(&self) -> impl Iterator<Item = &Uuid> {
        self.traces.iter().chain(&self.vias)
    }

    /// Follow the traces from one object. Junctions join them, while vias and
    /// pads end the branch.
    fn grow(board: &Board, copper: &BTreeMap<Uuid, Copper>, object: Uuid) -> Option<Self> {
        let item = copper.get(&object)?;
        let segment = board.net_segment(item.segment())?;
        let mut branch = Self {
            net: item.net()?,
            segment: item.segment(),
            traces: BTreeSet::new(),
            vias: BTreeSet::new(),
        };
        if item.is_via() {
            branch.vias.insert(object);
            return Some(branch);
        }
        let mut pending = vec![object];
        while let Some(id) = pending.pop() {
            if !branch.traces.insert(id) {
                continue;
            }
            let trace = &segment.traces()[&id];
            for anchor in [trace.p1(), trace.p2()] {
                match anchor {
                    TraceAnchor::Junction(_) => {
                        pending.extend(segment.traces_at(anchor).map(|t| t.uuid()));
                    }
                    TraceAnchor::Via(via) => {
                        branch.vias.insert(via);
                    }
                    TraceAnchor::Pad(_) | TraceAnchor::FootprintPad { .. } => {}
                }
            }
        }
        Some(branch)
    }

    /// The leads of a via outside the branch, up to the next pad, via or
    /// fork, unless they are too long to count as a part of the via.
    fn leads(
        &self,
        board: &Board,
        copper: &BTreeMap<Uuid, Copper>,
        via: Uuid,
    ) -> Option<BTreeSet<Uuid>> {
        let segment = board.net_segment(self.segment)?;
        let mut leads = BTreeSet::new();
        let mut length = 0.;
        let start = TraceAnchor::Via(via);
        for first in segment.traces_at(start) {
            let mut from = start;
            let mut next = Some(first);
            while let Some(trace) = next.take() {
                if self.traces.contains(&trace.uuid()) || !leads.insert(trace.uuid()) {
                    break;
                }
                length += copper.get(&trace.uuid())?.length_mm();
                from = if trace.p1() == from {
                    trace.p2()
                } else {
                    trace.p1()
                };
                if matches!(from, TraceAnchor::Junction(_)) {
                    let mut others = segment
                        .traces_at(from)
                        .filter(|other| other.uuid() != trace.uuid());
                    next = others.next().filter(|_| others.next().is_none());
                }
            }
        }
        (length <= MAX_LEADS_MM).then_some(leads)
    }
}

/// Copper to take out before the search, from cautious to generous.
type Scope = BTreeSet<Uuid>;

struct Trial {
    sandbox: ProjectEditor,
    review: ReturnPathReview,
    length_mm: f64,
    vias: usize,
    scope: Scope,
    cost: f64,
}

pub(super) struct DetourSearch<'a> {
    pub(super) reference: &'a ReturnPathPreference,
    pub(super) nets: Option<&'a BTreeSet<NetSignalId>>,
    pub(super) layers: Option<&'a [Layer]>,
    /// Copper which has to stay.
    pub(super) fixed: &'a dyn Fn(Uuid) -> bool,
    /// Branches which open less than this stay.
    pub(super) min_opening_mm: f64,
    pub(super) deadline: Instant,
}

fn opened_mm(review: &ReturnPathReview) -> f64 {
    review.summary.penalty_nm as f64 / 1e6
}

fn round(value: f64) -> f64 {
    (value * 1000.).round() / 1000.
}

/// Trace length and number of vias of one net.
fn extent(copper: &BTreeMap<Uuid, Copper>, net: NetSignalId) -> (f64, usize) {
    let own = || copper.values().filter(|item| item.net() == Some(net));
    (
        own().map(Copper::length_mm).sum(),
        own().filter(|item| item.is_via()).count(),
    )
}

fn cost(review: &ReturnPathReview, length_mm: f64, vias: usize) -> f64 {
    opened_mm(review) * EXCHANGE + length_mm + vias as f64 * VIA_MM
}

impl DetourSearch<'_> {
    fn measure(
        &self,
        project: &Project,
        board: BoardId,
    ) -> Result<(ReturnPathReview, Cutters), RoutingError> {
        let board = resolve_board(project, Some(board))?;
        Ok((
            self.reference.measure(project, board)?,
            Cutters::collect(self.reference, project, board)?,
        ))
    }

    /// Improves the copper of `editor`. `after` describes its present state
    /// and follows each accepted detour.
    pub(super) fn run(
        &self,
        editor: &mut ProjectEditor,
        board: BoardId,
        after: &mut RoutingSnapshot,
    ) -> Result<DetourReport, RoutingError> {
        let (mut review, mut cutters) = self.measure(editor.project(), board)?;
        let mut report = DetourReport {
            before: review.critical(editor.project(), &cutters)?,
            ..Default::default()
        };
        // Why the traces and vias which were looked at stay where they are.
        let mut settled: BTreeMap<Uuid, OpeningReason> = BTreeMap::new();
        for _ in 0..MAX_BRANCHES {
            let project = editor.project();
            let model = resolve_board(project, Some(board))?;
            let copper = region::copper(project, model)?;
            let Some(branch) =
                self.next(project, model, &copper, &review, &cutters, &mut settled)?
            else {
                break;
            };
            if Instant::now() >= self.deadline {
                break;
            }
            let (length_mm, vias) = extent(&copper, branch.net);
            let present = cost(&review, length_mm, vias);
            let scopes = self.scopes(project, model, &copper, &branch)?;
            let mut trials = self.trials(editor, board, &copper, &branch, scopes)?;
            report.trials += trials.len();
            for trial in &trials {
                log::debug!(
                    "detour of {}: removed {}, opened {:.3} -> {:.3} mm, length {:.2} -> {:.2} mm, vias {} -> {}, cost {:.2} -> {:.2}",
                    net_name(project, Some(branch.net)),
                    trial.scope.len(),
                    opened_mm(&review),
                    opened_mm(&trial.review),
                    length_mm,
                    trial.length_mm,
                    vias,
                    trial.vias,
                    present,
                    trial.cost,
                );
            }
            trials.retain(|trial| {
                opened_mm(&trial.review) + MIN_GAIN_MM <= opened_mm(&review) && trial.cost < present
            });
            trials.sort_by(|a, b| a.cost.total_cmp(&b.cost));
            let mut accepted = None;
            for mut trial in trials {
                let updated = capture_routing_state(&mut trial.sandbox, board)?;
                let validation = RoutingValidation::compare_candidate(after, &updated);
                if validation.acceptable
                    && validation.new_warning_count == 0
                    && updated.checks.unrouted <= after.checks.unrouted
                {
                    accepted = Some((trial, updated));
                    break;
                }
            }
            let Some((trial, updated)) = accepted else {
                for &object in branch.objects() {
                    settled.insert(object, OpeningReason::NoBetterRoute);
                }
                continue;
            };
            let removed_vias = trial.scope.iter().filter(|id| copper[id].is_via()).count();
            report.moved.push(Detour {
                net: net_name(project, Some(branch.net)),
                removed_traces: trial.scope.len() - removed_vias,
                removed_vias,
                opened_mm: [opened_mm(&review), opened_mm(&trial.review)].map(round),
                length_mm: [length_mm, trial.length_mm].map(round),
                vias: [vias, trial.vias],
            });
            editor.apply_mutations(
                "Reroute below critical nets",
                freeze_mutations(trial.sandbox)?,
            )?;
            rebuild_connectivity(editor, board)?;
            *after = updated;
            let project = editor.project();
            for (id, item) in region::copper(project, resolve_board(project, Some(board))?)? {
                if item.net() == Some(branch.net) && !copper.contains_key(&id) {
                    settled.insert(id, OpeningReason::BestRouteCrosses);
                }
            }
            (review, cutters) = self.measure(editor.project(), board)?;
        }
        report.after = review.critical(editor.project(), &cutters)?;
        report.remaining = remaining(editor.project(), board, &review, &cutters, &settled)?;
        Ok(report)
    }

    /// The branch behind the longest openings which can still move.
    fn next(
        &self,
        project: &Project,
        board: &Board,
        copper: &BTreeMap<Uuid, Copper>,
        review: &ReturnPathReview,
        cutters: &Cutters,
        settled: &mut BTreeMap<Uuid, OpeningReason>,
    ) -> Result<Option<Branch>, RoutingError> {
        let requirements = Requirements::load(project).map_err(Error::from)?;
        let mut branches: Vec<(Branch, f64)> = Vec::new();
        for gap in &review.gaps {
            let mut seen: Vec<Branch> = Vec::new();
            for cutter in cutters.behind(gap) {
                if settled.contains_key(&cutter.object) {
                    continue;
                }
                let Some(net) = cutter.net else {
                    settled.insert(cutter.object, OpeningReason::Fixed);
                    continue;
                };
                if self.reference.signal_nets.contains(&net) {
                    settled.insert(cutter.object, OpeningReason::CriticalNet);
                    continue;
                }
                let branch =
                    Branch::grow(board, copper, cutter.object).filter(|branch| {
                        self.nets.is_none_or(|nets| nets.contains(&net))
                            && branch.traces.iter().chain([&cutter.object]).all(|id| {
                                !(self.fixed)(*id) && !requirements.protects(board.id(), *id)
                            })
                    });
                let Some(branch) = branch else {
                    settled.insert(cutter.object, OpeningReason::Fixed);
                    continue;
                };
                if !seen.contains(&branch) {
                    seen.push(branch);
                }
            }
            for branch in seen {
                match branches.iter_mut().find(|(known, _)| *known == branch) {
                    Some((_, opened)) => *opened += gap.length_mm(),
                    None => branches.push((branch, gap.length_mm())),
                }
            }
        }
        // A via at the end of a branch of traces moves together with it.
        let traces: BTreeSet<_> = branches
            .iter()
            .filter(|(branch, _)| !branch.traces.is_empty())
            .flat_map(|(branch, _)| branch.vias.iter().copied())
            .collect();
        branches.retain(|(branch, _)| {
            !branch.traces.is_empty() || !branch.vias.iter().all(|via| traces.contains(via))
        });
        branches.retain(|(branch, opened)| {
            let long = *opened >= self.min_opening_mm;
            if !long {
                for &object in branch.objects() {
                    settled.insert(object, OpeningReason::TooShort);
                }
            }
            long
        });
        Ok(branches
            .into_iter()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(branch, _)| branch))
    }

    /// Only the traces, and also the vias which exist only for them.
    fn scopes(
        &self,
        project: &Project,
        board: &Board,
        copper: &BTreeMap<Uuid, Copper>,
        branch: &Branch,
    ) -> Result<Vec<Scope>, RoutingError> {
        let requirements = Requirements::load(project).map_err(Error::from)?;
        let fixed = |id: &Uuid| (self.fixed)(*id) || requirements.protects(board.id(), *id);
        let mut generous = branch.traces.clone();
        for via in branch.vias.iter().filter(|via| !fixed(via)) {
            if let Some(leads) = branch.leads(board, copper, *via)
                && !leads.iter().any(fixed)
            {
                generous.insert(*via);
                generous.extend(leads);
            }
        }
        let mut scopes = vec![branch.traces.clone(), generous];
        scopes.retain(|scope| !scope.is_empty());
        scopes.dedup();
        Ok(scopes)
    }

    fn request(
        &self,
        board: BoardId,
        copper: &BTreeMap<Uuid, Copper>,
        branch: &Branch,
        scope: &Scope,
        weight: u32,
    ) -> Autoroute {
        // Keep the width of the longest part. Narrow leads at pads come back
        // as necks.
        let mut widths: BTreeMap<PositiveLength, f64> = BTreeMap::new();
        for item in scope.iter().filter_map(|id| copper.get(id)) {
            if let Some((trace, _)) = item.trace() {
                *widths.entry(trace.width()).or_default() += item.length_mm();
            }
        }
        let width = widths
            .iter()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(width, _)| *width);
        let neck_down = widths
            .keys()
            .next()
            .filter(|&narrow| width.is_some_and(|width| *narrow < width))
            .map(|&width| PadNeckDown {
                width,
                max_length: PositiveLength::new(Length::new(1_000_000)).expect("positive"),
            });
        let via = branch
            .vias
            .iter()
            .find_map(|id| copper.get(id).and_then(Copper::own_via_size));
        Autoroute {
            board: Some(board),
            nets: Some(vec![NetRef::Id(branch.net)]),
            layers: self.layers.map(<[Layer]>::to_vec),
            trace_width: width,
            neck_down,
            via_drill: via.and_then(|(drill, _)| drill),
            via_size: via.and_then(|(_, size)| size),
            pad_escape: true,
            detour_search: true,
            bend_cost: Some(Length::new(BEND_NM)),
            return_path: Some(Box::new(ReturnPathPreference {
                guide: Some(true),
                weight: Some(weight),
                ..self.reference.clone()
            })),
            ..Default::default()
        }
    }

    /// All combinations side by side, each on its own snapshot.
    fn trials(
        &self,
        editor: &ProjectEditor,
        board: BoardId,
        copper: &BTreeMap<Uuid, Copper>,
        branch: &Branch,
        scopes: Vec<Scope>,
    ) -> Result<Vec<Trial>, RoutingError> {
        let mut jobs = Vec::new();
        for scope in scopes {
            for weight in WEIGHTS {
                jobs.push(Job {
                    sandbox: ProjectEditor::with_source(
                        editor.project().snapshot().map_err(Error::from)?,
                        Arc::clone(editor.source()),
                    ),
                    board,
                    net: branch.net,
                    before: copper,
                    request: self.request(board, copper, branch, &scope, weight),
                    scope: scope.clone(),
                    reference: self.reference,
                    deadline: self.deadline,
                });
            }
        }
        std::thread::scope(|threads| {
            let running: Vec<_> = jobs
                .into_iter()
                .map(|job| threads.spawn(|| job.run()))
                .collect();
            running
                .into_iter()
                .map(|thread| {
                    thread.join().unwrap_or_else(|_| {
                        Err(RoutingError::Refused("A detour search stopped.".into()))
                    })
                })
                .collect()
        })
    }
}

/// One combination of removed copper and search price on its own snapshot.
struct Job<'a> {
    sandbox: ProjectEditor,
    board: BoardId,
    net: NetSignalId,
    before: &'a BTreeMap<Uuid, Copper>,
    scope: Scope,
    request: Autoroute,
    reference: &'a ReturnPathPreference,
    deadline: Instant,
}

impl Job<'_> {
    /// Takes the scope out, routes the net again and measures the new fill.
    fn run(self) -> Result<Trial, RoutingError> {
        let Self {
            mut sandbox,
            board,
            before,
            scope,
            deadline,
            ..
        } = self;
        let selection = {
            let model = resolve_board(sandbox.project(), Some(board))?;
            region::select_copper(model, before, &scope)?
        };
        sandbox.execute(RipUp { board, selection })?;
        sandbox
            .update_derived_data(|project| project.rebuild_planes(board, None))?
            .map_err(Error::from_export)?;
        sandbox.execute_atomic("Reroute below critical nets", |tx| {
            self.request
                .execute_with_branches(tx, &[], None, || Instant::now() >= deadline)
        })?;
        rebuild_connectivity(&mut sandbox, board)?;
        let project = sandbox.project();
        let model = resolve_board(project, Some(board))?;
        let copper = region::copper(project, model)?;
        region::ensure_preserved_copper(before, &copper, &scope)?;
        let review = self.reference.measure(project, model)?;
        let (length_mm, vias) = extent(&copper, self.net);
        Ok(Trial {
            cost: cost(&review, length_mm, vias),
            sandbox,
            review,
            length_mm,
            vias,
            scope,
        })
    }
}

/// Groups the openings by the net behind them.
fn remaining(
    project: &Project,
    board: BoardId,
    review: &ReturnPathReview,
    cutters: &Cutters,
    settled: &BTreeMap<Uuid, OpeningReason>,
) -> Result<Vec<Opening>, RoutingError> {
    let model = resolve_board(project, Some(board))?;
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for gap in &review.gaps {
        // A trace and its via can open the same place for different reasons.
        // The first one tells most about the net.
        let mut causes: BTreeMap<Option<NetSignalId>, OpeningReason> = BTreeMap::new();
        for cutter in cutters.behind(gap) {
            let reason = settled.get(&cutter.object).copied();
            let reason = reason.unwrap_or(OpeningReason::NotTried);
            causes
                .entry(cutter.net)
                .and_modify(|known| *known = reason.min(*known))
                .or_insert(reason);
        }
        if causes.is_empty() {
            groups
                .entry((None, OpeningReason::NoTrace))
                .or_default()
                .push(gap);
        }
        for cause in causes {
            groups.entry(cause).or_default().push(gap);
        }
    }
    let mut openings: Vec<_> = groups
        .into_iter()
        .map(|((net, reason), gaps)| Opening {
            enclosed: net
                .map(|net| {
                    let below = gaps.iter().map(|gap| gap.net_id).collect();
                    enclosed(project, model, net, &below)
                })
                .unwrap_or_default(),
            net: (reason != OpeningReason::NoTrace).then(|| net_name(project, net)),
            below: gaps
                .iter()
                .map(|gap| gap.net.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            opened_mm: round(gaps.iter().map(|gap| gap.length_mm()).sum()),
            at_mm: longest_center(gaps.iter().copied()).map(|at| {
                let (x, y) = at.to_mm();
                (round(x), round(y))
            }),
            reason,
        })
        .collect();
    openings.sort_by(|a, b| b.opened_mm.total_cmp(&a.opened_mm));
    Ok(openings)
}

/// The pins of `net` at parts where a trace of a critical net runs from pin to
/// pin.
fn enclosed(
    project: &Project,
    board: &Board,
    net: NetSignalId,
    critical: &BTreeSet<NetSignalId>,
) -> Vec<EnclosedPin> {
    let name = |anchor| anchor_name(project, board.id(), anchor);
    let mut found = BTreeSet::new();
    for segment in board.net_segments().values() {
        if !segment.net().is_some_and(|net| critical.contains(&net)) {
            continue;
        }
        for trace in segment.traces().values() {
            let (from, to) = (trace.p1(), trace.p2());
            let (
                TraceAnchor::FootprintPad { device, .. },
                TraceAnchor::FootprintPad { device: other, .. },
            ) = (from, to)
            else {
                continue;
            };
            let part = board.device(ComponentInstanceId(device));
            let Some(part) = part.filter(|_| device == other) else {
                continue;
            };
            let pads = part.pads(project.library(), project.circuit());
            for pad in pads.into_iter().flatten().filter(|p| p.net() == Some(net)) {
                let mut joined = [name(from), name(to)];
                joined.sort();
                found.insert(EnclosedPin {
                    pin: name(pad.trace_anchor()),
                    joined,
                });
            }
        }
    }
    found.into_iter().collect()
}
