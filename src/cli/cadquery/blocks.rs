use super::origins::Origins;
use acadrust::{
    entities::{EntityType, Insert},
    tables::BlockRecord,
    types::Vector3,
    CadDocument,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Placement {
    pub x: Vector3,
    pub y: Vector3,
    pub z: Vector3,
    pub origin: Vector3,
}

impl Placement {
    pub const IDENTITY: Self = Self {
        x: Vector3::UNIT_X,
        y: Vector3::UNIT_Y,
        z: Vector3::UNIT_Z,
        origin: Vector3::ZERO,
    };

    fn vector(self, p: Vector3) -> Vector3 {
        self.x * p.x + self.y * p.y + self.z * p.z
    }

    pub fn point(self, p: Vector3) -> Vector3 {
        self.origin + self.vector(p)
    }

    pub fn matrix(self, scale: f64) -> [[f64; 4]; 3] {
        let p = self.origin * scale;
        [
            [self.x.x, self.y.x, self.z.x, p.x],
            [self.x.y, self.y.y, self.z.y, p.y],
            [self.x.z, self.y.z, self.z.z, p.z],
        ]
    }

    // AutoCAD arbitrary axis algorithm, in the enclosing block's coordinates.
    pub fn ocs(self, normal: Vector3) -> Result<Self, &'static str> {
        let mut z = normal.normalize();
        if !z.length().is_finite() || z.length() == 0. {
            return Err("invalid normal");
        }
        if z.x.abs().max(z.y.abs()) < 1e-12 {
            z = Vector3::UNIT_Z * z.z.signum();
        }
        let reference = if z.x.abs().max(z.y.abs()) < 1. / 64. {
            Vector3::UNIT_Y
        } else {
            Vector3::UNIT_Z
        };
        let x = reference.cross(&z).normalize();
        Ok(Self {
            x: self.vector(x),
            y: self.vector(z.cross(&x)),
            z: self.vector(z),
            origin: self.origin,
        })
    }

    fn child(self, i: &Insert, base: Vector3, col: u16, row: u16) -> Result<Self, String> {
        let frame = self.ocs(i.normal)?;
        let (s, c) = i.rotation.sin_cos();
        let x = frame.x * c + frame.y * s;
        let y = frame.y * c - frame.x * s;
        let mut child = Self {
            x: x * i.x_scale(),
            y: y * i.y_scale(),
            z: frame.z * i.z_scale(),
            origin: frame.point(i.insert_point)
                + x * (f64::from(col) * i.column_spacing)
                + y * (f64::from(row) * i.row_spacing),
        };
        child.origin = child.origin - child.vector(base);
        if !child.matrix(1.).iter().flatten().all(|v| v.is_finite())
            || child.x.cross(&child.y).length() == 0.
        {
            return Err(format!("invalid INSERT transform {:?}", i.block_name));
        }
        Ok(child)
    }
}

#[derive(Clone, Copy, Default)]
struct Visibility {
    suppressed: bool,
    dashed: bool,
}

impl Visibility {
    fn resolve(self, doc: &CadDocument, entity: &EntityType, layer: &str) -> Self {
        let style = doc.layers.get(layer);
        let common = entity.common();
        let is_dashed = |name: &str| {
            matches!(
                name.to_ascii_uppercase().as_str(),
                "HIDDEN" | "HIDDEN2" | "HIDDENX2" | "DASHED" | "DASHED2" | "DASHEDX2"
            )
        };
        let dashed = match common.linetype.to_ascii_uppercase().as_str() {
            "" | "BYLAYER" => style.is_some_and(|l| is_dashed(&l.line_type)),
            "BYBLOCK" => self.dashed,
            other => is_dashed(other),
        };
        Self {
            dashed,
            suppressed: self.suppressed
                || common.invisible
                || style.is_some_and(|l| !l.is_visible()),
        }
    }
}

struct Walker<'a, F> {
    doc: &'a CadDocument,
    origins: &'a Origins,
    path: Vec<&'a str>,
    remaining: usize,
    emit: F,
}

impl<'a, F: FnMut(&'a EntityType, &'a str, Placement, bool) -> Result<(), String>> Walker<'a, F> {
    fn visit(
        &mut self,
        block: &'a BlockRecord,
        parent: &'a str,
        at: Placement,
        parent_style: Visibility,
    ) -> Result<(), String> {
        if self.path.contains(&block.name.as_str()) {
            return Err(format!("recursive block {:?}", block.name));
        }
        if self.path.len() >= 64 {
            return Err("block nesting exceeds 64 levels".into());
        }
        self.path.push(&block.name);
        for h in &block.entity_handles {
            let e = self.doc.get_entity(*h).ok_or("unresolved block entity")?;
            let layer = match e.common().layer.as_str() {
                "0" => parent,
                name => name,
            };
            let style = parent_style.resolve(self.doc, e, layer);
            if let EntityType::Insert(i) = e {
                let target = self
                    .doc
                    .block_records
                    .get(&i.block_name)
                    .ok_or_else(|| format!("unresolved INSERT {:?}", i.block_name))?;
                if target.flags.is_xref
                    || (!target.xref_path.is_empty() && target.entity_handles.is_empty())
                {
                    return Err(format!("external block reference {:?}", target.name));
                }
                let base = self
                    .origins
                    .get(&target.name.to_uppercase())
                    .ok_or_else(|| format!("missing origin for block {:?}", target.name))?;
                // Bound expansion across the whole tree, including nested arrays.
                let count = usize::from(i.row_count) * usize::from(i.column_count);
                self.remaining = self
                    .remaining
                    .checked_sub(count)
                    .ok_or("too many block instances")?;
                for row in 0..i.row_count {
                    for col in 0..i.column_count {
                        self.visit(target, layer, at.child(i, *base, col, row)?, style)?;
                    }
                }
            } else {
                (self.emit)(e, layer, at, style.suppressed || style.dashed)?;
            }
        }
        self.path.pop();
        Ok(())
    }
}

pub(super) fn visit<'a>(
    doc: &'a CadDocument,
    origins: &'a Origins,
    emit: impl FnMut(&'a EntityType, &'a str, Placement, bool) -> Result<(), String>,
) -> Result<(), String> {
    let model = doc
        .block_records
        .get("*Model_Space")
        .ok_or("missing model space")?;
    Walker {
        doc,
        origins,
        emit,
        path: Vec::new(),
        remaining: 100_000,
    }
    .visit(model, "0", Placement::IDENTITY, Visibility::default())
}
