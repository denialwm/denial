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
  const vec2 p = texQuadCorner(q, v_uv);
  v_scene = p;
  v_index = idx;
  gl_Position = texQuadToNdc(p);
}
