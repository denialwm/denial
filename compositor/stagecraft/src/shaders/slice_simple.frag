#version 450
precision highp float;
precision highp int;
// Fast-path single-instance slice/texture shader: zero storage buffer traffic
// in the fragment stage, one varying, minimal register footprint.

layout(set = 1, binding = 0) uniform sampler2D surface_texture;

layout(push_constant) uniform SliceSimplePass {
  vec4 limits;
  float opacity;
} pass;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const mediump vec4 texel =
      textureLod(surface_texture, clamp(v_uv, pass.limits.xy, pass.limits.zw), 0.0);
  frag_color = texel * pass.opacity;
}
