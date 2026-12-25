//! Named states of the project: `checkpoint_create`, `checkpoint_restore`
//! and `checkpoint_remove`. `history` lists them. They are kept in the
//! project directory (see [`foilfern_editor::history`]).

use foilfern_editor::OpenProject;
use foilfern_editor::history::Checkpoint;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ToolResult;
use crate::outcome::ToolOutput;
use crate::session::Session;
use crate::tools::write::{Written, check_revision};

/// Arguments of `checkpoint_create`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckpointCreateArgs {
    /// 1-64 ASCII letters, digits, spaces, dots, dashes or underscores, e.g.
    /// "before routing".
    pub name: String,
    /// What this state is good for.
    pub note: Option<String>,
    /// Overwrite a checkpoint with this name (default false).
    #[serde(default)]
    pub replace: bool,
}

/// Arguments of `checkpoint_restore`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckpointRestoreArgs {
    /// Name from checkpoint_create or history.
    pub name: String,
    /// Fail with `stale_revision` if the project revision differs.
    pub expected_revision: Option<u64>,
}

/// Arguments of `checkpoint_remove`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckpointRemoveArgs {
    /// Name from history.
    pub name: String,
}

fn row(checkpoint: &Checkpoint) -> Value {
    json!({"name":checkpoint.name,"note":checkpoint.note,"created":checkpoint.created})
}

/// The checkpoints for `history`, oldest first.
pub(crate) fn list(open: &OpenProject) -> ToolResult<Vec<Value>> {
    Ok(open.checkpoints()?.iter().map(row).collect())
}

/// `checkpoint_create`.
pub fn checkpoint_create(
    session: &mut Session,
    args: CheckpointCreateArgs,
) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    let checkpoint = open.create_checkpoint(&args.name, args.note, args.replace)?;
    ToolOutput::new(
        format!(
            "Checkpoint {:?} keeps the current state. It is on disk already.",
            checkpoint.name
        ),
        json!({"checkpoint":row(&checkpoint),"checkpoints":list(open)?}),
    )
}

/// `checkpoint_restore`.
pub fn checkpoint_restore(
    session: &mut Session,
    args: CheckpointRestoreArgs,
) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    check_revision(open.project(), args.expected_revision)?;
    let revision_before = open.project().revision();
    let changed =
        open.restore_checkpoint(&args.name, format!("AI: checkpoint_restore {}", args.name))?;
    Written {
        value: (),
        revision_before,
    }
    .output(
        session.project()?,
        if changed == 0 {
            format!("The project is in the state {:?} already.", args.name)
        } else {
            format!("Restored {:?} as one undo step.", args.name)
        },
        json!({"checkpoint":args.name,"changed_files":changed}),
    )
}

/// `checkpoint_remove`.
pub fn checkpoint_remove(
    session: &mut Session,
    args: CheckpointRemoveArgs,
) -> ToolResult<ToolOutput> {
    let open = session.project_mut()?;
    open.remove_checkpoint(&args.name)?;
    ToolOutput::new(
        format!("Removed the checkpoint {:?}.", args.name),
        json!({"checkpoints":list(open)?}),
    )
}
