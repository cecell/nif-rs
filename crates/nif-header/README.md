# nif-header

NIF (NetImmerse File) parser for Skyrim LE and Skyrim Special Edition meshes.
Ports `src_nif_handler/nif_parser.py` to Rust. Scope matches the Python
reference: header inspection, block enumeration, `BSTriShape` geometry
extraction, `BSLightingShaderProperty` / `BSShaderTextureSet` material
readout, and skinned-mesh vertex resolution. Unknown block types are kept
verbatim as `NifBlock::Other` so cross-block index references stay valid.

```rust
use std::path::Path;
use nif_header::{NifFile, NifBlock};

let nif = NifFile::from_file(Path::new("armor.nif"))?;
println!("version={:#x} blocks={}", nif.version, nif.blocks.len());
for shape in nif.shapes() {
    println!("{}: {} verts / {} tris", shape.name, shape.verts.len(), shape.tris.len());
}
# Ok::<(), nif_header::NifError>(())
```

Supported NIF header flavours: Skyrim LE (`user_version_2 = 83`) and
Skyrim SE (`user_version_2 = 100`). (`130` is Fallout 4; corrected 2026-11-19,
the old text had LE=100 / SE=130.)

The crate name `nif-header` is a historical misnomer — the crate now
decodes full block bodies, not just headers. Renaming would ripple
through every dependent's `Cargo.toml`, so the name is kept until the
coordinator decides to rename workspace-wide.
