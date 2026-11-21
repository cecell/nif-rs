//! Low-level NIF header + block parsing routines.
//!
//! The parser is split into two phases:
//!
//! 1. [`parse_header`] reads the newline-terminated export string, version
//!    triple, BSStreamHeader metadata, block-type table, per-block type
//!    indices, per-block size table, string table, and group table. It
//!    returns a fully populated [`Header`] plus the byte offset of the
//!    first block body.
//! 2. [`parse_block`] decodes a single block's body given its block-type
//!    string, raw bytes, the parsed string table and `bs_version`. Unknown
//!    block types are wrapped in [`NifBlock::Other`] so that indices stay
//!    aligned.

use std::io::{Cursor, Read, Seek, SeekFrom};

use binary_io::{BinaryReadExt, BinaryReadSeekExt};

use crate::blocks::{
    Mat3, NifBlock, NifNodeBlock, NifShaderBlock, NifShapeBlock, NifSkinDataBlock,
    NifSkinInstanceBlock, NifSkinPartitionBlock, NifTextureSetBlock, Rgba, SkinTransform, Vec3,
};
use crate::error::{NifError, Result};

/// Parsed NIF header (everything before the first block body).
pub(crate) struct Header {
    pub version: u32,
    pub user_version: u32,
    pub user_version_2: u32,
    pub block_types: Vec<String>,
    pub block_type_indices: Vec<u16>,
    pub block_sizes: Vec<u32>,
    pub strings: Vec<String>,
    pub data_start: u64,
}

/// Windows-1252 code points for bytes 0x80..=0x9F (the five bytes 1252 leaves
/// undefined map to the C1 control of the same value, as WHATWG does).
const CP1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Decode a NIF string: as UTF-8 when the bytes are valid UTF-8, otherwise as
/// Windows-1252 (Bethesda's tools write the ANSI code page). Every byte maps
/// to a character, so nothing becomes U+FFFD and the original bytes can be
/// recovered by applying the same rule in reverse. (Until 2026-11-20 this was
/// `from_utf8_lossy`, which turned every non-UTF-8 byte into U+FFFD.)
pub fn decode_nif_string(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9F => CP1252_80_9F[(b - 0x80) as usize],
                _ => b as char,
            })
            .collect(),
    }
}

/// Inverse of [`decode_nif_string`] for a string that is to be WRITTEN: pure
/// ASCII is written as is; otherwise UTF-8 when `prefer_utf8` (the original
/// bytes were non-ASCII UTF-8), else Windows-1252. `None` when a character has
/// no Windows-1252 byte (only possible on the 1252 path).
pub fn encode_nif_string(text: &str, prefer_utf8: bool) -> Option<Vec<u8>> {
    if text.is_ascii() || prefer_utf8 {
        return Some(text.as_bytes().to_vec());
    }
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        let cp = c as u32;
        if cp < 0x80 || (0xA0..=0xFF).contains(&cp) {
            out.push(cp as u8);
        } else if let Some(i) = CP1252_80_9F.iter().position(|&x| x == c) {
            out.push(0x80 + i as u8);
        } else {
            return None;
        }
    }
    Some(out)
}

/// Read the export header up to (and consuming) the first `\n` byte.
fn read_export_header<R: Read>(r: &mut R) -> Result<String> {
    let mut bytes = Vec::with_capacity(64);
    loop {
        let b = r.read_u8()?;
        if b == b'\n' {
            break;
        }
        bytes.push(b);
        if bytes.len() > 256 {
            return Err(NifError::InvalidFormat {
                reason: "export string exceeds 256 bytes".into(),
            });
        }
    }
    String::from_utf8(bytes).map_err(|e| NifError::InvalidFormat {
        reason: format!("export string not UTF-8: {e}"),
    })
}

/// Read a BSStreamHeader "ShortString" — one byte of length, then that many bytes.
fn read_short_string<R: Read>(r: &mut R) -> Result<Vec<u8>> {
    let len = r.read_u8()? as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).map_err(NifError::Io)?;
    Ok(buf)
}

/// Bytes left between the current position and the end of the stream.
fn stream_remaining<R: Seek>(r: &mut R) -> Result<u64> {
    let pos = r.stream_position()?;
    let end = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(pos))?;
    Ok(end.saturating_sub(pos))
}

/// Reject a file-declared element count whose minimum encoded size cannot fit
/// in what is left of the stream. Runs BEFORE any allocation sized by `count`.
fn check_count<R: Seek>(r: &mut R, what: &str, count: u64, min_elem_size: u64) -> Result<()> {
    let remaining = stream_remaining(r)?;
    if count.saturating_mul(min_elem_size) > remaining {
        return Err(NifError::InvalidFormat {
            reason: format!(
                "{what} count {count} (x{min_elem_size} bytes) exceeds the {remaining} bytes left"
            ),
        });
    }
    Ok(())
}

/// Read `len` bytes after checking they exist (no allocation sized by an
/// unchecked file value).
fn read_checked_bytes<R: Read + Seek>(r: &mut R, what: &str, len: usize) -> Result<Vec<u8>> {
    check_count(r, what, len as u64, 1)?;
    Ok(r.read_bytes(len)?)
}

/// Parse everything from the start of the stream up to the first block body.
pub(crate) fn parse_header<R: Read + Seek>(r: &mut R) -> Result<Header> {
    let export = read_export_header(r)?;
    if !export.starts_with("Gamebryo") && !export.starts_with("NetImmerse") {
        return Err(NifError::InvalidFormat {
            reason: format!("expected Gamebryo/NetImmerse header, got {export:?}"),
        });
    }

    let version = r.read_u32_le()?;
    let _endian = r.read_u8()?;
    let user_version = r.read_u32_le()?;
    let num_blocks = r.read_u32_le()? as usize;
    let user_version_2 = r.read_u32_le()?;

    // Skyrim LE = bsver 83, SE = bsver 100 (130 = Fallout 4). This parser
    // accepts any non-zero version and leaves the LE/SE/other verdict to
    // `compat::check_compat`; consumers that need a supported-format gate
    // (nif-ffi) apply it themselves.
    if version == 0 {
        return Err(NifError::UnsupportedVersion {
            version,
            user_version,
            user_version_2,
        });
    }

    // BSStreamHeader
    let _author = read_short_string(r)?;
    if user_version_2 < 131 {
        let _process_script = read_short_string(r)?;
    }
    let _export_script = read_short_string(r)?;
    if user_version_2 >= 103 {
        let _max_filepath = read_short_string(r)?;
    }

    // Block-type table
    let num_block_types = r.read_u16_le()? as usize;
    let mut block_types = Vec::with_capacity(num_block_types);
    for _ in 0..num_block_types {
        let tl = r.read_u32_le()? as usize;
        let bytes = read_checked_bytes(r, "block type name length", tl)?;
        block_types.push(decode_nif_string(&bytes));
    }

    // Per-block type indices (u16) + sizes (u32): 6 bytes per block.
    check_count(r, "block", num_blocks as u64, 6)?;
    let mut block_type_indices = Vec::with_capacity(num_blocks);
    for _ in 0..num_blocks {
        block_type_indices.push(r.read_u16_le()?);
    }

    // Per-block sizes
    let mut block_sizes = Vec::with_capacity(num_blocks);
    for _ in 0..num_blocks {
        block_sizes.push(r.read_u32_le()?);
    }

    // String table
    let num_strings = r.read_u32_le()? as usize;
    let _max_str_len = r.read_u32_le()?;
    check_count(r, "string", num_strings as u64, 4)?;
    let mut strings = Vec::with_capacity(num_strings);
    for _ in 0..num_strings {
        let sl = r.read_u32_le()? as usize;
        let bytes = read_checked_bytes(r, "string length", sl)?;
        strings.push(decode_nif_string(&bytes));
    }

    // Groups
    let num_groups = r.read_u32_le()?;
    if num_groups > 0 {
        check_count(r, "group", num_groups as u64, 4)?;
        r.skip_bytes(num_groups as u64 * 4)?;
    }

    let data_start = r.stream_position()?;

    Ok(Header {
        version,
        user_version,
        user_version_2,
        block_types,
        block_type_indices,
        block_sizes,
        strings,
        data_start,
    })
}

/// Mutable byte-slice reader mirroring the Python `struct.unpack_from` +
/// explicit `pos` pattern used throughout `src_nif_handler/nif_parser.py`.
///
/// Operating on an in-memory slice keeps each block's decode entirely local
/// — ending a block early (because of an unknown variant) cannot desync the
/// outer file cursor.
struct Br<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Br<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn need(&self, n: usize) -> Result<()> {
        if self.remaining() < n {
            Err(NifError::InvalidFormat {
                reason: format!(
                    "block body truncated: wanted {n} bytes at pos {pos}, have {rem}",
                    pos = self.pos,
                    rem = self.remaining()
                ),
            })
        } else {
            Ok(())
        }
    }

    fn advance(&mut self, n: usize) -> Result<()> {
        self.need(n)?;
        self.pos += n;
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8> {
        self.need(1)?;
        let v = self.data[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn read_u16_le(&mut self) -> Result<u16> {
        self.need(2)?;
        let v = u16::from_le_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    fn read_u32_le(&mut self) -> Result<u32> {
        self.need(4)?;
        let bytes: [u8; 4] = self.data[self.pos..self.pos + 4].try_into().unwrap();
        self.pos += 4;
        Ok(u32::from_le_bytes(bytes))
    }

    fn read_i32_le(&mut self) -> Result<i32> {
        Ok(self.read_u32_le()? as i32)
    }

    fn read_u64_le(&mut self) -> Result<u64> {
        self.need(8)?;
        let bytes: [u8; 8] = self.data[self.pos..self.pos + 8].try_into().unwrap();
        self.pos += 8;
        Ok(u64::from_le_bytes(bytes))
    }

    fn read_f32_le(&mut self) -> Result<f32> {
        self.need(4)?;
        let bytes: [u8; 4] = self.data[self.pos..self.pos + 4].try_into().unwrap();
        self.pos += 4;
        Ok(f32::from_le_bytes(bytes))
    }

    /// Decode one IEEE-754 binary16 half-float to `f32`.
    fn read_f16_le(&mut self) -> Result<f32> {
        let raw = self.read_u16_le()?;
        Ok(half_to_f32(raw))
    }

    fn read_vec3(&mut self) -> Result<Vec3> {
        Ok([
            self.read_f32_le()?,
            self.read_f32_le()?,
            self.read_f32_le()?,
        ])
    }

    fn read_mat3(&mut self) -> Result<Mat3> {
        let mut m = [0f32; 9];
        for slot in &mut m {
            *slot = self.read_f32_le()?;
        }
        Ok(m)
    }
}

/// Convert IEEE-754 binary16 to `f32`.
fn half_to_f32(h: u16) -> f32 {
    let sign = (h >> 15) & 1;
    let exp = ((h >> 10) & 0x1F) as i32;
    let frac = (h & 0x3FF) as u32;
    let value = match exp {
        0 => {
            if frac == 0 {
                0.0
            } else {
                // subnormal
                (frac as f32 / 1024.0) * 2f32.powi(-14)
            }
        }
        31 => {
            if frac == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + frac as f32 / 1024.0) * 2f32.powi(exp - 15),
    };
    if sign == 1 { -value } else { value }
}

fn resolve_string(strings: &[String], idx: i32) -> String {
    if idx < 0 {
        return String::new();
    }
    let u = idx as usize;
    if u < strings.len() {
        strings[u].clone()
    } else {
        String::new()
    }
}

/// Read the `NiObjectNET` prefix: name index, extra-data refs, controller
/// ref. Returns the resolved name string.
fn parse_niobject_net(r: &mut Br<'_>, strings: &[String]) -> Result<String> {
    let name_idx = r.read_i32_le()?;
    let num_extra = r.read_u32_le()? as usize;
    r.advance(num_extra * 4)?; // extra-data refs
    r.advance(4)?; // controller ref
    Ok(resolve_string(strings, name_idx))
}

/// Read the `NiAVObject` prefix: flags + transform + collision ref. The
/// Flags field itself is a `ushort` (bit 0 = Hidden — see
/// [`crate::NIF_HIDDEN_BIT`]); Bethesda streams pad it to 4 bytes, so the
/// trailing 2 bytes are discarded.
fn parse_niavobject(r: &mut Br<'_>) -> Result<(u16, Vec3, Mat3, f32)> {
    let flags = r.read_u16_le()?;
    r.advance(2)?; // flags padding (uint32-aligned for bs_version > 26)
    let translation = r.read_vec3()?;
    let rotation = r.read_mat3()?;
    let scale = r.read_f32_le()?;
    r.advance(4)?; // collision object ref
    Ok((flags, translation, rotation, scale))
}

/// Dispatch a single block body to the right sub-parser based on its
/// block-type string. Unknown block types return [`NifBlock::Other`] with
/// the raw bytes preserved so indices stay valid.
pub(crate) fn parse_block(
    type_name: &str,
    raw: &[u8],
    strings: &[String],
    bs_version: u32,
) -> Result<NifBlock> {
    if is_node_type(type_name) {
        return parse_node(type_name, raw, strings).map(NifBlock::Node);
    }
    // OLD/LE geometry family: NiTriShape references its geometry in a separate
    // NiTriShapeData block (unlike BSTriShape's inline geometry). Parse the shape
    // header + the data block; `resolve_tri_shape_data` stitches them together.
    // BSLODTriShape = NiTriShape + three trailing LOD sizes (nif.xml); the
    // trailing fields are not read, so it shares the NiTriShape header parse.
    if matches!(type_name, "NiTriShape" | "NiTriStrips" | "BSLODTriShape") {
        // Both share the NiTriBasedGeom (NiGeometry) header; they differ only in
        // the topology of their referenced data block (triangle list vs strips).
        return parse_ni_tri_shape(type_name, raw, strings).map(NifBlock::Shape);
    }
    if type_name == "NiTriShapeData" {
        return parse_ni_tri_shape_data(type_name, raw).map(NifBlock::Shape);
    }
    if type_name == "NiTriStripsData" {
        return parse_ni_tri_strips_data(type_name, raw).map(NifBlock::Shape);
    }
    // Particle systems (fire/sparks/dust). We don't decode particle geometry or
    // the flipbook animation; parse only the placement transform + shader ref so a
    // consumer can render a static billboard from the shader's Source Texture.
    if matches!(type_name, "NiParticleSystem" | "BSStripParticleSystem") {
        return parse_particle_system(type_name, raw, strings).map(NifBlock::Shape);
    }
    if is_shape_type(type_name) {
        return parse_shape(type_name, raw, strings, bs_version).map(NifBlock::Shape);
    }
    if is_shader_type(type_name) {
        if type_name == "BSLightingShaderProperty" {
            return parse_shader(type_name, raw, strings).map(NifBlock::Shader);
        }
        if type_name == "BSEffectShaderProperty" {
            return Ok(NifBlock::Shader(parse_effect_shader(type_name, raw)));
        }
    }
    if type_name == "BSShaderTextureSet" {
        return parse_texture_set(raw).map(NifBlock::TextureSet);
    }
    if is_skin_instance_type(type_name) {
        return parse_skin_instance(type_name, raw).map(NifBlock::SkinInstance);
    }
    if type_name == "NiSkinData" {
        return parse_skin_data(raw).map(NifBlock::SkinData);
    }
    if type_name == "NiSkinPartition" {
        // Skyrim LE (bs_version 83) uses a different partition layout the
        // Python reference refused to decode — mirror that by storing the
        // raw bytes. SE (100) and later take the packed global-vertex layout.
        if bs_version >= 100 {
            return parse_skin_partition(raw).map(NifBlock::SkinPartition);
        }
    }
    Ok(NifBlock::Other {
        block_type: type_name.to_string(),
        raw: raw.to_vec(),
    })
}

/// Node / shape block types whose body starts with `NiObjectNET` (name index
/// at offset 0). Excludes the bare `NiTriShapeData` / `NiTriStripsData` holders.
pub(crate) fn has_net_name(t: &str) -> bool {
    is_node_type(t)
        || is_shape_type(t)
        || matches!(
            t,
            "NiTriShape"
                | "NiTriStrips"
                | "BSLODTriShape"
                | "NiParticleSystem"
                | "BSStripParticleSystem"
        )
}

pub(crate) fn is_node_type(t: &str) -> bool {
    matches!(
        t,
        "NiNode"
            | "BSFadeNode"
            | "NiBillboardNode"
            | "BSLeafAnimNode"
            | "BSTreeNode"
            | "BSMultiBoundNode"
            | "BSOrderedNode"
            | "BSValueNode"
            | "BSBlastNode"
            | "BSDamageStage"
            | "BSDebrisNode"
            | "BSMasterParticleSystem"
            | "NiSwitchNode"
            | "NiLODNode"
            | "NiSortAdjustNode"
            | "NiBone"
            | "NiCollisionSwitch"
            | "AvoidNode"
            | "RootCollisionNode"
            | "NiBSAnimationNode"
            | "NiBSParticleNode"
            | "BSRangeNode"
            | "BSDistantObjectInstancedNode"
            | "JPSJigsawNode"
    )
}

fn is_shape_type(t: &str) -> bool {
    matches!(
        t,
        "BSTriShape" | "BSDynamicTriShape" | "BSMeshLODTriShape" | "BSSubIndexTriShape"
    )
}

fn is_shader_type(t: &str) -> bool {
    matches!(t, "BSLightingShaderProperty" | "BSEffectShaderProperty")
}

fn is_skin_instance_type(t: &str) -> bool {
    matches!(t, "NiSkinInstance" | "BSDismemberSkinInstance")
}

fn parse_node(type_name: &str, raw: &[u8], strings: &[String]) -> Result<NifNodeBlock> {
    let mut r = Br::new(raw);
    let name = parse_niobject_net(&mut r, strings)?;
    let (flags, translation, rotation, scale) = parse_niavobject(&mut r)?;
    let num_children = r.read_u32_le()? as usize;
    r.need(num_children.saturating_mul(4))?;
    let mut children = Vec::with_capacity(num_children);
    for _ in 0..num_children {
        children.push(r.read_i32_le()?);
    }
    // num_effects + effects are intentionally skipped (Python reference).
    Ok(NifNodeBlock {
        block_type: type_name.to_string(),
        name,
        translation,
        rotation,
        scale,
        children,
        flags,
    })
}

/// Parse a `NiParticleSystem` / `BSStripParticleSystem` far enough to recover its
/// placement transform and its shader-property ref (the flame/effect texture),
/// leaving the geometry EMPTY. In SSE these inherit the BSGeometry-style header —
/// the same `NiObjectNET + NiAVObject + bounding sphere(16) + skin + shader + alpha`
/// prefix `parse_shape` reads — so we reuse it and stop before the vertex data (the
/// per-particle geometry + flipbook animation aren't decoded). A consumer renders a
/// static billboard from the shader's Source Texture at `translation`.
fn parse_particle_system(type_name: &str, raw: &[u8], strings: &[String]) -> Result<NifShapeBlock> {
    let mut r = Br::new(raw);
    let name = parse_niobject_net(&mut r, strings)?;
    let (flags, translation, rotation, scale) = parse_niavobject(&mut r)?;
    let (mut skin_ref, mut shader_ref, mut alpha_ref) = (-1i32, -1i32, -1i32);
    // Bounding sphere (16) + skin ref + shader ref + alpha ref, defensively.
    if r.remaining() >= 16 + 12 {
        r.advance(16)?;
        skin_ref = r.read_i32_le()?;
        shader_ref = r.read_i32_le()?;
        alpha_ref = r.read_i32_le()?;
    }
    Ok(NifShapeBlock {
        block_type: type_name.to_string(),
        name,
        translation,
        rotation,
        scale,
        verts: Vec::new(),
        normals: None,
        tris: Vec::new(),
        vertex_colors: None,
        uvs: None,
        tangents: None,
        bitangents: None,
        skin_ref,
        shader_ref,
        alpha_ref,
        bone_weights: None,
        bone_indices: None,
        data_ref: -1,
        flags,
    })
}

/// Decode one component of a packed SSE vertex-record `ByteVector3` (Normal,
/// Tangent) or a lone bitangent Y/Z byte: an UNSIGNED byte mapped to
/// `[-1, 1]` as `b / 255 * 2 - 1` — the same mapping NifSkope's `ByteVector3`
/// reader and its own bitangent Y/Z decode use (`gl/bsshape.cpp`, NifSkope,
/// BSD-3-Clause, Copyright (c) 2005-2015 NIF File Format Library and Tools).
/// Reading these bytes as SIGNED `i8 / 127` instead (the ported Python
/// reference's convention, used here until 2026-10-01) is not a small
/// precision error: every component's sign flips about the 0x80 midpoint
/// (`+0.5` -> `-0.5`), so a stored normal comes back pointing roughly
/// AWAY from its own triangle (measured on a FaceGen NIF's hair shape:
/// mean dot with the winding normal -0.53 signed vs +0.99 unsigned). Because
/// the flip is per-component and discontinuous at zero, neighbouring hair
/// cards whose true normals straddle an axis got wildly different shading
/// normals -- the hard, card-shaped dark blocks on every FaceGen hair render.
fn unorm_byte(b: u8) -> f32 {
    b as f32 / 255.0 * 2.0 - 1.0
}

fn parse_shape(
    type_name: &str,
    raw: &[u8],
    strings: &[String],
    bs_version: u32,
) -> Result<NifShapeBlock> {
    let mut r = Br::new(raw);
    let name = parse_niobject_net(&mut r, strings)?;
    let (flags, translation, rotation, scale) = parse_niavobject(&mut r)?;

    // Bounding sphere (center + radius) = 16 bytes
    r.advance(16)?;

    let skin_ref = r.read_i32_le()?;
    let shader_ref = r.read_i32_le()?;
    let alpha_ref = r.read_i32_le()?;

    let vertex_desc = r.read_u64_le()?;
    let vf = ((vertex_desc >> 44) & 0xFFF) as u32;

    let has_vertex = vf & 0x001 != 0;
    let has_uv = vf & 0x002 != 0;
    let has_normal = vf & 0x008 != 0;
    let has_tangent = vf & 0x010 != 0;
    let has_color = vf & 0x020 != 0;
    let has_skinning = vf & 0x040 != 0;
    // VF_EYEDATA (bit 8, 0x100): an extra per-vertex f32 (eye-tracking/env-map
    // data) trailing the record, set on eye shapes specifically (verified:
    // `FemaleEyesHumanIceBlue`'s vertex_desc is 0x55a vs a non-eye skinned
    // shape's 0x45a — the ONLY bit difference is 0x100). Missing this shifted
    // every field of every LATER vertex by 4 bytes, producing cascading
    // garbage positions/normals/UVs (root cause of the FaceGen capture eye
    // render defect: the eyeball's iris/pupil UV read as noise).
    let has_eye_data = vf & 0x100 != 0;

    // bs_version >= 130 is Fallout 4 (u32 num_tris); both Skyrim LE (83) and SE
    // (100) use u16, so for Skyrim this branch is never taken (nif.xml
    // BSTriShape "Num Triangles": uint #BS_GTE_130#, ushort #BS_LT_130#).
    let num_tris = if bs_version >= 130 {
        r.read_u32_le()? as usize
    } else {
        r.read_u16_le()? as usize
    };
    let num_verts = r.read_u16_le()? as usize;
    let data_size = r.read_u32_le()?;

    let mut verts: Vec<Vec3> = Vec::new();
    let mut normals: Vec<Vec3> = Vec::new();
    let mut vertex_colors: Vec<Rgba> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut tangents: Vec<Vec3> = Vec::new();
    let mut bitangents_x: Vec<f32> = Vec::new();
    let mut bitangents_y: Vec<f32> = Vec::new();
    let mut bitangents_z: Vec<f32> = Vec::new();
    let mut bone_weights_list: Vec<[f32; 4]> = Vec::new();
    let mut bone_indices_list: Vec<[u8; 4]> = Vec::new();
    let mut tris: Vec<[u16; 3]> = Vec::new();

    if data_size > 0 && has_vertex {
        // The low nibble of `vertex_desc` is the file's own declared
        // per-vertex byte count in 4-byte words (0 for some legacy/degenerate
        // shapes, in which case there's no declared stride to self-correct
        // against — the per-field reads below are the only source of truth).
        // Re-seeking to it at the top of every vertex, rather than trusting
        // the sum of the per-field reads to land exactly on the next vertex,
        // means an unhandled future flag bit cascades a silent field-shift
        // into just ONE vertex instead of every later one — the failure mode
        // the missing VF_EYEDATA bit produced before `has_eye_data` was added.
        let vertex_start = r.pos;
        let stride = ((vertex_desc & 0xF) * 4) as usize;
        for i in 0..num_verts {
            if stride != 0 {
                r.pos = vertex_start + i * stride;
            }
            // Position x, y, z
            let vx = r.read_f32_le()?;
            let vy = r.read_f32_le()?;
            let vz = r.read_f32_le()?;
            verts.push([vx, vy, vz]);

            // Bitangent X lives in the 4-byte position padding slot when
            // tangents are present; otherwise we just discard the padding.
            if has_tangent {
                let bx = r.read_f32_le()?;
                bitangents_x.push(bx);
            } else {
                r.advance(4)?;
            }

            if has_uv {
                let u = r.read_f16_le()?;
                let v = r.read_f16_le()?;
                uvs.push([u, v]);
            }

            if has_normal {
                let nx = r.read_u8()?;
                let ny = r.read_u8()?;
                let nz = r.read_u8()?;
                normals.push([unorm_byte(nx), unorm_byte(ny), unorm_byte(nz)]);
                // Bitangent Y (unsigned byte after normal)
                let by_byte = r.read_u8()?;
                if has_tangent {
                    bitangents_y.push(unorm_byte(by_byte));
                }
            }

            // Gated on has_normal && has_tangent (nif.xml's 0x18 =
            // VF_Normal|VF_Tangent condition for this field), not has_tangent
            // alone: every real SSE BSVertexDesc sets both flags together, so
            // this is a no-op in practice, but has_tangent-without-has_normal
            // would otherwise push `tangents`/`bitangents_z` every vertex
            // while `bitangents_y` above (nested inside the `has_normal`
            // block) stayed empty — a length desync between the three
            // bitangent components (harmless today only because the
            // downstream combine at this function's end already requires all
            // three to be the same length before zipping them).
            if has_normal && has_tangent {
                // Tangent (ByteVector3) then Bitangent Z — all unsigned
                // bytes, see `unorm_byte` (NOT the Python reference's signed
                // tangent read).
                let tx = r.read_u8()?;
                let ty = r.read_u8()?;
                let tz = r.read_u8()?;
                let bz_byte = r.read_u8()?;
                tangents.push([unorm_byte(tx), unorm_byte(ty), unorm_byte(tz)]);
                bitangents_z.push(unorm_byte(bz_byte));
            }

            if has_color {
                let cr = r.read_u8()?;
                let cg = r.read_u8()?;
                let cb = r.read_u8()?;
                let ca = r.read_u8()?;
                vertex_colors.push([
                    cr as f32 / 255.0,
                    cg as f32 / 255.0,
                    cb as f32 / 255.0,
                    ca as f32 / 255.0,
                ]);
            }

            if has_skinning {
                let w0 = r.read_f16_le()?;
                let w1 = r.read_f16_le()?;
                let w2 = r.read_f16_le()?;
                let w3 = r.read_f16_le()?;
                let i0 = r.read_u8()?;
                let i1 = r.read_u8()?;
                let i2 = r.read_u8()?;
                let i3 = r.read_u8()?;
                bone_weights_list.push([w0, w1, w2, w3]);
                bone_indices_list.push([i0, i1, i2, i3]);
            }

            if has_eye_data {
                r.advance(4)?; // Eye Data (f32), trails the per-vertex record.
            }
        }

        for _ in 0..num_tris {
            let v0 = r.read_u16_le()?;
            let v1 = r.read_u16_le()?;
            let v2 = r.read_u16_le()?;
            tris.push([v0, v1, v2]);
        }
    } else if type_name == "BSDynamicTriShape" && num_verts > 0 {
        // BSDynamicTriShape keeps positions in a dynamic vertex block that
        // follows the static header. Each position is a Vector4 (x, y, z,
        // w) so the stride is 16 bytes even though we only keep x/y/z.
        let _dyn_data_size = r.read_u32_le()?;
        let vert_data_size = r.read_u32_le()?;
        if vert_data_size > 0 {
            for _ in 0..num_verts {
                let vx = r.read_f32_le()?;
                let vy = r.read_f32_le()?;
                let vz = r.read_f32_le()?;
                r.advance(4)?; // w padding
                verts.push([vx, vy, vz]);
            }
        }
        // triangles are expected to live in the NiSkinPartition
    }

    let mut final_bitangents: Option<Vec<Vec3>> = None;
    if !bitangents_x.is_empty()
        && bitangents_x.len() == bitangents_y.len()
        && bitangents_x.len() == bitangents_z.len()
    {
        final_bitangents = Some(
            bitangents_x
                .iter()
                .zip(bitangents_y.iter())
                .zip(bitangents_z.iter())
                .map(|((bx, by), bz)| [*bx, *by, *bz])
                .collect(),
        );
    }

    Ok(NifShapeBlock {
        block_type: type_name.to_string(),
        name,
        translation,
        rotation,
        scale,
        verts,
        normals: if normals.is_empty() {
            None
        } else {
            Some(normals)
        },
        tris,
        vertex_colors: if vertex_colors.is_empty() {
            None
        } else {
            Some(vertex_colors)
        },
        uvs: if uvs.is_empty() { None } else { Some(uvs) },
        tangents: if tangents.is_empty() {
            None
        } else {
            Some(tangents)
        },
        bitangents: final_bitangents,
        skin_ref,
        shader_ref,
        alpha_ref,
        bone_weights: if bone_weights_list.is_empty() {
            None
        } else {
            Some(bone_weights_list)
        },
        bone_indices: if bone_indices_list.is_empty() {
            None
        } else {
            Some(bone_indices_list)
        },
        data_ref: -1,
        flags,
    })
}

/// Parse the OLD `NiTriShape` (SSE `NiTriBasedGeom`) header. Unlike `BSTriShape`,
/// its geometry lives in a separate `NiTriShapeData` block; here we read only the
/// NiGeometry references (data / skin / shader / alpha), skipping the inline
/// `MaterialData`. `NifFile::resolve_tri_shape_data` later copies the geometry
/// across. Layout verified against nif.xml (NiGeometry, BS_GTE_SSE / 20.2.0.7).
fn parse_ni_tri_shape(type_name: &str, raw: &[u8], strings: &[String]) -> Result<NifShapeBlock> {
    let mut r = Br::new(raw);
    let name = parse_niobject_net(&mut r, strings)?;
    let (flags, translation, rotation, scale) = parse_niavobject(&mut r)?;

    // NiGeometry (SSE, non-particle): Data ref, Skin Instance ref, MaterialData,
    // Shader Property ref, Alpha Property ref.
    let data_ref = r.read_i32_le()?;
    let skin_ref = r.read_i32_le()?;
    // MaterialData: num_materials (u32), name refs (i32×n), extra data (i32×n),
    // active material (i32), material-needs-update (bool, u8; since 20.2.0.7).
    let num_materials = r.read_u32_le()? as usize;
    r.advance(num_materials * 4)?; // material name string refs
    r.advance(num_materials * 4)?; // material extra-data ints
    r.advance(4)?; // active material (i32)
    r.advance(1)?; // material needs update (bool)
    let shader_ref = r.read_i32_le()?;
    let alpha_ref = r.read_i32_le()?;

    Ok(NifShapeBlock {
        block_type: type_name.to_string(),
        name,
        translation,
        rotation,
        scale,
        verts: Vec::new(),
        normals: None,
        tris: Vec::new(),
        vertex_colors: None,
        uvs: None,
        tangents: None,
        bitangents: None,
        skin_ref,
        shader_ref,
        alpha_ref,
        bone_weights: None,
        bone_indices: None,
        data_ref,
        flags,
    })
}

/// Geometry read from a `NiGeometryData` common prefix (shared by
/// `NiTriShapeData` and `NiTriStripsData`).
struct GeomData {
    verts: Vec<Vec3>,
    normals: Vec<Vec3>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<Rgba>,
    num_tris: usize,
}

/// Read the `NiGeometryData` -> `NiTriBasedGeomData` common prefix (SSE /
/// 20.2.0.7, Bethesda stream 100): Group ID, verts, BS data flags, normals
/// (+ tangents/bitangents), bounding sphere, colours, UVs, then `Num Triangles`.
/// Leaves the reader positioned at the concrete data tail (triangles or strips).
fn read_ni_geometry_data(r: &mut Br<'_>) -> Result<GeomData> {
    r.advance(4)?; // Group ID (int, since 10.1.0.114)
    let num_verts = r.read_u16_le()? as usize;
    r.advance(1)?; // Keep Flags
    r.advance(1)?; // Compress Flags
    let has_verts = r.read_u8()? != 0;
    let mut verts: Vec<Vec3> = Vec::new();
    if has_verts {
        for _ in 0..num_verts {
            verts.push(r.read_vec3()?);
        }
    }
    // Bethesda stream 100 uses BS Data Flags (u16): bit 0 = has-UV, bit 12
    // (0x1000) = has tangents/bitangents.
    let bs_data_flags = r.read_u16_le()?;
    let has_uv = bs_data_flags & 0x0001 != 0;
    let has_tangents = bs_data_flags & 0x1000 != 0;
    r.advance(4)?; // Material CRC (uint, BS_GT_FO3)
    let has_normals = r.read_u8()? != 0;
    let mut normals: Vec<Vec3> = Vec::new();
    if has_normals {
        for _ in 0..num_verts {
            normals.push(r.read_vec3()?);
        }
        if has_tangents {
            r.advance(num_verts * 12)?; // Tangents (Vector3)
            r.advance(num_verts * 12)?; // Bitangents (Vector3)
        }
    }
    r.advance(16)?; // Bounding Sphere (center Vector3 + radius float)
    let has_colors = r.read_u8()? != 0;
    let mut colors: Vec<Rgba> = Vec::new();
    if has_colors {
        for _ in 0..num_verts {
            colors.push([
                r.read_f32_le()?,
                r.read_f32_le()?,
                r.read_f32_le()?,
                r.read_f32_le()?,
            ]);
        }
    }
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    if has_uv {
        for _ in 0..num_verts {
            uvs.push([r.read_f32_le()?, r.read_f32_le()?]);
        }
    }
    r.advance(2)?; // Consistency Flags (u16)
    r.advance(4)?; // Additional Data ref (since 20.0.0.4)
    let num_tris = r.read_u16_le()? as usize; // NiTriBasedGeomData: Num Triangles
    Ok(GeomData {
        verts,
        normals,
        uvs,
        colors,
        num_tris,
    })
}

/// Build a bare geometry-holder [`NifShapeBlock`] (identity transform, no refs)
/// that `resolve_tri_shape_data` copies into the referencing shape.
fn bare_geom_shape(type_name: &str, g: GeomData, tris: Vec<[u16; 3]>) -> NifShapeBlock {
    NifShapeBlock {
        block_type: type_name.to_string(),
        name: String::new(),
        translation: [0.0, 0.0, 0.0],
        rotation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        scale: 1.0,
        verts: g.verts,
        normals: if g.normals.is_empty() {
            None
        } else {
            Some(g.normals)
        },
        tris,
        vertex_colors: if g.colors.is_empty() {
            None
        } else {
            Some(g.colors)
        },
        uvs: if g.uvs.is_empty() { None } else { Some(g.uvs) },
        tangents: None,
        bitangents: None,
        skin_ref: -1,
        shader_ref: -1,
        alpha_ref: -1,
        bone_weights: None,
        bone_indices: None,
        data_ref: -1,
        // A bare `NiTriShapeData`/`NiTriStripsData` has no `NiAVObject`
        // prefix of its own — the owning `NiTriShape`'s flags are what
        // matters (see `NifShapeBlock::flags`'s doc).
        flags: 0,
    }
}

/// Parse a `NiTriShapeData` geometry block (indexed triangle list). Layout per
/// nif.xml (NiGeometryData -> NiTriBasedGeomData -> NiTriShapeData, stream 100).
fn parse_ni_tri_shape_data(type_name: &str, raw: &[u8]) -> Result<NifShapeBlock> {
    let mut r = Br::new(raw);
    let g = read_ni_geometry_data(&mut r)?;
    // NiTriShapeData: Num Triangle Points (u32), Has Triangles (bool),
    // Triangles (3×u16 each).
    r.advance(4)?; // Num Triangle Points (uint)
    let has_tris = r.read_u8()? != 0;
    let mut tris: Vec<[u16; 3]> = Vec::new();
    if has_tris {
        for _ in 0..g.num_tris {
            tris.push([r.read_u16_le()?, r.read_u16_le()?, r.read_u16_le()?]);
        }
    }
    Ok(bare_geom_shape(type_name, g, tris))
}

/// Parse a `NiTriStripsData` geometry block (triangle strips) and unpack the
/// strips into an indexed triangle list. Layout per nif.xml (NiTriBasedGeomData
/// -> NiTriStripsData: Num Strips, Strip Lengths, Has Points, Points).
fn parse_ni_tri_strips_data(type_name: &str, raw: &[u8]) -> Result<NifShapeBlock> {
    let mut r = Br::new(raw);
    let g = read_ni_geometry_data(&mut r)?;
    let num_strips = r.read_u16_le()? as usize;
    let mut strip_lengths: Vec<usize> = Vec::with_capacity(num_strips);
    for _ in 0..num_strips {
        strip_lengths.push(r.read_u16_le()? as usize);
    }
    let has_points = r.read_u8()? != 0;
    let mut tris: Vec<[u16; 3]> = Vec::new();
    if has_points {
        for &len in &strip_lengths {
            let mut strip: Vec<u16> = Vec::with_capacity(len);
            for _ in 0..len {
                strip.push(r.read_u16_le()?);
            }
            strip_to_tris(&strip, &mut tris);
        }
    }
    Ok(bare_geom_shape(type_name, g, tris))
}

/// Unpack one triangle strip into triangles, appending to `tris`. Each window of
/// three consecutive indices is a triangle; the winding flips every step; and
/// degenerate (repeated-index) triangles — used as zero-area stitches to join
/// strips — are dropped.
fn strip_to_tris(strip: &[u16], tris: &mut Vec<[u16; 3]>) {
    for i in 0..strip.len().saturating_sub(2) {
        let (a, b, c) = (strip[i], strip[i + 1], strip[i + 2]);
        if a == b || b == c || a == c {
            continue;
        }
        if i % 2 == 0 {
            tris.push([a, b, c]);
        } else {
            tris.push([a, c, b]);
        }
    }
}

fn parse_shader(type_name: &str, raw: &[u8], strings: &[String]) -> Result<NifShaderBlock> {
    // Diagnostic: NIF_DUMP_SHADER=1 prints the raw BSLightingShaderProperty body
    // as a float stream so the true SSE field layout (shader_type position,
    // Environment Map Scale offset) can be located empirically.
    if std::env::var("NIF_DUMP_SHADER").as_deref() == Ok("1")
        && type_name == "BSLightingShaderProperty"
    {
        eprintln!("=== {type_name} body: {} bytes ===", raw.len());
        for (i, chunk) in raw.chunks(4).enumerate() {
            if chunk.len() < 4 {
                break;
            }
            let b = [chunk[0], chunk[1], chunk[2], chunk[3]];
            let f = f32::from_le_bytes(b);
            let u = u32::from_le_bytes(b);
            eprintln!(
                "  [off {:>3}] f={:>14.5}  u={:<11} hex={:08x}",
                i * 4,
                f,
                u,
                u
            );
        }
    }
    let mut r = Br::new(raw);
    // nif.xml NiObjectNET for a BSLightingShaderProperty at bsver 83..=130:
    // `Shader Type` (u32, BSLightingShaderType) comes FIRST, then `Name`
    // (string index), `Num Extra Data List` + refs, `Controller`. Until
    // 2026-11-20 this read the shader type as the name index and skipped a
    // fixed 12 bytes, so `name` was strings[shader_type] and every field below
    // was misaligned whenever the shader had extra-data refs.
    let shader_type = r.read_u32_le()?;
    let name = parse_niobject_net(&mut r, strings)?;

    // Shader flags 1 & 2
    let sf1 = r.read_u32_le()?;
    let sf2 = r.read_u32_le()?;
    // UV offset (2f), UV scale (2f)
    let uv_off_u = r.read_f32_le()?;
    let uv_off_v = r.read_f32_le()?;
    let uv_sc_u = r.read_f32_le()?;
    let uv_sc_v = r.read_f32_le()?;
    // Texture-set ref
    let texture_set_ref = r.read_i32_le()?;

    // Remaining fields, decoded defensively (only when enough bytes remain).
    //
    // ⚠ LAYOUT (verified 2026-08-12 by raw-byte decode of real SSE meshes — the
    // Python reference this was ported from had a phantom `shader_type` read here
    // that misaligned every field by 4 bytes: it corrupted glossiness (read 1.0
    // instead of e.g. 80/720), specular colour (read the strength into blue →
    // WineBottle01B [1,1,1]→[1,1,3]) and strength). The shader type is NOT here:
    // it is the first u32 of the body (read above). The true order right after
    // the texture-set ref is:
    //   emissive_color(3f) · emissive_mult(f) · texture_clamp(u32) · alpha(f) ·
    //   refraction_strength(f) · glossiness(f) · specular_color(3f) ·
    //   specular_strength(f) · lighting_effect_1(f) · lighting_effect_2(f) ·
    //   [type-specific tail, nif.xml: env map scale iff type 1, tint iff 5/6, ...].
    // The tail is still decoded by the older heuristics below (unchanged
    // 2026-11-20 so rendering does not move); `shader_type` is now available
    // to replace them.
    let mut emissive_color: Vec3 = [0.0, 0.0, 0.0];
    let mut emissive_mult: f32 = 1.0;
    let mut glossiness: f32 = 80.0;
    let mut specular_strength: f32 = 1.0;
    let mut specular_color: Vec3 = [1.0, 1.0, 1.0];
    let mut env_map_scale: f32 = 1.0;

    if r.remaining() >= 12 {
        emissive_color = r.read_vec3()?;
    }
    if r.remaining() >= 4 {
        emissive_mult = r.read_f32_le()?;
    }
    if r.remaining() >= 4 {
        r.advance(4)?; // texture clamp mode (u32)
    }
    if r.remaining() >= 12 {
        r.advance(8)?; // alpha + refraction strength
        glossiness = r.read_f32_le()?;
    }
    if r.remaining() >= 12 {
        specular_color = r.read_vec3()?;
    }
    if r.remaining() >= 4 {
        specular_strength = r.read_f32_le()?;
    }
    // Lighting Effect 1 & 2 (soft lighting / rim), then Environment Map Scale.
    if r.remaining() >= 8 {
        r.advance(8)?; // lighting effect 1 + 2
    }
    // nif.xml documents Environment Map Scale as present only when SLSF1
    // Environment_Mapping (bit 7, 0x80) is set. The old unconditional read
    // (whenever 4+ bytes remained) silently ate the FIRST float of a
    // Hair_Tint shape's trailing tint colour (verified by raw-byte dump: a
    // real hair/brow shader has exactly 12 bytes left at this point, all
    // three forming a plausible RGB triple, only when this read is gated on
    // the flag). Harmless for every material that isn't env-mapped: mesh.rs
    // only ever consumes `env_map_scale` behind the same flag, so the stray
    // 4 bytes it used to read here were never rendered.
    let env_mapping = sf1 & 0x80 != 0;
    if env_mapping && r.remaining() >= 4 {
        env_map_scale = r.read_f32_le()?;
    }
    // Trailing tint colour: a plain trailing RGB, present for a Hair_Tint OR
    // Skin_Tint shape (see the field doc — nif-header can't yet tell the two
    // apart). Gated on an EXACT match so a shader whose layout nif-header
    // doesn't fully decode (e.g. Eye_Envmap, which leaves a different,
    // non-12-byte remainder here) doesn't get a bogus colour —
    // `NifFile::resolve_shader_hints` cross-checks the texture set afterward
    // and clears this back to `None` for anything that slips through anyway.
    let trailing_tint_color = if r.remaining() == 12 {
        Some(r.read_vec3()?)
    } else {
        None
    };

    Ok(NifShaderBlock {
        block_type: type_name.to_string(),
        name,
        shader_type,
        texture_set_ref,
        shader_flags_1: sf1,
        shader_flags_2: sf2,
        uv_offset: [uv_off_u, uv_off_v],
        uv_scale: [uv_sc_u, uv_sc_v],
        emissive_color,
        emissive_mult,
        glossiness,
        specular_strength,
        specular_color,
        env_map_scale,
        source_texture: None,
        base_color: [1.0, 1.0, 1.0, 1.0],
        base_color_scale: 1.0,
        falloff: None,
        trailing_tint_color,
    })
}

/// Fields recovered from a structural SSE `BSEffectShaderProperty` decode.
struct EffectSse {
    sf1: u32,
    sf2: u32,
    uv_offset: [f32; 2],
    uv_scale: [f32; 2],
    source_texture: Option<String>,
    base_color: [f32; 4],
    base_color_scale: f32,
    falloff: [f32; 4],
}

/// Parse a `BSEffectShaderProperty`. Recovers the inline **Source Texture** path
/// (smoke/fire/glow/decal texture) AND the **Base Color** tint + **Base Color
/// Scale** — the tint is what makes an Embers fire orange over a grey glow
/// texture (`mx_lightglow`), or gives a decal its colour/alpha.
///
/// Preferred path is a sequential SSE decode (`decode_effect_sse`); if that
/// doesn't land on sane data (LE meshes, Fallout-version effect shaders whose
/// field order differs), fall back to a heuristic scan that recovers only the
/// source texture and leaves the tint at its identity `[1; 4]` default.
fn parse_effect_shader(type_name: &str, raw: &[u8]) -> NifShaderBlock {
    let mut block = NifShaderBlock {
        block_type: type_name.to_string(),
        name: String::new(),
        shader_type: 0,
        texture_set_ref: -1,
        shader_flags_1: 0,
        shader_flags_2: 0,
        uv_offset: [0.0, 0.0],
        uv_scale: [1.0, 1.0],
        emissive_color: [1.0, 1.0, 1.0],
        emissive_mult: 1.0,
        glossiness: 30.0,
        specular_strength: 0.0,
        specular_color: [0.0, 0.0, 0.0],
        env_map_scale: 1.0,
        source_texture: None,
        base_color: [1.0, 1.0, 1.0, 1.0],
        base_color_scale: 1.0,
        falloff: None,
        trailing_tint_color: None,
    };
    // Diagnostic: NIF_DUMP_SHADER=effect prints the raw body + the decode result
    // so the SSE field offsets can be verified against a real mesh.
    if std::env::var("NIF_DUMP_SHADER").as_deref() == Ok("effect") {
        eprint!("EFFECT raw ({} bytes):", raw.len());
        for (i, b) in raw.iter().enumerate() {
            if i % 16 == 0 {
                eprint!("\n  {i:04}: ");
            }
            eprint!("{b:02x} ");
        }
        eprintln!();
        eprintln!("  decode_effect_sse -> {:?}", {
            decode_effect_sse(raw).map(|d| (d.source_texture, d.base_color, d.base_color_scale))
        });
    }
    if let Some(dec) = decode_effect_sse(raw) {
        block.shader_flags_1 = dec.sf1;
        block.shader_flags_2 = dec.sf2;
        block.uv_offset = dec.uv_offset;
        block.uv_scale = dec.uv_scale;
        block.source_texture = dec.source_texture;
        block.base_color = dec.base_color;
        block.base_color_scale = dec.base_color_scale;
        // Keep falloff only when finite; a non-finite value becomes `None`
        // (the renderer's no-fade sentinel) without discarding the rest.
        block.falloff = dec
            .falloff
            .iter()
            .all(|f| f.is_finite())
            .then_some(dec.falloff);
    } else {
        block.source_texture = scan_source_texture(raw);
    }
    block
}

/// Sequential decode of an SSE `BSEffectShaderProperty` body (bs_version < 132:
/// no `Num SF1`/`SF2` CRC arrays, no `BS_GTE_130` env-map SizedStrings). Layout
/// after the shared `NiObjectNET` prefix (verified against `nifxml/nif.xml`):
/// Shader Flags 1/2, UV Offset, UV Scale, Source Texture (SizedString),
/// 4 control bytes, 4 falloff floats, **Base Color (Color4)**, **Base Color
/// Scale (float)**. Returns `None` if any read fails or the recovered values
/// aren't sane (a sign the layout wasn't SSE-shaped) so the caller can fall back.
fn decode_effect_sse(raw: &[u8]) -> Option<EffectSse> {
    let mut r = Br::new(raw);
    // NiObjectNET prefix (SSE, string table): Name (i32), Num Extra Data List
    // (u32) + that many Extra Data refs (i32 each), Controller (i32). Reading the
    // count keeps the offsets right for animated effect shaders that carry extra
    // data / a colour controller, unlike a fixed advance.
    r.read_i32_le().ok()?; // Name (string ref)
    let num_extra = r.read_u32_le().ok()?;
    if num_extra > 64 {
        return None; // implausible → the layout isn't SSE-shaped; fall back
    }
    r.advance(num_extra as usize * 4).ok()?; // Extra Data List refs
    r.read_i32_le().ok()?; // Controller ref
    let sf1 = r.read_u32_le().ok()?;
    let sf2 = r.read_u32_le().ok()?;
    let uv_offset = [r.read_f32_le().ok()?, r.read_f32_le().ok()?];
    let uv_scale = [r.read_f32_le().ok()?, r.read_f32_le().ok()?];
    let source_texture = read_effect_sized_string(&mut r)?;
    r.advance(4).ok()?; // texture clamp mode + lighting influence + env-map min LOD + unused
    // Falloff start/stop angle + start/stop opacity. The angles are DOT-PRODUCT
    // thresholds (cosines), not degrees — used directly by the renderer to fade
    // window light-shaft / god-ray meshes at grazing view angles.
    let falloff = [
        r.read_f32_le().ok()?, // falloff_start_angle
        r.read_f32_le().ok()?, // falloff_stop_angle
        r.read_f32_le().ok()?, // falloff_start_opacity
        r.read_f32_le().ok()?, // falloff_stop_opacity
    ];
    let base_color = [
        r.read_f32_le().ok()?,
        r.read_f32_le().ok()?,
        r.read_f32_le().ok()?,
        r.read_f32_le().ok()?,
    ];
    let base_color_scale = r.read_f32_le().ok()?;
    // NOTE: falloff finiteness is deliberately NOT part of this `sane` gate.
    // The gate decides decode-vs-heuristic-fallback for the whole block; a
    // non-finite falloff must not cost us the (independently valid) base_color /
    // source_texture. Falloff is sanitized separately at the block assignment
    // (a non-finite falloff there becomes `None` → the renderer's no-fade
    // sentinel), so bad falloff bytes degrade only the fade, never the decode.
    let sane = base_color
        .iter()
        .all(|c| c.is_finite() && (-0.001..=64.0).contains(c))
        && base_color_scale.is_finite()
        && (0.0..=360.0).contains(&base_color_scale)
        && uv_scale.iter().all(|s| s.is_finite());
    if !sane {
        return None;
    }
    Some(EffectSse {
        sf1,
        sf2,
        uv_offset,
        uv_scale,
        source_texture,
        base_color,
        base_color_scale,
        falloff,
    })
}

/// Read a NIF `SizedString` (`u32` length + bytes) as a texture path. Returns
/// `Some(None)` for an empty string, `Some(Some(path))` for a printable one, and
/// `None` (decode failure → caller falls back) if the length or bytes look wrong.
fn read_effect_sized_string(r: &mut Br<'_>) -> Option<Option<String>> {
    let len = r.read_u32_le().ok()? as usize;
    if len > 4096 {
        return None;
    }
    if len == 0 {
        return Some(None);
    }
    r.need(len).ok()?;
    let bytes = &r.data[r.pos..r.pos + len];
    if !bytes.iter().all(|&c| c == 0 || (0x20..0x7f).contains(&c)) {
        return None;
    }
    r.pos += len;
    let s = String::from_utf8_lossy(bytes)
        .trim_end_matches('\0')
        .to_string();
    Some(if s.is_empty() { None } else { Some(s) })
}

/// Heuristic fallback: scan for the first texture-path-looking SizedString when
/// the structural decode can't be trusted. Recovers only the source texture.
fn scan_source_texture(raw: &[u8]) -> Option<String> {
    let mut i = 0usize;
    while i + 4 <= raw.len() {
        let len = u32::from_le_bytes([raw[i], raw[i + 1], raw[i + 2], raw[i + 3]]) as usize;
        if (4..=256).contains(&len) && i + 4 + len <= raw.len() {
            let bytes = &raw[i + 4..i + 4 + len];
            if bytes.iter().all(|&c| (0x20..0x7f).contains(&c)) {
                let s = String::from_utf8_lossy(bytes);
                let low = s.to_ascii_lowercase();
                if low.ends_with(".dds") && (low.contains("textures") || low.contains('\\')) {
                    return Some(s.into_owned());
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_texture_set(raw: &[u8]) -> Result<NifTextureSetBlock> {
    let mut r = Br::new(raw);
    let num_textures = r.read_u32_le()? as usize;
    r.need(num_textures.saturating_mul(4))?; // each slot has >= a 4-byte length
    let mut textures = Vec::with_capacity(num_textures);
    for _ in 0..num_textures {
        let slen = r.read_u32_le()? as usize;
        r.need(slen)?;
        let bytes = &r.data[r.pos..r.pos + slen];
        r.pos += slen;
        let text = decode_nif_string(bytes).trim_end_matches('\0').to_string();
        textures.push(text);
    }
    Ok(NifTextureSetBlock { textures })
}

fn parse_skin_instance(type_name: &str, raw: &[u8]) -> Result<NifSkinInstanceBlock> {
    let mut r = Br::new(raw);
    let skin_data_ref = r.read_i32_le()?;
    let skin_partition_ref = r.read_i32_le()?;
    let skeleton_root_ref = r.read_i32_le()?;
    let num_bones = r.read_u32_le()? as usize;
    r.need(num_bones.saturating_mul(4))?;
    let mut bone_refs = Vec::with_capacity(num_bones);
    for _ in 0..num_bones {
        bone_refs.push(r.read_i32_le()?);
    }
    // BSDismemberSkinInstance stores extra partition data after the bone
    // list — intentionally ignored (same as the Python reference).
    Ok(NifSkinInstanceBlock {
        block_type: type_name.to_string(),
        skin_data_ref,
        skin_partition_ref,
        skeleton_root_ref,
        bone_refs,
    })
}

/// Decode the `BSDismemberSkinInstance` tail: after the `NiSkinInstance` fields
/// (data, partition, skeleton root refs, `Num Bones` + bone refs) comes
/// `Num Partitions` (u32) and then per partition `Part Flag` (u16) +
/// `Body Part` (u16) (nif.xml `BodyPartList`). Returns `(part_flag, body_part)`.
pub(crate) fn parse_dismember_parts(raw: &[u8]) -> Result<Vec<(u16, u16)>> {
    let mut r = Br::new(raw);
    r.advance(12)?; // data, skin partition, skeleton root
    let num_bones = r.read_u32_le()? as usize;
    r.advance(num_bones.saturating_mul(4))?;
    let n = r.read_u32_le()? as usize;
    r.need(n.saturating_mul(4))?;
    let mut parts = Vec::with_capacity(n);
    for _ in 0..n {
        let flag = r.read_u16_le()?;
        let part = r.read_u16_le()?;
        parts.push((flag, part));
    }
    Ok(parts)
}

/// Name string-table index of a block whose body starts with `NiObjectNET`
/// (node, shape, effect shader, ...): the i32 at offset 0.
pub(crate) fn peek_name_index(raw: &[u8]) -> Option<i32> {
    raw.get(0..4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// `BSLightingShaderProperty` begins with the Skyrim `Shader Type` (u32,
/// nif.xml `NiObjectNET`, `BS_GTE_SKY && NI_BS_LTE_FO4`) and only then the
/// `Name` string index. Returns `(shader_type, name_index)`.
pub(crate) fn peek_lighting_shader_ident(raw: &[u8]) -> Option<(u32, i32)> {
    if raw.len() < 8 {
        return None;
    }
    let t = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let n = i32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    Some((t, n))
}

fn read_skin_transform(r: &mut Br<'_>) -> Result<SkinTransform> {
    let mut rotation = [0f32; 9];
    // Python reads three rows of 3 floats. Order matches row-major storage.
    for slot in &mut rotation {
        *slot = r.read_f32_le()?;
    }
    let translation = r.read_vec3()?;
    let scale = r.read_f32_le()?;
    Ok(SkinTransform {
        rotation,
        translation,
        scale,
    })
}

fn parse_skin_data(raw: &[u8]) -> Result<NifSkinDataBlock> {
    let mut r = Br::new(raw);
    let overall = read_skin_transform(&mut r)?;
    let num_bones = r.read_u32_le()? as usize;
    let has_vertex_weights = r.read_u8()?;
    // Each bone: transform (52) + bounding sphere (16) + u16 vertex count (2).
    r.need(num_bones.saturating_mul(70))?;

    let mut bone_transforms = Vec::with_capacity(num_bones);
    for _ in 0..num_bones {
        let bt = read_skin_transform(&mut r)?;
        bone_transforms.push(bt);
        // Bounding sphere: vec3 + radius = 16 bytes
        r.advance(16)?;
        let num_verts = r.read_u16_le()? as usize;
        if has_vertex_weights != 0 {
            r.advance(num_verts * 6)?; // index:u16 + weight:f32 per entry
        }
    }

    Ok(NifSkinDataBlock {
        overall_transform: overall,
        bone_transforms,
    })
}

/// For each bone, its `(vertex index, weight)` list.
pub(crate) type PerBoneWeights = Vec<Vec<(u16, f32)>>;

/// Per-bone vertex weights of a `NiSkinData` (nif.xml `BoneData.Vertex
/// Weights`, present when `Has Vertex Weights`): for bone j, its
/// `(vertex index, weight)` list. `Ok(None)` when the block has none (SE
/// keeps weights per vertex in the shape / partition instead).
pub(crate) fn parse_skin_data_weights(raw: &[u8]) -> Result<Option<PerBoneWeights>> {
    let mut r = Br::new(raw);
    r.advance(52)?; // overall transform
    let num_bones = r.read_u32_le()? as usize;
    if r.read_u8()? == 0 {
        return Ok(None);
    }
    r.need(num_bones.saturating_mul(70))?;
    let mut out = Vec::with_capacity(num_bones);
    for _ in 0..num_bones {
        r.advance(52 + 16)?; // transform + bounding sphere
        let n = r.read_u16_le()? as usize;
        r.need(n * 6)?;
        let mut w = Vec::with_capacity(n);
        for _ in 0..n {
            let vi = r.read_u16_le()?;
            let wt = r.read_f32_le()?;
            w.push((vi, wt));
        }
        out.push(w);
    }
    Ok(Some(out))
}

fn parse_skin_partition(raw: &[u8]) -> Result<NifSkinPartitionBlock> {
    let mut r = Br::new(raw);
    let num_partitions = r.read_u32_le()? as usize;

    // SSE global vertex data header
    let gdata_size = r.read_u32_le()? as usize;
    let gvert_size = r.read_u32_le()? as usize;
    let gvert_desc = r.read_u64_le()?;
    let gvf = ((gvert_desc >> 44) & 0xFFF) as u32;

    let has_sp_vert = gvf & 0x001 != 0;
    let has_sp_uv = gvf & 0x002 != 0;
    let has_sp_normal = gvf & 0x008 != 0;
    let has_sp_tangent = gvf & 0x010 != 0;
    let has_sp_color = gvf & 0x020 != 0;
    let has_sp_skinning = gvf & 0x040 != 0;
    // VF_EYEDATA (bit 8) — see `parse_shape`'s identical flag for the root
    // cause this closes: the SAME vertex-format word (and the SAME missing
    // bit) governs the shared skin-partition global vertex block that eye
    // shapes actually source their geometry from.
    let has_sp_eye_data = gvf & 0x100 != 0;

    let mut sp_verts: Option<Vec<Vec3>> = None;
    let mut sp_normals: Option<Vec<Vec3>> = None;
    let mut sp_uvs: Option<Vec<[f32; 2]>> = None;
    let mut sp_tangents: Option<Vec<Vec3>> = None;
    let mut sp_bone_weights: Option<Vec<[f32; 4]>> = None;
    let mut sp_bone_indices: Option<Vec<[u8; 4]>> = None;
    let mut sp_bx: Vec<f32> = Vec::new();
    let mut sp_by: Vec<f32> = Vec::new();
    let mut sp_bz: Vec<f32> = Vec::new();

    if gdata_size > 0 && gvert_size > 0 {
        let num_gverts = gdata_size / gvert_size;
        // Check the declared block fits BEFORE any allocation sized by it, and
        // refuse an implausible vertex count (SSE shapes index with u16).
        if r.pos.saturating_add(gdata_size) > raw.len() {
            return Err(NifError::InvalidFormat {
                reason: "skin-partition global vertex data extends past block".into(),
            });
        }
        if num_gverts > 0x2_0000 {
            return Err(NifError::InvalidFormat {
                reason: format!("skin-partition vertex count {num_gverts} is implausible"),
            });
        }
        if has_sp_vert {
            sp_verts = Some(Vec::with_capacity(num_gverts));
        }
        if has_sp_normal {
            sp_normals = Some(Vec::with_capacity(num_gverts));
        }
        if has_sp_uv {
            sp_uvs = Some(Vec::with_capacity(num_gverts));
        }
        if has_sp_tangent {
            sp_tangents = Some(Vec::with_capacity(num_gverts));
        }
        if has_sp_skinning {
            sp_bone_weights = Some(Vec::with_capacity(num_gverts));
            sp_bone_indices = Some(Vec::with_capacity(num_gverts));
        }

        // Read out of a dedicated sub-reader positioned at the global block
        // so that the per-partition parse below still works off `r`.
        let gstart = r.pos;
        let gend = gstart + gdata_size;
        if gend > raw.len() {
            return Err(NifError::InvalidFormat {
                reason: "skin-partition global vertex data extends past block".into(),
            });
        }
        let mut gr = Br::new(&raw[..gend]);
        gr.pos = gstart;

        for i in 0..num_gverts {
            // Re-seek to the file-declared stride at the top of every vertex
            // rather than trusting the sum of the per-field reads below to
            // land exactly on the next vertex — an unhandled future flag bit
            // would otherwise cascade a silent field-shift into every later
            // vertex, the same way the missing VF_EYEDATA bit once did (see
            // `has_sp_eye_data`'s doc). `gvert_size` is the file's own
            // authoritative per-vertex byte count (`gdata_size / gvert_size
            // == num_gverts`, already relied on above).
            gr.pos = gstart + i * gvert_size;
            if has_sp_vert {
                let vx = gr.read_f32_le()?;
                let vy = gr.read_f32_le()?;
                let vz = gr.read_f32_le()?;
                if let Some(v) = sp_verts.as_mut() {
                    v.push([vx, vy, vz]);
                }
                if has_sp_tangent {
                    let bx = gr.read_f32_le()?;
                    sp_bx.push(bx);
                } else {
                    gr.advance(4)?;
                }
            }
            if has_sp_uv {
                let u = gr.read_f16_le()?;
                let v = gr.read_f16_le()?;
                if let Some(uv) = sp_uvs.as_mut() {
                    uv.push([u, v]);
                }
            }
            if has_sp_normal {
                let nx = gr.read_u8()?;
                let ny = gr.read_u8()?;
                let nz = gr.read_u8()?;
                if let Some(n) = sp_normals.as_mut() {
                    n.push([unorm_byte(nx), unorm_byte(ny), unorm_byte(nz)]);
                }
                let by_byte = gr.read_u8()?;
                if has_sp_tangent {
                    sp_by.push(unorm_byte(by_byte));
                }
            }
            if has_sp_tangent && !has_sp_vert {
                // Tangent without position — skip four bytes of tangent.
                gr.advance(4)?;
            } else if has_sp_tangent {
                let tx = gr.read_u8()?;
                let ty = gr.read_u8()?;
                let tz = gr.read_u8()?;
                let bz_byte = gr.read_u8()?;
                if let Some(t) = sp_tangents.as_mut() {
                    t.push([unorm_byte(tx), unorm_byte(ty), unorm_byte(tz)]);
                }
                sp_bz.push(unorm_byte(bz_byte));
            }
            if has_sp_color {
                gr.advance(4)?;
            }
            if has_sp_skinning {
                let w0 = gr.read_f16_le()?;
                let w1 = gr.read_f16_le()?;
                let w2 = gr.read_f16_le()?;
                let w3 = gr.read_f16_le()?;
                let i0 = gr.read_u8()?;
                let i1 = gr.read_u8()?;
                let i2 = gr.read_u8()?;
                let i3 = gr.read_u8()?;
                if let Some(bw) = sp_bone_weights.as_mut() {
                    bw.push([w0, w1, w2, w3]);
                }
                if let Some(bi) = sp_bone_indices.as_mut() {
                    bi.push([i0, i1, i2, i3]);
                }
            }

            if has_sp_eye_data {
                gr.advance(4)?; // Eye Data (f32), trails the per-vertex record.
            }
        }
    }

    // Advance past the global vertex data block as a whole — the per-
    // partition data follows immediately after.
    r.advance(gdata_size)?;

    let mut all_tris: Vec<[u16; 3]> = Vec::new();
    for _ in 0..num_partitions {
        let pnv = r.read_u16_le()? as usize;
        let pnt = r.read_u16_le()? as usize;
        let pnb = r.read_u16_le()? as usize;
        let pns = r.read_u16_le()? as usize;
        let pnw = r.read_u16_le()? as usize;
        r.advance(pnb * 2)?; // bones

        let hvm = r.read_u8()?;
        if hvm != 0 {
            r.advance(pnv * 2)?; // vertex map
        }
        let hvw = r.read_u8()?;
        if hvw != 0 {
            r.advance(pnv * pnw * 4)?; // vertex weights
        }

        // Strip lengths (empty if num_strips == 0)
        if pns > 0 {
            for _ in 0..pns {
                let sl = r.read_u16_le()? as usize;
                r.advance(sl * 2)?; // strip points
            }
        }

        let hf = r.read_u8()?;
        if hf != 0 && pns == 0 {
            for _ in 0..pnt {
                let t0 = r.read_u16_le()?;
                let t1 = r.read_u16_le()?;
                let t2 = r.read_u16_le()?;
                all_tris.push([t0, t1, t2]);
            }
        }
        // If strips were used, triangles were implicit in the strips we
        // already skipped over — nothing else to read for triangles here.

        let hbi = r.read_u8()?;
        if hbi != 0 {
            r.advance(pnv * pnw)?; // bone indices
        }

        // SSE extras
        r.advance(1)?; // LOD level
        r.advance(1)?; // GlobalVB
        r.advance(8)?; // VertexDesc
        r.advance(pnt * 6)?; // TrianglesCopy
    }

    let sp_bitangents =
        if !sp_bx.is_empty() && sp_bx.len() == sp_by.len() && sp_bx.len() == sp_bz.len() {
            Some(
                sp_bx
                    .iter()
                    .zip(sp_by.iter())
                    .zip(sp_bz.iter())
                    .map(|((x, y), z)| [*x, *y, *z])
                    .collect(),
            )
        } else {
            None
        };

    Ok(NifSkinPartitionBlock {
        triangles: all_tris,
        verts: sp_verts,
        normals: sp_normals,
        uvs: sp_uvs,
        tangents: sp_tangents,
        bitangents: sp_bitangents,
        bone_weights: sp_bone_weights,
        bone_indices: sp_bone_indices,
    })
}

/// Compute smooth per-vertex normals from triangle geometry. Mirrors the
/// `_compute_normals` fallback in the Python reference.
pub(crate) fn compute_normals(verts: &[Vec3], tris: &[[u16; 3]]) -> Vec<Vec3> {
    let mut accum = vec![[0f32; 3]; verts.len()];
    for tri in tris {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
            continue;
        }
        let v0 = verts[i0];
        let v1 = verts[i1];
        let v2 = verts[i2];
        let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
        let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
        let nx = e1[1] * e2[2] - e1[2] * e2[1];
        let ny = e1[2] * e2[0] - e1[0] * e2[2];
        let nz = e1[0] * e2[1] - e1[1] * e2[0];
        for &vi in &[i0, i1, i2] {
            accum[vi][0] += nx;
            accum[vi][1] += ny;
            accum[vi][2] += nz;
        }
    }
    accum
        .into_iter()
        .map(|[nx, ny, nz]| {
            let len = (nx * nx + ny * ny + nz * nz).sqrt();
            if len > 0.0001 {
                [nx / len, ny / len, nz / len]
            } else {
                [0.0, 0.0, 1.0]
            }
        })
        .collect()
}

/// Read the per-block body slices given the header's size table. Advances
/// the reader to the end of the last block body.
pub(crate) fn read_block_bodies<R: Read + Seek>(
    r: &mut R,
    header: &Header,
) -> Result<Vec<Vec<u8>>> {
    r.seek(SeekFrom::Start(header.data_start))?;
    let mut bodies = Vec::with_capacity(header.block_sizes.len());
    for &size in &header.block_sizes {
        let bytes = read_checked_bytes(r, "block body size", size as usize)?;
        bodies.push(bytes);
    }
    Ok(bodies)
}

/// Helper used by the `from_bytes` code path so that we don't repeat the
/// `Cursor` wiring in two places.
pub(crate) fn read_block_bodies_from_cursor(
    c: &mut Cursor<&[u8]>,
    header: &Header,
) -> Result<Vec<Vec<u8>>> {
    read_block_bodies(c, header)
}

#[cfg(test)]
mod strip_tests {
    use super::strip_to_tris;

    #[test]
    fn unpacks_a_simple_strip() {
        // Strip 0-1-2-3-4 -> 3 triangles with alternating winding.
        let mut tris = Vec::new();
        strip_to_tris(&[0, 1, 2, 3, 4], &mut tris);
        assert_eq!(tris, vec![[0, 1, 2], [1, 3, 2], [2, 3, 4]]);
    }

    #[test]
    fn drops_degenerate_stitch_triangles() {
        // A repeated index (…2,2…) stitches two strips with zero-area triangles.
        let mut tris = Vec::new();
        strip_to_tris(&[0, 1, 2, 2, 3, 4], &mut tris);
        // Windows (1,2,2) and (2,2,3) are degenerate and dropped.
        assert_eq!(tris, vec![[0, 1, 2], [2, 4, 3]]);
    }

    #[test]
    fn short_strip_yields_nothing() {
        let mut tris = Vec::new();
        strip_to_tris(&[0, 1], &mut tris);
        assert!(tris.is_empty());
    }
}

#[cfg(test)]
mod effect_shader_tests {
    use super::parse_effect_shader;

    /// Build a minimal SSE `BSEffectShaderProperty` body with the given source
    /// texture, Base Color and Base Color Scale.
    fn build_effect(src: &str, base_color: [f32; 4], scale: f32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes()); // NiObjectNET Name ref
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Extra Data List = 0
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Controller ref = -1
        b.extend_from_slice(&0x40000000u32.to_le_bytes()); // Shader Flags 1
        b.extend_from_slice(&0x20u32.to_le_bytes()); // Shader Flags 2
        b.extend_from_slice(&0.0f32.to_le_bytes()); // UV offset U
        b.extend_from_slice(&0.0f32.to_le_bytes()); // UV offset V
        b.extend_from_slice(&1.0f32.to_le_bytes()); // UV scale U
        b.extend_from_slice(&1.0f32.to_le_bytes()); // UV scale V
        b.extend_from_slice(&(src.len() as u32).to_le_bytes()); // Source Texture len
        b.extend_from_slice(src.as_bytes()); // Source Texture bytes
        b.extend_from_slice(&[3, 255, 0, 0]); // 4 control bytes
        for f in [1.0f32, 0.25, 0.9, 0.1] {
            b.extend_from_slice(&f.to_le_bytes()); // 4 falloff floats
        }
        for c in base_color {
            b.extend_from_slice(&c.to_le_bytes()); // Base Color (Color4)
        }
        b.extend_from_slice(&scale.to_le_bytes()); // Base Color Scale
        b
    }

    #[test]
    fn recovers_base_color_and_source_texture() {
        let raw = build_effect(
            "textures\\fx\\fxfirelight01.dds",
            [1.0, 0.45, 0.1, 1.0],
            2.5,
        );
        let sh = parse_effect_shader("BSEffectShaderProperty", &raw);
        assert_eq!(
            sh.source_texture.as_deref(),
            Some("textures\\fx\\fxfirelight01.dds")
        );
        assert_eq!(sh.base_color, [1.0, 0.45, 0.1, 1.0]);
        assert_eq!(sh.base_color_scale, 2.5);
        assert_eq!(sh.falloff, Some([1.0, 0.25, 0.9, 0.1]));
    }

    #[test]
    fn garbage_falls_back_to_identity_tint() {
        // A body too short / not SSE-shaped must not fabricate a tint; it stays
        // at the identity default so effects render as they did before the decode.
        let raw = vec![0u8; 8];
        let sh = parse_effect_shader("BSEffectShaderProperty", &raw);
        assert_eq!(sh.base_color, [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(sh.base_color_scale, 1.0);
        assert_eq!(sh.falloff, None);
    }
}

#[cfg(test)]
mod particle_system_tests {
    use super::parse_particle_system;

    /// Build a minimal SSE `NiParticleSystem` body: NiObjectNET (name, 0 extra,
    /// controller) + NiAVObject (flags, translation, rotation, scale, collision) +
    /// bounding sphere + skin/shader/alpha refs.
    fn build_ps(translation: [f32; 3], scale: f32, shader_ref: i32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Name ref
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Extra Data List = 0
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Controller ref
        b.extend_from_slice(&14u32.to_le_bytes()); // NiAVObject flags
        for c in translation {
            b.extend_from_slice(&c.to_le_bytes()); // Translation
        }
        for c in [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            b.extend_from_slice(&c.to_le_bytes()); // Rotation (identity Mat3)
        }
        b.extend_from_slice(&scale.to_le_bytes()); // Scale
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Collision ref
        b.extend_from_slice(&[0u8; 16]); // Bounding sphere (center + radius)
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Skin ref
        b.extend_from_slice(&shader_ref.to_le_bytes()); // Shader property ref
        b.extend_from_slice(&8i32.to_le_bytes()); // Alpha property ref
        b
    }

    #[test]
    fn recovers_transform_and_shader_ref() {
        let raw = build_ps([10.0, 20.0, 30.0], 1.5, 7);
        let s = parse_particle_system("NiParticleSystem", &raw, &[]).unwrap();
        assert_eq!(s.translation, [10.0, 20.0, 30.0]);
        assert_eq!(s.scale, 1.5);
        assert_eq!(s.shader_ref, 7);
        assert!(s.verts.is_empty()); // no particle geometry is decoded
        assert!(s.tris.is_empty());
    }

    #[test]
    fn body_without_refs_leaves_them_unset() {
        // A body with a full NiObjectNET+NiAVObject header but no bounding sphere /
        // refs (12 + 60 = 72 bytes) parses the transform but leaves refs at -1.
        let mut raw = build_ps([1.0, 2.0, 3.0], 1.0, 5);
        raw.truncate(72);
        let s = parse_particle_system("NiParticleSystem", &raw, &[]).unwrap();
        assert_eq!(s.translation, [1.0, 2.0, 3.0]);
        assert_eq!(s.shader_ref, -1);
    }
}

#[cfg(test)]
mod shape_vertex_tests {
    use super::{parse_shape, parse_skin_partition};

    /// Three known fp16 bit patterns (exact — no rounding), used as vertex UVs
    /// below: 0.25 = 0x3400, 0.5 = 0x3800, 0.75 = 0x3A00 (verified against
    /// `half_to_f32`'s own decode formula by hand).
    const F16_0_25: [u8; 2] = 0x3400u16.to_le_bytes();
    const F16_0_50: [u8; 2] = 0x3800u16.to_le_bytes();
    const F16_0_75: [u8; 2] = 0x3A00u16.to_le_bytes();

    /// Shared `NiObjectNET` (12) + `NiAVObject` (60, identity transform) +
    /// bounding sphere (16) + skin/shader/alpha refs (12) + `vertex_desc`
    /// (8, `(vf << 44) | stride_words`) + num_tris (u32, SSE) + num_verts
    /// (u16) + data_size (u32) header `parse_shape` expects before its own
    /// per-vertex loop — 118 bytes total.
    fn build_shape_header(vf: u32, stride_words: u32, num_verts: u16, data_size: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Name ref
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Extra Data List
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Controller ref
        b.extend_from_slice(&14u32.to_le_bytes()); // NiAVObject flags
        for c in [0.0f32, 0.0, 0.0] {
            b.extend_from_slice(&c.to_le_bytes()); // Translation
        }
        for c in [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            b.extend_from_slice(&c.to_le_bytes()); // Rotation (identity)
        }
        b.extend_from_slice(&1.0f32.to_le_bytes()); // Scale
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Collision ref
        b.extend_from_slice(&[0u8; 16]); // Bounding sphere
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Skin ref
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Shader ref
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Alpha ref
        let vertex_desc = ((vf as u64) << 44) | (stride_words as u64 & 0xF);
        b.extend_from_slice(&vertex_desc.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // num_tris (SSE, u32) — 0
        b.extend_from_slice(&num_verts.to_le_bytes());
        b.extend_from_slice(&data_size.to_le_bytes());
        b
    }

    /// VF_VERTEX|VF_UVS|VF_NORMAL|VF_EYEDATA (0x001|0x002|0x008|0x100 =
    /// 0x10B) — same eye-data bit `has_eye_data` gates (see its doc at the
    /// top of `parse_shape`) exercised end to end through the public entry
    /// point, with NO declared stride (low nibble 0) so this specifically
    /// pins the sequential eye-data `advance(4)` skip in isolation, not the
    /// stride guard added alongside it (that's `stride_guard_recovers_...`
    /// below). 2 vertices, 28 bytes each (pos 12 + pad 4 + uv 4 + normal 3 +
    /// bitangent-Y-byte 1 + eye-data 4).
    #[test]
    fn eye_data_bit_does_not_desync_the_next_vertex() {
        let mut raw = build_shape_header(0x10B, 0, 2, 56);
        // Vertex 1.
        raw.extend_from_slice(&1.0f32.to_le_bytes());
        raw.extend_from_slice(&2.0f32.to_le_bytes());
        raw.extend_from_slice(&3.0f32.to_le_bytes());
        raw.extend_from_slice(&0.0f32.to_le_bytes()); // padding (no tangent)
        raw.extend_from_slice(&F16_0_25); // U
        raw.extend_from_slice(&F16_0_75); // V
        raw.extend_from_slice(&[0xFF, 0x80, 0x80]); // normal (unorm bytes: +X)
        raw.push(0); // bitangent-Y byte (unused, no tangent)
        raw.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes()); // Eye Data (skipped)
        // Vertex 2 — the one under test.
        raw.extend_from_slice(&4.0f32.to_le_bytes());
        raw.extend_from_slice(&5.0f32.to_le_bytes());
        raw.extend_from_slice(&6.0f32.to_le_bytes());
        raw.extend_from_slice(&0.0f32.to_le_bytes());
        raw.extend_from_slice(&F16_0_50); // U
        raw.extend_from_slice(&F16_0_50); // V
        raw.extend_from_slice(&[0x80, 0xFF, 0x80]); // normal (unorm bytes: +Y)
        raw.push(0);
        raw.extend_from_slice(&0xCAFE_F00Du32.to_le_bytes()); // Eye Data (skipped)

        let shape = parse_shape("BSTriShape", &raw, &[], 131).expect("parses");
        assert_eq!(shape.verts, vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        let uvs = shape.uvs.expect("uvs present");
        assert_eq!(uvs.len(), 2);
        assert!((uvs[1][0] - 0.5).abs() < 1e-6 && (uvs[1][1] - 0.5).abs() < 1e-6);
        let normals = shape.normals.expect("normals present");
        assert!((normals[1][1] - 1.0).abs() < 1e-6);
        // Without `if has_eye_data { r.advance(4)?; }`, vertex 2 would start 4
        // bytes early and read part of vertex 1's Eye Data / vertex 2's own
        // position as its UV instead of the true F16_0_50/F16_0_50 pair —
        // checked by temporarily deleting that `advance(4)?` call and
        // re-running: `uvs[1]` decoded as garbage and this assertion failed.
    }

    /// Fix-list item 9: `VF_TANGENT` (0x010) set WITHOUT `VF_NORMAL` (0x008)
    /// — not seen on a real SSE file (every shipped `BSVertexDesc` sets both
    /// together), but nif.xml documents the Tangent/Bitangent-Z field's
    /// presence condition as `vf & 0x18 == 0x18` (both bits), not
    /// `VF_TANGENT` alone. Before this fix, `tangents` was populated purely
    /// off `has_tangent`, so this synthetic record (no UV, no normal, no
    /// colour, no skinning) would have produced a bogus tangent despite
    /// never declaring a normal. MUST FAIL before the fix: with the old
    /// `if has_tangent` gate, parsing this exact byte layout — position
    /// (12 bytes) plus the bitangent-X padding slot (4 bytes, present
    /// because `has_tangent`), 16 bytes total, matching `data_size` — would
    /// then try to read 4 MORE (nonexistent) tangent bytes past the
    /// declared `data_size`, which either errors (not what this test
    /// checks) or, worse, if it happened to succeed by reading into
    /// whatever follows in a larger real file, silently fabricates a
    /// tangent. Gating on `has_normal && has_tangent` means those bytes are
    /// correctly never read at all here.
    #[test]
    fn tangent_without_normal_is_not_read_as_tangent_data() {
        const VF_VERTEX_AND_TANGENT: u32 = 0x001 | 0x010;
        let mut raw = build_shape_header(VF_VERTEX_AND_TANGENT, 0, 1, 16);
        raw.extend_from_slice(&1.0f32.to_le_bytes());
        raw.extend_from_slice(&2.0f32.to_le_bytes());
        raw.extend_from_slice(&3.0f32.to_le_bytes());
        raw.extend_from_slice(&0.5f32.to_le_bytes()); // Bitangent X (has_tangent slot)

        let shape = parse_shape("BSTriShape", &raw, &[], 131).expect("parses");
        assert_eq!(shape.verts, vec![[1.0, 2.0, 3.0]]);
        assert!(
            shape.tangents.is_none(),
            "VF_TANGENT without VF_NORMAL must not populate tangents, got {:?}",
            shape.tangents
        );
    }

    /// A per-vertex stride LARGER than the sum of every field this parser
    /// knows how to read (the case an unmodeled future flag bit would
    /// produce — see `parse_shape`'s `stride` doc). VF_VERTEX|VF_UVS only
    /// (0x003): known fields sum to 20 bytes/vertex (pos 12 + pad 4 + uv 4),
    /// but the file declares 24 (an extra, unmodeled 4-byte field after each
    /// vertex — low nibble 6, i.e. `6 * 4 = 24`). Only the stride-guard
    /// re-seek keeps vertex 2 aligned.
    #[test]
    fn stride_guard_recovers_from_an_unmodeled_trailing_field() {
        let mut raw = build_shape_header(0x003, 6, 2, 48);
        // Vertex 1 (24 real bytes: pos 12 + pad 4 + uv 4 + 4 unmodeled).
        raw.extend_from_slice(&10.0f32.to_le_bytes());
        raw.extend_from_slice(&20.0f32.to_le_bytes());
        raw.extend_from_slice(&30.0f32.to_le_bytes());
        raw.extend_from_slice(&0.0f32.to_le_bytes());
        raw.extend_from_slice(&F16_0_25); // U
        raw.extend_from_slice(&F16_0_75); // V
        raw.extend_from_slice(&0xAAAA_AAAAu32.to_le_bytes()); // unmodeled field
        // Vertex 2 — the one under test.
        raw.extend_from_slice(&40.0f32.to_le_bytes());
        raw.extend_from_slice(&50.0f32.to_le_bytes());
        raw.extend_from_slice(&60.0f32.to_le_bytes());
        raw.extend_from_slice(&0.0f32.to_le_bytes());
        raw.extend_from_slice(&F16_0_50); // U
        raw.extend_from_slice(&F16_0_50); // V
        raw.extend_from_slice(&0xBBBB_BBBBu32.to_le_bytes()); // unmodeled field

        let shape = parse_shape("BSTriShape", &raw, &[], 131).expect("parses");
        assert_eq!(shape.verts, vec![[10.0, 20.0, 30.0], [40.0, 50.0, 60.0]]);
        let uvs = shape.uvs.expect("uvs present");
        assert!(
            (uvs[1][0] - 0.5).abs() < 1e-6 && (uvs[1][1] - 0.5).abs() < 1e-6,
            "vertex 2's UV should be [0.5, 0.5], got {:?} — without the stride \
             re-seek, sequential reads land 4 bytes early (inside the unmodeled \
             field) and desync every field from here on",
            uvs[1]
        );
    }

    /// `parse_skin_partition`'s global vertex block header: num_partitions
    /// (u32, 0) + gdata_size (u32) + gvert_size (u32) + gvert_desc (u64,
    /// `(gvf << 44) | 0`) — 20 bytes before the global vertex data itself.
    fn build_skin_partition_header(gvf: u32, gvert_size: u32, gdata_size: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0u32.to_le_bytes()); // num_partitions
        b.extend_from_slice(&gdata_size.to_le_bytes());
        b.extend_from_slice(&gvert_size.to_le_bytes());
        let gvert_desc = (gvf as u64) << 44;
        b.extend_from_slice(&gvert_desc.to_le_bytes());
        b
    }

    /// Stride-guard counterpart for `parse_skin_partition`: `gvert_size`
    /// declares 24 bytes/vertex, but VF_VERTEX|VF_UVS alone (0x003) only
    /// accounts for 20 (pos 12 + pad 4 + uv 4) — the extra 4 is an
    /// unmodeled trailing field, exactly like the shape-level test above.
    ///
    /// `parse_skin_partition` has NO conditional fallback on this guard the
    /// way `parse_shape` does (`gvert_size` is always a real file field
    /// here, never legitimately absent) — it reseeks to
    /// `gstart + i * gvert_size` at the top of EVERY iteration
    /// unconditionally. That makes THIS test the load-bearing one for this
    /// path, and makes `has_sp_eye_data`'s own `advance(4)` un-testable in
    /// isolation: with the unconditional reseek in place, deleting that
    /// `advance(4)` produces byte-for-byte identical output, because every
    /// vertex's read position is re-derived from `gvert_size` regardless of
    /// where the PREVIOUS vertex's reads left off (checked by hand: deleting
    /// it and rerunning every test in this module left them all green). The
    /// shape-level `eye_data_bit_does_not_desync_the_next_vertex` above still
    /// pins that exact bug for `parse_shape`, where the stride guard has a
    /// zero-stride fallback and so does NOT subsume it.
    #[test]
    fn skin_partition_stride_guard_recovers_from_an_unmodeled_trailing_field() {
        let mut raw = build_skin_partition_header(0x003, 24, 48);
        raw.extend_from_slice(&10.0f32.to_le_bytes());
        raw.extend_from_slice(&20.0f32.to_le_bytes());
        raw.extend_from_slice(&30.0f32.to_le_bytes());
        raw.extend_from_slice(&0.0f32.to_le_bytes());
        raw.extend_from_slice(&F16_0_25);
        raw.extend_from_slice(&F16_0_75);
        raw.extend_from_slice(&0xAAAA_AAAAu32.to_le_bytes());
        raw.extend_from_slice(&40.0f32.to_le_bytes());
        raw.extend_from_slice(&50.0f32.to_le_bytes());
        raw.extend_from_slice(&60.0f32.to_le_bytes());
        raw.extend_from_slice(&0.0f32.to_le_bytes());
        raw.extend_from_slice(&F16_0_50);
        raw.extend_from_slice(&F16_0_50);
        raw.extend_from_slice(&0xBBBB_BBBBu32.to_le_bytes());

        let sp = parse_skin_partition(&raw).expect("parses");
        let verts = sp.verts.expect("verts present");
        assert_eq!(verts, vec![[10.0, 20.0, 30.0], [40.0, 50.0, 60.0]]);
        let uvs = sp.uvs.expect("uvs present");
        assert!(
            (uvs[1][0] - 0.5).abs() < 1e-6 && (uvs[1][1] - 0.5).abs() < 1e-6,
            "vertex 2's UV should be [0.5, 0.5], got {:?}",
            uvs[1]
        );
    }

    /// One VF_VERTEX|VF_UVS|VF_NORMAL|VF_TANGENT (0x01B) vertex record, 28
    /// bytes: pos 12 + bitangent X f32 4 + uv 4 + normal 3 + bitangent-Y
    /// byte 1 + tangent 3 + bitangent-Z byte 1. Normal = +X, tangent = +Y,
    /// written as UNSIGNED `ByteVector3` bytes (0xFF = +1, 0x00 = -1, 0x80 =
    /// ~0) the way Bethesda's exporter and NifSkope encode them.
    fn unorm_normal_tangent_vertex() -> Vec<u8> {
        let mut v = Vec::new();
        for c in [1.0f32, 2.0, 3.0] {
            v.extend_from_slice(&c.to_le_bytes());
        }
        v.extend_from_slice(&0.0f32.to_le_bytes()); // bitangent X
        v.extend_from_slice(&F16_0_50);
        v.extend_from_slice(&F16_0_50);
        v.extend_from_slice(&[0xFF, 0x80, 0x00]); // normal: +1, ~0, -1
        v.push(0x80); // bitangent Y
        v.extend_from_slice(&[0x00, 0xFF, 0x80]); // tangent: -1, +1, ~0
        v.push(0xFF); // bitangent Z
        v
    }

    fn assert_unorm_decoded(normals: &[crate::Vec3], tangents: &[crate::Vec3]) {
        let close = |a: crate::Vec3, b: crate::Vec3| (0..3).all(|k| (a[k] - b[k]).abs() < 0.01);
        assert!(
            close(normals[0], [1.0, 0.0, -1.0]),
            "normal bytes [FF,80,00] must decode as unsigned (b/255*2-1) to \
             ~[1,0,-1] -- the NifSkope ByteVector3 mapping; a signed i8/127 \
             read gives ~[-0.008,-1,0], a vector pointing somewhere else \
             entirely (the FaceGen hair dark-block bug). got {:?}",
            normals[0]
        );
        assert!(
            close(tangents[0], [-1.0, 1.0, 0.0]),
            "tangent bytes [00,FF,80] must decode to ~[-1,1,0], got {:?}",
            tangents[0]
        );
    }

    /// Inline `BSTriShape` vertex data: Normal/Tangent are unsigned bytes.
    #[test]
    fn shape_normal_and_tangent_bytes_decode_unsigned() {
        let mut raw = build_shape_header(0x01B, 7, 1, 28);
        raw.extend_from_slice(&unorm_normal_tangent_vertex());
        let shape = parse_shape("BSTriShape", &raw, &[], 131).expect("parses");
        assert_unorm_decoded(
            &shape.normals.expect("normals present"),
            &shape.tangents.expect("tangents present"),
        );
    }

    /// `NiSkinPartition` global vertex data (where a skinned SSE shape --
    /// every FaceGen hair/brow/eye shape -- keeps its normals): same rule.
    #[test]
    fn skin_partition_normal_and_tangent_bytes_decode_unsigned() {
        let mut raw = build_skin_partition_header(0x01B, 28, 28);
        raw.extend_from_slice(&unorm_normal_tangent_vertex());
        let sp = parse_skin_partition(&raw).expect("parses");
        assert_unorm_decoded(
            &sp.normals.expect("normals present"),
            &sp.tangents.expect("tangents present"),
        );
    }
}

/// `NiAVObject` Flags round-trip (bit 0 = Hidden, [`crate::NIF_HIDDEN_BIT`])
/// through every block type with its own `NiAVObject` prefix — the
/// render-view hidden-shape skip (mesh.rs) is only correct if these values
/// actually make it out of the parser rather than being discarded by
/// `parse_niavobject`'s `advance(4)` (the pre-fix behaviour).
#[cfg(test)]
mod avobject_flags_tests {
    use super::{parse_ni_tri_shape, parse_node, parse_particle_system, parse_shape};
    use crate::{NIF_HIDDEN_BIT, is_hidden_flag};

    /// `NiObjectNET` (12 bytes: name ref, 0 extra-data, controller ref) +
    /// `NiAVObject` (flags as a 4-byte-aligned u16 + translation + identity
    /// rotation + scale + collision ref).
    fn niobject_net_and_avobject(flags: u16) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Name ref
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Extra Data List
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Controller ref
        b.extend_from_slice(&(flags as u32).to_le_bytes()); // NiAVObject flags (+ padding)
        for c in [1.0f32, 2.0, 3.0] {
            b.extend_from_slice(&c.to_le_bytes()); // Translation
        }
        for c in [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            b.extend_from_slice(&c.to_le_bytes()); // Rotation (identity)
        }
        b.extend_from_slice(&1.0f32.to_le_bytes()); // Scale
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Collision ref
        b
    }

    #[test]
    fn node_flags_are_not_discarded() {
        let mut raw = niobject_net_and_avobject(NIF_HIDDEN_BIT);
        raw.extend_from_slice(&0u32.to_le_bytes()); // Num children = 0
        let node = parse_node("NiNode", &raw, &[]).expect("parses");
        assert_eq!(node.flags, NIF_HIDDEN_BIT);
        assert!(is_hidden_flag(node.flags));

        let mut visible_raw = niobject_net_and_avobject(0);
        visible_raw.extend_from_slice(&0u32.to_le_bytes());
        let visible = parse_node("NiNode", &visible_raw, &[]).expect("parses");
        assert!(
            !is_hidden_flag(visible.flags),
            "a node with no flags set must not read as hidden"
        );
    }

    #[test]
    fn particle_system_flags_are_not_discarded() {
        let mut raw = niobject_net_and_avobject(NIF_HIDDEN_BIT);
        raw.extend_from_slice(&[0u8; 16]); // Bounding sphere
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Skin ref
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Shader ref
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Alpha ref
        let s = parse_particle_system("NiParticleSystem", &raw, &[]).expect("parses");
        assert!(is_hidden_flag(s.flags));
    }

    #[test]
    fn bstrishape_flags_are_not_discarded() {
        let mut raw = niobject_net_and_avobject(NIF_HIDDEN_BIT);
        raw.extend_from_slice(&[0u8; 16]); // Bounding sphere
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Skin ref
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Shader ref
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Alpha ref
        raw.extend_from_slice(&0u64.to_le_bytes()); // vertex_desc: VF=0, 0 verts
        raw.extend_from_slice(&0u32.to_le_bytes()); // num_tris (SSE, u32)
        raw.extend_from_slice(&0u16.to_le_bytes()); // num_verts
        raw.extend_from_slice(&0u32.to_le_bytes()); // data_size
        let shape = parse_shape("BSTriShape", &raw, &[], 131).expect("parses");
        assert!(is_hidden_flag(shape.flags));
    }

    #[test]
    fn old_nitrishape_flags_are_not_discarded() {
        let mut raw = niobject_net_and_avobject(NIF_HIDDEN_BIT);
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Data ref
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Skin ref
        raw.extend_from_slice(&0u32.to_le_bytes()); // num_materials = 0
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // active material
        raw.push(0); // material needs update (bool)
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Shader ref
        raw.extend_from_slice(&(-1i32).to_le_bytes()); // Alpha ref
        let shape = parse_ni_tri_shape("NiTriShape", &raw, &[]).expect("parses");
        assert!(is_hidden_flag(shape.flags));
    }
}

#[cfg(test)]
mod shader_head_and_string_tests {
    use super::{decode_nif_string, parse_shader};

    /// nif.xml NiObjectNET for BSLightingShaderProperty: Shader Type (u32),
    /// Name, Num Extra Data List + refs, Controller; then SF1, SF2, UV offset,
    /// UV scale, Texture Set.
    fn body(shader_type: u32, name: i32, extra: &[i32], texset: i32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&shader_type.to_le_bytes());
        b.extend_from_slice(&name.to_le_bytes());
        b.extend_from_slice(&(extra.len() as u32).to_le_bytes());
        for x in extra {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&(-1i32).to_le_bytes()); // controller
        b.extend_from_slice(&0x8240_0301u32.to_le_bytes()); // SF1
        b.extend_from_slice(&0x8021u32.to_le_bytes()); // SF2
        for c in [0.0f32, 0.0, 1.0, 1.0] {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.extend_from_slice(&texset.to_le_bytes());
        b
    }

    #[test]
    fn shader_type_precedes_name_with_and_without_extra_data() {
        let strings: Vec<String> = ["zero", "one", "two", "HairMat"].map(String::from).into();
        for extra in [&[][..], &[9, 10][..]] {
            let s = parse_shader("BSLightingShaderProperty", &body(1, 3, extra, 7), &strings)
                .expect("parses");
            // Old decode: name = strings[shader_type] = "one", fields shifted.
            assert_eq!(s.name, "HairMat", "extra {extra:?}");
            assert_eq!(s.shader_type, 1);
            assert_eq!(s.shader_flags_1, 0x8240_0301);
            assert_eq!(s.texture_set_ref, 7);
            assert_eq!(s.uv_scale, [1.0, 1.0]);
        }
    }

    #[test]
    fn strings_are_utf8_else_windows_1252() {
        assert_eq!(decode_nif_string(b"plain\\path.dds"), "plain\\path.dds");
        assert_eq!(decode_nif_string("naïve".as_bytes()), "naïve");
        assert_eq!(
            decode_nif_string(b"caf\xE9 \x80 \x81 \x9F"),
            "caf\u{e9} \u{20ac} \u{81} \u{178}"
        );
        // Every byte maps to exactly one char: nothing is lost.
        let all: Vec<u8> = (0x80..=0xFFu8).collect();
        assert_eq!(decode_nif_string(&all).chars().count(), all.len());
        assert!(!decode_nif_string(&all).contains('\u{FFFD}'));
    }
}
