// Clip coverage for fragment shaders; needs clip.glsl.
#include "clip_rrect.glsl"

// Path clips' polygon edges in their clips' spaces: x0, y0, x1, y1.
layout(std430, set = 0, binding = 3) restrict readonly buffer Edges {
  vec4 edges[];
};

// A path clip at the pixel centre `q`, as the engine's single-sample
// stencil fill: in or out. Edges count where they cross the ray from `q`
// towards +x, each row half-open (an edge holds its upper end, not its
// lower), signed by direction for the nonzero rule.
float pathCoverage(uvec4 path, vec4 bounds, vec2 q) {
  if (q.x < bounds.x || q.x >= bounds.z || q.y < bounds.y || q.y >= bounds.w) {
    return 0.0;
  }
  int winding = 0;
  const uint end = path.x + path.y;
  for (uint i = path.x; i < end; ++i) {
    winding += edgeWindingDelta(edges[i], q);
  }
  const bool inside = path.z != 0u ? (winding & 1) != 0 : winding != 0;
  return inside ? 1.0 : 0.0;
}

float clipCoverage(Clip clip, vec2 scene) {
  const vec3 p = vec3(scene, 1.0);
  const float w = dot(clip.m2.xyz, p);
  const vec2 q = vec2(dot(clip.m0.xyz, p), dot(clip.m1.xyz, p)) / w;
  if (WHEN_FEATURE(FEATURE_PATH, clip.path.w != 0u)) {
    return pathCoverage(clip.path, clip.rect, q);
  }
  return rrectClipCoverage(q, clip.rect, clip.radii_top, clip.radii_bottom);
}

// The product of a draw's `count` clips from `first`, whose first one
// came flat from the vertex shader (draw_varyings.glsl): most draws have
// one clip or none, and Adreno reads storage slowly per pixel.
float drawClipsCoverage(Clip head, uint first, uint count, vec2 scene) {
  if (count == 0u) {
    return 1.0;
  }
  float coverage = clipCoverage(head, scene);
  for (uint i = 1u; WHEN_FEATURE(FEATURE_CLIPS, i < count); ++i) {
    coverage *= clipCoverage(clips[first + i], scene);
  }
  return coverage;
}

// The product of `count` clips from `first`.
float clipsCoverage(uint first, uint count, vec2 scene) {
  float coverage = 1.0;
  for (uint i = 0u; i < count; ++i) {
    coverage *= clipCoverage(clips[first + i], scene);
  }
  return coverage;
}

#ifdef FEATURES_GLSL
// The product of `count` clips from `first`, at least one.
float clipRunCoverage(uint first, uint count, vec2 scene) {
  float coverage = clipCoverage(clips[first], scene);
  for (uint i = 1u; WHEN_FEATURE(FEATURE_CLIPS, i < count); ++i) {
    coverage *= clipCoverage(clips[first + i], scene);
  }
  return coverage;
}
#endif
