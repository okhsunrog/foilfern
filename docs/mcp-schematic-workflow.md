# Draw and finish a schematic

Use this workflow for new schematics and new functional blocks. A finished
schematic has checked connectivity, visible local circuits, readable annotations
and a saved native project. Initial free-space placement is a draft.

## Start with the connections

For a whole new page, describe the circuit and let the tool draw it:

1. Add all parts with `connections` by physical pad number in one
   `design_preview` and apply it. Omit positions; they do not matter. On an
   empty sheet without an explicit `add_nets` list or renames, the preview
   creates missing nets from those connections. On a populated sheet declare
   new nets in `add_nets` to catch typos. Mark unused pins in `no_connects`.
2. Call `schematic_compose` with the functional blocks in reading order:

   ```json
   {"blocks":[
     {"title":"USB-C input, ESD protection","components":["J1","U2","R1","R2"]},
     {"title":"3.3 V regulator, power LED","components":["U3","C1","C2","R6","D1"]},
     {"title":"MCU","components":["U1","C3","C4","C5","SW1","R7","D2"]}
   ]}
   ```

   Put each part into the block of the circuit it serves: a regulator with
   its input and output capacitors, a pull-up with the connector or IC it
   belongs to. Parts you omit join the block they are wired to.
3. Check the page with `design_review` and open the PNG.

`schematic_compose` draws rails and grounds with supply symbols, hangs
support parts at their pins, puts decoupling capacitors on common rails and
groups the pins of plain rectangular symbols by function. It needs the
"LibrePCB Base" library for the supply symbols. The circuit stays the same,
and one `undo` restores the previous drawing. Call it again after adding
parts or with other blocks; it replaces its own frames and titles and moves
other notes on the page below the drawing. Name a supply net it does not
recognize in `rails`. Do not combine it with coordinates, anchors or
`schematic_tidy` on the same page: those are for local edits.

For one local IC circuit, try `"auto_layout":true` with only the IC fixed.
Omit other positions, rotations, anchors, blocks and wire groups. Shunts
on shared IC rails target the IC. A part between two IC nets, such as a
pull-up or a boot switch, hangs at the less populated signal pin and
labels its rail end. Use explicit anchors to choose a different end.
Headers and other parts without a support role keep labeled stubs, so a
one-IC board with connectors needs only the IC position and each part's
`connections`. A support part without room beside its pin falls back to
labels with a warning. Check `auto_layout.labeled` and move it by hand if
it belongs next to the IC. To give a connector its own support parts (CC
resistors on a USB-C receptacle beside its ESD array), give the connector
a position too: each positioned part anchors the parts it reaches first,
and nets between positioned parts keep labels.

## Keep the reviewed layout between CLI calls

Use one preview. Save its exact operations and PNG to new files outside
the project. Inspect the result, then apply the same patch without another
preview. The apply request takes an empty JSON object.

```sh
foilfern-mcp --project project call design_preview @design.json --patch layout.ffpatch --png draft.png
foilfern-mcp --project project call design_apply '{}' --patch layout.ffpatch --save
```

Only apply trusted local patches. If project inputs changed, preview again
using new filenames. The CLI checks the source content and patch integrity.
Use a normal session preview ID instead when connected through MCP.

## Verify the saved project in one call

After saving, reopen with the CLI and run this once. Put `{"schematic":"Main"}`
in `review.json` and choose a new PNG filename.

```sh
foilfern-mcp --project project call design_review @review.json --png Main.png
```

Open the PNG directly. Read `response.structuredContent.result` for component
and device UUIDs, values, positions, connected pin groups, label counts,
layout metrics, overlaps and project ERC. Use individual tools only for
missing details. No image decoding or additional render call is needed.

For a multi-sheet project, start with a
[combined review](mcp-design.md#review-multiple-schematic-pages-together).
For example, put `{"schematics":["Power","Control"],"check_export_fields":true}`
in `review.json` and run `foilfern-mcp --project project call design_review @review.json`.
The response gives the layout checks in page order and one project ERC.
Set `include_geometry:true` to inspect pins, wires and labels without
separate `schematic_get` calls. Set `include_images:true` to render all
selected sheets. To save all PNGs without decoding JSON yourself, use

```sh
foilfern-mcp --project project call design_review @review.json --png-dir review-images
```

Choose a fresh output directory. For each page use its `render.images[0].index`
to look up the file in `result.png_paths`. On a single sheet you can also use
`schematic` and `--png` for one area of interest.

## Explicit topology

For other circuits, or to override the automatic choice, omit `auto_layout`.
Give only the fixed IC a position. Let the editor
place the passives and draw the branches in the first `design_preview`.
Start with a document like this fragment, substituting your keys and pin names.

```json
{
  "anchors": [
    {"component":"c1","pin":"1","target":"ic.VDD"},
    {"component":"c2","pin":"1","target":"ic.VDD"},
    {"component":"r1","pin":"1","target":"ic.SENSE"}
  ],
  "wire_groups": [
    {"net":"SENSE","pins":["ic.SENSE","ic.FB","r1.1"]}
  ]
}
```

Add the parts under `add_components` and assign every pin in `connections`.
Omit position and rotation on c1, c2 and r1. The repeated target makes one
continuous VDD bank. The SENSE group draws one continuous branch around the
symbol where needed. Each remaining assigned pin gets a labeled stub by
default, including separate ground stubs. Inspect the result before adding
any explicit paths. This works without looking up symbol coordinates.

For a chain, list anchors from the IC outward. For example, anchor r1.1 at
ic.OUT, then anchor c1.1 at r1.1 with `"orientation":"across"`. Put all three
pins in one automatic wire group. Omit distances so placement can leave room
for c1 between the IC and r1. To branch from the other end, target r1.2 and
group the pins on that net instead.

## Discover once

Read the complete tool catalog before starting. With the local binary, run
`foilfern-mcp tools` for all descriptions, schemas and server instructions, or
`foilfern-mcp tools design_preview` for one schema. Run
`foilfern-mcp guide rc-lowpass` for a complete small design document, and
`foilfern-mcp guide board` for the wider project workflow.

The CLI also accepts the resource names `guide schematic-design` and
`guide board-design`. For library details, use
`call library_element '{"uuid":"<library UUID>","kind":"component"}'`.
The component's variants identify its gate symbols. Query those symbols with
`kind:"symbol"` to inspect pin positions before choosing rotations.

Select exact library identities and symbol variants before drawing. Check the
actual pin mapping. A physical part needs its device UUID in `add_components`.
The selected library must contain the required symbol variant and dependencies.
A symbol-variant UUID identifies an entry inside its component. To read pin
geometry with `library_element`, use that variant gate's symbol UUID.

Use `parts_acquire` with `docs:"ensure"` for exact parts and their
datasheets together. It downloads the PDFs and recognizes them with
`mistral_ocr` as Markdown with images. New pages are paid; pages any project
of the user has read come from the shared cache. `docs:"extract"` takes only the
PDF text layer through local Poppler, and `cache:"offline"` avoids downloads
and uploads. For an existing folder, run
[`docs_sync`](mcp-design.md#api-74--project-datasheets) with `ocr_missing`
once. Documents over 150 pages get their text layer: find the pages with
`docs_query` and recognize them with `ocr_pages`. Inspect `missing` and
incomplete documents.
Use `docs_query` by part or phrase before selecting a package.
For a drawing, use `render_pages:true` with the exact `document` and
one to four PDF page numbers, even when those pages have no text.

When supplier CAD is unavailable or unsuitable, use
[`part_create_preview`](mcp-design.md#api-77--explicit-land-patterns-and-independent-checks-before-installation)
with page references, `grid` or `footprint` dimensions and one pad group per signal.
For discrete parts, pass a local `symbol_template` with the exact pin mapping.
Use `no_connect` for isolated pads and `grid.omitted` for absent balls.
Check the mapping and both images before passing `result.apply` to
`part_create_apply`. For several devices, pass 1–64 full specifications together
under `parts` in `part_create_preview`. Use `include_images:true` for
the first review. On rechecks the batch default skips rendering. Inspect
the ordered `result.parts`, then pass the complete `result.apply` to
`part_create_apply` for one library transaction. A mismatch in any
supplied reference withholds that argument for the entire batch.
Each installed device is editable locally.

Read the order table and pinout independently of the device.
Use [`part_validate`](mcp-design.md#api-75--compare-a-part-with-a-datasheet-reference)
with the exact revision and drawing. Save the reference once and replay it
after edits. Inspect the scope and unchecked items before placement.

## Compose the whole local circuit

Prefer one `design_preview` document containing `add_components`, `add_nets`,
`wire_groups` and `notes` over separately adding every part, connecting every
net and repairing every annotation. Use stable document keys throughout.

- Use `block` to pack an ordered row or column of new components into an area.
  Omit their initial `position` and set their `rotation` and `fields` during
  creation. Give fixed anchors an explicit position. Arrange signal
  flow left to right, supply above and ground below. Give separate functional
  blocks distinct areas and short titles. Keep local decoupling with its IC; `anchors` place it at the pins.
- A line can run through a part: in at one pin and out at another which the part
  joins inside. Arrays for ESD protection (USBLC6: 1–6 and 3–4), common mode
  chokes and series resistors are such parts. Give the two sides different net
  names, for example `USB_CONN_DP` at the connector and `USB_DP` at the MCU.
  With one name for both, the board needs a trace from pin to pin below the
  part, which shuts in the supply and ground pins between the lines. The
  datasheet shows the inner connection and usually a layout.
- Set each component's `connections`. Use `assign_only:true` when every
  connection will be drawn through `wire_groups`. For a component with labeled
  single-pin signal ends, leave `assign_only:false`; local groups replace their
  member stubs while the other stubs keep their labels.
- Start with `wire_groups` containing `net` and `pins`. Omit `paths` to let
  Foilfern draw the orthogonal connections and branch junctions. Reserve explicit
  paths for geometry that requires a particular route. Explicit path segments
  must be orthogonal, nonzero and include every selected pin. A vertex that
  falls exactly on a pin of the group must be written as that pin's name,
  not as coordinates (including `{"pin":…}` coordinates that resolve onto
  another pin, such as a part anchored on the wire).
  Automatic groups need at least two pins and receive net labels automatically.
  The `label` position field requires explicit `paths`.
- Pin references use document keys. If a component is declared under key
  `filter_r`, use `filter_r.1`; its designator `R1` is a separate field.
  To edit an existing part, first bind a key under `components`, for example
  `"filter_r":{"designator":"R1"}`.
- To assign orderable parts to existing instances, read `component_list`
  with `include_details:true` once. For each device with a `part_baseline`,
  copy that object into `components.<key>.part` and add a full `set` object
  with the reviewed MPN, manufacturer and string attributes. Preview the
  complete change together. Use explicit `"set":null` to remove a selection.
  Keep the original `expected` and device UUID when replaying. Check the
  native BOM and confirm the same request produces an empty diff after save.
- Put name and value styling in `add_components.<key>.fields` during creation.
  `offset` is relative to the final symbol origin in sheet axes. `rotation`
  is an absolute text angle. For a vertical passive, horizontal fields to
  its right are usually readable; for a horizontal passive, put the name
  above and the value below. Keep a consistent text height.
  These are initial styles. For a field already present in the project, use
  `symbol_text_move` with `text:"name"` or `text:"value"`, or `place_text` in a
  preview to find a clear position.
- Use labels to cross between blocks. Draw local relationships with continuous
  wires. Avoid joining unrelated functional blocks with a long shared ground
  wire solely because their nets have the same name.

Preview checks the proposed circuit and annotations and returns its image.
Its `layout_metrics` compare the page before and after, and `connectivity`
shows for each reviewed net whether it is one continuous wire or split into
labeled pieces; use it to confirm local groups are drawn as intended. Failed
routes and anchors name the parts, fields, nets or notes in the way.
Inspect that image before accepting the layout. Annotation review automatically
covers bound and new components. A preview with overlaps returns `partial`
and includes their locations and changes from the live sheet. Field edits and
local placement can be included in the same document. Preserve manual work by
limiting the managed components and wires.

## Place functional groups

Create one local group per `design_preview` document. `block.members` accepts
keys from `add_components` and bound existing `components`. Set `min`, `max`,
`direction`, `gap` and optionally `baseline` to define its area and alignment.
Foilfern measures symbol fields and existing independent wire stubs when packing
members. `gap` is clearance between occupied bounds; center spacing also
includes the symbols, fields and stubs. Keep the anchor IC and unrelated parts outside `members` when arranging
a nearby capacitor bank or pull-up row.

For imported rectangular passives, `symbol_styles` provides `capacitor`,
`normally_open_push_button` and `crystal` artwork. The crystal style takes
`resonator_pins` and `case_pins` as library symbol pin UUIDs. It adjusts the
embedded shared artwork while preserving pin anchors and circuit memberships.

Include local `wire_groups` with `pins` and omit `paths`. The block is placed
first, then these connections are drawn from the final pin positions. Existing
wires can be replaced when every pin on their segments belongs to the declared
wire group. Replaying the same document preserves the resulting layout.

## Place support parts at IC pins

For a bank, give one anchor a primary `target` and optional `bank_targets`
such as `["U1.32","U1.48","U1.64"]`. Use the same primary for the other
capacitors. All pins must belong to one net. The primary controls placement.
Loads on an anchored series pin share a wire group after placement.
A failed preview lists independent groups in `error.details.anchor_conflicts`.
No partial patch is published.

For a part that belongs to one IC pin, such as a decoupling capacitor at a
supply or DEC pin, a load capacitor at an oscillator pin or a series resistor,
use `anchors` instead of coordinates. Give the IC an explicit position (or bind
it under `components`), add the part without `position` or `rotation`, and add
`{"component":"c13","pin":"1","target":"u2.DEC1"}`. Foilfern rotates the part
so that its `pin` faces the target pin, puts it on the target pin's axis and
draws one straight wire with the net label between them. The far pins get
labeled stubs unless `assign_only` is set. The distance starts at the room
needed for the net label (at least 5.08 mm, or `distance`) and grows in grid
steps while the part, its fields or the wire would touch other items; a part
that still has no clear position fails the preview. A single labeled stub
already at the target pin is replaced. List a pin in `wire_groups` instead
when it needs a branch to several parts, and set `wire:false` to keep the
connection for your own group. Anchors apply only when the part is created.

Set `"orientation":"across"` to hang the part beside the wire instead of in
line with the pin: the classic decoupling layout with the capacitor upright
and ground below. `side` (`up`, `down`, `left`, `right`) picks where it hangs;
the default is below a horizontal pin and right of a vertical one. Several
anchors with the same `target` form a bank: they are placed across in
document order, each further out, and one straight wire with one net label
joins the pin to all of them, for example 100 nF and 4.7 µF at one VDD pin.
Create a bank in one document. For one part shared by two pins, such as one
capacitor at DEC4 and DEC6, anchor it to one pin and list both pins and the
part's pin in `wire_groups`. Omit `distance` and `paths` on the first attempt.
For a single anchored part in an automatic branch, placement reserves space
for the net label. The router can leave two perpendicular pins of one symbol
outward and turn around the corner. If separate labeled segments are acceptable
for distant pins, omit the group and keep all pin assignments.

Use separate bounded groups for the MCU support circuitry, power stages, clock
circuits and interfaces. Inspect each group before adding the next one. The
`rc-lowpass` example uses a new-component block with automatic branch wiring.

## Check, inspect and save

When replaying a reviewed document, set `include_images:false` in
`design_preview` to skip drawing. Inspect the returned diff and validation
results. All apply restrictions still hold. Leave this option out for the
first visual review, a crop, or a before/after comparison.

To mark pins on the review PNG, use the symbol pin positions from
`schematic_get` and the SVG matrix in `design_review.render.images[0].mm_to_px`.
For a close-up use `render` with `image_region` in sheet millimeters and its
own `images[0].mm_to_px`. Both coordinates include the PNG margins.

After `design_apply`, save and run `design_review` on each page. A clean
ERC does not establish readability or datasheet correctness. Confirm the
rendered circuit follows the requested flow, local components belong together,
values are legible and wires do not obscure annotations. Correct any findings
and save with `project_save`.

`schematic_review` also checks fields, labels and notes against drawn symbol
artwork such as capacitor plates and outlines, not only against other text.
Its `metrics` cover the whole page. `defects` lists overlapping symbol bodies,
wires of different nets which run along each other or end on each other, and
wires drawn through a symbol; a reader takes these for connections, so fix them
before saving. Crossings, bends, wire length, `split_nets` (nets joined only by labels),
`pin_span_mm` (spread of connected pins), `symbol_fill` and `off_grid` are
measurements, not errors. Compare them before and after a layout change of the
same circuit: lower length, crossings and pin span usually read better.

`schematic_review` returns a repair action when annotations overlap. Use
`schematic_tidy` for whole-page repair. It normalizes ordinary name/value fields,
rebuilds placement and wiring, and checks the rendered annotation bounds. It
preserves the complete circuit, including unused nets and pin assignments.
`shared_artwork_symbols` lists embedded symbols whose pin-name positions were
adjusted. All instances using those symbols display the adjusted artwork.
An unresolved conflict rolls the operation back. Inspect the resulting render
and use `design_preview` for focused placement or field edits. Plan functional
blocks explicitly.

## Local CLI sessions

Read CLI output as JSON Lines. A successful `call … --save` emits the
tool response followed by the `project_save` response.

Each `call` or `batch` starts a fresh session. Use `--patch` above for human
or visual review between calls; `batch --patch FILE` stores the batch's
last preview the same way, and `batch --patch FILE --save` replays it into
the batch's `design_apply` call with `{}`. For unattended work you can also
keep `design_preview` and `design_apply` in one batch using a result reference:

```json
[
  {"tool":"design_preview","arguments":{"version":1,"schematic":"Main"}},
  {"tool":"design_apply","arguments":{"preview":{"$ref":"0#/structuredContent/result/preview"}}},
  {"tool":"project_save"}
]
```

Write the array to `calls.json` and run
`foilfern-mcp --project project.lpp batch @calls.json > results.jsonl`.
Both `batch calls.json` and `batch @calls.json` read a file. `batch -` reads
standard input. Each output line is one JSON record containing `index`, `tool`
and `response`. Tool data is under `response.structuredContent.result`, and
PNG attachments are under `response.content` with `type:"image"` and base64
`data`. Check `response.isError` before using a result. Decode images to files
and open them for visual review.

`call` returns one record with the same `index`, `tool` and `response` envelope.
Revision numbers start again with each CLI process; preview IDs and revision
checks belong to that process. The undo history of a saved project and its
checkpoints stay, so `call undo` takes back a step of an earlier call.
Read one tool schema with `foilfern-mcp tools design_preview`. Its catalog
envelope contains the starting instructions and the selected tool.
For independent calls, `batch calls.json --continue-on-error` runs later calls
after a failure and retains a failing exit status.

Replace the first call's arguments with your actual document. Preview IDs
belong to that session. The `rc-lowpass` guide is an executable
example document once its library parts are available. Save local edits before
exiting so they persist when the process closes.

Mark parts that stay unassembled with `do_not_populate` on `add_components`,
bound `components` or `component_update` instead of raw mutations.
