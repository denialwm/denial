#version 460 core

// Window glass over a precomputed frost.
//
// A port of the engine's glass filter shader (Impeller glass.frag) for
// translucent windows over a backdrop frosted once for a whole scene. It
// draws the material directly: no layer, backdrop read or blur. Lengths are
// physical pixels, as in the engine. The caller keeps the depth fixed on
// screen while the shape follows the window through any scale.
//
// Only the edge band runs the full material. The flat interior, which no
// bevel, refraction or edge light reaches, reads a second copy of the frost
// with the tint, saturation and brightness already applied. A scrim over the
// window is blended here too, instead of in a second pass over the shape.
//
// The rounded surface, Snell refraction, and adaptive rim-lighting model is
// adapted from liquid_glass_renderer, Copyright 2025 Tim Lehmann for
// whynotmake.it, used under the MIT License.

#include <flutter/runtime_effect.glsl>

precision highp float;

// The material's top-left corner in drawing coordinates.
uniform vec2 uOrigin;
// Physical pixels per drawing unit along x and y.
uniform vec2 uScale;
uniform vec2 uMaterialSize;
// Top-left, top-right, bottom-right, bottom-left.
uniform vec4 uCornerRadii;
// Frost coordinates at the material origin and per physical pixel along the
// material's x and y axes.
uniform vec2 uFrostOrigin;
uniform vec2 uFrostX;
uniform vec2 uFrostY;
// Frost coordinates beyond these read the edge texels.
uniform vec4 uFrostBounds;
// Straight RGB and alpha.
uniform vec4 uTint;
uniform float uThickness;
uniform float uRefractiveIndex;
uniform float uDispersion;
uniform float uSaturation;
uniform float uTintStrength;
uniform float uBrightness;
uniform float uLightAngle;
uniform float uLightIntensity;
uniform float uEdgeStrength;
uniform float uBevelWidthScale;
uniform float uRefractionDepthScale;
uniform float uRimWidth;
uniform float uRimFalloff;
uniform float uOppositeLightStrength;
uniform float uOpacity;
// Where the window's edge is farther away than this (the bevel and its
// antialiasing), the shaded frost is the whole material.
uniform float uInteriorInset;
// Premultiplied scrim over the material, within the window's shape.
uniform vec4 uOverlay;

uniform sampler2D uFrost;
// uFrost with the tint, saturation and brightness applied.
uniform sampler2D uShadedFrost;

out vec4 fragColor;

float selectedCornerRadius(vec2 centered) {
  if (centered.y < 0.0) {
    return centered.x < 0.0 ? uCornerRadii.x : uCornerRadii.y;
  }
  return centered.x < 0.0 ? uCornerRadii.w : uCornerRadii.z;
}

float roundedBoxDistance(vec2 position) {
  vec2 half_size = max(uMaterialSize * 0.5, vec2(0.0001));
  vec2 centered = position - half_size;
  float radius =
      clamp(selectedCornerRadius(centered), 0.0, min(half_size.x, half_size.y));
  vec2 q = abs(centered) - (half_size - vec2(radius));
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

// The scrim over a premultiplied material, both masked by [coverage].
vec4 withOverlay(vec4 material, float coverage) {
  vec4 overlay = uOverlay * coverage;
  return overlay + material * (1.0 - overlay.a);
}

void roundedBoxField(vec2 position,
                     float bevel,
                     out float signed_distance,
                     out float bevel_u,
                     out vec2 outward_grad) {
  vec2 half_size = max(uMaterialSize * 0.5, vec2(0.0001));
  vec2 centered = position - half_size;
  vec2 abs_c = abs(centered);
  float radius =
      clamp(selectedCornerRadius(centered), 0.0, min(half_size.x, half_size.y));
  vec2 q = abs_c - (half_size - vec2(radius));
  vec2 outside = max(q, 0.0);
  signed_distance = length(outside) + min(max(q.x, q.y), 0.0) - radius;
  bevel_u = 0.0;
  outward_grad = vec2(0.0);

  // Below the bevel the surface is exactly flat.
  if (signed_distance <= -bevel) {
    return;
  }

  vec2 side = vec2(centered.x < 0.0 ? -1.0 : 1.0,
                   centered.y < 0.0 ? -1.0 : 1.0);
  if (bevel <= radius) {
    bevel_u = clamp((bevel + signed_distance) / bevel, 0.0, 1.0);
    if (outside.x > 0.0 && outside.y > 0.0) {
      outward_grad = normalize(outside) * side;
    } else if (outside.x > 0.0) {
      outward_grad = vec2(side.x, 0.0);
    } else if (outside.y > 0.0) {
      outward_grad = vec2(0.0, side.y);
    }
    return;
  }

  vec2 ab = max(abs_c - (half_size - vec2(bevel)), 0.0);
  if (ab.x <= 0.0 && ab.y <= 0.0) {
    return;
  }
  vec2 p = ab / bevel;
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

  float rn = radius / bevel;
  float u_sq = 0.0;
  vec2 g_sq = vec2(0.0);
  if (rn < 0.25) {
    vec2 uab = min(p, vec2(1.0));
    vec2 uab2 = uab * uab;
    u_sq = sqrt(max(0.0, uab2.x + uab2.y - uab2.x * uab2.y));
    float inv_u = 1.0 / max(u_sq, 0.0001);
    g_sq = vec2(uab.x * (1.0 - uab2.y), uab.y * (1.0 - uab2.x)) * inv_u;
  }
  if (radius <= 0.001) {
    bevel_u = u_sq;
    outward_grad = g_sq * side;
    return;
  }

  float cn = 1.0 - rn;
  float u_rad;
  vec2 g_rad;
  if (p.y <= p.x * cn) {
    u_rad = min(p.x, 1.0);
    g_rad = vec2(1.0, 0.0);
  } else if (p.x <= p.y * cn) {
    u_rad = min(p.y, 1.0);
    g_rad = vec2(0.0, 1.0);
  } else {
    float r2 = dot(p, p);
    float diff = p.x - p.y;
    float rn2 = rn * rn;
    float cn2 = cn * cn;
    float s = sqrt(max(rn2 * r2 - cn2 * diff * diff, 1e-8));
    float denom = cn * (p.x + p.y) + s;
    float inv_denom = 1.0 / max(denom, 1e-6);
    float raw_u = r2 * inv_denom;
    float inv_s = 1.0 / s;
    vec2 d_denom = vec2(cn + (rn2 * p.x - cn2 * diff) * inv_s,
                        cn + (rn2 * p.y + cn2 * diff) * inv_s);
    u_rad = min(raw_u, 1.0);
    g_rad = (2.0 * p - raw_u * d_denom) * inv_denom;
  }
  if (rn < 0.25) {
    float blend = smoothstep(0.0, 0.25, rn);
    bevel_u = mix(u_sq, u_rad, blend);
    outward_grad = mix(g_sq, g_rad, blend) * side;
  } else {
    bevel_u = u_rad;
    outward_grad = g_rad * side;
  }
}

vec4 sampleFrost(vec2 coords, vec2 pixel_offset, float spread) {
  vec2 offset = pixel_offset * spread;
  return texture(uFrost,
                 clamp(coords + uFrostX * offset.x + uFrostY * offset.y,
                       uFrostBounds.xy, uFrostBounds.zw));
}

vec3 straightRgb(vec4 color) {
  return color.rgb / max(color.a, 0.00001);
}

vec3 adaptiveHighlightColor(vec3 background_color) {
  const vec3 luma_weights = vec3(0.299, 0.587, 0.114);
  float luminance = dot(background_color, luma_weights);
  float maximum =
      max(max(background_color.r, background_color.g), background_color.b);
  float minimum =
      min(min(background_color.r, background_color.g), background_color.b);
  float color_saturation = maximum > 0.0 ? (maximum - minimum) / maximum : 0.0;
  vec3 colored_highlight = vec3(1.0);
  if (luminance > 0.001) {
    colored_highlight = background_color / luminance;
    float gray = dot(colored_highlight, luma_weights);
    colored_highlight = min(mix(vec3(gray), colored_highlight, 1.3), vec3(1.0));
  }
  float color_influence =
      smoothstep(0.0, 0.6, luminance) * smoothstep(0.0, 0.4, color_saturation);
  return mix(vec3(1.0), colored_highlight, color_influence);
}

vec3 glassLighting(vec2 outward_dir,
                   float signed_distance,
                   float thickness,
                   float u,
                   vec2 light_direction,
                   vec3 background_color) {
  float surface_shape = u * u;
  float thickness_factor = clamp((thickness - 5.0) * 0.5, 0.0, 1.0);
  float rim_position = min(signed_distance, 0.0) / max(uRimWidth, 0.0001);
  float rim = 1.0 / (1.0 + uRimFalloff * rim_position * rim_position);
  if (surface_shape < 0.01 || thickness_factor < 0.01 || rim < 0.01 ||
      uLightIntensity < 0.01 || uEdgeStrength < 0.01) {
    return vec3(0.0);
  }

  float main_light = max(0.0, dot(outward_dir, light_direction));
  float opposite_light = max(0.0, dot(outward_dir, -light_direction));
  float influence = main_light + opposite_light * uOppositeLightStrength;
  float directional = mix(0.12, 1.0, influence * influence);
  vec3 highlight_color = adaptiveHighlightColor(background_color);
  return highlight_color * (0.42 * directional * uLightIntensity * rim *
                            thickness_factor * surface_shape * uEdgeStrength);
}

vec3 applyGlassTint(vec3 color) {
  float strength = clamp(uTintStrength * uTint.a, 0.0, 1.0);
  float tint_luminance = dot(uTint.rgb, vec3(0.299, 0.587, 0.114));
  if (tint_luminance < 0.5) {
    return mix(color, color * uTint.rgb * 2.0, strength);
  }
  vec3 screened = vec3(1.0) - (vec3(1.0) - color) * (vec3(1.0) - uTint.rgb);
  return mix(color, screened, strength);
}

void main() {
  vec2 position = (FlutterFragCoord().xy - uOrigin) * uScale;
  vec2 coords = uFrostOrigin + uFrostX * position.x + uFrostY * position.y;
  if (roundedBoxDistance(position) < -uInteriorInset) {
    fragColor = withOverlay(
        texture(uShadedFrost, clamp(coords, uFrostBounds.xy, uFrostBounds.zw)) *
            uOpacity,
        1.0);
    return;
  }

  float thickness = max(uThickness, 0.0001);
  float bevel_width = max(thickness * uBevelWidthScale, 0.0001);
  float signed_distance;
  float bevel_u;
  vec2 outward_grad;
  roundedBoxField(position, bevel_width, signed_distance, bevel_u,
                  outward_grad);

  float foreground_alpha = clamp(0.5 - signed_distance, 0.0, 1.0);
  if (foreground_alpha < 0.004) {
    fragColor = vec4(0.0);
    return;
  }

  vec2 outward_dir = vec2(0.0);
  vec2 displacement = vec2(0.0);
  if (signed_distance > -bevel_width && bevel_u > 0.0) {
    float grad_len = length(outward_grad);
    if (grad_len > 0.0001) {
      outward_dir = outward_grad / grad_len;
    }
    const float kMaxSlope = 0.85;
    float slope = clamp(kMaxSlope * bevel_u * bevel_u * min(grad_len, 1.0),
                        0.0, kMaxSlope);
    float normal_z = sqrt(max(0.0, 1.0 - slope * slope));
    vec3 surface_normal = normalize(
        vec3(outward_dir * (slope / uBevelWidthScale), normal_z));
    float height = thickness * normal_z;
    vec3 incident = vec3(0.0, 0.0, -1.0);
    vec3 refracted_ray =
        refract(incident, surface_normal, 1.0 / max(uRefractiveIndex, 1.0));
    float ray_length =
        (height + thickness * 8.0) / max(0.001, abs(refracted_ray.z));
    displacement = refracted_ray.xy * ray_length * uRefractionDepthScale;
  }

  vec4 refracted_green = sampleFrost(coords, displacement, 1.0);
  vec3 refracted_rgb = straightRgb(refracted_green);
  if (uDispersion > 0.0001 && any(notEqual(displacement, vec2(0.0)))) {
    float chroma = uDispersion * 0.5;
    vec4 refracted_red = sampleFrost(coords, displacement, 1.0 + chroma);
    vec4 refracted_blue = sampleFrost(coords, displacement, 1.0 - chroma);
    refracted_rgb = vec3(straightRgb(refracted_red).r, refracted_rgb.g,
                         straightRgb(refracted_blue).b);
  }

  float material_alpha = refracted_green.a;
  vec3 material_rgb = applyGlassTint(refracted_rgb);
  vec2 light_direction = vec2(cos(uLightAngle), sin(uLightAngle));
  material_rgb += glassLighting(outward_dir, signed_distance, thickness,
                                bevel_u, light_direction, refracted_rgb);
  float luminance = dot(material_rgb, vec3(0.2126, 0.7152, 0.0722));
  material_rgb = mix(vec3(luminance), material_rgb, uSaturation);
  material_rgb += uBrightness >= 0.0 ? uBrightness * (1.0 - material_rgb)
                                     : uBrightness * material_rgb;
  material_rgb = clamp(material_rgb, 0.0, 1.0);

  // Premultiplied, masked to the window's shape.
  fragColor = withOverlay(vec4(material_rgb * material_alpha, material_alpha) *
                              (foreground_alpha * uOpacity),
                          foreground_alpha);
}
