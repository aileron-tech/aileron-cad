//! Generate editable CadQuery edges directly from native model space.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use acadrust::entities::{EntityType, PolylineFlags};
use acadrust::types::Vector3;
use acadrust::CadDocument;

use crate::{format_of, read_document, CadFormat};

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
        Circle(c) if c.normal == Vector3::UNIT_Z && c.thickness == 0.0 => {
            Ok(vec![Edge::Circle(c.center, c.radius)])
        }
        Arc(a) if a.normal == Vector3::UNIT_Z && a.thickness == 0.0 => {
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
        LwPolyline(p) if p.normal == Vector3::UNIT_Z && p.thickness == 0.0 => {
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
            if p.normal == Vector3::UNIT_Z
                && p.thickness == 0.0
                && p.flags.bits() & !planar_flags == 0 =>
        {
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
            polyline(&vertices, p.is_closed())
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

fn edge_code(edge: Edge, scale: f64, elevation: f64) -> Result<String, &'static str> {
    let point = |p: Vector3| {
        let coords = (p.x * scale, p.y * scale, p.z * scale);
        if !coords.0.is_finite() || !coords.1.is_finite() || !coords.2.is_finite() {
            return Err("non-finite coordinates");
        }
        if elevation != p.z {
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

fn script(doc: &CadDocument, options: &Options) -> Result<String, String> {
    let model = doc
        .block_records
        .get("*Model_Space")
        .ok_or("missing model space")?;
    let scale = mm_per_unit(doc.header.insertion_units)?;
    let selected: BTreeSet<_> = options.layers.iter().map(|s| s.to_lowercase()).collect();
    let mut missing = selected.clone();
    let mut code = String::new();
    let mut elevation = None;
    let mut previous_layer = None;
    for handle in &model.entity_handles {
        let entity = doc
            .get_entity(*handle)
            .ok_or("unresolved model-space entity")?;
        let layer = &entity.common().layer;
        let key = layer.to_lowercase();
        if !selected.is_empty() && !selected.contains(&key) {
            continue;
        }
        let error = |why: &str| {
            format!(
                "{} on layer {layer:?}: {why}",
                entity.as_entity().entity_type()
            )
        };
        for edge in edges(entity).map_err(error)? {
            let z = elevation.get_or_insert(match edge {
                Edge::Line(p, _) | Edge::Arc(p, _, _) | Edge::Circle(p, _) => p.z,
            });
            let call = edge_code(edge, scale, *z).map_err(error)?;
            if previous_layer != Some(layer) {
                // Escape newlines and controls even in comments. Only numbers enter expressions.
                code.push_str(&format!("        # Layer {layer:?}\n"));
                previous_layer = Some(layer);
            }
            code.push_str(&format!("        cq.Edge.{call},\n"));
            missing.remove(&key);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "no profile edges on requested layer(s) {missing:?}"
        ));
    }
    if code.is_empty() {
        return Err("no model-space profile edges".into());
    }
    let height = options
        .height_mm
        .map_or_else(|| "None".to_owned(), |h| format!("{h:?}"));
    Ok(include_str!("cadquery_model.py")
        .replace("float | None = None", &format!("float | None = {height}"))
        .replace("        # MODEL_EDGES", code.trim_end()))
}

fn export(input: &Path, path: &Path, options: &Options) -> Result<(), String> {
    let doc = read_document(input, format_of(input))?;
    if doc.header.insertion_units == 0 {
        eprintln!(
            "{}: unitless drawing, assuming 1 unit = 1 mm",
            input.display()
        );
    }
    let source = script(&doc, options)?;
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
            super::collect_drawings(input, &mut candidates);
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
        let code = script(&doc, &options).unwrap();
        assert!(code.contains("# Layer \"edge\\nraise RuntimeError()\""));
        assert!(!code.contains("\nraise RuntimeError()"));
        let mut circle = Circle::from_coords(3., 1., 0., 1.);
        circle.normal = Vector3::new(0., 1., 0.);
        doc.add_entity(EntityType::Circle(circle)).unwrap();
        assert!(script(&doc, &options).unwrap_err().contains("unsupported"));
        assert!(edge_code(Edge::Line(Vector3::ZERO, Vector3::ZERO), 1., 0.).is_err());
        assert!(edge_code(Edge::Circle(Vector3::ZERO, f64::INFINITY), 1., 0.).is_err());
        assert!(mm_per_unit(-1).is_err());
    }
}
