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
