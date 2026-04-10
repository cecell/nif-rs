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

mod blocks;
mod error;
mod parser;

pub use blocks::{
    Mat3, NifBlock, NifNodeBlock, NifShaderBlock, NifShapeBlock, NifSkinDataBlock,
    NifSkinInstanceBlock, NifSkinPartitionBlock, NifTextureSetBlock, Rgba, SkinTransform, Vec3,
};
pub use error::{NifError, Result};

use parser::{compute_normals, parse_block, parse_header, read_block_bodies_from_cursor};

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
    /// `user_version_2` (also called `bs_version`) — `100` for LE,
    /// `130` for SSE.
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
            let block = parse_block(type_name, body, &header.strings, header.user_version_2)?;
            blocks.push(block);
        }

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
        };
        nif.resolve_skinned_shapes();
        Ok(nif)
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
            if shape.verts.is_empty() && let Some(v) = partition.verts.as_ref() {
                plan.verts = Some(v.clone());
            }
            if shape.normals.is_none() && let Some(n) = partition.normals.as_ref() {
                plan.normals = Some(n.clone());
            }
            if shape.uvs.is_none() && let Some(u) = partition.uvs.as_ref() {
                plan.uvs = Some(u.clone());
            }
            if shape.tangents.is_none() && let Some(t) = partition.tangents.as_ref() {
                plan.tangents = Some(t.clone());
            }
            if shape.bitangents.is_none() && let Some(b) = partition.bitangents.as_ref() {
                plan.bitangents = Some(b.clone());
            }
            if shape.bone_weights.is_none() && let Some(bw) = partition.bone_weights.as_ref() {
                plan.bone_weights = Some(bw.clone());
            }
            if shape.bone_indices.is_none() && let Some(bi) = partition.bone_indices.as_ref() {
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
}
