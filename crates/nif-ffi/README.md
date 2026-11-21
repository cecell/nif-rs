# nif-ffi

C ABI static library over `nif-header` for the C++ plugin editor (skqeedit).
Contract: `include/nif_api.h` (hand-written, committed) + the exports in
`src/lib.rs`. Request: `docs/render/343-nif-library-requests.md`.

Batch A = `nif_inspect`, `nif_free`, `nif_version`. Batch B (version 1.1.0)
adds the `EXTRA_DATA` and `COLLISION` sections (flag bits 0x20 / 0x40).
Batch C (version 1.2.0) adds `nif_replace_strings` (see below) and return codes
8 `NIF_ERR_NOT_REPRESENTABLE` and 9 `NIF_ERR_INVALID_MAP`.

Batch E (version 1.4.0): `BSLODTriShape` decoded; a shape-like block the library
does not decode is reported in `bounds.skipped` ("unsupported shape type T");
`effect_greyscale_texture` in TEXTURES; `bhkBreakableConstraint` (with its
threshold), `bhkBallSocketConstraintChain`, `bhkSimpleShapePhantom` (new
`collision.phantoms`), `bhkPlaneShape` and degenerate convex hulls decoded /
reported; the /MT build recipe below.

Batch F (version 1.5.0): every NiNode descendant that occurs in Skyrim is decoded
as a node (new: `NiSwitchNode`, `NiLODNode`, `NiSortAdjustNode`, `BSRangeNode`,
`BSDistantObjectInstancedNode` prefix, and the legacy `NiBone`,
`NiCollisionSwitch`, `AvoidNode`, `RootCollisionNode`, `NiBSAnimationNode`,
`NiBSParticleNode`, `JPSJigsawNode`), each tail checked to end exactly at the
block end (`nif_header::NodeTail`, via `NifFile::object_links`). Vanilla
`orphan_own_transform` went 611 shapes / 159 meshes -> 3 shapes / 1 mesh
(`effects\dragoncrash\fxdragoncrashfurrow01.nif`: three `NewRoot` nodes that
nothing references, a genuinely detached subtree). `bounds.switch_nodes` lists
each switch / LOD node (keys in the schema below; decision 9). A NiNode
descendant not decoded (`FxWidget`, `FxButton`, `FxRadioButton`, `NiRoomGroup`,
`NiWall`, `NiRoom`, `CsNiNode`; none in vanilla) is reported in `bounds.skipped`
as "unsupported node type T". Boxes of 12 vanilla meshes change (shapes under a
switch node now get the node chain).

Batch F review (Opus, 2026-11-20):
1. **A tail that does not end exactly no longer costs the node its links.**
   The first draft returned an error for the whole `ObjectLinks`, which
   `NifFile` turns into `None` -- so a node with one stray byte silently lost
   its extra-data list, controller and COLLISION ref too (before 1.5.0 only
   `BSValueNode` was checked; every node type now is). Now only the tail is
   dropped, `ObjectLinks::node_tail_error` says why, and BOUNDS reports
   `node_tail_not_decoded: <why>` in `skipped`; the children are still placed.
   (The draft's own `nif-header` unit test failed on exactly this.)
2. `BSDistantObjectInstancedNode` (Fallout 76 only) was accepted with its
   tail unread; it is now refused as `node_tail_not_decoded` (children placed).
3. `NiRangeLODData` is decoded (`nif_header::extra_data::parse_range_lod_data`,
   `NifFile::lod_ranges`; LOD center + `[near, far]` per level, exact end) and
   reported as `lod_center` / `lod_ranges`. **No `NiLODNode` occurs in vanilla or
   in the 64,777 loose meshes**: the LOD path is verified on synthetic data only.
4. `shapes[].active_branch` and `aabb_active_branch_only` (decision 9).
5. Measured (vanilla BSAs 22,047 meshes, loose 64,777): 0 node tails fail the
   exact-end check AND their values are plausible (a 6-byte switch tail would
   also end exactly as u32 flags + u16 index): every switch `Index` is below the
   child count, switch flags are 0 / 1 / 3, culling 0 / 1, billboard mode 0-5,
   range min <= max; one mod mesh has a multibound ref to a shader block (damaged
   ref). Types never seen in either corpus, so their tails are synthetic-only:
   `NiLODNode`, `BSRangeNode`, `BSDebrisNode`, `NiSortAdjustNode` and the legacy
   types. Every formerly orphaned shape now on the node chain (489 vanilla,
   1,252 loose) equals an independent transform walk written in the test.
6. **Textures order unchanged, measured**: `tests/textures_dump.rs` dumped the
   TEXTURES section of all 22,047 vanilla meshes with the base commit's code
   (1.4.0) and with 1.5.0: byte-identical.
7. The 18 loose orphan shapes (17 meshes) are not decode gaps: 13 shape-as-root
   files (block 0 is the shape, no node above it), 2 shapes under detached
   `NiBillboardNode`s (`ddlust\clutter\torchpermanentblue.nif`), 2
   `BSLODTriShape`s no node lists (`Hunterborn\ingredients\RWSCowEye*.nif`), 1
   emitter mesh only an `NiPSysMeshEmitter` references (`summonhollowjack2.nif`).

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

**C runtime (1.4.0): /MD by default, /MT on request.** A plain build asks for
the dynamic CRT (`/defaultlib:msvcrt`). A consumer that links /MT builds the
library as a static-CRT build, which asks for `libcmt`:

```
RUSTFLAGS=-C target-feature=+crt-static   (or CARGO_ENCODED_RUSTFLAGS)
cargo build --release -p nif-ffi --target-dir <its own dir>
```

or, permanently, in the CONSUMER's own `.cargo/config.toml`:

```toml
[target.x86_64-pc-windows-msvc]
rustflags = ["-C", "target-feature=+crt-static"]
```

(this repo carries no such config; `RUSTFLAGS` in the environment replaces
config rustflags, it does not add to them). Use a separate target dir per
flavour: the two do not share artifacts and cargo would rebuild everything on
every switch. `tests/c_smoke/build_and_run.bat mt` does exactly this (target
dir `<target>-mt`, smoke.cpp `/MT`) and then checks with `dumpbin /dependents`
that the exe imports no dynamic CRT DLL. **Status (2026-11-20, render session):
both `build_and_run.bat` and `build_and_run.bat mt` PASS** (MSVC 14.44, launched
from Git Bash). Measured `--print native-static-libs`:
`/MD`: `kernel32.lib ntdll.lib userenv.lib ws2_32.lib dbghelp.lib /defaultlib:msvcrt`;
`/MT` (crt-static): `kernel32.lib ntdll.lib userenv.lib ws2_32.lib dbghelp.lib /defaultlib:libcmt`. (The review fixed a
cmd delayed-expansion bug in the first `mt` draft: `CARGO_TARGET_DIR` was set
inside a `( )` block from `%TD%`, which expands when the block is parsed, so
cargo built into the /MD target dir while `cl` linked from `<target>-mt`.) Mixing a /MT exe with
the /MD library works (nothing but plain bytes and `nif_free` crosses the
boundary) but links both CRTs; matching them is cleaner.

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
- Unrequested sections are not computed. Unknown `what_flags` bits (anything
  above 0x7F) -> `NIF_ERR_UNSUPPORTED_FLAGS`.
- **Strings** (names, header string table, texture paths): bytes that are valid
  UTF-8 are taken as UTF-8; anything else is decoded as **Windows-1252**, every
  byte mapping to one character (the five bytes 1252 leaves undefined map to
  U+0081, U+008D, U+008F, U+0090, U+009D). Never U+FFFD, so the original bytes
  are recoverable by the same rule. The JSON is always valid UTF-8.
  (In TEXTURES the effect shader's `source_texture` is only reported when it
  is printable ASCII: `nif-header` uses that test to recognise the field. The
  STRINGS section also lists it, from the structural walk, when that walk
  verifies and the decoder did not read it.)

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
  "switch_nodes": [ { "block": i, "name": "", "type": "NiSwitchNode" | "NiLODNode",
                      "children": [ i ], "active_index": n, "active_child": i | null,
                      "switch_flags": n, "lod_data_ref": i | null,
                      "lod_data_type": "NiRangeLODData" | null,
                      "lod_center": [x,y,z] | null, "lod_ranges": [ [near, far] ] | null } ],
  "aabb_visible_only": ... | null,
  "aabb_root_transform_applied": ... | null,
  "aabb_active_branch_only": ... | null,
  "shapes":  [ { "block": i, "name": "", "type": "", "hidden": false, "active_branch": true,
                 "skinned": false, "placement": "", "vertex_count": n, "aabb": {...} } ],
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
     (an unreferenced node subtree, or a parent of an undecoded node type); only its
     own transform.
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
   (`block` null), and (1.4.0) `unsupported shape type <T>` for a block whose
   type derives from NiGeometry / BSTriShape in nif.xml and is not decoded
   (`NiParticles`, `NiAutoNormalParticles`, `NiParticleMeshes`,
   `NiMeshParticleSystem`, `NiRotatingParticles`, `NiClod`, `NiLines`,
   `NiScreenElements`, `BSSegmentedTriShape`). A shape-like block is never
   silently absent: it is in `shapes` or in `skipped`. The lists are
   `nif_ffi::inspect::HANDLED_SHAPE_TYPES` / `UNSUPPORTED_SHAPE_TYPES`;
   `tests/batch_e.rs::corpus_sweep_all_sections` derives the family from nif.xml
   and asserts every type seen is in one of them and every such block is covered.
7. **BSLODTriShape** (1.4.0) is `NiTriShape` + three LOD sizes (nif.xml); its
   geometry is in its `NiTriShapeData`. Decoded like `NiTriShape` for
   bounds / textures / strings / vbo / intersect. The LOD sizes are not exposed.
8. **Known data: non-finite vertices.** 4 vanilla meshes
   (`meshes\effects\irkngthandpipeexplosion.nif`,
   `meshes\magic\explosionatronachstormattack.nif`, `explosionilusiondark01.nif`,
   `meshes\magic\tg08irkngthandmercershockwave.nif`) report `non_finite_vertices`.
   Real data, not a decode misalignment: each has one `BSTriShape`
   `lightRays:0` (297 vertices) whose EVERY vertex position is NaN. Read by hand
   from the file bytes (review, hex dump, no decoder involved) in
   `irkngthandpipeexplosion.nif`, block #143 at file offset 0x3738: bounding
   sphere centre NaN NaN NaN (0x3780), vertex desc `0x0003B00007650408` (0x379C:
   32 bytes per vertex; vertex, UV, normal, tangent, colours; SSE positions are
   always f32), 384 triangles, 297 vertices, data size 0x2E20 = 297 * 32 + 384 * 6
   exactly, so the vertex stride is not in doubt. Vertex 0 at 0x37AC is
   `00 00 c0 ff` x 3 (`ffc00000`, quiet NaN) followed by a finite bitangent X,
   half-float UV (`4b3a c53a`), normal / tangent bytes and colour; vertex 1 at
   0x37CC the same. Its parent NiNode (name index 7, a controller, file offset
   0x3700) has an all-NaN rotation (`00 00 c0 ff` x 9, then scale 1.0) -- that
   is the "first NaN run" in the file, NOT the vertex data. The other shapes of
   those meshes decode finite. The shape is skipped; presumably the game only
   shows it through its animated parent.
9. **Switch / LOD nodes (1.5.0).** `aabb` (and VBO / INTERSECT) include EVERY
   child of an `NiSwitchNode` / `NiLODNode`, although the engine draws one at a
   time. Reason: in Skyrim these are flora (158 vanilla meshes, all
   `NiSwitchNode` with two children, e.g. `plants\floracabbage01.nif`,
   `landscape\plants\treepineforeststump02amshrm.nif`: presumably the
   unharvested / harvested states; Index 0 in the three checked by hand), and a
   reference's bound should hold whichever state it is in; the union is the
   conservative box. What the CK itself uses
   for OBND is NOT verified (no CK OBND has been compared); a consumer wanting
   only the shown child reads `aabb_active_branch_only` and `active_branch`.
   The shown child (`active_child`, a block index) is the switch `Index`; for an
   `NiLODNode` it is LOD0 = the level with the smallest near extent in its
   `NiRangeLODData` (the most detailed one, shown closest), falling back to
   `Index` when that data is missing, of another type (`NiScreenLODData`), or
   does not have one level per child. Nested switches compose: a shape is on the
   active branch only if every switch above it selects it. Measured: the two
   boxes differ in 71 of the 158 vanilla switch meshes. Shapes no switch is
   above are always `active_branch: true`. Skipped reasons added:
   `node_tail_not_decoded: ...` (node block) and `lod_data_not_decoded: ...`
   (the `NiRangeLODData` block).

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
  "effect_source_texture": "..." | null,
  "effect_greyscale_texture": "..." | null }
```

`slots` lists every slot, empty ones included. `effect_greyscale_texture`
(1.4.0) is the effect shader's Greyscale Texture (found by the structural
walk). Same convention as `effect_source_texture`: null for a lighting
shader, when the shader does not walk, AND when the effect shader's slot is
empty (a 1.4.0 review change: the first draft reported `""` for an empty slot
while `effect_source_texture` reports null for one). It is also in `vbo_layout` shapes' `textures`.
Shapes of type `BSLODTriShape` (1.4.0) are listed like any other.

### `strings`

```
{ "header": [ { "index": i, "value": "..." } ],
  "blocks": [ { "block": i, "block_type": "", "field": "", "string_index": i | null, "value": "" } ] }
```

`field`: `name` (node / shape / shader / extra-data block, with its
string-table index), `textures[N]` (texture set slot N, inline, index null),
`source_texture` (effect shader or `BSSkyShaderProperty`, inline),
`greyscale_texture` (effect shader, inline), `string_data` (`NiStringExtraData`
value, index), `behavior_graph_file` (`BSBehaviorGraphExtraData`, index),
`strings[N]` (`NiStringsExtraData`, inline, index null), `objects[N].name`
(`NiDefaultAVObjectPalette` object N's name, inline -- a copy of a node name),
`text_keys[N]` (`NiTextKeyExtraData` key N's text, index), `bone_lod[N].name`
(`BSBoneLODExtraData` bone name, index). Controller names are not listed.
Every inline string `nif_replace_strings` can rewrite is listed, empty ones
included (1.2.0 added `greyscale_texture`, the sky shader texture,
`objects[N].name`, and an effect `source_texture` the decoder could not read).

### `skin`

Array, one entry per skinned shape:

```
{ "shape_block": i, "shape_name": "", "skin_instance_block": i,
  "skin_instance_type": "", "skeleton_root_block": i | -1,
  "bones": [ { "block": ref, "name": "<node name>" | null } ],
  "partitions": [ { "part_flag": u16, "body_part": u16 } ] | null }
```

`partitions` is set for `BSDismemberSkinInstance` only.

### `extra_data`

Every extra-data block (`NiStringExtraData`, `NiIntegerExtraData`, `BSXFlags`,
`NiBooleanExtraData`, `NiFloatExtraData`, `NiStringsExtraData`, `BSInvMarker`,
`BSBound`, `BSFurnitureMarker[Node]`, `BSBehaviorGraphExtraData`,
`NiTextKeyExtraData`, `BSBoneLODExtraData`, `BSDecalPlacementVectorExtraData`,
`NiBinaryExtraData`, `BSDistantObjectLargeRefExtraData`, `BSClothExtraData`,
and any block a node / shape names in its extra-data list;
other types are `kind: "unknown"` with their size), then convenience lists. The
`payload` object has a `kind` and the keys of that kind (one line per kind):

```
{ "blocks": [ { "block": i, "type": "", "name": "", "name_index": i | null,
                "owners": [ <node / shape block indices whose extra-data list names it> ],
                "payload": { "kind": "bsx_flags", "flags": n, "flag_names": [ "Havok" ] }
                         | { "kind": "integer", "value": n } | { "kind": "boolean", "value": true }
                         | { "kind": "float", "value": 0.0 }
                         | { "kind": "string", "string_index": i, "value": "" }
                         | { "kind": "strings", "values": [ "" ] }
                         | { "kind": "inv_marker", "rotation": [x,y,z], "zoom": 1.0 }
                         | { "kind": "bound", "center": [x,y,z], "half_extents": [x,y,z] }
                         | { "kind": "furniture_marker", "positions": [ <furniture position, below> ] }
                         | { "kind": "behavior_graph", "file": "", "file_index": i, "controls_base_skeleton": false }
                         | { "kind": "text_keys", "keys": [ { "time": 0.0, "string_index": i | null, "value": "" } ] }
                         | { "kind": "bone_lod", "bones": [ { "distance": n, "name_index": i | null, "name": "" } ] }
                         | { "kind": "decal_placement", "value": 0.0, "vector_counts": [ n ] }
                         | { "kind": "binary", "data_len": n } | { "kind": "large_ref", "large_ref": false }
                         | { "kind": "cloth", "byte_len": n } | { "kind": "unknown", "byte_len": n },
                "error": null | "<decode failure>" } ],
  "objects": [ { "block": i, "name": "", "type": "", "extra_data_refs": [ i ] } ],
  "addon_nodes": [ { "block": i, "name": "", "type": "BSValueNode", "value": n, "flags": n } ],
  "furniture_markers": [ { "block": i, "index": k, "position": [x,y,z], "heading": 0.0,
                           "animation_type": n, "animation_type_name": "Sit",
                           "entry_points": n, "entry_point_names": [ "Front" ] } ] }
```

A furniture position inside `payload.positions` has the same keys as a
`furniture_markers` entry except `block` / `index`.

Facts and decisions:

1. **Layouts** are `nif.xml`; LE (83) and SE (100) are identical for every block
   here (`BS_GT_FO3` is `bsver > 34`): a furniture position is
   `offset (3 floats), heading (float, radians about z), animation type (u16: 1 Sit,
   2 Sleep, 4 Lean), entry points (u16 bits: 0 Front, 1 Behind, 2 Right, 3 Left,
   4 Up)`. `BSInvMarker` rotation is the three raw shorts (`4712` is 4.712).
2. **Addon nodes** are `BSValueNode`s: `value` is the addon-node index an
   `ADDN` record uses; `flags` bit 0 BillboardWorldZ, bit 1 UsePlayerAdjust. Every
   `BSValueNode` is listed with its block index, name and type.
3. **Owners.** `owners` / `objects` come from the `NiObjectNET` extra-data list
   of each node / shape block (`nif-header` now keeps them:
   `NifFile::object_links`). Extra data nothing names has `owners: []`.
4. `BSClothExtraData` is opaque: only `byte_len` (the whole block body) is given.
   `NiBinaryExtraData` gives only `data_len`; `BSDecalPlacementVectorExtraData`
   gives its float and the point count of each vector block (not the points).
5. Never fatal: a payload that fails to decode is `kind: "unknown"` with `error`.
   **Every decoded kind must end exactly at the block end** -- bytes left over
   are an `error`, not a success -- so the real-mesh sweep (no `error` on any
   loose mesh) is a layout proof for each type it met.
6. `NiTextKeyExtraData` keys are `Key<string>` with linear interpolation:
   `time` (seconds) + a string-table index per key.

### `collision`

Havok collision, decoded by `nif-header` (`nif_header::collision`, moved from
`occluder-solver`; triangles in NIF-root space, Skyrim units,
`HAVOK_TO_UNITS = 69.99125`; `occluder-solver` keeps its own results by placing
objects by the target pointer, see decision 2):

```
{ "aabb": { "min": [x,y,z], "max": [x,y,z] } | null,
  "aabb_root_transform_applied": ... | null,
  "aabb_solid_only": ... | null,
  "triangle_count": n,
  "objects": [ { "block": i, "type": "bhkCollisionObject",
                 "owner_block": i | null, "owner_name": "" | null,
                 "target_block": i | null, "target_name": "",
                 "owner_matches_target": true | false | null,
                 "body": null | { "block": i, "type": "bhkRigidBodyT", "layer": n, "layer_name": "STATIC",
                                  "filter_flags": n, "biped_part": n, "mopp_scaled": false,
                                  "no_collision": false, "linked_group": false, "group": n,
                                  "translation_m": [x,y,z], "rotation_xyzw": [x,y,z,w],
                                  "applies_transform": true,
                                  "motion_type": n | null, "motion_type_name": "" | null,
                                  "quality": n | null, "quality_name": "" | null,
                                  "mass": 0.0 | null, "friction": 0.0 | null, "restitution": 0.0 | null,
                                  "linear_damping": 0.0 | null, "angular_damping": 0.0 | null,
                                  "constraint_refs": [ i ] | null, "body_flags": n | null },
                 "solid": true,
                 "shape_tree": null | { "block": i, "type": "", "decoded": true, "material": n | null,
                                        "triangle_count": n, "note": null | "", "children": [ ... ] },
                 "triangle_count": n,
                 "aabb": ... | null, "aabb_root_transform_applied": ... | null,
                 "materials": [ { "material": n | null, "material_hex": "0x..." | null, "triangles": n } ],
                 "bad_index_triangles": n, "unsupported": [ "" ] } ],
  "constraints": [ { "block": i, "type": "bhkRagdollConstraint", "entity_a": i | null, "entity_b": i | null,
                     "priority": n | null, "wrapped_type": n | null,
                     "threshold": 0.0 | null, "remove_when_broken": false | null,
                     "chained_entities": [ i ] | null, "error": null | "" } ],
  "phantoms": [ { "block": i, "type": "bhkSimpleShapePhantom", "shape": i | null,
                  "layer": n | null, "layer_name": "" | null, "filter_flags": n | null,
                  "group": n | null, "broad_phase": n | null,
                  "transform": [ 16 floats ] | null, "error": null | "" } ],
  "unknown_blocks": [ { "block": i, "type": "" } ] }
```

Decisions:

1. **Frame.** Same convention as `bounds`: root-space with the root node's own
   transform excluded (`aabb`), and with it applied (`aabb_root_transform_applied`,
   the root being block 0 if a node, else the first node). Per object:
   `world(owner node) * [body translation / rotation if bhkRigidBodyT] *
   [wrappers] * (metres * 69.99125)`. `aabb_solid_only` covers only bodies on
   layer 1 / 2 (Static, AnimStatic).
2. **Owner vs target.** `owner_block` is the node / shape whose `NiAVObject`
   collision ref names the object (the parser now keeps that ref); it places
   the object. `target_block` is the object's own back-pointer. They agree except
   for 351 of 26,293 collision objects in 64,749 loose meshes (a target left on
   `Scene Root` while a child holds the ref, a stale target). With no owner the
   target is used. **Evidence the owner is right** (review, 2026-11-20): NifSkope
   places a body at `worldTrans()` of the node whose `Collision Object` link names
   it (`src/gl/glnode.cpp`, `Node::transform`), never at the target; and on the
   real data (`nif-header` test `owner_vs_target_placement_against_visible_geometry`)
   of the 308 mismatches where the two placements differ, the owner placement
   lies inside the visible geometry better in 169, the target in 1, 138 tie (the
   remaining 43 place identically either way). `occluder-solver` still places by
   the target (`FrameNode::Target`) to keep its published results; the evidence
   says it should switch.
3. **Materials.** `material` is a `SkyrimHavokMaterial` id (CRC32 of the CK
   material name). Convex / strips / list / transform shapes have one (in
   `shape_tree`, and applied to their triangles); SE compressed meshes give it per
   triangle through the chunk material table (a big triangle's stored word is
   looked up in the same table when it is in range, else reported as stored);
   LE packed strips give it per sub shape (a triangle takes the sub shape that
   holds its first vertex). `materials` counts triangles per id (`null` id = a
   shape type that stores none).
4. **Rigid body.** `layer` / `filter_flags` / `group` are the `HavokFilter`
   (`filter_flags` bits 0-4 biped part, 5 MOPP scaled, 6 no collision, 7 linked
   group). The dynamics fields are `null` only when the block is too short to hold
   them. Every real body ends exactly at the block end (checked by the sweep).
5. **Shapes decoded:** MOPP wrapper, `bhkCompressedMeshShape` (+ data), box,
   sphere, capsule, cylinder, convex vertices (hull of the stored vertices, as
   `occluder-solver` always did), list, convex transform, transform, and LE
   `bhkNiTriStripsShape`, `bhkPackedNiTriStripsShape` (+ `hkPackedNiTriStripsData`),
   `bhkMultiSphereShape`. Only `bhkNiTriStripsShape` occurs in the loose SE meshes
   (12 blocks in 7 objects, vanilla leftovers such as
   `architecture\windhelm\whvalunstrad21.nif`): **its vertices are in NIF units,
   not Havok metres** (measured: scaling by 69.99125 made the collision 70x the
   visual bounds; as stored `clutter\coffins\nordiccoffinstatic03.nif` matches
   its visual box to 1e-5, the others within a few units; NifSkope agrees -- it
   draws this shape at 1/7 under the body's x7, i.e. unscaled), so they are not
   scaled. **No loose mesh (64,749 searched) has `bhkPackedNiTriStripsShape` or
   `bhkMultiSphereShape`**, so their frame is unverified on real data: both are
   treated as Havok metres (x 69.99125) like every other Havok shape, which is
   what `nif.xml` implies (the packed shape's `Scale` / `Radius` are Havok values)
   and what NifSkope does for the packed data (drawn under the body's metre
   scale, no NIF-unit correction). Synthetic tests only.
6. **Unknown shape types** are reported (`decoded: false`, a note, a line in
   `unsupported`) and never fatal; any `bhk*` / `hk*` block type the decoder does
   not recognise is listed in `unknown_blocks`.
   **1.4.0:** `bhkPlaneShape` is decoded (nif.xml: material, 12 unused bytes,
   plane normal, plane constant, AABB half extents, AABB centre; Havok metres).
   The plane is `normal . x + constant = 0` (Havok's hkpPlaneShape stores
   `w = -normal . centre`; fixed in review: the first draft used
   `normal . x = constant`, which mirrors the plane through the origin. The one
   vanilla plane, `slaughterfisheggcluster01_1.nif` #2, has constant
   +0.008418838 and AABB centre z -0.008418838, i.e. exactly `-n . centre`).
   It is reported as the plane CLIPPED to its AABB: a bounded polygon fan
   (Sutherland-Hodgman against the six box faces), emitted with both windings
   because a plane has no thickness; a plane that misses its own box, or has a
   zero / non-finite normal, gives no triangles and a line in `unsupported`.
   **Effect on `occluder-solver` (measured, vanilla BSAs):** Batch E adds
   triangles to exactly ONE solid-layer object, this plane (layer 1 STATIC,
   4 triangles, a flat quad at z -0.589 units); the 3 needle capsules below
   are all on layer WEAPON (not solid), so they do not reach the solid-layer
   input. Pinned by `tests/batch_e_probe.rs` (ignored).
   **Degenerate convex hulls:** the hull of the stored vertices is empty when
   they are coincident or collinear within 1e-5 of their extent. Measured on
   the 3 vanilla meshes (`meshes\weapons\daedric\daedricmace.nif`,
   `1stpersondaedricmace.nif`, `1stpersondaedricwaraxe.nif`): the shape that fails
   is not a box-like 8-point hull (that one, e.g. daedricmace shape #4, hulls
   fine) but a needle, 0.49 m long and ~2e-6 m thick (the 8 points differ by
   ~2e-6 m across), i.e. a segment. Havok collides with it as a segment inflated
   by the shape's convex radius, so that is emitted: a capsule of that radius
   between the two extreme points (a sphere for coincident points), with the
   `shape_tree` node `note` `degenerate hull (8 verts, collinear points):
   emitted as the convex radius shell`. No usable radius (<= 0, NaN) or
   non-finite vertices: still empty, but with a reason in `unsupported`. A
   truly degenerate hull is never silently empty. Only collinear / coincident
   sets take this path: 3 non-collinear points are a flat triangle (fixed in
   review; the first draft sent any set of fewer than 4 points to the capsule
   path, labelled "collinear points"). Non-degenerate hulls are still emitted
   WITHOUT the convex radius (the stored vertices, as before 1.4.0).
7. **Constraints** (ragdoll, hinge, limited hinge, ball-and-socket, malleable,
   breakable, ball-socket chain, prismatic, stiff spring) report the type, the
   two entity refs (rigid body block indices) and the priority; pivots / limits
   are not decoded. A `bhkMalleableConstraint` starts with its own
   `bhkConstraintCInfo` like every constraint; `wrapped_type` is the
   `hkConstraintType` that follows it (fixed in review: Batch B read the type
   first, shifting every field by 4 bytes). **1.4.0:** `bhkBreakableConstraint`
   = CInfo, then `bhkWrappedConstraintData` (`wrapped_type`, the inner CInfo,
   the type's data), then `threshold` (float; larger = harder to break) and
   `remove_when_broken`. The inner data's size follows from `wrapped_type`
   (nif.xml, Skyrim layouts: ball-and-socket 32, hinge 128, limited hinge /
   prismatic 140 + motor, ragdoll 152 + motor, stiff spring 36, malleable
   nested; motor = type byte + 0 / 25 / 18 / 17) and the block must end exactly
   after `remove_when_broken`, else `error` (and no threshold). Measured: the
   vanilla blocks are 77 bytes (stiff spring, threshold 20) and 73 bytes
   (ball-and-socket, threshold 30). `bhkBallSocketConstraintChain` (1.4.0) is
   in `constraints` too: `chained_entities` lists the chain's rigid bodies in
   order, `entity_a` / `entity_b` / `priority` come from its trailing
   `bhkConstraintCInfo`; it must also end exactly. `threshold` /
   `remove_when_broken` / `chained_entities` are null for other types.
   **Phantoms (1.4.0).** `bhkSimpleShapePhantom` (the vanilla skeletons'
   character-controller volumes, nif.xml: shape ref, Havok filter, world-object
   CInfo, 8 unused bytes, Matrix44; 100 bytes, must end exactly) is listed in
   `phantoms`, no longer in `unknown_blocks`. `transform` is the 16 floats in
   file order: Havok column order, floats 0-2 / 4-6 / 8-10 the rotation
   columns, 12-14 the translation in Havok metres. A phantom is NOT turned
   into triangles: it is non-physical, it has no rigid body (its collision
   object still carries the `body ... is bhkSimpleShapePhantom, not a rigid
   body` line in `unsupported`), and `occluder-solver` consumes the triangles.
   Count note for consumers: the library reports one entry per BLOCK; a
   skeleton carries two phantoms, so a per-block count exceeds a per-mesh one.
   Measured on the vanilla BSAs: 185 phantom blocks in 169 meshes (the
   consumer's 169 is meshes), and 6 `bhkBallSocketConstraintChain` blocks in
   5 meshes (`traptripwire01.nif` has two).
8. **Caps.** At most 1,048,576 collision triangles per file (the rest are
   dropped, with a line in `unsupported`), 4,096 vertices per convex hull,
   4,096 shape visits per object and 50,000 per file.

## `nif_replace_strings`

```c
int nif_replace_strings(const uint8_t* buf, size_t len, const char* map_json,
                        uint8_t** out_buf, size_t* out_len,
                        char** out_report_json, char** err);
```

For ESLification: rename the FormID / plugin folder inside FaceGen tint paths
and similar, without disturbing any other byte.

1. **Map.** `map_json` is `{"old string": "new string", ...}` (UTF-8). Match =
   the WHOLE string equals an old string, **ignoring ASCII case** (A-Z only;
   non-ASCII characters must match exactly). The replacement keeps the NEW
   string's case. No substring matching. Rejected (`NIF_ERR_INVALID_MAP`): not
   an object of strings, an empty old string, a NUL in a new string, two old
   strings that differ only in ASCII case but map to different values, over 16 MiB.
2. **What is replaceable** = the locations `nif_inspect`'s `strings` section
   lists as rewritable: every **header string table** entry (so every `name`,
   `string_data`, `behavior_graph_file`, `text_keys[N]`, `bone_lod[N].name`
   field, which only reference the table, change with it; entries nothing
   references are replaced too) and the **SizedStrings inside block bodies**:
   `textures[N]` (BSShaderTextureSet), `source_texture` + `greyscale_texture`
   (BSEffectShaderProperty), `source_texture` (BSSkyShaderProperty), `strings[N]`
   (NiStringsExtraData), `objects[N].name` (NiDefaultAVObjectPalette, so a renamed
   node keeps its animation-palette entry). This is every `SizedString` field
   nif.xml allows in a 20.2.0.7 bs 83/100 file except `NiStringPalette` and the
   Fallout-era `SkyShaderProperty` / `TallGrassShaderProperty`, which are never
   rewritten. Each of those block types is walked field by field per nif.xml and
   must end exactly at its declared size; one that does not is not touched, is
   listed in `skipped_blocks`, and any of its strings the decoders report that a
   map entry matches appears in `refused` (so does an effect-shader source
   texture the decoder only recovered by its heuristic scan). Check
   `skipped_blocks`: a string inside such a block cannot be matched, so a
   match there is invisible. (Measured on vanilla data: see Tests.)
3. **Output.** Every byte outside the changed strings is identical. Rewritten:
   each changed string's `u32` length prefix and bytes; for a header string the
   entry only (the table count is unchanged); the block-size table entry of
   every block whose inline string changed; the header's maximum-string-length
   field (recomputed to the true maximum when the input's was exact; otherwise
   the input's value, raised to the longest string if one now exceeds it -- it
   is never left below the longest string).
   Trailing NULs of a texture slot are kept. Nothing else moves except by the
   length deltas. A map that matches nothing, or whose replacements are byte-identical, returns an
   identical copy with `replaced_count` 0.
4. **Encoding.** NIF strings are byte strings. ASCII is written as is. A new
   string with non-ASCII characters is written as UTF-8 when the string it
   replaces was non-ASCII UTF-8, otherwise as **Windows-1252**;
   a character with no Windows-1252 byte -> `NIF_ERR_NOT_REPRESENTABLE`, nothing
   written. Strings that are not replaced keep their original bytes.
   Non-ASCII matching is exact (only A-Z/a-z fold), so `"Café"` does not match
   `"CAFÉ"`. **Case collapse:** when strings that differ only in ASCII case
   (e.g. `...\FaceTint\Skyrim.esm\...` and `...\facetint\skyrim.esm\...`) all
   match one key, every one becomes the same new string -- that is the
   replacement as requested, and the game does not care about case in paths,
   but the inverse map can no longer tell them apart (see 6).
5. **Refusals** (nothing returned, input untouched): any length that would
   overflow `u32`, an output over 1 GiB, or replacement bytes totalling over
   1 GiB before encoding (`NIF_ERR_REFUSED`); a result that
   does not re-parse; re-inspecting the result does not give the input's
   `strings` list with exactly the requested changes; the block count, types or
   sizes differ from the input's except the changed blocks (by exactly the
   delta); the maximum-length field is not the value of 3 (or is below the
   longest string); the located / refused / skipped strings differ in number;
   bytes outside the changed strings, the block-size table and the
   maximum-length field differ (all `NIF_ERR_REFUSED`, message says which); the
   input is damaged (`NIF_ERR_PARSE`) or LE/SE-unsupported
   (`NIF_ERR_UNSUPPORTED_FORMAT`). A replacement whose bytes would READ BACK as
   different text (Windows-1252 bytes that happen to be valid UTF-8, e.g.
   `"Ã©"`) is refused by the read-back check.
6. **Round trip.** `replace(map)` then `replace(inverse map)` returns the
   original bytes exactly, provided no two strings in the file differ only in
   ASCII case (one old key would then rewrite both) and the input's
   maximum-length field was accurate.

### `replace_report`

```
{ "replaced_count": 0,
  "replacements": [ { "location": { "kind": "header", "index": 0 }, "old": "", "new": "" },
                    { "location": { "kind": "block", "block": 0, "block_type": "", "field": "" },
                      "old": "", "new": "" } ],
  "refused": [ { "location": { "kind": "block", "block": 0, "block_type": "", "field": "" },
                 "value": "", "reason": "" } ],
  "skipped_blocks": [ { "block": 0, "block_type": "", "reason": "" } ],
  "input_len": 0, "output_len": 0 }
```

`skipped_blocks` lists every block of an inline-string type whose layout did
not verify (whether or not the map matched anything in it).

`location.kind` is `header` (with `index` into the header string table) or
`block` (with `block`, `block_type` and the same `field` label as the `strings`
section). A header entry is listed once however many blocks reference it.
`out_report_json` may be NULL. All three out buffers are freed with `nif_free`.

## `nif_intersect` (Batch D, 1.3.0)

```c
int nif_intersect(const uint8_t* a, size_t a_len, const NifPlacement* pa,
                  const uint8_t* b, size_t b_len, const NifPlacement* pb,
                  const char* options_json, char** out_json, char** err);
```

Two meshes, each with a placement (`pos`, `rot` radians x/y/z **as stored in a
plugin REFR `DATA`**, `scale`, 0 = 1.0): do they intersect, and what share of each
volume lies inside the other?

**Rotation convention.** `M = Rx(-x) * Ry(-y) * Rz(-z)` (right-handed `Rk`), i.e.
CommonLibSSE-NG `NiMatrix3::SetEulerAnglesXYZ` (the engine's own); `world = pos +
scale * M * local`. A positive Z angle turns +X toward -Y (clockwise seen from
above, the CK's sign): `rot = (0, 0, pi/2)` puts a mesh that ran along +X along
-Y. The same convention is in occluder-solver `euler.rs`. Evidence that it is
how the GAME builds a reference's world matrix (not only what the NiMatrix3
helper computes): render-view's `model_matrix` (`scene_render.rs`) places REFRs
with `forward_rot(rx, ry, rz).transpose()`, where `forward_rot` is `Rz(z) Ry(y)
Rx(x)` in Skyrim axes (render-view's Y-up remap `(x, y, z) -> (x, z, -y)` is a
proper rotation, so conjugating by it keeps each elementary rotation and angle);
its transpose is exactly `Rx(-x) Ry(-y) Rz(-z)`, and translation / scale compose
as `T * R * S`. That matrix was checked against the director's live game on
2026-08-12 with three anchors no other order satisfies at once (test
`placement_is_inverse_euler`): pure-yaw refs 0009DCFA / 0005ED90 correct only at
`-yaw`, ref 0009DD04 (rx ~180) unchanged, and the tilted ref 00060182 (rx 91.6,
ry -1.1, rz 62.7), wrong under both yaw signs, correct only under the full
transpose. Like the game (render-view, same date: BarLeft01 / DeerSkullHornsStatic)
the root node's own transform is not applied. TES5Edit stores the three floats raw
(`wbVec3Rot`) and carries no matrix, so it neither confirms nor contradicts it. A
caller who would rather not rely on it passes `"matrix"`.

`options_json` (NULL / empty = defaults): `"geometry"`: `"visual"` (default: the
shapes BOUNDS measures, skinned ones in rest pose, minus the categories below),
`"collision"` (nif-header collision triangles of the solid-layer objects; every
object if none is solid) or `"both"`. `"voxel"`: voxel edge in game units (default:
auto, so the smaller mesh spans 64 voxels on its largest axis, coarsened in 1.25x
steps until each mesh's grid is at most 64 M cells; an explicit `voxel` needing more
is refused, `NIF_ERR_TOO_LARGE`). `"matrix": {"a": [9], "b": [9]}`: a row-major 3x3
(`M * v`) that replaces the rotation of that placement. `"solidify"`: `"union"`
(default), `"per_shape"` or `"hybrid"` (below). `"include"`: an array of visual shape
categories to count that are left out by default: `"alpha_blend"` (NiAlphaProperty
blending on, normal or additive; alpha TEST alone is not a category), `"effect_shader"`
(BSEffectShaderProperty: glows, fx planes), `"decal"` (SLSF1 Decal or Dynamic_Decal,
bits 26 / 27), `"hidden"` (own or ancestor Hidden flag), `"editor_marker"` (the CK's
invisible marker shapes). Decals and alpha cards are not volume, and a glass pane
must not make a wall thicker; the notes say how many shapes each category left out.
`"max_tri_pairs"`: cap on exact triangle tests for `surfaces_touch` (default 20 M).
Unknown keys or bad values -> `NIF_ERR_INVALID_OPTIONS`.

Volume is measured by solidifying with ray parity along the three axes (two of three
must say inside, so the small holes real meshes have do not matter). By default all
of a mesh's shapes go into ONE raster (`"union"`, occluder-solver's way): walls split
into open pieces that close together get their volume (a cube of 6 separate plane
shapes is a cube), but where two closed shapes of one mesh overlap, parity cancels
and the shared part is lost. `"per_shape"` (Batch D's original) solidifies each shape
alone and ORs them: no overlap loss, but split walls get no volume and a lone concave
shell can be over-filled. `"hybrid"` ORs both. Measured on 300 loose multi-shape
architecture meshes with solid-layer collision (visual / collision volume, p10 /
median / p90; `real_solidify_modes`): union 0.76 / 1.00 / 1.09, per_shape 0.27 /
0.85 / 1.15, hybrid 0.80 / 1.02 / 1.28 -- union is closest. Both meshes use one voxel
size and one lattice. Meshes with no closed volume (a plane, an open shell) have
volume 0 and a `null` percentage, with a note.

`surfaces_touch` is an exact triangle/triangle test (so shells that cross without
volume still count as intersecting), with a BVH broad phase over the overlap of the
two world AABBs. After `max_tri_pairs` exact tests without finding a crossing it
stops: `surfaces_touch` is then `null`, `surfaces_touch_capped` true, and a note
says so (`intersects` then rests on the volume alone). `tri_pairs_tested` is the
count run. Measured: the largest loose meshes (689k / 558k / 293k / 278k triangles)
against each other or a nested copy resolve in under 0.35 s and 2,300 pairs at most;
an adversarial case where every box overlaps (1,000 slivers x 21,000 triangles)
reaches the 20 M default cap in 3.6 s (release).

### `intersect`

```
{ "geometry": "visual",
  "world_aabb_a": { "min": [0, 0, 0], "max": [0, 0, 0] }, "world_aabb_b": null,
  "intersects": true, "surfaces_touch": true, "surfaces_touch_capped": false,
  "tri_pairs_tested": 0,
  "volume_a": 0.0, "volume_b": 0.0, "overlap_volume": 0.0,
  "pct_a_inside_b": 0.0, "pct_b_inside_a": 0.0,
  "voxel_size": 1.0,
  "error_estimate": { "method": "", "surface_voxels_a": 0, "surface_voxels_b": 0,
                      "surface_voxels_overlap": 0, "volume_voxels_a": 0,
                      "volume_voxels_b": 0, "overlap_voxels": 0,
                      "volume_a_rel_error_pct": 0.0, "volume_b_rel_error_pct": 0.0,
                      "pct_a_inside_b_abs_error": 0.0, "pct_b_inside_a_abs_error": 0.0 },
  "notes": [ "" ],
  "visual": { }, "collision": { } }
```

With `"geometry": "both"` the top level is `{"geometry": "both", "visual": {...},
"collision": {...}}`, each holding the keys above (without `geometry`). Volumes are
game units cubed, percentages 0-100. `error_estimate`: volumes are counted by voxel
centres, so each count is uncertain by about half its boundary layer (set voxels with
a clear 6-neighbour). `volume_a_rel_error_pct = 50 * surface_voxels_a /
volume_voxels_a`; `pct_a_inside_b_abs_error = 50 * (surface_voxels_overlap / n_a +
overlap_voxels * surface_voxels_a / n_a^2)` points (first-order error of
`overlap / n_a`), and likewise for b. It is a CONSERVATIVE bound, not a typical
error. `error_estimate_covers_analytic_errors` checks it against exact volumes (a
192 x 96 sphere pair at two offsets, a 256-gon prism cut in half by a box, cubes
offset by half) at 16 / 32 / 64 voxels across and 4 lattice offsets each: never
exceeded; actual / bound at most 0.22 and usually under 0.05. E.g. two r = 50
spheres 40 apart at 64 voxels across: actual pct error 0.00-0.03 points, bound 3.84;
at 16 across: 0.6-1.4 points, bound 13.8-14.1. If a mesh has no geometry of the
requested kind, `voxel_size` and `error_estimate` are `null`.

## `nif_vbo` (Batch D, 1.3.0)

```c
int nif_vbo(const uint8_t* buf, size_t len, uint32_t flags,
            uint8_t** out_buf, size_t* out_len, char** out_layout_json, char** err);
```

One blob, and per shape an interleaved vertex buffer followed by an index buffer
(u32, or u16 with `NIF_VBO_INDEX_U16`), each 4-byte aligned. Position (f32x3) is
always the first attribute; `NORMAL`, `UV`, `COLOR` (u8x4 RGBA unorm), `TANGENT`,
`BITANGENT` follow in that order when asked for (missing data is filled with
`0 0 1`, `0 0`, white, `1 0 0`, `0 1 0`; the layout says `present`). Placement is
BOUNDS' (node transforms into the mesh's root space, root node's own transform
excluded, skinned shapes in rest pose; normals and tangents are rotated with the
positions). `NIF_VBO_NO_TRANSFORM` keeps shape-local vertices and gives each
unskinned shape's `transform` (and each skinned shape's `skin`, below).
`NIF_VBO_BIND_SKIN` keeps skinned shapes unposed (shape-local), appends
`bone_indices` (u8x4, into `skin.bones`) and `bone_weights` (f32x4) and gives the
bone names, `skin_to_bone` and `bone_world` transforms and the overall skin
transform. Hidden shapes are included with `hidden: true`. Triangles with an
out-of-range index are dropped (`dropped_triangles`).

Attribute facts (checked by `real_vbo_attribute_checks` over 1,000 loose meshes,
4,492 shapes, 18 M direction vectors, 676 k textured triangles, and by unit tests):

1. **Positions** with the default placement give exactly BOUNDS' per-shape `aabb`
   (0 mismatches).
2. **Normals, tangents, bitangents** are rotated by the rotation part only (scale
   ignored) and re-normalised in every space, also shape-local / unposed ones (the
   stored bytes are quantised: up to 1.4% off unit before).
3. **Tangent naming is nif.xml's, i.e. Bethesda's, and it is swapped** relative
   to the usual GPU meaning: the `tangent` attribute follows **+dP/dv** (634 k of
   676 k triangles within |cos| > 0.9, 340 negative) and the `bitangent` attribute
   follows **+dP/du** (575 k, 493 negative). A shader wanting `T = dP/du` uses
   `bitangent`.
4. **UV** is passed through unflipped: the NIF's own convention, `v = 0` at the
   top of the image (Direct3D style). An OpenGL consumer flips `v` itself.
5. **Colour** is RGBA8 in that byte order (BSTriShape bytes as stored; NiTriShape
   floats `* 255`, rounded, clamped).
6. **Indices**: the source triangles are u16 in every Skyrim shape type, so a u16
   index buffer can never overflow; there is nothing to refuse.
7. **Transforms** in the layout (`transform`, `skin_to_bone`, `bone_world`,
   `overall_transform`) apply as `v' = R (s v) + t` with `rotation` row-major
   (`x' = r0 x + r1 y + r2 z`). GPU skinning: `v' = sum_k w_k bone_world[i_k] *
   skin_to_bone[i_k] * overall_transform * v`, weights normalised -- the BOUNDS
   rest-pose convention; `bind_skin_layout_reproduces_the_rest_pose` checks a
   skinning pass written only from the layout against the rest-pose positions with
   non-identity skin transforms.

### `vbo_layout`

```
{ "flags": 0, "blob_len": 0, "skipped": [ "" ],
  "shapes": [ { "name": "", "block": 0, "type": "",
                "vertex_offset": 0, "vertex_count": 0, "stride": 0,
                "attributes": [ { "name": "", "offset": 0, "format": "", "present": true } ],
                "index_offset": 0, "index_count": 0, "index_format": "u32",
                "dropped_triangles": 0, "hidden": false, "skinned": false,
                "placement": "", "space": "root",
                "textures": { "shape_block": 0, "shape_name": "", "shape_type": "",
                              "shader_block": 0, "shader_block_type": "", "shader_type": 0,
                              "shader_name": "", "material_path": "", "texture_set_block": 0,
                              "slots": [ { "slot": 0, "path": "" } ],
                              "effect_source_texture": "",
                              "effect_greyscale_texture": "" },
                "shader": { "block": 0, "type": "", "shader_type": 0, "flags1": 0, "flags2": 0,
                            "uv_offset": [0, 0], "uv_scale": [1, 1] },
                "alpha": { "block": 0, "flags": 0, "threshold": 0 },
                "transform": { "rotation": [0], "translation": [0, 0, 0], "scale": 1.0 },
                "skin": { "overall_transform": { "rotation": [0], "translation": [0, 0, 0], "scale": 1.0 },
                          "bones": [ { "index": 0, "block": 0, "name": "",
                                       "skin_to_bone": null, "bone_world": null } ] } } ] }
```

`textures` is the matching entry of the `textures` section (same keys), `null`
without one. `transform` appears with `NO_TRANSFORM` on unskinned shapes, `skin`
on skinned shapes left in bind space (`BIND_SKIN` or `NO_TRANSFORM`).

## Tests

`cargo test -p nif-header -p nif-ffi -p occluder-solver`:

0. `tests/replace.rs` (`nif_replace_strings`): header strings shorter / longer / same
   length, SizedStrings in texture sets, effect shaders and `NiStringsExtraData` with
   block-size deltas, case-insensitive match keeping the new case, no-op maps,
   trailing NULs and Windows-1252 / UTF-8 strings, the heuristic-effect refusal, every
   refusal code, a damaged-output hook proving the read-back checks fire, replace +
   inverse byte identity over every synthetic mesh, the C ABI and threads. Review
   additions: greyscale / sky / palette strings replaced, a block that does not walk
   to its end refused (`skipped_blocks`), an unrelated byte and the max-length field
   damaged through the tamper hook both refused, the max-length field never below the
   longest string, the allocation bound, and `locate` refusing other formats.
   `tests/fuzz.rs` also feeds random maps to damaged meshes (never a panic; any output
   re-parses). `#[ignore]`d real sweeps in `tests/real_replace.rs`
   (`cargo test -p nif-ffi --release --test real_replace -- --ignored --nocapture`),
   re-run 2026-11-20 on the final code:
   - `real_replace_facegen_sweep`: 9,473 loose FaceGen meshes, 9,415 with a
     facetint path, 9,419 replacements, 0 errors / refusals, STRINGS changed exactly
     as expected, round trip byte-identical (1 skipped as case-ambiguous).
   - `real_replace_facegen_bsa_sweep`: the vanilla FaceGen meshes inside
     `Skyrim - Meshes*.bsa` (read-only, via `bsa-reader`): 3,158 meshes, 3,150
     replacements, 0 errors / refusals / round-trip failures.
     `NIF_REPLACE_ALL_BSAS=1` scans every BSA in Data (none of the ~830 mod BSAs
     here holds FaceGen meshes).
   - `real_replace_other_meshes_sweep`: 2,000 random other meshes, first texture
     path -> longer and back: 1,940 files, 0 errors / refusals / round-trip failures.
   - `real_locate_audit_all_loose_meshes`: all 64,749 loose meshes; every
     inline-string block walks to its exact end (0 `skipped_blocks`, 0 unlocatable;
     8,481 effect shaders, 18,081 palette names, 2 sky shaders, 439
     `NiStringsExtraData` strings, 2.2M texture slots); every greyscale / sky /
     palette string replaced longer and back in 1,889 files, 38,858 replacements,
     0 errors / round-trip failures.

0b. Batch D: `tests/intersect.rs` (cubes offset by half -> 50 / 50 within 1 point, cube
   inside a cube 100 % / 12.5 %, disjoint, same mesh same place 100 / 100, scale, the
   REFR rotation with a probe on each side proving the sign, the `matrix` override,
   open shell, plane + `surfaces_touch`, voxel budget, options errors, collision /
   both, C ABI, README key check + a case proving it fires), `tests/vbo.rs` (blob bytes
   vs decoded data, offsets / stride / alignment, every flag, rest pose vs bind skin,
   dropped triangles, C ABI, README key check, a checker-can-fail case),
   `tests/fuzz_batch_d.rs` (truncations, flips, absurd coordinates), and
   `#[ignore]`d `tests/real_batch_d.rs` (`real_vbo_sweep`: every layout entry in
   bounds and every index < vertex count over 2,000 loose meshes x 4 flag sets;
   `real_intersect_table_and_chair`). `nif-header` `solid` unit tests;
   `occluder-solver` `candidate_frames_are_deterministic_for_equal_weights` (fails with
   a `HashMap`) and the ignored `owner_vs_target` count.
   Review additions (Opus, 2026-11-20): a cube of 6 separate plane shapes has its
   volume (fails with per-shape solidifying), overlapping closed shapes document
   union's loss, the five shape categories left out by default and each brought back
   by `include` (alpha TEST alone still counts), the `surfaces_touch` pair cap exact
   and flagged, the BVH pruning to neighbours, `error_estimate` against analytic
   spheres / prisms / cubes, `c_smoke_fixture_and_expectations`; in `vbo.rs` a GPU
   skinning pass from the layout reproducing the rest pose with non-identity skin
   transforms, `skin` on NO_TRANSFORM skinned shapes, unit directions in every
   space; in occluder-solver `collision_is_placed_by_the_owner_node` (owner !=
   target). Ignored: `real_solidify_modes`, `real_touch_worst_pairs`,
   `real_vbo_attribute_checks`, `surfaces_touch_default_cap_timing` (release).
   **C ABI smoke**: `tests/c_smoke/build_and_run.bat` builds the release staticlib,
   compiles `smoke.cpp` against `include/nif_api.h` with MSVC 14.44 `/MD /W4 /WX`,
   links it with the native libs above and runs it on `cube.nif` (every export,
   error paths, freeing); exit code 0 = PASS.

1. `tests/sections.rs`: each section on synthetic NIFs (EXTRA_DATA and COLLISION
   included: every extra-data payload on SE and LE, strings with block + field, owner
   vs target placement, rigid-body fields, shape tree, materials, constraints,
   unknown Havok types, LE strips / packed / multi-sphere shapes, the triangle cap),
   the FFI surface, the header/export drift guard + a case proving it fires, and the
   README schema key check (all seven sections) + a case proving it fires.
2. `tests/fuzz.rs`: truncations, count bombs and random byte flips over SE / LE
   meshes that carry extra data and collision, plus structurally valid bombs (100k
   extra-data refs, a furniture count, a 100k-ref list shape, 100k hull vertices,
   100k constraints, a self-referencing list shape); a counting global allocator
   asserts no single allocation over 64 MiB.
2b. Batch F (1.5.0): `tests/batch_f.rs` -- every handled node type parents its
   shape through the node chain; stray / truncated tails and the Fallout 76
   instanced node reported (not silent) with the children still placed; LOD0
   picked from `NiRangeLODData` (a case where neither child 0 nor `Index` is
   LOD0) and the fallback when the data is damaged; nested switch active
   branches; the node-family lists derived from nif.xml; the fuzz fixture
   (`common::node_tail_mesh`, every decoded tail + an `NiRangeLODData`, in
   `tests/fuzz.rs`) decodes clean. `nif-header` unit tests: tail errors keep
   the refs, `parse_range_lod_data` exact end / truncation / count bomb. The
   README key check includes the switch-node mesh. Ignored:
   `corpus_sweep_nodes` (orphans before / after with a classification, tail
   plausibility, an independent transform walk of every moved shape),
   `batch_f_examples_match_an_independent_walk` (the two README examples +
   floracabbage01 against that walk and `nif_vbo` positions),
   `furrow_orphans_are_in_a_detached_subtree`, and `tests/textures_dump.rs`.

3. `nif-header` unit tests for each decoder (extra data, rigid body, compressed
   mesh materials, packed strips, constraints, hull / tessellators) and
   `occluder-solver/tests/collision_parity.rs` (its `Scene` world transforms equal
   nif-header's bit for bit).

`#[ignore]`d live-data runs (all loose meshes under `$SKYRIM_DATA_PATH/meshes`;
`NIF_SWEEP_LIMIT=N` for a sample):

1. `cargo test -p nif-ffi --release --test real_meshes -- --ignored --nocapture`
   (the Batch A sweep; `real_meshes_extra_data_and_collision_sweep` is the Batch B
   one: counts per extra-data type and per Havok type, unknown types, decode
   errors, rigid-body layout proof, owner vs target, the LE-shape objects next to
   the visual bounds; it allows the 4 damaged `meshes\ddlust\*_1.nif`, override
   with `NIF_SWEEP_MAX_PARSE`).
2. `cargo test -p nif-header --release --test real_collision -- --ignored --nocapture`
   (every `bhkCompressedMeshShapeData` and `bhkRigidBody[T]` ends exactly at its
   block end: the 645/645 proof of the old probe, now over all loose meshes).
