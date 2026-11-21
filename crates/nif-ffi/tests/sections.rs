//! Unit tests for each `nif_inspect` section on synthetic NIFs, the FFI
//! surface, and (ignored) a sweep of real loose meshes.

mod common;

use common::extra::{self, U};
use common::*;
use nif_ffi::inspect::{
    WHAT_BOUNDS, WHAT_COLLISION, WHAT_EXTRA_DATA, WHAT_HEADER, WHAT_SKIN, WHAT_STRINGS,
    WHAT_TEXTURES, code, inspect,
};
use serde_json::Value;

const ALL: u32 = WHAT_HEADER
    | WHAT_BOUNDS
    | WHAT_TEXTURES
    | WHAT_STRINGS
    | WHAT_SKIN
    | WHAT_EXTRA_DATA
    | WHAT_COLLISION;

fn f32s(v: &Value) -> Vec<f32> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap() as f32)
        .collect()
}

#[test]
fn header_section_se_and_le() {
    let se = inspect(&standard_mesh(100), WHAT_HEADER).unwrap();
    let h = &se["header"];
    assert_eq!(h["engine"], "SE");
    assert_eq!(h["bs_version"], 100);
    assert_eq!(h["user_version"], 12);
    assert_eq!(h["nif_version"], 0x14020007u32);
    assert_eq!(h["nif_version_hex"], "0x14020007");
    assert_eq!(h["root_block_type"], "NiNode");
    assert_eq!(h["block_count"], 8);
    assert_eq!(h["block_types"][0], "NiNode");
    assert_eq!(h["block_types"][2], "BSTriShape");
    assert_eq!(h["block_types"][7], "BSDismemberSkinInstance");
    assert_eq!(h["strings"][5], "mat.bgsm");
    // Unrequested sections are not computed.
    assert!(se.get("bounds").is_none() && se.get("textures").is_none());

    let le = inspect(&standard_mesh(83), WHAT_HEADER).unwrap();
    assert_eq!(le["header"]["engine"], "LE");
}

#[test]
fn bounds_section_applies_node_chain() {
    let v = inspect(&standard_mesh(100), WHAT_BOUNDS).unwrap();
    let b = &v["bounds"];
    // Root transform excluded; Sub (t(0,10,0), Rz90, s2) applied to ShapeA.
    let all = &b["aabb"];
    assert_eq!(f32s(&all["min"]), [-3.0, -3.0, -3.0]);
    assert_eq!(f32s(&all["max"]), [5.0, 12.0, 5.0]);
    // Hidden shape excluded.
    let vis = &b["aabb_visible_only"];
    assert_eq!(f32s(&vis["min"]), [0.0, 5.0, 0.0]);
    assert_eq!(f32s(&vis["max"]), [5.0, 12.0, 5.0]);
    // Root (100,0,0) applied to the node-chain shapes, not to the skinned one.
    let rooted = &b["aabb_root_transform_applied"];
    assert_eq!(f32s(&rooted["min"]), [5.0, -3.0, -3.0]);
    assert_eq!(f32s(&rooted["max"]), [100.0, 12.0, 5.0]);

    let shapes = b["shapes"].as_array().unwrap();
    assert_eq!(shapes.len(), 3);
    let hid = shapes.iter().find(|s| s["name"] == "Hid").unwrap();
    assert_eq!(hid["hidden"], true);
    let sk = shapes.iter().find(|s| s["name"] == "Skinned").unwrap();
    assert_eq!(sk["skinned"], true);
    // Skin instance without NiSkinData: vertices as stored.
    assert_eq!(sk["placement"], "skin_no_skin_data");
    assert!(b["skipped"].as_array().unwrap().is_empty());
}

/// Skinned bounds = the engine's bind pose: per vertex,
/// `sum w_k * boneWorld[k] * skinToBone[k] * overall * v`, root excluded.
#[test]
fn bounds_skinned_weighted_bind_pose() {
    let v = inspect(&weighted_skin_mesh(), WHAT_BOUNDS).unwrap();
    let b = &v["bounds"];
    // v1 -> Rz90 (1,0,0) + (0,0,50) = (0,1,50)
    // v2 -> 0.5*((-2,0,0)+(0,0,50)) + 0.5*((0,2,0)+(0,0,-50)) = (-1,1,0)
    assert_eq!(f32s(&b["aabb"]["min"]), [-1.0, 1.0, 0.0]);
    assert_eq!(f32s(&b["aabb"]["max"]), [0.0, 1.0, 50.0]);
    assert_eq!(
        f32s(&b["aabb_root_transform_applied"]["min"]),
        [99.0, 1.0, 0.0]
    );
    assert_eq!(
        f32s(&b["aabb_root_transform_applied"]["max"]),
        [100.0, 1.0, 50.0]
    );
    assert_eq!(b["shapes"][0]["placement"], "skin_weighted");
}

/// LE layout: weights per bone in NiSkinData, none on the shape. Same scene
/// and same answer as the per-vertex case.
#[test]
fn bounds_skinned_weighted_from_skin_data() {
    let v = inspect(&le_weighted_skin_mesh(), WHAT_BOUNDS).unwrap();
    let b = &v["bounds"];
    assert_eq!(b["shapes"][0]["placement"], "skin_weighted");
    assert_eq!(f32s(&b["aabb"]["min"]), [-1.0, 1.0, 0.0]);
    assert_eq!(f32s(&b["aabb"]["max"]), [0.0, 1.0, 50.0]);
}

/// No vertex weights anywhere: every bone agrees on the bind map, so it
/// is exact. Here skinToBone = inverse(boneWorld), so the bind map is identity.
#[test]
fn bounds_skinned_bones_agree_without_weights() {
    // inverse of (Rz90, t(0,0,50)): R^T, -R^T t = (0,0,-50)
    let rz90_t: [f32; 9] = [0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
    let blocks = vec![
        node(0, 0, [100.0, 0.0, 0.0], IDENT_ROT, 1.0, &[1, 2]),
        node(1, 0, [0.0, 0.0, 50.0], ROT_Z90, 1.0, &[]),
        shape(
            2,
            0,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &[[1.0, 0.0, 0.0], [0.0, 2.0, 3.0]],
            3,
            -1,
        ),
        skin_instance(4, 0, &[1]),
        skin_data(
            (IDENT_ROT, [0.0; 3], 1.0),
            &[(rz90_t, [0.0, 0.0, -50.0], 1.0)],
        ),
    ];
    let nif = build(100, &["Root", "Bone1", "Skin"], &blocks);
    let v = inspect(&nif, WHAT_BOUNDS).unwrap();
    let b = &v["bounds"];
    assert_eq!(b["shapes"][0]["placement"], "skin_bones_agree");
    assert_eq!(f32s(&b["aabb"]["min"]), [0.0, 0.0, 0.0]);
    assert_eq!(f32s(&b["aabb"]["max"]), [1.0, 2.0, 3.0]);
}

/// The unskinned chain applies the stored Matrix33 row-major (verified on real
/// skinned meshes, `tests/real_meshes.rs`): an asymmetric rotation must move
/// (0,0,1) to +Y, not -Y, under Rx(-90) stored as rows (1,0,0),(0,0,1),(0,-1,0).
#[test]
fn bounds_rotation_is_row_major() {
    let rx: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0];
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
        node(1, 0, [0.0; 3], rx, 1.0, &[2]),
        shape(2, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0, 0.0, 1.0]], -1, -1),
    ];
    let nif = build(100, &["Root", "N", "S"], &blocks);
    let v = inspect(&nif, WHAT_BOUNDS).unwrap();
    assert_eq!(f32s(&v["bounds"]["aabb"]["min"]), [0.0, 1.0, 0.0]);
}

/// nif.xml NiObjectNET for BSLightingShaderProperty: Shader Type, THEN Name,
/// then the extra-data list. The decoded name, type and the fields after them
/// must be right, also with extra-data refs present.
#[test]
fn lighting_shader_type_name_and_alignment() {
    for extra in [&[][..], &[0, 0][..]] {
        let blocks = vec![
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0; 3]], -1, 2),
            lighting_shader_ex(6, 2, extra, 3),
            texture_set(&["hair.dds"]),
        ];
        let nif_bytes = build(100, &["Root", "Shape", "HairShader"], &blocks);
        let nif = nif_header::NifFile::from_bytes(&nif_bytes, "").unwrap();
        let Some(nif_header::NifBlock::Shader(sh)) = nif.block(2) else {
            panic!("shader block")
        };
        assert_eq!(sh.name, "HairShader", "extra refs {extra:?}");
        assert_eq!(sh.shader_type, 6);
        assert_eq!(sh.texture_set_ref, 3);
        assert_eq!(sh.glossiness, 42.0);
        let v = inspect(&nif_bytes, WHAT_TEXTURES | WHAT_STRINGS).unwrap();
        let t = &v["textures"][0];
        assert_eq!(t["shader_name"], "HairShader");
        assert_eq!(t["shader_type"], 6);
        assert_eq!(t["slots"][0]["path"], "hair.dds");
    }
}

/// Non-UTF-8 strings decode as Windows-1252 (never U+FFFD); the JSON stays
/// valid UTF-8.
#[test]
fn windows_1252_strings_are_decoded_losslessly() {
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
        shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0; 3]], -1, 2),
        lighting_shader(0, -1, 3),
        texture_set_raw(&[b"textures\\caf\xE9.dds", "textures\\naïve.dds".as_bytes()]),
    ];
    let mut bytes = build(100, &["Root", "Qx"], &blocks);
    patch_bytes(&mut bytes, b"Qx", b"\x93x"); // header string: 0x93 = U+201C
    let v = inspect(&bytes, WHAT_HEADER | WHAT_TEXTURES | WHAT_STRINGS).unwrap();
    assert_eq!(v["header"]["strings"][1], "\u{201C}x");
    assert_eq!(
        v["textures"][0]["slots"][0]["path"],
        "textures\\caf\u{e9}.dds"
    );
    // valid UTF-8 stays UTF-8
    assert_eq!(v["textures"][0]["slots"][1]["path"], "textures\\naïve.dds");
    let text = serde_json::to_string(&v).unwrap();
    assert!(!text.contains('\u{FFFD}'));
}

#[test]
fn block_and_string_count_caps() {
    use nif_ffi::inspect::{MAX_BLOCKS, MAX_STRINGS};
    let e = inspect(&empty_block_bomb(MAX_BLOCKS as usize + 1, 0), ALL).unwrap_err();
    assert_eq!(e.code, code::TOO_LARGE, "{}", e.message);
    let e = inspect(&empty_block_bomb(1, MAX_STRINGS as usize + 1), ALL).unwrap_err();
    assert_eq!(e.code, code::TOO_LARGE, "{}", e.message);
    // At the limit: accepted.
    inspect(&empty_block_bomb(1000, 1000), ALL).unwrap();
}

#[test]
fn bounds_reports_skipped_shapes() {
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1, 2]),
        shape(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[], -1, -1), // no vertices
        shape(
            0,
            0,
            [0.0; 3],
            IDENT_ROT,
            1.0,
            &[[f32::NAN, 0.0, 0.0]],
            -1,
            -1,
        ),
    ];
    let nif = build(100, &["Root"], &blocks);
    let v = inspect(&nif, WHAT_BOUNDS).unwrap();
    let skipped = v["bounds"]["skipped"].as_array().unwrap();
    let reasons: Vec<&str> = skipped
        .iter()
        .map(|s| s["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, ["no_vertices", "non_finite_vertices"]);
    assert!(v["bounds"]["aabb"].is_null());
}

#[test]
fn textures_section_lists_all_slots_in_order() {
    let v = inspect(&standard_mesh(100), WHAT_TEXTURES).unwrap();
    let t = v["textures"].as_array().unwrap();
    let a = t.iter().find(|s| s["shape_name"] == "ShapeA").unwrap();
    assert_eq!(a["shader_block_type"], "BSLightingShaderProperty");
    assert_eq!(a["shader_type"], 1);
    assert_eq!(a["shader_name"], "mat.bgsm");
    assert_eq!(a["material_path"], "mat.bgsm");
    let slots = a["slots"].as_array().unwrap();
    assert_eq!(slots.len(), 3);
    assert_eq!(slots[0]["path"], "a.dds");
    assert_eq!(slots[1]["slot"], 1);
    assert_eq!(slots[1]["path"], ""); // empty slots are kept
    assert_eq!(slots[2]["path"], "c.dds");
    // File order: Skinned (block 2) precedes ShapeA (block 3); a shape with no
    // shader still gets an entry.
    assert_eq!(t[0]["shape_name"], "Skinned");
    assert!(t[0]["shader_block"].is_null());
}

#[test]
fn strings_section_has_locations() {
    let v = inspect(&standard_mesh(100), WHAT_STRINGS).unwrap();
    let s = &v["strings"];
    assert_eq!(s["header"][0]["index"], 0);
    assert_eq!(s["header"][0]["value"], "Root");
    let blocks = s["blocks"].as_array().unwrap();
    let find = |blk: u64, field: &str| {
        blocks
            .iter()
            .find(|b| b["block"] == blk && b["field"] == field)
            .unwrap_or_else(|| panic!("missing block {blk} field {field}"))
    };
    assert_eq!(find(0, "name")["value"], "Root");
    assert_eq!(find(0, "name")["string_index"], 0);
    assert_eq!(find(3, "name")["value"], "ShapeA");
    assert_eq!(find(4, "name")["value"], "mat.bgsm");
    assert_eq!(find(5, "textures[0]")["value"], "a.dds");
    assert_eq!(find(5, "textures[2]")["value"], "c.dds");
}

#[test]
fn skin_section_has_bones_and_body_parts() {
    let v = inspect(&standard_mesh(100), WHAT_SKIN).unwrap();
    let sk = v["skin"].as_array().unwrap();
    assert_eq!(sk.len(), 1);
    let s = &sk[0];
    assert_eq!(s["shape_name"], "Skinned");
    assert_eq!(s["skin_instance_type"], "BSDismemberSkinInstance");
    assert_eq!(s["bones"][0]["block"], 1);
    assert_eq!(s["bones"][0]["name"], "Sub");
    assert_eq!(s["partitions"][0]["body_part"], 32);
    assert_eq!(s["partitions"][0]["part_flag"], 257);
    assert_eq!(s["partitions"][1]["body_part"], 33);
}

#[test]
fn all_sections_together() {
    let v = inspect(&standard_mesh(100), ALL).unwrap();
    for k in [
        "header",
        "bounds",
        "textures",
        "strings",
        "skin",
        "extra_data",
        "collision",
    ] {
        assert!(v.get(k).is_some(), "missing {k}");
    }
}

#[test]
fn unsupported_formats_get_the_unsupported_code() {
    // bs 130 = Fallout 4 layout; not Skyrim.
    let e = inspect(&standard_mesh(130), ALL).unwrap_err();
    assert_eq!(e.code, code::UNSUPPORTED_FORMAT, "{}", e.message);
    assert!(e.message.contains("bs_version"));
    // Old version word.
    let mut old = standard_mesh(100);
    let nl = old.iter().position(|&b| b == b'\n').unwrap();
    old[nl + 1..nl + 5].copy_from_slice(&0x0A010000u32.to_le_bytes());
    let e = inspect(&old, ALL).unwrap_err();
    assert_eq!(e.code, code::UNSUPPORTED_FORMAT);
}

#[test]
fn bad_input_is_an_error_not_a_panic() {
    assert_eq!(inspect(&[], ALL).unwrap_err().code, code::INVALID_ARG);
    assert_eq!(inspect(b"hello world", ALL).unwrap_err().code, code::PARSE);
    let good = standard_mesh(100);
    assert_eq!(inspect(&good, 0).unwrap_err().code, code::INVALID_ARG);
    assert_eq!(
        inspect(&good, 0x8000).unwrap_err().code,
        code::UNSUPPORTED_FLAGS
    );
    // The two Batch B bits are real sections now, even on a mesh without any.
    for bit in [WHAT_EXTRA_DATA, WHAT_COLLISION] {
        let v = inspect(&good, bit).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 1);
    }
    assert_eq!(
        inspect(&good, WHAT_HEADER | 0x80).unwrap_err().code,
        code::UNSUPPORTED_FLAGS
    );
    assert_eq!(
        inspect(&good[..good.len() - 5], ALL).unwrap_err().code,
        code::PARSE
    );
}

// ------------------------------------------------------------------ FFI layer

mod ffi {
    use super::*;
    use nif_ffi::{nif_free, nif_inspect, nif_version};
    use std::ffi::CStr;
    use std::os::raw::c_char;

    fn call(buf: *const u8, len: usize, what: u32) -> (i32, Option<String>, Option<String>) {
        let mut out: *mut c_char = std::ptr::null_mut();
        let mut err: *mut c_char = std::ptr::null_mut();
        let rc = unsafe { nif_inspect(buf, len, what, &mut out, &mut err) };
        let take = |p: *mut c_char| {
            if p.is_null() {
                None
            } else {
                let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string();
                unsafe { nif_free(p as *mut _) };
                Some(s)
            }
        };
        (rc, take(out), take(err))
    }

    #[test]
    fn success_returns_json_and_frees() {
        let nif = standard_mesh(100);
        let (rc, out, err) = call(nif.as_ptr(), nif.len(), WHAT_HEADER);
        assert_eq!(rc, 0);
        assert!(err.is_none());
        let v: Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(v["header"]["engine"], "SE");
    }

    #[test]
    fn null_and_zero_are_errors() {
        let (rc, out, err) = call(std::ptr::null(), 0, WHAT_HEADER);
        assert_eq!(rc, code::INVALID_ARG);
        assert!(out.is_none());
        assert!(err.unwrap().contains("NULL"));
        let nif = standard_mesh(100);
        let (rc, ..) = call(nif.as_ptr(), 0, WHAT_HEADER);
        assert_eq!(rc, code::INVALID_ARG);
        // NULL out_json and NULL err must not crash.
        let rc = unsafe {
            nif_inspect(
                nif.as_ptr(),
                nif.len(),
                WHAT_HEADER,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, code::INVALID_ARG);
        let rc = unsafe {
            let mut out: *mut c_char = std::ptr::null_mut();
            nif_inspect(std::ptr::null(), 5, 1, &mut out, std::ptr::null_mut())
        };
        assert_eq!(rc, code::INVALID_ARG);
    }

    /// The size limit is checked before a slice is formed from the pointer: a
    /// huge `len` with a pointer to nothing must be refused, not read (a slice
    /// over isize::MAX bytes is UB; debug builds abort on it).
    #[test]
    fn huge_len_is_refused_before_touching_the_pointer() {
        let dangling = std::ptr::NonNull::<u8>::dangling().as_ptr();
        for len in [usize::MAX, isize::MAX as usize + 1, (1usize << 30) + 1] {
            let (rc, out, err) = call(dangling, len, WHAT_HEADER);
            assert_eq!(rc, code::TOO_LARGE, "len {len}");
            assert!(out.is_none());
            assert!(err.unwrap().contains("limit"));
        }
    }

    /// Out-params are reset on entry, so a caller's stale pointers never look
    /// like results, and every error path sets *err.
    #[test]
    fn out_params_are_reset_on_every_path() {
        let nif = standard_mesh(100);
        let cases: [(*const u8, usize, u32, i32); 4] = [
            (std::ptr::null(), 10, WHAT_HEADER, code::INVALID_ARG),
            (nif.as_ptr(), nif.len(), 0, code::INVALID_ARG),
            (nif.as_ptr(), 20, WHAT_HEADER, code::PARSE),
            (nif.as_ptr(), nif.len(), 0x8000, code::UNSUPPORTED_FLAGS),
        ];
        for (buf, len, what, want) in cases {
            let mut out = 0x10 as *mut c_char; // stale garbage
            let mut err = 0x10 as *mut c_char;
            let rc = unsafe { nif_inspect(buf, len, what, &mut out, &mut err) };
            assert_eq!(rc, want);
            assert!(out.is_null(), "out_json not reset (rc {rc})");
            assert!(!err.is_null(), "no error message (rc {rc})");
            let msg = unsafe { CStr::from_ptr(err) }.to_str().unwrap().to_string();
            assert!(!msg.is_empty());
            unsafe { nif_free(err as *mut _) };
        }
        // Success: *err stays NULL.
        let mut out = 0x10 as *mut c_char;
        let mut err = 0x10 as *mut c_char;
        let rc = unsafe { nif_inspect(nif.as_ptr(), nif.len(), WHAT_HEADER, &mut out, &mut err) };
        assert_eq!(rc, 0);
        assert!(err.is_null() && !out.is_null());
        unsafe { nif_free(out as *mut _) };
    }

    #[test]
    fn free_null_is_a_noop() {
        unsafe { nif_free(std::ptr::null_mut()) };
    }

    #[test]
    fn version_string_matches_header_define() {
        let v = unsafe { CStr::from_ptr(nif_version()) }.to_str().unwrap();
        assert_eq!(v, nif_ffi::VERSION_STR);
        let header =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/include/nif_api.h"))
                .unwrap();
        let define = header
            .lines()
            .find(|l| l.starts_with("#define NIF_API_VERSION"))
            .expect("NIF_API_VERSION define");
        assert!(define.contains(&format!("\"{v}\"")), "{define} vs {v}");
    }

    #[test]
    fn threads_do_not_interfere() {
        let nif = std::sync::Arc::new(standard_mesh(100));
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let n = nif.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        let (rc, out, _) = call(n.as_ptr(), n.len(), ALL);
                        assert_eq!(rc, 0);
                        assert!(out.unwrap().contains("\"skin\""));
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
    }
}

// ------------------------------------------------------- header/exports drift

fn header_text() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/include/nif_api.h")).unwrap()
}

/// Function names declared in the header: lines that look like `<type> name(`.
fn header_functions() -> Vec<String> {
    let mut out = Vec::new();
    let text = header_text();
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with('#') || t.starts_with('/') || t.starts_with('*') || t.is_empty() {
            continue;
        }
        if let Some(paren) = t.find('(') {
            let before = &t[..paren];
            if let Some(name) = before.split_whitespace().last() {
                let name = name.trim_start_matches('*');
                if name.starts_with("nif_") {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}

/// Exported symbol names found in the Rust source (`#[unsafe(no_mangle)]`
/// followed by `pub [unsafe] extern "C" fn name`).
fn rust_exports() -> Vec<String> {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs")).unwrap();
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if l.trim() == "#[unsafe(no_mangle)]" {
            let decl = lines[i + 1];
            let after = decl.split("fn ").nth(1).expect("fn after no_mangle");
            out.push(after.split('(').next().unwrap().trim().to_string());
        }
    }
    out
}

#[test]
fn header_and_rust_exports_do_not_drift() {
    let mut h = header_functions();
    let mut r = rust_exports();
    h.sort();
    r.sort();
    assert_eq!(
        h, r,
        "functions declared in nif_api.h vs #[no_mangle] exports in lib.rs"
    );
    assert!(h.contains(&"nif_inspect".to_string()));
    assert!(h.contains(&"nif_replace_strings".to_string()));
}

#[test]
fn drift_check_fires_on_a_mismatch() {
    // Proof the comparison can fail: a header with an extra function must differ.
    let mut h = header_functions();
    h.push("nif_not_exported".into());
    h.sort();
    let mut r = rust_exports();
    r.sort();
    assert_ne!(h, r);
}

#[test]
fn header_codes_match_rust_codes() {
    let text = header_text();
    let get = |name: &str| -> i32 {
        text.lines()
            .find(|l| l.starts_with(&format!("#define {name} ")))
            .unwrap_or_else(|| panic!("{name} missing in header"))
            .split_whitespace()
            .nth(2)
            .unwrap()
            .parse()
            .unwrap()
    };
    assert_eq!(get("NIF_OK"), code::OK);
    assert_eq!(get("NIF_ERR_INVALID_ARG"), code::INVALID_ARG);
    assert_eq!(get("NIF_ERR_PARSE"), code::PARSE);
    assert_eq!(get("NIF_ERR_UNSUPPORTED_FORMAT"), code::UNSUPPORTED_FORMAT);
    assert_eq!(get("NIF_ERR_PANIC"), code::PANIC);
    assert_eq!(get("NIF_ERR_TOO_LARGE"), code::TOO_LARGE);
    assert_eq!(get("NIF_ERR_UNSUPPORTED_FLAGS"), code::UNSUPPORTED_FLAGS);
    assert_eq!(get("NIF_ERR_REFUSED"), code::REFUSED);
    assert_eq!(get("NIF_ERR_NOT_REPRESENTABLE"), code::NOT_REPRESENTABLE);
    assert_eq!(get("NIF_ERR_INVALID_MAP"), code::INVALID_MAP);
    assert_eq!(get("NIF_ERR_INVALID_OPTIONS"), code::INVALID_OPTIONS);
    let flag = |name: &str| -> u32 {
        let l = text
            .lines()
            .find(|l| l.starts_with(&format!("#define {name} ")))
            .unwrap_or_else(|| panic!("{name} missing"));
        let tok = l.split_whitespace().nth(2).unwrap().trim_end_matches('u');
        u32::from_str_radix(tok.trim_start_matches("0x"), 16).unwrap()
    };
    assert_eq!(flag("NIF_WHAT_HEADER"), WHAT_HEADER);
    assert_eq!(flag("NIF_WHAT_BOUNDS"), WHAT_BOUNDS);
    assert_eq!(flag("NIF_WHAT_TEXTURES"), WHAT_TEXTURES);
    assert_eq!(flag("NIF_WHAT_STRINGS"), WHAT_STRINGS);
    assert_eq!(flag("NIF_WHAT_SKIN"), WHAT_SKIN);
    assert_eq!(flag("NIF_WHAT_EXTRA_DATA"), WHAT_EXTRA_DATA);
    assert_eq!(flag("NIF_WHAT_COLLISION"), WHAT_COLLISION);
    use nif_ffi::vbo::*;
    assert_eq!(flag("NIF_VBO_NORMAL"), VBO_NORMAL);
    assert_eq!(flag("NIF_VBO_UV"), VBO_UV);
    assert_eq!(flag("NIF_VBO_COLOR"), VBO_COLOR);
    assert_eq!(flag("NIF_VBO_TANGENT"), VBO_TANGENT);
    assert_eq!(flag("NIF_VBO_BITANGENT"), VBO_BITANGENT);
    assert_eq!(flag("NIF_VBO_INDEX_U16"), VBO_INDEX_U16);
    assert_eq!(flag("NIF_VBO_NO_TRANSFORM"), VBO_NO_TRANSFORM);
    assert_eq!(flag("NIF_VBO_BIND_SKIN"), VBO_BIND_SKIN);
}

// ------------------------------------------------------------ README schema

/// Quoted keys (`"name":`) in the first code fence after `### \`section\``.
fn readme_keys(readme: &str, section: &str) -> std::collections::BTreeSet<String> {
    let heading = format!("### `{section}`");
    let start = readme
        .find(&heading)
        .unwrap_or_else(|| panic!("README has no {heading}"));
    let rest = &readme[start..];
    let open = rest.find("```").expect("code fence") + 3;
    let close = open + rest[open..].find("```").expect("closing fence");
    let block = &rest[open..close];
    let mut keys = std::collections::BTreeSet::new();
    // Odd segments are inside quotes; a key is a quoted segment followed by ':'.
    let segs: Vec<&str> = block.split('"').collect();
    for i in (1..segs.len()).step_by(2) {
        let after = segs.get(i + 1).map(|s| s.trim_start()).unwrap_or("");
        if after.starts_with(':') {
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

fn keys_check(readme: &str, outputs: &[Value]) -> Result<(), String> {
    for section in [
        "header",
        "bounds",
        "textures",
        "strings",
        "skin",
        "extra_data",
        "collision",
    ] {
        let documented = readme_keys(readme, section);
        let mut actual = std::collections::BTreeSet::new();
        for o in outputs {
            json_keys(&o[section], &mut actual);
        }
        if documented != actual {
            return Err(format!(
                "{section}: only in README {:?}, only in output {:?}",
                documented.difference(&actual).collect::<Vec<_>>(),
                actual.difference(&documented).collect::<Vec<_>>()
            ));
        }
    }
    Ok(())
}

fn schema_outputs() -> Vec<Value> {
    // standard mesh: every section populated; second mesh: a skipped shape.
    let skipped = build(
        100,
        &["Root"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            shape(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[], -1, -1),
        ],
    );
    vec![
        inspect(&standard_mesh(100), ALL).unwrap(),
        inspect(&skipped, ALL).unwrap(),
        inspect(&extra::extra_collision_mesh(100), ALL).unwrap(),
        inspect(&le_collision_mesh(), ALL).unwrap(),
        inspect(&extra::more_extra_mesh(100), ALL).unwrap(),
        // 1.5.0: switch / LOD nodes, so the `switch_nodes` keys are checked.
        inspect(&node_tail_mesh(100), ALL).unwrap(),
    ]
}

#[test]
fn extra_data_text_keys_bone_lod_decal_binary_large_ref() {
    for bs in [100, 83] {
        let v = inspect(&extra::more_extra_mesh(bs), WHAT_EXTRA_DATA | WHAT_STRINGS).unwrap();
        for b in v["extra_data"]["blocks"].as_array().unwrap() {
            assert!(b["error"].is_null(), "{b}");
            assert_eq!(b["owners"], serde_json::json!([0]));
        }
        let keys = &block_of(&v, 1)["payload"];
        assert_eq!(keys["kind"], "text_keys");
        assert_eq!(
            keys["keys"],
            serde_json::json!([
                { "time": 0.0, "string_index": 2, "value": "start" },
                { "time": 2.5, "string_index": 3, "value": "end" },
                { "time": 3.0, "string_index": null, "value": "" },
            ])
        );
        let lod = &block_of(&v, 2)["payload"];
        assert_eq!(lod["kind"], "bone_lod");
        assert_eq!(lod["bones"][0]["distance"], 500);
        assert_eq!(lod["bones"][0]["name"], "Bip01 Head");
        let decal = &block_of(&v, 3)["payload"];
        assert_eq!(decal["kind"], "decal_placement");
        assert_eq!(decal["value"], 1.5);
        assert_eq!(decal["vector_counts"], serde_json::json!([2, 1]));
        assert_eq!(block_of(&v, 4)["payload"]["data_len"], 5);
        let lr = block_of(&v, 5);
        assert_eq!(lr["payload"]["large_ref"], true);
        assert!(lr["name_index"].is_null());
        // STRINGS: every text-key string and bone name, with block + field.
        let strings = v["strings"]["blocks"].as_array().unwrap();
        let find = |block: u64, field: &str| {
            strings
                .iter()
                .find(|s| s["block"] == block && s["field"] == field)
                .unwrap_or_else(|| panic!("no {field} string in block {block}"))
                .clone()
        };
        assert_eq!(find(1, "text_keys[0]")["value"], "start");
        assert_eq!(find(1, "text_keys[1]")["string_index"], 3);
        assert!(
            !strings
                .iter()
                .any(|s| s["block"] == 1 && s["field"] == "text_keys[2]"),
            "a key without text lists no string"
        );
        assert_eq!(find(2, "bone_lod[0].name")["value"], "Bip01 Head");
    }
}

#[test]
fn readme_schema_matches_output() {
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    keys_check(&readme, &schema_outputs()).unwrap();
}

#[test]
fn readme_schema_check_fires_on_a_missing_key() {
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    let mutated = readme.replacen("\"vertex_count\":", "\"vertex_cnt\":", 1);
    assert_ne!(mutated, readme);
    let e = keys_check(&mutated, &schema_outputs()).unwrap_err();
    assert!(
        e.contains("vertex_cnt") && e.contains("vertex_count"),
        "{e}"
    );
}

// ----------------------------------------------------- EXTRA_DATA / COLLISION

fn block_of(v: &Value, idx: u64) -> &Value {
    v["extra_data"]["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["block"] == idx)
        .unwrap_or_else(|| panic!("no extra-data block {idx}"))
}

#[test]
fn extra_data_section_decodes_every_payload_type() {
    for bs in [100, 83] {
        let v = inspect(&extra::extra_collision_mesh(bs), WHAT_EXTRA_DATA).unwrap();
        let e = &v["extra_data"];
        let blocks = e["blocks"].as_array().unwrap();
        // 12 extra-data blocks (3..=14), nothing else.
        assert_eq!(blocks.len(), 12, "{blocks:?}");
        for b in blocks {
            assert_eq!(b["owners"], serde_json::json!([0]), "owner of {b}");
            assert!(b["error"].is_null(), "{b}");
        }
        let bsx = block_of(&v, 3);
        assert_eq!(bsx["type"], "BSXFlags");
        assert_eq!(bsx["name"], "BSX");
        assert_eq!(bsx["payload"]["flags"], 0b1_0011);
        assert_eq!(
            bsx["payload"]["flag_names"],
            serde_json::json!(["Animated", "Havok", "Addon"])
        );
        assert_eq!(block_of(&v, 4)["payload"]["value"], "hello");
        assert_eq!(block_of(&v, 4)["payload"]["string_index"], 2);
        let inv = &block_of(&v, 5)["payload"];
        assert_eq!(inv["rotation"], serde_json::json!([4712, 0, 959]));
        assert_eq!(inv["zoom"], 1.25);
        let bg = &block_of(&v, 6)["payload"];
        assert_eq!(bg["file"], "graph.hkx");
        assert_eq!(bg["controls_base_skeleton"], true);
        let fm = &block_of(&v, 7)["payload"];
        assert_eq!(fm["kind"], "furniture_marker");
        assert_eq!(fm["positions"].as_array().unwrap().len(), 2);
        let bound = &block_of(&v, 8)["payload"];
        assert_eq!(f32s(&bound["center"]), [1.0, 2.0, 3.0]);
        assert_eq!(f32s(&bound["half_extents"]), [4.0, 5.0, 6.0]);
        assert_eq!(block_of(&v, 9)["payload"]["value"], 2.5);
        assert_eq!(
            block_of(&v, 10)["payload"]["values"],
            serde_json::json!(["ab", "cde"])
        );
        assert_eq!(block_of(&v, 11)["payload"]["kind"], "cloth");
        assert_eq!(block_of(&v, 11)["payload"]["byte_len"], 10);
        assert_eq!(block_of(&v, 12)["payload"]["value"], true);
        assert_eq!(block_of(&v, 13)["payload"]["value"], 42);
        // A type nobody decodes is reported, with its size, not dropped.
        let mystery = block_of(&v, 14);
        assert_eq!(mystery["type"], "BSMysteryExtraData");
        assert_eq!(mystery["payload"]["kind"], "unknown");
        assert_eq!(mystery["name"], "Mystery");

        // Owner side: Root names all twelve.
        let objects = e["objects"].as_array().unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0]["block"], 0);
        assert_eq!(objects[0]["extra_data_refs"].as_array().unwrap().len(), 12);

        // Addon node: the BSValueNode.
        let addon = e["addon_nodes"].as_array().unwrap();
        assert_eq!(addon.len(), 1);
        assert_eq!(addon[0]["block"], 1);
        assert_eq!(addon[0]["name"], "Addon");
        assert_eq!(addon[0]["type"], "BSValueNode");
        assert_eq!(addon[0]["value"], 77);
        assert_eq!(addon[0]["flags"], 2);

        // Furniture markers: flattened with named entry flags.
        let m = e["furniture_markers"].as_array().unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(
            (m[0]["block"].as_u64(), m[0]["index"].as_u64()),
            (Some(7), Some(0))
        );
        assert_eq!(f32s(&m[0]["position"]), [1.0, 2.0, 3.0]);
        assert_eq!(m[0]["heading"], 1.5);
        assert_eq!(m[0]["animation_type_name"], "Sit");
        assert_eq!(
            m[0]["entry_point_names"],
            serde_json::json!(["Front", "Right"])
        );
        assert_eq!(m[1]["animation_type_name"], "Sleep");
        assert_eq!(m[1]["entry_point_names"], serde_json::json!(["Up"]));
    }
}

#[test]
fn strings_section_lists_extra_data_strings_with_block_and_field() {
    let v = inspect(&extra::extra_collision_mesh(100), WHAT_STRINGS).unwrap();
    let blocks = v["strings"]["blocks"].as_array().unwrap();
    let find = |block: u64, field: &str| {
        blocks
            .iter()
            .find(|s| s["block"] == block && s["field"] == field)
            .unwrap_or_else(|| panic!("no {field} string in block {block}"))
    };
    assert_eq!(find(3, "name")["value"], "BSX");
    assert_eq!(find(3, "name")["string_index"], 1);
    assert_eq!(find(3, "name")["block_type"], "BSXFlags");
    assert_eq!(find(4, "string_data")["value"], "hello");
    assert_eq!(find(6, "behavior_graph_file")["value"], "graph.hkx");
    assert_eq!(find(10, "strings[0]")["value"], "ab");
    assert_eq!(find(10, "strings[1]")["value"], "cde");
    assert!(find(10, "strings[1]")["string_index"].is_null());
    // The BSValueNode's own name is a node name.
    assert_eq!(find(1, "name")["value"], "Addon");
}

fn object_of(v: &Value, block: u64) -> &Value {
    v["collision"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["block"] == block)
        .unwrap_or_else(|| panic!("no collision object {block}"))
}

#[test]
fn collision_section_places_by_owner_and_reports_the_body() {
    let v = inspect(&extra::extra_collision_mesh(100), WHAT_COLLISION).unwrap();
    let c = &v["collision"];
    assert_eq!(c["objects"].as_array().unwrap().len(), 2);

    // Object 17: owned by node 2 (t(0,10,0), Rz90, s2) and pointed at it.
    let o = object_of(&v, 17);
    assert_eq!(o["owner_block"], 2);
    assert_eq!(o["owner_name"], "Body");
    assert_eq!(o["target_block"], 2);
    assert_eq!(o["owner_matches_target"], true);
    assert_eq!(o["triangle_count"], 12);
    assert_eq!(o["solid"], true);
    // box half (0.5, 1, 1.5) m, body T translation (0,0,1) m; node maps
    // (x, y, z) -> (-2y, 2x + 10, 2z).
    let (lo, hi) = (f32s(&o["aabb"]["min"]), f32s(&o["aabb"]["max"]));
    let want_lo = [-2.0 * U, 10.0 - U, -U];
    let want_hi = [2.0 * U, 10.0 + U, 5.0 * U];
    for a in 0..3 {
        assert!(
            (lo[a] - want_lo[a]).abs() < 1e-2,
            "min {a}: {lo:?} vs {want_lo:?}"
        );
        assert!(
            (hi[a] - want_hi[a]).abs() < 1e-2,
            "max {a}: {hi:?} vs {want_hi:?}"
        );
    }
    // The root's own transform (+100 in x) is excluded, then applied.
    let rlo = f32s(&o["aabb_root_transform_applied"]["min"]);
    assert!((rlo[0] - (want_lo[0] + 100.0)).abs() < 1e-2);

    let b = &o["body"];
    assert_eq!(b["type"], "bhkRigidBodyT");
    assert_eq!(b["layer"], 1);
    assert_eq!(b["layer_name"], "STATIC");
    assert_eq!(b["filter_flags"], 0x21);
    assert_eq!(b["biped_part"], 1);
    assert_eq!(b["mopp_scaled"], true);
    assert_eq!(b["group"], 5);
    assert_eq!(b["mass"], 12.5);
    assert_eq!(b["friction"], 0.5);
    assert_eq!(
        b["restitution"].as_f64().map(|x| (x * 10.0).round()),
        Some(4.0)
    );
    assert_eq!(b["motion_type_name"], "FIXED");
    assert_eq!(b["quality_name"], "FIXED");
    assert_eq!(b["constraint_refs"], serde_json::json!([18]));
    assert_eq!(b["applies_transform"], true);

    // Shape tree + materials.
    let t = &o["shape_tree"];
    assert_eq!(t["type"], "bhkBoxShape");
    assert_eq!(t["material"], 0x1234);
    assert_eq!(t["triangle_count"], 12);
    assert_eq!(
        o["materials"],
        serde_json::json!([{ "material": 0x1234, "material_hex": "0x00001234", "triangles": 12 }])
    );

    // Object 21: its target pointer names the scene root, but node 1 holds
    // the ref, so node 1 (t(0,0,50)) places it. The plain bhkRigidBody ignores
    // its own translation.
    let o = object_of(&v, 21);
    assert_eq!(o["owner_block"], 1);
    assert_eq!(o["target_block"], 0);
    assert_eq!(o["owner_matches_target"], false);
    assert_eq!(o["solid"], false); // layer 4 (CLUTTER)
    let (lo, hi) = (f32s(&o["aabb"]["min"]), f32s(&o["aabb"]["max"]));
    let mid_z = (lo[2] + hi[2]) * 0.5;
    assert!((mid_z - 50.0).abs() < 1e-2, "centred on the owner: {mid_z}");

    // Whole-file boxes: all objects, and only the solid one.
    assert!(!c["aabb"].is_null());
    assert_eq!(c["aabb_solid_only"], object_of(&v, 17)["aabb"]);
}

#[test]
fn collision_reports_constraints_and_unknown_blocks_without_failing() {
    let v = inspect(&extra::extra_collision_mesh(100), WHAT_COLLISION).unwrap();
    let c = &v["collision"];
    let cons = c["constraints"].as_array().unwrap();
    assert_eq!(cons.len(), 2);
    assert_eq!(cons[0]["type"], "bhkRagdollConstraint");
    assert_eq!(
        (cons[0]["entity_a"].as_i64(), cons[0]["entity_b"].as_i64()),
        (Some(16), Some(16))
    );
    assert_eq!(cons[1]["type"], "bhkMalleableConstraint");
    assert_eq!(cons[1]["wrapped_type"], 7);
    assert_eq!(cons[1]["entity_b"], 22);
    assert!(cons[1]["error"].is_null());
    assert_eq!(
        c["unknown_blocks"],
        serde_json::json!([{ "block": 20, "type": "bhkAabbPhantom" }])
    );
    let ph = c["phantoms"].as_array().unwrap();
    assert_eq!(ph.len(), 1);
    assert_eq!(
        (ph[0]["block"].clone(), ph[0]["shape"].clone()),
        (24.into(), 23.into())
    );
    assert_eq!(ph[0]["layer"], 30);
    assert!(ph[0]["error"].is_null(), "{}", ph[0]);
    assert_eq!(ph[0]["transform"][12], 1.0);
    assert_eq!(ph[0]["transform"][14], 3.0);

    // An object whose shape type nobody decodes keeps its type name.
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        extra::collision_object("bhkCollisionObject", 0, 2),
        extra::rigid_body("bhkRigidBody", 3, 1, [0.0; 3], &[]),
        extra::extra("bhkFutureShape", vec![0u8; 20]),
    ];
    let nif = build(100, &["Root"], &blocks);
    let v = inspect(&nif, WHAT_COLLISION).unwrap();
    let o = object_of(&v, 1);
    assert_eq!(o["triangle_count"], 0);
    assert_eq!(o["shape_tree"]["type"], "bhkFutureShape");
    assert_eq!(o["shape_tree"]["decoded"], false);
    assert!(
        o["unsupported"][0]
            .as_str()
            .unwrap()
            .contains("bhkFutureShape")
    );
    // No triangles: the file-level boxes are null, not an error.
    assert!(v["collision"]["aabb"].is_null());
}

fn le_collision_mesh() -> Vec<u8> {
    extra::le_collision_mesh()
}

#[test]
fn compressed_mesh_chunk_and_big_triangles_with_materials() {
    let v = inspect(&extra::compressed_mesh_mesh(), WHAT_COLLISION).unwrap();
    let o = object_of(&v, 1);
    assert_eq!(o["unsupported"], serde_json::json!([]));
    assert_eq!(o["triangle_count"], 2);
    assert_eq!(o["shape_tree"]["type"], "bhkMoppBvTreeShape");
    let cms = &o["shape_tree"]["children"][0];
    assert_eq!(cms["type"], "bhkCompressedMeshShape");
    assert_eq!(cms["children"][0]["type"], "bhkCompressedMeshShapeData");
    // big tri (0..1 m on x/y) and chunk tri (offset 1 m in z), both x units.
    let u = extra::U;
    assert_eq!(f32s(&o["aabb"]["min"]), [0.0, 0.0, 0.0]);
    assert_eq!(f32s(&o["aabb"]["max"]), [u, u, u]);
    let mats: Vec<u64> = o["materials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["material"].as_u64().unwrap())
        .collect();
    assert_eq!(mats, [0x1111, 0x2222]);
}

#[test]
fn le_strips_packed_and_multi_sphere_shapes() {
    let v = inspect(&le_collision_mesh(), WHAT_COLLISION).unwrap();
    assert_eq!(object_of(&v, 3)["unsupported"], serde_json::json!([]));
    assert_eq!(object_of(&v, 6)["unsupported"], serde_json::json!([]));

    // bhkNiTriStripsShape: the strip 0 1 2 3 unpacks to 2 triangles, kept in
    // NIF units (measured on real meshes: not scaled from metres), all with
    // the shape material.
    let a = object_of(&v, 3);
    assert_eq!(a["triangle_count"], 2);
    assert_eq!(a["shape_tree"]["type"], "bhkNiTriStripsShape");
    assert_eq!(a["shape_tree"]["triangle_count"], 2);
    assert_eq!(f32s(&a["aabb"]["max"]), [1.0, 1.0, 0.0]);
    assert_eq!(a["materials"][0]["material"], 0xAAAA);
    assert_eq!(a["materials"][0]["triangles"], 2);

    // Packed strips: per-triangle materials come from the sub shapes; the
    // multi sphere adds its own material. Both under one list shape.
    let b = object_of(&v, 6);
    let tree = &b["shape_tree"];
    assert_eq!(tree["type"], "bhkListShape");
    assert_eq!(tree["material"], 7);
    assert_eq!(tree["children"][0]["type"], "bhkPackedNiTriStripsShape");
    assert_eq!(tree["children"][0]["triangle_count"], 2);
    assert_eq!(
        tree["children"][0]["children"][0]["type"],
        "hkPackedNiTriStripsData"
    );
    assert_eq!(tree["children"][1]["type"], "bhkMultiSphereShape");
    let mats = b["materials"].as_array().unwrap();
    let count = |id: u64| {
        mats.iter()
            .find(|m| m["material"] == id)
            .map(|m| m["triangles"].as_u64().unwrap())
    };
    assert_eq!(count(100), Some(1));
    assert_eq!(count(200), Some(1));
    let spheres = count(0xBB).expect("multi sphere material");
    assert!(spheres > 20, "two tessellated spheres: {spheres}");
    assert_eq!(
        b["triangle_count"].as_u64().unwrap(),
        2 + spheres,
        "packed 2 + spheres"
    );
    // The second triangle sits at z = 1 m.
    assert!((f32s(&b["aabb"]["max"])[2] - U).abs() < 1e-2);
}

/// Triangle cap: four objects, each a list of 4,095 references to one sphere
/// (the per-object visit budget), must stop at the per-file cap with a note,
/// not allocate without bound.
#[test]
fn collision_triangle_cap_is_enforced_and_reported() {
    let mut blocks = vec![extra::node_x(
        "NiNode",
        0,
        [0.0; 3],
        IDENT_ROT,
        1.0,
        &[],
        &[],
        -1,
        None,
    )];
    blocks.push(extra::sphere_shape(1, 1.0)); // 1
    blocks.push(extra::list_shape(&vec![1; 4095], 0)); // 2
    for _ in 0..4 {
        let rb = blocks.len() as i32 + 1;
        blocks.push(extra::collision_object("bhkCollisionObject", 0, rb));
        blocks.push(extra::rigid_body("bhkRigidBody", 2, 1, [0.0; 3], &[]));
    }
    let nif = build(100, &["Root"], &blocks);
    let v = inspect(&nif, WHAT_COLLISION).unwrap();
    let total = v["collision"]["triangle_count"].as_u64().unwrap();
    assert_eq!(total, 1 << 20, "capped at exactly the per-file limit");
    let notes: Vec<String> = v["collision"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|o| o["unsupported"].as_array().unwrap().clone())
        .map(|s| s.as_str().unwrap().to_string())
        .collect();
    assert!(
        notes.iter().any(|n| n.contains("triangle cap")),
        "{notes:?}"
    );
}

// Real-mesh sweep and investigations: tests/real_meshes.rs (#[ignore]d).
