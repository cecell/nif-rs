//! Investigations against the live Data folder (`#[ignore]`d).
//! `cargo test -p nif-ffi --release --test real_meshes -- --ignored --nocapture`

use std::path::PathBuf;

use nif_header::{NifBlock, NifFile, SkinTransform};

fn loose_meshes() -> Option<Vec<PathBuf>> {
    let data = std::env::var("SKYRIM_DATA_PATH").ok()?;
    let mut files = Vec::new();
    let mut stack = vec![std::path::Path::new(&data).join("meshes")];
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
    Some(files)
}

/// Error message with digits / quoted parts / paths collapsed, for grouping.
fn error_class(code: i32, msg: &str) -> String {
    let mut out = String::new();
    let mut last_digit = false;
    for c in msg.chars() {
        if c.is_ascii_digit() {
            if !last_digit {
                out.push('N');
            }
            last_digit = true;
        } else {
            out.push(c);
            last_digit = false;
        }
    }
    format!("code {code}: {out}")
}

/// Every loose mesh (or `NIF_SWEEP_LIMIT` evenly spaced ones), every section.
/// Asserts: no PARSE / PANIC errors, output is valid JSON, decoded Skyrim
/// shader types are in the nif.xml enum range. Prints error classes, skipped
/// reasons and bounds placements per engine, and shader-type statistics.
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_meshes_inspect_without_error() {
    use nif_ffi::inspect::{
        WHAT_BOUNDS, WHAT_HEADER, WHAT_SKIN, WHAT_STRINGS, WHAT_TEXTURES, code, inspect,
    };
    use std::collections::BTreeMap;
    const ALL: u32 = WHAT_HEADER | WHAT_BOUNDS | WHAT_TEXTURES | WHAT_STRINGS | WHAT_SKIN;
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let limit: usize = std::env::var("NIF_SWEEP_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    // NIF_SWEEP_FILTER=<substring>: only paths containing it (diagnosis).
    let filter = std::env::var("NIF_SWEEP_FILTER").unwrap_or_default();
    let files: Vec<PathBuf> = files
        .into_iter()
        .filter(|p| p.to_string_lossy().contains(&filter))
        .collect();
    let step = (files.len() / limit.max(1)).max(1);
    let t0 = std::time::Instant::now();
    let mut per_engine: BTreeMap<String, usize> = BTreeMap::new();
    let mut classes: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut placements: BTreeMap<String, usize> = BTreeMap::new();
    let mut shader_types: BTreeMap<u64, usize> = BTreeMap::new();
    let mut legacy: BTreeMap<String, usize> = BTreeMap::new();
    let (mut checked, mut bytes_total, mut max_blocks, mut non_ascii) =
        (0usize, 0usize, 0usize, 0usize);
    let mut min_block_size = u32::MAX;
    let mut max_strings = 0usize;
    let mut hard_failures = Vec::new();
    let mut parse_errors: Vec<String> = Vec::new();
    // Damaged files exist in real mod setups (2026-11-20: 4 truncated
    // BodySlide `_1.nif` outputs of one mod); allow a stated number.
    let max_parse: usize = std::env::var("NIF_SWEEP_MAX_PARSE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    for p in files.iter().step_by(step) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        checked += 1;
        bytes_total += bytes.len();
        match inspect(&bytes, ALL) {
            Ok(v) => {
                let text = serde_json::to_string(&v).unwrap();
                // Valid JSON text (serde_json's default float re-parse is not
                // bit-exact, so the values are not compared here).
                let back: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert!(back.is_object());
                let eng = v["header"]["engine"].as_str().unwrap().to_string();
                *per_engine.entry(eng.clone()).or_default() += 1;
                for s in v["bounds"]["skipped"].as_array().unwrap() {
                    *skipped
                        .entry(format!(
                            "{eng} {} {}",
                            s["reason"].as_str().unwrap(),
                            s["type"]
                        ))
                        .or_default() += 1;
                }
                for s in v["bounds"]["shapes"].as_array().unwrap() {
                    *placements
                        .entry(format!("{eng} {}", s["placement"].as_str().unwrap()))
                        .or_default() += 1;
                }
                if text.bytes().any(|b| b >= 0x80) {
                    non_ascii += 1;
                }
                let nif = NifFile::from_bytes(&bytes, "").unwrap();
                max_blocks = max_blocks.max(nif.blocks.len());
                max_strings = max_strings.max(nif.strings.len());
                if let Some(m) = nif.block_sizes.iter().min() {
                    min_block_size = min_block_size.min(*m);
                }
                for b in &nif.blocks {
                    let NifBlock::Shader(sh) = b else { continue };
                    if sh.block_type != "BSLightingShaderProperty" {
                        continue;
                    }
                    *shader_types.entry(sh.shader_type as u64).or_default() += 1;
                    if sh.shader_type > 20 {
                        hard_failures.push(format!(
                            "{}: shader type {} out of the BSLightingShaderType range",
                            p.display(),
                            sh.shader_type
                        ));
                    }
                    let old = nif.legacy_shader_type_hint(sh);
                    let key = match (old, sh.shader_type) {
                        (4, 4) => "face_tint: legacy and disk agree",
                        (4, _) => "face_tint: legacy 4, disk differs",
                        (_, 4) => "face_tint: disk 4, legacy missed",
                        (6, 5 | 6) => "tint: legacy 6, disk 5/6 agree",
                        (6, _) => "tint: legacy 6, disk not 5/6",
                        (_, 5 | 6) => "tint: disk 5/6, legacy missed (no trailing tint)",
                        _ => "other: both not tint",
                    };
                    *legacy.entry(key.to_string()).or_default() += 1;
                }
            }
            Err(e) => {
                if e.code == code::PARSE {
                    parse_errors.push(format!(
                        "{} ({} bytes): {}",
                        p.display(),
                        bytes.len(),
                        e.message
                    ));
                } else if e.code != code::UNSUPPORTED_FORMAT {
                    hard_failures.push(format!(
                        "{} ({} bytes): code {} {}",
                        p.display(),
                        bytes.len(),
                        e.code,
                        e.message
                    ));
                } else {
                    *per_engine.entry("unsupported".into()).or_default() += 1;
                }
                let c = classes
                    .entry(error_class(e.code, &e.message))
                    .or_insert((0, p.display().to_string()));
                c.0 += 1;
            }
        }
    }
    eprintln!(
        "checked {checked} of {} loose meshes ({} MB) in {:.1}s: {per_engine:?}",
        files.len(),
        bytes_total / 1_000_000,
        t0.elapsed().as_secs_f64()
    );
    eprintln!("error classes (count, first file):");
    for (k, (n, f)) in &classes {
        eprintln!("  {n:>6}  {k}  [{f}]");
    }
    eprintln!("bounds skipped (engine reason type):");
    for (k, n) in &skipped {
        eprintln!("  {n:>6}  {k}");
    }
    eprintln!("bounds placements:");
    for (k, n) in &placements {
        eprintln!("  {n:>6}  {k}");
    }
    eprintln!("BSLightingShaderProperty on-disk shader types: {shader_types:?}");
    eprintln!("legacy derived shader_type vs disk:");
    for (k, n) in &legacy {
        eprintln!("  {n:>6}  {k}");
    }
    eprintln!(
        "max block count {max_blocks}, max string count {max_strings}, min block body size {min_block_size}, files with non-ASCII JSON {non_ascii}"
    );
    for e in &parse_errors {
        eprintln!("PARSE: {e}");
    }
    assert!(
        parse_errors.len() <= max_parse,
        "{} PARSE errors, NIF_SWEEP_MAX_PARSE={max_parse}",
        parse_errors.len()
    );
    assert!(
        hard_failures.is_empty(),
        "{} failures:\n{}",
        hard_failures.len(),
        hard_failures
            .iter()
            .take(50)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Every loose mesh with EXTRA_DATA | COLLISION: counts per extra-data type,
/// per Havok block type, unknown types, decode errors, rigid-body layout
/// proofs, owner / target disagreements, and the LE-shaped collision objects
/// next to the visual bounds. Asserts no extra-data decode error, every rigid
/// body ends exactly at its block end, every BSValueNode decodes, and every
/// PARSE error is one of `NIF_SWEEP_MAX_PARSE` (the 4 damaged
/// `meshes\ddlust\*_1.nif`).
/// `cargo test -p nif-ffi --release --test real_meshes -- --ignored --nocapture extra_data_and_collision`
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_meshes_extra_data_and_collision_sweep() {
    use nif_ffi::inspect::{WHAT_BOUNDS, WHAT_COLLISION, WHAT_EXTRA_DATA, code, inspect};
    use std::collections::BTreeMap;
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let limit: usize = std::env::var("NIF_SWEEP_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    // 4 = the damaged `meshes\ddlust\*_1.nif` files of the director's install.
    let max_parse: usize = std::env::var("NIF_SWEEP_MAX_PARSE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4);
    let step = (files.len() / limit.max(1)).max(1);
    let t0 = std::time::Instant::now();
    let mut checked = 0usize;
    let mut parse_errors = Vec::new();
    let mut other_errors = Vec::new();
    let mut extra_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut extra_kinds_unknown: BTreeMap<String, usize> = BTreeMap::new();
    let mut extra_errors: Vec<String> = Vec::new();
    let mut ownerless_extra = 0usize;
    let mut bhk_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut unknown_bhk: BTreeMap<String, usize> = BTreeMap::new();
    let mut shape_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut undecoded_shapes: BTreeMap<String, usize> = BTreeMap::new();
    let mut constraint_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut constraint_errors = 0usize;
    let mut unsupported_notes: BTreeMap<String, usize> = BTreeMap::new();
    let (mut objects, mut bodies, mut bodies_no_dyn, mut bodies_trailing) = (0, 0, 0, 0);
    let (mut owner_ne_target, mut no_owner, mut tris) = (0usize, 0usize, 0usize);
    let (mut value_nodes_typed, mut addon_nodes) = (0usize, 0usize);
    let mut furniture_files = 0usize;
    let mut le_shape_objects: Vec<String> = Vec::new();
    let mut materials_seen: BTreeMap<u32, usize> = BTreeMap::new();
    let mut files_with_collision = 0usize;
    for p in files.iter().step_by(step) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        checked += 1;
        let v = match inspect(&bytes, WHAT_EXTRA_DATA | WHAT_COLLISION) {
            Ok(v) => v,
            Err(e) => {
                if e.code == code::PARSE {
                    parse_errors.push(format!("{}: {}", p.display(), e.message));
                } else if e.code != code::UNSUPPORTED_FORMAT {
                    other_errors.push(format!("{}: code {} {}", p.display(), e.code, e.message));
                }
                continue;
            }
        };
        let nif = NifFile::from_bytes(&bytes, "").unwrap();
        // ---- extra data
        let e = &v["extra_data"];
        for b in e["blocks"].as_array().unwrap() {
            let ty = b["type"].as_str().unwrap().to_string();
            *extra_types.entry(ty.clone()).or_default() += 1;
            if b["payload"]["kind"] == "unknown" {
                *extra_kinds_unknown.entry(ty.clone()).or_default() += 1;
            }
            if !b["error"].is_null() {
                extra_errors.push(format!(
                    "{}: block {} {ty}: {}",
                    p.display(),
                    b["block"],
                    b["error"]
                ));
            }
            if b["owners"].as_array().unwrap().is_empty() {
                ownerless_extra += 1;
            }
        }
        value_nodes_typed += (0..nif.blocks.len())
            .filter(|&i| nif.block_type_name(i) == Some("BSValueNode"))
            .count();
        addon_nodes += e["addon_nodes"].as_array().unwrap().len();
        if !e["furniture_markers"].as_array().unwrap().is_empty() {
            furniture_files += 1;
        }
        // ---- collision
        for i in 0..nif.blocks.len() {
            if let Some(t) = nif.block_type_name(i)
                && (t.starts_with("bhk") || t.starts_with("hk"))
            {
                *bhk_types.entry(t.to_string()).or_default() += 1;
            }
        }
        let c = &v["collision"];
        for u in c["unknown_blocks"].as_array().unwrap() {
            *unknown_bhk
                .entry(u["type"].as_str().unwrap().to_string())
                .or_default() += 1;
        }
        for k in c["constraints"].as_array().unwrap() {
            *constraint_types
                .entry(k["type"].as_str().unwrap().to_string())
                .or_default() += 1;
            if !k["error"].is_null() {
                constraint_errors += 1;
            }
        }
        tris += c["triangle_count"].as_u64().unwrap() as usize;
        let col = nif.collision();
        if !col.objects.is_empty() {
            files_with_collision += 1;
        }
        for (o, oj) in col.objects.iter().zip(c["objects"].as_array().unwrap()) {
            objects += 1;
            match o.owner_matches_target {
                Some(false) => owner_ne_target += 1,
                None if o.owner.is_none() => no_owner += 1,
                _ => {}
            }
            if let Some(b) = &o.body {
                bodies += 1;
                match &b.dynamics {
                    None => bodies_no_dyn += 1,
                    Some(d) if d.trailing_bytes != 0 => bodies_trailing += 1,
                    _ => {}
                }
            }
            for line in &o.unsupported {
                let class: String = line
                    .chars()
                    .filter(|c| !c.is_ascii_digit() && *c != '#')
                    .collect();
                *unsupported_notes.entry(class).or_default() += 1;
            }
            fn walk(
                n: &serde_json::Value,
                shapes: &mut BTreeMap<String, usize>,
                undecoded: &mut BTreeMap<String, usize>,
            ) {
                let ty = n["type"].as_str().unwrap().to_string();
                *shapes.entry(ty.clone()).or_default() += 1;
                if n["decoded"] == false {
                    *undecoded.entry(ty).or_default() += 1;
                }
                for ch in n["children"].as_array().unwrap() {
                    walk(ch, shapes, undecoded);
                }
            }
            if !oj["shape_tree"].is_null() {
                walk(&oj["shape_tree"], &mut shape_types, &mut undecoded_shapes);
            }
            for m in oj["materials"].as_array().unwrap() {
                if let Some(id) = m["material"].as_u64() {
                    *materials_seen.entry(id as u32).or_default() +=
                        m["triangles"].as_u64().unwrap() as usize;
                }
            }
            let le = o.shape_kinds.iter().any(|k| {
                matches!(
                    k.as_str(),
                    "bhkNiTriStripsShape" | "bhkPackedNiTriStripsShape" | "bhkMultiSphereShape"
                )
            });
            if le {
                let vis = inspect(&bytes, WHAT_BOUNDS).ok();
                le_shape_objects.push(format!(
                    "{} obj #{} kinds {:?}: collision aabb {} / {}  visual aabb {}",
                    p.display(),
                    o.block,
                    o.shape_kinds,
                    oj["aabb"]["min"],
                    oj["aabb"]["max"],
                    vis.map(|j| format!(
                        "{} / {}",
                        j["bounds"]["aabb"]["min"], j["bounds"]["aabb"]["max"]
                    ))
                    .unwrap_or_default()
                ));
            }
        }
    }
    eprintln!(
        "checked {checked} of {} loose meshes in {:.1}s; {files_with_collision} with collision objects",
        files.len(),
        t0.elapsed().as_secs_f64()
    );
    eprintln!("extra-data blocks by type: {extra_types:?}");
    eprintln!("  of which decoded only as 'unknown' (type, count): {extra_kinds_unknown:?}");
    eprintln!(
        "  extra-data blocks with no owner: {ownerless_extra}; decode errors: {}",
        extra_errors.len()
    );
    eprintln!(
        "BSValueNode blocks: {value_nodes_typed}, reported addon nodes: {addon_nodes}; files with furniture markers: {furniture_files}"
    );
    eprintln!("Havok block types in files (count): {bhk_types:?}");
    eprintln!("Havok block types NOT recognised (count): {unknown_bhk:?}");
    eprintln!("shape tree node types (count): {shape_types:?}");
    eprintln!("shape types not decoded (count): {undecoded_shapes:?}");
    eprintln!("constraints: {constraint_types:?}, decode errors {constraint_errors}");
    eprintln!(
        "collision objects {objects}, rigid bodies {bodies} (without dynamics {bodies_no_dyn}, with trailing bytes {bodies_trailing}), triangles {tris}; owner != target {owner_ne_target}, no owner {no_owner}"
    );
    eprintln!("distinct Havok material ids seen: {}", materials_seen.len());
    eprintln!("unsupported notes (class: count): {unsupported_notes:?}");
    eprintln!("objects using LE shapes: {}", le_shape_objects.len());
    for l in &le_shape_objects {
        eprintln!("  {l}");
    }
    for e in parse_errors.iter().chain(&other_errors) {
        eprintln!("ERROR: {e}");
    }
    for e in extra_errors.iter().take(20) {
        eprintln!("EXTRA ERROR: {e}");
    }
    assert!(other_errors.is_empty(), "{other_errors:?}");
    assert!(
        parse_errors.len() <= max_parse,
        "{} PARSE errors, NIF_SWEEP_MAX_PARSE={max_parse}",
        parse_errors.len()
    );
    assert!(
        extra_errors.is_empty(),
        "{} extra-data decode errors",
        extra_errors.len()
    );
    assert_eq!(
        bodies_no_dyn, 0,
        "a real rigid body is too short for its dynamics"
    );
    assert_eq!(
        bodies_trailing, 0,
        "a real rigid body has bytes after its last field"
    );
    assert_eq!(constraint_errors, 0);
    assert_eq!(
        value_nodes_typed, addon_nodes,
        "a BSValueNode failed to decode"
    );
}

/// Plausibility of decoded values on real files: furniture positions, inventory
/// markers on weapons, rigid-body dynamics by layer. Prints only; the asserts
/// are the coarse "this is clearly the right field" checks.
/// `cargo test -p nif-ffi --release --test real_meshes -- --ignored --nocapture plausibility`
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_values_plausibility() {
    use nif_header::collision::layer_name;
    use nif_header::extra_data::ExtraDataPayload;
    use std::collections::BTreeMap;
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let (mut furn_shown, mut inv_shown) = (0, 0);
    let (mut headings, mut heading_out_of_range) = (0usize, 0usize);
    let mut anim: BTreeMap<u16, usize> = BTreeMap::new();
    let mut zooms: Vec<f32> = Vec::new();
    // per layer: (bodies, mass == 0, friction values)
    let mut by_layer: BTreeMap<&str, (usize, usize, Vec<f32>)> = BTreeMap::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let Ok(nif) = NifFile::from_bytes(&bytes, "") else {
            continue;
        };
        let lower = p.to_string_lossy().to_lowercase();
        for b in nif.extra_data().blocks {
            match &b.payload {
                ExtraDataPayload::FurnitureMarker { positions } => {
                    for q in positions {
                        headings += 1;
                        let in_range = q.heading.abs() <= 2.0 * std::f32::consts::PI + 1e-3;
                        if !in_range {
                            heading_out_of_range += 1;
                            eprintln!("HEADING {} {}: {}", p.display(), b.block, q.heading);
                        }
                        *anim.entry(q.animation_type).or_default() += 1;
                    }
                    if furn_shown < 4 {
                        furn_shown += 1;
                        eprintln!("FURN {}: {positions:?}", p.display());
                    }
                }
                ExtraDataPayload::InvMarker { rotation, zoom } => {
                    zooms.push(*zoom);
                    if lower.contains("\\weapons\\") && inv_shown < 4 {
                        inv_shown += 1;
                        eprintln!("INV {}: rotation {rotation:?} zoom {zoom}", p.display());
                    }
                }
                _ => {}
            }
        }
        for o in nif.collision().objects {
            let Some(rb) = o.body else { continue };
            let Some(d) = rb.dynamics else { continue };
            let e = by_layer.entry(layer_name(rb.layer)).or_default();
            e.0 += 1;
            if d.mass == 0.0 {
                e.1 += 1;
            }
            e.2.push(d.friction);
        }
    }
    zooms.sort_by(f32::total_cmp);
    eprintln!(
        "furniture positions {headings}, |heading| > 2pi {heading_out_of_range}, animation types {anim:?}"
    );
    eprintln!(
        "inv markers {}: zoom min {:?} median {:?} max {:?}",
        zooms.len(),
        zooms.first(),
        zooms.get(zooms.len() / 2),
        zooms.last()
    );
    for (layer, (n, m0, fr)) in &mut by_layer {
        fr.sort_by(f32::total_cmp);
        eprintln!(
            "layer {layer}: bodies {n}, mass 0: {m0}, friction median {:?}",
            fr.get(fr.len() / 2)
        );
    }
    // Measured 2026-11-20: 12 of 1,093 positions exceed 2 pi, all in one mod
    // (Campfire: `_camp_*campfirebase.nif`, `CampDummy.nif`) whose author
    // stored DEGREES (30, 20.6, 160.35). The field is radians everywhere else.
    assert!(
        heading_out_of_range * 50 < headings,
        "heading is not radians: {heading_out_of_range} of {headings}"
    );
    let st = &by_layer["STATIC"];
    assert!(
        st.1 * 10 >= st.0 * 9,
        "static bodies should be massless: {} of {}",
        st.1,
        st.0
    );
}

/// Rotation as a true row-major matrix (`x' = r0*x + r1*y + r2*z`).
#[derive(Clone, Copy, Debug)]
struct Xf {
    r: [f32; 9],
    t: [f32; 3],
    s: f32,
}
const ID: Xf = Xf {
    r: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    t: [0.0; 3],
    s: 1.0,
};
fn rv(m: &[f32; 9], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[3] * v[0] + m[4] * v[1] + m[5] * v[2],
        m[6] * v[0] + m[7] * v[1] + m[8] * v[2],
    ]
}
fn mm(a: &[f32; 9], b: &[f32; 9]) -> [f32; 9] {
    let mut o = [0f32; 9];
    for r in 0..3 {
        for c in 0..3 {
            o[r * 3 + c] = (0..3).map(|k| a[r * 3 + k] * b[k * 3 + c]).sum();
        }
    }
    o
}
fn tr(m: &[f32; 9]) -> [f32; 9] {
    [m[0], m[3], m[6], m[1], m[4], m[7], m[2], m[5], m[8]]
}
impl Xf {
    fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        let r = rv(&self.r, [v[0] * self.s, v[1] * self.s, v[2] * self.s]);
        [r[0] + self.t[0], r[1] + self.t[1], r[2] + self.t[2]]
    }
    fn compose(&self, l: &Xf) -> Xf {
        let t = rv(&self.r, [l.t[0] * self.s, l.t[1] * self.s, l.t[2] * self.s]);
        Xf {
            r: mm(&self.r, &l.r),
            t: [self.t[0] + t[0], self.t[1] + t[1], self.t[2] + t[2]],
            s: self.s * l.s,
        }
    }
}

/// `col == false`: stored matrix used as row-major. `true`: stored = column-major.
fn conv(m: &[f32; 9], col: bool) -> [f32; 9] {
    if col { tr(m) } else { *m }
}

/// World transform (root included) of every node / shape reachable from block 0.
fn worlds(nif: &NifFile, col: bool) -> Vec<Option<Xf>> {
    let mut out = vec![None; nif.blocks.len()];
    let mut stack = vec![(0usize, ID)];
    while let Some((i, parent)) = stack.pop() {
        if out.get(i).is_none_or(|w: &Option<Xf>| w.is_some()) {
            continue;
        }
        match nif.block(i) {
            Some(NifBlock::Node(n)) => {
                let w = parent.compose(&Xf {
                    r: conv(&n.rotation, col),
                    t: n.translation,
                    s: n.scale,
                });
                out[i] = Some(w);
                for &c in &n.children {
                    if c >= 0 {
                        stack.push((c as usize, w));
                    }
                }
            }
            Some(NifBlock::Shape(s)) => {
                out[i] = Some(parent.compose(&Xf {
                    r: conv(&s.rotation, col),
                    t: s.translation,
                    s: s.scale,
                }));
            }
            _ => {}
        }
    }
    out
}

fn skin_xf(t: &SkinTransform, col: bool) -> Xf {
    Xf {
        r: conv(&t.rotation, col),
        t: t.translation,
        s: t.scale,
    }
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Which Matrix33 convention makes the skin consistent? For a skinned shape in
/// bind pose, `W(bone_i) * S_i` (bone world transform times NiSkinData's
/// skin-to-bone transform) is the same map for every bone i. Only the right
/// convention makes those agree on real data with real rotations.
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn matrix33_convention_from_skin_consistency() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let limit: usize = std::env::var("NIF_SWEEP_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4000);
    let step = (files.len() / limit).max(1);
    // [row, col] counts of skinned shapes whose bones agree / disagree.
    let mut agree = [0usize; 2];
    let mut disagree = [0usize; 2];
    // Placement of the bone-consistent bind map vs alternatives (col convention).
    let (mut eq_overall_inv, mut eq_shape_chain, mut eq_identity, mut eq_none) = (0, 0, 0, 0);
    let mut shapes_seen = 0usize;
    for p in files.iter().step_by(step) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let Ok(nif) = NifFile::from_bytes(&bytes, "") else {
            continue;
        };
        let w = [worlds(&nif, false), worlds(&nif, true)];
        for (si_idx, b) in nif.blocks.iter().enumerate() {
            let NifBlock::Shape(s) = b else { continue };
            if s.skin_ref < 0 || s.verts.is_empty() {
                continue;
            }
            let Some(NifBlock::SkinInstance(si)) = nif.block(s.skin_ref as usize) else {
                continue;
            };
            let Some(NifBlock::SkinData(sd)) = nif.block(si.skin_data_ref.max(0) as usize) else {
                continue;
            };
            if si.bone_refs.len() < 2 || sd.bone_transforms.len() != si.bone_refs.len() {
                continue;
            }
            // Only interesting when some bone has a real rotation.
            let rotated = si
                .bone_refs
                .iter()
                .any(|&r| match nif.block(r.max(0) as usize) {
                    Some(NifBlock::Node(n)) => (n.rotation[1] - n.rotation[3]).abs() > 0.05,
                    _ => false,
                });
            if !rotated {
                continue;
            }
            shapes_seen += 1;
            let v = s.verts[0];
            for (ci, col) in [false, true].into_iter().enumerate() {
                let pts: Vec<[f32; 3]> = si
                    .bone_refs
                    .iter()
                    .zip(&sd.bone_transforms)
                    .filter_map(|(&r, st)| {
                        let bw = w[ci].get(r.max(0) as usize).copied().flatten()?;
                        Some(bw.compose(&skin_xf(st, col)).apply(v))
                    })
                    .collect();
                let spread = pts.iter().map(|q| dist(*q, pts[0])).fold(0f32, f32::max);
                if pts.len() >= 2 && spread < 0.05 {
                    agree[ci] += 1;
                } else {
                    disagree[ci] += 1;
                }
                if col && pts.len() >= 2 && spread < 0.05 {
                    let truth = pts[0];
                    let ov = skin_xf(&sd.overall_transform, true);
                    // inverse of overall: R^T, -R^T t / s, 1/s
                    let inv_s = if ov.s != 0.0 { 1.0 / ov.s } else { 1.0 };
                    let rt = tr(&ov.r);
                    let it = rv(&rt, ov.t);
                    let inv = Xf {
                        r: rt,
                        t: [-it[0] * inv_s, -it[1] * inv_s, -it[2] * inv_s],
                        s: inv_s,
                    };
                    let chain = w[ci].get(si_idx).copied().flatten().unwrap_or(ID);
                    let close = |q: [f32; 3]| dist(q, truth) < 0.05;
                    let mut any = false;
                    if close(inv.apply(v)) {
                        eq_overall_inv += 1;
                        any = true;
                    }
                    if close(chain.apply(v)) {
                        eq_shape_chain += 1;
                        any = true;
                    }
                    if close(v) {
                        eq_identity += 1;
                        any = true;
                    }
                    if !any {
                        eq_none += 1;
                        if eq_none <= 5 {
                            eprintln!(
                                "  no simple match: {} shape {si_idx} truth {truth:?} v {v:?} inv {:?} chain {:?}",
                                p.display(),
                                inv.apply(v),
                                chain.apply(v)
                            );
                        }
                    }
                }
            }
        }
    }
    eprintln!(
        "skinned shapes with rotated bones: {shapes_seen}\n  row-major: agree {} disagree {}\n  col-major: agree {} disagree {}\n  bind map (col) equals: overall^-1 {eq_overall_inv}, shape node chain {eq_shape_chain}, identity {eq_identity}, none {eq_none}",
        agree[0], disagree[0], agree[1], disagree[1]
    );
}

/// Where does the true bind pose (row-major, bones consistent) put a skinned
/// shape, relative to the candidates a bounds routine could use? Root EXCLUDED.
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn skinned_bind_pose_placement() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let limit: usize = std::env::var("NIF_SWEEP_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4000);
    let step = (files.len() / limit).max(1);
    let mut n = 0usize;
    let mut no_weights = 0usize;
    let mut consistent = 0usize;
    let mut spreads: Vec<f32> = Vec::new();
    let (mut eq_inv_overall, mut eq_chain, mut eq_ident, mut eq_ffi, mut eq_none) = (0, 0, 0, 0, 0);
    for p in files.iter().step_by(step) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let Ok(nif) = NifFile::from_bytes(&bytes, "") else {
            continue;
        };
        // Root excluded: world of block 0 = identity.
        let mut w = worlds(&nif, false);
        if let Some(NifBlock::Node(r)) = nif.block(0) {
            let root = Xf {
                r: r.rotation,
                t: r.translation,
                s: r.scale,
            };
            // left-multiply every world by root^-1
            let inv_s = if root.s != 0.0 { 1.0 / root.s } else { 1.0 };
            let rt = tr(&root.r);
            let it = rv(&rt, root.t);
            let inv = Xf {
                r: rt,
                t: [-it[0] * inv_s, -it[1] * inv_s, -it[2] * inv_s],
                s: inv_s,
            };
            for x in w.iter_mut().flatten() {
                *x = inv.compose(x);
            }
        }
        let ffi = nif_ffi::inspect::inspect(&bytes, nif_ffi::inspect::WHAT_BOUNDS).ok();
        for (si_idx, b) in nif.blocks.iter().enumerate() {
            let NifBlock::Shape(s) = b else { continue };
            if s.skin_ref < 0 || s.verts.is_empty() {
                continue;
            }
            let Some(NifBlock::SkinInstance(si)) = nif.block(s.skin_ref as usize) else {
                continue;
            };
            let Some(NifBlock::SkinData(sd)) = nif.block(si.skin_data_ref.max(0) as usize) else {
                continue;
            };
            if si.bone_refs.is_empty() || sd.bone_transforms.len() != si.bone_refs.len() {
                continue;
            }
            n += 1;
            if s.bone_weights.is_none() {
                no_weights += 1;
            }
            let overall = skin_xf(&sd.overall_transform, false);
            let maps: Vec<Xf> = si
                .bone_refs
                .iter()
                .zip(&sd.bone_transforms)
                .filter_map(|(&r, st)| {
                    let bw = w.get(r.max(0) as usize).copied().flatten()?;
                    Some(bw.compose(&skin_xf(st, false)).compose(&overall))
                })
                .collect();
            if maps.is_empty() {
                continue;
            }
            let mut spread = 0f32;
            for v in s.verts.iter().step_by((s.verts.len() / 16).max(1)) {
                let a = maps[0].apply(*v);
                for m in &maps[1..] {
                    spread = spread.max(dist(a, m.apply(*v)));
                }
            }
            if spread >= 0.05 {
                spreads.push(spread);
                continue;
            }
            consistent += 1;
            let bbox = |f: &dyn Fn([f32; 3]) -> [f32; 3]| {
                let mut lo = [f32::INFINITY; 3];
                let mut hi = [f32::NEG_INFINITY; 3];
                for v in &s.verts {
                    let q = f(*v);
                    for k in 0..3 {
                        lo[k] = lo[k].min(q[k]);
                        hi[k] = hi[k].max(q[k]);
                    }
                }
                (lo, hi)
            };
            let truth = bbox(&|v| maps[0].apply(v));
            let close =
                |bb: ([f32; 3], [f32; 3])| dist(bb.0, truth.0) < 0.05 && dist(bb.1, truth.1) < 0.05;
            let ov = skin_xf(&sd.overall_transform, false);
            let inv_s = if ov.s != 0.0 { 1.0 / ov.s } else { 1.0 };
            let rt = tr(&ov.r);
            let it = rv(&rt, ov.t);
            let inv = Xf {
                r: rt,
                t: [-it[0] * inv_s, -it[1] * inv_s, -it[2] * inv_s],
                s: inv_s,
            };
            let chain = w.get(si_idx).copied().flatten().unwrap_or(ID);
            let mut any = false;
            if close(bbox(&|v| inv.apply(v))) {
                eq_inv_overall += 1;
                any = true;
            }
            if close(bbox(&|v| chain.apply(v))) {
                eq_chain += 1;
                any = true;
            }
            if close(bbox(&|v| v)) {
                eq_ident += 1;
                any = true;
            }
            let ffi_bb = ffi.as_ref().and_then(|j| {
                j["bounds"]["shapes"]
                    .as_array()?
                    .iter()
                    .find(|x| x["block"] == si_idx)
                    .map(|x| {
                        let g = |k: &str| -> [f32; 3] {
                            let a = x["aabb"][k].as_array().unwrap();
                            [0, 1, 2].map(|i| a[i].as_f64().unwrap_or(f64::NAN) as f32)
                        };
                        (g("min"), g("max"))
                    })
            });
            if ffi_bb.is_some_and(close) {
                eq_ffi += 1;
            }
            if !any {
                eq_none += 1;
            }
        }
    }
    spreads.sort_by(f32::total_cmp);
    eprintln!(
        "skinned shapes with skin data: {n} (no per-vertex weights: {no_weights}), bones consistent: {consistent}\n  truth equals: overall^-1 {eq_inv_overall}, shape chain {eq_chain}, identity {eq_ident}, none of those {eq_none}; current nif-ffi aabb {eq_ffi}\n  inconsistent spreads: count {} median {:?} max {:?}",
        spreads.len(),
        spreads.get(spreads.len() / 2),
        spreads.last()
    );
}
