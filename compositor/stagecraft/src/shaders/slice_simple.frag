#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;
// Fast-path single-instance slice/texture shader: no clips, no look grading,
// no window SDF, no backing strip. Minimal register footprint for full wave
// occupancy on mobile GPUs.
#include "draw.glsl"

layout(set = 1, binding = 0) uniform sampler2D surface_texture;

layout(push_constant) uniform SingleDrawPass {
  uint draw;
} pass;

layout(location = 0) in vec2 v_local;
layout(location = 1) in vec3 v_scene;
layout(location = 2) in vec2 v_uv;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const vec4 limits = draws[pass.draw].limits;
  const mediump float opacity = draws[pass.draw].params.y;
  const mediump vec4 texel =
      textureLod(surface_texture, clamp(v_uv, limits.xy, limits.zw), 0.0);
  frag_color = texel * opacity;
}
