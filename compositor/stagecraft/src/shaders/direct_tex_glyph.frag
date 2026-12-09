#version 450
#ifdef BINDLESS
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_nonuniform_qualifier : require
#endif
precision highp float;
precision highp int;

// Ultra-lean unclipped crisp glyph shader: zero SSBO traffic, zero clips,
// discards transparent atlas pixels to skip gamma pow() and tile blends.
#ifdef BINDLESS
#include "bindless_sample.glsl"
#else
layout(set = 1, binding = 0) uniform sampler2D tex_sampler;
#endif

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_limits;
layout(location = 2) flat in mediump vec4 v_color;
layout(location = 3) flat in mediump float v_contrast;
layout(location = 4) flat in uint v_mode_ch;
#ifdef BINDLESS
layout(location = 5) flat in uint v_tex_slot;
#endif
layout(location = 0) out mediump vec4 frag_color;

void main() {
#ifdef BINDLESS
  const mediump vec4 texel = sampleBindless(v_tex_slot, clamp(v_uv, v_limits.xy, v_limits.zw));
#else
  const mediump vec4 texel =
      textureLod(tex_sampler, clamp(v_uv, v_limits.xy, v_limits.zw), 0.0);
#endif
  if ((v_mode_ch & 3u) == 1u) {
    mediump float cov = ((v_mode_ch & 4u) != 0u) ? texel.a : texel.r;
    if (cov <= 0.0) {
      discard;
    }
    if (v_contrast != 1.0) {
      cov = 1.0 - pow(1.0 - cov, v_contrast);
    }
    frag_color = v_color * cov;
    return;
  }
  frag_color = texel * v_color.a;
}
