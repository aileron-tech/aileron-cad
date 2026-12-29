//! 3D-Printing & Additive Manufacturing ingestion: STL (ASCII & binary), 3MF (ZIP + XML),
//! Wavefront OBJ, and slicer G-code (`.gcode`, `.gco`).
//!
//! Pure-Rust parsing, topology/overhang analysis, structured metadata extraction
//! (`Print3dMeta` + `Geometry3dMeta`), Z-buffered raster previews, optional vector SVG,
//! and pixel-space `RenderedLabel` generation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f64::consts::TAU;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use ab_glyph::FontVec;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use tiny_skia::{Color, Pixmap};
use zip::ZipArchive;

use crate::format::CadFormat;
use crate::geom3d::{
    draw_label, draw_line_2d, draw_rect_fill, draw_rect_stroke, layout_title_and_dimensions,
    rasterize_polylines_3d, render_quad_view_page, render_single_view_page, BBox3, Projection,
    ShadeStyle, TriMesh, Vec3, ViewKind,
};
use crate::metadata::{
    AssemblyNodeMeta, Attr, Geometry3dMeta, IndexDoc, LayoutMeta, Print3dMeta,
};
use crate::output::{write_raster_page, OutDirs, PageImage};
use crate::render::{RenderOpts, RenderedLabel};

const MAX_TEXT_SAMPLES: usize = 60;
const MAX_SVG_SEGMENTS: usize = 40_000;
const MAX_TRAVEL_POLYLINES: usize = 12_000;
const WELD_SCALE: f64 = 1e4;

/// Parsed 3D mesh data shared by STL, 3MF, and Wavefront OBJ.
struct ParsedMesh {
    format_variant: &'static str,
    version_label: &'static str,
    units: String,
    mesh: TriMesh,
    object_names: Vec<String>,
    assembly_nodes: Vec<AssemblyNodeMeta>,
    attributes: Vec<Attr>,
    extra_texts: Vec<String>,
}

/// A 3D polyline segment group in a G-code toolpath.
struct ToolPolyline {
    points: Vec<Vec3>,
    z_avg: f64,
    extrusion: bool,
}

/// Parsed G-code toolpath and slicer metadata.
struct ParsedGcode {
    polylines: Vec<ToolPolyline>,
    bbox: BBox3,
    layer_count: usize,
    layer_height_mm: Option<f64>,
    extrusion_moves: usize,
    travel_moves: usize,
    filament_used_mm: Option<f64>,
    filament_used_g: Option<f64>,
    estimated_print_time_s: Option<u64>,
    nozzle_temp_c: Option<f64>,
    bed_temp_c: Option<f64>,
    slicer: Option<String>,
    attributes: Vec<Attr>,
}

/// Parse an STL, 3MF, OBJ, or G-code file, extract structured `Print3dMeta` (and `Geometry3dMeta`
/// for mesh formats), render 2 views via `crate::geom3d` / `crate::write_raster_page`, and return
/// `(IndexDoc, Vec<PageImage>)`.
pub fn process_file(
    path: &Path,
    format: CadFormat,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<(IndexDoc, Vec<PageImage>), String> {
    let t0 = Instant::now();
    let file_name = file_display_name(path);

    match format {
        CadFormat::Stl | CadFormat::ThreeMf | CadFormat::Obj => {
            let parsed = parse_mesh_file(path, format)?;
            let parse_ms = t0.elapsed().as_millis();
            let index = build_mesh_index(&file_name, format, &parsed, parse_ms);
            let pages = render_mesh_pages(&file_name, &parsed, &index, stem, dirs, font, opts)?;
            Ok((index, pages))
        }
        CadFormat::Gcode => {
            let parsed = parse_gcode_file(path)?;
            let parse_ms = t0.elapsed().as_millis();
            let index = build_gcode_index(&file_name, &parsed, parse_ms);
            let pages = render_gcode_pages(&file_name, &parsed, stem, dirs, font, opts)?;
            Ok((index, pages))
        }
        other => Err(format!(
            "{}: {} is not a 3D-print format",
            path.display(),
            other.display_name()
        )),
    }
}

/// Build a metadata `IndexDoc` for an STL, 3MF, OBJ, or G-code file without rasterizing pages.
pub fn index_file(path: &Path, format: CadFormat) -> Result<IndexDoc, String> {
    let t0 = Instant::now();
    let file_name = file_display_name(path);

    match format {
        CadFormat::Stl | CadFormat::ThreeMf | CadFormat::Obj => {
            let parsed = parse_mesh_file(path, format)?;
            let parse_ms = t0.elapsed().as_millis();
            Ok(build_mesh_index(&file_name, format, &parsed, parse_ms))
        }
        CadFormat::Gcode => {
            let parsed = parse_gcode_file(path)?;
            let parse_ms = t0.elapsed().as_millis();
            Ok(build_gcode_index(&file_name, &parsed, parse_ms))
        }
        other => Err(format!(
            "{}: {} is not a 3D-print format",
            path.display(),
            other.display_name()
        )),
    }
}

fn file_display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string()
}

fn parse_mesh_file(path: &Path, format: CadFormat) -> Result<ParsedMesh, String> {
    match format {
        CadFormat::Stl => parse_stl_file(path),
        CadFormat::ThreeMf => parse_3mf_file(path),
        CadFormat::Obj => parse_obj_file(path),
        other => Err(format!("unsupported mesh format: {}", other.display_name())),
    }
}

// ============================================================================
// Vertex Welder (quantized 1e-4 mm spatial deduplication for STL soups)
// ============================================================================

struct VertexWelder {
    map: HashMap<(i64, i64, i64), u32>,
}

impl VertexWelder {
    fn with_capacity(cap: usize) -> Self {
        Self { map: HashMap::with_capacity(cap) }
    }

    #[inline]
    fn push(&mut self, mesh: &mut TriMesh, v: Vec3) -> u32 {
        let key = (
            (v.x * WELD_SCALE).round() as i64,
            (v.y * WELD_SCALE).round() as i64,
            (v.z * WELD_SCALE).round() as i64,
        );
        if let Some(&idx) = self.map.get(&key) {
            idx
        } else {
            let idx = mesh.push_vertex(v);
            self.map.insert(key, idx);
            idx
        }
    }
}

// ============================================================================
// 1. STL Parser (Binary + ASCII)
// ============================================================================

fn parse_stl_file(path: &Path) -> Result<ParsedMesh, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read STL {}: {e}", path.display()))?;
    parse_stl_bytes(&bytes)
}

fn is_exact_binary_stl(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 84 {
        return None;
    }
    let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
    let expected = tri_count.checked_mul(50)?.checked_add(84)?;
    if expected == bytes.len() {
        Some(tri_count)
    } else {
        None
    }
}

fn parse_stl_bytes(bytes: &[u8]) -> Result<ParsedMesh, String> {
    if bytes.is_empty() {
        return Err("empty STL file".into());
    }

    // Critical real-world rule: many binary STL files begin their 80-byte header with "solid ...".
    // Always treat as binary when the exact byte length matches 84 + tri_count * 50.
    if let Some(tri_count) = is_exact_binary_stl(bytes) {
        return parse_stl_binary(bytes, tri_count);
    }

    // Otherwise try ASCII STL first.
    if let Ok(parsed) = parse_stl_ascii(bytes) {
        return Ok(parsed);
    }

    // Defensive fallback: binary STL with trailing padding bytes.
    if bytes.len() >= 84 {
        let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        if let Some(expected) = tri_count.checked_mul(50).and_then(|n| n.checked_add(84)) {
            if tri_count > 0 && expected <= bytes.len() {
                return parse_stl_binary(bytes, tri_count);
            }
        }
    }

    Err("unrecognized or empty STL content".into())
}

fn parse_stl_binary(bytes: &[u8], tri_count: usize) -> Result<ParsedMesh, String> {
    if tri_count == 0 {
        return Err("binary STL contains 0 triangles".into());
    }

    let header_slice = &bytes[..80];
    let header_end = header_slice.iter().position(|&b| b == 0).unwrap_or(80);
    let header_text = String::from_utf8_lossy(&header_slice[..header_end])
        .trim()
        .to_string();

    let mut mesh = TriMesh::new();
    mesh.indices.reserve(tri_count);
    let mut welder = VertexWelder::with_capacity(tri_count / 2 + 16);

    for i in 0..tri_count {
        let off = 84 + i * 50;
        let read_f32 = |o: usize| -> f64 {
            f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]) as f64
        };
        // Skip 12-byte facet normal (recomputed accurately from vertex coordinates).
        let a = Vec3::new(read_f32(off + 12), read_f32(off + 16), read_f32(off + 20));
        let b = Vec3::new(read_f32(off + 24), read_f32(off + 28), read_f32(off + 32));
        let c = Vec3::new(read_f32(off + 36), read_f32(off + 40), read_f32(off + 44));
        if !a.is_finite() || !b.is_finite() || !c.is_finite() {
            continue;
        }
        let ia = welder.push(&mut mesh, a);
        let ib = welder.push(&mut mesh, b);
        let ic = welder.push(&mut mesh, c);
        if ia != ib && ib != ic && ic != ia {
            mesh.push_triangle(ia, ib, ic);
        }
    }

    if mesh.is_empty() {
        return Err("binary STL yielded 0 valid triangles".into());
    }

    let mut attributes = Vec::new();
    let mut extra_texts = Vec::new();
    let mut object_names = Vec::new();
    if !header_text.is_empty() && header_text.chars().all(|c| !c.is_control()) {
        attributes.push(Attr { tag: "stl_header".into(), value: header_text.clone() });
        extra_texts.push(header_text.clone());
        if let Some(rest) = header_text.strip_prefix("solid") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                object_names.push(trimmed.to_string());
            }
        }
    }

    Ok(ParsedMesh {
        format_variant: "stl_binary",
        version_label: "STL Binary",
        units: "mm".into(),
        mesh,
        object_names,
        assembly_nodes: Vec::new(),
        attributes,
        extra_texts,
    })
}

fn parse_stl_ascii(bytes: &[u8]) -> Result<ParsedMesh, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut mesh = TriMesh::new();
    let mut welder = VertexWelder::with_capacity(1024);
    let mut object_names: Vec<String> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut loop_verts: Vec<Vec3> = Vec::with_capacity(4);
    let mut in_loop = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let Some(first) = tokens.next() else { continue };

        if first.eq_ignore_ascii_case("solid") {
            let name = line[first.len()..].trim();
            if !name.is_empty() && seen_names.insert(name.to_string()) {
                object_names.push(name.to_string());
            }
        } else if first.eq_ignore_ascii_case("outer") {
            if tokens.next().is_some_and(|t| t.eq_ignore_ascii_case("loop")) {
                loop_verts.clear();
                in_loop = true;
            }
        } else if first.eq_ignore_ascii_case("vertex") {
            let (Some(xs), Some(ys), Some(zs)) = (tokens.next(), tokens.next(), tokens.next())
            else {
                continue;
            };
            let (Ok(x), Ok(y), Ok(z)) = (xs.parse::<f64>(), ys.parse::<f64>(), zs.parse::<f64>())
            else {
                continue;
            };
            let v = Vec3::new(x, y, z);
            if v.is_finite() {
                loop_verts.push(v);
                // Handle flat vertex streams even if `outer loop` was omitted.
                if !in_loop && loop_verts.len() == 3 {
                    emit_stl_polygon(&mut mesh, &mut welder, &loop_verts);
                    loop_verts.clear();
                }
            }
        } else if first.eq_ignore_ascii_case("endloop") || first.eq_ignore_ascii_case("endfacet") {
            if loop_verts.len() >= 3 {
                emit_stl_polygon(&mut mesh, &mut welder, &loop_verts);
            }
            loop_verts.clear();
            in_loop = false;
        }
    }

    if loop_verts.len() >= 3 {
        emit_stl_polygon(&mut mesh, &mut welder, &loop_verts);
    }

    if mesh.is_empty() {
        return Err("ASCII STL yielded 0 valid triangles".into());
    }

    Ok(ParsedMesh {
        format_variant: "stl_ascii",
        version_label: "STL ASCII",
        units: "mm".into(),
        mesh,
        object_names,
        assembly_nodes: Vec::new(),
        attributes: Vec::new(),
        extra_texts: Vec::new(),
    })
}

fn emit_stl_polygon(mesh: &mut TriMesh, welder: &mut VertexWelder, verts: &[Vec3]) {
    if verts.len() < 3 {
        return;
    }
    let i0 = welder.push(mesh, verts[0]);
    for w in verts[1..].windows(2) {
        let i1 = welder.push(mesh, w[0]);
        let i2 = welder.push(mesh, w[1]);
        if i0 != i1 && i1 != i2 && i2 != i0 {
            mesh.push_triangle(i0, i1, i2);
        }
    }
}

// ============================================================================
// 2. 3MF Parser (ZIP + quick-xml, units, components, 3x4 affine transforms)
// ============================================================================

/// 3MF 3x4 row-vector affine matrix (`[x y z 1] * M`).
#[derive(Debug, Clone, Copy)]
struct Mat3x4([f64; 12]);

impl Mat3x4 {
    const IDENTITY: Mat3x4 = Mat3x4([
        1.0, 0.0, 0.0,
        0.0, 1.0, 0.0,
        0.0, 0.0, 1.0,
        0.0, 0.0, 0.0,
    ]);

    fn parse(s: &str) -> Option<Self> {
        let mut vals = [0.0_f64; 12];
        let mut count = 0usize;
        for tok in s.split_whitespace() {
            if count >= 12 {
                return None;
            }
            vals[count] = tok.parse::<f64>().ok()?;
            count += 1;
        }
        if count == 12 && vals.iter().all(|v| v.is_finite()) {
            Some(Self(vals))
        } else {
            None
        }
    }

    #[inline]
    fn apply(&self, v: Vec3) -> Vec3 {
        let m = &self.0;
        Vec3::new(
            v.x * m[0] + v.y * m[3] + v.z * m[6] + m[9],
            v.x * m[1] + v.y * m[4] + v.z * m[7] + m[10],
            v.x * m[2] + v.y * m[5] + v.z * m[8] + m[11],
        )
    }

    /// Compose `inner` followed by `outer` (`(v * inner) * outer`).
    fn compose(inner: Mat3x4, outer: Mat3x4) -> Mat3x4 {
        let a = &inner.0;
        let b = &outer.0;
        let mut out = [0.0_f64; 12];
        for r in 0..3 {
            for c in 0..3 {
                out[r * 3 + c] =
                    a[r * 3] * b[c] + a[r * 3 + 1] * b[3 + c] + a[r * 3 + 2] * b[6 + c];
            }
        }
        for c in 0..3 {
            out[9 + c] = a[9] * b[c] + a[10] * b[3 + c] + a[11] * b[6 + c] + b[9 + c];
        }
        Mat3x4(out)
    }

    fn determinant(&self) -> f64 {
        let m = &self.0;
        m[0] * (m[4] * m[8] - m[5] * m[7])
            - m[1] * (m[3] * m[8] - m[5] * m[6])
            + m[2] * (m[3] * m[7] - m[4] * m[6])
    }
}

#[derive(Default)]
struct ThreeMfComponent {
    object_id: String,
    transform: Option<Mat3x4>,
}

#[derive(Default)]
struct ThreeMfObject {
    id: String,
    name: Option<String>,
    vertices: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    components: Vec<ThreeMfComponent>,
}

struct ThreeMfBuildItem {
    object_id: String,
    transform: Option<Mat3x4>,
}

fn unit_scale_to_mm(unit: &str) -> (f64, &'static str) {
    match unit.trim().to_ascii_lowercase().as_str() {
        "micron" | "micrometer" => (0.001, "micron"),
        "centimeter" => (10.0, "cm"),
        "meter" => (1000.0, "m"),
        "inch" => (25.4, "inch"),
        "foot" => (304.8, "foot"),
        _ => (1.0, "mm"),
    }
}

fn local_name_bytes(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&b| b == b':') {
        Some(pos) => &name[pos + 1..],
        None => name,
    }
}

fn xml_attr_str(e: &BytesStart<'_>, target: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if local_name_bytes(attr.key.as_ref()).eq_ignore_ascii_case(target) {
            if let Ok(val) = attr.unescape_value() {
                return Some(val.into_owned());
            }
        }
    }
    None
}

fn find_3mf_model_entry(archive: &mut ZipArchive<File>) -> Result<String, String> {
    // 1. Check _rels/.rels for the 3D model relationship target.
    if let Ok(mut rels_file) = archive.by_name("_rels/.rels") {
        let mut rels_xml = String::new();
        if rels_file.read_to_string(&mut rels_xml).is_ok() {
            let mut reader = Reader::from_str(&rels_xml);
            let mut buf = Vec::new();
            loop {
                match reader.read_event_into(&mut buf) {
                    Ok(Event::Start(ref e) | Event::Empty(ref e))
                        if local_name_bytes(e.name().as_ref())
                            .eq_ignore_ascii_case(b"relationship") =>
                    {
                        let ty = xml_attr_str(e, b"type").unwrap_or_default();
                        if ty.to_ascii_lowercase().contains("3dmodel") {
                            if let Some(target) = xml_attr_str(e, b"target") {
                                let normalized = target.trim_start_matches('/').to_string();
                                if !normalized.is_empty() {
                                    return Ok(normalized);
                                }
                            }
                        }
                    }
                    Ok(Event::Eof) | Err(_) => break,
                    _ => {}
                }
                buf.clear();
            }
        }
    }

    // 2. Scan archive entries for `3D/3dmodel.model` or any `.model` entry.
    let mut fallback: Option<String> = None;
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i) {
            let name = entry.name().to_string();
            let lower = name.to_ascii_lowercase();
            if lower == "3d/3dmodel.model" {
                return Ok(name);
            }
            if lower.ends_with(".model") && fallback.is_none() {
                fallback = Some(name);
            }
        }
    }
    fallback.ok_or_else(|| "3MF archive does not contain a .model file".to_string())
}

fn parse_3mf_file(path: &Path) -> Result<ParsedMesh, String> {
    let file = File::open(path).map_err(|e| format!("open 3MF {}: {e}", path.display()))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("open 3MF ZIP {}: {e}", path.display()))?;

    let model_entry_name = find_3mf_model_entry(&mut archive)?;
    let mut model_xml = String::new();
    let exact_read = match archive.by_name(&model_entry_name) {
        Ok(mut f) => {
            f.read_to_string(&mut model_xml)
                .map_err(|e| format!("read 3MF model XML: {e}"))?;
            true
        }
        Err(_) => false,
    };
    if !exact_read {
        let mut found = false;
        for i in 0..archive.len() {
            if let Ok(mut f) = archive.by_index(i) {
                if f.name().eq_ignore_ascii_case(&model_entry_name) {
                    f.read_to_string(&mut model_xml)
                        .map_err(|e| format!("read 3MF model XML: {e}"))?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Err(format!("3MF model entry `{model_entry_name}` not found"));
        }
    }

    parse_3mf_model_xml(&model_xml)
}

fn parse_3mf_model_xml(xml: &str) -> Result<ParsedMesh, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut unit_scale = 1.0_f64;
    let mut raw_units = "mm".to_string();
    let mut metadata_attrs: Vec<Attr> = Vec::new();
    let mut objects: HashMap<String, ThreeMfObject> = HashMap::new();
    let mut object_order: Vec<String> = Vec::new();
    let mut build_items: Vec<ThreeMfBuildItem> = Vec::new();

    let mut current_meta_name: Option<String> = None;
    let mut current_obj: Option<ThreeMfObject> = None;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let tag = local_name_bytes(qname.as_ref());
                if tag.eq_ignore_ascii_case(b"model") {
                    if let Some(u) = xml_attr_str(e, b"unit") {
                        let (scale, label) = unit_scale_to_mm(&u);
                        unit_scale = scale;
                        raw_units = label.to_string();
                    }
                } else if tag.eq_ignore_ascii_case(b"metadata") {
                    current_meta_name = xml_attr_str(e, b"name");
                } else if tag.eq_ignore_ascii_case(b"object") {
                    let id = xml_attr_str(e, b"id").unwrap_or_default();
                    let name = xml_attr_str(e, b"name").filter(|s| !s.trim().is_empty());
                    current_obj = Some(ThreeMfObject { id, name, ..Default::default() });
                } else if tag.eq_ignore_ascii_case(b"vertex") {
                    if let Some(ref mut obj) = current_obj {
                        parse_3mf_vertex(e, obj);
                    }
                } else if tag.eq_ignore_ascii_case(b"triangle") {
                    if let Some(ref mut obj) = current_obj {
                        parse_3mf_triangle(e, obj);
                    }
                } else if tag.eq_ignore_ascii_case(b"component") {
                    if let Some(ref mut obj) = current_obj {
                        parse_3mf_component(e, obj);
                    }
                } else if tag.eq_ignore_ascii_case(b"item") {
                    parse_3mf_build_item(e, &mut build_items);
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let tag = local_name_bytes(qname.as_ref());
                if tag.eq_ignore_ascii_case(b"vertex") {
                    if let Some(ref mut obj) = current_obj {
                        parse_3mf_vertex(e, obj);
                    }
                } else if tag.eq_ignore_ascii_case(b"triangle") {
                    if let Some(ref mut obj) = current_obj {
                        parse_3mf_triangle(e, obj);
                    }
                } else if tag.eq_ignore_ascii_case(b"component") {
                    if let Some(ref mut obj) = current_obj {
                        parse_3mf_component(e, obj);
                    }
                } else if tag.eq_ignore_ascii_case(b"item") {
                    parse_3mf_build_item(e, &mut build_items);
                }
            }
            Ok(Event::Text(ref e)) => {
                if let Some(ref meta_key) = current_meta_name {
                    if let Ok(txt) = e.unescape() {
                        let val = txt.trim().to_string();
                        if !val.is_empty() {
                            metadata_attrs.push(Attr { tag: meta_key.clone(), value: val });
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let qname = e.name();
                let tag = local_name_bytes(qname.as_ref());
                if tag.eq_ignore_ascii_case(b"metadata") {
                    current_meta_name = None;
                } else if tag.eq_ignore_ascii_case(b"object") {
                    if let Some(obj) = current_obj.take() {
                        if !obj.id.is_empty() {
                            object_order.push(obj.id.clone());
                            objects.insert(obj.id.clone(), obj);
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("parse 3MF XML: {e}")),
            _ => {}
        }
        buf.clear();
    }

    let mut mesh = TriMesh::new();
    let mut instance_counts: HashMap<String, usize> = HashMap::new();

    if !build_items.is_empty() {
        for item in &build_items {
            let xform = item.transform.unwrap_or(Mat3x4::IDENTITY);
            instantiate_3mf_object(
                &objects,
                &item.object_id,
                xform,
                unit_scale,
                &mut mesh,
                &mut instance_counts,
                0,
            );
        }
    } else {
        for id in &object_order {
            instantiate_3mf_object(
                &objects,
                id,
                Mat3x4::IDENTITY,
                unit_scale,
                &mut mesh,
                &mut instance_counts,
                0,
            );
        }
    }

    if mesh.is_empty() {
        return Err("3MF model yielded 0 valid triangles".into());
    }

    let mut object_names = Vec::new();
    let mut seen_names = HashSet::new();
    let mut assembly_nodes = Vec::new();
    for id in &object_order {
        let Some(obj) = objects.get(id) else { continue };
        let count = *instance_counts.get(id).unwrap_or(&0);
        if let Some(ref name) = obj.name {
            if seen_names.insert(name.clone()) {
                object_names.push(name.clone());
            }
        }
        if count > 0 || !obj.components.is_empty() {
            let children = obj
                .components
                .iter()
                .map(|c| {
                    objects
                        .get(&c.object_id)
                        .and_then(|co| co.name.clone())
                        .unwrap_or_else(|| format!("object_{}", c.object_id))
                })
                .collect();
            assembly_nodes.push(AssemblyNodeMeta {
                name: obj.name.clone().unwrap_or_else(|| format!("object_{id}")),
                part_id: Some(id.clone()),
                children,
                instance_count: count.max(1),
            });
        }
    }

    let mut extra_texts = Vec::new();
    for attr in &metadata_attrs {
        if matches!(
            attr.tag.to_ascii_lowercase().as_str(),
            "title" | "designer" | "description" | "application"
        ) {
            extra_texts.push(format!("{}: {}", attr.tag, attr.value));
        }
    }

    Ok(ParsedMesh {
        format_variant: "3mf",
        version_label: "3MF",
        units: raw_units,
        mesh,
        object_names,
        assembly_nodes,
        attributes: metadata_attrs,
        extra_texts,
    })
}

fn parse_3mf_vertex(e: &BytesStart<'_>, obj: &mut ThreeMfObject) {
    let (Some(xs), Some(ys), Some(zs)) = (
        xml_attr_str(e, b"x"),
        xml_attr_str(e, b"y"),
        xml_attr_str(e, b"z"),
    ) else {
        return;
    };
    if let (Ok(x), Ok(y), Ok(z)) = (xs.parse::<f64>(), ys.parse::<f64>(), zs.parse::<f64>()) {
        obj.vertices.push(Vec3::new(x, y, z));
    }
}

fn parse_3mf_triangle(e: &BytesStart<'_>, obj: &mut ThreeMfObject) {
    let (Some(v1s), Some(v2s), Some(v3s)) = (
        xml_attr_str(e, b"v1"),
        xml_attr_str(e, b"v2"),
        xml_attr_str(e, b"v3"),
    ) else {
        return;
    };
    if let (Ok(v1), Ok(v2), Ok(v3)) = (v1s.parse::<u32>(), v2s.parse::<u32>(), v3s.parse::<u32>()) {
        obj.triangles.push([v1, v2, v3]);
    }
}

fn parse_3mf_component(e: &BytesStart<'_>, obj: &mut ThreeMfObject) {
    if let Some(object_id) = xml_attr_str(e, b"objectid") {
        let transform = xml_attr_str(e, b"transform").and_then(|s| Mat3x4::parse(&s));
        obj.components.push(ThreeMfComponent { object_id, transform });
    }
}

fn parse_3mf_build_item(e: &BytesStart<'_>, items: &mut Vec<ThreeMfBuildItem>) {
    if let Some(object_id) = xml_attr_str(e, b"objectid") {
        let transform = xml_attr_str(e, b"transform").and_then(|s| Mat3x4::parse(&s));
        items.push(ThreeMfBuildItem { object_id, transform });
    }
}

fn instantiate_3mf_object(
    objects: &HashMap<String, ThreeMfObject>,
    id: &str,
    transform: Mat3x4,
    unit_scale: f64,
    out: &mut TriMesh,
    instance_counts: &mut HashMap<String, usize>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    let Some(obj) = objects.get(id) else { return };
    *instance_counts.entry(id.to_string()).or_insert(0) += 1;

    if !obj.vertices.is_empty() && !obj.triangles.is_empty() {
        let base = out.vertices.len() as u32;
        let flip = transform.determinant() < 0.0;
        out.vertices.reserve(obj.vertices.len());
        for &v in &obj.vertices {
            let tv = transform.apply(v) * unit_scale;
            out.vertices.push(tv);
        }
        let vlen = obj.vertices.len() as u32;
        out.indices.reserve(obj.triangles.len());
        for &[a, b, c] in &obj.triangles {
            if a < vlen && b < vlen && c < vlen {
                if flip {
                    out.indices.push([base + a, base + c, base + b]);
                } else {
                    out.indices.push([base + a, base + b, base + c]);
                }
            }
        }
    }

    for comp in &obj.components {
        let child_xform = match comp.transform {
            Some(ct) => Mat3x4::compose(ct, transform),
            None => transform,
        };
        instantiate_3mf_object(
            objects,
            &comp.object_id,
            child_xform,
            unit_scale,
            out,
            instance_counts,
            depth + 1,
        );
    }
}

// ============================================================================
// 3. Wavefront OBJ Parser (v, o, g, f with n-gons & negative relative indices)
// ============================================================================

fn parse_obj_file(path: &Path) -> Result<ParsedMesh, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read OBJ {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_obj_str(&text)
}

fn parse_obj_str(text: &str) -> Result<ParsedMesh, String> {
    let mut mesh = TriMesh::new();
    let mut object_names: Vec<String> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut face_indices: Vec<u32> = Vec::with_capacity(8);

    let mut continued = String::new();
    for raw_line in text.lines() {
        let stripped = match raw_line.find('#') {
            Some(pos) => &raw_line[..pos],
            None => raw_line,
        };
        let trimmed = stripped.trim();
        if let Some(prefix) = trimmed.strip_suffix('\\') {
            continued.push_str(prefix);
            continued.push(' ');
            continue;
        }
        let line: &str = if continued.is_empty() {
            trimmed
        } else {
            continued.push_str(trimmed);
            continued.trim()
        };

        if !line.is_empty() {
            let mut tokens = line.split_whitespace();
            if let Some(cmd) = tokens.next() {
                match cmd {
                    "v" => {
                        if let (Some(xs), Some(ys), Some(zs)) =
                            (tokens.next(), tokens.next(), tokens.next())
                        {
                            if let (Ok(x), Ok(y), Ok(z)) =
                                (xs.parse::<f64>(), ys.parse::<f64>(), zs.parse::<f64>())
                            {
                                let v = Vec3::new(x, y, z);
                                if v.is_finite() {
                                    mesh.push_vertex(v);
                                }
                            }
                        }
                    }
                    "o" | "g" => {
                        let name = line[cmd.len()..].trim();
                        if !name.is_empty() && seen_names.insert(name.to_string()) {
                            object_names.push(name.to_string());
                        }
                    }
                    "f" => {
                        face_indices.clear();
                        let v_len = mesh.vertices.len();
                        for tok in tokens {
                            let v_part = tok.split('/').next().unwrap_or("");
                            let Ok(idx) = v_part.parse::<i64>() else { continue };
                            let resolved = if idx > 0 {
                                let u = (idx - 1) as usize;
                                (u < v_len).then_some(u as u32)
                            } else if idx < 0 {
                                let back = idx.unsigned_abs() as usize;
                                v_len.checked_sub(back).map(|u| u as u32)
                            } else {
                                None
                            };
                            if let Some(vi) = resolved {
                                face_indices.push(vi);
                            }
                        }
                        if face_indices.len() >= 3 {
                            let v0 = face_indices[0];
                            for w in face_indices[1..].windows(2) {
                                if v0 != w[0] && w[0] != w[1] && w[1] != v0 {
                                    mesh.push_triangle(v0, w[0], w[1]);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        continued.clear();
    }

    if mesh.is_empty() {
        return Err("Wavefront OBJ yielded 0 valid triangles".into());
    }

    Ok(ParsedMesh {
        format_variant: "obj",
        version_label: "Wavefront OBJ",
        units: "mm".into(),
        mesh,
        object_names,
        assembly_nodes: Vec::new(),
        attributes: Vec::new(),
        extra_texts: Vec::new(),
    })
}

// ============================================================================
// 4. Shared Mesh Indexing & Rendering (STL, 3MF, OBJ)
// ============================================================================

fn build_mesh_index(
    file_name: &str,
    format: CadFormat,
    parsed: &ParsedMesh,
    parse_ms: u128,
) -> IndexDoc {
    let mesh = &parsed.mesh;
    let bbox = mesh.bbox();
    let bbox_meta = bbox.is_valid().then(|| bbox.to_meta());
    let tri_count = mesh.triangle_count();
    let vert_count = mesh.vertex_count();
    let topo = mesh.check_topology();
    let vol_cm3 = mesh.volume_cm3();
    let area_cm2 = mesh.surface_area_cm2();
    let overhang_pct = mesh.overhang_pct_45();

    let mut doc = IndexDoc::new(file_name, format, parsed.version_label, parse_ms);
    doc.entity_count = tri_count;
    doc.layers = if parsed.object_names.is_empty() {
        vec!["Mesh".to_string()]
    } else {
        parsed.object_names.clone()
    };
    doc.layer_count = doc.layers.len();
    doc.histogram.insert("Triangle".into(), tri_count);
    doc.histogram.insert("Vertex".into(), vert_count);
    if !parsed.object_names.is_empty() {
        doc.histogram.insert("Object".into(), parsed.object_names.len());
    }
    doc.attributes = parsed.attributes.clone();
    doc.layouts = vec![
        LayoutMeta {
            name: "3D Print 4-View".into(),
            paper_w: 0.0,
            paper_h: 0.0,
            entity_count: tri_count,
        },
        LayoutMeta {
            name: "Isometric Preview".into(),
            paper_w: 0.0,
            paper_h: 0.0,
            entity_count: tri_count,
        },
    ];

    let mut seen_text = HashSet::new();
    let mut push_sample = |s: String| {
        let t = s.trim().to_string();
        if !t.is_empty() && doc.text_samples.len() < MAX_TEXT_SAMPLES && seen_text.insert(t.clone())
        {
            doc.text_samples.push(t);
        }
    };
    for name in &parsed.object_names {
        push_sample(name.clone());
    }
    for t in &parsed.extra_texts {
        push_sample(t.clone());
    }
    if let Some(bb) = bbox_meta {
        push_sample(format!(
            "Dimensions: {:.2} x {:.2} x {:.2} mm",
            bb.size_mm[0], bb.size_mm[1], bb.size_mm[2]
        ));
    }
    push_sample(format!(
        "Volume: {:.2} cm3 | Surface Area: {:.2} cm2 | Overhang >45 deg: {:.1}%",
        vol_cm3, area_cm2, overhang_pct
    ));
    push_sample(format!(
        "Topology: watertight={}, manifold={}",
        topo.watertight, topo.manifold
    ));

    doc.print_3d = Some(Print3dMeta {
        format_variant: parsed.format_variant.to_string(),
        bbox_mm: bbox_meta,
        volume_cm3: Some(vol_cm3),
        surface_area_cm2: Some(area_cm2),
        triangle_count: tri_count,
        vertex_count: vert_count,
        watertight: Some(topo.watertight),
        manifold: Some(topo.manifold),
        overhang_pct: Some(overhang_pct),
        object_names: parsed.object_names.clone(),
        ..Default::default()
    });

    doc.geometry_3d = Some(Geometry3dMeta {
        schema: Some(parsed.format_variant.to_string()),
        units: parsed.units.clone(),
        bbox_mm: bbox_meta,
        volume_cm3: Some(vol_cm3),
        surface_area_cm2: Some(area_cm2),
        triangle_count: tri_count,
        vertex_count: vert_count,
        watertight: Some(topo.watertight),
        manifold: Some(topo.manifold),
        parts: parsed.object_names.clone(),
        assembly_nodes: parsed.assembly_nodes.clone(),
    });

    doc
}

fn render_mesh_pages(
    file_name: &str,
    parsed: &ParsedMesh,
    index: &IndexDoc,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<Vec<PageImage>, String> {
    let p3 = index
        .print_3d
        .as_ref()
        .ok_or("missing print_3d metadata for mesh rendering")?;
    let vol = p3.volume_cm3.unwrap_or(0.0);
    let area = p3.surface_area_cm2.unwrap_or(0.0);
    let wt = p3.watertight.unwrap_or(false);
    let mf = p3.manifold.unwrap_or(false);
    let ov = p3.overhang_pct.unwrap_or(0.0);

    let title = parsed
        .attributes
        .iter()
        .find(|a| a.tag.eq_ignore_ascii_case("title"))
        .map(|a| format!("{} ({file_name})", a.value))
        .unwrap_or_else(|| file_name.to_string());

    let subtitle = format!(
        "{} | {} triangles | {} vertices{}",
        parsed.version_label,
        p3.triangle_count,
        p3.vertex_count,
        if parsed.object_names.is_empty() {
            String::new()
        } else {
            format!(" | {} objects", parsed.object_names.len())
        }
    );

    let mut quad_notes = vec![
        format!("Volume: {vol:.2} cm3 | Area: {area:.2} cm2"),
        format!(
            "Watertight: {} | Manifold: {}",
            if wt { "Yes" } else { "No" },
            if mf { "Yes" } else { "No" }
        ),
        format!("Overhang >45 deg: {ov:.1}%"),
    ];
    if !parsed.object_names.is_empty() {
        let preview: Vec<&str> = parsed.object_names.iter().take(4).map(String::as_str).collect();
        let suffix = if parsed.object_names.len() > 4 {
            format!(" (+{} more)", parsed.object_names.len() - 4)
        } else {
            String::new()
        };
        quad_notes.push(format!("Objects: {}{suffix}", preview.join(", ")));
    }

    let readiness = if wt && mf {
        "Print Check: Watertight & Manifold OK"
    } else if !wt {
        "Print Check: Non-Watertight Open Mesh"
    } else {
        "Print Check: Non-Manifold Edges Detected"
    };
    let supports = if ov > 5.0 {
        format!("Supports: Recommended (overhang >45 deg: {ov:.1}%)")
    } else {
        format!("Supports: Minimal / None (overhang >45 deg: {ov:.1}%)")
    };
    let iso_notes = vec![
        format!("Volume: {vol:.2} cm3 | Area: {area:.2} cm2"),
        format!("Triangles: {} | Vertices: {}", p3.triangle_count, p3.vertex_count),
        readiness.to_string(),
        supports,
    ];

    let style = ShadeStyle {
        base_color: (140, 176, 212),
        edge_color: (24, 34, 48),
        bg_color: (255, 255, 255),
        crease_angle_deg: 28.0,
        draw_edges: true,
        edge_width: 1.0,
    };

    let (page0, _) = render_quad_view_page(
        &parsed.mesh,
        "3D Print 4-View",
        &title,
        &subtitle,
        &quad_notes,
        &format!("{stem}-p00"),
        dirs,
        font,
        opts,
        &style,
    )?;

    let (page1, _) = render_single_view_page(
        &parsed.mesh,
        ViewKind::Isometric,
        "Isometric Preview",
        &title,
        &subtitle,
        &iso_notes,
        &format!("{stem}-p01"),
        dirs,
        font,
        opts,
        &style,
    )?;

    Ok(vec![page0, page1])
}

// ============================================================================
// 5. G-code Parser & Toolpath Renderer
// ============================================================================

fn parse_gcode_file(path: &Path) -> Result<ParsedGcode, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read G-code {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_gcode_str(&text)
}

fn parse_gcode_str(text: &str) -> Result<ParsedGcode, String> {
    let mut abs_xyz = true;
    let mut abs_e = true;
    let mut unit_scale = 1.0_f64;

    let mut cur_x = 0.0_f64;
    let mut cur_y = 0.0_f64;
    let mut cur_z = 0.0_f64;
    let mut cur_e = 0.0_f64;
    let mut peak_e = 0.0_f64;
    let mut has_xy = false;
    let mut has_extruded = false;

    let mut extrusion_moves = 0usize;
    let mut travel_moves = 0usize;
    let mut computed_filament_mm = 0.0_f64;

    let mut bbox = BBox3::empty();
    let mut extrusion_z_levels: BTreeSet<i64> = BTreeSet::new();
    let mut comment_layers: BTreeSet<i64> = BTreeSet::new();
    let mut header_layer_count: Option<usize> = None;
    let mut comment_layer_height: Option<f64> = None;
    let mut comment_filament_mm: Option<f64> = None;
    let mut comment_filament_g: Option<f64> = None;
    let mut estimated_print_time_s: Option<u64> = None;
    let mut nozzle_temp_c: Option<f64> = None;
    let mut bed_temp_c: Option<f64> = None;
    let mut slicer: Option<String> = None;
    let mut flavor: Option<String> = None;
    let mut attributes: Vec<Attr> = Vec::new();
    let mut attr_keys: HashSet<String> = HashSet::new();

    let mut polylines: Vec<ToolPolyline> = Vec::new();
    let mut raw_travels: Vec<(Vec3, Vec3)> = Vec::new();

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let (code_part, comment_part) = match trimmed.find(';') {
            Some(idx) => (trimmed[..idx].trim(), Some(trimmed[idx + 1..].trim())),
            None => (trimmed, None),
        };

        if let Some(comment) = comment_part {
            if !comment.is_empty() {
                parse_gcode_comment(
                    comment,
                    &mut slicer,
                    &mut flavor,
                    &mut estimated_print_time_s,
                    &mut header_layer_count,
                    &mut comment_layers,
                    &mut comment_layer_height,
                    &mut comment_filament_mm,
                    &mut comment_filament_g,
                    &mut attributes,
                    &mut attr_keys,
                );
            }
        }

        if code_part.is_empty() {
            continue;
        }

        // Strip parenthesized inline comments if present.
        let cleaned_owned;
        let code = if code_part.contains('(') {
            cleaned_owned = strip_paren_comments(code_part);
            cleaned_owned.trim()
        } else {
            code_part
        };
        if code.is_empty() {
            continue;
        }

        let mut tokens = code.split_whitespace();
        let Some(first_tok) = tokens.next() else { continue };
        // Ignore optional line numbers (`N123`).
        let cmd_tok = if first_tok.starts_with(['N', 'n'])
            && first_tok[1..].bytes().all(|b| b.is_ascii_digit())
        {
            match tokens.next() {
                Some(t) => t,
                None => continue,
            }
        } else {
            first_tok
        };

        let Some((letter, num)) = parse_gcode_word(cmd_tok) else {
            continue;
        };

        match (letter, num) {
            ('G', 0) | ('G', 1) => {
                let mut x_arg = None;
                let mut y_arg = None;
                let mut z_arg = None;
                let mut e_arg = None;
                for tok in tokens {
                    if tok.starts_with('*') {
                        break;
                    }
                    if let Some((ax, val)) = parse_axis_param(tok) {
                        match ax {
                            'X' => x_arg = Some(val * unit_scale),
                            'Y' => y_arg = Some(val * unit_scale),
                            'Z' => z_arg = Some(val * unit_scale),
                            'E' => e_arg = Some(val * unit_scale),
                            _ => {}
                        }
                    }
                }

                let nx = match x_arg {
                    Some(v) => if abs_xyz { v } else { cur_x + v },
                    None => cur_x,
                };
                let ny = match y_arg {
                    Some(v) => if abs_xyz { v } else { cur_y + v },
                    None => cur_y,
                };
                let nz = match z_arg {
                    Some(v) => if abs_xyz { v } else { cur_z + v },
                    None => cur_z,
                };
                let ne = match e_arg {
                    Some(v) => if abs_e { v } else { cur_e + v },
                    None => cur_e,
                };

                let delta_e = ne - cur_e;
                if ne > peak_e {
                    computed_filament_mm += ne - peak_e;
                    peak_e = ne;
                }

                let p0 = Vec3::new(cur_x, cur_y, cur_z);
                let p1 = Vec3::new(nx, ny, nz);
                let xy_dist = (nx - cur_x).hypot(ny - cur_y);
                let xyz_moved = xy_dist > 1e-6 || (nz - cur_z).abs() > 1e-6;

                if delta_e > 1e-6 && xy_dist > 1e-6 && has_xy {
                    extrusion_moves += 1;
                    has_extruded = true;
                    bbox.extend(p0);
                    bbox.extend(p1);
                    extrusion_z_levels.insert((nz * 100.0).round() as i64);
                    append_extrusion_segment(&mut polylines, p0, p1);
                } else if xyz_moved {
                    travel_moves += 1;
                    if has_extruded && has_xy {
                        raw_travels.push((p0, p1));
                    }
                }

                if x_arg.is_some() || y_arg.is_some() {
                    has_xy = true;
                }
                cur_x = nx;
                cur_y = ny;
                cur_z = nz;
                cur_e = ne;
            }
            ('G', 2) | ('G', 3) => {
                let cw = num == 2;
                let mut x_arg = None;
                let mut y_arg = None;
                let mut z_arg = None;
                let mut e_arg = None;
                let mut i_arg = 0.0_f64;
                let mut j_arg = 0.0_f64;
                let mut has_ij = false;
                for tok in tokens {
                    if tok.starts_with('*') {
                        break;
                    }
                    if let Some((ax, val)) = parse_axis_param(tok) {
                        match ax {
                            'X' => x_arg = Some(val * unit_scale),
                            'Y' => y_arg = Some(val * unit_scale),
                            'Z' => z_arg = Some(val * unit_scale),
                            'E' => e_arg = Some(val * unit_scale),
                            'I' => {
                                i_arg = val * unit_scale;
                                has_ij = true;
                            }
                            'J' => {
                                j_arg = val * unit_scale;
                                has_ij = true;
                            }
                            _ => {}
                        }
                    }
                }

                let nx = match x_arg {
                    Some(v) => if abs_xyz { v } else { cur_x + v },
                    None => cur_x,
                };
                let ny = match y_arg {
                    Some(v) => if abs_xyz { v } else { cur_y + v },
                    None => cur_y,
                };
                let nz = match z_arg {
                    Some(v) => if abs_xyz { v } else { cur_z + v },
                    None => cur_z,
                };
                let ne = match e_arg {
                    Some(v) => if abs_e { v } else { cur_e + v },
                    None => cur_e,
                };

                let delta_e = ne - cur_e;
                if ne > peak_e {
                    computed_filament_mm += ne - peak_e;
                    peak_e = ne;
                }

                let is_ext = delta_e > 1e-6 && has_xy;
                if has_ij && has_xy {
                    let cx = cur_x + i_arg;
                    let cy = cur_y + j_arg;
                    let r = i_arg.hypot(j_arg);
                    if r > 1e-6 {
                        let a0 = (cur_y - cy).atan2(cur_x - cx);
                        let a1 = (ny - cy).atan2(nx - cx);
                        let mut da = a1 - a0;
                        if cw {
                            if da >= -1e-9 {
                                da -= TAU;
                            }
                        } else if da <= 1e-9 {
                            da += TAU;
                        }
                        let steps = ((da.abs() / (10.0_f64.to_radians())).ceil() as usize).clamp(4, 64);
                        let mut prev = Vec3::new(cur_x, cur_y, cur_z);
                        if is_ext {
                            extrusion_moves += 1;
                            has_extruded = true;
                            extrusion_z_levels.insert((nz * 100.0).round() as i64);
                        } else {
                            travel_moves += 1;
                        }
                        for step in 1..=steps {
                            let t = step as f64 / steps as f64;
                            let ang = a0 + da * t;
                            let pt = if step == steps {
                                Vec3::new(nx, ny, nz)
                            } else {
                                Vec3::new(
                                    cx + r * ang.cos(),
                                    cy + r * ang.sin(),
                                    cur_z + (nz - cur_z) * t,
                                )
                            };
                            if is_ext {
                                bbox.extend(prev);
                                bbox.extend(pt);
                                append_extrusion_segment(&mut polylines, prev, pt);
                            } else if has_extruded {
                                raw_travels.push((prev, pt));
                            }
                            prev = pt;
                        }
                    }
                } else {
                    let p0 = Vec3::new(cur_x, cur_y, cur_z);
                    let p1 = Vec3::new(nx, ny, nz);
                    if is_ext {
                        extrusion_moves += 1;
                        has_extruded = true;
                        bbox.extend(p0);
                        bbox.extend(p1);
                        extrusion_z_levels.insert((nz * 100.0).round() as i64);
                        append_extrusion_segment(&mut polylines, p0, p1);
                    } else {
                        travel_moves += 1;
                        if has_extruded && has_xy {
                            raw_travels.push((p0, p1));
                        }
                    }
                }

                if x_arg.is_some() || y_arg.is_some() {
                    has_xy = true;
                }
                cur_x = nx;
                cur_y = ny;
                cur_z = nz;
                cur_e = ne;
            }
            ('G', 20) => unit_scale = 25.4,
            ('G', 21) => unit_scale = 1.0,
            ('G', 28) => {
                let mut any = false;
                for tok in tokens {
                    if let Some(c) = tok.chars().next() {
                        match c.to_ascii_uppercase() {
                            'X' => {
                                cur_x = 0.0;
                                any = true;
                            }
                            'Y' => {
                                cur_y = 0.0;
                                any = true;
                            }
                            'Z' => {
                                cur_z = 0.0;
                                any = true;
                            }
                            _ => {}
                        }
                    }
                }
                if !any {
                    cur_x = 0.0;
                    cur_y = 0.0;
                    cur_z = 0.0;
                }
            }
            ('G', 90) => {
                abs_xyz = true;
                abs_e = true;
            }
            ('G', 91) => {
                abs_xyz = false;
                abs_e = false;
            }
            ('G', 92) => {
                let mut any = false;
                for tok in tokens {
                    if let Some((ax, val)) = parse_axis_param(tok) {
                        any = true;
                        match ax {
                            'X' => cur_x = val * unit_scale,
                            'Y' => cur_y = val * unit_scale,
                            'Z' => cur_z = val * unit_scale,
                            'E' => {
                                cur_e = val * unit_scale;
                                peak_e = cur_e;
                            }
                            _ => {}
                        }
                    }
                }
                if !any {
                    cur_x = 0.0;
                    cur_y = 0.0;
                    cur_z = 0.0;
                    cur_e = 0.0;
                    peak_e = 0.0;
                }
            }
            ('M', 82) => abs_e = true,
            ('M', 83) => abs_e = false,
            ('M', 104) | ('M', 109) => {
                for tok in tokens {
                    if let Some(('S', val)) = parse_axis_param(tok) {
                        if val > 0.0 && nozzle_temp_c.is_none() {
                            nozzle_temp_c = Some(val);
                        }
                    }
                }
            }
            ('M', 140) | ('M', 190) => {
                for tok in tokens {
                    if let Some(('S', val)) = parse_axis_param(tok) {
                        if val > 0.0 && bed_temp_c.is_none() {
                            bed_temp_c = Some(val);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if extrusion_moves == 0 && travel_moves == 0 {
        return Err("G-code file contains no motion commands".into());
    }

    // Keep travel polylines inside an expanded extrusion bbox so end-of-print homing
    // does not distort visualization.
    if bbox.is_valid() && !raw_travels.is_empty() {
        let pad = bbox.diagonal().max(10.0) * 0.12;
        let tmin = Vec3::new(bbox.min.x - pad, bbox.min.y - pad, bbox.min.z - pad);
        let tmax = Vec3::new(bbox.max.x + pad, bbox.max.y + pad, bbox.max.z + pad);
        let in_box = |p: Vec3| {
            p.x >= tmin.x
                && p.x <= tmax.x
                && p.y >= tmin.y
                && p.y <= tmax.y
                && p.z >= tmin.z
                && p.z <= tmax.z
        };
        let stride = raw_travels.len().div_ceil(MAX_TRAVEL_POLYLINES).max(1);
        for (p0, p1) in raw_travels.into_iter().step_by(stride) {
            if in_box(p0) && in_box(p1) {
                polylines.push(ToolPolyline {
                    points: vec![p0, p1],
                    z_avg: 0.5 * (p0.z + p1.z),
                    extrusion: false,
                });
            }
        }
    }

    let layer_count = if !comment_layers.is_empty() {
        comment_layers.len()
    } else if let Some(n) = header_layer_count {
        n
    } else {
        extrusion_z_levels.len()
    };

    let layer_height_mm = comment_layer_height.or_else(|| infer_layer_height(&extrusion_z_levels));

    let filament_used_mm = comment_filament_mm.or_else(|| {
        (computed_filament_mm > 0.0).then_some((computed_filament_mm * 10.0).round() / 10.0)
    });

    if slicer.is_none() {
        slicer = flavor;
    }

    Ok(ParsedGcode {
        polylines,
        bbox,
        layer_count,
        layer_height_mm,
        extrusion_moves,
        travel_moves,
        filament_used_mm,
        filament_used_g: comment_filament_g,
        estimated_print_time_s,
        nozzle_temp_c,
        bed_temp_c,
        slicer,
        attributes,
    })
}

fn append_extrusion_segment(polylines: &mut Vec<ToolPolyline>, p0: Vec3, p1: Vec3) {
    let z_mid = 0.5 * (p0.z + p1.z);
    if let Some(last) = polylines.last_mut() {
        if last.extrusion {
            if let Some(&tail) = last.points.last() {
                if (tail - p0).length_sq() < 1e-6 && (tail.z - p1.z).abs() < 0.05 {
                    last.points.push(p1);
                    return;
                }
            }
        }
    }
    polylines.push(ToolPolyline { points: vec![p0, p1], z_avg: z_mid, extrusion: true });
}

fn infer_layer_height(z_levels: &BTreeSet<i64>) -> Option<f64> {
    if z_levels.len() < 2 {
        return None;
    }
    let zs: Vec<f64> = z_levels.iter().map(|&z| z as f64 / 100.0).collect();
    let mut deltas: Vec<f64> = zs
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&d| (0.02..=2.0).contains(&d))
        .collect();
    if deltas.is_empty() {
        return None;
    }
    deltas.sort_by(|a, b| a.total_cmp(b));
    let med = deltas[deltas.len() / 2];
    Some((med * 1000.0).round() / 1000.0)
}

fn strip_paren_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn parse_gcode_word(tok: &str) -> Option<(char, u32)> {
    let mut chars = tok.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    if !matches!(letter, 'G' | 'M') {
        return None;
    }
    let rest: String = chars.take_while(|c| c.is_ascii_digit()).collect();
    if rest.is_empty() {
        return None;
    }
    let num = rest.parse::<u32>().ok()?;
    Some((letter, num))
}

fn parse_axis_param(tok: &str) -> Option<(char, f64)> {
    let mut chars = tok.chars();
    let ax = chars.next()?.to_ascii_uppercase();
    if !ax.is_ascii_alphabetic() {
        return None;
    }
    let val = chars.as_str().parse::<f64>().ok()?;
    val.is_finite().then_some((ax, val))
}

#[allow(clippy::too_many_arguments)]
fn parse_gcode_comment(
    comment: &str,
    slicer: &mut Option<String>,
    flavor: &mut Option<String>,
    estimated_print_time_s: &mut Option<u64>,
    header_layer_count: &mut Option<usize>,
    comment_layers: &mut BTreeSet<i64>,
    comment_layer_height: &mut Option<f64>,
    comment_filament_mm: &mut Option<f64>,
    comment_filament_g: &mut Option<f64>,
    attributes: &mut Vec<Attr>,
    attr_keys: &mut HashSet<String>,
) {
    let lower = comment.to_ascii_lowercase();
    let mut push_attr = |k: &str, v: String| {
        if !v.is_empty() && attributes.len() < 40 && attr_keys.insert(k.to_string()) {
            attributes.push(Attr { tag: k.to_string(), value: v });
        }
    };

    if let Some(rest) = strip_prefix_ci(comment, "flavor:") {
        let v = rest.trim().to_string();
        if !v.is_empty() {
            push_attr("flavor", v.clone());
            if flavor.is_none() {
                *flavor = Some(v);
            }
        }
        return;
    }

    if slicer.is_none() {
        if let Some(rest) = strip_prefix_ci(comment, "generated by ")
            .or_else(|| strip_prefix_ci(comment, "generated with "))
        {
            let name = rest.split(" on ").next().unwrap_or(rest).trim().to_string();
            if !name.is_empty() {
                push_attr("slicer", name.clone());
                *slicer = Some(name);
            }
            return;
        }
        if lower.starts_with("prusaslicer")
            || lower.starts_with("bambustudio")
            || lower.starts_with("orcaslicer")
            || lower.starts_with("superslicer")
        {
            let name = comment.split(" on ").next().unwrap_or(comment).trim().to_string();
            push_attr("slicer", name.clone());
            *slicer = Some(name);
            return;
        }
    }

    if let Some(rest) = strip_prefix_ci(comment, "time:") {
        if let Ok(secs) = rest.trim().parse::<u64>() {
            *estimated_print_time_s = Some(secs);
            push_attr("estimated_time_s", secs.to_string());
        }
        return;
    }

    if lower.starts_with("estimated printing time") {
        if let Some((_, rhs)) = comment.split_once('=') {
            if let Some(secs) = parse_human_duration_s(rhs) {
                *estimated_print_time_s = Some(secs);
                push_attr("estimated_time", rhs.trim().to_string());
            }
        }
        return;
    }

    if let Some(rest) = strip_prefix_ci(comment, "layer_count:")
        .or_else(|| strip_prefix_ci(comment, "total layer number:"))
    {
        if let Ok(n) = rest.trim().parse::<usize>() {
            *header_layer_count = Some(n);
            push_attr("layer_count", n.to_string());
        }
        return;
    }

    if let Some(rest) = strip_prefix_ci(comment, "layer:") {
        if let Ok(idx) = rest.trim().parse::<i64>() {
            if idx >= 0 {
                comment_layers.insert(idx);
            }
        }
        return;
    }

    if comment_layer_height.is_none() {
        if let Some(rest) = strip_prefix_ci(comment, "layer_height")
            .or_else(|| strip_prefix_ci(comment, "layer height"))
        {
            let rhs = rest.trim_start_matches([' ', '=', ':']);
            if let Some(val) = parse_leading_f64(rhs) {
                if val > 0.0 && val < 10.0 {
                    *comment_layer_height = Some(val);
                    push_attr("layer_height_mm", format!("{val}"));
                }
            }
            return;
        }
    }

    if lower.starts_with("filament used") || lower.starts_with("total filament used") {
        if lower.contains("[g]") {
            if let Some((_, rhs)) = comment.split_once('=').or_else(|| comment.split_once(':')) {
                if let Some(g) = parse_leading_f64(rhs) {
                    *comment_filament_g = Some(g);
                    push_attr("filament_used_g", format!("{g}"));
                }
            }
        } else if lower.contains("[mm]") {
            if let Some((_, rhs)) = comment.split_once('=').or_else(|| comment.split_once(':')) {
                if let Some(mm) = parse_leading_f64(rhs) {
                    *comment_filament_mm = Some(mm);
                    push_attr("filament_used_mm", format!("{mm}"));
                }
            }
        } else if let Some((_, rhs)) = comment.split_once('=').or_else(|| comment.split_once(':')) {
            let rhs_trim = rhs.trim();
            if let Some(val) = parse_leading_f64(rhs_trim) {
                let unit_part = rhs_trim
                    .trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | ' '))
                    .to_ascii_lowercase();
                if unit_part.starts_with("mm") {
                    *comment_filament_mm = Some(val);
                    push_attr("filament_used_mm", format!("{val}"));
                } else if unit_part.starts_with('m') {
                    let mm = val * 1000.0;
                    *comment_filament_mm = Some(mm);
                    push_attr("filament_used_mm", format!("{mm:.1}"));
                } else if unit_part.starts_with('g') {
                    *comment_filament_g = Some(val);
                    push_attr("filament_used_g", format!("{val}"));
                }
            }
        }
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_leading_f64(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    let end = trimmed
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | 'e' | 'E')))
        .unwrap_or(trimmed.len());
    if end == 0 {
        return None;
    }
    trimmed[..end].parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_human_duration_s(s: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut matched = false;
    for tok in s.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if let Some(n) = lower.strip_suffix('d').and_then(|v| v.parse::<u64>().ok()) {
            total += n * 86_400;
            matched = true;
        } else if let Some(n) = lower.strip_suffix('h').and_then(|v| v.parse::<u64>().ok()) {
            total += n * 3_600;
            matched = true;
        } else if let Some(n) = lower.strip_suffix('m').and_then(|v| v.parse::<u64>().ok()) {
            total += n * 60;
            matched = true;
        } else if let Some(n) = lower.strip_suffix('s').and_then(|v| v.parse::<u64>().ok()) {
            total += n;
            matched = true;
        }
    }
    matched.then_some(total)
}

fn format_duration_hms(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else {
        format!("{m}m {s:02}s")
    }
}

fn build_gcode_index(file_name: &str, parsed: &ParsedGcode, parse_ms: u128) -> IndexDoc {
    let bbox_meta = parsed.bbox.is_valid().then(|| parsed.bbox.to_meta());
    let total_moves = parsed.extrusion_moves + parsed.travel_moves;

    let mut doc = IndexDoc::new(file_name, CadFormat::Gcode, "G-code", parse_ms);
    doc.entity_count = total_moves;
    doc.layer_count = parsed.layer_count;
    doc.layers = vec!["Extrusion".into(), "Travel".into()];
    doc.histogram.insert("ExtrusionMove".into(), parsed.extrusion_moves);
    doc.histogram.insert("TravelMove".into(), parsed.travel_moves);
    doc.histogram.insert("Layer".into(), parsed.layer_count);
    doc.attributes = parsed.attributes.clone();
    doc.layouts = vec![
        LayoutMeta {
            name: "G-code Isometric Toolpath".into(),
            paper_w: 0.0,
            paper_h: 0.0,
            entity_count: total_moves,
        },
        LayoutMeta {
            name: "G-code Top & Side Views".into(),
            paper_w: 0.0,
            paper_h: 0.0,
            entity_count: total_moves,
        },
    ];

    if let Some(ref s) = parsed.slicer {
        doc.text_samples.push(format!("Slicer: {s}"));
    }
    if let Some(bb) = bbox_meta {
        doc.text_samples.push(format!(
            "Dimensions: {:.2} x {:.2} x {:.2} mm",
            bb.size_mm[0], bb.size_mm[1], bb.size_mm[2]
        ));
    }
    doc.text_samples.push(format!(
        "Layers: {} | Extrusions: {} | Travels: {}",
        parsed.layer_count, parsed.extrusion_moves, parsed.travel_moves
    ));
    if let (Some(nt), Some(bt)) = (parsed.nozzle_temp_c, parsed.bed_temp_c) {
        doc.text_samples
            .push(format!("Temps: Nozzle {:.0} C | Bed {:.0} C", nt, bt));
    } else if let Some(nt) = parsed.nozzle_temp_c {
        doc.text_samples.push(format!("Nozzle: {:.0} C", nt));
    }
    if let Some(fil) = parsed.filament_used_mm {
        doc.text_samples.push(format!("Filament: {fil:.1} mm"));
    }
    if let Some(secs) = parsed.estimated_print_time_s {
        doc.text_samples
            .push(format!("Estimated Print Time: {}", format_duration_hms(secs)));
    }

    doc.print_3d = Some(Print3dMeta {
        format_variant: "gcode".into(),
        bbox_mm: bbox_meta,
        layer_count: Some(parsed.layer_count),
        layer_height_mm: parsed.layer_height_mm,
        filament_used_mm: parsed.filament_used_mm,
        filament_used_g: parsed.filament_used_g,
        estimated_print_time_s: parsed.estimated_print_time_s,
        nozzle_temp_c: parsed.nozzle_temp_c,
        bed_temp_c: parsed.bed_temp_c,
        slicer: parsed.slicer.clone(),
        extrusion_moves: Some(parsed.extrusion_moves),
        travel_moves: Some(parsed.travel_moves),
        ..Default::default()
    });

    doc
}

/// Z-height color ramp: cool blue base -> cyan -> amber -> vivid orange top.
fn z_height_color(z: f64, z_min: f64, z_max: f64) -> (u8, u8, u8) {
    let t = if (z_max - z_min).abs() < 1e-6 {
        0.5
    } else {
        ((z - z_min) / (z_max - z_min)).clamp(0.0, 1.0)
    };
    const STOPS: [(f64, (f64, f64, f64)); 4] = [
        (0.00, (24.0, 92.0, 198.0)),
        (0.35, (14.0, 168.0, 190.0)),
        (0.72, (236.0, 162.0, 28.0)),
        (1.00, (226.0, 78.0, 24.0)),
    ];
    for w in STOPS.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t <= t1 {
            let u = ((t - t0) / (t1 - t0).max(1e-9)).clamp(0.0, 1.0);
            let r = (c0.0 + (c1.0 - c0.0) * u).round().clamp(0.0, 255.0) as u8;
            let g = (c0.1 + (c1.1 - c0.1) * u).round().clamp(0.0, 255.0) as u8;
            let b = (c0.2 + (c1.2 - c0.2) * u).round().clamp(0.0, 255.0) as u8;
            return (r, g, b);
        }
    }
    (226, 78, 24)
}

type ColoredPolyline3d = (Vec<Vec3>, (u8, u8, u8), f32);
type ColorStrokeKey = ((u8, u8, u8), u32);

fn build_gcode_colored_polylines(
    parsed: &ParsedGcode,
) -> (Vec<ColoredPolyline3d>, Vec<ColoredPolyline3d>) {
    let z_min = if parsed.bbox.is_valid() { parsed.bbox.min.z } else { 0.0 };
    let z_max = if parsed.bbox.is_valid() { parsed.bbox.max.z } else { 1.0 };
    let mut travels = Vec::new();
    let mut extrusions = Vec::new();
    for pl in &parsed.polylines {
        if pl.points.len() < 2 {
            continue;
        }
        if pl.extrusion {
            let col = z_height_color(pl.z_avg, z_min, z_max);
            extrusions.push((pl.points.clone(), col, 1.4));
        } else {
            travels.push((pl.points.clone(), (198, 208, 220), 0.7));
        }
    }
    (travels, extrusions)
}

/// Downsample polylines cleanly so exported SVG stays below `MAX_SVG_SEGMENTS`.
fn downsample_for_svg(
    polylines: &[ColoredPolyline3d],
    max_segments: usize,
) -> Vec<ColoredPolyline3d> {
    let total_segs: usize = polylines.iter().map(|(pts, _, _)| pts.len().saturating_sub(1)).sum();
    if total_segs <= max_segments {
        return polylines.to_vec();
    }
    let stride = total_segs.div_ceil(max_segments).max(1);
    let mut out = Vec::with_capacity(polylines.len());
    let mut seg_idx = 0usize;
    for (pts, col, w) in polylines {
        if pts.len() < 2 {
            continue;
        }
        if stride == 1 {
            out.push((pts.clone(), *col, *w));
            continue;
        }
        let mut kept = Vec::new();
        kept.push(pts[0]);
        for (i, &p) in pts[1..].iter().enumerate() {
            let is_last = i + 2 == pts.len();
            if is_last || seg_idx.is_multiple_of(stride) {
                kept.push(p);
            }
            seg_idx += 1;
        }
        if kept.len() >= 2 {
            out.push((kept, *col, *w));
        }
    }
    out
}

fn append_polylines_svg_group(
    svg: &mut String,
    polylines: &[ColoredPolyline3d],
    proj: &Projection,
    clip_rect: Option<(usize, f32, f32, f32, f32)>,
) {
    if let Some((id, x, y, w, h)) = clip_rect {
        let _ = write!(
            svg,
            r#"<clipPath id="gclip{id}"><rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}"/></clipPath><g clip-path="url(#gclip{id})">"#
        );
    } else {
        svg.push_str("<g>");
    }

    // Batch polylines by color into compact `<path>` elements.
    let mut by_color: BTreeMap<ColorStrokeKey, Vec<&[Vec3]>> = BTreeMap::new();
    for (pts, col, width) in polylines {
        if pts.len() >= 2 {
            let w_key = (*width * 100.0).round() as u32;
            by_color.entry((*col, w_key)).or_default().push(pts.as_slice());
        }
    }

    for (((r, g, b), w_key), group) in by_color {
        let sw = w_key as f32 / 100.0;
        let _ = write!(
            svg,
            r##"<path fill="none" stroke="#{r:02x}{g:02x}{b:02x}" stroke-width="{sw:.2}" stroke-linecap="round" stroke-linejoin="round" d=""##
        );
        for pts in group {
            let (x0, y0, _) = proj.project(pts[0]);
            let _ = write!(svg, "M{x0:.1} {y0:.1}");
            for &p in &pts[1..] {
                let (x, y, _) = proj.project(p);
                let _ = write!(svg, "L{x:.1} {y:.1}");
            }
        }
        svg.push_str(r#""/>"#);
    }

    svg.push_str("</g>");
}

fn build_plate_grid(bbox: BBox3) -> Vec<ColoredPolyline3d> {
    if !bbox.is_valid() {
        return Vec::new();
    }
    let z = bbox.min.z;
    let margin = bbox.size().x.max(bbox.size().y).max(10.0) * 0.08;
    let x0 = bbox.min.x - margin;
    let x1 = bbox.max.x + margin;
    let y0 = bbox.min.y - margin;
    let y1 = bbox.max.y + margin;
    let border_col = (203, 213, 225);
    let grid_col = (232, 237, 244);

    let mut lines = vec![(
        vec![
            Vec3::new(x0, y0, z),
            Vec3::new(x1, y0, z),
            Vec3::new(x1, y1, z),
            Vec3::new(x0, y1, z),
            Vec3::new(x0, y0, z),
        ],
        border_col,
        1.0,
    )];

    let steps = 4usize;
    for i in 1..steps {
        let t = i as f64 / steps as f64;
        let gx = x0 + (x1 - x0) * t;
        let gy = y0 + (y1 - y0) * t;
        lines.push((vec![Vec3::new(gx, y0, z), Vec3::new(gx, y1, z)], grid_col, 0.8));
        lines.push((vec![Vec3::new(x0, gy, z), Vec3::new(x1, gy, z)], grid_col, 0.8));
    }
    lines
}

fn draw_z_legend(
    pixmap: &mut Pixmap,
    font: Option<&FontVec>,
    bbox: BBox3,
    labels: &mut Vec<RenderedLabel>,
) {
    if !bbox.is_valid() {
        return;
    }
    let h = pixmap.height() as f32;
    let border = 14.0_f32;
    let bar_w = 14.0_f32;
    let bar_h = (h * 0.16).clamp(80.0, 150.0);
    let bx = border + 16.0;
    let by = h - border - bar_h - 18.0;
    let sz = (h * 0.015).clamp(10.0, 13.0);

    let steps = 24usize;
    let step_h = bar_h / steps as f32;
    for i in 0..steps {
        let frac = 1.0 - (i as f64 / (steps - 1) as f64);
        let col = z_height_color(frac, 0.0, 1.0);
        draw_rect_fill(pixmap, bx, by + (i as f32) * step_h, bar_w, step_h + 0.8, col);
    }
    draw_rect_stroke(pixmap, bx, by, bar_w, bar_h, (100, 116, 139), 1.0);

    labels.push(draw_label(
        pixmap,
        font,
        &format!("Z {:.1} mm", bbox.max.z),
        bx + bar_w + 8.0,
        by + sz,
        sz,
        (30, 41, 59),
        "LEGEND",
    ));
    labels.push(draw_label(
        pixmap,
        font,
        &format!("Z {:.1} mm", bbox.min.z),
        bx + bar_w + 8.0,
        by + bar_h,
        sz,
        (30, 41, 59),
        "LEGEND",
    ));
}

fn gcode_summary_strings(parsed: &ParsedGcode) -> (String, Vec<String>) {
    let mut sub_parts = Vec::new();
    if let Some(ref s) = parsed.slicer {
        sub_parts.push(s.clone());
    } else {
        sub_parts.push("G-code Toolpath".to_string());
    }
    sub_parts.push(format!("{} layers", parsed.layer_count));
    if let Some(lh) = parsed.layer_height_mm {
        sub_parts.push(format!("layer {lh:.2} mm"));
    }
    let subtitle = sub_parts.join(" | ");

    let mut notes = Vec::new();
    match (parsed.nozzle_temp_c, parsed.bed_temp_c) {
        (Some(n), Some(b)) => notes.push(format!("Nozzle: {n:.0} C | Bed: {b:.0} C")),
        (Some(n), None) => notes.push(format!("Nozzle: {n:.0} C")),
        (None, Some(b)) => notes.push(format!("Bed: {b:.0} C")),
        (None, None) => {}
    }
    match (parsed.filament_used_mm, parsed.filament_used_g) {
        (Some(mm), Some(g)) => notes.push(format!("Filament: {mm:.1} mm ({g:.1} g)")),
        (Some(mm), None) => notes.push(format!("Filament: {mm:.1} mm ({:.2} m)", mm / 1000.0)),
        (None, Some(g)) => notes.push(format!("Filament: {g:.1} g")),
        (None, None) => {}
    }
    if let Some(secs) = parsed.estimated_print_time_s {
        notes.push(format!("Est. Print Time: {}", format_duration_hms(secs)));
    }
    notes.push(format!(
        "Extrusions: {} | Travels: {}",
        parsed.extrusion_moves, parsed.travel_moves
    ));
    (subtitle, notes)
}

fn render_gcode_pages(
    file_name: &str,
    parsed: &ParsedGcode,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<Vec<PageImage>, String> {
    let w = (opts.target_long as u32).clamp(800, opts.max_side);
    let h = ((w as f32) * 0.72).round() as u32;
    let h = h.clamp(600, opts.max_side);

    let (subtitle, notes) = gcode_summary_strings(parsed);
    let (travels, extrusions) = build_gcode_colored_polylines(parsed);
    let plate = build_plate_grid(parsed.bbox);
    let total_moves = parsed.extrusion_moves + parsed.travel_moves;
    let diag = parsed.bbox.diagonal().max(1.0) as f32;

    let border = 14.0_f32;
    let header_h = (h as f32 * 0.068).clamp(44.0, 74.0);
    let content_x = border as u32;
    let content_y = (border + header_h) as u32;
    let content_w = w.saturating_sub(2 * content_x);
    let content_h = h.saturating_sub(content_y + border as u32);

    // ---- Page 0: G-code Isometric Toolpath ----
    let mut pix0 = Pixmap::new(w, h).ok_or("failed to allocate G-code isometric pixmap")?;
    pix0.fill(Color::WHITE);
    let mut zbuf0 = vec![f32::NEG_INFINITY; (w as usize) * (h as usize)];

    let proj_iso = Projection::fit(
        parsed.bbox,
        ViewKind::Isometric,
        (content_x as f32, content_y as f32, content_w as f32, content_h as f32),
        (content_w.min(content_h) as f32) * 0.09,
    );
    let vp0 = (content_x, content_y, content_w, content_h);
    rasterize_polylines_3d(&mut pix0, &mut zbuf0, &plate, &proj_iso, vp0, -diag * 0.02);
    rasterize_polylines_3d(&mut pix0, &mut zbuf0, &travels, &proj_iso, vp0, -diag * 0.01);
    rasterize_polylines_3d(&mut pix0, &mut zbuf0, &extrusions, &proj_iso, vp0, 0.0);

    let mut labels0 =
        layout_title_and_dimensions(&mut pix0, font, file_name, &subtitle, &parsed.bbox, &notes);
    let view_sz = (h as f32 * 0.017).clamp(11.0, 15.0);
    labels0.push(draw_label(
        &mut pix0,
        font,
        "ISOMETRIC TOOLPATH",
        content_x as f32 + 12.0,
        content_y as f32 + view_sz + 10.0,
        view_sz,
        (71, 85, 105),
        "VIEW",
    ));
    draw_z_legend(&mut pix0, font, parsed.bbox, &mut labels0);

    let svg0 = opts.export_svg.then(|| {
        let ext_svg = downsample_for_svg(&extrusions, MAX_SVG_SEGMENTS);
        let trv_svg = downsample_for_svg(&travels, 3_000);
        let mut s = crate::svg::start(w, h, "#ffffff");
        append_polylines_svg_group(&mut s, &plate, &proj_iso, None);
        append_polylines_svg_group(&mut s, &trv_svg, &proj_iso, None);
        append_polylines_svg_group(&mut s, &ext_svg, &proj_iso, None);
        s.push_str("</svg>");
        s
    });

    let page0 = write_raster_page(
        dirs,
        &format!("{stem}-p00"),
        "G-code Isometric Toolpath",
        total_moves,
        extrusions.len() + travels.len(),
        pix0,
        labels0,
        svg0,
        *opts,
    )?;

    // ---- Page 1: G-code Top (XY) & Front (XZ) Orthographic Views ----
    let mut pix1 = Pixmap::new(w, h).ok_or("failed to allocate G-code ortho pixmap")?;
    pix1.fill(Color::WHITE);
    let mut zbuf1 = vec![f32::NEG_INFINITY; (w as usize) * (h as usize)];

    let half_w = content_w / 2;
    let vp_top = (content_x, content_y, half_w, content_h);
    let vp_front = (content_x + half_w, content_y, content_w - half_w, content_h);

    let pad_top = (vp_top.2.min(vp_top.3) as f32) * 0.10;
    let pad_front = (vp_front.2.min(vp_front.3) as f32) * 0.10;
    let proj_top = Projection::fit(
        parsed.bbox,
        ViewKind::Top,
        (vp_top.0 as f32, vp_top.1 as f32, vp_top.2 as f32, vp_top.3 as f32),
        pad_top,
    );
    let proj_front = Projection::fit(
        parsed.bbox,
        ViewKind::Front,
        (vp_front.0 as f32, vp_front.1 as f32, vp_front.2 as f32, vp_front.3 as f32),
        pad_front,
    );

    rasterize_polylines_3d(&mut pix1, &mut zbuf1, &plate, &proj_top, vp_top, -diag * 0.02);
    rasterize_polylines_3d(&mut pix1, &mut zbuf1, &travels, &proj_top, vp_top, -diag * 0.01);
    rasterize_polylines_3d(&mut pix1, &mut zbuf1, &extrusions, &proj_top, vp_top, 0.0);

    rasterize_polylines_3d(&mut pix1, &mut zbuf1, &travels, &proj_front, vp_front, -diag * 0.01);
    rasterize_polylines_3d(&mut pix1, &mut zbuf1, &extrusions, &proj_front, vp_front, 0.0);

    draw_line_2d(
        &mut pix1,
        (content_x + half_w) as f32,
        content_y as f32,
        (content_x + half_w) as f32,
        (content_y + content_h) as f32,
        (203, 213, 225),
        1.0,
    );

    let mut labels1 =
        layout_title_and_dimensions(&mut pix1, font, file_name, &subtitle, &parsed.bbox, &notes);
    labels1.push(draw_label(
        &mut pix1,
        font,
        "TOP (XY)",
        vp_top.0 as f32 + 12.0,
        vp_top.1 as f32 + view_sz + 10.0,
        view_sz,
        (71, 85, 105),
        "VIEW",
    ));
    labels1.push(draw_label(
        &mut pix1,
        font,
        "FRONT (XZ)",
        vp_front.0 as f32 + 12.0,
        vp_front.1 as f32 + view_sz + 10.0,
        view_sz,
        (71, 85, 105),
        "VIEW",
    ));

    let svg1 = opts.export_svg.then(|| {
        let half_cap = MAX_SVG_SEGMENTS / 2;
        let ext_svg = downsample_for_svg(&extrusions, half_cap);
        let trv_svg = downsample_for_svg(&travels, 1_500);
        let mut s = crate::svg::start(w, h, "#ffffff");
        let c_top = Some((0, vp_top.0 as f32, vp_top.1 as f32, vp_top.2 as f32, vp_top.3 as f32));
        let c_front =
            Some((1, vp_front.0 as f32, vp_front.1 as f32, vp_front.2 as f32, vp_front.3 as f32));
        append_polylines_svg_group(&mut s, &plate, &proj_top, c_top);
        append_polylines_svg_group(&mut s, &trv_svg, &proj_top, c_top);
        append_polylines_svg_group(&mut s, &ext_svg, &proj_top, c_top);
        append_polylines_svg_group(&mut s, &trv_svg, &proj_front, c_front);
        append_polylines_svg_group(&mut s, &ext_svg, &proj_front, c_front);
        let _ = write!(
            s,
            r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#cbd5e1" stroke-width="1"/>"##,
            content_x + half_w,
            content_y,
            content_x + half_w,
            content_y + content_h
        );
        s.push_str("</svg>");
        s
    });

    let page1 = write_raster_page(
        dirs,
        &format!("{stem}-p01"),
        "G-code Top & Side Views",
        total_moves,
        extrusions.len() + travels.len(),
        pix1,
        labels1,
        svg1,
        *opts,
    )?;

    Ok(vec![page0, page1])
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn build_binary_stl_cube(header_prefix: &[u8], size: f32) -> Vec<u8> {
        let v: [[f32; 3]; 8] = [
            [0.0, 0.0, 0.0],
            [size, 0.0, 0.0],
            [size, size, 0.0],
            [0.0, size, 0.0],
            [0.0, 0.0, size],
            [size, 0.0, size],
            [size, size, size],
            [0.0, size, size],
        ];
        let tris: [[usize; 3]; 12] = [
            [0, 2, 1], [0, 3, 2],
            [4, 5, 6], [4, 6, 7],
            [0, 1, 5], [0, 5, 4],
            [3, 7, 6], [3, 6, 2],
            [0, 4, 7], [0, 7, 3],
            [1, 2, 6], [1, 6, 5],
        ];
        let mut out = vec![0u8; 84 + tris.len() * 50];
        let copy_len = header_prefix.len().min(80);
        out[..copy_len].copy_from_slice(&header_prefix[..copy_len]);
        out[80..84].copy_from_slice(&(tris.len() as u32).to_le_bytes());
        for (i, t) in tris.iter().enumerate() {
            let off = 84 + i * 50;
            for (k, &vi) in t.iter().enumerate() {
                let vo = off + 12 + k * 12;
                out[vo..vo + 4].copy_from_slice(&v[vi][0].to_le_bytes());
                out[vo + 4..vo + 8].copy_from_slice(&v[vi][1].to_le_bytes());
                out[vo + 8..vo + 12].copy_from_slice(&v[vi][2].to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn binary_stl_starting_with_solid_is_detected_as_binary() {
        let bytes = build_binary_stl_cube(b"solid tricky_binary_header", 20.0);
        let parsed = parse_stl_bytes(&bytes).unwrap();
        assert_eq!(parsed.format_variant, "stl_binary");
        assert_eq!(parsed.mesh.triangle_count(), 12);
        // Welded cube has 8 unique vertices, not 36.
        assert_eq!(parsed.mesh.vertex_count(), 8);
        assert!((parsed.mesh.volume_cm3() - 8.0).abs() < 1e-4);
        let topo = parsed.mesh.check_topology();
        assert!(topo.watertight);
        assert!(topo.manifold);
    }

    #[test]
    fn ascii_stl_with_tabs_parses_cleanly() {
        let stl = "\
solid\ttab_part
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 10 0 0
      vertex 0 10 0
    endloop
  endfacet
endsolid\ttab_part
";
        let parsed = parse_stl_bytes(stl.as_bytes()).unwrap();
        assert_eq!(parsed.format_variant, "stl_ascii");
        assert_eq!(parsed.mesh.triangle_count(), 1);
        assert_eq!(parsed.object_names, vec!["tab_part"]);
    }

    #[test]
    fn obj_handles_ngons_and_negative_relative_indices() {
        let obj = "\
o bracket_top
v 0 0 0
v 10 0 0
v 10 10 0
v 0 10 0
g face_group
f -4//1 -3//1 -2//1 -1//1
";
        let parsed = parse_obj_str(obj).unwrap();
        assert_eq!(parsed.format_variant, "obj");
        assert_eq!(parsed.mesh.vertex_count(), 4);
        assert_eq!(parsed.mesh.triangle_count(), 2);
        assert_eq!(parsed.object_names, vec!["bracket_top", "face_group"]);
    }

    #[test]
    fn threemf_scales_units_and_composes_transforms() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="inch" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
  <metadata name="Title">Unit Block</metadata>
  <resources>
    <object id="1" name="base_tri">
      <mesh>
        <vertices>
          <vertex x="0" y="0" z="0" />
          <vertex x="1" y="0" z="0" />
          <vertex x="0" y="1" z="0" />
        </vertices>
        <triangles>
          <triangle v1="0" v2="1" v3="2" />
        </triangles>
      </mesh>
    </object>
    <object id="2" name="assembly_root">
      <components>
        <component objectid="1" transform="1 0 0 0 1 0 0 0 1 1 0 0" />
      </components>
    </object>
  </resources>
  <build>
    <item objectid="2" transform="1 0 0 0 1 0 0 0 1 0 2 0" />
  </build>
</model>"#;
        let parsed = parse_3mf_model_xml(xml).unwrap();
        assert_eq!(parsed.mesh.triangle_count(), 1);
        assert_eq!(parsed.object_names, vec!["base_tri", "assembly_root"]);
        let bb = parsed.mesh.bbox();
        // Translated by (1, 2, 0) inches -> min = (25.4, 50.8, 0.0) mm
        assert!((bb.min.x - 25.4).abs() < 1e-6);
        assert!((bb.min.y - 50.8).abs() < 1e-6);
        assert!((bb.size().x - 25.4).abs() < 1e-6);
    }

    #[test]
    fn gcode_parses_arcs_relative_modes_and_z_layers() {
        let gcode = "\
; generated by PrusaSlicer 2.7.0 on 2026-01-01
; layer_height = 0.2
; filament used [mm] = 123.4
; filament used [g] = 0.37
; estimated printing time (normal mode) = 1h 02m 05s
M140 S60
M104 S215
G21
G90
M82
G92 E0
G0 X0 Y0 Z0.2
G1 X10 Y0 E0.5
G3 X10 Y10 I0 J5 E1.0
G91
G1 Z0.2
G90
G1 X0 Y10 E1.5
M104 S0
M140 S0
";
        let parsed = parse_gcode_str(gcode).unwrap();
        assert_eq!(parsed.slicer.as_deref(), Some("PrusaSlicer 2.7.0"));
        assert_eq!(parsed.layer_count, 2);
        assert_eq!(parsed.layer_height_mm, Some(0.2));
        assert_eq!(parsed.nozzle_temp_c, Some(215.0));
        assert_eq!(parsed.bed_temp_c, Some(60.0));
        assert_eq!(parsed.filament_used_mm, Some(123.4));
        assert_eq!(parsed.filament_used_g, Some(0.37));
        assert_eq!(parsed.estimated_print_time_s, Some(3725));
        assert_eq!(parsed.extrusion_moves, 3);
        assert!(parsed.bbox.is_valid());
        assert!((parsed.bbox.max.z - 0.4).abs() < 1e-6);
    }
}
