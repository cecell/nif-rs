//! `nif_inspect` core: bytes in, `serde_json::Value` out. No FFI in here, so it
//! is directly testable and fuzzable. See `README.md` for the JSON schema.

use nif_header::collision::{
    RigidBody, ShapeNode, layer_name, motion_type_name, quality_type_name,
};
use nif_header::extra_data::{
    ExtraDataPayload, FurniturePosition, animation_type_name, bsx_flag_names, entry_point_names,
};
use nif_header::{
    BS_VERSION_SKYRIM_LE, BS_VERSION_SKYRIM_SE, NifBlock, NifError, NifExtras, NifFile,
    NifShapeBlock, NifSkinInstanceBlock, SkinTransform, format_version, is_hidden_flag,
    peek_counts, peek_versions,
};
use serde_json::{Map, Value, json};

/// Section: header facts.
pub const WHAT_HEADER: u32 = 1 << 0;
/// Section: axis-aligned bounds of renderable geometry.
pub const WHAT_BOUNDS: u32 = 1 << 1;
/// Section: texture / material references per shape.
pub const WHAT_TEXTURES: u32 = 1 << 2;
/// Section: every string with its location.
pub const WHAT_STRINGS: u32 = 1 << 3;
/// Section: skin bones and body-part partitions.
pub const WHAT_SKIN: u32 = 1 << 4;
/// Section: extra-data blocks, addon nodes, furniture markers.
pub const WHAT_EXTRA_DATA: u32 = 1 << 5;
/// Section: Havok collision objects, shape trees, bounds, constraints.
pub const WHAT_COLLISION: u32 = 1 << 6;

const IMPLEMENTED: u32 = WHAT_HEADER
    | WHAT_BOUNDS
    | WHAT_TEXTURES
    | WHAT_STRINGS
    | WHAT_SKIN
    | WHAT_EXTRA_DATA
    | WHAT_COLLISION;

/// Largest input accepted (counts are checked against the buffer anyway).
pub const MAX_INPUT_LEN: usize = 1 << 30;
/// Most blocks a NIF may declare (`NIF_ERR_TOO_LARGE` above).
pub const MAX_BLOCKS: u32 = 100_000;
/// Most header strings a NIF may declare (`NIF_ERR_TOO_LARGE` above).
pub const MAX_STRINGS: u32 = 100_000;

/// Return codes (mirrored in `include/nif_api.h`).
pub mod code {
    /// Success.
    pub const OK: i32 = 0;
    /// NULL pointer / zero length / no sections requested.
    pub const INVALID_ARG: i32 = 1;
    /// Damaged or non-NIF input.
    pub const PARSE: i32 = 2;
    /// A NIF, but not Skyrim LE/SE 20.2.0.7.
    pub const UNSUPPORTED_FORMAT: i32 = 3;
    /// An internal panic was caught.
    pub const PANIC: i32 = 4;
    /// Input larger than the library accepts.
    pub const TOO_LARGE: i32 = 5;
    /// `what_flags` has unknown or not-yet-implemented bits.
    pub const UNSUPPORTED_FLAGS: i32 = 6;
    /// `nif_replace_strings` declined to write (overflow, or the result failed
    /// its read-back checks).
    pub const REFUSED: i32 = 7;
    /// `nif_replace_strings`: a replacement has a character Windows-1252 cannot hold.
    pub const NOT_REPRESENTABLE: i32 = 8;
    /// `nif_replace_strings`: `map_json` is not a valid old -> new string map.
    pub const INVALID_MAP: i32 = 9;
    /// `nif_intersect`: `options_json` (or a placement) is invalid.
    pub const INVALID_OPTIONS: i32 = 10;
}

/// An error with its ABI return code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectError {
    /// One of [`code`].
    pub code: i32,
    /// Human-readable message.
    pub message: String,
}

pub(crate) fn err(code: i32, message: impl Into<String>) -> InspectError {
    InspectError {
        code,
        message: message.into(),
    }
}

/// Shortest-repr f32 as a JSON number (round-trips to the identical f32);
/// non-finite becomes `null`.
pub(crate) fn jf(v: f32) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    format!("{v}")
        .parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

pub(crate) fn jvec3(v: [f32; 3]) -> Value {
    Value::Array(v.iter().map(|&c| jf(c)).collect())
}

/// Check the input size BEFORE anything else touches it (the FFI layer calls
/// this before it forms a slice from the caller's pointer).
pub fn check_len(len: usize) -> Result<(), InspectError> {
    if len == 0 {
        return Err(err(code::INVALID_ARG, "empty input"));
    }
    if len > MAX_INPUT_LEN {
        return Err(err(
            code::TOO_LARGE,
            format!("input of {len} bytes exceeds the {MAX_INPUT_LEN} byte limit"),
        ));
    }
    Ok(())
}

/// Inspect a NIF held in memory. `what` is an OR of the `WHAT_*` bits.
pub fn inspect(buf: &[u8], what: u32) -> Result<Value, InspectError> {
    check_len(buf.len())?;
    if what == 0 {
        return Err(err(
            code::INVALID_ARG,
            "no sections requested (what_flags == 0)",
        ));
    }
    if what & !IMPLEMENTED != 0 {
        return Err(err(
            code::UNSUPPORTED_FLAGS,
            format!("unknown what_flags bits {:#x}", what & !IMPLEMENTED),
        ));
    }

    let needs_extras = what & (WHAT_BOUNDS | WHAT_STRINGS | WHAT_SKIN | WHAT_TEXTURES) != 0;
    let (nif, extras) = parse_checked(buf, needs_extras)?;
    inspect_parsed(&nif, &extras, buf, what)
}

/// Version / size checks, then the parse (and the extras scan if asked). Shared
/// by every entry point so they all refuse the same inputs the same way.
pub(crate) fn parse_checked(
    buf: &[u8],
    needs_extras: bool,
) -> Result<(NifFile, NifExtras), InspectError> {
    check_len(buf.len())?;
    let versions = peek_versions(buf).map_err(|e| err(code::PARSE, e.to_string()))?;
    let supported = versions.version == 0x1402_0007
        && versions.user_version == Some(12)
        && matches!(
            versions.user_version_2,
            Some(BS_VERSION_SKYRIM_LE) | Some(BS_VERSION_SKYRIM_SE)
        );
    if !supported {
        return Err(err(
            code::UNSUPPORTED_FORMAT,
            format!(
                "unsupported NIF format: version {:#x} ({}) user_version {:?} bs_version {:?}; \
                 supported: 20.2.0.7, user_version 12, bs_version 83 (Skyrim LE) or 100 (Skyrim SE)",
                versions.version,
                format_version(versions.version),
                versions.user_version,
                versions.user_version_2
            ),
        ));
    }

    // Every count is checked against the bytes left, but an EMPTY block or
    // string still costs a table entry (a NifBlock is a few hundred bytes), so
    // a structurally valid "count bomb" could build a table ~60x the input.
    // Real meshes stay far below these (loose-mesh sweep: max 2,913 blocks).
    if let Some((nb, ns)) = peek_counts(buf)
        && (nb > MAX_BLOCKS || ns > MAX_STRINGS)
    {
        return Err(err(
            code::TOO_LARGE,
            format!(
                "header declares {nb} blocks / {ns} strings; the limit is {MAX_BLOCKS} / {MAX_STRINGS}"
            ),
        ));
    }

    let nif = NifFile::from_bytes(buf, "").map_err(|e| match e {
        NifError::UnsupportedVersion { .. } => err(code::UNSUPPORTED_FORMAT, e.to_string()),
        other => err(code::PARSE, other.to_string()),
    })?;
    let extras = if needs_extras {
        NifFile::scan_extras(buf).map_err(|e| err(code::PARSE, e.to_string()))?
    } else {
        NifExtras::default()
    };
    Ok((nif, extras))
}

fn inspect_parsed(
    nif: &NifFile,
    extras: &NifExtras,
    buf: &[u8],
    what: u32,
) -> Result<Value, InspectError> {
    let mut out = Map::new();
    if what & WHAT_HEADER != 0 {
        out.insert("header".into(), header_section(nif));
    }
    if what & WHAT_BOUNDS != 0 {
        out.insert("bounds".into(), bounds_section(nif, extras));
    }
    if what & WHAT_TEXTURES != 0 {
        out.insert("textures".into(), textures_section(nif, extras, buf));
    }
    if what & WHAT_STRINGS != 0 {
        out.insert("strings".into(), strings_section(nif, extras, buf));
    }
    if what & WHAT_SKIN != 0 {
        out.insert("skin".into(), skin_section(nif, extras));
    }
    if what & WHAT_EXTRA_DATA != 0 {
        out.insert("extra_data".into(), extra_data_section(nif));
    }
    if what & WHAT_COLLISION != 0 {
        out.insert("collision".into(), collision_section(nif));
    }
    Ok(Value::Object(out))
}

fn engine_label(bs: u32) -> &'static str {
    if bs == BS_VERSION_SKYRIM_LE {
        "LE"
    } else {
        "SE"
    }
}

fn type_name(nif: &NifFile, idx: usize) -> String {
    nif.block_type_name(idx).unwrap_or("").to_string()
}

fn header_section(nif: &NifFile) -> Value {
    let types: Vec<Value> = (0..nif.blocks.len())
        .map(|i| Value::String(type_name(nif, i)))
        .collect();
    json!({
        "nif_version": nif.version,
        "nif_version_hex": format!("{:#010x}", nif.version),
        "nif_version_string": format_version(nif.version),
        "user_version": nif.user_version,
        "bs_version": nif.user_version_2,
        "engine": engine_label(nif.user_version_2),
        "root_block_type": nif.block_type_name(0),
        "block_count": nif.blocks.len(),
        "block_types": types,
        "strings": nif.strings,
    })
}

// ---------------------------------------------------------------- transforms

#[derive(Clone, Copy)]
pub(crate) struct Xf {
    /// True row-major rotation: `x' = r[0]*x + r[1]*y + r[2]*z`.
    pub(crate) rot: [f32; 9],
    pub(crate) trans: [f32; 3],
    pub(crate) scale: f32,
}

pub(crate) const IDENT: Xf = Xf {
    rot: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    trans: [0.0; 3],
    scale: 1.0,
};

pub(crate) fn rot_apply(m: &[f32; 9], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[3] * v[0] + m[4] * v[1] + m[5] * v[2],
        m[6] * v[0] + m[7] * v[1] + m[8] * v[2],
    ]
}

fn rot_mul(a: &[f32; 9], b: &[f32; 9]) -> [f32; 9] {
    let mut o = [0f32; 9];
    for r in 0..3 {
        for c in 0..3 {
            o[r * 3 + c] = a[r * 3] * b[c] + a[r * 3 + 1] * b[3 + c] + a[r * 3 + 2] * b[6 + c];
        }
    }
    o
}

impl Xf {
    /// A NIF `NiAVObject` / `SkinTransform` triple. The on-disk Matrix33 is used
    /// as stored, row-major (`x' = m0*x + m1*y + m2*z`): measured on 2,527 real
    /// skinned shapes with rotated bones, this convention makes
    /// `boneWorld * skinToBone` agree across a shape's bones 2,392 times, the
    /// transposed one 4 times (`tests/real_meshes.rs`).
    pub(crate) fn from_parts(rot: [f32; 9], trans: [f32; 3], scale: f32) -> Xf {
        Xf { rot, trans, scale }
    }

    pub(crate) fn from_skin(t: &SkinTransform) -> Xf {
        Xf::from_parts(t.rotation, t.translation, t.scale)
    }

    pub(crate) fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        let r = rot_apply(
            &self.rot,
            [v[0] * self.scale, v[1] * self.scale, v[2] * self.scale],
        );
        [
            r[0] + self.trans[0],
            r[1] + self.trans[1],
            r[2] + self.trans[2],
        ]
    }

    /// `self` (parent) applied after `local`: world = parent * (T * R * S).
    pub(crate) fn compose(&self, local: &Xf) -> Xf {
        let t = rot_apply(
            &self.rot,
            [
                local.trans[0] * self.scale,
                local.trans[1] * self.scale,
                local.trans[2] * self.scale,
            ],
        );
        Xf {
            rot: rot_mul(&self.rot, &local.rot),
            trans: [
                self.trans[0] + t[0],
                self.trans[1] + t[1],
                self.trans[2] + t[2],
            ],
            scale: self.scale * local.scale,
        }
    }
}

pub(crate) fn is_bare_geometry_holder(s: &NifShapeBlock) -> bool {
    matches!(s.block_type.as_str(), "NiTriShapeData" | "NiTriStripsData")
}

const MAX_DEPTH: usize = 512;

/// World transforms of every node / shape reachable from the root, in two
/// variants: root transform excluded (`world`) and included (`world_root`).
pub(crate) struct Walk<'a> {
    pub(crate) nif: &'a NifFile,
    pub(crate) world: Vec<Option<Xf>>,
    pub(crate) world_root: Vec<Option<Xf>>,
    /// Shapes reached, in visit order, with their inherited Hidden state.
    shapes: Vec<(usize, bool)>,
    /// Per block: reached through a non-active child of a switch / LOD node
    /// (see [`active_child`]). Every child is still placed and included.
    pub(crate) inactive: Vec<bool>,
    depth_exceeded: bool,
}

/// The position in `children` of the child a switch / LOD node shows: an
/// `NiSwitchNode`'s `Index`; for an `NiLODNode`, LOD0 = the level with the
/// smallest near extent in its `NiRangeLODData` (falling back to `Index` when
/// the data is absent, not range data, or does not have one level per child).
/// `None` for every other node, or a tail that did not decode.
pub(crate) fn active_child(nif: &NifFile, idx: usize, n_children: usize) -> Option<usize> {
    let t = nif.object_links.get(idx)?.as_ref()?.node_tail?;
    let index = t.switch_index? as usize;
    if t.lod_data_ref.is_some()
        && let Some(Ok(d)) = nif.lod_ranges(idx)
        && d.ranges.len() == n_children
        && let Some((pos, _)) = d
            .ranges
            .iter()
            .enumerate()
            .filter(|(_, r)| r[0].is_finite())
            .min_by(|a, b| a.1[0].total_cmp(&b.1[0]))
    {
        return Some(pos);
    }
    Some(index)
}

impl Walk<'_> {
    #[allow(clippy::too_many_arguments)]
    fn visit(
        &mut self,
        idx: usize,
        parent: Xf,
        parent_root: Xf,
        hidden: bool,
        inactive: bool,
        depth: usize,
    ) {
        if depth > MAX_DEPTH {
            self.depth_exceeded = true;
            return;
        }
        if self.world.get(idx).is_none_or(|w| w.is_some()) {
            return; // out of range, or a cycle / shared child: first visit wins
        }
        match self.nif.block(idx) {
            Some(NifBlock::Node(n)) => {
                let local = Xf::from_parts(n.rotation, n.translation, n.scale);
                let world_root = parent_root.compose(&local);
                // The root's own transform is the placement anchor: excluded.
                let world = if depth == 0 {
                    IDENT
                } else {
                    parent.compose(&local)
                };
                self.world[idx] = Some(world);
                self.world_root[idx] = Some(world_root);
                self.inactive[idx] = inactive;
                let h = hidden || is_hidden_flag(n.flags);
                let active = active_child(self.nif, idx, n.children.len());
                for (pos, &c) in n.children.iter().enumerate() {
                    if let Ok(c) = usize::try_from(c) {
                        let off = active.is_some_and(|a| a != pos);
                        self.visit(c, world, world_root, h, inactive || off, depth + 1);
                    }
                }
            }
            Some(NifBlock::Shape(s)) if !is_bare_geometry_holder(s) => {
                let local = Xf::from_parts(s.rotation, s.translation, s.scale);
                self.world[idx] = Some(parent.compose(&local));
                self.world_root[idx] = Some(parent_root.compose(&local));
                self.inactive[idx] = inactive;
                self.shapes.push((idx, hidden || is_hidden_flag(s.flags)));
            }
            _ => {}
        }
    }
}

pub(crate) fn skin_instance<'a>(
    nif: &'a NifFile,
    s: &NifShapeBlock,
) -> Option<&'a NifSkinInstanceBlock> {
    match nif.block(usize::try_from(s.skin_ref).ok()?) {
        Some(NifBlock::SkinInstance(si)) => Some(si),
        _ => None,
    }
}

/// A physics-articulated rig (books, chains, doors: a `bhk*Constraint` block)
/// has no valid static bind pose; the game settles it by physics and its
/// skin-space vertices already are the rest shape (same rule as render-view).
fn has_physics_constraint(nif: &NifFile) -> bool {
    nif.blocks
        .iter()
        .any(|b| b.block_type().contains("Constraint"))
}

/// Per-bone matrices `boneWorld * skinToBone * overall` (never empty), or the
/// placement reason string when the skin cannot be resolved.
pub(crate) fn skin_matrices(
    nif: &NifFile,
    si: &NifSkinInstanceBlock,
    worlds: &[Option<Xf>],
) -> Result<Vec<Xf>, &'static str> {
    let sd = match usize::try_from(si.skin_data_ref)
        .ok()
        .and_then(|i| nif.block(i))
    {
        Some(NifBlock::SkinData(sd)) => sd,
        _ => return Err("skin_no_skin_data"),
    };
    let overall = Xf::from_skin(&sd.overall_transform);
    let mats: Vec<Xf> = si
        .bone_refs
        .iter()
        .enumerate()
        .map(|(j, &r)| {
            let bone_world = usize::try_from(r)
                .ok()
                .and_then(|u| worlds.get(u).copied().flatten())
                .unwrap_or(IDENT);
            let bind = sd.bone_transforms.get(j).map_or(IDENT, Xf::from_skin);
            bone_world.compose(&bind).compose(&overall)
        })
        .collect();
    if mats.is_empty() {
        return Err("skin_no_bones");
    }
    Ok(mats)
}

/// Bind-pose positions of a skinned shape's vertices, as the engine skins
/// them: `v' = sum_k w_k * boneWorld[i_k] * skinToBone[i_k] * overall * v`
/// (weights normalised). `worlds` decides whether the root transform is in.
pub(crate) fn skinned_points(
    nif: &NifFile,
    s: &NifShapeBlock,
    si: &NifSkinInstanceBlock,
    worlds: &[Option<Xf>],
    physics_rig: bool,
    extras: &NifExtras,
) -> (Vec<[f32; 3]>, &'static str) {
    if physics_rig {
        return (s.verts.clone(), "skin_unposed_physics_rig");
    }
    let mats = match skin_matrices(nif, si, worlds) {
        Ok(m) => m,
        Err(reason) => return (s.verts.clone(), reason),
    };
    let first = mats[0];
    if let (Some(w), Some(ix)) = (&s.bone_weights, &s.bone_indices)
        && w.len() == s.verts.len()
        && ix.len() == s.verts.len()
    {
        let pts = s
            .verts
            .iter()
            .zip(w.iter().zip(ix))
            .map(|(&v, (wk, ik))| {
                let mut acc = [0f32; 3];
                let mut sum = 0f32;
                for k in 0..4 {
                    if wk[k] > 0.0
                        && let Some(m) = mats.get(ik[k] as usize)
                    {
                        let p = m.apply(v);
                        for (a, c) in acc.iter_mut().zip(p) {
                            *a += wk[k] * c;
                        }
                        sum += wk[k];
                    }
                }
                if sum > 0.0 {
                    acc.map(|c| c / sum)
                } else {
                    first.apply(v)
                }
            })
            .collect();
        return (pts, "skin_weighted");
    }
    // LE: the weights live per bone in NiSkinData (`Has Vertex Weights`).
    if let Some(sw) = extras
        .skin_weights
        .iter()
        .find(|w| i32::try_from(w.block).ok() == Some(si.skin_data_ref))
    {
        let n = s.verts.len();
        let mut acc = vec![[0f32; 3]; n];
        let mut sum = vec![0f32; n];
        for (m, list) in mats.iter().zip(&sw.per_bone) {
            for &(vi, w) in list {
                let vi = vi as usize;
                if w > 0.0 && vi < n {
                    let p = m.apply(s.verts[vi]);
                    for (a, c) in acc[vi].iter_mut().zip(p) {
                        *a += w * c;
                    }
                    sum[vi] += w;
                }
            }
        }
        let pts = (0..n)
            .map(|i| {
                if sum[i] > 0.0 {
                    acc[i].map(|c| c / sum[i])
                } else {
                    first.apply(s.verts[i])
                }
            })
            .collect();
        return (pts, "skin_weighted");
    }
    // No vertex weights at all: exact when every bone agrees on the bind map.
    let pts: Vec<[f32; 3]> = s.verts.iter().map(|&v| first.apply(v)).collect();
    let agree = s
        .verts
        .iter()
        .step_by((s.verts.len() / 32).max(1))
        .all(|&v| {
            let a = first.apply(v);
            mats.iter().all(|m| {
                let b = m.apply(v);
                (0..3).all(|k| (a[k] - b[k]).abs() < 0.05)
            })
        });
    let placement = if agree {
        "skin_bones_agree"
    } else {
        "skin_first_bone_bones_disagree"
    };
    (pts, placement)
}

#[derive(Clone, Copy)]
struct Aabb {
    min: [f32; 3],
    max: [f32; 3],
}

impl Aabb {
    fn empty() -> Self {
        Aabb {
            min: [f32::INFINITY; 3],
            max: [f32::NEG_INFINITY; 3],
        }
    }
    fn add(&mut self, p: [f32; 3]) {
        for (i, c) in p.iter().enumerate() {
            self.min[i] = self.min[i].min(*c);
            self.max[i] = self.max[i].max(*c);
        }
    }
    fn merge(&mut self, o: &Aabb) {
        if o.is_valid() {
            self.add(o.min);
            self.add(o.max);
        }
    }
    fn is_valid(&self) -> bool {
        self.min[0] <= self.max[0]
    }
    fn to_json(self) -> Value {
        if self.is_valid() {
            json!({ "min": jvec3(self.min), "max": jvec3(self.max) })
        } else {
            Value::Null
        }
    }
}

/// AABB of `pts`; `None` if any coordinate is non-finite.
fn aabb_of(pts: impl IntoIterator<Item = [f32; 3]>) -> Option<Aabb> {
    let mut bb = Aabb::empty();
    for p in pts {
        if !p.iter().all(|c| c.is_finite()) {
            return None;
        }
        bb.add(p);
    }
    Some(bb)
}

/// The scene root the BOUNDS / COLLISION sections measure from: block 0 if it
/// is a node, else the first node.
fn root_block(nif: &NifFile) -> Option<usize> {
    if matches!(nif.block(0), Some(NifBlock::Node(_))) {
        Some(0)
    } else {
        nif.blocks
            .iter()
            .position(|b| matches!(b, NifBlock::Node(_)))
    }
}

/// The scene walk plus the shapes it placed `(block, hidden, orphan)` and
/// whether the file is a physics-articulated rig. Shared by BOUNDS,
/// `nif_intersect` and `nif_vbo` so they place shapes identically.
pub(crate) fn prepare_walk(nif: &NifFile) -> (Walk<'_>, Vec<(usize, bool, bool)>, bool) {
    let root = root_block(nif);
    let n = nif.blocks.len();
    let mut walk = Walk {
        nif,
        world: vec![None; n],
        world_root: vec![None; n],
        shapes: Vec::new(),
        inactive: vec![false; n],
        depth_exceeded: false,
    };
    if let Some(r) = root {
        walk.visit(r, IDENT, IDENT, false, false, 0);
    }
    // Shapes the walk never reached (under a node type the parser does not
    // expose, or with no root at all): placed by their own transform only.
    let mut placed: Vec<(usize, bool, bool)> =
        walk.shapes.iter().map(|&(i, h)| (i, h, false)).collect();
    for (i, b) in nif.blocks.iter().enumerate() {
        if let NifBlock::Shape(s) = b
            && !is_bare_geometry_holder(s)
            && walk.world[i].is_none()
        {
            placed.push((i, is_hidden_flag(s.flags), true));
        }
    }
    placed.sort_by_key(|p| p.0);
    let physics_rig = has_physics_constraint(nif);
    (walk, placed, physics_rig)
}

/// Block types that derive from NiGeometry / BSTriShape in nif.xml and that
/// nif-header does NOT decode (they arrive as `NifBlock::Other`). Handled types
/// (NiTriShape, NiTriStrips, BSLODTriShape, BSTriShape and its variants,
/// NiParticleSystem, BSStripParticleSystem) are not listed.
pub const UNSUPPORTED_SHAPE_TYPES: &[&str] = &[
    "NiParticles",
    "NiAutoNormalParticles",
    "NiParticleMeshes",
    "NiMeshParticleSystem",
    "NiRotatingParticles",
    "NiClod",
    "NiLines",
    "NiScreenElements",
    "BSSegmentedTriShape",
];

/// Block types that derive from NiNode in nif.xml and that nif-header does NOT
/// decode as nodes (they arrive as `NifBlock::Other`): a shape under one of
/// these is an orphan. None occurs in vanilla Skyrim; reported, never silent.
pub const UNSUPPORTED_NODE_TYPES: &[&str] = &[
    "FxWidget",
    "FxButton",
    "FxRadioButton",
    "NiRoomGroup",
    "NiWall",
    "NiRoom",
    "CsNiNode",
];

/// Block types decoded as nodes (the complement of the above within the nif.xml
/// NiNode family); the corpus test asserts every NiNode descendant is in
/// exactly one list.
pub const HANDLED_NODE_TYPES: &[&str] = &[
    "NiNode",
    "BSFadeNode",
    "NiBillboardNode",
    "BSLeafAnimNode",
    "BSTreeNode",
    "BSMultiBoundNode",
    "BSOrderedNode",
    "BSValueNode",
    "BSBlastNode",
    "BSDamageStage",
    "BSDebrisNode",
    "BSMasterParticleSystem",
    "NiSwitchNode",
    "NiLODNode",
    "NiSortAdjustNode",
    "NiBone",
    "NiCollisionSwitch",
    "AvoidNode",
    "RootCollisionNode",
    "NiBSAnimationNode",
    "NiBSParticleNode",
    "BSRangeNode",
    "BSDistantObjectInstancedNode",
    "JPSJigsawNode",
];

/// Block types the library decodes as shapes (the complement of the above
/// within the nif.xml geometry family); the corpus test asserts that every
/// geometry type seen is in exactly one list.
pub const HANDLED_SHAPE_TYPES: &[&str] = &[
    "NiTriShape",
    "NiTriStrips",
    "BSLODTriShape",
    "BSTriShape",
    "BSDynamicTriShape",
    "BSMeshLODTriShape",
    "BSSubIndexTriShape",
    "NiParticleSystem",
    "BSStripParticleSystem",
];

fn bounds_section(nif: &NifFile, extras: &NifExtras) -> Value {
    let (walk, placed, physics_rig) = prepare_walk(nif);
    let (mut all, mut visible, mut with_root) = (Aabb::empty(), Aabb::empty(), Aabb::empty());
    let mut active_only = Aabb::empty();
    let mut shapes = Vec::new();
    let mut skipped = Vec::new();
    for &(block, hidden, orphan) in &placed {
        let Some(NifBlock::Shape(s)) = nif.block(block) else {
            continue;
        };
        let skip = |reason: &str| json!({ "block": block, "name": s.name, "type": s.block_type, "reason": reason });
        if matches!(
            s.block_type.as_str(),
            "NiParticleSystem" | "BSStripParticleSystem"
        ) {
            skipped.push(skip("particle_system_no_decoded_geometry"));
            continue;
        }
        if s.verts.is_empty() {
            skipped.push(skip("no_vertices"));
            continue;
        }
        let si = skin_instance(nif, s);
        let (bb, bb_root, placement) = match si {
            Some(si) => {
                let (pts, placement) = skinned_points(nif, s, si, &walk.world, physics_rig, extras);
                let (pts_root, _) =
                    skinned_points(nif, s, si, &walk.world_root, physics_rig, extras);
                (aabb_of(pts), aabb_of(pts_root), placement)
            }
            None => {
                let (xf, xf_root, placement) = if orphan {
                    let own = Xf::from_parts(s.rotation, s.translation, s.scale);
                    (own, own, "orphan_own_transform")
                } else {
                    (
                        walk.world[block].unwrap_or(IDENT),
                        walk.world_root[block].unwrap_or(IDENT),
                        "node_chain",
                    )
                };
                (
                    aabb_of(s.verts.iter().map(|&v| xf.apply(v))),
                    aabb_of(s.verts.iter().map(|&v| xf_root.apply(v))),
                    placement,
                )
            }
        };
        let (Some(bb), Some(bb_root)) = (bb, bb_root) else {
            skipped.push(skip("non_finite_vertices"));
            continue;
        };
        all.merge(&bb);
        with_root.merge(&bb_root);
        if !hidden {
            visible.merge(&bb);
        }
        let active_branch = !walk.inactive[block];
        if active_branch {
            active_only.merge(&bb);
        }
        shapes.push(json!({
            "block": block,
            "name": s.name,
            "type": s.block_type,
            "hidden": hidden,
            "active_branch": active_branch,
            "skinned": si.is_some(),
            "placement": placement,
            "vertex_count": s.verts.len(),
            "aabb": bb.to_json(),
        }));
    }
    // Guard: a shape-like block the library does not decode is reported, never
    // silent.
    for (i, b) in nif.blocks.iter().enumerate() {
        if let NifBlock::Other { block_type, .. } = b
            && UNSUPPORTED_SHAPE_TYPES.contains(&block_type.as_str())
        {
            skipped.push(json!({
                "block": i, "name": "", "type": block_type,
                "reason": format!("unsupported shape type {block_type}"),
            }));
        }
    }
    // Same guard for nodes: an undecoded NiNode descendant parents shapes the
    // walk cannot reach.
    for (i, b) in nif.blocks.iter().enumerate() {
        if let NifBlock::Other { block_type, .. } = b
            && UNSUPPORTED_NODE_TYPES.contains(&block_type.as_str())
        {
            skipped.push(json!({
                "block": i, "name": "", "type": block_type,
                "reason": format!("unsupported node type {block_type}"),
            }));
        }
    }
    // A node whose type-specific tail did not decode to exactly its block end:
    // its children are still placed (the NiNode body is read separately), but
    // its switch index / LOD data are unknown, so say so.
    for (i, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Node(n) = b else { continue };
        if let Some(e) = nif
            .object_links
            .get(i)
            .and_then(|l| l.as_ref())
            .and_then(|l| l.node_tail_error.as_deref())
        {
            skipped.push(json!({
                "block": i, "name": n.name, "type": n.block_type,
                "reason": format!("node_tail_not_decoded: {e}"),
            }));
        }
    }
    // Switch / LOD nodes: BOUNDS includes ALL children; the child the node
    // shows (`active_child`: switch Index, or LOD0 for an NiLODNode) and the LOD
    // ranges are reported, and `aabb_active_branch_only` boxes only the shown one.
    let mut switch_nodes = Vec::new();
    for (i, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Node(n) = b else { continue };
        let Some(t) = nif
            .object_links
            .get(i)
            .and_then(|l| l.as_ref())
            .and_then(|l| l.node_tail)
        else {
            continue;
        };
        if t.switch_index.is_some() {
            let (lod_center, lod_ranges, lod_data_type) = match t.lod_data_ref {
                None => (Value::Null, Value::Null, Value::Null),
                Some(r) => {
                    let ty = usize::try_from(r)
                        .ok()
                        .and_then(|r| nif.block_type_name(r))
                        .map_or(Value::Null, |s| json!(s));
                    match nif.lod_ranges(i) {
                        Some(Ok(d)) => (
                            jvec3(d.center),
                            Value::Array(
                                d.ranges
                                    .iter()
                                    .map(|r| json!([jf(r[0]), jf(r[1])]))
                                    .collect(),
                            ),
                            ty,
                        ),
                        Some(Err(e)) => {
                            skipped.push(json!({
                                "block": r, "name": "", "type": "NiRangeLODData",
                                "reason": format!("lod_data_not_decoded: {e}"),
                            }));
                            (Value::Null, Value::Null, ty)
                        }
                        None => (Value::Null, Value::Null, ty),
                    }
                }
            };
            let active = active_child(nif, i, n.children.len());
            switch_nodes.push(json!({
                "block": i,
                "name": n.name,
                "type": n.block_type,
                "children": n.children,
                "active_index": t.switch_index,
                "active_child": active.and_then(|p| n.children.get(p)),
                "switch_flags": t.switch_flags,
                "lod_data_ref": t.lod_data_ref,
                "lod_data_type": lod_data_type,
                "lod_center": lod_center,
                "lod_ranges": lod_ranges,
            }));
        }
    }
    if walk.depth_exceeded {
        skipped.push(json!({ "block": null, "name": "", "type": "", "reason": "scene_graph_depth_exceeded" }));
    }
    json!({
        "switch_nodes": switch_nodes,
        "aabb": all.to_json(),
        "aabb_visible_only": visible.to_json(),
        "aabb_root_transform_applied": with_root.to_json(),
        "aabb_active_branch_only": active_only.to_json(),
        "shapes": shapes,
        "skipped": skipped,
    })
}

// ------------------------------------------------------------------ textures

pub(crate) fn textures_section(nif: &NifFile, extras: &NifExtras, buf: &[u8]) -> Value {
    // The effect shader's greyscale texture has no decoded field; the byte-level
    // walk that `nif_replace_strings` uses locates it.
    let greyscale: Vec<(usize, String)> = nif_header::edit::locate(buf)
        .map(|loc| {
            loc.inline
                .iter()
                .filter(|s| s.field == "greyscale_texture")
                .map(|s| (s.block, s.text.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    for (i, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Shape(s) = b else { continue };
        if is_bare_geometry_holder(s) {
            continue;
        }
        let mut shader_block: Value = Value::Null;
        let mut shader_block_type: Value = Value::Null;
        let mut shader_type: Value = Value::Null;
        let mut shader_name = String::new();
        let mut material_path: Value = Value::Null;
        let mut effect_src: Value = Value::Null;
        let mut effect_grey: Value = Value::Null;
        let mut ts_block: Value = Value::Null;
        let mut slots = Vec::new();
        if let Ok(si) = usize::try_from(s.shader_ref)
            && let Some(NifBlock::Shader(sh)) = nif.block(si)
        {
            shader_block = json!(si);
            shader_block_type = json!(sh.block_type);
            if sh.block_type == "BSLightingShaderProperty" {
                // nif-header decodes the on-disk Skyrim shader type and name.
                shader_type = json!(sh.shader_type);
                shader_name = sh.name.clone();
            } else if let Some(id) = extras.shaders.iter().find(|x| x.block == si) {
                shader_name = id.name.clone();
            }
            let low = shader_name.to_ascii_lowercase();
            if low.ends_with(".bgsm") || low.ends_with(".bgem") {
                material_path = json!(shader_name);
            }
            if let Some(src) = &sh.source_texture {
                effect_src = json!(src);
            }
            // Empty slot -> null, the same convention as effect_source_texture.
            if let Some((_, g)) = greyscale.iter().find(|(b, _)| *b == si)
                && !g.is_empty()
            {
                effect_grey = json!(g);
            }
            if let Ok(ti) = usize::try_from(sh.texture_set_ref)
                && let Some(NifBlock::TextureSet(ts)) = nif.block(ti)
            {
                ts_block = json!(ti);
                for (slot, path) in ts.textures.iter().enumerate() {
                    slots.push(json!({ "slot": slot, "path": path }));
                }
            }
        }
        out.push(json!({
            "shape_block": i,
            "shape_name": s.name,
            "shape_type": s.block_type,
            "shader_block": shader_block,
            "shader_block_type": shader_block_type,
            "shader_type": shader_type,
            "shader_name": shader_name,
            "material_path": material_path,
            "texture_set_block": ts_block,
            "slots": slots,
            "effect_source_texture": effect_src,
            "effect_greyscale_texture": effect_grey,
        }));
    }
    Value::Array(out)
}

// ------------------------------------------------------------------- strings

fn strings_section(nif: &NifFile, extras: &NifExtras, buf: &[u8]) -> Value {
    let header: Vec<Value> = nif
        .strings
        .iter()
        .enumerate()
        .map(|(index, value)| json!({ "index": index, "value": value }))
        .collect();
    let resolve = |idx: i32| -> Option<&String> {
        usize::try_from(idx).ok().and_then(|u| nif.strings.get(u))
    };
    let mut blocks: Vec<(usize, Value)> = Vec::new();
    for n in &extras.names {
        if let Some(v) = resolve(n.string_index) {
            blocks.push((
                n.block,
                json!({ "block": n.block, "block_type": n.block_type, "field": "name",
                        "string_index": n.string_index, "value": v }),
            ));
        }
    }
    for sh in &extras.shaders {
        if let Some(v) = resolve(sh.name_index) {
            blocks.push((
                sh.block,
                json!({ "block": sh.block, "block_type": sh.block_type, "field": "name",
                        "string_index": sh.name_index, "value": v }),
            ));
        }
    }
    for (i, b) in nif.blocks.iter().enumerate() {
        match b {
            NifBlock::TextureSet(ts) => {
                for (slot, path) in ts.textures.iter().enumerate() {
                    blocks.push((
                        i,
                        json!({ "block": i, "block_type": "BSShaderTextureSet",
                                "field": format!("textures[{slot}]"),
                                "string_index": null, "value": path }),
                    ));
                }
            }
            NifBlock::Shader(sh) => {
                if let Some(src) = &sh.source_texture {
                    blocks.push((
                        i,
                        json!({ "block": i, "block_type": sh.block_type, "field": "source_texture",
                                "string_index": null, "value": src }),
                    ));
                }
            }
            _ => {}
        }
    }
    // Strings inside extra data: each block's name, plus string payloads.
    for b in &nif.extra_data().blocks {
        let mut push = |field: &str, index: Option<i32>, value: &str| {
            blocks.push((
                b.block,
                json!({ "block": b.block, "block_type": b.block_type, "field": field,
                        "string_index": index, "value": value }),
            ));
        };
        if b.name_index >= 0
            && let Some(v) = resolve(b.name_index)
        {
            push("name", Some(b.name_index), v);
        }
        match &b.payload {
            ExtraDataPayload::String {
                string_index,
                value,
            } if *string_index >= 0 && resolve(*string_index).is_some() => {
                push("string_data", Some(*string_index), value);
            }
            ExtraDataPayload::BehaviorGraph {
                file_index, file, ..
            } if *file_index >= 0 && resolve(*file_index).is_some() => {
                push("behavior_graph_file", Some(*file_index), file);
            }
            ExtraDataPayload::Strings { values } => {
                for (k, v) in values.iter().enumerate() {
                    push(&format!("strings[{k}]"), None, v);
                }
            }
            ExtraDataPayload::TextKeys { keys } => {
                for (k, key) in keys.iter().enumerate() {
                    if key.string_index >= 0 && resolve(key.string_index).is_some() {
                        push(
                            &format!("text_keys[{k}]"),
                            Some(key.string_index),
                            &key.value,
                        );
                    }
                }
            }
            ExtraDataPayload::BoneLod { bones } => {
                for (k, b) in bones.iter().enumerate() {
                    if b.name_index >= 0 && resolve(b.name_index).is_some() {
                        push(&format!("bone_lod[{k}].name"), Some(b.name_index), &b.name);
                    }
                }
            }
            _ => {}
        }
    }
    // Inline strings the byte-level walk locates that no decoder reports (the
    // effect shader's greyscale texture, a sky shader's texture, the object
    // names of an NiDefaultAVObjectPalette, ...). Every string
    // `nif_replace_strings` can rewrite is listed here.
    if let Ok(loc) = nif_header::edit::locate(buf) {
        let have: std::collections::HashSet<(usize, String)> = blocks
            .iter()
            .map(|(i, v)| (*i, v["field"].as_str().unwrap_or("").to_string()))
            .collect();
        for s in &loc.inline {
            if !have.contains(&(s.block, s.field.clone())) {
                blocks.push((
                    s.block,
                    json!({ "block": s.block, "block_type": s.block_type, "field": s.field,
                            "string_index": null, "value": s.text }),
                ));
            }
        }
    }
    blocks.sort_by_key(|(i, _)| *i); // stable: keeps field order within a block
    json!({
        "header": header,
        "blocks": blocks.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
    })
}

// ---------------------------------------------------------------------- skin

fn skin_section(nif: &NifFile, extras: &NifExtras) -> Value {
    let mut out = Vec::new();
    for (i, b) in nif.blocks.iter().enumerate() {
        let NifBlock::Shape(s) = b else { continue };
        if is_bare_geometry_holder(s) {
            continue;
        }
        let Some(si) = skin_instance(nif, s) else {
            continue;
        };
        let bones: Vec<Value> = si
            .bone_refs
            .iter()
            .map(|&r| {
                let name = usize::try_from(r).ok().and_then(|u| match nif.block(u) {
                    Some(NifBlock::Node(n)) => Some(n.name.clone()),
                    _ => None,
                });
                json!({ "block": r, "name": name })
            })
            .collect();
        let sk = s.skin_ref as usize; // >= 0: skin_instance() resolved it
        let partitions = extras.dismember.iter().find(|d| d.block == sk).map(|d| {
            d.parts
                .iter()
                .map(|p| json!({ "part_flag": p.part_flag, "body_part": p.body_part }))
                .collect::<Vec<_>>()
        });
        out.push(json!({
            "shape_block": i,
            "shape_name": s.name,
            "skin_instance_block": sk,
            "skin_instance_type": si.block_type,
            "skeleton_root_block": si.skeleton_root_ref,
            "bones": bones,
            "partitions": partitions,
        }));
    }
    Value::Array(out)
}

// ---------------------------------------------------------------- extra data

fn payload_json(p: &ExtraDataPayload) -> Value {
    match p {
        ExtraDataPayload::BsxFlags { flags } => json!({
            "kind": "bsx_flags", "flags": flags, "flag_names": bsx_flag_names(*flags),
        }),
        ExtraDataPayload::Integer { value } => json!({ "kind": "integer", "value": value }),
        ExtraDataPayload::Boolean { value } => json!({ "kind": "boolean", "value": value }),
        ExtraDataPayload::Float { value } => json!({ "kind": "float", "value": jf(*value) }),
        ExtraDataPayload::String {
            string_index,
            value,
        } => json!({ "kind": "string", "string_index": string_index, "value": value }),
        ExtraDataPayload::Strings { values } => json!({ "kind": "strings", "values": values }),
        ExtraDataPayload::InvMarker { rotation, zoom } => json!({
            "kind": "inv_marker", "rotation": rotation, "zoom": jf(*zoom),
        }),
        ExtraDataPayload::Bound {
            center,
            half_extents,
        } => json!({
            "kind": "bound", "center": jvec3(*center), "half_extents": jvec3(*half_extents),
        }),
        ExtraDataPayload::FurnitureMarker { positions } => json!({
            "kind": "furniture_marker",
            "positions": positions.iter().map(furniture_position_json).collect::<Vec<_>>(),
        }),
        ExtraDataPayload::BehaviorGraph {
            file_index,
            file,
            controls_base_skeleton,
        } => json!({
            "kind": "behavior_graph", "file": file, "file_index": file_index,
            "controls_base_skeleton": controls_base_skeleton,
        }),
        ExtraDataPayload::TextKeys { keys } => json!({
            "kind": "text_keys",
            "keys": keys.iter().map(|k| json!({
                "time": jf(k.time),
                "string_index": if k.string_index >= 0 { json!(k.string_index) } else { Value::Null },
                "value": k.value,
            })).collect::<Vec<_>>(),
        }),
        ExtraDataPayload::BoneLod { bones } => json!({
            "kind": "bone_lod",
            "bones": bones.iter().map(|b| json!({
                "distance": b.distance,
                "name_index": if b.name_index >= 0 { json!(b.name_index) } else { Value::Null },
                "name": b.name,
            })).collect::<Vec<_>>(),
        }),
        ExtraDataPayload::DecalPlacement {
            value,
            vector_counts,
        } => json!({
            "kind": "decal_placement", "value": jf(*value), "vector_counts": vector_counts,
        }),
        ExtraDataPayload::Binary { data_len } => json!({ "kind": "binary", "data_len": data_len }),
        ExtraDataPayload::LargeRef { large_ref } => {
            json!({ "kind": "large_ref", "large_ref": large_ref })
        }
        ExtraDataPayload::Cloth { byte_len } => json!({ "kind": "cloth", "byte_len": byte_len }),
        ExtraDataPayload::Unknown { byte_len } => {
            json!({ "kind": "unknown", "byte_len": byte_len })
        }
    }
}

fn furniture_position_json(p: &FurniturePosition) -> Value {
    json!({
        "position": jvec3(p.offset),
        "heading": jf(p.heading),
        "animation_type": p.animation_type,
        "animation_type_name": animation_type_name(p.animation_type),
        "entry_points": p.entry_points,
        "entry_point_names": entry_point_names(p.entry_points),
    })
}

fn extra_data_section(nif: &NifFile) -> Value {
    let info = nif.extra_data();
    let blocks: Vec<Value> = info
        .blocks
        .iter()
        .map(|b| {
            json!({
                "block": b.block,
                "type": b.block_type,
                "name": b.name,
                "name_index": if b.name_index >= 0 { json!(b.name_index) } else { Value::Null },
                "owners": b.owners,
                "payload": payload_json(&b.payload),
                "error": b.error,
            })
        })
        .collect();
    // Which object owns which extra data, from the object's side.
    let objects: Vec<Value> = nif
        .object_links
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let l = l.as_ref()?;
            if l.extra_data_refs.is_empty() {
                return None;
            }
            let name = match nif.block(i) {
                Some(NifBlock::Node(n)) => n.name.clone(),
                Some(NifBlock::Shape(s)) => s.name.clone(),
                _ => String::new(),
            };
            Some(json!({
                "block": i,
                "name": name,
                "type": type_name(nif, i),
                "extra_data_refs": l.extra_data_refs,
            }))
        })
        .collect();
    let addon: Vec<Value> = info
        .addon_nodes
        .iter()
        .map(|a| {
            json!({ "block": a.block, "name": a.name, "type": a.block_type,
                    "value": a.value, "flags": a.flags })
        })
        .collect();
    let furniture: Vec<Value> = info
        .furniture_markers
        .iter()
        .map(|m| {
            let mut v = furniture_position_json(&m.position);
            if let Value::Object(o) = &mut v {
                o.insert("block".into(), json!(m.block));
                o.insert("index".into(), json!(m.index));
            }
            v
        })
        .collect();
    json!({
        "blocks": blocks,
        "objects": objects,
        "addon_nodes": addon,
        "furniture_markers": furniture,
    })
}

// ----------------------------------------------------------------- collision

/// AABB of the finite points only (collision geometry of a damaged file may
/// carry NaN; it is dropped rather than poisoning the box).
fn aabb_finite(pts: impl IntoIterator<Item = [f32; 3]>) -> Aabb {
    let mut bb = Aabb::empty();
    for p in pts {
        if p.iter().all(|c| c.is_finite()) {
            bb.add(p);
        }
    }
    bb
}

fn shape_tree_json(n: &ShapeNode) -> Value {
    json!({
        "block": n.block,
        "type": n.kind,
        "decoded": n.decoded,
        "material": n.material,
        "triangle_count": n.tri_count,
        "note": n.note,
        "children": n.children.iter().map(shape_tree_json).collect::<Vec<_>>(),
    })
}

fn body_json(b: &RigidBody) -> Value {
    let d = b.dynamics.as_ref();
    json!({
        "block": b.block,
        "type": b.kind,
        "layer": b.layer,
        "layer_name": layer_name(b.layer),
        "filter_flags": b.filter_flags,
        "biped_part": b.filter_flags & 0x1F,
        "mopp_scaled": b.filter_flags & 0x20 != 0,
        "no_collision": b.filter_flags & 0x40 != 0,
        "linked_group": b.filter_flags & 0x80 != 0,
        "group": b.group,
        "translation_m": jvec3(b.translation_m),
        "rotation_xyzw": b.rotation_xyzw.iter().map(|&c| jf(c)).collect::<Vec<_>>(),
        "applies_transform": b.applies_transform(),
        "motion_type": d.map(|d| d.motion_system),
        "motion_type_name": d.map(|d| motion_type_name(d.motion_system)),
        "quality": d.map(|d| d.quality_type),
        "quality_name": d.map(|d| quality_type_name(d.quality_type)),
        "mass": d.map(|d| jf(d.mass)),
        "friction": d.map(|d| jf(d.friction)),
        "restitution": d.map(|d| jf(d.restitution)),
        "linear_damping": d.map(|d| jf(d.linear_damping)),
        "angular_damping": d.map(|d| jf(d.angular_damping)),
        "constraint_refs": d.map(|d| d.constraints.clone()),
        "body_flags": d.map(|d| d.body_flags),
    })
}

fn collision_section(nif: &NifFile) -> Value {
    let col = nif.collision();
    let root_xf = match root_block(nif).and_then(|r| nif.block(r)) {
        Some(NifBlock::Node(n)) => Xf::from_parts(n.rotation, n.translation, n.scale),
        _ => IDENT,
    };
    let (mut all, mut all_root, mut solid) = (Aabb::empty(), Aabb::empty(), Aabb::empty());
    let mut objects = Vec::new();
    for o in &col.objects {
        let pts = || o.tris.iter().flatten().copied();
        let bb = aabb_finite(pts());
        let bb_root = aabb_finite(pts().map(|p| root_xf.apply(p)));
        all.merge(&bb);
        all_root.merge(&bb_root);
        if o.is_solid() {
            solid.merge(&bb);
        }
        // Distinct Havok materials with their triangle counts.
        let mut mats: std::collections::BTreeMap<Option<u32>, usize> = Default::default();
        for m in &o.tri_materials {
            *mats.entry(*m).or_default() += 1;
        }
        let materials: Vec<Value> = mats
            .iter()
            .map(|(m, n)| {
                json!({ "material": m, "material_hex": m.map(|m| format!("{m:#010x}")),
                        "triangles": n })
            })
            .collect();
        let owner_name = match o.owner.and_then(|i| nif.block(i)) {
            Some(NifBlock::Node(n)) => json!(n.name),
            Some(NifBlock::Shape(s)) => json!(s.name),
            _ => Value::Null,
        };
        objects.push(json!({
            "block": o.block,
            "type": o.kind,
            "owner_block": o.owner,
            "owner_name": owner_name,
            "target_block": o.target,
            "target_name": o.target_name,
            "owner_matches_target": o.owner_matches_target,
            "body": o.body.as_ref().map(body_json),
            "solid": o.is_solid(),
            "shape_tree": o.shape_tree.as_ref().map(shape_tree_json),
            "triangle_count": o.tris.len(),
            "aabb": bb.to_json(),
            "aabb_root_transform_applied": bb_root.to_json(),
            "materials": materials,
            "bad_index_triangles": o.bad_index_tris,
            "unsupported": o.unsupported,
        }));
    }
    let constraints: Vec<Value> = col
        .constraints
        .iter()
        .map(|c| {
            json!({ "block": c.block, "type": c.kind, "entity_a": c.entity_a,
                    "entity_b": c.entity_b, "priority": c.priority,
                    "wrapped_type": c.wrapped_type, "threshold": c.threshold,
                    "remove_when_broken": c.remove_when_broken,
                    "chained_entities": c.chained_entities, "error": c.error })
        })
        .collect();
    let phantoms: Vec<Value> = col
        .phantoms
        .iter()
        .map(|p| {
            json!({ "block": p.block, "type": p.kind, "shape": p.shape, "layer": p.layer,
                    "layer_name": p.layer.map(layer_name), "filter_flags": p.filter_flags,
                    "group": p.group, "broad_phase": p.broad_phase,
                    "transform": p.transform.map(|m| m.to_vec()), "error": p.error })
        })
        .collect();
    let unknown: Vec<Value> = col
        .unknown_blocks
        .iter()
        .map(|(b, t)| json!({ "block": b, "type": t }))
        .collect();
    json!({
        "aabb": all.to_json(),
        "aabb_root_transform_applied": all_root.to_json(),
        "aabb_solid_only": solid.to_json(),
        "triangle_count": col.tri_count(),
        "objects": objects,
        "constraints": constraints,
        "phantoms": phantoms,
        "unknown_blocks": unknown,
    })
}
