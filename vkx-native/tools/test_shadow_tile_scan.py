#!/usr/bin/env python3
"""Exercise the tile scan's scalar decisions without a device or title data.

Run with python3 -I tools/test_shadow_tile_scan.py. Compile the actual GLSL
entry point as C++20 with one-texel images, visiting tiles in both orders.
This tests allocation and encoding, not GPU synchronization.
"""

from pathlib import Path
import os
import subprocess
import tempfile

SHADER = Path(__file__).resolve().parents[1] / "host/gfx/rt_local_shadow_tile_scan.comp"

PRELUDE = r"""
#include <algorithm>
#include <cassert>
#include <utility>
using uint = unsigned;
using std::min;
struct uvec2 { uint x, y; };
using ivec2 = uvec2;
struct uvec4 { uint r, g, b, a; };
struct { uvec2 xy; } gl_GlobalInvocationID{};
struct { uint tile_w = 1, tile_h = 1, max_slots = 8; } pc;
struct { uint dispatch_x; } counters{};
struct { uvec4 items[8]; } worklist{};
uvec4 u_prim_tilemap, u_sec_tilemap;
uvec4 texelFetch(uvec4 v, ivec2, int) { return v; }
uvec4 imageLoad(uvec4 v, ivec2) { return v; }
void imageStore(uvec4& dst, ivec2, uvec4 v) { dst = v; }
uint atomicAdd(uint& v, uint n) { return std::exchange(v, v + n); }
uint atomicMin(uint& v, uint n) { return std::exchange(v, min(v, n)); }
"""

CASES = r"""
uint scan(uint primary, uint secondary) {
    u_prim_tilemap.r = primary;
    u_sec_tilemap.r = secondary;
    invoke();
    assert(u_prim_tilemap.r == primary);
    return u_sec_tilemap.r;
}
int main() {
    constexpr uint invalid = 0xffffffffu;
    assert(scan(invalid, 256) == invalid);
    assert(scan(127, invalid) == 127);
    assert(scan(128, 83) == 83);
    assert(scan(0, 257) == 0 && scan(258, 0) == 0);
    assert(counters.dispatch_x == 0);

    // High primary slot 7 and a secondary-only tile used to both write slot 7.
    for (bool reverse : {false, true}) {
        counters = {};
        uint a, b;
        if (reverse) {
            b = scan(123, 256);
            a = scan(263, invalid);
        } else {
            a = scan(263, invalid);
            b = scan(123, 256);
        }
        assert(a >= 256 && a < 264 && b >= 256 && b < 264 && a != b);
        auto p = worklist.items[a - 256], s = worklist.items[b - 256];
        assert(p.r == 7 && p.b == 255 && p.a == a - 256);
        assert(s.r == invalid && s.g == 123 && s.b == 256 && s.a == b - 256);
        assert(counters.dispatch_x == 2);
    }

    pc.max_slots = 3;
    uint c = scan(263, 257); // Same primary, different contact shadow.
    assert(c == 258 && worklist.items[2].a == 2);
    assert(scan(130, 256) == 130 && scan(263, 99) == 99);
    assert(scan(263, 257) == 255 && counters.dispatch_x == 3);
}
"""

if __name__ == "__main__":
    shader = SHADER.read_text()
    entry = shader[shader.index("void main()"):].replace("void main()", "void invoke()", 1)
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / "scan"
        subprocess.run([os.environ.get("CXX", "c++"), "-std=c++20", "-x", "c++", "-", "-o", exe],
                       input=PRELUDE + entry + CASES, text=True, check=True)
        subprocess.run([exe], check=True)
