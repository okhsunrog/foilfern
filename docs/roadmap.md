# Foilfern roadmap

Updated 2026-12-15. The original capability baseline was reviewed against
`f3c3fda`, including the merged `work` branch.
This is the delivery order for new work. [Status](status.md) describes what
exists; [routing service design](routing-service-design.md) owns the routing
contract; [COMPAT.md](../COMPAT.md) records upstream differences and gaps.
The old M1–M5 porting labels and R0–R6 routing labels remain useful historical
references, but are not a second priority queue.

The [agent workflow improvement queue](agent-workflow-plan.md) breaks current
agent feedback into ordered patches within these stages, including concrete-part
acquisition from LCSC/MPN through native library import and manufacturing BOM.

## Goal and baseline

Let an engineer or agent create, update and finish an editable PCB design,
with reviewable changes and evidence tied to the saved result. Preserve native
LibrePCB interoperability, integer geometry, the shared project model and undo.
Domain operations belong in core/editor; GUI and MCP consume the same behavior.

Already available: native project/library editing, migrations, ERC/DRC,
manufacturing outputs, standalone/embedded MCP, desktop and library editors,
physical 3D/STEP output, and revision-bound routing candidates. Local moves and
rotations can already be combined with explicit copper repairs. Connectivity
progress, builtin-order comparison, baseline-check reuse and trace-path
measurement are implemented. These are foundations, not new milestones below.

The remaining product gap is turning compact design intent into useful checked
changes with less coordinate-by-coordinate planning. No stage is complete merely
because its tools exist or one board has zero air wires.

## Immediate priority — finish partially routed boards

The [compact charger replay](benchmarks/compact-charger/README.md) drives
this iteration of P4 and P6. The operator supplied the component positions
and sensitive copper. The last signal connections still required an external
path search. Reduce that work while retaining exact validation, explicit
rip-up permissions and a single undo step. Keep whole-board placement manual.

Work in this order. A checked box requires a regression test and recorded
evidence. Update the linked measurements and current contract in the same
change as each improvement.

- [x] **Freeze the fault.** Retain the 18-open board, mixed request, empty
  routing controls and placement requests. Distinguish searches that fail
  alone from competition for space and plane refill regressions.
- [x] **Reach existing copper.** Let ordinary air wires reach alternative
  anchors on their own connected copper. Preserve explicit repair endpoints,
  net identity, layer limits and regional bounds. Reopen the result and count
  actual remaining connections.
- [x] **Bound work at isolated terminals.** The reverse probe cuts off
  expensive searches only on proof of disconnection. The two empty-routing
  controls retain identical copper and open counts.
- [x] **Keep connectivity accurate through rip-up.** Check indirect
  terminal dependencies as well as direct via and trace attachments.
  Compare the remaining requests per net with the saved copper.
- [x] **Give the search layer and bend preferences.** Compare short paths
  and via counts against the remaining supply-layer copper on the same input.
  The compact charger replay measures both complete alternatives.
- [x] **Choose search settings from the board.** Keep explicit settings
  and permissions fixed. Try bounded alternatives on one baseline, verify
  preserved copper and report discarded trials without retaining patches.
  API 82 closes the 18-open case without caller-supplied search tuning.
- [x] **Close competing signals.** Avoid repeated unsuccessful searches.
  Compare bounded alternatives for order, escape and layer use. Measure
  search work, route length, bends, vias and new plane cuts. The first target
  is all selected signals on the frozen mixed request without external search.
  The frozen mixed request now completes 14/14 after reserving a via
  exit. A separate supply split and one unused via remain visible.
- [ ] **Retain plane contacts made by explicit edits.** Compare against
  the post-edit fill as well as the original source. On the mixed request
  preserve the supply connection without adding copper to unlisted nets.
  Keep the original result when no safer choice improves the board.
- [x] **Keep plane connections.** Identify new splits after refill, try
  local alternatives within the authorized scope and reject regressions.
  Target zero opens on the 18-open case while preserving all existing copper.
  API 81 meets this on the local copper snapshot with one checked refill
  pass. Its use of the internal supply layer still needs improvement.
- [x] **Speed up initial label review.** Profile initial labels separately
  from explicit compact labels, dry-run checks and apply. Verify the same
  positions, diagnostics and no-fit cases before accepting a speedup.
- [x] **Retry competing compact labels.** Search alternate reservations
  for automatic labels, preserve fixed requests and verify the resulting
  ink against the complete board. Track no-fit and unverified counts.
  The dense case still has 19 no-fit labels and five unverified labels.
- [ ] **Explain the remaining label conflicts.** Compare alternatives
  for deliberately sparse printing and keep unresolved defaults visible.
  Verify assembly readability before changing the distance or size limits.
- [x] **Check the actual mounting geometry.** Report courtyard pairs,
  including circular solder and test pads, separately from upstream DRC.
  The early placement has seven known pairs. The revised one has none.
- [x] **Check printed artwork.** Include footprint marks and polarity dots
  when checking legend strokes against mask openings before export. The
  early dot clip is detected and clears on the corrected placement.
- [x] **Check assembly and outputs.** Distinguish nominal lands, mask and
  paste at each drill. Compare saved connectivity to exported copper and
  plated holes, with open and short negative controls. The
  [plot checker](gerber-check.md) covers the charger and other surface-pad
  boards with round drills.
- [ ] **Extend the plot checker.** Add separate test cases for through-hole
  component pads, plated slots and combined drill files before accepting them.
- [ ] **Repeat on a different board.** Run fresh from the same input and
  compare elapsed time, generated code, uncached input, output, intervention
  count and final engineering checks. Report board-only effort separately
  from library conversion and report writing. Include a held-out design.

## Full routing from fixed placements

Use the [empty-board controls](benchmarks/compact-charger/router-comparison.md)
alongside the partial board. Target at least 325 of 335 connections on each
placement, with no new drill-to-land overlaps or other DRC violations.
Keep point-to-point repairs exact and count connectivity after reopening.

- [x] Recheck each failed request in isolation and distinguish absent
  terminal access from competition for space. Compare all four code paths.
- [x] Honor exact pad clearances at dense launches, with an explicit
  negative case for higher pad and net-class minima.
- [x] Negotiate blocked exits and displaced routes within a bounded budget.
- [x] Connect remaining islands of a multi-terminal net when one
  intermediate pad cannot be reached. Preserve explicit endpoint requests.
- [x] Check the two saved results, all via drills and the stricter KiCad
  via-edge rule. Track via count and routed length as well as closed gaps.
  API 83 reached 326/335 and 325/335 with the stricter edge rule.
- [x] Retry failed displacements around the branches that could not be
  restored. Compare deferred repair within the same trial budget.
  Five automatic trials reached 327/335 on A and 326/335 on B.
- [ ] Resolve the remaining eight and nine gaps without extra drill
  contacts. Separate contested launches from inaccessible pads and check
  which signals stay open when the total improves.

### Grid routing improvements

- [x] Cache exact undirected edge tests for the final strict attempt.
  A 0.61 mm corridor carries a 0.20 mm route at 0.20 mm clearance.
  A 0.598 mm corridor remains blocked. Never retain a collision result
  across a change to the routing geometry.
- [x] Prefer straight pad exits using the land geometry. Retain a relaxed
  fallback for obstructed exits and check the actual copper.
- [x] Plan region demand against free capacity across the board before
  local searches. Compare resulting routes, vias and outstanding pairs on
  both charger placements and the native Cheap FOCer 2 control.
- [x] Reconsider costly layer changes on independent branches. Keep the
  original candidate eligible until the replacement passes plane refill,
  connectivity and geometry checks.
- [x] Allocate compatible pad exits jointly. Report sampled obstructions,
  assignment conflicts, incomplete searches and initial connections.
  Keep a physical impossibility claim separate from bounded search failure.
- [x] Test saved copper on fresh placements with the original KiCad rules
  and independent DRC. Retain the first results before fixing imports.
- [x] Route explicit single-layer pairs jointly through launches and bends.
  Verify both lengths after reopening. Keep ordinary routing available.
- [x] Coordinate through vias between staggered opposite-face pad rows.
- [x] Extend pairing around obstacles and across multiple layers. Check
  lane spacing, skew and vias after applying and reopening.
- [x] Prefer continuous return paths using real reference fills and evaluate
  layer transitions against nearby ground connections after refill.
- [x] Feed failed searches back to placement. Compare small permitted moves
  against unchanged geometry with the same routing and DRC checks.
- [x] Freeze the changes before rerouting [ESP-PD-Sink](benchmarks/esp-pd-sink/HANDOFF.md).
  The bare KiCad layout retained one ground gap. Preserving the two original
  ground vias in U1.33 closed all connections after refill.
- [x] Infer a dense-board strategy from the pad rows and the reference
  pours. Retain only confirmed arrays of existing in-pad vias when the
  KiCad import requests `reroute_thermal`.
- [x] Increase USB coupling on the saved board, check both plug orientations
  and keep the continuations after the series parts on one surface.
  [ESP-PD-Sink](benchmarks/esp-pd-sink/HANDOFF.md) closed with 0.189 mm
  total trace mismatch, versus 2.720 mm with the earlier explicit profile.
- [x] Measure reduced-width rail sections and inspect actual pad coverage.
  Eliminate the ten KiCad connection-width warnings on this placement.
- [x] Compare plated connectivity and via-to-mask and via-to-paste contacts
  across both exporters. Detect swapped openings even at identical counts.
- [ ] Reduce full-width gaps over the reference plane without losing
  connections or increasing the worst plug-path mismatch. Recheck the
  saved ground fill and keep a second board as a regression control.

### Independent board controls

- [x] Recover the five ECP5 ground connections and the last RP2040 GPIO
  with the original pours. The [saved replays](mcp-routing-reliability.md#retained-kicad-pours)
  match KiCad after refill. C15 has two spokes and no new thermal errors.
- [ ] Extend the thermal review beyond untraced rectangular SMD lands.
  Check manual spokes, local overrides and isolated islands against KiCad
  before using those cases for automatic recommendations.
- [x] Freeze the charger-tested policy before reading the new routing
  geometry. [Cheap FOCer 2](benchmarks/cheap-focer-2/README.md) closed
  378/395 with zero new errors, warnings or drill-to-land overlaps. The
  independent trial measured engines and required a board-only adapter.
- [x] Import KiCad placement and connectivity from the PCB alone when
  schematic import is unavailable. Validate both faces, plated slots,
  existing copper groups, and pad-level net-tie permissions. Keep
  unrelated copper and vias outside net ties. Never merge entire nets
  to model a local bridge.
- [x] Import the original eight legacy sheets with repeated sheet instance
  resolution, local port names and multi-unit components. Match the
  independently imported circuit against all 539 assigned sites. Preserve
  the original routes in a separate control before measuring rerouting.
- [x] Retain the six recovered net-tie connections without losing the
  temperature signal seen in the adapter diagnostic. Keep the initial
  result as the independent baseline. The first native replay leaves
  nine opens, including no net-tie or temperature connections.
- [ ] Use another unseen design for a future paired agent comparison.

## Schematic composition follow-ups

The earlier focus was binary-only ACP trials and reproducible schematic
composition. The
[schematic workflow acceptance plan](schematic-workflow-plan.md) defines the
initial cases, full-catalog onboarding, quality gates and measurements.

The first three small cases now have two successful fresh DeepSeek ACP runs
each with source checkouts hidden, the complete 101-tool catalog, independent
native checks and image review. Automatic branch wiring and separate field
obstacles were corrected, and the binary now exposes the catalog and embedded
schematic workflow locally. The [measured results](benchmarks/schematic-acp/results.md)
retain failures, token accounting and remaining workflow friction.

The first larger [skateboard-remote trial](benchmarks/esk8-remote-schematic-acp/README.md)
produced three pages with 73 components and failed acceptance. Independent
read-back found incorrect bias resistors, an incorrect LED current path,
unverified MCU support circuitry and 37 annotation overlaps. Dense IC layout,
electrical intent preservation during layout edits and verification beyond
structural ERC form the current acceptance frontier.

## Work queue (2026-11-18)

Ordered from the [GPT-6.2 Sol full remote trial](benchmarks/esk8-remote-sol62/README.md),
its follow-up answer and retained feedback. The trial finished a readable
three-page schematic with zero reported layout issues, but placed every symbol
and wire by explicit coordinates and never tried `block` or automatic
`wire_groups`. Public MCP changes are allowed; contract changes start with a
short design note agreed with the owner.

1. **Record the trial.** Prompt, fixture, metrics, renders, answers, feedback
   and the follow-up about manual layout. **Done.**
2. **Collision checks against rendered ink.** `schematic_review` reported zero
   overlaps while text touched capacitor plates and a rotated connector field
   was partly hidden. Include symbol artwork, pin captions and fields of
   neighboring symbols. **Done, API 64:** artwork contacts and wires drawn
   through symbols; 15 confirmed findings on the original DeepSeek pages.
3. **Small contract fixes from feedback.** A do-not-populate flag in
   `design_preview` instead of raw mutations; `library_rescan` reports
   rejected elements and reasons with a `partial` outcome instead of stderr
   only; preview warnings or snapping for symbols placed off the page grid.
   **Done, API 65:** `do_not_populate`, `skipped` scan results with `partial`,
   and `off_grid_pins` preview warnings (no snapping, to keep explicit paths).
4. **Design note: pin-relative placement.** Skipped at the owner's request;
   implemented directly (item 5). Fixed members (placed ICs and
   finished groups), anchors such as "beside U2.DEC1 on the pin side" with an
   offset, and preserved local topology such as a feedback tap after the
   inductor or a bypass capacitor between pin and rail. The trial model named
   these as the conditions for relying on automatic layout around large ICs.
5. **Implement pin-relative placement** in `design_preview` and `block`, tested
   on nRF52840 DEC1–DEC6, the AXP2101 LX1/FB1 loop and a crystal.
   **First version done, API 66:** `anchors` place new parts at a fixed pin
   with a straight labeled wire (verified on nRF52840 DEC1/DEC3/DEC4).
   Remaining: anchoring bound parts, perpendicular orientation (part beside
   rather than in line with the pin), and topology constraints such as a tap
   after an inductor.
6. **Explainable previews.** Report which groups were drawn as continuous wires
   and which were split into labels, which constraint failed and why, and the
   page metrics before and after.
   **Done, API 67:** `layout_metrics` before/after with `partial` for added
   defects, per-net `connectivity`, and named blockers in route and anchor
   failures.
7. **Repeat the GPT-6.2 Sol trial** after items 2 and 4–6, asking the model to
   try automatic composition on one group first. Compare metrics, tokens and
   time with the recorded run.
   **Done:** [API 67 trials](benchmarks/esk8-remote-v67/README.md) with GPT-6.2
   Sol and GPT-6.3 Astra. Both used anchors for single pin-to-part links;
   shared decoupling, branches and PMIC output networks fell back to
   coordinates. Next: anchor orientations and shared-pin groups.
   **Orientations and banks done, API 68:** `orientation:"across"` with `side`,
   and several anchors at one pin form a bank on one wire.
8. **Narrow regression scenarios** with automatic netlist and metric checks:
   dense IC decoupling, a switching regulator, a crystal, moving a wired block.
   **API 69:** [Replay](benchmarks/schematic-loop/README.md) IC support
   circuits with explicit topology or inferred layout.
   **API 71:** The optional `--power` exercise combines four converter
   branches and six LDO outputs on a single PMIC.
   **API 72:** `--power --rotations` covers all four PMIC orientations
   and a pair of branches with opposing obstacles. Moving an already
   wired block remains a separate scenario.
9. **Electrical checks beyond structural ERC.** Bypass capacitors per supply
   pin, pull-ups on open-drain signals, LED current limiting, and explicitly
   intended single-pin nets without spurious warnings.
10. **State across CLI processes.** [Saved design patches](mcp-design.md)
    now carry reviewed operations between CLI calls. Apply verifies project
    identity and content before replay. Revision counters and undo history
    remain local to the session. A persistent journal of inverse operations
    still needs a design note.
11. **Repository hygiene.** Remove merged local branches and worktrees.

## Delivery order

| Stage | Result | Dependencies | State |
| --- | --- | --- | --- |
| P0 | Identifiable builds, concise responses and measured operation costs | Existing API | Complete; [release replay](benchmarks/esp-pd-sink/review/performance/p0/REPORT.md) |
| P1 | Declarative schematic and board updates which preserve manual work | P0 evidence conventions; P1a transaction foundation | In progress; creation, local rewiring, reviewed topology edits and board placement implemented |
| P2 | Persisted requirements with explicit enforcement and evidence | P0; shared identity decisions with P1 | In progress; schematic and board requirements implemented |
| P3 | Bounded long operations with progress and cancellation | P0 timing; existing candidate lifecycle | In progress; schematic preview, local repair and placement searches report status, budgets and cancellation |
| P4 | Diagnosed local repair with bounded placement alternatives | P2, P3 | In progress; authorized branch repair and region-based placement trials implemented |
| P5 | Visual candidate review in the desktop editor | Existing candidates; P2/P4 extend the displayed evidence | Planned |
| P6 | Reproducible end-to-end acceptance across boards | P1–P5 for final acceptance | Schematic replay available; board corpus partly available |

The [current iteration](#immediate-priority--finish-partially-routed-boards)
uses the delivered parts of P0–P2. Select and freeze P6 cases before tuning P4.
A P5 overlay for existing candidates can ship before automatic P4 planning.

## Agent-trial follow-ups (2026-11-15)

These ten follow-ups come from recurring concrete observations in the retained
agent feedback and targeted source inspection. They refine the existing P0–P6
stages and A1–A12 workflow queue; they do not mark previously delivered features
as missing. F1–F10 have delivered scopes in the [workflow queue](agent-workflow-plan.md).
The list records their original order. Where the cause is uncertain, reproduce and trace it before choosing
a fix. Passing the small trial designs is not general electrical or mechanical
acceptance.

1. **F1 — Direct use of an acquired purchasing part** (P1; A2/A4).
   **Delivered, API 54.** `part_import.add_component` now contains executable
   `component_add` arguments selecting the exact device and native purchasing
   part, including manufacturer and supplier attributes. A sole purchasing part
   is selected automatically; ambiguous alternatives require an explicit choice.
   `component_update.selected_part` supports existing instances. Addition and
   selection share one undo step; failed explicit selection rolls back the edit.
   Integration tests cover ambiguity, undo/redo, board BOM and native save/reopen.
   A bounded release-client trial completed the C8734 workflow in seven calls,
   without declarative documents or raw mutations; saved files were independently
   checked. See [acceptance evidence](benchmarks/part-acquisition/REPORT.md).

2. **F2 — Electrical metadata and honest ERC coverage after import** (P1/P2;
   A4/A12). **Delivered, API 56.** The pinned C8734 source declares all 48 pin
   types Undefined; native Passive was an unmarked fallback, not known passive
   intent. Import now retains source pin types/mapping fidelity separately from
   native roles, including unknown and unrepresentable types. Required intent
   is explicitly unprovided, without guesses from names or electrical types.
   MCP ERC reports structural scope and returns `partial` for import evidence
   gaps even with zero findings. Fresh/reopened MCU, older missing-evidence
   projects, known passive controls, preserved required flags and unchanged
   native MCU element bytes are verified. Datasheet validation and richer
   electrical checks remain separate A4/A12 gates. See
   [acceptance evidence](benchmarks/import-electrical-metadata/REPORT.md).

3. **F3 — Board-only comparative previews** (P1/P5; A6/A7).
   **Delivered, API 57.** Board-only placement and legend documents accept
   `compare_images:true` without a schematic. The paired board PNGs are ordered
   after/before and carry explicit target, state, side and attachment indices.
   Both fit the union of old/new visible content, or the same `image_region`
   in board coordinates. Combined documents identify their board attachments
   separately. Detached preview checks and stale-apply protection are unchanged.
   See [acceptance evidence](benchmarks/board-preview-step/REPORT.md).

4. **F4 — STEP assembly completeness and model-alignment status** (P5/P6;
   A4/A8). **Delivered, API 58.** Each successfully written STEP file reports
   the selected assembly variant, represented components, fitted components
   without a selected model, and components excluded by the variant or PCB-only
   scope. Missing models and unverified alignment produce shared CLI/desktop/MCP
   warnings; MCP returns `partial` with `step_exports` evidence. File availability
   never certifies alignment or mechanical fit. Empty/unreadable model resources
   fail before replacing an earlier output. Every requested variant is processed.
   Mixed R-0805/C-0805 assembly, native reopen and board-only controls are tested.
   See [acceptance evidence](benchmarks/board-preview-step/REPORT.md).

5. **F5 — Spurious derived-data revisions during DRC** (P1/P3; A6).
   **Delivered.** Forced air-wire rebuilds previously published every scheduled
   net unconditionally. They now compare anchor IDs and exact endpoint positions
   and publish only changed nets. Dirty schedules are still cleared. Tests cover
   repeated full DRC, save/reopen, clean state, successful guarded writes after
   identical checks and rejection after real edits. A paired release replay
   reproduces the old revision churn and confirms stable revisions with unchanged
   findings. See [acceptance evidence](benchmarks/check-diagnostics/REPORT.md).

6. **F6 — Actionable pin diagnostics and text-edit reports** (P0/P2/P5; A3/A7).
   **Delivered, API 55.** MCP ERC titles resolve intentionally hidden pin labels
   to signal names and include scoped component/pin/signal/net/pad references.
   Canonical upstream messages and native approval identities stay unchanged;
   approval save/reopen is tested. Text-only device updates publish
   `DeviceTextsChanged` with component and text IDs. Primitive and declarative
   text edits report the target, rendered label and before/after pose and bbox.
   Tests verify unchanged device properties/copper, undo/redo and scene updates.
   See [acceptance evidence](benchmarks/check-diagnostics/REPORT.md).

7. **F7 — Legend clearance at initial device placement** (P1/P4/P5; A6/A7).
   **Delivered, API 59.** C-0805's library name at (-1.5875, 0.3175) mm
   intersects mask at all four orthogonal rotations on both board sides; native
   placement transforms are correct. Initial `device_place` and `board_layout` placements
   and the final interactive drop now try at most 32 nearby translations for
   each of at most 16 configured legend texts per new device. Exact native-font
   geometry checks board/cutouts, mask clearance, other text and known courtyards.
   Existing/manual annotations and explicitly targeted new-device annotations
   stay untouched. Text changes share the placement undo group. No fit/locked/
   failed checks keep the original text and report the limitation; missing
   courtyard coverage alone does not fail an otherwise valid placement.
   Native checks, mirrored/rotated poses, final locks, preview isolation,
   save/reopen and undo/redo are covered by focused integration tests.
   See [paired release evidence](benchmarks/initial-legend/REPORT.md).

8. **F8 — Unambiguous board views and readable pin numbers** (P5; A4/A6/A12).
   **Delivered, API 60.** `side:"both"` is explicitly a single configured-layer
   overlay viewed from the top, not two isolated physical surfaces. Render
   attachments identify board/schematic, view mode, orientation, mirroring and
   board-layer selection. Top/bottom views retain their existing rendering.
   Imported-part symbol previews now use actual component/device/package pad
   mappings instead of the literal generic `1…` placeholder. Footprint previews
   draw complete pad names, with explicit top orientation. Missing mapping is
   reported, never replaced by guessed numbers. Generic library-editor/export
   placeholders remain unchanged because bare symbols have no package context.
   See [release evidence](benchmarks/render-output-review/REPORT.md).

9. **F9 — Concrete output filenames before writing** (P0/P6; A8).
   **Delivered, API 61.** STEP/graphics job configuration and listing expose
   concrete output paths, counts and per-file page/board/variant/view identities.
   Native page selection, attribute substitution and image page numbering are
   shared with execution; `board.png` remains the template and expands to
   `board1.png`/`board2.png` as upstream does. `jobs_run.dry_run` reviews a chosen
   output directory without rendering, plane rebuild, file/index writes or model
   changes; `expected_revision` refuses stale reviews. Execution reports whether
   its file list matches the resolved plan. Unsupported native job types are
   explicitly marked unplanned, while their existing execution remains available.
   Numbered images, merged PDFs, STEP contexts, native placeholders, save/reopen,
   read-only review and collision/ownership preservation have integration coverage.
   See [release evidence](benchmarks/render-output-review/REPORT.md).

10. **F10 — Consistent routing-check counters and clean-state semantics**
    (P0/P2/P4; A10). **Delivered, API 62.** The trial compared different
    categories: summary errors include missing connections, while the existing
    new/resolved error counters concern non-connectivity errors. `finding_delta`
    now reports before/after/added/resolved/unchanged for all errors,
    non-connectivity errors, copper errors, missing connections and warnings.
    Matching retains repeated native approval identities. Incomplete checks
    cannot establish resolution. `drc_status` distinguishes incomplete,
    errors-present, warnings-only and no-errors-or-warnings states; `drc_clean`
    explicitly remains no unapproved errors, not no warnings. Per-net rebuilt
    connectivity still governs regressions even if the air-wire tree changes.
    Tests separate routed connections, repaired width errors, introduced
    clearance errors, inherited warnings and approval scope. Native rules and
    saved files are unchanged.
    See [release evidence](benchmarks/routing-check-counters/REPORT.md).

The observed blank BOM Value matching MPN is upstream-compatible deduplication,
not an outstanding data-loss bug. Shared footprint-text UUIDs are valid when
scoped by instance. Unknown nested schema types in the client require a separate
server/client trace before attributing a defect to Foilfern. Those observations
do not expand F1–F10 into another MCP-interface redesign.

## P0 — build identity, response size and operation costs

Scope: extend `server_info` with source commit, dirty/unknown source state,
Cargo profile and an explicit API capability version. Define a compact response
mode with detailed queries still available. Measure snapshot/extraction, source
checks, search, candidate checks and apply checks separately.

Done when:

- **Implemented.** An installed binary reports its own build identity without
  reading a checkout at runtime. Builds outside Git report unknown provenance
  explicitly. See the [MCP contract](mcp-design.md#tool-surface) for the scope of
  the tracked-source check and Cargo profile label.
- **Implemented.** `device_place` accepts `include_pads: false` and returns
  identity, placement, revision, warnings and a change summary. `component_get`
  provides detailed read-back. Schema and stdio tests cover the option and the
  default full response.
- **Verified.** The release report identifies the snapshot, requests, binary
  and profile. It records five samples per case and cache condition, with
  separate prepare, preview and apply times and full validation evidence.
- **Verified.** The original OLED and competing-route requests reproduce
  baseline reuse. All competing-route candidates expose the plane-fed GND
  break and refuse apply. Candidate checks and non-empty apply checks ran fresh.

The existing 25.598 → 13.915 s OLED measurement is a small-sample result for
repeated preparation, not a target for every host or evidence of faster apply.
Further optimization follows stage measurements; do not assume A* is dominant.

## P1 — declarative design updates

Scope: a versioned structured document for components, selected library identities,
values, named pin connections and optional placements in mm. Resolve it through
existing editor commands, preview the semantic diff and apply one transaction.
Choose the wire/schema representation before adding convenience YAML syntax.
Use the P1a transaction boundary for reconciliation.

The [EN/RESET document](examples/esp32-c3-en-reset.json) binds existing component
UUIDs, checks net memberships and previews two local wire groups. It normalizes
the pull-up value and places and rotates the capacitor and switch. Undo/redo
and native save/reopen preserve circuit connectivity and the routed board.
Reapplication gives an empty diff and leaves unmanaged placement intact.
The document also assigns conventional capacitor and push-button artwork to
two embedded symbol UUIDs. The preview reports all uses of each shared symbol.
The [ESP32-C3 crystal document](examples/esp32-c3-crystal.json) selects artwork
with explicit roles for two resonator terminals and two case terminals. Net
assertions verify the existing circuit, including the case ground connections.
The [decoupler document](examples/esp32-c3-add-decoupler.json) adds a component
to an existing sheet and connects exact package pads to existing nets. The
frozen preview includes any required project library additions.
The ESP-PD-Sink USB Power Delivery block is the readability reference.
Preview can report annotation overlaps for a selected group of components and
move a reference or value independently with an expected-position check.
The same bounds check is available on the live sheet through `schematic_review`
and includes pin names and numbers. On a fresh ESP-PD-Sink import it flagged
overlapping pin legends at U5 and a value colliding with a pin number at U6.
Previews identify which of the reviewed overlaps were introduced or resolved.
The review also checks whether an annotation crosses a schematic wire. A
trial move of the U6 value cleared the pin-number overlap and was flagged
for crossing VCC. A second position cleared both checks.
`place_text` finds a clear position for one selected symbol field in a
caller-supplied area. On ESP-PD-Sink it moved the U6 value away from the pin
number and kept it clear of VCC in the exported preview. On the separate
CardIO Frontend sheet it moved the Q1 value clear of a GND wire. KiCad
import omits the legacy `~` pin name marker from rendered legends on this
sheet. Both runs preserved the full netlist and ERC findings, restored
the original sheet on undo, and replayed with an empty diff after reopening.
`design_preview` can place selected members in a bounded row or column with
an optional alignment coordinate. It keeps unrelated geometry fixed and
carries each movable symbol's independent wire stubs with it. A preview can
also draw explicit orthogonal wire paths, junctions and notes around existing
pins, with checks for new wire crossings and symbol collisions. Placement
and explicit rewiring can share a preview, with bends and labels anchored
to final pin coordinates. On the ESP32-C3 dev board, moving R1, C3 and RESET
redrew three segments and preserved the other 24, the netlist and the fixed
module and supply symbols. Undo/redo restored both layouts, and replay after
save/reopen gave an empty diff.

From a blank native sheet, one document created all 36 components and 29
nets of the saved ESP32-C3 comparison, matching its physical-pad membership.
The replay used the corrected comparison library embedded in the original
project. A [second document](examples/esp32-c3-devboard.json) created the
ESP32-C3-WROOM-02 dev board with standard library symbols, explicit routes,
notes and initial reference and value placement. Both saved projects
passed ERC in Foilfern and upstream LibrePCB 2.1.1, and both documents replayed
with an empty diff after reopening. These runs covered the schematic.
On a routed copy of the comparison project, a value-only update preserved
the complete schematic geometry and netlist and both board snapshots,
including their 608 traces and 71 vias each, after save/reopen.

The same routed project exercised a component removal and pin reassignment
in one preview. Both boards lost exactly the four reported trace UUIDs and
the removed component's device. All 71 vias per board and the other trace
UUIDs were retained. The remaining LED pin kept its original net. Undo
restored both board snapshots and the netlist, redo reproduced the patch,
and the saved result reopened and replayed with an empty diff. This check
covers patch fidelity. The edited circuit is a topology test fixture.
Every preview now compares ERC findings before and after the proposed patch.
The report identifies introduced, inherited and resolved findings without
changing live approvals. A fresh replay of the dev board from a blank sheet
reported zero introduced findings across 77 reviewed changes.
The `stdio_esp32_c3_schematic_acceptance` replay checks 23 symbols, 27 wire
segments, 13 notes and 14 nets, including the EN and BOOT memberships.
It checks undo/redo, saved-project ERC with the upstream CLI, and an empty
reapply after moving the C3 designator by hand and reopening.
The same document marks five intentionally open module pins. The replay
checks mark placement, refuses a mark on EN while connected and clears a
mark without changing the netlist. The marks follow the same rendering path
as imported KiCad no-connect flags.
An existing multi-gate component can be edited by placed symbol UUID.
The stdio fixture moves, rotates and mirrors one gate, verifies that the
other gate is unchanged, and checks empty replay and undo.
The dev-board acceptance replay now starts with a native project that has
no sheets. The document creates `Main` inside the same preview and undo
step as its parts and wires, and reuses that sheet after save/reopen.
Renaming a net by UUID preserves its pin membership and stored requirements.
The preview reports the new name on the same ERC finding and accepts an empty
replay of the rename.
The same document format can rename a UUID-bound component. The stdio replay
checks the guarded change, retains the component UUID, and preserves its
subsequent manual move and empty replay after reopening.

The same document can select a board, place components at explicit
coordinates or relative to a pad, lock interfaces, check named regions and
save board requirements. Preview shows pose changes, affected trace
endpoints, board DRC and connectivity. Existing placements use expected
values for changed fields. Placement and schematic edits can share one
reviewed patch.

Done when:

- The saved 36-position, 29-net ESP32-C3 design can be created from one document.
  Ambiguous parts/pins and unsupported fields produce actionable errors before
  live edits; resolution records exact library and physical-pad identities.
- Reapplying the same document, including after save/reopen, gives an empty diff
  and adds no undo entry. UUIDs remain stable across a designator rename.
- Changing one value preserves existing component UUIDs, placements and routed
  copper. Adding a decoupler changes only the explicitly affected objects.
- Ownership of fields is documented: omitted fields preserve manual edits;
  conflicting edits to managed fields are reported for review. Deletion and
  connectivity changes explicitly show any copper that must be invalidated or
  removed. Unrelated objects are not recreated.
- Preview changes no live state. Stale apply refuses; apply/undo/redo include
  library additions and assets as well as model mutations. A failing batch
  restores model and file contents without committing an undo entry or changing
  the public revision, subject to the P1a atomic transaction boundary.
- Native save/reopen and an upstream CLI check pass on the created/updated
  example, with inherited and unverified findings listed separately.

The native project stays authoritative. Reconciliation is a domain service,
not a second PCB model or a sequence of unrelated MCP writes.

### P1a — atomic failure rollback without published changes

Implemented in core batches, standalone editor commands and grouped MCP writes.
The public revision advances for published changes.
For an explicit atomic transaction whose intermediate state is not externally
observable, buffer change events until commit. Successful rollback discards the
buffer and leaves the public revision unchanged; do not rewind or reuse published
journal sequence numbers.

Ordinary undo/redo and cancellation of already-visible interactive edits publish
new events and advance the revision. An interactive undo group is not automatically
an isolated transaction. Detached snapshots remain the preview mechanism, allowing
long work without changing or locking the live project for the whole operation.

Done when:

- The atomic boundary covers model mutations, project-library additions/removals,
  asset writes and nested commands. Intermediate state cannot reach scene/MCP
  consumers or candidate/cache capture. Nested success remains unpublished until
  the outer commit; nested failure discards only its own pending changes.
- A successfully rolled-back failure restores data, transactional files, dirty
  state and undo/redo history, with no public journal/revision change. Derived
  data is restored or safely invalidated. Rollback failure is reported explicitly
  and cannot be presented as an unchanged, successful rollback.
- Commit publishes the accumulated events with fresh increasing sequence numbers.
  Failed transactions cannot evict previously published journal entries. Tests
  cover nested failures and batches larger than the journal capacity.
- Existing routing candidates and reusable baselines remain valid after an
  invisible failed transaction when all source context is restored. A published
  edit, its undo, and a different subsequent edit never reuse a revision or admit
  a candidate from the wrong state. Save/path/session guards remain effective.
- Scene consumers observe undo/redo and cancellation of visible interactive edits
  correctly. Tests exercise these paths alongside atomic command failures and
  retained redo history. `UndoStack::state_id()` is not substituted for the public
  revision or treated as a complete candidate/cache identity.

## P2 — persisted requirements and evidence

The [schematic requirements API](mcp-design.md#schematic-requirements) stores
fixed symbol origins and orientations, allowed origin rectangles and pin-to-net membership by
UUID. It reports live and proposed results, and hard failures or missing
references block declarative schematic apply. Rules are a transactional
project asset with version, source and severity.
On the ESP32-C3-WROOM-02 dev board, the module origin, reset capacitor region
and EN membership all passed. A preview disconnecting EN reported the failed
membership and was refused at apply. LibrePCB 2.1.1 opened, passed ERC and
saved the project, preserving the asset byte for byte. Foilfern reopened it
and reproduced all three findings. The stdio test also covers undo/redo,
stale previews and native project archive export.

The [board requirements API](mcp-design.md#saved-board-requirements) stores
device regions, pad proximity, anchored trace limits, per-net layer and via
rules, routing priority and protected trace/via UUIDs. Builtin search uses
the saved per-net rules. Placement and routing candidates carry measured
before/after evidence and the same rules gate apply. Explicit removals
still use the caller's UUID allowlist.

Continue P2 with selected reference-coverage targets and broader RF/crystal
acceptance. Reuse native DRC, keepouts and locks where their semantics match.

Done when:

- ESP32 RF/crystal restrictions and ESP-PD-Sink fixed interfaces and local
  placement regions survive save/reopen, renames and undo/redo.
- Every supported requirement is evaluated during relevant candidate preparation
  and apply. A hard violation refuses apply; unsupported or unmeasured properties
  report `not_checked`, never a pass. Impedance/thermal claims remain unverified
  unless a separate supported check actually runs.
- A constraint edit invalidates candidates and cached evidence made under the
  old requirements, even when copper has not changed. Deleted/replaced targets
  produce an explicit unresolved-reference result.
- A sidecar, if selected, participates in transactional save, undo and archive
  handling. Upstream open/save preserves it in a round-trip test; no unsupported
  native S-expression fields are introduced.
- A requirement-to-evidence report identifies affected objects, measured value,
  threshold, source and artifact revision. Existing native rules have one owner,
  not conflicting copies in native settings and the requirement document.

The archived `review/intent.json` files are inputs to this design, not an
implemented persistence or enforcement API.

## P3 — progress, budgets and cancellation

Scope: connect worker lifecycle to MCP and the shared service. Report stage,
current net when applicable, elapsed/remaining budget, best fully checked candidate
and stop reason. Limit active workers and queued work independently of the existing
limit of eight retained candidates.

Schematic previews now use detached workers. The server admits one preview
at a time per shared state and leaves the project available during planning,
ERC and rendering. A changed or reopened project refuses publication.
Clients can inspect the stage, request cancellation, or supply a budget.
The worker stops at phase, document-item and comparison-frame checkpoints and
records a terminal outcome. On the imported ESP-PD-Sink sheet, stdio requests
to cancel during rendering were acknowledged while the renderer was still
working. The worker then returned `cancelled`, kept the revision and history,
and admitted another preview. An in-flight frame or snapshot capture can run
past the requested budget. The board workflow and its acceptance remain below.

On the clean `2aad834` debug build, a two-frame preview of the U6 region was
cancelled 900 ms after the client observed the render stage. Three requests
were acknowledged in 1.8–7.5 ms and returned `cancelled` in 0.12–1.16 s from
the request. The same build returned `budget_exhausted` after 83 ms when a
20 ms budget expired during snapshot capture in a separate run. These samples
describe the cooperative stop behavior on one host and sheet.

Done when:

- A long preparation exposes progress while the project remains usable. Competing
  requests hit a documented admission/queue bound rather than starting unlimited
  snapshots; stdio and embedded HTTP exercise the same service semantics.
- Cancellation and budget expiry are exercised during search and validation.
  They stop at documented bounded checkpoints; the acceptance report measures
  acknowledgement and worker-stop latency on the frozen fixtures.
- Cancellation leaves live model, history and files untouched. Only an already
  fully validated candidate may remain applicable; unfinished work is explicitly
  incomplete and cannot pass the normal apply gate.
- Closing/replacing a project or editing during work prevents stale publication.
  Worker capacity is released on success, refusal, cancellation and failure.
- Stop reasons distinguish completion, budget exhaustion, cancellation and error.
  A transport timeout is not presented as proof that CPU work stopped.

## P4 — diagnosed local repair and placement alternatives

Scope: use diagnosed blockers to generate a bounded set of local-via, authorized
rip-up, rotation and allowed-area movement alternatives. Build on the existing
candidate service, pad escape and exact checks. Do not change hard requirements
internally to make a route succeed.

Shipped: compare supplied or region-generated centers and angles for up to
two devices, with protected copper, device-relative return vias, checked plane
contacts and pad-to-pad limits. The background worker orders generated poses
by the requested path objectives and rejects fixed copper conflicts before
routing. Optional obstacle guidance tries poses away from fixed copper.
The `max_shift_mm` alternative uses sampled routing failures, checks
the original pose and refines successful moves within authorized radii.
Repair trials accept exact removal UUIDs, retained branch endpoints, an
explicit target escape and hard pad-pair path limits. On ESP-PD-Sink,
joint routing closed both ESP_EN gaps while reconnecting the authorized
GPIO4 branch between its retained via and junction. See the
[routing research results](benchmarks/routing-research.md).

Diagnosis can follow a failed continuation through a staged escape and
propose local branches with retained endpoints. On ESP32-C3, this exposed
the Bottom GPIO2 diagonal and V3V3 branch. An authorized joint repair
closed GPIO6 while preserving the C5 lead and the original GPIO2 layer
change count. The worker generates escape sites from the pad and compares
routes over user-authorized branches. Diagnosis can reuse failed additive
searches to link those sites with the neighboring branches that blocked
them. The operator can select a site and authorize each branch in a new
repair request. For each permitted group, generated launch screening now runs after removing
its copper in a snapshot. Diagnosis can also use rejected trials to propose
branches from exact DRC blockers and report new neighbor gaps. The fresh
36-device ESP32-C3 board supplies two additional acceptance gaps
(GPIO7 and UART_RX).

Declarative board placement can also propose local branch repairs from
the placement's DRC conflicts and moved pad attachments. After exact
UUID authorization, the router uses the same retained anchors at their
final positions and the design preview checks the composed patch.

Done when:

- The preserved STM32 local-via case and all six ESP32-C3 comparison gaps can be
  repaired through the product's diagnosed alternatives without an external
  scratch coordinate-search program or native-file editing. Record the exact
  allowed movements, copper permissions and budgets used.
- Each proposed repair identifies its blocker, strategy and affected objects.
  Locked devices, protected RF/clock geometry and unlisted copper are preserved;
  whole-board checks catch newly severed plane connections outside the target.
- Results separately report validity and objective progress (`improved`,
  `unchanged`, `regressed`). Compare target connectivity/requirements before
  softer costs: disturbed objects, vias and length. A safe no-op is not described
  as a useful repair merely because it is acceptable.
- Bounded placement candidates apply and undo placement and copper together.
  Side changes and pin swaps are explicitly unsupported until their own circuit,
  attachment and requirement checks exist.
- Failed/budget-limited cases retain useful diagnostics. Cheap search filters
  may reject trials; only full model validation can approve a candidate.
- Matched replays preserve netlist, check results, save/reopen compatibility and
  protected geometry, with runtime and agent effort reported alongside quality.

Extract pad-access, ordering and rip-up responsibilities from the existing router
when needed for these cases. A new engine or wholesale rewrite needs matched
benchmark evidence beyond the familiar fixtures.

## P5 — shared visual candidate review

Scope: display the existing frozen candidate in the desktop board view, with
added/removed copper, moved components, remaining connections and DRC locations.
Use the same IDs, revisions and apply/discard operations as MCP.

Schematic MCP previews can return matched before/after images at a common
scale and origin, including sheets with imported bitmap images. Callers can
also request a sheet-coordinate rectangle for a close-up of the same change.
The desktop board overlay has its own acceptance below.

Done when:

- Selecting a candidate overlays its changes without modifying the live board,
  dirty state or undo/redo. Baseline and candidate geometry are distinguishable.
- The user can inspect changes and evidence, apply once, discard, undo and redo.
  A concurrent GUI or MCP edit marks the proposal stale and refuses apply.
- GUI application reproduces the same geometry and validation as MCP application
  of that candidate; no search is rerun on apply.
- Headless interaction tests cover the lifecycle and screenshots are reviewed.
  A real desktop pass covers navigation, selection and review on a populated board;
  software/headless success alone is not claimed as platform acceptance.

## P6 — board completion and repeatable acceptance

Scope: make the entire creation/update/review/save/export workflow reproducible.
Use ESP32-C3 for declarative updates and last connections, ESP-PD-Sink for
placement/requirements, and a held-out board selected before planner tuning.

The [ESP32-C3 schematic replay](benchmarks/esp32-c3-schematic/README.md)
starts from an empty native project and checks the full netlist, ERC, undo/redo,
native reopen and replay after a manual annotation edit. It records the binary,
document and library hashes alongside the results and the preview image.

Done when:

- Portable manifests identify source commits, input hashes, requests, constraints,
  build profile and expected semantic results. Run the replays from fresh copies;
  generated UUIDs and volatile export metadata have explicit comparison policies.
- Record fully checked results, remaining connections, per-net regressions,
  changed copper, vias/length, runtime, MCP call count and manual interventions.
  Separate algorithm-only, agent-guided and placement-changing runs.
- For ESP-PD-Sink, review the selected gate-clamp continuation, mechanical
  interfaces, silkscreen, USB/RF references and inherited findings. Every finding
  is fixed or has a sourced, reviewed disposition; zero new errors alone does
  not close the board acceptance. Manufacturing parameters are not relaxed just
  to silence checks.
- Reopen saved native projects, run independent upstream checks and compare
  manufacturing outputs. List unverified electrical, thermal and hardware
  properties explicitly; file/export acceptance is not hardware qualification.
- The held-out result is published even if routing remains incomplete. Keep it
  out of tuning until this evaluation, and retain any new failure as a regression.

Cheap FOCer 2 follows the ESP-PD-Sink mechanical and engineering review, using the
published stack and interfaces for the first comparison. Its power/thermal
qualification requires separate analysis and hardware evidence.

## Deferred scope and maintenance

Keep upstream compatibility fixes and regressions active throughout all stages.
The old M2–M4 UI gaps remain in COMPAT.md; their existence does not make the
implemented editors pending milestones again.

After the stages above, prioritize by observed design friction:

- Films for every user: "make a video of my board" as a request to the agent.
  [`spikes/film`](../spikes/film/README.md) has the script format and the
  engine. Missing are states from the undo history in `.foilfern/`, which would
  replace the separate recording, a tool that returns storyboard and pictures
  to the agent, an encoder without ffmpeg on `PATH`, and a build that does not
  add Bevy to everyone's server.
- Table-driven part creation, verified R/C/L/connector templates, and richer
  import/provenance reports using the existing library model.
- Typed mechanical hole/slot and mixed-arc contour editing; connected-footprint
  side changes where real replays require them.
- Interactive shove routing, general length tuning and electrical
  calculations after their requirements and acceptance cases are specified.
- Package-editor 3D, shared GPU textures, broader STEP/KiCad import coverage,
  printing and ordering integrations.

Additional routing engines and calculators do not bypass native validation.
Update this roadmap when a stage's acceptance evidence exists; keep measurements
in benchmark reports and current API behavior in the owning design documents.
