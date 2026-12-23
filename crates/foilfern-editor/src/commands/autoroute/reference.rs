//! Reference-aware routing and independent measurement of the resulting fill.
//! No upstream counterpart. Reuse the board's connected-fragment filter
//! and trace clipping, including native cut-ins for plane holes.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_autoroute::{ReferencePlane, ReturnPath};
use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::board::{Board, ReferenceSelection};
use foilfern_core::project::{NetSignalId, Project};
use foilfern_core::types::{Layer, Length, Point, PositiveLength, Uuid};

use super::polygon_points;
use crate::commands::resolve;
use crate::error::{Error, Result};

mod cutters;
pub(crate) use cutters::{Cutters, longest_center};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReturnPathPreference {
    pub reference_net: NetSignalId,
    pub reference_layers: BTreeSet<Layer>,
    pub signal_nets: BTreeSet<NetSignalId>,
    pub contact_radius: PositiveLength,
    pub full_width: bool,
    /// None enables a comparison against the same settings without the hint.
    pub guide: Option<bool>,
    /// Detour in units of an opening which the search accepts to avoid it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ReturnPathSummary {
    pub guided: bool,
    pub connected_fragments: usize,
    pub total_nm: u64,
    pub uncovered_nm: u64,
    pub nonadjacent_nm: u64,
    pub signal_vias: usize,
    pub changes_without_common_plane: usize,
    pub distant_changes: usize,
    pub penalty_nm: u64,
}

impl ReturnPathSummary {
    /// Share of the length with the pour below, from 0 to 1.
    pub(crate) fn covered(&self) -> f64 {
        if self.total_nm == 0 {
            return 1.;
        }
        1. - self.uncovered_nm as f64 / self.total_nm as f64
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ReturnPathReview {
    pub summary: ReturnPathSummary,
    pub reference_net: String,
    pub reference_layers: BTreeSet<Layer>,
    pub contact_radius_nm: i64,
    pub full_width: bool,
    pub by_net: BTreeMap<String, ReturnPathSummary>,
    pub gap_count: usize,
    pub gaps: Vec<ReturnGap>,
    pub transitions: Vec<ReturnTransition>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ReturnGap {
    pub(crate) net: String,
    #[serde(skip)]
    pub(crate) net_id: NetSignalId,
    #[serde(skip)]
    half_width_mm: f64,
    trace: Uuid,
    layer: Layer,
    reference: Option<Layer>,
    from: Point,
    to: Point,
}

impl ReturnGap {
    pub(crate) fn length_mm(&self) -> f64 {
        let (from, to) = (self.from.to_mm(), self.to.to_mm());
        libm::hypot(to.0 - from.0, to.1 - from.1)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ReturnTransition {
    net: String,
    via: Uuid,
    at: Point,
    layers: BTreeSet<Layer>,
    common_plane: bool,
    nearest_contact: Option<Point>,
    distance_nm: Option<i64>,
}

const SAMPLE_LIMIT: usize = 16;

impl ReturnPathPreference {
    /// Physical through contacts on the selected reference net. A nearby
    /// contact is a geometric indicator, not an electrical model.
    fn contacts(&self, p: &Project, b: &Board) -> Result<Vec<Point>> {
        let mut contacts = Vec::new();
        for seg in b
            .net_segments()
            .values()
            .filter(|s| s.net() == Some(self.reference_net))
        {
            contacts.extend(
                seg.vias()
                    .values()
                    .filter(|v| {
                        v.is_on_layer(Layer::TOP_COPPER) && v.is_on_layer(Layer::BOT_COPPER)
                    })
                    .map(|v| v.position()),
            );
        }
        for d in b.devices().values() {
            for pad in d.pads(p.library(), p.circuit())? {
                if pad.net() == Some(self.reference_net) && pad.properties().is_tht() {
                    contacts.push(pad.position());
                }
            }
        }
        contacts.sort_by_key(|c| (c.x, c.y));
        contacts.dedup();
        Ok(contacts)
    }

    pub(super) fn guidance(&self, p: &Project, b: &Board) -> Result<ReturnPath> {
        let mut planes = BTreeMap::new();
        for &layer in &self.reference_layers {
            let clearance = b
                .planes()
                .values()
                .filter(|item| item.layer() == layer && item.net() == Some(self.reference_net))
                .map(|item| *item.min_clearance_to_copper())
                .max()
                .unwrap_or_default();
            let paths = match p.plane_job(b.id(), None).map_err(Error::from_export)? {
                Some(job) => job
                    .reference_fragments(layer, self.reference_net)
                    .map_err(Error::from_export)?,
                None => Vec::new(),
            };
            planes.insert(
                layer,
                ReferencePlane {
                    fragments: paths.iter().map(polygon_points).collect(),
                    clearance,
                },
            );
        }
        Ok(ReturnPath {
            reference_net: self.reference_net.0,
            signal_nets: self.signal_nets.iter().map(|id| id.0).collect(),
            planes,
            contacts: self.contacts(p, b)?,
            contact_radius: self.contact_radius,
            weight: self.weight.unwrap_or(ReturnPath::DEFAULT_WEIGHT),
        })
    }

    /// The full width of some signals over the net with the most pours, a
    /// ground net if several have the same number. A board without pours has
    /// no reference.
    pub fn of_board(
        p: &Project,
        b: &Board,
        signals: &BTreeSet<NetSignalId>,
    ) -> Result<Option<Self>> {
        let mut pours: BTreeMap<NetSignalId, BTreeSet<Layer>> = BTreeMap::new();
        for plane in b.planes().values() {
            if let Some(net) = plane.net() {
                pours.entry(net).or_default().insert(plane.layer());
            }
        }
        let ground = |net: NetSignalId| {
            resolve::net_name(p, Some(net))
                .to_ascii_uppercase()
                .contains("GND")
        };
        let Some((reference_net, reference_layers)) = pours
            .into_iter()
            .max_by_key(|(net, layers)| (layers.len(), ground(*net)))
        else {
            return Ok(None);
        };
        let mut signal_nets = signals.clone();
        signal_nets.remove(&reference_net);
        if signal_nets.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            reference_net,
            reference_layers,
            signal_nets,
            contact_radius: PositiveLength::new(Length::new(1_500_000))?,
            full_width: true,
            guide: Some(false),
            weight: None,
        }))
    }

    /// The measurement for a report, with a limited number of samples.
    pub(crate) fn review(&self, p: &Project, b: &Board) -> Result<ReturnPathReview> {
        let mut review = self.measure(p, b)?;
        review.gaps.truncate(SAMPLE_LIMIT);
        Ok(review)
    }

    /// Recompute after the routing trial and all refill passes. Score a
    /// trace only once, using the better single adjacent reference for its
    /// whole length. A layer with no adjacent reference is fully exposed.
    pub(crate) fn measure(&self, p: &Project, b: &Board) -> Result<ReturnPathReview> {
        let mut order: Vec<_> = b.copper_layers().into_iter().collect();
        order.sort_by_key(|l| l.copper_number());
        let adjacent = |layer| {
            order
                .windows(2)
                .filter(|ls| ls.contains(&layer))
                .flatten()
                .copied()
                .filter(|l| *l != layer && self.reference_layers.contains(l))
                .collect::<BTreeSet<_>>()
        };
        let mut lookup = BTreeMap::new();
        let mut connected_fragments = 0;
        for &layer in &self.reference_layers {
            let selection = ReferenceSelection {
                signal_nets: self.signal_nets.clone(),
                reference_net: self.reference_net,
                reference_layer: layer,
            };
            let coverage = if self.full_width {
                p.full_width_reference_coverage(b.id(), &selection)
            } else {
                p.reference_coverage(b.id(), &selection)
            }
            .map_err(Error::from_export)?;
            connected_fragments += coverage.connected_fragments;
            for net in coverage.nets.into_values() {
                for gap in net.gaps {
                    lookup
                        .entry((gap.trace, layer))
                        .or_insert_with(Vec::new)
                        .push(gap);
                }
            }
        }
        let guided = self.guide.unwrap_or(true);
        let empty = ReturnPathSummary {
            guided,
            connected_fragments,
            ..Default::default()
        };
        let mut output = ReturnPathReview {
            summary: empty.clone(),
            reference_net: resolve::net_name(p, Some(self.reference_net)),
            reference_layers: self.reference_layers.clone(),
            contact_radius_nm: self.contact_radius.to_nm(),
            full_width: self.full_width,
            by_net: self
                .signal_nets
                .iter()
                .map(|&id| (resolve::net_name(p, Some(id)), empty.clone()))
                .collect(),
            gaps: Vec::new(),
            gap_count: 0,
            transitions: Vec::new(),
        };
        let contacts = self.contacts(p, b)?;
        for seg in b.net_segments().values() {
            let Some(net) = seg.net().filter(|n| self.signal_nets.contains(n)) else {
                continue;
            };
            let name = resolve::net_name(p, Some(net));
            let per_net = output.by_net.entry(name.clone()).or_default();
            for trace in seg.traces().values() {
                let anchor = |anchor| {
                    b.anchor_position(seg, anchor, p.library(), p.circuit())
                        .ok_or_else(|| Error::not_found("Trace anchor", trace.uuid()))
                };
                let (from, to) = (anchor(trace.p1())?, anchor(trace.p2())?);
                let length = (to - from).length().to_nm() as u64;
                if length == 0 {
                    continue;
                }
                let layer = trace.layer();
                let mut gap_list = Vec::new();
                let selected = adjacent(layer)
                    .into_iter()
                    .map(|reference| {
                        let gaps = lookup
                            .get(&(trace.uuid(), reference))
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        let missing = gaps
                            .iter()
                            .map(|gap| (gap.to - gap.from).length().to_nm() as u64)
                            .sum::<u64>()
                            .min(length);
                        (missing, reference, gaps)
                    })
                    .min_by_key(|(loss, reference, _)| (*loss, *reference));
                let (missing, unmeasured) = if let Some((loss, reference, gaps)) = selected {
                    gap_list.extend(gaps.iter().map(|g| (Some(reference), g.from, g.to)));
                    (loss, 0)
                } else {
                    gap_list.push((None, from, to));
                    (length, length)
                };
                output.gap_count += gap_list.len();
                for (reference, from, to) in gap_list {
                    output.gaps.push(ReturnGap {
                        net: name.clone(),
                        net_id: net,
                        half_width_mm: trace.width().to_mm() / 2.,
                        layer,
                        trace: trace.uuid(),
                        reference,
                        from,
                        to,
                    });
                }
                for summary in [&mut output.summary, &mut *per_net] {
                    summary.total_nm = summary.total_nm.saturating_add(length);
                    summary.uncovered_nm = summary.uncovered_nm.saturating_add(missing);
                    summary.nonadjacent_nm = summary.nonadjacent_nm.saturating_add(unmeasured);
                    summary.penalty_nm = summary.penalty_nm.saturating_add(missing);
                }
            }
            for via in seg.vias().values() {
                let layers: BTreeSet<_> = seg
                    .traces_at(TraceAnchor::Via(via.uuid()))
                    .map(|t| t.layer())
                    .collect();
                if layers.len() < 2 {
                    continue;
                }
                let common_plane = self
                    .reference_layers
                    .iter()
                    .any(|r| layers.iter().all(|l| adjacent(*l).contains(r)));
                let at = via.position();
                let nearest_contact = contacts.iter().copied().min_by_key(|p| (*p - at).length());
                let distance_nm = nearest_contact.map(|p| (p - at).length().to_nm());
                if output.transitions.len() < SAMPLE_LIMIT {
                    output.transitions.push(ReturnTransition {
                        net: name.clone(),
                        via: via.uuid(),
                        at,
                        layers,
                        common_plane,
                        nearest_contact,
                        distance_nm,
                    });
                }
                for summary in [&mut output.summary, &mut *per_net] {
                    summary.signal_vias += 1;
                    if !common_plane {
                        summary.changes_without_common_plane += 1;
                        if distance_nm.is_none_or(|d| d > self.contact_radius.to_nm()) {
                            summary.distant_changes += 1;
                            summary.penalty_nm = summary
                                .penalty_nm
                                .saturating_add(self.contact_radius.to_nm() as u64);
                        }
                    }
                }
            }
        }
        Ok(output)
    }
}

/// How a critical net runs over the pour that carries its return current.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CriticalReturn {
    pub net: String,
    pub reference_net: String,
    /// Share of the length with the pour under the full trace width.
    pub covered_percent: f64,
    pub uncovered_mm: f64,
    /// Nets whose traces open the pour under this net.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub opened_by: Vec<String>,
    /// Middle of the longest opening.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_mm: Option<(f64, f64)>,
}

impl CriticalReturn {
    /// Worth a warning. Pads and escapes always expose some length, and one
    /// short crossing of another net is often unavoidable on two layers.
    pub fn is_exposed(&self) -> bool {
        (self.covered_percent < 80. && self.uncovered_mm >= 1.)
            || (!self.opened_by.is_empty() && self.uncovered_mm >= 1.5)
    }
}

impl std::fmt::Display for CriticalReturn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} has {} under {:.0}% of its length",
            self.net, self.reference_net, self.covered_percent
        )?;
        if !self.opened_by.is_empty() {
            write!(f, ", opened by {}", self.opened_by.join(", "))?;
        }
        if let Some((x, y)) = self.at_mm {
            write!(f, " near ({x:.1}, {y:.1})")?;
        }
        Ok(())
    }
}

/// Measures critical nets on the finished copper, whether or not the search
/// was asked to care.
pub(crate) fn critical_returns(
    p: &Project,
    b: &Board,
    critical: &BTreeSet<NetSignalId>,
) -> Result<Vec<CriticalReturn>> {
    match ReturnPathPreference::of_board(p, b, critical)? {
        Some(target) => {
            let review = target.measure(p, b)?;
            review.critical(p, &Cutters::collect(&target, p, b)?)
        }
        None => Ok(Vec::new()),
    }
}

impl ReturnPathReview {
    /// The share of each net over the pour and the nets which open it.
    pub(crate) fn critical(&self, p: &Project, cutters: &Cutters) -> Result<Vec<CriticalReturn>> {
        let round = |value: f64, digits: f64| (value * digits).round() / digits;
        let mut out = Vec::new();
        for (net, summary) in &self.by_net {
            if summary.total_nm == 0 {
                continue;
            }
            let gaps = || self.gaps.iter().filter(|gap| gap.net == *net);
            let opened_by: BTreeSet<_> = gaps()
                .flat_map(|gap| cutters.behind(gap))
                .map(|cutter| cutter.net)
                .collect();
            out.push(CriticalReturn {
                net: net.clone(),
                reference_net: self.reference_net.clone(),
                covered_percent: round(summary.covered() * 100., 10.),
                uncovered_mm: round(summary.uncovered_nm as f64 / 1e6, 1000.),
                opened_by: opened_by
                    .into_iter()
                    .map(|net| resolve::net_name(p, net))
                    .collect(),
                at_mm: longest_center(gaps()).map(|at| {
                    let (x, y) = at.to_mm();
                    (round(x, 1000.), round(y, 1000.))
                }),
            });
        }
        Ok(out)
    }
}
