#version 450
precision highp float;
precision highp int;
// Fast-path material shader for unclipped plain blurs and the flat interior of
// axis-aligned glass surfaces: reads only push constants (zero storage buffer
// traffic in the fragment stage) and vertex-interpolated frost UVs.

layout(set = 1, binding = 0) uniform sampler2D frost_texture;

layout(push_constant) uniform GlassFlatPass {
  vec4 frost_limits;
  vec4 color_r;
  vec4 color_g;
  vec4 color_b;
  vec4 overlay;
  float mat_op;
  float op;
  uint apply_color;
  uint _pad;
} pass;

layout(location = 0) in vec2 v_frost_uv;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  mediump vec4 material = textureLod(
      frost_texture,
      clamp(v_frost_uv, pass.frost_limits.xy, pass.frost_limits.zw),
      0.0);
  if (pass.apply_color != 0u) {
    const mediump vec4 cr = pass.color_r;
    const mediump vec4 cg = pass.color_g;
    const mediump vec4 cb = pass.color_b;
    const mediump vec3 rgb = vec3(
      dot(cr.xyz, material.rgb) + cr.w * material.a,
      dot(cg.xyz, material.rgb) + cg.w * material.a,
      dot(cb.xyz, material.rgb) + cb.w * material.a
    );
    material = vec4(clamp(rgb, vec3(0.0), vec3(material.a)), material.a);
  }
  const mediump vec4 overlay = pass.overlay;
  const mediump float mat_op = pass.mat_op;
  const mediump float op = pass.op;
  frag_color = (overlay + material * mat_op * (1.0 - overlay.a)) * op;
}
