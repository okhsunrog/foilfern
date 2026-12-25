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
$F sound script.json sound.wav     # only the sound, in a few seconds
$F render script.json draft.mp4 --draft --from 10 --to 20
$F render script.json film.mp4     # 1080p at 30 fps
```

`film.mp4` appears when it is complete, until then it is `film.part.mp4`. If the
driver resets the GPU, `render` waits a little and goes on at the first missing
picture.
`sound` and `render` need ffmpeg on `PATH`, e.g. with
`nix shell nixpkgs#ffmpeg`.

## How to make a film

1. Record the run: `record.sh PROJECT_DIR OUT_DIR STOP_FILE` copies the project
   after each save. The CLI saves after each batch, so every step is there.
2. Look through the states and the log. Find the story: what was hard, what
   went wrong, what solved it. One turning point is worth more than ten steps.
3. Write a script with few scenes and run `check`, then `board`. Look at the
   storyboard before anything else. Is the subject in the picture? Does a text
   cover it? Is each scene different from the last?
4. With sound, `check` also prints bar and beat of each scene. Set the lengths
   so that the large ones (`route`, `pour`, `explode`, `end`) start on beat 1.
5. Render a `--draft` and look at the pace. Then set lengths, and change the
   camera where a scene feels flat. An agent cannot hear the result: ask
   someone to listen before you call it done.
6. Render the film.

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
| `sheet` | The schematic page as SVG, from an output job, or a list of pages. |
| `models` | STEP files by designator for parts whose library has no 3D model. They are placed on the pads by themselves. `usb-c` is a drawn one. |
| `markings` | What is printed on parts, by designator, instead of the marking in the project: `{"U1":{"lines":["STM32F","042K6T6"],"date":"6 51"}}`. |
| `metal` | The color of what is metal in the 3D model of a part, such as the shield of a radio module: `{"U6":"#ffffff"}`. |
| `audio` | Music and sounds, see below. Without it the film is silent. |
| `log` | How the lines of the agent's log are shown: `panel` (default) lists the last ones beside the board, `line` only the newest at the bottom. Choose `line` for a film with titles. |

3D models of packages are shared by many parts and carry no name. Parts show
the attribute `MARKING` of the project, see
[board_assembly_review](../../docs/mcp-design.md). Set it there, then every 3D
view has it. `markings` is for what belongs to the film only: `date` is a date
code, which appears on packages above 4 mm. `_512_` is an underlined line.

Parts are soldered where they stand on their pads, by
[`foilfern-render3d`](../../crates/foilfern-render3d/README.md). The solder
rises when a part has landed and is gone while it moves.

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
| `wait` | Whether the next scene waits. `camera`, `animate`, `light`, `measure` and texts do not. |
| `clock` | Real time of the run at start and end in seconds, for the counter. |
| `log` | Lines of the agent's log: `[{"at":0.5,"tool":"drc_run","text":["0 errors"],"kind":"good"}]`. `kind` is `good`, `bad` or omitted. |

### Scenes

| `do` | |
|---|---|
| `tease` | Shows the board as it is in a later scene, then cuts to what follows. `of` names that scene, a `camera` move for example. Default: `end`. |
| `spec` | The text the work started from. `file` is Markdown or plain text. `marks` are passages to mark: `[{"text":"no larger than 45 × 30 mm","label":"max 45 × 30 mm"}]`, exact words in the order of the text. The labels gather in a list beside the page. |
| `sheet` | The schematic draws itself. Several pages follow each other, 1.2 s each are enough to stop the film and read one. |
| `outline` | The edge of the board draws itself, the body appears. |
| `parts` | The parts of `state` fall onto the board. |
| `route` | Copper changes to that of state `to`: removed traces burn, moved parts travel, new traces grow and new parts fall. |
| `fly` | Like `route` for the listed `nets`, one after the other. The camera follows the head of the trace and goes below the board where the trace does. |
| `explode`, `join` | The layers move apart by `by` (default 7) and together again. Copper inside the board comes out between the slabs. |
| `spread` | The parts fly off and the copper layers lie down side by side, with a name from `labels` below each. All are seen from above, the bottom one through the board. Needs about 2.3 times the `zoom` of the board, `pitch` 85, and a `pause` after it. |
| `gather` | The layers become a board again and the parts fall back onto it. |
| `flip` | The board turns over by `by` degrees (default 180). |
| `pour` | Planes flow out of their vias. The board gets its body. `state` is optional. |
| `mask` | Solder mask and print sweep over the board. |
| `xray` | A flat look through the board from above at state `from`. In the middle of the scene `to` replaces it. See below. |
| `layers` | The copper layers over the whole picture, one after the other, flat and without parts. See below. |
| `camera` | `yaw` (0 is the front), `pitch` (90 is from above, negative is from below), `zoom` (1 is the whole board, 0.3 is close), `focus`. Omitted values stay. |
| `light` | `nets` glow in `color`, for example to point at a fault. `others` dims the rest, `glow` is the strength. With `pulse` light runs along the copper. |
| `measure` | Lines along two edges of the board with its size, from its outline. Look from above and leave room, `zoom` 1.5 or more. |
| `title` | Large `text` lines, `*words between asterisks*` in color. `tone` is `good` (default), `bad` or `plain`. `place` is `bottom` (default), `top`, `center` or `left`, where the board makes room. `size` in pixels, default 72. |
| `stats` | Large numbers on the left which count up: `{"items":[{"value":"17","label":"vias","tone":"bad"}],"text":["Too many."]}`. The board makes room. |
| `caption` | Small `text` lines at a `place`, `size` in pixels, default 44. |
| `animate` | Any property, see below. |
| `pause` | Nothing. |
| `end` | Closing card with `lines`. The first one is large. |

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

`xray` shows what no view of the finished board can, for example how a power
trace cuts the ground below a fast signal, and how it is out of the way later:

```
{"do":"xray","from":"stitched","to":"final","ground":"Ground layer","nets":[
  {"net":"USB_DP","color":"#b9f36a","label":"USB data (D+)"},
  {"net":"VBUS","color":"#ff7f52","label":"5 V"}]}
```

All copper of one `side` (`bottom` by default) is dark, the `nets` have their
colors. `"net":"USB_DP,USB_DM"` gives a pair one color. A net needs copper in one
of the two states only, it may be split in between. The first entry is what
the picture is about: its traces on the other side lie on top, and light runs
along them at the end. Those of other nets are pale. The pour of a net has its
color too, a bit darker, so the X-ray also shows a trace which cuts through a
power pour. `focus` and `zoom` are those of `camera`; the default is the first
entry.
Change the board to the same state meanwhile, with a `route` of style `flash`
and `"wait": false`.

`layers` shows the routing. In a view of the board parts, mask and pours hide
most of it. Here the traces of a layer are bright, its filled areas are dark,
and the board fills the picture. One which is taller than wide is turned:

```
{"do":"layers","state":"final","time":14,"pages":[
  {"layer":1,"label":"1  Parts and gate drive"},
  {"layer":2,"label":"2  Ground"}]}
```

Without `pages` each copper layer has one. The pages share the time, 3 to 4 s
each are enough. The traces draw themselves in the first half of it. A page
also takes a `state`, a `color` and `nets` like those of `xray`, and a `width`
in millimeters for the whole picture, to compare boards at one scale. Without
`layer` all traces lie over each other, each layer in its color. Pages of the
same layer with one `state` after the other draw only what is new, so they show
how the routing came to be.

### Properties

`{"do":"animate","what":["body.opacity"],"to":0.2,"time":1}` moves a property,
`"values":[4,0,4,0]` through several values. `ease` is `smooth`, `linear`,
`out` or `back`. Properties are

- `lift` (mm), `opacity` and `glow` of the layers `parts`, `silk.top`,
  `mask.top`, `copper.top`, `body`, `copper.bottom`, `mask.bottom` and
  `silk.bottom`, e.g. `parts.lift` or `copper.bottom.glow`;
- `pads.shade` (1 is gold, 0 is dull) and `parts.opacity` (0.1 is a ghost), so
  that growing traces stand out;
- `vias.opacity`, `table.opacity`, `log.opacity`, `counters.opacity`;
- `explode`, `board.flip`, `board.tilt`, `board.turn` (degrees), `board.lift`;
- `camera.yaw`, `camera.pitch`, `camera.zoom`, `camera.x`, `camera.y`,
  `camera.aside` (1 makes room for texts on the left);
- `music.energy` (how full the music is, 0 to 1), `music.filter` (1 is open, 0
  is as if under water), `music.volume`, `effects.volume`.

Moves can overlap. A later one starts from wherever the value is.

### Sound

`"audio": {}` is enough. All of it is computed, there are no samples and no
rights of others.

| Field | |
|---|---|
| `tempo` | Beats per minute, default 100. Starts and lengths of scenes are rounded to half beats. |
| `mood` | `drive` (default) has drums and a bass, `calm` only chords and notes. |
| `sounds` | `few` (default) has one voice at a time, `many` a sound for every trace, via, part, number and line. |
| `file` | A track of your own instead of the generated music, with its `tempo`. `skip` is the second at which the film starts in it. |
| `music`, `effects` | Levels, default 1, 0 is off. |

Every sound belongs to something in the picture and starts with it. While
copper grows, the music leaves the melody to it: about two notes a second, low
on the left of the board and high on the right, in the chords of the music.
Large parts touch down, and what moves the whole picture moves air. `good` and
`bad` log lines have a note. Texts, numbers, vias and small parts are silent.

With `many` all of them can be heard: traces and vias play their own notes,
copper burns, numbers tick. That suits a short film of a small board. With a
thousand traces it turns into noise.

The music gets fuller with the scenes: only chords for `spec`, a beat with the
first `route`, everything for `pour` and `mask`. It sinks under water while the
camera is below the board, steps back behind loud effects and ends in major.
The film has -17 LUFS, with `many` the -14 LUFS of the large platforms.

### Numbers in texts

All texts take numbers from the recording, so that they are right: `{vias}`,
`{traces}`, `{nets}`, `{parts}`, `{length}` (mm) and `{time}`. With a state they
are fixed: `"{vias:first} vias, then {vias:second}"`. `{covered:USB_DP:final}`
is the share of a net with a pour next to it over its whole width, the same
measurement as `reference_coverage` with `full_width`. `{covered:USB_DP,USB_DM:final}`
takes both lines of a pair together.

### Ideas

- Begin with a `tease` and a title on the left. Few people wait half a minute
  to see what a film is about.
- One title says one thing, in words of someone who has never seen a board.
  Leave out what the picture shows anyway.
- Go close to the solder and the markings once, `zoom` 0.3 on a chip.
- Follow the `tease` with `spec` and mark what the closing card ticks off.
- Leave one interesting net out of a `route` with `skip` and give it a `fly`.
- `explode` before `flip` shows both sides and what is between them.
- Show a fault with a red `light` and `others: 0.4`, then the state that fixes it.
- `parts.lift` with `ease: back` lifts the parts off to show what is below them.
- `body.opacity` 0.15 turns a finished board into an X-ray.

## Code

`script` reads the file and lays the scenes out in time. `film` turns scenes
into copper changes and keyframes, `growth` plans how a connection grows,
`tracks` holds the keyframes. `paint` draws one moment onto the Bevy scene in
`stage`, `overlay`, `titles`, `spec`, `sheet` and `xray` put texts and flat
pictures over it. `props` places bodies for parts without a 3D model.
`score` turns the same scenes into sounds and music, `synth` makes them and
`master` brings them to their loudness.
