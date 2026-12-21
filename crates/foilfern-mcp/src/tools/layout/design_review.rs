//! Single- and multi-page design reviews from one read-only project snapshot.
//! Share project ERC and reuse each sheet's layout scene for the optional PNG.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::project::{Project, schematic::Schematic};
use foilfern_scene::{ColorScheme, SchematicScene};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{page_connectivity, review_layout, schematic_data};
use crate::error::{ToolError, ToolResult};
use crate::outcome::{Outcome, ToolOutput};
use crate::resolve;
use crate::session::Session;
use crate::tools::output;
use crate::units::deg;
use crate::views;

const MAX_SHEETS: usize = 64;
const PIXEL_BUDGET: u64 = 64 * 1024 * 1024;
const PNG_BUDGET: usize = 32 * 1024 * 1024;

/// Review one sheet or an ordered list, with one ERC report for the project.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DesignReviewArgs {
    /// Schematic page name, index or UUID (default first page).
    schematic: Option<String>,
    /// Review 1..64 distinct sheets in this order. Mutually exclusive with schematic.
    schematics: Option<Vec<String>>,
    /// Include schematic_get data (symbols, pins, wires and labels) on each page.
    #[serde(default)]
    include_geometry: bool,
    /// Attach PNGs (default true for single, false for a list). For a list
    /// the request is limited to 64 Mi pixels and 32 MiB of PNGs in total.
    include_images: Option<bool>,
    /// Also check visible symbol fields with the local export fonts and artwork.
    #[serde(default)]
    check_export_fields: bool,
    /// PNG width per page in pixels (default 1600, clamped to 64..4096).
    width: Option<u32>,
    /// PNG height per page in pixels (default 1200, clamped to 64..4096).
    height: Option<u32>,
    /// Optional PNG crop in mm applied to every sheet. Checks cover whole pages.
    image_region: Option<output::SchematicRegion>,
}

impl DesignReviewArgs {
    fn images(&self) -> bool {
        self.include_images.unwrap_or(self.schematics.is_none())
    }

    fn sheets<'a>(&self, p: &'a Project) -> ToolResult<Vec<(usize, &'a Schematic)>> {
        if !self.images()
            && (self.width.is_some() || self.height.is_some() || self.image_region.is_some())
        {
            return Err(ToolError::invalid(
                "Set include_images to true to use width, height or image_region.",
            ));
        }
        let Some(keys) = &self.schematics else {
            let (index, _, sheet) = resolve::schematic(p, self.schematic.as_deref())?;
            return Ok(vec![(index, sheet)]);
        };
        if self.schematic.is_some() || !(1..=MAX_SHEETS).contains(&keys.len()) {
            return Err(ToolError::invalid(
                "Use either schematic or a list of 1..64 distinct schematics.",
            ));
        }
        let (w, h) = output::render_dimensions(self.width, self.height);
        if self.images() && u64::from(w) * u64::from(h) * keys.len() as u64 > PIXEL_BUDGET {
            return Err(ToolError::invalid(
                "Reduce width, height or page count. Requested review exceeds 64 Mi pixels.",
            ));
        }
        let mut seen = BTreeSet::new();
        keys.iter()
            .map(|key| {
                if key.trim().is_empty() {
                    return Err(ToolError::invalid("A schematics entry cannot be blank."));
                }
                let (index, id, sheet) = resolve::schematic(p, Some(key))?;
                if !seen.insert(id) {
                    return Err(ToolError::invalid(format!(
                        "Schematic '{}' was selected twice.",
                        sheet.name().as_str()
                    )));
                }
                Ok((index, sheet))
            })
            .collect()
    }
}

fn sheet_review(
    p: &Project,
    args: &DesignReviewArgs,
    index: usize,
    sheet: &Schematic,
) -> ToolResult<ToolOutput> {
    let scene = SchematicScene::build(p, sheet.id(), &ColorScheme::SCHEMATIC_LIGHT)?;
    let mut review = review_layout(p, sheet, &scene, &BTreeSet::new(), args.check_export_fields)?;
    let mut parts = BTreeMap::new();
    for symbol in sheet.symbols().values() {
        let c = p
            .circuit()
            .component_instance(symbol.component())
            .ok_or_else(|| ToolError::not_found("Symbol component not found."))?;
        let entry = parts
            .entry(c.name().as_str())
            .or_insert_with(|| (c, Vec::new()));
        entry.1.push(json!({"position":views::point(symbol.position()), "rotation":deg(symbol.rotation()), "mirrored":symbol.mirrored(), "gate":symbol.lib_gate()}));
    }
    let parts: Vec<_> = parts
        .into_iter()
        .map(|(name, (c, symbols))| {
            json!({
                "designator": name, "value": c.value(), "library_component": c.lib_component(),
                "device":c.default_device(), "symbols":symbols,
            })
        })
        .collect();
    let nets = page_connectivity(p, sheet, None)?;

    review.summary = format!(
        "{}: {} components, {} assigned nets. {}",
        sheet.name().as_str(),
        parts.len(),
        nets.len(),
        review.summary
    );
    review.result["page"] = json!(sheet.name().as_str());
    review.result["components"] = json!(parts);
    review.result["connectivity"] = json!(nets);
    if args.include_geometry {
        review.result["geometry"] = schematic_data(p, index, sheet)?.result;
    }
    if args.images() {
        let render = output::render_sheet(
            p,
            index,
            sheet,
            Some(&scene),
            output::render_dimensions(args.width, args.height),
            args.image_region
                .map(output::SchematicRegion::points)
                .transpose()?,
        )?;
        review.result["render"] = render.result;
        review.images = render.images;
    }
    Ok(review)
}

fn project_erc(p: &Project) -> ToolResult<ToolOutput> {
    let messages = foilfern_core::project::erc::run_erc(p);
    let mut erc = output::erc_report(p, &messages, false)?;
    let report = &erc.result;
    let findings: Vec<_> = report["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .take(10)
        .map(
            |m| json!({"severity":m["severity"],"message":m["message"],"schematic":m["schematic"]}),
        )
        .collect();
    erc.result = json!({
        "scope":"project", "errors":report["errors"], "warnings":report["warnings"],
        "hints":report["hints"],"approved":report["approved"],
        "clean":report["clean"],"partial_reason":report["partial_reason"],
        "has_metadata_gaps":report["coverage"]["has_metadata_gaps"],
        "omitted":report["messages"].as_array().map_or(0,Vec::len) - findings.len(),
        "messages":findings,
    });

    erc.summary = format!(
        "Project ERC: {} errors, {} warnings, {} hints.",
        erc.result["errors"], erc.result["warnings"], erc.result["hints"]
    );
    Ok(erc)
}

/// Review the open revision without changing approvals, annotations or layout.
pub fn design_review(session: &Session, args: DesignReviewArgs) -> ToolResult<ToolOutput> {
    let open = session.project()?;
    let p = open.project();
    let sheets = args.sheets(p)?;
    let mut review = if args.schematics.is_some() {
        let mut pages = Vec::with_capacity(sheets.len());
        let mut output = ToolOutput::new("", json!({}))?;
        let mut total_bytes = 0;
        let mut partial = 0;
        for (index, sheet) in sheets {
            let mut page = sheet_review(p, &args, index, sheet)?;
            if page.outcome == Outcome::Partial {
                partial += 1;
                output = output.partial();
            }
            if !page.images.is_empty() {
                total_bytes += page.images.iter().map(Vec::len).sum::<usize>();
                if total_bytes > PNG_BUDGET {
                    return Err(ToolError::invalid(
                        "Review images exceed 32 MiB. Reduce the image size or number of sheets.",
                    ));
                }
                page.result["render"]["images"][0]["index"] = json!(output.images.len());
                output.images.extend(page.images);
            }
            output.warnings.extend(
                page.warnings
                    .into_iter()
                    .map(|s| format!("{}: {s}", sheet.name().as_str())),
            );
            page.result["layout_outcome"] = json!(page.outcome);
            pages.push(page.result);
        }
        output.summary = format!(
            "Reviewed {} schematic pages, {partial} partial layout checks, {} PNGs.",
            pages.len(),
            output.images.len()
        );
        output.result["pages"] = Value::Array(pages);
        output
    } else {
        // The single-page selector always resolves exactly one sheet or fails.
        let (index, sheet) = sheets[0];
        sheet_review(p, &args, index, sheet)?
    };
    // Name what makes the review partial, so a clean ERC is not misread.
    let mut reasons = Vec::new();
    if review.outcome == Outcome::Partial {
        reasons.push("layout_checks");
    }
    let erc = project_erc(p)?;
    review.summary.push(' ');
    review.summary.push_str(&erc.summary);
    review.result["erc"] = erc.result;
    review.result["unsaved_changes"] = json!(open.has_unsaved_changes());
    if erc.outcome == Outcome::Partial {
        reasons.push("erc_metadata_coverage");
        review = review.partial();
    }
    review.result["partial_reasons"] = json!(reasons);
    Ok(review.warnings(erc.warnings))
}
