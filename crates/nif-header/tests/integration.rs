//! Integration test for the `nif-header` crate.
//!
//! Tries to open a vanilla Skyrim SE mesh from the user's Steam install.
//! If the file is not present (different install path, game not installed,
//! running on CI), the test prints a skip message and exits cleanly — it
//! never fails on "file not found".

use std::path::Path;

use nif_header::{NifBlock, NifFile};

/// Candidate paths for a real Skyrim SE NIF fixture. The first group
/// points at the parent project's sample NIF directory (always available
/// in a normal dev checkout); the rest are vanilla Steam install fallbacks
/// for developers who don't have a sparse `test_assets/` tree.
const CANDIDATES: &[&str] = &[
    // Parent-repo sample NIFs (~40 KB, committed-adjacent in test_assets/).
    r"C:\Users\mikem\types\parsing\test_assets\nif_samples\Sport_Bracelet_0.nif",
    r"C:\Users\mikem\types\parsing\test_assets\nif_samples\zenitharamuletf_0.nif",
    r"C:\Users\mikem\types\parsing\test_assets\nif_samples\ringjelidity.nif",
    // Vanilla Steam install fallbacks.
    r"D:\SteamLibrary\steamapps\common\Skyrim Special Edition\Data\meshes\armor\daedric\daedriccuirass_0.nif",
    r"C:\Program Files (x86)\Steam\steamapps\common\Skyrim Special Edition\Data\meshes\armor\daedric\daedriccuirass_0.nif",
    r"D:\SteamLibrary\steamapps\common\Skyrim Special Edition\Data\meshes\armor\iron\ironcuirass_0.nif",
];

#[test]
fn test_parses_vanilla_skyrim_mesh() {
    let path = CANDIDATES.iter().map(Path::new).find(|p| p.exists());
    let path = match path {
        Some(p) => p,
        None => {
            eprintln!(
                "skipping integration test: no vanilla Skyrim SE NIF fixture found in any of {CANDIDATES:?}"
            );
            return;
        }
    };

    let nif = NifFile::from_file(path).expect("NIF parse should succeed");

    // Version checks — Skyrim SE NIFs are always 20.2.0.7 with
    // user_version=12 and bs_version (user_version_2) = 130 for SSE
    // or 100 for LE. Accept both.
    assert_eq!(nif.version, 0x14020007, "expected Skyrim NIF version word");
    assert_eq!(nif.user_version, 12);
    assert!(
        nif.user_version_2 == 130 || nif.user_version_2 == 100,
        "expected bs_version 130 (SSE) or 100 (LE), got {}",
        nif.user_version_2
    );

    assert!(!nif.blocks.is_empty(), "NIF should contain blocks");
    assert_eq!(nif.blocks.len(), nif.block_sizes.len());

    // At least one shape block should exist in a vanilla armor mesh.
    let shape = nif
        .shapes()
        .next()
        .expect("vanilla armor mesh should have at least one shape");

    // Verify vertices are non-empty and triangle indices reference valid
    // vertex indices.
    assert!(!shape.verts.is_empty(), "shape should have vertices");
    assert!(!shape.tris.is_empty(), "shape should have triangles");
    let nv = shape.verts.len();
    for tri in &shape.tris {
        for &idx in tri {
            assert!(
                (idx as usize) < nv,
                "triangle index {idx} out of vertex range {nv}"
            );
        }
    }

    // Block-type name recovery should work for index 0 regardless of
    // whether that block is Other or a decoded variant.
    let first_type = nif.block_type_name(0).expect("first block has a type");
    assert!(!first_type.is_empty());

    // For visibility when running `cargo test -- --nocapture`.
    let n_other = nif
        .blocks
        .iter()
        .filter(|b| matches!(b, NifBlock::Other { .. }))
        .count();
    eprintln!(
        "parsed {path}: {blocks} blocks ({other} stored as Other), {shapes} shapes, first shape has {verts} verts / {tris} tris",
        path = path.display(),
        blocks = nif.blocks.len(),
        other = n_other,
        shapes = nif.shapes().count(),
        verts = shape.verts.len(),
        tris = shape.tris.len()
    );
}
