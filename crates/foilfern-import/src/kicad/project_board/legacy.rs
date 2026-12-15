//! Normalize old .kicad_pcb module records in memory. Format reference:
//! KiCad pcbnew/pcb_io/kicad_sexpr/pcb_io_kicad_sexpr_parser.cpp.
//! The library parser already understands the geometry; project layer
//! aliases, keywords and net-class tables need the board's surrounding data.

use super::*;
use serde_json::json;

pub(super) fn normalize(root: &mut SExpression) -> Result<()> {
    let version = root
        .child("version/@0")
        .map(i32::from_sexpression)
        .transpose()?
        .unwrap_or(i32::MAX);
    let aliases: BTreeMap<String, String> = root
        .required_child("layers")?
        .children()
        .iter()
        .filter_map(SExpression::as_list)
        .filter_map(|l| {
            let id = l.name().parse::<usize>().ok()?;
            let token = l.children().iter().find_map(|v| v.value().ok())?;
            let normal = match id {
                0 => "F.Cu".to_owned(),
                31 => "B.Cu".to_owned(),
                1..=30 => format!("In{id}.Cu"),
                _ => return None,
            };
            (!token.ends_with(".Cu") && version < 20210606).then(|| (token.to_owned(), normal))
        })
        .collect();
    if !aliases.is_empty() {
        normalize_layers(root, &aliases)?;
    }
    let entries = root
        .as_list_mut()
        .ok_or(Error::Logic("not a board"))?
        .children_mut();
    for child in entries {
        if !matches!(child.name(), Ok("module" | "footprint")) {
            continue;
        }
        let old = child.name() == Ok("module");
        let list = child.as_list_mut().ok_or(Error::Logic("not a footprint"))?;
        list.set_name("footprint");
        if old {
            for item in list.children_mut() {
                if item.name() == Ok("fp_poly") && item.child("fill").is_none() {
                    item.as_list_mut()
                        .ok_or(Error::Logic("missing polygon list"))?
                        .append_list("fill")
                        .push(SExpression::token("yes"));
                }
            }
        }
        if version <= 20220815
            && child.child("net_tie_pad_groups").is_none()
            && child
                .child("tags/@0")
                .and_then(|n| n.value().ok())
                .is_some_and(|v| v.starts_with("net tie"))
        {
            let pins = child
                .children_named("pad")
                .filter_map(|p| p.child("@0")?.value().ok())
                .filter(|v| !v.is_empty())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(",");
            if !pins.is_empty() {
                child
                    .as_list_mut()
                    .ok_or(Error::Logic("not a footprint"))?
                    .append_list("net_tie_pad_groups")
                    .push(SExpression::string(pins));
            }
        }
    }
    Ok(())
}

fn normalize_layers(node: &mut SExpression, aliases: &BTreeMap<String, String>) -> Result<()> {
    let Some(list) = node.as_list_mut() else {
        return Ok(());
    };
    let applies = matches!(list.name(), "layer" | "layers") || list.name().parse::<u32>().is_ok();
    for sub in list.children_mut() {
        if applies && let Some(v) = sub.value().ok().and_then(|v| aliases.get(v)) {
            sub.set_value(v.clone())?;
        } else if sub.is_list() {
            normalize_layers(sub, aliases)?;
        }
    }
    Ok(())
}

pub(super) fn rules(root: &SExpression, path: &FilePath) -> Result<Value> {
    let Some(setup) = root.child("setup") else {
        return Ok(Value::Null);
    };
    if root.child("net_class").is_none() && setup.child("trace_min").is_none() {
        return Ok(Value::Null);
    }
    let mut classes = vec![];
    let mut assignments = vec![];
    for n in root.children_named("net_class") {
        let name = n.required_child("@0")?.value()?;
        let mut class = json!({"name":name});
        for (src, dst) in [
            ("trace_width", "track_width"),
            ("clearance", "clearance"),
            ("via_drill", "via_drill"),
            ("via_dia", "via_diameter"),
        ] {
            if let Some(v) = n.child(src) {
                class[dst] = json!(v.child_value::<f64>("@0")?);
            }
        }
        for net in n.children_named("add_net") {
            assignments.push(json!({"pattern":net.required_child("@0")?.value()?,"netclass":name}));
        }
        classes.push(class);
    }
    let mut drc = json!({});
    for (src, dst) in [
        ("trace_clearance", "min_clearance"),
        ("trace_min", "min_track_width"),
        ("via_min_drill", "min_through_hole_diameter"),
        ("edge_clearance", "min_copper_edge_clearance"),
    ] {
        if let Some(value) = setup.child(src) {
            let x = value.child_value::<f64>("@0")?;
            if x >= 0. {
                drc[dst] = json!(x);
            }
        }
    }
    // KiCad 5 stored a minimum via diameter and drill, without a
    // separate annular-ring rule. Use their nominal pair for native DRC.
    if let (Some(diameter), Some(drill)) =
        (setup.child("via_min_size"), setup.child("via_min_drill"))
    {
        let ring = (diameter.child_value::<f64>("@0")? - drill.child_value::<f64>("@0")?) / 2.;
        if ring > 0. {
            drc["min_via_annular_width"] = json!(ring);
        }
    }
    let sibling = path.as_path().with_extension("pro");
    if sibling.is_file() {
        let mut pcbnew = false;
        let text = std::fs::read_to_string(&sibling)
            .map_err(|e| invalid(format!("Cannot read {}: {e}", sibling.display())))?;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                pcbnew = line == "[pcbnew]";
            }
            if pcbnew && let Some(v) = line.strip_prefix("MinHoleToHole=") {
                drc["min_hole_to_hole"] = json!(
                    v.parse::<f64>()
                        .map_err(|_| invalid("Invalid MinHoleToHole."))?
                );
            }
        }
    }
    Ok(
        json!({"net_settings":{"classes":classes,"netclass_patterns":assignments},"board":{"design_settings":{"rules":drc}}}),
    )
}
