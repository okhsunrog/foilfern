//! Tool implementations: synchronous functions on a [`Session`](crate::session::Session)
//! returning a [`ToolOutput`](crate::outcome::ToolOutput), wired to MCP in
//! [`server`](crate::server). Each module documents its tools.

pub mod assembly;
pub mod board_edit;
pub mod board_requirements;
pub mod checkpoints;
pub mod circuit;
pub mod design;
pub mod design_rules;
pub mod docs;
pub mod ground_reference;
pub mod import;
mod joined_copper;
pub mod keepout;
pub mod layout;
pub mod legend_arrange;
pub mod library;
pub mod library_edit;
pub mod mutation;
pub mod output;
pub mod part;
mod plane_rules;
pub mod pour_width;
pub mod project;
pub mod requirements;
pub mod schematic_edit;
pub mod texts;
pub mod write;

pub mod routing;

pub mod trace_path;
