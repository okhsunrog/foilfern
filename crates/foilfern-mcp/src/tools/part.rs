//! Exact supplier part acquisition, outside the session lock until installation.

use std::sync::Arc;

use foilfern_core::fileio::{
    FilePath, FileSystem, TransactionalDirectory, TransactionalFileSystem,
};
use foilfern_core::library::dev::Device;
use foilfern_core::library::pkg::Package;
use foilfern_core::library::{BaseMetadata, Library, LibraryBaseElement};
use foilfern_core::types::{ElementName, Uuid};
use foilfern_core::workspace::ElementKind;
use foilfern_import::easyeda::{self, NativePart};
use foilfern_network::part_source::{CachePolicy, EasyEdaProvider, MpnQuery, PartSource};
use foilfern_network::{ClientInfo, NetworkAccessManager};
use foilfern_step::ModelFit;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::library;
use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::session::Session;

pub mod batch;
pub mod create;
mod model;
mod preview;

/// Supplier snapshot selection.
#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PartCache {
    /// Reuse verified snapshots; fetch missing data.
    #[default]
    PreferCache,
    /// Use verified snapshots only, without HTTP.
    Offline,
    /// Fetch new snapshots, keeping old versions. Existing native elements are
    /// never overwritten; a changed source requires a separate review.
    Refresh,
}

impl From<PartCache> for CachePolicy {
    fn from(value: PartCache) -> Self {
        match value {
            PartCache::PreferCache => Self::PreferCache,
            PartCache::Offline => Self::Offline,
            PartCache::Refresh => Self::Refresh,
        }
    }
}

/// Arguments of `part_import`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PartImportArgs {
    /// Exact supplier ID, for example C8734. Imports symbol, pin mapping,
    /// footprint, MPN/manufacturer/LCSC and the referenced STEP when available.
    #[serde(default)]
    pub lcsc: Option<String>,
    /// Exact manufacturer part number, instead of lcsc. Zero, ambiguous or
    /// possibly truncated index results fail; the CAD source MPN is rechecked.
    #[serde(default)]
    pub mpn: Option<String>,
    /// Manufacturer of the mpn, e.g. "ST". Several makers often sell one
    /// part number; a refused lookup lists them.
    #[serde(default)]
    pub manufacturer: Option<String>,
    /// Source/model cache policy (default prefer_cache).
    #[serde(default)]
    pub cache: PartCache,
    /// Refuse installation unless a referenced STEP model validates.
    #[serde(default)]
    pub require_model: bool,
    /// Render the converted symbol/footprint and report mappings without
    /// installing native elements. Verified source/model caches are retained.
    #[serde(default)]
    pub dry_run: bool,
    /// Require the exact source snapshot inspected in a preceding dry run.
    #[serde(default)]
    pub expected_source_sha256: Option<String>,
    /// Require the exact STEP asset inspected in a preceding dry run.
    /// Implies require_model; missing/invalid assets cannot become partial.
    #[serde(default)]
    pub expected_model_sha256: Option<String>,
}

/// Snapshot of the workspace paths before downloading.
#[derive(Debug, Clone)]
pub struct ImportTarget {
    data: FilePath,
    library: FilePath,
    cache: FilePath,
}

/// Converted acquisition, not yet installed.
#[derive(Debug)]
pub struct AcquiredPart {
    source: PartSource,
    native: NativePart,
    model_fit: Option<ModelFit>,
    require_model: bool,
    preview: Option<ToolOutput>,
}

/// Captures paths without holding the session during HTTP or CAD conversion.
pub fn target(session: &Session) -> ToolResult<ImportTarget> {
    let ws = session.workspace()?;
    Ok(ImportTarget {
        data: ws.data_path().clone(),
        library: ws.local_libraries_path().path_to("SupplierParts.lplib"),
        cache: ws.data_path().path_to("cache/supplier-parts"),
    })
}

/// Official provider using the same client identity as library downloads.
pub fn provider() -> ToolResult<EasyEdaProvider> {
    let manager = NetworkAccessManager::new(ClientInfo {
        app_version: env!("CARGO_PKG_VERSION").into(),
        git_revision: String::new(),
        file_format_version: foilfern_core::application::file_format_version(),
        locale: "en_US".into(),
    })?;
    EasyEdaProvider::new(manager).map_err(source_error)
}

fn source_error(error: foilfern_network::part_source::Error) -> ToolError {
    use foilfern_network::part_source::Error;
    let mut retry_after_seconds = None;
    let kind = match &error {
        Error::RateLimited {
            retry_after_seconds: seconds,
            ..
        } => {
            retry_after_seconds = Some(*seconds);
            ErrorKind::RateLimited
        }
        Error::Denied {
            retry_after_seconds: seconds,
        } => {
            retry_after_seconds = Some(*seconds);
            ErrorKind::Network
        }
        Error::Invalid(_) | Error::Json(_) => ErrorKind::InvalidArgument,
        Error::Offline(_) | Error::NoMatch(_) => ErrorKind::NotFound,
        Error::Ambiguous { .. } => ErrorKind::Conflict,
        Error::Cancelled => ErrorKind::Cancelled,
        Error::Io(_) | Error::File(_) => ErrorKind::Io,
        Error::Worker(_) => ErrorKind::Internal,
        Error::Http(e) if e.status().is_some_and(|s| s.as_u16() == 403) => {
            return ToolError::new(
                ErrorKind::Network,
                format!(
                    "The supplier denied access (HTTP 403) without a retry hint. Check access before retrying. {error}"
                ),
            );
        }
        Error::Http(_) => ErrorKind::Network,
    };
    let mut out = ToolError::new(kind, error.to_string());
    out.retry_after_seconds = retry_after_seconds;
    out
}

/// Downloads outside the session lock. The provider parameter permits local
/// HTTP tests without changing production endpoints or process environment.
pub async fn acquire(
    target: &ImportTarget,
    args: PartImportArgs,
    provider: EasyEdaProvider,
) -> ToolResult<AcquiredPart> {
    for hash in [&args.expected_source_sha256, &args.expected_model_sha256]
        .into_iter()
        .flatten()
    {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ToolError::invalid(
                "Expected hashes must contain 64 hexadecimal digits.",
            ));
        }
    }

    let source = match (&args.lcsc, &args.mpn) {
        (Some(lcsc), None) => {
            provider
                .acquire(
                    lcsc,
                    target.cache.as_path(),
                    args.cache.into(),
                    Default::default(),
                )
                .await
        }
        (None, Some(mpn)) => {
            provider
                .acquire_mpn(
                    MpnQuery {
                        mpn,
                        manufacturer: args.manufacturer.as_deref(),
                    },
                    target.cache.as_path(),
                    args.cache.into(),
                    Default::default(),
                )
                .await
        }
        _ => return Err(ToolError::invalid("Pass exactly one of lcsc or mpn.")),
    }
    .map_err(source_error)?;
    convert_source(target, args, provider, source).await
}

async fn convert_source(
    target: &ImportTarget,
    args: PartImportArgs,
    provider: EasyEdaProvider,
    source: PartSource,
) -> ToolResult<AcquiredPart> {
    let require_model = args.require_model || args.expected_model_sha256.is_some();
    if args
        .expected_source_sha256
        .as_ref()
        .is_some_and(|hash| !hash.eq_ignore_ascii_case(&source.sha256))
    {
        return Err(ToolError::new(
            ErrorKind::Conflict,
            "Supplier source changed since preview; inspect the new snapshot before installation.",
        ));
    }
    let reference =
        easyeda::model_reference(&source.raw).map_err(|e| ToolError::invalid(e.to_string()))?;
    let mut warnings = Vec::new();
    let asset = if let Some(reference) = &reference {
        match provider
            .step_asset(
                &reference.provider_uuid,
                target.cache.as_path(),
                args.cache.into(),
                Default::default(),
            )
            .await
        {
            Ok(asset) => Some(asset),
            Err(error) if !require_model => {
                warnings.push(format!("STEP asset unavailable: {error}"));
                None
            }
            Err(error) => return Err(source_error(error)),
        }
    } else if require_model {
        return Err(ToolError::not_found(
            "The supplier source has no STEP model reference.",
        ));
    } else {
        None
    };
    if args.expected_model_sha256.as_ref().is_some_and(|hash| {
        asset
            .as_ref()
            .is_none_or(|asset| !hash.eq_ignore_ascii_case(&asset.sha256))
    }) {
        return Err(ToolError::new(
            ErrorKind::Conflict,
            "Supplier STEP asset changed since preview; inspect it before installation.",
        ));
    }
    tokio::task::spawn_blocking(move || {
        let mut native = easyeda::convert(&source.raw, &source.lcsc, &source.sha256)
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        let mut model_fit = None;
        if let (Some(reference), Some(asset)) = (reference, asset) {
            let file = FilePath::new(&asset.file)
                .ok_or_else(|| ToolError::invalid("Invalid STEP cache path."))?;
            match native.attach_step(&source.lcsc, &reference, &file, &asset.sha256) {
                Ok(fit) => model_fit = fit,
                Err(error) if require_model => return Err(ToolError::invalid(error.to_string())),
                Err(error) => warnings.push(format!("STEP attachment failed: {error}")),
            }
        }
        native.warnings.extend(warnings);
        let preview = if args.dry_run {
            let device = json!(native.device.metadata().uuid());
            let (placement, warning) =
                model::describe(&native.package, model_fit.as_ref(), device)?;
            let mut preview = preview::render(&source, &native)?;
            preview.result["model"]["placement"] = placement;
            Some(preview.warnings(warning))
        } else {
            None
        };
        Ok(AcquiredPart {
            source,
            native,
            model_fit,
            require_model,
            preview,
        })
    })
    .await
    .map_err(|e| ToolError::internal(e.to_string()))?
}

/// Atomically installs a native library/device and returns ready-to-use details.
/// Replays retain manual edits; changed sources never overwrite native elements.
pub fn finish(
    session: &Session,
    target: ImportTarget,
    mut acquired: AcquiredPart,
) -> ToolResult<ToolOutput> {
    let ws = session.workspace()?;
    if ws.data_path() != &target.data {
        return Err(ToolError::new(
            ErrorKind::Conflict,
            "Workspace changed during acquisition.",
        ));
    }
    if let Some(preview) = acquired.preview {
        return Ok(preview);
    }
    library::rescan(ws)?;
    let generated = format!("FoilfernEasyEDA::{}::device", acquired.source.lcsc);
    let existing = ws.library_db().generated(ElementKind::Device, &generated)?;
    if existing.len() > 1 {
        return Err(ToolError::new(
            ErrorKind::Conflict,
            "Multiple native devices have this supplier identity.",
        ));
    }
    let reused = !existing.is_empty();
    let uuid = if let Some(uuid) = existing.first() {
        let path = ws
            .library_db()
            .latest(ElementKind::Device, *uuid)?
            .ok_or_else(|| ToolError::not_found("Imported device disappeared."))?;
        let directory =
            TransactionalDirectory::new(Arc::new(TransactionalFileSystem::open_ro(&path)?), "");
        let device = Device::open(directory)?;
        let hash = device
            .parts()
            .iter()
            .flat_map(|p| p.attributes().iter())
            .find(|a| a.key().as_str() == "SOURCE_SHA256")
            .map(|a| a.value());
        if hash != Some(acquired.source.sha256.as_str()) {
            return Err(ToolError::new(
                ErrorKind::Conflict,
                "Supplier source differs from the native device. Existing elements were preserved; review the snapshots before updating.",
            ));
        }
        *uuid
    } else {
        let create = if target.library.is_existing_dir() {
            let directory = TransactionalDirectory::new(
                Arc::new(TransactionalFileSystem::open_ro(&target.library)?),
                "",
            );
            Library::open(directory)?;
            None
        } else {
            Some(Library::new(BaseMetadata::new(
                Uuid::new_random(),
                "0.1"
                    .parse()
                    .map_err(|e| ToolError::internal(format!("Library version: {e}")))?,
                "Foilfern supplier import",
                acquired.native.device.metadata().created(),
                ElementName::new("Supplier Parts")?,
                "Imported supplier parts; original source attribution is retained per element.",
                "lcsc,easyeda",
            ))?)
        };
        acquired
            .native
            .install_with_library(&target.library, create)
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        library::rescan(ws)?;
        acquired.native.device.metadata().uuid()
    };
    // Report the installed package, since a no-op replay may preserve manual
    // model edits rather than the newly converted temporary package.
    let dev_path = ws
        .library_db()
        .latest(ElementKind::Device, uuid)?
        .ok_or_else(|| ToolError::not_found("Installed device missing from index."))?;
    let dev = Device::open(TransactionalDirectory::new(
        Arc::new(TransactionalFileSystem::open_ro(&dev_path)?),
        "",
    ))?;
    let pkg_path = ws
        .library_db()
        .latest(ElementKind::Package, dev.package_uuid())?
        .ok_or_else(|| ToolError::not_found("Installed package missing from index."))?;
    let package = Package::open(TransactionalDirectory::new(
        Arc::new(TransactionalFileSystem::open_ro(&pkg_path)?),
        "",
    ))?;
    if reused {
        for model in acquired.native.package.models().iter() {
            let provenance = format!("easyeda-model-{}.json", model.uuid());
            if package.directory().file_exists(&provenance) {
                let old: serde_json::Value =
                    serde_json::from_slice(&package.directory().read(&provenance)?).map_err(
                        |e| ToolError::invalid(format!("Invalid installed model provenance: {e}")),
                    )?;
                let new: serde_json::Value =
                    serde_json::from_slice(&acquired.native.package.directory().read(&provenance)?)
                        .map_err(|e| ToolError::internal(e.to_string()))?;
                if old["sha256"] != new["sha256"] {
                    return Err(ToolError::new(
                        ErrorKind::Conflict,
                        "Supplier STEP asset changed. Existing model bytes were preserved; review the snapshots before updating.",
                    ));
                }
            }
        }
    }
    let model_available = package
        .models()
        .iter()
        .any(|m| pkg_path.path_to(&m.file_name()).is_existing_file());
    if acquired.require_model && !model_available {
        return Err(ToolError::new(
            ErrorKind::Conflict,
            "Existing native package has no model; replay preserved it. Review the package before adding a model.",
        ));
    }
    let (detail, component) = library::workspace_device_details(ws, &dev)?;
    if reused && component["electrical_metadata"]["has_gaps"] == true {
        acquired.native.warnings.push("The installed component has incomplete electrical import metadata. Native passive fallback roles do not establish pin intent; inspect component.electrical_metadata and each signal's source_pins. Datasheet-required connections were not verified.".into());
    }
    let parts: Vec<_> = dev
        .parts()
        .iter()
        .filter(|p| {
            p.attributes()
                .iter()
                .any(|a| a.key().as_str() == "LCSC" && a.value() == acquired.source.lcsc)
        })
        .collect();
    let ready = (parts.len() == 1).then(|| part_details(parts[0]));
    let (placement, warning) = model::describe(&package, acquired.model_fit.as_ref(), json!(uuid))?;
    acquired.native.warnings.extend(warning);
    let mut output = ToolOutput::new(format!("{} {} ({uuid}).", if reused { "Reused" } else { "Imported" }, acquired.source.mpn), json!({
        "device":detail,"component":component,"reused":reused,
        "source":{"lcsc":acquired.source.lcsc,"mpn":acquired.source.mpn,"manufacturer":acquired.source.manufacturer,"url":acquired.source.source_url,"sha256":acquired.source.sha256,"snapshot":acquired.source.snapshot,"from_cache":acquired.source.from_cache,"attribution":acquired.source.attribution},
        "model":{"available":model_available,"alignment_verified":false,"placement":placement},
        "orderable_part":ready,"add_component":ready.as_ref().map(|selection|json!({"part":uuid,"selected_part":selection}))
    }))?.warnings(acquired.native.warnings);
    if ready.is_none() {
        output = output.partial().warn("The preserved native device has no unique part matching the requested LCSC ID; purchasing data needs explicit review. No ready addition arguments were returned.");
    } else if parts[0].mpn().as_str() != acquired.source.mpn
        || parts[0].manufacturer().as_str() != acquired.source.manufacturer
    {
        output = output.warn("Existing native purchasing data differs from the supplier snapshot. Library edits were preserved; add_component selects the native part shown in orderable_part.");
    }
    if !model_available {
        output = output.partial();
    }
    Ok(output)
}

/// A human-readable, exact native purchasing-part identity and attributes.
pub(crate) fn part_details(part: &foilfern_core::library::dev::Part) -> serde_json::Value {
    json!({"mpn":part.mpn().as_str(),"manufacturer":part.manufacturer().as_str(),
        "attributes":part.attributes().iter().map(|a|(a.key().as_str(),a.value())).collect::<std::collections::BTreeMap<_,_>>()})
}
