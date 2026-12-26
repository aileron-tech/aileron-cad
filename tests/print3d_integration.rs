//! Integration tests for all 3D-print formats (STL binary & ASCII, 3MF, Wavefront OBJ, G-code)
//! exercising all 9 curated open-source fixtures in `/Users/alexeus/aileron/aileron-cad-fixtures/print3d/`.

use std::path::{Path, PathBuf};

use aileron_cad::metadata::IndexDoc;
use aileron_cad::print3d;
use aileron_cad::render::RenderOpts;
use aileron_cad::{format_of, index_to_json, CadFormat, OutDirs, PageImage};

const FIXTURE_DIR: &str = "/Users/alexeus/aileron/aileron-cad-fixtures/print3d";

fn fixture(name: &str) -> PathBuf {
    let p = Path::new(FIXTURE_DIR).join(name);
    assert!(p.is_file(), "missing fixture: {}", p.display());
    p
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

fn process_fixture(
    name: &str,
    expected_format: CadFormat,
    export_svg: bool,
) -> (tempfile::TempDir, IndexDoc, Vec<PageImage>) {
    let path = fixture(name);
    assert_eq!(format_of(&path), expected_format, "format_of({name})");

    let dir = tempfile::tempdir().unwrap();
    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(dir.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };
    let opts = RenderOpts {
        target_long: 960.0,
        max_side: 2048,
        tile_px: None,
        export_svg,
    };

    let (index, pages) =
        print3d::process_file(&path, expected_format, "f00", &dirs, None, &opts)
            .unwrap_or_else(|e| panic!("process_file({name}) failed: {e}"));

    assert_eq!(pages.len(), 2, "{name}: expected 2 rendered pages");
    for (pi, page) in pages.iter().enumerate() {
        let stem = format!("f00-p{pi:02}");
        let png_path = img_dir.join(format!("{stem}.png"));
        assert!(png_path.is_file(), "{name}: missing {}", png_path.display());
        let png_bytes = std::fs::read(&png_path).unwrap();
        assert!(
            png_bytes.len() > 2_000 && png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "{name} page {pi}: invalid/tiny PNG ({} bytes)",
            png_bytes.len()
        );
        assert!(page.width >= 640 && page.height >= 480, "{name} page {pi}: bad dimensions");
        assert!(
            !page.labels.is_empty(),
            "{name} page {pi}: expected positioned RenderedLabels"
        );
        for l in &page.labels {
            assert!(
                l.x.is_finite() && l.y.is_finite() && l.w >= 0.0 && l.h > 0.0,
                "{name} page {pi}: invalid label geometry: {l:?}"
            );
        }

        let label_json_path = labels_dir.join(format!("{stem}.json"));
        assert!(label_json_path.is_file(), "{name}: missing labels json");

        let svg_path = img_dir.join(format!("{stem}.svg"));
        if export_svg {
            assert!(svg_path.is_file(), "{name}: missing {}", svg_path.display());
            let svg = std::fs::read_to_string(&svg_path).unwrap();
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "{name} page {pi}: invalid SVG wrapper"
            );
            assert!(
                svg.contains("<polygon") || svg.contains("<path") || svg.contains("<polyline"),
                "{name} page {pi}: SVG has no vector geometry"
            );
        } else {
            assert!(!svg_path.exists(), "{name}: unexpected SVG when export_svg=false");
        }
    }

    // Verify index_to_json parity with process_file metadata.
    let idx_only = index_to_json(&path).unwrap();
    assert_eq!(idx_only.format, expected_format.as_str());
    assert_eq!(idx_only.print_3d, index.print_3d);

    (dir, index, pages)
}

#[test]
fn stl_20mm_xyz_cube_binary() {
    let (_dir, index, pages) = process_fixture("20mm-xyz-cube-binary.stl", CadFormat::Stl, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");
    let g3 = index.geometry_3d.as_ref().expect("geometry_3d");

    assert_eq!(p3.format_variant, "stl_binary");
    assert_eq!(p3.triangle_count, 260);
    assert!(p3.vertex_count > 0 && p3.vertex_count < p3.triangle_count * 3);
    assert_eq!(p3.watertight, Some(true));
    assert_eq!(p3.manifold, Some(true));

    let bb = p3.bbox_mm.expect("bbox_mm");
    for (axis, size) in bb.size_mm.iter().enumerate() {
        assert!(
            (*size - 20.0).abs() < 0.25,
            "axis {axis} size expected ~20 mm, got {size:.4}"
        );
    }
    let vol = p3.volume_cm3.expect("volume_cm3");
    assert!((vol - 8.0).abs() < 0.35, "expected ~8.0 cm3, got {vol:.4}");
    assert!(p3.surface_area_cm2.unwrap() > 20.0);
    assert!(p3.overhang_pct.unwrap() >= 0.0 && p3.overhang_pct.unwrap() <= 100.0);
    assert_eq!(g3.triangle_count, p3.triangle_count);
    assert_eq!(pages[0].name, "3D Print 4-View");
    assert_eq!(pages[1].name, "Isometric Preview");
    assert!(pages[0].labels.iter().any(|l| l.text.contains("BBox:")));
}

#[test]
fn stl_plate_holes_binary_with_solid_header() {
    let (_dir, index, _pages) = process_fixture("plate-holes-binary.stl", CadFormat::Stl, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");

    // Critical real-world edge case: header starts with "solid plate_holes" but file is binary STL.
    assert_eq!(p3.format_variant, "stl_binary");
    assert_eq!(p3.triangle_count, 1252);
    assert!(p3.vertex_count > 0 && p3.vertex_count < 1252 * 3);
    let bb = p3.bbox_mm.expect("bbox_mm");
    assert!(bb.size_mm[0] > 0.0 && bb.size_mm[1] > 0.0 && bb.size_mm[2] > 0.0);
    assert!(p3.volume_cm3.unwrap() > 0.0);
    assert!(p3.surface_area_cm2.unwrap() > 0.0);
}

#[test]
fn stl_mechanical_part_ascii() {
    let (_dir, index, _pages) = process_fixture("mechanical-part-ascii.stl", CadFormat::Stl, false);
    let p3 = index.print_3d.as_ref().expect("print_3d");

    assert_eq!(p3.format_variant, "stl_ascii");
    assert_eq!(p3.triangle_count, 572);
    assert!(p3.vertex_count > 0 && p3.vertex_count < 572 * 3);
    assert!(!p3.object_names.is_empty());
    let bb = p3.bbox_mm.expect("bbox_mm");
    assert!(bb.size_mm[0] > 0.0 && bb.size_mm[1] > 0.0 && bb.size_mm[2] > 0.0);
    assert!(p3.surface_area_cm2.unwrap() > 0.0);
}

#[test]
fn stl_sphere_with_hole_ascii_non_watertight() {
    let (_dir, index, pages) = process_fixture("sphere-with-hole-ascii.stl", CadFormat::Stl, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");

    assert_eq!(p3.format_variant, "stl_ascii");
    assert_eq!(p3.triangle_count, 285);
    assert_eq!(p3.watertight, Some(false));
    assert!(p3.object_names.iter().any(|n| n == "tinysphere_withhole"));
    assert!(pages[1]
        .labels
        .iter()
        .any(|l| l.text.contains("Non-Watertight")));
}

#[test]
fn threemf_cube_gears_multipart_assembly() {
    let (_dir, index, _pages) = process_fixture("cube_gears.3mf", CadFormat::ThreeMf, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");
    let g3 = index.geometry_3d.as_ref().expect("geometry_3d");

    assert_eq!(p3.format_variant, "3mf");
    assert_eq!(p3.triangle_count, 25_692);
    assert_eq!(p3.vertex_count, 12_864);
    assert_eq!(p3.object_names.len(), 17);
    assert!(p3.object_names.iter().any(|n| n == "gear 1"));
    assert!(p3.object_names.iter().any(|n| n == "cube 7"));
    assert_eq!(g3.assembly_nodes.len(), 17);
    assert!(index.text_samples.iter().any(|t| t == "gear 1"));
    let bb = p3.bbox_mm.expect("bbox_mm");
    assert!(bb.size_mm[0] > 10.0 && bb.size_mm[1] > 10.0 && bb.size_mm[2] > 10.0);
    assert!(p3.volume_cm3.unwrap() > 0.0);
}

#[test]
fn threemf_torus_single_manifold() {
    let (_dir, index, _pages) = process_fixture("torus.3mf", CadFormat::ThreeMf, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");

    assert_eq!(p3.format_variant, "3mf");
    assert_eq!(p3.triangle_count, 2_200);
    assert_eq!(p3.vertex_count, 1_100);
    assert_eq!(p3.watertight, Some(true));
    assert_eq!(p3.manifold, Some(true));
    assert!(p3.volume_cm3.unwrap() > 0.0);
    assert!(p3.overhang_pct.unwrap() > 10.0);
}

#[test]
fn obj_fandisk_mesh() {
    let (_dir, index, _pages) = process_fixture("fandisk.obj", CadFormat::Obj, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");

    assert_eq!(p3.format_variant, "obj");
    assert_eq!(p3.triangle_count, 5_750);
    assert_eq!(p3.vertex_count, 2_877);
    assert_eq!(p3.watertight, Some(true));
    assert_eq!(p3.manifold, Some(true));
    let bb = p3.bbox_mm.expect("bbox_mm");
    assert!(bb.size_mm[0] > 0.0 && bb.size_mm[1] > 0.0 && bb.size_mm[2] > 0.0);
}

#[test]
fn gcode_puzzle_all_cura() {
    let (_dir, index, pages) = process_fixture("puzzle_all_cura.gcode", CadFormat::Gcode, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");

    assert_eq!(p3.format_variant, "gcode");
    assert_eq!(p3.layer_count, Some(119));
    assert!((p3.layer_height_mm.unwrap() - 0.2).abs() < 0.02);
    assert!(p3.extrusion_moves.unwrap() > 19_000);
    assert!(p3.travel_moves.unwrap() > 0);
    assert_eq!(p3.nozzle_temp_c, Some(195.0));
    assert_eq!(p3.bed_temp_c, Some(50.0));
    assert_eq!(p3.estimated_print_time_s, Some(3485));
    assert!(p3.slicer.as_deref().unwrap_or("").contains("Cura"));
    assert!(p3.filament_used_mm.unwrap() > 100.0);
    let bb = p3.bbox_mm.expect("bbox_mm");
    assert!(bb.size_mm[0] > 10.0 && bb.size_mm[1] > 10.0 && bb.max_mm[2] > 23.0);

    assert_eq!(pages[0].name, "G-code Isometric Toolpath");
    assert_eq!(pages[1].name, "G-code Top & Side Views");
    assert!(pages[0].labels.iter().any(|l| l.text.contains("Nozzle: 195 C")));
    assert!(pages[1].labels.iter().any(|l| l.text == "TOP (XY)"));
    assert!(pages[1].labels.iter().any(|l| l.text == "FRONT (XZ)"));
}

#[test]
fn gcode_benchy_slic3r_prusa_z_change_layers() {
    let (dir, index, pages) =
        process_fixture("benchy_slic3r_prusa.gcode", CadFormat::Gcode, true);
    let p3 = index.print_3d.as_ref().expect("print_3d");

    assert_eq!(p3.format_variant, "gcode");
    assert_eq!(p3.layer_count, Some(240));
    assert_eq!(p3.layer_height_mm, Some(0.2));
    assert!(p3.extrusion_moves.unwrap() > 45_000);
    assert!(p3.travel_moves.unwrap() > 0);
    assert_eq!(p3.nozzle_temp_c, Some(200.0));
    assert_eq!(p3.bed_temp_c, Some(55.0));
    assert!(p3.slicer.as_deref().unwrap_or("").contains("Slic3r"));
    assert!((p3.filament_used_mm.unwrap() - 4913.4).abs() < 0.2);
    let bb = p3.bbox_mm.expect("bbox_mm");
    assert!(bb.size_mm[0] > 40.0 && bb.size_mm[1] > 20.0 && bb.max_mm[2] >= 47.9);
    assert!(pages[0].labels.iter().any(|l| l.text.contains("240 layers")));

    // Verify downsampled G-code SVG stays lightweight (< 2.5 MB even for 45k+ extrusion moves).
    let svg0_len = std::fs::metadata(dir.path().join("img/f00-p00.svg"))
        .unwrap()
        .len();
    assert!(
        svg0_len > 10_000 && svg0_len < 2_500_000,
        "unexpected Benchy SVG size: {svg0_len} bytes"
    );
}

#[test]
fn print_metrics_summary_for_all_nine_fixtures() {
    let all = [
        ("20mm-xyz-cube-binary.stl", CadFormat::Stl),
        ("plate-holes-binary.stl", CadFormat::Stl),
        ("mechanical-part-ascii.stl", CadFormat::Stl),
        ("sphere-with-hole-ascii.stl", CadFormat::Stl),
        ("cube_gears.3mf", CadFormat::ThreeMf),
        ("torus.3mf", CadFormat::ThreeMf),
        ("fandisk.obj", CadFormat::Obj),
        ("puzzle_all_cura.gcode", CadFormat::Gcode),
        ("benchy_slic3r_prusa.gcode", CadFormat::Gcode),
    ];
    for (name, fmt) in all {
        let doc = index_to_json(&fixture(name)).unwrap();
        assert_eq!(doc.format, fmt.as_str());
        let p3 = doc.print_3d.as_ref().unwrap();
        let bb = p3.bbox_mm.unwrap();
        eprintln!(
            "{name:30} | var={:<10} | bbox={:.2}x{:.2}x{:.2}mm | tris={} verts={} | vol={:?} area={:?} wt={:?} mf={:?} ov={:?} | layers={:?} lh={:?} ext={:?} trv={:?} fil={:?}mm time={:?}s T={:?}/{:?}C slicer={:?} objs={}",
            p3.format_variant,
            bb.size_mm[0],
            bb.size_mm[1],
            bb.size_mm[2],
            p3.triangle_count,
            p3.vertex_count,
            p3.volume_cm3.map(|v| (v * 100.0).round() / 100.0),
            p3.surface_area_cm2.map(|v| (v * 100.0).round() / 100.0),
            p3.watertight,
            p3.manifold,
            p3.overhang_pct.map(|v| (v * 10.0).round() / 10.0),
            p3.layer_count,
            p3.layer_height_mm,
            p3.extrusion_moves,
            p3.travel_moves,
            p3.filament_used_mm,
            p3.estimated_print_time_s,
            p3.nozzle_temp_c,
            p3.bed_temp_c,
            p3.slicer,
            p3.object_names.len(),
        );
    }
}
