#ifndef SHAPE_RRECT_GLSL
#define SHAPE_RRECT_GLSL

// Gradient-normalized signed distance to a rounded rectangle with arbitrary
// per-corner elliptical radii (covers rects, rounded rects, circles, ovals).
// Units are physical pixels (|grad| == 1 on the boundary).
float rrectDistance(vec2 p, vec4 rect, vec4 radii_top, vec4 radii_bottom) {
  const vec2 ul = radii_top.xy;
  const vec2 ur = radii_top.zw;
  const vec2 lr = radii_bottom.xy;
  const vec2 ll = radii_bottom.zw;

  vec2 radius = vec2(0.0);
  vec2 corner = vec2(0.0);
  if (p.x < rect.x + ul.x && p.y < rect.y + ul.y) {
    radius = ul;
    corner = rect.xy + ul;
  } else if (p.x > rect.z - ur.x && p.y < rect.y + ur.y) {
    radius = ur;
    corner = vec2(rect.z - ur.x, rect.y + ur.y);
  } else if (p.x > rect.z - lr.x && p.y > rect.w - lr.y) {
    radius = lr;
    corner = rect.zw - lr;
  } else if (p.x < rect.x + ll.x && p.y > rect.w - ll.y) {
    radius = ll;
    corner = vec2(rect.x + ll.x, rect.w - ll.y);
  }

  if (radius.x > 0.0 && radius.y > 0.0) {
    const vec2 q = (p - corner) / radius;
    const float k0 = length(q);
    if (k0 < 1e-6) {
      return -min(radius.x, radius.y);
    }
    const float k1 = length(q / radius);
    return k0 * (k0 - 1.0) / max(k1, 1e-6);
  }
  return max(max(rect.x - p.x, p.x - rect.z), max(rect.y - p.y, p.y - rect.w));
}

// Analytical coverage of a filled or stroked rect/rrect/circle/oval.
float rrectCoverage(vec2 p, vec4 rect, vec4 radii_top, vec4 radii_bottom,
                    float stroke_w, bool aa) {
  const bool no_radii =
      all(equal(radii_top, vec4(0.0))) && all(equal(radii_bottom, vec4(0.0)));
  if (no_radii && stroke_w <= 0.0) {
    if (aa) {
      // Exact separable 1D box overlap of [p-0.5, p+0.5] with [l, r].
      const float ox = max(0.0, min(p.x + 0.5, rect.z) - max(p.x - 0.5, rect.x));
      const float oy = max(0.0, min(p.y + 0.5, rect.w) - max(p.y - 0.5, rect.y));
      return ox * oy;
    }
    return (p.x >= rect.x && p.x < rect.z && p.y >= rect.y && p.y < rect.w)
               ? 1.0
               : 0.0;
  }
  const float dist = rrectDistance(p, rect, radii_top, radii_bottom);
  if (stroke_w > 0.0) {
    const float half_w = 0.5 * stroke_w;
    if (aa) {
      const float outer = clamp(0.5 - (dist - half_w), 0.0, 1.0);
      const float inner = clamp(0.5 - (dist + half_w), 0.0, 1.0);
      return outer - inner;
    }
    return abs(dist) <= half_w ? 1.0 : 0.0;
  }
  return aa ? clamp(0.5 - dist, 0.0, 1.0) : (dist <= 0.0 ? 1.0 : 0.0);
}

#endif
