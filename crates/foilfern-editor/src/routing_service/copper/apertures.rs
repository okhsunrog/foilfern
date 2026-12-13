//! Resolve board pad selections to embedded, potentially shared footprint pads.
//! Apertures are library data in LibrePCB. Never silently affect another device.

use std::collections::BTreeMap;

use foilfern_core::geometry::PadShape;
use foilfern_core::project::{
    BoardId, ComponentInstanceId, FootprintApertures, Mutation, PadApertures, Project,
};
use foilfern_core::types::Uuid;
use foilfern_i18n::tr;

use crate::commands::resolve_board;
use crate::{Error, Result};

pub(super) fn mutations(
    project: &Project,
    board_id: BoardId,
    requests: &BTreeMap<(ComponentInstanceId, Uuid), PadApertures>,
) -> Result<Vec<Mutation>> {
    let board = resolve_board(project, Some(board_id))?;
    let library = project.library();
    let package_of = |dev: Uuid| {
        library
            .device(&dev)
            .map(|d| d.package_uuid())
            .ok_or_else(|| Error::not_found("Library device", dev))
    };
    let mut patches = BTreeMap::new();
    for (&(component, pad_id), &settings) in requests {
        let device = board
            .device(component)
            .ok_or_else(|| Error::not_found("Device", component))?;
        let package = package_of(device.lib_device())?;
        let footprint = device.lib_footprint();
        let fp = device.footprint(library)?;
        let pad = fp
            .pads()
            .by_uuid(&pad_id)
            .ok_or_else(|| Error::not_found("Pad", pad_id))?
            .pad();
        if pad.is_tht() || pad.shape() == PadShape::Custom {
            return Err(Error::InvalidArgument(tr!(
                "librepcb::editor::CmdFootprintPadEdit",
                "Aperture edits require a non-custom SMT pad."
            )));
        }
        // A separate stencil or window can remain open even if the native
        // setting is turned off. Leave authored artwork to the library editor.
        let managed = |layer: foilfern_core::types::Layer| {
            (settings.solder_paste.is_some() && layer.is_solder_paste())
                || (settings.stop_mask.is_some() && layer.is_stop_mask())
        };
        if fp.polygons().iter().any(|p| managed(p.layer()))
            || fp.circles().iter().any(|c| managed(c.layer()))
        {
            return Err(Error::InvalidArgument(tr!(
                "librepcb::editor::CmdFootprintPadEdit",
                "The footprint contains separate aperture artwork on the requested layers. Review it in the package editor."
            )));
        }
        let patch = patches
            .entry((package, footprint))
            .or_insert_with(|| FootprintApertures {
                package,
                footprint,
                pads: BTreeMap::new(),
            });
        patch.pads.insert(pad_id, settings);
    }

    // Sharing depends on the package and footprint, not on the device UUID
    // or part number. A second board cannot opt in via a board-local request.
    for (id, other) in project.boards_with_ids() {
        for (&component, device) in other.devices() {
            let key = (package_of(device.lib_device())?, device.lib_footprint());
            if let Some(patch) = patches.get(&key) {
                for (&pad, expected) in &patch.pads {
                    if id != board_id || requests.get(&(component, pad)) != Some(expected) {
                        let name = project
                            .circuit()
                            .component_instance(component)
                            .map(|c| c.name().to_string())
                            .unwrap_or_else(|| component.to_string());
                        return Err(Error::InvalidArgument(tr!(
                            "librepcb::editor::CmdFootprintPadEdit",
                            "Shared footprint pad {0} also affects {1} on board {2}. Select every affected pad on the same board with identical settings.",
                            pad,
                            name,
                            other.name()
                        )));
                    }
                }
            }
        }
    }
    Ok(patches
        .into_values()
        .map(Mutation::SetLibraryPadApertures)
        .collect())
}
