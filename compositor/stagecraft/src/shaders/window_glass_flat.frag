#version 450
precision highp float;
precision highp int;
// Fast-path shader for the flat interior of an ungraded, axis-aligned
// translucent window over plain blur or glass: reads only push constants (zero
// storage buffer traffic in the fragment stage) and vertex-interpolated UVs.

layout(set = 1, binding = 0) uniform sampler2D surface_texture;
layout(set = 1, binding = 1) uniform sampler2D frost_texture;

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

layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec2 v_frost_uv;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const mediump vec4 texel =
      textureLod(surface_texture, clamp(v_uv, pass.limits.xy, pass.limits.zw), 0.0);
  mediump vec4 surface = texel * pass.surface_opacity;
  if ((pass.alpha_threshold < 0.0 ||
       (surface.a > 0.0 && float(surface.a) > pass.alpha_threshold)) &&
      surface.a < 1.0 - 1.0 / 1024.0) {
    mediump vec4 backdrop = textureLod(
        frost_texture,
        clamp(v_frost_uv, pass.frost_limits.xy, pass.frost_limits.zw),
        0.0);
    if (pass.apply_color != 0u) {
      const mediump vec4 cr = pass.color_r;
      const mediump vec4 cg = pass.color_g;
      const mediump vec4 cb = pass.color_b;
      const mediump vec3 rgb = vec3(
          dot(cr.xyz, backdrop.rgb) + cr.w * backdrop.a,
          dot(cg.xyz, backdrop.rgb) + cg.w * backdrop.a,
          dot(cb.xyz, backdrop.rgb) + cb.w * backdrop.a);
      backdrop = vec4(clamp(rgb, vec3(0.0), vec3(backdrop.a)), backdrop.a);
    }
    surface += backdrop * (1.0 - surface.a);
  }
  frag_color = surface * pass.layer_opacity;
}
