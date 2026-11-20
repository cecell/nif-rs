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
    assert_eq!(sk["placement"], "identity_no_bind_offset");
    assert!(b["skipped"].as_array().unwrap().is_empty());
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

// ------------------------------------------------------------- real meshes

/// Sweep ~500 loose meshes under `$SKYRIM_DATA_PATH/meshes`, every section.
/// `cargo test -p nif-ffi --release -- --ignored real_meshes --nocapture`
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_meshes_inspect_without_error() {
    use std::collections::BTreeMap;
    let Ok(data) = std::env::var("SKYRIM_DATA_PATH") else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let root = std::path::Path::new(&data).join("meshes");
    let mut files = Vec::new();
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("nif")) {
                files.push(p);
            }
        }
    }
    files.sort();
    let step = (files.len() / 500).max(1);
    let mut per_engine: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    for p in files.iter().step_by(step).take(500) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        checked += 1;
        match inspect(&bytes, ALL) {
            Ok(v) => {
                *per_engine
                    .entry(v["header"]["engine"].as_str().unwrap().to_string())
                    .or_default() += 1;
            }
            Err(e) if e.code == code::UNSUPPORTED_FORMAT => {
                assert!(!e.message.is_empty());
                *per_engine.entry("unsupported".into()).or_default() += 1;
            }
            Err(e) => failures.push(format!("{}: code {} {}", p.display(), e.code, e.message)),
        }
    }
    eprintln!(
        "checked {checked} of {} meshes: {per_engine:?}",
        files.len()
    );
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
