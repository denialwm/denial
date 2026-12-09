#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;
// Fast-path shader for the flat interior of an ungraded, axis-aligned
// translucent window over plain blur or glass: reads only push constants (zero
// storage buffer traffic in the fragment stage) and vertex-interpolated UVs.
#define WINDOW_GLASS_FLAT_PASS
#include "glass_color.glsl"

layout(set = 1, binding = 0) uniform sampler2D surface_texture;
layout(set = 1, binding = 1) uniform sampler2D frost_texture;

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
      backdrop = applyGlassColor(backdrop, pass.color_r, pass.color_g, pass.color_b);
    }
    surface += backdrop * (1.0 - surface.a);
  }
  frag_color = surface * pass.layer_opacity;
}
