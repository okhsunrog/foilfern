//! Compare top-view land measurements independently of pad iteration order.
//! A split exposed pad still has one logical package pad and signal.
use super::{
    BTreeMap, BTreeSet, Deserialize, Footprint, JsonSchema, Reference, Serialize, Snapshot,
    ToolError, ToolResult, Uuid, Value, json,
};
use crate::{
    tools::docs::{Citation, catalog::Entry, original},
    units::{length, mm},
};
use foilfern_core::geometry::{ComponentSide, PadShape};
use foilfern_core::types::Point;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Pattern {
    /// Separate indexed package drawing. Specify both document and sha256,
    /// or omit both to use the pinout document.
    #[serde(skip_serializing_if = "Option::is_none")]
    document: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    page: u32,
    /// Counterclockwise rotation from native footprint axes to drawing axes about (0,0).
    /// Use a multiple of 90 degrees. Both views are from above with positive Y upwards.
    rotation_deg: i32,
    /// Explicit comparison tolerance per coordinate and size in millimeters.
    tolerance_mm: f64,
    /// Pad number to [center x, center y, copper width, copper height] in drawing axes, mm.
    /// For a split pad supply a list of rectangles, one per physical site.
    /// A single custom SMT pad is checked against their exact joined outline.
    pads: BTreeMap<String, Sites>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
enum Sites {
    Single([f64; 4]),
    Split(Vec<[f64; 4]>),
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CopperIssue {
    MissingPhysicalPad,
    MultiplePhysicalPads,
    UnsupportedGeometry,
}

pub(super) struct Geometry {
    rect: [f64; 4],
    turns: i32,
    /// Custom copper in native footprint axes, in nanometers.
    outline: Option<Vec<Point>>,
}

impl Geometry {
    fn in_drawing(&self, turns: i32) -> [f64; 4] {
        let [x, y, w, h] = self.rect;
        let (x, y) = rotate(x, y, turns);
        let (w, h) = dimensions(w, h, turns + self.turns);
        [x, y, w, h]
    }

    fn in_native(&self, expected: [f64; 4], turns: i32) -> Value {
        let [x, y, w, h] = expected;
        let (x, y) = rotate(x, y, -turns);
        let (width, height) = dimensions(w, h, turns + self.turns);
        json!({"position":{"x":x,"y":y},"width":width,"height":height})
    }
}
fn rotate(x: f64, y: f64, turns: i32) -> (f64, f64) {
    match turns.rem_euclid(4) {
        0 => (x, y),
        1 => (-y, x),
        2 => (-x, -y),
        _ => (y, -x),
    }
}
fn dimensions(w: f64, h: f64, turns: i32) -> (f64, f64) {
    if turns % 2 == 0 { (w, h) } else { (h, w) }
}

impl Geometry {
    pub(super) fn capture(fp: &Footprint, id: Uuid) -> Result<Vec<Self>, CopperIssue> {
        let mut sites = Vec::new();
        for item in fp
            .pads()
            .iter()
            .filter(|p| p.package_pad_uuid() == Some(id))
        {
            let p = item.pad();
            let angle = p.rotation().to_micro_deg();
            if p.is_tht() || p.component_side() != ComponentSide::Top || angle % 90_000_000 != 0 {
                return Err(CopperIssue::UnsupportedGeometry);
            }
            let outline = if p.shape() == PadShape::Custom {
                let mut vertices = p.custom_shape_outline().vertices();
                if vertices.len() > 8193
                    || vertices.len() < 3
                    || vertices
                        .iter()
                        .any(|v| v.angle.to_micro_deg() != 0 || !bounded(v.pos))
                    || !bounded(p.position())
                {
                    return Err(CopperIssue::UnsupportedGeometry);
                }
                if p.custom_shape_outline().is_closed() {
                    vertices = &vertices[..vertices.len() - 1];
                }
                Some(
                    vertices
                        .iter()
                        .map(|v| v.pos.rotated(p.rotation(), Point::ORIGIN) + p.position())
                        .collect(),
                )
            } else {
                None
            };
            sites.push(Self {
                outline,
                rect: [
                    mm(p.position().x),
                    mm(p.position().y),
                    mm(p.width()),
                    mm(p.height()),
                ],
                turns: angle / 90_000_000,
            });
        }
        if sites.is_empty() {
            Err(CopperIssue::MissingPhysicalPad)
        } else {
            Ok(sites)
        }
    }
}

fn bounded(p: Point) -> bool {
    [p.x, p.y]
        .iter()
        .all(|v| v.to_nm().unsigned_abs() <= 2_000_000_000)
}

/// Require the full boundary, up to starting vertex and winding direction.
/// A custom pad's stored width and height do not describe its copper.
fn outline_matches(points: &[Point], turns: i32, reference: &[[i64; 4]]) -> bool {
    let Ok(boundary) = crate::tools::joined_copper::outline(reference) else {
        return false;
    };
    if points.len() != boundary.len() || points.is_empty() {
        return false;
    }
    let actual: Vec<_> = points
        .iter()
        .map(|p| {
            let (x, y) = (p.x.to_nm(), p.y.to_nm());
            let (x, y) = match turns.rem_euclid(4) {
                0 => (x, y),
                1 => (-y, x),
                2 => (-x, -y),
                _ => (y, -x),
            };
            clipper::IntPoint::new(x, y)
        })
        .collect();
    let Some(offset) = boundary.iter().position(|v| *v == actual[0]) else {
        return false;
    };
    let n = boundary.len();
    actual
        .iter()
        .enumerate()
        .all(|(i, p)| *p == boundary[(offset + i) % n])
        || actual
            .iter()
            .enumerate()
            .all(|(i, p)| *p == boundary[(offset + n - i) % n])
}

impl Pattern {
    fn drawing<'a>(&self, citation: &'a Citation) -> ToolResult<&'a Entry> {
        let doc = match (&self.document, &self.sha256) {
            (None, None) => &citation.doc,
            (Some(id), Some(sha))
                if id == &citation.doc.source.id && sha == &citation.doc.sha256 =>
            {
                &citation.doc
            }
            (Some(id), Some(sha)) => original(&citation.root, &citation.index, id, sha)?,
            _ => {
                return Err(ToolError::invalid(
                    "A separate drawing requires both document and sha256.",
                ));
            }
        };
        if !(1..=doc.pages).contains(&self.page) {
            return Err(ToolError::invalid(
                "Cite an original land pattern page in range.",
            ));
        }
        Ok(doc)
    }
}

fn nanometers(rect: [f64; 4]) -> ToolResult<[i64; 4]> {
    let [x, y, w, h] = rect;
    Ok([
        length(x)?.to_nm(),
        length(y)?.to_nm(),
        length(w)?.to_nm(),
        length(h)?.to_nm(),
    ])
}

impl Sites {
    fn validate(&self) -> ToolResult<Vec<[i64; 4]>> {
        let sites = match self {
            Self::Single(rect) => std::slice::from_ref(rect),
            Self::Split(rects) if (2..=1024).contains(&rects.len()) => rects.as_slice(),
            Self::Split(_) => {
                return Err(ToolError::invalid(
                    "Use a single rectangle or a list of 2–1024 physical sites.",
                ));
            }
        };
        let mut centers = BTreeSet::new();
        sites
            .iter()
            .map(|rect| {
                let [x, y, w, h] = nanometers(*rect)?;
                if w <= 0 || h <= 0 || !centers.insert((x, y)) {
                    return Err(ToolError::invalid(
                        "Each copper site needs positive dimensions and a distinct center.",
                    ));
                }
                Ok([x, y, w, h])
            })
            .collect()
    }
}

/// A loose tolerance must not silently match the same island twice. Require
/// exactly one candidate for every site, and a one-to-one assignment.
fn split_matches(expected: &[[i64; 4]], actual: &[[f64; 4]], tolerance: u64) -> ToolResult<bool> {
    if actual.len() != expected.len() {
        return Ok(false);
    }
    let measured = actual
        .iter()
        .copied()
        .map(nanometers)
        .collect::<ToolResult<Vec<_>>>()?;
    let mut used = BTreeSet::new();
    for rect in expected {
        let mut candidates = measured.iter().enumerate().filter(|(_, other)| {
            rect.iter()
                .zip(other.iter())
                .all(|(v, w)| v.abs_diff(*w) <= tolerance)
        });
        let Some((index, _)) = candidates.next() else {
            return Ok(false);
        };
        if candidates.next().is_some() || !used.insert(index) {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Snapshot {
    pub(super) fn compare_copper(
        &self,
        r: &Reference,
        citation: &Citation,
        result: &mut Value,
        differences: &mut Vec<Value>,
        unchecked: &mut Vec<Value>,
    ) -> ToolResult<(usize, BTreeMap<String, Value>)> {
        let mut patch = BTreeMap::new();
        let mut checked_pads = 0;
        let mut checked_sites = 0;
        let mut joined = Vec::new();
        let Some(pattern) = &r.land_pattern else {
            unchecked.push(json!({"kind":"no_land_pattern"}));
            return Ok((0, patch));
        };
        let turns = pattern.rotation_deg / 90;
        let tolerance = length(pattern.tolerance_mm)?.to_nm();
        if pattern.rotation_deg % 90 != 0 || pattern.tolerance_mm < 0. || pattern.pads.is_empty() {
            return Err(ToolError::invalid(
                "Expected quarter turns, non-negative tolerance and a nonempty copper reference.",
            ));
        }
        let doc = pattern.drawing(citation)?;
        if doc.source.id != r.document
            && !doc.source.binds(&r.mpn)
            && !doc.source.id.eq_ignore_ascii_case(&r.mpn)
        {
            unchecked.push(json!({"kind":"no_exact_drawing_binding","document":doc.source.id,"parts":doc.source.parts}));
        }
        for (name, sites) in &pattern.pads {
            if !r.pins.contains_key(name) {
                return Err(ToolError::invalid("Dimensioned pads need a pin mapping."));
            }
            let reference = sites.validate()?;
            let Some(pin) = self.pins.get(name) else {
                continue;
            };
            let measured = match &pin.copper {
                Err(CopperIssue::MissingPhysicalPad) => continue,
                Err(kind) => {
                    unchecked.push(json!({"pad":name,"kind":kind}));
                    continue;
                }
                Ok(measured) => measured,
            };
            if measured.iter().any(|g| g.outline.is_some()) {
                if let (
                    [
                        Geometry {
                            outline: Some(vertices),
                            ..
                        },
                    ],
                    Sites::Split(expected),
                ) = (measured.as_slice(), sites)
                {
                    if !outline_matches(vertices, turns, &reference) {
                        let xy: Vec<_> = vertices
                            .iter()
                            .map(|p| rotate(mm(p.x), mm(p.y), turns))
                            .collect();
                        differences.push(json!({"pad":name,"kind":"joined_copper","actual_outline":xy,"expected":expected,"page":pattern.page}));
                    }
                    joined.push(name);
                    checked_pads += 1;
                    checked_sites += 1;
                } else {
                    unchecked.push(json!({"pad":name,"kind":CopperIssue::UnsupportedGeometry}));
                }
                continue;
            }
            match sites {
                Sites::Single(_) if measured.len() != 1 => {
                    unchecked.push(json!({"pad":name,"kind":CopperIssue::MultiplePhysicalPads,"sites":measured.len()}));
                    continue;
                }
                Sites::Single(expected) => {
                    let geometry = &measured[0];
                    let actual = geometry.in_drawing(turns);
                    let mut fields = Vec::new();
                    let mut proposed = actual;
                    let values = nanometers(actual)?;
                    for (i, key) in ["x", "y", "width", "height"].iter().enumerate() {
                        if values[i].abs_diff(reference[0][i]) > tolerance as u64 {
                            fields.push(key);
                            proposed[i] = expected[i];
                        }
                    }
                    if !fields.is_empty() {
                        differences.push(json!({"pad":name,"kind":"copper","fields":fields,"actual":actual,"expected":expected,"page":pattern.page}));
                        patch.insert(name.clone(), geometry.in_native(proposed, turns));
                    }
                }
                Sites::Split(expected) => {
                    let actual: Vec<_> =
                        measured.iter().map(|site| site.in_drawing(turns)).collect();
                    if !split_matches(&reference, &actual, tolerance as u64)? {
                        differences.push(json!({"pad":name,"kind":"split_copper","actual":actual,"expected":expected,"page":pattern.page}));
                    }
                }
            }
            checked_pads += 1;
            checked_sites += measured.len();
        }
        for number in r.pins.keys().filter(|n| !pattern.pads.contains_key(*n)) {
            unchecked.push(json!({"pad":number,"kind":"no_dimensions"}));
        }
        result["copper"] = json!({"checked":checked_pads,"sites":checked_sites,"rotation_deg":pattern.rotation_deg,
            "document":doc.source.id,"sha256":doc.sha256,"pdf":doc.source.pdf(),"revision":doc.source.revision,
            "page":pattern.page,"tolerance_mm":pattern.tolerance_mm});
        if !joined.is_empty() {
            result["copper"]["exact_joined_outlines"] = json!(joined);
        }
        Ok((checked_pads, patch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compare_split_lands_in_drawing_axes_requires_one_distinct_site_per_rectangle() {
        let a = Geometry {
            outline: None,
            rect: [1., 2., 0.4, 0.8],
            turns: 1,
        };
        let b = Geometry {
            outline: None,
            rect: [1., 3., 0.4, 0.8],
            turns: 0,
        };
        let measured = [a.in_drawing(-1), b.in_drawing(-1)];
        let reference = Sites::Split(vec![[3., -1., 0.8, 0.4], [2., -1., 0.4, 0.800001]])
            .validate()
            .unwrap();
        assert!(split_matches(&reference, &measured, 1).unwrap());
        assert!(!split_matches(&reference, &measured, 0).unwrap());
        assert!(!split_matches(&reference, &measured[..1], 1).unwrap());
        assert!(!split_matches(&reference, &measured, 1_000_000).unwrap());
        assert!(
            Sites::Split(vec![measured[0], measured[0]])
                .validate()
                .is_err()
        );
        assert!(Sites::Split(vec![]).validate().is_err());
        let ambiguous = Sites::Split(vec![[2., -1., 0.4, 0.8], [2.001, -1., 0.4, 0.8]])
            .validate()
            .unwrap();
        assert!(!split_matches(&ambiguous, &measured, 1_000).unwrap());
    }
}
