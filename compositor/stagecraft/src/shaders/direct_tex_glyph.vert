#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Zero-SSBO-fragment fast path for unclipped crisp glyphs (modes 1 and 2).
#define TEX_QUAD_VERT
#include "tex_quad.glsl"

layout(location = 0) out vec2 v_uv;
layout(location = 1) flat out vec4 v_limits;
layout(location = 2) flat out mediump vec4 v_color;
layout(location = 3) flat out mediump float v_contrast;
layout(location = 4) flat out uint v_mode_ch;
#ifdef BINDLESS
layout(location = 5) flat out uint v_tex_slot;
#endif

void main() {
  const uint idx = uint(gl_InstanceIndex);
  const TexQuad q = tex_quads[idx];
  const vec2 p = texQuadCorner(q, v_uv);
  v_limits = q.uv_limits;
  v_color = q.color;
  v_contrast = q.params.x;
  v_mode_ch = (q.flags.x & 3u) | ((q.flags.w != 0u ? 1u : 0u) << 2u);
#ifdef BINDLESS
  v_tex_slot = tex_indices[idx];
#endif
  gl_Position = texQuadToNdc(p);
}
