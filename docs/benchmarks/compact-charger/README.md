# Compact charger routing replay

The [roadmap](../../roadmap.md#immediate-priority--finish-partially-routed-boards)
owns the work order. This record keeps signed-off results separate from new
trials. The native project, library, purchasing data and session logs stay
outside the repository. The public regression suite uses constructed boards.

The [router comparison](router-comparison.md) follows the actual Backplane
hub and KiCad fork paths, tscircuit Pipeline 9 and the new empty-board
controls. It also checks the transferred copper with KiCad.

## Frozen inputs, 2026-12-14

- Foilfern `31e0e208bbd6ceb1849f231811376a4832c8d946`, API 80, Cargo
  `release`, `target/release/foilfern-mcp`. Retain the same binary for
  controls. The original snapshots use the same 137 positions, 428 pad
  sites, 78 nets, four copper layers and 56 placement distance checks.
- **Local copper** has 513 traces, 249 vias, 20 planes and 18 air wires.
  Board file SHA-256
  `d379a70b064bfb35ca200678e61d78c8dd16599681fd936eff7e61f0f986e1ac`.
  The mixed `routing_copper_prepare` batch SHA-256 is
  `d457445534afb1f716bd4508905500c30400d1d69a7f3c4de92f470bdc91167e`.
  Use the original request, including its 10 polylines, seven vias,
  prohibited plane projections, critical signals and three allowed layers.
  It requests 0.20 mm tracks, 0.40/0.20 mm vias, 0.10 mm pitch, 4 mm
  equivalent via cost, pad escape, congestion history and detour search.
- **Empty routing** uses the two final placements, with all traces, vias
  and planes removed. Each begins with 335 opens. Route all nets on four
  layers with 0.20 mm tracks and clearance and 0.60/0.30 mm vias. This
  measures connectivity under uniform rules. It does not size power copper.
- **Placement** starts before the first board devices. Run the same
  137-position request with initial labels and separately with compact
  labels. Include failed previews. Never treat refusal as a fast success.

## Baseline and interpretation

On the mixed input the router completes 11 of 14 signal connections. Five
air wires remain after rebuilding planes. Three are signals and two are
supply and ground. Halving pitch leaves the same three signals open.
Two signals still fail individually. The third succeeds by itself or in
the critical tier. Changing order alone cannot resolve the first two.

The standalone search used by the board author worked from several
electrically connected anchors and explicit launches. It compared 70
orders for 13 tasks. It also specified return stitching and bypasses.
These are different inputs from the mixed test. Count native progress
after refilling and reopening instead of comparing proposals in memory.

On the final empty-routing controls the baseline connects 296 and 297
of 335 respectively, with 107 vias and zero drill intersections with
pad copper on each. A separate fast routing engine connects 322 and
318, with 36 and 55 drill intersections. Report intersections and
connectivity side by side. Keep the two earlier placement snapshots
separate from these controls.

## Existing copper as an attachment option

The original extractor knew about direct pad-to-via connections when the
pad layer was excluded. The search otherwise seeded components only from
routes it had generated in this call. On the local copper case, a selected
pad and an internal bend could not reach the grid, even though their
connected copper already had usable exits. Native trace links now join
those terminals before search, without equating disconnected pads of the
same net. A dogleg regression exercises bottom-only routing, preservation
of the old traces and undo.

Release replay of the working tree based on `9b4de6c`, same binary path,
profile and mixed input as above. These counts include the explicit plan.

| Result after reopening | Before | With fixed connectivity |
| --- | ---: | ---: |
| Signal connections completed by search | 11/14 | 13/14 |
| Opens including plane-fed nets | 5 | 2 |
| Unchanged original traces and vias | 762/762 | 762/762 |
| Added traces / vias | 282 / 29 | 348 / 29 |
| Non-connectivity errors / warnings | 0 / 1 | 0 / 1 |

The netlist and all 56 placement checks match. LibrePCB CLI 2.1.1 also
reports two opens and one unused via. One remaining signal depends on order.
The other open is a supply split after refill. This is a partial result.

An exploratory control added the failed signal to the critical tier, used
0.05 mm pitch and explicitly requested the remaining supply after refill.
That two-step result reopens with clean ERC/DRC in both tools. It needs 523
new segments and 28 vias including the plan, and changes the request. The
unchanged mixed case above remains the regression target.

## Reverse reachability, 2026-12-14

The original search reached the three-million expansion limit on a single
blocked signal three times. Its first strict search expanded states at
roughly 78,000 distinct layer/grid positions. A reverse flood now checks
small destination components before spending that budget.

Both binaries are Cargo `release` builds of `target/release/foilfern-mcp`.
The control is clean `c9abbb3`. The trial is the working tree at the same
revision with the reverse-probe patch. Fresh copies, cold MCP processes,
one sequential sample per cell in A-before, A-after, B-after, B-before order.
The host was shared. Time covers prepare, guarded apply and save. Independent
readback and upstream checks are outside the timed interval.

| Empty routing | Before | With probe | Connected after reopen | Traces | Vias |
| --- | ---: | ---: | ---: | ---: | ---: |
| Layout A | 52.672 s | 8.681 s | 296/335 | 1283 | 107 |
| Layout B | 58.396 s | 10.936 s | 297/335 | 1481 | 107 |

Both normalized results match the control and the earlier API 80 runs
segment by segment (net, layer, width and endpoints) and via by via
(net, location and dimensions). The remaining connections per net match.
LibrePCB CLI 2.1.1 reports only 39 and 38 missing connections respectively.
The search's routed counter overstated physical progress on this revision.
The following replay isolates and fixes one cause. Always count remaining
connections from the reopened board for acceptance.

## Lost attachments during rip-up

The original dependency walk followed references to generated trace and
via IDs. Suppose the router joins A to B and then fulfils B–C with an
A–C segment. Its start is a terminal, so ripping up A–B could leave a
claim that B–C was still connected. The router now replays endpoint
connectivity in insertion order and checks all dependent removals against
the rip-up budget and protected priority tier before touching copper.

Replay at `8776f82` plus the dependency patch, same release binary path
and empty-routing controls. Wall times are single samples covering
preparation, apply and save under shared host load.

| Layout | Search / reopened before | Search / reopened after | Time | Traces | Vias | Length |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| A | 298 / 296 | 298 / 298 | 11.091 s | 1241 | 97 | 1551.90 mm |
| B | 300 / 297 | 300 / 300 | 12.689 s | 1469 | 110 | 1679.78 mm |

The per-net failure counts now equal those on the reopened boards.
LibrePCB CLI 2.1.1 reports only 37 and 35 missing connections. Neither
layout has a drill intersecting a pad. Both complete local-routing variants
below still match their original saved geometry, including all vias.
On the [independent OLED control](../esp-pd-sink/review/performance/release/BUILTIN.md)
both the original build and the patch refuse to apply a cut ground plane
and leave the project files unchanged.

## Native completion from 18 opens

API 81 working tree based on `a46795a`, Cargo `release`,
`target/release/foilfern-mcp`. Start at the frozen local copper case, omit
the entire external interconnect plan, and retain the original critical
signals and plane exclusions. Use `routing_compare` with `options` set to
the following, plus those two original lists.

```json
{
  "layers": ["top", "bottom", "inner2"],
  "trace_width": 0.2, "via_size": 0.4, "via_drill": 0.2,
  "grid_pitch": 0.075, "via_cost": 4,
  "pad_escape": true, "congestion_history": true,
  "detour_search": true, "refill_passes": 1
}
```

The three default orders produced 1, 0 and 2 final opens for shortest,
longest and constrained first. The recommendation was longest first.
Prepare, apply, board readback, DRC and save took 22.1 s in one comparison
sample and 14.6 s in a separate `routing_prepare` sample with
`order: "longest_first"`. Both use a fresh process. Times vary with load.

The first search routed 18 requests, then refill revealed one open on the
ground net. An additional nine segments and two vias restored it. All 762
original copper objects kept their geometry. The reopened result has 891
segments, 278 vias, 20 planes, all 56 placement checks passing and no ERC
or DRC findings in either Foilfern or LibrePCB CLI 2.1.1. An independent
Gerber and drill connectivity check found all 78 nets complete, with 15
unconnected pins still isolated. The original intersections of 26 drills
with paste openings remain. These checks do not qualify the board for use.

The manually finished reference used 69.3 mm of traces on the internal
supply layer. This first complete native trial used 341.1 mm. Its 3.3 V
copper on that layer measured about 1289 mm² versus 1472 mm². Both have a
continuous ground reference on the other inner layer. Reducing the use of
the supply layer without losing connectivity is a separate quality gate.

## Layer and bend costs

Release `target/release/foilfern-mcp`, working tree based on `c01e7ca`.
Same 18-open project and settings as the previous section, with a fixed
`constrained_first` order for all four runs. These are additions only,
including the retained refill pass. Partly routed rows omit missing wires
and cannot be ranked by length against the complete alternatives.

| Bend cost | Inner layer 2 cost | Opens | New segments | New vias | Inner 2 mm | New mm |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Default | 100% | 2 | 385 | 32 | 254.8 | 619.7 |
| Default | 200% | 1 | 313 | 33 | 81.6 | 609.6 |
| 0.15 mm | 100% | 0 | 277 | 36 | 269.9 | 646.7 |
| 0.15 mm | 200% | 0 | 283 | 46 | 57.9 | 670.1 |

With `"bend_cost":0.15` and `"layer_cost_percent":{"inner2":200}` the
reopened board has 796 segments, 295 vias and 99.2 mm of traces on the
internal supply layer including existing copper. Its 3.3 V copper measures
1448 mm² on that layer. The same independent output checks pass, with no
additional drill-to-land, mask or paste intersections. Raising the layer
cost preserved more supply copper at the expense of ten new vias and
23.4 mm of extra travel relative to the same bend cost alone.

## Automatic strategy comparison

The API 82 development build on `bd28566` used Cargo `release` and
`target/release/foilfern-mcp`, SHA-256
`e2ad69d8d678d886260acd6e0f59fb8ae52acb453bea541e39aacc09e49af991`.
Start with the same 18 opens and physical constraints. Preserve the layer
allowlist, trace and via dimensions, critical nets and plane exclusions.
Omit order, pitch, costs, pad escape, detour search, congestion history and
refill count. Pass `automatic: {}` alongside `options` to `routing_compare`.

| Attempt | Checked opens | Searches | Added traces | Bends | Added vias | Added In2 mm |
|---|---:|---:|---:|---:|---:|---:|
| Initial grid | 1 | 22 | 383 | 327 | 36 | 274.37 |
| Refined grid with inner plane cost | 0 | 21 | 283 | 216 | 46 | 57.90 |
| Refined grid, long connections first | 0 | 22 | 378 | 329 | 29 | 299.77 |

The default worker stopped after trial two in 12.28 s. The full local
check took 37.53 s including apply, save, reopen, comparison and LibrePCB
strict ERC/DRC. All 762 prior copper objects, devices and the netlist
matched, all 56 placement checks passed and both checkers reported zero
errors and warnings. With `keep: 2` the worker ran all three trials in
20.90 s and retained both complete options. The via-count tie-breaker
favored trial three. The default retains trial two and stops early.
These are individual measurements on the partial board. They do not
establish that an empty board can be routed completely or that extra
vias are an acceptable power-distribution tradeoff.

## Temporary pad exit reservation

The development build on `6d4fd8e`, Cargo `release`,
`target/release/foilfern-mcp`, SHA-256
`aec2933e22dc0524df2fc4d192e8880ff99cd1e58c5460628a1c912c577b94fa`,
ran the frozen mixed request unchanged. The earlier 13/14 search had
exhausted its soft budget trying to cross a protected trace. One isolated
probe and one new priority-first pass completed 14/14 with no rip-ups
(31 searches total). Including the explicit input, the patch adds 379
segments, 32 vias and 635.85 mm of trace, 273.3 mm on In2. It preserved
all 762 source copper objects. The prepare/apply/read/DRC/save batch ran in
29.61 s under heavy parallel load. No speed comparison is implied.

Both Foilfern and LibrePCB after reopening report one open supply connection
and one unused via warning. The explicit edits alone had connected the
supply. Routing the 14 signals split it again. The supply is outside the
selected net list. This meets the signal target only.

On the separate 18-open case the first automatic attempt now closes all
connections with 38 added vias, 353 bends and 318.80 mm on In2. The
second choice still has 46 added vias, 216 bends and 57.90 mm on In2.
Use `automatic.keep: 2` to see both or 3 for the longer search. Reaching
the target earlier can trade away more inner-layer copper.

## Initial label search

The initial placement request on the empty schematic board tried 3,799
nearby translations for 137 names. Run the same request on copies, including
the failing apply, and compare the entire per-name reports. The board has
one independent placement DRC error and both versions must refuse it.

Cargo `release`, `target/release/foilfern-mcp`. The control at `c9abbb3`
took 187.1 s wall and 184.5 s user CPU. The label patch based on `31d1753`
took 21.6 s and 20.5 s wall (21.5 s and 20.2 s user CPU) in two fresh
processes. The intervening commits changed routing, which this placement
request does not invoke. Host load varies, so these are replay observations.
Both versions moved 25 labels, kept 10 and reported 102 with no fit.
All 137 before/after positions, check results, attempt counts and statuses
match. The compact packing control has its own search policy and matched
its own reports, including 24 no-fit labels and 17 unverified results.

Each early rejection requires a point strictly inside the actual filled
stroke and inside a forbidden area or outside the board. A miss still runs
the complete text geometry check. The final review remains independent.

## Compact name packing

The explicit compact request uses 0.8 mm text, 0.15 mm strokes and a
0.125 mm box gap on the early dense layout. A release replay of
`target/release/foilfern-mcp` based on `baad679` found 113
verified poses out of 137, up from 96. It reported 19 no-fit and five
unverified labels, down from 24 and 17 respectively. The number of
exact trials increased from 113 to 238. The packer samples 0.25 mm
offsets and retains spatially distinct candidates. A single competing
automatic label may yield its reservation to a more constrained one.

The preview still blocks apply. Five automatic searches initially had
no box to test at all. The new report includes a nearby rejected pose
and its fixed obstacles so those searches can be distinguished from
conflicts with other packed names.

## Courtyard controls

Release `target/release/foilfern-mcp`, working tree based on `c832259`.
The 65 × 58 mm early placement has seven known pairs. Four are between
the module and round test pads, two involve lead solder pads, and one
is a resistor beside a test pad. The new `courtyard_review` returns the
same seven pairs as the independent geometry check, including the pair
of circular pads. The revised 65.5 × 58 mm placement and both final
placement controls report zero. All devices have usable courtyard artwork.
The native body-against-courtyard check reports no conflicts in these
fixtures. Keep that separate from this additional placement advice.

## Assembly and independent plot checks

API 82 development build on `da04eb4`, Cargo `release`,
`target/release/foilfern-mcp`, SHA-256
`a3708d14b5a67cd9b5068b3c8445de0408db15eb0004af8a2a8a84af9ebccfe5`.
An automatic replay with only the physical constraints and protected nets
completed all 18 connections on its first trial (7.54 s of worker time
in one run). It added 412 trace segments and 38 vias, preserving all 762
input copper objects. The saved project passed LibrePCB strict ERC/DRC.
Both empty routing controls also matched the earlier 298/335 and 300/335
results by trace geometry, vias and remaining air wires.

| Source | Drills on lands | Mask contacts | Paste contacts | Clipped marks |
|---|---:|---:|---:|---:|
| Initial finished placement | 30 | 26 | 26 | 1 |
| Corrected finished placement | 30 | 26 | 26 | 0 |
| Frozen 18-open input | 30 | 26 | 26 | 1 |
| Automatic result | 30 | 26 | 26 | 1 |

The tool located the footprint circle cut by a neighboring mask window
(0.01148 mm² with 0.5 µm arc tolerance). The placement correction clears
it. The routing replay keeps the original poses, so it inherits the clip.
Counts are distinct via drills in each category. The zero-delta result
does not remove the need for an assembly review.

The [independent checker](../../gerber-check.md) reconstructed 78 named
nets from 428 surface sites, including 15 isolated unconnected sites,
and 287 plated vias on the automatic result. There were no opens, shorts,
missing terminals, lost barrels or unassigned copper islands. The saved
278- and 295-via alternatives also passed. On the mixed request it
independently found exactly two connected islands on the open supply.
Synthetic plots catch a missing trace, bridge, missing annulus and
misplaced plated hole.

## Checks for each change

1. Use the same release profile and a fresh project copy per run. Record
   binary path, source revision and dirty state, input hashes, request,
   host conditions and whether a previous DRC baseline was reused.
2. Record search attempts, rip-ups, generated objects, missing nets, DRC
   categories and elapsed time separately for preparation and application.
   Record failed validation as well as accepted results.
3. Apply only accepted candidates. Reopen, verify netlist, protected
   copper, rebuilt per-net connectivity and DRC. Compare to the upstream
   CLI. Count drill intersections with lands, mask and paste separately.
4. For a fresh end-to-end trial record time to first saved full routing,
   time to checked outputs, calls, output volume, input cache hits,
   uncached input, generation and external scripts. Exclude coordinator
   probes. Keep library conversion and reporting as separate stages.
