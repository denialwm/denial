#version 450
precision highp float;
precision highp int;
// Exact multi-level 2^kx by 2^ky box downsample directly from the bottom-up
// target into the frost's final level, replacing sequential 2x2 blit passes
// and intermediate mip storage.

layout(set = 1, binding = 0) uniform sampler2D source;

layout(push_constant) uniform DownsamplePass {
  // Normalized texture coordinate of tap (0, 0) for output pixel (0, 0).
  vec2 origin;
  // Normalized step per output pixel: (+sx / TW, -sy / TH).
  vec2 pixel_step;
  // Normalized step between 2x2 bilinear taps: (+2 / TW, -2 / TH).
  vec2 tap_step;
  // 1.0 / float(taps.x * taps.y).
  float inv_count;
  uint _pad;
  // Number of bilinear taps per axis: max(1, sx / 2), max(1, sy / 2).
  uvec2 taps;
}
pass;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 frag_color;

void main() {
  const vec2 base = pass.origin + (gl_FragCoord.xy - vec2(0.5)) * pass.pixel_step;
  const vec2 step = pass.tap_step;
  // Unroll the common 1/4-scale (2x2) and 1/8-scale (4x4) box downsamples so
  // mobile GPUs issue full-res bilinear fetches in parallel to hide DRAM latency.
  if (pass.taps.x == 2u && pass.taps.y == 2u) {
    const float x1 = base.x + step.x;
    const float y1 = base.y + step.y;
    const mediump vec4 sum =
        textureLod(source, base, 0.0) +
        textureLod(source, vec2(x1, base.y), 0.0) +
        textureLod(source, vec2(base.x, y1), 0.0) +
        textureLod(source, vec2(x1, y1), 0.0);
    frag_color = sum * 0.25;
    return;
  }
  if (pass.taps.x == 4u && pass.taps.y == 4u) {
    const float x0 = base.x;
    const float x1 = base.x + step.x;
    const float x2 = base.x + step.x * 2.0;
    const float x3 = base.x + step.x * 3.0;
    const float y0 = base.y;
    const float y1 = base.y + step.y;
    const float y2 = base.y + step.y * 2.0;
    const float y3 = base.y + step.y * 3.0;
    const mediump vec4 r0 =
        textureLod(source, vec2(x0, y0), 0.0) +
        textureLod(source, vec2(x1, y0), 0.0) +
        textureLod(source, vec2(x2, y0), 0.0) +
        textureLod(source, vec2(x3, y0), 0.0);
    const mediump vec4 r1 =
        textureLod(source, vec2(x0, y1), 0.0) +
        textureLod(source, vec2(x1, y1), 0.0) +
        textureLod(source, vec2(x2, y1), 0.0) +
        textureLod(source, vec2(x3, y1), 0.0);
    const mediump vec4 r2 =
        textureLod(source, vec2(x0, y2), 0.0) +
        textureLod(source, vec2(x1, y2), 0.0) +
        textureLod(source, vec2(x2, y2), 0.0) +
        textureLod(source, vec2(x3, y2), 0.0);
    const mediump vec4 r3 =
        textureLod(source, vec2(x0, y3), 0.0) +
        textureLod(source, vec2(x1, y3), 0.0) +
        textureLod(source, vec2(x2, y3), 0.0) +
        textureLod(source, vec2(x3, y3), 0.0);
    frag_color = (r0 + r1 + r2 + r3) * 0.0625;
    return;
  }
  mediump vec4 sum = vec4(0.0);
  for (uint iy = 0u; iy < pass.taps.y; ++iy) {
    const float v = base.y + float(iy) * step.y;
    for (uint ix = 0u; ix < pass.taps.x; ++ix) {
      const mediump vec4 s =
          textureLod(source, vec2(base.x + float(ix) * step.x, v), 0.0);
      sum += s;
    }
  }
  const mediump float inv_count = pass.inv_count;
  frag_color = sum * inv_count;
}
