//! Hardening for `nif_intersect` / `nif_vbo`: truncations, random byte flips
//! and absurd coordinates must return Ok or Err, never panic or run away.

mod common;

use common::{IDENT_ROT, build, extra, node, shape_tris, weighted_skin_mesh};
use nif_ffi::intersect::{Placement, intersect};
use nif_ffi::vbo::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

const ID: Placement = Placement {
    pos: [0.0; 3],
    rot: [0.0; 3],
    scale: 0.0,
};

fn cube_nif(h: f32) -> Vec<u8> {
    let mut v = Vec::new();
    for i in 0..8 {
        v.push([
            if i & 1 == 0 { 0.0 } else { h },
            if i & 2 == 0 { 0.0 } else { h },
            if i & 4 == 0 { 0.0 } else { h },
        ]);
    }
    let t: Vec<[u16; 3]> = vec![
        [0, 1, 3],
        [0, 3, 2],
        [4, 6, 7],
        [4, 7, 5],
        [0, 4, 5],
        [0, 5, 1],
        [2, 3, 7],
        [2, 7, 6],
        [0, 2, 6],
        [0, 6, 4],
        [1, 5, 7],
        [1, 7, 3],
    ];
    build(
        100,
        &["Root", "S"],
        &[
            node(0, 0, [0.0; 3], IDENT_ROT, 1.0, &[1]),
            shape_tris(1, 0, [0.0; 3], IDENT_ROT, 1.0, &v, &t, -1, -1),
        ],
    )
}

fn collision_nif() -> Vec<u8> {
    build(
        100,
        &["Root"],
        &[
            extra::node_x("NiNode", 0, [0.0; 3], IDENT_ROT, 1.0, &[], &[], 3, None),
            extra::box_shape(0, [0.5, 0.5, 0.5]),
            extra::rigid_body("bhkRigidBody", 1, 1, [0.0; 3], &[]),
            extra::collision_object("bhkCollisionObject", 0, 2),
        ],
    )
}

fn exercise(bytes: &[u8]) {
    let all = VBO_NORMAL | VBO_UV | VBO_COLOR | VBO_TANGENT | VBO_BITANGENT | VBO_BIND_SKIN;
    let _ = vbo(bytes, all);
    let _ = vbo(bytes, VBO_NO_TRANSFORM | VBO_INDEX_U16);
    let _ = intersect(bytes, &ID, bytes, &ID, r#"{"geometry":"both","voxel":8}"#);
}

#[test]
fn damaged_input_never_panics() {
    let corpus = [cube_nif(64.0), weighted_skin_mesh(), collision_nif()];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for bytes in &corpus {
        // truncations
        for cut in (0..bytes.len()).step_by(7) {
            exercise(&bytes[..cut]);
        }
        // random flips
        for _ in 0..150 {
            let mut b = bytes.clone();
            for _ in 0..(1 + rng.next() % 4) {
                let i = (rng.next() as usize) % b.len();
                b[i] = rng.next() as u8;
            }
            exercise(&b);
        }
    }
}

#[test]
fn absurd_coordinates_and_placements_are_bounded() {
    // Finite but enormous vertices: must refuse or coarsen, quickly.
    let huge = cube_nif(1.0e30);
    let t0 = std::time::Instant::now();
    let r = intersect(&huge, &ID, &huge, &ID, "");
    assert!(r.is_ok() || r.is_err());
    // A placement that overflows f32.
    let big = Placement {
        pos: [f32::MAX, 0.0, 0.0],
        rot: [0.0; 3],
        scale: f32::MAX,
    };
    let c = cube_nif(64.0);
    let e = intersect(&c, &big, &c, &ID, "").unwrap_err();
    assert_eq!(
        e.code,
        nif_ffi::inspect::code::INVALID_OPTIONS,
        "{}",
        e.message
    );
    // A huge rotation angle is just an angle.
    let spin = Placement {
        pos: [0.0; 3],
        rot: [1.0e30, -1.0e30, 3.0e38],
        scale: 0.0,
    };
    let _ = intersect(&c, &spin, &c, &ID, "");
    assert!(t0.elapsed().as_secs() < 60, "took {:?}", t0.elapsed());
}
