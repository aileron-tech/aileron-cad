---
name: aileron-cad
description: Build editable CadQuery models directly from DWG or DXF layers, blocks and splines. Measure spatial sketches and hidden lines. Extrude closed profiles to STEP and STL. Render and index drawings, STEP assemblies, KiCad, Gerber, Excellon, STL, 3MF, OBJ and G-code.
---

# aileron-cad

`aileron-cad` (also shipped with a `dwg2png` compatibility alias) ingests 12 engineering file formats offline on CPU:

- **2D CAD & Vector:** DWG (R13-R2018), DXF (ASCII and binary), SVG
- **3D Mechanical CAD:** STEP (`.step`, `.stp`, ISO-10303-21 AP203/AP214/AP242)
- **PCB & Electronics:** KiCad PCB (`.kicad_pcb`), KiCad Schematic (`.kicad_sch`), Gerber RS-274X (`.gbr`, `.gtl`, `.gbl`, `.gts`, `.gbs`, `.gto`, `.gbo`, `.gm1`, `.gko`), Excellon Drill (`.drl`, `.xln`)
- **3D Printing:** STL (binary and ASCII), 3MF (`.3mf`), Wavefront OBJ (`.obj`), slicer G-code (`.gcode`, `.gco`)

By default the CLI writes page PNGs, optional vector SVGs (`--svg`), optional tiles (`--tiles`), text layers (`labels/*.json`), metadata (`json/*.json`) and an HTML report.

## Editable CAD models

Pass the original DWG or DXF to `--cadquery`. It reads nested block inserts
and splines directly. Select drawing layers with repeated `--layer` flags.
Use the insert's layer for block geometry on layer 0. Keep named child
layers separate. Export the sketch alone unless the user requests a solid
and supplies a height in mm.

```sh
aileron-cad drawing.dwg --cadquery --layer Outline --layer Bores --out sketch
aileron-cad plate.dxf --cadquery --extrude 5 --out part
```

For a mixed drawing, first run the sketch on all layers. Execute the
generated script with CadQuery and report the visible and hidden edge
counts and lengths, units and any skipped geometry. A 3DSOLID wireframe
supports length measurements only. Use a closed XY profile for extrusion.
Hidden edges stay in the sketch. By default extrusion excludes them.
Specify layers only when their hidden edges should also participate.

Use a fresh output directory. Check the exit status and `cadquery/f00.py`.
With `--extrude`, verify both `f00.step` and `f00.stl`. Report unit assumptions,
open wires or intersections. The script remains editable after an extrusion
failure. See [profile selection and verification](references/cli.md#cadquery-mode).

## Get the tool

Prefer the Docker image (self-contained, bundles DejaVu Sans with Latin and Cyrillic coverage) or build from source:

```bash
# A) Docker (exposes both aileron-cad and dwg2png)
docker build -t aileron-cad:latest .

# B) From source (builds both target/release/aileron-cad and target/release/dwg2png)
cargo build --release
```

Rendering requires a TrueType font. The CLI checks `--font TTF`, `AILERON_CAD_FONT`, `DWG2PNG_FONT`, then `/System/Library/Fonts/Supplemental/Arial.ttf`. The Docker image includes DejaVu Sans.

## Run it

```bash
# Directory or mixed files -> high-res pages, tiles, vector SVGs, text layer, JSON index
aileron-cad input/ --out out --size 6000 --tiles --svg --no-compare

# Docker equivalent
docker run --rm -v "$PWD/input:/work/input:ro" -v "$PWD/out:/work/out" \
  aileron-cad:latest /work/input --out /work/out --size 6000 --tiles --no-compare

# Companion servers (must be the first argument)
aileron-cad --mcp
aileron-cad --apify
```

Inputs may be files or directories. Directories are traversed recursively for all 23 supported extensions; format detection inspects file content first and falls back to extension.

Key flags (full reference in [references/cli.md](references/cli.md)):

- `--out DIR`: output root (default `out`)
- `--size PX`: long-edge pixels per page (default `3000`, clamped `512..12000`)
- `--tiles`: emit `1500` px readable crops (`--tile-size N` overrides, clamped `256..4000`)
- `--svg`: emit one vector SVG per page alongside each PNG
- `--font TTF`: TrueType font path (overrides `AILERON_CAD_FONT` / `DWG2PNG_FONT`)
- `--no-compare`: skip ground-truth sibling PDF rasterization (avoids `pdftoppm`)

## Output layout (`--out`)

```
out/
  img/fNN-pMM.png          page PNG previews
  img/fNN-pMM.svg          vector SVG pages (when --svg is set)
  tiles/fNN-pMM/rRcC.png   readable tile crops (when --tiles or --tile-size is set)
  tiles/fNN-pMM/tiles.json tile manifest with tile-local labels
  labels/fNN-pMM.json      native text layer: exact strings + pixel x,y,w,h + layer + color
  json/fNN.json            per-file IndexDoc (common fields + geometry_3d / pcb / print_3d)
  report.html              self-contained HTML report with toggleable SVG text overlay
```

`fNN` is the zero-padded file index; `pMM` is the zero-padded page index. Schemas: [references/outputs.md](references/outputs.md).

## Pages generated per format

- **DWG / DXF:** `p00` = `Model`, followed by paper-space layouts with viewport projection.
- **SVG:** `p00` = `Model`.
- **STEP:** `p00` = `Engineering 4-View`, `p01` = `Isometric Assembly`.
- **KiCad PCB:** `p00` = `Top Copper & Assembly`, `p01` = `Bottom Copper & Silkscreen`.
- **KiCad Schematic:** `p00` = `Schematic`.
- **Gerber RS-274X:** `p00` = `Gerber <layer>`.
- **Excellon Drill:** `p00` = `Drill Map` (with color-coded hits and `DRILL TABLE` labels).
- **STL / 3MF / OBJ:** `p00` = `3D Print 4-View`, `p01` = `Isometric Preview`.
- **G-code:** `p00` = `G-code Isometric Toolpath`, `p01` = `G-code Top & Side Views`.

## Reading every label (VLM and search)

Fine CAD text and PCB silkscreen labels are sub-pixel in full-sheet previews and are further downscaled by VLMs. Combine two channels:

1. **Text layer (`labels/*.json`) and metadata (`json/*.json`):** strings come directly from source files (CAD text/attributes, STEP part/dimension annotations, PCB reference designators/net labels/drill tables, 3D-print summary labels) without OCR, anchored to exact pixel boxes.
2. **Tiles (`--tiles`):** ~1500 px crops where small labels are visually legible, paired with per-tile label lists in `tiles.json`.

## RAG / VLM pipeline helper

```bash
python3 scripts/labels_to_chunks.py out/labels --out chunks.jsonl
```

Clusters labels per page and layer by spatial proximity into JSONL records with `{file, page, layer, bbox, n_labels}` metadata. Patterns: [references/rag.md](references/rag.md).

## Resource notes

- Pure Rust, no GPU, no C libraries, crash-isolated per file (`catch_unwind`).
- Typical DWG (<= 1 MB, 3 pages): ~1-2 s, 200-450 MB RAM. Large 40-50 MB DWG: ~25-30 s, ~2.8 GB RAM (parse-bound).
- Memory scales with input file size (especially large DWGs), not render resolution. Scale horizontally by processing files in parallel workers.
