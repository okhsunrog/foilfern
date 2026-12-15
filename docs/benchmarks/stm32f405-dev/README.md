# STM32F405 workflow replay

The 2026-12-15 board trial used a 50 × 35 mm placement with 33 devices,
a USBLC6, 25 manually escaped ground contacts and two outer ground pours.
A second stack moved GND and 3.3 V to the inner layers. The original project,
recorded requests, cached part snapshots and independent layout belong to
the experiment and are kept outside this repository. Use disposable copies.

## Reproduction queue

| Report | Acceptance check |
| --- | --- |
| B1 | Replaying via then trace by coordinate attaches all 25 ground vias without a remove and re-add pass. Done. |
| R1, R2 | Route the initial placement through USBLC6 with no extra manual copper, preserve GND connectivity and check the result after reopening. Done. |
| Four layers | Prefer the two outer layers when unoccupied inner layers carry full-board pours. Show the effective layer selection. Done. |
| P1, P2 | Bound supplier retries, identify throttling, convert the cached C165948 and C15742 with full pin and pad coverage. |
| P3–P6 | Resolve explicit footprints, report missing symbols accurately, show repeated physical pads and useful search hints, summarize repetitive evidence. |
| S1–S4 | Reduce preview failures and present a complete-board workflow first. Check anchor conflicts, banks, rail targets and net creation. |
| B2, B3 | Check legend containment and design rule assumptions. |
| R3, R4, CLI | Keep explicit review boundaries, explain partial results and show safe batch references. |

## B1. Coordinate endpoints

Release `target/release/foilfern-mcp`, `b2bce31` plus the endpoint fix,
SHA-256 `1e01afc98c62e04d18a4a8179b235f9fd260f0919fde711a386982d779264d54`.
Starting with placement 02, remove the planes and all copper on a copy
and replay the 39 trace and 25 via additions from the initial copper batch.
Inspect the actual via UUIDs on both ends of all traces after saving.

All 25 GND vias have a trace anchor. Moving the pours to the inner
layers leaves 8 GND gaps and 67 total connections to route, matching the
independently repaired four-layer snapshot. The 25 spurious extra GND
gaps are gone. Adding the U3.5 lead to an existing V5 via now keeps the
V5 gap count at 7 instead of raising it to 8. A single-ended via can
still legitimately trigger a useless-via warning until its other side is
connected.

## R1 and R2. Ground pours and flow-through connections

Use the saved placement from 02. Preserve all existing vias, decoupling
and crystal copper and both pours. Run `routing_compare` with
`{"automatic":{},"options":{"critical_nets":["USB_DP","USB_DM"]}}`.
Use `recommended` to apply the selected patch in the same process, then
save, reopen, rebuild planes and run DRC. No manual additions to the
placement are part of this test.

Release `target/release/foilfern-mcp` built from `0f35ae9` plus the plane
and package-link changes had SHA-256
`bb5868bad03c58cbeb90191a7793313f1ed1c5405448025632a648d44ea642a6`.
The baseline rejected all five trials on the initial two-layer project
because a previously connected ground plane was split. The new workflow
retains a complete candidate on the second trial. It joins U3.1–6 and
U3.3–4 directly at 0.30 mm width. No special part IDs, coordinates or
net names are built into the algorithm.

| Input | Initial opens | Trials | Remaining | Vias | Trace length (mm) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 02 unchanged, two layers | 60 | 2 | 0 | 65 | 701.98 |
| Replayed coordinate attachments, two layers | 60 | 2 | 0 | 65 | 701.98 |
| Replayed attachments and two internal planes | 67 | 2 | 0 | 68 | 751.47 |
| 05 after original manual attachment repairs | 67 | 1 | 0 | 81 | 728.28 |

Both four-layer results use only outer layers for new signal traces.
Foilfern and LibrePCB 2.1.1 agree on zero errors and 45 warnings after
reopening all four results. Warnings cover 25 silk-to-mask clearances,
16 legend line widths and 4 plated slots. No manufacturing minima were
lowered. Earlier manual copper stays immutable. Replaying a project
already containing a trapped pin or a free junction directly over a via
can still require explicit removal or replacement of that old geometry.

## P2. Cached supplier sources

Verified both article snapshots from the JLCEDA/EasyEDA Official Library
([EasyEDA](https://easyeda.com/), [JLCEDA](https://lceda.cn/)) using the
external importer test and `parts_acquire` with `cache: "offline"`.
Both returned a ready component entry with its orderable identity.
Raw library data is kept outside the repository.

- C15742 had a duplicate root drawing and two units containing 55 and
  9 pins. The installed device maps all 64 pads. The two bodies share
  one native symbol, with their original pin numbers and a clear gap.
- C165948 has 16 mapped contacts, including 4 polygon lands. The source
  supplies 16 separate paste polygons. All are present in the default
  footprint and pad-level paste is disabled. The optional STEP failed
  validation on six toroidal faces, so the part reports `partial`. The
  connector's electrical and package data remain usable. All 16 source
  pin roles are unspecified.
