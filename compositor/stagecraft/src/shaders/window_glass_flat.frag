#version 450
#extension GL_GOOGLE_include_directive : require
// Fast-path shader for the flat interior of an ungraded, axis-aligned
// translucent window over plain blur or glass: samples the client surface (or
// its backing strip) and (only where translucent) the frost with the
// precomputed affine color transform, without window/bevel SDFs, refraction,
// rim lighting, clip loops, or 3D LUT grading.
#include "draw.glsl"
#include "glass.glsl"

layout(set = 1, binding = 0) uniform sampler2D surface_texture;
layout(set = 1, binding = 1) uniform sampler2D frost_texture;

layout(push_constant) uniform WindowGlassPass {
  uint record;
  uint draw;
} pass;

layout(location = 0) in vec2 v_local;
layout(location = 1) in vec3 v_scene;
layout(location = 2) in vec2 v_uv;
layout(location = 0) out vec4 frag_color;

void main() {
  const uint draw_idx = pass.draw;
  const uint idx = pass.record;
  const vec4 coverage = draws[draw_idx].coverage;
  vec4 surface = vec4(0.0);
  if (all(greaterThanEqual(v_uv, coverage.xy)) &&
      all(lessThanEqual(v_uv, coverage.zw))) {
    const vec4 limits = draws[draw_idx].limits;
    surface =
        textureLod(surface_texture, clamp(v_uv, limits.xy, limits.zw), 0.0) *
        draws[draw_idx].params.z;
  } else {
    const vec4 strip = draws[draw_idx].strip;
    if (strip.z > strip.x && all(greaterThanEqual(v_uv, strip.xy)) &&
        all(lessThan(v_uv, strip.zw))) {
      surface = textureLod(
                    surface_texture,
                    vec2(draws[draw_idx].strip_u, draws[draw_idx].strip_v),
                    0.0) *
                draws[draw_idx].params.z;
    }
  }
  if (surface.a > 0.0 &&
      surface.a > glasses[idx].alpha_threshold &&
      surface.a < 1.0 - 1.0 / 1024.0) {
    const vec2 target =
        vec2(gl_FragCoord.x, glasses[idx].target_height - gl_FragCoord.y);
    const vec2 uv = (target - glasses[idx].frost.xy) * glasses[idx].frost.zw;
    vec4 backdrop = textureLod(
        frost_texture,
        clamp(uv, glasses[idx].frost_limits.xy, glasses[idx].frost_limits.zw),
        0.0);
    if (glasses[idx].mode == kModeGlass && glasses[idx].color_identity == 0u) {
      const vec3 rgb = vec3(
          dot(glasses[idx].color_r.xyz, backdrop.rgb) +
              glasses[idx].color_r.w * backdrop.a,
          dot(glasses[idx].color_g.xyz, backdrop.rgb) +
              glasses[idx].color_g.w * backdrop.a,
          dot(glasses[idx].color_b.xyz, backdrop.rgb) +
              glasses[idx].color_b.w * backdrop.a);
      backdrop = vec4(clamp(rgb, vec3(0.0), vec3(backdrop.a)), backdrop.a);
    }
    surface += backdrop * (1.0 - surface.a);
  }
  frag_color = surface * draws[draw_idx].params.y;
}
