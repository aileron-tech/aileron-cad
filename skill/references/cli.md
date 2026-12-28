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
Use lines, arcs, circles or planar lightweight and 2D polylines. Explode
blocks first. Annotations and paper space do not contribute edges.

`--extrude MM` runs the generated script with the active `python3` (`python`
on Windows) and CadQuery. Use a positive height in millimetres and closed
contours. Joining uses a 0.001 mm tolerance. The CLI assumes one millimetre
per unit for unitless input and warns on stderr. A failure returns a nonzero
exit code after the batch. The script remains if extrusion fails.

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
