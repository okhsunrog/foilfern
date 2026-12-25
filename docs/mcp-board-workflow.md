# Designing a board through MCP

This guide is available from the server as `librepcb://guides/board-design`
and from the command line as `foilfern-mcp guide board`. Use `tools/list`
(or `foilfern-mcp tools NAME`) for the exact schemas of the running
version. Everything below works through the server alone. The server
speaks millimeters and degrees, with the y axis pointing upwards. Each
write tool is one undo group shared with the desktop application.

## Start or resume

Call `server_info` first. If a project is already open, inspect
`project_summary`, `history`, `schematic_list`, `component_list` and
`board_get` before changing it. An embedded server edits the user's active
project; opening another project is a lifecycle operation, not a prerequisite
for every task. Use the existing session instead of launching a standalone
server against a project already open in the application.

For a new design, reuse the workspace reported by `server_info` or open or
create one if none is open. Then call `project_create`. It creates a first page
and board by default. A workspace is needed to discover and install parts;
projects keep their own copies of library elements.

Keep the requirements explicit: circuit function, supply voltages,
interfaces, component constraints, dimensions, layer count and fabrication
rules. Ask for missing electrical requirements before making consequential
choices. Derive pin functions and ratings from the part's datasheet, and
follow its recommended layout where it has one;
matching a library name is not evidence that the part fits the circuit.
`server_info.host_tools` tells whether this host can turn downloaded
datasheets into text for `docs_query` and `part_validate`: `ocr` recognizes
them with `mistral_ocr` (use `parts_acquire` with `docs:"ensure"`), and
`pdf_extraction` reads the text layer and page images with Poppler. Without
both, say which pin facts were not checked against a datasheet.

## Start from a KiCad design

Use `project_create` with `kicad_schematic`, `kicad_board`, or both. Write
to a fresh directory. Source files are read only.

- A PCB alone supplies its physical components, pad-to-signal mapping,
  placement and nets. No schematic is synthesized. The default retains
  the routed board.
- A schematic alone uses the embedded symbols of a `.kicad_sch`, or the
  matching `<root>-cache.lib` next to a KiCad 4/5 `.sch`. Keep referenced
  sheets at their relative paths. Each instance becomes its own page.
  Sheet pins and hierarchical labels connect parent and child. Local labels
  keep their sheet scope. Global labels and power symbols span pages.
  Set `create_board: false` for just the schematic.
- With both files the importer checks physical pin assignments against
  the schematic. It rejects disagreements and ambiguous assignments.
  The default starts a fresh routing run from placement and pours.

| `kicad_routing` | Kept from the board |
| --- | --- |
| `preserve` | Placement, tracks, vias and copper zone outlines |
| `reroute` | Placement and copper zone outlines |
| `reroute_thermal` | As `reroute`, plus existing arrays of through vias enclosed by SMD lands |
| `placement` | Placement only, including footprint copper |

Use `reroute_thermal` on a routed donor when the existing pad drill
patterns are part of the input. KiCad does not label their purpose.
The importer requires two or more distinct through-via centers on the
same net inside a single SMD land. The entire via annulus must fit.
Inspect `board_get` and `board_assembly_review` before routing. This mode
does not authorize new drilling in any land.
The report includes the selected trial and any automatic thermal relief
review. Check `routing_warnings` for KiCad's dangling tracks, dangling
vias and connection-width warnings after refill. These are separate
from new DRC errors.
For tracks below `min_connection`, `narrow_copper` counts those entirely
inside same-net pads separately. The polygon check uses outer trace
bounds and inner pad bounds. A partial overlap counts as exposed.
`wide_net_lengths` groups centerline lengths by actual width on nets
whose assigned class prefers wider traces than Default. It skips competing
width preferences and counts reduced segments completely inside pads
separately. These lengths do not account for current through pours.

All modes keep the board outline, supported keepouts, mask and paste
polygons, layer count, thickness and supported rules. Standard through-hole
pads retain the full copper land on inner layers. Inspect custom padstacks
and unused-layer removal separately. KiCad board keepouts that explicitly
allow pads and prohibit both tracks and vias keep that distinction in
Foilfern. After a zone edit the broader native copper prohibition applies.
LibrePCB always sees that broader prohibition. Back-side footprints
can include custom pad primitives, trapezoids and chamfered rectangles.
Mixed rounded and chamfered corners retain both shapes. A sibling
`.kicad_pro` supplies rules and exact net-class assignments. Older files
can supply setup and net classes directly. Verify the resulting rules,
especially annular rings inferred from the legacy minimum via and drill
diameters. Use `planes_rebuild` before measuring connectivity after reopening.
Unannotated mounting footprints with only unconnected non-plated holes
receive free H references. Duplicate electrical designators stop import.
Native plane fills can differ from KiCad. Curved tracks are segmented.
Board `gr_text` on copper survives all three modes as locked, filled
NewStroke polygons. Check the artwork before release. Conversion resolves
title-block fields on import and rejects unsupported fonts and markup.
A KiCad run crossing a pad can require a split and an internal anchor link
to represent the same connection in LibrePCB.

Inspect `board_get.net_ties` for each declared group, participating pad
UUIDs, nets and verified physical contacts. A local connection leaves
the circuit nets separate. A missing bridge keeps its copper blocked.
Review warnings, `netlist`, `erc_run` and `drc_run` before routing. Buses,
alternate schematic bodies and multiple outer board contours are unsupported.

## Discover parts and build the schematic

For new native schematics, read `foilfern://guides/schematic-design` and create
functional groups with `design_preview`. Combine `add_components`, bounded
`block.members` placement and local `wire_groups` in one document. Preview
measures the fields, places the group and draws its local connections before
returning the image and annotation findings. The `rc-lowpass` example shows
this creation workflow.

1. Use `library_list`, then `library_install` for missing official libraries
   (for example `{"libraries":["LibrePCB Base"]}`), or `library_rescan`
   after installing local libraries.
2. `library_search` accepts several words, such as `resistor 0805`.
   Inspect a candidate with `library_element`: signals, device pad mapping,
   footprints, and symbol variants with their gate and pin mappings.
3. For an exact supplier part, call `part_import` with its LCSC ID or MPN.
   Pass its returned `add_component` arguments directly to `component_add`, adding
   a designator/position if desired. Purchasing data is copied into the instance
   in the same undo step. Check the returned `part_selection.selected`; no raw
   mutation or design document is needed. `selected_part` can disambiguate native
   parts by MPN, manufacturer and supplier attributes. The same selector works in
   `component_update` without recreating the instance. A device with only one
   native part selects it automatically; multiple choices remain explicit.
   For a generic device, pass its device or component UUID to `component_add`. A name
   search can be ambiguous. Set `device` explicitly when selecting among
   compatible devices; inspect the returned selection and warnings.
   Set `symbol_variant` to a UUID returned by `library_element` when a
   particular symbol representation is required. The default follows the
   project's norm order. All gates of that variant are placed.
4. Add pages with `schematic_add`; select them through `component_add.schematic`.
   Multiple gates of one component must stay on the same page in the current
   model. Use `symbol_move` with `gate` (suffix, index or UUID) to position
   an individual gate. `component_get` lists the actual placed gates and pins.
5. In grouped documents, set component `connections` and local `wire_groups`.
   For individual edits, connect by electrical intent with
   `{"net":"VCC","pins":["J1.1","R1.1"]}`.
   Include `"assign_only":true` when you plan to draw explicit paths in step 6.
   A pin address uses a pad number or component signal name, not an assumed
   schematic pin number. Inspect the library mapping to resolve ambiguity.
   Supply symbols force their net name. Cross-page connections use net labels;
   they do not need geometry spanning sheets.
6. Use `netlist` and `component_get` to verify actual connectivity. For
   precise wiring, pass `assign_only: true` to `connect`, then read the pin
   coordinates with `schematic_get`. In `design_preview`, bind keys to
   component designators or UUIDs and use `wire_groups` with explicit paths. For example,
   with `r` bound to R1, a labeled stub on EN can use
   `{"net":"EN","paths":[["r.1",{"x":35.56,"y":50.8}]],"label":{"x":35.56,"y":50.8}}`
   if the pin lies on the same row or column as the endpoint. Branch endpoints
   on another path become junctions. Set either coordinate to
   `{"pin":"r.1","offset":2.54}` to place it relative to that pin after
   placement. Add `notes` with `text`, `position` and
   `height` in mm for page annotations. Inspect the render, then use
   `design_apply`. Check `erc.introduced` for new electrical findings and
   `board_impact` after removing parts or changing a pin's net. Review
   `requirements.blocking_requirements` if the project has saved requirements.
   Use `block` for local placement and
   `schematic_tidy` when you intend to replace the layout and wiring of an
   entire sheet. Inspect each sheet for label collisions and circuit grouping.
   Use `symbol_text_move` with `text: "name"`, `text: "value"`, or a text
   UUID from `schematic_get` to adjust an annotation without moving the
   symbol or its pins.
7. Run `erc_run` and resolve the reported messages. ERC checks structural
   electrical rules; it does not establish that a circuit meets its ratings,
   timing or analog requirements.

## Schematic readability

Read `librepcb://examples/esp32-c3-devboard` for a complete `design_preview`
request. It demonstrates sheet creation, exact library parts, visible local
wires, net-label branches, notes and intentional no-connect marks.

Draw each local circuit with continuous wires so its function is visible on
the page. Use labels for signals that continue in another block or sheet. At
a local junction, put that label on a short side branch in a clear direction.
For example, draw the RESET pull-up, capacitor and switch as one circuit, then
take a short horizontal branch from their shared node to the `EN` label. Use
an explicit `wire_groups.paths` endpoint at the junction and place `label` on
the branch. The same convention applies to a BOOT pull-up and switch.

Mark pins confirmed to be intentionally unused with `no_connects` in a
design document, for example `{"U1.IO18/USB_D-":true}` when `U1` is a
document key. Foilfern draws a cross at each marked open pin and also displays
no-connect flags imported from KiCad. ERC still checks required connections.

## Lay out the board

Set `board_set_outline` before routing. Read the board's manufacturing
profile with `design_rules_get`. Use limits from the selected fabricator,
then use `design_rules_preview` to see the changes and their effect on DRC.
Apply the reviewed patch with `design_rules_set` and the preview's revision.
`inner_layers` counts inner copper layers. A value of `0` means two total
layers, and `2` means four. Save the applied profile with `project_save`.
`net_class_set` assigns routing dimensions to selected nets, and a
`min_clearance` larger than the one of the board where nets need more distance.
Omit `trace_width` from builtin routing requests to honor the per-net
widths. An explicit value applies to all selected nets. A net class sets
the default for future routing, so use `trace_update` or reroute selected
connections to change existing copper. Check DRC after resizing.

Before spending time on routing a dense grid, inspect `pad_escape` in the
`design_rules_get` result. For an enclosed
round pad in a square array, `trace_blocked` rules out even a minimum-width
trace at nominal dimensions. If `via_center_excluded` is also true, adding
layers alone leaves both restrictions in place. Compare process options
with `design_rules_preview`. A `zero_trace_margin` finding deserves review
with the fabricator even if a test segment passes DRC. An empty list covers
only the rings counted in `checked_rings`. Compare the fabricator's
opening-to-trace spacing with `mask_to_trace.tightest_upper_bound_mm`
even when all trace exits have space. For example, with 0.50 mm pitch,
0.20 mm copper, 0.30 mm mask openings and 0.10 mm traces, a centered
trace leaves 0.10 mm to copper but at most 0.05 mm to either opening.

Use `board_polygon_add` for graphics or cutouts: pass a LibrePCB board layer
ID such as `top_legend` or `brd_cutouts` and at least three vertices in
millimeters. The path closes automatically. `board_get` reports the geometry
and IDs of non-edge polygons under `polygons` and board edges under
`outlines`. To connect a copper polygon to a net, use `plane_add` with a
custom `outline`, then rebuild planes.

DRC does not know how large the head of a screw is. Keep the copper around
mounting holes away before you draw pours, for example with
`keepout_add {"around":["H1","H2"],"diameter":7}`. It also takes a polygon
`outline`, `layers` and what to `forbid`.

Plan one functional group at a time. Start with the mechanical constraints,
then place the power paths, decoupling and sensitive signals. In
`design_preview`, give each member of `board_layout.placements` a position
or a `relative_to` pad anchor.
Select the intended footprint and rotation. Lock mechanically fixed parts.
Review DRC and changes to existing copper before `design_apply`. Use
`device_place` for a single device. Check `board_get` and `render` before routing.

On a routed board, add `board_layout.repair` to see eligible local branches
and explicitly authorize the UUIDs for replacement within the same preview.

`autoroute` supports `backend: "auto"`, `"builtin"` or `"freerouting"`.
Auto uses an installed Freerouting executable when supported and otherwise
uses the built-in router. Net and layer filters apply only to the built-in
router. `specctra_export` and `specctra_import` support external routing.
Use `trace_add`, `via_add` and `trace_remove` for targeted routing changes.
An endpoint at the exact centre of a pad, via or existing junction on the
chosen layer reuses that anchor. Multiple matching anchors require an
explicit pad reference or UUID. A free point creates a junction. There
is no distance tolerance. Inspect `from_anchor` and `to_anchor` on each
returned segment. Native anchor order can differ from drawing order.
Use `trace_update` to change existing widths in one undo step, for example
`{"nets":["VCC"],"width":0.2}` or `{"uuids":["<trace UUID>"],"width":0.25}`.
It preserves trace identities, anchors and layers. Inspect its before/after
validation: increasing width can remove width errors while adding clearance
errors. Undo a regressing change rather than assuming wider copper is valid.
Check `unrouted` after routing. It measures current air wires with rebuilt
planes even immediately after opening a project.

Routing and SES import return `validation` from full before/after DRC on
the applied project. Inspect actual `unrouted_after`, `new_error_count`,
`new_errors`, `netlist_preserved` and `drc_clean`. New errors or incomplete
checks make the result `partial`, even when no air wires remain. Existing
errors stay visible; `complete` can still have `drc_clean: false`. Inspect
the candidate or undo the whole operation before trying another approach.

Add copper planes with `plane_add`, rebuild with `planes_rebuild`, and run
`drc_run`. Use `plane_set_outline` with the plane UUID to change the extent,
clearance or other rules of an existing pour. Inspect both board
sides with `render`. Resolve errors and review
warnings; a zero error count alone does not validate the physical design.
A warning that stays after review, such as a silkscreen line narrower than
the rule inside a library footprint, can be approved: pass the `approval`
text of its `drc_run` message to `drc_approve` (`erc_approve` does the same
for `erc_run`). Approvals are saved with the project, and DRC lists them
separately.

`plane_diagnose` runs the normal fill on a snapshot without editing the board.
With `{}` it lists the areas of 2 mm² or more without a connection in all
planes, the largest first. A `stitching` in `routing_copper_prepare` gives them
vias. For a single plane pass its UUID from `board_get`. The report then shows
the count and area of connected, discarded, kept-island and netless fragments
at the final island filter. Each fragment has board-space bounds in mm, with
discarded islands listed first. Pass `probe: {"x": 34.2, "y": 25}` to test
whether a point is inside any fragment, including discarded ones. Use `offset`
and `limit` to page through the report and `expected_revision` to pin it to
your read.

For a discarded island, choose a via center using `probe` and an existing
same-net anchor on another copper layer. Pass `plane`, `position`,
`from` and `from_layer` to `plane_stitch_prepare`. Supply `points` for
intermediate lead vertices and `trace_width`, `via_drill`, or `via_size` to
override the editor defaults. The candidate requires the via center to
belong to a connected fragment after fill. Its report gives the fragment
areas at the site before and after, plus full DRC and connectivity checks.
Use `routing_preview` to inspect the exact copper edits and `routing_apply`
to commit an acceptable candidate as a single undo step.

If ground has its own layer, give the small ground pads their vias before you
route the signals, which could cut them off later. Call
`routing_copper_prepare` with
`{"vias_beside":[{"net":"GND","drill":0.3,"size":0.6,"width":0.3}]}`. Each SMT
pad of the net without a trace or via gets one at the nearest free place off
all pads. `no_place` names the others.

To join ground pours all over the board, call `routing_copper_prepare` with
`{"stitching":[{"net":"GND"}]}` after routing. It spreads vias evenly over the
copper all pours share. `reach_mm` sets how far a free place may be from the
next connection. Islands of the pours, which the fill would drop, get a via as
well.

Leave unused islands discarded. Use a stitch when the recovered copper
serves a specific connection or return path. Inspect both layers around a
critical signal before and after the edit. The stitch check confirms the
fill at the via center.

Use `reference_coverage` to measure selected signals over a reference pour.
For the STM32 board, the request is

```json
{
  "reference": {
    "signal_nets": ["SWCLK", "SWDIO"],
    "reference_net": "GND",
    "reference_layer": "bottom"
  }
}
```

The report gives the checked length, uncovered intervals in board mm and
the trace count on unchecked layers. A null `covered_fraction` means there
are no checked traces on adjacent copper layers for that net. The check
uses the rebuilt pour and the trace centerlines. It includes gaps from holes
and clearances, including around signal vias.

Pass the same `reference` object to `routing_preview` for a fresh candidate.
The `reference_coverage` section shows before and after measurements and
the resolved and new intervals per signal. A shorter gap can have a
resolved interval alongside its remaining uncovered portion. Gap lists
have separate `gap_offset` and `gap_limit` fields inside `reference`.
Length totals cover the full lists. Keep using the candidate's DRC and
connectivity checks when deciding whether to apply.

If traces of another net open the pour below a critical net, call
`routing_detour_prepare` with `{}`. It searches a way around the critical
nets for them, for example below a connector body, and returns a checked
candidate with the coverage before and after. A crossing which stays has a
reason in `detours.remaining`.

A clean DRC says nothing about the length of a line. Read the warnings of each
candidate: `long_nets` names lines which the router led around the board. Take
fast, analog and fault lines out of the request then, and route them alone and
first. An order of pins which does not fit is the usual cause.

Use `trace_path_measure` to compare the explicit routed path between two
same-net pads without collecting trace segments manually:

```json
{"board":"default","from":"OLED1.28","to":"C21.1"}
```

The result identifies its project, board and revision, resolved pad identities,
centerline length in mm, layers, traces and unique via anchors. Supply
`expected_revision` when reviewing a particular snapshot. UUID endpoint objects
also work, for example `{"component":"<instance UUID>","pad":"<pad UUID>"}`.
An ambiguous pin refuses; specify its physical footprint pad UUID.

Inspect `status` before using the length. `not_measured` with null length means
no explicit anchored trace path was found, including cases joined through a
plane. It does not mean disconnected or zero length. Plane copper, unanchored
copper overlaps and via barrels are excluded; continue using `unrouted`,
reference coverage and DRC for connectivity and reference checks.

## Give the router a rough way

You see which side of a part a line should pass, the router knows every
clearance. `sketches` of `routing_prepare` and `routing_compare` join both: give
the ends and a few landmarks, and it finds the exact path between them.
Several lines run side by side as a bus, and change the layer in one row of
vias:

```json
{"sketches": [{
  "lines": [{"from": "U1.15", "to": "U3.21"}, {"from": "U1.16", "to": "U3.22"},
            {"from": "U1.17", "to": "U3.23"}],
  "path": [{"right_of": "L1"}, {"between": ["C5", "C7"], "layer": "inner2"},
           {"below": "U3", "layer": "top"}],
  "corridor_mm": 2.5
}]}
```

If you know the way and the widths exactly, as for gate drives, use `bundles`
of `routing_copper_prepare` instead: a `path` for the middle, a `gap` and a
`width` for each line. It works out the corners and the fans to the pins.

A line which measures at one pad of a power net needs a `sense_line` in
`board_requirements_set` first. Otherwise the router may join it with the power
copper on the way, and DRC does not object.

Route buses and lines whose way matters like this before the rest, apply them,
and leave the remaining nets to the ordinary search. If the way is too narrow,
a warning says how much room the lines need, how much there is, where, and
between which objects. Move the way or a part then. A wider corridor lets the
lines avoid more, but it also lets them go where you did not mean.

## Review builtin routing before applying it

For a fixed placement without traces, vias or planes, start with one
`routing_prepare` call. Supply actual trace and via sizes and permitted
layers. Whole-board requests default to negotiated routing. Read
`routing.effort`, `validation.after` and the final air wires. A chain of
open connections around an inaccessible pad can shrink to a single gap.
Use `negotiated: true` for the same search on an explicit subset.

For a second strategy on a dense placement, `order: "regional"` estimates
how many tracks and vias fit between regions before routing. One
`routing_compare` request can evaluate it alongside the normal result.
Each trial preserves trace and via dimensions. If the automatic grid
would be coarsened on a bare board of four or more layers without
pours or layer preferences, a refined `constrained_first` search starts
the comparison. Explicit pitch and layer selections stay fixed.

```json
{"options":{"trace_width":0.2,"via_size":0.6,"via_drill":0.3},
 "automatic":{"max_trials":2,"keep":1}}
```

Read `automatic.attempts` to compare the discarded trial as well as the
retained candidate. Check the per-trial `effort.regional_paths` and
`effort.saturated_boundaries`. These count planned paths and saturated
resources. Confirm the final air wires and DRC.

Use `routing_prepare` with optional `board`, `nets`, `layers`, `trace_width`,
`via_drill`, `via_size`, `grid_pitch` and `expected_revision`. It returns an
opaque `candidate`, full validation and remaining connections without changing
the live board. Inspect its exact patch through `routing_preview` (paginate with
`offset`/`limit` and `next_offset`). Check `validation.acceptable`, `drc_clean`
and remaining connections separately. Apply with `routing_apply` and the
candidate ID, or release it with `routing_discard`. Any intervening edit, even
an edit followed by undo, can make a candidate stale. Saving can also invalidate
its text attribute context without advancing the revision; prepare again instead of
changing its revision. Apply preserves the reviewed geometry and is one undo.
Candidates are session-local and disappear on closing the project. This first
stage supports builtin only and returns data previews, without a GUI overlay.

For the last signals on a partially routed board, start with
`routing_compare` and the physical constraints. Layer limits apply across
all passes. A small example for a two-layer board follows.

```json
{
  "options": {"layers": ["top", "bottom"], "trace_width": 0.2},
  "automatic": {}
}
```

Inspect `automatic.stop_reason` and the selected attempt's remaining opens,
added vias, bends and trace length by layer. Automatic mode keeps one
reviewable patch by default. Set `automatic.keep` to 2 for alternatives.
Use `routing_preview` on a non-null `recommended` before `routing_apply`.
Explicit search settings are fixed across attempts.

For manual comparisons choose two or three orders or via-cost trials.
Use `refill_passes` to retry open plane-fed nets after the initial search
and recheck. Automatic whole-board comparisons may reconnect a plane cut
by the current trial. An explicit net filter restricts repairs to that
list. In manual workflows include any complete plane nets you want the
router to restore. Failed repairs leave the previous copper intact. Check
`added.plane_layers` on each automatic attempt for signal traces on
board-sized pours. Use `avoid_courtyards` to exclude the projected
courtyards of selected components on all copper layers.

Candidates live in the server session. From the command line each
`call` or `batch` is a new session, so run the comparison and the apply in
one batch, or keep the recommended candidate with `--patch FILE` (on `call`
or `batch`) and replay it later with `routing_apply` `{}` plus `--save`.
A result that will be lost says so in its warnings. Always use the checked
recommendation. A null reference stops the apply step.

### Boards with ground pours

Traces cut pours, so a connection that looked complete during search can
open when the planes are refilled. Every candidate reports the result of
the final fill in `validation.open_connections`: each open net with its
count and sampled connections named as `designator.pad` (or `via`), and
`routing_compare` repeats the list on every candidate row. A warning
names the first few. For a two-layer board with a GND pour:

1. Route the signal nets first: `routing_prepare` (or
   `routing_staged_prepare`) with `nets` listing every net except the pour
   nets, then apply.
2. Add or rebuild the pours with `plane_add` and `planes_rebuild`.
3. Route the pour nets that are still open, for example
   `{"nets":["GND"],"refill_passes":2}`, and check
   `validation.open_connections` is empty before applying.

`routing.remaining_air_wires` also reflects the final fill for the
requested nets; a connection that only opened at the fill has reason
`plane_refill`.

A whole-board `routing_compare` with `automatic` does this for you on two
layers with a pour on each side: when a trial cuts a pour net's land off
(for example the GND pin of an ESD array between D+ and D-), later trials
first give such boxed-in SMD lands a short lead and via into the opposite
pour, and refill passes may tap the opposite pour as well. Set
`automatic.plane_fanout: true` to fan the boxed lands out from the first
trial.

```json
[
  {"tool":"routing_compare","arguments":{"automatic":{},"options":{"critical_nets":["USB_DP","USB_DM"]}}},
  {"tool":"routing_apply","arguments":{
    "candidate":{"$ref":"0#/structuredContent/result/recommended"},
    "expected_revision":{"$ref":"0#/structuredContent/result/base_revision"}
  }},
  {"tool":"project_save"}
]
```

```json
{
  "options": {"pad_escape": true, "grid_pitch": 0.1, "refill_passes": 1},
  "orders": ["shortest_first", "longest_first", "constrained_first"]
}
```

Use `routing_prepare.order` for a single known order. Manual comparison uses
`orders` or `trials` instead. Omit both to try the three default orders. Include `regional` explicitly for a manual comparison. Other options,
including `critical_nets` and `expected_revision`, are shared.
Compare the ranked candidates' DRC, open connections, via count and total
trace length. Preview the recommended ID or choose another. Applying a
candidate that changes the board makes the other IDs stale; discard them
to free their slots.

If routes cut across a supply layer, try a soft preference such as
`"layer_cost_percent":{"inner2":200}` and inspect the new via count and
plane fragments. `"bend_cost":0.15` charges a 45° grid turn like 0.15 mm
of normal travel. Use `layers` or saved net rules for a hard limit. Avoid
copying these example weights to every board.

Use `neck_down` for short pad escapes on a wider net. For example,
`{"nets":["V3V3"],"neck_down":{"width":0.2,"max_length":1.0}}`
uses the net-class width for the main route and allows up to 1 mm
of reduced width at each pad. The board and net-class DRC minima
raise the requested narrow width when necessary. Inspect
`routing.trace_width_profile` in the candidate for the total length
at each width and the exact reduced-width segments. Profile dimensions
and segment coordinates use integer nanometers, like the mutation preview.

Use `routing_diagnose` with `net` to inspect remaining endpoint access and
local clearance blockers. It accepts the builtin `grid_pitch`,
`trace_width`, and `layers` options. `probe_length` sets the length in mm
of each straight probe. Access points come from the builtin grid. A straight
probe checks local clearance along one direction.

Use `routing_via_prepare` to connect two same-net anchors on different
layers through one via. Pass each endpoint and its layer. For example,
`from: "U1.21"` on `top` can connect to a junction UUID from
`board_get` on `bottom`. Omit `position` for a search around the first
anchor, or provide an exact via center in board millimeters. Inspect
`via_connection` and the patch with `routing_preview`, then apply the
candidate with `routing_apply`. The preview uses integer nanometers for
the via position, bends and dimensions.

Use `routing_edit_prepare` for grouped changes to existing copper. In
`vias`, provide `uuid`, `drill`, and `size` in mm. In `moves`, provide
`kind` (`via` or `junction`), `uuid`, and an absolute `position` in mm.
The same via can be resized and moved in one request. Attached traces
follow the anchor and retain their UUIDs. Review the candidate with
`routing_preview` and commit it with `routing_apply` after checking
`validation.acceptable`. An edit that increases the rebuilt air-wire count
on any net is refused.

Before applying a candidate, call `board_assembly_review` with its ID.
Start with `{"candidate":"<uuid>","limit":3}` to see the summary, changes
and first contacts. Review newly exposed drills and clipped marks. Use
`board_assembly_review {}` for the live board. Inspect the mask side,
opening and package reference at each location before moving parts.
After exporting, open the Gerber and drill files in a viewer or the
fabricator's preview before ordering.

In `board_get`, each via includes `effective_drill` and `effective_size`
in mm, using the same net-class and board rules as DRC. The `drill` and
`size` fields show explicit overrides and are null in automatic mode.

## Print names and labels

When the parts have their final places, add labels for connectors, pins and
the revision with `board_text_edit`. Then `legend_arrange` finds clear places
for the names of all parts around them. Where parts stand too close, use a
smaller `height_mm` that the fabricator still prints, or leave these names out
with `hide_without_place`.

## Save and deliver

After the final edits, rerun ERC, DRC and `unrouted`. `board_assembly_review`
adds what DRC does not check: vias in lands, print cut by mask openings, parts
without a 3D model and models beside their pads. When pictures of the board
matter, also give the chips in `models.unmarked` their marking: read it in the
datasheet and set the attribute `MARKING` with `component_update`. Export fabrication
files with `export_fabrication`, plus `export_bom` and `export_pick_place`
when needed. `jobs_list` and `jobs_run` run configured output jobs, including
graphics and STEP. Check the returned files and warnings; an absent job is
not a successful export.

Call `project_save` explicitly. Check `history` for unsaved changes. The
project uses upstream LibrePCB's native format; close it with `project_close`
before opening it in a separate LibrePCB process, which takes the same
directory lock. Report artifact paths, remaining messages, unrouted count,
and which visual or upstream checks actually ran.

## Recover from errors and concurrent edits

Tools return `{outcome, revision, result, warnings}`; tool failures set
`isError` and carry a stable `error.kind`. Treat `partial` and `failed`
as incomplete work and inspect their evidence. A check which did not run
cannot be treated as passing. ERC is the common exception to read
carefully: `erc_run` and `design_review.erc` report `clean: true` when no
unapproved error or warning remains, and `partial_reason:
"metadata_coverage"` when the outcome is partial only because the pin roles
of imported parts were not verified against datasheets.
`design_review.partial_reasons` names every cause of a partial review.

Pass the most recently observed project `revision` as `expected_revision`
on writes when working alongside the user. On `stale_revision`, re-read
the affected entities and revise the operation before retrying. Do not
blindly repeat a write after a lost connection: inspect current state first.
Use `history`, `undo` and `redo` to recover whole tool steps. They also work
in a later session or command-line call, as `project_save` keeps the history.
Call `checkpoint_create` before you try variants, such as before routing, and
`checkpoint_restore` to return. Do not copy the project directory for that.
Prefer the
intent tools over `mutation_apply`; use `mutation_schema` before the raw
mutation escape hatch (its length fields use integer nanometers).
