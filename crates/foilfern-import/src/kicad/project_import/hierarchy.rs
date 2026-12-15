//! Read the KiCad sheet instance tree, resolving repeated child sheets
//! independently. The native format stores the resulting pages as peers.
//! File format reference: KiCad Eeschema sheet and symbol instances.

use super::*;
use std::path::PathBuf;

pub(super) struct Page {
    pub root: SExpression,
    pub path: FilePath,
    pub name: String,
    pub scope: String,
    pub children: Vec<usize>,
    pub legacy: bool,
}

pub(super) fn open(path: &FilePath) -> Result<Vec<Page>> {
    let legacy = path
        .as_path()
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("sch"));
    let cache = legacy
        .then(|| legacy::Cache::open(path.as_path()))
        .transpose()?;
    let mut pages = Vec::new();
    load(
        &mut pages,
        &mut BTreeSet::new(),
        cache.as_ref(),
        path.clone(),
        String::new(),
        String::new(),
    )?;
    Ok(pages)
}

fn load(
    pages: &mut Vec<Page>,
    stack: &mut BTreeSet<PathBuf>,
    cache: Option<&legacy::Cache>,
    path: FilePath,
    scope: String,
    instance: String,
) -> Result<usize> {
    let source = path.as_path();
    let real = std::fs::canonicalize(source)
        .map_err(|e| invalid(format!("Cannot open sheet {}: {e}", source.display())))?;
    if stack.len() >= 64 || pages.len() >= 1024 || !stack.insert(real.clone()) {
        return Err(invalid(format!(
            "Cyclic or excessive KiCad sheet hierarchy at {}.",
            path.to_native()
        )));
    }
    let mut root = if let Some(cache) = cache {
        legacy::parse(source, cache, &instance)?
    } else {
        read_root(&path, "kicad_sch")?
    };
    for kind in ["bus", "bus_entry"] {
        if root.child(kind).is_some() {
            return Err(invalid(format!(
                "KiCad schematic '{kind}' is unsupported in this import."
            )));
        }
    }
    let instance = if cache.is_none() && instance.is_empty() {
        root.child("uuid/@0")
            .and_then(|v| v.value().ok())
            .map_or(instance, |id| format!("/{id}"))
    } else {
        instance
    };
    if cache.is_none() {
        resolve_instances(&mut root, &instance)?;
    }
    let folder = source
        .parent()
        .ok_or_else(|| invalid("Invalid KiCad sheet directory."))?;
    let id = pages.len();
    let name = scope
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(path.basename())
        .to_owned();
    let mut child_names = BTreeSet::new();
    let mut files = Vec::new();
    for sheet in root.children_named("sheet") {
        let name = property(sheet, "Sheetname")
            .or_else(|| property(sheet, "Sheet name"))
            .or_else(|| property(sheet, "Sheet Name"))
            .ok_or_else(|| invalid("Missing KiCad sheet name."))?;
        let file = property(sheet, "Sheetfile")
            .or_else(|| property(sheet, "Sheet file"))
            .or_else(|| property(sheet, "Sheet File"))
            .ok_or_else(|| invalid(format!("Missing KiCad sheet file for {name}.")))?;
        if name.is_empty() || !child_names.insert(name) {
            return Err(invalid(format!("Ambiguous sheet name '{name}'.")));
        }
        let filename = file.replace('\\', "/");
        let target = folder.join(&filename);
        let extension = if cache.is_some() { "sch" } else { "kicad_sch" };
        if !target
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case(extension))
        {
            return Err(invalid(format!("Invalid child sheet path '{file}'.")));
        }
        let target = FilePath::new(target)
            .ok_or_else(|| invalid(format!("Invalid KiCad sheet path '{file}'.")))?;
        let key = sheet.required_child("uuid/@0")?.value()?;
        files.push((
            target,
            format!("{scope}/{name}"),
            format!("{instance}/{key}"),
        ));
    }
    pages.push(Page {
        root,
        path,
        name,
        scope,
        children: Vec::new(),
        legacy: cache.is_some(),
    });
    for (file, scope, instance) in files {
        let child = load(pages, stack, cache, file, scope, instance)?;
        pages[id].children.push(child);
    }
    stack.remove(&real);
    Ok(id)
}

fn resolve_instances(root: &mut SExpression, instance: &str) -> Result<()> {
    for node in root
        .as_list_mut()
        .ok_or(Error::Logic("expected schematic list"))?
        .children_mut()
    {
        if node.name() != Ok("symbol") {
            continue;
        }
        let Some(instances) = node.child("instances") else {
            continue;
        };
        let paths = instances
            .children_named("project")
            .flat_map(|project| project.children_named("path"));
        let mut matches = BTreeSet::new();
        for path in paths {
            if path.required_child("@0")?.value()?.trim_end_matches('/') != instance {
                continue;
            }
            if let Some(reference) = path.child("reference/@0") {
                matches.insert((
                    reference.value()?.to_owned(),
                    path.child("unit/@0")
                        .map(i32::from_sexpression)
                        .transpose()?,
                ));
            }
        }
        if matches.len() > 1 {
            return Err(invalid(format!("Ambiguous symbol instance at {instance}.")));
        }
        if let Some((reference, unit)) = matches.pop_first() {
            if let Some(n) = unit
                && let Some(field) = node.child_mut("unit/@0")
            {
                field.set_value(n.to_string())?;
            }
            if let Some(list) = node.as_list_mut() {
                for prop in list.children_mut() {
                    if prop.name() == Ok("property")
                        && prop
                            .child("@0")
                            .is_some_and(|p| p.value() == Ok("Reference"))
                        && let Some(field) = prop.child_mut("@1")
                    {
                        field.set_value(reference.clone())?;
                    }
                }
            }
        }
    }
    Ok(())
}
