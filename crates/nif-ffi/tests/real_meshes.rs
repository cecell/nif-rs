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
            let rotated = si.bone_refs.iter().any(|&r| match nif.block(r.max(0) as usize) {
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
