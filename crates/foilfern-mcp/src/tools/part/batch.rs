//! Ordered, bounded acquisition of exact supplier, KiCad and native devices.
//! Only the preparation phase runs concurrently. Every install uses the
//! original single-part transaction and rechecks the captured workspace.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::{AcquiredPart, ImportTarget, PartCache, PartImportArgs};
use crate::outcome::Outcome;
use crate::tools::docs;
use crate::tools::import::{ImportFormat, LibraryImportArgs, official};
use crate::tools::library::{self, LibKind, LibrarySearchArgs};
use crate::{Session, ToolError, ToolOutput, ToolResult};

/// Exact parts to resolve. A failed row does not roll back other installations.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchArgs {
    /// 1–64 entries. Choose exactly one source per entry.
    pub parts: Vec<Request>,
    /// Retain individual pin, projection and import coverage notes in every row.
    #[serde(default)]
    pub warning_details: bool,
    /// Cache policy for all external sources.
    #[serde(default)]
    pub cache: PartCache,
    /// Include project datasheets for unresolved rows too. Offline forbids
    /// downloads and paid OCR, but permits explicit local extraction.
    pub docs: Option<DocsMode>,
    /// Project directory containing docs, defaults to the open project's directory.
    pub docs_directory: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DocsMode {
    /// The usual choice. Download missing PDFs and recognize them with
    /// mistral_ocr as Markdown with images. Recognized pages come from the
    /// user's cache when any project has read them. Documents over 150 pages
    /// get their text layer; recognize the pages you need with docs_sync
    /// ocr_pages. Uses the text layer when the host has no OCR.
    Ensure,
    /// Only the embedded text and page images with local Poppler, without
    /// OCR. Tables and symbols suffer. Up to 500 pages per call.
    Extract,
}

/// Optional designator produces a ready design_preview.add_components entry.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Exact supplier article, e.g. C1858393.
    lcsc: Option<String>,
    /// Exact supplier MPN, resolved through the JLC index and checked against CAD.
    mpn: Option<String>,
    /// Manufacturer of the mpn, e.g. "ST", when several sell this part number.
    manufacturer: Option<String>,
    /// Exact official KiCad Library:Symbol.
    kicad: Option<String>,
    /// For KiCad only, override the default with an exact Library:Footprint.
    footprint: Option<String>,
    /// Exact installed device name, MPN or UUID (project takes precedence).
    native: Option<String>,
    /// Optional unique instance name, also used as the design document key.
    designator: Option<String>,
    /// Initial value in the design document. Defaults to the selected MPN or device name.
    value: Option<String>,
    /// Optional public HTTPS PDF for docs=ensure or docs=extract.
    datasheet_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Lcsc(String),
    Mpn(String, Option<String>),
    KiCad(String, Option<String>),
    Native(String),
}

impl Request {
    fn source(&self) -> ToolResult<Source> {
        if let Some(fp) = &self.footprint
            && (self.kicad.is_none() || fp.trim().is_empty())
        {
            return Err(ToolError::invalid(
                "A footprint override requires kicad and a Library:Footprint identifier.",
            ));
        }
        if self.manufacturer.is_some() && self.mpn.is_none() {
            return Err(ToolError::invalid("A manufacturer requires mpn."));
        }
        let (source, name) = match (&self.lcsc, &self.mpn, &self.kicad, &self.native) {
            (Some(id), None, None, None) => (Source::Lcsc(id.clone()), id),
            (None, Some(id), None, None) => {
                (Source::Mpn(id.clone(), self.manufacturer.clone()), id)
            }
            (None, None, Some(id), None) => (Source::KiCad(id.clone(), self.footprint.clone()), id),
            (None, None, None, Some(id)) => (Source::Native(id.clone()), id),
            _ => {
                return Err(ToolError::invalid(
                    "Choose exactly one of lcsc, mpn, kicad or native.",
                ));
            }
        };
        if name.trim().is_empty() {
            return Err(ToolError::invalid("Empty part identifier."));
        }
        Ok(source)
    }
}

/// A batch is validated before any installation. Repeated identifiers share work.
pub(crate) struct Batch {
    args: BatchArgs,
    docs: Option<docs::Target>,
    sources: Vec<Source>,
    pending: Vec<Source>,
    supplier: ImportTarget,
    provider: ToolResult<foilfern_network::part_source::EasyEdaProvider>,
    kicad: official::OfficialTarget,
    results: BTreeMap<Source, ToolResult<Value>>,
}

enum Prepared {
    Unresolved(Value),
    Supplier(Box<AcquiredPart>),
    KiCad(Box<official::PreparedOfficial>),
    Native(String),
}

impl Batch {
    pub(crate) fn new(session: &Session, args: BatchArgs) -> ToolResult<Self> {
        if !(1..=64).contains(&args.parts.len()) {
            return Err(ToolError::invalid("Pass 1 to 64 parts."));
        }
        let mut names = BTreeSet::new();
        for row in &args.parts {
            if let Some(name) = &row.designator {
                foilfern_core::types::CircuitIdentifier::new(name.clone())?;
                if !names.insert(name.to_uppercase()) {
                    return Err(ToolError::invalid("Duplicate designator."));
                }
            } else if row.value.is_some() {
                return Err(ToolError::invalid("A value needs a designator."));
            }
        }
        let sources = args
            .parts
            .iter()
            .map(Request::source)
            .collect::<ToolResult<Vec<_>>>()?;
        let mut seen = BTreeSet::new();
        let pending = sources
            .iter()
            .filter(|s| seen.insert(*s))
            .cloned()
            .collect();
        let docs = if args.docs.is_some() {
            Some(docs::lookup_target(
                session,
                args.docs_directory.as_deref(),
            )?)
        } else {
            if args.docs_directory.is_some() || args.parts.iter().any(|r| r.datasheet_url.is_some())
            {
                return Err(ToolError::invalid(
                    "Set docs to ensure or extract to request datasheets.",
                ));
            }
            None
        };
        Ok(Self {
            docs,
            args,
            sources,
            pending,
            supplier: super::target(session)?,
            provider: super::provider(),
            kicad: official::target(session)?,
            results: BTreeMap::new(),
        })
    }

    pub(crate) fn pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) async fn prepare(&mut self) -> ToolResult<Chunk> {
        let mut jobs = JoinSet::new();
        for (index, source) in self.pending.drain(..self.pending.len().min(4)).enumerate() {
            let target = self.supplier.clone();
            let provider = self.provider.clone();
            let kicad = self.kicad.clone();
            let cache = self.args.cache;
            jobs.spawn(async move {
                let item = prepare(&source, target, kicad, cache, provider).await;
                (index, source, item)
            });
        }
        let mut items = Vec::new();
        while let Some(item) = jobs.join_next().await {
            items.push(item.map_err(|e| ToolError::internal(e.to_string()))?);
        }
        items.sort_by_key(|item| item.0);
        Ok(Chunk(items))
    }

    pub(crate) fn install(&mut self, session: &Session, chunk: Chunk) -> ToolResult<()> {
        if session.workspace()?.data_path() != &self.supplier.data {
            return Err(ToolError::new(
                crate::ErrorKind::Conflict,
                "Workspace changed during acquisition.",
            ));
        }
        for (_, source, item) in chunk.0 {
            let result = item.and_then(|prepared| self.install_one(session, prepared));
            self.results.insert(source, result);
        }
        Ok(())
    }
    fn install_one(&self, session: &Session, prepared: Prepared) -> ToolResult<Value> {
        match prepared {
            Prepared::Unresolved(row) => Ok(row),
            Prepared::Supplier(part) => {
                let out = super::finish(session, self.supplier.clone(), *part)?;
                let r = &out.result;
                Ok(json!({
                    "source": "easyeda", "lcsc": r["source"]["lcsc"],
                    "sha256": r["source"]["sha256"], "reused": r["reused"],
                    "datasheet_url":r["device"]["datasheet_url"],"model": r["model"], "device": r["device"]["uuid"],
                    "name": r["device"]["name"], "add_component": r["add_component"],
                    "orderable_part": r["orderable_part"], "outcome": out.outcome,
                    "warnings": out.warnings
                }))
            }
            Prepared::KiCad(part) => {
                let out = official::finish(session, self.kicad.clone(), *part)?;
                let devices = out.result["devices"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if let [device] = devices {
                    compact(device, "kicad", out.outcome, out.warnings)
                } else {
                    Ok(json!({
                        "source": "kicad", "outcome": "partial", "warnings": out.warnings,
                        "reason": "Expected one device. Set footprint to an exact Library:Footprint when the symbol has no default.",
                        "candidates": devices.iter().map(|d| &d["uuid"]).collect::<Vec<_>>()
                    }))
                }
            }
            Prepared::Native(query) => {
                let out = library::library_search(
                    session,
                    LibrarySearchArgs {
                        query,
                        kind: Some(LibKind::Device),
                        exact: true,
                        limit: None,
                    },
                )?;
                compact(
                    &out.result["elements"][0],
                    "native",
                    out.outcome,
                    out.warnings,
                )
            }
        }
    }

    pub(crate) async fn output(self) -> ToolResult<ToolOutput> {
        let mut rows = Vec::new();
        let mut bindings = BTreeMap::new();
        let mut additions = BTreeMap::new();
        let mut ready = 0;
        let mut partial = false;
        for (index, (request, source)) in self.args.parts.iter().zip(self.sources).enumerate() {
            let mut row = match self
                .results
                .get(&source)
                .ok_or_else(|| ToolError::internal("Missing batch result."))?
            {
                Ok(value) => value.clone(),
                Err(error) => {
                    json!({"outcome":"failed","error":error})
                }
            };
            if self.docs.is_some() {
                let name = row["orderable_part"]["mpn"]
                    .as_str()
                    .or(request.mpn.as_deref())
                    .or(row["name"].as_str())
                    .unwrap_or_else(|| match &source {
                        Source::KiCad(s, _) => s.rsplit(':').next().unwrap_or(s),
                        Source::Mpn(s, _) | Source::Native(s) | Source::Lcsc(s) => s,
                    });
                let url = request
                    .datasheet_url
                    .clone()
                    .or_else(|| row["datasheet_url"].as_str().map(str::to_owned));
                let existing = bindings.entry(name.to_string()).or_insert(None);
                if existing.is_none() {
                    *existing = url;
                }
            }
            row["index"] = json!(index);
            if let Some(name) = &request.designator {
                row["designator"] = json!(name);
            }
            if row["add_component"].is_object() {
                ready += 1;
                if let Some(name) = &request.designator {
                    row["add_component"]["designator"] = json!(name);
                    let value = request
                        .value
                        .as_deref()
                        .or_else(|| row["orderable_part"]["mpn"].as_str())
                        .or_else(|| row["name"].as_str())
                        .unwrap_or_default();
                    let mut entry = json!({"designator":name,"value":value,"device":row["device"]});
                    if !row["orderable_part"].is_null() {
                        entry["part"] = row["orderable_part"].clone();
                    }
                    additions.insert(name, entry);
                    if let Some(value) = &request.value {
                        row["add_component"]["value"] = json!(value);
                    }
                }
            }
            partial |= row["outcome"] != "complete" || !row["add_component"].is_object();
            rows.push(row);
        }
        let total = rows.len();
        let grouped = if self.args.warning_details {
            BTreeMap::new()
        } else {
            summarize_warnings(&mut rows)
        };
        let mut result = json!({"parts":rows,"ready":ready,"unique":self.results.len(),"add_components":additions});
        let mut summary =
            format!("{ready}/{total} ready for placement. Check warnings and orderable_part.");
        if !grouped.is_empty() {
            result["warning_summary"] = json!(grouped);
            summary.push_str(" See warning_summary for import evidence. Use warning_details:true for full notes.");
        }
        // A supplier refusal affects every uncached row alike. Name them once
        // with what to do, instead of leaving one terse error per row.
        let denial = supplier_denial(
            result["parts"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        if let Some((rows, retry)) = &denial {
            result["supplier_denied"] = json!({"rows":rows,"retry_after_seconds":retry});
        }
        let out = ToolOutput::new(summary, result)?;
        let mut out = if partial {
            out.partial().warn("Some rows failed or need review. Inspect each outcome; successful installations were retained.")
        } else {
            out
        };
        if let Some((rows, retry)) = denial {
            out = out.warn(format!(
                "The supplier refused {} row(s) ({}). This is usually rate limiting or blocked network access, not a bad part ID. {}Repeat only those rows later; fetched snapshots are cached. Or take the parts from another source, such as an official KiCad symbol and footprint.",
                rows.len(),
                rows.join(", "),
                retry.map_or_else(String::new, |s| format!(
                    "Uncached requests are paused locally for {s} seconds. "
                ))
            ));
        }
        if let Some(target) = self.docs {
            let online = !matches!(self.args.cache, PartCache::Offline);
            // The call names its parts, so their datasheets are extracted
            // in full rather than in the default per-call budget.
            let ensure = matches!(self.args.docs, Some(DocsMode::Ensure));
            let recognize = ensure && docs::can_recognize();
            let extract = !recognize;
            if ensure && !recognize {
                out = out.warn(
                    "This host has no OCR (mistral_ocr on PATH and MISTRAL_API_KEY), so datasheets have only their text layer. Check tables and symbols against the page images.",
                );
            }
            let unknown: Vec<String> = bindings
                .iter()
                .filter(|(_, url)| url.is_none())
                .map(|(name, _)| name.clone())
                .collect();
            let args = docs::SyncArgs {
                download_missing: online,
                extract_missing: extract,
                max_extract_pages: extract.then_some(docs::MAX_EXTRACT_PAGES),
                ocr_missing: online && recognize,
                details: true,
                ..Default::default()
            };
            match docs::synchronize(target.for_parts(bindings), args).await {
                Ok(report) => {
                    let missing: BTreeSet<&str> = report.result["missing"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    let without: Vec<&str> = unknown
                        .iter()
                        .map(String::as_str)
                        .filter(|name| missing.contains(name))
                        .collect();
                    if !without.is_empty() {
                        out = out.warn(format!(
                            "No datasheet URL is known for {}: the supplier gives none that names the part. Add datasheet_url to those rows (a public HTTPS PDF) and repeat the call.",
                            without.join(", ")
                        ));
                    }
                    out.result["docs"] = report.result;
                    out.summary.push(' ');
                    out.summary.push_str(&report.summary);
                    out = out.warnings(report.warnings);
                    if report.outcome != Outcome::Complete {
                        out = out.partial();
                    }
                }
                Err(e) => {
                    out.result["docs"] = json!({"error":{"kind":e.kind,"message":e.message}});
                    out = out
                        .partial()
                        .warn("Could not synchronize datasheets. Inspect docs.error.");
                }
            }
        }
        Ok(out)
    }
}

pub(crate) struct Chunk(Vec<(usize, Source, ToolResult<Prepared>)>);

async fn prepare(
    source: &Source,
    target: ImportTarget,
    kicad: official::OfficialTarget,
    cache: PartCache,
    provider: ToolResult<foilfern_network::part_source::EasyEdaProvider>,
) -> ToolResult<Prepared> {
    match source {
        Source::Native(name) => Ok(Prepared::Native(name.clone())),
        Source::KiCad(name, footprint) => {
            let args = LibraryImportArgs {
                format: ImportFormat::Kicad,
                source: format!("official:{name}"),
                source_cache: Some(cache),
                official_release: None,
                official_footprint: footprint.clone(),
                shapes_3d: None,
                library: None,
                dry_run: false,
                elements: None,
                add_name_prefix: None,
                add_to_category: None,
                component_category: None,
                package_category: None,
            };
            Ok(Prepared::KiCad(Box::new(
                official::prepare(&kicad, args, official::provider()?).await?,
            )))
        }
        Source::Lcsc(_) | Source::Mpn(..) => {
            let args = PartImportArgs {
                lcsc: if let Source::Lcsc(id) = source {
                    Some(id.clone())
                } else {
                    None
                },
                mpn: if let Source::Mpn(id, _) = source {
                    Some(id.clone())
                } else {
                    None
                },
                manufacturer: None,
                cache,
                require_model: false,
                dry_run: false,
                expected_source_sha256: None,
                expected_model_sha256: None,
            };
            let provider = provider?;
            let acquired = if let Source::Mpn(mpn, manufacturer) = source {
                use foilfern_network::part_source::{MpnLookup, MpnQuery};
                let path = target.cache.as_path();
                let query = MpnQuery {
                    mpn,
                    manufacturer: manufacturer.as_deref(),
                };
                let lookup = provider
                    .lookup_mpn(query, path, cache.into(), Default::default())
                    .await
                    .map_err(super::source_error)?;
                match lookup {
                    MpnLookup::Review {
                        error,
                        candidates,
                        more,
                    } => {
                        let err = super::source_error(error);
                        return Ok(Prepared::Unresolved(json!({
                            "source":"easyeda","mpn":mpn,"outcome":"failed",
                            "error":err,
                            "candidates":candidates,"more_candidates":more
                        })));
                    }
                    MpnLookup::Exact(found) => {
                        let cad = provider
                            .acquire_resolved(&found, path, cache.into(), Default::default())
                            .await
                            .map_err(super::source_error)?;
                        super::convert_source(&target, args, provider, cad).await?
                    }
                }
            } else {
                super::acquire(&target, args, provider).await?
            };
            Ok(Prepared::Supplier(Box::new(acquired)))
        }
    }
}

#[derive(Default, serde::Serialize)]
struct WarningSummary {
    occurrences: usize,
    rows: BTreeSet<usize>,
}

// Collapse only routine notes from the importer. Preserve supplier
// failures, missing models, ambiguous identities and unknown diagnostics.
fn summarize_warnings(rows: &mut [Value]) -> BTreeMap<&'static str, WarningSummary> {
    let mut groups = BTreeMap::<_, WarningSummary>::new();
    for (index, row) in rows.iter_mut().enumerate() {
        let Some(warnings) = row.get_mut("warnings").and_then(Value::as_array_mut) else {
            continue;
        };
        warnings.retain(|value| {
            let Some(text) = value.as_str() else {
                return true;
            };
            let kind = if text.starts_with("Source hides the name ") {
                "hidden_pin_names"
            } else if text.starts_with("Retained ")
                && text.contains("source body/lead projection primitives")
            {
                "projection_artwork"
            } else if text.starts_with("Electrical source metadata is incomplete:")
                || text.starts_with(
                    "The installed component has incomplete electrical import metadata.",
                )
            {
                "incomplete_pin_roles"
            } else {
                return true;
            };
            let summary = groups.entry(kind).or_default();
            summary.occurrences += 1;
            summary.rows.insert(index);
            false
        });
    }
    groups
}

fn compact(
    device: &Value,
    source: &str,
    outcome: Outcome,
    mut warnings: Vec<String>,
) -> ToolResult<Value> {
    let uuid = device["uuid"]
        .as_str()
        .ok_or_else(|| ToolError::internal("Missing device UUID."))?;
    let parts = device["matched_parts"]
        .as_array()
        .or_else(|| device["parts"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut add = json!({"part":uuid});
    let mut orderable = Value::Null;
    let mut status = outcome;
    if let [part] = parts {
        let attrs = part["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| Some((a["key"].as_str()?, &a["value"])))
            .collect::<BTreeMap<_, _>>();
        orderable =
            json!({"mpn":part["mpn"],"manufacturer":part["manufacturer"],"attributes":attrs});
        add["selected_part"] = orderable.clone();
    } else {
        status = Outcome::Partial;
        if parts.is_empty() {
            warnings.push("No orderable part. Placement only.".into());
        } else {
            warnings.push("Ambiguous purchasing identity. Select a part before placing.".into());
            add = Value::Null;
        }
    }
    Ok(
        json!({"source":source,"datasheet_url":device["datasheet_url"],"device":uuid,"name":device["name"],"outcome":status,"warnings":warnings,
        "add_component":add,"orderable_part":orderable,"candidates":if parts.len()>1 {parts} else {&[]}}),
    )
}

/// Rows the supplier refused (HTTP 403 or throttling), by designator or
/// `#index`, and the longest local retry pause among them.
fn supplier_denial(rows: &[Value]) -> Option<(Vec<String>, Option<u64>)> {
    let denied: Vec<&Value> = rows
        .iter()
        .filter(|row| {
            let error = &row["error"];
            error["kind"] == "rate_limited"
                || (error["kind"] == "network"
                    && error["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("HTTP 403")))
        })
        .collect();
    (!denied.is_empty()).then(|| {
        let names = denied
            .iter()
            .map(|row| {
                row["designator"]
                    .as_str()
                    .map_or_else(|| format!("#{}", row["index"]), str::to_owned)
            })
            .collect();
        let retry = denied
            .iter()
            .filter_map(|row| row["error"]["retry_after_seconds"].as_u64())
            .max();
        (names, retry)
    })
}

#[cfg(test)]
mod denial_tests {
    use super::*;

    #[test]
    fn refused_rows_are_named_once_with_the_longest_pause() {
        let rows = [
            json!({"index":0,"designator":"U1","outcome":"failed","error":{"kind":"network",
                "message":"Supplier denied access (HTTP 403). Uncached requests to this service are paused locally for 30 seconds.","retry_after_seconds":30}}),
            json!({"index":1,"outcome":"failed","error":{"kind":"network",
                "message":"The supplier denied access (HTTP 403) without a retry hint."}}),
            json!({"index":2,"designator":"R1","outcome":"failed","error":{"kind":"rate_limited",
                "message":"Supplier returned HTTP 429.","retry_after_seconds":120}}),
            json!({"index":3,"designator":"C1","outcome":"failed","error":{"kind":"not_found","message":"No match"}}),
            json!({"index":4,"designator":"C2","outcome":"complete"}),
        ];
        let (names, retry) = supplier_denial(&rows).unwrap();
        assert_eq!(names, ["U1", "#1", "R1"]);
        assert_eq!(retry, Some(120));
        assert!(supplier_denial(&rows[3..]).is_none());
    }
}
