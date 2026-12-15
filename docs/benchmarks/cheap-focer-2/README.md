# Cheap FOCer 2 independent routing check

15 December 2026. We selected this public controller after tuning on the
compact charger. The first comparison uses the previously frozen
Foilfern commit `d5e5cb6855a2699d804f920e9cf6265f35476f14`. Its solver,
priority policy and default negotiated via cost were unchanged.

This is a comparison of routing engines. It does not measure a complete
agent session, schematic capture, library acquisition, controller design
or manufacturing readiness.

## Results

| Engine | Connected out of 395 | Open | Vias | Drills hitting lands | Copper mm | New KiCad errors | Seconds |
|---|---:|---:|---:|---:|---:|---:|---:|
| Foilfern | 378 | 17 | 271 | 0 | 3490 | 0 | 42.1 |
| Backplane SketchRoute | 379 | 16 | 317 | 40 | 3853 | 0 | 92.8 |
| Backplane hub route | 142 | 253 | 48 | 13 | 886 | 3 | 65.4 |
| tscircuit Pipeline 9 via SRJ | 395 | 0 | 428 | 0 | 4385 | 754 | 163.4 |

See [machine-readable counts](measurements.json) and the
[algorithm and version comparison](../compact-charger/router-comparison.md).
The table uses sequential replays with a requested 300 s ceiling. The
hub reported budget exhaustion at its lower effective limit. Times cover
the Rust solver, direct SketchRoute IPC call, hub edit call and local
TypeScript solve respectively. They exclude geometry conversion and the
independent KiCad check. Do not interpret them as equal end-to-end costs.

- SketchRoute closed one more connection than Foilfern, using 46 more
  vias and approximately 363 mm more trace. Counted contacts are positive
  overlaps of the drill disk with a nominal pad land. They are a separate
  assembly observation. KiCad did not flag them as new DRC errors.
- Both leading results have all 158 pre-existing KiCad errors and no
  additional errors or warnings. Six remaining opens on each involve
  a net tie. Nine of Foilfern's remaining opens involve U5.
- tscircuit returned zero missing connections, but its transferred copper
  produced 199 shorting-item reports, 499 clearance reports and additional
  violations. A short can remove an open. Count reported findings as
  diagnostics, not as distinct physical defects. A separate check of
  the raw output before transfer also found overlapping tracks of
  different nets on the same layer.
- Foilfern returned identical tracks, vias and missing connections in
  the initial and sequential runs (160.65 and 42.10 s under different
  system loads). The first SketchRoute request through the hub timed
  out at 30 s. Using the fork's direct IPC harness with a 60 s limit
  reached 379 and timed out. The 300 s replay completed at the same count.
  The hub's first edit call reached 137 before its budget ran out.
  tscircuit first hit a 300 s wall limit inside joint DRC repair. A
  longer retry and the sequential replay produced byte-identical route
  JSON. KiCad reports on freshly serialized objects differed in secondary
  findings. Rechecking the identical saved board also gave 752 errors
  in one repeat. The table reports the sequential run.

## Frozen inputs and checks

Use [Shaman Systems' source board and legacy project](https://github.com/shamansystems/Cheap-FOCer-2/tree/c6852fba7ad925dff2006687ad09305694e4694d/source),
`Cheap FOCer 2 60mm.kicad_pcb` and `Cheap FOCer 2 60mm.pro`. The source
board SHA-256 is
`28e0c4a4c483158e3533965d6814f56bd892c48873a2196013b8ef6834d82521`.
No controller files or firmware are distributed here.

1. Upgrade a copy from KiCad 5.1 to 10.0.8 with `kicad-cli pcb upgrade`.
   Transfer the source defaults of 0.1778 mm trace width, 0.127 mm
   clearance, 0.60/0.30 mm through vias and 0.25 mm drill spacing.
   Retain individual footprint/pad properties. The common test adds
   0.50 mm copper-edge, 0.127 mm hole clearance and 0.10 mm minimum
   annular width where the legacy file lacks equivalent modern rules.
   Keep both copper layers and disable blind and buried vias.
2. Check the upgraded source with fills rebuilt. It has zero opens and
   190 errors under this modern test profile. On a second copy remove
   2158 track segments, 727 vias and 32 copper zones. Keep the four edge
   segments, 193 placed footprints, 20 mask and paste zones and six
   net-tie polygons. The empty copy has 395 opens and 158 other errors
   (40 courtyard overlaps, 2 plated holes in courtyards, 2 edge
   clearances and 114 mask bridges). Do not infer original KiCad 5
   sign-off from these migrated checks.
3. Use the 539 net-assigned sites on 131 nets, including 72 plated pad
   holes. Three other copper sites, six non-plated holes and the footprint
   graphics remain obstacles. Fifteen paste-only pads have no copper.
   Account for 13 existing same-net joins. Confirm every KiCad open-pair
   endpoint by UUID and transformed position to within 2 nm.
4. Run the frozen solvers. Transfer only their segments and vias onto
   copies of the common KiCad input. Run stock KiCad DRC again. Compare
   remaining opens and match inherited violations using type, object IDs
   and descriptions rather than subtracting aggregate totals. Verify all
   emitted track widths and via sizes. Check drill circles against the
   original land geometry on both faces.

## Adapter boundaries

The original control predates support for the legacy hierarchical
schematic and standalone PCB. It used a local geometry adapter to the release
[`RoutingProblem`](../../../crates/foilfern-autoroute/src/problem.rs)
and [`route()`](../../../crates/foilfern-autoroute/src/lib.rs) entry
point. Its input includes both board faces, plated connections, round
and slotted drills, rounded or polygonal copper, the nonrectangular
outline and the original KiCad air-wire tree. It honors higher pad
clearances, conservatively floors smaller exceptions at the net rule
and uses Foilfern's normal 10 µm grid reserve. The negotiated mode
and 3 mm via cost are the same as the charger controls.

The Backplane cases use the same hub and KiCad fork revisions as the
charger. The [direct benchmark harness](https://github.com/BackplaneWorks/Backplane/blob/93c179bee2ee712715e2484c280aa572ead75907/test/kipc_bench/routebench.py#L71)
selected 528 sites on the 120 nets with open connections. The hub
received those net names. The local tscircuit adapter groups terminals
by net, represents through-holes on both layers and uses circles or
rectangular bounds. It cannot encode every local clearance exception,
net-tie membership or the exact rounded land contours. Its 408 trace
records include initially connected pad sites. Report KiCad's physical
result separately from that internal record count.

## Net-tie diagnostic after the first run

The initial adapter conservatively blocked all six footprint copper
bridges for all nets. All 12 tie pads had zero accessible entries. An
isolated follow-up used the declared two-pad `net_tie_pad_groups` to
split each bridge on its perpendicular bisector for the routing model
only. The two halves exactly covered the same polygon. Each half belonged
to the nearer terminal's net. No global nets were merged. The independent
DRC still used the untouched original footprint shapes and net ties.

The same solver then reached 383/395 with 279 vias, 3685 mm of trace,
zero drill contacts and zero new errors or warnings. All six net-tie
connections closed, but one new gap appeared on `/MCU/ADC_TEMP`.
This explains a source-model limitation. It is a follow-up adapter
experiment, separate from the frozen score.

## Native project replay

The workflow below takes the unmodified KiCad 5 files at the revision
above. Keep all referenced sheets and the matching
`Cheap FOCer 2 60mm-cache.lib` with the root schematic. Run from the
Foilfern checkout with a new output directory.

```sh
cargo build --locked --release -p foilfern-mcp --bin foilfern-mcp
uv run scripts/check-cheap-focer-2.py /path/to/Cheap-FOCer-2/source /path/to/new-result
```

The [replay](../../../scripts/check-cheap-focer-2.py) opens each saved
project in a new process. It compares a schematic-only import, a PCB-only
import, and two combined imports. It retains `original/Cheap_FOCer_2.lpp`,
`placement/Cheap_FOCer_2.lpp` and `report.json`. The placement keeps the
net ties and drops copper pours, tracks and vias.

The native check found 8 pages, 294 symbol instances, 193 placed devices,
131 nets, 539 net-assigned copper sites and three unassigned fiducials.
The independent schematic pin partition agrees when counting 11
unconnected pins as singletons. The PCB-only and combined imports agree
on assignments and positions. The six local ties keep separate nets.
The original retains 727 vias, 32 native planes and 2874 traces. Runs are
split at junctions and contacts inside existing copper become explicit
anchor links. A separate planar comparison of the source and converted
tracks and vias, including pad copper, found less than 0.000001 mm²
symmetric difference per net and layer on the 209 occupied combinations.
This check excludes plane fills.

Rebuilding the original gives zero opens, zero copper-to-copper violations
and zero ERC errors. Review the 22 ERC warnings on the singletons.
Native DRC still reports 30 errors (18 copper-to-edge, 11 drill-to-edge,
one drill-to-drill) and 874 warnings under the imported and inherited
rules. The board is a routing control without manufacturing sign-off.

### Rerouting from the native placement

Measure on a single saved placement. Independent imports assign new
UUIDs, which can break geometric ties differently. Use the migrated
profile above for comparison with the earlier results. Request 0.1778 mm
traces, 0.60/0.30 mm vias, `negotiated: true` and `via_cost: 3`.
The native empty board has **408** air wires. KiCad starts at **395**
because 13 same-net pad contacts already touch. Quote the KiCad DRC
count after returning the generated tracks and vias to the empty KiCad
board. Never compare the two raw numerators.

The first native replay (release `target/release/foilfern-mcp`,
`3f56ffd` plus the import changes, SHA-256
`01dcdff52c82ade4e8268f5b5cc821e13b2bfaf1340ddbdcaba13318a405e4b0`)
closed 399/408 native and **386/395** in KiCad. It used 312 vias and
3939.90 mm of tracks. The 9 residual connections matched after reopening
and after KiCad 10.0.8 DRC. No new errors, warnings or drill contacts
were found. All six ties and `/MCU/ADC_TEMP` connected. The original
378/395 trial remains the blind score.

### Directed launches

On the same saved placement, KiCad 10.0.8 confirmed **390/395** with
2629 segments, 333 vias and 4079.28 mm of copper. This closes four more
connections for 21 more vias and 139.38 mm of extra track. The open nets
are `PD2`, `PB3`, `PB4`, `/MCU/H1` and `/MCU/LED_RED`. The missing set
changed, so this is a new complete pass. There were no additional KiCad
errors, warnings or drilled lands. Foilfern reported 403/408 and the same
five opens after reopening.

The release `target/release/foilfern-mcp` built from `30a1ca4` plus the
directed-exit changes had SHA-256
`3b890055c3ec6ced4a0340a3035513ecf1a31e4e1ee216ca62e60314d15db414`.
The run used 588 searches and 114 rip-ups. It reports 277 endpoint
refinements. The strict edge pass checked 421 segments and reused 1242
cached answers.

### Regional comparison

[The regional alternative](../compact-charger/router-comparison.md#regional-capacity-alternative)
on the same migrated placement produced **383/395**, 297 vias and
3879.02 mm of tracks. The 12 opens matched between Foilfern and KiCad.
There were no new KiCad errors, warnings or drilled lands. Fewer vias
came at the expense of connectivity, so the 390/395 run wins this
comparison. Keep the saved snapshot for comparisons. Importing the
original KiCad 5 board directly uses different edge and hole rules.

### Solder mask windows

The same request with release `target/release/foilfern-mcp` at `8a9ed3b`
closed **391/395** in KiCad and 404/408 in Foilfern. Both leave `PB4`,
`PD2`, `PB3` and `/MCU/LED_RED` open. Reserving an unclaimed mask window
on first use initially left eight opens. A small cost for occupying one
recovered four. Compared with directed launches, this spent 25 more vias
(358 total) and saved 90.86 mm of track (3988.42 mm total). There were no
additional KiCad errors, warnings or drilled lands.
