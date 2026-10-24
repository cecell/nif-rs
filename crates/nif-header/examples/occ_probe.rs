//! Occluder-spec probe (docs/render/OCCLUDER_SPEC.md, 2026-10-24): what does a
//! real exterior STAT NIF carry for collision, and how does that compare with
//! its visual geometry? nif-header stores every `bhk*` block as
//! [`NifBlock::Other`] (raw bytes), so this example decodes the handful of
//! Havok block layouts the spec cares about straight from those bytes, using
//! the field order xEdit's `wbDataFormatNif.pas` declares (the clean-room rule
//! was lifted 2026-10-09). It is a MEASUREMENT tool, not a library: nothing
//! here is meant to be imported.
//!
//!     cargo run -p nif-header --example occ_probe -- <nif path> [<nif path>...]
//!
//! Havok lengths are metres; Skyrim's conversion is 1 m = 69.99125 units
//! (`HAVOK_TO_UNITS`). Every length is printed in both.

use std::collections::BTreeMap;
use std::path::Path;

use nif_header::{NifBlock, NifFile};

const HAVOK_TO_UNITS: f32 = 69.99125;

struct Rd<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Rd { b, pos: 0 }
    }
    fn u8(&mut self) -> u8 {
        let v = self.b.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        let v = self
            .b
            .get(self.pos..self.pos + 2)
            .map(|s| u16::from_le_bytes([s[0], s[1]]))
            .unwrap_or(0);
        self.pos += 2;
        v
    }
    fn u32(&mut self) -> u32 {
        let v = self
            .b
            .get(self.pos..self.pos + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .unwrap_or(0);
        self.pos += 4;
        v
    }
    fn i32(&mut self) -> i32 {
        self.u32() as i32
    }
    fn f32(&mut self) -> f32 {
        f32::from_bits(self.u32())
    }
    fn v3(&mut self) -> [f32; 3] {
        [self.f32(), self.f32(), self.f32()]
    }
    fn v4(&mut self) -> [f32; 4] {
        [self.f32(), self.f32(), self.f32(), self.f32()]
    }
    fn skip(&mut self, n: usize) {
        self.pos += n;
    }
    fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }
}

fn units(m: f32) -> String {
    format!("{m:.3}m={:.1}u", m * HAVOK_TO_UNITS)
}

fn v3u(v: [f32; 3]) -> String {
    format!("({}, {}, {})", units(v[0]), units(v[1]), units(v[2]))
}

fn raw_of(nif: &NifFile, idx: i32) -> Option<(&str, &[u8])> {
    if idx < 0 {
        return None;
    }
    match nif.block(idx as usize) {
        Some(NifBlock::Other { block_type, raw }) => Some((block_type.as_str(), raw.as_slice())),
        _ => None,
    }
}

/// Decode one bhk shape block (recursing through list/transform/mopp wrappers).
fn describe_shape(nif: &NifFile, idx: i32, depth: usize) {
    let pad = "  ".repeat(depth + 2);
    let Some((ty, raw)) = raw_of(nif, idx) else {
        println!("{pad}shape #{idx}: <not an Other block>");
        return;
    };
    let mut r = Rd::new(raw);
    match ty {
        "bhkMoppBvTreeShape" => {
            let shape = r.i32();
            r.skip(12);
            let shape_scale = r.f32();
            let mopp_size = r.u32();
            let origin = r.v3();
            let scale = r.f32();
            println!(
                "{pad}#{idx} {ty}: shape=#{shape} shape_scale={shape_scale} mopp_bytes={mopp_size} origin={} scale={scale}",
                v3u(origin)
            );
            describe_shape(nif, shape, depth + 1);
        }
        "bhkCompressedMeshShape" => {
            let target = r.i32();
            let _user = r.u32();
            let radius = r.f32();
            let _unk = r.f32();
            let scale = r.v4();
            let _rc = r.f32();
            let _sc = r.v4();
            let data = r.i32();
            println!(
                "{pad}#{idx} {ty}: target=#{target} radius={} scale={scale:?} data=#{data}",
                units(radius)
            );
            describe_shape(nif, data, depth + 1);
        }
        "bhkCompressedMeshShapeData" => {
            let bits_idx = r.u32();
            let bits_w = r.u32();
            let _mask_w = r.u32();
            let _mask_i = r.u32();
            let error = r.f32();
            let bmin = r.v4();
            let bmax = r.v4();
            let _weld = r.u8();
            let _mat = r.u8();
            let n32 = r.u32();
            r.skip(n32 as usize * 4);
            let n16 = r.u32();
            r.skip(n16 as usize * 4);
            let n8 = r.u32();
            r.skip(n8 as usize * 4);
            let nchunkmat = r.u32();
            r.skip(nchunkmat as usize * 8);
            let _named = r.u32();
            let ntf = r.u32();
            let mut tfs = Vec::new();
            for _ in 0..ntf {
                let t = r.v4();
                let q = r.v4();
                tfs.push((t, q));
            }
            let nbig = r.u32();
            let mut big_min = [f32::MAX; 3];
            let mut big_max = [f32::MIN; 3];
            for _ in 0..nbig {
                let v = r.v4();
                for a in 0..3 {
                    big_min[a] = big_min[a].min(v[a]);
                    big_max[a] = big_max[a].max(v[a]);
                }
            }
            let nbigtri = r.u32();
            r.skip(nbigtri as usize * 12);
            let nchunks = r.u32();
            let mut tot_v = 0usize;
            let mut tot_tri = 0usize;
            let mut chunk_lines = Vec::new();
            for _ in 0..nchunks {
                let tr = r.v4();
                let mat = r.u32();
                let _reference = r.u16();
                let tf_idx = r.u16();
                let nv = r.u32() as usize;
                // quantised: 3 x u16 per vertex, 1/1000 m relative to `tr`
                let mut cmin = [u16::MAX; 3];
                let mut cmax = [0u16; 3];
                for _ in 0..nv / 3 {
                    for a in 0..3 {
                        let q = r.u16();
                        cmin[a] = cmin[a].min(q);
                        cmax[a] = cmax[a].max(q);
                    }
                }
                let ni = r.u32() as usize;
                r.skip(ni * 2);
                let ns = r.u32() as usize;
                let mut strip_tris = 0usize;
                let mut strip_idx = 0usize;
                for _ in 0..ns {
                    let len = r.u16() as usize;
                    strip_idx += len;
                    strip_tris += len.saturating_sub(2);
                }
                let nw = r.u32() as usize;
                r.skip(nw * 2);
                let list_tris = ni.saturating_sub(strip_idx) / 3;
                tot_v += nv / 3;
                tot_tri += strip_tris + list_tris;
                let ext = [
                    (cmax[0] as f32 - cmin[0] as f32) / 1000.0,
                    (cmax[1] as f32 - cmin[1] as f32) / 1000.0,
                    (cmax[2] as f32 - cmin[2] as f32) / 1000.0,
                ];
                chunk_lines.push(format!(
                    "{pad}    chunk: tr={} mat={mat} tf={tf_idx} verts={} tris={} extent={}",
                    v3u([tr[0], tr[1], tr[2]]),
                    nv / 3,
                    strip_tris + list_tris,
                    v3u(ext)
                ));
            }
            let _convex_a = r.u32();
            println!(
                "{pad}#{idx} {ty}: bits_idx={bits_idx} bits_w={bits_w} err={error} bounds_min={} bounds_max={} big_verts={nbig} big_tris={nbigtri} chunks={nchunks} chunk_verts={tot_v} chunk_tris={tot_tri} chunk_transforms={ntf} trailing_bytes={}",
                v3u([bmin[0], bmin[1], bmin[2]]),
                v3u([bmax[0], bmax[1], bmax[2]]),
                r.remaining()
            );
            if nbig > 0 {
                println!(
                    "{pad}    big_verts aabb {} .. {}",
                    v3u(big_min),
                    v3u(big_max)
                );
            }
            for (t, q) in &tfs {
                println!(
                    "{pad}    chunk_transform tr={} quat(x,y,z,w)={q:?}",
                    v3u([t[0], t[1], t[2]])
                );
            }
            for l in chunk_lines.iter().take(12) {
                println!("{l}");
            }
            if chunk_lines.len() > 12 {
                println!("{pad}    ... {} more chunks", chunk_lines.len() - 12);
            }
        }
        "bhkBoxShape" => {
            let _material = r.u32();
            let radius = r.f32();
            r.skip(8);
            let dims = r.v3();
            println!(
                "{pad}#{idx} {ty}: half_extents={} radius={}",
                v3u(dims),
                units(radius)
            );
        }
        "bhkSphereShape" => {
            let _material = r.u32();
            let radius = r.f32();
            println!("{pad}#{idx} {ty}: radius={}", units(radius));
        }
        "bhkCapsuleShape" => {
            let _material = r.u32();
            let radius = r.f32();
            r.skip(8);
            let p1 = r.v3();
            let r1 = r.f32();
            let p2 = r.v3();
            let r2 = r.f32();
            println!(
                "{pad}#{idx} {ty}: radius={} p1={} r1={} p2={} r2={}",
                units(radius),
                v3u(p1),
                units(r1),
                v3u(p2),
                units(r2)
            );
        }
        "bhkConvexVerticesShape" => {
            let _material = r.u32();
            let radius = r.f32();
            r.skip(24);
            let nv = r.u32();
            let mut mn = [f32::MAX; 3];
            let mut mx = [f32::MIN; 3];
            for _ in 0..nv {
                let v = r.v4();
                for a in 0..3 {
                    mn[a] = mn[a].min(v[a]);
                    mx[a] = mx[a].max(v[a]);
                }
            }
            let nn = r.u32();
            println!(
                "{pad}#{idx} {ty}: verts={nv} normals={nn} radius={} aabb {} .. {}",
                units(radius),
                v3u(mn),
                v3u(mx)
            );
        }
        "bhkListShape" => {
            let n = r.u32();
            let mut subs = Vec::new();
            for _ in 0..n {
                subs.push(r.i32());
            }
            println!("{pad}#{idx} {ty}: {n} sub-shapes {subs:?}");
            for s in subs {
                describe_shape(nif, s, depth + 1);
            }
        }
        "bhkConvexTransformShape" | "bhkTransformShape" => {
            let shape = r.i32();
            let _material = r.u32();
            let radius = r.f32();
            r.skip(8);
            let mut m = [0f32; 16];
            for v in m.iter_mut() {
                *v = r.f32();
            }
            println!(
                "{pad}#{idx} {ty}: shape=#{shape} radius={} matrix44(file order)={m:?}",
                units(radius)
            );
            describe_shape(nif, shape, depth + 1);
        }
        other => {
            println!("{pad}#{idx} {other}: {} raw bytes (not decoded)", raw.len());
        }
    }
}

fn describe_rigid_body(nif: &NifFile, idx: i32, uv2: u32) {
    let Some((ty, raw)) = raw_of(nif, idx) else {
        println!("    body #{idx}: <not an Other block>");
        return;
    };
    let mut r = Rd::new(raw);
    // bhkWorldObject prefix
    let shape = r.i32();
    let layer = r.u8();
    let _flags_part = r.u8();
    let _group = r.u16();
    r.skip(4); // unused 1
    let _broad = r.u8();
    r.skip(3); // unused 2
    r.skip(12); // cinfo property
    // bhkRigidBody
    let _resp = r.u8();
    r.skip(1);
    let _delay = r.u16();
    let _unk1 = r.u32();
    r.skip(4); // filter copy
    r.skip(4); // unused 3
    if uv2 > 34 {
        let _unk2 = r.u32();
    }
    let _resp2 = r.u8();
    r.skip(1);
    let _delay2 = r.u16();
    if uv2 <= 34 {
        let _unk2 = r.u32();
    }
    let t = r.v4();
    let q = r.v4();
    let _lin = r.v4();
    let _ang = r.v4();
    r.skip(48); // inertia
    let center = r.v4();
    let mass = r.f32();
    // Motion type etc. come after damping/friction fields; read the ones we
    // can reach reliably for SSE (uv2 > 34): lin damp, ang damp, time, grav,
    // friction, rolling, restitution, maxlin, maxang, pen depth, then motion.
    for _ in 0..10 {
        let _ = r.f32();
    }
    let motion = r.u8();
    println!(
        "    body #{idx} {ty}: shape=#{shape} layer={layer} mass={mass} motion_type={motion} translation={} quat(x,y,z,w)={q:?} |q|={:.4} center={}",
        v3u([t[0], t[1], t[2]]),
        (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt(),
        v3u([center[0], center[1], center[2]])
    );
    describe_shape(nif, shape, 0);
}

fn describe_file(path: &Path) {
    println!("=== {}", path.display());
    let nif = match NifFile::from_file(path) {
        Ok(n) => n,
        Err(e) => {
            println!("  parse error: {e}");
            return;
        }
    };
    println!(
        "  version={:#x} uv={} uv2={} blocks={}",
        nif.version,
        nif.user_version,
        nif.user_version_2,
        nif.blocks.len()
    );
    let mut hist: BTreeMap<&str, usize> = BTreeMap::new();
    for i in 0..nif.blocks.len() {
        *hist
            .entry(nif.block_type_name(i).unwrap_or("?"))
            .or_default() += 1;
    }
    println!("  block types: {hist:?}");

    // Visual geometry: per-shape local AABB + total tris (shape-local, no
    // node transforms -- enough to compare scale with the collision bounds).
    let mut tris = 0usize;
    let mut mn = [f32::MAX; 3];
    let mut mx = [f32::MIN; 3];
    let mut shapes = 0usize;
    let mut skinned = 0usize;
    for (bi, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Shape(s) = b else {
            continue;
        };
        if s.verts.is_empty() {
            continue;
        }
        if nif
            .block_type_name(bi)
            .is_some_and(|t| t == "NiTriShapeData" || t == "NiTriStripsData")
        {
            continue;
        }
        shapes += 1;
        if s.skin_ref >= 0 {
            skinned += 1;
        }
        tris += s.tris.len();
        for v in &s.verts {
            let w = [
                v[0] * s.scale + s.translation[0],
                v[1] * s.scale + s.translation[1],
                v[2] * s.scale + s.translation[2],
            ];
            for a in 0..3 {
                mn[a] = mn[a].min(w[a]);
                mx[a] = mx[a].max(w[a]);
            }
        }
    }
    println!(
        "  visual: shapes={shapes} skinned={skinned} tris={tris} aabb(shape translation only, units)=({:.1},{:.1},{:.1})..({:.1},{:.1},{:.1})",
        mn[0], mn[1], mn[2], mx[0], mx[1], mx[2]
    );

    // Collision objects.
    for (i, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Other { block_type, raw } = b else {
            continue;
        };
        if block_type != "bhkCollisionObject"
            && block_type != "bhkSPCollisionObject"
            && block_type != "bhkBlendCollisionObject"
        {
            continue;
        }
        let mut r = Rd::new(raw);
        let target = r.i32();
        let flags = r.u16();
        let body = r.i32();
        let target_name = match target {
            t if t >= 0 => match nif.block(t as usize) {
                Some(NifBlock::Node(n)) => format!("node '{}'", n.name),
                Some(NifBlock::Shape(s)) => format!("shape '{}'", s.name),
                _ => "?".to_string(),
            },
            _ => "none".to_string(),
        };
        println!(
            "  collision #{i} {block_type}: target=#{target} ({target_name}) flags={flags:#x} body=#{body}"
        );
        describe_rigid_body(&nif, body, nif.user_version_2);
    }
}

/// One-line-per-file summary over a directory tree (`--dir <root>`): what
/// collision kind each NIF carries, how its collision triangle count compares
/// with its visual one, and whether the rigid body is transformed (`bhkRigidBodyT`
/// with a non-identity transform -- the case where collision space != root space).
fn summarize_dir(root: &Path) {
    #[derive(Default)]
    struct Agg {
        files: usize,
        parse_err: usize,
        no_collision: usize,
        compressed: usize,
        convex_or_box: usize,
        list: usize,
        other_shape: usize,
        rigid_body_t: usize,
        skinned: usize,
        vis_tris: usize,
        coll_tris: usize,
        multi_collision: usize,
    }
    let mut agg = Agg::default();
    let mut stack = vec![root.to_path_buf()];
    println!("file\tvis_tris\tcoll_kind\tcoll_tris\tbody\tbodyT_nonidentity");
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("nif")) {
                continue;
            }
            agg.files += 1;
            let nif = match NifFile::from_file(&p) {
                Ok(n) => n,
                Err(_) => {
                    agg.parse_err += 1;
                    continue;
                }
            };
            let mut vis = 0usize;
            let mut skinned = false;
            for (bi, b) in nif.blocks.iter().enumerate() {
                if let NifBlock::Shape(s) = b
                    && !nif
                        .block_type_name(bi)
                        .is_some_and(|t| t == "NiTriShapeData" || t == "NiTriStripsData")
                {
                    vis += s.tris.len();
                    skinned |= s.skin_ref >= 0;
                }
            }
            if skinned {
                agg.skinned += 1;
            }
            agg.vis_tris += vis;
            let mut kinds: Vec<&str> = Vec::new();
            let mut coll_tris = 0usize;
            let mut body_ty = "none";
            let mut body_t_nonidentity = false;
            let mut ncoll = 0usize;
            for (i, b) in nif.blocks.iter().enumerate() {
                let NifBlock::Other { block_type, raw } = b else {
                    continue;
                };
                match block_type.as_str() {
                    "bhkCompressedMeshShapeData" => {
                        kinds.push("compressed");
                        coll_tris += cmsd_tris(raw);
                    }
                    "bhkConvexVerticesShape"
                    | "bhkBoxShape"
                    | "bhkSphereShape"
                    | "bhkCapsuleShape"
                    | "bhkCylinderShape" => kinds.push("convex"),
                    "bhkListShape" => kinds.push("list"),
                    "bhkPackedNiTriStripsShape" | "bhkNiTriStripsShape" => kinds.push("other"),
                    "bhkCollisionObject" | "bhkSPCollisionObject" | "bhkBlendCollisionObject" => {
                        ncoll += 1;
                        let _ = i;
                    }
                    "bhkRigidBody" => body_ty = "bhkRigidBody",
                    "bhkRigidBodyT" => {
                        body_ty = "bhkRigidBodyT";
                        let mut r = Rd::new(raw);
                        r.skip(28 + 24);
                        if nif.user_version_2 <= 34 {
                            r.skip(4);
                        }
                        let t = r.v4();
                        let q = r.v4();
                        let tn = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
                        if tn > 1e-4 || (q[3].abs() - 1.0).abs() > 1e-4 {
                            body_t_nonidentity = true;
                        }
                    }
                    _ => {}
                }
            }
            if ncoll > 1 {
                agg.multi_collision += 1;
            }
            let kind = if kinds.contains(&"compressed") {
                agg.compressed += 1;
                "compressed"
            } else if kinds.contains(&"list") {
                agg.list += 1;
                "list"
            } else if kinds.contains(&"convex") {
                agg.convex_or_box += 1;
                "convex"
            } else if kinds.contains(&"other") {
                agg.other_shape += 1;
                "other"
            } else {
                agg.no_collision += 1;
                "none"
            };
            agg.coll_tris += coll_tris;
            if body_t_nonidentity {
                agg.rigid_body_t += 1;
            }
            println!(
                "{}\t{vis}\t{kind}\t{coll_tris}\t{body_ty}\t{body_t_nonidentity}",
                p.strip_prefix(root).unwrap_or(&p).display()
            );
        }
    }
    println!(
        "SUMMARY files={} parse_err={} none={} compressed={} convex={} list={} other={} bodyT_nonidentity={} skinned={} multi_collision={} vis_tris={} coll_tris={}",
        agg.files,
        agg.parse_err,
        agg.no_collision,
        agg.compressed,
        agg.convex_or_box,
        agg.list,
        agg.other_shape,
        agg.rigid_body_t,
        agg.skinned,
        agg.multi_collision,
        agg.vis_tris,
        agg.coll_tris
    );
}

/// Triangle count of one `bhkCompressedMeshShapeData` body (big tris + every
/// chunk's strips and lists).
fn cmsd_tris(raw: &[u8]) -> usize {
    let mut r = Rd::new(raw);
    r.skip(16 + 4 + 32 + 2);
    for _ in 0..3 {
        let n = r.u32();
        r.skip(n as usize * 4);
    }
    let n = r.u32();
    r.skip(n as usize * 8);
    r.skip(4);
    let n = r.u32();
    r.skip(n as usize * 32);
    let n = r.u32();
    r.skip(n as usize * 16);
    let nbigtri = r.u32() as usize;
    r.skip(nbigtri * 12);
    let nchunks = r.u32();
    let mut tris = nbigtri;
    for _ in 0..nchunks {
        r.skip(16 + 4 + 2 + 2);
        let nv = r.u32() as usize;
        r.skip(nv * 2);
        let ni = r.u32() as usize;
        r.skip(ni * 2);
        let ns = r.u32() as usize;
        let mut strip_idx = 0usize;
        for _ in 0..ns {
            let len = r.u16() as usize;
            strip_idx += len;
            tris += len.saturating_sub(2);
        }
        let nw = r.u32() as usize;
        r.skip(nw * 2);
        tris += ni.saturating_sub(strip_idx) / 3;
    }
    tris
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: occ_probe <nif path> [<nif path>...] | occ_probe --dir <root>");
        std::process::exit(2);
    }
    if args[0] == "--dir" {
        for d in &args[1..] {
            summarize_dir(Path::new(d));
        }
        return;
    }
    for a in &args {
        describe_file(Path::new(a));
    }
}
