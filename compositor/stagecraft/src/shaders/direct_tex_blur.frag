#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// 37-tap circular 7x7 Gaussian blur for alpha-mask text shadows
// (drawText[blur_mask]): drops the 12 negligible outer corners of 7x7
// (2.2x fewer texture reads than 9x9), with zero exp() calls and zero SSBO
// reads in the fragment stage. Compiled without clips (default fast path)
// and with -DWITH_CLIPS for clipped blurred text.
#ifdef WITH_CLIPS
#include "clip.glsl"
#include "clip_coverage.glsl"
#endif

layout(set = 1, binding = 0) uniform sampler2D tex_sampler;

layout(location = 0) in vec2 v_scene;
layout(location = 1) in vec2 v_uv;
layout(location = 2) flat in vec4 v_limits;
layout(location = 3) flat in mediump vec4 v_color;
layout(location = 4) flat in vec2 v_step_uv;
layout(location = 5) flat in mediump vec4 v_weights;
layout(location = 6) flat in uvec4 v_clip_flags;
layout(location = 0) out mediump vec4 frag_color;

mediump float sampleMaskX(float x, float y, vec2 lim_x, bool use_alpha) {
  if (x < lim_x.x || x > lim_x.y) {
    return 0.0;
  }
  const mediump vec4 s = textureLod(tex_sampler, vec2(x, y), 0.0);
  return use_alpha ? s.a : s.r;
}

mediump float row7(float y, float sx, mediump vec4 w, vec4 lim, bool use_alpha) {
  if (y < lim.y || y > lim.w) {
    return 0.0;
  }
  const vec2 lx = lim.xz;
  return w.w * (sampleMaskX(v_uv.x - 3.0 * sx, y, lx, use_alpha) +
                sampleMaskX(v_uv.x + 3.0 * sx, y, lx, use_alpha)) +
         w.z * (sampleMaskX(v_uv.x - 2.0 * sx, y, lx, use_alpha) +
                sampleMaskX(v_uv.x + 2.0 * sx, y, lx, use_alpha)) +
         w.y * (sampleMaskX(v_uv.x - sx, y, lx, use_alpha) +
                sampleMaskX(v_uv.x + sx, y, lx, use_alpha)) +
         w.x * sampleMaskX(v_uv.x, y, lx, use_alpha);
}

mediump float row5(float y, float sx, mediump vec4 w, vec4 lim, bool use_alpha) {
  if (y < lim.y || y > lim.w) {
    return 0.0;
  }
  const vec2 lx = lim.xz;
  return w.z * (sampleMaskX(v_uv.x - 2.0 * sx, y, lx, use_alpha) +
                sampleMaskX(v_uv.x + 2.0 * sx, y, lx, use_alpha)) +
         w.y * (sampleMaskX(v_uv.x - sx, y, lx, use_alpha) +
                sampleMaskX(v_uv.x + sx, y, lx, use_alpha)) +
         w.x * sampleMaskX(v_uv.x, y, lx, use_alpha);
}

mediump float row3(float y, float sx, mediump vec4 w, vec4 lim, bool use_alpha) {
  if (y < lim.y || y > lim.w) {
    return 0.0;
  }
  const vec2 lx = lim.xz;
  return w.y * (sampleMaskX(v_uv.x - sx, y, lx, use_alpha) +
                sampleMaskX(v_uv.x + sx, y, lx, use_alpha)) +
         w.x * sampleMaskX(v_uv.x, y, lx, use_alpha);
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
  const float sx = v_step_uv.x;
  const float sy = v_step_uv.y;
  if (v_uv.x + 3.0 * sx < lim.x || v_uv.x - 3.0 * sx > lim.z ||
      v_uv.y + 3.0 * sy < lim.y || v_uv.y - 3.0 * sy > lim.w) {
    discard;
  }
  const bool use_alpha = v_clip_flags.z != 0u;
  const mediump vec4 w = v_weights;

  const mediump float acc =
      w.w * (row3(v_uv.y - 3.0 * sy, sx, w, lim, use_alpha) +
             row3(v_uv.y + 3.0 * sy, sx, w, lim, use_alpha)) +
      w.z * (row5(v_uv.y - 2.0 * sy, sx, w, lim, use_alpha) +
             row5(v_uv.y + 2.0 * sy, sx, w, lim, use_alpha)) +
      w.y * (row7(v_uv.y - sy, sx, w, lim, use_alpha) +
             row7(v_uv.y + sy, sx, w, lim, use_alpha)) +
      w.x * row7(v_uv.y, sx, w, lim, use_alpha);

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
