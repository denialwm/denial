#version 450
#extension GL_GOOGLE_include_directive : require
#ifdef BINDLESS
#extension GL_EXT_nonuniform_qualifier : require
#endif
precision highp float;
precision highp int;

// Ultra-lean single-tap fragment shader for crisp direct-draw textured quads:
//   mode 0: RGBA image (drawImageRect, premultiplied)
//   mode 1: Alpha-mask glyph (drawText, R8/A8 atlas + FreeType gamma contrast)
//   mode 2: Color glyph / emoji (drawText, RGBA8 atlas)
// Blurred text shadows run in direct_tex_blur.frag so this hot path keeps
// minimal register pressure on Mali-G68 and Adreno 722.
#include "clip.glsl"
#include "clip_coverage.glsl"
#include "tex_quad.glsl"
#ifdef BINDLESS
#include "bindless_sample.glsl"
#else
layout(set = 1, binding = 0) uniform sampler2D tex_sampler;
#endif

layout(location = 0) in vec2 v_scene;
layout(location = 1) in vec2 v_uv;
layout(location = 2) flat in uint v_index;
layout(location = 0) out mediump vec4 frag_color;

const uint kModeImage = 0u;
const uint kModeGlyphMask = 1u;

void main() {
  const TexQuad q = tex_quads[v_index];
  const float clip =
      q.flags.y > 0u ? clipsCoverage(q.flags.z, q.flags.y, v_scene) : 1.0;
  if (clip <= 0.0) {
    discard;
  }

  const vec2 uv = clamp(v_uv, q.uv_limits.xy, q.uv_limits.zw);
#ifdef BINDLESS
  const mediump vec4 texel = sampleBindless(tex_indices[v_index], uv);
#else
  const mediump vec4 texel = textureLod(tex_sampler, uv, 0.0);
#endif
  const uint mode = q.flags.x & 3u;
  if (mode == kModeImage) {
    const float ox = max(0.0, min(v_scene.x + 0.5, q.quad.z) - max(v_scene.x - 0.5, q.quad.x));
    const float oy = max(0.0, min(v_scene.y + 0.5, q.quad.w) - max(v_scene.y - 0.5, q.quad.y));
    const mediump float alpha = q.color.a * ox * oy * clip;
    frag_color = texel * alpha;
    return;
  }

  if (mode == kModeGlyphMask) {
    mediump float cov = (q.flags.w != 0u) ? texel.a : texel.r;
    const mediump float contrast = q.params.x;
    if (contrast != 1.0) {
      cov = 1.0 - pow(1.0 - cov, contrast);
    }
    const mediump vec4 col = q.color;
    const mediump float alpha = cov * clip;
    frag_color = col * alpha;
    return;
  }

  // kModeGlyphColor
  const mediump float alpha = q.color.a * clip;
  frag_color = texel * alpha;
}
