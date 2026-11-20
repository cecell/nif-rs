//! LE / SSE compatibility analysis for parsed NIF files.
//!
//! The check has two halves:
//!
//! 1. **`authored_for`** — look at `(version, user_version, user_version_2)`
//!    and decide which Skyrim engine the file was authored for. The
//!    canonical Skyrim NIF version is `0x14020007` (`20.2.0.7`); the
//!    distinguishing field is `user_version_2` (also called `bs_version`):
//!
//!    | Engine | version       | user_version | user_version_2 |
//!    |--------|---------------|--------------|----------------|
//!    | LE     | `0x14020007`  | 12           | 83             |
//!    | SSE    | `0x14020007`  | 12           | 100            |
//!
//!    (niftools nif.xml: Skyrim LE = bsver 83, Skyrim SE = bsver 100,
//!    Fallout 4 = 130. Anything else classifies as `Unknown`. Before
//!    2026-11-19 this table said LE = 83..=100 and SSE >= 130, which labelled
//!    every real SE mesh "LE" and Fallout 4 meshes "SSE".)
//!
//! 2. **`loadable_le` / `loadable_sse`** — walk every block-type string
//!    declared in the NIF's block-type table and check it against the
//!    sets of engine-exclusive types. A NIF that contains any
//!    [`SSE_ONLY_BLOCK_TYPES`] block cannot be loaded by the LE engine
//!    (and vice versa). Block types that exist in both engines (`NiNode`,
//!    `NiTriShape`, `NiTriShapeData`, `BSLightingShaderProperty`,
//!    `BSShaderTextureSet`, ...) do not affect the loadability bits.
//!
//! Sources cross-checked: NifSkope's `nif.xml` engine-version annotations,
//! the SSE NIF Optimizer source (which enumerates the exact LE→SE block-
//! type rewrites it performs), and community wiki notes on `bhk*`
//! collision-shape replacements.

use crate::NifFile;

/// Which Skyrim engine a NIF appears to have been authored for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NifEngine {
    /// Skyrim Legendary Edition (`user_version_2 == 83`).
    Le,
    /// Skyrim Special Edition (`user_version_2 == 100`).
    Sse,
    /// Header triple did not match any known Skyrim variant.
    Unknown,
}

impl NifEngine {
    /// Short label, suitable for `nif_compat_notes` columns.
    pub fn label(&self) -> &'static str {
        match self {
            NifEngine::Le => "le",
            NifEngine::Sse => "sse",
            NifEngine::Unknown => "unknown",
        }
    }
}

/// Compatibility analysis for a parsed NIF.
#[derive(Debug, Clone)]
pub struct NifCompat {
    /// Engine the NIF appears to have been authored for, by header triple.
    pub authored_for: NifEngine,
    /// `true` if the LE engine would load this NIF as-is (no SSE-only
    /// blocks present).
    pub loadable_le: bool,
    /// `true` if the SSE engine would load this NIF as-is (no LE-only
    /// blocks present).
    pub loadable_sse: bool,
    /// Human-readable notes describing why a `loadable_*` bit is false,
    /// or other observations (mixed-author, unusual block sets, ...).
    pub notes: Vec<String>,
}

/// Block types that only the SSE engine knows how to load. The LE engine
/// will refuse a NIF containing any of these.
///
/// `BSTriShape` and its variants are the headline entries — SSE shipped
/// a new packed vertex-buffer geometry type that LE cannot parse.
/// `bhkCompressedMeshShape` is SSE's replacement for LE's
/// `bhkPackedNiTriStripsShape` collision encoding.
pub const SSE_ONLY_BLOCK_TYPES: &[&str] = &[
    "BSTriShape",
    "BSDynamicTriShape",
    "BSMeshLODTriShape",
    "BSSubIndexTriShape",
    "bhkCompressedMeshShape",
    "bhkCompressedMeshShapeData",
];

/// Block types that only the LE engine knows how to load. SSE will refuse
/// a NIF containing any of these (the SSE NIF Optimizer rewrites them to
/// the SSE equivalents during conversion).
pub const LE_ONLY_BLOCK_TYPES: &[&str] = &[
    "bhkPackedNiTriStripsShape",
    "bhkPackedNiTriStripsData",
    "BSMultiBound",
    "BSMultiBoundOBB",
    "BSMultiBoundAABB",
    "BSMultiBoundSphere",
    "NiTriStrips",
    "NiTriStripsData",
];

/// Inspect `nif` and return a [`NifCompat`] verdict.
///
/// Rules:
/// - `authored_for`: from header `(version, user_version, user_version_2)`.
/// - `loadable_le`: false iff any block-type string is in
///   [`SSE_ONLY_BLOCK_TYPES`].
/// - `loadable_sse`: false iff any block-type string is in
///   [`LE_ONLY_BLOCK_TYPES`].
/// - When a NIF's header says one engine but it contains blocks the
///   other engine can't load, both facts surface in `notes`.
pub fn check_compat(nif: &NifFile) -> NifCompat {
    let authored_for = classify_engine(nif.version, nif.user_version, nif.user_version_2);

    let mut sse_only_seen: Vec<&str> = Vec::new();
    let mut le_only_seen: Vec<&str> = Vec::new();

    for bt in &nif.block_types {
        if SSE_ONLY_BLOCK_TYPES.contains(&bt.as_str()) {
            sse_only_seen.push(bt.as_str());
        } else if LE_ONLY_BLOCK_TYPES.contains(&bt.as_str()) {
            le_only_seen.push(bt.as_str());
        }
    }

    let loadable_le = sse_only_seen.is_empty();
    let loadable_sse = le_only_seen.is_empty();

    let mut notes: Vec<String> = Vec::new();
    if !sse_only_seen.is_empty() {
        notes.push(format!(
            "contains SSE-only block type(s): {}",
            sse_only_seen.join(", ")
        ));
    }
    if !le_only_seen.is_empty() {
        notes.push(format!(
            "contains LE-only block type(s): {}",
            le_only_seen.join(", ")
        ));
    }
    if authored_for == NifEngine::Unknown {
        notes.push(format!(
            "unknown engine: version={:#x} user_version={} user_version_2={}",
            nif.version, nif.user_version, nif.user_version_2
        ));
    }
    // Mixed-author surfacing: header says LE but only SSE engine can load,
    // or vice versa.
    match authored_for {
        NifEngine::Le if !loadable_le && loadable_sse => {
            notes.push("header authored for LE but only SSE can load this file".to_string());
        }
        NifEngine::Sse if !loadable_sse && loadable_le => {
            notes.push("header authored for SSE but only LE can load this file".to_string());
        }
        _ => {}
    }

    NifCompat {
        authored_for,
        loadable_le,
        loadable_sse,
        notes,
    }
}

/// Format a header version word as `"M.m.p.q"`, e.g. `0x14020007` → `"20.2.0.7"`.
pub fn format_version(version: u32) -> String {
    let a = (version >> 24) & 0xff;
    let b = (version >> 16) & 0xff;
    let c = (version >> 8) & 0xff;
    let d = version & 0xff;
    format!("{a}.{b}.{c}.{d}")
}

/// BS version (`user_version_2`) of Skyrim LE (niftools nif.xml `#BS_SKY#`).
pub const BS_VERSION_SKYRIM_LE: u32 = 83;
/// BS version (`user_version_2`) of Skyrim SE (niftools nif.xml `#BS_SSE#`).
pub const BS_VERSION_SKYRIM_SE: u32 = 100;

fn classify_engine(version: u32, user_version: u32, user_version_2: u32) -> NifEngine {
    // Both Skyrim variants share version 20.2.0.7 / user_version 12. The
    // single discriminator is user_version_2 (a.k.a. bs_version): exactly 83
    // for LE and exactly 100 for SE (niftools nif.xml). 130 is Fallout 4 and
    // is NOT a Skyrim engine, so it falls through to Unknown.
    if version == 0x14020007 && user_version == 12 {
        match user_version_2 {
            BS_VERSION_SKYRIM_LE => return NifEngine::Le,
            BS_VERSION_SKYRIM_SE => return NifEngine::Sse,
            _ => {}
        }
    }
    NifEngine::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_se_100() {
        assert_eq!(classify_engine(0x14020007, 12, 100), NifEngine::Sse);
    }

    #[test]
    fn classify_le_83() {
        assert_eq!(classify_engine(0x14020007, 12, 83), NifEngine::Le);
    }

    #[test]
    fn classify_fallout4_130_is_not_skyrim() {
        assert_eq!(classify_engine(0x14020007, 12, 130), NifEngine::Unknown);
    }

    #[test]
    fn classify_in_between_is_unknown() {
        assert_eq!(classify_engine(0x14020007, 12, 90), NifEngine::Unknown);
        assert_eq!(classify_engine(0x14020007, 12, 34), NifEngine::Unknown);
    }

    #[test]
    fn classify_unknown_version() {
        assert_eq!(classify_engine(0x14000000, 12, 100), NifEngine::Unknown);
    }

    #[test]
    fn classify_unknown_user_version() {
        assert_eq!(classify_engine(0x14020007, 11, 100), NifEngine::Unknown);
    }

    #[test]
    fn format_version_skyrim() {
        assert_eq!(format_version(0x14020007), "20.2.0.7");
    }
}
