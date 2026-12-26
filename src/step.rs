//! STEP (ISO-10303-21 AP203 / AP214 / AP242) ingestion, B-Rep tessellation,
//! assembly extraction, and multi-view engineering sheet rendering.
//!
//! Stub scaffold — implemented by `step-author`.

use std::path::Path;

use ab_glyph::FontVec;

use crate::metadata::IndexDoc;
use crate::render::RenderOpts;
use crate::{CadFormat, OutDirs, PageImage};

/// Parse a STEP file, extract structured `Geometry3dMeta`, render engineering views,
/// and write PNG (+ optional SVG when `opts.export_svg` is set) and label layers into `dirs`.
///
/// Page files should be written using stems `{stem}-p00`, `{stem}-p01`, etc. via
/// `crate::geom3d::render_quad_view_page`, `crate::geom3d::render_single_view_page`,
/// or `crate::write_raster_page`.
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

/// Build a metadata `IndexDoc` for a STEP file without rasterizing pages.
pub fn index_file(path: &Path, format: CadFormat) -> Result<IndexDoc, String> {
    Err(format!(
        "{}: {} indexer not yet implemented",
        path.display(),
        format.display_name()
    ))
}
