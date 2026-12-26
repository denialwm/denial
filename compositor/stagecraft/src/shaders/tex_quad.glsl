#ifndef TEX_QUAD_GLSL
#define TEX_QUAD_GLSL

// Direct-draw textured quad record (96 bytes, std430; matches `record::TexQuad`):
//   mode 0: RGBA image (drawImageRect, premultiplied)
//   mode 1: Alpha-mask glyph (drawText, R8/A8 atlas + FreeType gamma contrast)
//   mode 2: Color glyph / emoji (drawText, RGBA8 atlas)
//   mode 3: Blurred alpha-mask glyph shadow (drawText[blur_mask], bounded 2D Gaussian)
struct TexQuad {
  // Destination quad in scene space: left, top, right, bottom.
  vec4 quad;
  // Normalized texture coordinates corresponding to quad corners: u0, v0, u1, v1.
  vec4 uv_rect;
  // Strict UV bounds of the source image/glyph inside the atlas: u_min, v_min, u_max, v_max.
  vec4 uv_limits;
  // Premultiplied text color (modes 1/3) or opacity in .a (modes 0/2).
  vec4 color;
  // x: text_contrast (1.0 + luma*1.2 for alpha glyphs, 1.0 otherwise)
  // y: blur_sigma (scene pixels, for mode 3)
  // z: texel_x (1.0 / tex_width)
  // w: texel_y (1.0 / tex_height)
  vec4 params;
  // x: bits 0..1 = mode (0=image, 1=glyph_mask, 2=glyph_color, 3=glyph_blur),
  //    bit 2 (4u) = swap_uv (quarter-turn orthogonal rotation: u along Y, v along X)
  // y: clip_count
  // z: clip_first
  // w: use_alpha_channel (0=.r, 1=.a)
  uvec4 flags;
};

layout(std430, set = 0, binding = 6) restrict readonly buffer TexQuads {
  TexQuad tex_quads[];
};

#ifdef BINDLESS
layout(std430, set = 0, binding = 8) restrict readonly buffer TexIndices {
  uint tex_indices[];
};
#endif

#ifdef TEX_QUAD_VERT
layout(push_constant) uniform DirectTexPass {
  vec4 ndc0;
  vec4 ndc1;
} pass;

vec2 texQuadCorner(TexQuad q, out vec2 uv) {
  const bool rx = (gl_VertexIndex & 1) != 0;
  const bool ry = (gl_VertexIndex & 2) != 0;
  const bool swap_uv = (q.flags.x & 4u) != 0u;
  const bool ru = swap_uv ? ry : rx;
  const bool rv = swap_uv ? rx : ry;
  uv = vec2(ru ? q.uv_rect.z : q.uv_rect.x, rv ? q.uv_rect.w : q.uv_rect.y);
  return vec2(rx ? q.quad.z : q.quad.x, ry ? q.quad.w : q.quad.y);
}

vec4 texQuadToNdc(vec2 p) {
  const vec3 p3 = vec3(p, 1.0);
  return vec4(dot(pass.ndc0.xyz, p3), dot(pass.ndc1.xyz, p3), 0.0, 1.0);
}
#endif

#endif
