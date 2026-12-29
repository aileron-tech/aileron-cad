//! Page and report data, raster files, text layers and tiles.
use std::path::Path;

use tiny_skia::Pixmap;

use crate::metadata::IndexDoc;
use crate::render::{finish_raster, Raster, RenderOpts, RenderedLabel};

/// A rendered page and where its PNG was written (relative to the report).
#[derive(Debug, Clone)]
pub struct PageImage {
    pub name: String,
    pub rel_png: String,
    pub width: u32,
    pub height: u32,
    pub entity_count: usize,
    pub prim_count: usize,
    /// PNG byte size used to select visually rich comparisons.
    pub byte_len: usize,
    /// Pixel-space text layer (for the report overlay and downstream VLM use).
    pub labels: Vec<RenderedLabel>,
    /// Readable tile crops (when tiling is enabled).
    pub tiles: Vec<TileRef>,
}

/// A written tile crop, referenced from the report.
#[derive(Debug, Clone)]
pub struct TileRef {
    pub rel_png: String,
    pub col: u32,
    pub row: u32,
    pub width: u32,
    pub height: u32,
    pub label_count: usize,
}

/// Optional side-by-side comparison against a ground-truth raster.
#[derive(Debug, Clone)]
pub struct Comparison {
    pub our_rel_png: String,
    pub our_label: String,
    pub reference_rel_png: String,
    pub reference_label: String,
}

/// Outcome of processing one engineering file.
#[derive(Debug, Clone)]
pub struct FileReport {
    pub source: String,
    pub display_name: String,
    pub ok: bool,
    pub error: Option<String>,
    pub index: Option<IndexDoc>,
    pub pages: Vec<PageImage>,
    pub parse_ms: u128,
    pub render_ms: u128,
    pub comparison: Option<Comparison>,
}

/// Output directories for a file's page previews, text layer and tiles.
///
/// Parsing and rendering are wrapped in `catch_unwind`: a malformed file that
/// panics the parser degrades to an error row instead of taking down a batch.
pub struct OutDirs<'a> {
    pub img_dir: &'a Path,
    pub img_rel: &'a str,
    pub labels_dir: &'a Path,
    pub tiles_dir: &'a Path,
    pub tiles_rel: &'a str,
}

/// Encode a rendered `Pixmap` + `RenderedLabel`s (+ optional vector SVG) through the
/// standard output pipeline (PNG, sibling SVG, labels JSON, optional VLM tiles) and return
/// a [`PageImage`].
#[allow(clippy::too_many_arguments)]
pub fn write_raster_page(
    dirs: &OutDirs<'_>,
    stem: &str,
    name: &str,
    entity_count: usize,
    prim_count: usize,
    pixmap: Pixmap,
    labels: Vec<RenderedLabel>,
    svg: Option<String>,
    opts: RenderOpts,
) -> Result<PageImage, String> {
    let raster = finish_raster(pixmap, labels, opts)?;
    write_page(dirs, stem, name, (entity_count, prim_count), (raster, svg))
}

pub(crate) fn write_page(
    dirs: &OutDirs,
    stem: &str,
    name: &str,
    (entity_count, prim_count): (usize, usize),
    (raster, svg): (Raster, Option<String>),
) -> Result<PageImage, String> {
    let file_name = format!("{stem}.png");
    let abs = dirs.img_dir.join(&file_name);
    std::fs::write(&abs, &raster.png).map_err(|e| format!("write {}: {e}", abs.display()))?;
    if let Some(svg) = svg {
        let path = dirs.img_dir.join(format!("{stem}.svg"));
        std::fs::write(&path, svg).map_err(|e| format!("write {}: {e}", path.display()))?;
    }

    let labels_json = serde_json::json!({
        "image": file_name,
        "page": name,
        "width": raster.width,
        "height": raster.height,
        "label_count": raster.labels.len(),
        "labels": raster.labels,
    });
    if let Ok(js) = serde_json::to_string(&labels_json) {
        let _ = std::fs::write(dirs.labels_dir.join(format!("{stem}.json")), js);
    }

    let tiles = write_tiles(dirs, stem, &raster);
    Ok(PageImage {
        name: name.into(),
        rel_png: format!("{}/{file_name}", dirs.img_rel),
        width: raster.width,
        height: raster.height,
        entity_count,
        prim_count,
        byte_len: raster.png.len(),
        labels: raster.labels,
        tiles,
    })
}

/// Write tile PNGs + a per-page tile manifest; return references for the report.
fn write_tiles(dirs: &OutDirs, stem: &str, raster: &Raster) -> Vec<TileRef> {
    if raster.tiles.is_empty() {
        return Vec::new();
    }
    let page_dir = dirs.tiles_dir.join(stem);
    if std::fs::create_dir_all(&page_dir).is_err() {
        return Vec::new();
    }
    let mut refs = Vec::new();
    let mut manifest = Vec::new();
    for t in &raster.tiles {
        let tname = format!("r{}c{}.png", t.row, t.col);
        if std::fs::write(page_dir.join(&tname), &t.png).is_err() {
            continue;
        }
        manifest.push(serde_json::json!({
            "file": tname, "col": t.col, "row": t.row,
            "x": t.x, "y": t.y, "width": t.width, "height": t.height,
            "labels": t.labels,
        }));
        refs.push(TileRef {
            rel_png: format!("{}/{stem}/{tname}", dirs.tiles_rel),
            col: t.col,
            row: t.row,
            width: t.width,
            height: t.height,
            label_count: t.labels.len(),
        });
    }
    let manifest_json = serde_json::json!({
        "image_width": raster.width, "image_height": raster.height, "tiles": manifest,
    });
    if let Ok(js) = serde_json::to_string(&manifest_json) {
        let _ = std::fs::write(page_dir.join("tiles.json"), js);
    }
    refs
}
