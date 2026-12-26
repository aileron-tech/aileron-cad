//! PCB & Electronics ingestion: KiCad PCB (`.kicad_pcb`), KiCad Schematic (`.kicad_sch`),
//! Gerber RS-274X (`.gbr`, `.gtl`, `.gbl`, `.gts`, `.gbs`, `.gto`, `.gbo`, `.gm1`, `.gko`),
//! and Excellon Drill (`.drl`, `.xln`).
//!
//! Stub scaffold — implemented by `pcb-author`.

use std::path::Path;

use ab_glyph::FontVec;

use crate::metadata::IndexDoc;
use crate::render::RenderOpts;
use crate::{CadFormat, OutDirs, PageImage};

/// Parse a PCB / Schematic / Gerber / Excellon file, extract structured `PcbMeta`,
/// render layered PNG previews (+ optional SVG when `opts.export_svg` is set) and
/// crisp position-referenced labels into `dirs`.
///
/// Page files should be written using stems `{stem}-p00`, `{stem}-p01`, etc. via
/// `crate::write_raster_page`.
pub fn process_file(
    path: &Path,
    format: CadFormat,
    _stem: &str,
    _dirs: &OutDirs<'_>,
    _font: Option<&FontVec>,
    _opts: &RenderOpts,
) -> Result<(IndexDoc, Vec<PageImage>), String> {
    Err(format!(
        "{}: {} parser not yet implemented",
        path.display(),
        format.display_name()
    ))
}

/// Build a metadata `IndexDoc` for a PCB / Schematic / Gerber / Drill file without rasterizing pages.
pub fn index_file(path: &Path, format: CadFormat) -> Result<IndexDoc, String> {
    Err(format!(
        "{}: {} indexer not yet implemented",
        path.display(),
        format.display_name()
    ))
}
