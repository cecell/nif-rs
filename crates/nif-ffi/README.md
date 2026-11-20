# nif-ffi

C ABI static library over `nif-header` for the C++ plugin editor (skqeedit).
Contract: `include/nif_api.h` (hand-written, committed) + the exports in
`src/lib.rs`. Request: `docs/render/343-nif-library-requests.md`.

Batch A = `nif_inspect`, `nif_free`, `nif_version`. `nif_replace_strings` is
Batch C (return code 7 `NIF_ERR_REFUSED` and the allocator are already
designed for it). `EXTRA_DATA` / `COLLISION` flag bits are reserved for Batch B.

## Build and link

`cargo build --release -p nif-ffi` -> `.cargo-target/release/nif_ffi.lib`.
Offline: the only dependencies are `nif-header` and `serde_json` (both already
in `Cargo.lock`); no `build.rs`.

Size: the workspace `release` profile keeps line-table debug info, which makes
the `.lib` ~14 MB. A consumer that does not want it builds with the debug info
off, without touching the workspace profile, e.g. from CMake:

```cmake
add_custom_command(
  OUTPUT  ${NIF_FFI_LIB}
  COMMAND ${CMAKE_COMMAND} -E env CARGO_PROFILE_RELEASE_DEBUG=0
          cargo build --release -p nif-ffi --target-dir ${CMAKE_BINARY_DIR}/nif-ffi-target
  WORKING_DIRECTORY ${SKQE_REPO}/skyrim-db-builder)
```

(A separate `--target-dir` keeps it from invalidating the workspace's own
release artifacts.) Measured 2026-11-20: 14,530,270 bytes with the workspace
profile. The `CARGO_PROFILE_RELEASE_DEBUG=0` size is NOT measured yet (the
agent sandbox that built this could neither pass `--config` nor keep an
environment variable between commands). The linker drops unreferenced code
either way; what ends up in the exe is a small fraction of the `.lib`.
Native libraries to link: see `nif_api.h`.

## Behaviour

- Accepts NIF 20.2.0.7, user version 12, BS version **83 (Skyrim LE)** or
  **100 (Skyrim SE)**. Anything else is `NIF_ERR_UNSUPPORTED_FORMAT` with a
  message naming the version triple.
- Damaged input is `NIF_ERR_PARSE`; the message names the block
  (`block 16 (BSDismemberSkinInstance): ...`). Every count read from the file
  is checked against the bytes left before anything is allocated
  (`nif-header`).
- `NIF_ERR_TOO_LARGE`: input over 1 GiB, or a header declaring more than
  100,000 blocks or 100,000 strings (largest real loose mesh: 2,913 blocks).
  Checked before any per-block table is built, so no single allocation is
  more than a small multiple of the input (`tests/fuzz.rs`).
- Out-params: `*out_json` and `*err` are set to NULL on entry. On success
  `*out_json` is set and `*err` stays NULL; on any error `*out_json` stays NULL
  and `*err` (if `err` is not NULL) holds a message. Both are freed with
  `nif_free` only (16-byte size prefix; `nif_free(NULL)` is a no-op).
- Unrequested sections are not computed. Unknown / reserved `what_flags`
  bits -> `NIF_ERR_UNSUPPORTED_FLAGS`.
- **Strings** (names, header string table, texture paths): bytes that are valid
  UTF-8 are taken as UTF-8; anything else is decoded as **Windows-1252**, every
  byte mapping to one character (the five bytes 1252 leaves undefined map to
  U+0081, U+008D, U+008F, U+0090, U+009D). Never U+FFFD, so the original bytes
  are recoverable by the same rule. The JSON is always valid UTF-8.
  (The effect shader `source_texture` is only reported when it is printable
  ASCII: `nif-header` uses that test to recognise the field.)

## JSON (stable key names)

Top level: an object with one key per requested section. Floats are raw f32
values (shortest round-trip text); non-finite -> `null`. The key names in the
blocks below are checked against real output by `tests/sections.rs`
(`readme_schema_matches_output`).

### `header`

```
{ "nif_version": 335544327, "nif_version_hex": "0x14020007",
  "nif_version_string": "20.2.0.7", "user_version": 12, "bs_version": 100,
  "engine": "SE" | "LE", "root_block_type": "BSFadeNode" | null,
  "block_count": N, "block_types": [ "<type name per block index>" ],
  "strings": [ "<header string table, index = position>" ] }
```

### `bounds`

```
{ "aabb": { "min": [x,y,z], "max": [x,y,z] } | null,
  "aabb_visible_only": ... | null,
  "aabb_root_transform_applied": ... | null,
  "shapes":  [ { "block": i, "name": "", "type": "", "hidden": false, "skinned": false,
                 "placement": "", "vertex_count": n, "aabb": {...} } ],
  "skipped": [ { "block": i | null, "name": "", "type": "", "reason": "" } ] }
```

Decisions (deliberate, verified where stated):

1. **Root space.** `aabb` excludes the root node's own transform (block 0 if
   it is a node, else the first node); every node below it is applied. When the
   game or the CK places a model, the root node's local transform is the one the
   reference's position / rotation / scale takes over (render-view had to drop
   it to place meshes correctly), so OBND, which is relative to the reference,
   should not contain it. That argument is not yet checked against CK OBND
   values: `aabb_root_transform_applied` gives the alternative, and for most
   meshes (identity root) the two are equal.
2. **Transform order and rotation convention.** `world = parent * (T * R * S)`,
   applied as `v' = s * (R v) + t` down the chain. The on-disk Matrix33 is used
   **as stored, row-major** (`x' = m0 x + m1 y + m2 z`), whatever nif.xml's
   "column-major" note says. Measured on 2,527 real skinned shapes with rotated
   bones: with this convention `boneWorld * skinToBone` is the same map for all
   of a shape's bones 2,392 times; with the transposed one 4 times
   (`tests/real_meshes.rs`). render-view's static path (`correct_rot`) agrees.
3. **Vertices.** All decoded vertices of a shape, not only those referenced by
   triangles.
4. **`placement`**, how each shape was placed:
   - `node_chain`: unskinned, the parent chain above.
   - `orphan_own_transform`: not reachable from the root through a decoded node
     (e.g. under an undecoded switch node); only its own transform.
   - `skin_weighted`: skinned, the engine's bind pose per vertex:
     `sum_k w_k * boneWorld[i_k] * skinToBone[i_k] * overall * v`, weights
     normalised, bone worlds root-excluded like everything else. Weights come
     from the vertices (SE) or from `NiSkinData`'s per-bone lists (LE). On the
     loose meshes this equals the bone-consistent bind pose in 6,629 of 6,629
     cases where all bones agree. (The shape's own node chain is not used: the
     engine ignores it for a skinned shape.)
   - `skin_bones_agree`: skinned, no vertex weights stored anywhere; every bone
     gives the same bind map, so it is exact.
   - `skin_first_bone_bones_disagree`: as above but the bones disagree (the
     NIF's bone nodes are not in bind pose); the first bone's map is used. Treat
     the box as approximate.
   - `skin_unposed_physics_rig`: the file has a `bhk*Constraint` (books, chains,
     doors): no static bind pose, the stored vertices are the rest shape
     (render-view's rule).
   - `skin_no_skin_data` / `skin_no_bones`: vertices as stored.
5. **Hidden shapes** (Hidden flag on the shape or an ancestor) are *included*
   in `aabb`, flagged `"hidden": true`, and excluded from `aabb_visible_only`.
6. **Skipped reasons:** `no_vertices`, `non_finite_vertices`,
   `particle_system_no_decoded_geometry`, `scene_graph_depth_exceeded`
   (`block` null).

### `textures`

Array, one entry per shape in file (block index) order, no de-duplication:

```
{ "shape_block": i, "shape_name": "", "shape_type": "",
  "shader_block": i | null,
  "shader_block_type": "BSLightingShaderProperty" | "BSEffectShaderProperty" | null,
  "shader_type": <on-disk BSLightingShaderType, lighting shaders only> | null,
  "shader_name": "<shader Name string>",
  "material_path": "<shader_name if it ends .bgsm/.bgem>" | null,
  "texture_set_block": i | null,
  "slots": [ { "slot": 0, "path": "..." } ],
  "effect_source_texture": "..." | null }
```

`slots` lists every slot, empty ones included.

### `strings`

```
{ "header": [ { "index": i, "value": "..." } ],
  "blocks": [ { "block": i, "block_type": "", "field": "", "string_index": i | null, "value": "" } ] }
```

`field`: `name` (node / shape / shader, with its string-table index),
`textures[N]` (texture set slot N, inline, index null), `source_texture`
(effect shader, inline). Only strings the parser decodes are listed (not
extra-data / controller names: Batch B).

### `skin`

Array, one entry per skinned shape:

```
{ "shape_block": i, "shape_name": "", "skin_instance_block": i,
  "skin_instance_type": "", "skeleton_root_block": i | -1,
  "bones": [ { "block": ref, "name": "<node name>" | null } ],
  "partitions": [ { "part_flag": u16, "body_part": u16 } ] | null }
```

`partitions` is set for `BSDismemberSkinInstance` only.

## Tests

`cargo test -p nif-header -p nif-ffi`: `tests/sections.rs` (each section on
synthetic NIFs, FFI surface, header/export drift guard + a case proving it
fires, README schema), `tests/fuzz.rs` (truncations, count bombs, random
flips; a counting global allocator asserts no single allocation over 64 MiB).
`tests/real_meshes.rs` holds the `#[ignore]`d live-data runs:
`cargo test -p nif-ffi --release --test real_meshes -- --ignored --nocapture`
(all loose meshes under `$SKYRIM_DATA_PATH/meshes`; `NIF_SWEEP_LIMIT=N` for a
sample).
