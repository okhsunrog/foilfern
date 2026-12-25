//! Joins trace ends which lie on another trace of their net (original, no
//! upstream counterpart).
//!
//! A trace given by coordinates can end in the middle of another one, or
//! pass over the end of an older one. The copper touches, but only a common
//! anchor makes it a connection.

use super::*;

/// Largest distance of an end from the middle of the trace below it. It
/// allows for rounded coordinates, not for more.
const NEAR: f64 = 10_000.;

/// Splits traces of these nets where another trace of the net ends on them.
#[derive(Debug, Clone)]
pub struct JoinLooseEnds {
    pub board: BoardId,
    pub nets: BTreeSet<NetSignalId>,
}

/// A trace which was split, with its halves.
pub type SplitTrace = (Uuid, [Uuid; 2]);

/// The end of a trace on the middle of another one.
struct Touch {
    junction: Uuid,
    segment: NetSegmentId,
    trace: Trace,
    trace_segment: NetSegmentId,
}

impl JoinLooseEnds {
    fn find(&self, p: &Project) -> Result<Option<Touch>> {
        let board = resolve::board(p, Some(self.board))?;
        let own =
            |segment: &&BoardNetSegment| segment.net().is_some_and(|n| self.nets.contains(&n));
        let segments: Vec<_> = board.net_segments().values().filter(own).collect();
        for segment in &segments {
            for junction in segment.junctions().values() {
                let anchor = TraceAnchor::Junction(junction.uuid());
                let mut traces = segment.traces_at(anchor);
                let (Some(end), None) = (traces.next(), traces.next()) else {
                    continue;
                };
                let at = junction.position();
                let touches = |other: &BoardNetSegment, trace: &Trace| {
                    let place =
                        |anchor| board.anchor_position(other, anchor, p.library(), p.circuit());
                    let (Some(a), Some(b)) = (place(trace.p1()), place(trace.p2())) else {
                        return false;
                    };
                    let nearest = toolbox::nearest_point_on_line(at, a, b);
                    let distance = |q: Point| (at - q).length().to_nm() as f64;
                    distance(nearest) <= NEAR && distance(a) > NEAR && distance(b) > NEAR
                };
                for other in segments.iter().filter(|other| other.net() == segment.net()) {
                    let found = other.traces().values().find(|trace| {
                        trace.uuid() != end.uuid()
                            && trace.layer() == end.layer()
                            && touches(other, trace)
                    });
                    if let Some(trace) = found {
                        return Ok(Some(Touch {
                            junction: junction.uuid(),
                            segment: segment.id(),
                            trace: trace.clone(),
                            trace_segment: other.id(),
                        }));
                    }
                }
            }
        }
        Ok(None)
    }
}

impl Command for JoinLooseEnds {
    type Output = Vec<SplitTrace>;

    fn text(&self) -> String {
        "Join trace ends".into()
    }

    fn execute(self, tx: &mut Transaction<'_>) -> Result<Self::Output> {
        let mut split = Vec::new();
        while let Some(touch) = self.find(tx.project())? {
            let old = &touch.trace;
            let joint = TraceAnchor::Junction(touch.junction);
            let half = |end| Trace::new(Uuid::new_random(), old.layer(), old.width(), joint, end);
            let halves = [half(old.p1()), half(old.p2())];
            split.push((old.uuid(), [halves[0].uuid(), halves[1].uuid()]));
            let elements = BoardSegmentElements {
                traces: halves.into(),
                ..BoardSegmentElements::default()
            };
            let segment = BoardNetSegmentRef {
                board: self.board,
                segment: touch.trace_segment,
            };
            if touch.segment == touch.trace_segment {
                tx.apply(brd(BoardMutation::AddNetSegmentElements {
                    segment,
                    elements,
                }))?;
            } else {
                combine_board_segments(
                    tx,
                    self.board,
                    touch.segment,
                    touch.trace_segment,
                    elements,
                )?;
            }
            tx.apply(brd(BoardMutation::RemoveNetSegmentElements {
                segment,
                elements: foilfern_core::project::board::BoardSegmentItems {
                    traces: vec![old.uuid()],
                    ..Default::default()
                },
            }))?;
        }
        Ok(split)
    }
}
