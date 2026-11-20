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
