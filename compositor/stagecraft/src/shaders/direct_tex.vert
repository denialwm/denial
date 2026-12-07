#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

#define TEX_QUAD_VERT
#include "tex_quad.glsl"

layout(location = 0) out vec2 v_scene;
layout(location = 1) out vec2 v_uv;
layout(location = 2) flat out uint v_index;

void main() {
  const uint idx = uint(gl_InstanceIndex);
  const TexQuad q = tex_quads[idx];
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const vec2 p = vec2(rx ? q.quad.z : q.quad.x, ry ? q.quad.w : q.quad.y);
  const vec2 uv = vec2(rx ? q.uv_rect.z : q.uv_rect.x, ry ? q.uv_rect.w : q.uv_rect.y);
  v_scene = p;
  v_uv = uv;
  v_index = idx;
  gl_Position = texQuadToNdc(p);
}
