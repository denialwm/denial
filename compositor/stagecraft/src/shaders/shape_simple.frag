#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Ultra-lean solid shape fragment shader: zero SSBO traffic, zero gradient/
// blur/path code. Compiled without clips (default) and with -DWITH_CLIPS for
// a single axis-aligned ClipRect/ClipRRect passed in flat varyings.
#include "shape_rrect.glsl"

layout(location = 0) in vec2 v_scene;
layout(location = 1) flat in vec4 v_rect;
layout(location = 2) flat in vec4 v_radii_top;
layout(location = 3) flat in vec4 v_radii_bottom;
layout(location = 4) flat in mediump vec4 v_color;
layout(location = 5) flat in vec2 v_params;
#ifdef WITH_CLIPS
layout(location = 6) flat in vec4 v_clip_rect;
layout(location = 7) flat in vec4 v_clip_rtop;
layout(location = 8) flat in vec4 v_clip_rbot;
#endif
layout(location = 0) out mediump vec4 frag_color;

#ifdef WITH_CLIPS
float clipCoverageFast(vec2 q, vec4 rect, vec4 radii_top, vec4 radii_bottom) {
  if (all(equal(radii_top, vec4(0.0))) && all(equal(radii_bottom, vec4(0.0)))) {
    return (q.x >= rect.x && q.x < rect.z && q.y >= rect.y && q.y < rect.w)
               ? 1.0
               : 0.0;
  }
  const vec2 ul = radii_top.xy;
  const vec2 ur = radii_top.zw;
  const vec2 lr = radii_bottom.xy;
  const vec2 ll = radii_bottom.zw;
  vec2 radius = vec2(0.0);
  vec2 corner = vec2(0.0);
  if (q.x < rect.x + ul.x && q.y < rect.y + ul.y) {
    radius = ul;
    corner = rect.xy + ul;
  } else if (q.x > rect.z - ur.x && q.y < rect.y + ur.y) {
    radius = ur;
    corner = vec2(rect.z - ur.x, rect.y + ur.y);
  } else if (q.x > rect.z - lr.x && q.y > rect.w - lr.y) {
    radius = lr;
    corner = rect.zw - lr;
  } else if (q.x < rect.x + ll.x && q.y > rect.w - ll.y) {
    radius = ll;
    corner = vec2(rect.x + ll.x, rect.w - ll.y);
  }
  float dist;
  if (radius.x > 0.0 && radius.y > 0.0) {
    dist = (length((q - corner) / radius) - 1.0) * min(radius.x, radius.y);
  } else {
    dist = max(max(rect.x - q.x, q.x - rect.z), max(rect.y - q.y, q.y - rect.w));
  }
  return clamp(0.5 - dist / max(fwidth(dist), 0.00001), 0.0, 1.0);
}
#endif

void main() {
  const vec2 p = v_scene;
#ifdef WITH_CLIPS
  const float clip = clipCoverageFast(p, v_clip_rect, v_clip_rtop, v_clip_rbot);
  if (clip <= 0.0) {
    discard;
  }
#endif
  const float cov = rrectCoverage(
      p, v_rect, v_radii_top, v_radii_bottom, v_params.x, v_params.y > 0.5);
  if (cov <= 0.0) {
    discard;
  }
#ifdef WITH_CLIPS
  frag_color = v_color * (cov * clip);
#else
  frag_color = v_color * cov;
#endif
}
