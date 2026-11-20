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
