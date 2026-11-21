//! Dump the TEXTURES section of every vanilla BSA mesh, one line per mesh, to
//! `$NIF_TEX_DUMP`. Self-contained (only `inspect` + `bsa-reader`) so the same
//! file builds against an older nif-ffi: Batch F (1.5.0) proved "textures
//! order unchanged" by diffing this dump from the base commit against the new
//! code, not by reading code.
//! `cargo test -p nif-ffi --release --test textures_dump -- --ignored --nocapture`
//! (writes `<CARGO_TARGET_TMPDIR>/textures_dump_<version>.txt`, or `$NIF_TEX_DUMP`).

use nif_ffi::inspect::{WHAT_TEXTURES, inspect};
use std::io::Write;
use std::path::PathBuf;

#[test]
#[ignore = "reads vanilla BSAs (SKYRIM_DATA_PATH) and writes a dump file"]
fn dump_vanilla_textures() {
    let data = PathBuf::from(std::env::var("SKYRIM_DATA_PATH").expect("SKYRIM_DATA_PATH"));
    // $NIF_TEX_DUMP, else <cargo tmp>/textures_dump_<crate version>.txt (so the
    // base and the new build write different files without an env var).
    let out = std::env::var("NIF_TEX_DUMP").unwrap_or_else(|_| {
        format!(
            "{}/textures_dump_{}.txt",
            env!("CARGO_TARGET_TMPDIR"),
            env!("CARGO_PKG_VERSION")
        )
    });
    let mut f = std::io::BufWriter::new(std::fs::File::create(&out).unwrap());
    let mut n = 0usize;
    for a in ["Skyrim - Meshes0.bsa", "Skyrim - Meshes1.bsa"] {
        let arc = bsa_reader::BsaArchive::open(&data.join(a)).expect("open BSA");
        let mut entries: Vec<String> = arc
            .folder_entries_recursive("meshes")
            .into_iter()
            .filter(|e| e.filename.to_ascii_lowercase().ends_with(".nif"))
            .map(|e| e.filepath.clone())
            .collect();
        entries.sort();
        for p in entries {
            let Ok(b) = arc.extract(&p) else { continue };
            let line = match inspect(&b, WHAT_TEXTURES) {
                Ok(v) => v["textures"].to_string(),
                Err(e) => format!("ERR {}", e.message),
            };
            writeln!(f, "{a}:{p}\t{line}").unwrap();
            n += 1;
        }
    }
    eprintln!("dumped {n} meshes to {out}");
    assert!(n >= 22_000);
}
