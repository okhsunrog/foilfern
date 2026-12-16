//! Placement leads from failed connections. These describe individual
//! obstructions and endpoints. Only a checked placement trial can establish
//! a connectivity improvement.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::board::Board;
use foilfern_core::project::{ComponentInstanceId, Project};
use foilfern_core::types::Point;

use super::{RoutingObject, RoutingSearchBlocker, UnroutedAirWire, resolve};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementRole {
    Blocker,
    Endpoint,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingPlacementHint {
    pub component: ComponentInstanceId,
    pub name: String,
    pub net: String,
    pub role: PlacementRole,
    /// Index in failed_requests.
    pub failure: usize,
    /// Number of exact hits on that device for this connection.
    pub hits: usize,
    /// Index in the failure's full search_evidence, if there was an exact hit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<usize>,
    /// Shift that clears just the sampled edge for a blocker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clearance_shift_nm: Option<Point>,
}

pub(crate) fn hints(
    p: &Project,
    b: &Board,
    failures: &[UnroutedAirWire],
    targets: Option<&BTreeSet<ComponentInstanceId>>,
) -> Vec<RoutingPlacementHint> {
    let mut hints = BTreeMap::<ComponentInstanceId, RoutingPlacementHint>::new();
    for (index, failure) in failures.iter().enumerate() {
        if matches!(
            failure.reason.as_str(),
            "cancelled" | "unsupported_anchor" | "outside_region"
        ) {
            continue;
        }
        let mut devices = BTreeMap::<ComponentInstanceId, RoutingPlacementHint>::new();
        let movable = |id: &ComponentInstanceId| {
            targets.is_none_or(|allowed| allowed.contains(id))
                && b.device(*id).is_some_and(|d| !d.locked())
        };
        let hint = |component, role| RoutingPlacementHint {
            component,
            name: resolve::component_name(p, component),
            net: failure.net_name.clone(),
            role,
            failure: index,
            hits: 0,
            sample: None,
            clearance_shift_nm: None,
        };
        for anchor in [failure.p1, failure.p2] {
            if let Some(id) = RoutingObject::from_anchor(anchor)
                .device_uuid
                .map(ComponentInstanceId)
                && movable(&id)
            {
                devices.insert(id, hint(id, PlacementRole::Endpoint));
            }
        }
        for (i, sample) in failure.search_evidence.iter().enumerate() {
            let Some(RoutingSearchBlocker::Existing { object }) = &sample.blocker else {
                continue;
            };
            let Some(id) = object.device_uuid.map(ComponentInstanceId).filter(movable) else {
                continue;
            };
            let device = devices
                .entry(id)
                .or_insert_with(|| hint(id, PlacementRole::Blocker));
            device.hits += 1;
            // Do not suggest translating an obstacle relative to its own
            // endpoint. Both features would move together.
            if device.role == PlacementRole::Endpoint {
                continue;
            }
            if device.sample.is_none()
                || sample.clearance_shift_nm.is_some_and(|delta| {
                    device
                        .clearance_shift_nm
                        .is_none_or(|old| delta.length() < old.length())
                })
            {
                device.sample = Some(i);
                device.clearance_shift_nm = sample.clearance_shift_nm;
            }
        }
        for (id, new) in devices {
            let priority =
                |entry: &RoutingPlacementHint| (entry.role == PlacementRole::Blocker, entry.hits);
            if hints
                .get(&id)
                .is_none_or(|old| priority(&new) > priority(old))
            {
                hints.insert(id, new);
            }
        }
    }
    let mut result: Vec<_> = hints.into_values().collect();
    result.sort_by_key(|h| {
        (
            h.role == PlacementRole::Endpoint,
            std::cmp::Reverse(h.hits),
            h.failure,
            h.component,
        )
    });
    result.truncate(8);
    result
}
