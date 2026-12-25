# MCP server design

Current contract of `crates/foilfern-mcp`, reviewed 2026-11-11 against `f3c3fda`.
The [Konnect notes](mcp-research-konnect.md) record its historical rationale;
the [roadmap](roadmap.md) defines planned work. Goal: an agent designs a board end to
end through MCP alone — find parts, draw the schematic, place and route the
board, run ERC/DRC, export manufacturing data — and the result opens in
upstream LibrePCB.

The server advertises the bundled Markdown resource
`librepcb://guides/board-design` through `resources/list` and `resources/read`
over both transports, including the embedded host. It contains the
[board design workflow](mcp-board-workflow.md), with multi-gate and
multi-page usage, layer-count conventions and error recovery. Initialization
instructions point clients to it. Reading the guide needs no workspace or
project, does not touch session state, and works from an installed binary
without the repository or client-specific configuration files.

## Layers

```
foilfern-mcp      MCP protocol (rmcp, stdio + optional streamable HTTP), tool
                  DTOs (serde + schemars), outcome envelope, session state
foilfern-editor   UndoStack + intent-level commands over Mutation (no MCP types)
foilfern-core     model, Mutation/apply, ERC/DRC, exports, jobs, workspace/library DB
foilfern-network  library download (api.librepcb.org)
```

`foilfern-mcp` owns no domain logic: every tool is a thin adapter that
parses the DTO, calls one editor command or core query, and builds the
response. Logic an agent needs that a UI would also need (auto-placement of
wires, device placement, routing helpers) lives in `foilfern-editor`.

## Process and state

- Binary `foilfern-mcp` (stdio by default, `--http <addr>` for streamable
  HTTP), or embedded in the desktop app (see below). One server holds at
  most one workspace and one project, as shared handles
  (`SessionSlots { workspace: Option<SharedWorkspace>, project:
  Option<SharedProject> }` in `McpState`, shared by all MCP client
  sessions), where `SharedWorkspace = Arc<parking_lot::Mutex<Workspace>>`
  and `SharedProject = Arc<parking_lot::Mutex<OpenProject>>`. Tools run
  their synchronous core work in `tokio::task::spawn_blocking` through
  `McpState::call()`: tool calls are serialized, the workspace and then
  the project are locked into a `Session` (whose fields are the lock
  guards, so tool code reads `session.project()` as before), the tool
  runs, replaced handles (open/create/close) are written back and the
  locks are released before the host is notified. No lock is ever held
  across `.await`. Detached tools lock for capture and publication and run
  their worker on the captured project between those calls.
- `OpenProject { editor: ProjectEditor, file_system (lock), saved_revision,
  upgraded }` lives in the editor crate (`foilfern_editor::OpenProject`,
  `OpenProject::open()` locks and loads), so the app opens projects the
  same way. The `ProjectEditor` (editor crate) owns the project, its
  undo stack and the library element source (the workspace library
  database, shared via `Workspace::shared_library_db()`). Unsaved changes
  include the undo stack's clean state, manual modifications and a pending
  file format upgrade.
  Derived data (plane fragments, air wires) is updated outside the undo
  history through `ProjectEditor::update_derived_data()` (DRC, exports,
  output jobs, `planes_rebuild`). The upstream-compatible directory lock is
  taken on open, so upstream LibrePCB refuses to open the project
  concurrently (and vice versa).
- The workspace is optional: without one, library tools operate on the
  project library only and on library directories passed explicitly.
  `--workspace <dir>` or `workspace_open` selects one; `workspace_create`
  makes a fresh one (used by tests and first-time setup). Opening or
  creating the workspace the session already holds is a no-op instead of a
  lock conflict.

## Embedded in the application

The desktop app starts the server in-process ("watch the agent",
`ui-design.md` decision 4); the standalone binary is just another host.

- Library API (`foilfern_mcp::{host, transport}`): the host creates
  `McpState::new(Arc<dyn McpHost>)`, hands over its own handles with
  `set_workspace()` / `set_project()` (e.g. the project of the active
  tab; takes effect with the next tool call) and starts
  `transport::start_http(state, addr, &runtime_handle)` (feature `http`)
  from any thread: it binds synchronously (a busy port fails at once),
  spawns the streamable HTTP service (`http://<addr>/mcp`, loopback
  `Host` headers only) on the host's tokio runtime and returns an
  `HttpServerHandle` (`url()`, `stop()`, `shutdown().await`; dropping it
  stops the server). Port convention: 8766 (`transport::EMBEDDED_PORT`)
  for our server; Slint's UI debugging MCP server uses 8765.
  `transport::serve_stdio(state)` / `serve_http(state, listener, token)`
  are what the binary uses.
- `McpHost` (all methods default to the standalone behavior): before
  `workspace_open`/`workspace_create`, `project_open`, `project_create`
  and `project_close`, the server asks the host on a blocking thread with
  no lock held; `HostDecision::Allow` (the server does it; the host sees
  the new project in the notice and can open a tab for it),
  `Refuse(message)` (tool error kind `refused` with the host's message) or
  `Delegated(value)` (the host did it itself, e.g. opened the project in
  a tab and hands over its `SharedProject`; for close: the session just
  detaches). Closing only drops the session's handle: a project the host
  still holds stays open and locked. Preconditions (no project open,
  unsaved changes) are checked before the host is asked.
- Change notification: after every tool call which changed the
  session's project (revision, undo stack state, clean state; i.e. all
  write tools, undo/redo, save, derived data) or replaced the workspace
  or project, the server calls `McpHost::changed(&ChangeNotice)` (no
  locks held; keep it short, e.g. post to the UI thread) and bumps the
  `tokio::sync::watch<u64>` channel of `McpState::subscribe()`.
  `ChangeNotice { sequence, tool, project, project_replaced,
  workspace_replaced, revision_before, revision, focus }`; `focus` lists
  the schematics and boards touched by the call (from the change
  journal), so the UI can show them. The UI pulls
  `Project::changes_since(cursor)` and repaints. An atomic write that rolls
  back successfully preserves the revision, history and host notification
  sequence. An incomplete rollback returns an internal error and forces a
  resync.
- Concurrency: UI and MCP edit the same `ProjectEditor` under the same
  mutex, so they share one undo stack: agent writes are groups
  `"AI: <tool>"`, UI commands have their own texts, and undo/redo from
  either side undoes the latest group whoever made it. Agents pass
  `expected_revision` to detect user edits in between (`stale_revision`).
  An open UI group (interactive command in progress) makes agent writes
  fail with `conflict` instead of mixing into it. Lock order for hosts:
  workspace before project, and never call `McpState` setters while
  holding a lock of the current workspace. Long operations keep the
  snapshot/work/apply split (Freerouting, library download): the locks
  are released while the external work runs, and the apply step checks
  the revision.

## Tool conventions

STEP, interactive BOM and graphics entries in `jobs_configure`/`jobs_list` include `output_plan`
with exact paths, output count and page/board/assembly-variant/view identities.
`output_path` remains the native template. Image pages acquire numbered suffixes
when there is more than one page; PDFs keep one filename with multiple page
identities. Page selection and attribute substitution live in core; output naming
is shared by graphics generation and review. Native variant contexts identify
selections and repeated pages; they do not add component filtering absent upstream.

`jobs_list.output_dir` reviews paths under an override directory. Alternatively,
`jobs_run.dry_run:true` reviews the selected jobs and directory without rendering,
rebuilding planes or creating output directories/index/files. Its `output_plan`
reports coverage, resolved files and conflicts. Unsupported native job types are
explicitly unplanned (`complete:false`), not given guessed filenames; their normal
execution remains available. Exact review covers all current configurable presets
(STEP/graphics). Native path ownership/collision rules are unchanged.

`jobs_run.expected_revision` refuses stale review/export requests before doing
work. Normal execution includes `output_plan_matches` (or null for an incomplete
plan) and the actual file list. A mismatch is explicitly partial. Plans reflect
the currently open project's native attribute context, including DATE/TIME;
changing/reopening the context requires another review when those values matter.
Configuration returns its plan directly, so ordinary use needs no extra call.

Output jobs install the same `foilfern-graphics::ProjectGraphicsExporter` and
`foilfern-step::board_exporter()` adapters as the desktop application and CLI.
`jobs_run` executes mechanical STEP and realistic 2D graphics alongside the
manufacturing, interactive BOM and archive jobs. Core owns output filenames,
archives and cleanup; it has no CAD or renderer dependency. The standalone
server's stdio integration test reads its STEP output back through the CAD
backend and checks the realistic board PDF.

`jobs_run.result.step_exports` describes each successfully written STEP file by
job, board, concrete path and scope (`assembly` or `board_only`). Its `coverage`
contains the assembly variant, represented/missing/excluded counts and named
component entries, package/model identities, representation and alignment status.
`model_coverage_complete` concerns model coverage only and is false for PCB-only
exports. Included models have `alignment:unverified`; `mechanical_validation` is
`not_performed`. Missing models or unverified alignment return `outcome:partial`
with warnings while preserving successful STEP output. Failed model loading or
empty solid geometry fails export before replacing the output. Not-fitted parts
and intentional PCB-only omissions are distinguished from missing models.

- Tools address entities by what the agent sees: designators (`"R1"`),
  pins as `"R1.1"` / `"U1.VCC"` (component designator + signal name, or pad
  name on the board) or a designator alone for single-pin components
  (`"GND1"`), net names, schematic/board names; UUIDs are accepted
  everywhere as an alternative.
- Arguments are strict: every DTO denies unknown fields, and the server
  checks the argument names of each call against the tool's input schema
  before dispatch, so a misspelled argument (e.g. `path` instead of
  `directory`) fails with `invalid_argument` naming the key and listing
  the valid ones instead of being ignored. Deserialization errors (wrong
  types, unknown nested keys) are `invalid_argument` tool errors too.
- Units: millimeters as JSON numbers in tool arguments and responses
  (converted exactly to nanometers with `Length::from_mm`), angles in
  degrees. The `apply_mutation` escape hatch uses the core serde
  representation (integer nanometers).
- Write tools take an optional `expected_revision`; a mismatch fails with
  kind `stale_revision` without changing anything. Every write is one undo
  group labeled `"AI: <tool>"` and returns `revision`, the created/affected
  entities re-read from the model, and the `Change` events.
- Response envelope (`structuredContent` + a short text summary):
  `{ "outcome": "complete"|"partial"|"failed", "revision": n, "result": {...},
  "warnings": [...] }`. Errors map `project::Error` & co. to stable kinds
  (`not_found`, `invalid_argument`, `conflict`, `stale_revision`,
  `no_project`, `no_workspace`, `io`, `network`, `not_available`, `refused`,
  `cancelled`, `budget_exhausted`, `internal`) plus the message.
- Checks never read as passing when they did not run: `run_drc` returns
  `ran: true` and the message list, or an error.

## Tool surface

Use `tools/list` for the tool inventory and request schemas.

Since API 92 `server_info.host_tools` reports the local programs behind
datasheet text: `pdf_extraction` (`available`, the `pdftotext` and
`pdftoppm` paths found on `PATH`, the tools that use them and how to install
Poppler) and `ocr` (`available`, `max_pages`, whether `MISTRAL_API_KEY` is
set and the OCR program path). It only searches `PATH`; nothing runs. When
neither is available, `server_info` warns that new datasheets cannot be read.
Since API 95 `docs_cache` is the datasheet cache shared by all workspaces, or
`null` without one.

`server_info` reports package and file-format versions and
`api_capability_version` (currently `101`, including routing along sketches and in bundles, arranged and hidden part names, supply widths over all layers, leftover copper, pins shut in by a line through their part, detours for copper below critical nets, chip markings, undo history and named checkpoints across processes, ground stitching, return path warnings for critical nets, 3D model placement checks, library edits in the open project, board text and page note editing, page-wise datasheet recognition with a shared cache, whole-page schematic composition, thermal relief review, placement-based strategy selection, joint pad escapes, regional capacity planning, standalone KiCad boards, selectable copper import, verified net-tie groups, hierarchical and legacy KiCad schematics, negotiated routing, assembly review, standalone pad inventory, automatic strategy comparison, checked plane-net recovery, selectable builtin order, explicit board placement, checked plane fills, SMT pad fanouts, isolated pads, sparse ball grids, ball grid creation, part reference checks, project datasheet sync and lookup, mixed series directions, single-call schematic reviews, automatic local layouts, categorized routing-check deltas and explicit check status, read-only STEP/graphics output plans, contextual pin-number previews, explicit board-view metadata, initial device legend placement, STEP assembly coverage, paired board previews, electrical import evidence
and explicit structural ERC coverage, named ERC subjects, scoped
text-change events and reports, supplier acquisition,
official KiCad imports, rendered board-placement reviews, declared connector axes, scoped legend targets and bounded legend placement).
Its `build` object contains
`source_commit` (full Git commit ID or `null`) and `tracked_source_state`
(`clean`, `dirty` or `unknown`). The state covers staged and unstaged changes to
tracked workspace files. Untracked files, external dependencies and build inputs
outside the checkout are outside that check. Builds without usable Git metadata
report unknown provenance. The values are captured at build time.
`cargo_profile` is Cargo's `PROFILE` label (`debug` or `release`), which groups
custom profiles by inheritance. `cargo_opt_level` reports Cargo's optimization
setting for the MCP crate. Record the actual build command for timing comparisons.

Declarative schematic creation and board placement (P1) start with an open
native project. Saved schematic and board requirements (P2) are checked
during design apply. Design previews have worker status and cancellation.
Schematic previews can return matched images.

`routing_compare` compares automatic or explicit strategies using checked
results and path preferences. Local repair and region-based placement searches expose progress,
time budgets and cooperative cancellation. The retained-candidate capacity
does not bound the total number of active preparation workers.

Session / project:
`server_info`, `workspace_open`, `workspace_create`, `project_create`,
`project_open`, `project_save`, `project_close`, `project_summary`
(metadata, pages, boards, counts, revision, unsaved changes), `undo`, `redo`,
`history`, `checkpoint_create`, `checkpoint_restore`, `checkpoint_remove`.

#### Undo history and checkpoints on disk (API 96)

`project_save` writes the undo history next to the project, so `undo` and
`redo` go on in the next server session or command-line call. The files are in
`.foilfern/` in the project directory, which has its own `.gitignore`. LibrePCB
ignores the directory. The history keeps the last 200 steps, at most 64 MB.
Changes which are not saved are not in it. When another program changed the
project files in between, the history no longer fits. It is then dropped, and
`project_open` says so.

`checkpoint_create {"name":"before-routing","note":"placement checked"}` keeps
the current state, saved or not, under a name. It is on disk at once and does
not depend on the undo history. `checkpoint_restore {"name":"before-routing"}`
returns to it as one undo step, and that step can be undone. `history` lists
the checkpoints. `replace:true` overwrites a name, `checkpoint_remove` forgets
one. Use them instead of copies of the project directory to compare variants.

### Declarative schematic updates

`design_preview` takes a version 1 document and returns a semantic `diff`,
the number of checked pin memberships, a preview ID, the selected schematic
UUID and a native page render. Set `create_schematic: true` to use `schematic`
as an exact sheet name and create the page if missing. Apply and undo include
the page itself. Omit `create_schematic` to select an existing page.
For checked replay, set `include_images:false` to skip rendering on both
schematics and boards. The preview ID, diff, checks, apply restrictions
and patch workflow remain available. No PNG attachments, `image` or `images`
metadata are returned. This option conflicts with `compare_images:true`
or `image_region`. Images are included by default.
Set `compare_images: true` to attach two PNGs with one common extent, scale
and origin. The `images` array names them in MCP content order, `after`
followed by `before`. A new sheet has a blank before image.
Set `image_region` to `{"min":{"x":20,"y":-10},"max":{"x":60,"y":10}}`
to request the same pair cropped to a rectangle in native sheet millimeters
with positive Y up. Both axes must have positive extent. The output fits the
region without stretching and fills any padding with the page background.
The read-only `render` tool accepts the same `image_region` on schematic
and board targets. It returns one image of the live model with the requested frame.

The server captures the source under the session lock, then plans, checks and
renders on the detached model. One design preview may run per server state.
A second request returns `conflict` and can be retried. Other tools can use
the project while the preview runs. A changed revision, save context, library
source or open project causes publication to return `stale_revision`.

`design_preview_status` returns the active job UUID, stage, elapsed time,
remaining budget and the last terminal outcome. The stages are `capture`,
`plan`, `check`, `render` and `publish`. `budget_ms` is optional and begins
at admission. `design_preview_cancel` takes the active job UUID and requests
a cooperative stop. The worker checks between phases, components and wire
groups, and between the two comparison frames. An in-flight library lookup,
wire group, ERC check or individual frame can
finish before the next checkpoint. Cancellation or expiry returns
`cancelled` or `budget_exhausted` and prevents publication. The terminal
report is available after worker capacity is released. This status and the
cancel request use the worker state directly, without locking the project.
The terminal `outcome` can be `complete`, `stale`, `failed`, `cancelled`,
`budget_exhausted` or `request_ended` if the request ended before publication.

The `erc` report compares the source and proposed project and lists
`introduced`, `inherited` and `resolved` findings. Matching uses the rule and
native object identity, so text and designator changes alone do not count as
new findings. Each entry uses the same format as `erc_run`. An inherited
finding includes `previously_approved` when its approval status changes.
The preview leaves approvals and the project revision untouched. ERC findings
are advisory here. Review them and run `erc_run` on the applied result.
The [ESP32-C3 EN/RESET example](examples/esp32-c3-en-reset.json) targets the
saved comparison board. Bind each document key to a component instance UUID
from `component_get` or to an existing `designator`. Use a UUID to keep the
binding after a rename. In `nets`, address pins as `key.pin`. The existing
circuit must match the listed memberships. Unlisted endpoints can share those
nets elsewhere on the project.

Value, designator, position and rotation edits take `expected` and `set` values.
To edit a designator, bind by `uuid` and use `name`, for example
`{"expected":"R1","set":"R2"}`. The target name must be free, and the
component keeps its UUID and connectivity.

Use `components.<key>.attributes` to update selected instance attributes
together with other component edits. For example,
`{"LIMITS":{"expected":null,"set":"0.1%"},"OLD":{"expected":"x","set":null}}`
adds a string and removes a known old value. Both keys are required for
each attribute. A literal `null` denotes absence. An empty string is a stored
value. An existing typed attribute keeps its type and unit, so supply the
raw value in that unit. Invalid typed values, ambiguous or reserved keys and
stale baselines reject the preview. Unlisted attributes, selected parts and
part attributes stay intact. Read current values from `component_get` or
`component_list` with `include_details:true`. Specify plain initial strings
under `add_components.<key>.attributes` when creating new instances.

Use `components.<key>.part` to change the orderable part of an existing
instance while keeping the device and its footprint. Get all baselines in
one `component_list` call with `include_details:true`. Copy the
`part_baseline` object from each record, add `set`, and preview the edits
together. A single assignment looks like this.

```json
{
  "version": 1,
  "schematic": "Main",
  "components": {
    "pullup": {
      "designator": "R1",
      "part": {
        "device": "<selected device UUID>",
        "expected": null,
        "set": {"mpn": "P-10K", "manufacturer": "Example", "attributes": {"SKU": "A1"}}
      }
    }
  }
}
```

Both `expected` and `set` describe the whole selection. They require a
nonempty MPN for a part, with manufacturer defaulting to an empty string
and string attributes to an empty map. An explicit `null` means no selected
part. To clear a selection, copy the new baseline and supply `"set":null`.
Omitting `part` preserves it. The device UUID must match even on replay.
If the desired selection is already present, the diff is empty. A different
current selection must match the complete baseline, including attributes.

`component_get` and detailed `component_list` provide `part_baseline` only
when the instance has exactly one assembly option and zero or one part
that can round-trip through this format. Multiple options, multiple parts,
an existing blank MPN, typed part attributes and duplicate or reserved keys
block this edit. The original `assembly_options` remain available for review.
The operation preserves device attributes, assembly variants and other
instances sharing the library device. An explicit `do_not_populate` edit in
the same document still applies. The selected part is local to the instance.
For selection restricted to native library entries use
`component_update.selected_part`. Verify part identity, ratings and package
separately before treating a free-form MPN as a purchasing decision.

Component-level placement fields require a single symbol on the selected
sheet. To edit individual gates, use `components.<key>.symbols` keyed by
placed symbol UUID from `schematic_get` or `component_get`. Each entry accepts
`position`, `rotation` and `mirrored`, with `expected` and `set` values.
Use one placement form per component. Apply absolute text positions for a
transformed symbol in a separate preview.
Omitting a field preserves its current value. When the current value equals
`set`, it contributes an empty diff. A third value produces a conflict and
identifies the managed field. Positions are in millimeters and rotations are in
degrees.

Use `block` to position new or bound components inside a rectangle on the sheet.
New members are addressed by `add_components` keys and omit initial `position`.
Their initial rotation and fields are applied before packing.
Specify `members` in visual order, `min` and `max` corners
as `{x,y}` in millimeters, `direction` (`row` or `column`), and a minimum `gap`
in millimeters. A row runs left to right, a column top to bottom. An optional
`baseline` gives the common Y coordinate for a row or X for a column. Each
symbol retains its grid phase, so a symbol off the grid can end up slightly
offset from the baseline. With no baseline, members are packed along the top
or left edge of the area. When a member does not fit (API 90), the error names
it by designator, gives its size with fields and wire stubs and the area size,
and lists what took the space, such as `page note "<text>"`, another
symbol, its field or a net's wiring. Anchor errors name notes the same way.
Since API 93 a connection by an unknown pad name lists the package's pads
with their signal names, and points at the pad of a signal with that name.
A block error also says where the member would land: after which
earlier members and gap, on which baseline, its span in page millimetres,
by how much it misses each edge of the area, and the area bound that would
contain it (for example `max.x 76.20`). Members keep their pins on the grid,
which can shift each by up to one step, so an area that fits the sum of the
sizes can still be one step short. Wiring is named with its parts when it
joins at most three (`net GND wiring of C5`).

List only the members whose positions the document may change. Surrounding
components, wires and annotations stay in place. Existing symbol fields and
independent wire stubs move with their symbol. To move members joined by a
shared wire, include a wire group covering every pin of that
segment, including any fixed pins. Preview places the members and redraws
those groups together. Omit `paths` for automatic routing after the final
placement. A bus tap or an unlisted pin on a replaced segment
causes the preview to fail. Each member requires a single symbol on the
selected sheet. `block_position` entries report the changed positions and
the preview reviews annotation overlaps for the block.

`schematic_review` finds overlaps involving symbol fields, pin names and numbers,
net labels, page notes, schematic wires and drawn symbol artwork on the live sheet.
Artwork means outlines, filled shapes and pin lines tested against their painted
shape; a shaded symbol body counts only at its outline, and pin names and numbers
are tested only against other symbols' artwork. Such findings name the touched
symbol as `{"kind":"symbol_artwork","component":...}`. Pass `components` with designators
or component UUIDs to focus the review on their symbols and attached labels.
Each finding identifies both annotations and the overlap rectangle as
`[min_x,min_y,max_x,max_y]` in sheet millimeters. In `design_preview`,
bound and new components are reviewed automatically. `review_components` adds
document component keys to that review.
`annotation_changes` reports `introduced`, `inherited` and `resolved`
overlaps. Matching uses the two annotation identities regardless of their order
or position. `annotation_overlaps` lists all findings in the proposed sheet.

For a print review pass `check_export_fields:true` to `schematic_review` or
`design_review`. The schematic editor and the exporter use different fonts.
One export drawing per sheet checks the visible symbol fields with the local
export fonts and default graphics settings. `export_fields.checked` counts
visible fields in scope. Each entry in `export_fields.contacts` identifies
the component, symbol, field UUID and placement, its export `bounds_mm`, and
whether those bounds meet drawn paths (including wires) or a text/image box.
The `components` filter selects fields to report, keeping the whole sheet as
obstacles. Contacts return `partial` for visual review. These conservative
checks are separate from the editor metrics and do not test every glyph,
custom layer setting or font on another computer.

`schematic_review.metrics` measures the whole page regardless of `components`:
`symbols`, `content` (visible bounds, width and height in mm), `symbol_fill`
(symbol body area over content area), `wires` (`lines`, `total_length_mm`,
`longest_mm`, `bends` at two-line junctions, proper `crossings` between
segments, `diagonal`), `nets` (`nets`, `segments`, `labels`, `split_nets` drawn
as several segments, `pin_span_mm` as the summed half perimeter of each net's
pins on the page, `unwired_pins`) and `off_grid` symbol origins, pins,
junctions and labels. `defects` lists `symbol_overlaps`, `different_net_wire_overlaps`
(collinear stretches longer than 0.1 mm), `foreign_wire_contacts` (a wire end
on the interior of another net's wire) and `wires_through_symbols` (an
orthogonal wire drawn across a symbol body or outline away from its ends). `defect_count` counts them and
`readability_issues` adds the annotation overlaps. Defects make the outcome
`partial`; the other values are comparison measurements without thresholds.
The check uses annotation bounds from the schematic scene. Findings are advisory.

Use `wire_groups` for pins that should be joined by visible wires on that
sheet. Each entry gives an existing `net` and at least two `pins` in the same
`key.pin` form. Group pins are checked against the circuit just like the
memberships in `nets`, so they only need to be listed once. The editor tries
local orthogonal routes at the proposed positions and labels each new group.
The diff lists the UUIDs of the segments it would replace. If a replacement
would touch a segment with a pin outside the group or a bus connection, the
preview fails. Pins already physically connected satisfy the group, preserving
its existing wire geometry.

For explicit wiring, add `paths` to a wire group. Each path lists pin names
and absolute points `{x,y}` in mm. Omit `pins` to infer them from the pin
vertices, or supply it explicitly to check that every listed pin appears.
`verified_pins` counts each resolved circuit signal once across the document.
Edges must be orthogonal. The paths form one connected segment, and a branch ending on
another path splits it at a shared junction. A single-pin group can draw a
stub. Separate segments on the same net go in separate groups. To show their
relationship, place a `label` on each wire or use supply symbols. `label` is
an optional point on the wire; its orientation follows the edge there.
For either axis of a waypoint or label, replace the numeric coordinate with
`{"pin":"cap.1","offset":2.54}` to use that pin's final coordinate plus the
signed offset in mm. The offset defaults to zero. For example,
`{"x":{"pin":"cap.1"},"y":{"pin":"switch.1","offset":2.54}}`
aligns the point with the capacitor pin and puts it 2.54 mm above the switch
pin. References must belong to that wire group. A pin itself is written as a
string vertex, such as `"cap.1"`.

The preview checks explicit wires against symbol bounds, unrelated pins,
buses and other wires, including other explicit groups in the document. It
rejects touching, overlapping or crossing wires between distinct groups.
Segments being replaced are excluded from collision checks. The diff reports
the requested paths and the segment UUIDs they replace. Identical geometry
and label placement are a no-op. On a new sheet, `connect` with
`assign_only: true` assigns the net without drawing stubs or moving supply
symbols. After assigning nets and placing symbols, use `schematic_get` to
read absolute pin positions before describing paths.

Use `notes` to add free text to the schematic with `text`, `position` and
`height` in mm. An identical note at the requested position is a no-op.

Use `symbol_styles` to replace rectangular placeholders with native artwork.
Keys are project library symbol UUIDs from `component_get.symbols[].library_symbol`.
The `capacitor` and `normally_open_push_button` styles accept two aligned,
opposing pins. The [four-terminal crystal example](examples/esp32-c3-crystal.json)
uses an object with `style: "crystal"`, `resonator_pins`, and `case_pins`.
Each pair lists two distinct library pin UUIDs from `component_get.symbols[].pins[].uuid`.
The template accepts a row of opposing resonator pins and a matching case row
below it in the library symbol's coordinates. The case leads are drawn
independently. Any shared ground connection comes from the schematic.
A style expects a single plain rectangle. A symbol already using the requested
outline is a no-op. Other artwork is refused.
The edit affects the shared symbol in the current project's library. The diff
lists every affected designator, including uses on other sheets. Pins, pin
names, component text positions, wires and device mappings are preserved.
The templates move pin names that sit on the lead axis away from the lead.

Call `design_apply` with the latest preview ID in the same open project to
apply the rendered patch in one undo group. An edit or save invalidates the
preview, and applying an empty diff leaves the revision and history intact.
Since API 95 the result counts `new_overlaps`, the text overlaps listed in the
preview's `annotation_changes.introduced`, and warns about them. In a batch
nobody looks at the preview in between: set `refuse_overlaps:true` there, and
such a preview is refused and stays available.
Use `design_discard` with that ID to release a completed preview while keeping
the revision and undo history. A new completed preview replaces the previous
one. `design_preview_cancel` acts on an active job UUID.

For local CLI processes, use the [saved patch workflow](mcp-schematic-workflow.md#keep-the-reviewed-layout-between-cli-calls).
This is a CLI option only. The MCP schemas and the lifetime of preview IDs
are unchanged. `call design_preview --patch FILE` creates a new file with the
reviewed operations, added library files, schematic requirements and board
review state. The first PNG can be extracted with `--png FILE` (the after
image for paired comparisons). Additional images remain inline.
Use `--png-dir DIR` to save all images in the comparison.
`call design_apply --patch FILE --save` takes no preview ID. It restores the
operations for normal atomic apply and save without rerunning placement.
Use the same binary for both calls. Only load patches you trust. The version
header and SHA-256 checksum detect format errors and accidental corruption
but do not authenticate the producer.

For routing, `call routing_prepare --patch FILE` saves an acceptable trial.
`call routing_compare --patch FILE` saves the recommended candidate. Since API
102 every tool that prepares a candidate takes the option, for example
`routing_copper_prepare`, `routing_edit_prepare` and `plane_stitch_prepare`.
Without a recommendation, or if the candidate is not acceptable, no file is
written. The trial result is still printed, with `patch_path: null` and
`patch_error`, and the process exits with status 1. An existing file is refused
before the search begins.
In a new process `call routing_apply --patch FILE --save` restores the exact
copper, including retained refill operations. The CLI repeats board checks
on a snapshot before ordinary apply and never reruns pathfinding. Design
and routing patches have distinct headers and are local CLI files only.

Since API 92 `batch` takes `--patch FILE` as well. Without `--save` the last
design preview or routing candidate of the batch writes the file, so earlier
calls can edit and save the project first, and later ones such as
`routing_preview` can draw it. With
`--save` the file is replayed into the batch's one `design_apply` or
`routing_apply` call whose arguments are `{}`, and later calls (for example
`unrouted` and `drc_run`) see the applied result. A batch without such a
call is refused before it runs. In either form the project must be saved
when the patched call starts. A local call that produces a preview or
routing candidate, with no later apply or discard in the same batch and no
`--patch`, adds a warning that the result ends with the process.

Patch calls require a clean, saved project. A fresh process has no useful
prior revision number. Instead, compare project UUID and SHA-256 over
length-prefixed relative paths and contents of the project file, format
marker and the trees under `project`, `circuit`, `schematics`, `boards`,
`library` and `resources`. Store the patch and images outside those inputs.
The CLI checks this fingerprint before and after planning, and again on
reopen. An edit that leaves these bytes unchanged does not invalidate a
patch. Lock files at the root and generated output do not participate.
The usual project lock protects editing. The patch does not persist undo
history. A stale patch requires a new preview.


Use `add_nets` to create any missing named nets before adding parts. Existing
nets retain their UUIDs and classes. Use
[`add_components`](examples/esp32-c3-add-decoupler.json) to add parts to the
selected sheet. Each entry provides a stable key, the initial designator,
the exact component and device UUIDs, a value and a map of package pad names
to net names. Specify `symbol_variant` to select a particular library variant.
For a schematic-only part, omit `device` and use exact component signal names
in `connections`. The preview reports the pad, signal and library UUIDs.
Omit the initial position for automatic placement. Set `mirrored: true` for
an initial mirrored symbol, for example a header with pins facing left.
For a component with one placed symbol, `fields` sets initial reference and
value placement. Use `name`, `value` or a text UUID as the key. For example,
`{"name":{"offset":{"x":2.54,"y":1.27},"rotation":0,"height":1.5}}`
sets a horizontal designator relative to the final symbol origin in sheet
axes. Omit a field property to use the library default. The position is
the text's alignment anchor, which `schematic_get` reports as
`texts[].align` (`h` left/center/right, `v` top/center/bottom); since
API 90 a field can set `align`, e.g. `{"align":{"h":"left"}}`, so offsets
mean the same for every symbol. Replaying the same
entry keeps subsequent designator, placement and field edits. A changed part, value or pin
membership reports a conflict. The key is stored in the component's native
`FOILFERN_DESIGN_KEY` attribute. Apply and undo include the embedded library
files. `nets` assertions and `wire_groups` can refer to new component keys in
the same document. Set `assign_only: true` on a new part to supply its wires
with explicit paths. By default each assigned pin gets a labeled stub.
Use `board_layout` to place those parts on the PCB in the same patch.

Use `remove_components` to delete component instances by UUID. Repeating an
already applied removal is a no-op. Use `pin_nets` to change a bound pin's
membership, for example `{"r.1":{"expected":"EN","set":"RESET"}}`.
Both fields are required. Use `null` for an unconnected pin. The destination
must exist or be declared in `add_nets`. A third membership is a conflict.
The preview refuses a cascade that would also change an unlisted pin's net.
After reconnecting a pin, `wire_groups` can replace its default labeled stub.
Reconnecting with a stub requires one placed pin for that signal on the
selected sheet. Component removal includes its gates on all sheets. Embedded
library elements and previously unused nets are retained. A net that loses
its last schematic use is removed unless the document ensures it in `add_nets`.

Use `rename_nets` keyed by net UUID from `net_list` to change a name while
preserving net identity and geometry. Each value has `expected` and `set`
names. A name already taken by another net is a conflict. Renames run before
`add_nets`, pin edits and wire groups, so those fields use the resulting names.

`no_connects` sets visual no-connect markers on the selected sheet. Keys use
`key.pin` and can refer to existing or newly added components. Set a key to
`true` to mark an open pin or `false` to clear its marker. A `true` entry
on a connected pin is a conflict. `schematic_get` reports whether each pin
currently displays the marker. A later connection hides it and a later
disconnect reveals it again unless it was cleared. Undo and native project
save include the marks. The marks do not change electrical membership or
ERC. Foilfern uses the same sheet asset as for imported KiCad marks.

Review `board_impact` before applying a topology change. It lists each
affected board and UUIDs of removed or changed traces, vias and planes,
removed devices, and surviving planes on affected nets whose fills can change.
This evidence describes the editor patch and the affected plane nets. Use
board checks separately to evaluate the resulting physical connectivity.

The [ESP32-C3 dev board](examples/esp32-c3-devboard.json) creates a complete
one-page schematic with explicit wiring, notes and initial symbol fields.
Install `LibrePCB Base`, `LibrePCB Connectors`, `Espressif Systems` and `C&K`
in the workspace, create a project, then send the document to `design_preview`
and apply the reviewed patch. It creates `Main` if needed. The document pins exact
library identities. If a library update changes a selected part, resolve it
again through `library_element` and verify its pad mapping and pin positions.

Set `review_components` to document keys to check annotation overlaps in the
preview. The report uses the same bounds check as `schematic_review` and
includes findings involving the selected symbols or their connected segments.
Use `text_positions` under an existing component to move its reference or
value independently of the symbol. Each entry is keyed by the text UUID from
`schematic_get` and uses `expected` and `set` positions in millimeters.
Preview symbol moves and absolute text positions in separate requests.

Use `place_text` to fit one symbol field inside a rectangle on the selected
sheet. Bind the part in `components` or `add_components` and pass its document
key, `text` (`name`, `value`, or a placed text UUID), and `min` and `max` in
sheet millimeters. For example, to place the value of an existing U6:

```json
{
  "version": 1,
  "schematic": "esp-pd",
  "components": {"monitor": {"designator": "U6"}},
  "place_text": {
    "component": "monitor", "text": "value",
    "min": {"x": 208, "y": -161}, "max": {"x": 263, "y": -125},
    "step_mm": 0.8
  }
}
```

The field stays where it is if its bounds already fit with the requested
clearance. Otherwise the planner checks a grid from the lower corner,
including the upper edges, in order of distance from the current anchor.
Ties use X then Y. The default step is 0.635 mm and the default clearance
from visible geometry is 0.5 mm. A grid may contain up to 4096 positions.
The search runs after other edits in the document and checks both the resulting
schematic scene and the local export drawing, including on sheets without
images. Supply a text UUID for multi-gate components. A field can
use either `place_text` or an explicit `text_positions` entry.

`text_placement` reports the field UUID, position, trials and status (`moved`,
`unchanged`, `no_fit`, `locked`, or `not_visible`). A move appears in `diff`
as `text_position`, and the preview includes annotation changes for the target
component. On sheets with embedded images the planner also checks the export
geometry and font used by the PNG preview.

### Declarative board placement

API 80 removes `device_auto_place`. For a group, supply the positions and
rotations in `design_preview` under `board_layout.placements`. A placement
can also be relative to a device pad. Review the result and use `design_apply`
to commit it. For one device, use `device_place`.

Inspect `courtyard_review` in `board_get` and `device_place`, or under
`board_layout` in a design preview. The review tests the positive-area
intersection of actual courtyard polygons and circles on the same board
side. It uses the board geometry arc tolerance. Touching edges are allowed.
Each pair includes component IDs, designators, the physical courtyard
layer and the overlap bounds in mm. Previews distinguish new pairs from
inherited ones with `introduced` and `introduced_count`. A null value means
the comparison is unavailable. A missing courtyard is reported separately
from an overlap. No body rectangle is substituted.

The report caps pairs at 128 and samples up to 24 missing courtyards.
Check `complete`, `missing_count`, `truncated` and any `error` before using
an empty list. A courtyard-to-courtyard overlap is advisory. Native DRC
and apply checks still enforce the body-to-courtyard rules separately.

New placements through either path share the editor's bounded search for
silkscreen text at the final device pose. Clear text stays in place.
For blocked text the search tries 32 translations without resizing, rotating or changing layers.
Search steps are half the text height, clamped to 0.5–2 mm, at radii 1/2/4/8 steps
in eight board-axis directions. At most 16 legend texts per new device are searched.
Since API 93 a clear position whose text is nearer another device's courtyard
than its own (a name that would read as the neighbour's) is used only when no
clear position beside its own device exists.
Checks use native stroke geometry, board/cutouts, configured mask clearance,
other text and courtyard/outline geometry. Missing device outlines prevent an
unqualified clear claim and automatic movement under uncertain courtyard coverage.

Since API 92 a move, rotation or side change of an existing device, through
`device_place` or `design_preview` `board_layout.placements`, runs the same
search for that device's texts at the new pose. Texts are stored on the
board and turn with the device, so a half turn near the edge used to leave
the name outside the board. Clear and locked texts stay; only texts that
the move left outside the board, on a mask opening, over a courtyard or on
other text are nudged. `device_place` reports them in `legend_refit`, with
the same fields as `initial_legend`; `board_layout` adds `board_legend` diff
entries with `moved_device: true`. Devices with an explicit legend search
keep it. A call that keeps the pose leaves the texts alone.

`initial_legend` reports scope `legend_geometry`, `full_board_drc:false`, scoped
text edits/bboxes, attempts, checks before/after and missing geometry references.
Statuses are `unchanged`, `moved`, `no_fit`, `locked`, `unverified` or
`budget_exhausted`. `verified_clear` requires all checks and courtyard coverage.
`has_unresolved` produces a warning and `partial` for real conflicts or failed
mandatory checks. Missing optional courtyard coverage alone yields a warning
without failing placement; `has_unverified` and `verified_clear:false` retain the
limitation. This evidence does not certify a whole-board DRC result. Declarative
review still runs its ordinary full before/after checks and rechecks legend after
any local routing repair.

The initial text edits belong to the same undo group as placement. Moving or
replacing existing devices does not rerun this search. Explicit `legend_placements`
own the annotations of their targeted device, including newly placed devices.
For a new declarative device with `locked:true`, text placement runs before its
requested final lock; existing locked text is never unlocked. The interactive
editor runs the same search at final drop, after cursor movement/rotation/flip.

For dense boards, opt in to a joint search for the printed names of newly
placed devices. For example, a test pad can show the signal from its value
at a fixed center while the capacitor name finds its own position.

```json
{
  "version": 1,
  "board_layout": {
    "placements": {
      "TP1": {"position": {"x": 8, "y": 10}},
      "C1": {"position": {"x": 15, "y": 10}}
    },
    "pack_legend": {
      "height_mm": 0.8, "stroke_width_mm": 0.15, "gap_mm": 0.2,
      "labels": {"TP1": {"text": "{{VALUE}}", "position": {"x": 8, "y": 13}}}
    }
  }
}
```

`pack_legend` requires one unlocked `{{NAME}}` on the printed names layer per
new device. It preserves other text and existing devices, including on replay.
The height and stroke must meet board minima. Use a height up to 10 mm, a
positive stroke narrower than the height and a gap of 0–5 mm (default 0.2).
`labels` keys match `placements` keys. An override may provide a single-line
template, a fixed center in board coordinates, or both. Fixed centers accept
an absolute `rotation` in degrees (default zero). Explicit `legend_placements`
own their devices and cannot share them with a label override.

The planner reserves fixed labels first. It samples horizontal and vertical
text on a 0.25 mm grid extending 6 mm from the footprint edges. It keeps
one pose per rotation and 0.5 mm cell before the 256-choice cap. After each
reservation it updates the number of free choices for all remaining names.
If a name has no free choice, it can try up to 2048 alternative boxes for
the single automatic label blocking a candidate. Fixed labels never move.
These reservations order up to 32 exact trials per name. Unplaced labels
keep their original ink. `gap_mm` is a spacing preference for the boxes. Mask openings,
curved edges, cutouts, other text and bodies are checked again with the
native ink geometry. As with ordinary placement, inspect the preview to
confirm that the selected labels are easy to associate with their pads.
This bounded search may miss a feasible layout. A name without a clear pose
blocks apply, and the blocker lists the parts concerned. A footprint without a
courtyard does not block by itself (API 95): its name is packed around an area
estimated from the pads, and `estimated_courtyards.components` lists such parts
for a look at the image. Inspect `initial_legend.texts`, adjust fixed centers
or device placements, and preview again. Changed text, alignment and dimensions
appear alongside the pose in the scoped edit.

When packing rejects a label the corresponding row includes
`packing_failure`. The unmodified default can have clear `checks_after`,
so use `verified_clear` for acceptance. A rejection sets it to false and
sets the aggregate `has_unresolved` and `has_unverified` flags.

* With `fixed:true`, `proposed` describes the rejected request, including
  its template, rendered text, position, angle and size. For an automatic
  search the example is the last exact trial, a candidate blocked by a
  packed label, or a nearby box rejected by fixed obstacles. It is null
  when the footprint could not be evaluated.
* `box_conflicts` lists conservative exclusions (`board_edge`, `stop_mask`,
  `device_body`, `existing_text`, `packed_label`). Owned obstacles give the
  designator and UUID. The mask is a union with no single pad identity.
* `exact_checks` gives the attempted pose's ink checks when available.
  Null means the search stopped before testing that pose. Also check
  `unknown_devices` for missing geometry. A subsequent final-check failure
  on a successfully moved label is reported in `checks_after`.

Since API 90 legend checks estimate the extent of a same-side device with
neither a courtyard nor a package outline, as imported EasyEDA and many
KiCad footprints are: the bounding box of its pads on that side's copper
and its own legend polygons and circles, expanded by 0.25 mm (nominal
IPC-7351 courtyard excess). Such devices are listed by designator in
`estimated_courtyards`. Only a device without any of that geometry stays
in `unknown_devices` (with `unknown_designators`), and a warning names
those devices. Each legend attempt reports `blocked_by`, a list of
`outside_board`, `mask_overlap`, `courtyard_overlap`, `text_overlap` and
`unknown_device_geometry`, so a rejection always states its reason.
Estimates guide the search but are not verification: a new-device label
checked against an estimated courtyard keeps `verified_clear: false`.

Board-only `design_preview` documents accept `compare_images:true` and optional
`image_region` in board coordinates without selecting a schematic. Set
`include_images:false` to check board placement and routing without drawing
either side. When requested, comparative board images
are ordered after/before at a shared viewport; `board_layout.images` identifies
attachment indices, target board, state, side, dimensions and shared region.
`board_layout.image` remains the after-image metadata. In combined documents,
board attachment indices include any preceding schematic images; the top-level
`image_region` retains its schematic meaning.


Supply `board_layout` in a version 1 design document. Omit `schematic` for
a board-only update, or include the two sections to plan and apply them in
one operation. Select the board by name, index or UUID. The first board is the
default. Placement keys resolve to document component keys, designators or
component instance UUIDs. New parts can use the same keys as `add_components`.

```json
{
  "version": 1,
  "board_layout": {
    "regions": {
      "connector": {"min": {"x": 6, "y": 9}, "max": {"x": 8, "y": 11}}
    },
    "placements": {
      "J1": {"position": {"x": 7, "y": 10}, "rotation": 90, "side": "top",
             "locked": true, "region": "connector"},
      "U1": {"position": {"x": 16, "y": 10}},
      "C5": {"relative_to": {"component": "U1", "pad": "5",
                             "offset": {"x": 1.2, "y": -0.8}}}
    }
  }
}
```

For an unplaced part, choose either `position` or `relative_to`. The latter
uses the final position of the anchor's origin or of a pad named by package
pad name or footprint pad UUID. Offsets are in board X/Y millimeters.
Rotation is in counterclockwise degrees. New placements default to zero
rotation, the top side and unlocked. Optionally specify exact library
`device` and `footprint` UUIDs. On an existing placement these UUIDs act as
identity assertions. A named region checks the device origin against the
inclusive bounds in board millimeters.

For an existing placement, omitted pose fields keep their current values.
To change a field, provide its current value in `expected`, for example
`"expected":{"position":{"x":15,"y":10}}`. A field already at the requested
value is a no-op. Moving, rotating or flipping a locked part requires a
separate reviewed unlock.

`board_layout.requirements` takes entries with `id`, `source`, `severity`
and `check` from [saved board requirements](#saved-board-requirements).
The selected board is implicit. Existing IDs must resolve to the same
rule. New IDs are saved with the patch. Use a saved `device_region` check
for a region that should also constrain later edits.

The semantic `diff` reports device poses and new saved rules.
`board_layout.changed_traces` shows the UUIDs and endpoint positions of
traces that follow the moved pads. The board report includes DRC, rebuilt
planes, connectivity, region checks and saved requirement evidence.
`applicable: false` lists why apply is blocked. New devices can introduce
expected air wires. The check still blocks increased gaps among the
previously placed terminals of any existing net, new DRC errors, courtyard
conflicts and failed hard rules. Use `unrouted_after` to see the total
remaining connections, including new devices.

Board placement previews include a candidate PNG, even when checks block apply.
Set `board_layout.image_side` to `top` (default) or `bottom`.
`board_layout.image.index` identifies the image among MCP image content blocks:
index 0 for board-only previews; for combined documents the board image follows
the schematic image(s). It shows the checked candidate, including any reviewed
repair and fresh derived plane/air-wire data. It does not mutate the live board.
`board_layout.devices` contains the selected devices and their absolute pad
positions/rotations using the same schema as `board_get`. Coordinates remain in
board X/Y even for a mirrored bottom-side view. Connector mating direction is not
inferred from pad numbering or the rendered image.

Device read-back (also in placement previews) includes `connector_orientation`.
An instance or library-device string attribute
`FOILFERN_CONNECTOR_MATING_DIRECTION` can declare `+x`, `-x`, `+y` or `-y` in
footprint-local axes, pointing from the connector body toward the external plug.
Instance attributes override library-device attributes. Status `declared` reports
the attribute source, local axis and a unitless `board_vector` transformed through
the native device placement, including bottom-side mirroring. The vector uses
board X/Y coordinates, independently of viewing side, rounded at nanometre
precision for a one-millimetre reference axis. Missing metadata gives `unknown`;
unsupported values give `invalid_metadata` without falling back to a direction
guess. When any device is `unknown`, `board_get` adds one
`connector_orientation_hint` explaining how to declare the attribute with
`component_update`. A declaration is metadata, not verified mechanical compatibility.

Use `board_layout.repair` to inspect or replace local copper on a board
with existing routes. Pass a routing rectangle in `region`, an optional
smaller `edit_region`, and the net names or UUIDs in `editable_nets`.
The first preview lists `repair.proposals` based on exact copper clearance
findings and traces that follow moved pads. Each proposal identifies its
blockers, retained anchors and the copper UUIDs in `branch`.
`repair.unresolved_blockers` identifies copper without an eligible
proposal and reports its net and reason.

```json
{
  "region": {"min":{"x":7,"y":9},"max":{"x":21,"y":17}},
  "editable_nets": ["LINK"]
}
```

The caller can revise the pose, discard the preview or resubmit the
document with the preview's `base_revision` as `repair.expected_revision`
and selected proposal lists as `repair.branches`, for example
`"branches":[["<trace UUID>","<via UUID>","<trace UUID>"]]`. A caller may
also specify its own exact lists. Each list must be a simple branch
between two retained anchors. List every incident trace when removing a
via. The request accepts up to eight disjoint branches with 1–16 objects
each. The builtin router reconnects those anchors using the final pad
positions and uses the saved rules. Optional `repair.route` accepts the
builtin settings for explicit copper continuation, with nets inferred
from the branches. Use the design preview budget and cancellation for the
whole operation.

The routed preview reports removed and added copper under `repair`.
Unlisted routing copper on the staged board is preserved, including any
pad endpoint changes already required by the proposed placement.
Full board checks reject failed branches, new errors, new connectivity
gaps, courtyard conflicts and hard rule violations. Repairs run only when
an existing device changes pose. Replaying an applied pose skips the
already completed copper replacement.

Use `design_apply` with the preview ID. The exact patch is tied to the
reviewed revision and goes into one undo entry. After save and reopen, an
identical document at its desired state gives an empty diff.

### Schematic requirements

`requirements_get` returns the current `document` and `revision`.
`requirements_set` takes the full replacement document and the
`expected_revision` from that read. An empty `requirements` array clears it.
Repeating an equivalent document in any list order adds no undo entry. A
change is one undo step and takes effect for previews immediately. Save the
project to persist it. The version 1 document has a `requirements` array with
unique `id` strings, a nonempty `source`, `severity` and `check` for each row.

| `check.kind` | Fields | Measurement |
| --- | --- | --- |
| `symbol_position` | `symbol: {schematic, symbol}`, `position: {x, y}` | Exact symbol origin in mm on the sheet |
| `symbol_orientation` | `symbol: {schematic, symbol}`, `rotation`, `mirrored` | Exact orientation in degrees modulo 360 and mirror state |
| `symbol_region` | `symbol: {schematic, symbol}`, `min` and `max` points | Symbol origin inside the inclusive rectangle in mm |
| `pin_net` | `pin: {component, signal}`, `net` | Net UUID, or explicit `null` for an unconnected signal |

Use `schematic_get` for sheet and symbol instance UUIDs, `component_get` for
component instance and library signal UUIDs, and `net_list` for net UUIDs.
These references survive designator and net renames. `requirements_check`
evaluates the current project. `design_preview` evaluates the proposed project
and includes the same report under `requirements` when rules are present.
Each report identifies its project UUID and artifact, with a project revision
or preview ID and base revision. Findings include the target and threshold,
source, severity, and either the measured position/net or a missing reference.

Each finding has `status` of `pass`, `fail` or `unresolved`. A `hard` failure
or unresolved reference appears in `blocking_requirements` and `design_apply`
returns `refused`. `warning` reports the same evidence without blocking. A
requirements edit makes older previews stale. Direct schematic editing and
import can still change the model, with `requirements_check` available for
review. The requirements cover symbol origins and circuit membership, with
ERC, placement geometry and board validation handled by their own tools.

Foilfern saves the document in `project/foilfern-schematic-requirements.json`
using integer nanometers. The native project files keep their usual format.

`library_search` first tries the complete query, then all words. Empty
searches can suggest uninstalled libraries from the last `library_install`
catalog without HTTP. For a device, `library_element.pads` lists logical
pins. A repeated pin has `footprint_pad_uuids` instead of an arbitrary
position. Use `footprints[].pads` for every physical UUID, signal and
geometry. `pad_bbox` and `origin_to_pad_bbox_center` use the default
footprint's copper in local coordinates.

`library_list` (installed libraries), `library_install` (official remote
libraries by name/uuid, downloads + rescans; since API 93 it writes one
line to stderr before and after the downloads, which take minutes for the
large libraries; if a ZIP download fails, e.g.
blocked by a proxy, and the library list entry has a repository URL and
`git` is available, the repository is cloned shallowly at the commit of
the ZIP URL into a temporary directory, `.git` is removed and the result
renamed into place; the result reports `method: zip|git`). Named requests are
settled independently: unknown names do not prevent valid requests from
installing, and failed downloads do not hide successful installations. Results
include ordered `requests`, `failures` and `dependency_failures`; any failure
produces `outcome:partial`, including an all-failed batch. Successful native files
are retained and rescanned. A downloaded library can be listed under `installed`
while its request is partial because a dependency failed; the dependency report
must be checked before using it. A failed list fetch remains a tool error.
Since API 96 a requested library or dependency whose installed copy came from
the same source is reported under `up_to_date` instead of downloaded again.
The sources are kept in `data/cache/library-downloads.json` of the workspace.

`library_element` accepts one `uuid` or 1–64 distinct `uuids`. Use the latter
for an ordered snapshot, e.g. `{"kind":"device","uuids":["<id1>","<id2>"]}`.
Descriptions longer than 400 characters, such as imported attribution
notices, are shortened in the response with `description_truncated` and
`description_chars`; the library files keep them in full and
`full_description: true` returns them.
An omitted `kind` allows mixed element kinds. Each row of `elements` has the
same fields as a single lookup or the requested `uuid` with an `error` object.
Check `found` and `failed`. Any lookup error yields `outcome:partial`. Empty,
ambiguous, malformed or repeated selectors fail the whole call. Limit the
selection when inspecting large footprints interactively.

`part_import` (exactly one of `lcsc` or `mpn`,
`cache: prefer_cache|offline|refresh`, `require_model`)
acquires an exact supplier part into `SupplierParts.lplib` in the workspace's
local libraries. It returns full device/component details (including signal/pad
mapping), an `orderable_part` identity and ready `add_component` arguments, source identity and hashes,
and explicit model availability. Source JSON and STEP snapshots are retained for
offline replay. Unsupported geometry or incomplete mapping fails; an unavailable
or invalid STEP gives a partial result unless `require_model` is true.

EasyEDA stores lands in 10 mil units with three decimals. Since API 94 land
positions, sizes and drills within 0.2 µm of a whole micrometer become that
micrometer, so a 0.5 mm row keeps its pitch and a 0.6 mm slot its width.

EasyEDA Standard polygon pads preserve the supplied contour relative
to the pad origin. A fully contracted pad aperture contributes no paste.
Separate paste polygons remain active. Multi-unit symbols with individual
bounds and disjoint pin numbers become a single drawing with vertically
separated bodies. An identical copy of the root drawing in the unit list
is used once. Duplicate pin numbers, invalid contours and missing package
mappings stop conversion. The source origin is often the center of the
body, which leaves every pin of a connector or IC half a grid step off. The
importer moves the origin of each unit to the pin offset shared by most
pins on each axis, keeping the source origin on a tie. Placed on the page
grid, the symbol then has those pins on it; the drawing itself is not
changed. Pins that still disagree raise a warning with their count.

EasyEDA Standard imports preserve visible single-line `T~L` comments as symbol
graphics. A hidden pin name remains in the electrical data and raises a
warning with the pin number and source name. A nearby label can differ from
that name. Check `mapping[].signal_name` and `pad_name` in the preview against
the manufacturer's pin table, even when the picture looks correct. The
importer never uses drawing text to change a connection. See the [source
format](https://docs.easyeda.com/en/DocumentFormat/2-EasyEDA-Schematic-File-Format/)
and the typography limits in [COMPAT.md](../COMPAT.md).

The returned `add_component` object is executable as `component_add` arguments:
`{"part":"<device UUID>","selected_part":{"mpn":"STM32F103C8T6","manufacturer":"...","attributes":{"LCSC":"C8734"}}}`.
Add only optional instance choices such as `designator`, `schematic` and position.
No design document, raw mutation or additional identity lookup is required.
Omitting `selected_part` selects the device's sole native part automatically.
Multiple candidates remain unselected with a partial result, warning and complete
candidate identities. Explicit selectors must match exactly one native part;
manufacturer and supplier attributes disambiguate identical MPNs. No-match or
ambiguous explicit selection rolls back the entire addition. `component_update`
accepts the same selector to choose a part on an existing instance. Native part
attributes/types/units are cloned without reconstruction; library data is not edited.
Import replay preserves native edits and reports them. If the requested supplier
ID has no unique preserved native part, `add_component` is null and the result
requires review rather than guessing an identity.
STEP acceptance does not imply verified footprint/model alignment. Existing native
elements, including manual edits, are retained on repeat; changed source/model
snapshots cause a conflict rather than an overwrite. Downloads and CAD conversion
run outside the session lock; installation rechecks the workspace and writes the
four elements and (when needed) containing library in one filesystem transaction.
MPN resolution uses the tscircuit JLC index, retains its source snapshot, refuses
fuzzy/ambiguous/possibly truncated results, and independently checks the MPN in
the authoritative CAD source. Candidate LCSC IDs are reported on ambiguity.
Since API 96 a part missing from that index is looked up in the product search
of EasyEDA as well. Several makers often sell one part number: candidates name
`manufacturer` and stock, and the argument `manufacturer` (also in rows of
`parts_acquire`) selects one of them.

Since API 96 the import checks whether the 3D model stands on the pads. The
supplier's position stays while every pad has a lead or the body above it.
Otherwise three other readings are tried: the center of the model at that
position, and the origin or the center of the model at the footprint origin. If
one of them covers more pads, the model moves there and a warning gives both
counts. Rotation and height never change. `model.placement` reports `pads`,
`pads_with_model` and `moved_from_supplier_position`. For a part imported
earlier it holds the `library_edit_preview` arguments which correct it. This
finds models beside their pads. It does not prove the right orientation or
size, so `model.alignment_verified` stays false.
`dry_run:true` converts and returns symbol/footprint PNGs and mappings without
installing native elements; verified cache snapshots are retained. Its `install`
object is a ready `part_import` request using offline snapshots and
`expected_source_sha256` plus, when available, `expected_model_sha256`. Changed
hashes fail before installation; a model hash implies mandatory validated STEP.
The images are 2D geometry reviews; `model.alignment_verified` remains false.

`library_rescan`, `library_import` (EAGLE `*.lbr` or KiCad libraries
into a local workspace library or a library directory, like upstream's
import wizards: `dry_run` lists the elements with selection and
"already imported" state, `elements` selects some with their
dependencies, options name prefix, "EAGLE/KiCad Import" categories and
additional categories; rescans the index; implementation in
`foilfern-import`). `project_create` imports an EAGLE project with
`eagle_schematic`/`eagle_board` (upstream new project wizard with EAGLE
import; a delegating host gets both paths in `ProjectCreateRequest`).

#### Reuse devices embedded in a native project

Open the source project and a workspace, then call `library_import` once.

```json
{"format":"librepcb","source":"project","elements":["Test Pad","Resistor 1608 (0603)"],"dry_run":true}
```

Omit `elements` to select every embedded device. Selectors match an exact
device UUID, default name or MPN. Ambiguous names require a UUID. The input
is the open project's in-memory library, including any unsaved changes.
The output lists up to 500 selected devices with their component and package
UUIDs. Counts cover the entire selection. A dry run does not write or rescan.
Without a workspace a dry run can only inspect embedded dependencies.

Set `dry_run` to false to install missing devices, packages, declared STEP
files, components and all referenced variant symbols into the local
`Project Parts` library. To use an existing local workspace library, pass
its name, UUID or directory as `library`. Category references are preserved.
Project archives do not include category definitions or the original
library's licensing material. Check the original terms before redistribution.
Unrelated files and design data stay in the source project.

The importer compares native content and model bytes for matching UUIDs.
Identical elements are reused wherever already installed. An alternate
symbol missing from the project must exist in the workspace with the exact
UUID and pin set. Such dependencies are listed under `workspace_symbols`.
Unresolved dependencies, different content for a known UUID and occupied
unindexed targets block the entire transfer. New elements are saved together
and trigger a single index refresh. A scan failure after saving reports
`partial`. A repeat that finds everything installed skips both writing and
scanning. The source project keeps its own copies. Open a new project to
use or inspect the installed versions without project shadowing.

For automatic official KiCad acquisition, call `library_import` with
`format:"kicad", source:"official:Interface_USB:CH340G"`. `official_release`
defaults to the tested 10.0.8 release, resolved independently to exact commits
for symbols, footprints and models. The acquisition supports split symbol files
and older aggregate files, fetches the selected symbol's parent and exact default
footprint, and validates available STEP geometry. `official_footprint` selects an
explicit `Library:Footprint`; `source_cache` accepts prefer_cache/offline/refresh.
Source bytes, hashes and original license documents are retained. A native
"KiCad Imports" collection is created by default only for actual imports; dry
runs create no native library. Results include `official_source` provenance and
installed device details, with `add_component` when exactly one device resolves.
Missing/invalid optional models are reported explicitly as partial. The existing
native importer preserves already imported elements: refreshing source caches is
not a native update operation. Cyclic/deeper-than-one-level inheritance is refused;
the existing importer remains the format compatibility boundary. No 3D alignment
or datasheet correctness is inferred from successful acquisition.

Circuit & schematic:
`component_add` (component or device uuid, optional designator/value,
symbol variant UUID from `library_element`, schematic page, position,
rotation, mirror; places every gate, stacked
automatically if no position), `component_remove`, `component_update`
(designator, value, attributes, assembly options), `component_list`,
`component_get` (signals with nets, symbols and pin positions, placed
devices and the `selected_device` UUID used for default placement),
`symbol_move`, `connect` (net name + list of pins; creates/merges nets,
draws wires or net labels on the schematic), `disconnect` (pins),
`net_rename`, `net_list` (nets with pins and pads), `netlist`,
`schematic_add`, `schematic_list`, `schematic_get` (all items with
coordinates), `net_class_set`, `schematic_compose` (draw a page from its
circuit in titled blocks), `schematic_tidy` (re-arrange a page by
connectivity and redraw its nets), `schematic_note_edit` (add, change and
remove page notes, named by UUID or exact text).

`component_list` returns the usual compact records by default.
`{"components":["R1","U3"],"include_details":true}` reads the same records as
two `component_get` calls from one snapshot in natural designator order.
The filter accepts designators and component UUIDs. Unknown or repeated
identities fail the request, including aliases for one instance. Omit
`components` for the whole circuit or pass `[]` for no results. Detailed
records include symbol pins, populated devices and their physical pad
geometry, so keep the compact default when only listing the inventory.

`connect` and `disconnect` accept component signal names or UUIDs and
physical package pad names such as `U1.21`. Signal references take
precedence. Before board placement, physical lookup uses the first
assembly option, matching default `device_place`. The selected device
and package are read from the project library or the open workspace.
Use `library_element` with the `selected_device` UUID to see its pad map.

Board:
`board_add`, `board_get` (outline, devices with pads and positions,
traces, vias, planes, unrouted air wires), `board_set_outline` (rectangle
with optional corner radius, or polygon), `device_place` (designator,
position, rotation, side, optional device/footprint choice and `include_pads`),
`trace_add` (net or pads, layer, width, list of points; endpoints snap to
a unique pad, via or junction at the exact coordinates on the selected
layer, with resolved `from_anchor` and `to_anchor` on each segment; an end on the
middle of another trace of the net splits that trace there, since API 102), `trace_update` (batch width
changes by trace UUIDs or net names, preserving UUIDs and connected geometry,
with before/after DRC evidence), `via_add`, `trace_remove`,
`plane_add` (net, layer, outline or whole board, clearance, connect style),
`keepout_add` and `keepout_remove` (API 102; areas without copper, pours, mask
openings or parts, as circles `around` parts or a `center`, or as an `outline`),
`design_rules_get`, `design_rules_preview`, `design_rules_set`, `planes_rebuild`, `autoroute` (built-in router for
simple boards, see below), `unrouted` (air wires).

`device_place` returns full pad geometry by default. With `include_pads: false`
it returns the placed device's identity and placement, with the usual revision,
warnings and journal summary. The compact response omits the `pads` field and
skips resolving pad geometry. Use `component_get` for a read-only view of a
component's placements and pads, or `board_get` for board-wide detail.

Checks and outputs:
`erc_run`, `drc_run`, `export_fabrication` (Gerber + Excellon),
`export_bom`, `export_pick_place`, `export_netlist`, `jobs_list`,
`jobs_run`, `render` (PNG of a schematic page or a board side, as MCP image
content; the target defaults to the board when `board`, `side` or `copper_layer` is
given).

`export_bom` defaults to the first board, including its device package and part
information. Projects without boards fall back to a generic schematic BOM.
Use `schematic_only: true` explicitly for a generic BOM in a project with boards;
it cannot be combined with `board`. The response identifies the selected board
UUID (or null for the generic BOM).

`erc_run` and design-preview ERC findings include an `objects` array with typed,
stable object references. Pin/signal subjects include the component UUID and
designator, signal UUID/name, net UUID/name, and matching placed board pads with
board/component/pad IDs and pad names. Symbol-pin subjects also include schematic,
symbol and pin IDs, the native pin name and the displayed name (which may be
intentionally empty). When a connected pin's label is hidden, the readable
`message` uses the component signal name; `canonical_message` preserves the
upstream title in that case. Native ERC messages and approval nodes are unchanged.

`erc_run` reports `coverage.scope:"native_structural_erc"`: native connectivity,
required signal flags, forced names, gate placement and visible wiring checks.
`pin_role_compatibility_checked`, `power_sources_checked` and `datasheet_verified`
are false: those electrical/datasheet checks are not implemented by native ERC.
Required connections are checked from native flags only. Zero findings are not
proof of electrical correctness.

KiCad and EasyEDA imports retain per-pin source types in the component's optional
`foilfern-electrical.json` sidecar. It is copied with the library element into the
project and retained by native save/reopen. `component_get`, library component
details and the component returned by `part_import` include `electrical_metadata`;
each signal with source evidence includes `source_pins` (original type/name/number,
native signal/gate/pin IDs, imported native role and mapping fidelity). An explicitly
passive source is distinct from an unspecified type that falls back to native
passive. Neither electrical type nor pin name implies a mandatory connection.
`source_required_connections:"not_provided"` identifies that absent source intent.

Metadata summaries distinguish `native`, `recorded`, `missing`, `invalid` and
`modified` evidence. Source pin mappings, native roles and evidence coverage are
checked against the current component; manual library edits are preserved.
Recognized older imports without the sidecar are reported as missing, not silently
rewritten. Corrupt/unsupported sidecars are explicit gaps and do not prevent
structural checks. Ordinary authored native passive components are not classified
as unknown imports.

`coverage.import_metadata` reports instantiated imported components and their
evidence summaries. `coverage.has_metadata_gaps:true` makes `erc_run` return
`partial` plus a notice, even when native finding counts are zero. The notice is
not a native ERC finding and cannot disappear through native approval cleanup.
Since API 90 a second warning states the native counts, says the outcome is
partial only because of coverage, and names the components with gaps, listing
two-signal all-passive parts separately as usually harmless.
Since API 92 `erc_run` and `design_review.erc` also report `clean` (no
unapproved errors or warnings) and `partial_reason` (`metadata_coverage`
or `null`), so automation can tell a clean structural ERC from a partial
outcome. `design_review.partial_reasons` lists `layout_checks` and
`erc_metadata_coverage` when they make the review partial.
`design_preview.erc.coverage` reports before/after evidence and warns about gaps;
this does not block a valid edit or claim extra electrical checks. Acquisition
previews/import/addition responses also expose the evidence and its limitations.

Full DRC still rebuilds planes and air wires. Air-wire publication compares exact
anchor IDs and integer coordinates per net; only changed results advance the
journal. Rechecking an unchanged board preserves revision and clean state after
any necessary initial derived updates or obsolete-approval cleanup. Actual edits
and changed derived results still invalidate revision-bound work.

`drc_run` includes an `objects` array on each finding. Copper-pair clearance
findings identify both objects. Graphic width and silkscreen clearance
findings identify the affected polygon, circle or stroke text. Footprint
graphics include `device_uuid` to identify the placed instance.

Since API 91 every `drc_run` and `erc_run` message carries `approval`, the
native approval node as one line of text (the form LibrePCB stores). Pass
1-64 of these strings to `drc_approve` (optional `board`) or `erc_approve`
to approve reviewed findings, or with `approved:false` to remove the
approval, in one undo step. The check runs again first; each string must
match a current message (whitespace is not significant), otherwise nothing
changes. Repeating a request is a no-op. Approvals are saved with the board
or project, LibrePCB reads them, and approvals of messages that later
disappear are dropped by the next check. Approve only findings that were
reviewed, such as silkscreen widths inside a library footprint.

Escape hatch: `mutation_apply` (core `Mutation` JSON, full validation, one
undo group), `mutation_schema`. Such edits replace whole objects.
`UpdateDevice` without `lib_model` is refused, since it would take the 3D model
of the part away. `"lib_model": null` does that on purpose.

### Assembly artwork review

Board previews resolve pending plane fills and their air wires on a
detached board. `render` can therefore show the same connections as
`board_get` immediately after opening a project or editing copper,
without changing the project revision. `planes_rebuild` also refreshes
the affected air wires in the session.

`board_assembly_review` (API 82) is read-only. Pass `board` and an optional
`expected_revision`, or a retained routing `candidate` to replay on a
detached snapshot. A candidate implies its own board. Stale, discarded or
foreign candidates cannot be measured. No native rule messages or approvals
change. The review does not gate apply.

- `summary.land_vias`, `mask_vias` and `paste_vias` count distinct via drills
  that intersect nominal lands, other mask openings or stencil apertures on
  either drilled face. Only positive-area intersections count. A mask edge
  can touch the drill area without covering its center. `mask_center_vias`
  counts center coverage. `own_mask_openings` counts vias with their own
  aperture separately. Buried drills have no surface. Invalid spans make
  the report incomplete.
- `legend_clips` identifies printed artwork and the openings that remove ink
  in the negative pass of the Gerber legend plot. The review follows the
  configured legend layers and includes placed footprint circles, polygons
  and instance text. It cannot infer whether a circle marks polarity.
  Bounds and overlap area are per pair. Shared area may occur in multiple
  pairs. Arc tolerance is 0.0005 mm. Paste and mask geometry describe
  intended apertures independently of output job switches.
- Candidate reports include `before` and counts of added and removed via
  and legend object IDs in `changes`. New or changed drill contacts and newly
  clipped pairs sort first. `new_or_changed` compares side, source IDs and
  contact flags. `introduced` compares legend and opening IDs on that layer.
  Incomplete comparisons omit deltas. Contact counts alone cannot determine
  whether assembly requires filled or capped vias.
- `models` (API 96) checks the 3D models of all mounted parts. `missing` lists
  parts without one, which 3D views and STEP exports show as bare pads.
  `off_pads` lists models which leave pads free, with `pads`,
  `pads_with_model` and, where a better position is known, the
  `library_edit_preview` arguments which correct library and project.
  `turned` (API 101) lists models whose leads stand beside the pads and would
  stand on them after a quarter or half turn, with the same kind of
  correction. A body above the pads can hide this from `off_pads`. Square
  chips and bodies without leads look right in more than one direction.
  `sunk` (API 101) lists models of parts without pins which reach into the
  board, with their `depth_mm`. Suppliers draw many chip parts around the
  center of their body. An import raises them and reports `raised_mm`.
  `unreadable` lists files the STEP reader refuses. Test points and bare
  copper are not counted. `unmarked` (API 97) names chips without the
  attribute `MARKING`. It is a hint and no warning, only the look of 3D views
  depends on it. `component_update {"component":"U1","attributes":{"MARKING":"STM32F|042K6T6"}}`
  sets it, with `|` between lines and `_512_` for an underlined one. An
  attribute of the selected part takes precedence. Take the text from the
  datasheet: small packages have a code instead of the name, `UL26` is a
  USBLC6-2SC6. Resistors can have one as well, but the rules differ by size,
  tolerance and maker. Uni-Royal prints nothing on 0402 and smaller, `01C` on
  a 10 kΩ 0603 of 1 % and `_512_` on one of 5.1 kΩ, which is not in the E96
  series. Ceramic capacitors have no marking. `export_bom` lists it with
  `additional_attributes` `["MARKING"]`, which helps to check an assembled
  board.
- `offset` and `limit` (1–200, default 32) page each list independently.
  Each list has a count, items and a nullable next offset. The review caps
  stored contacts and legend pairs at 4096 each. Truncation makes the
  report partial and the counts lower bounds.

`board_get` includes standalone land geometry in `standalone_pads`, with
absolute positions, pad and segment UUIDs, net and lock state. It returns
null for that inventory when `include_pads` is false. `bare_holes` (API 102)
lists the holes without plating of each device, such as those for the pegs of a
connector, with `diameter` and absolute `points`, two or more for a slot. Use the
[independent plot check](gerber-check.md) for a second connectivity check
on a supported saved board.

### Board manufacturing profile

`design_rules_get` reads the selected board and returns its UUID, revision,
and the editable `profile`. The profile covers native board design defaults,
DRC settings and selected board thickness, copper layers, solder resist
and silkscreen. Manufacturer source records and opaque native DRC options
are reported alongside the profile and carried through edits. Board size,
permitted thicknesses, layer count and colors describe manufacturing
capabilities stored in the native profile. The DRC preview reports checks
implemented by native board DRC.

`default_via` (API 88) in the read and apply results reports the via that
builtin routing creates without an explicit size: the `drill`, the
`via_annular_ring_diameter` from the design rules, the `min_diameter` of
the drill plus twice `min_annular_ring`, and the resulting `diameter`.
A requested `via_size` below `min_diameter` is raised to it.

The read and apply results also contain `pad_escape`. A preview returns
`pad_escape.before` and `pad_escape.after`. This diagnostic uses nominal
distances in integer nanometers, independently of native DRC, its curve
tolerances, and route search. It has no effect on approvals or edits.

- A checked ring is a connected, round SMT land with eight equally sized
  round neighbors in a square grid on the same side of one footprint.
  The grid axes must align with the board axes, its pitch must exceed
  the copper diameter, and none of the neighbors may be on the center
  net. An unassigned neighbor still counts as copper. Coincident round
  lands are ambiguous. `skipped_devices` counts unresolved footprints.
- `findings` lists up to 64 constrained centers with their nets, positions
  and geometry. `neighbors` and `clearances_mm` start at positive X and run
  counterclockwise in board coordinates. The clearance at each neighbor
  is the maximum required by the board, the two net classes and the
  neighbor's own copper clearance. Width and drill use the stricter
  board or source net class minimum.
- `best_trace_margin_mm` is the largest of the eight gaps after subtracting
  both neighboring clearances and one minimum trace width from the gap
  between copper edges. A negative result closes every exit through this
  ring. Zero leaves only a nominal tangent path at the tightest point.
  The entire report counts `trace_blocked` and `zero_trace_margin` even
  when `truncated` is true.
- Every point inside this square is within one pitch of a neighbor.
  `via_diameter_margin_upper_bound_mm` equals twice the pitch minus the
  pad diameter, twice the smallest clearance and the minimum via diameter
  (drill plus twice the minimum annular ring). A negative value excludes
  even an in-pad center under those rules. The count of blocked traces
  with this additional restriction is `trace_blocked_and_via_center_excluded`.

The separate `mask_to_trace` summary covers rings where all eight neighbors
have positive round stop mask openings and the board uses solder resist.
For a minimum-width trace passing between adjacent openings, the largest
possible distance to the closer opening is half of the remaining space
after subtracting both opening radii and the trace width from the pitch.
The largest value across the eight gaps is a per-ring upper bound. Copper
constraints can only reduce the space. The calculation uses the pad's
manual offset or the board's automatic expansion.

Compare the fabricator's opening-to-trace requirement with
`mask_to_trace.tightest_upper_bound_mm`, the minimum of those bounds across
all evaluated rings, including centers with positive copper margins.
A negative value means overlap even in the best gap. The value is `null`
when `mask_to_trace.checked_rings` is zero. `pads_at_limit` names up to 64
centers at this bound and `rings_at_limit` counts all ties. Each copper
finding also includes that center's `mask_to_trace_upper_bound_mm` or
`null` if unavailable. This check covers openings generated by the pads.
Review additional mask artwork, process allowances and vias separately.

A nonnegative bound cannot establish a legal drill location or a route.
Other patterns, existing copper, paste, process tolerances, drill
keepouts and the need for an external connection require separate checks.

`design_rules_preview` and `design_rules_set` accept the same flat patch.
For example, for a process that supports the following limits, pass
`{"min_silkscreen_width":0.12,"min_pth_slot_width":0.6}`.
The preview compares full-board DRC before and after on a snapshot and
returns `profile_changes`, the resulting `profile`, and introduced and
resolved counts by finding kind. Check `drc.complete` before relying on
the delta. Preview leaves the project revision, undo history and approved
findings untouched.

An optional `{"profile":"jlcpcb_2layer_standard"}` patch selects a subset
of [JLCPCB two-layer FR-4 limits](https://jlcpcb.com/capabilities/Capabilities?type=1)
for 1 oz copper. It sets 0.10 mm trace and gap, 0.20 mm plated drill
(preferred), 0.50/1.00 mm plated/non-plated slots, and 0.15 mm silkscreen
strokes with 1 mm text. Explicit fields override these values. The response
lists short or non-straight plated slots under `applied_profile.slot_review`
using the [finished length requirement](https://jlcpcb.com/help/article/instructions-for-ordering).
Review the remaining settings separately, including drill spacing, pad
annular rings and edge clearance. Only the numeric rules persist.

Call `design_rules_set` with the same patch, the preview's `board` UUID
and `expected_revision` set to its `base_revision`. Changes form a single
undo step. Omitted fields are preserved. For profile reuse, pass the
`profile` returned by `design_rules_get` as the patch for another board.
Use `project_save` to persist the values in native board files.

Lengths are in mm. For bounded mask, paste and annular-ring ratios, use
`{ratio_ppm,min_mm,max_mm}` (250000 is 25%). For board dimensions use
`{width,height}`. Layer arrays take native layer IDs such as `top_legend`.
`solder_resist:"none"` selects exposed copper. In allowed color lists
`"none"` permits an absent coating or legend. Empty capability lists
leave the corresponding choice unrestricted.

### Read-only trace path measurements

`trace_path_measure` accepts `from`, `to`, optional `board` and
`expected_revision`. Endpoints are `"OLED1.28"` style pad addresses or
`{"component":"<instance UUID>","pad":"<footprint pad UUID>"}`. Pad UUID,
package pad name and component signal name are tried in that order; an
ambiguous signal/name refuses instead of selecting an arbitrary physical pad.
Both resolved pads must have the same assigned net.

The response pins `project`, `board` and `base_revision`, resolves both endpoint
identities, and reports `direct_mm`. A measured shortest explicit path includes
`length_mm`, layers, ordered trace IDs/segment IDs/widths/lengths and unique
segment-scoped via anchors. `layer_changes` counts transitions between
consecutive trace layers. A via touched only on one layer is a via anchor
without a layer change. Lengths follow trace centerlines between anchors,
including pad centers; via barrel length is excluded. Footprint pads are keyed
by component instance and pad, local anchors by segment and layer. Only valid
via/pad copper joins layers; a junction is not an implicit via.

With `suggest_via_reduction: true`, measured paths also return
`via_reduction` proposals. Each is a pair of transitions with uniform-width
leads on the same outer layer and no explicit branches at the two vias or
interior junctions. It includes the fixed outer anchors and a revision-bound
`region_request` for `routing_region_prepare`, with exact rip-up UUIDs.
The request is a trial; inspect its connectivity, DRC and path measurements
before selecting a candidate.

A missing explicit path returns partial `status: "not_measured"`, null
`length_mm` and a reason. Plane copper and unanchored copper overlaps are not
measured or inferred. `same_net_plane_present` is a hint about board contents,
not evidence that a particular plane connects these endpoints. A measured
trace path may coexist with a shorter unmeasured plane path. These measurements
do not replace rebuilt-plane connectivity or DRC. No model, derived plane,
revision, history or file is changed. The algorithm lives in core and reuses
its existing petgraph dependency; no new dependency or native format is added.

## Routing

An agent cannot route by coordinates reliably. Two paths, both behind
`autoroute`:

1. Built-in grid router: the pure algorithm in `foilfern-autoroute` (A* on
   a per-layer grid with via cost, exact clearance checks, rip-up and
   reroute, air wires routed shortest first) and the editor command
   `commands::Autoroute`, which extracts the problem from the board (DRC
   data: pads, copper, holes, keepouts, DRC settings and design rules),
   routes only unrouted air wires (optionally of selected nets and layers)
   and applies ordinary traces/vias through `AddTrace`/`AddVia` in one undo
   group. Enough for 2-layer boards with a few dozen nets.
   `autoroute` backend `builtin`, used by `auto` when FreeRouting is not
   installed or a nets/layers filter is given.
2. FreeRouting through Specctra DSN export / SES import
   (`foilfern_editor::FreeroutingRouter`: export with a manifest, run the
   jar headless as a subprocess with a timeout, strict session import as
   one undo group). For MCP, export under the read lock, run FreeRouting
   without lock and import under the write lock; the manifest rejects the
   session if the project changed meanwhile. `autoroute` backend
   `freerouting`; `auto` (default) uses it when `FreeroutingConfig::detect()`
   finds it and falls back to `builtin` if it fails. `specctra_export` /
   `specctra_import` expose the files for other routers.

## Agent-oriented editor commands

Logic an agent needs beyond upstream's interactive editing lives in the
editor crate (`commands::wiring`, `commands::placement`), usable by a UI
too:

- `ConnectNet` (tool `connect`): connects component signals to one net
  (forced net names of supply symbols win, other nets are merged; supply
  symbols whose signal is unconnected and whose forced net name equals the
  net name are attached too and reported) and draws a readable schematic:
  unwired supply symbols are moved in front of the nearest pin, pins on a
  page are joined by a minimum spanning tree of wires (up to 25.4 mm, one
  corner, only routes which do not cross symbol bodies or texts, pins,
  junctions, or run along or across other wires), all other pins get a
  stub wire carrying a net label (upstream draws the label text along its
  wire, so the stub is as long as the estimated label text: 0.9 mm per
  character); the stub goes straight out or jogs sideways, whichever first
  keeps the label rectangle and the wire clear of symbols with their texts,
  other labels, wires and pins; a net with several segments gets a label
  on each segment (supply symbols count as label).
- `DisconnectSignals` (tool `disconnect`): removes the wires at the pins;
  the other ends of direct wires keep their net through a stub with label.
- `AutoPlaceSymbols` (`component_add` without position, `symbol_move`
  with `auto`): first free place in rows of about 200 mm (2.54 mm grid)
  without overlapping symbols (with their texts), wires or labels; every
  symbol keeps 12.7 mm of room in the direction of each pin for a stub
  with a net label, so labels of neighbors do not collide.
- `TidySchematic` (tool `schematic_tidy`): removes the wiring of a page
  (nets, net classes and boards stay), places the symbols again by
  connectivity (greedy: the most connected symbol first, then the symbol
  most strongly connected to the placed ones at the free grid position
  minimizing the weighted pin distance to its nets, keeping the pin room;
  net weights 1/(n-1), supply nets less) and draws all nets again with
  `ConnectNet` (shortest nets first, direct wires up to 38.1 mm); supply
  symbols end up next to a pin of their net. Deterministic.
- `ComposeSchematic` (tool `schematic_compose`, API 94): replaces the
  drawing of a page, keeping circuit, nets and boards. Nets are rails (by
  name or `rails`), grounds or signals. Two-terminal parts are drawn on
  lanes, horizontal wires from a pin of a larger part with pull-ups above,
  loads below and series parts inline. Lanes are stacked in pin order and
  joined by nested bends, so they never cross; a lane that needs a bend
  over 22.86 mm is drawn apart and joined by its label, together with its
  equals. A transistor whose lower pin meets the upper pin of another one, or
  of a shunt, stands above it on one wire, and what else is on that net
  branches off to the right. Neighboring lanes hanging to one side keep the
  pin pitch. Rail
  capacitors form a bank with common rails, or stay at the pins of a part
  with up to eight pins. Tiles are packed per block, and blocks in rows of
  columns in the proportions of the sheet frame. `arrange_pins` moves the
  pins of plain rectangular symbols used by one component (rails on top,
  grounds at the bottom, buses together) in the project's copy of the
  symbol; connectors with numbered contacts keep their order, and a symbol
  with a connected pin whose name is hidden is left alone, since only the
  place tells such pins apart. Crystals take
  their load capacitors before the part they clock. Last, text which still
  touches in the rendered page is moved like in `schematic_tidy`; what
  cannot be solved stays for the review. Pages with buses are rejected. Without "LibrePCB Base" supplies become labels with a
  warning. Deterministic.

## Resources

Read `librepcb://guides/board-design` for the workflow and
`librepcb://examples/esp32-c3-devboard` for a complete JSON input to
`design_preview`. The acceptance test reads and applies the same resource.

The stdio suite also selects single- and multi-gate symbol variants from
the upstream populated-library fixture, moves an individual gate with undo,
connects components across two pages, routes a four-layer board and exports
all four copper layers. A save/open round trip preserves the selected variant
and board settings. When `LIBREPCB_CLI` is available, upstream opens, checks
and exports the generated project as well. This scenario does not need
separately installed official libraries; its internal copper layers remain
unused by the simple routed circuit.

The editor routing regression suite checks the geometry actually represented
by each generated via, including automatic/explicit dimensions, net-class
inheritance and DRC clamping. In particular, a 0.3 mm drill with a 0.6 mm
outer diameter must not turn into the invalid combination of automatic
drill and explicit size. A forced layer transition exercises application,
undo/redo, full DRC and upstream CLI acceptance.

Routing tools and SES import share an editor-level before/after assessment
of the applied model: full DRC, actual air wires and circuit signal
assignments. The response includes bounded new-error evidence and never
calls a regressing or unchecked result complete just because air wires
reached zero. See [routing reliability](mcp-routing-reliability.md) for
the contract, reproducible cases and current priorities.

The stroke fonts new projects get (`resources/fontobene/*.bene`, like
upstream's `Project::create()` copies them from `share/librepcb`) and the
default font for rendering come from `foilfern_scene::resources`: a
resources directory on disk (`LIBREPCB_SHARE`, else `../share/librepcb`
next to the executable) wins; otherwise the fonts embedded into the
binary at build time from `$LIBREPCB_UPSTREAM_DIR/share/librepcb/fontobene`
(nothing is copied into this repository) are used, so an installed
`foilfern-mcp` works on machines without the upstream checkout.

## Tests

- Unit tests per tool adapter on an in-memory session.
- End-to-end test over stdio (rmcp client): create workspace, install/scan a
  test library, create a project, add components, connect nets, place
  devices, set outline, autoroute, add a ground plane, run ERC/DRC, export,
  save, and open the result with the official `librepcb-cli` (ERC/DRC
  clean, Gerber export works).
- The `stdio_esp32_c3_schematic_acceptance` replay uses the published
  [dev-board document](examples/esp32-c3-devboard.json) from an empty project.
  Set `LIBREPCB_TEST_LIBRARIES_DIR` to the directory containing the four
  listed `.lplib` libraries and `LIBREPCB_CLI` to the official CLI for the
  upstream ERC check, then run
  `cargo test -p foilfern-mcp --test mcp stdio_esp32_c3_schematic_acceptance`.

### Reviewed builtin routing

#### Saved board requirements

`board_requirements_get` returns the version 1 `document` and current
`revision`. Pass the full replacement `document` and that
`expected_revision` to `board_requirements_set`. Each rule has a unique
`id`, a nonempty engineering `source`, `severity` (`hard` or
`warning`), a `board` and a `check`. Rewriting an equivalent document
is a no-op. An empty list clears the asset. Save the project to persist it.
The edit is undoable and invalidates earlier candidates.

| `check.kind` | Fields |
| --- | --- |
| `device_region` | `component`, inclusive board-mm `min` and `max` for the footprint origin. Equal corners fix the position. |
| `pad_distance` | `from`, `to`, `max_distance_mm` for straight-line distance between physical pad centers. |
| `trace_path` | `from`, `to` and optional `net`, `max_length_mm`, `max_layer_changes`, `layers`. Measures the shortest anchored trace path. |
| `net_routing` | `net`, optional `layers`, `allow_vias`, `priority`. Hard layer sets intersect existing request limits and other saved sets. A hard `allow_vias: false` forbids vias on this net. Priority uses the builtin critical-net tier. |
| `sense_line` | `from`, `to`, optional `taps` and `max_contact_mm` (1.5 by default). The line from `from` may touch other copper of its net only at the pad `to`. Since API 102. |
| `protected_copper` | `object`, the UUID of an existing trace or via. A hard rule excludes it from suggested and authorized removals. Candidate checks compare its native properties and resolved geometry to the source. |

Board, device and net names may be used to author a document. Pads accept
a label such as `C5.1` or an object with `component` and `pad`. Reads
return normalized UUIDs and native copper layer IDs. With an omitted
trace-path net, the pads must resolve to the same assigned net.

`board_requirements_check` reports measurements at the live revision.
Routing validation reports `board_requirements_before` and
`board_requirements_after`. Findings carry the source, normalized check
in native nanometers, and measurements in mm where applicable. A hard failure or missing reference makes a
candidate inapplicable. A trace path that is still unwired is `pending`
so incremental routing can proceed. Removing an existing anchored path
fails its requirement. A pending path still needs closure for board
completion. Warning findings provide evidence and priority remains a
search preference. Trace-path rules measure explicit traces without plane
copper, via barrel length, or unanchored copper contacts.

A `sense_line` is for Kelvin connections on the net of the power copper, such
as the source return of a gate driver. DRC accepts a second contact there, and
the router makes one if it is shorter. The line consists of all traces and vias
from the pad `from` up to the pad `to`, and may serve the pads in `taps` on its
way:

```json
{"id": "sense-w", "source": "Driver datasheet, layout", "severity": "hard",
 "board": "default", "check": {"kind": "sense_line",
  "from": "U1.17", "to": "Q5.4", "taps": ["R67.1"]}}
```

`measured.contacts` lists where the line touches a pour, trace, via or pad which
is not part of it, more than `max_contact_mm` beyond the outline of the last
pad. The limit leaves room for the pour around that pad. The rule is `pending`
as long as the line does not lead to `to` and all `taps`. The vias of
`vias_beside` and `stitching` stay off the line by themselves (API 103). A pour
of the net does not: leave it out there with its outline or `keepout_add`.

The builtin search, staged routing, joint repair and placement comparison
inherit saved rules. Placement and path outcomes are measured on the
candidate instead of rerunning with relaxed constraints. Review and apply
still require explicit copper removal groups. Auto backend selection uses
builtin when saved net-routing rules are present. Explicit Freerouting
search requires a board without those rules, and Specctra import is checked
against the saved rules before commit. The project asset is
`project/foilfern-board-requirements.json` and uses integer nanometers.

#### Routing candidates

`routing_prepare` accepts builtin board/nets/layers and optional dimensions in
mm, plus `expected_revision`. Requested and default trace widths are raised to
the board and applicable net-class minimum widths. Since API 88
`routing.rule_adjustments` lists each board-wide `trace_width`, `via_drill`
or `via_size` raised to a rule minimum, with `requested`, `base_nm`,
`effective_nm`, the DRC `rule` and its `rule_nm`, and each entry adds a
warning in mm that names the `design_rules_set` parameter. Comparison
candidates carry the same list. Net-class values remain per net in
`routing_diagnose`.

Since API 90 every candidate reports `validation.open_connections`, the
nets still open after the final plane fill (up to 20 nets, 8 sampled
connections each with `from_name` and `to_name` such as `U1.4` or `via`),
whether or not they regressed. Comparison rows repeat it as
`open_connections`, and a warning names the first three.

On a two-layer board with pours (API 90), automatic whole-board trials
after one that lost a pour net, or every trial with
`automatic.plane_fanout: true`, first fan out that net's boxed-in SMD
lands: a land with at least two lands of other nets of its footprint
within 1.3 mm gets a lead and via into a fragment of its net's pour on the
other side (`attempts[].initial_plane_taps`). Refill passes of automatic
whole-board trials may also tap the opposite surface pour, not only inner
planes. Both are fixed copper for the search and pass the same checks. For builtin
candidates `routing.remaining_air_wires` is recomputed on the frozen
copper for the requested nets (all nets for a whole-board request);
connections opened only by the fill have reason `plane_refill`. It captures an isolated native snapshot, releases
the host locks, runs builtin search and before/after DRC, and retains the exact
mutation candidate only if its source project session and revision still match.
It does not edit the live board or its revision, dirty state, undo/redo or files.
The builtin grid search starts each ordinary air wire at the smaller terminal
position in X, then Y order. Recreating the same vias and junctions with
fresh UUIDs can reverse the native air wire. This ordering keeps the search
direction stable without changing native air wires or explicit repair branches.
An ordinary air wire identifies two disconnected parts of a net. The search
can start or end at another pad, junction or via joined to either end by
existing traces. This includes doglegs to a via outside a package even if
the nearest pad is on an allowed layer. All candidate attachment sites must
meet the net, layer, clearance and region constraints. A shared net name or
plane contact does not join these search endpoints. Explicit branch repairs
continue to require their two requested anchors.

With `routing_compare` and `{"automatic":{}}`, the first attempt can
adapt to a multilayer placement with crowded rows and a single large
internal ground reference. The detector accepts local pad links and
via escapes. It skips inter-device traces, junctions, selected nets,
explicit layer sets, declared widths, critical nets, pairs, reference
requests and avoidance regions. `automatic.adapt:false` disables inference.

`automatic.inferred` reports the congested rows, reference layers, detected
USB data pairs, optional launch width and length, and the imported KiCad
connection-width threshold. Inference enables internal plane access and
negotiation. A short launch may use 75% of the default width or the
applicable minimum, whichever is larger. The automatic length starts at
five drill diameters. In crowded rows it can extend past a neighboring
finger by the clearance plus the nominal trace radius so the first
full-width segment fits. The 1.5 mm cap and explicit settings still apply.
The usual width and clearance checks remain mandatory.
Recognized USB pairs use the imported class gap when available, otherwise
a track width, subject to clearance. Analytic alignment is tried first.
An inferred pair is a preference. Confirm the saved geometry in
`pair_results`, including any partial or independent solutions.

On an unwired two-layer board, a failed first trial can trigger a
longest-first retry at the original pitch with negotiated displacement.
This requires a board-sized pour and a different net on the other face,
either in a second broad pour or feeding verified thermal contacts. It
uses the existing trial budget. The attempt records `negotiated` and the
effective pitch and costs.

With an enabled KiCad `min_resolved_spokes` of two to four, adaptive
two-layer trials can report `thermal_relief`. The check samples the filled
copper in four directions across the thermal gap of rectangular SMD lands.
It compares previously supported lands without explicit tracks, excluding
ambiguous plane membership. `initially_at_risk` and `unresolved` count
new shortfalls before and after repair. Examples identify the pads and
their input, trial and final counts. Missing connections remain subject to
ordinary connectivity checks.

On a connected board a repair can slide a new straight run along its
parallel 45-degree shoulders, preserving the centerline length, endpoints
and width. Up to four local attempts share the time budget. Each needs
a fresh plane fill, restored support, no new shortfall and full validation.
A remaining shortfall prevents automatic recommendation. Native DRC and
this estimate have different scopes. Use KiCad refill and DRC to check
source-specific thermal rules, including overrides and manual spokes.
`automatic.adapt:false` disables the adaptive retry and relief pass.

When a generated trace is displaced, the router checks whether retained
branches still reach both requested endpoints through earlier copper.
This includes branches ending on pads that were reachable only through
the displaced trace. The entire affected set must respect the same rip-up
budget and critical-net protection. A surviving endpoint cannot be used to
claim a connection through a bridge that no longer exists.

**Negotiated routing (API 83).** `routing_prepare` and
`routing_compare.options` accept `negotiated`. A bare board has no traces,
vias or planes. `routing_prepare` enables negotiation on such a board for
a whole-board request with no order override or with `regional`,
`joint_escapes` or `deferred_repair`.
Automatic comparison enables negotiation on bare boards. It may also
select it on dense multilayer placements or for the two-layer retry above.
Copper of finished nets (one piece reaching every land, such as a printed
antenna with its feed) does not take a board out of the dense placement
path; copper of a partly routed net does.
Use `negotiated: false` to opt out. Explicit comparison
trials and routing subsets keep the earlier manual default. A negotiated
search charges 3 mm per via by default. An explicit `via_cost`, including
zero, wins. This cost does not change via dimensions.

Filled board stop-mask polygons touching copper of one net on that face
keep other nets' new tracks and vias out. Empty openings follow the
first net to use them, including rollback and rip-up. A small search
cost favors a detour over consuming an empty aperture. The windows
provide no connectivity. The guard covers the filled interior. Stroke expansion and
openings already shared by several nets remain outside its scope. Check the saved
board in its original tool as well.

An ordinary launch checks the current board first. In a negotiated attempt
a pad exit crossing movable generated copper can be reconsidered. The
router verifies each intersection exactly, checks dependencies, returns
displaced connections to the front of the queue and treats exhausted and
higher-priority routes as fixed. Same-net pads can approach a via up to
its full annulus plus the grid reserve. The pad's additional clearance,
foreign copper, board and drill rules still apply. Enabling
`congestion_history` also retains the costs of contested tiles during
rejected attempts.

Local repair allows 24 trials per pass, with 12 wire attempts per
neighborhood and 96 overall. Each attempt can include a strict and a
displacement search. Restored connections stay pinned during a trial.
If a displaced branch cannot be restored, another trial can protect its
original copper and seek a different path around it. Up to three such
constraints can accumulate for one target within the same limits.
Failed and cancelled trials restore the copper and the original rip-up
counts. Successful trials must strictly reduce the set of open pairs.

For whole-net connectivity, if A–B and B–C fail, the router can try A–C
without removing copper. One gap to B remains. At most 32 such searches
run per pass. Explicit branch endpoints and regional routing do not grant
this permission. Nonzero `effort.negotiation_trials`,
`effort.negotiation_recoveries` and `effort.island_links` count local
trials, retained repairs and additional links respectively. Inspect the
post-fill result even when every selected request succeeded.

A final strict pass in negotiated mode revisits at most 24 remaining
pairs, in priority order, without displacing any copper. The fast raster
proves most movements clear. Near an inflated obstacle boundary, the
search checks the actual segment including diagonal crossings. A cache
shares each result with the opposite direction and the reverse connectivity
probe. The lifetime is one search on immutable geometry. Nonzero
`effort.edge_checks`, `effort.edge_cache_hits` and `effort.edge_recoveries`
report geometry tests, reuses and connections added in this pass.

Negotiated routing also tests straight exits at both ends of a pad
with a bounding aspect ratio of at least 4. The launch travels at least
half a trace width beyond the end before meeting the grid at 45 degrees.
The normal access points stay available. After the search the router
can straighten the first or last few segments without moving attachment
points, adding a bend or changing a via. It preserves reduced-width
launches and routes tapped by other branches. The final geometry check
includes every edit. `effort.straightened_launches` counts the endpoint
refinements.

The reported copper margin belongs to the conservative grid. At pads
with no interior entry the router can extend a checked lead up to twelve
grid steps beyond the land. A known axis-aligned pad envelope or an
analytic generated segment can prove the exact nominal clearance. Board,
pad and both net-class minima still apply. Via, hole, keepout and edge
checks keep their respective reserves.

Long searches can return `disconnected_grid` before the expansion limit
when a [bounded reverse probe](mcp-routing-reliability.md#early-detection-of-isolated-destinations)
proves that every destination is isolated on the current grid. No option
is needed. The optional `detour_search` distance-field retry is separate.

For a 45° footprint, adjacent rectangular surface pads can use a
separating axis in the footprint frame. Both launches must remain on
their respective sides of the pin centerlines. The default uses the
exact stored spacing. Opt in with `fit_pad_pitch:true` only for known
coordinate round trips. It can recover the end-to-end pitch of a row
of at least four pads when it divides exactly in nanometers, no center
deviates by more than 1 nm, and the affected intervals differ by at
most 1 nm. The candidate reports `routing.fitted_pad_spacings`. Check
the original dimensions before accepting. Pad positions and trace
widths stay unchanged. DRC checks the full board at the original positions.

With both `pad_escape` and `detour_search` enabled, a lower tier treats
generated critical routes as fixed obstacles during rip-up search. On
multilayer boards one blocked signal may trigger an isolated path probe
against the original board. At most the two vias nearest the pad ends of
that path can be held clear while the critical tier runs again. The probe
adds no actual copper. The router releases the sites before the ordinary
tier, keeps the original order and accepts a retry only when the set of
unresolved requests and terminal pairs strictly shrinks. The subsequent
plane, connectivity and DRC checks still decide whether the patch can be
applied. Nonzero `effort.exit_probes`, `exit_retries` and `exit_recoveries`
count probes, extra passes and accepted search results respectively.

If a package has two distinct SMT pins on one signal, the builtin
router first checks a straight or one-bend link on their common layer.
Legal links take priority within their existing priority tier. Blocked
links retain ordinary search. `effort.package_links` counts these direct
connections including repeated work during rerouting.

The builtin router connects coincident same-net round-rect SMT pads
before grid routing, including shared surface contacts on alternate
footprints. On one footprint an SMT pad may also touch a plated pad. A
plated pad needs a single centered circular hole and the SMT copper must
extend beyond the drill. It uses the shared outer copper layer and a
native trace between the two pad UUIDs when the trace width fits within both
pads. The saved trace preserves connectivity in LibrePCB. `trace_add` accepts
the same connection when given both pad anchors. It also accepts a centered
via and an SMT pad in either order on the same net. The layer must meet
both anchors. The trace width must fit the round-rect pad and the effective
via diameter. A native zero-length trace records the two distinct anchors.
Alternate footprints with identical centers, plated drill and inscribed
land diameter can share one hole on the same net. The topology link keeps
both footprints, holes and all physical clearance findings visible.
The optional nonnegative `via_cost` expresses the cost of a layer change
in equivalent millimeters of trace, with a default of 2 mm. The same
preference is available in comparisons, regional routing and post-edit
continuation, and is shown in the rule provenance from `routing_diagnose`.

Select `longest_first`, `shortest_first`, `constrained_first`, `regional`,
`joint_escapes` or `deferred_repair` with `routing_prepare.order`. Omit it for automatic selection.
For `routing_compare`, use the top-level `automatic`, `orders` or `trials`
and omit `options.order`.

`pair_preferences` on `routing_prepare` or `routing_compare.options`
can request joint routing, for example
`[{"nets":["USB_DP","USB_DM"],"gap":0.20}]`. Both net names or UUIDs
must be selected, each at most once. The gap in mm applies to the
parallel trunk between the launches. Normal clearances still apply
at the pads. Use the same priority tier for both nets.

The router tries equal-width pairs in the supplied order. On fresh
multi-pad chains such as USB with an ESD package it can also pair the
longest connection on each lane when both spans stand out and their
ends align. The remaining straps use ordinary routing. This reports
`section.ends_nm` (two pad centers per net) and `section.geometry`.
A section never populates `coupled` or satisfies a whole-pair target.
Forks, ambiguous spans and existing trace networks fall back to ordinary
routing. The KiCad replay verifies section lengths by walking the saved
trace anchors.

After an independent fallback closes the board, an automatic comparison
can bring adjacent internal diagonals to the requested gap. It only
moves a newly generated elbow between vias. The via centers, individual
trace widths and total path lengths stay fixed. A refill and full validation
check the edit before it can enter the patch. `aligned_span` reports the
layer, both segments in net order and their projected `overlap_nm`.
It makes no claim about the rest of the two nets.

A following lead adjustment can bring new surface runs closer to the
same pitch. Vias, branch points, pad anchors, trace widths and any existing
copper remain fixed. `adjustment` records before and after trace lengths
for the entire nets, including branches. `parallel_nm` counts overlapping
parallel centerlines at the requested gap within 1 nm, taking the smaller
of the two disjoint projection totals. It is a geometric measurement.

When each lane has one unbranched path between two vias plus one lead
at each end, the router can correct skew beside a via. It tries a single
45-degree excursion on the shorter path. It requires the complete net and
that section to agree on which lane is short. The target minimizes the
larger residual mismatch. The overlap at nominal pitch cannot shrink.
`via_path_nm` includes the two leads and omits the via barrels. It is zero
for an ambiguous path. Branches can make these lengths differ from the
whole-net totals. Neither metric models electrical delay.
The checker recomputes the lengths and the overlap from the reopened board.

The inferred strategy can also recognize two parallel two-pad series
resistors whose outputs terminate on a common device. If one continuation
has a two-via detour and its mate stays on the surface, it can move a
new primary via beside the resistor and keep both output paths on the
surface. It may reroute at most one other newly drawn, noncritical
point-to-point signal to recover the corridor. The pass is transactional.
It requires a shorter continuation, less mismatch, two fewer vias overall,
preserved original copper and a new fill and validation. New drill
contacts with lands, mask or paste apertures reject the shortcut.
`series` reports
the continuation net names and lengths in primary lane order, the old
and new via centers and any displaced signal. The KiCad replay verifies
both surface paths and the via location independently on reopening.

For a unique USB-C footprint with A6/B6 and A7/B7 contacts, `plug_paths`
walks each orientation up to the series resistors and adds the length of
the corresponding continuation. Rows are A and B. Columns follow the pair
order. Package internals and barrel lengths are omitted. An automatic
trial can reposition a new three-way junction at the connector if it
reduces the worst mismatch without increasing either orientation's skew
or the whole-net skew. The replay verifies both paths from saved anchors.



When searching for a trunk, Foilfern first checks shared turns, launch length adjustments and coordinated
through vias at opposite pad rows. For pairs left over, weighted A*
moves both traces together. When pad centers line up along the
direction of travel, either trace can pass the nearer land on its
way to the paired section. The search also checks short leads to a
pair of through vias at either end, so the common section can start
or finish on another layer. The search tracks direction and layer,
checks 45-degree bends and can change layer repeatedly. Each transition
checks both via lands, drills and leads. The whole pair must pass the
final geometry check. Set `pair_detours:false` to restrict pairing to
the initial patterns. A fallback routes unmatched nets independently.
If a first automatic trial used detours and left gaps, the search
can compare an analytical-only trial with the same order and rules.
Set `pair_detours:true` to always enable the full search. Inspect
`pair_detours_enabled` on each paired attempt.

Inspect `routing.pair_results` or the retained comparison entry's
`pair_results`. Each result includes `nets` and `gap_nm`. Only a
successful pair has a `coupled` object with `layer`, `lengths_nm`
(including launches), `skew_nm` (absolute length difference) and
`trunk_nm`. `detour:true` records a paired path search. `transitions`
lists layer changes in traversal order of the first net, each with
`layers` and two `centers_nm` in net order. A transition with
`crossover:true` changes the relative lane order. Its staggered vias
let the traces cross in projection on two different layers. The first
lane remains on its original net through every change. A single change also
reports `via_centers_nm`. Lengths sum whole nanometers per segment
after truncation and exclude via barrels. Missing pairs count as
unmet preferences after connectivity checks in comparisons. Inspect
`effort.pair_searches`, `pair_expansions` and `pair_detours`. These
are geometric results. Impedance and electrical delay remain unmeasured.

#### Prefer a continuous reference under selected signals

Every candidate measures its critical nets on the finished copper, also when
`return_path` was not requested (API 96). The reference is the net with the
most pours. `critical_return` gives per net the share of its length over that
pour, the nets whose traces open the pour and the middle of the longest
opening. USB data pairs are measured even if nothing declares them (API 98).
Below 80 % with at least 1 mm open, or with 1.5 mm opened by other nets, the
tool warns, e.g. `Interrupted return path: USB_DP has GND under 55% of its
length, opened by VBUS near (9.7, 11.9)`. DRC does not see this. The report
does not rank or reject candidates.

`routing_detour_prepare` (API 98) moves the crossing copper out of the way.
`{}` takes the critical nets of the board requirements and all USB data
pairs over the net with the most pours. `signal_nets`, `reference_net` and
`reference_layers` select others, `nets` and `layers` limit what may move and
where to, `candidate` continues from a prepared routing candidate.

For the branch with the longest openings it removes the connected traces on
the pour's layer, and in further trials also the vias which exist only for
them. The search then pays for each step below a critical net, so that it
crosses at a right angle or takes a longer way. After refill and DRC the
cheapest trial stays, with 1 mm of opening worth 10 mm of trace and a via worth
2 mm. The next branch follows, up to eight. Width, via size and all other
copper stay. The result is an ordinary candidate for `routing_preview` and
`routing_apply`. On the Tendril board it moves the 5 V jumper below the USB
connector in two seconds: USB D+ goes from 55 % to 91 % and D− to 100 %.

`detours` has `before` and `after` for each critical net, `moved` with the
open length, trace length and vias of the net before and after, and
`remaining` with a `reason` for each opening which stays:

- `best_route_crosses`: this net was routed again and still crosses here, for
  example to reach a pin between the two lines of a pair.
- `no_better_route`: every trial opened as much, cost more or failed a check.
- `critical_net`, `fixed`: the copper is critical itself, protected by a board
  requirement or not in `nets`.
- `too_short`, `not_tried`: less than 0.2 mm, or the budget was used up.
- `no_trace`: a pad, a hole or the edge of the pour, no trace or via.

`enclosed` (API 99) lists pins of the crossing net at parts where the critical
net runs from pin to pin, e.g. `{"pin":"U2.5","joined":["U2.3","U2.4"]}`. The
copper cannot tell whether the part joins these pins inside (USBLC6-2) or needs
the trace (RClamp0524P and TPD4E05U06 call the opposite pins NC), so the summary
only sends the agent to the datasheet. With two net names for one line DRC does
not notice if it is open.

`routing_compare` with `automatic` does the same for the copper of its
candidates after the comparison and reports it as `candidates[].detours`.
Copper which was on the board before stays there. `"return_path":
{"reference_net":"GND","guide":false}` turns this off.

On `routing_prepare` or `routing_compare.options` specify the reference
net and either signal names or critical nets and pair preferences.

```json
{"critical_nets":["USB_DP","USB_DM"],
 "return_path":{"reference_net":"GND","full_width":true,"contact_radius":1.5}}
```

Omit `reference_layers` for all pours on the reference net, or pass
a list such as `["inner1"]`. Explicit `signal_nets` overrides the
critical and paired set. Search discourages void crossings and cuts
under earlier signals. Automatic comparison with a second trial available
tries an otherwise identical unguided control. When gaps remain, four
slots allow a matched fallback. A fifth slot lets a short-first retry
on the initial grid precede that fallback. Set `guide:true` to
guide every trial or `guide:false` to measure only. `weight` (1–100,
default 4) is the longest detour the search takes around an opening, as a
multiple of its length. Since API 98 `return_path` also works in the `route`
of regional repairs, edits and explicit copper.

The comparison entries and attempts report `return_path`. Preview
and apply include its `summary`, `by_net`, up to 16 gap intervals
and up to 16 layer changes. The final fill is rebuilt independently.
Each trace uses the adjacent selected pour layer with least uncovered
length. A trace with no such layer contributes its whole length to both
`nonadjacent_nm` and `uncovered_nm`. Measurement defaults to centerlines.
`full_width:true` includes round ends and actual widths.

`penalty_nm` adds one contact radius (default 1.5 mm) to uncovered
length per signal via without a shared adjacent reference layer or
nearby reference through contact. It breaks ties after connectivity,
preferences and warnings. For equal penalties shorter selected signals
win before via count. No contacts are inserted.
These geometric indicators cannot establish the electrical return current.

`constrained_first` with negotiation starts each search from the end
with fewer usable access sites, including existing same-net copper.
`effort.reversed_searches` counts target-side starts. Routes retain
the requested endpoint order. This whole-board strategy allows up to
eight displacements per connection. Explicit net selections keep the
usual limit of three.

`joint_escapes` samples checked leads and through-via sites for crowded
single-face lands. It considers up to eight nearby pads together, including
midpoints between lands outside the main grid. Temporary reservations
expire at the end of each priority tier. Only complete routes survive.
If ordinary and regional trials leave gaps on a negotiated whole board,
automatic comparison can try this order in the third slot.

See `routing.effort.escape_pads`, `escape_sites`, `escape_assignments` and
`escape_connections`. With `search_evidence:true`, `routing.escape_plans`
identifies the pads, selected positions and blockers during the initial
assignment. `no_sampled_site` describes the bounded local probes.
`contested` means clear options competed for space, `budget` marks an
incomplete search. `assigned` records a reservation, `routed` a successful
initial connection. Check final connectivity after negotiation and refill.

`deferred_repair` starts with short connections. Each wire can attempt to
displace neighbors only once in the initial queue. With negotiation
enabled this leaves more of the original rip-up allowance for checked
repairs, where the router can protect branches that failed to reroute.

`regional` estimates available track lanes along shared region boundaries
on every allowed layer and space for through vias in each region. It
allocates corridors first to critical nets, then by decreasing distance
within a tier. Branches of a net share reservations. The detailed search
starts with short connections. Crossing a saturated boundary reserved for
another net costs more. A diagonal can use the less congested side of the
corner. These preferences authorize no movement through blocked copper.
Pairs within neighboring regions and per-net windows keep ordinary grid
routing. The planner uses at most 32768 layer regions and two million
coarse visits. Requests without a completed plan use the grid alone.
`routing.effort.regional_paths` counts allocated demands and
`saturated_boundaries` counts fully reserved track and via resources.
Zero counters are omitted.

Optional `refill_passes` (0–3, default 1 in automatic comparisons, 0 otherwise) allows further checked routing
of open plane nets after the first fill. It is a top-level parameter of
`routing_prepare`, `routing_copper_prepare` and `routing_edit_prepare`
(the latter two need a `route`). In `routing_compare` put it in `options`.
Each trial has its own budget. Staged batches and nested placement searches
do not accept extra passes.

An explicit net list authorizes additions to those nets only. With no
list, a whole-board `routing_compare.automatic` can use the refill budget
to restore plane nets that its own candidate disconnected. On multilayer
boards it can connect disconnected groups to surviving filled regions
with through vias and short leads. The search recomputes islands from
the current fill for that pass. A new refill and whole-board validation
check the proposed connections. `refill.trials[].plane_taps` counts these
vias within the trial's via total and is omitted for zero.

When refill still loses a connection, later automatic trials can give
that net early access to internal planes, before routing the signals
that might split surface fills. `automatic.plane_fanout:true` tries this
on every trial for inner plane nets. It requires a whole-board search
and a nonzero refill budget. Set it to false to disable early connections.
An inferred strategy without a data pair may use a remaining trial for
via cleanup. It retains the original result for comparison after refill.
See `initial_plane_taps` in the attempt and the preview's `refill` report
for the count when used.

For manually scoped routing, include a previously connected plane net to
authorize repairs. Other follow-ups with no net list operate only on nets
already open in the original snapshot. Additional runs keep layer,
priority, width, via, clearance and
avoidance settings. Each pass treats earlier copper as fixed, refills,
checks the whole board and stops on no progress or rejection. An unresolved
regression prevents automatic recommendation and default apply.

`routing` describes the first search. With a nonzero budget, inspect
`refill.trials[]` for the targeted net IDs, before/after checks, attempted
trace and via counts and `retained`. Only retained trials contribute to
the exact candidate patch. Use `validation.after` for the final board.
Comparison ranks the checked final state. Preview and apply include the
whole patch in one undo group.

Two optional search preferences apply to builtin preparations, comparisons,
nested routes and diagnostics. They preserve all hard width, clearance,
layer, region and via restrictions.

- `layer_cost_percent` maps allowed copper layers to integer percentages
  starting at 100. An omitted layer costs 100. For instance,
  `{"inner2":200}` charges twice the usual grid travel cost on inner layer
  two. A short inner crossing can still be preferable to another via or
  a long detour. The request readback uses canonical layer IDs. Duplicate
  aliases and costs on unavailable layers are invalid.
- `bend_cost` is the nonnegative length in millimeters charged per 45°
  grid turn. A 90° turn costs twice as much. Omission retains the original
  pitch-relative 45° and 90° costs. This affects the search and its
  pruning of alternate arrival directions. It does not impose a corner
  count on off-grid pad stubs or on the final simplified path.

Use the physical trace lengths, layer use and via counts from the saved
result for comparisons. The weighted grid cost is an internal preference.
If rebuilt planes leave more connections open on a net, validation lists its
ID in `unrouted_regressions` and includes names, before/after counts and
sampled air-wire endpoints in mm in `unrouted_regression_details`. These
endpoints describe the rebuilt connection tree and help locate lost plane
contacts. The sample covers up to 20 nets and eight air wires per net.

For intentional intermediate work on a builtin trial only, `routing_apply`
accepts `accept_unrouted` with the exact names of all nets losing connectivity.
Empty, partial, duplicated, unknown or extra names never authorize a loss.
Critical nets, incomplete checks, changed net assignments, new errors other
than missing connections and blocking requirements always prevent this override.
The result stays partial and shows `accepted_unrouted` plus the original
regression verdict. Repair those nets before release.

`validation.connectivity_progress` reports `improved`, `unchanged`, or
`regressed` independently of `acceptable`. A regression on any net takes
precedence. `unrouted_improvements` lists up to 20 nets with their names and
counts before and after, so a caller can tell whether the target net improved.

`routing_copper_prepare` previews an explicit batch of planes, vias and trace paths.
Give each new via a label and use `{"via":"label"}` as a trace endpoint;
pad names, existing anchor UUIDs and coordinates also work. A coordinate at
the exact center of a pad, via or junction of the net joins it, as in
`trace_add` (API 95; before, it made a separate junction on the pad). The whole
batch is checked against the board as one candidate and applies in one undo step.
Use `remove_traces` to replace selected existing traces by UUID in the
same candidate. Use `remove_vias` to replace selected vias by UUID and list
all their attached traces in `remove_traces`. The other copper keeps its
geometry and UUIDs. `placements` adds explicit moves and rotations of unlocked
devices to the same candidate. Each entry names a `component` and supplies an
absolute `position` in mm and/or `rotation` in degrees. Include the traces that
must change in `remove_traces` and provide their replacement paths. Unlisted
traces and vias remain protected. The combined request allows up to 512
placements, vias, paths, intermediate points, removals, planes, supplied
outline vertices, required plane pads and aperture pad selections in total.
Use `base_candidate` to add the explicit geometry to an earlier candidate,
including a rejected route with a plane split. The combined patch is checked
against the unchanged live board and remains independently previewable.
An optional `route` with explicit target nets uses the same builtin options
as `routing_edit_prepare`. It routes remaining connections after the
explicit changes and a plane rebuild. The continuation preserves copper from
the staged board, including new escapes. Preview returns both the explicit
edit counts and the builtin result. Apply and undo cover the combined patch.
Use only `base_candidate` and `route` to continue routing after a checked
neighbor repair. The intermediate candidate stays in preview and the combined
candidate is checked against the original live board.
Candidate validation reports new DRC warnings by identity as well as errors.
Review warnings such as undersized drills before applying; warnings alone
do not block a candidate.

#### Keep the copper of supplies whole

A trace through the pour of a supply leaves DRC and connectivity clean while
the current has to take a thin way around it. The builtin router therefore
counts each step inside such a pour as ten more. A signal goes below or around
it and crosses it only where there is no other way, by the shortest cut. A via
costs little there, since it leaves a hole and no cut. This
holds for pours smaller than half of the board on every layer; a net that
fills a layer carries its current around a cut. `"cross_pours": true` switches
the cost off.

Each candidate and each applied route is measured as well. The width between
two parts is the least copper one had to cut to separate them, over all layers
and parallel vias. It is measured from the part with the largest pads in the
pours of a supply to its 16 largest others. `validation.supply_widths` names
the narrowest place of each supply the change has touched.
`validation.narrowed_supplies` lists the places where less than 70 % of the
copper is left, and a warning repeats them:

> Less copper is left for 1 supply connection(s): VSYS C501 to R501: 0.4 mm of
> copper at (14.37, 41.26), before 3.64 mm. ...

These places never block a candidate, since a sense line may need its way. In
`routing_compare` a candidate with fewer of them ranks higher among those with
the same number of open connections.

`pour_width_measure` answers the same question at any time:

```json
{"net": "VSYS", "from": "R501", "to": ["U2", "C501"]}
```

Without `from` and `to` it measures as described above. Without `net` (API 102)
it measures all nets with a pour in one call and lists the narrowest first in
`nets`, much faster than one call for each. A plated hole counts
as a trace of twice its drill. Widths above 20 mm are reported as 20 mm. The
result is a width. It does not calculate current, voltage drop or heat.

#### Lines side by side along an exact way

`bundles` in `routing_copper_prepare` (API 102) draws lines without a search:

```json
{"bundles": [{"layer": "top", "gap": 0.2, "from_width": 0.22,
  "path": [{"x": 60.9, "y": 28}, {"x": 60.9, "y": 25.8},
           {"x": 62.1, "y": 24.6}, {"x": 72, "y": 24.6}],
  "lines": [{"from": "U1.17", "width": 0.45}, {"from": "U1.16", "width": 0.45},
            {"from": "U1.15", "width": 0.25, "gap": 0.4}]}]}
```

`path` is the middle of the bundle, and the lines go from left to right as seen
along it. Each has its own `width`, and `gap` is the distance from copper to
copper, for the bundle or before a single line. The gaps stay the same around
the corners, which may turn by up to 90°.

`from` and `to` are pads, vias or places. A line leaves the bundle at 45° to the
height of its pin, and neighbors do so one after the other, so the gap stays
there as well. This needs as much length between the pins and the end of the
path as the fan is wide, and a refusal names what is missing. `from_width` and
`to_width` limit the width in the fan, for pins closer together than the lines.
A line without `from` or `to` ends with the bundle. `copper.bundles` lists the
corners of each line, so another request can go on from there.

#### Route along a sketch

`sketches` in the options of the builtin router takes rough ways. Each has up
to 16 `lines` and one `path` for all of them.

- A line has two ends, a pad such as `"U1.15"` or `{"via": "UUID"}`, and
  optionally a `width`. A net can be in one line of a request.
- A place on the path is one of `x` with `y`, `pad`, `via`, `between` two parts
  or pads, or `left_of`, `right_of`, `above` or `below` a part with a
  `distance` in mm from its courtyard. Straight lines join the places.
- `layer` at a place changes the layer there. New copper stays within
  `corridor_mm` of the path on the layer of each piece, so it can only change
  the layer near such a place and near its pads.
- `gap` widens the distance between neighbors, for example between a noisy
  line and the others.

Without `nets` only the lines of the sketches are routed, on a grid of 0.05 mm
around their corridors. With `nets` they are part of an ordinary run. Several
sketches are solved together and can move each other's copper.

For lines side by side the router first looks for the way of one trace as wide
as all of them. Where it fits, they fit. Each line gets a lane beside the middle
of this trunk, on grid lines in all eight directions, and the ordinary search
draws it there. At a change of the layer the lanes spread to a row of vias and
come together again. If there is no room for all of them close to the pads, the
trunk begins behind the first change of the layer there, and each line finds its
own way to it. The pads decide the order of the lines, or the request with
`keep_order`.

`routing.sketches` reports each line with its exact path. `side_by_side` is
false if no trunk was found, and the lines then went through the corridor one
by one. `shortage` gives the narrowest place with the width the lines need, the
width there is, and the objects on both sides. `crossed` names lines whose ends
lie in another order at one side.

Differential pairs keep their own option, `pair_preferences`.

#### Find copper which nothing needs

A route can leave an earlier lane unused and go another way. DRC accepts the
rest. `validation.spare_copper` of a candidate lists what it leaves over on
nets without open connections, and `drc_run` lists all of it on the board:

- `dead_end`: leads from used copper to nowhere. An end in a pad, in a pour of
  the net or on another of its traces is not dead.
- `second_way`: joins what a shorter way joins already. Nets with pours are
  left out, there a second way adds copper.

Each entry gives the length, both ends and the `traces` and `vias` to remove,
for example with `remove_traces` and `remove_vias` of `routing_copper_prepare`.

#### Find lines which go a long way around

If the short way is taken, a route goes any other one, even around the whole
board. DRC accepts it. `validation.long_nets` of a candidate (API 103) lists the
finished nets which it leads around like this, and `drc_run` all of them on the
board, with `length_mm` of the traces and `direct_mm` of the shortest tree over
the pads. A net is long from twice the direct way on, if that is at least 15 mm
more. Nets with pours are left out. A warning names the worst five.

#### Keep signal routes away from power planes

The cost above lets a signal cross a pour if it has to. `avoid_plane_nets`
forbids it. It takes net names or UUIDs. The builtin grid search treats
every plane outline of those nets as a keepout for new traces and through
vias on **all** copper layers. For example, an internal signal can detour
around a switching node on the top layer. The clearance includes the
plane's own copper clearance. The search uses the entire outline, including
voids in the present fill. It rejects a selected net without a plane on the
target board. Selecting a board-wide reference plane can block all routes.

```json
{
  "nets": ["SDA", "SCL"],
  "layers": ["top_cu", "in2_cu"],
  "avoid_plane_nets": ["SW1", "SW2"],
  "avoid_courtyards": ["L1"],
  "pad_escape": true,
  "grid_pitch": 0.125
}
```

Use `avoid_courtyards` to protect the space under a part, including the gap
between its pads. Supply designators or component instance UUIDs. The grid
search projects each footprint courtyard polygon and circle through the
board, using the candidate placement, rotation and side. Each shape
encloses a solid area. The usual routing clearance applies outside the
boundary. Select parts whose own connections are already in place, since
new routes cannot reach pads inside those areas. The tool rejects missing
or unplaced parts and footprints with no courtyard. An existing copper
plane and a component can be protected independently.

Use `avoid_surface_courtyards` for parts that need the mounting face
and through vias kept clear but allow traces on other layers. For example,
`{"avoid_courtyards":["L1"],"avoid_surface_courtyards":["R1","R2"]}`
reserves all layers under the inductor and leaves the inner layers available
under the resistors. This uses the device side after placement changes.
The all-layer option takes precedence if a component is listed in both.
Check the return path separately for traces on the allowed layers.

Both options apply to `routing_prepare`, comparisons, staged routing and the
`route` continuation of copper or placement edits. In `routing_diagnose`,
a straight probe blocked by an avoided plane reports its UUID with
`object.kind` set to `plane`. For a courtyard it reports `courtyard`,
the shape UUID and the placed instance's `device_uuid`. These settings
are local to the search. They leave existing copper, explicit edits and
board rules unchanged. Omit both lists for ordinary routing. Check the
finished fills and return paths after routing.

#### Widen a path after a narrow escape

The builtin `neck_down` option takes `width` and `max_length` in mm.
After searching, Foilfern tries the nominal width on each reduced pad
launch and then the default track width if it lies between the two.
It can slide a short bend, reconnect beyond the original width change
or fit a wider path through a short channel. Existing copper, branch taps
and via centers stay fixed. The pass skips scoped regions and paired lanes.
A pad that is blocked at nominal width can also use a bounded, reduced lead
directly to a plane tap. The limit covers the entire lead, including any
bend. Review `routing.trace_width_profile` for the grid routes and the
reopened copper for additional plane leads.

Each explicit trace may specify `segment_widths` in mm, ordered from
`from` to `to`. Give one width for each segment, including the last one
to the endpoint. This works in the copper template for placement trials too.

```json
{
  "traces": [
    {"from":"U1.4", "to":"R1.1", "layer":"top",
     "points":[{"x":5,"y":4.5},{"x":5.5,"y":5}],
     "segment_widths":[0.22,0.22,0.51]}
  ]
}
```

The path shares junctions across width changes. Its endpoints can reference
new vias from the same request. Omit `width` when using `segment_widths`.
Repeated consecutive coordinates, including resolved endpoints, are invalid
for this form. Uniform-width paths still collapse repeated points and
support centered pad-to-via connections.

#### Check a plane against the finished copper

API 79 accepts `planes` in `routing_copper_prepare` and the copper template
in `routing_placement_compare`. Entries use the settings of `plane_add`.
Specify the board and expected revision once at the request level.

```json
{
  "planes": [
    {"net": "GND", "layer": "inner1", "connect_style": "solid"},
    {"net": "VIN", "layer": "top", "connect_style": "solid",
     "outline": [{"x": 2, "y": 3}, {"x": 12, "y": 3},
                 {"x": 12, "y": 7}, {"x": 2, "y": 7}],
     "clearance": 0.2, "min_width": 0.2,
     "require_pads": ["P1.1", "C1.1", "U1.A2"]}
  ]
}
```

Use `require_pads` to require all listed centers on the specified net and
layer to land in **one surviving fragment** of that particular pour. A split
or missed center blocks apply even when a trace or another layer keeps the
net connected. The check uses the native air-wire predicate on the final
fill after moves, vias and optional routing. A plane without required pads
can have zero fragments. For power pads, use solid connections.

`copper.planes` lists the generated plane UUIDs and surviving fragment counts
in request order. With required pads, `single_fragment` reports the result and
`pad_fragments` lists zero-based fragment indices in pad order, with `null`
for a miss. Fragment numbers are local to one fill. A continuation rechecks
the inherited planes and lists them first. The check is scoped to the
candidate. Later independent edits can change the fill. Inspect necks,
current paths, solder-mask openings and stencil data separately.

#### Stitch the pours of a net

API 96 accepts `stitching` in `routing_copper_prepare`. It joins the pours of a
net on all their layers with vias, after all other edits of the request.

```json
{"stitching": [{"net": "GND", "reach_mm": 5}]}
```

Vias go only where the pours of all these layers have copper, so none splits a
pour or ends in a gap. One via after the other takes the free place farthest
from the next via or plated pad of the net, until no free place is farther than
`reach_mm` (default 5). A second identical request adds nothing. Vias avoid
courtyards unless `under_parts` is set, and always mask openings, print and
holes. `drill` and `size` replace the automatic via of the board, `region`
limits the area and `max_vias` the number (default 100, at most 400).

Since API 102 the islands of these pours get a via each as well, the pieces
without a connection which the fill drops. The place has to lie above or below
a connected pour of the net and clear of all foreign copper. Places outside of
courtyards come first. `min_island_mm2` is the least area (default 2, 0 for
none). `islands` counts them, and `islands_left` those without a place.

`copper.stitching` reports layers, `vias`, `positions_mm` and the largest
distance before and after. `limited:true` means that `max_vias` stopped it.
The candidate gets the usual DRC and connectivity checks. Use
`plane_stitch_prepare` instead to connect one certain island.

#### Adjust SMT apertures alongside a pour

API 79 also accepts `pad_apertures` in the same copper request or placement
template. A solid pour can expose more copper through a mask opening than
the isolated pad did. To match the mask opening to the original copper size
while keeping the current paste setting, use

```json
{"pad_apertures": [{"pads": ["U1.A2", "U1.A3"], "stop_mask": 0.0}]}
```

Each group sets `stop_mask`, `solder_paste` or both. Omitted values stay
unchanged. Use `"auto"` for board rules, `"off"` to omit the opening, or a
signed offset in mm **per side**. Positive offsets enlarge the mask opening
and shrink the paste aperture. A manual offset must leave a positive size.
These settings edit the embedded footprint. All placements sharing a selected
pad must be listed once with identical settings on the same board. The tool
rejects through-hole and custom pads, sharing across boards, and separate
polygon or circle artwork on the requested mask or paste layers. The package
and copper change together on apply, undo and save.

Review the actual Gerbers and registration allowances with the assembler.
The offset alone cannot tell whether copper extends past the window on
every side or whether the land pattern is suitable for the package.

#### Escape SMT pads through vias

API 78 adds `pad_fanouts` to `routing_copper_prepare` and the copper template
in `routing_placement_compare`. To escape two pads on different nets, adapt
the dimensions, pad references and net names in this example.

```json
{
  "pad_fanouts": [{
    "pads": ["U1.B2", "U1.B3"],
    "drill": 0.1, "size": 0.3, "width": 0.2,
    "exit": {"layer": "in2_cu", "offset": {"x": 0, "y": 1.1}}
  }],
  "route": {"nets": ["READY", "ENABLE"], "trace_width": 0.2}
}
```

Each pad keeps its net and solder layer. The via is centered on the pad by
default. Set `via_offset` in a group for a displaced via. The optional
`exit.offset` is measured from that via. Both offsets use fixed board axes in
mm, even on rotated or mirrored devices. The origins follow trial placements
and earlier candidates. Omit `exit` to let a continuation choose the next
layer and direction. An explicit exit must have nonzero length and use a
different enabled copper layer. Each unique, connected SMT pad contributes
one via and one pad link to the 512-edit limit, plus one trace for an exit.
`copper.pad_fanouts` counts pads. The via and trace totals include these edits.

Review `validation.unrouted_improvements` and measure each path from its
actual pad with `routing_preview.trace_paths`. An accepted partial route
can leave a pad open. Inspect the exported drill, copper, mask and paste
geometry. A drill in a solderable land may require filling, capping and
planarization. Confirm the process with the fabricator and assembler.
The candidate does not change board rules or library apertures.

`vias_beside` (API 102) finds the places itself. An entry takes `net`, with
optional `except` pads, or a list of `pads`, plus `drill`, `size` and `width`:

```json
{"vias_beside": [{"net": "GND", "except": ["U5.41"],
                  "drill": 0.3, "size": 0.6, "width": 0.3}]}
```

With `net` all its SMT pads without a trace or a via are taken. Each gets a
via at the nearest place with a clear straight trace, at most `reach_mm` from
the edge of the pad (default 1.5). The via stays 0.05 mm off all pads of the
net, so it is no via in a pad, and keeps the clearance to foreign copper on
all layers. This runs after the other `vias` and `traces` of the request.
`copper.vias_beside` counts the vias of each entry, and `no_place` names the
pads without a free place. They cause a warning and no error.

When a layer restriction excludes an air wire's SMT pad, builtin routing
can start at a via already linked directly to that pad by a trace. The via
must reach an allowed layer and the new trace must fit inside the routing
region. The search prefers the eligible via closest to the opposite end.
An unattached via on the same net does not qualify. Explicit repair branch
endpoints stay fixed. Failure reports retain the original air wire.

#### Compare placements with routing

`routing_placement_compare` accepts one or two explicitly authorized unlocked
`targets`. To supply poses directly, give each a list of absolute board
`positions` and optional
`rotations` in degrees. Omitted rotations preserve the device's current angle.
The Cartesian product is limited to 16 poses and is tried in request order.
Every trial uses the same `copper` template and explicit continuation nets.
Omit `copper.placements` and `copper.base_candidate`. Each `via_rules` entry
can attach a labeled through via to a moving device, interpreting that via's
`position` as a footprint-local offset with the existing side and the trial's
rotation. An optional same-net `plane` UUID requires the via center to lie
inside connected copper of the rebuilt pour. The response reports the point
and result for each required contact.

Each `trace_requirements` entry contains a `requirement` with a pad pair
(`path.from`, `path.to`) and optional `max_length_mm` and
`max_layer_changes`. A measurable explicit path is required. Set `minimize`
on the paths whose lengths should contribute to the ranking. Native quick DRC
can reject staged copper clearance failures before routing. Every retained
candidate passes full DRC relative to the source, preserves per-net
connectivity, introduces no courtyard conflicts and meets all supplied path
and plane requirements. Ranking prefers fewer air wires, then shorter summed
objective paths, then fewer new warnings. The report includes baseline trace
measurements, each tested pose, rejection evidence, and the number of full
checks. It retains the best one to three patches (default two). The default
30-second budget is checked between trials and can be increased to 120 seconds.
Use `routing_preview` and `routing_apply` to review and apply a patch or
`routing_discard` to free its slot. Unlisted copper and placements are protected.

To look for small shifts that unblock routes, give every target a
positive `max_shift_mm` instead of positions, rotations or a grid.

```json
{"targets":[{"component":"R3","max_shift_mm":0.4}],
 "copper":{"route":{"nets":["SDA","SCL"]}},"max_candidates":1}
```

The first trial routes without moving any part. Further trials use
the same routing options and original board. A lead comes from a
sampled obstruction or an endpoint on a failed connection. With
`search_evidence:true` the router also exposes up to eight unlocked
`routing.placement_hints` before any move is authorized.

Only named devices can move, within their own radius at the original
angle. Existing attached traces stay protected unless listed in
`copper.remove_traces`. Include their nets in `copper.route.nets`.
A changed pose must reduce selected gaps compared with the stationary
trial without any per-net regressions. Each trial reports `movement`
with its total shift, leads and measured improvements. After connectivity,
shorter moves rank first. The search refines complete solutions along the
tested direction and cannot guarantee a global minimum. Applying a
recommendation is a separate step. The synchronous budget is 16 trials.

`routing_placement_start` accepts the same copper template and requirements,
including `max_shift_mm`. For a predefined search, give explicit `positions` or a `region` with a positive
`pitch_mm`. The region bounds footprint **centers**. Grid coordinates start
at `region.min` and advance by the pitch up to `region.max`, inclusive
when it falls on the grid. Up to 64 center/rotation choices per device
form at most 4,096 joint poses. The worker tries at most `max_trials`
(default 16, maximum 64). When a region is used it orders poses by the
summed straight-line distance of `minimize` pad pairs, then distance from
region centers, and keeps grid order for ties. Actual routing, copper
clearance and engineering checks determine which of the trials are viable.

`avoid_blockers: true` opts into extra in-region trials when quick DRC
finds a copper-pair clearance between a moving footprint pad or a
device-relative via and fixed copper. For a rejected grid trial, the
worker proposes up to two offsets away from the fixed trace, via or pad,
and interleaves them with ordinary grid trials within the same budget.
The offsets can fall between grid points. A pose keeps its allowed rotation,
and new trials preserve all original copper permissions. `total_poses`
counts the grid combinations. With obstacle guidance, `planned_trials`
is the upper limit including suggestions.

Each comparison trial has a `status` of `rejected`, `valid_unretained` or
`retained`. Quick DRC conflicts include object UUIDs, their owner when
applicable, location bounds in millimeters and known copper-pair layers.
A via created on the detached board includes its index into `copper.vias`
for identification across trials. A suggested pose's `suggested_by` pair
indexes its parent trial and that trial's `clearance_conflicts` in the
report, counting from zero. All patches still require full validation.

With `copper.route.search_evidence: true`, a placement trial that ran
builtin includes up to eight `route_failures` with original anchors,
reasons and at most eight exact-checked grid samples per failure. Rejected
poses carry this evidence in the comparison and need no candidate UUID.

Shifts of one blocker are reported only on exact static hits. Each
`clearance_shift_nm` is a short translation of that obstacle (including the
grid margin) that would clear that single sampled step. Other obstacles and
connections remain unchecked. A movement needs a separate placement trial.

Pass the returned UUID as `search` to `routing_placement_status`.
It reports the stage, current poses, planned and completed trial counts,
elapsed budget and final stop reason. Set `cancel: true` on status to
request a cooperative stop. The budget and cancellation are checked during
builtin search, at DRC check boundaries, and between detached work stages.
Snapshots, started DRC checks, plane builds and plane diagnostics can finish
before the worker stops. Completed validated patches can be published after
cancellation or budget expiry. An interrupted trial yields no patch.
`stop_reason` reports `completed`, `trial_limit`, `time_limit`, `cancelled`
or `failed`. `comparison` is available at finish if the worker completed
its baseline and the source revision, session and save context still match.
The search reserves one to three candidate slots before starting. One
placement and one repair search may run per project, within the shared
candidate capacity. Starting the next placement search replaces the status
of the previous one. Published candidates retain their normal lifecycle.

Preparation retains one complete source DRC result per open project session.
Later candidates may reuse it only for the same project, board, revision and
save-time/path context. `baseline_reused` reports whether this happened.
The detached copy still rebuilds planes and air wires before routing. Every
candidate receives a fresh full after-check, and a non-empty applied patch
receives a fresh full live-model check. Incomplete checks and stale worker
completions cannot populate the cache. Discarding a candidate preserves the
still-current baseline; closing the project drops it. Comparison trials share
the same mechanism and report `baseline_reused` at the comparison level.

`routing_compare` uses one detached baseline and a fresh copy of it for
each builtin trial. Manual comparison accepts two or three orders. Pass common
`routing_prepare` settings under `options` and optional `orders` at the
top level. The default orders are `shortest_first`, `longest_first`, and
`constrained_first`. Each still honors the same critical tier and geometry
options. The constrained order estimates pressure using exterior pad escapes
when enabled and ordinary grid entries otherwise.

The batch is published together after the same source checks as single
preparation, provided there is room for all candidates. The response contains
the shared baseline DRC, per-candidate final DRC and costs, and a nullable
`recommended` ID. With `trials`, choose two or three distinct combinations
of `order` and optional `via_cost` instead of the `orders` list. Each result
reports the effective `via_cost_mm`. Ranking compares acceptance, new and remaining
non-connectivity errors, nets whose air-wire count regressed, remaining
critical and total air wires, unmet trace preferences, via count, then total trace centerline length
in mm. Metrics describe the resulting whole board; existing copper is common
to all trials. Caller order breaks ties. A candidate with unacceptable
validation or a connectivity regression is never recommended. Inspect any
candidate with `routing_preview`; there is no automatic apply.
Optional `trace_preferences` accepts up to 16 physical pad pairs. Each entry
has a `path: {from, to}` and at least one of `max_length_mm` and
`max_layer_changes`. The shared result identifies resolved pads and each
candidate reports the shortest anchored path's measurements and whether
it meets both supplied limits. Missing measurements count as unmet for
ranking. These preferences do not alter the route search or the apply gate.

**Automatic comparison (API 82).** Set `automatic: {}` and omit `orders`,
`trials` and `options.order`. For a whole bare board the first trial
uses negotiation, the 3 mm via cost and normally short connections
first. Other requests default to pad escape,
detour search and congestion history. Both cases allow one checked refill
pass. Explicit options, including false and zero, stay fixed.
Every trial keeps the net and layer permissions, clearances, dimensions
and priority tiers. It verifies source trace and via identity and geometry.

Automatic comparison treats a pour covering at least 80% of the outer
outline area as board-sized. Without explicit layer restrictions or costs,
unused inner layers carrying these pours are left out of the first trials.
An unrestricted fallback remains available. On two layers, a further
trial increases cost on the larger pour to 180%, preferring the face
with fewer traces on equal area. Explicit costs remain fixed. Check
`automatic.attempts[].layers` and `added.plane_layers[]`. The latter
summarizes new foreign trace length on each board-sized plane layer.
It cannot measure the exact area or return-path effect of a cut.

A bare board with at least four layers and no planes, layer selection
or layer weights can start with `constrained_first` when the automatic
grid would exceed its normal memory target. The first pitch is 75% of
the coarsened pitch. The ordinary grid remains available for follow-up
trials. An explicit grid pitch disables this adjustment.

The ordinary whole-board plan compares `regional` at the original pitch
and cost when gaps and budget remain. After a refined start the ordinary
grid stays available as a fallback. The initial result stays in the
ranking. Later trials can try three quarters of the automatic pitch, twice the
default via cost and a bend cost of two grid steps. On boards with pours on
allowed inner layers one variant doubles the travel cost there. When
the original short-first search left gaps after at least two displacements,
a negotiated whole-board comparison can try `deferred_repair` at the
original pitch and cost before varying the bend penalty. An explicit
layer-cost map suppresses that adjustment. Identical requests are skipped.
Ranking uses the same checks, with selected open connections ahead of total
opens and new warnings ahead of via count. Recommendation requires fewer
opens and no regression on any net. Inspect partial results before apply.

`automatic` accepts `max_trials` (1–8, default 5), `max_time_ms`
(1–300000, default 120000) and `keep` (1–3, default 1, at most
`max_trials`). The time limit is checked between whole trials. The first
trial always runs. Search normally stops once `keep` acceptable solutions close
the selected nets without new warnings, regressions or unmet path
preferences, or the budget or strategies run out. If the selection starts
complete there is no recommendation. Only the best `keep` patches consume
session slots, even when more trials ran.

With `keep:1` and no net selection, a clean solution with new vias
can spend one remaining trial on `optimize_vias`. It reroutes up to 32
noncritical branches that have no dependents, with a higher layer-change
cost. It also checks up to 32 via-free detours with unweighted A* and
accepts savings above 0.5 mm. `effort.shortcut_trials` and
`effort.shortened_branches` report the work and accepted shortcuts.
Fixed copper and other branches stay in place. The original candidate
remains eligible through refill and validation. Set `options.optimize_vias`
to false to skip this trial or true to run cleanup within each pass.
`automatic.attempts[].effort` counts `via_trials` and `removed_vias` during
search. Use `added.vias` for the final count of new vias after refill.

On an unrouted board without pours or layer weights, the automatic cleanup
can try a higher via cost. Two-layer boards with at least 75% plated
contacts use the diagonal of the pad bounds. For a complete solution
with warnings, a refined start can use the second slot to double the via
cost. Other boards can use the last slot for this comparison.
If a constrained pass leaves just one gap and no complete candidate
exists, the last slot can instead try a quarter of the via cost and
then remove excess transitions. Both alternatives respect the same
trace and drill dimensions. Explicit `via_cost`
disables automatic price changes. A repriced trial marked `excessive_detour` is
discarded if the extra length exceeds 5% or twice the original via cost
per saved hole.

Via counts vary with both connection order and price, so for a
whole-board request on a board without planes, explicit `via_cost`,
`optimize_vias` or layer costs (API 88), the remaining trials sample fewer
layer changes once a clean solution still has new vias. The steps are `constrained_first` at twice
the price, then `shortest_first` and `constrained_first` at four times
it, each with `optimize_vias`. Each step is measured against the first
clean solution and its price with the same detour rule. Steps stop at
`max_trials`, the time limit, a solution without new vias, a net
selection or pair preferences. Ranking then prefers the fewest vias among
retained candidates, so check `automatic.attempts` for the length each
step added.

With `keep` of two or three (API 89) the steps start right after the
first clean solution, before other strategies. A step beyond the detour
budget is kept as an alternative with `excessive_detour: true` and is
never recommended. The result keeps the ranked best candidate first, then
the shortest and the fewest-via candidates of the same quality (equal
checks, opens, preferences and warnings), then other nondominated ones,
then the rest by rank. Each candidate of that quality lists its roles in
`tradeoff`: `fewest_vias`, `shortest`, `balanced` (neither, but not
beaten in both measures) or `dominated` (another candidate is at least as
short with no more vias). Choose among them with `routing_preview` or
`routing_apply` according to the board's purpose.

`automatic.stop_reason` reports `target_reached`, `no_selected_gaps`,
`trial_limit`, `time_limit` or `exhausted`. Each retained candidate's
one-based `attempt` links to `automatic.attempts`. Discarded trials have
metrics only. Each record includes pitch and costs, worker time, effort
including rejected refills, checked connectivity and new copper after
refill. Segment lengths are truncated to whole nanometers before summing by layer.
Bends count non-collinear new traces meeting at degree-two junctions.
A layer total does not measure plane continuity.

`routing_staged_prepare` groups the explicit, nonempty `options.nets`
allowlist into one candidate. Pass the other `routing_prepare` settings,
including `expected_revision`, under `options`. Critical nets are queued
first. Within each tier, nets with shorter longest initial air wires go first.
`max_gap_mm` optionally defers non-critical nets above that length.
After each trial, the worker rebuilds planes and air wires and runs full DRC.
It retains progress on the selected nets when there are no new
non-connectivity DRC errors or air-wire count increases on any net. A
rejected group is rolled back. Rejected or unproductive groups with multiple
nets are retried as halves. Existing trace and via geometry and UUIDs are
preserved.

Top-level limits are `batch_size` (1–32, default 8), `max_trials` (1–64,
default 24) and `max_time_ms` (1–300000, default 120000). The time budget
is checked between trials. The `staged` result gives each trial's net IDs,
outcome and validation. Each trial reports the count of failed router
requests and up to eight samples with reasons and anchors. Use
`options.search_evidence` to include the sampled blockers for those searches.
`stop_reason` describes why the queue stopped. The `deferred_nets`,
`pending_nets` and selected `remaining_nets` lists report IDs, names,
longest initial air-wire lengths in mm and remaining air-wire counts. A completed queue
can still leave open connections. Review and apply the retained batches as
one candidate with the usual preview and apply tools.

`routing_preview` reads candidate metadata and exact mutations with `offset` and
`limit` (1–200, default 100), `next_offset` and a `stale` flag. This is a data
preview; GUI overlays and candidate PNG rendering are future work. Retained storage bounds do not limit
the number of concurrently running preparation workers.
Supply `trace_paths` with up to 16 pad pairs to measure the shortest anchored
trace paths before and after the frozen patch, including length, layers,
via anchors and layer changes. Pad identities are resolved on the source
board. A missing trace-only path reports `not_measured`. Combine this with
`reference` to compare ground coverage in the same preview.

`reference_coverage` and `routing_preview` accept the same `reference`
selection, for example
`{"signal_nets":["SENSE_P","SENSE_N"],"reference_net":"GND","reference_layer":"in1_cu","full_width":true}`.
By default the tools check each trace centerline on adjacent layers. With
`full_width` enabled, a gap includes every interval where a disc with the
trace width as its diameter would extend beyond the connected pour. This
includes the sides of traces over an antipad, even if the axis is backed.
The report echoes `full_width: true` only in this mode. Lengths and gap
endpoints still refer to the trace axis. Calculations use the rebuilt fill
polygons, with round inset joins approximated to 0.1 µm. They do not model
holes missing from the fill geometry, return impedance or stackup.

With `plane_probes: {plane, points}`, compare the native fill status of up to
16 fixed board points on one plane before and after the candidate. Each point
reports the same classification as `plane_diagnose` or null outside every
fragment.
`routing_apply` checks the candidate revision independently of the optional
caller revision (and rejects a changed save time or path, since text
attributes can affect geometry), refuses incomplete validation or new non-connectivity DRC
errors, then applies the frozen mutations as one undo group without rerouting.
A successful commit consumes the candidate and reports `applied: true`,
`consumed: true` and fresh applied-model validation. A failed post-commit check
is reported as partial validation, never as an absent write. Partial connectivity
is allowed and remains explicit. `routing_discard` frees a candidate without an
edit. Closing the project clears candidates. Storage refuses more than eight
candidates or a patch over 100,000 mutations; existing candidates are not evicted.

`routing_region_prepare` takes a rectangle in board millimeters, explicit
target nets under `route` and an optional `rip_up` list of trace and via UUIDs.
The rectangle limits new copper. An optional `rip_up_region` inside it
limits removal to a smaller area while letting the route reach distant pads.
Copper removal still requires each trace or via UUID in `rip_up`. Air wires
skipped because an endpoint lies outside the routing rectangle appear in
`routing.skipped_outside_region` with reason `outside_region`.
The candidate preserves the geometry and UUIDs of copper outside the list
and uses the shared preview and apply tools. With `improve_net`, apply also
requires a decrease in air wires on that target net.

`routing_diagnose` accepts an optional `repair` object for a supported air
wire of the selected net. Use `air_wire` to select a zero-based connection
(default 0), `region` for new copper, `rip_up_region` for the smaller edit
area and `editable_nets` for the neighboring nets that may be considered.
`max_objects` caps the number of traces and vias per proposal (1–16,
default 8). The two endpoints must fit inside `region`.

The response identifies blockers sampled by exact endpoint clearance probes.
An optional `evidence_candidate` adds original copper IDs from failed
builtin or staged searches for the same connection, board and revision.
It also accepts an additive `routing_copper_prepare` candidate prepared
directly from the source revision with a builtin continuation. Set
`route.search_evidence: true` in that request. Diagnosis follows the
candidate's copper to the failed continuation's anchors, such as a new
escape via, and reports matching attempts in `continuation_failures`.
Ambiguous matches are omitted.

Alternatively, set `repair.evidence_search` to the UUID of a finished
`routing_repair_start` search on the same board revision and target net.
For additive searches with `target_launch_search` and `route.search_evidence`,
diagnosis follows failed continuations from the generated vias back to the
requested air wire. Its `escape_sites` array contains matching failures,
sampled blocker UUIDs and a `target_launch` in board millimeters ready to
reuse in a new request. A proposal's `escape_sites` indexes this array.

For repairs rejected by whole-board validation, `validation_failures`
reports the failed trial's strategy, removals, launch if present, exact
copper-pair clearance findings and any sampled new gaps on neighboring
nets. `source_copper` lists the traces and vias in those conflicts that
already exist in the live board and were outside the trial's removal list.
A proposal's `addresses_clearance_in_trials` lists the zero-based trial
indices for which it covers an existing blocker. It is a next scope to
review. Use the conflict details to choose another exit if the conflicting
geometry was generated during the failed trial, or authorize an additional
branch if a fixed trace or via is eligible for replacement.

Finished repair evidence also includes `screening_failures` when the local
escape screening found no sites, including a neighbor screened against an
already staged target launch. These entries identify the pad, removal scope,
and bounded probe blockers that still belong to the source board. Local
probes suggest scope to inspect; they do not prove that removing it will
make a via or a continuation legal. In search status the same failures are
available even if no routing trial ran. `routing_failures` retains the
failed endpoints and bounded frontier evidence from target and neighbor
continuations, rather than only their net names and reason strings.

For a failed paired escape search, diagnosis may return bounded `next_actions`.
Each entry contains `tool: "routing_repair_start"` and ready-to-use `arguments`,
bound to the unchanged project revision. Review the explicit removal groups
before submitting them. Suggestions reuse the search's widths, via sizes,
grid, launch parameters, path requirements and budgets. They do not run a
search, edit the board, enlarge `editable_nets`, or bypass preview/apply.

The planner combines eligible neighboring branches. If complete branches
exceed the shared object budget, it can retain an earlier junction on an
unblocked tail, preserving sampled blockers, pad attachments and continuous
two-anchor branches. Alternatives that preserve more of the newly implicated
branch appear first. `affected_objects` and `new_scope_objects` describe the
suggested removal set. These are hypotheses, not checked candidates: use
whole-board candidate validation before applying. Exact `neighbor_anchors`
contracts are not rewritten by this planner. A search that already produced
an acceptable checked trial needs no next-search suggestions.

Search evidence includes bounded samples at multiple locations and layers
along a failed frontier. Proposals supported by continuation samples appear
before those based only on the original pad probes. The planner follows
eligible traces through two-trace junctions, stops at branches and fixed
anchors, and proposes removing a via only when all its attached traces fit
the permission and bounds. It returns up to eight proposals with exact
UUIDs and retained anchors, ordered by affected copper count within each
group. When a proposal forms one branch between two retained anchors, it
includes `neighbor_anchors` for a single-group `routing_repair_start`
request. When all removals fit the same object limit, the response also
gives their union as `combined_region_request`.

Review and optionally edit a proposal's `region_request`, then send it to
`routing_region_prepare` to authorize those exact removals and prepare a
checked candidate. Diagnosis only proposes scope. To choose a candidate,
check the requested connection, full DRC and the rebuilt connectivity.
For a two-stage repair, route the neighbors first by omitting `improve_net`
and using only their nets in `route.nets`. Pass that candidate and the
original target net to `routing_copper_prepare` for continuation. Apply only
the reviewed combined patch.

`routing_repair_start` runs local alternatives without editing the live
board. Supply a `target` net and one to eight `groups` of trace and via
UUIDs explicitly authorized for removal. The lists from
`routing_diagnose.repair.proposals[].region_request.rip_up` are suitable
inputs after review. Include all attached traces in any group containing a
via. The service deduplicates groups and pairwise unions. It tries singles
before pairs and smaller removals first within each tier.

Use `rip_up_region` to bound original copper removals, `neighbor_region`
to bound replacement copper (defaults to `rip_up_region`), and `region`
to bound new target copper. Both routing rectangles must contain
`rip_up_region`. Pass independent builtin settings under `neighbor_route`
and `route`. The selected group determines neighbor nets, and `target`
determines the target net. Include `expected_revision` to bind the search
to the reviewed revision.

`neighbor_anchors` optionally supplies an exact retained pair for a removal
group, for example
`[{"group":0,"from":{"junction":"<uuid>"},"to":{"pad":"R2.2"}}]`.
The zero-based group must contain one continuous branch with no third retained
attachment point, including any via removed from its interior. Endpoints can
also be `{"via":"<uuid>"}` or `{"board_pad":"<uuid>"}`. A junction endpoint
must still have copper attached after rip-up. The router reconnects these
two anchors. Other open connections of that neighbor net remain outside
the trial. Both endpoints and all replacement copper must fit the routing
bounds. A pairwise trial skips combining a constrained group with another
removal on the same net. Trial status and preview report `neighbor_branches`.

`joint_route` optionally adds a joint pass with its own builtin settings
for the same target and neighbor nets. The sequential pass routes
neighbors first and rebuilds connectivity before routing the target.
The joint pass searches within `region` and also checks that all new
neighbor copper fits `neighbor_region`. Both use the exact same removal
set and `rip_up_region`. Each attempt starts from the same detached
snapshot. When enabled, the joint attempt follows its sequential attempt
for each set, and the status and candidate identify their `strategy`.

`max_objects` caps each removal set (1–16, default 12), `max_trials`
counts attempts across all sites and both strategies (1–72, default 24), and
`max_candidates` reserves up to three candidate slots (default 2).
Only complete checks, no new errors, no net connectivity
regression, and fewer opens on the target produce a candidate. Candidates
are ranked by target opens, new warnings, affected objects, board via count
and board trace length. Use measured preview for pad-pair path costs.

`target_launch` optionally adds a straight lead from a named footprint pad on
the target net to one explicit through-via. Supply `from`, `layer`, the via
`position` in board mm, the lead `width`, and optional `drill` and `size`.
The lead and via are inside the target region. In the sequential pass the
launch is staged after neighbor routing, before the target continuation.
In the joint pass it is staged after rip-up and before both nets are routed.
It stays fixed during routing and is previewed and applied as part of the
same checked patch.

`target_launch_search` is an alternative to giving an exact `target_launch`.
Supply a target-net pad and its copper layer, for example
`{"from":"U1.12","layer":"top","radius":1,"max_sites":6}`. Within the
radius (at most 1.5 mm) the worker screens straight leads and through vias
on a 0.025 mm site grid, using the target `route` dimensions after applying
the builtin minimum rules. For each trial group or pair of groups, it
screens sites on a detached copy with those exact UUIDs removed, using
native clearance thresholds. It keeps up to eight sites per group,
shortest lead first, and cycles through the groups before trying their
next sites. The worker tries the routing strategies and ranks candidates
using the complete board checks and path requirements.
With this option, omit `groups` and `rip_up_region` to try an additive
continuation. The `launch_sites` status lists the union of sites that passed
screening even if no continuation succeeds. Each trial, choice,
and preview identifies its exact `target_launch`.
For blocked continuations, pass the finished `search` UUID as
`routing_diagnose.repair.evidence_search` to inspect the corresponding
neighboring copper before authorizing removals.

For two pads competing for the same escape corridor, add
`neighbor_launch_search` with the same fields and supply `joint_route`.
The neighbor pad must belong to a different net with an authorized removal
in the trial. Its group must allow ordinary continuation on that net, so
omit exact `neighbor_anchors` for it. This mode runs joint trials only.
Both site searches use the dimensions from `joint_route`. The neighbor
lead must fit `neighbor_region` and clears the staged target lead and via.
Sites on each pad are spaced apart so a small budget can explore different
escapes. Each pair counts as one trial. Status and preview report the
chosen coordinates as `target_launch` and `neighbor_launch`. The candidate
still needs explicit application.

In paired searches, a checked candidate can also discard vias created by
the trial that DRC marks as useless. The worker checks the resulting board
and pad-pair requirements again and reports any discarded IDs in
`pruned_vias`. Existing vias require explicit authorization. A
`UselessVia` finding includes its via UUID in `objects` for review.

`trace_requirements` adds up to 16 hard requirements measured on each
fully checked repair. Each entry names a pad pair under `path` and may
specify `max_length_mm` and `max_layer_changes`. The anchored path must
exist even when limits are omitted. A trial that closes the target but
misses a requirement is reported with its before and after measurements
and does not publish a candidate. Preview includes those measurements
for retained candidates. This is a per-search contract.

Poll `routing_repair_status` with the returned `search` UUID. It reports
the phase, budget, checked trials, failure samples and the retained candidate
IDs after the worker stops. Set `cancel: true` on that call to request
cancellation. `max_time_ms` (1–300000, default 120000) and cancellation
are cooperative. A* polls at each connection and every 1,024 expansions.
DRC skips checks that have not started and joins checks already running.
In-flight model preparation and plane fill finish before the worker stops.
Trials whose validation has completed remain available on time limit or
cancellation if the source is still current. Edits, save-context changes or
project replacement prevent stale publication. A subsequent search replaces
the previous status while published candidates keep their normal lifecycle.

See [routing service design](routing-service-design.md) for subsequent stages.
The existing `autoroute` compatibility path continues to apply directly.

Declarative `add_components` can select an instance-specific orderable `part`
with non-empty `mpn`, optional `manufacturer` and string `attributes` (e.g.
`LCSC`). Component string `attributes` are separate. Selection requires a device;
the reserved `FOILFERN_DESIGN_KEY` cannot be supplied. Replaying a supplied part
or attribute that differs from the current instance reports a conflict. Omitted
fields preserve current selections. `component_get.assembly_options` exposes
native selected parts. `export_bom.additional_attributes` appends columns to the
project defaults; `LCSC[]` exports the per-part LCSC attribute.

## Local calls without an MCP client

The standalone binary dispatches through the same tool registry and validators:

```sh
foilfern-mcp call server_info '{}'
foilfern-mcp --project /path/to/project.lpp call export_bom '{"additional_attributes":["LCSC[]"]}'
foilfern-mcp --project /path/to/project.lpp call design_preview @design.json
foilfern-mcp --project /path/to/project.lpp batch calls.json --save
```

`call TOOL JSON` accepts inline JSON, `@file`, or `-` for stdin. The default
arguments are `{}`. `batch FILE` accepts a JSON array of `{tool, arguments}`;
`arguments` defaults to `{}`, and `FILE` may be `-` for stdin. The complete file
is parsed before the first call, then calls run sequentially in a shared session.
Each operation retains its usual transaction/undo boundary. A batch is not one
atomic transaction: explicit saves and exports performed before an error persist.

Stdout is JSON Lines, one `{index, tool, response}` per executed operation.
`response` is the ordinary MCP CallToolResult, including structuredContent,
text, warnings and base64 image blocks. Logs and diagnostics go to stderr.
Protocol dispatch errors have `response.isError: true` and an `error` object.
Malformed input/setup errors print a diagnostic and return a nonzero exit code.

The first process locks the project and the workspace. Since API 102
`--read-only` opens the last saved state of the project without a lock, so
another process can look at the board while a long call runs. It leaves the
workspace closed. Edits work in memory, but nothing can be saved.

Use `--png-dir DIR` on `call` or `batch` to save all returned PNGs in a new or
empty directory. Its parent must exist. Never combine this flag with `--png`.
Image indices refer to `response.structuredContent.result.png_paths` instead
of inline image blocks. Other content and image metadata are preserved.
The option only changes local delivery. Request images in the tool arguments
where needed, for example `include_images:true` on a multi-page review.

- A single call writes `000.png`, `001.png` and so on. Supported tools are
  `design_preview`, `design_review`, `render`, `part_create_preview`,
  `part_import` with `dry_run:true`, `docs_query` and `routing_diagnose`.
  A successful tool response without a PNG produces a CLI error and
  creates no directory.
- A batch reserves the directory before executing any calls. It writes
  `000-000.png` for the first image of call 0, `002-001.png` for the second
  image of call 2, etc. Each result gets its own zero-based `png_paths`
  array. Calls without images are unchanged. Later `$ref` arguments see the
  same results as stdout, including extracted paths. Earlier files remain
  available if a later call fails.

By default execution stops at the first failed call. `--continue-on-error` runs
remaining calls but still exits unsuccessfully. Saving is explicit: use the
`project_save` tool or `--save`, which appends a save after successful calls if a
project is open (and emits its result as another JSON line). A failure prevents
this final automatic save. Exit status 0 means every call succeeded and nothing
is left unsaved, 1 that a call failed, and 3 (API 90) that every call succeeded
but project changes remain unsaved and are discarded, with a stderr diagnostic.
No implicit save happens on failure or process exit.

A singleton object `{"$ref":"INDEX#JSON_POINTER"}` in batch arguments selects a
value from an earlier raw `response`. References are zero-based and can address
only completed earlier calls. For example, after a design preview at index 0:

```json
[
  {"tool":"design_preview","arguments":{"version":1,"schematic":"Main"}},
  {"tool":"design_apply","arguments":{"preview":{"$ref":"0#/structuredContent/result/preview"}}},
  {"tool":"project_save"}
]
```

`$ref` singleton objects are reserved in local arguments. Other argument objects
are passed through unchanged. A missing or forward reference fails that call.
`--workspace` and `--project` work before or after the local subcommand. HTTP
serving and local execution cannot be combined. No client, subprocess bridge,
network transport or protocol initialization is required; the SDK peer context
is local plumbing for the same dispatcher. Interactive client requests are not
supported in this mode.

For declarative `add_components`, `library_component` is optional when `device`
is supplied. The device's native component reference is resolved while preparing
the transaction. An explicitly supplied component must still agree with the
device. Omit `device` only for schematic-only components, which must name their
`library_component`.

`library_search` with `exact: true` resolves a unique exact name, device MPN or
UUID (case-insensitive names/MPNs). It returns full element detail in the single
`elements` entry, including matching library parts under `matched_parts` for an
MPN query. An empty query fails; zero matches are `not_found`, multiple matches
are `conflict` with candidate UUIDs. `limit` does not truncate exact resolution
or hide ambiguity. Specify `kind: "device"` when resolving physical parts. Normal
keyword search remains the default. Project library objects take precedence over
workspace objects with the same UUID.

Device detail includes package `models` with UUID, name, STEP filename and an
`available` flag indicating file existence, not model validity. Footprints expose
model IDs plus their native model_position in mm and model_rotation in degrees.
Pad/signal mappings and footprint pad geometry are returned in the same response.

By default `board_legend_list` lists only printed silkscreen text.
`include_values:true` adds nonprinted component values. `printed` follows
the board's silkscreen layer settings. `outside_board` checks the actual
stroke area against the board and cutouts and is null without an outline.
`drc_run.legend_outside_board` lists the affected printed targets separately
from native DRC counts and approvals.

Each entry includes the text's native `uuid` and a complete `target`
(`board`, optional component-instance UUID, text `uuid`). Footprint text UUIDs
identify templates and can repeat across instances; pass the whole `target` to
`board_text_move`. Legacy `board`/`component`/`uuid` calls remain accepted, but
cannot be mixed with `target`. `text` preserves the native attribute template;
`rendered_text` resolves it with the same part/device context as rendering.
`bbox` is the transformed stroke envelope in board millimeters, including half
the stroke width on each side; it is null for empty text. Rotated and mirrored
instance texts are already in board coordinates and are not transformed twice.
`board_text_move` also returns `edit`: the scoped target, component designator,
rendered text, and before/after position, rotation and bbox. An unchanged pose
reports `changed:false` without a journal event or undo entry. A footprint-text-only
edit journals `DeviceTextsChanged {component,texts}` rather than `DeviceChanged`;
mixed device/property edits still use `DeviceChanged`. Scene consumers refresh
the owning device's text without treating it as a moved device.

`board_text_edit` (API 95) adds, changes and removes up to 256 board texts in
one undo step. A new text needs `text` and `position` (its center unless
`align` is given); the defaults are `top_legend`, 1 mm height and a 0.15 mm
stroke, or the board's silkscreen minimum if that is larger. Bottom layers are
mirrored. `change` takes targets from `board_legend_list`, including footprint
texts; `remove` takes UUIDs of board texts only. Each printed text returns
`check` with `clear`, `blocked_by` and the overlapped `courtyards`; texts that
are not clear are applied and named in a warning.

```json
{"add":[{"text":"3V3","position":{"x":22,"y":15}},{"text":"GND","position":{"x":22,"y":5},"layer":"bot_legend"}]}
```

`hide` and `show` (API 101) take designators. `hide` removes the names of these
parts from the board, `show` puts the ones of their footprints back.

`legend_arrange` (API 101) finds clear places for the names of parts which are
already on the board, in one undo step. It uses the search of `pack_legend`:
up to 6 mm around each part, in both directions, clear of mask openings,
courtyards, other texts and the board edge. `parts` limits it, `except` leaves
names out, and locked names stay. `skipped` gives the reason for the parts left
out, such as `unusual_name_field` if a footprint prints its name twice or not on
the layer for names. `placed` lists the new places. `without_place`
lists the names which found none, with what stands `between`. They stay as they
are, or `hide_without_place` takes them off. Where names compete, those of
resistors, capacitors and inductors give way. A place nearer to another part is
taken only if there is no other, and `nearer_to` names that part. With
`hide_without_place` such a name is hidden too, since it would mislead.
`include_hidden` brings hidden names back if there is room for them.

A board layout can contain `legend_placements` without device `placements`.
Each entry contains a complete `target` from `board_legend_list` and `candidates`
(an ordered list of `{position:{x,y}, rotation?}` in board mm). Up to 16 texts and
32 poses per text are accepted. The first clear pose wins. The preview reports
each attempted pose's mask, board-edge/cutout, courtyard and text-overlap checks,
the chosen text and the existing full before/after DRC validation. A chosen pose
includes the same scoped `edit` report, also attached to its semantic diff entry.
Geometry checks use native font strokes and exact DRC regions. Mask and board-edge clearance use the
configured silkscreen clearance. Courtyards fall back to package outlines with
explicit component IDs; devices with neither geometry block the search. This
checks the supplied library geometry, not whether it accurately models a body.
The final board is rechecked after authorized routing repair. No valid pose
blocks apply; the candidate image and evidence remain reviewable. Successful
moves use the normal revision-bound patch, single undo group and replay behavior.

For an already reviewed set of absolute poses, put `"legend_mode":"joint"`
beside `legend_placements`. This accepts 1–256 distinct targets with exactly
one candidate each. Device edits occur first. All requested texts are then
staged in the detached preview, so labels can trade places without an
intermediate collision. Each report includes `mode:"joint"`, its proposed
text and edit, one attempt, and the final geometric checks on the complete
layout. Both targets of an overlapping pair can fail. Check the whole
preview's `applicable` flag before applying. A failed preview leaves all
original poses in place. The default `"legend_mode":"search"` still tries
ordered alternatives one target at a time under the 16-text limit.

`plane_add` without `outline` copies the board's one closed outer contour,
including native arcs and footprint-provided board contours. It refuses missing
or multiple outer contours and asks for explicit vertices. Native cutouts stay
separate and are subtracted by the ordinary plane fill. The editor's interactive
automatic drawing gesture still uses the upstream enclosing rectangle.

`jobs_configure` creates or updates native output jobs using `step`, `interactive_bom`,
`schematic_pdf`, `board_assembly_pdf` or `board_rendering_png` presets. New jobs
require a preset; provide a stable `name` for replay. Omit `job` to upsert by
that name, or use an existing exact name/UUID to update or rename it. Existing
UUIDs, forward-compatible options, job order and unspecified settings stay
intact. A supplied preset asserts the existing content type instead of resetting
custom settings. `output_path` supports native placeholders and validates the
exporter's extension. `board` selects one board for STEP, interactive BOM
or board graphics.

The `interactive_bom` preset creates a standalone HTML board and parts
viewer for each selected board and assembly variant. The native defaults are
the first board and all variants. Use an output template such as
`review/{{BOARD}}_{{VARIANT}}.html` to keep them distinct. The same core
selection and substitution code handles previews and generation.
`custom_attributes` adds ordered attribute columns to the value/MPN and
package fields (for example `["MANUFACTURER"]`). Supply `[]` to clear them.
`show_fabrication:false` initially hides fabrication drawings in the viewer.
View controls affect only the initial presentation. They do not change the
assembly variant, the project's BOM data or the board artwork.

For a single-sided placement review, use for example
`{"name":"Placement","preset":"board_assembly_pdf","side":"top","include_values":false,"output_path":"placement.pdf"}`.
`side` chooses the views of a new assembly or rendering job (`top`, `bottom`,
or the default `both`). On an existing job this asserts the set of views,
based on page mirroring. A mismatch fails without dropping any pages.
`include_values:false` removes the schematic or assembly value layers.
Name fields remain visible, including name fields formatted as a net or value.
`include_values:true` restores missing layers with the native default colors
on the schematic or on each side with a board name layer. Existing colors
stay intact. Neither option changes project artwork or component values.
Identical configuration produces no mutation. Changes use ordinary revision
checks and one undo group. `jobs_list` stays compact by default; `job` filters by
exact name/UUID and `include_settings:true` returns complete native settings.
Ambiguous names are rejected in listing, configuration and execution. Exporting
files remains a separate `jobs_run` operation.

The SDK is rmcp 3.10.0. Transport acceptance explicitly covers legacy
`initialize` with MCP 2025-11-25 and modern `server/discover` with MCP 2026-07-28
over stdio and HTTP. Both expose the same complete deterministic tool catalog.
Application project handles remain shared across HTTP requests and clients.
Local CLI calls still dispatch through the registry without a protocol handshake.
Deferred insertion of tool definitions into a model's context is a client/host
concern, as described in the official client best practices; no server tool
profiles or session-based tool activation are provided. Schema or response
reductions require a separate agreed change.

For a close-up of a footprint, use the pad positions from `board_get` and
give `render` a rectangle in board millimeters, for example
`{"board":"0","side":"top","image_region":{"min":{"x":14,"y":8},"max":{"x":24,"y":14}}}`.
Keep the same rectangle for `bottom` or `both`. Mirroring happens after
selecting the area. The image keeps its aspect ratio and any padding
contains only the background. The crop does not change board data or the
scope of checks.

Set `copper_layer:"top_cu"` to show a single copper layer, including pads
and vias on that layer, without air wires, labels or zone outlines. The
layer must exist in the stack. The response names its canonical ID in
`images[0].copper_layer` with `layer_selection:"single_copper_layer"`.
Since API 93 pours on that layer are drawn translucent, so traces and pads
stand out from the plane around them.
The viewing direction remains independent. For instance, inspect
`"bot_cu"` from the top to align its coordinates with a top copper image,
or set `side:"bottom"` for a mirrored view. A single layer conflicts with
`side:"both"` and schematic selection. The filter only changes this
render, uses the current scene's plane fills and does not run DRC.

`render.result.images` identifies each attachment and orientation. Board renders
respect saved layer visibility and hide nonprinted component values by
default. Board layout previews and before/after images follow the same
defaults. Set `show_values:true` in `render` to see both value layers or false to hide
them. `images[0].value_layers` lists those shown in an ordinary board view. `side:both` keeps one layer overlay
viewed from top, with `view:layer_overlay` and `side:both`; it does not return two
physical surface renders. Bottom views explicitly report mirroring. Acquired-part
preview images show actual mapped pin numbers and package pad names, retain full
labels, and identify rotation/mirroring. `symbol_pin_numbers` and
`pin_number_mapping_complete` expose the mapping used; unmapped labels stay blank
and yield a warning/partial result. Generic library previews without device
context keep their upstream placeholder semantics.

The PNG from `render` includes `images[0].mm_to_px`. The same field is
available under `design_review.render.images[0]`. It is an affine matrix
`[a,b,c,d,e,f]` in SVG order. For a symbol pin from `schematic_get` or a pad
from `board_get` at `(x,y)` millimeters, the image coordinates are
`(a*x + c*y + e, b*x + d*y + f)` pixels from the top left. The transform
includes the fitted margin, Y direction, crop offsets and any bottom-side
reflection. Apply no additional flip. Keep only points inside a requested
crop. When displaying a resized PNG, scale the image and its overlay together.
Use the transform returned with each image, since content changes can move
the viewport even at the same image dimensions.


### Routing check categories and status

`validation.before` and `after` cover full-board **unapproved** DRC messages,
not only the edited nets. `errors = non_connectivity_errors +
missing_connection_errors`; `copper_errors` is a subset of non-connectivity
errors. `warnings` are separate. `unrouted` counts all physical air wires,
including approved missing-connection findings; placement may separately exclude
new unwired devices from the per-net regression comparison.

`finding_delta` contains `errors`, `non_connectivity_errors`, `copper_errors`,
`missing_connections` and `warnings`. Every category reports `before`, `after`,
`added`, `resolved` and `unchanged`: `before = resolved + unchanged` and
`after = added + unchanged`. Matching uses native approval identities and retains
message multiplicity, independent of translated text. Missing-connection identity
tracks edges of the rebuilt air-wire tree: a different tree can replace an edge
without worsening connectivity. Per-net `connectivity_progress`, improvements
and regressions remain the evidence for that question. Changing an approval can
remove a finding from this unapproved scope without removing physical geometry.

The existing `new_error_count`, `resolved_error_count`, and sampled `new_errors`
refer to **non-connectivity** errors. For example, routing one open connection
can yield `errors: 1 -> 0`, `resolved_error_count: 0`, and
`finding_delta.errors.resolved: 1`, with the latter resolution identified in
`finding_delta.missing_connections`. `new_warning_count` and the error counts
are not truncated; lists contain at most 50 distinct identities. A repeated
identity can represent more than one counted DRC message.

`drc_status` is `incomplete`, `errors_present`, `warnings_only`, or
`no_errors_or_warnings`. It describes the after-check's unapproved errors and
warnings, excluding hints. `drc_clean` explicitly means a completed after-check
with **no unapproved errors**; warnings may remain. `acceptable` separately
means the patch passed its applicable mutation/netlist/requirement/connectivity
gates; an inherited error does not automatically make a local patch unacceptable.
Neither flag establishes manufacturing readiness or electrical intent coverage.
If either check is incomplete, `finding_delta` is `null` and
`resolved_error_count` is zero, since absent evidence cannot prove resolution.
Observed new findings remain available; inspect `ran`, `complete` and
`check_failures` on both checks before relying on a comparison.


### Local schematic discovery

API 63 adds the embedded `foilfern://guides/schematic-design` workflow and
`foilfern://examples/rc-lowpass` document. Local clients read the same content
with `foilfern-mcp guide schematic` and `foilfern-mcp guide rc-lowpass`.
`foilfern-mcp tools` returns the complete generated tool catalog, argument
schemas and server instructions; an exact tool name selects its schema.
These discovery commands require no workspace or project. Initial placement
is a draft; schematic creation guidance directs callers to compose parts,
fields and automatic local wire groups together, then inspect the image,
review annotations, check ERC and save.

### Layout metrics and artwork review

API 64 adds whole-page `metrics` to `schematic_review` (see the schematic
review section) and extends annotation review to drawn symbol artwork. New
finding kinds are `symbol_artwork` in `annotation_overlaps` and
`wires_through_symbols` in `metrics.defects`. Callers that switch on finding
kinds should treat unknown kinds as readability issues.

### Assembly state and library diagnostics

API 65 adds `do_not_populate` (DNP). `design_preview` accepts it as an initial
boolean on `add_components` and as a managed `{expected, set}` field on bound
`components`; `component_update` accepts a boolean. true removes the component
from every assembly variant; false populates its selected device in all
variants. `component_get` reports the current state. Per-variant assembly
choices remain available through raw mutations.
`library_rescan` and `library_install` return `skipped`: library and element
directories the scan could not index, each with `path`, `kind` (`null` for a
library directory) and `reason`. Any skipped directory makes the outcome
`partial` with a warning; previously these were only logged to stderr.
Element directories without the element marker file are still only logged.
`design_preview` lists reviewed components whose placed pins are off the page
grid in `off_grid_pins` (`component`, `pins`) with a warning. It does not snap
them: explicit wire paths refer to absolute pin positions. Since API 91 an
entry also carries `move_mm` (`x`, `y`) when every pin of the component
shares one offset: moving the part by it puts all its pins on the grid.

### Pin anchors

API 66 adds `anchors` to `design_preview`: `{component, pin, target,
distance?, wire?}` places a newly created `add_components` part so that its
`pin` faces the fixed `target` pin (`key.pin`) on the target pin's outward axis.
The part is rotated in 90° steps, its name and value fields are arranged
upright beside the body, and the distance grows in grid steps (at most 12)
while the part, its fields or the straight connection touch other items. When
both pins share a net and neither is in `wire_groups`, a straight wire with the
net label one grid step from the lower or left pin connects them; the default
distance leaves room for that label. A single-pin stub at the target is
replaced; other wiring at the target pin is an error. The diff reports
`anchor_position` with position, rotation, distance and whether it was wired.
Anchors are initial placement and do not move existing parts on replay.

Since API 93 a bank (several anchors at one target, across, without a
`side`) that cannot place a later member on its default side is placed
again, whole, on the other side of the wire; only the placed attempt is
reported. When neither side fits, the error gives both sides. A failed
anchor names what blocked its nearest and its farthest attempt separately
(`at 10.16 mm C2; at 40.64 mm net GND wiring of C5`), and no longer names
earlier bank members whose pins merely sit on the shared wire.

### Explainable previews

API 67 adds two fields to schematic `design_preview` results.
`layout_metrics` holds compact page measurements `after` the preview and
`before` it when the page exists (`defect_count`, `wire_length_mm`, `bends`,
`crossings`, `labels`, `split_nets`, `pin_span_mm`, `unwired_pins`,
`off_grid_anchors`), plus `defects` lists when the result has any. A preview
that adds defects returns `partial` with a warning. `connectivity` lists every
net of a reviewed component with at least two placed pins on the page: `drawn`
is `continuous` (one wire segment holds every pin), `split` (several segments,
normally joined by labels) or `unwired`, with each segment's pins and label
count and any `unwired` pins.

Since API 93 a wire group without a clear route is tried again after the
other groups of the document: the labeled stub of a later group's pin
(the SCL pull-up beside an SDA route) disappears when that group draws its
wire. Only a group that still has no route fails.

Placement and routing failures now name what is in the way. A wire group
without a route reports the nearest unconnected pins and the symbols, fields,
wiring of other nets or page notes on their direct one-corner routes. An anchor
without a clear position reports the distance range tried and the items its
part, fields or straight connection touch.

API 68 adds `orientation` (`inline`, `across`) and `side` (`up`, `down`,
`left`, `right`) to `anchors`. An across part's facing pin lies on the straight
wire from the target pin and points back at it from `side` (default below
horizontal pins, right of vertical pins); its fields move to the side away
from the target. Anchors sharing a `target` must be across, use one side and
be created in one document; they are placed in document order, each beyond
the previous one, and joined to the target by one wire carrying the net label
on its first stretch. `anchor_position` reports the orientation.

API 69 adds opt-in `auto_layout: true` to schematic design documents. Supply
one positioned component and one or more unpositioned support components
in `add_components`. The planner uses their `connections` to create missing
nets. On an empty sheet with explicit positions this also works when `add_nets` and net
renames are omitted. It keeps separate labeled stubs on the exact net `GND`. Each support
component has one non-ground connection or two on distinct nets for a
series part. Every branch must lead to the fixed part. API 69 and 70
accept at most one series part.
Only the fixed part may specify rotation. Omit `assign_only`, `anchors`,
`wire_groups`, `block` and `board_layout`. Use explicit topology for other
circuits. Existing documents default to the previous placement behavior.

API 71 allows several independent series parts. Each must share a net
with the fixed component. Two series parts cannot share a non-ground net.
For example, each converter channel can have its own inductor between
a switch node and a feedback net, with a capacitor to GND on the latter.
With multiple series parts the planner prefers their less populated ends.
Direct two-pin shunt nets on the fixed component fan
out to rows ordered by physical pin position. The planner routes each
connection after placing the row. These internal rows need no explicit
anchor or path input. Use explicit topology for chains of series parts.

API 72 can reverse individual series parts around obstacles. The planner
tries the preferred directions first, then combinations in order of
increasing reversals. For up to four reversible parts every combination is
eligible. For larger sets the planner tries single reversals of the first
14 eligible parts in document key order (or all if fewer), then reverses
all eligible parts together. These choices do not affect electrical pin
assignments. A shunt at a reversed part's near pin hangs across the gap.

For each choice the planner tries the default branch side and its
reflection for transverse branches or rows. With multiple series parts,
search stops after the first direction set yielding a layout with no
blockers, defects, annotation overlaps or crossings, after evaluating
both sides when applicable. The maximum is 16 direction sets and 32
detached previews, sharing the request budget and revision. A single
series part retains its previous exhaustive search of up to four previews.
Only the winning patch is published. The result includes `auto_layout.selected`
(a zero-based index) and `auto_layout.candidates` in trial order. Each entry
contains an error or a score. Lower scores win lexicographically by blockers,
page defects, annotation overlaps, crossings, total wire length in micrometers,
bends and off-grid junctions plus labels. The first equal candidate wins.
The regular diff and review findings describe the winner. Review it before
apply, since a best available placement can still have defects.

API 88 draws parts without a support role with labels instead of rejecting
the document. A connector or other part whose non-ground connections are
not one net or two distinct nets keeps its automatic placement and gets
a labeled stub on each pin. Its pins join neither anchors nor the
inferred wire groups. A one-IC board with headers can then be described
by the fixed IC position and the `connections` of each part. When no
candidate can place a support part, the planner labels the part named by
the failed anchor in `error.details.anchor_conflicts[].failed` and infers
the layout again without it. Each part falls back at most once. Parts
placed before it in a bank keep their wires. `auto_layout.labeled` lists
each labeled part with `reason` `no_support_role` or `no_clear_anchor`,
plus the placement error. A fallback adds a warning. `candidates`
includes the trials of every pass. Since API 89 an inferred single inline
part without room along its pin first hangs across the wire, on the
default side and then the other, before it falls back to labels. The
diff reports the orientation used. Explicit anchors keep their requested
orientation.

API 90 no longer rejects common support topologies. A two-net part
between two nets of the fixed part, such as an I2C pull-up or a boot
switch, hangs at the pin of the net with fewer pins on the page (then
fewer fixed pins, then name order); its other end keeps a labeled stub
and stays out of that net's inferred wire group. A crystal with one load
at each end is still drawn as a series part. Several pads of a support
part on one net count as one connection, so a four-pin tactile switch is
a shunt and the extra pads get labeled stubs. When two series parts
would share a net, the first in key order keeps the series role and the
later one is labeled with `reason` `shared_series_net`. A branch that
reaches the fixed part only through labeled parts (for example CC
resistors on a connector-only net) is labeled with `no_path`; a branch
with no connection to any other part still rejects the document. New
parts with a position are created before automatically placed ones, so
automatic placement avoids the fixed symbol.

Also since API 90, inferred banks of across parts at neighbouring pins of
one symbol edge hang away from each other: each takes the side of the
larger gap to the next anchored pin on that edge, in both reflections. An
across part never leaves another of its pins on its straight connection;
a part such as a tactile switch, with two pins on the facing edge, is
mirrored when that moves the second pin beyond the end of the wire, and
inferred banks place parts with more pins last. When an inferred wire
group between pins cannot be drawn, those pins keep labeled stubs, the
net is listed in `auto_layout.unwired_nets` with the routing error and a
warning names it. New parts without an anchor (connectors and labeled
fallbacks) do not block anchor placement; afterwards they move with their
own stubs, a `no_clear_anchor` fallback to the free space nearest the pin
its anchor targeted, the others to the first free row position. Other inference errors, such as a
branch with no path to the fixed part, still reject the document.

Since API 93 `auto_layout` accepts several positioned components. Each is
the fixed part of its own support circuit: every other part belongs to the
positioned part it reaches first through nets other than GND (in key order
on a tie), and each circuit is inferred as before. Their candidate plans
are combined by index, each reflection together. Nets that join positioned
parts keep labels. Only positioned parts may have a rotation. A USB-C
receptacle and its ESD array can then both be placed, with the CC
resistors anchored at the receptacle instead of labeled with `no_path`.

Since API 91 the planner infers a wire group only when it includes a pin
of a support part. Pins of the fixed part alone, such as DP1 and DP2 of a
USB-C receptacle around a pin of another net, keep labeled stubs. A loop
between them would read as if it joined the pins in between. An
inferred shunt to GND hangs below a horizontal pin. When every part
anchored at a target is such a shunt, and its net also has the bottom pin
of that symbol edge (EN below VIN of a regulator), the shunts move to that
pin. Hanging down then leaves the other pins of the net free for their
wire. A support part whose inferred group reaches other pins of the same
edge stays beyond the labeled stubs of the pins in between, so the group's
wire runs outside them. An inferred inline shunt at a pin at most two grid
steps from another single inferred shunt on the same edge (CC1 and CC2
pull-downs, NRST and BOOT0) would touch that part's fields. Such a run of
pins becomes a staircase: every part in it hangs across on one side, down
from horizontal pins and right from vertical ones, the other side in the
reflected plan. The pin nearest that side goes first. Each next part
starts two grid steps beyond the previous one, so it stands outside the
earlier parts and its wire does not cross them. Neighbouring across shunts
without an inline one keep hanging apart. A new part without an
anchor that shares a net other than GND with a pin of the fixed part
moves to the free space nearest the first such pin rather than to a row.

Before scoring a newly wired candidate, the planner can slide overlapping
net labels along lines of the same segment. It limits this repair to newly
drawn segments, keeps wire geometry fixed, and reports the segment and label
IDs in a `label_position` diff entry. Explicit layout requests skip this step.

API 70 adds read-only `design_review`. Pass `schematic` (name, index or
UUID, default first sheet) and optional `width`, `height` or `image_region`
as for schematic rendering. A crop only affects the PNG. The tool checks the
current revision in memory. Inspect `unsaved_changes` or reopen the saved
project to check what persisted.

- The result extends the full-page `schematic_review` payload with `page`,
  `components` (values, library component UUIDs, default device UUIDs and
  symbol poses) and `connectivity`. The latter lists pins by drawn segment,
  label counts and unwired pins, including single-pin nets. A continuous
  segment here covers only the selected sheet.
- `erc` covers the project. It includes unapproved error, warning and hint
  counts, approved count, metadata gaps, up to ten unapproved messages in
  severity order and the omitted count. Incomplete metadata and partial
  layout reviews propagate warnings and partial status. Unlike `erc_run`,
  this check leaves the approval list unchanged. A complete response means
  the check ran. Inspect the counts and limitations before accepting a design.
- `render` contains image metadata. The MCP response includes a PNG image
  block. Local `call design_review` and `call render` accept `--png FILE` to
  create a new file, remove the inline image and return `result.png_path`.
  An existing path fails without overwriting it. Batch images stay inline
  unless `--png-dir DIR` is supplied.

### Review multiple schematic pages together

API 77 accepts `schematics` in place of `schematic`. Select 1–64 distinct
pages by name, UUID or string index. The tool resolves the whole list
before rendering. Blank, missing or duplicate selections fail the call,
including two different selectors for one page. No pages are modified.
The project is checked once at its current revision.

```json
{
  "schematics": ["Power", "Control"],
  "check_export_fields": true,
  "include_geometry": true,
  "include_images": true,
  "width": 1600,
  "height": 1200
}
```

Read `erc` and `unsaved_changes` once at the top level. Each entry in
`pages` follows the requested order and carries the single-sheet results,
including `components`, `connectivity`, `metrics` and `layout_outcome`.
The latter covers the page checks alone. Page warnings name the affected
sheet. Any partial page or partial project ERC makes the call partial.

The following options work on both single and list requests.

- `include_geometry:true` adds the complete `schematic_get` result under
  `geometry`, including pin and wire endpoints. Defaults to false.
- `include_images` defaults to true for a single page and false for lists.
  Set it to true when passing width, height or a crop. Without images,
  `render` is omitted. In lists, `pages[i].render.images[0].index` points
  into the zero-based sequence of image blocks in the response. The
  total limit is 67,108,864 pixels after dimension clamping and 32 MiB of
  encoded PNGs before base64. Split a larger review into smaller lists.
  Local `--png` accepts one page. For multiple images use `--png-dir DIR`
  or leave them inline.

### API 77 — explicit land patterns and independent checks before installation

In `part_create_preview`, `no_connect` names physical pads left electrically
isolated. Each remains in the footprint with a null device mapping and no
schematic pin. Verify it with `null` in the `part_validate` reference.
Use `grid.omitted` for positions with no ball and no land. Both use the same
comma and rectangle syntax as `signals[].pads`. Coordinates retain the full
grid origin. Assigning an omitted site or giving a site multiple meanings
is an error. For example, with `rows:"AC"` and three columns, `omitted:"A1"`
in the grid and `no_connect:"C1"` at the top level leave four positions
for signals. The preview has five pads including C1.

For a ball grid, `grid.paste_mm` is the circular aperture **diameter**.
For example, copper of 0.20 mm and an aperture of 0.18 mm give a
native solder paste inset of 0.01 mm per side. The diameter must fit
the mask opening and produce a whole-nanometer inset. Omitting it
keeps board-dependent automatic paste reduction. Confirm the finished
aperture in the paste export against the intended stencil process.

To check a new part before committing any library elements, put an
independent [`part_validate` reference](#api-75--compare-a-part-with-a-datasheet-reference)
in the top-level `reference` field of `part_create_preview`. Use the same
exact MPN, variant and indexed PDF. This checks the generated native
mapping and copper using the same code as a reopened part. Inspect
`result.validation`. With a supplied reference only a complete match
includes `result.apply`. Missing dimensions, unbound part numbers and
differences return a partial review. By default a single preview includes
both drawings. Apply repeats the
check and includes the reference in its digest. Neither call stores the
reference in the project. Use `part_validate` with `save_reference:true`
for later replays.

For several new devices, send `part_create_preview` a `parts` array with
1–64 complete specifications. Keep every detail, including each document
directory, inside its own item. Grid and explicit footprints can share a
batch. Set `include_images:true` to inspect new drawings. It defaults to
false for a batch and true for one top-level specification. Turning it off
skips PNG rendering and leaves the checks, mappings and digests unchanged.

- The preview checks the set for duplicate and existing identities.
  Consecutive requests in one batch share a document index when the
  directory matches. Each cited original still undergoes a hash check.
- `result.parts` keeps input order. For visual batches each row's
  `image_indices` identifies the symbol and footprint PNGs in the response
  image list (zero-based). The combined PNG budget is 16 MiB. Use smaller
  batches for detailed visual review.
- Inspect the mapping, native checks and any `validation` in every row.
  An incomplete reference or mismatch gives a partial review of the set
  without an apply argument. Invalid inputs and identity conflicts reject
  the request. No library elements have been written.
- After review, pass the **whole** batch preview's `result.apply` unchanged
  to `part_create_apply`. It already contains all `parts` in order. Apply
  opens a fresh document index and rechecks the supplied evidence.

For separate single-device previews, pass their unmodified `result.apply` objects to
`part_create_apply` in a single `parts` array (1–64 items). Omit the
top-level `spec` and `digest` in this form. In a CLI batch, two preceding
reviews can supply the arguments directly.

```json
{
  "tool": "part_create_apply",
  "arguments": {
    "parts": [
      {"$ref":"0#/structuredContent/result/apply"},
      {"$ref":"1#/structuredContent/result/apply"}
    ]
  }
}
```

Review the individual previews first. The server verifies all evidence,
checks identities against a fresh library scan and stages the entire set
in one filesystem transaction. A stale digest, duplicate device or
conflict blocks the set. Results appear in input order under
`result.parts`. A failed index refresh after saving reports a partial
result with `installed:true`. Retry `library_rescan` in that case.
Single-device requests keep the original argument and result shapes.

For a leaded part, module or a package with a thermal pad, use
`footprint` in place of `grid`. This example illustrates a synthetic
package with four terminals and one exposed pad.

```json
{
  "document": "vendor", "sha256": "<indexed PDF hash>", "pages": [1,2],
  "mpn": "TEST-5", "manufacturer": "Test", "variant": "Test Package",
  "prefix": "U",
  "footprint": {
    "body_mm": [4,4], "marker_mm": [-2.7,1.4],
    "lands": [
      {"pads":"1:2","at_mm":[-2,0.6],"step_mm":[0,-1.2],"size_mm":[1,0.5],
       "radius_mm":0.05,"mask_margin_mm":0.05,"paste":0},
      {"pads":"3:4","at_mm":[2,-0.6],"step_mm":[0,1.2],"size_mm":[1,0.5],
       "radius_mm":0.05,"mask_margin_mm":0.05,"paste":0},
      {"pads":"EP","at_mm":[0,0],"size_mm":[2,2],"thermal":true,
       "mask_margin_mm":0.05,"paste":{"columns":2,"rows":2,
       "pitch_mm":[1,1],"size_mm":[0.85,0.85],"radius_mm":0.05}}
    ]
  },
  "signals": [
    {"name":"IN","pads":"1","side":"left","role":"input","required":true},
    {"name":"GND","pads":"2,EP","side":"left","role":"power","required":true},
    {"name":"OUT","pads":"3","side":"right","role":"output","required":true},
    {"name":"VCC","pads":"4","side":"right","role":"power","required":true}
  ]
}
```

Coordinates refer to land centers in millimeters, with the body centered
at the origin in top view and positive Y up. `step_mm` advances in the
order of the pad list. Use ascending numeric ranges or comma-separated
identifiers. List a pad on several rows for split copper and assign it to
one signal only. Check both `pad_count` and `physical_pad_count`.
Rectangular bounds of distinct pads must be disjoint. Sites of one pad
may touch. `marker_mm` draws a 0.30 mm diameter dot. The courtyard extends
0.25 mm past the combined body and copper bounds on both sides.

For a single continuous terminal with integral fingers, add
`"join":["EP"]` inside `footprint`. Use the same pad identifier on the
body and the fingers. The first rectangle supplies the routing anchor
and pad function. All its rectangles must form one outline without
holes, overlaps or corner-only connections. Use square corners, the
same nonnegative mask margin and explicit paste settings. Numeric
insets must be nonnegative. The generator keeps each stencil aperture
as a separate polygon. The resulting custom SMT pad has one anchor
for air wires and routing. Separate sites still get separate anchors
when omitted from `join`.

Inspect `custom_outline` in `library_element`. Vertices are in pad-local
millimeters, with the origin at the routing anchor. For `part_validate`,
supply the rectangles from the drawing as a list in the pad reference.
A single custom pad must match their entire boundary exactly, including
the positions of the fingers. No coordinate tolerance is applied to
that boundary. See `copper.exact_joined_outlines`. Ordinary split pads
retain their one-to-one site comparison and tolerance. Confirm the
separate mask and stencil output before fabrication.

- A positive `mask_margin_mm` expands each edge. A positive numeric
  `paste` shrinks each edge. Use `0` for a 1:1 aperture, `"auto"` for
  board settings, or `"off"` to disable paste. A centered plated drill
  uses `hole_mm` with `paste:"off"`. Drill geometry needs separate review.
- For an SMT pad with unequal X and Y insets, give the overall rectangular
  `mask_mm:[width,height]` in place of `mask_margin_mm`. The top mask uses
  a filled rectangle and the largest uniform native opening contained
  inside it. The two shapes form one opening of the requested dimensions.
  Check `mask_window_count` and the exported mask. A single centered paste
  window can use `columns:1`, `rows:1` and `pitch_mm:[0,0]`.
- An array of stencil windows disables pad-driven paste and creates filled
  polygons on top solder paste. Check `stencil_window_count` and inspect the
  paste export. The native checker can report missing pad-driven paste on
  these lands. Polygons are independent of later pad moves and resizing.
- Coordinates and half sizes must fit integer nanometers. A footprint
  accepts at most 1024 physical sites and 4096 explicit stencil windows.
  The generator checks rectangular bounds. Review contours, clearances,
  mask webs, printed apertures, pin-one direction and assembly requirements.

For a discrete part with an existing vector symbol, add
`"symbol_template":{"symbol":"<symbol UUID>","pins":{"K":"C","A":"A"}}`.
Map each signal name to a distinct pin name in the source symbol. Both
sets must be complete. Check the symbol with `library_element` first and
use artwork you have permission to reuse. The preview copies artwork and
pin geometry from the selected project or workspace symbol. Source files
are unchanged. Pin positions override `side`. Labels on the schematic
are hidden by default for these templates. Set `show_signal_names:true`
inside `symbol_template` to display the new signal names. The preview
includes the source UUID and hash. A source change invalidates the apply
request. Installation creates an editable, independent symbol.

### API 76 — create a ball grid device

When an exact part has no usable CAD, read the indexed PDF with
[`docs_query`](#api-74--project-datasheets) and inspect the original
ordering table, pinout and land pattern. The caller interprets those
drawings and chooses electrical roles and required connections.
Creation uses local files only. It never schedules OCR or fetches a PDF.

Pass the following shape to `part_create_preview`. This synthetic example
skips row B. Replace the sample values with evidence for the chosen part.
Supply `directory` if the project containing `docs/` is not open.

```json
{
  "document": "vendor",
  "sha256": "<PDF SHA-256 from docs_query>",
  "pages": [1, 2],
  "manufacturer": "Test",
  "mpn": "TEST-6",
  "variant": "WLCSP-6",
  "grid": {
    "rows": "AC", "columns": 3, "pitch_mm": 0.5,
    "body_mm": [2.0, 1.5], "copper_mm": 0.24, "mask_mm": 0.33
  },
  "signals": [
    {"name":"VDD","pads":"A1:C2","side":"left","role":"power","required":true},
    {"name":"IO","pads":"A3","side":"right","role":"inout","required":false},
    {"name":"GND","pads":"C3","side":"right","role":"power","required":true}
  ]
}
```

- Use a rectangular array of up to 1024 sites with
  uniform pitch. Read the grid from the top, with rows in the supplied
  order and columns numbered from 1 at the left. The origin is the body
  center. Enter body width then height, circular copper diameter and
  NSMD opening diameter in mm. The example gives 0.045 mm radial
  expansion. Paste is automatic and the courtyard margin is 0.25 mm.
- Assign every populated ball exactly once, including isolated pads. `A1:C2` covers A1, A2, C1 and C2 for
  these rows. Use commas to combine ranges or single balls. Group only
  electrically common contacts. Each group becomes one schematic pin
  in input order on its side. Roles are `passive`, `power`, `input`,
  `output`, `inout` and `opendrain`. Set `negated` for active-low signals.
  Irregular lands and STEP generation are outside this grid tool's scope.
- Inspect both PNGs, the expanded `mapping`, native `checks` and
  `assumptions`. Errors prevent creation. Preview writes no library.
  Pass the returned `result.apply` unchanged to `part_create_apply`,
  including across CLI calls in the same workspace. Apply rechecks the
  spec, PDF hash, pages and workspace. It commits the symbol, component,
  package, device and any missing categories together in the local
  `CreatedParts.lplib`. The manufacturer and MPN determine stable IDs.
  Repeating creation cannot replace existing elements.
- Verify independently with [`part_validate`](#api-75--compare-a-part-with-a-datasheet-reference).
  Copying the generated map into the reference would hide transcription
  errors. Bind the exact MPN via `docs_sync` if the index covers only a
  family. Use `library_edit_preview` and `library_edit_apply` for edits.
  Creation leaves the circuit untouched. Use the returned `add_component`
  with `component_add` or reuse the part through `parts_acquire`.

### API 75 — compare a part with a datasheet reference

`part_validate` compares a device with evidence extracted by the caller.
It does not interpret PDFs, infer a pinout from CAD, call a model or change
the circuit or library. A reviewer or an agent reads the manufacturer's
tables and drawings. The same reference can be checked after each edit.

1. Acquire the device and [index its documents](#api-74--project-datasheets).
   Use `docs_query` with `part` to find evidence. Use `document` instead for
   an exact index ID, even when a part alias selects a different revision.
   Hits include the original PDF's `sha256`. Check the ordering code and
   drawing revision on the original pages, especially if several variants
   share a datasheet. Never use the imported mapping as its own reference.
2. Call `part_validate` with the device UUID, original PDF evidence and
   optional `directory` (defaults to the open project). For packages with
   several footprints, pass the desired `footprint` UUID. The example uses
   synthetic data. Replace the ID, hash and measurements with actual evidence.

```json
{
  "device": "<device UUID>",
  "save_reference": true,
  "reference": {
    "document": "vendor",
    "sha256": "<PDF SHA-256 from docs_query>",
    "mpn": "TEST-123",
    "variant": "Package A, drawing 7",
    "pin_pages": [1],
    "pins": {"1":"A","2":"B"},
    "land_pattern": {
      "page": 2,
      "rotation_deg": -90,
      "tolerance_mm": 0.001,
      "pads": {"1":[0,1,0.8,0.4],"2":[0,-1,0.8,0.4]}
    },
    "notes": "The top-view drawing and footprint use the same origin."
  }
}
```

3. Inspect `differences`, `unchecked`, `scope` and warnings. An eligible
   local library with complete pin coverage and copper differences can
   return `result.library_edit_preview` as input to the tool of that name.
   Review the consequences for all shared devices and apertures before
   applying any edit. Project copies take precedence in validation and are
   unaffected by workspace library edits.
4. Repeat with just `device` and the same project and footprint selection.
   `save_reference:true` writes `docs/analysis/part-<device>-<footprint>.json`
   immediately, independent of project save and undo. Different existing
   bytes are preserved. Review that file explicitly to change the reference.
   Inline evidence takes precedence for a one-off check. Without evidence,
   `needs_reference` lists orderable MPNs and matching indexed documents.

Pin keys are exact native package pad names. Values are case-sensitive
component signal names or JSON null for an explicitly unassigned pad.
Record any interpretation of unnumbered exposed pads in `notes`.
`land_pattern` is optional. Its arrays contain center X, Y, copper width
and height in millimeters in drawing axes. Rotate the native footprint
counterclockwise about the shared origin in multiples of 90 degrees,
with Y upwards. No mirroring, translation or automatic best fit occurs.
The tolerance applies independently to each measurement. It describes the
comparison precision, without implying any manufacturing tolerance.

For a split land, supply all its physical sites under the same package
pad, for example `"9":[[-1,0,1.3,1.3],[1,0,1.3,1.3]]`. Use a list of 2–1024
rectangles with distinct centers. The order is irrelevant. Every site
must have exactly one matching counterpart within tolerance. A single
rectangle covering several physical sites is incomplete. Inspect
`copper.checked` for the logical pad count and `copper.sites` for the
physical count. Split-land differences have no automatic edit proposal.

If the package drawing is distributed separately, set `document` and
`sha256` inside `land_pattern` and cite its own `page`. Bind the exact
MPN to both sources in `docs_sync`. Validation checks both originals,
including on replay and between creation preview and installation.

Missing evidence, a missing exact MPN binding in the index, or unsupported
geometry can produce `incomplete`. Differences and incomplete coverage
return a partial outcome. Changed PDF hashes, mismatched orderable MPNs
and out-of-range pages reject the call. A `matches_reference` result
covers only the reported measurements and names. The caller still needs
to verify the transcription, variant choice, symbol, electrical roles,
pad contours, mask, paste and model. Keep different package drawings
separate and report uncertainty about which one applies.

#### Replay saved part checks together

Pass `devices` to `part_validate` to check a list in one session snapshot.
Use a UUID for a device with a single footprint or select a specific
footprint by UUID. The following request replays saved evidence without
writing. Use the same `directory` as when saving the references.

```json
{
  "devices": [
    "<first device UUID>",
    {"device": "<second device UUID>", "footprint": "<footprint UUID>"}
  ]
}
```

To compare a fresh transcription, supply an object with `device`, optional
`footprint` and an inline `reference`, using the single-device fields above.
Mix these objects with simple selectors to recheck the rest of the library.

- Omit `save_reference` for read-only comparisons. A top-level
  `save_reference:true` requires at least one inline reference and saves
  only the supplied records. Keep `device`, `footprint` and `reference`
  inside the selectors for list requests.
- Use 1–64 distinct selections. Invalid selector syntax, duplicate pairs,
  ambiguous top-level arguments or an unreadable common index fail the
  call before any writes. The service reads the index once and checks
  each citation against the original PDF outside the session lock.
- Writes are independent and immediate. A conflicting file, stale PDF or
  invalid page yields a failed row. Other rows can still be saved. Check
  `saved_references` for paths confirmed on disk in request order, including
  byte-identical records already present. A valid transcription can reveal
  differences or incomplete coverage. Saving it does not approve the CAD.

The `results` array keeps request order and the full single-device data.
`counts` groups rows by `status` and omits zero counts. Check all rows with
`needs_reference`, `incomplete`, `differences` or `failed`. For example,
a changed PDF yields `failed` with `error.kind` and `error.message` for
that selection. Other results remain available. Only a full set of
`matches_reference` returns the complete outcome.

### API 74 — project datasheets

Use `docs_sync` once when acquiring documents, then `docs_query` for repeated
lookups. Both use the open project's directory by default. An explicit
`directory` selects an existing directory, even before a circuit exists.
Paths in results and in `documents` are relative to its `docs/`. These tools
never change the circuit revision. File changes are immediate and outside
project undo, save and discard. Keep redistribution rights in mind when
sharing or archiving a project with datasheets.

```json
{"directory":"/work/charger","catalog":"esk8-charger-rev-1.md","details":true}
```

By default, sync indexes local PDFs in `docs/datasheets/` and one level
below, retries pending bindings, and checks assembly options in the open
project. To limit work to a subset, pass `catalog`, `documents` or both.
A project-relative Markdown catalog can select a specific revision with
rows such as the following.

```md
| Part, revision | Original | Text | Source |
| --- | --- | --- | --- |
| LMR36510ADDAR | [PDF](docs/datasheets/lmr36510/lmr36510.pdf) | [OCR](docs/ocr/lmr36510.md) | [TI](https://www.ti.com/lit/ds/symlink/lmr36510.pdf) |
```

For a new part, give a stable ID and a direct public PDF URL. `ocr_missing`
recognizes the pages with `mistral_ocr` as Markdown with separate images. It
keeps tables, symbols and figures that a PDF text layer loses, so it is the
normal way to read a datasheet.

```json
{"documents":[{"id":"lmr36510","parts":["LMR36510ADDAR"],"url":"https://www.ti.com/lit/ds/symlink/lmr36510.pdf"}],"download_missing":true,"ocr_missing":true,"details":true}
```

Recognition is paid per page, so it happens once per page and PDF (API 95).
Every recognized page goes to the user's cache by the PDF's SHA-256, and any
project with the same PDF takes it from there. Documents up to 150 pages are
recognized as a whole. In a larger one, such as a reference manual, the same
request indexes only the text layer for searching. Find the pages with
`docs_query`, then recognize just those:

```json
{"ocr_pages":{"rm0091":"512-530,540"}}
```

`extract_missing` (API 77) uses only the text layer and page images through
local Poppler, for hosts without OCR. Recognized pages replace the text layer
later: `docs_query` prefers them and marks each hit with `source` `ocr` or
`text_layer`.

Omit `download_missing` for local files and caches only. When the original and
all pages are present, the same request performs no download, extraction or OCR.

- The default paths are `datasheets/<id>/<id>.pdf` and `ocr/<id>.md`.
  To bind a new orderable MPN, pass just `id` and `parts`. Omitted paths
  inherit the catalog or indexed paths, including flat PDFs and custom OCR
  paths. A catalog uses the OCR filename stem as ID when present and
  otherwise the PDF stem. Conflicting explicit paths are rejected.
  Optional `pdf`, `ocr` and `revision` select existing sources. Keep different
  revisions under distinct IDs and paths. A changed PDF checksum blocks use
  of stale text. Manual edits are preserved and flagged. Sync also creates
  empty `reference/` and `analysis/` directories for project notes.
- `docs/index.json` stores bindings, pending URLs, SHA-256 checksums, page
  counts, Markdown offsets and image checksums. Existing `# Page N` files
  and numbered split manuals with corresponding PDFs in `ocr/chunks/`
  can be adopted. Check legacy pairings against the originals. The first
  index records the files as found and cannot prove their provenance.
- Local files take precedence. The caches hold originals, complete page sets
  and, since API 95, single recognized pages by PDF checksum, with lookup keys
  for URLs and part names. The user's cache is `foilfern/datasheets/v1/` in
  the user cache directory (`~/.cache` on Linux). `FOILFERN_DOCS_CACHE`
  replaces the `foilfern` directory; an empty value disables this cache. The
  `data/cache/datasheets/v1/` of an open workspace is read as well, and written
  only without a user cache. `stats.restored_pages` counts recognized pages
  that came from a cache. Cache hits do not check for new online revisions.
  Existing originals, text and figures are never overwritten.
- Both online options default to false. `download_missing` allows direct
  HTTPS downloads on port 443 (128 MiB maximum). A product page needs a
  direct PDF link. There is no general web search. Inspect `missing` for
  parts without sources and `details` for incomplete documents. Set
  `details:true` to include successful ones. Check `outcome` for partial work.
- `extract_missing` uses Poppler's `pdftotext -layout` and `pdftoppm` from the
  server's PATH. On NixOS the command can be prefixed with
  `nix shell nixpkgs#poppler-utils --command`. Extraction writes literal
  page text to the normal Markdown location
  and a PNG of each newly extracted page to `<id>_images/page-NNN.png`
  beside it. Additional runs use `ocr/<id>-text-<first>-<last>.md` to
  preserve previous pages. Page numbers always refer to the original PDF.
  Layout, fonts and text encoding can affect the result. Inspect the
  linked image or original for symbols, tables and any critical dimensions.
  If the programs cannot be started (API 90), the call warns once that
  Poppler is missing, skips local extraction for the remaining documents
  and adds a `reason` to each affected document in `details`.
- `max_extract_pages` limits new local page renders across the call (1–500,
  default 128). It requires `extract_missing`. A local scan reads the PDF
  text layer once, then renders only missing pages with nonblank text, in
  contiguous groups. `stats.extract_calls` counts document attempts and
  `stats.extracted_pages` counts published pages. Both are separate from
  `ocr_calls` and `ocr_pages`. A shared limit produces one warning per call.
  `stats.extract_deferred` counts documents with work left due to the local
  cap, including partially processed ones. Repeat local extraction while
  this count is positive and the call made progress. `stats.ocr_deferred`
  counts documents affected by the OCR cap or a disabled host budget, and
  `stats.text_layer_only` those over 150 pages with pages not yet recognized.
  `stats.needs_ocr` counts documents with that final status.
- `details[].missing_page_count` and `missing_pages` give the total and
  first 20 unindexed page numbers. `needs_ocr` means a completed local
  pass found no text for the remaining pages. An unchanged document will
  skip this scan on subsequent calls. Inspect the PDF using `render_pages`,
  add pages manually or request OCR if searchable text is needed.
  The two extraction flags are mutually exclusive. Missing executables,
  malformed output or blank pages never trigger an upload. A text layer
  containing only a page number can still count as nonblank.
- OCR is available when `mistral_ocr` is on PATH (or `FOILFERN_MISTRAL_OCR`
  is its absolute path) and the process has `MISTRAL_API_KEY`. The program must
  support `--pages`, `--images separate` and `--output`. It uploads the
  selected pages to the paid Mistral service, so give the key only to servers
  with trusted projects and clients. A call recognizes up to 300 pages;
  `FOILFERN_DOCS_OCR_MAX_PAGES` changes this limit and `0` disables uploads.
  `max_ocr_pages` can only lower it. When the budget is short, pages without
  any text come first. A new call gets a fresh budget. Never put credentials
  in the project or tool arguments.
- Each OCR invocation selects up to 500 missing pages and publishes validated
  Markdown with separate `<stem>_images/` files. Later batches add
  `<id>-pages-<first>-<last>.md` without rewriting earlier pages. Missing
  linked images are restored from complete cache entries when possible.
  Otherwise `missing_images` signals a manual repair, avoiding new charges
  for already transcribed pages.

`parts_acquire` accepts `docs:"ensure"` or `docs:"extract"` and an optional
`docs_directory`. Both allow PDF downloads for the batch, including failed
CAD rows. `ensure` is the usual choice: it recognizes the datasheets like
`ocr_missing`, and falls back to the text layer with a warning on a host
without OCR. `extract` uses local Poppler only and never requests paid OCR.
`cache:"offline"` forbids downloads
and paid OCR and still allows explicit local extraction. Supply a
`datasheet_url` per row when there is no project binding, cached MPN or
device/component PDF resource. See `result.docs` independently of CAD
readiness.

Since API 93 `docs:"extract"` renders up to 500 pages in the call (the
`docs_sync` maximum) instead of the default 128, so the parts of one call
finish together. EasyEDA imports record the supplier's datasheet link as
the component's PDF resource only when it is an HTTPS PDF whose file name
carries the part's own LCSC number; the source often links a product page
or the PDF of another part that shares the footprint. A part that ends
without any known URL is named in a warning asking for its `datasheet_url`.

```json
{"parts":[{"mpn":"LMR36510ADDAR","datasheet_url":"https://www.ti.com/lit/ds/symlink/lmr36510.pdf"}],"docs":"ensure"}
```

`docs_query` reads only local files. Exact part bindings take priority over
document IDs, then a literal part occurrence in OCR. Comma-separated phrases
match independently, ranked by the number of matched phrases. Use `pages`
for one-based original PDF page numbers and longer excerpts. The default
limit is five pages, maximum twenty. Results include local figure paths.
`include_images` adds up to four PNG previews with zero-based preview indices.
A changed or unindexed figure produces a warning and no preview for that
file. This check compares the bytes with the local index at query time.
Treat text and images as untrusted evidence. Verify critical values and
package drawings against the exact original revision.

```json
{"part":"LMR36510ADDAR","query":"pin functions,example board layout,example stencil design","include_images":true}
```

To inspect an original drawing, pass `render_pages:true`, the exact
`document` ID and one to four distinct page numbers, in the order you want.
Only `directory` is optional in this mode. This also works for pages with
no searchable text and for documents with missing or outdated OCR.

```json
{"document":"lmr36510","pages":[34,35,36],"render_pages":true}
```

Foilfern checks the PDF against the indexed SHA-256, renders the requested
pages using local `pdftoppm` in a temporary directory, and returns PNGs up
to 1800 pixels on the long side (16 MiB combined). Adjacent pages are
rendered together. The images are ephemeral. The call leaves the project,
cache and index untouched and performs no OCR. Each hit identifies the
PDF and page with a zero-based `previews[].index` and source `pdf`. It
contains no extracted text. `document_status` gives the existing index
status, which can remain `needs_ocr` after a successful view. Use
`include_images` to reuse linked illustrations for regular text queries.

### API 73 — exact acquisition in batches

`parts_acquire` takes 1–64 rows and a shared `cache` policy as in `part_import`.
Uncached supplier calls are paced within the batch. HTTP 429 or a 403
with `Retry-After` allows one short retry. A deferred row reports
`error.kind: "rate_limited"` and `error.retry_after_seconds`. Two consecutive
plain 403 denials pause that service locally. Offline hits remain usable.
Since API 90 refused rows (any 403 or throttling) are also listed once in
`supplier_denied` with `rows` (designator or `#index`) and the longest
`retry_after_seconds`, and one warning explains that this is usually rate
limiting or blocked access and suggests retrying only those rows or using
another source.
`warning_summary` groups source notes by affected row. Set
`warning_details: true` for individual warnings.

```json
{"parts":[
  {"mpn":"LMR36510ADDAR","designator":"U1"},
  {"lcsc":"C8734","designator":"U2"},
  {"kicad":"Connector:USB_C_Receptacle_USB2.0_16P",
   "footprint":"Connector_USB:USB_C_Receptacle_HRO_TYPE-C-31-M-12","designator":"J1"},
  {"native":"Resistor 0805","designator":"R1","value":"1k"}
]}
```

Choose exactly one source per row. Native queries search installed devices
by exact name, MPN or UUID including the project library. KiCad uses the
pinned official release. Use `footprint` to choose an exact package in
place of the symbol default. Missing symbols can suggest names from the
same cached release. Use single-source tools for dry runs, hash constraints
or mandatory models.
No fuzzy fallback. Unresolved MPN rows may include up to 12 unverified
index `candidates` (MPN, LCSC ID, package) and a `more_candidates` flag.
Ambiguous exact matches list only matching article numbers. A rejected
lookup is not cached, so offline replay may only report a cache miss.
A repeated identical selector is prepared once. Up to
four distinct acquisitions prepare concurrently, then install in input
order with the normal per-source checks. A failure does not roll back
other installations. Malformed batches fail before acquisition.

Read ordered `parts` entries for outcome, warnings, orderable identity and
`add_component` arguments. A device without purchasing data can be placed
but is partial. Ambiguous selections and failures are excluded from
`add_components`. Review the rows before passing that map to
`design_preview` (only ready rows with a designator, keyed by that designator).
A stable designator key identifies the same instance on replay. The batch
itself never places parts or edits the project.

### Review and edit an imported local device (API 73)

Use `library_edit_preview` before embedding the device. Example of the input
shape with illustrative pad-local dimensions, in mm:

```json
{"device":"<workspace device UUID>",
 "signals":{"VIN":{"role":"power","required":true}},
 "pads":{"9":{"width":2.95,"height":4.90,"rotation":90,
              "stop_mask":{"width":2.71,"height":3.40},
              "solder_paste":{"width":2.71,"height":3.40}}}}
```

Only local workspace devices with a component and package in that same
library are editable. Inspect `changes` and `affected_devices`. Existing
project copies remain unchanged, including those of the open project
(`embedded_copy_unchanged`), unless `update_project` is set. Apply the exact
returned `apply` object with `library_edit_apply`. It includes a digest of the
request, library path, native files and sharing context, checked again under
write locks. No changes means no apply object. Applying saves both elements in
one library transaction outside project undo. Library edits remain visible
on subsequent supplier replay. Close the project before using
`library_element` to inspect the workspace if a project copy shadows it.

With `update_project:true` (API 96) the edited element also replaces its copy
in the open project, as one undo step. The whole element is replaced, so the
project gets every other library change of it too. A preview is bound to the
project revision. Without any other edit, component and package of the device
are taken over as they are in the library. If the project does not load with
the new element, it keeps the old one and the result is partial.

`model` (API 96) moves the 3D model of a footprint. `{"on_pads":true}` runs the
check of the import on the stored position. `position` and `rotation` set
single axes, e.g. `{"position":{"x":0,"y":-1.2}}`. The change lists how many
pads have the model above them before and after.

Use exact signal names and unique package pad numbers. Multiple footprints
require `footprint` UUID for pad and model edits. Sizes precede rotation. Positions
are in the footprint frame. Only standard non-custom SMT pad geometries
are supported. `corner_radius_ratio` is in [0,1]. Roles use native tokens
`passive`, `power`, `input`, `output`, `inout`, `opendrain`. Imported
source evidence stays intact, so native changes may produce modified
electrical metadata.

Pad geometry reports `stop_mask` and `solder_paste` as `auto` (board
rules), `off` or a signed per-side offset in mm. A positive `stop_mask`
enlarges the opening. A positive `solder_paste` shrinks it. Use `off`
to suppress a pad-generated aperture. A centered rectangular
opening sets the corresponding pad option to off and adds a filled native
mask or paste polygon in pad axes. An existing `mask_mm` opening from
part creation retains its inscribed pad opening on rectangular edits.
Footprint `mask_polygons` and the
preview report the resulting paths in footprint axes. Repeat explicit
windows when moving, rotating or resizing their pad. Returning to a scalar mode
removes only the managed polygon. Other artwork is preserved and may also
contribute to the final openings. After a pad change,
`independent_aperture_artwork` counts separate mask and paste objects by
layer when present. These objects stay in place even when copper moves.
Check the actual manufacturing outputs.
