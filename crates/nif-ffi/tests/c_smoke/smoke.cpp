// nif-ffi C ABI smoke test: compiled as C++ against include/nif_api.h and
// linked against the release static library, it calls every exported
// function on a fixture NIF and checks the results.  Build + run with
// build_and_run.bat (MSVC 14.44, /MD).  Exit code 0 = pass.
//
// Usage: smoke.exe <fixture.nif>   (cube.nif next to this file: a 64-unit
// cube, root "Root", shape "S")

#include "nif_api.h"

#include <cstdio>
#include <cstring>
#include <fstream>
#include <iterator>
#include <string>
#include <vector>

static int g_fail = 0;

#define CHECK(cond, what)                                              \
    do {                                                               \
        if (!(cond)) {                                                 \
            std::printf("FAIL %s (line %d)\n", what, __LINE__);        \
            ++g_fail;                                                  \
        } else {                                                       \
            std::printf("ok   %s\n", what);                            \
        }                                                              \
    } while (0)

static bool contains(const char* s, const char* needle) {
    return s != nullptr && std::strstr(s, needle) != nullptr;
}

int main(int argc, char** argv) {
    if (argc < 2) {
        std::printf("usage: smoke.exe <fixture.nif>\n");
        return 2;
    }
    std::ifstream f(argv[1], std::ios::binary);
    std::vector<uint8_t> nif((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
    CHECK(!nif.empty(), "fixture read");
    if (nif.empty()) return 1;

    // nif_version
    CHECK(std::strcmp(nif_version(), NIF_API_VERSION) == 0, "nif_version == NIF_API_VERSION");

    // nif_inspect: every section
    char* out = reinterpret_cast<char*>(1);
    char* err = reinterpret_cast<char*>(1);
    uint32_t all = NIF_WHAT_HEADER | NIF_WHAT_BOUNDS | NIF_WHAT_TEXTURES | NIF_WHAT_STRINGS |
                   NIF_WHAT_SKIN | NIF_WHAT_EXTRA_DATA | NIF_WHAT_COLLISION;
    int rc = nif_inspect(nif.data(), nif.size(), all, &out, &err);
    CHECK(rc == NIF_OK && err == nullptr, "nif_inspect OK, err reset to NULL");
    CHECK(contains(out, "\"bounds\"") && contains(out, "\"collision\""), "nif_inspect sections");
    nif_free(out);

    // nif_inspect error paths: NULL out_json, unknown flag, garbage
    rc = nif_inspect(nif.data(), nif.size(), all, nullptr, nullptr);
    CHECK(rc == NIF_ERR_INVALID_ARG, "nif_inspect NULL out_json -> INVALID_ARG");
    out = nullptr;
    err = nullptr;
    rc = nif_inspect(nif.data(), nif.size(), 0x80000000u, &out, &err);
    CHECK(rc == NIF_ERR_UNSUPPORTED_FLAGS && out == nullptr && err != nullptr,
          "nif_inspect unknown flag -> UNSUPPORTED_FLAGS with message");
    nif_free(err);
    const uint8_t junk[16] = {1, 2, 3};
    err = nullptr;
    rc = nif_inspect(junk, sizeof junk, NIF_WHAT_HEADER, &out, &err);
    CHECK(rc == NIF_ERR_PARSE, "nif_inspect garbage -> PARSE");
    nif_free(err);

    // nif_replace_strings
    uint8_t* nb = nullptr;
    size_t nlen = 0;
    char* report = nullptr;
    err = nullptr;
    rc = nif_replace_strings(nif.data(), nif.size(), "{\"S\": \"ShapeRenamed\"}", &nb, &nlen,
                             &report, &err);
    CHECK(rc == NIF_OK && nb != nullptr && nlen == nif.size() + 11, "nif_replace_strings OK, +11 bytes");
    if (rc == NIF_OK) {
        rc = nif_inspect(nb, nlen, NIF_WHAT_STRINGS, &out, &err);
        CHECK(rc == NIF_OK && contains(out, "ShapeRenamed"), "replaced string reads back");
        nif_free(out);
    }
    nif_free(nb);
    nif_free(report);

    // nif_intersect: the cube against itself shifted half its size
    NifPlacement pa = {{0, 0, 0}, {0, 0, 0}, 0};
    NifPlacement pb = {{32, 0, 0}, {0, 0, 0}, 0};
    out = nullptr;
    rc = nif_intersect(nif.data(), nif.size(), &pa, nif.data(), nif.size(), &pb, "{\"voxel\": 4}",
                       &out, &err);
    CHECK(rc == NIF_OK && contains(out, "\"intersects\":true"), "nif_intersect half-offset cubes");
    CHECK(contains(out, "\"pct_a_inside_b\":50"), "nif_intersect 50 %");
    nif_free(out);
    rc = nif_intersect(nif.data(), nif.size(), nullptr, nif.data(), nif.size(), nullptr,
                       "{\"bogus\": 1}", &out, &err);
    CHECK(rc == NIF_ERR_INVALID_OPTIONS && out == nullptr, "nif_intersect bad options");
    nif_free(err);

    // nif_vbo
    uint8_t* blob = nullptr;
    size_t blen = 0;
    char* layout = nullptr;
    err = nullptr;
    rc = nif_vbo(nif.data(), nif.size(), NIF_VBO_NORMAL | NIF_VBO_INDEX_U16, &blob, &blen, &layout,
                 &err);
    CHECK(rc == NIF_OK && blob != nullptr && blen > 0, "nif_vbo OK");
    CHECK(contains(layout, "\"index_format\":\"u16\""), "nif_vbo layout");
    // 8 corners x (12 position + 12 normal) + 36 u16 indices = 192 + 72
    CHECK(blen == 192 + 72, "nif_vbo blob size");
    nif_free(blob);
    nif_free(layout);
    rc = nif_vbo(nif.data(), nif.size(), 0x80000000u, &blob, &blen, &layout, &err);
    CHECK(rc == NIF_ERR_UNSUPPORTED_FLAGS && blob == nullptr, "nif_vbo unknown flag");
    nif_free(err);

    nif_free(nullptr);
    if (g_fail == 0) {
        std::printf("PASS\n");
        return 0;
    }
    std::printf("FAILED: %d check(s)\n", g_fail);
    return 1;
}
