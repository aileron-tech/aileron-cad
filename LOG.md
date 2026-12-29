# LOG

## 2026-06-25 — Initial DWG→multipage PNG renderer + indexer

**Goal:** Build a pure-Rust SaaS backend library that indexes DWG files —
render every layout to PNG and extract searchable metadata — verified on real
sample files with proof in an HTML report.

**Motivation:** Indexing DWGs needs both per-sheet previews and searchable
fields (text, title-block attributes, layers, layouts). Chose `acadrust`
(MPL-2.0, pure Rust) over LibreDWG to avoid GPL + C FFI + the crashy C parser.

**Changes:**
- `acadrust 0.4.0` adapter (`lib.rs`): failsafe DWG read, `catch_unwind` around
  parse and render for crash isolation.
- Pure geometry layer: entity → render primitives with arc/circle/ellipse/bulge
  sampling, INSERT block recursion (composed affine + ByBlock color), TrueType
  vector text (ab_glyph).
- Page model: Layout objects → Model space + paper sheets. Paper-space
  **viewport projection** of model geometry (position/scale/twist + clip mask).
- `tiny-skia` CPU renderer: world→screen transform, color-batched stroke/fill,
  hairline widths, Y-flip, viewport clip masks.
- `metadata.rs` → `IndexDoc` JSON (histogram, layers, blocks, attributes, text,
  layouts). `report.rs` → self-contained HTML with thumbnails + PDF comparison.

**Verification status:** PASS. 11/11 real DWG 2018 files (4–46 MB) parsed,
23 pages rendered, 0 crashes. Corrupt/recovered file degraded via failsafe.
Side-by-side vs plotted PDF matches network topology and building footprints.
Metadata extracts real cadastral attributes and Cyrillic text correctly.

**Open / next:** Hatch fills, dimension geometry, leaders, lineweights,
per-viewport UCS/layer-freeze, De Boor spline evaluation, text alignment.
Productionize acadrust risk: vendor/fork, corpus regression, sandboxed worker.

## 2026-06-25 — Label readability for VLM consumption

**Goal:** Make every label readable by a VLM / understand the blueprint 100%.

**Motivation:** Tiny CAD labels are sub-pixel against a large extent, and VLMs
downscale on input, so raster resolution alone can't make all labels legible.

**Changes:**
- **Text layer:** capture every text run (Text, MText, Attribute, Dimension,
  MultiLeader) as a `Label` with world placement, project it through viewports,
  and emit `labels/*.json` with exact strings + pixel `x,y,w,h`, rotation, color,
  layer. Lossless (no OCR).
- **Resolution:** `--size` (default 3000, up to 12000).
- **Tiling:** `--tiles` slices each page into ~1500 px crops (tiny-skia
  `clone_rect`) with per-tile labels — readable VLM input.
- **Report:** toggleable inline-SVG text overlay (crisp at any zoom) + tile grids.

**Verification:** PASS. Full batch at `--size 5000 --tiles`: 11/11 files,
23 pages, 216 tiles, **128,410 position-referenced labels** (pipe-spec labels
legible in tiles). 8 unit tests pass, 0 warnings.

## 2026-11-24 - Reposition as DWG ingestion for AI applications

**Goal:** Present the project as a DWG ingestion step for AI applications (RAG,
search, VLM) instead of a renderer for one SaaS backend, after the repository
moved to the `aileron-tech` organization.

**Changes:**
- README: new lead with an output-to-use table; the RAG section moved to the
  top and renamed "Use in AI pipelines (RAG, search, VLM)"; new "Agent skill"
  section with the install command.
- README, `skill/README.md`, `skill/SKILL.md`: repository URLs now point to
  `aileron-tech/dwg2png`.
- GitHub repository description and topics updated to match.

**Verification:** Docs only; no code changed. No reference to the previous
organization remains outside this log; relative links in the README resolve to existing files.

## 2026-11-24 - Companion programs: `--mcp` and `--apify`

**Goal:** Let the MCP server and the Apify Actor ship as separate programs
(`dwg-mcp`, `dwg-apify`, each its own crate and repository, installable on its
own) while `dwg2png --mcp` and `dwg2png --apify` stay the one entry point.

**Changes:**
- `src/plugin.rs`: maps the two flags to their programs, looks the program up
  next to the executable and then on `PATH`, and hands the process over
  (`exec` on Unix, spawn and wait elsewhere). A missing program prints the
  install command and exits 127.
- `src/main.rs`: checks the first argument for a companion flag before the
  renderer's own argument parsing. The renderer CLI is otherwise unchanged.
- First integration tests of the repository: `tests/companion_dispatch.rs`.

**Verification:** PASS. `cargo test --release`: 8 existing unit tests, 2 new
unit tests (REQ-CLI-001, 002) and 4 end-to-end tests that run the built binary
against a stand-in companion (REQ-CLI-003 to 006). `cargo clippy` reports
nothing in the new code; two older findings in `metadata.rs` and `text.rs` are
left as they were.

## 2026-11-24 - Install hint points at the companion's repository

When a companion program is missing, `dwg2png --mcp` and `--apify` now print
the link to its install instructions instead of a Homebrew command: each
companion has its own tap and installers, documented in its README.
Verified with `cargo test --release` (the four companion tests pass).

## 2026-11-24 - DXF input

**Goal:** Read DXF as well as DWG.

**Changes:**
- `src/lib.rs`: `detect_format` recognises a drawing from its first bytes (DWG
  version code, binary DXF sentinel, text DXF opening); `read_document` picks
  the acadrust DWG or DXF reader from it, falling back to the extension. Both
  run in failsafe mode with the parser wrapped in `catch_unwind`.
  `process_file` and `index_to_json` use it.
- `src/main.rs`: folders are searched for `.dwg` and `.dxf`.
- No change to geometry, rendering or metadata: both readers produce the same
  document type.

**Verification:** PASS. `cargo test --release`: 5 new tests in
`tests/dxf_input.rs` (REQ-CLI-010 to 014) run the built CLI on DXF written at
test time: labels and layers match the DWG of the same drawing; a folder with
both formats; a DXF misnamed `.dwg`; format detection. A hand-written minimal
R12-style DXF also rendered. A truncated DXF yields an empty page with an
error notification (failsafe), a file of plain text fails with a parse error.

**Not verified:** binary DXF end to end (only its detection), DXF with paper
space layouts, and DXF files from other CAD programs.

## 2026-11-24 - Text fidelity, found on real sample drawings

**Goal:** Verify on drawings from other sources. Six public files were run:
four Autodesk AutoCAD samples (DWG AC1021 and AC1024: two architectural, one
blocks-and-tables floor plan, one mechanical) and two DXF files from open
source repositories (a house floor plan, AC1018; curtain-wall details with four
sheets, AC1027). All six parsed with no reader errors: 15 pages, 99 to 4500
entities, 6 to 49 layers.

**Problems found and fixed:**
- MTEXT paragraph codes (`\\pi-12,l12,t12;`) were taken for paragraph breaks
  and leaked into labels; stacked fractions (`\\S1/2;`) leaked as `S1/2;`; the
  underline, overline and strike toggles (`\\L \\O \\K`), which take no value,
  swallowed the text up to the next `;`. `strip_mtext` now follows the MTEXT
  code table; `\\U+XXXX` is decoded.
- `%%` control codes of TEXT, attributes and MTEXT (`%%u`, `%%d`, `%%p`, `%%c`,
  `%%nnn`) appeared verbatim in labels. New `decode_text_codes`.
- Attributes flagged invisible are no longer drawn or labelled; they stay in
  the index.

**Known limitation:** In the Autodesk blocks-and-tables sample, window tags
are drawn with all their attribute values (manufacturer, size, cost), which
AutoCAD hides. The parser reports none of that file's 492 attributes or 240
attribute definitions as invisible, so the renderer cannot tell.

**Verification:** PASS. `cargo test --release`: 6 new unit tests in
`src/text.rs` (REQ-CLI-020 to 025) and 3 end-to-end tests in
`tests/text_fidelity.rs` (REQ-CLI-030 to 032). Re-rendered the six samples:
labels such as `MASTER BEDROOM`, `ELEV. 5'-10 1/2" TOP OF LANDING` and
`45 deg TO 60 deg` (with the degree sign) are now clean. Two pages were
inspected by eye: the DXF house plan and the two-floor plan.

**Not verified:** an Audi A3 drawing. Every source found requires an account
or payment.

- Add SVG input and optional per-layout vector SVG export for DWG, DXF and SVG. Render PNG previews and tiles from the exported geometry when SVG is enabled so that reopening the export at the same size yields the same pixels.

## 2026-12-26 - Aileron CAD v0.2.0: STEP, PCB, and 3D-print engines

**Goal:** Expand `dwg2png` into `aileron-cad` v0.2.0 (AGPL-3.0-only) covering 2D CAD (DWG, DXF, SVG), 3D mechanical CAD (STEP), PCB/electronics (KiCad PCB, KiCad Schematic, Gerber RS-274X, Excellon Drill), and 3D printing (STL, 3MF, OBJ, G-code) while keeping `dwg2png` as a compatibility binary alias.

**Changes:**
- **Core & CLI (`src/lib.rs`, `src/cli.rs`, `src/main.rs`, `src/bin/dwg2png.rs`, `src/metadata.rs`, `src/geom3d.rs`):**
  - Renamed package to `aileron-cad` v0.2.0 with primary binary `aileron-cad` and compatibility binary `dwg2png` (`AILERON_CAD_FONT` with `DWG2PNG_FONT` fallback).
  - Added `CadFormat` enum covering 12 formats and 23 extensions with content-first `detect_format` and extension fallback in `format_of`.
  - Extended `IndexDoc` with `format` plus optional `geometry_3d` (`Geometry3dMeta`), `pcb` (`PcbMeta`), and `print_3d` (`Print3dMeta`).
  - Added shared 3D geometry/rendering module `src/geom3d.rs` (mesh topology/overhang checks, orthographic/isometric projections, Z-buffered rasterization, 4-view/single-view layouts, SVG export) and unified page writer `write_raster_page`.
- **STEP engine (`src/step.rs`, `tests/step_integration.rs`):**
  - Pure-Rust ISO-10303-21 (AP203/AP214/AP242) lexer/parser, unit normalization via `GLOBAL_UNIT_ASSIGNED_CONTEXT`, `AXIS2_PLACEMENT_3D` assembly transforms, B-Rep curve/surface tessellation (planes with hole-bridged ear clipping, cylinders, cones, spheres, tori with periodic `v`-angle unwrapping, simple and complex rational NURBS), and 2-page output (`Engineering 4-View`, `Isometric Assembly`).
- **PCB engine (`src/pcb.rs`, `tests/pcb_integration.rs`):**
  - Pure-Rust parsers and renderers for KiCad 6-10 `.kicad_pcb` (2 pages: `Top Copper & Assembly`, `Bottom Copper & Silkscreen`; handles both legacy numeric net tables and KiCad 10 inline named nets), KiCad `.kicad_sch` (`Schematic`), Gerber RS-274X (multi-line and unwrapped single-line streams, arcs, regions, `LPC` polarity), and Excellon drill (`Drill Map` with color-coded hits and `DRILL TABLE`).
- **3D-print engine (`src/print3d.rs`, `tests/print3d_integration.rs`):**
  - Pure-Rust parsers and renderers for binary/ASCII STL (including `solid`-prefixed binary headers detected via `84 + N*50 == len` and tabbed ASCII headers), 3MF (ZIP/XML, unit scaling, multi-part 3x4 affine transforms), Wavefront OBJ (n-gons, negative indices), and slicer G-code (`;LAYER:` and Z-change layer detection, `G0`/`G1`/`G2`/`G3`, relative modes, SVG segment downsampling).
- **Packaging & docs (`README.md`, `Dockerfile`, `docker-compose.yml`, `LOG.md`, `skill/`):**
  - Updated `Dockerfile` to build `aileron-cad`, expose a `/usr/local/bin/dwg2png` symlink, and set both `AILERON_CAD_FONT` and `DWG2PNG_FONT`.
  - Updated `docker-compose.yml`, `README.md`, and `skill/` documentation for all 12 formats and exact CLI flags.

**Verification (OSS fixture suites, 0 warnings):**
- **STEP (`cargo test --lib step` 6/6, `cargo test --test step_integration` 4/4):**
  - `as1-oc-214.stp`: `200.00 x 150.00 x 84.00 mm`, 9 products, 13 NAUOs, 5 solids, 53 faces (25 planar, 28 complex rational B-spline), 6,644 tris, `1752.84 cm2`, `837.09 cm3`.
  - `featuretype.step`: `127.00 x 63.50 x 34.93 mm` (normalized from inches), 96 faces, 2,701 tris, `347.17 cm2`, `190.60 cm3`, manifold=`true`.
  - `flange-68095k348.step`: `152.40 x 152.40 x 25.40 mm` (normalized from inches), 28 faces, 1,904 tris, `461.95 cm2`, `260.16 cm3`, manifold=`true`.
- **PCB (`cargo test --lib pcb` 7/7, `cargo test --test pcb_integration` 5/5):**
  - `complex_hierarchy_k8.kicad_pcb`: `100.69 x 80.03 mm`, 2 Cu layers, 68 footprints, 24 BOM groups, 52 nets, 365 tracks, 165 pads.
  - `pic_programmer.kicad_pcb`: `160.02 x 99.06 mm`, 2 Cu layers, 63 footprints, 38 BOM groups, 111 inline named nets, 370 tracks, 6 vias, 247 pads.
  - `complex_hierarchy_k8.kicad_sch`: 27 symbols, 44 wires, 2 sub-sheets; `pic_programmer.kicad_sch`: 105 symbols, 131 wires, 1 sub-sheet.
  - 5 Gerber RS-274X files (`clockblock-F_Cu.gbr` 15,710 draws, `clockblock-B_Cu.gbr` 7,022 draws, `clockblock-Edge_Cuts.gbr` 36 draws, unwrapped single-line `pcbtools-top_copper.gtl` 2,522 draws, `pcbtools-board_outline.gko` 481 draws) and `clockblock.drl` (206 drill hits across 5 tools).
- **3D Print (`cargo test --lib print3d` 5/5, `cargo test --test print3d_integration` 10/10):**
  - `20mm-xyz-cube-binary.stl`: `20.00 x 20.00 x 20.00 mm`, 260 tris, `7.94 cm3`, watertight=`true`, overhang `1.2%`.
  - `plate-holes-binary.stl`: `203.20 x 304.80 x 12.70 mm`, 1,252 tris, `767.36 cm3`, watertight=`true`, overhang `3.5%`.
  - `mechanical-part-ascii.stl`: `4.94 x 4.43 x 1.20 mm`, 572 tris, watertight=`true`, overhang `0.0%`.
  - `sphere-with-hole-ascii.stl`: `3.00 x 3.00 x 3.00 mm`, 285 tris, watertight=`false`, manifold=`true`, overhang `11.9%`.
  - `cube_gears.3mf`: `168.00 x 125.10 x 33.60 mm`, 17 objects, 25,692 tris, `112.37 cm3`, overhang `3.1%`.
  - `torus.3mf`: `24.00 x 23.95 x 3.96 mm`, 2,200 tris, `0.78 cm3`, watertight=`true`, overhang `18.2%`.
  - `fandisk.obj`: `1.69 x 0.86 x 1.56 mm`, 5,750 tris, 2,877 verts, watertight=`true`, overhang `7.0%`.
  - `puzzle_all_cura.gcode`: Cura 2.3.1, 119 `;LAYER:` layers, 0.2 mm height, 19,604 extrusion / 10,652 travel moves, `3206.5 mm` filament, `3485 s`, 195 C / 50 C.
  - `benchy_slic3r_prusa.gcode`: Slic3r 1.33.3-prusa3d, 240 Z-change layers, 0.2 mm height, 45,504 extrusion / 4,183 travel moves, `4913.4 mm` filament, 200 C / 55 C.

## 2026-12-28 - Editable DWG and DXF profiles

Added `--cadquery` to export native model-space curves to an editable
CadQuery workplane before tessellation. Repeated `--layer` flags
combine an outline and its holes. `--extrude MM` builds both STEP and STL.
Script generation runs without Python or fonts.

Ten CadQuery tests and fifteen selected regression tests passed locally.
The gear DXF had a 0.000134 mm gap at a rounded arc endpoint. A 0.001 mm
join tolerance closed the bore. The exporter rejected a separate test
profile with an open guide line. The drawing had no units, so the example used
one millimetre per unit. At 5 mm height, OpenCascade read back one valid
solid with one closed shell and the STL reader found a watertight mesh.
The Rust STEP reader flagged its own triangulated mesh as open.

## 2026-12-28 - Native blocks and splines in CadQuery

The exporter now places nested block instances and arrays from the source
drawing. It recovers block origins and R2013+ fit points omitted by the
document reader. Control-point splines keep their degree, knots and weights.
Fit-only curves use interpolation. A self-intersecting spline stops extrusion
before either solid file is written. The skill includes public examples.

Fifteen CadQuery tests and two CLI checks passed. The release binary read
14 original DWG and DXF files. LibreDWG Spline drawings from 2000 through
2018 agreed at 101 samples. Dynblocks DWG and DXF matched on FURNITURE
and DOOR_0.09. The mixed CAR layer failed on a degenerate DWG segment and
an unsupported DXF SOLID. The unitless OpenSCAD insert-base-point and
CadQuery genshi examples used 1 mm per unit. Their 5 mm extrusions produced
valid STEP solids and watertight STL meshes. The CadQuery rational_spline
example crossed itself and produced only a script.

## 2026-12-28 - Measure spatial drawings and separate hidden geometry

CadQuery sketches retain different elevations, tilted inserts, mesh edges,
stored fit vertices of legacy polylines and supported ACIS wireframes.
Modern DWG bodies use their AcDs handles and paged payloads. DXF reads
ASM_Data and uses the signed layer color to detect off layers. Nonstandard
multiline COMMENT records can be skipped on a failed ASCII DXF read.
The CLI reports zero-length segments and skipped entity types.

Hidden and visible edges have separate measurements. Default extrusion
uses visible curves. Explicit layer selection includes hidden edges.
REQ-CLI-047 and REQ-CLI-049 now enforce planar input on extrusion.
REQ-CLI-055 checks that the same spatial data can be measured in a sketch.

The release CLI built 18 all-layer sketches from 7 DWG and 11 DXF files.
CadQuery validated 450176 edges, including 4976 hidden edges. Independent
DXF checks matched 7451 native edges across ten drawings. Six 5 mm profiles
produced valid STEP solids and watertight, manifold STL meshes. On DW660
the eight hidden lines no longer open the profile. The 34 visible edges
produced 12853.037 cubic mm. The office A-WALL layer built separately.
The 21 CadQuery tests and 15 related regression tests passed.

## 2026-12-29 - Package Aileron CAD v0.2.0 for four platforms

The release job previously built only the legacy command. It now builds
aileron-cad from Cargo.lock, includes the skill and license, and checks
the extracted command against a DXF before publishing. The Intel macOS job
uses macos-15-intel. A single job publishes all four archives and SHA256SUMS.

Local checks passed for 99 workspace tests, Clippy, Python typing and
formatting, actionlint and the native Intel macOS archive. The repeat run
matched the 18 sketch measurements, 4976 hidden edges and six solid exports.

## 2026-12-29 - Check CAD and probe dependencies with Wingbox

A clean graph initially checked none of 37 modules. Wingbox 0.33.1 suggested
microkernel with 4% coverage. The companion launcher is not a plugin kernel.
The agent supplied explicit orders for the two Cargo packages. The deployment
layer is declared directly because learn --apply accepts only source paths.

Moved format recognition, shared file reads, page output and processing into
internal modules. The library re-exports its existing public API. The CLI and
CadQuery share input discovery. The probe separates DWG inspection from
entity counting (REQ-PROBE-001).

Strict boundaries initially flagged ten reverse imports. A new graph checks
42 of 42 modules without a baseline. Injecting one reverse edge per package
in a separate checkout flagged both. All 100 workspace tests passed with
CadQuery 2.6.1 and Clippy passed with warnings denied. The optimized CLI
generated byte-identical scripts for all 18 DWG and DXF regression inputs.

## 2026-12-29 - Release Aileron CAD v0.2.1

Ship the package boundary fixes with the existing CLI and Rust API. The
release workflow checks the extracted executable on all four targets
before publishing the archives and checksums together.
