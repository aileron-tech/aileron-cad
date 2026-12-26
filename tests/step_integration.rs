//! Integration tests for pure-Rust STEP (AP203 / AP214 / AP242) ingestion,
//! B-Rep tessellation, assembly transforms, metadata extraction, and rendering.

use std::path::{Path, PathBuf};

use aileron_cad::render::RenderOpts;
use aileron_cad::{index_to_json, step, CadFormat, OutDirs};

const FIXTURES_DIR: &str = "/Users/alexeus/aileron/aileron-cad-fixtures/step";
const SYSTEM_FONT: &str = "/System/Library/Fonts/Supplemental/Arial.ttf";

fn fixture_path(name: &str) -> Option<PathBuf> {
    let p = Path::new(FIXTURES_DIR).join(name);
    p.is_file().then_some(p)
}

fn load_test_font() -> Option<ab_glyph::FontVec> {
    aileron_cad::text::load_font(SYSTEM_FONT).ok()
}

fn make_out_dirs(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let img_dir = root.join("img");
    let labels_dir = root.join("labels");
    let tiles_dir = root.join("tiles");
    std::fs::create_dir_all(&img_dir).unwrap();
    std::fs::create_dir_all(&labels_dir).unwrap();
    std::fs::create_dir_all(&tiles_dir).unwrap();
    (img_dir, labels_dir, tiles_dir)
}

#[test]
fn step_as1_oc_214_assembly_index_and_render() {
    let Some(path) = fixture_path("as1-oc-214.stp") else {
        eprintln!("skipping: fixture not present at {FIXTURES_DIR}/as1-oc-214.stp");
        return;
    };

    // 1. Metadata indexing
    let idx = index_to_json(&path).expect("index_to_json as1-oc-214.stp");
    assert_eq!(idx.format, "step");
    assert_eq!(idx.version, "AUTOMOTIVE_DESIGN");
    assert!(idx.entity_count > 5000, "entity_count={}", idx.entity_count);

    let g = idx.geometry_3d.as_ref().expect("geometry_3d");
    assert_eq!(g.schema.as_deref(), Some("AUTOMOTIVE_DESIGN"));
    assert_eq!(g.units, "mm");

    for expected_part in ["as1", "rod", "nut", "bolt", "plate", "l-bracket", "rod-assembly"] {
        assert!(
            g.parts.iter().any(|p| p == expected_part),
            "missing expected product '{expected_part}' in {:?}",
            g.parts
        );
    }
    assert_eq!(g.parts.len(), 9, "expected 9 products, got {:?}", g.parts);
    assert_eq!(g.assembly_nodes.len(), 9);

    // Check hierarchical instance counts (as1 has 2 l-bracket-assemblies x 3 nut-bolt + 2 nuts on rod = 8 nuts)
    let nut_node = g.assembly_nodes.iter().find(|n| n.name == "nut").expect("nut node");
    assert_eq!(nut_node.instance_count, 8, "expected 8 nut instances");
    let bolt_node = g.assembly_nodes.iter().find(|n| n.name == "bolt").expect("bolt node");
    assert_eq!(bolt_node.instance_count, 6, "expected 6 bolt instances");

    let bb = g.bbox_mm.expect("bbox_mm");
    assert!(bb.size_mm[0] > 50.0 && bb.size_mm[1] > 50.0 && bb.size_mm[2] > 50.0, "bbox={bb:?}");
    assert!(g.triangle_count > 500, "triangle_count={}", g.triangle_count);
    assert!(g.vertex_count > 500, "vertex_count={}", g.vertex_count);
    assert!(g.surface_area_cm2.unwrap_or(0.0) > 10.0);

    assert!(idx.text_samples.iter().any(|t| t.contains("as1")));
    assert!(idx.text_samples.iter().any(|t| t.contains("AUTOMOTIVE_DESIGN")));

    // 2. Full render (2 pages + PNG + SVG + labels)
    let dir = tempfile::tempdir().unwrap();
    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(dir.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };
    let font = load_test_font();
    let opts = RenderOpts { target_long: 1200.0, max_side: 2400, tile_px: None, export_svg: true };
    let (p_idx, pages) =
        step::process_file(&path, CadFormat::Step, "f00", &dirs, font.as_ref(), &opts)
            .expect("process_file as1-oc-214.stp");
    assert_eq!(p_idx.geometry_3d.as_ref().unwrap().parts.len(), 9);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].name, "Engineering 4-View");
    assert_eq!(pages[1].name, "Isometric Assembly");

    for (i, page) in pages.iter().enumerate() {
        let png_path = img_dir.join(format!("f00-p{i:02}.png"));
        let svg_path = img_dir.join(format!("f00-p{i:02}.svg"));
        let lbl_path = labels_dir.join(format!("f00-p{i:02}.json"));
        let png_len = std::fs::metadata(&png_path).unwrap().len();
        assert!(png_len > 5_000, "{} too small: {png_len} B", png_path.display());
        let svg = std::fs::read_to_string(&svg_path).unwrap();
        assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
        assert!(svg.contains("<polygon") && svg.contains("<path"));
        assert!(lbl_path.is_file());
        assert!(!page.labels.is_empty());
        assert!(page.labels.iter().all(|l| l.x.is_finite() && l.y.is_finite()));
        assert!(page.labels.iter().any(|l| l.text.contains("mm")));
    }
    assert!(pages[1].labels.iter().any(|l| l.text.contains("plate") || l.text.contains("rod")));
}

#[test]
fn step_featuretype_solidworks_inch_part_index_and_render() {
    let Some(path) = fixture_path("featuretype.step") else {
        eprintln!("skipping: fixture not present at {FIXTURES_DIR}/featuretype.step");
        return;
    };

    let idx = step::index_file(&path, CadFormat::Step).expect("index featuretype.step");
    assert_eq!(idx.format, "step");
    assert_eq!(idx.version, "AUTOMOTIVE_DESIGN");
    assert_eq!(*idx.histogram.get("CYLINDRICAL_SURFACE").unwrap_or(&0), 46);
    assert_eq!(*idx.histogram.get("PLANE").unwrap_or(&0), 49);

    let g = idx.geometry_3d.as_ref().expect("geometry_3d");
    assert_eq!(g.units, "in");
    let bb = g.bbox_mm.expect("bbox_mm");
    // SolidWorks inch part normalized to mm (roughly 6 in x 2.5 in x 1.375 in -> ~150 x 63 x 35 mm)
    assert!(bb.size_mm[0] > 100.0 && bb.size_mm[1] > 40.0 && bb.size_mm[2] > 20.0, "bbox={bb:?}");
    assert!(g.triangle_count > 1000, "triangle_count={}", g.triangle_count);
    assert!(g.vertex_count > 1000, "vertex_count={}", g.vertex_count);
    assert!(g.surface_area_cm2.unwrap_or(0.0) > 10.0);

    let dir = tempfile::tempdir().unwrap();
    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(dir.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };
    let font = load_test_font();
    let opts = RenderOpts { target_long: 1200.0, max_side: 2400, tile_px: None, export_svg: true };
    let (_, pages) =
        step::process_file(&path, CadFormat::Step, "f00", &dirs, font.as_ref(), &opts)
            .expect("process_file featuretype.step");
    assert_eq!(pages.len(), 2);
    for (i, page) in pages.iter().enumerate() {
        let png_len = std::fs::metadata(img_dir.join(format!("f00-p{i:02}.png"))).unwrap().len();
        assert!(png_len > 5_000, "page {i} png too small: {png_len} B");
        let svg = std::fs::read_to_string(img_dir.join(format!("f00-p{i:02}.svg"))).unwrap();
        assert!(svg.starts_with("<svg") && svg.contains("<polygon") && svg.contains("<path"));
        assert!(page.labels.iter().any(|l| l.text.contains("mm")));
    }
}

#[test]
fn step_flange_ap203_pipe_flange_index_and_render() {
    let Some(path) = fixture_path("flange-68095k348.step") else {
        eprintln!("skipping: fixture not present at {FIXTURES_DIR}/flange-68095k348.step");
        return;
    };

    let idx = step::index_file(&path, CadFormat::Step).expect("index flange-68095k348.step");
    assert_eq!(idx.format, "step");
    assert_eq!(idx.version, "CONFIG_CONTROL_DESIGN");
    assert_eq!(*idx.histogram.get("CYLINDRICAL_SURFACE").unwrap_or(&0), 12);
    assert_eq!(*idx.histogram.get("TOROIDAL_SURFACE").unwrap_or(&0), 10);
    assert_eq!(*idx.histogram.get("CONICAL_SURFACE").unwrap_or(&0), 2);

    let g = idx.geometry_3d.as_ref().expect("geometry_3d");
    assert_eq!(g.schema.as_deref(), Some("CONFIG_CONTROL_DESIGN"));
    assert_eq!(g.units, "in");
    let bb = g.bbox_mm.expect("bbox_mm");
    // 6-inch OD steel pipe flange -> 152.4 mm X and Y, 1.0 inch (25.4 mm) height Z
    assert!(
        (bb.size_mm[0] - 152.4).abs() < 1.0 && (bb.size_mm[1] - 152.4).abs() < 1.0,
        "expected ~152.4 mm OD, got {:?}",
        bb.size_mm
    );
    assert!((bb.size_mm[2] - 25.4).abs() < 1.0, "expected ~25.4 mm height, got {:?}", bb.size_mm);
    assert!(g.triangle_count > 500, "triangle_count={}", g.triangle_count);
    assert!(g.surface_area_cm2.unwrap_or(0.0) > 50.0);

    let dir = tempfile::tempdir().unwrap();
    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(dir.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };
    let font = load_test_font();
    let opts = RenderOpts { target_long: 1200.0, max_side: 2400, tile_px: None, export_svg: true };
    let (_, pages) =
        step::process_file(&path, CadFormat::Step, "f00", &dirs, font.as_ref(), &opts)
            .expect("process_file flange-68095k348.step");
    assert_eq!(pages.len(), 2);
    for (i, page) in pages.iter().enumerate() {
        let png_len = std::fs::metadata(img_dir.join(format!("f00-p{i:02}.png"))).unwrap().len();
        assert!(png_len > 5_000, "page {i} png too small: {png_len} B");
        let svg = std::fs::read_to_string(img_dir.join(format!("f00-p{i:02}.svg"))).unwrap();
        assert!(svg.starts_with("<svg") && svg.contains("<polygon") && svg.contains("<path"));
        assert!(page.labels.iter().any(|l| l.text.contains("152.")));
    }
}

#[test]
fn step_malformed_file_returns_clean_error_via_top_level_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("corrupt.step");
    std::fs::write(&bad, b"ISO-10303-21;\nDATA;\n#1 = BROKEN(;;;\n").unwrap();
    let res = index_to_json(&bad);
    assert!(res.is_err(), "expected Err for corrupt STEP");

    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(dir.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };
    let opts = RenderOpts { target_long: 800.0, max_side: 1600, tile_px: None, export_svg: false };
    let res_proc = step::process_file(&bad, CadFormat::Step, "f00", &dirs, None, &opts);
    assert!(res_proc.is_err());
}
