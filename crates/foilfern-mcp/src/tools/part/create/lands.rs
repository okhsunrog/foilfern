//! Expand compact, top-view rows of lands into native pad and stencil geometry.
//! Rows are explicit to avoid heuristics for package orientation and numbering.
use super::{BTreeMap, Deserialize, JsonSchema, Serialize, Spec, ToolError, ToolResult, grid};
use crate::units::length;
use foilfern_core::{
    geometry::{PadFunction, Path},
    library::pkg::AssemblyType,
    types::{
        CircuitIdentifier, Length, MaskConfig, Point, PositiveLength, Ratio, UnsignedLength,
        UnsignedLimitedRatio,
    },
};

const MAX_SITES: usize = 1024;
const MAX_APERTURES: usize = 4096;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Footprint {
    /// Nominal body width and height in mm. Top view, body centered at (0,0), Y up.
    body_mm: [f64; 2],
    /// Optional center of a 0.30 mm pin-one dot on the top legend.
    #[serde(skip_serializing_if = "Option::is_none")]
    marker_mm: Option<[f64; 2]>,
    /// Top lands. Repeat a number at different locations for a split package pad.
    lands: Vec<Row>,
    /// Names of continuous terminals made of edge-touching rectangles.
    /// Each becomes one custom SMT pad anchored at its first rectangle.
    /// Use a common mask margin and explicit paste settings for these rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    join: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Row {
    /// Pad identifiers or ascending numeric ranges in placement order, e.g. 1:6,EP.
    pads: String,
    /// Center of the first land.
    at_mm: [f64; 2],
    /// Center-to-center increment. Required for more than one land.
    #[serde(skip_serializing_if = "Option::is_none")]
    step_mm: Option<[f64; 2]>,
    /// Copper width and height.
    size_mm: [f64; 2],
    /// Corner radius of the copper, zero for square corners.
    #[serde(default)]
    radius_mm: f64,
    /// Positive values expand the solder mask opening on each side.
    #[serde(skip_serializing_if = "Option::is_none")]
    mask_margin_mm: Option<f64>,
    /// Alternative centered rectangular top mask opening, width and height.
    #[serde(skip_serializing_if = "Option::is_none")]
    mask_mm: Option<[f64; 2]>,
    /// "auto", "off", an inset on each side (0 for 1:1) or a centered stencil array.
    paste: Paste,
    /// Exposed thermal pad.
    #[serde(default)]
    thermal: bool,
    /// Centered plated drill for a through-hole lead. Requires paste "off".
    #[serde(skip_serializing_if = "Option::is_none")]
    hole_mm: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
enum Paste {
    Inset(f64),
    Mode(Mode),
    Windows(Windows),
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Auto,
    Off,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Windows {
    columns: u32,
    rows: u32,
    /// Center-to-center pitch in each axis, zero allowed for a single site.
    pitch_mm: [f64; 2],
    /// One aperture, width and height.
    size_mm: [f64; 2],
    #[serde(default)]
    radius_mm: f64,
}

pub(super) struct Layout {
    pub pads: BTreeMap<String, Vec<Site>>,
    pub body: [i64; 2],
    pub envelope: [i64; 2],
    pub marker: Option<Point>,
    pub assembly: AssemblyType,
}

pub(super) struct Site {
    pub position: Point,
    pub outline: Option<Path>,
    pub size: [PositiveLength; 2],
    pub radius: UnsignedLimitedRatio,
    pub mask: Length,
    pub mask_window: Option<[PositiveLength; 2]>,
    pub paste: MaskConfig,
    pub windows: Vec<Path>,
    pub function: PadFunction,
    pub drill: Option<PositiveLength>,
}

fn invalid(s: &str) -> ToolError {
    ToolError::invalid(s)
}

fn coordinate(mm: f64) -> ToolResult<Length> {
    if !(-500.0..=500.0).contains(&mm) {
        return Err(invalid("Expected a coordinate or offset within ±500 mm."));
    }
    length(mm)
}

fn pair([x, y]: [f64; 2]) -> ToolResult<Point> {
    Ok(Point::new(coordinate(x)?, coordinate(y)?))
}

fn size([x, y]: [f64; 2]) -> ToolResult<[PositiveLength; 2]> {
    let dim = |v| -> ToolResult<PositiveLength> {
        if !(0.001..=500.0).contains(&v) || length(v)?.to_nm() % 2 != 0 {
            return Err(invalid(
                "Use dimensions from 0.001 to 500 mm with half sizes in whole nanometers.",
            ));
        }
        Ok(PositiveLength::new(length(v)?)?)
    };
    Ok([dim(x)?, dim(y)?])
}

fn radius(r: f64, [w, h]: [PositiveLength; 2]) -> ToolResult<UnsignedLength> {
    let r = coordinate(r)?;
    if r.to_nm() < 0 || r.to_nm() * 2 > w.min(h).to_nm() {
        return Err(invalid("Corner radius must fit the rectangle."));
    }
    Ok(UnsignedLength::new(r)?)
}

fn ratio(radius: i64, minor: i64) -> ToolResult<UnsignedLimitedRatio> {
    let ppm = (2_000_000 * radius + minor / 2) / minor;
    Ok(UnsignedLimitedRatio::new(Ratio::new(ppm as i32))?)
}

fn offset(value: f64, minor: i64, paste: bool) -> ToolResult<Length> {
    let amount = coordinate(value)?;
    let delta = if paste { -2 } else { 2 } * amount.to_nm();
    if minor + delta <= 0 {
        return Err(invalid("Mask or paste offset closes the aperture."));
    }
    Ok(amount)
}

impl Windows {
    fn paths(
        &self,
        center: Point,
        pad: [PositiveLength; 2],
        remaining: &mut usize,
    ) -> ToolResult<Vec<Path>> {
        let count = u64::from(self.columns) * u64::from(self.rows);
        if count == 0 || count > *remaining as u64 {
            return Err(invalid(
                "Stencil arrays must be nonempty with at most 4096 total apertures.",
            ));
        }
        let dims = size(self.size_mm)?;
        let r = radius(self.radius_mm, dims)?;
        let axis = |n: u32, i: usize| -> ToolResult<(i64, i64)> {
            let pitch = coordinate(self.pitch_mm[i])?.to_nm();
            let span = i64::from(n - 1) * pitch;
            if pitch < 0
                || (n > 1 && pitch <= dims[i].to_nm())
                || span % 2 != 0
                || span + dims[i].to_nm() > pad[i].to_nm()
            {
                return Err(invalid(
                    "Use separate stencil windows centered in the land, with whole-nanometer offsets.",
                ));
            }
            Ok((pitch, span / 2))
        };
        let (dx, x) = axis(self.columns, 0)?;
        let (dy, y) = axis(self.rows, 1)?;
        let rect = Path::centered_rect(dims[0], dims[1], r);
        let mut paths = Vec::with_capacity(count as usize);
        for row in 0..self.rows {
            for col in 0..self.columns {
                let p = center + Point::from_nm(dx * i64::from(col) - x, y - dy * i64::from(row));
                paths.push(rect.translated(p));
            }
        }
        *remaining -= count as usize;
        Ok(paths)
    }
}

impl Row {
    fn site(&self, position: Point, remaining: &mut usize) -> ToolResult<Site> {
        let dims = size(self.size_mm)?;
        let minor = dims[0].min(dims[1]).to_nm();
        let corner = radius(self.radius_mm, dims)?.to_nm();
        let (mask, mask_window) = match (self.mask_margin_mm, self.mask_mm) {
            (Some(margin), None) => (offset(margin, minor, false)?, None),
            (None, Some(opening)) if self.hole_mm.is_none() => {
                let window = size(opening)?;
                (
                    crate::tools::library_edit::inscribed_mask_margin(dims, window)?,
                    Some(window),
                )
            }
            _ => {
                return Err(invalid(
                    "Use mask_margin_mm or, for SMT only, mask_mm. Supply exactly one.",
                ));
            }
        };
        let (paste, windows) = match &self.paste {
            Paste::Inset(d) => (MaskConfig::Manual(offset(*d, minor, true)?), Vec::new()),
            Paste::Mode(Mode::Off) => (MaskConfig::Off, Vec::new()),
            Paste::Mode(Mode::Auto) => (MaskConfig::Automatic, Vec::new()),
            Paste::Windows(w) => (MaskConfig::Off, w.paths(position, dims, remaining)?),
        };
        let drill = if let Some(hole) = self.hole_mm {
            let d = coordinate(hole)?;
            if self.thermal
                || !matches!(self.paste, Paste::Mode(Mode::Off))
                || d.to_nm() <= 0
                || d.to_nm() >= minor
            {
                return Err(invalid(
                    "Through-hole leads need paste off and a plated drill smaller than the copper.",
                ));
            }
            Some(PositiveLength::new(d)?)
        } else {
            None
        };
        Ok(Site {
            position,
            outline: None,
            size: dims,
            radius: ratio(corner, minor)?,
            mask,
            mask_window,
            paste,
            windows,
            function: if self.thermal {
                PadFunction::ThermalPad
            } else {
                PadFunction::StandardPad
            },
            drill,
        })
    }
}

/// Identifiers are intentionally ASCII so preview labels can be abbreviated.
fn expand(group: &str) -> ToolResult<Vec<String>> {
    let mut pads = Vec::new();
    for token in group.split(',').map(str::trim) {
        if let Some((a, b)) = token.split_once(':') {
            let index = |s: &str| {
                s.parse::<u32>()
                    .ok()
                    .filter(|v| v.to_string() == s)
                    .ok_or_else(|| {
                        invalid("Use numeric pad intervals without leading zeroes, e.g. 1:8.")
                    })
            };
            let (start, end) = (index(a)?, index(b)?);
            if start > end || (end - start) as usize >= MAX_SITES - pads.len() {
                return Err(invalid(
                    "Expected an ascending range of at most 1024 pad numbers.",
                ));
            }
            pads.extend((start..=end).map(|v| v.to_string()));
        } else {
            if pads.len() >= MAX_SITES || token.is_empty() || !token.is_ascii() {
                return Err(invalid("Use 1–1024 ASCII pad identifiers."));
            }
            CircuitIdentifier::new(token)?;
            pads.push(token.to_owned());
        }
    }
    Ok(pads)
}

fn join_lands(sites: &mut Vec<Site>, remaining: &mut usize) -> ToolResult<()> {
    let Some(first) = sites.first() else {
        return Err(invalid("Missing lands to join."));
    };
    let mut windows = Vec::new();
    let mut rects = Vec::new();
    for site in sites.iter() {
        if site.drill.is_some()
            || site.radius.to_normalized() != 0.
            || site.mask_window.is_some()
            || site.mask != first.mask
            || site.mask.to_nm() < 0
        {
            return Err(invalid(
                "Join only rectangular SMT lands with the same non-negative mask_margin_mm.",
            ));
        }
        let [w, h] = site.size.map(|d| d.to_nm());
        rects.push([site.position.x.to_nm(), site.position.y.to_nm(), w, h]);
        match site.paste {
            MaskConfig::Automatic => {
                return Err(invalid("Use explicit paste settings for each joined land."));
            }
            MaskConfig::Off => windows.extend_from_slice(&site.windows),
            MaskConfig::Manual(inset) => {
                if inset.to_nm() < 0 || *remaining == 0 {
                    return Err(invalid(
                        "Joined lands need non-negative paste insets, up to 4096 apertures per footprint.",
                    ));
                }
                *remaining -= 1;
                let [width, height] = site.size.map(|d| PositiveLength::new(*d - inset - inset));
                windows.push(
                    Path::centered_rect(width?, height?, UnsignedLength::ZERO)
                        .translated(site.position),
                );
            }
        }
    }
    let polygon = crate::tools::joined_copper::outline(&rects)?;
    let mut outline = foilfern_core::utils::clipper_helpers::path_from_clipper(&polygon);
    outline.open();
    let local = outline.translated(-first.position);
    sites.truncate(1);
    sites[0].outline = Some(local);
    sites[0].paste = MaskConfig::Off;
    sites[0].windows = windows;
    Ok(())
}

impl Footprint {
    fn layout(&self) -> ToolResult<Layout> {
        let mut pads: BTreeMap<String, Vec<Site>> = BTreeMap::new();
        let body = size(self.body_mm)?.map(|v| v.to_nm() / 2);
        let marker = self.marker_mm.map(pair).transpose()?;
        let mut envelope = body;
        let mut count = 0;
        let mut drills = 0;
        let mut remaining = MAX_APERTURES;
        if self.lands.is_empty() || self.lands.len() > MAX_SITES {
            return Err(invalid("Supply 1–1024 lands."));
        }
        for row in &self.lands {
            let names = expand(&row.pads)?;
            count += names.len();
            if count > MAX_SITES {
                return Err(invalid("At most 1024 physical sites per footprint."));
            }
            let step = pair(row.step_mm.unwrap_or_default())?;
            if names.len() > 1 && step == Point::ORIGIN {
                return Err(invalid("Specify a nonzero step_mm for a row of pads."));
            }
            let mut center = pair(row.at_mm)?;
            for name in names {
                if [center.x, center.y]
                    .iter()
                    .any(|d| d.to_nm().abs() > 500_000_000)
                {
                    return Err(invalid("Land center outside ±500 mm."));
                }
                let site = row.site(center, &mut remaining)?;
                let [w, h] = site.size.map(|v| v.to_nm() / 2);
                for (other, sites) in &pads {
                    for prev in sites {
                        let dx = (prev.position.x - center.x).to_nm().abs();
                        let dy = (prev.position.y - center.y).to_nm().abs();
                        let [a, b] = prev.size.map(|v| v.to_nm() / 2);
                        if (dx < w + a && dy < h + b)
                            || (other != &name && dx <= w + a && dy <= h + b)
                        {
                            return Err(ToolError::invalid(format!(
                                "Overlapping land bounds for {name} and {other}."
                            )));
                        }
                    }
                }
                if let Some(dot) = marker {
                    let [mx, my] = site
                        .mask_window
                        .map(|s| s.map(|d| d.to_nm() / 2))
                        .unwrap_or([w + site.mask.to_nm(), h + site.mask.to_nm()]);
                    let x = ((dot.x - center.x).to_nm().abs() - mx).max(0);
                    let y = ((dot.y - center.y).to_nm().abs() - my).max(0);
                    if x * x + y * y <= 150_000_i64.pow(2) {
                        return Err(ToolError::invalid(format!(
                            "Pin-one dot intersects mask opening {name}."
                        )));
                    }
                }
                envelope[0] = envelope[0].max(center.x.to_nm().abs() + w);
                envelope[1] = envelope[1].max(center.y.to_nm().abs() + h);
                drills += usize::from(site.drill.is_some());
                pads.entry(name).or_default().push(site);
                center += step;
            }
        }
        for name in self.join.iter().flatten() {
            let sites = pads
                .get_mut(name)
                .ok_or_else(|| ToolError::invalid(format!("Unknown joined pad {name}.")))?;
            join_lands(sites, &mut remaining)?;
        }
        let assembly = if drills == 0 {
            AssemblyType::Smt
        } else if drills == count {
            AssemblyType::Tht
        } else {
            AssemblyType::Mixed
        };
        Ok(Layout {
            pads,
            body,
            envelope,
            marker,
            assembly,
        })
    }
}

impl Spec {
    pub(super) fn expand(&self, group: &str) -> ToolResult<Vec<String>> {
        match &self.grid {
            Some(g) => g.expand(group),
            None => expand(group),
        }
    }

    pub(super) fn layout(&self) -> ToolResult<Layout> {
        match (&self.grid, &self.footprint) {
            (Some(g), None) => Layout::from_grid(g.layout()?),
            (None, Some(f)) => f.layout(),
            _ => Err(invalid("Supply exactly one of grid or footprint.")),
        }
    }
}

impl Layout {
    fn from_grid(g: grid::Layout) -> ToolResult<Self> {
        let body = [g.half_width.to_nm(), g.half_height.to_nm()];
        let marker = Some(Point::from_nm(-body[0] - 450_000, body[1]));
        let diameter = PositiveLength::new(g.copper)?;
        let radius = UnsignedLimitedRatio::new(Ratio::new(1_000_000))?;
        let pads = g
            .balls
            .into_iter()
            .map(|(name, position)| {
                (
                    name,
                    vec![Site {
                        position,
                        outline: None,
                        size: [diameter; 2],
                        radius,
                        mask: g.expansion,
                        mask_window: None,
                        paste: g
                            .paste_inset
                            .map_or(MaskConfig::Automatic, MaskConfig::Manual),
                        function: PadFunction::BgaPad,
                        windows: Vec::new(),
                        drill: None,
                    }],
                )
            })
            .collect();
        Ok(Self {
            pads,
            body,
            envelope: body,
            marker,
            assembly: AssemblyType::Smt,
        })
    }
}
