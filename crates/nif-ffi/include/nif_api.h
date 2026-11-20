/*
 * nif_api.h -- C ABI of nif-ffi (static library nif_ffi.lib), Skyrim NIF facts
 * for the C++ plugin editor.  Hand-written; the contract is this file plus the
 * exported functions.  A Rust test fails if the two drift.
 *
 * Target: x86_64-pc-windows-msvc, dynamic CRT (/MD).  No DLL beyond system ones.
 * Thread safety: no global mutable state; call from any number of threads.
 * No panic crosses the boundary (every export is wrapped in catch_unwind).
 *
 * Link: nif_ffi.lib plus the native libs rustc reports for the staticlib
 * (cargo rustc -p nif-ffi --release -- --print native-static-libs).  Measured
 * 2026-11-20 (x86_64-pc-windows-msvc):
 *   kernel32.lib ntdll.lib userenv.lib ws2_32.lib dbghelp.lib /defaultlib:msvcrt
 * (msvcrt is the dynamic CRT, /MD).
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
#define NIF_API_VERSION "nif-ffi 1.2.0"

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

/* Release memory returned by this library.  nif_free(NULL) does nothing. */
void nif_free(void* p);

/* Static NUL-terminated version string; do not free. */
const char* nif_version(void);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* NIF_API_H */
