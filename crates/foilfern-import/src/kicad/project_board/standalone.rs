//! Native circuit construction for PCB files without a schematic.
//! KiCad stores the net identity at each physical pad. A gate-less component
//! preserves that mapping without fabricating pins, positions or a drawing.

use foilfern_core::library::cmp::ComponentSignal;
use foilfern_core::library::dev::Device;
use foilfern_core::library::pkg::Package;
use foilfern_core::project::circuit::{ComponentInstance, NetSignal};
use foilfern_core::project::{ComponentInstanceId, ComponentSignalRef};
use foilfern_core::types::{CircuitIdentifier, SignalRole};

use super::super::types::KiCadSymbol;
use super::*;

impl BoardSource {
    pub(in crate::kicad) fn import_nets(
        &self,
        project: &mut Project,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        let classes = self.net_classes(project, log)?;
        let default = match project
            .circuit()
            .net_class_by_name("Default")
            .or_else(|| project.circuit().net_class_by_name("default"))
            .map(|(id, _)| id)
        {
            Some(id) => id,
            None => project.add_net_class(NetClass::new(
                Uuid::new_random(),
                ElementName::new("Default")?,
            ))?,
        };
        let mut names = BTreeSet::new();
        for fp in self.root.children_named("footprint") {
            for pad in fp.children_named("pad") {
                if let Some(name) = self.net_name(pad)? {
                    names.insert(name);
                }
            }
        }
        for item in ["zone", "via", "segment", "arc"] {
            for node in self.root.children_named(item) {
                if let Some(name) = self.net_name(node)? {
                    names.insert(name);
                }
            }
        }
        for name in names {
            let native = KiCadTypeConverter::convert_circuit_identifier(name);
            if project
                .circuit()
                .net_signal_by_name(native.as_str())
                .is_some()
            {
                return Err(invalid(format!(
                    "KiCad net '{name}' collides with '{native}'."
                )));
            }
            let id = classes.get(name).copied().unwrap_or(default);
            project.add_net_signal(NetSignal::new(Uuid::new_random(), id, native, false))?;
        }
        Ok(())
    }

    pub(super) fn create_board_component(
        &self,
        project: &mut Project,
        converter: &mut KiCadLibraryConverter<'_>,
        node: &SExpression,
        reference: &str,
        log: &MessageLogger<'_>,
    ) -> Result<(Instance, ImportedSymbol)> {
        let key = format!("KiCadProject::Board::{reference}");
        let mut definition = SExpression::list("symbol");
        definition
            .as_list_mut()
            .ok_or(Error::Logic("expected symbol list"))?
            .push(SExpression::string(node.required_child("@0")?.value()?));
        let definition = KiCadSymbol::parse(&definition, log)?;
        let mut component =
            converter.create_component(&self.path, &definition, &[], &key, &[], log)?;
        let mut names = BTreeMap::new();
        let mut assigned = BTreeMap::new();
        for pad in node.children_named("pad") {
            let number = pad.required_child("@0")?.value()?;
            let net = self.net_name(pad)?;
            if number.is_empty() {
                if net.is_some() {
                    return Err(invalid(format!("Unnamed electrical pad on {reference}.")));
                }
                continue;
            }
            let name = KiCadTypeConverter::convert_circuit_identifier(number);
            if let Some((existing, prior)) = names.get(&name) {
                if *existing != number || *prior != net {
                    return Err(invalid(format!(
                        "Inconsistent KiCad pad {reference}.{number}."
                    )));
                }
                continue;
            }
            let id = Uuid::new_random();
            names.insert(name.clone(), (number, net));
            component.signals_mut().push(ComponentSignal::new(
                id,
                name,
                SignalRole::Passive,
                "",
                false,
                false,
                false,
            ));
            if let Some(n) = net {
                assigned.insert(id, find_net(project, n)?);
            }
        }
        let variant = component
            .symbol_variants()
            .first()
            .ok_or(Error::Logic("no physical variant"))?
            .uuid();
        let mut cmp = ComponentInstance::new(
            Uuid::new_random(),
            &component,
            variant,
            CircuitIdentifier::new(CircuitIdentifier::clean(reference))?,
            false,
        )?;
        cmp.set_value(property(node, "Value").unwrap_or("").to_owned());
        let uuid = component.metadata().uuid();
        let id = cmp.id();
        project.add_library_component(component)?;
        project.apply(Mutation::AddComponentInstance(cmp))?;
        for (signal, net) in assigned {
            project.apply(Mutation::SetComponentSignalNet {
                signal: ComponentSignalRef {
                    component: id,
                    signal,
                },
                net: Some(net),
            })?;
        }
        Ok((
            Instance {
                id,
                library_id: key.clone(),
                populate: !node
                    .children_named("attr")
                    .any(|attr| attr.children().iter().any(|v| v.value() == Ok("dnp"))),
            },
            ImportedSymbol {
                uuid,
                power: false,
                legacy_power: false,
                gates: vec![],
                definition,
                key,
            },
        ))
    }
}

pub(super) fn map_device(
    project: &Project,
    component: ComponentInstanceId,
    package: &Package,
    device: &mut Device,
) -> Result<()> {
    let cmp = project
        .circuit()
        .component_instance(component)
        .ok_or(Error::Logic("no physical component"))?;
    let library = project
        .library()
        .component(&cmp.lib_component())
        .ok_or(Error::Logic("missing physical component"))?;
    for map in device.pad_signal_map_mut().iter_mut() {
        let pad = package
            .pads()
            .by_uuid(&map.pad_uuid())
            .ok_or(Error::Logic("missing package pad"))?;
        let signal = library
            .signals()
            .iter()
            .find(|signal| signal.name() == pad.name())
            .ok_or_else(|| Error::PadNotFound(pad.name().to_string()))?;
        map.set_signal_uuid(Some(signal.uuid()));
    }
    Ok(())
}
