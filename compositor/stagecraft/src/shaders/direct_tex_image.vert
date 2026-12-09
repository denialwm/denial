#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Zero-SSBO-fragment fast path for unclipped integer-aligned direct-draw RGBA images.
#define TEX_QUAD_VERT
#include "tex_quad.glsl"

layout(location = 0) out vec2 v_uv;
layout(location = 1) flat out vec4 v_limits;
layout(location = 2) flat out mediump float v_alpha;
#ifdef BINDLESS
layout(location = 3) flat out uint v_tex_slot;
#endif

void main() {
  const uint idx = uint(gl_InstanceIndex);
  const TexQuad q = tex_quads[idx];
  const vec2 p = texQuadCorner(q, v_uv);
  v_limits = q.uv_limits;
  v_alpha = q.color.a;
#ifdef BINDLESS
  v_tex_slot = tex_indices[idx];
#endif
  gl_Position = texQuadToNdc(p);
}
