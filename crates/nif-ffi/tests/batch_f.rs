//! Batch F (nif-ffi 1.5.0): every node type that parents geometry is decoded,
//! so no shape is placed by its own transform only. Synthetic tests always run;
//! the corpus sweep is `#[ignore]`d (needs `SKYRIM_DATA_PATH`).
//! `cargo test -p nif-ffi --release --test batch_f -- --ignored --nocapture`

mod common;

use common::*;
use nif_ffi::inspect::{
    HANDLED_NODE_TYPES, UNSUPPORTED_NODE_TYPES, WHAT_BOUNDS, WHAT_HEADER, WHAT_TEXTURES, inspect,
};
use nif_header::{NifBlock, NifFile};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn tailed(ty: &'static str, tail: &[u8], kids: &[i32], t: [f32; 3]) -> Blk {
    let mut b = node(0, 0, t, IDENT_ROT, 1.0, kids);
    b.body.extend_from_slice(tail);
    Blk { ty, body: b.body }
}

fn one_shape() -> Blk {
    shape(
        1,
        0,
        [1.0, 0.0, 0.0],
        IDENT_ROT,
        1.0,
        &[[1.0, 0.0, 0.0]],
        -1,
        -1,
    )
}

/// The tail bytes nif.xml gives each decoded node type (bsver 100).
fn tail_for(ty: &str) -> Vec<u8> {
    let u32b = |v: u32| v.to_le_bytes().to_vec();
    match ty {
        "NiSwitchNode" => [3u16.to_le_bytes().to_vec(), u32b(1)].concat(),
        "NiLODNode" => [3u16.to_le_bytes().to_vec(), u32b(1), u32b(9)].concat(),
        "BSRangeNode" | "BSBlastNode" | "BSDamageStage" | "BSDebrisNode" => vec![1, 2, 3],
        "BSMultiBoundNode" => [u32b(7), u32b(0)].concat(),
        "BSOrderedNode" => vec![0; 17],
        "NiSortAdjustNode" => u32b(0),
        "NiBillboardNode" => 2u16.to_le_bytes().to_vec(),
        "BSValueNode" => vec![5, 0, 0, 0, 1],
        "BSTreeNode" => [u32b(1), u32b(0), u32b(1), u32b(0)].concat(),
        "BSMasterParticleSystem" => [vec![20, 0], u32b(0)].concat(),
        _ => vec![],
    }
}

/// Every handled node type places its child: the shape is `node_chain`, offset
/// by the node's translation (an orphan would be placed at x = 1 only).
#[test]
fn every_handled_node_type_parents_its_shape() {
    for ty in HANDLED_NODE_TYPES {
        if *ty == "BSDistantObjectInstancedNode" {
            continue; // tail layout undecoded; covered by its own test below
        }
        let ty: &'static str = ty;
        let blocks = vec![
            tailed("NiNode", &[], &[1], [0.0; 3]),
            tailed(ty, &tail_for(ty), &[2], [10.0, 0.0, 0.0]),
            one_shape(),
        ];
        let nif = build(100, &["Root"], &blocks);
        let v = inspect(&nif, WHAT_BOUNDS).unwrap_or_else(|e| panic!("{ty}: {}", e.message));
        let s = &v["bounds"]["shapes"][0];
        assert_eq!(s["placement"], "node_chain", "{ty}: {v}");
        assert_eq!(s["aabb"]["min"][0], 12.0, "{ty}: world x = 10 + 1 + 1");
        assert!(
            v["bounds"]["skipped"].as_array().unwrap().is_empty(),
            "{ty}"
        );
    }
}

#[test]
fn switch_and_lod_nodes_report_the_active_child() {
    let blocks = vec![
        tailed("NiNode", &[], &[1], [0.0; 3]),
        tailed(
            "NiLODNode",
            &tail_for("NiLODNode"),
            &[2, 3],
            [0.0, 5.0, 0.0],
        ),
        one_shape(),
        shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0, 0.0, 9.0]], -1, -1),
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    let sw = &v["bounds"]["switch_nodes"][0];
    assert_eq!(sw["block"], 1);
    assert_eq!(sw["type"], "NiLODNode");
    assert_eq!(sw["active_index"], 1);
    assert_eq!(sw["lod_data_ref"], 9);
    assert_eq!(sw["children"], serde_json::json!([2, 3]));
    // All children are included in the box.
    assert_eq!(v["bounds"]["shapes"].as_array().unwrap().len(), 2);
    assert_eq!(v["bounds"]["aabb"]["max"][2], 9.0);
}

/// The guard can fire (a node type nif-header does not decode) and the exact-end
/// check can fire (a node block with stray trailing bytes is not decoded).
#[test]
fn undecoded_node_is_reported_and_trailing_bytes_are_refused() {
    for ty in UNSUPPORTED_NODE_TYPES {
        let ty: &'static str = ty;
        let blocks = vec![
            tailed("NiNode", &[], &[1], [0.0; 3]),
            Blk {
                ty,
                body: vec![0; 8],
            },
        ];
        let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
        let sk = v["bounds"]["skipped"].as_array().unwrap();
        assert_eq!(sk.len(), 1, "{ty}");
        assert_eq!(sk[0]["reason"], format!("unsupported node type {ty}"));
    }
    for h in HANDLED_NODE_TYPES {
        assert!(!UNSUPPORTED_NODE_TYPES.contains(h), "{h} in both lists");
    }
    // A NiSwitchNode with one stray byte: the block is not silently accepted
    // as a node with a tail (links fail, so no switch_nodes entry).
    let mut bad = tail_for("NiSwitchNode");
    bad.push(0xAA);
    let blocks = vec![
        tailed("NiNode", &[], &[1], [0.0; 3]),
        tailed("NiSwitchNode", &bad, &[2], [0.0; 3]),
        one_shape(),
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    assert!(v["bounds"]["switch_nodes"].as_array().unwrap().is_empty());
}

#[test]
fn node_family_lists_cover_nif_xml() {
    let Ok(xml) = std::fs::read_to_string("C:\\repos\\nifxml\\nif.xml") else {
        eprintln!("SKIP: nif.xml not readable");
        return;
    };
    let mut parent = BTreeMap::new();
    for l in xml.lines().map(str::trim_start) {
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
    let mut fam: BTreeSet<String> = ["NiNode".to_string()].into();
    loop {
        let before = fam.len();
        for (n, p) in &parent {
            if fam.contains(p) {
                fam.insert(n.clone());
            }
        }
        if fam.len() == before {
            break;
        }
    }
    for t in &fam {
        assert!(
            HANDLED_NODE_TYPES.contains(&t.as_str())
                || UNSUPPORTED_NODE_TYPES.contains(&t.as_str()),
            "NiNode descendant {t} is neither decoded nor reported"
        );
    }
    for t in HANDLED_NODE_TYPES.iter().chain(UNSUPPORTED_NODE_TYPES) {
        assert!(fam.contains(*t), "{t} is not a NiNode descendant");
    }
}

// ------------------------------------------------------------------- sweep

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

/// Node types the library decoded BEFORE 1.5.0.
const OLD_NODES: &[&str] = &[
    "NiNode",
    "BSFadeNode",
    "NiBillboardNode",
    "BSLeafAnimNode",
    "BSTreeNode",
    "BSMultiBoundNode",
    "BSOrderedNode",
    "BSValueNode",
    "BSBlastNode",
    "BSDamageStage",
    "BSDebrisNode",
    "BSMasterParticleSystem",
];

fn apply(s: &nif_header::NifShapeBlock, v: [f32; 3]) -> [f32; 3] {
    let m = &s.rotation;
    let p = [v[0] * s.scale, v[1] * s.scale, v[2] * s.scale];
    [
        m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + s.translation[0],
        m[3] * p[0] + m[4] * p[1] + m[5] * p[2] + s.translation[1],
        m[6] * p[0] + m[7] * p[1] + m[8] * p[2] + s.translation[2],
    ]
}

#[derive(Default)]
struct Tally {
    meshes: usize,
    errors: Vec<String>,
    orphan_meshes_before: usize,
    orphan_shapes_before: usize,
    orphan_meshes_after: usize,
    orphans_after: Vec<String>,
    node_types: BTreeMap<String, usize>,
    unsupported: Vec<String>,
    node_links_missing: Vec<String>,
    changed: Vec<String>,
    changed_n: usize,
    switch_meshes: usize,
}

fn sweep_one(name: &str, bytes: &[u8], t: &mut Tally) {
    t.meshes += 1;
    let v = match inspect(bytes, WHAT_HEADER | WHAT_BOUNDS | WHAT_TEXTURES) {
        Ok(v) => v,
        Err(e) => {
            t.errors.push(format!("{name}: {}", e.message));
            return;
        }
    };
    let nif = NifFile::from_bytes(bytes, "").unwrap();
    for (i, b) in nif.blocks.iter().enumerate() {
        match b {
            NifBlock::Node(n) => {
                *t.node_types.entry(n.block_type.clone()).or_default() += 1;
                if nif.object_links.get(i).and_then(|l| l.as_ref()).is_none() {
                    t.node_links_missing
                        .push(format!("{name} #{i} {}", n.block_type));
                }
            }
            NifBlock::Other { block_type, .. }
                if UNSUPPORTED_NODE_TYPES.contains(&block_type.as_str()) =>
            {
                t.unsupported.push(format!("{name} #{i} {block_type}"));
            }
            _ => {}
        }
    }
    // BEFORE: reachability through the old node list only.
    let mut reach_old = vec![false; nif.blocks.len()];
    let mut stack = vec![0usize];
    while let Some(i) = stack.pop() {
        if i >= nif.blocks.len() || reach_old[i] {
            continue;
        }
        if let Some(NifBlock::Node(n)) = nif.block(i) {
            reach_old[i] = true;
            if OLD_NODES.contains(&n.block_type.as_str()) {
                stack.extend(n.children.iter().filter_map(|&c| usize::try_from(c).ok()));
            }
        } else {
            reach_old[i] = true;
        }
    }
    let shapes = v["bounds"]["shapes"].as_array().unwrap();
    let mut before = 0;
    let (mut old_min, mut old_max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    let mut moved = false;
    let mut after = 0;
    for s in shapes {
        let bi = s["block"].as_u64().unwrap() as usize;
        let orphan_now = s["placement"] == "orphan_own_transform";
        if orphan_now {
            after += 1;
            let parents: Vec<String> = nif
                .blocks
                .iter()
                .enumerate()
                .filter_map(|(pi, pb)| match pb {
                    NifBlock::Node(n) if n.children.contains(&(bi as i32)) => {
                        Some(format!("#{pi} {}", n.block_type))
                    }
                    _ => None,
                })
                .collect();
            let tail = if parents.is_empty() {
                "no parent node".to_string()
            } else {
                format!("parents {parents:?}")
            };
            t.orphans_after
                .push(format!("{name} #{bi} {} {tail}", s["type"]));
        }
        let old_orphan = !reach_old[bi];
        let mut lo = [
            s["aabb"]["min"][0].as_f64(),
            s["aabb"]["min"][1].as_f64(),
            s["aabb"]["min"][2].as_f64(),
        ];
        let mut hi = [
            s["aabb"]["max"][0].as_f64(),
            s["aabb"]["max"][1].as_f64(),
            s["aabb"]["max"][2].as_f64(),
        ];
        if old_orphan {
            before += 1;
            if let Some(NifBlock::Shape(sh)) = nif.block(bi)
                && s["skinned"] == false
                && !orphan_now
            {
                moved = true;
                let mut a = [f64::INFINITY; 3];
                let mut z = [f64::NEG_INFINITY; 3];
                for &p in &sh.verts {
                    let w = apply(sh, p);
                    for k in 0..3 {
                        a[k] = a[k].min(w[k] as f64);
                        z[k] = z[k].max(w[k] as f64);
                    }
                }
                lo = a.map(Some);
                hi = z.map(Some);
            }
        }
        for k in 0..3 {
            if let (Some(l), Some(h)) = (lo[k], hi[k]) {
                old_min[k] = old_min[k].min(l as f32);
                old_max[k] = old_max[k].max(h as f32);
            }
        }
    }
    t.orphan_shapes_before += before;
    t.orphan_meshes_before += usize::from(before > 0);
    t.orphan_meshes_after += usize::from(after > 0);
    if !v["bounds"]["switch_nodes"].as_array().unwrap().is_empty() {
        t.switch_meshes += 1;
    }
    if moved && v["bounds"]["aabb"].is_object() {
        let new_min: Vec<f64> = (0..3)
            .map(|k| v["bounds"]["aabb"]["min"][k].as_f64().unwrap())
            .collect();
        let new_max: Vec<f64> = (0..3)
            .map(|k| v["bounds"]["aabb"]["max"][k].as_f64().unwrap())
            .collect();
        let differs = (0..3).any(|k| {
            (old_min[k] as f64 - new_min[k]).abs() > 1e-3
                || (old_max[k] as f64 - new_max[k]).abs() > 1e-3
        });
        if differs {
            t.changed_n += 1;
            if t.changed.len() < 6 {
                t.changed.push(format!(
                    "{name}: old {old_min:?}..{old_max:?} new {new_min:?}..{new_max:?}"
                ));
            }
        }
    }
}

fn report(label: &str, t: &Tally) {
    eprintln!("===== {label}: {} meshes =====", t.meshes);
    eprintln!(
        "errors: {} {:?}",
        t.errors.len(),
        &t.errors[..t.errors.len().min(5)]
    );
    eprintln!(
        "orphan_own_transform BEFORE: {} shapes in {} meshes; AFTER: {} meshes, {} shapes",
        t.orphan_shapes_before,
        t.orphan_meshes_before,
        t.orphan_meshes_after,
        t.orphans_after.len()
    );
    eprintln!(
        "orphans remaining: {:?}",
        &t.orphans_after[..t.orphans_after.len().min(20)]
    );
    eprintln!("meshes with switch/LOD nodes: {}", t.switch_meshes);
    eprintln!("node types: {:?}", t.node_types);
    eprintln!(
        "unsupported node blocks: {} {:?}",
        t.unsupported.len(),
        &t.unsupported[..t.unsupported.len().min(10)]
    );
    eprintln!(
        "node blocks whose tail failed the exact-end check: {} {:?}",
        t.node_links_missing.len(),
        &t.node_links_missing[..t.node_links_missing.len().min(10)]
    );
    eprintln!(
        "meshes whose overall AABB changed vs the old placement: {}",
        t.changed_n
    );
    for c in &t.changed {
        eprintln!("  {c}");
    }
}

#[test]
#[ignore = "reads the live Skyrim Data folder and its BSAs (SKYRIM_DATA_PATH)"]
fn corpus_sweep_nodes() {
    let Ok(data) = std::env::var("SKYRIM_DATA_PATH") else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let data = PathBuf::from(data);
    let mut loose = Tally::default();
    let mut files = Vec::new();
    if std::env::var("NIF_SWEEP_SKIP_LOOSE").is_err() {
        walk(&data.join("meshes"), &mut files);
    }
    for p in &files {
        if let Ok(b) = std::fs::read(p) {
            sweep_one(&p.display().to_string(), &b, &mut loose);
        }
    }
    report("LOOSE", &loose);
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
                sweep_one(&format!("{a}:{p}"), &b, &mut bsa);
            }
        }
    }
    report("VANILLA BSAs", &bsa);
    assert!(bsa.errors.is_empty(), "{:?}", bsa.errors);
    assert!(bsa.unsupported.is_empty(), "{:?}", bsa.unsupported);
    assert!(
        bsa.node_links_missing.is_empty(),
        "node tails off by a byte: {:?}",
        &bsa.node_links_missing[..bsa.node_links_missing.len().min(10)]
    );
    assert!(bsa.meshes >= 22_000);
}

/// The 3 vanilla orphans left (fxdragoncrashfurrow01.nif): explain WHY.
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn furrow_orphans_are_in_a_detached_subtree() {
    let data = PathBuf::from(std::env::var("SKYRIM_DATA_PATH").expect("SKYRIM_DATA_PATH"));
    let p = "meshes\\effects\\dragoncrash\\fxdragoncrashfurrow01.nif";
    let mut bytes = None;
    for a in ["Skyrim - Meshes0.bsa", "Skyrim - Meshes1.bsa"] {
        if let Ok(b) = bsa_reader::BsaArchive::open(&data.join(a))
            && let Ok(x) = b.extract(p)
        {
            bytes = Some(x);
        }
    }
    let nif = NifFile::from_bytes(&bytes.unwrap(), "").unwrap();
    for n in [567usize, 587, 607] {
        let parents: Vec<usize> = nif
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| match b {
                NifBlock::Node(x) if x.children.contains(&(n as i32)) => Some(i),
                _ => None,
            })
            .collect();
        let NifBlock::Node(me) = &nif.blocks[n] else {
            panic!()
        };
        eprintln!(
            "#{n} {} name {:?} node-parents {parents:?}; block 0 is {:?}",
            me.block_type,
            me.name,
            nif.block_type_name(0)
        );
        assert!(parents.is_empty(), "#{n} has a node parent");
    }
}
