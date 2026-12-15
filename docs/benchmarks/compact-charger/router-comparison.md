# Empty-board router comparison

2026-12-15. These are engineering controls for the [compact charger](README.md).
A and B use the two fixed placements. Each has 137 devices, 428 physical
pad sites, 413 connected sites on 78 nets, 15 unconnected sites and 335
initial gaps. All traces, vias and pours were removed. Both inputs use
four copper layers, 0.20 mm tracks and clearance and 0.60/0.30 mm
through vias. They measure connectivity, not power-stage suitability.

## What runs

- **Foilfern.** The [grid search](../../../crates/foilfern-autoroute/src/search.rs)
  expands a position, layer and heading. The [driver](../../../crates/foilfern-autoroute/src/router.rs)
  grows from connected terminals, validates geometry, checks rip-up
  dependencies and can retry a blocked pad exit. A detached project applies
  the copper, refills planes and checks connectivity. This last step is
  independent of the router's own success count.
- **Backplane hub.** At [93c179b](https://github.com/BackplaneWorks/Backplane/blob/93c179bee2ee712715e2484c280aa572ead75907/native/host/src/kicad/kedit.rs#L2009)
  the route operation calls [kroute.rs](https://github.com/BackplaneWorks/Backplane/blob/93c179bee2ee712715e2484c280aa572ead75907/native/host/src/kicad/kroute.rs#L293).
  It builds a local grid, searches incrementally for each net and can
  return partial copper on a deadline. The cost model uses the board's
  copper layers, via styles and nearby devices.
- **Backplane SketchRoute.** The IPC call in the fast arm used the KiCad
  fork at [8285b86](https://github.com/BackplaneWorks/Backplane_KiCad/blob/8285b86ae6df7b4d4fc66c1c4f346c82b1ea18aa/pcbnew/api/api_pcb_sketch_route.cpp#L91)
  (10.99.0-bp.13.6). Its C++ implementation combines
  [cached edge and via checks](https://github.com/BackplaneWorks/Backplane_KiCad/blob/8285b86ae6df7b4d4fc66c1c4f346c82b1ea18aa/pcbnew/router/pns_sketch_router.cpp#L1988),
  [oriented pad exits](https://github.com/BackplaneWorks/Backplane_KiCad/blob/8285b86ae6df7b4d4fc66c1c4f346c82b1ea18aa/pcbnew/router/pns_sketch_router.cpp#L3881),
  bundle guidance and [best-pass selection](https://github.com/BackplaneWorks/Backplane_KiCad/blob/8285b86ae6df7b4d4fc66c1c4f346c82b1ea18aa/pcbnew/router/pns_sketch_router.cpp#L2590).
  Earlier failures move forward on a later pass. Its
  [board conventions](https://github.com/BackplaneWorks/Backplane_KiCad/blob/8285b86ae6df7b4d4fc66c1c4f346c82b1ea18aa/pcbnew/router/pns_sketch_router.cpp#L5198)
  and restriction on via sites do not provide evidence that every drill
  clears the entire nominal land. We measured the actual holes.
- **tscircuit.** The public [AutoroutingPipelineSolver](https://github.com/tscircuit/tscircuit-autorouter/blob/9fe2406c31151f3d8ff057cc919de934da11d08a/lib/index.ts#L23)
  of `@tscircuit/capacity-autorouter` 0.0.1179 is
  [Pipeline 9](https://github.com/tscircuit/tscircuit-autorouter/blob/9fe2406c31151f3d8ff057cc919de934da11d08a/lib/autorouter-pipelines/AutoroutingPipeline9_PreloadedTraceGraph/AutoroutingPipelineSolver9_PreloadedTraceGraph.ts#L198).
  It plans connections through regions and
  [ports on a graph](https://github.com/tscircuit/tscircuit-autorouter/blob/9fe2406c31151f3d8ff057cc919de934da11d08a/lib/solvers/PortPointPathingSolver/tinyhypergraph/TinyHypergraphPortPointPathingSolver.ts#L1006),
  solves dense regions, stitches and simplifies traces, then runs
  [postprocessing and repair](https://github.com/tscircuit/tscircuit-autorouter/blob/9fe2406c31151f3d8ff057cc919de934da11d08a/lib/autorouter-pipelines/AutoroutingPipeline9_PreloadedTraceGraph/pipeline9PostProcessingSteps.ts).
  On these runs the joint DRC repair stage alone took about 80 and 124 s.
  A completed pipeline can still return physically conflicting routes.

## Checks and limitations

Results below use the same KiCad check on each placement. The saved
Backplane results come from the earlier paired trial. For Foilfern and
tscircuit we copied the matching KiCad board, removed the routed objects,
transformed coordinates, inserted the proposed tracks and through vias,
then reran DRC. Both empty copies gave 335 opens and no other findings.
Counts measure 335 minus the remaining unconnected items. A short can
remove an open, so every row also reports other findings.

| Engine and input | Connected A / B | Vias A / B | Drills intersecting lands A / B | Other KiCad errors A / B |
|---|---:|---:|---:|---:|
| Foilfern `e729fc9` | 298 / 300 | 97 / 110 | 0 / 0 | 2 / 1 |
| Backplane hub, budget exhausted | 101 / 104 | 8 / 28 | 6 / 9 | 0 / 3 |
| Backplane SketchRoute | 322 / 318 | 122 / 156 | 36 / 55 | 0 / 0 |
| tscircuit Pipeline 9 via SRJ | 335 / 335 | 166 / 176 | 6 / 12 | 382 / 748 |

- Backplane used a 60 s budget. The hub calls took about 62 s apiece.
  The three SketchRoute IPC operations per board took 4.66 and 6.12 s.
  The two engines have separate code, options and time limits.
- For tscircuit use one SimpleRouteJson connection per named net,
  one point per physical connected site and one obstacle per pad. Preserve
  board bounds, sample the corner arcs, rotate rectangular dimensions
  and keep circular lands. Other rounded rectangles use their enclosing
  rectangles and four custom lands use their nominal sizes. The adapter
  cannot encode their fingers exactly. Use effort 1, obstacle and trace
  gaps 0.20 mm, board edge 0.30 mm and drill gap 0.35 mm. Disable jumpers,
  blind/buried vias and via-in-pad. Run the local package with network
  fetch disabled. Merge same-net via references at identical nanometer
  coordinates. Solver time was 98.35 and 157.94 s. These wall times have
  different boundaries and machine loads and are not speed ratios.
- The KiCad error totals for tscircuit include 9 and 104 shorting-item
  reports. There were 8 and 13 additional warnings. The original SRJ
  geometry also has intersecting centerlines on the same layer between
  different nets, before any conversion to KiCad. This is a result for
  the adapter, version and inputs here. It does not characterize every
  configuration or the full tscircuit application.
- The two Foilfern controls have zero non-connectivity errors in native
  DRC. All three additional KiCad findings come from a fixture-specific
  0.60 mm edge rule on via copper. Native rules require 0.30 mm on copper
  and 0.50 mm on the drill. With this 0.15 mm ring the KiCad rule is
  equivalent to 0.75 mm from drill to edge. Report these rules explicitly
  instead of treating unlike checks as identical.
- A separate replay of the actual via coordinates through
  `board_assembly_review` confirmed land counts for each engine. Overlap
  of the drill disk with a land is not the same test as a center inside
  the pad. Neither the nominal overlap nor the absence of a KiCad error
  establishes a manufacturing process.

## Where the missing connections went

With the original other routes removed, 11/37 and 9/35 failed requests
could be routed in isolation. On each board 22 other requests had no
access point and four had no usable grid path. This tests that grid and
search configuration only. Changing route order cannot solve all 26.

In the first patch the editor separates the nominal copper clearance
from the extra 0.01 mm grid allowance. At a 0.40 mm pitch a 0.20 mm
pad beside a 0.20 mm track can have exactly 0.20 mm clearance. The new
bounded launch checks the real limit against the pad envelope. A
synthetic case rejects a 1 nm increase of the pad or either net minimum.
With no tuning the release development build on `e729fc9`
(`target/release/foilfern-mcp`, SHA-256
`f37c1238f5f105fca1a3171b08d28c4f748f40a31b55f06a1e704878ad0fdb94`)
reached 311 and 310 after reopening, with 103 and 117 vias. Native
DRC reported only 24 and 25 opens. The same two and one additional
KiCad edge findings remained.

The next tests separate three effects. Can a blocked launch participate
in rip-up? Can a displaced branch negotiate an alternative without losing
a previously completed pair? Can a net with one trapped terminal still
join its other islands? Measure all three on the same frozen inputs.
