//! Shared pure-Rust 3D geometry, mesh analysis, projection, Z-buffered rasterization,
//! vector SVG export, and engineering title/dimension sheet layout utilities.
//!
//! Designed for reuse by `step` and `print3d` (STL, 3MF, OBJ, G-code).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::ops::{Add, Mul, Neg, Sub};

use ab_glyph::FontVec;
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PremultipliedColorU8, Stroke,
    Transform,
};

use crate::metadata::BBox3Meta;
use crate::model::{Aff, P};
use crate::output::{write_raster_page, OutDirs, PageImage};
use crate::render::{RenderOpts, RenderedLabel};
use crate::text::text_contours;

/// 3D vector / point in double precision (typically millimetres).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };

    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    pub fn dot(self, rhs: Vec3) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    pub fn cross(self, rhs: Vec3) -> Vec3 {
        Vec3 {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    #[inline]
    pub fn normalize(self) -> Vec3 {
        let len = self.length();
        if len > 1e-12 {
            self * (1.0 / len)
        } else {
            Vec3::ZERO
        }
    }

    #[inline]
    pub fn min(self, rhs: Vec3) -> Vec3 {
        Vec3::new(self.x.min(rhs.x), self.y.min(rhs.y), self.z.min(rhs.z))
    }

    #[inline]
    pub fn max(self, rhs: Vec3) -> Vec3 {
        Vec3::new(self.x.max(rhs.x), self.y.max(rhs.y), self.z.max(rhs.z))
    }

    #[inline]
    pub fn lerp(self, rhs: Vec3, t: f64) -> Vec3 {
        self + (rhs - self) * t
    }

    #[inline]
    pub fn to_array(self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    #[inline]
    fn add(self, rhs: Vec3) -> Vec3 {
        Vec3::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl Sub for Vec3 {
    type Output = Vec3;
    #[inline]
    fn sub(self, rhs: Vec3) -> Vec3 {
        Vec3::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl Neg for Vec3 {
    type Output = Vec3;
    #[inline]
    fn neg(self) -> Vec3 {
        Vec3::new(-self.x, -self.y, -self.z)
    }
}

impl Mul<f64> for Vec3 {
    type Output = Vec3;
    #[inline]
    fn mul(self, rhs: f64) -> Vec3 {
        Vec3::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

/// Axis-aligned 3D bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBox3 {
    pub min: Vec3,
    pub max: Vec3,
}

impl BBox3 {
    pub fn empty() -> Self {
        Self {
            min: Vec3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY),
            max: Vec3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
        }
    }

    pub fn from_points(pts: &[Vec3]) -> Self {
        let mut b = Self::empty();
        for &p in pts {
            b.extend(p);
        }
        b
    }

    pub fn extend(&mut self, p: Vec3) {
        if p.is_finite() {
            self.min = self.min.min(p);
            self.max = self.max.max(p);
        }
    }

    pub fn merge(&mut self, other: BBox3) {
        if other.is_valid() {
            self.extend(other.min);
            self.extend(other.max);
        }
    }

    pub fn is_valid(&self) -> bool {
        self.min.is_finite()
            && self.max.is_finite()
            && self.max.x >= self.min.x
            && self.max.y >= self.min.y
            && self.max.z >= self.min.z
    }

    pub fn size(&self) -> Vec3 {
        if self.is_valid() {
            self.max - self.min
        } else {
            Vec3::ZERO
        }
    }

    pub fn center(&self) -> Vec3 {
        if self.is_valid() {
            (self.min + self.max) * 0.5
        } else {
            Vec3::ZERO
        }
    }

    pub fn diagonal(&self) -> f64 {
        self.size().length()
    }

    pub fn corners(&self) -> [Vec3; 8] {
        [
            Vec3::new(self.min.x, self.min.y, self.min.z),
            Vec3::new(self.max.x, self.min.y, self.min.z),
            Vec3::new(self.min.x, self.max.y, self.min.z),
            Vec3::new(self.max.x, self.max.y, self.min.z),
            Vec3::new(self.min.x, self.min.y, self.max.z),
            Vec3::new(self.max.x, self.min.y, self.max.z),
            Vec3::new(self.min.x, self.max.y, self.max.z),
            Vec3::new(self.max.x, self.max.y, self.max.z),
        ]
    }

    pub fn to_meta(&self) -> BBox3Meta {
        let s = self.size();
        BBox3Meta {
            min_mm: self.min.to_array(),
            max_mm: self.max.to_array(),
            size_mm: s.to_array(),
        }
    }
}

/// Edge-topology verification summary for a triangle mesh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TopologyCheck {
    pub watertight: bool,
    pub manifold: bool,
    pub boundary_edges: usize,
    pub non_manifold_edges: usize,
}

/// Indexed 3D triangle mesh.
#[derive(Debug, Clone, Default)]
pub struct TriMesh {
    pub vertices: Vec<Vec3>,
    pub indices: Vec<[u32; 3]>,
    pub name: Option<String>,
}

impl TriMesh {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_name(name: impl Into<String>) -> Self {
        Self { name: Some(name.into()), ..Self::default() }
    }

    pub fn push_vertex(&mut self, v: Vec3) -> u32 {
        let idx = self.vertices.len() as u32;
        self.vertices.push(v);
        idx
    }

    pub fn push_triangle(&mut self, a: u32, b: u32, c: u32) {
        self.indices.push([a, b, c]);
    }

    pub fn push_raw_triangle(&mut self, a: Vec3, b: Vec3, c: Vec3) {
        let ia = self.push_vertex(a);
        let ib = self.push_vertex(b);
        let ic = self.push_vertex(c);
        self.push_triangle(ia, ib, ic);
    }

    pub fn merge(&mut self, other: &TriMesh) {
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        for &[a, b, c] in &other.indices {
            self.indices.push([a + base, b + base, c + base]);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len()
    }

    pub fn vertex_count(&self) -> usize {
        self.vertices.len()
    }

    pub fn bbox(&self) -> BBox3 {
        BBox3::from_points(&self.vertices)
    }

    fn tri_verts(&self, tri: [u32; 3]) -> Option<(Vec3, Vec3, Vec3)> {
        let a = *self.vertices.get(tri[0] as usize)?;
        let b = *self.vertices.get(tri[1] as usize)?;
        let c = *self.vertices.get(tri[2] as usize)?;
        Some((a, b, c))
    }

    /// Signed volume in cubic model units (mm^3 when vertices are in mm).
    /// Positive for outward-oriented closed meshes.
    pub fn signed_volume(&self) -> f64 {
        let mut vol6 = 0.0;
        for &tri in &self.indices {
            if let Some((a, b, c)) = self.tri_verts(tri) {
                vol6 += a.dot(b.cross(c));
            }
        }
        vol6 / 6.0
    }

    /// Absolute enclosed volume in mm^3 (assuming mm coordinates).
    pub fn volume_mm3(&self) -> f64 {
        self.signed_volume().abs()
    }

    /// Absolute enclosed volume in cm^3 (assuming mm coordinates).
    pub fn volume_cm3(&self) -> f64 {
        self.volume_mm3() / 1000.0
    }

    /// Total surface area in square model units (mm^2 when vertices are in mm).
    pub fn surface_area(&self) -> f64 {
        let mut area = 0.0;
        for &tri in &self.indices {
            if let Some((a, b, c)) = self.tri_verts(tri) {
                area += 0.5 * (b - a).cross(c - a).length();
            }
        }
        area
    }

    /// Total surface area in cm^2 (assuming mm coordinates).
    pub fn surface_area_cm2(&self) -> f64 {
        self.surface_area() / 100.0
    }

    /// Quantize vertex positions (0.0001 unit grid) so triangle soups (e.g. STL)
    /// and indexed meshes share identical edge topology checks.
    fn welded_vertex_ids(&self) -> Vec<u32> {
        let mut map: HashMap<(i64, i64, i64), u32> = HashMap::with_capacity(self.vertices.len());
        let mut ids = Vec::with_capacity(self.vertices.len());
        let mut next = 0u32;
        for v in &self.vertices {
            let key = (
                (v.x * 1e4).round() as i64,
                (v.y * 1e4).round() as i64,
                (v.z * 1e4).round() as i64,
            );
            let id = *map.entry(key).or_insert_with(|| {
                let id = next;
                next += 1;
                id
            });
            ids.push(id);
        }
        ids
    }

    /// Check edge manifoldness and watertightness (every undirected edge shared by
    /// exactly 2 triangles).
    pub fn check_topology(&self) -> TopologyCheck {
        if self.indices.is_empty() {
            return TopologyCheck::default();
        }
        let welded = self.welded_vertex_ids();
        let mut edge_counts: HashMap<(u32, u32), u32> = HashMap::with_capacity(self.indices.len() * 2);
        for &tri in &self.indices {
            let (Some(&a), Some(&b), Some(&c)) = (
                welded.get(tri[0] as usize),
                welded.get(tri[1] as usize),
                welded.get(tri[2] as usize),
            ) else {
                continue;
            };
            for (u, v) in [(a, b), (b, c), (c, a)] {
                if u == v {
                    continue;
                }
                let key = if u < v { (u, v) } else { (v, u) };
                *edge_counts.entry(key).or_insert(0) += 1;
            }
        }
        let mut boundary_edges = 0usize;
        let mut non_manifold_edges = 0usize;
        for &count in edge_counts.values() {
            if count == 1 {
                boundary_edges += 1;
            } else if count > 2 {
                non_manifold_edges += 1;
            }
        }
        let manifold = non_manifold_edges == 0 && !edge_counts.is_empty();
        let watertight = manifold && boundary_edges == 0;
        TopologyCheck { watertight, manifold, boundary_edges, non_manifold_edges }
    }

    /// Percentage (0..=100) of mesh surface area exceeding `threshold_deg` overhang from
    /// vertical (Z-up convention). Faces resting directly on the build plate (`z <= min_z + 1e-3`)
    /// are excluded because the build plate supports them.
    pub fn overhang_pct(&self, threshold_deg: f64) -> f64 {
        let bbox = self.bbox();
        if !bbox.is_valid() || self.indices.is_empty() {
            return 0.0;
        }
        let sin_thresh = threshold_deg.clamp(0.0, 90.0).to_radians().sin();
        let plate_z = bbox.min.z + 1e-3;
        let mut total_area = 0.0;
        let mut overhang_area = 0.0;
        for &tri in &self.indices {
            let Some((a, b, c)) = self.tri_verts(tri) else { continue };
            let cross = (b - a).cross(c - a);
            let len = cross.length();
            if len <= 1e-12 {
                continue;
            }
            let area = 0.5 * len;
            total_area += area;
            let on_plate = a.z <= plate_z && b.z <= plate_z && c.z <= plate_z;
            if on_plate {
                continue;
            }
            let nz = cross.z / len;
            if nz < -sin_thresh {
                overhang_area += area;
            }
        }
        if total_area > 0.0 {
            (overhang_area / total_area) * 100.0
        } else {
            0.0
        }
    }

    /// Percentage of surface area with overhang angle greater than 45 degrees.
    pub fn overhang_pct_45(&self) -> f64 {
        self.overhang_pct(45.0)
    }

    /// Extract sharp crease, boundary, and non-manifold feature edges for CAD rendering.
    pub fn feature_edges(&self, crease_angle_deg: f64) -> Vec<(Vec3, Vec3)> {
        if self.indices.is_empty() {
            return Vec::new();
        }
        let cos_thresh = crease_angle_deg.clamp(0.0, 180.0).to_radians().cos();
        let welded = self.welded_vertex_ids();
        struct EdgeInfo {
            p0: Vec3,
            p1: Vec3,
            normals: Vec<Vec3>,
        }
        let mut edges: HashMap<(u32, u32), EdgeInfo> = HashMap::with_capacity(self.indices.len() * 2);
        for &tri in &self.indices {
            let Some((va, vb, vc)) = self.tri_verts(tri) else { continue };
            let normal = (vb - va).cross(vc - va).normalize();
            let (Some(&ia), Some(&ib), Some(&ic)) = (
                welded.get(tri[0] as usize),
                welded.get(tri[1] as usize),
                welded.get(tri[2] as usize),
            ) else {
                continue;
            };
            for ((u, pu), (v, pv)) in [((ia, va), (ib, vb)), ((ib, vb), (ic, vc)), ((ic, vc), (ia, va))] {
                if u == v {
                    continue;
                }
                let (key, p0, p1) = if u < v { ((u, v), pu, pv) } else { ((v, u), pv, pu) };
                edges
                    .entry(key)
                    .or_insert_with(|| EdgeInfo { p0, p1, normals: Vec::with_capacity(2) })
                    .normals
                    .push(normal);
            }
        }
        let mut out = Vec::new();
        for info in edges.into_values() {
            let is_feature = match info.normals.as_slice() {
                [_] => true,
                [n0, n1] => n0.dot(*n1) < cos_thresh,
                _ => true,
            };
            if is_feature {
                out.push((info.p0, info.p1));
            }
        }
        out
    }
}

/// Standard engineering projection views (Z-up right-handed CAD convention).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Isometric,
    Front,
    Top,
    Right,
}

impl ViewKind {
    pub fn title(self) -> &'static str {
        match self {
            ViewKind::Isometric => "ISOMETRIC",
            ViewKind::Front => "FRONT",
            ViewKind::Top => "TOP",
            ViewKind::Right => "RIGHT",
        }
    }

    /// Orthonormal right-handed basis `(right, up, view_dir)` where `view_dir` points
    /// from the model toward the camera (`right x up == view_dir`).
    pub fn basis(self) -> (Vec3, Vec3, Vec3) {
        match self {
            ViewKind::Front => (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0), Vec3::new(0.0, -1.0, 0.0)),
            ViewKind::Top => (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)),
            ViewKind::Right => (Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0), Vec3::new(1.0, 0.0, 0.0)),
            ViewKind::Isometric => {
                let view_dir = Vec3::new(1.0, -1.0, 1.0).normalize();
                let right = Vec3::new(1.0, 1.0, 0.0).normalize();
                let up = view_dir.cross(right).normalize();
                (right, up, view_dir)
            }
        }
    }
}

/// Orthographic / isometric camera projection fitted to a 2D viewport rectangle.
#[derive(Debug, Clone, Copy)]
pub struct Projection {
    pub view: ViewKind,
    pub right: Vec3,
    pub up: Vec3,
    pub view_dir: Vec3,
    pub center: Vec3,
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

impl Projection {
    /// Fit `bbox` into `viewport = (x, y, width, height)` with `margin_px` padding.
    pub fn fit(bbox: BBox3, view: ViewKind, viewport: (f32, f32, f32, f32), margin_px: f32) -> Self {
        let (right, up, view_dir) = view.basis();
        let center = bbox.center();
        let (vx, vy, vw, vh) = (viewport.0 as f64, viewport.1 as f64, viewport.2 as f64, viewport.3 as f64);
        let pad = (margin_px as f64).min(vw * 0.25).min(vh * 0.25);
        let avail_w = (vw - 2.0 * pad).max(1.0);
        let avail_h = (vh - 2.0 * pad).max(1.0);

        let mut min_u = f64::INFINITY;
        let mut max_u = f64::NEG_INFINITY;
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        if bbox.is_valid() {
            for corner in bbox.corners() {
                let rel = corner - center;
                let u = rel.dot(right);
                let v = rel.dot(up);
                min_u = min_u.min(u);
                max_u = max_u.max(u);
                min_v = min_v.min(v);
                max_v = max_v.max(v);
            }
        } else {
            min_u = -1.0;
            max_u = 1.0;
            min_v = -1.0;
            max_v = 1.0;
        }
        let span_u = (max_u - min_u).max(1e-6);
        let span_v = (max_v - min_v).max(1e-6);
        let scale = (avail_w / span_u).min(avail_h / span_v);
        let mid_u = 0.5 * (min_u + max_u);
        let mid_v = 0.5 * (min_v + max_v);
        let offset_x = vx + 0.5 * vw - scale * mid_u;
        let offset_y = vy + 0.5 * vh + scale * mid_v;
        Self { view, right, up, view_dir, center, scale, offset_x, offset_y }
    }

    /// Project a 3D point into `(screen_x, screen_y, depth)` where larger `depth` is closer to camera.
    #[inline]
    pub fn project(&self, p: Vec3) -> (f32, f32, f32) {
        let rel = p - self.center;
        let u = rel.dot(self.right);
        let v = rel.dot(self.up);
        let d = rel.dot(self.view_dir);
        let sx = (self.offset_x + self.scale * u) as f32;
        let sy = (self.offset_y - self.scale * v) as f32;
        (sx, sy, d as f32)
    }
}

/// Shading and edge styling options for 3D raster and SVG rendering.
#[derive(Debug, Clone, Copy)]
pub struct ShadeStyle {
    pub base_color: (u8, u8, u8),
    pub edge_color: (u8, u8, u8),
    pub bg_color: (u8, u8, u8),
    pub crease_angle_deg: f64,
    pub draw_edges: bool,
    pub edge_width: f32,
}

impl Default for ShadeStyle {
    fn default() -> Self {
        Self {
            base_color: (152, 180, 208),
            edge_color: (30, 41, 59),
            bg_color: (255, 255, 255),
            crease_angle_deg: 28.0,
            draw_edges: true,
            edge_width: 1.0,
        }
    }
}

fn shade_face(normal: Vec3, proj: &Projection, base: (u8, u8, u8)) -> (u8, u8, u8) {
    let mut nx = normal.dot(proj.right);
    let mut ny = normal.dot(proj.up);
    let mut nz = normal.dot(proj.view_dir);
    if nz < 0.0 {
        nx = -nx;
        ny = -ny;
        nz = -nz;
    }
    let n_cam = Vec3::new(nx, ny, nz).normalize();
    let key = Vec3::new(0.45, 0.55, 0.70).normalize();
    let fill = Vec3::new(-0.55, -0.25, 0.45).normalize();
    let view = Vec3::new(0.0, 0.0, 1.0);
    let half = (key + view).normalize();

    let diff_key = n_cam.dot(key).max(0.0);
    let diff_fill = n_cam.dot(fill).max(0.0);
    let spec = n_cam.dot(half).max(0.0).powi(16);
    let lit = (0.30 + 0.54 * diff_key + 0.16 * diff_fill).clamp(0.0, 1.15);

    let r = (base.0 as f64 * lit + 36.0 * spec).round().clamp(0.0, 255.0) as u8;
    let g = (base.1 as f64 * lit + 36.0 * spec).round().clamp(0.0, 255.0) as u8;
    let b = (base.2 as f64 * lit + 36.0 * spec).round().clamp(0.0, 255.0) as u8;
    (r, g, b)
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[inline]
fn premul_rgb(c: (u8, u8, u8)) -> PremultipliedColorU8 {
    PremultipliedColorU8::from_rgba(c.0, c.1, c.2, 255)
        .unwrap_or_else(|| PremultipliedColorU8::from_rgba(0, 0, 0, 255).unwrap())
}

/// Z-buffered shaded triangle + feature-edge rasterizer directly into `pixmap`.
/// `zbuf` must have length `pixmap.width() * pixmap.height()`, initialized to `f32::NEG_INFINITY`.
/// `viewport = (vx, vy, vw, vh)` clips writes to that pixel rectangle.
pub fn rasterize_mesh_into(
    pixmap: &mut Pixmap,
    zbuf: &mut [f32],
    mesh: &TriMesh,
    proj: &Projection,
    viewport: (u32, u32, u32, u32),
    style: &ShadeStyle,
) {
    let pw = pixmap.width();
    let ph = pixmap.height();
    let (vx, vy, vw, vh) = viewport;
    let x_min_clip = vx.min(pw) as i32;
    let y_min_clip = vy.min(ph) as i32;
    let x_max_clip = vx.saturating_add(vw).min(pw) as i32;
    let y_max_clip = vy.saturating_add(vh).min(ph) as i32;
    if x_max_clip <= x_min_clip || y_max_clip <= y_min_clip {
        return;
    }

    let pixels = pixmap.pixels_mut();
    for &tri in &mesh.indices {
        let Some((va, vb, vc)) = mesh.tri_verts(tri) else { continue };
        let normal = (vb - va).cross(vc - va).normalize();
        if normal.length_sq() < 1e-12 {
            continue;
        }
        let (ax, ay, az) = proj.project(va);
        let (bx, by, bz) = proj.project(vb);
        let (cx, cy, cz) = proj.project(vc);

        let area = edge_fn(ax, ay, bx, by, cx, cy);
        if area.abs() < 1e-4 {
            continue;
        }
        let inv_area = 1.0 / area;

        let min_x = ax.min(bx).min(cx).floor().max(x_min_clip as f32) as i32;
        let max_x = ax.max(bx).max(cx).ceil().min((x_max_clip - 1) as f32) as i32;
        let min_y = ay.min(by).min(cy).floor().max(y_min_clip as f32) as i32;
        let max_y = ay.max(by).max(cy).ceil().min((y_max_clip - 1) as f32) as i32;
        if min_x > max_x || min_y > max_y {
            continue;
        }

        let shaded = premul_rgb(shade_face(normal, proj, style.base_color));
        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let row_off = (y as usize) * (pw as usize);
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let w0 = edge_fn(bx, by, cx, cy, px, py) * inv_area;
                let w1 = edge_fn(cx, cy, ax, ay, px, py) * inv_area;
                let w2 = edge_fn(ax, ay, bx, by, px, py) * inv_area;
                if w0 >= -1e-5 && w1 >= -1e-5 && w2 >= -1e-5 {
                    let z = w0 * az + w1 * bz + w2 * cz;
                    let idx = row_off + (x as usize);
                    if z > zbuf[idx] {
                        zbuf[idx] = z;
                        pixels[idx] = shaded;
                    }
                }
            }
        }
    }

    if style.draw_edges {
        let diag = mesh.bbox().diagonal().max(1e-3) as f32;
        let bias = diag * 0.004;
        let edges = mesh.feature_edges(style.crease_angle_deg);
        let edge_px = premul_rgb(style.edge_color);
        let thick = style.edge_width > 1.25;
        for (p0, p1) in edges {
            let a = proj.project(p0);
            let b = proj.project(p1);
            draw_z_segment(
                pixels,
                zbuf,
                pw,
                (x_min_clip, y_min_clip, x_max_clip, y_max_clip),
                a,
                b,
                bias,
                edge_px,
                thick,
            );
        }
    }
}

/// Colored 3D polyline `(points, rgb, stroke_width)`.
pub type ColoredPolyline3d = (Vec<Vec3>, (u8, u8, u8), f32);

/// Rasterize colored 3D polylines with depth testing (useful for wireframes and G-code toolpaths).
pub fn rasterize_polylines_3d(
    pixmap: &mut Pixmap,
    zbuf: &mut [f32],
    polylines: &[ColoredPolyline3d],
    proj: &Projection,
    viewport: (u32, u32, u32, u32),
    depth_bias: f32,
) {
    let pw = pixmap.width();
    let ph = pixmap.height();
    let (vx, vy, vw, vh) = viewport;
    let clip = (
        vx.min(pw) as i32,
        vy.min(ph) as i32,
        vx.saturating_add(vw).min(pw) as i32,
        vy.saturating_add(vh).min(ph) as i32,
    );
    let pixels = pixmap.pixels_mut();
    for (pts, color, width) in polylines {
        if pts.len() < 2 {
            continue;
        }
        let col = premul_rgb(*color);
        let thick = *width > 1.25;
        let mut prev = proj.project(pts[0]);
        for &p in &pts[1..] {
            let cur = proj.project(p);
            draw_z_segment(pixels, zbuf, pw, clip, prev, cur, depth_bias, col, thick);
            prev = cur;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_z_segment(
    pixels: &mut [PremultipliedColorU8],
    zbuf: &mut [f32],
    pw: u32,
    clip: (i32, i32, i32, i32),
    a: (f32, f32, f32),
    b: (f32, f32, f32),
    bias: f32,
    color: PremultipliedColorU8,
    thick: bool,
) {
    let (x0, y0, z0) = a;
    let (x1, y1, z1) = b;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil() as usize;
    let (min_x, min_y, max_x, max_y) = clip;
    let offsets: &[(i32, i32)] = if thick {
        &[(0, 0), (1, 0), (0, 1)]
    } else {
        &[(0, 0)]
    };
    let n = steps.max(1);
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let sx = (x0 + dx * t).round() as i32;
        let sy = (y0 + dy * t).round() as i32;
        let sz = z0 + (z1 - z0) * t + bias;
        for &(ox, oy) in offsets {
            let px = sx + ox;
            let py = sy + oy;
            if px >= min_x && px < max_x && py >= min_y && py < max_y {
                let idx = (py as usize) * (pw as usize) + (px as usize);
                if sz >= zbuf[idx] {
                    zbuf[idx] = sz;
                    pixels[idx] = color;
                }
            }
        }
    }
}

/// Convenience wrapper: allocate a fresh `Pixmap`, fit `mesh` to `view`, and rasterize it.
pub fn rasterize_mesh(
    mesh: &TriMesh,
    view: ViewKind,
    width: u32,
    height: u32,
    margin_px: f32,
    style: &ShadeStyle,
) -> Result<Pixmap, String> {
    let mut pixmap = Pixmap::new(width, height).ok_or("failed to allocate 3D pixmap")?;
    pixmap.fill(Color::from_rgba8(style.bg_color.0, style.bg_color.1, style.bg_color.2, 255));
    let mut zbuf = vec![f32::NEG_INFINITY; (width as usize) * (height as usize)];
    let proj = Projection::fit(mesh.bbox(), view, (0.0, 0.0, width as f32, height as f32), margin_px);
    rasterize_mesh_into(&mut pixmap, &mut zbuf, mesh, &proj, (0, 0, width, height), style);
    Ok(pixmap)
}

/// Append a painter-sorted shaded triangle mesh + feature edges into an open `<svg>` string.
pub fn append_mesh_svg(
    svg: &mut String,
    mesh: &TriMesh,
    proj: &Projection,
    clip_rect: Option<(usize, f32, f32, f32, f32)>,
    style: &ShadeStyle,
) {
    if let Some((id, x, y, w, h)) = clip_rect {
        let _ = write!(
            svg,
            r#"<clipPath id="vclip{id}"><rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}"/></clipPath><g clip-path="url(#vclip{id})">"#
        );
    } else {
        svg.push_str("<g>");
    }

    struct ProjectedTri {
        avg_z: f32,
        pts: [(f32, f32); 3],
        color: (u8, u8, u8),
    }

    let mut tris: Vec<ProjectedTri> = Vec::with_capacity(mesh.indices.len());
    for &tri in &mesh.indices {
        let Some((va, vb, vc)) = mesh.tri_verts(tri) else { continue };
        let normal = (vb - va).cross(vc - va).normalize();
        if normal.length_sq() < 1e-12 {
            continue;
        }
        let pa = proj.project(va);
        let pb = proj.project(vb);
        let pc = proj.project(vc);
        let avg_z = (pa.2 + pb.2 + pc.2) / 3.0;
        let color = shade_face(normal, proj, style.base_color);
        tris.push(ProjectedTri {
            avg_z,
            pts: [(pa.0, pa.1), (pb.0, pb.1), (pc.0, pc.1)],
            color,
        });
    }
    tris.sort_by(|a, b| a.avg_z.total_cmp(&b.avg_z));

    for ProjectedTri { pts, color: (r, g, b), .. } in &tris {
        let _ = write!(
            svg,
            r##"<polygon points="{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}" fill="#{r:02x}{g:02x}{b:02x}" stroke="#{r:02x}{g:02x}{b:02x}" stroke-width="0.35"/>"##,
            pts[0].0, pts[0].1, pts[1].0, pts[1].1, pts[2].0, pts[2].1
        );
    }

    if style.draw_edges {
        let (er, eg, eb) = style.edge_color;
        let edges = mesh.feature_edges(style.crease_angle_deg);
        if !edges.is_empty() {
            let _ = write!(
                svg,
                r##"<path fill="none" stroke="#{er:02x}{eg:02x}{eb:02x}" stroke-width="{:.2}" stroke-linecap="round" d=""##,
                style.edge_width
            );
            for (p0, p1) in edges {
                let a = proj.project(p0);
                let b = proj.project(p1);
                let _ = write!(svg, "M{:.1} {:.1}L{:.1} {:.1}", a.0, a.1, b.0, b.1);
            }
            svg.push_str(r#""/>"#);
        }
    }
    svg.push_str("</g>");
}

/// Export a single-view vector SVG document for `mesh`.
pub fn export_mesh_svg(
    mesh: &TriMesh,
    proj: &Projection,
    width: u32,
    height: u32,
    style: &ShadeStyle,
) -> String {
    let bg = format!("#{:02x}{:02x}{:02x}", style.bg_color.0, style.bg_color.1, style.bg_color.2);
    let mut svg = crate::svg::start(width, height, &bg);
    append_mesh_svg(&mut svg, mesh, proj, None, style);
    svg.push_str("</svg>");
    svg
}

/// Export colored 3D polylines as a vector SVG document.
pub fn export_polylines_svg(
    polylines: &[ColoredPolyline3d],
    proj: &Projection,
    width: u32,
    height: u32,
    bg_hex: &str,
) -> String {
    let mut svg = crate::svg::start(width, height, bg_hex);
    for (pts, (r, g, b), stroke_w) in polylines {
        if pts.len() < 2 {
            continue;
        }
        let _ = write!(
            svg,
            r##"<polyline fill="none" stroke="#{r:02x}{g:02x}{b:02x}" stroke-width="{stroke_w:.2}" stroke-linecap="round" stroke-linejoin="round" points=""##
        );
        for (i, &p) in pts.iter().enumerate() {
            let (sx, sy, _) = proj.project(p);
            if i > 0 {
                svg.push(' ');
            }
            let _ = write!(svg, "{sx:.1},{sy:.1}");
        }
        svg.push_str(r#""/>"#);
    }
    svg.push_str("</svg>");
    svg
}

/// Draw a 2D line segment onto a `Pixmap`.
pub fn draw_line_2d(
    pixmap: &mut Pixmap,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: (u8, u8, u8),
    width: f32,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.0, color.1, color.2, 255);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Draw a filled rectangle onto a `Pixmap`.
pub fn draw_rect_fill(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: (u8, u8, u8),
) {
    let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) else { return };
    let path = PathBuilder::from_rect(rect);
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.0, color.1, color.2, 255);
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

/// Draw a stroked rectangle border onto a `Pixmap`.
pub fn draw_rect_stroke(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: (u8, u8, u8),
    width: f32,
) {
    let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) else { return };
    let path = PathBuilder::from_rect(rect);
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.0, color.1, color.2, 255);
    let stroke = Stroke { width, ..Default::default() };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Draw text onto `pixmap` at baseline-left `(x, y)` using `font` (when present) and return
/// the corresponding pixel-space `RenderedLabel` for the lossless text layer.
#[allow(clippy::too_many_arguments)]
pub fn draw_label(
    pixmap: &mut Pixmap,
    font: Option<&FontVec>,
    text: &str,
    x: f32,
    y: f32,
    size_px: f32,
    color: (u8, u8, u8),
    layer: &str,
) -> RenderedLabel {
    if let Some(font) = font {
        let aff = Aff { a: 1.0, b: 0.0, c: 0.0, d: -1.0, e: x as f64, f: y as f64 };
        let contours = text_contours(font, text, size_px as f64, P::new(0.0, 0.0), 0.0, &aff);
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
            paint.set_color_rgba8(color.0, color.1, color.2, 255);
            paint.anti_alias = true;
            pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
    RenderedLabel {
        text: text.to_string(),
        x,
        y,
        w: text.chars().count() as f32 * size_px * 0.55,
        h: size_px,
        rot: 0.0,
        color: format!("#{:02x}{:02x}{:02x}", color.0, color.1, color.2),
        layer: layer.to_string(),
    }
}

/// Render an engineering header bar and bounding-box dimension block onto `pixmap`,
/// returning all emitted `RenderedLabel`s (index 0 is always the primary title label).
pub fn layout_title_and_dimensions(
    pixmap: &mut Pixmap,
    font: Option<&FontVec>,
    title: &str,
    subtitle: &str,
    bbox: &BBox3,
    extra_notes: &[String],
) -> Vec<RenderedLabel> {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let border = 14.0_f32;
    let header_h = (h * 0.068).clamp(44.0, 74.0);
    let title_sz = (header_h * 0.40).clamp(15.0, 28.0);
    let sub_sz = (header_h * 0.25).clamp(11.0, 18.0);

    draw_rect_fill(pixmap, border, border, w - 2.0 * border, header_h, (245, 247, 250));
    draw_rect_stroke(pixmap, border, border, w - 2.0 * border, h - 2.0 * border, (71, 85, 105), 1.5);
    draw_line_2d(
        pixmap,
        border,
        border + header_h,
        w - border,
        border + header_h,
        (148, 163, 184),
        1.2,
    );

    let mut labels = Vec::new();
    labels.push(draw_label(
        pixmap,
        font,
        title,
        border + 14.0,
        border + title_sz + 8.0,
        title_sz,
        (15, 23, 42),
        "TITLE",
    ));
    if !subtitle.is_empty() {
        labels.push(draw_label(
            pixmap,
            font,
            subtitle,
            border + 14.0,
            border + header_h - 9.0,
            sub_sz,
            (71, 85, 105),
            "SUBTITLE",
        ));
    }

    let mut dim_lines = Vec::new();
    if bbox.is_valid() {
        let s = bbox.size();
        dim_lines.push(format!("BBox: {:.2} x {:.2} x {:.2} mm", s.x, s.y, s.z));
    }
    for n in extra_notes {
        if !n.trim().is_empty() {
            dim_lines.push(n.clone());
        }
    }

    if !dim_lines.is_empty() {
        let note_sz = (h * 0.018).clamp(11.0, 16.0);
        let line_h = note_sz * 1.45;
        let box_h = line_h * dim_lines.len() as f32 + 16.0;
        let max_chars = dim_lines.iter().map(|s| s.chars().count()).max().unwrap_or(10);
        let box_w = ((max_chars as f32) * note_sz * 0.58 + 26.0).clamp(220.0, w * 0.45);
        let bx = w - border - box_w;
        let by = h - border - box_h;
        draw_rect_fill(pixmap, bx, by, box_w, box_h, (248, 250, 252));
        draw_rect_stroke(pixmap, bx, by, box_w, box_h, (100, 116, 139), 1.0);
        for (i, line) in dim_lines.iter().enumerate() {
            let ly = by + 10.0 + note_sz + (i as f32) * line_h;
            labels.push(draw_label(
                pixmap,
                font,
                line,
                bx + 12.0,
                ly,
                note_sz,
                (30, 41, 59),
                "DIMENSIONS",
            ));
        }
    }

    labels
}

/// Render a single 3D view with engineering title/dimension annotations, write the PNG
/// (and sibling SVG when `opts.export_svg` is set), and return `(PageImage, primary_title_label)`.
#[allow(clippy::too_many_arguments)]
pub fn render_single_view_page(
    mesh: &TriMesh,
    view: ViewKind,
    page_name: &str,
    title: &str,
    subtitle: &str,
    extra_notes: &[String],
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
    style: &ShadeStyle,
) -> Result<(PageImage, RenderedLabel), String> {
    let w = (opts.target_long as u32).clamp(640, opts.max_side);
    let h = ((w as f32) * 0.72).round() as u32;
    let h = h.clamp(480, opts.max_side);

    let mut pixmap = Pixmap::new(w, h).ok_or("failed to allocate 3D view pixmap")?;
    pixmap.fill(Color::from_rgba8(style.bg_color.0, style.bg_color.1, style.bg_color.2, 255));
    let mut zbuf = vec![f32::NEG_INFINITY; (w as usize) * (h as usize)];

    let border = 14.0_f32;
    let header_h = (h as f32 * 0.068).clamp(44.0, 74.0);
    let vp_x = border as u32 + 4;
    let vp_y = (border + header_h) as u32 + 4;
    let vp_w = w.saturating_sub(vp_x * 2);
    let vp_h = h.saturating_sub(vp_y + border as u32 + 4);

    let bbox = mesh.bbox();
    let proj = Projection::fit(
        bbox,
        view,
        (vp_x as f32, vp_y as f32, vp_w as f32, vp_h as f32),
        (vp_w.min(vp_h) as f32) * 0.08,
    );
    rasterize_mesh_into(&mut pixmap, &mut zbuf, mesh, &proj, (vp_x, vp_y, vp_w, vp_h), style);

    let mut labels = layout_title_and_dimensions(&mut pixmap, font, title, subtitle, &bbox, extra_notes);
    let view_sz = (h as f32 * 0.018).clamp(11.0, 16.0);
    labels.push(draw_label(
        &mut pixmap,
        font,
        view.title(),
        vp_x as f32 + 10.0,
        vp_y as f32 + view_sz + 8.0,
        view_sz,
        (71, 85, 105),
        "VIEW",
    ));
    let primary = labels[0].clone();

    let svg = opts.export_svg.then(|| export_mesh_svg(mesh, &proj, w, h, style));
    let page = write_raster_page(
        dirs,
        stem,
        page_name,
        mesh.triangle_count(),
        mesh.triangle_count(),
        pixmap,
        labels,
        svg,
        *opts,
    )?;
    Ok((page, primary))
}

/// Render a 2x2 engineering drawing sheet (`ISOMETRIC`, `TOP`, `FRONT`, `RIGHT`) with
/// title bar, view captions, and bounding-box dimensions. Returns `(PageImage, primary_title_label)`.
#[allow(clippy::too_many_arguments)]
pub fn render_quad_view_page(
    mesh: &TriMesh,
    page_name: &str,
    title: &str,
    subtitle: &str,
    extra_notes: &[String],
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
    style: &ShadeStyle,
) -> Result<(PageImage, RenderedLabel), String> {
    let w = (opts.target_long as u32).clamp(800, opts.max_side);
    let h = ((w as f32) * 0.72).round() as u32;
    let h = h.clamp(600, opts.max_side);

    let mut pixmap = Pixmap::new(w, h).ok_or("failed to allocate quad-view pixmap")?;
    pixmap.fill(Color::from_rgba8(style.bg_color.0, style.bg_color.1, style.bg_color.2, 255));
    let mut zbuf = vec![f32::NEG_INFINITY; (w as usize) * (h as usize)];

    let border = 14.0_f32;
    let header_h = (h as f32 * 0.068).clamp(44.0, 74.0);
    let content_x = border as u32;
    let content_y = (border + header_h) as u32;
    let content_w = w.saturating_sub(2 * content_x);
    let content_h = h.saturating_sub(content_y + border as u32);
    let half_w = content_w / 2;
    let half_h = content_h / 2;

    let bbox = mesh.bbox();
    let views = [
        (ViewKind::Isometric, content_x, content_y, half_w, half_h),
        (ViewKind::Top, content_x + half_w, content_y, content_w - half_w, half_h),
        (ViewKind::Front, content_x, content_y + half_h, half_w, content_h - half_h),
        (ViewKind::Right, content_x + half_w, content_y + half_h, content_w - half_w, content_h - half_h),
    ];

    let bg_hex = format!("#{:02x}{:02x}{:02x}", style.bg_color.0, style.bg_color.1, style.bg_color.2);
    let mut svg = opts.export_svg.then(|| crate::svg::start(w, h, &bg_hex));

    let view_sz = (h as f32 * 0.017).clamp(11.0, 15.0);
    let mut view_labels = Vec::with_capacity(4);
    for (idx, &(view, vx, vy, vw, vh)) in views.iter().enumerate() {
        let pad = (vw.min(vh) as f32) * 0.10;
        let proj = Projection::fit(bbox, view, (vx as f32, vy as f32, vw as f32, vh as f32), pad);
        rasterize_mesh_into(&mut pixmap, &mut zbuf, mesh, &proj, (vx, vy, vw, vh), style);
        if let Some(ref mut s) = svg {
            append_mesh_svg(s, mesh, &proj, Some((idx, vx as f32, vy as f32, vw as f32, vh as f32)), style);
        }
        view_labels.push(draw_label(
            &mut pixmap,
            font,
            view.title(),
            vx as f32 + 12.0,
            vy as f32 + view_sz + 10.0,
            view_sz,
            (71, 85, 105),
            "VIEW",
        ));
    }

    // Subtle quadrant crosshairs.
    draw_line_2d(
        &mut pixmap,
        (content_x + half_w) as f32,
        content_y as f32,
        (content_x + half_w) as f32,
        (content_y + content_h) as f32,
        (203, 213, 225),
        1.0,
    );
    draw_line_2d(
        &mut pixmap,
        content_x as f32,
        (content_y + half_h) as f32,
        (content_x + content_w) as f32,
        (content_y + half_h) as f32,
        (203, 213, 225),
        1.0,
    );

    let mut labels = layout_title_and_dimensions(&mut pixmap, font, title, subtitle, &bbox, extra_notes);
    labels.extend(view_labels);
    let primary = labels[0].clone();

    if let Some(ref mut s) = svg {
        let _ = write!(
            s,
            r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#cbd5e1" stroke-width="1"/>"##,
            content_x + half_w,
            content_y,
            content_x + half_w,
            content_y + content_h
        );
        let _ = write!(
            s,
            r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#cbd5e1" stroke-width="1"/>"##,
            content_x,
            content_y + half_h,
            content_x + content_w,
            content_y + half_h
        );
        s.push_str("</svg>");
    }

    let page = write_raster_page(
        dirs,
        stem,
        page_name,
        mesh.triangle_count(),
        mesh.triangle_count(),
        pixmap,
        labels,
        svg,
        *opts,
    )?;
    Ok((page, primary))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build an outward-oriented axis-aligned box `[min, max]`.
    fn unit_box(x0: f64, y0: f64, z0: f64, x1: f64, y1: f64, z1: f64) -> TriMesh {
        let mut m = TriMesh::with_name("box");
        let v = [
            Vec3::new(x0, y0, z0), // 0
            Vec3::new(x1, y0, z0), // 1
            Vec3::new(x1, y1, z0), // 2
            Vec3::new(x0, y1, z0), // 3
            Vec3::new(x0, y0, z1), // 4
            Vec3::new(x1, y0, z1), // 5
            Vec3::new(x1, y1, z1), // 6
            Vec3::new(x0, y1, z1), // 7
        ];
        for p in v {
            m.push_vertex(p);
        }
        // Outward-facing CCW triangles
        let tris = [
            // bottom (-Z)
            [0, 2, 1], [0, 3, 2],
            // top (+Z)
            [4, 5, 6], [4, 6, 7],
            // front (-Y)
            [0, 1, 5], [0, 5, 4],
            // back (+Y)
            [3, 7, 6], [3, 6, 2],
            // left (-X)
            [0, 4, 7], [0, 7, 3],
            // right (+X)
            [1, 2, 6], [1, 6, 5],
        ];
        for t in tris {
            m.push_triangle(t[0], t[1], t[2]);
        }
        m
    }

    #[test]
    fn box_volume_area_bbox_and_topology() {
        let m = unit_box(0.0, 0.0, 0.0, 10.0, 20.0, 30.0);
        let bb = m.bbox();
        assert_eq!(bb.size(), Vec3::new(10.0, 20.0, 30.0));
        assert!((m.signed_volume() - 6000.0).abs() < 1e-6);
        assert!((m.volume_cm3() - 6.0).abs() < 1e-6);
        // 2*(10*20 + 20*30 + 10*30) = 2*(200+600+300) = 2200 mm^2 = 22 cm^2
        assert!((m.surface_area() - 2200.0).abs() < 1e-6);
        assert!((m.surface_area_cm2() - 22.0).abs() < 1e-6);

        let topo = m.check_topology();
        assert!(topo.watertight);
        assert!(topo.manifold);
        assert_eq!(topo.boundary_edges, 0);
        assert_eq!(topo.non_manifold_edges, 0);
        // A cube sitting on Z=0 has 0% overhang (bottom face rests on build plate).
        assert!(m.overhang_pct_45().abs() < 1e-6);
        // A box has 12 sharp 90-degree edges.
        assert_eq!(m.feature_edges(30.0).len(), 12);
    }

    #[test]
    fn open_mesh_and_floating_overhang_are_detected() {
        let mut m = unit_box(0.0, 0.0, 0.0, 10.0, 10.0, 10.0);
        // Remove one top triangle -> open boundary
        m.indices.pop();
        let topo = m.check_topology();
        assert!(!topo.watertight);
        assert!(topo.manifold);
        assert!(topo.boundary_edges > 0);

        // Add a floating horizontal downward-facing ledge at Z=5 (above build plate Z=0).
        let ledge = unit_box(0.0, 0.0, 5.0, 10.0, 10.0, 10.0);
        let mut combined = unit_box(0.0, 0.0, 0.0, 2.0, 2.0, 5.0);
        combined.merge(&ledge);
        assert!(combined.overhang_pct_45() > 5.0);
    }

    #[test]
    fn projections_are_right_handed_and_rasterize_cleanly() {
        for view in [ViewKind::Isometric, ViewKind::Front, ViewKind::Top, ViewKind::Right] {
            let (r, u, d) = view.basis();
            assert!((r.cross(u) - d).length() < 1e-9, "{view:?}");
            assert!(r.dot(u).abs() < 1e-9, "{view:?}");
        }
        let m = unit_box(0.0, 0.0, 0.0, 20.0, 15.0, 10.0);
        let style = ShadeStyle::default();
        let pix = rasterize_mesh(&m, ViewKind::Isometric, 320, 240, 20.0, &style).unwrap();
        let non_white = pix
            .pixels()
            .iter()
            .filter(|p| p.red() < 250 || p.green() < 250 || p.blue() < 250)
            .count();
        assert!(non_white > 1000, "expected shaded pixels, got {non_white}");

        let proj = Projection::fit(m.bbox(), ViewKind::Isometric, (0.0, 0.0, 320.0, 240.0), 20.0);
        let svg = export_mesh_svg(&m, &proj, 320, 240, &style);
        assert!(svg.contains("<polygon") && svg.contains("<path"));
    }

    #[test]
    fn quad_view_page_writes_png_svg_and_labels() {
        let dir = tempfile::tempdir().unwrap();
        let img_dir = dir.path().join("img");
        let labels_dir = dir.path().join("labels");
        let tiles_dir = dir.path().join("tiles");
        std::fs::create_dir_all(&img_dir).unwrap();
        std::fs::create_dir_all(&labels_dir).unwrap();
        std::fs::create_dir_all(&tiles_dir).unwrap();
        let dirs = OutDirs {
            img_dir: &img_dir,
            img_rel: "img",
            labels_dir: &labels_dir,
            tiles_dir: &tiles_dir,
            tiles_rel: "tiles",
        };
        let m = unit_box(0.0, 0.0, 0.0, 40.0, 30.0, 20.0);
        let opts = RenderOpts { target_long: 800.0, max_side: 2048, tile_px: None, export_svg: true };
        let (page, title_label) = render_quad_view_page(
            &m,
            "Engineering Views",
            "Test Bracket",
            "STL binary | 12 triangles",
            &["Volume: 24.00 cm3".into()],
            "f00-p00",
            &dirs,
            None,
            &opts,
            &ShadeStyle::default(),
        )
        .unwrap();
        assert_eq!(title_label.text, "Test Bracket");
        assert!(img_dir.join("f00-p00.png").is_file());
        assert!(img_dir.join("f00-p00.svg").is_file());
        assert!(labels_dir.join("f00-p00.json").is_file());
        assert!(page.labels.iter().any(|l| l.text.contains("40.00 x 30.00 x 20.00 mm")));
    }
}
