#version 460
// The performance HUD's rectangles (perf_hud_draw.cpp): one instance per PerfHudQuad, four vertices of a strip each,
// placed on whole pixels of the target.
layout(location = 0) in ivec2 in_corner; // the top-left pixel
layout(location = 1) in uvec2 in_size;   // pixels
layout(location = 2) in uvec2 in_texel;  // the atlas texel under its top-left; x 0xffff: filled
layout(location = 3) in vec4 in_colour;  // sRGB, straight alpha
layout(push_constant) uniform Push {
    vec2 to_clip; // 2 / the target's size
    uint encoding;
    float white;
} pc;
layout(location = 0) out vec2 out_pixel;        // pixels from the rectangle's corner
layout(location = 1) flat out ivec2 out_texel;  // x < 0: filled
layout(location = 2) flat out vec4 out_colour;
void main() {
    const vec2 pixel = vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1) * vec2(in_size);
    out_pixel = pixel;
    out_texel = in_texel.x == 0xffffu ? ivec2(-1) : ivec2(in_texel);
    out_colour = in_colour;
    gl_Position = vec4((vec2(in_corner) + pixel) * pc.to_clip - 1.0, 0.0, 1.0);
}
