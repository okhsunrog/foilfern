//! Coordinate a single transition between two staggered rows of surface
//! pads. No upstream counterpart. Each launch turns through 90 degrees,
//! using paired 45-degree bends, then widens just enough for the vias.
//! Aligned rows share via positions according to pin order on both sides.

use super::{
    Candidate, Frame, LayerScope, P, PairPreference, Router, Run, Wire, distance, merge_collinear,
    separate,
};
use crate::geometry::point_segment_distance;
use foilfern_core::types::{Layer, PositiveLength};

const LANES: [usize; 2] = [0, 1];

fn midpoint([a, b]: [P; 2]) -> P {
    P::new((a.x + b.x) / 2, (a.y + b.y) / 2)
}

/// Local coordinates increase from the top pads towards the bottom pads.
/// Both banks must have the same ordering across the pair.
pub(super) struct Span {
    frame: Frame,
    pads: [[P; 2]; 2],
    reversed: [bool; 2],
    layers: [usize; 2],
    width: PositiveLength,
    clearance: i64,
    pitch: i64,
    flare: i64,
}

impl Span {
    pub(super) fn new(router: &Router<'_>, wires: [Wire; 2], pair: PairPreference) -> Option<Self> {
        let problem = router.problem;
        let rules = &problem.rules;
        let width = router.width_of(wires[0].net);
        let clearance = router
            .clearance_of(wires[0].net)
            .max(router.clearance_of(wires[1].net))
            .to_nm();
        if width != router.width_of(wires[1].net)
            || pair
                .nets
                .iter()
                .any(|net| rules.no_vias.contains(net) || pair.gap.get() < rules.clearance_of(net))
        {
            return None;
        }
        let index = |layer| {
            router
                .routing
                .iter()
                .position(|&i| problem.copper_layers[i] == layer)
        };
        let layers = [index(Layer::TOP_COPPER)?, index(Layer::BOT_COPPER)?];
        let mut pads = [[P::new(0, 0); 2]; 2];
        let mut reversed = [false; 2];
        // Keep enough headroom for the bounded offset search and its
        // integer length arithmetic on externally supplied problems.
        let limit = i64::MAX / 512;
        for i in LANES {
            let w = wires[i];
            if layers.iter().any(|&l| !router.layer_allowed(w.net, l)) {
                return None;
            }
            let [a, b] = [w.a, w.b].map(|t| &problem.terminals[t]);
            let (LayerScope::Only(first), LayerScope::Only(second)) = (&a.layers, &b.layers) else {
                return None;
            };
            let [top, bot] = match (first.as_slice(), second.as_slice()) {
                ([Layer::TOP_COPPER], [Layer::BOT_COPPER]) => [a, b],
                ([Layer::BOT_COPPER], [Layer::TOP_COPPER]) => {
                    reversed[i] = true;
                    [b, a]
                }
                _ => return None,
            };
            for (row, point) in pads.iter_mut().zip([top.position, bot.position]) {
                let p = P::from(point);
                if p.x.unsigned_abs() > limit as u64 || p.y.unsigned_abs() > limit as u64 {
                    return None;
                }
                row[i] = p;
            }
        }
        let trace = width.to_nm().checked_add(pair.gap.to_nm())?;
        let via = rules.via_diameter.to_nm().checked_add(clearance)?.max(
            rules
                .via_drill
                .to_nm()
                .checked_add(rules.drill_clearance.to_nm())?,
        );
        if trace > limit || via > limit {
            return None;
        }
        // Integer centers at equal offsets. Round the spacing outward by
        // at most one nm when the pitch is odd.
        let pitch = (trace + 1) / 2 * 2;
        let flare = (via - pitch + 1).max(0) / 2;
        let [a, b] = pads[0];
        let swap = (a.x - b.x).abs() > (a.y - b.y).abs();
        let [src, dst] = pads.map(midpoint);
        let dx = (dst.x - src.x).signum();
        let dy = (dst.y - src.y).signum();
        if dx == 0 || dy == 0 {
            return None;
        }
        let frame = Frame {
            swap,
            along: if swap { dy } else { dx },
            across: if swap { dx } else { dy },
        };
        let pads = pads.map(|row| row.map(|point| frame.map(point)));
        let [top, bottom] = pads.map(|[p, n]| (p.y - n.y).signum());
        if top == 0 || top != bottom {
            return None;
        }
        Some(Self {
            frame,
            pads,
            reversed,
            layers,
            width,
            clearance,
            pitch,
            flare,
        })
    }

    /// Keep adjacent pairs in order across the connector. A neighboring
    /// via must clear the nearer track as well as its own partner. Use
    /// half a track pitch as the search step across candidate columns.
    fn preferred_column(&self, router: &Router<'_>, bank: &[Self]) -> i64 {
        let [a, b] = self.pads.map(midpoint);
        let mut rank = 0i64;
        for other in bank {
            if other.frame != self.frame {
                continue;
            }
            let [s, t] = other.pads.map(midpoint);
            if s.x != a.x || t.x != b.x || t.y <= a.y || b.y <= s.y {
                continue;
            }
            if s.y > a.y && t.y > b.y {
                rank += 1;
            }
            if s.y < a.y && t.y < b.y {
                rank -= 1;
            }
        }
        let edge = (router.problem.rules.via_diameter.to_nm() + self.width.to_nm() + 1) / 2
            + self.clearance;
        let step = self.pitch / 2;
        let spacing = (self.pitch + self.flare + edge + step - 1) / step;
        rank.saturating_mul(spacing) / 2
    }

    /// Construct both lanes of one face, towards a via pair centered at
    /// (0,0). The opposite face is solved in a frame rotated 180 degrees.
    fn face(&self, pads: [P; 2], lead: i64, bend: i64) -> Option<([Vec<P>; 2], i64)> {
        let pitch = self.pitch;
        let half = pitch / 2;
        let y = midpoint(pads).y;
        // The inside bend starts at the nominal pitch. The outer diagonal
        // must be longer to keep the parallel segments a pitch apart.
        let extra = 2 * pitch - ((2 * (pitch as u128).pow(2) - 1).isqrt() + 1) as i64;
        let sign = if pads[0].y < pads[1].y { 1 } else { -1 };
        let columns = [sign * half, -sign * half];
        let rows = columns.map(|x| y - x);
        let allowance = columns.map(|x| if x > 0 { extra } else { 0 });
        let entries = LANES.map(|i| pads[i].x + lead + (rows[i] - pads[i].y).abs());
        let room = LANES
            .map(|i| (columns[i] - entries[i]).min(-rows[i] - self.flare) - allowance[i] - half);
        let limit = room[0].min(room[1]);
        if limit < half {
            return None;
        }
        let bevel = (limit * bend / 4).max(half);
        let lanes = LANES.map(|i| {
            let turn = bevel + allowance[i];
            let (x, y) = (columns[i], rows[i]);
            let mut line = vec![
                pads[i],
                P::new(pads[i].x + lead, pads[i].y),
                P::new(entries[i], y),
                P::new(x - turn, y),
                P::new(x, y + turn),
                P::new(x, -self.flare),
                P::new(x + x.signum() * self.flare, 0),
            ];
            line.dedup();
            merge_collinear(&mut line);
            line
        });
        let straight = -half - bevel - entries[0].max(entries[1]);
        let exit = -self.flare - y - half - bevel;
        Some((
            lanes,
            straight + exit + distance(P::new(0, 0), P::new(bevel, bevel)),
        ))
    }

    fn proposal(&self, center: P, lead: i64, bend: i64) -> Option<([Vec<Run>; 2], i64)> {
        let (mut top, a) = self.face(
            self.pads[0].map(|p| P::new(p.x - center.x, p.y - center.y)),
            lead,
            bend,
        )?;
        let (mut bottom, b) = self.face(
            self.pads[1].map(|p| P::new(center.x - p.x, center.y - p.y)),
            lead,
            bend,
        )?;
        // The requested gap already passed both net minima. Do not
        // inflate that spacing with the grid-only margin on analytic lines.
        let spacing = (self.width.to_nm() + self.clearance).min(self.pitch);
        if !separate(&top, spacing) || !separate(&bottom, spacing) {
            return None;
        }
        for p in top.iter_mut().flatten() {
            *p = self.frame.unmap(P::new(p.x + center.x, p.y + center.y));
        }
        for p in bottom.iter_mut().flatten() {
            *p = self.frame.unmap(P::new(center.x - p.x, center.y - p.y));
        }
        let runs = LANES.map(|i| {
            let mut runs = vec![
                Run {
                    points: std::mem::take(&mut top[i]),
                    layer: self.layers[0],
                    width: self.width,
                },
                Run {
                    points: std::mem::take(&mut bottom[i]),
                    layer: self.layers[1],
                    width: self.width,
                },
            ];
            if self.reversed[i] {
                runs.reverse();
            }
            runs[1].points.reverse();
            runs
        });
        Some((runs, a + b))
    }

    fn valid(
        &self,
        router: &Router<'_>,
        wires: [Wire; 2],
        runs: &[Vec<Run>; 2],
        vias: [P; 2],
    ) -> bool {
        let radius = self.width.to_nm() as f64 / 2.;
        let keep = router.rules.via_radius + radius + self.clearance as f64;
        LANES.into_iter().all(|i| {
            runs[i][0].points.last() == Some(&vias[i])
                && runs[i][1].points.first() == Some(&vias[i])
                && runs[i].iter().all(|r| {
                    r.points.windows(2).all(|p| {
                        point_segment_distance(vias[1 - i], p[0], p[1]) >= keep
                            && router
                                .items
                                .check_segment(
                                    (p[0], p[1]),
                                    router.routing[r.layer],
                                    wires[i].net,
                                    radius,
                                    None,
                                    &mut |_| false,
                                )
                                .is_ok()
                    })
                })
        }) && !router.vacant_masks.iter().any(|m| {
            LANES
                .into_iter()
                .all(|i| router.exposes(m, &runs[i], std::slice::from_ref(&vias[i])))
        })
    }

    pub(super) fn search(
        &self,
        router: &Router<'_>,
        wires: [Wire; 2],
        bank: &[Self],
        stop: &dyn Fn() -> bool,
    ) -> Option<Candidate> {
        const COLUMNS: i64 = 24;
        const ROWS: i64 = 10;
        let d = self.pitch;
        let m = midpoint(self.pads.map(midpoint));
        let target = self.preferred_column(router, bank).clamp(-COLUMNS, COLUMNS);
        let mut columns: Vec<_> = (-COLUMNS..=COLUMNS).collect();
        columns.sort_by_key(|i| (i - target).abs());
        let mut best: Option<Candidate> = None;
        let offset = d / 2 + self.flare;
        let side = if self.pads[0][0].y < self.pads[0][1].y {
            offset
        } else {
            -offset
        };
        for column in columns {
            let deviation = (column - target).abs();
            if best.is_some() && deviation > 1 {
                break;
            }
            for row in std::iter::once(0).chain((1..=ROWS).flat_map(|i| [i, -i])) {
                if stop() {
                    return None;
                }
                let center = P::new(m.x + column * (d / 2), m.y + row * d);
                let vias = [side, -side].map(|x| self.frame.unmap(P::new(center.x + x, center.y)));
                if !LANES.into_iter().all(|i| {
                    router
                        .items
                        .check_via(vias[i], wires[i].net, None, &mut |_| false)
                        .is_ok()
                }) {
                    continue;
                }
                for lead in [2 * d, 3 * d, d, 0] {
                    for bend in (0..=4).rev() {
                        let Some((runs, trunk)) = self.proposal(center, lead, bend) else {
                            continue;
                        };
                        let lengths = runs.each_ref().map(|lane| {
                            lane.iter()
                                .flat_map(|r| r.points.windows(2))
                                .map(|p| distance(p[0], p[1]))
                                .sum::<i64>()
                        });
                        let skew = lengths[0].abs_diff(lengths[1]);
                        let longer = lengths[0].max(lengths[1]);
                        let unmatched = (lengths[0].min(lengths[1]) - trunk).max(0);
                        // Preserve space for the adjacent launches while
                        // minimizing skew and independently routed length.
                        let score = 10 * i128::from(d) * i128::from(deviation)
                            + i128::from(longer + unmatched)
                            + 4 * i128::from(skew)
                            + router.reference_loss(wires, &runs);
                        if best.as_ref().is_some_and(|c| c.score <= score) {
                            continue;
                        }
                        if self.valid(router, wires, &runs, vias) {
                            best = Some(Candidate {
                                crossovers: Vec::new(),
                                runs,
                                reverse_n: self.reversed[0] != self.reversed[1],
                                lengths,
                                trunk,
                                score,
                            });
                        }
                    }
                }
            }
        }
        best
    }
}
