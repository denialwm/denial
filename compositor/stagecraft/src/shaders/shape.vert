#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Direct-draw shape primitives (Phase 1 & 2):
//   kind 0: rect, rounded rect, circle, oval (fill or stroke, solid or linear gradient)
//   kind 1: blurred rounded rect shadow (Raph Levien analytical erf7)
//   kind 2: filled vector path (4x RGSS antialiased via edges[] SSBO)

struct Shape {
  // Quad bounds in scene space (includes blur/AA margin): left, top, right, bottom.
  vec4 quad;
  // Shape bounds in scene space: left, top, right, bottom.
  vec4 rect;
  // Corner radii (clamped to fit): ul.xy, ur.xy.
  vec4 radii_top;
  // Corner radii (clamped to fit): lr.xy, ll.xy.
  vec4 radii_bottom;
  // Premultiplied color (for gradient: w = paint alpha).
  vec4 color;
  // Kind 0: (stroke_width, aa_enabled, grad_tile_mode, opacity)
  // Kind 1: (center.x, center.y, adjust.x, adjust.y)
  // Kind 2: (aa_enabled, 0, 0, opacity)
  vec4 params0;
  // Kind 0 (gradient): (start.x, start.y, dir.x, dir.y) where dir = (end-start)/dot(end-start,end-start)
  // Kind 1: (r1, exponent, exponent_inv, 0)
  vec4 params1;
  // Kind 1: (s_inv, min_edge, scale, opacity)
  vec4 params2;
  // x: kind (0=rrect/rect/oval/circle, 1=rrect_blur, 2=path)
  // y: clip_count
  // z: grad_stop_count (kind 0) or path_edge_count (kind 2)
  // w: path_even_odd (kind 2)
  uvec4 flags;
  // x: clip_first
  // y: grad_stop_first (kind 0) or path_edge_first (kind 2)
  // z, w: reserved
  uvec4 aux;
};

struct GradStop {
  // Straight (unpremultiplied) RGBA, matching Impeller's linear gradient interpolation.
  vec4 color;
  float stop;
  float inv_delta;
  vec2 _pad;
};

layout(std430, set = 0, binding = 4) restrict readonly buffer Shapes {
  Shape shapes[];
};

layout(std430, set = 0, binding = 5) restrict readonly buffer GradStops {
  GradStop grad_stops[];
};

layout(push_constant) uniform ShapePass {
  // Affine 2D scene -> Vulkan NDC rows: ndc.x = dot(ndc0.xyz, (x,y,1)), ndc.y = dot(ndc1.xyz, (x,y,1)).
  vec4 ndc0;
  vec4 ndc1;
} pass;

layout(location = 0) out vec2 v_scene;
layout(location = 1) flat out uint v_index;

void main() {
  const uint idx = uint(gl_InstanceIndex);
  const vec4 q = shapes[idx].quad;
  const vec2 p = vec2((gl_VertexIndex & 1) != 0 ? q.z : q.x,
                      (gl_VertexIndex & 2) != 0 ? q.w : q.y);
  v_scene = p;
  v_index = idx;
  const vec3 p3 = vec3(p, 1.0);
  gl_Position = vec4(dot(pass.ndc0.xyz, p3), dot(pass.ndc1.xyz, p3), 0.0, 1.0);
}
