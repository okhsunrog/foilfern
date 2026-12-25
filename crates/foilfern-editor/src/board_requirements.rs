//! Measure saved board requirements against the actual project geometry.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display};

use foilfern_core::geometry::TraceAnchor;
use foilfern_core::project::board::{
    Board, FootprintPadView, OtherCopper, PadAddress, SenseContact, SenseLine, centerline_length_mm,
};
use foilfern_core::project::board_requirements::{Check, Pad, Requirements, Severity};
use foilfern_core::project::{BoardId, NetSignalId, Project};
use foilfern_core::types::{Layer, Point, PositiveLength, Uuid};
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::routing_service::region::{Copper, copper_matching};
use crate::routing_validation::anchor_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    Pending,
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingReference {
    Board,
    Device,
    Pad,
    PadNet,
    CopperLayer,
    Net,
    TraceOrVia,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Measurement {
    Missing {
        reference: MissingReference,
    },
    NoAnchoredTracePath,
    Position {
        x_mm: f64,
        y_mm: f64,
    },
    Distance {
        distance_mm: f64,
    },
    TracePath {
        length_mm: f64,
        layer_changes: usize,
        layers: BTreeSet<Layer>,
    },
    NetRouting {
        layers: BTreeSet<Layer>,
        via_count: usize,
    },
    SenseLine {
        /// Whether the line leads to its last pad.
        complete: bool,
        /// How far from that pad it touches other copper of the net.
        contact_mm: f64,
        /// The contacts beyond the limit, the farthest first.
        contacts: Vec<Contact>,
        /// Taps which it does not reach.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missing_taps: Vec<String>,
    },
    ProtectedCopper {
        object: Uuid,
        changed: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactKind {
    Pour,
    Trace,
    Via,
    Pad,
}

/// A place where a sense line touches other copper of its net.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    pub with: ContactKind,
    /// The trace or via.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<Uuid>,
    /// The pad, such as `C5.1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad: Option<String>,
    pub layer: Layer,
    pub at_mm: (f64, f64),
    /// Distance from the outline of the pad where the line has to end.
    pub away_mm: f64,
}

impl Contact {
    fn new(project: &Project, board: BoardId, contact: &SenseContact) -> Self {
        let (with, object, pad) = match contact.with {
            OtherCopper::Pour => (ContactKind::Pour, None, None),
            OtherCopper::Trace(id) => (ContactKind::Trace, Some(id), None),
            OtherCopper::Via(id) => (ContactKind::Via, Some(id), None),
            OtherCopper::Pad(pad) => (ContactKind::Pad, None, Some(pad_name(project, board, pad))),
        };
        Self {
            with,
            object,
            pad,
            layer: contact.layer,
            at_mm: contact.at.to_mm(),
            away_mm: contact.away_mm,
        }
    }
}

impl Display for Contact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let with = match (self.with, &self.pad) {
            (_, Some(pad)) => pad.as_str(),
            (ContactKind::Pour, _) => "a pour",
            (ContactKind::Trace, _) => "another trace",
            (ContactKind::Via, _) => "another via",
            (ContactKind::Pad, None) => "a pad",
        };
        let ((x, y), away) = (self.at_mm, self.away_mm);
        write!(
            f,
            "touches {with} at ({x:.2}, {y:.2}), {away:.2} mm from its pad"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub board: BoardId,
    pub severity: Severity,
    pub source: String,
    /// The normalized target and limit, using the native asset units.
    pub check: Check,
    pub status: Status,
    pub measured: Measurement,
}

impl Finding {
    pub fn blocks_routing(&self) -> bool {
        self.severity == Severity::Hard && matches!(self.status, Status::Fail | Status::Unresolved)
    }

    /// Its ID, with the place of a wrong contact.
    pub fn title(&self) -> String {
        match &self.measured {
            Measurement::SenseLine { contacts, .. } if !contacts.is_empty() => {
                format!("{} ({})", self.id, contacts[0])
            }
            _ => self.id.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    pub(crate) findings: Vec<Finding>,
    protected: BTreeMap<Uuid, Copper>,
    protected_rules: BTreeMap<String, Uuid>,
}

pub fn check(project: &Project) -> Result<Vec<Finding>> {
    let requirements = Requirements::load(project)?;
    let boards: BTreeSet<_> = requirements.items().iter().map(|rule| rule.board).collect();
    let mut findings = Vec::new();
    for board in boards {
        findings.extend(State::capture(project, board, &requirements)?.findings);
    }
    findings.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(findings)
}

/// Source evidence for direct routing or import inside an atomic editor transaction.
pub struct RoutingGuard {
    board: BoardId,
    requirements: Requirements,
    before: State,
}

impl RoutingGuard {
    pub fn capture(project: &Project, board: BoardId) -> Result<Self> {
        let requirements = Requirements::load(project)?;
        Self::capture_with(project, board, requirements)
    }

    /// Measures the source using the proposed requirements before an edit
    /// that may also change the saved rules.
    pub fn capture_with(
        project: &Project,
        board: BoardId,
        requirements: Requirements,
    ) -> Result<Self> {
        let before = State::capture(project, board, &requirements)?;
        Ok(Self {
            board,
            requirements,
            before,
        })
    }

    pub fn findings_before(&self) -> &[Finding] {
        &self.before.findings
    }

    pub fn findings_after(&self, project: &Project) -> Result<Vec<Finding>> {
        let after = State::capture(project, self.board, &self.requirements)?;
        Ok(after.findings_after(&self.before).collect())
    }

    pub fn enforce(&self, project: &Project) -> Result<()> {
        let blockers: Vec<_> = self
            .findings_after(project)?
            .into_iter()
            .filter(Finding::blocks_routing)
            .map(|finding| finding.title())
            .collect();
        if blockers.is_empty() {
            Ok(())
        } else {
            Err(crate::Error::BoardRequirementsBlocked(blockers.join(", ")))
        }
    }
}

impl State {
    pub(crate) fn capture(
        project: &Project,
        board: BoardId,
        document: &Requirements,
    ) -> Result<Self> {
        let protected_rules: BTreeMap<_, _> = document
            .on_board(board)
            .filter_map(|rule| match rule.check {
                Check::ProtectedCopper { object } => Some((rule.id.clone(), object)),
                _ => None,
            })
            .collect();
        let native = project.board(board);
        let protected = match native {
            Some(native) if !protected_rules.is_empty() => {
                let ids: BTreeSet<_> = protected_rules.values().copied().collect();
                copper_matching(project, native, |object| ids.contains(&object))?
            }
            _ => BTreeMap::new(),
        };
        let mut lines = match native {
            Some(native) => sense_lines(project, native, document)?,
            None => BTreeMap::new(),
        };
        let mut findings = Vec::new();
        for rule in document.on_board(board) {
            let (status, measured) = match native {
                Some(native) => match lines.remove(&rule.id) {
                    Some(line) => line,
                    None => observe(project, native, &rule.check, &protected)?,
                },
                None => unresolved(MissingReference::Board),
            };
            findings.push(Finding {
                id: rule.id.clone(),
                board,
                severity: rule.severity,
                source: rule.source.clone(),
                check: rule.check.clone(),
                status,
                measured,
            });
        }
        Ok(Self {
            findings,
            protected,
            protected_rules,
        })
    }

    pub(crate) fn findings_after<'a>(
        &'a self,
        before: &'a Self,
    ) -> impl Iterator<Item = Finding> + 'a {
        self.findings.iter().cloned().map(|mut finding| {
            if let Some(id) = before.protected_rules.get(&finding.id)
                && let Some(old) = before.protected.get(id)
                && !self
                    .protected
                    .get(id)
                    .is_some_and(|new| old.same_geometry(new))
            {
                finding.status = Status::Fail;
                finding.measured = Measurement::ProtectedCopper {
                    object: *id,
                    changed: true,
                };
            }
            if finding.status == Status::Pending
                && before.findings.iter().any(|old| {
                    old.id == finding.id
                        && (old.status == Status::Pass
                            || matches!(old.measured, Measurement::TracePath { .. }))
                })
            {
                finding.status = Status::Fail;
            }
            finding
        })
    }
}

fn footprint_pad<'a>(
    project: &'a Project,
    board: &'a Board,
    pad: Pad,
) -> Result<Option<FootprintPadView<'a>>> {
    let Some(device) = board.device(pad.component) else {
        return Ok(None);
    };
    Ok(device.pad(&pad.pad, project.library(), project.circuit())?)
}

fn measured(met: bool, value: Measurement) -> (Status, Measurement) {
    (if met { Status::Pass } else { Status::Fail }, value)
}

fn unresolved(reference: MissingReference) -> (Status, Measurement) {
    (Status::Unresolved, Measurement::Missing { reference })
}

fn pad_name(project: &Project, board: BoardId, (device, pad): PadAddress) -> String {
    let anchor = TraceAnchor::FootprintPad {
        device: device.0,
        pad,
    };
    anchor_name(project, board, anchor)
}

/// The line of a requirement, or what is missing on the board.
fn sense_line(
    project: &Project,
    board: &Board,
    check: &Check,
) -> Result<std::result::Result<SenseLine, MissingReference>> {
    let Check::SenseLine { from, to, taps, .. } = check else {
        return Ok(Err(MissingReference::Pad));
    };
    let mut nets = BTreeSet::new();
    for pad in [from, to].into_iter().chain(taps) {
        let Some(pad) = footprint_pad(project, board, *pad)? else {
            return Ok(Err(MissingReference::Pad));
        };
        nets.insert(pad.net());
    }
    let net = nets.pop_first().flatten().filter(|_| nets.is_empty());
    let line = net.map(|net| SenseLine {
        net,
        from: from.address(),
        to: to.address(),
        taps: taps.iter().map(|tap| tap.address()).collect(),
    });
    Ok(line.ok_or(MissingReference::PadNet))
}

/// A straight piece of a sense line.
pub(crate) struct SenseTrace {
    pub net: NetSignalId,
    pub layer: Layer,
    pub from: Point,
    pub to: Point,
    pub width: PositiveLength,
}

/// The traces of all required sense lines. New copper of their nets has to
/// stay off them, although it may touch any other trace.
pub(crate) fn sense_traces(project: &Project, board: &Board) -> Result<Vec<SenseTrace>> {
    let document = Requirements::load(project)?;
    let mut lines = Vec::new();
    for rule in document.on_board(board.id()) {
        if matches!(rule.check, Check::SenseLine { .. }) {
            lines.extend(sense_line(project, board, &rule.check)?);
        }
    }
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    let copper = project.sense_lines(board.id(), &lines);
    let copper = copper.map_err(crate::Error::from_export)?;
    let own: BTreeSet<_> = copper.into_iter().flat_map(|line| line.traces).collect();
    let mut found = Vec::new();
    for segment in board.net_segments().values() {
        let Some(net) = segment.net() else {
            continue;
        };
        let at =
            |anchor| board.anchor_position(segment, anchor, project.library(), project.circuit());
        for trace in segment
            .traces()
            .values()
            .filter(|t| own.contains(&t.uuid()))
        {
            if let (Some(from), Some(to)) = (at(trace.p1()), at(trace.p2())) {
                found.push(SenseTrace {
                    net,
                    layer: trace.layer(),
                    from,
                    to,
                    width: trace.width(),
                });
            }
        }
    }
    Ok(found)
}

/// Looks at all sense lines of a board at once, since pours with changes are
/// filled for it.
fn sense_lines(
    project: &Project,
    board: &Board,
    document: &Requirements,
) -> Result<BTreeMap<String, (Status, Measurement)>> {
    let mut found = BTreeMap::new();
    let mut lines = Vec::new();
    let mut limits = Vec::new();
    for rule in document.on_board(board.id()) {
        let Check::SenseLine { max_contact, .. } = &rule.check else {
            continue;
        };
        match sense_line(project, board, &rule.check)? {
            Ok(line) => {
                lines.push(line);
                limits.push((rule.id.clone(), max_contact.to_mm()));
            }
            Err(missing) => {
                found.insert(rule.id.clone(), unresolved(missing));
            }
        }
    }
    if lines.is_empty() {
        return Ok(found);
    }
    let copper = project.sense_lines(board.id(), &lines);
    let copper = copper.map_err(crate::Error::from_export)?;
    for ((id, limit), line) in limits.into_iter().zip(copper) {
        let far = line.contacts.iter().filter(|c| c.away_mm > limit);
        let contacts: Vec<_> = far
            .map(|contact| Contact::new(project, board.id(), contact))
            .collect();
        let missing = line.missing.into_iter();
        let missing_taps: Vec<_> = missing
            .map(|pad| pad_name(project, board.id(), pad))
            .collect();
        let status = if !contacts.is_empty() {
            Status::Fail
        } else if line.reaches && missing_taps.is_empty() {
            Status::Pass
        } else {
            Status::Pending
        };
        let measured = Measurement::SenseLine {
            complete: line.reaches,
            contact_mm: line.contacts.first().map_or(0., |c| c.away_mm),
            contacts,
            missing_taps,
        };
        found.insert(id, (status, measured));
    }
    Ok(found)
}

fn observe(
    project: &Project,
    board: &Board,
    check: &Check,
    protected: &BTreeMap<Uuid, Copper>,
) -> Result<(Status, Measurement)> {
    let valid_layers = |layers: &Option<BTreeSet<Layer>>| {
        layers.as_ref().is_none_or(|layers| {
            layers
                .iter()
                .all(|layer| board.copper_layers().contains(layer))
        })
    };
    let assigned = |net: &NetSignalId| project.circuit().net_signal(*net).is_some();
    Ok(match check {
        Check::DeviceRegion {
            component,
            min,
            max,
        } => {
            let Some(device) = board.device(*component) else {
                return Ok(unresolved(MissingReference::Device));
            };
            let position = device.position();
            let (x, y) = position.to_mm();
            measured(
                (min.x..=max.x).contains(&position.x) && (min.y..=max.y).contains(&position.y),
                Measurement::Position { x_mm: x, y_mm: y },
            )
        }
        Check::PadDistance {
            from,
            to,
            max_distance,
        } => {
            let (Some(a), Some(b)) = (
                footprint_pad(project, board, *from)?,
                footprint_pad(project, board, *to)?,
            ) else {
                return Ok(unresolved(MissingReference::Pad));
            };
            let distance = centerline_length_mm(a.position(), b.position());
            measured(
                distance <= max_distance.to_mm(),
                Measurement::Distance {
                    distance_mm: distance,
                },
            )
        }
        Check::TracePath {
            from,
            to,
            net,
            max_length,
            max_layer_changes,
            layers,
        } => {
            let (Some(a), Some(b)) = (
                footprint_pad(project, board, *from)?,
                footprint_pad(project, board, *to)?,
            ) else {
                return Ok(unresolved(MissingReference::Pad));
            };
            if a.net() != Some(*net) || b.net() != Some(*net) || !assigned(net) {
                return Ok(unresolved(MissingReference::PadNet));
            }
            if !valid_layers(layers) {
                return Ok(unresolved(MissingReference::CopperLayer));
            }
            let Some(path) = project
                .trace_path(board.id(), *net, from.address(), to.address())
                .map_err(crate::Error::from_export)?
            else {
                return Ok((Status::Pending, Measurement::NoAnchoredTracePath));
            };
            let used: BTreeSet<_> = path.traces.iter().map(|trace| trace.layer).collect();
            measured(
                max_length.is_none_or(|limit| path.length_mm <= limit.to_mm())
                    && max_layer_changes.is_none_or(|limit| path.layer_changes <= limit)
                    && layers
                        .as_ref()
                        .is_none_or(|allowed| used.is_subset(allowed)),
                Measurement::TracePath {
                    length_mm: path.length_mm,
                    layer_changes: path.layer_changes,
                    layers: used,
                },
            )
        }
        Check::NetRouting {
            net,
            layers,
            allow_vias,
            ..
        } => {
            if !assigned(net) {
                return Ok(unresolved(MissingReference::Net));
            }
            if !valid_layers(layers) {
                return Ok(unresolved(MissingReference::CopperLayer));
            }
            let mut used = BTreeSet::new();
            let mut vias = 0;
            for segment in board
                .net_segments()
                .values()
                .filter(|segment| segment.net() == Some(*net))
            {
                used.extend(segment.traces().values().map(|trace| trace.layer()));
                vias += segment.vias().len();
            }
            measured(
                layers
                    .as_ref()
                    .is_none_or(|allowed| used.is_subset(allowed))
                    && (*allow_vias != Some(false) || vias == 0),
                Measurement::NetRouting {
                    layers: used,
                    via_count: vias,
                },
            )
        }
        // Measured together by `sense_lines()`.
        Check::SenseLine { .. } => unresolved(MissingReference::Pad),
        Check::ProtectedCopper { object } => {
            if protected.contains_key(object) {
                (
                    Status::Pass,
                    Measurement::ProtectedCopper {
                        object: *object,
                        changed: false,
                    },
                )
            } else {
                unresolved(MissingReference::TraceOrVia)
            }
        }
    })
}
