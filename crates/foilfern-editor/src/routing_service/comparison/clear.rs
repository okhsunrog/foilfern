//! Moves the copper of a chosen candidate out from below the critical nets.
//! The searches route one net after the other and cannot see all openings in
//! advance. Only copper of the candidate itself moves.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use foilfern_core::project::NetSignalId;

use super::{ComparisonEntry, Search, TracePreference, copper_cost};
use crate::commands::{ReturnPathPreference, resolve_board};
use crate::routing_service::detour::DetourSearch;
use crate::routing_service::{
    RoutingCandidate, RoutingCandidateDetails, RoutingError, RoutingSource,
};
use crate::routing_validation::{RoutingSnapshot, capture_routing_state};

/// Shorter openings, mostly of single vias, do not repay the search here.
const MIN_OPENING_MM: f64 = 0.5;
/// Time after the comparison.
const MAX_TIME: Duration = Duration::from_secs(30);

/// Whether something else than pads and edges can be behind the openings.
fn exposed(entry: &ComparisonEntry) -> bool {
    match &entry.return_path {
        Some(summary) => summary.uncovered_nm as f64 / 1e6 >= MIN_OPENING_MM,
        None => entry
            .critical_return
            .iter()
            .any(|net| !net.opened_by.is_empty() && net.uncovered_mm >= MIN_OPENING_MM),
    }
}

pub(super) fn below_critical_nets(
    search: &Search,
    source: &RoutingSource,
    before: &RoutingSnapshot,
    critical: &BTreeSet<NetSignalId>,
    preferences: &[TracePreference],
    candidate: RoutingCandidate,
    mut entry: ComparisonEntry,
) -> Result<(RoutingCandidate, ComparisonEntry), RoutingError> {
    let board = candidate.info.board;
    let RoutingCandidateDetails::Builtin { request, .. } = &candidate.info.details else {
        return Ok((candidate, entry));
    };
    if !entry.acceptable
        || !search.has_time()
        || request.region.is_some()
        || !exposed(&entry)
        || request
            .return_path
            .as_ref()
            .is_some_and(|target| target.guide == Some(false))
    {
        return Ok((candidate, entry));
    }
    let mut trial = source.fork()?;
    trial.refill = candidate.info.refill.clone();
    trial
        .sandbox
        .apply_mutations("Replay routing candidate", candidate.mutations.clone())?;
    let project = trial.sandbox.project();
    let reference = match request.return_path.as_deref() {
        Some(target) => Some(target.clone()),
        None => ReturnPathPreference::of_board(
            project,
            resolve_board(project, Some(board))?,
            &request.critical_signals(project, board)?,
        )?,
    };
    let Some(reference) = reference else {
        return Ok((candidate, entry));
    };
    let mut after = capture_routing_state(&mut trial.sandbox, board)?;
    let report = DetourSearch {
        reference: &reference,
        nets: None,
        layers: request.layers.as_deref(),
        fixed: &|id| search.existing(id),
        min_opening_mm: MIN_OPENING_MM,
        deadline: search.deadline().min(Instant::now() + MAX_TIME),
    }
    .run(&mut trial.sandbox, board, &mut after)?;
    if report.moved.is_empty() {
        entry.detours = Some(report);
        return Ok((candidate, entry));
    }
    let thermal_relief = match &search.relief {
        Some(plan) => {
            let review = plan.review(search, critical, &mut trial.sandbox, board, &mut after)?;
            if review.unresolved > entry.thermal_risks() {
                return Ok((candidate, entry));
            }
            Some(review)
        }
        None => None,
    };
    let project = trial.sandbox.project();
    let (vias, trace_length_mm) = copper_cost(project, board)?;
    let trace_preferences: Vec<_> = preferences
        .iter()
        .map(|preference| preference.measure(project, board))
        .collect::<Result<_, _>>()?;
    let unmet = |results: &[super::TracePreferenceResult]| {
        results.iter().filter(|result| !result.met).count()
    };
    if unmet(&trace_preferences) > unmet(&entry.trace_preferences) {
        return Ok((candidate, entry));
    }
    entry.non_connectivity_errors = after.non_connectivity_errors();
    entry.critical_unrouted = after.unrouted_on(critical);
    let selected_unrouted = search.selected_gaps(&after);
    let details = candidate.info.details.clone();
    let candidate = trial.freeze(board, details, before.clone(), after)?;
    let info = candidate.info();
    let entry = ComparisonEntry {
        candidate: info.candidate,
        thermal_relief,
        return_path: info.return_path.as_ref().map(|r| r.summary.clone()),
        critical_return: info.critical_return.clone(),
        detours: Some(report),
        selected_unrouted: Some(selected_unrouted),
        new_warnings: Some(info.validation.new_warning_count),
        narrowed_supplies: info.validation.narrowed_supplies.clone(),
        spare_copper: info.validation.spare_copper.clone(),
        long_nets: info.validation.long_nets.clone(),
        acceptable: info.validation.acceptable,
        new_error_count: info.validation.new_error_count,
        regressed_nets: info.validation.unrouted_regressions.len(),
        after: info.validation.after.clone(),
        open_connections: info.validation.open_connections.clone(),
        vias,
        trace_length_mm,
        trace_preferences,
        ..entry
    };
    Ok((candidate, entry))
}
