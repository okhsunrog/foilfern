//! The MCP server: tool registration (rmcp tool router) on top of the
//! synchronous tool implementations in [`tools`](crate::tools).
//!
//! Every tool runs its core work in `tokio::task::spawn_blocking` through
//! [`McpState::call()`], which locks the session's workspace and project
//! only inside the blocking closure (never across `.await`) and notifies
//! the host afterwards. Results use the envelope of
//! [`outcome`](crate::outcome). `autoroute` with Freerouting runs the
//! router between two locked steps (export, strict import), so other tools
//! and the host application stay responsive meanwhile. The host is asked
//! (without any lock held) before workspace and project lifecycle tools.

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
    ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse,
    ReadResourceResult, Resource, ResourceContents, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};

use crate::error::{ToolError, ToolResult};
use crate::host::{HostDecision, McpHost, McpState, ProjectCreateRequest, StandaloneHost};
use crate::outcome::{ToolOutput, error_result};
use crate::session::{Session, absolute_path};
use crate::tools::board_edit::{
    AutorouteArgs, AutoroutePlan, BoardAddArgs, BoardArgs, BoardSetOutlineArgs, DesignRulesSetArgs,
    DevicePlaceArgs, PlaneAddArgs, SpecctraExportArgs, SpecctraImportArgs, TraceAddArgs,
    TraceRemoveArgs, TraceUpdateArgs, ViaAddArgs,
};
use crate::tools::checkpoints::{
    CheckpointCreateArgs, CheckpointRemoveArgs, CheckpointRestoreArgs,
};
use crate::tools::circuit::{ComponentGetArgs, ComponentListArgs, NetListArgs};
use crate::tools::import::LibraryImportArgs;
use crate::tools::layout::{BoardGetArgs, DesignReviewArgs, SchematicGetArgs, SchematicReviewArgs};
use crate::tools::library::{LibraryElementArgs, LibraryInstallArgs, LibrarySearchArgs};
use crate::tools::mutation::{MutationApplyArgs, MutationSchemaArgs};
use crate::tools::output::{
    DrcArgs, ErcArgs, ExportBomArgs, ExportFabricationArgs, ExportNetlistArgs, ExportPickPlaceArgs,
    JobsRunArgs, RenderArgs,
};
use crate::tools::part::{self, PartImportArgs};
use crate::tools::project::{
    ProjectCloseArgs, ProjectCreateArgs, ProjectOpenArgs, ProjectSaveArgs, WorkspacePathArgs,
};
use crate::tools::schematic_edit::{
    ComponentAddArgs, ComponentRemoveArgs, ComponentUpdateArgs, ConnectArgs, DisconnectArgs,
    NetClassSetArgs, NetRenameArgs, SchematicAddArgs, SchematicComposeArgs, SchematicTidyArgs,
    SymbolMoveArgs,
};
use crate::tools::texts::{BoardTextEditArgs, NoteEditArgs};
use crate::tools::write::UndoArgs;
use crate::tools::{
    board_edit, checkpoints, circuit, import, layout, library, mutation, output, project,
    schematic_edit, texts, write,
};

/// Instructions sent to the client on initialization (the agent's
/// workflow guide).
pub const INSTRUCTIONS: &str = "Foilfern MCP server: design schematics and PCBs end to end; \
the files open in upstream LibrePCB. One workspace (libraries) and one project are open at a \
time.\n\
Check server_info for an open workspace and project before opening either. \
Read the MCP resource librepcb://guides/board-design for the full design workflow, \
multi-gate components, multi-page schematics, layer settings and recovery.\n\
Before composing schematics, read foilfern://guides/schematic-design. \
The local CLI exposes the same catalog with tools and guides with guide schematic.\n\
Read librepcb://examples/esp32-c3-devboard for a complete schematic document.\n\
Workflow: workspace_open/workspace_create -> library_install (e.g. [\"LibrePCB Base\"]) or \
library_rescan -> library_search (find parts; multi-word queries like \"resistor 0805\" work) -> \
project_create -> design_preview (one functional group with add_components, block and wire_groups) -> \
design_apply -> design_review (one sheet with PNG, or schematics list with shared project ERC) -> \
board_set_outline (width/height mm) -> design_preview (board_layout.placements with explicit positions or pad anchors) -> \
design_apply -> board_get and render -> \
routing_prepare, routing_compare or routing_staged_prepare -> routing_preview -> routing_apply \
(reviewed builtin; autoroute is direct) -> \
plane_add (net \"GND\", bottom) -> routing_copper_prepare (stitching joins ground pours) -> drc_run -> \
board_assembly_review -> export_fabrication / jobs_run -> project_save.\n\
Use parts_acquire for exact batches. For datasheets, use docs_sync once, then docs_query locally by part and PDF page. \
If no device exists, use part_create_preview and part_create_apply for ball grids or explicit land patterns. \
Extract the selected variant and pin map from the original. Use part_validate to compare and replay that evidence after edits. \
Read datasheets with parts_acquire docs=ensure: it downloads the PDFs and recognizes them with mistral_ocr as Markdown with images, reusing pages the user's cache already has. Documents over 150 pages get only their text layer; find pages with docs_query, then recognize them with docs_sync ocr_pages. docs=extract is the text layer alone. Use cache=offline for local reuse only.\n\
With existing pours, use routing_staged_prepare with explicit ordinary nets to check each batch before keeping it.\n\
Use device_place for a single device. Choose and check the placement of each functional group before routing.\n\
For local device moves, use routing_placement_start for an allowed region, poll routing_placement_status, then review the checked patch.\n\
On schematics, use block.members for bounded row/column placement of new or bound components; omit initial positions for new members. \
Set rotation and fields at creation. Keep surrounding parts fixed. \
For IC support parts first try auto_layout:true with connections alone. For manual topology use anchors. Omit position and rotation on anchored parts. \
Each anchor identifies a component, its pin and a target such as u1.VDD. \
Repeat the target for a capacitor bank. Leave assign_only false for labeled stubs on remaining pins. \
For a shared branch list the net and pins in wire_groups alongside the anchor. \
Try automatic wiring first. Reserve paths and label coordinates for custom geometry. \
For a new page add all parts with their connections, then call schematic_compose with functional blocks; it needs no coordinates. \
Use schematic_tidy \
for checked whole-page relayout and overlap repair with circuit assignments preserved.\n\
Use no_connects in a design document to mark explicitly unused pins. \
Use image_region on render for a close-up in sheet or board millimeters. Set copper_layer to isolate traces and pads. \
Use schematic_review to find overlapping annotations and misleading wires on the live sheet and follow its repair action; compare its metrics before and after a layout change. \
Use design_preview with place_text to find a clear position for one symbol field in a selected area. \
Before design_apply, review the preview's diff, ERC changes, board impact and schematic \
requirements when present. Use requirements_get and requirements_check to read saved rules.\n\
Addressing: designators (\"R1\"), pins \"R1.1\" (pad name) or \"U1.VCC\" (signal name) or a \
designator alone for single-pin parts (\"GND1\"), net names, schematic/board names or indices; \
UUIDs work everywhere. Unknown arguments are rejected (invalid_argument). Units: millimeters and degrees \
(y upwards). Read tools: project_summary, component_get, netlist, schematic_get, board_get, \
unrouted, render (PNG to look at the design).\n\
Each committed model edit is one undo step (undo/redo/history) and returns the re-read \
entities, the change events and the new revision; pass expected_revision to avoid lost \
updates. Results: {outcome: complete|partial|failed, revision, result, warnings}; errors have a \
stable kind (not_found, invalid_argument, conflict, stale_revision, no_project, no_workspace, \
io, network, not_available, refused, cancelled, budget_exhausted, internal). \
Nothing is written to disk before project_save. It keeps the undo history as well, so undo also works in a later session or command-line run. Use checkpoint_create before trying variants. \
When the server runs inside the LibrePCB app, the user sees your edits live and shares the undo \
history; the app may refuse opening or closing projects (kind refused).";

const BOARD_DESIGN_URI: &str = "librepcb://guides/board-design";
const BOARD_DESIGN_GUIDE: &str = include_str!("../../../docs/mcp-board-workflow.md");
const SCHEMATIC_GUIDE_URI: &str = "foilfern://guides/schematic-design";
const SCHEMATIC_GUIDE: &str = include_str!("../../../docs/mcp-schematic-workflow.md");
const RC_DOCUMENT_URI: &str = "foilfern://examples/rc-lowpass";
const RC_DOCUMENT: &str = include_str!("../../../docs/examples/rc-lowpass.json");
const DEVBOARD_URI: &str = "librepcb://examples/esp32-c3-devboard";
const DEVBOARD_DOCUMENT: &str = include_str!("../../../docs/examples/esp32-c3-devboard.json");

/// Message prefix of rmcp's argument deserialization errors.
const DESERIALIZE_ERROR_PREFIX: &str = "failed to deserialize parameters:";

tokio::task_local! {
    /// The name of the tool being called (for the host's change notices).
    static CURRENT_TOOL: String;
}

/// The LibrePCB MCP server (cheap to clone; clones share the state).
#[derive(Clone)]
pub struct FoilfernMcp {
    state: McpState,
    tool_router: ToolRouter<Self>,
}

impl std::fmt::Debug for FoilfernMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoilfernMcp").finish_non_exhaustive()
    }
}

impl FoilfernMcp {
    /// Creates a standalone server (host: [`StandaloneHost`]) on `session`.
    pub fn new(session: Session) -> Self {
        Self::with_state(McpState::from_session(session, Arc::new(StandaloneHost)))
    }

    /// Creates a server on a shared state (e.g. one per HTTP client
    /// session, all working on the same project, or embedded in a host
    /// application).
    pub fn with_state(state: McpState) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }

    /// Returns the shared state.
    pub fn state(&self) -> &McpState {
        &self.state
    }

    /// Complete catalog used by both MCP and local CLI discovery.
    pub fn tool_definitions(&self) -> Vec<rmcp::model::Tool> {
        self.tool_router.list_all()
    }

    /// Starting instructions shared with local callers.
    pub fn instructions(&self) -> &'static str {
        INSTRUCTIONS
    }

    /// Embedded workflow and example content, available without a workspace.
    pub fn guide(topic: &str) -> Option<&'static str> {
        match topic {
            "schematic" | "schematic-design" | SCHEMATIC_GUIDE_URI => Some(SCHEMATIC_GUIDE),
            "rc-lowpass" | RC_DOCUMENT_URI => Some(RC_DOCUMENT),
            "board" | "board-design" | BOARD_DESIGN_URI => Some(BOARD_DESIGN_GUIDE),
            "esp32-c3-devboard" | DEVBOARD_URI => Some(DEVBOARD_DOCUMENT),
            _ => None,
        }
    }

    /// Returns the names of all tools.
    pub fn tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect()
    }

    /// Checks the argument names of a call of `tool` against its input
    /// schema: unknown arguments fail with `invalid_argument` (naming the
    /// unknown key and listing the valid ones) instead of being silently
    /// ignored. Unknown tools pass (the router reports them).
    pub fn check_arguments(&self, tool: &str, arguments: Option<&JsonObject>) -> ToolResult<()> {
        let (Some(tool), Some(arguments)) = (self.tool_router.get(tool), arguments) else {
            return Ok(());
        };
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(|p| p.as_object());
        let is_valid = |key: &str| properties.is_some_and(|p| p.contains_key(key));
        let unknown: Vec<&str> = arguments
            .keys()
            .map(String::as_str)
            .filter(|k| !is_valid(k))
            .collect();
        if unknown.is_empty() {
            return Ok(());
        }
        let valid: Vec<&str> = properties
            .map(|p| p.keys().map(String::as_str).collect())
            .unwrap_or_default();
        Err(ToolError::invalid(format!(
            "Unknown argument{} {} for tool {}; valid arguments: {}.",
            if unknown.len() > 1 { "s" } else { "" },
            unknown
                .iter()
                .map(|k| format!("\"{k}\""))
                .collect::<Vec<_>>()
                .join(", "),
            tool.name,
            if valid.is_empty() {
                "none".to_owned()
            } else {
                valid.join(", ")
            }
        )))
    }

    /// The revision of the open project, if any.
    async fn current_revision(&self) -> Option<u64> {
        self.blocking(|s| Ok(s.project.as_ref().map(|p| p.project().revision())))
            .await
            .ok()
            .flatten()
    }

    /// Runs `f` on the locked session in a blocking thread (see
    /// [`McpState::call()`]).
    async fn blocking<T, F>(&self, f: F) -> ToolResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Session) -> ToolResult<T> + Send + 'static,
    {
        let state = self.state.clone();
        let tool = CURRENT_TOOL.try_with(Clone::clone).unwrap_or_default();
        tokio::task::spawn_blocking(move || state.call(&tool, f))
            .await
            .map_err(|e| ToolError::internal(format!("tool failed: {e}")))?
    }

    async fn create_part(
        &self,
        request: ToolResult<part::create::Batch<part::create::Request>>,
    ) -> Result<CallToolResult, McpError> {
        let prepared = match request {
            Ok(request) => request.prepare().await,
            Err(e) => Err(e),
        };
        self.run(move |s| prepared?.finish(s)).await
    }

    async fn prepare_routing_candidate(
        &self,
        prepare: impl FnOnce(&mut Session) -> ToolResult<foilfern_editor::routing_service::RoutingJob>
        + Send
        + 'static,
    ) -> Result<CallToolResult, McpError> {
        self.run_detached(
            prepare,
            crate::tools::routing::run_job,
            crate::tools::routing::finish_prepare,
        )
        .await
    }

    async fn run_detached<J: Send + 'static, P: Send + 'static>(
        &self,
        prepare: impl FnOnce(&mut Session) -> ToolResult<J> + Send + 'static,
        run: impl FnOnce(J) -> ToolResult<P> + Send + 'static,
        finish: impl FnOnce(&mut Session, P) -> ToolResult<ToolOutput> + Send + 'static,
    ) -> Result<CallToolResult, McpError> {
        let job = match self.blocking(prepare).await {
            Ok(job) => job,
            Err(e) => return self.run(move |_| Err(e)).await,
        };
        let candidate = match tokio::task::spawn_blocking(move || run(job)).await {
            Ok(Ok(candidate)) => candidate,
            Ok(Err(e)) => return self.run(move |_| Err(e)).await,
            Err(e) => {
                return self
                    .run(move |_| Err(ToolError::internal(format!("Detached worker failed: {e}"))))
                    .await;
            }
        };
        self.run(move |s| finish(s, candidate)).await
    }

    /// Asks the host in a blocking thread (no lock held).
    async fn ask_host<T, F>(&self, f: F) -> ToolResult<HostDecision<T>>
    where
        T: Send + 'static,
        F: FnOnce(&dyn McpHost) -> HostDecision<T> + Send + 'static,
    {
        let host = Arc::clone(self.state.host());
        tokio::task::spawn_blocking(move || f(host.as_ref()))
            .await
            .map_err(|e| ToolError::internal(format!("host request failed: {e}")))
    }

    /// Returns `e` as tool result (with the current revision).
    async fn fail(&self, e: ToolError) -> Result<CallToolResult, McpError> {
        self.run(move |_| Err(e)).await
    }

    /// `workspace_open` / `workspace_create`, asking the host first.
    async fn workspace_open_or_create(
        &self,
        args: WorkspacePathArgs,
        create: bool,
    ) -> Result<CallToolResult, McpError> {
        let path = match absolute_path(&args.path) {
            Ok(path) => path,
            Err(e) => return self.fail(e).await,
        };
        match self
            .ask_host(move |h| h.open_workspace(&path, create))
            .await
        {
            Ok(HostDecision::Allow) => {
                self.run(move |s| project::workspace_open(s, args, create))
                    .await
            }
            Ok(HostDecision::Delegated(ws)) => {
                self.run(move |s| {
                    s.attach_workspace(ws);
                    project::workspace_output(s.workspace()?, create)
                })
                .await
            }
            Ok(HostDecision::Refuse(message)) => self.fail(ToolError::refused(message)).await,
            Err(e) => self.fail(e).await,
        }
    }

    /// Runs a tool implementation and builds the MCP result.
    async fn run<F>(&self, f: F) -> Result<CallToolResult, McpError>
    where
        F: FnOnce(&mut Session) -> ToolResult<ToolOutput> + Send + 'static,
    {
        let result = self
            .blocking(move |s| {
                let revision = |s: &Session| s.project.as_ref().map(|p| p.project().revision());
                Ok(match f(s) {
                    Ok(mut out) => {
                        out.revision = revision(s);
                        out.into_call_tool_result()
                    }
                    Err(e) => error_result(&e, revision(s)),
                })
            })
            .await;
        Ok(result.unwrap_or_else(|e| error_result(&e, None)))
    }
}

#[tool_router]
impl FoilfernMcp {
    // --- Session / project -------------------------------------------------

    #[tool(
        description = "Server version, build identity, API capability version, file format, units, open workspace and project (with \
                       revision and unsaved state)."
    )]
    async fn server_info(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| project::server_info(s)).await
    }

    #[tool(
        description = "Open an existing LibrePCB workspace (libraries, settings). Replaces the \
                       current workspace."
    )]
    async fn workspace_open(
        &self,
        Parameters(args): Parameters<WorkspacePathArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.workspace_open_or_create(args, false).await
    }

    #[tool(
        description = "Create a new workspace in an empty (or new) directory and open it; an \
                       existing workspace is just opened."
    )]
    async fn workspace_create(
        &self,
        Parameters(args): Parameters<WorkspacePathArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.workspace_open_or_create(args, true).await
    }

    #[tool(
        description = "Create a new project (like upstream's new project wizard: default \
                       assembly variant and net class, stroke fonts, optional first schematic \
                       page \"Main\" and board \"default\" with a 100x80 mm outline), save it \
                       and open it. With eagle_schematic (and eagle_board), an EAGLE project \
                       is imported instead (pages, board, nets, library elements). \
                       With kicad_schematic, import a KiCad schematic with embedded symbols. \
                       Use kicad_board on its own or with the schematic for PCB import."
    )]
    async fn project_create(
        &self,
        Parameters(args): Parameters<ProjectCreateArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = self.blocking(|s| s.ensure_no_project()).await {
            return self.fail(e).await;
        }
        let request = ProjectCreateRequest {
            name: args.name.clone(),
            directory: args.directory.clone(),
            eagle_schematic: args.eagle_schematic.clone(),
            eagle_board: args.eagle_board.clone(),
            kicad_schematic: args.kicad_schematic.clone(),
            kicad_board: args.kicad_board.clone(),
            kicad_routing: args.kicad_routing,
        };
        match self.ask_host(move |h| h.create_project(&request)).await {
            Ok(HostDecision::Allow) => self.run(move |s| project::project_create(s, args)).await,
            Ok(HostDecision::Delegated(p)) => {
                self.run(move |s| project::project_attach(s, p, "Created"))
                    .await
            }
            Ok(HostDecision::Refuse(message)) => self.fail(ToolError::refused(message)).await,
            Err(e) => self.fail(e).await,
        }
    }

    #[tool(
        description = "Open a project (*.lpp file or its directory) and lock it like LibrePCB \
                       does. Older file formats are upgraded in memory."
    )]
    async fn project_open(
        &self,
        Parameters(args): Parameters<ProjectOpenArgs>,
    ) -> Result<CallToolResult, McpError> {
        let path = match self.blocking(|s| s.ensure_no_project()).await {
            Ok(()) => absolute_path(&args.path),
            Err(e) => Err(e),
        };
        let path = match path {
            Ok(path) => path,
            Err(e) => return self.fail(e).await,
        };
        match self.ask_host(move |h| h.open_project(&path)).await {
            Ok(HostDecision::Allow) => self.run(move |s| project::project_open(s, args)).await,
            Ok(HostDecision::Delegated(p)) => {
                self.run(move |s| project::project_attach(s, p, "Opened"))
                    .await
            }
            Ok(HostDecision::Refuse(message)) => self.fail(ToolError::refused(message)).await,
            Err(e) => self.fail(e).await,
        }
    }

    #[tool(description = "Save the open project to disk (upstream file format).")]
    async fn project_save(
        &self,
        Parameters(args): Parameters<ProjectSaveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| project::project_save(s, args)).await
    }

    #[tool(
        description = "Close the open project and release its lock (fails with unsaved \
                       changes unless discard_changes=true)."
    )]
    async fn project_close(
        &self,
        Parameters(args): Parameters<ProjectCloseArgs>,
    ) -> Result<CallToolResult, McpError> {
        let discard = args.discard_changes;
        let project = self
            .blocking(move |s| {
                s.check_close_project(discard)?;
                s.shared_project().ok_or_else(ToolError::no_project)
            })
            .await;
        let project = match project {
            Ok(p) => p,
            Err(e) => return self.fail(e).await,
        };
        match self
            .ask_host(move |h| h.close_project(&project, discard))
            .await
        {
            Ok(HostDecision::Allow | HostDecision::Delegated(())) => {
                self.run(move |s| project::project_close(s, args)).await
            }
            Ok(HostDecision::Refuse(message)) => self.fail(ToolError::refused(message)).await,
            Err(e) => self.fail(e).await,
        }
    }

    #[tool(
        description = "Overview of the open project: metadata, revision, unsaved changes, \
                       counts, assembly variants, net classes, schematic pages and boards."
    )]
    async fn project_summary(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| project::project_summary(s)).await
    }

    #[tool(
        description = "Undo the last write step(s) (each write tool is one step), also steps \
                       of earlier sessions and command-line runs: a saved project keeps its history."
    )]
    async fn undo(
        &self,
        Parameters(args): Parameters<UndoArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| write::undo_redo(s, args, false)).await
    }

    #[tool(description = "Redo undone write step(s).")]
    async fn redo(
        &self,
        Parameters(args): Parameters<UndoArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| write::undo_redo(s, args, true)).await
    }

    #[tool(
        description = "The undo history (\"AI: <tool>\" steps, done or undone), the named \
                       checkpoints and whether there are unsaved changes."
    )]
    async fn history(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| write::history(s)).await
    }

    #[tool(
        description = "Keep the current state of the project, including unsaved changes, under \
                       a name, e.g. before trying another placement or routing. Stored in the \
                       project directory at once, without project_save. Return to it with \
                       checkpoint_restore, in this or any later session."
    )]
    async fn checkpoint_create(
        &self,
        Parameters(args): Parameters<CheckpointCreateArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| checkpoints::checkpoint_create(s, args))
            .await
    }

    #[tool(
        description = "Return the whole project to a named checkpoint. This is one undo step, \
                       so undo brings the present state back. Save the project to keep it."
    )]
    async fn checkpoint_restore(
        &self,
        Parameters(args): Parameters<CheckpointRestoreArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| checkpoints::checkpoint_restore(s, args))
            .await
    }

    #[tool(description = "Forget a named checkpoint. The project does not change.")]
    async fn checkpoint_remove(
        &self,
        Parameters(args): Parameters<CheckpointRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| checkpoints::checkpoint_remove(s, args))
            .await
    }

    // --- Library -------------------------------------------------------------

    #[tool(description = "List the libraries installed in the workspace.")]
    async fn library_list(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| library::library_list(s)).await
    }

    #[tool(
        description = "Rescan the workspace libraries into the library index (after adding \
                       library directories to <workspace>/data/libraries/local)."
    )]
    async fn library_rescan(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| library::library_rescan(s)).await
    }

    #[tool(
        description = "Install official libraries from api.librepcb.org into the workspace \
                       (with dependencies) and rescan; without names, list the available \
                       libraries. Libraries that are up to date are not downloaded again. Named requests settle independently; partial results retain \
                       successful installations and report per-request and dependency failures. \
                       Falls back to a git clone of the library repository if the \
                       ZIP download fails (result: method zip|git)."
    )]
    async fn library_install(
        &self,
        Parameters(args): Parameters<LibraryInstallArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = match self.blocking(|s| library::install_target(s)).await {
            Ok(t) => t,
            Err(e) => return self.run(move |_| Err(e)).await,
        };
        match library::install_download(&target, &args.libraries).await {
            Ok(batch) => self.run(move |s| library::install_finish(s, batch)).await,
            Err(e) => self.run(move |_| Err(e)).await,
        }
    }

    #[tool(
        description = "Import an EAGLE library (*.lbr) or KiCad libraries (*.kicad_sym, \
                       *.pretty) into a local LibrePCB library of the workspace (like \
                       upstream's import wizards; the index is rescanned). dry_run=true lists \
                       the elements; elements selects some (dependencies follow). For KiCad, \
                       source=official:Library:Symbol downloads exact official symbol, parents, \
                       default footprint, available STEP and licenses at pinned commits; target \
                       defaults to a local KiCad Imports library. official_footprint overrides \
                       the exact package; source_cache supports offline replay. With \
                       format=librepcb, source=project, reuse open project devices by exact \
                       UUID/name/MPN in a workspace (default Project Parts). Matching UUIDs \
                       with different content block the entire import."
    )]
    async fn library_import(
        &self,
        Parameters(args): Parameters<LibraryImportArgs>,
    ) -> Result<CallToolResult, McpError> {
        if args.source.starts_with("official:") {
            let target = match self.blocking(|s| import::official::target(s)).await {
                Ok(target) => target,
                Err(error) => return self.run(move |_| Err(error)).await,
            };
            let provider = match import::official::provider() {
                Ok(provider) => provider,
                Err(error) => return self.run(move |_| Err(error)).await,
            };
            return match import::official::prepare(&target, args, provider).await {
                Ok(prepared) => {
                    self.run(move |s| import::official::finish(s, target, prepared))
                        .await
                }
                Err(error) => self.run(move |_| Err(error)).await,
            };
        }
        self.run(move |s| import::library_import(s, args)).await
    }

    #[tool(
        description = "Import an exact LCSC ID (e.g. C8734) or unique exact MPN into a local workspace library: symbol, signal/pad mapping, footprint, MPN/manufacturer/LCSC and referenced STEP model. Returns device/component details and add_component arguments usable directly with component_add (optional designator/position). Exact native purchasing identity is selected without a design document. Ambiguous MPNs fail with candidate LCSC IDs, makers and stock; manufacturer narrows them down. Source MPN is independently checked. Snapshots support offline replay; existing native elements are preserved. Missing/invalid models produce an explicit partial result unless require_model=true. A 3D model beside its pads is moved onto them with a warning (result.model.placement)."
    )]
    async fn part_import(
        &self,
        Parameters(args): Parameters<PartImportArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = match self.blocking(|s| part::target(s)).await {
            Ok(target) => target,
            Err(error) => return self.run(move |_| Err(error)).await,
        };
        let provider = match part::provider() {
            Ok(provider) => provider,
            Err(error) => return self.run(move |_| Err(error)).await,
        };
        match part::acquire(&target, args, provider).await {
            Ok(acquired) => self.run(move |s| part::finish(s, target, acquired)).await,
            Err(error) => self.run(move |_| Err(error)).await,
        }
    }

    #[tool(
        description = "Acquire 1–64 exact parts (mpn with optional manufacturer, lcsc, official kicad Library:Symbol or installed native device). Parallel preparation, ordered independent installs. Repeated identifiers share work. Supply designators to get design_preview.add_components. Inspect row outcomes, warnings and orderable_part. Unresolved MPNs can include candidate package variants for review only. Partial results retain successful rows. Set docs=ensure to get their datasheets as recognized Markdown with images (cached per page, new pages are paid OCR), or docs=extract for the PDF text layer only. Both include unresolved rows and allow downloads unless offline. No circuit edits."
    )]
    async fn parts_acquire(
        &self,
        Parameters(args): Parameters<part::batch::BatchArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = async {
            let mut batch = self
                .blocking(move |s| part::batch::Batch::new(s, args))
                .await?;
            while batch.pending() {
                let chunk = batch.prepare().await?;
                batch = self
                    .blocking(move |s| {
                        batch.install(s, chunk)?;
                        Ok(batch)
                    })
                    .await?;
            }
            batch.output().await
        }
        .await;
        self.run(move |_| result).await
    }

    #[tool(
        description = "Create a device from a reviewed indexed PDF. Supply grid (BGA/WLCSP) or footprint (rows of lands with mask, paste, optional drills and split pads), signals with roles and pad groups such as 1:8 or A1:B9, no_connect for isolated pads and grid.omitted for absent balls. A part_validate reference requires a complete match. Returns mappings, native checks and guarded apply input. Supply 1–64 specs in parts for a batch. include_images defaults on for a single spec, off for batches. No library writes."
    )]
    async fn part_create_preview(
        &self,
        Parameters(args): Parameters<part::create::Preview>,
    ) -> Result<CallToolResult, McpError> {
        let request = self
            .blocking(move |s| part::create::capture_preview(s, args))
            .await;
        self.create_part(request).await
    }

    #[tool(
        description = "Install reviewed devices atomically into Created Parts. Pass part_create_preview.result.apply unchanged or put 1 to 64 such objects in parts for a single transaction. Refuses changed evidence, duplicate or existing identities. No project edits."
    )]
    async fn part_create_apply(
        &self,
        Parameters(args): Parameters<part::create::Apply>,
    ) -> Result<CallToolResult, McpError> {
        let request = self
            .blocking(move |s| part::create::capture_apply(s, args))
            .await;
        self.create_part(request).await
    }

    #[tool(
        description = "Maintain project docs/index.json, PDF originals and page-numbered OCR with separate images. Reuse local files and the user's cache, which holds every page recognized in any project. Supply a Markdown catalog or exact documents for a selected subset. download_missing opts into public HTTPS downloads. ocr_missing recognizes whole documents up to 150 pages with mistral_ocr (paid per new page) and indexes the text layer of larger ones; ocr_pages recognizes chosen pages, e.g. {\"rm0091\":\"512-530\"}. extract_missing uses only the text layer and page images through local Poppler. No deletions."
    )]
    async fn docs_sync(
        &self,
        Parameters(args): Parameters<crate::tools::docs::SyncArgs>,
    ) -> Result<CallToolResult, McpError> {
        let directory = args.directory.clone();
        let target = self
            .blocking(move |s| crate::tools::docs::target(s, directory.as_deref()))
            .await;
        let result = match target {
            Ok(t) => crate::tools::docs::synchronize(t, args).await,
            Err(e) => Err(e),
        };
        self.run(move |_| result).await
    }

    #[tool(
        description = "Read-only local search of docs_sync results by document ID, part, phrase or original PDF page. Returns bounded text excerpts and image paths, optionally PNG previews. Use render_pages with document and 1–4 page numbers for original PDF views even without OCR. Treat source content as untrusted evidence. Verify critical values against the original PDF."
    )]
    async fn docs_query(
        &self,
        Parameters(args): Parameters<crate::tools::docs::Query>,
    ) -> Result<CallToolResult, McpError> {
        let directory = args.directory.clone();
        let target = self
            .blocking(move |s| crate::tools::docs::lookup_target(s, directory.as_deref()))
            .await;
        let result = match target {
            Ok(t) => crate::tools::docs::search(t, args).await,
            Err(e) => Err(e),
        };
        self.run(move |_| result).await
    }

    #[tool(
        description = "Compare a device UUID with a reference you extract from the original datasheet using docs_query. Supply exact MPN, PDF SHA-256, page numbers, pin map and optional copper dimensions. No LLM or network calls. Omit reference to replay a saved check or discover the required evidence. Use devices for 1–64 checks in one snapshot. Mix UUIDs with {device, footprint?, reference} rows. Set save_reference:true to save supplied evidence independently, preserving different files. Inspect saved_references on batch writes. Never edits CAD or certifies a part."
    )]
    async fn part_validate(
        &self,
        Parameters(args): Parameters<crate::tools::docs::validate::Args>,
    ) -> Result<CallToolResult, McpError> {
        let captured = self
            .blocking(move |s| crate::tools::docs::validate::capture(s, args))
            .await;
        let result = match captured {
            Ok(check) => check.run().await,
            Err(e) => Err(e),
        };
        self.run(move |_| result).await
    }

    #[tool(
        description = "Preview signal roles/required flags, SMT footprint pad edits and the 3D model position on a local workspace device UUID. model {\"on_pads\":true} moves a model that stands beside its pads. Units mm, degrees, pad-local sizes. Lists shared devices and embedded copies. update_project:true also replaces the copy in the open project. Pass result.apply unchanged to library_edit_apply after review."
    )]
    async fn library_edit_preview(
        &self,
        Parameters(args): Parameters<crate::tools::library_edit::Edit>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::library_edit::preview(s, args))
            .await
    }

    #[tool(
        description = "Apply reviewed library_edit_preview result.apply to the same local library. Rechecks the digest and writes component and package together. Affects shared library elements. The open project changes only with update_project, as one undo step; the library itself has no undo."
    )]
    async fn library_edit_apply(
        &self,
        Parameters(args): Parameters<crate::tools::library_edit::Apply>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::library_edit::apply(s, args))
            .await
    }

    #[tool(
        description = "Search library elements (components, devices, packages, symbols) by \
                       keyword or part number in the workspace libraries and the project \
                       library: whole-string matches first, then elements containing all words \
                       (e.g. \"resistor 0805\"). Devices are components with a footprint (what \
                       component_add needs for the board). exact:true resolves a unique name, \
                       MPN or UUID with full details; ambiguous matches fail."
    )]
    async fn library_search(
        &self,
        Parameters(args): Parameters<LibrarySearchArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| library::library_search(s, args)).await
    }

    #[tool(
        description = "Details of a library element: component signals, gates and symbol \
                       variants (pin to signal map); device pad to signal map, parts, package \
                       footprints with pad positions and sizes; symbol pins. Supply uuid for one or uuids for 1–64 ordered results with per-entry errors."
    )]
    async fn library_element(
        &self,
        Parameters(args): Parameters<LibraryElementArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| library::library_element(s, args)).await
    }

    // --- Circuit & schematic ---------------------------------------------------

    #[tool(
        description = "List components in designator order, optionally by designator/UUID. Compact by default. Use include_details for full component_get records in one snapshot, including part_baseline for eligible orderable part edits."
    )]
    async fn component_list(
        &self,
        Parameters(args): Parameters<ComponentListArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| circuit::component_list_with(s, args))
            .await
    }

    #[tool(
        description = "Details of a component: signals with nets (pin names for connect), \
                       placed symbols with pin positions, devices with pad positions. Copy part_baseline into design_preview components.<key>.part and add set to change an eligible orderable part."
    )]
    async fn component_get(
        &self,
        Parameters(args): Parameters<ComponentGetArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| circuit::component_get(s, args)).await
    }

    #[tool(
        description = "Add a component to the circuit and place all its symbols on a \
                       schematic page (free place if no position). `part`: device or \
                       component UUID or a name like \"Resistor\" / \"LED 3mm\" / \"GND\" \
                       (supply symbols). Library elements are copied into the project \
                       library. Selects the sole native purchasing part automatically; selected_part disambiguates alternatives. Returns pins and the actual purchasing selection. Free-space placement is a draft; follow foilfern://guides/schematic-design for a finished circuit."
    )]
    async fn component_add(
        &self,
        Parameters(args): Parameters<ComponentAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::component_add(s, args))
            .await
    }

    #[tool(
        description = "Remove a component with its symbols, wires at its pins and its devices \
                       on all boards."
    )]
    async fn component_remove(
        &self,
        Parameters(args): Parameters<ComponentRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::component_remove(s, args))
            .await
    }

    #[tool(description = "Change designator, value and/or attributes of a component.")]
    async fn component_update(
        &self,
        Parameters(args): Parameters<ComponentUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::component_update(s, args))
            .await
    }

    #[tool(
        description = "Move, rotate or mirror a symbol (gate) on its schematic page, or move \
                       it to a free place (auto=true). Wires follow."
    )]
    async fn symbol_move(
        &self,
        Parameters(args): Parameters<SymbolMoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::symbol_move(s, args))
            .await
    }

    #[tool(
        description = "Move a symbol name, value or other schematic symbol text independently of pins and wires. Position and height are in mm."
    )]
    async fn symbol_text_move(
        &self,
        Parameters(args): Parameters<schematic_edit::SymbolTextMoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::symbol_text_move(s, args))
            .await
    }

    #[tool(
        description = "Connect pins to a net (created or merged as needed) and draw the \
                       schematic: nearby pins are wired, distant pins get a stub wire with a \
                       net label placed clear of other items. Pins: \"R1.1\" (pad), \"U1.VCC\" \
                       (signal) or \"GND1\" (single-pin part). Unconnected supply symbols \
                       whose net name equals the net are attached (placed next to a pin). \
                       Call once per net with all its pins. Set assign_only for connectivity \
                       without drawing, then use design_preview for explicit paths."
    )]
    async fn connect(
        &self,
        Parameters(args): Parameters<ConnectArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::connect(s, args)).await
    }

    #[tool(
        description = "Disconnect pins from their nets (removes the wires at the pins and \
                       traces at their pads)."
    )]
    async fn disconnect(
        &self,
        Parameters(args): Parameters<DisconnectArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::disconnect(s, args)).await
    }

    #[tool(description = "Rename a net (optionally merging it into an existing net).")]
    async fn net_rename(
        &self,
        Parameters(args): Parameters<NetRenameArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::net_rename(s, args)).await
    }

    #[tool(
        description = "Create or edit a net class (default trace width and via drill, minimum \
                       clearance, width and drill) and assign nets to it (e.g. wider power \
                       traces). Router and DRC use its limits on the whole board."
    )]
    async fn net_class_set(
        &self,
        Parameters(args): Parameters<NetClassSetArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::net_class_set(s, args))
            .await
    }

    #[tool(description = "Nets with their pins (R1.1 style), pads and routing items.")]
    async fn net_list(
        &self,
        Parameters(args): Parameters<NetListArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| circuit::net_list(s, args)).await
    }

    #[tool(description = "Compact netlist: net name -> pins, plus unconnected pins.")]
    async fn netlist(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| circuit::netlist(s)).await
    }

    #[tool(description = "List the schematic pages.")]
    async fn schematic_list(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| layout::schematic_list(s)).await
    }

    #[tool(
        description = "All items of a schematic page with coordinates: symbols with pins, net \
                       segments (junctions, lines, labels), texts."
    )]
    async fn schematic_get(
        &self,
        Parameters(args): Parameters<SchematicGetArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| layout::schematic_get(s, args)).await
    }

    #[tool(
        description = "Find overlaps of annotations with each other, with schematic wires and with drawn symbol artwork, and return an actionable repair hint. Optionally focus on a list of components. Use check_export_fields for contacts in the export font. Also returns whole-page layout metrics: overlapping symbols, wires of different nets drawn as connected, wires through symbols, crossings, bends, wire length, label-split nets, pin spread and off-grid anchors. Read-only."
    )]
    async fn schematic_review(
        &self,
        Parameters(args): Parameters<SchematicReviewArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| layout::schematic_review(s, args)).await
    }

    #[tool(
        description = "Read-only final check of one schematic or up to 64 schematics with shared project ERC. Returns component values, device and library UUIDs, positions, pin groups, labels and layout metrics. Set check_export_fields for print contacts, include_geometry for full schematic_get data and include_images for PNGs (default on for single, off for lists)."
    )]
    async fn design_review(
        &self,
        Parameters(args): Parameters<DesignReviewArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| layout::design_review(s, args)).await
    }

    #[tool(description = "Add a schematic page.")]
    async fn schematic_add(
        &self,
        Parameters(args): Parameters<SchematicAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::schematic_add(s, args))
            .await
    }

    #[tool(
        description = "Draw a whole schematic page from its connections: titled functional blocks, \
                       supply symbols, support parts at their pins, capacitor banks and pins \
                       grouped by function. No coordinates are needed. Add the parts with their \
                       connections first (design_preview, positions are irrelevant), then call \
                       this with blocks. Replaces the placement and wiring of the page, keeps the \
                       circuit and is one undo step. Check the result with design_review."
    )]
    async fn schematic_compose(
        &self,
        Parameters(args): Parameters<SchematicComposeArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::schematic_compose(s, args))
            .await
    }

    #[tool(
        description = "Regenerate layout and wiring of the whole schematic page. Replaces \
                       hand-drawn placement and wires with connectivity-based positions, \
                       short direct wires and net labels. Checks rendered annotation bounds \
                       and preserves the full circuit. An unresolved overlap rolls back the operation. \
                       May adjust embedded pin-name artwork shared by symbol instances. \
                       For a reviewed local edit, use design_preview."
    )]
    async fn schematic_tidy(
        &self,
        Parameters(args): Parameters<SchematicTidyArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| schematic_edit::schematic_tidy(s, args))
            .await
    }

    // --- Board -----------------------------------------------------------------

    #[tool(
        description = "A board: outline, devices with pads, traces, vias, planes and the \
                       unrouted connections (air wires)."
    )]
    async fn board_get(
        &self,
        Parameters(args): Parameters<BoardGetArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| layout::board_get(s, args)).await
    }

    #[tool(
        description = "Review both board faces for via drills intersecting pad lands, mask or stencil openings and for legend ink clipped by mask openings. Also lists parts without a 3D model, models beside their pads with the correcting call, and chips whose marking is unknown. Optionally compare a retained routing candidate without applying it. Reports contact locations separately from DRC."
    )]
    async fn board_assembly_review(
        &self,
        Parameters(args): Parameters<crate::tools::assembly::AssemblyArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::assembly;
        self.run_detached(
            move |session| assembly::prepare(session, args),
            assembly::run,
            |session, report| assembly::finish(session, report),
        )
        .await
    }

    #[tool(
        description = "Add a board (default settings, 100x80 mm outline), or a copy of an \
                       existing board (copy_from: settings and all items)."
    )]
    async fn board_add(
        &self,
        Parameters(args): Parameters<BoardAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::board_add(s, args)).await
    }

    #[tool(
        description = "Replace the board outline: rectangle (width, height in mm, optional \
                       origin = bottom left corner and corner_radius) or polygon."
    )]
    async fn board_set_outline(
        &self,
        Parameters(args): Parameters<BoardSetOutlineArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::board_set_outline(s, args))
            .await
    }

    #[tool(
        description = "Add a closed polygon to a board layer with vertices in mm, optional fill and stroke width. Use plane_add for copper connected to a net."
    )]
    async fn board_polygon_add(
        &self,
        Parameters(args): Parameters<board_edit::BoardPolygonAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::board_polygon_add(s, args))
            .await
    }

    #[tool(
        description = "List the board and footprint texts on the configured silkscreen layers, with scoped targets, expanded text and transformed ink bounding boxes in board mm."
    )]
    async fn board_legend_list(
        &self,
        Parameters(args): Parameters<board_edit::BoardLegendArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::board_legend_list(s, args))
            .await
    }

    #[tool(
        description = "Find clear places for the names of placed parts on the silkscreen, all at once and in one undo step. Searches around each part in both directions, clear of pads, courtyards, other texts and the board edge. Board labels stay and are kept clear, so place those first with board_text_edit. Names without a clear place are listed, or hidden with hide_without_place. Run it after the last move of a part."
    )]
    async fn legend_arrange(
        &self,
        Parameters(args): Parameters<crate::tools::legend_arrange::LegendArrangeArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::legend_arrange::legend_arrange(s, args))
            .await
    }

    #[tool(
        description = "Add, change and remove board texts in one undo step: silkscreen labels such as pin names, a title or a revision, and names of placed parts. New texts take text and position in mm (default top_legend, 1 mm high, centered); change takes targets from board_legend_list. hide takes the names of parts off the board and show puts them back. Every printed text is checked against mask openings, courtyards, other texts and the board edge. legend_arrange finds places for many names."
    )]
    async fn board_text_edit(
        &self,
        Parameters(args): Parameters<BoardTextEditArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| texts::board_text_edit(s, args)).await
    }

    #[tool(
        description = "Add, move, rewrite and remove page notes of a schematic in one undo step. Name a note by its UUID or its exact text."
    )]
    async fn schematic_note_edit(
        &self,
        Parameters(args): Parameters<NoteEditArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| texts::schematic_note_edit(s, args)).await
    }

    #[tool(
        description = "Move an existing board or footprint text by its scoped target (or legacy UUID plus component), without moving its device or copper. Use board_legend_list to inspect silkscreen text and board_text_edit for several texts."
    )]
    async fn board_text_move(
        &self,
        Parameters(args): Parameters<board_edit::BoardTextMoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::board_text_move(s, args))
            .await
    }

    #[tool(
        description = "Place (or move) the device of a component on a board: position (mm), \
                       rotation (deg), side top/bottom, optional device/footprint UUID to \
                       change the footprint. New placements check and adjust blocked legend text; see initial_legend. Set include_pads=false to omit pad geometry."
    )]
    async fn device_place(
        &self,
        Parameters(args): Parameters<DevicePlaceArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::device_place(s, args)).await
    }

    #[tool(
        description = "Draw a trace between pads (\"R1.1\"), vias/junctions (UUID) or points \
                       (mm) over optional corner points, on one copper layer."
    )]
    async fn trace_add(
        &self,
        Parameters(args): Parameters<TraceAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::trace_add(s, args)).await
    }

    #[tool(
        description = "Change the width of existing traces, selected by UUIDs or nets, in one undo step. Preserves trace UUIDs and connected geometry; returns before/after DRC and reports regressions as partial."
    )]
    async fn trace_update(
        &self,
        Parameters(args): Parameters<TraceUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::trace_update(s, args)).await
    }

    #[tool(description = "Add a through-hole via of a net (traces at its position connect).")]
    async fn via_add(
        &self,
        Parameters(args): Parameters<ViaAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::via_add(s, args)).await
    }

    #[tool(description = "Remove traces and vias: of nets, by UUID, or all (all=true).")]
    async fn trace_remove(
        &self,
        Parameters(args): Parameters<TraceRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::trace_remove(s, args)).await
    }

    #[tool(
        description = "Keep copper, pours, mask openings or parts out of an area: a circle around mounting holes for the heads of the screws, e.g. {\"around\":[\"H1\",\"H2\"],\"diameter\":7}, a circle at a place, or a polygon. The router and the pours respect it, and DRC reports what is inside. board_get lists the areas as keepouts."
    )]
    async fn keepout_add(
        &self,
        Parameters(args): Parameters<crate::tools::keepout::KeepoutAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::keepout::keepout_add(s, args))
            .await
    }

    #[tool(description = "Remove keepout areas by UUID.")]
    async fn keepout_remove(
        &self,
        Parameters(args): Parameters<crate::tools::keepout::KeepoutRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::keepout::keepout_remove(s, args))
            .await
    }

    #[tool(
        description = "Add a copper plane (pour) of a net, e.g. GND on the bottom layer; \
                       default outline: the whole board. Filled by planes_rebuild, drc_run \
                       and exports."
    )]
    async fn plane_add(
        &self,
        Parameters(args): Parameters<PlaneAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::plane_add(s, args)).await
    }

    #[tool(
        description = "Change an existing copper plane by UUID: its outline (vertices in mm), clearance, minimum width, pad connection, priority or islands. Keeps its net and everything not named. Rebuild planes to inspect the fill."
    )]
    async fn plane_set_outline(
        &self,
        Parameters(args): Parameters<board_edit::PlaneSetOutlineArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::plane_set_outline(s, args))
            .await
    }

    #[tool(
        description = "Read the board manufacturing profile in millimeters, including native design defaults, fabrication DRC constraints and current stackup selections. Inspect pad_escape for trace exit margins and mask clearance bounds in square grids of round SMD pads."
    )]
    async fn design_rules_get(
        &self,
        Parameters(args): Parameters<BoardArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::design_rules::get(s, args))
            .await
    }

    #[tool(
        description = "Preview a manufacturing profile patch without editing the board. Returns changed fields, the full-board DRC delta and before/after pad_escape copper and mask bounds for square grids of round SMD pads. Apply the same fields with design_rules_set and expected_revision from the preview."
    )]
    async fn design_rules_preview(
        &self,
        Parameters(args): Parameters<DesignRulesSetArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::design_rules;
        self.run_detached(
            move |s| design_rules::prepare_preview(s, args),
            design_rules::run_preview,
            |session, preview| design_rules::finish_preview(session, preview),
        )
        .await
    }

    #[tool(
        description = "Patch the board manufacturing profile in one undoable edit. Omitted fields keep their values. Use expected_revision from design_rules_preview, then project_save to write the board files."
    )]
    async fn design_rules_set(
        &self,
        Parameters(args): Parameters<DesignRulesSetArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::design_rules_set(s, args))
            .await
    }

    #[tool(description = "Fill the copper planes of a board (derived data, not an undo step).")]
    async fn planes_rebuild(
        &self,
        Parameters(args): Parameters<BoardArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::planes_rebuild(s, args)).await
    }

    #[tool(
        description = "Diagnose the actual fill of a copper plane on a read-only snapshot. Locate discarded islands by area and bounds, or probe a board point. Without a plane it lists the areas without a connection in all planes of the board."
    )]
    async fn plane_diagnose(
        &self,
        Parameters(args): Parameters<board_edit::PlaneDiagnoseArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run_detached(
            move |s| board_edit::prepare_plane_diagnostic(s, args),
            board_edit::run_plane_diagnostic,
            |s, report| board_edit::finish_plane_diagnostic(s, report),
        )
        .await
    }

    #[tool(
        description = "Prepare a checked through-via and lead from an existing same-net anchor to a discarded plane island. Verify the fill at the via center on a snapshot, then use routing_preview and routing_apply."
    )]
    async fn plane_stitch_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::PlaneStitchPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| {
            crate::tools::routing::prepare_plane_stitch_job(s, args)
        })
        .await
    }

    #[tool(description = "The unrouted connections (air wires) and unplaced devices of a board.")]
    async fn unrouted(
        &self,
        Parameters(args): Parameters<BoardArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::unrouted(s, args)).await
    }

    #[tool(
        description = "Route the unrouted connections of a board. backend: auto (default: \
                       Freerouting if installed, else builtin), builtin (grid router; \
                       supports nets/layers filters), freerouting. Place devices first."
    )]
    async fn autoroute(
        &self,
        Parameters(args): Parameters<AutorouteArgs>,
    ) -> Result<CallToolResult, McpError> {
        // Prepare under the lock; Freerouting then runs without the lock.
        let expected = args.expected_revision;
        let plan = match self
            .blocking(move |s| board_edit::autoroute_prepare(s, args))
            .await
        {
            Ok(plan) => plan,
            Err(e) => return self.run(move |_| Err(e)).await,
        };
        match plan {
            AutoroutePlan::Builtin(command, notes) => {
                self.run(move |s| board_edit::autoroute_builtin(s, *command, expected, notes))
                    .await
            }
            AutoroutePlan::Freerouting(job) => {
                let (job, output) = match tokio::task::spawn_blocking(move || {
                    let output = job.run();
                    (job, output)
                })
                .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        let e = ToolError::internal(format!("Freerouting task failed: {e}"));
                        return self.run(move |_| Err(e)).await;
                    }
                };
                self.run(move |s| board_edit::autoroute_freerouting_finish(s, *job, output))
                    .await
            }
        }
    }

    #[tool(
        description = "Prepare a checked builtin route on a snapshot. Optionally select an order and set refill_passes to retry open plane nets. Inspect validation.after and routing_preview before routing_apply."
    )]
    async fn routing_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| crate::tools::routing::prepare_job(s, args))
            .await
    }

    #[tool(
        description = "Prepare one checked builtin candidate in batches of explicitly allowed nets. After each trial, rebuild planes and check DRC and connectivity. Split rejected or unproductive batches within the budget. Preview and apply the combined patch separately."
    )]
    async fn routing_staged_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingStagedPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| crate::tools::routing::prepare_staged_job(s, args))
            .await
    }

    #[tool(
        description = "Prepare planes, traces, through vias, pad_fanouts and embedded pad_apertures as a checked routing candidate. Set require_pads on a plane to check that pad centers share one filled fragment. Escape SMT pads through centered or offset vias. Confirm via-in-pad fabrication separately. stitching joins the pours of a net on all layers with evenly spread vias, e.g. [{\"net\":\"GND\"}]. Optionally replace traces by UUID and continue builtin routing for selected nets. Traces can refer to new vias by label. Dimensions in mm. Review with routing_preview and apply in one undo step with routing_apply."
    )]
    async fn routing_copper_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingCopperArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| crate::tools::routing::prepare_copper_job(s, args))
            .await
    }

    #[tool(
        description = "Compare up to 16 poses of one or two unlocked devices. Give positions and optional rotations or max_shift_mm and explicit route nets to search from actual failures. Each trial uses the same authorized copper removals, optional local via offsets and builtin continuation. Returns checked candidates, rejected poses, pad-to-pad lengths and required plane contacts. Preview, apply or discard any returned candidate separately."
    )]
    async fn routing_placement_compare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingPlacementArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::routing;
        self.run_detached(
            move |s| routing::prepare_placement(s, args),
            routing::run_placement,
            routing::finish_placement,
        )
        .await
    }

    #[tool(
        description = "Start a bounded placement search in the background. For each authorized device give positions, a region with pitch_mm, or max_shift_mm to follow routing failures. Poll routing_placement_status for progress and checked alternatives."
    )]
    async fn routing_placement_start(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingPlacementArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::routing::placement;
        self.run({
            let state = self.state.clone();
            let runtime = tokio::runtime::Handle::current();
            move |session| {
                let (id, output, job) = placement::start(session, args)?;
                runtime.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || job.run()).await;
                    let result = result.unwrap_or_else(|error| {
                        Err(foilfern_editor::routing_service::RoutingError::Refused(
                            format!("Placement worker failed: {error}"),
                        ))
                    });
                    let _ = tokio::task::spawn_blocking(move || {
                        state.call("routing_placement_start", |session| {
                            placement::finish(session, id, result)
                        });
                    })
                    .await;
                });
                Ok(output)
            }
        })
        .await
    }

    #[tool(
        description = "Poll a placement search. Set cancel to stop at the next checkpoint and retain already checked candidates. Finished status includes the comparison with previewable candidate IDs."
    )]
    async fn routing_placement_status(
        &self,
        Parameters(args): Parameters<crate::tools::routing::placement::PlacementStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::routing::placement::status(s, args))
            .await
    }

    #[tool(
        description = "Measure selected trace centerlines or full widths over the rebuilt reference pour on an adjacent copper layer. Returns gaps and lengths without editing."
    )]
    async fn reference_coverage(
        &self,
        Parameters(args): Parameters<crate::tools::ground_reference::ReferenceCoverageArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::ground_reference;
        self.run_detached(
            move |s| ground_reference::prepare(s, args),
            ground_reference::run,
            |s, report| ground_reference::finish(s, report),
        )
        .await
    }

    #[tool(
        description = "Use automatic={} to search bounded builtin routing strategies on one snapshot with post-refill checks and one retained candidate by default. Or compare two or three explicit orders and via costs. Preview and apply the chosen ID separately."
    )]
    async fn routing_compare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingCompareArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run_detached(
            move |s| crate::tools::routing::prepare_comparison_job(s, args),
            crate::tools::routing::run_comparison_job,
            crate::tools::routing::finish_comparison,
        )
        .await
    }

    #[tool(
        description = "Prepare builtin routing within a rectangle in board millimeters. Select target nets and optionally authorize rip-up of specific trace or via UUIDs inside a smaller rip_up_region. Reports air wires with endpoints outside the routing rectangle. Review with routing_preview and apply with routing_apply."
    )]
    async fn routing_region_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingRegionPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| {
            crate::tools::routing::prepare_regional_job(s, args)
        })
        .await
    }

    #[tool(
        description = "Start bounded local repair over authorized trace/via groups. Use neighbor_anchors to reconnect a branch at its retained endpoints. Use target_launch_search to compare escape vias near a target pad; add neighbor_launch_search and joint_route to compare pairs of escapes. Poll or cancel with routing_repair_status and inspect checked candidates with routing_preview."
    )]
    async fn routing_repair_start(
        &self,
        Parameters(args): Parameters<crate::tools::routing::repair_search::RepairSearchArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::routing::repair_search;
        self.run({
            let state = self.state.clone();
            let runtime = tokio::runtime::Handle::current();
            move |session| {
                let (id, output, job) = repair_search::start(session, args)?;
                runtime.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || job.run()).await;
                    let result = result.unwrap_or_else(|error| {
                        Err(foilfern_editor::routing_service::RoutingError::Refused(
                            format!("Repair worker failed: {error}"),
                        ))
                    });
                    let _ = tokio::task::spawn_blocking(move || {
                        state.call("routing_repair_start", |session| {
                            repair_search::finish(session, id, result)
                        });
                    })
                    .await;
                });
                Ok(output)
            }
        })
        .await
    }

    #[tool(
        description = "Poll a local repair search. Set cancel to stop at the next checkpoint and retain already checked candidates."
    )]
    async fn routing_repair_status(
        &self,
        Parameters(args): Parameters<crate::tools::routing::repair_search::RepairStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::routing::repair_search::status(s, args))
            .await
    }

    #[tool(
        description = "Search detours for traces of other nets which open the ground pour below critical nets such as USB. DRC does not see these openings. Takes the crossing traces out, routes them again around the critical nets, refills and checks. Reports the covered share before and after, what moved and which crossings stay. Use {} for the defaults, then routing_preview and routing_apply."
    )]
    async fn routing_detour_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingDetourArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| crate::tools::routing::prepare_detour_job(s, args))
            .await
    }

    #[tool(
        description = "Prepare checked via, junction, or trace path edits and optionally try builtin routing of selected nets on the edited board. Use routing_preview then routing_apply. Positions and dimensions are in millimeters."
    )]
    async fn routing_edit_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingEditArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| crate::tools::routing::prepare_edit_job(s, args))
            .await
    }

    #[tool(
        description = "Prepare a checked local connection through one via between two existing same-net anchors on distinct copper layers. Search near the first anchor or supply an exact via position in mm. Review with routing_preview and apply with routing_apply."
    )]
    async fn routing_via_prepare(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingViaPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.prepare_routing_candidate(move |s| crate::tools::routing::prepare_via_job(s, args))
            .await
    }

    #[tool(
        description = "Measure the narrowest copper between the parts of a net, over pours, traces and parallel vias on all layers, with the place where it is narrow. DRC and connectivity do not see a supply pour which a trace has cut to a thin strip. Without from and to it measures all parts in the pours of the net from the largest one, and without net all nets with a pour. A width in mm, no current or heat calculation. Read-only."
    )]
    async fn pour_width_measure(
        &self,
        Parameters(args): Parameters<crate::tools::pour_width::PourWidthArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::pour_width;
        self.run_detached(
            move |s| pour_width::prepare(s, args),
            pour_width::run,
            |_, report| Ok(report),
        )
        .await
    }

    #[tool(
        description = "Measure the shortest explicit anchored trace path between two same-net footprint pads. Returns length in mm, layers, traces and vias. Optionally suggest branch-preserving regional requests to reduce vias. Read-only: plane copper, unanchored copper contacts and via barrels are excluded."
    )]
    async fn trace_path_measure(
        &self,
        Parameters(args): Parameters<crate::tools::trace_path::TracePathArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::trace_path::trace_path_measure(s, args))
            .await
    }

    #[tool(
        description = "Inspect builtin rules, grid access and blockers for one net. With repair, suggest bounded copper changes on editable neighboring nets. Use repair.evidence_search with a finished repair search or repair.evidence_candidate with a prepared builtin continuation. Prepare and preview a proposal separately. Optionally attach a focused PNG."
    )]
    async fn routing_diagnose(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingDiagnoseArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::routing::routing_diagnose(s, args))
            .await
    }

    #[tool(
        description = "Preview exact frozen routing mutations and validation, without changing the board. Compare reference coverage, pad-pair trace paths, or plane fill at fixed probe points before and after. Paginated: offset and limit (1..200). Reports stale candidates."
    )]
    async fn routing_preview(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingPreviewArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::routing;
        if args.has_measurements() {
            return self
                .run_detached(
                    move |s| routing::prepare_measured_preview(s, args),
                    routing::run_measured_preview,
                    |s, result| routing::finish_measured_preview(s, result),
                )
                .await;
        }
        self.run(move |s| routing::routing_preview(s, args)).await
    }

    #[tool(
        description = "Apply one checked routing candidate as one undo group. Refuses lost connectivity unless accept_unrouted exactly names all affected noncritical nets of a builtin trial. Always rejects stale revisions, incomplete checks and new non-connectivity errors."
    )]
    async fn routing_apply(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingApplyArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::routing::routing_apply(s, args))
            .await
    }

    #[tool(
        description = "Discard a session-local routing candidate without changing the board, revision or undo history."
    )]
    async fn routing_discard(
        &self,
        Parameters(args): Parameters<crate::tools::routing::RoutingCandidateArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::routing::routing_discard(s, args))
            .await
    }

    #[tool(description = "Export a board as Specctra DSN file (for external autorouters).")]
    async fn specctra_export(
        &self,
        Parameters(args): Parameters<SpecctraExportArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::specctra_export(s, args))
            .await
    }

    #[tool(
        description = "Import a Specctra session (*.ses) of an external autorouter: replaces \
                       the traces and vias of the board."
    )]
    async fn specctra_import(
        &self,
        Parameters(args): Parameters<SpecctraImportArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| board_edit::specctra_import(s, args))
            .await
    }

    // --- Checks and outputs ------------------------------------------------------

    #[tool(
        description = "Run the electrical rule check; returns ran=true and the messages \
                       (severity, text, location)."
    )]
    async fn erc_run(
        &self,
        Parameters(args): Parameters<ErcArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::erc_run(s, args)).await
    }

    #[tool(
        description = "Run the design rule check of a board (planes and air wires are rebuilt \
                       first); returns ran=true, counts and messages (severity, approved, \
                       location)."
    )]
    async fn drc_run(
        &self,
        Parameters(args): Parameters<DrcArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::drc_run(s, args)).await
    }

    #[tool(
        description = "Approve (or with approved:false unapprove) current DRC messages of a \
                       board, as LibrePCB's message list does: pass their messages[].approval \
                       strings from drc_run. One undo step; approvals are saved in the board \
                       and read by LibrePCB. Approve only findings you have reviewed."
    )]
    async fn drc_approve(
        &self,
        Parameters(args): Parameters<output::ApproveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::drc_approve(s, args)).await
    }

    #[tool(
        description = "Approve (or with approved:false unapprove) current ERC messages: pass \
                       their messages[].approval strings from erc_run. One undo step; saved \
                       with the project and read by LibrePCB."
    )]
    async fn erc_approve(
        &self,
        Parameters(args): Parameters<output::ApproveArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::erc_approve(s, args)).await
    }

    #[tool(
        description = "Export Gerber and Excellon fabrication files of a board (planes are \
                       rebuilt first)."
    )]
    async fn export_fabrication(
        &self,
        Parameters(args): Parameters<ExportFabricationArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::export_fabrication(s, args)).await
    }

    #[tool(description = "Export the bill of materials as CSV (also returned inline).")]
    async fn export_bom(
        &self,
        Parameters(args): Parameters<ExportBomArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::export_bom(s, args)).await
    }

    #[tool(description = "Export pick&place data of a board as CSV.")]
    async fn export_pick_place(
        &self,
        Parameters(args): Parameters<ExportPickPlaceArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::export_pick_place(s, args)).await
    }

    #[tool(description = "Export the IPC-D-356A netlist of a board.")]
    async fn export_netlist(
        &self,
        Parameters(args): Parameters<ExportNetlistArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::export_netlist(s, args)).await
    }

    #[tool(
        description = "List output jobs; select an exact name or UUID and include_settings to inspect complete native settings."
    )]
    async fn jobs_list(
        &self,
        Parameters(args): Parameters<output::JobsListArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::jobs_list_with(s, args)).await
    }

    #[tool(
        description = "Create or update a native STEP, interactive HTML BOM or graphics job. Omit job to upsert by name. New jobs require a preset. Preserves UUIDs and unspecified settings. Returns resolved files, board/variant selections and pages. Run with jobs_run."
    )]
    async fn jobs_configure(
        &self,
        Parameters(args): Parameters<output::JobsConfigureArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::jobs_configure(s, args)).await
    }

    #[tool(
        description = "Run output jobs of the project (default: all; Gerber, BOM, pick&place, \
                       ...) like upstream's output jobs dialog; returns the written files. dry_run resolves STEP/graphics paths/pages without writing."
    )]
    async fn jobs_run(
        &self,
        Parameters(args): Parameters<JobsRunArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::jobs_run(s, args)).await
    }

    #[tool(
        description = "Render a schematic page or a board side as PNG. Set image_region for a \
                       close-up in native sheet or board millimeters, before mirroring. Board, side or copper_layer selects a board. \
                       Use copper_layer to inspect a single copper layer without labels or air wires. \
                       images[].mm_to_px maps model millimeters to PNG pixels in SVG matrix order."
    )]
    async fn render(
        &self,
        Parameters(args): Parameters<RenderArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| output::render(s, args)).await
    }

    // --- Declarative design updates ----------------------------------------------

    #[tool(
        description = "Preview a version 1 design document for schematic edits, board placement or both. For one fixed IC with GND shunts, pull-ups, independent series parts and connectors, try auto_layout:true and add_components.connections (device pad numbers) alone; connectors get labeled stubs. For manual topology use anchors (component, pin, target key.pin). Omit anchored positions and rotations. Repeat a target for a bank. Use wire_groups with pins for branches, omit paths to route automatically. Use block.members for rows or columns of new or bound components. Review ERC and annotation overlaps before apply. Board placement reports pose diffs, DRC, connectivity and saved requirements. Use include_images:false to check or replay without PNGs. Use board_layout.repair to preview authorized local copper replacements. See foilfern://guides/schematic-design."
    )]
    async fn design_preview(
        &self,
        Parameters(args): Parameters<crate::tools::design::DesignDocument>,
    ) -> Result<CallToolResult, McpError> {
        use crate::tools::design::{self, Stage};
        let guard = match self.state.schematic_previews().try_start(args.budget_ms) {
            Ok(guard) => guard,
            Err(error) => return self.fail(error).await,
        };
        self.run_detached(
            move |s| {
                let mut guard = guard;
                let job = guard
                    .work
                    .checkpoint(Stage::Capture)
                    .and_then(|()| design::capture(s, args));
                guard.record_failure(&job);
                Ok((job?, guard))
            },
            |(job, mut guard)| {
                let prepared = design::prepare(job, |stage| guard.work.checkpoint(stage));
                let prepared = guard.work.checkpoint(Stage::Render).and(prepared);
                guard.record_failure(&prepared);
                Ok((prepared?, guard))
            },
            |s, (prepared, mut guard)| {
                let output = guard
                    .work
                    .checkpoint(Stage::Publish)
                    .and_then(|()| design::publish(s, prepared));
                guard.record(&output);
                output
            },
        )
        .await
    }

    #[tool(
        description = "Read the active design preview job, current stage and latest terminal outcome. Poll while design_preview is running."
    )]
    async fn design_preview_status(&self) -> Result<CallToolResult, McpError> {
        Ok(match self.state.schematic_previews().status() {
            Ok(output) => output.into_call_tool_result(),
            Err(error) => error_result(&error, None),
        })
    }

    #[tool(
        description = "Request cooperative cancellation of the active design preview by its job UUID. Use design_preview_status to observe when it stops."
    )]
    async fn design_preview_cancel(
        &self,
        Parameters(args): Parameters<crate::tools::design::CancelArgs>,
    ) -> Result<CallToolResult, McpError> {
        Ok(match self.state.schematic_previews().cancel(args) {
            Ok(output) => output.into_call_tool_result(),
            Err(error) => error_result(&error, None),
        })
    }

    #[tool(
        description = "Apply the exact patch from design_preview as one undo step. Stale previews and blocking design checks are refused. An empty patch adds no undo step."
    )]
    async fn design_apply(
        &self,
        Parameters(args): Parameters<crate::tools::design::DesignApplyArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::design::apply(s, args))
            .await
    }

    #[tool(
        description = "Discard a completed design preview by its UUID without editing the project. Use design_preview_cancel for a running preview job."
    )]
    async fn design_discard(
        &self,
        Parameters(args): Parameters<crate::tools::design::DesignPreviewArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::design::discard(s, args))
            .await
    }

    #[tool(
        description = "Read the saved or staged schematic requirements document and its current project revision. Use this revision when replacing the document."
    )]
    async fn requirements_get(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| crate::tools::requirements::get(s)).await
    }

    #[tool(
        description = "Replace the version 1 schematic requirements document in one undo step. Supports fixed symbol origins, allowed rectangles and required pin-net memberships. Supply expected_revision from requirements_get."
    )]
    async fn requirements_set(
        &self,
        Parameters(args): Parameters<crate::tools::requirements::SetArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::requirements::set(s, args))
            .await
    }

    #[tool(
        description = "Check all stored schematic requirements against the current project and report findings, missing references and the checked revision."
    )]
    async fn requirements_check(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| crate::tools::requirements::check(s)).await
    }

    #[tool(
        description = "Read the saved board requirements and revision. Rules use stable board, device, pad, net and copper UUIDs."
    )]
    async fn board_requirements_get(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| crate::tools::board_requirements::get(s)).await
    }

    #[tool(
        description = "Replace the project's saved board requirements as one undoable edit. Device regions, pad distances, trace paths, net routing rules, sense lines (Kelvin connections) and protected trace/via UUIDs are supported. Use expected_revision from board_requirements_get."
    )]
    async fn board_requirements_set(
        &self,
        Parameters(args): Parameters<crate::tools::board_requirements::SetArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| crate::tools::board_requirements::set(s, args))
            .await
    }

    #[tool(
        description = "Measure saved board requirements on the current boards. Reports hard blockers, warnings and pending anchored trace paths."
    )]
    async fn board_requirements_check(&self) -> Result<CallToolResult, McpError> {
        self.run(|s| crate::tools::board_requirements::evaluate(s))
            .await
    }

    // --- Escape hatch -------------------------------------------------------------

    #[tool(
        description = "Apply a raw core Mutation (serde JSON, integer nanometers) with full \
                       validation as one undo step; returns the new revision and the change \
                       events. Prefer the intent-level tools; see mutation_schema."
    )]
    async fn mutation_apply(
        &self,
        Parameters(args): Parameters<MutationApplyArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| mutation::mutation_apply(s, args)).await
    }

    #[tool(
        description = "Describe the Mutation JSON format: conventions, variants, examples, \
                       and the prefilled update mutation of an existing entity."
    )]
    async fn mutation_schema(
        &self,
        Parameters(args): Parameters<MutationSchemaArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(move |s| mutation::mutation_schema(s, args)).await
    }
}

#[tool_handler]
impl ServerHandler for FoilfernMcp {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        // Argument errors are tool errors with kind `invalid_argument` (in
        // the result envelope), not protocol errors.
        let name = request.name.clone();
        if let Err(e) = self.check_arguments(&name, request.arguments.as_ref()) {
            return Ok(error_result(&e, self.current_revision().await).into());
        }
        let context = ToolCallContext::new(self, request, context);
        let response = CURRENT_TOOL
            .scope(name.to_string(), self.tool_router.call(context))
            .await?;
        // rmcp reports argument deserialization failures as plain error
        // results; give them the envelope with `invalid_argument`.
        if let CallToolResponse::Complete(result) = &response
            && result.is_error == Some(true)
            && result.structured_content.is_none()
            && let Some(message) = result
                .content
                .first()
                .and_then(|c| c.as_text())
                .and_then(|t| t.text.strip_prefix(DESERIALIZE_ERROR_PREFIX))
        {
            let e = ToolError::invalid(format!(
                "Invalid arguments for tool {name}: {}",
                message.trim()
            ));
            return Ok(error_result(&e, self.current_revision().await).into());
        }
        Ok(response)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new(SCHEMATIC_GUIDE_URI, "schematic-design")
                .with_title("Draw and finish a readable schematic")
                .with_description("Composition, automatic local wires, fields, visual review and CLI session workflow.")
                .with_mime_type("text/markdown")
                .with_size(SCHEMATIC_GUIDE.len() as u64),
            Resource::new(RC_DOCUMENT_URI, "rc-lowpass")
                .with_title("RC low-pass schematic document")
                .with_description("Small complete design_preview document with automatic branch wiring and initial field styling.")
                .with_mime_type("application/json")
                .with_size(RC_DOCUMENT.len() as u64),
            Resource::new(BOARD_DESIGN_URI, "board-design")
                .with_title("Designing a board through MCP")
                .with_description(
                    "Workflow for parts, schematics, layout, checks, exports and recovery.",
                )
                .with_mime_type("text/markdown")
                .with_size(BOARD_DESIGN_GUIDE.len() as u64),
            Resource::new(DEVBOARD_URI, "esp32-c3-devboard")
                .with_title("ESP32-C3 schematic design document")
                .with_description("Example design_preview input with exact library identities, local wiring, page notes and no-connect markers.")
                .with_mime_type("application/json")
                .with_size(DEVBOARD_DOCUMENT.len() as u64),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let (contents, mime) = match request.uri.as_str() {
            BOARD_DESIGN_URI => (BOARD_DESIGN_GUIDE, "text/markdown"),
            SCHEMATIC_GUIDE_URI => (SCHEMATIC_GUIDE, "text/markdown"),
            RC_DOCUMENT_URI => (RC_DOCUMENT, "application/json"),
            DEVBOARD_URI => (DEVBOARD_DOCUMENT, "application/json"),
            _ => {
                return Err(McpError::resource_not_found(
                    "Unknown LibrePCB resource; use resources/list to discover available guides.",
                    Some(serde_json::json!({ "uri": request.uri })),
                ));
            }
        };
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(contents, &request.uri).with_mime_type(mime),
        ])
        .into())
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            "foilfern-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(INSTRUCTIONS)
    }
}
