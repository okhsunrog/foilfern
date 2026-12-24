//! Placement of the 3D model of a footprint. Supplier data often puts it
//! beside the pads, which shows only in a 3D view.

use foilfern_core::{
    fileio::FileSystem,
    library::{LibraryBaseElement, pkg::Package},
    types::Uuid,
};
use foilfern_editor::library_editor::{ElementCommand, commands::EditFootprint};
use foilfern_step::{Lands, ModelFootprint, ModelPose, PadContact, StepModel};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ToolError, ToolResult};

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ModelEdit {
    /// Search the position which puts the model above all pads. The search
    /// starts from the stored position or the one given here, and only
    /// changes it when pads stay free. The model of a part without pins is
    /// also raised out of the board.
    #[serde(default)]
    on_pads: bool,
    /// Position of the model origin in the footprint, mm. z is the height
    /// above the board. Omitted axes stay.
    position: Option<Axes>,
    /// Rotation about each axis in degrees. Omitted axes stay.
    rotation: Option<Axes>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Axes {
    x: Option<f64>,
    y: Option<f64>,
    z: Option<f64>,
}

impl Axes {
    fn over(self, [x, y, z]: [f64; 3]) -> [f64; 3] {
        [
            self.x.unwrap_or(x),
            self.y.unwrap_or(y),
            self.z.unwrap_or(z),
        ]
    }
}

fn describe(pose: ModelPose, contact: Option<PadContact>) -> Value {
    let axes = |[x, y, z]: [f64; 3]| json!({"x":x,"y":y,"z":z});
    json!({"position":axes(pose.position_mm),"rotation":axes(pose.rotation_deg),
        "pads":contact.map(|c| c.pads),"pads_with_model":contact.map(|c| c.touched)})
}

/// Moves the model of `footprint` and appends the change to `changes`.
pub(super) fn edit(
    pkg: &mut Package,
    footprint: Uuid,
    edit: &ModelEdit,
    changes: &mut Vec<Value>,
) -> ToolResult<()> {
    let target = pkg
        .footprints()
        .by_uuid(&footprint)
        .ok_or_else(|| ToolError::not_found("Unknown footprint."))?;
    let models = pkg.models_for_footprint(&footprint);
    let model = models
        .first()
        .ok_or_else(|| ToolError::not_found("This footprint has no 3D model."))?;
    let bytes = pkg.directory().read(&model.file_name())?;
    let outline = StepModel::from_step(&bytes).and_then(|model| ModelFootprint::new(&model));
    let lands = Lands::from(target);
    let before = ModelPose::from(target);
    let mut after = ModelPose {
        position_mm: edit
            .position
            .map_or(before.position_mm, |v| v.over(before.position_mm)),
        rotation_deg: edit
            .rotation
            .map_or(before.rotation_deg, |v| v.over(before.rotation_deg)),
    };
    // Only the search needs the geometry. Explicit values work without it.
    let outline = match outline {
        Ok(outline) => Some(outline),
        Err(error) if edit.on_pads => return Err(ToolError::invalid(error.to_string())),
        Err(_) => None,
    };
    if edit.on_pads
        && let Some(outline) = &outline
    {
        after = outline.fit(after, &lands).best.pose;
    }
    let (position, rotation) = after.to_native()?;
    if (position, rotation) == (target.model_position(), target.model_rotation()) {
        return Ok(());
    }
    let contact = |pose| outline.as_ref().map(|o| o.contact(pose, &lands));
    changes.push(json!({"model":model.uuid(),"footprint":footprint,
        "before":describe(before,contact(before)),"after":describe(after,contact(after))}));
    EditFootprint {
        model_position: Some(position),
        model_rotation: Some(rotation),
        ..EditFootprint::new(footprint)
    }
    .execute(pkg)?;
    Ok(())
}
