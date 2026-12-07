// A window draw's coverage and client, as Impeller's window_surface.glsl.
// Shared by compose.frag and window_glass.frag; the includer declares
// `surface_texture` and either defines DRAW_RECORD (e.g. `draws[pass.draw]`)
// or includes draw_varyings.glsl.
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
#define WIN_LAYER_OPACITY                                              \
  vec4(draws[DRAW_RECORD.layers_first].params.w,                       \
       draws[DRAW_RECORD.layers_first].params.z,                       \
       draws[DRAW_RECORD.layers_first + 1u].params.z,                  \
       draws[DRAW_RECORD.layers_first + 2u].params.z)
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

// The client's app look; a stand-in when it has none (params.w is 0).
layout(set = 1, binding = 2) uniform sampler3D look_texture;

// A premultiplied client sample through its app look, as GLES grades the
// copy: straight color, the look on the SDR range, premultiplied again.
mediump vec4 graded(mediump vec4 color) {
  if (WIN_PARAMS.w == 0.0) {
    return color;
  }
  const float alpha = float(color.a);
  const vec3 rgb = vec3(color.rgb) / max(alpha, 1.0 / 1024.0);
  // Sample texel centres: 0 and 1 land on the first and last entries.
  const float size = float(textureSize(look_texture, 0).x);
  const vec3 at = clamp(rgb, 0.0, 1.0) * ((size - 1.0) / size) + 0.5 / size;
  // Highlights above white keep their excess; GLES stores the graded copy
  // in RGBA8, which clamps.
  const vec3 looked = textureLod(look_texture, at, 0.0).rgb + max(rgb - 1.0, 0.0);
  return clamp(vec4(looked * alpha, alpha), 0.0, 1.0);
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
  if (all(equal(window, content))) {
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

// One layer where it covers: its buffer within its limits, times its
// opacity; transparent elsewhere, as a quad of its own would leave it.
mediump vec4 layerColor(sampler2D image, vec2 uv, vec4 limits, vec4 coverage, mediump float opacity) {
  if (opacity > 0.0 && all(greaterThanEqual(uv, coverage.xy)) &&
      all(lessThanEqual(uv, coverage.zw))) {
    return textureLod(image, clamp(uv, limits.xy, limits.zw), 0.0) * opacity;
  }
  return vec4(0.0);
}

// The window's layers over each other, premultiplied: what a merge of
// them into one image would hold at this point.
mediump vec4 layeredClient() {
  const mediump vec4 opacities = WIN_LAYER_OPACITY;
  mediump vec4 color = layerColor(surface_texture, v_uv, WIN_LIMITS, WIN_COVERAGE, opacities.x);
  mediump vec4 above = layerColor(layer_textures[0], v_layer_uv[0], WIN_LAYER_LIMITS(0),
                                  WIN_LAYER_COVERAGE(0), opacities.y);
  color = above + color * (1.0 - above.a);
  above = layerColor(layer_textures[1], v_layer_uv[1], WIN_LAYER_LIMITS(1),
                     WIN_LAYER_COVERAGE(1), opacities.z);
  color = above + color * (1.0 - above.a);
  above = layerColor(layer_textures[2], v_layer_uv[2], WIN_LAYER_LIMITS(2),
                     WIN_LAYER_COVERAGE(2), opacities.w);
  return above + color * (1.0 - above.a);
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
    if (inStrip(uv)) {
      return stripColor() * surface_op;
    }
  }
  return vec4(0.0);
}
#endif
