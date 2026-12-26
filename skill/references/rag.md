# Using aileron-cad output in RAG and VLM pipelines

`aileron-cad` turns CAD, STEP, PCB, and 3D-print files into grounded text, structured JSON metadata, and readable image artifacts offline.

## Pipeline

```
DWG / DXF / SVG / STEP / KiCad / Gerber / Drill / STL / 3MF / OBJ / G-code
  -> [aileron-cad]
       -> labels/*.json   (exact text + pixel bbox + page + layer)
       -> json/*.json     (IndexDoc: attributes, geometry_3d, pcb, print_3d)
       -> tiles/*.png     (readable ~1500 px crops + tiles.json)
       -> img/*.png       (full-page previews; sibling .svg with --svg)
        |
        +-> text channel:   chunk labels + index structured JSON -> vector / full-text store
        +-> image channel:  embed tiles with per-tile labels     -> multimodal store
                                   |
                              retriever -> LLM/VLM -> answer + citation(file, page, bbox)
```

## Text and structured channel (no OCR)

- **Label chunks (`labels/*.json`):** cluster strings on the same `layer` whose pixel boxes are spatially close using `scripts/labels_to_chunks.py`. Store `{file, page, layer, bbox:[x,y,w,h], n_labels}` as metadata for filtering and citations.
- **Structured metadata (`json/*.json`):** index domain objects directly as filterable records:
  - **DWG / DXF:** `attributes` (title-block tag/value pairs), `layers`, `blocks`, `layouts`, `histogram`.
  - **STEP:** `geometry_3d.parts`, `assembly_nodes` (instance counts and parent/child hierarchy), `bbox_mm`, `volume_cm3`, `surface_area_cm2`.
  - **PCB / Gerber / Drill:** `pcb.bom`, `pcb.footprints` (reference, value, footprint, coordinates), `pcb.nets`, `pcb.board_width_mm`/`board_height_mm`, `pcb.drill_tools`.
  - **STL / 3MF / OBJ / G-code:** `print_3d.bbox_mm`, `volume_cm3`, `watertight`, `manifold`, `overhang_pct`, `object_names`, `slicer`, `layer_count`, `filament_used_mm`, `estimated_print_time_s`, `nozzle_temp_c`, `bed_temp_c`.

## Visual channel (multimodal)

- Embed `tiles/*.png` (~1500 px crops) for visual queries over dense drawings, schematics, and PCB layouts where full-sheet downscaling makes text unreadable.
- Attach each tile's `labels` array from `tiles.json` as caption text or pass both the tile PNG and its exact label list to a VLM.
- For 3D parts (STEP, STL, 3MF, OBJ) and toolpaths (G-code), pair the `p00` multi-view and `p01` isometric previews with `geometry_3d` / `print_3d` JSON so the VLM does not guess dimensions or part counts from pixels.

## Chunking helper

```bash
python3 scripts/labels_to_chunks.py out/labels --out chunks.jsonl \
  [--max-gap PX] [--min-chars N]
```

Reads `labels/*.json` (directory or single file), clusters labels per page and layer by spatial proximity, and emits JSONL:

```json
{"text": "valve DN100 ...", "metadata": {"file": "f00-p01.json", "page": "Sheet1", "layer": "pipes", "bbox": [120.0, 880.0, 540.0, 22.0], "n_labels": 3}}
```

Tune `--max-gap` (defaults to ~2x median label height) and `--min-chars` (default `2`) for the target drawing scale.
