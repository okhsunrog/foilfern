# Independent KiCad and plot checks

These checks need a repository checkout, `uv`, a release `foilfern-mcp`
and, for the KiCad steps, KiCad 10 with `pcbnew` available to Python. They
are development tools for verifying the importer and the router against an
independent implementation. The [board workflow](mcp-board-workflow.md),
which the server embeds as a guide, does not depend on them.

## Verify a KiCad placement independently

Run `uv run scripts/check-kicad-routing.py board.kicad_pcb NEW_DIRECTORY`.
The script pairs a disposable placement with its project rules, routes,
reopens and replays the copper in KiCad. It compares DRC object IDs and
reports new violations, opens, length and vias. By default this test
removes copper pours and uses the Default class dimensions. Add
`--retain-pours` to remove only tracks and vias, inherit net-class
widths and check the new copper against the original refilled zones.
Use `--reroute-thermal` to keep those pours and detect existing via arrays
under SMD pads, with no pad selectors or routing request file. The checker
matches every retained via back to the original by position, net, copper
diameter and drill, and records the KiCad UUIDs.
Use `--keep-pad-vias U1.33` to retain existing same-net through vias
whose centers lie on that SMD pad. Repeat for other lands. This preserves
the existing holes with no other tracks, uses native pad contacts and
checks the retained net, position and dimensions on readback. The report
separates input via count from total vias. For inferred and explicit pairs the script
verifies reported lengths, skew, layer changes and overlaps after reopening. Use
`--request FILE` to reproduce a specific comparison.
Pass `--freerouting PATH` for the same placement. A Freerouting timeout
retains the native results, reports `status: "timeout"` and exits with
code 2. Times include different stages and depend on machine load.

See the [Cheap FOCer 2 check](benchmarks/cheap-focer-2/README.md) for a
complete KiCad input example.

## Check fabrication plots

The [ESP-PD-Sink replay](benchmarks/esp-pd-sink/HANDOFF.md) includes
a repeatable four-layer request. For a separate connectivity check run
`uv run scripts/check-gerber.py PROJECT.lpp` against a release MCP binary.
The check matches plated pad drills and straight slots as well as vias.
It checks each barrel against every layer in its span. Drill contacts
with surface openings are reported separately for vias. Curved slots
and multi-segment drill paths are outside the supported input.
See [plot checks](gerber-check.md) for its options.

For a KiCad round trip use
`uv run scripts/check-gerber.py PROJECT.lpp --compare-kicad BOARD.kicad_pcb`.
Provide the matching routed PCB with its project file and KiCad 10 CLI.
The check exports a fresh KiCad plot set in a temporary directory, verifies
its connectivity against the same pad sites, and compares individual
drill contacts with mask and paste on both faces. Equal counts can hide
different exposed vias. A difference fails this check. Passing does not
imply identical plane fills, aperture outlines or impedance.
