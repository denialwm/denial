// A window draw's coverage and client, as Impeller's window_surface.glsl.
// Shared by compose.frag and window_glass.frag; the includer includes
// features.glsl, declares `surface_texture` and either defines DRAW_RECORD
// (e.g. `draws[pass.draw]`) or includes draw_varyings.glsl.
#ifdef DRAW_RECORD
#define WIN_PARAMS DRAW_RECORD.params
#define WIN_FLAGS DRAW_RECORD.flags
#define WIN_LIMITS DRAW_RECORD.limits
#define WIN_COVERAGE DRAW_RECORD.coverage
#define WIN_WINDOW DRAW_RECORD.window
#define WIN_CONTENT DRAW_RECORD.content
#define WIN_FRAME DRAW_RECORD.frame
#define WIN_STRIP DRAW_RECORD.strip
#define WIN_STRIP_TEXEL vec2(DRAW_RECORD.strip_u, DRAW_RECORD.strip_v)
#ifdef LAYERED
#define WIN_LAYER_LIMITS(i) draws[DRAW_RECORD.layers_first + uint(i)].limits
#define WIN_LAYER_COVERAGE(i) draws[DRAW_RECORD.layers_first + uint(i)].coverage
#define WIN_LAYER_STRIP_TEXEL(i)                                        \
  vec2(draws[DRAW_RECORD.layers_first + uint(i)].strip_u,               \
       draws[DRAW_RECORD.layers_first + uint(i)].strip_v)
#define WIN_LAYER_OPACITY                                              \
  vec4(draws[DRAW_RECORD.layers_first].params.w,                       \
       draws[DRAW_RECORD.layers_first].params.z,                       \
       draws[DRAW_RECORD.layers_first + 1u].params.z,                  \
       draws[DRAW_RECORD.layers_first + 2u].params.z)
#define WIN_LAYER_GRADES                                               \
  vec4(draws[DRAW_RECORD.layers_first].params.y,                       \
       draws[DRAW_RECORD.layers_first].params.x,                       \
       draws[DRAW_RECORD.layers_first + 1u].params.x,                  \
       draws[DRAW_RECORD.layers_first + 2u].params.x)
#endif
#elif !defined(WIN_PARAMS)
#define WIN_PARAMS v_params
#define WIN_FLAGS v_flags
#define WIN_LIMITS v_limits
#define WIN_COVERAGE v_coverage
#define WIN_WINDOW v_window
#define WIN_CONTENT v_content
#define WIN_FRAME v_frame
#define WIN_STRIP v_strip
#define WIN_STRIP_TEXEL v_strip_texel
#ifdef LAYERED
#define WIN_LAYER_LIMITS(i) v_layer_limits[i]
#define WIN_LAYER_COVERAGE(i) v_layer_coverage[i]
#define WIN_LAYER_OPACITY v_layer_opacity
#endif
#endif

// One client color grade; std430 layout matches `record::ColorGrade`.
struct ColorGrade {
  // Transfer function decode parameters (`decode_params`).
  vec4 params;
  // Column 0 of `to_scene` in `.xyz`, `luma.x` in `.w`.
  vec4 col0;
  // Column 1 of `to_scene` in `.xyz`, `luma.y` in `.w`.
  vec4 col1;
  // Column 2 of `to_scene` in `.xyz`, `luma.z` in `.w`.
  vec4 col2;
  // Content peak, knee, headroom, extended flag.
  vec4 tone;
  // x: alpha_mode (1 premul electrical, 2 premul optical, 3 straight),
  // y: convert (0 or 1),
  // z: decode code (0..=8),
  // w: has_look (0 or 1).
  uvec4 meta;
};

layout(std430, set = 0, binding = 7) restrict readonly buffer ColorGrades {
  ColorGrade color_grades[];
};

// The client's app look; a stand-in when it has none.
layout(set = 1, binding = 2) uniform sampler3D look_texture;

vec3 decodeLight(vec3 v, uint decode, vec4 decode_params, vec3 luma) {
  const vec3 a = abs(v);
  if (decode == 0u) {
    return sign(v) * pow(a, vec3(decode_params.x));
  }
  if (decode == 1u) {
    return sign(v) * mix(a / 12.92, pow((a + 0.055) / 1.055, vec3(2.4)), step(0.04045, a));
  }
  if (decode == 2u) {
    return decode_params.y * pow(max(v + decode_params.x, 0.0), vec3(2.4));
  }
  if (decode == 3u) {
    const vec3 e = pow(clamp(v, 0.0, 1.0), vec3(1.0 / 78.84375));
    return pow(max(e - 0.8359375, 0.0) / (18.8515625 - 18.6875 * e),
               vec3(1.0 / 0.1593017578125));
  }
  if (decode == 4u) {
    const vec3 c = clamp(v, 0.0, 1.0);
    const vec3 scene = mix(
        c * c / 3.0,
        (exp((c - 0.55991073) / 0.17883277) + 0.28466892) / 12.0,
        step(0.5, c));
    return scene * pow(max(dot(luma, scene), 1e-6), decode_params.x);
  }
  if (decode == 6u) {
    return sign(v) * mix(a / 4.0, pow((a + 0.1115) / 1.1115, vec3(1.0 / 0.45)), step(0.0913, a));
  }
  if (decode == 7u) {
    return pow(vec3(10.0), decode_params.x * (v - 1.0)) * step(1e-7, v);
  }
  if (decode == 8u) {
    return sign(v) * mix(a / 4.5, pow((a + 0.099) / 1.099, vec3(1.0 / 0.45)), step(0.081, a));
  }
  return v;
}

// Highlights above the knee roll off on the largest channel, keeping hue,
// so the content peak lands on the headroom.
vec3 toneMap(vec3 rgb, vec4 tone) {
  const float peak = tone.x;
  const float knee = tone.y;
  const float headroom = tone.z;
  const float m = max(max(rgb.r, rgb.g), rgb.b);
  if (peak > headroom && knee < headroom && m > knee) {
    const float span = headroom - knee;
    const float u = (m - knee) / span;
    const float range = (peak - knee) / span;
    rgb *= (knee + span * u * (1.0 + u / (range * range)) / (1.0 + u)) / m;
  }
  return tone.w > 0.5 ? min(rgb, vec3(headroom)) : clamp(rgb, 0.0, headroom);
}

vec3 sampleLook(vec3 rgb) {
  // Sample texel centres: 0 and 1 land on the first and last entries.
  const float size = float(textureSize(look_texture, 0).x);
  const vec3 at = clamp(rgb, 0.0, 1.0) * ((size - 1.0) / size) + 0.5 / size;
  // A look grades SDR range; highlights above white keep their excess.
  return textureLod(look_texture, at, 0.0).rgb + max(rgb - 1.0, 0.0);
}

// Grades a client sample as GLES `SCANOUT_FRAGMENT_SHADER` does:
// mode == -1.0: straight alpha only (no SSBO read).
// mode == -2.0: premultiplied app look only (no SSBO read).
// mode >= 1.0: full ColorGrade at color_grades[uint(mode) - 1u].
mediump vec4 gradedAs(vec4 color, float mode) {
  const float alpha = color.a;
  if (mode < 0.0) {
    if (mode > -1.5) {
      return vec4(color.rgb * alpha, alpha);
    }
    const vec3 rgb = color.rgb / max(alpha, 1.0 / 1024.0);
    return vec4(sampleLook(rgb) * alpha, alpha);
  }
  const ColorGrade g = color_grades[uint(mode) - 1u];
  const uint alpha_mode = g.meta.x;
  vec3 rgb = color.rgb;
  if (alpha_mode == 1u) {
    rgb /= max(alpha, 1.0 / 1024.0);
  }
  if (g.meta.y != 0u) {
    const vec3 luma = vec3(g.col0.w, g.col1.w, g.col2.w);
    vec3 light = decodeLight(rgb, g.meta.z, g.params, luma);
    if (alpha_mode == 2u) {
      light /= max(alpha, 1.0 / 1024.0);
    }
    const mat3 to_scene = mat3(g.col0.xyz, g.col1.xyz, g.col2.xyz);
    light = toneMap(to_scene * light, g.tone);
    rgb = sign(light) * pow(abs(light), vec3(1.0 / 2.2));
  }
  if (g.meta.w != 0u) {
    rgb = sampleLook(rgb);
  }
  rgb *= alpha;
  return vec4(rgb, alpha);
}

// A client sample through the draw's own grade, WIN_PARAMS.w; 0.0: none.
mediump vec4 graded(vec4 color) {
  const float mode = WIN_PARAMS.w;
  if (UNLESS_FEATURE(FEATURE_GRADE, mode == 0.0)) {
    return color;
  }
  return gradedAs(color, mode);
}

// Local units per target pixel, from how the window's frame maps to the
// target. Unlike fwidth of a distance, it does not jump where the distance
// turns from one edge to the other (a square corner's diagonal): there
// fwidth sums both axes, and a corner pixel whole inside the window was
// drawn partly transparent.
float invLocalPixel(vec2 local) {
  const vec2 dx = dFdx(local);
  const vec2 dy = dFdy(local);
  return inversesqrt(max(abs(dx.x * dy.y - dx.y * dy.x), 1e-12));
}

// Bounds with one corner radius: whole where a pixel's centre is half a
// pixel inside.
float roundedCoverage(vec2 position, vec4 bounds, float corner_radius, float inv_pixel) {
  vec2 half_size = max((bounds.zw - bounds.xy) * 0.5, vec2(0.0));
  vec2 centered = abs(position - (bounds.xy + bounds.zw) * 0.5);
  float d;
  if (corner_radius <= 0.0) {
    vec2 q = centered - half_size;
    d = max(q.x, q.y);
  } else {
    corner_radius = min(corner_radius, min(half_size.x, half_size.y));
    vec2 q = centered - half_size + corner_radius;
    d = min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - corner_radius;
  }
  return clamp(0.5 - d * inv_pixel, 0.0, 1.0);
}

// The window's coverage (`outer`) and its content's (`inner`), disjoint at
// the inner antialiased edge.
void windowCoverage(vec2 local, out float outer, out float inner) {
  const vec4 window = WIN_WINDOW;
  const vec4 content = WIN_CONTENT;
  const float radius = WIN_PARAMS.x;
  const float inv_pixel = invLocalPixel(local);
  outer = roundedCoverage(local, window, radius, inv_pixel);
  if (UNLESS_FEATURE(FEATURE_FRAME, all(equal(window, content)))) {
    inner = outer;
  } else {
    const float inset = max(content.x - window.x, 0.0);
    inner = min(outer, roundedCoverage(local, content, max(radius - inset, 0.0), inv_pixel));
  }
}

// Whether `uv` falls in the draw's backing strip: a content-inset
// presentation fills it with one texel of the client
// (DenialTexturePresentation).
bool inStrip(vec2 uv) {
  const vec4 strip = WIN_STRIP;
  return strip.z > strip.x && all(greaterThanEqual(uv, strip.xy)) &&
         all(lessThan(uv, strip.zw));
}

// The strip's fill: its texel's centre, which linear sampling reads alone.
mediump vec4 stripColor() {
  return graded(textureLod(surface_texture, WIN_STRIP_TEXEL, 0.0));
}

bool inCoverage(vec2 uv) {
  const vec4 coverage = WIN_COVERAGE;
  return all(greaterThanEqual(uv, coverage.xy)) && all(lessThanEqual(uv, coverage.zw));
}

#ifdef LAYERED
// A native window's further layers, lowest first. A layer the window does
// not have has no opacity; its binding holds a stand-in.
layout(set = 1, binding = 3) uniform sampler2D layer_textures[3];

// A 10-bit sample's luma and chroma, read as 16 bits with the ten at the
// top, as RGB. `matrix` is twice 0 for BT.601, 1 for BT.709 or 2 for BT.2020,
// plus one for full range (`device::Chroma`).
vec3 planesToRgb(float luma, vec2 chroma, uint matrix) {
  const vec3 code = vec3(luma, chroma) * (65535.0 / 64.0);
  const vec3 ycc = (matrix & 1u) != 0u ? (code - vec3(0.0, 512.0, 512.0)) / 1023.0
                                       : (code - vec3(64.0, 512.0, 512.0)) / vec3(876.0, 896.0, 896.0);
  const uint encoding = matrix >> 1;
  const vec2 k = encoding == 0u   ? vec2(0.299, 0.114)
                 : encoding == 1u ? vec2(0.2126, 0.0722)
                                  : vec2(0.2627, 0.0593);
  const float r = ycc.x + 2.0 * (1.0 - k.x) * ycc.z;
  const float b = ycc.x + 2.0 * (1.0 - k.y) * ycc.y;
  return vec3(r, (ycc.x - k.x * r - k.y * b) / (1.0 - k.x - k.y), b);
}

// One layer where it covers: its buffer within its limits through its own
// grade (0.0: none), times its opacity; transparent elsewhere, as a quad of
// its own would leave it. With a `next_opacity` of -1.0 the next layer is its
// chroma and `next_grade` their matrix.
mediump vec4 layerColor(sampler2D image, vec2 uv, vec4 limits, vec4 coverage, mediump float opacity,
                        float grade, sampler2D next, vec2 next_uv, vec4 next_limits,
                        mediump float next_opacity, float next_grade) {
  if (opacity > 0.0 && all(greaterThanEqual(uv, coverage.xy)) &&
      all(lessThanEqual(uv, coverage.zw))) {
    vec4 color = textureLod(image, clamp(uv, limits.xy, limits.zw), 0.0);
    if (WHEN_FEATURE(FEATURE_LAYER_PLANES, next_opacity < 0.0)) {
      const vec2 chroma = textureLod(next, clamp(next_uv, next_limits.xy, next_limits.zw), 0.0).rg;
      color = vec4(planesToRgb(color.r, chroma, uint(next_grade)), 1.0);
    }
    if (WHEN_FEATURE(FEATURE_LAYER_GRADE, grade != 0.0)) {
      return gradedAs(color, grade) * opacity;
    }
    // YCbCr converts to colors past black and white, which a layer above
    // would blend with where a buffer of RGB holds none.
    return clamp(color, 0.0, 1.0) * opacity;
  }
  return vec4(0.0);
}

// The window's layers over each other, premultiplied: what a merge of
// them into one image would hold at these coordinates. Front-to-back
// compositing stops once an opaque upper layer (such as a browser's
// WebRender subsurface) reaches full alpha, skipping texture fetches for
// covered lower layers. Constant indices: a YCbCr layer samples through
// its own binding's immutable sampler.
mediump vec4 layeredClientAt(vec2 uv0, vec2 uv1, vec2 uv2, vec2 uv3) {
  const mediump vec4 opacities = WIN_LAYER_OPACITY;
  const vec4 grades = WIN_LAYER_GRADES;
  const mediump float opaque_alpha = 1.0 - 1.0 / 1024.0;
  mediump vec4 color = layerColor(layer_textures[2], uv3, WIN_LAYER_LIMITS(2),
                                  WIN_LAYER_COVERAGE(2), opacities.w, grades.w,
                                  layer_textures[2], uv3, WIN_LAYER_LIMITS(2), 0.0, 0.0);
  if (color.a < opaque_alpha) {
    mediump vec4 under = layerColor(layer_textures[1], uv2, WIN_LAYER_LIMITS(1),
                                    WIN_LAYER_COVERAGE(1), opacities.z, grades.z,
                                    layer_textures[2], uv3, WIN_LAYER_LIMITS(2), opacities.w,
                                    grades.w);
    color += under * (1.0 - color.a);
  }
  if (color.a < opaque_alpha) {
    mediump vec4 under = layerColor(layer_textures[0], uv1, WIN_LAYER_LIMITS(0),
                                    WIN_LAYER_COVERAGE(0), opacities.y, grades.y,
                                    layer_textures[1], uv2, WIN_LAYER_LIMITS(1), opacities.z,
                                    grades.z);
    color += under * (1.0 - color.a);
  }
  if (color.a < opaque_alpha) {
    mediump vec4 under =
        layerColor(surface_texture, uv0, WIN_LIMITS, WIN_COVERAGE, opacities.x, grades.x,
                   layer_textures[0], uv1, WIN_LAYER_LIMITS(0), opacities.y, grades.y);
    color += under * (1.0 - color.a);
  }
  return color;
}

// The window's layers at this fragment, or their composite backing strip fill
// when the fragment lies in the presentation's strip (`v_local`). The layers
// are sampled at one place in the program: every copy carries their grades.
mediump vec4 layeredClient() {
  vec2 uv0 = v_uv;
  vec2 uv1 = v_layer_uv[0];
  vec2 uv2 = v_layer_uv[1];
  vec2 uv3 = v_layer_uv[2];
  if (WHEN_FEATURE(FEATURE_STRIP, inStrip(v_local))) {
    uv0 = WIN_STRIP_TEXEL;
    uv1 = WIN_LAYER_STRIP_TEXEL(0);
    uv2 = WIN_LAYER_STRIP_TEXEL(1);
    uv3 = WIN_LAYER_STRIP_TEXEL(2);
  }
  return layeredClientAt(uv0, uv1, uv2, uv3);
}

// The layers under the window's look and surface opacity.
mediump vec4 windowSurface(vec2 uv, float inner) {
  if (inner > 0.0 && WIN_FLAGS.z != 0u) {
    const mediump float surface_op = WIN_PARAMS.z;
    return graded(layeredClient()) * surface_op;
  }
  return vec4(0.0);
}
#else
// The client at `uv`, with its surface opacity; its strip's fill beside
// it, and transparent elsewhere outside the texture's coverage.
mediump vec4 windowSurface(vec2 uv, float inner) {
  const vec4 limits = WIN_LIMITS;
  if (inner > 0.0 && WIN_FLAGS.z != 0u) {
    const mediump float surface_op = WIN_PARAMS.z;
    if (inCoverage(uv)) {
      return graded(textureLod(surface_texture, clamp(uv, limits.xy, limits.zw), 0.0)) * surface_op;
    }
    if (WHEN_FEATURE(FEATURE_STRIP, inStrip(uv))) {
      return stripColor() * surface_op;
    }
  }
  return vec4(0.0);
}
#endif
