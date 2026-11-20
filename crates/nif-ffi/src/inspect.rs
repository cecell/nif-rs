//! `nif_inspect` core: bytes in, `serde_json::Value` out. No FFI in here, so it
//! is directly testable and fuzzable. See `README.md` for the JSON schema.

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
/// Reserved for Batch B (extra data / markers). Rejected for now.
pub const WHAT_EXTRA_DATA: u32 = 1 << 5;
/// Reserved for Batch B (collision bounds). Rejected for now.
pub const WHAT_COLLISION: u32 = 1 << 6;

const IMPLEMENTED: u32 = WHAT_HEADER | WHAT_BOUNDS | WHAT_TEXTURES | WHAT_STRINGS | WHAT_SKIN;
const RESERVED: u32 = WHAT_EXTRA_DATA | WHAT_COLLISION;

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
    /// Reserved for `nif_replace_strings` (Batch C): refused to write.
    pub const REFUSED: i32 = 7;
}

/// An error with its ABI return code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectError {
    /// One of [`code`].
    pub code: i32,
    /// Human-readable message.
    pub message: String,
}

fn err(code: i32, message: impl Into<String>) -> InspectError {
    InspectError {
        code,
        message: message.into(),
    }
}

/// Shortest-repr f32 as a JSON number (round-trips to the identical f32);
/// non-finite becomes `null`.
fn jf(v: f32) -> Value {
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

fn jvec3(v: [f32; 3]) -> Value {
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
    if what & !(IMPLEMENTED | RESERVED) != 0 {
        return Err(err(
            code::UNSUPPORTED_FLAGS,
            format!(
                "unknown what_flags bits {:#x}",
                what & !(IMPLEMENTED | RESERVED)
            ),
        ));
    }
    if what & RESERVED != 0 {
        return Err(err(
            code::UNSUPPORTED_FLAGS,
            format!(
                "what_flags bits {:#x} are reserved and not implemented in this version",
                what & RESERVED
            ),
        ));
    }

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
    let needs_extras = what & (WHAT_BOUNDS | WHAT_STRINGS | WHAT_SKIN | WHAT_TEXTURES) != 0;
    let extras = if needs_extras {
        NifFile::scan_extras(buf).map_err(|e| err(code::PARSE, e.to_string()))?
    } else {
        NifExtras::default()
    };

    let mut out = Map::new();
    if what & WHAT_HEADER != 0 {
        out.insert("header".into(), header_section(&nif));
    }
    if what & WHAT_BOUNDS != 0 {
        out.insert("bounds".into(), bounds_section(&nif, &extras));
    }
    if what & WHAT_TEXTURES != 0 {
        out.insert("textures".into(), textures_section(&nif, &extras));
    }
    if what & WHAT_STRINGS != 0 {
        out.insert("strings".into(), strings_section(&nif, &extras));
    }
    if what & WHAT_SKIN != 0 {
        out.insert("skin".into(), skin_section(&nif, &extras));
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
struct Xf {
    /// True row-major rotation: `x' = r[0]*x + r[1]*y + r[2]*z`.
    rot: [f32; 9],
    trans: [f32; 3],
    scale: f32,
}

const IDENT: Xf = Xf {
    rot: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    trans: [0.0; 3],
    scale: 1.0,
};

fn rot_apply(m: &[f32; 9], v: [f32; 3]) -> [f32; 3] {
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
    fn from_parts(rot: [f32; 9], trans: [f32; 3], scale: f32) -> Xf {
        Xf { rot, trans, scale }
    }

    fn from_skin(t: &SkinTransform) -> Xf {
        Xf::from_parts(t.rotation, t.translation, t.scale)
    }

    fn apply(&self, v: [f32; 3]) -> [f32; 3] {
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
    fn compose(&self, local: &Xf) -> Xf {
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

fn is_bare_geometry_holder(s: &NifShapeBlock) -> bool {
    matches!(s.block_type.as_str(), "NiTriShapeData" | "NiTriStripsData")
}

const MAX_DEPTH: usize = 512;

/// World transforms of every node / shape reachable from the root, in two
/// variants: root transform excluded (`world`) and included (`world_root`).
struct Walk<'a> {
    nif: &'a NifFile,
    world: Vec<Option<Xf>>,
    world_root: Vec<Option<Xf>>,
    /// Shapes reached, in visit order, with their inherited Hidden state.
    shapes: Vec<(usize, bool)>,
    depth_exceeded: bool,
}

impl Walk<'_> {
    fn visit(&mut self, idx: usize, parent: Xf, parent_root: Xf, hidden: bool, depth: usize) {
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
                let h = hidden || is_hidden_flag(n.flags);
                for &c in &n.children {
                    if let Ok(c) = usize::try_from(c) {
                        self.visit(c, world, world_root, h, depth + 1);
                    }
                }
            }
            Some(NifBlock::Shape(s)) if !is_bare_geometry_holder(s) => {
                let local = Xf::from_parts(s.rotation, s.translation, s.scale);
                self.world[idx] = Some(parent.compose(&local));
                self.world_root[idx] = Some(parent_root.compose(&local));
                self.shapes.push((idx, hidden || is_hidden_flag(s.flags)));
            }
            _ => {}
        }
    }
}

fn skin_instance<'a>(nif: &'a NifFile, s: &NifShapeBlock) -> Option<&'a NifSkinInstanceBlock> {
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

/// Bind-pose positions of a skinned shape's vertices, as the engine skins
/// them: `v' = sum_k w_k * boneWorld[i_k] * skinToBone[i_k] * overall * v`
/// (weights normalised). `worlds` decides whether the root transform is in.
fn skinned_points(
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
    let sd = match usize::try_from(si.skin_data_ref)
        .ok()
        .and_then(|i| nif.block(i))
    {
        Some(NifBlock::SkinData(sd)) => sd,
        _ => return (s.verts.clone(), "skin_no_skin_data"),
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
    let Some(first) = mats.first().copied() else {
        return (s.verts.clone(), "skin_no_bones");
    };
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

fn bounds_section(nif: &NifFile, extras: &NifExtras) -> Value {
    let root = if matches!(nif.block(0), Some(NifBlock::Node(_))) {
        Some(0)
    } else {
        nif.blocks
            .iter()
            .position(|b| matches!(b, NifBlock::Node(_)))
    };
    let n = nif.blocks.len();
    let mut walk = Walk {
        nif,
        world: vec![None; n],
        world_root: vec![None; n],
        shapes: Vec::new(),
        depth_exceeded: false,
    };
    if let Some(r) = root {
        walk.visit(r, IDENT, IDENT, false, 0);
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

    let (mut all, mut visible, mut with_root) = (Aabb::empty(), Aabb::empty(), Aabb::empty());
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
        shapes.push(json!({
            "block": block,
            "name": s.name,
            "type": s.block_type,
            "hidden": hidden,
            "skinned": si.is_some(),
            "placement": placement,
            "vertex_count": s.verts.len(),
            "aabb": bb.to_json(),
        }));
    }
    if walk.depth_exceeded {
        skipped.push(json!({ "block": null, "name": "", "type": "", "reason": "scene_graph_depth_exceeded" }));
    }
    json!({
        "aabb": all.to_json(),
        "aabb_visible_only": visible.to_json(),
        "aabb_root_transform_applied": with_root.to_json(),
        "shapes": shapes,
        "skipped": skipped,
    })
}

// ------------------------------------------------------------------ textures

fn textures_section(nif: &NifFile, extras: &NifExtras) -> Value {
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
        }));
    }
    Value::Array(out)
}

// ------------------------------------------------------------------- strings

fn strings_section(nif: &NifFile, extras: &NifExtras) -> Value {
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
