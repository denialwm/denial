#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Ultra-lean solid shape fragment shader: zero SSBO traffic, zero gradient/
// blur/path code. Compiled without clips (default) and with -DWITH_CLIPS for
// a single axis-aligned ClipRect/ClipRRect passed in flat varyings.
#include "shape_rrect.glsl"
#ifdef WITH_CLIPS
#include "clip_rrect.glsl"
#endif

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

void main() {
  const vec2 p = v_scene;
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
#ifdef WITH_CLIPS
  frag_color = v_color * (cov * clip);
#else
  frag_color = v_color * cov;
#endif
}
