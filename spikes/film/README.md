# Film of an agent run

An experiment: turn the board states of an agent run into a short video. The
schematic draws itself, parts drop onto the board, traces grow from their pads
with a spark at the tip, removed copper burns red, ground pours flow out of
their vias, then solder mask and print sweep over the board. The agent's log
runs beside it.

The film shows what happened. It compares consecutive saved states, so removed
and rerouted copper is the agent's own.

```sh
cd spikes/film
cargo build --release
# Single frames for checking, 1280x720:
target/release/film-spike script.json still OUT_DIR 7.5 12 26
# The film, 1920x1080 at 30 fps. Needs ffmpeg on PATH:
nix shell nixpkgs#ffmpeg -c target/release/film-spike script.json film.mp4
```

## Recording

The CLI saves the project after each batch, so copying the project directory
after every save records a run. `record.sh PROJECT_DIR OUT_DIR STOP_FILE` does
that. It ends some minutes after `STOP_FILE` appears.

## Script

Paths are relative to the working directory.

```json
{
  "title": "agent run 7 · live log",
  "end": ["Spec in. Board out.", "27 minutes, 193 tool calls"],
  "sheet": "sheet.svg",
  "stand_ins": {"J1": "usb-c"},
  "shifts": {"U2": [0.97, 0.84]},
  "states": [
    {"project": "0-placed/x.lpp", "hold": 0.5, "clock": [0, 1102], "lines": []},
    {"project": "1-routed/x.lpp", "grow": 5.2, "hold": 0.8, "clock": [1102, 1174],
     "focus": [11.0, 12.5, 0.5],
     "lines": [{"at": 0.2, "tool": "routing_compare", "text": ["6 strategies"], "kind": "good"}]}
  ],
  "finish": {"clock": [1510, 1604], "lines": []}
}
```

- `states`: the first one has all parts and no traces. `grow` and `hold` are
  seconds of film, `clock` the real time of the run in seconds. `focus` is a
  close-up: board position and zoom.
- `lines`: log entries, `at` seconds after the start of their state. For the
  first state that is the start of the film. `kind` is `good`, `bad` or
  omitted.
- `sheet`: the schematic page as SVG, from an output job with an `.svg` path.
- `stand_ins`: a body for a part whose library has no 3D model.
- `shifts`: corrects a 3D model that its library places off the pads.

## Findings

- `BoardMesh` keeps parts apart but merges copper by side. The film builds
  traces, vias and pours itself from the project.
- 3D shows import faults that 2D hides: a model beside its pads (USBLC6-2SC6
  from LCSC) and parts without a model.
