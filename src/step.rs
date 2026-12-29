//! Pure-Rust STEP (ISO-10303-21 AP203 / AP214 / AP242) ingestion, B-Rep curve &
//! surface tessellation, assembly hierarchy & placement transforms, structured
//! metadata extraction, and multi-view engineering sheet rendering.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::{PI, TAU};
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use ab_glyph::FontVec;
use tiny_skia::{Color, Pixmap};

use crate::format::CadFormat;
use crate::geom3d::{
    append_mesh_svg, draw_label, draw_line_2d, draw_rect_fill, draw_rect_stroke,
    layout_title_and_dimensions, rasterize_mesh_into, rasterize_polylines_3d, BBox3, Projection,
    ShadeStyle, TriMesh, Vec3, ViewKind,
};
use crate::metadata::{AssemblyNodeMeta, Attr, Geometry3dMeta, IndexDoc};
use crate::output::{write_raster_page, OutDirs, PageImage};
use crate::render::RenderOpts;

const MAX_PARSE_DEPTH: usize = 64;
const MAX_ASSEMBLY_DEPTH: usize = 32;
const MAX_TEXT_SAMPLES: usize = 60;

/// Subtle engineering palette for multi-part assembly coloring.
const PART_PALETTE: [(u8, u8, u8); 8] = [
    (152, 180, 208), // CAD steel blue
    (168, 192, 176), // anodized sage
    (204, 182, 152), // machined bronze
    (176, 174, 206), // slate lavender
    (160, 194, 206), // cool titanium
    (204, 172, 176), // copper rose
    (184, 194, 162), // olive alloy
    (178, 186, 198), // neutral aluminum
];

// ============================================================================
// 1. ISO-10303-21 STEP Lexer & Parser
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum StepVal {
    Null,
    Derived,
    Bool(bool),
    Enum(String),
    Int(i64),
    Real(f64),
    Str(String),
    Ref(u64),
    List(Vec<StepVal>),
    Typed(String, Box<StepVal>),
}

impl StepVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            StepVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_ref_id(&self) -> Option<u64> {
        match self {
            StepVal::Ref(id) => Some(*id),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            StepVal::Real(v) => Some(*v),
            StepVal::Int(i) => Some(*i as f64),
            StepVal::Typed(_, inner) => inner.as_f64(),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            StepVal::Int(i) => Some(*i),
            StepVal::Real(v) if v.is_finite() => Some(v.round() as i64),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            StepVal::Bool(b) => Some(*b),
            StepVal::Enum(e) if e.eq_ignore_ascii_case("T") => Some(true),
            StepVal::Enum(e) if e.eq_ignore_ascii_case("F") => Some(false),
            _ => None,
        }
    }

    fn as_enum(&self) -> Option<&str> {
        match self {
            StepVal::Enum(e) => Some(e.as_str()),
            StepVal::Bool(true) => Some("T"),
            StepVal::Bool(false) => Some("F"),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[StepVal]> {
        match self {
            StepVal::List(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
enum StepEntity {
    Simple { name: String, args: Vec<StepVal> },
    Complex(Vec<(String, Vec<StepVal>)>),
}

impl StepEntity {
    fn primary_name(&self) -> &str {
        match self {
            StepEntity::Simple { name, .. } => name.as_str(),
            StepEntity::Complex(parts) => {
                // Pick the most informative subtype name for histograms.
                for preferred in [
                    "B_SPLINE_SURFACE_WITH_KNOTS",
                    "B_SPLINE_SURFACE",
                    "B_SPLINE_CURVE_WITH_KNOTS",
                    "B_SPLINE_CURVE",
                    "REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION",
                    "CONVERSION_BASED_UNIT",
                    "SI_UNIT",
                    "GEOMETRIC_REPRESENTATION_CONTEXT",
                ] {
                    if parts.iter().any(|(n, _)| n == preferred) {
                        return preferred;
                    }
                }
                parts.first().map(|(n, _)| n.as_str()).unwrap_or("COMPLEX_ENTITY")
            }
        }
    }

    fn find_sub(&self, target: &str) -> Option<&[StepVal]> {
        match self {
            StepEntity::Simple { name, args } if name == target => Some(args.as_slice()),
            StepEntity::Complex(parts) => parts
                .iter()
                .find(|(n, _)| n == target)
                .map(|(_, args)| args.as_slice()),
            _ => None,
        }
    }

    fn has_sub(&self, target: &str) -> bool {
        self.find_sub(target).is_some()
    }
}

#[derive(Debug, Clone, Default)]
struct StepHeader {
    descriptions: Vec<String>,
    impl_level: String,
    file_name: String,
    timestamp: String,
    authors: Vec<String>,
    organizations: Vec<String>,
    preprocessor: String,
    originating_system: String,
    schemas: Vec<String>,
}

#[derive(Debug, Clone)]
struct StepFile {
    header: StepHeader,
    entities: HashMap<u64, StepEntity>,
    entity_order: Vec<u64>,
}

struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(input: &'a str) -> Self {
        Self { bytes: input.as_bytes(), pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), String> {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos + 1 < self.bytes.len()
                && self.bytes[self.pos] == b'/'
                && self.bytes[self.pos + 1] == b'*'
            {
                self.pos += 2;
                let mut closed = false;
                while self.pos + 1 < self.bytes.len() {
                    if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.pos += 1;
                }
                if !closed {
                    return Err("unterminated /* comment in STEP file".to_string());
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                self.pos += 1;
            } else {
                break;
            }
        }
        String::from_utf8_lossy(&self.bytes[start..self.pos]).to_ascii_uppercase()
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(format!("expected integer at byte {}", self.pos));
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 integer".to_string())?;
        s.parse::<u64>().map_err(|e| format!("invalid integer '{s}': {e}"))
    }

    fn read_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'\'') {
            return Err(format!("expected string at byte {}", self.pos));
        }
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'\'' {
                if self.peek() == Some(b'\'') {
                    out.push(b'\'');
                    self.pos += 1;
                } else {
                    let raw = String::from_utf8_lossy(&out);
                    return Ok(decode_step_string(&raw));
                }
            } else {
                out.push(b);
            }
        }
        Err("unterminated string literal in STEP file".to_string())
    }

    fn read_enum(&mut self) -> Result<StepVal, String> {
        if self.peek() != Some(b'.') {
            return Err(format!("expected enum at byte {}", self.pos));
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'.' {
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Err("unterminated enum literal in STEP file".to_string());
        }
        let raw = String::from_utf8_lossy(&self.bytes[start..self.pos]).to_ascii_uppercase();
        self.pos += 1;
        match raw.as_str() {
            "T" => Ok(StepVal::Bool(true)),
            "F" => Ok(StepVal::Bool(false)),
            _ => Ok(StepVal::Enum(raw)),
        }
    }

    fn read_number(&mut self) -> Result<StepVal, String> {
        let start = self.pos;
        let mut is_real = false;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.peek() == Some(b'.') {
            is_real = true;
            self.pos += 1;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some(b'E' | b'e')) {
            is_real = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 number".to_string())?;
        if is_real {
            let v = s.parse::<f64>().map_err(|e| format!("invalid real '{s}': {e}"))?;
            Ok(StepVal::Real(v))
        } else {
            match s.parse::<i64>() {
                Ok(i) => Ok(StepVal::Int(i)),
                Err(_) => {
                    let v = s.parse::<f64>().map_err(|e| format!("invalid number '{s}': {e}"))?;
                    Ok(StepVal::Real(v))
                }
            }
        }
    }

    fn read_arg_list(&mut self, depth: usize) -> Result<Vec<StepVal>, String> {
        if depth > MAX_PARSE_DEPTH {
            return Err("STEP nesting depth exceeded".to_string());
        }
        self.skip_ws_and_comments()?;
        if self.peek() != Some(b'(') {
            return Err(format!("expected '(' at byte {}", self.pos));
        }
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            match self.peek() {
                None => return Err("unexpected EOF inside argument list".to_string()),
                Some(b')') => {
                    self.pos += 1;
                    break;
                }
                Some(_) => {
                    items.push(self.read_value(depth + 1)?);
                    self.skip_ws_and_comments()?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b')') => {
                            self.pos += 1;
                            break;
                        }
                        other => {
                            return Err(format!(
                                "expected ',' or ')' in STEP list at byte {}, got {:?}",
                                self.pos,
                                other.map(|c| c as char)
                            ));
                        }
                    }
                }
            }
        }
        Ok(items)
    }

    fn read_value(&mut self, depth: usize) -> Result<StepVal, String> {
        if depth > MAX_PARSE_DEPTH {
            return Err("STEP nesting depth exceeded".to_string());
        }
        self.skip_ws_and_comments()?;
        match self.peek() {
            None => Err("unexpected EOF while reading STEP value".to_string()),
            Some(b'$') => {
                self.pos += 1;
                Ok(StepVal::Null)
            }
            Some(b'*') => {
                self.pos += 1;
                Ok(StepVal::Derived)
            }
            Some(b'\'') => Ok(StepVal::Str(self.read_string()?)),
            Some(b'#') => {
                self.pos += 1;
                Ok(StepVal::Ref(self.read_u64()?))
            }
            Some(b'(') => Ok(StepVal::List(self.read_arg_list(depth + 1)?)),
            Some(b'.') => {
                // Distinguish `.ENUM.` from `.5` numeric literal.
                if self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit) {
                    self.read_number()
                } else {
                    self.read_enum()
                }
            }
            Some(b) if b.is_ascii_digit() || b == b'-' || b == b'+' => self.read_number(),
            Some(b) if b.is_ascii_alphabetic() || b == b'_' => {
                let ident = self.read_ident();
                self.skip_ws_and_comments()?;
                if self.peek() == Some(b'(') {
                    let mut args = self.read_arg_list(depth + 1)?;
                    let inner = if args.len() == 1 {
                        args.pop().unwrap()
                    } else {
                        StepVal::List(args)
                    };
                    Ok(StepVal::Typed(ident, Box::new(inner)))
                } else {
                    Ok(StepVal::Enum(ident))
                }
            }
            Some(other) => Err(format!(
                "unexpected byte '{}' (0x{other:02x}) at byte {}",
                other as char, self.pos
            )),
        }
    }

    fn skip_to_semicolon(&mut self) {
        let mut in_str = false;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if in_str {
                if b == b'\'' {
                    if self.peek() == Some(b'\'') {
                        self.pos += 1;
                    } else {
                        in_str = false;
                    }
                }
            } else if b == b'\'' {
                in_str = true;
            } else if b == b'/' && self.peek() == Some(b'*') {
                self.pos += 1;
                while self.pos + 1 < self.bytes.len() {
                    if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                        self.pos += 2;
                        break;
                    }
                    self.pos += 1;
                }
            } else if b == b';' {
                break;
            }
        }
    }
}

/// Decode basic ISO-10303-21 escape sequences (`\X2\XXXX\X0\` UTF-16BE hex) in STEP strings.
fn decode_step_string(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if raw[i..].starts_with("\\X2\\") {
            if let Some(end_rel) = raw[i + 4..].find("\\X0\\") {
                let hex = &raw[i + 4..i + 4 + end_rel];
                let mut units = Vec::new();
                let mut j = 0;
                while j + 4 <= hex.len() {
                    if let Ok(u) = u16::from_str_radix(&hex[j..j + 4], 16) {
                        units.push(u);
                    }
                    j += 4;
                }
                out.push_str(&String::from_utf16_lossy(&units));
                i += 4 + end_rel + 4;
                continue;
            }
        } else if raw[i..].starts_with("\\\\") {
            out.push('\\');
            i += 2;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_step(input: &str) -> Result<StepFile, String> {
    let trimmed = input.trim_start_matches('\u{feff}');
    if trimmed.trim().is_empty() {
        return Err("empty STEP file".to_string());
    }
    let mut sc = Scanner::new(trimmed);
    sc.skip_ws_and_comments()?;
    let magic = sc.read_ident();
    if magic != "ISO-10303-21" {
        return Err(format!("not an ISO-10303-21 STEP file (found '{magic}')"));
    }
    sc.skip_ws_and_comments()?;
    if sc.peek() != Some(b';') {
        return Err("missing ';' after ISO-10303-21".to_string());
    }
    sc.pos += 1;

    let mut header = StepHeader::default();
    let mut entities: HashMap<u64, StepEntity> = HashMap::new();
    let mut entity_order: Vec<u64> = Vec::new();
    let mut saw_data = false;

    while !sc.is_eof() {
        sc.skip_ws_and_comments()?;
        if sc.is_eof() {
            break;
        }
        let section = sc.read_ident();
        sc.skip_ws_and_comments()?;
        if section == "END-ISO-10303-21" {
            break;
        }
        if section == "HEADER" {
            if sc.peek() == Some(b';') {
                sc.pos += 1;
            }
            parse_header_section(&mut sc, &mut header)?;
        } else if section == "DATA" {
            saw_data = true;
            // Optional DATA(...) parameters in Edition 3.
            if sc.peek() == Some(b'(') {
                let _ = sc.read_arg_list(0);
                sc.skip_ws_and_comments()?;
            }
            if sc.peek() == Some(b';') {
                sc.pos += 1;
            }
            parse_data_section(&mut sc, &mut entities, &mut entity_order)?;
        } else if section.is_empty() {
            return Err(format!("unexpected token at byte {}", sc.pos));
        } else {
            // Unknown section: skip until ENDSEC;
            sc.skip_to_semicolon();
        }
    }

    if !saw_data || entities.is_empty() {
        return Err("STEP file contains no DATA entities".to_string());
    }

    Ok(StepFile { header, entities, entity_order })
}

fn parse_header_section(sc: &mut Scanner<'_>, header: &mut StepHeader) -> Result<(), String> {
    while !sc.is_eof() {
        sc.skip_ws_and_comments()?;
        if sc.is_eof() {
            break;
        }
        let name = sc.read_ident();
        sc.skip_ws_and_comments()?;
        if name == "ENDSEC" {
            if sc.peek() == Some(b';') {
                sc.pos += 1;
            }
            return Ok(());
        }
        if name.is_empty() {
            sc.skip_to_semicolon();
            continue;
        }
        let args = if sc.peek() == Some(b'(') {
            sc.read_arg_list(0)?
        } else {
            sc.skip_to_semicolon();
            continue;
        };
        sc.skip_ws_and_comments()?;
        if sc.peek() == Some(b';') {
            sc.pos += 1;
        }
        match name.as_str() {
            "FILE_DESCRIPTION" => {
                if let Some(list) = args.first().and_then(StepVal::as_list) {
                    for v in list {
                        if let Some(s) = v.as_str() {
                            let s = s.trim();
                            if !s.is_empty() {
                                header.descriptions.push(s.to_string());
                            }
                        }
                    }
                }
                if let Some(s) = args.get(1).and_then(StepVal::as_str) {
                    header.impl_level = s.trim().to_string();
                }
            }
            "FILE_NAME" => {
                if let Some(s) = args.first().and_then(StepVal::as_str) {
                    header.file_name = s.trim().to_string();
                }
                if let Some(s) = args.get(1).and_then(StepVal::as_str) {
                    header.timestamp = s.trim().to_string();
                }
                if let Some(list) = args.get(2).and_then(StepVal::as_list) {
                    for v in list {
                        if let Some(s) = v.as_str() {
                            let s = s.trim();
                            if !s.is_empty() {
                                header.authors.push(s.to_string());
                            }
                        }
                    }
                }
                if let Some(list) = args.get(3).and_then(StepVal::as_list) {
                    for v in list {
                        if let Some(s) = v.as_str() {
                            let s = s.trim();
                            if !s.is_empty() {
                                header.organizations.push(s.to_string());
                            }
                        }
                    }
                }
                if let Some(s) = args.get(4).and_then(StepVal::as_str) {
                    header.preprocessor = s.trim().to_string();
                }
                if let Some(s) = args.get(5).and_then(StepVal::as_str) {
                    header.originating_system = s.trim().to_string();
                }
            }
            "FILE_SCHEMA" => {
                if let Some(list) = args.first().and_then(StepVal::as_list) {
                    for v in list {
                        if let Some(s) = v.as_str() {
                            let s = s.trim();
                            if !s.is_empty() {
                                header.schemas.push(s.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_data_section(
    sc: &mut Scanner<'_>,
    entities: &mut HashMap<u64, StepEntity>,
    entity_order: &mut Vec<u64>,
) -> Result<(), String> {
    while !sc.is_eof() {
        sc.skip_ws_and_comments()?;
        if sc.is_eof() {
            break;
        }
        if sc.peek() != Some(b'#') {
            let word = sc.read_ident();
            sc.skip_ws_and_comments()?;
            if word == "ENDSEC" {
                if sc.peek() == Some(b';') {
                    sc.pos += 1;
                }
                return Ok(());
            }
            if word.is_empty() {
                return Err(format!("unexpected character in STEP DATA at byte {}", sc.pos));
            }
            sc.skip_to_semicolon();
            continue;
        }
        sc.pos += 1; // '#'
        let id = sc.read_u64()?;
        sc.skip_ws_and_comments()?;
        if sc.peek() != Some(b'=') {
            return Err(format!("expected '=' after #{id} at byte {}", sc.pos));
        }
        sc.pos += 1;
        sc.skip_ws_and_comments()?;

        let entity = if sc.peek() == Some(b'(') {
            // Complex entity: ( SUBTYPE1(args) SUBTYPE2(args) ... )
            sc.pos += 1;
            let mut subs = Vec::new();
            loop {
                sc.skip_ws_and_comments()?;
                match sc.peek() {
                    None => return Err(format!("unexpected EOF in complex entity #{id}")),
                    Some(b')') => {
                        sc.pos += 1;
                        break;
                    }
                    Some(_) => {
                        let sub_name = sc.read_ident();
                        if sub_name.is_empty() {
                            return Err(format!("invalid complex subtype in #{id}"));
                        }
                        let sub_args = sc.read_arg_list(0)?;
                        subs.push((sub_name, sub_args));
                    }
                }
            }
            StepEntity::Complex(subs)
        } else {
            let name = sc.read_ident();
            if name.is_empty() {
                return Err(format!("expected entity name for #{id}"));
            }
            let args = sc.read_arg_list(0)?;
            StepEntity::Simple { name, args }
        };

        sc.skip_ws_and_comments()?;
        if sc.peek() != Some(b';') {
            return Err(format!("missing ';' after entity #{id} at byte {}", sc.pos));
        }
        sc.pos += 1;

        if entities.insert(id, entity).is_none() {
            entity_order.push(id);
        }
    }
    Ok(())
}

// ============================================================================
// 2. Units & Schema Normalization
// ============================================================================

#[derive(Debug, Clone)]
struct UnitInfo {
    label: String,
    scale_to_mm: f64,
}

impl Default for UnitInfo {
    fn default() -> Self {
        Self { label: "mm".to_string(), scale_to_mm: 1.0 }
    }
}

fn clean_schema_name(raw: &str) -> String {
    let base = raw.split('{').next().unwrap_or(raw).trim();
    if base.is_empty() {
        raw.trim().to_string()
    } else {
        base.to_string()
    }
}

fn si_prefix_to_mm(prefix: Option<&str>) -> (f64, &'static str) {
    match prefix.map(|s| s.to_ascii_uppercase()).as_deref() {
        Some("MILLI") => (1.0, "mm"),
        Some("CENTI") => (10.0, "cm"),
        Some("DECI") => (100.0, "dm"),
        Some("MICRO") => (0.001, "um"),
        Some("NANO") => (1e-6, "nm"),
        Some("KILO") => (1_000_000.0, "km"),
        None | Some("") => (1000.0, "m"),
        _ => (1000.0, "m"),
    }
}

fn resolve_length_unit(file: &StepFile, unit_id: u64, depth: usize) -> Option<UnitInfo> {
    if depth > 8 {
        return None;
    }
    let ent = file.entities.get(&unit_id)?;
    // Conversion-based unit (e.g. INCH, FOOT, MIL)
    if let Some(cbu) = ent.find_sub("CONVERSION_BASED_UNIT") {
        let raw_name = cbu.first().and_then(StepVal::as_str).unwrap_or("").trim();
        let mwu_ref = cbu.get(1).and_then(StepVal::as_ref_id)?;
        let mwu = file.entities.get(&mwu_ref)?;
        let mwu_args = mwu
            .find_sub("LENGTH_MEASURE_WITH_UNIT")
            .or_else(|| mwu.find_sub("MEASURE_WITH_UNIT"))?;
        let factor = mwu_args.first().and_then(StepVal::as_f64)?;
        let base_ref = mwu_args.get(1).and_then(StepVal::as_ref_id)?;
        let base_unit = resolve_length_unit(file, base_ref, depth + 1)?;
        let scale_to_mm = factor * base_unit.scale_to_mm;
        let label = match raw_name.to_ascii_uppercase().as_str() {
            "INCH" | "INCHES" | "IN" => "in".to_string(),
            "FOOT" | "FEET" | "FT" => "ft".to_string(),
            "MIL" | "MILS" => "mil".to_string(),
            "MILLIMETRE" | "MILLIMETER" | "MM" => "mm".to_string(),
            "METRE" | "METER" | "M" => "m".to_string(),
            "" => "mm".to_string(),
            other => other.to_ascii_lowercase(),
        };
        if scale_to_mm.is_finite() && scale_to_mm > 0.0 {
            return Some(UnitInfo { label, scale_to_mm });
        }
    }
    // SI unit
    if let Some(si) = ent.find_sub("SI_UNIT") {
        let prefix = si.first().and_then(StepVal::as_enum);
        let name = si.get(1).and_then(StepVal::as_enum)?;
        if name.eq_ignore_ascii_case("METRE") {
            let (scale_to_mm, label) = si_prefix_to_mm(prefix);
            return Some(UnitInfo { label: label.to_string(), scale_to_mm });
        }
    }
    None
}

fn context_length_unit(file: &StepFile, ctx_id: u64) -> Option<UnitInfo> {
    let ctx = file.entities.get(&ctx_id)?;
    let guac = ctx.find_sub("GLOBAL_UNIT_ASSIGNED_CONTEXT")?;
    let unit_list = guac.first().and_then(StepVal::as_list)?;
    for item in unit_list {
        if let Some(uid) = item.as_ref_id() {
            if let Some(ent) = file.entities.get(&uid) {
                let is_length = ent.has_sub("LENGTH_UNIT")
                    || ent.has_sub("CONVERSION_BASED_UNIT")
                    || ent
                        .find_sub("SI_UNIT")
                        .and_then(|s| s.get(1))
                        .and_then(StepVal::as_enum)
                        .is_some_and(|n| n.eq_ignore_ascii_case("METRE"));
                if is_length {
                    if let Some(u) = resolve_length_unit(file, uid, 0) {
                        return Some(u);
                    }
                }
            }
        }
    }
    None
}

fn detect_primary_unit(file: &StepFile) -> UnitInfo {
    // Prefer units referenced by GLOBAL_UNIT_ASSIGNED_CONTEXT (avoids picking base METRE of INCH conversion).
    for &id in &file.entity_order {
        if let Some(u) = context_length_unit(file, id) {
            return u;
        }
    }
    // Fallback: look for CONVERSION_BASED_UNIT first, then SI_UNIT(.METRE.).
    for &id in &file.entity_order {
        if let Some(ent) = file.entities.get(&id) {
            if ent.has_sub("CONVERSION_BASED_UNIT") {
                if let Some(u) = resolve_length_unit(file, id, 0) {
                    return u;
                }
            }
        }
    }
    for &id in &file.entity_order {
        if let Some(ent) = file.entities.get(&id) {
            if ent.has_sub("LENGTH_UNIT") || ent.has_sub("SI_UNIT") {
                if let Some(u) = resolve_length_unit(file, id, 0) {
                    return u;
                }
            }
        }
    }
    UnitInfo::default()
}

// ============================================================================
// 3. Rigid 3D Transforms & Assembly Graph
// ============================================================================

/// Right-handed rigid 3D transform: `p_out = origin + x * p.x + y * p.y + z * p.z`.
#[derive(Debug, Clone, Copy)]
struct RigidXf {
    origin: Vec3,
    x: Vec3,
    y: Vec3,
    z: Vec3,
}

impl RigidXf {
    const IDENTITY: RigidXf = RigidXf {
        origin: Vec3::ZERO,
        x: Vec3::new(1.0, 0.0, 0.0),
        y: Vec3::new(0.0, 1.0, 0.0),
        z: Vec3::new(0.0, 0.0, 1.0),
    };

    fn from_frame(origin: Vec3, z_hint: Option<Vec3>, x_hint: Option<Vec3>) -> Self {
        let z = z_hint
            .map(Vec3::normalize)
            .filter(|v| v.length_sq() > 1e-12)
            .unwrap_or(Vec3::new(0.0, 0.0, 1.0));
        let mut x = x_hint
            .map(|xh| xh - z * xh.dot(z))
            .map(Vec3::normalize)
            .filter(|v| v.length_sq() > 1e-12)
            .unwrap_or_else(|| {
                let fallback = if z.x.abs() < 0.9 {
                    Vec3::new(1.0, 0.0, 0.0)
                } else {
                    Vec3::new(0.0, 1.0, 0.0)
                };
                (fallback - z * fallback.dot(z)).normalize()
            });
        let y = z.cross(x).normalize();
        x = y.cross(z).normalize();
        Self { origin, x, y, z }
    }

    #[inline]
    fn apply_point(&self, p: Vec3) -> Vec3 {
        self.origin + self.x * p.x + self.y * p.y + self.z * p.z
    }

    #[inline]
    fn apply_dir(&self, v: Vec3) -> Vec3 {
        self.x * v.x + self.y * v.y + self.z * v.z
    }

    /// Inverse rigid transform (R^T, -R^T * t).
    fn inverse(&self) -> Self {
        let ix = Vec3::new(self.x.x, self.y.x, self.z.x);
        let iy = Vec3::new(self.x.y, self.y.y, self.z.y);
        let iz = Vec3::new(self.x.z, self.y.z, self.z.z);
        let orig = Vec3::new(
            -self.origin.dot(self.x),
            -self.origin.dot(self.y),
            -self.origin.dot(self.z),
        );
        Self { origin: orig, x: ix, y: iy, z: iz }
    }

    /// Compose `self * rhs`: apply `rhs` first, then `self`.
    fn compose(&self, rhs: &RigidXf) -> Self {
        Self {
            origin: self.apply_point(rhs.origin),
            x: self.apply_dir(rhs.x),
            y: self.apply_dir(rhs.y),
            z: self.apply_dir(rhs.z),
        }
    }
}

fn read_point3(file: &StepFile, id: u64, scale: f64) -> Option<Vec3> {
    let args = file.entities.get(&id)?.find_sub("CARTESIAN_POINT")?;
    let coords = args.get(1)?.as_list()?;
    if coords.len() < 2 {
        return None;
    }
    let x = coords.first()?.as_f64()? * scale;
    let y = coords.get(1)?.as_f64()? * scale;
    let z = coords.get(2).and_then(StepVal::as_f64).unwrap_or(0.0) * scale;
    let v = Vec3::new(x, y, z);
    v.is_finite().then_some(v)
}

fn read_direction3(file: &StepFile, id: u64) -> Option<Vec3> {
    let args = file.entities.get(&id)?.find_sub("DIRECTION")?;
    let ratios = args.get(1)?.as_list()?;
    if ratios.len() < 2 {
        return None;
    }
    let x = ratios.first()?.as_f64()?;
    let y = ratios.get(1)?.as_f64()?;
    let z = ratios.get(2).and_then(StepVal::as_f64).unwrap_or(0.0);
    let v = Vec3::new(x, y, z).normalize();
    (v.is_finite() && v.length_sq() > 1e-12).then_some(v)
}

fn read_axis2_placement(file: &StepFile, id: u64, scale: f64) -> Option<RigidXf> {
    let ent = file.entities.get(&id)?;
    if let Some(args) = ent.find_sub("AXIS2_PLACEMENT_3D") {
        let origin = args
            .get(1)
            .and_then(StepVal::as_ref_id)
            .and_then(|pid| read_point3(file, pid, scale))
            .unwrap_or(Vec3::ZERO);
        let z = args.get(2).and_then(StepVal::as_ref_id).and_then(|did| read_direction3(file, did));
        let x = args.get(3).and_then(StepVal::as_ref_id).and_then(|did| read_direction3(file, did));
        return Some(RigidXf::from_frame(origin, z, x));
    }
    if let Some(args) = ent.find_sub("AXIS1_PLACEMENT") {
        let origin = args
            .get(1)
            .and_then(StepVal::as_ref_id)
            .and_then(|pid| read_point3(file, pid, scale))
            .unwrap_or(Vec3::ZERO);
        let z = args.get(2).and_then(StepVal::as_ref_id).and_then(|did| read_direction3(file, did));
        return Some(RigidXf::from_frame(origin, z, None));
    }
    None
}

fn read_vertex_point(file: &StepFile, id: u64, scale: f64) -> Option<Vec3> {
    let args = file.entities.get(&id)?.find_sub("VERTEX_POINT")?;
    let pid = args.get(1)?.as_ref_id()?;
    read_point3(file, pid, scale)
}

#[derive(Debug, Clone)]
struct ProductInfo {
    part_id: String,
    name: String,
}

#[derive(Debug, Clone)]
struct ShapeRepInfo {
    items: Vec<u64>,
    scale_to_mm: f64,
}

#[derive(Debug, Clone)]
struct RepLink {
    parent_rep: u64,
    child_rep: u64,
    xf: RigidXf,
}

#[derive(Debug, Clone)]
struct AssemblyInfo {
    parts: Vec<String>,
    nodes: Vec<AssemblyNodeMeta>,
    nauo_count: usize,
    shape_reps: HashMap<u64, ShapeRepInfo>,
    shape_rep_order: Vec<u64>,
    rep_to_product_name: HashMap<u64, String>,
    rep_links: Vec<RepLink>,
}

fn is_shape_rep_entity(ent: &StepEntity) -> Option<(&[StepVal], u64)> {
    for rep_type in [
        "ADVANCED_BREP_SHAPE_REPRESENTATION",
        "MANIFOLD_SURFACE_SHAPE_REPRESENTATION",
        "FACETED_BREP_SHAPE_REPRESENTATION",
        "GEOMETRICALLY_BOUNDED_SURFACE_SHAPE_REPRESENTATION",
        "GEOMETRICALLY_BOUNDED_WIREFRAME_SHAPE_REPRESENTATION",
        "SHAPE_REPRESENTATION",
    ] {
        if let Some(args) = ent.find_sub(rep_type) {
            if let (Some(items), Some(ctx)) = (
                args.get(1).and_then(StepVal::as_list),
                args.get(2).and_then(StepVal::as_ref_id),
            ) {
                return Some((items, ctx));
            }
        }
    }
    None
}

fn extract_assembly(file: &StepFile, default_scale: f64) -> AssemblyInfo {
    // 1. Products
    let mut products: HashMap<u64, ProductInfo> = HashMap::new();
    let mut product_order: Vec<u64> = Vec::new();
    for &id in &file.entity_order {
        if let Some(args) = file.entities.get(&id).and_then(|e| e.find_sub("PRODUCT")) {
            let pid = args.first().and_then(StepVal::as_str).unwrap_or("").trim().to_string();
            let pname = args.get(1).and_then(StepVal::as_str).unwrap_or("").trim().to_string();
            let display = if !pname.is_empty() {
                pname
            } else if !pid.is_empty() {
                pid.clone()
            } else {
                format!("part_{id}")
            };
            products.insert(id, ProductInfo { part_id: pid, name: display });
            product_order.push(id);
        }
    }

    // 2. PRODUCT_DEFINITION_FORMATION(_WITH_SPECIFIED_SOURCE) -> PRODUCT
    let mut pdf_to_prod: HashMap<u64, u64> = HashMap::new();
    for &id in &file.entity_order {
        if let Some(ent) = file.entities.get(&id) {
            if let Some(args) = ent
                .find_sub("PRODUCT_DEFINITION_FORMATION")
                .or_else(|| ent.find_sub("PRODUCT_DEFINITION_FORMATION_WITH_SPECIFIED_SOURCE"))
            {
                if let Some(prod_id) = args.get(2).and_then(StepVal::as_ref_id) {
                    pdf_to_prod.insert(id, prod_id);
                }
            }
        }
    }

    // 3. PRODUCT_DEFINITION -> PRODUCT
    let mut pd_to_prod: HashMap<u64, u64> = HashMap::new();
    for &id in &file.entity_order {
        if let Some(args) = file.entities.get(&id).and_then(|e| e.find_sub("PRODUCT_DEFINITION")) {
            if let Some(pdf_id) = args.get(2).and_then(StepVal::as_ref_id) {
                if let Some(&prod_id) = pdf_to_prod.get(&pdf_id) {
                    pd_to_prod.insert(id, prod_id);
                }
            }
        }
    }

    // 4. PRODUCT_DEFINITION_SHAPE -> target (either PRODUCT_DEFINITION or NAUO)
    let mut pds_to_def: HashMap<u64, u64> = HashMap::new();
    for &id in &file.entity_order {
        if let Some(args) =
            file.entities.get(&id).and_then(|e| e.find_sub("PRODUCT_DEFINITION_SHAPE"))
        {
            if let Some(def_id) = args.get(2).and_then(StepVal::as_ref_id) {
                pds_to_def.insert(id, def_id);
            }
        }
    }

    // 5. All SHAPE_REPRESENTATIONs (and subtypes)
    let mut shape_reps: HashMap<u64, ShapeRepInfo> = HashMap::new();
    let mut shape_rep_order: Vec<u64> = Vec::new();
    for &id in &file.entity_order {
        if let Some(ent) = file.entities.get(&id) {
            if let Some((items_val, ctx_id)) = is_shape_rep_entity(ent) {
                let items: Vec<u64> = items_val.iter().filter_map(StepVal::as_ref_id).collect();
                let scale_to_mm =
                    context_length_unit(file, ctx_id).map(|u| u.scale_to_mm).unwrap_or(default_scale);
                shape_reps.insert(id, ShapeRepInfo { items, scale_to_mm });
                shape_rep_order.push(id);
            }
        }
    }

    // 6. SHAPE_DEFINITION_REPRESENTATION: maps PD <-> ShapeRep
    let mut pd_to_reps: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut rep_to_pd: HashMap<u64, u64> = HashMap::new();
    let mut rep_to_product_name: HashMap<u64, String> = HashMap::new();
    for &id in &file.entity_order {
        if let Some(args) =
            file.entities.get(&id).and_then(|e| e.find_sub("SHAPE_DEFINITION_REPRESENTATION"))
        {
            if let (Some(def_ref), Some(rep_id)) =
                (args.first().and_then(StepVal::as_ref_id), args.get(1).and_then(StepVal::as_ref_id))
            {
                let pd_id = pds_to_def.get(&def_ref).copied().unwrap_or(def_ref);
                pd_to_reps.entry(pd_id).or_default().push(rep_id);
                rep_to_pd.insert(rep_id, pd_id);
                if let Some(&prod_id) = pd_to_prod.get(&pd_id) {
                    if let Some(prod) = products.get(&prod_id) {
                        rep_to_product_name.insert(rep_id, prod.name.clone());
                    }
                }
            }
        }
    }

    // 7. NEXT_ASSEMBLY_USAGE_OCCURRENCE (parent_pd -> child_pd)
    let mut nauos: HashMap<u64, (u64, u64)> = HashMap::new();
    let mut prod_children: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut child_prod_set: HashSet<u64> = HashSet::new();
    for &id in &file.entity_order {
        if let Some(args) = file
            .entities
            .get(&id)
            .and_then(|e| e.find_sub("NEXT_ASSEMBLY_USAGE_OCCURRENCE"))
        {
            if let (Some(parent_pd), Some(child_pd)) =
                (args.get(3).and_then(StepVal::as_ref_id), args.get(4).and_then(StepVal::as_ref_id))
            {
                nauos.insert(id, (parent_pd, child_pd));
                if let (Some(&p_prod), Some(&c_prod)) =
                    (pd_to_prod.get(&parent_pd), pd_to_prod.get(&child_pd))
                {
                    prod_children.entry(p_prod).or_default().push(c_prod);
                    child_prod_set.insert(c_prod);
                }
            }
        }
    }

    // 8. CONTEXT_DEPENDENT_SHAPE_REPRESENTATION & REPRESENTATION_RELATIONSHIP links
    let mut rep_links: Vec<RepLink> = Vec::new();
    let mut seen_rel_ids: HashSet<u64> = HashSet::new();

    for &id in &file.entity_order {
        if let Some(args) = file
            .entities
            .get(&id)
            .and_then(|e| e.find_sub("CONTEXT_DEPENDENT_SHAPE_REPRESENTATION"))
        {
            let Some(rel_id) = args.first().and_then(StepVal::as_ref_id) else { continue };
            let pds_id = args.get(1).and_then(StepVal::as_ref_id);
            let nauo_pair = pds_id
                .and_then(|pid| pds_to_def.get(&pid).copied())
                .and_then(|nid| nauos.get(&nid).copied());
            seen_rel_ids.insert(rel_id);
            if let Some(link) =
                resolve_rep_relationship(file, rel_id, nauo_pair, &rep_to_pd, &shape_reps, default_scale)
            {
                rep_links.push(link);
            }
        }
    }

    // Also handle standalone SHAPE_REPRESENTATION_RELATIONSHIP / RRWT not wrapped in CDSR.
    for &id in &file.entity_order {
        if seen_rel_ids.contains(&id) {
            continue;
        }
        if let Some(ent) = file.entities.get(&id) {
            let has_rel = ent.has_sub("REPRESENTATION_RELATIONSHIP")
                || ent.has_sub("SHAPE_REPRESENTATION_RELATIONSHIP");
            if has_rel {
                if let Some(link) =
                    resolve_rep_relationship(file, id, None, &rep_to_pd, &shape_reps, default_scale)
                {
                    rep_links.push(link);
                }
            }
        }
    }

    // Also handle MAPPED_ITEM inside SHAPE_REPRESENTATIONs.
    for &rep_id in &shape_rep_order {
        let Some(rep) = shape_reps.get(&rep_id) else { continue };
        for &item_id in &rep.items {
            if let Some(mi) = file.entities.get(&item_id).and_then(|e| e.find_sub("MAPPED_ITEM")) {
                let Some(src_id) = mi.get(1).and_then(StepVal::as_ref_id) else { continue };
                let Some(tgt_id) = mi.get(2).and_then(StepVal::as_ref_id) else { continue };
                if let Some(rm) =
                    file.entities.get(&src_id).and_then(|e| e.find_sub("REPRESENTATION_MAP"))
                {
                    let Some(orig_id) = rm.first().and_then(StepVal::as_ref_id) else { continue };
                    let Some(mapped_rep) = rm.get(1).and_then(StepVal::as_ref_id) else { continue };
                    let child_scale =
                        shape_reps.get(&mapped_rep).map(|r| r.scale_to_mm).unwrap_or(rep.scale_to_mm);
                    let t_orig = read_axis2_placement(file, orig_id, child_scale)
                        .unwrap_or(RigidXf::IDENTITY);
                    let t_tgt = read_axis2_placement(file, tgt_id, rep.scale_to_mm)
                        .unwrap_or(RigidXf::IDENTITY);
                    let xf = t_tgt.compose(&t_orig.inverse());
                    rep_links.push(RepLink { parent_rep: rep_id, child_rep: mapped_rep, xf });
                }
            }
        }
    }

    // 9. Compute total instance counts per product from root products down the NAUO tree.
    let mut instance_counts: HashMap<u64, usize> = HashMap::new();
    let root_prods: Vec<u64> =
        product_order.iter().copied().filter(|pid| !child_prod_set.contains(pid)).collect();
    let roots = if root_prods.is_empty() { product_order.clone() } else { root_prods };
    for root in roots {
        let mut stack_guard = HashSet::new();
        accumulate_instances(root, 1, &prod_children, &mut instance_counts, &mut stack_guard, 0);
    }

    let mut parts: Vec<String> = Vec::new();
    let mut seen_parts: HashSet<String> = HashSet::new();
    let mut nodes: Vec<AssemblyNodeMeta> = Vec::new();
    for &prod_id in &product_order {
        let Some(p) = products.get(&prod_id) else { continue };
        if seen_parts.insert(p.name.clone()) {
            parts.push(p.name.clone());
        }
        let mut children_names: Vec<String> = Vec::new();
        let mut seen_child: HashSet<String> = HashSet::new();
        if let Some(cids) = prod_children.get(&prod_id) {
            for &cid in cids {
                if let Some(cp) = products.get(&cid) {
                    if seen_child.insert(cp.name.clone()) {
                        children_names.push(cp.name.clone());
                    }
                }
            }
        }
        nodes.push(AssemblyNodeMeta {
            name: p.name.clone(),
            part_id: (!p.part_id.is_empty()).then(|| p.part_id.clone()),
            children: children_names,
            instance_count: instance_counts.get(&prod_id).copied().unwrap_or(1),
        });
    }

    AssemblyInfo {
        parts,
        nodes,
        nauo_count: nauos.len(),
        shape_reps,
        shape_rep_order,
        rep_to_product_name,
        rep_links,
    }
}

fn accumulate_instances(
    prod_id: u64,
    mult: usize,
    children: &HashMap<u64, Vec<u64>>,
    counts: &mut HashMap<u64, usize>,
    visiting: &mut HashSet<u64>,
    depth: usize,
) {
    if depth > MAX_ASSEMBLY_DEPTH || !visiting.insert(prod_id) {
        return;
    }
    *counts.entry(prod_id).or_insert(0) += mult;
    if let Some(kids) = children.get(&prod_id) {
        for &kid in kids {
            accumulate_instances(kid, mult, children, counts, visiting, depth + 1);
        }
    }
    visiting.remove(&prod_id);
}

fn resolve_rep_relationship(
    file: &StepFile,
    rel_id: u64,
    nauo_pair: Option<(u64, u64)>,
    rep_to_pd: &HashMap<u64, u64>,
    shape_reps: &HashMap<u64, ShapeRepInfo>,
    default_scale: f64,
) -> Option<RepLink> {
    let ent = file.entities.get(&rel_id)?;
    let rr = ent
        .find_sub("REPRESENTATION_RELATIONSHIP")
        .or_else(|| ent.find_sub("SHAPE_REPRESENTATION_RELATIONSHIP"))?;
    let rep_1 = rr.get(2)?.as_ref_id()?;
    let rep_2 = rr.get(3)?.as_ref_id()?;
    if !shape_reps.contains_key(&rep_1) || !shape_reps.contains_key(&rep_2) {
        return None;
    }

    let idt_pair = ent
        .find_sub("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION")
        .and_then(|a| a.first())
        .and_then(StepVal::as_ref_id)
        .and_then(|tid| file.entities.get(&tid))
        .and_then(|te| te.find_sub("ITEM_DEFINED_TRANSFORMATION"))
        .and_then(|ia| Some((ia.get(2)?.as_ref_id()?, ia.get(3)?.as_ref_id()?)));

    // Determine which of (rep_1, rep_2) is child and which is parent.
    let rep1_is_child = if let Some((parent_pd, child_pd)) = nauo_pair {
        rep_to_pd.get(&rep_1) == Some(&child_pd)
            || rep_to_pd.get(&rep_2) == Some(&parent_pd)
            || (rep_to_pd.get(&rep_1) != Some(&parent_pd) && rep_to_pd.get(&rep_2) != Some(&child_pd))
    } else if let Some((item_1, item_2)) = idt_pair {
        // Check which representation holds the non-identity placement or check items ownership.
        let r1_has_1 = shape_reps.get(&rep_1).is_some_and(|r| r.items.contains(&item_1));
        let r2_has_2 = shape_reps.get(&rep_2).is_some_and(|r| r.items.contains(&item_2));
        if r1_has_1 && r2_has_2 {
            // In STEP AP214/OpenCASCADE, rep_1 is child and rep_2 is parent.
            // Prefer making the representation with fewer solids (an assembly node) the parent.
            let r1_solid = rep_has_brep(file, &shape_reps[&rep_1]);
            let r2_solid = rep_has_brep(file, &shape_reps[&rep_2]);
            r1_solid || !r2_solid
        } else {
            true
        }
    } else {
        // Non-transform SHAPE_REPRESENTATION_RELATIONSHIP (e.g., ADVANCED_BREP -> SHAPE_REPRESENTATION).
        let r1_solid = rep_has_brep(file, &shape_reps[&rep_1]);
        let r2_solid = rep_has_brep(file, &shape_reps[&rep_2]);
        r1_solid || !r2_solid
    };

    let (child_rep, parent_rep) = if rep1_is_child { (rep_1, rep_2) } else { (rep_2, rep_1) };
    let child_scale = shape_reps.get(&child_rep).map(|r| r.scale_to_mm).unwrap_or(default_scale);
    let parent_scale = shape_reps.get(&parent_rep).map(|r| r.scale_to_mm).unwrap_or(default_scale);

    let xf = if let Some((item_1, item_2)) = idt_pair {
        if rep1_is_child {
            let t_from = read_axis2_placement(file, item_1, child_scale).unwrap_or(RigidXf::IDENTITY);
            let t_to = read_axis2_placement(file, item_2, parent_scale).unwrap_or(RigidXf::IDENTITY);
            t_to.compose(&t_from.inverse())
        } else {
            let t_to = read_axis2_placement(file, item_1, parent_scale).unwrap_or(RigidXf::IDENTITY);
            let t_from = read_axis2_placement(file, item_2, child_scale).unwrap_or(RigidXf::IDENTITY);
            t_to.compose(&t_from.inverse())
        }
    } else {
        RigidXf::IDENTITY
    };

    Some(RepLink { parent_rep, child_rep, xf })
}

fn rep_has_brep(file: &StepFile, rep: &ShapeRepInfo) -> bool {
    rep.items.iter().any(|id| {
        file.entities.get(id).is_some_and(|e| {
            e.has_sub("MANIFOLD_SOLID_BREP")
                || e.has_sub("BREP_WITH_VOIDS")
                || e.has_sub("FACETED_BREP")
                || e.has_sub("SHELL_BASED_SURFACE_MODEL")
                || e.has_sub("OPEN_SHELL")
                || e.has_sub("CLOSED_SHELL")
        })
    })
}

// ============================================================================
// 4. B-Spline (NURBS) Curve & Surface Evaluation
// ============================================================================

fn expand_knots(mults: &[usize], knots: &[f64]) -> Vec<f64> {
    let mut out = Vec::new();
    for (&m, &k) in mults.iter().zip(knots.iter()) {
        for _ in 0..m.min(32) {
            out.push(k);
        }
    }
    out
}

fn uniform_clamped_knots(n_ctrl: usize, degree: usize) -> Vec<f64> {
    let n_knots = n_ctrl + degree + 1;
    let mut knots = Vec::with_capacity(n_knots);
    let inner = n_ctrl.saturating_sub(degree);
    knots.resize(degree + 1, 0.0);
    for i in 1..inner {
        knots.push(i as f64 / inner as f64);
    }
    knots.resize(knots.len() + degree + 1, 1.0);
    knots
}

/// Evaluate non-zero B-spline basis functions `N_{i,p}(t)` (returns `(span, Vec<f64>)` of length `p + 1`).
fn bspline_basis(n_ctrl: usize, degree: usize, knots: &[f64], t_raw: f64) -> Option<(usize, Vec<f64>)> {
    if n_ctrl == 0 || degree >= n_ctrl || knots.len() != n_ctrl + degree + 1 {
        return None;
    }
    let t_min = knots[degree];
    let t_max = knots[n_ctrl];
    if !t_min.is_finite() || !t_max.is_finite() || (t_max - t_min).abs() < 1e-15 {
        return None;
    }
    let t = t_raw.clamp(t_min, t_max);

    let span = if (t - t_max).abs() <= 1e-12 {
        n_ctrl - 1
    } else {
        let mut lo = degree;
        let mut hi = n_ctrl;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if t < knots[mid] {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        lo
    };

    let mut n = vec![0.0_f64; degree + 1];
    let mut left = vec![0.0_f64; degree + 1];
    let mut right = vec![0.0_f64; degree + 1];
    n[0] = 1.0;

    for j in 1..=degree {
        left[j] = t - knots[span + 1 - j];
        right[j] = knots[span + j] - t;
        let mut saved = 0.0;
        for r in 0..j {
            let denom = right[r + 1] + left[j - r];
            let temp = if denom.abs() > 1e-15 { n[r] / denom } else { 0.0 };
            n[r] = saved + right[r + 1] * temp;
            saved = left[j - r] * temp;
        }
        n[j] = saved;
    }

    Some((span, n))
}

fn eval_bspline_curve(
    ctrl: &[Vec3],
    weights: Option<&[f64]>,
    degree: usize,
    knots: &[f64],
    t: f64,
) -> Option<Vec3> {
    let (span, basis) = bspline_basis(ctrl.len(), degree, knots, t)?;
    let mut sum = Vec3::ZERO;
    let mut w_sum = 0.0;
    for (j, &bj) in basis.iter().enumerate() {
        let idx = span + j - degree;
        let p = *ctrl.get(idx)?;
        let w = weights.and_then(|ws| ws.get(idx).copied()).unwrap_or(1.0);
        let bw = bj * w;
        sum = sum + p * bw;
        w_sum += bw;
    }
    if w_sum.abs() > 1e-15 {
        Some(sum * (1.0 / w_sum))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_bspline_surface(
    grid: &[Vec<Vec3>],
    weights: Option<&[Vec<f64>]>,
    u_deg: usize,
    v_deg: usize,
    u_knots: &[f64],
    v_knots: &[f64],
    u: f64,
    v: f64,
) -> Option<Vec3> {
    let nu = grid.len();
    let nv = grid.first()?.len();
    let (u_span, bu) = bspline_basis(nu, u_deg, u_knots, u)?;
    let (v_span, bv) = bspline_basis(nv, v_deg, v_knots, v)?;
    let mut sum = Vec3::ZERO;
    let mut w_sum = 0.0;
    for (iu, &bui) in bu.iter().enumerate() {
        let ui = u_span + iu - u_deg;
        let row = grid.get(ui)?;
        for (iv, &bvj) in bv.iter().enumerate() {
            let vi = v_span + iv - v_deg;
            let p = *row.get(vi)?;
            let w = weights
                .and_then(|wg| wg.get(ui))
                .and_then(|wr| wr.get(vi))
                .copied()
                .unwrap_or(1.0);
            let bw = bui * bvj * w;
            sum = sum + p * bw;
            w_sum += bw;
        }
    }
    if w_sum.abs() > 1e-15 {
        Some(sum * (1.0 / w_sum))
    } else {
        None
    }
}

// ============================================================================
// 5. Curve Tessellation
// ============================================================================

fn dedup_polyline(pts: Vec<Vec3>, eps: f64) -> Vec<Vec3> {
    let mut out: Vec<Vec3> = Vec::with_capacity(pts.len());
    for p in pts {
        if !p.is_finite() {
            continue;
        }
        if out.last().is_some_and(|prev| (*prev - p).length() <= eps) {
            continue;
        }
        out.push(p);
    }
    out
}

fn tessellate_edge_curve(file: &StepFile, edge_id: u64, scale: f64) -> Option<Vec<Vec3>> {
    let args = file.entities.get(&edge_id)?.find_sub("EDGE_CURVE")?;
    let start_ref = args.get(1)?.as_ref_id()?;
    let end_ref = args.get(2)?.as_ref_id()?;
    let curve_ref = args.get(3)?.as_ref_id()?;
    let same_sense = args.get(4).and_then(StepVal::as_bool).unwrap_or(true);

    let start_pt = read_vertex_point(file, start_ref, scale)?;
    let end_pt = read_vertex_point(file, end_ref, scale)?;
    let is_closed_edge = start_ref == end_ref || (start_pt - end_pt).length() < 1e-5;

    let pts = tessellate_curve_geometry(
        file,
        curve_ref,
        start_pt,
        end_pt,
        is_closed_edge,
        same_sense,
        scale,
        0,
    );
    let cleaned = dedup_polyline(pts, 1e-7);
    if cleaned.len() >= 2 {
        Some(cleaned)
    } else if (start_pt - end_pt).length() > 1e-7 {
        Some(vec![start_pt, end_pt])
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn tessellate_curve_geometry(
    file: &StepFile,
    curve_id: u64,
    start_pt: Vec3,
    end_pt: Vec3,
    is_closed: bool,
    same_sense: bool,
    scale: f64,
    depth: usize,
) -> Vec<Vec3> {
    if depth > 8 {
        return vec![start_pt, end_pt];
    }
    let Some(ent) = file.entities.get(&curve_id) else {
        return vec![start_pt, end_pt];
    };

    // Unwrap SURFACE_CURVE / SEAM_CURVE / INTERSECTION_CURVE -> 3D curve ref
    for wrapper in ["SURFACE_CURVE", "SEAM_CURVE", "INTERSECTION_CURVE"] {
        if let Some(args) = ent.find_sub(wrapper) {
            if let Some(c3d) = args.get(1).and_then(StepVal::as_ref_id) {
                return tessellate_curve_geometry(
                    file,
                    c3d,
                    start_pt,
                    end_pt,
                    is_closed,
                    same_sense,
                    scale,
                    depth + 1,
                );
            }
        }
    }

    // LINE
    if ent.has_sub("LINE") {
        return vec![start_pt, end_pt];
    }

    // CIRCLE
    if let Some(args) = ent.find_sub("CIRCLE") {
        if let (Some(ax_ref), Some(radius)) =
            (args.get(1).and_then(StepVal::as_ref_id), args.get(2).and_then(StepVal::as_f64))
        {
            let r = radius * scale;
            if r > 1e-9 {
                if let Some(xf) = read_axis2_placement(file, ax_ref, scale) {
                    return sample_conic_arc(&xf, r, r, start_pt, end_pt, is_closed, same_sense);
                }
            }
        }
        return vec![start_pt, end_pt];
    }

    // ELLIPSE
    if let Some(args) = ent.find_sub("ELLIPSE") {
        if let (Some(ax_ref), Some(r1), Some(r2)) = (
            args.get(1).and_then(StepVal::as_ref_id),
            args.get(2).and_then(StepVal::as_f64),
            args.get(3).and_then(StepVal::as_f64),
        ) {
            let a = r1 * scale;
            let b = r2 * scale;
            if a > 1e-9 && b > 1e-9 {
                if let Some(xf) = read_axis2_placement(file, ax_ref, scale) {
                    return sample_conic_arc(&xf, a, b, start_pt, end_pt, is_closed, same_sense);
                }
            }
        }
        return vec![start_pt, end_pt];
    }

    // B_SPLINE_CURVE_WITH_KNOTS (Simple or Complex)
    if let Some(pts) = tessellate_bspline_curve_entity(file, ent, start_pt, end_pt, scale) {
        return pts;
    }

    // POLYLINE
    if let Some(args) = ent.find_sub("POLYLINE") {
        if let Some(list) = args.get(1).and_then(StepVal::as_list) {
            let pts: Vec<Vec3> = list
                .iter()
                .filter_map(StepVal::as_ref_id)
                .filter_map(|pid| read_point3(file, pid, scale))
                .collect();
            if pts.len() >= 2 {
                return pts;
            }
        }
    }

    vec![start_pt, end_pt]
}

fn sample_conic_arc(
    xf: &RigidXf,
    a: f64,
    b: f64,
    start_pt: Vec3,
    end_pt: Vec3,
    is_closed: bool,
    same_sense: bool,
) -> Vec<Vec3> {
    let d0 = start_pt - xf.origin;
    let d1 = end_pt - xf.origin;
    let a0 = (d0.dot(xf.y) / b).atan2(d0.dot(xf.x) / a);
    let a1 = (d1.dot(xf.y) / b).atan2(d1.dot(xf.x) / a);

    let delta = if is_closed {
        if same_sense { TAU } else { -TAU }
    } else if same_sense {
        let mut d = (a1 - a0).rem_euclid(TAU);
        if d < 1e-6 {
            d = TAU;
        }
        d
    } else {
        let mut d = -((a0 - a1).rem_euclid(TAU));
        if d.abs() < 1e-6 {
            d = -TAU;
        }
        d
    };

    let segs = ((delta.abs() / TAU) * 32.0).ceil().clamp(4.0, 48.0) as usize;
    let mut out = Vec::with_capacity(segs + 1);
    out.push(start_pt);
    for i in 1..segs {
        let ang = a0 + delta * (i as f64 / segs as f64);
        let p = xf.origin + xf.x * (a * ang.cos()) + xf.y * (b * ang.sin());
        out.push(p);
    }
    out.push(if is_closed { start_pt } else { end_pt });
    out
}

fn tessellate_bspline_curve_entity(
    file: &StepFile,
    ent: &StepEntity,
    start_pt: Vec3,
    end_pt: Vec3,
    scale: f64,
) -> Option<Vec<Vec3>> {
    let (degree, ctrl_vals, mult_vals, knot_vals) = match ent {
        StepEntity::Simple { name, args } if name == "B_SPLINE_CURVE_WITH_KNOTS" => {
            let deg = args.get(1)?.as_i64()?.max(1) as usize;
            let ctrl = args.get(2)?.as_list()?;
            let mults = args.get(6).and_then(StepVal::as_list);
            let knots = args.get(7).and_then(StepVal::as_list);
            (deg, ctrl, mults, knots)
        }
        StepEntity::Complex(_) => {
            let bsc = ent.find_sub("B_SPLINE_CURVE")?;
            let deg = bsc.first()?.as_i64()?.max(1) as usize;
            let ctrl = bsc.get(1)?.as_list()?;
            let bsk = ent.find_sub("B_SPLINE_CURVE_WITH_KNOTS");
            let mults = bsk.and_then(|a| a.first()).and_then(StepVal::as_list);
            let knots = bsk.and_then(|a| a.get(1)).and_then(StepVal::as_list);
            (deg, ctrl, mults, knots)
        }
        _ => return None,
    };

    let ctrl: Vec<Vec3> = ctrl_vals
        .iter()
        .filter_map(StepVal::as_ref_id)
        .filter_map(|pid| read_point3(file, pid, scale))
        .collect();
    if ctrl.len() < 2 {
        return None;
    }

    let weights: Option<Vec<f64>> = ent
        .find_sub("RATIONAL_B_SPLINE_CURVE")
        .and_then(|a| a.first())
        .and_then(StepVal::as_list)
        .map(|wl| wl.iter().filter_map(StepVal::as_f64).collect::<Vec<f64>>())
        .filter(|w| w.len() == ctrl.len());

    let expanded_knots = match (mult_vals, knot_vals) {
        (Some(mv), Some(kv)) => {
            let mults: Vec<usize> = mv.iter().filter_map(StepVal::as_i64).map(|x| x.max(0) as usize).collect();
            let knots: Vec<f64> = kv.iter().filter_map(StepVal::as_f64).collect();
            expand_knots(&mults, &knots)
        }
        _ => uniform_clamped_knots(ctrl.len(), degree.min(ctrl.len() - 1)),
    };

    let mut sampled = Vec::new();
    let deg = degree.min(ctrl.len() - 1);
    if expanded_knots.len() == ctrl.len() + deg + 1 {
        let t_min = expanded_knots[deg];
        let t_max = expanded_knots[ctrl.len()];
        let steps = (ctrl.len() * 3).clamp(12, 32);
        for i in 0..=steps {
            let t = t_min + (t_max - t_min) * (i as f64 / steps as f64);
            if let Some(p) = eval_bspline_curve(&ctrl, weights.as_deref(), deg, &expanded_knots, t) {
                sampled.push(p);
            }
        }
    }
    if sampled.len() < 2 {
        sampled = ctrl;
    }

    // Align sampled curve direction with start_pt -> end_pt.
    let fwd_err = (sampled[0] - start_pt).length() + (*sampled.last().unwrap() - end_pt).length();
    let rev_err = (sampled[0] - end_pt).length() + (*sampled.last().unwrap() - start_pt).length();
    if rev_err < fwd_err {
        sampled.reverse();
    }
    if let Some(first) = sampled.first_mut() {
        if (*first - start_pt).length() < 1e-2 {
            *first = start_pt;
        }
    }
    if let Some(last) = sampled.last_mut() {
        if (*last - end_pt).length() < 1e-2 {
            *last = end_pt;
        }
    }
    Some(sampled)
}

// ============================================================================
// 6. 2D Polygon Ear-Clipping with Hole Bridging
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct Pt2 {
    x: f64,
    y: f64,
    v3: Vec3,
}

fn signed_area_2d(poly: &[Pt2]) -> f64 {
    let n = poly.len();
    if n < 3 {
        return 0.0;
    }
    let mut a = 0.0;
    for i in 0..n {
        let p = poly[i];
        let q = poly[(i + 1) % n];
        a += p.x * q.y - q.x * p.y;
    }
    0.5 * a
}

#[inline]
fn cross_2d(a: Pt2, b: Pt2, c: Pt2) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn point_in_tri_2d(p: Pt2, a: Pt2, b: Pt2, c: Pt2) -> bool {
    let c1 = cross_2d(a, b, p);
    let c2 = cross_2d(b, c, p);
    let c3 = cross_2d(c, a, p);
    c1 >= -1e-10 && c2 >= -1e-10 && c3 >= -1e-10
}

fn clean_ring_2d(mut ring: Vec<Pt2>) -> Vec<Pt2> {
    if ring.len() >= 2 {
        let first = ring[0];
        let last = *ring.last().unwrap();
        if (first.x - last.x).hypot(first.y - last.y) < 1e-7 {
            ring.pop();
        }
    }
    let mut out: Vec<Pt2> = Vec::with_capacity(ring.len());
    for p in ring {
        if out
            .last()
            .is_some_and(|q| (p.x - q.x).hypot(p.y - q.y) < 1e-7)
        {
            continue;
        }
        out.push(p);
    }
    if out.len() >= 2 {
        let f = out[0];
        let l = *out.last().unwrap();
        if (f.x - l.x).hypot(f.y - l.y) < 1e-7 {
            out.pop();
        }
    }
    out
}

/// Bridge CW hole polygons into a CCW outer polygon using the standard rightmost-vertex ray method.
fn bridge_holes_2d(mut outer: Vec<Pt2>, mut holes: Vec<Vec<Pt2>>) -> Vec<Pt2> {
    if signed_area_2d(&outer) < 0.0 {
        outer.reverse();
    }
    holes.retain(|h| h.len() >= 3 && signed_area_2d(h).abs() > 1e-12);
    for h in &mut holes {
        if signed_area_2d(h) > 0.0 {
            h.reverse(); // holes must be CW
        }
    }
    // Sort holes by descending max X so each bridge only hits already-merged rings to the right.
    holes.sort_by(|a, b| {
        let ax = a.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
        let bx = b.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
        bx.total_cmp(&ax)
    });

    for hole in holes {
        let Some((h_idx, &m)) = hole
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.x.total_cmp(&b.x))
        else {
            continue;
        };

        // Cast ray +X from `m` to find closest intersection with an edge of `outer`.
        let n = outer.len();
        let mut best_t = f64::INFINITY;
        let mut best_edge_end: Option<usize> = None;
        let mut hit_pt = m;

        for i in 0..n {
            let a = outer[i];
            let b = outer[(i + 1) % n];
            // Only consider edges where the ray enters from inside (a.y <= m.y <= b.y or vice versa).
            if (a.y > m.y) == (b.y > m.y) {
                continue;
            }
            let dy = b.y - a.y;
            if dy.abs() < 1e-14 {
                continue;
            }
            let frac = (m.y - a.y) / dy;
            let ix = a.x + frac * (b.x - a.x);
            let t = ix - m.x;
            if t >= -1e-9 && t < best_t {
                best_t = t;
                hit_pt = Pt2 { x: ix, y: m.y, v3: m.v3 };
                // Pick the endpoint with larger X.
                best_edge_end = Some(if a.x >= b.x { i } else { (i + 1) % n });
            }
        }

        let target_idx = if let Some(mut p_idx) = best_edge_end {
            // Check if any reflex vertex of `outer` lies inside triangle (m, hit_pt, outer[p_idx]).
            let p = outer[p_idx];
            let mut best_angle = f64::INFINITY;
            let mut best_dist = f64::INFINITY;
            let mut override_idx = None;
            let tri_ccw = cross_2d(m, hit_pt, p) >= 0.0;
            for (k, &v) in outer.iter().enumerate() {
                if k == p_idx {
                    continue;
                }
                let prev = outer[(k + n - 1) % n];
                let next = outer[(k + 1) % n];
                if cross_2d(prev, v, next) >= 0.0 {
                    continue; // convex, not reflex
                }
                let inside = if tri_ccw {
                    point_in_tri_2d(v, m, hit_pt, p)
                } else {
                    point_in_tri_2d(v, m, p, hit_pt)
                };
                if inside && v.x >= m.x - 1e-9 {
                    let ang = (v.y - m.y).abs().atan2((v.x - m.x).max(1e-12));
                    let dist = (v.x - m.x).hypot(v.y - m.y);
                    if ang < best_angle - 1e-9 || ((ang - best_angle).abs() <= 1e-9 && dist < best_dist)
                    {
                        best_angle = ang;
                        best_dist = dist;
                        override_idx = Some(k);
                    }
                }
            }
            if let Some(k) = override_idx {
                p_idx = k;
            }
            p_idx
        } else {
            // Fallback: closest outer vertex to `m`.
            outer
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let da = (a.x - m.x).hypot(a.y - m.y);
                    let db = (b.x - m.x).hypot(b.y - m.y);
                    da.total_cmp(&db)
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        };

        // Splice hole into outer at `target_idx`: outer[0..=target_idx], hole[h_idx..], hole[..=h_idx], outer[target_idx..]
        let mut merged = Vec::with_capacity(outer.len() + hole.len() + 2);
        merged.extend_from_slice(&outer[..=target_idx]);
        for k in 0..hole.len() {
            merged.push(hole[(h_idx + k) % hole.len()]);
        }
        merged.push(hole[h_idx]);
        merged.extend_from_slice(&outer[target_idx..]);
        outer = merged;
    }

    outer
}

/// Triangulate a simple (possibly non-convex, hole-bridged) CCW 2D polygon via ear clipping.
fn ear_clip_2d(poly: &[Pt2]) -> Vec<[Vec3; 3]> {
    let n = poly.len();
    if n < 3 {
        return Vec::new();
    }
    if n == 3 {
        return vec![[poly[0].v3, poly[1].v3, poly[2].v3]];
    }

    let mut idx: Vec<usize> = (0..n).collect();
    if signed_area_2d(poly) < 0.0 {
        idx.reverse();
    }

    let mut tris = Vec::with_capacity(n - 2);
    let mut guard = n * n + 8;

    while idx.len() > 3 && guard > 0 {
        guard -= 1;
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let i_prev = idx[(i + m - 1) % m];
            let i_curr = idx[i];
            let i_next = idx[(i + 1) % m];
            let a = poly[i_prev];
            let b = poly[i_curr];
            let c = poly[i_next];

            let area2 = cross_2d(a, b, c);
            if area2 <= 1e-12 {
                continue;
            }
            let mut has_inside = false;
            for &other in &idx {
                if other == i_prev || other == i_curr || other == i_next {
                    continue;
                }
                let p = poly[other];
                // Skip coincident bridge duplicates
                if (p.x - a.x).hypot(p.y - a.y) < 1e-9
                    || (p.x - b.x).hypot(p.y - b.y) < 1e-9
                    || (p.x - c.x).hypot(p.y - c.y) < 1e-9
                {
                    continue;
                }
                if point_in_tri_2d(p, a, b, c) {
                    has_inside = true;
                    break;
                }
            }
            if !has_inside {
                tris.push([a.v3, b.v3, c.v3]);
                idx.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            // Degenerate/collinear vertex cleanup: clip the most convex / smallest-area corner.
            let mut best = 0usize;
            let mut best_area = f64::NEG_INFINITY;
            for i in 0..m {
                let a = poly[idx[(i + m - 1) % m]];
                let b = poly[idx[i]];
                let c = poly[idx[(i + 1) % m]];
                let area2 = cross_2d(a, b, c);
                if area2 > best_area {
                    best_area = area2;
                    best = i;
                }
            }
            let a = poly[idx[(best + m - 1) % m]];
            let b = poly[idx[best]];
            let c = poly[idx[(best + 1) % m]];
            if best_area.abs() > 1e-12 {
                tris.push([a.v3, b.v3, c.v3]);
            }
            idx.remove(best);
        }
    }

    if idx.len() == 3 {
        tris.push([poly[idx[0]].v3, poly[idx[1]].v3, poly[idx[2]].v3]);
    }
    tris
}

// ============================================================================
// 7. B-Rep Face & Solid Tessellation
// ============================================================================

struct FaceLoop {
    is_outer: bool,
    points: Vec<Vec3>,
}

fn read_face_loops(
    file: &StepFile,
    bound_refs: &[u64],
    scale: f64,
    edge_cache: &mut HashMap<u64, Vec<Vec3>>,
    all_edges_out: &mut Vec<Vec<Vec3>>,
    emitted_edges: &mut HashSet<u64>,
) -> Vec<FaceLoop> {
    let mut loops = Vec::new();
    for &bid in bound_refs {
        let Some(bent) = file.entities.get(&bid) else { continue };
        let (is_outer, args) = if let Some(a) = bent.find_sub("FACE_OUTER_BOUND") {
            (true, a)
        } else if let Some(a) = bent.find_sub("FACE_BOUND") {
            (false, a)
        } else {
            continue;
        };
        let Some(loop_ref) = args.get(1).and_then(StepVal::as_ref_id) else { continue };
        let bound_orient = args.get(2).and_then(StepVal::as_bool).unwrap_or(true);

        let Some(el_args) = file.entities.get(&loop_ref).and_then(|e| e.find_sub("EDGE_LOOP")) else {
            continue;
        };
        let Some(oe_list) = el_args.get(1).and_then(StepVal::as_list) else { continue };

        let mut loop_pts: Vec<Vec3> = Vec::new();
        for oe_val in oe_list {
            let Some(oe_id) = oe_val.as_ref_id() else { continue };
            let Some(oe_args) = file.entities.get(&oe_id).and_then(|e| e.find_sub("ORIENTED_EDGE"))
            else {
                continue;
            };
            let Some(ec_id) = oe_args.get(3).and_then(StepVal::as_ref_id) else { continue };
            let oe_orient = oe_args.get(4).and_then(StepVal::as_bool).unwrap_or(true);

            let edge_pts = edge_cache
                .entry(ec_id)
                .or_insert_with(|| tessellate_edge_curve(file, ec_id, scale).unwrap_or_default())
                .clone();
            if edge_pts.len() < 2 {
                continue;
            }
            if emitted_edges.insert(ec_id) {
                all_edges_out.push(edge_pts.clone());
            }

            let oriented: Vec<Vec3> = if oe_orient {
                edge_pts
            } else {
                edge_pts.into_iter().rev().collect()
            };
            for (i, p) in oriented.into_iter().enumerate() {
                if i == 0 && loop_pts.last().is_some_and(|prev| (*prev - p).length() < 1e-5) {
                    continue;
                }
                loop_pts.push(p);
            }
        }
        if !bound_orient {
            loop_pts.reverse();
        }
        let cleaned = dedup_polyline(loop_pts, 1e-6);
        if cleaned.len() >= 3 {
            loops.push(FaceLoop { is_outer, points: cleaned });
        }
    }
    loops
}

fn push_oriented_tri(mesh: &mut TriMesh, a: Vec3, b: Vec3, c: Vec3, desired_normal: Vec3) {
    let n = (b - a).cross(c - a);
    if n.length_sq() < 1e-16 {
        return;
    }
    if desired_normal.length_sq() > 1e-12 && n.dot(desired_normal) < 0.0 {
        mesh.push_raw_triangle(a, c, b);
    } else {
        mesh.push_raw_triangle(a, b, c);
    }
}

fn tessellate_planar_face(
    loops: &[FaceLoop],
    frame: &RigidXf,
    same_sense: bool,
    mesh: &mut TriMesh,
) {
    if loops.is_empty() {
        return;
    }
    let project_loop = |pts: &[Vec3]| -> Vec<Pt2> {
        let raw: Vec<Pt2> = pts
            .iter()
            .map(|&p| {
                let d = p - frame.origin;
                Pt2 { x: d.dot(frame.x), y: d.dot(frame.y), v3: p }
            })
            .collect();
        clean_ring_2d(raw)
    };

    let projected: Vec<(bool, f64, Vec<Pt2>)> = loops
        .iter()
        .map(|l| {
            let ring = project_loop(&l.points);
            let area = signed_area_2d(&ring).abs();
            (l.is_outer, area, ring)
        })
        .filter(|(_, _, r)| r.len() >= 3)
        .collect();

    if projected.is_empty() {
        return;
    }

    // OpenCASCADE often tags BOTH outer and inner bounds as FACE_BOUND (is_outer = false),
    // so pick the explicit FACE_OUTER_BOUND if unique, else the loop with the largest 2D area.
    let explicit_outers: Vec<usize> = projected
        .iter()
        .enumerate()
        .filter_map(|(i, (is_o, _, _))| is_o.then_some(i))
        .collect();
    let outer_idx = if explicit_outers.len() == 1 {
        explicit_outers[0]
    } else {
        projected
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
            .unwrap_or(0)
    };

    let outer = projected[outer_idx].2.clone();
    let holes: Vec<Vec<Pt2>> = projected
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != outer_idx)
        .map(|(_, (_, _, r))| r.clone())
        .collect();

    let combined = if holes.is_empty() { outer } else { bridge_holes_2d(outer, holes) };
    let desired_n = if same_sense { frame.z } else { -frame.z };
    for [a, b, c] in ear_clip_2d(&combined) {
        push_oriented_tri(mesh, a, b, c, desired_n);
    }
}

/// Unwrap periodic angle `theta` along a loop so consecutive steps have `|d_theta| <= PI`.
fn unwrap_angles(angles: &[f64]) -> Vec<f64> {
    if angles.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(angles.len());
    out.push(angles[0]);
    for &a in &angles[1..] {
        let prev = *out.last().unwrap();
        let mut diff = (a - prev) % TAU;
        if diff > PI {
            diff -= TAU;
        } else if diff < -PI {
            diff += TAU;
        }
        out.push(prev + diff);
    }
    out
}

/// Triangulate a parametric revolution surface (`u` = periodic angle around Z, `v` = axial/profile param).
#[allow(clippy::too_many_arguments)]
fn tessellate_parametric_surface<F, G, N>(
    loops: &[FaceLoop],
    same_sense: bool,
    v_periodic: bool,
    to_uv: F,
    eval_3d: G,
    eval_normal: N,
    max_du: f64,
    max_dv: f64,
    mesh: &mut TriMesh,
) where
    F: Fn(Vec3) -> (f64, f64),
    G: Fn(f64, f64) -> Vec3,
    N: Fn(f64, f64) -> Vec3,
{
    if loops.is_empty() {
        return;
    }

    // Unwrap each loop in (u, v).
    struct UvLoop {
        is_outer: bool,
        du_total: f64,
        pts: Vec<(f64, f64)>,
    }
    let mut uv_loops: Vec<UvLoop> = Vec::new();
    for l in loops {
        let raw_uv: Vec<(f64, f64)> = l.points.iter().map(|&p| to_uv(p)).collect();
        let raw_u: Vec<f64> = raw_uv.iter().map(|&(u, _)| u).collect();
        let raw_v: Vec<f64> = raw_uv.iter().map(|&(_, v)| v).collect();
        let unwrapped_u = unwrap_angles(&raw_u);
        let unwrapped_v = if v_periodic { unwrap_angles(&raw_v) } else { raw_v };
        let pts: Vec<(f64, f64)> = unwrapped_u.into_iter().zip(unwrapped_v).collect();
        let du_total = if pts.len() >= 2 {
            // Check closure jump from last to first to detect full-revolution loop.
            let mut close_d = (raw_u[0] - *raw_u.last().unwrap()) % TAU;
            if close_d > PI {
                close_d -= TAU;
            } else if close_d < -PI {
                close_d += TAU;
            }
            (pts.last().unwrap().0 - pts[0].0 + close_d).abs()
        } else {
            0.0
        };
        uv_loops.push(UvLoop { is_outer: l.is_outer, du_total, pts });
    }

    // Case 1: Two full-revolution boundary loops (e.g., cylinder/cone/torus band between two circles).
    let full_loops: Vec<&Vec<(f64, f64)>> = uv_loops
        .iter()
        .filter(|l| l.du_total > 1.75 * PI)
        .map(|l| &l.pts)
        .collect();
    if full_loops.len() >= 2 {
        let mut loop_vs: Vec<f64> = full_loops
            .iter()
            .map(|pts| pts.iter().map(|&(_, v)| v).sum::<f64>() / pts.len().max(1) as f64)
            .collect();
        loop_vs.sort_by(f64::total_cmp);
        let v0 = loop_vs[0];
        let mut v1 = *loop_vs.last().unwrap();
        if v_periodic {
            let mut dv = (v1 - v0) % TAU;
            if dv > PI {
                dv -= TAU;
            } else if dv < -PI {
                dv += TAU;
            }
            v1 = v0 + dv;
        }
        if (v1 - v0).abs() > 1e-7 {
            let nu = ((TAU / max_du).ceil() as usize).clamp(16, 40);
            let nv = (((v1 - v0).abs() / max_dv).ceil() as usize).clamp(1, 16);
            emit_parametric_grid(0.0, TAU, v0, v1, nu, nv, same_sense, &eval_3d, &eval_normal, mesh);
            return;
        }
    }

    // Case 2: Standard trimmed patch in (u, v) space -> ear-clip + subdivide large (du, dv) triangles.
    let mut rings_2d: Vec<(bool, f64, Vec<Pt2>)> = Vec::new();
    for uv_loop in &uv_loops {
        let ring: Vec<Pt2> = uv_loop
            .pts
            .iter()
            .map(|&(u, v)| Pt2 { x: u, y: v, v3: Vec3::new(u, v, 0.0) })
            .collect();
        let ring = clean_ring_2d(ring);
        let area = signed_area_2d(&ring).abs();
        if ring.len() >= 3 && area > 1e-10 {
            rings_2d.push((uv_loop.is_outer, area, ring));
        }
    }

    if rings_2d.is_empty() {
        // Fallback: build grid directly from overall (u, v) bounds of all points.
        let mut u_min = f64::INFINITY;
        let mut u_max = f64::NEG_INFINITY;
        let mut v_min = f64::INFINITY;
        let mut v_max = f64::NEG_INFINITY;
        for uv_loop in &uv_loops {
            for &(u, v) in &uv_loop.pts {
                u_min = u_min.min(u);
                u_max = u_max.max(u);
                v_min = v_min.min(v);
                v_max = v_max.max(v);
            }
        }
        if (u_max - u_min) > 1e-6 && (v_max - v_min) > 1e-6 {
            let nu = (((u_max - u_min) / max_du).ceil() as usize).clamp(4, 36);
            let nv = (((v_max - v_min) / max_dv).ceil() as usize).clamp(1, 16);
            emit_parametric_grid(u_min, u_max, v_min, v_max, nu, nv, same_sense, &eval_3d, &eval_normal, mesh);
        }
        return;
    }

    let outer_idx = rings_2d
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
        .unwrap_or(0);

    let outer = rings_2d[outer_idx].2.clone();
    let holes: Vec<Vec<Pt2>> = rings_2d
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != outer_idx)
        .map(|(_, (_, _, r))| r.clone())
        .collect();

    // Check if the outer loop is a clean axis-aligned rectangle in (u, v) with no holes
    // (covers 95% of cylindrical/conical/toroidal faces in SolidWorks and STEP!).
    if holes.is_empty() {
        let mut u_min = f64::INFINITY;
        let mut u_max = f64::NEG_INFINITY;
        let mut v_min = f64::INFINITY;
        let mut v_max = f64::NEG_INFINITY;
        for p in &outer {
            u_min = u_min.min(p.x);
            u_max = u_max.max(p.x);
            v_min = v_min.min(p.y);
            v_max = v_max.max(p.y);
        }
        let rect_area = (u_max - u_min) * (v_max - v_min);
        let poly_area = signed_area_2d(&outer).abs();
        if rect_area > 1e-9 && (poly_area - rect_area).abs() / rect_area < 0.02 {
            let nu = (((u_max - u_min) / max_du).ceil() as usize).clamp(4, 36);
            let nv = (((v_max - v_min) / max_dv).ceil() as usize).clamp(1, 16);
            emit_parametric_grid(u_min, u_max, v_min, v_max, nu, nv, same_sense, &eval_3d, &eval_normal, mesh);
            return;
        }
    }

    // General trimmed parametric face: ear-clip in (u, v) + longest-edge subdivision.
    let combined = if holes.is_empty() { outer } else { bridge_holes_2d(outer, holes) };
    let uv_tris = ear_clip_2d(&combined);
    let mut work: Vec<([(f64, f64); 3], u8)> = uv_tris
        .into_iter()
        .map(|[a, b, c]| ([(a.x, a.y), (b.x, b.y), (c.x, c.y)], 0))
        .collect();

    while let Some(([p0, p1, p2], depth)) = work.pop() {
        let e01 = ((p1.0 - p0.0).abs() / max_du).max((p1.1 - p0.1).abs() / max_dv);
        let e12 = ((p2.0 - p1.0).abs() / max_du).max((p2.1 - p1.1).abs() / max_dv);
        let e20 = ((p0.0 - p2.0).abs() / max_du).max((p0.1 - p2.1).abs() / max_dv);
        let max_e = e01.max(e12).max(e20);
        if max_e > 1.15 && depth < 6 {
            if e01 >= e12 && e01 >= e20 {
                let mid = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
                work.push(([p0, mid, p2], depth + 1));
                work.push(([mid, p1, p2], depth + 1));
            } else if e12 >= e20 {
                let mid = (0.5 * (p1.0 + p2.0), 0.5 * (p1.1 + p2.1));
                work.push(([p0, p1, mid], depth + 1));
                work.push(([p0, mid, p2], depth + 1));
            } else {
                let mid = (0.5 * (p2.0 + p0.0), 0.5 * (p2.1 + p0.1));
                work.push(([p0, p1, mid], depth + 1));
                work.push(([mid, p1, p2], depth + 1));
            }
        } else {
            let a = eval_3d(p0.0, p0.1);
            let b = eval_3d(p1.0, p1.1);
            let c = eval_3d(p2.0, p2.1);
            let uc = (p0.0 + p1.0 + p2.0) / 3.0;
            let vc = (p0.1 + p1.1 + p2.1) / 3.0;
            let mut n = eval_normal(uc, vc);
            if !same_sense {
                n = -n;
            }
            push_oriented_tri(mesh, a, b, c, n);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_parametric_grid<G, N>(
    u0: f64,
    u1: f64,
    v0: f64,
    v1: f64,
    nu: usize,
    nv: usize,
    same_sense: bool,
    eval_3d: &G,
    eval_normal: &N,
    mesh: &mut TriMesh,
) where
    G: Fn(f64, f64) -> Vec3,
    N: Fn(f64, f64) -> Vec3,
{
    for iu in 0..nu {
        let ua = u0 + (u1 - u0) * (iu as f64 / nu as f64);
        let ub = u0 + (u1 - u0) * ((iu + 1) as f64 / nu as f64);
        let um = 0.5 * (ua + ub);
        for iv in 0..nv {
            let va = v0 + (v1 - v0) * (iv as f64 / nv as f64);
            let vb = v0 + (v1 - v0) * ((iv + 1) as f64 / nv as f64);
            let vm = 0.5 * (va + vb);
            let p00 = eval_3d(ua, va);
            let p10 = eval_3d(ub, va);
            let p11 = eval_3d(ub, vb);
            let p01 = eval_3d(ua, vb);
            let mut n = eval_normal(um, vm);
            if !same_sense {
                n = -n;
            }
            push_oriented_tri(mesh, p00, p10, p11, n);
            push_oriented_tri(mesh, p00, p11, p01, n);
        }
    }
}

fn tessellate_bspline_surface_entity(
    file: &StepFile,
    ent: &StepEntity,
    same_sense: bool,
    scale: f64,
    mesh: &mut TriMesh,
) -> bool {
    let (u_deg, v_deg, grid_vals, u_mults_val, v_mults_val, u_knots_val, v_knots_val) = match ent {
        StepEntity::Simple { name, args } if name == "B_SPLINE_SURFACE_WITH_KNOTS" => {
            let Some(ud) = args.get(1).and_then(StepVal::as_i64) else { return false };
            let Some(vd) = args.get(2).and_then(StepVal::as_i64) else { return false };
            let Some(gv) = args.get(3).and_then(StepVal::as_list) else { return false };
            (
                ud.max(1) as usize,
                vd.max(1) as usize,
                gv,
                args.get(8).and_then(StepVal::as_list),
                args.get(9).and_then(StepVal::as_list),
                args.get(10).and_then(StepVal::as_list),
                args.get(11).and_then(StepVal::as_list),
            )
        }
        StepEntity::Complex(_) => {
            let Some(bss) = ent.find_sub("B_SPLINE_SURFACE") else { return false };
            let Some(ud) = bss.first().and_then(StepVal::as_i64) else { return false };
            let Some(vd) = bss.get(1).and_then(StepVal::as_i64) else { return false };
            let Some(gv) = bss.get(2).and_then(StepVal::as_list) else { return false };
            let bsk = ent.find_sub("B_SPLINE_SURFACE_WITH_KNOTS");
            (
                ud.max(1) as usize,
                vd.max(1) as usize,
                gv,
                bsk.and_then(|a| a.first()).and_then(StepVal::as_list),
                bsk.and_then(|a| a.get(1)).and_then(StepVal::as_list),
                bsk.and_then(|a| a.get(2)).and_then(StepVal::as_list),
                bsk.and_then(|a| a.get(3)).and_then(StepVal::as_list),
            )
        }
        _ => return false,
    };

    let mut grid: Vec<Vec<Vec3>> = Vec::with_capacity(grid_vals.len());
    for row_v in grid_vals {
        let Some(rlist) = row_v.as_list() else { return false };
        let row: Vec<Vec3> = rlist
            .iter()
            .filter_map(StepVal::as_ref_id)
            .filter_map(|pid| read_point3(file, pid, scale))
            .collect();
        if row.len() < 2 {
            return false;
        }
        grid.push(row);
    }
    if grid.len() < 2 {
        return false;
    }
    let nu_ctrl = grid.len();
    let nv_ctrl = grid[0].len();
    if grid.iter().any(|r| r.len() != nv_ctrl) {
        return false;
    }

    let weights: Option<Vec<Vec<f64>>> = ent
        .find_sub("RATIONAL_B_SPLINE_SURFACE")
        .and_then(|a| a.first())
        .and_then(StepVal::as_list)
        .and_then(|rows| {
            let mut wg = Vec::with_capacity(rows.len());
            for rv in rows {
                let rl = rv.as_list()?;
                let r: Vec<f64> = rl.iter().filter_map(StepVal::as_f64).collect();
                if r.len() != nv_ctrl {
                    return None;
                }
                wg.push(r);
            }
            (wg.len() == nu_ctrl).then_some(wg)
        });

    let u_deg = u_deg.min(nu_ctrl - 1);
    let v_deg = v_deg.min(nv_ctrl - 1);
    let u_knots = match (u_mults_val, u_knots_val) {
        (Some(mv), Some(kv)) => {
            let ms: Vec<usize> = mv.iter().filter_map(StepVal::as_i64).map(|x| x.max(0) as usize).collect();
            let ks: Vec<f64> = kv.iter().filter_map(StepVal::as_f64).collect();
            let ex = expand_knots(&ms, &ks);
            if ex.len() == nu_ctrl + u_deg + 1 { ex } else { uniform_clamped_knots(nu_ctrl, u_deg) }
        }
        _ => uniform_clamped_knots(nu_ctrl, u_deg),
    };
    let v_knots = match (v_mults_val, v_knots_val) {
        (Some(mv), Some(kv)) => {
            let ms: Vec<usize> = mv.iter().filter_map(StepVal::as_i64).map(|x| x.max(0) as usize).collect();
            let ks: Vec<f64> = kv.iter().filter_map(StepVal::as_f64).collect();
            let ex = expand_knots(&ms, &ks);
            if ex.len() == nv_ctrl + v_deg + 1 { ex } else { uniform_clamped_knots(nv_ctrl, v_deg) }
        }
        _ => uniform_clamped_knots(nv_ctrl, v_deg),
    };

    let u_min = u_knots[u_deg];
    let u_max = u_knots[nu_ctrl];
    let v_min = v_knots[v_deg];
    let v_max = v_knots[nv_ctrl];

    let nu_steps = if u_deg == 1 && nu_ctrl == 2 { 2 } else { (nu_ctrl * 3).clamp(4, 16) };
    let nv_steps = if v_deg == 1 && nv_ctrl == 2 { 2 } else { (nv_ctrl * 3).clamp(4, 16) };

    let mut pts = vec![vec![Vec3::ZERO; nv_steps + 1]; nu_steps + 1];
    for iu in 0..=nu_steps {
        let u = u_min + (u_max - u_min) * (iu as f64 / nu_steps as f64);
        for iv in 0..=nv_steps {
            let v = v_min + (v_max - v_min) * (iv as f64 / nv_steps as f64);
            let p = eval_bspline_surface(
                &grid,
                weights.as_deref(),
                u_deg,
                v_deg,
                &u_knots,
                &v_knots,
                u,
                v,
            )
            .unwrap_or(grid[iu.min(nu_ctrl - 1)][iv.min(nv_ctrl - 1)]);
            pts[iu][iv] = p;
        }
    }

    for iu in 0..nu_steps {
        for iv in 0..nv_steps {
            let p00 = pts[iu][iv];
            let p10 = pts[iu + 1][iv];
            let p11 = pts[iu + 1][iv + 1];
            let p01 = pts[iu][iv + 1];
            if same_sense {
                mesh.push_raw_triangle(p00, p10, p11);
                mesh.push_raw_triangle(p00, p11, p01);
            } else {
                mesh.push_raw_triangle(p00, p11, p10);
                mesh.push_raw_triangle(p00, p01, p11);
            }
        }
    }
    true
}

fn newell_frame(pts: &[Vec3]) -> RigidXf {
    let mut n = Vec3::ZERO;
    let mut c = Vec3::ZERO;
    let m = pts.len();
    for i in 0..m {
        let p = pts[i];
        let q = pts[(i + 1) % m];
        c = c + p;
        n.x += (p.y - q.y) * (p.z + q.z);
        n.y += (p.z - q.z) * (p.x + q.x);
        n.z += (p.x - q.x) * (p.y + q.y);
    }
    if m > 0 {
        c = c * (1.0 / m as f64);
    }
    RigidXf::from_frame(c, Some(n), None)
}

fn tessellate_face(
    file: &StepFile,
    face_id: u64,
    scale: f64,
    edge_cache: &mut HashMap<u64, Vec<Vec3>>,
    edges_out: &mut Vec<Vec<Vec3>>,
    emitted_edges: &mut HashSet<u64>,
    mesh: &mut TriMesh,
) {
    let Some(fent) = file.entities.get(&face_id) else { return };
    let args = match fent
        .find_sub("ADVANCED_FACE")
        .or_else(|| fent.find_sub("FACE_SURFACE"))
    {
        Some(a) => a,
        None => return,
    };
    let Some(bounds_val) = args.get(1).and_then(StepVal::as_list) else { return };
    let bound_refs: Vec<u64> = bounds_val.iter().filter_map(StepVal::as_ref_id).collect();
    let surf_ref = args.get(2).and_then(StepVal::as_ref_id);
    let same_sense = args.get(3).and_then(StepVal::as_bool).unwrap_or(true);

    let loops = read_face_loops(file, &bound_refs, scale, edge_cache, edges_out, emitted_edges);

    let Some(surf_id) = surf_ref else {
        if let Some(first) = loops.first() {
            let f = newell_frame(&first.points);
            tessellate_planar_face(&loops, &f, same_sense, mesh);
        }
        return;
    };
    let Some(sent) = file.entities.get(&surf_id) else { return };

    // 1. PLANE
    if let Some(p_args) = sent.find_sub("PLANE") {
        let frame = p_args
            .get(1)
            .and_then(StepVal::as_ref_id)
            .and_then(|ax| read_axis2_placement(file, ax, scale))
            .unwrap_or_else(|| {
                loops.first().map(|l| newell_frame(&l.points)).unwrap_or(RigidXf::IDENTITY)
            });
        tessellate_planar_face(&loops, &frame, same_sense, mesh);
        return;
    }

    // 2. CYLINDRICAL_SURFACE(name, axis2_ref, radius)
    if let Some(c_args) = sent.find_sub("CYLINDRICAL_SURFACE") {
        if let (Some(ax_ref), Some(radius)) =
            (c_args.get(1).and_then(StepVal::as_ref_id), c_args.get(2).and_then(StepVal::as_f64))
        {
            let r = radius * scale;
            if r > 1e-9 {
                if let Some(xf) = read_axis2_placement(file, ax_ref, scale) {
                    tessellate_parametric_surface(
                        &loops,
                        same_sense,
                        false,
                        |p| {
                            let d = p - xf.origin;
                            let u = d.dot(xf.y).atan2(d.dot(xf.x));
                            let v = d.dot(xf.z);
                            (u, v)
                        },
                        |u, v| xf.origin + (xf.x * u.cos() + xf.y * u.sin()) * r + xf.z * v,
                        |u, _| xf.x * u.cos() + xf.y * u.sin(),
                        PI / 14.0,
                        (r * 100.0).max(1e6), // straight along cylinder axis
                        mesh,
                    );
                    return;
                }
            }
        }
    }

    // 3. CONICAL_SURFACE(name, axis2_ref, radius, semi_angle)
    if let Some(c_args) = sent.find_sub("CONICAL_SURFACE") {
        if let (Some(ax_ref), Some(radius), Some(semi_angle)) = (
            c_args.get(1).and_then(StepVal::as_ref_id),
            c_args.get(2).and_then(StepVal::as_f64),
            c_args.get(3).and_then(StepVal::as_f64),
        ) {
            let r0 = radius * scale;
            if let Some(xf) = read_axis2_placement(file, ax_ref, scale) {
                let tan_a = semi_angle.tan();
                let cos_a = semi_angle.cos();
                let sin_a = semi_angle.sin();
                tessellate_parametric_surface(
                    &loops,
                    same_sense,
                    false,
                    |p| {
                        let d = p - xf.origin;
                        let u = d.dot(xf.y).atan2(d.dot(xf.x));
                        let v = d.dot(xf.z);
                        (u, v)
                    },
                    |u, v| {
                        let r = (r0 + v * tan_a).max(0.0);
                        xf.origin + (xf.x * u.cos() + xf.y * u.sin()) * r + xf.z * v
                    },
                    |u, _| ((xf.x * u.cos() + xf.y * u.sin()) * cos_a - xf.z * sin_a).normalize(),
                    PI / 14.0,
                    (r0.abs() * 100.0).max(1e6),
                    mesh,
                );
                return;
            }
        }
    }

    // 4. TOROIDAL_SURFACE(name, axis2_ref, major_radius, minor_radius)
    if let Some(t_args) = sent.find_sub("TOROIDAL_SURFACE") {
        if let (Some(ax_ref), Some(r_maj), Some(r_min)) = (
            t_args.get(1).and_then(StepVal::as_ref_id),
            t_args.get(2).and_then(StepVal::as_f64),
            t_args.get(3).and_then(StepVal::as_f64),
        ) {
            let big_r = r_maj * scale;
            let small_r = r_min * scale;
            if small_r > 1e-9 {
                if let Some(xf) = read_axis2_placement(file, ax_ref, scale) {
                    tessellate_parametric_surface(
                        &loops,
                        same_sense,
                        true,
                        |p| {
                            let d = p - xf.origin;
                            let dx = d.dot(xf.x);
                            let dy = d.dot(xf.y);
                            let dz = d.dot(xf.z);
                            let u = dy.atan2(dx);
                            let rho = dx.hypot(dy);
                            let v = dz.atan2(rho - big_r);
                            (u, v)
                        },
                        |u, v| {
                            let radial = xf.x * u.cos() + xf.y * u.sin();
                            xf.origin + radial * (big_r + small_r * v.cos()) + xf.z * (small_r * v.sin())
                        },
                        |u, v| {
                            let radial = xf.x * u.cos() + xf.y * u.sin();
                            (radial * v.cos() + xf.z * v.sin()).normalize()
                        },
                        PI / 12.0,
                        PI / 8.0,
                        mesh,
                    );
                    return;
                }
            }
        }
    }

    // 5. SPHERICAL_SURFACE(name, axis2_ref, radius)
    if let Some(s_args) = sent.find_sub("SPHERICAL_SURFACE") {
        if let (Some(ax_ref), Some(radius)) =
            (s_args.get(1).and_then(StepVal::as_ref_id), s_args.get(2).and_then(StepVal::as_f64))
        {
            let r = radius * scale;
            if r > 1e-9 {
                if let Some(xf) = read_axis2_placement(file, ax_ref, scale) {
                    tessellate_parametric_surface(
                        &loops,
                        same_sense,
                        false,
                        |p| {
                            let d = (p - xf.origin).normalize();
                            let u = d.dot(xf.y).atan2(d.dot(xf.x));
                            let v = d.dot(xf.z).clamp(-1.0, 1.0).asin();
                            (u, v)
                        },
                        |u, v| {
                            let cv = v.cos();
                            xf.origin
                                + (xf.x * (u.cos() * cv) + xf.y * (u.sin() * cv) + xf.z * v.sin())
                                    * r
                        },
                        |u, v| {
                            let cv = v.cos();
                            (xf.x * (u.cos() * cv) + xf.y * (u.sin() * cv) + xf.z * v.sin())
                                .normalize()
                        },
                        PI / 12.0,
                        PI / 10.0,
                        mesh,
                    );
                    return;
                }
            }
        }
    }

    // 6. B_SPLINE_SURFACE / B_SPLINE_SURFACE_WITH_KNOTS (simple or complex rational)
    if tessellate_bspline_surface_entity(file, sent, same_sense, scale, mesh) {
        return;
    }

    // 7. Generic fallback: project boundary loops onto Newell plane.
    if let Some(first) = loops.first() {
        let f = newell_frame(&first.points);
        tessellate_planar_face(&loops, &f, same_sense, mesh);
    }
}

fn collect_faces_from_item(file: &StepFile, item_id: u64, faces: &mut Vec<u64>, depth: usize) {
    if depth > 16 {
        return;
    }
    let Some(ent) = file.entities.get(&item_id) else { return };
    if ent.has_sub("ADVANCED_FACE") || ent.has_sub("FACE_SURFACE") {
        faces.push(item_id);
        return;
    }
    if let Some(args) = ent.find_sub("MANIFOLD_SOLID_BREP").or_else(|| ent.find_sub("FACETED_BREP"))
    {
        if let Some(shell_id) = args.get(1).and_then(StepVal::as_ref_id) {
            collect_faces_from_item(file, shell_id, faces, depth + 1);
        }
        return;
    }
    if let Some(args) = ent.find_sub("BREP_WITH_VOIDS") {
        if let Some(shell_id) = args.get(1).and_then(StepVal::as_ref_id) {
            collect_faces_from_item(file, shell_id, faces, depth + 1);
        }
        if let Some(voids) = args.get(2).and_then(StepVal::as_list) {
            for v in voids {
                if let Some(vid) = v.as_ref_id() {
                    collect_faces_from_item(file, vid, faces, depth + 1);
                }
            }
        }
        return;
    }
    for container in [
        "CLOSED_SHELL",
        "OPEN_SHELL",
        "CONNECTED_FACE_SET",
        "SHELL_BASED_SURFACE_MODEL",
        "FACE_BASED_SURFACE_MODEL",
        "GEOMETRIC_SET",
    ] {
        if let Some(args) = ent.find_sub(container) {
            if let Some(list) = args.get(1).and_then(StepVal::as_list) {
                for v in list {
                    if let Some(cid) = v.as_ref_id() {
                        collect_faces_from_item(file, cid, faces, depth + 1);
                    }
                }
            }
            return;
        }
    }
}

#[derive(Debug, Clone)]
struct RepGeometry {
    mesh: TriMesh,
    edges: Vec<Vec<Vec3>>,
}

fn tessellate_shape_rep(
    file: &StepFile,
    rep: &ShapeRepInfo,
    visited_faces: &mut HashSet<u64>,
) -> RepGeometry {
    let mut face_ids = Vec::new();
    for &item_id in &rep.items {
        collect_faces_from_item(file, item_id, &mut face_ids, 0);
    }
    let mut mesh = TriMesh::new();
    let mut edges = Vec::new();
    let mut edge_cache: HashMap<u64, Vec<Vec3>> = HashMap::new();
    let mut emitted_edges: HashSet<u64> = HashSet::new();
    for fid in face_ids {
        visited_faces.insert(fid);
        tessellate_face(
            file,
            fid,
            rep.scale_to_mm,
            &mut edge_cache,
            &mut edges,
            &mut emitted_edges,
            &mut mesh,
        );
    }
    // Also collect wireframe-only curves in GEOMETRIC_CURVE_SET if present.
    for &item_id in &rep.items {
        if let Some(args) = file
            .entities
            .get(&item_id)
            .and_then(|e| e.find_sub("GEOMETRIC_CURVE_SET"))
        {
            if let Some(list) = args.get(1).and_then(StepVal::as_list) {
                for v in list {
                    if let Some(cid) = v.as_ref_id() {
                        if let Some(pts) = tessellate_standalone_curve(file, cid, rep.scale_to_mm) {
                            edges.push(pts);
                        }
                    }
                }
            }
        }
    }
    RepGeometry { mesh, edges }
}

fn tessellate_standalone_curve(file: &StepFile, id: u64, scale: f64) -> Option<Vec<Vec3>> {
    let ent = file.entities.get(&id)?;
    if let Some(args) = ent.find_sub("CIRCLE") {
        let ax = read_axis2_placement(file, args.get(1)?.as_ref_id()?, scale)?;
        let r = args.get(2)?.as_f64()? * scale;
        if r > 1e-9 {
            let p0 = ax.origin + ax.x * r;
            return Some(sample_conic_arc(&ax, r, r, p0, p0, true, true));
        }
    }
    if let Some(args) = ent.find_sub("POLYLINE") {
        let pts: Vec<Vec3> = args
            .get(1)?
            .as_list()?
            .iter()
            .filter_map(StepVal::as_ref_id)
            .filter_map(|pid| read_point3(file, pid, scale))
            .collect();
        if pts.len() >= 2 {
            return Some(pts);
        }
    }
    None
}

fn transform_mesh(src: &TriMesh, xf: &RigidXf) -> TriMesh {
    let mut out = TriMesh {
        vertices: src.vertices.iter().map(|&v| xf.apply_point(v)).collect(),
        indices: src.indices.clone(),
        name: src.name.clone(),
    };
    if out.vertices.is_empty() {
        out.indices.clear();
    }
    out
}

fn transform_edges(src: &[Vec<Vec3>], xf: &RigidXf) -> Vec<Vec<Vec3>> {
    src.iter()
        .map(|poly| poly.iter().map(|&p| xf.apply_point(p)).collect())
        .collect()
}

// ============================================================================
// 8. Full Parsed STEP Model & Metadata Builder
// ============================================================================

#[derive(Debug, Clone)]
struct PartInstance {
    name: String,
    color: (u8, u8, u8),
    mesh: TriMesh,
    edges: Vec<Vec<Vec3>>,
}

struct StepModel {
    header: StepHeader,
    schema: String,
    unit: UnitInfo,
    entity_count: usize,
    histogram: BTreeMap<String, usize>,
    layers: Vec<String>,
    assembly: AssemblyInfo,
    merged_mesh: TriMesh,
    all_edges: Vec<Vec<Vec3>>,
    part_instances: Vec<PartInstance>,
    part_colors: HashMap<String, (u8, u8, u8)>,
    bbox: BBox3,
    solid_count: usize,
    face_count: usize,
    edge_count: usize,
    cylinder_count: usize,
}

fn load_step_model(path: &Path) -> Result<StepModel, String> {
    let raw = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if raw.is_empty() {
        return Err(format!("{}: empty STEP file", path.display()));
    }
    let text = String::from_utf8_lossy(&raw);
    let file = parse_step(&text)?;

    let unit = detect_primary_unit(&file);
    let schema = file
        .header
        .schemas
        .first()
        .map(|s| clean_schema_name(s))
        .unwrap_or_else(|| "STEP".to_string());

    let mut histogram: BTreeMap<String, usize> = BTreeMap::new();
    let mut layers_set: HashSet<String> = HashSet::new();
    let mut solid_count = 0usize;
    let mut face_count = 0usize;
    let mut edge_count = 0usize;
    let mut cylinder_count = 0usize;

    for &id in &file.entity_order {
        let Some(ent) = file.entities.get(&id) else { continue };
        *histogram.entry(ent.primary_name().to_string()).or_default() += 1;
        if ent.has_sub("MANIFOLD_SOLID_BREP")
            || ent.has_sub("BREP_WITH_VOIDS")
            || ent.has_sub("FACETED_BREP")
        {
            solid_count += 1;
        }
        if ent.has_sub("ADVANCED_FACE") || ent.has_sub("FACE_SURFACE") {
            face_count += 1;
        }
        if ent.has_sub("EDGE_CURVE") {
            edge_count += 1;
        }
        if ent.has_sub("CYLINDRICAL_SURFACE") {
            cylinder_count += 1;
        }
        if let Some(pla) = ent.find_sub("PRESENTATION_LAYER_ASSIGNMENT") {
            if let Some(lname) = pla.first().and_then(StepVal::as_str) {
                let t = lname.trim();
                if !t.is_empty() {
                    layers_set.insert(t.to_string());
                }
            }
        }
    }
    let mut layers: Vec<String> = layers_set.into_iter().collect();
    layers.sort();

    let assembly = extract_assembly(&file, unit.scale_to_mm);

    // Pre-tessellate each ShapeRepresentation once in its local frame.
    let mut rep_geoms: HashMap<u64, RepGeometry> = HashMap::new();
    let mut visited_faces: HashSet<u64> = HashSet::new();
    for &rep_id in &assembly.shape_rep_order {
        if let Some(rep) = assembly.shape_reps.get(&rep_id) {
            let geom = tessellate_shape_rep(&file, rep, &mut visited_faces);
            rep_geoms.insert(rep_id, geom);
        }
    }

    // Build adjacency parent_rep -> Vec<(child_rep, xf)>.
    let mut children_map: HashMap<u64, Vec<(u64, RigidXf)>> = HashMap::new();
    let mut child_rep_set: HashSet<u64> = HashSet::new();
    for link in &assembly.rep_links {
        children_map
            .entry(link.parent_rep)
            .or_default()
            .push((link.child_rep, link.xf));
        child_rep_set.insert(link.child_rep);
    }

    let root_reps: Vec<u64> = assembly
        .shape_rep_order
        .iter()
        .copied()
        .filter(|id| !child_rep_set.contains(id))
        .collect();
    let roots = if root_reps.is_empty() {
        assembly.shape_rep_order.clone()
    } else {
        root_reps
    };

    // Assign stable colors by unique product name.
    let mut part_color_map: HashMap<String, (u8, u8, u8)> = HashMap::new();
    let mut next_color = 0usize;

    let mut part_instances: Vec<PartInstance> = Vec::new();
    let mut merged_mesh = TriMesh::new();
    let mut all_edges: Vec<Vec<Vec3>> = Vec::new();

    for root in roots {
        let mut stack_guard = HashSet::new();
        instantiate_rep_tree(
            root,
            RigidXf::IDENTITY,
            &rep_geoms,
            &children_map,
            &assembly.rep_to_product_name,
            &mut part_color_map,
            &mut next_color,
            &mut part_instances,
            &mut merged_mesh,
            &mut all_edges,
            &mut stack_guard,
            0,
        );
    }

    // Fallback: any unvisited ADVANCED_FACEs not linked to a SHAPE_REPRESENTATION.
    let mut loose_mesh = TriMesh::new();
    let mut loose_edges = Vec::new();
    let mut loose_edge_cache: HashMap<u64, Vec<Vec3>> = HashMap::new();
    let mut loose_emitted: HashSet<u64> = HashSet::new();
    for &id in &file.entity_order {
        if visited_faces.contains(&id) {
            continue;
        }
        if let Some(ent) = file.entities.get(&id) {
            if ent.has_sub("ADVANCED_FACE") || ent.has_sub("FACE_SURFACE") {
                tessellate_face(
                    &file,
                    id,
                    unit.scale_to_mm,
                    &mut loose_edge_cache,
                    &mut loose_edges,
                    &mut loose_emitted,
                    &mut loose_mesh,
                );
            }
        }
    }
    if !loose_mesh.is_empty() || !loose_edges.is_empty() {
        let loose_name = assembly.parts.first().cloned().unwrap_or_else(|| "body".to_string());
        part_color_map.entry(loose_name.clone()).or_insert(PART_PALETTE[0]);
        merged_mesh.merge(&loose_mesh);
        all_edges.extend(loose_edges.iter().cloned());
        part_instances.push(PartInstance {
            name: loose_name,
            color: PART_PALETTE[0],
            mesh: loose_mesh,
            edges: loose_edges,
        });
    }

    // Compute overall 3D bbox from transformed mesh vertices + 3D B-Rep edge polylines.
    let mut bbox = merged_mesh.bbox();
    for poly in &all_edges {
        for &p in poly {
            bbox.extend(p);
        }
    }

    Ok(StepModel {
        header: file.header,
        schema,
        unit,
        entity_count: file.entities.len(),
        histogram,
        layers,
        assembly,
        merged_mesh,
        all_edges,
        part_instances,
        part_colors: part_color_map,
        bbox,
        solid_count,
        face_count,
        edge_count,
        cylinder_count,
    })
}

#[allow(clippy::too_many_arguments)]
fn instantiate_rep_tree(
    rep_id: u64,
    world_xf: RigidXf,
    rep_geoms: &HashMap<u64, RepGeometry>,
    children_map: &HashMap<u64, Vec<(u64, RigidXf)>>,
    rep_to_product_name: &HashMap<u64, String>,
    part_color_map: &mut HashMap<String, (u8, u8, u8)>,
    next_color: &mut usize,
    part_instances: &mut Vec<PartInstance>,
    merged_mesh: &mut TriMesh,
    all_edges: &mut Vec<Vec<Vec3>>,
    visiting: &mut HashSet<u64>,
    depth: usize,
) {
    if depth > MAX_ASSEMBLY_DEPTH || !visiting.insert(rep_id) {
        return;
    }

    if let Some(geom) = rep_geoms.get(&rep_id) {
        if !geom.mesh.is_empty() || !geom.edges.is_empty() {
            let name = rep_to_product_name
                .get(&rep_id)
                .cloned()
                .unwrap_or_else(|| format!("part_{rep_id}"));
            let color = *part_color_map.entry(name.clone()).or_insert_with(|| {
                let c = PART_PALETTE[*next_color % PART_PALETTE.len()];
                *next_color += 1;
                c
            });
            let xf_mesh = transform_mesh(&geom.mesh, &world_xf);
            let xf_edges = transform_edges(&geom.edges, &world_xf);
            merged_mesh.merge(&xf_mesh);
            all_edges.extend(xf_edges.iter().cloned());
            part_instances.push(PartInstance { name, color, mesh: xf_mesh, edges: xf_edges });
        }
    }

    if let Some(kids) = children_map.get(&rep_id) {
        for &(child_rep, local_xf) in kids {
            let next_xf = world_xf.compose(&local_xf);
            instantiate_rep_tree(
                child_rep,
                next_xf,
                rep_geoms,
                children_map,
                rep_to_product_name,
                part_color_map,
                next_color,
                part_instances,
                merged_mesh,
                all_edges,
                visiting,
                depth + 1,
            );
        }
    }

    visiting.remove(&rep_id);
}

fn push_unique_text(out: &mut Vec<String>, seen: &mut HashSet<String>, text: impl Into<String>) {
    let s = text.into();
    let trimmed = s.trim();
    if trimmed.is_empty() || out.len() >= MAX_TEXT_SAMPLES {
        return;
    }
    if seen.insert(trimmed.to_string()) {
        out.push(trimmed.to_string());
    }
}

fn build_index_doc(path: &Path, format: CadFormat, model: &StepModel, parse_ms: u128) -> IndexDoc {
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("model.step")
        .to_string();
    let mut doc = IndexDoc::new(file_name, format, model.schema.clone(), parse_ms);
    doc.entity_count = model.entity_count;
    doc.layers = model.layers.clone();
    doc.layer_count = doc.layers.len();
    doc.blocks = model.assembly.parts.clone();
    doc.histogram = model.histogram.clone();

    let (volume_cm3, surface_area_cm2, watertight, manifold) = if !model.merged_mesh.is_empty() {
        let topo = model.merged_mesh.check_topology();
        (
            Some(model.merged_mesh.volume_cm3()),
            Some(model.merged_mesh.surface_area_cm2()),
            Some(topo.watertight),
            Some(topo.manifold),
        )
    } else {
        (None, None, None, None)
    };

    doc.geometry_3d = Some(Geometry3dMeta {
        schema: Some(model.schema.clone()),
        units: model.unit.label.clone(),
        bbox_mm: model.bbox.is_valid().then(|| model.bbox.to_meta()),
        volume_cm3,
        surface_area_cm2,
        triangle_count: model.merged_mesh.triangle_count(),
        vertex_count: model.merged_mesh.vertex_count(),
        watertight,
        manifold,
        parts: model.assembly.parts.clone(),
        assembly_nodes: model.assembly.nodes.clone(),
    });

    // Populate searchable text_samples and structured attributes.
    let mut seen = HashSet::new();
    for p in &model.assembly.parts {
        push_unique_text(&mut doc.text_samples, &mut seen, p.clone());
    }
    push_unique_text(&mut doc.text_samples, &mut seen, format!("Schema: {}", model.schema));
    push_unique_text(&mut doc.text_samples, &mut seen, format!("Units: {}", model.unit.label));
    if model.bbox.is_valid() {
        let s = model.bbox.size();
        push_unique_text(
            &mut doc.text_samples,
            &mut seen,
            format!("Dimensions: {:.2} x {:.2} x {:.2} mm", s.x, s.y, s.z),
        );
    }
    push_unique_text(
        &mut doc.text_samples,
        &mut seen,
        format!(
            "Topology: {} solids, {} faces, {} edges, {} cylinders",
            model.solid_count, model.face_count, model.edge_count, model.cylinder_count
        ),
    );
    for node in &model.assembly.nodes {
        if !node.children.is_empty() {
            push_unique_text(
                &mut doc.text_samples,
                &mut seen,
                format!("{} -> {}", node.name, node.children.join(", ")),
            );
        }
    }
    for d in &model.header.descriptions {
        push_unique_text(&mut doc.text_samples, &mut seen, d.clone());
    }
    if !model.header.file_name.is_empty() {
        push_unique_text(&mut doc.text_samples, &mut seen, model.header.file_name.clone());
    }
    if !model.header.originating_system.is_empty() {
        push_unique_text(&mut doc.text_samples, &mut seen, model.header.originating_system.clone());
    }

    let push_attr = |attrs: &mut Vec<Attr>, tag: &str, val: String| {
        if !val.trim().is_empty() {
            attrs.push(Attr { tag: tag.to_string(), value: val });
        }
    };
    push_attr(&mut doc.attributes, "SCHEMA", model.schema.clone());
    if let Some(raw_schema) = model.header.schemas.first() {
        if raw_schema != &model.schema {
            push_attr(&mut doc.attributes, "RAW_SCHEMA", raw_schema.clone());
        }
    }
    push_attr(&mut doc.attributes, "UNITS", model.unit.label.clone());
    if !model.header.descriptions.is_empty() {
        push_attr(&mut doc.attributes, "DESCRIPTION", model.header.descriptions.join("; "));
    }
    if !model.header.authors.is_empty() {
        push_attr(&mut doc.attributes, "AUTHOR", model.header.authors.join(", "));
    }
    if !model.header.organizations.is_empty() {
        push_attr(&mut doc.attributes, "ORGANIZATION", model.header.organizations.join(", "));
    }
    if !model.header.originating_system.is_empty() {
        push_attr(&mut doc.attributes, "ORIGINATING_SYSTEM", model.header.originating_system.clone());
    }
    if !model.header.timestamp.is_empty() {
        push_attr(&mut doc.attributes, "TIMESTAMP", model.header.timestamp.clone());
    }
    if model.bbox.is_valid() {
        let s = model.bbox.size();
        push_attr(&mut doc.attributes, "DIMENSIONS_MM", format!("{:.2} x {:.2} x {:.2}", s.x, s.y, s.z));
    }
    push_attr(&mut doc.attributes, "SOLIDS", model.solid_count.to_string());
    push_attr(&mut doc.attributes, "FACES", model.face_count.to_string());
    push_attr(&mut doc.attributes, "EDGES", model.edge_count.to_string());
    push_attr(&mut doc.attributes, "CYLINDERS", model.cylinder_count.to_string());
    push_attr(&mut doc.attributes, "PRODUCTS", model.assembly.parts.len().to_string());
    push_attr(&mut doc.attributes, "NAUOS", model.assembly.nauo_count.to_string());

    doc
}

// ============================================================================
// 9. Multi-View Engineering Sheet Rendering (PNG + SVG + Labels)
// ============================================================================

fn render_model_into_viewport(
    pixmap: &mut Pixmap,
    zbuf: &mut [f32],
    model: &StepModel,
    proj: &Projection,
    viewport: (u32, u32, u32, u32),
    edge_width: f32,
) {
    let diag = model.bbox.diagonal().max(1e-3) as f32;
    let edge_bias = diag * 0.006;

    // 1. Shaded mesh per part instance (no automatic triangle-crease edges since we overlay crisp B-Rep curves).
    let use_part_colors = model.part_instances.len() > 1;
    for inst in &model.part_instances {
        if inst.mesh.is_empty() {
            continue;
        }
        let style = ShadeStyle {
            base_color: if use_part_colors { inst.color } else { PART_PALETTE[0] },
            edge_color: (25, 36, 52),
            bg_color: (255, 255, 255),
            crease_angle_deg: 32.0,
            draw_edges: false,
            edge_width,
        };
        rasterize_mesh_into(pixmap, zbuf, &inst.mesh, proj, viewport, &style);
    }

    // 2. Crisp B-Rep feature edges overlaid with depth testing.
    if !model.all_edges.is_empty() {
        let colored: Vec<_> = model
            .all_edges
            .iter()
            .filter(|p| p.len() >= 2)
            .map(|p| (p.clone(), (24, 34, 48), edge_width))
            .collect();
        rasterize_polylines_3d(pixmap, zbuf, &colored, proj, viewport, edge_bias);
    }
}

fn append_step_svg(
    svg: &mut String,
    model: &StepModel,
    proj: &Projection,
    clip_rect: Option<(usize, f32, f32, f32, f32)>,
    edge_width: f32,
) {
    if let Some((id, x, y, w, h)) = clip_rect {
        let _ = write!(
            svg,
            r#"<clipPath id="sclip{id}"><rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}"/></clipPath><g clip-path="url(#sclip{id})">"#
        );
    } else {
        svg.push_str("<g>");
    }

    let use_part_colors = model.part_instances.len() > 1;
    for inst in &model.part_instances {
        if inst.mesh.is_empty() {
            continue;
        }
        let style = ShadeStyle {
            base_color: if use_part_colors { inst.color } else { PART_PALETTE[0] },
            edge_color: (24, 34, 48),
            bg_color: (255, 255, 255),
            crease_angle_deg: 32.0,
            draw_edges: false,
            edge_width,
        };
        append_mesh_svg(svg, &inst.mesh, proj, None, &style);
    }

    if !model.all_edges.is_empty() {
        let _ = write!(
            svg,
            r##"<path fill="none" stroke="#182230" stroke-width="{edge_width:.2}" stroke-linecap="round" stroke-linejoin="round" d=""##
        );
        for poly in &model.all_edges {
            if poly.len() < 2 {
                continue;
            }
            for (i, &p) in poly.iter().enumerate() {
                let (sx, sy, _) = proj.project(p);
                if i == 0 {
                    let _ = write!(svg, "M{sx:.1} {sy:.1}");
                } else {
                    let _ = write!(svg, "L{sx:.1} {sy:.1}");
                }
            }
        }
        svg.push_str(r#""/>"#);
    }

    svg.push_str("</g>");
}

fn page_title_and_subtitle(path: &Path, model: &StepModel) -> (String, String) {
    let stem_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("model.step");
    let title = if let Some(root) = model.assembly.parts.first() {
        if model.assembly.parts.len() > 1 {
            format!("STEP Assembly: {root} ({stem_name})")
        } else {
            format!("STEP Part: {root} ({stem_name})")
        }
    } else {
        format!("STEP Model: {stem_name}")
    };
    let subtitle = format!(
        "{} | units: {} | {} products | {} solids | {} faces | {} edges | {} cylinders",
        model.schema,
        model.unit.label,
        model.assembly.parts.len(),
        model.solid_count,
        model.face_count,
        model.edge_count,
        model.cylinder_count
    );
    (title, subtitle)
}

fn build_dimension_notes(model: &StepModel) -> Vec<String> {
    let mut notes = Vec::new();
    notes.push(format!("Units: {} (normalized to mm)", model.unit.label));
    notes.push(format!(
        "Faces: {} | Edges: {} | Cylinders: {}",
        model.face_count, model.edge_count, model.cylinder_count
    ));
    if !model.merged_mesh.is_empty() {
        notes.push(format!(
            "Mesh: {} tris | Area: {:.2} cm2",
            model.merged_mesh.triangle_count(),
            model.merged_mesh.surface_area_cm2()
        ));
    }
    if !model.assembly.parts.is_empty() {
        let preview: Vec<&str> = model.assembly.parts.iter().take(6).map(String::as_str).collect();
        let suffix = if model.assembly.parts.len() > 6 {
            format!(" (+{})", model.assembly.parts.len() - 6)
        } else {
            String::new()
        };
        notes.push(format!("Parts: {}{suffix}", preview.join(", ")));
    }
    notes
}

fn render_quad_sheet(
    path: &Path,
    model: &StepModel,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<PageImage, String> {
    let w = (opts.target_long as u32).clamp(960, opts.max_side);
    let h = ((w as f32) * 0.72).round() as u32;
    let h = h.clamp(680, opts.max_side);

    let mut pixmap = Pixmap::new(w, h).ok_or("failed to allocate STEP quad-view pixmap")?;
    pixmap.fill(Color::WHITE);
    let mut zbuf = vec![f32::NEG_INFINITY; (w as usize) * (h as usize)];

    let border = 14.0_f32;
    let header_h = (h as f32 * 0.068).clamp(44.0, 74.0);
    let content_x = border as u32;
    let content_y = (border + header_h) as u32;
    let content_w = w.saturating_sub(2 * content_x);
    let content_h = h.saturating_sub(content_y + border as u32);
    let half_w = content_w / 2;
    let half_h = content_h / 2;

    let views = [
        (ViewKind::Isometric, content_x, content_y, half_w, half_h),
        (ViewKind::Top, content_x + half_w, content_y, content_w - half_w, half_h),
        (ViewKind::Front, content_x, content_y + half_h, half_w, content_h - half_h),
        (
            ViewKind::Right,
            content_x + half_w,
            content_y + half_h,
            content_w - half_w,
            content_h - half_h,
        ),
    ];

    let mut svg = opts.export_svg.then(|| crate::svg::start(w, h, "#ffffff"));
    let view_sz = (h as f32 * 0.017).clamp(11.0, 15.0);
    let mut view_labels = Vec::with_capacity(4);

    for (idx, &(view, vx, vy, vw, vh)) in views.iter().enumerate() {
        let pad = (vw.min(vh) as f32) * 0.11;
        let proj =
            Projection::fit(model.bbox, view, (vx as f32, vy as f32, vw as f32, vh as f32), pad);
        render_model_into_viewport(&mut pixmap, &mut zbuf, model, &proj, (vx, vy, vw, vh), 1.0);
        if let Some(ref mut s) = svg {
            append_step_svg(
                s,
                model,
                &proj,
                Some((idx, vx as f32, vy as f32, vw as f32, vh as f32)),
                0.9,
            );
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

    let (title, subtitle) = page_title_and_subtitle(path, model);
    let notes = build_dimension_notes(model);
    let mut labels =
        layout_title_and_dimensions(&mut pixmap, font, &title, &subtitle, &model.bbox, &notes);
    labels.extend(view_labels);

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

    let prim_count = model.merged_mesh.triangle_count() + model.all_edges.len();
    write_raster_page(
        dirs,
        stem,
        "Engineering 4-View",
        model.entity_count,
        prim_count,
        pixmap,
        labels,
        svg,
        *opts,
    )
}

fn render_isometric_sheet(
    path: &Path,
    model: &StepModel,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<PageImage, String> {
    let w = (opts.target_long as u32).clamp(960, opts.max_side);
    let h = ((w as f32) * 0.72).round() as u32;
    let h = h.clamp(680, opts.max_side);

    let mut pixmap = Pixmap::new(w, h).ok_or("failed to allocate STEP isometric pixmap")?;
    pixmap.fill(Color::WHITE);
    let mut zbuf = vec![f32::NEG_INFINITY; (w as usize) * (h as usize)];

    let border = 14.0_f32;
    let header_h = (h as f32 * 0.068).clamp(44.0, 74.0);
    let panel_w = if !model.assembly.nodes.is_empty() {
        (w as f32 * 0.24).clamp(190.0, 320.0) as u32
    } else {
        0
    };
    let vp_x = border as u32 + panel_w + 6;
    let vp_y = (border + header_h) as u32 + 4;
    let vp_w = w.saturating_sub(vp_x + border as u32 + 4);
    let vp_h = h.saturating_sub(vp_y + border as u32 + 4);

    let proj = Projection::fit(
        model.bbox,
        ViewKind::Isometric,
        (vp_x as f32, vp_y as f32, vp_w as f32, vp_h as f32),
        (vp_w.min(vp_h) as f32) * 0.10,
    );
    render_model_into_viewport(&mut pixmap, &mut zbuf, model, &proj, (vp_x, vp_y, vp_w, vp_h), 1.35);

    let mut svg = opts.export_svg.then(|| crate::svg::start(w, h, "#ffffff"));
    if let Some(ref mut s) = svg {
        append_step_svg(s, model, &proj, None, 1.1);
        s.push_str("</svg>");
    }

    let (title, subtitle) = page_title_and_subtitle(path, model);
    let notes = build_dimension_notes(model);
    let mut labels =
        layout_title_and_dimensions(&mut pixmap, font, &title, &subtitle, &model.bbox, &notes);

    // Draw assembly / product hierarchy sidebar panel on left.
    if panel_w > 0 {
        let px = border + 2.0;
        let py = border + header_h + 2.0;
        let pw = panel_w as f32 - 2.0;
        let ph = h as f32 - py - border - 2.0;
        draw_rect_fill(&mut pixmap, px, py, pw, ph, (248, 250, 252));
        draw_rect_stroke(&mut pixmap, px, py, pw, ph, (148, 163, 184), 1.0);

        let heading_sz = (h as f32 * 0.019).clamp(12.0, 16.0);
        let item_sz = (h as f32 * 0.016).clamp(10.0, 14.0);
        let line_h = item_sz * 1.55;
        let mut cy = py + heading_sz + 10.0;
        labels.push(draw_label(
            &mut pixmap,
            font,
            "ASSEMBLY / PRODUCTS",
            px + 10.0,
            cy,
            heading_sz,
            (15, 23, 42),
            "ASSEMBLY",
        ));
        cy += line_h * 1.1;

        let max_item_chars = ((pw - 34.0) / (item_sz * 0.56)).floor().max(12.0) as usize;
        let truncate = |s: &str, max_c: usize| -> String {
            let count = s.chars().count();
            if count <= max_c {
                s.to_string()
            } else {
                let head: String = s.chars().take(max_c.saturating_sub(3)).collect();
                format!("{head}...")
            }
        };

        for node in &model.assembly.nodes {
            if cy > py + ph - 16.0 {
                break;
            }
            let swatch = model
                .part_colors
                .get(&node.name)
                .copied()
                .unwrap_or((203, 213, 225));
            draw_rect_fill(&mut pixmap, px + 10.0, cy - item_sz * 0.75, 9.0, 9.0, swatch);
            draw_rect_stroke(&mut pixmap, px + 10.0, cy - item_sz * 0.75, 9.0, 9.0, (51, 65, 85), 0.7);
            let entry_raw = if node.instance_count > 1 {
                format!("{} (x{})", node.name, node.instance_count)
            } else {
                node.name.clone()
            };
            let entry = truncate(&entry_raw, max_item_chars);
            labels.push(draw_label(
                &mut pixmap,
                font,
                &entry,
                px + 25.0,
                cy,
                item_sz,
                (30, 41, 59),
                "ASSEMBLY",
            ));
            cy += line_h;
            if !node.children.is_empty() && cy <= py + ph - 16.0 {
                let child_raw = format!("-> {}", node.children.join(", "));
                let child_line = truncate(&child_raw, max_item_chars + 4);
                labels.push(draw_label(
                    &mut pixmap,
                    font,
                    &child_line,
                    px + 22.0,
                    cy,
                    item_sz * 0.88,
                    (100, 116, 139),
                    "ASSEMBLY",
                ));
                cy += line_h * 0.9;
            }
        }
    }

    // Add readable pill-backed callout annotations for distinct parts in multi-part assemblies.
    if model.part_instances.len() > 1 {
        let callout_sz = (h as f32 * 0.015).clamp(10.0, 13.0);
        let mut seen_callouts: HashSet<String> = HashSet::new();
        for inst in &model.part_instances {
            if !seen_callouts.insert(inst.name.clone()) || seen_callouts.len() > 8 {
                continue;
            }
            let mut bb = inst.mesh.bbox();
            for poly in &inst.edges {
                for &p in poly {
                    bb.extend(p);
                }
            }
            if !bb.is_valid() {
                continue;
            }
            let (sx, sy, _) = proj.project(bb.center());
            let pill_w = inst.name.chars().count() as f32 * callout_sz * 0.58 + 10.0;
            let pill_h = callout_sz + 6.0;
            if sx >= vp_x as f32 + 8.0
                && sx + pill_w <= (vp_x + vp_w) as f32 - 8.0
                && sy >= vp_y as f32 + pill_h + 6.0
                && sy <= (vp_y + vp_h) as f32 - 12.0
            {
                draw_rect_fill(&mut pixmap, sx - 4.0, sy - callout_sz - 1.0, pill_w, pill_h, (255, 255, 255));
                draw_rect_stroke(&mut pixmap, sx - 4.0, sy - callout_sz - 1.0, pill_w, pill_h, (100, 116, 139), 0.8);
                labels.push(draw_label(
                    &mut pixmap,
                    font,
                    &inst.name,
                    sx + 1.0,
                    sy,
                    callout_sz,
                    (15, 23, 42),
                    "PART_CALLOUT",
                ));
            }
        }
    }

    let view_sz = (h as f32 * 0.018).clamp(11.0, 16.0);
    labels.push(draw_label(
        &mut pixmap,
        font,
        "ISOMETRIC ASSEMBLY",
        vp_x as f32 + 12.0,
        vp_y as f32 + view_sz + 8.0,
        view_sz,
        (71, 85, 105),
        "VIEW",
    ));

    let prim_count = model.merged_mesh.triangle_count() + model.all_edges.len();
    write_raster_page(
        dirs,
        stem,
        "Isometric Assembly",
        model.entity_count,
        prim_count,
        pixmap,
        labels,
        svg,
        *opts,
    )
}

// ============================================================================
// 10. Public Module API
// ============================================================================

/// Parse a STEP file, extract structured `Geometry3dMeta`, render 2 engineering views
/// (`Engineering 4-View` and `Isometric Assembly`), and write PNG (+ optional SVG when
/// `opts.export_svg` is set) and label layers into `dirs`.
pub fn process_file(
    path: &Path,
    format: CadFormat,
    stem: &str,
    dirs: &OutDirs<'_>,
    font: Option<&FontVec>,
    opts: &RenderOpts,
) -> Result<(IndexDoc, Vec<PageImage>), String> {
    let t0 = Instant::now();
    let model = load_step_model(path)?;
    let parse_ms = t0.elapsed().as_millis();
    let index = build_index_doc(path, format, &model, parse_ms);

    let p0 = render_quad_sheet(path, &model, &format!("{stem}-p00"), dirs, font, opts)?;
    let p1 = render_isometric_sheet(path, &model, &format!("{stem}-p01"), dirs, font, opts)?;

    Ok((index, vec![p0, p1]))
}

/// Build a metadata `IndexDoc` for a STEP file without rasterizing pages.
pub fn index_file(path: &Path, format: CadFormat) -> Result<IndexDoc, String> {
    let t0 = Instant::now();
    let model = load_step_model(path)?;
    let parse_ms = t0.elapsed().as_millis();
    Ok(build_index_doc(path, format, &model, parse_ms))
}

// ============================================================================
// 11. Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_BOX_STEP: &str = r#"ISO-10303-21;
HEADER;
/* Header comment with 'quotes' inside */
FILE_DESCRIPTION(('Unit test box', 'Part''s spec'),'2;1');
FILE_NAME('box.stp','2026-01-01T00:00:00',('Alice'),('Aileron'),'Pre','TestCAD','');
FILE_SCHEMA(('AP242_MANAGED_MODEL_BASED_3D_ENGINEERING { 1 0 10303 442 }'));
ENDSEC;
DATA;
#1 = PRODUCT('P-001','TestBox','',(#2));
#2 = PRODUCT_CONTEXT('',#3,'mechanical');
#3 = APPLICATION_CONTEXT('mechanical design');
#4 = PRODUCT_DEFINITION_FORMATION('1','',#1);
#5 = PRODUCT_DEFINITION('design','',#4,#6);
#6 = PRODUCT_DEFINITION_CONTEXT('part definition',#3,'design');
#7 = PRODUCT_DEFINITION_SHAPE('','',#5);
#8 = SHAPE_DEFINITION_REPRESENTATION(#7,#9);
#9 = ADVANCED_BREP_SHAPE_REPRESENTATION('TestBox',(#10,#20),#11);
#10 = AXIS2_PLACEMENT_3D('',#12,#13,#14);
#11 = ( GEOMETRIC_REPRESENTATION_CONTEXT(3)
        GLOBAL_UNIT_ASSIGNED_CONTEXT((#15))
        REPRESENTATION_CONTEXT('ctx','3D') );
#12 = CARTESIAN_POINT('',(0.,0.,0.));
#13 = DIRECTION('',(0.,0.,1.));
#14 = DIRECTION('',(1.,0.,0.));
#15 = ( CONVERSION_BASED_UNIT('INCH',#16) LENGTH_UNIT() NAMED_UNIT(*) );
#16 = LENGTH_MEASURE_WITH_UNIT(LENGTH_MEASURE(0.0254),#17);
#17 = ( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT($,.METRE.) );
#20 = MANIFOLD_SOLID_BREP('BoxSolid',#21);
#21 = CLOSED_SHELL('',(#30));
#30 = ADVANCED_FACE('',(#31),#32,.T.);
#31 = FACE_OUTER_BOUND('',#33,.T.);
#32 = PLANE('',#10);
#33 = EDGE_LOOP('',(#40,#41,#42,#43));
#40 = ORIENTED_EDGE('',*,*,#50,.T.);
#41 = ORIENTED_EDGE('',*,*,#51,.T.);
#42 = ORIENTED_EDGE('',*,*,#52,.T.);
#43 = ORIENTED_EDGE('',*,*,#53,.T.);
#50 = EDGE_CURVE('',#60,#61,#70,.T.);
#51 = EDGE_CURVE('',#61,#62,#71,.T.);
#52 = EDGE_CURVE('',#62,#63,#72,.T.);
#53 = EDGE_CURVE('',#63,#60,#73,.T.);
#60 = VERTEX_POINT('',#80);
#61 = VERTEX_POINT('',#81);
#62 = VERTEX_POINT('',#82);
#63 = VERTEX_POINT('',#83);
#70 = LINE('',#80,#90);
#71 = LINE('',#81,#90);
#72 = LINE('',#82,#90);
#73 = LINE('',#83,#90);
#80 = CARTESIAN_POINT('',(0.,0.,0.));
#81 = CARTESIAN_POINT('',(2.,0.,0.));
#82 = CARTESIAN_POINT('',(2.,1.,0.));
#83 = CARTESIAN_POINT('',(0.,1.,0.));
#90 = VECTOR('',#14,1.);
ENDSEC;
END-ISO-10303-21;
"#;

    #[test]
    fn parser_handles_comments_escaped_quotes_typed_params_and_complex_entities() {
        let parsed = parse_step(SAMPLE_BOX_STEP).expect("valid STEP");
        assert_eq!(parsed.header.descriptions, vec!["Unit test box", "Part's spec"]);
        assert_eq!(parsed.header.authors, vec!["Alice"]);
        assert_eq!(
            clean_schema_name(&parsed.header.schemas[0]),
            "AP242_MANAGED_MODEL_BASED_3D_ENGINEERING"
        );
        // Check typed LENGTH_MEASURE parameter
        let mwu = parsed.entities.get(&16).unwrap().find_sub("LENGTH_MEASURE_WITH_UNIT").unwrap();
        assert!((mwu[0].as_f64().unwrap() - 0.0254).abs() < 1e-12);
        // Check complex entity #15
        let unit = detect_primary_unit(&parsed);
        assert_eq!(unit.label, "in");
        assert!((unit.scale_to_mm - 25.4).abs() < 1e-9);
    }

    #[test]
    fn unit_conversion_normalizes_inches_to_mm() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inch_plate.step");
        std::fs::write(&path, SAMPLE_BOX_STEP).unwrap();
        let idx = index_file(&path, CadFormat::Step).unwrap();
        let g = idx.geometry_3d.expect("geometry_3d");
        assert_eq!(g.units, "in");
        assert_eq!(g.schema.as_deref(), Some("AP242_MANAGED_MODEL_BASED_3D_ENGINEERING"));
        assert_eq!(g.parts, vec!["TestBox"]);
        let bb = g.bbox_mm.expect("bbox_mm");
        // 2 in x 1 in = 50.8 mm x 25.4 mm
        assert!((bb.size_mm[0] - 50.8).abs() < 1e-6, "got {:?}", bb.size_mm);
        assert!((bb.size_mm[1] - 25.4).abs() < 1e-6, "got {:?}", bb.size_mm);
        assert_eq!(g.triangle_count, 2);
    }

    #[test]
    fn rigid_placement_transform_and_inverse_compose_accurately() {
        // 90-degree rotation around Z + translation (10, 20, 30)
        let xf = RigidXf::from_frame(
            Vec3::new(10.0, 20.0, 30.0),
            Some(Vec3::new(0.0, 0.0, 1.0)),
            Some(Vec3::new(0.0, 1.0, 0.0)),
        );
        let p = Vec3::new(3.0, 4.0, 5.0);
        let mapped = xf.apply_point(p);
        // x' = (0,1,0), y' = (-1,0,0), z' = (0,0,1) -> (10 - 4, 20 + 3, 30 + 5) = (6, 23, 35)
        assert!((mapped - Vec3::new(6.0, 23.0, 35.0)).length() < 1e-9);
        let roundtrip = xf.inverse().apply_point(mapped);
        assert!((roundtrip - p).length() < 1e-9);

        let id = xf.compose(&xf.inverse());
        assert!((id.apply_point(p) - p).length() < 1e-9);
    }

    #[test]
    fn circle_and_bspline_curve_tessellation_produce_smooth_polylines() {
        let xf = RigidXf::IDENTITY;
        let full = sample_conic_arc(
            &xf,
            10.0,
            10.0,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(10.0, 0.0, 0.0),
            true,
            true,
        );
        assert!(full.len() >= 33);
        for p in &full {
            assert!((p.length() - 10.0).abs() < 1e-6);
        }

        // Quarter circle arc from (10,0,0) to (0,10,0)
        let arc = sample_conic_arc(
            &xf,
            10.0,
            10.0,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(0.0, 10.0, 0.0),
            false,
            true,
        );
        assert!(arc.len() >= 5);
        assert!((arc[arc.len() / 2].x - 10.0 * (PI / 4.0).cos()).abs() < 0.2);

        // Cubic Bezier B-spline curve evaluation
        let ctrl = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 10.0, 0.0),
            Vec3::new(10.0, 10.0, 0.0),
            Vec3::new(10.0, 0.0, 0.0),
        ];
        let knots = vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
        let mid = eval_bspline_curve(&ctrl, None, 3, &knots, 0.5).unwrap();
        assert!((mid - Vec3::new(5.0, 7.5, 0.0)).length() < 1e-9);
    }

    #[test]
    fn planar_face_with_hole_ear_clips_cleanly() {
        // 10x10 outer square with a 4x4 inner square hole -> expected area = 100 - 16 = 84
        let outer = FaceLoop {
            is_outer: true,
            points: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(10.0, 0.0, 0.0),
                Vec3::new(10.0, 10.0, 0.0),
                Vec3::new(0.0, 10.0, 0.0),
            ],
        };
        let hole = FaceLoop {
            is_outer: false,
            points: vec![
                Vec3::new(3.0, 3.0, 0.0),
                Vec3::new(7.0, 3.0, 0.0),
                Vec3::new(7.0, 7.0, 0.0),
                Vec3::new(3.0, 7.0, 0.0),
            ],
        };
        let mut mesh = TriMesh::new();
        tessellate_planar_face(&[outer, hole], &RigidXf::IDENTITY, true, &mut mesh);
        assert!((mesh.surface_area() - 84.0).abs() < 1e-6, "got {}", mesh.surface_area());
    }

    #[test]
    fn malformed_step_files_return_err_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let cases: &[(&str, &[u8])] = &[
            ("empty.step", b""),
            ("html.step", b"<html><body>404</body></html>"),
            ("no_data.step", b"ISO-10303-21;\nHEADER;\nENDSEC;\nEND-ISO-10303-21;\n"),
            ("unterminated_comment.step", b"ISO-10303-21;\nHEADER; /* oops"),
            ("unterminated_str.step", b"ISO-10303-21;\nDATA;\n#1 = PRODUCT('oops"),
            ("bad_syntax.step", b"ISO-10303-21;\nDATA;\n#1 = CARTESIAN_POINT((((((\n"),
            ("binary_garbage.stp", &[0x00, 0xff, 0xfe, 0x89, 0x50, 0x4e, 0x47]),
        ];
        for (name, bytes) in cases {
            let p = dir.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            let res = index_file(&p, CadFormat::Step);
            assert!(res.is_err(), "expected Err for malformed case {name}, got {res:?}");
        }
    }
}
