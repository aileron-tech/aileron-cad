# aileron-cad CLI reference

## Synopsis

```
aileron-cad <file-or-dir>... [--out DIR] [--font TTF] [--size PX] [--tiles] [--tile-size N] [--svg] [--no-compare]
aileron-cad <drawing-or-dir>... --cadquery [--layer NAME]... [--extrude MM] [--out DIR]
aileron-cad --mcp | --apify [args...]
aileron-cad --help | -h
```

The `dwg2png` binary alias accepts the exact same arguments and behavior.

Positional arguments are files or directories. Directories are traversed recursively (sorted order) for all 23 supported extensions (case-insensitive):

- 2D CAD / Vector: `.dwg`, `.dxf`, `.svg`
- 3D Mechanical: `.step`, `.stp`
- PCB / Electronics: `.kicad_pcb`, `.kicad_sch`, `.gbr`, `.gtl`, `.gbl`, `.gts`, `.gbs`, `.gto`, `.gbo`, `.gm1`, `.gko`, `.drl`, `.xln`
- 3D Print: `.stl`, `.3mf`, `.obj`, `.gcode`, `.gco`

Format detection checks the leading bytes of each file first (`detect_format`) and falls back to the filename extension (`format_of`).

## CadQuery mode

`--cadquery` selects DWG and DXF model space. This mode skips rendering,
fonts, page files, indexing and the report. Repeat `--layer NAME` to combine
layers, or omit it for all layers. Each named layer must contribute curves.
Use lines, arcs, circles, ellipses, lightweight polylines, Polyline2D
and SPLINE curves. Annotations and paper space do not contribute edges.

Pass embedded blocks as drawn. Each INSERT contributes placed edges. The
exporter applies the base point, rotation, scale, reflection and array spacing
through nested inserts. Layer 0 inherits the containing insert layer. Other
layers keep their names. Select the child layer when a block appears empty.
The script contains the placed geometry of each instance. Editing an edge
changes that instance only. Tilted inserts retain their orientation.
External references require the referenced file.

For splines, edit the poles, knots and weights in `bspline(...)`. Fit-only
curves use interpolation through their points. Legacy spline-fit polylines use
the stored fit vertices and exclude the control frame.
The generated script runs independently of the drawing with CadQuery installed.

For measurement use `visible_edges`, `hidden_edges` and `length_mm(edges)`.
Each sketch edge has its own wire to keep coincident views separate.
Hidden edges include invisible entities, off or frozen layers and HIDDEN
or DASHED linetypes (including 2 and X2 variants). BYLAYER uses the
effective layer and BYBLOCK uses the insert style. A continuous override
on an enabled layer remains visible. This reads drawing styles. It does
not infer occlusion from a camera position.

For 3DSOLID, the script embeds supported binary ACIS records and builds
line, ellipse and spline edges. Mesh edges describe the control mesh.
Length totals count instances and overlapping edges separately. Check
the CLI's skipped entities and the script's ACIS diagnostics. Hatch fills
and zero-length segments do not add length. Report missing geometry
before relying on totals. Use STEP input when a solid volume is required.

`--extrude MM` runs the generated script with the active `python3` (`python`
on Windows) and CadQuery. Use a positive height in millimetres and closed
contours in one plane parallel to XY. Without layer selection the script
excludes hidden edges. Explicit layer selection includes all edges on those
layers. Joining uses a 0.001 mm tolerance. The CLI assumes one millimetre
per unit for unitless input and warns on stderr. A failure returns a nonzero
exit code after the batch. The script remains if extrusion fails.

### Check a model

Run the generated sketch with CadQuery to verify it builds. For a solid,
reopen the STEP and check its height, then inspect `print_3d.watertight` in
the STL index. Substitute the requested height and output directory.

```sh
python3 -I sketch/cadquery/f00.py
python3 -I - <<'PY'
import cadquery as cq
shape = cq.importers.importStep("part/cadquery/f00.step").val()
assert shape.isValid() and shape.Solids() and shape.Volume() > 0
assert abs(shape.BoundingBox().zlen - 5) < 0.001
PY
aileron-cad part/cadquery/f00.stl --size 512 --no-compare --out check
```

For a reproducible check, use these unmodified public files.

| Input | Options | Expected result |
|---|---|---|
| [Shapeoko DW660](https://github.com/shapeoko/shapeoko/blob/bcdde5dd5a7a217cc97dfb74a5968d31b922b7fa/upgrades/dw660_mount/DW660_Mount.dxf) | `--cadquery --extrude 5` | 34 visible edges, 8 hidden edges, 12853.037 cubic mm |
| [C-Beam plate](https://github.com/isankadal/cbeam-gantry-makita-router/blob/27c2551eee44360e6e23c56cb671399e515bdc43/cad/gantry_plate.dxf) | `--cadquery` | 4 lines and 49 circles despite multiline COMMENT records |
| [Gearbox assembly](https://github.com/Harjas21K/Transmission-Gearbox-Assembly/blob/15a4da7f211390f1e7bb1016ef38ce8a54c825e9/Gearbox%20assembly.dwg) | `--cadquery` | 11239 spatial edges including ACIS curves |
| [LibreDWG Dynblocks.dwg](https://github.com/LibreDWG/libredwg/blob/8c2279522dc09e5c419714f4eb095cbe9ed8ba72/test/test-data/2018/Dynblocks.dwg) and [DXF](https://github.com/LibreDWG/libredwg/blob/8c2279522dc09e5c419714f4eb095cbe9ed8ba72/test/test-data/2018/Dynblocks.dxf) | `--cadquery --layer FURNITURE` | 165 edges in each sketch |
| [LibreDWG Spline.dwg](https://github.com/LibreDWG/libredwg/blob/8c2279522dc09e5c419714f4eb095cbe9ed8ba72/test/test-data/2018/Spline.dwg) | `--cadquery` | One open B-spline |
| [OpenSCAD insert-base-point.dxf](https://github.com/openscad/openscad/blob/bf883321d7816efa8de81831e629329fa92c0e39/tests/data/dxf/insert-base-point.dxf) | `--cadquery --extrude 5` | Three solids, 180 cubic mm in total |
| [CadQuery genshi.dxf](https://github.com/CadQuery/cadquery/blob/5d71e5f8fefd399a12443bba4a87f6506992d7a0/tests/testdata/genshi.dxf) | `--cadquery --extrude 5` | One solid from 12 splines and three line segments |
| [CadQuery rational_spline.dxf](https://github.com/CadQuery/cadquery/blob/5d71e5f8fefd399a12443bba4a87f6506992d7a0/tests/testdata/rational_spline.dxf) | `--cadquery --extrude 5` | Self-intersection error, script only |

## Rendering flags

| Flag | Default | Effect |
|------|---------|--------|
| `--out DIR` | `out` | Output directory. Creates `img/`, `json/`, `labels/`, `tiles/`, and `report.html`. |
| `--font TTF` | See env vars below | TrueType font used for CAD labels and generated view annotations. |
| `--size PX` | `3000` | Long-edge pixels of each page PNG, clamped to `512..12000`. |
| `--tiles` | off | Emit `1500` px tile crops under `tiles/fNN-pMM/` with `tiles.json`. |
| `--tile-size N` | `1500` | Tile edge in pixels, clamped to `256..4000`; implies tiling. |
| `--svg` | off | Write one vector SVG (`img/fNN-pMM.svg`) alongside each PNG. |
| `--no-compare` | off | Skip ground-truth sibling PDF rasterization (`pdftoppm`). |
| `--help`, `-h` | - | Print usage text and exit `0`. |
| `--mcp` | - | First argument only: hand off process to companion `dwg-mcp`. |
| `--apify` | - | First argument only: hand off process to companion `dwg-apify`. |

### Environment variables

Font lookup order:

1. `--font TTF`
2. `AILERON_CAD_FONT`
3. `DWG2PNG_FONT`
4. `/System/Library/Fonts/Supplemental/Arial.ttf`

### Library-only metadata indexing

For metadata-only extraction without rasterization from Rust code, call `aileron_cad::index_to_json(path: &Path) -> Result<IndexDoc, String>`.

## Examples

```bash
# Default 3000 px previews, text layer, and structured JSON index
aileron-cad input/ --out out --no-compare

# High-resolution VLM / RAG ingestion with tiles and vector SVGs
aileron-cad input/ --out out --size 6000 --tiles --svg --no-compare

# Single STEP assembly or KiCad board
aileron-cad assembly.stp board.kicad_pcb --out out --svg --no-compare

# Linux / Docker with explicit font
AILERON_CAD_FONT=/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf \
  aileron-cad input/ --out out --tiles --no-compare

# DWG/DXF SVG round-trip check
aileron-cad drawing.dxf --out out --size 2048 --svg --no-compare
aileron-cad out/img/f00-p00.svg --out replay --size 2048 --no-compare
cmp out/img/f00-p00.png replay/img/f00-p00.png
```

## Behavior notes

- **Crash isolation:** each file is parsed and rendered inside `catch_unwind`; a malformed file records an error in the batch report instead of terminating the run.
- **Companion lookup:** `--mcp` (`dwg-mcp`) and `--apify` (`dwg-apify`) search next to the current executable first, then `PATH`. Missing companions print the install URL and exit `127`.
- **Streams:** progress and per-file parse/render timings print to `stderr`; `stdout` is unused.
- **PDF comparison:** without `--no-compare`, a sibling PDF matching the input filename stem is rasterized via `pdftoppm` (page 1) and included in `report.html`.

## Performance baseline (DWG, see project `MEASUREMENTS.md`)

| Input | Flags | Wall | Peak RAM |
|-------|-------|------|----------|
| ~0.7 MB DWG, 3 pages | default (`3000`) | ~1.0 s | ~200 MB |
| ~0.7 MB DWG, 3 pages | `--size 6000 --tiles` | ~1.9 s | ~420 MB |
| ~46 MB DWG, 1 page | `--size 6000 --tiles` | ~27 s | ~2.8 GB |

Memory scales primarily with DWG model size (parser-bound), not output resolution.
