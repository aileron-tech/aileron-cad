//! Recover BLOCK origins and R2013+ fit data lost by acadrust 0.4.
use crate::format::CadFormat;
use acadrust::entities::{EntityType, LwVertex};
use acadrust::io::dwg::dwg_stream_readers::{
    handle_reader,
    object_reader::{tables, DwgObjectReader},
};
use acadrust::io::dxf::GroupCodeValueType;
use acadrust::types::Vector2;
use acadrust::types::Vector3;
use acadrust::{CadDocument, DwgReader};
use std::collections::HashMap;
use std::path::Path;

pub(super) type Origins = HashMap<String, Vector3>;
type ReadResult<T> = Result<T, Box<dyn std::error::Error>>;

pub(super) fn read(
    path: &Path,
    format: CadFormat,
    doc: &mut CadDocument,
) -> Result<Origins, String> {
    let modern = format == CadFormat::Dwg && doc.version >= acadrust::DxfVersion::AC1027;
    if format == CadFormat::Dwg
        && !doc.entities().any(|e| {
            matches!(e, EntityType::Insert(_) | EntityType::Solid3D(_))
                || (modern && matches!(e, EntityType::Spline(_) | EntityType::LwPolyline(_)))
        })
    {
        return Ok(Origins::new());
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match format {
        CadFormat::Dwg => dwg(path, doc),
        _ => dxf(path, doc),
    }))
    .map_err(|_| "invalid block or spline record")?
    .map_err(|e| format!("read block or spline: {e}"))
}

fn dwg(path: &Path, doc: &mut CadDocument) -> ReadResult<Origins> {
    let mut reader = DwgReader::from_file(path)?;
    let info = reader.read_file_header()?;
    let handles = reader.get_section_buffer("AcDb:Handles", &info)?;
    let objects = reader.get_section_buffer("AcDb:AcDbObjects", &info)?;
    let records =
        DwgObjectReader::new(objects, doc.version, handle_reader::read_handles(&handles)?)?;
    let mut origins = Origins::new();
    for block in doc.block_records.iter() {
        let Some(offset) = records.offset_for(block.handle.value()) else {
            continue;
        };
        let pos = offset
            .checked_sub(info.objects_base_offset)
            .ok_or("invalid block offset")?;
        let (kind, mut data) = records.read_record_at(pos.try_into()?)?;
        records.read_common_non_entity_data(&mut data, kind);
        let header = tables::read_block_header(&mut data, records.version());
        // Anonymous blocks can share a raw name. Use the resolved record name.
        origins.insert(block.name.to_uppercase(), header.base_point);
    }
    if doc.version >= acadrust::DxfVersion::AC1027 {
        if doc.entities().any(|e| matches!(e, EntityType::Solid3D(_))) {
            let section = reader.get_section_buffer("AcDb:AcDsPrototype_1b", &info)?;
            let mut blobs = super::solid::by_handle(&section);
            for e in doc.entities_mut() {
                if let EntityType::Solid3D(s) = e {
                    s.acis_data.sab_data =
                        blobs.remove(&s.common.handle.value()).unwrap_or_default();
                }
            }
        }
        for entity in doc.entities_mut() {
            // acadrust 0.4 reads BE instead of 3BD for an explicit normal.
            if let EntityType::LwPolyline(p) = entity {
                if (p.normal.length() - 1.).abs() > 1e-8 || !p.normal.length().is_finite() {
                    let offset = records
                        .offset_for(p.common.handle.value())
                        .ok_or("missing polyline")?;
                    let pos = offset
                        .checked_sub(info.objects_base_offset)
                        .ok_or("invalid polyline offset")?;
                    let (kind, mut data) = records.read_record_at(pos.try_into()?)?;
                    records.read_common_entity_data(&mut data, kind);
                    let flags = data.read_bit_short();
                    if flags & 1 == 0 || flags & (2 | 16 | 32 | 1024) != 0 {
                        return Err("invalid polyline normal".into());
                    }
                    if flags & 4 != 0 {
                        p.constant_width = data.read_bit_double();
                    }
                    if flags & 8 != 0 {
                        p.elevation = data.read_bit_double();
                    }
                    p.normal = data.read_3bit_double();
                    let n = data.read_bit_long();
                    if !(1..=1_000_000).contains(&n) {
                        return Err("invalid vertex count".into());
                    }
                    let mut v = Vector2::new(data.read_raw_double(), data.read_raw_double());
                    p.vertices = vec![LwVertex::new(v)];
                    for _ in 1..n {
                        v = Vector2::new(
                            data.read_bit_double_with_default(v.x),
                            data.read_bit_double_with_default(v.y),
                        );
                        p.vertices.push(LwVertex::new(v));
                    }
                }
            }
            let EntityType::Spline(s) = entity else {
                continue;
            };
            let offset = records
                .offset_for(s.common.handle.value())
                .ok_or("missing spline offset")?;
            let pos = offset
                .checked_sub(info.objects_base_offset)
                .ok_or("invalid spline offset")?;
            let (kind, mut data) = records.read_record_at(pos.try_into()?)?;
            records.read_common_entity_data(&mut data, kind);
            let scenario = data.read_bit_long();
            let flags = data.read_bit_long();
            let parameterization = data.read_bit_long();
            // Since R2013 the fit flag overrides scenario 1 unless knots are custom.
            if scenario == 1 && flags & 1 != 0 && parameterization != 15 {
                s.degree = data.read_bit_long();
                let _tolerance = data.read_bit_double();
                let _tangents = (data.read_3bit_double(), data.read_3bit_double());
                let count = data.read_bit_long();
                if !(2..=1_000_000).contains(&count) {
                    return Err("invalid spline fit point count".into());
                }
                s.flags = Default::default();
                s.weights.clear();
                s.knots.clear();
                s.control_points.clear();
                s.fit_points = (0..count).map(|_| data.read_3bit_double()).collect();
            }
        }
    }
    Ok(origins)
}

fn dxf(path: &Path, doc: &mut CadDocument) -> ReadResult<Origins> {
    let mut bytes = std::fs::read(path)?;
    if bytes.windows(7).any(|s| s == b"COMMENT") {
        if let Some(cleaned) = crate::dxf::without_comments(path) {
            bytes = cleaned;
        }
    }
    let mut layer = false;
    let mut layer_name = String::new();
    let solids = doc.entities().any(|e| matches!(e, EntityType::Solid3D(_)));
    let mut record = false;
    let mut handle = None;
    let mut asm = false;
    let mut bodies = HashMap::<u64, Vec<u8>>::new();
    let mut origins = Origins::new();
    let mut block = false;
    let mut name = String::new();
    let mut base = Vector3::ZERO;
    let mut in_path = false;
    let mut straight = true;
    let mut paths = Vec::new();
    let mut consume = |code: i32, value: &str| -> ReadResult<bool> {
        match code {
            0 => {
                layer = value == "LAYER";
                layer_name.clear();
                record = value == "ACDSRECORD";
                handle = None;
                asm = false;
                if block {
                    origins.insert(name.clone(), base);
                }
                block = value == "BLOCK";
                if block {
                    name.clear();
                    straight = true;
                }
                if value == "POLYLINE" {
                    in_path = true;
                }
                if value == "SEQEND" {
                    in_path = false;
                }
                if value == "ENDBLK"
                    && straight
                    && !name.starts_with("*MODEL_SPACE")
                    && !name.starts_with("*PAPER_SPACE")
                {
                    if let Some(record) = doc.block_records.get(&name) {
                        paths.extend_from_slice(&record.entity_handles);
                    }
                }
                base = Vector3::ZERO;
                if value == "ENDSEC" && !origins.is_empty() && !solids {
                    return Ok(true);
                }
            }
            2 if layer => layer_name = value.to_owned(),
            62 if layer => {
                // Off is the sign of the ACI color, independent of frozen flags.
                if let Some(l) = doc.layers.get_mut(&layer_name) {
                    l.flags.off = value.parse::<i16>()? < 0;
                }
            }
            320 if record => handle = Some(u64::from_str_radix(value, 16)?),
            2 if record => asm = value == "ASM_Data",
            310 if asm => {
                let bytes = bodies
                    .entry(handle.ok_or("missing ACIS handle")?)
                    .or_default();
                if !value.is_ascii() || !value.len().is_multiple_of(2) {
                    return Err("invalid SAB hex".into());
                }
                for i in (0..value.len()).step_by(2) {
                    bytes.push(u8::from_str_radix(&value[i..i + 2], 16)?);
                }
            }
            2 if block => name = value.to_uppercase(),
            10 if block => base.x = value.parse()?,
            20 if block => base.y = value.parse()?,
            30 if block => base.z = value.parse()?,
            // The DXF reader drops legacy bulges, flags and elevation.
            // Only admit plain vertex chains when the source confirms them.
            30 | 39 | 42 | 210 | 220 if in_path => straight &= value.parse::<f64>()? == 0.,
            230 if in_path => straight &= value.parse::<f64>()? == 1.,
            70 if in_path => straight &= value.parse::<u16>()? & !129 == 0,
            _ => {}
        }
        Ok(false)
    };
    if let Some(mut data) = bytes.strip_prefix(b"AutoCAD Binary DXF\r\n\x1a\0") {
        let legacy = data.get(1) != Some(&0);
        while !data.is_empty() {
            let (code, value) = binary_group(&mut data, legacy)?;
            if consume(code, &value)? {
                break;
            }
        }
    } else {
        let text = String::from_utf8_lossy(&bytes);
        let mut lines = text.lines();
        while let Some(key) = lines.next() {
            if key.trim().is_empty() {
                continue;
            }
            let value = lines.next().ok_or("missing DXF group value")?;
            if consume(
                key.trim_start_matches('\u{feff}').trim().parse()?,
                value.trim(),
            )? {
                break;
            }
        }
    }
    if solids {
        for entity in doc.entities_mut() {
            if let EntityType::Solid3D(s) = entity {
                if let Some(blob) = bodies.remove(&s.common.handle.value()) {
                    s.acis_data.sab_data = blob;
                }
            }
        }
    }
    for handle in paths {
        use acadrust::entities::{Polyline2D, Vertex2D};
        let Some(entity) = doc.get_entity_mut(handle) else {
            continue;
        };
        if let EntityType::Polyline(p) = entity {
            let mut plain = Polyline2D::new();
            plain.common = p.common.clone();
            // Polyline::new sets a synthetic 3D flag even for plain DXF paths.
            if p.is_closed() {
                plain.close();
            }
            plain.vertices = p
                .vertices
                .iter()
                .map(|v| Vertex2D::new(v.location))
                .collect();
            *entity = EntityType::Polyline2D(plain);
        }
    }
    Ok(origins)
}

// The dependency exposes the group type mapping but keeps its stream reader private.
fn binary_group(data: &mut &[u8], legacy: bool) -> ReadResult<(i32, String)> {
    use std::io::Read;
    use GroupCodeValueType as Type;
    fn take<const N: usize>(data: &mut &[u8]) -> std::io::Result<[u8; N]> {
        let mut bytes = [0; N];
        data.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    let code = if legacy && data.first() != Some(&255) {
        i32::from(take::<1>(data)?[0])
    } else {
        if legacy {
            take::<1>(data)?;
        }
        i32::from(i16::from_le_bytes(take(data)?))
    };
    let mut value = String::new();
    let skip = match GroupCodeValueType::from_raw_code(code) {
        Type::String | Type::Handle => {
            let n = data
                .iter()
                .position(|b| *b == 0)
                .ok_or("unterminated string")?;
            if matches!(code, 0 | 2 | 320) {
                value = String::from_utf8_lossy(&data[..n]).into_owned();
            }
            n + 1
        }
        Type::Int16 if matches!(code, 62 | 70) => {
            value = i16::from_le_bytes(take(data)?).to_string();
            0
        }
        Type::Double if matches!(code, 10 | 20 | 30 | 39 | 42 | 210 | 220 | 230) => {
            value = f64::from_le_bytes(take(data)?).to_string();
            0
        }
        Type::Double | Type::Int64 => 8,
        Type::Int32 => 4,
        Type::Int16 | Type::Byte => 2,
        Type::Bool => 1,
        Type::BinaryData => {
            let n = take::<1>(data)?[0] as usize;
            if code == 310 {
                use std::fmt::Write;
                for byte in data.get(..n).ok_or("truncated binary DXF")? {
                    write!(value, "{byte:02x}")?;
                }
            }
            n
        }
        _ => return Err(format!("unknown group {code}").into()),
    };
    *data = data.get(skip..).ok_or("truncated binary DXF")?;
    Ok((code, value))
}
