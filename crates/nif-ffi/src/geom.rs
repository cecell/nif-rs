//! Shape placement shared by `nif_intersect` and `nif_vbo`: the same scene
//! walk and skinned rest pose BOUNDS uses (`inspect::prepare_walk`,
//! `inspect::skinned_points`), so every export places a shape identically.

use nif_header::{NifBlock, NifExtras, NifFile, NifShapeBlock};

use crate::inspect::{IDENT, Walk, Xf, prepare_walk, skin_instance, skinned_points};

/// One renderable shape with its vertices in the mesh's root space (the root
/// node's own transform excluded, as for BOUNDS `aabb`).
pub(crate) struct PlacedShape<'a> {
    pub block: usize,
    pub shape: &'a NifShapeBlock,
    pub hidden: bool,
    pub skinned: bool,
    /// BOUNDS placement label (`node_chain`, `skin_weighted`, ...).
    pub placement: &'static str,
    /// Root-space positions, one per vertex.
    pub points: Vec<[f32; 3]>,
    /// The shape's own world transform (identity-rooted); `None` for skinned
    /// shapes (their bones place them).
    pub world: Option<Xf>,
}

/// Every shape BOUNDS would measure (particle systems, empty and non-finite
/// shapes are left out and named in the second value).
pub(crate) fn placed_shapes<'a>(
    nif: &'a NifFile,
    extras: &NifExtras,
) -> (Vec<PlacedShape<'a>>, Vec<String>) {
    let (walk, placed, physics_rig): (Walk<'a>, _, _) = prepare_walk(nif);
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for (block, hidden, orphan) in placed {
        let Some(NifBlock::Shape(s)) = nif.block(block) else {
            continue;
        };
        if matches!(
            s.block_type.as_str(),
            "NiParticleSystem" | "BSStripParticleSystem"
        ) {
            skipped.push(format!("{}: particle system", s.name));
            continue;
        }
        if s.verts.is_empty() {
            continue;
        }
        let si = skin_instance(nif, s);
        let (points, placement, world, skinned) = match si {
            Some(si) => {
                let (pts, placement) = skinned_points(nif, s, si, &walk.world, physics_rig, extras);
                (pts, placement, None, true)
            }
            None => {
                let xf = if orphan {
                    Xf::from_parts(s.rotation, s.translation, s.scale)
                } else {
                    walk.world[block].unwrap_or(IDENT)
                };
                let placement = if orphan {
                    "orphan_own_transform"
                } else {
                    "node_chain"
                };
                (
                    s.verts.iter().map(|&v| xf.apply(v)).collect(),
                    placement,
                    Some(xf),
                    false,
                )
            }
        };
        if points.iter().any(|p| p.iter().any(|c| !c.is_finite())) {
            skipped.push(format!("{}: non-finite vertices", s.name));
            continue;
        }
        out.push(PlacedShape {
            block,
            shape: s,
            hidden,
            skinned,
            placement,
            points,
            world,
        });
    }
    (out, skipped)
}

/// A shape's triangles as root-space positions (indices out of range dropped).
pub(crate) fn world_tris(p: &PlacedShape<'_>) -> Vec<[[f32; 3]; 3]> {
    p.shape
        .tris
        .iter()
        .filter_map(|t| {
            let v = |i: u16| p.points.get(usize::from(i)).copied();
            Some([v(t[0])?, v(t[1])?, v(t[2])?])
        })
        .collect()
}
