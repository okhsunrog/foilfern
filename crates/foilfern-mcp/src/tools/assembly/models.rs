//! The 3D models of a board: parts without one, models which stand beside
//! their pads and chips without a marking. None of it shows in a 2D view or in
//! the DRC.

use std::collections::{BTreeMap, btree_map::Entry};

use foilfern_core::{
    fileio::FileSystem,
    library::{
        LibraryBaseElement,
        pkg::{AssemblyType, Footprint, Package, PackageModel},
    },
    project::{BoardId, Project, board::PhysicalDevice},
};
use foilfern_step::{ModelFit, ModelFootprint, ModelPose, StepModel, pad_areas};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};

/// The state of the 3D models, as JSON and as sentences.
pub(super) struct ModelReview {
    pub json: Value,
    pub warnings: Vec<String>,
}

struct Measured {
    fit: ModelFit,
    /// The pose after a turn, if the leads stand beside the pads now.
    turned: Option<ModelPose>,
}

fn measure(
    package: &Package,
    footprint: &Footprint,
    model: &PackageModel,
) -> Result<Measured, String> {
    let bytes = package
        .directory()
        .read(&model.file_name())
        .map_err(|e| e.to_string())?;
    let outline = StepModel::from_step(&bytes)
        .and_then(|model| ModelFootprint::new(&model))
        .map_err(|e| e.to_string())?;
    let (pose, pads) = (ModelPose::from(footprint), pad_areas(footprint));
    let fit = outline.fit(pose, &pads);
    // Where moving helps, the model is misplaced and not turned.
    let moves = fit.is_improved();
    let turned = (!moves).then(|| outline.turned(pose, &pads)).flatten();
    Ok(Measured { fit, turned })
}

/// Checks the model of every mounted part of the board. Parts of one
/// package are measured once.
pub(super) fn review(project: &Project, board: BoardId) -> ToolResult<ModelReview> {
    let board = project
        .board(board)
        .ok_or_else(|| ToolError::not_found("Board is missing."))?;
    let missing_element = || ToolError::internal("A board device has no library element.");
    let mut measured = BTreeMap::new();
    let mut missing = Vec::new();
    let mut off_pads = Vec::new();
    let mut turned = Vec::new();
    let mut unreadable = Vec::new();
    let mut unmarked = Vec::new();
    let mut parts = 0;
    let mut devices: Vec<_> = board
        .devices()
        .values()
        .filter_map(|device| {
            let component = project.circuit().component_instance(device.component())?;
            Some((component.name().to_string(), device))
        })
        .collect();
    devices.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, device) in devices {
        let library = project.library();
        let element = library
            .device(&device.lib_device())
            .ok_or_else(missing_element)?;
        let package = library
            .package(&element.package_uuid())
            .ok_or_else(missing_element)?;
        let footprint = package
            .footprints()
            .by_uuid(&device.lib_footprint())
            .ok_or_else(missing_element)?;
        // Test points and bare copper have no body.
        if package.resolved_assembly_type() == AssemblyType::None {
            continue;
        }
        parts += 1;
        let Some(model) = device
            .lib_model()
            .and_then(|id| package.models().by_uuid(&id))
        else {
            missing.push(name);
            continue;
        };
        if name.starts_with('U') || name.starts_with("IC") {
            let component = project.circuit().component_instance(device.component());
            let parts = component.map(|c| device.parts(c, None)).unwrap_or_default();
            if PhysicalDevice::printed(project, board, device, &parts)?.is_empty() {
                unmarked.push(name.clone());
            }
        }
        let fit = match measured.entry((element.package_uuid(), footprint.uuid(), model.uuid())) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(measure(package, footprint, model)),
        };
        match fit {
            Ok(Measured {
                turned: Some(pose), ..
            }) => {
                let [x, y, _] = pose.position_mm;
                let better = json!({"device":device.lib_device(),"footprint":footprint.uuid(),
                    "model":{"rotation":{"z":pose.rotation_deg[2]},"position":{"x":x,"y":y}},
                    "update_project":true});
                turned.push(json!({"designator":name,"library_edit_preview":better}));
            }
            Ok(Measured { fit, .. }) if fit.given.contact.is_complete() => {}
            Ok(Measured { fit, .. }) => {
                let contact = fit.given.contact;
                let better = fit.is_improved().then(|| {
                    json!({"device":device.lib_device(),"footprint":footprint.uuid(),
                        "model":{"on_pads":true},"update_project":true})
                });
                off_pads.push((
                    format!("{name} ({} of {} pads)", contact.touched, contact.pads),
                    json!({"designator":name,"pads":contact.pads,
                        "pads_with_model":contact.touched,"library_edit_preview":better}),
                ));
            }
            Err(error) => unreadable.push(json!({"designator":name,"error":error})),
        }
    }
    let mut warnings = Vec::new();
    if !missing.is_empty() {
        warnings.push(format!(
            "No 3D model: {}. 3D views and STEP exports show bare pads there.",
            missing.join(", ")
        ));
    }
    if !off_pads.is_empty() {
        let names: Vec<_> = off_pads.iter().map(|(name, _)| name.as_str()).collect();
        warnings.push(format!(
            "The 3D model does not cover all pads: {}. Compare it with the footprint. models.off_pads has a correction where one is known.",
            names.join(", ")
        ));
    }
    if !turned.is_empty() {
        let names: Vec<_> = (turned.iter())
            .filter_map(|row: &Value| row["designator"].as_str())
            .collect();
        warnings.push(format!(
            "The 3D model seems to be turned, its leads stand beside the pads: {}. models.turned has the correction. Look at the part afterwards.",
            names.join(", ")
        ));
    }
    if !unreadable.is_empty() {
        warnings.push("Some 3D models could not be read. See models.unreadable.".into());
    }
    let off_pads: Vec<_> = off_pads.into_iter().map(|(_, row)| row).collect();
    let mut json =
        json!({"parts":parts,"missing":missing,"off_pads":off_pads,"unreadable":unreadable});
    if !turned.is_empty() {
        json["turned"] = json!(turned);
    }
    // Only the look of the 3D view depends on it, so this is no warning.
    if !unmarked.is_empty() {
        json["unmarked"] = json!({"designators":unmarked,
            "hint":"Optional: 3D views print the attribute MARKING on a chip, for example component_update attributes {\"MARKING\":\"STM32F|042K6T6\"} with | between lines. Take it from the package or ordering chapter of the datasheet, do not guess it."});
    }
    Ok(ModelReview { json, warnings })
}
