/*
 * nif_api.h -- C ABI of nif-ffi (static library nif_ffi.lib), Skyrim NIF facts
 * for the C++ plugin editor.  Hand-written; the contract is this file plus the
 * exported functions.  A Rust test fails if the two drift.
 *
 * Target: x86_64-pc-windows-msvc, dynamic CRT (/MD) by default; static CRT
 * (/MT) on request, see "Static CRT" below.  No DLL beyond system ones.
 * Thread safety: no global mutable state; call from any number of threads.
 * No panic crosses the boundary (every export is wrapped in catch_unwind).
 *
 * Link: nif_ffi.lib plus the native libs rustc reports for the staticlib
 * (cargo rustc -p nif-ffi --release -- --print native-static-libs).  Measured
 * 2026-11-20 (x86_64-pc-windows-msvc):
 *   kernel32.lib ntdll.lib userenv.lib ws2_32.lib dbghelp.lib /defaultlib:msvcrt
 * (msvcrt is the dynamic CRT, /MD).
 * Static CRT (/MT): build the library with RUSTFLAGS=-C target-feature=+crt-static
 * (or CARGO_ENCODED_RUSTFLAGS, or rustflags for [target.x86_64-pc-windows-msvc]
 * in the CONSUMER's own .cargo/config.toml; this repo carries no such config),
 * into its OWN target dir, never mixed with a /MD build.  The staticlib then
 * should ask for libcmt instead of msvcrt (/MT consumers only; see the README
 * for the measured native-static-libs line).  The check is
 * tests/c_smoke/build_and_run.bat mt (smoke.cpp /MT, and dumpbin finds no
 * dynamic CRT import in the exe).  Nothing but plain bytes and nif_free() crosses the
 * boundary, so a CRT mismatch would not corrupt memory, but /MT + /MD in one
 * exe duplicates CRT state and links with LNK4098 warnings: match them.
 * All of these are system libraries; no extra DLL ships with the exe.
 * Size: the release .lib is ~14 MB because the workspace release profile
 * keeps line-table debug info.  Build without it, without editing the
 * workspace, by setting CARGO_PROFILE_RELEASE_DEBUG=0 in cargo's environment
 * (CMake: `cmake -E env CARGO_PROFILE_RELEASE_DEBUG=0 cargo build --release
 * -p nif-ffi --target-dir <own dir>`); README.md has the snippet and figures.
 * The linker keeps only referenced code either way.
 *
 * Formats: NIF 20.2.0.7, user version 12, BS version 83 (Skyrim LE) or 100
 * (Skyrim SE).  Anything else -> NIF_ERR_UNSUPPORTED_FORMAT.
 *
 * Memory: every char* the library returns (out_json, err) is allocated by the
 * library and MUST be released with nif_free().  nif_free(NULL) is a no-op.
 * Never free them with free()/delete.  *out_json and *err are set to NULL on
 * entry.  On success *out_json is set and *err stays NULL; on a non-zero
 * return *out_json is NULL and *err (if err != NULL) holds a UTF-8 message.
 *
 * Strings in the JSON: NIF bytes that are valid UTF-8 are passed through;
 * other bytes are decoded as Windows-1252 (lossless: every byte maps to one
 * character, never U+FFFD).  The JSON text is always valid UTF-8.
 *
 * JSON schema: see crates/nif-ffi/README.md (stable key names).
 */
#ifndef NIF_API_H
#define NIF_API_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Must equal the string nif_version() returns (a Rust test checks this). */
#define NIF_API_VERSION "nif-ffi 1.4.0"

/* ---- return codes ------------------------------------------------------- */
#define NIF_OK                      0 /* success                                   */
#define NIF_ERR_INVALID_ARG         1 /* NULL buf / len 0 / NULL out_json / what_flags == 0 */
#define NIF_ERR_PARSE               2 /* not a NIF, truncated, or damaged          */
#define NIF_ERR_UNSUPPORTED_FORMAT  3 /* a NIF, but not Skyrim LE/SE 20.2.0.7     */
#define NIF_ERR_PANIC               4 /* internal error caught at the boundary (or OOM) */
#define NIF_ERR_TOO_LARGE           5 /* input > 1 GiB, or > 100000 blocks / strings */
#define NIF_ERR_UNSUPPORTED_FLAGS   6 /* what_flags has an unknown bit                */
#define NIF_ERR_REFUSED             7 /* nif_replace_strings declined to write: length overflow, or the result failed its read-back checks */
#define NIF_ERR_NOT_REPRESENTABLE   8 /* nif_replace_strings: a new string has a character Windows-1252 cannot hold */
#define NIF_ERR_INVALID_MAP         9 /* nif_replace_strings: map_json is not a {"old":"new",...} object of strings */
#define NIF_ERR_INVALID_OPTIONS    10 /* nif_intersect: options_json or a placement is invalid */

/* ---- nif_inspect what_flags --------------------------------------------- */
#define NIF_WHAT_HEADER     0x01u /* header facts, block types, string table            */
#define NIF_WHAT_BOUNDS     0x02u /* AABB of renderable geometry + skipped shapes       */
#define NIF_WHAT_TEXTURES   0x04u /* per-shape texture set slots / material / effect tex */
#define NIF_WHAT_STRINGS    0x08u /* every string with its location                     */
#define NIF_WHAT_SKIN       0x10u /* skinned shapes: bone names, body-part slots        */
#define NIF_WHAT_EXTRA_DATA 0x20u /* extra-data blocks, addon nodes, furniture markers  */
#define NIF_WHAT_COLLISION  0x40u /* Havok collision objects, shapes, bounds, constraints */

/*
 * Inspect a NIF held in memory.  Only the sections selected in what_flags are
 * computed.  On success *out_json is a NUL-terminated UTF-8 JSON object with
 * one key per requested section ("header", "bounds", "textures", "strings",
 * "skin", "extra_data", "collision").  Returns one of the NIF_* codes above.
 *
 * out_json must not be NULL.  err may be NULL (the message is then dropped).
 */
int nif_inspect(const uint8_t* buf, size_t len, uint32_t what_flags,
                char** out_json, char** err);

/*
 * Replace whole strings in a NIF.  map_json is a UTF-8 JSON object
 * {"old string": "new string", ...}.  A string matches when it equals an old
 * string in full, ignoring ASCII case (non-ASCII characters must match
 * exactly); the new string is written with ITS OWN case.  No substring matching.
 * In scope: the header string table (which every name / text key / bone LOD /
 * extra-data string refers to) and the SizedStrings inside block bodies:
 * BSShaderTextureSet slots, the BSEffectShaderProperty source and greyscale
 * textures, the BSSkyShaderProperty texture, NiStringsExtraData entries and
 * NiDefaultAVObjectPalette object names -- exactly the locations nif_inspect's
 * STRINGS section lists.  A block whose layout does not verify is left alone
 * and listed in the report's "skipped_blocks"; check it.
 *
 * Encoding: ASCII is written as is.  Non-ASCII goes out as UTF-8 if the string
 * it replaces was non-ASCII UTF-8, otherwise as Windows-1252; a character
 * Windows-1252 cannot hold -> NIF_ERR_NOT_REPRESENTABLE.
 *
 * On success *out_buf / *out_len hold the new file (every byte outside the
 * changed strings identical, except the length fields they force: the string's
 * u32 length, the block-size table entry of each changed block, and the header
 * maximum string length) and *out_report_json a JSON report (README.md).  Free
 * *out_buf and *out_report_json with nif_free().  On failure nothing is
 * returned and the input is untouched.  NIF_ERR_REFUSED means the library built
 * a result but would not hand it over because it failed its own checks
 * (re-parse, same STRINGS list with exactly the requested changes, same block
 * count / types / sizes except the changed ones, maximum string length, every
 * other byte identical).
 *
 * out_buf and out_len must not be NULL; out_report_json and err may be NULL.
 * An empty map or a map matching nothing returns a byte-identical copy.
 */
int nif_replace_strings(const uint8_t* buf, size_t len, const char* map_json,
                        uint8_t** out_buf, size_t* out_len,
                        char** out_report_json, char** err);

/* ---- nif_intersect ------------------------------------------------------- */

/* A placed reference as a plugin REFR stores it: position, rotation in RADIANS
 * about x / y / z exactly as in REFR DATA, and scale (0 means 1.0).  The
 * rotation is turned into a matrix by the engine's convention, M = Rx(-x)
 * Ry(-y) Rz(-z) (CommonLibSSE-NG NiMatrix3::SetEulerAnglesXYZ): a positive Z
 * angle turns +X toward -Y.  world = pos + scale * M * local. */
typedef struct NifPlacement {
    float pos[3];
    float rot[3];
    float scale;
} NifPlacement;

/*
 * Do two placed meshes intersect, and what share of each lies inside the other?
 * Each mesh is solidified with a voxel grid (volume of a closed or nearly
 * closed shell; open surfaces have volume 0), both in one common lattice.
 * pa / pb may be NULL (identity).  options_json may be NULL or "" or a JSON
 * object: {"geometry": "visual"|"collision"|"both", "voxel": <game units>,
 * "matrix": {"a": [9 floats], "b": [9 floats]},
 * "solidify": "union"|"per_shape"|"hybrid", "include": [category, ...],
 * "max_tri_pairs": <n>} -- "matrix" is a row-major 3x3 applied as M * v that
 * REPLACES the rotation of that placement; "include" adds back visual shapes
 * left out by default ("alpha_blend", "effect_shader", "decal", "hidden",
 * "editor_marker"); "max_tri_pairs" (default 20 M) caps the exact
 * surfaces_touch test, which is then null with "surfaces_touch_capped": true.
 * Unknown keys -> NIF_ERR_INVALID_OPTIONS.  A voxel size needing more than
 * 64 M cells for one mesh -> NIF_ERR_TOO_LARGE (with no "voxel", the size is
 * coarsened to fit).
 * On success *out_json is the report (README.md); free it with nif_free().
 * out_json must not be NULL; err may be NULL.
 */
int nif_intersect(const uint8_t* a, size_t a_len, const NifPlacement* pa,
                  const uint8_t* b, size_t b_len, const NifPlacement* pb,
                  const char* options_json, char** out_json, char** err);

/* ---- nif_vbo ------------------------------------------------------------- */
#define NIF_VBO_NORMAL       0x001u /* normal    f32x3 (default 0 0 1)            */
#define NIF_VBO_UV           0x002u /* uv        f32x2, as stored (v = 0 at top)  */
#define NIF_VBO_COLOR        0x004u /* colour    u8x4 RGBA unorm (default white)  */
#define NIF_VBO_TANGENT      0x008u /* tangent   f32x3 (nif.xml name: follows +dP/dv) */
#define NIF_VBO_BITANGENT    0x010u /* bitangent f32x3 (nif.xml name: follows +dP/du) */
#define NIF_VBO_INDEX_U16    0x100u /* u16 indices instead of u32                 */
#define NIF_VBO_NO_TRANSFORM 0x200u /* shape-local verts; layout gives transforms */
#define NIF_VBO_BIND_SKIN    0x400u /* skinned shapes: unposed verts + bone u8x4 indices + f32x4 weights, layout lists bones */

/*
 * GPU buffers for every renderable shape, one blob.  Position (f32x3) is
 * always present; flags add attributes, all interleaved in the order listed
 * above.  For each shape the blob holds its vertex buffer then its index
 * buffer, each 4-byte aligned; *out_layout_json says where (README.md).
 * Default placement matches NIF_WHAT_BOUNDS: node transforms applied into the
 * mesh's root space (the root node's own transform excluded), skinned shapes in
 * their bind-pose rest shape.  Hidden shapes are included (flag "hidden").
 * Free *out_buf and *out_layout_json with nif_free().  All out pointers except
 * err must be non-NULL.
 */
int nif_vbo(const uint8_t* buf, size_t len, uint32_t flags,
            uint8_t** out_buf, size_t* out_len, char** out_layout_json,
            char** err);

/* Release memory returned by this library.  nif_free(NULL) does nothing. */
void nif_free(void* p);

/* Static NUL-terminated version string; do not free. */
const char* nif_version(void);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* NIF_API_H */
