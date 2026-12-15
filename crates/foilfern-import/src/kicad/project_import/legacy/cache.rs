//! Resolve legacy instance library IDs in the project cache. Keep only
//! referenced definitions when constructing an embedded symbol library.

use super::*;

pub(in super::super) struct Cache(BTreeMap<String, Vec<String>>);

impl Cache {
    pub(in super::super) fn open(path: &Path) -> Result<Self> {
        let mut name = path
            .file_stem()
            .ok_or_else(|| invalid("Missing legacy schematic name."))?
            .to_os_string();
        name.push("-cache.lib");
        let path = path.with_file_name(name);
        let text = std::fs::read_to_string(&path).map_err(|e| {
            invalid(format!(
                "Legacy KiCad schematics need the matching symbol cache {}: {e}",
                path.display()
            ))
        })?;
        let mut definitions = BTreeMap::new();
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if !line.starts_with("DEF ") {
                continue;
            }
            let def = words(line)?;
            let mut names = vec![def.arg(1)?.trim_start_matches('~').to_owned()];
            let mut fields = vec![line.to_owned()];
            for child in block(&mut lines, "ENDDEF")? {
                if let Some(values) = child.strip_prefix("ALIAS ") {
                    names.extend(values.split_whitespace().map(str::to_owned));
                }
                fields.push(child.to_owned());
            }
            for name in names {
                definitions.insert(name, fields.clone());
            }
        }
        Ok(Self(definitions))
    }

    pub(super) fn get(&self, id: &str) -> Result<Node> {
        let name = id.rsplit(':').next().unwrap_or(id);
        let rows = self
            .0
            .get(&id.replace(':', "_"))
            .or_else(|| self.0.get(id))
            .or_else(|| self.0.get(name))
            .ok_or_else(|| invalid(format!("Missing KiCad cache symbol '{id}'.")))?;
        let definition = words(&rows[0])?;
        let mut root = vec![Node::string(id)];
        // Library fields use y-up coordinates. Instance properties are
        // read independently in sheet space.
        for row in rows.iter().skip(1).take_while(|s| s.trim() != "DRAW") {
            if !row.starts_with("F0 ") && !row.starts_with("F1 ") {
                continue;
            }
            let f = words(row)?;
            let key = if f.arg(0)? == "F0" {
                "Reference"
            } else {
                "Value"
            };
            let rotation = if f.arg(5)? == "V" { 90 } else { 0 };
            root.push(list(
                "property",
                [
                    Node::string(key),
                    Node::string(f.arg(1)?),
                    f.at(2, rotation)?,
                    effects(f.dim(4)?, f.arg(6)? != "V", f.arg(7)?, f.arg(8)?),
                ],
            ));
        }
        if !root
            .iter()
            .any(|n| n.child("@0").is_some_and(|v| v.value() == Ok("Reference")))
        {
            root.push(list(
                "property",
                [
                    Node::string("Reference"),
                    Node::string(definition.arg(2)?),
                    effects(1.27, true, "", ""),
                ],
            ));
        }
        if definition.arg(9)? == "P" {
            root.push(list("power", []));
        }
        let mut pin_names = vec![field("offset", definition.dim(4)?)];
        if definition.arg(6)? == "N" {
            pin_names.push(field("hide", "yes"));
        }
        if definition.arg(5)? == "N" {
            root.push(list("pin_numbers", [field("hide", "yes")]));
        }
        root.push(list("pin_names", pin_names));
        let mut gates = BTreeMap::<(i32, i32), Vec<Node>>::new();
        let mut drawing = false;
        for line in &rows[1..] {
            match line.trim() {
                "DRAW" => {
                    drawing = true;
                    continue;
                }
                "ENDDRAW" => break,
                "" => continue,
                _ if !drawing => continue,
                _ => {}
            }
            let data = words(line)?;
            let a = data.as_slice();
            let (unit, style, node) = match a.arg(0)? {
                "X" => (a.int(9)?, a.int(10)?, pin(a)?),
                "P" => {
                    let n = usize::try_from(a.int(1)?)
                        .map_err(|_| invalid("Invalid KiCad polyline length."))?;
                    if n < 2 || n > (a.len().saturating_sub(5)) / 2 {
                        return Err(invalid("Invalid KiCad polyline."));
                    }
                    let points = (0..n)
                        .map(|i| a.xy("xy", 5 + 2 * i))
                        .collect::<Result<Vec<_>>>()?;
                    (
                        a.int(2)?,
                        a.int(3)?,
                        list(
                            "polyline",
                            [
                                list("pts", points),
                                stroke(a.dim(4)?),
                                fill(a.get(5 + n * 2)),
                            ],
                        ),
                    )
                }
                "S" => (
                    a.int(5)?,
                    a.int(6)?,
                    list(
                        "rectangle",
                        [
                            a.xy("start", 1)?,
                            a.xy("end", 3)?,
                            stroke(a.dim(7)?),
                            fill(a.get(8)),
                        ],
                    ),
                ),
                "C" => (
                    a.int(4)?,
                    a.int(5)?,
                    list(
                        "circle",
                        [
                            a.xy("center", 1)?,
                            field("radius", a.dim(3)?),
                            stroke(a.dim(6)?),
                            fill(a.get(7)),
                        ],
                    ),
                ),
                "A" => {
                    let center = (a.dim(1)?, a.dim(2)?);
                    let radius = a.dim(3)?;
                    let start = f64::from(a.int(4)?) / 10.;
                    let end = f64::from(a.int(5)?) / 10.;
                    let sweep = (end - start).rem_euclid(360.);
                    let sweep = if sweep > 180. { sweep - 360. } else { sweep };
                    let point = |tag: &str, theta: f64| {
                        list(
                            tag,
                            [
                                token(center.0 + radius * libm::cos(theta.to_radians())),
                                token(center.1 + radius * libm::sin(theta.to_radians())),
                            ],
                        )
                    };
                    let (from, to) = if a.len() >= 14 {
                        (a.xy("start", 10)?, a.xy("end", 12)?)
                    } else {
                        (point("start", start), point("end", end))
                    };
                    (
                        a.int(6)?,
                        a.int(7)?,
                        list(
                            "arc",
                            [
                                from,
                                point("mid", start + sweep / 2.),
                                to,
                                stroke(a.dim(8)?),
                                fill(a.get(9)),
                            ],
                        ),
                    )
                }
                "T" => (
                    a.int(6)?,
                    a.int(7)?,
                    list(
                        "text",
                        [
                            Node::string(a.arg(8)?.replace('~', " ")),
                            a.at(2, a.int(1)? / 10)?,
                            effects(a.dim(4)?, false, "", ""),
                        ],
                    ),
                ),
                other => {
                    return Err(invalid(format!(
                        "Unsupported KiCad cache graphic '{other}' in {id}."
                    )));
                }
            };
            gates.entry((unit, style)).or_default().push(node);
        }
        if gates.is_empty() {
            gates.insert((1, 1), Vec::new());
        }
        for ((unit, style), children) in gates {
            root.push(list(
                "symbol",
                std::iter::once(Node::string(format!("{name}_{unit}_{style}"))).chain(children),
            ));
        }
        Ok(list("symbol", root))
    }
}
fn stroke(width: f64) -> Node {
    list("stroke", [field("width", width), field("type", "default")])
}
fn fill(s: Option<&String>) -> Node {
    list(
        "fill",
        [field(
            "type",
            match s.map(String::as_str) {
                Some("F") => "outline",
                Some("f") => "background",
                _ => "none",
            },
        )],
    )
}
fn pin(a: &[String]) -> Result<Node> {
    let typ = match a.arg(11)? {
        "I" => "input",
        "O" => "output",
        "B" => "bidirectional",
        "T" => "tri_state",
        "P" => "passive",
        "U" => "unspecified",
        "W" => "power_in",
        "w" => "power_out",
        "C" => "open_collector",
        "E" => "open_emitter",
        "N" => "no_connect",
        v => return Err(invalid(format!("Unknown legacy pin type {v}."))),
    };
    let angle = match a.arg(6)? {
        "R" => 0,
        "U" => 90,
        "L" => 180,
        "D" => 270,
        v => return Err(invalid(format!("Unknown legacy pin orientation {v}."))),
    };
    let code = a.get(12).map_or("", String::as_str);
    let shape = match code.trim_start_matches('N') {
        "I" => "inverted",
        "C" => "clock",
        "CI" | "IC" => "inverted_clock",
        "L" => "input_low",
        "CL" => "clock_low",
        "V" => "output_low",
        "F" => "edge_clock_high",
        "X" => "non_logic",
        _ => "line",
    };
    let mut items = vec![
        token(typ),
        token(shape),
        a.at(3, angle)?,
        field("length", a.dim(5)?),
        list(
            "name",
            [Node::string(a.arg(1)?), effects(a.dim(8)?, false, "", "")],
        ),
        list(
            "number",
            [Node::string(a.arg(2)?), effects(a.dim(7)?, false, "", "")],
        ),
    ];
    if code.starts_with('N') {
        items.push(field("hide", "yes"));
    }
    Ok(list("pin", items))
}
