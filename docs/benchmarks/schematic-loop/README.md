# Measuring schematic automation

Use saved requests to find repeated geometry work, reduce a difficult case to
a fixed input, compare release binaries, then repeat the original agent task.
Only the last step can measure adoption or token savings.

## Measure request files

From this directory, with the retained [API 67 trial](../esk8-remote-v67/README.md)
under `$TRIAL`, run

```sh
uv run --no-project python measure.py "$TRIAL"/sol62/case/work/{Main,Controls,Power}-document.json
uv run --no-project python measure.py "$TRIAL"/astra63/case/work/{Main,Controls,Power}.in
```

| Request files | Positions / additions | Anchors | Groups with paths / groups | Paths | Explicit x,y vertices |
| --- | ---: | ---: | ---: | ---: | ---: |
| Sol, three documents | 113/114 | 1 | 148/148 | 215 | 234 |
| Astra, three batches | 39/42 | 3 | 39/48 | 63 | 80 |

These are request counts. Each input represents one saved document or CLI batch.
Repeated previews count again. The counters cover `add_components` and
`wire_groups` in design previews, excluding edits to bound components, implicit
pin endpoints, field offsets, label positions and other tools. Astra's Power.in
is a small incremental request. The totals cannot rank models or describe
the complete saved schematics.

## Replay and verify

The fixture requires the retained Astra project library, including the imported
nRF52840 and capacitor identities in `loop.py`. Keep that directory outside the
repository. Use a fresh output directory for each run.

```sh
export TRIAL="$HOME/tmp_zfs/codex_tmp/foilfern-remote-v67"
export TMPDIR="$HOME/tmp_zfs/codex_tmp/foilfern-loop"
mkdir -p "$TMPDIR"
lib="$TRIAL/astra63/case/project/library"
bin=../../../target/release/foilfern-mcp
uv run --no-project python loop.py "$bin" "$lib" "$TMPDIR/candidate"
uv run --no-project python loop.py "$bin" "$lib" "$TMPDIR/candidate-continuous" --continuous
uv run --no-project python compare.py "$TMPDIR/old-labels/report.json" "$TMPDIR/candidate/report.json"
uv run --no-project python -m unittest
```

Each case starts with a new project. U1 has a fixed position. All capacitor
positions and wire vertices are computed by the editor. The bank adds a
synthetic second capacitor on DEC1 to exercise placement. Values and device
choices are geometry fixtures only.

After preview, apply and save, another CLI process reads the project. Compare
logical pin names with the expected netlist, inspect the pin sets and labels
of actual wire segments and check symbol count, unwired assigned pins, layout
defects and annotation overlaps. Unused MCU pins are intentional. The checks
allow off-grid pins on the imported symbol and record the counts. They use
Foilfern's reader and do not establish full ERC, upstream compatibility or
datasheet correctness.

By default C15 joins DEC4 locally and DEC6 has a separate labeled stub.
`--continuous` requires all three pins on one segment. Keep those results
separate. A failed case gives exit status 1 after writing report.json.
Comparison rejects different libraries, policies or request hashes and exits
1 on a pass-to-fail transition. Inspect the saved requests and JSONL responses
in the case directory to diagnose failures.

## Release replay on 2026-12-12

| Case | API 67 labels | API 68 labels | API 67 continuous | API 68 continuous |
| --- | --- | --- | --- | --- |
| DEC1 | pass | pass | pass | pass |
| DEC5 | pass | pass | pass | pass |
| Shared DEC4/DEC6 | pass | pass | blocked | blocked |
| DEC1 bank | blocked | pass | blocked | pass |
| Combined | blocked | pass | blocked | blocked |

Both builds used Cargo release. API 67 was commit `73ee426`, preserved at
`$TMPDIR/before` (SHA-256 `34ffa0d56fa0e3e089dc7c968ceeecebf22fb4a9011591f75f6d5626e3d01e70`).
API 68 was `eaf6d87`, `target/release/foilfern-mcp` (SHA-256
`f218c9a0ed9d75e014d3e9d39df404406b06a0bc5e7ab578d351a6065162ab8c`).
The library digest was `d9f554fe4defee5076bc46b488e1c3bd00836fe967a2811d156b17c4514f1b06`.
Reports are under `$TMPDIR/{old,new}-{labels,continuous}`.

API 67 refused the second part on the same target. API 68 places both.
The continuous DEC46 group still fails preview because direct paths touch U1.

## Continuous branch repair

The next iteration passed all five cases under both policies with identical
request hashes to the corresponding API 68 baseline. It used the release
`target/release/foilfern-mcp` built on `406e770` with the editor and MCP changes
in this commit (dirty source, API 68, binary SHA-256
`226c27e11cc67b9fe9c0a3a781a64f405f681cc624074153137c5c9f409b2bd7`).
Reports are in `$TMPDIR/final-{labels,continuous}`.

A fixed outward step on both pins passed the upstream Demo Component test
but failed both DEC46 cases. Varying both offsets still failed at the default
5.08 mm anchor spacing. A separate probe at 7.62 mm allowed the horizontal
branch to clear U1's text. The final implementation reserves label room for
a shared automatic group when the distance is unspecified, and tests at most
64 combinations of outward escapes on perpendicular pins of the same symbol.

On the combined sheet, the saved DEC46 segment touches DEC4, C15.1 and DEC6.
It branches at (78.74, 119.38) mm and turns at (132.08, 119.38) mm.
The sheet has two bends, zero crossings, zero diagonal lines and 137.16 mm
of wire. The local-label alternative has 63.5 mm of wire. The continuous
connection is useful when specifically requested, at a real cost in length.
The replay supplies only U1's position and no wire vertices. Live agent
selection of this representation remains unmeasured.

## Blind CLI run on 2026-12-12

[Task](blind-dec.txt) uses the combined circuit and specifies the connections,
library identities and fixed MCU position. Each run used a fresh empty Main
project with a copy of the same embedded Astra library, no repository or prior
examples mounted, Bubblewrap, CLI 0.177.3, GPT-6.3 Astra, medium effort,
workspace-write and a 240 s timeout. The prompt was identical across runs.
Three harness startup failures before reaching Foilfern are excluded. The
isolated shell lacked ImageMagick and Pillow. Each run inspected a render.

| Release build | s | Input incl. cache | Cached | Output | Shell commands | Positions | Explicit vertices | Bends | Wire mm |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 063aed0 | 81.823 | 246863 | 230400 | 2362 | 12 | 5 | 13 | 5 | 176.53 |
| Interim catalog wording | 75.157 | 241332 | 226304 | 2185 | 11 | 5 | 8 | 4 | 171.45 |
| Revised catalog and early guide example | 60.310 | 182287 | 167040 | 1578 | 13 | 1 | 0 | 2 | 137.16 |

Positions and vertices are for the saved request. Both attempts in the last
run used four anchors and an automatic branch. The first run used explicit
paths even for ground stubs. The second specified just the three DEC routes.
The last run read the beginning of the schematic guide. One run per version
shows that the workflow is discoverable. Timing and token differences need
repetition. Shell commands include helper scripts and failed image utilities.

Artifacts under `~/tmp_zfs/codex_tmp/foilfern-loop2` use `dec`, `dec2`,
`dec3` respectively. Each has a release `foilfern-mcp`, task, events and project.
The latter two builds were dirty on 063aed0 with only guidance edits.
SHA-256 in order:

- `ee72d5fe1eebf6c991a44da49e15caa18b3e5bc4a2752322ead37603fc0e133c`
- `e41b66c30872545b797533df5daa4f9e04b7661c2ca495e0087e7470bbda7bff`
- `f68920ce45bc44c2fb4e19383e0f29247942ca2c203dc1a848e97ff01c2c2db5`

All three projects passed the combined continuous readback, including fixed
position, values, library components and zero crossings. To verify a saved
trial from this directory, select the design requests explicitly:

```sh
d="$HOME/tmp_zfs/codex_tmp/foilfern-loop2/dec3"
uv run --no-project python blind.py "$d/foilfern-mcp" "$d/case/project" "$d/recheck" "$d/case/draft.json" "$d/case/save.json"
```

## Crystal and converter extension (2026-12-12)

The suite now includes two more fragments using the same project library.
Regenerate the baseline for seven cases before comparing with the new suite.

- [Clock](clock.json) connects both nRF52840 oscillator pins to X1 and two
  load capacitors, with four labeled ground stubs. The original request fixed only U1
  and used a relative X1 distance of 25.4 mm. At the default distance C1
  placement collided with U1 in the initial probe. Automatic spacing of
  chained anchors was still open at this point.
- [Buck](buck.json) connects AXP2101 LX3 to L4 and joins the output to FB3
  and C23. Only U2 has coordinates. This isolates the output network and
  does not specify a complete power circuit.

Both inputs omit wire paths. The original clock replay had the right nets
but the X1 value overlapped two pin names outside the body. Accounting for
the pin legends when arranging fields cleared both overlaps. The clock now
has four bends, 104.14 mm of wire and no crossings. The buck case passed
before and after. The seven cases passed under both DEC46 policies.

Release reports under `~/tmp_zfs/codex_tmp/foilfern-loop2`:

- `before-clock` used `baseline`, clean 063aed0, continuous mode.
- `after-labels` and `after-continuous` used `target/release/foilfern-mcp`
  built on 3842401 with the field placement change in this commit, dirty
  API 68, SHA-256 `05e5be81a3888d7f92f90b7834613d77278c09902defe8f1366008f93161f353`.

These first two measurements were fixed CLI replays. Only the combined decoupling task
has a blind trial above.

## Chained anchors (2026-12-13)

The clock input now omits the X1 distance. With the same request and library
the old binary rejected C1 because it hit U1. In a 2.54 mm sweep, 17.78 mm
left an XC2 label on a ground pin. The first clean spacing was 20.32 mm.
The new placement reserves space for the next across anchor on the facing
pin. The clock now has four bends, 93.98 mm of wire and zero crossings.
Buck branches from the far pin and remains at 40.64 mm. All seven cases
passed in both modes.

Release reports under `~/tmp_zfs/codex_tmp/foilfern-loop3`:

- `base` used `before`, identical to the after-labels binary above.
- `after` (continuous) and `split` used `target/release/foilfern-mcp`,
  built on 1685fd0 with this placement change, API 68, SHA-256
  `9af0ece2c23c1a38becc1717a84872498efeda99de781cf0380cb819261b91d2`.

## Repeat a blind layout trial

Use the same library and release binary as the fixed replay. From this
directory prepare a fresh folder per trial. For example, with the variables
from the replay section:

```sh
task=clock # or buck
d="$TMPDIR/blind-$task"
uv run --no-project python prepare.py "$bin" "$lib" "$d" "$task"
```

Mount `$d/case` writable at `/home/case` and `$d/foilfern-mcp` read-only at
`/home/foilfern-mcp` in a fresh session. Give the worker `$d/prompt` as its
only task input. Keep the repository, expected nets, replay documents and
earlier runs outside that session. After it exits, pass the request directory
to the checker. It scans top-level JSON files for version 1 additions,
design_preview calls and batches. Check the reported filenames against the
session log. Supply explicit filenames for other formats or repeated calls
using the same file.

```sh
uv run --no-project python blind.py --task "$task" "$d/foilfern-mcp" "$d/case/project" "$d/audit" "$d/case"
```

For a single-turn Codex CLI JSONL log, add `--events "$d/events.jsonl"`
before the binary path. The report's `session` object records completed
shell calls, failed shell calls and output tokens. A shell call can run
multiple programs. Image viewer calls are separate and require checking
the trace. The checker rejects incomplete and multi-turn logs.

The audit also works without request files. In that case it verifies the
saved schematic only. It checks values and library component UUIDs. Device
selection on a physical board is outside this schematic exercise.

### First blind trials with chained placement (2026-12-13)

One fresh Codex CLI session per task, gpt-6.3-astra with medium reasoning,
240 s per task, no access to the repository or the reference documents.
The release binary matches the chained replay above. Prompts reproduced by
`prepare.py` matched both trial inputs byte for byte. Local evidence is under
`~/tmp_zfs/codex_tmp/foilfern-loop3/{clock,buck}` in `events.jsonl`, `case/`
and `final/report.json`. Counts include failed previews and replays for save.

Clock passed readback. The worker read the guide but chose explicit geometry.
Request 11 used signal names instead of device pads, 12 exposed annotation
overlaps, 13 revised the layout and 14 repeated the preview in the save batch.
The final document set all four positions and six wire vertices. Across all
four previews that was 16 positions and 28 vertices. The saved result aligned
the two capacitors with three bends and 144.78 mm of wire. The automatic
replay used one fixed position, three anchors, zero distances and zero wire
vertices. Its shorter route had one more bend, two off-grid junctions and
one off-grid label. Both layouts had 18 off-grid pins.

Buck passed readback. Request 02 anchored L4 at U2.5 and C23 across L4.2.
Request 03 repeated that document unchanged for apply and save. Each preview
specified only U2's position and used no distances or paths. The result
matched the replay at 40.64 mm, one bend and zero crossings. Review reported
45 off-grid pins, two off-grid junctions and three off-grid labels.

| Task | Wall time | Shell calls | Previews | Output tokens |
| --- | ---: | ---: | ---: | ---: |
| Clock | 108 s | 18 | 4 | 3529 |
| Buck | 60 s | 13 | 2 | 1735 |

Shell calls count completed command execution events. These single runs
show which features were used. Different circuits and a single observation
per task cannot establish a speedup. The next experiment should test whether
the clock can start from pin assignments alone, keeping physical pad names
from the task and deriving the branch placement before any manual paths.

## Layout from connections (API 69)

The two additional replay modes both require continuous signal connections.
Using the variables from the replay section:

```sh
uv run --no-project python loop.py "$bin" "$lib" "$TMPDIR/no-layout" --connections-only
uv run --no-project python loop.py "$bin" "$lib" "$TMPDIR/auto" --auto-layout
```

The first is a negative control. It keeps explicit net declarations and
removes anchors and wire groups. A failed segment check is expected when
separate labeled stubs have the right electrical net. The second supplies
only version, sheet, `auto_layout: true` and the same component specifications.
It omits even the net list. Both keep one fixed position per case.
These requests differ, so use `compare.py` only within the same mode.

Automatic reports include each candidate score or failure and the selected
index. The harness independently checks the [score order](../../mcp-design.md),
including the tie break, and rejects crossings after reopening the project.
The `auto_layout` request counter records use of the flag per preview,
including retries. Repeating a preview for a save batch counts again.

### Blind trials on 2026-12-13

The release CLI built from ce9dea8 with the changes in 9ac7522 is retained
as `~/tmp_zfs/codex_tmp/foilfern-loop4/first` (API 69, SHA-256
`086a5ba711d728d5076ad84cf59b2a24ee87e9b54244006811d870a472c3b9c6`).
The API 68 control used the earlier chained placement binary. All seven
controls failed segment continuity in `no-layout`. All seven passed in
`auto`. The two explicit modes (`explicit`, `split`) passed with unchanged
request hashes compared to the previous run.

Each fresh CLI session used gpt-6.3-astra, medium reasoning, 240 s timeout,
and a prompt byte-identical to the preceding blind trial. Requests and
readback reports are in `{clock,buck}/case` and `{clock,buck}/final` under
the same root. Both selected `auto_layout` independently. Request 02
provided just the IC position and component specifications. Batch 03
repeated the same document unchanged to apply and save it.

| Task | Wall time | Shell calls | Previews | Output tokens | Wire length |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clock | 81 s | 22 | 2 | 2271 | 93.98 mm |
| Buck | 63 s | 11 | 2 | 1635 | 40.64 mm |

Both passed independent readback with zero crossings and no annotation
overlaps. Off-grid pins and annotations remain. Clock used more shell calls
than before, including catalog queries, parsing responses and individual
component checks. One run per task cannot establish a timing or token trend.

### Rotation checks

Add `--rotations` to `--auto-layout` for nine extra variants. The clock,
buck and capacitor bank each rotate the IC by 90, 180 and 270 degrees.
The verifier checks its saved position and angle as well as connectivity.
In `before-label` (same binary as the blind tests), 13 of 16 passed.
Clock at 180 and 270 degrees had a label touching another wire. Buck at
180 degrees had a label on the inductor artwork. All three still passed
electrical connectivity and segment checks.

The follow-up release binary at `target/release/foilfern-mcp` (9ac7522
plus the label slide change, API 69, SHA-256
`8948a80181de2d1155a762856d593d7997aeaa6d4ef6f55f2b2ea20adc8d9f10`)
passed all 16 cases twice (`after-label` and `repeat`). Each of the three
failing rotations now records a single label move in the selected diff.
The two saved blind preview requests were replayed on this binary in
`final-clock` and `final-buck` with unchanged lengths and zero crossings.
The blind session times above belong to the earlier build.

## Single-call review (API 70, 2026-12-13)

For a saved single-sheet trial with sheet Main, compare the CLI report
against the separate tools with a fresh output directory:

```sh
uv run --no-project python review.py "$bin" "$d/case/project" "$d/review-check"
```

The check compares component identities and values, symbol poses, segment
membership and label counts, layout findings and metrics, project ERC counts,
metadata gap status, sampled messages and the exact PNG. It uses
`schematic_get`, `schematic_review`, `component_list`, `erc_run` and `render`
as the reference. Keep using `blind.py` to validate against the task itself.

All 16 saved API 69 rotation-suite projects matched. The release executable
was built from 5809988 with the review changes in d097fd5. Local artifacts
are in `~/tmp_zfs/codex_tmp/foilfern-loop5` under `verified/`, `clock/` and
`buck/`. Both isolated sessions used a copy of `target/release/foilfern-mcp`
with SHA-256 `8c4f705a6c1ae8b2507f40faba7c1072a5bf22b2a93f267b076e1380d7e4dbc5`.
In the reference run the clock report shrank from 22,162 to 3,405 bytes and
buck from 14,099 to 3,118 bytes. Counts exclude the PNG base64 payload and
include JSON envelopes. The compact result includes the PNG path and omits
individual wire coordinates and unused pin details.

### Blind comparison with API 69

One new gpt-6.3-astra session with medium reasoning per task, same 240 s
limit and byte-identical task prompts. Shell calls count completed command
execution events, including failed commands. The comparison includes the
updated embedded guide and tool descriptions. With a single run per build,
the timing and token counts are observations only.

| Task | Shell calls 69 → 70 | Wall time 69 → 70 | Output tokens 69 → 70 |
| --- | ---: | ---: | ---: |
| Clock | 22 → 9 | 81 → 58 s | 2271 → 1430 |
| Buck | 11 → 10 | 63 → 54 s | 1735 → 1551 |

Both sessions used `call design_review` with `--png Main.png` after saving.
Both repeated their preview to apply the layout. Neither specified passive
positions, anchors or wire paths. Independent `blind.py` checks passed
(`final/report.json` in each task), as did `review.py` comparisons
(`review-check/`). Wire lengths remained 93.98 and 40.64 mm with zero
crossings. Imported electrical metadata still limits coverage. The buck
fragment has a single GND pin and retains its expected ERC warning.

## Exact preview replay across processes

Add `--patch` to a replay to run `design_preview`, `design_apply --save`
and `design_review` in three fresh processes. The input document and binary
patch are retained in the case directory. In addition to the independent
netlist and sheet checks, the harness compares the preview PNG byte for
byte with the render after reopening and checks that the apply process ran
only apply and save. Use a fresh directory for each run.

```sh
uv run --no-project python loop.py "$bin" "$lib" "$TMPDIR/patches" --auto-layout --rotations --patch
uv run --no-project python compare.py "$TMPDIR/batch/report.json" "$TMPDIR/patches/report.json"
```

Generate the batch reference with the same options except `--patch`. The two
reports share request hashes. They differ in process boundaries and the
additional PNG check. Keep these files private because they contain exact
project operations and may embed library elements.

### Blind comparison with the API 70 batch workflow

Repeated the two API 70 tasks above with byte-identical prompts, the same
model, reasoning effort and time limit, and one fresh isolated session per
task. Both found the local flags without a prompt change. Each ran one
preview with `--patch` and `--png`, applied that patch with `--save`, then
reopened the project for `design_review`. Previously each ran a second
preview in the save batch.

| Task | Shell calls before → after | Previews | Output tokens |
| --- | ---: | ---: | ---: |
| Clock | 9 → 7 | 2 → 1 | 1430 → 1295 |
| Buck | 10 → 6 | 2 → 1 | 1551 → 1009 |

Counts include a failed image utility invocation in buck. Its outer timing
wrapper was interrupted, but the session recorded a completed turn and
saved all outputs. No speed comparison is inferred. Both `blind.py` and
`review.py` passed. Only the required IC position was specified. Neither
task supplied anchors or paths. Preview and saved PNGs matched byte for
byte in each task. Wire lengths remained 93.98 and 40.64 mm respectively,
with zero crossings. Electrical metadata coverage remains incomplete.

Local evidence under `~/tmp_zfs/codex_tmp/foilfern-loop6/` includes the
`clock/` and `buck/` event logs, `final/` and `recheck/` per task, and the
16-case rotation replay in `auto/`. All used copies of the release build
`target/release/foilfern-mcp` archived as `first` (SHA-256
`c367316534a6b1d4a84c7d1b78bb25fe6a275ade3e500f0dbd0ac1ab1e396f2e`).
This build used 0ead1f0 with the changes in bc73b5f before the UUID
directory fix for external library imports. These cases already had their
library elements inside the project.

Repeated both modes with the final code in bc73b5f (built before commit
on 0ead1f0, dirty, release `target/release/foilfern-mcp`, SHA-256
`6b6ea05e41b9045c8e0f1a403c6d8e1a8643a65435c58a8e55412deedd16d61b`).
The `batch/` and `verified/` reports passed 16/16 with matching library
and request hashes and identical saved schematic metrics across modes.
All 16 preview PNGs in `verified/` matched their reopened renders exactly.

### Getting from help to a checked schematic

Repeated the clock and buck tasks above with fresh isolated gpt-6.3-astra
sessions (medium, 240 s each). Compared each task prompt byte for byte
against its previous run. Only CLI help changed in the executable. The
first revision put an example document and the three project commands in
`--help`. The second explained direct image viewing, the two JSON Lines
records returned by apply with save, and the fields to inspect in review.

The target was 3–4 completed shell invocations including failures. A single
invocation can write requests and run multiple commands. Viewing an image
uses a separate tool. Each cell below represents a single session. These
observations do not establish an average or a speedup.

| Task | Shell calls (prior → example → clarified) | Failed calls | Output tokens |
| --- | ---: | ---: | ---: |
| Clock | 7 → 6 → 4 | 0 → 2 → 1 | 1295 → 1215 → 1094 |
| Buck | 6 → 4 → 3 | 1 → 1 → 0 | 1009 → 898 → 872 |

All four new sessions went from help to a single preview without reading
a catalog or schema. Each opened the draft image before applying the
patch. In the first clock run Pillow was missing and parsing both apply
records as one JSON document failed. The first buck and final clock
runs invoked an unavailable `identify` after a successful preview. The
final buck run combined apply, review, image comparison and result
inspection in one shell invocation after looking at the draft.

All four saved projects passed `blind.py` and `review.py`. Device UUIDs
also matched the tasks. Only the fixed IC had a supplied position. There
were no explicit paths or anchors. Wire lengths remained 93.98 and 40.64 mm
with zero crossings. Draft, saved and independently rendered PNGs matched
byte for byte per case. ERC coverage still has metadata gaps, and buck
retains its single GND warning.

Local evidence is under `~/tmp_zfs/codex_tmp/foilfern-loop7/` in `base-*`
(rechecked baseline), `clock/`, `buck/` and `refined/{clock,buck}/`.
See `metrics/report.json`, `events.jsonl` and `recheck/` for each new run.
Both API 70 binaries were copied from `target/release/foilfern-mcp`,
Cargo release profile, built before committing the respective edits.

- Example, 040f5b7 plus the CLI changes in f93bde5, SHA-256
  `4b8e22853edaede0b511343d3e148a65afc6baf5060b3fe271eb7965abecf1d4`.
- Clarified, f93bde5 plus bf00abc, SHA-256
  `8a8964bb1a3b6c3a9c9ac9fa01da651e767c3428da9853cba578935853452106`.

### Four converter channels and six LDO outputs (API 71)

The optional `power` exercise uses the AXP2101 and support part identities
from `buck.json`. It covers a fixed IC, four inductors and ten capacitors.
The 14 local nets must each form a continuous segment. The ten GND
connections need individual labeled stubs. The task leaves unrelated pins
unused and uses fixture values. It measures schematic layout only.

```sh
uv run --no-project python loop.py "$bin" "$lib" "$TMPDIR/verified" --auto-layout --rotations --power --patch
uv run --no-project python prepare.py "$bin" "$lib" "$TMPDIR/after" power
```

Use the blind protocol above with `--task power` and `--events`. The
rotation flag also rotates power when included. Omitting
`--power` keeps the original fixed suite comparable.

One fresh isolated gpt-6.3-astra session per version, medium reasoning,
240 s limit, identical prompts. Both initial requests parsed to the same
document as `power_stage()`. API 70 rejected the second inductor L3.
The worker wrote scripts to supply groups, anchors and explicit bends.
API 71 accepted the initial request. Both sessions used scripts to
generate JSON, viewed renders and saved a checked patch.

| Metric | API 70 | API 71 |
| --- | ---: | ---: |
| Completed shell calls | 19 | 6 |
| Preview documents | 9 | 1 |
| Output tokens | 3346 | 1291 |
| Support positions in applied request | 6 | 0 |
| Explicit anchors in applied request | 8 | 0 |
| Explicit paths / intermediate points in applied request | 18 / 14 | 0 / 0 |
| Wire length on sheet | 543.56 mm | 574.04 mm |
| Off-grid junctions plus labels | 36 | 44 |
| Bends / crossings | 10 / 0 | 10 / 0 |

Counts of shell calls include compound commands, which can return success
after a failed preview. These observations are single trials. Both saved
projects passed `blind.py` and `review.py`, including exact connectivity,
zero geometry defects and no annotation overlaps. Device IDs matched
separately. Each applied preview matched its reopened and independent PNG
byte for byte. Fresh generations in separate projects can differ at pixel
level. Both ERC runs reported metadata gaps.

The release replay passed all 17 cases. All 16 earlier request hashes and
saved metrics matched the API 70 baseline. Repeating the power document
after save yielded an empty diff. Only one of its four initial candidates
succeeded. Additional power trials with the fixed IC rotated by 180 degrees
passed, while 90 and 270 degrees exhausted the candidates at inductor
placement. The planner tries reversing the series ends together. Mixed
orientations and tighter row spacing remain open.

Local evidence under `~/tmp_zfs/codex_tmp/foilfern-loop8/` includes
`before/` and `after/` (events, case, audit and recheck), `verified/report.json`
and `rotation-{90,180,270}/report.json`. Both executables were copied
from `target/release/foilfern-mcp` with the release profile.

- API 70, f93bde5 plus bf00abc, SHA-256
  `8a8964bb1a3b6c3a9c9ac9fa01da651e767c3428da9853cba578935853452106`.
- API 71, built on 4cc888c with changes committed in c5290e7, SHA-256
  `d7250101da727b8b799406cd59844e1f4b4d6c4d33ae2252a45177ecb93f84d3`.

### Independent branch directions and PMIC rotations (API 72)

Use the API 71 replay command above with `--power --auto-layout --rotations
--patch` to run 21 cases. The previous section describes the original
17-case run. The extended suite adds three PMIC rotations and `opposing`,
a two-channel fragment with a page note above each group of pins. Both
uniform directions fail against these notes. The checker requires L2 to
face U2 pad 21 and L4 to face pad 5. No support coordinates, paths or
anchors appear in the requests.

With matching request and library hashes, API 71 passed 18/21 and API 72
passed 21/21. All metrics matched on the original 18 successes. Across
the four angles the 15-part case used two candidates per request, 574.04 mm
of schematic wire, ten bends and zero crossings. The opposing case chose
its second candidate. Each of the five saved projects passed `review.py`.
Replaying the same document after reopening gave an empty diff and the
same PNG. These are fixed CLI replays, with no model in the loop.

Local evidence under `~/tmp_zfs/codex_tmp/foilfern-loop9/` includes
`baseline/report.json`, `verified/report.json` and per-case artifacts.
Both release binaries came from `target/release/foilfern-mcp`.

- API 71, 4cc888c plus c5290e7, archived as `base`, SHA-256
  `d7250101da727b8b799406cd59844e1f4b4d6c4d33ae2252a45177ecb93f84d3`.
- API 72, bcb3f14 with the planner changes in this revision, SHA-256
  `d39572b7fa1c7caf800a83b5f4f1db5b2a079ea0c09d70b919d0ecf568a9fd9a`.

Median elapsed milliseconds for a fresh CLI `design_preview` with PNG
output, including process startup and project open. The two binaries
alternated on one empty project and the same per-case request files.
One warmup per binary and case preceded five timed calls each (`time.log`).
Failure timings end at rejection and do not include a usable render.

| Request | API 71 | API 72 |
| --- | ---: | ---: |
| PMIC 0° | 438 | 366 |
| PMIC 90° | 367 failed | 402 |
| PMIC 180° | 479 | 389 |
| PMIC 270° | 370 failed | 393 |
| Opposing obstacles | 188 failed | 372 |
