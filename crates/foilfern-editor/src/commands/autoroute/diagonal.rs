//! Exact pin spacings for diagonal footprint rows. The board contains
//! separately rounded positions, while local pad centers retain the pitch.
//! Only neighboring surface contacts of the same device share a frame.

use std::collections::BTreeMap;

use foilfern_autoroute::{DiagonalPair, TerminalId};
use foilfern_core::geometry::PadShape;
use foilfern_core::project::{Project, board::BoardDevice};
use foilfern_core::types::{Length, PositiveLength};

use super::Builder;

#[derive(Clone, Copy)]
struct Site {
    terminal: TerminalId,
    position: i64,
    span: PositiveLength,
}

/// A KiCad file rotated and saved again may contain alternating 399999
/// and 400001 nm steps. Require an integral end-to-end pitch and at most
/// one nanometer of deviation at every center. Only used on explicit opt-in.
fn uniform_pitch(positions: impl ExactSizeIterator<Item = i64>) -> Option<i64> {
    let intervals = i64::try_from(positions.len()).ok()?.checked_sub(1)?;
    if intervals < 3 {
        return None;
    }
    let mut positions = positions;
    let start = positions.next()?;
    let offsets = positions
        .map(|p| p.checked_sub(start))
        .collect::<Option<Vec<_>>>()?;
    let length = *offsets.last()?;
    if length <= 0 || length % intervals != 0 {
        return None;
    }
    let pitch = length / intervals;
    offsets
        .iter()
        .zip(1..)
        .all(|(&x, n)| x.abs_diff(pitch * n) <= 1)
        .then_some(pitch)
}

impl Builder<'_> {
    pub(super) fn diagonal_rows(
        &mut self,
        project: &Project,
        device: &BoardDevice,
        fit: bool,
    ) -> crate::Result<()> {
        let mut rows: BTreeMap<_, Vec<Site>> = BTreeMap::new();
        for pad in device.pads(project.library(), project.circuit())? {
            let Some(&terminal) = self.terminals_by_anchor.get(&pad.trace_anchor()) else {
                continue;
            };
            let local = pad.properties();
            if local.is_tht()
                || local.shape() != PadShape::RoundedRect
                || local.rotation().to_micro_deg() % 90_000_000 != 0
            {
                continue;
            }
            let (mut width, mut height) = (local.width(), local.height());
            if local.rotation().to_micro_deg() % 180_000_000 != 0 {
                std::mem::swap(&mut width, &mut height);
            }
            let p = local.position();
            for (horizontal, fixed, variable, span) in
                [(true, p.y, p.x, width), (false, p.x, p.y, height)]
            {
                rows.entry((pad.solder_layer(), horizontal, fixed))
                    .or_default()
                    .push(Site {
                        terminal,
                        position: variable.to_nm(),
                        span,
                    });
            }
        }
        for row in rows.values_mut().filter(|row| row.len() > 1) {
            row.sort_by_key(|s| s.position);
            let nominal = fit
                .then(|| uniform_pitch(row.iter().map(|s| s.position)))
                .flatten();
            for pair in row.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let Some(distance) = b.position.checked_sub(a.position).filter(|&v| v > 0) else {
                    continue;
                };
                let pitch = nominal
                    .filter(|&n| n.abs_diff(distance) <= 1)
                    .unwrap_or(distance);
                self.problem.diagonal_pairs.push(DiagonalPair {
                    pads: [a.terminal, b.terminal],
                    spans: [a.span, b.span],
                    pitch: Length::new(pitch),
                    fitted: pitch != distance,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inferred_rows_require_consistent_centers_and_integral_endpoints() {
        let pitch = |row: &[i64]| uniform_pitch(row.iter().copied());
        assert_eq!(pitch(&[0, 400001, 800000, 1200000]), Some(400000));
        assert_eq!(pitch(&[0, 399999, 799998, 1199997]), Some(399999));
        assert_eq!(pitch(&[0, 400002, 800000, 1200000]), None);
        assert_eq!(pitch(&[0, 400000, 800000, 1199999]), None);
        assert_eq!(pitch(&[0, 399999, 800000]), None);
        assert_eq!(pitch(&[0, 400000]), None);
        assert_eq!(pitch(&[i64::MIN, 0, 1, i64::MAX]), None);
    }
}
