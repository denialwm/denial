#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Ultra-lean vertex shader for unclipped, pixel-aligned solid filled
// rectangles: clamps quad to rect so fragment shading is a single varying copy.
#define SHAPE_VERT
#include "shape_record.glsl"

layout(location = 0) flat out mediump vec4 v_color;

void main() {
  const Shape s = shapes[uint(gl_InstanceIndex)];
  v_color = s.color * s.params0.w;
  const vec4 q = vec4(max(s.quad.xy, s.rect.xy), min(s.quad.zw, s.rect.zw));
  if (s.quad.x >= s.quad.z || s.quad.y >= s.quad.w || q.x >= q.z || q.y >= q.w) {
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
    return;
  }
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const vec2 p = vec2(rx ? q.z : q.x, ry ? q.w : q.y);
  gl_Position = shapeToNdc(p);
}
