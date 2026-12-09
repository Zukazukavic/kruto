// RGB9E5 = three unsigned 9-bit mantissas in units of 2^(E-24).
// Scalar functions also compiled by the CPU conformance test wrapper.
float channel(float v) {
    return (asuint(v) > 0x7f800000u) ? 0.0f : min(v, 65408.0f);
}
uint pack_rgb9e5(float red, float green, float blue) {
    float r = channel(red), g = channel(green), b = channel(blue);
    float peak = max(r, max(g,b));
    uint e = max(int(asuint(peak) >> 23) - 111, 0);
    float scale = asfloat((151u - e) << 23);
    // If rounding the largest mantissa would carry, round all three at
    // the next exponent. Power-of-two scaling is exact for FP16 inputs.
    if (uint(peak * scale + 0.5f) == 512u) { ++e; scale *= 0.5f; }
    return uint(r*scale + 0.5f) | (uint(g*scale + 0.5f) << 9) |
           (uint(b*scale + 0.5f) << 18) | (e << 27);
}
#ifndef __cplusplus
[[vk::binding(0)]] Texture2D<float4> source;
[[vk::binding(1)]] RWStructuredBuffer<uint> packed;
[numthreads(8,8,1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint w, h; source.GetDimensions(w,h);
    if (id.x >= w || id.y >= h) return;
    float3 c = source.Load(int3(id.xy,0)).rgb;
    packed[id.y*w+id.x] = pack_rgb9e5(c.r,c.g,c.b);
}
#endif
