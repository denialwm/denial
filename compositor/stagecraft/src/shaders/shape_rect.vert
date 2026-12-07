#version 450
precision highp float;
precision highp int;

// Ultra-lean vertex shader for unclipped, pixel-aligned solid filled
// rectangles: clamps quad to rect so fragment shading is a single varying copy.
struct Shape {
  vec4 quad;
  vec4 rect;
  vec4 radii_top;
  vec4 radii_bottom;
  vec4 color;
  vec4 params0;
  vec4 params1;
  vec4 params2;
  uvec4 flags;
  uvec4 aux;
};

layout(std430, set = 0, binding = 4) restrict readonly buffer Shapes {
  Shape shapes[];
};

layout(push_constant) uniform ShapePass {
  vec4 ndc0;
  vec4 ndc1;
} pass;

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
  const vec3 p3 = vec3(p, 1.0);
  gl_Position = vec4(dot(pass.ndc0.xyz, p3), dot(pass.ndc1.xyz, p3), 0.0, 1.0);
}
