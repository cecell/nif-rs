//! Real-data layout proofs for the Havok decode (`#[ignore]`d: reads the live
//! Skyrim Data folder, `SKYRIM_DATA_PATH`).
//! `cargo test -p nif-header --release --test real_collision -- --ignored --nocapture`

use std::path::PathBuf;

use nif_header::NifFile;
use nif_header::collision::{compressed_mesh_census, decode_rigid_body};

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
