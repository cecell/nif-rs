//! Integration tests for `bsa-reader` against real BSA archives.
//!
//! Tests against `test_assets/bsas/Skyrim - Voices_en0.bsa` run unconditionally
//! (the fixture is committed). The optional bulk-scan test runs only with
//! `cargo test -- --ignored` and the `SKYRIM_DATA` env var set.

use std::path::{Path, PathBuf};

use bsa_reader::{BsaArchive, BsaError};

/// Resolve the path to the test BSA fixture.
///
/// Never trusts compile-time `env!("CARGO_MANIFEST_DIR")` because the
/// workspace shares `target-dir` across checkouts/worktrees (a cached binary
/// would bake in a stale path). Walks up from the runtime manifest dir
/// looking for `test_assets/bsas/Skyrim - Voices_en0.bsa`. Override:
///   - `SKYRIM_TEST_ASSETS` → absolute path to the `test_assets/` directory
fn voices_bsa_path() -> PathBuf {
    let rel = Path::new("bsas").join("Skyrim - Voices_en0.bsa");
    if let Ok(p) = std::env::var("SKYRIM_TEST_ASSETS") {
        let cand = PathBuf::from(p).join(&rel);
        if cand.exists() {
            return cand;
        }
    }
    let combined = Path::new("test_assets").join(&rel);
    let manifest: PathBuf = std::env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let mut d: &Path = &manifest;
    loop {
        let cand = d.join(&combined);
        if cand.exists() {
            return cand;
        }
        match d.parent() {
            Some(p) => d = p,
            None => break,
        }
    }
    // Tests gracefully skip when the fixture is missing, so return a
    // best-effort path instead of panicking here.
    manifest.join(&combined)
}

// ========================= Real BSA Tests ========================

#[test]
fn test_open_voices_bsa_header() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found at {}", bsa_path.display());
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");

    // Skyrim - Voices_en0.bsa is a v105 (SSE) archive
    assert_eq!(archive.version, 105, "expected BSA v105");
    assert!(archive.file_count() > 0, "archive should contain files");
    assert!(archive.folder_count() > 0, "archive should have folders");

    // Content type should include Voices (0x10)
    let types = archive.content_types();
    assert!(
        types.contains(&"Voices"),
        "Voices BSA should have Voices content flag, got: {:?}",
        types
    );
}

#[test]
fn test_voices_bsa_list_files() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");
    let listing = archive.list_files();
    assert_eq!(
        listing.len(),
        archive.file_count(),
        "list_files length should match file_count"
    );

    // Every entry should have a non-empty path
    for (path, _size, _compressed) in &listing {
        assert!(!path.is_empty(), "file path should not be empty");
    }
}

#[test]
fn test_voices_bsa_extract_first_file() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");

    // Pick the first entry and extract it
    let first_entry = archive
        .entries()
        .next()
        .expect("archive should have entries");
    let filepath = first_entry.filepath.clone();
    let declared_size = first_entry.size;

    assert!(
        archive.contains(&filepath),
        "first path should round-trip through contains()"
    );

    let bytes = archive.extract(&filepath).expect("extract first file");
    assert!(!bytes.is_empty(), "extracted file should not be empty");
    assert_eq!(
        bytes.len() as u64,
        declared_size,
        "extracted size should match declared uncompressed size"
    );
}

#[test]
fn test_voices_bsa_extract_partial() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");

    let first_entry = archive.entries().next().expect("archive has entries");
    let filepath = first_entry.filepath.clone();

    let full = archive.extract(&filepath).expect("full extract");
    let head = archive
        .extract_partial(&filepath, 16)
        .expect("partial extract");
    let expected_len = 16.min(full.len());
    assert_eq!(head.len(), expected_len);
    assert_eq!(&head[..], &full[..expected_len]);
}

#[test]
fn test_voices_bsa_case_insensitive_lookup() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");

    let first_entry = archive.entries().next().expect("archive has entries");
    let original_path = first_entry.filepath.clone();

    // Test uppercase lookup
    assert!(
        archive.contains(&original_path.to_uppercase()),
        "uppercase path should resolve"
    );
    // Test lowercase lookup
    assert!(
        archive.contains(&original_path.to_lowercase()),
        "lowercase path should resolve"
    );
}

#[test]
fn test_voices_bsa_folder_operations() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");

    let folders = archive.folder_names();
    assert!(!folders.is_empty(), "should have folder names");

    // Folder entries for the first folder should return at least 1 entry
    let first_folder = &folders[0];
    let entries = archive.folder_entries(first_folder);
    assert!(
        !entries.is_empty(),
        "first folder should have entries: {first_folder}"
    );

    // Recursive from empty should return all files
    let all_recursive = archive.folder_entries_recursive("");
    assert_eq!(all_recursive.len(), archive.file_count());
}

#[test]
fn test_voices_bsa_get_entry() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");

    let first = archive.entries().next().expect("has entries");
    let path = first.filepath.clone();

    let looked_up = archive.get_entry(&path).expect("get_entry should find it");
    assert_eq!(looked_up.filepath, path);
    assert_eq!(looked_up.size, first.size);

    assert!(
        archive
            .get_entry("completely\\nonexistent\\file.fuz")
            .is_none()
    );
}

#[test]
fn test_voices_bsa_compressed_entries_have_valid_sizes() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");

    let mut compressed_count = 0u64;
    for entry in archive.entries() {
        if entry.compressed {
            compressed_count += 1;
            assert!(
                entry.packed_size > 0,
                "compressed entry {} should have packed_size > 0",
                entry.filepath
            );
            assert!(
                entry.size > 0,
                "compressed entry {} should have size > 0",
                entry.filepath
            );
        } else {
            assert_eq!(
                entry.packed_size, 0,
                "uncompressed entry {} should have packed_size=0",
                entry.filepath
            );
        }
    }

    eprintln!(
        "Voices BSA: {} total files, {} compressed",
        archive.file_count(),
        compressed_count
    );
}

// ========================= Error-path tests ========================

#[test]
fn test_extract_nonexistent_path_returns_file_not_found() {
    let bsa_path = voices_bsa_path();
    if !bsa_path.exists() {
        eprintln!("skipping — test BSA not found");
        return;
    }

    let archive = BsaArchive::open(&bsa_path).expect("open Voices BSA");
    let result = archive.extract("this\\does\\not\\exist.fuz");
    assert!(
        matches!(result, Err(BsaError::FileNotFound { .. })),
        "should return FileNotFound"
    );
}

// ========================= Bulk scan (optional) ========================

#[test]
#[ignore] // Only runs with: cargo test -- --ignored
fn test_scan_all_game_bsas() {
    let data_dir = match std::env::var("SKYRIM_DATA") {
        Ok(d) => d,
        Err(_) => {
            eprintln!("Set SKYRIM_DATA env var to run bulk BSA scan");
            return;
        }
    };

    let data_path = Path::new(&data_dir);
    assert!(data_path.is_dir(), "SKYRIM_DATA must point to a directory");

    let mut total_files = 0u64;
    let mut total_bsas = 0u64;
    let mut errors: Vec<String> = Vec::new();

    for dir_entry in std::fs::read_dir(data_path).expect("read SKYRIM_DATA dir") {
        let dir_entry = dir_entry.expect("dir entry");
        let path = dir_entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("bsa") {
            continue;
        }
        total_bsas += 1;
        match BsaArchive::open(&path) {
            Ok(archive) => {
                total_files += archive.file_count() as u64;
            }
            Err(e) => {
                errors.push(format!("{}: {e}", path.display()));
            }
        }
    }

    eprintln!(
        "Scanned {total_bsas} BSAs, {total_files} total files, {} errors",
        errors.len()
    );
    for err in &errors {
        eprintln!("  ERROR: {err}");
    }
    assert!(
        errors.is_empty(),
        "{} BSAs failed to open: {:?}",
        errors.len(),
        errors
    );
}
