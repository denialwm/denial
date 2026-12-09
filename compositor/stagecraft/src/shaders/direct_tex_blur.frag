#version 450
#extension GL_GOOGLE_include_directive : require
#ifdef BINDLESS
#extension GL_EXT_nonuniform_qualifier : require
#endif
precision highp float;
precision highp int;

// Bilinearly-paired 5x5 circular 9x9 Gaussian blur for alpha-mask text shadows
// (drawText[blur_mask]): 21 bilinear texture reads (or 9 for small sigma) vs
// 37 scalar reads, with zero exp() calls and zero SSBO reads in the fragment
// stage. Compiled without clips (default fast path) and with -DWITH_CLIPS for
// clipped blurred text.
#ifdef WITH_CLIPS
#include "clip.glsl"
#include "clip_coverage.glsl"
#endif

#ifdef BINDLESS
#include "bindless_sample.glsl"
#else
layout(set = 1, binding = 0) uniform sampler2D tex_sampler;
#endif

layout(location = 0) in vec2 v_scene;
layout(location = 1) in vec2 v_uv;
layout(location = 2) flat in vec4 v_limits;
layout(location = 3) flat in mediump vec4 v_color;
layout(location = 4) flat in vec4 v_offsets;
layout(location = 5) flat in mediump vec3 v_weights;
layout(location = 6) flat in uvec4 v_clip_flags;
layout(location = 0) out mediump vec4 frag_color;

mediump float sampleMaskX(float x, float y, vec2 lim_x, bool use_alpha) {
  if (x < lim_x.x || x > lim_x.y) {
    return 0.0;
  }
#ifdef BINDLESS
  const mediump vec4 s = textureLod(
      sampler2D(bindless_textures[nonuniformEXT(v_clip_flags.w)], bindless_sampler_linear),
      vec2(x, y), 0.0);
#else
  const mediump vec4 s = textureLod(tex_sampler, vec2(x, y), 0.0);
#endif
  return use_alpha ? s.a : s.r;
}

mediump float row5(float y, vec2 ox, mediump vec3 w, vec4 lim, bool use_alpha) {
  if (y < lim.y || y > lim.w) {
    return 0.0;
  }
  const vec2 lx = lim.xz;
  mediump float sum =
      w.x * sampleMaskX(v_uv.x, y, lx, use_alpha) +
      w.y * (sampleMaskX(v_uv.x - ox.x, y, lx, use_alpha) +
             sampleMaskX(v_uv.x + ox.x, y, lx, use_alpha));
  if (w.z > 0.0) {
    sum += w.z * (sampleMaskX(v_uv.x - ox.y, y, lx, use_alpha) +
                  sampleMaskX(v_uv.x + ox.y, y, lx, use_alpha));
  }
  return sum;
}

mediump float row3(float y, float ox1, mediump vec3 w, vec4 lim, bool use_alpha) {
  if (y < lim.y || y > lim.w) {
    return 0.0;
  }
  const vec2 lx = lim.xz;
  return w.x * sampleMaskX(v_uv.x, y, lx, use_alpha) +
         w.y * (sampleMaskX(v_uv.x - ox1, y, lx, use_alpha) +
                sampleMaskX(v_uv.x + ox1, y, lx, use_alpha));
}

void main() {
#ifdef WITH_CLIPS
  const float clip =
      v_clip_flags.x > 0u ? clipsCoverage(v_clip_flags.y, v_clip_flags.x, v_scene) : 1.0;
  if (clip <= 0.0) {
    discard;
  }
#endif

  const vec4 lim = v_limits;
  const vec2 ox = v_offsets.xy;
  const vec2 oy = v_offsets.zw;
  const mediump vec3 w = v_weights;
  const float max_x = w.z > 0.0 ? ox.y : ox.x;
  const float max_y = w.z > 0.0 ? oy.y : oy.x;
  if (v_uv.x + max_x < lim.x || v_uv.x - max_x > lim.z ||
      v_uv.y + max_y < lim.y || v_uv.y - max_y > lim.w) {
    discard;
  }
  const bool use_alpha = v_clip_flags.z != 0u;

  mediump float acc =
      w.x * row5(v_uv.y, ox, w, lim, use_alpha) +
      w.y * (row5(v_uv.y - oy.x, ox, w, lim, use_alpha) +
             row5(v_uv.y + oy.x, ox, w, lim, use_alpha));
  if (w.z > 0.0) {
    acc += w.z * (row3(v_uv.y - oy.y, ox.x, w, lim, use_alpha) +
                  row3(v_uv.y + oy.y, ox.x, w, lim, use_alpha));
  }

  if (acc <= 0.0) {
    discard;
  }
#ifdef WITH_CLIPS
  const mediump float c = clip;
  frag_color = v_color * (acc * c);
#else
  frag_color = v_color * acc;
#endif
}
