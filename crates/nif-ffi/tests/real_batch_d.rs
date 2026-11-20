//! Batch D against the live Data folder (`#[ignore]`d):
//! `cargo test -p nif-ffi --release --test real_batch_d -- --ignored --nocapture`

use std::path::PathBuf;

use nif_ffi::intersect::{Placement, intersect};
use nif_ffi::vbo::*;
use serde_json::Value;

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

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}

fn check(v: &Vbo, path: &std::path::Path) -> usize {
    assert_eq!(
        v.layout["blob_len"].as_u64().unwrap() as usize,
        v.blob.len()
    );
    let mut n = 0;
    for s in v.layout["shapes"].as_array().unwrap() {
        let g = |k: &str| s[k].as_u64().unwrap() as usize;
        let (vo, vc, stride, io, ic) = (
            g("vertex_offset"),
            g("vertex_count"),
            g("stride"),
            g("index_offset"),
            g("index_count"),
        );
        let u16s = s["index_format"] == "u16";
        let isz = if u16s { 2 } else { 4 };
        assert!(vo % 4 == 0 && io % 4 == 0, "{path:?}: alignment {s}");
        assert!(vo + vc * stride <= io, "{path:?}: vertex bytes overrun {s}");
        assert!(
            io + ic * isz <= v.blob.len(),
            "{path:?}: index bytes overrun {s}"
        );
        for a in s["attributes"].as_array().unwrap() {
            assert!(
                a["offset"].as_u64().unwrap() as usize + 4 <= stride,
                "{path:?}: attribute {a}"
            );
        }
        for i in 0..ic {
            let ix = if u16s {
                u16_at(&v.blob, io + 2 * i) as usize
            } else {
                u32_at(&v.blob, io + 4 * i) as usize
            };
            assert!(ix < vc, "{path:?}: index {ix} >= {vc}");
        }
        // positions finite
        for i in 0..vc {
            for k in 0..3 {
                let f =
                    f32::from_le_bytes(v.blob[vo + i * stride + 4 * k..][..4].try_into().unwrap());
                assert!(f.is_finite(), "{path:?}: non-finite position");
            }
        }
        n += 1;
    }
    n
}

#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_vbo_sweep() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let want: usize = std::env::var("NIF_SWEEP_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2000);
    let step = (files.len() / want.max(1)).max(1);
    let all = VBO_NORMAL | VBO_UV | VBO_COLOR | VBO_TANGENT | VBO_BITANGENT;
    let (mut meshes, mut shapes, mut verts, mut errs, mut skinned_shapes) = (0, 0, 0usize, 0, 0);
    let mut err_classes = std::collections::BTreeMap::<String, usize>::new();
    for p in files.iter().step_by(step).take(want) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let modes = [
            all | VBO_INDEX_U16,
            all | VBO_NO_TRANSFORM,
            all | VBO_BIND_SKIN,
            0,
        ];
        for (mi, flags) in modes.into_iter().enumerate() {
            match vbo(&bytes, flags) {
                Ok(v) => {
                    let n = check(&v, p);
                    if mi == 0 {
                        meshes += 1;
                        shapes += n;
                        for s in v.layout["shapes"].as_array().unwrap() {
                            verts += s["vertex_count"].as_u64().unwrap() as usize;
                            skinned_shapes += usize::from(s["skinned"] == true);
                        }
                    }
                }
                Err(e) => {
                    if mi == 0 {
                        errs += 1;
                    }
                    *err_classes
                        .entry(format!(
                            "code {}: {}",
                            e.code,
                            e.message.chars().take(60).collect::<String>()
                        ))
                        .or_default() += 1;
                }
            }
        }
    }
    eprintln!(
        "vbo sweep: {meshes} meshes ok, {errs} errors, {shapes} shapes ({skinned_shapes} skinned), {verts} vertices"
    );
    for (k, n) in &err_classes {
        eprintln!("  {n:5} x {k}");
    }
    assert!(meshes > 0);
}

fn f32_at(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// Review of Batch D item 6, over a sample of loose meshes:
/// - default-placement positions give exactly BOUNDS' per-shape AABB;
/// - rotated normals / tangents / bitangents are unit length;
/// - which stored field follows the UV derivative: per triangle, dP/du and
///   dP/dv from positions + UVs, against the vertex-averaged attributes.
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_vbo_attribute_checks() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let want: usize = std::env::var("NIF_SWEEP_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1000);
    let step = (files.len() / want.max(1)).max(1);
    let all = VBO_NORMAL | VBO_UV | VBO_TANGENT | VBO_BITANGENT;
    let (mut shapes, mut aabb_bad, mut nonunit, mut dirs) = (0usize, 0usize, 0usize, 0usize);
    // [tangent~dPdu, tangent~dPdv, bitangent~dPdu, bitangent~dPdv], |cos| > 0.9
    let mut follow = [0usize; 4];
    // signs when they follow: [bitangent.dPdu +, -, tangent.dPdv +, -]
    let mut sign = [0usize; 4];
    let mut tris_seen = 0usize;
    for p in files.iter().step_by(step).take(want) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let (Ok(v), Ok(ins)) = (
            vbo(&bytes, all),
            nif_ffi::inspect::inspect(&bytes, nif_ffi::inspect::WHAT_BOUNDS),
        ) else {
            continue;
        };
        let bshapes = ins["bounds"]["shapes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for s in v.layout["shapes"].as_array().unwrap() {
            shapes += 1;
            let g = |k: &str| s[k].as_u64().unwrap() as usize;
            let (vo, vc, stride, io, ic) = (
                g("vertex_offset"),
                g("vertex_count"),
                g("stride"),
                g("index_offset"),
                g("index_count"),
            );
            let attrs = s["attributes"].as_array().unwrap();
            let off = |n: &str| {
                attrs
                    .iter()
                    .find(|a| a["name"] == n && a["present"] == true)
                    .map(|a| a["offset"].as_u64().unwrap() as usize)
            };
            let v3 = |i: usize, o: usize| {
                [0, 1, 2].map(|k| f64::from(f32_at(&v.blob, vo + i * stride + o + 4 * k)))
            };
            // 1. AABB vs BOUNDS
            let mut mn = [f64::INFINITY; 3];
            let mut mx = [f64::NEG_INFINITY; 3];
            for i in 0..vc {
                let q = v3(i, 0);
                for k in 0..3 {
                    mn[k] = mn[k].min(q[k]);
                    mx[k] = mx[k].max(q[k]);
                }
            }
            let b = bshapes.iter().find(|x| x["block"] == s["block"]);
            let ok = b.is_some_and(|b| {
                (0..3).all(|k| {
                    let (bm, bx) = (
                        b["aabb"]["min"][k].as_f64().unwrap_or(f64::NAN),
                        b["aabb"]["max"][k].as_f64().unwrap_or(f64::NAN),
                    );
                    (bm - mn[k]).abs() <= 1e-3 * (1.0 + bm.abs())
                        && (bx - mx[k]).abs() <= 1e-3 * (1.0 + bx.abs())
                })
            });
            if !ok && vc > 0 {
                aabb_bad += 1;
                if aabb_bad <= 5 {
                    eprintln!(
                        "AABB mismatch {p:?} {} vs {:?}",
                        s["name"],
                        b.map(|b| &b["aabb"])
                    );
                }
            }
            // 2. unit directions
            for name in ["normal", "tangent", "bitangent"] {
                if let Some(o) = off(name) {
                    for i in 0..vc {
                        let d = v3(i, o);
                        let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                        dirs += 1;
                        if (l - 1.0).abs() > 1e-3 && l > 1e-9 {
                            nonunit += 1;
                            if nonunit <= 3 {
                                eprintln!(
                                    "non-unit {name} |{l}| {p:?} {} placement {} skinned {}",
                                    s["name"], s["placement"], s["skinned"]
                                );
                            }
                        }
                    }
                }
            }
            // 3. tangent frame vs UV derivatives
            let (Some(ou), Some(ot), Some(ob)) = (off("uv"), off("tangent"), off("bitangent"))
            else {
                continue;
            };
            let uv = |i: usize| {
                let o = vo + i * stride + ou;
                [
                    f64::from(f32_at(&v.blob, o)),
                    f64::from(f32_at(&v.blob, o + 4)),
                ]
            };
            let idx = |k: usize| {
                u32::from_le_bytes(v.blob[io + 4 * k..io + 4 * k + 4].try_into().unwrap()) as usize
            };
            for t in (0..ic / 3).step_by(7) {
                let (i0, i1, i2) = (idx(3 * t), idx(3 * t + 1), idx(3 * t + 2));
                let (p0, p1, p2) = (v3(i0, 0), v3(i1, 0), v3(i2, 0));
                let (u0, u1, u2) = (uv(i0), uv(i1), uv(i2));
                let e1 = [0, 1, 2].map(|k| p1[k] - p0[k]);
                let e2 = [0, 1, 2].map(|k| p2[k] - p0[k]);
                let (du1, dv1, du2, dv2) =
                    (u1[0] - u0[0], u1[1] - u0[1], u2[0] - u0[0], u2[1] - u0[1]);
                let det = du1 * dv2 - du2 * dv1;
                if det.abs() < 1e-8 {
                    continue;
                }
                let dpdu = [0, 1, 2].map(|k| (e1[k] * dv2 - e2[k] * dv1) / det);
                let dpdv = [0, 1, 2].map(|k| (e2[k] * du1 - e1[k] * du2) / det);
                let avg = |o: usize| {
                    let (a, b, c) = (v3(i0, o), v3(i1, o), v3(i2, o));
                    [0, 1, 2].map(|k| a[k] + b[k] + c[k])
                };
                let cos = |a: [f64; 3], b: [f64; 3]| {
                    let d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
                    let l = (a.iter().map(|x| x * x).sum::<f64>()
                        * b.iter().map(|x| x * x).sum::<f64>())
                    .sqrt();
                    if l > 1e-12 { d / l } else { 0.0 }
                };
                let (ta, ba) = (avg(ot), avg(ob));
                tris_seen += 1;
                for (k, (a, d)) in [(ta, dpdu), (ta, dpdv), (ba, dpdu), (ba, dpdv)]
                    .into_iter()
                    .enumerate()
                {
                    if cos(a, d).abs() > 0.9 {
                        follow[k] += 1;
                    }
                }
                let c = cos(ba, dpdu);
                if c.abs() > 0.9 {
                    sign[usize::from(c < 0.0)] += 1;
                }
                let c = cos(ta, dpdv);
                if c.abs() > 0.9 {
                    sign[2 + usize::from(c < 0.0)] += 1;
                }
            }
        }
    }
    eprintln!(
        "{shapes} shapes; AABB vs BOUNDS mismatches: {aabb_bad}; non-unit directions {nonunit} of {dirs}"
    );
    eprintln!(
        "{tris_seen} textured triangles: |cos| > 0.9 -- tangent~dP/du {} tangent~dP/dv {} bitangent~dP/du {} bitangent~dP/dv {}; bitangent.dP/du sign + {} - {}; tangent.dP/dv sign + {} - {}",
        follow[0], follow[1], follow[2], follow[3], sign[0], sign[1], sign[2], sign[3]
    );
    assert_eq!(aabb_bad, 0);
    assert_eq!(nonunit, 0);
}

const ID: Placement = Placement {
    pos: [0.0; 3],
    rot: [0.0; 3],
    scale: 0.0,
};

fn volume(bytes: &[u8], opts: &str) -> Option<f64> {
    intersect(bytes, &ID, bytes, &ID, opts).ok()?["volume_a"].as_f64()
}

/// Review of Batch D item 2: how should a multi-shape mesh be solidified?
/// For loose architecture meshes with 2+ opaque visual shapes and solid-layer
/// collision, compare each mode's visual volume with the collision volume
/// (collision is authored as closed hulls round the same object, so it is the
/// best reference real data offers).
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_solidify_modes() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let want: usize = std::env::var("NIF_SWEEP_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let modes = ["per_shape", "union", "hybrid"];
    // ratios[mode] = visual / collision
    let mut ratios: Vec<Vec<f64>> = vec![Vec::new(); 3];
    let mut shown = 0;
    let mut used = 0;
    for p in files.iter().filter(|p| {
        let s = p.to_string_lossy().to_ascii_lowercase();
        s.contains("\\architecture\\") || s.contains("/architecture/")
    }) {
        if used >= want {
            break;
        }
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        if bytes.len() > 4_000_000 {
            continue;
        }
        let Ok(v) = vbo(&bytes, 0) else { continue };
        let shapes = v.layout["shapes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["hidden"] == false && s["index_count"].as_u64().unwrap_or(0) > 0)
            .count();
        if shapes < 2 {
            continue;
        }
        let Ok(c) = intersect(&bytes, &ID, &bytes, &ID, r#"{"geometry":"collision"}"#) else {
            continue;
        };
        if c["notes"].as_array().is_some_and(|n| {
            n.iter()
                .any(|x| x.as_str().unwrap_or("").contains("no solid"))
        }) {
            continue;
        }
        let Some(cv) = c["volume_a"].as_f64().filter(|v| *v > 0.0) else {
            continue;
        };
        let vols: Vec<f64> = modes
            .iter()
            .map(|m| volume(&bytes, &format!(r#"{{"solidify":"{m}"}}"#)).unwrap_or(0.0))
            .collect();
        used += 1;
        for k in 0..3 {
            ratios[k].push(vols[k] / cv);
        }
        if shown < 25 && (vols[0] - vols[1]).abs() > 0.05 * cv {
            shown += 1;
            eprintln!(
                "  {:60} shapes {shapes:2} coll {cv:12.0}  per_shape {:5.2} union {:5.2} hybrid {:5.2}",
                p.strip_prefix(std::env::var("SKYRIM_DATA_PATH").unwrap())
                    .unwrap_or(p)
                    .display(),
                vols[0] / cv,
                vols[1] / cv,
                vols[2] / cv
            );
        }
    }
    eprintln!("{used} multi-shape architecture meshes with solid collision");
    for (k, m) in modes.iter().enumerate() {
        let r = &mut ratios[k];
        r.sort_by(f64::total_cmp);
        let q = |f: f64| {
            r.get(((r.len() as f64 - 1.0) * f).round() as usize)
                .copied()
        };
        let lost = r.iter().filter(|x| **x < 0.25).count();
        let zero = r.iter().filter(|x| **x == 0.0).count();
        let big = r.iter().filter(|x| **x > 4.0).count();
        eprintln!(
            "  {m:9}: visual/collision p10 {:.2} median {:.2} p90 {:.2}; < 0.25: {lost}, = 0: {zero}, > 4: {big}",
            q(0.1).unwrap_or(f64::NAN),
            q(0.5).unwrap_or(f64::NAN),
            q(0.9).unwrap_or(f64::NAN)
        );
    }
    assert!(used > 0);
}

/// Review of Batch D item 4: the heaviest `surfaces_touch` workloads real
/// meshes produce. The biggest meshes of a sample, each against itself shrunk
/// 2% about its centre (nested, never touching: the broad phase's worst case)
/// and against the next biggest at the same spot.
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_touch_worst_pairs() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let step = (files.len() / 3000).max(1);
    let mut big: Vec<(usize, PathBuf)> = Vec::new();
    for p in files.iter().step_by(step) {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let Ok(v) = vbo(&bytes, 0) else { continue };
        let tris: usize = v.layout["shapes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["index_count"].as_u64().unwrap_or(0) as usize / 3)
            .sum();
        big.push((tris, p.clone()));
    }
    big.sort_by(|a, b| b.0.cmp(&a.0));
    big.truncate(4);
    for (i, (n, p)) in big.iter().enumerate() {
        let a = std::fs::read(p).unwrap();
        let r = intersect(&a, &ID, &a, &ID, "").unwrap();
        let (mn, mx) = (&r["world_aabb_a"]["min"], &r["world_aabb_a"]["max"]);
        let c: Vec<f32> = (0..3)
            .map(|k| ((mn[k].as_f64().unwrap() + mx[k].as_f64().unwrap()) / 2.0) as f32)
            .collect();
        let s = 0.98f32;
        let shrunk = Placement {
            pos: [c[0] * (1.0 - s), c[1] * (1.0 - s), c[2] * (1.0 - s)],
            rot: [0.0; 3],
            scale: s,
        };
        let t0 = std::time::Instant::now();
        let r = intersect(&a, &ID, &a, &shrunk, "").unwrap();
        eprintln!(
            "  {n:7} tris {:?}\n      vs itself shrunk 2%: touch {} capped {} pairs {} in {:?}",
            p.file_name().unwrap(),
            r["surfaces_touch"],
            r["surfaces_touch_capped"],
            r["tri_pairs_tested"],
            t0.elapsed()
        );
        if let Some((m, q)) = big.get(i + 1) {
            let b = std::fs::read(q).unwrap();
            let t0 = std::time::Instant::now();
            let r = intersect(&a, &ID, &b, &ID, "").unwrap();
            eprintln!(
                "      vs {:?} ({m} tris) at the origin: touch {} capped {} pairs {} in {:?}",
                q.file_name().unwrap(),
                r["surfaces_touch"],
                r["surfaces_touch_capped"],
                r["tri_pairs_tested"],
                t0.elapsed()
            );
        }
    }
}

fn find(files: &[PathBuf], needle: &str, max_len: u64) -> Option<PathBuf> {
    files
        .iter()
        .filter(|p| {
            let s = p.to_string_lossy().to_ascii_lowercase();
            s.contains("furniture") && s.contains(needle) && !s.contains("marker")
        })
        .find(|p| {
            std::fs::metadata(p)
                .map(|m| m.len() < max_len)
                .unwrap_or(false)
        })
        .cloned()
}

#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn real_intersect_table_and_chair() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let (Some(t), Some(c)) = (
        find(&files, "table", 200_000),
        find(&files, "chair", 200_000),
    ) else {
        eprintln!("SKIP: no loose table / chair");
        return;
    };
    eprintln!("table {t:?}\nchair {c:?}");
    let (tb, cb) = (std::fs::read(&t).unwrap(), std::fs::read(&c).unwrap());
    let place = |x: f32| Placement {
        pos: [x, 0.0, 0.0],
        rot: [0.0, 0.0, 0.0],
        scale: 0.0,
    };
    for x in [0.0f32, 40.0, 80.0, 400.0] {
        let t0 = std::time::Instant::now();
        let r: Value = intersect(&tb, &place(0.0), &cb, &place(x), r#"{"geometry":"both"}"#)
            .expect("intersect");
        for g in ["visual", "collision"] {
            let v = &r[g];
            eprintln!(
                "  chair at x={x:5}: {g:9} intersects={} touch={} vol_t={:.0} vol_c={:.0} overlap={:.0} t_in_c={} c_in_t={} voxel={} ({:?})",
                v["intersects"],
                v["surfaces_touch"],
                v["volume_a"].as_f64().unwrap_or(f64::NAN),
                v["volume_b"].as_f64().unwrap_or(f64::NAN),
                v["overlap_volume"].as_f64().unwrap_or(f64::NAN),
                v["pct_a_inside_b"],
                v["pct_b_inside_a"],
                v["voxel_size"],
                t0.elapsed()
            );
        }
    }
    // Rotating the chair 90 degrees about Z, same spot, must keep its own volume.
    let rot = Placement {
        pos: [0.0; 3],
        rot: [0.0, 0.0, std::f32::consts::FRAC_PI_2],
        scale: 0.0,
    };
    let r = intersect(
        &cb,
        &Placement {
            pos: [0.0; 3],
            rot: [0.0; 3],
            scale: 0.0,
        },
        &cb,
        &rot,
        "",
    )
    .unwrap();
    eprintln!(
        "chair vs itself turned 90: vol {} overlap {} pct {}",
        r["volume_a"], r["overlap_volume"], r["pct_a_inside_b"]
    );
}
