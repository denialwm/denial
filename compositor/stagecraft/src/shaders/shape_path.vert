#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Zero-SSBO-fragment vertex shader for direct-draw filled polygon paths
// (drawPath vector icons). Passes color, edge range, and fill rule as flat
// varyings so the fragment stage never reads shapes[].
#define SHAPE_VERT
#include "shape_record.glsl"

layout(location = 0) out vec2 v_scene;
layout(location = 1) flat out mediump vec4 v_color;
layout(location = 2) flat out uvec4 v_path;
layout(location = 3) flat out uvec4 v_clip_flags;

void main() {
  const Shape s = shapes[uint(gl_InstanceIndex)];
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const vec2 p = vec2(rx ? s.quad.z : s.quad.x, ry ? s.quad.w : s.quad.y);
  v_scene = p;
  v_color = s.color * s.params0.w;
  // x: edge_first, y: edge_count, z: even_odd, w: aa (Shape::path stores aa in params0.x)
  v_path = uvec4(s.aux.y, s.flags.z, s.flags.w, s.params0.x > 0.5 ? 1u : 0u);
  v_clip_flags = uvec4(s.flags.y, s.aux.x, 0u, 0u);
  gl_Position = shapeToNdc(p);
}
