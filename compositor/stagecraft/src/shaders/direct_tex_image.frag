#version 450
precision highp float;
precision highp int;

// Ultra-lean unclipped direct-draw RGBA image shader: zero SSBO traffic, zero
// clips, zero branches, minimal register footprint on Mali-G68 and Adreno 722.
layout(set = 1, binding = 0) uniform sampler2D tex_sampler;

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_limits;
layout(location = 2) flat in mediump float v_alpha;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const mediump vec4 texel =
      textureLod(tex_sampler, clamp(v_uv, v_limits.xy, v_limits.zw), 0.0);
  frag_color = texel * v_alpha;
}
