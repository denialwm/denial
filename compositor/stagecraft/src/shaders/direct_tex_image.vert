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

void main() {
  const TexQuad q = tex_quads[uint(gl_InstanceIndex)];
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const vec2 p = vec2(rx ? q.quad.z : q.quad.x, ry ? q.quad.w : q.quad.y);
  v_uv = vec2(rx ? q.uv_rect.z : q.uv_rect.x, ry ? q.uv_rect.w : q.uv_rect.y);
  v_limits = q.uv_limits;
  v_alpha = q.color.a;
  gl_Position = texQuadToNdc(p);
}
