#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

#include "clip.glsl"
#include "clip_coverage.glsl"

struct TexQuad {
  vec4 quad;
  vec4 uv_rect;
  vec4 uv_limits;
  vec4 color;
  vec4 params;
  uvec4 flags;
};

layout(std430, set = 0, binding = 6) restrict readonly buffer TexQuads {
  TexQuad tex_quads[];
};

layout(set = 1, binding = 0) uniform sampler2D tex_sampler;

layout(location = 0) in vec2 v_scene;
layout(location = 1) in vec2 v_uv;
layout(location = 2) flat in uint v_index;
layout(location = 0) out mediump vec4 frag_color;

const uint kModeImage = 0u;
const uint kModeGlyphMask = 1u;
const uint kModeGlyphColor = 2u;
const uint kModeGlyphBlur = 3u;

float sampleMask(vec2 uv, vec4 limits, bool use_alpha) {
  if (uv.x < limits.x || uv.x > limits.z || uv.y < limits.y || uv.y > limits.w) {
    return 0.0;
  }
  const vec4 s = textureLod(tex_sampler, uv, 0.0);
  return use_alpha ? s.a : s.r;
}

void main() {
  const TexQuad q = tex_quads[v_index];
  const float clip =
      q.flags.y > 0u ? clipsCoverage(q.flags.z, q.flags.y, v_scene) : 1.0;
  if (clip <= 0.0) {
    frag_color = vec4(0.0);
    return;
  }

  const uint mode = q.flags.x;
  if (mode == kModeImage) {
    const vec2 uv = clamp(v_uv, q.uv_limits.xy, q.uv_limits.zw);
    const vec4 texel = textureLod(tex_sampler, uv, 0.0);
    // Exact 1D AA edge coverage for subpixel image destinations.
    const float ox = max(0.0, min(v_scene.x + 0.5, q.quad.z) - max(v_scene.x - 0.5, q.quad.x));
    const float oy = max(0.0, min(v_scene.y + 0.5, q.quad.w) - max(v_scene.y - 0.5, q.quad.y));
    frag_color = texel * (q.color.a * ox * oy * clip);
    return;
  }

  if (mode == kModeGlyphColor) {
    const vec2 uv = clamp(v_uv, q.uv_limits.xy, q.uv_limits.zw);
    const vec4 texel = textureLod(tex_sampler, uv, 0.0);
    frag_color = texel * (q.color.a * clip);
    return;
  }

  const bool use_alpha = q.flags.w != 0u;
  if (mode == kModeGlyphMask) {
    const vec2 uv = clamp(v_uv, q.uv_limits.xy, q.uv_limits.zw);
    const vec4 s = textureLod(tex_sampler, uv, 0.0);
    float cov = use_alpha ? s.a : s.r;
    const float contrast = q.params.x;
    if (contrast != 1.0) {
      cov = 1.0 - pow(1.0 - cov, contrast);
    }
    frag_color = q.color * (cov * clip);
    return;
  }

  // kModeGlyphBlur: bounded 2D Gaussian blur of a single glyph inside its
  // atlas cell (`uv_limits` zero-padding prevents neighbor bleed).
  const float sigma = max(q.params.y, 0.25);
  const float inv_2s2 = 0.5 / (sigma * sigma);
  // 9x9 kernel covering [-2.6*sigma, +2.6*sigma] with dense bilinear taps
  // so thin glyph strokes never fall between taps.
  const float step_px = clamp((2.6 * sigma) / 4.0, 0.75, 2.0);
  const vec2 step_uv = vec2(step_px * q.params.z, step_px * q.params.w);
  float sum_w = 0.0;
  float sum_v = 0.0;
  for (int dy = -4; dy <= 4; ++dy) {
    const float fy = float(dy) * step_px;
    const float wy = exp(-fy * fy * inv_2s2);
    for (int dx = -4; dx <= 4; ++dx) {
      const float fx = float(dx) * step_px;
      const float w = wy * exp(-fx * fx * inv_2s2);
      const vec2 su = v_uv + vec2(float(dx), float(dy)) * step_uv;
      sum_v += w * sampleMask(su, q.uv_limits, use_alpha);
      sum_w += w;
    }
  }
  const float cov = sum_w > 0.0 ? (sum_v / sum_w) : 0.0;
  frag_color = q.color * (cov * clip);
}
