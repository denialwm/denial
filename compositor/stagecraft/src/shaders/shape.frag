#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

#include "clip.glsl"
#include "clip_coverage.glsl"

struct Shape {
  vec4 quad;
  vec4 rect;
  vec4 radii_top;
  vec4 radii_bottom;
  vec4 color;
  vec4 params0;
  vec4 params1;
  vec4 params2;
  uvec4 flags;
  uvec4 aux;
};

struct GradStop {
  vec4 color;
  float stop;
  float inv_delta;
  vec2 _pad;
};

layout(std430, set = 0, binding = 4) restrict readonly buffer Shapes {
  Shape shapes[];
};

layout(std430, set = 0, binding = 5) restrict readonly buffer GradStops {
  GradStop grad_stops[];
};

layout(location = 0) in vec2 v_scene;
layout(location = 1) flat in uint v_index;
layout(location = 0) out mediump vec4 frag_color;

const uint kShapeRRect = 0u;
const uint kShapeRRectBlur = 1u;
const uint kShapePath = 2u;

const float kTwoOverSqrtPi = 1.1283791670955126;

float computeErf7(float x) {
  x *= kTwoOverSqrtPi;
  float xx = x * x;
  x = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
  return x / sqrt(1.0 + x * x);
}

// Gradient-normalized signed distance to a rounded rectangle with arbitrary
// per-corner elliptical radii (covers rects, rounded rects, circles, ovals).
// Units are physical pixels (|grad| == 1 on the boundary).
float rrectDistance(vec2 p, vec4 rect, vec4 radii_top, vec4 radii_bottom) {
  const vec2 ul = radii_top.xy;
  const vec2 ur = radii_top.zw;
  const vec2 lr = radii_bottom.xy;
  const vec2 ll = radii_bottom.zw;

  vec2 radius = vec2(0.0);
  vec2 corner = vec2(0.0);
  if (p.x < rect.x + ul.x && p.y < rect.y + ul.y) {
    radius = ul;
    corner = rect.xy + ul;
  } else if (p.x > rect.z - ur.x && p.y < rect.y + ur.y) {
    radius = ur;
    corner = vec2(rect.z - ur.x, rect.y + ur.y);
  } else if (p.x > rect.z - lr.x && p.y > rect.w - lr.y) {
    radius = lr;
    corner = rect.zw - lr;
  } else if (p.x < rect.x + ll.x && p.y > rect.w - ll.y) {
    radius = ll;
    corner = vec2(rect.x + ll.x, rect.w - ll.y);
  }

  if (radius.x > 0.0 && radius.y > 0.0) {
    const vec2 q = (p - corner) / radius;
    const float k0 = length(q);
    if (k0 < 1e-6) {
      return -min(radius.x, radius.y);
    }
    const float k1 = length(q / radius);
    return k0 * (k0 - 1.0) / max(k1, 1e-6);
  }
  return max(max(rect.x - p.x, p.x - rect.z), max(rect.y - p.y, p.y - rect.w));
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

// 4x Rotated Grid Supersampled (RGSS) polygon coverage from edges[] SSBO,
// loading each edge once for all 4 MSAA subpixel samples.
float pathCoverage4x(uint first, uint count, bool even_odd, vec4 bounds, vec2 p) {
  if (p.x + 0.5 < bounds.x || p.x - 0.5 >= bounds.z ||
      p.y + 0.5 < bounds.y || p.y - 0.5 >= bounds.w) {
    return 0.0;
  }
  const vec4 qx = p.x + vec4(-0.125,  0.375, -0.375,  0.125);
  const vec4 qy = p.y + vec4(-0.375, -0.125,  0.125,  0.375);
  ivec4 winding = ivec4(0);
  for (uint i = first; i < first + count; ++i) {
    const vec4 e = edges[i];
    const float ey_min = min(e.y, e.w);
    const float ey_max = max(e.y, e.w);
    if (p.y + 0.5 < ey_min || p.y - 0.5 > ey_max || max(e.x, e.z) <= p.x - 0.5) {
      continue;
    }
    const bvec4 c0 = lessThanEqual(vec4(e.y), qy);
    const bvec4 c1 = lessThanEqual(vec4(e.w), qy);
    const bvec4 crossed = notEqual(c0, c1);
    if (any(crossed)) {
      const bool up = e.w > e.y;
      const int dir = up ? 1 : -1;
      if (min(e.x, e.z) > p.x + 0.5) {
        if (crossed.x) winding.x += dir;
        if (crossed.y) winding.y += dir;
        if (crossed.z) winding.z += dir;
        if (crossed.w) winding.w += dir;
      } else {
        const vec4 lhs = (qy - e.y) * (e.z - e.x);
        const vec4 rhs = (qx - e.x) * (e.w - e.y);
        const bvec4 right = up ? greaterThan(lhs, rhs) : lessThan(lhs, rhs);
        if (crossed.x && right.x) winding.x += dir;
        if (crossed.y && right.y) winding.y += dir;
        if (crossed.z && right.z) winding.z += dir;
        if (crossed.w && right.w) winding.w += dir;
      }
    }
  }
  bvec4 inside = even_odd ? notEqual(winding & ivec4(1), ivec4(0))
                          : notEqual(winding, ivec4(0));
  return dot(vec4(inside), vec4(0.25));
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

  const uint kind = s.flags.x;
  if (kind == kShapeRRect) {
    const float stroke_w = s.params0.x;
    const bool aa = s.params0.y > 0.5;
    const bool no_radii =
        all(equal(s.radii_top, vec4(0.0))) && all(equal(s.radii_bottom, vec4(0.0)));
    float cov;
    if (no_radii && stroke_w <= 0.0) {
      if (aa) {
        // Exact separable 1D box overlap of [p-0.5, p+0.5] with [l, r].
        const float ox = max(0.0, min(p.x + 0.5, s.rect.z) - max(p.x - 0.5, s.rect.x));
        const float oy = max(0.0, min(p.y + 0.5, s.rect.w) - max(p.y - 0.5, s.rect.y));
        cov = ox * oy;
      } else {
        cov = (p.x >= s.rect.x && p.x < s.rect.z && p.y >= s.rect.y && p.y < s.rect.w)
                  ? 1.0
                  : 0.0;
      }
    } else {
      const float dist = rrectDistance(p, s.rect, s.radii_top, s.radii_bottom);
      if (stroke_w > 0.0) {
        const float half_w = 0.5 * stroke_w;
        if (aa) {
          const float outer = clamp(0.5 - (dist - half_w), 0.0, 1.0);
          const float inner = clamp(0.5 - (dist + half_w), 0.0, 1.0);
          cov = outer - inner;
        } else {
          cov = abs(dist) <= half_w ? 1.0 : 0.0;
        }
      } else {
        cov = aa ? clamp(0.5 - dist, 0.0, 1.0) : (dist <= 0.0 ? 1.0 : 0.0);
      }
    }
    const vec4 paint = s.flags.z > 0u ? evalLinearGradient(p, s) : s.color;
    frag_color = paint * (cov * s.params0.w * clip);
    return;
  }

  if (kind == kShapeRRectBlur) {
    // Mirrors Impeller's rrect_blur.frag (Raph Levien analytical blurred RRect).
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
    return;
  }

  // kShapePath: filled vector path via edges[] SSBO.
  const bool aa = s.params0.x > 0.5;
  const bool even_odd = s.flags.w != 0u;
  const float cov = aa
      ? pathCoverage4x(s.aux.y, s.flags.z, even_odd, s.rect, p)
      : pathCoverage(uvec4(s.aux.y, s.flags.z, s.flags.w, 1u), s.rect, p);
  frag_color = s.color * (cov * s.params0.w * clip);
}
