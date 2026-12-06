//! Passes of the stand-in made only while a switch asks for them, each with
//! the part of the main source it reads (`#define` of that part, then its
//! own). The text is appended to every pass's source, but each part is
//! behind its define, so the passes made unset are the same code as before;
//! with the switches unset none of these is made.
//!
//! - [`GEO`]: the slow geometric mean of the cells' luminance after each
//!   keep (`geo_mean`), and the bound of the reflections' sky light by a
//!   multiple of it (`bound_sky`): `VICTORY_AMBIENT_SPECULAR_ALPHA=bound[:k]`
//!   and `VICTORY_AMBIENT_SPECULAR_NO_DEPTH=<k>` (VIctory-NVIDIA PR #393).
//! - [`CAP`]: the cap of the resolve's second image of light
//!   (`cap_light`, `VICTORY_AMBIENT_SECOND`, PR #393).
//! - [`AROUND`]: reflections without a depth of the picture take the light
//!   around, whatever its direction (`bound_light`,
//!   `VICTORY_AMBIENT_SPECULAR_BOUND=1`, PR #124).
//! - [`HOLD`]: the resolved reflections held to a multiple of the light
//!   around (`hold`, `VICTORY_AMBIENT_REFLECT` with
//!   `VICTORY_AMBIENT_REFLECT_IN`, PR #818).

/// Bits of the passes asked for.
pub(super) const GEO: u32 = 1;
pub(super) const CAP: u32 = 2;
pub(super) const AROUND: u32 = 4;
pub(super) const HOLD: u32 = 8;

/// Appended to the main source; every part is behind its own define.
pub(super) const SOURCE: &str = r#"
// After the shares: the slow geometric mean of the cells' luminance (x; a:
// made once).
#define GEO (SHARES + 25 * CELLS)

#if defined(KEEP) && defined(GEO_MEAN)
// The mean of the logarithms of the cells that send out anything, as a
// luminance, followed as the plain mean is: a window with the sunset in it is
// a third of a cell's picture and 200 times the room, and the plain mean is
// the window's; this one is the room's.
groupshared float2 geo_part[256];
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void geo_mean(uint gi : SV_GroupIndex) {
    float2 s = 0;
    for (uint i = gi; i < CELLS; i += 256) {
        float l = dot(cells[i].rgb, LUMA);
        if (l > 1e-5) s += float2(log(l), 1.0);
    }
    geo_part[gi] = s;
    GroupMemoryBarrierWithGroupSync();
    for (uint k = 128; k > 0; k >>= 1) {
        if (gi < k) geo_part[gi] += geo_part[gi + k];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0) {
        float4 was = cells[GEO];
        float g = geo_part[0].y > 0.0 ? exp(geo_part[0].x / geo_part[0].y) : 0.0;
        cells[GEO] = float4(was.a > 0.0 ? lerp(was.r, g, follow) : g, 0.0, 0.0, 1.0);
    }
}
#endif

#if defined(REFLECT) && defined(BOUND)
// The texels of a reflections' image keep the title's sky light, but no
// more than `level` times the light around: the geometric mean of what the
// picture sent out over the last seconds, one value for the whole picture
// (nothing of the texel's own depth or normal is read, so nothing can be
// ragged; the plain mean, and the points' means near a window, are the
// window's: with them the bound did nothing in the room it was made for).
// What is taken away goes towards the colour around, so that what is left
// of a blue sky indoors is not a blue sheen.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_sky(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 was = reflected[at.xy];
    if (any(isnan(was)) || any(isinf(was))) { reflected[at.xy] = 0.0; return; }
    was = max(was, 0.0);
    float has = dot(was, LUMA);
    if (has <= 0.0) return;
    float3 room = max(cells[CELLS].rgb, 0.0);
    float4 geo = cells[GEO];
    float around = geo.a > 0.0 ? geo.r : dot(room, LUMA);
    float cap = level * around;
    if (has <= cap) return;
    float kept = cap / has;
    float3 toned = room * (cap / max(dot(room, LUMA), 1e-6));
    reflected[at.xy] = lerp(toned, was * kept, kept);
}
#endif

#if defined(REFLECT) && defined(AROUND)
// The same image where the scene's depth was not among the program's tables
// (no point, no normal, so no reflected direction): each texel takes the
// light the points around the surface seen there hold, whatever its
// direction, and the room's slow mean before any point was gathered
// (`strength`: 1 once they were). `level` and `constant` as in
// `reflect_light`.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 found = cells[CELLS].rgb;
    if (strength > 0.0) {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        found = lerp(seen_there, found, 0.2);
    }
    found *= level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#if defined(RAISE) && defined(CAP)
// The resolve's second image of light: what the program left there is kept
// up to `most` times the light around the point (the points' means, no
// direction: nothing says which side of a surface this light is for), and
// what is taken away goes towards that light's colour. Nothing is raised:
// where the title left none, there is none.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void cap_light(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 was = unpack(light[p]);
    float has = dot(was, LUMA);
    if (has <= 0.0) return;
    float3 c = seen(p, size);
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float3 all = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        all += w * float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        sum += w;
    }
    float3 found = lerp(all / sum, cells[CELLS].rgb, 0.2) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float top = most * dot(found, LUMA);
    if (has <= top) return;
    float kept = top / has;
    float3 toned = found * (top / max(dot(found, LUMA), 1e-6));
    light[p] = pack(lerp(toned, was * kept, kept));
}
#endif
#if defined(RAISE) && defined(HOLD)
// The resolved reflections: no brighter than `most` times the light around,
// as the estimate has it at the four points about the texel (with a fifth of
// the room's slow mean), or the constant; hue kept.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    light.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 around = float3(1.0, 0.98, 0.94) * constant;
    if (constant <= 0.0) {
        float2 g = (float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY) - 0.5;
        int2 g0 = int2(floor(g));
        float2 f = g - float2(g0);
        around = 0;
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
            float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
            uint at0 = (q.y * PX + q.x) * 3;
            around += b.x * b.y * float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        }
        around = lerp(around, cells[CELLS].rgb, 0.2);
    }
    float top = most * dot(around, LUMA);
    float3 c = unpack(light[at.xy]);
    float has = dot(c, LUMA);
    if (has > top) light[at.xy] = pack(c * (top / max(has, 1e-9)));
}
#endif
"#;
