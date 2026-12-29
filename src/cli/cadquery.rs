//! Generate editable CadQuery edges directly from native model space.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use acadrust::entities::{EntityType, PolylineFlags};
use acadrust::types::Vector3;
use acadrust::CadDocument;

use crate::format::CadFormat;
use crate::input::{collect_drawings, format_of, read_document};

mod blocks;
mod origins;
mod solid;
mod spline;
use blocks::Placement;

pub(super) struct Options {
    pub layers: Vec<String>,
    pub height_mm: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Edge {
    Line(Vector3, Vector3),
    Arc(Vector3, Vector3, Vector3),
    Circle(Vector3, f64),
}

fn polyline(vertices: &[(Vector3, f64)], closed: bool) -> Result<Vec<Edge>, &'static str> {
    let n = vertices.len();
    if n < 2 {
        return Err("polyline needs at least two vertices");
    }
    let mut edges = Vec::with_capacity(n);
    let segments = if closed { n } else { n - 1 };
    for i in 0..segments {
        let (a, bulge) = vertices[i];
        let b = vertices[(i + 1) % n].0;
        if a == b && closed && i == n - 1 && bulge == 0.0 {
            // Some closed polylines also repeat the first vertex.
            continue;
        }
        edges.push(if bulge == 0.0 {
            Edge::Line(a, b)
        } else {
            // The signed sagitta is bulge times half the chord length.
            let mid = Vector3::new(
                (a.x + b.x + bulge * (b.y - a.y)) / 2.0,
                (a.y + b.y - bulge * (b.x - a.x)) / 2.0,
                a.z,
            );
            Edge::Arc(a, mid, b)
        });
    }
    Ok(edges)
}

fn edges(entity: &EntityType) -> Result<Vec<Edge>, &'static str> {
    use EntityType::*;
    let planar_flags = PolylineFlags::CLOSED.bits() | PolylineFlags::LINETYPE_CONTINUOUS.bits();
    match entity {
        Line(l) if l.thickness == 0.0 => Ok(vec![Edge::Line(l.start, l.end)]),
        Circle(c) if c.thickness == 0.0 => Ok(vec![Edge::Circle(c.center, c.radius)]),
        Arc(a) if a.thickness == 0.0 => {
            if a.radius <= 0.0 || a.sweep_angle() <= 0.0 || a.sweep_angle() >= std::f64::consts::TAU
            {
                return Err("invalid arc radius or sweep");
            }
            Ok(vec![Edge::Arc(
                a.start_point(),
                a.midpoint(),
                a.end_point(),
            )])
        }
        LwPolyline(p) if p.thickness == 0.0 => {
            // Some CAD exporters close a spline loop with a point marker.
            if p.is_closed && p.vertices.len() == 1 && p.vertices[0].bulge == 0. {
                return Ok(Vec::new());
            }
            let vertices: Vec<_> = p
                .vertices
                .iter()
                .map(|v| {
                    (
                        Vector3::new(v.location.x, v.location.y, p.elevation),
                        v.bulge,
                    )
                })
                .collect();
            polyline(&vertices, p.is_closed)
        }
        Polyline2D(p)
            if p.thickness == 0.0
                && p.flags.bits() & !(planar_flags | PolylineFlags::SPLINE_FIT.bits()) == 0 =>
        {
            // Legacy fitted paths store both the sampled path and its control frame.
            let fitted = p.flags.bits() & PolylineFlags::SPLINE_FIT.bits() != 0;
            let vertices: Vec<_> = p
                .vertices
                .iter()
                .filter(|v| {
                    !fitted
                        || v.flags.bits() & acadrust::entities::VertexFlags::SPLINE_VERTEX.bits()
                            != 0
                })
                .map(|v| {
                    (
                        Vector3::new(v.location.x, v.location.y, p.elevation),
                        v.bulge,
                    )
                })
                .collect();
            polyline(&vertices, p.is_closed())
        }
        Polyline3D(p) if p.flags.to_bits() & !137 == 0 => {
            let vertices: Vec<_> = p.vertices.iter().map(|v| (v.position, 0.)).collect();
            polyline(&vertices, p.is_closed())
        }
        Mesh(mesh) => {
            let pairs = mesh
                .faces
                .iter()
                .flat_map(|f| f.edges())
                .chain(mesh.edges.iter().map(|e| (e.start, e.end)));
            let indices: BTreeSet<_> = pairs.map(|(i, j)| (i.min(j), i.max(j))).collect();
            indices
                .into_iter()
                .map(|(i, j)| {
                    let vertex =
                        |k: usize| mesh.vertices.get(k).copied().ok_or("invalid mesh vertex");
                    Ok(Edge::Line(vertex(i)?, vertex(j)?))
                })
                .collect()
        }
        Text(_)
        | MText(_)
        | Dimension(_)
        | Leader(_)
        | MultiLeader(_)
        | Point(_)
        | AttributeDefinition(_)
        | AttributeEntity(_) => Ok(Vec::new()),
        _ => Err("unsupported profile geometry; select planar curves with --layer"),
    }
}

fn mm_per_unit(units: i16) -> Result<f64, String> {
    match units {
        0 | 4 => Ok(1.0),
        1 => Ok(25.4),
        2 => Ok(304.8),
        3 => Ok(1_609_344.0),
        5 => Ok(10.0),
        6 => Ok(1000.0),
        7 => Ok(1_000_000.0),
        8 => Ok(0.0000254),
        9 => Ok(0.0254),
        10 => Ok(914.4),
        11 => Ok(1e-7),
        12 => Ok(1e-6),
        13 => Ok(0.001),
        14 => Ok(100.0),
        _ => Err(format!("unsupported drawing units ($INSUNITS={units})")),
    }
}

fn edge_code(edge: Edge, scale: f64, elevation: Option<f64>) -> Result<String, &'static str> {
    let point = |p: Vector3| {
        let coords = (p.x * scale, p.y * scale, p.z * scale);
        if !coords.0.is_finite() || !coords.1.is_finite() || !coords.2.is_finite() {
            return Err("non-finite coordinates");
        }
        if elevation.is_some_and(|z| z != p.z) {
            return Err("profile must lie in a single plane parallel to XY");
        }
        Ok(coords)
    };
    match edge {
        Edge::Line(a, b) if a != b => Ok(format!("makeLine({:?}, {:?})", point(a)?, point(b)?)),
        Edge::Arc(a, m, b) if a != b && m != a && m != b => Ok(format!(
            "makeThreePointArc({:?}, {:?}, {:?})",
            point(a)?,
            point(m)?,
            point(b)?
        )),
        Edge::Circle(c, radius) if radius > 0.0 && (radius * scale).is_finite() => {
            Ok(format!("makeCircle({:?}, {:?})", radius * scale, point(c)?))
        }
        _ => Err("degenerate edge or invalid radius"),
    }
}

fn placed_curve(call: String, at: Placement, scale: f64) -> Result<String, &'static str> {
    if at == Placement::IDENTITY {
        return Ok(call);
    }
    let matrix = at.matrix(scale);
    if !matrix.iter().flatten().all(|v| v.is_finite()) {
        return Err("non-finite transform");
    }
    Ok(format!("{call}.transformGeometry(cq.Matrix({matrix:?}))"))
}

fn placed_edge(
    edge: Edge,
    at: Placement,
    scale: f64,
    elevation: &mut Option<f64>,
    extrude: bool,
) -> Result<String, &'static str> {
    let p = match edge {
        Edge::Line(p, _) | Edge::Arc(p, _, _) | Edge::Circle(p, _) => p,
    };
    let tilted = at.x.z != 0. || at.y.z != 0.;
    if extrude && tilted && !matches!(edge, Edge::Line(..)) {
        return Err("unsupported tilted profile for XY extrusion");
    }
    let z = at.point(p).z;
    if extrude && *elevation.get_or_insert(z) != z {
        return Err("profile must lie in a single plane parallel to XY");
    }
    let length = at.x.length();
    let uniform = (length - at.y.length()).abs() <= length * 1e-13
        && at.x.dot(&at.y).abs() <= length * length * 1e-13;
    let placed = match edge {
        Edge::Line(a, b) => Edge::Line(at.point(a), at.point(b)),
        Edge::Arc(a, m, b) if uniform => Edge::Arc(at.point(a), at.point(m), at.point(b)),
        Edge::Circle(c, r) if uniform && !tilted => Edge::Circle(at.point(c), r * at.x.length()),
        _ => {
            return placed_curve(
                format!("cq.Edge.{}", edge_code(edge, scale, Some(p.z))?),
                at,
                scale,
            )
        }
    };
    Ok(format!(
        "cq.Edge.{}",
        edge_code(placed, scale, extrude.then_some(z))?
    ))
}

fn calls(
    entity: &EntityType,
    at: Placement,
    scale: f64,
    elevation: &mut Option<f64>,
    extrude: bool,
    skipped: &mut BTreeMap<String, usize>,
) -> Result<Vec<String>, &'static str> {
    use EntityType::*;
    let mut local_plane = None;
    let at = match entity {
        Circle(c) => at.ocs(c.normal)?,
        Arc(a) => at.ocs(a.normal)?,
        LwPolyline(p) => at.ocs(p.normal)?,
        Polyline2D(p) => at.ocs(p.normal)?,
        _ => at,
    };
    match entity {
        EntityType::Spline(s) => Ok(vec![spline::code(
            s,
            at,
            scale,
            if extrude { elevation } else { &mut local_plane },
        )?]),
        EntityType::Ellipse(e)
            if e.normal.x == 0. && e.normal.y == 0. && e.normal.z != 0. && e.major_axis.z == 0. =>
        {
            let z = at.point(e.center).z;
            if extrude && (at.x.z != 0. || at.y.z != 0. || *elevation.get_or_insert(z) != z) {
                return Err("profile must lie in a single plane parallel to XY");
            }
            let axis = e.major_axis;
            let a = axis.x.hypot(axis.y) * scale;
            let b = a * e.minor_axis_ratio;
            let center = (e.center.x * scale, e.center.y * scale, e.center.z * scale);
            let start = e.start_parameter.to_degrees();
            let end = e.end_parameter.to_degrees();
            if a <= 0.
                || b <= 0.
                || start == end
                || ![a, b, center.0, center.1, center.2, start, end]
                    .iter()
                    .all(|v| v.is_finite())
            {
                return Err("invalid ellipse");
            }
            let dir = (axis.x, axis.y, 0.);
            let normal = e.normal.z.signum();
            let call = format!(
                "cq.Edge.makeEllipse({a:?}, {b:?}, {center:?}, dir=(0, 0, {normal:?}), xdir={dir:?}, angle1={start:?}, angle2={end:?})"
            );
            Ok(vec![placed_curve(call, at, scale)?])
        }
        _ => {
            let mut result = Vec::new();
            for edge in edges(entity)? {
                if let Edge::Line(a, b) = edge {
                    if (at.point(a) - at.point(b)).length() * scale <= 1e-7 {
                        *skipped.entry("zero-length segments".into()).or_default() += 1;
                        continue;
                    }
                }
                result.push(placed_edge(edge, at, scale, elevation, extrude)?);
            }
            Ok(result)
        }
    }
}

fn script(
    doc: &CadDocument,
    options: &Options,
    origins: &origins::Origins,
) -> Result<String, String> {
    let scale = mm_per_unit(doc.header.insertion_units)?;
    let selected: BTreeSet<_> = options.layers.iter().map(|s| s.to_lowercase()).collect();
    let mut missing = selected.clone();
    let mut visible = String::new();
    let mut hidden = String::new();
    let mut skipped = BTreeMap::new();
    let mut bodies = BTreeMap::new();
    let mut elevation = None;
    let mut previous_layer = [None, None];
    blocks::visit(doc, origins, |entity, layer, at, is_hidden| {
        let key = layer.to_lowercase();
        if !selected.is_empty() && !selected.contains(&key) {
            return Ok(());
        }
        let error = |why: &str| {
            format!(
                "{} on layer {layer:?}: {why}",
                entity.as_entity().entity_type()
            )
        };
        let active = !is_hidden || !selected.is_empty();
        let extrude = options.height_mm.is_some() && active;
        let generated = match entity {
            EntityType::Solid3D(s) if !extrude && !s.acis_data.sab_data.is_empty() => {
                let handle = s.common.handle.value();
                bodies.entry(handle).or_insert_with(|| {
                    use std::fmt::Write;
                    let mut hex = String::new();
                    for byte in &s.acis_data.sab_data {
                        write!(hex, "{byte:02x}").expect("write string");
                    }
                    format!("    {handle}: bytes.fromhex('{hex}'),\n")
                });
                let matrix = at.matrix(1.).map(|row| row.map(|v| v * scale));
                Ok(vec![format!("*solid_edges({handle}, {matrix:?})")])
            }
            _ => calls(entity, at, scale, &mut elevation, extrude, &mut skipped),
        };
        let calls = match generated {
            Ok(c) => c,
            Err(reason) if !extrude && reason.starts_with("unsupported profile") => {
                *skipped
                    .entry(entity.as_entity().entity_type().to_string())
                    .or_default() += 1;
                return Ok(());
            }
            Err(reason) => return Err(error(reason)),
        };
        let code = if is_hidden { &mut hidden } else { &mut visible };
        let previous = &mut previous_layer[usize::from(is_hidden)];
        for call in calls {
            if *previous != Some(layer) {
                // Escape newlines and controls even in comments. Only numbers enter expressions.
                code.push_str(&format!("        # Layer {layer:?}\n"));
                *previous = Some(layer);
            }
            code.push_str(&format!("        {call},\n"));
            missing.remove(&key);
        }
        Ok(())
    })?;
    if !skipped.is_empty() {
        eprintln!("Skipped: {skipped:?}");
    }
    if !missing.is_empty() {
        return Err(format!(
            "no profile edges on requested layer(s) {missing:?}"
        ));
    }
    if visible.is_empty()
        && (hidden.is_empty() || (options.height_mm.is_some() && selected.is_empty()))
    {
        return Err("no model-space profile edges".into());
    }
    let height = options
        .height_mm
        .map_or_else(|| "None".to_owned(), |h| format!("{h:?}"));
    Ok(include_str!("cadquery_model.py")
        .replace("float | None = None", &format!("float | None = {height}"))
        .replace(
            "INCLUDE_HIDDEN = False",
            if selected.is_empty() {
                "INCLUDE_HIDDEN = False"
            } else {
                "INCLUDE_HIDDEN = True"
            },
        )
        .replace("    # SAB_DATA", &bodies.into_values().collect::<String>())
        .replace("    # HIDDEN_EDGES", hidden.trim_end())
        .replace("    # MODEL_EDGES", visible.trim_end()))
}

fn export(input: &Path, path: &Path, options: &Options) -> Result<(), String> {
    let format = format_of(input);
    let mut doc = read_document(input, format)?;
    if doc.header.insertion_units == 0 {
        eprintln!(
            "{}: unitless drawing, assuming 1 unit = 1 mm",
            input.display()
        );
    }
    let origins = origins::read(input, format, &mut doc)?;
    let source = script(&doc, options, &origins)?;
    fs::write(path, source).map_err(|e| format!("write {}: {e}", path.display()))?;
    eprintln!("{} -> {}", input.display(), path.display());
    if options.height_mm.is_some() {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let status = Command::new(python)
            .arg("-I")
            .arg("--")
            .arg(path)
            .status()
            .map_err(|e| format!("cannot start {python} with CadQuery: {e}"))?;
        if !status.success() {
            return Err(format!(
                "CadQuery failed ({status}). Editable script: {}",
                path.display()
            ));
        }
        for ext in ["step", "stl"] {
            let output = path.with_extension(ext);
            if !output.is_file() {
                return Err(format!("CadQuery did not produce {}", output.display()));
            }
            eprintln!("  -> {}", output.display());
        }
    }
    Ok(())
}

pub(super) fn run(inputs: &[PathBuf], out: &Path, options: &Options) -> Result<(), String> {
    let mut files = Vec::new();
    for input in inputs {
        if input.is_dir() {
            let mut candidates = Vec::new();
            collect_drawings(input, &mut candidates);
            files.extend(
                candidates
                    .into_iter()
                    .filter(|p| matches!(format_of(p), CadFormat::Dwg | CadFormat::Dxf)),
            );
        } else {
            files.push(input.clone());
        }
    }
    if files.is_empty() {
        return Err("no DWG or DXF files found".into());
    }
    let dir = out.join("cadquery");
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let mut failed = 0;
    for (i, input) in files.iter().enumerate() {
        let path = dir.join(format!("f{i:02}.py"));
        if let Err(e) = export(input, &path, options) {
            eprintln!("{}: {e}", input.display());
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!(
            "{failed} of {} CadQuery exports failed",
            files.len()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Line, Polyline2D, Vertex2D};
    use acadrust::DxfVersion;

    /* REQ-CLI-048: reversing a chord and negating its bulge preserves the circular midpoint. */
    #[test]
    fn signed_bulges_preserve_the_arc_when_reversed() {
        let a = Vector3::new(0., 0., 3.);
        let b = Vector3::new(4., 0., 3.);
        for bulge in [-2., -1., -0.5, 0.5, 1., 2.] {
            let mid = Vector3::new(2., -2. * bulge, 3.);
            let mut curve = Polyline2D::new();
            curve.elevation = 3.;
            curve.add_vertex(Vertex2D::new(a).with_bulge(bulge));
            curve.add_vertex(Vertex2D::new(b).with_bulge(-bulge));
            curve.close();
            assert_eq!(
                edges(&EntityType::Polyline2D(curve)),
                Ok(vec![Edge::Arc(a, mid, b), Edge::Arc(b, mid, a)])
            );
            assert_eq!(
                polyline(&[(b, -bulge), (a, 0.)], false),
                Ok(vec![Edge::Arc(b, mid, a)])
            );
        }
    }

    /* REQ-CLI-049: an unsafe layer name stays in one comment and unusable edges stop the export. */
    #[test]
    fn keep_layer_text_out_of_expressions_and_reject_invalid_geometry() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let mut line = Line::from_coords(0., 0., 0., 1., 0., 0.);
        line.common.layer = "edge\nraise RuntimeError()".into();
        doc.add_entity(EntityType::Line(line)).unwrap();
        let options = Options {
            layers: vec![],
            height_mm: None,
        };
        let origins = origins::Origins::new();
        let code = script(&doc, &options, &origins).unwrap();
        assert!(code.contains("# Layer \"edge\\nraise RuntimeError()\""));
        assert!(!code.contains("\nraise RuntimeError()"));
        let mut circle = Circle::from_coords(3., 1., 0., 1.);
        circle.normal = Vector3::new(0., 1., 0.);
        doc.add_entity(EntityType::Circle(circle)).unwrap();
        assert!(script(&doc, &options, &origins).is_ok());
        let options = Options {
            height_mm: Some(5.),
            ..options
        };
        assert!(script(&doc, &options, &origins)
            .unwrap_err()
            .contains("unsupported"));
        assert!(edge_code(Edge::Line(Vector3::ZERO, Vector3::ZERO), 1., Some(0.)).is_err());
        assert!(edge_code(Edge::Circle(Vector3::ZERO, f64::INFINITY), 1., Some(0.)).is_err());
        assert!(mm_per_unit(-1).is_err());
    }
    /* REQ-CLI-060: legacy fitted vertices exclude the separate control frame. */
    #[test]
    fn use_fitted_path_without_control_polygon() {
        use acadrust::entities::VertexFlags;
        let mut path = Polyline2D::new();
        path.flags = PolylineFlags::SPLINE_FIT;
        for (x, flags) in [
            (0., VertexFlags::SPLINE_VERTEX),
            (9., VertexFlags::SPLINE_CONTROL),
            (2., VertexFlags::SPLINE_VERTEX),
        ] {
            let mut vertex = Vertex2D::new(Vector3::new(x, 0., 0.));
            vertex.flags = flags;
            path.add_vertex(vertex);
        }
        assert_eq!(
            edges(&EntityType::Polyline2D(path)),
            Ok(vec![Edge::Line(Vector3::ZERO, Vector3::new(2., 0., 0.))])
        );
    }
}
