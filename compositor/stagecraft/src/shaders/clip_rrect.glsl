#ifndef CLIP_RRECT_GLSL
#define CLIP_RRECT_GLSL

// A program specialized by features.glsl includes it first and leaves out
// the clip kinds its pipeline does not draw; every other one keeps them all.
#ifndef FEATURES_GLSL
#define WHEN_FEATURE(feature, cond) (cond)
#define UNLESS_FEATURE(feature, cond) (cond)
#endif

// One physical pixel of antialiasing, as Impeller's analytic edges.
float edge(float distance) {
  return clamp(0.5 - distance / max(fwidth(distance), 0.00001), 0.0, 1.0);
}

// Signed winding delta (+1, -1, or 0) for the +x ray from `p` crossing edge
// `e` (half-open in y so vertices are counted once; exact division-free test).
int edgeWindingDelta(vec4 e, vec2 p) {
  if ((e.y <= p.y) == (e.w <= p.y) || max(e.x, e.z) <= p.x) {
    return 0;
  }
  const bool up = e.w > e.y;
  if (min(e.x, e.z) > p.x) {
    return up ? 1 : -1;
  }
  const float lhs = (p.y - e.y) * (e.z - e.x);
  const float rhs = (p.x - e.x) * (e.w - e.y);
  return (up ? (lhs > rhs) : (lhs < rhs)) ? (up ? 1 : -1) : 0;
}

// Axis-aligned rect/rrect clip coverage at `q`, shared by clip_coverage.glsl
// and shape_simple.frag (-DWITH_CLIPS).
float rrectClipCoverage(vec2 q, vec4 rect, vec4 radii_top, vec4 radii_bottom) {
  if (UNLESS_FEATURE(FEATURE_RRECT,
                     all(equal(radii_top, vec4(0.0))) && all(equal(radii_bottom, vec4(0.0))))) {
    // Hard edges: a pixel is in when its centre is, as a non-AA clip.
    return (q.x >= rect.x && q.x < rect.z && q.y >= rect.y && q.y < rect.w)
               ? 1.0
               : 0.0;
  }
  // Radii are scaled to fit (record.rs), so the four corner boxes are
  // disjoint: a point is in at most one, and only there is the edge curved.
  const vec2 ul = radii_top.xy;
  const vec2 ur = radii_top.zw;
  const vec2 lr = radii_bottom.xy;
  const vec2 ll = radii_bottom.zw;
  vec2 radius = vec2(0.0);
  vec2 corner = vec2(0.0);
  if (q.x < rect.x + ul.x && q.y < rect.y + ul.y) {
    radius = ul;
    corner = rect.xy + ul;
  } else if (q.x > rect.z - ur.x && q.y < rect.y + ur.y) {
    radius = ur;
    corner = vec2(rect.z - ur.x, rect.y + ur.y);
  } else if (q.x > rect.z - lr.x && q.y > rect.w - lr.y) {
    radius = lr;
    corner = rect.zw - lr;
  } else if (q.x < rect.x + ll.x && q.y > rect.w - ll.y) {
    radius = ll;
    corner = vec2(rect.x + ll.x, rect.w - ll.y);
  }
  float dist;
  if (radius.x > 0.0 && radius.y > 0.0) {
    // Gradient-normalized distance to the corner's ellipse, matching shape_rrect.
    const vec2 e = (q - corner) / radius;
    const float k0 = length(e);
    if (k0 < 1e-6) {
      dist = -min(radius.x, radius.y);
    } else {
      const float k1 = length(e / radius);
      dist = k0 * (k0 - 1.0) / max(k1, 1e-6);
    }
  } else {
    dist = max(max(rect.x - q.x, q.x - rect.z), max(rect.y - q.y, q.y - rect.w));
  }
  // Euclidean gradient length keeps the 1-pixel AA fringe uniform around 45-degree
  // corners (L1 fwidth widens it by sqrt(2) along the diagonal).
  const float grad = max(length(vec2(dFdx(dist), dFdy(dist))), 0.00001);
  return clamp(0.5 - dist / grad, 0.0, 1.0);
}

#endif
