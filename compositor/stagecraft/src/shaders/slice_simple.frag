#version 450
precision highp float;
precision highp int;
// Fast-path slice/texture shader: zero storage buffer traffic in the fragment
// stage. Single-instance reads push constants; -DBATCH reads flat varyings.

layout(set = 1, binding = 0) uniform sampler2D surface_texture;

layout(location = 0) in vec2 v_uv;
#ifdef BATCH
layout(location = 1) flat in vec4 v_limits;
layout(location = 2) flat in mediump float v_opacity;
#else
layout(push_constant) uniform SliceSimplePass {
  vec4 limits;
  float opacity;
} pass;
#endif
layout(location = 0) out mediump vec4 frag_color;

void main() {
#ifdef BATCH
  const vec4 limits = v_limits;
  const mediump float opacity = v_opacity;
#else
  const vec4 limits = pass.limits;
  const mediump float opacity = pass.opacity;
#endif
  const mediump vec4 texel =
      textureLod(surface_texture, clamp(v_uv, limits.xy, limits.zw), 0.0);
  frag_color = texel * opacity;
}
