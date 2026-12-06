#version 450
precision highp float;
precision highp int;
// Fast-path multi-instance slice/texture shader: zero storage buffer traffic
// in the fragment stage, 3 varyings (vs 20 in compose), no branches.

layout(set = 1, binding = 0) uniform sampler2D surface_texture;

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_limits;
layout(location = 2) flat in mediump float v_opacity;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const mediump vec4 texel =
      textureLod(surface_texture, clamp(v_uv, v_limits.xy, v_limits.zw), 0.0);
  frag_color = texel * v_opacity;
}
