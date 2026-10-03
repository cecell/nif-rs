//! NIF block data types.
//!
//! The Python reference uses a class hierarchy with `NifBlock` as a shared
//! base. In Rust we represent the union with a single [`NifBlock`] enum where
//! each variant carries a dedicated struct. Block types that the parser does
//! not know how to decode are preserved as [`NifBlock::Other`] — their raw
//! bytes are stored so that downstream tooling can still inspect them, and
//! (more importantly) so that block indices referenced from other blocks stay
//! aligned with the on-disk layout.

/// A 3-component position / translation vector.
pub type Vec3 = [f32; 3];

/// A 3x3 rotation matrix stored row-major as nine floats.
pub type Mat3 = [f32; 9];

/// 4-channel normalised RGBA colour.
pub type Rgba = [f32; 4];

/// A single NIF scene-graph block.
///
/// Variants correspond to block-type families in the on-disk NIF. Unknown
/// block types are stored verbatim as [`NifBlock::Other`].
#[derive(Debug, Clone)]
pub enum NifBlock {
    /// `NiNode` / `BSFadeNode` / similar scene-graph nodes with children.
    Node(NifNodeBlock),
    /// `BSTriShape` and its variants — geometry with vertices and triangles.
    Shape(NifShapeBlock),
    /// `BSLightingShaderProperty` — material / shader properties.
    Shader(NifShaderBlock),
    /// `BSShaderTextureSet` — set of texture paths for a shader.
    TextureSet(NifTextureSetBlock),
    /// `NiSkinInstance` / `BSDismemberSkinInstance` — binds a shape to a
    /// skeleton and skin-partition block.
    SkinInstance(NifSkinInstanceBlock),
    /// `NiSkinData` — overall and per-bone bind-pose transforms.
    SkinData(NifSkinDataBlock),
    /// `NiSkinPartition` — triangles / vertex data for skinned meshes.
    SkinPartition(NifSkinPartitionBlock),
    /// Any block type the parser does not know how to decode. The raw bytes
    /// are preserved so that downstream code can still inspect or re-export
    /// them, and so that block-index references remain valid.
    Other {
        /// Block-type string from the NIF's block-type table.
        block_type: String,
        /// Raw on-disk bytes for this block (size taken from the NIF's
        /// per-block size table).
        raw: Vec<u8>,
    },
}

impl NifBlock {
    /// Return the NIF block-type string (e.g. `"BSTriShape"`) for any variant.
    pub fn block_type(&self) -> &str {
        match self {
            NifBlock::Node(b) => &b.block_type,
            NifBlock::Shape(b) => &b.block_type,
            NifBlock::Shader(b) => &b.block_type,
            NifBlock::TextureSet(_) => "BSShaderTextureSet",
            NifBlock::SkinInstance(b) => &b.block_type,
            NifBlock::SkinData(_) => "NiSkinData",
            NifBlock::SkinPartition(_) => "NiSkinPartition",
            NifBlock::Other { block_type, .. } => block_type,
        }
    }
}

/// `NiNode` / `BSFadeNode` — a scene-graph node carrying a transform and a
/// list of child block indices.
#[derive(Debug, Clone)]
pub struct NifNodeBlock {
    /// Concrete block-type name from the NIF (e.g. `"BSFadeNode"`).
    pub block_type: String,
    /// Resolved name string (may be empty).
    pub name: String,
    /// Translation in parent-local space.
    pub translation: Vec3,
    /// Row-major 3x3 rotation matrix.
    pub rotation: Mat3,
    /// Uniform scale factor.
    pub scale: f32,
    /// Indices into [`crate::NifFile::blocks`] of the child blocks.
    pub children: Vec<i32>,
    /// `NiAVObject` Flags (see [`NIF_HIDDEN_BIT`]) — bit 0 marks this node,
    /// and (per NifSkope's `Node::isHidden`, `gl/glnode.cpp`) every one of
    /// its descendants, hidden. 0 for any block type this parser doesn't
    /// decode via [`crate::parser`]'s `parse_niavobject`.
    pub flags: u16,
}

/// `NiAVObject` Flags bit 0 — "Hidden" (NifSkope `gl/glnode.cpp`,
/// `NodeState::hidden`/`flags.node.hidden`). The game, and NifSkope with its
/// "Show Hidden" toggle off, never draw a shape with this bit set, nor any
/// shape under a `NiNode` with this bit set. See [`NifShapeBlock::flags`] /
/// [`NifNodeBlock::flags`].
pub const NIF_HIDDEN_BIT: u16 = 0x1;

/// Whether `flags` has the Hidden bit ([`NIF_HIDDEN_BIT`]) set.
pub fn is_hidden_flag(flags: u16) -> bool {
    flags & NIF_HIDDEN_BIT != 0
}

/// `BSTriShape` / `BSDynamicTriShape` / `BSMeshLODTriShape` — geometry block.
#[derive(Debug, Clone)]
pub struct NifShapeBlock {
    /// Concrete block-type name from the NIF (e.g. `"BSTriShape"`).
    pub block_type: String,
    /// Resolved name string.
    pub name: String,
    /// Translation in parent-local space.
    pub translation: Vec3,
    /// Row-major 3x3 rotation matrix.
    pub rotation: Mat3,
    /// Uniform scale factor.
    pub scale: f32,
    /// Vertex positions in shape-local space.
    pub verts: Vec<Vec3>,
    /// Optional normals, one per vertex.
    pub normals: Option<Vec<Vec3>>,
    /// Triangle list — each tuple is three vertex indices.
    pub tris: Vec<[u16; 3]>,
    /// Optional per-vertex RGBA colour.
    pub vertex_colors: Option<Vec<Rgba>>,
    /// Optional per-vertex UVs.
    pub uvs: Option<Vec<[f32; 2]>>,
    /// Optional per-vertex tangents.
    pub tangents: Option<Vec<Vec3>>,
    /// Optional per-vertex bitangents.
    pub bitangents: Option<Vec<Vec3>>,
    /// Block index of the `NiSkinInstance`, or `-1` if unskinned.
    pub skin_ref: i32,
    /// Block index of the `BSLightingShaderProperty`, or `-1`.
    pub shader_ref: i32,
    /// Block index of the alpha-property block, or `-1`.
    pub alpha_ref: i32,
    /// Per-vertex bone weights (four per vertex) for skinned shapes.
    pub bone_weights: Option<Vec<[f32; 4]>>,
    /// Per-vertex bone indices (four per vertex) for skinned shapes.
    pub bone_indices: Option<Vec<[u8; 4]>>,
    /// Block index of the geometry-data block (`NiTriShapeData`) for the OLD
    /// `NiTriShape`/`NiTriStrips` family, whose geometry lives in a separate
    /// referenced block rather than inline. `-1` for `BSTriShape` (inline geom).
    /// Resolved into `verts`/`tris`/… by `NifFile::resolve_tri_shape_data`.
    pub data_ref: i32,
    /// `NiAVObject` Flags — see [`NifNodeBlock::flags`]'s doc and
    /// [`NIF_HIDDEN_BIT`]. 0 for a bare geometry-data block (e.g.
    /// `NiTriShapeData`, built by `bare_geom_shape`), which has no
    /// `NiAVObject` prefix of its own — its OWNING `NiTriShape` block
    /// carries the real flags instead.
    pub flags: u16,
}

/// Well-known `BSLightingShaderPropertyShaderType` enum values (NifSkope),
/// used as DERIVED markers for [`NifShaderBlock::shader_type`] — see that
/// field's doc for why they are computed post-parse (`NifFile::
/// resolve_shader_hints`) rather than decoded from a fixed on-disk offset.
pub const SHADER_TYPE_FACE_TINT: u32 = 4;
/// Set for a shader that decoded a trailing 12-byte tint colour (see
/// [`NifShaderBlock::trailing_tint_color`]) AND whose texture set rules out
/// an Eye_Envmap false-positive. **Not the same confidence as
/// [`SHADER_TYPE_FACE_TINT`]**: nif.xml's real `BSLightingShaderType` enum
/// has BOTH `Hair_Tint` (6) and `Skin_Tint` (5) leaving a trailing colour in
/// this position, and nif-header can't yet tell them apart from the body
/// alone (would need the actual on-disk shader-type field, which isn't
/// reliably positioned here — see [`NifShaderBlock::shader_type`]'s doc).
/// Named for its VALUE (6, `Hair_Tint`'s enum value) as the more common case
/// (hair/brow/beard), not as a verified identification — a scar/blemish
/// decal (`Skin_Tint`, 5) can set this too (observed: a NIF's
/// `MarksFemaleHumanoid03LeftGash` scar shape). The RENDERED result is
/// unaffected either way — NifSkope applies the identical straight multiply
/// for both shader types — this only affects what a debug dump or sidecar
/// calls the tint.
pub const SHADER_TYPE_TRAILING_TINT: u32 = 6;
/// Deprecated alias — renamed to [`SHADER_TYPE_TRAILING_TINT`] (batch-3
/// review finding 8): the earlier name implied a confidence this marker
/// doesn't have (see that const's own doc — a `Skin_Tint` scar/blemish decal
/// sets it too). Kept, not removed, since other lanes consume nif-header's
/// public API and this batch doesn't own coordinating their call sites.
#[deprecated(note = "renamed to SHADER_TYPE_TRAILING_TINT — see its doc")]
pub const SHADER_TYPE_HAIR_TINT: u32 = SHADER_TYPE_TRAILING_TINT;

/// `BSLightingShaderProperty` — material / shader information for a shape.
#[derive(Debug, Clone)]
pub struct NifShaderBlock {
    /// Concrete block-type name (e.g. `"BSLightingShaderProperty"`).
    pub block_type: String,
    /// Resolved name string.
    pub name: String,
    /// Skyrim shader sub-type (`BSLightingShaderType`): 0 = Default, 1 =
    /// Environment Map, 5 = Eye Environment Map, … ⚠ NOT decoded from a fixed
    /// on-disk offset — raw-byte dumps of real SSE meshes (`NIF_DUMP_SHADER=1`)
    /// show the field nif.xml documents at this position is not reliably
    /// present/aligned for shipped SSE `BSLightingShaderProperty` bodies (see
    /// `parser::parse_shader`'s field-layout note). Instead, [`NifFile::
    /// resolve_shader_hints`] DERIVES [`SHADER_TYPE_FACE_TINT`] and
    /// [`SHADER_TYPE_TRAILING_TINT`] from evidence that IS reliable —
    /// texture-slot content and a decoded trailing tint colour — after every
    /// block has parsed. Left `0` ("not recognised as Face_Tint or a
    /// trailing-tint shader"; not necessarily truly Default) for everything
    /// else, including Eye_Envmap,
    /// which this crate does not attempt to identify. Env-mapping (glass/
    /// metal reflection) is separately gated on the SLSF1 Environment_Mapping
    /// flag (`shader_flags_1 & 0x80`), not this field.
    pub shader_type: u32,
    /// Block index of a `BSShaderTextureSet`, or `-1`.
    pub texture_set_ref: i32,
    /// First 32-bit shader flags word.
    pub shader_flags_1: u32,
    /// Second 32-bit shader flags word.
    pub shader_flags_2: u32,
    /// UV offset applied to texture sampling (U, V).
    pub uv_offset: [f32; 2],
    /// UV scale applied to texture sampling (U, V).
    pub uv_scale: [f32; 2],
    /// Emissive colour (R, G, B).
    pub emissive_color: Vec3,
    /// Emissive colour multiplier.
    pub emissive_mult: f32,
    /// Glossiness exponent.
    pub glossiness: f32,
    /// Specular strength scalar.
    pub specular_strength: f32,
    /// Specular colour tint (R, G, B).
    pub specular_color: Vec3,
    /// Environment Map Scale (`envReflection` in NifSkope) — strength of the
    /// cubemap reflection. The trailing float of a `BSLightingShaderProperty`
    /// body when Environment_Mapping is active; defaults to 1.0 when absent.
    pub env_map_scale: f32,
    /// `BSEffectShaderProperty` inline **Source Texture** path (the effect/decal
    /// texture, e.g. candle smoke). `None` for `BSLightingShaderProperty`.
    pub source_texture: Option<String>,
    /// `BSEffectShaderProperty` **Base Color** (RGBA tint). Multiplies the source
    /// texture — this is what turns a grey glow texture (`mx_lightglow`) into an
    /// orange fire, or gives a decal its colour/alpha. `[1.0; 4]` for a
    /// `BSLightingShaderProperty` and when the effect layout can't be decoded.
    pub base_color: [f32; 4],
    /// `BSEffectShaderProperty` **Base Color Scale** — a brightness multiplier for
    /// the RGB of [`Self::base_color`] (fire/glow intensity). `1.0` default.
    pub base_color_scale: f32,
    /// `BSEffectShaderProperty` **view-angle falloff**: `[falloff_start_angle,
    /// falloff_stop_angle, falloff_start_opacity, falloff_stop_opacity]`. The
    /// angles are DOT-PRODUCT thresholds (cosines) between the surface normal
    /// and the view direction, not degrees — `start_angle` near `1.0` (facing
    /// the camera) and `stop_angle` near `0.0` (grazing/edge-on) is typical for
    /// window light-shaft / god-ray meshes, softening their hard silhouette.
    /// `None` for `BSLightingShaderProperty` and when the effect layout can't be
    /// decoded.
    pub falloff: Option<[f32; 4]>,
    /// Trailing tint colour (RGB), decoded from a trailing 3-float tail on
    /// the shader body that a `Hair_Tint`(6)- or `Skin_Tint`(5)-shaded shape
    /// carries after its other fields (verified against a real FaceGen NIF:
    /// a character's hair AND eyebrow shapes both carry the identical extra
    /// 12 bytes decoding to a plausible RGB triple, matching Skyrim's
    /// brow-follows-hair-colour behaviour — see `parser::parse_shader`).
    /// **Not necessarily hair** despite the common case — see
    /// [`SHADER_TYPE_TRAILING_TINT`]'s doc; a scar/blemish decal
    /// (`Skin_Tint`) leaves the same 12-byte remainder and nif-header can't
    /// yet tell the two apart. Tentatively set whenever exactly 12 bytes
    /// remain after the normally-decoded fields; [`NifFile::
    /// resolve_shader_hints`] then clears it back to `None` for a shape whose
    /// texture set proves it's actually something else (e.g. an Eye_Envmap
    /// body that coincidentally leaves the same remainder). `None` for every
    /// other material.
    pub trailing_tint_color: Option<Vec3>,
}

impl NifShaderBlock {
    /// Deprecated alias — the field was renamed to
    /// [`NifShaderBlock::trailing_tint_color`] (batch-3 review finding 8; see
    /// that field's doc for why "hair" overclaims). Kept, not removed, since
    /// other lanes consume nif-header's public API and this batch doesn't own
    /// coordinating their call sites.
    #[deprecated(note = "renamed to NifShaderBlock::trailing_tint_color — see its doc")]
    pub fn hair_tint_color(&self) -> Option<Vec3> {
        self.trailing_tint_color
    }
}

/// `BSShaderTextureSet` — list of texture paths referenced by a shader block.
#[derive(Debug, Clone)]
pub struct NifTextureSetBlock {
    /// Texture paths (typically 9 slots: diffuse, normal, glow, etc.).
    pub textures: Vec<String>,
}

/// `NiSkinInstance` / `BSDismemberSkinInstance` — links a shape to its skin
/// data and skin partition blocks.
#[derive(Debug, Clone)]
pub struct NifSkinInstanceBlock {
    /// Concrete block-type name from the NIF.
    pub block_type: String,
    /// Block index of the `NiSkinData`, or `-1`.
    pub skin_data_ref: i32,
    /// Block index of the `NiSkinPartition`, or `-1`.
    pub skin_partition_ref: i32,
    /// Block index of the skeleton-root node, or `-1`.
    pub skeleton_root_ref: i32,
    /// Block indices of the bone `NiNode`s used by this skin.
    pub bone_refs: Vec<i32>,
}

/// `NiSkinData` — overall skin transform and per-bone bind-pose transforms.
#[derive(Debug, Clone)]
pub struct NifSkinDataBlock {
    /// The overall skin transform (rotation, translation, scale).
    pub overall_transform: SkinTransform,
    /// Per-bone bind-pose transforms, one per bone.
    pub bone_transforms: Vec<SkinTransform>,
}

/// A skin-space transform: rotation, translation and uniform scale.
#[derive(Debug, Clone, Copy)]
pub struct SkinTransform {
    /// Row-major 3x3 rotation matrix.
    pub rotation: Mat3,
    /// Translation vector.
    pub translation: Vec3,
    /// Uniform scale factor.
    pub scale: f32,
}

/// `NiSkinPartition` — triangle list and optional vertex data for skinned
/// meshes. In SSE the vertex data lives in a single global block shared by
/// every partition.
#[derive(Debug, Clone)]
pub struct NifSkinPartitionBlock {
    /// Aggregated triangle list across every partition.
    pub triangles: Vec<[u16; 3]>,
    /// Optional global vertex positions.
    pub verts: Option<Vec<Vec3>>,
    /// Optional global vertex normals.
    pub normals: Option<Vec<Vec3>>,
    /// Optional global vertex UVs.
    pub uvs: Option<Vec<[f32; 2]>>,
    /// Optional global vertex tangents.
    pub tangents: Option<Vec<Vec3>>,
    /// Optional global vertex bitangents.
    pub bitangents: Option<Vec<Vec3>>,
    /// Optional per-vertex bone weights.
    pub bone_weights: Option<Vec<[f32; 4]>>,
    /// Optional per-vertex bone indices.
    pub bone_indices: Option<Vec<[u8; 4]>>,
}
