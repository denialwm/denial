#!/bin/sh
# Compiles the composer's shaders. The SPIR-V is committed; run this after
# editing a shader.
set -eu
cd "$(dirname "$0")"
for shader in compose.vert compose.frag slice_simple.vert slice_simple.frag shape.vert shape.frag shape_rect.vert shape_rect.frag shape_simple.vert shape_simple.frag shape_linear.vert shape_linear.frag shape_path.vert shape_path.frag direct_tex.vert direct_tex.frag direct_tex_image.vert direct_tex_glyph.vert direct_tex_glyph.frag direct_tex_blur.vert direct_tex_blur.frag glass.vert glass.frag glass_flat.frag blur.vert blur.frag downsample.frag window_glass.vert window_glass.frag window_glass_flat.vert window_glass_flat.frag; do
  glslc -O --target-env=vulkan1.3 "$shader" -o "$shader.spv"
done
# Folded multi-instance slice and flat glass vertex variants.
glslc -O --target-env=vulkan1.3 -DBATCH slice_simple.vert -o slice_simple_batch.vert.spv
glslc -O --target-env=vulkan1.3 -DBATCH slice_simple.frag -o slice_simple_batch.frag.spv
glslc -O --target-env=vulkan1.3 -DGLASS_FLAT glass.vert -o glass_flat.vert.spv
# Clipped variants (with clip_coverage.glsl or flat axis-aligned clip varyings).
glslc -O --target-env=vulkan1.3 -DWITH_CLIPS shape_simple.vert -o shape_simple_clipped.vert.spv
glslc -O --target-env=vulkan1.3 -DWITH_CLIPS shape_simple.frag -o shape_simple_clipped.frag.spv
glslc -O --target-env=vulkan1.3 -DWITH_CLIPS shape_linear.vert -o shape_linear_clipped.vert.spv
glslc -O --target-env=vulkan1.3 -DWITH_CLIPS shape_linear.frag -o shape_linear_clipped.frag.spv
glslc -O --target-env=vulkan1.3 -DWITH_CLIPS direct_tex_blur.frag -o direct_tex_blur_clipped.frag.spv
glslc -O --target-env=vulkan1.3 -DWITH_CLIPS shape_path.frag -o shape_path_clipped.frag.spv
# Single-instance compose: reads draws[pass.draw] in the preamble without flat varyings.
glslc -O --target-env=vulkan1.3 -DSINGLE_DRAW compose.frag -o compose_single.frag.spv
glslc -O --target-env=vulkan1.3 -DSINGLE_DRAW -DLAYERED compose.frag -o compose_single_layered.frag.spv
# The same programs for a native window drawn from its layers.
for shader in window_glass.vert window_glass.frag; do
  glslc -O --target-env=vulkan1.3 -DLAYERED "$shader" -o "${shader%.*}_layered.${shader##*.}.spv"
done
# Compute frost shaders (fused blur, zero-apron downsample, subgroup downsample, and stacked frost chaining).
glslc -O --target-env=vulkan1.3 frost_fused.comp -o frost_fused.comp.spv
glslc -O --target-env=vulkan1.3 frost_downsample.comp -o frost_downsample.comp.spv
glslc -O --target-env=vulkan1.3 frost_downsample_subgroup.comp -o frost_downsample_subgroup.comp.spv
glslc -O --target-env=vulkan1.3 frost_chain.comp -o frost_chain.comp.spv
# Backdrop samples for the shell (`backdrop_sample.rs`).
glslc -O --target-env=vulkan1.3 backdrop_sample.comp -o backdrop_sample.comp.spv
# Vulkan 1.2 bindless sampled-image variants (multi-texture instanced batches).
glslc -O --target-env=vulkan1.2 -DBATCH -DBINDLESS slice_simple.vert -o slice_simple_batch_bindless.vert.spv
glslc -O --target-env=vulkan1.2 -DBATCH -DBINDLESS slice_simple.frag -o slice_simple_batch_bindless.frag.spv
glslc -O --target-env=vulkan1.2 -DBINDLESS direct_tex.frag -o direct_tex_bindless.frag.spv
glslc -O --target-env=vulkan1.2 -DBINDLESS direct_tex_image.vert -o direct_tex_image_bindless.vert.spv
glslc -O --target-env=vulkan1.2 -DBINDLESS direct_tex_glyph.vert -o direct_tex_glyph_bindless.vert.spv
glslc -O --target-env=vulkan1.2 -DBINDLESS direct_tex_glyph.frag -o direct_tex_glyph_bindless.frag.spv
glslc -O --target-env=vulkan1.2 -DBINDLESS direct_tex_blur.vert -o direct_tex_blur_bindless.vert.spv
glslc -O --target-env=vulkan1.2 -DBINDLESS direct_tex_blur.frag -o direct_tex_blur_bindless.frag.spv
glslc -O --target-env=vulkan1.2 -DWITH_CLIPS -DBINDLESS direct_tex_blur.frag -o direct_tex_blur_clipped_bindless.frag.spv
# The two layers of an output rotation (`rotation_pass.rs`).
glslc -O --target-env=vulkan1.3 rotation_layers.vert -o rotation_layers.vert.spv
glslc -O --target-env=vulkan1.3 rotation_layers.frag -o rotation_layers.frag.spv
