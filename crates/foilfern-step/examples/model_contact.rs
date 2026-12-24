//! Reports how the 3D models of packages stand on their pads, and the pose
//! an import would use: `model_contact PACKAGE_DIR...`.
use foilfern_core::fileio::{
    FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem,
};
use foilfern_core::library::LibraryBaseElement;
use foilfern_core::library::pkg::Package;
use foilfern_step::{ModelFootprint, PlacedModel, StepModel, pad_areas};
use std::sync::Arc;

fn show(placed: PlacedModel) -> String {
    let contact = placed.contact;
    format!(
        "{}/{} pads, {:.0}% at {:?}",
        contact.touched,
        contact.pads,
        contact.covered * 100.,
        placed.pose.position_mm
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for path in std::env::args().skip(1) {
        let path = FilePath::new(std::path::Path::new(&path).canonicalize()?).ok_or("path")?;
        let fs = TransactionalFileSystem::open_ro(&path)?;
        let package = Package::open(TransactionalDirectory::new(Arc::new(fs), ""))?;
        let name = package.metadata().name().to_string();
        for footprint in package.footprints().iter() {
            let pads = pad_areas(footprint);
            for model in package.models_for_footprint(&footprint.uuid()) {
                let bytes = package.directory().read(&model.file_name())?;
                let outline = ModelFootprint::new(&StepModel::from_step(&bytes)?)?;
                let fit = outline.fit(footprint.into(), &pads);
                let better = if fit.is_improved() {
                    format!(" | better: {}", show(fit.best))
                } else {
                    String::new()
                };
                let pose = fit.given.pose;
                let standing = outline.standing_on(pose, &pads).unwrap_or(0.) * 100.;
                let turned = outline.turned(pose, &pads);
                let turned = turned.map(|pose| format!(" | turned: {:?}", pose.rotation_deg));
                // Whether a wrong direction would be found.
                let wrong = [90., 180., 270.].map(|turn| {
                    let mut wrong = pose;
                    wrong.rotation_deg[2] += turn;
                    outline.turned(wrong, &pads).is_some()
                });
                let found = wrong.iter().filter(|found| **found).count();
                println!(
                    "{name}: {}, {standing:.0}% of the leads on pads, {found} of 3 wrong turns seen{better}{}",
                    show(fit.given),
                    turned.unwrap_or_default()
                );
            }
        }
    }
    Ok(())
}
