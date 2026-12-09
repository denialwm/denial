#version 450
precision highp float;
precision highp int;

// Minimal fragment shader for unclipped, pixel-aligned solid rectangles:
// zero SSBO traffic, zero SDF/clip math, zero discard (preserves Early-ZS / FPK).
layout(location = 0) flat in mediump vec4 v_color;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  frag_color = v_color;
}
