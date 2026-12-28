# aileron-cad output schemas

All outputs are written under `--out`. `fNN` is the zero-padded file index in input order; `pMM` is the zero-padded page index.

## CadQuery output

`--cadquery` writes `cadquery/fNN.py` with editable model-space edges in mm.
`result` holds the workplane. Use `build(None)` for the wires or `build(5)`
for a 5 mm solid. With `--extrude MM`, the CLI also writes `cadquery/fNN.step`
and `cadquery/fNN.stl`. Check the exit status before using those files.

## Rendering directory layout

```
out/
  img/fNN-pMM.png            full-page PNG preview
  img/fNN-pMM.svg            sibling vector SVG (when --svg is set)
  tiles/fNN-pMM/rRcC.png     tile crops (row R, col C; when --tiles or --tile-size is set)
  tiles/fNN-pMM/tiles.json   tile manifest with tile-local labels
  labels/fNN-pMM.json        pixel-space text layer
  json/fNN.json              per-file IndexDoc metadata
  report.html                self-contained HTML report
```

## Text layer (`labels/fNN-pMM.json`)

Every rendered label in page pixel space:

```json
{
  "image": "f00-p00.png",
  "page": "Model",
  "width": 6000,
  "height": 3992,
  "label_count": 3778,
  "labels": [
    {
      "text": "node-217",
      "x": 1032.0,
      "y": 1732.0,
      "w": 41.0,
      "h": 18.0,
      "rot": 0.0,
      "color": "#000000",
      "layer": "labels"
    }
  ]
}
```

- `x,y`: baseline-left anchor in page pixels (Y-down).
- `w,h`: approximate bounding box in pixels.
- `rot`: clockwise screen rotation in degrees.
- Label sources by format: DWG/DXF native Text/MText/Attributes/Dimension/MultiLeader; SVG native `<text>`; STEP title/dimension/view/part annotations; PCB reference designators, net labels, sheet titles, and Excellon `DRILL_TABLE` entries; 3D-print title, dimensions, topology, and slicer summaries.

## Metadata index (`json/fNN.json`)

Base `IndexDoc` fields present for every format:

```json
{
  "file": "drawing.dwg",
  "format": "dwg",
  "version": "AC1032",
  "parse_ms": 69,
  "entity_count": 8838,
  "layer_count": 31,
  "layers": ["0", "walls", "labels"],
  "blocks": ["TITLEBLOCK", "VALVE"],
  "layouts": [
    { "name": "Model", "paper_w": 210.0, "paper_h": 297.0, "entity_count": 5015 }
  ],
  "histogram": { "Line": 1527, "LwPolyline": 1286, "Text": 3077 },
  "text_samples": ["..."],
  "attributes": [ { "tag": "AREA", "value": "440.1" } ],
  "notifications": []
}
```

`format` is one of: `dwg`, `dxf`, `svg`, `step`, `kicad_pcb`, `kicad_sch`, `gerber`, `drill`, `stl`, `3mf`, `obj`, `gcode`.

Depending on the format, `IndexDoc` includes optional domain metadata objects (omitted when `None`):

### `geometry_3d` (STEP, STL, 3MF, OBJ)

```json
"geometry_3d": {
  "schema": "AUTOMOTIVE_DESIGN",
  "units": "mm",
  "bbox_mm": {
    "min_mm": [0.0, 0.0, 0.0],
    "max_mm": [200.0, 150.0, 84.0],
    "size_mm": [200.0, 150.0, 84.0]
  },
  "volume_cm3": 837.09,
  "surface_area_cm2": 1752.84,
  "triangle_count": 6644,
  "vertex_count": 19932,
  "watertight": true,
  "manifold": true,
  "parts": ["as1", "rod-assembly", "nut", "bolt"],
  "assembly_nodes": [
    {
      "name": "as1",
      "part_id": "as1",
      "children": ["rod-assembly", "l-bracket-assembly", "plate"],
      "instance_count": 1
    }
  ]
}
```

### `pcb` (KiCad PCB, KiCad Schematic, Gerber, Excellon Drill)

```json
"pcb": {
  "kind": "kicad_pcb",
  "board_width_mm": 160.02,
  "board_height_mm": 99.06,
  "thickness_mm": 1.6,
  "copper_layers": 2,
  "layers": ["F.Cu", "B.Cu", "Edge.Cuts"],
  "net_count": 111,
  "nets": ["GND", "VCC"],
  "footprint_count": 63,
  "footprints": [
    {
      "reference": "U1",
      "value": "PIC16F84",
      "footprint": "Package_DIP:DIP-18_W7.62mm",
      "layer": "F.Cu",
      "x_mm": 42.5,
      "y_mm": 30.1,
      "rotation_deg": 0.0
    }
  ],
  "bom": [
    {
      "value": "10k",
      "footprint": "Resistor_THT:R_Axial_DIN0207",
      "quantity": 6,
      "references": ["R1", "R2", "R3", "R4", "R5", "R6"]
    }
  ],
  "track_count": 370,
  "via_count": 6,
  "pad_count": 247,
  "drill_tools": [
    { "tool": "T1", "diameter_mm": 0.38, "hit_count": 177 }
  ],
  "drill_hit_count": 206,
  "sheet_title": "JDM - COM84 PIC Programmer",
  "symbol_count": 105
}
```

### `print_3d` (STL, 3MF, OBJ, G-code)

```json
"print_3d": {
  "format_variant": "gcode",
  "bbox_mm": {
    "min_mm": [52.9, 67.8, 0.2],
    "max_mm": [147.1, 132.2, 23.8],
    "size_mm": [94.2, 64.38, 23.6]
  },
  "volume_cm3": 112.37,
  "surface_area_cm2": 419.19,
  "triangle_count": 25692,
  "vertex_count": 12864,
  "watertight": true,
  "manifold": true,
  "overhang_pct": 3.1,
  "layer_count": 119,
  "layer_height_mm": 0.2,
  "filament_used_mm": 3206.5,
  "filament_used_g": 9.6,
  "estimated_print_time_s": 3485,
  "nozzle_temp_c": 195.0,
  "bed_temp_c": 50.0,
  "slicer": "Cura_SteamEngine 2.3.1",
  "extrusion_moves": 19604,
  "travel_moves": 10652,
  "object_names": ["gear 1", "gear 2"]
}
```

Empty collections and `None` fields are omitted during serialization.

## Tile manifest (`tiles/fNN-pMM/tiles.json`)

Present when `--tiles` or `--tile-size` is enabled. Label coordinates inside `tiles.json` are tile-local (origin at tile top-left):

```json
{
  "image_width": 6000,
  "image_height": 4210,
  "tiles": [
    {
      "file": "r1c1.png",
      "col": 1,
      "row": 1,
      "x": 1500,
      "y": 1404,
      "width": 1500,
      "height": 1404,
      "labels": [
        {
          "text": "R14",
          "x": 12.0,
          "y": 880.0,
          "w": 60.0,
          "h": 20.0,
          "rot": 0.0,
          "color": "#ffffff",
          "layer": "F.SilkS"
        }
      ]
    }
  ]
}
```

Add the tile's `x` and `y` to map a tile-local label coordinate back to full-page pixels.

When `--svg` is enabled, `img/fNN-pMM.svg` has matching width and height; labels and tiles reference the raster page coordinates.
