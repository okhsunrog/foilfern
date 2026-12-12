# Full remote schematic trials: GPT-6.2 Sol and GPT-6.3 Astra (API 67)

## Scope

Both models repeat the full skateboard-remote schematic stage of the
[recorded GPT-6.2 Sol trial](../esk8-remote-sol62/README.md) with the API 67
binary: pin anchors, explainable previews, artwork-aware review, DNP fields and
the off-grid warning. The task text is the recorded one plus one sentence:

> Before placing IC support circuitry by explicit coordinates, try
> design_preview anchors on at least one support group (for example the
> nRF52840 DEC decoupling) and use them where they work. Report in
> design-notes.md where anchors, blocks or automatic wire groups did not fit
> and why.

The two prompts are byte-identical apart from their trial root.

## Isolation and measurements

- Reasoning effort medium, 30-minute deadline, 120 turns, Codex CLI 0.177.3
  `exec --json` (the recorded run used 0.169.0).
- Binary: clean Cargo release build of `73ee426`, API 67, SHA-256
  `34ffa0d56fa0e3e089dc7c968ceeecebf22fb4a9011591f75f6d5626e3d01e70`.
- Sources, earlier trials and client memory are hidden by bubblewrap
  (`run-codex.py`); CPU cores 0 and 1, nice 10; runs sequential.
- Workspace: the earlier trial snapshot was lost to temporary-storage cleanup.
  Its surviving directory skeleton matched the owner's `~/LibrePCB-Workspace`
  element for element, with no library file changed since the snapshot date,
  so the snapshot was rebuilt from those library files. `prepare.py` rebuilds
  the library index for both runs.

| Model | Seconds | Uncached input | Cache read | Output (reasoning) |
| --- | ---: | ---: | ---: | ---: |
| GPT-6.2 Sol | 1334.7 | 242,653 | 12,674,304 | 55,696 (19,638) |
| GPT-6.3 Astra | 1064.3 | 169,624 | 11,646,592 | 28,527 (4,708) |

Feedback turns: Sol 16.2 s, 1,027 uncached + 231,168 cached input, 470 output;
Astra 27.4 s, 881 + 184,448, 442.

## Results

Both saved three pages with zero annotation overlaps and layout defects, no
unwired assigned pins, and zero structural ERC findings (`partial`: imported
pins lack electrical roles). Independent read-back
(`layout-metrics.json` in each directory):

| Model | Page | Symbols | Wire mm | Bends | Labels | Split nets | Off-grid anchors |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Sol | Main | 29 | 1078.2 | 21 | 24 | 3 | 0 |
| Sol | Controls | 26 | 1069.3 | 16 | 15 | 2 | 0 |
| Sol | Power | 61 | 2263.1 | 29 | 68 | 25 | 0 |
| Astra | Main | 19 | 1018.5 | 16 | 43 | 4 | 51 |
| Astra | Power | 41 | 2541.3 | 55 | 54 | 7 | 195 |
| Astra | Controls | 22 | 650.2 | 14 | 21 | 2 | 64 |

Sol has no off-grid anchors because it changed the page grid to 1.27 mm, which
the imported half-grid symbols satisfy. Sol has 116 components (80 excluding
supply symbols); Astra 82, all physical parts.

### Use of automatic composition

- **Sol:** the final document anchors C1 at DEC1. A capacitor-only VSYS `block`
  preview with automatic wires passed. Across its saved document files
  (including repeated versions of the same document), 150 of 152 wire groups
  use explicit paths and 115 of 124 component entries have explicit positions. Its notes: DEC4/DEC6,
  the clock and RF match "required branching and fixed geometry"; explicit
  paths kept bank labels aligned and avoided crossings.
- **Astra:** anchors placed C5 (DEC1), C9 (DEC5) and C12 (a VDD pin); the
  C15 anchor at DEC4 failed because adjacent ground wiring blocked it. Explicit
  paths were used for DEC4/DEC6 and feedback; automatic groups worked for the
  keys and trigger wiper, where explicit branches later removed jogs.

Both models now try the anchors when asked, and they work for single
pin-to-part connections. Shared decoupling (DEC4/DEC6), multi-part branches
and dense PMIC output networks still fall back to coordinates.

### Observations for review (not a full electrical check)

- Sol leaves DEC3 marked unconnected; the recorded Sol run and Astra place
  100 pF there.
- Sol adds an external TLV75533 LDO enabled by DCDC1 and draws all five AXP2101
  buck networks with inductors and capacitors although they feed no load.
- Astra fits the 820 pF DEC5 capacitor without the DNP note the recorded Sol
  run gave for later silicon.
- Astra substituted generic 1210 inductors after an EasyEDA import failure.

## Feedback themes

From `feedback-answer.md` in each directory, as reported by the models:

- Error messages should name the offending schema field (`add_nets` type) and
  import primitive (`#880000` parsed as a coordinate, `RECT`).
- Anchors need alternative orientations and shared-decoupling support.
- Explicit-path errors group crossings, touches and overlaps; separate them.
- Preview images need named roles (Sol first decoded the blank "before" image)
  and suggested crops per finding.
- Clean metrics can accompany awkward spacing or long wires; renders remain
  necessary.
- Persistent CLI sessions would remove repeated initialization and batching.
