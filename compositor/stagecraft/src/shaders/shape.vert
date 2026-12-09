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
  const vec2 p = shapeCorner(shapes[idx].quad);
  v_scene = p;
  v_index = idx;
  gl_Position = shapeToNdc(p);
}
