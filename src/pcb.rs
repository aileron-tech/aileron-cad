//! PCB & Electronics ingestion: KiCad PCB (`.kicad_pcb`), KiCad Schematic (`.kicad_sch`),
//! Gerber RS-274X (`.gbr`, `.gtl`, `.gbl`, `.gts`, `.gbs`, `.gto`, `.gbo`, `.gm1`, `.gko`),
//! and Excellon Drill (`.drl`, `.xln`).
//!
//! Pure-Rust S-expression, RS-274X, and Excellon parsers producing structured `PcbMeta`,
//! high-contrast `tiny_skia` PNG previews, optional vector SVG (`--svg`), and
//! coordinate-indexed `RenderedLabel`s via `crate::write_raster_page`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::PI;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use ab_glyph::FontVec;
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

use crate::format::CadFormat;
use crate::metadata::{BomEntryMeta, DrillToolMeta, IndexDoc, LayoutMeta, PcbFootprintMeta, PcbMeta};
use crate::model::{Aff, P};
use crate::output::{write_raster_page, OutDirs, PageImage};
use crate::render::{RenderOpts, RenderedLabel};
use crate::text::text_contours;

const MAX_TEXT_SAMPLES: usize = 60;

// ============================================================================
// Public entrypoints
// ============================================================================

/// Parse a PCB / Schematic / Gerber / Excellon file, extract structured `PcbMeta`,
/// render layered PNG previews (+ optional SVG when `opts.export_svg` is set) and
/// crisp position-referenced labels into `dirs`.
pub fn process_file(
    path: &Path,
    format: CadFormat,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<(IndexDoc, Vec<PageImage>), String> {
    let t0 = Instant::now();
    let display_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("?")
        .to_string();
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read {}: {e}", path.display()))?;

    match format {
        CadFormat::KicadPcb => {
            let board = parse_kicad_pcb(&raw)?;
            let parse_ms = t0.elapsed().as_millis();
            let index = build_kicad_pcb_index(&board, &display_name, parse_ms);
            let pages = render_kicad_pcb(&board, &display_name, stem, dirs, font, opts)?;
            Ok((index, pages))
        }
        CadFormat::KicadSch => {
            let sch = parse_kicad_sch(&raw)?;
            let parse_ms = t0.elapsed().as_millis();
            let index = build_kicad_sch_index(&sch, &display_name, parse_ms);
            let pages = render_kicad_sch(&sch, &display_name, stem, dirs, font, opts)?;
            Ok((index, pages))
        }
        CadFormat::Gerber => {
            let gerber = parse_gerber(&raw, &display_name)?;
            let parse_ms = t0.elapsed().as_millis();
            let index = build_gerber_index(&gerber, &display_name, parse_ms);
            let pages = render_gerber(&gerber, &display_name, stem, dirs, font, opts)?;
            Ok((index, pages))
        }
        CadFormat::Drill => {
            let drill = parse_excellon(&raw)?;
            let parse_ms = t0.elapsed().as_millis();
            let index = build_drill_index(&drill, &display_name, parse_ms);
            let pages = render_drill(&drill, &display_name, stem, dirs, font, opts)?;
            Ok((index, pages))
        }
        other => Err(format!(
            "{}: {} is not a PCB/electronics format",
            path.display(),
            other.display_name()
        )),
    }
}

/// Build a metadata `IndexDoc` for a PCB / Schematic / Gerber / Drill file without rasterizing pages.
pub fn index_file(path: &Path, format: CadFormat) -> Result<IndexDoc, String> {
    let t0 = Instant::now();
    let display_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("?")
        .to_string();
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read {}: {e}", path.display()))?;

    match format {
        CadFormat::KicadPcb => {
            let board = parse_kicad_pcb(&raw)?;
            Ok(build_kicad_pcb_index(&board, &display_name, t0.elapsed().as_millis()))
        }
        CadFormat::KicadSch => {
            let sch = parse_kicad_sch(&raw)?;
            Ok(build_kicad_sch_index(&sch, &display_name, t0.elapsed().as_millis()))
        }
        CadFormat::Gerber => {
            let gerber = parse_gerber(&raw, &display_name)?;
            Ok(build_gerber_index(&gerber, &display_name, t0.elapsed().as_millis()))
        }
        CadFormat::Drill => {
            let drill = parse_excellon(&raw)?;
            Ok(build_drill_index(&drill, &display_name, t0.elapsed().as_millis()))
        }
        other => Err(format!(
            "{}: {} is not a PCB/electronics format",
            path.display(),
            other.display_name()
        )),
    }
}

// ============================================================================
// Shared 2D geometry & dual Raster/SVG canvas
// ============================================================================

#[derive(Debug, Clone, Copy, Default)]
struct BBox2 {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    valid: bool,
}

impl BBox2 {
    fn empty() -> Self {
        Self {
            min_x: f64::INFINITY,
            min_y: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            max_y: f64::NEG_INFINITY,
            valid: false,
        }
    }

    fn include(&mut self, x: f64, y: f64) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        if !self.valid {
            self.min_x = x;
            self.max_x = x;
            self.min_y = y;
            self.max_y = y;
            self.valid = true;
        } else {
            self.min_x = self.min_x.min(x);
            self.max_x = self.max_x.max(x);
            self.min_y = self.min_y.min(y);
            self.max_y = self.max_y.max(y);
        }
    }

    fn include_circle(&mut self, cx: f64, cy: f64, r: f64) {
        let r = r.abs();
        self.include(cx - r, cy - r);
        self.include(cx + r, cy + r);
    }

    fn width(&self) -> f64 {
        if self.valid {
            (self.max_x - self.min_x).max(0.0)
        } else {
            0.0
        }
    }

    fn height(&self) -> f64 {
        if self.valid {
            (self.max_y - self.min_y).max(0.0)
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Viewport2d {
    scale: f64,
    tx: f64,
    ty: f64,
    flip_y: bool,
}

impl Viewport2d {
    fn fit(
        bbox: BBox2,
        vx: f32,
        vy: f32,
        vw: f32,
        vh: f32,
        pad_px: f32,
        flip_y: bool,
    ) -> Self {
        let bw = bbox.width().max(1e-3);
        let bh = bbox.height().max(1e-3);
        let avail_w = (vw - 2.0 * pad_px).max(16.0) as f64;
        let avail_h = (vh - 2.0 * pad_px).max(16.0) as f64;
        let scale = (avail_w / bw).min(avail_h / bh).max(1e-6);
        let used_w = bw * scale;
        let used_h = bh * scale;
        let ox = vx as f64 + (vw as f64 - used_w) * 0.5;
        let oy = vy as f64 + (vh as f64 - used_h) * 0.5;
        let tx = ox - bbox.min_x * scale;
        let ty = if flip_y {
            oy + bbox.max_y * scale
        } else {
            oy - bbox.min_y * scale
        };
        Self { scale, tx, ty, flip_y }
    }

    #[inline]
    fn map(&self, x: f64, y: f64) -> (f32, f32) {
        let sx = x * self.scale + self.tx;
        let sy = if self.flip_y {
            -y * self.scale + self.ty
        } else {
            y * self.scale + self.ty
        };
        (sx as f32, sy as f32)
    }

    #[inline]
    fn scale_len(&self, v: f64) -> f32 {
        (v.abs() * self.scale) as f32
    }
}

/// Dual tiny-skia raster + optional vector SVG canvas.
struct Canvas2d {
    pixmap: Pixmap,
    svg: Option<String>,
    labels: Vec<RenderedLabel>,
    prim_count: usize,
}

impl Canvas2d {
    fn new(width: u32, height: u32, bg: (u8, u8, u8), export_svg: bool) -> Result<Self, String> {
        let mut pixmap =
            Pixmap::new(width, height).ok_or_else(|| "failed to allocate PCB pixmap".to_string())?;
        pixmap.fill(Color::from_rgba8(bg.0, bg.1, bg.2, 255));
        let bg_hex = format!("#{:02x}{:02x}{:02x}", bg.0, bg.1, bg.2);
        let svg = export_svg.then(|| crate::svg::start(width, height, &bg_hex));
        Ok(Self { pixmap, svg, labels: Vec::new(), prim_count: 0 })
    }

    fn finish(mut self) -> (Pixmap, Vec<RenderedLabel>, Option<String>, usize) {
        if let Some(ref mut s) = self.svg {
            s.push_str("</svg>");
        }
        (self.pixmap, self.labels, self.svg, self.prim_count)
    }

    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgba: (u8, u8, u8, u8)) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
            let path = PathBuilder::from_rect(rect);
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgba.0, rgba.1, rgba.2, rgba.3);
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(ref mut svg) = self.svg {
            let op = rgba.3 as f32 / 255.0;
            if rgba.3 == 255 {
                let _ = write!(
                    svg,
                    r##"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" fill="#{:02x}{:02x}{:02x}"/>"##,
                    rgba.0, rgba.1, rgba.2
                );
            } else {
                let _ = write!(
                    svg,
                    r##"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" fill="#{:02x}{:02x}{:02x}" fill-opacity="{op:.2}"/>"##,
                    rgba.0, rgba.1, rgba.2
                );
            }
        }
        self.prim_count += 1;
    }

    fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: (u8, u8, u8), width: f32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
            let path = PathBuilder::from_rect(rect);
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, 255);
            paint.anti_alias = true;
            let stroke = Stroke { width: width.max(0.5), ..Default::default() };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        if let Some(ref mut svg) = self.svg {
            let _ = write!(
                svg,
                r##"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" fill="none" stroke="#{:02x}{:02x}{:02x}" stroke-width="{width:.2}"/>"##,
                rgb.0, rgb.1, rgb.2
            );
        }
        self.prim_count += 1;
    }

    fn stroke_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        rgb: (u8, u8, u8),
        width: f32,
    ) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, 255);
            paint.anti_alias = true;
            let stroke = Stroke {
                width: width.max(0.5),
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        if let Some(ref mut svg) = self.svg {
            let _ = write!(
                svg,
                r##"<line x1="{x0:.1}" y1="{y0:.1}" x2="{x1:.1}" y2="{y1:.1}" stroke="#{:02x}{:02x}{:02x}" stroke-width="{:.2}" stroke-linecap="round"/>"##,
                rgb.0,
                rgb.1,
                rgb.2,
                width.max(0.5)
            );
        }
        self.prim_count += 1;
    }

    fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        closed: bool,
        rgb: (u8, u8, u8),
        width: f32,
    ) {
        if pts.len() < 2 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            pb.line_to(x, y);
        }
        if closed {
            pb.close();
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, 255);
            paint.anti_alias = true;
            let stroke = Stroke {
                width: width.max(0.5),
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        if let Some(ref mut svg) = self.svg {
            let tag = if closed { "polygon" } else { "polyline" };
            let _ = write!(
                svg,
                r##"<{tag} fill="none" stroke="#{:02x}{:02x}{:02x}" stroke-width="{:.2}" stroke-linecap="round" stroke-linejoin="round" points=""##,
                rgb.0,
                rgb.1,
                rgb.2,
                width.max(0.5)
            );
            for (i, &(x, y)) in pts.iter().enumerate() {
                if i > 0 {
                    svg.push(' ');
                }
                let _ = write!(svg, "{x:.1},{y:.1}");
            }
            svg.push_str(r#""/>"#);
        }
        self.prim_count += 1;
    }

    fn fill_polygon(&mut self, pts: &[(f32, f32)], rgba: (u8, u8, u8, u8)) {
        if pts.len() < 3 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            pb.line_to(x, y);
        }
        pb.close();
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgba.0, rgba.1, rgba.2, rgba.3);
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, FillRule::EvenOdd, Transform::identity(), None);
        }
        if let Some(ref mut svg) = self.svg {
            let op = rgba.3 as f32 / 255.0;
            if rgba.3 == 255 {
                let _ = write!(
                    svg,
                    r##"<polygon fill="#{:02x}{:02x}{:02x}" points=""##,
                    rgba.0, rgba.1, rgba.2
                );
            } else {
                let _ = write!(
                    svg,
                    r##"<polygon fill="#{:02x}{:02x}{:02x}" fill-opacity="{op:.2}" points=""##,
                    rgba.0, rgba.1, rgba.2
                );
            }
            for (i, &(x, y)) in pts.iter().enumerate() {
                if i > 0 {
                    svg.push(' ');
                }
                let _ = write!(svg, "{x:.1},{y:.1}");
            }
            svg.push_str(r#""/>"#);
        }
        self.prim_count += 1;
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgba: (u8, u8, u8, u8)) {
        let r = r.max(0.4);
        let mut pb = PathBuilder::new();
        pb.push_circle(cx, cy, r);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgba.0, rgba.1, rgba.2, rgba.3);
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(ref mut svg) = self.svg {
            let op = rgba.3 as f32 / 255.0;
            if rgba.3 == 255 {
                let _ = write!(
                    svg,
                    r##"<circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="#{:02x}{:02x}{:02x}"/>"##,
                    rgba.0, rgba.1, rgba.2
                );
            } else {
                let _ = write!(
                    svg,
                    r##"<circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="#{:02x}{:02x}{:02x}" fill-opacity="{op:.2}"/>"##,
                    rgba.0, rgba.1, rgba.2
                );
            }
        }
        self.prim_count += 1;
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: (u8, u8, u8), width: f32) {
        let r = r.max(0.4);
        let mut pb = PathBuilder::new();
        pb.push_circle(cx, cy, r);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, 255);
            paint.anti_alias = true;
            let stroke = Stroke { width: width.max(0.5), ..Default::default() };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        if let Some(ref mut svg) = self.svg {
            let _ = write!(
                svg,
                r##"<circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="none" stroke="#{:02x}{:02x}{:02x}" stroke-width="{:.2}"/>"##,
                rgb.0,
                rgb.1,
                rgb.2,
                width.max(0.5)
            );
        }
        self.prim_count += 1;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_label(
        &mut self,
        font: Option<&FontVec>,
        text: &str,
        x: f32,
        y: f32,
        size_px: f32,
        rgb: (u8, u8, u8),
        layer: &str,
    ) {
        let clean = text.trim();
        if clean.is_empty() {
            return;
        }
        if let Some(font) = font {
            let aff = Aff { a: 1.0, b: 0.0, c: 0.0, d: -1.0, e: x as f64, f: y as f64 };
            let contours = text_contours(font, clean, size_px as f64, P::new(0.0, 0.0), 0.0, &aff);
            let mut pb = PathBuilder::new();
            for c in &contours {
                if c.len() < 3 {
                    continue;
                }
                pb.move_to(c[0].x as f32, c[0].y as f32);
                for p in &c[1..] {
                    pb.line_to(p.x as f32, p.y as f32);
                }
                pb.close();
            }
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, 255);
                paint.anti_alias = true;
                self.pixmap
                    .fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
        if let Some(ref mut svg) = self.svg {
            let escaped = xml_escape(clean);
            let _ = write!(
                svg,
                r##"<text x="{x:.1}" y="{y:.1}" font-family="sans-serif" font-size="{size_px:.1}" fill="#{:02x}{:02x}{:02x}">{escaped}</text>"##,
                rgb.0, rgb.1, rgb.2
            );
        }
        self.labels.push(RenderedLabel {
            text: clean.to_string(),
            x,
            y,
            w: clean.chars().count() as f32 * size_px * 0.56,
            h: size_px,
            rot: 0.0,
            color: format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2),
            layer: layer.to_string(),
        });
    }

    fn draw_header(
        &mut self,
        font: Option<&FontVec>,
        title: &str,
        subtitle: &str,
        dark_theme: bool,
    ) -> f32 {
        let w = self.pixmap.width() as f32;
        let h = self.pixmap.height() as f32;
        let border = 12.0_f32;
        let header_h = (h * 0.072).clamp(46.0, 74.0);
        let title_sz = (header_h * 0.39).clamp(14.0, 26.0);
        let sub_sz = (header_h * 0.25).clamp(10.5, 16.5);

        let (hdr_bg, border_c, title_c, sub_c) = if dark_theme {
            ((30, 41, 59, 255), (71, 85, 105), (248, 250, 252), (148, 163, 184))
        } else {
            ((241, 245, 249, 255), (100, 116, 139), (15, 23, 42), (71, 85, 105))
        };

        self.fill_rect(border, border, w - 2.0 * border, header_h, hdr_bg);
        self.stroke_rect(border, border, w - 2.0 * border, h - 2.0 * border, border_c, 1.5);
        self.stroke_line(
            border,
            border + header_h,
            w - border,
            border + header_h,
            border_c,
            1.2,
        );
        self.draw_label(
            font,
            title,
            border + 14.0,
            border + title_sz + 7.0,
            title_sz,
            title_c,
            "TITLE",
        );
        if !subtitle.is_empty() {
            self.draw_label(
                font,
                subtitle,
                border + 14.0,
                border + header_h - 9.0,
                sub_sz,
                sub_c,
                "SUBTITLE",
            );
        }
        border + header_h
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Choose canvas dimensions from `opts` and content aspect ratio.
fn canvas_size(opts: &RenderOpts, aspect: f64, min_w: u32, min_h: u32) -> (u32, u32) {
    let aspect = aspect.clamp(0.45, 2.2);
    let long = opts.target_long.clamp(min_w.max(min_h) as f32, opts.max_side as f32);
    let (w, h) = if aspect >= 1.0 {
        (long as u32, (long / aspect as f32).round() as u32)
    } else {
        ((long * aspect as f32).round() as u32, long as u32)
    };
    (w.clamp(min_w, opts.max_side), h.clamp(min_h, opts.max_side))
}

/// Tessellate a 3-point circular arc (start, mid, end) into polyline points.
fn tessellate_arc_3pt(p0: (f64, f64), pm: (f64, f64), p1: (f64, f64), steps: usize) -> Vec<(f64, f64)> {
    let ax = p0.0;
    let ay = p0.1;
    let bx = pm.0;
    let by = pm.1;
    let cx = p1.0;
    let cy = p1.1;
    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() < 1e-9 {
        return vec![p0, pm, p1];
    }
    let a2 = ax * ax + ay * ay;
    let b2 = bx * bx + by * by;
    let c2 = cx * cx + cy * cy;
    let ux = (a2 * (by - cy) + b2 * (cy - ay) + c2 * (ay - by)) / d;
    let uy = (a2 * (cx - bx) + b2 * (ax - cx) + c2 * (bx - ax)) / d;
    let r = ((ax - ux).hypot(ay - uy)).max(1e-9);

    let ang0 = (ay - uy).atan2(ax - ux);
    let angm = (by - uy).atan2(bx - ux);
    let ang1 = (cy - uy).atan2(cx - ux);

    // Measure positive CCW sweep from ang0 to ang1 and ang0 to angm.
    let norm = |a: f64| -> f64 {
        let mut x = a % (2.0 * PI);
        if x < 0.0 {
            x += 2.0 * PI;
        }
        x
    };
    let ccw_m = norm(angm - ang0);
    let ccw_1 = norm(ang1 - ang0);
    let sweep = if ccw_m <= ccw_1 {
        ccw_1
    } else {
        -(2.0 * PI - ccw_1)
    };

    let n = steps.max(4);
    let mut pts = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let t = i as f64 / n as f64;
        let a = ang0 + sweep * t;
        pts.push((ux + r * a.cos(), uy + r * a.sin()));
    }
    pts
}

/// Natural sort key for reference designators like `R1`, `R2`, `R10`.
fn ref_sort_key(s: &str) -> (String, u64, String) {
    let prefix_end = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
    let prefix = s[..prefix_end].to_string();
    let rest = &s[prefix_end..];
    let num_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    let num = rest[..num_end].parse::<u64>().unwrap_or(u64::MAX);
    (prefix, num, rest[num_end..].to_string())
}

fn build_bom(footprints: &[PcbFootprintMeta]) -> Vec<BomEntryMeta> {
    let mut groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for fp in footprints {
        let r = fp.reference.trim();
        if r.is_empty() || r.starts_with('#') {
            continue;
        }
        groups
            .entry((fp.value.clone(), fp.footprint.clone()))
            .or_default()
            .push(r.to_string());
    }
    let mut bom: Vec<BomEntryMeta> = groups
        .into_iter()
        .map(|((value, footprint), mut refs)| {
            refs.sort_by_key(|r| ref_sort_key(r));
            let quantity = refs.len();
            BomEntryMeta { value, footprint, quantity, references: refs }
        })
        .collect();
    bom.sort_by(|a, b| {
        b.quantity
            .cmp(&a.quantity)
            .then_with(|| a.value.cmp(&b.value))
            .then_with(|| a.footprint.cmp(&b.footprint))
    });
    bom
}

fn push_unique_sample(s: &str, samples: &mut Vec<String>, seen: &mut BTreeSet<String>) {
    let t = s.trim();
    if t.is_empty() || samples.len() >= MAX_TEXT_SAMPLES {
        return;
    }
    if seen.insert(t.to_string()) {
        samples.push(t.to_string());
    }
}

// ============================================================================
// S-expression parser (KiCad 6/7/8/9/10)
// ============================================================================

#[derive(Debug, Clone)]
enum SExpr {
    Atom(String),
    Str(String),
    List(Vec<SExpr>),
}

impl SExpr {
    fn tag(&self) -> Option<&str> {
        match self {
            SExpr::List(items) => items.first().and_then(|e| e.as_str()),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            SExpr::Atom(s) | SExpr::Str(s) => Some(s.as_str()),
            SExpr::List(_) => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        self.as_str()?.parse::<f64>().ok()
    }

    fn as_i64(&self) -> Option<i64> {
        self.as_str()?.parse::<i64>().ok()
    }

    fn children(&self) -> &[SExpr] {
        match self {
            SExpr::List(items) => items.as_slice(),
            _ => &[],
        }
    }

    fn arg_str(&self, idx: usize) -> Option<&str> {
        self.children().get(idx).and_then(|e| e.as_str())
    }

    fn arg_f64(&self, idx: usize) -> Option<f64> {
        self.children().get(idx).and_then(|e| e.as_f64())
    }

    fn find_child<'a>(&'a self, tag: &str) -> Option<&'a SExpr> {
        self.children().iter().skip(1).find(|c| c.tag() == Some(tag))
    }

    fn find_all<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a SExpr> + 'a {
        self.children().iter().skip(1).filter(move |c| c.tag() == Some(tag))
    }
}

/// Iterative (stack-safe) S-expression parser for KiCad PCB & Schematic files.
fn parse_sexpr(input: &str) -> Result<SExpr, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<Vec<SExpr>> = Vec::new();
    let mut roots: Vec<SExpr> = Vec::new();

    // Skip UTF-8 BOM if present.
    if input.starts_with('\u{feff}') {
        i = 3;
    }

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b';' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            stack.push(Vec::new());
            i += 1;
            continue;
        }
        if b == b')' {
            let list = stack
                .pop()
                .ok_or_else(|| format!("sexpr: unexpected ')' at byte {i}"))?;
            let node = SExpr::List(list);
            if let Some(parent) = stack.last_mut() {
                parent.push(node);
            } else {
                roots.push(node);
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < len {
                let c = bytes[i];
                if c == b'\\' && i + 1 < len {
                    i += 1;
                    match bytes[i] {
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        other => s.push(other as char),
                    }
                    i += 1;
                } else if c == b'"' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    // Advance by full UTF-8 character.
                    let ch = input[i..].chars().next().unwrap();
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            if !closed {
                return Err("sexpr: unterminated quoted string".into());
            }
            let node = SExpr::Str(s);
            if let Some(parent) = stack.last_mut() {
                parent.push(node);
            } else {
                roots.push(node);
            }
            continue;
        }

        // Unquoted atom
        let start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'(' | b')' | b'"')
        {
            i += 1;
        }
        let atom = SExpr::Atom(input[start..i].to_string());
        if let Some(parent) = stack.last_mut() {
            parent.push(atom);
        } else {
            roots.push(atom);
        }
    }

    if !stack.is_empty() {
        return Err(format!("sexpr: {} unclosed '('", stack.len()));
    }
    roots
        .into_iter()
        .next()
        .ok_or_else(|| "sexpr: empty input".to_string())
}

fn parse_xy(node: &SExpr) -> Option<(f64, f64)> {
    Some((node.arg_f64(1)?, node.arg_f64(2)?))
}

fn parse_at(node: &SExpr) -> Option<(f64, f64, f64)> {
    let x = node.arg_f64(1)?;
    let y = node.arg_f64(2)?;
    let rot = node.arg_f64(3).unwrap_or(0.0);
    Some((x, y, rot))
}

fn parse_pts(node: &SExpr) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for ch in node.children().iter().skip(1) {
        if ch.tag() == Some("xy") {
            if let Some(pt) = parse_xy(ch) {
                out.push(pt);
            }
        }
    }
    out
}

fn parse_stroke_width(node: &SExpr, default_w: f64) -> f64 {
    if let Some(stroke) = node.find_child("stroke") {
        if let Some(w) = stroke.find_child("width").and_then(|c| c.arg_f64(1)) {
            return w;
        }
    }
    if let Some(w) = node.find_child("width").and_then(|c| c.arg_f64(1)) {
        return w;
    }
    default_w
}

// ============================================================================
// 1. KiCad PCB (`.kicad_pcb`)
// ============================================================================

#[derive(Debug, Clone)]
enum PcbGraphic {
    Line { p0: (f64, f64), p1: (f64, f64), width: f64, layer: String },
    Rect { p0: (f64, f64), p1: (f64, f64), width: f64, fill: bool, layer: String },
    Arc { p0: (f64, f64), pm: (f64, f64), p1: (f64, f64), width: f64, layer: String },
    Circle { center: (f64, f64), radius: f64, width: f64, fill: bool, layer: String },
    Poly { pts: Vec<(f64, f64)>, width: f64, fill: bool, layer: String },
}

#[derive(Debug, Clone)]
struct PcbSegment {
    p0: (f64, f64),
    p1: (f64, f64),
    width: f64,
    layer: String,
}

#[derive(Debug, Clone)]
struct PcbArcTrack {
    p0: (f64, f64),
    pm: (f64, f64),
    p1: (f64, f64),
    width: f64,
    layer: String,
}

#[derive(Debug, Clone)]
struct PcbVia {
    x: f64,
    y: f64,
    size: f64,
    drill: f64,
}

#[derive(Debug, Clone)]
struct PcbZone {
    layer: String,
    polygons: Vec<Vec<(f64, f64)>>,
}

#[derive(Debug, Clone)]
struct PcbPad {
    kind: String,  // smd, thru_hole, np_thru_hole, connect
    shape: String, // rect, circle, oval, roundrect, trapezoid, custom
    x: f64,        // board-space x (mm)
    y: f64,        // board-space y (mm)
    rot_deg: f64,  // board-space angle (deg)
    w: f64,
    h: f64,
    drill: f64,
    roundrect_ratio: f64,
    layers: Vec<String>,
    custom_polys: Vec<Vec<(f64, f64)>>,
}

#[derive(Debug, Clone)]
struct PcbFootprint {
    meta: PcbFootprintMeta,
    ref_pos: (f64, f64),
    pads: Vec<PcbPad>,
    graphics: Vec<PcbGraphic>,
}

#[derive(Debug, Clone)]
struct KicadBoard {
    version: String,
    title: Option<String>,
    thickness_mm: Option<f64>,
    layers: Vec<String>,
    copper_layers: usize,
    nets: Vec<String>,
    graphics: Vec<PcbGraphic>,
    segments: Vec<PcbSegment>,
    arcs: Vec<PcbArcTrack>,
    vias: Vec<PcbVia>,
    zones: Vec<PcbZone>,
    footprints: Vec<PcbFootprint>,
    board_bbox: BBox2,
    edge_bbox: BBox2,
}

/// Transform a footprint-local point `(lx, ly)` into KiCad board coordinates.
/// KiCad PCB uses Y-down coordinates with CCW screen rotation:
/// `x = fx + lx * cos(a) + ly * sin(a)`, `y = fy - lx * sin(a) + ly * cos(a)`.
#[inline]
fn kicad_fp_to_board(fx: f64, fy: f64, rot_deg: f64, lx: f64, ly: f64) -> (f64, f64) {
    let rad = rot_deg.to_radians();
    let (s, c) = rad.sin_cos();
    (fx + lx * c + ly * s, fy - lx * s + ly * c)
}

fn collect_inline_net(node: &SExpr, net_table: &HashMap<i64, String>, nets: &mut BTreeSet<String>) {
    if let Some(net_node) = node.find_child("net") {
        let ch = net_node.children();
        if ch.len() == 2 {
            // KiCad 9/10 inline named net `(net "VCC")` OR KiCad 6/7/8 numeric `(net 1)`
            match &ch[1] {
                SExpr::Str(name) => {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() {
                        nets.insert(trimmed.to_string());
                    }
                }
                SExpr::Atom(tok) => {
                    if let Ok(id) = tok.parse::<i64>() {
                        if let Some(name) = net_table.get(&id) {
                            if !name.is_empty() {
                                nets.insert(name.clone());
                            }
                        }
                    } else if !tok.is_empty() {
                        nets.insert(tok.clone());
                    }
                }
                _ => {}
            }
        } else if ch.len() >= 3 {
            // KiCad 6/7/8 pad/segment `(net 1 "GND")`
            if let Some(name) = ch[2].as_str() {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    nets.insert(trimmed.to_string());
                }
            }
        }
    }
    if let Some(nn) = node.find_child("net_name").and_then(|c| c.arg_str(1)) {
        let trimmed = nn.trim();
        if !trimmed.is_empty() {
            nets.insert(trimmed.to_string());
        }
    }
}

fn parse_kicad_pcb(raw: &str) -> Result<KicadBoard, String> {
    let root = parse_sexpr(raw)?;
    if root.tag() != Some("kicad_pcb") {
        return Err("kicad_pcb: root element is not (kicad_pcb ...)".into());
    }

    let raw_ver = root
        .find_child("version")
        .and_then(|c| c.arg_str(1))
        .unwrap_or("unknown");
    let gen_ver = root
        .find_child("generator_version")
        .and_then(|c| c.arg_str(1));
    let version = match gen_ver {
        Some(gv) => format!("KiCad {gv} ({raw_ver})"),
        None => format!("KiCad ({raw_ver})"),
    };

    let thickness_mm = root
        .find_child("general")
        .and_then(|g| g.find_child("thickness"))
        .and_then(|t| t.arg_f64(1));

    let title = root
        .find_child("title_block")
        .and_then(|tb| tb.find_child("title"))
        .and_then(|t| t.arg_str(1))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut layers = Vec::new();
    let mut copper_layers = 0usize;
    if let Some(layer_node) = root.find_child("layers") {
        for item in layer_node.children().iter().skip(1) {
            if let Some(name) = item.arg_str(1) {
                layers.push(name.to_string());
                if name.ends_with(".Cu") {
                    copper_layers += 1;
                }
            }
        }
    }

    // Pass 1: top-level numeric net table (KiCad 6/7/8)
    let mut net_table: HashMap<i64, String> = HashMap::new();
    let mut net_set: BTreeSet<String> = BTreeSet::new();
    for node in root.find_all("net") {
        let ch = node.children();
        if ch.len() >= 3 {
            if let (Some(id), Some(name)) = (ch[1].as_i64(), ch[2].as_str()) {
                let trimmed = name.trim();
                net_table.insert(id, trimmed.to_string());
                if !trimmed.is_empty() {
                    net_set.insert(trimmed.to_string());
                }
            }
        } else if ch.len() == 2 {
            if let Some(name) = ch[1].as_str() {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    net_set.insert(trimmed.to_string());
                }
            }
        }
    }

    let mut graphics = Vec::new();
    let mut segments = Vec::new();
    let mut arcs = Vec::new();
    let mut vias = Vec::new();
    let mut zones = Vec::new();
    let mut footprints = Vec::new();
    let mut board_bbox = BBox2::empty();
    let mut edge_bbox = BBox2::empty();

    for ch in root.children().iter().skip(1) {
        let Some(tag) = ch.tag() else { continue };
        match tag {
            "gr_line" | "gr_rect" | "gr_arc" | "gr_circle" | "gr_poly" => {
                if let Some(g) = parse_pcb_graphic(ch, tag, None) {
                    let is_edge = graphic_layer(&g) == "Edge.Cuts";
                    include_graphic_bbox(&g, &mut board_bbox);
                    if is_edge {
                        include_graphic_bbox(&g, &mut edge_bbox);
                    }
                    graphics.push(g);
                }
            }
            "segment" => {
                collect_inline_net(ch, &net_table, &mut net_set);
                if let (Some(s), Some(e)) = (
                    ch.find_child("start").and_then(parse_xy),
                    ch.find_child("end").and_then(parse_xy),
                ) {
                    let width = ch.find_child("width").and_then(|c| c.arg_f64(1)).unwrap_or(0.25);
                    let layer = ch
                        .find_child("layer")
                        .and_then(|c| c.arg_str(1))
                        .unwrap_or("F.Cu")
                        .to_string();
                    board_bbox.include(s.0, s.1);
                    board_bbox.include(e.0, e.1);
                    segments.push(PcbSegment { p0: s, p1: e, width, layer });
                }
            }
            "arc" => {
                collect_inline_net(ch, &net_table, &mut net_set);
                if let (Some(s), Some(m), Some(e)) = (
                    ch.find_child("start").and_then(parse_xy),
                    ch.find_child("mid").and_then(parse_xy),
                    ch.find_child("end").and_then(parse_xy),
                ) {
                    let width = ch.find_child("width").and_then(|c| c.arg_f64(1)).unwrap_or(0.25);
                    let layer = ch
                        .find_child("layer")
                        .and_then(|c| c.arg_str(1))
                        .unwrap_or("F.Cu")
                        .to_string();
                    for p in [s, m, e] {
                        board_bbox.include(p.0, p.1);
                    }
                    arcs.push(PcbArcTrack { p0: s, pm: m, p1: e, width, layer });
                }
            }
            "via" => {
                collect_inline_net(ch, &net_table, &mut net_set);
                if let Some((x, y, _)) = ch.find_child("at").and_then(parse_at) {
                    let size = ch.find_child("size").and_then(|c| c.arg_f64(1)).unwrap_or(0.8);
                    let drill = ch.find_child("drill").and_then(|c| c.arg_f64(1)).unwrap_or(0.4);
                    board_bbox.include_circle(x, y, size * 0.5);
                    vias.push(PcbVia { x, y, size, drill });
                }
            }
            "zone" => {
                collect_inline_net(ch, &net_table, &mut net_set);
                let default_layer = ch
                    .find_child("layer")
                    .and_then(|c| c.arg_str(1))
                    .unwrap_or("F.Cu")
                    .to_string();
                let mut by_layer: BTreeMap<String, Vec<Vec<(f64, f64)>>> = BTreeMap::new();
                for fp in ch.find_all("filled_polygon") {
                    let lay = fp
                        .find_child("layer")
                        .and_then(|c| c.arg_str(1))
                        .unwrap_or(&default_layer)
                        .to_string();
                    if let Some(pts_node) = fp.find_child("pts") {
                        let pts = parse_pts(pts_node);
                        if pts.len() >= 3 {
                            for &(px, py) in &pts {
                                board_bbox.include(px, py);
                            }
                            by_layer.entry(lay).or_default().push(pts);
                        }
                    }
                }
                if by_layer.is_empty() {
                    if let Some(poly) = ch.find_child("polygon").and_then(|p| p.find_child("pts")) {
                        let pts = parse_pts(poly);
                        if pts.len() >= 3 {
                            for &(px, py) in &pts {
                                board_bbox.include(px, py);
                            }
                            by_layer.entry(default_layer).or_default().push(pts);
                        }
                    }
                }
                for (layer, polygons) in by_layer {
                    zones.push(PcbZone { layer, polygons });
                }
            }
            "footprint" | "module" => {
                if let Some(fp) = parse_pcb_footprint(ch, &net_table, &mut net_set) {
                    board_bbox.include(fp.meta.x_mm, fp.meta.y_mm);
                    for pad in &fp.pads {
                        let r = pad.w.max(pad.h) * 0.5;
                        board_bbox.include_circle(pad.x, pad.y, r);
                    }
                    for g in &fp.graphics {
                        if graphic_layer(g) == "Edge.Cuts" {
                            include_graphic_bbox(g, &mut edge_bbox);
                        }
                        include_graphic_bbox(g, &mut board_bbox);
                    }
                    footprints.push(fp);
                }
            }
            _ => {}
        }
    }

    if copper_layers == 0 {
        let mut cu_set = BTreeSet::new();
        for s in &segments {
            if s.layer.ends_with(".Cu") {
                cu_set.insert(s.layer.clone());
            }
        }
        copper_layers = cu_set.len().max(2);
    }

    Ok(KicadBoard {
        version,
        title,
        thickness_mm,
        layers,
        copper_layers,
        nets: net_set.into_iter().collect(),
        graphics,
        segments,
        arcs,
        vias,
        zones,
        footprints,
        board_bbox,
        edge_bbox,
    })
}

fn parse_pcb_graphic(
    node: &SExpr,
    tag: &str,
    fp_xform: Option<(f64, f64, f64)>,
) -> Option<PcbGraphic> {
    let xform = |p: (f64, f64)| -> (f64, f64) {
        if let Some((fx, fy, rot)) = fp_xform {
            kicad_fp_to_board(fx, fy, rot, p.0, p.1)
        } else {
            p
        }
    };
    let layer = node
        .find_child("layer")
        .and_then(|c| c.arg_str(1))
        .unwrap_or("F.SilkS")
        .to_string();
    let width = parse_stroke_width(node, 0.15);
    let fill = node
        .find_child("fill")
        .and_then(|c| c.arg_str(1))
        .is_some_and(|v| v == "solid" || v == "yes");

    match tag {
        "gr_line" | "fp_line" => {
            let p0 = xform(node.find_child("start").and_then(parse_xy)?);
            let p1 = xform(node.find_child("end").and_then(parse_xy)?);
            Some(PcbGraphic::Line { p0, p1, width, layer })
        }
        "gr_rect" | "fp_rect" => {
            let s = node.find_child("start").and_then(parse_xy)?;
            let e = node.find_child("end").and_then(parse_xy)?;
            if fp_xform.is_some() {
                let pts = vec![
                    xform((s.0, s.1)),
                    xform((e.0, s.1)),
                    xform((e.0, e.1)),
                    xform((s.0, e.1)),
                ];
                Some(PcbGraphic::Poly { pts, width, fill, layer })
            } else {
                Some(PcbGraphic::Rect { p0: s, p1: e, width, fill, layer })
            }
        }
        "gr_arc" | "fp_arc" => {
            let p0 = xform(node.find_child("start").and_then(parse_xy)?);
            let pm = xform(node.find_child("mid").and_then(parse_xy)?);
            let p1 = xform(node.find_child("end").and_then(parse_xy)?);
            Some(PcbGraphic::Arc { p0, pm, p1, width, layer })
        }
        "gr_circle" | "fp_circle" => {
            let c_local = node.find_child("center").and_then(parse_xy)?;
            let e_local = node.find_child("end").and_then(parse_xy)?;
            let radius = (e_local.0 - c_local.0).hypot(e_local.1 - c_local.1);
            let center = xform(c_local);
            Some(PcbGraphic::Circle { center, radius, width, fill, layer })
        }
        "gr_poly" | "fp_poly" => {
            let pts_raw = node.find_child("pts").map(parse_pts)?;
            if pts_raw.len() < 3 {
                return None;
            }
            let pts = pts_raw.into_iter().map(xform).collect();
            Some(PcbGraphic::Poly { pts, width, fill, layer })
        }
        _ => None,
    }
}

fn graphic_layer(g: &PcbGraphic) -> &str {
    match g {
        PcbGraphic::Line { layer, .. }
        | PcbGraphic::Rect { layer, .. }
        | PcbGraphic::Arc { layer, .. }
        | PcbGraphic::Circle { layer, .. }
        | PcbGraphic::Poly { layer, .. } => layer.as_str(),
    }
}

fn include_graphic_bbox(g: &PcbGraphic, bb: &mut BBox2) {
    match g {
        PcbGraphic::Line { p0, p1, .. } | PcbGraphic::Rect { p0, p1, .. } => {
            bb.include(p0.0, p0.1);
            bb.include(p1.0, p1.1);
        }
        PcbGraphic::Arc { p0, pm, p1, .. } => {
            for p in tessellate_arc_3pt(*p0, *pm, *p1, 16) {
                bb.include(p.0, p.1);
            }
        }
        PcbGraphic::Circle { center, radius, .. } => bb.include_circle(center.0, center.1, *radius),
        PcbGraphic::Poly { pts, .. } => {
            for &(x, y) in pts {
                bb.include(x, y);
            }
        }
    }
}

fn parse_pcb_footprint(
    node: &SExpr,
    net_table: &HashMap<i64, String>,
    net_set: &mut BTreeSet<String>,
) -> Option<PcbFootprint> {
    let lib_name = node.arg_str(1).unwrap_or("").to_string();
    let layer = node
        .find_child("layer")
        .and_then(|c| c.arg_str(1))
        .unwrap_or("F.Cu")
        .to_string();
    let (fx, fy, rot_deg) = node.find_child("at").and_then(parse_at).unwrap_or((0.0, 0.0, 0.0));

    let mut reference = String::new();
    let mut value = String::new();
    let mut ref_pos = (fx, fy);

    // KiCad 8/9/10 properties
    for prop in node.find_all("property") {
        let key = prop.arg_str(1).unwrap_or("");
        let val = prop.arg_str(2).unwrap_or("");
        if key.eq_ignore_ascii_case("Reference") {
            reference = val.to_string();
            if let Some((rx, ry, _)) = prop.find_child("at").and_then(parse_at) {
                ref_pos = kicad_fp_to_board(fx, fy, rot_deg, rx, ry);
            }
        } else if key.eq_ignore_ascii_case("Value") {
            value = val.to_string();
        }
    }
    // KiCad 6/7 fp_text fallback
    for txt in node.find_all("fp_text") {
        let kind = txt.arg_str(1).unwrap_or("");
        let val = txt.arg_str(2).unwrap_or("");
        if kind == "reference" && reference.is_empty() {
            reference = val.to_string();
            if let Some((rx, ry, _)) = txt.find_child("at").and_then(parse_at) {
                ref_pos = kicad_fp_to_board(fx, fy, rot_deg, rx, ry);
            }
        } else if kind == "value" && value.is_empty() {
            value = val.to_string();
        }
    }

    let mut pads = Vec::new();
    let mut graphics = Vec::new();

    for ch in node.children().iter().skip(1) {
        let Some(tag) = ch.tag() else { continue };
        match tag {
            "pad" => {
                collect_inline_net(ch, net_table, net_set);
                let kind = ch.arg_str(2).unwrap_or("smd").to_string();
                let shape = ch.arg_str(3).unwrap_or("rect").to_string();
                let (lx, ly, pad_rot) = ch
                    .find_child("at")
                    .and_then(parse_at)
                    .map(|(x, y, r)| {
                        let has_rot = ch
                            .find_child("at")
                            .is_some_and(|a| a.children().len() >= 4);
                        (x, y, if has_rot { r } else { rot_deg })
                    })
                    .unwrap_or((0.0, 0.0, rot_deg));
                let (bx, by) = kicad_fp_to_board(fx, fy, rot_deg, lx, ly);
                let (w, h) = ch
                    .find_child("size")
                    .and_then(|s| Some((s.arg_f64(1)?, s.arg_f64(2).unwrap_or(s.arg_f64(1)?))))
                    .unwrap_or((1.0, 1.0));
                let drill = ch
                    .find_child("drill")
                    .and_then(|d| {
                        d.arg_f64(1).or_else(|| d.arg_f64(2))
                    })
                    .unwrap_or(0.0);
                let roundrect_ratio = ch
                    .find_child("roundrect_rratio")
                    .and_then(|r| r.arg_f64(1))
                    .unwrap_or(0.25);
                let pad_layers: Vec<String> = ch
                    .find_child("layers")
                    .map(|l| {
                        l.children()
                            .iter()
                            .skip(1)
                            .filter_map(|e| e.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();

                let mut custom_polys = Vec::new();
                if let Some(prims) = ch.find_child("primitives") {
                    for gp in prims.find_all("gr_poly") {
                        if let Some(pts_node) = gp.find_child("pts") {
                            let pts: Vec<(f64, f64)> = parse_pts(pts_node)
                                .into_iter()
                                .map(|(px, py)| kicad_fp_to_board(bx, by, pad_rot, px, py))
                                .collect();
                            if pts.len() >= 3 {
                                custom_polys.push(pts);
                            }
                        }
                    }
                }

                pads.push(PcbPad {
                    kind,
                    shape,
                    x: bx,
                    y: by,
                    rot_deg: pad_rot,
                    w,
                    h,
                    drill,
                    roundrect_ratio,
                    layers: pad_layers,
                    custom_polys,
                });
            }
            "fp_line" | "fp_rect" | "fp_arc" | "fp_circle" | "fp_poly" => {
                if let Some(g) = parse_pcb_graphic(ch, tag, Some((fx, fy, rot_deg))) {
                    graphics.push(g);
                }
            }
            _ => {}
        }
    }

    Some(PcbFootprint {
        meta: PcbFootprintMeta {
            reference,
            value,
            footprint: lib_name,
            layer,
            x_mm: fx,
            y_mm: fy,
            rotation_deg: rot_deg,
        },
        ref_pos,
        pads,
        graphics,
    })
}

fn build_kicad_pcb_index(board: &KicadBoard, file: &str, parse_ms: u128) -> IndexDoc {
    let mut doc = IndexDoc::new(file, CadFormat::KicadPcb, &board.version, parse_ms);
    let pad_count: usize = board.footprints.iter().map(|f| f.pads.len()).sum();
    let track_count = board.segments.len() + board.arcs.len();
    let fp_metas: Vec<PcbFootprintMeta> = board.footprints.iter().map(|f| f.meta.clone()).collect();
    let bom = build_bom(&fp_metas);

    let dim_bb = if board.edge_bbox.valid { board.edge_bbox } else { board.board_bbox };
    let board_w = dim_bb.valid.then(|| dim_bb.width());
    let board_h = dim_bb.valid.then(|| dim_bb.height());

    let mut hist = BTreeMap::new();
    hist.insert("Footprint".into(), board.footprints.len());
    hist.insert("Pad".into(), pad_count);
    hist.insert("Segment".into(), board.segments.len());
    if !board.arcs.is_empty() {
        hist.insert("Arc".into(), board.arcs.len());
    }
    if !board.vias.is_empty() {
        hist.insert("Via".into(), board.vias.len());
    }
    if !board.zones.is_empty() {
        hist.insert("Zone".into(), board.zones.len());
    }
    if !board.graphics.is_empty() {
        hist.insert("Graphic".into(), board.graphics.len());
    }

    let mut samples = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(ref t) = board.title {
        push_unique_sample(t, &mut samples, &mut seen);
    }
    for fp in &board.footprints {
        push_unique_sample(&fp.meta.reference, &mut samples, &mut seen);
    }
    for net in &board.nets {
        push_unique_sample(net, &mut samples, &mut seen);
    }

    let entity_count = board.footprints.len()
        + pad_count
        + track_count
        + board.vias.len()
        + board.zones.len()
        + board.graphics.len();

    doc.entity_count = entity_count;
    doc.layer_count = board.layers.len();
    doc.layers = board.layers.clone();
    doc.histogram = hist;
    doc.text_samples = samples;
    doc.layouts = vec![
        LayoutMeta {
            name: "Top Copper & Assembly".into(),
            paper_w: board_w.unwrap_or(0.0),
            paper_h: board_h.unwrap_or(0.0),
            entity_count,
        },
        LayoutMeta {
            name: "Bottom Copper & Silkscreen".into(),
            paper_w: board_w.unwrap_or(0.0),
            paper_h: board_h.unwrap_or(0.0),
            entity_count,
        },
    ];
    doc.pcb = Some(PcbMeta {
        kind: "kicad_pcb".into(),
        board_width_mm: board_w,
        board_height_mm: board_h,
        thickness_mm: board.thickness_mm,
        copper_layers: board.copper_layers,
        layers: board.layers.clone(),
        net_count: board.nets.len(),
        nets: board.nets.clone(),
        footprint_count: fp_metas.len(),
        footprints: fp_metas,
        bom,
        track_count,
        via_count: board.vias.len(),
        pad_count,
        drill_tools: Vec::new(),
        drill_hit_count: 0,
        sheet_title: board.title.clone(),
        symbol_count: 0,
    });
    doc
}

/// Chain `Edge.Cuts` line/arc primitives into closed polygons for crisp substrate fill.
fn extract_edge_cut_polygons(board: &KicadBoard) -> Vec<Vec<(f64, f64)>> {
    let mut polys: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut segs: Vec<Vec<(f64, f64)>> = Vec::new();

    let mut collect = |g: &PcbGraphic| {
        if graphic_layer(g) != "Edge.Cuts" {
            return;
        }
        match g {
            PcbGraphic::Rect { p0, p1, .. } => {
                polys.push(vec![*p0, (p1.0, p0.1), *p1, (p0.0, p1.1)]);
            }
            PcbGraphic::Circle { center, radius, .. } => {
                let mut pts = Vec::with_capacity(48);
                for i in 0..48 {
                    let a = 2.0 * PI * i as f64 / 48.0;
                    pts.push((center.0 + radius * a.cos(), center.1 + radius * a.sin()));
                }
                polys.push(pts);
            }
            PcbGraphic::Poly { pts, .. } if pts.len() >= 3 => {
                polys.push(pts.clone());
            }
            PcbGraphic::Line { p0, p1, .. } => segs.push(vec![*p0, *p1]),
            PcbGraphic::Arc { p0, pm, p1, .. } => segs.push(tessellate_arc_3pt(*p0, *pm, *p1, 16)),
            _ => {}
        }
    };

    for g in &board.graphics {
        collect(g);
    }
    for fp in &board.footprints {
        for g in &fp.graphics {
            collect(g);
        }
    }

    // Greedily chain open segments into closed loops (tolerance 0.2 mm).
    let eps = 0.25_f64;
    let close_enough = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1) <= eps;

    let mut used = vec![false; segs.len()];
    for start_idx in 0..segs.len() {
        if used[start_idx] {
            continue;
        }
        used[start_idx] = true;
        let mut chain = segs[start_idx].clone();
        loop {
            let tail = *chain.last().unwrap();
            let head = chain[0];
            if chain.len() >= 3 && close_enough(tail, head) {
                polys.push(chain);
                break;
            }
            let mut extended = false;
            for j in 0..segs.len() {
                if used[j] {
                    continue;
                }
                let s_first = segs[j][0];
                let s_last = *segs[j].last().unwrap();
                if close_enough(tail, s_first) {
                    used[j] = true;
                    chain.extend_from_slice(&segs[j][1..]);
                    extended = true;
                    break;
                } else if close_enough(tail, s_last) {
                    used[j] = true;
                    for &pt in segs[j].iter().rev().skip(1) {
                        chain.push(pt);
                    }
                    extended = true;
                    break;
                }
            }
            if !extended {
                if chain.len() >= 3 && close_enough(*chain.last().unwrap(), chain[0]) {
                    polys.push(chain);
                }
                break;
            }
        }
    }

    if polys.is_empty() && board.edge_bbox.valid {
        let bb = board.edge_bbox;
        polys.push(vec![
            (bb.min_x, bb.min_y),
            (bb.max_x, bb.min_y),
            (bb.max_x, bb.max_y),
            (bb.min_x, bb.max_y),
        ]);
    }
    polys
}

fn pad_on_layer(pad: &PcbPad, target: &str) -> bool {
    pad.layers
        .iter()
        .any(|l| l == target || l == "*.Cu" || (target == "F.Cu" && l == "Front") || (target == "B.Cu" && l == "Back"))
}

fn draw_pcb_pad(
    canvas: &mut Canvas2d,
    vp: &Viewport2d,
    pad: &PcbPad,
    copper_rgba: (u8, u8, u8, u8),
    drill_rgba: (u8, u8, u8, u8),
) {
    if pad.shape == "custom" && !pad.custom_polys.is_empty() {
        for poly in &pad.custom_polys {
            let pts: Vec<(f32, f32)> = poly.iter().map(|&(x, y)| vp.map(x, y)).collect();
            canvas.fill_polygon(&pts, copper_rgba);
        }
    } else if pad.shape == "circle" {
        let (cx, cy) = vp.map(pad.x, pad.y);
        let r = vp.scale_len(pad.w.max(pad.h) * 0.5).max(1.2);
        canvas.fill_circle(cx, cy, r, copper_rgba);
    } else if pad.shape == "oval" || pad.shape == "roundrect" {
        let hw = pad.w * 0.5;
        let hh = pad.h * 0.5;
        let corner_r = if pad.shape == "oval" {
            hw.min(hh)
        } else {
            pad.w.min(pad.h) * pad.roundrect_ratio.clamp(0.0, 0.5)
        };
        let pts = rounded_rect_board_pts(pad.x, pad.y, pad.rot_deg, hw, hh, corner_r);
        let spts: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| vp.map(x, y)).collect();
        canvas.fill_polygon(&spts, copper_rgba);
    } else {
        // rect / trapezoid / default
        let hw = pad.w * 0.5;
        let hh = pad.h * 0.5;
        let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];
        let spts: Vec<(f32, f32)> = corners
            .iter()
            .map(|&(lx, ly)| {
                let (bx, by) = kicad_fp_to_board(pad.x, pad.y, pad.rot_deg, lx, ly);
                vp.map(bx, by)
            })
            .collect();
        canvas.fill_polygon(&spts, copper_rgba);
    }

    if pad.drill > 0.0 {
        let (cx, cy) = vp.map(pad.x, pad.y);
        let dr = vp.scale_len(pad.drill * 0.5).max(0.8);
        canvas.fill_circle(cx, cy, dr, drill_rgba);
    }
}

fn rounded_rect_board_pts(
    cx: f64,
    cy: f64,
    rot_deg: f64,
    hw: f64,
    hh: f64,
    r: f64,
) -> Vec<(f64, f64)> {
    let r = r.min(hw).min(hh).max(0.0);
    if r <= 1e-4 {
        return [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)]
            .iter()
            .map(|&(lx, ly)| kicad_fp_to_board(cx, cy, rot_deg, lx, ly))
            .collect();
    }
    let centers = [
        (hw - r, -hh + r, -PI * 0.5, 0.0),
        (hw - r, hh - r, 0.0, PI * 0.5),
        (-hw + r, hh - r, PI * 0.5, PI),
        (-hw + r, -hh + r, PI, 1.5 * PI),
    ];
    let segs = 4usize;
    let mut out = Vec::with_capacity(centers.len() * (segs + 1));
    for (ox, oy, a0, a1) in centers {
        for i in 0..=segs {
            let a = a0 + (a1 - a0) * (i as f64 / segs as f64);
            let lx = ox + r * a.cos();
            let ly = oy + r * a.sin();
            out.push(kicad_fp_to_board(cx, cy, rot_deg, lx, ly));
        }
    }
    out
}

fn draw_pcb_graphic(
    canvas: &mut Canvas2d,
    vp: &Viewport2d,
    g: &PcbGraphic,
    rgb: (u8, u8, u8),
    min_px: f32,
) {
    match g {
        PcbGraphic::Line { p0, p1, width, .. } => {
            let (x0, y0) = vp.map(p0.0, p0.1);
            let (x1, y1) = vp.map(p1.0, p1.1);
            canvas.stroke_line(x0, y0, x1, y1, rgb, vp.scale_len(*width).max(min_px));
        }
        PcbGraphic::Rect { p0, p1, width, fill, .. } => {
            let (x0, y0) = vp.map(p0.0, p0.1);
            let (x1, y1) = vp.map(p1.0, p1.1);
            let rx = x0.min(x1);
            let ry = y0.min(y1);
            let rw = (x1 - x0).abs();
            let rh = (y1 - y0).abs();
            if *fill {
                canvas.fill_rect(rx, ry, rw, rh, (rgb.0, rgb.1, rgb.2, 180));
            } else {
                canvas.stroke_rect(rx, ry, rw, rh, rgb, vp.scale_len(*width).max(min_px));
            }
        }
        PcbGraphic::Arc { p0, pm, p1, width, .. } => {
            let pts: Vec<(f32, f32)> = tessellate_arc_3pt(*p0, *pm, *p1, 18)
                .into_iter()
                .map(|(x, y)| vp.map(x, y))
                .collect();
            canvas.stroke_polyline(&pts, false, rgb, vp.scale_len(*width).max(min_px));
        }
        PcbGraphic::Circle { center, radius, width, fill, .. } => {
            let (cx, cy) = vp.map(center.0, center.1);
            let r = vp.scale_len(*radius);
            if *fill {
                canvas.fill_circle(cx, cy, r, (rgb.0, rgb.1, rgb.2, 180));
            } else {
                canvas.stroke_circle(cx, cy, r, rgb, vp.scale_len(*width).max(min_px));
            }
        }
        PcbGraphic::Poly { pts, width, fill, .. } => {
            let spts: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| vp.map(x, y)).collect();
            if *fill {
                canvas.fill_polygon(&spts, (rgb.0, rgb.1, rgb.2, 180));
            } else {
                canvas.stroke_polyline(&spts, true, rgb, vp.scale_len(*width).max(min_px));
            }
        }
    }
}

fn render_kicad_pcb(
    board: &KicadBoard,
    display_name: &str,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<Vec<PageImage>, String> {
    let bb = if board.edge_bbox.valid { board.edge_bbox } else { board.board_bbox };
    let aspect = if bb.valid && bb.height() > 1e-3 {
        bb.width() / bb.height()
    } else {
        1.35
    };
    let (cw, ch) = canvas_size(opts, aspect, 800, 560);
    let edge_polys = extract_edge_cut_polygons(board);
    let board_title = board.title.as_deref().unwrap_or(display_name);
    let dim_str = if bb.valid {
        format!("{:.1} x {:.1} mm", bb.width(), bb.height())
    } else {
        "n/a".into()
    };

    let mut pages = Vec::with_capacity(2);
    for (page_idx, is_top) in [(0usize, true), (1usize, false)] {
        let page_name = if is_top {
            "Top Copper & Assembly"
        } else {
            "Bottom Copper & Silkscreen"
        };
        let copper_layer = if is_top { "F.Cu" } else { "B.Cu" };
        let silk_layer = if is_top { "F.SilkS" } else { "B.SilkS" };
        let crtyd_layer = if is_top { "F.CrtYd" } else { "B.CrtYd" };

        let bg = (15, 23, 42); // dark slate
        let mut canvas = Canvas2d::new(cw, ch, bg, opts.export_svg)?;
        let subtitle = format!(
            "{} | {} | {} Cu layers | {} footprints | {} nets | {} tracks | {} vias",
            page_name,
            dim_str,
            board.copper_layers,
            board.footprints.len(),
            board.nets.len(),
            board.segments.len() + board.arcs.len(),
            board.vias.len()
        );
        let top_y = canvas.draw_header(font, board_title, &subtitle, true);
        let vp_bb = if board.board_bbox.valid { board.board_bbox } else { bb };
        let vp = Viewport2d::fit(
            vp_bb,
            16.0,
            top_y + 8.0,
            cw as f32 - 32.0,
            ch as f32 - top_y - 24.0,
            24.0,
            false,
        );

        // 1. Substrate fill inside Edge.Cuts
        let substrate = if is_top { (18, 53, 36, 255) } else { (15, 45, 56, 255) };
        for poly in &edge_polys {
            let spts: Vec<(f32, f32)> = poly.iter().map(|&(x, y)| vp.map(x, y)).collect();
            canvas.fill_polygon(&spts, substrate);
        }

        // 2. Copper pour zones on active layer
        let zone_rgba = if is_top { (140, 42, 42, 115) } else { (24, 102, 148, 125) };
        for zone in &board.zones {
            if zone.layer == copper_layer {
                for poly in &zone.polygons {
                    let spts: Vec<(f32, f32)> = poly.iter().map(|&(x, y)| vp.map(x, y)).collect();
                    canvas.fill_polygon(&spts, zone_rgba);
                }
            }
        }

        // 3. Copper traces & arcs
        let trace_rgb = if is_top { (239, 68, 68) } else { (56, 189, 248) };
        for seg in &board.segments {
            if seg.layer == copper_layer {
                let (x0, y0) = vp.map(seg.p0.0, seg.p0.1);
                let (x1, y1) = vp.map(seg.p1.0, seg.p1.1);
                canvas.stroke_line(x0, y0, x1, y1, trace_rgb, vp.scale_len(seg.width).max(1.1));
            }
        }
        for arc in &board.arcs {
            if arc.layer == copper_layer {
                let pts: Vec<(f32, f32)> = tessellate_arc_3pt(arc.p0, arc.pm, arc.p1, 18)
                    .into_iter()
                    .map(|(x, y)| vp.map(x, y))
                    .collect();
                canvas.stroke_polyline(&pts, false, trace_rgb, vp.scale_len(arc.width).max(1.1));
            }
        }

        // 4. Pads (SMD on active layer, plus thru-hole & NPTH on both views)
        let smd_rgba = if is_top { (248, 113, 113, 255) } else { (96, 165, 250, 255) };
        let tht_rgba = (245, 158, 11, 255); // gold/amber annular ring
        let npth_rgba = (71, 85, 105, 255);
        let drill_rgba = (15, 23, 42, 255);

        for fp in &board.footprints {
            for pad in &fp.pads {
                if pad.kind == "np_thru_hole" {
                    draw_pcb_pad(&mut canvas, &vp, pad, npth_rgba, drill_rgba);
                } else if pad.kind == "thru_hole" {
                    draw_pcb_pad(&mut canvas, &vp, pad, tht_rgba, drill_rgba);
                } else if pad_on_layer(pad, copper_layer) {
                    draw_pcb_pad(&mut canvas, &vp, pad, smd_rgba, drill_rgba);
                }
            }
        }

        // 5. Vias
        for via in &board.vias {
            let (vx, vy) = vp.map(via.x, via.y);
            let r_out = vp.scale_len(via.size * 0.5).max(1.8);
            let r_in = vp.scale_len(via.drill * 0.5).max(0.8).min(r_out * 0.7);
            canvas.fill_circle(vx, vy, r_out, (251, 191, 36, 255));
            canvas.fill_circle(vx, vy, r_in, drill_rgba);
        }

        // 6. Courtyards & Silkscreen
        for fp in &board.footprints {
            for g in &fp.graphics {
                let lay = graphic_layer(g);
                if lay == crtyd_layer {
                    draw_pcb_graphic(&mut canvas, &vp, g, (71, 85, 105), 0.7);
                } else if lay == silk_layer {
                    draw_pcb_graphic(&mut canvas, &vp, g, (226, 232, 240), 1.0);
                }
            }
        }
        for g in &board.graphics {
            let lay = graphic_layer(g);
            if lay == silk_layer {
                draw_pcb_graphic(&mut canvas, &vp, g, (226, 232, 240), 1.0);
            }
        }

        // 7. Crisp Edge.Cuts outline on top
        let edge_rgb = (250, 204, 21);
        for g in &board.graphics {
            if graphic_layer(g) == "Edge.Cuts" {
                draw_pcb_graphic(&mut canvas, &vp, g, edge_rgb, 1.8);
            }
        }
        for fp in &board.footprints {
            for g in &fp.graphics {
                if graphic_layer(g) == "Edge.Cuts" {
                    draw_pcb_graphic(&mut canvas, &vp, g, edge_rgb, 1.8);
                }
            }
        }

        // 8. Component Reference Designators (coordinate-indexed RenderedLabels)
        // Page 0 renders EVERY component refdes (top/THT in crisp white, bottom SMD in sky blue)
        // so full-board search always locates every footprint. Page 1 renders bottom + THT refdes.
        let ref_sz = (vp.scale as f32 * 1.35).clamp(9.0, 15.0);
        for fp in &board.footprints {
            let r = fp.meta.reference.trim();
            if r.is_empty() {
                continue;
            }
            let is_fp_bottom = fp.meta.layer == "B.Cu";
            let has_tht = fp.pads.iter().any(|p| p.kind == "thru_hole");
            if is_top || is_fp_bottom || has_tht {
                let (lx, ly) = vp.map(fp.ref_pos.0, fp.ref_pos.1);
                let col = if is_top && is_fp_bottom {
                    (125, 211, 252)
                } else if is_top {
                    (255, 255, 255)
                } else {
                    (224, 242, 254)
                };
                canvas.draw_label(font, r, lx, ly, ref_sz, col, silk_layer);
            }
        }

        let (pixmap, labels, svg, prim_count) = canvas.finish();
        let page = write_raster_page(
            dirs,
            &format!("{stem}-p{page_idx:02}"),
            page_name,
            board.footprints.len() + board.segments.len() + board.vias.len(),
            prim_count,
            pixmap,
            labels,
            svg,
            *opts,
        )?;
        pages.push(page);
    }

    Ok(pages)
}

// ============================================================================
// 2. KiCad Schematic (`.kicad_sch`)
// ============================================================================

#[derive(Debug, Clone)]
enum LibPrim {
    Rect { x0: f64, y0: f64, x1: f64, y1: f64, filled: bool },
    Polyline { pts: Vec<(f64, f64)>, filled: bool },
    Circle { cx: f64, cy: f64, r: f64, filled: bool },
    Arc { p0: (f64, f64), pm: (f64, f64), p1: (f64, f64) },
    Pin { x: f64, y: f64, angle_deg: f64, length: f64 },
}

#[derive(Debug, Clone)]
struct LibUnit {
    unit_num: u32,
    body_style: u32,
    prims: Vec<LibPrim>,
}

#[derive(Debug, Clone, Default)]
struct LibSymbolDef {
    is_power: bool,
    units: Vec<LibUnit>,
}

#[derive(Debug, Clone)]
struct SchSymbol {
    lib_id: String,
    x: f64,
    y: f64,
    rot_deg: f64,
    mirror_x: bool,
    mirror_y: bool,
    unit: u32,
    body_style: u32,
    reference: String,
    ref_pos: (f64, f64),
    value: String,
    val_pos: (f64, f64),
    footprint: String,
    is_power: bool,
}

#[derive(Debug, Clone)]
struct SchLabel {
    kind: String, // label, global_label, hierarchical_label
    text: String,
    x: f64,
    y: f64,
}

#[derive(Debug, Clone)]
struct SchSheet {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    name: String,
    file: String,
    pins: Vec<(String, f64, f64)>,
}

#[derive(Debug, Clone)]
struct KicadSchematic {
    version: String,
    title: Option<String>,
    lib_symbols: HashMap<String, LibSymbolDef>,
    symbols: Vec<SchSymbol>,
    wires: Vec<Vec<(f64, f64)>>,
    buses: Vec<Vec<(f64, f64)>>,
    polylines: Vec<Vec<(f64, f64)>>,
    junctions: Vec<(f64, f64)>,
    no_connects: Vec<(f64, f64)>,
    labels: Vec<SchLabel>,
    sheets: Vec<SchSheet>,
    nets: Vec<String>,
    bbox: BBox2,
}

/// Transform a `lib_symbol` local point (Y-up) into sheet coordinates (Y-down).
fn sch_lib_to_sheet(sym: &SchSymbol, lx: f64, ly: f64) -> (f64, f64) {
    let mx = if sym.mirror_y { -lx } else { lx };
    let my = if sym.mirror_x { -ly } else { ly };
    let rad = sym.rot_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let rx = mx * c - my * s;
    let ry = mx * s + my * c;
    (sym.x + rx, sym.y - ry)
}

fn parse_lib_symbol_unit_nums(sub_name: &str) -> (u32, u32) {
    // Format: "<SymbolName>_<unit>_<body_style>"
    let mut parts = sub_name.rsplitn(3, '_');
    let style = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let unit = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    (unit, style)
}

fn parse_lib_symbols(node: &SExpr) -> HashMap<String, LibSymbolDef> {
    let mut map = HashMap::new();
    for sym in node.find_all("symbol") {
        let Some(lib_id) = sym.arg_str(1) else { continue };
        let is_power = sym.find_child("power").is_some();
        let mut units = Vec::new();
        for sub in sym.find_all("symbol") {
            let sub_name = sub.arg_str(1).unwrap_or("");
            let (unit_num, body_style) = parse_lib_symbol_unit_nums(sub_name);
            let mut prims = Vec::new();
            for item in sub.children().iter().skip(2) {
                let Some(tag) = item.tag() else { continue };
                let filled = item
                    .find_child("fill")
                    .and_then(|f| f.find_child("type"))
                    .and_then(|t| t.arg_str(1))
                    .is_some_and(|t| t == "background" || t == "outline");
                match tag {
                    "rectangle" => {
                        if let (Some(s), Some(e)) = (
                            item.find_child("start").and_then(parse_xy),
                            item.find_child("end").and_then(parse_xy),
                        ) {
                            prims.push(LibPrim::Rect {
                                x0: s.0,
                                y0: s.1,
                                x1: e.0,
                                y1: e.1,
                                filled,
                            });
                        }
                    }
                    "polyline" => {
                        if let Some(pts_node) = item.find_child("pts") {
                            let pts = parse_pts(pts_node);
                            if pts.len() >= 2 {
                                prims.push(LibPrim::Polyline { pts, filled });
                            }
                        }
                    }
                    "circle" => {
                        if let (Some(c), Some(r)) = (
                            item.find_child("center").and_then(parse_xy),
                            item.find_child("radius").and_then(|rn| rn.arg_f64(1)),
                        ) {
                            prims.push(LibPrim::Circle { cx: c.0, cy: c.1, r, filled });
                        }
                    }
                    "arc" => {
                        if let (Some(p0), Some(pm), Some(p1)) = (
                            item.find_child("start").and_then(parse_xy),
                            item.find_child("mid").and_then(parse_xy),
                            item.find_child("end").and_then(parse_xy),
                        ) {
                            prims.push(LibPrim::Arc { p0, pm, p1 });
                        }
                    }
                    "pin" => {
                        if let Some((px, py, ang)) = item.find_child("at").and_then(parse_at) {
                            let length = item
                                .find_child("length")
                                .and_then(|l| l.arg_f64(1))
                                .unwrap_or(2.54);
                            prims.push(LibPrim::Pin {
                                x: px,
                                y: py,
                                angle_deg: ang,
                                length,
                            });
                        }
                    }
                    _ => {}
                }
            }
            units.push(LibUnit { unit_num, body_style, prims });
        }
        map.insert(lib_id.to_string(), LibSymbolDef { is_power, units });
    }
    map
}

fn parse_kicad_sch(raw: &str) -> Result<KicadSchematic, String> {
    let root = parse_sexpr(raw)?;
    if root.tag() != Some("kicad_sch") {
        return Err("kicad_sch: root element is not (kicad_sch ...)".into());
    }

    let raw_ver = root
        .find_child("version")
        .and_then(|c| c.arg_str(1))
        .unwrap_or("unknown");
    let gen_ver = root
        .find_child("generator_version")
        .and_then(|c| c.arg_str(1));
    let version = match gen_ver {
        Some(gv) => format!("KiCad {gv} ({raw_ver})"),
        None => format!("KiCad ({raw_ver})"),
    };

    let title = root
        .find_child("title_block")
        .and_then(|tb| tb.find_child("title"))
        .and_then(|t| t.arg_str(1))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let lib_symbols = root
        .find_child("lib_symbols")
        .map(parse_lib_symbols)
        .unwrap_or_default();

    let mut symbols = Vec::new();
    let mut wires = Vec::new();
    let mut buses = Vec::new();
    let mut polylines = Vec::new();
    let mut junctions = Vec::new();
    let mut no_connects = Vec::new();
    let mut labels = Vec::new();
    let mut sheets = Vec::new();
    let mut net_set: BTreeSet<String> = BTreeSet::new();
    let mut bbox = BBox2::empty();

    for ch in root.children().iter().skip(1) {
        let Some(tag) = ch.tag() else { continue };
        match tag {
            "wire" => {
                if let Some(pts_node) = ch.find_child("pts") {
                    let pts = parse_pts(pts_node);
                    if pts.len() >= 2 {
                        for &(x, y) in &pts {
                            bbox.include(x, y);
                        }
                        wires.push(pts);
                    }
                }
            }
            "bus" => {
                if let Some(pts_node) = ch.find_child("pts") {
                    let pts = parse_pts(pts_node);
                    if pts.len() >= 2 {
                        for &(x, y) in &pts {
                            bbox.include(x, y);
                        }
                        buses.push(pts);
                    }
                }
            }
            "bus_entry" => {
                if let (Some((x, y, _)), Some((dx, dy))) = (
                    ch.find_child("at").and_then(parse_at),
                    ch.find_child("size").and_then(parse_xy),
                ) {
                    bbox.include(x, y);
                    bbox.include(x + dx, y + dy);
                    wires.push(vec![(x, y), (x + dx, y + dy)]);
                }
            }
            "polyline" => {
                if let Some(pts_node) = ch.find_child("pts") {
                    let pts = parse_pts(pts_node);
                    if pts.len() >= 2 {
                        for &(x, y) in &pts {
                            bbox.include(x, y);
                        }
                        polylines.push(pts);
                    }
                }
            }
            "junction" => {
                if let Some((x, y, _)) = ch.find_child("at").and_then(parse_at) {
                    bbox.include(x, y);
                    junctions.push((x, y));
                }
            }
            "no_connect" => {
                if let Some((x, y, _)) = ch.find_child("at").and_then(parse_at) {
                    bbox.include(x, y);
                    no_connects.push((x, y));
                }
            }
            "label" | "global_label" | "hierarchical_label" => {
                let text = ch.arg_str(1).unwrap_or("").trim().to_string();
                if let Some((x, y, _)) = ch.find_child("at").and_then(parse_at) {
                    bbox.include(x, y);
                    if !text.is_empty() {
                        net_set.insert(text.clone());
                        labels.push(SchLabel { kind: tag.to_string(), text, x, y });
                    }
                }
            }
            "sheet" => {
                if let (Some((x, y, _)), Some((w, h))) = (
                    ch.find_child("at").and_then(parse_at),
                    ch.find_child("size").and_then(parse_xy),
                ) {
                    let mut name = String::new();
                    let mut file = String::new();
                    for prop in ch.find_all("property") {
                        let k = prop.arg_str(1).unwrap_or("");
                        let v = prop.arg_str(2).unwrap_or("");
                        if k.eq_ignore_ascii_case("Sheetname") {
                            name = v.to_string();
                        } else if k.eq_ignore_ascii_case("Sheetfile") {
                            file = v.to_string();
                        }
                    }
                    let mut pins = Vec::new();
                    for pin in ch.find_all("pin") {
                        let pname = pin.arg_str(1).unwrap_or("").trim().to_string();
                        if let Some((px, py, _)) = pin.find_child("at").and_then(parse_at) {
                            if !pname.is_empty() {
                                net_set.insert(pname.clone());
                            }
                            pins.push((pname, px, py));
                        }
                    }
                    bbox.include(x, y);
                    bbox.include(x + w, y + h);
                    sheets.push(SchSheet { x, y, w, h, name, file, pins });
                }
            }
            "symbol" => {
                let lib_id = ch
                    .find_child("lib_id")
                    .and_then(|c| c.arg_str(1))
                    .unwrap_or("")
                    .to_string();
                let (x, y, rot_deg) = ch.find_child("at").and_then(parse_at).unwrap_or((0.0, 0.0, 0.0));
                let mirror = ch.find_child("mirror").and_then(|m| m.arg_str(1));
                let mirror_x = mirror == Some("x");
                let mirror_y = mirror == Some("y");
                let unit = ch
                    .find_child("unit")
                    .and_then(|u| u.arg_f64(1))
                    .map(|v| v as u32)
                    .unwrap_or(1);
                let body_style = ch
                    .find_child("body_style")
                    .or_else(|| ch.find_child("convert"))
                    .and_then(|u| u.arg_f64(1))
                    .map(|v| v as u32)
                    .unwrap_or(1);

                let mut reference = String::new();
                let mut ref_pos = (x + 2.5, y - 2.5);
                let mut value = String::new();
                let mut val_pos = (x + 2.5, y + 3.0);
                let mut footprint = String::new();

                for prop in ch.find_all("property") {
                    let k = prop.arg_str(1).unwrap_or("");
                    let v = prop.arg_str(2).unwrap_or("");
                    if k.eq_ignore_ascii_case("Reference") {
                        reference = v.to_string();
                        if let Some((px, py, _)) = prop.find_child("at").and_then(parse_at) {
                            ref_pos = (px, py);
                        }
                    } else if k.eq_ignore_ascii_case("Value") {
                        value = v.to_string();
                        if let Some((px, py, _)) = prop.find_child("at").and_then(parse_at) {
                            val_pos = (px, py);
                        }
                    } else if k.eq_ignore_ascii_case("Footprint") {
                        footprint = v.to_string();
                    }
                }

                // Resolve instance reference override if property was unannotated (e.g. "R?")
                if reference.is_empty() || reference.ends_with('?') {
                    if let Some(inst) = ch.find_child("instances") {
                        for proj in inst.find_all("project") {
                            for p in proj.find_all("path") {
                                if let Some(r) =
                                    p.find_child("reference").and_then(|rn| rn.arg_str(1))
                                {
                                    if !r.trim().is_empty() {
                                        reference = r.to_string();
                                    }
                                }
                            }
                        }
                    }
                }

                let is_power = reference.starts_with('#')
                    || lib_symbols.get(&lib_id).is_some_and(|d| d.is_power);
                if is_power && !value.trim().is_empty() {
                    net_set.insert(value.trim().to_string());
                }

                bbox.include(x - 4.0, y - 4.0);
                bbox.include(x + 4.0, y + 4.0);
                bbox.include(ref_pos.0, ref_pos.1);
                bbox.include(val_pos.0, val_pos.1);

                symbols.push(SchSymbol {
                    lib_id,
                    x,
                    y,
                    rot_deg,
                    mirror_x,
                    mirror_y,
                    unit,
                    body_style,
                    reference,
                    ref_pos,
                    value,
                    val_pos,
                    footprint,
                    is_power,
                });
            }
            _ => {}
        }
    }

    Ok(KicadSchematic {
        version,
        title,
        lib_symbols,
        symbols,
        wires,
        buses,
        polylines,
        junctions,
        no_connects,
        labels,
        sheets,
        nets: net_set.into_iter().collect(),
        bbox,
    })
}

fn build_kicad_sch_index(sch: &KicadSchematic, file: &str, parse_ms: u128) -> IndexDoc {
    let mut doc = IndexDoc::new(file, CadFormat::KicadSch, &sch.version, parse_ms);

    // Deduplicate multi-unit schematic symbols by Reference when building footprints/BOM.
    let mut seen_refs = BTreeSet::new();
    let mut fp_metas = Vec::new();
    for sym in &sch.symbols {
        let r = sym.reference.trim();
        if sym.is_power || r.is_empty() || r.starts_with('#') {
            continue;
        }
        if seen_refs.insert(r.to_string()) {
            fp_metas.push(PcbFootprintMeta {
                reference: r.to_string(),
                value: sym.value.clone(),
                footprint: if sym.footprint.is_empty() {
                    sym.lib_id.clone()
                } else {
                    sym.footprint.clone()
                },
                layer: "Schematic".into(),
                x_mm: sym.x,
                y_mm: sym.y,
                rotation_deg: sym.rot_deg,
            });
        }
    }
    let bom = build_bom(&fp_metas);

    let mut hist = BTreeMap::new();
    hist.insert("Symbol".into(), sch.symbols.len());
    hist.insert("Wire".into(), sch.wires.len());
    if !sch.buses.is_empty() {
        hist.insert("Bus".into(), sch.buses.len());
    }
    if !sch.junctions.is_empty() {
        hist.insert("Junction".into(), sch.junctions.len());
    }
    if !sch.labels.is_empty() {
        hist.insert("Label".into(), sch.labels.len());
    }
    if !sch.sheets.is_empty() {
        hist.insert("Sheet".into(), sch.sheets.len());
    }

    let mut samples = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(ref t) = sch.title {
        push_unique_sample(t, &mut samples, &mut seen);
    }
    for s in &sch.symbols {
        push_unique_sample(&s.reference, &mut samples, &mut seen);
    }
    for l in &sch.labels {
        push_unique_sample(&l.text, &mut samples, &mut seen);
    }

    let entity_count = sch.symbols.len()
        + sch.wires.len()
        + sch.buses.len()
        + sch.junctions.len()
        + sch.no_connects.len()
        + sch.labels.len()
        + sch.sheets.len();

    doc.entity_count = entity_count;
    doc.layer_count = 1;
    doc.layers = vec!["Schematic".into()];
    doc.histogram = hist;
    doc.text_samples = samples;
    doc.layouts = vec![LayoutMeta {
        name: "Schematic".into(),
        paper_w: sch.bbox.width(),
        paper_h: sch.bbox.height(),
        entity_count,
    }];
    doc.pcb = Some(PcbMeta {
        kind: "kicad_sch".into(),
        board_width_mm: sch.bbox.valid.then(|| sch.bbox.width()),
        board_height_mm: sch.bbox.valid.then(|| sch.bbox.height()),
        thickness_mm: None,
        copper_layers: 0,
        layers: vec!["Schematic".into()],
        net_count: sch.nets.len(),
        nets: sch.nets.clone(),
        footprint_count: fp_metas.len(),
        footprints: fp_metas,
        bom,
        track_count: sch.wires.len() + sch.buses.len(),
        via_count: 0,
        pad_count: 0,
        drill_tools: Vec::new(),
        drill_hit_count: 0,
        sheet_title: sch.title.clone(),
        symbol_count: sch.symbols.len(),
    });
    doc
}

fn render_kicad_sch(
    sch: &KicadSchematic,
    display_name: &str,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<Vec<PageImage>, String> {
    let aspect = if sch.bbox.valid && sch.bbox.height() > 1e-3 {
        sch.bbox.width() / sch.bbox.height()
    } else {
        1.414
    };
    let (cw, ch) = canvas_size(opts, aspect, 840, 600);
    let mut canvas = Canvas2d::new(cw, ch, (252, 252, 248), opts.export_svg)?;

    let title = sch.title.as_deref().unwrap_or(display_name);
    let subtitle = format!(
        "KiCad Schematic | {} symbols | {} wires | {} nets | {} sub-sheets",
        sch.symbols.len(),
        sch.wires.len(),
        sch.nets.len(),
        sch.sheets.len()
    );
    let top_y = canvas.draw_header(font, title, &subtitle, false);
    let vp = Viewport2d::fit(
        sch.bbox,
        16.0,
        top_y + 8.0,
        cw as f32 - 32.0,
        ch as f32 - top_y - 24.0,
        28.0,
        false,
    );

    // 1. Graphic polylines
    for poly in &sch.polylines {
        let pts: Vec<(f32, f32)> = poly.iter().map(|&(x, y)| vp.map(x, y)).collect();
        canvas.stroke_polyline(&pts, false, (100, 116, 139), 1.0);
    }

    // 2. Hierarchical sub-sheet blocks
    let sheet_lbl_sz = (vp.scale as f32 * 1.9).clamp(9.5, 14.0);
    for sh in &sch.sheets {
        let (x0, y0) = vp.map(sh.x, sh.y);
        let (x1, y1) = vp.map(sh.x + sh.w, sh.y + sh.h);
        canvas.fill_rect(x0, y0, (x1 - x0).abs(), (y1 - y0).abs(), (254, 243, 199, 255));
        canvas.stroke_rect(x0, y0, (x1 - x0).abs(), (y1 - y0).abs(), (180, 83, 9), 1.6);
        if !sh.name.is_empty() {
            canvas.draw_label(font, &sh.name, x0 + 4.0, y0 - 4.0, sheet_lbl_sz, (146, 64, 14), "SHEET");
        }
        if !sh.file.is_empty() {
            canvas.draw_label(
                font,
                &sh.file,
                x0 + 4.0,
                y1 + sheet_lbl_sz + 2.0,
                (sheet_lbl_sz * 0.85).max(8.5),
                (100, 116, 139),
                "SHEET",
            );
        }
        for (pname, px, py) in &sh.pins {
            let (spx, spy) = vp.map(*px, *py);
            canvas.fill_circle(spx, spy, 2.8, (180, 83, 9, 255));
            if !pname.is_empty() {
                canvas.draw_label(
                    font,
                    pname,
                    spx + 4.0,
                    spy + 3.0,
                    (sheet_lbl_sz * 0.8).max(8.0),
                    (120, 53, 15),
                    "SHEET_PIN",
                );
            }
        }
    }

    // 3. Wires & Buses
    for wire in &sch.wires {
        let pts: Vec<(f32, f32)> = wire.iter().map(|&(x, y)| vp.map(x, y)).collect();
        canvas.stroke_polyline(&pts, false, (4, 120, 87), 1.6);
    }
    for bus in &sch.buses {
        let pts: Vec<(f32, f32)> = bus.iter().map(|&(x, y)| vp.map(x, y)).collect();
        canvas.stroke_polyline(&pts, false, (29, 78, 216), 3.0);
    }

    // 4. Placed symbols (rendered from lib_symbols graphics + pins, or clean box fallback)
    let sym_body_fill = (254, 252, 232, 255);
    let sym_outline = (153, 27, 27);
    let sym_pin_rgb = (127, 29, 29);

    for sym in &sch.symbols {
        let mut drew_any = false;
        if let Some(def) = sch.lib_symbols.get(&sym.lib_id) {
            for unit in &def.units {
                let unit_match = unit.unit_num == 0 || unit.unit_num == sym.unit;
                let style_match = unit.body_style == 0 || unit.body_style == sym.body_style;
                if !unit_match || !style_match {
                    continue;
                }
                for prim in &unit.prims {
                    drew_any = true;
                    match prim {
                        LibPrim::Rect { x0, y0, x1, y1, filled } => {
                            let corners = [(*x0, *y0), (*x1, *y0), (*x1, *y1), (*x0, *y1)];
                            let pts: Vec<(f32, f32)> = corners
                                .iter()
                                .map(|&(lx, ly)| {
                                    let (sx, sy) = sch_lib_to_sheet(sym, lx, ly);
                                    vp.map(sx, sy)
                                })
                                .collect();
                            if *filled {
                                canvas.fill_polygon(&pts, sym_body_fill);
                            }
                            canvas.stroke_polyline(&pts, true, sym_outline, 1.4);
                        }
                        LibPrim::Polyline { pts, filled } => {
                            let spts: Vec<(f32, f32)> = pts
                                .iter()
                                .map(|&(lx, ly)| {
                                    let (sx, sy) = sch_lib_to_sheet(sym, lx, ly);
                                    vp.map(sx, sy)
                                })
                                .collect();
                            if *filled && spts.len() >= 3 {
                                canvas.fill_polygon(&spts, sym_body_fill);
                            }
                            canvas.stroke_polyline(&spts, false, sym_outline, 1.3);
                        }
                        LibPrim::Circle { cx, cy, r, filled } => {
                            let (sx, sy) = sch_lib_to_sheet(sym, *cx, *cy);
                            let (px, py) = vp.map(sx, sy);
                            let pr = vp.scale_len(*r).max(1.2);
                            if *filled {
                                canvas.fill_circle(px, py, pr, sym_body_fill);
                            }
                            canvas.stroke_circle(px, py, pr, sym_outline, 1.3);
                        }
                        LibPrim::Arc { p0, pm, p1 } => {
                            let spts: Vec<(f32, f32)> = tessellate_arc_3pt(*p0, *pm, *p1, 12)
                                .into_iter()
                                .map(|(lx, ly)| {
                                    let (sx, sy) = sch_lib_to_sheet(sym, lx, ly);
                                    vp.map(sx, sy)
                                })
                                .collect();
                            canvas.stroke_polyline(&spts, false, sym_outline, 1.3);
                        }
                        LibPrim::Pin { x, y, angle_deg, length } => {
                            let rad = angle_deg.to_radians();
                            let ex = x + length * rad.cos();
                            let ey = y + length * rad.sin();
                            let (sx0, sy0) = sch_lib_to_sheet(sym, *x, *y);
                            let (sx1, sy1) = sch_lib_to_sheet(sym, ex, ey);
                            let (px0, py0) = vp.map(sx0, sy0);
                            let (px1, py1) = vp.map(sx1, sy1);
                            canvas.stroke_line(px0, py0, px1, py1, sym_pin_rgb, 1.1);
                            canvas.stroke_circle(px0, py0, 1.8, sym_pin_rgb, 0.9);
                        }
                    }
                }
            }
        }
        if !drew_any {
            let (cx, cy) = vp.map(sym.x, sym.y);
            let half = (vp.scale as f32 * 2.5).clamp(5.0, 14.0);
            canvas.fill_rect(cx - half, cy - half, 2.0 * half, 2.0 * half, sym_body_fill);
            canvas.stroke_rect(cx - half, cy - half, 2.0 * half, 2.0 * half, sym_outline, 1.3);
        }
    }

    // 5. Junctions & No-connects
    for &(jx, jy) in &sch.junctions {
        let (px, py) = vp.map(jx, jy);
        canvas.fill_circle(px, py, 2.8, (4, 120, 87, 255));
    }
    for &(nx, ny) in &sch.no_connects {
        let (px, py) = vp.map(nx, ny);
        let d = 3.5_f32;
        canvas.stroke_line(px - d, py - d, px + d, py + d, (37, 99, 235), 1.3);
        canvas.stroke_line(px - d, py + d, px + d, py - d, (37, 99, 235), 1.3);
    }

    // 6. Symbol Reference & Value Labels (coordinate-indexed RenderedLabels)
    let sym_lbl_sz = (vp.scale as f32 * 1.65).clamp(8.5, 13.0);
    for sym in &sch.symbols {
        let r = sym.reference.trim();
        if !r.is_empty() && !sym.is_power {
            let (rx, ry) = vp.map(sym.ref_pos.0, sym.ref_pos.1);
            canvas.draw_label(font, r, rx, ry, sym_lbl_sz, (15, 118, 110), "SYMBOL_REF");
        }
        let v = sym.value.trim();
        if !v.is_empty() {
            let (vx, vy) = vp.map(sym.val_pos.0, sym.val_pos.1);
            let col = if sym.is_power { (185, 28, 28) } else { (30, 41, 59) };
            let lay = if sym.is_power { "POWER" } else { "SYMBOL_VAL" };
            canvas.draw_label(font, v, vx, vy, (sym_lbl_sz * 0.92).max(8.0), col, lay);
        }
    }

    // 7. Net, Global, and Hierarchical Labels
    let net_lbl_sz = (vp.scale as f32 * 1.75).clamp(9.0, 14.0);
    for lbl in &sch.labels {
        let (lx, ly) = vp.map(lbl.x, lbl.y);
        let (col, bg_box) = match lbl.kind.as_str() {
            "global_label" => ((124, 45, 18), Some((255, 237, 213, 230))),
            "hierarchical_label" => ((109, 40, 217), Some((237, 233, 254, 230))),
            _ => ((30, 64, 175), None),
        };
        if let Some(bg) = bg_box {
            let bw = (lbl.text.chars().count() as f32 * net_lbl_sz * 0.58 + 8.0).max(20.0);
            canvas.fill_rect(lx - 2.0, ly - net_lbl_sz, bw, net_lbl_sz + 4.0, bg);
            canvas.stroke_rect(lx - 2.0, ly - net_lbl_sz, bw, net_lbl_sz + 4.0, col, 0.9);
        }
        canvas.draw_label(font, &lbl.text, lx + 2.0, ly, net_lbl_sz, col, "NET_LABEL");
    }

    let (pixmap, labels, svg, prim_count) = canvas.finish();
    let page = write_raster_page(
        dirs,
        &format!("{stem}-p00"),
        "Schematic",
        sch.symbols.len() + sch.wires.len() + sch.labels.len(),
        prim_count,
        pixmap,
        labels,
        svg,
        *opts,
    )?;
    Ok(vec![page])
}

// ============================================================================
// 3. Gerber RS-274X (`.gbr`, `.gtl`, `.gbl`, `.gko`, etc.)
// ============================================================================

#[derive(Debug, Clone)]
enum GerberAperture {
    Circle { diam_mm: f64 },
    Rect { w_mm: f64, h_mm: f64 },
    Obround { w_mm: f64, h_mm: f64 },
    Polygon { diam_mm: f64, vertices: usize, rot_deg: f64 },
    Macro { diam_mm: f64 },
}

impl GerberAperture {
    fn stroke_width_mm(&self) -> f64 {
        match self {
            GerberAperture::Circle { diam_mm } | GerberAperture::Macro { diam_mm } => *diam_mm,
            GerberAperture::Rect { w_mm, h_mm } | GerberAperture::Obround { w_mm, h_mm } => {
                w_mm.max(*h_mm)
            }
            GerberAperture::Polygon { diam_mm, .. } => *diam_mm,
        }
    }

    fn half_extent_mm(&self) -> (f64, f64) {
        match self {
            GerberAperture::Circle { diam_mm }
            | GerberAperture::Polygon { diam_mm, .. }
            | GerberAperture::Macro { diam_mm } => (diam_mm * 0.5, diam_mm * 0.5),
            GerberAperture::Rect { w_mm, h_mm } | GerberAperture::Obround { w_mm, h_mm } => {
                (w_mm * 0.5, h_mm * 0.5)
            }
        }
    }
}

#[derive(Debug, Clone)]
enum GerberOp {
    Draw { pts: Vec<(f64, f64)>, width_mm: f64, dark: bool },
    Flash { x: f64, y: f64, aperture: GerberAperture, dark: bool },
    Region { pts: Vec<(f64, f64)>, dark: bool },
}

#[derive(Debug, Clone)]
struct GerberLayer {
    layer_name: String,
    is_copper: bool,
    units: String,
    format_spec: String,
    aperture_count: usize,
    draw_count: usize,
    flash_count: usize,
    region_count: usize,
    ops: Vec<GerberOp>,
    bbox: BBox2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZeroSupp {
    Leading,
    Trailing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterpMode {
    Linear,
    ArcCw,
    ArcCcw,
}

fn infer_gerber_layer(filename: &str) -> (String, bool, (u8, u8, u8)) {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".gtl") || lower.contains("f_cu") || lower.contains("f.cu") || lower.contains("top_copper") {
        ("F.Cu".into(), true, (239, 68, 68))
    } else if lower.ends_with(".gbl") || lower.contains("b_cu") || lower.contains("b.cu") || lower.contains("bottom_copper") {
        ("B.Cu".into(), true, (56, 189, 248))
    } else if lower.ends_with(".gko") || lower.ends_with(".gm1") || lower.contains("edge_cuts") || lower.contains("outline") {
        ("Edge.Cuts".into(), false, (250, 204, 21))
    } else if lower.ends_with(".gto") || lower.contains("f_silk") {
        ("F.SilkS".into(), false, (241, 245, 249))
    } else if lower.ends_with(".gbo") || lower.contains("b_silk") {
        ("B.SilkS".into(), false, (203, 213, 225))
    } else if lower.ends_with(".gts") || lower.ends_with(".gbs") || lower.contains("mask") {
        ("Mask".into(), false, (52, 211, 153))
    } else {
        ("Gerber".into(), false, (251, 146, 60))
    }
}

fn decode_gerber_coord(raw: &str, int_digits: u32, dec_digits: u32, supp: ZeroSupp) -> Option<f64> {
    if raw.is_empty() {
        return None;
    }
    if raw.contains('.') {
        return raw.parse::<f64>().ok();
    }
    let (sign, digits) = if let Some(rest) = raw.strip_prefix('-') {
        (-1.0, rest)
    } else if let Some(rest) = raw.strip_prefix('+') {
        (1.0, rest)
    } else {
        (1.0, raw)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let scale = 10f64.powi(dec_digits as i32);
    match supp {
        ZeroSupp::Leading => {
            let v = digits.parse::<f64>().ok()?;
            Some(sign * v / scale)
        }
        ZeroSupp::Trailing => {
            let total = (int_digits + dec_digits) as usize;
            let mut padded = digits.to_string();
            while padded.len() < total {
                padded.push('0');
            }
            let v = padded.parse::<f64>().ok()?;
            Some(sign * v / scale)
        }
    }
}

/// Tokenize Gerber RS-274X into `(is_extended, body)` blocks — works seamlessly on
/// both multi-line KiCad Gerbers and unwrapped single-line Protel `.gtl` streams.
fn tokenize_gerber(raw: &str) -> Vec<(bool, String)> {
    let mut tokens = Vec::new();
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            i += 1;
            let start = i;
            while i < len && bytes[i] != b'%' {
                i += 1;
            }
            let block = &raw[start..i];
            if i < len && bytes[i] == b'%' {
                i += 1;
            }
            // Strip embedded CR/LF inside multi-line extended blocks (e.g. %AM...%)
            let clean: String = block.chars().filter(|&c| c != '\r' && c != '\n').collect();
            if !clean.is_empty() {
                tokens.push((true, clean));
            }
        } else {
            let start = i;
            while i < len && bytes[i] != b'*' && bytes[i] != b'%' {
                i += 1;
            }
            let cmd: String = raw[start..i]
                .chars()
                .filter(|&c| c != '\r' && c != '\n')
                .collect();
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                tokens.push((false, trimmed.to_string()));
            }
            if i < len && bytes[i] == b'*' {
                i += 1;
            }
        }
    }
    tokens
}

fn tessellate_gerber_arc(
    p0: (f64, f64),
    p1: (f64, f64),
    i_off: f64,
    j_off: f64,
    cw: bool,
    multi_quadrant: bool,
) -> Vec<(f64, f64)> {
    let (cx, cy) = if multi_quadrant {
        (p0.0 + i_off, p0.1 + j_off)
    } else {
        // Single-quadrant G74: i_off and j_off are unsigned magnitudes; pick best center.
        let ai = i_off.abs();
        let aj = j_off.abs();
        let candidates = [
            (p0.0 + ai, p0.1 + aj),
            (p0.0 + ai, p0.1 - aj),
            (p0.0 - ai, p0.1 + aj),
            (p0.0 - ai, p0.1 - aj),
        ];
        let mut best = (p0.0 + i_off, p0.1 + j_off);
        let mut best_err = f64::INFINITY;
        for (tx, ty) in candidates {
            let r0 = (p0.0 - tx).hypot(p0.1 - ty);
            let r1 = (p1.0 - tx).hypot(p1.1 - ty);
            let r_err = (r0 - r1).abs();
            let a0 = (p0.1 - ty).atan2(p0.0 - tx);
            let a1 = (p1.1 - ty).atan2(p1.0 - tx);
            let sweep = arc_sweep(a0, a1, cw, false);
            if sweep <= PI * 0.5 + 0.05 && r_err < best_err {
                best_err = r_err;
                best = (tx, ty);
            }
        }
        best
    };

    let r = (p0.0 - cx).hypot(p0.1 - cy);
    if r < 1e-9 {
        return vec![p0, p1];
    }
    let a0 = (p0.1 - cy).atan2(p0.0 - cx);
    let a1 = (p1.1 - cy).atan2(p1.0 - cx);
    let same_pt = (p0.0 - p1.0).hypot(p0.1 - p1.1) < 1e-6;
    let sweep = if same_pt && multi_quadrant {
        if cw { -2.0 * PI } else { 2.0 * PI }
    } else {
        let mag = arc_sweep(a0, a1, cw, multi_quadrant);
        if cw { -mag } else { mag }
    };

    let steps = ((sweep.abs() / (5.0_f64.to_radians())).ceil() as usize).clamp(4, 72);
    let mut pts = Vec::with_capacity(steps + 1);
    for k in 0..=steps {
        let t = k as f64 / steps as f64;
        let a = a0 + sweep * t;
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
    pts
}

fn arc_sweep(a0: f64, a1: f64, cw: bool, multi_quadrant: bool) -> f64 {
    let mut diff = if cw { a0 - a1 } else { a1 - a0 };
    while diff < 0.0 {
        diff += 2.0 * PI;
    }
    while diff >= 2.0 * PI {
        diff -= 2.0 * PI;
    }
    if diff < 1e-6 && multi_quadrant {
        2.0 * PI
    } else {
        diff
    }
}

fn parse_aperture_def(stmt: &str, unit_to_mm: f64) -> Option<(u32, GerberAperture)> {
    let rest = stmt.strip_prefix("ADD")?;
    let num_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    let code = rest[..num_end].parse::<u32>().ok()?;
    let spec = &rest[num_end..];
    let (shape_str, params_str) = match spec.split_once(',') {
        Some((s, p)) => (s, p),
        None => (spec, ""),
    };
    let params: Vec<f64> = params_str
        .split('X')
        .filter_map(|p| p.trim().parse::<f64>().ok())
        .collect();

    let ap = match shape_str {
        "C" => GerberAperture::Circle {
            diam_mm: params.first().copied().unwrap_or(0.0) * unit_to_mm,
        },
        "R" => {
            let w = params.first().copied().unwrap_or(0.0) * unit_to_mm;
            let h = params.get(1).copied().unwrap_or(w / unit_to_mm) * unit_to_mm;
            GerberAperture::Rect { w_mm: w, h_mm: h }
        }
        "O" => {
            let w = params.first().copied().unwrap_or(0.0) * unit_to_mm;
            let h = params.get(1).copied().unwrap_or(w / unit_to_mm) * unit_to_mm;
            GerberAperture::Obround { w_mm: w, h_mm: h }
        }
        "P" => {
            let diam = params.first().copied().unwrap_or(0.0) * unit_to_mm;
            let verts = params.get(1).copied().unwrap_or(6.0).round() as usize;
            let rot = params.get(2).copied().unwrap_or(0.0);
            GerberAperture::Polygon {
                diam_mm: diam,
                vertices: verts.clamp(3, 24),
                rot_deg: rot,
            }
        }
        _ => GerberAperture::Macro {
            diam_mm: params.first().copied().unwrap_or(0.02) * unit_to_mm,
        },
    };
    Some((code, ap))
}

fn parse_gerber(raw: &str, filename: &str) -> Result<GerberLayer, String> {
    let tokens = tokenize_gerber(raw);
    if tokens.is_empty() {
        return Err("gerber: empty file".into());
    }

    let (layer_name, is_copper, _) = infer_gerber_layer(filename);
    let mut zero_supp = ZeroSupp::Leading;
    let mut absolute = true;
    let mut x_int = 2u32;
    let mut x_dec = 4u32;
    let mut y_int = 2u32;
    let mut y_dec = 4u32;
    let mut unit_to_mm = 25.4_f64; // default inch unless %MOMM*%
    let mut units_label = "IN".to_string();
    let mut fmt_spec = "FSLAX24Y24".to_string();
    let mut dark = true;

    let mut apertures: HashMap<u32, GerberAperture> = HashMap::new();
    let mut current_ap: Option<u32> = None;
    let mut interp = InterpMode::Linear;
    let mut multi_quadrant = false;
    let mut in_region = false;
    let mut region_pts: Vec<(f64, f64)> = Vec::new();
    let mut last_d_op: u32 = 2; // modal D-code

    let mut cur_x = 0.0_f64;
    let mut cur_y = 0.0_f64;
    let mut ops: Vec<GerberOp> = Vec::new();
    let mut draw_count = 0usize;
    let mut flash_count = 0usize;
    let mut region_count = 0usize;
    let mut bbox = BBox2::empty();

    for (is_ext, body) in tokens {
        if is_ext {
            for stmt in body.split('*').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(rest) = stmt.strip_prefix("FS") {
                    fmt_spec = stmt.to_string();
                    let b = rest.as_bytes();
                    let mut k = 0usize;
                    if k < b.len() && (b[k] == b'L' || b[k] == b'T') {
                        zero_supp = if b[k] == b'T' {
                            ZeroSupp::Trailing
                        } else {
                            ZeroSupp::Leading
                        };
                        k += 1;
                    }
                    if k < b.len() && (b[k] == b'A' || b[k] == b'I') {
                        absolute = b[k] == b'A';
                        k += 1;
                    }
                    let tail = &rest[k..];
                    if let Some(xi) = tail.find('X') {
                        let xb = &tail.as_bytes()[xi + 1..];
                        if xb.len() >= 2 && xb[0].is_ascii_digit() && xb[1].is_ascii_digit() {
                            x_int = (xb[0] - b'0') as u32;
                            x_dec = (xb[1] - b'0') as u32;
                        }
                    }
                    if let Some(yi) = tail.find('Y') {
                        let yb = &tail.as_bytes()[yi + 1..];
                        if yb.len() >= 2 && yb[0].is_ascii_digit() && yb[1].is_ascii_digit() {
                            y_int = (yb[0] - b'0') as u32;
                            y_dec = (yb[1] - b'0') as u32;
                        }
                    }
                } else if stmt == "MOIN" {
                    unit_to_mm = 25.4;
                    units_label = "IN".into();
                } else if stmt == "MOMM" {
                    unit_to_mm = 1.0;
                    units_label = "MM".into();
                } else if stmt == "LPD" {
                    dark = true;
                } else if stmt == "LPC" {
                    dark = false;
                } else if stmt.starts_with("ADD") {
                    if let Some((code, ap)) = parse_aperture_def(stmt, unit_to_mm) {
                        apertures.insert(code, ap);
                    }
                }
            }
            continue;
        }

        // Standard command block
        let cmd = body.as_str();
        if cmd.starts_with("G04") || cmd == "M02" || cmd == "M00" {
            continue;
        }
        if cmd == "G70" {
            unit_to_mm = 25.4;
            units_label = "IN".into();
            continue;
        }
        if cmd == "G71" {
            unit_to_mm = 1.0;
            units_label = "MM".into();
            continue;
        }
        if cmd == "G90" {
            absolute = true;
            continue;
        }
        if cmd == "G91" {
            absolute = false;
            continue;
        }
        if cmd == "G74" {
            multi_quadrant = false;
            continue;
        }
        if cmd == "G75" {
            multi_quadrant = true;
            continue;
        }
        if cmd == "G36" {
            in_region = true;
            region_pts.clear();
            continue;
        }
        if cmd == "G37" {
            if region_pts.len() >= 3 {
                for &(rx, ry) in &region_pts {
                    bbox.include(rx, ry);
                }
                ops.push(GerberOp::Region {
                    pts: std::mem::take(&mut region_pts),
                    dark,
                });
                region_count += 1;
            }
            in_region = false;
            continue;
        }

        // Parse inline G-codes, X/Y/I/J coordinates, and D-codes within the block
        let bytes = cmd.as_bytes();
        let mut p = 0usize;
        let mut x_val: Option<f64> = None;
        let mut y_val: Option<f64> = None;
        let mut i_val: Option<f64> = None;
        let mut j_val: Option<f64> = None;
        let mut d_code: Option<u32> = None;

        while p < bytes.len() {
            let letter = bytes[p];
            if !letter.is_ascii_alphabetic() {
                p += 1;
                continue;
            }
            p += 1;
            let start = p;
            while p < bytes.len()
                && (bytes[p].is_ascii_digit() || matches!(bytes[p], b'+' | b'-' | b'.'))
            {
                p += 1;
            }
            let num_str = &cmd[start..p];
            match letter {
                b'G' => match num_str.parse::<u32>().ok() {
                    Some(1) => interp = InterpMode::Linear,
                    Some(2) => interp = InterpMode::ArcCw,
                    Some(3) => interp = InterpMode::ArcCcw,
                    Some(36) => {
                        in_region = true;
                        region_pts.clear();
                    }
                    Some(37) => {
                        if region_pts.len() >= 3 {
                            for &(rx, ry) in &region_pts {
                                bbox.include(rx, ry);
                            }
                            ops.push(GerberOp::Region {
                                pts: std::mem::take(&mut region_pts),
                                dark,
                            });
                            region_count += 1;
                        }
                        in_region = false;
                    }
                    Some(70) => {
                        unit_to_mm = 25.4;
                        units_label = "IN".into();
                    }
                    Some(71) => {
                        unit_to_mm = 1.0;
                        units_label = "MM".into();
                    }
                    Some(74) => multi_quadrant = false,
                    Some(75) => multi_quadrant = true,
                    Some(90) => absolute = true,
                    Some(91) => absolute = false,
                    _ => {}
                },
                b'X' => {
                    if let Some(v) = decode_gerber_coord(num_str, x_int, x_dec, zero_supp) {
                        x_val = Some(v * unit_to_mm);
                    }
                }
                b'Y' => {
                    if let Some(v) = decode_gerber_coord(num_str, y_int, y_dec, zero_supp) {
                        y_val = Some(v * unit_to_mm);
                    }
                }
                b'I' => {
                    if let Some(v) = decode_gerber_coord(num_str, x_int, x_dec, zero_supp) {
                        i_val = Some(v * unit_to_mm);
                    }
                }
                b'J' => {
                    if let Some(v) = decode_gerber_coord(num_str, y_int, y_dec, zero_supp) {
                        j_val = Some(v * unit_to_mm);
                    }
                }
                b'D' => {
                    if let Ok(d) = num_str.parse::<u32>() {
                        if d >= 10 {
                            current_ap = Some(d);
                        } else {
                            d_code = Some(d);
                        }
                    }
                }
                _ => {}
            }
        }

        let has_coords = x_val.is_some() || y_val.is_some() || i_val.is_some() || j_val.is_some();
        let op_d = match d_code {
            Some(d) => {
                last_d_op = d;
                Some(d)
            }
            None if has_coords => Some(last_d_op),
            None => None,
        };

        let next_x = match x_val {
            Some(v) => if absolute { v } else { cur_x + v },
            None => cur_x,
        };
        let next_y = match y_val {
            Some(v) => if absolute { v } else { cur_y + v },
            None => cur_y,
        };

        match op_d {
            Some(1) => {
                let pts = match interp {
                    InterpMode::Linear => vec![(cur_x, cur_y), (next_x, next_y)],
                    InterpMode::ArcCw => tessellate_gerber_arc(
                        (cur_x, cur_y),
                        (next_x, next_y),
                        i_val.unwrap_or(0.0),
                        j_val.unwrap_or(0.0),
                        true,
                        multi_quadrant,
                    ),
                    InterpMode::ArcCcw => tessellate_gerber_arc(
                        (cur_x, cur_y),
                        (next_x, next_y),
                        i_val.unwrap_or(0.0),
                        j_val.unwrap_or(0.0),
                        false,
                        multi_quadrant,
                    ),
                };
                if in_region {
                    if region_pts.is_empty() {
                        region_pts.push((cur_x, cur_y));
                    }
                    region_pts.extend_from_slice(&pts[1..]);
                } else {
                    let width_mm = current_ap
                        .and_then(|c| apertures.get(&c))
                        .map(GerberAperture::stroke_width_mm)
                        .unwrap_or(0.15);
                    let half = width_mm * 0.5;
                    for &(px, py) in &pts {
                        bbox.include_circle(px, py, half);
                    }
                    ops.push(GerberOp::Draw { pts, width_mm, dark });
                }
                draw_count += 1;
                cur_x = next_x;
                cur_y = next_y;
            }
            Some(2) => {
                if in_region && region_pts.len() >= 3 {
                    for &(rx, ry) in &region_pts {
                        bbox.include(rx, ry);
                    }
                    ops.push(GerberOp::Region {
                        pts: std::mem::take(&mut region_pts),
                        dark,
                    });
                    region_count += 1;
                }
                cur_x = next_x;
                cur_y = next_y;
                if in_region {
                    region_pts.clear();
                    region_pts.push((cur_x, cur_y));
                }
            }
            Some(3) => {
                cur_x = next_x;
                cur_y = next_y;
                let ap = current_ap
                    .and_then(|c| apertures.get(&c))
                    .cloned()
                    .unwrap_or(GerberAperture::Circle { diam_mm: 0.5 });
                let (hx, hy) = ap.half_extent_mm();
                bbox.include(cur_x - hx, cur_y - hy);
                bbox.include(cur_x + hx, cur_y + hy);
                ops.push(GerberOp::Flash { x: cur_x, y: cur_y, aperture: ap, dark });
                flash_count += 1;
            }
            _ => {}
        }
    }

    Ok(GerberLayer {
        layer_name,
        is_copper,
        units: units_label,
        format_spec: fmt_spec,
        aperture_count: apertures.len(),
        draw_count,
        flash_count,
        region_count,
        ops,
        bbox,
    })
}

fn build_gerber_index(g: &GerberLayer, file: &str, parse_ms: u128) -> IndexDoc {
    let mut doc = IndexDoc::new(
        file,
        CadFormat::Gerber,
        format!("RS-274X ({}, {})", g.format_spec, g.units),
        parse_ms,
    );
    let mut hist = BTreeMap::new();
    hist.insert("Aperture".into(), g.aperture_count);
    hist.insert("Draw".into(), g.draw_count);
    if g.flash_count > 0 {
        hist.insert("Flash".into(), g.flash_count);
    }
    if g.region_count > 0 {
        hist.insert("Region".into(), g.region_count);
    }

    let entity_count = g.draw_count + g.flash_count + g.region_count;
    doc.entity_count = entity_count;
    doc.layer_count = 1;
    doc.layers = vec![g.layer_name.clone()];
    doc.histogram = hist;
    doc.text_samples = vec![
        format!("Layer: {}", g.layer_name),
        format!("Apertures: {}", g.aperture_count),
    ];
    doc.layouts = vec![LayoutMeta {
        name: format!("Gerber {}", g.layer_name),
        paper_w: g.bbox.width(),
        paper_h: g.bbox.height(),
        entity_count,
    }];
    doc.pcb = Some(PcbMeta {
        kind: "gerber".into(),
        board_width_mm: g.bbox.valid.then(|| g.bbox.width()),
        board_height_mm: g.bbox.valid.then(|| g.bbox.height()),
        thickness_mm: None,
        copper_layers: if g.is_copper { 1 } else { 0 },
        layers: vec![g.layer_name.clone()],
        net_count: 0,
        nets: Vec::new(),
        footprint_count: 0,
        footprints: Vec::new(),
        bom: Vec::new(),
        track_count: g.draw_count,
        via_count: 0,
        pad_count: g.flash_count,
        drill_tools: Vec::new(),
        drill_hit_count: 0,
        sheet_title: Some(g.layer_name.clone()),
        symbol_count: 0,
    });
    doc
}

fn draw_gerber_flash(
    canvas: &mut Canvas2d,
    vp: &Viewport2d,
    x: f64,
    y: f64,
    ap: &GerberAperture,
    rgba: (u8, u8, u8, u8),
) {
    let (cx, cy) = vp.map(x, y);
    match ap {
        GerberAperture::Circle { diam_mm } | GerberAperture::Macro { diam_mm } => {
            let r = vp.scale_len(*diam_mm * 0.5).max(1.2);
            canvas.fill_circle(cx, cy, r, rgba);
        }
        GerberAperture::Rect { w_mm, h_mm } => {
            let w = vp.scale_len(*w_mm).max(2.0);
            let h = vp.scale_len(*h_mm).max(2.0);
            canvas.fill_rect(cx - w * 0.5, cy - h * 0.5, w, h, rgba);
        }
        GerberAperture::Obround { w_mm, h_mm } => {
            let hw = w_mm * 0.5;
            let hh = h_mm * 0.5;
            let r = hw.min(hh);
            let pts = rounded_rect_board_pts(x, y, 0.0, hw, hh, r);
            let spts: Vec<(f32, f32)> = pts.iter().map(|&(px, py)| vp.map(px, py)).collect();
            canvas.fill_polygon(&spts, rgba);
        }
        GerberAperture::Polygon { diam_mm, vertices, rot_deg } => {
            let r = (*diam_mm * 0.5).max(0.05);
            let a0 = rot_deg.to_radians();
            let spts: Vec<(f32, f32)> = (0..*vertices)
                .map(|i| {
                    let a = a0 + 2.0 * PI * (i as f64 / *vertices as f64);
                    vp.map(x + r * a.cos(), y + r * a.sin())
                })
                .collect();
            canvas.fill_polygon(&spts, rgba);
        }
    }
}

fn render_gerber(
    g: &GerberLayer,
    display_name: &str,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<Vec<PageImage>, String> {
    let (_, _, layer_rgb) = infer_gerber_layer(display_name);
    let aspect = if g.bbox.valid && g.bbox.height() > 1e-3 {
        g.bbox.width() / g.bbox.height()
    } else {
        1.35
    };
    let (cw, ch) = canvas_size(opts, aspect, 800, 560);
    let bg = (15, 23, 42);
    let mut canvas = Canvas2d::new(cw, ch, bg, opts.export_svg)?;

    let dim_str = if g.bbox.valid {
        format!("{:.2} x {:.2} mm", g.bbox.width(), g.bbox.height())
    } else {
        "n/a".into()
    };
    let subtitle = format!(
        "Gerber {} ({}) | {} | {} apertures | {} draws | {} flashes | {} regions",
        g.layer_name,
        g.format_spec,
        dim_str,
        g.aperture_count,
        g.draw_count,
        g.flash_count,
        g.region_count
    );
    let top_y = canvas.draw_header(font, display_name, &subtitle, true);
    let vp = Viewport2d::fit(
        g.bbox,
        16.0,
        top_y + 8.0,
        cw as f32 - 32.0,
        ch as f32 - top_y - 24.0,
        24.0,
        true,
    );

    // Subtle layer bounding frame
    if g.bbox.valid {
        let (x0, y0) = vp.map(g.bbox.min_x, g.bbox.max_y);
        let (x1, y1) = vp.map(g.bbox.max_x, g.bbox.min_y);
        canvas.stroke_rect(x0, y0, (x1 - x0).abs(), (y1 - y0).abs(), (51, 65, 85), 1.0);
    }

    let dark_rgba = (layer_rgb.0, layer_rgb.1, layer_rgb.2, 255);
    let clear_rgba = (bg.0, bg.1, bg.2, 255);

    for op in &g.ops {
        match op {
            GerberOp::Region { pts, dark } => {
                let spts: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| vp.map(x, y)).collect();
                let col = if *dark {
                    (layer_rgb.0, layer_rgb.1, layer_rgb.2, 200)
                } else {
                    clear_rgba
                };
                canvas.fill_polygon(&spts, col);
            }
            GerberOp::Draw { pts, width_mm, dark } => {
                let spts: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| vp.map(x, y)).collect();
                let col = if *dark { layer_rgb } else { bg };
                let w_px = vp.scale_len(*width_mm).max(0.9);
                canvas.stroke_polyline(&spts, false, col, w_px);
            }
            GerberOp::Flash { x, y, aperture, dark } => {
                let col = if *dark { dark_rgba } else { clear_rgba };
                draw_gerber_flash(&mut canvas, &vp, *x, *y, aperture, col);
            }
        }
    }

    // Bottom-right summary box with coordinate-indexed RenderedLabels
    let note_sz = (ch as f32 * 0.018).clamp(11.0, 15.0);
    let notes = [
        format!("Span: {dim_str}"),
        format!("Apertures: {}", g.aperture_count),
        format!("Draws: {}  Flashes: {}", g.draw_count, g.flash_count),
    ];
    let line_h = note_sz * 1.45;
    let box_h = line_h * notes.len() as f32 + 16.0;
    let box_w = 260.0_f32.min(cw as f32 * 0.42);
    let bx = cw as f32 - 12.0 - box_w;
    let by = ch as f32 - 12.0 - box_h;
    canvas.fill_rect(bx, by, box_w, box_h, (30, 41, 59, 235));
    canvas.stroke_rect(bx, by, box_w, box_h, (100, 116, 139), 1.0);
    for (idx, line) in notes.iter().enumerate() {
        canvas.draw_label(
            font,
            line,
            bx + 12.0,
            by + 10.0 + note_sz + idx as f32 * line_h,
            note_sz,
            (226, 232, 240),
            "STATS",
        );
    }

    let (pixmap, labels, svg, prim_count) = canvas.finish();
    let page_name = format!("Gerber {}", g.layer_name);
    let page = write_raster_page(
        dirs,
        &format!("{stem}-p00"),
        &page_name,
        g.draw_count + g.flash_count + g.region_count,
        prim_count,
        pixmap,
        labels,
        svg,
        *opts,
    )?;
    Ok(vec![page])
}

// ============================================================================
// 4. Excellon Drill (`.drl`, `.xln`)
// ============================================================================

#[derive(Debug, Clone)]
struct DrillHit {
    x_mm: f64,
    y_mm: f64,
    tool_id: u32,
}

#[derive(Debug, Clone)]
struct ExcellonDrill {
    units: String,
    zero_supp: ZeroSupp,
    tools: BTreeMap<u32, f64>, // tool_id -> diameter_mm
    hits: Vec<DrillHit>,
    bbox: BBox2,
}

fn parse_excellon_coord(raw: &str, int_d: u32, dec_d: u32, supp: ZeroSupp) -> Option<f64> {
    decode_gerber_coord(raw, int_d, dec_d, supp)
}

fn parse_excellon(raw: &str) -> Result<ExcellonDrill, String> {
    let mut unit_to_mm = 25.4_f64;
    let mut units_label = "INCH".to_string();
    let mut zero_supp = ZeroSupp::Leading; // TZ = trailing zeros kept => leading zeros omitted
    let mut int_digits = 2u32;
    let mut dec_digits = 4u32;
    let mut explicit_format = false;
    let mut absolute = true;
    let mut in_header = false;

    let mut raw_tools: BTreeMap<u32, f64> = BTreeMap::new(); // stored in mm once parsed
    let mut tool_raw_vals: BTreeMap<u32, (f64, bool)> = BTreeMap::new(); // (raw_diam, had_units)
    let mut cur_tool: Option<u32> = None;
    let mut cur_x = 0.0_f64;
    let mut cur_y = 0.0_f64;
    let mut hits: Vec<DrillHit> = Vec::new();
    let mut bbox = BBox2::empty();
    let mut saw_units = false;

    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if s.starts_with(';') {
            // Inspect KiCad format comment e.g. `;FORMAT={2:4/ absolute / inch / keep zeros}`
            if let Some(pos) = s.find("FORMAT={") {
                let tail = &s[pos + 8..];
                if let Some(colon) = tail.find(':') {
                    let a = tail[..colon].trim().parse::<u32>().ok();
                    let b_str: String = tail[colon + 1..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    let b = b_str.parse::<u32>().ok();
                    if let (Some(a), Some(b)) = (a, b) {
                        int_digits = a;
                        dec_digits = b;
                        explicit_format = true;
                    }
                }
            }
            continue;
        }

        let upper = s.to_ascii_uppercase();
        if upper == "M48" {
            in_header = true;
            continue;
        }
        if upper == "%" || upper == "M95" {
            in_header = false;
            continue;
        }
        if upper == "M30" || upper == "M00" {
            break;
        }
        if upper == "G90" {
            absolute = true;
            continue;
        }
        if upper == "G91" {
            absolute = false;
            continue;
        }
        if upper == "M71" {
            unit_to_mm = 1.0;
            units_label = "METRIC".into();
            if !explicit_format {
                int_digits = 3;
                dec_digits = 3;
            }
            saw_units = true;
            continue;
        }
        if upper == "M72" {
            unit_to_mm = 25.4;
            units_label = "INCH".into();
            if !explicit_format {
                int_digits = 2;
                dec_digits = 4;
            }
            saw_units = true;
            continue;
        }

        if upper.starts_with("INCH") || upper.starts_with("METRIC") {
            let is_metric = upper.starts_with("METRIC");
            unit_to_mm = if is_metric { 1.0 } else { 25.4 };
            units_label = if is_metric { "METRIC".into() } else { "INCH".into() };
            saw_units = true;
            if !explicit_format {
                if is_metric {
                    int_digits = 3;
                    dec_digits = 3;
                } else {
                    int_digits = 2;
                    dec_digits = 4;
                }
            }
            for part in upper.split(',').skip(1) {
                let p = part.trim();
                if p == "TZ" {
                    zero_supp = ZeroSupp::Leading;
                } else if p == "LZ" {
                    zero_supp = ZeroSupp::Trailing;
                } else if let Some((l, r)) = p.split_once('.') {
                    if l.bytes().all(|b| b == b'0') && r.bytes().all(|b| b == b'0') {
                        int_digits = l.len() as u32;
                        dec_digits = r.len() as u32;
                        explicit_format = true;
                    }
                }
            }
            continue;
        }

        if upper.starts_with("FMAT") || upper.starts_with("ICI") || upper.starts_with("VER") || upper == "G05" {
            continue;
        }

        // Tool definition (T01C0.0394...) or tool selection (T01 / T1)
        if let Some(rest) = upper.strip_prefix('T') {
            let num_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            if let Ok(tid) = rest[..num_end].parse::<u32>() {
                let after = &rest[num_end..];
                if let Some(c_pos) = after.find('C') {
                    let diam_str: String = after[c_pos + 1..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit() || *c == '.')
                        .collect();
                    if let Ok(d) = diam_str.parse::<f64>() {
                        tool_raw_vals.insert(tid, (d, saw_units));
                        raw_tools.insert(tid, d * unit_to_mm);
                    }
                } else if !in_header {
                    cur_tool = if tid == 0 { None } else { Some(tid) };
                }
                continue;
            }
        }

        // Drill coordinate hit: X...Y... (or modal X... / Y...)
        if !in_header && (upper.contains('X') || upper.contains('Y')) {
            // Handle G85 slot by parsing first coordinate pair (and optionally end point)
            let coord_part = upper.split("G85").next().unwrap_or(&upper);
            let bytes = coord_part.as_bytes();
            let mut p = 0usize;
            let mut x_v: Option<f64> = None;
            let mut y_v: Option<f64> = None;
            while p < bytes.len() {
                let c = bytes[p];
                if c == b'X' || c == b'Y' {
                    p += 1;
                    let start = p;
                    while p < bytes.len()
                        && (bytes[p].is_ascii_digit() || matches!(bytes[p], b'+' | b'-' | b'.'))
                    {
                        p += 1;
                    }
                    let tok = &coord_part[start..p];
                    if let Some(v) = parse_excellon_coord(tok, int_digits, dec_digits, zero_supp) {
                        if c == b'X' {
                            x_v = Some(v * unit_to_mm);
                        } else {
                            y_v = Some(v * unit_to_mm);
                        }
                    }
                } else {
                    p += 1;
                }
            }
            if x_v.is_some() || y_v.is_some() {
                let nx = match x_v {
                    Some(v) => if absolute { v } else { cur_x + v },
                    None => cur_x,
                };
                let ny = match y_v {
                    Some(v) => if absolute { v } else { cur_y + v },
                    None => cur_y,
                };
                cur_x = nx;
                cur_y = ny;
                if let Some(tid) = cur_tool {
                    let r = raw_tools.get(&tid).copied().unwrap_or(0.8) * 0.5;
                    bbox.include_circle(cur_x, cur_y, r);
                    hits.push(DrillHit { x_mm: cur_x, y_mm: cur_y, tool_id: tid });
                }
            }
        }
    }

    // Reconcile tools defined before unit directive if any
    for (tid, (d, had_u)) in tool_raw_vals {
        if !had_u {
            raw_tools.insert(tid, d * unit_to_mm);
        }
    }

    if raw_tools.is_empty() && hits.is_empty() {
        return Err("excellon: no drill tools or hits found".into());
    }

    Ok(ExcellonDrill {
        units: units_label,
        zero_supp,
        tools: raw_tools,
        hits,
        bbox,
    })
}

fn build_drill_tools_meta(drill: &ExcellonDrill) -> Vec<DrillToolMeta> {
    let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
    for h in &drill.hits {
        *counts.entry(h.tool_id).or_default() += 1;
    }
    let mut all_ids: BTreeSet<u32> = drill.tools.keys().copied().collect();
    all_ids.extend(counts.keys().copied());

    all_ids
        .into_iter()
        .map(|tid| DrillToolMeta {
            tool: format!("T{tid}"),
            diameter_mm: drill.tools.get(&tid).copied().unwrap_or(0.0),
            hit_count: counts.get(&tid).copied().unwrap_or(0),
        })
        .collect()
}

fn build_drill_index(drill: &ExcellonDrill, file: &str, parse_ms: u128) -> IndexDoc {
    let z_str = match drill.zero_supp {
        ZeroSupp::Leading => "TZ",
        ZeroSupp::Trailing => "LZ",
    };
    let mut doc = IndexDoc::new(
        file,
        CadFormat::Drill,
        format!("Excellon ({}, {z_str})", drill.units),
        parse_ms,
    );
    let tool_metas = build_drill_tools_meta(drill);

    let mut hist = BTreeMap::new();
    hist.insert("DrillTool".into(), tool_metas.len());
    hist.insert("DrillHit".into(), drill.hits.len());

    let samples: Vec<String> = tool_metas
        .iter()
        .map(|t| format!("{}: {:.2} mm ({} hits)", t.tool, t.diameter_mm, t.hit_count))
        .collect();

    doc.entity_count = drill.hits.len();
    doc.layer_count = 1;
    doc.layers = vec!["Drill".into()];
    doc.histogram = hist;
    doc.text_samples = samples;
    doc.layouts = vec![LayoutMeta {
        name: "Drill Map".into(),
        paper_w: drill.bbox.width(),
        paper_h: drill.bbox.height(),
        entity_count: drill.hits.len(),
    }];
    doc.pcb = Some(PcbMeta {
        kind: "drill".into(),
        board_width_mm: drill.bbox.valid.then(|| drill.bbox.width()),
        board_height_mm: drill.bbox.valid.then(|| drill.bbox.height()),
        thickness_mm: None,
        copper_layers: 0,
        layers: vec!["Drill".into()],
        net_count: 0,
        nets: Vec::new(),
        footprint_count: 0,
        footprints: Vec::new(),
        bom: Vec::new(),
        track_count: 0,
        via_count: 0,
        pad_count: 0,
        drill_tools: tool_metas,
        drill_hit_count: drill.hits.len(),
        sheet_title: Some("Drill Map".into()),
        symbol_count: 0,
    });
    doc
}

const DRILL_PALETTE: [(u8, u8, u8); 8] = [
    (56, 189, 248),  // sky cyan
    (250, 204, 21),  // amber yellow
    (244, 63, 94),   // rose
    (52, 211, 153),  // emerald
    (167, 139, 250), // violet
    (251, 146, 60),  // orange
    (163, 230, 53),  // lime
    (244, 114, 182), // pink
];

fn render_drill(
    drill: &ExcellonDrill,
    display_name: &str,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<Vec<PageImage>, String> {
    let tool_metas = build_drill_tools_meta(drill);
    let aspect = if drill.bbox.valid && drill.bbox.height() > 1e-3 {
        (drill.bbox.width() / drill.bbox.height() * 1.28).clamp(1.0, 2.0)
    } else {
        1.45
    };
    let (cw, ch) = canvas_size(opts, aspect, 840, 560);
    let mut canvas = Canvas2d::new(cw, ch, (15, 23, 42), opts.export_svg)?;

    let span_str = if drill.bbox.valid {
        format!("{:.2} x {:.2} mm", drill.bbox.width(), drill.bbox.height())
    } else {
        "n/a".into()
    };
    let subtitle = format!(
        "Excellon Drill ({}) | Span: {} | {} tools | {} hits",
        drill.units,
        span_str,
        tool_metas.len(),
        drill.hits.len()
    );
    let top_y = canvas.draw_header(font, display_name, &subtitle, true);

    let legend_w = (cw as f32 * 0.28).clamp(220.0, 320.0);
    let plot_x = 16.0_f32;
    let plot_y = top_y + 10.0;
    let plot_w = (cw as f32 - legend_w - 40.0).max(200.0);
    let plot_h = (ch as f32 - top_y - 26.0).max(200.0);

    let vp = Viewport2d::fit(drill.bbox, plot_x, plot_y, plot_w, plot_h, 24.0, true);

    // Subtle drill span frame
    if drill.bbox.valid {
        let (x0, y0) = vp.map(drill.bbox.min_x, drill.bbox.max_y);
        let (x1, y1) = vp.map(drill.bbox.max_x, drill.bbox.min_y);
        canvas.fill_rect(x0, y0, (x1 - x0).abs(), (y1 - y0).abs(), (22, 33, 52, 255));
        canvas.stroke_rect(x0, y0, (x1 - x0).abs(), (y1 - y0).abs(), (71, 85, 105), 1.2);
    }

    // Color assignment by tool order
    let mut tool_colors: HashMap<u32, (u8, u8, u8)> = HashMap::new();
    for (idx, tm) in tool_metas.iter().enumerate() {
        if let Some(tid) = tm.tool.strip_prefix('T').and_then(|s| s.parse::<u32>().ok()) {
            tool_colors.insert(tid, DRILL_PALETTE[idx % DRILL_PALETTE.len()]);
        }
    }

    // Draw scaled drill circles + crosshair marks
    for h in &drill.hits {
        let col = tool_colors
            .get(&h.tool_id)
            .copied()
            .unwrap_or(DRILL_PALETTE[0]);
        let diam_mm = drill.tools.get(&h.tool_id).copied().unwrap_or(0.8);
        let (cx, cy) = vp.map(h.x_mm, h.y_mm);
        let r_px = vp.scale_len(diam_mm * 0.5).max(3.0);
        let cross = r_px + 2.5;
        canvas.fill_circle(cx, cy, r_px, (col.0, col.1, col.2, 70));
        canvas.stroke_circle(cx, cy, r_px, col, 1.4);
        canvas.stroke_line(cx - cross, cy, cx + cross, cy, col, 0.9);
        canvas.stroke_line(cx, cy - cross, cx, cy + cross, col, 0.9);
    }

    // Drill Table Legend Panel
    let lx = plot_x + plot_w + 12.0;
    let ly = plot_y;
    canvas.fill_rect(lx, ly, legend_w, plot_h, (30, 41, 59, 245));
    canvas.stroke_rect(lx, ly, legend_w, plot_h, (71, 85, 105), 1.2);

    let hdr_sz = (ch as f32 * 0.022).clamp(12.0, 17.0);
    let row_sz = (ch as f32 * 0.018).clamp(10.5, 14.5);
    canvas.draw_label(
        font,
        "DRILL TABLE",
        lx + 12.0,
        ly + hdr_sz + 10.0,
        hdr_sz,
        (248, 250, 252),
        "DRILL_LEGEND",
    );
    canvas.stroke_line(
        lx + 10.0,
        ly + hdr_sz + 18.0,
        lx + legend_w - 10.0,
        ly + hdr_sz + 18.0,
        (71, 85, 105),
        1.0,
    );

    let mut cur_y = ly + hdr_sz + 34.0;
    let row_h = row_sz * 1.7;
    for (idx, tm) in tool_metas.iter().enumerate() {
        let col = DRILL_PALETTE[idx % DRILL_PALETTE.len()];
        canvas.fill_circle(lx + 18.0, cur_y - row_sz * 0.35, 5.0, (col.0, col.1, col.2, 255));
        let row_text = format!("{}: {:.2} mm ({} hits)", tm.tool, tm.diameter_mm, tm.hit_count);
        canvas.draw_label(
            font,
            &row_text,
            lx + 30.0,
            cur_y,
            row_sz,
            (226, 232, 240),
            "DRILL_TABLE",
        );
        cur_y += row_h;
    }

    let summary_y = (cur_y + 12.0).min(ly + plot_h - row_sz * 2.2);
    canvas.stroke_line(
        lx + 10.0,
        summary_y - row_sz,
        lx + legend_w - 10.0,
        summary_y - row_sz,
        (71, 85, 105),
        1.0,
    );
    canvas.draw_label(
        font,
        &format!("Total: {} hits ({} tools)", drill.hits.len(), tool_metas.len()),
        lx + 12.0,
        summary_y + 4.0,
        row_sz,
        (248, 250, 252),
        "DRILL_TABLE",
    );
    canvas.draw_label(
        font,
        &format!("Span: {span_str}"),
        lx + 12.0,
        summary_y + 4.0 + row_h,
        row_sz,
        (148, 163, 184),
        "DRILL_TABLE",
    );

    let (pixmap, labels, svg, prim_count) = canvas.finish();
    let page = write_raster_page(
        dirs,
        &format!("{stem}-p00"),
        "Drill Map",
        drill.hits.len(),
        prim_count,
        pixmap,
        labels,
        svg,
        *opts,
    )?;
    Ok(vec![page])
}

// ============================================================================
// Unit tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sexpr_handles_nested_lists_and_escapes() {
        let tree = parse_sexpr(
            r#"(kicad_pcb (version 20260206) (title_block (title "Rev \"A\"\nBoard")) (net "VCC"))"#,
        )
        .unwrap();
        assert_eq!(tree.tag(), Some("kicad_pcb"));
        assert_eq!(tree.find_child("version").unwrap().arg_str(1), Some("20260206"));
        let title = tree
            .find_child("title_block")
            .unwrap()
            .find_child("title")
            .unwrap()
            .arg_str(1)
            .unwrap();
        assert_eq!(title, "Rev \"A\"\nBoard");
        assert_eq!(tree.find_child("net").unwrap().arg_str(1), Some("VCC"));
    }

    #[test]
    fn kicad_pcb_parses_both_numeric_and_inline_nets() {
        let pcb = r#"
        (kicad_pcb
            (version 20260206)
            (generator_version "10.0")
            (general (thickness 1.6))
            (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (44 "Edge.Cuts" user))
            (gr_rect (start 0 0) (end 50 30) (stroke (width 0.15)) (layer "Edge.Cuts"))
            (footprint "Resistor_SMD:R_0603"
                (layer "F.Cu")
                (at 10 15 90)
                (property "Reference" "R1" (at 0 -2 0))
                (property "Value" "10k" (at 0 2 0))
                (pad "1" smd roundrect (at -0.8 0 90) (size 0.8 0.9) (layers "F.Cu") (net "VCC"))
                (pad "2" smd roundrect (at 0.8 0 90) (size 0.8 0.9) (layers "F.Cu") (net "SIG_A"))
            )
            (segment (start 10 14.2) (end 20 14.2) (width 0.25) (layer "F.Cu") (net "SIG_A"))
            (via (at 20 14.2) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") (net "SIG_A"))
        )"#;
        let board = parse_kicad_pcb(pcb).unwrap();
        assert_eq!(board.copper_layers, 2);
        assert_eq!(board.thickness_mm, Some(1.6));
        assert_eq!(board.footprints.len(), 1);
        assert_eq!(board.footprints[0].meta.reference, "R1");
        assert_eq!(board.footprints[0].meta.value, "10k");
        assert_eq!(board.nets, vec!["SIG_A".to_string(), "VCC".to_string()]);
        assert!((board.edge_bbox.width() - 50.0).abs() < 1e-6);
        assert!((board.edge_bbox.height() - 30.0).abs() < 1e-6);
    }

    #[test]
    fn gerber_unwrapped_single_line_and_regions() {
        let gbr = "G75*%MOIN*%%FSLAX24Y24*%%LPD*%%ADD10C,0.0100*%%ADD11R,0.0400X0.0200*%D10*X000000Y000000D02*X010000Y000000D01*D11*X005000Y005000D03*G36*X001000Y001000D02*X003000Y001000D01*X003000Y003000D01*X001000Y003000D01*X001000Y001000D01*G37*M02*";
        let layer = parse_gerber(gbr, "test-top.gtl").unwrap();
        assert_eq!(layer.layer_name, "F.Cu");
        assert!(layer.is_copper);
        assert_eq!(layer.aperture_count, 2);
        assert_eq!(layer.flash_count, 1);
        assert_eq!(layer.region_count, 1);
        assert!((layer.bbox.width() - 25.4).abs() < 0.5);
    }

    #[test]
    fn excellon_parses_inch_tz_and_modal_coords() {
        let drl = "M48\nINCH,TZ\nT1C0.0394\nT2C0.0157\n%\nG90\nT1\nX001000Y002000\nX003000\nY004000\nT2\nX002000Y003000\nT0\nM30\n";
        let parsed = parse_excellon(drl).unwrap();
        assert_eq!(parsed.tools.len(), 2);
        assert_eq!(parsed.hits.len(), 4);
        // Second hit uses modal Y=0.2000 in -> 5.08 mm
        assert!((parsed.hits[1].x_mm - 0.3 * 25.4).abs() < 1e-4);
        assert!((parsed.hits[1].y_mm - 0.2 * 25.4).abs() < 1e-4);
        // Third hit uses modal X=0.3000 in, new Y=0.4000 in
        assert!((parsed.hits[2].x_mm - 0.3 * 25.4).abs() < 1e-4);
        assert!((parsed.hits[2].y_mm - 0.4 * 25.4).abs() < 1e-4);
    }

    #[test]
    fn kicad6_legacy_fp_text_and_numeric_nets() {
        let pcb = r#"
        (kicad_pcb (version 20211014) (generator pcbnew)
            (general (thickness 1.2))
            (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (44 "Edge.Cuts" user))
            (net 0 "")
            (net 1 "GND")
            (net 2 "+3V3")
            (gr_line (start 0 0) (end 40 0) (layer "Edge.Cuts") (width 0.1))
            (gr_line (start 40 0) (end 40 20) (layer "Edge.Cuts") (width 0.1))
            (gr_line (start 40 20) (end 0 20) (layer "Edge.Cuts") (width 0.1))
            (gr_line (start 0 20) (end 0 0) (layer "Edge.Cuts") (width 0.1))
            (module "Capacitor_SMD:C_0402" (layer "B.Cu") (at 20 10)
                (fp_text reference "C7" (at 0 -1.5))
                (fp_text value "100nF" (at 0 1.5))
                (pad "1" smd rect (at -0.5 0) (size 0.5 0.5) (layers "B.Cu") (net 1 "GND"))
                (pad "2" smd rect (at 0.5 0) (size 0.5 0.5) (layers "B.Cu") (net 2 "+3V3"))
            )
            (arc (start 10 10) (mid 15 5) (end 20 10) (width 0.25) (layer "B.Cu") (net 2))
        )"#;
        let board = parse_kicad_pcb(pcb).unwrap();
        assert_eq!(board.footprints.len(), 1);
        assert_eq!(board.footprints[0].meta.reference, "C7");
        assert_eq!(board.footprints[0].meta.value, "100nF");
        assert_eq!(board.footprints[0].meta.layer, "B.Cu");
        assert_eq!(board.nets, vec!["+3V3".to_string(), "GND".to_string()]);
        assert_eq!(board.arcs.len(), 1);
        assert_eq!(extract_edge_cut_polygons(&board).len(), 1);
    }

    #[test]
    fn kicad_sch_parses_lib_symbols_labels_and_sheets() {
        let sch = r#"
        (kicad_sch (version 20231120) (generator eeschema) (generator_version "8.0")
            (title_block (title "Sensor Node"))
            (lib_symbols
                (symbol "Device:R"
                    (symbol "R_0_1"
                        (rectangle (start -1.016 -2.54) (end 1.016 2.54) (fill (type background)))
                    )
                    (symbol "R_1_1"
                        (pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))
                        (pin passive line (at 0 -3.81 90) (length 1.27) (name "~") (number "2"))
                    )
                )
            )
            (wire (pts (xy 10 10) (xy 30 10)))
            (junction (at 30 10))
            (no_connect (at 30 20))
            (label "SDA" (at 15 10 0))
            (global_label "VCC_3V3" (shape input) (at 30 10 0))
            (hierarchical_label "IRQ_N" (shape output) (at 40 10 0))
            (symbol (lib_id "Device:R") (at 20 15 0) (unit 1)
                (property "Reference" "R1" (at 22 14 0))
                (property "Value" "4.7k" (at 22 16 0))
                (property "Footprint" "Resistor_SMD:R_0603" (at 20 15 0))
            )
        )"#;
        let parsed = parse_kicad_sch(sch).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Sensor Node"));
        assert_eq!(parsed.symbols.len(), 1);
        assert_eq!(parsed.wires.len(), 1);
        assert_eq!(parsed.junctions.len(), 1);
        assert_eq!(parsed.no_connects.len(), 1);
        assert_eq!(parsed.labels.len(), 3);
        assert!(parsed.nets.contains(&"SDA".to_string()));
        assert!(parsed.nets.contains(&"VCC_3V3".to_string()));
        assert!(parsed.nets.contains(&"IRQ_N".to_string()));
        assert!(parsed.lib_symbols.contains_key("Device:R"));
    }

    #[test]
    fn gerber_arcs_clear_polarity_and_excellon_metric_lz() {
        let gbr = "%MOMM*%\n%FSLAX33Y33*%\n%ADD10C,0.20*%\n%ADD11O,1.20X0.60*%\n%ADD12P,1.00X6X0*%\nD10*\nX10000Y0D02*\nG75*\nG03X0Y10000I-10000J0D01*\nG74*\nG01*\n%LPC*%\nD11*\nX5000Y5000D03*\n%LPD*%\nD12*\nX8000Y8000D03*\nM02*\n";
        let layer = parse_gerber(gbr, "board-B_Cu.gbr").unwrap();
        assert_eq!(layer.layer_name, "B.Cu");
        assert_eq!(layer.aperture_count, 3);
        assert_eq!(layer.draw_count, 1);
        assert_eq!(layer.flash_count, 2);
        assert!(layer.ops.iter().any(|op| matches!(op, GerberOp::Flash { dark: false, .. })));

        let drl = "M48\nMETRIC,LZ,000.000\nT01C0.800\n%\nT01\nX01Y02\nM30\n";
        let drill = parse_excellon(drl).unwrap();
        assert_eq!(drill.units, "METRIC");
        assert_eq!(drill.hits.len(), 1);
        // LZ pads right to 6 digits: "01" -> "010000" -> 10.000 mm, "02" -> 20.000 mm
        assert!((drill.hits[0].x_mm - 10.0).abs() < 1e-4);
        assert!((drill.hits[0].y_mm - 20.0).abs() < 1e-4);
    }
}
