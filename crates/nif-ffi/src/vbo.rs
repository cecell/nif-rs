//! `nif_vbo` core: GPU-ready vertex / index buffers for every shape of a NIF,
//! packed into one blob, plus a JSON layout describing it. No FFI in here.
//!
//! Placement is the one BOUNDS uses (`geom::placed_shapes`): node transforms
//! applied into the mesh's root space (the root node's own transform
//! excluded), skinned shapes in their bind-pose rest shape. Flags change that
//! (see the `VBO_*` constants).

use nif_header::{NifBlock, NifFile, NifShapeBlock};
use serde_json::{Value, json};

use crate::geom::placed_shapes;
use crate::inspect::{
    IDENT, InspectError, Xf, code, err, jf, jvec3, parse_checked, prepare_walk, rot_apply,
    skin_instance, skin_matrices, textures_section,
};

/// Normals, f32 x3 (default `0 0 1` where the shape has none).
pub const VBO_NORMAL: u32 = 1 << 0;
/// UVs, f32 x2.
pub const VBO_UV: u32 = 1 << 1;
/// Vertex colour, u8 x4 RGBA unorm (default white).
pub const VBO_COLOR: u32 = 1 << 2;
/// Tangents, f32 x3 (default `1 0 0`).
pub const VBO_TANGENT: u32 = 1 << 3;
/// Bitangents, f32 x3 (default `0 1 0`).
pub const VBO_BITANGENT: u32 = 1 << 4;
/// Index buffers are u16 instead of u32.
pub const VBO_INDEX_U16: u32 = 1 << 8;
/// Do not apply node transforms: positions stay shape-local and the layout
/// gives each shape's transform instead.
pub const VBO_NO_TRANSFORM: u32 = 1 << 9;
/// Skinned shapes keep bind-space (unposed) positions and gain a `u8 x4` bone
/// index and an `f32 x4` weight attribute; the layout lists bone names and
/// bind matrices for GPU skinning.
pub const VBO_BIND_SKIN: u32 = 1 << 10;

const KNOWN: u32 = VBO_NORMAL
    | VBO_UV
    | VBO_COLOR
    | VBO_TANGENT
    | VBO_BITANGENT
    | VBO_INDEX_U16
    | VBO_NO_TRANSFORM
    | VBO_BIND_SKIN;

/// Most bytes of blob we will build.
pub const MAX_BLOB: usize = 1 << 30;

/// Result of [`vbo`].
pub struct Vbo {
    pub blob: Vec<u8>,
    pub layout: Value,
}

struct Attr {
    name: &'static str,
    format: &'static str,
    size: usize,
}

fn xf_json(x: &Xf) -> Value {
    json!({
        "rotation": x.rot.iter().map(|&c| jf(c)).collect::<Vec<_>>(),
        "translation": jvec3(x.trans),
        "scale": jf(x.scale),
    })
}

fn pad4(b: &mut Vec<u8>) {
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
}

fn norm(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { v.map(|c| c / l) } else { v }
}

/// How a shape's direction vectors (normals, tangents) follow its positions.
enum DirXf {
    None,
    Rot(Xf),
    Skin(Vec<Xf>, bool),
}

fn dir_apply(d: &DirXf, s: &NifShapeBlock, i: usize, v: [f32; 3]) -> [f32; 3] {
    match d {
        // Still re-normalised: the stored bytes are quantised (|n| != 1).
        DirXf::None => norm(v),
        DirXf::Rot(x) => norm(rot_apply(&x.rot, v)),
        DirXf::Skin(mats, weighted) => {
            let first = |v| norm(rot_apply(&mats[0].rot, v));
            if !*weighted {
                return first(v);
            }
            let (Some(w), Some(ix)) = (&s.bone_weights, &s.bone_indices) else {
                return first(v);
            };
            let (Some(w), Some(ix)) = (w.get(i), ix.get(i)) else {
                return first(v);
            };
            let mut acc = [0f32; 3];
            let mut sum = 0f32;
            for k in 0..4 {
                if w[k] > 0.0
                    && let Some(m) = mats.get(ix[k] as usize)
                {
                    let r = rot_apply(&m.rot, v);
                    for (a, c) in acc.iter_mut().zip(r) {
                        *a += w[k] * c;
                    }
                    sum += w[k];
                }
            }
            if sum > 0.0 { norm(acc) } else { first(v) }
        }
    }
}

fn alpha_json(nif: &NifFile, s: &NifShapeBlock) -> Value {
    let Ok(i) = usize::try_from(s.alpha_ref) else {
        return Value::Null;
    };
    match nif.block(i) {
        // The alpha property's flags are the block's last three bytes (u16 + u8).
        Some(NifBlock::Other { raw, .. }) if raw.len() >= 3 => {
            let n = raw.len();
            json!({
                "block": i,
                "flags": u16::from_le_bytes([raw[n - 3], raw[n - 2]]),
                "threshold": raw[n - 1],
            })
        }
        _ => Value::Null,
    }
}

fn shader_json(nif: &NifFile, s: &NifShapeBlock) -> Value {
    let Ok(i) = usize::try_from(s.shader_ref) else {
        return Value::Null;
    };
    match nif.block(i) {
        Some(NifBlock::Shader(sh)) => json!({
            "block": i,
            "type": sh.block_type,
            "shader_type": sh.shader_type,
            "flags1": sh.shader_flags_1,
            "flags2": sh.shader_flags_2,
            "uv_offset": [jf(sh.uv_offset[0]), jf(sh.uv_offset[1])],
            "uv_scale": [jf(sh.uv_scale[0]), jf(sh.uv_scale[1])],
        }),
        _ => Value::Null,
    }
}

fn skin_json(nif: &NifFile, s: &NifShapeBlock, worlds: &[Option<Xf>]) -> Value {
    let Some(si) = skin_instance(nif, s) else {
        return Value::Null;
    };
    let Some(NifBlock::SkinData(sd)) = usize::try_from(si.skin_data_ref)
        .ok()
        .and_then(|i| nif.block(i))
    else {
        return Value::Null;
    };
    let bones: Vec<Value> = si
        .bone_refs
        .iter()
        .enumerate()
        .map(|(j, &r)| {
            let name = usize::try_from(r)
                .ok()
                .and_then(|u| nif.block(u))
                .and_then(|b| match b {
                    NifBlock::Node(n) => Some(n.name.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let world = usize::try_from(r)
                .ok()
                .and_then(|u| worlds.get(u).copied().flatten());
            let bind = sd.bone_transforms.get(j).map(Xf::from_skin);
            json!({
                "index": j,
                "block": r,
                "name": name,
                "skin_to_bone": bind.as_ref().map(xf_json),
                "bone_world": world.as_ref().map(xf_json),
            })
        })
        .collect();
    json!({
        "overall_transform": xf_json(&Xf::from_skin(&sd.overall_transform)),
        "bones": bones,
    })
}

/// Build the blob and layout.
pub fn vbo(buf: &[u8], flags: u32) -> Result<Vbo, InspectError> {
    if flags & !KNOWN != 0 {
        return Err(err(
            code::UNSUPPORTED_FLAGS,
            format!("unknown flags bits {:#x}", flags & !KNOWN),
        ));
    }
    let (nif, extras) = parse_checked(buf, true)?;
    let (placed, skipped) = placed_shapes(&nif, &extras);
    let (walk, _, _) = prepare_walk(&nif);
    let textures = textures_section(&nif, &extras, buf);
    let tex_for = |block: usize| -> Value {
        textures
            .as_array()
            .and_then(|a| a.iter().find(|t| t["shape_block"] == json!(block)))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let u16_idx = flags & VBO_INDEX_U16 != 0;
    let mut blob: Vec<u8> = Vec::new();
    let mut shapes_out = Vec::new();

    for p in &placed {
        let s = p.shape;
        let n = p.points.len();
        let bind_skin = p.skinned && flags & VBO_BIND_SKIN != 0;
        let raw_space = flags & VBO_NO_TRANSFORM != 0 || bind_skin;
        let positions: &[[f32; 3]] = if raw_space { &s.verts } else { &p.points };
        let n = n.min(positions.len());

        // Direction vectors follow the positions.
        let dir = if raw_space {
            DirXf::None
        } else if p.skinned {
            let weighted = p.placement == "skin_weighted";
            match skin_instance(&nif, s)
                .and_then(|si| skin_matrices(&nif, si, &walk.world).ok())
                .filter(|_| {
                    p.placement.starts_with("skin_") && p.placement != "skin_unposed_physics_rig"
                }) {
                Some(m) => DirXf::Skin(m, weighted),
                None => DirXf::None,
            }
        } else {
            DirXf::Rot(p.world.unwrap_or(IDENT))
        };

        // Attribute list.
        let mut attrs = vec![Attr {
            name: "position",
            format: "f32x3",
            size: 12,
        }];
        let mut present: Vec<bool> = vec![true];
        let mut add =
            |cond: bool, name: &'static str, format: &'static str, size: usize, has: bool| {
                if cond {
                    attrs.push(Attr { name, format, size });
                    present.push(has);
                }
            };
        add(
            flags & VBO_NORMAL != 0,
            "normal",
            "f32x3",
            12,
            s.normals.is_some(),
        );
        add(flags & VBO_UV != 0, "uv", "f32x2", 8, s.uvs.is_some());
        add(
            flags & VBO_COLOR != 0,
            "color",
            "u8x4_unorm",
            4,
            s.vertex_colors.is_some(),
        );
        add(
            flags & VBO_TANGENT != 0,
            "tangent",
            "f32x3",
            12,
            s.tangents.is_some(),
        );
        add(
            flags & VBO_BITANGENT != 0,
            "bitangent",
            "f32x3",
            12,
            s.bitangents.is_some(),
        );
        let has_w = s.bone_weights.is_some() && s.bone_indices.is_some();
        add(bind_skin, "bone_indices", "u8x4", 4, has_w);
        add(bind_skin, "bone_weights", "f32x4", 16, has_w);
        let stride: usize = attrs.iter().map(|a| a.size).sum();

        let need = n
            .checked_mul(stride)
            .and_then(|v| v.checked_add(s.tris.len() * if u16_idx { 6 } else { 12 }))
            .and_then(|v| v.checked_add(blob.len()));
        if need.is_none_or(|v| v > MAX_BLOB) {
            return Err(err(
                code::TOO_LARGE,
                "vertex data exceeds the 1 GiB blob limit",
            ));
        }

        pad4(&mut blob);
        let vertex_offset = blob.len();
        for (i, pos) in positions.iter().enumerate().take(n) {
            for a in &attrs {
                match a.name {
                    "position" => {
                        for c in *pos {
                            blob.extend_from_slice(&c.to_le_bytes());
                        }
                    }
                    "normal" => {
                        let v = s
                            .normals
                            .as_ref()
                            .and_then(|x| x.get(i))
                            .copied()
                            .unwrap_or([0.0, 0.0, 1.0]);
                        for c in dir_apply(&dir, s, i, v) {
                            blob.extend_from_slice(&c.to_le_bytes());
                        }
                    }
                    "uv" => {
                        let v = s
                            .uvs
                            .as_ref()
                            .and_then(|x| x.get(i))
                            .copied()
                            .unwrap_or([0.0; 2]);
                        for c in v {
                            blob.extend_from_slice(&c.to_le_bytes());
                        }
                    }
                    "color" => {
                        let v = s
                            .vertex_colors
                            .as_ref()
                            .and_then(|x| x.get(i))
                            .copied()
                            .unwrap_or([1.0; 4]);
                        for c in v {
                            blob.push((c.clamp(0.0, 1.0) * 255.0).round() as u8);
                        }
                    }
                    "tangent" | "bitangent" => {
                        let (src, dflt) = if a.name == "tangent" {
                            (&s.tangents, [1.0, 0.0, 0.0])
                        } else {
                            (&s.bitangents, [0.0, 1.0, 0.0])
                        };
                        let v = src.as_ref().and_then(|x| x.get(i)).copied().unwrap_or(dflt);
                        for c in dir_apply(&dir, s, i, v) {
                            blob.extend_from_slice(&c.to_le_bytes());
                        }
                    }
                    "bone_indices" => {
                        let v = s
                            .bone_indices
                            .as_ref()
                            .and_then(|x| x.get(i))
                            .copied()
                            .unwrap_or([0; 4]);
                        blob.extend_from_slice(&v);
                    }
                    _ => {
                        let v = s
                            .bone_weights
                            .as_ref()
                            .and_then(|x| x.get(i))
                            .copied()
                            .unwrap_or([0.0; 4]);
                        for c in v {
                            blob.extend_from_slice(&c.to_le_bytes());
                        }
                    }
                }
            }
        }
        pad4(&mut blob);
        let index_offset = blob.len();
        let mut dropped = 0usize;
        let mut index_count = 0usize;
        for t in &s.tris {
            if t.iter().any(|&i| usize::from(i) >= n) {
                dropped += 1;
                continue;
            }
            for &i in t {
                if u16_idx {
                    blob.extend_from_slice(&i.to_le_bytes());
                } else {
                    blob.extend_from_slice(&u32::from(i).to_le_bytes());
                }
                index_count += 1;
            }
        }
        pad4(&mut blob);

        let mut off = 0usize;
        let attr_json: Vec<Value> = attrs
            .iter()
            .zip(&present)
            .map(|(a, &has)| {
                let o = off;
                off += a.size;
                json!({ "name": a.name, "offset": o, "format": a.format, "present": has })
            })
            .collect();
        let mut e = json!({
            "name": s.name,
            "block": p.block,
            "type": s.block_type,
            "vertex_offset": vertex_offset,
            "vertex_count": n,
            "stride": stride,
            "attributes": attr_json,
            "index_offset": index_offset,
            "index_count": index_count,
            "index_format": if u16_idx { "u16" } else { "u32" },
            "dropped_triangles": dropped,
            "hidden": p.hidden,
            "skinned": p.skinned,
            "placement": p.placement,
            "space": if raw_space { "shape_local" } else { "root" },
            "textures": tex_for(p.block),
            "shader": shader_json(&nif, s),
            "alpha": alpha_json(&nif, s),
        });
        let obj = e.as_object_mut().expect("object");
        if flags & VBO_NO_TRANSFORM != 0 && !p.skinned {
            obj.insert(
                "transform".into(),
                p.world.as_ref().map_or(Value::Null, xf_json),
            );
        }
        // A skinned shape left in bind space (BIND_SKIN, or NO_TRANSFORM) is
        // placed by its bones, so the layout must carry them.
        if p.skinned && raw_space {
            obj.insert("skin".into(), skin_json(&nif, s, &walk.world));
        }
        shapes_out.push(e);
    }

    Ok(Vbo {
        layout: json!({
            "flags": flags,
            "blob_len": blob.len(),
            "shapes": shapes_out,
            "skipped": skipped,
        }),
        blob,
    })
}
