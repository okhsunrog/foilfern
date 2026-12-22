//! The 3D models of a board: parts without one, and models which stand
//! beside their pads. Neither shows in a 2D view or in the DRC.

use std::collections::{BTreeMap, btree_map::Entry};

use foilfern_core::{
    fileio::FileSystem,
    library::{
        LibraryBaseElement,
        pkg::{AssemblyType, Footprint, Package, PackageModel},
    },
    project::{BoardId, Project},
};
use foilfern_step::{ModelFit, ModelFootprint, ModelPose, StepModel, pad_areas};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};

/// The state of the 3D models, as JSON and as sentences.
pub(super) struct ModelReview {
    pub json: Value,
    pub warnings: Vec<String>,
}

fn measure(
    package: &Package,
    footprint: &Footprint,
    model: &PackageModel,
) -> Result<ModelFit, String> {
    let bytes = package
        .directory()
        .read(&model.file_name())
        .map_err(|e| e.to_string())?;
    let outline = StepModel::from_step(&bytes)
        .and_then(|model| ModelFootprint::new(&model))
        .map_err(|e| e.to_string())?;
    Ok(outline.fit(ModelPose::from(footprint), &pad_areas(footprint)))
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
    let mut unreadable = Vec::new();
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
        let fit = match measured.entry((element.package_uuid(), footprint.uuid(), model.uuid())) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(measure(package, footprint, model)),
        };
        match fit {
            Ok(fit) if fit.given.contact.is_complete() => {}
            Ok(fit) => {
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
    if !unreadable.is_empty() {
        warnings.push("Some 3D models could not be read. See models.unreadable.".into());
    }
    let off_pads: Vec<_> = off_pads.into_iter().map(|(_, row)| row).collect();
    Ok(ModelReview {
        json: json!({"parts":parts,"missing":missing,"off_pads":off_pads,"unreadable":unreadable}),
        warnings,
    })
}
