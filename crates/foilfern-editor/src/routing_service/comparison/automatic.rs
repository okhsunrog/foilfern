//! Bounded builtin alternatives on the same board. No upstream counterpart.
//! Search costs can change. Physical rules, net permissions, priority tiers,
//! allowed layers and exclusions are inherited from the initial request.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::{BoardId, NetSignalId, Project, board::Board};
use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};
use foilfern_i18n::tr;
use serde::Serialize;

use super::{ComparisonEntry, ComparisonPlan, RoutingComparisonJob, relief};
use crate::commands::{Autoroute, RoutingEffort, RoutingOrder, resolve_board, resolve_net};
use crate::routing_service::{
    RoutingCandidateDetails, RoutingCandidateInfo, RoutingError, RoutingService, region,
};
use crate::routing_validation::RoutingSnapshot;
use crate::{Error, ProjectEditor};

mod adaptive;
use adaptive::InferredSettings;

#[derive(Debug, Clone, Copy)]
pub struct AutomaticRouting {
    /// Let the initial search infer a strategy from an unwired board.
    pub adapt: bool,
    pub max_trials: usize,
    pub max_time: Duration,
    pub keep: usize,
    /// Allow a second via price when the caller supplied no explicit price.
    pub adaptive_via_cost: bool,
    /// Use short connections to the inner planes before signal fanout.
    /// When omitted only repeat a failed plane net on a later trial.
    pub plane_fanout: Option<bool>,
}

impl Default for AutomaticRouting {
    fn default() -> Self {
        Self {
            adapt: true,
            max_trials: 5,
            max_time: Duration::from_secs(120),
            keep: 1,
            adaptive_via_cost: false,
            plane_fanout: None,
        }
    }
}

impl RoutingService {
    pub fn prepare_automatic_comparison(
        &self,
        editor: &ProjectEditor,
        request: Autoroute,
        options: AutomaticRouting,
    ) -> Result<RoutingComparisonJob, RoutingError> {
        if request.order.is_some()
            || !(1..=8).contains(&options.max_trials)
            || !(1..=3).contains(&options.keep)
            || options.keep > options.max_trials
            || options.max_time < Duration::from_millis(1)
            || options.max_time > Duration::from_secs(300)
        {
            return Err(Error::InvalidArgument(tr!(
                "Autorouter",
                "Automatic comparison selects the order. Choose 1–8 trials, 1–3 retained candidates within that count and a budget of 1–300000 ms."
            )).into());
        }
        Ok(RoutingComparisonJob {
            source: self.capture_source(editor, options.keep)?,
            request,
            plan: ComparisonPlan::Automatic(options),
            trace_preferences: Vec::new(),
        })
    }
}

#[derive(Debug, Serialize)]
pub struct AutomaticReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inferred: Option<InferredSettings>,
    pub max_trials: usize,
    pub max_time_ms: u128,
    pub keep: usize,
    pub elapsed_ms: u128,
    pub stop_reason: StopReason,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    TargetReached,
    NoSelectedGaps,
    TrialLimit,
    TimeLimit,
    Exhausted,
}

/// Keep evidence for discarded trials without handing out unusable candidate IDs.
#[derive(Debug, Serialize)]
pub struct Attempt {
    pub attempt: usize,
    pub elapsed_ms: u128,
    pub order: RoutingOrder,
    pub grid_pitch_mm: f64,
    pub via_cost_mm: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bend_cost_mm: Option<f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub layer_cost_percent: BTreeMap<Layer, u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers: Option<Vec<Layer>>,
    pub effort: RoutingEffort,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_plane_taps: Option<usize>,
    /// Some(false) is the analytic-only control on explicitly paired nets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_detours_enabled: Option<bool>,
    pub optimize_vias: bool,
    pub negotiated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_relief: Option<relief::Review>,
    /// A price experiment may pass DRC yet lose to its starting solution.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub excessive_detour: bool,
    pub acceptable: bool,
    pub new_errors: usize,
    pub new_warnings: usize,
    pub regressed_nets: usize,
    pub critical_unrouted: usize,
    pub selected_unrouted: usize,
    pub unrouted: usize,
    pub unmet_preferences: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_path: Option<crate::commands::ReturnPathSummary>,
    pub added: AddedCopper,
}

#[derive(Debug, Default, Serialize)]
pub struct AddedCopper {
    /// New foreign trace length on layers with a board-sized plane.
    /// This is a risk indicator, not an estimate of copper removed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plane_layers: Vec<PlaneLayerUse>,
    pub traces: usize,
    pub vias: usize,
    /// Non-collinear pairs of new traces at degree-two junctions.
    pub bends: usize,
    pub length_mm: BTreeMap<Layer, f64>,
}

#[derive(Debug, Serialize)]
pub struct PlaneLayerUse {
    pub layer: Layer,
    pub net: NetSignalId,
    pub name: String,
    pub foreign_trace_mm: f64,
}

#[derive(Default)]
struct Pours {
    large: BTreeMap<Layer, NetSignalId>,
    dedicated: BTreeSet<Layer>,
    prefer: Option<Layer>,
}

impl Pours {
    fn opposite_surfaces(&self) -> bool {
        self.prefer.is_some()
            && self
                .large
                .get(&Layer::TOP_COPPER)
                .zip(self.large.get(&Layer::BOT_COPPER))
                .is_some_and(|(a, b)| a != b)
    }

    fn inspect(board: &Board) -> Self {
        let mut pours = Self::default();
        let outside = board
            .polygons()
            .values()
            .filter(|p| p.layer() == Layer::BOARD_OUTLINES)
            .map(|p| p.path().calc_area_of_straight_segments().abs())
            .fold(0., f64::max);
        if outside <= 0. {
            return pours;
        }
        let mut areas = BTreeMap::new();
        for plane in board.planes().values() {
            let Some(net) = plane.net() else { continue };
            let area = plane.outline().calc_area_of_straight_segments().abs();
            let layer = plane.layer();
            if area >= outside * 0.8 && area > areas.get(&layer).copied().unwrap_or_default() {
                areas.insert(layer, area);
                pours.large.insert(layer, net);
            }
        }
        let mut occupied = BTreeMap::<Layer, usize>::new();
        for seg in board.net_segments().values() {
            for trace in seg.traces().values() {
                *occupied.entry(trace.layer()).or_default() += 1;
            }
        }
        for &layer in pours.large.keys() {
            if layer.is_inner() && !occupied.contains_key(&layer) {
                pours.dedicated.insert(layer);
            }
        }
        // On two layers preserve the broader pour, preferring the
        // less populated face when they occupy the same area.
        if board.copper_layers().len() == 2 {
            pours.prefer = areas.keys().copied().max_by(|a, b| {
                areas[a]
                    .total_cmp(&areas[b])
                    .then_with(|| occupied.get(b).cmp(&occupied.get(a)))
                    .then_with(|| (*a == Layer::BOT_COPPER).cmp(&(*b == Layer::BOT_COPPER)))
            });
        }
        pours
    }
}

type Copper = BTreeMap<Uuid, region::Copper>;

impl AddedCopper {
    fn measure(before: &Copper, after: &Copper) -> Result<Self, RoutingError> {
        region::ensure_preserved_copper(before, after, &BTreeSet::new())?;
        let mut added = Self::default();
        let mut lengths = BTreeMap::<Layer, i128>::new();
        let mut edges = BTreeMap::<_, Vec<Point>>::new();
        for (id, object) in after {
            let Some((trace, [a, b])) = object.trace() else {
                added.vias += usize::from(!before.contains_key(id));
                continue;
            };
            let delta = b - a;
            let new = !before.contains_key(id);
            if new {
                added.traces += 1;
                *lengths.entry(trace.layer()).or_default() += i128::from(delta.length().to_nm());
            }
            for anchor in [trace.p1(), trace.p2()] {
                if let TraceAnchor::Junction(junction) = anchor {
                    let directions = edges
                        .entry((object.segment(), junction, trace.layer()))
                        .or_default();
                    // A retained edge at the junction excludes it from the count.
                    if new {
                        directions.push(delta);
                    } else {
                        directions.push(Point::ORIGIN);
                    }
                }
            }
        }
        added.bends = edges
            .values()
            .filter(|directions| {
                let [a, b] = directions.as_slice() else {
                    return false;
                };
                let nm = |l: Length| i128::from(l.to_nm());
                nm(a.x) * nm(b.y) != nm(a.y) * nm(b.x)
            })
            .count();
        added.length_mm = lengths
            .into_iter()
            .map(|(layer, nm)| (layer, nm as f64 / 1e6))
            .collect();
        Ok(added)
    }
}

/// A complete layout is worth one attempt at a different layer split.
/// Only a full connection can improve the number of opens here. Actual
/// drill sizes, margins and the caller's routing permissions are unchanged.
fn last_gap_retry(request: &Autoroute, remaining: usize) -> Option<Autoroute> {
    if remaining != 1
        || request.order != Some(RoutingOrder::ConstrainedFirst)
        || request.optimize_vias.is_some()
        || request.nets.is_some()
    {
        return None;
    }
    let price = request.via_cost? / 4;
    if price <= Length::ZERO {
        return None;
    }
    Some(Autoroute {
        via_cost: Some(price),
        optimize_vias: Some(true),
        ..request.clone()
    })
}

/// A board dominated by plated contacts can change sides at its pads.
/// For one competing search price a new hole like a trip across the layout.
fn plated_span(project: &Project, board: &Board) -> Result<Option<Length>, RoutingError> {
    let mut through = 0usize;
    let mut total = 0usize;
    let mut bounds: Option<(Point, Point)> = None;
    for device in board.devices().values() {
        for pad in device
            .pads(project.library(), project.circuit())
            .map_err(Error::from)?
        {
            if pad.net().is_none() {
                continue;
            }
            let p = pad.position();
            let (lo, hi) = bounds.get_or_insert((p, p));
            lo.x = lo.x.min(p.x);
            lo.y = lo.y.min(p.y);
            hi.x = hi.x.max(p.x);
            hi.y = hi.y.max(p.y);
            total += 1;
            through += usize::from(pad.properties().is_tht());
        }
    }
    Ok(bounds
        .filter(|_| through * 4 >= total * 3)
        .map(|(lo, hi)| *(hi - lo).length()))
}

fn excessive_detour(base: &AddedCopper, alternative: &AddedCopper, via_cost_mm: f64) -> bool {
    let original = base.length_mm.values().sum::<f64>();
    let extra = alternative.length_mm.values().sum::<f64>() - original;
    let saved = base.vias.saturating_sub(alternative.vias);
    // Compare using the original price. A higher search price must not
    // grant a proportionally larger length budget.
    extra > (original * 0.05).min(2.0 * via_cost_mm * saved as f64) + 1e-6
}

pub(super) struct Search {
    options: AutomaticRouting,
    inferred: Option<InferredSettings>,
    started: Instant,
    original: Copper,
    inner_planes: BTreeSet<Layer>,
    pours: Pours,
    preferred_outer: bool,
    surface_retry: bool,
    pub(super) relief: Option<relief::Plan>,
    coarse_pitch: Option<i64>,
    adaptive: bool,
    plated_span: Option<Length>,
    price_reference: Option<usize>,
    /// First clean complete attempt and its request, the via ladder origin.
    ladder_reference: Option<(usize, Autoroute)>,
    /// Via ladder steps already queued or skipped.
    ladder: usize,
    selected: Option<BTreeSet<NetSignalId>>,
    attempts: Vec<Attempt>,
    solutions: usize,
    lost_plane_nets: BTreeSet<NetSignalId>,
    stop: Option<StopReason>,
}

impl Search {
    pub(super) fn new(
        options: AutomaticRouting,
        started: Instant,
        project: &Project,
        board: BoardId,
        request: &Autoroute,
    ) -> Result<Self, RoutingError> {
        let board = resolve_board(project, Some(board))?;
        let inner_planes = board
            .planes()
            .values()
            .map(|plane| plane.layer())
            .filter(|layer| {
                layer.is_inner()
                    && request
                        .layers
                        .as_ref()
                        .is_none_or(|layers| layers.contains(layer))
            })
            .collect();
        let selected = request
            .nets
            .as_ref()
            .map(|nets| {
                nets.iter()
                    .map(|net| resolve_net(project, net))
                    .collect::<Result<_, _>>()
            })
            .transpose()?;
        let pours = Pours::inspect(board);
        let preferred_outer = request.layers.is_none()
            && request.layer_cost_percent.is_empty()
            && !pours.dedicated.is_empty();
        let adaptive = options.adaptive_via_cost
            && request.nets.is_none()
            && request.optimize_vias.is_none()
            && board.planes().is_empty()
            && request.layer_cost_percent.is_empty();
        let plated_span = if adaptive && board.copper_layers().len() == 2 {
            plated_span(project, board)?
        } else {
            None
        };
        let coarse_pitch = if request.negotiated
            && request.nets.is_none()
            && request.grid_pitch.is_none()
            && request.layers.is_none()
            && request.layer_cost_percent.is_empty()
            && board.planes().is_empty()
            && board.net_segments().is_empty()
            && board.copper_layers().len() >= 4
        {
            foilfern_autoroute::coarsened_grid_pitch(
                board
                    .polygons()
                    .values()
                    .filter(|p| p.layer() == Layer::BOARD_OUTLINES)
                    .flat_map(|p| p.path().vertices().iter().map(|v| v.pos)),
                board.copper_layers().len(),
            )
            .map(|p| p.to_nm())
        } else {
            None
        };
        let surfaces = board.copper_layers().len() == 2
            && adaptive::eligible(&options, request, project, board);
        let relief = if surfaces {
            relief::Plan::capture(project, board)?
        } else {
            None
        };
        // A zone with large cutouts can still feed a row of SMD pads.
        // Look for those actual contacts on the face opposite the broad
        // pour. Do not treat its cutouts as usable routing area.
        let surface_retry = surfaces
            && (pours.opposite_surfaces()
                || pours.prefer.is_some_and(|layer| {
                    pours.large.get(&layer).is_some_and(|&net| {
                        relief
                            .as_ref()
                            .is_some_and(|plan| plan.feeds_opposite_face(layer, net))
                    })
                }));
        Ok(Self {
            options,
            surface_retry,
            relief,
            inferred: None,
            coarse_pitch,
            adaptive,
            plated_span,
            price_reference: None,
            ladder_reference: None,
            ladder: 0,
            started,
            original: region::copper(project, board)?,
            inner_planes,
            pours,
            preferred_outer,
            selected,
            attempts: Vec::new(),
            solutions: 0,
            lost_plane_nets: BTreeSet::new(),
            stop: None,
        })
    }

    pub(super) fn adapt(
        &mut self,
        project: &Project,
        board: BoardId,
        request: &mut Autoroute,
    ) -> Result<(), RoutingError> {
        self.inferred = adaptive::configure(&mut self.options, project, board, request)?;
        if self.inferred.is_some() {
            self.preferred_outer = false;
        }
        Ok(())
    }

    pub(super) fn initial_requests(&self, mut request: Autoroute, board: &Board) -> Vec<Autoroute> {
        if self.preferred_outer {
            request.layers = Some(
                board
                    .copper_layers()
                    .into_iter()
                    .filter(|layer| !self.pours.dedicated.contains(layer))
                    .collect(),
            );
        }
        if let Some(pitch) = self.coarse_pitch {
            // The first pass has the only guaranteed slot in the time budget.
            // Start at the tighter end of large, unconstrained multilayer
            // layouts before repeated coarse searches exhaust the budget.
            let mut first = finer(&request, pitch);
            first.order = Some(RoutingOrder::ConstrainedFirst);
            let mut requests = vec![request];
            extend_requests(&mut requests, pitch, &self.inner_planes);
            requests.retain(|r| r != &first);
            requests.insert(0, first);
            requests
        } else {
            vec![request]
        }
    }

    pub(super) fn inferred(&self) -> bool {
        self.inferred.is_some()
    }

    pub(super) fn existing(&self, id: foilfern_core::types::Uuid) -> bool {
        self.original.contains_key(&id)
    }

    pub(super) fn has_time(&self) -> bool {
        self.started.elapsed() < self.options.max_time
    }

    pub(super) fn deadline(&self) -> Instant {
        self.started + self.options.max_time
    }

    pub(super) fn initial_plane_nets(
        &self,
        board: &Board,
        request: &Autoroute,
    ) -> BTreeSet<NetSignalId> {
        if self.selected.is_some() || self.options.plane_fanout == Some(false) {
            return BTreeSet::new();
        }
        // Preserve the same launch geometry on an unguided control.
        if self.options.plane_fanout.is_none()
            && self.attempts.len() == 1
            && request
                .return_path
                .as_ref()
                .is_some_and(|p| p.guide == Some(false))
            && self.attempts[0]
                .return_path
                .as_ref()
                .is_some_and(|p| p.guided)
        {
            return BTreeSet::new();
        }
        board
            .planes()
            .values()
            .filter(|plane| plane.layer().is_inner())
            .filter_map(|plane| plane.net())
            .filter(|net| {
                self.options.plane_fanout == Some(true) || self.lost_plane_nets.contains(net)
            })
            .collect()
    }

    /// Pour nets whose boxed-in surface lands get a via before routing on a
    /// two-layer board: nets that lost connectivity in an earlier trial, or
    /// every pour net with `plane_fanout: true`.
    pub(super) fn surface_fanout_nets(&self, board: &Board) -> BTreeSet<NetSignalId> {
        if self.selected.is_some()
            || self.options.plane_fanout == Some(false)
            || board.copper_layers().iter().any(|layer| layer.is_inner())
        {
            return BTreeSet::new();
        }
        board
            .planes()
            .values()
            .filter_map(|plane| plane.net())
            .filter(|net| {
                self.options.plane_fanout == Some(true) || self.lost_plane_nets.contains(net)
            })
            .collect()
    }

    pub(super) fn selected_gaps(&self, snapshot: &RoutingSnapshot) -> usize {
        self.selected
            .as_ref()
            .map_or(snapshot.checks.unrouted, |nets| snapshot.unrouted_on(nets))
    }

    pub(super) fn measure(
        &self,
        project: &Project,
        board: BoardId,
    ) -> Result<AddedCopper, RoutingError> {
        let after = region::copper(project, resolve_board(project, Some(board))?)?;
        let mut added = AddedCopper::measure(&self.original, &after)?;
        for (&layer, &net) in &self.pours.large {
            let length = after
                .iter()
                .filter(|(id, c)| !self.original.contains_key(id) && c.net() != Some(net))
                .filter_map(|(_, c)| c.trace())
                .filter(|(t, _)| t.layer() == layer)
                .map(|(_, [a, b])| (b - a).length().to_mm())
                .sum::<f64>();
            if let Some(signal) = project.circuit().net_signal(net) {
                added.plane_layers.push(PlaneLayerUse {
                    layer,
                    net,
                    name: signal.name().to_string(),
                    foreign_trace_mm: length,
                });
            }
        }
        Ok(added)
    }

    pub(super) fn record(
        &mut self,
        requests: &mut Vec<Autoroute>,
        entry: &ComparisonEntry,
        info: &RoutingCandidateInfo,
        added: AddedCopper,
        elapsed: Duration,
        selected_before: usize,
    ) -> bool {
        let RoutingCandidateDetails::Builtin {
            request, routing, ..
        } = &info.details
        else {
            unreachable!("comparison runs builtin trials")
        };
        let mut effort = routing.effort;
        for trial in info.refill.iter().flat_map(|report| &report.trials) {
            effort.searches += trial.effort.searches;
            effort.reversed_searches += trial.effort.reversed_searches;
            effort.edge_checks += trial.effort.edge_checks;
            effort.edge_cache_hits += trial.effort.edge_cache_hits;
            effort.edge_recoveries += trial.effort.edge_recoveries;
            effort.straightened_launches += trial.effort.straightened_launches;
            effort.package_links += trial.effort.package_links;
            effort.via_trials += trial.effort.via_trials;
            effort.removed_vias += trial.effort.removed_vias;
            effort.shortcut_trials += trial.effort.shortcut_trials;
            effort.shortened_branches += trial.effort.shortened_branches;
            effort.regional_paths += trial.effort.regional_paths;
            effort.saturated_boundaries += trial.effort.saturated_boundaries;
            effort.detour_searches += trial.effort.detour_searches;
            effort.pair_searches += trial.effort.pair_searches;
            effort.pair_expansions += trial.effort.pair_expansions;
            effort.pair_detours += trial.effort.pair_detours;
            effort.escape_pads += trial.effort.escape_pads;
            effort.escape_sites += trial.effort.escape_sites;
            effort.escape_assignments += trial.effort.escape_assignments;
            effort.escape_connections += trial.effort.escape_connections;
            effort.exit_probes += trial.effort.exit_probes;
            effort.exit_retries += trial.effort.exit_retries;
            effort.exit_recoveries += trial.effort.exit_recoveries;
            effort.negotiation_trials += trial.effort.negotiation_trials;
            effort.negotiation_recoveries += trial.effort.negotiation_recoveries;
            effort.island_links += trial.effort.island_links;
            effort.rip_ups += trial.effort.rip_ups;
            effort.congestion_tiles += trial.effort.congestion_tiles;
        }
        let selected_unrouted = entry.selected_unrouted.unwrap_or(entry.after.unrouted);
        let unmet_preferences = entry.unmet_preferences();
        // Preserve the alternative with direct plane access. A second
        // pass can recover ground around the taps by shortening signals.
        // Leave the inferred pair and its checked breakouts intact.
        let can_optimize = (self.inferred.is_none() || request.pair_preferences.is_empty())
            && request.optimize_vias.is_none()
            && self.options.keep == 1
            && added.vias > 0
            && request.nets.is_none()
            && request.via_cost.is_none_or(|v| v > Length::ZERO);
        let excessive_detour = self.price_reference.take().is_some_and(|index| {
            let base = &self.attempts[index];
            excessive_detour(&base.added, &added, base.via_cost_mm)
        });
        self.lost_plane_nets
            .extend(&info.validation.unrouted_regressions);
        self.attempts.push(Attempt {
            negotiated: request.negotiated,
            thermal_relief: entry.thermal_relief.clone(),
            pair_detours_enabled: (!request.pair_preferences.is_empty())
                .then_some(request.pair_detours.unwrap_or(true)),
            initial_plane_taps: info
                .refill
                .as_ref()
                .map(|r| r.initial_plane_taps)
                .filter(|n| *n != 0),
            excessive_detour,
            attempt: self.attempts.len() + 1,
            elapsed_ms: elapsed.as_millis(),
            order: entry.order,
            grid_pitch_mm: Length::new(routing.grid_pitch).to_mm(),
            via_cost_mm: entry.via_cost_mm,
            bend_cost_mm: request.bend_cost.map(Length::to_mm),
            layer_cost_percent: request.layer_cost_percent.clone(),
            layers: request.layers.clone(),
            effort,
            optimize_vias: request.optimize_vias.unwrap_or(false),
            acceptable: entry.acceptable,
            new_errors: entry.new_error_count,
            new_warnings: info.validation.new_warning_count,
            regressed_nets: entry.regressed_nets,
            critical_unrouted: entry.critical_unrouted,
            selected_unrouted,
            unrouted: entry.after.unrouted,
            unmet_preferences,
            return_path: entry.return_path.clone(),
            added,
        });
        let complete = entry.acceptable
            && entry.thermal_risks()==0
            && selected_unrouted == 0
            && entry.regressed_nets == 0
            // Inferred pair hints do not require a fully coupled trunk.
            // Keep the actual fallback visible in the evidence.
            && (unmet_preferences == 0 || (self.inferred.is_some() && entry.trace_preferences.iter().all(|t|t.met)))
            && !excessive_detour;
        if complete && info.validation.new_warning_count == 0 {
            self.solutions += 1;
            if self.ladder_reference.is_none() {
                self.ladder_reference = Some((self.attempts.len() - 1, request.as_ref().clone()));
            }
        }
        let count = self.attempts.len();
        // A path that looks good before refill can lose its reference
        // when other nets use the same area. Compare one unguided search
        // with otherwise identical settings on exactly the same placement.
        let reference_control = count == 1
            && count < self.options.max_trials
            && request
                .return_path
                .as_ref()
                .is_some_and(|target| target.guide.is_none());
        // On a large multilayer board, spend the second slot on a
        // complete result before losing the opportunity to the time limit.
        // On other boards use the final slot for that comparison.
        let final_polish = complete
            && can_optimize
            && self.adaptive
            && count < self.options.max_trials
            && (if self.coarse_pitch.is_some() {
                count == 1
            } else {
                count + 1 == self.options.max_trials
            })
            && info.validation.new_warning_count != 0
            && self.started.elapsed() < self.options.max_time;
        self.stop = if selected_before == 0 {
            Some(StopReason::NoSelectedGaps)
        } else if !reference_control && (self.solutions >= self.options.keep || final_polish) {
            if complete
                && can_optimize
                && self.attempts.len() < self.options.max_trials
                && self.started.elapsed() < self.options.max_time
            {
                let mut next = Autoroute {
                    optimize_vias: Some(true),
                    ..request.as_ref().clone()
                };
                if let Some(price) = next.via_cost {
                    let alternative = self.plated_span.or_else(|| {
                        final_polish.then(|| Length::new(price.to_nm().saturating_mul(2)))
                    });
                    if let Some(higher) = alternative.filter(|&value| value > price) {
                        next.via_cost = Some(higher);
                        self.price_reference = Some(count - 1);
                    }
                }
                requests.insert(count, next);
                None
            } else if let Some(next) = self.via_ladder(requests) {
                requests.insert(count, next);
                None
            } else {
                Some(StopReason::TargetReached)
            }
        } else if self.attempts.len() >= self.options.max_trials {
            Some(StopReason::TrialLimit)
        } else if self.started.elapsed() >= self.options.max_time {
            Some(StopReason::TimeLimit)
        } else {
            if self.attempts.len() == 1 && requests.len() == 1 {
                let first = &requests[0];
                if let Some(layer) = self.pours.prefer
                    && first.layer_cost_percent.is_empty()
                    && first
                        .layers
                        .as_ref()
                        .is_none_or(|ls| ls.len() > 1 && ls.contains(&layer))
                {
                    let mut guarded = finer(first, routing.grid_pitch);
                    guarded.layer_cost_percent.insert(layer, 180);
                    requests.push(guarded);
                } else if self.preferred_outer {
                    let refined = finer(first, routing.grid_pitch);
                    if !requests.contains(&refined) {
                        requests.push(refined);
                    }
                    requests.push(Autoroute {
                        layers: None,
                        ..request.as_ref().clone()
                    });
                }
                extend_requests(requests, routing.grid_pitch, &self.inner_planes);
                if self.surface_retry && !complete {
                    prioritize_trunks(requests);
                }
            }
            if reference_control {
                reference_trials(requests, selected_unrouted, self.options.max_trials);
            }
            // A long coupled detour may occupy a launch needed by another
            // signal. Compare analytic pairing on the same board and order
            // before retrying many orders with the same expensive blockage.
            if count == 1
                && let Some(control) = pair_control(
                    request,
                    routing.effort.pair_detours,
                    selected_unrouted,
                    entry.regressed_nets,
                )
            {
                let slot = count + usize::from(reference_control);
                if slot < self.options.max_trials {
                    requests.insert(slot, control);
                }
            }
            // If ordinary and regional routing both left opens, try a
            // different assignment of the pad exits before making the grid
            // finer. Leave the constrained and deferred slots intact.
            if count == 2
                && self.options.max_trials > count
                && entry.order == RoutingOrder::Regional
                && self
                    .attempts
                    .iter()
                    .all(|trial| trial.selected_unrouted > 0)
                && let Some(original) = requests.first()
                && original.negotiated
                && original.nets.is_none()
                && requests
                    .get(count)
                    .is_some_and(|trial| trial.order == Some(RoutingOrder::LongestFirst))
            {
                let joint = Autoroute {
                    order: Some(RoutingOrder::JointEscapes),
                    ..original.clone()
                };
                let postponed = std::mem::replace(&mut requests[count], joint);
                requests.insert((count + 3).min(requests.len()), postponed);
            }
            // With no repeated displacement, deferral would just replay
            // the short-first queue. A missed trace preference by itself
            // is not evidence that the repair schedule needs to change.
            if requests
                .get(count)
                .is_some_and(|r| r.order == Some(RoutingOrder::DeferredRepair))
                && !self.attempts.iter().any(|a| {
                    a.order == RoutingOrder::ShortestFirst
                        && a.selected_unrouted > 0
                        && a.effort.rip_ups >= 2
                })
            {
                requests.remove(count);
            }
            // One remaining gap can justify extra transitions. Spend only
            // the final available trial and retain the checked baseline.
            if self.adaptive
                && can_optimize
                && count + 1 == self.options.max_trials
                && entry.acceptable
                && self
                    .attempts
                    .iter()
                    .all(|trial| !trial.acceptable || trial.selected_unrouted != 0)
                && let Some(retry) = last_gap_retry(request, selected_unrouted)
                && !requests.contains(&retry)
            {
                requests.insert(count, retry);
            }
            // With several slots the tradeoff alternatives come before
            // further clean solutions from other strategies.
            if self.options.keep > 1
                && complete
                && let Some(next) = self.via_ladder(requests)
            {
                requests.insert(count, next);
            }
            None
        };
        !excessive_detour
    }

    /// Spend remaining trials of a whole unrouted plane-free board on fewer
    /// layer changes. Results vary with both order and price, so a few
    /// combinations are sampled. Each is measured against the first clean
    /// solution with its original price, so the detour budget does not
    /// compound across steps.
    fn via_ladder(&mut self, requests: &[Autoroute]) -> Option<Autoroute> {
        const STEPS: [(RoutingOrder, i64); 3] = [
            (RoutingOrder::ConstrainedFirst, 2),
            (RoutingOrder::ShortestFirst, 4),
            (RoutingOrder::ConstrainedFirst, 4),
        ];
        if !self.adaptive
            || self.selected.is_some()
            || self.attempts.len() >= self.options.max_trials
            || !self.has_time()
        {
            return None;
        }
        let (index, reference) = self.ladder_reference.as_ref()?;
        let fewest = self
            .attempts
            .iter()
            .filter(|a| {
                a.acceptable
                    && a.selected_unrouted == 0
                    && a.new_warnings == 0
                    && !a.excessive_detour
            })
            .map(|a| a.added.vias)
            .min()?;
        if fewest == 0 || !reference.pair_preferences.is_empty() {
            return None;
        }
        let price = reference
            .via_cost
            .unwrap_or_else(|| foilfern_autoroute::RoutingRules::default().via_cost);
        if price <= Length::ZERO {
            return None;
        }
        while let Some(&(order, factor)) = STEPS.get(self.ladder) {
            self.ladder += 1;
            let next = Autoroute {
                order: Some(order),
                via_cost: Some(Length::new(price.to_nm().saturating_mul(factor))),
                optimize_vias: Some(true),
                ..reference.clone()
            };
            if !requests.contains(&next) {
                self.price_reference = Some(*index);
                return Some(next);
            }
        }
        None
    }

    pub(super) fn stopped(&self) -> bool {
        self.stop.is_some()
    }

    pub(super) fn report(self) -> AutomaticReport {
        AutomaticReport {
            inferred: self.inferred,
            max_trials: self.options.max_trials,
            max_time_ms: self.options.max_time.as_millis(),
            keep: self.options.keep,
            elapsed_ms: self.started.elapsed().as_millis(),
            stop_reason: self.stop.unwrap_or(StopReason::Exhausted),
            attempts: self.attempts,
        }
    }
}

fn pair_control(
    request: &Autoroute,
    detours: usize,
    gaps: usize,
    regressions: usize,
) -> Option<Autoroute> {
    if request.pair_detours.is_some() || detours == 0 || (gaps == 0 && regressions == 0) {
        return None;
    }
    Some(Autoroute {
        pair_detours: Some(false),
        ..request.clone()
    })
}

/// Keep a matched control for both the original and the first fallback.
/// When the first search stalls, changing connection order on the original
/// grid can free a critical corridor without paying for longer detours on
/// the finer grid. Leave room for both fallback searches.
fn reference_trials(requests: &mut Vec<Autoroute>, remaining: usize, budget: usize) {
    let control = |mut request: Autoroute| {
        if let Some(target) = &mut request.return_path {
            target.guide = Some(false);
        }
        request
    };
    if remaining != 0
        && budget >= 4
        && let Some(fallback) = requests.get(1)
    {
        requests.insert(2, control(fallback.clone()));
        if budget >= 5 {
            let alternative = Autoroute {
                order: Some(RoutingOrder::ShortestFirst),
                ..requests[0].clone()
            };
            if let Some(index) = requests.iter().position(|r| *r == alternative)
                && index > 2
            {
                let retry = requests.remove(index);
                requests.insert(1, retry);
            }
        }
    }
    requests.insert(1, control(requests[0].clone()));
}

/// Derive a finer pitch from the actual board-sized grid, including its memory
/// guard. Reducing both axes to 3/4 stays well inside the explicit state limit.
/// Changing the via/bend *cost* never resizes copper or changes a clearance.
fn finer(seed: &Autoroute, pitch: i64) -> Autoroute {
    let mut fine = seed.clone();
    if fine.grid_pitch.is_none() {
        fine.grid_pitch = PositiveLength::new(Length::new(pitch - pitch / 4)).ok();
    }
    let default = foilfern_autoroute::RoutingRules::default().via_cost;
    fine.via_cost.get_or_insert(default + default);
    fine
}

/// On a two-sided board with a broad pour on each face, let the
/// longest signals leave the bank before short connections consume
/// their exits. Keep the original lattice so a finer grid cannot move
/// track centers and pinch the next lane. Preserve any explicit cost.
fn prioritize_trunks(requests: &mut Vec<Autoroute>) {
    let mut trial = requests[0].clone();
    trial.order = Some(RoutingOrder::LongestFirst);
    trial.negotiated = true;
    let default = foilfern_autoroute::RoutingRules::default().via_cost;
    trial.via_cost.get_or_insert(default + default);
    if let Some(i) = requests.iter().position(|r| r == &trial) {
        if i <= 1 {
            return;
        }
        requests.remove(i);
    }
    requests.insert(1, trial);
}

fn extend_requests(requests: &mut Vec<Autoroute>, pitch: i64, inner: &BTreeSet<Layer>) {
    use RoutingOrder::{ConstrainedFirst, LongestFirst, ShortestFirst};
    let seed = requests[0].clone();
    let fine = finer(&seed, pitch);
    let mut outer = fine.clone();
    if outer.layer_cost_percent.is_empty() {
        outer.layer_cost_percent.extend(
            inner
                .iter()
                .filter(|l| seed.layers.as_ref().is_none_or(|ls| ls.contains(l)))
                .map(|layer| (*layer, 200)),
        );
    }
    if let Some(grid) = outer.grid_pitch {
        outer
            .bend_cost
            .get_or_insert(Length::new(grid.get().to_nm().saturating_mul(2)));
    }
    let mut add = |options: &Autoroute, order| {
        let choice = Autoroute {
            order: Some(order),
            ..options.clone()
        };
        if !requests.contains(&choice) {
            requests.push(choice);
        }
    };
    if seed.negotiated && seed.nets.is_none() {
        // Compare capacity guidance at the original resolution before
        // increasing the memory cost of finer grid trials.
        add(&seed, RoutingOrder::Regional);
    }
    if !inner.is_empty() {
        add(&outer, ConstrainedFirst);
    }
    add(&fine, LongestFirst);
    add(&fine, ConstrainedFirst);
    if seed.negotiated && seed.nets.is_none() {
        // Try a different repair schedule on the original grid before
        // spending another fine pass on the bend penalty.
        add(&seed, RoutingOrder::DeferredRepair);
    }
    add(&outer, LongestFirst);
    add(&seed, LongestFirst);
    add(&seed, ShortestFirst);
    add(&fine, ShortestFirst);
    add(&outer, ShortestFirst);
    add(&seed, ConstrainedFirst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opposing_planes_retry_long_routes_on_the_original_grid() {
        let mut planes = Pours::default();
        let power = NetSignalId(Uuid::new_random());
        let ground = NetSignalId(Uuid::new_random());
        planes.large.insert(Layer::TOP_COPPER, power);
        planes.large.insert(Layer::BOT_COPPER, ground);
        assert!(!planes.opposite_surfaces());
        planes.prefer = Some(Layer::BOT_COPPER);
        assert!(planes.opposite_surfaces());
        planes.large.insert(Layer::TOP_COPPER, ground);
        assert!(!planes.opposite_surfaces());
        let first = Autoroute {
            order: Some(RoutingOrder::ConstrainedFirst),
            via_cost: Some(Length::new(2_900_000)),
            bend_cost: Some(Length::new(250_000)),
            grid_pitch: PositiveLength::new(Length::new(91_000)).ok(),
            ..Default::default()
        };
        let mut q = vec![first.clone()];
        extend_requests(&mut q, 91_000, &BTreeSet::new());
        prioritize_trunks(&mut q);
        let expected = Autoroute {
            order: Some(RoutingOrder::LongestFirst),
            negotiated: true,
            ..first.clone()
        };
        assert_eq!(q[0], first);
        assert_eq!(q[1], expected);
        prioritize_trunks(&mut q);
        assert_eq!(q.iter().filter(|r| **r == expected).count(), 1);
    }
    #[test]
    fn automatic_pair_control_needs_a_failed_detour_and_keeps_caller_settings() {
        let request = Autoroute {
            order: Some(RoutingOrder::ConstrainedFirst),
            trace_width: Some(PositiveLength::new(Length::new(230_000)).unwrap()),
            ..Default::default()
        };
        assert_eq!(
            pair_control(&request, 2, 1, 0),
            Some(Autoroute {
                pair_detours: Some(false),
                ..request.clone()
            })
        );
        assert!(pair_control(&request, 1, 0, 1).is_some());
        assert!(pair_control(&request, 1, 0, 0).is_none());
        assert!(pair_control(&request, 0, 1, 0).is_none());
        for value in [true, false] {
            assert!(
                pair_control(
                    &Autoroute {
                        pair_detours: Some(value),
                        ..request.clone()
                    },
                    1,
                    1,
                    1
                )
                .is_none()
            );
        }
    }

    #[test]
    fn refilled_control_keeps_the_first_fallback_and_explicit_costs() {
        use foilfern_core::types::Uuid;
        let seed = Autoroute {
            order: Some(RoutingOrder::ConstrainedFirst),
            via_cost: Some(Length::new(1_200_000)),
            return_path: Some(Box::new(crate::commands::ReturnPathPreference {
                reference_net: NetSignalId(Uuid::new_random()),
                reference_layers: [Layer::BOT_COPPER].into(),
                signal_nets: [NetSignalId(Uuid::new_random())].into(),
                contact_radius: PositiveLength::new(Length::new(1_000_000)).unwrap(),
                full_width: true,
                guide: None,
                weight: None,
            })),
            ..Default::default()
        };
        for budget in 3..=5 {
            let mut queue = vec![seed.clone()];
            extend_requests(&mut queue, 100_000, &BTreeSet::new());
            let fallback = queue[1].clone();
            reference_trials(&mut queue, 1, budget);
            let mut expected = seed.clone();
            expected.return_path.as_mut().unwrap().guide = Some(false);
            assert_eq!(queue[1], expected);
            if budget == 5 {
                assert_eq!(queue[2].order, Some(RoutingOrder::ShortestFirst));
                assert_eq!(queue[2].grid_pitch, seed.grid_pitch);
            }
            let at = if budget == 5 { 3 } else { 2 };
            assert_eq!(queue[at], fallback);
            if budget >= 4 {
                let mut control = fallback;
                control.return_path.as_mut().unwrap().guide = Some(false);
                assert_eq!(queue[at + 1], control);
            }
            assert!(queue.iter().all(|trial| trial.via_cost == seed.via_cost));
        }
    }

    #[test]
    fn only_a_single_open_triggers_the_discounted_constraint_retry() {
        let request = Autoroute {
            negotiated: true,
            order: Some(RoutingOrder::ConstrainedFirst),
            via_cost: Some(Length::new(3_000_000)),
            trace_width: Some(PositiveLength::new(Length::new(180_000)).unwrap()),
            via_size: Some(PositiveLength::new(Length::new(508_000)).unwrap()),
            via_drill: Some(PositiveLength::new(Length::new(254_000)).unwrap()),
            ..Default::default()
        };
        let retry = last_gap_retry(&request, 1).unwrap();
        assert_eq!(
            retry,
            Autoroute {
                via_cost: Some(Length::new(750_000)),
                optimize_vias: Some(true),
                ..request.clone()
            }
        );
        for count in [0, 2, 23] {
            assert!(last_gap_retry(&request, count).is_none());
        }
        for requested in [true, false] {
            assert!(
                last_gap_retry(
                    &Autoroute {
                        optimize_vias: Some(requested),
                        ..request.clone()
                    },
                    1
                )
                .is_none()
            );
        }
        assert!(
            last_gap_retry(
                &Autoroute {
                    nets: Some(vec!["A".into()]),
                    ..request
                },
                1
            )
            .is_none()
        );
    }

    #[test]
    fn large_multilayer_layout_uses_a_refined_start_and_respects_fixed_pitch() {
        use foilfern_core::fileio::TransactionalDirectory;
        use foilfern_core::geometry::Path;
        use foilfern_core::project::board::{BoardItem, BoardPolygonData};
        use foilfern_core::types::{ElementName, UnsignedLength};
        let dir = TransactionalDirectory::new_temporary().unwrap();
        let mut project = Project::create(dir, "test.lpp", Uuid::new_random).unwrap();
        let mut board = Board::new(
            Uuid::new_random(),
            ElementName::new("Board").unwrap(),
            "board",
        );
        let mut settings = board.settings().clone();
        settings.inner_layer_count = 2;
        board.set_settings(settings);
        let id = project.add_board(board, None).unwrap();
        let lo = Point::from_nm(-50_000_000, -30_000_000);
        let hi = Point::from_nm(50_000_000, 30_000_000);
        project
            .add_board_item(
                id,
                BoardItem::Polygon(BoardPolygonData::new(
                    Uuid::new_random(),
                    Layer::BOARD_OUTLINES,
                    UnsignedLength::ZERO,
                    Path::rect(lo, hi),
                    false,
                    false,
                    false,
                )),
            )
            .unwrap();
        assert_eq!(foilfern_autoroute::coarsened_grid_pitch([lo, hi], 2), None);
        let board = project.board(id).unwrap();
        let plan = |request: Autoroute| {
            let s = Search::new(
                AutomaticRouting::default(),
                Instant::now(),
                &project,
                id,
                &request,
            )
            .unwrap();
            s.initial_requests(request, board)
        };
        let request = Autoroute {
            order: Some(RoutingOrder::ShortestFirst),
            negotiated: true,
            ..Default::default()
        };
        let requests = plan(request.clone());
        assert_eq!(requests[0].order, Some(RoutingOrder::ConstrainedFirst));
        assert_eq!(requests[0].grid_pitch.unwrap().to_nm(), 93_750);
        assert_eq!(requests[1], request);
        for (i, r) in requests.iter().enumerate() {
            assert!(!requests[..i].contains(r));
        }
        let fixed = Autoroute {
            grid_pitch: Some(PositiveLength::new(Length::new(125_000)).unwrap()),
            ..request
        };
        assert_eq!(plan(fixed.clone()), vec![fixed]);
    }

    #[test]
    fn repricing_limits_extra_length_against_the_original_cost_and_board_total() {
        let added = |vias, length| AddedCopper {
            vias,
            length_mm: BTreeMap::from([(Layer::TOP_COPPER, length)]),
            ..Default::default()
        };
        let base = added(8, 200.0);
        assert!(!excessive_detour(&base, &added(7, 206.0), 3.0));
        assert!(excessive_detour(&base, &added(7, 206.1), 3.0));
        assert!(excessive_detour(&base, &added(0, 211.0), 3.0));
        assert!(!excessive_detour(&base, &added(0, 210.0), 3.0));
        assert!(excessive_detour(&base, &added(8, 201.0), 3.0));
    }

    #[test]
    fn negotiated_full_board_compares_a_plan_before_refining_the_grid() {
        let seed = Autoroute {
            order: Some(RoutingOrder::ShortestFirst),
            negotiated: true,
            ..Default::default()
        };
        let mut requests = vec![seed.clone()];
        extend_requests(&mut requests, 100_000, &BTreeSet::new());
        assert_eq!(requests[0], seed);
        assert_eq!(
            requests[1],
            Autoroute {
                order: Some(RoutingOrder::Regional),
                ..seed.clone()
            }
        );
        assert_eq!(
            requests[4],
            Autoroute {
                order: Some(RoutingOrder::DeferredRepair),
                ..seed.clone()
            }
        );
        for request in [
            Autoroute {
                negotiated: false,
                ..seed.clone()
            },
            Autoroute {
                nets: Some(vec!["VDD".into()]),
                ..seed
            },
        ] {
            let mut requests = vec![request];
            extend_requests(&mut requests, 100_000, &BTreeSet::new());
            assert!(
                requests
                    .iter()
                    .all(|r| r.order != Some(RoutingOrder::DeferredRepair))
            );
        }
    }

    #[test]
    fn variants_refine_the_resolved_grid_only_and_keep_every_physical_constraint() {
        let inner = Layer::inner_copper(1).unwrap();
        let other = Layer::inner_copper(2).unwrap();
        let width = PositiveLength::new(Length::new(220_000)).unwrap();
        let seed = Autoroute {
            layers: Some(vec![Layer::TOP_COPPER, inner, other]),
            order: Some(RoutingOrder::ConstrainedFirst),
            trace_width: Some(width),
            via_drill: Some(width),
            nets: Some(vec!["A".into(), "B".into()]),
            critical_nets: vec!["A".into()],
            avoid_plane_nets: vec!["C".into()],
            ..Default::default()
        };
        let mut requests = vec![seed.clone()];
        extend_requests(&mut requests, 200_000, &BTreeSet::from([inner]));
        let first = &requests[1];
        assert_eq!(first.grid_pitch.unwrap().get(), Length::new(150_000));
        assert_eq!(first.bend_cost, Some(Length::new(300_000)));
        assert_eq!(first.layer_cost_percent, BTreeMap::from([(inner, 200)]));
        for (i, request) in requests.iter().enumerate() {
            assert!(!requests[..i].contains(request));
            assert_eq!(request.layers, seed.layers);
            assert_eq!(request.trace_width, seed.trace_width);
            assert_eq!(request.via_drill, seed.via_drill);
            assert_eq!(request.nets, seed.nets);
            assert_eq!(request.critical_nets, seed.critical_nets);
            assert_eq!(request.avoid_plane_nets, seed.avoid_plane_nets);
        }
    }
}
