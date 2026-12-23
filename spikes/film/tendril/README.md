# Tendril — Spec in. Board out.

An 82-second edit of Foilfern runs 7 and 7b. This directory holds the shot list,
titles, graphics and score. The source projects and rendered film live
outside Git.

## Render

Build the two release binaries in the repository's development shell.

```sh
cargo build --release --locked -p foilfern-mcp --bin foilfern-mcp
cd spikes/film
cargo build --release --locked
cd tendril
./make.sh /absolute/path/to/run7-film-assets /absolute/path/to/new-output
```

Use Bash, jq, GNU coreutils, uv, FFmpeg with libx264, and fontconfig with
Inter Display, Inter and JetBrainsMono Nerd Font installed. The render needs
the same GPU setup as film-spike. Set FILM and MCP to absolute binary paths
when using an external build directory.

The source directory contains spec-en/SPEC.md, sheet.svg, models/usb4105.step and the five
project directories named in shots.json. Each has its own tendril.lpp.
The script queries copies of the boards with the CLI. The film renderer reads
the recorded states and aligns the models of J2 and U2 to their pads in memory.
The markings in shots.json reproduce the three chip and seven resistor labels
from the marked copy of Tendril. They apply to the film only. The original
snapshots have no date code, so the film leaves it off.

For the Intel driver on the machine that made this cut, make.sh defaults
INTEL_DEBUG to sync. A driver reset can still interrupt a still preview.
The full renderer retries from the first unwritten frame.

The result is Foilfern-Tendril.mp4. To adjust titles or music after the
3D render, set F to the absolute source directory and R to the output directory.

```sh
export F=/absolute/path/to/run7-film-assets R=/absolute/path/to/output
uv run --locked python compose.py 10 22 35 51 56 63 70 74 80
uv run --locked python soundtrack.py
./encode.sh
```

## Recording and timing

Run 7b continued the board saved in batch 020 of run 7. Its starting
board.lp matches 3-stitched. The final board.lp matches 6-finished.
The film follows that branch of the work. It omits the separate ending of
run 7, where the agent took another route for VBUS.

The 344 calls count the 144 logged responses through batch 020 and the
200 responses in run 7b. The elapsed clock interpolates the timing anchors
of the run7-v5 edit. Its 38 minutes 50 seconds of active time exclude the
gap between sessions and the interrupted terminal session. The counters
come from film-spike counts at 30 fps. They describe visible copper as it
grows, including the temporary dip when the agent discards part of a route.

| Film time | Source |
| --- | --- |
| 0–6 s | The final six seconds of full.mp4 |
| 6–16 s | Four excerpts of the translated brief and the exported schematic |
| 16–46 s | First 30 seconds of full.mp4, through placement, two routing passes and stitching |
| 46–58 s | Bottom copper seen from the top, with the D+ and D− traces in registration |
| 58–82 s | Seconds 32–56 of full.mp4, including the macro move and a two-second view of the assembled back |

The X-ray uses the same physical rectangle for both states. The compositor
checks that the USB trace geometry is unchanged, colors only the bottom
VBUS run orange, and reads the full-width GND coverage for each data line
from reference_coverage. The remaining crossing below D+ is intentional.
The final via near C5 and C6 brings the total to 27.

Changing the camera, board or timing requires revisiting the via markers,
dimension lines, X-ray callouts and event stem offsets.
