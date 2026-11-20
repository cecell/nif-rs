//! Unit tests for each `nif_inspect` section on synthetic NIFs, the FFI
//! surface, and (ignored) a sweep of real loose meshes.

mod common;

use common::*;
use nif_ffi::inspect::{
    WHAT_BOUNDS, WHAT_COLLISION, WHAT_EXTRA_DATA, WHAT_HEADER, WHAT_SKIN, WHAT_STRINGS,
    WHAT_TEXTURES, code, inspect,
};
use serde_json::Value;

const ALL: u32 = WHAT_HEADER | WHAT_BOUNDS | WHAT_TEXTURES | WHAT_STRINGS | WHAT_SKIN;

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
    for k in ["header", "bounds", "textures", "strings", "skin"] {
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
    for bit in [WHAT_EXTRA_DATA, WHAT_COLLISION] {
        assert_eq!(
            inspect(&good, bit).unwrap_err().code,
            code::UNSUPPORTED_FLAGS
        );
    }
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
            (
                nif.as_ptr(),
                nif.len(),
                WHAT_COLLISION,
                code::UNSUPPORTED_FLAGS,
            ),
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
    for section in ["header", "bounds", "textures", "strings", "skin"] {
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
    ]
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

// Real-mesh sweep and investigations: tests/real_meshes.rs (#[ignore]d).
