//! Compare builtin search settings against one immutable board baseline.

use std::collections::BTreeSet;
use std::time::Instant;

mod alignment;
mod automatic;
mod clear;
mod finish;
mod relief;
pub use automatic::AutomaticRouting;
use automatic::{AutomaticReport, Search};

use foilfern_core::project::board::TracePath;
use foilfern_core::project::{BoardId, ComponentInstanceId, NetSignalId, Project};
use foilfern_core::types::{Length, Uuid};
use serde::Serialize;

use super::{
    DetourReport, RoutingCandidate, RoutingCandidateDetails, RoutingError, RoutingService,
    RoutingSource,
};
use crate::commands::{Autoroute, RoutingOrder, RoutingPairResult, resolve_board};
use crate::routing_validation::RoutingCheckSummary;
use crate::{Error, ProjectEditor};

#[derive(Debug)]
pub struct RoutingComparisonJob {
    source: RoutingSource,
    request: Autoroute,
    plan: ComparisonPlan,
    trace_preferences: Vec<TracePreference>,
}

#[derive(Debug)]
enum ComparisonPlan {
    Explicit(Vec<RoutingTrial>),
    Automatic(AutomaticRouting),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RoutingTrial {
    pub order: RoutingOrder,
    pub via_cost: Option<Length>,
}

/// A soft target on the shortest anchored trace path between two pads.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct TracePreference {
    pub net: NetSignalId,
    pub from: (ComponentInstanceId, Uuid),
    pub to: (ComponentInstanceId, Uuid),
    #[serde(rename = "max_length_mm", serialize_with = "serialize_length_mm")]
    pub max_length: Option<Length>,
    pub max_layer_changes: Option<usize>,
}

fn serialize_length_mm<S: serde::Serializer>(
    length: &Option<Length>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    length.map(Length::to_mm).serialize(serializer)
}

#[derive(Debug, Clone, Serialize)]
pub struct TracePreferenceResult {
    pub length_mm: Option<f64>,
    pub layer_changes: Option<usize>,
    pub met: bool,
}

impl TracePreference {
    pub(super) fn measure(
        self,
        project: &Project,
        board: BoardId,
    ) -> Result<TracePreferenceResult, Error> {
        let path = project
            .trace_path(board, self.net, self.from, self.to)
            .map_err(Error::from_export)?;
        let met = path.as_ref().is_some_and(|path| self.met_by(path));
        Ok(TracePreferenceResult {
            length_mm: path.as_ref().map(|path| path.length_mm),
            layer_changes: path.map(|path| path.layer_changes),
            met,
        })
    }

    fn met_by(self, path: &TracePath) -> bool {
        self.max_length
            .is_none_or(|limit| path.length_mm <= limit.to_mm())
            && self
                .max_layer_changes
                .is_none_or(|limit| path.layer_changes <= limit)
    }
}

/// Detached results awaiting publication together to the original session.
#[derive(Debug)]
pub struct RoutingTrials {
    before: RoutingCheckSummary,
    automatic: Option<AutomaticReport>,
    trace_preferences: Vec<TracePreference>,
    candidates: Vec<(RoutingCandidate, ComparisonEntry)>,
}

#[derive(Debug, Serialize)]
pub struct RoutingComparison {
    pub project: Uuid,
    pub board: BoardId,
    pub base_revision: u64,
    pub baseline_reused: bool,
    pub before: RoutingCheckSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic: Option<AutomaticReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trace_preferences: Vec<TracePreference>,
    pub recommended: Option<Uuid>,
    pub candidates: Vec<ComparisonEntry>,
}

#[derive(Debug, Serialize)]
pub struct ComparisonEntry {
    pub candidate: Uuid,
    /// Board-wide trace and via dimensions raised to a rule minimum.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rule_adjustments: Vec<crate::commands::RuleAdjustment>,
    pub order: RoutingOrder,
    pub via_cost_mm: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_unrouted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_warnings: Option<usize>,
    /// Places where this candidate cuts much of the copper of a supply. They
    /// count for the ranking after the open connections.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub narrowed_supplies: Vec<crate::routing_validation::SupplyWidth>,
    /// Dead ends and second ways which this candidate leaves on finished nets.
    /// Removing them needs no new search, so they do not change the ranking.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub spare_copper: Vec<crate::routing_validation::SpareTrace>,
    /// Finished nets which this candidate leads a long way around.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub long_nets: Vec<crate::routing_validation::LongNet>,
    pub acceptable: bool,
    pub new_error_count: usize,
    pub non_connectivity_errors: usize,
    pub critical_unrouted: usize,
    pub regressed_nets: usize,
    pub after: RoutingCheckSummary,
    pub vias: usize,
    /// Total length of actual trace centerlines, including existing traces.
    /// Missing if an anchor cannot be resolved.
    pub trace_length_mm: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trace_preferences: Vec<TracePreferenceResult>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pair_results: Vec<RoutingPairResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_relief: Option<relief::Review>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_path: Option<crate::commands::ReturnPathSummary>,
    /// Pour below the critical nets and pairs without a return_path request.
    /// It does not change the ranking.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub critical_return: Vec<crate::commands::CriticalReturn>,
    /// Copper of this candidate moved out from below the critical nets after
    /// the comparison. All other numbers here include it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detours: Option<DetourReport>,
    /// Nets still open after the final plane fill, with sampled connections.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub open_connections: Vec<crate::routing_validation::RoutingRegression>,
    /// Exceeds the automatic detour budget; kept only as an alternative.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub excessive_detour: bool,
    /// Roles among comparable automatic alternatives (`keep` above one):
    /// `fewest_vias`, `shortest` or `balanced`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tradeoff: Vec<&'static str>,
}

impl ComparisonEntry {
    fn thermal_risks(&self) -> usize {
        self.thermal_relief.as_ref().map_or(0, |r| r.unresolved)
    }

    fn unmet_preferences(&self) -> usize {
        self.trace_preferences.iter().filter(|p| !p.met).count()
            + self
                .pair_results
                .iter()
                .filter(|p| p.coupled.is_none())
                .count()
    }

    /// Everything in the rank except the via and detour tradeoff.
    fn quality(&self) -> impl Ord + '_ {
        (
            !self.acceptable,
            self.new_error_count,
            self.non_connectivity_errors,
            (self.regressed_nets, self.thermal_risks()),
            self.critical_unrouted,
            self.selected_unrouted,
            self.after.unrouted,
            (self.narrowed_supplies.len(), self.unmet_preferences()),
            self.new_warnings,
            self.return_path
                .as_ref()
                .map(|r| (r.penalty_nm, r.total_nm)),
        )
    }

    fn length(&self) -> f64 {
        self.trace_length_mm.unwrap_or(f64::INFINITY)
    }

    fn rank(&self) -> impl Ord + '_ {
        (
            !self.acceptable,
            self.new_error_count,
            self.non_connectivity_errors,
            (self.regressed_nets, self.thermal_risks()),
            self.critical_unrouted,
            self.selected_unrouted,
            self.after.unrouted,
            (self.narrowed_supplies.len(), self.unmet_preferences()),
            self.new_warnings,
            self.return_path
                .as_ref()
                .map(|r| (r.penalty_nm, r.total_nm)),
            self.excessive_detour,
            self.vias,
        )
    }
}

/// Keep the ranked best candidate plus the extremes of the via/length
/// tradeoff among candidates of equal quality, then label their roles.
/// `candidates` is sorted by rank.
fn select_tradeoffs(candidates: &mut Vec<(RoutingCandidate, ComparisonEntry)>, keep: usize) {
    if candidates.is_empty() {
        return;
    }
    let comparable: Vec<usize> = (0..candidates.len())
        .filter(|&i| candidates[i].1.quality() == candidates[0].1.quality())
        .collect();
    let by = |key: &dyn Fn(&ComparisonEntry) -> (usize, f64)| {
        comparable.iter().copied().min_by(|&a, &b| {
            let (ka, kb) = (key(&candidates[a].1), key(&candidates[b].1));
            ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
        })
    };
    let fewest = by(&|e| (e.vias, e.length()));
    let shortest = by(&|e| (0, e.length()));
    // Another comparable candidate is at least as good in both measures.
    let dominated: Vec<bool> = (0..candidates.len())
        .map(|i| {
            let a = &candidates[i].1;
            comparable.iter().any(|&j| {
                let b = &candidates[j].1;
                j != i
                    && b.vias <= a.vias
                    && b.length() <= a.length()
                    && (b.vias < a.vias || b.length() < a.length())
            })
        })
        .collect();
    let mut chosen = vec![0];
    for index in [shortest, fewest].into_iter().flatten() {
        if chosen.len() < keep && !chosen.contains(&index) {
            chosen.push(index);
        }
    }
    let (front, rest): (Vec<usize>, Vec<usize>) =
        comparable.iter().copied().partition(|&i| !dominated[i]);
    for index in front.into_iter().chain(rest).chain(0..candidates.len()) {
        if chosen.len() < keep && !chosen.contains(&index) {
            chosen.push(index);
        }
    }
    let mut kept = Vec::with_capacity(chosen.len());
    let mut slots: Vec<_> = std::mem::take(candidates).into_iter().map(Some).collect();
    for &index in &chosen {
        let (candidate, mut entry) = slots[index].take().expect("indices are distinct");
        if comparable.contains(&index) {
            if Some(index) == fewest {
                entry.tradeoff.push("fewest_vias");
            }
            if Some(index) == shortest {
                entry.tradeoff.push("shortest");
            }
            if entry.tradeoff.is_empty() {
                entry.tradeoff.push(if dominated[index] {
                    "dominated"
                } else {
                    "balanced"
                });
            }
        }
        kept.push((candidate, entry));
    }
    *candidates = kept;
}

impl RoutingService {
    pub fn prepare_comparison(
        &self,
        editor: &ProjectEditor,
        request: Autoroute,
        orders: Vec<RoutingOrder>,
    ) -> Result<RoutingComparisonJob, RoutingError> {
        self.prepare_comparison_trials(
            editor,
            request,
            orders
                .into_iter()
                .map(|order| RoutingTrial {
                    order,
                    via_cost: None,
                })
                .collect(),
        )
    }

    pub fn prepare_comparison_trials(
        &self,
        editor: &ProjectEditor,
        request: Autoroute,
        trials: Vec<RoutingTrial>,
    ) -> Result<RoutingComparisonJob, RoutingError> {
        let default = foilfern_autoroute::RoutingRules::default().via_cost;
        let settings = trials.iter().map(|trial| {
            (
                trial.order,
                trial.via_cost.or(request.via_cost).unwrap_or(default),
            )
        });
        if !(2..=3).contains(&trials.len())
            || settings.collect::<BTreeSet<_>>().len() != trials.len()
        {
            return Err(Error::InvalidArgument(
                "Choose two or three distinct combinations of routing order and via cost.".into(),
            )
            .into());
        }
        Ok(RoutingComparisonJob {
            source: self.capture_source(editor, trials.len())?,
            request,
            plan: ComparisonPlan::Explicit(trials),
            trace_preferences: Vec::new(),
        })
    }

    /// Check all candidates before publishing any, including after races for
    /// capacity or edits while the worker was running.
    pub fn retain_comparison(
        &mut self,
        project: &Project,
        trials: RoutingTrials,
    ) -> Result<RoutingComparison, RoutingError> {
        for (candidate, _) in &trials.candidates {
            self.check_source(project, candidate)?;
        }
        self.check_capacity(trials.candidates.len())?;
        self.remember_baseline(&trials.candidates[0].0);
        let info = trials.candidates[0].0.info();
        let recommended = trials
            .candidates
            .iter()
            .map(|(_, entry)| entry)
            .find(|entry| {
                entry.acceptable
                    && entry.regressed_nets == 0
                    && entry.thermal_risks() == 0
                    && !entry.excessive_detour
                    && (trials.automatic.is_none() || entry.after.unrouted < trials.before.unrouted)
            })
            .map(|entry| entry.candidate);
        Ok(RoutingComparison {
            project: info.project,
            board: info.board,
            base_revision: info.base_revision,
            baseline_reused: info.baseline_reused,
            before: trials.before,
            automatic: trials.automatic,
            trace_preferences: trials.trace_preferences,
            recommended,
            candidates: trials
                .candidates
                .into_iter()
                .map(|(candidate, entry)| {
                    self.candidates.insert(entry.candidate, candidate);
                    entry
                })
                .collect(),
        })
    }
}

impl RoutingComparisonJob {
    /// Set the same bounded plane-net recovery budget for every order.
    pub fn with_refill_passes(mut self, passes: usize) -> Result<Self, RoutingError> {
        self.source.set_refill_passes(passes)?;
        Ok(self)
    }

    pub fn with_trace_preferences(mut self, preferences: Vec<TracePreference>) -> Self {
        self.trace_preferences = preferences;
        self
    }

    /// Fork the same detached source for each trial, including derived state.
    pub fn run(mut self) -> Result<RoutingTrials, RoutingError> {
        let started = Instant::now();
        let source = &mut self.source;
        let board = resolve_board(source.sandbox.project(), self.request.board)?.id();
        let before = source.capture_before(board)?;
        let (mut requests, mut automatic, keep) = match self.plan {
            ComparisonPlan::Explicit(trials) => {
                let keep = trials.len();
                let requests = trials
                    .into_iter()
                    .map(|settings| Autoroute {
                        order: Some(settings.order),
                        via_cost: settings.via_cost.or(self.request.via_cost),
                        ..self.request.clone()
                    })
                    .collect();
                (requests, None, keep)
            }
            ComparisonPlan::Automatic(options) => {
                let mut search = Search::new(
                    options,
                    started,
                    source.sandbox.project(),
                    board,
                    &self.request,
                )?;
                search.adapt(source.sandbox.project(), board, &mut self.request)?;
                let order = if self.request.pad_escape {
                    RoutingOrder::ConstrainedFirst
                } else {
                    RoutingOrder::ShortestFirst
                };
                (
                    search.initial_requests(
                        Autoroute {
                            order: Some(order),
                            ..self.request
                        },
                        resolve_board(source.sandbox.project(), Some(board))?,
                    ),
                    Some(search),
                    options.keep,
                )
            }
        };
        // The adaptive setup can introduce critical nets. Measure exactly
        // the priority set used by the attempts, including on later trials.
        let critical = requests
            .first()
            .map(|r| r.critical_net_ids(source.sandbox.project(), board))
            .transpose()?
            .unwrap_or_default();
        let mut candidates = Vec::with_capacity(keep);
        let mut index = 0;
        while let Some(request) = requests.get(index).cloned() {
            let trial_start = Instant::now();
            index += 1;
            let order = request
                .order
                .expect("all comparison requests set an explicit order");
            let mut trial = source.fork()?;
            trial
                .sandbox
                .update_derived_data(|project| project.rebuild_planes(board, None))?
                .map_err(Error::from_export)?;
            if let Some(search) = &automatic {
                let targets = search.initial_plane_nets(
                    resolve_board(trial.sandbox.project(), Some(board))?,
                    &request,
                );
                trial.anchor_inner_planes(board, &request, targets)?;
                let surface = search
                    .surface_fanout_nets(resolve_board(trial.sandbox.project(), Some(board))?);
                trial.anchor_surface_lands(board, &request, surface)?;
            }
            let via_cost_mm = request
                .via_cost
                .unwrap_or_else(|| foilfern_autoroute::RoutingRules::default().via_cost)
                .to_mm();
            let mut details =
                RoutingCandidateDetails::run_builtin(&mut trial.sandbox, board, request)?;
            let mut after = trial.check_after(board, &before, &details, automatic.is_some())?;
            if let Some(search) = &automatic
                && search.has_time()
            {
                alignment::polish(search, &mut trial.sandbox, board, &mut details, &mut after)?;
                finish::polish(search, &mut trial.sandbox, board, &mut details, &mut after)?;
            }
            let thermal_relief = if let Some(search) = &automatic
                && let Some(plan) = &search.relief
            {
                Some(plan.review(search, &critical, &mut trial.sandbox, board, &mut after)?)
            } else {
                None
            };
            let non_connectivity_errors = after.non_connectivity_errors();
            let critical_unrouted = after.unrouted_on(&critical);
            let (vias, trace_length_mm) = copper_cost(trial.sandbox.project(), board)?;
            let trace_preferences = self
                .trace_preferences
                .iter()
                .map(|preference| preference.measure(trial.sandbox.project(), board))
                .collect::<Result<_, _>>()?;
            let selected_unrouted = automatic
                .as_ref()
                .map(|search| search.selected_gaps(&after));
            let added = automatic
                .as_ref()
                .map(|search| search.measure(trial.sandbox.project(), board))
                .transpose()?;
            let candidate = trial.freeze(board, details, before.clone(), after)?;
            let info = candidate.info();
            let mut entry = ComparisonEntry {
                open_connections: info.validation.open_connections.clone(),
                excessive_detour: false,
                tradeoff: Vec::new(),
                rule_adjustments: match &info.details {
                    RoutingCandidateDetails::Builtin { routing, .. } => {
                        routing.rule_adjustments.clone()
                    }
                    _ => Vec::new(),
                },
                thermal_relief,
                candidate: info.candidate,
                return_path: info.return_path.as_ref().map(|r| r.summary.clone()),
                critical_return: info.critical_return.clone(),
                detours: None,
                pair_results: match &info.details {
                    RoutingCandidateDetails::Builtin { routing, .. } => {
                        routing.pair_results.clone()
                    }
                    _ => Vec::new(),
                },
                order,
                attempt: automatic.as_ref().map(|_| index),
                selected_unrouted,
                new_warnings: automatic
                    .as_ref()
                    .map(|_| info.validation.new_warning_count),
                narrowed_supplies: info.validation.narrowed_supplies.clone(),
                spare_copper: info.validation.spare_copper.clone(),
                long_nets: info.validation.long_nets.clone(),
                via_cost_mm,
                acceptable: info.validation.acceptable,
                new_error_count: info.validation.new_error_count,
                non_connectivity_errors,
                critical_unrouted,
                regressed_nets: info.validation.unrouted_regressions.len(),
                after: info.validation.after.clone(),
                vias,
                trace_length_mm,
                trace_preferences,
            };
            let retain = if let (Some(search), Some(added)) = (&mut automatic, added) {
                let within_budget = search.record(
                    &mut requests,
                    &entry,
                    info,
                    added,
                    trial_start.elapsed(),
                    search.selected_gaps(&before),
                );
                entry.excessive_detour = !within_budget;
                // Several slots also show longer alternatives, never recommended.
                within_budget || keep > 1
            } else {
                true
            };
            if retain {
                candidates.push((candidate, entry));
            }
            // Stable sort: preserve caller order when measured scores tie.
            candidates.sort_by(|(_, a), (_, b)| {
                a.rank().cmp(&b.rank()).then_with(|| {
                    a.trace_length_mm
                        .unwrap_or(f64::INFINITY)
                        .total_cmp(&b.trace_length_mm.unwrap_or(f64::INFINITY))
                })
            });
            if automatic.is_none() || keep == 1 {
                candidates.truncate(keep);
            }
            if automatic.as_ref().is_some_and(Search::stopped) {
                break;
            }
        }
        if automatic.is_some() && keep > 1 {
            select_tradeoffs(&mut candidates, keep);
        }
        if let Some(search) = &automatic {
            candidates = candidates
                .into_iter()
                .map(|(candidate, entry)| {
                    clear::below_critical_nets(
                        search,
                        &self.source,
                        &before,
                        &critical,
                        &self.trace_preferences,
                        candidate,
                        entry,
                    )
                })
                .collect::<Result<_, _>>()?;
        }
        Ok(RoutingTrials {
            automatic: automatic.map(Search::report),
            before: before.checks,
            trace_preferences: self.trace_preferences,
            candidates,
        })
    }
}

pub(super) fn copper_cost(
    project: &Project,
    board: BoardId,
) -> Result<(usize, Option<f64>), Error> {
    let board = resolve_board(project, Some(board))?;
    let mut length_nm = Some(0_i128);
    let mut vias = 0;
    for segment in board.net_segments().values() {
        vias += segment.vias().len();
        for trace in segment.traces().values() {
            length_nm = length_nm.and_then(|total| {
                let position = |anchor| {
                    board.anchor_position(segment, anchor, project.library(), project.circuit())
                };
                let delta = position(trace.p1())? - position(trace.p2())?;
                Some(total + i128::from(delta.length().to_nm()))
            });
        }
    }
    Ok((vias, length_nm.map(|nm| nm as f64 / 1_000_000.0)))
}
