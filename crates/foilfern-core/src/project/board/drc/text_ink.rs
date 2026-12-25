//! The printed area of one stroke text, for many tests against other areas
//! (original implementation, no upstream counterpart).
//!
//! The lines of the letters overlap, and uniting them exactly takes tens of
//! milliseconds. A text that is being placed asks only whether it meets
//! something, and that is the case if one of its lines does. So the lines
//! stay apart, boxes sort out the ones that cannot matter, and the first of
//! the others with an exact hit decides.

use clipper::PolyFillType::NonZero;

use super::data::DrcStrokeText;
use super::error::Result;
use super::geometry_generator::GeometryGenerator;
use crate::types::{Length, Point};
use crate::utils::clipper_helpers::ClipperPaths;
use crate::utils::rational_union::{self, IntBox, Region};

/// The lines of a text, each with the outline that the board checks use.
#[derive(Debug, Clone, Default)]
pub struct TextInk {
    lines: Vec<(ClipperPaths, IntBox)>,
    bounds: Option<IntBox>,
}

fn joined(a: IntBox, b: IntBox) -> IntBox {
    (
        (a.0.0.min(b.0.0), a.0.1.min(b.0.1)),
        (a.1.0.max(b.1.0), a.1.1.max(b.1.1)),
    )
}

fn meet(a: &IntBox, b: &IntBox) -> bool {
    a.0.0 < b.1.0 && b.0.0 < a.1.0 && a.0.1 < b.1.1 && b.0.1 < a.1.1
}

fn vertex((x, y): (i64, i64)) -> rational_union::Point {
    rational_union::Point::from_nm(x, y)
}

fn region(outline: &ClipperPaths) -> Result<Region> {
    Ok(Region::from_integer(outline, NonZero)?)
}

impl TextInk {
    /// The ink of `text`, expanded by `offset`.
    pub fn new(
        generator: &GeometryGenerator,
        text: &DrcStrokeText,
        offset: Length,
    ) -> Result<Self> {
        let mut lines = Vec::new();
        let mut keep = |outline: ClipperPaths| {
            let points = outline.iter().flatten();
            let bounds = points.map(|p| ((p.x, p.y), (p.x, p.y))).reduce(joined);
            lines.extend(bounds.map(|bounds| (outline, bounds)));
        };
        for outline in generator.stroke_text_outlines(text, offset)? {
            // The parts of a bent line cannot cancel each other if all turn
            // the same way, and then each stands for itself.
            let turns = |sign: f64| outline.iter().all(|part| clipper::area(part) * sign > 0.);
            if turns(1.) || turns(-1.) {
                outline.into_iter().for_each(|part| keep(vec![part]));
            } else {
                keep(outline);
            }
        }
        let bounds = lines.iter().map(|(_, bounds)| *bounds).reduce(joined);
        Ok(Self { lines, bounds })
    }

    /// The corners of the box around the ink, `None` without any.
    pub fn bounds(&self) -> Option<(Point, Point)> {
        self.bounds
            .map(|(min, max)| (Point::from_nm(min.0, min.1), Point::from_nm(max.0, max.1)))
    }

    /// Whether the ink and `area` have a common part, not only an edge.
    pub fn overlaps(&self, area: &Region) -> Result<bool> {
        let Some(all) = &self.bounds else {
            return Ok(false);
        };
        let near = area.boxes_near(all);
        for (outline, bounds) in &self.lines {
            if near.iter().any(|contour| meet(bounds, contour))
                && !region(outline)?.intersection(area)?.is_empty()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the ink of two texts has a common part.
    pub fn overlaps_ink(&self, other: &Self) -> Result<bool> {
        let (Some(a), Some(b)) = (&self.bounds, &other.bounds) else {
            return Ok(false);
        };
        if !meet(a, b) {
            return Ok(false);
        }
        for (outline, bounds) in &self.lines {
            let mut own = None;
            for (line, _) in other.lines.iter().filter(|(_, line)| meet(bounds, line)) {
                let own = match &own {
                    Some(own) => own,
                    None => own.insert(region(outline)?),
                };
                if !own.intersection(&region(line)?)?.is_empty() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether `area` covers all ink.
    pub fn is_within(&self, area: &Region) -> Result<bool> {
        let Some((min, max)) = self.bounds else {
            return Ok(true);
        };
        if area.surely_covers(&vertex(min), &vertex(max)) {
            return Ok(true);
        }
        for (outline, (min, max)) in &self.lines {
            if !area.surely_covers(&vertex(*min), &vertex(*max))
                && !region(outline)?.difference(area)?.is_empty()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

static_assertions::assert_impl_all!(TextInk: Send, Sync);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Path;
    use crate::project::board::BoardPhysicalGeometry;
    use crate::types::{Angle, Layer, PositiveLength, UnsignedLength, Uuid};

    fn text(x: i64, y: i64, rotation: Angle) -> DrcStrokeText {
        // An R: lines which meet, cross and end on each other.
        let p = |x: i64, y: i64| Point::from_nm(x * 100_000, y * 100_000);
        DrcStrokeText {
            uuid: Uuid::new_random(),
            position: Point::from_nm(x, y),
            rotation,
            mirror: false,
            layer: Layer::TOP_LEGEND,
            stroke_width: UnsignedLength::new(Length::new(150_000)).unwrap(),
            height: PositiveLength::new(Length::new(1_000_000)).unwrap(),
            paths: [
                [p(0, 0), p(0, 10)],
                [p(0, 10), p(6, 8)],
                [p(6, 8), p(0, 5)],
                [p(0, 5), p(6, 0)],
            ]
            .map(|[a, b]| Path::line(a, b, Angle::DEG0))
            .into(),
        }
    }

    /// Every answer equals the one of the united ink.
    #[test]
    fn boxes_never_change_the_answer() {
        let generator = || GeometryGenerator::new(BoardPhysicalGeometry::arc_tolerance());
        let area = |rects: &[(i64, i64, i64, i64)]| {
            let mut areas = generator();
            for &(x, y, w, h) in rects {
                let path = Path::rect(Point::from_nm(x, y), Point::from_nm(x + w, y + h));
                areas.add_device_outline(&path);
            }
            areas.take_region().unwrap()
        };
        let hole = area(&[(-300_000, -300_000, 900_000, 700_000)]);
        let areas = [
            area(&[]),
            area(&[(-4_000_000, -3_000_000, 8_000_000, 6_000_000)]),
            // Two parts with a gap in which the text can stand.
            area(&[
                (-4_000_000, -3_000_000, 3_300_000, 6_000_000),
                (800_000, -3_000_000, 3_000_000, 6_000_000),
            ]),
            area(&[(-4_000_000, -3_000_000, 8_000_000, 6_000_000)])
                .difference(&hole)
                .unwrap(),
        ];
        let other = text(250_000, 150_000, Angle::DEG90);
        let mut second = generator();
        second.add_stroke_text(&other, Length::ZERO).unwrap();
        let second = second.take_region().unwrap();
        let other = TextInk::new(&generator(), &other, Length::ZERO).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        // Around the origin, beside it, near the edges and far away.
        for (x, y) in [
            (0, 0),
            (0, 30),
            (50, 50),
            (-110, 70),
            (-300, -100),
            (395, 0),
            (600, 0),
        ] {
            for offset in [Length::ZERO, Length::new(100_000)] {
                let text = text(x * 10_000, y * 10_000, Angle::new(30_000_000));
                let ink = TextInk::new(&generator(), &text, offset).unwrap();
                let mut whole = generator();
                whole.add_stroke_text(&text, offset).unwrap();
                let whole = whole.take_region().unwrap();
                for (index, area) in areas.iter().enumerate() {
                    let meets = !whole.intersection(area).unwrap().is_empty();
                    let within = whole.difference(area).unwrap().is_empty();
                    assert_eq!(ink.overlaps(area).unwrap(), meets);
                    assert_eq!(ink.is_within(area).unwrap(), within);
                    seen.insert((index, meets, within));
                }
                let meets = !whole.intersection(&second).unwrap().is_empty();
                assert_eq!(ink.overlaps_ink(&other).unwrap(), meets);
                assert_eq!(other.overlaps_ink(&ink).unwrap(), meets);
                seen.insert((9, meets, false));
            }
        }
        // The empty area, then outside, across and inside for each other
        // one (never inside the gap), and both answers for two texts.
        assert!(seen.contains(&(0, false, false)));
        for index in 1..4 {
            for answer in [(false, false), (true, false), (true, true)] {
                assert!(
                    seen.contains(&(index, answer.0, answer.1)),
                    "{index} {answer:?}"
                );
            }
        }
        assert!(seen.contains(&(9, true, false)) && seen.contains(&(9, false, false)));
    }
}
