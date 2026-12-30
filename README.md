# Aileron CAD (`aileron-cad`)

Turn DWG and DXF profiles into [editable CadQuery models](#build-a-cadquery-model).
Select layers and extrude them into STEP and STL in one command.

Multi-format engineering file ingestion for AI pipelines (RAG, full-text search, and vision models). `aileron-cad` converts 2D CAD drawings, 3D STEP assemblies, PCB/electronics designs, and 3D-printing files into PNG previews, optional vector SVG pages, readable tile crops, position-referenced text layers, and structured JSON metadata.

A `dwg2png` compatibility binary is built alongside `aileron-cad` and shares the same CLI and library.

| Output | Contents | Use |
|--------|----------|-----|
| `labels/fNN-pMM.json` | Native strings with pixel bounding box (`x,y,w,h`), rotation, layer, and color (no OCR) | Text embeddings, full-text search, grounded citations |
| `json/fNN.json` | Per-file `IndexDoc`: format, layers, blocks, attributes, plus `geometry_3d`, `pcb`, or `print_3d` metadata | Structured filters, BOM/assembly queries, geometry checks |
| `tiles/fNN-pMM/*.png` + `tiles.json` | ~1500 px crops with tile-local labels (when `--tiles` is set) | VLM input, multimodal retrieval |
| `img/fNN-pMM.png` | One PNG per layout or generated engineering view | Previews, page-level context |
| `img/fNN-pMM.svg` | One vector SVG per PNG (when `--svg` is set) | Zoomable inspection, vector export |
| `report.html` | Self-contained HTML report with toggleable SVG text overlay, tile grids, and optional PDF comparison | Visual QA and batch review |

## Supported formats

Format detection inspects the leading file bytes first and falls back to the filename extension. Directory traversal scans recursively for all 23 extensions across 12 formats:

| Family | Format (`IndexDoc.format`) | Extensions | Rendered pages | Structured metadata |
|--------|----------------------------|------------|----------------|---------------------|
| 2D CAD | `dwg` (AutoCAD R13-R2018) | `.dwg` | `Model` (`p00`) + paper-space layouts with viewport projection | Layers, blocks, layouts, title-block attributes, entity histogram |
| 2D CAD | `dxf` (ASCII and binary) | `.dxf` | `Model` (`p00`) + paper-space layouts | Layers, blocks, layouts, attributes, entity histogram |
| 2D Vector | `svg` (UTF-8 SVG) | `.svg` | `Model` (`p00`, offline `resvg`) | Native SVG text labels, entity counts |
| 3D Mechanical | `step` (ISO-10303-21 AP203/AP214/AP242) | `.step`, `.stp` | `Engineering 4-View` (`p00`), `Isometric Assembly` (`p01`) | `geometry_3d`: schema, mm bbox, volume, surface area, faces/tris, product/NAUO assembly tree |
| PCB | `kicad_pcb` (KiCad 6-10) | `.kicad_pcb` | `Top Copper & Assembly` (`p00`), `Bottom Copper & Silkscreen` (`p01`) | `pcb`: board size, thickness, copper layers, nets (numeric and KiCad 10 inline named), footprints, BOM, tracks, vias, pads |
| PCB | `kicad_sch` (KiCad 6-10) | `.kicad_sch` | `Schematic` (`p00`) | `pcb`: sheet title, symbols, wires, nets, sub-sheets, BOM |
| PCB | `gerber` (RS-274X) | `.gbr`, `.gtl`, `.gbl`, `.gts`, `.gbs`, `.gto`, `.gbo`, `.gm1`, `.gko` | `Gerber <layer>` (`p00`) | `pcb`: layer name, board extents, apertures, draws, flashes, regions |
| PCB | `drill` (Excellon NC) | `.drl`, `.xln` | `Drill Map` (`p00`) with color-coded holes and `DRILL TABLE` | `pcb`: span, tool table (`diameter_mm`, `hit_count`), total hits |
| 3D Print | `stl` (binary and ASCII) | `.stl` | `3D Print 4-View` (`p00`), `Isometric Preview` (`p01`) | `print_3d` + `geometry_3d`: bbox, volume, area, watertight/manifold check, >45 deg overhang % |
| 3D Print | `3mf` (ZIP + XML) | `.3mf` | `3D Print 4-View` (`p00`), `Isometric Preview` (`p01`) | `print_3d` + `geometry_3d`: multi-part objects, assembly nodes, transforms, topology, overhang % |
| 3D Print | `obj` (Wavefront OBJ) | `.obj` | `3D Print 4-View` (`p00`), `Isometric Preview` (`p01`) | `print_3d` + `geometry_3d`: n-gon triangulated mesh, topology, overhang % |
| 3D Print | `gcode` (Cura, PrusaSlicer, Slic3r, BambuStudio, OrcaSlicer) | `.gcode`, `.gco` | `G-code Isometric Toolpath` (`p00`), `G-code Top & Side Views` (`p01`) | `print_3d`: slicer, layers (`;LAYER:` and Z-change), layer height, filament mm/g, print time, temps, extrusion/travel moves |

Rendering, indexing and CadQuery script generation run offline in Rust. Only
extrusion requires Python with CadQuery. Native DWG/DXF uses [`acadrust`](https://github.com/hakanaktt/acadrust) (`0.4.0`), rasterization uses [`tiny-skia`](https://github.com/RazrFalcon/tiny-skia), SVG rendering uses `resvg` (`0.45.1`), 3MF uses `zip` and `quick-xml`, and STEP, KiCad, Gerber, Excellon, STL, OBJ, and G-code parsers are implemented directly in Rust.

## Install

Install via Bun (downloads and SHA-256-verifies the prebuilt native binary from [GitHub Releases](https://github.com/aileron-tech/aileron-cad/releases/latest)):

```sh
bun add -g github:aileron-tech/aileron-cad
```

Or download the [latest release](https://github.com/aileron-tech/aileron-cad/releases/latest)
directly for macOS (Apple Silicon or Intel), Linux x86_64 or Windows x86_64.
Check the archive against `SHA256SUMS`, extract it and place `aileron-cad`
(`aileron-cad.exe` on Windows) on PATH. The archive includes the agent
skill under `skill/`. See [CadQuery setup](#build-a-cadquery-model) for extrusion.

To build from source instead (requires Rust stable):

```sh
cargo build --release
# -> target/release/aileron-cad
# -> target/release/dwg2png
```

Run `./target/release/aileron-cad --help` to verify.

## Build a CadQuery model

Export just the profile with the Rust binary, without Python or a font.

```sh
aileron-cad plate.dwg --cadquery --layer Outline --layer Bores --out sketch
```

`sketch/cadquery/f00.py` contains editable CadQuery edges in millimetres.
The script embeds the coordinates and radii, so it works without the drawing.
Import it to get `result`, a CadQuery workplane, or call `build(8)` to extrude
the same profile by 8 mm. To change the solid on disk, edit `HEIGHT_MM`
and run the script with Python.

To produce the script and both 3D files in one command, install
[CadQuery](https://cadquery.readthedocs.io/en/latest/importexport.html)
in a virtual environment. The example uses Python 3.12 and CadQuery 2.6.1.

```sh
python3.12 -m venv .venv
source .venv/bin/activate
python -m pip install cadquery==2.6.1
aileron-cad plate.dxf --cadquery --layer Outline --layer Bores --extrude 5 --out part
```

The command writes `part/cadquery/f00.py`, `f00.step` and `f00.stl`. It runs
`python3` (`python` on Windows) from PATH in isolated mode. The slim Docker
image can generate the script. Run extrusion in an environment with CadQuery.

- Use the layer names from your drawing. Repeat `--layer` to combine layers
  into one profile, including holes. Omit it to use all model-space layers.
  Selection ignores case. Each requested layer must contribute edges.
- Pass the original drawing directly. Nested INSERTs and arrays expand into
  editable edges with their base points, scales, rotations and reflections
  applied. Layer 0 inherits the insert layer. Named child layers keep their
  names. Each instance can be edited independently.
- A sketch keeps the original Z coordinates and tilted block placements.
  Run `python3 -I sketch/cadquery/f00.py` to measure the visible and hidden
  edges separately. Only extrusion needs a closed profile in one XY plane.
  By default it uses visible edges. Explicit layer selection includes hidden
  edges on the requested layers.
- Lines, circles, arcs, ellipses, polylines and splines are editable.
  B-splines retain their poles, knots and weights. Fit-only curves use
  interpolation. Supported 3DSOLID records contribute wireframe edges.
  Paper space and annotations are excluded. Check the diagnostics for
  skipped geometry. External references require their source drawing.
  See the [public examples](skill/references/cli.md#check-a-model).
- Lengths use [drawing units](https://help.autodesk.com/view/ARCHDESK/2027/ENU/?guid=GUID-A58A87BB-482B-4042-A00A-EEF55A2B4FD8)
  (`$INSUNITS` codes 1 through 14). Unitless drawings use 1 mm per unit with
  a warning. Extrusion uses a positive height in mm along +Z. Endpoints
  join within 0.001 mm. Open wires can be edited but cannot be extruded.
- Directory input selects DWG and DXF files recursively. Each file gets a
  numbered stem. Use a fresh output directory to keep previous edits.
  The command continues after a failed file and returns a nonzero exit code.
  If extrusion fails, the script remains available for editing.

## Usage

```sh
# Render and index a file or directory tree
aileron-cad <file-or-dir>... [--out DIR] [--font TTF] [--size PX] [--tiles] [--tile-size N] [--svg] [--no-compare]

# High-resolution ingestion with readable tiles and vector SVG
aileron-cad input/ --out out --size 6000 --tiles --svg --no-compare

# Compatibility alias (identical behavior)
dwg2png drawings/ --out out --size 6000 --tiles --no-compare

# Companion servers (must be the first argument)
aileron-cad --mcp [args...]
aileron-cad --apify [args...]
```

### CLI flags

| Flag | Default | Effect |
|------|---------|--------|
| `--out DIR` | `out` | Output root (`img/`, `json/`, `labels/`, `tiles/`, `report.html`). |
| `--cadquery` | off | Write a DWG/DXF model script in `cadquery/` and skip rendering and indexing. |
| `--layer NAME` | all | Select a profile layer in CadQuery mode. Repeat to combine layers. |
| `--extrude MM` | off | Build STEP and STL alongside the CadQuery script. |
| `--font TTF` | `AILERON_CAD_FONT`, then `DWG2PNG_FONT`, then `/System/Library/Fonts/Supplemental/Arial.ttf` | TrueType font used for CAD text and engineering view annotations. |
| `--size PX` | `3000` | Long-edge pixels per page PNG, clamped to `512..12000`. |
| `--tiles` | off | Emit `1500` px tile crops under `tiles/fNN-pMM/` with `tiles.json`. |
| `--tile-size N` | `1500` | Tile edge in pixels, clamped to `256..4000`; implies tiling. |
| `--svg` | off | Write one vector SVG (`img/fNN-pMM.svg`) beside each PNG. For DWG/DXF/SVG, PNG and tiles render from the exported SVG geometry. |
| `--no-compare` | off | Skip ground-truth sibling PDF rasterization via `pdftoppm`. |
| `--help`, `-h` | - | Print CLI usage and exit 0. |
| `--mcp` | - | Hand off process execution to companion `dwg-mcp` (first arg only). |
| `--apify` | - | Hand off process execution to companion `dwg-apify` (first arg only). |

Metadata-only indexing without rasterization is exposed in the Rust library API as `aileron_cad::index_to_json(path: &Path) -> Result<IndexDoc, String>`.

### Outputs under `--out`

- `img/fNN-pMM.png`: one PNG per page (`fNN` = zero-padded file index, `pMM` = zero-padded page index).
- `img/fNN-pMM.svg`: one vector SVG per page when `--svg` is enabled.
- `labels/fNN-pMM.json`: position-referenced text layer (`text`, pixel `x,y,w,h`, clockwise screen `rot`, `color`, `layer`).
- `tiles/fNN-pMM/rRcC.png` + `tiles.json`: tile crops with tile-local labels when `--tiles` or `--tile-size` is enabled.
- `json/fNN.json`: per-file `IndexDoc` JSON.
- `report.html`: self-contained HTML report with thumbnails, toggleable inline-SVG text overlay, tile grids, and optional sibling PDF comparisons.

### Reproducing PNG pixels from exported SVG

For DWG and DXF files exported with `--svg`, re-rendering the SVG at the same `--size` produces matching pixels:

```sh
aileron-cad drawing.dxf --out out --size 2048 --svg --no-compare
aileron-cad out/img/f00-p00.svg --out replay --size 2048 --no-compare
cmp out/img/f00-p00.png replay/img/f00-p00.png
```

SVG input is rendered offline; references to external resources are ignored.

## Use in AI pipelines (RAG, search, VLM)

```
CAD / STEP / PCB / 3D Print
  -> [aileron-cad]
       -> labels/*.json   (exact text + pixel bbox + page + layer)
       -> json/*.json     (IndexDoc: layers, attributes, geometry_3d, pcb, print_3d)
       -> tiles/*.png     (~1500 px crops + tiles.json for VLM input)
       -> img/*.png       (full-page previews; sibling .svg with --svg)
```

Two grounded retrieval channels:

1. **Text and structured metadata (no OCR).** `labels/*.json` stores every native string with pixel `x,y,w,h`, `page`, `layer`, and `color`. Cluster labels by layer and spatial proximity (`skill/scripts/labels_to_chunks.py`) and attach `{file, page, layer, bbox}` metadata for citations. Pair with `json/*.json` fields (CAD title-block attributes, STEP product/NAUO hierarchy and dimensions, PCB BOM and netlist, drill tool tables, 3D-print volume, watertightness, overhang %, and slicer parameters).
2. **Visual tiles for VLMs.** Fine CAD labels and PCB silkscreen text become sub-pixel in full-sheet previews and are further downscaled by VLMs. `--tiles` produces ~1500 px crops where text is legible; each tile entry in `tiles.json` lists the exact labels inside that crop.

## Run in Docker

The `Dockerfile` builds a Debian bookworm-slim image containing the stripped `aileron-cad` binary, a `dwg2png` symlink at `/usr/local/bin/dwg2png`, and `DejaVuSans.ttf` configured via both `AILERON_CAD_FONT` and `DWG2PNG_FONT`.

```sh
docker build -t aileron-cad:latest .

# Convert a mounted directory
docker run --rm -v "$PWD/input:/work/input:ro" -v "$PWD/output:/work/output" \
  aileron-cad:latest /work/input --out /work/output --size 6000 --tiles --no-compare

# Compatibility entrypoint override
docker run --rm --entrypoint dwg2png aileron-cad:latest --help
```

Or with Docker Compose (mounts `./input` and `./output`):

```sh
mkdir -p input output && cp *.dwg *.step *.kicad_pcb *.stl input/
docker compose run --rm aileron-cad
```

Override the font with `--font`, `-e AILERON_CAD_FONT=...`, or a bind-mounted TTF file.

## Companion servers

The MCP server and Apify Actor are separate binaries depending on this crate as a library:

| Command | Runs | Repository |
|---------|------|------------|
| `aileron-cad --mcp` | `dwg-mcp`, MCP server over stdio | [aileron-tech/dwg-mcp](https://github.com/aileron-tech/dwg-mcp) |
| `aileron-cad --apify` | `dwg-apify`, Apify Actor | [aileron-tech/dwg-apify](https://github.com/aileron-tech/dwg-apify) |

Lookup checks next to the executable first, then `PATH`. If missing, `aileron-cad` prints the install URL and exits `127`.

## Agent skill

The repository includes an agent skill under [`skill/`](skill/) (`skill/SKILL.md`, CLI and output schema references, RAG patterns, and `scripts/labels_to_chunks.py`).

## Architecture

```
format_of (content-first detection)
  -> DWG/DXF: parse (acadrust) -> tessellate/pages -> render (tiny-skia) + metadata
  -> DWG/DXF with --cadquery: parse (acadrust) -> model edges -> Python script -> optional STEP + STL
  -> SVG:     resvg/usvg -> render + metadata
  -> STEP:    step.rs (ISO-10303-21 B-Rep + assembly) -> geom3d -> write_raster_page + Geometry3dMeta
  -> PCB:     pcb.rs (KiCad PCB/Sch, Gerber, Excellon) -> tiny-skia/SVG -> write_raster_page + PcbMeta
  -> 3DPrint: print3d.rs (STL, 3MF, OBJ, G-code) -> geom3d -> write_raster_page + Print3dMeta
report.rs writes report.html.
```

| Module | Responsibility |
|--------|----------------|
| `lib.rs` | Format enum (`CadFormat`), content-first `detect_format`, crash-isolated dispatch (`catch_unwind`), `write_raster_page`, `index_to_json` |
| `cli.rs` | Argument parsing, directory recursion, companion dispatch, batch orchestration |
| `cli/cadquery.rs`, `cli/cadquery/`, `cli/cadquery_model.py` | Resolve block placements, select model-space curves, generate the script and optionally run CadQuery. |
| `plugin.rs` | Companion binary resolution and process handoff (`--mcp`, `--apify`) |
| `model.rs` | Pure 2D domain types (`P`, `Aff`, `Rgb`, `Prim`, `Bounds`, `Page`, `Overlay`) |
| `color.rs` | AutoCAD ACI / ByLayer / ByBlock to RGB mapping |
| `tessellate.rs` | DWG/DXF entity tessellation, arc/bulge sampling, recursive INSERT expansion |
| `text.rs` | `ab_glyph` TrueType glyph outlines, MTEXT code stripping, `%%` control code decoding |
| `pages.rs` | Layout enumeration, Model framing, paper-space viewport projection |
| `render.rs` | 2D world-to-screen rasterizer, color-batched stroke/fill, viewport clip masks, tiling |
| `svg.rs` | Offline SVG parsing/rendering (`resvg`) and vector SVG serialization |
| `geom3d.rs` | Shared 3D mesh types (`Vec3`, `BBox3`, `TriMesh`), topology/overhang checks, orthographic/isometric projection, Z-buffered rasterizer, 4-view/single-view sheet layout, 3D SVG export |
| `step.rs` | Pure-Rust ISO-10303-21 STEP lexer/parser, B-Rep curve/surface tessellation (planes, cylinders, cones, spheres, tori, rational NURBS), assembly tree and `AXIS2_PLACEMENT_3D` transforms |
| `pcb.rs` | Pure-Rust KiCad 6-10 PCB/Schematic S-expression parser, Gerber RS-274X parser, Excellon drill parser, layered raster/SVG renderers |
| `print3d.rs` | Pure-Rust binary/ASCII STL, 3MF (ZIP/XML), Wavefront OBJ, and slicer G-code parsers, topology/overhang analysis, toolpath and mesh renderers |
| `metadata.rs` | `IndexDoc` and domain structs (`Geometry3dMeta`, `PcbMeta`, `Print3dMeta`) |
| `report.rs` | Self-contained HTML report generator |

`acadrust` is imported only in `lib.rs`, `pages.rs`, `tessellate.rs`, and `metadata.rs`.

## Verification on real engineering files

### Open-source multi-format corpus (v0.2.0)

Verified against curated open-source fixtures across STEP, PCB, and 3D-printing formats (all unit and integration tests pass with zero warnings):

- **STEP (3 fixtures; 6 unit + 4 integration tests):**
  - `as1-oc-214.stp` (AP214 assembly): `200.00 x 150.00 x 84.00 mm`, 9 products, 13 NAUOs, 5 solids, 53 faces (25 planar + 28 complex rational B-spline), 6,644 triangles, `837.09 cm3`.
  - `featuretype.step` (AP214, inches normalized to mm): `127.00 x 63.50 x 34.93 mm`, 96 faces, 2,701 triangles, `190.60 cm3`, manifold.
  - `flange-68095k348.step` (AP203, inches normalized to mm): `152.40 x 152.40 x 25.40 mm`, 28 faces (planar, cylindrical, toroidal, conical), 1,904 triangles, `260.16 cm3`, manifold.
- **PCB & Electronics (10 fixtures; 7 unit + 5 integration tests):**
  - `complex_hierarchy_k8.kicad_pcb` (KiCad 8): `100.69 x 80.03 mm`, 68 footprints, 24 BOM groups, 52 nets, 365 tracks, 165 pads.
  - `pic_programmer.kicad_pcb` (KiCad 10): `160.02 x 99.06 mm`, 63 footprints, 38 BOM groups, 111 inline named nets, 370 tracks, 6 vias, 247 pads.
  - `complex_hierarchy_k8.kicad_sch` (27 symbols, 44 wires, 2 sub-sheets) and `pic_programmer.kicad_sch` (105 symbols, 131 wires, 1 sub-sheet).
  - 5 Gerber RS-274X layers (KiCad multi-line up to 15,710 draws + Protel unwrapped single-line `.gtl`/`.gko`) and `clockblock.drl` (Excellon `INCH,TZ`, 206 hits across 5 tools).
- **3D Printing (9 fixtures; 5 unit + 10 integration tests):**
  - 4 STL files (binary including `solid`-prefixed header `plate-holes-binary.stl` with 1,252 tris; ASCII including non-watertight `sphere-with-hole-ascii.stl` detecting `watertight=false`, `manifold=true`).
  - 2 3MF files (`cube_gears.3mf`: 17 objects, 25,692 tris, `112.37 cm3`; `torus.3mf`: 2,200 tris, watertight).
  - `fandisk.obj` (5,750 tris, 2,877 vertices, watertight).
  - 2 G-code files (`puzzle_all_cura.gcode`: Cura 2.3.1, 119 `;LAYER:` layers, 19,604 extrusion moves, `3206.5 mm` filament; `benchy_slic3r_prusa.gcode`: Slic3r 1.33.3-prusa3d, 240 Z-change layers without `;LAYER:` markers, 45,504 extrusion moves, `4913.4 mm` filament).

### DWG/DXF corpus and resource profile

Measured in-container on 11 real DWG 2018 (AC1032) files (0.4-46 MB; full numbers in [`MEASUREMENTS.md`](MEASUREMENTS.md)):

- 11/11 parsed, 23 pages rendered, 0 crashes (corrupt header degraded via failsafe).
- Typical DWG (<= 1 MB, 3 pages): ~1-2 s, 200-450 MB RAM.
- Large DWG (46 MB, 1 page): ~27 s, ~2.8 GB RAM (parse-bound).
- Recommended container memory limit: 1 GB for typical files, 4 GB when ~50 MB DWG files are possible.

## Known limitations

- **DWG/DXF:** Hatch fills, Dimension geometry (text is still indexed), Leader/MultiLeader geometry, MLine, raster images, and 3D solids are counted in metadata but not drawn. Preview rendering uses fit points or control polygons for splines. Lineweights render as ~1 px hairlines. Per-viewport UCS and layer freeze are not applied. SHX fonts are substituted with the configured TrueType font.
- **STEP:** Tessellates planar, cylindrical, conical, spherical, toroidal, and B-spline/NURBS faces; exotic procedural surfaces degrade cleanly without crashing.
- **G-code SVG:** Large toolpath exports downsample SVG segments (capped at 40,000 segments) so exported SVG files stay compact while PNG rasters draw all moves.

## License

Aileron CAD is dual-licensed by Aileron Technologies SAS (Aix-en-Provence, France):

- **Open Source (`AGPL-3.0-only`)**: Licensed under the GNU Affero General Public License v3.0 only. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
- **Commercial License**: Required for proprietary embedding, closed-source distribution, or modified network deployments without AGPL-3.0 Section 13 source disclosure. See [COMMERCIAL_LICENSE.md](COMMERCIAL_LICENSE.md).
- **Contributions**: External contributions require accepting the Contributor License Agreement in [CLA.md](CLA.md).
