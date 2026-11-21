//! `nif_intersect`: synthetic cubes with known overlaps, the REFR rotation
//! convention, non-watertight shells, scale, options, the C ABI and the README
//! schema.

mod common;

use std::ffi::{CStr, CString};

use common::{IDENT_ROT, build, extra, node, shape_tris};
use nif_ffi::NifPlacement;
use nif_ffi::inspect::code;
use nif_ffi::intersect::{Placement, intersect, refr_matrix};
use serde_json::{Value, json};

const ID: Placement = Placement {
    pos: [0.0; 3],
    rot: [0.0; 3],
    scale: 0.0,
};

fn box_geom(lo: [f32; 3], hi: [f32; 3]) -> (Vec<[f32; 3]>, Vec<[u16; 3]>) {
    let mut v = Vec::new();
    for i in 0..8 {
        v.push([
            if i & 1 == 0 { lo[0] } else { hi[0] },
            if i & 2 == 0 { lo[1] } else { hi[1] },
            if i & 4 == 0 { lo[2] } else { hi[2] },
        ]);
    }
    // 6 faces x 2 triangles (indices into the 8 corners)
    let quads: [[u16; 4]; 6] = [
        [0, 1, 3, 2], // z = lo
        [4, 6, 7, 5], // z = hi
        [0, 4, 5, 1], // y = lo
        [2, 3, 7, 6], // y = hi
        [0, 2, 6, 4], // x = lo
        [1, 5, 7, 3], // x = hi
    ];
    let mut t = Vec::new();
    for q in quads {
        t.push([q[0], q[1], q[2]]);
        t.push([q[0], q[2], q[3]]);
    }
    (v, t)
}

fn one_shape_nif(verts: &[[f32; 3]], tris: &[[u16; 3]]) -> Vec<u8> {
    build(
        100,
        &["Root", "S"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            shape_tris(1, 0, [0.0; 3], IDENT_ROT, 1.0, verts, tris, -1, -1),
        ],
    )
}

fn cube(lo: [f32; 3], hi: [f32; 3]) -> Vec<u8> {
    let (v, t) = box_geom(lo, hi);
    one_shape_nif(&v, &t)
}

fn at(pos: [f32; 3]) -> Placement {
    Placement {
        pos,
        rot: [0.0; 3],
        scale: 0.0,
    }
}

fn run(a: &[u8], pa: &Placement, b: &[u8], pb: &Placement, opts: &str) -> Value {
    intersect(a, pa, b, pb, opts).expect("intersect")
}

fn f(v: &Value, k: &str) -> f64 {
    v[k].as_f64()
        .unwrap_or_else(|| panic!("{k} not a number: {v}"))
}

fn near(a: f64, b: f64, tol: f64, what: &str) {
    assert!((a - b).abs() <= tol, "{what}: {a} vs {b} (tol {tol})");
}

#[test]
fn rotation_convention_positive_z_turns_x_toward_minus_y() {
    // M * (1,0,0) is the first COLUMN of the row-major matrix.
    let m = refr_matrix([0.0, 0.0, std::f32::consts::FRAC_PI_2]);
    let col0 = [m[0], m[3], m[6]];
    assert!(col0[0].abs() < 1e-6 && (col0[1] + 1.0).abs() < 1e-6 && col0[2].abs() < 1e-6);
    // ...and +Y goes to +X (the occluder-solver spec example).
    let col1 = [m[1], m[4], m[7]];
    assert!((col1[0] - 1.0).abs() < 1e-6 && col1[1].abs() < 1e-6);
    // Composite: Rx(-x) Ry(-y) Rz(-z) built from elementary rotations.
    let rot = |axis: usize, a: f32| -> [f32; 9] {
        let (s, c) = a.sin_cos();
        match axis {
            0 => [1.0, 0.0, 0.0, 0.0, c, -s, 0.0, s, c],
            1 => [c, 0.0, s, 0.0, 1.0, 0.0, -s, 0.0, c],
            _ => [c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0],
        }
    };
    let mul = |a: [f32; 9], b: [f32; 9]| {
        let mut o = [0f32; 9];
        for r in 0..3 {
            for c in 0..3 {
                o[r * 3 + c] = (0..3).map(|k| a[r * 3 + k] * b[k * 3 + c]).sum();
            }
        }
        o
    };
    let (x, y, z) = (0.3f32, -0.7f32, 1.9f32);
    let want = mul(mul(rot(0, -x), rot(1, -y)), rot(2, -z));
    let got = refr_matrix([x, y, z]);
    for k in 0..9 {
        assert!(
            (want[k] - got[k]).abs() < 1e-5,
            "entry {k}: {got:?} vs {want:?}"
        );
    }
}

#[test]
fn half_offset_cubes_overlap_fifty_percent() {
    let c = cube([0.0; 3], [64.0; 3]);
    let r = run(&c, &ID, &c, &at([32.0, 0.0, 0.0]), "");
    assert_eq!(r["intersects"], json!(true));
    near(f(&r, "pct_a_inside_b"), 50.0, 1.0, "pct a");
    near(f(&r, "pct_b_inside_a"), 50.0, 1.0, "pct b");
    near(
        f(&r, "volume_a"),
        64.0f64.powi(3),
        64.0f64.powi(3) * 0.02,
        "volume",
    );
    near(
        f(&r, "overlap_volume"),
        32.0 * 64.0 * 64.0,
        64.0 * 64.0 * 64.0 * 0.02,
        "overlap",
    );
    assert_eq!(r["geometry"], json!("visual"));
    assert!(
        r["error_estimate"]["method"]
            .as_str()
            .unwrap()
            .contains("surface")
    );
}

#[test]
fn small_cube_inside_big_cube() {
    let small = cube([0.0; 3], [64.0; 3]);
    let big = cube([0.0; 3], [128.0; 3]);
    let r = run(&small, &at([32.0; 3]), &big, &ID, "");
    near(f(&r, "pct_a_inside_b"), 100.0, 1.0, "small inside big");
    near(f(&r, "pct_b_inside_a"), 12.5, 0.5, "big inside small = 1/8");
}

#[test]
fn disjoint_cubes_do_not_intersect() {
    let c = cube([0.0; 3], [64.0; 3]);
    let r = run(&c, &ID, &c, &at([500.0, 0.0, 0.0]), "");
    assert_eq!(r["intersects"], json!(false));
    assert_eq!(r["surfaces_touch"], json!(false));
    assert_eq!(f(&r, "overlap_volume"), 0.0);
    near(f(&r, "pct_a_inside_b"), 0.0, 1e-9, "pct");
}

#[test]
fn same_mesh_same_place_is_hundred_hundred() {
    let c = cube([-10.0, -20.0, 0.0], [30.0, 20.0, 50.0]);
    let p = at([1000.0, -2000.0, 300.0]);
    let r = run(&c, &p, &c, &p, "");
    near(f(&r, "pct_a_inside_b"), 100.0, 1e-6, "a");
    near(f(&r, "pct_b_inside_a"), 100.0, 1e-6, "b");
}

/// The rotated case, with the REFR convention: a bar running along +X, turned
/// by `rot z = +90 deg`, runs along -Y; a probe cube at -Y is inside it and a
/// probe at +Y is not (a flipped sign would swap them).
#[test]
fn rotated_case_uses_the_refr_convention() {
    let bar = cube([0.0, 0.0, 0.0], [128.0, 32.0, 32.0]);
    let probe_minus_y = cube([0.0, -128.0, 0.0], [32.0, -96.0, 32.0]);
    let probe_plus_y = cube([0.0, 96.0, 0.0], [32.0, 128.0, 32.0]);
    let rot = Placement {
        pos: [0.0; 3],
        rot: [0.0, 0.0, std::f32::consts::FRAC_PI_2],
        scale: 0.0,
    };
    let r = run(&bar, &rot, &probe_minus_y, &ID, "");
    near(
        f(&r, "pct_b_inside_a"),
        100.0,
        2.0,
        "probe at -Y is inside the turned bar",
    );
    let r = run(&bar, &rot, &probe_plus_y, &ID, "");
    assert_eq!(r["intersects"], json!(false), "probe at +Y must be outside");
    // The same placement through an explicit matrix: x' = y, y' = -x.
    let opts = json!({"matrix": {"a": [0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0]}}).to_string();
    let r = run(&bar, &ID, &probe_minus_y, &ID, &opts);
    near(f(&r, "pct_b_inside_a"), 100.0, 2.0, "matrix option");
    // The matrix overrides rot: a wrong rot must not matter.
    let wrong = Placement {
        pos: [0.0; 3],
        rot: [1.0, 2.0, 3.0],
        scale: 0.0,
    };
    let r = run(&bar, &wrong, &probe_minus_y, &ID, &opts);
    near(f(&r, "pct_b_inside_a"), 100.0, 2.0, "matrix overrides rot");
}

#[test]
fn scale_factor_scales_the_mesh() {
    let c32 = cube([0.0; 3], [32.0; 3]);
    let c64 = cube([0.0; 3], [64.0; 3]);
    let s2 = Placement {
        pos: [0.0; 3],
        rot: [0.0; 3],
        scale: 2.0,
    };
    let r = run(&c32, &s2, &c64, &ID, "");
    near(
        f(&r, "pct_a_inside_b"),
        100.0,
        1.0,
        "scaled cube fills the big one",
    );
    near(f(&r, "pct_b_inside_a"), 100.0, 1.0, "and vice versa");
    near(
        f(&r, "volume_a"),
        64.0f64.powi(3),
        64.0f64.powi(3) * 0.03,
        "scaled volume",
    );
}

#[test]
fn non_watertight_shell_still_has_its_volume() {
    // A cube with the top face missing.
    let (v, mut t) = box_geom([0.0; 3], [64.0; 3]);
    t.drain(2..4);
    let open = one_shape_nif(&v, &t);
    let full = cube([0.0; 3], [64.0; 3]);
    let r = run(&open, &ID, &full, &ID, "");
    near(
        f(&r, "volume_a"),
        64.0f64.powi(3),
        64.0f64.powi(3) * 0.03,
        "open box volume",
    );
    near(
        f(&r, "pct_a_inside_b"),
        100.0,
        3.0,
        "open box inside the closed one",
    );
}

#[test]
fn a_plane_has_no_volume_but_its_surface_can_cross() {
    let plane = one_shape_nif(
        &[
            [-50.0, -50.0, 32.0],
            [150.0, -50.0, 32.0],
            [150.0, 150.0, 32.0],
            [-50.0, 150.0, 32.0],
        ],
        &[[0, 1, 2], [0, 2, 3]],
    );
    let c = cube([0.0; 3], [64.0; 3]);
    let r = run(&plane, &ID, &c, &ID, "");
    assert_eq!(f(&r, "volume_a"), 0.0);
    assert!(r["pct_a_inside_b"].is_null());
    assert_eq!(r["surfaces_touch"], json!(true));
    assert_eq!(r["intersects"], json!(true));
    assert!(
        r["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("no volume")),
        "{r}"
    );
    // A plane above the cube touches nothing.
    let r = run(&plane, &at([0.0, 0.0, 100.0]), &c, &ID, "");
    assert_eq!(r["intersects"], json!(false));
}

/// A shape of `shape_tris` with its alpha ref set (BSTriShape body: 72-byte
/// AV prefix, 16-byte bound, skin, shader, ALPHA at 96).
#[allow(clippy::too_many_arguments)]
fn shape_full(
    name: i32,
    flags: u16,
    v: &[[f32; 3]],
    t: &[[u16; 3]],
    shader: i32,
    alpha: i32,
) -> common::Blk {
    let mut b = shape_tris(name, flags, [0.0; 3], IDENT_ROT, 1.0, v, t, -1, shader);
    b.body[96..100].copy_from_slice(&alpha.to_le_bytes());
    b
}

/// NiAlphaProperty: NiObjectNET (name, 0 extras, no controller), flags, threshold.
fn alpha_prop(flags: u16) -> common::Blk {
    let mut b = Vec::new();
    b.extend_from_slice(&(-1i32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&(-1i32).to_le_bytes());
    b.extend_from_slice(&flags.to_le_bytes());
    b.push(128);
    common::Blk {
        ty: "NiAlphaProperty",
        body: b,
    }
}

/// BSLightingShaderProperty with SLSF1 = Environment_Mapping | `extra`.
fn shader_sf1(extra: u32) -> common::Blk {
    let mut b = common::lighting_shader(0, -1, -1);
    let sf1 = 0x80u32 | extra;
    b.body[16..20].copy_from_slice(&sf1.to_le_bytes());
    b
}

/// One opaque cube at x 0..64 plus one cube per category, 100 units apart:
/// alpha-blended, decal, hidden, editor marker.
fn categorised_mesh() -> Vec<u8> {
    let c = |x: f32| box_geom([x, 0.0, 0.0], [x + 64.0, 64.0, 64.0]);
    let (v0, t0) = c(0.0);
    let (v1, t1) = c(100.0);
    let (v2, t2) = c(200.0);
    let (v3, t3) = c(300.0);
    let (v4, t4) = c(400.0);
    build(
        100,
        &["Root", "Opaque", "Blend", "Decal", "Hidden", "EditorMarker"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1, 2, 3, 4, 5]),
            shape_full(1, 0, &v0, &t0, 6, -1),
            shape_full(2, 0, &v1, &t1, 6, 8),
            shape_full(3, 0, &v2, &t2, 7, -1),
            shape_full(4, 1, &v3, &t3, 6, -1),
            shape_full(5, 0, &v4, &t4, 6, -1),
            shader_sf1(0),
            shader_sf1(1 << 26),
            alpha_prop(0x00ED), // blend on, src/dst alpha factors
        ],
    )
}

#[test]
fn transparent_decal_hidden_and_marker_shapes_are_left_out_by_default() {
    let m = categorised_mesh();
    let cube_v = 64.0f64.powi(3);
    let vol = |opts: &str| f(&run(&m, &ID, &m, &ID, opts), "volume_a");
    let r = run(&m, &ID, &m, &ID, r#"{"voxel": 4}"#);
    near(f(&r, "volume_a"), cube_v, 1.0, "only the opaque cube");
    let notes = r["notes"].to_string();
    for cat in ["alpha_blend", "decal", "hidden", "editor_marker"] {
        assert!(notes.contains(cat), "{cat} not noted: {notes}");
        // Each category comes back on its own when included.
        near(
            vol(&format!(r#"{{"voxel": 4, "include": ["{cat}"]}}"#)),
            2.0 * cube_v,
            1.0,
            cat,
        );
    }
    near(
        vol(
            r#"{"voxel": 4, "include": ["alpha_blend", "effect_shader", "decal", "hidden", "editor_marker"]}"#,
        ),
        5.0 * cube_v,
        1.0,
        "everything included",
    );
    // An alpha-TEST-only property is not a category (bit 9 only).
    let tested = {
        let mut b = m.clone();
        common::patch_bytes(&mut b, &[0xED, 0x00, 128], &[0x00, 0x02, 128]);
        b
    };
    near(
        f(
            &run(&tested, &ID, &tested, &ID, r#"{"voxel": 4}"#),
            "volume_a",
        ),
        2.0 * cube_v,
        1.0,
        "alpha test counts",
    );
    let e = intersect(&m, &ID, &m, &ID, r#"{"include": ["glass"]}"#).unwrap_err();
    assert_eq!(e.code, code::INVALID_OPTIONS);
}

/// The director's case: a cube made of 6 separate open plane shapes. Each
/// shape alone encloses nothing; together they close.
#[test]
fn a_cube_of_six_plane_shapes_has_its_volume() {
    let (v, t) = box_geom([0.0; 3], [64.0; 3]);
    let mut blocks = vec![node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1, 2, 3, 4, 5, 6])];
    for k in 0..6 {
        blocks.push(shape_tris(
            1,
            0,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &v,
            &t[2 * k..2 * k + 2],
            -1,
            -1,
        ));
    }
    let m = build(100, &["Root", "Face"], &blocks);
    let c = cube([0.0; 3], [64.0; 3]);
    let cube_v = 64.0f64.powi(3);
    let r = run(&m, &ID, &c, &ID, r#"{"voxel": 4}"#);
    near(f(&r, "volume_a"), cube_v, 1.0, "union (default)");
    near(f(&r, "pct_a_inside_b"), 100.0, 0.01, "pct");
    let r = run(&m, &ID, &c, &ID, r#"{"voxel": 4, "solidify": "hybrid"}"#);
    near(f(&r, "volume_a"), cube_v, 1.0, "hybrid");
    // per_shape is the Batch D behaviour, kept as an option: no volume.
    let r = run(&m, &ID, &c, &ID, r#"{"voxel": 4, "solidify": "per_shape"}"#);
    assert_eq!(f(&r, "volume_a"), 0.0, "{r}");
}

/// Two closed cubes in one mesh that overlap: union parity cancels in the
/// shared part; per_shape and hybrid keep it. Documents union's known loss.
#[test]
fn overlapping_closed_shapes_union_loses_the_shared_part() {
    let (v0, t0) = box_geom([0.0; 3], [64.0; 3]);
    let (v1, t1) = box_geom([32.0, 0.0, 0.0], [96.0, 64.0, 64.0]);
    let m = build(
        100,
        &["Root", "S"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1, 2]),
            shape_tris(1, 0, [0.0; 3], IDENT_ROT, 1.0, &v0, &t0, -1, -1),
            shape_tris(1, 0, [0.0; 3], IDENT_ROT, 1.0, &v1, &t1, -1, -1),
        ],
    );
    let vol = |s: &str| {
        f(
            &run(
                &m,
                &ID,
                &m,
                &ID,
                &format!(r#"{{"voxel": 4, "solidify": "{s}"}}"#),
            ),
            "volume_a",
        )
    };
    let whole = 96.0 * 64.0 * 64.0;
    near(vol("per_shape"), whole, 1.0, "per_shape");
    near(vol("hybrid"), whole, 1.0, "hybrid");
    near(vol("union"), whole - 32.0 * 64.0 * 64.0, 1.0, "union XOR");
}

/// Long thin slivers along y = x at z = 0.5 against small vertical triangles
/// well below that line: every pair of boxes overlaps and no triangles touch,
/// so the broad phase cannot help -- the pair cap's case.
fn sliver_meshes(n_a: usize, n_b: usize) -> (Vec<u8>, Vec<u8>) {
    let mut va = Vec::new();
    let mut ta = Vec::new();
    for k in 0..n_a {
        let d = k as f32 * 1e-3;
        let i = va.len() as u16;
        va.extend([
            [0.0, d, 0.5],
            [100.0, 100.0 + d, 0.5],
            [100.0, 100.0 + d + 1e-2, 0.5],
        ]);
        ta.push([i, i + 1, i + 2]);
    }
    let mut vb = Vec::new();
    let mut tb = Vec::new();
    for m in 0..n_b {
        let x = 5.0 + (m % 25) as f32 * 3.0;
        // inside every sliver's box (y from d <= 1 up), below the y = x line
        let y = 1.0 + (m / 25) as f32 * 1e-4;
        let i = vb.len() as u16;
        vb.extend([[x, y, 0.0], [x + 1.0, y, 0.0], [x, y, 1.0]]);
        tb.push([i, i + 1, i + 2]);
    }
    (one_shape_nif(&va, &ta), one_shape_nif(&vb, &tb))
}

#[test]
fn surfaces_touch_pair_cap_is_exact_and_flagged() {
    let (a, b) = sliver_meshes(50, 500);
    // Uncapped: every one of the 25,000 pairs is tested, none touch.
    let r = run(&a, &ID, &b, &ID, "");
    assert_eq!(r["surfaces_touch"], json!(false), "{r}");
    assert_eq!(r["surfaces_touch_capped"], json!(false));
    assert_eq!(r["tri_pairs_tested"], json!(25_000));
    assert_eq!(r["intersects"], json!(false));
    // Capped: undetermined, flagged, noted, and exactly the cap was spent.
    let r = run(&a, &ID, &b, &ID, r#"{"max_tri_pairs": 1000}"#);
    assert!(r["surfaces_touch"].is_null(), "{r}");
    assert_eq!(r["surfaces_touch_capped"], json!(true));
    assert_eq!(r["tri_pairs_tested"], json!(1000));
    assert_eq!(r["intersects"], json!(false));
    assert!(r["notes"].to_string().contains("max_tri_pairs"), "{r}");
    for bad in [r#"{"max_tri_pairs": 0}"#, r#"{"max_tri_pairs": -3}"#] {
        assert_eq!(
            intersect(&a, &ID, &b, &ID, bad).unwrap_err().code,
            code::INVALID_OPTIONS
        );
    }
}

/// Two 10,000-triangle sheets of parallel tilted planes 0.1 apart: boxes
/// overlap locally, nothing touches. The BVH must test only neighbours, not
/// the 10^8 product.
#[test]
fn surfaces_touch_broad_phase_prunes() {
    let sheet = |x0: f32| {
        let mut v = Vec::new();
        let mut t = Vec::new();
        for i in 0..100 {
            for j in 0..100 {
                let (x, y) = (i as f32 + x0, j as f32);
                let k = v.len() as u16;
                v.extend([[x, y, 0.0], [x, y + 1.0, 0.0], [x + 0.2, y, 1.0]]);
                t.push([k, k + 1, k + 2]);
            }
        }
        one_shape_nif(&v, &t)
    };
    let (a, b) = (sheet(0.2), sheet(0.3));
    let r = run(&a, &ID, &b, &ID, "");
    assert_eq!(r["surfaces_touch"], json!(false), "{r}");
    let pairs = r["tri_pairs_tested"].as_u64().unwrap();
    assert!(pairs > 0 && pairs < 100_000, "pairs {pairs}");
    // ...and a vertical wall at x = 50.3 crosses the i = 50 column at z 0.5.
    let wall = one_shape_nif(
        &[
            [50.3, -1.0, -1.0],
            [50.3, 101.0, -1.0],
            [50.3, 101.0, 2.0],
            [50.3, -1.0, 2.0],
        ],
        &[[0, 1, 2], [0, 2, 3]],
    );
    let r = run(&a, &ID, &wall, &ID, "");
    assert_eq!(r["surfaces_touch"], json!(true), "{r}");
    let r = run(&a, &ID, &wall, &at([0.3, 0.0, 0.0]), "");
    assert_eq!(r["surfaces_touch"], json!(false), "{r}");
}

/// Release-mode timing of the default cap (20 M pairs) on the sliver case:
/// `cargo test -p nif-ffi --release --test intersect -- --ignored --nocapture`
#[test]
#[ignore = "timing; run in release"]
fn surfaces_touch_default_cap_timing() {
    let (a, b) = sliver_meshes(1000, 21_000);
    let t0 = std::time::Instant::now();
    let r = run(&a, &ID, &b, &ID, "");
    eprintln!(
        "1000 x 21000 slivers: capped {} pairs {} in {:?}",
        r["surfaces_touch_capped"],
        r["tri_pairs_tested"],
        t0.elapsed()
    );
    assert_eq!(r["surfaces_touch_capped"], json!(true));
}

/// Closed UV sphere (radius `r`, centre origin).
fn uv_sphere(r: f32, seg: usize, rings: usize) -> Vec<u8> {
    let mut v = vec![[0.0, 0.0, r]];
    for i in 1..rings {
        let th = std::f32::consts::PI * i as f32 / rings as f32;
        for j in 0..seg {
            let ph = std::f32::consts::TAU * j as f32 / seg as f32;
            v.push([
                r * th.sin() * ph.cos(),
                r * th.sin() * ph.sin(),
                r * th.cos(),
            ]);
        }
    }
    v.push([0.0, 0.0, -r]);
    let last = (v.len() - 1) as u16;
    let at = |i: usize, j: usize| (1 + (i - 1) * seg + j % seg) as u16;
    let mut t = Vec::new();
    for j in 0..seg {
        t.push([0, at(1, j), at(1, j + 1)]);
        t.push([last, at(rings - 1, j + 1), at(rings - 1, j)]);
    }
    for i in 1..rings - 1 {
        for j in 0..seg {
            t.push([at(i, j), at(i + 1, j), at(i + 1, j + 1)]);
            t.push([at(i, j), at(i + 1, j + 1), at(i, j + 1)]);
        }
    }
    one_shape_nif(&v, &t)
}

/// Closed n-gon prism (radius `r`, z 0..`hgt`), symmetric about x = 0.
fn prism(r: f32, hgt: f32, n: usize) -> Vec<u8> {
    let mut v = Vec::new();
    for z in [0.0, hgt] {
        for k in 0..n {
            let a = std::f32::consts::TAU * k as f32 / n as f32;
            v.push([r * a.cos(), r * a.sin(), z]);
        }
    }
    v.push([0.0, 0.0, 0.0]);
    v.push([0.0, 0.0, hgt]);
    let (c0, c1) = ((2 * n) as u16, (2 * n + 1) as u16);
    let mut t = Vec::new();
    for k in 0..n {
        let (a, b) = (k as u16, ((k + 1) % n) as u16);
        let (an, bn) = (a + n as u16, b + n as u16);
        t.push([c0, b, a]);
        t.push([c1, an, bn]);
        t.push([a, b, bn]);
        t.push([a, bn, an]);
    }
    one_shape_nif(&v, &t)
}

/// Is `error_estimate` honest? Analytic shapes at 16 / 32 / 64 voxels across
/// and several lattice offsets: the reported bound must cover the actual error
/// of every percentage and volume. Prints the table the README quotes.
#[test]
fn error_estimate_covers_analytic_errors() {
    struct Case {
        name: &'static str,
        a: Vec<u8>,
        b: Vec<u8>,
        b_at: [f32; 3],
        /// exact (volume_a, volume_b, overlap)
        exact: (f64, f64, f64),
        size: f32,
    }
    let pi = std::f64::consts::PI;
    // Sphere pair: 192 x 96 polyhedra. Their own volume is exact (signed
    // tetrahedra); the lens uses the sphere of equal volume, which differs
    // from the polyhedral lens by far less than a voxel layer.
    let sph = uv_sphere(50.0, 192, 96);
    let poly_vol = |bytes: &[u8]| -> f64 {
        let v = nif_ffi::vbo::vbo(bytes, 0).unwrap();
        let s = &v.layout["shapes"][0];
        let (vo, io, ic) = (
            s["vertex_offset"].as_u64().unwrap() as usize,
            s["index_offset"].as_u64().unwrap() as usize,
            s["index_count"].as_u64().unwrap() as usize,
        );
        let p = |i: usize| -> [f64; 3] {
            let o = vo + 12 * i;
            [0, 1, 2].map(|k| {
                f64::from(f32::from_le_bytes(
                    v.blob[o + 4 * k..o + 4 * k + 4].try_into().unwrap(),
                ))
            })
        };
        let ix = |i: usize| {
            u32::from_le_bytes(v.blob[io + 4 * i..io + 4 * i + 4].try_into().unwrap()) as usize
        };
        let mut s6 = 0.0;
        for t in 0..ic / 3 {
            let (a, b, c) = (p(ix(3 * t)), p(ix(3 * t + 1)), p(ix(3 * t + 2)));
            s6 += a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0]);
        }
        (s6 / 6.0).abs()
    };
    let v_sph = poly_vol(&sph);
    let req = (3.0 * v_sph / (4.0 * pi)).cbrt();
    let lens = |d: f64| pi * (4.0 * req + d) * (2.0 * req - d).powi(2) / 12.0;
    let d = 40.0f64;
    let pr = prism(40.0, 80.0, 256);
    let v_pr = poly_vol(&pr);
    let bx = cube([0.0, -60.0, -10.0], [60.0, 60.0, 100.0]);
    let v_bx = 60.0 * 120.0 * 110.0;
    let cb = cube([0.0; 3], [64.0; 3]);
    let cases = [
        Case {
            name: "sphere r50 vs sphere offset 40",
            a: sph.clone(),
            b: sph.clone(),
            b_at: [d as f32, 0.0, 0.0],
            exact: (v_sph, v_sph, lens(d)),
            size: 100.0,
        },
        Case {
            name: "sphere r50 vs sphere offset (23,17,9)",
            a: sph.clone(),
            b: sph.clone(),
            b_at: [23.0, 17.0, 9.0],
            exact: (
                v_sph,
                v_sph,
                lens((23.0f64 * 23.0 + 17.0 * 17.0 + 81.0).sqrt()),
            ),
            size: 100.0,
        },
        Case {
            name: "prism r40 h80 vs half-space box",
            a: pr,
            b: bx,
            b_at: [0.0; 3],
            exact: (v_pr, v_bx, v_pr / 2.0),
            size: 80.0,
        },
        Case {
            name: "cube 64 vs cube offset 32 (axis-aligned faces)",
            a: cb.clone(),
            b: cb,
            b_at: [32.0, 0.0, 0.0],
            exact: (64f64.powi(3), 64f64.powi(3), 32.0 * 64.0 * 64.0),
            size: 64.0,
        },
    ];
    let mut worst_ratio = 0.0f64;
    eprintln!(
        "case | voxels across | offset | pct_a err / bound | pct_b err / bound | vol_a err% / bound%"
    );
    for c in &cases {
        for across in [16.0f32, 32.0, 64.0] {
            let h = c.size / across;
            for off in [
                [0.0f32, 0.0, 0.0],
                [0.13, 0.37, 0.71],
                [0.5, 0.5, 0.5],
                [0.91, 0.04, 0.48],
            ] {
                let shift = off.map(|o| o * h);
                let pa = at(shift);
                let pb = at([0, 1, 2].map(|k| c.b_at[k] + shift[k]));
                let r = run(&c.a, &pa, &c.b, &pb, &format!(r#"{{"voxel": {h}}}"#));
                let (ea, eb, eo) = c.exact;
                let want_a = 100.0 * eo / ea;
                let want_b = 100.0 * eo / eb;
                let e = &r["error_estimate"];
                let got_a = (f(&r, "pct_a_inside_b") - want_a).abs();
                let got_b = (f(&r, "pct_b_inside_a") - want_b).abs();
                let got_v = 100.0 * (f(&r, "volume_a") - ea).abs() / ea;
                let (ba, bb, bv) = (
                    f(e, "pct_a_inside_b_abs_error"),
                    f(e, "pct_b_inside_a_abs_error"),
                    f(e, "volume_a_rel_error_pct"),
                );
                eprintln!(
                    "{} | {across} | {off:?} | {got_a:.3} / {ba:.3} | {got_b:.3} / {bb:.3} | {got_v:.3} / {bv:.3}",
                    c.name
                );
                for (g, bnd, what) in [
                    (got_a, ba, "pct_a"),
                    (got_b, bb, "pct_b"),
                    (got_v, bv, "vol_a"),
                ] {
                    assert!(
                        g <= bnd,
                        "{}: {what} error {g} exceeds the reported bound {bnd} (voxel {h}, offset {off:?})",
                        c.name
                    );
                    worst_ratio = worst_ratio.max(g / bnd);
                }
            }
        }
    }
    eprintln!("worst actual / bound: {worst_ratio:.3}");
    // Not vacuous: real errors reach a measurable share of the bound, so a
    // bound 1/5 as large would already fail above (measured 0.22).
    assert!(worst_ratio > 0.2 / 1.2, "worst ratio {worst_ratio}");
}

/// `tests/c_smoke/cube.nif` is this builder's 64-unit cube (delete it to
/// regenerate; a stale copy fails), and every substring / size the C++ smoke
/// test checks holds through the Rust side of the same C ABI -- so a smoke
/// failure can only be the header, the link or the CRT.
#[test]
fn c_smoke_fixture_and_expectations() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/c_smoke/cube.nif");
    let c = cube([0.0; 3], [64.0; 3]);
    if !path.exists() {
        std::fs::write(&path, &c).unwrap();
    }
    assert_eq!(
        std::fs::read(&path).expect("fixture"),
        c,
        "cube.nif is stale"
    );
    let s = |p: *mut std::os::raw::c_char| {
        // SAFETY: a NUL-terminated string from the library.
        unsafe { CStr::from_ptr(p).to_str().unwrap().to_owned() }
    };
    let mut out: *mut std::os::raw::c_char = std::ptr::null_mut();
    let mut er: *mut std::os::raw::c_char = std::ptr::null_mut();
    // SAFETY: valid buffers / out-params for the duration of the calls.
    unsafe {
        let pa = NifPlacement {
            pos: [0.0; 3],
            rot: [0.0; 3],
            scale: 0.0,
        };
        let pb = NifPlacement {
            pos: [32.0, 0.0, 0.0],
            ..pa
        };
        let o = CString::new(r#"{"voxel": 4}"#).unwrap();
        let rc = nif_ffi::nif_intersect(
            c.as_ptr(),
            c.len(),
            &pa,
            c.as_ptr(),
            c.len(),
            &pb,
            o.as_ptr(),
            &mut out,
            &mut er,
        );
        assert_eq!(rc, code::OK);
        let j = s(out);
        assert!(j.contains("\"intersects\":true"), "{j}");
        assert!(j.contains("\"pct_a_inside_b\":50"), "{j}");
        nif_ffi::nif_free(out.cast());

        let map = CString::new(r#"{"S": "ShapeRenamed"}"#).unwrap();
        let (mut nb, mut nlen, mut rep) = (std::ptr::null_mut(), 0usize, std::ptr::null_mut());
        let rc = nif_ffi::nif_replace_strings(
            c.as_ptr(),
            c.len(),
            map.as_ptr(),
            &mut nb,
            &mut nlen,
            &mut rep,
            &mut er,
        );
        assert_eq!(rc, code::OK);
        assert_eq!(nlen, c.len() + 11);
        nif_ffi::nif_free(nb.cast());
        nif_ffi::nif_free(rep.cast());

        let (mut blob, mut blen, mut lay) = (std::ptr::null_mut(), 0usize, std::ptr::null_mut());
        let rc = nif_ffi::nif_vbo(
            c.as_ptr(),
            c.len(),
            nif_ffi::vbo::VBO_NORMAL | nif_ffi::vbo::VBO_INDEX_U16,
            &mut blob,
            &mut blen,
            &mut lay,
            &mut er,
        );
        assert_eq!(rc, code::OK);
        assert_eq!(blen, 192 + 72);
        assert!(s(lay).contains("\"index_format\":\"u16\""));
        nif_ffi::nif_free(blob.cast());
        nif_ffi::nif_free(lay.cast());
    }
}

#[test]
fn explicit_voxel_and_budget() {
    let c = cube([0.0; 3], [64.0; 3]);
    let r = run(&c, &ID, &c, &ID, r#"{"voxel": 8}"#);
    near(f(&r, "voxel_size"), 8.0, 1e-6, "voxel");
    near(
        f(&r, "volume_a"),
        64.0f64.powi(3),
        1.0,
        "exact at a divisor voxel",
    );
    let e = intersect(&c, &ID, &c, &ID, r#"{"voxel": 0.001}"#).unwrap_err();
    assert_eq!(e.code, code::TOO_LARGE, "{}", e.message);
    // Auto never refuses: a huge, far-apart pair is coarsened to fit.
    let big = cube([0.0; 3], [100_000.0; 3]);
    let r = run(&c, &ID, &big, &ID, "");
    assert!(
        r["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("coarsened")),
        "{r}"
    );
}

#[test]
fn bad_options_are_refused() {
    let c = cube([0.0; 3], [64.0; 3]);
    for bad in [
        "not json",
        "[]",
        r#"{"nope": 1}"#,
        r#"{"geometry": "x"}"#,
        r#"{"voxel": -1}"#,
        r#"{"matrix": {"a": [1, 2]}}"#,
        r#"{"matrix": {"c": []}}"#,
    ] {
        let e = intersect(&c, &ID, &c, &ID, bad).unwrap_err();
        assert_eq!(e.code, code::INVALID_OPTIONS, "{bad}: {}", e.message);
    }
    let neg = Placement {
        pos: [0.0; 3],
        rot: [0.0; 3],
        scale: -1.0,
    };
    assert_eq!(
        intersect(&c, &neg, &c, &ID, "").unwrap_err().code,
        code::INVALID_OPTIONS
    );
    let nan = at([f32::NAN, 0.0, 0.0]);
    assert_eq!(
        intersect(&c, &nan, &c, &ID, "").unwrap_err().code,
        code::INVALID_OPTIONS
    );
    assert_eq!(
        intersect(b"junk", &ID, &c, &ID, "").unwrap_err().code,
        code::PARSE
    );
}

/// A collision box (half extent 0.5 m = 34.995 u) as the only geometry.
fn collision_box_nif() -> Vec<u8> {
    build(
        100,
        &["Root"],
        &[
            extra::node_x("NiNode", 0, [0.0; 3], IDENT_ROT, 1.0, &[], &[], 3, None),
            extra::box_shape(0, [0.5, 0.5, 0.5]),
            extra::rigid_body("bhkRigidBody", 1, 1, [0.0; 3], &[]),
            extra::collision_object("bhkCollisionObject", 0, 2),
        ],
    )
}

#[test]
fn collision_and_both_geometry() {
    let c = collision_box_nif();
    let side = f64::from(nif_header::HAVOK_TO_UNITS);
    let r = run(
        &c,
        &ID,
        &c,
        &at([side as f32 / 2.0, 0.0, 0.0]),
        r#"{"geometry":"collision"}"#,
    );
    assert_eq!(r["geometry"], json!("collision"));
    near(
        f(&r, "volume_a"),
        side.powi(3),
        side.powi(3) * 0.04,
        "collision box volume",
    );
    near(
        f(&r, "pct_a_inside_b"),
        50.0,
        2.5,
        "half offset collision boxes",
    );
    // The same file has no visual geometry: "visual" reports that, "both" has both.
    let r = run(&c, &ID, &c, &ID, r#"{"geometry":"both"}"#);
    assert_eq!(r["geometry"], json!("both"));
    assert_eq!(r["visual"]["intersects"], json!(false));
    assert!(
        r["visual"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("no geometry")),
        "{r}"
    );
    near(
        f(&r["collision"], "pct_a_inside_b"),
        100.0,
        1e-6,
        "same collision box",
    );
}

#[test]
fn ffi_round_trip_null_placements_and_errors() {
    let c = cube([0.0; 3], [64.0; 3]);
    let opts = CString::new(r#"{"voxel": 4}"#).unwrap();
    let pb = NifPlacement {
        pos: [32.0, 0.0, 0.0],
        rot: [0.0; 3],
        scale: 0.0,
    };
    let mut out: *mut std::os::raw::c_char = std::ptr::null_mut();
    let mut er: *mut std::os::raw::c_char = std::ptr::null_mut();
    // SAFETY: valid buffers / out-params for the duration of the calls.
    unsafe {
        let rc = nif_ffi::nif_intersect(
            c.as_ptr(),
            c.len(),
            std::ptr::null(),
            c.as_ptr(),
            c.len(),
            &pb,
            opts.as_ptr(),
            &mut out,
            &mut er,
        );
        assert_eq!(rc, code::OK);
        assert!(er.is_null());
        let v: Value = serde_json::from_str(CStr::from_ptr(out).to_str().unwrap()).unwrap();
        near(f(&v, "pct_a_inside_b"), 50.0, 1.0, "ffi");
        nif_ffi::nif_free(out.cast());

        let rc = nif_ffi::nif_intersect(
            std::ptr::null(),
            0,
            std::ptr::null(),
            c.as_ptr(),
            c.len(),
            std::ptr::null(),
            std::ptr::null(),
            &mut out,
            &mut er,
        );
        assert_eq!(rc, code::INVALID_ARG);
        assert!(out.is_null() && !er.is_null());
        nif_ffi::nif_free(er.cast());
        let bad = CString::new("{").unwrap();
        let rc = nif_ffi::nif_intersect(
            c.as_ptr(),
            c.len(),
            std::ptr::null(),
            c.as_ptr(),
            c.len(),
            std::ptr::null(),
            bad.as_ptr(),
            &mut out,
            &mut er,
        );
        assert_eq!(rc, code::INVALID_OPTIONS);
        nif_ffi::nif_free(er.cast());
        // NULL out_json is refused, not dereferenced.
        let rc = nif_ffi::nif_intersect(
            c.as_ptr(),
            c.len(),
            std::ptr::null(),
            c.as_ptr(),
            c.len(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        assert_eq!(rc, code::INVALID_ARG);
    }
}

// ------------------------------------------------------------ README schema

fn readme_keys(section: &str) -> std::collections::BTreeSet<String> {
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    let heading = format!("### `{section}`");
    let start = readme
        .find(&heading)
        .unwrap_or_else(|| panic!("README has no {heading}"));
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

fn keys_match(
    documented: &std::collections::BTreeSet<String>,
    outputs: &[Value],
) -> Result<(), String> {
    let mut actual = std::collections::BTreeSet::new();
    for o in outputs {
        json_keys(o, &mut actual);
    }
    if *documented != actual {
        return Err(format!(
            "only in README {:?}, only in output {:?}",
            documented.difference(&actual).collect::<Vec<_>>(),
            actual.difference(documented).collect::<Vec<_>>()
        ));
    }
    Ok(())
}

fn schema_outputs() -> Vec<Value> {
    let c = cube([0.0; 3], [64.0; 3]);
    let plane_free = one_shape_nif(&[], &[]);
    let cb = collision_box_nif();
    vec![
        run(&c, &ID, &c, &at([32.0, 0.0, 0.0]), ""),
        // "both" adds the visual / collision keys, a mesh without geometry the null forms.
        run(&cb, &ID, &cb, &ID, r#"{"geometry":"both"}"#),
        run(&plane_free, &ID, &c, &ID, ""),
    ]
}

#[test]
fn readme_documents_exactly_the_intersect_keys() {
    let documented = readme_keys("intersect");
    keys_match(&documented, &schema_outputs()).unwrap();
}

#[test]
fn readme_key_check_fires_on_a_mismatch() {
    let mut documented = readme_keys("intersect");
    documented.insert("not_a_real_key".into());
    assert!(keys_match(&documented, &schema_outputs()).is_err());
    let mut documented = readme_keys("intersect");
    documented.remove("overlap_volume");
    assert!(keys_match(&documented, &schema_outputs()).is_err());
}

#[test]
fn volume_check_can_fail() {
    // The accuracy asserts above are real: a 50 % overlap is not 25 %.
    let c = cube([0.0; 3], [64.0; 3]);
    let r = run(&c, &ID, &c, &at([32.0, 0.0, 0.0]), "");
    assert!((f(&r, "pct_a_inside_b") - 25.0).abs() > 10.0);
}
