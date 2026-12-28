# aileron-cad Skill

Ships in the `aileron-cad` repository under `skill/`.

Multi-format engineering file ingestion for AI pipelines. `aileron-cad` (with `dwg2png` compatibility alias) converts 2D CAD (DWG, DXF, SVG), 3D mechanical CAD (STEP), PCB/electronics (KiCad PCB, KiCad Schematic, Gerber RS-274X, Excellon Drill), and 3D-printing files (STL, 3MF, OBJ, G-code) into PNG previews, optional vector SVGs, readable tile crops, position-referenced text layers, and structured JSON metadata. Runs offline on CPU.

## Scope

This skill guides an agent through running `aileron-cad` and consuming its artifacts:

- Build editable CadQuery models from DWG/DXF layers and extrude closed profiles to STEP and STL
- Render layouts, orthographic/isometric 3D views, PCB copper/silkscreen layers, schematics, Gerbers, drill maps, and G-code toolpaths to PNG and optional SVG
- Extract pixel-anchored text layers (`labels/*.json`) without OCR
- Generate readable tile crops (`--tiles`) for VLM inspection
- Read structured per-file `IndexDoc` metadata (`json/*.json`) including `geometry_3d`, `pcb`, and `print_3d`
- Feed outputs into RAG and multimodal pipelines

## Supported formats (12 formats, 23 extensions)

- **2D CAD & Vector:** `.dwg`, `.dxf`, `.svg`
- **3D Mechanical CAD:** `.step`, `.stp`
- **PCB & Electronics:** `.kicad_pcb`, `.kicad_sch`, `.gbr`, `.gtl`, `.gbl`, `.gts`, `.gbs`, `.gto`, `.gbo`, `.gm1`, `.gko`, `.drl`, `.xln`
- **3D Printing:** `.stl`, `.3mf`, `.obj`, `.gcode`, `.gco`

## Quick reference

```bash
# Build from source (produces aileron-cad and dwg2png)
cargo build --release

# Or build the container image
docker build -t aileron-cad:latest .

# Convert a folder of mixed engineering files
aileron-cad input/ --out out --size 6000 --tiles --svg --no-compare

# Cluster labels into RAG chunks
python3 scripts/labels_to_chunks.py out/labels --out chunks.jsonl
```

## Skill structure

```
skill/
  SKILL.md                     # workflow: install, run, consume outputs
  README.md                    # overview
  references/
    cli.md                     # exact CLI flags, env vars, format behavior
    outputs.md                 # labels, IndexDoc (geometry_3d/pcb/print_3d), tile schemas
    rag.md                     # RAG and VLM integration patterns
  scripts/
    labels_to_chunks.py        # spatial label clustering into JSONL chunks
```

## Resources

- **Workflow:** [SKILL.md](SKILL.md)
- **CLI reference:** [references/cli.md](references/cli.md)
- **Output schemas:** [references/outputs.md](references/outputs.md)
- **RAG patterns:** [references/rag.md](references/rag.md)

## License

GNU AGPL-3.0-only
