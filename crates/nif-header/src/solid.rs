//! Voxel solidification shared by occluder-solver (hidden volume) and nif-ffi
//! (`nif_intersect`): a dense bit grid, ray-parity rasterisation of a triangle
//! soup (robust to the small holes Skyrim meshes have), the triangle / box
//! overlap test, and a triangle / triangle intersection test.
//!
//! `VoxelGrid`, `rasterise_solid`, `tri_box_overlap` and `ray_hit` moved here
//! unchanged from occluder-solver `hidden.rs` in nif-ffi Batch D (2026-11-20);
//! occluder-solver re-exports the names.

#![allow(missing_docs)] // moved verbatim from occluder-solver, which had no such lint

use glam::Vec3;

use crate::collision::Tri;

// ---------------------------------------------------------------- the grid

/// Dense bit grid, x fastest, then y, then z.
#[derive(Debug, Clone, PartialEq)]
pub struct VoxelGrid {
    pub origin: [f32; 3],
    pub voxel: f32,
    pub dims: [u32; 3],
    pub bits: Vec<u64>,
}

impl VoxelGrid {
    pub fn new(origin: [f32; 3], voxel: f32, dims: [u32; 3]) -> Self {
        let n = dims[0] as usize * dims[1] as usize * dims[2] as usize;
        VoxelGrid {
            origin,
            voxel,
            dims,
            bits: vec![0; n.div_ceil(64)],
        }
    }

    pub fn len(&self) -> usize {
        self.dims[0] as usize * self.dims[1] as usize * self.dims[2] as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn index(&self, x: u32, y: u32, z: u32) -> usize {
        x as usize + self.dims[0] as usize * (y as usize + self.dims[1] as usize * z as usize)
    }

    /// `false` outside the grid.
    pub fn get(&self, x: u32, y: u32, z: u32) -> bool {
        if x >= self.dims[0] || y >= self.dims[1] || z >= self.dims[2] {
            return false;
        }
        let i = self.index(x, y, z);
        self.bits[i >> 6] >> (i & 63) & 1 == 1
    }

    /// Ignored outside the grid.
    pub fn set(&mut self, x: u32, y: u32, z: u32, v: bool) {
        if x >= self.dims[0] || y >= self.dims[1] || z >= self.dims[2] {
            return;
        }
        let i = self.index(x, y, z);
        if v {
            self.bits[i >> 6] |= 1 << (i & 63);
        } else {
            self.bits[i >> 6] &= !(1 << (i & 63));
        }
    }

    pub fn count(&self) -> u64 {
        self.bits.iter().map(|w| u64::from(w.count_ones())).sum()
    }

    /// Centre of voxel `(x, y, z)` in mesh space.
    pub fn centre(&self, x: u32, y: u32, z: u32) -> [f32; 3] {
        [
            self.origin[0] + (x as f32 + 0.5) * self.voxel,
            self.origin[1] + (y as f32 + 0.5) * self.voxel,
            self.origin[2] + (z as f32 + 0.5) * self.voxel,
        ]
    }

    /// Voxel containing mesh-space point `p`, if inside the grid.
    pub fn cell_of(&self, p: [f32; 3]) -> Option<[u32; 3]> {
        let mut c = [0u32; 3];
        for a in 0..3 {
            let f = ((p[a] - self.origin[a]) / self.voxel).floor();
            if f < 0.0 || f >= self.dims[a] as f32 {
                return None;
            }
            c[a] = f as u32;
        }
        Some(c)
    }

    /// Every set voxel as `(x, y, z)`.
    pub fn iter_set(&self) -> impl Iterator<Item = [u32; 3]> + '_ {
        let [dx, dy, _] = self.dims;
        (0..self.len()).filter_map(move |i| {
            if self.bits[i >> 6] >> (i & 63) & 1 == 1 {
                let x = (i % dx as usize) as u32;
                let y = ((i / dx as usize) % dy as usize) as u32;
                let z = (i / (dx as usize * dy as usize)) as u32;
                Some([x, y, z])
            } else {
                None
            }
        })
    }
}

// ------------------------------------------------------- collision raster

/// Rasterise the inside of a triangle soup into a grid shaped like `like`:
/// ray parity along each axis, and a voxel is solid when 2 of the 3 axes say
/// inside (robust to small holes, which collision meshes have).
pub fn rasterise_solid(tris: &[Tri], like: &VoxelGrid) -> VoxelGrid {
    let mut out = VoxelGrid::new(like.origin, like.voxel, like.dims);
    let n = like.len();
    let mut votes = vec![0u8; n];
    // Tiny irrational offset so a ray never runs exactly along a shared edge.
    let jit = [like.voxel * 0.000_137, like.voxel * 0.000_291];
    for axis in 0..3usize {
        let (b, c) = match axis {
            0 => (1, 2),
            1 => (0, 2),
            _ => (0, 1),
        };
        let (nb, nc, na) = (
            like.dims[b] as usize,
            like.dims[c] as usize,
            like.dims[axis] as usize,
        );
        let mut cols: Vec<Vec<f32>> = vec![Vec::new(); nb * nc];
        for t in tris {
            let (mut lo_b, mut hi_b, mut lo_c, mut hi_c) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
            for q in t {
                lo_b = lo_b.min(q[b]);
                hi_b = hi_b.max(q[b]);
                lo_c = lo_c.min(q[c]);
                hi_c = hi_c.max(q[c]);
            }
            let ib0 = (((lo_b - like.origin[b]) / like.voxel - 0.5)
                .floor()
                .max(0.0)) as usize;
            let ib1 = ((((hi_b - like.origin[b]) / like.voxel - 0.5).ceil()).max(-1.0) + 1.0)
                .min(nb as f32) as usize;
            let ic0 = (((lo_c - like.origin[c]) / like.voxel - 0.5)
                .floor()
                .max(0.0)) as usize;
            let ic1 = ((((hi_c - like.origin[c]) / like.voxel - 0.5).ceil()).max(-1.0) + 1.0)
                .min(nc as f32) as usize;
            for ic in ic0..ic1 {
                let pc = like.origin[c] + (ic as f32 + 0.5) * like.voxel + jit[1];
                for ib in ib0..ib1 {
                    let pb = like.origin[b] + (ib as f32 + 0.5) * like.voxel + jit[0];
                    if let Some(a) = ray_hit(t, axis, b, c, pb, pc) {
                        cols[ib + nb * ic].push(a);
                    }
                }
            }
        }
        for ic in 0..nc {
            for ib in 0..nb {
                let col = &mut cols[ib + nb * ic];
                if col.is_empty() {
                    continue;
                }
                col.sort_by(|x, y| x.total_cmp(y));
                let mut crossed = 0usize;
                for ia in 0..na {
                    let pa = like.origin[axis] + (ia as f32 + 0.5) * like.voxel;
                    while crossed < col.len() && col[crossed] < pa {
                        crossed += 1;
                    }
                    if crossed % 2 == 1 {
                        let mut xyz = [0usize; 3];
                        xyz[axis] = ia;
                        xyz[b] = ib;
                        xyz[c] = ic;
                        let i = xyz[0]
                            + like.dims[0] as usize * (xyz[1] + like.dims[1] as usize * xyz[2]);
                        votes[i] += 1;
                    }
                }
            }
        }
    }
    for (i, &v) in votes.iter().enumerate() {
        if v >= 2 {
            out.bits[i >> 6] |= 1 << (i & 63);
        }
    }
    out
}

/// Triangle / axis-aligned box overlap (separating axis test, Akenine-Moller
/// 2001): the box at `c` with half extents `e`.
pub fn tri_box_overlap(c: Vec3, e: Vec3, t: &Tri) -> bool {
    let v = [
        Vec3::from(t[0]) - c,
        Vec3::from(t[1]) - c,
        Vec3::from(t[2]) - c,
    ];
    for a in 0..3 {
        let lo = v[0][a].min(v[1][a]).min(v[2][a]);
        let hi = v[0][a].max(v[1][a]).max(v[2][a]);
        if lo > e[a] || hi < -e[a] {
            return false;
        }
    }
    let ed = [v[1] - v[0], v[2] - v[1], v[0] - v[2]];
    let n = ed[0].cross(ed[1]);
    if n.dot(v[0]).abs() > e.dot(n.abs()) {
        return false;
    }
    for edge in ed {
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            let ax = axis.cross(edge);
            if ax.length_squared() < 1e-12 {
                continue;
            }
            let p = [ax.dot(v[0]), ax.dot(v[1]), ax.dot(v[2])];
            let r = e.dot(ax.abs());
            if p[0].min(p[1]).min(p[2]) > r || p[0].max(p[1]).max(p[2]) < -r {
                return false;
            }
        }
    }
    true
}

/// Where the axis-parallel line through `(pb, pc)` pierces `t`, as the
/// coordinate along `axis`; `None` if it misses (or the triangle is edge-on).
pub fn ray_hit(t: &Tri, axis: usize, b: usize, c: usize, pb: f32, pc: f32) -> Option<f32> {
    let e = |p: &[f32; 3], q: &[f32; 3]| (q[b] - p[b]) * (pc - p[c]) - (q[c] - p[c]) * (pb - p[b]);
    let (w0, w1, w2) = (e(&t[1], &t[2]), e(&t[2], &t[0]), e(&t[0], &t[1]));
    let all_pos = w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0;
    let all_neg = w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0;
    if !(all_pos || all_neg) {
        return None;
    }
    let sum = w0 + w1 + w2;
    if sum == 0.0 {
        return None;
    }
    Some((w0 * t[0][axis] + w1 * t[1][axis] + w2 * t[2][axis]) / sum)
}

// ------------------------------------------------------ triangle / triangle

/// Do two triangles share a point (touching counts)? Non-coplanar: some edge
/// of one pierces the other. Coplanar: a vertex of one lies in the other, or
/// two edges cross (2D, in the projection dropping the normal's largest axis).
pub fn tri_tri_intersect(a: &Tri, b: &Tri) -> bool {
    let va = [Vec3::from(a[0]), Vec3::from(a[1]), Vec3::from(a[2])];
    let vb = [Vec3::from(b[0]), Vec3::from(b[1]), Vec3::from(b[2])];
    let na = (va[1] - va[0]).cross(va[2] - va[0]);
    let nb = (vb[1] - vb[0]).cross(vb[2] - vb[0]);
    if na.length_squared() < 1e-20 || nb.length_squared() < 1e-20 {
        return false; // degenerate sliver: no surface
    }
    let scale = (va[0].abs().max_element() + vb[0].abs().max_element()).max(1.0);
    let eps = 1e-5 * scale;
    let da: Vec<f32> = vb.iter().map(|p| na.normalize().dot(*p - va[0])).collect();
    let db: Vec<f32> = va.iter().map(|p| nb.normalize().dot(*p - vb[0])).collect();
    if da.iter().all(|d| *d > eps) || da.iter().all(|d| *d < -eps) {
        return false;
    }
    if db.iter().all(|d| *d > eps) || db.iter().all(|d| *d < -eps) {
        return false;
    }
    let coplanar = da.iter().all(|d| d.abs() <= eps) && db.iter().all(|d| d.abs() <= eps);
    if coplanar {
        return coplanar_tris(&va, &vb, na);
    }
    // Segment-vs-triangle for the six edges.
    for i in 0..3 {
        if seg_tri(va[i], va[(i + 1) % 3], &vb, nb, eps)
            || seg_tri(vb[i], vb[(i + 1) % 3], &va, na, eps)
        {
            return true;
        }
    }
    false
}

/// Segment `p..q` against triangle `t` (normal `n`), tolerance `eps`.
fn seg_tri(p: Vec3, q: Vec3, t: &[Vec3; 3], n: Vec3, eps: f32) -> bool {
    let nn = n.normalize();
    let dp = nn.dot(p - t[0]);
    let dq = nn.dot(q - t[0]);
    if (dp > eps && dq > eps) || (dp < -eps && dq < -eps) {
        return false;
    }
    let denom = dp - dq;
    let hit = if denom.abs() < 1e-12 {
        // segment lies in the plane: test its endpoints
        return point_in_tri(p, t, nn, eps) || point_in_tri(q, t, nn, eps);
    } else {
        p + (q - p) * (dp / denom).clamp(0.0, 1.0)
    };
    point_in_tri(hit, t, nn, eps)
}

/// Point (assumed on the plane) inside the triangle, with tolerance.
fn point_in_tri(p: Vec3, t: &[Vec3; 3], nn: Vec3, eps: f32) -> bool {
    for i in 0..3 {
        let e = t[(i + 1) % 3] - t[i];
        let side = nn.cross(e).normalize_or_zero().dot(p - t[i]);
        if side < -eps {
            return false;
        }
    }
    true
}

fn coplanar_tris(a: &[Vec3; 3], b: &[Vec3; 3], n: Vec3) -> bool {
    let nn = n.normalize();
    let eps = 1e-5;
    if a.iter().any(|p| point_in_tri(*p, b, nn, eps))
        || b.iter().any(|p| point_in_tri(*p, a, nn, eps))
    {
        return true;
    }
    // edge/edge crossings in the plane
    for i in 0..3 {
        for j in 0..3 {
            let (p, q) = (a[i], a[(i + 1) % 3]);
            let (r, s) = (b[j], b[(j + 1) % 3]);
            let d1 = nn.dot((q - p).cross(r - p));
            let d2 = nn.dot((q - p).cross(s - p));
            let d3 = nn.dot((s - r).cross(p - r));
            let d4 = nn.dot((s - r).cross(q - r));
            if d1 * d2 < 0.0 && d3 * d4 < 0.0 {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossing_triangles_intersect_and_separated_do_not() {
        let a: Tri = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 4.0, 0.0]];
        let b: Tri = [[1.0, 1.0, -1.0], [1.0, 1.0, 1.0], [2.0, 1.0, 0.5]];
        assert!(tri_tri_intersect(&a, &b));
        let c: Tri = [[1.0, 1.0, 1.0], [1.0, 1.0, 2.0], [2.0, 1.0, 1.5]];
        assert!(!tri_tri_intersect(&a, &c));
    }

    #[test]
    fn coplanar_overlap_and_disjoint() {
        let a: Tri = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 4.0, 0.0]];
        let b: Tri = [[1.0, 1.0, 0.0], [5.0, 1.0, 0.0], [1.0, 5.0, 0.0]];
        assert!(tri_tri_intersect(&a, &b));
        let c: Tri = [[10.0, 10.0, 0.0], [12.0, 10.0, 0.0], [10.0, 12.0, 0.0]];
        assert!(!tri_tri_intersect(&a, &c));
        // star-of-david: edges cross, no vertex inside the other
        let d: Tri = [[0.0, 0.0, 0.0], [6.0, 0.0, 0.0], [3.0, 5.0, 0.0]];
        let e: Tri = [[0.0, 3.0, 0.0], [6.0, 3.0, 0.0], [3.0, -2.0, 0.0]];
        assert!(tri_tri_intersect(&d, &e));
    }

    /// A box shell's inside is solid, its outside is not.
    #[test]
    fn rasterise_box() {
        let (lo, hi) = ([0.0f32; 3], [8.0f32; 3]);
        let c = |x: f32, y: f32, z: f32| {
            [
                if x > 0.0 { hi[0] } else { lo[0] },
                if y > 0.0 { hi[1] } else { lo[1] },
                if z > 0.0 { hi[2] } else { lo[2] },
            ]
        };
        let q = |a: [f32; 3], b: [f32; 3], cc: [f32; 3], d: [f32; 3]| [[a, b, cc], [a, cc, d]];
        let mut tris: Vec<Tri> = Vec::new();
        for &(n, v) in &[
            (0usize, 0.0f32),
            (0, 1.0),
            (1, 0.0),
            (1, 1.0),
            (2, 0.0),
            (2, 1.0),
        ] {
            let (u, w) = ((n + 1) % 3, (n + 2) % 3);
            let mk = |du: f32, dw: f32| {
                let mut p = [0.0f32; 3];
                p[n] = v;
                p[u] = du;
                p[w] = dw;
                c(p[0], p[1], p[2])
            };
            tris.extend(q(mk(0.0, 0.0), mk(1.0, 0.0), mk(1.0, 1.0), mk(0.0, 1.0)));
        }
        let g = VoxelGrid::new([-2.0; 3], 1.0, [12, 12, 12]);
        let s = rasterise_solid(&tris, &g);
        assert_eq!(s.count(), 8 * 8 * 8);
    }
}
