# Films of a board

Turns recorded states of a board into a short video. A script lists the states
and the scenes between them. The tool works out which copper is new, how it
grows, where the camera has to be and what the numbers are. What the film
tells, and in which order, is up to the author of the script, who is usually
an agent.

The film shows what happened. It compares saved states, so copper that is
removed and routed again is the agent's own.

```sh
cd spikes/film && cargo build --release
F=target/release/film-spike
$F check script.json               # timeline and notes, no pictures
$F board script.json board.png     # storyboard: every scene on one sheet
$F still script.json DIR 7.5 12    # single pictures
$F render script.json draft.mp4 --draft --from 10 --to 20
$F render script.json film.mp4     # 1080p at 30 fps
```

`render` needs ffmpeg on `PATH`, e.g. with `nix shell nixpkgs#ffmpeg`.

## How to make a film

1. Record the run: `record.sh PROJECT_DIR OUT_DIR STOP_FILE` copies the project
   after each save. The CLI saves after each batch, so every step is there.
2. Look through the states and the log. Find the story: what was hard, what
   went wrong, what solved it. One turning point is worth more than ten steps.
3. Write a script with few scenes and run `check`, then `board`. Look at the
   storyboard before anything else. Is the subject in the picture? Does a text
   cover it? Is each scene different from the last?
4. Render a `--draft` and look at the pace. Then set lengths, and change the
   camera where a scene feels flat.
5. Render the film.

The shortest film is three scenes:

```json
{
  "states": {"placed": "a/x.lpp", "routed": "b/x.lpp"},
  "scenes": [
    {"do": "parts", "state": "placed"},
    {"do": "route", "to": "routed"},
    {"do": "pour"}
  ]
}
```

Without a `camera` scene the camera directs itself. As soon as a script has
one, all moves are the script's.

## Script

| Field | |
|---|---|
| `states` | Projects by name. Paths are relative to the script. |
| `scenes` | The film, see below. |
| `title` | Small text beside the name at the top. |
| `format` | `wide` (default), `tall` for phones, or `square`. |
| `sheet` | The schematic page as SVG, from an output job. |
| `models` | STEP files by designator for parts whose library has no 3D model. They are placed on the pads by themselves. `usb-c` is a drawn one. |

A 3D model which its library puts beside the pads is moved onto them.

### Time

A scene starts when the one before it ends. Every scene can also have:

| Field | |
|---|---|
| `time` | Length in seconds. |
| `with` | `true`: start together with the previous scene. |
| `gap` | Seconds added to the start. Negative values overlap. |
| `at` | Start at this second of the film. |
| `name`, `after` | Start when a named scene ends. |
| `wait` | Whether the next scene waits. `camera`, `animate`, `light` and `caption` do not. |
| `clock` | Real time of the run at start and end in seconds, for the counter. |
| `log` | Lines of the agent's log: `[{"at":0.5,"tool":"drc_run","text":["0 errors"],"kind":"good"}]`. `kind` is `good`, `bad` or omitted. |

### Scenes

| `do` | |
|---|---|
| `sheet` | The schematic draws itself. |
| `outline` | The edge of the board draws itself, the body appears. |
| `parts` | The parts of `state` fall onto the board. |
| `route` | Copper changes to that of state `to`: removed traces burn, moved parts travel, new traces grow. |
| `fly` | Like `route` for the listed `nets`, one after the other. The camera follows the head of the trace and goes below the board where the trace does. |
| `explode`, `join` | The layers move apart by `by` (default 7) and together again. |
| `flip` | The board turns over by `by` degrees (default 180). |
| `pour` | Planes flow out of their vias. The board gets its body. `state` is optional. |
| `mask` | Solder mask and print sweep over the board. |
| `camera` | `yaw` (0 is the front), `pitch` (90 is from above, negative is from below), `zoom` (1 is the whole board, 0.3 is close), `focus`. Omitted values stay. |
| `light` | `nets` glow in `color`, for example to point at a fault. `others` dims the rest, `glow` is the strength. With `pulse` light runs along the copper. |
| `caption` | `text` lines at `place` (`bottom`, `top`, `center`), `size` in pixels. |
| `animate` | Any property, see below. |
| `pause` | Nothing. |
| `end` | Closing card with `lines`. |

`focus` is `{"parts":["U1"]}`, `{"nets":["USB_DP"]}`, `{"at":[12,8]}` in board
millimeters, or `{}` for the whole board. It also finds the zoom.

`route` has more:

- `style`: `pierce` (default) stops a trace at a via, grows the via through the
  board and goes on along the other side. `flow` does not stop. `flash` shows
  everything at once.
- `nets` limits it to these nets, `skip` leaves some for a later scene.
- `order`: `left` (default), `right`, `short`, `long`, `together` or `single`.
  `first` lists nets to begin with.
- `via`: seconds for one via (default 0.3).

### Properties

`{"do":"animate","what":["body.opacity"],"to":0.2,"time":1}` moves a property,
`"values":[4,0,4,0]` through several values. `ease` is `smooth`, `linear`,
`out` or `back`. Properties are

- `lift` (mm), `opacity` and `glow` of the layers `parts`, `silk.top`,
  `mask.top`, `copper.top`, `body`, `copper.bottom`, `mask.bottom` and
  `silk.bottom`, e.g. `parts.lift` or `copper.bottom.glow`;
- `vias.opacity`, `table.opacity`, `log.opacity`, `counters.opacity`;
- `explode`, `board.flip`, `board.tilt`, `board.turn` (degrees), `board.lift`;
- `camera.yaw`, `camera.pitch`, `camera.zoom`, `camera.x`, `camera.y`.

Moves can overlap. A later one starts from wherever the value is.

### Numbers in texts

Captions and closing lines take numbers from the recording, so that they are
right: `{vias}`, `{traces}`, `{nets}`, `{parts}`, `{length}` (mm) and `{time}`.
With a state they are fixed: `"{vias:first} vias, then {vias:second}"`.

### Ideas

- Leave one interesting net out of a `route` with `skip` and give it a `fly`.
- `explode` before `flip` shows both sides and what is between them.
- Show a fault with a red `light` and `others: 0.4`, then the state that fixes it.
- `parts.lift` with `ease: back` lifts the parts off to show what is below them.
- `body.opacity` 0.15 turns a finished board into an X-ray.

## Code

`script` reads the file and lays the scenes out in time. `film` turns scenes
into copper changes and keyframes, `growth` plans how a connection grows,
`tracks` holds the keyframes. `paint` draws one moment onto the Bevy scene in
`stage`, `overlay` and `sheet` put texts and the schematic over it.
