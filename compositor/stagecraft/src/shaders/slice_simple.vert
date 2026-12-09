#version 450
#extension GL_GOOGLE_include_directive : require
#define DRAW_VERT
#include "draw.glsl"

layout(location = 0) out vec2 v_uv;
#ifdef BATCH
layout(location = 1) flat out vec4 v_limits;
layout(location = 2) flat out mediump float v_opacity;
#ifdef BINDLESS
layout(std430, set = 0, binding = 8) restrict readonly buffer TexIndices {
  uint tex_indices[];
};
layout(push_constant) uniform SliceBindlessPass {
  uint slot_base;
} slice_pass;
layout(location = 3) flat out uint v_tex_slot;
#endif
#endif

void main() {
  vec3 p;
  vec3 ndc;
  const uint index = drawVertex(p, ndc, v_uv);
#ifdef BATCH
  v_limits = draws[index].limits;
  v_opacity = draws[index].params.y;
#ifdef BINDLESS
  v_tex_slot = tex_indices[slice_pass.slot_base + index];
#endif
#endif
}
