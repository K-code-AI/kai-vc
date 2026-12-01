#version 450

// Samples the image that lives in the title's own memory and writes it to the colour attachment.
//
// Three samplers are bound so one pipeline can answer three questions without being rebuilt:
//
//   mode 0  nearest, clamp     the texel at exactly this address — the load-bearing case
//   mode 1  linear, clamp      at a texel centre the weights are 1 and 0, so a correct filter
//                              returns the same byte; a half-texel error returns something else
//   mode 2  nearest, repeat    the coordinate is pushed one whole image width out, so wrapping
//                              must land back on the same texel
//
// The coordinate comes from gl_FragCoord, whose value at a pixel centre is (x + 0.5), divided by the
// image size: with du and dv at zero that is the centre of texel (x, y) exactly.

#ifndef IMG_SIDE
#define IMG_SIDE 64.0
#endif

layout(binding = 0) uniform sampler2D nearest_clamp;
layout(binding = 1) uniform sampler2D linear_clamp;
layout(binding = 2) uniform sampler2D nearest_repeat;

layout(push_constant) uniform Push {
    int mode;
    float du;
    float dv;
} pc;

layout(location = 0) out vec4 out_colour;

void main() {
    vec2 uv = (gl_FragCoord.xy + vec2(pc.du, pc.dv)) / vec2(IMG_SIDE, IMG_SIDE);
    if (pc.mode == 0) {
        out_colour = texture(nearest_clamp, uv);
    } else if (pc.mode == 1) {
        out_colour = texture(linear_clamp, uv);
    } else {
        out_colour = texture(nearest_repeat, uv);
    }
}
