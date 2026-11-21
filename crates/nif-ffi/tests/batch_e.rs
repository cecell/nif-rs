//! Batch E (nif-ffi 1.4.0): BSLODTriShape, the "never silent" shape guard, the
//! effect shader's greyscale texture in TEXTURES, and the corpus sweep.
//!
//! The synthetic tests always run. The sweep is `#[ignore]`d and needs
//! `SKYRIM_DATA_PATH` (vanilla BSAs are read-only; loose `meshes\` is read too).

mod common;

use common::*;
use nif_ffi::inspect::{
    HANDLED_SHAPE_TYPES, UNSUPPORTED_SHAPE_TYPES, WHAT_BOUNDS, WHAT_COLLISION, WHAT_EXTRA_DATA,
    WHAT_HEADER, WHAT_SKIN, WHAT_STRINGS, WHAT_TEXTURES, inspect,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const ALL: u32 = WHAT_HEADER
    | WHAT_BOUNDS
    | WHAT_TEXTURES
    | WHAT_STRINGS
    | WHAT_SKIN
    | WHAT_EXTRA_DATA
    | WHAT_COLLISION;

fn i(b: &mut Vec<u8>, v: i32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn f(b: &mut Vec<u8>, v: f32) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// `NiTriShape`-layout shape block of type `ty` (NiGeometry header: data ref,
/// skin, MaterialData, shader, alpha). `lod`: BSLODTriShape's three sizes.
fn old_shape(ty: &'static str, name: i32, data: i32, shader: i32, lod: bool) -> Blk {
    let mut b = Vec::new();
    i(&mut b, name);
    u(&mut b, 0);
    i(&mut b, -1);
    b.extend_from_slice(&[0, 0, 0, 0]); // flags + pad
    for c in [0.0f32, 0.0, 0.0] {
        f(&mut b, c);
    }
    for c in IDENT_ROT {
        f(&mut b, c);
    }
    f(&mut b, 1.0);
    i(&mut b, -1); // collision
    i(&mut b, data);
    i(&mut b, -1); // skin
    u(&mut b, 0); // num materials
    i(&mut b, -1); // active material
    b.push(0); // needs update
    i(&mut b, shader);
    i(&mut b, -1); // alpha
    if lod {
        for s in [3u32, 2, 1] {
            u(&mut b, s);
        }
    }
    Blk { ty, body: b }
}

/// `NiTriShapeData` (SSE stream 100) with positions and triangles only.
fn tri_shape_data(verts: &[[f32; 3]], tris: &[[u16; 3]]) -> Blk {
    let mut b = Vec::new();
    u(&mut b, 0); // group id
    b.extend_from_slice(&(verts.len() as u16).to_le_bytes());
    b.extend_from_slice(&[0, 0]); // keep / compress
    b.push(1); // has verts
    for v in verts {
        for &c in v {
            f(&mut b, c);
        }
    }
    b.extend_from_slice(&0u16.to_le_bytes()); // bs data flags
    u(&mut b, 0); // material crc
    b.push(0); // has normals
    b.extend_from_slice(&[0u8; 16]); // bounding sphere
    b.push(0); // has colors
    b.extend_from_slice(&0u16.to_le_bytes()); // consistency
    i(&mut b, -1); // additional data
    b.extend_from_slice(&(tris.len() as u16).to_le_bytes());
    u(&mut b, (tris.len() * 3) as u32);
    b.push(1); // has triangles
    for t in tris {
        for &x in t {
            b.extend_from_slice(&x.to_le_bytes());
        }
    }
    Blk {
        ty: "NiTriShapeData",
        body: b,
    }
}

/// BSEffectShaderProperty, SSE layout, ending in the greyscale texture.
fn effect_shader(src: &str, grey: &str) -> Blk {
    let mut b = Vec::new();
    i(&mut b, 0);
    u(&mut b, 0);
    i(&mut b, -1);
    u(&mut b, 0x80);
    u(&mut b, 0);
    for v in [0.0f32, 0.0, 1.0, 1.0] {
        f(&mut b, v);
    }
    u(&mut b, src.len() as u32);
    b.extend_from_slice(src.as_bytes());
    b.extend_from_slice(&[0; 4]);
    for v in [0.0f32, 0.0, 1.0, 1.0] {
        f(&mut b, v);
    }
    for v in [1.0f32, 1.0, 1.0, 1.0] {
        f(&mut b, v);
    }
    f(&mut b, 2.0);
    f(&mut b, 100.0);
    u(&mut b, grey.len() as u32);
    b.extend_from_slice(grey.as_bytes());
    Blk {
        ty: "BSEffectShaderProperty",
        body: b,
    }
}

#[test]
fn bslodtrishape_is_in_bounds_textures_strings_like_nitrishape() {
    // 0 root, 1 BSLODTriShape -> data 2, shader 3 (lighting) -> texset 4,
    // 5 NiTriShape -> data 6 (the control: same geometry, plain type).
    let verts = [[1.0, 2.0, 3.0], [-4.0, 5.0, 6.0], [7.0, -8.0, 9.0]];
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1, 5]),
        old_shape("BSLODTriShape", 1, 2, 3, true),
        tri_shape_data(&verts, &[[0, 1, 2]]),
        lighting_shader(1, 2, 4),
        texture_set(&["d.dds", "n.dds"]),
        old_shape("NiTriShape", 3, 6, -1, false),
        tri_shape_data(&verts, &[[0, 1, 2]]),
    ];
    let nif = build(100, &["Root", "Lod", "mat.bgsm", "Plain"], &blocks);
    let v = inspect(&nif, WHAT_BOUNDS | WHAT_TEXTURES).unwrap();
    let shapes = v["bounds"]["shapes"].as_array().unwrap();
    let lod = shapes.iter().find(|s| s["block"] == 1).expect("in BOUNDS");
    let plain = shapes.iter().find(|s| s["block"] == 5).unwrap();
    assert_eq!(lod["type"], "BSLODTriShape");
    assert_eq!(lod["vertex_count"], 3);
    assert_eq!(lod["aabb"], plain["aabb"], "same box as an NiTriShape");
    assert_eq!(lod["aabb"]["min"][0], -4.0);
    assert!(v["bounds"]["skipped"].as_array().unwrap().is_empty());
    let tex = v["textures"].as_array().unwrap();
    let t = tex
        .iter()
        .find(|t| t["shape_block"] == 1)
        .expect("TEXTURES");
    assert_eq!(t["shape_type"], "BSLODTriShape");
    assert_eq!(t["slots"][0]["path"], "d.dds");
    assert_eq!(t["slots"][1]["path"], "n.dds");
}

#[test]
fn unsupported_shape_type_is_reported_never_silent() {
    for ty in UNSUPPORTED_SHAPE_TYPES {
        let blocks = vec![
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            Blk {
                ty: Box::leak(ty.to_string().into_boxed_str()),
                body: vec![0; 8],
            },
        ];
        let nif = build(100, &["Root"], &blocks);
        let v = inspect(&nif, WHAT_BOUNDS).unwrap();
        let sk = v["bounds"]["skipped"].as_array().unwrap();
        assert_eq!(sk.len(), 1, "{ty}");
        assert_eq!(sk[0]["type"], *ty);
        assert_eq!(sk[0]["block"], 1);
        assert_eq!(sk[0]["reason"], format!("unsupported shape type {ty}"));
    }
    // The guard can stay quiet: a handled type is not "unsupported", and an
    // unrelated block type is not reported either.
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        Blk {
            ty: "NiAlphaProperty",
            body: vec![0; 8],
        },
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    assert!(v["bounds"]["skipped"].as_array().unwrap().is_empty());
    for h in HANDLED_SHAPE_TYPES {
        assert!(!UNSUPPORTED_SHAPE_TYPES.contains(h), "{h} in both lists");
    }
}

#[test]
fn textures_carry_the_effect_shader_greyscale_texture() {
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1, 3]),
        shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[1.0, 1.0, 1.0]], -1, 2),
        effect_shader("textures\\fx\\glow.dds", "textures\\fx\\Grey.dds"),
        shape(2, 0, [0.0; 3], IDENT_ROT, 1.0, &[[1.0, 1.0, 1.0]], -1, 4),
        lighting_shader(1, 3, -1),
    ];
    let nif = build(100, &["Root", "Fx", "Lit", "mat.bgsm"], &blocks);
    let v = inspect(&nif, WHAT_TEXTURES).unwrap();
    let t = v["textures"].as_array().unwrap();
    let fx = t.iter().find(|t| t["shape_block"] == 1).unwrap();
    assert_eq!(fx["effect_source_texture"], "textures\\fx\\glow.dds");
    assert_eq!(fx["effect_greyscale_texture"], "textures\\fx\\Grey.dds");
    // A lighting shader has none: null, not an empty string.
    let lit = t.iter().find(|t| t["shape_block"] == 3).unwrap();
    assert!(lit["effect_greyscale_texture"].is_null());
    // An effect shader whose greyscale slot is empty reports null, exactly like
    // its sibling `effect_source_texture` does for an empty source slot
    // (review: the two effect-shader keys share one convention).
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
        shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[1.0, 1.0, 1.0]], -1, 2),
        effect_shader("", ""),
    ];
    let v = inspect(&build(100, &["Root", "Fx"], &blocks), WHAT_TEXTURES).unwrap();
    let t = &v["textures"][0];
    assert!(t["effect_source_texture"].is_null(), "{t}");
    assert!(t["effect_greyscale_texture"].is_null(), "{t}");
}

fn words(w: &[u32], tail: &[u8]) -> Vec<u8> {
    let mut b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
    b.extend_from_slice(tail);
    b
}

#[test]
fn collision_reports_phantoms_breakable_threshold_and_chain_entities() {
    // Real block bodies (vanilla, review of Batch E): skeleton.nif #131
    // phantom, trapmace01.nif #87 breakable (ball and socket, threshold 30).
    let phantom = words(
        &[
            0x82,
            0x1e,
            0x12c7_6630,
            0x1aea_1602,
            0,
            0,
            0x8000_0000,
            0x1309_1b30,
            0x1309_1b30,
            0x3f80_0000,
            0,
            0,
            0,
            0,
            0x3f80_0000,
            0,
            0,
            0,
            0,
            0x3f80_0000,
            0,
            0x3d1e_fef9,
            0x3f0d_51fd,
            0x3f8a_8d71,
            0,
        ],
        &[],
    );
    let breakable = words(
        &[
            2,
            0x56,
            0x1e,
            1,
            0,
            2,
            0xffff_ffff,
            0xffff_ffff,
            1,
            0,
            0,
            0,
            0,
            0x3a0a_c29c,
            0xba8c_2498,
            0xbe85_49dd,
            0,
            0x41f0_0000,
        ],
        &[0],
    );
    let mut chain = words(&[2], &[]);
    chain.extend(vec![0u8; 32]);
    chain.extend(words(&[0x3f80_0000, 0, 0, 0, 2, 5, 7, 2, 5, 7, 1], &[]));
    let blocks = vec![
        node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[]),
        Blk {
            ty: "bhkSimpleShapePhantom",
            body: phantom,
        },
        Blk {
            ty: "bhkBreakableConstraint",
            body: breakable,
        },
        Blk {
            ty: "bhkBallSocketConstraintChain",
            body: chain,
        },
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_COLLISION).unwrap();
    let c = &v["collision"];
    assert_eq!(c["unknown_blocks"], serde_json::json!([]), "{c}");
    let p = &c["phantoms"][0];
    assert_eq!(p["block"], 1);
    assert_eq!(p["type"], "bhkSimpleShapePhantom");
    assert_eq!(p["shape"], 130);
    assert_eq!(p["layer"], 30);
    assert_eq!(p["broad_phase"], 2);
    assert_eq!(p["transform"].as_array().unwrap().len(), 16);
    assert!(p["error"].is_null());
    let b = &c["constraints"][0];
    assert_eq!(b["type"], "bhkBreakableConstraint");
    assert_eq!(b["wrapped_type"], 0);
    assert_eq!(b["threshold"], 30.0);
    assert_eq!(b["remove_when_broken"], false);
    assert!(b["chained_entities"].is_null());
    let ch = &c["constraints"][1];
    assert_eq!(ch["type"], "bhkBallSocketConstraintChain");
    assert_eq!(ch["chained_entities"], serde_json::json!([5, 7]));
    assert_eq!(
        (ch["entity_a"].clone(), ch["entity_b"].clone()),
        (5.into(), 7.into())
    );
    assert!(ch["threshold"].is_null() && ch["error"].is_null(), "{ch}");
}

// ------------------------------------------------------------------- sweep

/// Descendants of NiGeometry / BSTriShape per nif.xml (the roots included).
fn geometry_family() -> Option<BTreeSet<String>> {
    let xml = std::fs::read_to_string("C:\\repos\\nifxml\\nif.xml").ok()?;
    let mut parent: BTreeMap<String, String> = BTreeMap::new();
    for line in xml.lines() {
        let l = line.trim_start();
        if !l.starts_with("<niobject ") {
            continue;
        }
        let attr = |k: &str| {
            let key = format!("{k}=\"");
            let s = l.find(&key)? + key.len();
            Some(l[s..s + l[s..].find('"')?].to_string())
        };
        if let (Some(n), Some(p)) = (attr("name"), attr("inherit")) {
            parent.insert(n, p);
        }
    }
    let mut fam: BTreeSet<String> = ["NiGeometry", "BSTriShape"].map(String::from).into();
    loop {
        let before = fam.len();
        for (n, p) in &parent {
            if fam.contains(p) {
                fam.insert(n.clone());
            }
        }
        if fam.len() == before {
            return Some(fam);
        }
    }
}

/// Abstract `niobject`s of nif.xml (never stored in a file).
fn abstract_types() -> Option<BTreeSet<String>> {
    let xml = std::fs::read_to_string("C:\\repos\\nifxml\\nif.xml").ok()?;
    Some(
        xml.lines()
            .map(str::trim_start)
            .filter(|l| l.starts_with("<niobject ") && l.contains("abstract=\"true\""))
            .filter_map(|l| {
                let s = l.find("name=\"")? + 6;
                Some(l[s..s + l[s..].find('"')?].to_string())
            })
            .collect(),
    )
}

/// Review of Batch E: the guard must cover EVERY concrete NiGeometry /
/// BSTriShape descendant in nif.xml, not only the types the corpus happens to
/// contain. (Types nif.xml limits to pre-Skyrim versions are listed too: a
/// mislabelled mod file can still carry one, and listing costs nothing.)
#[test]
fn every_nifxml_geometry_type_is_handled_or_reported() {
    let (Some(fam), Some(abs)) = (geometry_family(), abstract_types()) else {
        eprintln!("SKIP: C:\\repos\\nifxml\\nif.xml not readable");
        return;
    };
    let concrete: BTreeSet<&str> = fam
        .iter()
        .map(String::as_str)
        .filter(|t| !abs.contains(*t))
        .collect();
    assert!(concrete.len() >= 18, "family shrank: {concrete:?}");
    let unlisted: Vec<&&str> = concrete
        .iter()
        .filter(|t| !HANDLED_SHAPE_TYPES.contains(t) && !UNSUPPORTED_SHAPE_TYPES.contains(t))
        .collect();
    assert!(
        unlisted.is_empty(),
        "neither handled nor reported: {unlisted:?}"
    );
    // And the lists name nothing outside the family (a typo would be silent).
    for t in HANDLED_SHAPE_TYPES.iter().chain(UNSUPPORTED_SHAPE_TYPES) {
        assert!(
            concrete.contains(t),
            "{t} is not a concrete nif.xml geometry type"
        );
    }
}

fn walk(root: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("nif")) {
                out.push(p);
            }
        }
    }
}

#[derive(Default)]
struct Tally {
    meshes: usize,
    errors: BTreeMap<String, usize>,
    skipped: BTreeMap<String, usize>,
    unknown_bhk: BTreeMap<String, usize>,
    /// Meshes (not blocks) per unknown bhk type: the consumer counts meshes.
    unknown_bhk_meshes: BTreeMap<String, usize>,
    phantoms: usize,
    phantom_meshes: usize,
    phantom_layers: BTreeMap<String, usize>,
    decode_errors: Vec<String>,
    /// Collision objects carrying Batch E's new geometry (a degenerate-hull
    /// radius shell or a bhkPlaneShape quad), keyed "solid" / "not solid".
    new_geometry_objects: BTreeMap<String, Vec<String>>,
    unsupported_notes: BTreeMap<String, usize>,
    constraints: BTreeMap<String, usize>,
    degenerate_hull_notes: usize,
    greyscale_textures: usize,
    lod_shapes: usize,
    family_seen: BTreeSet<String>,
    silent: Vec<String>,
    unlisted_types: BTreeSet<String>,
}

fn strip_digits(s: &str) -> String {
    let t = s.trim_start_matches('#');
    let t = t.trim_start_matches(|c: char| c.is_ascii_digit());
    t.chars().filter(|c| !c.is_ascii_digit()).collect()
}

fn sweep_one(name: &str, bytes: &[u8], fam: &BTreeSet<String>, t: &mut Tally) {
    t.meshes += 1;
    let v = match inspect(bytes, ALL) {
        Ok(v) => v,
        Err(e) => {
            *t.errors.entry(format!("code {}", e.code)).or_insert(0) += 1;
            eprintln!("ERR {name}: {}", e.message);
            return;
        }
    };
    let types: Vec<&str> = v["header"]["block_types"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    let mut covered: BTreeSet<u64> = BTreeSet::new();
    for s in v["bounds"]["shapes"].as_array().into_iter().flatten() {
        covered.extend(s["block"].as_u64());
        if s["type"] == "BSLODTriShape" {
            t.lod_shapes += 1;
        }
    }
    for s in v["bounds"]["skipped"].as_array().into_iter().flatten() {
        covered.extend(s["block"].as_u64());
        let key = format!(
            "{} / {}",
            s["type"].as_str().unwrap_or(""),
            s["reason"].as_str().unwrap_or("")
        );
        *t.skipped.entry(key).or_insert(0) += 1;
    }
    for (bi, ty) in types.iter().enumerate() {
        if !fam.contains(*ty) {
            continue;
        }
        t.family_seen.insert(ty.to_string());
        if !HANDLED_SHAPE_TYPES.contains(ty) && !UNSUPPORTED_SHAPE_TYPES.contains(ty) {
            t.unlisted_types.insert(ty.to_string());
        }
        if !covered.contains(&(bi as u64)) {
            t.silent.push(format!("{name} #{bi} {ty}"));
        }
    }
    for x in v["textures"].as_array().into_iter().flatten() {
        if x["effect_greyscale_texture"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        {
            t.greyscale_textures += 1;
        }
    }
    let col = &v["collision"];
    let mut types_here: BTreeSet<String> = BTreeSet::new();
    for x in col["unknown_blocks"].as_array().into_iter().flatten() {
        let ty = x["type"].as_str().unwrap_or("?").to_string();
        *t.unknown_bhk.entry(ty.clone()).or_insert(0) += 1;
        types_here.insert(ty);
    }
    for ty in types_here {
        *t.unknown_bhk_meshes.entry(ty).or_insert(0) += 1;
    }
    let ph = col["phantoms"].as_array().cloned().unwrap_or_default();
    t.phantoms += ph.len();
    t.phantom_meshes += usize::from(!ph.is_empty());
    for p in &ph {
        *t.phantom_layers
            .entry(p["layer_name"].as_str().unwrap_or("?").to_string())
            .or_insert(0) += 1;
        if !p["error"].is_null() {
            t.decode_errors
                .push(format!("{name} phantom #{}: {}", p["block"], p["error"]));
        }
    }
    for x in col["constraints"].as_array().into_iter().flatten() {
        if !x["error"].is_null() {
            t.decode_errors.push(format!(
                "{name} {} #{}: {}",
                x["type"], x["block"], x["error"]
            ));
        }
    }
    for x in col["constraints"].as_array().into_iter().flatten() {
        let k = format!(
            "{} wrapped={} err={}",
            x["type"].as_str().unwrap_or("?"),
            x["wrapped_type"],
            x["error"]
        );
        *t.constraints.entry(k).or_insert(0) += 1;
    }
    for o in col["objects"].as_array().into_iter().flatten() {
        for n in o["unsupported"].as_array().into_iter().flatten() {
            *t.unsupported_notes
                .entry(strip_digits(n.as_str().unwrap_or("")))
                .or_insert(0) += 1;
        }
        let mut stack = vec![&o["shape_tree"]];
        let mut new_geometry = false;
        while let Some(n) = stack.pop() {
            if n["note"]
                .as_str()
                .is_some_and(|s| s.starts_with("degenerate hull"))
            {
                t.degenerate_hull_notes += 1;
                new_geometry = true;
            }
            if n["type"] == "bhkPlaneShape" && n["triangle_count"].as_u64().unwrap_or(0) > 0 {
                new_geometry = true;
            }
            stack.extend(n["children"].as_array().into_iter().flatten());
        }
        if new_geometry {
            let key = if o["solid"] == true {
                "solid"
            } else {
                "not solid"
            };
            t.new_geometry_objects
                .entry(key.into())
                .or_default()
                .push(format!(
                    "{name} #{} layer {}",
                    o["block"],
                    o["body"]["layer_name"].as_str().unwrap_or("?")
                ));
        }
    }
}

fn data_dir() -> Option<PathBuf> {
    std::env::var("SKYRIM_DATA_PATH").ok().map(PathBuf::from)
}

fn report(t: &Tally) {
    eprintln!("meshes inspected: {}", t.meshes);
    eprintln!("errors: {:?}", t.errors);
    eprintln!("BSLODTriShape shapes in BOUNDS: {}", t.lod_shapes);
    eprintln!(
        "textures with a greyscale texture: {}",
        t.greyscale_textures
    );
    eprintln!("bounds skipped by type / reason:");
    for (k, n) in &t.skipped {
        eprintln!("  {n:6}  {k}");
    }
    eprintln!(
        "unknown bhk/hk blocks, BLOCKS per type: {:?}",
        t.unknown_bhk
    );
    eprintln!(
        "unknown bhk/hk blocks, MESHES per type: {:?}",
        t.unknown_bhk_meshes
    );
    eprintln!(
        "phantoms: {} blocks in {} meshes, by layer {:?}",
        t.phantoms, t.phantom_meshes, t.phantom_layers
    );
    eprintln!(
        "phantom / constraint decode errors: {}",
        t.decode_errors.len()
    );
    for e in t.decode_errors.iter().take(20) {
        eprintln!("  {e}");
    }
    for (k, objs) in &t.new_geometry_objects {
        eprintln!("objects with new Batch E geometry ({k}): {}", objs.len());
        for o in objs.iter().take(20) {
            eprintln!("  {o}");
        }
    }
    eprintln!("constraints: {:?}", t.constraints);
    eprintln!("collision 'unsupported' notes:");
    for (k, n) in &t.unsupported_notes {
        eprintln!("  {n:6}  {k}");
    }
    eprintln!(
        "degenerate hulls emitted as radius shells: {}",
        t.degenerate_hull_notes
    );
    eprintln!("geometry-family types seen: {:?}", t.family_seen);
}

/// Every loose mesh and every mesh of `Skyrim - Meshes0.bsa` + `Skyrim -
/// Meshes1.bsa` through inspect with all sections.
#[test]
#[ignore = "reads the live Skyrim Data folder and its BSAs (SKYRIM_DATA_PATH)"]
fn corpus_sweep_all_sections() {
    let Some(data) = data_dir() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let Some(fam) = geometry_family() else {
        panic!("C:\\repos\\nifxml\\nif.xml not readable: cannot derive the geometry family");
    };
    let mut loose = Tally::default();
    let mut files = Vec::new();
    walk(&data.join("meshes"), &mut files);
    for p in &files {
        if let Ok(b) = std::fs::read(p) {
            sweep_one(&p.display().to_string(), &b, &fam, &mut loose);
        }
    }
    eprintln!("===== LOOSE meshes under Data\\meshes =====");
    report(&loose);

    let mut bsa = Tally::default();
    for a in ["Skyrim - Meshes0.bsa", "Skyrim - Meshes1.bsa"] {
        let arc = bsa_reader::BsaArchive::open(&data.join(a)).expect("open BSA");
        let entries: Vec<String> = arc
            .folder_entries_recursive("meshes")
            .into_iter()
            .filter(|e| e.filename.to_ascii_lowercase().ends_with(".nif"))
            .map(|e| e.filepath.clone())
            .collect();
        for p in entries {
            if let Ok(b) = arc.extract(&p) {
                sweep_one(&format!("{a}:{p}"), &b, &fam, &mut bsa);
            }
        }
    }
    eprintln!("===== VANILLA BSAs (Meshes0 + Meshes1) =====");
    report(&bsa);

    for (label, t) in [("loose", &loose), ("bsa", &bsa)] {
        // Loose meshes include broken mod files (4 truncated ones: parse
        // errors, reported above); the vanilla archives must all inspect.
        if label == "bsa" {
            assert!(
                t.errors.is_empty(),
                "{label}: inspect errors {:?}",
                t.errors
            );
            // Every vanilla phantom / constraint (breakable threshold, chain
            // entities) decodes to its exact end: a layout proof.
            assert!(
                t.decode_errors.is_empty(),
                "{label}: decode errors {:?}",
                &t.decode_errors[..t.decode_errors.len().min(10)]
            );
        }
        assert!(
            t.unlisted_types.is_empty(),
            "{label}: geometry-family types neither handled nor reported: {:?}",
            t.unlisted_types
        );
        assert!(
            t.silent.is_empty(),
            "{label}: {} geometry blocks in neither BOUNDS shapes nor skipped, e.g. {:?}",
            t.silent.len(),
            &t.silent[..t.silent.len().min(10)]
        );
    }
    assert!(
        bsa.meshes >= 22_000,
        "vanilla corpus shrank: {}",
        bsa.meshes
    );
}
