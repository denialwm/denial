#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

#define SHAPE_VERT
#include "shape_record.glsl"

layout(location = 0) out vec2 v_scene;
layout(location = 1) flat out uint v_index;

void main() {
  const uint idx = uint(gl_InstanceIndex);
  const vec4 q = shapes[idx].quad;
  const vec2 p = vec2((gl_VertexIndex & 1) != 0 ? q.z : q.x,
                      (gl_VertexIndex & 2) != 0 ? q.w : q.y);
  v_scene = p;
  v_index = idx;
  gl_Position = shapeToNdc(p);
}
