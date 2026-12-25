<p align="center">
  <img src="docs/assets/foilfern.svg" width="96" height="96" alt="Foilfern logo" />
</p>

<h1 align="center">Foilfern</h1>

<p align="center">
  <strong>PCB design for AI agents. Open source, written in Rust, compatible with LibrePCB.</strong><br />
  Give an agent a brief. It picks the parts, reads the datasheets, draws the schematic,
  places and routes the board, and exports the files for manufacturing.
</p>

<p align="center">
  <a href="#how-it-works">How it works</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#state-of-the-project">State of the project</a> ·
  <a href="docs/status.md">Changes</a>
</p>

<p align="center">
  <a href="https://github.com/okhsunrog/foilfern/actions/workflows/ci.yml"><img
     src="https://github.com/okhsunrog/foilfern/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
</p>

<p align="center">
  <img src="docs/assets/tendril.webp" width="960"
       alt="Parts drop onto a small board, copper traces grow between them, the ground pour flows in, and the finished green board turns" />
</p>

<p align="center"><sub>
  An agent designed this USB-to-I²C adapter from a half-page brief: 27 parts on two layers,
  48 minutes, 451 tool calls. Nobody edited the project by hand. A person pointed out one
  badly routed supply trace, and the agent fixed it.
</sub></p>

## How it works

Foilfern is an [MCP](https://modelcontextprotocol.io/) server with 123 tools. The
same tools run from the command line, so any agent with a shell can use them.

1. **Parts.** The agent searches libraries and suppliers and downloads the
   datasheets. It checks pinouts and land patterns against their pages.
2. **Schematic.** The agent says what connects to what. Foilfern draws the page.
3. **Placement.** The agent decides where parts go and why. Foilfern checks
   clearances, courtyards and legends, and names the parts that collide.
4. **Routing.** The agent says what matters, for example that USB goes first and
   the bottom layer should stay ground. The built-in router tries several
   strategies and returns candidates to compare. The board stays as it is until
   the agent applies one, and a single undo takes it back.
5. **Checks.** Electrical and design rules, and what the rules cannot see: return
   paths, 3D models beside their pads, chips without a marking.
6. **Files.** Gerber, drill, BOM, pick and place, STEP, PDF, and an ordinary
   LibrePCB project that you can open and change.

![Schematic of the adapter in titled blocks: USB-C input with ESD protection, regulator, microcontroller, buttons, I2C and SWD connectors](docs/assets/tendril-schematic.png)

### Answers an agent can act on

A tool that only says "routing failed" makes an agent guess. On this board every
rule check passed, yet the 5 V trace cut the ground below the USB lines:

| Before | After |
| --- | --- |
| ![The orange 5 V trace runs below the green USB lines and opens the ground layer](docs/assets/usb-ground-before.png) | ![The 5 V trace goes around the USB lines and the ground below them is closed](docs/assets/usb-ground-after.png) |
| 55 % of USB D+ has ground below it | 100 % |

Foilfern moved the trace out of the way and answered:

> USB_DP has GND under 91% of its length, before 55%; moved VBUS: 28.4 mm of trace
> instead of 24.9 mm, no more vias; VBUS still opens 1.17 mm below USB_DP near
> (11.5, 11.7)

The agent learns what got better, what is still in the way, and where. For the rest
it looked into the datasheet of the ESD chip, found that the chip joins its line
pins inside, and led the supply out below it.

## Quick start

Download the tool server for Linux on x86_64 (glibc 2.35 or newer):

```sh
curl -LO https://github.com/okhsunrog/foilfern/releases/download/v0.2.1/foilfern-0.2.1-linux-x86_64.tar.gz
tar xf foilfern-0.2.1-linux-x86_64.tar.gz
install -D foilfern-0.2.1-linux-x86_64/bin/foilfern-mcp ~/.local/bin/foilfern-mcp
```

The archive also has the desktop editor and the command line tool, and there is an
AppImage of all three. [Downloads in detail](docs/releases.md)

Or build it, on NixOS for example:

```sh
git clone https://github.com/okhsunrog/foilfern
cd foilfern
nix develop
cargo install --locked --path crates/foilfern-mcp
```

Without Nix, [`scripts/cloud-setup.sh`](scripts/cloud-setup.sh) prepares Debian or
Ubuntu for the build. It needs an upstream LibrePCB checkout for its stroke font,
and both ways provide it.

Then connect your agent:

```sh
# Claude Code
claude mcp add --transport stdio foilfern -- foilfern-mcp --workspace "$HOME/LibrePCB-Workspace"

# Codex
codex mcp add foilfern -- foilfern-mcp --workspace "$HOME/LibrePCB-Workspace"
```

Other clients need a stdio server with the command `foilfern-mcp`, the argument
`--workspace` and an absolute path. Foilfern creates the workspace if it does not
exist.

Try the brief of the board above:

> Design a two-layer USB-to-I2C adapter, no larger than 45 × 30 mm: USB-C with ESD
> protection, a 3.3 V regulator, a microcontroller with hardware USB, SWD, reset and
> user buttons, two LEDs and a Qwiic connector. Schematic, parts, placement and
> routing are your decisions. ERC and DRC have to be clean. Export the files for
> manufacturing.

To let the agent read datasheets with tables and drawings, install
[`mistral_ocr`](https://github.com/okhsunrog/mistral_ocr) and set `MISTRAL_API_KEY`;
recognized pages are paid. With Poppler alone it gets the text layer.
`foilfern-mcp call server_info '{}'` shows what your machine has.

### Without MCP

```sh
foilfern-mcp tools                 # all tools with their schemas
foilfern-mcp guide board           # the workflow an agent follows, also: schematic
foilfern-mcp --project board.lpp call drc_run '{}'
foilfern-mcp --project board.lpp batch calls.json --save
```

Calls of a batch share a session and can refer to earlier results.
[Local calls in detail](docs/mcp-design.md#local-calls-without-an-mcp-client)

### Desktop editor

```sh
cargo run --locked --release -p foilfern-app -- --project board.lpp --mcp
```

With `--mcp` you can watch an agent work in the open project at
`http://127.0.0.1:8766/mcp` and undo what it does. `--tab board3d` opens the
[3D view](crates/foilfern-render3d/README.md).

## State of the project

- **Works well:** simple boards with two or four layers, from the brief to the files.
- **Needs you:** review every board before you order it. Clean checks do not prove
  that a circuit works.
- **Still rough:** the desktop editor. It opens, edits and shows projects, but the
  tools for agents come first.
- **Hard for it:** dense boards. [Routing experiments and their limits](docs/mcp-routing-reliability.md)

Work log and evidence are in [the status page](docs/status.md), plans in
[the roadmap](docs/roadmap.md).

## LibrePCB

Foilfern began in September 2026 as a rewrite of
[LibrePCB](https://github.com/LibrePCB/LibrePCB) in Rust. Both open each other's
projects and libraries. More than 2,000 tests cover it, many of them against files
and the command line tool of LibrePCB.
[Differences and gaps](COMPAT.md)

## The animation

It comes from [a small tool in this repository](spikes/film/README.md): Bevy renders
the saved states of a project and works out which traces and parts appeared, moved or
went. It makes whole films as well, with music and sounds computed from the board.

## Contributing

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`LIBREPCB_UPSTREAM_DIR` points to the LibrePCB checkout, `../LibrePCB` by default.
Set `LIBREPCB_CLI` to its command line tool to run the comparisons as well.
[Porting guide](docs/porting-guide.md) ·
[Project model](docs/project-model-design.md) ·
[Routing](docs/routing-service-design.md) ·
[MCP server](docs/mcp-design.md)

## License

GNU General Public License v3.0 or later, see [LICENSE.txt](LICENSE.txt). The
original design, the file formats and the reference implementation are the work of
the LibrePCB developers.
