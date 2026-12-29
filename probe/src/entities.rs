//! Classification of DWG entities, independent of file and console I/O.
use std::collections::BTreeMap;

use acadrust::entities::EntityType;

pub(super) fn histogram<'a>(
    entities: impl IntoIterator<Item = &'a EntityType>,
) -> BTreeMap<&'static str, usize> {
    let mut hist: BTreeMap<&'static str, usize> = BTreeMap::new();
    for e in entities {
        *hist.entry(kind(e)).or_default() += 1;
    }
    hist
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
        EntityType::Wipeout(_) => "Wipeout",
        EntityType::Unknown(_) => "Unknown",
        _ => "Other",
    }
}
