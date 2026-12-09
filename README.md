# nif-rs

Rust crates for reading and editing Skyrim Special Edition NIF files, plus a C ABI
static library over them.

| crate | what it is |
|---|---|
| `binary-io` | little-endian binary read/write helpers |
| `nif-header` | NIF parser and editor |
| `nif-ffi` | C ABI `staticlib` + `rlib` over `nif-header`; contract in `crates/nif-ffi/include/nif_api.h` (`nif_inspect`, `nif_replace_strings`, `nif_intersect`, `nif_vbo`, `nif_free`, `nif_version`) |
| `bsa-reader` | BSA archive reader; used only by `nif-ffi`'s ignored real-asset tests |

Imported from modding_suite `skyrim-db-builder/crates` at commit `56f2c5e`, with history.

## Build

    cargo build --release --locked -p nif-ffi
    cargo test --locked

Windows builds for the C++ consumer use a static CRT:
`RUSTFLAGS=-C target-feature=+crt-static`, target `x86_64-pc-windows-msvc`.

The tests marked `#[ignore]` read a real Skyrim installation; run them with
`cargo test -- --ignored` and `SKYRIM_DATA_PATH` set to the game's `Data` folder.

## License

GPL-3.0. See `LICENSE`.
