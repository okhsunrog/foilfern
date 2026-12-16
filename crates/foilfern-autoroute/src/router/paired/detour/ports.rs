//! Short checked breakouts connecting pad centers to the paired search lattice.

use super::{BTreeMap, Context, P, Pose, distance, merge_collinear};
use crate::LayerScope;

#[derive(Clone)]
pub(super) struct Port {
    pub lanes: [Vec<P>; 2],
    pub lengths: [i64; 2],
    /// Pad-side runs up to the two through vias, if a layer change
    /// occurs immediately at the launch.
    pub surface: Option<(usize, [Vec<P>; 2])>,
}

impl Context<'_, '_> {
    /// Generate launches in a pad-row frame. For the destination rotate
    /// the heading back into the direction of travel after checking.
    pub(super) fn ports(&self, ids: [usize; 2], destination: bool) -> BTreeMap<Pose, Port> {
        let mut ports = BTreeMap::new();
        let pads = ids.map(|i| &self.router.problem.terminals[i]);
        let centers = pads.map(|p| P::from(p.position));
        let mid = P::new(
            (centers[0].x + centers[1].x) / 2,
            (centers[0].y + centers[1].y) / 2,
        );
        let step = self.step;
        for &layer in &self.layers {
            let face = self.router.problem.copper_layers[self.router.routing[layer]];
            if pads
                .iter()
                .any(|pad| matches!(&pad.layers,LayerScope::Only(l) if !l.contains(&face)))
            {
                continue;
            }
            for heading in [0, 2, 4, 6] {
                let base = Pose {
                    p: mid,
                    heading,
                    hand: 1,
                    layer,
                };
                let forward = base.point(1, 0);
                let right = base.point(0, 1);
                let project = |p: P, axis: P| {
                    (p.x - mid.x) * (axis.x - mid.x) + (p.y - mid.y) * (axis.y - mid.y)
                };
                let along = centers.map(|p| project(p, forward));
                let across = centers.map(|p| project(p, right));
                let side = (across[1] - across[0]).signum();
                // For pads in line with travel either pin can reach its
                // rail first. Check both choices and leave room for the
                // far trace to pass the near land.
                let hands: &[i64] = if side == 0 {
                    &[-1, 1]
                } else {
                    std::slice::from_ref(&side)
                };
                for &hand in hands {
                    let mut frame = Pose { hand, ..base };
                    // Snap the cross section, keeping the off-grid pin exact.
                    let origin = (right.x - mid.x) * mid.x + (right.y - mid.y) * mid.y;
                    let snap = (origin + step / 2).div_euclid(step) * step - origin;
                    let x = (forward.x - mid.x) * mid.x + (forward.y - mid.y) * mid.y;
                    let shifts: &[i64] = if side == 0 {
                        &[-1, 1, -2, 2, -3, 3, -4, 4]
                    } else {
                        &[0, -1, 1, -2, 2]
                    };
                    for &shift in shifts {
                        let lateral = snap + step * shift;
                        let rails = [lateral - hand * self.half, lateral + hand * self.half];
                        let spread = [0usize, 1].map(|i| (rails[i] - across[i]).abs());
                        for lead in [0, step, 2 * step, 3 * step, 5 * step] {
                            let reach =
                                lead + step + (along[0] + spread[0]).max(along[1] + spread[1]);
                            let u = (x + reach + step - 1).div_euclid(step) * step - x;
                            frame.p = base.point(u, lateral);
                            let mut lanes = [0usize, 1].map(|i| {
                                let mut line = vec![
                                    centers[i],
                                    base.point(along[i] + lead, across[i]),
                                    base.point(along[i] + lead + spread[i], rails[i]),
                                    base.point(u, rails[i]),
                                ];
                                line.dedup();
                                merge_collinear(&mut line);
                                line
                            });
                            if !self.lanes_clear(layer, &lanes[0], &lanes[1]) {
                                continue;
                            }
                            let pose = if destination {
                                for lane in &mut lanes {
                                    lane.reverse();
                                }
                                frame.reversed()
                            } else {
                                frame
                            };
                            let lengths = lanes
                                .each_ref()
                                .map(|lane| lane.windows(2).map(|p| distance(p[0], p[1])).sum());
                            ports.entry(pose).or_insert(Port {
                                lanes,
                                lengths,
                                surface: None,
                            });
                        }
                    }
                }
            }
        }
        ports
    }
}
