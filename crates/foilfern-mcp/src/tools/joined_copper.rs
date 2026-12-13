//! Rectangular drawing dimensions for one continuous top copper pad.
//! Use the same integer Clipper 1 implementation as native output. Each
//! rectangle must contribute its full area and share an edge with the rest.
use crate::{ToolError, ToolResult};
use clipper::{IntPoint, PolyFillType};
use foilfern_core::utils::clipper_helpers::{self, ClipperPath};
use std::collections::HashSet;

/// Inputs are centers and sizes in nanometers, in one coordinate system.
pub(super) fn outline(rects: &[[i64; 4]]) -> ToolResult<ClipperPath> {
    if !(2..=1024).contains(&rects.len()) {
        return Err(ToolError::invalid(
            "Joining a pad needs 2 to 1024 rectangular lands.",
        ));
    }
    let mut paths = Vec::with_capacity(rects.len());
    let mut total = 0i128;
    for &[x, y, w, h] in rects {
        if [x, y, w, h]
            .iter()
            .any(|v| v.unsigned_abs() > 2_000_000_000)
            || w <= 0
            || h <= 0
            || w % 2 != 0
            || h % 2 != 0
        {
            return Err(ToolError::invalid(
                "Joined rectangles need positive, even-nanometer sizes and coordinates within 2 m.",
            ));
        }
        let (l, r, b, t) = (x - w / 2, x + w / 2, y - h / 2, y + h / 2);
        total += i128::from(w) * i128::from(h);
        paths.push(vec![
            IntPoint::new(l, b),
            IntPoint::new(r, b),
            IntPoint::new(r, t),
            IntPoint::new(l, t),
        ]);
    }
    clipper_helpers::unite(&mut paths, PolyFillType::NonZero)
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let [path] = paths.as_mut_slice() else {
        return Err(ToolError::invalid(
            "Joined lands must form one connected outline without holes.",
        ));
    };
    // A vertex shared only at a corner is not a conducting edge. Check area
    // directly in nm², since f64 loses tiny overlaps for large coordinates.
    let mut seen = HashSet::new();
    let mut twice_area = 0i128;
    for (a, b) in path.iter().zip(path.iter().cycle().skip(1)) {
        if !seen.insert(*a) {
            return Err(ToolError::invalid(
                "Joined lands must share an edge, not just a corner.",
            ));
        }
        twice_area += i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y);
    }
    if twice_area.abs() != 2 * total {
        return Err(ToolError::invalid("Joined rectangles must not overlap."));
    }
    Ok(std::mem::take(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disjoint_corner_overlap_and_hole_are_not_continuous_copper() {
        for p in [
            [11, 0, 10, 10],
            [10, 10, 10, 10],
            [9, 0, 10, 10],
            [10, 0, 9, 10],
            [i64::MIN, 0, 10, 10],
        ] {
            assert!(outline(&[[0, 0, 10, 10], p]).is_err(), "{p:?}");
        }
        let ring = [[0, 4, 10, 2], [0, -4, 10, 2], [-4, 0, 2, 6], [4, 0, 2, 6]];
        assert!(outline(&ring).is_err());
        let tabs = [[0, 0, 10, 10], [3, 6, 2, 2], [-3, 6, 2, 2]];
        let path = outline(&tabs).unwrap();
        assert_eq!(path.len(), 12);
        assert!(path.contains(&IntPoint::new(4, 7)));
    }
}
