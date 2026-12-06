#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;
// Fast-path material shader for unclipped plain blurs and the flat interior of
// axis-aligned glass surfaces: one frost lookup plus the precomputed affine
// interior color transform and overlay, without refraction, rim lighting or
// SDF/clip loops.
#include "glass.glsl"

layout(set = 1, binding = 0) uniform sampler2D frost_texture;

layout(push_constant) uniform GlassPass {
  uint record;
} pass;

layout(location = 0) in vec2 v_target;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const uint idx = pass.record;
  const vec2 uv = (v_target - glasses[idx].frost.xy) * glasses[idx].frost.zw;
  mediump vec4 material = textureLod(
      frost_texture,
      clamp(uv, glasses[idx].frost_limits.xy, glasses[idx].frost_limits.zw),
      0.0);
  if (glasses[idx].mode == kModeGlass && glasses[idx].color_identity == 0u) {
    const mediump vec4 cr = glasses[idx].color_r;
    const mediump vec4 cg = glasses[idx].color_g;
    const mediump vec4 cb = glasses[idx].color_b;
    const mediump vec3 rgb = vec3(
      dot(cr.xyz, material.rgb) + cr.w * material.a,
      dot(cg.xyz, material.rgb) + cg.w * material.a,
      dot(cb.xyz, material.rgb) + cb.w * material.a
    );
    material = vec4(clamp(rgb, vec3(0.0), vec3(material.a)), material.a);
  }
  const mediump vec4 overlay =
      glasses[idx].mode == kModeGlass ? glasses[idx].overlay : vec4(0.0);
  const mediump float mat_op = glasses[idx].material_opacity;
  const mediump float op = glasses[idx].opacity;
  frag_color = (overlay + material * mat_op * (1.0 - overlay.a)) * op;
}
