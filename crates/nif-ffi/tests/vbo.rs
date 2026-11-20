//! `nif_vbo`: synthetic shapes whose blob bytes are checked against the decoded
//! data, layout consistency, flags, the C ABI and the README schema.

mod common;

use std::ffi::CStr;

use common::{
    IDENT_ROT, ROT_Z90, RichVert, build, node, rich_shape, shape_tris, weighted_skin_mesh,
};
use nif_ffi::inspect::code;
use nif_ffi::vbo::*;
use serde_json::Value;

fn f32_at(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}

fn near3(a: [f32; 3], b: [f32; 3], what: &str) {
    for k in 0..3 {
        assert!((a[k] - b[k]).abs() < 1e-3, "{what}: {a:?} vs {b:?}");
    }
}

/// Every layout entry lies inside the blob, is 4-byte aligned, strides add up
/// and every index is below the vertex count.
fn check_layout(v: &Vbo) {
    let l = &v.layout;
    assert_eq!(l["blob_len"].as_u64().unwrap() as usize, v.blob.len());
    for s in l["shapes"].as_array().unwrap() {
        let (vo, vc, stride) = (
            s["vertex_offset"].as_u64().unwrap() as usize,
            s["vertex_count"].as_u64().unwrap() as usize,
            s["stride"].as_u64().unwrap() as usize,
        );
        let (io, ic) = (
            s["index_offset"].as_u64().unwrap() as usize,
            s["index_count"].as_u64().unwrap() as usize,
        );
        let u16s = s["index_format"] == "u16";
        let isz = if u16s { 2 } else { 4 };
        assert_eq!(vo % 4, 0, "{s}");
        assert_eq!(io % 4, 0, "{s}");
        assert!(vo + vc * stride <= io, "vertices overlap indices: {s}");
        assert!(io + ic * isz <= v.blob.len(), "indices past the blob: {s}");
        let attr_end = s["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let sz = match a["format"].as_str().unwrap() {
                    "f32x3" => 12,
                    "f32x2" => 8,
                    "f32x4" => 16,
                    _ => 4,
                };
                a["offset"].as_u64().unwrap() as usize + sz
            })
            .max()
            .unwrap();
        assert_eq!(attr_end, stride, "attributes do not fill the stride: {s}");
        for i in 0..ic {
            let ix = if u16s {
                u16_at(&v.blob, io + i * 2) as usize
            } else {
                u32_at(&v.blob, io + i * 4) as usize
            };
            assert!(ix < vc, "index {ix} >= {vc}: {s}");
        }
    }
}

/// Root t(100,0,0) > Sub t(10,0,0) Rz90 s2 > one triangle.
fn transformed_triangle() -> Vec<u8> {
    build(
        100,
        &["Root", "Sub", "Tri"],
        &[
            node(0, 0, [100.0, 0.0, 0.0], IDENT_ROT, 1.0, &[1]),
            node(1, 0, [10.0, 0.0, 0.0], ROT_Z90, 2.0, &[2]),
            shape_tris(
                2,
                0,
                [0.0; 3],
                IDENT_ROT,
                1.0,
                &[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                &[[0, 1, 2]],
                -1,
                -1,
            ),
        ],
    )
}

#[test]
fn positions_and_indices_match_the_decoded_shape() {
    let v = vbo(&transformed_triangle(), 0).unwrap();
    check_layout(&v);
    let s = &v.layout["shapes"][0];
    assert_eq!(s["vertex_count"], 3);
    assert_eq!(s["stride"], 12);
    assert_eq!(s["index_count"], 3);
    assert_eq!(s["index_format"], "u32");
    assert_eq!(s["space"], "root");
    let vo = s["vertex_offset"].as_u64().unwrap() as usize;
    // world = Sub(t (10,0,0), Rz90, s 2) applied; the ROOT's translation is excluded.
    let want = [[10.0, 2.0, 0.0], [8.0, 0.0, 0.0], [10.0, 0.0, 2.0]];
    for (i, w) in want.iter().enumerate() {
        let o = vo + i * 12;
        near3(
            [
                f32_at(&v.blob, o),
                f32_at(&v.blob, o + 4),
                f32_at(&v.blob, o + 8),
            ],
            *w,
            "pos",
        );
    }
    let io = s["index_offset"].as_u64().unwrap() as usize;
    assert_eq!(
        [
            u32_at(&v.blob, io),
            u32_at(&v.blob, io + 4),
            u32_at(&v.blob, io + 8)
        ],
        [0, 1, 2]
    );
}

#[test]
fn u16_indices_and_no_transform() {
    let v = vbo(&transformed_triangle(), VBO_INDEX_U16 | VBO_NO_TRANSFORM).unwrap();
    check_layout(&v);
    let s = &v.layout["shapes"][0];
    assert_eq!(s["index_format"], "u16");
    assert_eq!(s["space"], "shape_local");
    let io = s["index_offset"].as_u64().unwrap() as usize;
    assert_eq!(
        [
            u16_at(&v.blob, io),
            u16_at(&v.blob, io + 2),
            u16_at(&v.blob, io + 4)
        ],
        [0, 1, 2]
    );
    // raw positions + the shape's transform in the layout
    let vo = s["vertex_offset"].as_u64().unwrap() as usize;
    near3(
        [
            f32_at(&v.blob, vo),
            f32_at(&v.blob, vo + 4),
            f32_at(&v.blob, vo + 8),
        ],
        [1.0, 0.0, 0.0],
        "raw",
    );
    let t = &s["transform"];
    assert_eq!(t["scale"].as_f64().unwrap(), 2.0);
    assert_eq!(t["translation"][0].as_f64().unwrap(), 10.0);
    assert_eq!(t["rotation"].as_array().unwrap().len(), 9);
}

#[test]
fn rich_attributes_are_rotated_with_the_shape() {
    let verts = [
        RichVert {
            pos: [1.0, 0.0, 0.0],
            bx: 0.0,
            uv: [0x3800, 0x3C00],
            n: [255, 127, 127, 127],
            t: [127, 255, 127, 127],
            c: [255, 0, 128, 255],
        },
        RichVert {
            pos: [0.0, 1.0, 0.0],
            bx: 0.0,
            uv: [0, 0],
            n: [127, 127, 255, 127],
            t: [255, 127, 127, 127],
            c: [0, 0, 0, 0],
        },
        RichVert {
            pos: [0.0, 0.0, 1.0],
            bx: 0.0,
            uv: [0x3C00, 0],
            n: [127, 127, 255, 127],
            t: [255, 127, 127, 127],
            c: [10, 20, 30, 40],
        },
    ];
    let nif = build(
        100,
        &["Root", "R"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            rich_shape(1, [0.0; 3], ROT_Z90, 1.0, &verts, &[[0, 1, 2]]),
        ],
    );
    let all = VBO_NORMAL | VBO_UV | VBO_COLOR | VBO_TANGENT | VBO_BITANGENT;
    let v = vbo(&nif, all).unwrap();
    check_layout(&v);
    let s = &v.layout["shapes"][0];
    assert_eq!(s["stride"], 12 + 12 + 8 + 4 + 12 + 12);
    let attrs = s["attributes"].as_array().unwrap();
    let names: Vec<&str> = attrs.iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["position", "normal", "uv", "color", "tangent", "bitangent"]
    );
    assert!(attrs.iter().all(|a| a["present"] == true));
    let off = |n: &str| {
        attrs.iter().find(|a| a["name"] == n).unwrap()["offset"]
            .as_u64()
            .unwrap() as usize
    };
    let vo = s["vertex_offset"].as_u64().unwrap() as usize;
    let stride = 60;
    let at = |i: usize, name: &str| vo + i * stride + off(name);
    let v3 = |o: usize| {
        [
            f32_at(&v.blob, o),
            f32_at(&v.blob, o + 4),
            f32_at(&v.blob, o + 8),
        ]
    };
    // position (1,0,0) through Rz90 -> (0,1,0)
    near3(v3(at(0, "position")), [0.0, 1.0, 0.0], "position");
    // normal bytes (255,127,127) decode to ~(1,-0.004,-0.004): +X, rotated to +Y
    let n = v3(at(0, "normal"));
    // (byte 127 decodes to -0.0039, hence the loose tolerance)
    assert!(
        n[0].abs() < 0.01 && (n[1] - 1.0).abs() < 0.01 && n[2].abs() < 0.01,
        "{n:?}"
    );
    let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    assert!((l - 1.0).abs() < 1e-4, "unit normal, got {l}");
    // uv are the half floats 0.5 / 1.0
    assert_eq!(
        [
            f32_at(&v.blob, at(0, "uv")),
            f32_at(&v.blob, at(0, "uv") + 4)
        ],
        [0.5, 1.0]
    );
    // colour bytes unchanged
    assert_eq!(
        &v.blob[at(0, "color")..at(0, "color") + 4],
        &[255, 0, 128, 255]
    );
    assert_eq!(
        &v.blob[at(2, "color")..at(2, "color") + 4],
        &[10, 20, 30, 40]
    );
    // without a flag the attribute is absent
    let v2 = vbo(&nif, VBO_UV).unwrap();
    assert_eq!(v2.layout["shapes"][0]["stride"], 12 + 8);
}

#[test]
fn missing_attributes_are_filled_and_flagged() {
    let v = vbo(
        &transformed_triangle(),
        VBO_NORMAL | VBO_COLOR | VBO_TANGENT,
    )
    .unwrap();
    check_layout(&v);
    let s = &v.layout["shapes"][0];
    let attrs = s["attributes"].as_array().unwrap();
    assert!(attrs.iter().skip(1).all(|a| a["present"] == false), "{s}");
    let vo = s["vertex_offset"].as_u64().unwrap() as usize;
    // default normal (0,0,1) rotated by Rz90 stays (0,0,1); white colour
    near3(
        [
            f32_at(&v.blob, vo + 12),
            f32_at(&v.blob, vo + 16),
            f32_at(&v.blob, vo + 20),
        ],
        [0.0, 0.0, 1.0],
        "default normal",
    );
    assert_eq!(&v.blob[vo + 24..vo + 28], &[255, 255, 255, 255]);
}

#[test]
fn skinned_rest_pose_and_bind_skin() {
    let m = weighted_skin_mesh();
    let rest = vbo(&m, 0).unwrap();
    check_layout(&rest);
    let s = &rest.layout["shapes"][0];
    assert_eq!(s["skinned"], true);
    let vo = s["vertex_offset"].as_u64().unwrap() as usize;
    // vertex 0 is all Bone1: t(0,0,50) Rz90 -> (1,0,0) -> (0,1,50)
    near3(
        [
            f32_at(&rest.blob, vo),
            f32_at(&rest.blob, vo + 4),
            f32_at(&rest.blob, vo + 8),
        ],
        [0.0, 1.0, 50.0],
        "rest pose",
    );

    let bind = vbo(&m, VBO_BIND_SKIN).unwrap();
    check_layout(&bind);
    let s = &bind.layout["shapes"][0];
    assert_eq!(s["stride"], 12 + 4 + 16);
    assert_eq!(s["space"], "shape_local");
    let vo = s["vertex_offset"].as_u64().unwrap() as usize;
    near3(
        [
            f32_at(&bind.blob, vo),
            f32_at(&bind.blob, vo + 4),
            f32_at(&bind.blob, vo + 8),
        ],
        [1.0, 0.0, 0.0],
        "bind verts",
    );
    // vertex 1: indices (0,1,0,0), weights (.5,.5,0,0)
    let v1 = vo + 32;
    assert_eq!(&bind.blob[v1 + 12..v1 + 16], &[0, 1, 0, 0]);
    assert!(
        (f32_at(&bind.blob, v1 + 16) - 0.5).abs() < 1e-3
            && (f32_at(&bind.blob, v1 + 20) - 0.5).abs() < 1e-3
    );
    let bones = s["skin"]["bones"].as_array().unwrap();
    assert_eq!(bones.len(), 2);
    assert_eq!(bones[0]["name"], "Bone1");
    assert_eq!(bones[1]["name"], "Bone2");
    assert_eq!(
        bones[0]["bone_world"]["translation"][2].as_f64().unwrap(),
        50.0
    );
}

/// `weighted_skin_mesh` with NON-identity skin transforms: overall Rz90 +
/// t(1,2,3), Bone1 skin-to-bone Rx90 + t(0,5,0), Bone2 t(7,0,0) scale 2.
fn skewed_skin_mesh() -> Vec<u8> {
    use common::{skin_data, skin_instance, skinned_shape};
    const ROT_X90: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0];
    let blocks = vec![
        node(0, 0, [100.0, 0.0, 0.0], IDENT_ROT, 1.0, &[1, 2, 3]),
        node(1, 0, [0.0, 0.0, 50.0], ROT_Z90, 1.0, &[]),
        skinned_shape(
            2,
            &[
                ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0, 0, 0, 0]),
                ([0.0, 2.0, 3.0], [0.25, 0.75, 0.0, 0.0], [0, 1, 0, 0]),
                ([4.0, -1.0, 2.0], [0.0, 1.0, 0.0, 0.0], [0, 1, 0, 0]),
            ],
            4,
        ),
        node(3, 0, [0.0, 0.0, -50.0], ROT_X90, 1.0, &[]),
        skin_instance(5, 0, &[1, 3]),
        skin_data(
            (ROT_Z90, [1.0, 2.0, 3.0], 1.0),
            &[
                (ROT_X90, [0.0, 5.0, 0.0], 1.0),
                (IDENT_ROT, [7.0, 0.0, 0.0], 2.0),
            ],
        ),
    ];
    build(100, &["Root", "Bone1", "Skin", "Bone2"], &blocks)
}

/// Apply a layout transform as documented: `v' = R (s v) + t`, R row-major.
fn xf_apply(x: &Value, v: [f64; 3]) -> [f64; 3] {
    let r: Vec<f64> = x["rotation"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_f64().unwrap())
        .collect();
    let t: Vec<f64> = x["translation"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_f64().unwrap())
        .collect();
    let s = x["scale"].as_f64().unwrap();
    let w = v.map(|c| c * s);
    [0, 1, 2].map(|i| r[3 * i] * w[0] + r[3 * i + 1] * w[1] + r[3 * i + 2] * w[2] + t[i])
}

/// A GPU skinning pass written only from the BIND_SKIN layout
/// (`v' = sum w_k bone_world[k] * skin_to_bone[k] * overall * v`, weights
/// normalised) reproduces the default rest-pose positions -- the Batch A
/// convention, with non-identity skin transforms so an order or transpose
/// mistake shows.
#[test]
fn bind_skin_layout_reproduces_the_rest_pose() {
    let m = skewed_skin_mesh();
    let rest = vbo(&m, 0).unwrap();
    let bind = vbo(&m, VBO_BIND_SKIN).unwrap();
    let (rs, bs) = (&rest.layout["shapes"][0], &bind.layout["shapes"][0]);
    assert_eq!(rs["placement"], "skin_weighted", "{rs}");
    let (rvo, bvo) = (
        rs["vertex_offset"].as_u64().unwrap() as usize,
        bs["vertex_offset"].as_u64().unwrap() as usize,
    );
    let skin = &bs["skin"];
    let bones = skin["bones"].as_array().unwrap();
    for i in 0..3 {
        let o = bvo + i * 32;
        let v = [0, 1, 2].map(|k| f64::from(f32_at(&bind.blob, o + 4 * k)));
        let ix = &bind.blob[o + 12..o + 16];
        let w: Vec<f64> = (0..4)
            .map(|k| f64::from(f32_at(&bind.blob, o + 16 + 4 * k)))
            .collect();
        let mut acc = [0.0f64; 3];
        let mut sum = 0.0;
        for k in 0..4 {
            if w[k] <= 0.0 {
                continue;
            }
            let b = &bones[usize::from(ix[k])];
            let p = xf_apply(
                &b["bone_world"],
                xf_apply(&b["skin_to_bone"], xf_apply(&skin["overall_transform"], v)),
            );
            for c in 0..3 {
                acc[c] += w[k] * p[c];
            }
            sum += w[k];
        }
        let gpu = acc.map(|c| (c / sum) as f32);
        let cpu = [0, 1, 2].map(|k| f32_at(&rest.blob, rvo + 12 * i + 4 * k));
        near3(gpu, cpu, &format!("vertex {i}"));
    }
    // Independent anchor for vertex 0 (all Bone1): overall Rz90 + (1,2,3):
    // (1,0,0) -> (0,1,0) -> (1,3,3); skin-to-bone Rx90 + (0,5,0): (1,-3,3) ->
    // (1,2,3); Bone1 world Rz90 + (0,0,50): (-2,1,53).
    near3(
        [0, 1, 2].map(|k| f32_at(&rest.blob, rvo + 4 * k)),
        [-2.0, 1.0, 53.0],
        "hand-computed vertex 0",
    );
}

/// NO_TRANSFORM on a skinned shape keeps its bind-space vertices, so the
/// layout must say how to place them (review finding: Batch D gave neither a
/// `transform` nor a `skin` there).
#[test]
fn no_transform_skinned_shape_carries_its_skin() {
    let m = skewed_skin_mesh();
    let v = vbo(&m, VBO_NO_TRANSFORM).unwrap();
    let s = &v.layout["shapes"][0];
    assert_eq!(s["space"], "shape_local");
    assert_eq!(s["skin"]["bones"].as_array().map(Vec::len), Some(2), "{s}");
    assert!(s.get("transform").is_none());
}

/// Direction attributes are unit length in EVERY space, not only when a
/// rotation was applied (review finding: shape-local / unposed paths passed
/// the quantised bytes through, |n| up to 1.003 on real books, 1.41 here).
#[test]
fn directions_are_unit_in_every_space() {
    let verts = [0, 1, 2].map(|k| RichVert {
        pos: [k as f32, (k * k) as f32, 0.0],
        bx: 0.0,
        uv: [0, 0],
        n: [255, 255, 127, 0], // (1, 1, -0.004): |n| = 1.414
        t: [255, 255, 255, 0],
        c: [0; 4],
    });
    let nif = build(
        100,
        &["Root", "R"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            rich_shape(1, [0.0; 3], IDENT_ROT, 1.0, &verts, &[[0, 1, 2]]),
        ],
    );
    let dirs = VBO_NORMAL | VBO_TANGENT | VBO_BITANGENT;
    for flags in [dirs, dirs | VBO_NO_TRANSFORM, dirs | VBO_BIND_SKIN] {
        let v = vbo(&nif, flags).unwrap();
        let s = &v.layout["shapes"][0];
        let vo = s["vertex_offset"].as_u64().unwrap() as usize;
        let stride = s["stride"].as_u64().unwrap() as usize;
        for a in s["attributes"].as_array().unwrap().iter().skip(1) {
            let o = a["offset"].as_u64().unwrap() as usize;
            for i in 0..3 {
                let d = [0, 1, 2].map(|k| f32_at(&v.blob, vo + i * stride + o + 4 * k));
                let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                assert!(
                    (l - 1.0).abs() < 1e-5,
                    "flags {flags:#x} {} vertex {i}: |{d:?}| = {l}",
                    a["name"]
                );
            }
        }
    }
}

#[test]
fn hidden_shapes_are_included_and_flagged() {
    let nif = build(
        100,
        &["Root", "H"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            shape_tris(
                1,
                1,
                [0.0; 3],
                IDENT_ROT,
                1.0,
                &[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                &[[0, 1, 2]],
                -1,
                -1,
            ),
        ],
    );
    let v = vbo(&nif, 0).unwrap();
    assert_eq!(v.layout["shapes"][0]["hidden"], true);
}

#[test]
fn out_of_range_triangles_are_dropped_not_emitted() {
    let nif = build(
        100,
        &["Root", "Bad"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            shape_tris(
                1,
                0,
                [0.0; 3],
                IDENT_ROT,
                1.0,
                &[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                &[[0, 1, 2], [0, 1, 9]],
                -1,
                -1,
            ),
        ],
    );
    let v = vbo(&nif, 0).unwrap();
    check_layout(&v);
    assert_eq!(v.layout["shapes"][0]["dropped_triangles"], 1);
    assert_eq!(v.layout["shapes"][0]["index_count"], 3);
}

#[test]
fn flags_and_input_errors() {
    let e = vbo(&transformed_triangle(), 1 << 20).err().unwrap();
    assert_eq!(e.code, code::UNSUPPORTED_FLAGS);
    assert_eq!(vbo(b"junk", 0).err().unwrap().code, code::PARSE);
}

#[test]
fn ffi_round_trip_and_null_args() {
    let nif = transformed_triangle();
    let mut b: *mut u8 = std::ptr::null_mut();
    let mut n: usize = 0;
    let mut j: *mut std::os::raw::c_char = std::ptr::null_mut();
    let mut e: *mut std::os::raw::c_char = std::ptr::null_mut();
    // SAFETY: valid buffers / out-params for the duration of the calls.
    unsafe {
        let rc = nif_ffi::nif_vbo(
            nif.as_ptr(),
            nif.len(),
            VBO_UV,
            &mut b,
            &mut n,
            &mut j,
            &mut e,
        );
        assert_eq!(rc, code::OK);
        assert!(!b.is_null() && n > 0 && e.is_null());
        let layout: Value = serde_json::from_str(CStr::from_ptr(j).to_str().unwrap()).unwrap();
        assert_eq!(layout["blob_len"].as_u64().unwrap() as usize, n);
        nif_ffi::nif_free(b.cast());
        nif_ffi::nif_free(j.cast());
        let rc = nif_ffi::nif_vbo(std::ptr::null(), 0, 0, &mut b, &mut n, &mut j, &mut e);
        assert_eq!(rc, code::INVALID_ARG);
        assert!(b.is_null() && j.is_null() && !e.is_null());
        nif_ffi::nif_free(e.cast());
        let rc = nif_ffi::nif_vbo(
            nif.as_ptr(),
            nif.len(),
            1 << 30,
            &mut b,
            &mut n,
            &mut j,
            &mut e,
        );
        assert_eq!(rc, code::UNSUPPORTED_FLAGS);
        nif_ffi::nif_free(e.cast());
        let rc = nif_ffi::nif_vbo(
            nif.as_ptr(),
            nif.len(),
            0,
            std::ptr::null_mut(),
            &mut n,
            &mut j,
            std::ptr::null_mut(),
        );
        assert_eq!(rc, code::INVALID_ARG);
    }
}

// ------------------------------------------------------------ README schema

fn readme_keys() -> std::collections::BTreeSet<String> {
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    let start = readme.find("### `vbo_layout`").expect("README section");
    let rest = &readme[start..];
    let open = rest.find("```").unwrap() + 3;
    let close = open + rest[open..].find("```").unwrap();
    let segs: Vec<&str> = rest[open..close].split('"').collect();
    let mut keys = std::collections::BTreeSet::new();
    for i in (1..segs.len()).step_by(2) {
        if segs
            .get(i + 1)
            .is_some_and(|s| s.trim_start().starts_with(':'))
        {
            keys.insert(segs[i].to_string());
        }
    }
    keys
}

fn json_keys(v: &Value, out: &mut std::collections::BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                out.insert(k.clone());
                json_keys(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| json_keys(x, out)),
        _ => {}
    }
}

/// `alpha`'s inner keys need a NiAlphaProperty block the synthetic builder does
/// not make; everything else documented must appear in some output.
const UNSYNTHESISED: [&str; 2] = ["flags", "threshold"];

fn keys_match(
    documented: &std::collections::BTreeSet<String>,
    outputs: &[Value],
) -> Result<(), String> {
    let mut actual = std::collections::BTreeSet::new();
    for o in outputs {
        json_keys(o, &mut actual);
    }
    let missing: Vec<_> = documented
        .difference(&actual)
        .filter(|k| !UNSYNTHESISED.contains(&k.as_str()))
        .collect();
    let extra: Vec<_> = actual.difference(documented).collect();
    if missing.is_empty() && extra.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "only in README {missing:?}, only in output {extra:?}"
        ))
    }
}

fn schema_outputs() -> Vec<Value> {
    let all = VBO_NORMAL | VBO_UV | VBO_COLOR | VBO_TANGENT | VBO_BITANGENT;
    let std_mesh = common::standard_mesh(100);
    vec![
        vbo(&std_mesh, all).unwrap().layout,
        vbo(&transformed_triangle(), VBO_NO_TRANSFORM)
            .unwrap()
            .layout,
        vbo(&weighted_skin_mesh(), VBO_BIND_SKIN).unwrap().layout,
    ]
}

#[test]
fn readme_documents_exactly_the_vbo_layout_keys() {
    keys_match(&readme_keys(), &schema_outputs()).unwrap();
}

#[test]
fn readme_key_check_fires_on_a_mismatch() {
    let mut d = readme_keys();
    d.insert("not_a_real_key".into());
    assert!(keys_match(&d, &schema_outputs()).is_err());
    let mut d = readme_keys();
    d.remove("stride");
    assert!(keys_match(&d, &schema_outputs()).is_err());
}

/// The checker itself can fail: a layout with an index past the vertex count.
#[test]
fn layout_check_fires_on_a_bad_index() {
    let mut v = vbo(&transformed_triangle(), 0).unwrap();
    let io = v.layout["shapes"][0]["index_offset"].as_u64().unwrap() as usize;
    v.blob[io..io + 4].copy_from_slice(&99u32.to_le_bytes());
    let r = std::panic::catch_unwind(|| check_layout(&v));
    assert!(r.is_err());
}
