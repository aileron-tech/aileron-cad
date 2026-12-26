//! Integration tests for pure-Rust PCB ingestion, rendering, SVG export,
//! metadata extraction, and coordinate-indexed text layers across all 10
//! curated real open-source PCB fixtures in `/Users/alexeus/aileron/aileron-cad-fixtures/pcb/`.

use std::path::{Path, PathBuf};

use aileron_cad::render::RenderOpts;
use aileron_cad::{format_of, index_to_json, pcb, CadFormat, OutDirs};

const FIXTURE_DIR: &str = "/Users/alexeus/aileron/aileron-cad-fixtures/pcb";

fn fixture(name: &str) -> PathBuf {
    let p = Path::new(FIXTURE_DIR).join(name);
    assert!(p.is_file(), "missing PCB fixture: {}", p.display());
    p
}

fn make_out_dirs(base: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let img_dir = base.join("img");
    let labels_dir = base.join("labels");
    let tiles_dir = base.join("tiles");
    std::fs::create_dir_all(&img_dir).unwrap();
    std::fs::create_dir_all(&labels_dir).unwrap();
    std::fs::create_dir_all(&tiles_dir).unwrap();
    (img_dir, labels_dir, tiles_dir)
}

fn render_opts_svg() -> RenderOpts {
    RenderOpts {
        target_long: 1200.0,
        max_side: 2400,
        tile_px: None,
        export_svg: true,
    }
}

fn assert_valid_png(path: &Path) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(bytes.len() > 1000, "PNG too small ({} B): {}", bytes.len(), path.display());
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "invalid PNG header: {}", path.display());
}

fn assert_valid_svg(path: &Path) {
    let svg = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(svg.starts_with("<svg "), "SVG missing root: {}", path.display());
    assert!(svg.ends_with("</svg>"), "SVG missing closing tag: {}", path.display());
    assert!(svg.len() > 200, "SVG unexpectedly short: {}", path.display());
    // Ensure resvg/usvg parses the emitted SVG without error.
    resvg::usvg::Tree::from_str(&svg, &Default::default())
        .unwrap_or_else(|e| panic!("invalid SVG {}: {e}", path.display()));
}

#[test]
fn kicad8_complex_hierarchy_pcb() {
    let path = fixture("complex_hierarchy_k8.kicad_pcb");
    assert_eq!(format_of(&path), CadFormat::KicadPcb);

    let tmp = tempfile::tempdir().unwrap();
    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(tmp.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };

    let (index, pages) =
        pcb::process_file(&path, CadFormat::KicadPcb, "f00", &dirs, None, &render_opts_svg())
            .unwrap();
    assert_eq!(index.format, "kicad_pcb");
    let meta = index.pcb.as_ref().expect("PcbMeta must be populated");
    assert_eq!(meta.kind, "kicad_pcb");
    assert_eq!(meta.footprint_count, 68);
    assert_eq!(meta.footprints.len(), 68);
    assert_eq!(meta.net_count, 52);
    assert_eq!(meta.track_count, 365);
    assert_eq!(meta.copper_layers, 2);
    assert_eq!(meta.thickness_mm, Some(1.6));
    assert!(meta.board_width_mm.unwrap() > 95.0 && meta.board_width_mm.unwrap() < 105.0);
    assert!(meta.board_height_mm.unwrap() > 75.0 && meta.board_height_mm.unwrap() < 85.0);
    assert!(!meta.bom.is_empty());
    assert!(meta.pad_count > 100);
    assert!(meta.nets.iter().any(|n| n == "GND"));

    // Two pages: Top Copper & Assembly + Bottom Copper & Silkscreen
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].name, "Top Copper & Assembly");
    assert_eq!(pages[1].name, "Bottom Copper & Silkscreen");
    for pi in 0..2 {
        assert_valid_png(&img_dir.join(format!("f00-p{pi:02}.png")));
        assert_valid_svg(&img_dir.join(format!("f00-p{pi:02}.svg")));
        assert!(labels_dir.join(format!("f00-p{pi:02}.json")).is_file());
    }
    // Searchable refdes labels on page 0
    assert!(pages[0].labels.iter().any(|l| l.text == "C2"));
    assert!(pages[0].labels.iter().any(|l| l.text == "Q1"));
    assert!(pages[0].labels.iter().all(|l| l.x.is_finite() && l.y.is_finite()));

    // index_to_json matches process_file metadata
    let idx_only = index_to_json(&path).unwrap();
    assert_eq!(idx_only.pcb.as_ref().unwrap().footprint_count, 68);
    assert_eq!(idx_only.pcb.as_ref().unwrap().net_count, 52);
}

#[test]
fn kicad10_pic_programmer_pcb_inline_nets() {
    let path = fixture("pic_programmer.kicad_pcb");
    assert_eq!(format_of(&path), CadFormat::KicadPcb);

    let tmp = tempfile::tempdir().unwrap();
    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(tmp.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };

    let (index, pages) =
        pcb::process_file(&path, CadFormat::KicadPcb, "f01", &dirs, None, &render_opts_svg())
            .unwrap();
    let meta = index.pcb.as_ref().expect("PcbMeta");
    assert_eq!(meta.kind, "kicad_pcb");
    assert_eq!(meta.footprint_count, 63);
    // KiCad 10 inline named nets without numeric top-level net table!
    assert_eq!(meta.net_count, 111);
    assert!(meta.nets.iter().any(|n| n == "VCC"));
    assert!(meta.nets.iter().any(|n| n == "GND"));
    assert!(meta.nets.iter().any(|n| n == "/CLOCK-RB6"));
    assert_eq!(meta.track_count, 370);
    assert_eq!(meta.via_count, 6);
    assert_eq!(meta.copper_layers, 2);
    assert_eq!(meta.thickness_mm, Some(1.6));
    assert!(!meta.bom.is_empty());

    assert_eq!(pages.len(), 2);
    assert_valid_png(&img_dir.join("f01-p00.png"));
    assert_valid_svg(&img_dir.join("f01-p00.svg"));
    assert_valid_png(&img_dir.join("f01-p01.png"));
    assert_valid_svg(&img_dir.join("f01-p01.svg"));
    assert!(pages[0].labels.iter().any(|l| l.text == "C1"));
    assert!(pages[0].labels.iter().any(|l| l.text == "U1"));
    assert!(pages[0].labels.iter().any(|l| l.text == "U6"));
}

#[test]
fn kicad8_and_kicad10_schematics() {
    let cases = [
        ("complex_hierarchy_k8.kicad_sch", 27usize, "Complex hierarchy: demo", "U1"),
        (
            "pic_programmer.kicad_sch",
            105usize,
            "JDM - COM84 PIC Programmer with 13V DC/DC converter",
            "J1",
        ),
    ];

    for (i, (fname, expected_syms, expected_title, expected_ref)) in cases.iter().enumerate() {
        let path = fixture(fname);
        assert_eq!(format_of(&path), CadFormat::KicadSch);

        let tmp = tempfile::tempdir().unwrap();
        let (img_dir, labels_dir, tiles_dir) = make_out_dirs(tmp.path());
        let dirs = OutDirs {
            img_dir: &img_dir,
            img_rel: "img",
            labels_dir: &labels_dir,
            tiles_dir: &tiles_dir,
            tiles_rel: "tiles",
        };
        let stem = format!("s{i:02}");
        let (index, pages) =
            pcb::process_file(&path, CadFormat::KicadSch, &stem, &dirs, None, &render_opts_svg())
                .unwrap();
        assert_eq!(index.format, "kicad_sch");
        let meta = index.pcb.as_ref().expect("PcbMeta");
        assert_eq!(meta.kind, "kicad_sch");
        assert_eq!(meta.symbol_count, *expected_syms, "{fname}");
        assert_eq!(meta.sheet_title.as_deref(), Some(*expected_title), "{fname}");
        assert!(!meta.nets.is_empty(), "{fname} should extract net labels");
        assert!(!meta.bom.is_empty(), "{fname} should extract schematic BOM");

        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].name, "Schematic");
        assert_valid_png(&img_dir.join(format!("{stem}-p00.png")));
        assert_valid_svg(&img_dir.join(format!("{stem}-p00.svg")));
        assert!(
            pages[0].labels.iter().any(|l| l.text == *expected_ref),
            "{fname}: expected refdes {expected_ref} in labels"
        );
    }
}

#[test]
fn gerber_multiline_kicad_and_unwrapped_single_line_protel() {
    let cases = [
        ("clockblock-F_Cu.gbr", "F.Cu", true, 28usize, 15000usize),
        ("clockblock-B_Cu.gbr", "B.Cu", true, 11usize, 6500usize),
        ("clockblock-Edge_Cuts.gbr", "Edge.Cuts", false, 2usize, 30usize),
        ("pcbtools-top_copper.gtl", "F.Cu", true, 18usize, 100usize),
        ("pcbtools-board_outline.gko", "Edge.Cuts", false, 2usize, 100usize),
    ];

    for (i, (fname, expected_layer, is_cu, expected_aps, min_draws)) in cases.iter().enumerate() {
        let path = fixture(fname);
        assert_eq!(format_of(&path), CadFormat::Gerber, "{fname}");

        let tmp = tempfile::tempdir().unwrap();
        let (img_dir, labels_dir, tiles_dir) = make_out_dirs(tmp.path());
        let dirs = OutDirs {
            img_dir: &img_dir,
            img_rel: "img",
            labels_dir: &labels_dir,
            tiles_dir: &tiles_dir,
            tiles_rel: "tiles",
        };
        let stem = format!("g{i:02}");
        let (index, pages) =
            pcb::process_file(&path, CadFormat::Gerber, &stem, &dirs, None, &render_opts_svg())
                .unwrap();
        assert_eq!(index.format, "gerber");
        let meta = index.pcb.as_ref().expect("PcbMeta");
        assert_eq!(meta.kind, "gerber");
        assert_eq!(meta.layers, vec![(*expected_layer).to_string()], "{fname}");
        assert_eq!(meta.copper_layers, if *is_cu { 1 } else { 0 }, "{fname}");
        assert_eq!(index.histogram.get("Aperture").copied(), Some(*expected_aps), "{fname}");
        assert!(meta.track_count >= *min_draws, "{fname}: draws={}", meta.track_count);
        assert!(meta.board_width_mm.unwrap_or(0.0) > 10.0, "{fname}");
        assert!(meta.board_height_mm.unwrap_or(0.0) > 10.0, "{fname}");

        assert_eq!(pages.len(), 1);
        assert_valid_png(&img_dir.join(format!("{stem}-p00.png")));
        assert_valid_svg(&img_dir.join(format!("{stem}-p00.svg")));
        assert!(
            pages[0].labels.iter().any(|l| l.text.contains("Apertures:")),
            "{fname} missing stats label"
        );
    }
}

#[test]
fn excellon_drill_clockblock() {
    let path = fixture("clockblock.drl");
    assert_eq!(format_of(&path), CadFormat::Drill);

    let tmp = tempfile::tempdir().unwrap();
    let (img_dir, labels_dir, tiles_dir) = make_out_dirs(tmp.path());
    let dirs = OutDirs {
        img_dir: &img_dir,
        img_rel: "img",
        labels_dir: &labels_dir,
        tiles_dir: &tiles_dir,
        tiles_rel: "tiles",
    };

    let (index, pages) =
        pcb::process_file(&path, CadFormat::Drill, "d00", &dirs, None, &render_opts_svg())
            .unwrap();
    assert_eq!(index.format, "drill");
    let meta = index.pcb.as_ref().expect("PcbMeta");
    assert_eq!(meta.kind, "drill");
    assert_eq!(meta.drill_hit_count, 206);
    assert_eq!(meta.drill_tools.len(), 5);
    assert_eq!(meta.drill_tools[0].tool, "T1");
    assert_eq!(meta.drill_tools[0].hit_count, 177);
    assert!((meta.drill_tools[0].diameter_mm - 0.015 * 25.4).abs() < 1e-3);
    assert_eq!(meta.drill_tools[4].tool, "T5");
    assert_eq!(meta.drill_tools[4].hit_count, 4);
    assert!((meta.drill_tools[4].diameter_mm - 0.142 * 25.4).abs() < 1e-3);
    assert!(meta.board_width_mm.unwrap() > 50.0);
    assert!(meta.board_height_mm.unwrap() > 40.0);

    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].name, "Drill Map");
    assert_valid_png(&img_dir.join("d00-p00.png"));
    assert_valid_svg(&img_dir.join("d00-p00.svg"));
    assert!(pages[0].labels.iter().any(|l| l.text == "DRILL TABLE"));
    assert!(pages[0].labels.iter().any(|l| l.text.contains("T1:") && l.text.contains("177 hits")));
    assert!(pages[0].labels.iter().any(|l| l.text.contains("Total: 206 hits")));
}
