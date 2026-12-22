//! Port of libs/librepcb/core/project/projectlibrary.{h,cpp}.
//!
//! The project library holds project-local copies of the library elements
//! used by the project, each in `library/<sym|pkg|cmp|dev>/<uuid>/` of the
//! project directory. Elements are the [`library`](crate::library) types
//! and own their [`TransactionalDirectory`] like upstream.
//!
//! Differences to upstream: elements are stored by value in UUID ordered
//! maps (upstream `QHash<Uuid, T*>`, order irrelevant); adding and
//! removing go through [`Project`](super::Project) so that they are
//! journaled.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::error::{EntityKind, Error, Result};
use super::mutation::{
    FootprintApertures, PadApertures, SymbolArtwork, SymbolGeometry, SymbolPinGeometry,
};
use crate::fileio::TransactionalDirectory;
use crate::library::LibraryBaseElement;
use crate::library::cmp::Component;
use crate::library::dev::Device;
use crate::library::pkg::Package;
use crate::library::sym::Symbol;
use crate::types::{MaskConfig, Point, Uuid};

/// Kind of a library element in the project library.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum LibraryElementKind {
    /// A symbol (`library/sym/`).
    Symbol,
    /// A package (`library/pkg/`).
    Package,
    /// A component (`library/cmp/`).
    Component,
    /// A device (`library/dev/`).
    Device,
}

impl LibraryElementKind {
    /// The subdirectory of `library/`, e.g. `"sym"`.
    pub fn directory_name(self) -> &'static str {
        match self {
            Self::Symbol => Symbol::SHORT_ELEMENT_NAME,
            Self::Package => Package::SHORT_ELEMENT_NAME,
            Self::Component => Component::SHORT_ELEMENT_NAME,
            Self::Device => Device::SHORT_ELEMENT_NAME,
        }
    }
}

/// The project-local library elements.
#[derive(Debug)]
pub struct ProjectLibrary {
    directory: TransactionalDirectory,
    symbols: BTreeMap<Uuid, Symbol>,
    packages: BTreeMap<Uuid, Package>,
    components: BTreeMap<Uuid, Component>,
    devices: BTreeMap<Uuid, Device>,
}

static_assertions::assert_impl_all!(ProjectLibrary: Send, Sync);

impl ProjectLibrary {
    /// Creates an empty library in `directory` (the `library/` directory of
    /// the project).
    pub(crate) fn new(directory: TransactionalDirectory) -> Self {
        Self {
            directory,
            symbols: BTreeMap::new(),
            packages: BTreeMap::new(),
            components: BTreeMap::new(),
            devices: BTreeMap::new(),
        }
    }

    /// Returns the `library/` directory.
    pub fn directory(&self) -> &TransactionalDirectory {
        &self.directory
    }

    pub(crate) fn directory_mut(&mut self) -> &mut TransactionalDirectory {
        &mut self.directory
    }

    /// Returns all symbols.
    pub fn symbols(&self) -> &BTreeMap<Uuid, Symbol> {
        &self.symbols
    }

    /// Returns all packages.
    pub fn packages(&self) -> &BTreeMap<Uuid, Package> {
        &self.packages
    }

    /// Returns all components.
    pub fn components(&self) -> &BTreeMap<Uuid, Component> {
        &self.components
    }

    /// Returns all devices.
    pub fn devices(&self) -> &BTreeMap<Uuid, Device> {
        &self.devices
    }

    /// Returns the symbol with the given UUID.
    pub fn symbol(&self, uuid: &Uuid) -> Option<&Symbol> {
        self.symbols.get(uuid)
    }

    /// Returns the package with the given UUID.
    pub fn package(&self, uuid: &Uuid) -> Option<&Package> {
        self.packages.get(uuid)
    }

    /// Returns the component with the given UUID.
    pub fn component(&self, uuid: &Uuid) -> Option<&Component> {
        self.components.get(uuid)
    }

    /// Returns the device with the given UUID.
    pub fn device(&self, uuid: &Uuid) -> Option<&Device> {
        self.devices.get(uuid)
    }

    /// Returns all devices of a component (upstream
    /// `getDevicesOfComponent()`).
    pub fn devices_of_component(&self, component: &Uuid) -> Vec<&Device> {
        self.devices
            .values()
            .filter(|d| d.component_uuid() == *component)
            .collect()
    }

    /// Whether an element with the given kind and UUID exists.
    pub fn contains(&self, kind: LibraryElementKind, uuid: &Uuid) -> bool {
        match kind {
            LibraryElementKind::Symbol => self.symbols.contains_key(uuid),
            LibraryElementKind::Package => self.packages.contains_key(uuid),
            LibraryElementKind::Component => self.components.contains_key(uuid),
            LibraryElementKind::Device => self.devices.contains_key(uuid),
        }
    }

    pub(crate) fn add_symbol(&mut self, symbol: Symbol) -> Result<()> {
        add_element(&mut self.directory, &mut self.symbols, symbol)
    }

    pub(crate) fn set_symbol_artwork(
        &mut self,
        artwork: SymbolArtwork,
    ) -> Result<(SymbolArtwork, bool)> {
        let SymbolArtwork {
            symbol: uuid,
            polygons,
            pin_name_positions,
        } = artwork;
        let symbol = self
            .symbols
            .get_mut(&uuid)
            .ok_or(Error::MissingLibrarySymbol(uuid))?;
        let mut previous_positions = BTreeMap::new();
        for (&pin, &position) in &pin_name_positions {
            let previous = symbol.pins().required_by_uuid(&pin)?.name_position();
            if previous != position {
                previous_positions.insert(pin, previous);
            }
        }
        let changed = symbol.polygons() != &polygons || !previous_positions.is_empty();
        let mut previous = SymbolArtwork {
            symbol: uuid,
            polygons,
            pin_name_positions: previous_positions,
        };
        if changed {
            let fs = Arc::clone(symbol.directory().file_system());
            let overlay = fs.snapshot_overlay();
            std::mem::swap(symbol.polygons_mut(), &mut previous.polygons);
            set_pin_name_positions(symbol, &pin_name_positions);
            if let Err(error) = symbol.save() {
                *symbol.polygons_mut() = previous.polygons;
                set_pin_name_positions(symbol, &previous.pin_name_positions);
                fs.restore_overlay(overlay);
                return Err(error.into());
            }
        }
        Ok((previous, changed))
    }

    /// Applies `geometry` and returns the previous one.
    pub(crate) fn set_symbol_geometry(
        &mut self,
        geometry: SymbolGeometry,
    ) -> Result<SymbolGeometry> {
        let symbol = self
            .symbols
            .get_mut(&geometry.symbol)
            .ok_or(Error::MissingLibrarySymbol(geometry.symbol))?;
        for pin in geometry.pins.keys() {
            symbol.pins().required_by_uuid(pin)?;
        }
        let fs = Arc::clone(symbol.directory().file_system());
        let overlay = fs.snapshot_overlay();
        let previous = swap_symbol_geometry(symbol, geometry);
        if let Err(error) = symbol.save() {
            swap_symbol_geometry(symbol, previous);
            fs.restore_overlay(overlay);
            return Err(error.into());
        }
        Ok(previous)
    }

    pub(crate) fn add_package(&mut self, package: Package) -> Result<()> {
        add_element(&mut self.directory, &mut self.packages, package)
    }

    pub(crate) fn set_pad_apertures(
        &mut self,
        patch: FootprintApertures,
    ) -> Result<FootprintApertures> {
        let package = self
            .packages
            .get_mut(&patch.package)
            .ok_or(Error::MissingLibraryPackage(patch.package))?;
        let fp = package.footprints().required_by_uuid(&patch.footprint)?;
        let mut inverse = FootprintApertures {
            package: patch.package,
            footprint: patch.footprint,
            pads: BTreeMap::new(),
        };
        // Check every reference before staging anything. Check both directions
        // so an incoming malformed offset cannot break an undo or an export.
        for (&id, edit) in &patch.pads {
            let pad = fp.pads().required_by_uuid(&id)?.pad();
            let previous = |requested: Option<MaskConfig>, current: MaskConfig, sign: i128| {
                let Some(next) = requested.filter(|v| *v != current) else {
                    return Ok(None);
                };
                for config in [current, next] {
                    if let MaskConfig::Manual(offset) = config {
                        let delta = sign * 2 * i128::from(offset.to_nm());
                        for size in [pad.width(), pad.height()] {
                            if !(1..=i128::from(i64::MAX))
                                .contains(&(i128::from(size.to_nm()) + delta))
                            {
                                return Err(Error::InvalidPadAperture(id));
                            }
                        }
                    }
                }
                Ok(Some(current))
            };
            let stop_mask = previous(edit.stop_mask, pad.stop_mask_config(), 1)?;
            let solder_paste = previous(edit.solder_paste, pad.solder_paste_config(), -1)?;
            if stop_mask.is_some() || solder_paste.is_some() {
                inverse.pads.insert(
                    id,
                    PadApertures {
                        stop_mask,
                        solder_paste,
                    },
                );
            }
        }
        if !inverse.pads.is_empty() {
            let fs = Arc::clone(package.directory().file_system());
            let overlay = fs.snapshot_overlay();
            apply_pad_apertures(package, &patch);
            if let Err(error) = package.save() {
                apply_pad_apertures(package, &inverse);
                fs.restore_overlay(overlay);
                return Err(error.into());
            }
        }
        Ok(inverse)
    }

    pub(crate) fn add_component(&mut self, component: Component) -> Result<()> {
        add_element(&mut self.directory, &mut self.components, component)
    }

    pub(crate) fn add_device(&mut self, device: Device) -> Result<()> {
        add_element(&mut self.directory, &mut self.devices, device)
    }

    pub(crate) fn remove_symbol(&mut self, uuid: &Uuid) -> Result<Symbol> {
        remove_element(&mut self.symbols, uuid)
    }

    pub(crate) fn remove_package(&mut self, uuid: &Uuid) -> Result<Package> {
        remove_element(&mut self.packages, uuid)
    }

    pub(crate) fn remove_component(&mut self, uuid: &Uuid) -> Result<Component> {
        remove_element(&mut self.components, uuid)
    }

    pub(crate) fn remove_device(&mut self, uuid: &Uuid) -> Result<Device> {
        remove_element(&mut self.devices, uuid)
    }
}

fn apply_pad_apertures(package: &mut Package, patch: &FootprintApertures) {
    // Both UUIDs were validated before editing. Setters never change either list.
    let fp = package
        .footprints_mut()
        .by_uuid_mut(&patch.footprint)
        .expect("validated footprint");
    for (id, edit) in &patch.pads {
        let pad = fp
            .pads_mut()
            .by_uuid_mut(id)
            .expect("validated pad")
            .pad_mut();
        if let Some(config) = edit.stop_mask {
            pad.set_stop_mask_config(config);
        }
        if let Some(config) = edit.solder_paste {
            pad.set_solder_paste_config(config);
        }
    }
}

fn swap_symbol_geometry(symbol: &mut Symbol, geometry: SymbolGeometry) -> SymbolGeometry {
    let mut previous = SymbolGeometry {
        symbol: geometry.symbol,
        pins: BTreeMap::new(),
        polygons: std::mem::replace(symbol.polygons_mut(), geometry.polygons),
        circles: std::mem::replace(symbol.circles_mut(), geometry.circles),
    };
    for pin in symbol.pins_mut().iter_mut() {
        let Some(next) = geometry.pins.get(&pin.uuid()) else {
            continue;
        };
        previous.pins.insert(
            pin.uuid(),
            SymbolPinGeometry {
                position: pin.position(),
                rotation: pin.rotation(),
                length: pin.length(),
                name_position: pin.name_position(),
                name_rotation: pin.name_rotation(),
                name_alignment: pin.name_alignment(),
            },
        );
        pin.set_position(next.position);
        pin.set_rotation(next.rotation);
        pin.set_length(next.length);
        pin.set_name_position(next.name_position);
        pin.set_name_rotation(next.name_rotation);
        pin.set_name_alignment(next.name_alignment);
    }
    previous
}

fn set_pin_name_positions(symbol: &mut Symbol, positions: &BTreeMap<Uuid, Point>) {
    for pin in symbol.pins_mut().iter_mut() {
        if let Some(position) = positions.get(&pin.uuid()) {
            pin.set_name_position(*position);
        }
    }
}

/// Adds `element` (upstream `addElement()`): elements from another file
/// system are copied into `library/<short name>/<uuid>/`, elements already
/// in the project's file system are saved in place.
fn add_element<E: LibraryBaseElement>(
    directory: &mut TransactionalDirectory,
    map: &mut BTreeMap<Uuid, E>,
    mut element: E,
) -> Result<()> {
    let uuid = element.metadata().uuid();
    if map.contains_key(&uuid) {
        return Err(Error::DuplicateLibraryElement(uuid));
    }
    let fs = Arc::clone(directory.file_system());
    let overlay = fs.snapshot_overlay();
    let result = if Arc::ptr_eq(element.directory().file_system(), &fs) {
        element.save()
    } else {
        let mut dir = directory.subdir(E::SHORT_ELEMENT_NAME);
        element.save_into_parent_directory(&mut dir)
    };
    if let Err(error) = result {
        fs.restore_overlay(overlay);
        return Err(error.into());
    }
    map.insert(uuid, element);
    Ok(())
}

/// Removes the element (upstream `removeElement()`): its files are moved
/// into a temporary file system so that the returned element stays
/// intact (and can be added again).
fn remove_element<E: LibraryBaseElement>(map: &mut BTreeMap<Uuid, E>, uuid: &Uuid) -> Result<E> {
    let element = map.get_mut(uuid).ok_or(Error::NotFound {
        kind: EntityKind::LibraryElement,
        uuid: *uuid,
    })?;
    let mut tmp = TransactionalDirectory::new_temporary()?;
    let fs = Arc::clone(element.directory().file_system());
    let overlay = fs.snapshot_overlay();
    let path = element.directory().path().to_owned();
    if let Err(error) = element.move_into_parent_directory(&mut tmp) {
        *element.directory_mut() = TransactionalDirectory::new(Arc::clone(&fs), &path);
        fs.restore_overlay(overlay);
        return Err(error.into());
    }
    Ok(map.remove(uuid).expect("element was found above"))
}
