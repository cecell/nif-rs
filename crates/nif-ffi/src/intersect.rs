//! `nif_intersect` core: two NIFs with placements in, a JSON report of how much
//! of each lies inside the other out. No FFI in here (directly testable).
//!
//! Method: each mesh is placed in the world, then solidified with a voxel grid
//! (`nif_header::solid`: ray-parity along three axes, two of three must agree,
//! so the small holes Skyrim meshes have do not matter), all of a mesh's
//! shapes in one raster by default (see [`Solidify`]). Both grids share one voxel size and one lattice
//! (integer cell coordinates), so the overlap is a plain AND of the two.
//! `surfaces_touch` is an exact triangle/triangle test, so thin shells that
//! cross without enclosing any volume are still reported.

use nif_header::NifFile;
use nif_header::solid::{VoxelGrid, rasterise_solid, tri_tri_intersect};
use serde_json::{Map, Value, json};

use crate::geom::{placed_shapes, world_tris};
use crate::inspect::{InspectError, code, err, jf, jvec3, parse_checked};

type Tri = [[f32; 3]; 3];

/// Most cells in either mesh's grid (bits + a one-byte vote per cell while
/// rasterising: 64 M cells is 8 MB + 64 MB).
pub const MAX_CELLS: u64 = 64_000_000;
/// Auto voxel size: the smaller mesh spans at least this many voxels on its
/// largest axis.
const AUTO_SPAN: f32 = 64.0;

/// A placed reference, as in a plugin REFR (`pos` / `rot` from `DATA`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub pos: [f32; 3],
    /// Radians about x, y, z exactly as stored in REFR DATA.
    pub rot: [f32; 3],
    /// `0` means `1.0`.
    pub scale: f32,
}

/// The engine's placement matrix for a REFR rotation `(x, y, z)` in radians,
/// row-major, applied to column vectors (`world = pos + scale * M * local`).
///
/// Source: CommonLibSSE-NG `NiMatrix3::SetEulerAnglesXYZ` (src/RE/N/NiMatrix3.cpp),
/// which the engine uses for a reference's rotation:
/// ```text
/// M00 = cy cz            M01 = cy sz            M02 = -sy
/// M10 = sx sy cz - cx sz M11 = sx sy sz + cx cz M12 = sx cy
/// M20 = cx sy cz + sx sz M21 = cx sy sz - sx cz M22 = cx cy
/// ```
/// i.e. `Rx(-x) * Ry(-y) * Rz(-z)` with right-handed `Rk`. So a POSITIVE Z
/// angle turns +X toward -Y (clockwise seen from above, the CK's sign). The
/// same convention is implemented and tested in occluder-solver `euler.rs`
/// and was proved against the live game by render-view's `model_matrix`
/// (2026-08-12). TES5Edit stores the three floats raw (`wbVec3Rot`), so it
/// neither confirms nor contradicts this.
pub fn refr_matrix(rot: [f32; 3]) -> [f32; 9] {
    let [x, y, z] = rot.map(f64::from);
    let (sx, cx, sy, cy, sz, cz) = (x.sin(), x.cos(), y.sin(), y.cos(), z.sin(), z.cos());
    [
        cy * cz,
        cy * sz,
        -sy,
        sx * sy * cz - cx * sz,
        sx * sy * sz + cx * cz,
        sx * cy,
        cx * sy * cz + sx * sz,
        cx * sy * sz - sx * cz,
        cx * cy,
    ]
    .map(|v| v as f32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Geom {
    Visual,
    Collision,
    Both,
}

/// How a mesh's shapes become one solid.
///
/// Measured (review of Batch D, `real_solidify_modes`: 300 loose multi-shape
/// architecture meshes with solid-layer collision, visual volume / collision
/// volume): per_shape p10 0.27 / median 0.85 / p90 1.15 (25 below 0.25);
/// union 0.76 / 1.00 / 1.09 (6 below 0.25); hybrid 0.80 / 1.02 / 1.28.
/// Per-shape loses walls split into open pieces AND over-fills a lone concave
/// shell (NorRmBgWallFront01Magnus 2.43 vs union 1.01). Union is closest, so
/// it is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Solidify {
    /// Each shape solidified on its own, the results OR-ed. Shapes that only
    /// close together (a box of 6 separate planes) have no volume; shapes that
    /// interpenetrate keep all of theirs.
    PerShape,
    /// Every triangle of the mesh in one parity raster (default;
    /// occluder-solver's way). Shapes that close together get their volume;
    /// where two closed shapes overlap, parity cancels and that overlap is
    /// lost.
    Union,
    /// `PerShape` OR `Union`: recovers union's overlap loss but also keeps
    /// per-shape's false fill of open shells.
    Hybrid,
}

/// Visual shape categories left out by default (`"include"` adds them back).
pub const CATEGORIES: [&str; 5] = [
    "alpha_blend",
    "effect_shader",
    "decal",
    "hidden",
    "editor_marker",
];

struct Options {
    geometry: Geom,
    voxel: Option<f32>,
    matrix: [Option<[f32; 9]>; 2],
    solidify: Solidify,
    /// Indices into [`CATEGORIES`] to keep.
    include: [bool; 5],
    max_pairs: u64,
}

/// Default cap on exact triangle/triangle tests in `surfaces_touch`.
pub const MAX_TRI_PAIRS: u64 = 20_000_000;

fn bad(msg: impl Into<String>) -> InspectError {
    err(code::INVALID_OPTIONS, msg)
}

fn parse_matrix(v: &Value, what: &str) -> Result<[f32; 9], InspectError> {
    let arr = v
        .as_array()
        .filter(|a| a.len() == 9)
        .ok_or_else(|| bad(format!("matrix {what} must be an array of 9 numbers")))?;
    let mut m = [0f32; 9];
    for (o, x) in m.iter_mut().zip(arr) {
        *o = x
            .as_f64()
            .filter(|f| f.is_finite())
            .ok_or_else(|| bad(format!("matrix {what} has a non-numeric entry")))?
            as f32;
    }
    Ok(m)
}

fn parse_options(json: &str) -> Result<Options, InspectError> {
    let mut o = Options {
        geometry: Geom::Visual,
        voxel: None,
        matrix: [None, None],
        solidify: Solidify::Union,
        include: [false; 5],
        max_pairs: MAX_TRI_PAIRS,
    };
    if json.trim().is_empty() {
        return Ok(o);
    }
    let v: Value = serde_json::from_str(json).map_err(|e| bad(format!("options_json: {e}")))?;
    let Value::Object(map) = v else {
        return Err(bad("options_json must be a JSON object"));
    };
    for (k, v) in &map {
        match k.as_str() {
            "geometry" => {
                o.geometry = match v.as_str() {
                    Some("visual") => Geom::Visual,
                    Some("collision") => Geom::Collision,
                    Some("both") => Geom::Both,
                    _ => {
                        return Err(bad(
                            "geometry must be \"visual\", \"collision\" or \"both\"",
                        ));
                    }
                }
            }
            "voxel" => {
                let f = v
                    .as_f64()
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .ok_or_else(|| bad("voxel must be a positive number (game units)"))?;
                o.voxel = Some(f as f32);
            }
            "matrix" => {
                let Value::Object(m) = v else {
                    return Err(bad("matrix must be an object {\"a\": [9], \"b\": [9]}"));
                };
                for (mk, mv) in m {
                    match mk.as_str() {
                        "a" => o.matrix[0] = Some(parse_matrix(mv, "a")?),
                        "b" => o.matrix[1] = Some(parse_matrix(mv, "b")?),
                        other => return Err(bad(format!("unknown matrix key \"{other}\""))),
                    }
                }
            }
            "solidify" => {
                o.solidify = match v.as_str() {
                    Some("per_shape") => Solidify::PerShape,
                    Some("union") => Solidify::Union,
                    Some("hybrid") => Solidify::Hybrid,
                    _ => {
                        return Err(bad(
                            "solidify must be \"hybrid\", \"per_shape\" or \"union\"",
                        ));
                    }
                }
            }
            "include" => {
                let arr = v.as_array().ok_or_else(|| {
                    bad(format!("include must be an array of: {}", CATEGORIES.join(", ")))
                })?;
                for x in arr {
                    let k = x
                        .as_str()
                        .and_then(|s| CATEGORIES.iter().position(|c| *c == s))
                        .ok_or_else(|| {
                            bad(format!(
                                "include entry {x} is not one of: {}",
                                CATEGORIES.join(", ")
                            ))
                        })?;
                    o.include[k] = true;
                }
            }
            "max_tri_pairs" => {
                o.max_pairs = v
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| bad("max_tri_pairs must be a positive integer"))?;
            }
            other => return Err(bad(format!("unknown option \"{other}\""))),
        }
    }
    Ok(o)
}

fn check_placement(p: &Placement, which: &str) -> Result<f32, InspectError> {
    if !p.pos.iter().chain(&p.rot).all(|c| c.is_finite()) || !p.scale.is_finite() {
        return Err(bad(format!("placement {which} has a non-finite value")));
    }
    if p.scale < 0.0 {
        return Err(bad(format!("placement {which} has a negative scale")));
    }
    Ok(if p.scale == 0.0 { 1.0 } else { p.scale })
}

/// A mesh's geometry in its own root space, one triangle list per shape.
struct Mesh {
    shapes: Vec<Vec<Tri>>,
    notes: Vec<String>,
}

/// The categories of [`CATEGORIES`] a visual shape falls in.
///
/// alpha_blend: `NiAlphaProperty` blending enabled (flags bit 0, normal or
/// additive); effect_shader: a `BSEffectShaderProperty` (glows, fx planes);
/// decal: SLSF1 `Decal` (bit 26) or `Dynamic_Decal` (bit 27) per nif.xml
/// `SkyrimShaderPropertyFlags1`; hidden: own or ancestor `Hidden` flag;
/// editor_marker: the CK's invisible marker shapes (render-view / occluder-solver
/// name rule). Alpha TEST (cut-out) alone is not a category: the shape renders
/// opaque where it renders.
pub(crate) fn shape_categories(nif: &NifFile, p: &crate::geom::PlacedShape<'_>) -> [bool; 5] {
    let s = p.shape;
    let alpha_blend = usize::try_from(s.alpha_ref)
        .ok()
        .and_then(|i| match nif.block(i) {
            Some(nif_header::NifBlock::Other { raw, .. }) if raw.len() >= 3 => {
                let n = raw.len();
                Some(u16::from_le_bytes([raw[n - 3], raw[n - 2]]) & 1 != 0)
            }
            _ => None,
        })
        .unwrap_or(false);
    let shader = usize::try_from(s.shader_ref).ok();
    let effect = shader.and_then(|i| nif.block_type_name(i)) == Some("BSEffectShaderProperty");
    let decal = shader
        .and_then(|i| match nif.block(i) {
            Some(nif_header::NifBlock::Shader(sh)) => Some(sh.shader_flags_1 & (3 << 26) != 0),
            _ => None,
        })
        .unwrap_or(false);
    let n = s.name.to_ascii_lowercase();
    let marker = n.contains("editormarker") || n == "marker" || n.contains("editor marker");
    [alpha_blend, effect, decal, p.hidden, marker]
}

fn load_mesh(buf: &[u8], which: Geom, include: &[bool; 5]) -> Result<Mesh, InspectError> {
    let (nif, extras) = parse_checked(buf, true)?;
    let mut notes = Vec::new();
    let shapes = match which {
        Geom::Collision => collision_shapes(&nif, &mut notes),
        _ => {
            let (placed, skipped) = placed_shapes(&nif, &extras);
            notes.extend(skipped.into_iter().map(|s| format!("skipped {s}")));
            let mut out = Vec::new();
            let mut left_out = [0usize; 5];
            for p in &placed {
                let cats = shape_categories(&nif, p);
                if let Some(k) = (0..5).find(|&k| cats[k] && !include[k]) {
                    left_out[k] += 1;
                    continue;
                }
                let t = world_tris(p);
                if !t.is_empty() {
                    out.push(t);
                }
            }
            for (k, &n) in left_out.iter().enumerate() {
                if n > 0 {
                    notes.push(format!(
                        "{n} {} shape(s) left out (add \"{}\" to \"include\" to count them)",
                        CATEGORIES[k], CATEGORIES[k]
                    ));
                }
            }
            out
        }
    };
    if shapes.is_empty() {
        notes.push("no triangles".into());
    }
    Ok(Mesh { shapes, notes })
}

fn collision_shapes(nif: &NifFile, notes: &mut Vec<String>) -> Vec<Vec<Tri>> {
    let c = nif_header::collision::decode(nif);
    let any_solid = c.objects.iter().any(|o| o.is_solid());
    if !any_solid && !c.objects.is_empty() {
        notes.push("no solid-layer collision object: using every collision object".into());
    }
    c.objects
        .iter()
        .filter(|o| !any_solid || o.is_solid())
        .filter(|o| !o.tris.is_empty())
        .map(|o| o.tris.clone())
        .collect()
}

fn place(
    shapes: &[Vec<Tri>],
    m: &[f32; 9],
    p: &Placement,
    scale: f32,
    shift: [f32; 3],
) -> Vec<Vec<Tri>> {
    let f = |v: [f32; 3]| {
        let r = [
            m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
            m[3] * v[0] + m[4] * v[1] + m[5] * v[2],
            m[6] * v[0] + m[7] * v[1] + m[8] * v[2],
        ];
        [
            p.pos[0] + scale * r[0] - shift[0],
            p.pos[1] + scale * r[1] - shift[1],
            p.pos[2] + scale * r[2] - shift[2],
        ]
    };
    shapes
        .iter()
        .map(|s| s.iter().map(|t| [f(t[0]), f(t[1]), f(t[2])]).collect())
        .collect()
}

#[derive(Clone, Copy)]
struct Box3 {
    min: [f32; 3],
    max: [f32; 3],
}

impl Box3 {
    fn empty() -> Self {
        Box3 {
            min: [f32::INFINITY; 3],
            max: [f32::NEG_INFINITY; 3],
        }
    }
    fn valid(&self) -> bool {
        self.min[0] <= self.max[0]
    }
    fn add(&mut self, p: [f32; 3]) {
        for (k, &c) in p.iter().enumerate() {
            self.min[k] = self.min[k].min(c);
            self.max[k] = self.max[k].max(c);
        }
    }
    fn of(shapes: &[Vec<Tri>]) -> Self {
        let mut b = Box3::empty();
        for t in shapes.iter().flatten() {
            for p in t {
                b.add(*p);
            }
        }
        b
    }
    fn max_extent(&self) -> f32 {
        (0..3)
            .map(|k| self.max[k] - self.min[k])
            .fold(0.0, f32::max)
    }
    fn json(&self, shift: [f32; 3]) -> Value {
        if !self.valid() {
            return Value::Null;
        }
        json!({
            "min": jvec3([self.min[0] + shift[0], self.min[1] + shift[1], self.min[2] + shift[2]]),
            "max": jvec3([self.max[0] + shift[0], self.max[1] + shift[1], self.max[2] + shift[2]]),
        })
    }
}

/// A solidified mesh: its grid and the integer lattice coordinate of cell 0.
struct Solid {
    grid: VoxelGrid,
    i0: [i64; 3],
}

/// Lattice range `[lo, hi)` (cell indices, voxel size `h`) covering `b` plus a
/// one-cell margin.
fn lattice(b: &Box3, h: f32) -> ([i64; 3], [i64; 3]) {
    let mut lo = [0i64; 3];
    let mut hi = [0i64; 3];
    // Clamped so absurd (damaged-file) coordinates cannot overflow the i64
    // arithmetic below; such a mesh simply fails the cell budget.
    const LIM: f64 = 1e12;
    for k in 0..3 {
        lo[k] = (f64::from(b.min[k] / h).floor().clamp(-LIM, LIM)) as i64 - 1;
        hi[k] = (f64::from(b.max[k] / h).floor().clamp(-LIM, LIM)) as i64 + 2;
    }
    (lo, hi)
}

fn cell_count(lo: [i64; 3], hi: [i64; 3]) -> u64 {
    (0..3)
        .map(|k| (hi[k] - lo[k]).max(0) as u64)
        .fold(1u64, |a, d| a.saturating_mul(d))
}

fn solidify(shapes: &[Vec<Tri>], b: &Box3, h: f32, mode: Solidify) -> Solid {
    let (lo, hi) = lattice(b, h);
    let dims = [0, 1, 2].map(|k| (hi[k] - lo[k]) as u32);
    let origin = [0, 1, 2].map(|k| lo[k] as f32 * h);
    let mut grid = VoxelGrid::new(origin, h, dims);
    if mode != Solidify::PerShape {
        let all: Vec<Tri> = shapes.iter().flatten().copied().collect();
        grid = rasterise_solid(&all, &grid);
        // A single shape: per-shape is the same raster again.
        if mode == Solidify::Union || shapes.len() < 2 {
            return Solid { grid, i0: lo };
        }
    }
    for s in shapes {
        let sb = Box3::of(std::slice::from_ref(s));
        let (slo, shi) = lattice(&sb, h);
        let sdims = [0, 1, 2].map(|k| (shi[k] - slo[k]) as u32);
        let like = VoxelGrid::new([0, 1, 2].map(|k| slo[k] as f32 * h), h, sdims);
        let sub = rasterise_solid(s, &like);
        let off = [0, 1, 2].map(|k| slo[k] - lo[k]);
        for [x, y, z] in sub.iter_set() {
            let (gx, gy, gz) = (
                off[0] + i64::from(x),
                off[1] + i64::from(y),
                off[2] + i64::from(z),
            );
            if gx >= 0 && gy >= 0 && gz >= 0 {
                grid.set(gx as u32, gy as u32, gz as u32, true);
            }
        }
    }
    Solid { grid, i0: lo }
}

/// Set voxels with at least one 6-neighbour clear.
fn surface_voxels(g: &VoxelGrid) -> u64 {
    g.iter_set()
        .filter(|&[x, y, z]| {
            let n = |dx: i64, dy: i64, dz: i64| {
                let (a, b, c) = (i64::from(x) + dx, i64::from(y) + dy, i64::from(z) + dz);
                a < 0 || b < 0 || c < 0 || !g.get(a as u32, b as u32, c as u32)
            };
            n(-1, 0, 0) || n(1, 0, 0) || n(0, -1, 0) || n(0, 1, 0) || n(0, 0, -1) || n(0, 0, 1)
        })
        .count() as u64
}

impl Solid {
    /// Is lattice cell `p` set (false outside the grid)?
    fn at(&self, p: [i64; 3]) -> bool {
        let r = [0, 1, 2].map(|k| p[k] - self.i0[k]);
        if (0..3).any(|k| r[k] < 0 || r[k] >= i64::from(self.grid.dims[k])) {
            return false;
        }
        self.grid.get(r[0] as u32, r[1] as u32, r[2] as u32)
    }
}

/// Voxels set in both, and how many of those have a 6-neighbour that is not.
fn overlap_voxels(a: &Solid, b: &Solid) -> (u64, u64) {
    let mut lo = [0i64; 3];
    let mut hi = [0i64; 3];
    for k in 0..3 {
        lo[k] = a.i0[k].max(b.i0[k]);
        hi[k] = (a.i0[k] + i64::from(a.grid.dims[k])).min(b.i0[k] + i64::from(b.grid.dims[k]));
        if hi[k] <= lo[k] {
            return (0, 0);
        }
    }
    let both = |p: [i64; 3]| a.at(p) && b.at(p);
    let (mut n, mut surf) = (0u64, 0u64);
    for z in lo[2]..hi[2] {
        for y in lo[1]..hi[1] {
            for x in lo[0]..hi[0] {
                if !both([x, y, z]) {
                    continue;
                }
                n += 1;
                if [
                    [x - 1, y, z],
                    [x + 1, y, z],
                    [x, y - 1, z],
                    [x, y + 1, z],
                    [x, y, z - 1],
                    [x, y, z + 1],
                ]
                .into_iter()
                .any(|q| !both(q))
                {
                    surf += 1;
                }
            }
        }
    }
    (n, surf)
}

fn tri_box(t: &Tri) -> Box3 {
    let mut b = Box3::empty();
    for p in t {
        b.add(*p);
    }
    b
}

fn boxes_overlap(a: &Box3, b: &Box3) -> bool {
    (0..3).all(|k| a.min[k] <= b.max[k] && b.min[k] <= a.max[k])
}

/// Outcome of [`surfaces_touch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Touch {
    /// `Some(true)` a crossing found, `Some(false)` none exists, `None` the
    /// pair cap was reached first (undetermined).
    touch: Option<bool>,
    /// Exact triangle/triangle tests run.
    pairs: u64,
}

/// A bounding-volume hierarchy over triangle boxes (median split on the
/// longest axis, leaves of up to 8): the broad phase of [`surfaces_touch`].
struct Bvh {
    /// (box, first, count): `count == 0` is an inner node whose children are
    /// `first` and `first + 1`.
    nodes: Vec<(Box3, u32, u32)>,
    order: Vec<u32>,
}

impl Bvh {
    fn new(boxes: &[Box3]) -> Bvh {
        let mut order: Vec<u32> = (0..boxes.len() as u32).collect();
        let mut nodes = vec![(Box3::empty(), 0u32, 0u32)];
        // (node, lo, hi) to build
        let mut todo = vec![(0usize, 0usize, order.len())];
        while let Some((ni, lo, hi)) = todo.pop() {
            let mut bb = Box3::empty();
            for &i in &order[lo..hi] {
                bb.add(boxes[i as usize].min);
                bb.add(boxes[i as usize].max);
            }
            if hi - lo <= 8 {
                nodes[ni] = (bb, lo as u32, (hi - lo) as u32);
                continue;
            }
            let axis = (0..3)
                .max_by(|&x, &y| {
                    (bb.max[x] - bb.min[x]).total_cmp(&(bb.max[y] - bb.min[y]))
                })
                .unwrap_or(0);
            let mid = (lo + hi) / 2;
            let key = |i: &u32| boxes[*i as usize].min[axis] + boxes[*i as usize].max[axis];
            order[lo..hi].select_nth_unstable_by(mid - lo, |p, q| key(p).total_cmp(&key(q)));
            let c = nodes.len();
            nodes.push((Box3::empty(), 0, 0));
            nodes.push((Box3::empty(), 0, 0));
            nodes[ni] = (bb, c as u32, 0);
            todo.push((c, lo, mid));
            todo.push((c + 1, mid, hi));
        }
        Bvh { nodes, order }
    }
}

/// Exact: does any triangle of `a` touch any triangle of `b`? Broad phase: a
/// BVH over `b`'s triangles in the overlap region; at most `max_pairs` exact
/// tests, then the answer is undetermined (`touch: None`) rather than slow.
fn surfaces_touch(
    a: &[Vec<Tri>],
    b: &[Vec<Tri>],
    region: &Box3,
    max_pairs: u64,
) -> Touch {
    let pick = |s: &[Vec<Tri>]| -> (Vec<Tri>, Vec<Box3>) {
        s.iter()
            .flatten()
            .map(|t| (*t, tri_box(t)))
            .filter(|(_, bb)| boxes_overlap(bb, region))
            .unzip()
    };
    let ((ta, ba), (tb, bb)) = (pick(a), pick(b));
    let mut pairs = 0u64;
    if ta.is_empty() || tb.is_empty() {
        return Touch {
            touch: Some(false),
            pairs,
        };
    }
    let bvh = Bvh::new(&bb);
    let mut stack: Vec<u32> = Vec::with_capacity(64);
    for (t, tbox) in ta.iter().zip(&ba) {
        stack.clear();
        stack.push(0);
        while let Some(ni) = stack.pop() {
            let (nb, first, count) = bvh.nodes[ni as usize];
            if !boxes_overlap(&nb, tbox) {
                continue;
            }
            if count == 0 {
                stack.push(first);
                stack.push(first + 1);
                continue;
            }
            for &j in &bvh.order[first as usize..(first + count) as usize] {
                if !boxes_overlap(tbox, &bb[j as usize]) {
                    continue;
                }
                if pairs >= max_pairs {
                    return Touch { touch: None, pairs };
                }
                pairs += 1;
                if tri_tri_intersect(t, &tb[j as usize]) {
                    return Touch {
                        touch: Some(true),
                        pairs,
                    };
                }
            }
        }
    }
    Touch {
        touch: Some(false),
        pairs,
    }
}

fn pct(part: u64, whole: u64) -> Value {
    if whole == 0 {
        Value::Null
    } else {
        json!(part as f64 / whole as f64 * 100.0)
    }
}

/// Compare two placed meshes of one geometry kind.
fn compare(
    ma: &Mesh,
    mb: &Mesh,
    ca: (&[f32; 9], &Placement, f32),
    cb: (&[f32; 9], &Placement, f32),
    opts: &Options,
) -> Result<Value, InspectError> {
    let voxel = opts.voxel;
    let mut notes: Vec<String> = Vec::new();
    for n in &ma.notes {
        notes.push(format!("A: {n}"));
    }
    for n in &mb.notes {
        notes.push(format!("B: {n}"));
    }
    // World AABBs first (original world coordinates).
    let wa0 = place(&ma.shapes, ca.0, ca.1, ca.2, [0.0; 3]);
    let wb0 = place(&mb.shapes, cb.0, cb.1, cb.2, [0.0; 3]);
    let (aa, ab) = (Box3::of(&wa0), Box3::of(&wb0));
    // Work around the union centre: f32 stays precise far from the origin.
    let mut shift = [0f32; 3];
    let mut u = Box3::empty();
    for b in [&aa, &ab] {
        if b.valid() {
            u.add(b.min);
            u.add(b.max);
        }
    }
    if u.valid() {
        for (k, s) in shift.iter_mut().enumerate() {
            *s = ((u.min[k] + u.max[k]) * 0.5).round();
        }
    }
    let wa = place(&ma.shapes, ca.0, ca.1, ca.2, shift);
    let wb = place(&mb.shapes, cb.0, cb.1, cb.2, shift);
    let (ba, bb) = (Box3::of(&wa), Box3::of(&wb));
    for b in [&ba, &bb] {
        if b.valid()
            && (!b.min.iter().chain(&b.max).all(|c| c.is_finite()) || !b.max_extent().is_finite())
        {
            return Err(bad(
                "a placement produces non-finite (overflowing) coordinates",
            ));
        }
    }

    let mut out = Map::new();
    out.insert("world_aabb_a".into(), aa.json([0.0; 3]));
    out.insert("world_aabb_b".into(), ab.json([0.0; 3]));
    if !ba.valid() || !bb.valid() {
        for (side, v) in [("A", ba.valid()), ("B", bb.valid())] {
            if !v {
                notes.push(format!("mesh {side} has no geometry of this kind"));
            }
        }
        out.extend([
            ("intersects".into(), json!(false)),
            ("surfaces_touch".into(), json!(false)),
            ("surfaces_touch_capped".into(), json!(false)),
            ("tri_pairs_tested".into(), json!(0)),
            (
                "volume_a".into(),
                if ba.valid() { Value::Null } else { json!(0.0) },
            ),
            (
                "volume_b".into(),
                if bb.valid() { Value::Null } else { json!(0.0) },
            ),
            ("overlap_volume".into(), json!(0.0)),
            ("pct_a_inside_b".into(), Value::Null),
            ("pct_b_inside_a".into(), Value::Null),
            ("voxel_size".into(), Value::Null),
            ("error_estimate".into(), Value::Null),
            ("notes".into(), json!(notes)),
        ]);
        return Ok(Value::Object(out));
    }

    // Voxel size.
    let mut h = match voxel {
        Some(v) => v,
        None => (ba.max_extent().min(bb.max_extent()) / AUTO_SPAN).max(1e-3),
    };
    let fits = |h: f32| {
        cell_count(lattice(&ba, h).0, lattice(&ba, h).1) <= MAX_CELLS
            && cell_count(lattice(&bb, h).0, lattice(&bb, h).1) <= MAX_CELLS
    };
    if voxel.is_some() {
        if !fits(h) {
            return Err(err(
                code::TOO_LARGE,
                format!(
                    "voxel size {h} would need more than {MAX_CELLS} cells for one mesh; \
                     use a larger voxel size"
                ),
            ));
        }
    } else {
        let h0 = h;
        let mut guard = 0;
        while !fits(h) {
            h *= 1.25;
            guard += 1;
            if guard > 600 || !h.is_finite() {
                return Err(err(
                    code::TOO_LARGE,
                    "mesh extents are too large to voxelise",
                ));
            }
        }
        if h != h0 {
            notes.push(format!(
                "voxel size coarsened from {h0} to {h} to stay within {MAX_CELLS} cells"
            ));
        }
    }

    let sa = solidify(&wa, &ba, h, opts.solidify);
    let sb = solidify(&wb, &bb, h, opts.solidify);
    let (na, nb) = (sa.grid.count(), sb.grid.count());
    let region_overlap = boxes_overlap(&ba, &bb);
    let (ov, sf_ov) = if region_overlap {
        overlap_voxels(&sa, &sb)
    } else {
        (0, 0)
    };
    let touch = if region_overlap {
        let mut r = Box3::empty();
        for k in 0..3 {
            r.min[k] = ba.min[k].max(bb.min[k]);
            r.max[k] = ba.max[k].min(bb.max[k]);
        }
        surfaces_touch(&wa, &wb, &r, opts.max_pairs)
    } else {
        Touch {
            touch: Some(false),
            pairs: 0,
        }
    };
    if touch.touch.is_none() {
        notes.push(format!(
            "surfaces_touch undetermined: stopped after {} triangle pairs (max_tri_pairs)",
            touch.pairs
        ));
    }
    let v1 = f64::from(h).powi(3);
    for (side, n) in [("A", na), ("B", nb)] {
        if n == 0 {
            notes.push(format!(
                "mesh {side} encloses no volume at voxel size {h} (open surface, plane, or thinner \
                 than a voxel): volume 0, percentage is null"
            ));
        }
    }
    let (sf_a, sf_b) = (surface_voxels(&sa.grid), surface_voxels(&sb.grid));
    // pct = 100 ov / n. Each count is uncertain by half its boundary layer,
    // so to first order |d pct| <= 100 (0.5 s_ov / n + ov 0.5 s_n / n^2).
    let err_pp = |surf: u64, n: u64| -> Value {
        if n == 0 {
            Value::Null
        } else {
            let (n, s, o, so) = (n as f64, surf as f64, ov as f64, sf_ov as f64);
            json!((50.0 * (so / n + o * s / (n * n))).min(100.0))
        }
    };
    let rel = |surf: u64, n: u64| -> Value {
        if n == 0 {
            Value::Null
        } else {
            json!(50.0 * surf as f64 / n as f64)
        }
    };
    out.extend([
        (
            "intersects".into(),
            json!(ov > 0 || touch.touch == Some(true)),
        ),
        (
            "surfaces_touch".into(),
            touch.touch.map_or(Value::Null, Value::Bool),
        ),
        (
            "surfaces_touch_capped".into(),
            json!(touch.touch.is_none()),
        ),
        ("tri_pairs_tested".into(), json!(touch.pairs)),
        ("volume_a".into(), json!(na as f64 * v1)),
        ("volume_b".into(), json!(nb as f64 * v1)),
        ("overlap_volume".into(), json!(ov as f64 * v1)),
        ("pct_a_inside_b".into(), pct(ov, na)),
        ("pct_b_inside_a".into(), pct(ov, nb)),
        ("voxel_size".into(), jf(h)),
        (
            "error_estimate".into(),
            json!({
                "method": "surface-voxel fraction: volumes are counted by voxel centres, so \
                           each count is uncertain by about half its boundary layer (voxels \
                           with a clear 6-neighbour). volume_*_rel_error_pct = 50 * surface / \
                           volume voxels; pct_*_abs_error = 50 * (overlap_surface / n + \
                           overlap * surface / n^2) points, n the mesh's own voxels. A \
                           conservative first-order bound: against analytic spheres, \
                           prisms and cubes at 16-64 voxels across and 4 lattice offsets \
                           the actual error never exceeded 0.22 of it and was usually \
                           under 0.05 of it (README)",
                "surface_voxels_a": sf_a,
                "surface_voxels_b": sf_b,
                "surface_voxels_overlap": sf_ov,
                "volume_voxels_a": na,
                "volume_voxels_b": nb,
                "overlap_voxels": ov,
                "volume_a_rel_error_pct": rel(sf_a, na),
                "volume_b_rel_error_pct": rel(sf_b, nb),
                "pct_a_inside_b_abs_error": err_pp(sf_a, na),
                "pct_b_inside_a_abs_error": err_pp(sf_b, nb),
            }),
        ),
        ("notes".into(), json!(notes)),
    ]);
    Ok(Value::Object(out))
}

/// Core of `nif_intersect`.
pub fn intersect(
    a: &[u8],
    pa: &Placement,
    b: &[u8],
    pb: &Placement,
    options_json: &str,
) -> Result<Value, InspectError> {
    let opts = parse_options(options_json)?;
    let (sa, sb) = (check_placement(pa, "A")?, check_placement(pb, "B")?);
    let ma = opts.matrix[0].unwrap_or_else(|| refr_matrix(pa.rot));
    let mb = opts.matrix[1].unwrap_or_else(|| refr_matrix(pb.rot));
    let kinds: &[Geom] = match opts.geometry {
        Geom::Both => &[Geom::Visual, Geom::Collision],
        Geom::Visual => &[Geom::Visual],
        Geom::Collision => &[Geom::Collision],
    };
    let mut results: Vec<(Geom, Value)> = Vec::new();
    for &g in kinds {
        let (xa, xb) = (
            load_mesh(a, g, &opts.include)?,
            load_mesh(b, g, &opts.include)?,
        );
        results.push((g, compare(&xa, &xb, (&ma, pa, sa), (&mb, pb, sb), &opts)?));
    }
    let name = |g: Geom| {
        if g == Geom::Visual {
            "visual"
        } else {
            "collision"
        }
    };
    if let [(g, v)] = results.as_slice() {
        let mut m = v.as_object().cloned().unwrap_or_default();
        m.insert("geometry".into(), json!(name(*g)));
        return Ok(Value::Object(m));
    }
    let mut m = Map::new();
    m.insert("geometry".into(), json!("both"));
    for (g, v) in results {
        m.insert(name(g).into(), v);
    }
    Ok(Value::Object(m))
}
