//! KiCad 4/5 Eeschema records, normalized into the same structures as
//! current projects. Reference: eeschema/sch_io/kicad_legacy (KiCad).
//! The available KiCad parsers did not supply these legacy cache and
//! instance-path records to the existing native symbol converter.

use std::collections::BTreeMap;
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use foilfern_core::serialization::{List, SExpression as Node};

use super::{Result, invalid};

mod cache;
pub(super) use cache::Cache;

fn list(name: &str, children: impl IntoIterator<Item = Node>) -> Node {
    let mut v = List::new(name);
    v.children_mut().extend(children);
    Node::List(v)
}

fn token(s: impl ToString) -> Node {
    Node::token(s.to_string())
}
fn field(key: &str, value: impl ToString) -> Node {
    list(key, [token(value)])
}
fn property(key: &str, value: &str) -> Node {
    list("property", [Node::string(key), Node::string(value)])
}
fn words(line: &str) -> Result<Vec<String>> {
    let mut result = vec![];
    let mut chars = line.trim().chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        let mut value = String::new();
        let mut quoted = false;
        while let Some(c) = chars.next() {
            if quoted && c == '\\' && matches!(chars.peek(), Some('"' | '\\')) {
                if let Some(escaped) = chars.next() {
                    value.push(escaped);
                }
            } else if c == '"' {
                quoted = !quoted;
            } else if c.is_whitespace() && !quoted {
                break;
            } else {
                value.push(c);
            }
        }
        if quoted {
            return Err(invalid("Unterminated string in legacy KiCad file."));
        }
        result.push(value);
    }
    Ok(result)
}

trait Record {
    fn arg(&self, index: usize) -> Result<&str>;
    fn int(&self, index: usize) -> Result<i32> {
        self.arg(index)?
            .parse()
            .map_err(|_| invalid(format!("Invalid integer in legacy KiCad field {index}.")))
    }
    fn dim(&self, index: usize) -> Result<f64> {
        Ok(f64::from(self.int(index)?) * 0.0254)
    }
    fn xy(&self, tag: &str, index: usize) -> Result<Node> {
        Ok(list(
            tag,
            [token(self.dim(index)?), token(self.dim(index + 1)?)],
        ))
    }
    fn at(&self, index: usize, rotation: i32) -> Result<Node> {
        Ok(list(
            "at",
            [
                token(self.dim(index)?),
                token(self.dim(index + 1)?),
                token(rotation),
            ],
        ))
    }
}

impl Record for [String] {
    fn arg(&self, index: usize) -> Result<&str> {
        self.get(index)
            .map(String::as_str)
            .ok_or_else(|| invalid(format!("Missing legacy KiCad field {index}.")))
    }
}

fn effects(size: f64, hide: bool, h: &str, v: &str) -> Node {
    let mut children = vec![list("font", [list("size", [token(size), token(size)])])];
    if hide {
        children.push(field("hide", "yes"));
    }
    let mut just = vec![];
    match h {
        "L" => just.push(token("left")),
        "R" => just.push(token("right")),
        _ => {}
    }
    match v.chars().next() {
        Some('T') => just.push(token("top")),
        Some('B') => just.push(token("bottom")),
        _ => {}
    }
    if !just.is_empty() {
        children.push(list("justify", just));
    }
    list("effects", children)
}

fn block<'a>(lines: &mut std::str::Lines<'a>, end: &str) -> Result<Vec<&'a str>> {
    let mut result = Vec::new();
    for line in lines.by_ref() {
        if line.trim() == end {
            return Ok(result);
        }
        result.push(line);
    }
    Err(invalid(format!("Missing {end} in legacy schematic.")))
}

fn component(lines: &[&str], instance_path: &str) -> Result<(String, Node)> {
    let mut source = None;
    let mut loc = None;
    let mut unit = None;
    let mut style = None;
    let mut stamp = None;
    let mut matrix = None;
    let mut fields = Vec::new();
    let mut aliases = BTreeMap::new();
    for line in lines {
        let a = words(line)?;
        let Some(tag) = a.first() else {
            continue;
        };
        match tag.as_str() {
            "L" => source = Some(a.arg(1)?.to_owned()),
            "P" => loc = Some(a),
            "U" => {
                unit = Some(a.int(1)?);
                style = Some(a.int(2)?);
                stamp = Some(a.arg(3)?.to_owned());
            }
            "F" => fields.push(a),
            "AR" => {
                let attr = |key: &str| {
                    a.iter()
                        .find_map(|v| v.strip_prefix(key))
                        .map(str::to_owned)
                };
                if let (Some(path), Some(reference)) = (attr("Path="), attr("Ref=")) {
                    aliases.insert(path, (reference, attr("Part=")));
                }
            }
            _ if a.len() == 4 && tag.parse::<i32>().is_ok() => matrix = Some(a),
            _ => {}
        }
    }
    let m = matrix.ok_or_else(|| invalid("Missing KiCad component transform."))?;
    let [a, b, c, d] = [m.int(0)?, m.int(1)?, m.int(2)?, m.int(3)?];
    if [a, b, c, d].iter().any(|v| !(-1..=1).contains(v))
        || a * a + b * b != 1
        || c * c + d * d != 1
        || a * c + b * d != 0
    {
        return Err(invalid("Invalid KiCad orientation matrix."));
    }
    // Legacy maps library y-up to sheet y-down. Undo that reflection before
    // expressing the placement as a native rotation and optional mirror.
    let flip = a * d - b * c > 0;
    let (x, y) = if flip { (-a, c) } else { (a, -c) };
    let angle = match (x, y) {
        (1, 0) => 0,
        (0, 1) => 90,
        (-1, 0) => 180,
        _ => 270,
    };
    let source = source.ok_or_else(|| invalid("Missing KiCad component type."))?;
    let alias = stamp
        .as_ref()
        .and_then(|id| aliases.get(&format!("{instance_path}/{id}")));
    let unit = alias
        .and_then(|(_, part)| part.as_deref()?.parse().ok())
        .or(unit)
        .ok_or_else(|| invalid("Missing KiCad component unit."))?;
    let mut node = vec![
        list("lib_id", [Node::string(&source)]),
        field("unit", unit),
        field("convert", style.unwrap_or(1)),
        loc.ok_or_else(|| invalid("Missing KiCad component position."))?
            .at(1, if flip { -angle } else { angle })?,
    ];
    if flip {
        node.push(field("mirror", "y"));
    }
    for f in fields {
        let key = match f.int(1)? {
            0 => "Reference",
            1 => "Value",
            2 => "Footprint",
            3 => "Datasheet",
            _ => continue,
        };
        let value = if key == "Reference" {
            alias.map(|(r, _)| r.as_str()).unwrap_or(f.arg(2)?)
        } else {
            f.arg(2)?
        };
        let angle = if f.arg(3)? == "V" { 90 } else { 0 };
        node.push(list(
            "property",
            [
                Node::string(key),
                Node::string(value),
                f.at(4, angle)?,
                effects(f.dim(6)?, f.arg(7)? != "0000", f.arg(8)?, f.arg(9)?),
            ],
        ));
    }
    Ok((source, list("symbol", node)))
}

fn sheet(lines: &[&str]) -> Result<Node> {
    let mut children = Vec::new();
    for line in lines {
        let a = words(line)?;
        let Some(t) = a.first() else {
            continue;
        };
        match t.as_str() {
            "S" => {
                children.push(a.xy("at", 1)?);
                children.push(a.xy("size", 3)?);
            }
            "U" => children.push(field("uuid", a.arg(1)?)),
            "F0" => children.push(property("Sheetname", a.arg(1)?)),
            "F1" => children.push(property("Sheetfile", a.arg(1)?)),
            pin if pin.starts_with('F') => {
                let angle = match a.arg(3)? {
                    "R" => 0,
                    "T" => 90,
                    "L" => 180,
                    "B" => 270,
                    _ => return Err(invalid("Invalid sheet port side.")),
                };
                children.push(list(
                    "pin",
                    [
                        Node::string(a.arg(1)?),
                        token(direction(a.arg(2)?)),
                        a.at(4, angle)?,
                        effects(a.dim(6)?, false, "", ""),
                    ],
                ));
            }
            _ => {}
        }
    }
    Ok(list("sheet", children))
}

fn direction(s: &str) -> &'static str {
    match s {
        "I" | "Input" => "input",
        "O" | "Output" => "output",
        "T" | "3State" => "tri_state",
        "B" | "BiDi" => "bidirectional",
        _ => "passive",
    }
}

fn bitmap(lines: &[&str]) -> Result<Node> {
    let mut children = vec![];
    let mut in_data = false;
    let mut bytes = Vec::new();
    for line in lines {
        match line.trim() {
            "Data" => in_data = true,
            "EndData" => in_data = false,
            _ if in_data => {
                for word in line.split_whitespace() {
                    bytes.push(
                        u8::from_str_radix(word, 16)
                            .map_err(|_| invalid("Bad image data in legacy KiCad schematic."))?,
                    );
                }
            }
            _ => {
                let a = words(line)?;
                match a.first().map(String::as_str) {
                    Some("Pos") => children.push(a.at(1, 0)?),
                    Some("Scale") => children.push(field("scale", a.arg(1)?)),
                    _ => {}
                }
            }
        }
    }
    children.push(list("data", [Node::string(STANDARD.encode(bytes))]));
    Ok(list("image", children))
}

pub(super) fn parse(path: &Path, cache: &Cache, instance: &str) -> Result<Node> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| invalid(format!("Cannot read {}: {e}", path.display())))?;
    let mut lines = text.lines();
    if !lines.next().is_some_and(|s| {
        s.trim_start_matches('\u{feff}')
            .starts_with("EESchema Schematic File Version ")
    }) {
        return Err(invalid("Expected a legacy KiCad Eeschema .sch file."));
    }
    let mut entries = vec![];
    let mut symbols = BTreeMap::new();
    let mut done = false;
    while let Some(line) = lines.next() {
        match line.trim() {
            "$EndSCHEMATC" => {
                done = true;
                break;
            }
            "$Comp" => {
                let (id, cmp) = component(&block(&mut lines, "$EndComp")?, instance)?;
                if !symbols.contains_key(&id) {
                    symbols.insert(id.clone(), cache.get(&id)?);
                }
                entries.push(cmp);
            }
            "$Sheet" => entries.push(sheet(&block(&mut lines, "$EndSheet")?)?),
            "$Bitmap" => entries.push(bitmap(&block(&mut lines, "$EndBitmap")?)?),
            line if line.starts_with("Wire Wire Line") || line.starts_with("Wire Notes Line") => {
                let a = words(
                    lines
                        .next()
                        .ok_or_else(|| invalid("Missing KiCad line points."))?,
                )?;
                let kind = if line.starts_with("Wire Wire") {
                    "wire"
                } else {
                    "polyline"
                };
                entries.push(list(kind, [list("pts", [a.xy("xy", 0)?, a.xy("xy", 2)?])]));
            }
            line if line.starts_with("Text ") => {
                let a = words(line)?;
                let value = lines
                    .next()
                    .ok_or_else(|| invalid("Missing legacy KiCad text."))?;
                let kind = match a.arg(1)? {
                    "Label" => "label",
                    "GLabel" => "global_label",
                    "HLabel" => "hierarchical_label",
                    "Notes" => "text",
                    other => {
                        return Err(invalid(format!(
                            "Unsupported legacy KiCad text type {other}."
                        )));
                    }
                };
                // KiCad stores the facing edge for global and hierarchical ports.
                let port = matches!(kind, "hierarchical_label" | "global_label");
                let rotation = match a.int(4)? {
                    0 if port => 180,
                    2 if port => 0,
                    0 => 0,
                    1 => 90,
                    2 => 180,
                    3 => 270,
                    _ => return Err(invalid("Invalid text orientation.")),
                };
                let mut fields = vec![
                    Node::string(value.replace("\\n", "\n")),
                    a.at(2, rotation)?,
                    effects(a.dim(5)?, false, "L", ""),
                ];
                if matches!(kind, "hierarchical_label" | "global_label") {
                    fields.push(field("shape", direction(a.arg(6)?)));
                }
                entries.push(list(kind, fields));
            }
            line if line.starts_with("Connection ") || line.starts_with("NoConn ") => {
                let kind = if line.starts_with("Connection ") {
                    "junction"
                } else {
                    "no_connect"
                };
                entries.push(list(kind, [words(line)?.xy("at", 2)?]));
            }
            line if line.starts_with("Wire Bus")
                || line.starts_with("Entry ")
                || line.starts_with("Bus ") =>
            {
                return Err(invalid(
                    "KiCad bus import requires explicit member resolution.",
                ));
            }
            _ => {}
        }
    }
    if !done {
        return Err(invalid("Incomplete legacy KiCad schematic."));
    }
    entries.push(list("lib_symbols", symbols.into_values()));
    Ok(list("kicad_sch", entries))
}
