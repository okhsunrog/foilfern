//! Optional vector symbol from a reviewed local library. Capture a detached
//! snapshot and bind its complete native content to the installation digest.
use super::{
    BTreeMap, BTreeSet, Deserialize, JsonSchema, Serialize, Session, ToolError, ToolResult,
};
use crate::{resolve::required_uuid, tools::library::ElementSource};
use foilfern_core::{
    geometry::{CircleList, PolygonList, TextList},
    library::{
        LibraryBaseElement,
        sym::{Symbol, SymbolPin},
    },
    serialization::Mode,
    types::{PositiveLength, Uuid},
};
use foilfern_import::UuidGenerator;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Template {
    /// Exact UUID of an installed or embedded single symbol to copy.
    pub symbol: String,
    /// Map every new signal name to one distinct source symbol pin name.
    pub pins: BTreeMap<String, String>,
    /// Show component signal names on the schematic. Usually false for discrete parts.
    #[serde(default)]
    pub show_signal_names: bool,
}

pub(super) struct Artwork {
    pub id: Uuid,
    pub name: String,
    pub source: &'static str,
    pub sha256: String,
    pub pins: BTreeMap<String, SymbolPin>,
    grid: PositiveLength,
    polygons: PolygonList,
    circles: CircleList,
    texts: TextList,
}

impl Template {
    pub(super) fn capture(
        &self,
        session: &Session,
        signals: &[super::Group],
    ) -> ToolResult<Artwork> {
        let id = required_uuid(&self.symbol, "symbol_template.symbol")?;
        let (symbol, source) = ElementSource::new(session)
            .symbol(id)?
            .ok_or_else(|| ToolError::not_found("Symbol template not found."))?;
        if !symbol.images().is_empty() {
            return Err(ToolError::invalid(
                "Use a vector symbol template without image files.",
            ));
        }
        let bytes = symbol
            .to_sexpression()
            .to_byte_array(Mode::LibrePcb)
            .map_err(foilfern_core::library::Error::from)?;
        let pins: BTreeMap<_, _> = symbol
            .pins()
            .iter()
            .map(|p| (p.name().as_str().to_owned(), p.clone()))
            .collect();
        let used: BTreeSet<_> = self.pins.values().collect();
        if pins.len() != symbol.pins().len()
            || used.len() != self.pins.len()
            || self.pins.len() != signals.len()
            || pins.len() != self.pins.len()
            || !signals.iter().all(|s| self.pins.contains_key(&s.name))
            || !used.iter().all(|name| pins.contains_key(*name))
        {
            return Err(ToolError::invalid(
                "Map each signal to a distinct named template pin, covering all pins.",
            ));
        }
        Ok(Artwork {
            id,
            name: symbol.metadata().name().as_str().to_owned(),
            source,
            sha256: super::fingerprint(&bytes),
            pins,
            grid: symbol.grid_interval(),
            polygons: symbol.polygons().clone(),
            circles: symbol.circles().clone(),
            texts: symbol.texts().clone(),
        })
    }
}

impl Artwork {
    pub(super) fn draw(&self, symbol: &mut Symbol, ids: &UuidGenerator) {
        symbol.set_grid_interval(self.grid);
        *symbol.polygons_mut() = self
            .polygons
            .iter()
            .map(|p| p.with_uuid(ids.generate()))
            .collect();
        *symbol.circles_mut() = self
            .circles
            .iter()
            .map(|c| c.with_uuid(ids.generate()))
            .collect();
        *symbol.texts_mut() = self
            .texts
            .iter()
            .map(|t| t.with_uuid(ids.generate()))
            .collect();
    }
}
