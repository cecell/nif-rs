# bsa-reader

Read-only Bethesda BSA archive parser for Skyrim, Oblivion, Fallout 3 / NV,
and Skyrim Special Edition. Ports `src_bsa_handler/bsa_reader.py` to Rust.

Supports BSA versions:

- **104** — Skyrim LE / Oblivion / FO3 / FNV (zlib-compressed entries)
- **105** — Skyrim Special Edition (LZ4-frame-compressed entries)

```rust
use std::path::Path;
use bsa_reader::BsaArchive;

let archive = BsaArchive::open(Path::new("Skyrim - Misc.bsa"))?;
println!("{} files", archive.file_count());

if archive.contains("interface\\fontconfig.txt") {
    let bytes = archive.extract("interface\\fontconfig.txt")?;
    // ... use bytes
}
# Ok::<(), bsa_reader::BsaError>(())
```

BSA *writing* is intentionally out of scope — this crate is reader-only.
DDS-header pre-scan, folder-tree builder, and content-type-name decoding from
the Python reference are deferred to consumer crates that need them.
