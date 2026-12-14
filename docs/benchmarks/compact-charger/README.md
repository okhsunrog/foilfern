# Compact charger routing replay

The [roadmap](../../roadmap.md#immediate-priority--finish-partially-routed-boards)
owns the work order. This record keeps signed-off results separate from new
trials. The native project, library, purchasing data and session logs stay
outside the repository. The public regression suite uses constructed boards.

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
