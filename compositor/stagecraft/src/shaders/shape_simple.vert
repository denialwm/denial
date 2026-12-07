#version 450
precision highp float;
precision highp int;

// Zero-SSBO-fragment vertex shader for unclipped solid shapes (rect, rrect,
// circle, oval: fill or stroke, no clips, no gradients, no blur, no path).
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

layout(location = 0) out vec2 v_scene;
layout(location = 1) flat out vec4 v_rect;
layout(location = 2) flat out vec4 v_radii_top;
layout(location = 3) flat out vec4 v_radii_bottom;
layout(location = 4) flat out mediump vec4 v_color;
layout(location = 5) flat out vec2 v_params;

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
  const vec3 p3 = vec3(p, 1.0);
  gl_Position = vec4(dot(pass.ndc0.xyz, p3), dot(pass.ndc1.xyz, p3), 0.0, 1.0);
}
