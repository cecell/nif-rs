//! Integration tests for the `nif-header` crate.
//!
//! Tests all 20 real NIF files in `test_assets/nif_samples/` plus edge-case
//! hardening for corrupt, truncated, and unknown-block scenarios.

use std::path::PathBuf;

use nif_header::{NifBlock, NifError, NifFile};

/// All 20 NIF files in test_assets/nif_samples/ (21 entries — two
/// Sport_Bracelet variants, two zenitharamulet variants, etc.)
fn sample_dir() -> PathBuf {
    // SKYRIM_TEST_ASSETS is the shared asset root, outside every worktree.
    // Was an absolute path into one checkout until 2026-08-26.
    PathBuf::from(std::env::var("SKYRIM_TEST_ASSETS").unwrap_or_else(|_| "test_assets".to_string()))
        .join("nif_samples")
}

fn all_nif_files() -> Vec<PathBuf> {
    let dir = sample_dir();
    if !dir.exists() {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("can read nif_samples dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("nif"))
        .collect();
    files.sort();
    files
}

// ─── Stop criterion 1: All 20 NIF files parse without error ─────────────

#[test]
fn test_all_nif_samples_parse_successfully() {
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found in {}", sample_dir().display());
        return;
    }
    assert!(
        files.len() >= 20,
        "expected at least 20 NIF files, found {}",
        files.len()
    );

    let mut parse_errors = Vec::new();
    for path in &files {
        match NifFile::from_file(path) {
            Ok(_nif) => {}
            Err(e) => {
                parse_errors.push(format!("{}: {e}", path.display()));
            }
        }
    }
    assert!(
        parse_errors.is_empty(),
        "NIF parse failures:\n{}",
        parse_errors.join("\n")
    );
    eprintln!("all {} NIF samples parsed successfully", files.len());
}

// ─── Stop criterion 2: Header fields verified ───────────────────────────

#[test]
fn test_header_fields_for_all_samples() {
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found");
        return;
    }

    for path in &files {
        let nif = NifFile::from_file(path).expect("parse ok");
        assert_eq!(
            nif.version,
            0x14020007,
            "{}: expected version 0x14020007, got {:#x}",
            path.display(),
            nif.version
        );
        assert!(
            !nif.blocks.is_empty(),
            "{}: should have at least one block",
            path.display()
        );
        assert_eq!(
            nif.blocks.len(),
            nif.block_sizes.len(),
            "{}: block count mismatch",
            path.display()
        );
        assert_eq!(
            nif.blocks.len(),
            nif.block_type_indices.len(),
            "{}: block_type_indices length mismatch",
            path.display()
        );
        // Every block_type_index must resolve to a valid type string.
        for (i, &idx) in nif.block_type_indices.iter().enumerate() {
            assert!(
                (idx as usize) < nif.block_types.len(),
                "{}: block {i} type index {idx} out of range",
                path.display()
            );
        }
    }
}

// ─── Stop criterion 3: BSTriShape blocks detected correctly ─────────────

#[test]
fn test_shape_blocks_detected() {
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found");
        return;
    }

    let mut files_with_shapes = 0;
    for path in &files {
        let nif = NifFile::from_file(path).expect("parse ok");
        let shape_count = nif.shapes().count();
        if shape_count > 0 {
            files_with_shapes += 1;
            // Verify first shape has sensible data
            let shape = nif.shapes().next().unwrap();
            assert!(
                !shape.verts.is_empty(),
                "{}: shape '{}' has no vertices",
                path.display(),
                shape.name
            );
        }
    }
    assert!(
        files_with_shapes >= 3,
        "expected at least 3 files with BSTriShape blocks, found {files_with_shapes}"
    );
    eprintln!("{files_with_shapes} files contain shape blocks");
}

// ─── Stop criterion 4: Corrupt/truncated NIF returns proper error ────────

#[test]
fn test_corrupt_nif_wrong_magic() {
    let garbage = b"This is definitely not a NIF file\n\x00\x00\x00\x00";
    let err = NifFile::from_bytes(garbage, "garbage.nif").unwrap_err();
    assert!(
        matches!(err, NifError::InvalidFormat { .. }),
        "expected InvalidFormat, got {err:?}"
    );
}

#[test]
fn test_corrupt_nif_truncated_header() {
    // Valid export string but truncated immediately after the newline.
    let data = b"Gamebryo File Format, Version 20.2.0.7\n";
    let err = NifFile::from_bytes(data, "truncated.nif").unwrap_err();
    // Should fail with either I/O (unexpected EOF) or BinaryRead error.
    assert!(
        matches!(
            err,
            NifError::Io(_) | NifError::BinaryRead(_) | NifError::InvalidFormat { .. }
        ),
        "expected I/O or binary-read error for truncated header, got {err:?}"
    );
}

#[test]
fn test_corrupt_nif_truncated_after_version() {
    // Valid export string + version, but nothing else.
    let mut data = b"Gamebryo File Format, Version 20.2.0.7\n".to_vec();
    data.extend_from_slice(&0x14020007u32.to_le_bytes()); // version
    data.push(1); // endian
    // Truncate before user_version
    let err = NifFile::from_bytes(&data, "partial.nif").unwrap_err();
    assert!(
        matches!(
            err,
            NifError::Io(_) | NifError::BinaryRead(_) | NifError::InvalidFormat { .. }
        ),
        "expected error for truncated NIF, got {err:?}"
    );
}

#[test]
fn test_empty_data_is_error() {
    let err = NifFile::from_bytes(&[], "empty.nif").unwrap_err();
    assert!(
        matches!(
            err,
            NifError::Io(_) | NifError::BinaryRead(_) | NifError::InvalidFormat { .. }
        ),
        "expected error for empty data, got {err:?}"
    );
}

// ─── Stop criterion 5: Unknown block types handled via Other ─────────────

#[test]
fn test_unknown_block_types_are_other() {
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found");
        return;
    }

    // Parse all files and verify that any block type we encounter as Other
    // is truly not one of the known types.
    let known = [
        "NiNode",
        "BSFadeNode",
        "BSLeafAnimNode",
        "BSTreeNode",
        "BSMultiBoundNode",
        "BSOrderedNode",
        "BSValueNode",
        "BSBlastNode",
        "BSDamageStage",
        "BSDebrisNode",
        "BSMasterParticleSystem",
        "BSTriShape",
        "BSDynamicTriShape",
        "BSMeshLODTriShape",
        "BSSubIndexTriShape",
        "BSLightingShaderProperty",
        "BSShaderTextureSet",
        "NiSkinInstance",
        "BSDismemberSkinInstance",
        "NiSkinData",
        "NiSkinPartition",
    ];

    let mut other_types = std::collections::HashSet::new();
    for path in &files {
        let nif = NifFile::from_file(path).expect("parse ok");
        for (i, block) in nif.blocks.iter().enumerate() {
            if let NifBlock::Other { block_type, .. } = block {
                other_types.insert(block_type.clone());
                // Verify we can still get the block_type_name for it.
                let name = nif.block_type_name(i);
                assert!(
                    name.is_some(),
                    "block_type_name should work for Other blocks"
                );
                assert_eq!(name.unwrap(), block_type);
            }
        }
    }
    if !other_types.is_empty() {
        eprintln!("Other block types encountered: {other_types:?}");
        // None of these should be known types.
        for ot in &other_types {
            assert!(
                !known.contains(&ot.as_str()),
                "block type '{ot}' should be parsed, not stored as Other"
            );
        }
    }
}

// ─── Stop criterion 6: Texture path extraction ──────────────────────────

#[test]
fn test_texture_path_extraction() {
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found");
        return;
    }

    let mut files_with_textures = 0;
    for path in &files {
        let nif = NifFile::from_file(path).expect("parse ok");
        let tex_paths = nif.texture_paths();
        if !tex_paths.is_empty() {
            files_with_textures += 1;
            // All texture paths should be non-empty strings.
            for tp in &tex_paths {
                assert!(!tp.is_empty(), "texture path should not be empty");
            }
        }
        // Also test shape_material_info for each shape.
        for shape in nif.shapes() {
            let (_name, textures, _shader) = nif.shape_material_info(shape);
            // If the shape has a shader ref, textures may or may not exist.
            if shape.shader_ref >= 0 {
                // Just ensure it doesn't panic.
                let _ = textures;
            }
        }
    }
    assert!(
        files_with_textures >= 3,
        "expected at least 3 files with textures, found {files_with_textures}"
    );
    eprintln!("{files_with_textures} files have texture paths");
}

// ─── Additional integration tests ──────────────────────────────────────

#[test]
fn test_from_bytes_matches_from_file() {
    let dir = sample_dir();
    let path = dir.join("Sport_Bracelet_0.nif");
    if !path.exists() {
        eprintln!("SKIP: {} not found", path.display());
        return;
    }
    let data = std::fs::read(&path).expect("read file");
    let from_file = NifFile::from_file(&path).expect("from_file ok");
    let from_bytes = NifFile::from_bytes(&data, "Sport_Bracelet_0.nif").expect("from_bytes ok");

    assert_eq!(from_file.version, from_bytes.version);
    assert_eq!(from_file.user_version, from_bytes.user_version);
    assert_eq!(from_file.user_version_2, from_bytes.user_version_2);
    assert_eq!(from_file.blocks.len(), from_bytes.blocks.len());
    assert_eq!(from_file.strings, from_bytes.strings);
    assert_eq!(from_file.block_types, from_bytes.block_types);
}

#[test]
fn test_triangle_indices_in_bounds() {
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found");
        return;
    }

    for path in &files {
        let nif = NifFile::from_file(path).expect("parse ok");
        for shape in nif.shapes() {
            let nv = shape.verts.len();
            for tri in &shape.tris {
                for &idx in tri {
                    assert!(
                        (idx as usize) < nv,
                        "{}: shape '{}' triangle index {idx} >= vertex count {nv}",
                        path.display(),
                        shape.name
                    );
                }
            }
        }
    }
}

#[test]
fn test_bsfadenode_root_present() {
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found");
        return;
    }

    // Most Skyrim NIFs have BSFadeNode as their root (block 0).
    let mut fade_node_count = 0;
    for path in &files {
        let nif = NifFile::from_file(path).expect("parse ok");
        if let Some("BSFadeNode") = nif.block_type_name(0) {
            fade_node_count += 1;
        }
    }
    assert!(
        fade_node_count >= 3,
        "expected at least 3 NIFs with BSFadeNode root, found {fade_node_count}"
    );
    eprintln!("{fade_node_count} files have BSFadeNode as root");
}

#[test]
fn test_per_file_block_summary() {
    // This is a diagnostic test — prints a block-type summary for each file.
    // Useful for verifying we handle the full variety of block types.
    let files = all_nif_files();
    if files.is_empty() {
        eprintln!("SKIP: no NIF files found");
        return;
    }

    for path in &files {
        let nif = NifFile::from_file(path).expect("parse ok");
        let mut type_counts = std::collections::HashMap::new();
        for (i, _block) in nif.blocks.iter().enumerate() {
            let tname = nif.block_type_name(i).unwrap_or("???");
            *type_counts.entry(tname.to_string()).or_insert(0usize) += 1;
        }
        let fname = path.file_name().unwrap().to_str().unwrap();
        eprintln!(
            "  {fname}: {} blocks, {} types — {type_counts:?}",
            nif.blocks.len(),
            nif.block_types.len()
        );
    }
}
