#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Ultra-lean 2-stop clamped linear-gradient shape fragment shader: zero SSBO
// traffic, zero gradient loop, zero blur/path code. Compiled without clips
// (default) and with -DWITH_CLIPS for a single axis-aligned ClipRect/ClipRRect
// passed in flat varyings.
#include "shape_rrect.glsl"
#ifdef WITH_CLIPS
#include "clip_rrect.glsl"
#endif

layout(location = 0) in vec3 v_scene_t;
layout(location = 1) flat in vec4 v_rect;
layout(location = 2) flat in vec4 v_radii_top;
layout(location = 3) flat in vec4 v_radii_bottom;
layout(location = 4) flat in mediump vec4 v_color0;
layout(location = 5) flat in mediump vec4 v_color1;
layout(location = 6) flat in vec4 v_grad;
layout(location = 7) flat in vec2 v_params;
#ifdef WITH_CLIPS
layout(location = 8) flat in vec4 v_clip_rect;
layout(location = 9) flat in vec4 v_clip_rtop;
layout(location = 10) flat in vec4 v_clip_rbot;
#endif
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const vec2 p = v_scene_t.xy;
#ifdef WITH_CLIPS
  const float clip = rrectClipCoverage(p, v_clip_rect, v_clip_rtop, v_clip_rbot);
  if (clip <= 0.0) {
    discard;
  }
#endif
  const float cov = rrectCoverage(
      p, v_rect, v_radii_top, v_radii_bottom, v_params.x, v_params.y > 0.5);
  if (cov <= 0.0) {
    discard;
  }
  const float t = clamp(v_scene_t.z, 0.0, 1.0);
  mediump vec4 straight;
  if (t >= v_grad.w) {
    straight = v_color1;
  } else if (t <= v_grad.x) {
    straight = v_color0;
  } else if (v_grad.y > 1000.0) {
    straight = v_color1;
  } else {
    straight = mix(v_color0, v_color1, (t - v_grad.x) * v_grad.y);
  }
  const mediump vec4 paint = vec4(straight.rgb * straight.a, straight.a);
#ifdef WITH_CLIPS
  frag_color = paint * (cov * v_grad.z * clip);
#else
  frag_color = paint * (cov * v_grad.z);
#endif
}
