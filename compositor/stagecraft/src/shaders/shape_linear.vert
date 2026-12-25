#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Zero-SSBO-fragment vertex shader for 2-stop clamped linear-gradient shapes
// (rect, rrect, circle, oval: fill or stroke). Compiled without clips
// (default) and with -DWITH_CLIPS for a single axis-aligned ClipRect/ClipRRect.
#define SHAPE_VERT
#include "shape_record.glsl"
#ifdef WITH_CLIPS
#include "clip.glsl"
#endif

struct GradStop {
  vec4 color;
  float stop;
  float inv_delta;
  vec2 _pad;
};

layout(std430, set = 0, binding = 5) restrict readonly buffer GradStops {
  GradStop grad_stops[];
};

layout(location = 0) out vec3 v_scene_t;
layout(location = 1) flat out vec4 v_rect;
layout(location = 2) flat out vec4 v_radii_top;
layout(location = 3) flat out vec4 v_radii_bottom;
layout(location = 4) flat out mediump vec4 v_color0;
layout(location = 5) flat out mediump vec4 v_color1;
layout(location = 6) flat out vec4 v_grad;
layout(location = 7) flat out vec2 v_params;
#ifdef WITH_CLIPS
layout(location = 8) flat out vec4 v_clip_rect;
layout(location = 9) flat out vec4 v_clip_rtop;
layout(location = 10) flat out vec4 v_clip_rbot;
#endif

void main() {
  const Shape s = shapes[uint(gl_InstanceIndex)];
  const vec2 p = shapeCorner(s.quad);
  const float t = dot(p - s.params1.xy, s.params1.zw);
  v_scene_t = vec3(p, t);
  v_rect = s.rect;
  v_radii_top = s.radii_top;
  v_radii_bottom = s.radii_bottom;
  const GradStop g0 = grad_stops[s.aux.y];
  const GradStop g1 = grad_stops[s.aux.y + 1u];
  v_color0 = g0.color;
  v_color1 = g1.color;
  v_grad = vec4(g0.stop, g1.inv_delta, s.color.a * s.params0.w, g1.stop);
  v_params = s.params0.xy;
#ifdef WITH_CLIPS
  const Clip c = clips[s.aux.x];
  const float inv_sx = 1.0 / c.m0.x;
  const float inv_sy = 1.0 / c.m1.y;
  v_clip_rect = vec4((c.rect.x - c.m0.z) * inv_sx,
                     (c.rect.y - c.m1.z) * inv_sy,
                     (c.rect.z - c.m0.z) * inv_sx,
                     (c.rect.w - c.m1.z) * inv_sy);
  v_clip_rtop = vec4(c.radii_top.x * inv_sx, c.radii_top.y * inv_sy,
                     c.radii_top.z * inv_sx, c.radii_top.w * inv_sy);
  v_clip_rbot = vec4(c.radii_bottom.x * inv_sx, c.radii_bottom.y * inv_sy,
                     c.radii_bottom.z * inv_sx, c.radii_bottom.w * inv_sy);
#endif
  gl_Position = shapeToNdc(p);
}
