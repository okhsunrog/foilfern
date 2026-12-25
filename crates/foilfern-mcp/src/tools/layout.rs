//! Schematic and board read tools: `schematic_list`, `schematic_get`,
//! `board_get`.

use std::collections::{BTreeMap, BTreeSet};

use foilfern_core::geometry::{NetLineAnchor, Text, TraceAnchor};
use foilfern_core::project::board::{Board, BoardAirWiresBuilder, PlaneFragments};
use foilfern_core::project::schematic::Schematic;
use foilfern_core::project::schematic::import_appearance::ImportAppearance;
use foilfern_core::project::{ComponentInstanceId, NetSegmentId, Project, SymbolId};
use foilfern_core::types::Point;
use foilfern_scene::{
    Annotation, AnnotationOverlap, ColorScheme, SchematicMetrics, SchematicScene,
    annotation_overlaps, schematic_metrics,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::outcome::ToolOutput;
use crate::resolve;
use crate::session::Session;
use crate::tools::circuit::device_json;
use crate::units::{deg, mm};
use crate::views;

/// Arguments of `schematic_get`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchematicGetArgs {
    /// Schematic page name, index ("0") or UUID (default: first page).
    #[serde(default)]
    pub schematic: Option<String>,
}

/// Arguments of `schematic_review`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchematicReviewArgs {
    /// Page name, index or UUID. Defaults to the first page.
    schematic: Option<String>,
    /// Report overlaps involving these component designators or UUIDs. Omit for the whole sheet.
    #[serde(default)]
    components: Vec<String>,
    /// Also check visible symbol fields with the local export fonts and artwork.
    #[serde(default)]
    check_export_fields: bool,
}

mod design_review;
pub use design_review::{DesignReviewArgs, design_review};

/// Arguments of `board_get`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardGetArgs {
    /// Board name, index ("0") or UUID (default: first board).
    #[serde(default)]
    pub board: Option<String>,
    /// Include the pads of every device (default true).
    #[serde(default)]
    pub include_pads: Option<bool>,
}

/// `schematic_list`.
pub fn schematic_list(session: &Session) -> ToolResult<ToolOutput> {
    let p = session.project()?.project();
    let pages: Vec<Value> = p
        .schematics()
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({
                "index": i,
                "uuid": s.uuid(),
                "name": s.name().as_str(),
                "grid_interval": mm(s.grid_interval()),
                "symbols": s.symbols().len(),
                "net_segments": s.net_segments().len(),
                "bus_segments": s.bus_segments().len(),
                "texts": s.texts().len(),
                "polygons": s.polygons().len(),
            })
        })
        .collect();
    let names: Vec<&str> = p.schematics().iter().map(|s| s.name().as_str()).collect();
    ToolOutput::new(
        format!("{} schematic page(s): {}", pages.len(), names.join(", ")),
        json!({ "schematics": pages }),
    )
}

fn net_line_anchor(
    p: &Project,
    schematic: &Schematic,
    segment: NetSegmentId,
    anchor: NetLineAnchor,
) -> Value {
    let position = schematic
        .net_line_anchor_position(segment, anchor, p.view())
        .map(views::point);
    match anchor {
        NetLineAnchor::Junction(j) => json!({ "junction": j, "position": position }),
        NetLineAnchor::BusJunction { segment, junction } => {
            json!({ "bus_segment": segment, "bus_junction": junction, "position": position })
        }
        NetLineAnchor::Pin { symbol, pin } => {
            let label = schematic
                .symbols()
                .get(&SymbolId(symbol))
                .and_then(|s| s.pin(p.view(), pin).ok().flatten())
                .map(|pv| resolve::signal_label(p, pv.signal()));
            json!({ "pin": label, "symbol": symbol, "pin_uuid": pin, "position": position })
        }
    }
}

/// `schematic_get`.
pub fn schematic_get(session: &Session, args: SchematicGetArgs) -> ToolResult<ToolOutput> {
    let p = session.project()?.project();
    let (index, _, s) = resolve::schematic(p, args.schematic.as_deref())?;
    schematic_data(p, index, s)
}

fn schematic_data(p: &Project, index: usize, s: &Schematic) -> ToolResult<ToolOutput> {
    let ctx = p.view();
    let appearance = ImportAppearance::load(p, s);
    let mut symbols = Vec::new();
    for sym in s.symbols().values() {
        let pins: Vec<Value> = sym
            .pins(ctx)?
            .iter()
            .map(|pin| {
                json!({
                    "name": pin.name(),
                    "pin": resolve::signal_label(p, pin.signal()),
                    "net": pin.net().map(|n| resolve::net_name(p, n)),
                    "position": views::point(pin.position()),
                    "wired": s.pin_net_segment(sym.id(), pin.uuid()).is_some(),
                    "no_connect": pin.net().is_none() && appearance.is_no_connect(sym.uuid(), pin.uuid()),
                })
            })
            .collect();
        symbols.push(json!({
            "uuid": sym.uuid(),
            "name": sym.name(ctx).ok(),
            "component": resolve::designator(p, sym.component()),
            "gate": sym.lib_gate(),
            "position": views::point(sym.position()),
            "rotation": deg(sym.rotation()),
            "mirrored": sym.mirrored(),
            "pins": pins,
            "texts": sym.texts().values().map(symbol_text_json).collect::<Vec<_>>(),
        }));
    }
    let mut segments = Vec::new();
    for (id, seg) in s.net_segments() {
        let junctions: Vec<Value> = seg
            .junctions()
            .values()
            .map(|j| json!({ "uuid": j.uuid(), "position": views::point(j.position()) }))
            .collect();
        let lines: Vec<Value> = seg
            .lines()
            .values()
            .map(|l| {
                json!({
                    "uuid": l.uuid(),
                    "from": net_line_anchor(p, s, *id, l.p1()),
                    "to": net_line_anchor(p, s, *id, l.p2()),
                    "width": mm(l.width()),
                })
            })
            .collect();
        let labels: Vec<Value> = seg
            .labels()
            .values()
            .map(|l| {
                json!({
                    "uuid": l.uuid(),
                    "position": views::point(l.position()),
                    "rotation": deg(l.rotation()),
                    "mirrored": l.mirrored(),
                })
            })
            .collect();
        segments.push(json!({
            "uuid": id.0,
            "net": resolve::net_name(p, seg.net()),
            "junctions": junctions,
            "lines": lines,
            "labels": labels,
        }));
    }
    let texts: Vec<Value> = s
        .texts()
        .values()
        .map(|t| json!({ "uuid": t.uuid(), "text": t.text(), "position": views::point(t.position()) }))
        .collect();
    let summary = format!(
        "Schematic page {index} \"{}\": {} symbol(s), {} net segment(s).",
        s.name().as_str(),
        symbols.len(),
        segments.len()
    );
    ToolOutput::new(
        summary,
        json!({
            "index": index,
            "uuid": s.uuid(),
            "name": s.name().as_str(),
            "grid_interval": mm(s.grid_interval()),
            "symbols": symbols,
            "net_segments": segments,
            "bus_segments": s.bus_segments().len(),
            "polygons": s.polygons().len(),
            "texts": texts,
        }),
    )
}

/// The canvas uses stroke glyphs. Export fonts may extend beyond these
/// bounds, even when the editor reports a clear field.
fn export_field_review(
    project: &Project,
    schematic: &Schematic,
    components: &BTreeSet<ComponentInstanceId>,
) -> ToolResult<Value> {
    let settings = foilfern_graphics::GraphicsSettings {
        background: foilfern_core::types::Color::WHITE,
        ..Default::default()
    };
    let fields = foilfern_graphics::schematic_field_checks(project, schematic, &settings)
        .map_err(|error| ToolError::internal(error.to_string()))?;
    let mut checked = 0;
    let mut contacts = Vec::new();
    for field in fields {
        let symbol = schematic
            .symbols()
            .get(&field.symbol)
            .ok_or_else(|| ToolError::internal("Export field symbol missing."))?;
        if !components.is_empty() && !components.contains(&symbol.component()) {
            continue;
        }
        checked += 1;
        if field.drawing || field.text_or_image {
            let text = symbol
                .texts()
                .get(&field.text)
                .ok_or_else(|| ToolError::internal("Export field text missing."))?;
            contacts.push(json!({
                "component": resolve::designator(project, symbol.component()),
                "symbol": field.symbol,
                "field": symbol_text_json(text),
                "bounds_mm": field.bounds_mm,
                "drawing": field.drawing,
                "text_or_image": field.text_or_image,
            }));
        }
    }
    Ok(json!({"checked": checked, "contacts": contacts}))
}

/// `schematic_review`.
pub fn schematic_review(session: &Session, args: SchematicReviewArgs) -> ToolResult<ToolOutput> {
    let open = session.project()?;
    let project = open.project();
    let (_, _, schematic) = resolve::schematic(project, args.schematic.as_deref())?;
    let components = args
        .components
        .iter()
        .map(|key| resolve::component(project, key).map(|(id, _)| id))
        .collect::<ToolResult<BTreeSet<_>>>()?;
    let scene = SchematicScene::build(project, schematic.id(), &ColorScheme::SCHEMATIC_LIGHT)?;
    review_layout(
        project,
        schematic,
        &scene,
        &components,
        args.check_export_fields,
    )
}

fn review_layout(
    project: &Project,
    schematic: &Schematic,
    scene: &SchematicScene,
    components: &BTreeSet<ComponentInstanceId>,
    check_export_fields: bool,
) -> ToolResult<ToolOutput> {
    let findings = annotation_review_in(project, schematic, scene, components, true)?;
    let metrics = schematic_metrics(project, scene)?;
    let mut result = json!({
        "schematic": schematic.id(),
        "annotation_overlaps": findings.overlaps().collect::<Vec<_>>(),
        "metrics": metrics_json(project, schematic, &metrics, findings.entries.len()),
    });
    if !findings.entries.is_empty() {
        result["next_action"] = json!({
            "tool": "schematic_tidy",
            "arguments": { "schematic": schematic.id() },
            "scope": "whole_page_layout",
            "connectivity_preserved": true
        });
    }
    let defects = metrics.defects();
    let mut summary = format!(
        "{} schematic annotation overlap(s).",
        findings.entries.len()
    );
    let mut export_contacts = 0;
    if check_export_fields {
        let fields = export_field_review(project, schematic, components)?;
        export_contacts = fields["contacts"].as_array().map_or(0, Vec::len);
        summary.push_str(&format!(
            " {export_contacts} potential export contact(s) in {} visible field(s).",
            fields["checked"]
        ));
        result["export_fields"] = fields;
    }
    if defects > 0 {
        summary.push_str(&format!(
            " {defects} layout defect(s): overlapping symbols, wires drawn through symbols, or wires of different nets drawn as connected."
        ));
    }
    let mut output = ToolOutput::new(summary, result)?;
    if export_contacts > 0 {
        output = output.partial().warn("Inspect export_fields.contacts in the rendered sheet. Use design_preview with place_text to move an affected field.");
    }
    if !findings.entries.is_empty() {
        output = output.partial().warn("Use schematic_tidy for a checked whole-page relayout, or design_preview for local text and placement edits. Inspect the rendered result.");
    }
    if defects > 0 {
        output = output.partial().warn("metrics.defects lists symbol bodies drawn over each other, wires drawn through symbols, and wires of different nets which overlap or end on each other. Move the symbols or reroute the wires with design_preview, then review again.");
    }
    Ok(output)
}

/// Measures a page for previews: the full metrics and a compact summary.
pub(super) fn page_metrics(
    project: &Project,
    schematic: &Schematic,
) -> ToolResult<(SchematicMetrics, Value)> {
    let scene = SchematicScene::build(project, schematic.id(), &ColorScheme::SCHEMATIC_LIGHT)?;
    let metrics = schematic_metrics(project, &scene)?;
    let summary = json!({
        "defect_count": metrics.defects(),
        "wire_length_mm": round3(metrics.wires.total_length_mm),
        "bends": metrics.wires.bends,
        "crossings": metrics.wires.crossings,
        "labels": metrics.nets.labels,
        "split_nets": metrics.nets.split_nets,
        "pin_span_mm": round3(metrics.nets.pin_span_mm),
        "unwired_pins": metrics.nets.unwired_pins,
        "off_grid_anchors": metrics.off_grid.junctions + metrics.off_grid.labels,
    });
    Ok((metrics, summary))
}

/// The defect lists of `metrics_json` for a page.
pub(super) fn defects_json(
    project: &Project,
    schematic: &Schematic,
    metrics: &SchematicMetrics,
) -> Value {
    metrics_json(project, schematic, metrics, 0)["defects"].clone()
}

/// How the nets of `components` are drawn on a page: each net with at least
/// two placed pins lists its wire segments (pins and labels) and pins without
/// wires. `continuous` means one segment holds every placed pin.
pub(super) fn connectivity_json(
    project: &Project,
    schematic: &Schematic,
    components: &BTreeSet<ComponentInstanceId>,
) -> ToolResult<Vec<Value>> {
    page_connectivity(project, schematic, Some(components))
}

// Full reviews also include single-pin stubs, especially isolated ground pins.
fn page_connectivity(
    project: &Project,
    schematic: &Schematic,
    components: Option<&BTreeSet<ComponentInstanceId>>,
) -> ToolResult<Vec<Value>> {
    use foilfern_core::project::NetSignalId;
    let mut nets: BTreeMap<NetSignalId, Vec<(String, Option<NetSegmentId>)>> = BTreeMap::new();
    let mut touched = BTreeSet::new();
    for symbol in schematic.symbols().values() {
        for pin in symbol.pins(project.view())? {
            let Some(net) = pin.net() else { continue };
            if components.is_none_or(|set| set.contains(&symbol.component())) {
                touched.insert(net);
            }
            nets.entry(net).or_default().push((
                resolve::signal_label(project, pin.signal()),
                schematic.pin_net_segment(symbol.id(), pin.uuid()),
            ));
        }
    }
    let mut result = Vec::new();
    for net in touched {
        let pins = &nets[&net];
        if components.is_some() && pins.len() < 2 {
            continue;
        }
        let mut segments: BTreeMap<NetSegmentId, Vec<&str>> = BTreeMap::new();
        let mut unwired = Vec::new();
        for (label, segment) in pins {
            match segment {
                Some(segment) => segments.entry(*segment).or_default().push(label),
                None => unwired.push(label.as_str()),
            }
        }
        let drawn = match (segments.len(), unwired.is_empty()) {
            (1, true) => "continuous",
            (0, _) => "unwired",
            _ => "split",
        };
        unwired.sort_by(|a, b| natural_order(a, b));
        let mut segments: Vec<_> = segments
            .into_iter()
            .map(|(id, mut pins)| {
                pins.sort_by(|a, b| natural_order(a, b));
                (id, pins)
            })
            .collect();
        segments.sort_by(|(_, a), (_, b)| natural_order(a[0], b[0]));
        let segments: Vec<_> = segments
            .into_iter()
            .map(|(id, pins)| {
                let labels = schematic
                    .net_segments()
                    .get(&id)
                    .map_or(0, |s| s.labels().len());
                json!({"pins": pins, "labels": labels})
            })
            .collect();
        let mut entry =
            json!({"net": resolve::net_name(project, net), "drawn": drawn, "segments": segments});
        if !unwired.is_empty() {
            entry["unwired"] = json!(unwired);
        }
        result.push(entry);
    }
    result.sort_by(|a, b| a["net"].as_str().cmp(&b["net"].as_str()));
    Ok(result)
}

/// Compares labels such as "C2.1" and "C10.1" by their text and number runs.
fn natural_order(a: &str, b: &str) -> std::cmp::Ordering {
    fn runs(s: &str) -> Vec<(bool, &str)> {
        let mut result = Vec::new();
        let mut start = 0;
        for (i, c) in s.char_indices().skip(1) {
            let previous = s[..i]
                .chars()
                .next_back()
                .is_some_and(|p| p.is_ascii_digit());
            if c.is_ascii_digit() != previous {
                result.push((previous, &s[start..i]));
                start = i;
            }
        }
        if !s.is_empty() {
            let digit = s[start..].starts_with(|c: char| c.is_ascii_digit());
            result.push((digit, &s[start..]));
        }
        result
    }
    let (a_runs, b_runs) = (runs(a), runs(b));
    for (x, y) in a_runs.iter().zip(&b_runs) {
        let order = match (x, y) {
            ((true, x), (true, y)) => x
                .parse::<u64>()
                .ok()
                .cmp(&y.parse::<u64>().ok())
                .then_with(|| x.cmp(y)),
            ((_, x), (_, y)) => x.cmp(y),
        };
        if order.is_ne() {
            return order;
        }
    }
    a_runs.len().cmp(&b_runs.len())
}

fn round3(value: f64) -> f64 {
    // Adding zero turns a negative zero into zero.
    (value * 1000.0).round() / 1000.0 + 0.0
}

fn point3((x, y): (f64, f64)) -> Value {
    json!({ "x": round3(x), "y": round3(y) })
}

/// Page layout measurements of `schematic_review`. Lower counts, length and
/// pin span are better when comparing layouts of the same circuit.
fn metrics_json(
    project: &Project,
    schematic: &Schematic,
    metrics: &SchematicMetrics,
    annotation_overlaps: usize,
) -> Value {
    let designator = |symbol: SymbolId| {
        schematic
            .symbols()
            .get(&symbol)
            .map(|s| resolve::designator(project, s.component()))
    };
    let net = |segment: NetSegmentId| {
        schematic
            .net_segments()
            .get(&segment)
            .map(|s| resolve::net_name(project, s.net()))
    };
    let wire = |(segment, uuid): (NetSegmentId, foilfern_core::types::Uuid)| json!({ "net": net(segment), "segment": segment, "wire": uuid });
    let wires = &metrics.wires;
    let nets = &metrics.nets;
    let content = metrics.content_bounds.map(|[x0, y0, x1, y1]| {
        json!({
            "bounds_mm": [round3(x0), round3(y0), round3(x1), round3(y1)],
            "width_mm": round3(x1 - x0),
            "height_mm": round3(y1 - y0),
        })
    });
    json!({
        "symbols": metrics.symbols,
        "content": content,
        "symbol_fill": round3(metrics.symbol_fill),
        "wires": {
            "lines": wires.lines,
            "total_length_mm": round3(wires.total_length_mm),
            "longest_mm": round3(wires.longest_mm),
            "bends": wires.bends,
            "crossings": wires.crossings,
            "diagonal": wires.diagonal,
        },
        "nets": {
            "nets": nets.nets,
            "segments": nets.segments,
            "labels": nets.labels,
            "split_nets": nets.split_nets,
            "pin_span_mm": round3(nets.pin_span_mm),
            "unwired_pins": nets.unwired_pins,
        },
        "off_grid": {
            "symbols": metrics.off_grid.symbols,
            "pins": metrics.off_grid.pins,
            "junctions": metrics.off_grid.junctions,
            "labels": metrics.off_grid.labels,
        },
        "defect_count": metrics.defects(),
        "readability_issues": metrics.defects() + annotation_overlaps,
        "defects": {
            "symbol_overlaps": metrics.symbol_overlaps.iter().map(|o| json!({
                "components": [designator(o.first), designator(o.second)],
                "symbols": [o.first, o.second],
                "bounds_mm": o.bounds.map(round3),
            })).collect::<Vec<_>>(),
            "different_net_wire_overlaps": wires.different_net_overlaps.iter().map(|o| json!({
                "first": wire(o.first),
                "second": wire(o.second),
                "from": point3(o.from),
                "to": point3(o.to),
            })).collect::<Vec<_>>(),
            "wires_through_symbols": wires.through_symbols.iter().map(|c| json!({
                "wire": wire(c.wire),
                "component": designator(c.symbol),
                "symbol": c.symbol,
            })).collect::<Vec<_>>(),
            "foreign_wire_contacts": wires.foreign_contacts.iter().map(|c| json!({
                "wire": wire(c.wire),
                "touched": wire(c.touched),
                "position": point3(c.position),
            })).collect::<Vec<_>>(),
        },
    })
}

pub(super) struct AnnotationReview {
    entries: Vec<((Annotation, Annotation), Value)>,
}

impl AnnotationReview {
    pub(super) fn overlaps(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|(_, finding)| finding)
    }

    pub(super) fn changes_since(&self, baseline: Option<Self>) -> Value {
        let mut baseline: BTreeMap<_, _> = baseline
            .into_iter()
            .flat_map(|baseline| baseline.entries)
            .collect();
        let mut introduced = Vec::new();
        let mut inherited = Vec::new();
        for (pair, finding) in &self.entries {
            if baseline.remove(pair).is_some() {
                inherited.push(finding);
            } else {
                introduced.push(finding);
            }
        }
        let resolved: Vec<_> = baseline.into_values().collect();
        json!({"introduced":introduced,"inherited":inherited,"resolved":resolved})
    }
}

pub(super) fn annotation_review(
    project: &Project,
    schematic: &Schematic,
    components: &BTreeSet<ComponentInstanceId>,
    require_placed: bool,
) -> ToolResult<AnnotationReview> {
    let scene = SchematicScene::build(project, schematic.id(), &ColorScheme::SCHEMATIC_LIGHT)?;
    annotation_review_in(project, schematic, &scene, components, require_placed)
}

/// [`annotation_review`] on an already built scene of `schematic`.
pub(super) fn annotation_review_in(
    project: &Project,
    schematic: &Schematic,
    scene: &SchematicScene,
    components: &BTreeSet<ComponentInstanceId>,
    require_placed: bool,
) -> ToolResult<AnnotationReview> {
    let symbols: BTreeSet<_> = schematic
        .symbols()
        .iter()
        .filter(|(_, symbol)| components.contains(&symbol.component()))
        .map(|(id, _)| *id)
        .collect();
    let placed: BTreeSet<_> = symbols
        .iter()
        .map(|id| schematic.symbols()[id].component())
        .collect();
    if require_placed && let Some(component) = components.difference(&placed).next() {
        return Err(ToolError::invalid(format!(
            "Review component {} has no symbols on the selected sheet.",
            resolve::designator(project, *component)
        )));
    }
    let segments = schematic
        .net_segments()
        .iter()
        .filter(|(_, segment)| {
            segment
                .connected_pins()
                .iter()
                .any(|(symbol, _)| symbols.contains(symbol))
        })
        .map(|(id, _)| *id)
        .collect();
    let describe = |object| match object {
        Annotation::SymbolText(symbol, text) => {
            let placed = &schematic.symbols()[&symbol];
            let layer = placed.texts().get(&text).map(|t| t.layer().id());
            json!({"kind":"symbol_text","component":resolve::designator(project, placed.component()),"symbol":symbol,"text":text,"layer":layer})
        }
        Annotation::NetLabel(segment, label) => {
            let net = schematic.net_segments()[&segment].net();
            json!({"kind":"net_label","net":resolve::net_name(project, net),"segment":segment,"label":label})
        }
        Annotation::Wire(segment, wire) => {
            let net = schematic.net_segments()[&segment].net();
            json!({"kind":"wire","net":resolve::net_name(project, net),"segment":segment,"wire":wire})
        }
        Annotation::Text(text) => json!({"kind":"schematic_text","text":text}),
        Annotation::SymbolArtwork(symbol) => {
            let placed = &schematic.symbols()[&symbol];
            json!({"kind":"symbol_artwork","component":resolve::designator(project, placed.component()),"symbol":symbol})
        }
        Annotation::PinName(symbol, pin) | Annotation::PinNumber(symbol, pin) => {
            let placed = &schematic.symbols()[&symbol];
            let pin_label = placed
                .pin(project.view(), pin)
                .ok()
                .flatten()
                .map(|pin| resolve::signal_label(project, pin.signal()));
            let kind = if matches!(object, Annotation::PinName(..)) {
                "pin_name"
            } else {
                "pin_number"
            };
            json!({"kind":kind,"component":resolve::designator(project, placed.component()),"symbol":symbol,"pin_uuid":pin,"pin":pin_label})
        }
    };
    let scope = (!components.is_empty()).then_some((&symbols, &segments));
    let entries = annotation_overlaps(scene, scope)
        .into_iter()
        .map(
            |AnnotationOverlap {
                 first,
                 second,
                 bounds,
             }| {
                let pair = (first.min(second), first.max(second));
                (
                    pair,
                    json!({"first":describe(first),"second":describe(second),"bounds_mm":bounds}),
                )
            },
        )
        .collect();
    Ok(AnnotationReview { entries })
}

pub(crate) fn symbol_text_json(text: &Text) -> Value {
    json!({
        "uuid": text.uuid(),
        "layer": text.layer().id(),
        "text": text.text(),
        "position": views::point(text.position()),
        "rotation": deg(text.rotation()),
        "height": mm(text.height()),
        // The position is this anchor of the text box, so offsets depend on it.
        "align": text.align(),
    })
}

pub(crate) fn trace_anchor(
    p: &Project,
    board: &Board,
    position: Option<Point>,
    anchor: TraceAnchor,
) -> Value {
    let position = position.map(views::point);
    match anchor {
        TraceAnchor::Junction(j) => json!({ "junction": j, "position": position }),
        TraceAnchor::Via(v) => json!({ "via": v, "position": position }),
        TraceAnchor::Pad(pad) => json!({ "board_pad": pad, "position": position }),
        TraceAnchor::FootprintPad { device, pad } => {
            let component = ComponentInstanceId(device);
            let name = board
                .device(component)
                .and_then(|d| d.pad(&pad, p.library(), p.circuit()).ok().flatten())
                .and_then(|pv| pv.package_pad().map(|pp| pp.name().as_str().to_owned()));
            json!({
                "pad": name.map(|n| format!("{}.{n}", resolve::designator(p, component))),
                "pad_uuid": pad,
                "position": position,
            })
        }
    }
}

/// The unrouted connections (air wires) of a board, computed without
/// changing the model (the stored air wires may be outdated).
pub fn air_wires_json(p: &Project, b: &Board) -> Vec<Value> {
    air_wires_json_with_fill(p, b, None)
}

pub(crate) fn current_plane_fill(p: &Project, b: &Board) -> ToolResult<Option<PlaneFragments>> {
    if b.derived().dirty_plane_layers().is_empty() {
        return Ok(None);
    }
    let Some(job) = p.plane_job(b.id(), None)? else {
        return Ok(None);
    };
    let fill = job.run();
    fill.check()?;
    Ok(Some(fill))
}

pub(crate) fn air_wires_json_with_fill(
    p: &Project,
    b: &Board,
    fill: Option<&PlaneFragments>,
) -> Vec<Value> {
    let builder = BoardAirWiresBuilder::new(b, p.library(), p.circuit());
    let mut air_wires = Vec::new();
    for net in p.circuit().net_signals().keys() {
        let wires = match fill {
            Some(fill) => builder.build_air_wires_with_fragments(*net, &fill.planes),
            None => builder.build_air_wires(*net),
        };
        for aw in wires {
            air_wires.push(json!({
                "net": resolve::net_name(p, *net),
                "from": trace_anchor(p, b, Some(aw.p1_position()), aw.p1()),
                "to": trace_anchor(p, b, Some(aw.p2_position()), aw.p2()),
                "length": mm(*(aw.p2_position() - aw.p1_position()).length()),
            }));
        }
    }
    air_wires
}

/// A supplemental review, kept separate from upstream rule approvals.
/// An overlap of two courtyards alone need not imply a body collision.
pub(crate) fn courtyard_review(
    project: &Project,
    board: &Board,
    before: Option<(&Project, &Board)>,
) -> Value {
    use foilfern_editor::courtyard::CourtyardReview;
    let review = match CourtyardReview::inspect(project, board) {
        Ok(v) => v,
        Err(e) => return json!({"complete":false,"error":e.to_string()}),
    };
    let previous = if !review.overlaps.is_empty() {
        before.map(|(p, b)| CourtyardReview::inspect(p, b))
    } else {
        None
    };
    let mut new_pairs = 0;
    let pairs: Vec<_> = review
        .overlaps
        .iter()
        .map(|(key, extent)| {
            let introduced = previous.as_ref().and_then(|v| {
                let earlier = v.as_ref().ok()?;
                if earlier.overlaps.contains_key(key) {
                    Some(false)
                } else if earlier.truncated {
                    None
                } else {
                    Some(true)
                }
            });
            if introduced == Some(true) {
                new_pairs += 1;
            }
            json!({
                "layer":key.layer.id(),
                "devices":key.devices,
                "designators":key.devices.map(|id|resolve::designator(project,id)),
                "bounds_mm":extent.map(views::point),
                "introduced":introduced,
            })
        })
        .collect();
    let mut result = json!({
        "complete":!review.truncated && review.missing.is_empty(),
        "truncated":review.truncated,
        "pairs":pairs,
        "missing_count":review.missing.len(),
        "missing":review.missing.iter().take(24).map(|id|resolve::designator(project,*id)).collect::<Vec<_>>(),
    });
    if before.is_some() {
        result["introduced_count"] = json!(new_pairs);
        if let Some(old) = previous {
            match old {
                Ok(r) if r.truncated => result["introduced_count"] = Value::Null,
                Err(e) => {
                    result["introduced_count"] = Value::Null;
                    result["baseline_error"] = json!(e.to_string());
                }
                _ => {}
            }
        }
        if review.truncated {
            result["introduced_count"] = Value::Null;
        }
    }
    result
}

pub(crate) fn with_courtyard_warnings(mut output: ToolOutput) -> ToolOutput {
    let check = if output.result.get("board_layout").is_some() {
        &output.result["board_layout"]["courtyard_review"]
    } else {
        &output.result["courtyard_review"]
    };
    if check.get("error").is_some() {
        output =
            output.warn("Could not check the footprint courtyards. See courtyard_review.error.");
    } else if check["pairs"]
        .as_array()
        .is_some_and(|pairs| !pairs.is_empty())
    {
        output=output.warn("Overlapping footprint courtyards. Inspect courtyard_review.pairs for devices, side and bounds. Separate from native DRC.");
    }
    output
}

/// `board_get`.
pub fn board_get(session: &Session, args: BoardGetArgs) -> ToolResult<ToolOutput> {
    let p = session.project()?.project();
    let (index, _, b) = resolve::board(p, args.board.as_deref())?;
    let include_pads = args.include_pads.unwrap_or(true);
    let settings = b.settings();

    let mut outlines = Vec::new();
    let mut polygons = Vec::new();
    for poly in b.polygons().values() {
        if poly.layer().is_board_edge() {
            outlines.push(json!({
                "uuid": poly.uuid(),
                "layer": poly.layer().id(),
                "path": views::path(poly.path()),
            }));
        } else {
            polygons.push(json!({
                "uuid": poly.uuid(),
                "layer": poly.layer().id(),
                "path": views::path(poly.path()),
                "line_width": mm(poly.line_width()),
                "filled": poly.is_filled(),
            }));
        }
    }

    let mut net_ties = Vec::new();
    for tie in foilfern_core::project::board::net_tie::NetTieGroup::read(p, b)? {
        let bridges = tie.bridges(p, b)?;
        let mut names = Vec::new();
        if let Some(dev) = b.devices().get(&tie.component)
            && dev.lib_footprint() == tie.footprint
        {
            for pad in dev
                .pads(p.library(), p.circuit())?
                .into_iter()
                .filter(|pad| tie.pads.contains(&pad.uuid()))
            {
                names.push(json!({"pad":pad.name_or_uuid(),"uuid":pad.uuid(),"net":pad.net().map(|n|resolve::net_name(p,n))}));
            }
        }
        net_ties.push(json!({"device":tie.component,"designator":resolve::designator(p,tie.component),"pads":names,
            "bridges":bridges.iter().map(|g|json!({"polygon":g.polygon,"layer":g.layer.id()})).collect::<Vec<_>>(),"active":!bridges.is_empty()}));
    }
    let mut devices = Vec::new();
    for d in b.devices().values() {
        devices.push(device_json(p, b, d, include_pads)?);
    }

    let mut standalone_pads = Vec::new();
    let mut traces = Vec::new();
    let mut vias = Vec::new();
    for seg in b.net_segments().values() {
        let net = seg.net().map(|n| resolve::net_name(p, n));
        if include_pads {
            for item in seg.pads().values() {
                let pad = item.pad();
                let mut value = views::pad_geometry(pad, pad.position(), pad.rotation());
                value["uuid"] = json!(item.uuid());
                value["segment"] = json!(seg.uuid());
                value["net"] = json!(net);
                value["locked"] = json!(item.locked());
                standalone_pads.push(value);
            }
        }
        for t in seg.traces().values() {
            let p1 = b.anchor_position(seg, t.p1(), p.library(), p.circuit());
            let p2 = b.anchor_position(seg, t.p2(), p.library(), p.circuit());
            traces.push(json!({
                "uuid": t.uuid(),
                "segment": seg.uuid(),
                "net": net,
                "layer": t.layer().id(),
                "width": mm(t.width()),
                "from": trace_anchor(p, b, p1, t.p1()),
                "to": trace_anchor(p, b, p2, t.p2()),
            }));
        }
        for v in seg.vias().values() {
            let properties = b.via_properties(v, seg.net(), p.circuit());
            vias.push(json!({
                "uuid": v.uuid(),
                "segment": seg.uuid(),
                "net": net,
                "position": views::point(v.position()),
                "drill": v.drill_diameter().map(mm),
                "size": v.size().map(mm),
                "effective_drill": mm(properties.drill_diameter),
                "effective_size": mm(properties.size),
                "start_layer": v.start_layer().id(),
                "end_layer": v.end_layer().id(),
            }));
        }
    }

    let fill = current_plane_fill(p, b)?;
    let planes: Vec<Value> = b
        .planes()
        .values()
        .map(|pl| {
            json!({
                "uuid": pl.uuid(),
                "net": pl.net().map(|n| resolve::net_name(p, n)),
                "layer": pl.layer().id(),
                "outline": views::path(pl.outline()),
                "min_width": mm(pl.min_width()),
                "min_clearance": mm(pl.min_clearance_to_copper()),
                "connect_style": pl.connect_style().to_str(),
                "priority": pl.priority(),
                "keep_islands": pl.keep_islands(),
                "fragments": match &fill {
                    Some(fill) => fill.planes.get(&pl.id()).map_or(0, Vec::len),
                    None => b.derived().fragments_of(pl.id()).len(),
                },
            })
        })
        .collect();

    let air_wires = air_wires_json_with_fill(p, b, fill.as_ref());

    let summary = format!(
        "Board {index} \"{}\": {} copper layers, {} device(s), {} trace(s), {} via(s), {} plane(s), \
         {} unrouted connection(s).",
        b.name().as_str(),
        settings.inner_layer_count + 2,
        devices.len(),
        traces.len(),
        vias.len(),
        planes.len(),
        air_wires.len()
    );
    ToolOutput::new(
        summary,
        json!({
            "index": index,
            "uuid": b.uuid(),
            "name": b.name().as_str(),
            "copper_layers": settings.inner_layer_count + 2,
            "thickness": mm(settings.pcb_thickness),
            "outlines": outlines,
            "other_polygons": polygons.len(),
            "polygons": polygons,
            "devices": devices,
            "standalone_pads": include_pads.then_some(standalone_pads),
            "net_ties": net_ties,
            "courtyard_review":courtyard_review(p,b,None),
            "traces": traces,
            "vias": vias,
            "planes": planes,
            "air_wires": air_wires,
            "zones": b.zones().len(),
            "keepouts": super::keepout::keepouts(b),
            "holes": b.holes().len(),
            "stroke_texts": b.stroke_texts().len(),
        }),
    )
    .map(|mut output| {
        // Directions are never guessed; say once how to declare them.
        if output.result["devices"]
            .as_array()
            .is_some_and(|d| d.iter().any(|d| d["connector_orientation"]["status"] == "unknown"))
        {
            output.result["connector_orientation_hint"] = json!(
                "Devices with connector_orientation.status unknown have no declared mating direction. For a connector, set the string attribute FOILFERN_CONNECTOR_MATING_DIRECTION to +x, -x, +y or -y (footprint axes, from the body toward the plug) with component_update attributes, then read board_get again for board_vector."
            );
        }
        with_courtyard_warnings(output)
    })
}

#[cfg(test)]
mod tests {
    use super::natural_order;

    #[test]
    fn natural_order_compares_number_runs() {
        let mut labels = vec!["C10.1", "C2.1", "R1.2", "C2.10", "C2.2", "U2.DEC1", "C1"];
        labels.sort_by(|a, b| natural_order(a, b));
        assert_eq!(
            labels,
            ["C1", "C2.1", "C2.2", "C2.10", "C10.1", "R1.2", "U2.DEC1"]
        );
    }
}
