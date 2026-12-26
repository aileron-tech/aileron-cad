//! Extract a searchable index document from CAD, STEP, PCB, and 3D-print files.

use std::collections::BTreeMap;

use acadrust::document::CadDocument;
use acadrust::entities::EntityType;
use serde::{Deserialize, Serialize};

use crate::text::{decode_text_codes, strip_mtext};
use crate::CadFormat;

const MAX_TEXT_SAMPLES: usize = 60;
const MAX_ATTRS: usize = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutMeta {
    pub name: String,
    pub paper_w: f64,
    pub paper_h: f64,
    pub entity_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attr {
    pub tag: String,
    pub value: String,
}

/// Axis-aligned 3D bounding box in millimetres.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
pub struct BBox3Meta {
    pub min_mm: [f64; 3],
    pub max_mm: [f64; 3],
    pub size_mm: [f64; 3],
}

/// Assembly hierarchy node (STEP AP214/AP242 or multi-part 3MF).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AssemblyNodeMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    pub instance_count: usize,
}

/// Structured 3D CAD / mesh geometry metadata (STEP, STL, 3MF, OBJ).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Geometry3dMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub units: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox_mm: Option<BBox3Meta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_cm3: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_area_cm2: Option<f64>,
    pub triangle_count: usize,
    pub vertex_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watertight: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifold: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assembly_nodes: Vec<AssemblyNodeMeta>,
}

/// Placed footprint/component on a PCB or schematic.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PcbFootprintMeta {
    pub reference: String,
    pub value: String,
    pub footprint: String,
    pub layer: String,
    pub x_mm: f64,
    pub y_mm: f64,
    pub rotation_deg: f64,
}

/// Aggregated Bill of Materials (BOM) line item.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct BomEntryMeta {
    pub value: String,
    pub footprint: String,
    pub quantity: usize,
    pub references: Vec<String>,
}

/// Excellon drill tool summary.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct DrillToolMeta {
    pub tool: String,
    pub diameter_mm: f64,
    pub hit_count: usize,
}

/// Structured PCB / schematic / Gerber / Excellon drill metadata.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PcbMeta {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_width_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thickness_mm: Option<f64>,
    pub copper_layers: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
    pub net_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nets: Vec<String>,
    pub footprint_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub footprints: Vec<PcbFootprintMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bom: Vec<BomEntryMeta>,
    pub track_count: usize,
    pub via_count: usize,
    pub pad_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drill_tools: Vec<DrillToolMeta>,
    pub drill_hit_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_title: Option<String>,
    pub symbol_count: usize,
}

/// Structured 3D-printing / additive manufacturing metadata (STL, 3MF, OBJ, G-code).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Print3dMeta {
    pub format_variant: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox_mm: Option<BBox3Meta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_cm3: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_area_cm2: Option<f64>,
    pub triangle_count: usize,
    pub vertex_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watertight: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overhang_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filament_used_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filament_used_g: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_print_time_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nozzle_temp_c: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bed_temp_c: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slicer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extrusion_moves: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel_moves: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub object_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexDoc {
    pub file: String,
    #[serde(default)]
    pub format: String,
    pub version: String,
    pub parse_ms: u128,
    pub entity_count: usize,
    pub layer_count: usize,
    pub layers: Vec<String>,
    pub blocks: Vec<String>,
    pub layouts: Vec<LayoutMeta>,
    pub histogram: BTreeMap<String, usize>,
    pub text_samples: Vec<String>,
    pub attributes: Vec<Attr>,
    pub notifications: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_3d: Option<Geometry3dMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pcb: Option<PcbMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub print_3d: Option<Print3dMeta>,
}

impl IndexDoc {
    /// Construct a base `IndexDoc` for any format with empty collections and `None` domain metadata.
    pub fn new(
        file: impl Into<String>,
        format: CadFormat,
        version: impl Into<String>,
        parse_ms: u128,
    ) -> Self {
        Self {
            file: file.into(),
            format: format.as_str().to_string(),
            version: version.into(),
            parse_ms,
            entity_count: 0,
            layer_count: 0,
            layers: Vec::new(),
            blocks: Vec::new(),
            layouts: Vec::new(),
            histogram: BTreeMap::new(),
            text_samples: Vec::new(),
            attributes: Vec::new(),
            notifications: Vec::new(),
            geometry_3d: None,
            pcb: None,
            print_3d: None,
        }
    }
}

fn kind(e: &EntityType) -> &'static str {
    match e {
        EntityType::Point(_) => "Point",
        EntityType::Line(_) => "Line",
        EntityType::Circle(_) => "Circle",
        EntityType::Arc(_) => "Arc",
        EntityType::Ellipse(_) => "Ellipse",
        EntityType::Polyline(_) => "Polyline",
        EntityType::Polyline2D(_) => "Polyline2D",
        EntityType::Polyline3D(_) => "Polyline3D",
        EntityType::LwPolyline(_) => "LwPolyline",
        EntityType::Text(_) => "Text",
        EntityType::MText(_) => "MText",
        EntityType::Spline(_) => "Spline",
        EntityType::Dimension(_) => "Dimension",
        EntityType::Hatch(_) => "Hatch",
        EntityType::Solid(_) => "Solid",
        EntityType::Insert(_) => "Insert",
        EntityType::Viewport(_) => "Viewport",
        EntityType::AttributeDefinition(_) => "AttributeDefinition",
        EntityType::AttributeEntity(_) => "AttributeEntity",
        EntityType::Leader(_) => "Leader",
        EntityType::MultiLeader(_) => "MultiLeader",
        EntityType::MLine(_) => "MLine",
        EntityType::RasterImage(_) => "RasterImage",
        EntityType::Solid3D(_) => "Solid3D",
        EntityType::Face3D(_) => "Face3D",
        EntityType::Region(_) => "Region",
        EntityType::Wipeout(_) => "Wipeout",
        EntityType::Unknown(_) => "Unknown",
        _ => "Other",
    }
}

fn is_user_block(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('*')
        && !name.starts_with("A$")
        && !name.starts_with('_')
}

pub fn extract(doc: &CadDocument, file: &str, parse_ms: u128) -> IndexDoc {
    extract_with_format(doc, CadFormat::Dwg, file, parse_ms)
}

pub fn extract_with_format(
    doc: &CadDocument,
    format: CadFormat,
    file: &str,
    parse_ms: u128,
) -> IndexDoc {
    let mut histogram: BTreeMap<String, usize> = BTreeMap::new();
    let mut text_samples: Vec<String> = Vec::new();
    let mut seen_text = std::collections::HashSet::new();
    let mut attributes: Vec<Attr> = Vec::new();

    for e in doc.entities() {
        *histogram.entry(kind(e).to_string()).or_default() += 1;
        match e {
            EntityType::Text(t) => push_text(&decode_text_codes(&t.value), &mut text_samples, &mut seen_text),
            EntityType::MText(m) => {
                push_text(&decode_text_codes(&strip_mtext(&m.value)), &mut text_samples, &mut seen_text)
            }
            EntityType::AttributeEntity(a) => {
                if attributes.len() < MAX_ATTRS && !a.value.trim().is_empty() {
                    attributes.push(Attr { tag: a.tag.clone(), value: a.value.clone() });
                }
            }
            EntityType::Insert(ins) => {
                for a in &ins.attributes {
                    if attributes.len() < MAX_ATTRS && !a.value.trim().is_empty() {
                        attributes.push(Attr { tag: a.tag.clone(), value: a.value.clone() });
                    }
                }
            }
            _ => {}
        }
    }

    let mut layers: Vec<String> = doc.layers.iter().map(|l| l.name.clone()).collect();
    layers.sort();

    let mut blocks: Vec<String> =
        doc.block_records.iter().map(|b| b.name.clone()).filter(|n| is_user_block(n)).collect();
    blocks.sort();
    blocks.dedup();

    let layouts: Vec<LayoutMeta> = doc
        .objects
        .values()
        .filter_map(|o| match o {
            acadrust::objects::ObjectType::Layout(l) => {
                let ec = doc
                    .block_records
                    .iter()
                    .find(|b| b.handle.value() == l.block_record.value())
                    .map(|b| b.entity_handles.len())
                    .unwrap_or(0);
                Some(LayoutMeta {
                    name: l.name.clone(),
                    paper_w: l.paper_width,
                    paper_h: l.paper_height,
                    entity_count: ec,
                })
            }
            _ => None,
        })
        .collect();

    let notifications: Vec<String> = doc.notifications.iter().map(|n| n.to_string()).collect();

    IndexDoc {
        file: file.to_string(),
        format: format.as_str().to_string(),
        version: format!("{:?}", doc.version),
        parse_ms,
        entity_count: doc.entity_count(),
        layer_count: doc.layers.len(),
        layers,
        blocks,
        layouts,
        histogram,
        text_samples,
        attributes,
        notifications,
        geometry_3d: None,
        pcb: None,
        print_3d: None,
    }
}

fn push_text(s: &str, out: &mut Vec<String>, seen: &mut std::collections::HashSet<String>) {
    let t = s.trim();
    if t.is_empty() || out.len() >= MAX_TEXT_SAMPLES {
        return;
    }
    if seen.insert(t.to_string()) {
        out.push(t.to_string());
    }
}
