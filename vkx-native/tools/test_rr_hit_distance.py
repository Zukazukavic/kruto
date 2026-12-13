#!/usr/bin/env python3
"""Exercise the RR hit-distance search without a device or title data.

Run with python3 -I tools/test_rr_hit_distance.py. Compile the GLSL search
and its call site as C++20 with checked texel reads. Use the top-left ray
origin in each 2x2 cell and supply the normal dot product directly.
"""

from pathlib import Path
import os
import subprocess
import tempfile

SHADER = Path(__file__).resolve().parents[1] / "host/gfx/dlss_rr_unpack.comp"

PRELUDE = r"""
#include <algorithm>
#include <cassert>
#include <cmath>
using uint = unsigned;
using std::abs, std::isinf, std::max;
struct ivec2 {
    int x, y;
    explicit ivec2(int n) : x(n), y(n) {}
    ivec2(int x, int y) : x(x), y(y) {}
    bool operator==(const ivec2& b) const = default;
    ivec2 operator+(ivec2 b) const { return {x + b.x, y + b.y}; }
    ivec2 operator-(ivec2 b) const { return {x - b.x, y - b.y}; }
    ivec2 operator>>(int n) const { return {x >> n, y >> n}; }
};
using uvec2 = ivec2;
ivec2 min(ivec2 a, ivec2 b) { return {std::min(a.x, b.x), std::min(a.y, b.y)}; }
ivec2 clamp(ivec2 v, ivec2 a, ivec2 b) { return min({max(v.x, a.x), max(v.y, a.y)}, b); }
float clamp(float v, float a, float b) { return std::clamp(v, a, b); }
ivec2 sr_ray_origin_pixel(ivec2 p, uvec2) { return {2 * p.x, 2 * p.y}; }
using vec3 = float;
vec3 decode_octahedral24(float n) { return n; }
float dot(vec3 a, vec3 b) { return a * b; }

struct { uvec2 render_size{10}, hit_size{5}; uint flags = 2; } pc;
struct Pixel { float r = 0, a = 0, yzw = 1; };
using Image = Pixel[10][10];
Image in_gbuf0, in_gbuf1, in_depth, in_spec_hit;
int reads;
Pixel texelFetch(Image& image, ivec2 p, int) {
    bool hit = &image == &in_spec_hit;
    auto size = hit ? pc.hit_size : pc.render_size;
    assert(p.x >= 0 && p.y >= 0 && p.x < size.x && p.y < size.y);
    reads += hit;
    return image[p.y][p.x];
}
"""

QUERY = r"""
float query(ivec2 pix = ivec2(5)) {
    reads = 0;
    float depth = 0.5f, normal = 1;
    uint material_id = 0;
"""

CASES = r"""
    return hit_dist;
}
int main() {
    for (auto& row : in_depth)
        for (auto& p : row)
            p.r = 0.5f;
    assert(query() == 0 && reads == 25);
    for (int y = 0; y < 5; ++y) {
        for (int x = 0; x < 5; ++x) {
            if (max(abs(y - 2), abs(x - 2)) != 2)
                continue;
            float& hit = in_spec_hit[y][x].r;
            hit = -12;
            assert(query() == 12 && reads == 25);
            assert(query(ivec2(4)) == 0 && reads == 1); // Preserve own ray, even when empty.
            in_spec_hit[3][2].r = 4;
            assert(query() == 4 && reads == 9); // No outer reads when the inner search succeeds.
            in_spec_hit[3][2].r = 0;
            in_gbuf0[2 * y][2 * x].a = 1.f / 255;
            assert(query() == 0);
            in_gbuf0[2 * y][2 * x].a = 32.f / 255; // Only the low five bits identify the material.
            assert(query() == 12);
            in_depth[2 * y][2 * x].r = 0.48f;
            assert(query() == 0);
            in_depth[2 * y][2 * x].r = 0.5f;
            in_gbuf1[2 * y][2 * x].yzw = 0.91f;
            assert(query() == 0);
            in_gbuf1[2 * y][2 * x].yzw = 1;
            hit = NAN;
            assert(query() == 0);
            hit = INFINITY;
            assert(query() == 0);
            hit = 0;
        }
    }
    in_spec_hit[2][2].r = 34;
    for (int y : {1, 9})
        for (int x : {1, 9})
            assert(query({x, y}) == 34 && reads == 9);
    pc.hit_size = pc.render_size;
    assert(query({2, 2}) == 34 && reads == 1);
}
"""

if __name__ == "__main__":
    shader = SHADER.read_text()
    helpers = shader[shader.index("uint material_id_at_alpha("):shader.index("void main()")]
    search = shader[shader.index("float hit_dist = 0.0;"):shader.rindex("imageStore(out_specular_hit_dist")]
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / "rr_hit"
        subprocess.run([os.environ.get("CXX", "c++"), "-std=c++20", "-x", "c++", "-", "-o", exe],
                       input=PRELUDE + helpers + QUERY + search + CASES, text=True, check=True)
        subprocess.run([exe], check=True)
