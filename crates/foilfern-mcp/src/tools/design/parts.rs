//! Guarded edits of a single, fully representable native purchasing selection.
//! These are per-instance schematic edits. Shared library devices stay unchanged.

use std::collections::BTreeMap;

use foilfern_core::attribute::AttributeType;
use foilfern_core::library::dev::{Part, PartList};
use foilfern_core::project::circuit::{ComponentAssemblyOptionList, ComponentInstance};
use foilfern_core::types::{SimpleString, Uuid};
use foilfern_editor::commands::EditComponent;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{DESIGN_KEY, design_attributes, required_nullable};
use crate::error::{ErrorKind, ToolError, ToolResult};
use crate::resolve;

#[derive(Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DesignPart {
    /// Exact manufacturer part number (non-empty).
    mpn: String,
    #[serde(default)]
    manufacturer: String,
    /// Native part attributes, e.g. {"LCSC":"C12345"}.
    #[serde(default)]
    attributes: BTreeMap<String, String>,
}

impl DesignPart {
    pub(super) fn to_part(&self) -> ToolResult<Part> {
        if self.mpn.trim().is_empty() {
            return Err(ToolError::invalid("part.mpn must not be empty."));
        }
        Ok(Part::new(
            SimpleString::new(&self.mpn)?,
            SimpleString::new(&self.manufacturer)?,
            design_attributes(&self.attributes)?,
        ))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("required" = ["device", "expected", "set"]))]
pub(super) struct ManagedPart {
    /// Device UUID from the single existing assembly option.
    device: String,
    /// Entire previous part including attributes. Explicit null requires no part.
    #[serde(deserialize_with = "required_nullable")]
    expected: Option<DesignPart>,
    /// Entire new part, or explicit null to remove the selection.
    #[serde(deserialize_with = "required_nullable")]
    set: Option<DesignPart>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PartBaseline {
    device: Uuid,
    expected: Option<DesignPart>,
}

/// Only offer a baseline that can round-trip through the string-only input.
/// An empty MPN may still carry typed attributes in a native project.
pub(crate) fn part_baseline(
    options: &ComponentAssemblyOptionList,
) -> Result<PartBaseline, &'static str> {
    let [option] = options.as_slice() else {
        return Err("Part edits require exactly one assembly option.");
    };
    let expected = match option.parts().as_slice() {
        [] => None,
        [part] => {
            if part.mpn().is_empty() {
                return Err("An existing part with an empty MPN cannot be replaced here.");
            }
            let mut attributes = BTreeMap::new();
            for attr in part.attributes() {
                if attr.attribute_type() != AttributeType::String || attr.unit().is_some() {
                    return Err("The existing part has typed attributes.");
                }
                let key = attr.key().as_str();
                if key == DESIGN_KEY
                    || attributes
                        .insert(key.to_owned(), attr.value().to_owned())
                        .is_some()
                {
                    return Err("The existing part has a reserved or repeated attribute.");
                }
            }
            Some(DesignPart {
                mpn: part.mpn().to_string(),
                manufacturer: part.manufacturer().to_string(),
                attributes,
            })
        }
        _ => return Err("Part edits require at most one selected part."),
    };
    Ok(PartBaseline {
        device: option.device(),
        expected,
    })
}

impl ManagedPart {
    pub(super) fn plan(
        &self,
        key: &str,
        component: &ComponentInstance,
        edit: &mut EditComponent,
        diff: &mut Vec<Value>,
    ) -> ToolResult<()> {
        let device = resolve::required_uuid(&self.device, "device")?;
        let current = part_baseline(component.assembly_options())
            .map_err(|why| ToolError::new(ErrorKind::Conflict, format!("{key}.part: {why}")))?;
        if current.device != device {
            return Err(ToolError::new(
                ErrorKind::Conflict,
                format!(
                    "{key}.part.device: expected {device}, found {}.",
                    current.device
                ),
            ));
        }
        if let Some(expected) = &self.expected {
            expected.to_part()?;
        }
        let desired = self.set.as_ref().map(DesignPart::to_part).transpose()?;
        if current.expected == self.set {
            return Ok(());
        }
        if current.expected != self.expected {
            return Err(ToolError::new(
                ErrorKind::Conflict,
                format!(
                    "{key}.part: expected {}, found {}, desired {}.",
                    json!(self.expected),
                    json!(current.expected),
                    json!(self.set)
                ),
            ));
        }

        // If a DNP change is pending, keep its variant assignments in this edit.
        let options = edit
            .assembly_options
            .get_or_insert_with(|| component.assembly_options().clone());
        let option = options
            .get_mut(0)
            .filter(|option| option.device() == device)
            .ok_or_else(|| {
                ToolError::internal("Pending assembly edit changed the selected device.")
            })?;
        let mut parts = PartList::new();
        if let Some(part) = desired {
            parts.push(part);
        }
        *option.parts_mut() = parts;
        diff.push(
            json!({"component":key,"uuid":component.id(),"field":"part","device":device,
            "before":current.expected,"after":self.set}),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use foilfern_core::attribute::{Attribute, AttributeKey, AttributeList};
    use foilfern_core::project::circuit::ComponentAssemblyOption;

    use super::*;

    #[test]
    fn managed_part_requires_explicit_nullable_fields_in_input_and_schema() {
        let doc = json!({"device":Uuid::new_random(),"expected":null,"set":null});
        serde_json::from_value::<ManagedPart>(doc.clone()).unwrap();
        let schema = json!(schemars::schema_for!(ManagedPart));
        for key in ["device", "expected", "set"] {
            let mut missing = doc.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(serde_json::from_value::<ManagedPart>(missing).is_err());
            assert!(schema["required"].as_array().unwrap().contains(&json!(key)));
        }
        for key in ["expected", "set"] {
            assert!(
                schema["properties"][key]["anyOf"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|alternative| alternative["type"] == "null")
            );
        }
        let mut extra = doc;
        extra["set"] = json!({"mpn":"M","manufacurer":"misspelled"});
        assert!(serde_json::from_value::<ManagedPart>(extra).is_err());
    }

    #[test]
    fn part_baselines_reject_ambiguous_or_lossy_native_records() {
        let device = Uuid::new_random();
        let mut options = ComponentAssemblyOptionList::new();
        assert!(part_baseline(&options).is_err());
        let option = ComponentAssemblyOption::new(
            device,
            AttributeList::new(),
            BTreeSet::new(),
            PartList::new(),
        );
        options.push(option.clone());
        assert_eq!(
            json!(part_baseline(&options).unwrap()),
            json!({"device":device,"expected":null})
        );
        options.push(option.clone());
        assert!(part_baseline(&options).is_err());

        let mut options = ComponentAssemblyOptionList::new();
        options.push(option);
        let mut part = Part::new(
            SimpleString::default(),
            SimpleString::default(),
            AttributeList::new(),
        );
        let check = |part: &Part| {
            let mut items = options.clone();
            items.get_mut(0).unwrap().parts_mut().push(part.clone());
            part_baseline(&items)
        };
        assert!(check(&part).is_err());
        part.set_mpn(SimpleString::new("M").unwrap());
        let mut multiple = options.clone();
        let parts = multiple.get_mut(0).unwrap().parts_mut();
        parts.push(part.clone());
        parts.push(part.clone());
        assert!(part_baseline(&multiple).is_err());

        let mut typed = part.clone();
        typed.attributes_mut().push(
            serde_json::from_value(json!({
                "key":"RESISTANCE", "type":"resistance", "unit":"ohm","value":"10"
            }))
            .unwrap(),
        );
        assert!(check(&typed).is_err());
        let string = |key| {
            Attribute::new(
                AttributeKey::new(key).unwrap(),
                AttributeType::String,
                "123",
                None,
            )
            .unwrap()
        };
        let mut reserved = part.clone();
        reserved.attributes_mut().push(string(DESIGN_KEY));
        assert!(check(&reserved).is_err());
        part.attributes_mut().push(string("SKU"));
        part.attributes_mut().push(string("VENDOR"));
        let baseline = check(&part).unwrap();
        assert_eq!(
            json!(baseline)["expected"],
            json!({"mpn":"M","manufacturer":"","attributes":{"SKU":"123","VENDOR":"123"}})
        );
        part.attributes_mut().push(string("SKU"));
        assert!(check(&part).is_err());
    }
}
