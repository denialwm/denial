#version 450
#extension GL_GOOGLE_include_directive : require
precision highp float;
precision highp int;
#include "features.glsl"
#ifdef SINGLE_DRAW
#include "draw.glsl"
#else
#include "clip.glsl"
#endif
#include "clip_coverage.glsl"

layout(set = 1, binding = 0) uniform sampler2D surface_texture;

#ifdef SINGLE_DRAW
// Single-instance draw: uniform index pushed per draw so Adreno hoists the
// draw record into the preamble instead of holding 20 flat varyings in GPRs.
layout(push_constant) uniform SingleDrawPass {
  uint draw;
} pass;
layout(location = 0) in vec2 v_local;
layout(location = 1) in vec3 v_scene;
layout(location = 2) in vec2 v_uv;
#ifdef LAYERED
layout(location = 3) in vec2 v_layer_uv[3];
#endif
#define DRAW draws[pass.draw]
#define DRAW_RECORD DRAW
#else
#define DRAW_VARYING in
#include "draw_varyings.glsl"
#endif
layout(location = 0) out mediump vec4 frag_color;

const uint kSlice = 0u;
const uint kTexture = 1u;
const uint kWindow = 2u;

#include "window.glsl"

void main() {
  const uvec4 flags = WIN_FLAGS;
  const vec4 params = WIN_PARAMS;
#ifdef SINGLE_DRAW
  const float clip =
      WHEN_FEATURE(FEATURE_CLIP, flags.y > 0u)
          ? clipRunCoverage(DRAW.clip_first, flags.y, v_scene.xy / v_scene.z)
          : 1.0;
#else
  const float clip =
      WHEN_FEATURE(FEATURE_CLIP, flags.y > 0u)
          ? drawClipsCoverage(DRAW_CLIP_HEAD, v_clip_first, flags.y, v_scene.xy / v_scene.z)
          : 1.0;
#endif
#ifdef LAYERED
  // A native window's layers, drawn as one texture or as a window.
  const bool whole =
      UNLESS_FEATURE(FEATURE_WINDOW, WHEN_FEATURE(FEATURE_SLICE, flags.x == kTexture));
  float outer = 1.0;
  float inner = 1.0;
  if (!whole) {
    windowCoverage(v_local, outer, inner);
  }
  mediump vec4 surface = vec4(0.0);
  if (whole || (inner > 0.0 && flags.z != 0u)) {
    surface = graded(layeredClient()) * (whole ? 1.0 : params.z);
  }
#else
  // No discard: derivatives stay defined for the whole quad, and a
  // transparent premultiplied result leaves the target unchanged.
  const vec4 limits = WIN_LIMITS;
  const vec2 uv = v_uv;
  // Without windows every draw is a slice or texture; without those,
  // every draw is a window.
  if (UNLESS_FEATURE(FEATURE_WINDOW,
                     WHEN_FEATURE(FEATURE_SLICE, flags.x == kSlice || flags.x == kTexture))) {
    // A merged window's layer (flags.z) covers nothing where it reaches
    // past its buffer, as the GLES merge pass discards there.
    const bool past = flags.z != 0u &&
                      (any(lessThan(uv, vec2(0.0))) || any(greaterThan(uv, vec2(1.0))));
    const mediump float alpha = past ? 0.0 : params.y * clip;
    // A texture beside its backing strip covers only its destination; the
    // strip takes its texel, the rest of the quad stays clear.
    if (WHEN_FEATURE(FEATURE_STRIP, WIN_STRIP.z > WIN_STRIP.x) && !inCoverage(uv)) {
      frag_color = inStrip(uv) ? stripColor() * alpha : vec4(0.0);
      return;
    }
    // A slice inside a material carries the material's clips and opacity.
    frag_color = graded(textureLod(surface_texture, clamp(uv, limits.xy, limits.zw), 0.0)) * alpha;
    return;
  }
  float outer;
  float inner;
  windowCoverage(v_local, outer, inner);
  const mediump vec4 surface = windowSurface(uv, inner);
#endif
  const mediump vec4 frame_color = WIN_FRAME;
  const mediump float in_cov = inner;
  const mediump float frame_cov = outer - inner;
  const mediump float total_op = params.y * clip;
  // Disjoint coverages avoid double blending at the inner AA edge.
  frag_color = (surface * in_cov + frame_color * frame_cov) * total_op;
}
