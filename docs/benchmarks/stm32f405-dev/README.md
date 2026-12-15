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
| R1, R2 | Route the initial placement through USBLC6 with no extra manual copper, preserve the GND fill, check the selected result after reopening. |
| Four layers | Prefer the two outer layers when unoccupied inner layers carry full-board pours. Show the effective layer selection. |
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
