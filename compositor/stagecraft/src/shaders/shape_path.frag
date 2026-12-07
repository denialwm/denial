#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Dedicated low-register fragment shader for filled polygon paths (drawPath):
// no gradient loop, no rrect SDF, no blur erf, and no shapes[] SSBO reads.
// Compiled without clips (default) and with -DWITH_CLIPS when clipped.
#ifdef WITH_CLIPS
#include "clip.glsl"
#include "clip_coverage.glsl"
#else
layout(std430, set = 0, binding = 3) restrict readonly buffer Edges {
  vec4 edges[];
};
#endif

layout(location = 0) in vec2 v_scene;
layout(location = 1) flat in mediump vec4 v_color;
layout(location = 2) flat in uvec4 v_path;
layout(location = 3) flat in uvec4 v_clip_flags;
layout(location = 0) out mediump vec4 frag_color;

float evalPathCoverage(vec2 p, uint first, uint count, bool even_odd, bool aa) {
  int winding = 0;
  float min_d2 = 1e20;
  const uint end = first + count;
  for (uint i = first; i < end; ++i) {
    const vec4 e = edges[i];
    if ((e.y <= p.y) != (e.w <= p.y)) {
      const float x = e.x + (p.y - e.y) * (e.z - e.x) / (e.w - e.y);
      if (x > p.x) {
        winding += (e.w > e.y) ? 1 : -1;
      }
    }
    if (aa) {
      const vec2 ab = e.zw - e.xy;
      const float len2 = dot(ab, ab);
      if (len2 > 1e-10) {
        const float t = clamp(dot(p - e.xy, ab) / len2, 0.0, 1.0);
        const vec2 d = p - (e.xy + ab * t);
        min_d2 = min(min_d2, dot(d, d));
      }
    }
  }
  const bool inside = even_odd ? ((winding & 1) != 0) : (winding != 0);
  if (!aa) {
    return inside ? 1.0 : 0.0;
  }
  const float signed_d = inside ? -sqrt(min_d2) : sqrt(min_d2);
  return clamp(0.5 - signed_d, 0.0, 1.0);
}

void main() {
#ifdef WITH_CLIPS
  const float clip =
      v_clip_flags.x > 0u ? clipsCoverage(v_clip_flags.y, v_clip_flags.x, v_scene) : 1.0;
  if (clip <= 0.0) {
    discard;
  }
#endif
  const float cov = evalPathCoverage(
      v_scene, v_path.x, v_path.y, v_path.z != 0u, v_path.w != 0u);
  if (cov <= 0.0) {
    discard;
  }
#ifdef WITH_CLIPS
  const mediump float alpha = cov * clip;
#else
  const mediump float alpha = cov;
#endif
  frag_color = v_color * alpha;
}
