//! Rectangular arrays with optional omissions. Row order is explicit so packages
//! which omit letters (such as I or O) cannot silently shift a ball.
use super::{BTreeMap, Deserialize, JsonSchema, Serialize, ToolError, ToolResult};
use crate::units::length;
use foilfern_core::types::{Length, Point};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Grid {
    /// Distinct uppercase letters from top to bottom, e.g. ABCDEFG.
    rows: String,
    /// Numbered from 1 at the left. Maximum 1024 balls total.
    columns: u32,
    /// Uniform horizontal and vertical pitch, millimeters.
    pitch_mm: f64,
    /// Circular copper land diameter, not the bump diameter.
    copper_mm: f64,
    /// Circular NSMD solder mask opening diameter.
    mask_mm: f64,
    /// Circular stencil aperture diameter. Omit for the board's automatic
    /// paste reduction. This is a diameter, not an inset per side.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) paste_mm: Option<f64>,
    /// Nominal width and height in top view.
    body_mm: [f64; 2],
    /// Absent positions, e.g. "B2:C3,D4". No pad is created at these sites.
    /// The remaining array keeps the original center and numbering.
    #[serde(skip_serializing_if = "Option::is_none")]
    omitted: Option<String>,
}

pub(super) struct Layout {
    pub balls: BTreeMap<String, Point>,
    pub copper: Length,
    pub expansion: Length,
    pub paste_inset: Option<Length>,
    pub half_width: Length,
    pub half_height: Length,
}

impl Grid {
    pub(super) fn layout(&self) -> ToolResult<Layout> {
        if self.rows.is_empty()
            || self.rows.len() > 26
            || !self.rows.bytes().all(|c| c.is_ascii_uppercase())
            || self
                .rows
                .chars()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != self.rows.len()
            || !(1..=99).contains(&self.columns)
            || self.rows.len() * self.columns as usize > 1024
        {
            return Err(ToolError::invalid(
                "Use distinct uppercase row letters and 1–99 columns, up to 1024 balls.",
            ));
        }
        let dim = |v: f64| -> ToolResult<Length> {
            if !(0.01..=100.0).contains(&v) {
                return Err(ToolError::invalid(
                    "Expected dimensions from 0.01 to 100 mm.",
                ));
            }
            length(v)
        };
        let pitch = dim(self.pitch_mm)?;
        let copper = dim(self.copper_mm)?;
        let mask = dim(self.mask_mm)?;
        let w = dim(self.body_mm[0])?;
        let h = dim(self.body_mm[1])?;
        let dx = pitch.to_nm() * i64::from(self.columns - 1);
        let dy = pitch.to_nm() * (self.rows.len() as i64 - 1);
        if copper >= mask
            || mask >= pitch
            || dx + copper.to_nm() > w.to_nm()
            || dy + copper.to_nm() > h.to_nm()
        {
            return Err(ToolError::invalid(
                "Require copper < NSMD opening < pitch and all lands inside the body.",
            ));
        }
        if [dx, dy, w.to_nm(), h.to_nm(), (mask - copper).to_nm()]
            .iter()
            .any(|n| n % 2 != 0)
        {
            return Err(ToolError::invalid(
                "Centered grid and mask offsets must fit whole nanometers.",
            ));
        }
        let paste_inset = self.paste_mm.map(|v| -> ToolResult<Length> {
            let diameter = dim(v)?;
            if diameter>mask || (copper-diameter).to_nm()%2!=0 {
                return Err(ToolError::invalid("Paste diameter must fit the mask opening and result in a whole-nanometer inset."));
            }
            Ok((copper-diameter)/2)
        }).transpose()?;
        let mut balls = BTreeMap::new();
        for (i, row) in self.rows.chars().enumerate() {
            for j in 0..self.columns {
                balls.insert(
                    format!("{row}{}", j + 1),
                    Point::from_nm(
                        i64::from(j) * pitch.to_nm() - dx / 2,
                        dy / 2 - i as i64 * pitch.to_nm(),
                    ),
                );
            }
        }
        if let Some(omitted) = &self.omitted {
            for name in self.expand(omitted)? {
                if balls.remove(&name).is_none() {
                    return Err(ToolError::invalid(format!("Ball {name} omitted twice.")));
                }
            }
        }
        Ok(Layout {
            balls,
            copper,
            expansion: (mask - copper) / 2,
            paste_inset,
            half_width: w / 2,
            half_height: h / 2,
        })
    }

    fn location(&self, name: &str) -> ToolResult<(usize, u32)> {
        let invalid = || ToolError::invalid(format!("Unknown ball {name:?}."));
        let (row, col) = name.split_at_checked(1).ok_or_else(invalid)?;
        let i = self.rows.find(row).ok_or_else(invalid)?;
        let j = col.parse::<u32>().map_err(|_| invalid())?;
        if j == 0 || j > self.columns || col != j.to_string() {
            return Err(invalid());
        }
        Ok((i, j))
    }

    /// A1:B3 is a rectangle, not a row-major interval.
    pub(super) fn expand(&self, group: &str) -> ToolResult<Vec<String>> {
        let mut names = Vec::new();
        for part in group.split(',').map(str::trim) {
            let (a, b) = part.split_once(':').unwrap_or((part, part));
            let (top, left) = self.location(a)?;
            let (bottom, right) = self.location(b)?;
            if top > bottom || left > right {
                return Err(ToolError::invalid("Reversed ball range."));
            }
            for row in self.rows.chars().take(bottom + 1).skip(top) {
                for column in left..=right {
                    names.push(format!("{row}{column}"));
                    if names.len() > 1024 {
                        return Err(ToolError::invalid("Too many balls in signal group."));
                    }
                }
            }
        }
        Ok(names)
    }
}
