#version 450
#extension GL_GOOGLE_include_directive : require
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
layout(location = 0) out vec4 frag_color;

void main() {
  const uint idx = pass.record;
  const vec2 uv = (v_target - glasses[idx].frost.xy) * glasses[idx].frost.zw;
  vec4 material = textureLod(
      frost_texture,
      clamp(uv, glasses[idx].frost_limits.xy, glasses[idx].frost_limits.zw),
      0.0);
  if (glasses[idx].mode == kModeGlass && glasses[idx].color_identity == 0u) {
    const vec3 rgb = vec3(
      dot(glasses[idx].color_r.xyz, material.rgb) + glasses[idx].color_r.w * material.a,
      dot(glasses[idx].color_g.xyz, material.rgb) + glasses[idx].color_g.w * material.a,
      dot(glasses[idx].color_b.xyz, material.rgb) + glasses[idx].color_b.w * material.a
    );
    material = vec4(clamp(rgb, vec3(0.0), vec3(material.a)), material.a);
  }
  const vec4 overlay = glasses[idx].mode == kModeGlass ? glasses[idx].overlay : vec4(0.0);
  frag_color = (overlay + material * glasses[idx].material_opacity * (1.0 - overlay.a)) *
               glasses[idx].opacity;
}
