//! KiCad board copper text has no native equivalent with the same metrics.
//! Use the NewStroke glyph table and the layout of KiCad 10's
//! common/font/{font,stroke_font,glyph}.cpp. LibrePCB's FontoBene conversion
//! normalizes bearings and cannot reproduce the source copper. Store the
//! union of the strokes as native polygons, retaining holes in the glyphs.

use clipper::PolyFillType;
use foilfern_core::geometry::Path;
use foilfern_core::project::board::{BoardItem, BoardPolygonData};
use foilfern_core::project::{BoardId, Project};
use foilfern_core::serialization::SExpression;
use foilfern_core::types::{Angle, Length, Point, PositiveLength, UnsignedLength, Uuid};
use foilfern_core::utils::clipper_helpers as ch;
use foilfern_core::utils::message_logger::MessageLogger;
use kicad_newstroke_font::NEWSTROKE_FONT;

use super::{BoardSource, Result, angle, copper_layer, invalid, point, positive};

const EM: f64 = 21.0;

// KiCad stores coordinates in signed 32-bit nanometers. Bound the converted
// points before passing their differences to the stroker.
fn coordinate(value: f64) -> Result<i64> {
    if !value.is_finite() || value.abs() > i32::MAX as f64 {
        return Err(invalid(
            "KiCad copper text is outside its coordinate range.",
        ));
    }
    Ok(value.round() as i64)
}

fn flag(parent: &SExpression, name: &str) -> bool {
    parent.contains_child(&SExpression::token(name))
        || parent.child(name).is_some_and(|node| {
            node.child("@0")
                .is_none_or(|v| matches!(v.value(), Ok("yes" | "true" | "1")))
        })
}

struct Layout {
    origin: Point,
    rotation: Angle,
    mirrored: bool,
    italic: bool,
    width: f64,
    height: f64,
    stroke: PositiveLength,
    x_align: i32,
    baseline: i64,
    interline: i64,
}

impl Layout {
    fn new(node: &SExpression, lines: usize) -> Result<Self> {
        let effects = node.required_child("effects")?;
        let font = effects.required_child("font")?;
        if font.child("face").is_some()
            || flag(font, "underline")
            || node.child("render_cache").is_some()
            || flag(node.required_child("layer")?, "knockout")
        {
            return Err(invalid(
                "Unsupported typeface or knockout on KiCad copper text.",
            ));
        }
        let justify = effects.child("justify");
        let has = |s| justify.is_some_and(|j| flag(j, s));
        // The serialized order is height, width.
        let height = positive(font.child_value("size/@0")?)?.to_nm() as f64;
        let width = positive(font.child_value("size/@1")?)?.to_nm() as f64;
        let origin = point(node, "at")?;
        for value in [
            height,
            width,
            origin.x.to_nm() as f64,
            origin.y.to_nm() as f64,
        ] {
            coordinate(value)?;
        }
        let requested = font
            .child("thickness/@0")
            .map(|n| {
                n.value()?
                    .parse::<f64>()
                    .map_err(|_| invalid("Invalid text thickness."))
            })
            .transpose()?
            .unwrap_or(0.0);
        let pen = UnsignedLength::new(Length::from_mm(requested)?)?.to_nm();
        let effective = if pen <= 1 {
            (width / if flag(font, "bold") { 5.0 } else { 8.0 }).round()
        } else {
            pen as f64
        };
        let stroke = PositiveLength::new(Length::from_nm_f64(
            effective.min(width.min(height) * 0.25),
        )?)?;
        let spacing = font
            .child("line_spacing/@0")
            .map(|n| {
                n.value()?
                    .parse::<f64>()
                    .map_err(|_| invalid("Invalid copper text line spacing."))
            })
            .transpose()?
            .unwrap_or(1.0);
        let interline = coordinate((height * 1.68 * 0.9583 * spacing).trunc())?;
        let block = coordinate(
            (height * 1.17).trunc() + (lines.saturating_sub(1) as f64 * interline as f64),
        )?;
        let vertical = if has("top") {
            0
        } else if has("bottom") {
            block
        } else {
            block / 2
        };
        Ok(Self {
            origin,
            rotation: angle(node, "at/@2")?,
            mirrored: has("mirror"),
            italic: flag(font, "italic"),
            width,
            height,
            stroke,
            x_align: if has("left") {
                -1
            } else if has("right") {
                1
            } else {
                0
            },
            baseline: (height - pen as f64 * 0.052).trunc() as i64 - vertical,
            interline,
        })
    }

    fn line(&self, line: &str, index: usize) -> Result<Vec<Path>> {
        let glyphs = line
            .chars()
            .map(|ch| {
                let code = (ch as usize)
                    .checked_sub(32)
                    .and_then(|i| NEWSTROKE_FONT.get(i))
                    .filter(|s| s.len() >= 2 && s.len() % 2 == 0)
                    .ok_or_else(|| invalid(format!("Unsupported KiCad copper glyph '{ch}'.")))?;
                let bytes = code.as_bytes();
                let advance =
                    ((f64::from(bytes[1]) - f64::from(bytes[0])) * self.width / EM).round();
                Ok((bytes, advance))
            })
            .collect::<Result<Vec<_>>>()?;
        let width = coordinate(glyphs.iter().map(|(_, advance)| *advance).sum())?;
        let margin = (self.stroke.to_nm() as f64 / 1.52).trunc() as i64;
        let mut x = match self.x_align {
            -1 => margin,
            1 => -width - margin,
            _ => -width / 2,
        } as f64;
        let baseline = self.baseline as f64 + self.interline as f64 * index as f64;
        let mut strokes = Vec::new();
        for (glyph, advance) in glyphs {
            let mut last = None;
            for pair in glyph[2..].as_chunks::<2>().0 {
                if pair == b" R" {
                    last = None;
                    continue;
                }
                let dy = (f64::from(pair[1]) - 90.0) * self.height / EM;
                let mut dx = x + (f64::from(pair[0]) - f64::from(glyph[0])) * self.width / EM;
                if self.italic {
                    dx -= dy / 8.0;
                }
                if self.mirrored {
                    dx = -dx;
                }
                let position = Point::from_nm(coordinate(dx)?, coordinate(-baseline - dy)?)
                    .rotated(self.rotation, Point::default())
                    + self.origin;
                if let Some(start) = last.replace(position)
                    && start != position
                {
                    strokes.push(Path::obround_line(start, position, self.stroke));
                }
            }
            x += advance;
        }
        Ok(strokes)
    }
}

impl BoardSource {
    fn shown_text(&self, node: &SExpression) -> Result<String> {
        let mut text = node.required_child("@0")?.value()?.to_owned();
        for (var, key) in [
            ("REVISION", "rev"),
            ("TITLE", "title"),
            ("COMPANY", "company"),
            ("ISSUE_DATE", "date"),
        ] {
            let marker = format!("${{{var}}}");
            if text.contains(&marker) {
                let value = self
                    .root
                    .child(&format!("title_block/{key}/@0"))
                    .map(|v| v.value())
                    .transpose()?
                    .unwrap_or_default();
                text = text.replace(&marker, value);
            }
        }
        if ["${", "~{", "^{", "_{"]
            .iter()
            .any(|marker| text.contains(marker))
        {
            return Err(invalid(
                "Unresolved field or unsupported markup in KiCad copper text.",
            ));
        }
        Ok(text)
    }

    pub(super) fn add_copper_text(
        &self,
        project: &mut Project,
        board: BoardId,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        let tolerance = PositiveLength::new(Length::new(1_000))?;
        let mut count = 0;
        for node in self.root.children_named("gr_text") {
            let name = node.required_child("layer/@0")?.value()?;
            if !name.ends_with(".Cu") {
                continue;
            }
            let layer = copper_layer(name)?;
            let text = self.shown_text(node)?;
            let lines = text.split('\n').collect::<Vec<_>>();
            let layout = Layout::new(node, lines.len())?;
            for (i, line) in lines.into_iter().enumerate() {
                let strokes = layout.line(line, i)?;
                if strokes.is_empty() {
                    continue;
                }
                let paths = ch::paths_to_clipper(&strokes, tolerance);
                let tree = ch::unite_to_tree(&paths, PolyFillType::NonZero)?;
                for path in ch::paths_from_clipper(&ch::flatten_tree(tree.root())?) {
                    project.add_board_item(
                        board,
                        BoardItem::Polygon(BoardPolygonData::new(
                            Uuid::new_random(),
                            layer,
                            UnsignedLength::ZERO,
                            path,
                            true,
                            false,
                            true,
                        )),
                    )?;
                }
            }
            count += 1;
        }
        if count > 0 {
            log.warning(&format!(
                "Imported {count} KiCad copper text item(s) as fixed copper polygons."
            ));
        }
        Ok(())
    }
}
