#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

#include "clip.glsl"
#include "clip_coverage.glsl"
#include "shape_record.glsl"
#include "shape_rrect.glsl"

struct GradStop {
  vec4 color;
  float stop;
  float inv_delta;
  vec2 _pad;
};

layout(std430, set = 0, binding = 5) restrict readonly buffer GradStops {
  GradStop grad_stops[];
};

layout(location = 0) in vec2 v_scene;
layout(location = 1) flat in uint v_index;
layout(location = 0) out mediump vec4 frag_color;

const uint kShapeRRect = 0u;
const float kTwoOverSqrtPi = 1.1283791670955126;

float computeErf7(float x) {
  x *= kTwoOverSqrtPi;
  float xx = x * x;
  x = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
  return x / sqrt(1.0 + x * x);
}

float tileParam(float t, float mode) {
  if (mode < 0.5) {
    return clamp(t, 0.0, 1.0);
  }
  if (mode < 1.5) {
    return fract(t);
  }
  // Mirror: triangular wave in [0, 1].
  return abs(mod(t - 1.0, 2.0) - 1.0);
}

vec4 evalLinearGradient(vec2 p, Shape s) {
  const vec2 start_to_p = p - s.params1.xy;
  float t = dot(start_to_p, s.params1.zw);
  const float tile_mode = s.params0.z;
  if ((t < 0.0 || t > 1.0) && tile_mode > 2.5) {
    return vec4(0.0);
  }
  t = tileParam(t, tile_mode);
  const uint first = s.aux.y;
  const uint count = s.flags.z;
  vec4 straight = grad_stops[first].color;
  if (t >= grad_stops[first + count - 1u].stop) {
    straight = grad_stops[first + count - 1u].color;
  } else {
    for (uint i = 1u; i < count; ++i) {
      const GradStop prev = grad_stops[first + i - 1u];
      const GradStop curr = grad_stops[first + i];
      if (t >= prev.stop && t <= curr.stop) {
        if (curr.inv_delta > 1000.0) {
          straight = curr.color;
        } else {
          const float ratio = (t - prev.stop) * curr.inv_delta;
          straight = mix(prev.color, curr.color, ratio);
        }
        break;
      }
    }
  }
  // Premultiply after straight-alpha interpolation, matching Impeller.
  return vec4(straight.rgb * straight.a, straight.a) * s.color.a;
}

void main() {
  const Shape s = shapes[v_index];
  const vec2 p = v_scene;
  const float clip =
      s.flags.y > 0u ? clipsCoverage(s.aux.x, s.flags.y, p) : 1.0;
  if (clip <= 0.0) {
    frag_color = vec4(0.0);
    return;
  }

  if (s.flags.x == kShapeRRect) {
    const float cov = rrectCoverage(
        p, s.rect, s.radii_top, s.radii_bottom, s.params0.x, s.params0.y > 0.5);
    const vec4 paint = s.flags.z > 0u ? evalLinearGradient(p, s) : s.color;
    frag_color = paint * (cov * s.params0.w * clip);
    return;
  }

  // kShapeRRectBlur: mirrors Impeller's rrect_blur.frag (Raph Levien analytical
  // blurred RRect). Filled paths always route to shape_path[_clipped].frag.
  const vec2 local = p - s.rect.xy;
  const vec2 centered = abs(local - s.params0.xy);
  const vec2 adjusted = centered - s.params0.zw;
  const float r1 = s.params1.x;
  const float exponent = s.params1.y;
  const float exponent_inv = s.params1.z;
  const vec2 pos_adj = max(adjusted, vec2(0.0));
  const float px_pow = pos_adj.x > 0.0 ? pow(pos_adj.x, exponent) : 0.0;
  const float py_pow = pos_adj.y > 0.0 ? pow(pos_adj.y, exponent) : 0.0;
  const float sum_pow = px_pow + py_pow;
  const float d_pos = sum_pow > 0.0 ? pow(sum_pow, exponent_inv) : 0.0;
  const float d_neg = min(max(adjusted.x, adjusted.y), 0.0);
  const float d = d_pos + d_neg - r1;
  const float s_inv = s.params2.x;
  const float min_edge = s.params2.y;
  const float scale = s.params2.z;
  const float z =
      scale * (computeErf7(s_inv * (min_edge + d)) - computeErf7(s_inv * d));
  frag_color = s.color * (clamp(z, 0.0, 1.0) * s.params2.w * clip);
}
