//! What an import tells about the placement of the supplier's 3D model.

use foilfern_core::library::pkg::Package;
use foilfern_step::{ModelFit, ModelPose};
use serde_json::{Value, json};

use crate::error::ToolResult;

/// Reports the model of the installed `package`. `fit` compares the
/// supplier's position with the pads; `device` is the library device.
/// A replay keeps an earlier position, also one from before this check.
pub(super) fn describe(
    package: &Package,
    fit: Option<&ModelFit>,
    device: Value,
) -> ToolResult<(Value, Option<String>)> {
    let (Some(fit), Some(footprint)) = (fit, package.footprints().first()) else {
        return Ok((Value::Null, None));
    };
    let installed = ModelPose::from(footprint).to_native()?;
    let placed = if installed == fit.best.pose.to_native()? {
        fit.best
    } else if installed == fit.given.pose.to_native()? {
        fit.given
    } else {
        // Someone moved it on purpose.
        return Ok((Value::Null, None));
    };
    let contact = placed.contact;
    let mut state = json!({"pads":contact.pads,"pads_with_model":contact.touched,
        "moved_from_supplier_position":fit.is_improved() && placed == fit.best});
    // Usual for chip parts, which are drawn around their center.
    let raised = (fit.raised_mm() * 100.).round() / 100.;
    if raised > 0. {
        if placed == fit.best {
            state["raised_mm"] = json!(raised);
        } else {
            state["inside_board_mm"] = json!(raised);
        }
    }
    if placed != fit.best {
        state["library_edit_preview"] = json!({"device":device,"model":{"on_pads":true}});
    }
    let given = fit.given.contact;
    let supplied = format!(
        "The supplier's position puts the 3D model above {} of {} pads.",
        given.touched, given.pads
    );
    let [x, y, _] = fit.best.pose.position_mm;
    let warning = if given.is_complete() {
        state.get("inside_board_mm").map(|_| {
            "The 3D model of the library part is partly inside the board. Correct it with model.library_edit_preview.".to_owned()
        })
    } else if !fit.is_improved() {
        Some(format!(
            "{supplied} Compare the model with the footprint. library_edit_preview can move it (model.position)."
        ))
    } else if placed == fit.best {
        Some(format!(
            "{supplied} It was moved to ({x:.3}, {y:.3}) mm, above {} of {}.",
            contact.touched, contact.pads
        ))
    } else {
        Some(format!(
            "{supplied} The library part still uses it. Correct it with model.library_edit_preview."
        ))
    };
    Ok((state, warning))
}
