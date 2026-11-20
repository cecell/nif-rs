//! `nif_replace_strings`: synthetic-NIF unit tests, byte-identity round trips,
//! refusal cases and the C ABI. Real-mesh sweeps are in `real_meshes.rs`.

mod common;

use std::collections::BTreeMap;
use std::ffi::CString;

use common::{Blk, IDENT_ROT, build, extra, node, texture_set, texture_set_raw};
use nif_ffi::inspect::{WHAT_STRINGS, code, inspect};
use nif_ffi::replace::{Replaced, replace_strings, replace_strings_with};
use nif_ffi::{nif_free, nif_replace_strings};
use serde_json::{Value, json};

fn u(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// BSEffectShaderProperty with the SSE layout; `sane == false` makes the
/// decoder fall back to the heuristic source-texture scan.
fn effect_shader(name: i32, src: &str, sane: bool) -> Blk {
    effect_shader_x(name, src, sane, false)
}

fn effect_shader_x(name: i32, src: &str, sane: bool, junk: bool) -> Blk {
    effect_shader_g(name, src, sane, junk, "")
}

/// `junk`: four 0x20 bytes where the source texture's length belongs, so the
/// structural decode fails and the string is only found by the heuristic scan.
/// `grey`: the Greyscale Texture, the body's last field per nif.xml.
fn effect_shader_g(name: i32, src: &str, sane: bool, junk: bool, grey: &str) -> Blk {
    let mut b = Vec::new();
    b.extend_from_slice(&name.to_le_bytes());
    u(&mut b, 0);
    b.extend_from_slice(&(-1i32).to_le_bytes());
    u(&mut b, 0x80);
    u(&mut b, 0);
    for f in [0.0f32, 0.0, 1.0, 1.0] {
        b.extend_from_slice(&f.to_le_bytes());
    }
    if junk {
        b.extend_from_slice(&[0x20; 4]);
    }
    u(&mut b, src.len() as u32);
    b.extend_from_slice(src.as_bytes());
    b.extend_from_slice(&[0; 4]);
    for f in [0.0f32, 0.0, 1.0, 1.0] {
        b.extend_from_slice(&f.to_le_bytes());
    }
    for f in [1.0f32, 1.0, 1.0, 1.0] {
        b.extend_from_slice(&f.to_le_bytes());
    }
    b.extend_from_slice(&(if sane { 2.0f32 } else { 1000.0 }).to_le_bytes());
    b.extend_from_slice(&100.0f32.to_le_bytes()); // soft falloff depth
    u(&mut b, grey.len() as u32);
    b.extend_from_slice(grey.as_bytes());
    Blk {
        ty: "BSEffectShaderProperty",
        body: b,
    }
}

fn strings_extra(vals: &[&str]) -> Blk {
    let mut t = Vec::new();
    u(&mut t, vals.len() as u32);
    for v in vals {
        u(&mut t, v.len() as u32);
        t.extend_from_slice(v.as_bytes());
    }
    extra::named("NiStringsExtraData", 0, &t)
}

const FACE: &str = "textures\\actors\\character\\facegendata\\facetint\\plugin.esp\\00012345.dds";

/// strings: 0 Root, 1 Notes, 2 TextKeyish
fn mesh(bs: u32) -> Vec<u8> {
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        texture_set(&["textures\\a.dds", FACE, "", "textures\\c_n.dds"]),
        effect_shader(1, "textures\\fx\\Glow.dds", true),
        strings_extra(&["one", "Two Words"]),
    ];
    build(bs, &["Root", "Notes", "TextKeyish"], &blocks)
}

fn rep(buf: &[u8], map: Value) -> Result<Replaced, nif_ffi::inspect::InspectError> {
    replace_strings(buf, &map.to_string())
}

fn strings_of(buf: &[u8]) -> Value {
    inspect(buf, WHAT_STRINGS).unwrap()["strings"].clone()
}

fn block_value(buf: &[u8], block: u64, field: &str) -> Option<String> {
    strings_of(buf)["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["block"] == block && e["field"] == field)
        .map(|e| e["value"].as_str().unwrap().to_string())
}

fn sizes(buf: &[u8]) -> Vec<u32> {
    nif_header::NifFile::from_bytes(buf, "")
        .unwrap()
        .block_sizes
}

#[test]
fn header_string_shorter_longer_same_length() {
    for bs in [100, 83] {
        let nif = mesh(bs);
        let r = rep(
            &nif,
            json!({ "Root": "R", "Notes": "A much longer notes string", "TextKeyish": "TEXTKEYISH" }),
        )
        .unwrap();
        assert_eq!(r.report["replaced_count"], 3);
        let h = strings_of(&r.bytes)["header"].clone();
        let vals: Vec<&str> = h
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["value"].as_str().unwrap())
            .collect();
        assert_eq!(vals, ["R", "A much longer notes string", "TEXTKEYISH"]);
        // length delta: -3 + 21 + 0; block sizes untouched (header-only change)
        let longer = "A much longer notes string".len() as i64 - "Notes".len() as i64;
        assert_eq!(r.bytes.len() as i64, nif.len() as i64 - 3 + longer);
        assert_eq!(sizes(&r.bytes), sizes(&nif));
        // max string length field = longest string
        let loc = nif_header::edit::locate(&r.bytes).unwrap();
        assert_eq!(
            loc.max_len_field as usize,
            "A much longer notes string".len()
        );
        // the node block still names string 0 -- via the table
        assert_eq!(block_value(&r.bytes, 0, "name").as_deref(), Some("R"));
    }
}

#[test]
fn sized_string_inside_texture_set_changes_block_size() {
    let nif = mesh(100);
    let r = rep(
        &nif,
        json!({ "textures\\a.dds": "textures\\a_longer_name.dds" }),
    )
    .unwrap();
    assert_eq!(r.report["replaced_count"], 1);
    assert_eq!(
        r.report["replacements"][0]["location"],
        json!({ "kind": "block", "block": 1, "block_type": "BSShaderTextureSet", "field": "textures[0]" })
    );
    let delta = "textures\\a_longer_name.dds".len() as i64 - "textures\\a.dds".len() as i64;
    assert_eq!(r.bytes.len() as i64, nif.len() as i64 + delta);
    let (s0, s1) = (sizes(&nif), sizes(&r.bytes));
    assert_eq!(s1[1] as i64, s0[1] as i64 + delta);
    for b in [0, 2, 3] {
        assert_eq!(s0[b], s1[b]);
    }
    assert_eq!(
        block_value(&r.bytes, 1, "textures[0]").as_deref(),
        Some("textures\\a_longer_name.dds")
    );
}

#[test]
fn multiple_replacements_across_blocks() {
    let nif = mesh(100);
    let r = rep(
        &nif,
        json!({
            "Root": "Rooty",
            "textures\\a.dds": "t\\a.dds",
            FACE: "textures\\actors\\character\\facegendata\\facetint\\plugin.esp\\fe000800.dds",
            "textures\\fx\\glow.dds": "textures\\fx\\glow_new_name.dds",
            "two words": "Second",
        }),
    )
    .unwrap();
    assert_eq!(r.report["replaced_count"], 5);
    assert_eq!(r.report["refused"], json!([]));
    let b = &r.bytes;
    assert!(
        block_value(b, 1, "textures[1]")
            .unwrap()
            .ends_with("fe000800.dds")
    );
    assert_eq!(
        block_value(b, 2, "source_texture").as_deref(),
        Some("textures\\fx\\glow_new_name.dds")
    );
    assert_eq!(block_value(b, 3, "strings[1]").as_deref(), Some("Second"));
    assert_eq!(block_value(b, 3, "strings[0]").as_deref(), Some("one"));
    assert_eq!(block_value(b, 0, "name").as_deref(), Some("Rooty"));
}

#[test]
fn match_is_case_insensitive_and_keeps_new_case() {
    let nif = mesh(100);
    let r = rep(&nif, json!({ "TEXTURES\\A.DDS": "Textures\\New_Case.dds" })).unwrap();
    assert_eq!(r.report["replaced_count"], 1);
    assert_eq!(
        block_value(&r.bytes, 1, "textures[0]").as_deref(),
        Some("Textures\\New_Case.dds")
    );
    // whole-string only: a substring key matches nothing
    let r = rep(&nif, json!({ "a.dds": "x.dds", "textures": "x" })).unwrap();
    assert_eq!(r.report["replaced_count"], 0);
    assert_eq!(r.bytes, nif);
}

#[test]
fn noop_maps_return_identical_bytes() {
    let nif = mesh(100);
    for map in [
        json!({}),
        json!({ "nothing like this": "x" }),
        // matches, but the replacement is byte-identical
        json!({ "ROOT": "Root" }),
    ] {
        let r = rep(&nif, map).unwrap();
        assert_eq!(r.report["replaced_count"], 0);
        assert_eq!(r.bytes, nif);
    }
}

#[test]
fn trailing_nuls_and_encodings_survive() {
    // slot 0: trailing NUL; slot 1: Windows-1252 (not UTF-8); slot 2: UTF-8 non-ASCII
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        texture_set_raw(&[b"a.dds\0", b"caf\xE9.dds", "d\u{e9}j\u{e0}.dds".as_bytes()]),
    ];
    let nif = build(100, &["Root"], &blocks);
    let r = rep(
        &nif,
        json!({ "a.dds": "bb.dds", "caf\u{e9}.dds": "caf\u{e9}\u{e9}.dds", "d\u{e9}j\u{e0}.dds": "d\u{e9}j\u{e0}2.dds" }),
    )
    .unwrap();
    assert_eq!(r.report["replaced_count"], 3);
    let loc = nif_header::edit::locate(&r.bytes).unwrap();
    assert_eq!(loc.inline[0].raw, b"bb.dds\0");
    assert_eq!(loc.inline[1].raw, b"caf\xE9\xE9.dds");
    assert_eq!(loc.inline[2].raw, "d\u{e9}j\u{e0}2.dds".as_bytes());
    // and back
    let back = rep(
        &r.bytes,
        json!({ "bb.dds": "a.dds", "caf\u{e9}\u{e9}.dds": "caf\u{e9}.dds", "d\u{e9}j\u{e0}2.dds": "d\u{e9}j\u{e0}.dds" }),
    )
    .unwrap();
    assert_eq!(back.bytes, nif);
}

#[test]
fn heuristic_effect_texture_is_matched_but_refused() {
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        effect_shader_x(0, "textures\\fx\\odd.dds", false, true),
        texture_set(&["textures\\fx\\odd.dds"]),
    ];
    let nif = build(100, &["Root"], &blocks);
    let before = strings_of(&nif);
    assert!(
        before["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["block"] == 1 && e["field"] == "source_texture"),
        "the decoder lists the heuristic string"
    );
    let r = rep(
        &nif,
        json!({ "textures\\fx\\odd.dds": "textures\\fx\\new.dds" }),
    )
    .unwrap();
    assert_eq!(r.report["replaced_count"], 1, "only the texture-set slot");
    let refused = r.report["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["location"]["field"], "source_texture");
    assert!(
        refused[0]["reason"]
            .as_str()
            .unwrap()
            .contains("cannot be rewritten safely")
    );
    assert_eq!(r.report["skipped_blocks"][0]["block"], 1);
    // the effect shader bytes are untouched
    let loc = nif_header::edit::locate(&r.bytes).unwrap();
    assert!(loc.inline.iter().all(|s| s.block != 1));
}

#[test]
fn refusals() {
    let nif = mesh(100);
    // not representable in Windows-1252
    let e = rep(&nif, json!({ "Root": "\u{65e5}\u{672c}" })).unwrap_err();
    assert_eq!(e.code, code::NOT_REPRESENTABLE, "{}", e.message);
    // bad maps
    for m in [
        "not json",
        "[1,2]",
        r#"{"a": 1}"#,
        r#"{"": "x"}"#,
        r#"{"a": "x\u0000y"}"#,
        r#"{"Abc": "x", "aBC": "y"}"#,
    ] {
        let e = replace_strings(&nif, m).unwrap_err();
        assert_eq!(e.code, code::INVALID_MAP, "{m}: {}", e.message);
    }
    // 1252 bytes that read back as different (UTF-8) text: refused after the
    // read-back check, never written
    let e = rep(&nif, json!({ "Root": "\u{c3}\u{a9}" })).unwrap_err();
    assert_eq!(e.code, code::REFUSED, "{}", e.message);
    assert!(e.message.contains("does not read back"), "{}", e.message);
    // damaged / unsupported input
    assert_eq!(
        replace_strings(&nif[..40], "{}").unwrap_err().code,
        code::PARSE
    );
    assert_eq!(
        replace_strings(&[], "{}").unwrap_err().code,
        code::INVALID_ARG
    );
    let mut fo = nif.clone();
    let at = fo
        .windows(4)
        .position(|w| w == 0x1402_0007u32.to_le_bytes())
        .unwrap();
    fo[at..at + 4].copy_from_slice(&0x1403_0001u32.to_le_bytes());
    assert_eq!(
        replace_strings(&fo, r#"{"Root":"x"}"#).unwrap_err().code,
        code::UNSUPPORTED_FORMAT
    );
}

#[test]
fn the_read_back_checks_fire_on_damaged_output() {
    let nif = mesh(100);
    let map = json!({ "Root": "Rooty", "textures\\a.dds": "textures\\longer.dds" }).to_string();
    assert!(replace_strings_with(&nif, &map, &|_| {}).is_ok());
    // (name, damage) -- each must be refused
    type Damage = Box<dyn Fn(&mut Vec<u8>)>;
    let cases: Vec<(&str, Damage)> = vec![
        (
            "flip a byte in the last block",
            Box::new(|b| {
                let n = b.len();
                b[n - 1] ^= 0xFF;
            }),
        ),
        ("truncate", Box::new(|b| b.truncate(b.len() - 3))),
        ("corrupt the magic", Box::new(|b| b[0] = b'X')),
        ("extend", Box::new(|b| b.extend_from_slice(&[1, 2, 3]))),
        (
            "corrupt a block size",
            Box::new(|b| {
                let loc = nif_header::edit::locate(b).unwrap();
                b[loc.block_sizes_off] ^= 1;
            }),
        ),
    ];
    for (name, damage) in cases {
        let e = replace_strings_with(&nif, &map, &*damage).unwrap_err();
        assert_eq!(e.code, code::REFUSED, "{name}: {}", e.message);
    }
}

// --------------------------------------------- review fixes (Opus, Batch C)

fn sizes_and_fields(r: &Replaced) -> Vec<(u64, String)> {
    r.report["replacements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                x["location"]["block"].as_u64().unwrap_or(u64::MAX),
                x["location"]["field"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

#[test]
fn effect_shader_greyscale_texture_is_listed_and_replaced() {
    for bs in [100, 83] {
        let grey = "textures\\fx\\GreyPalette.dds";
        let blocks = vec![
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
            effect_shader_g(0, "textures\\fx\\glow.dds", true, false, grey),
        ];
        let nif = build(bs, &["Root"], &blocks);
        assert_eq!(
            block_value(&nif, 1, "greyscale_texture").as_deref(),
            Some(grey),
            "STRINGS lists the greyscale texture"
        );
        let new = "textures\\fx\\a\\much\\longer\\greyscale_palette.dds";
        let r = rep(&nif, json!({ "textures\\fx\\greypalette.dds": new })).unwrap();
        assert_eq!(sizes_and_fields(&r), vec![(1, "greyscale_texture".into())]);
        assert_eq!(
            block_value(&r.bytes, 1, "greyscale_texture").as_deref(),
            Some(new)
        );
        assert_eq!(
            sizes(&r.bytes)[1],
            sizes(&nif)[1] + (new.len() - grey.len()) as u32
        );
        let back = rep(&r.bytes, json!({ new: grey })).unwrap();
        assert_eq!(back.bytes, nif);
    }
}

#[test]
fn effect_shader_that_does_not_walk_to_its_end_is_refused_not_guessed() {
    // The pre-review synthetic layout: no Soft Falloff Depth / Greyscale
    // Texture. The source texture decodes, but the block does not end where
    // nif.xml says, so its offsets are not trusted.
    let mut blk = effect_shader(0, "textures\\fx\\glow.dds", true);
    blk.body.truncate(blk.body.len() - 8);
    let blocks = vec![node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]), blk];
    let nif = build(100, &["Root"], &blocks);
    let r = rep(
        &nif,
        json!({ "textures\\fx\\glow.dds": "textures\\fx\\x.dds" }),
    )
    .unwrap();
    assert_eq!(r.report["replaced_count"], 0);
    assert_eq!(r.bytes, nif);
    assert_eq!(
        r.report["refused"][0]["location"]["field"],
        "source_texture"
    );
    assert_eq!(r.report["skipped_blocks"][0]["block"], 1);
    assert_eq!(
        r.report["skipped_blocks"][0]["block_type"],
        "BSEffectShaderProperty"
    );
}

fn av_palette(objs: &[(&str, i32)]) -> Blk {
    let mut b = Vec::new();
    b.extend_from_slice(&0i32.to_le_bytes()); // scene
    u(&mut b, objs.len() as u32);
    for (name, ptr) in objs {
        u(&mut b, name.len() as u32);
        b.extend_from_slice(name.as_bytes());
        b.extend_from_slice(&ptr.to_le_bytes());
    }
    Blk {
        ty: "NiDefaultAVObjectPalette",
        body: b,
    }
}

#[test]
fn av_object_palette_names_follow_the_node_name() {
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
        node(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        av_palette(&[("Root", 0), ("DoorLeft", 1)]),
    ];
    let nif = build(100, &["Root", "DoorLeft"], &blocks);
    assert_eq!(
        block_value(&nif, 2, "objects[1].name").as_deref(),
        Some("DoorLeft")
    );
    let r = rep(&nif, json!({ "doorleft": "GateLeftWing" })).unwrap();
    let mut got = sizes_and_fields(&r);
    got.sort();
    assert_eq!(
        got,
        vec![(2, "objects[1].name".into()), (u64::MAX, String::new())],
        "the header entry and the palette copy"
    );
    assert_eq!(
        block_value(&r.bytes, 1, "name").as_deref(),
        Some("GateLeftWing")
    );
    assert_eq!(
        block_value(&r.bytes, 2, "objects[1].name").as_deref(),
        Some("GateLeftWing")
    );
    let back = rep(&r.bytes, json!({ "GateLeftWing": "DoorLeft" })).unwrap();
    assert_eq!(back.bytes, nif);
}

#[test]
fn sky_shader_source_texture_is_replaced() {
    let mut b = Vec::new();
    b.extend_from_slice(&0i32.to_le_bytes()); // name
    u(&mut b, 0); // extra data
    b.extend_from_slice(&(-1i32).to_le_bytes()); // controller
    u(&mut b, 0);
    u(&mut b, 0);
    for f in [0.0f32, 0.0, 1.0, 1.0] {
        b.extend_from_slice(&f.to_le_bytes());
    }
    let src = "textures\\sky\\cloudsfog.dds";
    u(&mut b, src.len() as u32);
    b.extend_from_slice(src.as_bytes());
    u(&mut b, 3); // sky object type
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        Blk {
            ty: "BSSkyShaderProperty",
            body: b,
        },
    ];
    let nif = build(100, &["Root"], &blocks);
    let new = "textures\\sky\\renamed\\cloudsfog.dds";
    let r = rep(&nif, json!({ src: new })).unwrap();
    assert_eq!(sizes_and_fields(&r), vec![(1, "source_texture".into())]);
    assert_eq!(
        block_value(&r.bytes, 1, "source_texture").as_deref(),
        Some(new)
    );
}

#[test]
fn string_palette_is_reported_as_skipped() {
    let pal = b"Root\0Other\0";
    let mut b = Vec::new();
    u(&mut b, pal.len() as u32);
    b.extend_from_slice(pal);
    u(&mut b, pal.len() as u32);
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        Blk {
            ty: "NiStringPalette",
            body: b,
        },
    ];
    let nif = build(100, &["Root"], &blocks);
    let r = rep(&nif, json!({ "Root": "Base" })).unwrap();
    assert_eq!(
        r.report["skipped_blocks"][0]["block_type"],
        "NiStringPalette"
    );
}

#[test]
fn an_unrelated_byte_or_the_max_length_field_damaged_is_refused() {
    let nif = mesh(100);
    let map = json!({ "Root": "Rooty", "textures\\a.dds": "textures\\longer.dds" }).to_string();
    // A byte of block 0's translation: no string, size or count covers it, so
    // only the outside-the-changes byte comparison can see it.
    let e = replace_strings_with(&nif, &map, &|b| {
        let loc = nif_header::edit::locate(b).unwrap();
        // name, extra count, controller, flags (16 bytes), then translation.x's high byte
        let at = loc.block_ranges[0].start + 16 + 3;
        b[at] ^= 0x40;
    })
    .unwrap_err();
    assert_eq!(e.code, code::REFUSED);
    assert!(e.message.contains("bytes outside"), "{}", e.message);
    // The maximum-string-length field raised by one.
    let e = replace_strings_with(&nif, &map, &|b| {
        let loc = nif_header::edit::locate(b).unwrap();
        b[loc.max_len_off] = b[loc.max_len_off].wrapping_add(1);
    })
    .unwrap_err();
    assert_eq!(e.code, code::REFUSED);
    assert!(e.message.contains("maximum string length"), "{}", e.message);
}

#[test]
fn max_length_field_never_ends_below_the_longest_string() {
    // Input declares a max length (3) below its longest string (10).
    let mut nif = build(
        100,
        &["Root", "LongString"],
        &[node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[])],
    );
    let loc = nif_header::edit::locate(&nif).unwrap();
    nif[loc.max_len_off..loc.max_len_off + 4].copy_from_slice(&3u32.to_le_bytes());
    let r = rep(&nif, json!({ "Root": "RootNode" })).unwrap();
    let after = nif_header::edit::locate(&r.bytes).unwrap();
    assert_eq!(after.max_len_field, 10);
}

#[test]
fn many_matches_of_a_huge_replacement_are_refused_before_allocating() {
    let names: Vec<String> = (0..80).map(|_| "dup".to_string()).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let nif = build(100, &refs, &[node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[])]);
    let huge = "x".repeat(15 << 20); // 80 x 15 MiB > 1 GiB
    let e = rep(&nif, json!({ "dup": huge })).unwrap_err();
    assert_eq!(e.code, code::REFUSED);
    assert!(
        e.message.contains("replacements would exceed"),
        "{}",
        e.message
    );
}

#[test]
fn locate_refuses_formats_its_walk_was_not_written_for() {
    for bs in [34u32, 130, 155] {
        let nif = build(bs, &["Root"], &[node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[])]);
        assert!(nif_header::edit::locate(&nif).is_err(), "bs {bs}");
    }
    assert!(nif_header::edit::locate(&mesh(83)).is_ok());
}

// ------------------------------------------------------------ round trips

fn corpus() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("mesh-se", mesh(100)),
        ("mesh-le", mesh(83)),
        ("standard-se", common::standard_mesh(100)),
        ("standard-le", common::standard_mesh(83)),
        ("weighted-skin", common::weighted_skin_mesh()),
        ("le-weighted-skin", common::le_weighted_skin_mesh()),
        ("extra-collision-se", extra::extra_collision_mesh(100)),
        ("extra-collision-le", extra::extra_collision_mesh(83)),
        ("more-extra-se", extra::more_extra_mesh(100)),
        ("le-collision", extra::le_collision_mesh()),
        ("compressed-mesh", extra::compressed_mesh_mesh()),
    ]
}

/// Every distinct string of the file -> a longer / different one, and the inverse.
fn rename_maps(buf: &[u8], variant: usize) -> (Value, Value) {
    let s = strings_of(buf);
    let mut vals: Vec<String> = Vec::new();
    for e in s["header"]
        .as_array()
        .unwrap()
        .iter()
        .chain(s["blocks"].as_array().unwrap())
    {
        let v = e["value"].as_str().unwrap();
        if !v.is_empty() {
            vals.push(v.to_string());
        }
    }
    // drop any string whose ASCII-folded form is shared with a different case
    // (those cannot be restored by a case-insensitive inverse)
    let mut by_fold: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for v in &vals {
        let g = by_fold.entry(v.to_ascii_lowercase()).or_default();
        if !g.contains(v) {
            g.push(v.clone());
        }
    }
    let mut fwd = serde_json::Map::new();
    let mut inv = serde_json::Map::new();
    let mut used = std::collections::BTreeSet::new();
    for (i, (fold, group)) in by_fold.iter().enumerate() {
        if group.len() != 1 {
            continue;
        }
        let old = &group[0];
        let new = match (i + variant) % 3 {
            0 => format!("NEW_{old}_longer"),
            1 => old.chars().rev().collect::<String>() + "~", // same-ish length
            _ => old.chars().take(1).collect::<String>(),     // much shorter
        };
        // keep the map injective on folded values
        let nf = new.to_ascii_lowercase();
        if by_fold.contains_key(&nf) || used.contains(&nf) {
            continue;
        }
        used.insert(nf);
        let _ = fold;
        fwd.insert(old.clone(), json!(new));
        inv.insert(new, json!(old));
    }
    (Value::Object(fwd), Value::Object(inv))
}

#[test]
fn replace_then_inverse_returns_the_original_bytes() {
    let mut total = 0usize;
    for (name, nif) in corpus() {
        for variant in 0..3 {
            let (fwd, inv) = rename_maps(&nif, variant);
            let r = rep(&nif, fwd).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            total += r.report["replaced_count"].as_u64().unwrap() as usize;
            let back = rep(&r.bytes, inv).unwrap_or_else(|e| panic!("{name} inverse: {e:?}"));
            assert!(
                back.bytes == nif,
                "{name} variant {variant}: round trip differs"
            );
        }
    }
    assert!(total > 50, "only {total} replacements exercised");
}

// ----------------------------------------------------------------- C ABI

type Out = (i32, Option<Vec<u8>>, Option<String>, Option<String>);

fn call(buf: &[u8], map: &str) -> Out {
    let map = CString::new(map).unwrap();
    let mut ob: *mut u8 = std::ptr::dangling_mut(); // sentinel: must be reset
    let mut ol: usize = 99;
    let mut oj: *mut std::os::raw::c_char = std::ptr::dangling_mut();
    let mut er: *mut std::os::raw::c_char = std::ptr::dangling_mut();
    let rc = unsafe {
        nif_replace_strings(
            buf.as_ptr(),
            buf.len(),
            map.as_ptr(),
            &mut ob,
            &mut ol,
            &mut oj,
            &mut er,
        )
    };
    let take = |p: *mut std::os::raw::c_char| -> Option<String> {
        if p.is_null() {
            return None;
        }
        let s = unsafe { std::ffi::CStr::from_ptr(p) }
            .to_str()
            .unwrap()
            .to_string();
        unsafe { nif_free(p as *mut _) };
        Some(s)
    };
    let bytes = if ob.is_null() {
        None
    } else {
        let v = unsafe { std::slice::from_raw_parts(ob, ol) }.to_vec();
        unsafe { nif_free(ob as *mut _) };
        Some(v)
    };
    (rc, bytes, take(oj), take(er))
}

#[test]
fn c_abi_success_failure_and_null_arguments() {
    let nif = mesh(100);
    let (rc, bytes, report, err) = call(&nif, r#"{"Root": "Renamed"}"#);
    assert_eq!(rc, 0);
    assert!(err.is_none());
    let rep_json: Value = serde_json::from_str(&report.unwrap()).unwrap();
    assert_eq!(rep_json["replaced_count"], 1);
    assert_eq!(bytes.unwrap().len(), nif.len() + 3);

    let (rc, bytes, report, err) = call(&nif, r#"{"Root": "日"}"#);
    assert_eq!(rc, code::NOT_REPRESENTABLE);
    assert!(bytes.is_none() && report.is_none() && err.is_some());

    // NULLs: out params reset, error set, no crash
    let map = CString::new("{}").unwrap();
    let mut ob: *mut u8 = std::ptr::dangling_mut();
    let mut ol = 5usize;
    let mut er: *mut std::os::raw::c_char = std::ptr::null_mut();
    unsafe {
        assert_eq!(
            nif_replace_strings(
                std::ptr::null(),
                0,
                map.as_ptr(),
                &mut ob,
                &mut ol,
                std::ptr::null_mut(),
                &mut er
            ),
            code::INVALID_ARG
        );
        assert!(ob.is_null() && ol == 0 && !er.is_null());
        nif_free(er as *mut _);
        assert_eq!(
            nif_replace_strings(
                nif.as_ptr(),
                nif.len(),
                std::ptr::null(),
                &mut ob,
                &mut ol,
                std::ptr::null_mut(),
                std::ptr::null_mut()
            ),
            code::INVALID_ARG
        );
        assert_eq!(
            nif_replace_strings(
                nif.as_ptr(),
                nif.len(),
                map.as_ptr(),
                std::ptr::null_mut(),
                &mut ol,
                std::ptr::null_mut(),
                std::ptr::null_mut()
            ),
            code::INVALID_ARG
        );
        // report and err may be NULL on success
        assert_eq!(
            nif_replace_strings(
                nif.as_ptr(),
                nif.len(),
                map.as_ptr(),
                &mut ob,
                &mut ol,
                std::ptr::null_mut(),
                std::ptr::null_mut()
            ),
            0
        );
        nif_free(ob as *mut _);
    }
}

#[test]
fn threads_do_not_interfere() {
    let nif = std::sync::Arc::new(mesh(100));
    let hs: Vec<_> = (0..8)
        .map(|t| {
            let n = nif.clone();
            std::thread::spawn(move || {
                for _ in 0..30 {
                    let m = format!(r#"{{"Root": "Thread{t}"}}"#);
                    let (rc, bytes, _, _) = call(&n, &m);
                    assert_eq!(rc, 0);
                    let loc = nif_header::edit::locate(&bytes.unwrap()).unwrap();
                    assert_eq!(loc.header_strings[0].text, format!("Thread{t}"));
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
}

// ------------------------------------------------------------ README schema

fn report_keys(v: &Value, out: &mut std::collections::BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                out.insert(k.clone());
                report_keys(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| report_keys(x, out)),
        _ => {}
    }
}

fn readme_report_keys(readme: &str) -> std::collections::BTreeSet<String> {
    let start = readme
        .find("### `replace_report`")
        .expect("README has no replace_report section");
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

fn report_fixture_keys() -> std::collections::BTreeSet<String> {
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        effect_shader_x(0, "textures\\fx\\odd.dds", false, true),
        texture_set(&["textures\\fx\\odd.dds"]),
    ];
    let nif = build(100, &["Root"], &blocks);
    let r = rep(
        &nif,
        json!({ "Root": "R2", "textures\\fx\\odd.dds": "textures\\fx\\new.dds" }),
    )
    .unwrap();
    let mut keys = std::collections::BTreeSet::new();
    report_keys(&r.report, &mut keys);
    keys
}

#[test]
fn readme_replace_report_schema_matches_output() {
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    assert_eq!(readme_report_keys(&readme), report_fixture_keys());
}

#[test]
fn readme_replace_report_check_fires_on_a_missing_key() {
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    let mutated = readme.replacen("\"output_len\":", "\"output_length\":", 1);
    assert_ne!(mutated, readme);
    assert_ne!(readme_report_keys(&mutated), report_fixture_keys());
}
