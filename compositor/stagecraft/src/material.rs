//! Backdrop materials on the composer's queue: each material's frost is the
//! target as drawn so far, box-downsampled and Gaussian-blurred by the
//! engine's strength. Frosts within the 8-texel compute radius run in a single
//! shared-memory compute dispatch (`frost_fused.comp`) with no intermediate
//! scratch image; wider radii fall back to the multi-pass graphics path.
//! Recorded inline into the frame's command buffer, between its draws, so a
//! frame stays one submit.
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
    BlurPass, DirectFrostSource, DownsamplePass, FROST_FORMAT, FrostChainPass, FrostDownsamplePass,
    FrostFusedPass, Gpu, GpuInner, Image, Program, Step, begin_color_pass, image_barrier,
    image_barriers, push_compute_constants, push_constants,
};
use super::record::{FrostPlan, Glass, GlassFlatPass};

type Result<T> = std::result::Result<T, String>;

#[cfg(test)]
thread_local! {
    static FORCE_GRAPHICS_FALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FORCE_NO_SUBGROUP_DOWNSAMPLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with the fused compute frost path disabled on this thread so GPU
/// tests can compare compute output against the multi-pass graphics fallback.
#[cfg(test)]
pub(super) fn with_graphics_frost_fallback<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_GRAPHICS_FALLBACK.with(|flag| flag.set(self.0));
        }
    }
    let prev = FORCE_GRAPHICS_FALLBACK.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

/// Runs `f` with the subgroup-cooperative compute downsampler disabled on this
/// thread so GPU tests can compare subgroup output against `frost_downsample.comp`.
#[cfg(test)]
pub(super) fn with_subgroup_downsample_disabled<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_NO_SUBGROUP_DOWNSAMPLE.with(|flag| flag.set(self.0));
        }
    }
    let prev = FORCE_NO_SUBGROUP_DOWNSAMPLE.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

/// Maximum discrete Gaussian radius handled by the LDS compute frost shaders
/// (`frost_fused.comp` and `frost_chain.comp`), using a 40x40 packed UNORM LDS
/// tile (~9.4 KiB shared memory).
pub(super) const MAX_COMPUTE_RADIUS: f32 = 12.0;

pub(super) fn needs_blur(plan: &FrostPlan) -> bool {
    plan.radius[0] > 0.0 || plan.radius[1] > 0.0
}

/// Whether `plan` runs in the shared-memory compute blur shader
/// (`frost_fused.comp`). Plans with large downsample boxes (`>= 4x4` taps, i.e.
/// `h3`/`h4`) stage a zero-apron compute downsample into `frost.scratch` first
/// to avoid 3x-4x redundant full-resolution apron fetches.
pub(super) fn uses_fused_compute(plan: &FrostPlan) -> bool {
    #[cfg(test)]
    if FORCE_GRAPHICS_FALLBACK.with(std::cell::Cell::get) {
        return false;
    }
    needs_blur(plan) && plan.radius[0] <= MAX_COMPUTE_RADIUS && plan.radius[1] <= MAX_COMPUTE_RADIUS
}

/// Whether `plan` stages `frost_downsample.comp` into L2-hot `frost.scratch`
/// before running `frost_fused.comp` with 1x1 taps.
pub(super) fn uses_staged_compute(plan: &FrostPlan) -> bool {
    if !uses_fused_compute(plan) {
        return false;
    }
    let (sx, sy) = downsample_steps(plan);
    (sx / 2).max(1) * (sy / 2).max(1) >= 16
}

/// Whether `plan` can be produced directly from a covering parent frost via
/// `frost_chain.comp`.
pub(super) fn uses_chain_compute(plan: &FrostPlan) -> bool {
    #[cfg(test)]
    if FORCE_GRAPHICS_FALLBACK.with(std::cell::Cell::get) {
        return false;
    }
    plan.radius[0] <= MAX_COMPUTE_RADIUS && plan.radius[1] <= MAX_COMPUTE_RADIUS
}

pub(super) fn needs_scratch(plan: &FrostPlan) -> bool {
    needs_blur(plan) && (!uses_fused_compute(plan) || uses_staged_compute(plan))
}

/// Images one material's frost lives in. A plan's texels sit at their top
/// left; the rest is room the frost may grow into.
pub(super) struct Frost {
    /// The downsampled and finished frost at the plan's final level.
    pub(super) tile: Arc<Image>,
    /// The horizontal pass's result, the vertical pass's input. Allocated
    /// lazily only for plans that take the multi-pass graphics blur fallback
    /// (`radius > 8`).
    pub(super) scratch: Option<Arc<Image>>,
    /// Texels the images hold.
    storage: (u32, u32),
}

impl Frost {
    /// Images exactly `plan`'s final level size.
    #[cfg(test)]
    pub(super) fn new(gpu: &Gpu, plan: FrostPlan) -> Result<Self> {
        Self::holding(gpu, plan.level_size(plan.levels() - 1), needs_scratch(&plan))
    }

    /// Images with room for `plan` to grow by a quarter on each axis.
    pub(super) fn with_room(gpu: &Gpu, plan: FrostPlan) -> Result<Self> {
        Self::holding(
            gpu,
            room(plan.level_size(plan.levels() - 1)),
            needs_scratch(&plan),
        )
    }

    fn holding(gpu: &Gpu, storage: (u32, u32), with_scratch: bool) -> Result<Self> {
        let tile_usage = vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::STORAGE;
        let tile = gpu.private_image("frost", storage, 1, tile_usage)?;
        let scratch = if with_scratch {
            let scratch_usage = vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::STORAGE;
            Some(Arc::new(gpu.private_image(
                "frost scratch",
                storage,
                1,
                scratch_usage,
            )?))
        } else {
            None
        };
        Ok(Self {
            tile: Arc::new(tile),
            scratch,
            storage,
        })
    }

    /// Whether `plan` can be made in these images: its final level fits, its
    /// scratch requirement is satisfied, and they either stay within a
    /// 512x512 (~1 MiB) floor or hold no more than twice the room `with_room`
    /// would give it.
    pub(super) fn fits(&self, plan: &FrostPlan) -> bool {
        if needs_scratch(plan) && self.scratch.is_none() {
            return false;
        }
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
    (old_layout, src_stage, src_access): Access,
    (new_layout, dst_stage, dst_access): Access,
) -> vk::ImageMemoryBarrier2<'static> {
    image_barrier(image, old_layout, new_layout)
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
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
const SAMPLED_COMPUTE: Access = (
    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    vk::PipelineStageFlags2::COMPUTE_SHADER,
    vk::AccessFlags2::SHADER_SAMPLED_READ,
);
const SAMPLED_BOTH: Access = (
    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    vk::PipelineStageFlags2::from_raw(
        vk::PipelineStageFlags2::COMPUTE_SHADER.as_raw()
            | vk::PipelineStageFlags2::FRAGMENT_SHADER.as_raw(),
    ),
    vk::AccessFlags2::SHADER_SAMPLED_READ,
);
const STORAGE_COMPUTE: Access = (
    vk::ImageLayout::GENERAL,
    vk::PipelineStageFlags2::COMPUTE_SHADER,
    vk::AccessFlags2::SHADER_STORAGE_WRITE,
);
/// Contents discarded. Frost images are only touched by fragment sampling,
/// compute storage writes, and color attachment output.
const DISCARDED: Access = (
    vk::ImageLayout::UNDEFINED,
    vk::PipelineStageFlags2::from_raw(
        vk::PipelineStageFlags2::FRAGMENT_SHADER.as_raw()
            | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT.as_raw()
            | vk::PipelineStageFlags2::COMPUTE_SHADER.as_raw(),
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

pub(super) fn downsample_steps(plan: &FrostPlan) -> (u32, u32) {
    let (width, height) = plan.level_size(plan.levels() - 1);
    let [left, top, right, bottom] = plan.covered();
    let covered_w = (right - left).round().max(1.0) as u32;
    let covered_h = (bottom - top).round().max(1.0) as u32;
    (
        (covered_w / width.max(1)).max(1),
        (covered_h / height.max(1)).max(1),
    )
}

fn is_full_res(plan: &FrostPlan) -> bool {
    downsample_steps(plan) == (1, 1)
}

fn downsample_constants(target_size: (u32, u32), plan: &FrostPlan) -> (DownsamplePass, bool) {
    let [left, top, ..] = plan.covered();
    let (sx, sy) = downsample_steps(plan);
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

const FROST_FLAG_CLAMP: u32 = 1;
const FROST_FLAG_STRIP: u32 = 2;
const FROST_FLAG_FORCE_OPAQUE: u32 = 4;
const FROST_FLAG_SWAP_AXES: u32 = 8;

/// Whether a staged compute downsample with `taps` and `flags` can use the
/// zero-LDS, zero-barrier subgroup-cooperative shader (`frost_downsample_subgroup.comp`).
pub(super) fn uses_subgroup_downsample(gpu: &GpuInner, taps: [u32; 2], flags: u32) -> bool {
    #[cfg(test)]
    if FORCE_NO_SUBGROUP_DOWNSAMPLE.with(std::cell::Cell::get) {
        return false;
    }
    gpu.subgroup_quad
        && (flags & FROST_FLAG_STRIP) == 0
        && taps[0] >= 4
        && taps[1] >= 4
        && taps[0].is_multiple_of(2)
        && taps[1].is_multiple_of(2)
}

fn downsample_pipeline_for(
    gpu: &GpuInner,
    taps: [u32; 2],
    flags: u32,
) -> Result<vk::Pipeline> {
    if uses_subgroup_downsample(gpu, taps, flags) {
        gpu.frost_downsample_subgroup_pipeline(flags)
    } else {
        gpu.frost_downsample_pipeline(flags)
    }
}

fn downsample_compute_constants(target_size: (u32, u32), plan: &FrostPlan) -> FrostDownsamplePass {
    let (width, height) = plan.level_size(plan.levels() - 1);
    let [left, top, ..] = plan.covered();
    let (sx, sy) = downsample_steps(plan);
    let nx = (sx / 2).max(1);
    let ny = (sy / 2).max(1);
    let off_x = if sx == 1 { 0.5 } else { 1.0 };
    let off_y = if sy == 1 { 0.5 } else { 1.0 };
    let (tw, th) = (target_size.0 as f32, target_size.1 as f32);
    FrostDownsamplePass {
        origin: [(left + off_x) / tw, (th - (top + off_y)) / th],
        pixel_step: [sx as f32 / tw, -(sy as f32) / th],
        tap_step: [2.0 / tw, -2.0 / th],
        out_size: [width, height],
        taps: [nx, ny],
        inv_count: 1.0 / (nx * ny) as f32,
        flags: 0,
        uv_limits: [0.0; 4],
        strip: [0.0; 4],
        strip_texel: [0.0; 2],
        _pad2: [0; 2],
    }
}

fn direct_source_downsample_constants(
    src: &DirectFrostSource,
    plan: &FrostPlan,
) -> FrostDownsamplePass {
    let (width, height) = plan.level_size(plan.levels() - 1);
    let [left, top, ..] = plan.covered();
    let (sx, sy) = downsample_steps(plan);
    let nx = (sx / 2).max(1);
    let ny = (sy / 2).max(1);
    let off_x = if sx == 1 { 0.5 } else { 1.0 };
    let off_y = if sy == 1 { 0.5 } else { 1.0 };
    let (strip, strip_texel, strip_flag) = match src.strip {
        Some((s, t)) => (s, t, FROST_FLAG_STRIP),
        None => ([0.0; 4], [0.0; 2], 0),
    };
    let flags = FROST_FLAG_CLAMP
        | strip_flag
        | if src.force_opaque {
            FROST_FLAG_FORCE_OPAQUE
        } else {
            0
        }
        | if src.swap_axes {
            FROST_FLAG_SWAP_AXES
        } else {
            0
        };
    let (origin, pixel_step, taps) = if src.swap_axes {
        (
            [
                src.origin[0] + (top + off_y) * src.scale[0],
                src.origin[1] + (left + off_x) * src.scale[1],
            ],
            [sy as f32 * src.scale[0], sx as f32 * src.scale[1]],
            [ny, nx],
        )
    } else {
        (
            [
                src.origin[0] + (left + off_x) * src.scale[0],
                src.origin[1] + (top + off_y) * src.scale[1],
            ],
            [sx as f32 * src.scale[0], sy as f32 * src.scale[1]],
            [nx, ny],
        )
    };
    FrostDownsamplePass {
        origin,
        pixel_step,
        tap_step: [2.0 * src.scale[0], 2.0 * src.scale[1]],
        out_size: [width, height],
        taps,
        inv_count: 1.0 / (nx * ny) as f32,
        flags,
        uv_limits: src.uv_limits,
        strip,
        strip_texel,
        _pad2: [0; 2],
    }
}

fn fused_compute_constants(target_size: (u32, u32), plan: &FrostPlan) -> FrostFusedPass {
    let (width, height) = plan.level_size(plan.levels() - 1);
    let [left, top, ..] = plan.covered();
    let (sx, sy) = downsample_steps(plan);
    let nx = (sx / 2).max(1);
    let ny = (sy / 2).max(1);
    let off_x = if sx == 1 { 0.5 } else { 1.0 };
    let off_y = if sy == 1 { 0.5 } else { 1.0 };
    let (tw, th) = (target_size.0 as f32, target_size.1 as f32);
    FrostFusedPass {
        origin: [(left + off_x) / tw, (th - (top + off_y)) / th],
        pixel_step: [sx as f32 / tw, -(sy as f32) / th],
        tap_step: [2.0 / tw, -2.0 / th],
        out_size: [width, height],
        taps: [nx, ny],
        inv_count: 1.0 / (nx * ny) as f32,
        sigma_x: plan.sigma[0].max(0.0001),
        sigma_y: plan.sigma[1].max(0.0001),
        rx: plan.radius[0].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32,
        ry: plan.radius[1].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32,
        flags: 0,
        uv_limits: [0.0; 4],
        strip: [0.0; 4],
        strip_texel: [0.0; 2],
        _pad2: [0; 2],
    }
}

fn direct_source_fused_constants(src: &DirectFrostSource, plan: &FrostPlan) -> FrostFusedPass {
    let ds = direct_source_downsample_constants(src, plan);
    FrostFusedPass {
        origin: ds.origin,
        pixel_step: ds.pixel_step,
        tap_step: ds.tap_step,
        out_size: ds.out_size,
        taps: ds.taps,
        inv_count: ds.inv_count,
        sigma_x: plan.sigma[0].max(0.0001),
        sigma_y: plan.sigma[1].max(0.0001),
        rx: plan.radius[0].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32,
        ry: plan.radius[1].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32,
        flags: ds.flags,
        uv_limits: ds.uv_limits,
        strip: ds.strip,
        strip_texel: ds.strip_texel,
        _pad2: [0; 2],
    }
}

/// Push constants for `frost_fused.comp` reading 1x1 texels from top-down
/// `frost.scratch` after `frost_downsample.comp`.
fn staged_blur_compute_constants(storage: (u32, u32), plan: &FrostPlan) -> FrostFusedPass {
    let (width, height) = plan.level_size(plan.levels() - 1);
    let (sw, sh) = (storage.0 as f32, storage.1 as f32);
    FrostFusedPass {
        origin: [0.5 / sw, 0.5 / sh],
        pixel_step: [1.0 / sw, 1.0 / sh],
        tap_step: [0.0, 0.0],
        out_size: [width, height],
        taps: [1, 1],
        inv_count: 1.0,
        sigma_x: plan.sigma[0].max(0.0001),
        sigma_y: plan.sigma[1].max(0.0001),
        rx: plan.radius[0].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32,
        ry: plan.radius[1].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32,
        flags: 0,
        uv_limits: [0.0; 4],
        strip: [0.0; 4],
        strip_texel: [0.0; 2],
        _pad2: [0; 2],
    }
}

/// Push constants for `frost_chain.comp` deriving `child_plan` directly from a
/// covering opaque-flat parent material (`parent_glass` / `parent_flat`) plus
/// optional premultiplied uniform `extra_overlay` above it.
pub(super) fn chain_compute_constants(
    parent_glass: &Glass,
    parent_flat: &GlassFlatPass,
    extra_overlay: [f32; 4],
    child_plan: &FrostPlan,
) -> FrostChainPass {
    let (width, height) = child_plan.level_size(child_plan.levels() - 1);
    let [c_left, c_top, ..] = child_plan.covered();
    let (c_sx, c_sy) = downsample_steps(child_plan);
    let p_frost = parent_glass.frost_map();
    let origin = [
        (c_left + 0.5 * c_sx as f32 - p_frost[0]) * p_frost[2],
        (c_top + 0.5 * c_sy as f32 - p_frost[1]) * p_frost[3],
    ];
    let pixel_step = [c_sx as f32 * p_frost[2], c_sy as f32 * p_frost[3]];
    let mut overlay = [
        parent_flat.overlay[0] * parent_flat.op,
        parent_flat.overlay[1] * parent_flat.op,
        parent_flat.overlay[2] * parent_flat.op,
        parent_flat.overlay[3] * parent_flat.op,
    ];
    let mut mat_scale = parent_flat.mat_op * (1.0 - parent_flat.overlay[3]) * parent_flat.op;
    if extra_overlay[3] > 0.0 {
        let keep = 1.0 - extra_overlay[3];
        overlay = [
            extra_overlay[0] + overlay[0] * keep,
            extra_overlay[1] + overlay[1] * keep,
            extra_overlay[2] + overlay[2] * keep,
            extra_overlay[3] + overlay[3] * keep,
        ];
        mat_scale *= keep;
    }
    let rx = child_plan.radius[0].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32;
    let ry = child_plan.radius[1].clamp(0.0, MAX_COMPUTE_RADIUS).floor() as u32;
    let rx_ry_flags = rx | (ry << 8) | (u32::from(parent_flat.apply_color != 0) << 16);
    FrostChainPass {
        parent_limits: parent_flat.frost_limits,
        color_r: parent_flat.color_r,
        color_g: parent_flat.color_g,
        color_b: parent_flat.color_b,
        overlay,
        origin,
        pixel_step,
        out_size: [width, height],
        sigma_x: child_plan.sigma[0].max(0.0001),
        sigma_y: child_plan.sigma[1].max(0.0001),
        rx_ry_flags,
        mat_scale,
    }
}

/// Dispatches a compute shader sharing `gpu.frost_compute_layout` from `src`
/// (in `src_layout`) into `dst` (`GENERAL`).
///
/// # Safety
/// `command` is recording outside rendering, the matching compute pipeline is
/// bound, and both image views are live in their expected layouts.
unsafe fn dispatch_frost_compute<T: Copy>(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    src: &Image,
    src_layout: vk::ImageLayout,
    dst: &Image,
    constants: &T,
    groups: (u32, u32),
) {
    let d = &gpu.device;
    let src_info = [vk::DescriptorImageInfo::default()
        .sampler(gpu.samplers[1])
        .image_view(src.view)
        .image_layout(src_layout)];
    let dst_info = [vk::DescriptorImageInfo::default()
        .image_view(dst.view)
        .image_layout(vk::ImageLayout::GENERAL)];
    let writes = [
        vk::WriteDescriptorSet::default()
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&src_info),
        vk::WriteDescriptorSet::default()
            .dst_binding(1)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .image_info(&dst_info),
    ];
    // SAFETY: upheld by caller.
    unsafe {
        gpu.push.cmd_push_descriptor_set(
            command,
            vk::PipelineBindPoint::COMPUTE,
            gpu.frost_compute_layout,
            0,
            &writes,
        );
        push_compute_constants(d, command, gpu.frost_compute_layout, constants);
        d.cmd_dispatch(command, groups.0, groups.1, 1);
    }
}

/// Dispatches `frost_fused.comp` for one frost directly from `target` into
/// `frost.tile` in `GENERAL` layout.
///
/// # Safety
/// `command` is recording outside rendering, `frost_compute_pipeline` is bound,
/// `target` is in `SHADER_READ_ONLY_OPTIMAL`, and `frost.tile` is in `GENERAL`.
unsafe fn dispatch_fused_compute(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    target: &Image,
    frost: &Frost,
    plan: &FrostPlan,
) {
    let constants = fused_compute_constants(target.size, plan);
    let [width, height] = constants.out_size;
    // SAFETY: upheld by caller.
    unsafe {
        dispatch_frost_compute(
            gpu,
            command,
            target,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &frost.tile,
            &constants,
            (width.div_ceil(16), height.div_ceil(16)),
        );
    }
}

/// Dispatches `frost_fused.comp` with 1x1 taps from L2-hot `frost.scratch`
/// into `frost.tile` in `GENERAL` layout.
///
/// # Safety
/// `command` is recording outside rendering, `frost_compute_pipeline` is bound,
/// `frost.scratch` is in `SHADER_READ_ONLY_OPTIMAL`, and `frost.tile` is in
/// `GENERAL`.
unsafe fn dispatch_staged_blur_compute(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    scratch: &Image,
    frost: &Frost,
    plan: &FrostPlan,
) {
    let constants = staged_blur_compute_constants(frost.last_storage(), plan);
    let [width, height] = constants.out_size;
    // SAFETY: upheld by caller.
    unsafe {
        dispatch_frost_compute(
            gpu,
            command,
            scratch,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &frost.tile,
            &constants,
            (width.div_ceil(16), height.div_ceil(16)),
        );
    }
}

/// Draws one fullscreen-triangle pass (`Downsample` or `Blur`) from `from`
/// into `into` with push constants `constants`.
///
/// # Safety
/// `command` is recording outside rendering, the matching pipeline is bound,
/// and both images are live in their expected layouts.
unsafe fn draw_pass<T: Copy>(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    into: &Image,
    from: &Image,
    sampler: vk::Sampler,
    size: (u32, u32),
    constants: &T,
) {
    let d = &gpu.device;
    let area = vk::Rect2D {
        offset: vk::Offset2D { x: 0, y: 0 },
        extent: vk::Extent2D {
            width: size.0,
            height: size.1,
        },
    };
    let info = [vk::DescriptorImageInfo::default()
        .sampler(sampler)
        .image_view(from.view)
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
    let write = vk::WriteDescriptorSet::default()
        .dst_binding(0)
        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
        .image_info(&info);
    // SAFETY: upheld by caller.
    unsafe {
        begin_color_pass(
            d,
            command,
            into.view,
            size,
            area,
            vk::AttachmentLoadOp::DONT_CARE,
            [0.0; 4],
        );
        gpu.push.cmd_push_descriptor_set(
            command,
            vk::PipelineBindPoint::GRAPHICS,
            gpu.layout,
            1,
            &[write],
        );
        push_constants(d, command, gpu.layout, constants);
        d.cmd_draw(command, 3, 1, 0, 0);
        d.cmd_end_rendering(command);
    }
}

/// Records one or more independent frosts from `target`, which is outside a
/// render pass in `COLOR_ATTACHMENT_OPTIMAL`. When `restore_target_attachment`
/// is true, `target` is transitioned back to `COLOR_ATTACHMENT_OPTIMAL`; when
/// false (the final frost batch of a backdrop-only pass), `target` stays in
/// `SHADER_READ_ONLY_OPTIMAL`. Each frost's `tile` ends in
/// `SHADER_READ_ONLY_OPTIMAL`.
///
/// # Safety
/// `command` is recording, outside rendering; every handle is live until the
/// submission completes.
pub(super) unsafe fn record_batch(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    target: &Image,
    steps: &[Step],
    batch: &[usize],
    restore_target_attachment: bool,
    barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let d = &gpu.device;
    let item = |index: usize| -> (&Frost, &FrostPlan) {
        match &steps[index] {
            Step::Material(material) => (
                material.frost.as_deref().expect("checked by caller"),
                &material.plan,
            ),
            _ => unreachable!("non-material step in frost batch"),
        }
    };

    let is_compute = |plan: &FrostPlan| uses_fused_compute(plan);
    let is_staged = |plan: &FrostPlan| uses_staged_compute(plan);
    let is_direct_compute = |plan: &FrostPlan| is_compute(plan) && !is_staged(plan);
    let direct_blur = |plan: &FrostPlan| !is_compute(plan) && needs_blur(plan) && is_full_res(plan);
    let any_staged = batch.iter().any(|&index| is_staged(item(index).1));
    let any_direct_compute = batch.iter().any(|&index| is_direct_compute(item(index).1));
    let any_compute = any_staged || any_direct_compute;
    let any_downsample = batch.iter().any(|&index| {
        let plan = item(index).1;
        !is_compute(plan) && !direct_blur(plan)
    });
    let any_direct_blur = batch.iter().any(|&index| direct_blur(item(index).1));
    let any_indirect_blur = batch.iter().any(|&index| {
        let plan = item(index).1;
        !is_compute(plan) && needs_blur(plan) && !direct_blur(plan)
    });
    let any_blur = any_direct_blur || any_indirect_blur;
    let any_graphics_read = any_downsample || any_direct_blur;
    let target_sampled = match (any_compute, any_graphics_read) {
        (true, true) => SAMPLED_BOTH,
        (true, false) => SAMPLED_COMPUTE,
        (false, _) => SAMPLED,
    };

    // Stage 1: transition target -> SAMPLED once; direct compute tiles ->
    // GENERAL, staged compute scratches -> GENERAL, non-direct graphics tiles
    // -> ATTACHMENT, and direct full-res fallback scratches -> ATTACHMENT.
    barriers.clear();
    barriers.reserve(batch.len() * 2 + 1);
    barriers.push(barrier(target.image, ATTACHMENT, target_sampled));
    for &index in batch {
        let (frost, plan) = item(index);
        if is_staged(plan) {
            let scratch = frost
                .scratch
                .as_ref()
                .expect("staged compute frost has scratch");
            barriers.push(barrier(scratch.image, DISCARDED, STORAGE_COMPUTE));
        } else if is_direct_compute(plan) {
            barriers.push(barrier(frost.tile.image, DISCARDED, STORAGE_COMPUTE));
        } else if direct_blur(plan) {
            let scratch = frost
                .scratch
                .as_ref()
                .expect("fallback blur frost has scratch");
            barriers.push(barrier(scratch.image, DISCARDED, ATTACHMENT));
        } else {
            barriers.push(barrier(frost.tile.image, DISCARDED, ATTACHMENT));
        }
    }
    // SAFETY: upheld by caller.
    unsafe { image_barriers(d, command, barriers.as_slice()) };

    if any_staged {
        let mut bound = vk::Pipeline::null();
        for &index in batch {
            let (frost, plan) = item(index);
            if !is_staged(plan) {
                continue;
            }
            let scratch = frost
                .scratch
                .as_deref()
                .expect("staged compute frost has scratch");
            let constants = downsample_compute_constants(target.size, plan);
            let pipeline = downsample_pipeline_for(gpu, constants.taps, constants.flags)?;
            let [width, height] = constants.out_size;
            // SAFETY: upheld by caller.
            unsafe {
                if pipeline != bound {
                    d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, pipeline);
                    bound = pipeline;
                }
                dispatch_frost_compute(
                    gpu,
                    command,
                    target,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    scratch,
                    &constants,
                    (width.div_ceil(8), height.div_ceil(8)),
                );
            }
        }
        barriers.clear();
        for &index in batch {
            let (frost, plan) = item(index);
            if !is_staged(plan) {
                continue;
            }
            let scratch = frost
                .scratch
                .as_ref()
                .expect("staged compute frost has scratch");
            barriers.push(barrier(scratch.image, STORAGE_COMPUTE, SAMPLED_COMPUTE));
            barriers.push(barrier(frost.tile.image, DISCARDED, STORAGE_COMPUTE));
        }
        // SAFETY: upheld by caller.
        unsafe { image_barriers(d, command, barriers.as_slice()) };
    }

    if any_compute {
        let compute = gpu.frost_compute_pipeline(0)?;
        // SAFETY: upheld by caller.
        unsafe {
            d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, compute);
            for &index in batch {
                let (frost, plan) = item(index);
                if is_staged(plan) {
                    let scratch = frost
                        .scratch
                        .as_deref()
                        .expect("staged compute frost has scratch");
                    dispatch_staged_blur_compute(gpu, command, scratch, frost, plan);
                } else if is_direct_compute(plan) {
                    dispatch_fused_compute(gpu, command, target, frost, plan);
                }
            }
        }
    }

    if any_downsample {
        let downsample = gpu.pipeline(Program::Downsample, FROST_FORMAT)?;
        // Downsample directly from target into each frost's final-level tile.
        // SAFETY: upheld by the caller.
        unsafe {
            d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, downsample);
            for &index in batch {
                let (frost, plan) = item(index);
                if is_compute(plan) || direct_blur(plan) {
                    continue;
                }
                let size = plan.level_size(plan.levels() - 1);
                let (constants, nearest) = downsample_constants(target.size, plan);
                let sampler = gpu.samplers[usize::from(!nearest)];
                draw_pass(gpu, command, &frost.tile, target, sampler, size, &constants);
            }
        }
    }

    let blur = if any_blur {
        Some(gpu.pipeline(Program::Blur, FROST_FORMAT)?)
    } else {
        None
    };

    if any_direct_blur {
        // Full-res fallback blurred frosts run horizontal Gaussian directly
        // from the bottom-up target into `scratch`, skipping the copy pass.
        // SAFETY: upheld by the caller.
        unsafe {
            d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, blur.unwrap());
            for &index in batch {
                let (frost, plan) = item(index);
                if !direct_blur(plan) {
                    continue;
                }
                let scratch = frost
                    .scratch
                    .as_deref()
                    .expect("fallback blur frost has scratch");
                let size = plan.level_size(plan.levels() - 1);
                let constants = direct_horizontal_blur_constants(target.size, plan);
                draw_pass(
                    gpu,
                    command,
                    scratch,
                    target,
                    gpu.samplers[1],
                    size,
                    &constants,
                );
            }
        }
    }

    if !any_blur {
        barriers.clear();
        if restore_target_attachment {
            barriers.push(barrier(target.image, target_sampled, ATTACHMENT));
        }
        for &index in batch {
            let (frost, plan) = item(index);
            let from = if is_compute(plan) {
                STORAGE_COMPUTE
            } else {
                ATTACHMENT
            };
            barriers.push(barrier(frost.tile.image, from, SAMPLED_BOTH));
        }
        // SAFETY: upheld by caller.
        unsafe { image_barriers(d, command, barriers.as_slice()) };
        return Ok(());
    }

    let blur = blur.unwrap();
    if any_indirect_blur {
        // Stage 2: return target -> ATTACHMENT (when restoring), compute and
        // graphics tiles -> SAMPLED, and indirect fallback blurred scratches ->
        // ATTACHMENT.
        barriers.clear();
        if restore_target_attachment {
            barriers.push(barrier(target.image, target_sampled, ATTACHMENT));
        }
        for &index in batch {
            let (frost, plan) = item(index);
            if is_compute(plan) {
                barriers.push(barrier(frost.tile.image, STORAGE_COMPUTE, SAMPLED_BOTH));
                continue;
            }
            if direct_blur(plan) {
                continue;
            }
            barriers.push(barrier(
                frost.tile.image,
                ATTACHMENT,
                if needs_blur(plan) {
                    SAMPLED
                } else {
                    SAMPLED_BOTH
                },
            ));
            if needs_blur(plan) {
                let scratch = frost
                    .scratch
                    .as_ref()
                    .expect("fallback blur frost has scratch");
                barriers.push(barrier(scratch.image, DISCARDED, ATTACHMENT));
            }
        }
        // SAFETY: upheld by the caller.
        unsafe {
            image_barriers(d, command, barriers.as_slice());
            if !any_direct_blur {
                d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, blur);
            }
            // Stage 3: horizontal Gaussian blur (tile -> scratch) for indirect fallback frosts.
            for &index in batch {
                let (frost, plan) = item(index);
                if is_compute(plan) || !needs_blur(plan) || direct_blur(plan) {
                    continue;
                }
                let scratch = frost
                    .scratch
                    .as_deref()
                    .expect("fallback blur frost has scratch");
                let size = plan.level_size(plan.levels() - 1);
                let storage = frost.last_storage();
                let constants = blur_constants(
                    size,
                    storage,
                    [1.0 / storage.0 as f32, 0.0],
                    plan.sigma[0],
                    plan.radius[0],
                );
                draw_pass(
                    gpu,
                    command,
                    scratch,
                    &frost.tile,
                    gpu.samplers[1],
                    size,
                    &constants,
                );
            }
        }

        // Stage 4: all fallback blurred scratches -> SAMPLED, tiles -> ATTACHMENT for vertical pass.
        barriers.clear();
        for &index in batch {
            let (frost, plan) = item(index);
            if is_compute(plan) || !needs_blur(plan) {
                continue;
            }
            let scratch = frost
                .scratch
                .as_ref()
                .expect("fallback blur frost has scratch");
            barriers.push(barrier(scratch.image, ATTACHMENT, SAMPLED));
            let tile_from = if direct_blur(plan) {
                DISCARDED
            } else {
                SAMPLED
            };
            barriers.push(barrier(frost.tile.image, tile_from, ATTACHMENT));
        }
        // SAFETY: upheld by caller.
        unsafe { image_barriers(d, command, barriers.as_slice()) };
    } else {
        // Every fallback blurred frost ran horizontal blur directly from target:
        // return target -> ATTACHMENT (when restoring) and prepare vertical
        // passes in one barrier.
        barriers.clear();
        if restore_target_attachment {
            barriers.push(barrier(target.image, target_sampled, ATTACHMENT));
        }
        for &index in batch {
            let (frost, plan) = item(index);
            if is_compute(plan) {
                barriers.push(barrier(frost.tile.image, STORAGE_COMPUTE, SAMPLED_BOTH));
            } else if direct_blur(plan) {
                let scratch = frost
                    .scratch
                    .as_ref()
                    .expect("fallback blur frost has scratch");
                barriers.push(barrier(scratch.image, ATTACHMENT, SAMPLED));
                barriers.push(barrier(frost.tile.image, DISCARDED, ATTACHMENT));
            } else {
                barriers.push(barrier(frost.tile.image, ATTACHMENT, SAMPLED_BOTH));
            }
        }
        // SAFETY: upheld by caller.
        unsafe { image_barriers(d, command, barriers.as_slice()) };
    }

    // Vertical Gaussian blur (scratch -> tile) for fallback blurred frosts.
    // SAFETY: upheld by caller.
    unsafe {
        for &index in batch {
            let (frost, plan) = item(index);
            if is_compute(plan) || !needs_blur(plan) {
                continue;
            }
            let scratch = frost
                .scratch
                .as_deref()
                .expect("fallback blur frost has scratch");
            let size = plan.level_size(plan.levels() - 1);
            let storage = frost.last_storage();
            let constants = blur_constants(
                size,
                storage,
                [0.0, 1.0 / storage.1 as f32],
                plan.sigma[1],
                plan.radius[1],
            );
            draw_pass(
                gpu,
                command,
                &frost.tile,
                scratch,
                gpu.samplers[1],
                size,
                &constants,
            );
        }
    }

    // Final stage: fallback blurred tiles -> SAMPLED_BOTH for glass draws and
    // any downstream chained frosts.
    barriers.clear();
    for &index in batch {
        let (frost, plan) = item(index);
        if is_compute(plan) || !needs_blur(plan) {
            continue;
        }
        barriers.push(barrier(frost.tile.image, ATTACHMENT, SAMPLED_BOTH));
    }
    // SAFETY: upheld by caller.
    unsafe { image_barriers(d, command, barriers.as_slice()) };
    Ok(())
}

/// Records one wave of chained compute frosts (`frost_chain.comp`), each
/// reading an earlier covering opaque-flat parent material's finished
/// `frost.tile` (already in `SHADER_READ_ONLY_OPTIMAL`) and writing directly
/// into the child's `frost.tile` without touching `target`.
///
/// # Safety
/// `command` is recording outside rendering, every referenced parent
/// `frost.tile` is already in `SHADER_READ_ONLY_OPTIMAL` visible to
/// `COMPUTE_SHADER`, and every handle is live until the submission completes.
pub(super) unsafe fn record_chained_batch(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    steps: &[Step],
    glasses: &[Glass],
    flat_overlays: &[[f32; 4]],
    batch: &[usize],
    barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let d = &gpu.device;
    barriers.clear();
    barriers.reserve(batch.len());
    for &index in batch {
        let Step::Material(material) = &steps[index] else {
            unreachable!("non-material step in chained frost batch");
        };
        let frost = material.frost.as_deref().expect("checked by caller");
        barriers.push(barrier(frost.tile.image, DISCARDED, STORAGE_COMPUTE));
    }
    // SAFETY: upheld by caller.
    unsafe { image_barriers(d, command, barriers.as_slice()) };

    let pipeline = gpu.frost_chain_pipeline()?;
    // SAFETY: upheld by caller.
    unsafe {
        d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, pipeline);
        for &index in batch {
            let Step::Material(child) = &steps[index] else {
                unreachable!("non-material step in chained frost batch");
            };
            let chain = child.chain_from.expect("checked chained material");
            let Step::Material(parent) = &steps[chain.parent_step] else {
                unreachable!("chained frost parent must be a material");
            };
            let parent_frost = parent.frost.as_deref().expect("parent frost present");
            let child_frost = child.frost.as_deref().expect("child frost present");
            let parent_glass = &glasses[parent.record as usize];
            let mut parent_flat = parent_glass.flat_pass();
            if let Some(&ov) = flat_overlays.get(parent.record as usize)
                && ov[3] > 0.0
            {
                parent_flat.overlay = ov;
            }
            let constants = chain_compute_constants(
                parent_glass,
                &parent_flat,
                chain.extra_overlay,
                &child.plan,
            );
            let [width, height] = constants.out_size;
            dispatch_frost_compute(
                gpu,
                command,
                &parent_frost.tile,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                &child_frost.tile,
                &constants,
                (width.div_ceil(16), height.div_ceil(16)),
            );
        }
    }

    barriers.clear();
    for &index in batch {
        let Step::Material(material) = &steps[index] else {
            unreachable!("non-material step in chained frost batch");
        };
        let frost = material.frost.as_deref().expect("checked by caller");
        barriers.push(barrier(frost.tile.image, STORAGE_COMPUTE, SAMPLED_BOTH));
    }
    // SAFETY: upheld by caller.
    unsafe { image_barriers(d, command, barriers.as_slice()) };
    Ok(())
}

/// Records fresh compute frosts directly from their `DirectFrostSource` images
/// (e.g. an opaque client DMA-BUF or static wallpaper underlay) without
/// drawing the source to the render target first.
///
/// # Safety
/// `command` is recording outside rendering, every `DirectFrostSource::image`
/// is live in its `sampled_layout` visible to `COMPUTE_SHADER`, and every
/// handle stays alive until the submission completes.
pub(super) unsafe fn record_direct_source_batch(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    steps: &[Step],
    batch: &[usize],
    barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let d = &gpu.device;
    let item = |index: usize| -> (&Frost, &FrostPlan, &DirectFrostSource) {
        match &steps[index] {
            Step::Material(m) => (
                m.frost.as_deref().expect("direct source frost present"),
                &m.plan,
                m.direct_source
                    .as_ref()
                    .expect("direct source descriptor present"),
            ),
            _ => unreachable!("non-material step in direct source frost batch"),
        }
    };
    let any_staged = batch.iter().any(|&idx| uses_staged_compute(item(idx).1));

    // Stage 1: transition scratch (for staged h3/h4) or tile (for direct fused)
    // to GENERAL for compute storage writes.
    barriers.clear();
    barriers.reserve(batch.len());
    for &idx in batch {
        let (frost, plan, _) = item(idx);
        if uses_staged_compute(plan) {
            let scratch = frost
                .scratch
                .as_ref()
                .expect("staged direct-source compute frost has scratch");
            barriers.push(barrier(scratch.image, DISCARDED, STORAGE_COMPUTE));
        } else {
            barriers.push(barrier(frost.tile.image, DISCARDED, STORAGE_COMPUTE));
        }
    }
    // SAFETY: upheld by caller.
    unsafe { image_barriers(d, command, barriers.as_slice()) };

    if any_staged {
        let mut bound = vk::Pipeline::null();
        for &idx in batch {
            let (frost, plan, src) = item(idx);
            if !uses_staged_compute(plan) {
                continue;
            }
            let scratch = frost
                .scratch
                .as_deref()
                .expect("staged direct-source compute frost has scratch");
            let constants = direct_source_downsample_constants(src, plan);
            let pipeline = downsample_pipeline_for(gpu, constants.taps, constants.flags)?;
            let [width, height] = constants.out_size;
            // SAFETY: upheld by caller.
            unsafe {
                if pipeline != bound {
                    d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, pipeline);
                    bound = pipeline;
                }
                dispatch_frost_compute(
                    gpu,
                    command,
                    &src.image,
                    src.image.sampled_layout,
                    scratch,
                    &constants,
                    (width.div_ceil(8), height.div_ceil(8)),
                );
            }
        }
        barriers.clear();
        for &idx in batch {
            let (frost, plan, _) = item(idx);
            if !uses_staged_compute(plan) {
                continue;
            }
            let scratch = frost
                .scratch
                .as_ref()
                .expect("staged direct-source compute frost has scratch");
            barriers.push(barrier(scratch.image, STORAGE_COMPUTE, SAMPLED_COMPUTE));
            barriers.push(barrier(frost.tile.image, DISCARDED, STORAGE_COMPUTE));
        }
        // SAFETY: upheld by caller.
        unsafe { image_barriers(d, command, barriers.as_slice()) };
    }

    let mut bound = vk::Pipeline::null();
    for &idx in batch {
        let (frost, plan, src) = item(idx);
        if uses_staged_compute(plan) {
            let scratch = frost
                .scratch
                .as_deref()
                .expect("staged direct-source compute frost has scratch");
            let pipeline = gpu.frost_compute_pipeline(0)?;
            // SAFETY: upheld by caller.
            unsafe {
                if pipeline != bound {
                    d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, pipeline);
                    bound = pipeline;
                }
                dispatch_staged_blur_compute(gpu, command, scratch, frost, plan);
            }
        } else {
            let constants = direct_source_fused_constants(src, plan);
            let pipeline = gpu.frost_compute_pipeline(constants.flags)?;
            let [width, height] = constants.out_size;
            // SAFETY: upheld by caller.
            unsafe {
                if pipeline != bound {
                    d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, pipeline);
                    bound = pipeline;
                }
                dispatch_frost_compute(
                    gpu,
                    command,
                    &src.image,
                    src.image.sampled_layout,
                    &frost.tile,
                    &constants,
                    (width.div_ceil(16), height.div_ceil(16)),
                );
            }
        }
    }

    barriers.clear();
    for &idx in batch {
        let (frost, _, _) = item(idx);
        barriers.push(barrier(frost.tile.image, STORAGE_COMPUTE, SAMPLED_BOTH));
    }
    // SAFETY: upheld by caller.
    unsafe { image_barriers(d, command, barriers.as_slice()) };
    Ok(())
}
