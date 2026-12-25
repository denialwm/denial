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
  if (!HAS(FEATURE_FROST_AFFINE)) {
    return s;
  }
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

// Exact outer rounded-box signed distance (for crisp 1px edge AA and rim
// positioning), plus a smooth normalized bevel depth `bevel_u` in [0, 1]
// (0 in the flat interior, 1 on the outer boundary) and its smooth outward
// gradient in material coordinates.
void roundedBoxField(vec2 position, vec2 half_size, float bevel,
                     out float signed_distance, out mediump float bevel_u,
                     out mediump vec2 outward_grad) {
  const vec2 centered = position - half_size;
  const vec2 abs_c = abs(centered);
  const float radius =
      clamp(cornerRadius(centered), 0.0, min(half_size.x, half_size.y));
  const vec2 q = abs_c - (half_size - vec2(radius));
  const vec2 outside = max(q, 0.0);
  signed_distance = length(outside) + min(max(q.x, q.y), 0.0) - radius;
  bevel_u = 0.0;
  outward_grad = vec2(0.0);
  // Below the bevel the surface is flat.
  if (signed_distance <= -bevel) {
    return;
  }
  const mediump vec2 side = vec2(centered.x < 0.0 ? -1.0 : 1.0,
                                 centered.y < 0.0 ? -1.0 : 1.0);
  const float inv_bevel = 1.0 / bevel;
  // When the bevel fits within the corner arc (bevel <= radius), every level
  // set of the exact rounded-box SDF is a smooth concentric rounded rectangle
  // with unit gradient and no medial-axis crease or corner-center singularity.
  if (UNLESS_FEATURE(FEATURE_WIDE_BEVEL, bevel <= radius)) {
    bevel_u = clamp((bevel + signed_distance) * inv_bevel, 0.0, 1.0);
    if (outside.x > 0.0 && outside.y > 0.0) {
      outward_grad = vec2(normalize(outside)) * side;
    } else if (outside.x > 0.0) {
      outward_grad = vec2(side.x, 0.0);
    } else if (outside.y > 0.0) {
      outward_grad = vec2(0.0, side.y);
    }
    return;
  }
  // When the bevel is wider than the corner radius (bevel > radius), the exact
  // SDF creases at 45 degrees inside the corner core (q < 0) and has a point
  // singularity at q = (0, 0). Parameterize the corner over the bevel square
  // [0, bevel]^2 from the inner flat plateau corner: rays from (0, 0) to the
  // exact outer rounded corner yield a smooth height field with exact outer
  // boundary (u == 1), exact flat interior (u == 0), and no diagonal crease.
  const vec2 ab = max(abs_c - (half_size - vec2(bevel)), 0.0);
  if (ab.x <= 0.0 && ab.y <= 0.0) {
    return;
  }
  const mediump vec2 p = vec2(ab * inv_bevel);
  if (p.y <= 0.0) {
    bevel_u = min(p.x, 1.0);
    outward_grad = vec2(side.x, 0.0);
    return;
  }
  if (p.x <= 0.0) {
    bevel_u = min(p.y, 1.0);
    outward_grad = vec2(0.0, side.y);
    return;
  }
  if (WHEN_FEATURE(FEATURE_SQUARE_BEVEL, radius <= 0.001)) {
    // Smooth square-corner bevel (u^2 = px^2 + py^2 - px^2 * py^2): C-infinity
    // across the diagonal and zero perpendicular gradient on straight-edge
    // joins and narrow-bar centre lines.
    const mediump vec2 uab = min(p, vec2(1.0));
    const mediump vec2 uab2 = uab * uab;
    const mediump float u_sq = sqrt(max(0.0, uab2.x + uab2.y - uab2.x * uab2.y));
    const mediump float inv_u = 1.0 / max(u_sq, 0.0001);
    bevel_u = u_sq;
    outward_grad = vec2(uab.x * (1.0 - uab2.y), uab.y * (1.0 - uab2.x)) * inv_u * side;
    return;
  }
  const mediump float rn = radius * inv_bevel;
  const mediump float cn = 1.0 - rn;
  mediump float u_rad;
  mediump vec2 g_rad;
  if (p.y <= p.x * cn) {
    u_rad = min(p.x, 1.0);
    g_rad = vec2(1.0, 0.0);
  } else if (p.x <= p.y * cn) {
    u_rad = min(p.y, 1.0);
    g_rad = vec2(0.0, 1.0);
  } else {
    const mediump float r2 = dot(p, p);
    const mediump float diff = p.x - p.y;
    const mediump float rn2 = rn * rn;
    const mediump float cn2 = cn * cn;
    const mediump float s = sqrt(max(rn2 * r2 - cn2 * diff * diff, 1e-6));
    const mediump float denom = cn * (p.x + p.y) + s;
    const mediump float inv_denom = 1.0 / max(denom, 1e-5);
    const mediump float raw_u = r2 * inv_denom;
    const mediump float inv_s = 1.0 / s;
    const mediump vec2 d_denom = vec2(cn + (rn2 * p.x - cn2 * diff) * inv_s,
                                      cn + (rn2 * p.y + cn2 * diff) * inv_s);
    u_rad = min(raw_u, 1.0);
    g_rad = (2.0 * p - raw_u * d_denom) * inv_denom;
  }
  if (WHEN_FEATURE(FEATURE_SQUARE_BEVEL, rn < 0.25)) {
    const mediump vec2 uab = min(p, vec2(1.0));
    const mediump vec2 uab2 = uab * uab;
    const mediump float u_sq = sqrt(max(0.0, uab2.x + uab2.y - uab2.x * uab2.y));
    const mediump float inv_u = 1.0 / max(u_sq, 0.0001);
    const mediump vec2 g_sq = vec2(uab.x * (1.0 - uab2.y), uab.y * (1.0 - uab2.x)) * inv_u;
    const mediump float blend = smoothstep(0.0, 0.25, rn);
    bevel_u = mix(u_sq, u_rad, blend);
    outward_grad = mix(g_sq, g_rad, blend) * side;
  } else {
    bevel_u = u_rad;
    outward_grad = g_rad * side;
  }
}

mediump vec3 straightRgb(mediump vec4 color) {
  if (color.a >= 0.9999) {
    return color.rgb;
  }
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

mediump vec3 rimLight(mediump vec2 outward_dir, float signed_distance,
                      float thickness, mediump float u,
                      mediump vec3 background) {
  const mediump float shape = u * u;
  const mediump float thick = clamp((thickness - 5.0) * 0.5, 0.0, 1.0);
  if (shape < 0.01 || thick < 0.01 ||
      GLASS.light_intensity < 0.01 || GLASS.edge_strength < 0.01) {
    return vec3(0.0);
  }
  const float rim_position =
      min(signed_distance, 0.0) / max(GLASS.rim_width, 0.0001);
  const float rim_extra = GLASS.rim_falloff * rim_position * rim_position;
  if (rim_extra > 99.0) {
    return vec3(0.0);
  }
  const mediump float rim = 1.0 / (1.0 + rim_extra);
  const mediump vec2 light = GLASS_PUSHED.half_size_light.zw;
  const mediump float influence =
      max(0.0, dot(outward_dir, light)) +
      max(0.0, dot(outward_dir, -light)) * GLASS.opposite_light_strength;
  // Subtle ambient Fresnel rim around corners perpendicular to the key light,
  // rising smoothly to the directional specular highlight along the light axis.
  const mediump float directional = mix(0.12, 1.0, influence * influence);
  const mediump float scale = 0.42 * directional * GLASS.light_intensity *
                              rim * thick * shape * GLASS.edge_strength;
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
  const float thickness = max(GLASS_PUSHED.thickness, 0.0001);
  const float bevel = max(thickness * GLASS_PUSHED.bevel_width_scale, 0.0001);
  float signed_distance;
  mediump float bevel_u;
  mediump vec2 outward_grad;
  roundedBoxField(pos, half_size, bevel, signed_distance, bevel_u, outward_grad);
  // Exact 1-physical-pixel analytic edge antialiasing centered on the rounded
  // boundary (d == 0), matching windowCoverage and shape_rrect.
  const mediump float coverage = clamp(0.5 - signed_distance, 0.0, 1.0);
  glass_coverage = coverage;
#ifdef GLASS_WINDOW_MASKED
  // Behind a window without material_bounds, windowCoverage's `inner` already
  // masks the exact content rounded rect disjoint from its frame border.
  const bool window_masked =
      UNLESS_FEATURE(FEATURE_BOUNDS, GLASS.has_material_bounds == 0u);
  if (!window_masked && coverage < 0.004) {
    glass_coverage = 0.0;
    return vec4(0.0);
  }
  const mediump float out_coverage = window_masked ? 1.0 : coverage;
#else
  if (coverage < 0.004) {
    glass_coverage = 0.0;
    return vec4(0.0);
  }
  const mediump float out_coverage = coverage;
#endif
  if (signed_distance <= -bevel || bevel_u <= 0.0) {
    return shadeInterior(sampleFrost(target)) * out_coverage;
  }
  // Transform the outward bevel gradient into target pixels, where refraction
  // and lighting act.
  const mediump float grad_len2 = dot(outward_grad, outward_grad);
  mediump float grad_len = 0.0;
  mediump vec2 outward_dir = vec2(0.0);
  if (grad_len2 > 1e-8) {
    grad_len = sqrt(grad_len2);
    outward_dir = normalize(GLASS_PUSHED.normal_transform.xy * outward_grad.x +
                            GLASS_PUSHED.normal_transform.zw * outward_grad.y);
  }
  // Smooth convex lens profile: C2-flat at the interior join (bevel_u == 0)
  // and bounded tilt at the rim (kMaxSlope < 1), avoiding inner band seams
  // and vertical-wall refraction spikes at the outer edge.
  const mediump float kMaxSlope = 0.85;
  const mediump float u = bevel_u;
  const mediump float slope =
      clamp(kMaxSlope * u * u * min(grad_len, 1.0), 0.0, kMaxSlope);
  const mediump float nz = sqrt(max(0.0, 1.0 - slope * slope));
  const mediump float scaled_slope = slope / GLASS_PUSHED.bevel_width_scale;
  const mediump float inv_n = inversesqrt(scaled_slope * scaled_slope + nz * nz);
  const mediump vec3 normal =
      vec3(outward_dir * (scaled_slope * inv_n), nz * inv_n);
  const mediump float height = thickness * nz;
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
  if (!HAS(FEATURE_DISPERSION) && !HAS(FEATURE_COLOR)) {
    const mediump float rim_shape = u * u;
    const mediump float rim_thick = clamp((thickness - 5.0) * 0.5, 0.0, 1.0);
    const float rim_position =
        min(signed_distance, 0.0) / max(GLASS.rim_width, 0.0001);
    const float rim_extra = GLASS.rim_falloff * rim_position * rim_position;
    if (rim_shape < 0.01 || rim_thick < 0.01 ||
        GLASS.light_intensity < 0.01 || GLASS.edge_strength < 0.01 ||
        rim_extra > 99.0) {
      return vec4(clamp(green.rgb, vec3(0.0), vec3(green.a)), green.a) * out_coverage;
    }
    const mediump vec3 bg = straightRgb(green);
    const mediump float rim = 1.0 / (1.0 + rim_extra);
    const mediump vec2 light = GLASS_PUSHED.half_size_light.zw;
    const mediump float influence =
        max(0.0, dot(outward_dir, light)) +
        max(0.0, dot(outward_dir, -light)) * GLASS.opposite_light_strength;
    const mediump float directional = mix(0.12, 1.0, influence * influence);
    const mediump float scale = 0.42 * directional * GLASS.light_intensity *
                                rim * rim_thick * rim_shape * GLASS.edge_strength;
    const mediump vec3 rgb = clamp(bg + highlightColor(bg) * scale, 0.0, 1.0);
    return vec4(rgb * green.a, green.a) * out_coverage;
  }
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
  if (WHEN_FEATURE(FEATURE_COLOR, GLASS.tint_strength > 0.0001)) {
    rgb = tinted(rgb);
  }
  rgb += rimLight(outward_dir, signed_distance, thickness, u, background);
  if (HAS(FEATURE_COLOR)) {
    const mediump float sat = GLASS.saturation;
    const mediump float bright = GLASS.brightness;
    if (abs(sat - 1.0) > 0.0001) {
      rgb = mix(vec3(dot(rgb, vec3(0.2126, 0.7152, 0.0722))), rgb, sat);
    }
    if (abs(bright) > 0.0001) {
      rgb += bright >= 0.0 ? bright * (1.0 - rgb) : bright * rgb;
    }
  }
  rgb = clamp(rgb, 0.0, 1.0);
  return vec4(rgb * green.a, green.a) * out_coverage;
}

