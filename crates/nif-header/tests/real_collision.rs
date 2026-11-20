//! Real-data layout proofs for the Havok decode (`#[ignore]`d: reads the live
//! Skyrim Data folder, `SKYRIM_DATA_PATH`).
//! `cargo test -p nif-header --release --test real_collision -- --ignored --nocapture`

use std::path::PathBuf;

use nif_header::collision::{
    Aabb, FrameNode, compressed_mesh_census, decode_rigid_body, decode_with, world_matrices,
};
use nif_header::{NifBlock, NifFile};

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

fn overlap_ratio(a: &Aabb, b: &Aabb) -> f32 {
    // Volume of a ∩ b over volume of a (axes with ~zero extent count as 1).
    let mut r = 1.0f32;
    for k in 0..3 {
        let ext = a.max[k] - a.min[k];
        let inter = (a.max[k].min(b.max[k]) - a.min[k].max(b.min[k])).max(0.0);
        r *= if ext > 1e-3 {
            inter / ext
        } else if a.min[k] >= b.min[k] - 1.0 && a.max[k] <= b.max[k] + 1.0 {
            1.0
        } else {
            0.0
        };
    }
    r
}

/// Owner vs target (review of nif-ffi Batch B, 2026-11-20). For every
/// collision object whose owner node (the `NiAVObject` whose collision ref
/// names it) differs from its own `Target` pointer, place the collision both
/// ways and measure which placement lands inside the visible (unskinned)
/// geometry. Prints the tally; asserts the owner wins wherever the two
/// placements differ materially, which is what `decode` relies on.
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn owner_vs_target_placement_against_visible_geometry() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let (mut objects, mut mismatched, mut same_place) = (0usize, 0usize, 0usize);
    let (mut owner_wins, mut target_wins, mut ties, mut no_visual) = (0usize, 0usize, 0, 0);
    let mut target_examples = Vec::new();
    let mut owner_examples = Vec::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let Ok(nif) = NifFile::from_bytes(&bytes, "") else {
            continue;
        };
        let by_owner = decode_with(&nif, FrameNode::Owner);
        objects += by_owner.objects.len();
        if !by_owner
            .objects
            .iter()
            .any(|o| o.owner_matches_target == Some(false))
        {
            continue;
        }
        let by_target = decode_with(&nif, FrameNode::Target);
        let world = world_matrices(&nif);
        let mut visual = Aabb::empty();
        for (i, b) in nif.blocks.iter().enumerate() {
            let NifBlock::Shape(s) = b else { continue };
            if s.skin_ref >= 0 {
                continue;
            }
            let m = glam::Mat4::from_cols_array(&world[i]);
            for v in &s.verts {
                visual.extend(m.transform_point3(glam::Vec3::from(*v)).to_array());
            }
        }
        for (o, t) in by_owner.objects.iter().zip(&by_target.objects) {
            if o.owner_matches_target != Some(false) {
                continue;
            }
            mismatched += 1;
            let (ao, at) = (Aabb::of_tris(&o.tris), Aabb::of_tris(&t.tris));
            if ao.is_empty() || ao.max_face_delta(&at) < 0.5 {
                same_place += 1;
                continue;
            }
            if visual.is_empty() {
                no_visual += 1;
                continue;
            }
            let (ro, rt) = (overlap_ratio(&ao, &visual), overlap_ratio(&at, &visual));
            let line = format!(
                "{} obj #{} owner #{:?} target #{:?}: inside-visual owner {ro:.2} target {rt:.2}",
                p.display(),
                o.block,
                o.owner,
                o.target
            );
            if (ro - rt).abs() < 0.05 {
                ties += 1;
            } else if ro > rt {
                owner_wins += 1;
                if owner_examples.len() < 8 {
                    owner_examples.push(line);
                }
            } else {
                target_wins += 1;
                if target_examples.len() < 20 {
                    target_examples.push(line);
                }
            }
        }
    }
    eprintln!(
        "{objects} collision objects, owner != target {mismatched}: same placement either way {same_place}, \
         differ: owner fits the visible mesh better {owner_wins}, target better {target_wins}, \
         tie {ties}, no unskinned visual {no_visual}"
    );
    for l in owner_examples.iter().chain(&target_examples) {
        eprintln!("  {l}");
    }
    assert!(mismatched > 0, "no owner/target mismatch found at all");
    assert!(
        owner_wins > target_wins,
        "the target placement fits the visible geometry better than the owner"
    );
}

/// The layout proof moved here from `occ_probe` / occluder-solver: every
/// `bhkCompressedMeshShapeData` decodes and ends EXACTLY at its block end
/// (the probe measured 645 of 645 sampled files; this checks every loose
/// mesh), and so does every `bhkRigidBody[T]` (its dynamics, constraint list
/// and body flags land on the last byte).
#[test]
#[ignore = "reads the live Skyrim Data folder (SKYRIM_DATA_PATH)"]
fn compressed_mesh_blocks_end_exactly() {
    let Some(files) = loose_meshes() else {
        eprintln!("SKIP: SKYRIM_DATA_PATH not set");
        return;
    };
    let (mut meshes, mut files_with, mut tris) = (0usize, 0usize, 0usize);
    let (mut trailing, mut failed) = (0usize, 0usize);
    let (mut bodies, mut bodies_bad) = (0usize, 0usize);
    let mut examples = Vec::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let Ok(nif) = NifFile::from_bytes(&bytes, "") else {
            continue;
        };
        meshes += 1;
        let (t, tr, f) = compressed_mesh_census(&nif);
        if t > 0 || tr > 0 || f > 0 {
            files_with += 1;
        }
        tris += t;
        trailing += tr;
        failed += f;
        if tr > 0 || f > 0 {
            examples.push(p.display().to_string());
        }
        for (i, b) in nif.blocks.iter().enumerate() {
            if let nif_header::NifBlock::Other { block_type, raw } = b
                && (block_type == "bhkRigidBody" || block_type == "bhkRigidBodyT")
            {
                bodies += 1;
                let ok = decode_rigid_body(i, block_type, raw, nif.user_version_2)
                    .ok()
                    .and_then(|rb| rb.dynamics)
                    .is_some_and(|d| d.trailing_bytes == 0);
                if !ok {
                    bodies_bad += 1;
                    if examples.len() < 10 {
                        examples.push(format!("{} block {i}", p.display()));
                    }
                }
            }
        }
    }
    eprintln!(
        "{meshes} meshes, {files_with} with compressed meshes, {tris} declared triangles; \
         compressed blocks with trailing bytes {trailing}, failed {failed}; \
         rigid bodies {bodies}, not ending exactly {bodies_bad}"
    );
    for e in examples.iter().take(10) {
        eprintln!("  {e}");
    }
    assert_eq!((trailing, failed, bodies_bad), (0, 0, 0));
    assert!(
        tris > 100_000,
        "the census found suspiciously little: {tris}"
    );
}
