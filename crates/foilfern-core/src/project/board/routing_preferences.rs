//! Board-specific routing preferences without an upstream file-format
//! equivalent. The optional JSON asset survives native saves. These values
//! guide searches and measurements, never relax board or net-class rules.

use std::collections::BTreeMap;

use super::Board;
use crate::fileio::FileSystem;
use crate::project::{NetClassId, Project, error::Result};
use crate::types::PositiveLength;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoutingPreferences {
    /// Threshold for reporting narrow connections. This is separate
    /// from the minimum track width, which is enforced by native DRC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_width: Option<PositiveLength>,
    /// Imported minimum number of resolved thermal spokes, when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_resolved_spokes: Option<u32>,
    /// Preferred edge gap for an explicitly identified pair on this class.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pair_gaps: BTreeMap<NetClassId, PositiveLength>,
}

impl RoutingPreferences {
    pub fn asset_path(board: &Board) -> String {
        format!("boards/{}/routing-preferences.json", board.directory_name())
    }

    pub fn read(project: &Project, board: &Board) -> Result<Self> {
        let Some(data) = project
            .directory()
            .read_if_exists(&Self::asset_path(board))?
        else {
            return Ok(Self::default());
        };
        Ok(serde_json::from_slice(&data)?)
    }
}
