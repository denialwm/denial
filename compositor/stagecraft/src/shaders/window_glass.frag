#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;
// A window over its backdrop material, in one draw: Impeller's
// window_surface.glsl with its backdrop. The client covers the material,
// which shows through where the client is translucent and its alpha
// exceeds the material's threshold: surface + material * (1 - surface.a).
#include "draw.glsl"
#include "glass.glsl"
#include "clip_coverage.glsl"

layout(set = 1, binding = 0) uniform sampler2D surface_texture;
layout(set = 1, binding = 1) uniform sampler2D frost_texture;

// The material and draw records, pushed per draw: uniform across the draw, so
// Adreno hoists both into the preamble instead of reading storage per pixel or
// holding 20 flat varyings in GPRs.
layout(push_constant) uniform WindowGlassPass {
  uint record;
  uint draw;
} pass;

layout(location = 0) in vec2 v_local;
layout(location = 1) in vec3 v_scene;
layout(location = 2) in vec2 v_uv;
#ifdef LAYERED
layout(location = 3) in vec2 v_layer_uv[3];
#endif
layout(location = 0) out mediump vec4 frag_color;

#define DRAW draws[pass.draw]
#define WIN_PARAMS DRAW.params
#define WIN_FLAGS DRAW.flags
#define WIN_LIMITS DRAW.limits
#define WIN_COVERAGE DRAW.coverage
#define WIN_WINDOW DRAW.window
#define WIN_CONTENT DRAW.content
#define WIN_FRAME DRAW.frame
#define WIN_STRIP DRAW.strip
#define WIN_STRIP_TEXEL vec2(DRAW.strip_u, DRAW.strip_v)
#ifdef LAYERED
#define WIN_LAYER_LIMITS(i) draws[DRAW.layers_first + uint(i)].limits
#define WIN_LAYER_COVERAGE(i) draws[DRAW.layers_first + uint(i)].coverage
#define WIN_LAYER_OPACITY                                              \
  vec4(draws[DRAW.layers_first].params.w,                              \
       draws[DRAW.layers_first].params.z,                              \
       draws[DRAW.layers_first + 1u].params.z,                         \
       draws[DRAW.layers_first + 2u].params.z)
#endif

#include "window.glsl"
#include "glass_shading.glsl"

// Inside the window's material bounds, when it has them (a popup's
// geometry inside its client-drawn shadow).
float materialCoverage() {
  if (GLASS.has_material_bounds == 0u) {
    return 1.0;
  }
  const vec4 bounds = GLASS.quad;
  const vec2 inside = min(v_local - bounds.xy, bounds.zw - v_local);
  const vec2 coverage =
      clamp(inside / max(fwidth(v_local), vec2(0.00001)) + 0.5, 0.0, 1.0);
  return coverage.x * coverage.y;
}

void main() {
  glass_index = pass.record;
  const float clip =
      DRAW.flags.y > 0u
          ? clipsCoverage(DRAW.clip_first, DRAW.flags.y, v_scene.xy / v_scene.z)
          : 1.0;
  float outer;
  float inner;
  windowCoverage(v_local, outer, inner);
  // Before any branch: it takes derivatives.
  const float material = materialCoverage();
  mediump vec4 surface = windowSurface(v_uv, inner);
  if (material > 0.0 && inner > 0.0 &&
      (GLASS.alpha_threshold < 0.0 ||
       (surface.a > 0.0 && float(surface.a) * inner > GLASS.alpha_threshold)) &&
      surface.a < 1.0 - 1.0 / 1024.0) {
    // Fragment rows run top-down in memory, target pixels bottom-up.
    const vec2 target = vec2(gl_FragCoord.x, GLASS.target_height - gl_FragCoord.y);
    const mediump vec4 backdrop =
        GLASS.mode == kModeGlass ? glass(target) : sampleFrost(target);
    const mediump float mat_cov = material;
    surface += backdrop * mat_cov * (1.0 - surface.a);
  }
  // Disjoint coverages avoid double blending at the inner AA edge.
  const mediump vec4 frame_color = DRAW.frame;
  const mediump float in_cov = inner;
  const mediump float frame_cov = outer - inner;
  const mediump float total_op = DRAW.params.y * clip;
  frag_color = (surface * in_cov + frame_color * frame_cov) * total_op;
}
