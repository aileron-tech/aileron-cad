//! Pure format recognition from file names and bytes.

/// All engineering file formats recognized by Aileron CAD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CadFormat {
    Dwg,
    Dxf,
    Svg,
    Step,
    KicadPcb,
    KicadSch,
    Gerber,
    Drill,
    Stl,
    ThreeMf,
    Obj,
    Gcode,
}

impl CadFormat {
    /// Canonical lowercase identifier stored in `IndexDoc.format`.
    pub fn as_str(self) -> &'static str {
        match self {
            CadFormat::Dwg => "dwg",
            CadFormat::Dxf => "dxf",
            CadFormat::Svg => "svg",
            CadFormat::Step => "step",
            CadFormat::KicadPcb => "kicad_pcb",
            CadFormat::KicadSch => "kicad_sch",
            CadFormat::Gerber => "gerber",
            CadFormat::Drill => "drill",
            CadFormat::Stl => "stl",
            CadFormat::ThreeMf => "3mf",
            CadFormat::Obj => "obj",
            CadFormat::Gcode => "gcode",
        }
    }

    /// Human-readable format name for CLI messages and HTML reports.
    pub fn display_name(self) -> &'static str {
        match self {
            CadFormat::Dwg => "DWG",
            CadFormat::Dxf => "DXF",
            CadFormat::Svg => "SVG",
            CadFormat::Step => "STEP",
            CadFormat::KicadPcb => "KiCad PCB",
            CadFormat::KicadSch => "KiCad Schematic",
            CadFormat::Gerber => "Gerber",
            CadFormat::Drill => "Excellon Drill",
            CadFormat::Stl => "STL",
            CadFormat::ThreeMf => "3MF",
            CadFormat::Obj => "OBJ",
            CadFormat::Gcode => "G-code",
        }
    }

    /// Map a filename extension (without leading dot, case-insensitive) to a `CadFormat`.
    pub fn from_extension(ext: &str) -> Option<CadFormat> {
        match ext.to_ascii_lowercase().as_str() {
            "dwg" => Some(CadFormat::Dwg),
            "dxf" => Some(CadFormat::Dxf),
            "svg" => Some(CadFormat::Svg),
            "step" | "stp" => Some(CadFormat::Step),
            "kicad_pcb" => Some(CadFormat::KicadPcb),
            "kicad_sch" => Some(CadFormat::KicadSch),
            "gbr" | "gtl" | "gbl" | "gts" | "gbs" | "gto" | "gbo" | "gm1" | "gko" => {
                Some(CadFormat::Gerber)
            }
            "drl" | "xln" => Some(CadFormat::Drill),
            "stl" => Some(CadFormat::Stl),
            "3mf" => Some(CadFormat::ThreeMf),
            "obj" => Some(CadFormat::Obj),
            "gcode" | "gco" => Some(CadFormat::Gcode),
            _ => None,
        }
    }

    /// Whether a filename extension is supported by CLI directory scanning.
    pub fn is_supported_extension(ext: &str) -> bool {
        Self::from_extension(ext).is_some()
    }
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn is_token_boundary(b: Option<u8>) -> bool {
    match b {
        None => true,
        Some(c) => c.is_ascii_whitespace() || matches!(c, b';' | b'*' | b'(' | b'\r' | b'\n'),
    }
}

fn starts_with_word(line: &str, word: &str) -> bool {
    if let Some(rest) = line.strip_prefix(word) {
        is_token_boundary(rest.as_bytes().first().copied())
    } else {
        false
    }
}

fn is_excellon_tool_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'T' || !bytes[1].is_ascii_digit() {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i == bytes.len() || matches!(bytes[i], b'C' | b'F' | b'S' | b';' | b' ' | b'\t')
}

fn is_gcode_motion_line(line: &str) -> bool {
    let rest = if let Some(r) = line.strip_prefix("G0 ") {
        r
    } else if let Some(r) = line.strip_prefix("G1 ") {
        r
    } else if let Some(r) = line.strip_prefix("G00 ") {
        r
    } else if let Some(r) = line.strip_prefix("G01 ") {
        r
    } else {
        return false;
    };
    rest.split_whitespace().any(|tok| {
        let b = tok.as_bytes();
        b.len() >= 2
            && matches!(b[0], b'X' | b'Y' | b'Z' | b'E' | b'F')
            && (b[1].is_ascii_digit() || b[1] == b'-' || b[1] == b'.')
    })
}

/// Detect the format of a file from its leading bytes (content-first).
///
/// Formats whose containers are ambiguous from magic bytes alone (such as binary STL,
/// Wavefront OBJ, or generic ZIP archives for `.3mf`) return `None` here and are
/// resolved via extension fallback in [`crate::format_of`].
pub fn detect_format(head: &[u8]) -> Option<CadFormat> {
    if head.is_empty() {
        return None;
    }
    // DWG: "AC" followed by four ASCII digits (e.g. AC1015, AC1032)
    if head.len() >= 6 && &head[..2] == b"AC" && head[2..6].iter().all(u8::is_ascii_digit) {
        return Some(CadFormat::Dwg);
    }
    // Binary DXF sentinel
    if head.starts_with(b"AutoCAD Binary DXF") {
        return Some(CadFormat::Dxf);
    }
    // 3MF ZIP container when the 3D model entry name appears in the header window
    if head.starts_with(b"PK\x03\x04") {
        if contains_ascii_ci(head, b"3dmodel.model") {
            return Some(CadFormat::ThreeMf);
        }
        return None;
    }
    // Guard against binary files (e.g., binary STL, PNG, ELF) tripping text heuristics.
    if head.contains(&0) {
        if head.starts_with(b"solid ") {
            return Some(CadFormat::Stl);
        }
        return None;
    }

    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}');
    if has_svg_root(text) {
        return Some(CadFormat::Svg);
    }

    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(40)
        .collect();
    let first = *lines.first()?;

    // STEP ISO-10303-21
    if first.starts_with("ISO-10303-21") {
        return Some(CadFormat::Step);
    }
    // KiCad S-expression formats
    if first.starts_with("(kicad_pcb") {
        return Some(CadFormat::KicadPcb);
    }
    if first.starts_with("(kicad_sch") {
        return Some(CadFormat::KicadSch);
    }
    // Text DXF
    match (lines.first().copied(), lines.get(1).copied()) {
        (Some("999"), _) | (Some("0"), Some("SECTION")) => return Some(CadFormat::Dxf),
        _ => {}
    }

    // Gerber RS-274X extended commands or G04 comment (supports unwrapped single-line streams)
    for &line in &lines {
        if line.starts_with("%FSLA")
            || line.starts_with("%FSTA")
            || line.starts_with("%FSDA")
            || line.starts_with("%MOIN")
            || line.starts_with("%MOMM")
            || line.starts_with("%ADD")
            || line.starts_with("%TF.")
            || line.starts_with("%LP")
            || line.starts_with("G04 ")
            || line.starts_with("G04*")
            || line.contains("%FSLA")
            || line.contains("%FSTA")
            || line.contains("%MOIN*%")
            || line.contains("%MOMM*%")
            || line.contains("%ADD")
        {
            return Some(CadFormat::Gerber);
        }
    }

    // Excellon Drill: M48 header combined with tool / units / FMAT, or INCH/METRIC + T01..
    let has_m48 = lines.iter().any(|l| starts_with_word(l, "M48"));
    let has_units = lines
        .iter()
        .any(|l| l.starts_with("INCH") || l.starts_with("METRIC"));
    let has_tool = lines.iter().any(|l| is_excellon_tool_line(l));
    let has_fmat = lines.iter().any(|l| l.starts_with("FMAT,"));
    let first_non_comment = lines.iter().copied().find(|l| !l.starts_with(';'));
    if (has_m48 && (has_units || has_tool || has_fmat))
        || first_non_comment.is_some_and(|l| starts_with_word(l, "M48"))
        || (has_units && has_tool)
    {
        return Some(CadFormat::Drill);
    }

    // ASCII STL (space or tab after `solid`, or bare `solid`)
    if first == "solid" || first.starts_with("solid ") || first.starts_with("solid\t") {
        return Some(CadFormat::Stl);
    }

    // G-code: slicer header comments or unambiguous printer/motion commands
    for &line in &lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with(";flavor")
            || lower.starts_with("; generated by")
            || lower.starts_with(";generated with")
            || lower.starts_with("; prusaslicer")
            || lower.starts_with("; bambustudio")
            || lower.starts_with("; orcaslicer")
            || lower.starts_with("; cura")
        {
            return Some(CadFormat::Gcode);
        }
        if starts_with_word(line, "G28")
            || starts_with_word(line, "M104")
            || starts_with_word(line, "M109")
            || starts_with_word(line, "M140")
            || starts_with_word(line, "M190")
            || is_gcode_motion_line(line)
        {
            return Some(CadFormat::Gcode);
        }
    }

    None
}

fn has_svg_root(mut text: &str) -> bool {
    loop {
        text = text.trim_start();
        let terminator = if text.starts_with("<!--") {
            "-->"
        } else if text.starts_with("<?") {
            "?>"
        } else if text.starts_with("<!DOCTYPE svg") {
            ">"
        } else {
            break;
        };
        let Some((_, rest)) = text.split_once(terminator) else {
            return false;
        };
        text = rest;
    }
    let Some(tag) = text.strip_prefix('<') else {
        return false;
    };
    let Some(end) = tag.find(|c: char| c.is_ascii_whitespace() || matches!(c, '/' | '>')) else {
        return false;
    };
    tag[..end].rsplit(':').next() == Some("svg")
}
