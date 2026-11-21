//! Fuzz-style hardening: truncations, count bombs and random byte flips through
//! `inspect` must never panic and never make one allocation over 64 MiB.
//!
//! This binary holds ONE test so the counting allocator sees a single workload.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use nif_ffi::inspect::{
    MAX_BLOCKS, MAX_STRINGS, WHAT_BOUNDS, WHAT_COLLISION, WHAT_EXTRA_DATA, WHAT_HEADER, WHAT_SKIN,
    WHAT_STRINGS, WHAT_TEXTURES, code, inspect,
};

const CAP: usize = 64 * 1024 * 1024;

struct Counting;
static MAX_ALLOC: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        MAX_ALLOC.fetch_max(l.size(), Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        MAX_ALLOC.fetch_max(n, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

const ALL: u32 = WHAT_HEADER
    | WHAT_BOUNDS
    | WHAT_TEXTURES
    | WHAT_STRINGS
    | WHAT_SKIN
    | WHAT_EXTRA_DATA
    | WHAT_COLLISION;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn run(bytes: &[u8]) -> bool {
    // Must return (Ok or Err) -- a panic fails the test.
    inspect(bytes, ALL).is_ok()
}

/// Random map over `bytes`' own strings (plus junk): must never panic, and any
/// output must re-parse and inspect.
fn fuzz_replace(bytes: &[u8], rng: &mut Rng, stats: &mut [usize; 3]) {
    let Ok(v) = inspect(bytes, WHAT_STRINGS) else {
        return;
    };
    let mut vals: Vec<String> = Vec::new();
    for e in v["strings"]["header"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(v["strings"]["blocks"].as_array().into_iter().flatten())
    {
        if let Some(s) = e["value"].as_str() {
            vals.push(s.to_string());
        }
    }
    if vals.is_empty() {
        stats[2] += 1;
        return;
    }
    let mut map = serde_json::Map::new();
    for _ in 0..(1 + rng.next() % 4) {
        let old = vals[(rng.next() as usize) % vals.len()].clone();
        let new = match rng.next() % 6 {
            0 => String::new(),
            1 => "x".repeat((rng.next() % 300) as usize),
            2 => old.to_ascii_uppercase(),
            3 => "caf\u{e9}".to_string(),
            4 => "\u{65e5}".to_string(),
            _ => format!("{old}{old}"),
        };
        map.insert(old, serde_json::Value::String(new));
    }
    match nif_ffi::replace::replace_strings(bytes, &serde_json::Value::Object(map).to_string()) {
        Ok(r) => {
            assert!(
                inspect(&r.bytes, ALL).is_ok() || inspect(bytes, ALL).is_err(),
                "a replacement result no longer inspects"
            );
            stats[0] += 1;
        }
        Err(_) => stats[1] += 1,
    }
}

fn assert_bounded(what: &str) {
    let m = MAX_ALLOC.load(Ordering::Relaxed);
    assert!(
        m <= CAP,
        "{what}: a single allocation of {m} bytes exceeds the {CAP} cap"
    );
}

fn corpus() -> Vec<(String, Vec<u8>)> {
    let mut v = vec![
        ("synthetic-se".to_string(), common::standard_mesh(100)),
        ("synthetic-le".to_string(), common::standard_mesh(83)),
        (
            "synthetic-skinned".to_string(),
            common::weighted_skin_mesh(),
        ),
        (
            "synthetic-le-skinned".to_string(),
            common::le_weighted_skin_mesh(),
        ),
        // Extra data of every decoded type + two collision objects, a
        // constraint and an unknown Havok block: the count-bomb sweep below
        // lands on every extra-data / Havok count in these.
        (
            "synthetic-extra-collision-se".to_string(),
            common::extra::extra_collision_mesh(100),
        ),
        (
            "synthetic-extra-collision-le".to_string(),
            common::extra::extra_collision_mesh(83),
        ),
        // Review additions: text keys / bone LOD / decal / binary / large
        // ref; the LE strips, packed strips and multi-sphere shapes; an SE
        // compressed mesh (chunk + big triangle counts).
        (
            "synthetic-more-extra-se".to_string(),
            common::extra::more_extra_mesh(100),
        ),
        (
            "synthetic-le-collision".to_string(),
            common::extra::le_collision_mesh(),
        ),
        (
            "synthetic-compressed-mesh".to_string(),
            common::extra::compressed_mesh_mesh(),
        ),
        // 1.5.0: every decoded node tail (switch / LOD + NiRangeLODData, tree,
        // master particle, multibound, ordered, sort adjust, range).
        (
            "synthetic-node-tails-se".to_string(),
            common::node_tail_mesh(100),
        ),
    ];
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../render-view/fixtures/facegen-repro/mod2_00013269.nif");
    if let Ok(b) = std::fs::read(&fixture) {
        v.push(("facegen-fixture".to_string(), b));
    }
    v
}

#[test]
fn damaged_input_never_panics_or_allocates_hugely() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut cases = 0usize;
    let mut oks = 0usize;
    let mut replace_stats = [0usize; 3]; // ok, refused/err, no strings
    for (name, orig) in corpus() {
        assert!(run(&orig), "{name}: the pristine file must inspect cleanly");

        // 1. Every truncation (sampled for big files).
        let step = (orig.len() / 4000).max(1);
        for cut in (0..orig.len()).step_by(step) {
            run(&orig[..cut]);
            cases += 1;
        }

        // 2. Count bombs: overwrite every 4-byte window with huge values.
        let stride = (orig.len() / 3000).max(1);
        for off in (0..orig.len().saturating_sub(4)).step_by(stride) {
            for bomb in [0xFFFF_FFFFu32, 0x7FFF_FFFF, 0x1000_0000, 0x0100_0000] {
                let mut m = orig.clone();
                m[off..off + 4].copy_from_slice(&bomb.to_le_bytes());
                run(&m);
                cases += 1;
            }
        }

        // 3. Random byte flips (1..=8 bytes each).
        for _ in 0..3000 {
            let mut m = orig.clone();
            for _ in 0..(1 + rng.next() % 8) {
                let at = (rng.next() as usize) % m.len();
                m[at] = rng.next() as u8;
            }
            if run(&m) {
                oks += 1;
                fuzz_replace(&m, &mut rng, &mut replace_stats);
            }
            cases += 1;
        }
        // 3b. Random maps over the pristine file.
        for _ in 0..200 {
            fuzz_replace(&orig, &mut rng, &mut replace_stats);
        }
        assert_bounded(&name);
    }
    eprintln!("fuzz: {cases} cases, {oks} random-flip mutants still inspected OK");
    eprintln!(
        "fuzz replace: {} ok (every output re-parsed), {} errors/refusals, {} with no strings",
        replace_stats[0], replace_stats[1], replace_stats[2]
    );
    assert!(replace_stats[0] > 500, "too few successful replacements");
    assert!(cases > 5000);
    assert_bounded("fuzz corpus");

    // 4. Structurally VALID count bombs (every count fits the buffer): empty
    //    blocks / empty strings just over and at the nif-ffi caps. Also run on
    //    other threads: the global allocator sees every thread's allocations.
    let over = common::empty_block_bomb(MAX_BLOCKS as usize + 1, 0);
    let at = common::empty_block_bomb(MAX_BLOCKS as usize, MAX_STRINGS as usize);
    std::thread::scope(|s| {
        s.spawn(|| assert_eq!(inspect(&over, ALL).unwrap_err().code, code::TOO_LARGE));
        s.spawn(|| inspect(&at, ALL).unwrap());
    });
    assert_bounded("count bombs at / over the caps");

    // 5. Structurally valid extra-data / collision bombs: counts that FIT the
    //    buffer but ask for far more work or memory than the file is worth.
    let mut bombs: Vec<(&str, Vec<u8>)> = Vec::new();
    {
        use common::extra;
        let node = || {
            extra::node_x(
                "NiNode",
                0,
                [0.0; 3],
                common::IDENT_ROT,
                1.0,
                &[],
                &[],
                -1,
                None,
            )
        };
        // (a) 100k node extra-data refs, all naming one string block.
        let refs = vec![1i32; 100_000];
        bombs.push((
            "100k extra-data refs",
            common::build(
                100,
                &["Root"],
                &[
                    extra::node_x(
                        "NiNode",
                        0,
                        [0.0; 3],
                        common::IDENT_ROT,
                        1.0,
                        &[],
                        &refs,
                        -1,
                        None,
                    ),
                    extra::named("NiStringExtraData", 0, &extra::le(0)),
                ],
            ),
        ));
        // (b) a furniture marker claiming 1M positions with bytes for 10.
        let mut t = extra::le(1_000_000).to_vec();
        t.extend_from_slice(&[0u8; 200]);
        bombs.push((
            "furniture count",
            common::build(
                100,
                &["Root"],
                &[node(), extra::named("BSFurnitureMarkerNode", 0, &t)],
            ),
        ));
        // (c) a list shape naming one sphere 100k times (visit budget), under
        //     four collision objects (triangle cap).
        let mut blocks = vec![
            node(),
            extra::sphere_shape(1, 1.0),
            extra::list_shape(&vec![1; 100_000], 0),
        ];
        for _ in 0..4 {
            let rb = blocks.len() as i32 + 1;
            blocks.push(extra::collision_object("bhkCollisionObject", 0, rb));
            blocks.push(extra::rigid_body("bhkRigidBody", 2, 1, [0.0; 3], &[]));
        }
        bombs.push(("list of 100k refs", common::build(100, &["Root"], &blocks)));
        // (d) a convex shape with 100k vertices (hull limit), a rigid body with
        //     100k constraints, a list that contains itself.
        let mut cv = Vec::new();
        cv.extend_from_slice(&extra::le(0));
        cv.extend_from_slice(&0f32.to_le_bytes());
        cv.extend_from_slice(&[0u8; 24]);
        cv.extend_from_slice(&extra::le(100_000));
        cv.extend_from_slice(&vec![0u8; 100_000 * 16]);
        cv.extend_from_slice(&extra::le(0));
        let cycle = extra::list_shape(&[6, 6, 6], 0);
        bombs.push((
            "100k hull vertices and a self-referencing list",
            common::build(
                100,
                &["Root"],
                &[
                    node(),
                    extra::collision_object("bhkCollisionObject", 0, 2),
                    extra::rigid_body("bhkRigidBody", 3, 1, [0.0; 3], &vec![5; 100_000]),
                    extra::extra("bhkConvexVerticesShape", cv),
                    extra::collision_object("bhkCollisionObject", 0, 5),
                    extra::rigid_body("bhkRigidBody", 6, 1, [0.0; 3], &[]),
                    cycle,
                ],
            ),
        ));
    }
    for (name, bytes) in &bombs {
        let t0 = std::time::Instant::now();
        let r = inspect(bytes, ALL);
        assert!(r.is_ok(), "{name}: {:?}", r.err());
        assert!(
            t0.elapsed().as_secs() < 20,
            "{name}: took {:?}",
            t0.elapsed()
        );
        assert_bounded(name);
    }

    // Proof the measurement is real and the caps are load-bearing (done last
    // so it cannot pollute the numbers above): parsing the over-cap bomb with
    // nif-header directly, i.e. without nif-ffi's cap, on ANOTHER thread, must
    // trip the counter -- a few hundred bytes of NifBlock per 6-byte block.
    let big = common::empty_block_bomb(CAP / std::mem::size_of::<nif_header::NifBlock>() + 1000, 0);
    std::thread::spawn(move || {
        let nif = nif_header::NifFile::from_bytes(&big, "").unwrap();
        std::hint::black_box(&nif);
    })
    .join()
    .unwrap();
    assert!(
        MAX_ALLOC.load(Ordering::Relaxed) > CAP,
        "the counter did not see the uncapped parse's over-cap allocation"
    );
}
