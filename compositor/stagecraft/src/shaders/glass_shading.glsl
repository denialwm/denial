// The frost and glass shading of one material, shared by glass.frag and
// window_glass.frag. The surface, refraction and lighting model is
// Impeller's glass.frag (Denial's fork), adapted from liquid_glass_renderer,
// Copyright 2025 Tim Lehmann for whynotmake.it, used under the MIT License.
// The including shader includes features.glsl, declares `frost_texture` and
// includes glass.glsl.

// The material this fragment draws: set first in main.
uint glass_index;
// The surface's antialiased coverage where glass() last evaluated it.
mediump float glass_coverage = 0.0;
#define GLASS glasses[glass_index]
// Where the record's most read fields come from: glass.frag pushes them
// (frost, frost_limits, to_material0, radii, interior, normal_transform,
// half_size_light, thickness, bevel_width_scale), the record otherwise.
#ifndef GLASS_PUSHED
#define GLASS_PUSHED GLASS
#endif

mediump vec4 sampleFrost(vec2 target) {
  const vec2 uv = (target - GLASS_PUSHED.frost.xy) * GLASS_PUSHED.frost.zw;
  // One level: no derivatives, so it may run in non-uniform control flow.
  const mediump vec4 s = textureLod(
      frost_texture, clamp(uv, GLASS_PUSHED.frost_limits.xy, GLASS_PUSHED.frost_limits.zw), 0.0);
  const mediump vec3 bias =
      vec3(GLASS.frost_bias_r, GLASS.frost_bias_g, GLASS.frost_bias_b);
  return vec4(clamp(s.rgb * GLASS.frost_scale + bias * s.a, vec3(0.0), vec3(s.a)), s.a);
}

#include "glass_color.glsl"

// Flat-interior color transform (tint -> saturation -> brightness) applied
// directly to premultiplied frost pixels without dividing by alpha.
mediump vec4 shadeInterior(mediump vec4 green) {
  if (UNLESS_FEATURE(FEATURE_COLOR, GLASS.color_identity != 0u)) {
    return green;
  }
  return applyGlassColor(green, GLASS.color_r, GLASS.color_g, GLASS.color_b);
}

// Target pixels to the material's own frame (Impeller's material
// coordinates).
vec2 materialPosition(vec2 target) {
  const vec3 p = vec3(target, 1.0);
  return vec2(dot(GLASS_PUSHED.to_material0.xyz, p), dot(GLASS.to_material1.xyz, p));
}

// Signed distance to the material's rectangle in its own frame, physical
// pixels: a turned blur's edge.
float boundsDistance(vec2 target) {
  const vec2 half_size = max(GLASS.shape.zw * 0.5, vec2(0.0001));
  const vec2 q = abs(materialPosition(target) - half_size) - half_size;
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);
}

float cornerRadius(vec2 centered) {
  if (centered.y < 0.0) {
    return centered.x < 0.0 ? GLASS_PUSHED.radii.x : GLASS_PUSHED.radii.y;
  }
  return centered.x < 0.0 ? GLASS_PUSHED.radii.w : GLASS_PUSHED.radii.z;
}

// Signed distance to the rounded surface, its outward normal, and how far
// that normal can be trusted (it is undefined at a corner's centre).
void roundedBoxField(vec2 position, vec2 half_size, out float signed_distance,
                     out vec2 outward_normal, out float normal_confidence) {
  const vec2 centered = position - half_size;
  const float radius =
      clamp(cornerRadius(centered), 0.0, min(half_size.x, half_size.y));
  const vec2 q = abs(centered) - (half_size - vec2(radius));
  const vec2 outside = max(q, 0.0);
  signed_distance = length(outside) + min(max(q.x, q.y), 0.0) - radius;
  outward_normal = vec2(0.0);
  normal_confidence = 0.0;
  // Below the bevel the surface is flat.
  if (signed_distance <= -max(GLASS_PUSHED.thickness * GLASS_PUSHED.bevel_width_scale, 0.0001)) {
    return;
  }
  const vec2 side = vec2(centered.x < 0.0 ? -1.0 : 1.0,
                         centered.y < 0.0 ? -1.0 : 1.0);
  if (outside.x > 0.0 && outside.y > 0.0) {
    outward_normal = normalize(outside) * side;
  } else if (outside.x > 0.0) {
    outward_normal = vec2(side.x, 0.0);
  } else if (outside.y > 0.0) {
    outward_normal = vec2(0.0, side.y);
  } else {
    // Inside the corner core the exact field has no gradient on its medial
    // axis: blend the two edge normals with a harmonic smooth-min instead,
    // cancelled where the core crosses the centre lines.
    const vec2 inward = max(-q, 0.0);
    vec2 weights = vec2(inward.y * inward.y, inward.x * inward.x);
    const vec2 core = max(half_size - vec2(radius), vec2(0.0001));
    weights *= clamp(abs(centered) / core, 0.0, 1.0);
    const float weight = length(weights);
    outward_normal =
        (weight > 0.0001 ? weights / weight : normalize(vec2(1.0))) * side;
  }
  normal_confidence = smoothstep(0.0, 1.0, length(q));
}

mediump float glassHeight(mediump float signed_distance, mediump float thickness) {
  if (signed_distance < -thickness) {
    return thickness;
  }
  const mediump float x = thickness + signed_distance;
  return sqrt(max(0.0, thickness * thickness - x * x));
}

mediump vec3 straightRgb(mediump vec4 color) {
  const mediump float min_alpha = 0.0001;
  return color.rgb * (1.0 / max(color.a, min_alpha));
}

mediump vec3 highlightColor(mediump vec3 background) {
  const mediump vec3 luma = vec3(0.299, 0.587, 0.114);
  const mediump float luminance = dot(background, luma);
  const mediump float maximum = max(max(background.r, background.g), background.b);
  const mediump float minimum = min(min(background.r, background.g), background.b);
  const mediump float saturation = maximum > 0.0 ? (maximum - minimum) / maximum : 0.0;
  mediump vec3 colored = vec3(1.0);
  if (luminance > 0.001) {
    colored = background * (1.0 / luminance);
    colored = min(mix(vec3(dot(colored, luma)), colored, 1.3), vec3(1.0));
  }
  const mediump float influence =
      smoothstep(0.0, 0.6, luminance) * smoothstep(0.0, 0.4, saturation);
  return mix(vec3(1.0), colored, influence);
}

mediump vec3 rimLight(mediump vec3 normal, float signed_distance, float thickness,
                      float height, mediump vec3 background) {
  const mediump float shape = clamp((1.0 - float(height / thickness)) * 1.111, 0.0, 1.0);
  const mediump float thick = clamp((thickness - 5.0) * 0.5, 0.0, 1.0);
  const mediump float rim_position = signed_distance / GLASS.rim_width;
  const mediump float rim = 1.0 / (1.0 + GLASS.rim_falloff * rim_position * rim_position);
  if (shape < 0.01 || thick < 0.01 || rim < 0.01 ||
      GLASS.light_intensity < 0.01 || GLASS.edge_strength < 0.01) {
    return vec3(0.0);
  }
  const mediump vec2 light = GLASS_PUSHED.half_size_light.zw;
  const mediump float influence = max(0.0, dot(normal.xy, light)) +
                                  max(0.0, dot(normal.xy, -light)) *
                                      GLASS.opposite_light_strength;
  const mediump float scale = 1.4 * influence * influence *
                              GLASS.light_intensity * rim * thick * shape *
                              GLASS.edge_strength;
  return highlightColor(background) * scale;
}

mediump vec3 tinted(mediump vec3 color) {
  const mediump vec4 tint = GLASS.tint;
  const mediump float strength = clamp(GLASS.tint_strength * tint.a, 0.0, 1.0);
  if (dot(tint.rgb, vec3(0.299, 0.587, 0.114)) < 0.5) {
    return mix(color, color * tint.rgb * 2.0, strength);
  }
  return mix(color, vec3(1.0) - (vec3(1.0) - color) * (vec3(1.0) - tint.rgb),
             strength);
}

// The glass surface at target pixel `target`.
mediump vec4 glass(vec2 target) {
  const vec2 pos = materialPosition(target);
  const vec2 half_size = GLASS_PUSHED.half_size_light.xy;
  const vec2 abs_c = abs(pos - half_size);
  // Flat interior: away from the bevel and antialiased edge there is no
  // refraction or rim light, so the whole material reduces to one frost
  // sample and the precomputed affine color transform.
  if (all(lessThanEqual(abs_c, GLASS_PUSHED.interior.xy)) &&
      (abs_c.x <= GLASS_PUSHED.interior.z || abs_c.y <= GLASS_PUSHED.interior.w)) {
    glass_coverage = 1.0;
    return shadeInterior(sampleFrost(target));
  }
  float signed_distance;
  vec2 outward_normal;
  float normal_confidence;
  roundedBoxField(pos, half_size, signed_distance, outward_normal,
                  normal_confidence);
  // The field's gradient in target pixels, where refraction and light act.
  if (dot(outward_normal, outward_normal) > 0.0) {
    outward_normal = normalize(GLASS_PUSHED.normal_transform.xy * outward_normal.x +
                               GLASS_PUSHED.normal_transform.zw * outward_normal.y);
  }
  const mediump float coverage = 1.0 - smoothstep(-2.0, 0.0, signed_distance);
  glass_coverage = coverage;
  if (coverage < 0.01) {
    return vec4(0.0);
  }
  const float thickness = max(GLASS_PUSHED.thickness, 0.0001);
  const float bevel = thickness * GLASS_PUSHED.bevel_width_scale;
  if (signed_distance <= -bevel) {
    return shadeInterior(sampleFrost(target)) * coverage;
  }
  const mediump float slope = clamp((bevel + signed_distance) / bevel, 0.0, 1.0) *
                              normal_confidence;
  const mediump vec3 normal =
      normalize(vec3(outward_normal * (slope / GLASS_PUSHED.bevel_width_scale),
                     sqrt(max(0.0, 1.0 - slope * slope))));
  const mediump float height =
      glassHeight(signed_distance / GLASS_PUSHED.bevel_width_scale, thickness);
  // Closed-form refract(vec3(0, 0, -1), normal, eta) avoids general dot/vec3 overhead.
  const mediump float eta = 1.0 / max(GLASS.refractive_index, 1.0);
  const mediump float k = 1.0 - eta * eta * max(0.0, 1.0 - normal.z * normal.z);
  const mediump float ray_k = k >= 0.0 ? (eta * normal.z - sqrt(k)) : 0.0;
  const mediump vec2 ray_xy = k >= 0.0 ? (ray_k * normal.xy) : vec2(0.0);
  const mediump float ray_z = k >= 0.0 ? (ray_k * normal.z - eta) : 0.0;
  const vec2 displacement = vec2(ray_xy) * ((float(height) + thickness * 8.0) /
                                            max(0.001, abs(float(ray_z)))) *
                            GLASS.refraction_depth_scale;
  const mediump vec4 green = sampleFrost(target + displacement);
  mediump vec3 rgb = straightRgb(green);
  if (WHEN_FEATURE(FEATURE_DISPERSION, GLASS.dispersion > 0.0001) &&
      any(notEqual(displacement, vec2(0.0)))) {
    const float chroma = GLASS.dispersion * 0.5;
    const mediump float min_alpha = 0.0001;
    const mediump vec4 red_s = sampleFrost(target + displacement * (1.0 + chroma));
    const mediump vec4 blue_s = sampleFrost(target + displacement * (1.0 - chroma));
    rgb.r = red_s.r * (1.0 / max(red_s.a, min_alpha));
    rgb.b = blue_s.b * (1.0 / max(blue_s.a, min_alpha));
  }
  const mediump vec3 background = rgb;
  rgb = tinted(rgb);
  rgb += rimLight(normal, signed_distance, thickness, height, background);
  const mediump float sat = GLASS.saturation;
  const mediump float bright = GLASS.brightness;
  rgb = mix(vec3(dot(rgb, vec3(0.2126, 0.7152, 0.0722))), rgb, sat);
  rgb += bright >= 0.0 ? bright * (1.0 - rgb) : bright * rgb;
  rgb = clamp(rgb, 0.0, 1.0);
  return vec4(rgb * green.a, green.a) * coverage;
}

