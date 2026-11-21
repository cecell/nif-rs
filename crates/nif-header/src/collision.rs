//! Havok collision -> typed structs and triangles in NIF-root space.
//!
//! Moved here from `occluder-solver/src/havok.rs` (2026-11-20, nif-ffi Batch
//! B); the frame rules and [`HAVOK_TO_UNITS`] are unchanged, and occluder-solver
//! now consumes this decode. The parser keeps every `bhk*` block as raw bytes
//! ([`NifBlock::Other`]); this module decodes them on demand from a parsed
//! [`NifFile`]. Field orders are `nif.xml` and xEdit's
//! `Core/wbDataFormatNif.pas`; the compressed-mesh layout was proved by landing
//! on the exact block end for 645/645 sampled files (see the
//! `compressed_mesh_blocks_end_exactly` real-data test).
//!
//! Frames. A shape lives in its rigid body's frame; a `bhkRigidBodyT` carries
//! a translation (metres) and quaternion that place that frame in the
//! collision object's owner node; a plain `bhkRigidBody` carries the same
//! fields but the engine ignores them (xEdit applies the transform for the
//! `T` flavour only, and so do we). Result:
//!
//! ```text
//! root = world(owner node) * [body T/R if bhkRigidBodyT] * [wrappers] * (metres * 69.99125)
//! ```
//!
//! "Owner node" is the node whose `NiAVObject` collision ref names the
//! collision object (now kept by the parser, see
//! [`NifFile::object_links`]); a collision object nothing points at falls back
//! to its own target pointer.
//!
//! Only layers [`is_solid_layer`] (Static, AnimStatic) are "solid"; the rest
//! (a moss cap on layer Transparent, triggers, clutter) are decoded and
//! reported but must not seed a solid.
//!
//! LE (BS version 83) adds `bhkNiTriStripsShape`, `bhkPackedNiTriStripsShape`
//! (+ `hkPackedNiTriStripsData`) and `bhkMultiSphereShape`. Only
//! `bhkNiTriStripsShape` occurs in the loose SE meshes the author could reach
//! (7 objects, vanilla leftovers); its vertices are in NIF UNITS, not Havok
//! metres (measured against the visual bounds), and are NOT scaled. The packed
//! strips and multi-sphere shapes follow `nif.xml` (Havok metres, like the SE
//! shapes) with synthetic tests only: no real mesh with them was available, so
//! their frame is unverified.

use std::collections::HashSet;

use glam::{Mat3, Mat4, Quat, Vec3};

use crate::NifFile;
use crate::blockread::{BlockDecodeError, Rd};
use crate::blocks::NifBlock;

/// Havok decode failure.
pub type HavokError = BlockDecodeError;
type Result<T> = std::result::Result<T, HavokError>;

/// Havok metres -> Skyrim units (1 m = 69.99125 u).
pub const HAVOK_TO_UNITS: f32 = 69.99125;

/// A triangle, three positions.
pub type Tri = [[f32; 3]; 3];

/// Most collision triangles decoded per file; the rest are dropped and
/// reported in `unsupported` (a count-bomb guard: a list shape can name one
/// large mesh thousands of times). Real files stay far below it.
pub const MAX_COLLISION_TRIS: usize = 1 << 20;
/// Most convex-hull input vertices accepted per shape (the incremental hull
/// is quadratic).
pub const MAX_HULL_VERTS: usize = 4096;
/// Most shape blocks visited per collision object / per file.
const OBJECT_WALK_BUDGET: usize = 4096;
const FILE_WALK_BUDGET: usize = 50_000;

/// Axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    /// Minimum corner.
    pub min: [f32; 3],
    /// Maximum corner.
    pub max: [f32; 3],
}

impl Aabb {
    /// The empty box (min = +inf, max = -inf); `extend` makes it real.
    pub fn empty() -> Self {
        Aabb {
            min: [f32::INFINITY; 3],
            max: [f32::NEG_INFINITY; 3],
        }
    }

    /// `true` for the empty box.
    pub fn is_empty(&self) -> bool {
        (0..3).any(|a| self.min[a] > self.max[a])
    }

    /// Grow to contain `p`.
    pub fn extend(&mut self, p: [f32; 3]) {
        for (a, &c) in p.iter().enumerate() {
            self.min[a] = self.min[a].min(c);
            self.max[a] = self.max[a].max(c);
        }
    }

    /// Bounds of every corner of `tris`.
    pub fn of_tris(tris: &[Tri]) -> Self {
        let mut b = Aabb::empty();
        for t in tris {
            for p in t {
                b.extend(*p);
            }
        }
        b
    }

    /// Edge lengths (zero for an empty box).
    pub fn extent(&self) -> [f32; 3] {
        if self.is_empty() {
            return [0.0; 3];
        }
        [
            self.max[0] - self.min[0],
            self.max[1] - self.min[1],
            self.max[2] - self.min[2],
        ]
    }

    /// Largest absolute difference between any of the six faces of two boxes.
    pub fn max_face_delta(&self, other: &Aabb) -> f32 {
        let mut d = 0.0f32;
        for a in 0..3 {
            d = d.max((self.min[a] - other.min[a]).abs());
            d = d.max((self.max[a] - other.max[a]).abs());
        }
        d
    }
}

// ------------------------------------------------------------ scene walk

/// `T * R * S` of a NIF local transform; the on-disk Matrix33 is row-major
/// (see occluder-solver `geom::nif_rotation`).
fn nif_local(translation: [f32; 3], rotation: &[f32; 9], scale: f32) -> Mat4 {
    Mat4::from_translation(Vec3::from(translation))
        * Mat4::from_mat3(Mat3::from_cols_array(rotation).transpose())
        * Mat4::from_scale(Vec3::splat(scale))
}

fn local_of(b: &NifBlock) -> Option<Mat4> {
    match b {
        NifBlock::Node(n) => Some(nif_local(n.translation, &n.rotation, n.scale)),
        NifBlock::Shape(s) => Some(nif_local(s.translation, &s.rotation, s.scale)),
        _ => None,
    }
}

/// World transform of every block in NIF-root space (the root's own transform
/// is ignored: it is the placement anchor). Identical to occluder-solver's
/// `Scene::world`, which is checked against this by a test there.
pub fn world_matrices(nif: &NifFile) -> Vec<[f32; 16]> {
    world_mats(nif)
        .into_iter()
        .map(|m| m.to_cols_array())
        .collect()
}

fn world_mats(nif: &NifFile) -> Vec<Mat4> {
    let n = nif.blocks.len();
    let mut parent = vec![-1i32; n];
    for (i, b) in nif.blocks.iter().enumerate() {
        if let NifBlock::Node(node) = b {
            for &c in &node.children {
                if c >= 0 && (c as usize) < n && c as usize != i {
                    parent[c as usize] = i as i32;
                }
            }
        }
    }
    let mut world = vec![Mat4::IDENTITY; n];
    let mut seen = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..n {
        if parent[i] < 0 && matches!(nif.blocks[i], NifBlock::Node(_)) {
            world[i] = Mat4::IDENTITY; // root's own transform ignored
            seen[i] = true;
            stack.push(i);
        }
    }
    while let Some(i) = stack.pop() {
        let NifBlock::Node(node) = &nif.blocks[i] else {
            continue;
        };
        for &c in &node.children {
            if c < 0 || c as usize >= n || seen[c as usize] {
                continue;
            }
            let c = c as usize;
            seen[c] = true;
            let Some(local) = local_of(&nif.blocks[c]) else {
                continue;
            };
            world[c] = world[i] * local;
            if matches!(nif.blocks[c], NifBlock::Node(_)) {
                stack.push(c);
            }
        }
    }
    // Orphans (shapes / nodes nothing reached): own local transform.
    for i in 0..n {
        if !seen[i]
            && let Some(local) = local_of(&nif.blocks[i])
        {
            world[i] = local;
        }
    }
    world
}

fn xform_tri(m: &Mat4, t: &Tri) -> Tri {
    let p = |q: [f32; 3]| m.transform_point3(Vec3::from(q)).to_array();
    [p(t[0]), p(t[1]), p(t[2])]
}

// --------------------------------------------------------- layers / bodies

/// Skyrim `SkyrimLayer` enum name (xEdit `wbSkyrimLayer`), `"?"` past 54.
pub fn layer_name(layer: u8) -> &'static str {
    const NAMES: [&str; 55] = [
        "UNIDENTIFIED",
        "STATIC",
        "ANIMSTATIC",
        "TRANSPARENT",
        "CLUTTER",
        "WEAPON",
        "PROJECTILE",
        "SPELL",
        "BIPED",
        "TREES",
        "PROPS",
        "WATER",
        "TRIGGER",
        "TERRAIN",
        "TRAP",
        "NONCOLLIDABLE",
        "CLOUD_TRAP",
        "GROUND",
        "PORTAL",
        "DEBRIS_SMALL",
        "DEBRIS_LARGE",
        "ACOUSTIC_SPACE",
        "ACTORZONE",
        "PROJECTILEZONE",
        "GASTRAP",
        "SHELLCASING",
        "TRANSPARENT_SMALL",
        "INVISIBLE_WALL",
        "TRANSPARENT_SMALL_ANIM",
        "WARD",
        "CHARCONTROLLER",
        "STAIRHELPER",
        "DEADBIP",
        "BIPED_NO_CC",
        "AVOIDBOX",
        "COLLISIONBOX",
        "CAMERASHPERE",
        "DOORDETECTION",
        "CONEPROJECTILE",
        "CAMERA",
        "ITEMPICKER",
        "LOS",
        "PATHPICK",
        "CUSTOMPICK1",
        "CUSTOMPICK2",
        "SPELLEXPLOSION",
        "DROPPINGPICK",
        "DEADACTORZONE",
        "TRIGGER_FALLINGTRAP",
        "NAVCUT",
        "CRITTER",
        "SPELLTRIGGER",
        "LIVING_AND_DEAD_ACTORS",
        "DETECTION",
        "TRAP_TRIGGER",
    ];
    NAMES.get(layer as usize).copied().unwrap_or("?")
}

/// Layers whose geometry is solid world (spec section 2: Static / AnimStatic).
pub fn is_solid_layer(layer: u8) -> bool {
    layer == 1 || layer == 2
}

/// `hkMotionType` name (nif.xml), `"?"` for an unknown value.
pub fn motion_type_name(v: u8) -> &'static str {
    match v {
        0 => "INVALID",
        1 => "DYNAMIC",
        2 => "SPHERE_INERTIA",
        3 => "SPHERE_STABILIZED",
        4 => "BOX_INERTIA",
        5 => "BOX_STABILIZED",
        6 => "KEYFRAMED",
        7 => "FIXED",
        8 => "THIN_BOX",
        9 => "CHARACTER",
        _ => "?",
    }
}

/// `hkQualityType` name (nif.xml), `"?"` for an unknown value.
pub fn quality_type_name(v: u8) -> &'static str {
    match v {
        0 => "INVALID",
        1 => "FIXED",
        2 => "KEYFRAMED",
        3 => "DEBRIS",
        4 => "MOVING",
        5 => "CRITICAL",
        6 => "BULLET",
        7 => "USER",
        8 => "CHARACTER",
        9 => "KEYFRAMED_REPORT",
        _ => "?",
    }
}

/// The dynamics half of a rigid body: present when the body block is long
/// enough to hold the whole `bhkRigidBodyCInfo2010`.
#[derive(Debug, Clone, PartialEq)]
pub struct RigidBodyDynamics {
    /// Mass in kg (0 = immovable).
    pub mass: f32,
    /// Linear damping.
    pub linear_damping: f32,
    /// Angular damping.
    pub angular_damping: f32,
    /// Friction.
    pub friction: f32,
    /// Restitution.
    pub restitution: f32,
    /// `hkMotionType` (see [`motion_type_name`]).
    pub motion_system: u8,
    /// `hkQualityType` (see [`quality_type_name`]).
    pub quality_type: u8,
    /// Constraint block refs listed on the body.
    pub constraints: Vec<i32>,
    /// `Body Flags` (1 = respond to wind).
    pub body_flags: u16,
    /// Bytes left in the block after the last field; 0 on every real file
    /// (the layout proof).
    pub trailing_bytes: usize,
}

/// A decoded rigid body (`bhkRigidBody` / `bhkRigidBodyT`).
#[derive(Debug, Clone, PartialEq)]
pub struct RigidBody {
    /// Block index.
    pub block: usize,
    /// Block type string, `bhkRigidBody` or `bhkRigidBodyT`.
    pub kind: String,
    /// Shape block ref.
    pub shape: i32,
    /// `HavokFilter` layer (see [`layer_name`]).
    pub layer: u8,
    /// `HavokFilter` flags byte: bits 0-4 biped part, bit 5 MOPP scaled,
    /// bit 6 no collision, bit 7 linked group.
    pub filter_flags: u8,
    /// `HavokFilter` group.
    pub group: u16,
    /// Metres.
    pub translation_m: [f32; 3],
    /// Havok quaternion x, y, z, w.
    pub rotation_xyzw: [f32; 4],
    /// Mass, damping, friction, motion and quality; `None` when the block is
    /// too short to hold them (synthetic fixtures).
    pub dynamics: Option<RigidBodyDynamics>,
}

impl RigidBody {
    /// `true` for the `T` flavour, the only one whose transform is applied.
    pub fn applies_transform(&self) -> bool {
        self.kind == "bhkRigidBodyT"
    }

    /// Whether the stored transform differs from identity (probe's test).
    pub fn is_non_identity(&self) -> bool {
        let t = self.translation_m;
        let tn = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
        tn > 1e-4 || (self.rotation_xyzw[3].abs() - 1.0).abs() > 1e-4
    }

    /// Body frame -> node frame, in units, as 16 column-major floats.
    /// Identity unless `applies_transform`.
    pub fn frame_units_cols(&self) -> [f32; 16] {
        self.frame_units().to_cols_array()
    }

    fn frame_units(&self) -> Mat4 {
        if !self.applies_transform() {
            return Mat4::IDENTITY;
        }
        let q = Quat::from_xyzw(
            self.rotation_xyzw[0],
            self.rotation_xyzw[1],
            self.rotation_xyzw[2],
            self.rotation_xyzw[3],
        );
        let q = if q.length_squared() > 1e-12 && q.is_finite() {
            q.normalize()
        } else {
            Quat::IDENTITY
        };
        Mat4::from_rotation_translation(q, Vec3::from(self.translation_m) * HAVOK_TO_UNITS)
    }
}

/// Decode one `bhkRigidBody[T]` body (SSE / LE layout, `user_version_2 > 34`).
pub fn decode_rigid_body(block: usize, kind: &str, raw: &[u8], uv2: u32) -> Result<RigidBody> {
    let mut r = Rd::new(block, kind, raw);
    if uv2 <= 34 {
        return r.malformed(format!("user_version_2 {uv2} (Oblivion-era) not supported"));
    }
    // bhkWorldObject prefix (28 bytes): shape ref, havok filter, unused,
    // broad-phase type, unused, cinfo property.
    let shape = r.i32()?;
    let layer = r.u8()?;
    let filter_flags = r.u8()?;
    let group = r.u16()?;
    r.skip(4 + 1 + 3 + 12)?;
    // entity info (4) + CInfo2010: unused, filter copy, unused, unknown int,
    // response / delay (20) = 24 bytes.
    r.skip(24)?;
    let t = r.v4()?;
    let q = r.v4()?;
    // Everything below is only needed for reporting; a short block keeps the
    // essentials above and reports `dynamics: None`.
    let dynamics = (|| -> Result<RigidBodyDynamics> {
        // linear + angular velocity (32), inertia tensor (48), centre (16)
        r.skip(32 + 48 + 16)?;
        let mass = r.f32()?;
        let linear_damping = r.f32()?;
        let angular_damping = r.f32()?;
        r.skip(8)?; // time factor, gravity factor
        let friction = r.f32()?;
        r.skip(4)?; // rolling friction multiplier
        let restitution = r.f32()?;
        r.skip(12)?; // max linear / angular velocity, penetration depth
        let motion_system = r.u8()?;
        r.skip(2)?; // deactivator, solver deactivation
        let quality_type = r.u8()?;
        r.skip(4 + 12)?; // auto remove .. force collided, unused
        let n = r.u32()?;
        let mut constraints = Vec::new();
        for _ in 0..n {
            constraints.push(r.i32()?);
        }
        let body_flags = r.u16()?;
        Ok(RigidBodyDynamics {
            mass,
            linear_damping,
            angular_damping,
            friction,
            restitution,
            motion_system,
            quality_type,
            constraints,
            body_flags,
            trailing_bytes: r.remaining(),
        })
    })()
    .ok();
    Ok(RigidBody {
        block,
        kind: kind.to_string(),
        shape,
        layer,
        filter_flags,
        group,
        translation_m: [t[0], t[1], t[2]],
        rotation_xyzw: q,
        dynamics,
    })
}

// -------------------------------------------------------- compressed mesh

/// One chunk transform of a compressed mesh (translation m, quaternion).
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkTransform {
    /// Translation, metres.
    pub translation: [f32; 3],
    /// Quaternion x, y, z, w.
    pub rotation_xyzw: [f32; 4],
}

/// One compressed-mesh chunk: u16 vertices quantised to 1/1000 m relative to
/// `translation`, strips first then a plain triangle list in `indices`.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// Chunk origin, metres.
    pub translation: [f32; 3],
    /// Index into [`CompressedMeshData::chunk_materials`].
    pub material: u32,
    /// Index of another chunk this one refers to.
    pub reference: u16,
    /// Index into [`CompressedMeshData::chunk_transforms`].
    pub transform_index: u16,
    /// Vertices, 1/1000 m relative to `translation`.
    pub verts: Vec<[u16; 3]>,
    /// Strip / list indices.
    pub indices: Vec<u16>,
    /// Strip lengths.
    pub strips: Vec<u16>,
    /// Welding info words.
    pub welding: Vec<u16>,
}

impl Chunk {
    fn strip_index_total(&self) -> usize {
        self.strips.iter().map(|&l| l as usize).sum()
    }

    /// Triangles this chunk declares (strips contribute `len - 2` each).
    pub fn declared_tri_count(&self) -> usize {
        let strip_tris: usize = self
            .strips
            .iter()
            .map(|&l| (l as usize).saturating_sub(2))
            .sum();
        let list = self.indices.len().saturating_sub(self.strip_index_total()) / 3;
        strip_tris + list
    }
}

/// `bhkCompressedMeshShapeData`, decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct CompressedMeshData {
    /// Quantisation error.
    pub error: f32,
    /// AABB minimum, metres.
    pub bounds_min: [f32; 3],
    /// AABB maximum, metres.
    pub bounds_max: [f32; 3],
    /// Chunk transforms.
    pub chunk_transforms: Vec<ChunkTransform>,
    /// Absolute vertices (metres) used by `big_tris`.
    pub big_verts: Vec<[f32; 3]>,
    /// Big triangles (vertex indices into `big_verts`).
    pub big_tris: Vec<[u16; 3]>,
    /// Per big triangle: the stored `Material` word.
    pub big_tri_materials: Vec<u32>,
    /// `Chunk Materials`: `(SkyrimHavokMaterial id, HavokFilter word)`.
    pub chunk_materials: Vec<(u32, u32)>,
    /// The chunks.
    pub chunks: Vec<Chunk>,
    /// Bytes left after the final field. The probe's layout proof is that this
    /// is 0 on every real file.
    pub trailing_bytes: usize,
}

/// Decode a `bhkCompressedMeshShapeData` body.
pub fn decode_compressed_mesh_data(block: usize, raw: &[u8]) -> Result<CompressedMeshData> {
    const TY: &str = "bhkCompressedMeshShapeData";
    let mut r = Rd::new(block, TY, raw);
    // bits-for-index / width / mask-width / mask-index (16), error (4),
    // bounds min + max Vector4 (32), welding type + material type (2).
    r.skip(16)?;
    let error = r.f32()?;
    let bmin = r.v4()?;
    let bmax = r.v4()?;
    r.skip(2)?;
    for _ in 0..3 {
        // materials32 / materials16 / materials8 (4 bytes per entry)
        let n = r.u32()?;
        r.skip_items(n, 4)?;
    }
    let n_chunk_mat = r.u32()?;
    let mut chunk_materials = Vec::new();
    for _ in 0..n_chunk_mat {
        chunk_materials.push((r.u32()?, r.u32()?));
    }
    let _num_named = r.u32()?;
    let n_tf = r.u32()?;
    let mut chunk_transforms = Vec::new();
    for _ in 0..n_tf {
        let t = r.v4()?;
        let q = r.v4()?;
        chunk_transforms.push(ChunkTransform {
            translation: [t[0], t[1], t[2]],
            rotation_xyzw: q,
        });
    }
    let n_big = r.u32()?;
    let mut big_verts = Vec::new();
    for _ in 0..n_big {
        let v = r.v4()?;
        big_verts.push([v[0], v[1], v[2]]);
    }
    let n_big_tris = r.u32()?;
    let mut big_tris = Vec::new();
    let mut big_tri_materials = Vec::new();
    for _ in 0..n_big_tris {
        let a = r.u16()?;
        let b = r.u16()?;
        let c = r.u16()?;
        big_tri_materials.push(r.u32()?);
        r.skip(2)?; // welding u16
        big_tris.push([a, b, c]);
    }
    let n_chunks = r.u32()?;
    let mut chunks = Vec::new();
    for _ in 0..n_chunks {
        let t = r.v4()?;
        let material = r.u32()?;
        let reference = r.u16()?;
        let transform_index = r.u16()?;
        let nv = r.u32()? as usize;
        if !nv.is_multiple_of(3) {
            return r.malformed(format!("chunk vertex u16 count {nv} not a multiple of 3"));
        }
        let mut verts = Vec::new();
        for _ in 0..nv / 3 {
            verts.push([r.u16()?, r.u16()?, r.u16()?]);
        }
        let ni = r.u32()? as usize;
        let mut indices = Vec::new();
        for _ in 0..ni {
            indices.push(r.u16()?);
        }
        let ns = r.u32()? as usize;
        let mut strips = Vec::new();
        for _ in 0..ns {
            strips.push(r.u16()?);
        }
        let nw = r.u32()? as usize;
        let mut welding = Vec::new();
        for _ in 0..nw {
            welding.push(r.u16()?);
        }
        chunks.push(Chunk {
            translation: [t[0], t[1], t[2]],
            material,
            reference,
            transform_index,
            verts,
            indices,
            strips,
            welding,
        });
    }
    let _num_convex_piece_a = r.u32()?;
    Ok(CompressedMeshData {
        error,
        bounds_min: [bmin[0], bmin[1], bmin[2]],
        bounds_max: [bmax[0], bmax[1], bmax[2]],
        chunk_transforms,
        big_verts,
        big_tris,
        big_tri_materials,
        chunk_materials,
        chunks,
        trailing_bytes: r.remaining(),
    })
}

impl CompressedMeshData {
    /// Triangles the block declares: big tris + every chunk's strips and
    /// lists. This is the number the probe counts, degenerate strip triangles
    /// included.
    pub fn declared_tri_count(&self) -> usize {
        self.big_tris.len()
            + self
                .chunks
                .iter()
                .map(Chunk::declared_tri_count)
                .sum::<usize>()
    }

    /// Triangles in shape space, **metres**. Returns `(triangles, skipped)`
    /// where `skipped` counts declared triangles dropped for an out-of-range
    /// vertex index (0 on every real file measured).
    pub fn triangles_metres(&self) -> (Vec<Tri>, usize) {
        let (tris, _, skipped) = self.triangles_metres_materials();
        (tris, skipped)
    }

    /// [`Self::triangles_metres`] plus the Havok material id of each triangle
    /// (same order). A chunk triangle takes `chunk_materials[chunk.material]`;
    /// a big triangle's stored word is an index into the same table when it is
    /// in range, else it is reported as stored.
    pub fn triangles_metres_materials(&self) -> (Vec<Tri>, Vec<u32>, usize) {
        let cap = self.declared_tri_count().min(1 << 16);
        let mut out: Vec<Tri> = Vec::with_capacity(cap);
        let mut mats: Vec<u32> = Vec::with_capacity(cap);
        let mut skipped = 0usize;
        let chunk_mat =
            |idx: u32| -> u32 { self.chunk_materials.get(idx as usize).map_or(idx, |m| m.0) };
        for (k, &[a, b, c]) in self.big_tris.iter().enumerate() {
            match (
                self.big_verts.get(a as usize),
                self.big_verts.get(b as usize),
                self.big_verts.get(c as usize),
            ) {
                (Some(&p), Some(&q), Some(&s)) => {
                    out.push([p, q, s]);
                    mats.push(chunk_mat(
                        self.big_tri_materials.get(k).copied().unwrap_or(0),
                    ));
                }
                _ => skipped += 1,
            }
        }
        for chunk in &self.chunks {
            let material = chunk_mat(chunk.material);
            let tf = self.chunk_transforms.get(chunk.transform_index as usize);
            let tf_mat = tf.map(|t| {
                let q = Quat::from_xyzw(
                    t.rotation_xyzw[0],
                    t.rotation_xyzw[1],
                    t.rotation_xyzw[2],
                    t.rotation_xyzw[3],
                );
                let q = if q.length_squared() > 1e-12 && q.is_finite() {
                    q.normalize()
                } else {
                    Quat::IDENTITY
                };
                Mat4::from_rotation_translation(q, Vec3::from(t.translation))
            });
            let verts: Vec<[f32; 3]> = chunk
                .verts
                .iter()
                .map(|q| {
                    let p = [
                        chunk.translation[0] + q[0] as f32 / 1000.0,
                        chunk.translation[1] + q[1] as f32 / 1000.0,
                        chunk.translation[2] + q[2] as f32 / 1000.0,
                    ];
                    match &tf_mat {
                        Some(m) => m.transform_point3(Vec3::from(p)).to_array(),
                        None => p,
                    }
                })
                .collect();
            // Index triples first (strips unrolled with alternating winding,
            // then the plain list), then resolved against the chunk's vertices.
            let mut idx_tris: Vec<[u16; 3]> = Vec::new();
            let mut base = 0usize;
            for &len in &chunk.strips {
                let len = len as usize;
                for j in 0..len.saturating_sub(2) {
                    let (Some(&i0), Some(&i1), Some(&i2)) = (
                        chunk.indices.get(base + j),
                        chunk.indices.get(base + j + 1),
                        chunk.indices.get(base + j + 2),
                    ) else {
                        skipped += 1;
                        continue;
                    };
                    idx_tris.push(if j % 2 == 0 {
                        [i0, i1, i2]
                    } else {
                        [i1, i0, i2]
                    });
                }
                base += len;
            }
            let list = chunk.indices.get(base..).unwrap_or(&[]);
            idx_tris.extend(list.chunks_exact(3).map(|t| [t[0], t[1], t[2]]));
            for [i0, i1, i2] in idx_tris {
                match (
                    verts.get(i0 as usize),
                    verts.get(i1 as usize),
                    verts.get(i2 as usize),
                ) {
                    (Some(&p), Some(&q), Some(&s)) => {
                        out.push([p, q, s]);
                        mats.push(material);
                    }
                    _ => skipped += 1,
                }
            }
        }
        (out, mats, skipped)
    }
}

/// Triangle count of every `bhkCompressedMeshShapeData` block in the file,
/// reachable from a collision object or not -- exactly the probe's census.
/// Returns `(declared triangles, blocks with trailing bytes, blocks that
/// failed to decode)`.
pub fn compressed_mesh_census(nif: &NifFile) -> (usize, usize, usize) {
    let (mut tris, mut trailing, mut failed) = (0usize, 0usize, 0usize);
    for (i, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Other { block_type, raw } = b else {
            continue;
        };
        if block_type != "bhkCompressedMeshShapeData" {
            continue;
        }
        match decode_compressed_mesh_data(i, raw) {
            Ok(d) => {
                tris += d.declared_tri_count();
                if d.trailing_bytes != 0 {
                    trailing += 1;
                }
            }
            Err(_) => failed += 1,
        }
    }
    (tris, trailing, failed)
}

// ------------------------------------------------------ LE packed strips

/// `hkPackedNiTriStripsData`, decoded (LE, 20.2.0.7: no per-triangle normal).
#[derive(Debug, Clone, PartialEq)]
pub struct PackedStripsData {
    /// Triangle vertex indices.
    pub tris: Vec<[u16; 3]>,
    /// Vertices, Havok metres.
    pub verts: Vec<[f32; 3]>,
    /// Sub shapes: `(HavokFilter word, vertex count, SkyrimHavokMaterial id)`
    /// in vertex order; a triangle belongs to the sub shape holding its first
    /// vertex.
    pub sub_shapes: Vec<(u32, u32, u32)>,
    /// Bytes left after the last field.
    pub trailing_bytes: usize,
}

fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0f32 } else { 1.0 };
    let exp = ((h >> 10) & 0x1F) as i32;
    let frac = (h & 0x3FF) as f32;
    let v = match exp {
        0 => frac / 1024.0 * 2f32.powi(-14),
        31 => {
            if frac == 0.0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    };
    sign * v
}

/// Decode an `hkPackedNiTriStripsData` body.
pub fn decode_packed_strips_data(block: usize, raw: &[u8]) -> Result<PackedStripsData> {
    const TY: &str = "hkPackedNiTriStripsData";
    let mut r = Rd::new(block, TY, raw);
    let nt = r.u32()?;
    let mut tris = Vec::new();
    for _ in 0..nt {
        tris.push([r.u16()?, r.u16()?, r.u16()?]);
        r.skip(2)?; // welding info
    }
    let nv = r.u32()?;
    let compressed = r.u8()? != 0;
    let mut verts = Vec::new();
    for _ in 0..nv {
        if compressed {
            let (x, y, z) = (r.u16()?, r.u16()?, r.u16()?);
            verts.push([half_to_f32(x), half_to_f32(y), half_to_f32(z)]);
        } else {
            verts.push(r.v3()?);
        }
    }
    let ns = r.u16()?;
    let mut sub_shapes = Vec::new();
    for _ in 0..ns {
        sub_shapes.push((r.u32()?, r.u32()?, r.u32()?));
    }
    Ok(PackedStripsData {
        tris,
        verts,
        sub_shapes,
        trailing_bytes: r.remaining(),
    })
}

impl PackedStripsData {
    /// Material id of triangle `t`: the sub shape holding its first vertex
    /// (`None` when there are no sub shapes or the vertex is past them).
    pub fn triangle_material(&self, t: usize) -> Option<u32> {
        let v0 = self.tris.get(t)?[0] as u64;
        let mut start = 0u64;
        for &(_, n, mat) in &self.sub_shapes {
            start += n as u64;
            if v0 < start {
                return Some(mat);
            }
        }
        None
    }
}

// --------------------------------------------------------------- tessellation

/// Coplanar input (a flat convex plate -- real files carry them, e.g. a
/// hanging sign whose 8 vertices differ by 2e-7 m in x): the 2D hull polygon,
/// fan-triangulated, emitted with both windings so the sheet is two-sided.
fn flat_hull_tris(verts: &[[f32; 3]], p: &[Vec3], origin: Vec3, n: Vec3) -> Vec<Tri> {
    let helper = if n.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = n.cross(helper).normalize();
    let v = n.cross(u);
    let mut pts: Vec<(f32, f32, usize)> = p
        .iter()
        .enumerate()
        .map(|(i, q)| ((*q - origin).dot(u), (*q - origin).dot(v), i))
        .collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let cross = |o: &(f32, f32, usize), a: &(f32, f32, usize), b: &(f32, f32, usize)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut hull: Vec<(f32, f32, usize)> = Vec::new();
    for pass in 0..2 {
        let start = hull.len();
        let iter: Box<dyn Iterator<Item = &(f32, f32, usize)>> = if pass == 0 {
            Box::new(pts.iter())
        } else {
            Box::new(pts.iter().rev())
        };
        for q in iter {
            while hull.len() >= start + 2
                && cross(&hull[hull.len() - 2], &hull[hull.len() - 1], q) <= 0.0
            {
                hull.pop();
            }
            hull.push(*q);
        }
        hull.pop();
    }
    if hull.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for k in 1..hull.len() - 1 {
        let t = [verts[hull[0].2], verts[hull[k].2], verts[hull[k + 1].2]];
        out.push(t);
        out.push([t[0], t[2], t[1]]);
    }
    out
}

/// Convex hull of `verts` (metres), outward-wound triangles. The shape's own
/// plane list is NOT used: on real files (measured: Majestic Mountains
/// `rockpilem01tundra.nif`, 38 verts / 58 planes) the stored planes sit up to
/// 0.23 m off the stored vertices, so hull faces cannot be recovered from
/// them; the vertices are what the engine runs GJK on, so they are the truth.
/// Incremental hull; coplanar input (3 non-collinear points included) goes to
/// [`flat_hull_tris`], collinear / coincident points give an empty result
/// (the caller's convex-radius shell, see [`degenerate_hull_shape`]).
fn convex_hull_tris(verts: &[[f32; 3]]) -> Vec<Tri> {
    let p: Vec<Vec3> = verts.iter().map(|&v| Vec3::from(v)).collect();
    if p.is_empty() || p.iter().any(|v| !v.is_finite()) {
        return Vec::new();
    }
    let scale = p
        .iter()
        .fold(0.0f32, |m, v| m.max(v.abs().max_element()))
        .max(1e-3);
    let eps = scale * 1e-5;

    // Initial tetrahedron from extreme points.
    let i0 = (0..p.len())
        .min_by(|&a, &b| p[a].x.total_cmp(&p[b].x))
        .unwrap_or(0);
    let i1 = (0..p.len())
        .max_by(|&a, &b| (p[a] - p[i0]).length().total_cmp(&(p[b] - p[i0]).length()))
        .unwrap_or(0);
    if (p[i1] - p[i0]).length() <= eps {
        return Vec::new();
    }
    let line = (p[i1] - p[i0]).normalize();
    let dist_line = |q: Vec3| (q - p[i0]).cross(line).length();
    let i2 = (0..p.len())
        .max_by(|&a, &b| dist_line(p[a]).total_cmp(&dist_line(p[b])))
        .unwrap_or(0);
    if dist_line(p[i2]) <= eps {
        return Vec::new();
    }
    let n0 = (p[i1] - p[i0]).cross(p[i2] - p[i0]).normalize();
    let dist_plane = |q: Vec3| (q - p[i0]).dot(n0);
    let i3 = (0..p.len())
        .max_by(|&a, &b| dist_plane(p[a]).abs().total_cmp(&dist_plane(p[b]).abs()))
        .unwrap_or(0);
    if dist_plane(p[i3]).abs() <= eps {
        return flat_hull_tris(verts, &p, p[i0], n0);
    }
    let centroid = (p[i0] + p[i1] + p[i2] + p[i3]) / 4.0;
    let mut faces: Vec<[usize; 3]> = Vec::new();
    for f in [[i0, i1, i2], [i0, i1, i3], [i1, i2, i3], [i0, i2, i3]] {
        let n = (p[f[1]] - p[f[0]]).cross(p[f[2]] - p[f[0]]);
        faces.push(if n.dot(centroid - p[f[0]]) > 0.0 {
            [f[0], f[2], f[1]] // flip so the normal points away from the inside
        } else {
            f
        });
    }
    let outward = |f: &[usize; 3], q: Vec3| {
        let n = (p[f[1]] - p[f[0]])
            .cross(p[f[2]] - p[f[0]])
            .normalize_or_zero();
        n.dot(q - p[f[0]])
    };
    for (pi, &q) in p.iter().enumerate() {
        if [i0, i1, i2, i3].contains(&pi) {
            continue;
        }
        let visible: Vec<bool> = faces.iter().map(|f| outward(f, q) > eps).collect();
        if !visible.iter().any(|&v| v) {
            continue;
        }
        let mut directed: HashSet<(usize, usize)> = HashSet::new();
        for (f, _) in faces.iter().zip(&visible).filter(|(_, v)| **v) {
            for k in 0..3 {
                directed.insert((f[k], f[(k + 1) % 3]));
            }
        }
        let mut horizon: Vec<(usize, usize)> = directed
            .iter()
            .filter(|&&(a, b)| !directed.contains(&(b, a)))
            .copied()
            .collect();
        // HashSet iteration order is random per instance: sort so the face
        // (and triangle) order is the same on every run.
        horizon.sort_unstable();
        let mut kept: Vec<[usize; 3]> = faces
            .iter()
            .zip(&visible)
            .filter(|(_, v)| !**v)
            .map(|(f, _)| *f)
            .collect();
        kept.extend(horizon.into_iter().map(|(a, b)| [a, b, pi]));
        faces = kept;
    }
    faces
        .iter()
        .map(|f| [verts[f[0]], verts[f[1]], verts[f[2]]])
        .collect()
}

/// A vertex set [`convex_hull_tris`] rejects (collinear / coincident within its
/// tolerance) as the shape Havok would collide with: the segment between the
/// two extreme points (or the single point) inflated by `radius`. `None` when
/// the set is empty / non-finite or the radius is not a positive finite number.
fn degenerate_hull_shape(verts: &[[f32; 3]], radius: f32) -> Option<(Vec<Tri>, &'static str)> {
    if verts.is_empty()
        || !(radius.is_finite() && radius > 0.0)
        || verts.iter().flatten().any(|c| !c.is_finite())
    {
        return None;
    }
    let p: Vec<Vec3> = verts.iter().map(|&v| Vec3::from(v)).collect();
    let far = |from: Vec3| {
        p.iter()
            .copied()
            .max_by(|a, b| (*a - from).length().total_cmp(&(*b - from).length()))
            .unwrap_or(from)
    };
    let a = far(p[0]);
    let b = far(a);
    let what = if (b - a).length() <= 1e-6 {
        "coincident points"
    } else {
        "collinear points"
    };
    Some((capsule_tris(a, radius, b, radius), what))
}

/// `bhkPlaneShape`: the plane `n . x + c = 0` (Havok's hkpPlaneShape stores
/// `w = -n . centre`; measured on the one vanilla plane, whose constant is
/// exactly `-n . centre`) clipped to its AABB (`center` +-
/// `half`, metres), fan-triangulated and emitted with both windings (a plane
/// has no thickness). Empty when the plane misses the box or the input is
/// degenerate / non-finite.
fn plane_quad_tris(n: [f32; 3], c: f32, half: [f32; 3], center: [f32; 3]) -> Vec<Tri> {
    let n = Vec3::from(n);
    let (half, center) = (Vec3::from(half), Vec3::from(center));
    if !(n.is_finite() && half.is_finite() && center.is_finite() && c.is_finite())
        || n.length_squared() < 1e-12
        || half.min_element() < 0.0
    {
        return Vec::new();
    }
    let len = n.length();
    // n . x + c = 0  <=>  n_hat . x = -c / |n|.
    let (n, c) = (n / len, -c / len);
    // Start from a quad on the plane, around the box centre's projection, large
    // enough to cover the box, then clip it to the six box faces.
    let o = center - n * (n.dot(center) - c);
    let helper = if n.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = n.cross(helper).normalize();
    let v = n.cross(u);
    let big = half.length() * 2.0 + 1e-3;
    let mut poly: Vec<Vec3> = vec![
        o + (-u - v) * big,
        o + (u - v) * big,
        o + (u + v) * big,
        o + (-u + v) * big,
    ];
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            // Keep points with sign * (p - center)[axis] <= half[axis].
            let d = |p: Vec3| sign * (p[axis] - center[axis]) - half[axis];
            let mut out: Vec<Vec3> = Vec::new();
            for i in 0..poly.len() {
                let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                let (da, db) = (d(a), d(b));
                if da <= 0.0 {
                    out.push(a);
                }
                if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
                    out.push(a + (b - a) * (da / (da - db)));
                }
            }
            poly = out;
            if poly.len() < 3 {
                return Vec::new();
            }
        }
    }
    let mut tris = Vec::new();
    for k in 1..poly.len() - 1 {
        let t = [
            poly[0].to_array(),
            poly[k].to_array(),
            poly[k + 1].to_array(),
        ];
        tris.push(t);
        tris.push([t[0], t[2], t[1]]);
    }
    tris
}

/// 12 triangles of a box with half-extents `h` (metres).
fn box_tris(h: [f32; 3]) -> Vec<Tri> {
    let c = |sx: f32, sy: f32, sz: f32| [sx * h[0], sy * h[1], sz * h[2]];
    let v = [
        c(-1.0, -1.0, -1.0),
        c(1.0, -1.0, -1.0),
        c(1.0, 1.0, -1.0),
        c(-1.0, 1.0, -1.0),
        c(-1.0, -1.0, 1.0),
        c(1.0, -1.0, 1.0),
        c(1.0, 1.0, 1.0),
        c(-1.0, 1.0, 1.0),
    ];
    const F: [[usize; 3]; 12] = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [2, 3, 7],
        [2, 7, 6],
        [1, 2, 6],
        [1, 6, 5],
        [3, 0, 4],
        [3, 4, 7],
    ];
    F.iter().map(|f| [v[f[0]], v[f[1]], v[f[2]]]).collect()
}

/// Rings along an axis joined into a closed solid. `rings` is `(centre,
/// radius)` in order; a zero-radius end ring is an apex, otherwise the end is
/// capped with a fan. Vertices sit ON the circles, so the tessellation is
/// inscribed (<= 3.4% radius shy of the true round shape at 12 segments).
fn ring_solid(axis: Vec3, rings: &[(Vec3, f32)]) -> Vec<Tri> {
    const SEGS: usize = 12;
    let axis = if axis.length() > 1e-6 {
        axis.normalize()
    } else {
        Vec3::Z
    };
    let helper = if axis.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = axis.cross(helper).normalize();
    let v = axis.cross(u);
    let pt = |c: Vec3, r: f32, k: usize| {
        let a = k as f32 / SEGS as f32 * std::f32::consts::TAU;
        (c + (u * a.cos() + v * a.sin()) * r).to_array()
    };
    let mut out = Vec::new();
    for w in rings.windows(2) {
        let ((c0, r0), (c1, r1)) = (w[0], w[1]);
        for k in 0..SEGS {
            let (a0, a1) = (pt(c0, r0, k), pt(c0, r0, k + 1));
            let (b0, b1) = (pt(c1, r1, k), pt(c1, r1, k + 1));
            if r0 > 1e-7 {
                out.push([a0, a1, b1]);
            }
            if r1 > 1e-7 {
                out.push([a0, b1, b0]);
            }
        }
    }
    if rings.len() >= 2 {
        for &(c, r) in [rings[0], rings[rings.len() - 1]].iter() {
            if r > 1e-7 {
                for k in 0..SEGS {
                    out.push([c.to_array(), pt(c, r, k + 1), pt(c, r, k)]);
                }
            }
        }
    }
    out
}

/// Capsule between `p1`/`p2` (radii `r1`/`r2`); a sphere is the `p1 == p2` case.
fn capsule_tris(p1: Vec3, r1: f32, p2: Vec3, r2: f32) -> Vec<Tri> {
    const STEPS: usize = 4;
    let d = p2 - p1;
    let axis = if d.length() > 1e-6 {
        d.normalize()
    } else {
        Vec3::Z
    };
    let mut rings: Vec<(Vec3, f32)> = Vec::new();
    rings.push((p1 - axis * r1, 0.0));
    for k in 1..=STEPS {
        let phi = k as f32 / STEPS as f32 * std::f32::consts::FRAC_PI_2;
        rings.push((p1 - axis * (r1 * phi.cos()), r1 * phi.sin()));
    }
    if d.length() > 1e-6 {
        for k in (1..=STEPS).rev() {
            let phi = k as f32 / STEPS as f32 * std::f32::consts::FRAC_PI_2;
            rings.push((p2 + axis * (r2 * phi.cos()), r2 * phi.sin()));
        }
    } else {
        // sphere: mirror the lower hemisphere's upper rings around the equator
        for k in (1..STEPS).rev() {
            let phi = k as f32 / STEPS as f32 * std::f32::consts::FRAC_PI_2;
            rings.push((p1 + axis * (r1 * phi.cos()), r1 * phi.sin()));
        }
    }
    rings.push((
        if d.length() > 1e-6 {
            p2 + axis * r2
        } else {
            p1 + axis * r1
        },
        0.0,
    ));
    ring_solid(axis, &rings)
}

// ------------------------------------------------------------- the decode

/// One node of a collision object's shape tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeNode {
    /// Block index of the shape.
    pub block: usize,
    /// Block type string.
    pub kind: String,
    /// `false` for a shape type this module cannot turn into triangles (its
    /// type name is still reported).
    pub decoded: bool,
    /// The shape's own `SkyrimHavokMaterial` id where it has one (convex
    /// shapes, strips, list, transform shapes); `None` for mesh shapes whose
    /// materials are per triangle, and for wrappers without one.
    pub material: Option<u32>,
    /// Triangles this shape emitted itself (0 for pure wrappers).
    pub tri_count: usize,
    /// Why it was not decoded, or another note.
    pub note: Option<String>,
    /// Child shapes.
    pub children: Vec<ShapeNode>,
}

/// One collision object with everything hanging off it decoded.
#[derive(Debug, Clone)]
pub struct CollisionObject {
    /// Block index of the collision-object block.
    pub block: usize,
    /// Block type string.
    pub kind: String,
    /// Block index of the node (or shape) whose `NiAVObject` collision ref
    /// names this object; `None` when nothing points at it.
    pub owner: Option<usize>,
    /// Block index of the node (or shape) the object's own target pointer
    /// names.
    pub target: Option<usize>,
    /// `node '<name>'` / `shape '<name>'` / `?` / `none` for the target.
    pub target_name: String,
    /// Whether [`Self::owner`] and [`Self::target`] agree (`None` when either
    /// is missing). The owner is what places the shape.
    pub owner_matches_target: Option<bool>,
    /// The rigid body.
    pub body: Option<RigidBody>,
    /// Block-type names of every shape visited under the body, in order.
    pub shape_kinds: Vec<String>,
    /// The shape tree below the body (`None` when the body did not decode).
    pub shape_tree: Option<ShapeNode>,
    /// Triangles in NIF-root space, units.
    pub tris: Vec<Tri>,
    /// Havok material id of each triangle (same order as `tris`); `None`
    /// where the shape type stores none.
    pub tri_materials: Vec<Option<u32>>,
    /// Declared triangles dropped for a bad index.
    pub bad_index_tris: usize,
    /// Anything that could not be turned into triangles, one line each.
    pub unsupported: Vec<String>,
}

impl CollisionObject {
    /// `true` when the object's body sits on a solid layer.
    pub fn is_solid(&self) -> bool {
        self.body.as_ref().is_some_and(|b| is_solid_layer(b.layer))
    }
}

/// A `bhk*Constraint` block.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstraintInfo {
    /// Block index.
    pub block: usize,
    /// Block type string.
    pub kind: String,
    /// `Entity A` block ref (a rigid body), when the layout decoded.
    pub entity_a: Option<i32>,
    /// `Entity B` block ref.
    pub entity_b: Option<i32>,
    /// `ConstraintPriority` word.
    pub priority: Option<u32>,
    /// For a `bhkMalleableConstraint` / `bhkBreakableConstraint`: the wrapped
    /// `hkConstraintType`.
    pub wrapped_type: Option<u32>,
    /// `bhkBreakableConstraint`: the breaking threshold (larger = harder to
    /// break). Read after the wrapped constraint's data, whose size follows
    /// from `wrapped_type` (nif.xml); the block must end exactly after it.
    pub threshold: Option<f32>,
    /// `bhkBreakableConstraint`: Remove When Broken.
    pub remove_when_broken: Option<bool>,
    /// `bhkBallSocketConstraintChain`: the chained entities (rigid-body block
    /// refs) in chain order; `entity_a` / `entity_b` / `priority` come from
    /// the chain's trailing `bhkConstraintCInfo`.
    pub chained_entities: Option<Vec<i32>>,
    /// Decode failure, if any.
    pub error: Option<String>,
}

/// A `bhkSimpleShapePhantom` block: a non-physical shape (trigger / overlap
/// volume, e.g. a skeleton's character-controller phantom). Decoded for its
/// fields only; its shape is NOT turned into collision triangles (a phantom is
/// not solid, and `occluder-solver` consumes the triangles).
#[derive(Debug, Clone, PartialEq)]
pub struct PhantomInfo {
    /// Block index.
    pub block: usize,
    /// Block type string.
    pub kind: String,
    /// `Shape` block ref.
    pub shape: Option<i32>,
    /// Havok filter: Skyrim collision layer.
    pub layer: Option<u8>,
    /// Havok filter: flags byte.
    pub filter_flags: Option<u8>,
    /// Havok filter: group.
    pub group: Option<u16>,
    /// `bhkWorldObjectCInfo` Broad Phase Type (2 = phantom).
    pub broad_phase: Option<u8>,
    /// The `Matrix44` Transform, 16 floats in file order. Havok stores it as
    /// four columns: floats 0..3, 4..7, 8..11 are the rotation columns and
    /// 12..14 the translation (Havok units, metres; float 15 is padding, 0 in
    /// vanilla).
    pub transform: Option<[f32; 16]>,
    /// Decode failure, if any.
    pub error: Option<String>,
}

/// All collision in one NIF.
#[derive(Debug, Clone, Default)]
pub struct Collision {
    /// Collision objects in block order.
    pub objects: Vec<CollisionObject>,
    /// Every `bhk*Constraint` block (and `bhkBallSocketConstraintChain`), in
    /// block order.
    pub constraints: Vec<ConstraintInfo>,
    /// Every `bhkSimpleShapePhantom` block, in block order.
    pub phantoms: Vec<PhantomInfo>,
    /// `bhk*` / `hk*` blocks whose type this module does not know, in block
    /// order (reported, never fatal).
    pub unknown_blocks: Vec<(usize, String)>,
}

impl Collision {
    /// Triangles over all objects.
    pub fn tri_count(&self) -> usize {
        self.objects.iter().map(|o| o.tris.len()).sum()
    }

    /// Triangles of the solid-layer objects only.
    pub fn solid_tris(&self) -> impl Iterator<Item = &Tri> {
        self.objects
            .iter()
            .filter(|o| o.is_solid())
            .flat_map(|o| o.tris.iter())
    }

    /// Bounds of the solid-layer triangles (empty box when there are none).
    pub fn solid_aabb(&self) -> Aabb {
        let mut b = Aabb::empty();
        for t in self.solid_tris() {
            for p in t {
                b.extend(*p);
            }
        }
        b
    }

    /// Bounds of every triangle of every object (empty box when none).
    pub fn aabb(&self) -> Aabb {
        let mut b = Aabb::empty();
        for o in &self.objects {
            for t in &o.tris {
                for p in t {
                    b.extend(*p);
                }
            }
        }
        b
    }
}

struct ShapeCtx<'a> {
    nif: &'a NifFile,
    tris: Vec<Tri>,
    mats: Vec<Option<u32>>,
    kinds: Vec<String>,
    bad: usize,
    unsupported: Vec<String>,
    budget: usize,
    tri_budget: usize,
    file_budget: &'a mut usize,
    /// The "cap reached" / "limit hit" lines are reported once per object, not
    /// once per shape.
    cap_reported: bool,
    limit_reported: bool,
}

impl ShapeCtx<'_> {
    /// Metres-space triangles -> root: scale to units, then `xf`. `mats` is
    /// either empty (every triangle gets `material`) or one id per triangle.
    fn emit_metres(
        &mut self,
        xf: &Mat4,
        tris: &[Tri],
        material: Option<u32>,
        mats: &[u32],
    ) -> usize {
        self.emit_scaled(xf, tris, material, mats, HAVOK_TO_UNITS)
    }

    /// [`Self::emit_metres`] with an explicit input-to-units scale (1.0 for
    /// geometry already stored in NIF units).
    fn emit_scaled(
        &mut self,
        xf: &Mat4,
        tris: &[Tri],
        material: Option<u32>,
        mats: &[u32],
        unit_scale: f32,
    ) -> usize {
        let room = self.tri_budget.saturating_sub(self.tris.len());
        let take = tris.len().min(room);
        if take < tris.len() && !self.cap_reported {
            self.cap_reported = true;
            self.unsupported.push(format!(
                "triangle cap {MAX_COLLISION_TRIS} reached: further triangles dropped"
            ));
        }
        let full = *xf * Mat4::from_scale(Vec3::splat(unit_scale));
        self.tris
            .extend(tris[..take].iter().map(|t| xform_tri(&full, t)));
        if mats.is_empty() {
            self.mats.extend(std::iter::repeat_n(material, take));
        } else {
            self.mats
                .extend(mats[..take.min(mats.len())].iter().map(|&m| Some(m)));
            while self.mats.len() < self.tris.len() {
                self.mats.push(None);
            }
        }
        take
    }

    fn walk(&mut self, idx: i32, xf: &Mat4, depth: usize) -> Option<ShapeNode> {
        if idx < 0 {
            return None;
        }
        if depth > 32 || self.budget == 0 || *self.file_budget == 0 {
            if !self.limit_reported {
                self.limit_reported = true;
                self.unsupported
                    .push(format!("shape #{idx}: depth/budget limit hit"));
            }
            return None;
        }
        self.budget -= 1;
        *self.file_budget -= 1;
        let Some(NifBlock::Other { block_type, raw }) = self.nif.block(idx as usize) else {
            self.unsupported
                .push(format!("shape #{idx}: not a raw bhk block"));
            return None;
        };
        let (block, ty) = (idx as usize, block_type.as_str());
        self.kinds.push(ty.to_string());
        let mut node = ShapeNode {
            block,
            kind: ty.to_string(),
            decoded: true,
            material: None,
            tri_count: 0,
            note: None,
            children: Vec::new(),
        };
        if let Err(e) = self.shape(block, ty, raw, xf, depth, &mut node) {
            self.unsupported.push(format!("shape #{idx} {ty}: {e}"));
            node.decoded = false;
            node.note = Some(e.to_string());
        }
        Some(node)
    }

    fn shape(
        &mut self,
        block: usize,
        ty: &str,
        raw: &[u8],
        xf: &Mat4,
        depth: usize,
        node: &mut ShapeNode,
    ) -> Result<()> {
        let mut r = Rd::new(block, ty, raw);
        match ty {
            "bhkMoppBvTreeShape" => {
                let child = r.i32()?;
                r.skip(12)?;
                let s = r.f32()?;
                let s = if s.is_finite() && s != 0.0 { s } else { 1.0 };
                let xf = *xf * Mat4::from_scale(Vec3::splat(s));
                node.children.extend(self.walk(child, &xf, depth + 1));
            }
            "bhkCompressedMeshShape" => {
                let _target = r.i32()?;
                let _user = r.u32()?;
                let _radius = r.f32()?;
                let _unknown = r.f32()?;
                let scale = r.v4()?;
                let _radius_copy = r.f32()?;
                let _scale_copy = r.v4()?;
                let data = r.i32()?;
                let sv = Vec3::new(scale[0], scale[1], scale[2]);
                let sv = if sv.is_finite() && sv.min_element() != 0.0 {
                    sv
                } else {
                    Vec3::ONE
                };
                let Some(NifBlock::Other { block_type, raw }) =
                    (data >= 0).then(|| self.nif.block(data as usize)).flatten()
                else {
                    return r.malformed(format!("data ref #{data} is not a raw block"));
                };
                if block_type != "bhkCompressedMeshShapeData" {
                    return r.malformed(format!("data ref #{data} is {block_type}"));
                }
                self.kinds.push(block_type.clone());
                let d = decode_compressed_mesh_data(data as usize, raw)?;
                let (tris, mats, bad) = d.triangles_metres_materials();
                self.bad += bad;
                let xf = *xf * Mat4::from_scale(sv);
                node.tri_count = self.emit_metres(&xf, &tris, None, &mats);
                node.children.push(ShapeNode {
                    block: data as usize,
                    kind: block_type.clone(),
                    decoded: true,
                    material: None,
                    tri_count: 0,
                    note: None,
                    children: Vec::new(),
                });
            }
            "bhkBoxShape" => {
                let material = r.u32()?;
                node.material = Some(material);
                let _radius = r.f32()?;
                r.skip(8)?;
                let half = r.v3()?;
                node.tri_count = self.emit_metres(xf, &box_tris(half), Some(material), &[]);
            }
            "bhkSphereShape" => {
                let material = r.u32()?;
                node.material = Some(material);
                let radius = r.f32()?;
                let tris = capsule_tris(Vec3::ZERO, radius, Vec3::ZERO, radius);
                node.tri_count = self.emit_metres(xf, &tris, Some(material), &[]);
            }
            "bhkCapsuleShape" => {
                let material = r.u32()?;
                node.material = Some(material);
                let _radius = r.f32()?;
                r.skip(8)?;
                let (p1, r1) = (r.v3()?, r.f32()?);
                let (p2, r2) = (r.v3()?, r.f32()?);
                let tris = capsule_tris(Vec3::from(p1), r1, Vec3::from(p2), r2);
                node.tri_count = self.emit_metres(xf, &tris, Some(material), &[]);
            }
            "bhkCylinderShape" => {
                let material = r.u32()?;
                node.material = Some(material);
                let _radius = r.f32()?;
                r.skip(8)?;
                let a = r.v4()?;
                let b = r.v4()?;
                let radius = r.f32()?;
                let (a, b) = (Vec3::new(a[0], a[1], a[2]), Vec3::new(b[0], b[1], b[2]));
                let tris = ring_solid(b - a, &[(a, radius), (b, radius)]);
                node.tri_count = self.emit_metres(xf, &tris, Some(material), &[]);
            }
            "bhkConvexVerticesShape" => {
                let material = r.u32()?;
                node.material = Some(material);
                let radius = r.f32()?;
                r.skip(24)?;
                let nv = r.u32()?;
                if nv as usize > MAX_HULL_VERTS {
                    return r.malformed(format!(
                        "{nv} hull vertices exceed the {MAX_HULL_VERTS} limit"
                    ));
                }
                let mut verts = Vec::new();
                for _ in 0..nv {
                    let v = r.v4()?;
                    verts.push([v[0], v[1], v[2]]);
                }
                // The stored face planes follow; deliberately unused (see
                // `convex_hull_tris`).
                let mut tris = convex_hull_tris(&verts);
                if tris.is_empty() {
                    // Degenerate input. MEASURED (daedricmace.nif, 1stperson
                    // daedricmace / waraxe): the 8 vertices are a needle, 0.49 m
                    // long and ~2e-6 m thick, below the hull's tolerance. Havok
                    // still collides with it as a segment inflated by the
                    // convex radius, so that is what is emitted; a set with no
                    // usable radius or non-finite points stays empty, with the
                    // reason reported (never silent).
                    match degenerate_hull_shape(&verts, radius) {
                        Some((tt, what)) => {
                            tris = tt;
                            node.note = Some(format!(
                                "degenerate hull ({nv} verts, {what}): emitted as the convex radius shell"
                            ));
                        }
                        None => self.unsupported.push(format!(
                            "#{block} {ty}: {nv} verts gave no hull (degenerate: non-finite, empty or no convex radius)"
                        )),
                    }
                }
                node.tri_count = self.emit_metres(xf, &tris, Some(material), &[]);
            }
            "bhkPlaneShape" => {
                // nif.xml: material, unused 12, normal, constant, AABB half
                // extents (Vector4), AABB centre (Vector4). Reported as the
                // plane clipped to its AABB (a bounded quad, two-sided).
                let material = r.u32()?;
                node.material = Some(material);
                r.skip(12)?;
                let n = r.v3()?;
                let c = r.f32()?;
                let half = r.v4()?;
                let center = r.v4()?;
                let tris = plane_quad_tris(
                    n,
                    c,
                    [half[0], half[1], half[2]],
                    [center[0], center[1], center[2]],
                );
                if tris.is_empty() {
                    self.unsupported.push(format!(
                        "#{block} {ty}: plane does not intersect its AABB (or is degenerate)"
                    ));
                }
                node.tri_count = self.emit_metres(xf, &tris, Some(material), &[]);
            }
            "bhkMultiSphereShape" => {
                let material = r.u32()?;
                node.material = Some(material);
                r.skip(12)?; // shape property
                let n = r.u32()?;
                let mut tris = Vec::new();
                for _ in 0..n {
                    let (c, rad) = (r.v3()?, r.f32()?);
                    let c = Vec3::from(c);
                    tris.extend(capsule_tris(c, rad, c, rad));
                    if tris.len() > MAX_COLLISION_TRIS {
                        return r.malformed("too many spheres");
                    }
                }
                node.tri_count = self.emit_metres(xf, &tris, Some(material), &[]);
            }
            "bhkListShape" => {
                let n = r.u32()?;
                let mut subs = Vec::new();
                for _ in 0..n {
                    subs.push(r.i32()?);
                }
                node.material = r.u32().ok();
                for s in subs {
                    node.children.extend(self.walk(s, xf, depth + 1));
                }
            }
            "bhkConvexTransformShape" | "bhkTransformShape" => {
                let child = r.i32()?;
                let material = r.u32()?;
                node.material = Some(material);
                let _radius = r.f32()?;
                r.skip(8)?;
                let mut m = [0f32; 16];
                for v in m.iter_mut() {
                    *v = r.f32()?;
                }
                // nif.xml Matrix44 is stored column by column (m11 m21 m31 m41
                // m12 ...), translation = m14 m24 m34 = floats 12..15, metres.
                let mut local = Mat4::from_cols_array(&m);
                local.w_axis = (Vec3::new(m[12], m[13], m[14]) * HAVOK_TO_UNITS).extend(1.0);
                node.children
                    .extend(self.walk(child, &(*xf * local), depth + 1));
            }
            "bhkNiTriStripsShape" => {
                // LE: material, radius, unused 20, grow by, scale, strips data
                // refs (NiTriStripsData, already unpacked by the parser),
                // filters.
                let material = r.u32()?;
                node.material = Some(material);
                let _radius = r.f32()?;
                r.skip(20 + 4)?;
                let scale = r.v4()?;
                let sv = Vec3::new(scale[0], scale[1], scale[2]);
                let sv = if sv.is_finite() && sv.min_element() != 0.0 {
                    sv
                } else {
                    Vec3::ONE
                };
                let n = r.u32()?;
                let mut refs = Vec::new();
                for _ in 0..n {
                    refs.push(r.i32()?);
                }
                let xf = *xf * Mat4::from_scale(sv);
                for d in refs {
                    let Some(NifBlock::Shape(s)) =
                        (d >= 0).then(|| self.nif.block(d as usize)).flatten()
                    else {
                        self.unsupported
                            .push(format!("#{block} {ty}: strips ref #{d} is not geometry"));
                        continue;
                    };
                    let mut tris: Vec<Tri> = Vec::new();
                    for t in &s.tris {
                        match (
                            s.verts.get(t[0] as usize),
                            s.verts.get(t[1] as usize),
                            s.verts.get(t[2] as usize),
                        ) {
                            (Some(&a), Some(&b), Some(&c)) => tris.push([a, b, c]),
                            _ => self.bad += 1,
                        }
                    }
                    // MEASURED on the 7 such objects in the loose SE meshes
                    // (spatiocor01, whvalunstrad21, nordiccoffinstatic03,
                    // genpullbar01, ...): the strips data holds vertices in NIF
                    // units, not Havok metres (collision x HAVOK_TO_UNITS was 70x
                    // the visual bounds; as stored it equals them), so no
                    // metres -> units scale is applied here.
                    node.tri_count += self.emit_scaled(&xf, &tris, Some(material), &[], 1.0);
                }
            }
            "bhkPackedNiTriStripsShape" => {
                // LE (20.2.0.7): user data, unused 4, radius, unused 4, scale,
                // radius copy, scale copy, data ref.
                let _user = r.u32()?;
                r.skip(4)?;
                let _radius = r.f32()?;
                r.skip(4)?;
                let scale = r.v4()?;
                let _radius_copy = r.f32()?;
                let _scale_copy = r.v4()?;
                let data = r.i32()?;
                let sv = Vec3::new(scale[0], scale[1], scale[2]);
                let sv = if sv.is_finite() && sv.min_element() != 0.0 {
                    sv
                } else {
                    Vec3::ONE
                };
                let Some(NifBlock::Other { block_type, raw }) =
                    (data >= 0).then(|| self.nif.block(data as usize)).flatten()
                else {
                    return r.malformed(format!("data ref #{data} is not a raw block"));
                };
                if block_type != "hkPackedNiTriStripsData" {
                    return r.malformed(format!("data ref #{data} is {block_type}"));
                }
                self.kinds.push(block_type.clone());
                let d = decode_packed_strips_data(data as usize, raw)?;
                let mut tris: Vec<Tri> = Vec::new();
                let mut mats: Vec<u32> = Vec::new();
                for (k, t) in d.tris.iter().enumerate() {
                    match (
                        d.verts.get(t[0] as usize),
                        d.verts.get(t[1] as usize),
                        d.verts.get(t[2] as usize),
                    ) {
                        (Some(&a), Some(&b), Some(&c)) => {
                            tris.push([a, b, c]);
                            mats.push(d.triangle_material(k).unwrap_or(0));
                        }
                        _ => self.bad += 1,
                    }
                }
                let xf = *xf * Mat4::from_scale(sv);
                node.tri_count = self.emit_metres(&xf, &tris, None, &mats);
                node.children.push(ShapeNode {
                    block: data as usize,
                    kind: block_type.clone(),
                    decoded: true,
                    material: None,
                    tri_count: 0,
                    note: None,
                    children: Vec::new(),
                });
            }
            other => {
                self.unsupported
                    .push(format!("#{block} {other}: shape type not decoded"));
                node.decoded = false;
                node.note = Some("shape type not decoded".into());
            }
        }
        Ok(())
    }
}

const COLLISION_OBJECT_TYPES: [&str; 3] = [
    "bhkCollisionObject",
    "bhkSPCollisionObject",
    "bhkBlendCollisionObject",
];

const CONSTRAINT_TYPES: [&str; 9] = [
    "bhkBallSocketConstraintChain",
    "bhkBreakableConstraint",
    "bhkRagdollConstraint",
    "bhkHingeConstraint",
    "bhkLimitedHingeConstraint",
    "bhkBallAndSocketConstraint",
    "bhkMalleableConstraint",
    "bhkPrismaticConstraint",
    "bhkStiffSpringConstraint",
];

/// Havok block types this module knows (decoded, or recognised and skipped):
/// anything else starting with `bhk` / `hk` lands in
/// [`Collision::unknown_blocks`].
const KNOWN_TYPES: [&str; 29] = [
    "bhkPlaneShape",
    "bhkSimpleShapePhantom",
    // Not collision at all (a time controller): recognised so it is not
    // reported as an unknown Havok block (2,146 in the loose meshes).
    "bhkBlendController",
    "bhkCollisionObject",
    "bhkSPCollisionObject",
    "bhkBlendCollisionObject",
    "bhkRigidBody",
    "bhkRigidBodyT",
    "bhkMoppBvTreeShape",
    "bhkCompressedMeshShape",
    "bhkCompressedMeshShapeData",
    "bhkBoxShape",
    "bhkSphereShape",
    "bhkCapsuleShape",
    "bhkCylinderShape",
    "bhkConvexVerticesShape",
    "bhkMultiSphereShape",
    "bhkListShape",
    "bhkConvexTransformShape",
    "bhkTransformShape",
    "bhkNiTriStripsShape",
    "bhkPackedNiTriStripsShape",
    "hkPackedNiTriStripsData",
    "bhkRagdollConstraint",
    "bhkHingeConstraint",
    "bhkLimitedHingeConstraint",
    "bhkBallAndSocketConstraint",
    "bhkMalleableConstraint",
    "bhkPrismaticConstraint",
];

fn decode_constraint(block: usize, ty: &str, raw: &[u8]) -> ConstraintInfo {
    let mut info = ConstraintInfo {
        block,
        kind: ty.to_string(),
        entity_a: None,
        entity_b: None,
        priority: None,
        wrapped_type: None,
        threshold: None,
        remove_when_broken: None,
        chained_entities: None,
        error: None,
    };
    let mut r = Rd::new(block, ty, raw);
    let res = (|| -> Result<()> {
        if ty == "bhkBallSocketConstraintChain" {
            // nif.xml: inherits bhkSerializable (no leading CInfo). Num Pivots
            // (2 per link), the pivot pairs (bhkBallAndSocketConstraintCInfo,
            // 32 bytes), tau, damping, CFM, max error distance, then
            // bhkConstraintChainCInfo: chained entities + bhkConstraintCInfo.
            let pivots = r.u32()?;
            r.skip_items(pivots / 2, 32)?;
            r.skip(16)?;
            let n = r.u32()?;
            if n as usize > r.remaining() / 4 {
                return r.malformed(format!("{n} chained entities do not fit"));
            }
            info.chained_entities = Some((0..n).map(|_| r.i32()).collect::<Result<_>>()?);
            let _n = r.u32()?;
            info.entity_a = Some(r.i32()?);
            info.entity_b = Some(r.i32()?);
            info.priority = Some(r.u32()?);
            return end_exactly(&r);
        }
        // bhkConstraint's bhkConstraintCInfo: num entities, entity A, entity
        // B, priority (every constraint, the malleable wrapper included).
        let _n = r.u32()?;
        info.entity_a = Some(r.i32()?);
        info.entity_b = Some(r.i32()?);
        info.priority = Some(r.u32()?);
        if ty == "bhkMalleableConstraint" || ty == "bhkBreakableConstraint" {
            // bhkMalleableConstraintCInfo / bhkWrappedConstraintData (the
            // breakable wrapper's first field) start with the wrapped type.
            let wrapped = r.u32()?;
            info.wrapped_type = Some(wrapped);
            if ty == "bhkBreakableConstraint" {
                // ... then the wrapped CInfo and data, Threshold, Remove When
                // Broken. Measured on vanilla (critterbeehive.nif, 77 bytes,
                // stiff spring; trapmace01.nif, 73 bytes, ball and socket).
                r.skip(16)?;
                skip_wrapped_data(&mut r, wrapped, 0)?;
                let threshold = r.f32()?;
                let remove = r.u8()?;
                end_exactly(&r)?;
                info.threshold = Some(threshold);
                info.remove_when_broken = Some(remove != 0);
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        info.error = Some(e.to_string());
    }
    info
}

fn end_exactly(r: &Rd<'_>) -> Result<()> {
    match r.remaining() {
        0 => Ok(()),
        n => r.malformed(format!("{n} trailing bytes after the decoded layout")),
    }
}

/// Skip the type-specific CInfo of a wrapped constraint (nif.xml
/// `bhkWrappedConstraintData` / `bhkMalleableConstraintCInfo`, Skyrim layouts:
/// bsver > 16, version 20.2.0.7). `depth` bounds malleable-in-malleable.
fn skip_wrapped_data(r: &mut Rd<'_>, ty: u32, depth: u32) -> Result<()> {
    // bhkConstraintMotorCInfo: a type byte, then position 25 / velocity 18 /
    // spring damper 17 bytes.
    let motor = |r: &mut Rd<'_>| -> Result<()> {
        match r.u8()? {
            0 => Ok(()),
            1 => r.skip(25),
            2 => r.skip(18),
            3 => r.skip(17),
            m => r.malformed(format!("unknown constraint motor type {m}")),
        }
    };
    match ty {
        0 => r.skip(32),                                  // ball and socket: 2 pivots
        1 => r.skip(128),                                 // hinge: 8 Vector4
        2 | 6 => r.skip(128 + 12).and_then(|_| motor(r)), // limited hinge / prismatic
        7 => r.skip(128 + 24).and_then(|_| motor(r)),     // ragdoll
        8 => r.skip(36),                                  // stiff spring
        13 if depth == 0 => {
            // malleable: type, CInfo, data, strength
            let inner = r.u32()?;
            r.skip(16)?;
            skip_wrapped_data(r, inner, depth + 1)?;
            r.skip(4)
        }
        t => r.malformed(format!("unknown wrapped constraint type {t}")),
    }
}

/// Decode a `bhkSimpleShapePhantom` (nif.xml: bhkWorldObject's Shape ref,
/// HavokFilter, bhkWorldObjectCInfo (20 bytes), then 8 unused bytes and a
/// Matrix44; 100 bytes, measured on the vanilla skeletons).
fn decode_phantom(block: usize, ty: &str, raw: &[u8]) -> PhantomInfo {
    let mut p = PhantomInfo {
        block,
        kind: ty.to_string(),
        shape: None,
        layer: None,
        filter_flags: None,
        group: None,
        broad_phase: None,
        transform: None,
        error: None,
    };
    let mut r = Rd::new(block, ty, raw);
    let res = (|| -> Result<()> {
        p.shape = Some(r.i32()?);
        p.layer = Some(r.u8()?);
        p.filter_flags = Some(r.u8()?);
        p.group = Some(r.u16()?);
        r.skip(4)?; // bhkWorldObjectCInfo: unused
        p.broad_phase = Some(r.u8()?);
        r.skip(3 + 12 + 8)?; // unused, property, unused
        let mut m = [0f32; 16];
        for v in &mut m {
            *v = r.f32()?;
        }
        end_exactly(&r)?;
        p.transform = Some(m);
        Ok(())
    })();
    if let Err(e) = res {
        p.error = Some(e.to_string());
    }
    p
}

/// Which node places a collision object (see [`decode_with`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameNode {
    /// The node whose `NiAVObject` collision ref names the object, falling
    /// back to the object's target pointer when nothing names it. The default
    /// ([`decode`]).
    Owner,
    /// Always the object's own target pointer (what occluder-solver used
    /// before the decode moved here; it differs from [`FrameNode::Owner`] on
    /// ~350 objects of 64,745 loose meshes, e.g. a target left on the scene
    /// root while a child node holds the ref).
    Target,
}

/// Decode every collision object of a NIF into root-space triangles, plus the
/// constraints and any Havok block type this module does not know. Objects
/// are placed by their owner node ([`FrameNode::Owner`]).
pub fn decode(nif: &NifFile) -> Collision {
    decode_with(nif, FrameNode::Owner)
}

/// [`decode`] with an explicit choice of the node that places each object.
pub fn decode_with(nif: &NifFile, frame: FrameNode) -> Collision {
    let n = nif.blocks.len();
    let world = world_mats(nif);
    // owner[i] = first node / shape whose NiAVObject collision ref names block i.
    let mut owner: Vec<Option<usize>> = vec![None; n];
    for (i, l) in nif.object_links.iter().enumerate() {
        if let Some(l) = l
            && let Ok(c) = usize::try_from(l.collision_ref)
            && c < n
            && owner[c].is_none()
        {
            owner[c] = Some(i);
        }
    }
    let mut out = Collision::default();
    let mut tri_room = MAX_COLLISION_TRIS;
    let mut file_budget = FILE_WALK_BUDGET;
    for (i, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Other { block_type, raw } = b else {
            continue;
        };
        let t = block_type.as_str();
        if CONSTRAINT_TYPES.contains(&t) {
            out.constraints.push(decode_constraint(i, t, raw));
        }
        if t == "bhkSimpleShapePhantom" {
            out.phantoms.push(decode_phantom(i, t, raw));
        }
        if (t.starts_with("bhk") || t.starts_with("hk"))
            && !KNOWN_TYPES.contains(&t)
            && !CONSTRAINT_TYPES.contains(&t)
        {
            out.unknown_blocks.push((i, block_type.clone()));
        }
        if !COLLISION_OBJECT_TYPES.contains(&t) {
            continue;
        }
        let mut obj = CollisionObject {
            block: i,
            kind: block_type.clone(),
            owner: owner[i],
            target: None,
            target_name: "none".to_string(),
            owner_matches_target: None,
            body: None,
            shape_kinds: Vec::new(),
            shape_tree: None,
            tris: Vec::new(),
            tri_materials: Vec::new(),
            bad_index_tris: 0,
            unsupported: Vec::new(),
        };
        let mut r = Rd::new(i, block_type, raw);
        let head = (|| -> Result<(i32, i32)> {
            let target = r.i32()?;
            let _flags = r.u16()?;
            let body = r.i32()?;
            Ok((target, body))
        })();
        let (target, body) = match head {
            Ok(h) => h,
            Err(e) => {
                obj.unsupported.push(e.to_string());
                out.objects.push(obj);
                continue;
            }
        };
        if target >= 0 && (target as usize) < n {
            obj.target = Some(target as usize);
            obj.target_name = match &nif.blocks[target as usize] {
                NifBlock::Node(nd) => format!("node '{}'", nd.name),
                NifBlock::Shape(s) => format!("shape '{}'", s.name),
                _ => "?".to_string(),
            };
        }
        if let (Some(o), Some(t)) = (obj.owner, obj.target) {
            obj.owner_matches_target = Some(o == t);
        }
        let placing = match frame {
            FrameNode::Owner => obj.owner.or(obj.target),
            FrameNode::Target => obj.target,
        };
        let node_world = placing.map_or(Mat4::IDENTITY, |t| {
            world.get(t).copied().unwrap_or(Mat4::IDENTITY)
        });
        match (body >= 0).then(|| nif.block(body as usize)).flatten() {
            Some(NifBlock::Other {
                block_type: body_ty,
                raw: body_raw,
            }) if body_ty == "bhkRigidBody" || body_ty == "bhkRigidBodyT" => {
                match decode_rigid_body(body as usize, body_ty, body_raw, nif.user_version_2) {
                    Ok(rb) => {
                        let mut ctx = ShapeCtx {
                            nif,
                            tris: Vec::new(),
                            mats: Vec::new(),
                            kinds: Vec::new(),
                            bad: 0,
                            unsupported: Vec::new(),
                            budget: OBJECT_WALK_BUDGET,
                            tri_budget: tri_room,
                            file_budget: &mut file_budget,
                            cap_reported: false,
                            limit_reported: false,
                        };
                        let xf = node_world * rb.frame_units();
                        obj.shape_tree = ctx.walk(rb.shape, &xf, 0);
                        tri_room = tri_room.saturating_sub(ctx.tris.len());
                        obj.tris = ctx.tris;
                        obj.tri_materials = ctx.mats;
                        obj.shape_kinds = ctx.kinds;
                        obj.bad_index_tris = ctx.bad;
                        obj.unsupported = ctx.unsupported;
                        obj.body = Some(rb);
                    }
                    Err(e) => obj.unsupported.push(e.to_string()),
                }
            }
            Some(NifBlock::Other { block_type, .. }) => {
                obj.unsupported
                    .push(format!("body #{body} is {block_type}, not a rigid body"));
            }
            _ => obj
                .unsupported
                .push(format!("body #{body} is not a raw block")),
        }
        out.objects.push(obj);
    }
    out
}

impl NifFile {
    /// Decode the file's Havok collision (see the [module](crate::collision)
    /// docs). Never fails: what cannot be decoded is reported per object.
    pub fn collision(&self) -> Collision {
        decode(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(t: &Tri) -> f32 {
        let (a, b, c) = (Vec3::from(t[0]), Vec3::from(t[1]), Vec3::from(t[2]));
        (b - a).cross(c - a).length() * 0.5
    }

    fn cube() -> Vec<[f32; 3]> {
        let mut v = Vec::new();
        for z in [0.0, 2.0] {
            for y in [0.0, 2.0] {
                for x in [0.0, 2.0] {
                    v.push([x, y, z]);
                }
            }
        }
        v
    }

    fn normal(t: &Tri) -> Vec3 {
        (Vec3::from(t[1]) - Vec3::from(t[0])).cross(Vec3::from(t[2]) - Vec3::from(t[0]))
    }

    #[test]
    fn hull_of_cube_is_closed_outward_and_ignores_interior_points() {
        let mut v = cube();
        v.push([1.0, 1.0, 1.0]); // interior
        v.push([0.5, 1.5, 1.0]); // interior
        let h = convex_hull_tris(&v);
        assert_eq!(h.len(), 12);
        assert!((h.iter().map(area).sum::<f32>() - 24.0).abs() < 1e-3);
        for t in &h {
            assert!(
                normal(t).dot(Vec3::from(t[0]) - Vec3::splat(1.0)) > 0.0,
                "inward face {t:?}"
            );
        }
    }

    #[test]
    fn hull_contains_every_input_point_for_a_scattered_cloud() {
        // deterministic pseudo-random cloud
        let mut s = 12345u32;
        let mut rnd = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 8) as f32 / (1u32 << 24) as f32
        };
        let v: Vec<[f32; 3]> = (0..60)
            .map(|_| [rnd() * 4.0, rnd() * 3.0, rnd() * 2.0])
            .collect();
        let h = convex_hull_tris(&v);
        assert!(h.len() >= 4);
        for p in &v {
            for t in &h {
                let n = normal(t).normalize();
                assert!(
                    n.dot(Vec3::from(*p) - Vec3::from(t[0])) < 1e-3,
                    "point {p:?} outside {t:?}"
                );
            }
        }
    }

    #[test]
    fn hull_output_is_deterministic() {
        // The horizon used to be collected from a HashSet, so the face order
        // (and with it the triangle order nif-ffi reports) changed run to run.
        let mut s = 777u32;
        let mut rnd = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 8) as f32 / (1u32 << 24) as f32
        };
        let v: Vec<[f32; 3]> = (0..80)
            .map(|_| [rnd() * 4.0, rnd() * 3.0, rnd() * 2.0])
            .collect();
        let first = convex_hull_tris(&v);
        for _ in 0..40 {
            assert_eq!(
                convex_hull_tris(&v),
                first,
                "hull order differs between runs"
            );
        }
    }

    #[test]
    fn degenerate_inputs_give_no_hull() {
        assert!(convex_hull_tris(&[]).is_empty());
        let square = [
            [0.0; 3],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.5, 0.5, 0.0],
        ];
        let flat = convex_hull_tris(&square);
        assert_eq!(flat.len(), 4, "coplanar square: 2 tris, both windings");
        assert!((flat.iter().map(area).sum::<f32>() - 2.0).abs() < 1e-5);
        let line = [[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [3.0, 0.0, 0.0]];
        assert!(convex_hull_tris(&line).is_empty(), "collinear");
    }

    fn le(v: u32) -> [u8; 4] {
        v.to_le_bytes()
    }
    fn lf(v: f32) -> [u8; 4] {
        v.to_le_bytes()
    }

    /// A full-length `bhkRigidBodyT` body with recognisable dynamics.
    fn full_rigid_body(shape: i32, layer: u8, constraints: &[i32]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend((shape).to_le_bytes());
        b.push(layer);
        b.push(0b0010_0001); // flags: biped part 1 + MOPP scaled
        b.extend(7u16.to_le_bytes()); // group
        b.extend([0u8; 20 + 24]);
        for c in [1.0f32, 2.0, 3.0, 0.0] {
            b.extend(lf(c));
        }
        for c in [0.0f32, 0.0, 0.0, 1.0] {
            b.extend(lf(c));
        }
        b.extend([0u8; 32 + 48 + 16]); // velocities, inertia, centre
        b.extend(lf(12.5)); // mass
        b.extend(lf(0.1)); // linear damping
        b.extend(lf(0.05)); // angular damping
        b.extend([0u8; 8]);
        b.extend(lf(0.5)); // friction
        b.extend([0u8; 4]);
        b.extend(lf(0.4)); // restitution
        b.extend([0u8; 12]);
        b.push(7); // motion system FIXED
        b.extend([1u8, 1]);
        b.push(1); // quality FIXED
        b.extend([0u8; 4 + 12]);
        b.extend(le(constraints.len() as u32));
        for c in constraints {
            b.extend(c.to_le_bytes());
        }
        b.extend(1u16.to_le_bytes()); // body flags
        b
    }

    #[test]
    fn rigid_body_dynamics_decode_and_end_exactly() {
        let raw = full_rigid_body(5, 1, &[8, 9]);
        let rb = decode_rigid_body(3, "bhkRigidBodyT", &raw, 100).unwrap();
        assert_eq!(rb.shape, 5);
        assert_eq!(rb.layer, 1);
        assert_eq!(rb.filter_flags, 0b0010_0001);
        assert_eq!(rb.group, 7);
        assert_eq!(rb.translation_m, [1.0, 2.0, 3.0]);
        let d = rb.dynamics.expect("dynamics");
        assert_eq!(d.mass, 12.5);
        assert_eq!(d.friction, 0.5);
        assert_eq!(d.restitution, 0.4);
        assert_eq!(d.linear_damping, 0.1);
        assert_eq!(d.angular_damping, 0.05);
        assert_eq!(motion_type_name(d.motion_system), "FIXED");
        assert_eq!(quality_type_name(d.quality_type), "FIXED");
        assert_eq!(d.constraints, [8, 9]);
        assert_eq!(d.body_flags, 1);
        assert_eq!(d.trailing_bytes, 0);
        // A short block keeps the essentials and drops the dynamics.
        let rb = decode_rigid_body(3, "bhkRigidBody", &raw[..28 + 24 + 32 + 10], 83).unwrap();
        assert!(rb.dynamics.is_none());
        assert_eq!(rb.rotation_xyzw, [0.0, 0.0, 0.0, 1.0]);
        // LE and Oblivion-era versions.
        assert!(decode_rigid_body(3, "bhkRigidBody", &raw, 34).is_err());
    }

    #[test]
    fn compressed_mesh_materials_resolve_through_the_chunk_table() {
        let d = CompressedMeshData {
            error: 0.001,
            bounds_min: [0.0; 3],
            bounds_max: [1.0; 3],
            chunk_transforms: vec![ChunkTransform {
                translation: [0.0; 3],
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            }],
            big_verts: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            big_tris: vec![[0, 1, 2], [0, 1, 2]],
            big_tri_materials: vec![1, 0xAABB_CCDD],
            chunk_materials: vec![(111, 0), (222, 0)],
            chunks: vec![Chunk {
                translation: [0.0; 3],
                material: 0,
                reference: 0xFFFF,
                transform_index: 0,
                verts: vec![[0, 0, 0], [1000, 0, 0], [0, 1000, 0]],
                indices: vec![0, 1, 2],
                strips: vec![],
                welding: vec![0],
            }],
            trailing_bytes: 0,
        };
        let (tris, mats, bad) = d.triangles_metres_materials();
        assert_eq!(bad, 0);
        assert_eq!(tris.len(), 3);
        // big tri 0 -> chunk_materials[1]; big tri 1 -> out-of-range word as
        // stored; chunk tri -> chunk_materials[0].
        assert_eq!(mats, [222, 0xAABB_CCDD, 111]);
        assert_eq!(d.triangles_metres().0, tris);
    }

    #[test]
    fn packed_strips_data_decodes_and_maps_triangles_to_sub_shapes() {
        let mut raw = Vec::new();
        raw.extend(le(2)); // triangles
        for t in [[0u16, 1, 2], [3, 4, 5]] {
            for i in t {
                raw.extend(i.to_le_bytes());
            }
            raw.extend(0u16.to_le_bytes());
        }
        raw.extend(le(6)); // vertices
        raw.push(0); // not compressed
        for k in 0..6 {
            for c in [k as f32, 0.0, 0.0] {
                raw.extend(lf(c));
            }
        }
        raw.extend(2u16.to_le_bytes());
        for (filter, nv, mat) in [(0u32, 3u32, 100u32), (0, 3, 200)] {
            raw.extend(le(filter));
            raw.extend(le(nv));
            raw.extend(le(mat));
        }
        let d = decode_packed_strips_data(4, &raw).unwrap();
        assert_eq!(d.trailing_bytes, 0);
        assert_eq!(d.verts[5], [5.0, 0.0, 0.0]);
        assert_eq!(d.triangle_material(0), Some(100));
        assert_eq!(d.triangle_material(1), Some(200));
        assert_eq!(d.triangle_material(9), None);
        // Compressed half-float vertices.
        let mut raw2 = Vec::new();
        raw2.extend(le(0));
        raw2.extend(le(1));
        raw2.push(1);
        for h in [0x3C00u16, 0xC000, 0x0000] {
            raw2.extend(h.to_le_bytes()); // 1.0, -2.0, 0.0
        }
        raw2.extend(0u16.to_le_bytes());
        let d2 = decode_packed_strips_data(4, &raw2).unwrap();
        assert_eq!(d2.verts, [[1.0, -2.0, 0.0]]);
        // A count bomb fails on the first missing byte.
        let mut bomb = Vec::new();
        bomb.extend(le(u32::MAX));
        assert!(decode_packed_strips_data(4, &bomb).is_err());
    }

    #[test]
    fn constraint_entities_decode_including_malleable() {
        let mut raw = Vec::new();
        raw.extend(le(2));
        raw.extend(4i32.to_le_bytes());
        raw.extend(6i32.to_le_bytes());
        raw.extend(le(1));
        let c = decode_constraint(10, "bhkRagdollConstraint", &raw);
        assert_eq!(
            (c.entity_a, c.entity_b, c.priority),
            (Some(4), Some(6), Some(1))
        );
        assert!(c.error.is_none());
        // nif.xml: bhkMalleableConstraint inherits bhkConstraint, so its own
        // bhkConstraintCInfo comes FIRST; the wrapped type follows it (then a
        // second copy of the CInfo inside bhkMalleableConstraintCInfo).
        let mut m = raw.clone();
        m.extend(le(7));
        m.extend(&raw);
        let c = decode_constraint(10, "bhkMalleableConstraint", &m);
        assert_eq!(c.wrapped_type, Some(7));
        assert_eq!((c.entity_a, c.entity_b), (Some(4), Some(6)));
        assert_eq!(c.priority, Some(1));
        let c = decode_constraint(10, "bhkHingeConstraint", &raw[..6]);
        assert!(c.error.is_some());
        assert!(CONSTRAINT_TYPES.contains(&"bhkBreakableConstraint"));
        // Truncated wrapper: reported, not silent.
        assert!(
            decode_constraint(10, "bhkBreakableConstraint", &raw)
                .error
                .is_some()
        );
    }

    fn words(w: &[u32], tail: &[u8]) -> Vec<u8> {
        let mut b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        b.extend_from_slice(tail);
        b
    }

    #[test]
    fn breakable_constraint_decodes_threshold_from_real_bytes() {
        // Real bytes (review, Batch E). critterbeehive.nif #9, 77 bytes: CInfo
        // (2, A 8, B 4, prio 1), wrapped type 8 (stiff spring), inner CInfo
        // (2, -1, -1, 1), stiff spring (pivot A, pivot B, length), threshold
        // 20.0, remove-when-broken 0.
        let beehive = words(
            &[
                2,
                8,
                4,
                1,
                8,
                2,
                0xffff_ffff,
                0xffff_ffff,
                1,
                0,
                0xbc35_4139,
                0x3f13_50f7,
                0,
                0x3b97_ea57,
                0xba16_3ba8,
                0xbc18_e180,
                0,
                0x3d7e_16ae,
                0x41a0_0000,
            ],
            &[0],
        );
        assert_eq!(beehive.len(), 77);
        let c = decode_constraint(9, "bhkBreakableConstraint", &beehive);
        assert_eq!(c.error, None);
        assert_eq!(
            (c.entity_a, c.entity_b, c.priority),
            (Some(8), Some(4), Some(1))
        );
        assert_eq!(c.wrapped_type, Some(8));
        assert_eq!(c.threshold, Some(20.0));
        assert_eq!(c.remove_when_broken, Some(false));
        // trapmace01.nif #87, 73 bytes: wrapped type 0 (ball and socket, two
        // pivots), threshold 30.0.
        let mace = words(
            &[
                2,
                0x56,
                0x1e,
                1,
                0,
                2,
                0xffff_ffff,
                0xffff_ffff,
                1,
                0,
                0,
                0,
                0,
                0x3a0a_c29c,
                0xba8c_2498,
                0xbe85_49dd,
                0,
                0x41f0_0000,
            ],
            &[1],
        );
        let c = decode_constraint(87, "bhkBreakableConstraint", &mace);
        assert_eq!(c.error, None);
        assert_eq!((c.wrapped_type, c.threshold), (Some(0), Some(30.0)));
        assert_eq!(c.remove_when_broken, Some(true));
        // A wrong inner size is loud, not a misread threshold: one byte short,
        // one byte long, and an unknown wrapped type.
        for bad in [&mace[..72], &[&mace[..], &[0u8][..]].concat()[..]] {
            assert!(
                decode_constraint(87, "bhkBreakableConstraint", bad)
                    .error
                    .is_some()
            );
        }
        let mut unk = mace.clone();
        unk[16..20].copy_from_slice(&99u32.to_le_bytes());
        let c = decode_constraint(87, "bhkBreakableConstraint", &unk);
        assert!(
            c.error.as_deref().unwrap_or("").contains("99"),
            "{:?}",
            c.error
        );
        assert_eq!(c.threshold, None);
        // Inner sizes for the other wrapped types (nif.xml, bsver > 16): hinge
        // 128; limited hinge 128 + 12 + motor; prismatic 128 + 12 + motor;
        // ragdoll 128 + 24 + motor; malleable nests (type, CInfo, data,
        // strength). Motor: type byte + 0 / 25 / 18 / 17.
        for (ty, body) in [
            (1u32, vec![0u8; 128]),
            (2, [vec![0u8; 140], vec![0]].concat()),
            (6, [vec![0u8; 140], vec![1], vec![0; 25]].concat()),
            (7, [vec![0u8; 152], vec![2], vec![0; 18]].concat()),
            (7, [vec![0u8; 152], vec![3], vec![0; 17]].concat()),
            (
                13,
                [words(&[8, 2, 0, 0, 1], &[]), vec![0; 36], vec![0; 4]].concat(),
            ),
        ] {
            let b = [
                words(&[2, 4, 6, 1, ty, 2, 4, 6, 1], &[]),
                body,
                words(&[0x4120_0000], &[0]),
            ]
            .concat();
            let c = decode_constraint(3, "bhkBreakableConstraint", &b);
            assert_eq!(c.error, None, "wrapped type {ty}");
            assert_eq!(c.threshold, Some(10.0), "wrapped type {ty}");
        }
    }

    #[test]
    fn ball_socket_chain_decodes_its_entities() {
        // nif.xml: num pivots (2 per link), pivot pairs (32 bytes each), tau,
        // damping, CFM, max error, then bhkConstraintChainCInfo: num chained
        // entities, the entities, bhkConstraintCInfo. Layout as in the real
        // trapmace01.nif #31 (24 pivots, 13 entities, 476 bytes).
        let mut b = words(&[4], &[]);
        b.extend(vec![0u8; 64]);
        b.extend(words(
            &[0x3f80_0000, 0x3f19_999a, 0x324c_cccd, 0x3dcc_cccd],
            &[],
        ));
        b.extend(words(&[3, 6, 8, 10, 2, 6, 8, 1], &[]));
        let c = decode_constraint(31, "bhkBallSocketConstraintChain", &b);
        assert_eq!(c.error, None);
        assert_eq!(c.chained_entities, Some(vec![6, 8, 10]));
        assert_eq!(
            (c.entity_a, c.entity_b, c.priority),
            (Some(6), Some(8), Some(1))
        );
        assert!(CONSTRAINT_TYPES.contains(&"bhkBallSocketConstraintChain"));
        assert!(
            decode_constraint(31, "bhkBallSocketConstraintChain", &b[..b.len() - 1])
                .error
                .is_some()
        );
        assert!(
            decode_constraint(
                31,
                "bhkBallSocketConstraintChain",
                &[b.clone(), vec![0]].concat()
            )
            .error
            .is_some()
        );
    }

    #[test]
    fn simple_shape_phantom_decodes_shape_filter_and_transform() {
        // Real bytes: atronachflame skeleton.nif #131 (100 bytes): shape 130,
        // filter (layer 30), world-object CInfo (broad phase 2 = phantom), 8
        // unused, Matrix44 (Havok column order; translation in floats 12..14).
        let raw = words(
            &[
                0x82,
                0x1e,
                0x12c7_6630,
                0x1aea_1602,
                0,
                0,
                0x8000_0000,
                0x1309_1b30,
                0x1309_1b30,
                0x3f80_0000,
                0xb3a2_2160,
                0xa9f3_3222,
                0,
                0x33a2_2160,
                0x3f80_0000,
                0x3473_3222,
                0,
                0x299a_0577,
                0xb473_3222,
                0x3f80_0000,
                0,
                0x3d1e_fef9,
                0x3f0d_51fd,
                0x3f8a_8d71,
                0,
            ],
            &[],
        );
        assert_eq!(raw.len(), 100);
        let p = decode_phantom(131, "bhkSimpleShapePhantom", &raw);
        assert_eq!(p.error, None);
        assert_eq!(p.shape, Some(130));
        assert_eq!(
            (p.layer, p.filter_flags, p.group),
            (Some(30), Some(0), Some(0))
        );
        assert_eq!(p.broad_phase, Some(2));
        let t = p.transform.unwrap();
        assert_eq!(t[0], 1.0);
        assert_eq!(
            [t[12], t[13], t[14]],
            [
                f32::from_bits(0x3d1e_fef9),
                f32::from_bits(0x3f0d_51fd),
                f32::from_bits(0x3f8a_8d71)
            ]
        );
        assert!(
            decode_phantom(131, "bhkSimpleShapePhantom", &raw[..99])
                .error
                .is_some()
        );
        assert!(
            decode_phantom(
                131,
                "bhkSimpleShapePhantom",
                &[raw.clone(), vec![0]].concat()
            )
            .error
            .is_some()
        );
    }

    #[test]
    fn three_point_hull_is_its_triangle_not_a_capsule() {
        // 3 non-collinear points: Havok's hull is the triangle (inflated by the
        // radius). Before the review this fell to "< 4 points: empty" and the
        // degenerate fallback emitted a capsule labelled "collinear points".
        let t = convex_hull_tris(&[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        assert_eq!(t.len(), 2, "one triangle, both windings");
        assert!((t.iter().map(area).sum::<f32>() - 1.0).abs() < 1e-6);
        // Two distinct points are a segment, one point a point: still empty here
        // (the caller's radius shell handles them).
        assert!(convex_hull_tris(&[[0.0; 3], [1.0, 0.0, 0.0]]).is_empty());
        assert!(convex_hull_tris(&[[0.0; 3]]).is_empty());
    }

    #[test]
    fn plane_shape_is_a_quad_clipped_to_its_aabb() {
        // Real values: slaughterfisheggcluster01_1.nif #2 (the one vanilla
        // bhkPlaneShape): normal +Z, constant +0.008418838, half extents
        // (1.675, 1.290, 0.286), centre (0.093, 0.020, -0.008418838). The
        // constant is exactly -n . centre: Havok's plane is n . x + w = 0
        // (hkpPlaneShape builds w = -n . centre), so the plane passes through
        // the AABB centre at z = -0.0084, not z = +0.0084.
        let t = plane_quad_tris(
            [0.0, 0.0, 1.0],
            0.008_418_838,
            [1.675_337_7, 1.290_248_2, 0.285_75],
            [0.093_044_5, 0.020_033_455, -0.008_418_838],
        );
        assert!(!t.is_empty());
        for v in t.iter().flatten() {
            assert!((v[2] + 0.008_418_838).abs() < 1e-6, "plane z {v:?}");
        }
        // z = 0 plane, AABB centre (0,0,0), half extents (2,3,1): a 4 x 6 quad.
        let t = plane_quad_tris([0.0, 0.0, 1.0], 0.0, [2.0, 3.0, 1.0], [0.0; 3]);
        assert_eq!(t.len() % 2, 0, "both windings");
        assert!((t.iter().map(area).sum::<f32>() - 2.0 * 24.0).abs() < 1e-3);
        for v in t.iter().flatten() {
            assert!(v[0].abs() <= 2.0 + 1e-4 && v[1].abs() <= 3.0 + 1e-4 && v[2].abs() < 1e-5);
        }
        // Tilted plane x + z = 0 clipped by the box: stays inside it.
        let t = plane_quad_tris([1.0, 0.0, 1.0], 0.0, [1.0, 1.0, 1.0], [0.0; 3]);
        assert!(!t.is_empty());
        for v in t.iter().flatten() {
            assert!(v.iter().all(|c| c.abs() <= 1.0 + 1e-4), "{v:?}");
            assert!((v[0] + v[2]).abs() < 1e-4);
        }
        // A plane that misses its box, and bad input, give nothing (the caller
        // reports it).
        assert!(plane_quad_tris([0.0, 0.0, 1.0], 10.0, [1.0; 3], [0.0; 3]).is_empty());
        assert!(plane_quad_tris([0.0; 3], 0.0, [1.0; 3], [0.0; 3]).is_empty());
        assert!(plane_quad_tris([f32::NAN, 0.0, 1.0], 0.0, [1.0; 3], [0.0; 3]).is_empty());
    }

    #[test]
    fn box_like_eight_point_hull_gives_triangles() {
        // The real daedricmace.nif shape #4 (metres), near-box with jitter.
        let v = [
            [5.1999975e-2, 5.922085e-1, -3.412438e-4],
            [-8.631652e-4, 5.922085e-1, -5.3204406e-2],
            [5.1999975e-2, 3.4109104e-1, -3.412438e-4],
            [-2.2228207e-3, 5.922085e-1, 5.3881574e-2],
            [-8.631652e-4, 3.4109104e-1, -5.3204406e-2],
            [-2.2228207e-3, 3.4109104e-1, 5.3881574e-2],
            [-5.508596e-2, 5.922085e-1, 1.0184122e-3],
            [-5.508596e-2, 3.4109104e-1, 1.0184122e-3],
        ];
        assert!(convex_hull_tris(&v).len() >= 12);
    }

    #[test]
    fn needle_hull_is_reported_as_a_radius_shell_never_silently_empty() {
        // The real daedricmace.nif shape #5: 0.49 m long, ~2e-6 m thick.
        let v = [
            [-2.897614e-4, 2.7182972e-1, 7.1864796e-4],
            [-2.901179e-4, 2.7182972e-1, 7.1913877e-4],
            [-2.897614e-4, -2.1907783e-1, 7.1864796e-4],
            [-2.9012156e-4, 2.7182972e-1, 7.1815227e-4],
            [-2.901179e-4, -2.1907783e-1, 7.1913877e-4],
            [-2.9012156e-4, -2.1907783e-1, 7.1815227e-4],
            [-2.9163662e-4, 2.7182972e-1, 7.186455e-4],
            [-2.9163662e-4, -2.1907783e-1, 7.186455e-4],
        ];
        assert!(
            convex_hull_tris(&v).is_empty(),
            "the hull itself is degenerate"
        );
        let (tris, what) = degenerate_hull_shape(&v, 0.05).expect("needle with a radius");
        assert!(!tris.is_empty());
        assert_eq!(what, "collinear points");
        // Orientation and length: the swept segment runs along Y between the
        // extreme points (y -0.2191 .. 0.2718), inflated by the radius at both
        // ends and sideways; never wider than the radius around the axis.
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in tris.iter().flatten() {
            for a in 0..3 {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
        }
        assert!((lo[1] - (-0.219_077_83 - 0.05)).abs() < 1e-5, "{lo:?}");
        assert!((hi[1] - (0.271_829_72 + 0.05)).abs() < 1e-5, "{hi:?}");
        for a in [0, 2] {
            assert!(hi[a] - lo[a] <= 0.1 + 1e-5, "axis {a}: {lo:?}..{hi:?}");
            assert!(hi[a] - lo[a] >= 0.07, "axis {a}: {lo:?}..{hi:?}");
        }
        // No usable radius, or junk input: None, so the caller reports it.
        assert!(degenerate_hull_shape(&v, 0.0).is_none());
        assert!(degenerate_hull_shape(&v, f32::NAN).is_none());
        assert!(degenerate_hull_shape(&[], 0.05).is_none());
        assert!(degenerate_hull_shape(&[[f32::NAN, 0.0, 0.0]], 0.05).is_none());
        assert_eq!(
            degenerate_hull_shape(&[[1.0, 1.0, 1.0]; 4], 0.05)
                .unwrap()
                .1,
            "coincident points"
        );
    }

    #[test]
    fn half_floats() {
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0xC000), -2.0);
        assert_eq!(half_to_f32(0), 0.0);
        assert!(half_to_f32(0x7C00).is_infinite());
        assert!(half_to_f32(0x7E00).is_nan());
    }
}
