#version 450
// An output rotation: the frame shown before it (the snapshot) over the
// frame just composed (the live layer), each turned and faded, over black.
// Both layers are the output buffer's size. A layer's u and v rows map a
// fragment's buffer position to its texture coordinate.
precision highp float;

layout(set = 0, binding = 0) uniform sampler2D live_layer;
layout(set = 0, binding = 1) uniform sampler2D snapshot_layer;

layout(push_constant) uniform Layers {
  // xyz: the u row; w: the live layer's opacity.
  vec4 live_u;
  // xyz: the v row; w: the buffer's width.
  vec4 live_v;
  // xyz: the u row; w: the snapshot's opacity.
  vec4 snapshot_u;
  // xyz: the v row; w: the buffer's height.
  vec4 snapshot_v;
} layers;

layout(location = 0) out vec4 frag_color;

// How much of the fragment the layer covers: one pixel of antialiasing at
// its edges.
float coverage(vec2 uv, vec2 size) {
  const vec2 px = uv * size;
  const vec2 inside = min(px, size - px);
  return clamp(min(inside.x, inside.y) + 0.5, 0.0, 1.0);
}

void main() {
  const vec2 size = vec2(layers.live_v.w, layers.snapshot_v.w);
  const vec3 at = vec3(gl_FragCoord.xy, 1.0);
  const vec2 live = vec2(dot(layers.live_u.xyz, at), dot(layers.live_v.xyz, at));
  const vec2 snapshot =
      vec2(dot(layers.snapshot_u.xyz, at), dot(layers.snapshot_v.xyz, at));
  vec3 rgb = textureLod(live_layer, live, 0.0).rgb * (layers.live_u.w * coverage(live, size));
  rgb = mix(rgb, textureLod(snapshot_layer, snapshot, 0.0).rgb,
            layers.snapshot_u.w * coverage(snapshot, size));
  frag_color = vec4(rgb, 1.0);
}
