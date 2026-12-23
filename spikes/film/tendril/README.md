# Tendril — Spec in. Board out.

An 82-second film of Foilfern runs 7, 7b and 7c. Two camera takes, a
shared score and a bilingual compositor produce four MP4s. The assets
and videos stay outside Git.

## Render

Build the two release binaries from the repository root in the development
shell. Pass absolute paths to the film assets, a **new** output directory
and the last run's directory.

```sh
cargo build --release --locked -p foilfern-mcp --bin foilfern-mcp
cd spikes/film
cargo build --release --locked
cd tendril
./make.sh /path/to/film /path/to/new-output /path/to/run7c
```

Use Bash, jq, GNU coreutils, uv, FFmpeg with libx264, and fontconfig with
Inter Display, Inter and JetBrainsMono Nerd Font. Set FILM and MCP to
absolute binary paths if using an external build directory. On the Intel
machine that rendered this cut we used `INTEL_DEBUG=sync ./make.sh ...`
as a temporary driver workaround. A reset is still possible. The renderer
restarts the GPU at the first unwritten frame.

The assets directory holds spec-en/SPEC.md, sheet.json, models/usb4105.step
and the five project directories from shots.json, each with tendril.lpp.
The Russian brief comes from run7c/SPEC.md. The script exports the
schematic SVG from a private copy of 7-usb. In the Russian edition the
localised SVG annotations are presentation text. Reference designators,
net names, silkscreen, part markings and tool identifiers retain their
original spelling.

The result files are Foilfern-Tendril-{wide,tall}-{en,ru}.mp4. To edit
titles or music after the 3D render, set R to the output directory. Preview
times are seconds in the finished film. Run encode.sh without arguments
to encode all four editions.

```sh
export R=/path/to/output
FORMAT=tall LANGUAGE=ru uv run --locked python compose.py 10 26 35 55 57.6 64 70 75 80
uv run --locked python soundtrack.py
./encode.sh tall ru
```

## Recording

Run 7b picked up the board saved in batch 020 of run 7. Its input matches
3-stitched. Run 7c then revised the USB circuitry of the board from 7b.
This cut uses the first placement and two routes from run 7, the stitched
board and the 7-usb project from 7c. It shows the combined change between
the last two snapshots. The 26 parts in the initial placement become 27
when C10 lands. The film supplies the USB-C model and the resistor codes
and omits any production date code.

The 451 calls count 144 logged responses through batch 020, 200 from run
7b and 107 from the recorded project operations of run 7c. The elapsed clock
interpolates the active-time estimates of the run7-v6 edit, ending at 48:19.
The film uses rounded minutes. All PCB edits were performed through tools.
A human identified the USB issue before the last session. ERC found zero
errors within its coverage, with incomplete role metadata for imported parts.

## Editing

| Film time | Source |
| --- | --- |
| 0–6 s | The last six seconds of the assembled board take |
| 6–16 s | Full scrolling SPEC.md with five highlights, then the final schematic |
| 16–46 s | First 30 seconds of the take, through placement, routing and stitching |
| 46–57 s | Registered copper comparison before and after the USB changes |
| 57–82 s | Seconds 31–56 of the take, including C10, the chip markings and the assembled back |

The X-ray uses a common physical crop. It shows the bottom ground layer,
VBUS on the bottom and its revised top feed, and the two data paths.
Dotted sections denote internal connections of U2 as drawn in DS4260,
figure 17. Their endpoints come from the footprint. Copper coverage uses
checked lengths from full-width reference_coverage, weighted over both
net segments of each line in the final design. It does not measure the
path inside the chip.

portrait.jq keeps the scene times and changes the camera for 9:16. The
portrait X-ray rotates the entire registered view with the connector at
the top. Camera changes to the overhead shots also require revisiting the
via rings and dimension lines. For a timing change check CUTS, the event
stem offsets and the sampled copper counts together.
