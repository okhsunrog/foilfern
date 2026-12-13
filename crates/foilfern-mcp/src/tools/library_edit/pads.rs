//! Native SMT pad edits. A rectangular aperture uses a separate filled
//! footprint polygon because MaskConfig only has a uniform offset.

use foilfern_core::{
    geometry::{ComponentSide, Pad, PadShape, Path, Polygon},
    library::pkg::Package,
    types::{
        Layer, Length, MaskConfig, Point, PositiveLength, Ratio, UnsignedLength,
        UnsignedLimitedRatio, Uuid,
    },
};
use foilfern_editor::library_editor::{
    ElementCommand,
    commands::{
        AddFootprintObject, FootprintItem, FootprintObject, RemoveFootprintItems,
        UpdateFootprintObject,
    },
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use super::conflict;
use crate::{
    ToolError, ToolResult,
    resolve::required_uuid,
    units::{PointMm, angle, length},
    views,
};

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PadEdit {
    /// Local copper size in mm before rotation.
    width: Option<f64>,
    height: Option<f64>,
    /// Footprint coordinates, mm.
    position: Option<PointMm>,
    /// Absolute rotation in degrees.
    rotation: Option<f64>,
    /// 0 for sharp corners, 1 for maximum rounding.
    corner_radius_ratio: Option<f64>,
    /// auto, off, signed offset in mm or a centered {width,height} rectangle in pad axes.
    stop_mask: Option<Opening>,
    /// Same modes as stop_mask. Positive paste offsets shrink the opening,
    /// positive stop mask offsets enlarge it.
    solder_paste: Option<Opening>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum Opening {
    Mode(String),
    Offset(f64),
    Rectangle { width: f64, height: f64 },
}

fn size(mm: f64) -> ToolResult<PositiveLength> {
    Ok(PositiveLength::new(length(mm)?)?)
}

pub(super) fn edit(
    pkg: &mut Package,
    footprint: Option<&str>,
    edits: &BTreeMap<String, PadEdit>,
    changes: &mut Vec<Value>,
) -> ToolResult<BTreeMap<String, usize>> {
    let mut independent = BTreeMap::new();
    if edits.is_empty() {
        return Ok(independent);
    }
    let fp = match footprint {
        Some(id) => required_uuid(id, "footprint")?,
        None if pkg.footprints().len() == 1 => pkg
            .footprints()
            .iter()
            .next()
            .ok_or_else(|| ToolError::not_found("No footprint."))?
            .uuid(),
        None => {
            return Err(ToolError::invalid(
                "Select a footprint UUID for this package.",
            ));
        }
    };
    for (name, patch) in edits {
        let footprint = pkg
            .footprints()
            .by_uuid(&fp)
            .ok_or_else(|| ToolError::not_found("Unknown footprint."))?;
        let mut matches = footprint.pads().iter().filter(|p| {
            p.package_pad_uuid()
                .and_then(|u| pkg.pads().by_uuid(&u))
                .is_some_and(|p| p.name().as_str() == name)
        });
        let mut item = matches
            .next()
            .cloned()
            .ok_or_else(|| ToolError::not_found(format!("Unknown pad {name}.")))?;
        if matches.next().is_some() {
            return Err(conflict("Pad number maps to multiple physical pads."));
        }
        let pad = item.pad_mut();
        if pad.is_tht() || pad.shape() == PadShape::Custom {
            return Err(ToolError::invalid(
                "Only non-custom SMT pads can be edited.",
            ));
        }
        let old = pad.clone();
        if let Some(v) = patch.width {
            pad.set_width(size(v)?);
        }
        if let Some(v) = patch.height {
            pad.set_height(size(v)?);
        }
        if let Some(v) = patch.position {
            pad.set_position(v.to_point()?);
        }
        if let Some(v) = patch.rotation {
            pad.set_rotation(angle(v)?);
        }
        if let Some(v) = patch.corner_radius_ratio {
            if !(0.0..=1.0).contains(&v) {
                return Err(ToolError::invalid("Expected corner_radius_ratio in [0,1]."));
            }
            pad.set_radius(UnsignedLimitedRatio::new(Ratio::from_normalized(v))?);
        }
        let top = pad.component_side() == ComponentSide::Top;
        let mut windows = Vec::new();
        for (layer, opening) in [
            (
                if top {
                    Layer::TOP_STOP_MASK
                } else {
                    Layer::BOT_STOP_MASK
                },
                patch.stop_mask.as_ref(),
            ),
            (
                if top {
                    Layer::TOP_SOLDER_PASTE
                } else {
                    Layer::BOT_SOLDER_PASTE
                },
                patch.solder_paste.as_ref(),
            ),
        ] {
            aperture(pkg, fp, layer, opening, &old, pad, &mut windows)?;
        }
        if *pad != old || !windows.is_empty() {
            changes.push(json!({"pad":name,"footprint":fp,"uuid":pad.uuid(),
                "before":views::pad_geometry(&old,old.position(),old.rotation()),
                "after":views::pad_geometry(pad,pad.position(),pad.rotation()),"apertures":windows}));
            UpdateFootprintObject {
                footprint: fp,
                object: FootprintObject::Pad(item),
            }
            .execute(pkg)?;
        }
    }
    // Imported stencils can suppress pad-generated paste and add a separate
    // polygon for every land. Never assume that they follow copper edits.
    let footprint = pkg
        .footprints()
        .by_uuid(&fp)
        .ok_or_else(|| ToolError::not_found("Unknown footprint."))?;
    let mut managed = std::collections::BTreeSet::new();
    for item in footprint.pads().iter() {
        let pad = item.pad();
        let layers = match pad.component_side() {
            ComponentSide::Top => [Layer::TOP_STOP_MASK, Layer::TOP_SOLDER_PASTE],
            ComponentSide::Bottom => [Layer::BOT_STOP_MASK, Layer::BOT_SOLDER_PASTE],
        };
        for layer in layers {
            managed.insert(aperture_id(fp, pad.uuid(), layer)?);
        }
    }
    for layer in footprint
        .polygons()
        .iter()
        .filter(|p| !managed.contains(&p.uuid()))
        .map(|p| p.layer())
        .chain(footprint.circles().iter().map(|c| c.layer()))
        .chain(footprint.stroke_texts().iter().map(|t| t.layer()))
        .filter(|layer| layer.is_stop_mask() || layer.is_solder_paste())
    {
        *independent.entry(layer.id().to_owned()).or_default() += 1;
    }
    Ok(independent)
}

// Stable native v4-shaped identifiers let a later edit find exactly the
// polygon we own. Other artwork is never selected by proximity or layer.
pub(crate) fn aperture_id(fp: Uuid, pad: Uuid, layer: Layer) -> ToolResult<Uuid> {
    let mut hash = Sha256::digest(format!("foilfern/aperture/v1/{fp}/{pad}/{}", layer.id()));
    hash[6] = (hash[6] & 15) | 64;
    hash[8] = (hash[8] & 63) | 128;
    let s: String = hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    required_uuid(
        &format!(
            "{}-{}-{}-{}-{}",
            &s[..8],
            &s[8..12],
            &s[12..16],
            &s[16..20],
            &s[20..]
        ),
        "aperture",
    )
}

/// Keep a pad-driven opening fully inside the explicit rectangle. Their
/// union is the specified opening and the pad retains a native mask setting.
pub(crate) fn inscribed_mask_margin(
    [w, h]: [PositiveLength; 2],
    [x, y]: [PositiveLength; 2],
) -> ToolResult<Length> {
    let delta = (x.to_nm() - w.to_nm())
        .min(y.to_nm() - h.to_nm())
        .div_euclid(2);
    if w.min(h).to_nm() + delta * 2 <= 0 {
        return Err(ToolError::invalid(
            "No positive uniform opening fits the requested mask rectangle.",
        ));
    }
    Ok(Length::new(delta))
}

fn aperture(
    pkg: &mut Package,
    fp: Uuid,
    layer: Layer,
    opening: Option<&Opening>,
    old: &Pad,
    pad: &mut Pad,
    windows: &mut Vec<Value>,
) -> ToolResult<()> {
    let id = aperture_id(fp, pad.uuid(), layer)?;
    let footprint = pkg
        .footprints()
        .by_uuid(&fp)
        .ok_or_else(|| ToolError::not_found("Unknown footprint."))?;
    let previous = footprint.polygons().by_uuid(&id).cloned();
    let Some(opening) = opening else {
        if previous.is_some()
            && (old.position() != pad.position()
                || old.rotation() != pad.rotation()
                || old.width() != pad.width()
                || old.height() != pad.height())
        {
            return Err(ToolError::invalid(format!(
                "Specify {} aperture when moving or resizing a pad with explicit windows.",
                layer.id()
            )));
        }
        return Ok(());
    };
    if previous.as_ref().is_some_and(|p| {
        p.layer() != layer || !p.is_filled() || p.line_width() != UnsignedLength::ZERO
    }) {
        return Err(conflict(
            "Managed aperture was edited separately. Review it in the package editor.",
        ));
    }
    let mut replacement = None;
    let config = match opening {
        Opening::Mode(mode) if mode == "auto" => MaskConfig::Automatic,
        Opening::Mode(mode) if mode == "off" => MaskConfig::Off,
        Opening::Mode(_) => {
            return Err(ToolError::invalid(
                "Use auto, off, an offset in mm, or a rectangle.",
            ));
        }
        Opening::Offset(offset) => {
            let offset = length(*offset)?;
            // Native Pad::build_preview_geometries subtracts the paste
            // offset but adds the stop mask offset. Widen before negation.
            let delta = i128::from(offset.to_nm()) * if layer.is_solder_paste() { -2 } else { 2 };
            if delta + i128::from(pad.width().min(pad.height()).to_nm()) <= 0 {
                return Err(ToolError::invalid(
                    "Offset closes the aperture. Use off to disable it.",
                ));
            }
            if delta + i128::from(pad.width().max(pad.height()).to_nm()) > i128::from(i64::MAX) {
                return Err(ToolError::invalid(
                    "Aperture exceeds the representable size.",
                ));
            }
            MaskConfig::Manual(offset)
        }
        Opening::Rectangle { width, height } => {
            let (w, h) = (size(*width)?, size(*height)?);
            // Bound the translated corners before the core's integer arithmetic.
            let radius = w.to_nm() / 2 + h.to_nm() / 2;
            if w.to_nm() < 2
                || h.to_nm() < 2
                || [pad.position().x, pad.position().y]
                    .iter()
                    .any(|v| v.to_nm().unsigned_abs() > (i64::MAX - radius) as u64)
            {
                return Err(ToolError::invalid(
                    "Aperture outside the representable coordinate range.",
                ));
            }
            let path = Path::centered_rect(w, h, UnsignedLength::ZERO)
                .rotated(pad.rotation(), Point::ORIGIN)
                .translated(pad.position());
            replacement = Some(Polygon::new(
                id,
                layer,
                UnsignedLength::ZERO,
                true,
                false,
                path,
            ));
            if layer.is_stop_mask() && previous.is_some() && old.stop_mask_config().is_enabled() {
                MaskConfig::Manual(inscribed_mask_margin([pad.width(), pad.height()], [w, h])?)
            } else {
                MaskConfig::Off
            }
        }
    };
    if layer.is_stop_mask() {
        pad.set_stop_mask_config(config);
    } else {
        pad.set_solder_paste_config(config);
    }
    if previous == replacement {
        return Ok(());
    }
    windows.push(json!({"uuid":id,"layer":layer.id(),
        "before":previous.as_ref().map(|p|views::path(p.path())),
        "after":replacement.as_ref().map(|p|views::path(p.path()))}));
    if let Some(polygon) = replacement {
        let object = FootprintObject::Polygon(polygon);
        if previous.is_some() {
            UpdateFootprintObject {
                footprint: fp,
                object,
            }
            .execute(pkg)?;
        } else {
            AddFootprintObject {
                footprint: fp,
                object,
            }
            .execute(pkg)?;
        }
    } else {
        RemoveFootprintItems {
            footprint: fp,
            items: [FootprintItem::Polygon(id)].into(),
        }
        .execute(pkg)?;
    }
    Ok(())
}
