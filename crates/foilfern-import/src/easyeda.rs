//! Native EasyEDA supplier-part conversion (no LibrePCB upstream counterpart).
//!
//! Existing Rust converters were inspected before this adapter was introduced:
//! easyeda2kicad-rs 1.1.2 snaps symbol coordinates, recenters footprints, invents
//! pin-1 graphics and omits some primitives. Those transformations are unsuitable
//! for a faithful source import. This adapter retains source geometry and uses
//! svgtypes/kurbo for SVG paths and the existing KiCad-to-native converter for
//! native library objects, rather than duplicating its mapping/serialization.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use foilfern_core::attribute::{Attribute, AttributeKey, AttributeList, AttributeType};
use foilfern_core::fileio::{
    FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem,
};
use foilfern_core::library::LibraryBaseElement;
use foilfern_core::library::{
    cmp::{CmpSigPinDisplayType, Component},
    dev::{Device, Part},
    pkg::Package,
    sym::Symbol,
};
use foilfern_core::serialization::{Mode, SExpression};
use foilfern_core::types::{Length, Point, SimpleString};
use foilfern_core::utils::message_logger::{LogLevel, MessageLogger};
use serde_json::Value;

use crate::UuidGenerator;
use crate::kicad::types::{KiCadFootprint, KiCadSymbol};
use crate::kicad::{KiCadLibraryConverter, KiCadLibraryConverterSettings, NoImportedElements};

mod model;
mod shapes;
pub use model::{ModelReference, model_reference};

/// Invalid or unsupported source; conversion never substitutes zero geometry.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// STEP parsing/geometry validation failed.
    #[error(transparent)]
    Cad(#[from] foilfern_step::Error),
    /// Incomplete, non-finite or unsupported source geometry/mapping.
    #[error("EasyEDA import: {0}")]
    Source(String),
    /// Invalid generated intermediate structure.
    #[error(transparent)]
    Parse(#[from] foilfern_core::serialization::Error),
    /// Native conversion error.
    #[error(transparent)]
    Convert(#[from] crate::kicad::Error),
    /// Native library/file error.
    #[error(transparent)]
    Library(#[from] foilfern_core::library::Error),
    /// Native type validation error.
    #[error(transparent)]
    Type(#[from] foilfern_core::types::Error),
    /// Filesystem error.
    #[error(transparent)]
    File(#[from] foilfern_core::fileio::Error),
    /// Source serialization error.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Result of a synchronous conversion, ready for review or atomic installation.
#[derive(Debug)]
pub struct NativePart {
    /// Native schematic symbol.
    pub symbol: Symbol,
    /// Native circuit component with its pin mapping.
    pub component: Component,
    /// Native footprint package.
    pub package: Package,
    /// Native device with exact manufacturer/supplier part information.
    pub device: Device,
    /// Explicitly omitted non-electrical source artwork or conversion messages.
    pub warnings: Vec<String>,
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Error::Source(format!("Missing text field {key:?}.")))
}

fn quote(value: &str) -> Result<String, Error> {
    Ok(SExpression::string(value)
        .to_string_with_mode(Mode::Permissive)?
        .trim_end()
        .to_owned())
}

fn stable_uuids(lcsc: &str) -> UuidGenerator {
    UuidGenerator::stable(format!("FoilfernEasyEDA/v1/{lcsc}/"))
}

/// Converts a validated provider result (the response's result object).
/// `sha256` is the original source snapshot hash, not a hash of normalized JSON.
/// No workspace or project is modified by this function.
pub fn convert(raw: &Value, lcsc: &str, sha256: &str) -> Result<NativePart, Error> {
    if lcsc.len() < 2
        || !lcsc.starts_with('C')
        || !lcsc[1..].bytes().all(|b| b.is_ascii_digit())
        || sha256.len() != 64
        || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::Source("Invalid source identity/hash.".into()));
    }
    let parameters = &raw["dataStr"]["head"]["c_para"];
    if text(parameters, "Supplier Part")? != lcsc {
        return Err(Error::Source(
            "Supplier part does not match the source identity.".into(),
        ));
    }
    let mpn = text(parameters, "Manufacturer Part")?;
    let manufacturer = parameters["Manufacturer"].as_str().unwrap_or_default();
    let name = format!("{lcsc}_{mpn}");
    let log = MessageLogger::new();
    let mut warnings = Vec::new();
    let shapes::Output {
        symbol_text,
        copper_shapes,
        footprint_text,
        pin_numbers,
        pad_numbers,
        labels,
        mut hidden_names,
    } = shapes::convert(raw, &name, lcsc, &mut warnings)?;
    if pin_numbers.is_empty() || pin_numbers != pad_numbers {
        return Err(Error::Source(format!(
            "Pin/pad mapping is incomplete: symbol-only {:?}; footprint-only {:?}.",
            pin_numbers.difference(&pad_numbers).collect::<Vec<_>>(),
            pad_numbers.difference(&pin_numbers).collect::<Vec<_>>()
        )));
    }
    let symbol_node = SExpression::parse(symbol_text.as_bytes(), None, Mode::Permissive)?;
    let footprint_node = SExpression::parse(footprint_text.as_bytes(), None, Mode::Permissive)?;
    let ki_symbol = KiCadSymbol::parse(&symbol_node, &log)?;
    let ki_footprint = KiCadFootprint::parse(&footprint_node, &log)?;
    let settings = KiCadLibraryConverterSettings {
        uuids: stable_uuids(lcsc),
        author: "EasyEDA Import".into(),
        created: raw["updateTime"]
            .as_i64()
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
        keywords: format!("easyeda,lcsc,{lcsc},{mpn}"),
        ..Default::default()
    };
    let mut converter = KiCadLibraryConverter::new(&NoImportedElements, settings);
    let source_path = FilePath::new(
        std::env::current_dir()
            .map_err(|e| Error::Source(e.to_string()))?
            .join("EasyEDA"),
    )
    .ok_or_else(|| Error::Source("Invalid source context path.".into()))?;
    let key = |kind| format!("FoilfernEasyEDA::{lcsc}::{kind}");
    let mut package = converter.create_package(
        &source_path,
        &ki_footprint,
        &key("package"),
        &BTreeMap::new(),
        &log,
    )?;
    if copper_shapes.iter().any(Option::is_some) {
        let fp = package
            .footprints_mut()
            .iter_mut()
            .next()
            .ok_or_else(|| Error::Source("Missing footprint for polygon pads.".into()))?;
        if fp.pads().len() != copper_shapes.len() {
            return Err(Error::Source(
                "Physical pad assignments changed during conversion.".into(),
            ));
        }
        for (pad, shape) in fp.pads_mut().iter_mut().zip(copper_shapes) {
            if let Some(outline) = shape {
                pad.pad_mut()
                    .set_shape(foilfern_core::geometry::PadShape::Custom);
                pad.pad_mut().set_custom_shape_outline(outline);
            }
        }
    }
    let [gate] = ki_symbol.gates.as_slice() else {
        return Err(Error::Source("Expected one source symbol unit.".into()));
    };
    let mut symbol =
        converter.create_symbol(&source_path, &ki_symbol, gate, &key("symbol"), &log)?;
    // EasyEDA's fetched library symbols often omit instance reference/value
    // positions. Place our generated native fields above the actual geometry,
    // rather than leaving both placeholders on top of each other at the origin.
    let mut positions = symbol
        .pins()
        .iter()
        .map(|p| p.position())
        .collect::<Vec<_>>();
    positions.extend(
        symbol
            .polygons()
            .iter()
            .flat_map(|p| p.path().vertices().iter().map(|v| v.pos)),
    );
    positions.extend(
        symbol
            .circles()
            .iter()
            .map(|c| Point::new(c.center().x, c.center().y + *c.diameter() / 2)),
    );
    for label in labels {
        let at = label.position();
        positions.push(Point::new(at.x, at.y + *label.height()));
        symbol.texts_mut().push(label);
    }
    let top = positions
        .iter()
        .map(|p| p.y)
        .max()
        .unwrap_or(Length::new(0));
    let left = positions
        .iter()
        .map(|p| p.x)
        .min()
        .unwrap_or(Length::new(0));
    let right = positions
        .iter()
        .map(|p| p.x)
        .max()
        .unwrap_or(Length::new(0));
    let center = left + (right - left) / 2;
    for text in symbol.texts_mut().iter_mut() {
        let offset = match text.text().as_str() {
            "{{NAME}}" => 3_810_000,
            "{{VALUE}}" => 1_905_000,
            _ => continue,
        };
        text.set_position(Point::new(center, top + Length::new(offset)));
    }
    let mut component = converter.create_component(
        &source_path,
        &ki_symbol,
        &ki_symbol.gates,
        &key("component"),
        &[key("symbol")],
        &log,
    )?;
    // The intermediate power_in token represents EasyEDA's directionless Power
    // category. Retain the original Standard-format codes, not synthetic KiCad
    // semantics (https://docs.easyeda.com/en/DocumentFormat/2-EasyEDA-Schematic-File-Format/).
    if let Some(mut metadata) =
        foilfern_core::library::electrical_metadata::ElectricalMetadata::read(&component)
            .map_err(|e| Error::Source(e.to_string()))?
    {
        metadata.source_format = "easyeda_std".into();
        metadata.source_sha256 = Some(sha256.to_owned());
        for pin in &mut metadata.pins {
            // A vendor drawing may put arbitrary text next to a hidden pin name.
            // Keep the name and connectivity from P, never infer them from T.
            if hidden_names.remove(&pin.number) {
                let item = component
                    .symbol_variants_mut()
                    .iter_mut()
                    .find_map(|v| v.symbol_items_mut().by_uuid_mut(&pin.gate))
                    .and_then(|gate| gate.pin_signal_map_mut().by_uuid_mut(&pin.pin))
                    .ok_or_else(|| {
                        Error::Source(format!(
                            "No native mapping for hidden pin name {}.",
                            pin.number
                        ))
                    })?;
                item.set_display_type(CmpSigPinDisplayType::None);
                warnings.push(format!(
                    "Source hides the name {:?} on pin {}. Check its electrical function against the datasheet before use.",
                    pin.name, pin.number
                ));
            }
            pin.source_type = match pin.source_type.as_str() {
                "unspecified" => "0",
                "input" => "1",
                "output" => "2",
                "bidirectional" => "3",
                "power_in" => {
                    pin.mapping = foilfern_core::library::electrical_metadata::RoleMapping::Exact;
                    "4"
                }
                _ => {
                    return Err(Error::Source(
                        "Unexpected intermediate electrical pin type.".into(),
                    ));
                }
            }
            .into();
        }
        metadata
            .write(&mut component)
            .map_err(|e| Error::Source(e.to_string()))?;
        let summary = foilfern_core::library::electrical_metadata::review(&component).summary;
        if summary.has_gaps {
            warnings.push(format!("Electrical source metadata is incomplete: {} unspecified pin types, {} reduced/unsupported mappings. Native passive fallback roles do not verify pin intent. No datasheet-required connections were inferred.",summary.unspecified_pins,summary.approximated_pins+summary.unsupported_pins));
        }
    }
    if !hidden_names.is_empty() {
        return Err(Error::Source(format!(
            "Unresolved hidden pin names: {hidden_names:?}."
        )));
    }
    let mut device = converter.create_device(
        &source_path,
        &ki_symbol,
        &ki_symbol.gates,
        &key("device"),
        &key("component"),
        &key("package"),
        &log,
    )?;
    if device
        .pad_signal_map()
        .iter()
        .any(|pad| pad.signal_uuid().is_none())
    {
        return Err(Error::Source(
            "Native conversion lost a pad-to-signal mapping.".into(),
        ));
    }
    let mut attributes = AttributeList::new();
    for (name, value) in [("LCSC", lcsc), ("SOURCE_SHA256", sha256)] {
        attributes.push(
            Attribute::new(AttributeKey::new(name)?, AttributeType::String, value, None)
                .map_err(|e| Error::Source(e.to_string()))?,
        );
    }
    device.parts_mut().push(Part::new(
        SimpleString::new(mpn)?,
        SimpleString::new(manufacturer)?,
        attributes,
    ));
    device
        .directory_mut()
        .write("easyeda-source.json", &serde_json::to_vec(raw)?)?;
    for message in log.messages() {
        if message.level == LogLevel::Critical {
            return Err(Error::Source(message.message));
        }
        if message.level == LogLevel::Warning {
            warnings.push(message.message);
        }
    }
    Ok(NativePart {
        symbol,
        component,
        package,
        device,
        warnings,
    })
}

impl NativePart {
    /// Writes all four objects through one native filesystem transaction.
    /// Existing element directories are refused to preserve manual edits.
    pub fn install(&mut self, library: &FilePath) -> Result<(), Error> {
        self.install_with_library(library, None)
    }

    /// Optionally creates the containing library in the same transaction as
    /// the four elements. A supplied library never replaces existing metadata.
    pub fn install_with_library(
        &mut self,
        library: &FilePath,
        create: Option<foilfern_core::library::Library>,
    ) -> Result<(), Error> {
        let fs = Arc::new(TransactionalFileSystem::open_rw(library)?);
        let mut directory = TransactionalDirectory::new(Arc::clone(&fs), "");
        self.stage(&mut directory, create)?;
        fs.save()?;
        Ok(())
    }

    /// Stage the native elements in a caller-owned transaction so related
    /// categories can be committed atomically with the part.
    pub fn stage(
        &mut self,
        directory: &mut TransactionalDirectory,
        mut create: Option<foilfern_core::library::Library>,
    ) -> Result<(), Error> {
        if let Some(new) = create.as_mut() {
            // open_rw acquired this transaction's lock before inspecting the
            // root; every other file/directory still means user-owned data.
            if directory.files("").iter().any(|name| name != ".lock")
                || !directory.dirs("").is_empty()
            {
                return Err(Error::Source(
                    "Refusing to replace a nonempty library directory.".into(),
                ));
            }
            new.save_to(directory)?;
        }
        let identities = [
            ("sym", self.symbol.metadata().uuid()),
            ("cmp", self.component.metadata().uuid()),
            ("pkg", self.package.metadata().uuid()),
            ("dev", self.device.metadata().uuid()),
        ];
        for (kind, uuid) in identities {
            if !directory
                .dirs(kind)
                .iter()
                .all(|name| name != &uuid.to_string())
            {
                return Err(Error::Source(format!(
                    "Refusing to overwrite existing {kind}/{uuid}."
                )));
            }
        }
        self.symbol
            .save_to(&mut directory.subdir(&format!("sym/{}", self.symbol.metadata().uuid())))?;
        self.component
            .save_to(&mut directory.subdir(&format!("cmp/{}", self.component.metadata().uuid())))?;
        self.package
            .save_to(&mut directory.subdir(&format!("pkg/{}", self.package.metadata().uuid())))?;
        self.device
            .save_to(&mut directory.subdir(&format!("dev/{}", self.device.metadata().uuid())))?;
        Ok(())
    }
}
