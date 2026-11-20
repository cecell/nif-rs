//! Fuzz-style hardening: truncations, count bombs and random byte flips through
//! `inspect` must never panic and never make one allocation over 64 MiB.
//!
//! This binary holds ONE test so the counting allocator sees a single workload.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use nif_ffi::inspect::{
    MAX_BLOCKS, MAX_STRINGS, WHAT_BOUNDS, WHAT_HEADER, WHAT_SKIN, WHAT_STRINGS, WHAT_TEXTURES,
    code, inspect,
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

const ALL: u32 = WHAT_HEADER | WHAT_BOUNDS | WHAT_TEXTURES | WHAT_STRINGS | WHAT_SKIN;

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
            }
            cases += 1;
        }
        assert_bounded(&name);
    }
    eprintln!("fuzz: {cases} cases, {oks} random-flip mutants still inspected OK");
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
