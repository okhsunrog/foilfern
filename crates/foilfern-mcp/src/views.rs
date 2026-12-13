//! JSON views of model objects shared by several tools (millimeters and
//! degrees, see [`units`](crate::units)).

use foilfern_core::attribute::AttributeList;
use foilfern_core::geometry::{Pad, Path};
use foilfern_core::types::{Angle, Point};
use serde_json::{Value, json};

use crate::units::{PointMm, deg, mm};

/// Attach import evidence to the existing signal details without conflating
/// explicitly passive and unspecified source pins.
pub(crate) fn component_electrical(
    component: &foilfern_core::library::cmp::Component,
    detail: &mut Value,
) {
    let review = foilfern_core::library::electrical_metadata::review(component);
    detail["electrical_metadata"] = json!(review.summary);
    if let Some(signals) = detail["signals"].as_array_mut() {
        for signal in signals {
            let id = signal["uuid"]
                .as_str()
                .and_then(|s| s.parse::<foilfern_core::types::Uuid>().ok());
            let pins: Vec<_> = review
                .pins
                .iter()
                .filter(|p| Some(p.signal) == id)
                .collect();
            if !pins.is_empty() {
                signal["source_pins"] = json!(pins);
            }
        }
    }
}

/// A point as `{"x": mm, "y": mm}`.
pub fn point(p: Point) -> Value {
    json!(PointMm::from(p))
}

/// An angle in degrees.
pub fn angle(a: Angle) -> Value {
    json!(deg(a))
}

/// A path as a list of vertices `{"x", "y"}` (plus `"arc_deg"` for arc
/// segments starting at the vertex).
pub fn path(path: &Path) -> Value {
    Value::Array(
        path.vertices()
            .iter()
            .map(|v| {
                let mut o = json!({ "x": mm(v.pos.x), "y": mm(v.pos.y) });
                if v.angle.to_micro_deg() != 0 {
                    o["arc_deg"] = json!(deg(v.angle));
                }
                o
            })
            .collect(),
    )
}

/// Attributes as `[{"key", "value", "type", "unit"}]`.
pub fn attributes(list: &AttributeList) -> Value {
    Value::Array(
        list.iter()
            .map(|a| {
                json!({
                    "key": a.key().as_str(),
                    "value": a.value(),
                    "type": a.attribute_type().name(),
                    "unit": a.unit().map(|u| u.name()),
                })
            })
            .collect(),
    )
}

/// The geometry of a pad (relative to its footprint, or absolute for
/// placed pads when `position`/`rotation` are the placed values): shape,
/// size (`width` x `height` before rotation, also as `size`), corner
/// radius, copper side, and the holes with `drill` (diameter of the first
/// hole, `null` for SMT pads).
pub fn pad_geometry(pad: &Pad, position: Point, rotation: Angle) -> Value {
    let holes: Vec<Value> = pad
        .holes()
        .iter()
        .map(|h| {
            json!({
                "diameter": mm(h.diameter()),
                "slot": h.is_slot(),
                // Relative to the pad center, unrotated.
                "path": path(h.path()),
            })
        })
        .collect();
    let drill = pad.holes().iter().next().map(|h| mm(h.diameter()));
    let mut details = json!({
        "position": point(position),
        "rotation": angle(rotation),
        "shape": pad.shape().to_str(),
        "width": mm(pad.width()),
        "height": mm(pad.height()),
        "size": { "width": mm(pad.width()), "height": mm(pad.height()) },
        "corner_radius_ratio": pad.radius().to_normalized(),
        "tht": pad.is_tht(),
        "side": if pad.is_tht() { "tht" } else { pad.component_side().to_str() },
        "function": pad.function().to_str(),
        "stop_mask": mask(pad.stop_mask_config()),
        "solder_paste": mask(pad.solder_paste_config()),
        "drill": drill,
        "holes": holes,
    });
    if pad.shape() == foilfern_core::geometry::PadShape::Custom {
        // The native outline is local to the pad, before rotation or mirroring.
        details["custom_outline"] = path(pad.custom_shape_outline());
    }
    details
}

/// Natural, case-insensitive string order ("R2" < "R10"), like the
/// upstream `Toolbox::sortNumeric()`.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    alphanumeric_sort::compare_str(a.to_lowercase(), b.to_lowercase())
}

fn mask(config: foilfern_core::types::MaskConfig) -> Value {
    use foilfern_core::types::MaskConfig;
    match config {
        MaskConfig::Automatic => json!("auto"),
        MaskConfig::Off => json!("off"),
        MaskConfig::Manual(offset) => json!(mm(offset)),
    }
}
