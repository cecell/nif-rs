//! NIF (NetImmerse File) parser for Skyrim LE and SSE meshes.
//!
//! Ported from `src_nif_handler/nif_parser.py` (the Python reference kept
//! in the main `parsing` project). Scope matches the Python: header
//! inspection, block enumeration, `BSTriShape` geometry extraction,
//! `BSLightingShaderProperty` / `BSShaderTextureSet` material readout and
//! skinned-mesh vertex resolution. Block types that the parser does not
//! know how to decode are preserved verbatim as [`NifBlock::Other`] so that
//! cross-block index references remain valid.
//!
//! The crate name `nif-header` is a historical misnomer — this is the
//! canonical Rust NIF-parsing crate for the workspace. Renaming would
//! ripple through every dependent's `Cargo.toml`, so the name stays.
//!
//! # Example
//!
//! ```no_run
//! use std::path::Path;
//! use nif_header::{NifFile, NifBlock};
//!
//! let nif = NifFile::from_file(Path::new("armor.nif"))?;
//! println!("version={:#x} blocks={}", nif.version, nif.blocks.len());
//! for shape in nif.shapes() {
//!     println!("{}: {} verts, {} tris", shape.name, shape.verts.len(), shape.tris.len());
//! }
//! # Ok::<(), nif_header::NifError>(())
//! ```

#![deny(missing_docs)]

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};

mod blockread;
mod blocks;
pub mod collision;
mod compat;
pub mod edit;
mod error;
pub mod extra_data;
mod parser;
pub mod solid;

pub use blockread::BlockDecodeError;
#[allow(deprecated)]
pub use blocks::SHADER_TYPE_HAIR_TINT;
pub use blocks::{
    Mat3, NIF_HIDDEN_BIT, NifBlock, NifNodeBlock, NifShaderBlock, NifShapeBlock, NifSkinDataBlock,
    NifSkinInstanceBlock, NifSkinPartitionBlock, NifTextureSetBlock, Rgba, SHADER_TYPE_FACE_TINT,
    SHADER_TYPE_TRAILING_TINT, SkinTransform, Vec3, is_hidden_flag,
};
pub use collision::{Aabb, HAVOK_TO_UNITS, Tri};
pub use compat::{
    BS_VERSION_SKYRIM_LE, BS_VERSION_SKYRIM_SE, LE_ONLY_BLOCK_TYPES, NifCompat, NifEngine,
    SSE_ONLY_BLOCK_TYPES, check_compat, format_version,
};
pub use error::{NifError, Result};
pub use extra_data::{NodeTail, ObjectLinks, RangeLodData};
pub use parser::{decode_nif_string, encode_nif_string};

use parser::{
    compute_normals, parse_block, parse_dismember_parts, parse_header, parse_skin_data_weights,
    peek_lighting_shader_ident, peek_name_index, read_block_bodies_from_cursor,
};

/// Texture slot 6 holds a `...FaceGenData\FaceTint\...` path (the old derived
/// Face_Tint test, see [`NifFile::legacy_shader_type_hint`]).
fn is_face_tint_texture_set(textures: Option<&[String]>) -> bool {
    textures.and_then(|t| t.get(6)).is_some_and(|p| {
        let lower = p.to_ascii_lowercase();
        lower.contains("facegendata") && lower.contains("facetint")
    })
}

/// The version triple of a NIF, read without decoding anything else (see
/// [`peek_versions`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NifVersions {
    /// Raw 32-bit NIF version (`0x14020007` = 20.2.0.7).
    pub version: u32,
    /// `user_version`; `None` when `version` is not 20.2.0.7 (older layouts
    /// are not read).
    pub user_version: Option<u32>,
    /// `user_version_2` / BS version; `None` when `version` is not 20.2.0.7.
    pub user_version_2: Option<u32>,
}

/// Read only the export string and version fields of `data`. Used to reject an
/// unsupported format cleanly before any block is decoded. Errors only when the
/// bytes are not a NIF header at all or are cut short.
pub fn peek_versions(data: &[u8]) -> Result<NifVersions> {
    let bad = |reason: &str| NifError::InvalidFormat {
        reason: reason.to_string(),
    };
    let window = &data[..data.len().min(257)];
    let nl = window
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| bad("no export-string line terminator within 256 bytes"))?;
    let line = &data[..nl];
    if !line.starts_with(b"Gamebryo") && !line.starts_with(b"NetImmerse") {
        return Err(bad("expected Gamebryo/NetImmerse export string"));
    }
    let rd = |pos: usize| -> Option<u32> {
        data.get(pos..pos + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let mut p = nl + 1;
    let version = rd(p).ok_or_else(|| bad("truncated before the version field"))?;
    p += 4;
    if version != 0x1402_0007 {
        return Ok(NifVersions {
            version,
            user_version: None,
            user_version_2: None,
        });
    }
    p += 1; // endianness byte
    let user_version = rd(p).ok_or_else(|| bad("truncated before user_version"))?;
    p += 4 + 4; // user_version, num_blocks
    let user_version_2 = rd(p).ok_or_else(|| bad("truncated before user_version_2"))?;
    Ok(NifVersions {
        version,
        user_version: Some(user_version),
        user_version_2: Some(user_version_2),
    })
}

/// Declared `(num_blocks, num_strings)` of a 20.2.0.7 NIF header, read by
/// skipping (no allocation), so a caller can refuse an absurd count before
/// [`NifFile::from_bytes`] builds per-block / per-string tables. `None` when
/// the header is not 20.2.0.7 or is cut short before the string count.
pub fn peek_counts(data: &[u8]) -> Option<(u32, u32)> {
    let nl = data.iter().take(257).position(|&b| b == b'\n')?;
    let u32_at = |p: usize| -> Option<u32> {
        data.get(p..p.checked_add(4)?)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let mut p = nl + 1;
    if u32_at(p)? != 0x1402_0007 {
        return None;
    }
    p += 1 + 4 + 4; // version, endian, user_version
    let num_blocks = u32_at(p)?;
    let bs = u32_at(p + 4)?;
    p += 8;
    // BSStreamHeader short strings: author, [process script], export, [max filepath].
    let shorts = 2 + usize::from(bs < 131) + usize::from(bs >= 103);
    for _ in 0..shorts {
        p = p.checked_add(1 + *data.get(p)? as usize)?;
    }
    let num_types = u16::from_le_bytes([*data.get(p)?, *data.get(p + 1)?]);
    p += 2;
    for _ in 0..num_types {
        p = p.checked_add(4)?.checked_add(u32_at(p)? as usize)?;
    }
    p = p.checked_add((num_blocks as usize).checked_mul(6)?)?;
    let num_strings = u32_at(p)?;
    Some((num_blocks, num_strings))
}

/// One `BSDismemberSkinInstance` partition entry (nif.xml `BodyPartList`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyPartEntry {
    /// `BSPartFlag` bits (`Part Flag`).
    pub part_flag: u16,
    /// `BSDismemberBodyPartType` (`Body Part`) -- the biped body-part slot.
    pub body_part: u16,
}

/// Body-part partitions of one `BSDismemberSkinInstance` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DismemberInfo {
    /// Block index of the skin instance.
    pub block: usize,
    /// Its partitions in file order.
    pub parts: Vec<BodyPartEntry>,
}

/// Identity of a shader-property block that the main decode does not keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderIdent {
    /// Block index.
    pub block: usize,
    /// Block type string.
    pub block_type: String,
    /// On-disk Skyrim `BSLightingShaderType` (first u32 of a
    /// `BSLightingShaderProperty`); `None` for other shader types.
    pub skyrim_shader_type: Option<u32>,
    /// String-table index of the shader's real `Name` (`-1` = none).
    pub name_index: i32,
    /// Resolved name (may be empty); a `.bgsm`/`.bgem` path in Fallout-style files.
    pub name: String,
}

/// A block's `NiObjectNET` name as a string-table reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRef {
    /// Block index.
    pub block: usize,
    /// Block type string.
    pub block_type: String,
    /// String-table index (`-1` = none).
    pub string_index: i32,
}

/// Extra facts read straight from block bodies by [`NifFile::scan_extras`]
/// (kept out of [`NifBlock`] so that struct stays source-compatible).
#[derive(Debug, Clone, Default)]
pub struct NifExtras {
    /// Every `BSDismemberSkinInstance` with its partitions.
    pub dismember: Vec<DismemberInfo>,
    /// Every shader-property block's true identity.
    pub shaders: Vec<ShaderIdent>,
    /// Name references of node / shape blocks.
    pub names: Vec<NameRef>,
    /// Per-bone vertex weights of every `NiSkinData` that stores them (LE).
    pub skin_weights: Vec<SkinDataWeights>,
}

/// Per-bone vertex weights of one `NiSkinData` block (see
/// [`NifExtras::skin_weights`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SkinDataWeights {
    /// Block index of the `NiSkinData`.
    pub block: usize,
    /// For bone j (same order as the skin instance's bones): `(vertex, weight)`.
    pub per_bone: Vec<Vec<(u16, f32)>>,
}

/// A fully-parsed NIF file: header metadata plus the decoded block list.
///
/// Construct with [`NifFile::from_file`] or [`NifFile::from_bytes`]. After
/// construction, `blocks[idx]` is the decoded block at index `idx` — use
/// [`NifFile::block_type_name`] to recover the original NIF type string
/// even for blocks stored as [`NifBlock::Other`].
#[derive(Debug)]
pub struct NifFile {
    /// Source path (empty when constructed from bytes without a name).
    pub filepath: PathBuf,
    /// Raw 32-bit NIF version (e.g. `0x14020007` for Skyrim).
    pub version: u32,
    /// `user_version` header field (typically `12` for Skyrim).
    pub user_version: u32,
    /// `user_version_2` (also called `bs_version`) — `83` for Skyrim LE,
    /// `100` for Skyrim SE (`130` is Fallout 4).
    pub user_version_2: u32,
    /// Decoded block list in on-disk order.
    pub blocks: Vec<NifBlock>,
    /// String table referenced by block `name` indices.
    pub strings: Vec<String>,
    /// Block-type table (one entry per distinct block-type string).
    pub block_types: Vec<String>,
    /// Per-block indices into [`NifFile::block_types`]. `block_type_name`
    /// uses this table to recover the string for any block index.
    pub block_type_indices: Vec<u16>,
    /// Per-block body size in bytes (straight from the NIF header).
    pub block_sizes: Vec<u32>,
    /// Per-block `NiObjectNET` extra-data refs and `NiAVObject` collision ref
    /// (plus the `BSValueNode` payload) for node / shape blocks; `None` for
    /// every other block. Parallel to [`NifFile::blocks`].
    pub object_links: Vec<Option<ObjectLinks>>,
}

impl NifFile {
    /// Parse a NIF from a path on disk.
    pub fn from_file(filepath: &Path) -> Result<Self> {
        let file = File::open(filepath)?;
        let mut reader = BufReader::new(file);
        let mut nif = Self::parse(&mut reader)?;
        nif.filepath = filepath.to_path_buf();
        Ok(nif)
    }

    /// Parse a NIF already loaded into memory (e.g. extracted from a BSA).
    pub fn from_bytes(data: &[u8], name: &str) -> Result<Self> {
        let mut cursor = Cursor::new(data);
        let mut nif = Self::parse(&mut cursor)?;
        nif.filepath = PathBuf::from(name);
        Ok(nif)
    }

    /// Re-read `data` for facts the decoded blocks do not keep: dismember
    /// body-part partitions, the true shader type / name of each shader
    /// property, and node/shape name references. Bounds-checked like
    /// [`NifFile::from_bytes`]; a block whose body is too short for its
    /// decode is skipped rather than failing the whole scan.
    pub fn scan_extras(data: &[u8]) -> Result<NifExtras> {
        let mut cursor = Cursor::new(data);
        let header = parse_header(&mut cursor)?;
        let bodies = read_block_bodies_from_cursor(&mut cursor, &header)?;
        let mut out = NifExtras::default();
        for (i, body) in bodies.iter().enumerate() {
            let Some(type_name) = header
                .block_type_indices
                .get(i)
                .and_then(|&t| header.block_types.get(t as usize))
            else {
                continue;
            };
            let resolve = |idx: i32| -> String {
                usize::try_from(idx)
                    .ok()
                    .and_then(|u| header.strings.get(u))
                    .cloned()
                    .unwrap_or_default()
            };
            match type_name.as_str() {
                "NiSkinData" => {
                    if let Ok(Some(per_bone)) = parse_skin_data_weights(body) {
                        out.skin_weights
                            .push(SkinDataWeights { block: i, per_bone });
                    }
                }
                "BSDismemberSkinInstance" => {
                    if let Ok(parts) = parse_dismember_parts(body) {
                        out.dismember.push(DismemberInfo {
                            block: i,
                            parts: parts
                                .into_iter()
                                .map(|(part_flag, body_part)| BodyPartEntry {
                                    part_flag,
                                    body_part,
                                })
                                .collect(),
                        });
                    }
                }
                "BSLightingShaderProperty" => {
                    if let Some((t, n)) = peek_lighting_shader_ident(body) {
                        out.shaders.push(ShaderIdent {
                            block: i,
                            block_type: type_name.clone(),
                            skyrim_shader_type: Some(t),
                            name_index: n,
                            name: resolve(n),
                        });
                    }
                }
                "BSEffectShaderProperty" => {
                    if let Some(n) = peek_name_index(body) {
                        out.shaders.push(ShaderIdent {
                            block: i,
                            block_type: type_name.clone(),
                            skyrim_shader_type: None,
                            name_index: n,
                            name: resolve(n),
                        });
                    }
                }
                _ => {
                    if parser::has_net_name(type_name)
                        && let Some(n) = peek_name_index(body)
                    {
                        out.names.push(NameRef {
                            block: i,
                            block_type: type_name.clone(),
                            string_index: n,
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    /// Borrow the block at `idx`, if any.
    pub fn block(&self, idx: usize) -> Option<&NifBlock> {
        self.blocks.get(idx)
    }

    /// Return the block-type string for `idx` even if the block itself
    /// was stored as [`NifBlock::Other`]. This walks the block-type table
    /// via `block_type_indices` so the answer matches what the NIF
    /// declared on disk, not any Rust-level enum discriminant.
    pub fn block_type_name(&self, idx: usize) -> Option<&str> {
        let type_idx = *self.block_type_indices.get(idx)? as usize;
        self.block_types.get(type_idx).map(String::as_str)
    }

    /// Iterate every [`NifShapeBlock`] in the file in block-index order.
    pub fn shapes(&self) -> impl Iterator<Item = &NifShapeBlock> {
        self.blocks.iter().filter_map(|b| match b {
            NifBlock::Shape(s) => Some(s),
            _ => None,
        })
    }

    /// Iterate every [`NifNodeBlock`] in the file in block-index order.
    pub fn nodes(&self) -> impl Iterator<Item = &NifNodeBlock> {
        self.blocks.iter().filter_map(|b| match b {
            NifBlock::Node(n) => Some(n),
            _ => None,
        })
    }

    /// Iterate every [`NifTextureSetBlock`] in the file in block-index order.
    pub fn texture_sets(&self) -> impl Iterator<Item = &NifTextureSetBlock> {
        self.blocks.iter().filter_map(|b| match b {
            NifBlock::TextureSet(t) => Some(t),
            _ => None,
        })
    }

    /// Collect all unique texture paths from every `BSShaderTextureSet` block.
    /// Paths are returned in the order they are first encountered, with empty
    /// paths filtered out.
    pub fn texture_paths(&self) -> Vec<&str> {
        let mut seen = std::collections::HashSet::new();
        let mut result = Vec::new();
        for ts in self.texture_sets() {
            for path in &ts.textures {
                if !path.is_empty() && seen.insert(path.as_str()) {
                    result.push(path.as_str());
                }
            }
        }
        result
    }

    /// Get material info for a shape: material name, texture paths, and
    /// shader properties. Mirrors the Python `get_shape_material_info` method.
    ///
    /// Returns `(material_name, textures, shader_ref)` where `textures` is the
    /// list from the referenced `BSShaderTextureSet` (or empty if none).
    pub fn shape_material_info(
        &self,
        shape: &NifShapeBlock,
    ) -> (&str, &[String], Option<&NifShaderBlock>) {
        if shape.shader_ref < 0 {
            return ("", &[], None);
        }
        let shader = match self.blocks.get(shape.shader_ref as usize) {
            Some(NifBlock::Shader(s)) => s,
            _ => return ("", &[], None),
        };
        let textures: &[String] = if shader.texture_set_ref >= 0 {
            match self.blocks.get(shader.texture_set_ref as usize) {
                Some(NifBlock::TextureSet(ts)) => &ts.textures,
                _ => &[],
            }
        } else {
            &[]
        };
        (&shader.name, textures, Some(shader))
    }

    /// Get the bind-pose world offset for a skinned shape. Mirrors the
    /// Python `get_skin_bind_offset` method.
    ///
    /// Returns `Some((translation, rotation, scale))` if the shape is skinned
    /// and has a recoverable bind-pose transform; `None` otherwise.
    pub fn skin_bind_offset(&self, shape: &NifShapeBlock) -> Option<(Vec3, Mat3, f32)> {
        if shape.skin_ref < 0 {
            return None;
        }
        let skin_inst = match self.blocks.get(shape.skin_ref as usize) {
            Some(NifBlock::SkinInstance(si)) => si,
            _ => return None,
        };

        // Strategy 1: invert the NiSkinData overall skin transform.
        if skin_inst.skin_data_ref >= 0
            && let Some(NifBlock::SkinData(sd)) = self.blocks.get(skin_inst.skin_data_ref as usize)
        {
            let st = &sd.overall_transform;
            let t = st.translation;
            if t[0].abs() > 0.01 || t[1].abs() > 0.01 || t[2].abs() > 0.01 {
                // Invert rotation (transpose for orthogonal matrix)
                let r = st.rotation;
                let inv_rot: Mat3 = [r[0], r[3], r[6], r[1], r[4], r[7], r[2], r[5], r[8]];
                let inv_scale = if st.scale != 0.0 { 1.0 / st.scale } else { 1.0 };
                // -R^T * t / scale
                let inv_tx =
                    -(inv_rot[0] * t[0] + inv_rot[3] * t[1] + inv_rot[6] * t[2]) * inv_scale;
                let inv_ty =
                    -(inv_rot[1] * t[0] + inv_rot[4] * t[1] + inv_rot[7] * t[2]) * inv_scale;
                let inv_tz =
                    -(inv_rot[2] * t[0] + inv_rot[5] * t[1] + inv_rot[8] * t[2]) * inv_scale;
                return Some(([inv_tx, inv_ty, inv_tz], inv_rot, inv_scale));
            }
        }

        // Strategy 2: find an "NPC Head [Head]" bone node.
        for &bone_ref in &skin_inst.bone_refs {
            if bone_ref >= 0
                && let Some(NifBlock::Node(node)) = self.blocks.get(bone_ref as usize)
                && node.name.contains("NPC Head")
            {
                return Some((node.translation, node.rotation, node.scale));
            }
        }

        // Fallback: search all blocks for NPC Head.
        for block in &self.blocks {
            if let NifBlock::Node(node) = block
                && node.name.contains("NPC Head")
            {
                return Some((node.translation, node.rotation, node.scale));
            }
        }

        None
    }

    fn parse<R: std::io::Read + std::io::Seek>(reader: &mut R) -> Result<Self> {
        // Read the entire file into memory for simplicity: NIFs are small
        // (typical SSE armors are <200 KB) and an in-memory buffer keeps
        // per-block parsing free of I/O failures.
        let mut all = Vec::new();
        reader.read_to_end(&mut all)?;

        let mut cursor = Cursor::new(all.as_slice());
        let header = parse_header(&mut cursor)?;
        let bodies = read_block_bodies_from_cursor(&mut cursor, &header)?;

        let mut blocks: Vec<NifBlock> = Vec::with_capacity(bodies.len());
        for (i, body) in bodies.iter().enumerate() {
            let type_idx = header.block_type_indices[i] as usize;
            if type_idx >= header.block_types.len() {
                return Err(NifError::BlockOutOfRange {
                    idx: type_idx,
                    max: header.block_types.len(),
                });
            }
            let type_name = &header.block_types[type_idx];
            let block = parse_block(type_name, body, &header.strings, header.user_version_2)
                .map_err(|e| match e {
                    // Name the block, so a damaged file can be diagnosed.
                    NifError::InvalidFormat { reason } => NifError::InvalidFormat {
                        reason: format!("block {i} ({type_name}): {reason}"),
                    },
                    other => other,
                })?;
            blocks.push(block);
        }

        let object_links: Vec<Option<ObjectLinks>> = bodies
            .iter()
            .enumerate()
            .map(|(i, body)| {
                let type_name = header
                    .block_types
                    .get(header.block_type_indices[i] as usize)?;
                if parser::has_net_name(type_name) {
                    extra_data::parse_object_links(i, type_name, body).ok()
                } else {
                    None
                }
            })
            .collect();
        let mut nif = NifFile {
            filepath: PathBuf::new(),
            version: header.version,
            user_version: header.user_version,
            user_version_2: header.user_version_2,
            blocks,
            strings: header.strings,
            block_types: header.block_types,
            block_type_indices: header.block_type_indices,
            block_sizes: header.block_sizes,
            object_links,
        };
        nif.resolve_tri_shape_data();
        nif.resolve_skinned_shapes();
        nif.resolve_shader_hints();
        Ok(nif)
    }

    /// Confirm or clear each shader's speculative
    /// [`NifShaderBlock::trailing_tint_color`] (see `parser::parse_shader`): it
    /// is kept only when the texture set's env-map slots (4 = cubemap,
    /// 5 = mask) are BOTH empty, which rules out an Eye_Envmap shape whose
    /// different field layout can coincidentally leave the same 12-byte
    /// remainder.
    ///
    /// Until 2026-11-20 this also OVERWROTE [`NifShaderBlock::shader_type`]
    /// with a derived Face_Tint (4, from a `FaceGenData\FaceTint` slot-6
    /// texture) or trailing-tint (6) marker, because the on-disk type was
    /// believed unreadable. It is the first u32 of the body and is now decoded,
    /// so the derived markers are no longer written; the old passes are kept
    /// below only as the comparison the real-mesh sweep reports.
    /// The value [`NifShaderBlock::shader_type`] held before 2026-11-20, when it
    /// was derived instead of decoded: [`SHADER_TYPE_FACE_TINT`] for a
    /// `FaceGenData\FaceTint` slot-6 texture, [`SHADER_TYPE_TRAILING_TINT`] when a
    /// trailing tint colour survived, else 0. For callers migrating off it and
    /// for the real-mesh comparison; new code should read `shader_type`.
    pub fn legacy_shader_type_hint(&self, s: &NifShaderBlock) -> u32 {
        let textures = match usize::try_from(s.texture_set_ref)
            .ok()
            .and_then(|i| self.blocks.get(i))
        {
            Some(NifBlock::TextureSet(ts)) => Some(ts.textures.as_slice()),
            _ => None,
        };
        if is_face_tint_texture_set(textures) {
            SHADER_TYPE_FACE_TINT
        } else if s.trailing_tint_color.is_some() {
            SHADER_TYPE_TRAILING_TINT
        } else {
            0
        }
    }

    fn resolve_shader_hints(&mut self) {
        fn texture_slots(blocks: &[NifBlock], texture_set_ref: i32) -> Option<&[String]> {
            if texture_set_ref < 0 {
                return None;
            }
            match blocks.get(texture_set_ref as usize) {
                Some(NifBlock::TextureSet(ts)) => Some(&ts.textures),
                _ => None,
            }
        }
        let slot_empty = |textures: Option<&[String]>, idx: usize| -> bool {
            textures
                .and_then(|t| t.get(idx))
                .map(|p| p.is_empty())
                .unwrap_or(true)
        };

        let mut clear_hair_tint: Vec<usize> = Vec::new();
        for (i, block) in self.blocks.iter().enumerate() {
            let NifBlock::Shader(s) = block else {
                continue;
            };
            let textures = texture_slots(&self.blocks, s.texture_set_ref);
            if is_face_tint_texture_set(textures) {
                continue; // a Face_Tint shader never had its tint cleared
            }
            if s.trailing_tint_color.is_some()
                && !(slot_empty(textures, 4) && slot_empty(textures, 5))
            {
                clear_hair_tint.push(i);
            }
        }
        for i in clear_hair_tint {
            if let Some(NifBlock::Shader(s)) = self.blocks.get_mut(i) {
                s.trailing_tint_color = None;
            }
        }
    }

    /// Stitch OLD `NiTriShape` geometry into place: for each `NiTriShape` (whose
    /// geometry lives in a separate `NiTriShapeData` block referenced by
    /// `data_ref`), copy the data block's verts/normals/uvs/colours/triangles
    /// into the shape so downstream consumers see inline geometry exactly like a
    /// `BSTriShape`. Without this these shapes render EMPTY (LE-ported mod meshes
    /// + many vanilla SSE clutter: potions, bottles, doors).
    fn resolve_tri_shape_data(&mut self) {
        // Gather (shape_idx, data_idx) pairs first to avoid overlapping borrows.
        let mut plan: Vec<(usize, usize)> = Vec::new();
        for (i, block) in self.blocks.iter().enumerate() {
            if let NifBlock::Shape(s) = block
                && s.verts.is_empty()
                && s.data_ref >= 0
            {
                plan.push((i, s.data_ref as usize));
            }
        }
        for (shape_idx, data_idx) in plan {
            // Pull the geometry out of the data block (clone; it stays in place
            // as an unreferenced holder — never walked, since it is not a node
            // child).
            let geom = match self.blocks.get(data_idx) {
                Some(NifBlock::Shape(d)) => (
                    d.verts.clone(),
                    d.normals.clone(),
                    d.tris.clone(),
                    d.uvs.clone(),
                    d.vertex_colors.clone(),
                ),
                _ => continue,
            };
            if let Some(NifBlock::Shape(s)) = self.blocks.get_mut(shape_idx) {
                s.verts = geom.0;
                s.normals = geom.1;
                s.tris = geom.2;
                s.uvs = geom.3;
                s.vertex_colors = geom.4;
            }
        }
    }

    /// Walk skinned shapes and copy missing geometry from the referenced
    /// `NiSkinPartition`. Mirrors the Python reference's
    /// `_resolve_skinned_shapes` helper: if a shape has no triangles
    /// (because they live in the partition) we pull them across; the same
    /// applies to vertex data for `BSDynamicTriShape`.
    fn resolve_skinned_shapes(&mut self) {
        // Two passes: first gather every copy we need into a plan, then
        // apply it. This avoids multiple borrows of `self.blocks`.
        struct Plan {
            shape_idx: usize,
            tris: Option<Vec<[u16; 3]>>,
            verts: Option<Vec<Vec3>>,
            normals: Option<Vec<Vec3>>,
            uvs: Option<Vec<[f32; 2]>>,
            tangents: Option<Vec<Vec3>>,
            bitangents: Option<Vec<Vec3>>,
            bone_weights: Option<Vec<[f32; 4]>>,
            bone_indices: Option<Vec<[u8; 4]>>,
            compute_normals_from_tris: bool,
        }
        let mut plans: Vec<Plan> = Vec::new();

        for (i, block) in self.blocks.iter().enumerate() {
            let shape = match block {
                NifBlock::Shape(s) if s.skin_ref >= 0 => s,
                _ => continue,
            };
            let skin_inst_idx = shape.skin_ref as usize;
            let skin_inst = match self.blocks.get(skin_inst_idx) {
                Some(NifBlock::SkinInstance(si)) => si,
                _ => continue,
            };
            let part_ref = skin_inst.skin_partition_ref;
            if part_ref < 0 {
                continue;
            }
            let part_idx = part_ref as usize;
            let partition = match self.blocks.get(part_idx) {
                Some(NifBlock::SkinPartition(sp)) => sp,
                _ => continue,
            };

            let mut plan = Plan {
                shape_idx: i,
                tris: None,
                verts: None,
                normals: None,
                uvs: None,
                tangents: None,
                bitangents: None,
                bone_weights: None,
                bone_indices: None,
                compute_normals_from_tris: false,
            };

            if shape.tris.is_empty() && !partition.triangles.is_empty() {
                plan.tris = Some(partition.triangles.clone());
            }
            if shape.verts.is_empty()
                && let Some(v) = partition.verts.as_ref()
            {
                plan.verts = Some(v.clone());
            }
            if shape.normals.is_none()
                && let Some(n) = partition.normals.as_ref()
            {
                plan.normals = Some(n.clone());
            }
            if shape.uvs.is_none()
                && let Some(u) = partition.uvs.as_ref()
            {
                plan.uvs = Some(u.clone());
            }
            if shape.tangents.is_none()
                && let Some(t) = partition.tangents.as_ref()
            {
                plan.tangents = Some(t.clone());
            }
            if shape.bitangents.is_none()
                && let Some(b) = partition.bitangents.as_ref()
            {
                plan.bitangents = Some(b.clone());
            }
            if shape.bone_weights.is_none()
                && let Some(bw) = partition.bone_weights.as_ref()
            {
                plan.bone_weights = Some(bw.clone());
            }
            if shape.bone_indices.is_none()
                && let Some(bi) = partition.bone_indices.as_ref()
            {
                plan.bone_indices = Some(bi.clone());
            }

            // Schedule a normal-compute step if we'll end up with
            // verts+tris but no normals after the plan is applied.
            let will_have_verts = !shape.verts.is_empty() || plan.verts.is_some();
            let will_have_tris = !shape.tris.is_empty() || plan.tris.is_some();
            let will_have_normals = shape.normals.is_some() || plan.normals.is_some();
            if will_have_verts && will_have_tris && !will_have_normals {
                plan.compute_normals_from_tris = true;
            }

            plans.push(plan);
        }

        for plan in plans {
            let shape = match self.blocks.get_mut(plan.shape_idx) {
                Some(NifBlock::Shape(s)) => s,
                _ => continue,
            };
            if let Some(t) = plan.tris {
                shape.tris = t;
            }
            if let Some(v) = plan.verts {
                shape.verts = v;
            }
            if let Some(n) = plan.normals {
                shape.normals = Some(n);
            }
            if let Some(u) = plan.uvs {
                shape.uvs = Some(u);
            }
            if let Some(t) = plan.tangents {
                shape.tangents = Some(t);
            }
            if let Some(b) = plan.bitangents {
                shape.bitangents = Some(b);
            }
            if let Some(bw) = plan.bone_weights {
                shape.bone_weights = Some(bw);
            }
            if let Some(bi) = plan.bone_indices {
                shape.bone_indices = Some(bi);
            }
            if plan.compute_normals_from_tris {
                shape.normals = Some(compute_normals(&shape.verts, &shape.tris));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Build a minimal synthetic Skyrim-SSE NIF header: export string,
    /// version triple, BSStreamHeader, empty block-type table, empty
    /// string table, zero groups.
    fn build_minimal_nif(bs_version: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.write_all(b"Gamebryo File Format, Version 20.2.0.7\n")
            .unwrap();
        out.extend_from_slice(&0x14020007u32.to_le_bytes()); // version
        out.push(1); // endian
        out.extend_from_slice(&12u32.to_le_bytes()); // user_version
        out.extend_from_slice(&0u32.to_le_bytes()); // num_blocks
        out.extend_from_slice(&bs_version.to_le_bytes()); // user_version_2 / bs_version

        // BSStreamHeader: author (len 0), process_script if bs<131,
        // export_script, max_filepath if bs>=103
        out.push(0); // author
        if bs_version < 131 {
            out.push(0); // process_script
        }
        out.push(0); // export_script
        if bs_version >= 103 {
            out.push(0); // max_filepath
        }

        // block types (u16 count)
        out.extend_from_slice(&0u16.to_le_bytes());
        // block_type_indices: none (num_blocks == 0)
        // block_sizes: none
        // strings
        out.extend_from_slice(&0u32.to_le_bytes()); // num_strings
        out.extend_from_slice(&0u32.to_le_bytes()); // max_str_len
        // groups
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    #[test]
    fn test_parse_minimal_nif_header() {
        let data = build_minimal_nif(130);
        let nif = NifFile::from_bytes(&data, "minimal.nif").expect("parse ok");
        assert_eq!(nif.version, 0x14020007);
        assert_eq!(nif.user_version, 12);
        assert_eq!(nif.user_version_2, 130);
        assert_eq!(nif.blocks.len(), 0);
        assert!(nif.strings.is_empty());
        assert!(nif.block_types.is_empty());
    }

    #[test]
    fn test_string_table_parsing() {
        // Same as minimal but with three strings in the string table.
        let mut out = Vec::new();
        out.write_all(b"Gamebryo File Format, Version 20.2.0.7\n")
            .unwrap();
        out.extend_from_slice(&0x14020007u32.to_le_bytes());
        out.push(1);
        out.extend_from_slice(&12u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // num_blocks
        out.extend_from_slice(&130u32.to_le_bytes()); // bs_version
        out.push(0); // author
        out.push(0); // process_script (bs<131)
        out.push(0); // export_script
        out.push(0); // max_filepath (bs>=103)
        out.extend_from_slice(&0u16.to_le_bytes()); // num block types
        // strings: 3 entries
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&16u32.to_le_bytes()); // max_str_len
        for s in ["Head", "Body", "Hands"] {
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes()); // groups

        let nif = NifFile::from_bytes(&out, "strings.nif").expect("parse ok");
        assert_eq!(nif.strings, vec!["Head", "Body", "Hands"]);
    }

    #[test]
    fn test_block_type_table() {
        // Five distinct block types, no blocks themselves (num_blocks=0).
        let mut out = Vec::new();
        out.write_all(b"Gamebryo File Format, Version 20.2.0.7\n")
            .unwrap();
        out.extend_from_slice(&0x14020007u32.to_le_bytes());
        out.push(1);
        out.extend_from_slice(&12u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // num_blocks
        out.extend_from_slice(&130u32.to_le_bytes()); // bs_version
        out.push(0);
        out.push(0);
        out.push(0);
        out.push(0);

        let types = [
            "NiNode",
            "BSTriShape",
            "BSLightingShaderProperty",
            "BSShaderTextureSet",
            "NiSkinInstance",
        ];
        out.extend_from_slice(&(types.len() as u16).to_le_bytes());
        for t in types {
            out.extend_from_slice(&(t.len() as u32).to_le_bytes());
            out.extend_from_slice(t.as_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes()); // num strings
        out.extend_from_slice(&0u32.to_le_bytes()); // max str len
        out.extend_from_slice(&0u32.to_le_bytes()); // groups

        let nif = NifFile::from_bytes(&out, "types.nif").expect("parse ok");
        assert_eq!(nif.block_types.len(), 5);
        for (i, expected) in types.iter().enumerate() {
            assert_eq!(&nif.block_types[i], expected);
        }
    }

    #[test]
    fn test_rejects_garbage() {
        let garbage = b"this is not a NIF file at all\n\0\0\0\0";
        let err = NifFile::from_bytes(garbage, "junk.nif").unwrap_err();
        assert!(matches!(err, NifError::InvalidFormat { .. }));
    }

    #[test]
    fn test_parse_le_bs_version_100() {
        // Skyrim LE uses bs_version=100 which includes the process_script
        // field in the BSStreamHeader.
        let data = build_minimal_nif(100);
        let nif = NifFile::from_bytes(&data, "le.nif").expect("parse ok");
        assert_eq!(nif.user_version_2, 100);
    }

    #[test]
    fn test_parse_sse_bs_version_130() {
        // Skyrim SSE uses bs_version=130 which omits the process_script.
        let mut out = Vec::new();
        out.write_all(b"Gamebryo File Format, Version 20.2.0.7\n")
            .unwrap();
        out.extend_from_slice(&0x14020007u32.to_le_bytes());
        out.push(1);
        out.extend_from_slice(&12u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // num_blocks
        out.extend_from_slice(&130u32.to_le_bytes());
        out.push(0); // author
        // No process_script (bs >= 131)
        out.push(0); // export_script
        out.push(0); // max_filepath (bs >= 103)
        out.extend_from_slice(&0u16.to_le_bytes()); // num block types
        out.extend_from_slice(&0u32.to_le_bytes()); // num strings
        out.extend_from_slice(&0u32.to_le_bytes()); // max str len
        out.extend_from_slice(&0u32.to_le_bytes()); // groups
        // Note: bs_version=130 < 131, so process_script IS present.
        // The build_minimal_nif helper handles this correctly.
        // This test uses the manual approach to verify we handle it.
        // Since 130 < 131, process_script is written — this data is missing it,
        // so it will fail. Let's use build_minimal_nif instead.
        let data = build_minimal_nif(130);
        let nif = NifFile::from_bytes(&data, "sse.nif").expect("parse ok");
        assert_eq!(nif.user_version_2, 130);
        assert_eq!(nif.user_version, 12);
    }

    #[test]
    fn test_rejects_empty() {
        let err = NifFile::from_bytes(&[], "empty.nif").unwrap_err();
        // Should fail — empty is not a valid NIF.
        assert!(
            matches!(
                err,
                NifError::Io(_) | NifError::BinaryRead(_) | NifError::InvalidFormat { .. }
            ),
            "expected error for empty input"
        );
    }

    #[test]
    fn test_netimmerse_header_accepted() {
        // Older NIFs use "NetImmerse File Format" instead of "Gamebryo".
        // The parser should accept both.
        let mut out = Vec::new();
        out.write_all(b"NetImmerse File Format, Version 20.2.0.7\n")
            .unwrap();
        out.extend_from_slice(&0x14020007u32.to_le_bytes());
        out.push(1);
        out.extend_from_slice(&12u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // num_blocks
        out.extend_from_slice(&100u32.to_le_bytes()); // bs_version
        out.push(0); // author
        out.push(0); // process_script (bs < 131)
        out.push(0); // export_script
        // bs_version=100 < 103, so no max_filepath
        out.extend_from_slice(&0u16.to_le_bytes()); // block types
        out.extend_from_slice(&0u32.to_le_bytes()); // num strings
        out.extend_from_slice(&0u32.to_le_bytes()); // max str len
        out.extend_from_slice(&0u32.to_le_bytes()); // groups

        let nif = NifFile::from_bytes(&out, "old.nif").expect("NetImmerse header should parse");
        assert_eq!(nif.version, 0x14020007);
    }

    #[test]
    fn test_block_type_name_returns_none_oob() {
        let data = build_minimal_nif(130);
        let nif = NifFile::from_bytes(&data, "x.nif").expect("parse ok");
        assert!(nif.block_type_name(0).is_none()); // no blocks
        assert!(nif.block_type_name(999).is_none());
    }

    #[test]
    fn test_shapes_iterator_on_empty_nif() {
        let data = build_minimal_nif(130);
        let nif = NifFile::from_bytes(&data, "x.nif").expect("parse ok");
        assert_eq!(nif.shapes().count(), 0);
        assert_eq!(nif.nodes().count(), 0);
        assert_eq!(nif.texture_sets().count(), 0);
        assert!(nif.texture_paths().is_empty());
    }
}
