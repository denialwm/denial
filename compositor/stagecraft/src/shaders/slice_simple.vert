#version 450
#extension GL_GOOGLE_include_directive : require
#define DRAW_VERT
#include "draw.glsl"

layout(location = 0) out vec2 v_uv;
#ifdef BATCH
layout(location = 1) flat out vec4 v_limits;
layout(location = 2) flat out mediump float v_opacity;
#endif

void main() {
  vec3 p;
  vec3 ndc;
  const uint index = drawVertex(p, ndc, v_uv);
#ifdef BATCH
  v_limits = draws[index].limits;
  v_opacity = draws[index].params.y;
#endif
}
