#ifndef GLASS_COLOR_GLSL
#define GLASS_COLOR_GLSL

#ifdef WINDOW_GLASS_FLAT_PASS
layout(push_constant) uniform WindowGlassFlatPass {
  vec4 limits;
  vec4 frost_limits;
  vec4 color_r;
  vec4 color_g;
  vec4 color_b;
  vec4 frost;
  vec2 target_size;
  float surface_opacity;
  float layer_opacity;
  float alpha_threshold;
  uint apply_color;
} pass;
#endif

// Flat-interior color transform (tint -> saturation -> brightness) applied
// directly to premultiplied frost pixels without dividing by alpha.
mediump vec4 applyGlassColor(
    mediump vec4 pixel, mediump vec4 cr, mediump vec4 cg, mediump vec4 cb) {
  const mediump vec3 rgb = vec3(
      dot(cr.xyz, pixel.rgb) + cr.w * pixel.a,
      dot(cg.xyz, pixel.rgb) + cg.w * pixel.a,
      dot(cb.xyz, pixel.rgb) + cb.w * pixel.a);
  return vec4(clamp(rgb, vec3(0.0), vec3(pixel.a)), pixel.a);
}

#endif
