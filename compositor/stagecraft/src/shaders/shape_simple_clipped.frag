#version 450
precision highp float;
precision highp int;

// Zero-SSBO fragment shader for a solid shape (rect/rrect/circle/oval, fill or
// stroke) clipped by a single axis-aligned ClipRRect/ClipRect passed in flat
// varyings. Eliminates shapes[] and clips[] SSBO traffic for tile/card fills
// and borders inside MaterialBegin clips.
layout(location = 0) in vec2 v_scene;
layout(location = 1) flat in vec4 v_rect;
layout(location = 2) flat in vec4 v_radii_top;
layout(location = 3) flat in vec4 v_radii_bottom;
layout(location = 4) flat in mediump vec4 v_color;
layout(location = 5) flat in vec2 v_params;
layout(location = 6) flat in vec4 v_clip_rect;
layout(location = 7) flat in vec4 v_clip_rtop;
layout(location = 8) flat in vec4 v_clip_rbot;
layout(location = 0) out mediump vec4 frag_color;

float rrectDistance(vec2 p, vec4 rect, vec4 radii_top, vec4 radii_bottom) {
  const vec2 ul = radii_top.xy;
  const vec2 ur = radii_top.zw;
  const vec2 lr = radii_bottom.xy;
  const vec2 ll = radii_bottom.zw;

  vec2 corner = vec2(0.0);
  vec2 radius = vec2(0.0);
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

float clipCoverageFast(vec2 q, vec4 rect, vec4 radii_top, vec4 radii_bottom) {
  if (all(equal(radii_top, vec4(0.0))) && all(equal(radii_bottom, vec4(0.0)))) {
    return (q.x >= rect.x && q.x < rect.z && q.y >= rect.y && q.y < rect.w)
               ? 1.0
               : 0.0;
  }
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
    dist = (length((q - corner) / radius) - 1.0) * min(radius.x, radius.y);
  } else {
    dist = max(max(rect.x - q.x, q.x - rect.z), max(rect.y - q.y, q.y - rect.w));
  }
  return clamp(0.5 - dist / max(fwidth(dist), 0.00001), 0.0, 1.0);
}

void main() {
  const vec2 p = v_scene;
  const float clip = clipCoverageFast(p, v_clip_rect, v_clip_rtop, v_clip_rbot);
  if (clip <= 0.0) {
    discard;
  }
  const float stroke_w = v_params.x;
  const bool aa = v_params.y > 0.5;
  const bool no_radii =
      all(equal(v_radii_top, vec4(0.0))) && all(equal(v_radii_bottom, vec4(0.0)));
  float cov;
  if (no_radii && stroke_w <= 0.0) {
    if (aa) {
      const float ox = max(0.0, min(p.x + 0.5, v_rect.z) - max(p.x - 0.5, v_rect.x));
      const float oy = max(0.0, min(p.y + 0.5, v_rect.w) - max(p.y - 0.5, v_rect.y));
      cov = ox * oy;
    } else {
      cov = (p.x >= v_rect.x && p.x < v_rect.z && p.y >= v_rect.y && p.y < v_rect.w)
                ? 1.0
                : 0.0;
    }
  } else {
    const float dist = rrectDistance(p, v_rect, v_radii_top, v_radii_bottom);
    if (stroke_w > 0.0) {
      const float half_w = 0.5 * stroke_w;
      if (aa) {
        const float outer = clamp(0.5 - (dist - half_w), 0.0, 1.0);
        const float inner = clamp(0.5 - (dist + half_w), 0.0, 1.0);
        cov = outer - inner;
      } else {
        cov = abs(dist) <= half_w ? 1.0 : 0.0;
      }
    } else {
      cov = aa ? clamp(0.5 - dist, 0.0, 1.0) : (dist <= 0.0 ? 1.0 : 0.0);
    }
  }
  if (cov <= 0.0) {
    discard;
  }
  frag_color = v_color * (cov * clip);
}
