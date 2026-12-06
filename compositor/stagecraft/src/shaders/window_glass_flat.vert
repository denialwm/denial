#version 450
#extension GL_GOOGLE_include_directive : require
#include "draw.glsl"

layout(push_constant) uniform WindowGlassFlatPass {
  vec4 limits;
  vec4 frost_limits;
  vec4 color_r;
  vec4 color_g;
  vec4 color_b;
  vec4 frost;
  vec2 target_size;
  float surface_opacity;
  float layer_opacity;
  float alpha_threshold;
  uint apply_color;
} pass;

layout(location = 0) out vec2 v_uv;
layout(location = 1) out vec2 v_frost_uv;

void main() {
  const uint index = gl_InstanceIndex;
  const vec4 quad = draws[index].quad;
  const vec2 corner = vec2((gl_VertexIndex & 1) != 0 ? quad.z : quad.x,
                           (gl_VertexIndex & 2) != 0 ? quad.w : quad.y);
  const vec3 p = vec3(corner, 1.0);
  const vec3 ndc = vec3(dot(draws[index].ndc0.xyz, p),
                        dot(draws[index].ndc1.xyz, p),
                        dot(draws[index].ndc2.xyz, p));
  gl_Position = vec4(ndc.xy, 0.0, ndc.z);
  v_uv = vec2(dot(draws[index].uv_x.xyz, p), dot(draws[index].uv_y.xyz, p));
  const vec2 ndc_xy = ndc.xy / ndc.z;
  const vec2 target = vec2(ndc_xy.x * 0.5 + 0.5, 0.5 - ndc_xy.y * 0.5) * pass.target_size;
  v_frost_uv = (target - pass.frost.xy) * pass.frost.zw;
}
