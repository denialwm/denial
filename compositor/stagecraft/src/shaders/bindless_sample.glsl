#ifndef BINDLESS_SAMPLE_GLSL
#define BINDLESS_SAMPLE_GLSL

// Vulkan 1.2 bindless sampled-image table (set 1):
//   binding 0: runtime array of sampled 2D images (PARTIALLY_BOUND | UPDATE_AFTER_BIND)
//   binding 1: immutable nearest sampler
//   binding 2: immutable linear sampler
// Packed slot index format: bits 0..30 = image slot, bit 31 = nearest filter flag.
layout(set = 1, binding = 0) uniform texture2D bindless_textures[];
layout(set = 1, binding = 1) uniform sampler bindless_sampler_nearest;
layout(set = 1, binding = 2) uniform sampler bindless_sampler_linear;

mediump vec4 sampleBindless(uint tex_slot, vec2 uv) {
  const uint idx = tex_slot & 0x7fffffffu;
  if ((tex_slot & 0x80000000u) != 0u) {
    return textureLod(
        sampler2D(bindless_textures[nonuniformEXT(idx)], bindless_sampler_nearest),
        uv, 0.0);
  }
  return textureLod(
      sampler2D(bindless_textures[nonuniformEXT(idx)], bindless_sampler_linear),
      uv, 0.0);
}

#endif
