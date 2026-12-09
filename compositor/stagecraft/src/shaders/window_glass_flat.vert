#version 450
#extension GL_GOOGLE_include_directive : require
#define DRAW_VERT
#include "draw.glsl"
#define WINDOW_GLASS_FLAT_PASS
#include "glass_color.glsl"

layout(location = 0) out vec2 v_uv;
layout(location = 1) out vec2 v_frost_uv;

void main() {
  vec3 p;
  vec3 ndc;
  drawVertex(p, ndc, v_uv);
  const vec2 ndc_xy = ndc.xy / ndc.z;
  const vec2 target = vec2(ndc_xy.x * 0.5 + 0.5, 0.5 - ndc_xy.y * 0.5) * pass.target_size;
  v_frost_uv = (target - pass.frost.xy) * pass.frost.zw;
}
