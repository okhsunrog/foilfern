//! Which pours carry a supply, so that signals should not cut them.
//! No upstream counterpart.

use foilfern_autoroute::SupplyPour;
use foilfern_core::project::NetSignalId;
use foilfern_core::project::board::{Board, BoardPlane};
use foilfern_core::types::Layer;

use super::polygon_points;

/// Pours over a larger share of the board fill the layer. Every signal on it
/// has to cut them, and they lead the current around the cut.
const FILLS_LAYER: f64 = 0.5;

/// Area of the board in square millimeters.
fn board_area(board: &Board) -> f64 {
    let outlines = board.polygons().values();
    let outlines = outlines.filter(|p| p.layer() == Layer::BOARD_OUTLINES);
    outlines
        .map(|p| p.path().calc_area_of_straight_segments().abs())
        .fold(0., f64::max)
}

/// The planes which connect the parts of a supply, with their nets. A net
/// which also fills a layer is not one of them.
pub(crate) fn supply_planes(board: &Board) -> Vec<(&BoardPlane, NetSignalId)> {
    let limit = board_area(board) * FILLS_LAYER;
    let area = |plane: &BoardPlane| plane.outline().calc_area_of_straight_segments().abs();
    let planes = || board.planes().values().filter_map(|p| Some((p, p.net()?)));
    let fills = |net| planes().any(|(plane, own)| own == net && area(plane) >= limit);
    planes().filter(|(_, net)| !fills(*net)).collect()
}

/// The copper of these planes, or their outline before the first fill.
pub(super) fn supply_pours(board: &Board) -> Vec<SupplyPour> {
    let copper = |(plane, net): (&BoardPlane, NetSignalId)| {
        let filled = board.derived().fragments_of(plane.id());
        let mut fragments: Vec<_> = filled.iter().map(polygon_points).collect();
        if fragments.is_empty() {
            fragments.push(polygon_points(plane.outline()));
        }
        SupplyPour {
            net: net.0,
            layer: plane.layer(),
            fragments,
        }
    };
    supply_planes(board).into_iter().map(copper).collect()
}
