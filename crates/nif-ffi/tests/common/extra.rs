//! Synthetic extra-data and Havok blocks for the EXTRA_DATA / COLLISION tests.
#![allow(dead_code)]

use super::{Blk, IDENT_ROT, ROT_Z90, build};

fn f(b: &mut Vec<u8>, v: f32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn i(b: &mut Vec<u8>, v: i32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// `Havok metres -> units`.
pub const U: f32 = nif_header::HAVOK_TO_UNITS;

/// A node (or `BSValueNode` when `value` is set) with extra-data refs and a
/// collision ref.
#[allow(clippy::too_many_arguments)]
pub fn node_x(
    ty: &'static str,
    name_idx: i32,
    t: [f32; 3],
    rot: [f32; 9],
    s: f32,
    kids: &[i32],
    extra: &[i32],
    collision: i32,
    value: Option<(u32, u8)>,
) -> Blk {
    let mut b = Vec::new();
    i(&mut b, name_idx);
    u(&mut b, extra.len() as u32);
    for &e in extra {
        i(&mut b, e);
    }
    i(&mut b, -1); // controller
    b.extend_from_slice(&[0, 0, 0, 0]); // flags + pad
    for c in t {
        f(&mut b, c);
    }
    for c in rot {
        f(&mut b, c);
    }
    f(&mut b, s);
    i(&mut b, collision);
    u(&mut b, kids.len() as u32);
    for &k in kids {
        i(&mut b, k);
    }
    u(&mut b, 0); // effects
    if let Some((v, fl)) = value {
        u(&mut b, v);
        b.push(fl);
    }
    Blk { ty, body: b }
}

pub fn extra(ty: &'static str, body: Vec<u8>) -> Blk {
    Blk { ty, body }
}

pub fn bsx(name: i32, flags: u32) -> Blk {
    let mut b = Vec::new();
    i(&mut b, name);
    u(&mut b, flags);
    extra("BSXFlags", b)
}

pub fn named(ty: &'static str, name: i32, tail: &[u8]) -> Blk {
    let mut b = Vec::new();
    i(&mut b, name);
    b.extend_from_slice(tail);
    extra(ty, b)
}

pub fn le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

/// `BSFurnitureMarkerNode` with `(offset, heading, animation type, entry points)`.
pub fn furniture(name: i32, positions: &[([f32; 3], f32, u16, u16)]) -> Blk {
    let mut t = Vec::new();
    u(&mut t, positions.len() as u32);
    for (o, h, a, e) in positions {
        for c in o {
            f(&mut t, *c);
        }
        f(&mut t, *h);
        t.extend_from_slice(&a.to_le_bytes());
        t.extend_from_slice(&e.to_le_bytes());
    }
    named("BSFurnitureMarkerNode", name, &t)
}

// ------------------------------------------------------------------- Havok

pub fn collision_object(kind: &'static str, target: i32, body: i32) -> Blk {
    let mut b = Vec::new();
    i(&mut b, target);
    b.extend_from_slice(&1u16.to_le_bytes());
    i(&mut b, body);
    Blk { ty: kind, body: b }
}

/// A full-length `bhkRigidBody[T]` body.
pub fn rigid_body(
    ty: &'static str,
    shape: i32,
    layer: u8,
    t_m: [f32; 3],
    constraints: &[i32],
) -> Blk {
    let mut b = Vec::new();
    i(&mut b, shape);
    b.push(layer);
    b.push(0x21); // biped part 1, MOPP scaled
    b.extend_from_slice(&5u16.to_le_bytes()); // group
    b.extend_from_slice(&[0u8; 20 + 24]);
    for c in [t_m[0], t_m[1], t_m[2], 0.0] {
        f(&mut b, c);
    }
    for c in [0.0, 0.0, 0.0, 1.0] {
        f(&mut b, c);
    }
    b.extend_from_slice(&[0u8; 32 + 48 + 16]);
    f(&mut b, 12.5); // mass
    f(&mut b, 0.1);
    f(&mut b, 0.05);
    b.extend_from_slice(&[0u8; 8]);
    f(&mut b, 0.5); // friction
    b.extend_from_slice(&[0u8; 4]);
    f(&mut b, 0.4); // restitution
    b.extend_from_slice(&[0u8; 12]);
    b.push(7); // motion: FIXED
    b.extend_from_slice(&[1, 1]);
    b.push(1); // quality: FIXED
    b.extend_from_slice(&[0u8; 4 + 12]);
    u(&mut b, constraints.len() as u32);
    for &c in constraints {
        i(&mut b, c);
    }
    b.extend_from_slice(&1u16.to_le_bytes());
    Blk { ty, body: b }
}

/// `bhkBoxShape`, half extents in metres.
pub fn box_shape(material: u32, half_m: [f32; 3]) -> Blk {
    let mut b = Vec::new();
    u(&mut b, material);
    f(&mut b, 0.05);
    b.extend_from_slice(&[0u8; 8]);
    for c in half_m {
        f(&mut b, c);
    }
    f(&mut b, 0.0);
    Blk {
        ty: "bhkBoxShape",
        body: b,
    }
}

pub fn sphere_shape(material: u32, radius_m: f32) -> Blk {
    let mut b = Vec::new();
    u(&mut b, material);
    f(&mut b, radius_m);
    Blk {
        ty: "bhkSphereShape",
        body: b,
    }
}

pub fn mopp(child: i32) -> Blk {
    let mut b = Vec::new();
    i(&mut b, child);
    b.extend_from_slice(&[0u8; 12]);
    f(&mut b, 1.0);
    u(&mut b, 0);
    b.extend_from_slice(&[0u8; 20]);
    Blk {
        ty: "bhkMoppBvTreeShape",
        body: b,
    }
}

pub fn list_shape(subs: &[i32], material: u32) -> Blk {
    let mut b = Vec::new();
    u(&mut b, subs.len() as u32);
    for &s in subs {
        i(&mut b, s);
    }
    u(&mut b, material);
    Blk {
        ty: "bhkListShape",
        body: b,
    }
}

/// A constraint block (nif.xml): bhkConstraint's CInfo first; a malleable
/// constraint then carries its wrapped type and a second copy of the CInfo.
pub fn constraint(ty: &'static str, wrapped: Option<u32>, a: i32, b_ent: i32) -> Blk {
    let mut cinfo = Vec::new();
    u(&mut cinfo, 2);
    i(&mut cinfo, a);
    i(&mut cinfo, b_ent);
    u(&mut cinfo, 1);
    let mut b = cinfo.clone();
    if let Some(w) = wrapped {
        u(&mut b, w);
        b.extend_from_slice(&cinfo);
    }
    Blk { ty, body: b }
}

/// 83 / LE strips shapes: node 1 -> object 3 (bhkNiTriStripsShape over
/// NiTriStripsData 11), node 2 -> object 6 (list 12 of packed strips 8 + data
/// 9, and a multi-sphere 10).
pub fn le_collision_mesh() -> Vec<u8> {
    let square = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
    ];
    let tri6 = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
    ];
    let blocks = vec![
        node_x(
            "NiNode",
            0,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &[1, 2],
            &[],
            -1,
            None,
        ),
        node_x("NiNode", 0, [0.0; 3], IDENT_ROT, 1.0, &[], &[], 3, None),
        node_x("NiNode", 0, [0.0; 3], IDENT_ROT, 1.0, &[], &[], 6, None),
        collision_object("bhkCollisionObject", 1, 4),
        rigid_body("bhkRigidBody", 5, 1, [0.0; 3], &[]),
        ni_tri_strips_shape(0xAAAA, 11),
        collision_object("bhkCollisionObject", 2, 7),
        rigid_body("bhkRigidBody", 12, 1, [0.0; 3], &[]),
        packed_strips_shape(9),
        packed_strips_data(&tri6, 100, 200),
        multi_sphere_shape(0xBB, &[([0.0; 3], 0.5), ([1.0, 0.0, 0.0], 0.25)]),
        tri_strips_data(&square, &[0, 1, 2, 3]),
        list_shape(&[8, 10], 7),
    ];
    build(83, &["Root"], &blocks)
}

/// SE compressed mesh: root -> object 1 -> body 2 -> MOPP 3 ->
/// bhkCompressedMeshShape 4 -> data 5 with one big triangle (chunk material
/// 0 = 0x1111) and one chunk with one list triangle 1 m up (material 1 =
/// 0x2222).
pub fn compressed_mesh_mesh() -> Vec<u8> {
    let mut cms = Vec::new();
    i(&mut cms, 0); // target
    u(&mut cms, 0); // user data
    f(&mut cms, 0.005); // radius
    f(&mut cms, 0.0);
    for c in [1.0, 1.0, 1.0, 0.0] {
        f(&mut cms, c);
    }
    f(&mut cms, 0.005);
    for c in [1.0, 1.0, 1.0, 0.0] {
        f(&mut cms, c);
    }
    i(&mut cms, 5); // data
    let mut d = Vec::new();
    d.extend_from_slice(&[0u8; 16]); // bits per index / width / masks
    f(&mut d, 0.001); // error
    for c in [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0] {
        f(&mut d, c);
    }
    d.extend_from_slice(&[0, 0]); // welding type, material type
    for _ in 0..3 {
        u(&mut d, 0); // materials 32 / 16 / 8
    }
    u(&mut d, 2); // chunk materials
    for m in [0x1111u32, 0x2222] {
        u(&mut d, m);
        u(&mut d, 0);
    }
    u(&mut d, 0); // named materials
    u(&mut d, 1); // chunk transforms
    for c in [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0] {
        f(&mut d, c);
    }
    u(&mut d, 3); // big verts
    for v in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        for c in [v[0], v[1], v[2], 0.0] {
            f(&mut d, c);
        }
    }
    u(&mut d, 1); // big tris
    for k in [0u16, 1, 2] {
        d.extend_from_slice(&k.to_le_bytes());
    }
    u(&mut d, 0); // material word -> chunk_materials[0]
    d.extend_from_slice(&0u16.to_le_bytes()); // welding
    u(&mut d, 1); // chunks
    for c in [0.0, 0.0, 1.0, 0.0] {
        f(&mut d, c); // chunk origin 1 m up
    }
    u(&mut d, 1); // material index
    d.extend_from_slice(&0xFFFFu16.to_le_bytes()); // reference
    d.extend_from_slice(&0u16.to_le_bytes()); // transform index
    u(&mut d, 9); // vertex u16 count
    for q in [0u16, 0, 0, 1000, 0, 0, 0, 1000, 0] {
        d.extend_from_slice(&q.to_le_bytes());
    }
    u(&mut d, 3);
    for k in [0u16, 1, 2] {
        d.extend_from_slice(&k.to_le_bytes());
    }
    u(&mut d, 0); // strips
    u(&mut d, 1); // welding
    d.extend_from_slice(&0u16.to_le_bytes());
    u(&mut d, 0); // convex piece A
    let blocks = vec![
        node_x("NiNode", 0, [0.0; 3], IDENT_ROT, 1.0, &[], &[], 1, None),
        collision_object("bhkCollisionObject", 0, 2),
        rigid_body("bhkRigidBody", 3, 1, [0.0; 3], &[]),
        mopp(4),
        Blk {
            ty: "bhkCompressedMeshShape",
            body: cms,
        },
        Blk {
            ty: "bhkCompressedMeshShapeData",
            body: d,
        },
    ];
    build(100, &["Root"], &blocks)
}

/// Strings of [`more_extra_mesh`].
pub const MORE_STRINGS: [&str; 8] = [
    "Root",
    "Keys",
    "start",
    "end",
    "LOD",
    "Bip01 Head",
    "Decal",
    "Bin",
];

/// The extra-data kinds added in review (text keys, bone LOD, decal
/// placement, binary, large ref), all on the root:
///
/// ```text
/// 0 NiNode Root extra [1..=5]
/// 1 NiTextKeyExtraData "Keys": (0.0 "start") (2.5 "end") (3.0 -1)
/// 2 BSBoneLODExtraData "LOD": (500 "Bip01 Head")
/// 3 BSDecalPlacementVectorExtraData "Decal": 1.5, blocks of 2 and 1 points
/// 4 NiBinaryExtraData "Bin": 5 bytes
/// 5 BSDistantObjectLargeRefExtraData (no name): true
/// ```
pub fn more_extra_mesh(bs: u32) -> Vec<u8> {
    let mut keys = Vec::new();
    u(&mut keys, 3);
    for (t, s) in [(0.0f32, 2i32), (2.5, 3), (3.0, -1)] {
        f(&mut keys, t);
        i(&mut keys, s);
    }
    let mut lod = Vec::new();
    u(&mut lod, 1);
    u(&mut lod, 500);
    i(&mut lod, 5);
    let mut decal = Vec::new();
    f(&mut decal, 1.5);
    decal.extend_from_slice(&2u16.to_le_bytes());
    for n in [2u16, 1] {
        decal.extend_from_slice(&n.to_le_bytes());
        decal.extend(vec![0u8; n as usize * 24]);
    }
    let mut bin = Vec::new();
    u(&mut bin, 5);
    bin.extend_from_slice(&[1, 2, 3, 4, 5]);
    let blocks = vec![
        node_x(
            "NiNode",
            0,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &[],
            &[1, 2, 3, 4, 5],
            -1,
            None,
        ),
        named("NiTextKeyExtraData", 1, &keys),
        named("BSBoneLODExtraData", 4, &lod),
        named("BSDecalPlacementVectorExtraData", 6, &decal),
        named("NiBinaryExtraData", 7, &bin),
        named("BSDistantObjectLargeRefExtraData", -1, &[1]),
    ];
    build(bs, &MORE_STRINGS, &blocks)
}

/// LE `NiTriStripsData` (strips of a unit square: 4 verts, one strip 0 1 2 3).
pub fn tri_strips_data(verts: &[[f32; 3]], strip: &[u16]) -> Blk {
    let mut b = Vec::new();
    u(&mut b, 0); // group id
    b.extend_from_slice(&(verts.len() as u16).to_le_bytes());
    b.extend_from_slice(&[0, 0]); // keep / compress
    b.push(1); // has vertices
    for v in verts {
        for c in v {
            f(&mut b, *c);
        }
    }
    b.extend_from_slice(&0u16.to_le_bytes()); // bs data flags
    u(&mut b, 0); // material crc
    b.push(0); // has normals
    b.extend_from_slice(&[0u8; 16]); // bounding sphere
    b.push(0); // has colours
    b.extend_from_slice(&[0u8; 2]); // consistency
    u(&mut b, 0xFFFF_FFFF); // additional data
    b.extend_from_slice(&((strip.len().saturating_sub(2)) as u16).to_le_bytes()); // num tris
    b.extend_from_slice(&1u16.to_le_bytes()); // num strips
    b.extend_from_slice(&(strip.len() as u16).to_le_bytes());
    b.push(1); // has points
    for s in strip {
        b.extend_from_slice(&s.to_le_bytes());
    }
    Blk {
        ty: "NiTriStripsData",
        body: b,
    }
}

/// LE `bhkNiTriStripsShape` over one strips data block.
pub fn ni_tri_strips_shape(material: u32, data: i32) -> Blk {
    let mut b = Vec::new();
    u(&mut b, material);
    f(&mut b, 0.1);
    b.extend_from_slice(&[0u8; 20]);
    u(&mut b, 1); // grow by
    for c in [1.0, 1.0, 1.0, 0.0] {
        f(&mut b, c);
    }
    u(&mut b, 1);
    i(&mut b, data);
    u(&mut b, 1); // filters
    u(&mut b, 0);
    Blk {
        ty: "bhkNiTriStripsShape",
        body: b,
    }
}

/// LE `bhkPackedNiTriStripsShape` -> `hkPackedNiTriStripsData` pair bodies.
pub fn packed_strips_shape(data: i32) -> Blk {
    let mut b = Vec::new();
    u(&mut b, 0); // user data
    b.extend_from_slice(&[0u8; 4]);
    f(&mut b, 0.1);
    b.extend_from_slice(&[0u8; 4]);
    for c in [1.0, 1.0, 1.0, 0.0] {
        f(&mut b, c);
    }
    f(&mut b, 0.1);
    for c in [1.0, 1.0, 1.0, 0.0] {
        f(&mut b, c);
    }
    i(&mut b, data);
    Blk {
        ty: "bhkPackedNiTriStripsShape",
        body: b,
    }
}

/// Two triangles on vertices 0..3 and 3..6 in two sub shapes with materials
/// `m0` and `m1`.
pub fn packed_strips_data(verts: &[[f32; 3]; 6], m0: u32, m1: u32) -> Blk {
    let mut b = Vec::new();
    u(&mut b, 2);
    for t in [[0u16, 1, 2], [3, 4, 5]] {
        for k in t {
            b.extend_from_slice(&k.to_le_bytes());
        }
        b.extend_from_slice(&0u16.to_le_bytes());
    }
    u(&mut b, 6);
    b.push(0); // not compressed
    for v in verts {
        for c in v {
            f(&mut b, *c);
        }
    }
    b.extend_from_slice(&2u16.to_le_bytes());
    for (n, m) in [(3u32, m0), (3, m1)] {
        u(&mut b, 0);
        u(&mut b, n);
        u(&mut b, m);
    }
    Blk {
        ty: "hkPackedNiTriStripsData",
        body: b,
    }
}

pub fn multi_sphere_shape(material: u32, spheres: &[([f32; 3], f32)]) -> Blk {
    let mut b = Vec::new();
    u(&mut b, material);
    b.extend_from_slice(&[0u8; 12]);
    u(&mut b, spheres.len() as u32);
    for (c, r) in spheres {
        for v in c {
            f(&mut b, *v);
        }
        f(&mut b, *r);
    }
    Blk {
        ty: "bhkMultiSphereShape",
        body: b,
    }
}

/// Strings of [`extra_collision_mesh`].
pub const STRINGS: [&str; 16] = [
    "Root",
    "BSX",
    "hello",
    "INV",
    "Addon",
    "BGraph",
    "graph.hkx",
    "FurnMk",
    "Bound",
    "Float",
    "Strs",
    "Cloth",
    "Bool",
    "Int",
    "Mystery",
    "Body",
];

/// A mesh with every decoded extra-data type, an addon node, two collision
/// objects (one whose target pointer disagrees with its owner), a constraint
/// and an unknown Havok block:
///
/// ```text
///  0 NiNode Root t(100,0,0)  extra [3..=14]  kids [1, 2]
///  1 BSValueNode "Addon" t(0,0,50) value 77 flags 2, collision 21 (target 0!)
///  2 NiNode "Body" t(0,10,0) Rz90 s2, collision 17
///  3 BSXFlags 0b10011        4 NiStringExtraData "hello"   5 BSInvMarker
///  6 BSBehaviorGraphExtraData  7 BSFurnitureMarkerNode (2 positions)
///  8 BSBound  9 NiFloatExtraData  10 NiStringsExtraData  11 BSClothExtraData
/// 12 NiBooleanExtraData  13 NiIntegerExtraData  14 BSMysteryExtraData
/// 15 box shape (material 0x1234, half 0.5 1 1.5 m)
/// 16 bhkRigidBodyT shape 15, layer 1, t (0,0,1) m, constraints [18]
/// 17 bhkCollisionObject target 2 body 16
/// 18 bhkRagdollConstraint (16, 16)   19 bhkMalleableConstraint (16, 22)
/// 20 bhkAabbPhantom (a Havok block this decoder does not know; was
///    bhkSimpleShapePhantom until 1.4.0 decoded that one)
/// 21 bhkCollisionObject target 0 (wrong) body 22
/// 22 bhkRigidBody shape 23 layer 4   23 bhkSphereShape r 1 m material 0x99
/// 24 bhkSimpleShapePhantom shape 23, layer 30, t (1,2,3) m
/// ```
pub fn extra_collision_mesh(bs: u32) -> Vec<u8> {
    let mut inv = Vec::new();
    for v in [4712u16, 0, 959] {
        inv.extend_from_slice(&v.to_le_bytes());
    }
    f(&mut inv, 1.25);
    let mut bound = Vec::new();
    for c in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
        f(&mut bound, c);
    }
    let mut strs = Vec::new();
    u(&mut strs, 2);
    for s in ["ab", "cde"] {
        u(&mut strs, s.len() as u32);
        strs.extend_from_slice(s.as_bytes());
    }
    let mut bg = Vec::new();
    i(&mut bg, 6);
    bg.push(1);
    let mut fl = Vec::new();
    f(&mut fl, 2.5);
    let mut cloth = Vec::new();
    cloth.extend_from_slice(&[7u8; 10]);
    let blocks = vec![
        node_x(
            "NiNode",
            0,
            [100.0, 0.0, 0.0],
            IDENT_ROT,
            1.0,
            &[1, 2],
            &[3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14],
            -1,
            None,
        ),
        node_x(
            "BSValueNode",
            4,
            [0.0, 0.0, 50.0],
            IDENT_ROT,
            1.0,
            &[],
            &[],
            21,
            Some((77, 2)),
        ),
        node_x(
            "NiNode",
            15,
            [0.0, 10.0, 0.0],
            ROT_Z90,
            2.0,
            &[],
            &[],
            17,
            None,
        ),
        bsx(1, 0b1_0011),
        named("NiStringExtraData", 2, &le(2)),
        named("BSInvMarker", 3, &inv),
        named("BSBehaviorGraphExtraData", 5, &bg),
        furniture(
            7,
            &[
                ([1.0, 2.0, 3.0], 1.5, 1, 0b0101),
                ([0.0, 0.0, 0.0], 0.0, 2, 0b1_0000),
            ],
        ),
        named("BSBound", 8, &bound),
        named("NiFloatExtraData", 9, &fl),
        named("NiStringsExtraData", 10, &strs),
        extra("BSClothExtraData", cloth),
        named("NiBooleanExtraData", 12, &[1]),
        named("NiIntegerExtraData", 13, &le(42)),
        named("BSMysteryExtraData", 14, &[1, 2, 3]),
        box_shape(0x1234, [0.5, 1.0, 1.5]),
        rigid_body("bhkRigidBodyT", 15, 1, [0.0, 0.0, 1.0], &[18]),
        collision_object("bhkCollisionObject", 2, 16),
        constraint("bhkRagdollConstraint", None, 16, 16),
        constraint("bhkMalleableConstraint", Some(7), 16, 22),
        extra("bhkAabbPhantom", vec![0u8; 16]),
        collision_object("bhkCollisionObject", 0, 22),
        rigid_body("bhkRigidBody", 23, 4, [0.0; 3], &[]),
        sphere_shape(0x99, 1.0),
        simple_shape_phantom(23, 30, [1.0, 2.0, 3.0]),
    ];
    build(bs, &STRINGS, &blocks)
}

/// `bhkSimpleShapePhantom` (100 bytes, the vanilla layout): shape ref, Havok
/// filter (layer), world-object CInfo (broad phase 2), 8 unused, Matrix44
/// (identity rotation columns, translation `t` in floats 12..14).
pub fn simple_shape_phantom(shape: i32, layer: u8, t: [f32; 3]) -> Blk {
    let mut b = Vec::new();
    i(&mut b, shape);
    b.extend_from_slice(&[layer, 0, 0, 0]);
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&[2, 0, 0, 0]);
    b.extend_from_slice(&[0; 8]);
    u(&mut b, 0x8000_0000);
    b.extend_from_slice(&[0; 8]);
    for col in 0..3 {
        for row in 0..4 {
            f(&mut b, if row == col { 1.0 } else { 0.0 });
        }
    }
    for c in [t[0], t[1], t[2], 0.0] {
        f(&mut b, c);
    }
    Blk {
        ty: "bhkSimpleShapePhantom",
        body: b,
    }
}
