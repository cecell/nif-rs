# nif-ffi

C ABI static library over `nif-header` for the C++ plugin editor (skqeedit).
Contract: `include/nif_api.h` (hand-written, committed) + the exports in
`src/lib.rs`. Request: `docs/render/343-nif-library-requests.md`.

Batch A = `nif_inspect`, `nif_free`, `nif_version`. `nif_replace_strings` is
Batch C (return code 7 `NIF_ERR_REFUSED` and the allocator are already
designed for it). `EXTRA_DATA` / `COLLISION` flag bits are reserved for Batch B.

Build: `cargo build --release -p nif-ffi` -> `.cargo-target/release/nif_ffi.lib`.

## Behaviour

- Accepts NIF 20.2.0.7, user version 12, BS version **83 (Skyrim LE)** or
  **100 (Skyrim SE)**. Anything else is `NIF_ERR_UNSUPPORTED_FORMAT` with a
  message naming the version triple.
- Damaged input is `NIF_ERR_PARSE`. Every count read from the file is checked
  against the bytes left before anything is allocated (`nif-header` parser).
- Allocations returned to the caller carry a 16-byte size prefix; free them
  with `nif_free` only.
- Unrequested sections are not computed. Unknown / reserved `what_flags`
  bits -> `NIF_ERR_UNSUPPORTED_FLAGS`.

## JSON (stable key names)

Top level: an object with one key per requested section.
All floats are raw f32 values (shortest round-trip text). Non-finite -> `null`.

### `header` (NIF_WHAT_HEADER)

```
{ "nif_version": 335544327, "nif_version_hex": "0x14020007",
  "nif_version_string": "20.2.0.7", "user_version": 12, "bs_version": 100,
  "engine": "SE" | "LE", "root_block_type": "BSFadeNode" | null,
  "block_count": N, "block_types": [ <type name per block index> ],
  "strings": [ <header string table, index = position> ] }
```

### `bounds` (NIF_WHAT_BOUNDS)

```
{ "aabb": {"min":[x,y,z],"max":[x,y,z]} | null,           // all shapes, root transform NOT applied
  "aabb_visible_only": ... | null,                       // same, hidden shapes excluded
  "aabb_root_transform_applied": ... | null,             // same as aabb but the root node's own transform applied too
  "shapes":  [ {block,name,type,hidden,skinned,placement,vertex_count,aabb} ],
  "skipped": [ {block,name,type,reason} ] }
```

Decisions (documented, deliberate):

1. **Root space.** The root node (block 0 if it is a node, else the first node)
   is the placement anchor and its own transform is *not* applied (render-view
   learned the game does the same). Every node below it is applied: translation,
   rotation, uniform scale, down the parent chain. `aabb_root_transform_applied`
   is provided for callers that want it included.
2. **Rotation convention.** `nif-header` returns the on-disk Matrix33 in file
   order (row-major); it is applied as `v' = scale * (R * v) + t` with
   `R` row-major (`x' = m0*x + m1*y + m2*z`).
3. **Vertices.** All decoded vertices of a shape, not only those referenced by
   triangles. `placement` says how the shape was placed:
   - `node_chain` — unskinned, parent chain (above).
   - `skin_bind_offset` — skinned; `NifFile::skin_bind_offset(shape)` (inverse of
     the `NiSkinData` overall transform when it has a real translation, else the
     "NPC Head" bone node). The shape's own node chain is **not** applied, and no
     per-bone posing is done (verts are in skin/bind space).
   - `identity_no_bind_offset` — skinned but `skin_bind_offset` is `None`; verts as stored.
   - `orphan_own_transform` — not reachable from the root through a decoded node
     (e.g. under a `NiSwitchNode`); only its own transform is applied.
4. **Hidden shapes** (NiAVObject Hidden flag on the shape or an ancestor node)
   are *included* in `aabb`, flagged `hidden: true`, and excluded from
   `aabb_visible_only`.
5. **Skipped reasons:** `no_vertices` (e.g. geometry not decoded), `non_finite_vertices`,
   `particle_system_no_decoded_geometry`, `scene_graph_depth_exceeded`.
6. Known limit: `BSTriShape` shapes whose geometry the parser cannot decode and
   `NiSwitchNode`-style containers are not walked; LE (bs 83) `NiSkinPartition`
   is not decoded by `nif-header`, so LE skinned shapes that keep their vertices
   only in a partition are `no_vertices`.

### `textures` (NIF_WHAT_TEXTURES)

Array, one entry per shape in file (block index) order, no de-duplication:

```
{ "shape_block","shape_name","shape_type",
  "shader_block": idx|null, "shader_block_type": "BSLightingShaderProperty"|"BSEffectShaderProperty"|null,
  "shader_type": <on-disk BSLightingShaderType u32>|null,
  "shader_name": "<real shader Name string>", "material_path": "<name>" if it ends .bgsm/.bgem else null,
  "texture_set_block": idx|null,
  "slots": [ {"slot": 0, "path": "..."}, ... ],           // all slots, empty ones included
  "effect_source_texture": "..."|null }
```

### `strings` (NIF_WHAT_STRINGS)

```
{ "header": [ {"index": i, "value": "..."} ],
  "blocks": [ {"block","block_type","field","string_index": i|null,"value"} ] }
```

`field`: `name` (node/shape/shader, with its string-table index), `textures[N]`
(texture set slot N, inline string, index null), `source_texture` (effect shader,
inline). Only strings the parser decodes are listed (not extra-data / controller
names — Batch B).

### `skin` (NIF_WHAT_SKIN)

Array, one entry per skinned shape:

```
{ "shape_block","shape_name","skin_instance_block","skin_instance_type",
  "skeleton_root_block": idx|-1,
  "bones": [ {"block": ref, "name": "<node name>"|null} ],
  "partitions": [ {"part_flag": u16, "body_part": u16} ] | null }   // BSDismemberSkinInstance only
```

## Tests

`cargo test -p nif-header -p nif-ffi`:
`tests/sections.rs` (each section on synthetic NIFs, FFI surface, header/export
drift guard + a case proving it fires), `tests/fuzz.rs` (truncations, count
bombs, random flips; counting allocator asserts no allocation over 64 MiB),
and an `#[ignore]`d sweep of ~500 loose meshes from `$SKYRIM_DATA_PATH`:
`cargo test -p nif-ffi --release --test sections -- --ignored real_meshes --nocapture`.
