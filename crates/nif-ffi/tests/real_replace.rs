//! `nif_replace_strings` against the live Data folder (`#[ignore]`d).
//! `cargo test -p nif-ffi --release --test real_replace -- --ignored --nocapture`
//! Needs `SKYRIM_DATA_PATH`. `NIF_REPLACE_SAMPLE=N` overrides the 2,000 random meshes.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use nif_ffi::inspect::{WHAT_STRINGS, code, inspect};
use nif_ffi::replace::replace_strings;
use serde_json::{Value, json};

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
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
    files
}

fn data() -> Option<PathBuf> {
    std::env::var("SKYRIM_DATA_PATH").ok().map(PathBuf::from)
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// (header values, block entries (block, field, string_index?, value)) in list order.
fn entries(v: &Value) -> Vec<(String, String)> {
    let s = &v["strings"];
    let mut out = Vec::new();
    for e in s["header"].as_array().unwrap() {
        out.push((
            format!("h{}", e["index"]),
            e["value"].as_str().unwrap().to_string(),
        ));
    }
    for e in s["blocks"].as_array().unwrap() {
        out.push((
            format!("b{}:{}", e["block"], e["field"].as_str().unwrap()),
            e["value"].as_str().unwrap().to_string(),
        ));
    }
    out
}

/// True when two DIFFERENT strings of the file share an ASCII-folded form and
/// at least one of them is a map key (the inverse cannot tell them apart).
fn case_ambiguous(vals: &[(String, String)], map: &HashMap<String, String>) -> bool {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for (_, v) in vals {
        let f = v.to_ascii_lowercase();
        if let Some(prev) = seen.get(&f)
            && *prev != v.as_str()
            && map.contains_key(&f)
        {
            return true;
        }
        seen.insert(f, v);
    }
    false
}

#[derive(Default)]
struct Tally {
    files: usize,
    with_matches: usize,
    replacements: usize,
    refused_strings: usize,
    errors: BTreeMap<String, usize>,
    unexpected_strings: usize,
    roundtrip_fail: Vec<String>,
    skipped_ambiguous: usize,
    skipped_inaccurate_max: usize,
    skipped_uninspectable: usize,
    longer: usize,
    shorter: usize,
    same: usize,
}

/// Apply `map` (old -> new), check STRINGS changed exactly as expected, apply
/// the inverse, check byte identity.
fn check_file(path: &Path, bytes: &[u8], map: &BTreeMap<String, String>, t: &mut Tally) {
    let Ok(before) = inspect(bytes, WHAT_STRINGS) else {
        t.skipped_uninspectable += 1;
        return;
    };
    let folded: HashMap<String, String> = map
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    let b_entries = entries(&before);
    let r = match replace_strings(bytes, &serde_json::to_string(map).unwrap()) {
        Ok(r) => r,
        Err(e) => {
            *t.errors
                .entry(format!(
                    "code {}: {}",
                    e.code,
                    e.message.chars().take(90).collect::<String>()
                ))
                .or_insert(0) += 1;
            return;
        }
    };
    t.files += 1;
    let n = r.report["replaced_count"].as_u64().unwrap() as usize;
    if n > 0 {
        t.with_matches += 1;
    }
    t.replacements += n;
    let refused: Vec<String> = r.report["refused"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["value"].as_str().unwrap().to_ascii_lowercase())
        .collect();
    t.refused_strings += refused.len();
    match r.bytes.len().cmp(&bytes.len()) {
        std::cmp::Ordering::Greater => t.longer += 1,
        std::cmp::Ordering::Less => t.shorter += 1,
        _ => t.same += 1,
    }

    // STRINGS: changed exactly where expected.
    let after = inspect(&r.bytes, WHAT_STRINGS).expect("result inspects");
    let a_entries = entries(&after);
    if a_entries.len() != b_entries.len() {
        t.unexpected_strings += 1;
    } else {
        for ((bl, bv), (al, av)) in b_entries.iter().zip(&a_entries) {
            let f = bv.to_ascii_lowercase();
            let ok = bl == al
                && match folded.get(&f) {
                    Some(new) if !refused.contains(&f) => av == new,
                    _ => av == bv,
                };
            if !ok {
                t.unexpected_strings += 1;
                eprintln!("UNEXPECTED {}: {bl} {bv:?} -> {av:?}", path.display());
            }
        }
    }

    // Round trip.
    if n == 0 {
        assert_eq!(r.bytes, bytes, "{}: no-op changed bytes", path.display());
        return;
    }
    if case_ambiguous(&b_entries, &folded) {
        t.skipped_ambiguous += 1;
        return;
    }
    let loc = nif_header::edit::locate(bytes).unwrap();
    let true_max = loc
        .header_strings
        .iter()
        .map(|s| s.raw.len())
        .max()
        .unwrap_or(0);
    if true_max as u32 != loc.max_len_field {
        t.skipped_inaccurate_max += 1;
    }
    let mut inv: BTreeMap<String, String> = BTreeMap::new();
    for rep in r.report["replacements"].as_array().unwrap() {
        inv.insert(
            rep["new"].as_str().unwrap().to_string(),
            rep["old"].as_str().unwrap().to_string(),
        );
    }
    match replace_strings(&r.bytes, &serde_json::to_string(&inv).unwrap()) {
        Ok(back) if back.bytes == bytes => {}
        Ok(_) if true_max as u32 != loc.max_len_field => {} // documented limitation
        Ok(_) => t
            .roundtrip_fail
            .push(format!("{}: bytes differ", path.display())),
        // two old strings differing only in case now share one new string: no inverse map exists
        Err(e) if e.code == code::INVALID_MAP => t.skipped_ambiguous += 1,
        Err(e) => t.roundtrip_fail.push(format!(
            "{}: inverse error {}: {}",
            path.display(),
            e.code,
            e.message
        )),
    }
}

fn report(name: &str, t: &Tally) {
    eprintln!(
        "{name}: {} files ok, {} with matches, {} replacements ({} longer / {} shorter / {} same-size files), \
         {} matched-but-refused strings, {} uninspectable skipped",
        t.files,
        t.with_matches,
        t.replacements,
        t.longer,
        t.shorter,
        t.same,
        t.refused_strings,
        t.skipped_uninspectable
    );
    eprintln!(
        "{name}: unexpected STRINGS differences {}; round trip skipped: {} case-ambiguous, {} inaccurate max-length field; \
         round-trip failures {}",
        t.unexpected_strings,
        t.skipped_ambiguous,
        t.skipped_inaccurate_max,
        t.roundtrip_fail.len()
    );
    for (k, v) in &t.errors {
        eprintln!("{name}: error x{v}: {k}");
    }
    for f in t.roundtrip_fail.iter().take(10) {
        eprintln!("{name}: ROUND TRIP FAIL {f}");
    }
}

/// `facegendata\facetint\<plugin>\<formid>` in a path -> (prefix incl. the
/// `facetint` separator, plugin, separator, formid, rest).
fn split_facetint(p: &str) -> Option<(String, String, char, String, String)> {
    let low = p.to_ascii_lowercase();
    let at = low.find("facegendata")?;
    let ft = at + low[at..].find("facetint")? + "facetint".len();
    let sep = p[ft..].chars().next().filter(|c| *c == '\\' || *c == '/')?;
    let rest = &p[ft + 1..];
    let (plugin, rest) = rest.split_once(sep)?;
    let end = rest.find('.').unwrap_or(rest.len());
    let formid = &rest[..end];
    if formid.len() != 8 || !formid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((
        p[..ft + 1].to_string(),
        plugin.to_string(),
        sep,
        formid.to_string(),
        rest[end..].to_string(),
    ))
}

/// The ESLification map for one FaceGen mesh: every facetint path's plugin
/// folder and FormID renamed, then `check_file`.
fn facegen_one(path: &Path, bytes: &[u8], t: &mut Tally, tint_files: &mut usize) {
    let Ok(v) = inspect(bytes, WHAT_STRINGS) else {
        t.skipped_uninspectable += 1;
        return;
    };
    let mut map = BTreeMap::new();
    for (_, val) in entries(&v) {
        if let Some((pre, _plugin, sep, _formid, rest)) = split_facetint(&val) {
            map.insert(
                val.clone(),
                format!("{pre}Renamed Plugin.esl{sep}fe000800{rest}"),
            );
        }
    }
    if !map.is_empty() {
        *tint_files += 1;
    }
    check_file(path, bytes, &map, t);
}

/// Vanilla FaceGen meshes read out of the vanilla BSAs (read-only).
#[test]
#[ignore = "reads the live Skyrim Data folder's BSAs (SKYRIM_DATA_PATH)"]
fn real_replace_facegen_bsa_sweep() {
    let Some(data) = data() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    // NIF_REPLACE_ALL_BSAS=1: every BSA in Data (mod FaceGen too), not just vanilla.
    let all_bsas = std::env::var("NIF_REPLACE_ALL_BSAS").as_deref() == Ok("1");
    let mut archives: Vec<PathBuf> = std::fs::read_dir(&data)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let n = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    n.ends_with(".bsa")
                        && (all_bsas
                            || n.starts_with("skyrim - meshes")
                            || matches!(
                                n.as_str(),
                                "update.bsa"
                                    | "dawnguard.bsa"
                                    | "hearthfires.bsa"
                                    | "dragonborn.bsa"
                            ))
                })
                .collect()
        })
        .unwrap_or_default();
    archives.sort();
    let mut t = Tally::default();
    let mut tint_files = 0usize;
    let mut meshes = 0usize;
    for a in &archives {
        let bsa = match bsa_reader::BsaArchive::open(a) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{}: cannot open: {e}", a.display());
                continue;
            }
        };
        let entries: Vec<String> = bsa
            .folder_entries_recursive("meshes\\actors\\character\\facegendata\\facegeom")
            .into_iter()
            .filter(|e| e.filename.to_ascii_lowercase().ends_with(".nif"))
            .map(|e| e.filepath.clone())
            .collect();
        eprintln!("{}: {} FaceGen meshes", a.display(), entries.len());
        for p in entries {
            let Ok(bytes) = bsa.extract(&p) else {
                *t.errors.entry("bsa extract failed".into()).or_insert(0) += 1;
                continue;
            };
            meshes += 1;
            facegen_one(Path::new(&p), &bytes, &mut t, &mut tint_files);
        }
    }
    eprintln!("bsa facegeom: {meshes} meshes, {tint_files} name a facetint path");
    report("facegen-bsa", &t);
    assert!(t.errors.is_empty(), "replace errors: {:?}", t.errors);
    assert_eq!(t.unexpected_strings, 0);
    assert!(t.roundtrip_fail.is_empty(), "{:?}", t.roundtrip_fail);
}

/// Every loose mesh: the structural walks verify (or the block is reported),
/// and every newly located inline string kind (greyscale texture, sky texture,
/// palette object names, an effect source the decoder could not read) is
/// replaced with a longer string and back, byte-identical.
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_locate_audit_all_loose_meshes() {
    let Some(data) = data() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let files = walk(&data.join("meshes"));
    let mut located: BTreeMap<String, usize> = BTreeMap::new();
    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut unlocatable: BTreeMap<String, usize> = BTreeMap::new();
    let mut not_located = 0usize;
    let mut t = Tally::default();
    for f in &files {
        let Ok(bytes) = std::fs::read(f) else {
            continue;
        };
        if inspect(&bytes, WHAT_STRINGS).is_err() {
            continue;
        }
        let loc = match nif_header::edit::locate(&bytes) {
            Ok(l) => l,
            Err(e) => {
                not_located += 1;
                eprintln!("LOCATE FAIL {}: {e}", f.display());
                continue;
            }
        };
        let mut map = BTreeMap::new();
        for s in &loc.inline {
            let kind = format!(
                "{}.{}",
                s.block_type,
                s.field.split('[').next().unwrap_or("")
            );
            *located.entry(kind).or_insert(0) += 1;
            let new_kind = s.field == "greyscale_texture"
                || s.field.starts_with("objects[")
                || s.block_type == "BSSkyShaderProperty";
            // One key per ASCII-folded string (case variants of one path in a
            // file are one map entry, or the map is rightly rejected).
            if new_kind
                && !s.text.is_empty()
                && s.text.is_ascii()
                && !map.keys().any(|k: &String| k.eq_ignore_ascii_case(&s.text))
            {
                map.insert(s.text.clone(), format!("{}_renamed_longer", s.text));
            }
        }
        for s in &loc.skipped {
            *skipped
                .entry(format!("{}: {}", s.block_type, s.reason))
                .or_insert(0) += 1;
            eprintln!("SKIPPED {} block {} {}", f.display(), s.block, s.block_type);
        }
        for u in &loc.unlocatable {
            *unlocatable
                .entry(format!("{}.{}", u.block_type, u.field))
                .or_insert(0) += 1;
        }
        if !map.is_empty() {
            check_file(f, &bytes, &map, &mut t);
        }
    }
    eprintln!(
        "audit: {} loose meshes, {not_located} failed to locate",
        files.len()
    );
    for (k, v) in &located {
        eprintln!("audit: located {k} x{v}");
    }
    for (k, v) in &skipped {
        eprintln!("audit: SKIPPED {k} x{v}");
    }
    for (k, v) in &unlocatable {
        eprintln!("audit: unlocatable {k} x{v}");
    }
    report("audit-new-kinds", &t);
    assert_eq!(not_located, 0);
    assert!(t.errors.is_empty(), "replace errors: {:?}", t.errors);
    assert_eq!(t.unexpected_strings, 0);
    assert!(t.roundtrip_fail.is_empty(), "{:?}", t.roundtrip_fail);
}

#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_replace_facegen_sweep() {
    let Some(data) = data() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let root = data.join("meshes/actors/character/facegendata/facegeom");
    let files = walk(&root);
    eprintln!(
        "facegeom: {} loose meshes under {}",
        files.len(),
        root.display()
    );
    let mut t = Tally::default();
    let mut tint_files = 0usize;
    for f in &files {
        let Ok(bytes) = std::fs::read(f) else {
            continue;
        };
        facegen_one(f, &bytes, &mut t, &mut tint_files);
    }
    eprintln!("facegeom: {tint_files} meshes name a facetint path");
    report("facegen", &t);
    assert!(t.errors.is_empty(), "replace errors: {:?}", t.errors);
    assert_eq!(t.unexpected_strings, 0);
    assert!(t.roundtrip_fail.is_empty(), "{:?}", t.roundtrip_fail);
    if !files.is_empty() {
        assert!(t.with_matches > 0, "no FaceGen mesh had a facetint path");
    }
}

#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_replace_other_meshes_sweep() {
    let Some(data) = data() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let facegeom = data.join("meshes/actors/character/facegendata/facegeom");
    let mut files: Vec<PathBuf> = walk(&data.join("meshes"))
        .into_iter()
        .filter(|p| !p.starts_with(&facegeom))
        .collect();
    let want: usize = std::env::var("NIF_REPLACE_SAMPLE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2000);
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    // partial Fisher-Yates
    let n = files.len();
    let take = want.min(n);
    for i in 0..take {
        let j = i + (rng.next() as usize) % (n - i);
        files.swap(i, j);
    }
    files.truncate(take);
    eprintln!("other meshes: sampled {take} of {n}");
    let mut t = Tally::default();
    let mut no_texture = 0usize;
    for f in &files {
        let Ok(bytes) = std::fs::read(f) else {
            continue;
        };
        let Ok(v) = inspect(&bytes, WHAT_STRINGS) else {
            t.skipped_uninspectable += 1;
            continue;
        };
        // first texture path of the file (STRINGS list order, inline slot)
        let first = v["strings"]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| {
                e["field"]
                    .as_str()
                    .is_some_and(|f| f.starts_with("textures["))
                    && e["value"].as_str().is_some_and(|s| !s.is_empty())
            })
            .and_then(|e| e["value"].as_str().map(str::to_string));
        let Some(first) = first else {
            no_texture += 1;
            continue;
        };
        let mut map = BTreeMap::new();
        map.insert(
            first.clone(),
            format!("textures\\replaced\\{first}_a_much_longer_path.dds"),
        );
        check_file(f, &bytes, &map, &mut t);
    }
    eprintln!("other meshes: {no_texture} sampled meshes have no texture path (skipped)");
    report("other", &t);
    let _ = json!(null);
    assert!(t.errors.is_empty(), "replace errors: {:?}", t.errors);
    assert_eq!(t.unexpected_strings, 0);
    assert!(t.roundtrip_fail.is_empty(), "{:?}", t.roundtrip_fail);
    let _ = code::OK;
}
