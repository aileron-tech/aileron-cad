//! Aileron CAD: multi-format CAD (DWG/DXF/SVG), STEP (ISO-10303-21),
//! PCB/Electronics (KiCad PCB/Schematic, Gerber RS-274X, Excellon Drill),
//! and 3D-Printing (STL, 3MF, OBJ, G-code) ingestion into PNG previews,
//! vector SVG, lossless position-referenced text layers, and structured metadata.
//!
//! Boundaries: `parse` (format adapters) -> `pages`/`tessellate`/`geom3d`
//! (geometry) -> `render` (raster) and `metadata` (index). `report` renders
//! results to HTML. The acadrust dependency is touched only in this file,
//! `pages`, `tessellate`, and `metadata`.

pub mod cli;
pub mod color;
mod dxf;
pub mod geom3d;
pub mod metadata;
pub mod model;
pub mod pages;
pub mod pcb;
pub mod plugin;
pub mod print3d;
pub mod render;
pub mod report;
pub mod step;
pub(crate) mod svg;
pub mod tessellate;
pub mod text;

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::time::Instant;

use ab_glyph::FontVec;
use acadrust::document::CadDocument;
use acadrust::io::dwg::{DwgReadOptions, DwgReader};
use acadrust::io::dxf::{DxfReader, DxfReaderConfiguration};
use tiny_skia::Pixmap;

use crate::metadata::{extract_with_format, IndexDoc};
use crate::pages::build_pages;
use crate::render::{finish_raster, render_page_with_svg, Raster, RenderOpts, RenderedLabel};

/// All engineering file formats recognized by Aileron CAD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CadFormat {
    Dwg,
    Dxf,
    Svg,
    Step,
    KicadPcb,
    KicadSch,
    Gerber,
    Drill,
    Stl,
    ThreeMf,
    Obj,
    Gcode,
}

impl CadFormat {
    /// Canonical lowercase identifier stored in `IndexDoc.format`.
    pub fn as_str(self) -> &'static str {
        match self {
            CadFormat::Dwg => "dwg",
            CadFormat::Dxf => "dxf",
            CadFormat::Svg => "svg",
            CadFormat::Step => "step",
            CadFormat::KicadPcb => "kicad_pcb",
            CadFormat::KicadSch => "kicad_sch",
            CadFormat::Gerber => "gerber",
            CadFormat::Drill => "drill",
            CadFormat::Stl => "stl",
            CadFormat::ThreeMf => "3mf",
            CadFormat::Obj => "obj",
            CadFormat::Gcode => "gcode",
        }
    }

    /// Human-readable format name for CLI messages and HTML reports.
    pub fn display_name(self) -> &'static str {
        match self {
            CadFormat::Dwg => "DWG",
            CadFormat::Dxf => "DXF",
            CadFormat::Svg => "SVG",
            CadFormat::Step => "STEP",
            CadFormat::KicadPcb => "KiCad PCB",
            CadFormat::KicadSch => "KiCad Schematic",
            CadFormat::Gerber => "Gerber",
            CadFormat::Drill => "Excellon Drill",
            CadFormat::Stl => "STL",
            CadFormat::ThreeMf => "3MF",
            CadFormat::Obj => "OBJ",
            CadFormat::Gcode => "G-code",
        }
    }

    /// Map a filename extension (without leading dot, case-insensitive) to a `CadFormat`.
    pub fn from_extension(ext: &str) -> Option<CadFormat> {
        match ext.to_ascii_lowercase().as_str() {
            "dwg" => Some(CadFormat::Dwg),
            "dxf" => Some(CadFormat::Dxf),
            "svg" => Some(CadFormat::Svg),
            "step" | "stp" => Some(CadFormat::Step),
            "kicad_pcb" => Some(CadFormat::KicadPcb),
            "kicad_sch" => Some(CadFormat::KicadSch),
            "gbr" | "gtl" | "gbl" | "gts" | "gbs" | "gto" | "gbo" | "gm1" | "gko" => {
                Some(CadFormat::Gerber)
            }
            "drl" | "xln" => Some(CadFormat::Drill),
            "stl" => Some(CadFormat::Stl),
            "3mf" => Some(CadFormat::ThreeMf),
            "obj" => Some(CadFormat::Obj),
            "gcode" | "gco" => Some(CadFormat::Gcode),
            _ => None,
        }
    }

    /// Whether a filename extension is supported by CLI directory scanning.
    pub fn is_supported_extension(ext: &str) -> bool {
        Self::from_extension(ext).is_some()
    }
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn is_token_boundary(b: Option<u8>) -> bool {
    match b {
        None => true,
        Some(c) => c.is_ascii_whitespace() || matches!(c, b';' | b'*' | b'(' | b'\r' | b'\n'),
    }
}

fn starts_with_word(line: &str, word: &str) -> bool {
    if let Some(rest) = line.strip_prefix(word) {
        is_token_boundary(rest.as_bytes().first().copied())
    } else {
        false
    }
}

fn is_excellon_tool_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'T' || !bytes[1].is_ascii_digit() {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i == bytes.len() || matches!(bytes[i], b'C' | b'F' | b'S' | b';' | b' ' | b'\t')
}

fn is_gcode_motion_line(line: &str) -> bool {
    let rest = if let Some(r) = line.strip_prefix("G0 ") {
        r
    } else if let Some(r) = line.strip_prefix("G1 ") {
        r
    } else if let Some(r) = line.strip_prefix("G00 ") {
        r
    } else if let Some(r) = line.strip_prefix("G01 ") {
        r
    } else {
        return false;
    };
    rest.split_whitespace().any(|tok| {
        let b = tok.as_bytes();
        b.len() >= 2
            && matches!(b[0], b'X' | b'Y' | b'Z' | b'E' | b'F')
            && (b[1].is_ascii_digit() || b[1] == b'-' || b[1] == b'.')
    })
}

/// Detect the format of a file from its leading bytes (content-first).
///
/// Formats whose containers are ambiguous from magic bytes alone (such as binary STL,
/// Wavefront OBJ, or generic ZIP archives for `.3mf`) return `None` here and are
/// resolved via extension fallback in [`format_of`].
pub fn detect_format(head: &[u8]) -> Option<CadFormat> {
    if head.is_empty() {
        return None;
    }
    // DWG: "AC" followed by four ASCII digits (e.g. AC1015, AC1032)
    if head.len() >= 6 && &head[..2] == b"AC" && head[2..6].iter().all(u8::is_ascii_digit) {
        return Some(CadFormat::Dwg);
    }
    // Binary DXF sentinel
    if head.starts_with(b"AutoCAD Binary DXF") {
        return Some(CadFormat::Dxf);
    }
    // 3MF ZIP container when the 3D model entry name appears in the header window
    if head.starts_with(b"PK\x03\x04") {
        if contains_ascii_ci(head, b"3dmodel.model") {
            return Some(CadFormat::ThreeMf);
        }
        return None;
    }
    // Guard against binary files (e.g., binary STL, PNG, ELF) tripping text heuristics.
    if head.contains(&0) {
        if head.starts_with(b"solid ") {
            return Some(CadFormat::Stl);
        }
        return None;
    }

    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}');
    if svg::has_svg_root(text) {
        return Some(CadFormat::Svg);
    }

    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(40)
        .collect();
    let first = *lines.first()?;

    // STEP ISO-10303-21
    if first.starts_with("ISO-10303-21") {
        return Some(CadFormat::Step);
    }
    // KiCad S-expression formats
    if first.starts_with("(kicad_pcb") {
        return Some(CadFormat::KicadPcb);
    }
    if first.starts_with("(kicad_sch") {
        return Some(CadFormat::KicadSch);
    }
    // Text DXF
    match (lines.first().copied(), lines.get(1).copied()) {
        (Some("999"), _) | (Some("0"), Some("SECTION")) => return Some(CadFormat::Dxf),
        _ => {}
    }

    // Gerber RS-274X extended commands or G04 comment (supports unwrapped single-line streams)
    for &line in &lines {
        if line.starts_with("%FSLA")
            || line.starts_with("%FSTA")
            || line.starts_with("%FSDA")
            || line.starts_with("%MOIN")
            || line.starts_with("%MOMM")
            || line.starts_with("%ADD")
            || line.starts_with("%TF.")
            || line.starts_with("%LP")
            || line.starts_with("G04 ")
            || line.starts_with("G04*")
            || line.contains("%FSLA")
            || line.contains("%FSTA")
            || line.contains("%MOIN*%")
            || line.contains("%MOMM*%")
            || line.contains("%ADD")
        {
            return Some(CadFormat::Gerber);
        }
    }

    // Excellon Drill: M48 header combined with tool / units / FMAT, or INCH/METRIC + T01..
    let has_m48 = lines.iter().any(|l| starts_with_word(l, "M48"));
    let has_units = lines
        .iter()
        .any(|l| l.starts_with("INCH") || l.starts_with("METRIC"));
    let has_tool = lines.iter().any(|l| is_excellon_tool_line(l));
    let has_fmat = lines.iter().any(|l| l.starts_with("FMAT,"));
    let first_non_comment = lines.iter().copied().find(|l| !l.starts_with(';'));
    if (has_m48 && (has_units || has_tool || has_fmat))
        || first_non_comment.is_some_and(|l| starts_with_word(l, "M48"))
        || (has_units && has_tool)
    {
        return Some(CadFormat::Drill);
    }

    // ASCII STL (space or tab after `solid`, or bare `solid`)
    if first == "solid" || first.starts_with("solid ") || first.starts_with("solid\t") {
        return Some(CadFormat::Stl);
    }

    // G-code: slicer header comments or unambiguous printer/motion commands
    for &line in &lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with(";flavor")
            || lower.starts_with("; generated by")
            || lower.starts_with(";generated with")
            || lower.starts_with("; prusaslicer")
            || lower.starts_with("; bambustudio")
            || lower.starts_with("; orcaslicer")
            || lower.starts_with("; cura")
        {
            return Some(CadFormat::Gcode);
        }
        if starts_with_word(line, "G28")
            || starts_with_word(line, "M104")
            || starts_with_word(line, "M109")
            || starts_with_word(line, "M140")
            || starts_with_word(line, "M190")
            || is_gcode_motion_line(line)
        {
            return Some(CadFormat::Gcode);
        }
    }

    None
}

/// Identify the format by content first, falling back to the filename extension.
pub fn format_of(path: &Path) -> CadFormat {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let read = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    let slice = &head[..read];
    let ext = path.extension().and_then(|e| e.to_str());

    // ZIP container paired with `.3mf` extension
    if slice.starts_with(b"PK\x03\x04") && ext.is_some_and(|e| e.eq_ignore_ascii_case("3mf")) {
        return CadFormat::ThreeMf;
    }

    detect_format(slice)
        .or_else(|| ext.and_then(CadFormat::from_extension))
        .unwrap_or(CadFormat::Dwg)
}

/// Read a DWG or DXF file into a document. Both readers run in failsafe mode, and a
/// panic inside the parser is caught: a malformed file becomes an error, not a crash.
fn read_document(path: &Path, format: CadFormat) -> Result<CadDocument, String> {
    let read = match format {
        CadFormat::Dwg => {
            let mut reader = DwgReader::from_file_with_options(path, DwgReadOptions::failsafe())
                .map_err(|e| format!("open: {e}"))?;
            std::panic::catch_unwind(AssertUnwindSafe(move || reader.read()))
        }
        CadFormat::Dxf => {
            let reader = DxfReader::from_file(path)
                .map_err(|e| format!("open: {e}"))?
                .with_configuration(DxfReaderConfiguration {
                    failsafe: true,
                    default_encoding: None,
                });
            std::panic::catch_unwind(AssertUnwindSafe(move || {
                reader.read().or_else(|original| {
                    let Some(data) = dxf::without_comments(path) else {
                        return Err(original);
                    };
                    let doc = DxfReader::from_reader(std::io::Cursor::new(data))?.read()?;
                    eprintln!(
                        "{}: ignored nonstandard DXF COMMENT records",
                        path.display()
                    );
                    Ok(doc)
                })
            }))
        }
        other => return Err(format!("{} is not an AutoCAD DWG/DXF document", other.display_name())),
    };
    match read {
        Ok(Ok(doc)) => Ok(doc),
        Ok(Err(e)) => Err(format!("read: {e}")),
        Err(_) => Err("read: parser panicked (caught)".to_string()),
    }
}

/// A rendered page and where its PNG was written (relative to the report).
#[derive(Debug, Clone)]
pub struct PageImage {
    pub name: String,
    pub rel_png: String,
    pub width: u32,
    pub height: u32,
    pub entity_count: usize,
    pub prim_count: usize,
    /// PNG byte size — used as a visual-richness proxy for picking comparisons.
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

/// Parse an engineering file and write PNG previews, label JSON and optional tiles.
pub fn process_file(
    path: &Path,
    dirs: &OutDirs,
    font: &FontVec,
    file_idx: usize,
    opts: RenderOpts,
) -> FileReport {
    process_drawing(path, dirs, font, file_idx, opts, opts.export_svg)
}

/// Process an engineering file and also write one SVG next to each PNG preview.
pub fn process_file_with_svg(
    path: &Path,
    dirs: &OutDirs,
    font: &FontVec,
    file_idx: usize,
    mut opts: RenderOpts,
) -> FileReport {
    opts.export_svg = true;
    process_drawing(path, dirs, font, file_idx, opts, true)
}

fn process_drawing(
    path: &Path,
    dirs: &OutDirs,
    font: &FontVec,
    file_idx: usize,
    mut opts: RenderOpts,
    export_svg: bool,
) -> FileReport {
    opts.export_svg = export_svg;
    let display_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("?")
        .to_string();
    let source = path.display().to_string();
    let stem = format!("f{file_idx:02}");

    let mut report = FileReport {
        source: source.clone(),
        display_name: display_name.clone(),
        ok: false,
        error: None,
        index: None,
        pages: Vec::new(),
        parse_ms: 0,
        render_ms: 0,
        comparison: None,
    };

    let t0 = Instant::now();
    let format = format_of(path);
    match format {
        CadFormat::Svg => {
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let tree = svg::read(path, Some(font))?;
                report.parse_ms = t0.elapsed().as_millis();
                let index = svg::index(&tree, &display_name, report.parse_ms);
                let counts = (index.entity_count, index.entity_count);
                report.index = Some(index);
                let tr = Instant::now();
                let rendered = svg::render(&tree, opts, export_svg)?;
                let page = write_page(dirs, &format!("{stem}-p00"), "Model", counts, rendered);
                report.render_ms = tr.elapsed().as_millis();
                page
            }));
            record_page(&mut report, "Model", result);
        }
        CadFormat::Dwg | CadFormat::Dxf => {
            let doc = match read_document(path, format) {
                Ok(doc) => doc,
                Err(e) => {
                    report.error = Some(e);
                    return report;
                }
            };
            report.parse_ms = t0.elapsed().as_millis();
            report.index = Some(extract_with_format(&doc, format, &display_name, report.parse_ms));

            let tr = Instant::now();
            let pages = build_pages(&doc, font);
            for (pi, page) in pages.iter().enumerate() {
                let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    let rendered = render_page_with_svg(page, opts, export_svg)?;
                    let prim_count = page.prims.len()
                        + page.overlays.iter().map(|o| o.prims.len()).sum::<usize>();
                    write_page(
                        dirs,
                        &format!("{stem}-p{pi:02}"),
                        &page.name,
                        (page.entity_count, prim_count),
                        rendered,
                    )
                }));
                record_page(&mut report, &page.name, result);
            }
            report.render_ms = tr.elapsed().as_millis();
        }
        CadFormat::Step => {
            dispatch_module(
                &mut report,
                t0,
                || step::process_file(path, format, &stem, dirs, Some(font), &opts),
            );
        }
        CadFormat::KicadPcb | CadFormat::KicadSch | CadFormat::Gerber | CadFormat::Drill => {
            dispatch_module(
                &mut report,
                t0,
                || pcb::process_file(path, format, &stem, dirs, Some(font), &opts),
            );
        }
        CadFormat::Stl | CadFormat::ThreeMf | CadFormat::Obj | CadFormat::Gcode => {
            dispatch_module(
                &mut report,
                t0,
                || print3d::process_file(path, format, &stem, dirs, Some(font), &opts),
            );
        }
    }
    report.ok = !report.pages.is_empty();
    report
}

fn dispatch_module(
    report: &mut FileReport,
    t0: Instant,
    run: impl FnOnce() -> Result<(IndexDoc, Vec<PageImage>), String>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(run));
    let total_ms = t0.elapsed().as_millis();
    match result {
        Ok(Ok((index, pages))) => {
            report.parse_ms = index.parse_ms;
            report.render_ms = total_ms.saturating_sub(index.parse_ms);
            report.index = Some(index);
            report.pages = pages;
        }
        Ok(Err(error)) => {
            report.parse_ms = total_ms;
            report.error = Some(error);
        }
        Err(_) => {
            report.parse_ms = total_ms;
            report.error = Some("process: parser/renderer panicked (caught)".to_string());
        }
    }
}

fn record_page(
    report: &mut FileReport,
    name: &str,
    result: std::thread::Result<Result<PageImage, String>>,
) {
    match result {
        Ok(Ok(page)) => report.pages.push(page),
        Ok(Err(error)) => report.error = Some(format!("render {name}: {error}")),
        Err(_) => report.error = Some(format!("render {name}: panicked (caught)")),
    }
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
fn write_tiles(dirs: &OutDirs, stem: &str, raster: &crate::render::Raster) -> Vec<TileRef> {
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

/// Build a metadata index without rasterizing the file.
pub fn index_to_json(path: &Path) -> Result<IndexDoc, String> {
    let t0 = Instant::now();
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("?");
    let format = format_of(path);
    match format {
        CadFormat::Svg => {
            let tree = svg::read(path, None)?;
            Ok(svg::index(&tree, name, t0.elapsed().as_millis()))
        }
        CadFormat::Dwg | CadFormat::Dxf => {
            let doc = read_document(path, format)?;
            Ok(extract_with_format(&doc, format, name, t0.elapsed().as_millis()))
        }
        CadFormat::Step => std::panic::catch_unwind(AssertUnwindSafe(|| step::index_file(path, format)))
            .unwrap_or_else(|_| Err("index: STEP parser panicked (caught)".to_string())),
        CadFormat::KicadPcb | CadFormat::KicadSch | CadFormat::Gerber | CadFormat::Drill => {
            std::panic::catch_unwind(AssertUnwindSafe(|| pcb::index_file(path, format)))
                .unwrap_or_else(|_| Err("index: PCB parser panicked (caught)".to_string()))
        }
        CadFormat::Stl | CadFormat::ThreeMf | CadFormat::Obj | CadFormat::Gcode => {
            std::panic::catch_unwind(AssertUnwindSafe(|| print3d::index_file(path, format)))
                .unwrap_or_else(|_| Err("index: 3D print parser panicked (caught)".to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_all_supported_formats_by_content() {
        assert_eq!(detect_format(b"AC1032\0\0\0"), Some(CadFormat::Dwg));
        assert_eq!(detect_format(b"0\nSECTION\n2\nHEADER\n"), Some(CadFormat::Dxf));
        assert_eq!(detect_format(b"AutoCAD Binary DXF\r\n\x1a\0"), Some(CadFormat::Dxf));
        assert_eq!(detect_format(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"), Some(CadFormat::Svg));
        assert_eq!(
            detect_format(b"ISO-10303-21;\nHEADER;\nFILE_SCHEMA(('AUTOMOTIVE_DESIGN'));\n"),
            Some(CadFormat::Step)
        );
        assert_eq!(
            detect_format(b"(kicad_pcb (version 20221018) (generator pcbnew)\n"),
            Some(CadFormat::KicadPcb)
        );
        assert_eq!(
            detect_format(b"(kicad_sch (version 20230121) (generator eeschema)\n"),
            Some(CadFormat::KicadSch)
        );
        assert_eq!(
            detect_format(b"G04 KiCad Gerber*\n%FSLAX46Y46*%\n%MOMM*%\n%ADD10C,0.25*%\n"),
            Some(CadFormat::Gerber)
        );
        assert_eq!(
            detect_format(b"%FSLAX25Y25*%\n%MOIN*%\n"),
            Some(CadFormat::Gerber)
        );
        assert_eq!(
            detect_format(b"M48\nMETRIC,TZ\nT01C0.800\n%\n"),
            Some(CadFormat::Drill)
        );
        assert_eq!(
            detect_format(b"M48\nINCH\nT01C0.032\n%\n"),
            Some(CadFormat::Drill)
        );
        assert_eq!(
            detect_format(b"solid cube\n  facet normal 0 0 1\n"),
            Some(CadFormat::Stl)
        );
        assert_eq!(
            detect_format(b"solid\ttinysphere_withhole\n  facet normal 0 0 1\n"),
            Some(CadFormat::Stl)
        );
        assert_eq!(
            detect_format(b"G04 Unwrapped*%FSLAX24Y24*%%MOIN*%%ADD10C,0.01*%"),
            Some(CadFormat::Gerber)
        );
        assert_eq!(
            detect_format(b"PK\x03\x04\x14\x00\x00\x003D/3dmodel.model"),
            Some(CadFormat::ThreeMf)
        );
        assert_eq!(
            detect_format(b";FLAVOR:Marlin\n;TIME:1234\nG28\n"),
            Some(CadFormat::Gcode)
        );
        assert_eq!(
            detect_format(b"; generated by PrusaSlicer 2.7.0\nM104 S210\n"),
            Some(CadFormat::Gcode)
        );
        assert_eq!(
            detect_format(b"G1 X10.0 Y20.0 E0.15 F1200\n"),
            Some(CadFormat::Gcode)
        );

        // Non-CAD files must return None
        assert_eq!(detect_format(b"<html><body>Sign in</body></html>"), None);
        assert_eq!(detect_format(b"%PDF-1.7\n"), None);
        assert_eq!(detect_format(b"PK\x03\x04generic-zip-without-3mf"), None);
        assert_eq!(detect_format(b""), None);
    }

    #[test]
    fn format_of_falls_back_to_extensions() {
        let dir = tempfile::tempdir().unwrap();

        // 3MF ZIP without 3dmodel.model in first bytes -> resolved via .3mf extension
        let f_3mf = dir.path().join("part.3mf");
        std::fs::write(&f_3mf, b"PK\x03\x04\x14\x00\x00\x00[Content_Types].xml").unwrap();
        assert_eq!(format_of(&f_3mf), CadFormat::ThreeMf);

        // Binary STL (contains NUL bytes, no "solid " prefix) -> resolved via .stl extension
        let f_stl = dir.path().join("mesh.stl");
        let mut bin_stl = vec![0u8; 84];
        bin_stl[..8].copy_from_slice(b"bin-mesh");
        std::fs::write(&f_stl, &bin_stl).unwrap();
        assert_eq!(format_of(&f_stl), CadFormat::Stl);

        // OBJ -> resolved via .obj extension
        let f_obj = dir.path().join("bracket.obj");
        std::fs::write(&f_obj, b"# Wavefront OBJ\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        assert_eq!(format_of(&f_obj), CadFormat::Obj);

        // G-code with generic comments -> resolved via .gco extension
        let f_gco = dir.path().join("job.gco");
        std::fs::write(&f_gco, b"; custom comment only\n").unwrap();
        assert_eq!(format_of(&f_gco), CadFormat::Gcode);

        // Content wins over wrong extension (STEP saved as .dwg)
        let f_step_wrong = dir.path().join("misnamed.dwg");
        std::fs::write(&f_step_wrong, b"ISO-10303-21;\nHEADER;\n").unwrap();
        assert_eq!(format_of(&f_step_wrong), CadFormat::Step);
    }

    #[test]
    fn all_documented_extensions_are_supported() {
        let exts = [
            "dwg", "dxf", "svg", "step", "stp", "kicad_pcb", "kicad_sch",
            "gbr", "gtl", "gbl", "gts", "gbs", "gto", "gbo", "gm1", "gko",
            "drl", "xln", "stl", "3mf", "obj", "gcode", "gco",
        ];
        for ext in exts {
            assert!(
                CadFormat::is_supported_extension(ext),
                "expected extension .{ext} to be supported"
            );
            assert!(
                CadFormat::is_supported_extension(&ext.to_ascii_uppercase()),
                "expected uppercase .{ext} to be supported"
            );
        }
        assert!(!CadFormat::is_supported_extension("txt"));
        assert!(!CadFormat::is_supported_extension("pdf"));
    }
}
