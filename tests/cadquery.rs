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
        .args(["--cadquery", "--extrude", "5"])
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

fn drawing(path: &Path, blocks: &str, entities: &str) {
    let data = format!(
        "0 SECTION 2 BLOCKS {blocks} 0 ENDSEC 0 SECTION 2 ENTITIES {entities} 0 ENDSEC 0 EOF"
    );
    fs::write(path, data.replace(' ', "\n") + "\n").unwrap();
}

/* REQ-CLI-050: nested arrays use the base point, unscaled spacing and effective layer. */
#[test]
fn nested_insert_preserves_placement_and_layers() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("array.dxf");
    drawing(&path,
        "0 BLOCK 2 B 10 1 20 2 0 LINE 8 0 10 1 20 2 11 3 21 3 0 CIRCLE 8 Drill 10 1 20 2 40 1 0 ENDBLK \
         0 BLOCK 2 A 10 0 20 0 0 INSERT 8 0 2 B 10 3 20 4 41 -2 70 2 44 10 0 ENDBLK",
        "0 INSERT 8 Cut 2 A 10 20 20 10 50 90");
    check_ok(
        cli(&path, tmp.path())
            .args(["--cadquery", "--layer", "cut"])
            .env("PATH", ""),
    );
    let code = fs::read_to_string(tmp.path().join("cadquery/f00.py")).unwrap();
    assert!(
        code.contains("makeLine((16.0, 13.0, 0.0), (15.0, 9.0, 0.0))"),
        "{code}"
    );
    assert!(code.contains("makeLine((16.0, 23.0, 0.0), (15.0, 19.0, 0.0))"));
    assert!(!code.contains("makeCircle("));
    check_ok(cli(&path, tmp.path()).args(["--cadquery", "--layer", "Drill"]));
    let code = fs::read_to_string(tmp.path().join("cadquery/f00.py")).unwrap();
    assert_eq!(code.matches("makeCircle(").count(), 2);
}

/* REQ-CLI-051: a weighted quadratic quarter circle in a scaled block extrudes to a quarter ellipse. */
#[test]
#[ignore = "requires Python with CadQuery on PATH"]
fn extrude_inserted_rational_spline() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sector.dxf");
    drawing(
        &path,
        "0 BLOCK 2 Sector 10 0 20 0 0 SPLINE 8 0 70 12 71 2 72 6 73 3 \
         40 0 40 0 40 0 40 1 40 1 40 1 41 1 41 0.7071067811865476 41 1 \
         10 10 20 0 30 0 10 10 20 10 30 0 10 0 20 10 30 0 \
         0 LINE 8 0 10 0 20 10 11 0 21 0 0 LINE 8 0 10 0 20 0 11 10 21 0 0 ENDBLK",
        "0 INSERT 8 Part 2 Sector 10 5 20 7 41 2",
    );
    check_ok(cli(&path, tmp.path()).args(["--cadquery", "--layer", "Part", "--extrude", "5"]));
    let dir = tmp.path().join("cadquery");
    assert!(fs::read_to_string(dir.join("f00.py"))
        .unwrap()
        .contains("0.7071067811865476"));
    let stl = index_to_json(&dir.join("f00.stl"))
        .unwrap()
        .print_3d
        .unwrap();
    assert!((stl.volume_cm3.unwrap() - std::f64::consts::PI / 4.).abs() < 0.002);
    assert!(index_to_json(&dir.join("f00.step"))
        .unwrap()
        .geometry_3d
        .is_some());
}

/* REQ-CLI-052: reject cycles, invalid knot sequences and splines outside the sketch plane. */
#[test]
fn reject_incomplete_or_recursive_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("bad.dxf");
    for (blocks, entities, message) in [
        (
            "0 BLOCK 2 A 10 0 20 0 0 INSERT 2 A 10 0 20 0 0 ENDBLK",
            "0 INSERT 2 A 10 0 20 0",
            "recursive",
        ),
        (
            "",
            "0 SPLINE 71 1 40 0 40 1 40 0 40 1 10 0 20 0 10 1 20 1",
            "knots",
        ),
        (
            "",
            "0 SPLINE 71 1 40 0 40 0 40 1 40 1 10 0 20 0 10 1 20 1 30 2",
            "single plane",
        ),
    ] {
        drawing(&path, blocks, entities);
        let run = cli(&path, tmp.path()).arg("--cadquery").output().unwrap();
        let error = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success() && error.contains(message), "{error}");
        assert!(!tmp.path().join("cadquery/f00.py").exists());
    }
}

/* REQ-CLI-053: a single closed marker adds no edge, and an array preserves straight DXF vertices. */
#[test]
fn repeat_straight_block_paths_but_never_drop_bulges() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("paths.dxf");
    for (bulge, success) in [("0", true), ("1", false)] {
        drawing(&path,&format!("0 BLOCK 2 B 10 0 20 0 0 POLYLINE 8 0 70 0 0 VERTEX 10 1 20 1 42 {bulge} 0 VERTEX 10 2 20 2 0 SEQEND 0 ENDBLK"),
            "0 INSERT 2 B 10 0 20 0 71 3 45 4 0 LWPOLYLINE 90 1 70 1 10 1 20 1");
        let run = cli(&path, tmp.path()).arg("--cadquery").output().unwrap();
        assert_eq!(
            run.status.success(),
            success,
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        if success {
            let code = fs::read_to_string(tmp.path().join("cadquery/f00.py")).unwrap();
            assert_eq!(code.matches("makeLine(").count(), 3);
            assert!(code.contains("makeLine((1.0, 9.0, 0.0), (2.0, 10.0, 0.0))"));
        }
    }
}

/* REQ-CLI-054: a periodic cubic can cross itself even when the kernel accepts the solid. */
#[test]
#[ignore = "requires Python with CadQuery on PATH"]
fn reject_crossing_periodic_spline_before_writing_solids() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("cross.dxf");
    drawing(
        &path,
        "",
        "0 SPLINE 70 3 71 3 40 0 40 1 40 2 40 3 40 4 10 0 20 0 10 10 20 10 10 0 20 10 10 10 20 0",
    );
    let run = cli(&path, tmp.path())
        .args(["--cadquery", "--extrude", "5"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&run.stderr);
    assert!(
        !run.status.success() && error.contains("self-intersecting spline"),
        "{error}"
    );
    let dir = tmp.path().join("cadquery");
    assert!(dir.join("f00.py").is_file());
    assert!(!dir.join("f00.step").exists() && !dir.join("f00.stl").exists());
}

/* REQ-CLI-055: spatial sketches retain Z, tilted OCS and ignore zero length segments. */
#[test]
#[ignore = "requires CadQuery"]
fn spatial_sketch_keeps_real_coordinates() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("space.dxf");
    drawing(&path, "", "0 LINE 10 0 20 0 11 0 21 0 0 LINE 10 0 20 0 11 3 21 0 31 4 0 CIRCLE 10 1 20 2 30 3 40 1 210 0 220 1 230 0");
    check_ok(cli(&path, tmp.path()).arg("--cadquery"));
    check_ok(Command::new("python3").current_dir(tmp.path()).args(["-c", "import runpy,math; m=runpy.run_path('cadquery/f00.py'); e=m['result'].edges().vals(); assert len(e)==2 and abs(sum(x.Length() for x in e)-5-2*math.pi)<1e-6; assert any(abs(x.Center().y-3)<1e-6 for x in e)"]));
}

/* REQ-CLI-056: ByBlock hidden lines are measurable but cannot cut the default profile. */
#[test]
#[ignore = "requires CadQuery"]
fn hidden_edges_remain_editable() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("hidden.dxf");
    drawing(
        &path,
        "0 BLOCK 2 A 10 0 20 0 0 LINE 8 0 6 BYBLOCK 10 0 20 0 11 7 21 0 0 ENDBLK",
        "0 INSERT 8 Guide 6 HIDDEN2 2 A 10 0 20 0 0 CIRCLE 8 Cut 10 0 20 0 40 10",
    );
    check_ok(cli(&path, tmp.path()).args(["--cadquery", "--extrude", "5"]));
    check_ok(Command::new("python3").current_dir(tmp.path()).args(["-c", "import runpy,math; m=runpy.run_path('cadquery/f00.py'); assert len(m['build'](None).edges().vals())==2; assert abs(m['result'].val().Volume()-500*math.pi)<1e-6; assert len(m['hidden_edges'])==1"]));
    let run = cli(&path, tmp.path())
        .args(["--cadquery", "--layer", "Guide", "--extrude", "5"])
        .output()
        .unwrap();
    assert!(!run.status.success() && String::from_utf8_lossy(&run.stderr).contains("open profile"));
}

/* REQ-CLI-057: recover multiline COMMENT records without consuming adjacent geometry. */
#[test]
fn multiline_comment_between_entities() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("comment.dxf");
    fs::write(&path,"0\nSECTION\n2\nENTITIES\n0\nCIRCLE\n10\n0\n20\n0\n40\n2\n\n0\nCOMMENT\n1\nplate\nraw text\nsecond line\n\n0\nLINE\n10\n1\n20\n0\n11\n2\n21\n0\n0\nENDSEC\n0\nEOF\n").unwrap();
    check_ok(cli(&path, tmp.path()).arg("--cadquery"));
    let code = fs::read_to_string(tmp.path().join("cadquery/f00.py")).unwrap();
    assert!(code.contains("makeCircle(") && code.contains("makeLine("));
}

/* REQ-CLI-059: line overrides, visibility flags and layer state stay distinct. */
#[test]
#[ignore = "requires CadQuery"]
fn resolve_layer_and_entity_visibility() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lines.dxf");
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    for name in ["Dashed", "Frozen", "Off"] {
        let mut layer = Layer::new(name);
        layer.handle = doc.allocate_handle();
        match name {
            "Dashed" => layer.line_type = "DASHED".into(),
            "Frozen" => layer.flags.frozen = true,
            _ => layer.turn_off(),
        }
        doc.layers.add(layer).unwrap();
    }
    for (i, (layer, kind, invisible)) in [
        ("Dashed", "ByLayer", false),
        ("Frozen", "Continuous", false),
        ("Off", "Continuous", false),
        ("0", "Continuous", true),
        ("0", "HIDDENX2", false),
        ("Dashed", "Continuous", false),
        ("0", "DASHDOT", false),
    ]
    .into_iter()
    .enumerate()
    {
        let mut line = Line::from_coords(0., 0., 0., (i + 1) as f64, 0., 0.);
        line.common.layer = layer.into();
        line.common.linetype = kind.into();
        line.common.invisible = invisible;
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    check_ok(cli(&path, tmp.path()).arg("--cadquery"));
    check_ok(Command::new("python3").current_dir(tmp.path()).args([
        "-c",
        r#"
import runpy
m = runpy.run_path("cadquery/f00.py")
hidden = [e.Length() for e in m["hidden_edges"]]
assert hidden == [1,2,3,4,5], hidden
assert [e.Length() for e in m["visible_edges"]] == [6,7]
"#,
    ]));
}
