//! Clearances of copper pours against the rules of the board and of net
//! classes. As in LibrePCB, the fill only knows the clearance of the plane
//! itself, while the DRC uses the larger one of all rules.

use std::collections::BTreeSet;

use foilfern_core::project::board::{Board, PlaneConnectStyle};
use foilfern_core::project::{NetClassId, Project};
use foilfern_core::types::{Length, UnsignedLength};
use foilfern_editor::commands::PlaneSettings;

use crate::error::ToolResult;
use crate::resolve;
use crate::tools::board_edit::{ConnectStyleArg, unsigned};

/// The values of a request, all optional.
pub(super) struct PlaneValues {
    pub clearance: Option<f64>,
    pub min_width: Option<f64>,
    pub connect_style: Option<ConnectStyleArg>,
    pub priority: Option<i32>,
    pub keep_islands: Option<bool>,
}

pub(super) fn settings(values: PlaneValues) -> ToolResult<PlaneSettings> {
    let length = |value: Option<f64>, name| value.map(|v| unsigned(v, name)).transpose();
    Ok(PlaneSettings {
        min_width: length(values.min_width, "min_width")?,
        min_clearance_to_copper: length(values.clearance, "clearance")?,
        keep_islands: values.keep_islands,
        priority: values.priority,
        connect_style: values.connect_style.map(|c| match c {
            ConnectStyleArg::Thermal => PlaneConnectStyle::ThermalRelief,
            ConnectStyleArg::Solid => PlaneConnectStyle::Solid,
            ConnectStyleArg::None => PlaneConnectStyle::None,
        }),
        ..PlaneSettings::default()
    })
}

/// The clearance a new pour needs next to all present nets, if it is larger
/// than the default of a plane.
pub(super) fn needed_clearance(p: &Project, board: &Board) -> Option<UnsignedLength> {
    let nets = p.circuit().net_signals().values();
    let classes: BTreeSet<_> = nets.map(|net| net.net_class()).collect();
    let classes = classes.iter().filter_map(|id| p.circuit().net_class(*id));
    let largest = classes.map(|class| class.min_copper_copper_clearance());
    let rule = *board.settings().drc_settings.min_copper_copper_clearance();
    let needed = largest.fold(rule, |a, b| a.max(*b));
    let needed = (needed > PLANE_DEFAULT).then_some(needed)?;
    UnsignedLength::new(needed).ok()
}

/// Default of a new plane, see `BoardPlane::new`.
const PLANE_DEFAULT: Length = Length::new(250_000);

/// Pours which come nearer to the nets of `class` than the class allows, or
/// have such a net themselves.
pub(super) fn tight_planes(p: &Project, class: NetClassId) -> Option<String> {
    let needed = p.circuit().net_class(class)?.min_copper_copper_clearance();
    let mut nets = p.circuit().net_signals().values();
    nets.find(|net| net.net_class() == class)?;
    let planes = p.boards().iter().flat_map(|board| board.planes().values());
    let tight = planes.filter(|plane| plane.min_clearance_to_copper() < needed);
    let names: Vec<_> = tight
        .map(|plane| {
            let net = plane.net().map(|net| resolve::net_name(p, net));
            format!(
                "{} on {} ({} mm, {})",
                net.unwrap_or_else(|| "no net".into()),
                plane.layer().id(),
                plane.min_clearance_to_copper().to_mm(),
                plane.uuid()
            )
        })
        .collect();
    (!names.is_empty()).then(|| {
        format!(
            "Pours keep their own clearance and do not use the one of a net class, so the DRC will report them next to these nets: {}. Raise it with plane_set_outline, clearance {}.",
            names.join(", "),
            needed.to_mm()
        )
    })
}
