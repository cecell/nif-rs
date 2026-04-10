//! End-to-end integration test for `bsa-reader` against a real BSA.
//!
//! Skips gracefully when no real archive is available, so the test suite
//! still runs on machines without a local Skyrim install.

use std::path::{Path, PathBuf};

use bsa_reader::BsaArchive;

/// Locations to probe for a real, openable BSA. Order matters — first hit
/// wins. Each path is checked at runtime, so the test will pass on machines
/// where none of these exist (it just prints a "skipping" line and returns).
const CANDIDATE_BSAS: &[&str] = &[
    // Vanilla Skyrim Special Edition (Steam default)
    "D:\\SteamLibrary\\steamapps\\common\\Skyrim Special Edition\\Data\\Skyrim - Misc.bsa",
    "C:\\Program Files (x86)\\Steam\\steamapps\\common\\Skyrim Special Edition\\Data\\Skyrim - Misc.bsa",
    "C:\\Program Files\\Steam\\steamapps\\common\\Skyrim Special Edition\\Data\\Skyrim - Misc.bsa",
    // Local committed fixture (small BSAs only)
    "tests/fixtures/sample.bsa",
];

fn find_real_bsa() -> Option<PathBuf> {
    for cand in CANDIDATE_BSAS {
        let p = Path::new(cand);
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    None
}

#[test]
fn test_open_and_extract_real_bsa() {
    let Some(bsa_path) = find_real_bsa() else {
        eprintln!("skipping — no real BSA found at any candidate path");
        return;
    };

    let archive = BsaArchive::open(&bsa_path).expect("open BSA");
    assert!(archive.file_count() > 0, "archive should contain files");
    assert!(
        archive.version == 104 || archive.version == 105,
        "unexpected version {}",
        archive.version
    );

    // The list_files() / contains() / extract() pipeline is what asset_scanner
    // exercises in production, so go through that path here.
    let listing = archive.list_files();
    assert_eq!(listing.len(), archive.file_count());

    let (first_path_str, declared_size, _compressed) = listing[0];
    let first_path = first_path_str.to_string();

    assert!(
        archive.contains(&first_path),
        "first path should round-trip through contains()"
    );

    let bytes = archive
        .extract(&first_path)
        .expect("extract first file from archive");
    assert!(!bytes.is_empty(), "extracted file should not be empty");
    assert_eq!(
        bytes.len() as u64,
        declared_size,
        "extracted size should match the declared uncompressed size"
    );

    // extract_partial should return a prefix of the same data, capped at the
    // requested length.
    let head = archive
        .extract_partial(&first_path, 16)
        .expect("partial extract");
    let expected_head_len = 16.min(bytes.len());
    assert_eq!(head.len(), expected_head_len);
    assert_eq!(&head[..], &bytes[..expected_head_len]);
}
