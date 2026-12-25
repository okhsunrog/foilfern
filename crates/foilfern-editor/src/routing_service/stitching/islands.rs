//! A via for each island of a pour.
//!
//! Traces and parts cut a ground pour on the outer layers into pieces. The
//! fill drops the ones without a connection, or leaves them floating, although
//! the ground plane lies right below.

use std::collections::BTreeSet;

use clipper::PolyFillType::NonZero;
use foilfern_autoroute::ViaPlaces;
use foilfern_core::project::BoardId;
use foilfern_core::project::board::{BoardPhysicalGeometry, PlaneFragmentStatus};
use foilfern_core::types::{Layer, Length, Point};
use foilfern_core::utils::clipper_helpers as ch;

use super::{Paths, PlannedStitching, courtyards, grow, inside, openings_and_holes};
use crate::commands::autoroute::extract_problem;
use crate::commands::{Autoroute, resolve_board};
use crate::{Error, ProjectEditor, Result};

/// Distance of the places looked at.
const STEP: i64 = 100_000;

/// The fills of a net on one layer, each less the radius of a via.
struct Fills {
    layer: Layer,
    connected: Paths,
    islands: Vec<Paths>,
}

impl PlannedStitching {
    /// A place for a via on each island of `least` mm² or more, the
    /// largest first, `None` if there is no room. The pour of another layer
    /// has to be connected there. A place beside parts is better than one
    /// below them, then one close to the middle of the island.
    pub(super) fn island_places(
        &self,
        sandbox: &ProjectEditor,
        board: BoardId,
        layers: &[Layer],
        (drill, size): (Length, Length),
        least: f64,
    ) -> Result<Vec<Option<Point>>> {
        let project = sandbox.project();
        let model = resolve_board(project, Some(board))?;
        let radius = Length::new(size.to_nm() / 2);
        let tolerance = BoardPhysicalGeometry::arc_tolerance();
        let mut fills = Vec::new();
        for &layer in layers {
            let job = project
                .plane_job(board, None)
                .map_err(Error::from_export)?
                .ok_or_else(|| Error::not_found("Plane", self.net.0))?;
            let fragments = job
                .net_fragments(layer, self.net)
                .map_err(Error::from_export)?;
            let mut own = Fills {
                layer,
                connected: Paths::new(),
                islands: Vec::new(),
            };
            let mut islands = Vec::new();
            for fragment in fragments {
                let copper = vec![ch::path_to_clipper(&fragment.outline, tolerance)];
                match fragment.status {
                    PlaneFragmentStatus::Connected => own.connected.extend(copper),
                    _ if fragment.area_mm2() >= least => {
                        islands.push((fragment.area_mm2(), copper));
                    }
                    _ => {}
                }
            }
            // A little less than the via, against rounding.
            let less = Length::new(-radius.to_nm() - 10_000);
            ch::unite(&mut own.connected, NonZero)?;
            own.connected = grow(own.connected, less)?;
            islands.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, copper) in islands {
                own.islands.push(grow(copper, less)?);
            }
            fills.push(own);
        }
        if fills.iter().all(|fills| fills.islands.is_empty()) {
            return Ok(Vec::new());
        }
        let mut blocked = openings_and_holes(project, model, drill, size)?;
        ch::unite(&mut blocked, NonZero)?;
        let mut parts = grow(courtyards(project, model)?, radius)?;
        ch::unite(&mut parts, NonZero)?;
        let options = Autoroute {
            board: Some(board),
            via_drill: self.drill,
            via_size: self.size,
            ..Default::default()
        };
        let extracted =
            extract_problem(project, board, &options, Some(&BTreeSet::from([self.net])))?;
        let clear = ViaPlaces::new(&extracted.problem, self.net.0)?;
        let web = *model.settings().drc_settings.min_drill_drill_clearance();
        let spacing = (drill + web).to_mm();
        let mut taken: Vec<(f64, f64)> = Vec::new();
        let mut places = Vec::new();
        for own in &fills {
            let below = |x, y| {
                let others = fills.iter().filter(|other| other.layer != own.layer);
                others
                    .into_iter()
                    .any(|other| inside(&other.connected, x, y))
            };
            for island in &own.islands {
                let within = self.places_in(island);
                let mut ranked: Vec<_> = within
                    .into_iter()
                    .filter(|&(x, y)| below(x, y) && !inside(&blocked, x, y))
                    .collect();
                let middle = middle(&ranked);
                ranked.sort_by_cached_key(|&(x, y)| {
                    let (dx, dy) = (x - middle.0, y - middle.1);
                    let far = i128::from(dx) * i128::from(dx) + i128::from(dy) * i128::from(dy);
                    (inside(&parts, x, y), far, x, y)
                });
                let place = ranked
                    .into_iter()
                    .map(|(x, y)| Point::from_nm(x, y))
                    .find(|place| {
                        let at = place.to_mm();
                        let apart = |t: &(f64, f64)| libm::hypot(t.0 - at.0, t.1 - at.1) >= spacing;
                        taken.iter().all(apart) && clear.is_clear(*place)
                    });
                taken.extend(place.map(|place| place.to_mm()));
                places.push(place);
            }
        }
        Ok(places)
    }

    /// Places on a grid within an area and the region of the request.
    fn places_in(&self, area: &Paths) -> Vec<(i64, i64)> {
        let points = || area.iter().flatten();
        let (Some(left), Some(right)) = (points().map(|p| p.x).min(), points().map(|p| p.x).max())
        else {
            return Vec::new();
        };
        let (low, high) = points().fold((i64::MAX, i64::MIN), |(low, high), p| {
            (low.min(p.y), high.max(p.y))
        });
        let limits = self.area.map(|(a, b)| {
            let [x, y] =
                [(a.x, b.x), (a.y, b.y)].map(|(a, b)| (a.min(b).to_nm(), a.max(b).to_nm()));
            (x, y)
        });
        let within = |x: i64, y: i64| {
            limits.is_none_or(|(across, up)| {
                (across.0..=across.1).contains(&x) && (up.0..=up.1).contains(&y)
            })
        };
        let grid = |low: i64, high: i64| low.div_euclid(STEP) + 1..=high.div_euclid(STEP);
        let mut found = Vec::new();
        for y in grid(low, high).map(|j| j * STEP) {
            for x in grid(left, right).map(|i| i * STEP) {
                if within(x, y) && inside(area, x, y) {
                    found.push((x, y));
                }
            }
        }
        found
    }
}

fn middle(places: &[(i64, i64)]) -> (i64, i64) {
    let count = places.len().max(1) as i128;
    let mean = |of: fn(&(i64, i64)) -> i64| {
        let sum: i128 = places.iter().map(|place| i128::from(of(place))).sum();
        (sum / count) as i64
    };
    (mean(|place| place.0), mean(|place| place.1))
}
