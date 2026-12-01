#version 450

// One triangle that covers the viewport, built from the vertex index alone so there is no vertex
// buffer to feed it. The fragment shader takes its texture coordinate from gl_FragCoord rather than
// from an interpolated varying, because the question is what the texel at a known address holds —
// interpolation precision would be a second variable in the answer.

void main() {
    vec2 corner = vec2(float((gl_VertexIndex << 1) & 2), float(gl_VertexIndex & 2));
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
