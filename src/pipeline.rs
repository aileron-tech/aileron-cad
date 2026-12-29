//! Orchestrate the format adapters for previews and metadata-only requests.
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::time::Instant;

use ab_glyph::FontVec;

use crate::format::CadFormat;
use crate::input::{format_of, read_document};
use crate::metadata::{extract_with_format, IndexDoc};
use crate::output::{write_page, FileReport, OutDirs, PageImage};
use crate::pages::build_pages;
use crate::render::{render_page_with_svg, RenderOpts};
use crate::{pcb, print3d, step, svg};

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
            report.index = Some(extract_with_format(
                &doc,
                format,
                &display_name,
                report.parse_ms,
            ));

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
            dispatch_module(&mut report, t0, || {
                step::process_file(path, format, &stem, dirs, Some(font), &opts)
            });
        }
        CadFormat::KicadPcb | CadFormat::KicadSch | CadFormat::Gerber | CadFormat::Drill => {
            dispatch_module(&mut report, t0, || {
                pcb::process_file(path, format, &stem, dirs, Some(font), &opts)
            });
        }
        CadFormat::Stl | CadFormat::ThreeMf | CadFormat::Obj | CadFormat::Gcode => {
            dispatch_module(&mut report, t0, || {
                print3d::process_file(path, format, &stem, dirs, Some(font), &opts)
            });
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
            Ok(extract_with_format(
                &doc,
                format,
                name,
                t0.elapsed().as_millis(),
            ))
        }
        CadFormat::Step => {
            std::panic::catch_unwind(AssertUnwindSafe(|| step::index_file(path, format)))
                .unwrap_or_else(|_| Err("index: STEP parser panicked (caught)".to_string()))
        }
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
