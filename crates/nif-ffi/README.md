# nif-ffi

C ABI static library over `nif-header` for the C++ plugin editor (skqeedit).
Contract: `include/nif_api.h` (hand-written, committed) + the exports in
`src/lib.rs`. Request: `docs/render/343-nif-library-requests.md`.

Batch A = `nif_inspect`, `nif_free`, `nif_version`. Batch B (version 1.1.0)
adds the `EXTRA_DATA` and `COLLISION` sections (flag bits 0x20 / 0x40).
`nif_replace_strings` is Batch C (return code 7 `NIF_ERR_REFUSED` and the
allocator are already designed for it).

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
- Unrequested sections are not computed. Unknown `what_flags` bits (anything
  above 0x7F) -> `NIF_ERR_UNSUPPORTED_FLAGS`.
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

`field`: `name` (node / shape / shader / extra-data block, with its
string-table index), `textures[N]` (texture set slot N, inline, index null),
`source_texture` (effect shader, inline), `string_data` (`NiStringExtraData`
value, index), `behavior_graph_file` (`BSBehaviorGraphExtraData`, index),
`strings[N]` (`NiStringsExtraData`, inline, index null), `text_keys[N]`
(`NiTextKeyExtraData` key N's text, index), `bone_lod[N].name`
(`BSBoneLODExtraData` bone name, index). Controller names are not listed.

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
                     "priority": n | null, "wrapped_type": n | null, "error": null | "" } ],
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
7. **Constraints** (ragdoll, hinge, limited hinge, ball-and-socket, malleable,
   prismatic, stiff spring) report the type, the two entity refs (rigid body
   block indices) and the priority; pivots / limits are not decoded. A
   `bhkMalleableConstraint` starts with its own `bhkConstraintCInfo` like every
   constraint; `wrapped_type` is the `hkConstraintType` that follows it (fixed in
   review: Batch B read the type first, shifting every field by 4 bytes).
   `bhkBallSocketConstraintChain` (3 real blocks) has a different layout and is
   listed in `unknown_blocks`.
8. **Caps.** At most 1,048,576 collision triangles per file (the rest are
   dropped, with a line in `unsupported`), 4,096 vertices per convex hull,
   4,096 shape visits per object and 50,000 per file.

## Tests

`cargo test -p nif-header -p nif-ffi -p occluder-solver`:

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
