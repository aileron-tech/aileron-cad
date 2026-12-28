//! Exercise the public CLI and read back its solids with independent Rust readers.

use std::fs;
use std::path::Path;
use std::process::Command;

use acadrust::entities::{Arc, Circle, EntityType, Line, LwPolyline, Text};
use acadrust::tables::Layer;
use acadrust::types::{Color, Vector2, Vector3};
use acadrust::{CadDocument, DwgWriter, DxfVersion, DxfWriter};
use aileron_cad::index_to_json;

fn plate() -> CadDocument {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.header.insertion_units = 4;
    for name in ["Outline", "Bores", "Guides"] {
        let mut layer = Layer::with_color(name, Color::RED);
        layer.handle = doc.allocate_handle();
        doc.layers.add(layer).unwrap();
    }
    // Deliberately put the hole first, with unordered outer edges on a different layer.
    let mut hole = Circle::from_coords(20., 10., 0., 3.);
    hole.common.layer = "Bores".into();
    doc.add_entity(EntityType::Circle(hole)).unwrap();
    for (x, y, u, v) in [
        (40., 20., 40., 0.),
        (0., 0., 0., 20.),
        (40., 0., 0., 0.),
        (0., 20., 40., 20.),
    ] {
        let mut line = Line::from_coords(x, y, 0., u, v, 0.);
        line.common.layer = "Outline".into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let mut guide = Line::from_coords(-100., 0., 0., 100., 10., 0.);
    guide.common.layer = "Guides".into();
    doc.add_entity(EntityType::Line(guide)).unwrap();
    let mut text = Text::with_value("reference only", Vector3::ZERO);
    text.common.layer = "Outline".into();
    doc.add_entity(EntityType::Text(text)).unwrap();
    doc
}

fn cli(input: &Path, out: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aileron-cad"));
    cmd.arg(input).arg("--out").arg(out);
    cmd
}

fn check_ok(cmd: &mut Command) {
    let run = cmd.output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

const SELECTION: [&str; 5] = ["--cadquery", "--layer", "outline", "--layer", "Bores"];

/* REQ-CLI-040: DWG and DXF yield editable geometry for selected layers without rendering or Python. */
#[test]
fn export_drawing_tree_as_scripts_only() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("in");
    let out = tmp.path().join("out");
    fs::create_dir_all(input.join("more")).unwrap();
    DwgWriter::write_to_file(input.join("a.DWG"), &plate()).unwrap();
    DxfWriter::new(&plate())
        .write_to_file(input.join("more/b.dxf"))
        .unwrap();
    fs::write(input.join("drawing.svg"), "<svg/>").unwrap();
    check_ok(
        cli(&input, &out)
            .args(SELECTION)
            .env("PATH", "")
            .env("AILERON_CAD_FONT", "missing.ttf"),
    );
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    let scripts = out.join("cadquery");
    assert_eq!(fs::read_dir(&scripts).unwrap().count(), 2);
    for name in ["f00.py", "f01.py"] {
        let code = fs::read_to_string(scripts.join(name)).unwrap();
        assert_eq!(code.matches("cq.Edge.makeLine(").count(), 4);
        assert_eq!(code.matches("cq.Edge.makeCircle(").count(), 1);
        assert!(code.contains("cq.Workplane") && code.contains("HEIGHT_MM"));
        assert!(!code.contains("reference only") && !code.contains("Guides"));
    }
}

/* REQ-CLI-041: invalid requests fail without exporting a different model. */
#[test]
fn invalid_options_and_missing_layers_fail() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("plate.dxf");
    let out = tmp.path().join("out");
    DxfWriter::new(&plate()).write_to_file(&input).unwrap();
    for args in [
        vec!["--extrude", "1"],
        vec!["--layer", "Bores"],
        vec!["--cadquery", "--layer"],
        vec!["--cadquery", "--layer", "Outline", "--layer", "Misspelled"],
        vec!["--cadquery", "--extrude"],
        vec!["--cadquery", "--extrude", "NaN"],
        vec!["--cadquery", "--extrude", "inf"],
        vec!["--cadquery", "--extrude", "0"],
        vec!["--cadquery", "--extrude", "-2"],
        vec!["--cadquery", "--svg"],
    ] {
        let run = cli(&input, &out).args(&args).output().unwrap();
        let err = String::from_utf8_lossy(&run.stderr);
        assert!(
            !run.status.success() && !err.contains("panicked"),
            "{args:?}: {err}"
        );
        assert!(!out.join("cadquery/f00.py").exists());
    }
}

/* REQ-CLI-042: a missing runtime leaves the editable model and explains how to build it. */
#[test]
fn absent_python_is_an_error_only_for_extrusion() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("plate.dxf");
    DxfWriter::new(&plate()).write_to_file(&input).unwrap();
    let run = cli(&input, tmp.path())
        .args(SELECTION)
        .args(["--extrude", "5"])
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("CadQuery"));
    assert!(tmp.path().join("cadquery/f00.py").is_file());
    assert!(!tmp.path().join("cadquery/f00.step").exists());
}

/* REQ-CLI-043: native arcs, including signed closing bulges, stay circular in an editable sketch. */
#[test]
fn retain_circular_edges_and_exclude_paper_space() {
    let tmp = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut profile = LwPolyline::new();
    profile.add_point_with_bulge(Vector2::new(0., 0.), 1.);
    profile.add_point(Vector2::new(10., 0.));
    profile.add_point_with_bulge(Vector2::new(10., 10.), -1.);
    profile.close();
    doc.add_entity(EntityType::LwPolyline(profile)).unwrap();
    doc.add_entity(EntityType::Arc(Arc::from_coords(30., 0., 0., 2., 5., 1.)))
        .unwrap();
    doc.add_paper_space_entity(EntityType::Circle(Circle::from_coords(100., 100., 0., 90.)))
        .unwrap();
    let input = tmp.path().join("profile.dwg");
    DwgWriter::write_to_file(&input, &doc).unwrap();
    check_ok(cli(&input, tmp.path()).arg("--cadquery"));
    let code = fs::read_to_string(tmp.path().join("cadquery/f00.py")).unwrap();
    assert_eq!(code.matches("cq.Edge.makeThreePointArc(").count(), 3);
    assert_eq!(code.matches("cq.Edge.makeLine(").count(), 1);
    assert!(!code.contains("cq.Edge.makeCircle("));
}

/* REQ-CLI-044: one invocation produces STEP and watertight STL with a through hole. */
#[test]
#[ignore = "requires Python with CadQuery on PATH"]
fn extrude_plate_and_read_back_both_formats() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("plate.dxf");
    DxfWriter::new(&plate()).write_to_file(&input).unwrap();
    check_ok(
        cli(&input, tmp.path())
            .args(SELECTION)
            .args(["--extrude", "5"]),
    );
    let dir = tmp.path().join("cadquery");
    assert!(dir.join("f00.py").is_file());
    for name in ["f00.step", "f00.stl"] {
        let index = index_to_json(&dir.join(name)).unwrap();
        let geometry = index.geometry_3d.unwrap();
        assert!(geometry.triangle_count > 0);
        let size = geometry.bbox_mm.unwrap().size_mm;
        for (got, expected) in size.into_iter().zip([40., 20., 5.]) {
            assert!((got - expected).abs() < 1e-5, "{name}: {size:?}");
        }
        if name.ends_with("stl") {
            assert_eq!(geometry.watertight, Some(true));
            let exact = (40. * 20. - std::f64::consts::PI * 9.) * 5. / 1000.;
            assert!((geometry.volume_cm3.unwrap() - exact).abs() < 0.001);
        } else {
            assert_eq!(index.histogram.get("CYLINDRICAL_SURFACE"), Some(&1));
        }
    }
}

/* REQ-CLI-045: a dangling guide prevents extrusion instead of silently disappearing. */
#[test]
#[ignore = "requires Python with CadQuery on PATH"]
fn reject_open_profile_before_export() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("plate.dxf");
    DxfWriter::new(&plate()).write_to_file(&input).unwrap();
    let run = cli(&input, tmp.path())
        .args(["--cadquery", "--extrude", "5"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success() && err.contains("open"), "{err}");
    assert!(tmp.path().join("cadquery/f00.py").is_file());
    assert!(!tmp.path().join("cadquery/f00.step").exists());
    assert!(!tmp.path().join("cadquery/f00.stl").exists());
}

/* REQ-CLI-046: rounded coordinates at a line/arc joint make a valid semicircular solid. */
#[test]
#[ignore = "requires Python with CadQuery on PATH"]
fn join_submicron_gaps_on_dwg_curves() {
    let tmp = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.header.insertion_units = 4;
    doc.add_entity(EntityType::Arc(Arc::from_coords(
        0.,
        0.,
        0.,
        10.,
        0.,
        std::f64::consts::PI,
    )))
    .unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(
        -10.00013, 0., 0., 10.00013, 0., 0.,
    )))
    .unwrap();
    let input = tmp.path().join("rounded.dwg");
    DwgWriter::write_to_file(&input, &doc).unwrap();
    check_ok(cli(&input, tmp.path()).args(["--cadquery", "--extrude", "2"]));
    let stl = index_to_json(&tmp.path().join("cadquery/f00.stl")).unwrap();
    let volume = stl.print_3d.unwrap().volume_cm3.unwrap();
    assert!(
        (volume - std::f64::consts::PI / 10.).abs() < 0.001,
        "{volume}"
    );
}

/* REQ-CLI-047: different Z planes fail per file and the next model still exports in mm. */
#[test]
fn validate_plane_and_normalize_units_per_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.header.insertion_units = 1;
    doc.add_entity(EntityType::Circle(Circle::from_coords(0., 0., 0., 1.)))
        .unwrap();
    DxfWriter::new(&doc)
        .write_to_file(tmp.path().join("b.dxf"))
        .unwrap();
    doc.add_entity(EntityType::Circle(Circle::from_coords(0., 0., 1., 0.5)))
        .unwrap();
    DxfWriter::new(&doc)
        .write_to_file(tmp.path().join("a.dxf"))
        .unwrap();
    let run = cli(tmp.path(), tmp.path())
        .arg("--cadquery")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&run.stderr);
    assert!(
        !run.status.success() && err.contains("single plane"),
        "{err}"
    );
    assert!(!tmp.path().join("cadquery/f00.py").exists());
    let model = fs::read_to_string(tmp.path().join("cadquery/f01.py")).unwrap();
    assert!(model.contains("makeCircle(25.4, (0.0, 0.0, 0.0))"));
}
