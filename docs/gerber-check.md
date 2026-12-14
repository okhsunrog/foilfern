# Independent connectivity check of saved fabrication files

Run the optional [plot checker](../scripts/check-gerber.py) from the
repository root with uv and a release build. It uses Gerbonara to parse
Gerber and Excellon and Shapely/GEOS to reconstruct the copper. Neither
library is a runtime dependency of Foilfern.

```sh
cargo build --locked --release -p foilfern-mcp --bin foilfern-mcp
uv run scripts/check-gerber.py --self-test
uv run scripts/check-gerber.py path/to/project.lpp
uv run scripts/check-gerber.py path/to/project.lpp --board 0 --cam path/to/plots
```

With a saved project the script opens a temporary copy in a new workspace.
Set `--mcp` or `FOILFERN_MCP` for another binary. By default it checks a
fresh export. With `--cam` it reads an existing directory of .gbr and .drl
files for the selected board. Keep one board and one revision per directory.
Use a scratch directory outside the design for `TMPDIR`.

The JSON report includes build identity and SHA-256 per file. Exit 0 means
all checked points and barrels agree. Exit 1 indicates an open, short,
missing contact or barrel discrepancy. Exit 2 indicates unsupported or
invalid input. The self-test plots a connected two-layer control and
introduces a clear-polarity gap, a bridge, an absent annulus and a shifted
hole. All four defects must be detected.

## Scope

- Supports surface pads and round vias with separate plated and unplated
  drill files. Requires board UUID and file function metadata. Refuses
  through-hole pads, slots, ambiguous drills and unsupported plots.
- Uses the saved board's pad centers, nets and expected drill inventory.
  It reconstructs connected copper regions per layer after subtracting the
  drilled holes. Only plated barrels join layers in their declared spans.
  A center inside a plated hole uses its barrel contacts on that face.
  Each unconnected pad site is checked independently. The check never
  reads Foilfern's air-wire count or trusts plotted net labels.
- Center sampling can miss partial land damage or flag a custom pad whose
  nominal center lies outside its copper. The check reports copper with no
  assigned terminal separately. Inspect it even when the named nets pass.
  Mask and paste totals count drill intersections when those plots exist.
- Coordinates use millimeters. The per-axis Excellon rounding allowance is
  0.0005 mm, with a radial bound of 0.000708 mm. Layer images use a
  nanometer grid and polygonal circles. This is a nominal geometry check.
  It does not certify trace sizing, annular ring tolerances, stencil
  suitability, isolation, temperature, EMC or fabrication readiness.
