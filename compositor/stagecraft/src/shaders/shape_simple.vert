#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Zero-SSBO-fragment vertex shader for solid shapes (rect, rrect, circle,
// oval: fill or stroke, no gradients, no blur, no path). Compiled without clips
// (default) and with -DWITH_CLIPS for a single axis-aligned ClipRect/ClipRRect.
#define SHAPE_VERT
#include "shape_record.glsl"
#ifdef WITH_CLIPS
#include "clip.glsl"
#endif

layout(location = 0) out vec2 v_scene;
layout(location = 1) flat out vec4 v_rect;
layout(location = 2) flat out vec4 v_radii_top;
layout(location = 3) flat out vec4 v_radii_bottom;
layout(location = 4) flat out mediump vec4 v_color;
layout(location = 5) flat out vec2 v_params;
#ifdef WITH_CLIPS
layout(location = 6) flat out vec4 v_clip_rect;
layout(location = 7) flat out vec4 v_clip_rtop;
layout(location = 8) flat out vec4 v_clip_rbot;
#endif

void main() {
  const Shape s = shapes[uint(gl_InstanceIndex)];
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const vec2 p = vec2(rx ? s.quad.z : s.quad.x, ry ? s.quad.w : s.quad.y);
  v_scene = p;
  v_rect = s.rect;
  v_radii_top = s.radii_top;
  v_radii_bottom = s.radii_bottom;
  v_color = s.color * s.params0.w;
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
