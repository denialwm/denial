#version 450
precision highp float;
precision highp int;
// One direction of a separable Gaussian. Taps clamp to the frost's texels,
// as Impeller's kClamp frost clamps at its edges: the images may hold room
// beyond them. Taps go in pairs: one linear read between two texels carries
// both their weights, so a kernel of `radius` texels on each side takes
// about half as many reads.

layout(set = 1, binding = 0) uniform sampler2D source;

layout(push_constant) uniform Pass {
  // Texture coordinates of the first and last texel centers of the source.
  vec4 limits;
  // One texel along the blur direction, in texture coordinates.
  vec2 step;
  // The pass's area (uv 0..1) to texture coordinates.
  vec2 scale;
  // Origin of the pass's area in texture coordinates (0,0 for frost tiles,
  // target-region top-left with negative scale.y when sampling bottom-up target).
  vec2 origin;
  float sigma;
  // Texels on each side.
  float radius;
  // Precomputed normalized center weight and (offset, weight) pairs when
  // radius <= 18; pair_count == 0 falls back to the dynamic exp() loop.
  float center_weight;
  uint pair_count;
  vec2 pairs[9];
}
pass;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 frag_color;

mediump vec4 tap(vec2 uv) {
  return textureLod(source, clamp(uv, pass.limits.xy, pass.limits.zw), 0.0);
}

void main() {
  const vec2 uv = pass.origin + v_uv * pass.scale;
  if (pass.pair_count > 0u) {
    const mediump float center_w = pass.center_weight;
    mediump vec4 sum = tap(uv) * center_w;
    for (uint k = 0u; k < pass.pair_count; ++k) {
      const vec2 offset = pass.step * pass.pairs[k].x;
      const mediump float w = pass.pairs[k].y;
      sum += w * (tap(uv + offset) + tap(uv - offset));
    }
    frag_color = sum;
    return;
  }
  vec4 sum = vec4(tap(uv));
  float total = 1.0;
  const float falloff = -0.5 / (pass.sigma * pass.sigma);
  for (float i = 1.0; i <= pass.radius; i += 2.0) {
    const float near = exp(i * i * falloff);
    const float far = i + 1.0 <= pass.radius ? exp((i + 1.0) * (i + 1.0) * falloff) : 0.0;
    const float weight = near + far;
    const vec2 offset = pass.step * (i + far / weight);
    sum += weight * vec4(tap(uv + offset) + tap(uv - offset));
    total += 2.0 * weight;
  }
  frag_color = sum / total;
}
