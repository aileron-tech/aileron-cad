use super::origins::Origins;
use crate::model::{Aff, P};
use acadrust::{
    entities::{EntityType, Insert},
    tables::BlockRecord,
    types::Vector3,
    CadDocument,
};

#[derive(Clone, Copy)]
pub(super) struct Placement {
    pub xy: Aff,
    z_scale: f64,
    z_offset: f64,
}

impl Placement {
    pub fn z(self, z: f64) -> f64 {
        self.z_offset + self.z_scale * z
    }
    pub fn point(self, p: Vector3) -> Vector3 {
        let q = self.xy.apply(P::new(p.x, p.y));
        Vector3::new(q.x, q.y, self.z(p.z))
    }

    fn child(self, i: &Insert, base: Vector3, col: u16, row: u16) -> Result<Self, String> {
        let n = i.normal;
        if n.x != 0. || n.y != 0. || n.z.abs() != 1. {
            return Err(format!("tilted INSERT {:?}", i.block_name));
        }
        let p = i.insert_point;
        // A -Z normal reverses the object coordinate system's X and Z axes.
        let ocs = Aff::insert(0., 0., 0., n.z, 1.);
        let place = Aff::insert(p.x, p.y, i.rotation, 1., 1.);
        let local = Aff::insert(
            f64::from(col) * i.column_spacing - base.x * i.x_scale(),
            f64::from(row) * i.row_spacing - base.y * i.y_scale(),
            0.,
            i.x_scale(),
            i.y_scale(),
        );
        let xy = self.xy.then(&ocs).then(&place).then(&local);
        let z_scale = self.z_scale * n.z * i.z_scale();
        let z_offset = self.z(n.z * p.z) - base.z * z_scale;
        if ![xy.a, xy.b, xy.c, xy.d, xy.e, xy.f, z_offset, z_scale]
            .iter()
            .all(|v| v.is_finite())
            || xy.a * xy.d == xy.b * xy.c
        {
            return Err(format!("invalid INSERT transform {:?}", i.block_name));
        }
        Ok(Self {
            xy,
            z_offset,
            z_scale,
        })
    }
}

struct Walker<'a, F> {
    doc: &'a CadDocument,
    origins: &'a Origins,
    path: Vec<&'a str>,
    remaining: usize,
    emit: F,
}

impl<'a, F: FnMut(&'a EntityType, &'a str, Placement) -> Result<(), String>> Walker<'a, F> {
    fn visit(
        &mut self,
        block: &'a BlockRecord,
        parent: &'a str,
        at: Placement,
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
                        self.visit(target, layer, at.child(i, *base, col, row)?)?;
                    }
                }
            } else {
                (self.emit)(e, layer, at)?;
            }
        }
        self.path.pop();
        Ok(())
    }
}

pub(super) fn visit<'a>(
    doc: &'a CadDocument,
    origins: &'a Origins,
    emit: impl FnMut(&'a EntityType, &'a str, Placement) -> Result<(), String>,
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
    .visit(
        model,
        "0",
        Placement {
            xy: Aff::IDENTITY,
            z_offset: 0.,
            z_scale: 1.,
        },
    )
}
