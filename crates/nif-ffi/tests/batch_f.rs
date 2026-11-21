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
    // A NiSwitchNode with one stray byte: the tail is not accepted (no
    // switch_nodes entry), the child is still placed through the node, and the
    // refusal is REPORTED (1.5.0 review: the first draft dropped the node's
    // whole ObjectLinks silently, collision / extra-data refs included).
    let mut bad = tail_for("NiSwitchNode");
    bad.push(0xAA);
    let blocks = vec![
        tailed("NiNode", &[], &[1], [0.0; 3]),
        tailed("NiSwitchNode", &bad, &[2], [10.0, 0.0, 0.0]),
        one_shape(),
    ];
    let bytes = build(100, &["Root"], &blocks);
    let v = inspect(&bytes, WHAT_BOUNDS).unwrap();
    assert!(v["bounds"]["switch_nodes"].as_array().unwrap().is_empty());
    assert_eq!(v["bounds"]["shapes"][0]["placement"], "node_chain");
    let sk = v["bounds"]["skipped"].as_array().unwrap();
    assert_eq!(sk.len(), 1, "{sk:?}");
    assert_eq!(sk[0]["block"], 1);
    assert!(
        sk[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("node_tail_not_decoded: 1 bytes after the NiSwitchNode"),
        "{sk:?}"
    );
    let nif = NifFile::from_bytes(&bytes, "").unwrap();
    let l = nif.object_links[1].as_ref().expect("links kept");
    assert_eq!(l.node_tail, None);
    // Truncated (the 6-byte tail cut to 5) is reported the same way.
    let mut short = tail_for("NiSwitchNode");
    short.pop();
    let blocks = vec![
        tailed("NiNode", &[], &[1], [0.0; 3]),
        tailed("NiSwitchNode", &short, &[2], [0.0; 3]),
        one_shape(),
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    let sk = v["bounds"]["skipped"].as_array().unwrap();
    assert_eq!(sk.len(), 1, "{sk:?}");
    assert!(
        sk[0]["reason"].as_str().unwrap().contains("truncated"),
        "{sk:?}"
    );
    // The Fallout 76 instanced node: children placed, tail reported.
    let blocks = vec![
        tailed("NiNode", &[], &[1], [0.0; 3]),
        tailed(
            "BSDistantObjectInstancedNode",
            &[0; 12],
            &[2],
            [10.0, 0.0, 0.0],
        ),
        one_shape(),
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    assert_eq!(v["bounds"]["shapes"][0]["aabb"]["min"][0], 12.0);
    let sk = v["bounds"]["skipped"].as_array().unwrap();
    assert_eq!(sk.len(), 1, "{sk:?}");
    assert!(sk[0]["reason"].as_str().unwrap().contains("Fallout 76"));
}

fn range_lod_data(center: [f32; 3], ranges: &[[f32; 2]]) -> Blk {
    let mut body = Vec::new();
    for f in center {
        body.extend(f.to_le_bytes());
    }
    body.extend((ranges.len() as u32).to_le_bytes());
    for r in ranges {
        body.extend(r[0].to_le_bytes());
        body.extend(r[1].to_le_bytes());
    }
    Blk {
        ty: "NiRangeLODData",
        body,
    }
}

fn lod_tail(index: u32, data: i32) -> Vec<u8> {
    [
        3u16.to_le_bytes().to_vec(),
        index.to_le_bytes().to_vec(),
        data.to_le_bytes().to_vec(),
    ]
    .concat()
}

/// NiRangeLODData is decoded and reported; LOD0 (smallest near extent, here
/// the SECOND child, so neither "child 0" nor `Index` would pick it) is the
/// active branch, and `aabb_active_branch_only` boxes only it.
#[test]
fn lod_ranges_are_decoded_and_pick_lod0() {
    let blocks = vec![
        tailed("NiNode", &[], &[1], [0.0; 3]),
        tailed("NiLODNode", &lod_tail(0, 4), &[2, 3], [0.0; 3]),
        // child 0: far level, a point at z 50
        shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0, 0.0, 50.0]], -1, -1),
        // child 1: near level (LOD0), a point at z 9
        shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0, 0.0, 9.0]], -1, -1),
        range_lod_data([1.0, 2.0, 3.0], &[[800.0, 4000.0], [0.0, 800.0]]),
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    let b = &v["bounds"];
    let sw = &b["switch_nodes"][0];
    assert_eq!(sw["lod_data_type"], "NiRangeLODData");
    assert_eq!(sw["lod_center"], serde_json::json!([1.0, 2.0, 3.0]));
    assert_eq!(
        sw["lod_ranges"],
        serde_json::json!([[800.0, 4000.0], [0.0, 800.0]])
    );
    assert_eq!(sw["active_index"], 0);
    assert_eq!(sw["active_child"], 3);
    assert_eq!(b["shapes"][0]["active_branch"], false);
    assert_eq!(b["shapes"][1]["active_branch"], true);
    // Default box: all children. Active-branch box: LOD0 only.
    assert_eq!(b["aabb"]["max"][2], 50.0);
    assert_eq!(b["aabb_active_branch_only"]["max"][2], 9.0);
    assert_eq!(b["aabb_active_branch_only"]["min"][2], 9.0);
    assert!(b["skipped"].as_array().unwrap().is_empty(), "{b}");

    // Damaged range data (one level for two children): reported, and the
    // active child falls back to Index.
    let mut blocks = blocks;
    blocks[4] = range_lod_data([0.0; 3], &[[0.0, 1.0]]);
    blocks[4].body.push(0);
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    let b = &v["bounds"];
    assert_eq!(b["switch_nodes"][0]["active_child"], 2);
    assert_eq!(b["switch_nodes"][0]["lod_ranges"], serde_json::Value::Null);
    let sk = b["skipped"].as_array().unwrap();
    assert!(
        sk.iter().any(|s| s["reason"]
            .as_str()
            .unwrap()
            .starts_with("lod_data_not_decoded")),
        "{sk:?}"
    );
}

/// A switch node's active branch is its `Index` child, nested switches
/// compose (a shape is active only if every switch above it selects it), and
/// a shape outside any switch is always active.
#[test]
fn switch_active_branch_follows_index_through_nesting() {
    let sw = |index: u32| [3u16.to_le_bytes().to_vec(), index.to_le_bytes().to_vec()].concat();
    let pt = |z: f32| shape(1, 0, [0.0; 3], IDENT_ROT, 1.0, &[[0.0, 0.0, z]], -1, -1);
    let blocks = vec![
        tailed("NiNode", &[], &[1, 6], [0.0; 3]),
        tailed("NiSwitchNode", &sw(1), &[2, 3], [0.0; 3]),
        pt(1.0),                                           // #2 inactive
        tailed("NiSwitchNode", &sw(0), &[4, 5], [0.0; 3]), // #3 active
        pt(2.0),                                           // #4 active
        pt(3.0),                                           // #5 inactive (inner)
        pt(4.0),                                           // #6 no switch above
    ];
    let v = inspect(&build(100, &["Root"], &blocks), WHAT_BOUNDS).unwrap();
    let act: Vec<_> = v["bounds"]["shapes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["block"].as_u64().unwrap(),
                s["active_branch"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(act, [(2, false), (4, true), (5, false), (6, true)]);
    assert_eq!(v["bounds"]["switch_nodes"][1]["active_child"], 4);
    let a = &v["bounds"]["aabb_active_branch_only"];
    assert_eq!(
        (a["min"][2].as_f64(), a["max"][2].as_f64()),
        (Some(2.0), Some(4.0))
    );
}

/// The fuzz fixture is valid: every tail decodes (so the fuzz sweep's damage
/// lands on decoded tails, not on a block that already failed).
#[test]
fn node_tail_fuzz_fixture_decodes_clean() {
    let bytes = common::node_tail_mesh(100);
    let nif = NifFile::from_bytes(&bytes, "").unwrap();
    for (i, b) in nif.blocks.iter().enumerate() {
        if let NifBlock::Node(n) = b {
            let l = nif.object_links[i].as_ref().unwrap();
            assert!(l.node_tail.is_some(), "#{i} {}: {:?}", n.block_type, l);
        }
    }
    let v = inspect(&bytes, WHAT_BOUNDS).unwrap();
    let b = &v["bounds"];
    assert!(b["skipped"].as_array().unwrap().is_empty(), "{b}");
    assert_eq!(b["shapes"].as_array().unwrap().len(), 9);
    assert!(
        b["shapes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["placement"] == "node_chain")
    );
    assert_eq!(b["switch_nodes"].as_array().unwrap().len(), 2);
    assert_eq!(
        b["switch_nodes"][1]["lod_ranges"],
        serde_json::json!([[0.0, 500.0], [500.0, 3000.0]])
    );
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
    lod_nodes: usize,
    lod_ranges_ok: usize,
    lod_ranges_bad: Vec<String>,
    lod_examples: Vec<String>,
    /// Orphan classification: "detached subtree" / "no root node" / decode gap.
    orphan_classes: BTreeMap<String, usize>,
    skipped_reasons: BTreeMap<String, usize>,
    /// Meshes whose `aabb_active_branch_only` differs from `aabb`.
    active_differs: usize,
    /// Node tails that end exactly but hold implausible values.
    implausible: Vec<String>,
    /// Distinct tail values per type (to see what the corpus really holds).
    tail_values: BTreeMap<String, usize>,
    /// Formerly-orphan shapes now on the node chain, checked against
    /// `manual_world_points`: (checked, mismatches).
    walk_checked: usize,
    walk_mismatch: Vec<String>,
}

/// Why a shape is an orphan: walk its node parents up to the top. A top that
/// is a node other than the root = a detached subtree; a shape no node lists
/// is checked for any undecoded block whose raw bytes hold its index as a
/// ref after a plausible children count (a decode gap would show there).
fn classify_orphan(nif: &NifFile, bi: usize) -> String {
    let parent_of = |c: usize| {
        nif.blocks.iter().enumerate().find_map(|(pi, pb)| match pb {
            NifBlock::Node(n) if n.children.contains(&(c as i32)) => Some(pi),
            _ => None,
        })
    };
    let root = nif
        .blocks
        .iter()
        .position(|b| matches!(b, NifBlock::Node(_)));
    let mut top = bi;
    let mut guard = 0;
    while let Some(p) = parent_of(top) {
        top = p;
        guard += 1;
        if guard > 512 {
            return "cycle".into();
        }
    }
    if top != bi {
        let ty = nif.block_type_name(top).unwrap_or("?");
        return format!("detached subtree (top #{top} {ty}, root {root:?})");
    }
    // No node lists it. Any NON-node block that might? (Other blocks whose
    // raw bytes contain the index as an i32: a crude decode-gap detector.)
    let needle = (bi as i32).to_le_bytes();
    let holders: Vec<String> = nif
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| match b {
            NifBlock::Other { block_type, raw }
                if !block_type.starts_with("bhk")
                    && !block_type.starts_with("hk")
                    && raw.windows(4).any(|w| w == needle) =>
            {
                Some(format!("#{i} {block_type}"))
            }
            _ => None,
        })
        .collect();
    let ty = nif.block_type_name(bi).unwrap_or("?");
    if Some(bi) < root || root.is_none() {
        format!("{ty} before any node / no node (shape-as-root file); ref-holders {holders:?}")
    } else {
        format!("{ty} listed by no node; ref-holders {holders:?}")
    }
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
                match nif.object_links.get(i).and_then(|l| l.as_ref()) {
                    None => t
                        .node_links_missing
                        .push(format!("{name} #{i} {} (no links)", n.block_type)),
                    Some(l) => {
                        if let Some(e) = &l.node_tail_error {
                            t.node_links_missing
                                .push(format!("{name} #{i} {}: {e}", n.block_type));
                        }
                    }
                }
                // Exact end is necessary, not sufficient: a 6-byte switch tail
                // also ends right as (u32 flags, u16 index). The VALUES must be
                // plausible too.
                if let Some(tl) = nif
                    .object_links
                    .get(i)
                    .and_then(|l| l.as_ref())
                    .and_then(|l| l.node_tail)
                {
                    let mut bad = Vec::new();
                    if let Some(ix) = tl.switch_index
                        && ix as usize >= n.children.len()
                    {
                        bad.push(format!(
                            "switch index {ix} >= {} children",
                            n.children.len()
                        ));
                    }
                    if tl.switch_flags.is_some_and(|f| f > 3) {
                        bad.push(format!("switch flags {:?}", tl.switch_flags));
                    }
                    if let Some(r) = tl.multi_bound_ref
                        && r != -1
                        && nif.block_type_name(r as usize) != Some("BSMultiBound")
                    {
                        bad.push(format!(
                            "multibound ref {r} -> {:?}",
                            nif.block_type_name(r as usize)
                        ));
                    }
                    if tl.culling_mode.is_some_and(|c| c > 3) {
                        bad.push(format!("culling {:?}", tl.culling_mode));
                    }
                    if tl.billboard_mode.is_some_and(|m| m > 10) {
                        bad.push(format!("billboard mode {:?}", tl.billboard_mode));
                    }
                    if let Some([lo, hi, _]) = tl.range
                        && lo > hi
                    {
                        bad.push(format!("range {:?}", tl.range));
                    }
                    if !bad.is_empty() {
                        t.implausible
                            .push(format!("{name} #{i} {}: {bad:?}", n.block_type));
                    }
                    *t.tail_values
                        .entry(format!(
                            "{} flags {:?} billboard {:?} culling {:?} range {:?}",
                            n.block_type,
                            tl.switch_flags,
                            tl.billboard_mode,
                            tl.culling_mode,
                            tl.range
                        ))
                        .or_default() += 1;
                }
                if n.block_type == "NiLODNode" {
                    t.lod_nodes += 1;
                    match nif.lod_ranges(i) {
                        Some(Ok(d)) if d.ranges.len() == n.children.len() => {
                            t.lod_ranges_ok += 1;
                            if t.lod_examples.len() < 5 {
                                t.lod_examples
                                    .push(format!("{name} #{i}: {:?} {:?}", d.center, d.ranges));
                            }
                        }
                        other => t.lod_ranges_bad.push(format!("{name} #{i}: {other:?}")),
                    }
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
            let class = classify_orphan(&nif, bi);
            let key = class
                .split(['(', ';'])
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            *t.orphan_classes.entry(key).or_default() += 1;
            t.orphans_after
                .push(format!("{name} #{bi} {} {tail} => {class}", s["type"]));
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
                // The new box must equal a transform walk written here.
                if let Some(pts) = manual_world_points(&nif, bi) {
                    t.walk_checked += 1;
                    let ok = (0..3).all(|k| {
                        let mn = pts.iter().map(|q| q[k]).fold(f64::INFINITY, f64::min);
                        let mx = pts.iter().map(|q| q[k]).fold(f64::NEG_INFINITY, f64::max);
                        let tol = 1e-4 * (1.0 + mn.abs().max(mx.abs()));
                        (s["aabb"]["min"][k].as_f64().unwrap() - mn).abs() <= tol
                            && (s["aabb"]["max"][k].as_f64().unwrap() - mx).abs() <= tol
                    });
                    if !ok {
                        t.walk_mismatch.push(format!("{name} #{bi}"));
                    }
                } else {
                    t.walk_mismatch
                        .push(format!("{name} #{bi} (no root chain)"));
                }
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
        if v["bounds"]["aabb"] != v["bounds"]["aabb_active_branch_only"] {
            t.active_differs += 1;
        }
    }
    for s in v["bounds"]["skipped"].as_array().unwrap() {
        let r = s["reason"].as_str().unwrap_or("");
        let key = r.split(':').next().unwrap_or("").to_string();
        *t.skipped_reasons.entry(key).or_default() += 1;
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
            if t.changed.len() < 40 {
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
    eprintln!("orphan classes: {:?}", t.orphan_classes);
    for o in &t.orphans_after[..t.orphans_after.len().min(40)] {
        eprintln!("  orphan {o}");
    }
    eprintln!(
        "meshes with switch/LOD nodes: {} (aabb_active_branch_only != aabb in {})",
        t.switch_meshes, t.active_differs
    );
    eprintln!(
        "NiLODNode blocks: {}, NiRangeLODData decoded with one level per child: {}; bad {:?}",
        t.lod_nodes,
        t.lod_ranges_ok,
        &t.lod_ranges_bad[..t.lod_ranges_bad.len().min(10)]
    );
    for e in &t.lod_examples {
        eprintln!("  lod {e}");
    }
    eprintln!("skipped reasons: {:?}", t.skipped_reasons);
    eprintln!(
        "implausible node tails: {} {:?}",
        t.implausible.len(),
        &t.implausible[..t.implausible.len().min(10)]
    );
    for (k, n) in &t.tail_values {
        eprintln!("  tail {k}: {n}");
    }
    eprintln!(
        "formerly-orphan shapes checked against an independent walk: {}, mismatches {} {:?}",
        t.walk_checked,
        t.walk_mismatch.len(),
        &t.walk_mismatch[..t.walk_mismatch.len().min(10)]
    );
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
    // Vanilla tails must hold plausible values. Loose (mod) data is reported,
    // not asserted: measured 2026-11-20, 1 mod mesh (OL11KatriaClutter
    // DweToilet.nif #8) has a BSMultiBoundNode ref to a BSLightingShaderProperty
    // (a damaged ref in that file; the block still ends exactly).
    assert!(bsa.implausible.is_empty(), "{:?}", &bsa.implausible);
    for tl in [&loose, &bsa] {
        assert!(tl.walk_mismatch.is_empty(), "{:?}", &tl.walk_mismatch);
    }
    assert!(bsa.walk_checked > 0);
    assert!(
        bsa.lod_ranges_bad.is_empty(),
        "{:?}",
        &bsa.lod_ranges_bad[..bsa.lod_ranges_bad.len().min(10)]
    );
    assert!(bsa.meshes >= 22_000);
}

/// A transform walk written here, independent of the library: compose
/// `T * R * S` up the node parents to the root (root's own transform
/// excluded), apply to the shape's vertices.
fn manual_world_points(nif: &NifFile, bi: usize) -> Option<Vec<[f64; 3]>> {
    let NifBlock::Shape(s) = nif.block(bi)? else {
        return None;
    };
    let parent_of = |c: usize| {
        nif.blocks.iter().enumerate().find_map(|(pi, pb)| match pb {
            NifBlock::Node(n) if n.children.contains(&(c as i32)) => Some(pi),
            _ => None,
        })
    };
    let root = nif
        .blocks
        .iter()
        .position(|b| matches!(b, NifBlock::Node(_)))?;
    // chain of (rotation, translation, scale), shape first
    let mut chain = vec![(s.rotation, s.translation, s.scale)];
    let mut cur = bi;
    while let Some(p) = parent_of(cur) {
        if p == root {
            break;
        }
        let NifBlock::Node(n) = &nif.blocks[p] else {
            unreachable!()
        };
        chain.push((n.rotation, n.translation, n.scale));
        cur = p;
    }
    parent_of(cur)?; // must reach the root (else it is an orphan)
    Some(
        s.verts
            .iter()
            .map(|v| {
                let mut p = [v[0] as f64, v[1] as f64, v[2] as f64];
                for (m, t, sc) in &chain {
                    let q = [p[0] * *sc as f64, p[1] * *sc as f64, p[2] * *sc as f64];
                    p = [0, 1, 2].map(|r| {
                        m[r * 3] as f64 * q[0]
                            + m[r * 3 + 1] as f64 * q[1]
                            + m[r * 3 + 2] as f64 * q[2]
                            + t[r] as f64
                    });
                }
                p
            })
            .collect(),
    )
}

/// The two Batch F examples: the new per-shape boxes equal an independent
/// transform walk AND the nif_vbo positions; print what each switch child holds.
#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH)"]
fn batch_f_examples_match_an_independent_walk() {
    let data = PathBuf::from(std::env::var("SKYRIM_DATA_PATH").expect("SKYRIM_DATA_PATH"));
    let arcs: Vec<_> = ["Skyrim - Meshes0.bsa", "Skyrim - Meshes1.bsa"]
        .iter()
        .filter_map(|a| bsa_reader::BsaArchive::open(&data.join(a)).ok())
        .collect();
    for p in [
        "meshes\\dlc01\\plants\\dlc1houseingrdglowplant01.nif",
        "meshes\\landscape\\plants\\treepineforeststump02amshrm.nif",
        "meshes\\plants\\floracabbage01.nif",
    ] {
        let Some(bytes) = arcs.iter().find_map(|a| a.extract(p).ok()) else {
            // Path guess may be wrong: search by file name.
            let fname = p.rsplit('\\').next().unwrap();
            let hit = arcs.iter().find_map(|a| {
                a.folder_entries_recursive("meshes")
                    .into_iter()
                    .find(|e| e.filename.eq_ignore_ascii_case(fname))
                    .and_then(|e| a.extract(&e.filepath).ok().map(|b| (e.filepath.clone(), b)))
            });
            let (fp, _) = hit.as_ref().expect(fname);
            panic!("{p} not found; it is at {fp}");
        };
        let nif = NifFile::from_bytes(&bytes, "").unwrap();
        let v = inspect(&bytes, WHAT_BOUNDS).unwrap();
        let b = &v["bounds"];
        eprintln!("== {p}");
        eprintln!(
            "   aabb {} | active-branch {}",
            b["aabb"], b["aabb_active_branch_only"]
        );
        for sw in b["switch_nodes"].as_array().unwrap() {
            eprintln!("   switch {sw}");
        }
        let vbo = nif_ffi::vbo::vbo(&bytes, 0).unwrap();
        for s in b["shapes"].as_array().unwrap() {
            let bi = s["block"].as_u64().unwrap() as usize;
            let pts = manual_world_points(&nif, bi).expect("reaches the root");
            let mut lo = [f64::INFINITY; 3];
            let mut hi = [f64::NEG_INFINITY; 3];
            for q in &pts {
                for k in 0..3 {
                    lo[k] = lo[k].min(q[k]);
                    hi[k] = hi[k].max(q[k]);
                }
            }
            for k in 0..3 {
                let a = s["aabb"]["min"][k].as_f64().unwrap();
                let z = s["aabb"]["max"][k].as_f64().unwrap();
                assert!(
                    (a - lo[k]).abs() < 1e-3 && (z - hi[k]).abs() < 1e-3,
                    "{p} #{bi}"
                );
            }
            // nif_vbo positions (first attribute, f32x3) for the same shape.
            let ls = vbo.layout["shapes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|l| l["block"] == bi as u64)
                .expect("vbo shape");
            let (off, n, stride) = (
                ls["vertex_offset"].as_u64().unwrap() as usize,
                ls["vertex_count"].as_u64().unwrap() as usize,
                ls["stride"].as_u64().unwrap() as usize,
            );
            for i in 0..n {
                for k in 0..3 {
                    let at = off + i * stride + k * 4;
                    let c = f32::from_le_bytes(vbo.blob[at..at + 4].try_into().unwrap()) as f64;
                    assert!(c >= lo[k] - 1e-3 && c <= hi[k] + 1e-3, "{p} #{bi} vbo");
                }
            }
            let parent = nif.blocks.iter().enumerate().find_map(|(pi, pb)| match pb {
                NifBlock::Node(x) if x.children.contains(&(bi as i32)) => {
                    Some(format!("#{pi} {} {:?}", x.block_type, x.name))
                }
                _ => None,
            });
            eprintln!(
                "   #{bi} {} {:?} parent {parent:?} active {} hidden {} min [{:.1} {:.1} {:.1}] max [{:.1} {:.1} {:.1}] (manual walk + vbo agree)",
                s["type"].as_str().unwrap(),
                s["name"].as_str().unwrap(),
                s["active_branch"],
                s["hidden"],
                lo[0],
                lo[1],
                lo[2],
                hi[0],
                hi[1],
                hi[2]
            );
        }
    }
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
