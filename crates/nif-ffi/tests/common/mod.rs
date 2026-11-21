//! Synthetic Skyrim NIF builder shared by the integration tests.
#![allow(dead_code)]

pub mod extra;

pub struct Blk {
    pub ty: &'static str,
    pub body: Vec<u8>,
}

fn f(b: &mut Vec<u8>, v: f32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn i(b: &mut Vec<u8>, v: i32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// NiObjectNET (name, 0 extras, controller -1) + NiAVObject (flags, t, R, s, collision).
fn av_prefix(name_idx: i32, flags: u16, t: [f32; 3], rot: [f32; 9], scale: f32) -> Vec<u8> {
    let mut b = Vec::new();
    i(&mut b, name_idx);
    u(&mut b, 0);
    i(&mut b, -1);
    b.extend_from_slice(&flags.to_le_bytes());
    b.extend_from_slice(&[0, 0]);
    for c in t {
        f(&mut b, c);
    }
    for c in rot {
        f(&mut b, c);
    }
    f(&mut b, scale);
    i(&mut b, -1); // collision
    b
}

pub const IDENT_ROT: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
/// 90 degrees about Z, row-major: (1,0,0) -> (0,1,0).
pub const ROT_Z90: [f32; 9] = [0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

pub fn node(name_idx: i32, flags: u16, t: [f32; 3], rot: [f32; 9], s: f32, kids: &[i32]) -> Blk {
    let mut b = av_prefix(name_idx, flags, t, rot, s);
    u(&mut b, kids.len() as u32);
    for &k in kids {
        i(&mut b, k);
    }
    u(&mut b, 0); // num effects
    Blk {
        ty: "NiNode",
        body: b,
    }
}

/// BSTriShape with positions only (vertex_desc 0x001, stride 4 words).
#[allow(clippy::too_many_arguments)]
pub fn shape(
    name_idx: i32,
    flags: u16,
    t: [f32; 3],
    rot: [f32; 9],
    s: f32,
    verts: &[[f32; 3]],
    skin: i32,
    shader: i32,
) -> Blk {
    let mut b = av_prefix(name_idx, flags, t, rot, s);
    b.extend_from_slice(&[0u8; 16]); // bounding sphere
    i(&mut b, skin);
    i(&mut b, shader);
    i(&mut b, -1); // alpha
    let desc: u64 = (0x001u64 << 44) | 4;
    b.extend_from_slice(&desc.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // num_tris (bs 100: u16)
    b.extend_from_slice(&(verts.len() as u16).to_le_bytes());
    u(&mut b, (verts.len() * 16) as u32);
    for v in verts {
        for &c in v {
            f(&mut b, c);
        }
        f(&mut b, 0.0); // pad
    }
    Blk {
        ty: "BSTriShape",
        body: b,
    }
}

/// Positions-only BSTriShape WITH triangles (u16 indices after the vertex data).
#[allow(clippy::too_many_arguments)]
pub fn shape_tris(
    name_idx: i32,
    flags: u16,
    t: [f32; 3],
    rot: [f32; 9],
    s: f32,
    verts: &[[f32; 3]],
    tris: &[[u16; 3]],
    skin: i32,
    shader: i32,
) -> Blk {
    let mut b = av_prefix(name_idx, flags, t, rot, s);
    b.extend_from_slice(&[0u8; 16]);
    i(&mut b, skin);
    i(&mut b, shader);
    i(&mut b, -1);
    let desc: u64 = (0x001u64 << 44) | 4;
    b.extend_from_slice(&desc.to_le_bytes());
    b.extend_from_slice(&(tris.len() as u16).to_le_bytes());
    b.extend_from_slice(&(verts.len() as u16).to_le_bytes());
    u(&mut b, (verts.len() * 16 + tris.len() * 6) as u32);
    for v in verts {
        for &c in v {
            f(&mut b, c);
        }
        f(&mut b, 0.0);
    }
    for t in tris {
        for &x in t {
            b.extend_from_slice(&x.to_le_bytes());
        }
    }
    Blk {
        ty: "BSTriShape",
        body: b,
    }
}

/// One vertex of [`rich_shape`]: position, bitangent x, UV (half-float bits),
/// normal bytes + bitangent y, tangent bytes + bitangent z, RGBA bytes.
pub struct RichVert {
    pub pos: [f32; 3],
    pub bx: f32,
    pub uv: [u16; 2],
    pub n: [u8; 4],
    pub t: [u8; 4],
    pub c: [u8; 4],
}

/// BSTriShape with position, UV, normal, tangent and colour (VF 0x03B, 32 B).
pub fn rich_shape(
    name_idx: i32,
    t: [f32; 3],
    rot: [f32; 9],
    s: f32,
    verts: &[RichVert],
    tris: &[[u16; 3]],
) -> Blk {
    let mut b = av_prefix(name_idx, 0, t, rot, s);
    b.extend_from_slice(&[0u8; 16]);
    i(&mut b, -1);
    i(&mut b, -1);
    i(&mut b, -1);
    let desc: u64 = (0x03Bu64 << 44) | 8;
    b.extend_from_slice(&desc.to_le_bytes());
    b.extend_from_slice(&(tris.len() as u16).to_le_bytes());
    b.extend_from_slice(&(verts.len() as u16).to_le_bytes());
    u(&mut b, (verts.len() * 32 + tris.len() * 6) as u32);
    for v in verts {
        for &c in &v.pos {
            f(&mut b, c);
        }
        f(&mut b, v.bx);
        for &h in &v.uv {
            b.extend_from_slice(&h.to_le_bytes());
        }
        b.extend_from_slice(&v.n);
        b.extend_from_slice(&v.t);
        b.extend_from_slice(&v.c);
    }
    for t in tris {
        for &x in t {
            b.extend_from_slice(&x.to_le_bytes());
        }
    }
    Blk {
        ty: "BSTriShape",
        body: b,
    }
}

/// BSTriShape with positions + skinning data (vertex_desc 0x041, stride 7 words:
/// pos 4 floats... here xyz + bitangent-x pad, then 4 half weights + 4 u8 indices).
pub fn skinned_shape(name_idx: i32, verts: &[([f32; 3], [f32; 4], [u8; 4])], skin: i32) -> Blk {
    let mut b = av_prefix(name_idx, 0, [0.0; 3], IDENT_ROT, 1.0);
    b.extend_from_slice(&[0u8; 16]); // bounding sphere
    i(&mut b, skin);
    i(&mut b, -1); // shader
    i(&mut b, -1); // alpha
    // VF_VERTEX | VF_SKINNED; stride = 16 (pos) + 8 (weights) + 4 (indices) = 28 = 7 words
    let desc: u64 = (0x041u64 << 44) | 7;
    b.extend_from_slice(&desc.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // num_tris
    b.extend_from_slice(&(verts.len() as u16).to_le_bytes());
    u(&mut b, (verts.len() * 28) as u32);
    for (p, w, ix) in verts {
        for &c in p {
            f(&mut b, c);
        }
        f(&mut b, 0.0); // bitangent x
        for &wk in w {
            b.extend_from_slice(&f32_to_half(wk).to_le_bytes());
        }
        b.extend_from_slice(ix);
    }
    Blk {
        ty: "BSTriShape",
        body: b,
    }
}

/// IEEE half from f32 for the exactly-representable test weights (0, 0.25, 0.5, 0.75, 1).
fn f32_to_half(v: f32) -> u16 {
    match v {
        0.0 => 0x0000,
        0.25 => 0x3400,
        0.5 => 0x3800,
        0.75 => 0x3A00,
        1.0 => 0x3C00,
        _ => panic!("test weight {v} not supported"),
    }
}

/// NiSkinInstance (plain) with a skin data ref.
pub fn skin_instance(data: i32, root: i32, bones: &[i32]) -> Blk {
    let mut b = Vec::new();
    i(&mut b, data);
    i(&mut b, -1); // partition
    i(&mut b, root);
    u(&mut b, bones.len() as u32);
    for &x in bones {
        i(&mut b, x);
    }
    Blk {
        ty: "NiSkinInstance",
        body: b,
    }
}

/// A NiSkinData transform: rotation (9 floats, file order), translation, scale.
pub type SkinXf = ([f32; 9], [f32; 3], f32);

/// NiSkinData: overall transform, then per bone its skin-to-bone transform
/// (no per-bone vertex weights).
pub fn skin_data(overall: SkinXf, bones: &[SkinXf]) -> Blk {
    let none: Vec<(SkinXf, Vec<(u16, f32)>)> = bones.iter().map(|&x| (x, Vec::new())).collect();
    skin_data_ex(overall, &none, false)
}

/// NiSkinData with per-bone `(vertex, weight)` lists (LE layout) when
/// `has_weights`.
pub fn skin_data_ex(
    overall: SkinXf,
    bones: &[(SkinXf, Vec<(u16, f32)>)],
    has_weights: bool,
) -> Blk {
    let mut b = Vec::new();
    let put = |b: &mut Vec<u8>, (r, t, s): SkinXf| {
        for c in r {
            f(b, c);
        }
        for c in t {
            f(b, c);
        }
        f(b, s);
    };
    put(&mut b, overall);
    u(&mut b, bones.len() as u32);
    b.push(u8::from(has_weights));
    for (x, w) in bones {
        put(&mut b, *x);
        b.extend_from_slice(&[0u8; 16]); // bounding sphere
        b.extend_from_slice(&(w.len() as u16).to_le_bytes()); // num vertices
        if has_weights {
            for &(vi, wt) in w {
                b.extend_from_slice(&vi.to_le_bytes());
                f(&mut b, wt);
            }
        }
    }
    Blk {
        ty: "NiSkinData",
        body: b,
    }
}

/// Weighted skinned mesh:
/// 0 Root t(100,0,0) kids [1,2,3]; 1 Bone1 t(0,0,50) Rz90; 3 Bone2 t(0,0,-50)
/// 2 skinned shape: v1 (1,0,0) all Bone1; v2 (0,2,0) half Bone1 half Bone2
/// 4 NiSkinInstance data 5 bones [1,3]; 5 NiSkinData all identity
pub fn weighted_skin_mesh() -> Vec<u8> {
    let id: SkinXf = (IDENT_ROT, [0.0; 3], 1.0);
    let blocks = vec![
        node(0, 0, [100.0, 0.0, 0.0], IDENT_ROT, 1.0, &[1, 2, 3]),
        node(1, 0, [0.0, 0.0, 50.0], ROT_Z90, 1.0, &[]),
        skinned_shape(
            2,
            &[
                ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0, 0, 0, 0]),
                ([0.0, 2.0, 0.0], [0.5, 0.5, 0.0, 0.0], [0, 1, 0, 0]),
            ],
            4,
        ),
        node(3, 0, [0.0, 0.0, -50.0], IDENT_ROT, 1.0, &[]),
        skin_instance(5, 0, &[1, 3]),
        skin_data(id, &[id, id]),
    ];
    build(100, &["Root", "Bone1", "Skin", "Bone2"], &blocks)
}

/// The same scene as [`weighted_skin_mesh`] with the weights stored LE-style,
/// per bone in NiSkinData, and a shape without per-vertex weights.
pub fn le_weighted_skin_mesh() -> Vec<u8> {
    let id: SkinXf = (IDENT_ROT, [0.0; 3], 1.0);
    let blocks = vec![
        node(0, 0, [100.0, 0.0, 0.0], IDENT_ROT, 1.0, &[1, 2, 3]),
        node(1, 0, [0.0, 0.0, 50.0], ROT_Z90, 1.0, &[]),
        shape(
            2,
            0,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &[[1.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
            4,
            -1,
        ),
        node(3, 0, [0.0, 0.0, -50.0], IDENT_ROT, 1.0, &[]),
        skin_instance(5, 0, &[1, 3]),
        skin_data_ex(
            id,
            &[(id, vec![(0, 1.0), (1, 0.5)]), (id, vec![(1, 0.5)])],
            true,
        ),
    ];
    build(100, &["Root", "Bone1", "Skin", "Bone2"], &blocks)
}

/// `n` empty blocks of an unknown type plus `strings` empty header strings:
/// structurally valid, every count fits the buffer.
pub fn empty_block_bomb(n: usize, strings: usize) -> Vec<u8> {
    let blocks: Vec<Blk> = (0..n)
        .map(|_| Blk {
            ty: "BSBombFiller",
            body: Vec::new(),
        })
        .collect();
    let s: Vec<&str> = vec![""; strings];
    build(100, &s, &blocks)
}

pub fn lighting_shader(shader_type: u32, name_idx: i32, texset: i32) -> Blk {
    lighting_shader_ex(shader_type, name_idx, &[], texset)
}

/// BSLightingShaderProperty with extra-data refs (nif.xml NiObjectNET: Shader
/// Type, Name, Num Extra Data List + refs, Controller), then the SK body up to
/// the texture set ref and the fixed fields after it (glossiness 42).
pub fn lighting_shader_ex(shader_type: u32, name_idx: i32, extra: &[i32], texset: i32) -> Blk {
    let mut b = Vec::new();
    u(&mut b, shader_type);
    i(&mut b, name_idx);
    u(&mut b, extra.len() as u32);
    for &x in extra {
        i(&mut b, x);
    }
    i(&mut b, -1);
    u(&mut b, 0x80); // sf1
    u(&mut b, 0); // sf2
    for c in [0.0, 0.0, 1.0, 1.0] {
        f(&mut b, c);
    }
    i(&mut b, texset);
    // emissive color, emissive mult, clamp, alpha, refraction, glossiness,
    // specular color, specular strength, lighting effect 1 + 2
    for c in [0.0, 0.0, 0.0, 1.0] {
        f(&mut b, c);
    }
    u(&mut b, 3);
    for c in [1.0, 0.0, 42.0, 1.0, 1.0, 1.0, 1.0, 0.3, 2.0] {
        f(&mut b, c);
    }
    Blk {
        ty: "BSLightingShaderProperty",
        body: b,
    }
}

pub fn texture_set(paths: &[&str]) -> Blk {
    let mut b = Vec::new();
    u(&mut b, paths.len() as u32);
    for p in paths {
        u(&mut b, p.len() as u32);
        b.extend_from_slice(p.as_bytes());
    }
    Blk {
        ty: "BSShaderTextureSet",
        body: b,
    }
}

/// BSShaderTextureSet from raw path bytes (for non-UTF-8 paths).
pub fn texture_set_raw(paths: &[&[u8]]) -> Blk {
    let mut b = Vec::new();
    u(&mut b, paths.len() as u32);
    for p in paths {
        u(&mut b, p.len() as u32);
        b.extend_from_slice(p);
    }
    Blk {
        ty: "BSShaderTextureSet",
        body: b,
    }
}

/// Replace the first occurrence of `from` in `buf` with `to` (same length).
pub fn patch_bytes(buf: &mut [u8], from: &[u8], to: &[u8]) {
    assert_eq!(from.len(), to.len());
    let at = buf
        .windows(from.len())
        .position(|w| w == from)
        .expect("pattern present");
    buf[at..at + to.len()].copy_from_slice(to);
}

pub fn dismember(root: i32, bones: &[i32], parts: &[(u16, u16)]) -> Blk {
    let mut b = Vec::new();
    i(&mut b, -1);
    i(&mut b, -1);
    i(&mut b, root);
    u(&mut b, bones.len() as u32);
    for &x in bones {
        i(&mut b, x);
    }
    u(&mut b, parts.len() as u32);
    for &(fl, bp) in parts {
        b.extend_from_slice(&fl.to_le_bytes());
        b.extend_from_slice(&bp.to_le_bytes());
    }
    Blk {
        ty: "BSDismemberSkinInstance",
        body: b,
    }
}

/// A node of type `ty` with the NiNode body plus `tail` (the type's own fields).
pub fn tailed_node(ty: &'static str, tail: &[u8], kids: &[i32], t: [f32; 3]) -> Blk {
    let mut b = node(0, 0, t, IDENT_ROT, 1.0, kids).body;
    b.extend_from_slice(tail);
    Blk { ty, body: b }
}

/// Every node type with a decoded tail (1.5.0), nested, each parenting a
/// shape, plus an `NiRangeLODData`: the fuzz sweep's truncations, flips and
/// count bombs land on every switch index, LOD data ref / level count and the
/// tree / master-particle ref arrays.
pub fn node_tail_mesh(bs: u32) -> Vec<u8> {
    let pt = |z: f32| shape(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0, 0.0, z]], -1, -1);
    let le = |v: u32| v.to_le_bytes().to_vec();
    let mut lod_data = Vec::new();
    for v in [0.0f32, 0.0, 0.0] {
        lod_data.extend(v.to_le_bytes());
    }
    lod_data.extend(le(2));
    for v in [0.0f32, 500.0, 500.0, 3000.0] {
        lod_data.extend(v.to_le_bytes());
    }
    let blocks = vec![
        tailed_node("NiNode", &[], &[1, 4, 6, 8, 10, 12, 14, 16], [0.0; 3]), // 0
        tailed_node(
            "NiSwitchNode",
            &[vec![3, 0], le(1)].concat(),
            &[2, 3],
            [0.0; 3],
        ), // 1
        pt(1.0),                                                             // 2
        pt(2.0),                                                             // 3
        tailed_node(
            "NiLODNode",
            &[vec![3, 0], le(0), le(18)].concat(),
            &[5, 17],
            [0.0; 3],
        ), // 4
        pt(3.0),                                                             // 5
        tailed_node(
            "BSTreeNode",
            &[le(1), le(0), le(2), le(0), le(1)].concat(),
            &[7],
            [0.0; 3],
        ), // 6
        pt(4.0),                                                             // 7
        tailed_node(
            "BSMasterParticleSystem",
            &[vec![20, 0], le(1), le(9)].concat(),
            &[9],
            [0.0; 3],
        ), // 8
        pt(5.0),                                                             // 9
        tailed_node(
            "BSMultiBoundNode",
            &[le(u32::MAX), le(1)].concat(),
            &[11],
            [0.0; 3],
        ), // 10
        pt(6.0),                                                             // 11
        tailed_node("BSOrderedNode", &[0u8; 17], &[13], [0.0; 3]),           // 12
        pt(7.0),                                                             // 13
        tailed_node("NiSortAdjustNode", &le(1), &[15], [0.0; 3]),            // 14
        pt(8.0),                                                             // 15
        tailed_node("BSRangeNode", &[0, 2, 1], &[], [0.0; 3]),               // 16
        pt(9.0),                                                             // 17
        Blk {
            ty: "NiRangeLODData",
            body: lod_data,
        }, // 18
    ];
    build(bs, &["Root"], &blocks)
}

/// Assemble a complete NIF file (20.2.0.7, user 12) with the given BS version.
pub fn build(bs: u32, strings: &[&str], blocks: &[Blk]) -> Vec<u8> {
    let mut types: Vec<&str> = Vec::new();
    for b in blocks {
        if !types.contains(&b.ty) {
            types.push(b.ty);
        }
    }
    let mut o = Vec::new();
    o.extend_from_slice(b"Gamebryo File Format, Version 20.2.0.7\n");
    u(&mut o, 0x14020007);
    o.push(1);
    u(&mut o, 12);
    u(&mut o, blocks.len() as u32);
    u(&mut o, bs);
    o.push(0); // author
    if bs < 131 {
        o.push(0); // process script
    }
    o.push(0); // export script
    if bs >= 103 {
        o.push(0);
    }
    o.extend_from_slice(&(types.len() as u16).to_le_bytes());
    for t in &types {
        u(&mut o, t.len() as u32);
        o.extend_from_slice(t.as_bytes());
    }
    for b in blocks {
        let idx = types.iter().position(|t| *t == b.ty).unwrap() as u16;
        o.extend_from_slice(&idx.to_le_bytes());
    }
    for b in blocks {
        u(&mut o, b.body.len() as u32);
    }
    u(&mut o, strings.len() as u32);
    u(
        &mut o,
        strings.iter().map(|s| s.len()).max().unwrap_or(0) as u32,
    );
    for s in strings {
        u(&mut o, s.len() as u32);
        o.extend_from_slice(s.as_bytes());
    }
    u(&mut o, 0); // groups
    for b in blocks {
        o.extend_from_slice(&b.body);
    }
    o
}

/// The standard test mesh. Strings: 0 Root, 1 Sub, 2 ShapeA, 3 Hid, 4 Skinned, 5 mat.bgsm
///
/// 0 Root node t(100,0,0) kids [1,2,6]
/// 1 Sub node t(0,10,0) Rz90 s2 kids [3]
/// 2 Skinned shape (verts (5,5,5)) skin=7
/// 3 ShapeA under Sub, verts (1,0,0),(0,0,1), shader 4
/// 4 lighting shader (type 1, name "mat.bgsm") texset 5
/// 5 texture set [a.dds, "", c.dds]
/// 6 Hid shape hidden under Root, verts (-3,-3,-3)
/// 7 BSDismemberSkinInstance root 0 bones [1] parts (257,32),(257,33)
pub fn standard_mesh(bs: u32) -> Vec<u8> {
    let blocks = vec![
        node(0, 0, [100.0, 0.0, 0.0], IDENT_ROT, 1.0, &[1, 2, 6]),
        node(1, 0, [0.0, 10.0, 0.0], ROT_Z90, 2.0, &[3]),
        shape(4, 0, [0.0; 3], IDENT_ROT, 1.0, &[[5.0, 5.0, 5.0]], 7, -1),
        shape(
            2,
            0,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &[[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            -1,
            4,
        ),
        lighting_shader(1, 5, 5),
        texture_set(&["a.dds", "", "c.dds"]),
        shape(
            3,
            1,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &[[-3.0, -3.0, -3.0]],
            -1,
            -1,
        ),
        dismember(0, &[1], &[(257, 32), (257, 33)]),
    ];
    build(
        bs,
        &["Root", "Sub", "ShapeA", "Hid", "Skinned", "mat.bgsm"],
        &blocks,
    )
}
