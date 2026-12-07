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

void main() {
  const TexQuad q = tex_quads[uint(gl_InstanceIndex)];
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const vec2 p = vec2(rx ? q.quad.z : q.quad.x, ry ? q.quad.w : q.quad.y);
  v_uv = vec2(rx ? q.uv_rect.z : q.uv_rect.x, ry ? q.uv_rect.w : q.uv_rect.y);
  v_limits = q.uv_limits;
  v_color = q.color;
  v_contrast = q.params.x;
  v_mode_ch = (q.flags.x & 3u) | ((q.flags.w != 0u ? 1u : 0u) << 2u);
  gl_Position = texQuadToNdc(p);
}
