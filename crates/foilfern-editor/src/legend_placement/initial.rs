//! Initial-device legend placement, extending the native footprint defaults.
//! Exact checks reuse LegendObstacles; only the supplied new device texts move.

use foilfern_core::project::board::{Board, BoardDevice, BoardStrokeTextData, drc};
use foilfern_core::project::{BoardId, BoardMutation, ComponentInstanceId, Mutation, Project};
use foilfern_core::types::{Length, Point, Uuid};
use serde::Serialize;
use std::collections::{BTreeMap, btree_map::Entry};

use super::{LegendCheck, LegendObstacles};
use crate::{Command, Error, Result, Transaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InitialLegendStatus {
    Unchanged,
    Moved,
    NoFit,
    Locked,
    Unverified,
    BudgetExhausted,
    /// Taken off the board on request, since it found no place.
    Hidden,
}

#[derive(Debug)]
pub struct InitialLegendReport {
    pub board: BoardId,
    pub component: ComponentInstanceId,
    pub text: Uuid,
    pub before: BoardStrokeTextData,
    pub status: InitialLegendStatus,
    pub attempts: usize,
    pub before_checks: Option<LegendCheck>,
    pub final_checks: Option<LegendCheck>,
    /// A part which is nearer to the new place than the own one. Only compact
    /// packing tells it.
    pub nearer: Option<ComponentInstanceId>,
    /// Compact packing can reject a requested label and keep an otherwise
    /// clear footprint default. The two poses must be reported independently.
    pub packing_failure: Option<Box<super::compact::PackingFailure>>,
    pub outline_fallbacks: Vec<Uuid>,
    pub estimated_courtyards: Vec<Uuid>,
    pub unknown_devices: Vec<Uuid>,
    pub error: Option<String>,
}

/// Run at the final pose of a newly added device, or of an existing device
/// after a move, rotation or side change, inside the same undo group. Only
/// texts that are not clear at that pose move; clear and locked texts stay.
/// Explicit legend edits must not invoke this command.
pub struct PlaceInitialDeviceLegend {
    pub board: BoardId,
    pub components: Vec<ComponentInstanceId>,
}

impl Command for PlaceInitialDeviceLegend {
    type Output = Vec<InitialLegendReport>;
    fn text(&self) -> String {
        foilfern_i18n::tr!(
            "librepcb::editor::CmdAddDeviceToBoard",
            "Place device legend"
        )
    }
    fn execute(self, tx: &mut Transaction<'_>) -> Result<Self::Output> {
        place(tx, self.board, self.components, || Ok(()))
    }
}

fn candidate(origin: Point, dx: i64, dy: i64) -> Option<Point> {
    Some(Point::new(
        Length::new(origin.x.to_nm().checked_add(dx)?),
        Length::new(origin.y.to_nm().checked_add(dy)?),
    ))
}

/// Valid only while device poses, masks and board geometry are fixed. During
/// initial placement only a text's ink changes, and later texts must see it.
/// A separate review starts with fresh snapshots after any other edits.
#[derive(Default)]
struct Obstacles(BTreeMap<(BoardId, bool), LegendObstacles>);

impl Obstacles {
    fn for_text(
        &mut self,
        project: &Project,
        board: &Board,
        text: &BoardStrokeTextData,
    ) -> drc::Result<&mut LegendObstacles> {
        let top = board
            .settings()
            .silkscreen_layers_top
            .contains(&text.layer());
        match self.0.entry((BoardId(board.uuid()), top)) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => {
                Ok(entry.insert(LegendObstacles::build(project, board, top, None)?))
            }
        }
    }
}

/// At most 16 configured legend texts and 32 nearby translations per device.
/// The rotation, side, layer, font, size and every other device remain intact.
pub fn place<E: From<Error>>(
    tx: &mut Transaction<'_>,
    board_id: BoardId,
    components: impl IntoIterator<Item = ComponentInstanceId>,
    mut checkpoint: impl FnMut() -> std::result::Result<(), E>,
) -> std::result::Result<Vec<InitialLegendReport>, E> {
    let mut reports = Vec::new();
    let mut cache = Obstacles::default();
    for component in components {
        let board = tx
            .project()
            .board(board_id)
            .ok_or_else(|| Error::not_found("Board", board_id))?;
        let device = board
            .device(component)
            .ok_or_else(|| Error::not_found("Device", component))?;
        let texts: Vec<_> = device
            .stroke_texts()
            .values()
            .filter(|text| {
                board
                    .settings()
                    .silkscreen_layers_top
                    .contains(&text.layer())
                    || board
                        .settings()
                        .silkscreen_layers_bot
                        .contains(&text.layer())
            })
            .cloned()
            .collect();
        for (index, text) in texts.into_iter().enumerate() {
            checkpoint()?;
            let project = tx.project();
            let board = project
                .board(board_id)
                .ok_or_else(|| Error::not_found("Board", board_id))?;
            let device = board
                .device(component)
                .ok_or_else(|| Error::not_found("Device", component))?;
            let mut report = InitialLegendReport {
                board: board_id,
                component,
                text: text.uuid(),
                before: text.clone(),
                status: InitialLegendStatus::Unverified,
                attempts: 0,
                before_checks: None,
                final_checks: None,
                nearer: None,
                packing_failure: None,
                outline_fallbacks: Vec::new(),
                estimated_courtyards: Vec::new(),
                unknown_devices: Vec::new(),
                error: None,
            };
            let top = board
                .settings()
                .silkscreen_layers_top
                .contains(&text.layer());
            let bottom = board
                .settings()
                .silkscreen_layers_bot
                .contains(&text.layer());
            if top && bottom {
                report.error = Some("ambiguous_silkscreen_side".into());
            } else if index >= 16 {
                report.status = InitialLegendStatus::BudgetExhausted;
            } else {
                let result = (|| {
                    let obstacles = cache.for_text(project, board, &text)?;
                    report
                        .outline_fallbacks
                        .clone_from(&obstacles.outline_fallbacks);
                    report
                        .estimated_courtyards
                        .clone_from(&obstacles.estimated_courtyards);
                    report
                        .unknown_devices
                        .clone_from(&obstacles.unknown_devices);
                    let mut source = super::stroke(project, board, &text, Some(device))?;
                    let target = (Some(component.0), text.uuid());
                    let (check, _) = obstacles.check_stroke(&source, target)?;
                    let clear = check.clear() && obstacles.unknown_devices.is_empty();
                    report.before_checks = Some(check);
                    if clear {
                        report.status = InitialLegendStatus::Unchanged;
                        return Ok(None);
                    }
                    if text.locked() {
                        report.status = InitialLegendStatus::Locked;
                        return Ok(None);
                    }
                    if !obstacles.unknown_devices.is_empty() {
                        return Ok(None);
                    }
                    let step = (text.height().to_nm() / 2).clamp(500_000, 2_000_000);
                    // A clear position nearer another part's courtyard than
                    // its own reads as that part's name; keep the first one
                    // only in case no position beside its own part is clear.
                    let mut fallback = None;
                    // Prefer translations along board Y, then X; symmetric
                    // alternatives handle all rotations and both board sides.
                    for ring in [1, 2, 4, 8] {
                        for (x, y) in [
                            (0, 1),
                            (0, -1),
                            (1, 0),
                            (-1, 0),
                            (1, 1),
                            (-1, 1),
                            (1, -1),
                            (-1, -1),
                        ] {
                            let Some(position) =
                                candidate(text.position(), x * ring * step, y * ring * step)
                            else {
                                continue;
                            };
                            report.attempts += 1;
                            source.position = position;
                            if obstacles.blocked_stroke(&source, target)? {
                                continue;
                            }
                            let (check, ink) = obstacles.check_stroke(&source, target)?;
                            if check.clear() {
                                if obstacles.owned_by(&ink, component.0) {
                                    let mut trial = text.clone();
                                    trial.set_position(position);
                                    obstacles
                                        .other_texts
                                        .insert((Some(component.0), text.uuid()), ink);
                                    report.status = InitialLegendStatus::Moved;
                                    return Ok(Some(trial));
                                }
                                fallback.get_or_insert((position, ink));
                            }
                        }
                    }
                    if let Some((position, ink)) = fallback {
                        let mut trial = text.clone();
                        trial.set_position(position);
                        obstacles
                            .other_texts
                            .insert((Some(component.0), text.uuid()), ink);
                        report.status = InitialLegendStatus::Moved;
                        return Ok(Some(trial));
                    }
                    report.status = InitialLegendStatus::NoFit;
                    Ok(None)
                })();
                let chosen: std::result::Result<
                    Option<BoardStrokeTextData>,
                    foilfern_core::project::board::drc::Error,
                > = result;
                match chosen {
                    Ok(Some(text)) => {
                        // Custom settings can include a stop-mask layer in the
                        // legend. Its openings then change along with the text.
                        if text.layer().is_stop_mask() {
                            cache.0.clear();
                        }
                        let mut device: BoardDevice = device.clone();
                        device.insert_stroke_text(text);
                        tx.apply(Mutation::Board(BoardMutation::UpdateDevice {
                            board: board_id,
                            device,
                        }))?;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        report.error = Some(error.to_string());
                        report.status = InitialLegendStatus::Unverified;
                    }
                }
            }
            reports.push(report);
        }
    }
    drop(cache);
    review(tx.project(), &mut reports);
    Ok(reports)
}

/// Recheck final text geometry, including after a declarative routing repair.
/// Never calls a finding resolved when geometry cannot be checked.
pub fn review(project: &Project, reports: &mut [InitialLegendReport]) {
    let mut cache = Obstacles::default();
    for report in reports {
        if matches!(
            report.status,
            InitialLegendStatus::BudgetExhausted | InitialLegendStatus::Hidden
        ) || report.error.as_deref() == Some("ambiguous_silkscreen_side")
        {
            continue;
        }
        let check = (|| {
            let board = project
                .board(report.board)
                .ok_or_else(|| Error::not_found("Board", report.board))?;
            let device = board
                .device(report.component)
                .ok_or_else(|| Error::not_found("Device", report.component))?;
            let text = device
                .stroke_texts()
                .get(&report.text)
                .ok_or_else(|| Error::not_found("Text", report.text))?;
            let obstacles = cache
                .for_text(project, board, text)
                .map_err(|e| Error::InvalidArgument(e.to_string()))?;
            report
                .unknown_devices
                .clone_from(&obstacles.unknown_devices);
            obstacles
                .check(project, board, text, Some(device))
                .map_err(|e| Error::InvalidArgument(e.to_string()))
        })();
        match check {
            Ok(check) => {
                if (!check.clear() || !report.unknown_devices.is_empty())
                    && matches!(
                        report.status,
                        InitialLegendStatus::Moved | InitialLegendStatus::Unchanged
                    )
                {
                    report.status = InitialLegendStatus::Unverified;
                }
                report.final_checks = Some(check);
            }
            Err(error) => {
                report.error = Some(error.to_string());
                report.status = InitialLegendStatus::Unverified;
            }
        }
    }
}

impl InitialLegendReport {
    /// An actual conflict or an unavailable mandatory geometric check. Missing
    /// optional courtyard coverage alone does not invalidate a placed device.
    pub fn has_unresolved(&self) -> bool {
        self.packing_failure.is_some()
            || self.error.is_some()
            || self
                .final_checks
                .as_ref()
                .is_none_or(|check| !check.clear())
    }
    /// Estimated courtyards guide the search but do not verify the result.
    pub fn verified_clear(&self) -> bool {
        self.packing_failure.is_none()
            && self.error.is_none()
            && self.unknown_devices.is_empty()
            && self.estimated_courtyards.is_empty()
            && self.final_checks.as_ref().is_some_and(LegendCheck::clear)
    }
}

static_assertions::assert_impl_all!(InitialLegendReport: Send, Sync);
