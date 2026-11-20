//! Synthetic Skyrim NIF builder shared by the integration tests.
#![allow(dead_code)]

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

pub fn lighting_shader(shader_type: u32, name_idx: i32, texset: i32) -> Blk {
    let mut b = Vec::new();
    u(&mut b, shader_type);
    i(&mut b, name_idx);
    u(&mut b, 0);
    i(&mut b, -1);
    u(&mut b, 0x80); // sf1
    u(&mut b, 0); // sf2
    for c in [0.0, 0.0, 1.0, 1.0] {
        f(&mut b, c);
    }
    i(&mut b, texset);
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
