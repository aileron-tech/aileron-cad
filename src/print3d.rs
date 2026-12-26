//! 3D-Printing & Additive Manufacturing ingestion: STL (ASCII & binary), 3MF (ZIP + XML),
//! Wavefront OBJ, and slicer G-code (`.gcode`, `.gco`).
//!
//! Stub scaffold — implemented by `print3d-author`.

use std::path::Path;

use ab_glyph::FontVec;

use crate::metadata::IndexDoc;
use crate::render::RenderOpts;
use crate::{CadFormat, OutDirs, PageImage};

/// Parse an STL, 3MF, OBJ, or G-code file, extract structured `Print3dMeta` (and `Geometry3dMeta`
/// for mesh formats), render views via `crate::geom3d` / `crate::write_raster_page`, and return
/// `(IndexDoc, Vec<PageImage>)`.
///
/// Page files should be written using stems `{stem}-p00`, `{stem}-p01`, etc.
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

/// Build a metadata `IndexDoc` for an STL, 3MF, OBJ, or G-code file without rasterizing pages.
pub fn index_file(path: &Path, format: CadFormat) -> Result<IndexDoc, String> {
    Err(format!(
        "{}: {} indexer not yet implemented",
        path.display(),
        format.display_name()
    ))
}
