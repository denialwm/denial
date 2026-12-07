#version 450
#extension GL_GOOGLE_include_directive : require
#define DRAW_VERT
#include "draw.glsl"

// Window glass always draws one window instance, so its fragment shader reads
// draws[pass.draw] uniformly in the preamble instead of taking 20 flat
// varyings (which halve wave occupancy on Adreno).
layout(location = 0) out vec2 v_local;
layout(location = 1) out vec3 v_scene;
layout(location = 2) out vec2 v_uv;
#ifdef LAYERED
layout(location = 3) out vec2 v_layer_uv[3];
#endif

void main() {
  vec3 p;
  vec3 ndc;
  const uint index = drawVertex(p, ndc, v_uv);
  v_local = p.xy;
  v_scene = vec3(dot(draws[index].scene0.xyz, p),
                 dot(draws[index].scene1.xyz, p),
                 dot(draws[index].scene2.xyz, p));
#ifdef LAYERED
  const uint first = draws[index].layers_first;
  for (uint layer = 0u; layer < 3u; ++layer) {
    v_layer_uv[layer] = vec2(dot(draws[first + layer].uv_x.xyz, p),
                             dot(draws[first + layer].uv_y.xyz, p));
  }
#endif
}
