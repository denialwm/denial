#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;

// Vertex shader for blurred alpha-mask text shadows (drawText[blur_mask]).
// Precomputes the bilinearly-paired 5x5 circular 9x9 Gaussian offsets and
// normalized weights once per vertex (4x per glyph), eliminating all exp()
// calls and SSBO reads from the fragment stage.
#define TEX_QUAD_VERT
#include "tex_quad.glsl"

layout(location = 0) out vec2 v_scene;
layout(location = 1) out vec2 v_uv;
layout(location = 2) flat out vec4 v_limits;
layout(location = 3) flat out mediump vec4 v_color;
layout(location = 4) flat out vec4 v_offsets;
layout(location = 5) flat out mediump vec3 v_weights;
layout(location = 6) flat out uvec4 v_clip_flags;

void main() {
  const uint idx = uint(gl_InstanceIndex);
  const TexQuad q = tex_quads[idx];
  const vec2 p = texQuadCorner(q, v_uv);
  v_scene = p;
  v_limits = q.uv_limits;

  const float sigma = max(q.params.y, 0.25);
  const float inv_2s2 = 0.5 / (sigma * sigma);
  // 9x9 discrete Gaussian paired into 5x5 bilinear taps (21 taps with outer
  // corners dropped, or 9 taps when sigma is tiny). Exact 1-texel grid up to
  // sigma ~ 2.08; scales smoothly above to stay within TexQuad::glyph_blur pad.
  const float step_px = clamp(sigma * 0.48, 1.0, 2.25);

  const float s2 = step_px * step_px;
  const float w0 = 1.0;
  const float w1 = exp(-1.0 * s2 * inv_2s2);
  const float w2 = exp(-4.0 * s2 * inv_2s2);
  const float w3 = exp(-9.0 * s2 * inv_2s2);
  const float w4 = exp(-16.0 * s2 * inv_2s2);

  const float wp1 = w1 + w2;
  const float wp2 = w3 + w4;
  const float off1 = (wp1 > 1e-6 ? 1.0 + w2 / wp1 : 1.0) * step_px;
  const float off2 = (wp2 > 1e-6 ? 3.0 + w4 / wp2 : 3.0) * step_px;

  // Exact normalization over the 21-tap circular paired 5x5 disk (dropping the
  // 4 extreme corners (+-off2, +-off2); drops wp2 rows altogether when <= 1e-5).
  const float active_wp2 = wp2 > 1e-5 ? wp2 : 0.0;
  const float r5 = w0 + 2.0 * (wp1 + active_wp2);
  const float r3 = w0 + 2.0 * wp1;
  const float total = r3 * r5 + 2.0 * active_wp2 * r3;

  // Fold 1/total into v_color so the fragment shader needs no final divide.
  v_color = q.color * (1.0 / total);
  v_offsets = vec4(off1 * q.params.z, off2 * q.params.z, off1 * q.params.w, off2 * q.params.w);
  v_weights = vec3(w0, wp1, active_wp2);
#ifdef BINDLESS
  v_clip_flags = uvec4(q.flags.y, q.flags.z, q.flags.w, tex_indices[idx] & 0x7fffffffu);
#else
  v_clip_flags = uvec4(q.flags.y, q.flags.z, q.flags.w, 0u);
#endif

  gl_Position = texQuadToNdc(p);
}
