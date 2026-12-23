//! Strict EasyEDA primitives to the existing KiCad intermediate representation.

use foilfern_core::geometry::{PadGeometry, Path, Text, Vertex};
use foilfern_core::types::{
    Alignment, Angle, HAlign, Layer, Length, Point as NativePoint, PositiveLength, VAlign,
};
use kurbo::{BezPath, PathEl, Point};
use serde_json::Value;
use std::collections::BTreeSet;
use svgtypes::{SimplePathSegment, SimplifyingPathParser};

use super::{Error, quote, text};

const UNIT: f64 = 0.254; // EasyEDA's schematic/PCB unit is 10 mil.
const MAX_POINTS: usize = 100_000;
const TOLERANCE: f64 = 0.001; // Curved artwork is flattened to 1 µm in the intermediate.

pub(super) struct Output {
    pub symbol_text: String,
    pub copper_shapes: Vec<Option<Path>>,
    pub footprint_text: String,
    pub pin_numbers: BTreeSet<String>,
    pub pad_numbers: BTreeSet<String>,
    pub labels: Vec<Text>,
    pub hidden_names: BTreeSet<String>,
}

fn number(value: &str) -> Result<f64, Error> {
    let value: f64 = value
        .parse()
        .map_err(|_| Error::Source(format!("Invalid numeric coordinate {value:?}.")))?;
    if !value.is_finite() || value.abs() > 1e10 {
        return Err(Error::Source(
            "Non-finite or excessive source geometry.".into(),
        ));
    }
    Ok(value)
}

fn field<'a>(fields: &[&'a str], index: usize) -> Result<&'a str, Error> {
    fields
        .get(index)
        .copied()
        .ok_or_else(|| Error::Source(format!("Missing primitive field {index}.")))
}

fn n(fields: &[&str], index: usize) -> Result<f64, Error> {
    number(field(fields, index)?)
}
fn positive(value: f64) -> Result<f64, Error> {
    if value > 0.0 {
        Ok(value)
    } else {
        Err(Error::Source("Primitive size must be positive.".into()))
    }
}

fn origin(data: &Value) -> Result<Point, Error> {
    let coordinate = |key: &str| -> Result<f64, Error> {
        let value = &data["head"][key];
        if let Some(value) = value.as_str() {
            number(value)
        } else if let Some(value) = value.as_f64().filter(|n| n.is_finite()) {
            Ok(value)
        } else {
            Err(Error::Source(format!("Missing source origin {key}.")))
        }
    };
    Ok(Point::new(coordinate("x")?, coordinate("y")?))
}

fn point(x: f64, y: f64, origin: Point, flip: bool) -> Point {
    Point::new(
        (x - origin.x) * UNIT,
        (y - origin.y) * UNIT * if flip { -1.0 } else { 1.0 },
    )
}

/// Undoes the rounding of the source format. EasyEDA stores lands in 10 mil
/// units with three decimals (0.254 µm), so a 0.5 mm row arrives with steps
/// of 0.499872 and 0.500126 mm and 0.25 mm lands as 0.250012 mm. Between
/// such lands a trace which fits exactly by the rules misses a few
/// nanometers. Values this close to a whole micrometer are the micrometer.
fn nominal(value: f64) -> f64 {
    let micrometer = libm::round(value * 1000.0) / 1000.0;
    if (value - micrometer).abs() <= 0.000_2 {
        micrometer
    } else {
        value
    }
}

fn nominal_point(p: Point) -> Point {
    Point::new(nominal(p.x), nominal(p.y))
}

fn points(source: &str, origin: Point, flip: bool) -> Result<Vec<Point>, Error> {
    let values: Vec<_> = source
        .split_whitespace()
        .map(number)
        .collect::<Result<_, _>>()?;
    if values.len() < 4 || values.len() % 2 != 0 || values.len() / 2 > MAX_POINTS {
        return Err(Error::Source("Invalid polygon point sequence.".into()));
    }
    Ok(values
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| point(p[0], p[1], origin, flip))
        .collect())
}

fn svg(source: &str, origin: Point, flip: bool) -> Result<Vec<Vec<Point>>, Error> {
    if source.len() > 1024 * 1024 {
        return Err(Error::Source("Source SVG path is too large.".into()));
    }
    let mut path = BezPath::new();
    let mut count = 0;
    for segment in SimplifyingPathParser::from(source) {
        count += 1;
        if count > MAX_POINTS {
            return Err(Error::Source("Too many SVG segments.".into()));
        }
        let p = |x, y| point(x, y, origin, flip);
        match segment.map_err(|e| Error::Source(e.to_string()))? {
            SimplePathSegment::MoveTo { x, y } => path.move_to(p(x, y)),
            SimplePathSegment::LineTo { x, y } => path.line_to(p(x, y)),
            SimplePathSegment::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => path.curve_to(p(x1, y1), p(x2, y2), p(x, y)),
            SimplePathSegment::Quadratic { x1, y1, x, y } => path.quad_to(p(x1, y1), p(x, y)),
            SimplePathSegment::ClosePath => path.close_path(),
        }
    }
    let mut paths: Vec<Vec<Point>> = Vec::new();
    let mut too_many = false;
    let mut count = 0;
    kurbo::flatten(path, TOLERANCE, |segment| {
        count += 1;
        if count > MAX_POINTS {
            too_many = true;
            return;
        }
        match segment {
            PathEl::MoveTo(p) => paths.push(vec![p]),
            PathEl::LineTo(p) => {
                if let Some(path) = paths.last_mut() {
                    path.push(p);
                }
            }
            PathEl::ClosePath => {
                if let Some(path) = paths.last_mut()
                    && let Some(first) = path.first().copied()
                {
                    path.push(first);
                }
            }
            _ => {}
        }
    });
    if too_many || paths.is_empty() {
        return Err(Error::Source(
            "Empty or excessively complex SVG geometry.".into(),
        ));
    }
    Ok(paths)
}

fn pts(points: &[Point]) -> String {
    points
        .iter()
        .map(|p| format!("(xy {} {})", p.x, p.y))
        .collect::<Vec<_>>()
        .join(" ")
}

fn layer(value: &str) -> Result<Option<&'static str>, Error> {
    match value {
        "1" => Ok(Some("F.Cu")),
        "2" => Ok(Some("B.Cu")),
        "3" => Ok(Some("F.SilkS")),
        "4" => Ok(Some("B.SilkS")),
        "5" => Ok(Some("F.Paste")),
        "6" => Ok(Some("B.Paste")),
        "7" => Ok(Some("F.Mask")),
        "8" => Ok(Some("B.Mask")),
        "12" | "13" => Ok(Some("Dwgs.User")),
        "15" => Ok(Some("F.Fab")),
        // EasyEDA's body/lead projection artwork is not fabricated copper.
        "99" | "100" | "101" => Ok(None),
        other => Err(Error::Source(format!("Unsupported source layer {other}."))),
    }
}

fn shapes(data: &Value) -> Result<Vec<&str>, Error> {
    let shapes = data["shape"]
        .as_array()
        .ok_or_else(|| Error::Source("Missing source shapes.".into()))?;
    if shapes.len() > MAX_POINTS {
        return Err(Error::Source("Too many source primitives.".into()));
    }
    shapes
        .iter()
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| Error::Source("A primitive is not a string.".into()))
        })
        .collect()
}

// EasyEDA Standard uses SVG units for comment text. Keep it as literal artwork,
// independent of pins and KiCad text sizing. See the Text and Pin sections of
// https://docs.easyeda.com/en/DocumentFormat/2-EasyEDA-Schematic-File-Format/.
fn comment_label(
    fields: &[&str],
    origin: Point,
    ids: &crate::UuidGenerator,
) -> Result<Option<Text>, Error> {
    if field(fields, 11)? != "comment" {
        return Err(Error::Source(
            "Only literal schematic comments are supported.".into(),
        ));
    }
    match field(fields, 13)? {
        "0" => return Ok(None),
        "1" => {}
        _ => return Err(Error::Source("Invalid comment visibility.".into())),
    }
    let body = field(fields, 12)?;
    if body.trim().is_empty() || body.contains("{{") || body.chars().any(char::is_control) {
        return Err(Error::Source(
            "Expected a single literal comment without native placeholders.".into(),
        ));
    }
    let horizontal = match field(fields, 14)? {
        "start" => HAlign::Left,
        "middle" => HAlign::Center,
        "end" => HAlign::Right,
        _ => return Err(Error::Source("Invalid comment anchor.".into())),
    };
    let vertical = match field(fields, 10)?.trim() {
        "" | "auto" | "alphabetic" | "text-after-edge" => VAlign::Bottom,
        "middle" | "central" => VAlign::Center,
        "hanging" | "text-before-edge" => VAlign::Top,
        _ => return Err(Error::Source("Unsupported comment baseline.".into())),
    };
    let size = field(fields, 7)?.trim();
    let pixels = if let Some(pt) = size.strip_suffix("pt") {
        number(pt)? * 96.0 / 72.0
    } else {
        number(size.strip_suffix("px").unwrap_or(size))?
    };
    let at = point(n(fields, 2)?, n(fields, 3)?, origin, true);
    let angle = field(fields, 4)?.trim();
    Ok(Some(Text::new(
        ids.generate(),
        Layer::SYMBOL_OUTLINES,
        body,
        NativePoint::from_mm(at.x, at.y)?,
        if angle.is_empty() {
            Angle::DEG0
        } else {
            Angle::from_deg(-number(angle)?)?
        },
        PositiveLength::new(Length::from_mm(positive(pixels)? * UNIT)?)?,
        Alignment::new(horizontal, vertical),
        true,
    )))
}

/// Source units per 2.54 mm schematic grid step.
const GRID_UNITS: f64 = 10.0;

// The source origin is often the center of the body, so every pin of a
// connector or IC can sit half a grid step off. Move the origin to the
// pin position offset shared by most pins on each axis (no move on a
// tie with the source), so placing the symbol on the page grid puts those
// pins on it. Only the origin moves; the drawing keeps its geometry.
fn grid_origin(primitives: &[&str], center: Point, off_grid: &mut usize) -> Result<Point, Error> {
    let mut pins = Vec::new();
    for shape in primitives.iter().filter(|shape| shape.starts_with("P~")) {
        let settings: Vec<_> = shape
            .split("^^")
            .next()
            .unwrap_or_default()
            .split('~')
            .collect();
        pins.push((n(&settings, 4)? - center.x, n(&settings, 5)? - center.y));
    }
    // Residues in micro-units, so float noise does not split a group.
    let residue = |value: f64| libm::round(value.rem_euclid(GRID_UNITS) * 1e6) as i64 % 10_000_000;
    let shift = |axis: &dyn Fn(&(f64, f64)) -> f64| {
        let mut counts = std::collections::BTreeMap::<i64, usize>::new();
        for pin in &pins {
            *counts.entry(residue(axis(pin))).or_default() += 1;
        }
        let best = counts.values().copied().max().unwrap_or(0);
        if counts.get(&0) == Some(&best) {
            return 0;
        }
        counts
            .into_iter()
            .find(|&(_, count)| count == best)
            .map_or(0, |(r, _)| r)
    };
    let (rx, ry) = (shift(&|pin| pin.0), shift(&|pin| pin.1));
    *off_grid += pins
        .iter()
        .filter(|pin| residue(pin.0) != rx || residue(pin.1) != ry)
        .count();
    // The smaller of the two moves that align the pins.
    let offset = |r: i64| {
        let r = r as f64 / 1e6;
        if r > GRID_UNITS / 2.0 {
            r - GRID_UNITS
        } else {
            r
        }
    };
    Ok(Point::new(center.x + offset(rx), center.y + offset(ry)))
}

// The root often repeats the first unit verbatim. Keep it once and
// place each distinct drawing on the same origin grid, one below the
// previous body. Pin numbers remain global across the entire package.
fn symbol_shapes<'a>(
    raw: &'a Value,
    warnings: &mut Vec<String>,
) -> Result<Vec<(&'a str, Point)>, Error> {
    let mut off_grid = 0;
    let arranged = arrange_units(raw, warnings, &mut off_grid)?;
    if off_grid > 0 {
        warnings.push(format!(
            "{off_grid} source pin(s) stay off the 2.54 mm grid of the other pins; wires to them cannot stay on the schematic grid."
        ));
    }
    Ok(arranged)
}

fn arrange_units<'a>(
    raw: &'a Value,
    warnings: &mut Vec<String>,
    off_grid: &mut usize,
) -> Result<Vec<(&'a str, Point)>, Error> {
    let main = &raw["dataStr"];
    let parts = match &raw["subparts"] {
        Value::Null => &[][..],
        Value::Array(values) if values.len() <= 128 => values.as_slice(),
        _ => return Err(Error::Source("Invalid source symbol units.".into())),
    };
    if parts.is_empty() {
        let primitives = shapes(main)?;
        let center = grid_origin(&primitives, origin(main)?, off_grid)?;
        return Ok(primitives
            .into_iter()
            .map(|shape| (shape, center))
            .collect());
    }
    let mut drawings: Vec<_> = parts.iter().map(|p| &p["dataStr"]).collect();
    if main["shape"].as_array().is_some_and(|s| !s.is_empty())
        && !drawings.iter().any(|d| d["shape"] == main["shape"])
    {
        drawings.insert(0, main);
    }
    let mut arranged = Vec::new();
    let mut bottom = None;
    if drawings.len() > 1 {
        warnings.push(format!(
            "Merged {} source units into one native symbol, with individual pin numbers preserved.",
            drawings.len()
        ));
    }
    for drawing in drawings {
        let primitives = shapes(drawing)?;
        if arranged.len() + primitives.len() > MAX_POINTS
            || !primitives.iter().any(|p| p.starts_with("P~"))
        {
            return Err(Error::Source(
                "Incomplete or excessive multi-unit symbol.".into(),
            ));
        }
        // Units move by whole grid steps below, so their pins stay aligned.
        let mut center = grid_origin(&primitives, origin(drawing)?, off_grid)?;
        let bounds = |key: &str| {
            let field = &drawing["BBox"][key];
            if let Some(value) = field.as_str() {
                number(value)
            } else {
                field
                    .as_f64()
                    .filter(|n| n.is_finite() && n.abs() < 1e10)
                    .ok_or_else(|| Error::Source(format!("Missing unit bounds {key}.")))
            }
        };
        let y = bounds("y")?;
        let height = positive(bounds("height")?)?;
        if let Some(previous) = bottom {
            // 20 EasyEDA units of space, snapped up to a 10-unit step.
            let shift: f64 = center.y - y - previous + 20.;
            center.y -= libm::ceil(shift / 10.) * 10.;
        }
        bottom = Some(center.y - y - height);
        arranged.extend(primitives.into_iter().map(|shape| (shape, center)));
    }
    Ok(arranged)
}

/// The supplier's datasheet link, kept only when it is a PDF whose file
/// name carries this part's LCSC number. The source links are often a
/// product page or the PDF of another part that shares the footprint
/// (C216647 for the AP2112K-3.3 C51118), which must not be used as this
/// part's datasheet.
fn datasheet_link(raw: &Value, lcsc: &str) -> Option<String> {
    if lcsc.len() < 2 {
        return None;
    }
    [
        &raw["dataStr"]["head"]["c_para"]["link"],
        &raw["packageDetail"]["dataStr"]["head"]["c_para"]["link"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|link| {
        let lower = link.to_ascii_lowercase();
        let file = lower
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let id = lcsc.to_ascii_lowercase();
        lower.starts_with("https://")
            && file.ends_with(".pdf")
            && file
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == id)
            && !link.chars().any(|c| c.is_whitespace() || c == '"')
    })
    .map(str::to_owned)
}

// The Standard format records absolute contour vertices, including
// rotation. Native custom pads store them relative to their anchor and
// rotate the complete pad at placement. Rectangular KiCad anchors must
// never add copper to a concave supplier outline.
fn pad_outline(fields: &[&str], rotation: f64) -> Result<Path, Error> {
    use foilfern_core::utils::clipper_helpers::point_to_clipper;
    let center = Point::new(n(fields, 2)?, n(fields, 3)?);
    let angle = Angle::from_deg(-rotation)?;
    let vertices = points(field(fields, 10)?, center, true)?
        .into_iter()
        .map(|p| {
            Ok(Vertex::at(
                NativePoint::from_mm(p.x, p.y)?.rotated(angle, NativePoint::ORIGIN),
            ))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut path = Path::new(vertices);
    path.clean();
    path.open();
    let contour = path
        .vertices()
        .iter()
        .map(|v| point_to_clipper(v.pos))
        .collect::<Vec<_>>();
    let simple = clipper::simplify_polygon(&contour, clipper::PolyFillType::EvenOdd)
        .map_err(|e| Error::Source(format!("Invalid polygon pad: {e}")))?;
    if !PadGeometry::is_valid_custom_outline(&path)
        || clipper::point_in_polygon(point_to_clipper(NativePoint::ORIGIN), &contour) != 1
        || simple.len() != 1
        || (clipper::area(&simple[0]).abs() - clipper::area(&contour).abs()).abs() > 1.
    {
        return Err(Error::Source(
            "Polygon pad requires one valid contour containing the anchor.".into(),
        ));
    }
    Ok(path)
}

pub(super) fn convert(
    raw: &Value,
    name: &str,
    lcsc: &str,
    warnings: &mut Vec<String>,
) -> Result<Output, Error> {
    let symbol_data = &raw["dataStr"];
    let footprint_data = &raw["packageDetail"]["dataStr"];
    let footprint_origin = origin(footprint_data)?;
    let parameters = &symbol_data["head"]["c_para"];
    let prefix = text(parameters, "pre")?.trim_end_matches('?');
    let mut symbol = format!("(symbol {} (in_bom yes) (on_board yes)", quote(name)?);
    let description = format!(
        "Imported from JLCEDA/EasyEDA Official Library. https://lceda.cn/ https://easyeda.com/\n{}",
        footprint_data["head"]["license"]
            .as_str()
            .unwrap_or_default()
    );
    let datasheet = datasheet_link(raw, lcsc);
    for (key, value) in [
        ("Reference", prefix),
        ("Value", name),
        ("Description", description.as_str()),
    ]
    .into_iter()
    .chain(datasheet.as_deref().map(|url| ("Datasheet", url)))
    {
        symbol.push_str(&format!(
            "(property {} {} (at 0 0 0)(effects(font(size 1.27 1.27))))",
            quote(key)?,
            quote(value)?
        ));
    }
    symbol.push_str(&format!("(symbol {}", quote(&format!("{name}_1_1"))?));
    let mut pin_numbers = BTreeSet::new();
    let mut hidden_names = BTreeSet::new();
    let mut labels = Vec::new();
    let label_ids = super::stable_uuids(&format!("{lcsc}/symbol-text"));
    for (shape, symbol_origin) in symbol_shapes(raw, warnings)? {
        let fields: Vec<_> = shape.split('~').collect();
        match field(&fields, 0)? {
            "P" => {
                let segments: Vec<_> = shape.split("^^").collect();
                if segments.len() < 4 {
                    return Err(Error::Source("Incomplete source pin.".into()));
                }
                let settings: Vec<_> = segments[0].split('~').collect();
                let name_fields: Vec<_> = segments[3].split('~').collect();
                let path_fields: Vec<_> = segments[2].split('~').collect();
                let number = field(&settings, 3)?;
                if number.is_empty() || !pin_numbers.insert(number.to_owned()) {
                    return Err(Error::Source(format!(
                        "Empty or duplicate source pin number {number:?}."
                    )));
                }
                match field(&name_fields, 0)? {
                    "0" => {
                        hidden_names.insert(number.to_owned());
                    }
                    "1" => {}
                    _ => {
                        return Err(Error::Source(format!(
                            "Invalid name visibility on pin {number}."
                        )));
                    }
                }
                let anchor = point(n(&settings, 4)?, n(&settings, 5)?, symbol_origin, true);
                let paths = svg(field(&path_fields, 0)?, symbol_origin, true)?;
                let [path] = paths.as_slice() else {
                    return Err(Error::Source("Pin path must be continuous.".into()));
                };
                let [start, end] = path.as_slice() else {
                    return Err(Error::Source(
                        "Pin path must be one straight segment.".into(),
                    ));
                };
                let at_anchor = |p: &Point| libm::hypot(p.x - anchor.x, p.y - anchor.y) <= 0.001;
                let inner = if at_anchor(start) {
                    end
                } else if at_anchor(end) {
                    start
                } else {
                    return Err(Error::Source(
                        "Neither pin path endpoint matches its declared connection point.".into(),
                    ));
                };
                let delta = *inner - anchor;
                let length = positive(libm::hypot(delta.x, delta.y))?;
                let rotation = libm::atan2(delta.y, delta.x).to_degrees().rem_euclid(360.0);
                let pin_type = match field(&settings, 2)? {
                    "0" => "unspecified",
                    "1" => "input",
                    "2" => "output",
                    "3" => "bidirectional",
                    "4" => "power_in",
                    other => {
                        return Err(Error::Source(format!(
                            "Unknown electrical pin type {other}."
                        )));
                    }
                };
                symbol.push_str(&format!("(pin {pin_type} line (at {} {} {rotation})(length {length})(name {} (effects(font(size 1.0 1.0))))(number {} (effects(font(size 1.0 1.0)))))",anchor.x,anchor.y,quote(field(&name_fields,4)?)?,quote(number)?));
            }
            "R" => {
                let p = point(n(&fields, 1)?, n(&fields, 2)?, symbol_origin, true);
                let width = positive(n(&fields, 5)?)? * UNIT;
                let height = positive(n(&fields, 6)?)? * UNIT;
                symbol.push_str(&format!("(rectangle(start {} {})(end {} {})(stroke(width {})(type default))(fill(type none)))",p.x,p.y,p.x+width,p.y-height,n(&fields,8)?*UNIT));
            }
            "E" => {
                let p = point(n(&fields, 1)?, n(&fields, 2)?, symbol_origin, true);
                let rx = positive(n(&fields, 3)?)? * UNIT;
                let ry = positive(n(&fields, 4)?)? * UNIT;
                let stroke = n(&fields, 6)? * UNIT;
                if (rx - ry).abs() < 0.000001 {
                    symbol.push_str(&format!("(circle(center {} {})(radius {rx})(stroke(width {stroke})(type default))(fill(type none)))",p.x,p.y));
                } else {
                    let points: Vec<_> = (0..=128)
                        .map(|i| {
                            let a = f64::from(i) * std::f64::consts::TAU / 128.0;
                            Point::new(p.x + rx * libm::cos(a), p.y + ry * libm::sin(a))
                        })
                        .collect();
                    symbol.push_str(&format!(
                        "(polyline(pts {})(stroke(width {stroke})(type default))(fill(type none)))",
                        pts(&points)
                    ));
                }
            }
            "PL" | "PG" => {
                let mut points = points(field(&fields, 1)?, symbol_origin, true)?;
                if fields[0] == "PG" {
                    points.push(points[0]);
                }
                symbol.push_str(&format!(
                    "(polyline(pts {})(stroke(width {})(type default))(fill(type none)))",
                    pts(&points),
                    n(&fields, 3)? * UNIT
                ));
            }
            "A" | "PT" => {
                let paths = svg(field(&fields, 1)?, symbol_origin, true)?;
                // An arc has the helper points of its editor before the style.
                let style = if fields[0] == "A" { 3 } else { 2 };
                let filled = !matches!(field(&fields, style + 3)?, "" | "none");
                if filled && paths.len() != 1 {
                    return Err(Error::Source(
                        "Filled compound SVG paths require hole-aware symbol conversion.".into(),
                    ));
                }
                for mut path in paths {
                    if filled && path.first() != path.last() {
                        let first = path
                            .first()
                            .copied()
                            .ok_or_else(|| Error::Source("Empty filled path.".into()))?;
                        path.push(first);
                    }
                    symbol.push_str(&format!(
                        "(polyline(pts {})(stroke(width {})(type default))(fill(type {})))",
                        pts(&path),
                        n(&fields, style + 1)? * UNIT,
                        if filled { "outline" } else { "none" }
                    ));
                }
            }
            "T" if field(&fields, 1)? == "L" => {
                if let Some(label) = comment_label(&fields, symbol_origin, &label_ids)? {
                    labels.push(label);
                }
            }
            "T" if matches!(field(&fields, 1)?, "N" | "P") => {} // Native reference/value fields above.
            other => {
                return Err(Error::Source(format!(
                    "Unsupported schematic primitive {other}."
                )));
            }
        }
    }
    symbol.push_str("))");
    let mut footprint = format!(
        "(footprint {} (layer F.Cu)(descr {})",
        quote(name)?,
        quote(&description)?
    );
    footprint.push_str("(property \"Reference\" \"REF**\" (at 0 0 0)(layer F.SilkS)(effects(font(size 1 1)(thickness 0.15))))");
    let mut pad_numbers = BTreeSet::new();
    let mut copper_shapes = Vec::new();
    let mut omitted_projection = 0;
    let mut has_through_hole = false;
    let mut model_references = 0;
    for shape in shapes(footprint_data)? {
        let fields: Vec<_> = shape.split('~').collect();
        match field(&fields, 0)? {
            "PAD" => {
                let shape = field(&fields, 1)?;
                let p = nominal_point(point(
                    n(&fields, 2)?,
                    n(&fields, 3)?,
                    footprint_origin,
                    false,
                ));
                let width = nominal(positive(n(&fields, 4)?)? * UNIT);
                let height = nominal(positive(n(&fields, 5)?)? * UNIT);
                let radius = n(&fields, 9)?;
                let plated = match fields.get(15).copied().unwrap_or("Y") {
                    "Y" | "" => true,
                    "N" => false,
                    other => return Err(Error::Source(format!("Invalid plating flag {other}."))),
                };
                let pad_number = if radius > 0.0 && !plated {
                    ""
                } else {
                    field(&fields, 8)?
                };
                if !pad_number.is_empty() {
                    pad_numbers.insert(pad_number.to_owned());
                }
                has_through_hole |= radius > 0.0 && !pad_number.is_empty();
                if radius < 0.0 {
                    return Err(Error::Source("Negative drill radius.".into()));
                }
                let rotation = -n(&fields, 11)?;
                if rotation.rem_euclid(90.0).abs() > 0.000001 {
                    return Err(Error::Source(
                        "Non-cardinal pad rotation requires source contour mapping.".into(),
                    ));
                }
                let hole_length = nominal(
                    fields
                        .get(13)
                        .filter(|s| !s.is_empty())
                        .map(|s| number(s))
                        .transpose()?
                        .unwrap_or(0.0)
                        * UNIT,
                );
                let (kind, mut layers) = if radius > 0.0 {
                    (
                        if pad_number.is_empty() {
                            "np_thru_hole"
                        } else {
                            "thru_hole"
                        },
                        "\"*.Cu\" \"*.Mask\"",
                    )
                } else {
                    match field(&fields, 6)? {
                        "1" => ("smd", "F.Cu F.Paste F.Mask"),
                        "2" => ("smd", "B.Cu B.Paste B.Mask"),
                        other => {
                            return Err(Error::Source(format!(
                                "Unsupported SMD pad layer {other}."
                            )));
                        }
                    }
                };
                let drill = if radius > 0.0 {
                    let diameter = nominal(2.0 * radius * UNIT);
                    if hole_length > diameter {
                        format!("(drill oval {diameter} {hole_length})")
                    } else {
                        format!("(drill {diameter})")
                    }
                } else {
                    String::new()
                };
                let mut contour = None;
                let shape = match shape {
                    "POLYGON" if kind != "np_thru_hole" => {
                        contour = Some(pad_outline(&fields, rotation)?);
                        // Let the common pad converter map the drill, side
                        // and aperture settings. Replace the nominal body
                        // with the exact native contour before publication.
                        "rect"
                    }
                    "RECT" => "rect",
                    "ELLIPSE" if (width - height).abs() < 0.000001 => "circle",
                    "OVAL" => "oval",
                    other => return Err(Error::Source(format!("Unsupported pad shape {other}."))),
                };
                if kind != "np_thru_hole" {
                    copper_shapes.push(contour);
                }
                let mut expansion = String::new();
                for (index, name) in [(17, "solder_paste_margin"), (18, "solder_mask_margin")] {
                    if let Some(value) = fields.get(index).filter(|value| !value.is_empty()) {
                        let amount = number(value)? * UNIT;
                        if index == 17 && kind == "smd" && width.min(height) + 2. * amount <= 0. {
                            // A fully contracted aperture contributes no
                            // paste. Independent SOLIDREGION openings are
                            // retained on their original paste layer.
                            layers = if layers.starts_with("F.") {
                                "F.Cu F.Mask"
                            } else {
                                "B.Cu B.Mask"
                            };
                        } else {
                            expansion.push_str(&format!("({name} {amount})"));
                        }
                    }
                }
                footprint.push_str(&format!("(pad {} {kind} {shape}(at {} {} {rotation})(size {width} {height})(layers {layers}){drill}{expansion})",quote(pad_number)?,p.x,p.y));
            }
            "HOLE" => {
                let p = nominal_point(point(
                    n(&fields, 1)?,
                    n(&fields, 2)?,
                    footprint_origin,
                    false,
                ));
                let diameter = nominal(positive(n(&fields, 3)?)? * 2.0 * UNIT);
                footprint.push_str(&format!("(pad \"\" np_thru_hole circle(at {} {})(size {diameter} {diameter})(drill {diameter})(layers \"*.Cu\" \"*.Mask\"))",p.x,p.y));
            }
            "TRACK" => {
                if let Some(layer) = layer(field(&fields, 2)?)? {
                    let points = points(field(&fields, 4)?, footprint_origin, false)?;
                    for pair in points.windows(2) {
                        line(
                            &mut footprint,
                            pair[0],
                            pair[1],
                            positive(n(&fields, 1)?)? * UNIT,
                            layer,
                        );
                    }
                } else {
                    omitted_projection += 1;
                }
            }
            "CIRCLE" => {
                if let Some(layer) = layer(field(&fields, 5)?)? {
                    let p = point(n(&fields, 1)?, n(&fields, 2)?, footprint_origin, false);
                    let radius = positive(n(&fields, 3)?)? * UNIT;
                    footprint.push_str(&format!("(fp_circle(center {} {})(end {} {})(stroke(width {})(type default))(fill none)(layer {layer}))",p.x,p.y,p.x+radius,p.y,positive(n(&fields,4)?)?*UNIT));
                } else {
                    omitted_projection += 1;
                }
            }
            "ARC" => {
                if let Some(layer) = layer(field(&fields, 2)?)? {
                    for path in svg(field(&fields, 4)?, footprint_origin, false)? {
                        for pair in path.windows(2) {
                            line(
                                &mut footprint,
                                pair[0],
                                pair[1],
                                positive(n(&fields, 1)?)? * UNIT,
                                layer,
                            );
                        }
                    }
                } else {
                    omitted_projection += 1;
                }
            }
            "SOLIDREGION" => {
                if let Some(layer) = layer(field(&fields, 1)?)? {
                    if matches!(field(&fields, 4)?, "cutout" | "npth") {
                        return Err(Error::Source(
                            "Non-lead solid-region cutout requires a native mechanical mapping."
                                .into(),
                        ));
                    }
                    for path in svg(field(&fields, 3)?, footprint_origin, false)? {
                        footprint.push_str(&format!("(fp_poly(pts {})(stroke(width 0)(type default))(fill solid)(layer {layer}))",pts(&path)));
                    }
                } else {
                    omitted_projection += 1;
                }
            }
            "SVGNODE" => {
                model_references += 1;
            } // STEP placement handled separately.
            other => {
                return Err(Error::Source(format!(
                    "Unsupported footprint primitive {other}."
                )));
            }
        }
    }
    footprint.push_str(if has_through_hole {
        "(attr through_hole))"
    } else {
        "(attr smd))"
    });
    if model_references > 0 {
        warnings.push(format!("Retained {model_references} source 3D references; no STEP asset has been attached by this conversion stage."));
    }
    if omitted_projection > 0 {
        warnings.push(format!("Retained {omitted_projection} source body/lead projection primitives in provenance; they are not fabricated 2D geometry."));
    }
    if !labels.is_empty() {
        warnings.push("Schematic comments use native fonts, colors and approximate baselines. Drawing labels do not define electrical pin names. Verify the pin table against the datasheet.".into());
    }
    Ok(Output {
        symbol_text: symbol,
        copper_shapes,
        footprint_text: footprint,
        pin_numbers,
        pad_numbers,
        labels,
        hidden_names,
    })
}

fn line(output: &mut String, a: Point, b: Point, width: f64, layer: &str) {
    output.push_str(&format!(
        "(fp_line(start {} {})(end {} {})(stroke(width {width})(type default))(layer {layer}))",
        a.x, a.y, b.x, b.y
    ));
}
