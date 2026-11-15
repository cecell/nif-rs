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

## Streaming (non-seekable) parsing

`BsaArchive::open` requires a `Seek`-able file. For a BSA being decompressed
out of a non-seekable source (e.g. a zip or solid 7z archive entry), use
`parse_directory` instead — it reads the header and complete file index from
any `Read` and never seeks:

```rust
use bsa_reader::parse_directory;

let dir = parse_directory(&mut my_forward_only_reader)?;
println!("{} files", dir.entries.len());
# Ok::<(), bsa_reader::BsaError>(())
```

For a **compressed** entry, `parse_directory` alone sets `size` and
`packed_size` to the entry's on-disk block size, not its true uncompressed
size — the real value lives in the data block, which directory parsing never
reads. The same is true of an **uncompressed** entry when the archive embeds
file names (header flag `0x100`): every block, compressed or not, starts with
a name bstring that the stored size also covers, so `size` is inflated by
`1 + name_len` until resolved. Resolve either, still without seeking, by
continuing the same stream from `dir.bytes_consumed` into
`dir.resolve_compressed_sizes(&mut reader)` — or call
`parse_directory_with_sizes(&mut reader)` to do both in one step. It returns
the number of entries it could *not* resolve (an overlapping or out-of-order
data block the forward-only reader can't rewind to reach); two entries
declaring the same offset, and a truncated final block, both still resolve.

Both functions take `&mut R`, not `R`, specifically so you can reuse the same
reader object across the two calls. Passing a value and constructing a second,
fresh reader for the second call (e.g. two separate `BufReader::new(..)` over
the same file) silently drops whatever the first reader had already buffered
ahead and desyncs the stream position — always keep one buffered reader alive
and pass `&mut` to it each time.

**`BsaArchive::open` does not use `resolve_compressed_sizes`.** It seeks
directly to each entry needing resolution — every compressed entry, plus every
uncompressed entry too when file names are embedded — and reads its size
independently (the 4-byte original-size header for a compressed entry; just
the embedded name's length for an uncompressed one), which is simpler and
tolerates things the forward-only resolver can't: two entries sharing one data
block, and a truncated final block. Use `resolve_compressed_sizes` (or
`parse_directory_with_sizes`) only when you genuinely have no `Seek`, e.g.
decompressing straight out of a zip or solid 7z entry.

## Name-only listing

`list_entry_paths`, `list_entry_paths_with_prefix`, and
`list_entry_paths_in_folder` are the fast path when only entry paths are
needed: they read just the header and file index (via `parse_directory`) and
never touch a single data block, so sizes are not available from them -- use
`BsaArchive::open` if you need sizes too.

`list_entry_paths_with_prefix` is a plain case-insensitive `starts_with` on
the full path string, so it over-matches at folder boundaries -- a prefix of
`"textures"` also matches `"texturesfoo\x.dds"`. To filter by folder, either
end the prefix with a separator (`"textures\\"` or `"textures/"`), or use
`list_entry_paths_in_folder`, which compares whole folder components and does
not have this over-match problem.

All three return paths lowercased, with backslash separators, in on-disk
record order, and **do not deduplicate**: if the archive's directory lists
the same path twice, it appears twice in the result. `BsaArchive::open` does
collapse such duplicates, since its `entries` map is a `HashMap` keyed by
path.
