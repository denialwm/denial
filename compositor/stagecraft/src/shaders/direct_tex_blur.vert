#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Vertex shader for blurred alpha-mask text shadows (drawText[blur_mask]).
// Precomputes the 37-tap circular 7x7 Gaussian step and normalized weights
// once per vertex (4x per glyph), eliminating all exp() calls and SSBO reads
// from the fragment stage.
#define TEX_QUAD_VERT
#include "tex_quad.glsl"

layout(location = 0) out vec2 v_scene;
layout(location = 1) out vec2 v_uv;
layout(location = 2) flat out vec4 v_limits;
layout(location = 3) flat out mediump vec4 v_color;
layout(location = 4) flat out vec2 v_step_uv;
layout(location = 5) flat out mediump vec4 v_weights;
layout(location = 6) flat out uvec4 v_clip_flags;

void main() {
  const TexQuad q = tex_quads[uint(gl_InstanceIndex)];
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const vec2 p = vec2(rx ? q.quad.z : q.quad.x, ry ? q.quad.w : q.quad.y);
  v_scene = p;
  v_uv = vec2(rx ? q.uv_rect.z : q.uv_rect.x, ry ? q.uv_rect.w : q.uv_rect.y);
  v_limits = q.uv_limits;

  const float sigma = max(q.params.y, 0.25);
  const float inv_2s2 = 0.5 / (sigma * sigma);
  // 37-tap circular disk covering [-1.86*sigma, +1.86*sigma] with <=3.0px step.
  const float step_px = clamp(sigma * 0.62, 0.75, 3.0);
  v_step_uv = vec2(step_px * q.params.z, step_px * q.params.w);

  const float s2 = step_px * step_px;
  const float w0 = 1.0;
  const float w1 = exp(-1.0 * s2 * inv_2s2);
  const float w2 = exp(-4.0 * s2 * inv_2s2);
  const float w3 = exp(-9.0 * s2 * inv_2s2);

  // Exact normalization over the 37-tap circular disk:
  //   row 0:  w0 + 2*(w1 + w2 + w3)
  //   row +-1: w1 * (w0 + 2*(w1 + w2 + w3))   (x2)
  //   row +-2: w2 * (w0 + 2*(w1 + w2))        (x2)
  //   row +-3: w3 * (w0 + 2*w1)               (x2)
  const float r0 = w0 + 2.0 * (w1 + w2 + w3);
  const float r2 = w0 + 2.0 * (w1 + w2);
  const float r3 = w0 + 2.0 * w1;
  const float total = r0 * (w0 + 2.0 * w1) + 2.0 * (w2 * r2 + w3 * r3);

  // Fold 1/total into v_color so the fragment shader needs no final divide.
  v_color = q.color * (1.0 / total);
  v_weights = vec4(w0, w1, w2, w3);
  v_clip_flags = uvec4(q.flags.y, q.flags.z, q.flags.w, 0u);

  gl_Position = texQuadToNdc(p);
}
