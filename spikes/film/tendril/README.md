# Tendril — Spec in. Board out.

A 74-second edit of Foilfern run 7. This directory holds the shot list,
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

The source directory contains sheet.svg, models/usb4105.step and the five
project directories named in shots.json. Each has its own tendril.lpp.
The script queries copies of the boards with the CLI. The film renderer reads
the recorded states and aligns the models of J2 and U2 to their pads in memory.
The markings in shots.json reproduce the three chip and seven resistor labels
from the marked copy of Tendril. They apply to the film only. The original
snapshots have no date code, so the film leaves it off.

The result is Foilfern-Tendril.mp4. To adjust titles or music after the
3D render, set F to the absolute source directory and R to the output directory.

```sh
export F=/absolute/path/to/run7-film-assets R=/absolute/path/to/output
uv run --locked python compose.py 31 46 51 55.3 57 62 66 71
uv run --locked python soundtrack.py
./encode.sh
```

## Timing

The opening comes from the last four seconds of full.mp4. The shot of
the schematic uses the project's SVG. At 12 seconds the film cuts to the
start of the board render. At 42 seconds a top-down comparison takes over
for ten seconds. The assembly resumes at second 32 of full.mp4. Between
55 and 58 seconds the camera travels from the USB protection chip to the
STM32, showing the lettering and solder before the layers separate. The
assembled back is visible from 61.5 to 63.5 seconds in the edit, between
two half turns.

Both X-ray images use the same physical crop, viewing the bottom copper
from above. The data line is drawn at its actual width using the transform
returned by Foilfern. The compositor checks its segments against both
states before drawing the wipe. The coverage percentages come from the run
report. Changing the camera, board or timing also requires revisiting the
via markers, dimension lines and event stem offsets.
