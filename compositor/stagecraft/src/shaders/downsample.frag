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
  mediump vec4 sum = vec4(0.0);
  for (uint iy = 0u; iy < pass.taps.y; ++iy) {
    const float v = base.y + float(iy) * pass.tap_step.y;
    for (uint ix = 0u; ix < pass.taps.x; ++ix) {
      const mediump vec4 s =
          textureLod(source, vec2(base.x + float(ix) * pass.tap_step.x, v), 0.0);
      sum += s;
    }
  }
  const mediump float inv_count = pass.inv_count;
  frag_color = sum * inv_count;
}
