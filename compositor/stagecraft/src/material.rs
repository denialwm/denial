//! Backdrop materials on the composer's queue: each material's frost is the
//! target as drawn so far, box-downsampled directly into the final level in
//! one shader pass and blurred with two separable Gaussian passes of the
//! engine's strength. Recorded inline into the frame's command buffer,
//! between its draws, so a frame stays one submit.
//!
//! A frost is reused while the engine reports the scene below the material
//! unchanged (its backdrop token) and the plan is the same; only the glass
//! draw is recorded then. Its images are kept while their sizes fit the
//! plan: a frost that grows or shrinks frame to frame (a window scaled by an
//! animation) is made again in the same images, with room to grow, and
//! takes new ones only once it outgrows them or uses less than half.

use std::sync::Arc;

use ash::vk;

use super::device::{
    BlurPass, DownsamplePass, FROST_FORMAT, Gpu, GpuInner, Image, Program, level_range,
};
use super::record::FrostPlan;

type Result<T> = std::result::Result<T, String>;

/// Images one material's frost lives in. A plan's texels sit at their top
/// left; the rest is room the frost may grow into.
pub(super) struct Frost {
    /// The downsampled and finished frost at the plan's final level.
    pub(super) tile: Arc<Image>,
    /// The horizontal pass's result, the vertical pass's input.
    pub(super) scratch: Arc<Image>,
    /// Texels the images hold.
    storage: (u32, u32),
}

impl Frost {
    /// Images exactly `plan`'s final level size.
    #[cfg(test)]
    pub(super) fn new(gpu: &Gpu, plan: FrostPlan) -> Result<Self> {
        Self::holding(gpu, plan.level_size(plan.levels() - 1))
    }

    /// Images with room for `plan` to grow by a quarter on each axis.
    pub(super) fn with_room(gpu: &Gpu, plan: FrostPlan) -> Result<Self> {
        Self::holding(gpu, room(plan.level_size(plan.levels() - 1)))
    }

    fn holding(gpu: &Gpu, storage: (u32, u32)) -> Result<Self> {
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT;
        let tile = gpu.private_image("frost", storage, 1, usage)?;
        let scratch = gpu.private_image("frost scratch", storage, 1, usage)?;
        Ok(Self {
            tile: Arc::new(tile),
            scratch: Arc::new(scratch),
            storage,
        })
    }

    /// Whether `plan` can be made in these images: its final level fits, and
    /// they either stay within a 512x512 (~1 MiB) floor or hold no more than
    /// twice the room `with_room` would give it.
    pub(super) fn fits(&self, plan: &FrostPlan) -> bool {
        let (width, height) = plan.level_size(plan.levels() - 1);
        let (room_width, room_height) = room((width, height));
        let area = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
        width <= self.storage.0
            && height <= self.storage.1
            && area(self.storage) <= (512 * 512).max(2 * area((room_width, room_height)))
    }

    /// Texels the images hold: what the glass and blur passes map texture
    /// coordinates over.
    pub(super) fn last_storage(&self) -> (u32, u32) {
        self.storage
    }
}

/// Texels for a plan of `size` to grow into: a quarter more on each axis, in
/// steps of 16.
fn room((width, height): (u32, u32)) -> (u32, u32) {
    let grown = |value: u32| (value + value / 4).next_multiple_of(16);
    (grown(width), grown(height))
}

fn barrier(
    image: vk::Image,
    range: vk::ImageSubresourceRange,
    (old_layout, src_stage, src_access): (
        vk::ImageLayout,
        vk::PipelineStageFlags2,
        vk::AccessFlags2,
    ),
    (new_layout, dst_stage, dst_access): (
        vk::ImageLayout,
        vk::PipelineStageFlags2,
        vk::AccessFlags2,
    ),
) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .old_layout(old_layout)
        .new_layout(new_layout)
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range)
}

type Access = (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2);

const ATTACHMENT: Access = (
    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
    vk::AccessFlags2::from_raw(
        vk::AccessFlags2::COLOR_ATTACHMENT_READ.as_raw()
            | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE.as_raw(),
    ),
);
const SAMPLED: Access = (
    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    vk::PipelineStageFlags2::FRAGMENT_SHADER,
    vk::AccessFlags2::SHADER_SAMPLED_READ,
);
/// Contents discarded. Frost images are only touched by fragment sampling
/// and color attachment output, so ordering against those stages suffices.
const DISCARDED: Access = (
    vk::ImageLayout::UNDEFINED,
    vk::PipelineStageFlags2::from_raw(
        vk::PipelineStageFlags2::FRAGMENT_SHADER.as_raw()
            | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT.as_raw(),
    ),
    vk::AccessFlags2::NONE,
);

fn blur_constants_for(
    limits: [f32; 4],
    step: [f32; 2],
    scale: [f32; 2],
    origin: [f32; 2],
    sigma: f32,
    radius: f32,
) -> BlurPass {
    let sigma = sigma.max(0.0001);
    let radius = radius.clamp(0.0, 64.0);
    let mut pairs = [[0.0f32; 2]; 9];
    let mut pair_count = 0u32;
    let mut center_weight = 1.0f32;
    if radius <= 18.0 {
        let falloff = -0.5 / (sigma * sigma);
        let mut total = 1.0f32;
        let mut i = 1.0f32;
        while i <= radius {
            let near = (i * i * falloff).exp();
            let far = if i + 1.0 <= radius {
                ((i + 1.0) * (i + 1.0) * falloff).exp()
            } else {
                0.0
            };
            let weight = near + far;
            pairs[pair_count as usize] = [i + far / weight, weight];
            total += 2.0 * weight;
            pair_count += 1;
            i += 2.0;
        }
        let inv_total = 1.0 / total;
        center_weight = inv_total;
        for pair in &mut pairs[..pair_count as usize] {
            pair[1] *= inv_total;
        }
    }
    BlurPass {
        limits,
        step,
        scale,
        origin,
        sigma,
        radius,
        center_weight,
        pair_count,
        pairs,
    }
}

fn blur_constants(
    (width, height): (u32, u32),
    (storage_width, storage_height): (u32, u32),
    step: [f32; 2],
    sigma: f32,
    radius: f32,
) -> BlurPass {
    let (sw, sh) = (storage_width as f32, storage_height as f32);
    blur_constants_for(
        [
            0.5 / sw,
            0.5 / sh,
            (width as f32 - 0.5) / sw,
            (height as f32 - 0.5) / sh,
        ],
        step,
        [width as f32 / sw, height as f32 / sh],
        [0.0, 0.0],
        sigma,
        radius,
    )
}

/// Horizontal Gaussian blur directly from the bottom-up target into
/// `frost.scratch` when the frost is full-resolution (`sx == 1 && sy == 1`),
/// skipping the full-res downsample copy pass and its barrier.
fn direct_horizontal_blur_constants(target_size: (u32, u32), plan: &FrostPlan) -> BlurPass {
    let last = plan.levels() - 1;
    let (width, height) = plan.level_size(last);
    let [left, top, ..] = plan.covered();
    let (tw, th) = (target_size.0 as f32, target_size.1 as f32);
    let w = width as f32;
    let h = height as f32;
    let limits = [
        (left + 0.5) / tw,
        (th - (top + h) + 0.5) / th,
        (left + w - 0.5) / tw,
        (th - top - 0.5) / th,
    ];
    blur_constants_for(
        limits,
        [1.0 / tw, 0.0],
        [w / tw, -h / th],
        [left / tw, (th - top) / th],
        plan.sigma[0],
        plan.radius[0],
    )
}

fn is_full_res(plan: &FrostPlan) -> bool {
    let last = plan.levels() - 1;
    let (width, height) = plan.level_size(last);
    let [left, top, right, bottom] = plan.covered();
    let covered_w = (right - left).round().max(1.0) as u32;
    let covered_h = (bottom - top).round().max(1.0) as u32;
    (covered_w / width.max(1)).max(1) == 1 && (covered_h / height.max(1)).max(1) == 1
}

fn downsample_constants(target_size: (u32, u32), plan: &FrostPlan) -> (DownsamplePass, bool) {
    let last = plan.levels() - 1;
    let (width, height) = plan.level_size(last);
    let [left, top, right, bottom] = plan.covered();
    let covered_w = (right - left).round().max(1.0) as u32;
    let covered_h = (bottom - top).round().max(1.0) as u32;
    let sx = (covered_w / width.max(1)).max(1);
    let sy = (covered_h / height.max(1)).max(1);
    let nx = (sx / 2).max(1);
    let ny = (sy / 2).max(1);
    let off_x = if sx == 1 { 0.5 } else { 1.0 };
    let off_y = if sy == 1 { 0.5 } else { 1.0 };
    let (tw, th) = (target_size.0 as f32, target_size.1 as f32);
    let pass = DownsamplePass {
        origin: [(left + off_x) / tw, (th - (top + off_y)) / th],
        pixel_step: [sx as f32 / tw, -(sy as f32) / th],
        tap_step: [2.0 / tw, -2.0 / th],
        inv_count: 1.0 / (nx * ny) as f32,
        _pad: 0,
        taps: [nx, ny],
    };
    (pass, sx == 1 && sy == 1)
}

/// Records one or more independent frosts from `target`, which is outside a
/// render pass in `COLOR_ATTACHMENT_OPTIMAL` and is left that way. Each
/// frost's `tile` ends in `SHADER_READ_ONLY_OPTIMAL`.
///
/// # Safety
/// `command` is recording, outside rendering; every handle is live until the
/// submission completes.
pub(super) unsafe fn record_batch(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    target: &Image,
    batch: &[(&Frost, &FrostPlan)],
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let d = &gpu.device;
    let downsample = gpu.pipeline(Program::Downsample, FROST_FORMAT)?;
    let whole = level_range(0, 1);
    let dependency = |barriers: &[vk::ImageMemoryBarrier2]| {
        if barriers.is_empty() {
            return;
        }
        // SAFETY: upheld by the caller.
        unsafe {
            d.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default().image_memory_barriers(barriers),
            )
        }
    };
    let draw_pass = |into: &Image,
                     from: &Image,
                     sampler: vk::Sampler,
                     (width, height): (u32, u32),
                     constants: &[u8]| {
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D { width, height },
        };
        let color = [vk::RenderingAttachmentInfo::default()
            .image_view(into.view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(from.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = vk::WriteDescriptorSet::default()
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&info);
        // SAFETY: upheld by the caller.
        unsafe {
            d.cmd_begin_rendering(
                command,
                &vk::RenderingInfo::default()
                    .render_area(area)
                    .layer_count(1)
                    .color_attachments(&color),
            );
            d.cmd_set_viewport(
                command,
                0,
                &[vk::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: width as f32,
                    height: height as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            d.cmd_set_scissor(command, 0, &[area]);
            gpu.push.cmd_push_descriptor_set(
                command,
                vk::PipelineBindPoint::GRAPHICS,
                gpu.layout,
                1,
                &[write],
            );
            d.cmd_push_constants(
                command,
                gpu.layout,
                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                0,
                constants,
            );
            d.cmd_draw(command, 3, 1, 0, 0);
            d.cmd_end_rendering(command);
        }
    };

    let needs_blur = |plan: &FrostPlan| plan.radius[0] > 0.0 || plan.radius[1] > 0.0;
    let direct_blur = |plan: &FrostPlan| needs_blur(plan) && is_full_res(plan);
    let any_downsample = batch.iter().any(|&(_, plan)| !direct_blur(plan));
    let any_direct_blur = batch.iter().any(|&(_, plan)| direct_blur(plan));
    let any_indirect_blur = batch
        .iter()
        .any(|&(_, plan)| needs_blur(plan) && !direct_blur(plan));
    let any_blur = any_direct_blur || any_indirect_blur;

    // Stage 1: transition target -> SAMPLED once; non-direct frost tiles ->
    // ATTACHMENT, and direct full-res blur frost scratches -> ATTACHMENT.
    let mut barriers = Vec::with_capacity(batch.len() * 2 + 1);
    barriers.push(barrier(target.image, whole, ATTACHMENT, SAMPLED));
    for &(frost, plan) in batch {
        if direct_blur(plan) {
            barriers.push(barrier(frost.scratch.image, whole, DISCARDED, ATTACHMENT));
        } else {
            barriers.push(barrier(frost.tile.image, whole, DISCARDED, ATTACHMENT));
        }
    }
    dependency(&barriers);

    if any_downsample {
        // Downsample directly from target into each frost's final-level tile.
        // SAFETY: upheld by the caller.
        unsafe {
            d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, downsample);
        }
        for &(frost, plan) in batch {
            if direct_blur(plan) {
                continue;
            }
            let size = plan.level_size(plan.levels() - 1);
            let (constants, nearest) = downsample_constants(target.size, plan);
            let sampler = gpu.samplers[usize::from(!nearest)];
            // SAFETY: DownsamplePass is repr(C) POD.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&raw const constants).cast::<u8>(),
                    std::mem::size_of::<DownsamplePass>(),
                )
            };
            draw_pass(&frost.tile, target, sampler, size, bytes);
        }
    }

    let blur = if any_blur {
        Some(gpu.pipeline(Program::Blur, FROST_FORMAT)?)
    } else {
        None
    };

    if any_direct_blur {
        // Full-res blurred frosts run horizontal Gaussian directly from the
        // bottom-up target into `scratch`, skipping the full-res copy pass.
        // SAFETY: upheld by the caller.
        unsafe {
            d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, blur.unwrap());
        }
        for &(frost, plan) in batch {
            if !direct_blur(plan) {
                continue;
            }
            let size = plan.level_size(plan.levels() - 1);
            let constants = direct_horizontal_blur_constants(target.size, plan);
            // SAFETY: BlurPass is repr(C) POD.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&raw const constants).cast::<u8>(),
                    std::mem::size_of::<BlurPass>(),
                )
            };
            draw_pass(&frost.scratch, target, gpu.samplers[1], size, bytes);
        }
    }

    if !any_blur {
        barriers.clear();
        barriers.push(barrier(target.image, whole, SAMPLED, ATTACHMENT));
        for &(frost, _) in batch {
            barriers.push(barrier(frost.tile.image, whole, ATTACHMENT, SAMPLED));
        }
        dependency(&barriers);
        return Ok(());
    }

    let blur = blur.unwrap();
    if any_indirect_blur {
        // Stage 2: return target -> ATTACHMENT, non-direct tiles -> SAMPLED,
        // and indirect blurred scratches -> ATTACHMENT.
        barriers.clear();
        barriers.push(barrier(target.image, whole, SAMPLED, ATTACHMENT));
        for &(frost, plan) in batch {
            if direct_blur(plan) {
                continue;
            }
            barriers.push(barrier(frost.tile.image, whole, ATTACHMENT, SAMPLED));
            if needs_blur(plan) {
                barriers.push(barrier(frost.scratch.image, whole, DISCARDED, ATTACHMENT));
            }
        }
        dependency(&barriers);

        if !any_direct_blur {
            // SAFETY: upheld by the caller.
            unsafe {
                d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, blur);
            }
        }

        // Stage 3: horizontal Gaussian blur (tile -> scratch) for indirect blurred frosts.
        for &(frost, plan) in batch {
            if !needs_blur(plan) || direct_blur(plan) {
                continue;
            }
            let size = plan.level_size(plan.levels() - 1);
            let storage = frost.last_storage();
            let constants = blur_constants(
                size,
                storage,
                [1.0 / storage.0 as f32, 0.0],
                plan.sigma[0],
                plan.radius[0],
            );
            // SAFETY: BlurPass is repr(C) POD.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&raw const constants).cast::<u8>(),
                    std::mem::size_of::<BlurPass>(),
                )
            };
            draw_pass(&frost.scratch, &frost.tile, gpu.samplers[1], size, bytes);
        }

        // Stage 4: all blurred scratches -> SAMPLED, tiles -> ATTACHMENT for vertical pass.
        barriers.clear();
        for &(frost, plan) in batch {
            if !needs_blur(plan) {
                continue;
            }
            barriers.push(barrier(frost.scratch.image, whole, ATTACHMENT, SAMPLED));
            let tile_from = if direct_blur(plan) {
                DISCARDED
            } else {
                SAMPLED
            };
            barriers.push(barrier(frost.tile.image, whole, tile_from, ATTACHMENT));
        }
        dependency(&barriers);
    } else {
        // Every blurred frost ran horizontal blur directly from target: return
        // target -> ATTACHMENT and prepare vertical passes in one barrier.
        barriers.clear();
        barriers.push(barrier(target.image, whole, SAMPLED, ATTACHMENT));
        for &(frost, plan) in batch {
            if direct_blur(plan) {
                barriers.push(barrier(frost.scratch.image, whole, ATTACHMENT, SAMPLED));
                barriers.push(barrier(frost.tile.image, whole, DISCARDED, ATTACHMENT));
            } else {
                barriers.push(barrier(frost.tile.image, whole, ATTACHMENT, SAMPLED));
            }
        }
        dependency(&barriers);
    }

    // Vertical Gaussian blur (scratch -> tile) for all blurred frosts.
    for &(frost, plan) in batch {
        if !needs_blur(plan) {
            continue;
        }
        let size = plan.level_size(plan.levels() - 1);
        let storage = frost.last_storage();
        let constants = blur_constants(
            size,
            storage,
            [0.0, 1.0 / storage.1 as f32],
            plan.sigma[1],
            plan.radius[1],
        );
        // SAFETY: BlurPass is repr(C) POD.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&raw const constants).cast::<u8>(),
                std::mem::size_of::<BlurPass>(),
            )
        };
        draw_pass(&frost.tile, &frost.scratch, gpu.samplers[1], size, bytes);
    }

    // Final stage: blurred tiles -> SAMPLED for glass draws.
    barriers.clear();
    for &(frost, plan) in batch {
        if !needs_blur(plan) {
            continue;
        }
        barriers.push(barrier(frost.tile.image, whole, ATTACHMENT, SAMPLED));
    }
    dependency(&barriers);
    Ok(())
}
