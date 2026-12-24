# Status and handoff

Original review 2026-11-11 against `f3c3fda`, including `work` through `33c4dfb`.
Routing handoff updated 2026-12-14.
This is a capability summary, not a claim that every listed check was rerun on
that commit. Read `AGENTS.md` for repository rules and [roadmap.md](roadmap.md)
for the next delivery stages and their acceptance criteria.

## Documentation map

| Question | Owning document |
| --- | --- |
| What works, what remains, where to continue? | This status page |
| What should be built next, and what counts as done? | [Roadmap](roadmap.md) |
| How are identity, mutations, history and snapshots represented? | [Project model](project-model-design.md) |
| What can an MCP caller use today? | [MCP contract](mcp-design.md), runtime `tools/list`, [board workflow](mcp-board-workflow.md) |
| How are routing candidates prepared, checked and applied? | [Routing service](routing-service-design.md) |
| What does a reviewed board require? | [Agent PCB workflow](agent-pcb-workflow.md) |
| What has been measured on real boards? | [Compact charger](benchmarks/compact-charger/README.md), [routing replays](mcp-routing-reliability.md), [ESP-PD-Sink index](benchmarks/esp-pd-sink/HANDOFF.md) |
| What differs from upstream or is still missing? | [COMPAT.md](../COMPAT.md) |
| Why were the original choices made? | [Konnect research](mcp-research-konnect.md), [historical validation](history/port-validation.md) |

Keep current contracts here and in their owning documents. Historical reports
retain their original inputs, limitations and measurements; they do not define
the next task merely because their last paragraph once said "next".

## Implemented foundation

- **Compact name packing (2026-12-14)** — The packer updates the number
  of free poses after every reservation and can relocate a competing
  automatic label. Rejected automatic searches now retain an example
  even when all candidate boxes hit fixed geometry. Fixed labels and
  previously placed devices remain protected.

- **Footprint clearance review (2026-12-14)** — `board_get`, `device_place`
  and `design_preview.board_layout` report same-side courtyard intersections,
  including round solder and probe pads. See [placement review](mcp-design.md#declarative-board-placement).

- **Initial label search (2026-12-14)** — A proven stroke collision can
  reject a translation early. Full checks still decide acceptance. See the
  [137-label replay](benchmarks/compact-charger/README.md#initial-label-search).

- **Board placement (2026-12-14, API 80)** — Place groups with explicit
  coordinates or pad anchors in `design_preview` → `board_layout.placements`,
  then review and apply. Use `device_place` for individual devices.
  The whole-board placement heuristic has been removed. Schematic layout,
  legend adjustment and routing searches for local device moves remain available.

- **Bounded group creation (2026-11-17, API 63):** `design_preview.block`
  accepts new component keys together with initial rotations and fields.
  Automatic wire groups are drawn after placement and can replace fully
  managed existing segments during a move. Packing includes rendered field,
  pin-legend and wire-label bounds. The embedded workflow and RC example use
  this creation path. Creation, replay, scoped moves and rollback have native
  integration coverage. Automatic local wires can use two bends to put parallel
  rails beyond name/value fields. The saved four-capacitor request which failed
  in the first bounded DeepSeek trial now previews with zero overlaps and
  replays without changes. New page notes and intentional no-connect markers
  participate in the initial geometry measurement, keeping group replay stable.

- **Checked whole-page schematic repair (2026-11-17, API 63):**
  `schematic_tidy` normalizes ordinary fields, uses renderer bounds to repair
  annotation conflicts, and verifies that the complete circuit is preserved.
  Redrawing is scoped to the selected sheet. Unresolved conflicts roll back
  placement, wiring and embedded artwork together. `schematic_review` provides
  a repair action for overlapping annotations. Declarative previews review
  bound and new symbols automatically and report overlapping layouts as
  `partial`. The saved remote trial can be
  relaid out with zero reported annotation overlaps on all three pages and an
  identical netlist. Functional grouping and electrical correctness require
  separate acceptance in the follow-up model trials.
- **Schematic layout metrics (2026-11-17, API 63):** `schematic_review`
  returns whole-page `metrics`: overlapping symbol bodies, collinear wires of
  different nets and wire ends on another net's wire (`defects`, which make the
  outcome `partial`), plus crossings, bends, wire length, label-split nets, pin
  spread, symbol fill and off-grid anchors for comparing layouts.
  `scripts/schematic-metrics.py` measures every page of one project or compares
  two. Against the saved remote trial it separates the tidied pages from the
  originals; the four accepted two-block trials differ by up to 59 % in wire
  length and 2.2× in symbol fill despite identical acceptance. Automatic group
  rails, mid-wire labels and label stubs now try page-grid positions first and
  keep half-grid positions only as a fallback for tight gaps; replayed trial
  documents keep identical netlists with no off-grid anchors of their own.
  Annotation review also tests fields, labels and notes against painted symbol
  artwork, and the metrics report wires drawn through symbols. On the original
  DeepSeek remote pages this finds 12 artwork contacts and 3 wires through
  symbols, all confirmed in close-up renders; the clean trial pages report none.
- **Feedback fixes (2026-11-20, API 65):** `do_not_populate` on design documents
  and `component_update`; `library_rescan`/`library_install` report skipped
  directories with reasons as `partial`; `design_preview` warns about reviewed
  components with pins off the page grid.
- **Pin anchors (2026-11-20, API 66):** `design_preview.anchors` place new
  support parts at a fixed IC pin, rotated to face it, with a straight labeled
  wire and clearance search in grid steps.
- **Explainable previews (2026-11-20, API 67):** previews return page
  metrics before and after and per-net connectivity; route and anchor failures
  name the blocking parts, fields, nets or notes.
- **Anchor banks (2026-12-12, API 68):** anchors can hang parts across the
  wire from a pin, and several anchors at one pin form a bank on one wire.
- **Automatic support circuits (2026-12-13, API 69):** `auto_layout` infers
  local nets, anchors and branches for one fixed IC, GND shunts and at most
  one series component. The preview compares up to four placements. See
  [schematic replays](benchmarks/schematic-loop/README.md).
- **Independent series branches (2026-12-13, API 71):** several series
  parts can attach to one fixed symbol on disjoint signal nets. Direct
  shunts in this mode form rows in physical pin order. The planner still
  evaluated at most four candidates in API 71. Shared series nets need explicit wiring.
- **Mixed branch directions (2026-12-13, API 72):** the planner can reverse
  individual series parts, align their labels with vertical branches and
  ignore temporary positions of parts awaiting placement. See the
  [bounded search](mcp-design.md) and [PMIC replays](benchmarks/schematic-loop/README.md).
- **Labeled connectors in auto layout (2026-12-16, API 88):** `auto_layout`
  draws headers and other parts without a support role with labeled stubs and
  falls back to labels for a support part without room, reporting both in
  `auto_layout.labeled`. The Sprig STM32F030 board (IC, three headers, four
  capacitors, LED chain) now needs only the IC position and `connections`;
  the result had no page defects or overlaps and ERC was clean. With API 89
  the NRST capacitor, blocked in line by the supply bank, hangs across its
  pin instead of falling back to labels, so all support parts are wired.
- **Autonomous design feedback (2026-12-16, API 90):** an external agent
  designed the Tendril USB-I2C board from a functional spec through the CLI
  alone (ERC 0, DRC 0 errors, LibrePCB 2.1.1 reopens it). Its friction led
  to: pull-ups, boot switches, multi-pad switches and connector-only
  branches in `auto_layout`; `validation.open_connections` naming what the
  final plane fill left open; estimated courtyards and `blocked_by` reasons
  for legend placement; single clear warnings for missing Poppler and
  supplier refusals; exit status 3 for unsaved batches; a workspace reopen
  no-op; named ERC coverage gaps; shortened attribution descriptions;
  library suggestions that rank by name; a connector orientation hint; and
  settable field alignment. A second fresh run found four more: auto_layout
  now wires the whole STM32F042 support circuit (banks at NRST and BOOT0
  hang apart, tactile switches are mirrored off the wire) and labels an
  undrawable USB-C pin pair instead of failing; block errors name the
  member and the page note in the way; `--patch` keeps the trial output;
  and automatic two-layer routing fans the boxed ESD GND land out to the
  bottom pour, closing the board the agent had to fix by hand (16 vias
  instead of 23, DRC clean).
- **Third autonomous run (2026-12-21, API 91):** the Tendril board again
  passed LibrePCB 2.1.1 ERC and DRC (three reviewed approvals), and the
  agent's friction led to: `drc_approve` and `erc_approve`, which approve
  messages by the `approval` text that `drc_run` and `erc_run` now report;
  GND shunts in `auto_layout` that hang below the bottom pin of their net
  (the LDO enable capacitor) and step outward at neighbouring pins instead
  of falling back to labels; labels instead of a loop between two pins of
  the fixed part alone (USB-C DP1/DP2); EasyEDA symbols whose pins land on
  the 2.54 mm grid (the USB-C receptacle, ESD array and JST header were
  all half a step off); and a `move_mm` hint for parts from older imports.
  API 92 closes the rest of that list: `batch --patch` keeps a routing
  candidate or preview for a later run (the agent lost one between
  processes) and session-only results now say they end with the process;
  `server_info.host_tools` shows up front whether Poppler can extract
  datasheets; rotating or moving a placed device nudges legend text the
  move left off the board; `erc_run` and `design_review` report `clean`
  and the reason for a partial outcome; a path vertex on a pin names that
  pin; and the board guide no longer points at repository scripts.
- **Detours below critical nets (2026-12-23, API 98):** Foilfern moves copper
  which opens the ground pour below critical nets instead of only reporting
  it. `routing_detour_prepare` returns a checked candidate, and automatic
  comparisons do the same for their own copper. On the board of the seventh
  run the 5 V jumper went below the USB connector in two seconds: USB D+ from
  55 % to 91 %, D− from 93 % to 100 %, DRC 0. One crossing of 1.2 mm stays to
  pin 5 of the ESD chip, which lies between the two lines. It came from the
  schematic: the same net name on both sides of the chip asks for traces below
  it, although the chip joins its pins inside. With `USB_CONN_DP` and `USB_DP`
  as two nets, pin 5 is free, nothing crosses and all lines have 100 %. API 99
  names such pins and points to the datasheet. Routed from
  scratch, the same board has 100 % and 92 % after 6 seconds. USB pairs are
  measured without being declared. The search prices the area below a signal by
  length now, so it crosses at a right angle instead of diagonally.
- **Solder, metal and markings in 3D (2026-12-23, API 97):** the 3D view and
  the films show soldered parts. Each joint follows the lead of the part's own
  3D model, so a part beside its pads has none. Leads and terminals are metal
  and reflect a computed studio, molded plastic has a grain. Parts show their
  `MARKING` attribute, `STM32F|042K6T6` on a chip or `_512_` on a resistor.
  `board_assembly_review` lists chips without one. Solder and markings of the
  Tendril board take 0.02 s, its 3D models one second.
- **Seventh autonomous run (2026-12-23, API 95):** 193 calls in 27 minutes
  with one tool error. LibrePCB 2.1.1 reopened the board with ERC 0 and
  DRC 0 and nothing approved. The schematic took one `schematic_compose`
  call; 143 datasheet pages were recognized and 18 came from the shared
  cache. `reference_coverage` found VBUS under USB D+, which DRC does not
  see. The seven findings of the run are closed in API 96:
  - `project_save` keeps the undo history in `.foilfern/`, so undo works
    across command-line calls; `checkpoint_create` and `checkpoint_restore`
    name and restore states.
  - Every routing candidate reports the return path of critical nets and
    warns about openings, with the net that causes them and the place.
  - A refused placement names the DRC errors, parts and positions.
  - `stitching` in `routing_copper_prepare` joins ground pours with evenly
    spread vias. On the board of this run one call places 18.
  - The import moves 3D models which stand beside their pads. Of 32 parts of
    earlier boards two were wrong: C7519 by 1.3 mm and C160404 by 1.5 mm.
    `board_assembly_review` lists such models and parts without one;
    `library_edit_preview` corrects them, also in the open project.
  - `library_install` skips libraries which are up to date.
  - `USBLC6-2SC6` is found by MPN through a second index, and `manufacturer`
    selects among makers of one part number.
  STEP files which color single edges, such as the THT LEDs of the LibrePCB
  libraries, were refused as a whole and now load.
  [`spikes/film`](../spikes/film/README.md) turns the recorded states of
  this run into a video. A script chooses the scenes: traces that pierce the
  board, a camera that follows one net below it, layers that move apart. The
  film can begin with a look at the finished board and with the spec, has
  titles, counting numbers and measures, shows copper changes as an X-ray and
  has generated music and sounds.
- **Texts and datasheets (2026-12-22, API 95):** `board_text_edit` and
  `schematic_note_edit` write silkscreen labels and page notes;
  `pack_legend` accepts parts without a courtyard and names the parts whose
  names do not fit; `schematic_compose` leaves symbols with hidden pin names
  alone; a planned trace that starts at a pad center joins the pad; and
  `design_apply` reports new text overlaps or refuses them on request.
  [Datasheets](mcp-design.md#api-74--project-datasheets) are now recognized
  with `mistral_ocr` by default where it is installed, by page in documents
  over 150 pages, and every recognized page is kept in a cache shared by all
  workspaces, the CLI and the desktop app.
- **Schematic composition (2026-12-22, API 94):** `schematic_compose` draws
  a page from its connections and functional blocks without coordinates; see
  the [workflow](mcp-schematic-workflow.md#start-with-the-connections). A
  blind review of a prototype with the same rules rated it 8.5 against 6.3
  for the fourth autonomous run's page and 7.0 against 1.8 on a
  95-symbol board. ESD arrays are still joined by labels rather than drawn
  in line, and a sheet that is too small only gets a warning.
- **Sixth autonomous run (2026-12-22, API 94):** 247 calls in 22 minutes
  with 7 tool errors (run 5: 304 logged calls, 26 errors). LibrePCB 2.1.1
  reopened the board with ERC 0 and no DRC errors; the agent approved 23
  warnings about 0.12 mm library silkscreen. It found `schematic_compose`
  from the catalog and drew the page with two calls, the second after
  replacing a connector symbol; the schematic took 30 calls instead of 68.
  The first automatic routing trial closed the board. Its five findings are
  closed in API 95.
- **Fifth autonomous run (2026-12-22, API 93):** 306 calls in 22 minutes;
  LibrePCB 2.1.1 reopened the board with ERC 0 and DRC 0. It exposed a
  panic in `auto_layout` when a part of one fixed symbol found no room
  beside it and another fixed symbol was present, and the sheet frame
  counted as an overlap with every part. Both are fixed. Open: progress
  output of `parts_acquire`.
- **Rerouting a dense nRF52840 board (2026-12-22):** EasyEDA footprints
  carried the rounding of their source units (0.250012 mm lands on a
  0.499872/0.500126 mm pitch), which closed gaps that fit a trace exactly.
  Lands within 0.2 µm of a whole micrometer are now that micrometer. A kept
  printed antenna no longer disables the dense placement strategy. With
  defaults 14 of 205 connections still stay open; a manual run closed all
  with thinner necks, 0.56 mm vias and thermal vias placed first.
- **Fourth autonomous run (2026-12-21, API 93):** the same board took about
  170 calls in 38 minutes; LibrePCB 2.1.1 reopened it with ERC 0 and DRC 0
  and nothing approved. The agent used `--patch` across processes and
  checked three datasheets after `server_info` named the missing Poppler.
  Its friction led to: a fix for "There is no netsegment" when an anchor
  replaced a stub that a block's wire group had listed; block errors that
  say where a member would land and which area bound fits it; anchor banks
  retried on the free side of their wire, with blockers named per attempt
  and stub wiring named by its parts; wire groups retried after the group
  whose stub blocked them; several positioned parts in `auto_layout`, each
  with its own support circuit (the CC resistors at the USB-C receptacle
  beside its ESD array); supplier datasheet links kept only when they name
  the part, a warning naming parts without one, and datasheets of one
  `parts_acquire` extracted in full; pad lists in unknown-pad errors;
  legend names kept nearer their own part than a neighbour; translucent
  pours in single-layer copper renders; and progress lines for
  `library_install`.
- **Native part reuse and design review (2026-12-13, API 77)** —
  [Reuse devices from an open project](mcp-design.md#reuse-devices-embedded-in-a-native-project)
  in an empty workspace, including shared dependencies and referenced STEP
  files. Creation supports sparse ball grids, dimensioned lands, native
  symbol templates, separate paste apertures and a single transaction for
  multiple reviewed parts. Ordered batch reads cover library elements,
  project components and [saved part checks](mcp-design.md#replay-saved-part-checks-together).
  New transcriptions can accompany saved references in one `part_validate`
  call. `save_reference:true` persists only the supplied records and
  reports successful paths even on partial results.
  Guarded changes to instance attributes and individual orderable parts
  feed repeatable native BOMs. Read `part_baseline` for several components
  in one call and use `design_preview` to review their new selections.
  Placement packs reference labels and reports
  rejected poses with named obstacles. Existing labels can move together
  under one final geometry check per side. Output jobs can produce a
  standalone interactive board and parts list. PNGs from `render` and
  `design_review` include a millimeter-to-pixel transform for overlays.
  `render.image_region` can also frame individual pads and traces in board
  millimeters, with a shared crop for top and bottom views. Select a single
  `copper_layer` to inspect routing without air wires or text labels.
  `design_review.schematics` checks multiple pages in one project snapshot.
  For replay, `design_preview.include_images:false` skips drawing while
  retaining the checks and apply restrictions on the schematic and board.
- **Component acquisition and editing (2026-12-13, API 73):**
  [Batch acquisition](mcp-design.md#api-73--exact-acquisition-in-batches)
  prepares exact supplier, official KiCad and installed devices for placement.
  EasyEDA Standard comments survive as symbol graphics. Hidden pin names
  retain their electrical mapping and raise a numbered warning on import.
  API 77 also previews up to 64 new devices from indexed documents in
  one request. Optional drawings keep visual review separate from rechecking
  previously reviewed data. A failed reference blocks the entire apply input.
  Local library previews support signal roles, required connections, SMT pad
  geometry and mask/paste apertures. Applying a reviewed edit leaves existing
  project copies unchanged. Check source evidence and manufacturing outputs.
- **Project datasheets (2026-12-13, API 74):**
  [Sync and query](mcp-design.md#api-74--project-datasheets) maintain a
  project-local index of originals, page-numbered OCR and figures. Batch
  acquisition can retrieve documentation independently of CAD results.
  API 77 adds optional Poppler extraction for embedded text with original
  page PNGs. Both sync and batch acquisition reuse indexed pages and distinguish
  empty text layers from exhausted render budgets. Direct page previews
  use a verified PDF, including diagrams with no text. Queries withhold
  changed figure previews. Paid OCR needs the external `mistral_ocr` and an
  API key; since API 95 it is the recommended way to read a datasheet.
- **Checked copper pours (2026-12-14, API 79)** —
  [Prepare planes alongside routing](mcp-design.md#check-a-plane-against-the-finished-copper).
  Optional pad lists require one continuous fragment even if other copper
  already connects the net. Placement trials and candidate refinements
  recheck contacts against the final fill.
  [SMT mask and stencil offsets](mcp-design.md#adjust-smt-apertures-alongside-a-pour)
  can change in that same candidate. Each affected instance of a shared
  footprint pad must be selected. Assembly tolerances require separate review.
  [Per-segment widths](mcp-design.md#widen-a-path-after-a-narrow-escape)
  let a single continuous trace widen once clear of a fine-pitch pad.
  [Plane and courtyard avoidance](mcp-design.md#keep-signal-routes-away-from-power-planes)
  projects selected outlines onto all routing layers for one search.
  Access probes identify the blocking plane or footprint shape and instance.
- **SMT pad fanouts (2026-12-13, API 78)** —
  [Route named pads through vias](mcp-design.md#escape-smt-pads-through-vias)
  with an optional exit on another layer and builtin continuation. Trial
  placement, explicit copper and continuation share one checked undo step.
  Centered pad-to-via connections preserve both anchors across save and
  reopen. The fabrication process and aperture design need separate review.
- **Ball grid escape (2026-12-13, API 77)** —
  [Manufacturing profiles](mcp-design.md#board-manufacturing-profile) report
  blocked and zero-margin trace exits in square rings of round SMT pads.
  Profile previews compare the gap and a conservative via diameter bound
  before and after the patch. The opening-to-trace clearance bound also
  covers rings with spare copper clearance. Checks use nominal dimensions. Actual
  route geometry and process tolerances need separate verification.
- **Ball grid creation (2026-12-13, API 76)** —
  [Create a native device](mcp-design.md#api-76--create-a-ball-grid-device)
  from a page-cited full WLCSP or BGA grid with explicit signal groups.
  Preview both drawings and install the editable elements atomically.
  Tested with a KTS1800AENAB-TB in a separate project. All 63 pin
  assignments and copper positions and sizes matched an independent
  reference after save and reopen. STEP generation remains out of scope.
- **Part validation (2026-12-13, API 75):**
  [Compare a device](mcp-design.md#api-75--compare-a-part-with-a-datasheet-reference)
  with page-cited pin names and optional SMT copper measurements. Replay
  saved references after editing. The caller chooses the drawing and
  interprets the original evidence.
- **Saved CLI previews (2026-12-13):** [Use `--patch`](mcp-schematic-workflow.md#keep-the-reviewed-layout-between-cli-calls)
  to apply an inspected layout in a fresh process with a project content check.
- **Single-call schematic review (2026-12-13, API 70):** `design_review`
  returns one sheet’s component identities, connectivity, layout checks and
  PNG with project ERC. Local `call` can write the PNG separately with `--png`.
  API 77 adds [ordered multi-sheet reviews](mcp-design.md#review-multiple-schematic-pages-together)
  with one project ERC and optional geometry and images.

- **Small binary-only schematic workflows (2026-11-16, API 63):** automatic
  local wire groups can form three-pin branches, with native junctions and
  separate obstacles for symbol bodies and text. CLI `tools` exposes the
  registered descriptions, schemas and starting instructions; `guide` exposes
  the embedded schematic workflow and RC example. Six fresh DeepSeek ACP runs
  across three tasks finished with matching connections and passive values,
  visible local wires, zero ERC findings and zero reported annotation overlaps.
  Image review found readable layouts with variable title verbosity and spacing.
  See [measurements and feedback](benchmarks/schematic-acp/results.md).

- **Large schematic trial limits (2026-11-16):** a fresh binary-only DeepSeek
  run produced a 73-component, three-page skateboard-remote schematic in
  693 seconds. Independent read-back found electrical mistakes and 37
  annotation overlaps. The task failed acceptance despite zero structural ERC
  findings. The [trial report](benchmarks/esk8-remote-schematic-acp/README.md)
  preserves the submitted circuit, images, token accounting and feedback.

- **Electrical import evidence (2026-11-15, API 56):** KiCad/EasyEDA source pin
  types and mapping fidelity survive native library/project save/reopen. Native
  passive roles are distinguished from unspecified source fallbacks. Required
  connections are not guessed from types or names. MCP ERC and preview reports
  expose structural scope, unavailable electrical/datasheet checks and gaps in
  source evidence; zero findings with such gaps return `partial` from `erc_run`.
  Pinned C8734 and passive controls, native required flags, older projects and
  byte-identical native MCU element files are verified; see
  [acceptance evidence](benchmarks/import-electrical-metadata/REPORT.md).

- **Repeated checks and diagnostic subjects (2026-11-15, API 55):** identical
  air-wire rebuilds no longer publish events or advance revision. Full checks
  still rebuild required data and preserve freshness rejection for real edits.
  MCP ERC reports resolve hidden pin names and expose scoped subject identities
  without altering canonical messages/approvals. Text-only device edits identify
  their texts and report before/after pose and bbox. Native save/reopen, guarded
  writes, undo/redo and scene refresh are covered; see
  [release replay and validation](benchmarks/check-diagnostics/REPORT.md).

- **Acquired purchasing parts (2026-11-15, API 54):** `part_import` returns
  executable `component_add` arguments carrying the exact native part and all
  purchasing attributes. Single-part devices select that part automatically;
  ambiguous choices stay explicit. Existing instances accept
  `component_update.selected_part`. Undo/redo, failure rollback and native
  save/reopen are covered; a release MCP trial independently verified C8734 in
  the saved project and board BOM. See [evidence](benchmarks/part-acquisition/REPORT.md).

- **Local tool execution:** `foilfern-mcp call TOOL JSON` and `batch FILE` use
  the same dispatcher as MCP without a client. Batches share a session, support
  prior-result references and stop on failure by default. Saving is explicit;
  see the [local call contract](mcp-design.md#local-calls-without-an-mcp-client).

- **Native model and compatibility:** UUID-keyed circuit, schematic and board
  data, validating mutations with inverses, reverse indices, change journal,
  transactional files and migrations from v0.1 through v2. Upstream fixtures
  and the optional upstream CLI are the round-trip/check/export oracles.
- **Core checks and manufacturing:** ERC, board DRC, plane rebuilding, Gerber,
  Excellon, pick-and-place, Gerber X3, IPC-D-356A, BOM, project JSON and output
  jobs. Graphics, mechanical STEP and interactive HTML BOM use the shared
  exporter adapters from CLI, desktop and MCP. Project BOM without a board
  deliberately reports `Package=N/A`; select a board for footprint packages.
- **DRC reliability and performance:** consistent preparation snapshots, guarded
  approval cleanup, one exact rational boolean implementation, local spatial
  queries and deterministic Rayon pair checks. See the
  [accepted session results](notes/drc-session-results-2026-11-12.md) for numeric
  semantics, compatibility boundaries, tests and release measurements.
- **Shared editing:** `ProjectEditor` owns commands and undo. Desktop and MCP
  share `Arc<Mutex<OpenProject>>`; a directory lock protects native files.
  Library additions/removals and assets have editor operations alongside
  model mutations. Preview uses detached state, not live apply-and-undo.
- **Libraries and import:** SQLite workspace index, official-library installation,
  project library management, library element editors/checks, EAGLE library and
  project import, and KiCad library import. MCP imports a standalone KiCad PCB
  or a schematic with optional board matching. It supports legacy cache-backed
  and modern embedded symbols, hierarchical pages, local net ties and
  [three copper choices](mcp-board-workflow.md). The schematic import
  preserves instance field orientation and alignment,
  pin legends and their sizes, global label outlines, DNP and no-connect marks
  in Foilfern renders. Imported bitmap images are included in MCP PNG previews.
- **Desktop:** Slint schematic/board editors, tool FSMs, dialogs, library tabs,
  workspace/project lifecycle, shared live MCP editing, rule-check panels,
  output jobs and read-only `.lppz` opening. Detailed UI gaps remain in COMPAT.md.
- **Rendering/CAD:** incremental 2D scenes, realistic board graphics, pure-Rust
  STEP import/export/minification and a Bevy board 3D viewer. Camera, materials
  and edit/undo refresh are wired. Slint presents GPU readback images; shared
  textures and package-editor 3D are not implemented.

These subsystems were delivered under the historical M1–M5 porting labels.
Their remaining polish and compatibility gaps do not reset those milestones.

Board-only comparative previews (F3, API 57) now accept `compare_images` without
requiring a schematic. Placement/legend images identify board, state and side,
share old/new content bounds or an explicit board-coordinate crop, and preserve
the detached candidate and guarded apply lifecycle. Focused stdio coverage tests
paired board output, crop metadata, unchanged live board and stale refusal.

STEP assembly evidence (F4, API 58) is emitted after each successful write by the
shared output runner. Reports enumerate model coverage, fitted missing models and
variant/PCB-only exclusions; alignment remains explicitly unverified. MCP returns
partial for assembly limitations, while native STEP output remains available.
The runner now processes every requested variant, matching upstream's nested
board/variant loop. Missing resources and empty component models fail before
replacing existing output; no mechanical-fit certification is performed.
The [paired release replay](benchmarks/board-preview-step/REPORT.md) records
images, response costs and unchanged STEP geometry/native project data.

Initial legend placement (F7, API 59) removes the inherited C-0805 mask collision
at initial placement through a bounded editor service shared by `device_place`,
`board_layout` and the final interactive drop. Native text styles,
manual edits and copper remain intact. Reports distinguish unresolved findings
from missing courtyard coverage; unchanged/native-clear text is not repositioned.
Mirrored/rotated placement, explicit targets, final locks, no-fit fallback, undo,
native reopen and cancelled-search rollback have focused coverage. The
[release replay](benchmarks/initial-legend/REPORT.md) confirms all eight C-0805
side/rotation cases, documents extra checking time and reduced DRC response cost.

Contextual preview labels (F8, API 60) replace the generic symbol-number placeholder
in acquired-part previews with the selected device's package pad names, and add
pad labels to the footprint image. Render metadata distinguishes a visible-layer
overlay from viewing orientation; bottom views explicitly identify mirroring.

Output path review (F9, API 61) exposes exact numbered image, merged PDF and STEP
paths before writing, with page and board/variant/view identity. Configuration
returns the plan directly; listing/explicit dry-run can review a different output
directory. Review is read-only and guarded exports reject stale revisions. Native
job types outside STEP, graphics and interactive BOM explicitly report incomplete planning while
retaining their existing execution paths. The
[resource-limited release replay](benchmarks/render-output-review/REPORT.md)
records pin-preview images, filename matching, byte costs and CPU limits.

API 77 adds view selection for new board graphics, visibility of schematic
and assembly value layers, and interactive HTML BOM creation. The viewer
can include custom attribute columns. Board and variant selection, path
substitution and conflict review use the same file plan as the HTML writer.
Existing graphics pages survive updates. An incompatible view request fails
before modifying the job.

Routing checks now report category-consistent native finding deltas (API 62),
including missing connections separately from other errors. Explicit DRC status
separates warnings-only from no-errors-or-warnings; `drc_clean` means no unapproved
errors. Incomplete comparisons do not claim resolved findings. Existing
non-connectivity counters and per-net regression gates retain their scope. See
[release evidence and response costs](benchmarks/routing-check-counters/REPORT.md).

## Routing and measurements available now

- Sprig (STM32F030 TSSOP-20, three headers, 26 x 32 mm, two layers, no
  pours, 0.2 mm traces, 0.6/0.3 mm vias) was routed on the same two fixed
  placements by builtin search and FreeRouting 2.6.0 through Foilfern.
  On an external agent's placement FreeRouting gave 7 vias and 308.7 mm.
  On the KiCad placement it gave 5 vias and 309.3 mm. Builtin results
  depend on order and via price and are not monotonic in price; at 15 mm
  the KiCad placement had 8 vias, at 7 mm it had 6. With API 88 automatic
  comparison samples order and price after the first clean solution. It
  went from 12 to 10 vias (274.9 to 278.0 mm) and from 10 to 5 vias (284.9
  to 288.5 mm) on the two placements, without any routing settings beyond
  dimensions. A 7-via, 290.6 mm candidate on the first placement exceeded
  the 5% detour budget and was discarded. API 88 also reports dimensions
  raised by rule minimums, such as a 0.6 mm via raised to 0.7 mm by a
  0.2 mm minimum annular ring.

- [ESP-PD-Sink](benchmarks/esp-pd-sink/HANDOFF.md) on release `4fa9e9e`
  completed the KiCad placement in one automatic trial, with no routing
  profile. The opt-in thermal import retained the two existing U1.33
  vias. Removing them as well left one gap. The saved PCB has 150 vias,
  0.189 mm aggregate USB skew and no KiCad connection-width warnings.
  Plug orientation still matters. The measured mismatches through the
  series parts are 1.332 and 0.472 mm. Four inherited J2 clearance findings
  remain with the stock footprint. Separate KiCad and native plots agree
  on connectivity and drill contacts with mask and paste. See the replay
  for the alternate footprint, open engineering checks and control runs.

- With explicit pairs on six KiCad control boards, all six closed without
  new KiCad errors on release `4e1862c`. The CSI interposer kept 10/10
  pairs together. CM4 needed the analytical fallback (2/20 pairs) to retain
  closure. The initial paired search left 18 opens on that board.

- [Retaining the original pours](mcp-routing-reliability.md#retained-kicad-pours)
  with API 87, release `ba4878f` closed ECP5, RP2040 Minimal and the
  PMOD I3C sensor without new KiCad errors. At `3233283` the first two
  boards had five and one gaps. The RP2040 retry also recovered the
  second thermal spoke on C15. Its two same-priority +3V3 zones still
  intersect on the unmodified benchmark input.

- STM32F405 automatic comparison with USB priorities on the fixed 33-device
  placement, including the 25 ground vias. Foilfern and LibrePCB 2.1.1
  agreed after reopening the results. The release measurements here
  use `target/release/foilfern-mcp` at `8a9ed3b`.

  | Stack | Opens before → after | Vias | Trace length | DRC errors / warnings |
  | --- | ---: | ---: | ---: | ---: |
  | Two outer GND pours | 60 → 0 | 63 | 695 mm | 0 / 45 |
  | Two outer signal layers, GND and 3.3 V inside | 67 → 0 | 61 | 753 mm | 0 / 45 |

  With `return_path` on GND and full-width USB measurement, release
  `02f1094` (same binary path and placement) reduced unbacked length
  from 19.188 to 4.697 mm on two layers and from 11.267 to 0 mm on four
  against `405f852`. The two USB nets grew from 32.652 to 40.272 mm
  combined. The boards used 66 and 62 vias respectively with unchanged
  closure and DRC. Signal integrity remains unverified.

- Two automatic trials closed 326/335 on both charger layouts. In five
  trials `deferred_repair` improved A to 327, while B kept `regional` at
  326. Neither saved result added a drill-to-land overlap or KiCad error.
  See the [capacity comparison](benchmarks/compact-charger/router-comparison.md#regional-capacity-alternative).

- A [KiCad readback](kicad-routing-check.md#verify-a-kicad-placement-independently)
  closed six of eight development boards without additional errors.
  On the four [ZAP25](https://github.com/Koppar-AI/autorouter-bench/blob/ac4b16dadfe6750e19af892acbb10242c1d2c8e9/boards/manifest-zap25.json)
  four-layer boards with at most 200 published connections, the frozen
  `d1d4131` passed one. Two imports failed and one layout exposed multiple
  nets through mask windows. The replay after fixes passed all four.
  These placement-only checks omit copper pours and retain input violations.

- Negotiated routing checks ambiguous grid edges exactly in a final
  strict pass. The [search cache](../crates/foilfern-autoroute/src/search/edges.rs)
  shares forward and reverse steps within one immutable attempt.
  The three full-board controls kept the same copper and open counts in
  the first comparison. The narrow-slot regression exercises a recovery.

- The [Cheap FOCer 2 holdout](benchmarks/cheap-focer-2/README.md)
  compares the frozen router with both Backplane paths and tscircuit.
  Foilfern reached 378/395 on the common empty-board control. A separate
  net-tie adapter experiment reached 383/395. This result used the
  release router directly, outside the schematic import workflow.
  The subsequent native replay with verified net ties reached 386/395
  in independent KiCad DRC. The same check on the imported author's
  layout found zero open nets. Directed pad exits reached 390/395.
  Protecting exposed copper and pricing empty mask openings reached
  391/395, 358 vias and 3988 mm. See the replay for remaining findings.

- The [router comparison](benchmarks/compact-charger/router-comparison.md)
  separates the two Backplane paths, checks tscircuit output and tracks
  full-board progress. Fine-pitch pads with no interior grid access can
  use bounded, exact-checked leads at the nominal clearance.

The editor owns one `RoutingService` per open project; MCP is its transport.

- **Assembly review (API 82).** `board_assembly_review` checks both faces
  of the live board or a detached candidate. It distinguishes nominal
  lands, mask and paste at via drills and locates legend objects clipped by
  mask openings. See the [contract](mcp-design.md#assembly-artwork-review)
  and the [independent Gerber check](gerber-check.md).
- **Negotiated routing (API 83).** Whole-board preparation on a bare
  placement can recover obstructed exits, reroute displaced branches
  transactionally and join reachable islands around a trapped terminal.
  The stricter edge controls close 326/335 and 325/335 from placement
  with zero drill-to-pad intersections. See [search permissions and limits](mcp-design.md#routing-candidates).
- **Automatic comparison (API 82).** `routing_compare` accepts
  `automatic: {}` with the board constraints. It records per-attempt work,
  checked connectivity, new copper by layer, bends and vias. Only the best
  patch is retained by default. Time is checked between trials.
- **Plane-net recovery (API 81).** A reviewed builtin candidate can retry
  selected open plane nets after refill. Compare orders on the checked
  final state or set a single order. See [routing candidates](mcp-design.md#routing-candidates)
  for authorization, trial limits and retained copper.
- **Search preferences.** `layer_cost_percent` and `bend_cost` weight
  travel on selected layers and turns in the grid. The same preferences
  apply across order trials and follow-up passes.

- Ordinary builtin routes can continue from other pads, vias and junctions
  on the same trace-connected copper. Exact branch repairs retain the named
  anchors. The [compact charger replay](benchmarks/compact-charger/README.md)
  records reopened connectivity including plane-fed supplies.
- Rip-up checks indirect dependencies when a branch starts on a terminal
  reachable only through an earlier route. In the two empty charger cases
  the search and saved-board counts now agree per net.
- A blocked signal can reserve temporary via sites for one priority-first
  retry with pad escape and detour search enabled. The grid checks that all
  previously successful terminal pairs stay connected. Repeating an
  unchanged failed strict search is skipped.

- Detached preparation, exact paginated mutation preview, revision/context-bound
  apply, discard and one undo step. Storage holds at most eight candidates and
  refuses capacity overflow; concurrent workers are not bounded by this cap.
- Builtin order comparison, diagnostics with local blockers and failed-search
  evidence, pad escapes, short neck-downs, critical-net ordering, optional
  congestion history, authorized regional rip-up and local via-site search.
  Optional repair diagnosis groups blockers into local regional requests
  with exact copper UUIDs and retained anchors for separate preparation.
  Local repair search tries authorized groups and pairs on a detached
  board, with sequential and optional joint passes, polling, cooperative
  cancellation and ranked checked patches. Requests can fix both ends of a
  replacement branch, specify or search for a target pad-to-via escape,
  and set hard pad-pair path limits.
- Connected via/junction edits, path replacement, explicit copper batches and
  moves/rotations of unlocked devices with their copper in one candidate.
  A rejected candidate can be extended with a checked repair via `base_candidate`.
  Placement comparison trials cover up to 16 combinations of supplied positions
  and angles, with device-relative through vias, plane contacts and pad-to-pad
  trace limits. Background placement search also generates centers on a
  restricted grid and reports progress, budget and cancellation. Optional
  obstacle guidance tries nearby positions from staged pad/via clearance
  conflicts. Connected side changes remain future work.
- Full before/after board checks, per-net connectivity regressions/improvements,
  new warnings and `connectivity_progress` separate from `acceptable`.
  An acceptable partial or unchanged candidate is not proof of target completion.
- Plane diagnosis/stitch candidates and geometric reference coverage for
  trace centerlines or full trace widths, including candidate previews.
  Coverage is not an impedance or signal-integrity check.
- One reusable complete source-check baseline bound to the session, project,
  board, revision and save/path context. Derived copper is rebuilt; candidate
  checks and non-empty applied-model checks remain fresh.
- Traces of other nets go around supply pours. `pour_width_measure` and every
  candidate give the narrowest copper between the parts of a supply, over all
  layers and parallel vias. A width, no current or heat calculation.
- Dead ends and second ways on finished nets, in candidates and `drc_run`.
- Lines along a rough way given by landmarks, and several side by side with one
  row of vias at each change of the layer. If they do not fit, the narrowest
  place is named with its width and neighbors.
- Names of placed parts: `legend_arrange` finds clear places for all of them,
  `board_text_edit` hides and shows single ones.
- Read-only `trace_path_measure`: resolved physical pads, shortest anchored
  centerline, trace/layer/width/via identities. Plane paths, unanchored contacts
  and via-barrel lengths are excluded. An unavailable trace-only length is
  `not_measured`, not zero length or a connectivity failure.

Remaining work includes end-to-end board creation from a document,
persisted reference-coverage requirements, shared worker admission limits
and the desktop candidate overlay.
`server_info` now reports
build-time commit, tracked-source state, Cargo profile label and API capability
version. `device_place` supports compact responses with `include_pads: false`.
The P0 release replay and P1a transaction foundation are complete. The first
P1 slice previews and applies edits to existing components and checks named pin
memberships. The [EN/RESET document](examples/esp32-c3-en-reset.json) now also
joins local wire groups on the original ESP32-C3 sheet. Save/reopen, empty
reapplication and preservation of unmanaged placement were verified, with
all 29 nets and the board files preserved. LibrePCB 2.1.1 opened the saved copy
and reported zero ERC messages, matching the original.
The document also styles the shared capacitor and push-button symbols in the
project library. Preview reports all affected components. Pin connections,
pad mappings and schematic wire geometry are preserved by the artwork edits.
The [four-terminal crystal document](examples/esp32-c3-crystal.json) styles Y1
using explicit resonator and case pin UUIDs. Its replay changed only the embedded
symbol file. Reapplying after save/reopen produced an empty diff, and upstream
LibrePCB ERC reported zero messages.

Declarative documents can also create and wire parts from a blank sheet,
remove existing components and reassign pins with a preview of the affected
board objects. The [P1 acceptance runs](roadmap.md#p1--declarative-design-updates)
record empty replay after save/reopen and preservation of unrelated geometry.
[Declarative board placement](mcp-design.md#declarative-board-placement) adds
explicit poses, pad-relative offsets, fixed interfaces, and saved board
rules to the same preview and undo group. The board review shows affected
trace endpoints, DRC, and connectivity before apply.
The [schematic requirements tools](mcp-design.md#schematic-requirements) store
UUID-bound positions, orientations, regions and net memberships with explicit
evidence and enforce hard requirements on declarative apply.
The [board requirements tools](mcp-design.md#saved-board-requirements) store
device regions, pad proximity, trace limits, net routing rules and protected
copper. Routing and placement candidates report the saved rules and enforce
hard violations at apply.
Schematic previews report introduced, inherited and resolved ERC findings,
run in a detached worker with status and cancellation, and can return matched
before/after PNGs cropped to one area. The [ESP32-C3 schematic replay](benchmarks/esp32-c3-schematic/README.md)
exercises the complete native schematic workflow and upstream ERC.

## Evidence and continuation points

| Case | Recorded result | Limit / next use |
| --- | --- | --- |
| [STM32 local via](mcp-routing-reliability.md#local-via-search) | Automatic bounded via-site search closes the preserved U1.21 gap; undo/reopen/upstream checks recorded | Ordinary builtin routing still misses this case; use it for strategy selection |
| [Two-layer ESP32-C3](mcp-routing-reliability.md#two-layer-esp32-c3-dev-board-completion) | Five checked patches close all six gaps; zero ERC/DRC errors and 13 inherited silkscreen warnings; RF/crystal geometry preserved | External scratch search helped choose coordinates; 79 vias and 1096.493 mm versus 71 and 852.307 mm initially; not an automatic planner result |
| [ESP32-C3 fresh agent replay](mcp-design.md#routing-candidates) | Generated exits close GPIO7 and UART_RX; save/reopen and LibrePCB checks show zero opens and errors, 81 inherited warnings and all 12 board requirements pass | UART repair uses two named pads and 15 authorized traces. Removing one existing via requires a separate explicit edit |
| [Local routing research](benchmarks/routing-research.md) | Compared four full-board implementations on STM32G474 and tested native joint repair and bounded placement on ESP-PD-Sink | The staged GPIO6 escape and joint branch repair passed the C5 and GPIO2 path limits on ESP32-C3 |
| [ESP-PD-Sink selected layout](benchmarks/esp-pd-sink/review/gate/REPORT.md) | OLED, U5, U2, Kelvin, ADC and gate-clamp review batches; zero open connections, three inherited errors and nine warnings | Continue PCB review from the gate-clamp archive; mechanical/silkscreen and remaining engineering findings are not closed |
| [Release baseline reuse](benchmarks/esp-pd-sink/review/performance/release/REPORT.md) | Repeated OLED prepare: 25.598 → 13.915 s; full validation and normalized geometry agree | Small samples; first preparation and apply are not accelerated |
| [Competing builtin trial](benchmarks/esp-pd-sink/review/performance/release/BUILTIN.md) | Repeated prepare: 26.553 → 14.667 s; both versions reject a new plane-fed GND break | DRC dominates this local workload; no A* speedup established |
| [P0 routing stage timings](benchmarks/esp-pd-sink/review/performance/p0/REPORT.md) | Five release samples per case and cache condition. Median OLED prepare 32.202 → 16.731 s, regional prepare 32.713 → 16.936 s. All ten regional applies refused the new GND break | Single host and frozen fixture. Builtin search took a median 35 ms in this bounded case |
| [DRC optimization](notes/drc-session-results-2026-11-12.md) | Final full core DRC median 1.645 s on ESP-PD-Sink; final Rayon step 2.259 → 1.645 s; 37-board compatibility corpus | Core replay, not end-to-end routing latency; exact sub-nanometer decisions intentionally differ from upstream rounding |
| [Path API](benchmarks/esp-pd-sink/review/path-api/REPORT.md) | All 18 saved pairs replayed; 17 match prototype lengths, one is explicitly unmeasured | Requirements/groups remain external prototypes, not enforced project objects |

Use the original ESP-PD-Sink `inputs.tar.gz` for performance comparisons and the
selected gate-clamp project for further layout work. They are different snapshots.
Do not substitute one for the other in a before/after benchmark.

The [current routing iteration](roadmap.md#immediate-priority--finish-partially-routed-boards)
uses the compact charger for local planning and end-to-end evidence. The
earlier ESP-PD-Sink measurements remain a separate control.

## Validation scope

The DRC integration merge on 2026-11-12 passed six routing-service unit tests and
32 routing-candidate MCP integration tests with the configured upstream checkout,
workspace Clippy with all targets and warnings denied, and formatting. The
[session report](notes/drc-session-results-2026-11-12.md) describes the final
design, performance and compatibility boundaries. The Nix addition at
`f3c3fda` was evaluated for x86_64-linux and
aarch64-linux; shell/resource/library checks and `cargo check -p foilfern-i18n`
ran on x86_64-linux. This was not a full workspace or GUI-in-Nix acceptance run.

Earlier full-workspace, upstream CLI, GPU and desktop evidence is in
[historical validation](history/port-validation.md). Do not carry its test counts
forward as current results. Real-board timing and output evidence belong to
the linked reports and their exact commits, not to this documentation refresh.

## Environment and development

GitHub Actions checks formatting, full-workspace Clippy with warnings denied,
and workspace tests on Linux, with the pinned upstream reference resources and
CLI. Version tags run the same checks before packaging and publishing Linux
x86_64 downloads. Manual release-workflow runs build downloadable artifacts
without publishing; see [release instructions](releases.md).

On Linux with Nix, run `nix develop`. The lock pins Rust, native development
libraries and upstream source/test resources. `LIBREPCB_UPSTREAM_DIR` defaults
to the prepared Nix store source; an existing value selects a custom checkout.
The upstream CLI oracle and Freerouting remain optional external tools. See
[README](../README.md#build-from-source) and [the porting guide](porting-guide.md).

On a fresh Debian/Ubuntu environment, `scripts/cloud-setup.sh` prepares the
pinned upstream checkout, CLI and Freerouting. Optional oracle comparisons may
skip when these tools are unavailable; report that rather than claiming they
passed. `LIBREPCB_TEST_LIBRARIES_DIR` selects installed official library clones
for tests that require them. Network availability is environment-specific; the
library installer can fall back from ZIP download to Git.

Use release binaries for real boards, routing, DRC and timing; restart the MCP
process after rebuilding. Match profile, snapshot and request across comparisons.
Focused correctness tests use the normal dev profile. Keep the configured Cargo
cache/output paths; temporary copies and diagnostics follow AGENTS.md.

The dev profile uses line tables for workspace crates and no dependency debug
info. Each crate has one integration-test binary to limit linking/storage. For
full debugging, use `CARGO_PROFILE_DEV_DEBUG=full` and, if needed,
`--config 'profile.dev.package."*".debug="full"'`.

## Maintenance rules

- Update the owning API/design document with a behavioral change and link its
  acceptance evidence. Move completed roadmap items only when their gates pass.
- Keep intentional upstream divergences in COMPAT.md Part 1 and real remaining
  gaps in Part 2; remove resolved gaps instead of appending contradictory notes.
- Domain behavior stays in core/editor. MCP and GUI share operations and history.
  Core remains synchronous and its model types remain `Send + Sync`.
- New Rust user-visible strings use the existing translation contexts. Custom
  `.slint` `@tr()` additions are not covered by the Rust `context_check` test.
- Use the current branch's commit/push policy and dedicated temporary root from
  AGENTS.md. Historical porting waves do not prescribe how every task is staffed.
