//! The composer's Vulkan device: one graphics queue on the GPU the raster
//! context renders with, DMA-BUF imports, pipelines (compose and glass per
//! target format, blur for frost) and per-frame command resources.
//!
//! Every per-frame driver call is deliberate: one command buffer, one
//! descriptor push per distinct image, one instanced draw per run of draws
//! that share an image, one draw per material (plus its frost passes when the
//! scene below it changed), one submit, one semaphore export. Imports,
//! pipelines and descriptor sets are made once and reused.

use ash::vk::Handle as _;
use ash::{Entry, vk};
use denial_kms::drm_vulkan::DrmInstance;
use gpu_allocator::{
    AllocationSizes, MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme, Allocator, AllocatorCreateDesc},
};
use smithay::backend::allocator::{Buffer, Fourcc, Modifier, dmabuf::Dmabuf, format::FormatSet};
use std::{
    ffi::CStr,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use super::fast_map::{FastHashMap, crc32c_u64_u32};

use super::material::{self, Frost};
use super::memory_ledger::{self, MemoryLedger};
use super::pipeline_store::{
    Builder as PipelineBuilder, ComputeWarmup, Entry as PipelineEntry, PipelineKey, PipelineStore,
    listed_conversions,
};
use super::record::{
    ClipRecord, ColorGrade, Draw, FEATURES_ALL, FrostPlan, Glass, GradStop, Shape, TexQuad,
};
use super::shell_queue;

#[path = "rotation_pass.rs"]
mod rotation_pass;
pub use rotation_pass::LayerMap;
pub(crate) use rotation_pass::{RotationDraw, RotationPass};

type Result<T> = std::result::Result<T, String>;

/// The composer's device was lost: nothing it submits runs any more.
static DEVICE_LOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether any composer call reported `VK_ERROR_DEVICE_LOST`.
pub(super) fn device_lost() -> bool {
    DEVICE_LOST.load(std::sync::atomic::Ordering::Acquire)
}

pub(super) fn vk_error(stage: &str, error: vk::Result) -> String {
    if error == vk::Result::ERROR_DEVICE_LOST {
        DEVICE_LOST.store(true, std::sync::atomic::Ordering::Release);
    }
    format!("Stagecraft {stage}: {error:?}")
}

/// A binary semaphore whose payload exports as a sync file.
///
/// # Safety
/// `device` is live.
unsafe fn export_semaphore(device: &ash::Device) -> Result<vk::Semaphore> {
    let mut export = vk::ExportSemaphoreCreateInfo::default()
        .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    // SAFETY: upheld by the caller.
    unsafe {
        device.create_semaphore(
            &vk::SemaphoreCreateInfo::default().push_next(&mut export),
            None,
        )
    }
    .map_err(|e| vk_error("signal semaphore", e))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct ProgramSpec {
    vert_name: &'static str,
    vert_spv: &'static [u8],
    frag_name: &'static str,
    frag_spv: &'static [u8],
    topology: vk::PrimitiveTopology,
    blend: bool,
}

macro_rules! define_programs {
    ($(
        $(#[$meta:meta])*
        $variant:ident => ($vert:literal, $frag:literal, $topo:ident, $blend:expr),
    )*) => {
        /// The composer's graphics shader programs.
        #[repr(usize)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(super) enum Program {
            $(
                $(#[$meta])*
                $variant,
            )*
        }

        impl Program {
            const COUNT: usize = 0 $(+ { let _ = Self::$variant; 1 })*;
            pub(super) const ALL: [Self; Self::COUNT] = [$(Self::$variant,)*];

            /// The program's name, as the saved pipeline list writes it.
            pub(super) fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => stringify!($variant),)*
                }
            }

            fn spec(self) -> ProgramSpec {
                match self {
                    $(
                        Self::$variant => ProgramSpec {
                            vert_name: $vert,
                            vert_spv: include_bytes!(concat!("shaders/", $vert, ".spv")),
                            frag_name: $frag,
                            frag_spv: include_bytes!(concat!("shaders/", $frag, ".spv")),
                            topology: vk::PrimitiveTopology::$topo,
                            blend: $blend,
                        },
                    )*
                }
            }
        }
    };
}

define_programs! {
    /// Slices, client textures and windows.
    Compose => ("compose.vert", "compose.frag", TRIANGLE_STRIP, true),
    /// Single-instance `Compose`: reads `draws[pass.draw]` in the preamble.
    ComposeSingle => ("window_glass.vert", "compose_single.frag", TRIANGLE_STRIP, true),
    /// Unclipped, ungraded single-instance slice or texture draw.
    SliceSimple => ("slice_simple.vert", "slice_simple.frag", TRIANGLE_STRIP, true),
    /// `SliceSimple` with blending disabled for full-opacity opaque clients.
    SliceSimpleOpaque => ("slice_simple.vert", "slice_simple.frag", TRIANGLE_STRIP, false),
    /// Unclipped, ungraded multi-instance slice or texture batch.
    SliceSimpleBatch => ("slice_simple_batch.vert", "slice_simple_batch.frag", TRIANGLE_STRIP, true),
    /// `SliceSimpleBatch` with blending disabled for full-opacity opaque clients.
    SliceSimpleBatchOpaque => ("slice_simple_batch.vert", "slice_simple_batch.frag", TRIANGLE_STRIP, false),
    /// Vulkan 1.2 bindless multi-texture variant of `SliceSimpleBatch`.
    SliceSimpleBatchBindless => ("slice_simple_batch_bindless.vert", "slice_simple_batch_bindless.frag", TRIANGLE_STRIP, true),
    /// Vulkan 1.2 bindless multi-texture variant of `SliceSimpleBatchOpaque`.
    SliceSimpleBatchBindlessOpaque => ("slice_simple_batch_bindless.vert", "slice_simple_batch_bindless.frag", TRIANGLE_STRIP, false),
    /// A material's frost, plain or as glass.
    Glass => ("glass.vert", "glass.frag", TRIANGLE_STRIP, true),
    /// Unclipped plain blur or flat interior of an axis-aligned glass surface.
    GlassFlat => ("glass_flat.vert", "glass_flat.frag", TRIANGLE_STRIP, true),
    /// `GlassFlat` with blending disabled for full-opacity glass interiors.
    GlassFlatOpaque => ("glass_flat.vert", "glass_flat.frag", TRIANGLE_STRIP, false),
    /// One direction of the frost's Gaussian; renders frost images.
    Blur => ("blur.vert", "blur.frag", TRIANGLE_LIST, false),
    /// Multi-level box downsample from the target into a frost's final level.
    Downsample => ("blur.vert", "downsample.frag", TRIANGLE_LIST, false),
    /// A window over its material: the client and the frost in one draw.
    WindowGlass => ("window_glass.vert", "window_glass.frag", TRIANGLE_STRIP, true),
    /// `WindowGlass` with blending disabled when output alpha is guaranteed 1.
    WindowGlassOpaque => ("window_glass.vert", "window_glass.frag", TRIANGLE_STRIP, false),
    /// Flat-interior fast path for an unclipped, ungraded translucent window.
    WindowGlassFlat => ("window_glass_flat.vert", "window_glass_flat.frag", TRIANGLE_STRIP, true),
    /// `WindowGlassFlat` with blending disabled when output alpha is guaranteed 1.
    WindowGlassFlatOpaque => ("window_glass_flat.vert", "window_glass_flat.frag", TRIANGLE_STRIP, false),
    /// `Compose` for a native window drawn from its layers (`Layers`).
    ComposeLayered => ("window_glass_layered.vert", "compose_single_layered.frag", TRIANGLE_STRIP, true),
    /// `WindowGlass` for a native window drawn from its layers.
    WindowGlassLayered => ("window_glass_layered.vert", "window_glass_layered.frag", TRIANGLE_STRIP, true),
    /// Direct-draw analytical SDF shapes, gradients, and blurred RRect shadows.
    Shape => ("shape.vert", "shape.frag", TRIANGLE_STRIP, true),
    /// Minimal 1-varying shader for unclipped, pixel-aligned solid filled rects.
    ShapeRect => ("shape_rect.vert", "shape_rect.frag", TRIANGLE_STRIP, true),
    /// `ShapeRect` with blending disabled for full-opacity solid filled rects.
    ShapeRectOpaque => ("shape_rect.vert", "shape_rect.frag", TRIANGLE_STRIP, false),
    /// Zero-SSBO, zero-clip fast path for unclipped solid rect/rrect/circle/oval shapes.
    ShapeSimple => ("shape_simple.vert", "shape_simple.frag", TRIANGLE_STRIP, true),
    /// Zero-SSBO fast path for solid rect/rrect/circle/oval shapes with one
    /// axis-aligned ClipRect/ClipRRect passed in flat varyings.
    ShapeSimpleClipped => ("shape_simple_clipped.vert", "shape_simple_clipped.frag", TRIANGLE_STRIP, true),
    /// Zero-SSBO, zero-clip fast path for unclipped 2-stop clamped linear-gradient shapes.
    ShapeLinear => ("shape_linear.vert", "shape_linear.frag", TRIANGLE_STRIP, true),
    /// Zero-SSBO fast path for 2-stop clamped linear-gradient shapes with one
    /// axis-aligned ClipRect/ClipRRect passed in flat varyings.
    ShapeLinearClipped => ("shape_linear_clipped.vert", "shape_linear_clipped.frag", TRIANGLE_STRIP, true),
    /// Zero-SSBO, zero-clip fast path for unclipped filled polygon paths.
    ShapePath => ("shape_path.vert", "shape_path.frag", TRIANGLE_STRIP, true),
    /// Zero-SSBO fast path for clipped filled polygon paths.
    ShapePathClipped => ("shape_path.vert", "shape_path_clipped.frag", TRIANGLE_STRIP, true),
    /// Direct-draw single-tap textured quads: clipped images/glyphs or fractional edges.
    DirectTex => ("direct_tex.vert", "direct_tex.frag", TRIANGLE_STRIP, true),
    /// Zero-SSBO, zero-clip fast path for unclipped integer-aligned RGBA images.
    DirectTexImage => ("direct_tex_image.vert", "slice_simple_batch.frag", TRIANGLE_STRIP, true),
    /// `DirectTexImage` with blending disabled for guaranteed-opaque images.
    DirectTexImageOpaque => ("direct_tex_image.vert", "slice_simple_batch.frag", TRIANGLE_STRIP, false),
    /// Zero-SSBO, zero-clip fast path for unclipped crisp alpha/color glyphs.
    DirectTexGlyph => ("direct_tex_glyph.vert", "direct_tex_glyph.frag", TRIANGLE_STRIP, true),
    /// Dedicated 5x5 bilinearly-paired Gaussian shader for unclipped blurred text shadows.
    DirectTexBlur => ("direct_tex_blur.vert", "direct_tex_blur.frag", TRIANGLE_STRIP, true),
    /// Dedicated 5x5 bilinearly-paired Gaussian shader for clipped blurred text shadows.
    DirectTexBlurClipped => ("direct_tex_blur.vert", "direct_tex_blur_clipped.frag", TRIANGLE_STRIP, true),
    /// Vulkan 1.2 bindless multi-texture variant of `DirectTex`.
    DirectTexBindless => ("direct_tex.vert", "direct_tex_bindless.frag", TRIANGLE_STRIP, true),
    /// Vulkan 1.2 bindless multi-texture variant of `DirectTexImage`.
    DirectTexImageBindless => ("direct_tex_image_bindless.vert", "slice_simple_batch_bindless.frag", TRIANGLE_STRIP, true),
    /// `DirectTexImageBindless` with blending disabled for guaranteed-opaque images.
    DirectTexImageBindlessOpaque => ("direct_tex_image_bindless.vert", "slice_simple_batch_bindless.frag", TRIANGLE_STRIP, false),
    /// Vulkan 1.2 bindless multi-texture variant of `DirectTexGlyph`.
    DirectTexGlyphBindless => ("direct_tex_glyph_bindless.vert", "direct_tex_glyph_bindless.frag", TRIANGLE_STRIP, true),
    /// Vulkan 1.2 bindless multi-texture variant of `DirectTexBlur`.
    DirectTexBlurBindless => ("direct_tex_blur_bindless.vert", "direct_tex_blur_bindless.frag", TRIANGLE_STRIP, true),
    /// Vulkan 1.2 bindless multi-texture variant of `DirectTexBlurClipped`.
    DirectTexBlurClippedBindless => ("direct_tex_blur_bindless.vert", "direct_tex_blur_clipped_bindless.frag", TRIANGLE_STRIP, true),
}

impl Program {
    pub(super) fn topology(self) -> vk::PrimitiveTopology {
        self.spec().topology
    }

    /// The fragment program's SPIR-V. Tests only.
    #[cfg(test)]
    pub(super) fn fragment_spirv(self) -> &'static [u8] {
        self.spec().frag_spv
    }

    /// Blends over the target rather than replacing it.
    pub(super) fn blends(self) -> bool {
        self.spec().blend
    }

    /// The `record::FEATURE_*` bits the program's fragment shader tests
    /// (`shaders/features.glsl`); 0 for a program that is not specialized.
    /// A pipeline's feature set keeps only these, so sets that compile to
    /// the same code share one pipeline. Each bit must be here when the
    /// program reads it: `feature_masks_match_the_shaders` checks.
    pub(super) fn feature_mask(self) -> u32 {
        use super::record::*;
        const CLIPS: u32 = FEATURE_CLIP | FEATURE_CLIPS | FEATURE_PATH | FEATURE_RRECT;
        const GLASS: u32 = FEATURE_GLASS
            | FEATURE_DISPERSION
            | FEATURE_COLOR
            | FEATURE_FROST_AFFINE
            | FEATURE_WIDE_BEVEL
            | FEATURE_SQUARE_BEVEL;
        match self {
            Self::Compose | Self::ComposeSingle => {
                FEATURE_SLICE
                    | FEATURE_WINDOW
                    | CLIPS
                    | FEATURE_GRADE
                    | FEATURE_STRIP
                    | FEATURE_FRAME
            }
            Self::ComposeLayered => {
                Self::ComposeSingle.feature_mask() | FEATURE_LAYER_GRADE | FEATURE_LAYER_PLANES
            }
            Self::Glass => CLIPS | GLASS | FEATURE_SHAPED | FEATURE_OVERLAY,
            Self::WindowGlass | Self::WindowGlassOpaque => {
                CLIPS | FEATURE_GRADE | FEATURE_STRIP | FEATURE_FRAME | GLASS | FEATURE_BOUNDS
            }
            Self::WindowGlassLayered => {
                Self::WindowGlass.feature_mask() | FEATURE_LAYER_GRADE | FEATURE_LAYER_PLANES
            }
            _ => 0,
        }
    }

    /// The feature set of a pipeline of this program for draws that need
    /// `features`: `FEATURES_ALL` when nothing can be left out.
    pub(super) fn feature_set(self, features: u32) -> u32 {
        let mask = self.feature_mask();
        let set = features & mask;
        if mask == 0 || set == mask {
            super::record::FEATURES_ALL
        } else {
            set
        }
    }

    pub(super) fn is_bindless(self) -> bool {
        matches!(
            self,
            Self::SliceSimpleBatchBindless
                | Self::SliceSimpleBatchBindlessOpaque
                | Self::DirectTexBindless
                | Self::DirectTexImageBindless
                | Self::DirectTexImageBindlessOpaque
                | Self::DirectTexGlyphBindless
                | Self::DirectTexBlurBindless
                | Self::DirectTexBlurClippedBindless
        )
    }
}

const _: () = {
    let mut i = 0;
    while i < Program::ALL.len() {
        assert!(Program::ALL[i] as usize == i);
        i += 1;
    }
};

/// Embedded SPIR-V for the fused compute frost shader (`frost_fused.comp`).
const FROST_FUSED_SPV: &[u8] = include_bytes!("shaders/frost_fused.comp.spv");

/// Embedded SPIR-V for the zero-apron compute downsample shader (`frost_downsample.comp`).
const FROST_DOWNSAMPLE_SPV: &[u8] = include_bytes!("shaders/frost_downsample.comp.spv");

/// Embedded SPIR-V for the subgroup-cooperative zero-apron compute downsample
/// shader (`frost_downsample_subgroup.comp`).
const FROST_DOWNSAMPLE_SUBGROUP_SPV: &[u8] =
    include_bytes!("shaders/frost_downsample_subgroup.comp.spv");

/// Embedded SPIR-V for the stacked frost chaining compute shader (`frost_chain.comp`).
const FROST_CHAIN_SPV: &[u8] = include_bytes!("shaders/frost_chain.comp.spv");

/// Embedded SPIR-V for the backdrop sample shader (`backdrop_sample.comp`).
const BACKDROP_SAMPLE_SPV: &[u8] = include_bytes!("shaders/backdrop_sample.comp.spv");

/// 64-bit FNV-1a digest over every embedded SPIR-V module so any shader
/// rebuild automatically keys a fresh on-disk Vulkan pipeline cache.
fn shaders_spv_hash() -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for program in Program::ALL {
        let spec = program.spec();
        mix(spec.vert_spv);
        mix(spec.frag_spv);
    }
    mix(FROST_FUSED_SPV);
    mix(FROST_DOWNSAMPLE_SPV);
    mix(FROST_DOWNSAMPLE_SUBGROUP_SPV);
    mix(FROST_CHAIN_SPV);
    mix(BACKDROP_SAMPLE_SPV);
    h
}

/// Where the composer keeps what it learns about a GPU across restarts.
fn cache_dir_from(
    gpu_cache_dir: Option<&std::ffi::OsStr>,
    xdg_cache_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    if let Some(dir) = gpu_cache_dir
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(dir);
    }
    let base = xdg_cache_home
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".cache"))
        })?;
    Some(base.join("denial"))
}

fn cache_dir() -> Option<std::path::PathBuf> {
    cache_dir_from(
        std::env::var_os("DENIAL_GPU_CACHE_DIR").as_deref(),
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// The pipelines this GPU drew with (`pipeline_store`): kept across driver
/// and shader updates, which start a new pipeline cache, so the next start
/// rebuilds them ahead of need.
fn pipeline_list_path(properties: &vk::PhysicalDeviceProperties) -> Option<std::path::PathBuf> {
    let filename = format!(
        "stagecraft-pipelines-{:04x}-{:04x}.txt",
        properties.vendor_id, properties.device_id,
    );
    Some(cache_dir()?.join(filename))
}

fn pipeline_cache_path(properties: &vk::PhysicalDeviceProperties) -> Option<std::path::PathBuf> {
    let filename = format!(
        "stagecraft-pipeline-cache-{:04x}-{:04x}-{:08x}-{:016x}.bin",
        properties.vendor_id,
        properties.device_id,
        properties.driver_version,
        shaders_spv_hash(),
    );
    Some(cache_dir()?.join(filename))
}

/// Replaces the file at `path` with `data` at once, or leaves it.
/// Returns whether the replacement succeeded.
pub(super) fn write_cache_file(path: &std::path::Path, data: &[u8]) -> bool {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let Some(parent) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    if std::fs::write(&tmp, data).is_ok() {
        if std::fs::rename(&tmp, path).is_ok() {
            return true;
        }
        let _ = std::fs::remove_file(&tmp);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    false
}

/// Flag-specialized compute pipeline slots for frost shaders that declare
/// `layout(constant_id = 0) const uint kFrostFlags = 0xffffffffu`.
struct FrostComputeVariants {
    /// `kFrostFlags = 0` (plain target-source frost, no clamp/strip/opaque).
    plain: Arc<Mutex<vk::Pipeline>>,
    /// `kFrostFlags = 1` (`FROST_FLAG_CLAMP`).
    clamp: Arc<Mutex<vk::Pipeline>>,
    /// `kFrostFlags = 3` (`FROST_FLAG_CLAMP | FROST_FLAG_STRIP`).
    clamp_strip: Arc<Mutex<vk::Pipeline>>,
    /// `kFrostFlags = 5` (`FROST_FLAG_CLAMP | FROST_FLAG_FORCE_OPAQUE`).
    clamp_opaque: Arc<Mutex<vk::Pipeline>>,
    /// `kFrostFlags = 7` (`FROST_FLAG_CLAMP | FROST_FLAG_STRIP | FROST_FLAG_FORCE_OPAQUE`).
    clamp_strip_opaque: Arc<Mutex<vk::Pipeline>>,
    /// Unspecialized fallback (`kFrostFlags = 0xffffffff`, dynamic `pass.flags`).
    dynamic: Arc<Mutex<vk::Pipeline>>,
}

impl FrostComputeVariants {
    fn new() -> Self {
        Self {
            plain: Arc::new(Mutex::new(vk::Pipeline::null())),
            clamp: Arc::new(Mutex::new(vk::Pipeline::null())),
            clamp_strip: Arc::new(Mutex::new(vk::Pipeline::null())),
            clamp_opaque: Arc::new(Mutex::new(vk::Pipeline::null())),
            clamp_strip_opaque: Arc::new(Mutex::new(vk::Pipeline::null())),
            dynamic: Arc::new(Mutex::new(vk::Pipeline::null())),
        }
    }

    fn slot_for(&self, flags: u32) -> (&Mutex<vk::Pipeline>, Option<u32>) {
        match flags {
            0 => (&self.plain, Some(0)),
            1 => (&self.clamp, Some(1)),
            3 => (&self.clamp_strip, Some(3)),
            5 => (&self.clamp_opaque, Some(5)),
            7 => (&self.clamp_strip_opaque, Some(7)),
            _ => (&self.dynamic, None),
        }
    }

    /// Destroys every built pipeline handle in this variant set.
    ///
    /// # Safety
    /// `device` is live and idle (no submissions reference these pipelines).
    unsafe fn destroy(&self, device: &ash::Device) {
        for slot in [
            &self.plain,
            &self.clamp,
            &self.clamp_strip,
            &self.clamp_opaque,
            &self.clamp_strip_opaque,
            &self.dynamic,
        ] {
            let pipeline = std::mem::replace(&mut *lock(slot), vk::Pipeline::null());
            // SAFETY: upheld by caller; vkDestroyPipeline ignores VK_NULL_HANDLE.
            unsafe { device.destroy_pipeline(pipeline, None) };
        }
    }
}

/// Returns the compute pipeline in `slot`, compiling it into `cache` on first
/// use. Shared between `stagecraft-pso` startup precompilation and
/// `flutter-raster` fallback calls so neither thread compiles the same compute
/// pipeline twice.
///
/// When `specialization_flags` is `Some(flags)`, specialization constant 0
/// (`kFrostFlags`) is bound to `flags` so unused branches fold away.
///
/// Returns `(pipeline, true)` when this call compiled the pipeline, or
/// `(pipeline, false)` when it was already built.
pub(super) fn get_or_build_compute_pipeline(
    device: &ash::Device,
    cache: vk::PipelineCache,
    slot: &Mutex<vk::Pipeline>,
    layout: vk::PipelineLayout,
    module: vk::ShaderModule,
    specialization_flags: Option<u32>,
    label: &'static str,
) -> Result<(vk::Pipeline, bool)> {
    let mut guard = lock(slot);
    if *guard != vk::Pipeline::null() {
        return Ok((*guard, false));
    }
    if layout == vk::PipelineLayout::null() || module == vk::ShaderModule::null() {
        return Err(format!(
            "Stagecraft {label}: compute shader module or layout is not initialized"
        ));
    }
    let spec_entries = [vk::SpecializationMapEntry::default()
        .constant_id(0)
        .offset(0)
        .size(std::mem::size_of::<u32>())];
    let spec_data = specialization_flags.unwrap_or(0).to_ne_bytes();
    let spec_info = vk::SpecializationInfo::default()
        .map_entries(&spec_entries)
        .data(&spec_data);
    let mut stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(module)
        .name(c"main");
    if specialization_flags.is_some() {
        stage = stage.specialization_info(&spec_info);
    }
    let create = vk::ComputePipelineCreateInfo::default()
        .stage(stage)
        .layout(layout);
    // SAFETY: valid create info on the live device; `slot` is owned by
    // `GpuInner`, which joins `stagecraft-pso` before destroying any pipeline,
    // cache, layout or shader module.
    let pipeline = unsafe { device.create_compute_pipelines(cache, &[create], None) }
        .map_err(|(_, e)| vk_error(label, e))?[0];
    *guard = pipeline;
    Ok((pipeline, true))
}

/// Further layers a layered draw samples beside its own image.
pub(super) const LAYERS: usize = 3;

/// Components the layered programs pass between their stages
/// (`window_glass.vert` with LAYERED): 6 locations (`v_local`, `v_scene`,
/// `v_uv`, and `v_layer_uv[LAYERS]`), counted as four components each, as
/// drivers that count locations do.
const LAYERED_COMPONENTS: u32 = (3 + LAYERS as u32) * 4;

/// Frost images are always this format; a blit converts from the target's.
pub(super) const FROST_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

/// The blur pass's push constants (`Pass` in blur.frag): 128 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct BlurPass {
    pub(super) limits: [f32; 4],
    pub(super) step: [f32; 2],
    pub(super) scale: [f32; 2],
    pub(super) origin: [f32; 2],
    pub(super) sigma: f32,
    pub(super) radius: f32,
    pub(super) center_weight: f32,
    pub(super) pair_count: u32,
    pub(super) pairs: [[f32; 2]; 9],
}

const _: () = assert!(std::mem::size_of::<BlurPass>() == 128);

/// The downsample pass's push constants (`DownsamplePass` in downsample.frag): 40 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct DownsamplePass {
    pub(super) origin: [f32; 2],
    pub(super) pixel_step: [f32; 2],
    pub(super) tap_step: [f32; 2],
    pub(super) inv_count: f32,
    pub(super) _pad: u32,
    pub(super) taps: [u32; 2],
}

const _: () = assert!(std::mem::size_of::<DownsamplePass>() == 40);

/// The fused compute frost pass's push constants (`FrostFusedPass` in
/// `frost_fused.comp`): 112 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct FrostFusedPass {
    pub(super) origin: [f32; 2],
    pub(super) pixel_step: [f32; 2],
    pub(super) tap_step: [f32; 2],
    pub(super) out_size: [u32; 2],
    pub(super) taps: [u32; 2],
    pub(super) inv_count: f32,
    pub(super) sigma_x: f32,
    pub(super) sigma_y: f32,
    pub(super) rx: u32,
    pub(super) ry: u32,
    pub(super) flags: u32,
    pub(super) uv_limits: [f32; 4],
    pub(super) strip: [f32; 4],
    pub(super) strip_texel: [f32; 2],
    pub(super) _pad2: [u32; 2],
}

const _: () = assert!(std::mem::size_of::<FrostFusedPass>() == 112);

/// Push constants for `frost_downsample.comp`: 96 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct FrostDownsamplePass {
    pub(super) origin: [f32; 2],
    pub(super) pixel_step: [f32; 2],
    pub(super) tap_step: [f32; 2],
    pub(super) out_size: [u32; 2],
    pub(super) taps: [u32; 2],
    pub(super) inv_count: f32,
    pub(super) flags: u32,
    pub(super) uv_limits: [f32; 4],
    pub(super) strip: [f32; 4],
    pub(super) strip_texel: [f32; 2],
    pub(super) _pad2: [u32; 2],
}

const _: () = assert!(std::mem::size_of::<FrostDownsamplePass>() == 96);

/// Push constants for `frost_chain.comp`: 120 bytes (within 128-byte core min).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct FrostChainPass {
    pub(super) parent_limits: [f32; 4],
    pub(super) color_r: [f32; 4],
    pub(super) color_g: [f32; 4],
    pub(super) color_b: [f32; 4],
    pub(super) overlay: [f32; 4],
    pub(super) origin: [f32; 2],
    pub(super) pixel_step: [f32; 2],
    pub(super) out_size: [u32; 2],
    pub(super) sigma_x: f32,
    pub(super) sigma_y: f32,
    pub(super) rx_ry_flags: u32,
    pub(super) mat_scale: f32,
}

const _: () = assert!(std::mem::size_of::<FrostChainPass>() == 120);

/// The backdrop sample shader's push constants (`SamplePass` in
/// `backdrop_sample.comp`): 48 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct SamplePass {
    pub(super) origin: [f32; 2],
    pub(super) column: [f32; 2],
    pub(super) row: [f32; 2],
    pub(super) grid: [u32; 2],
    pub(super) size: [u32; 2],
    pub(super) first: u32,
    pub(super) _pad: u32,
}

const _: () = assert!(std::mem::size_of::<SamplePass>() == 48);

/// One due backdrop sample a frame records after its draws, for the
/// request `id`: the frame's first `below` steps drawn again over `area`
/// (target pixels), with `shapes_end` the last of them drawing only its
/// shapes before that one, `pass` reading them there, and `area` drawn
/// again as the frame shows it.
pub(super) struct SampleJob {
    pub(super) id: u32,
    pub(super) below: usize,
    pub(super) shapes_end: Option<u32>,
    pub(super) area: [i32; 4],
    pub(super) pass: SamplePass,
}
const DMA_BUF: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;

/// How an imported image is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Usage {
    Sampled,
    Target,
}

impl Usage {
    fn flags(self) -> vk::ImageUsageFlags {
        match self {
            Self::Sampled => vk::ImageUsageFlags::SAMPLED,
            Self::Target => vk::ImageUsageFlags::COLOR_ATTACHMENT,
        }
    }

    fn features(self) -> vk::FormatFeatureFlags {
        match self {
            // Client images may be sampled linearly; the target blends.
            Self::Sampled => {
                vk::FormatFeatureFlags::SAMPLED_IMAGE
                    | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
            }
            Self::Target => {
                vk::FormatFeatureFlags::COLOR_ATTACHMENT
                    | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
            }
        }
    }
}

/// What a target additionally needs for materials to sample it and for
/// repair to copy from it and into it.
const COPY_USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::TRANSFER_SRC.as_raw()
        | vk::ImageUsageFlags::TRANSFER_DST.as_raw()
        | vk::ImageUsageFlags::SAMPLED.as_raw(),
);
const COPY_FEATURES: vk::FormatFeatureFlags = vk::FormatFeatureFlags::from_raw(
    vk::FormatFeatureFlags::BLIT_SRC.as_raw()
        | vk::FormatFeatureFlags::SAMPLED_IMAGE.as_raw()
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR.as_raw(),
);

/// The Vulkan format of a single-plane RGB fourcc, and whether its alpha
/// is padding.
pub(super) fn vulkan_format(fourcc: Fourcc) -> Option<(vk::Format, bool)> {
    Some(match fourcc {
        Fourcc::Argb8888 => (vk::Format::B8G8R8A8_UNORM, false),
        Fourcc::Xrgb8888 => (vk::Format::B8G8R8A8_UNORM, true),
        Fourcc::Abgr8888 => (vk::Format::R8G8B8A8_UNORM, false),
        Fourcc::Xbgr8888 => (vk::Format::R8G8B8A8_UNORM, true),
        Fourcc::Argb2101010 => (vk::Format::A2R10G10B10_UNORM_PACK32, false),
        Fourcc::Xrgb2101010 => (vk::Format::A2R10G10B10_UNORM_PACK32, true),
        Fourcc::Abgr2101010 => (vk::Format::A2B10G10R10_UNORM_PACK32, false),
        Fourcc::Xbgr2101010 => (vk::Format::A2B10G10R10_UNORM_PACK32, true),
        Fourcc::Abgr16161616f => (vk::Format::R16G16B16A16_SFLOAT, false),
        Fourcc::Rgb565 => (vk::Format::R5G6B5_UNORM_PACK16, false),
        Fourcc::Bgr565 => (vk::Format::B5G6R5_UNORM_PACK16, false),
        Fourcc::Xbgr16161616f => (vk::Format::R16G16B16A16_SFLOAT, true),
        _ => return None,
    })
}

/// The Vulkan format of a two- or three-plane YCbCr fourcc, which the
/// composer samples through a conversion to RGB.
pub(super) fn ycbcr_format(fourcc: Fourcc) -> Option<vk::Format> {
    match fourcc {
        Fourcc::Nv12 => Some(vk::Format::G8_B8R8_2PLANE_420_UNORM),
        // Planes Y, CrCb: the conversion swaps the chroma back.
        Fourcc::Nv21 => Some(vk::Format::G8_B8R8_2PLANE_420_UNORM),
        Fourcc::Nv16 => Some(vk::Format::G8_B8R8_2PLANE_422_UNORM),
        Fourcc::P010 => Some(vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16),
        Fourcc::Yuv420 => Some(vk::Format::G8_B8_R8_3PLANE_420_UNORM),
        // Planes Y, Cr, Cb: the conversion swaps the chroma back.
        Fourcc::Yvu420 => Some(vk::Format::G8_B8_R8_3PLANE_420_UNORM),
        _ => None,
    }
}

/// How P010's planes are read apart: its ten bits lie at the top of each
/// sample.
const PLANE_FORMATS: [vk::Format; 2] = [vk::Format::R16_UNORM, vk::Format::R16G16_UNORM];

/// Whether `fourcc` stores Cr before Cb so the YCbCr conversion must swap
/// chroma channels (`Yvu420`, `Nv21`).
pub(super) fn ycbcr_chroma_swapped(fourcc: Fourcc) -> bool {
    matches!(fourcc, Fourcc::Yvu420 | Fourcc::Nv21)
}

/// How a YCbCr image's samples become RGB.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct YcbcrKey {
    pub(super) format: vk::Format,
    pub(super) model: vk::SamplerYcbcrModelConversion,
    pub(super) range: vk::SamplerYcbcrRange,
    /// The format stores Cr before Cb (YVU420).
    pub(super) swapped: bool,
    pub(super) x_offset: vk::ChromaLocation,
    pub(super) y_offset: vk::ChromaLocation,
    pub(super) filter: vk::Filter,
}

impl YcbcrKey {
    /// An image whose modifier has `features` can be sampled through it.
    fn supported(&self, features: vk::FormatFeatureFlags) -> bool {
        let mut needs = Usage::Sampled.features();
        for offset in [self.x_offset, self.y_offset] {
            needs |= if offset == vk::ChromaLocation::MIDPOINT {
                vk::FormatFeatureFlags::MIDPOINT_CHROMA_SAMPLES
            } else {
                vk::FormatFeatureFlags::COSITED_CHROMA_SAMPLES
            };
        }
        if self.filter == vk::Filter::LINEAR {
            needs |= vk::FormatFeatureFlags::SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER;
        }
        features.contains(needs)
    }
}

/// A conversion to RGB with the immutable sampler that applies it and the
/// image set and pipeline layouts that carry that sampler at binding 0.
/// Set 0 and the push constants are the shared layout's, so bound draw
/// records stay valid across its pipelines.
#[derive(Clone, Copy)]
pub(super) struct Ycbcr {
    conversion: vk::SamplerYcbcrConversion,
    pub(super) sampler: vk::Sampler,
    image_layout: vk::DescriptorSetLayout,
    pub(super) layout: vk::PipelineLayout,
}

/// The layouts of a layered draw with a YCbCr image among its further
/// layers: every layer's sampler is immutable, as one array binding holds
/// them all.
struct LayeredLayout {
    /// The conversion samplers of the draw's own image and its further
    /// layers; null where the image is RGB.
    samplers: [vk::Sampler; 1 + LAYERS],
    image_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
}

/// The samplers an image set layout carries itself, rather than its
/// descriptors.
#[derive(Clone, Copy, Default)]
struct ImmutableSamplers<'a> {
    /// The sampled image's, one.
    image: Option<&'a [vk::Sampler]>,
    /// Those of a layered window's further layers, `LAYERS`.
    layers: Option<&'a [vk::Sampler]>,
}

/// The image set's bindings: the sampled image; a window's frost; the
/// client's look; a layered window's further layers.
fn image_bindings(immutable: ImmutableSamplers<'_>) -> [vk::DescriptorSetLayoutBinding<'_>; 4] {
    let sampled = |binding: u32, count: usize, immutable: Option<&'_ [vk::Sampler]>| {
        let set = vk::DescriptorSetLayoutBinding::default()
            .binding(binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(count as u32)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT);
        match immutable {
            Some(samplers) => {
                assert_eq!(samplers.len(), count);
                vk::DescriptorSetLayoutBinding {
                    p_immutable_samplers: samplers.as_ptr(),
                    ..set
                }
            }
            None => set,
        }
    };
    [
        sampled(0, 1, immutable.image),
        sampled(1, 1, None),
        sampled(2, 1, None),
        sampled(3, LAYERS, immutable.layers),
    ]
}

/// How a `size` image of the YCbCr `format`, whose modifier has `features`,
/// converts to RGB: with the surface's matrix and range
/// (`wp_color_representation_surface_v1` codes) when it names them, else
/// the guess `Ycbcr::of` makes. Chroma is sited left (MPEG-2 and later)
/// where the device takes it, else between samples.
fn ycbcr_key(
    format: vk::Format,
    features: vk::FormatFeatureFlags,
    (width, height): (u32, u32),
    matrix: Option<(u32, u32)>,
    swapped: bool,
) -> YcbcrKey {
    let ycbcr = crate::plane_candidates::Ycbcr::of((width, height), matrix);
    let model = match ycbcr.encoding {
        crate::plane_candidates::Encoding::Bt601 => vk::SamplerYcbcrModelConversion::YCBCR_601,
        crate::plane_candidates::Encoding::Bt709 => vk::SamplerYcbcrModelConversion::YCBCR_709,
        crate::plane_candidates::Encoding::Bt2020 => vk::SamplerYcbcrModelConversion::YCBCR_2020,
    };
    let range = if ycbcr.full_range {
        vk::SamplerYcbcrRange::ITU_FULL
    } else {
        vk::SamplerYcbcrRange::ITU_NARROW
    };
    let cosited = features.contains(vk::FormatFeatureFlags::COSITED_CHROMA_SAMPLES);
    let midpoint = features.contains(vk::FormatFeatureFlags::MIDPOINT_CHROMA_SAMPLES);
    let x_offset = if cosited || !midpoint {
        vk::ChromaLocation::COSITED_EVEN
    } else {
        vk::ChromaLocation::MIDPOINT
    };
    let y_offset = if midpoint {
        vk::ChromaLocation::MIDPOINT
    } else {
        vk::ChromaLocation::COSITED_EVEN
    };
    let linear = features.contains(
        vk::FormatFeatureFlags::SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
    );
    YcbcrKey {
        format,
        model,
        range,
        swapped,
        x_offset,
        y_offset,
        filter: if linear {
            vk::Filter::LINEAR
        } else {
            vk::Filter::NEAREST
        },
    }
}

/// The DRM format modifiers `physical` has for `format`.
fn query_modifiers(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
) -> Vec<ModifierSupport> {
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
    let mut properties = vk::FormatProperties2::default().push_next(&mut list);
    // SAFETY: two-call query on a live physical device of `instance`.
    unsafe { instance.get_physical_device_format_properties2(physical, format, &mut properties) };
    let mut entries = vec![
        vk::DrmFormatModifierPropertiesEXT::default();
        list.drm_format_modifier_count as usize
    ];
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
        .drm_format_modifier_properties(&mut entries);
    let mut properties = vk::FormatProperties2::default().push_next(&mut list);
    // SAFETY: as above, with storage for every entry.
    unsafe { instance.get_physical_device_format_properties2(physical, format, &mut properties) };
    entries
        .iter()
        .map(|entry| ModifierSupport {
            modifier: entry.drm_format_modifier,
            planes: entry.drm_format_modifier_plane_count,
            features: entry.drm_format_modifier_tiling_features,
        })
        .collect()
}

fn has_extension(extensions: &[vk::ExtensionProperties], name: &CStr) -> bool {
    extensions.iter().any(|extension| {
        extension
            .extension_name_as_c_str()
            .is_ok_and(|own| own == name)
    })
}

fn sampler_info(filter: vk::Filter) -> vk::SamplerCreateInfo<'static> {
    vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .max_lod(0.0)
}

/// Whether `physical` is the GPU behind the DRM node `device_number`, and
/// its API version when it is.
fn drm_node_version(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    device_number: libc::dev_t,
    extensions: &[vk::ExtensionProperties],
) -> Option<u32> {
    if !has_extension(extensions, ash::ext::physical_device_drm::NAME) {
        return None;
    }
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let api_version = {
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
        // SAFETY: the extension is supported by this device.
        unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
        properties.properties.api_version
    };
    let node = |major: i64, minor: i64| {
        libc::major(device_number) as i64 == major && libc::minor(device_number) as i64 == minor
    };
    ((drm.has_render != 0 && node(drm.render_major, drm.render_minor))
        || (drm.has_primary != 0 && node(drm.primary_major, drm.primary_minor)))
    .then_some(api_version)
}

/// What clients may allocate their buffers with when the composer samples
/// them: of `formats`, what GLES imports on the GPU behind the DRM node
/// `device_number`, the RGB formats only with modifiers Vulkan can sample
/// there. GLES imports layouts Vulkan cannot (NVIDIA's compressed kinds);
/// a client that picked one would leave every frame showing it to GLES,
/// and the Vulkan shell has no GLES to leave it to. Other formats, and
/// implicit modifiers, stay as GLES has them.
pub(super) fn sampled_client_formats(
    device_number: libc::dev_t,
    formats: &FormatSet,
) -> Result<FormatSet> {
    // SAFETY: ash keeps the loaded library alive in the entry.
    let entry = unsafe { Entry::load() }
        .map_err(|error| format!("Stagecraft loader unavailable: {error}"))?;
    let app = vk::ApplicationInfo::default()
        .application_name(c"deniald Stagecraft formats")
        .api_version(vk::API_VERSION_1_3);
    let owner = DrmInstance::new(entry, device_number, &app, &[], &[])
        .map_err(|e| vk_error("create instance", e))?;
    let instance = &owner.instance;
    // SAFETY: the instance is live.
    let physicals = unsafe { instance.enumerate_physical_devices() }.unwrap_or_default();
    let physical = physicals.into_iter().find(|&physical| {
        // SAFETY: the device belongs to this instance.
        let extensions =
            unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
        drm_node_version(instance, physical, device_number, &extensions).is_some()
    });
    let filtered = physical.map(|physical| {
        let mut support: FastHashMap<vk::Format, Vec<ModifierSupport>> = FastHashMap::default();
        formats
            .iter()
            .filter(|format| {
                let Some((vk_format, _)) = vulkan_format(format.code) else {
                    return true;
                };
                if format.modifier == Modifier::Invalid {
                    return true;
                }
                support
                    .entry(vk_format)
                    .or_insert_with(|| query_modifiers(instance, physical, vk_format))
                    .iter()
                    .any(|entry| {
                        entry.modifier == u64::from(format.modifier)
                            && entry.features.contains(Usage::Sampled.features())
                    })
            })
            .copied()
            .collect::<FormatSet>()
    });
    filtered.ok_or_else(|| "no Vulkan device behind the render node".into())
}

struct ModifierSupport {
    modifier: u64,
    planes: u32,
    features: vk::FormatFeatureFlags,
}

/// Per-frame bindless sampled-image table capacity (one descriptor set per
/// in-flight `Frame`, so frames never race on descriptor updates).
const BINDLESS_SLOTS: u32 = 256;
/// High bit of a packed bindless slot index: 1 = nearest sampler, 0 = linear.
const BINDLESS_NEAREST_BIT: u32 = 1 << 31;
/// Sentinel indicating a quad/draw falls back to the push-descriptor path.
const BINDLESS_NONE: u32 = u32::MAX;

#[cfg(test)]
thread_local! {
    static FORCE_BINDLESS_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FORCE_ASYNC_UPLOAD_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn bindless_disabled() -> bool {
    #[cfg(test)]
    if FORCE_BINDLESS_DISABLED.with(std::cell::Cell::get) {
        return true;
    }
    false
}

fn async_upload_disabled() -> bool {
    #[cfg(test)]
    if FORCE_ASYNC_UPLOAD_DISABLED.with(std::cell::Cell::get) {
        return true;
    }
    false
}

/// Runs `f` with the Vulkan 1.2 bindless sampled-image path disabled on this
/// thread so GPU tests can compare bindless output bit-for-bit against the
/// push-descriptor fallback.
#[cfg(test)]
pub(super) fn with_bindless_disabled<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_BINDLESS_DISABLED.with(|flag| flag.set(self.0));
        }
    }
    let prev = FORCE_BINDLESS_DISABLED.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

/// Runs `f` with the async upload queue disabled on this thread so GPU tests
/// can compare async timeline-semaphore uploads against inline uploads.
#[cfg(test)]
pub(super) fn with_async_upload_disabled<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_ASYNC_UPLOAD_DISABLED.with(|flag| flag.set(self.0));
        }
    }
    let prev = FORCE_ASYNC_UPLOAD_DISABLED.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

#[derive(Clone, Copy, Default)]
struct BindlessBucket {
    generation: u16,
    slot: u16,
}

/// Flat per-frame table deduplicating `(ImageView, ImageLayout)` pairs into
/// dense bindless slot indices (`0..capacity`).
///
/// Uses a 1-entry MRU hit cache followed by a generation-stamped open-address
/// hash table (512 four-byte buckets = 2 KiB for default 256-slot capacity)
/// so both deduplication and per-frame `clear()` run in O(1) with zero
/// per-frame table memset.
pub struct BindlessTable {
    pub(super) entries: Vec<(vk::ImageView, vk::ImageLayout)>,
    buckets: Box<[BindlessBucket]>,
    mask: usize,
    capacity: usize,
    generation: u16,
    last_view: vk::ImageView,
    last_layout: vk::ImageLayout,
    last_slot: u32,
    last_generation: u16,
}

impl Default for BindlessTable {
    fn default() -> Self {
        Self::new(BINDLESS_SLOTS as usize)
    }
}

impl BindlessTable {
    pub fn new(capacity: usize) -> Self {
        assert!(
            capacity <= usize::from(u16::MAX) + 1,
            "BindlessTable capacity {capacity} exceeds u16 slot limit"
        );
        let table_len = if capacity == 0 {
            0
        } else {
            capacity.saturating_mul(2).next_power_of_two().max(16)
        };
        Self {
            entries: Vec::with_capacity(capacity.min(BINDLESS_SLOTS as usize)),
            buckets: vec![BindlessBucket::default(); table_len].into_boxed_slice(),
            mask: table_len.saturating_sub(1),
            capacity,
            generation: 1,
            last_view: vk::ImageView::null(),
            last_layout: vk::ImageLayout::UNDEFINED,
            last_slot: 0,
            last_generation: 0,
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.entries.clear();
        self.last_generation = 0;
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.buckets.fill(BindlessBucket::default());
            self.generation = 1;
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn entries(&self) -> &[(vk::ImageView, vk::ImageLayout)] {
        &self.entries
    }

    /// Registers `(view, layout)` and returns its slot index, deduplicating
    /// within the frame. Returns `None` if the table is at capacity.
    #[inline]
    pub fn register(&mut self, view: vk::ImageView, layout: vk::ImageLayout) -> Option<u32> {
        if self.last_generation == self.generation
            && self.last_view == view
            && self.last_layout == layout
        {
            return Some(self.last_slot);
        }
        if self.capacity == 0 {
            return None;
        }
        let hash = crc32c_u64_u32(view.as_raw(), layout.as_raw() as u32);
        let mask = self.mask;
        let generation = self.generation;
        let mut idx = (hash as usize) & mask;
        loop {
            // SAFETY: `self.capacity > 0` guarantees `self.buckets.len()` is a
            // non-zero power of two and `mask == self.buckets.len() - 1`, so
            // `idx <= mask < self.buckets.len()`.
            let bucket = unsafe { *self.buckets.get_unchecked(idx) };
            if bucket.generation != generation {
                if self.entries.len() >= self.capacity {
                    return None;
                }
                let slot = self.entries.len() as u32;
                self.entries.push((view, layout));
                // SAFETY: `idx < self.buckets.len()` as guaranteed above.
                unsafe {
                    *self.buckets.get_unchecked_mut(idx) = BindlessBucket {
                        generation,
                        slot: slot as u16,
                    };
                }
                self.last_view = view;
                self.last_layout = layout;
                self.last_slot = slot;
                self.last_generation = generation;
                return Some(slot);
            }
            let slot_idx = usize::from(bucket.slot);
            // SAFETY: Every bucket matching `self.generation` was inserted in
            // this generation with `slot < self.entries.len()`.
            let &(v, l) = unsafe { self.entries.get_unchecked(slot_idx) };
            if v == view && l == layout {
                let slot = u32::from(bucket.slot);
                self.last_view = view;
                self.last_layout = layout;
                self.last_slot = slot;
                self.last_generation = generation;
                return Some(slot);
            }
            idx = (idx + 1) & mask;
        }
    }

    #[inline]
    pub fn pack_slot(slot: u32, nearest: bool) -> u32 {
        debug_assert!(slot < BINDLESS_NEAREST_BIT);
        slot | if nearest { BINDLESS_NEAREST_BIT } else { 0 }
    }
}

/// Selected queue topology for asynchronous SHM and 3D LUT uploads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadQueueChoice {
    /// Second queue (`queue_index = 1`) in the graphics queue family: zero
    /// queue-family ownership transfer needed.
    SameFamily { family: u32 },
    /// Non-graphics queue family supporting `TRANSFER` with `(1, 1, 1)` image
    /// transfer granularity: uses release/acquire ownership barriers.
    DedicatedFamily { family: u32 },
}

fn select_upload_queue_family(
    graphics_family: u32,
    families: &[vk::QueueFamilyProperties],
    timeline_semaphores: bool,
) -> Option<UploadQueueChoice> {
    if !timeline_semaphores {
        return None;
    }
    if families
        .get(graphics_family as usize)
        .is_some_and(|f| f.queue_count >= 2)
    {
        return Some(UploadQueueChoice::SameFamily {
            family: graphics_family,
        });
    }
    let eligible = |index: usize, f: &vk::QueueFamilyProperties| -> bool {
        let g = f.min_image_transfer_granularity;
        index as u32 != graphics_family
            && f.queue_count > 0
            && f.queue_flags.contains(vk::QueueFlags::TRANSFER)
            && !f.queue_flags.contains(vk::QueueFlags::GRAPHICS)
            && g.width == 1
            && g.height == 1
            && g.depth == 1
    };
    // Prefer a pure TRANSFER-only DMA engine when present; otherwise accept a
    // non-graphics COMPUTE|TRANSFER family (as exposed by RADV).
    if let Some(index) = families
        .iter()
        .enumerate()
        .find_map(|(i, f)| (eligible(i, f) && !f.queue_flags.contains(vk::QueueFlags::COMPUTE)).then_some(i))
    {
        return Some(UploadQueueChoice::DedicatedFamily {
            family: index as u32,
        });
    }
    families
        .iter()
        .enumerate()
        .find_map(|(i, f)| eligible(i, f).then_some(i))
        .map(|index| UploadQueueChoice::DedicatedFamily {
            family: index as u32,
        })
}

/// Device-level support for requesting a high global queue priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GlobalPrioritySupport {
    /// Extension to enable on `vkCreateDevice` (`VK_KHR_global_priority`
    /// preferred over `VK_EXT_global_priority`).
    extension: &'static CStr,
    /// Whether `VkPhysicalDeviceGlobalPriorityQueryFeaturesKHR` and
    /// `VkQueueFamilyGlobalPriorityPropertiesKHR` are supported to verify
    /// queue-family priority levels before device creation.
    query_extension: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlobalPriorityOutcome {
    HighGranted(&'static CStr),
    FallbackNotPermitted(&'static CStr),
    DefaultMedium,
}

impl GlobalPriorityOutcome {
    fn label(self) -> &'static str {
        match self {
            Self::HighGranted(_) => "high",
            Self::FallbackNotPermitted(_) | Self::DefaultMedium => "medium",
        }
    }
}

fn probe_global_priority_support(
    extensions: &[vk::ExtensionProperties],
) -> Option<GlobalPrioritySupport> {
    let has_khr = has_extension(extensions, ash::khr::global_priority::NAME);
    let has_ext = has_extension(extensions, ash::ext::global_priority::NAME);
    let has_ext_query = has_extension(extensions, ash::ext::global_priority_query::NAME);
    let extension = if has_khr {
        ash::khr::global_priority::NAME
    } else if has_ext {
        ash::ext::global_priority::NAME
    } else {
        return None;
    };
    Some(GlobalPrioritySupport {
        extension,
        query_extension: has_khr || has_ext_query,
    })
}

fn should_request_high_global_priority(
    queried_priorities: Option<&[vk::QueueGlobalPriorityKHR]>,
) -> bool {
    match queried_priorities {
        Some(priorities) => priorities.contains(&vk::QueueGlobalPriorityKHR::HIGH),
        // Without query support, try HIGH and fall back cleanly if rejected.
        None => true,
    }
}

fn is_global_priority_not_permitted(result: vk::Result) -> bool {
    result == vk::Result::ERROR_NOT_PERMITTED_KHR || result == vk::Result::ERROR_NOT_PERMITTED_EXT
}

fn create_device_with_global_priority_fallback<D>(
    high_extension: Option<&'static CStr>,
    mut create_fn: impl FnMut(Option<&'static CStr>) -> std::result::Result<D, vk::Result>,
) -> std::result::Result<(D, GlobalPriorityOutcome), vk::Result> {
    if let Some(ext) = high_extension {
        match create_fn(Some(ext)) {
            Ok(device) => return Ok((device, GlobalPriorityOutcome::HighGranted(ext))),
            Err(err) if is_global_priority_not_permitted(err) => {
                let device = create_fn(None)?;
                return Ok((device, GlobalPriorityOutcome::FallbackNotPermitted(ext)));
            }
            Err(err) => return Err(err),
        }
    }
    let device = create_fn(None)?;
    Ok((device, GlobalPriorityOutcome::DefaultMedium))
}

/// Monotonic timeline semaphore counter (values `1, 2, 3, ...`).
struct TimelineCounter(AtomicU64);

impl TimelineCounter {
    fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// Dedicated async upload queue synchronized with the main graphics queue via
/// Vulkan 1.2 timeline semaphores (never acquires `shell_queue::lock()`).
struct UploadQueue {
    queue: vk::Queue,
    family: u32,
    /// True when `family != graphics_family` (requires release/acquire QFOT).
    cross_family: bool,
    /// Pool for per-`Frame` upload command buffers (guarded for allocate/free).
    command_pool: Mutex<vk::CommandPool>,
    /// Signaled by `self.queue` after upload copies complete; waited on by the
    /// graphics queue at `FRAGMENT_SHADER`.
    upload_timeline: vk::Semaphore,
    upload_counter: TimelineCounter,
    /// Signaled by the graphics queue after each submission; waited on by
    /// `self.queue` at `COPY` before overwriting a previously sampled SHM image.
    graphics_timeline: vk::Semaphore,
    graphics_counter: TimelineCounter,
    /// Serializes `vkQueueSubmit2` calls on `self.queue` so timeline signal
    /// values are submitted in strictly monotonic order.
    submit_lock: Mutex<()>,
}

impl UploadQueue {
    fn upload_done(&self, d: &ash::Device, value: u64) -> bool {
        if value == 0 {
            return true;
        }
        // SAFETY: `upload_timeline` is a live timeline semaphore on `d`.
        match unsafe { d.get_semaphore_counter_value(self.upload_timeline) } {
            Ok(current) => current >= value,
            Err(error) => {
                vk_error("upload timeline query", error);
                true
            }
        }
    }

    fn wait_upload(&self, d: &ash::Device, value: u64) {
        if value == 0 {
            return;
        }
        let semaphores = [self.upload_timeline];
        let values = [value];
        let wait = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        // SAFETY: `upload_timeline` is a live timeline semaphore on `d`.
        if let Err(error) = unsafe { d.wait_semaphores(&wait, u64::MAX) } {
            vk_error("upload timeline wait", error);
        }
    }
}

type ExtentCache = FastHashMap<(vk::Format, u64, vk::ImageUsageFlags), Option<(u32, u32)>>;

pub(super) struct GpuInner {
    vulkan: DrmInstance,
    physical: vk::PhysicalDevice,
    pub(super) device: ash::Device,
    queue: vk::Queue,
    family: u32,
    /// What the instance and device were created with, for the engine when
    /// it renders on this device (`ShellDevice`).
    device_extensions: Vec<&'static CStr>,
    memory: vk::PhysicalDeviceMemoryProperties,
    /// The largest storage buffer range a descriptor may name.
    max_storage_range: u64,
    /// Largest 2D image dimension (`limits.max_image_dimension2_d`).
    max_image_2d: u32,
    /// Largest framebuffer dimensions (`limits.max_framebuffer_{width,height}`).
    max_framebuffer: (u32, u32),
    /// The layered programs fit the GPU: it passes their varyings from
    /// the vertex to the fragment shader (`LAYERED_COMPONENTS`).
    layered: bool,
    /// Tile-based deferred renderer (mobile GPU: Adreno, Mali, PowerVR, Apple,
    /// VideoCore), where splitting a resumed pass into a `DONT_CARE` interior
    /// plus `LOAD` border strips saves tile-load bandwidth. Disabled on
    /// immediate-mode desktop GPUs where 5 render passes add overhead.
    #[cfg_attr(test, allow(dead_code))]
    tbdr: bool,
    #[cfg(test)]
    tbdr_override: std::sync::atomic::AtomicBool,
    /// Nanoseconds per timestamp tick, when `DENIAL_COMPOSER_GPU_TIMING`
    /// asks for GPU timing (a diagnostic; `gpu_timing`).
    timing: Option<f32>,
    memory_fd: ash::khr::external_memory_fd::Device,
    semaphore_fd: ash::khr::external_semaphore_fd::Device,
    pub(super) push: ash::khr::push_descriptor::Device,
    draws_layout: vk::DescriptorSetLayout,
    image_layout: vk::DescriptorSetLayout,
    /// Shared by every pipeline, so bound sets survive pipeline changes:
    /// set 0 draws and glass records, set 1 the sampled image (pushed),
    /// blur push constants.
    pub(super) layout: vk::PipelineLayout,
    /// Per-frame bindless sampled-image table capacity (0 when unsupported).
    bindless_slots: u32,
    /// Descriptor set layout for set 1 bindless sampled images + immutable samplers.
    bindless_set_layout: vk::DescriptorSetLayout,
    /// Pipeline layout sharing set 0 (`draws_layout`) and push constants with
    /// `self.layout`, with set 1 = `bindless_set_layout`.
    bindless_layout: vk::PipelineLayout,
    /// `UPDATE_AFTER_BIND` descriptor pool allocating one bindless set per `Frame`.
    bindless_descriptor_pool: vk::DescriptorPool,
    /// Optional async upload queue + Vulkan 1.2 timeline semaphores.
    upload_queue: Option<UploadQueue>,
    /// Push-descriptor set layout and pipeline layout shared by the compute
    /// frost shaders (`frost_fused.comp`, `frost_downsample.comp`,
    /// `frost_chain.comp`): binding 0 sampled source, binding 1 storage frost
    /// tile, 120-byte compute push constants.
    frost_compute_set_layout: vk::DescriptorSetLayout,
    pub(super) frost_compute_layout: vk::PipelineLayout,
    /// Shader modules for compute frost shaders (also stored in `unique_modules`).
    frost_compute_module: vk::ShaderModule,
    frost_downsample_module: vk::ShaderModule,
    frost_downsample_subgroup_module: vk::ShaderModule,
    frost_chain_module: vk::ShaderModule,
    /// True when the device supports `VK_SUBGROUP_FEATURE_QUAD_BIT` in compute
    /// shaders with a power-of-two subgroup size in `4..=256`.
    pub(super) subgroup_quad: bool,
    /// Compute pipelines for compute frost shaders, precompiled on
    /// `stagecraft-pso` or created on first use if needed earlier.
    frost_compute_pipelines: FrostComputeVariants,
    frost_downsample_pipelines: FrostComputeVariants,
    frost_downsample_subgroup_pipelines: FrostComputeVariants,
    frost_chain_pipeline: Arc<Mutex<vk::Pipeline>>,
    /// Push-descriptor set layout and pipeline layout of the backdrop sample
    /// shader (`backdrop_sample.comp`): binding 0 sampled frost, binding 1
    /// the frame's sample buffer, `SamplePass` push constants.
    sample_set_layout: vk::DescriptorSetLayout,
    pub(super) sample_layout: vk::PipelineLayout,
    /// Shader module for `backdrop_sample.comp` (also in `unique_modules`).
    sample_module: vk::ShaderModule,
    /// Backdrop sample compute pipeline, precompiled on `stagecraft-pso` or
    /// created on first use if needed earlier.
    sample_pipeline: Arc<Mutex<vk::Pipeline>>,
    /// Vertex and fragment module per program, indexed by `Program as usize`.
    modules: [(vk::ShaderModule, vk::ShaderModule); Program::ALL.len()],
    /// Unique shader modules owned by this device, destroyed in `Drop`.
    unique_modules: Vec<vk::ShaderModule>,
    /// Nearest, linear.
    pub(super) samplers: [vk::Sampler; 2],
    command_pool: vk::CommandPool,
    descriptor_pool: vk::DescriptorPool,
    pipeline_cache: vk::PipelineCache,
    /// On-disk location for persisting `pipeline_cache` across restarts.
    pipeline_cache_path: Option<std::path::PathBuf>,
    /// Graphics pipelines, compute warmup, and the thread that compiles them.
    pipelines: PipelineStore,
    /// Target formats whose core unspecialized desktop pipelines have already
    /// been queued for startup warmup on `stagecraft-pso`.
    warmed_formats: Mutex<Vec<vk::Format>>,
    /// The device samples YCbCr images through conversions.
    ycbcr_conversion: bool,
    /// Samples P010 as its planes though it has a conversion for it.
    #[cfg(test)]
    pub(super) force_planes: std::sync::atomic::AtomicBool,
    /// Conversions made so far, kept for the device's life.
    ycbcr: Mutex<Vec<(YcbcrKey, Ycbcr)>>,
    /// Made on first use; as few as there are ways windows stack videos.
    layered_layouts: Mutex<Vec<LayeredLayout>>,
    modifiers: Mutex<FastHashMap<vk::Format, Vec<ModifierSupport>>>,
    /// Largest importable extent per format, modifier and usage; None when
    /// the combination cannot be imported.
    extents: Mutex<ExtentCache>,
    /// Memory of private images: blocks bound once, images placed in them.
    /// A dedicated allocation maps its memory through the kernel every
    /// time (a quarter millisecond for a frost on a Moto), and frosts and
    /// slices come and go while the shell animates. None once dropped.
    allocator: Mutex<Option<Allocator>>,
    /// The driver's memory reports, when it gives them; the device holds a
    /// pointer to it until destroyed.
    ledger: Option<Box<MemoryLedger>>,
    /// Last `shell_queue::generation()` covered by a Stagecraft submission's
    /// `slices_written` barrier.
    last_shell_queue_gen: AtomicU64,
    /// Reusable command/sync slots for fallback `Gpu::transfer` submissions.
    transfer_pool: Mutex<Vec<TransferSlot>>,
}

impl Drop for GpuInner {
    fn drop(&mut self) {
        // SAFETY: every image, frame and pipeline holds an Arc to this owner,
        // so all work using these objects completed or was abandoned with
        // the device idle (Frame::drop waits).
        unsafe {
            // Before anything it compiles with goes.
            self.pipelines.stop();
            self.pipelines.save_list();
            {
                let _queue = shell_queue::lock();
                let _ = self.device.device_wait_idle();
            }
            self.pipelines.flush_cache_on_drop();
            for slot in lock(&self.transfer_pool).drain(..) {
                self.device.destroy_semaphore(slot.wait, None);
                self.device.destroy_fence(slot.fence, None);
                self.device.destroy_command_pool(slot.pool, None);
            }
            if let Some(uq) = self.upload_queue.take() {
                self.device.destroy_semaphore(uq.upload_timeline, None);
                self.device.destroy_semaphore(uq.graphics_timeline, None);
                self.device
                    .destroy_command_pool(*lock(&uq.command_pool), None);
            }
            // Its blocks go before the device; every image holding one of
            // its allocations is gone with its Arc to this owner.
            drop(lock(&self.allocator).take());
            for pipeline in self.pipelines.drain() {
                self.device.destroy_pipeline(pipeline, None);
            }
            self.frost_compute_pipelines.destroy(&self.device);
            self.frost_downsample_pipelines.destroy(&self.device);
            self.frost_downsample_subgroup_pipelines.destroy(&self.device);
            let chain_pipeline = std::mem::replace(
                &mut *lock(&self.frost_chain_pipeline),
                vk::Pipeline::null(),
            );
            self.device.destroy_pipeline(chain_pipeline, None);
            let sample_pipeline =
                std::mem::replace(&mut *lock(&self.sample_pipeline), vk::Pipeline::null());
            self.device.destroy_pipeline(sample_pipeline, None);
            self.device.destroy_pipeline_cache(self.pipeline_cache, None);
            for layered in lock(&self.layered_layouts).drain(..) {
                self.device.destroy_pipeline_layout(layered.layout, None);
                self.device
                    .destroy_descriptor_set_layout(layered.image_layout, None);
            }
            for (_, ycbcr) in lock(&self.ycbcr).drain(..) {
                self.device.destroy_pipeline_layout(ycbcr.layout, None);
                self.device
                    .destroy_descriptor_set_layout(ycbcr.image_layout, None);
                self.device.destroy_sampler(ycbcr.sampler, None);
                self.device
                    .destroy_sampler_ycbcr_conversion(ycbcr.conversion, None);
            }
            self.device
                .destroy_descriptor_pool(self.bindless_descriptor_pool, None);
            self.device
                .destroy_descriptor_pool(self.descriptor_pool, None);
            self.device.destroy_command_pool(self.command_pool, None);
            self.device
                .destroy_pipeline_layout(self.bindless_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.bindless_set_layout, None);
            for sampler in self.samplers {
                self.device.destroy_sampler(sampler, None);
            }
            for module in self.unique_modules.drain(..) {
                self.device.destroy_shader_module(module, None);
            }
            self.device
                .destroy_pipeline_layout(self.frost_compute_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.frost_compute_set_layout, None);
            self.device
                .destroy_pipeline_layout(self.sample_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.sample_set_layout, None);
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device
                .destroy_descriptor_set_layout(self.draws_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.image_layout, None);
            self.device.destroy_device(None);
        }
    }
}

fn is_tbdr_vendor(vendor_id: u32) -> bool {
    matches!(
        vendor_id,
        0x5143 // Qualcomm Adreno
        | 0x13B5 // ARM Mali
        | 0x1010 // Imagination PowerVR
        | 0x106B // Apple
        | 0x14E4 // Broadcom VideoCore
    )
}

fn fstat(fd: RawFd, what: &str) -> Result<libc::stat> {
    // SAFETY: fstat writes into a valid out-pointer for a live descriptor.
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(format!(
            "Stagecraft {what}: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(stat)
}

fn device_number(fd: RawFd) -> Result<libc::dev_t> {
    Ok(fstat(fd, "render node")?.st_rdev)
}

fn file_identity(fd: BorrowedFd<'_>) -> Result<(libc::dev_t, libc::ino_t)> {
    let stat = fstat(fd.as_raw_fd(), "DMA-BUF")?;
    Ok((stat.st_dev, stat.st_ino))
}

fn duplicate(fd: BorrowedFd<'_>) -> Result<OwnedFd> {
    fd.try_clone_to_owned()
        .map_err(|error| format!("Stagecraft could not duplicate a descriptor: {error}"))
}

/// What the allocator holds (`Gpu::memory_report`).
#[derive(Default)]
pub(super) struct MemoryReport {
    /// Each shared block as (bytes in use, block size).
    pub(super) blocks: Vec<(u64, u64)>,
    /// Images in memory of their own (`slice_image`): how many, and bytes.
    pub(super) own: (u64, u64),
    /// Bytes in use per image kind.
    pub(super) kinds: Vec<(String, u64)>,
}

/// The composer's GPU. Cloning shares it.
#[derive(Clone)]
pub(super) struct Gpu(pub(super) Arc<GpuInner>);

impl Gpu {
    /// Whether the GPU draws a native window from its layers (the layered
    /// programs); else the composer merges them into an image first.
    pub(super) fn layered(&self) -> bool {
        self.0.layered
    }

    /// Live device-local memory of the device by source
    /// (`MemoryLedger::device_local`); None when the driver gives no
    /// reports.
    pub(super) fn device_local_memory(&self) -> Option<Vec<(String, u64)>> {
        self.0.ledger.as_ref().map(|ledger| ledger.device_local())
    }

    /// The allocator's shared blocks as (bytes in use, block size), the
    /// images in memory of their own, and the bytes in use per image kind
    /// (`private_image`). Builds a report of
    /// every allocation: for the composer's log marks, never per frame.
    pub(super) fn memory_report(&self) -> MemoryReport {
        let Some(report) = lock(&self.0.allocator)
            .as_ref()
            .map(Allocator::generate_report)
        else {
            return MemoryReport::default();
        };
        let mut blocks = Vec::new();
        let mut own = (0, 0);
        for block in &report.blocks {
            let allocations = &report.allocations[block.allocations.clone()];
            // A dedicated block is exactly its one image.
            if let [allocation] = allocations
                && allocation.size == block.size
            {
                own.0 += 1;
                own.1 += block.size;
                continue;
            }
            let used = allocations.iter().map(|allocation| allocation.size).sum();
            blocks.push((used, block.size));
        }
        let mut kinds: Vec<(String, u64)> = Vec::new();
        for allocation in &report.allocations {
            match kinds.iter_mut().find(|(kind, _)| *kind == allocation.name) {
                Some((_, bytes)) => *bytes += allocation.size,
                None => kinds.push((allocation.name.clone(), allocation.size)),
            }
        }
        MemoryReport { blocks, own, kinds }
    }

    /// Opens the Vulkan device behind `render_node`, the DRM node the raster
    /// context renders with. The engine renders on it too: the instance and
    /// device add what Impeller requires, and the queue entry points the
    /// engine resolves take the shared queue lock.
    pub(super) fn new(render_node: BorrowedFd<'_>) -> Result<Self> {
        let device_number = device_number(render_node.as_raw_fd())?;
        // SAFETY: ash keeps the loaded library alive in the entry.
        let entry = unsafe { Entry::load() }
            .map_err(|error| format!("Stagecraft loader unavailable: {error}"))?;
        // SAFETY: a query on the live entry.
        let version = unsafe { entry.try_enumerate_instance_version() }
            .map_err(|e| vk_error("loader version", e))?
            .unwrap_or(vk::API_VERSION_1_0);
        if version < vk::API_VERSION_1_3 {
            return Err("Stagecraft needs Vulkan 1.3".into());
        }
        let app = vk::ApplicationInfo::default()
            .application_name(c"deniald Stagecraft")
            .api_version(vk::API_VERSION_1_3);
        // Impeller requires a surface and a window-system extension even
        // when it never presents; Wayland is the one deniald has.
        let mut layers: Vec<&'static CStr> = Vec::new();
        if std::env::var_os("DENIAL_VULKAN_VALIDATION").is_some() {
            layers.push(c"VK_LAYER_KHRONOS_validation");
        }
        let owner = DrmInstance::new(
            entry,
            device_number,
            &app,
            &[ash::khr::surface::NAME, ash::khr::wayland_surface::NAME],
            &layers,
        )
        .map_err(|e| vk_error("create instance", e))?;
        let instance = &owner.instance;
        let required = [
            ash::khr::external_memory_fd::NAME,
            ash::ext::external_memory_dma_buf::NAME,
            ash::ext::image_drm_format_modifier::NAME,
            ash::ext::queue_family_foreign::NAME,
            ash::khr::push_descriptor::NAME,
            ash::khr::external_semaphore_fd::NAME,
        ];
        // SAFETY: the instance is live.
        let physicals = unsafe { instance.enumerate_physical_devices() }
            .map_err(|e| vk_error("enumerate devices", e))?;
        let mut matched = None;
        for physical in physicals {
            // SAFETY: the device belongs to this instance.
            let extensions = unsafe { instance.enumerate_device_extension_properties(physical) }
                .unwrap_or_default();
            let Some(api_version) =
                drm_node_version(instance, physical, device_number, &extensions)
            else {
                continue;
            };
            if api_version < vk::API_VERSION_1_3
                || required.iter().any(|name| !has_extension(&extensions, name))
            {
                return Err(
                    "Vulkan composer GPU lacks Vulkan 1.3 or DMA-BUF, modifier, FOREIGN, \
                     push-descriptor or semaphore-fd support"
                        .into(),
                );
            }
            // SAFETY: a query on a device of this instance.
            let families =
                unsafe { instance.get_physical_device_queue_family_properties(physical) };
            // The engine runs graphics and compute work on the same queue.
            let wanted = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
            let Some(family) = families
                .iter()
                .position(|family| family.queue_count > 0 && family.queue_flags.contains(wanted))
            else {
                return Err("Stagecraft GPU has no graphics queue".into());
            };
            matched = Some((physical, family as u32, families, extensions));
            break;
        }
        let Some((physical, family, families, extensions)) = matched else {
            return Err("Stagecraft found no Vulkan device for the render node".into());
        };
        let mut device_extensions: Vec<&'static CStr> = required.to_vec();
        // Impeller enables what the hardware has of these and assumes the
        // embedder did the same.
        if !has_extension(&extensions, ash::khr::swapchain::NAME) {
            return Err("Vulkan shell needs VK_KHR_swapchain".into());
        }
        device_extensions.push(ash::khr::swapchain::NAME);
        let reports = has_extension(&extensions, ash::ext::device_memory_report::NAME);
        let global_priority = probe_global_priority_support(&extensions);
        let mut supported11 = vk::PhysicalDeviceVulkan11Features::default();
        let mut supported12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut supported13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut supported_reports = vk::PhysicalDeviceDeviceMemoryReportFeaturesEXT::default();
        let mut supported_global_priority_query =
            vk::PhysicalDeviceGlobalPriorityQueryFeaturesKHR::default();
        let mut supported = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut supported11)
            .push_next(&mut supported12)
            .push_next(&mut supported13);
        if reports {
            supported = supported.push_next(&mut supported_reports);
        }
        if global_priority.is_some_and(|gp| gp.query_extension) {
            supported = supported.push_next(&mut supported_global_priority_query);
        }
        let mut props12 = vk::PhysicalDeviceVulkan12Properties::default();
        let mut subgroup_props = vk::PhysicalDeviceSubgroupProperties::default();
        // SAFETY: queries on a Vulkan 1.3 device of this instance.
        let (memory, properties) = unsafe {
            instance.get_physical_device_features2(physical, &mut supported);
            let mut props2 = vk::PhysicalDeviceProperties2::default()
                .push_next(&mut props12)
                .push_next(&mut subgroup_props);
            instance.get_physical_device_properties2(physical, &mut props2);
            (
                instance.get_physical_device_memory_properties(physical),
                props2.properties,
            )
        };
        let base = supported.features;
        let high_global_priority_ext = global_priority.and_then(|gp| {
            let queried = if gp.query_extension
                && supported_global_priority_query.global_priority_query == vk::TRUE
            {
                // SAFETY: Vulkan 1.3 device advertising globalPriorityQuery.
                let count =
                    unsafe { instance.get_physical_device_queue_family_properties2_len(physical) };
                let mut priority_props =
                    vec![vk::QueueFamilyGlobalPriorityPropertiesKHR::default(); count];
                {
                    let mut family_props2: Vec<vk::QueueFamilyProperties2<'_>> = priority_props
                        .iter_mut()
                        .map(|props| vk::QueueFamilyProperties2::default().push_next(props))
                        .collect();
                    // SAFETY: `family_props2.len() == count` matches `_len` above.
                    unsafe {
                        instance.get_physical_device_queue_family_properties2(
                            physical,
                            &mut family_props2,
                        );
                    }
                }
                priority_props.get(family as usize).map(|props| {
                    let count = (props.priority_count as usize).min(props.priorities.len());
                    props.priorities[..count].to_vec()
                })
            } else {
                None
            };
            should_request_high_global_priority(queried.as_deref()).then_some(gp.extension)
        });
        let subgroup_quad = subgroup_props
            .supported_stages
            .contains(vk::ShaderStageFlags::COMPUTE)
            && subgroup_props
                .supported_operations
                .contains(vk::SubgroupFeatureFlags::QUAD)
            && subgroup_props.subgroup_size >= 4
            && subgroup_props.subgroup_size <= 256
            && subgroup_props.subgroup_size.is_power_of_two()
            && (256 % subgroup_props.subgroup_size == 0);
        let bindless_supported = supported12.descriptor_binding_sampled_image_update_after_bind
            == vk::TRUE
            && supported12.descriptor_binding_partially_bound == vk::TRUE
            && supported12.runtime_descriptor_array == vk::TRUE
            && supported12.shader_sampled_image_array_non_uniform_indexing == vk::TRUE
            && props12.max_per_stage_descriptor_update_after_bind_sampled_images >= BINDLESS_SLOTS
            && props12.max_descriptor_set_update_after_bind_sampled_images >= BINDLESS_SLOTS
            && props12.max_per_stage_descriptor_update_after_bind_samplers >= 2;
        let bindless_slots = if bindless_supported { BINDLESS_SLOTS } else { 0 };
        let timeline_semaphores = supported12.timeline_semaphore == vk::TRUE;
        let upload_choice = select_upload_queue_family(family, &families, timeline_semaphores);
        // The driver reports every memory object to the ledger, for the
        // log's memory breakdown (memory_ledger.rs). Turnip before Mesa
        // 26.3.0 reads a null BO when it reports lazily allocated memory,
        // which Impeller allocates, and crashes (#392).
        let broken_reports = props12.driver_id == vk::DriverId::MESA_TURNIP
            && properties.driver_version < vk::make_api_version(0, 26, 3, 0);
        let ledger =
            (reports && supported_reports.device_memory_report == vk::TRUE && !broken_reports)
                .then(|| Box::new(MemoryLedger::new(&memory)));
        if ledger.is_some() {
            device_extensions.push(ash::ext::device_memory_report::NAME);
        }
        let ycbcr_conversion = supported11.sampler_ycbcr_conversion == vk::TRUE;
        let ((device, device_extensions), priority_outcome) =
            create_device_with_global_priority_fallback(
                high_global_priority_ext,
                |priority_ext| {
                    let mut attempt_extensions = device_extensions.clone();
                    if let Some(ext) = priority_ext {
                        attempt_extensions.push(ext);
                    }
                    // Impeller's shaders demote fragments to helper invocations
                    // where the device can.
                    let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
                        .dynamic_rendering(true)
                        .synchronization2(true);
                    features13.shader_demote_to_helper_invocation =
                        supported13.shader_demote_to_helper_invocation;
                    let mut features12 = vk::PhysicalDeviceVulkan12Features::default()
                        .descriptor_binding_sampled_image_update_after_bind(bindless_supported)
                        .descriptor_binding_partially_bound(bindless_supported)
                        .runtime_descriptor_array(bindless_supported)
                        .shader_sampled_image_array_non_uniform_indexing(bindless_supported)
                        .timeline_semaphore(timeline_semaphores);
                    let mut features11 = vk::PhysicalDeviceVulkan11Features::default()
                        .uniform_and_storage_buffer16_bit_access(
                            supported11.uniform_and_storage_buffer16_bit_access == vk::TRUE,
                        )
                        .sampler_ycbcr_conversion(ycbcr_conversion);
                    let mut features = vk::PhysicalDeviceFeatures2::default().features(
                        vk::PhysicalDeviceFeatures::default()
                            .fill_mode_non_solid(base.fill_mode_non_solid == vk::TRUE)
                            .sampler_anisotropy(base.sampler_anisotropy == vk::TRUE)
                            .shader_sampled_image_array_dynamic_indexing(
                                base.shader_sampled_image_array_dynamic_indexing == vk::TRUE,
                            ),
                    );
                    let mut reports_feature =
                        vk::PhysicalDeviceDeviceMemoryReportFeaturesEXT::default()
                            .device_memory_report(true);
                    let mut reports_create = vk::DeviceDeviceMemoryReportCreateInfoEXT::default()
                        .pfn_user_callback(Some(memory_ledger::report))
                        .user_data(ledger.as_deref().map_or(std::ptr::null_mut(), |ledger| {
                            std::ptr::from_ref(ledger).cast_mut().cast()
                        }));
                    let one_priority = [1.0f32];
                    let two_priorities = [1.0f32, 0.5f32];
                    let upload_priority = [0.5f32];
                    let mut global_priority_info =
                        vk::DeviceQueueGlobalPriorityCreateInfoKHR::default()
                            .global_priority(vk::QueueGlobalPriorityKHR::HIGH);
                    let mut queue_infos = [vk::DeviceQueueCreateInfo::default(); 2];
                    let queue_info_count = match upload_choice {
                        Some(UploadQueueChoice::SameFamily { .. }) => {
                            queue_infos[0] = vk::DeviceQueueCreateInfo::default()
                                .queue_family_index(family)
                                .queue_priorities(&two_priorities);
                            1
                        }
                        Some(UploadQueueChoice::DedicatedFamily {
                            family: upload_family,
                        }) => {
                            queue_infos[0] = vk::DeviceQueueCreateInfo::default()
                                .queue_family_index(family)
                                .queue_priorities(&one_priority);
                            queue_infos[1] = vk::DeviceQueueCreateInfo::default()
                                .queue_family_index(upload_family)
                                .queue_priorities(&upload_priority);
                            2
                        }
                        None => {
                            queue_infos[0] = vk::DeviceQueueCreateInfo::default()
                                .queue_family_index(family)
                                .queue_priorities(&one_priority);
                            1
                        }
                    };
                    if priority_ext.is_some() {
                        queue_infos[0] = queue_infos[0].push_next(&mut global_priority_info);
                    }
                    let names: Vec<_> =
                        attempt_extensions.iter().map(|name| name.as_ptr()).collect();
                    let mut create = vk::DeviceCreateInfo::default()
                        .queue_create_infos(&queue_infos[..queue_info_count])
                        .enabled_extension_names(&names)
                        .push_next(&mut features13)
                        .push_next(&mut features12)
                        .push_next(&mut features11)
                        .push_next(&mut features);
                    if ledger.is_some() {
                        create = create
                            .push_next(&mut reports_feature)
                            .push_next(&mut reports_create);
                    }
                    // SAFETY: extensions and features were checked above.
                    let device = unsafe { instance.create_device(physical, &create, None) }?;
                    Ok((device, attempt_extensions))
                },
            )
            .map_err(|e| vk_error("create device", e))?;
        match priority_outcome {
            GlobalPriorityOutcome::HighGranted(ext) => {
                tracing::info!(
                    extension = %ext.to_string_lossy(),
                    family,
                    "Stagecraft graphics queue using HIGH global priority"
                );
            }
            GlobalPriorityOutcome::FallbackNotPermitted(ext) => {
                tracing::warn!(
                    extension = %ext.to_string_lossy(),
                    family,
                    "Stagecraft HIGH global priority not permitted; falling back to default MEDIUM priority"
                );
            }
            GlobalPriorityOutcome::DefaultMedium => {}
        }
        // SAFETY: queries with validated families and queue indices.
        let queue = unsafe { device.get_device_queue(family, 0) };
        let upload_queue_init = upload_choice.map(|choice| {
            let (upload_family, queue_index, cross_family) = match choice {
                UploadQueueChoice::SameFamily { family: f } => (f, 1u32, false),
                UploadQueueChoice::DedicatedFamily { family: f } => (f, 0u32, true),
            };
            // SAFETY: validated above when constructing `queue_infos`.
            let vk_queue = unsafe { device.get_device_queue(upload_family, queue_index) };
            (vk_queue, upload_family, cross_family)
        });
        let limits = properties.limits;
        if let Err(error) = shell_queue::install(&owner.entry, instance.handle()) {
            // SAFETY: nothing was created from the device yet.
            unsafe { device.destroy_device(None) };
            return Err(error);
        }
        let mut inner = GpuInner {
            ledger,
            device_extensions,
            memory_fd: ash::khr::external_memory_fd::Device::new(instance, &device),
            semaphore_fd: ash::khr::external_semaphore_fd::Device::new(instance, &device),
            push: ash::khr::push_descriptor::Device::new(instance, &device),
            vulkan: owner,
            physical,
            device,
            queue,
            family,
            memory,
            max_storage_range: u64::from(limits.max_storage_buffer_range),
            max_image_2d: limits.max_image_dimension2_d,
            max_framebuffer: (limits.max_framebuffer_width, limits.max_framebuffer_height),
            layered: limits
                .max_vertex_output_components
                .min(limits.max_fragment_input_components)
                >= LAYERED_COMPONENTS,
            tbdr: is_tbdr_vendor(properties.vendor_id),
            #[cfg(test)]
            tbdr_override: std::sync::atomic::AtomicBool::new(is_tbdr_vendor(properties.vendor_id)),
            timing: (std::env::var_os("DENIAL_COMPOSER_GPU_TIMING").is_some()
                && limits.timestamp_compute_and_graphics == vk::TRUE)
                .then_some(limits.timestamp_period),
            draws_layout: vk::DescriptorSetLayout::null(),
            image_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            bindless_slots,
            bindless_set_layout: vk::DescriptorSetLayout::null(),
            bindless_layout: vk::PipelineLayout::null(),
            bindless_descriptor_pool: vk::DescriptorPool::null(),
            upload_queue: None,
            frost_compute_set_layout: vk::DescriptorSetLayout::null(),
            frost_compute_layout: vk::PipelineLayout::null(),
            frost_compute_module: vk::ShaderModule::null(),
            frost_downsample_module: vk::ShaderModule::null(),
            frost_downsample_subgroup_module: vk::ShaderModule::null(),
            frost_chain_module: vk::ShaderModule::null(),
            subgroup_quad,
            frost_compute_pipelines: FrostComputeVariants::new(),
            frost_downsample_pipelines: FrostComputeVariants::new(),
            frost_downsample_subgroup_pipelines: FrostComputeVariants::new(),
            frost_chain_pipeline: Arc::new(Mutex::new(vk::Pipeline::null())),
            sample_set_layout: vk::DescriptorSetLayout::null(),
            sample_layout: vk::PipelineLayout::null(),
            sample_module: vk::ShaderModule::null(),
            sample_pipeline: Arc::new(Mutex::new(vk::Pipeline::null())),
            modules: [(vk::ShaderModule::null(), vk::ShaderModule::null()); Program::ALL.len()],
            unique_modules: Vec::new(),
            samplers: [vk::Sampler::null(); 2],
            command_pool: vk::CommandPool::null(),
            descriptor_pool: vk::DescriptorPool::null(),
            pipeline_cache: vk::PipelineCache::null(),
            pipeline_cache_path: pipeline_cache_path(&properties),
            pipelines: PipelineStore::new(),
            warmed_formats: Mutex::new(Vec::new()),
            ycbcr_conversion,
            #[cfg(test)]
            force_planes: Default::default(),
            ycbcr: Mutex::new(Vec::new()),
            layered_layouts: Mutex::new(Vec::new()),
            modifiers: Mutex::new(FastHashMap::default()),
            extents: Mutex::new(FastHashMap::default()),
            allocator: Mutex::new(None),
            last_shell_queue_gen: AtomicU64::new(shell_queue::generation()),
            transfer_pool: Mutex::new(Vec::new()),
        };
        // From here on, Drop destroys whatever was created (null handles are
        // ignored by vkDestroy*).
        inner.create_objects(upload_queue_init)?;
        {
            let builder = PipelineBuilder {
                device: inner.device.clone(),
                cache: inner.pipeline_cache,
                modules: inner.modules,
            };
            let instance = &inner.vulkan.instance;
            // A saved pipeline's format must still be one this GPU draws to.
            let usable = |entry: PipelineEntry| {
                let mut needs = vk::FormatFeatureFlags::COLOR_ATTACHMENT;
                if entry.program.blends() {
                    needs |= vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
                }
                // SAFETY: a core format on the instance's own physical device.
                unsafe { instance.get_physical_device_format_properties(physical, entry.format) }
                    .optimal_tiling_features
                    .contains(needs)
            };
            let layouts = [inner.layout, inner.bindless_layout];
            let mut compute_warmup_specs = vec![
                (
                    Arc::clone(&inner.frost_compute_pipelines.plain),
                    inner.frost_compute_layout,
                    inner.frost_compute_module,
                    Some(0u32),
                    "frost compute pipeline (plain)",
                ),
                (
                    Arc::clone(&inner.frost_compute_pipelines.clamp_opaque),
                    inner.frost_compute_layout,
                    inner.frost_compute_module,
                    Some(5u32),
                    "frost compute pipeline (clamp+opaque)",
                ),
                (
                    Arc::clone(&inner.frost_compute_pipelines.dynamic),
                    inner.frost_compute_layout,
                    inner.frost_compute_module,
                    None,
                    "frost compute pipeline (dynamic)",
                ),
                (
                    Arc::clone(&inner.frost_downsample_pipelines.plain),
                    inner.frost_compute_layout,
                    inner.frost_downsample_module,
                    Some(0u32),
                    "frost downsample compute pipeline (plain)",
                ),
                (
                    Arc::clone(&inner.frost_downsample_pipelines.clamp_opaque),
                    inner.frost_compute_layout,
                    inner.frost_downsample_module,
                    Some(5u32),
                    "frost downsample compute pipeline (clamp+opaque)",
                ),
                (
                    Arc::clone(&inner.frost_downsample_pipelines.clamp_strip_opaque),
                    inner.frost_compute_layout,
                    inner.frost_downsample_module,
                    Some(7u32),
                    "frost downsample compute pipeline (clamp+strip+opaque)",
                ),
                (
                    Arc::clone(&inner.frost_downsample_pipelines.dynamic),
                    inner.frost_compute_layout,
                    inner.frost_downsample_module,
                    None,
                    "frost downsample compute pipeline (dynamic)",
                ),
                (
                    Arc::clone(&inner.frost_chain_pipeline),
                    inner.frost_compute_layout,
                    inner.frost_chain_module,
                    None,
                    "frost chain compute pipeline",
                ),
                (
                    Arc::clone(&inner.sample_pipeline),
                    inner.sample_layout,
                    inner.sample_module,
                    None,
                    "backdrop sample pipeline",
                ),
            ];
            if inner.subgroup_quad {
                compute_warmup_specs.push((
                    Arc::clone(&inner.frost_downsample_subgroup_pipelines.plain),
                    inner.frost_compute_layout,
                    inner.frost_downsample_subgroup_module,
                    Some(0u32),
                    "frost subgroup downsample pipeline (plain)",
                ));
                compute_warmup_specs.push((
                    Arc::clone(&inner.frost_downsample_subgroup_pipelines.clamp_opaque),
                    inner.frost_compute_layout,
                    inner.frost_downsample_subgroup_module,
                    Some(5u32),
                    "frost subgroup downsample pipeline (clamp+opaque)",
                ));
                compute_warmup_specs.push((
                    Arc::clone(&inner.frost_downsample_subgroup_pipelines.clamp_strip_opaque),
                    inner.frost_compute_layout,
                    inner.frost_downsample_subgroup_module,
                    Some(7u32),
                    "frost subgroup downsample pipeline (clamp+strip+opaque)",
                ));
            }
            let compute_warmups = compute_warmup_specs
                .into_iter()
                .filter(|(_, layout, module, _, _)| {
                    *layout != vk::PipelineLayout::null() && *module != vk::ShaderModule::null()
                })
                .map(|(slot, layout, module, specialization_flags, label)| ComputeWarmup {
                    slot,
                    layout,
                    module,
                    specialization_flags,
                    label,
                })
                .collect();
            // The conversions the list's pipelines sample through, those this
            // GPU still has: the layouts below are theirs.
            let list = pipeline_list_path(&properties);
            for key in list.as_deref().map(listed_conversions).unwrap_or_default() {
                let supported = inner.ycbcr_conversion
                    && query_modifiers(instance, physical, key.format)
                        .iter()
                        .any(|modifier| key.supported(modifier.features));
                if supported && let Err(error) = inner.ycbcr(key) {
                    tracing::warn!(?key, %error, "Stagecraft could not make a listed conversion");
                }
            }
            inner.pipelines.start(
                builder,
                layouts,
                list,
                inner.pipeline_cache_path.clone(),
                compute_warmups,
                usable,
            );
        }
        // Slices use dedicated allocations, so shared blocks hold only small
        // private images (frost tiles, placeholders, SHM uploads): start at
        // 4 MiB and double up to 32 MiB when needed.
        inner.allocator = Mutex::new(Some(
            Allocator::new(&AllocatorCreateDesc {
                instance: inner.vulkan.instance.clone(),
                device: inner.device.clone(),
                physical_device: physical,
                debug_settings: Default::default(),
                buffer_device_address: false,
                allocation_sizes: AllocationSizes::new(4 << 20, 4 << 20)
                    .with_max_device_memblock_size(32 << 20),
            })
            .map_err(|e| format!("Stagecraft allocator: {e}"))?,
        ));
        tracing::info!(
            device = %properties.device_name_as_c_str().map(|name| name.to_string_lossy()).unwrap_or_default(),
            drm_major = libc::major(device_number),
            drm_minor = libc::minor(device_number),
            family,
            bindless_slots = inner.bindless_slots,
            subgroup_quad = inner.subgroup_quad,
            subgroup_size = subgroup_props.subgroup_size,
            async_upload_queue = inner.upload_queue.is_some(),
            upload_family = inner.upload_queue.as_ref().map(|u| u.family),
            upload_cross_family = inner.upload_queue.as_ref().is_some_and(|u| u.cross_family),
            timeline_semaphores,
            global_priority = priority_outcome.label(),
            "Stagecraft initialized; the shell renders with Vulkan"
        );
        Ok(Self(Arc::new(inner)))
    }

    pub(super) fn bindless_slots(&self) -> u32 {
        self.0.bindless_slots
    }

    #[cfg(test)]
    pub(super) fn has_async_upload_queue(&self) -> bool {
        self.0.upload_queue.is_some()
    }

    /// The device's graphics pipelines. Tests only.
    #[cfg(test)]
    pub(super) fn pipelines(&self) -> &PipelineStore {
        &self.0.pipelines
    }

    /// Blocks until the shared queue is idle. Failure paths only.
    pub(super) fn wait_queue_idle(&self) {
        let _queue = shell_queue::lock();
        // SAFETY: the queue is used behind the shared lock.
        if let Err(error) = unsafe { self.0.device.queue_wait_idle(self.0.queue) } {
            tracing::error!(%error, "could not wait for Stagecraft's queue");
        }
    }

    /// Waits up to `timeout` for `fence` (owned by a `Frame` on this device)
    /// to signal. Returns `Ok(true)` when signalled, `Ok(false)` on timeout.
    #[allow(dead_code)]
    pub(super) fn wait_fence(&self, fence: vk::Fence, timeout: std::time::Duration) -> Result<bool> {
        let timeout_ns = timeout.as_nanos().min(u64::MAX as u128) as u64;
        // SAFETY: `fence` belongs to this device and remains live while the
        // frame pool owns it.
        match unsafe { self.0.device.wait_for_fences(&[fence], true, timeout_ns) } {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(error) => Err(vk_error("wait frame fence", error)),
        }
    }

    /// The device as the engine's Vulkan renderer takes it.
    pub(super) fn shell_device(&self) -> ShellDevice {
        let gpu = &self.0;
        ShellDevice {
            version: vk::API_VERSION_1_3,
            instance: gpu.vulkan.instance.handle(),
            physical: gpu.physical,
            device: gpu.device.handle(),
            family: gpu.family,
            queue: gpu.queue,
            instance_extensions: gpu.vulkan.extensions.clone(),
            device_extensions: gpu.device_extensions.clone(),
        }
    }
}

/// What the engine's Vulkan renderer runs on: the composer's own instance,
/// device and queue. The engine resolves procedures through
/// `shell_queue::instance_proc`.
#[derive(Clone)]
pub struct ShellDevice {
    pub version: u32,
    pub instance: vk::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: vk::Device,
    pub family: u32,
    pub queue: vk::Queue,
    pub instance_extensions: Vec<&'static CStr>,
    pub device_extensions: Vec<&'static CStr>,
}

impl GpuInner {
    /// Creates an image push-descriptor set layout (optionally with an
    /// immutable sampler at binding 0) and the pipeline layout pairing it with
    /// `self.draws_layout` and the shared push-constant range.
    ///
    /// # Safety
    /// `self.device` and `self.draws_layout` are live.
    unsafe fn create_image_pipeline_layout(
        &self,
        immutable: ImmutableSamplers<'_>,
    ) -> std::result::Result<(vk::DescriptorSetLayout, vk::PipelineLayout), vk::Result> {
        let d = &self.device;
        let bindings = image_bindings(immutable);
        // SAFETY: upheld by caller.
        unsafe {
            let image_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default()
                    .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                    .bindings(&bindings),
                None,
            )?;
            let sets = [self.draws_layout, image_layout];
            let constants = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                .size(std::mem::size_of::<BlurPass>() as u32)];
            match d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&sets)
                    .push_constant_ranges(&constants),
                None,
            ) {
                Ok(layout) => Ok((image_layout, layout)),
                Err(err) => {
                    d.destroy_descriptor_set_layout(image_layout, None);
                    Err(err)
                }
            }
        }
    }

    /// Temporarily imports a sync_file `fd` into `semaphore` and returns the
    /// submit info that waits on it across all commands.
    ///
    /// # Safety
    /// `semaphore` belongs to `self.device` and is not currently in use.
    unsafe fn import_wait_semaphore(
        &self,
        semaphore: vk::Semaphore,
        fd: OwnedFd,
        what: &str,
    ) -> Result<vk::SemaphoreSubmitInfo<'static>> {
        // SAFETY: upheld by caller; a temporary import consumes the fd on success.
        unsafe {
            self.semaphore_fd.import_semaphore_fd(
                &vk::ImportSemaphoreFdInfoKHR::default()
                    .semaphore(semaphore)
                    .flags(vk::SemaphoreImportFlags::TEMPORARY)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                    .fd(fd.as_raw_fd()),
            )
        }
        .map_err(|e| vk_error(what, e))?;
        let _ = fd.into_raw_fd();
        Ok(vk::SemaphoreSubmitInfo::default()
            .semaphore(semaphore)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS))
    }

    fn create_objects(
        &mut self,
        upload_queue_init: Option<(vk::Queue, u32, bool)>,
    ) -> Result<()> {
        let stages = vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
        // Draws, glass records, clips, path clip edges, direct-draw shapes,
        // gradient stops, direct-draw textured quads, client color grades,
        // per-instance bindless texture slot indices.
        let draws: [_; 9] = std::array::from_fn(|binding| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(stages)
        });
        let code = |bytes: &[u8]| -> Vec<u32> {
            bytes
                .chunks_exact(4)
                .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                .collect()
        };
        // SAFETY: valid create infos on the live device; results are stored
        // in self, which destroys them.
        unsafe {
            self.draws_layout = self
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&draws),
                    None,
                )
                .map_err(|e| vk_error("draw set layout", e))?;
            let (image_layout, layout) = self
                .create_image_pipeline_layout(ImmutableSamplers::default())
                .map_err(|e| vk_error("pipeline layout", e))?;
            self.image_layout = image_layout;
            self.layout = layout;
            let compute_bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            self.frost_compute_set_layout = self
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default()
                        .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                        .bindings(&compute_bindings),
                    None,
                )
                .map_err(|e| vk_error("frost compute set layout", e))?;
            let compute_sets = [self.frost_compute_set_layout];
            let compute_constants = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .size(std::mem::size_of::<FrostChainPass>() as u32)];
            self.frost_compute_layout = self
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&compute_sets)
                        .push_constant_ranges(&compute_constants),
                    None,
                )
                .map_err(|e| vk_error("frost compute pipeline layout", e))?;
            let sample_bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            self.sample_set_layout = self
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default()
                        .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                        .bindings(&sample_bindings),
                    None,
                )
                .map_err(|e| vk_error("backdrop sample set layout", e))?;
            let sample_sets = [self.sample_set_layout];
            let sample_constants = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .size(std::mem::size_of::<SamplePass>() as u32)];
            self.sample_layout = self
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&sample_sets)
                        .push_constant_ranges(&sample_constants),
                    None,
                )
                .map_err(|e| vk_error("backdrop sample pipeline layout", e))?;
            let d = &self.device;
            for (index, filter) in [vk::Filter::NEAREST, vk::Filter::LINEAR]
                .into_iter()
                .enumerate()
            {
                self.samplers[index] = d
                    .create_sampler(&sampler_info(filter), None)
                    .map_err(|e| vk_error("sampler", e))?;
            }
            if self.bindless_slots > 0 {
                let nearest_sampler = [self.samplers[0]];
                let linear_sampler = [self.samplers[1]];
                let bindless_bindings = [
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(0)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .descriptor_count(self.bindless_slots)
                        .stage_flags(vk::ShaderStageFlags::FRAGMENT),
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(1)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                        .immutable_samplers(&nearest_sampler),
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(2)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                        .immutable_samplers(&linear_sampler),
                ];
                let binding_flags = [
                    vk::DescriptorBindingFlags::PARTIALLY_BOUND
                        | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND,
                    vk::DescriptorBindingFlags::empty(),
                    vk::DescriptorBindingFlags::empty(),
                ];
                let mut flags_info = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default()
                    .binding_flags(&binding_flags);
                self.bindless_set_layout = d
                    .create_descriptor_set_layout(
                        &vk::DescriptorSetLayoutCreateInfo::default()
                            .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
                            .bindings(&bindless_bindings)
                            .push_next(&mut flags_info),
                        None,
                    )
                    .map_err(|e| vk_error("bindless set layout", e))?;
                let bindless_sets = [self.draws_layout, self.bindless_set_layout];
                let constants = [vk::PushConstantRange::default()
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                    .size(std::mem::size_of::<BlurPass>() as u32)];
                self.bindless_layout = d
                    .create_pipeline_layout(
                        &vk::PipelineLayoutCreateInfo::default()
                            .set_layouts(&bindless_sets)
                            .push_constant_ranges(&constants),
                        None,
                    )
                    .map_err(|e| vk_error("bindless pipeline layout", e))?;
                let bindless_pool_sizes = [
                    vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::SAMPLED_IMAGE)
                        .descriptor_count(self.bindless_slots * MAX_FRAMES as u32),
                    vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::SAMPLER)
                        .descriptor_count(2 * MAX_FRAMES as u32),
                ];
                self.bindless_descriptor_pool = d
                    .create_descriptor_pool(
                        &vk::DescriptorPoolCreateInfo::default()
                            .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
                            .max_sets(MAX_FRAMES as u32)
                            .pool_sizes(&bindless_pool_sizes),
                        None,
                    )
                    .map_err(|e| vk_error("bindless descriptor pool", e))?;
            }
            let unique = &mut self.unique_modules;
            let mut by_name: FastHashMap<&'static str, vk::ShaderModule> = FastHashMap::default();
            let mut module = |name: &'static str, bytes: &'static [u8]| -> Result<vk::ShaderModule> {
                if let Some(&existing) = by_name.get(name) {
                    return Ok(existing);
                }
                let created = d
                    .create_shader_module(
                        &vk::ShaderModuleCreateInfo::default().code(&code(bytes)),
                        None,
                    )
                    .map_err(|e| vk_error("shader", e))?;
                by_name.insert(name, created);
                unique.push(created);
                Ok(created)
            };
            for program in Program::ALL {
                if program.is_bindless() && self.bindless_slots == 0 {
                    continue;
                }
                let spec = program.spec();
                let v = module(spec.vert_name, spec.vert_spv)?;
                let f = module(spec.frag_name, spec.frag_spv)?;
                self.modules[program as usize] = (v, f);
            }
            self.frost_compute_module = module("frost_fused.comp", FROST_FUSED_SPV)?;
            self.frost_downsample_module = module("frost_downsample.comp", FROST_DOWNSAMPLE_SPV)?;
            if self.subgroup_quad {
                self.frost_downsample_subgroup_module = module(
                    "frost_downsample_subgroup.comp",
                    FROST_DOWNSAMPLE_SUBGROUP_SPV,
                )?;
            }
            self.frost_chain_module = module("frost_chain.comp", FROST_CHAIN_SPV)?;
            self.sample_module = module("backdrop_sample.comp", BACKDROP_SAMPLE_SPV)?;
            self.command_pool = d
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                        .queue_family_index(self.family),
                    None,
                )
                .map_err(|e| vk_error("command pool", e))?;
            let sizes = [vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(9 * MAX_FRAMES as u32)];
            self.descriptor_pool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(MAX_FRAMES as u32)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(|e| vk_error("descriptor pool", e))?;
            if let Some((upload_vk_queue, upload_family, cross_family)) = upload_queue_init {
                let upload_pool = d
                    .create_command_pool(
                        &vk::CommandPoolCreateInfo::default()
                            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                            .queue_family_index(upload_family),
                        None,
                    )
                    .map_err(|e| vk_error("upload command pool", e))?;
                let mut timeline_type = vk::SemaphoreTypeCreateInfo::default()
                    .semaphore_type(vk::SemaphoreType::TIMELINE)
                    .initial_value(0);
                let timeline_info = vk::SemaphoreCreateInfo::default().push_next(&mut timeline_type);
                let upload_timeline = match d.create_semaphore(&timeline_info, None) {
                    Ok(sem) => sem,
                    Err(e) => {
                        d.destroy_command_pool(upload_pool, None);
                        return Err(vk_error("upload timeline semaphore", e));
                    }
                };
                let graphics_timeline = match d.create_semaphore(&timeline_info, None) {
                    Ok(sem) => sem,
                    Err(e) => {
                        d.destroy_semaphore(upload_timeline, None);
                        d.destroy_command_pool(upload_pool, None);
                        return Err(vk_error("graphics timeline semaphore", e));
                    }
                };
                self.upload_queue = Some(UploadQueue {
                    queue: upload_vk_queue,
                    family: upload_family,
                    cross_family,
                    command_pool: Mutex::new(upload_pool),
                    upload_timeline,
                    upload_counter: TimelineCounter::new(),
                    graphics_timeline,
                    graphics_counter: TimelineCounter::new(),
                    submit_lock: Mutex::new(()),
                });
            }
            let initial_cache = self
                .pipeline_cache_path
                .as_deref()
                .and_then(|path| std::fs::read(path).ok())
                .filter(|bytes| !bytes.is_empty());
            self.pipeline_cache = match initial_cache.as_deref() {
                Some(bytes) => d
                    .create_pipeline_cache(
                        &vk::PipelineCacheCreateInfo::default().initial_data(bytes),
                        None,
                    )
                    .or_else(|_| {
                        d.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None)
                    }),
                None => d.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None),
            }
            .map_err(|e| vk_error("pipeline cache", e))?;
        }
        Ok(())
    }

    pub(super) fn pipeline(&self, program: Program, format: vk::Format) -> Result<vk::Pipeline> {
        self.pipelines.get(PipelineKey {
            program,
            format,
            layout: self.program_layout(program),
            features: FEATURES_ALL,
        })
    }

    /// Queues core unspecialized (`FEATURES_ALL`) desktop graphics pipelines
    /// for `format` onto `stagecraft-pso` once per output target format so
    /// first app opens and glass surfaces do not stall `io.flutter.rast` on
    /// cold sessions or after driver/shader updates.
    pub(super) fn warm_target_format(&self, format: vk::Format) {
        {
            let mut warmed = lock(&self.warmed_formats);
            if warmed.contains(&format) {
                return;
            }
            warmed.push(format);
        }
        const CORE_SHARED: [Program; 17] = [
            Program::SliceSimple,
            Program::SliceSimpleOpaque,
            Program::SliceSimpleBatch,
            Program::ComposeSingle,
            Program::ComposeLayered,
            Program::Glass,
            Program::GlassFlat,
            Program::GlassFlatOpaque,
            Program::WindowGlass,
            Program::WindowGlassFlat,
            Program::Shape,
            Program::ShapeRect,
            Program::ShapeRectOpaque,
            Program::ShapeSimple,
            Program::ShapeSimpleClipped,
            Program::ShapeLinearClipped,
            Program::ShapePath,
        ];
        const CORE_BINDLESS: [Program; 5] = [
            Program::SliceSimpleBatchBindless,
            Program::DirectTexBindless,
            Program::DirectTexImageBindless,
            Program::DirectTexImageBindlessOpaque,
            Program::DirectTexGlyphBindless,
        ];
        const CORE_FALLBACK_TEX: [Program; 4] = [
            Program::DirectTex,
            Program::DirectTexImage,
            Program::DirectTexImageOpaque,
            Program::DirectTexGlyph,
        ];
        let mut keys = Vec::with_capacity(CORE_SHARED.len() + CORE_BINDLESS.len());
        let extra: &[Program] = if self.bindless_slots > 0 {
            &CORE_BINDLESS
        } else {
            &CORE_FALLBACK_TEX
        };
        for &program in CORE_SHARED.iter().chain(extra.iter()) {
            let layout = self.program_layout(program);
            if layout == vk::PipelineLayout::null() {
                continue;
            }
            keys.push(PipelineKey {
                program,
                format,
                layout,
                features: FEATURES_ALL,
            });
        }
        self.pipelines.warm_keys(keys);
    }

    /// The pipeline of `program` on `layout` specialized for draws that need
    /// `features` (`record::Draw::features`), when it is built. None means
    /// draw with the unspecialized pipeline, which draws them the same: the
    /// set compiles on the compile thread meanwhile, or nothing can be left
    /// out of the program.
    pub(super) fn specialized(
        &self,
        program: Program,
        format: vk::Format,
        layout: vk::PipelineLayout,
        features: u32,
    ) -> Option<vk::Pipeline> {
        let features = program.feature_set(features);
        if features == FEATURES_ALL {
            return None;
        }
        self.pipelines.ready(PipelineKey {
            program,
            format,
            layout,
            features,
        })
    }

    /// The layout `program`'s pipelines take when they sample no YCbCr image.
    fn program_layout(&self, program: Program) -> vk::PipelineLayout {
        if program.is_bindless() {
            self.bindless_layout
        } else {
            self.layout
        }
    }

    /// Lazily creates a compute pipeline into `slot` if `stagecraft-pso` has
    /// not precompiled it yet.
    fn get_or_create_compute_pipeline(
        &self,
        slot: &Mutex<vk::Pipeline>,
        layout: vk::PipelineLayout,
        module: vk::ShaderModule,
        specialization_flags: Option<u32>,
        label: &'static str,
    ) -> Result<vk::Pipeline> {
        let (pipeline, compiled) = get_or_build_compute_pipeline(
            &self.device,
            self.pipeline_cache,
            slot,
            layout,
            module,
            specialization_flags,
            label,
        )?;
        if compiled {
            self.pipelines.note_cache_compiled();
        }
        Ok(pipeline)
    }

    /// Compute pipeline for the fused LDS frost shader (`frost_fused.comp`),
    /// specialized on `kFrostFlags` for hot flag combinations.
    pub(super) fn frost_compute_pipeline(&self, flags: u32) -> Result<vk::Pipeline> {
        let (slot, spec) = self.frost_compute_pipelines.slot_for(flags);
        self.get_or_create_compute_pipeline(
            slot,
            self.frost_compute_layout,
            self.frost_compute_module,
            spec,
            "frost compute pipeline",
        )
    }

    /// Compute pipeline for the zero-apron compute downsample shader
    /// (`frost_downsample.comp`), specialized on `kFrostFlags`.
    pub(super) fn frost_downsample_pipeline(&self, flags: u32) -> Result<vk::Pipeline> {
        let (slot, spec) = self.frost_downsample_pipelines.slot_for(flags);
        self.get_or_create_compute_pipeline(
            slot,
            self.frost_compute_layout,
            self.frost_downsample_module,
            spec,
            "frost downsample compute pipeline",
        )
    }

    /// Compute pipeline for the subgroup-cooperative zero-apron compute
    /// downsample shader (`frost_downsample_subgroup.comp`), specialized on
    /// `kFrostFlags`. Caller must check `self.subgroup_quad`.
    pub(super) fn frost_downsample_subgroup_pipeline(&self, flags: u32) -> Result<vk::Pipeline> {
        let (slot, spec) = self.frost_downsample_subgroup_pipelines.slot_for(flags);
        self.get_or_create_compute_pipeline(
            slot,
            self.frost_compute_layout,
            self.frost_downsample_subgroup_module,
            spec,
            "frost subgroup downsample pipeline",
        )
    }

    /// Compute pipeline for stacked frost-to-frost chaining (`frost_chain.comp`).
    pub(super) fn frost_chain_pipeline(&self) -> Result<vk::Pipeline> {
        self.get_or_create_compute_pipeline(
            &self.frost_chain_pipeline,
            self.frost_compute_layout,
            self.frost_chain_module,
            None,
            "frost chain compute pipeline",
        )
    }

    /// Backdrop sample compute pipeline (`backdrop_sample.comp`).
    pub(super) fn sample_pipeline(&self) -> Result<vk::Pipeline> {
        self.get_or_create_compute_pipeline(
            &self.sample_pipeline,
            self.sample_layout,
            self.sample_module,
            None,
            "backdrop sample pipeline",
        )
    }

    /// The pipeline layout that samples `image` at binding 0: through its
    /// YCbCr conversion when it has one.
    pub(super) fn layout_for(&self, image: &Image) -> vk::PipelineLayout {
        image.ycbcr.map_or(self.layout, |ycbcr| ycbcr.layout)
    }

    /// `layout_for` a draw that samples `layers` beside `image`, each YCbCr
    /// one through its own conversion.
    fn layered_layout(&self, image: &Image, layers: &Layers) -> Result<vk::PipelineLayout> {
        if layers.iter().all(|layer| layer.ycbcr.is_none()) {
            return Ok(self.layout_for(image));
        }
        let conversion = |image: &Image| {
            image
                .ycbcr
                .map_or(vk::Sampler::null(), |ycbcr| ycbcr.sampler)
        };
        let samplers: [vk::Sampler; 1 + LAYERS] = std::array::from_fn(|slot| match slot {
            0 => conversion(image),
            _ => conversion(&layers[slot - 1]),
        });
        let mut made = lock(&self.layered_layouts);
        if let Some(own) = made.iter().find(|own| own.samplers == samplers) {
            return Ok(own.layout);
        }
        // One binding's samplers are all immutable or none: its RGB layers
        // take the linear one, which reads a texel's centre as the nearest.
        let further: [vk::Sampler; LAYERS] = std::array::from_fn(|layer| {
            match samplers[1 + layer] {
                sampler if sampler == vk::Sampler::null() => self.samplers[1],
                sampler => sampler,
            }
        });
        // SAFETY: the samplers live as long as the device.
        let (image_layout, layout) = unsafe {
            self.create_image_pipeline_layout(ImmutableSamplers {
                image: image.ycbcr.is_some().then_some(&samplers[..1]),
                layers: Some(&further),
            })
        }
        .map_err(|error| vk_error("layered YCbCr layout", error))?;
        made.push(LayeredLayout {
            samplers,
            image_layout,
            layout,
        });
        Ok(layout)
    }

    fn pipeline_in(
        &self,
        program: Program,
        format: vk::Format,
        layout: vk::PipelineLayout,
    ) -> Result<vk::Pipeline> {
        self.pipelines.get(PipelineKey {
            program,
            format,
            layout,
            features: FEATURES_ALL,
        })
    }

    /// The conversion of `key`, made on first use.
    fn ycbcr(&self, key: YcbcrKey) -> Result<Ycbcr> {
        let mut made = lock(&self.ycbcr);
        if let Some((_, ycbcr)) = made.iter().find(|(own, _)| *own == key) {
            return Ok(*ycbcr);
        }
        let d = &self.device;
        let create = vk::SamplerYcbcrConversionCreateInfo::default()
            .format(key.format)
            .ycbcr_model(key.model)
            .ycbcr_range(key.range)
            .components(if key.swapped {
                vk::ComponentMapping::default()
                    .r(vk::ComponentSwizzle::B)
                    .b(vk::ComponentSwizzle::R)
            } else {
                vk::ComponentMapping::default()
            })
            .x_chroma_offset(key.x_offset)
            .y_chroma_offset(key.y_offset)
            .chroma_filter(key.filter)
            .force_explicit_reconstruction(false);
        let mut ycbcr = Ycbcr {
            conversion: vk::SamplerYcbcrConversion::null(),
            sampler: vk::Sampler::null(),
            image_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
        };
        // SAFETY: valid create infos on the live device; whatever was made
        // is destroyed below on failure, else with the device.
        let made_all = unsafe {
            (|| -> std::result::Result<(), vk::Result> {
                ycbcr.conversion = d.create_sampler_ycbcr_conversion(&create, None)?;
                let mut info =
                    vk::SamplerYcbcrConversionInfo::default().conversion(ycbcr.conversion);
                ycbcr.sampler =
                    d.create_sampler(&sampler_info(key.filter).push_next(&mut info), None)?;
                let samplers = [ycbcr.sampler];
                let (image_layout, layout) =
                    self.create_image_pipeline_layout(ImmutableSamplers {
                        image: Some(&samplers),
                        layers: None,
                    })?;
                ycbcr.image_layout = image_layout;
                ycbcr.layout = layout;
                Ok(())
            })()
        };
        if let Err(error) = made_all {
            // SAFETY: null handles are ignored; nothing uses these yet.
            unsafe {
                d.destroy_pipeline_layout(ycbcr.layout, None);
                d.destroy_descriptor_set_layout(ycbcr.image_layout, None);
                d.destroy_sampler(ycbcr.sampler, None);
                d.destroy_sampler_ycbcr_conversion(ycbcr.conversion, None);
            }
            return Err(vk_error("YCbCr conversion", error));
        }
        tracing::info!(?key, "Stagecraft made a YCbCr conversion for its clients");
        self.pipelines.note_conversion(ycbcr.layout, key);
        made.push((key, ycbcr));
        Ok(ycbcr)
    }

    /// Plane count and features of `modifier` for `format`.
    fn modifier_support(
        &self,
        format: vk::Format,
        modifier: u64,
    ) -> Option<(u32, vk::FormatFeatureFlags)> {
        let mut modifiers = lock(&self.modifiers);
        let list = modifiers
            .entry(format)
            .or_insert_with(|| query_modifiers(&self.vulkan.instance, self.physical, format));
        list.iter()
            .find(|entry| entry.modifier == modifier)
            .map(|entry| (entry.planes, entry.features))
    }

    fn max_extent(
        &self,
        format: vk::Format,
        modifier: u64,
        usage: vk::ImageUsageFlags,
    ) -> Option<(u32, u32)> {
        *lock(&self.extents)
            .entry((format, modifier, usage))
            .or_insert_with(|| {
                let mut modifier_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
                    .drm_format_modifier(modifier)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE);
                let mut external =
                    vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(DMA_BUF);
                let info = vk::PhysicalDeviceImageFormatInfo2::default()
                    .format(format)
                    .ty(vk::ImageType::TYPE_2D)
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .usage(usage)
                    .push_next(&mut modifier_info)
                    .push_next(&mut external);
                let mut external_properties = vk::ExternalImageFormatProperties::default();
                let max_extent = {
                    let mut properties =
                        vk::ImageFormatProperties2::default().push_next(&mut external_properties);
                    // SAFETY: a query with valid chained structs.
                    unsafe {
                        self.vulkan
                            .instance
                            .get_physical_device_image_format_properties2(
                                self.physical,
                                &info,
                                &mut properties,
                            )
                    }
                    .ok()?;
                    properties.image_format_properties.max_extent
                };
                external_properties
                    .external_memory_properties
                    .external_memory_features
                    .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
                    .then_some((max_extent.width, max_extent.height))
            })
    }

    /// Those of `candidates` a `size` image of `fourcc` imports with for
    /// sampling.
    pub(super) fn importable(
        &self,
        fourcc: Fourcc,
        (width, height): (u32, u32),
        candidates: &[Modifier],
    ) -> Vec<Modifier> {
        let Some((format, _)) = vulkan_format(fourcc) else {
            return Vec::new();
        };
        candidates
            .iter()
            .copied()
            .filter(|modifier| {
                self.max_extent(format, u64::from(*modifier), Usage::Sampled.flags())
                    .is_some_and(|(max_width, max_height)| {
                        width <= max_width && height <= max_height
                    })
            })
            .collect()
    }

    /// Modifiers this device samples `fourcc` with, for slice storage.
    pub(super) fn sampled_modifiers(&self, fourcc: Fourcc) -> Vec<Modifier> {
        let Some((format, _)) = vulkan_format(fourcc) else {
            return Vec::new();
        };
        let _ = self.modifier_support(format, 0);
        lock(&self.modifiers)
            .get(&format)
            .map(|list| {
                list.iter()
                    // As `import` requires for sampled images.
                    .filter(|entry| entry.features.contains(Usage::Sampled.features()))
                    .map(|entry| Modifier::from(entry.modifier))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.memory.memory_type_count).find(|&index| {
            bits & (1 << index) != 0
                && self.memory.memory_types[index as usize]
                    .property_flags
                    .contains(flags)
        })
    }
}

/// Release hook for a Vulkan image borrowed zero-copy from Impeller on the
/// shared Vulkan device.
struct BorrowedRelease {
    release: unsafe extern "C" fn(*mut std::ffi::c_void),
    ctx: *mut std::ffi::c_void,
}

// SAFETY: the engine's texture release callback simply drops an Impeller
// `std::shared_ptr<impeller::Texture>`, which is thread-safe.
unsafe impl Send for BorrowedRelease {}
unsafe impl Sync for BorrowedRelease {}

/// An imported DMA-BUF. Destroyed when the last holder drops it; frames
/// hold the images they sampled until their submission completed.
pub struct Image {
    gpu: Arc<GpuInner>,
    pub(super) image: vk::Image,
    /// Imported or dedicated Vulkan device memories bound to `image` (up to 4
    /// unique plane fds for disjoint DMA-BUFs; unused slots are null).
    memories: [vk::DeviceMemory; 4],
    /// Where a private image lives in the allocator's blocks; `memories` are
    /// then null.
    allocation: Option<Allocation>,
    pub(super) view: vk::ImageView,
    pub(super) format: vk::Format,
    pub(super) size: (u32, u32),
    /// The layout it is sampled in.
    pub(super) sampled_layout: vk::ImageLayout,
    /// Shared with other users: ownership moves through FOREIGN.
    pub(super) external: bool,
    /// Written by Impeller on the shared Vulkan queue (shell slices and
    /// zero-copy borrowed Impeller textures): requires the shell-queue memory
    /// barrier when `shell_queue::generation()` has advanced.
    pub(super) impeller_written: bool,
    /// A target materials can copy from.
    pub(super) copyable: bool,
    /// Sampled with alpha one: a format without alpha.
    pub(super) opaque: bool,
    /// The conversion a YCbCr image is sampled through.
    pub(super) ycbcr: Option<Ycbcr>,
    /// This image is a YCbCr buffer's luma alone, for a GPU without a
    /// conversion for the buffer: a layered draw samples its chroma beside
    /// it and converts them itself.
    pub(super) chroma: Option<Chroma>,
    /// Present when this image is borrowed zero-copy from Impeller's Vulkan
    /// context on the same device.
    borrowed_release: Option<BorrowedRelease>,
    /// Last `ShmTextureFrame::revision` submitted into this upload image; used
    /// to verify continuity before recording partial-rect `cmd_copy_buffer_to_image`.
    pub(super) last_shm_revision: AtomicU64,
    /// Latest graphics timeline semaphore value referencing this image so the
    /// async upload queue waits for prior fragment reads before overwriting it.
    last_graphics_timeline: AtomicU64,
}

/// The chroma of a buffer sampled as its two planes (`Gpu::import_planes`).
#[derive(Clone)]
pub(super) struct Chroma {
    pub(super) image: Arc<Image>,
    /// The buffer's matrix and range, as window.glsl's `planesToRgb` reads
    /// them.
    pub(super) matrix: u32,
}

impl Image {
    fn new_blank(
        gpu: &Arc<GpuInner>,
        image: vk::Image,
        format: vk::Format,
        size: (u32, u32),
        sampled_layout: vk::ImageLayout,
    ) -> Self {
        Self {
            gpu: Arc::clone(gpu),
            image,
            memories: [vk::DeviceMemory::null(); 4],
            allocation: None,
            view: vk::ImageView::null(),
            format,
            size,
            sampled_layout,
            external: false,
            impeller_written: false,
            copyable: false,
            opaque: false,
            ycbcr: None,
            chroma: None,
            borrowed_release: None,
            last_shm_revision: AtomicU64::new(0),
            last_graphics_timeline: AtomicU64::new(0),
        }
    }

    /// Whether this upload image's Vulkan format and alpha swizzle match
    /// `format` for a direct zero-swizzle SHM upload.
    pub(super) fn matches_shm_format(&self, format: crate::client_buffer::ShmPixelFormat) -> bool {
        let (vk_format, opaque) = shm_vk_format(format);
        self.format == vk_format && self.opaque == opaque
    }

    /// The bytes its allocation takes in the allocator's blocks; zero for
    /// an imported image.
    pub(super) fn allocated_bytes(&self) -> u64 {
        self.allocation.as_ref().map_or(0, Allocation::size)
    }

    /// What the engine samples of a lent image: its handles, VkFormat and
    /// size.
    pub fn lent(&self) -> (u64, u64, u32, (u32, u32)) {
        use ash::vk::Handle;
        (
            self.image.as_raw(),
            self.view.as_raw(),
            self.format.as_raw() as u32,
            self.size,
        )
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        if let Some(borrowed) = self.borrowed_release.take() {
            // SAFETY: the last holder drops this wrapper only after every
            // submission referencing the borrowed VkImageView completed.
            unsafe { (borrowed.release)(borrowed.ctx) };
            return;
        }
        // SAFETY: the last holder drops the image only after every submission
        // that used it completed.
        unsafe {
            self.gpu.device.destroy_image_view(self.view, None);
            self.gpu.device.destroy_image(self.image, None);
            for memory in self.memories {
                self.gpu.device.free_memory(memory, None);
            }
        }
        if let Some(allocation) = self.allocation.take()
            && let Some(allocator) = lock(&self.gpu.allocator).as_mut()
            && let Err(error) = allocator.free(allocation)
        {
            tracing::warn!(%error, "Stagecraft: freeing private image memory");
        }
    }
}

impl Gpu {
    #[cfg(test)]
    pub(super) fn set_tbdr_for_test(&self, tbdr: bool) {
        self.0
            .tbdr_override
            .store(tbdr, std::sync::atomic::Ordering::Relaxed);
    }

    /// Wraps an existing Vulkan image/view owned by Impeller on the same
    /// Vulkan device without copying. `release(ctx)` is invoked once every
    /// Stagecraft submission that sampled the image has completed.
    pub(super) unsafe fn wrap_borrowed_vk_image(
        &self,
        image_raw: u64,
        view_raw: u64,
        format_raw: u32,
        layout_raw: u32,
        size: (u32, u32),
        release: unsafe extern "C" fn(*mut std::ffi::c_void),
        ctx: *mut std::ffi::c_void,
    ) -> Arc<Image> {
        use ash::vk::Handle;
        let mut image = Image::new_blank(
            &self.0,
            vk::Image::from_raw(image_raw),
            vk::Format::from_raw(format_raw as i32),
            size,
            vk::ImageLayout::from_raw(layout_raw as i32),
        );
        image.view = vk::ImageView::from_raw(view_raw);
        image.impeller_written = true;
        image.borrowed_release = Some(BorrowedRelease { release, ctx });
        Arc::new(image)
    }

    /// Whether a frame's record buffer can hold these records: each region
    /// must fit one storage descriptor.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn records_fit(
        &self,
        draws: usize,
        glasses: usize,
        clips: usize,
        edges: usize,
        shapes: usize,
        grad_stops: usize,
        tex_quads: usize,
        grades: usize,
    ) -> bool {
        Records::default()
            .grown(Records {
                draws,
                glasses,
                clips,
                edges,
                shapes,
                grad_stops,
                tex_quads,
                grades,
                tex_indices: tex_quads.saturating_add(draws),
            })
            .ranges()
            .iter()
            .all(|&(_, range)| range <= self.0.max_storage_range)
    }

    /// Imports a DMA-BUF whose memory planes share one buffer: a single-plane
    /// RGB image, or for sampling a two-plane YCbCr one, which draws through
    /// a conversion to RGB with `matrix`, the surface's coefficients and range.
    pub(super) fn import(
        &self,
        dmabuf: &Dmabuf,
        usage: Usage,
        matrix: Option<(u32, u32)>,
    ) -> Result<Arc<Image>> {
        self.import_as(dmabuf, usage, matrix, vulkan_format(dmabuf.format().code))
            .map(Arc::new)
    }

    /// Whether this GPU samples `dmabuf` only as its two planes: a linear
    /// P010 buffer, which it has no YCbCr conversion for (Turnip).
    pub(super) fn samples_planes(&self, dmabuf: &Dmabuf) -> bool {
        let format = dmabuf.format();
        if format.code != Fourcc::P010
            || format.modifier != Modifier::Linear
            || dmabuf.num_planes() != 2
        {
            return false;
        }
        let gpu = &self.0;
        let modifier = u64::from(format.modifier);
        let sampled = |format, planes, needed| {
            gpu.modifier_support(format, modifier)
                .is_some_and(|(own, features)| own == planes && features.contains(needed))
        };
        #[cfg(test)]
        let forced = gpu.force_planes.load(Ordering::Relaxed);
        #[cfg(not(test))]
        let forced = false;
        let converts = !forced
            && gpu.ycbcr_conversion
            && ycbcr_format(format.code)
                .is_some_and(|format| sampled(format, 2, vk::FormatFeatureFlags::SAMPLED_IMAGE));
        !converts
            && PLANE_FORMATS
                .iter()
                .all(|&format| sampled(format, 1, Usage::Sampled.features()))
    }

    /// Imports a buffer `samples_planes` accepts: its luma, with its chroma
    /// beside it. `matrix` as for `import`.
    pub(super) fn import_planes(
        &self,
        dmabuf: &Dmabuf,
        matrix: Option<(u32, u32)>,
    ) -> Result<Arc<Image>> {
        use smithay::backend::allocator::dmabuf::DmabufFlags;
        let (width, height) = (dmabuf.width(), dmabuf.height());
        let mut planes = dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides());
        let mut plane = |size: (u32, u32), format: vk::Format| {
            let ((handle, offset), stride) = planes.next().ok_or("Stagecraft misses a plane")?;
            let handle = handle
                .try_clone_to_owned()
                .map_err(|error| format!("plane descriptor: {error}"))?;
            // `format` says how it is read; its fourcc only names one plane.
            let mut one = Dmabuf::builder(
                (size.0 as i32, size.1 as i32),
                Fourcc::R16,
                Modifier::Linear,
                DmabufFlags::empty(),
            );
            one.add_plane(handle, offset, stride);
            let one = one.build().ok_or("Stagecraft could not split a buffer")?;
            self.import_as(&one, Usage::Sampled, None, Some((format, false)))
        };
        let mut luma = plane((width, height), PLANE_FORMATS[0])?;
        let chroma = plane((width.div_ceil(2), height.div_ceil(2)), PLANE_FORMATS[1])?;
        let ycbcr = crate::plane_candidates::Ycbcr::of((width, height), matrix);
        let encoding = match ycbcr.encoding {
            crate::plane_candidates::Encoding::Bt601 => 0,
            crate::plane_candidates::Encoding::Bt709 => 1,
            crate::plane_candidates::Encoding::Bt2020 => 2,
        };
        luma.opaque = true;
        luma.chroma = Some(Chroma {
            image: Arc::new(chroma),
            matrix: encoding * 2 + u32::from(ycbcr.full_range),
        });
        static NOTED: std::sync::Once = std::sync::Once::new();
        NOTED.call_once(|| {
            tracing::info!(
                format = ?dmabuf.format(),
                "Stagecraft samples the planes of client buffers it has no conversion for"
            );
        });
        Ok(Arc::new(luma))
    }

    /// `import`, reading the buffer as `rgb`, a format and whether it has no
    /// alpha, or as its own YCbCr format when None.
    fn import_as(
        &self,
        dmabuf: &Dmabuf,
        usage: Usage,
        matrix: Option<(u32, u32)>,
        rgb: Option<(vk::Format, bool)>,
    ) -> Result<Image> {
        let gpu = &self.0;
        let format = dmabuf.format();
        let yuv = match rgb {
            Some(rgb) => Err(rgb),
            None if usage == Usage::Sampled && gpu.ycbcr_conversion => {
                Ok(ycbcr_format(format.code)
                    .ok_or_else(|| format!("Stagecraft cannot import {:?}", format.code))?)
            }
            None => return Err(format!("Stagecraft cannot import {:?}", format.code)),
        };
        let (vk_format, opaque) = match yuv {
            Ok(format) => (format, true),
            Err(rgb) => rgb,
        };
        let modifier = u64::from(format.modifier);
        if format.modifier == Modifier::Invalid {
            return Err("Stagecraft needs an explicit modifier".into());
        }
        let planes = dmabuf.num_planes();
        // A conversion samples with its own filter, so YCbCr images need not
        // filter linearly.
        let needed = if yuv.is_ok() {
            vk::FormatFeatureFlags::SAMPLED_IMAGE
        } else {
            usage.features()
        };
        let features = match gpu.modifier_support(vk_format, modifier) {
            Some((supported, features))
                if supported == planes as u32 && features.contains(needed) =>
            {
                features
            }
            _ => {
                return Err(format!(
                    "Stagecraft cannot import {:?} with modifier {modifier:#x} and {planes} planes",
                    format.code
                ));
            }
        };
        let (width, height) = (dmabuf.width() as u32, dmabuf.height() as u32);
        let fits = |usage: vk::ImageUsageFlags| {
            gpu.max_extent(vk_format, modifier, usage)
                .is_some_and(|max| width <= max.0 && height <= max.1)
        };
        if width == 0 || height == 0 || !fits(usage.flags()) {
            return Err(format!(
                "Stagecraft cannot import a {width}x{height} image with modifier {modifier:#x}"
            ));
        }
        // Materials copy their backdrop out of the target where the layout
        // allows it; elsewhere frames with materials stay on GLES.
        let copyable = usage == Usage::Target
            && features.contains(COPY_FEATURES)
            && fits(usage.flags() | COPY_USAGE);
        let image_usage = if copyable {
            usage.flags() | COPY_USAGE
        } else {
            usage.flags()
        };
        let plane_handles: Vec<_> = dmabuf.handles().collect();
        if plane_handles.is_empty() || plane_handles.len() != planes {
            return Err("Stagecraft DMA-BUF has mismatched plane count".into());
        }
        let identities: Vec<_> = plane_handles
            .iter()
            .map(|&handle| file_identity(handle))
            .collect::<Result<_>>()?;
        let first_identity = identities[0];
        let disjoint = identities.iter().any(|&id| id != first_identity);
        const MEMORY_PLANE_ASPECTS: [vk::ImageAspectFlags; 4] = [
            vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
        ];
        if disjoint {
            if planes > MEMORY_PLANE_ASPECTS.len() {
                return Err("Stagecraft does not support more than 4 disjoint planes".into());
            }
            if !features.contains(vk::FormatFeatureFlags::DISJOINT) {
                return Err(
                    "Stagecraft device does not support disjoint planes for this format".into(),
                );
            }
        }
        let layouts: Vec<_> = dmabuf
            .offsets()
            .zip(dmabuf.strides())
            .map(|(offset, stride)| vk::SubresourceLayout {
                offset: u64::from(offset),
                size: 0,
                row_pitch: u64::from(stride),
                array_pitch: 0,
                depth_pitch: 0,
            })
            .collect();
        let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(modifier)
            .plane_layouts(&layouts);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA_BUF);
        let mut create = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(image_usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut explicit)
            .push_next(&mut external);
        if disjoint {
            create = create.flags(vk::ImageCreateFlags::DISJOINT);
        }
        let d = &gpu.device;
        // SAFETY: the modifier, plane count and extent were validated above.
        let image = unsafe { d.create_image(&create, None) }.map_err(|e| vk_error("image", e))?;
        let mut imported = Image::new_blank(
            gpu,
            image,
            vk_format,
            (width, height),
            vk::ImageLayout::GENERAL,
        );
        imported.external = true;
        imported.copyable = copyable;
        imported.opaque = opaque && usage == Usage::Sampled;
        if disjoint {
            let mut plane_reqs = [vk::MemoryRequirements::default(); 4];
            for (i, req_slot) in plane_reqs[..planes].iter_mut().enumerate() {
                let mut plane_info = vk::ImagePlaneMemoryRequirementsInfo::default()
                    .plane_aspect(MEMORY_PLANE_ASPECTS[i]);
                let req_info = vk::ImageMemoryRequirementsInfo2::default()
                    .image(image)
                    .push_next(&mut plane_info);
                let mut req2 = vk::MemoryRequirements2::default();
                // SAFETY: `image` is live with DISJOINT + DRM_FORMAT_MODIFIER_EXT.
                unsafe { d.get_image_memory_requirements2(&req_info, &mut req2) };
                *req_slot = req2.memory_requirements;
            }
            // Deduplicate plane fds by file identity so planes sharing an fd
            // import one VkDeviceMemory while distinct fds import their own.
            let mut unique_ids: Vec<(libc::dev_t, libc::ino_t)> = Vec::with_capacity(planes);
            let mut unique_size = [0u64; 4];
            let mut unique_bits = [u32::MAX; 4];
            let mut unique_handle_idx = [0usize; 4];
            let mut plane_unique = [0usize; 4];
            for i in 0..planes {
                let idx = if let Some(existing) =
                    unique_ids.iter().position(|&id| id == identities[i])
                {
                    existing
                } else {
                    let idx = unique_ids.len();
                    unique_ids.push(identities[i]);
                    unique_handle_idx[idx] = i;
                    idx
                };
                unique_size[idx] = unique_size[idx].max(plane_reqs[i].size);
                unique_bits[idx] &= plane_reqs[i].memory_type_bits;
                plane_unique[i] = idx;
            }
            for u in 0..unique_ids.len() {
                let handle = plane_handles[unique_handle_idx[u]];
                let mut fd_properties = vk::MemoryFdPropertiesKHR::default();
                // SAFETY: queries on live objects.
                unsafe {
                    gpu.memory_fd.get_memory_fd_properties(
                        DMA_BUF,
                        handle.as_raw_fd(),
                        &mut fd_properties,
                    )
                }
                .map_err(|e| vk_error("disjoint memory fd properties", e))?;
                let type_index = gpu
                    .memory_type(
                        unique_bits[u] & fd_properties.memory_type_bits,
                        vk::MemoryPropertyFlags::empty(),
                    )
                    .ok_or("Stagecraft found no memory type for the disjoint DMA-BUF")?;
                let fd = duplicate(handle)?;
                let mut import = vk::ImportMemoryFdInfoKHR::default()
                    .handle_type(DMA_BUF)
                    .fd(fd.as_raw_fd());
                // Per VUID-VkMemoryDedicatedAllocateInfo-image-01797, disjoint
                // images must not chain VkMemoryDedicatedAllocateInfo.
                let allocate = vk::MemoryAllocateInfo::default()
                    .allocation_size(unique_size[u])
                    .memory_type_index(type_index)
                    .push_next(&mut import);
                // SAFETY: a successful import takes ownership of the descriptor;
                // `imported`'s Drop frees all stored memories on failure.
                imported.memories[u] = unsafe { d.allocate_memory(&allocate, None) }
                    .map_err(|e| vk_error("import disjoint memory", e))?;
                let _ = fd.into_raw_fd();
            }
            let mut plane_binds: [vk::BindImagePlaneMemoryInfo<'_>; 4] =
                std::array::from_fn(|i| {
                    vk::BindImagePlaneMemoryInfo::default().plane_aspect(MEMORY_PLANE_ASPECTS[i])
                });
            let mut bind_infos: Vec<vk::BindImageMemoryInfo<'_>> = Vec::with_capacity(planes);
            for (i, plane_bind) in plane_binds[..planes].iter_mut().enumerate() {
                bind_infos.push(
                    vk::BindImageMemoryInfo::default()
                        .image(image)
                        .memory(imported.memories[plane_unique[i]])
                        .memory_offset(0)
                        .push_next(plane_bind),
                );
            }
            // SAFETY: each plane's memory was imported for its requirements.
            unsafe { d.bind_image_memory2(&bind_infos) }
                .map_err(|e| vk_error("bind disjoint memory", e))?;
        } else {
            let first = plane_handles[0];
            // SAFETY: queries on live objects.
            let requirements = unsafe { d.get_image_memory_requirements(image) };
            let mut fd_properties = vk::MemoryFdPropertiesKHR::default();
            unsafe {
                gpu.memory_fd
                    .get_memory_fd_properties(DMA_BUF, first.as_raw_fd(), &mut fd_properties)
            }
            .map_err(|e| vk_error("memory fd properties", e))?;
            let type_index = gpu
                .memory_type(
                    requirements.memory_type_bits & fd_properties.memory_type_bits,
                    vk::MemoryPropertyFlags::empty(),
                )
                .ok_or("Stagecraft found no memory type for the DMA-BUF")?;
            let fd = duplicate(first)?;
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(DMA_BUF)
                .fd(fd.as_raw_fd());
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(type_index)
                .push_next(&mut import)
                .push_next(&mut dedicated);
            // SAFETY: a successful import takes ownership of the descriptor.
            imported.memories[0] = unsafe { d.allocate_memory(&allocate, None) }
                .map_err(|e| vk_error("import memory", e))?;
            let _ = fd.into_raw_fd();
            // SAFETY: the memory was allocated for this image.
            unsafe { d.bind_image_memory(image, imported.memories[0], 0) }
                .map_err(|e| vk_error("bind memory", e))?;
        }
        let mut ycbcr_info = if yuv.is_ok() {
            let swapped = ycbcr_chroma_swapped(format.code);
            let ycbcr = gpu.ycbcr(ycbcr_key(
                vk_format,
                features,
                (width, height),
                matrix,
                swapped,
            ))?;
            imported.ycbcr = Some(ycbcr);
            Some(vk::SamplerYcbcrConversionInfo::default().conversion(ycbcr.conversion))
        } else {
            None
        };
        // A converted view keeps identity components: the conversion gives alpha one.
        let alpha = if yuv.is_err() && opaque && usage == Usage::Sampled {
            vk::ComponentSwizzle::ONE
        } else {
            vk::ComponentSwizzle::IDENTITY
        };
        let mut view = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(vk_format)
            .components(vk::ComponentMapping {
                r: vk::ComponentSwizzle::IDENTITY,
                g: vk::ComponentSwizzle::IDENTITY,
                b: vk::ComponentSwizzle::IDENTITY,
                a: alpha,
            })
            .subresource_range(color_range());
        if let Some(info) = &mut ycbcr_info {
            view = view.push_next(info);
        }
        // SAFETY: a view of the bound image (with conversion when YCbCr).
        imported.view =
            unsafe { d.create_image_view(&view, None) }.map_err(|e| vk_error("image view", e))?;
        Ok(imported)
    }

    /// A device-local `FROST_FORMAT` image with `levels` mip levels; its view
    /// shows the last level, which is what frost passes render and sample.
    /// It lives in one of the allocator's shared blocks.
    pub(super) fn private_image(
        &self,
        kind: &'static str,
        size: (u32, u32),
        levels: u32,
        usage: vk::ImageUsageFlags,
    ) -> Result<Image> {
        self.allocate_private(kind, size, levels, usage, false)
    }

    /// A private image for one slice version, in memory of its own: the
    /// driver gets it back when the slice is dropped, and a slice never
    /// keeps a shared block alive. Slices are most of the composer's memory
    /// and come and go in bursts (the pool absorbs most of them).
    pub(super) fn slice_image(
        &self,
        size: (u32, u32),
        usage: vk::ImageUsageFlags,
    ) -> Result<Image> {
        let mut image = self.allocate_private("slice", size, 1, usage, true)?;
        image.impeller_written = true;
        Ok(image)
    }

    fn allocate_private(
        &self,
        kind: &'static str,
        size: (u32, u32),
        levels: u32,
        usage: vk::ImageUsageFlags,
        own_memory: bool,
    ) -> Result<Image> {
        self.allocate_private_with_format(kind, size, levels, usage, own_memory, FROST_FORMAT, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn allocate_private_with_format(
        &self,
        kind: &'static str,
        size: (u32, u32),
        levels: u32,
        usage: vk::ImageUsageFlags,
        own_memory: bool,
        format: vk::Format,
        opaque_alpha: bool,
    ) -> Result<Image> {
        let gpu = &self.0;
        let d = &gpu.device;
        let create = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: size.0,
                height: size.1,
                depth: 1,
            })
            .mip_levels(levels)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: valid create info; Image's Drop destroys what was made.
        let image =
            unsafe { d.create_image(&create, None) }.map_err(|e| vk_error("private image", e))?;
        let mut private = Image::new_blank(
            gpu,
            image,
            format,
            size,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        private.opaque = opaque_alpha;
        let alpha_swizzle = if opaque_alpha {
            vk::ComponentSwizzle::ONE
        } else {
            vk::ComponentSwizzle::IDENTITY
        };
        // SAFETY: queries and allocation on the live device.
        unsafe {
            let requirements = d.get_image_memory_requirements(image);
            let allocation = lock(&gpu.allocator)
                .as_mut()
                .ok_or("Stagecraft: allocator gone")?
                .allocate(&AllocationCreateDesc {
                    name: kind,
                    requirements,
                    location: MemoryLocation::GpuOnly,
                    linear: false,
                    allocation_scheme: if own_memory {
                        AllocationScheme::DedicatedImage(image)
                    } else {
                        AllocationScheme::GpuAllocatorManaged
                    },
                })
                .map_err(|e| format!("Stagecraft private image memory: {e}"))?;
            let (memory, at) = (allocation.memory(), allocation.offset());
            // Dropping `private` frees it, bound or not.
            private.allocation = Some(allocation);
            d.bind_image_memory(image, memory, at)
                .map_err(|e| vk_error("bind private image", e))?;
            private.view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .components(vk::ComponentMapping {
                            r: vk::ComponentSwizzle::IDENTITY,
                            g: vk::ComponentSwizzle::IDENTITY,
                            b: vk::ComponentSwizzle::IDENTITY,
                            a: alpha_swizzle,
                        })
                        .subresource_range(level_range(levels - 1, 1)),
                    None,
                )
                .map_err(|e| vk_error("private image view", e))?;
        }
        Ok(private)
    }

    /// A private transparent 1x1 image in `GENERAL`, bound where a draw
    /// samples nothing.
    pub(super) fn placeholder(&self) -> Result<Arc<Image>> {
        let mut placeholder = self.private_image(
            "placeholder",
            (1, 1),
            1,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )?;
        placeholder.sampled_layout = vk::ImageLayout::GENERAL;
        let image = placeholder.image;
        // SAFETY: recording into the one-off buffer; the image is live.
        self.one_off("placeholder clear", |d, command| unsafe {
            image_barriers(
                d,
                command,
                &[image_barrier(
                    image,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::GENERAL,
                )
                .dst_stage_mask(vk::PipelineStageFlags2::CLEAR)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)],
            );
            d.cmd_clear_color_image(
                command,
                image,
                vk::ImageLayout::GENERAL,
                &vk::ClearColorValue { float32: [0.0; 4] },
                &[color_range()],
            );
            image_barriers(
                d,
                command,
                &[image_barrier(
                    image,
                    vk::ImageLayout::GENERAL,
                    vk::ImageLayout::GENERAL,
                )
                .src_stage_mask(vk::PipelineStageFlags2::CLEAR)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)],
            );
        })?;
        Ok(Arc::new(placeholder))
    }

    /// A private RGBA8 image SHM client pixels are copied into, sampled in
    /// `SHADER_READ_ONLY_OPTIMAL`. Its contents are undefined until the first
    /// upload.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn upload_image(&self, size: (u32, u32)) -> Result<Arc<Image>> {
        self.upload_image_with_format(size, crate::client_buffer::ShmPixelFormat::Rgba8)
    }

    /// A private SHM upload image matching `format`'s native Vulkan format
    /// (`VK_FORMAT_B8G8R8A8_UNORM` for `Bgra8`/`Bgrx8`, `VK_FORMAT_R8G8B8A8_UNORM`
    /// for `Rgba8`/`Rgbx8`) and alpha swizzle (`ComponentSwizzle::ONE` for
    /// opaque `Bgrx8`/`Rgbx8`), so SHM uploads require no CPU swizzle or
    /// alpha-fill loop.
    pub(super) fn upload_image_with_format(
        &self,
        size: (u32, u32),
        format: crate::client_buffer::ShmPixelFormat,
    ) -> Result<Arc<Image>> {
        let largest = self.0.max_image_2d;
        if size.0 > largest || size.1 > largest {
            return Err(format!("Stagecraft: SHM image above {largest} pixels").into());
        }
        let (vk_format, opaque_alpha) = shm_vk_format(format);
        let mut image = self.allocate_private_with_format(
            "wl_shm copy",
            size,
            1,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            false,
            vk_format,
            opaque_alpha,
        )?;
        image.sampled_layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        Ok(Arc::new(image))
    }

    /// A merged native window's image: its layers render into it, then the
    /// frame samples it like a client buffer.
    pub(super) fn merge_image(&self, size: (u32, u32)) -> Result<Arc<Image>> {
        // Sampled, and drawn into as a framebuffer.
        let width = self.0.max_image_2d.min(self.0.max_framebuffer.0);
        let height = self.0.max_image_2d.min(self.0.max_framebuffer.1);
        if size.0 == 0 || size.1 == 0 || size.0 > width || size.1 > height {
            return Err(format!("Stagecraft: merged window outside {width}x{height}").into());
        }
        Ok(Arc::new(self.private_image(
            "merged window",
            size,
            1,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT,
        )?))
    }

    /// Records `commands` into a one-off command buffer, submits it with a
    /// dedicated fence, and waits only for that fence outside the shared queue
    /// lock. Rare setup work and standalone tests only.
    fn one_off(
        &self,
        what: &'static str,
        commands: impl FnOnce(&ash::Device, vk::CommandBuffer),
    ) -> Result<()> {
        let gpu = &self.0;
        let d = &gpu.device;
        // SAFETY: a one-off submission on the live device; the fence and
        // command buffer are cleaned up after the fence signals (or before
        // any submission occurred).
        unsafe {
            let command = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(gpu.command_pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(|e| vk_error(what, e))?[0];
            let fence = match d.create_fence(&vk::FenceCreateInfo::default(), None) {
                Ok(fence) => fence,
                Err(error) => {
                    d.free_command_buffers(gpu.command_pool, &[command]);
                    return Err(vk_error(what, error));
                }
            };
            let result = (|| {
                d.begin_command_buffer(
                    command,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                commands(d, command);
                d.end_command_buffer(command)?;
                let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
                {
                    let _queue = shell_queue::lock();
                    d.queue_submit2(
                        gpu.queue,
                        &[vk::SubmitInfo2::default().command_buffer_infos(&commands)],
                        fence,
                    )?;
                }
                d.wait_for_fences(&[fence], true, u64::MAX)
            })();
            d.destroy_fence(fence, None);
            d.free_command_buffers(gpu.command_pool, &[command]);
            result.map_err(|e| vk_error(what, e))
        }
    }

    fn allocate_look_image(&self, size: u32, texel_count: usize) -> Result<Arc<Image>> {
        let gpu = &self.0;
        let d = &gpu.device;
        if size == 0 || texel_count != (size as usize).pow(3) * 4 {
            return Err("Stagecraft: look with a wrong texel count".into());
        }
        let format = vk::Format::R16G16B16A16_SFLOAT;
        let create = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_3D)
            .format(format)
            .extent(vk::Extent3D {
                width: size,
                height: size,
                depth: size,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: valid create info; Image's Drop destroys what was made.
        let image =
            unsafe { d.create_image(&create, None) }.map_err(|e| vk_error("look image", e))?;
        let mut look = Image::new_blank(
            gpu,
            image,
            format,
            (size, size),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        // SAFETY: allocations on the live device; Image's Drop frees on failure.
        unsafe {
            let requirements = d.get_image_memory_requirements(image);
            let type_index = gpu
                .memory_type(
                    requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                )
                .ok_or("Stagecraft found no device memory")?;
            look.memories[0] = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(requirements.size)
                        .memory_type_index(type_index),
                    None,
                )
                .map_err(|e| vk_error("look memory", e))?;
            d.bind_image_memory(image, look.memories[0], 0)
                .map_err(|e| vk_error("bind look", e))?;
            look.view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_3D)
                        .format(format)
                        .subresource_range(color_range()),
                    None,
                )
                .map_err(|e| vk_error("look view", e))?;
        }
        Ok(Arc::new(look))
    }

    /// Allocates an RGBA16F 3D look image and prepares a `LookUpload` to be
    /// queued into the next `Frame::submit_with_shapes` command buffer with
    /// zero synchronous fence or queue waits on the render thread.
    pub(super) fn look_image_staged(
        &self,
        size: u32,
        texels: &[f32],
    ) -> Result<(Arc<Image>, LookUpload)> {
        let image = self.allocate_look_image(size, texels.len())?;
        let texels_f16: Vec<u16> = texels.iter().map(|&v| f16_bits(v)).collect();
        let upload = LookUpload {
            image: Arc::clone(&image),
            size,
            texels_f16,
        };
        Ok((image, upload))
    }

    /// An app look as a filtered RGBA16F 3D image: `size`^3 RGBA texels, red
    /// fastest (the `.cube` order), uploaded synchronously via a dedicated
    /// fence (startup `no_look` and standalone tests).
    pub(super) fn look_image(&self, size: u32, texels: &[f32]) -> Result<Arc<Image>> {
        let gpu = &self.0;
        let d = &gpu.device;
        let look = self.allocate_look_image(size, texels.len())?;
        let image = look.image;
        let bytes = (texels.len() * 2) as vk::DeviceSize;
        let mut staging = MappedBuffer::new(
            gpu,
            bytes,
            vk::BufferUsageFlags::TRANSFER_SRC,
            "look staging",
        )?;
        // SAFETY: `staging.mapped` holds `texels.len() * 2` bytes, aligned for `u16`.
        let halves = unsafe {
            std::slice::from_raw_parts_mut(staging.mapped.cast::<u16>(), texels.len())
        };
        for (half, texel) in halves.iter_mut().zip(texels) {
            *half = f16_bits(*texel);
        }
        let uploaded = self.one_off("look upload", |d, command| unsafe {
            image_barriers(
                d,
                command,
                &[image_barrier(
                    image,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                )
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)],
            );
            d.cmd_copy_buffer_to_image(
                command,
                staging.buffer,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .image_subresource(color_layers())
                    .image_extent(vk::Extent3D {
                        width: size,
                        height: size,
                        depth: size,
                    })],
            );
            image_barriers(
                d,
                command,
                &[image_barrier(
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                )
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)],
            );
        });
        // SAFETY: `one_off` waited for its fence (or failed before submitting).
        unsafe { staging.destroy(d) };
        uploaded?;
        Ok(look)
    }
}

/// `value` as IEEE half-precision bits, rounded to nearest even.
fn f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xff) as i32;
    let mantissa = bits & 0x007f_ffff;
    if exponent == 0xff {
        // Infinity stays infinite; NaN stays NaN.
        return sign | 0x7c00 | if mantissa != 0 { 0x200 } else { 0 };
    }
    let half_exponent = exponent - 127 + 15;
    if half_exponent >= 0x1f {
        return sign | 0x7c00;
    }
    if half_exponent <= 0 {
        if half_exponent < -10 {
            return sign;
        }
        // Subnormal: shift the full mantissa into place, rounding.
        let full = mantissa | 0x0080_0000;
        let shift = (14 - half_exponent) as u32;
        let mut half = full >> shift;
        let rest = full & ((1 << shift) - 1);
        let halfway = 1 << (shift - 1);
        if rest > halfway || (rest == halfway && half & 1 == 1) {
            half += 1;
        }
        return sign | half as u16;
    }
    let mut half = ((half_exponent as u32) << 10) | (mantissa >> 13);
    let rest = mantissa & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && half & 1 == 1) {
        // A carry into the exponent is the correct rounding.
        half += 1;
    }
    sign | half as u16
}

fn color_range() -> vk::ImageSubresourceRange {
    level_range(0, 1)
}

fn color_layers() -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    }
}

pub(super) fn level_range(first: u32, count: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: first,
        level_count: count,
        base_array_layer: 0,
        layer_count: 1,
    }
}

pub(super) fn image_barrier(
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .old_layout(old)
        .new_layout(new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(color_range())
}

/// Intra-queue dependency after earlier target writes and reads on `gpu.queue`.
///
/// Queue-family ownership acquires (`FOREIGN -> gpu.family`) ignore
/// `src_stage_mask` and `src_access_mask` per the Vulkan specification, so
/// drivers with separate hardware subqueues (such as PanVK CSF) do not order
/// a `COPY` or `COLOR_ATTACHMENT_OUTPUT` pass after earlier submissions on
/// another subqueue unless a queue-internal memory barrier accompanies the
/// acquire.
pub(super) fn prior_target_work_barrier(
    dst_stage: vk::PipelineStageFlags2,
    dst_access: vk::AccessFlags2,
) -> vk::MemoryBarrier2<'static> {
    vk::MemoryBarrier2::default()
        .src_stage_mask(
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                | vk::PipelineStageFlags2::COPY
                | vk::PipelineStageFlags2::FRAGMENT_SHADER
                | vk::PipelineStageFlags2::COMPUTE_SHADER,
        )
        .src_access_mask(
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
        )
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
}

/// Submits `barriers` in one pipeline barrier if non-empty.
///
/// # Safety
/// `command` is recording outside rendering and every referenced image handle is live.
pub(super) unsafe fn image_barriers<'a>(
    d: &ash::Device,
    command: vk::CommandBuffer,
    barriers: &'a [vk::ImageMemoryBarrier2<'a>],
) {
    if barriers.is_empty() {
        return;
    }
    // SAFETY: upheld by caller.
    unsafe {
        d.cmd_pipeline_barrier2(
            command,
            &vk::DependencyInfo::default().image_memory_barriers(barriers),
        );
    }
}

/// Begins a single-attachment dynamic color pass on `view` and sets its
/// viewport to `(width, height)` and scissor to `area`.
///
/// # Safety
/// `command` is recording outside rendering and `view` belongs to a live image
/// in `COLOR_ATTACHMENT_OPTIMAL`.
pub(super) unsafe fn begin_color_pass(
    d: &ash::Device,
    command: vk::CommandBuffer,
    view: vk::ImageView,
    (width, height): (u32, u32),
    area: vk::Rect2D,
    load: vk::AttachmentLoadOp,
    clear_rgba: [f32; 4],
) {
    let color = [vk::RenderingAttachmentInfo::default()
        .image_view(view)
        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .load_op(load)
        .store_op(vk::AttachmentStoreOp::STORE)
        .clear_value(vk::ClearValue {
            color: vk::ClearColorValue {
                float32: clear_rgba,
            },
        })];
    // SAFETY: upheld by caller.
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
    }
}

pub(super) const MAX_FRAMES: usize = 8;

/// A run of draws sampling one image.
pub(super) struct Batch {
    pub(super) image: Arc<Image>,
    /// The look its clients are graded with; an identity stand-in when none.
    pub(super) look: Arc<Image>,
    pub(super) nearest: bool,
    pub(super) first: u32,
    pub(super) count: u32,
    /// What `image` holds for the frame: equal values, equal pixels.
    pub(super) content: u64,
    /// A client buffer whose changes the engine's frame damage reports: a
    /// new `content` changes what a frost reads only where that damage
    /// reaches it (`SceneComposer::resolve_frosts`).
    pub(super) damage_tracked: bool,
    /// A native window drawn from its layers: `image` is the lowest and
    /// these lie over it, each draw record naming their placement
    /// (`record::layered`). The layered programs draw the batch.
    pub(super) layers: Option<Layers>,
}

/// The images of a layered draw's further layers, lowest first; a layer
/// the window does not have holds a stand-in its record never samples.
pub(super) type Layers = Arc<[Arc<Image>; LAYERS]>;

/// Whether two draws sample the same further layers.
pub(super) fn same_layers(a: &Option<Layers>, b: &Option<Layers>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.iter().zip(b.iter()).all(|(a, b)| Arc::ptr_eq(a, b)),
        _ => false,
    }
}

/// Chained frost descriptor: derives a fresh stacked material's frost directly
/// from an earlier covering opaque-flat material's frost tile.
#[derive(Clone, Copy, Debug)]
pub(super) struct FrostChain {
    /// Step index of the earlier covering opaque-flat `Step::Material`.
    pub(super) parent_step: usize,
    /// Glass record index of the parent `Step::Material`, used to remap
    /// `parent_step` if `cull_after_frosts` removes or splits earlier steps.
    pub(super) parent_record: u32,
    /// Premultiplied uniform translucent overlay above the parent's flat pass
    /// (`[0.0; 4]` when none).
    pub(super) extra_overlay: [f32; 4],
}

/// Direct compute frost source: samples a covering opaque client window or
/// image directly via `frost_downsample.comp` / `frost_fused.comp` without
/// rendering the source into the render target or backdrop buffer first.
#[derive(Clone)]
pub(super) struct DirectFrostSource {
    pub(super) image: Arc<Image>,
    /// Linear mapping from Stagecraft bottom-up target pixels `(tx, ty)` to
    /// normalized source UV: `u = origin[0] + tx * scale[0]`,
    /// `v = origin[1] + ty * scale[1]`.
    pub(super) origin: [f32; 2],
    pub(super) scale: [f32; 2],
    /// Normalized clamp bounds `[min_u, min_v, max_u, max_v]`.
    pub(super) uv_limits: [f32; 4],
    /// Optional inset backing strip in normalized UV space + fill texel center.
    pub(super) strip: Option<([f32; 4], [f32; 2])>,
    /// Force output alpha to 1.0 (opaque client surface in an alpha format).
    pub(super) force_opaque: bool,
    /// True when the source mapping swaps target axes (quarter-turn rotated
    /// display or buffer): `u = origin[0] + ty * scale[0]`,
    /// `v = origin[1] + tx * scale[1]`.
    pub(super) swap_axes: bool,
    /// True when `resolve_frosts` pre-planned this direct source (for example
    /// a whole-output wallpaper frost reused across moving desktop windows),
    /// so `plan_direct_source_frosts_with` must keep it intact.
    pub(super) preplanned: bool,
}

/// A material: its frost (made first when `fresh`), then its glass record.
pub(super) struct MaterialStep {
    /// Index of its glass record; also its order among the frame's
    /// materials.
    pub(super) record: u32,
    pub(super) plan: FrostPlan,
    /// Set when the frame is submitted: a cached frost or new images.
    pub(super) frost: Option<Arc<Frost>>,
    pub(super) fresh: bool,
    /// Set with `frost`: what the frost reads below the material
    /// (`SceneComposer::resolve_frosts`), and the submission it was made
    /// for.
    pub(super) below: u64,
    pub(super) made: u64,
    /// A window over the material: drawn with it, instead of the glass
    /// quad.
    pub(super) window: Option<WindowDraw>,
    /// Frozen glass: the slice holding its frost, which it samples instead
    /// of a frost made from the target, and that slice's content.
    pub(super) frozen: Option<(Arc<Image>, u64)>,
    /// When set, this material shares the frost made by an earlier leader
    /// material (record index) in the same `BackdropGroup`.
    pub(super) shared_with_leader: Option<u32>,
    /// When set on a fresh material, computes its frost directly from an
    /// earlier covering opaque-flat material's frost tile (`frost_chain.comp`),
    /// avoiding a target render-pass split and full-resolution downsample.
    pub(super) chain_from: Option<FrostChain>,
    /// When set on a fresh material, computes its frost directly from a single
    /// covering opaque client or underlay image (`frost_downsample.comp` /
    /// `frost_fused.comp`) without drawing that source to the target first.
    pub(super) direct_source: Option<DirectFrostSource>,
    /// Target-space visible scissor rects set by `cull_after_frosts` when a
    /// cached material is partially covered by opaque cached glass above it.
    /// Empty means unclipped (draw the whole material).
    pub(super) visible: Vec<[i32; 4]>,
}

/// A window drawn over its material (`Program::WindowGlass`).
pub(super) struct WindowDraw {
    /// Index of its draw record.
    pub(super) draw: u32,
    /// The client image, or a stand-in when it has none.
    pub(super) image: Arc<Image>,
    pub(super) look: Arc<Image>,
    pub(super) nearest: bool,
    /// What `image` holds for the frame, as `Batch::content`.
    pub(super) content: u64,
    /// As `Batch::layers` (`Program::WindowGlassLayered`).
    pub(super) layers: Option<Layers>,
    /// Client surface rectangle in window-local coordinates when the client
    /// buffer is opaque, for opaque-output culling and blend-free drawing.
    pub(super) opaque_surface: Option<[f32; 4]>,
}

/// Pixels a frame takes from the output buffer shown before it rather than
/// drawing them again: `rects` (left, top, right, bottom target pixels, as
/// the frame's area) of `source`, which holds that frame whole.
pub(super) struct Repair<'a> {
    pub(super) source: &'a Arc<Image>,
    pub(super) rects: &'a [[i32; 4]],
}

/// Optional static underlay plane pass: bakes `steps[0..split_step]` into
/// `image` once when `bake` is true, and skips `steps[0..split_step]` when
/// drawing into the transparent overlay target.
pub(super) struct UnderlayPass<'a> {
    pub(super) image: &'a Arc<Image>,
    pub(super) split_step: usize,
    pub(super) bake: bool,
}

/// Specialized pipelines a submission remembers; past these it asks the
/// device each time.
const SUBMISSION_SETS: usize = 16;

/// Lazily resolved pipelines for one target format, cached on the stack for
/// the duration of a single submission.
struct FormatPipelines<'a> {
    gpu: &'a GpuInner,
    format: vk::Format,
    cache: [vk::Pipeline; Program::ALL.len()],
    /// Program, layout, feature set and what draws them in this submission:
    /// the specialized pipeline, or the unspecialized one while it compiles.
    sets: [(Program, vk::PipelineLayout, u32, vk::Pipeline); SUBMISSION_SETS],
    set_count: usize,
}

impl<'a> FormatPipelines<'a> {
    fn new(gpu: &'a GpuInner, format: vk::Format) -> Self {
        Self {
            gpu,
            format,
            cache: [vk::Pipeline::null(); Program::ALL.len()],
            sets: [(
                Program::Compose,
                vk::PipelineLayout::null(),
                0,
                vk::Pipeline::null(),
            ); SUBMISSION_SETS],
            set_count: 0,
        }
    }

    /// `program` on `layout` for draws that need `features`: its specialized
    /// pipeline when built, else the unspecialized one. Never waits for a
    /// specialized compile.
    fn get_for(
        &mut self,
        program: Program,
        layout: vk::PipelineLayout,
        features: u32,
    ) -> Result<vk::Pipeline> {
        let features = program.feature_set(features);
        let shared = layout == self.gpu.program_layout(program);
        if shared && features == FEATURES_ALL {
            return self.get(program);
        }
        let known = &self.sets[..self.set_count];
        if let Some(&(_, _, _, pipeline)) = known
            .iter()
            .find(|&&(p, l, f, _)| p == program && l == layout && f == features)
        {
            return Ok(pipeline);
        }
        let specialized = self
            .gpu
            .specialized(program, self.format, layout, features);
        let pipeline = match specialized {
            Some(pipeline) => pipeline,
            None if shared => self.get(program)?,
            None => self.gpu.pipeline_in(program, self.format, layout)?,
        };
        if self.set_count < SUBMISSION_SETS {
            self.sets[self.set_count] = (program, layout, features, pipeline);
            self.set_count += 1;
        }
        Ok(pipeline)
    }

    fn get(&mut self, program: Program) -> Result<vk::Pipeline> {
        let slot = &mut self.cache[program as usize];
        if *slot == vk::Pipeline::null() {
            *slot = self.gpu.pipeline(program, self.format)?;
        }
        Ok(*slot)
    }
}

/// Pushes a POD `#[repr(C)]` constant value into the shared 128-byte
/// `VERTEX | FRAGMENT` push-constant range at offset 0.
///
/// # Safety
/// `command` is in the recording state; `value` has no uninitialized padding
/// bytes.
pub(super) unsafe fn push_constants<T: Copy>(
    d: &ash::Device,
    command: vk::CommandBuffer,
    layout: vk::PipelineLayout,
    value: &T,
) {
    debug_assert!(std::mem::size_of::<T>() <= std::mem::size_of::<BlurPass>());
    // SAFETY: upheld by caller; `value` is a live reference of size `size_of::<T>()`.
    unsafe {
        let bytes = std::slice::from_raw_parts(
            std::ptr::from_ref(value).cast::<u8>(),
            std::mem::size_of::<T>(),
        );
        d.cmd_push_constants(
            command,
            layout,
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
            0,
            bytes,
        );
    }
}

/// Pushes a POD `#[repr(C)]` constant value into the `COMPUTE` push-constant
/// range at offset 0.
///
/// # Safety
/// `command` is in the recording state; `value` has no uninitialized padding
/// bytes.
pub(super) unsafe fn push_compute_constants<T: Copy>(
    d: &ash::Device,
    command: vk::CommandBuffer,
    layout: vk::PipelineLayout,
    value: &T,
) {
    debug_assert!(std::mem::size_of::<T>() <= std::mem::size_of::<FrostChainPass>());
    // SAFETY: upheld by caller; `value` is a live reference of size `size_of::<T>()`.
    unsafe {
        let bytes = std::slice::from_raw_parts(
            std::ptr::from_ref(value).cast::<u8>(),
            std::mem::size_of::<T>(),
        );
        d.cmd_push_constants(command, layout, vk::ShaderStageFlags::COMPUTE, 0, bytes);
    }
}

/// Pushes binding 0 (sampled image), binding 1 (optional frost), and binding 2
/// (optional app look) into descriptor set 1. A YCbCr image at binding 0 pushes
/// into its conversion's layout, whose binding 0 holds the immutable sampler.
///
/// # Safety
/// `command` is in the recording state and every referenced image is retained
/// until the submission completes.
unsafe fn push_images(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    image: &Image,
    nearest: bool,
    look: Option<&Image>,
    frost: Option<&Image>,
) {
    let info = |image: &Image, nearest: bool| {
        [vk::DescriptorImageInfo::default()
            .sampler(gpu.samplers[usize::from(!nearest)])
            .image_view(image.view)
            .image_layout(image.sampled_layout)]
    };
    let infos = [
        Some(info(image, nearest)),
        frost.map(|frost| info(frost, false)),
        look.map(|look| info(look, false)),
    ];
    let mut writes = [vk::WriteDescriptorSet::default(); 3];
    let mut count = 0;
    for (binding, info) in infos.iter().enumerate() {
        if let Some(info) = info {
            writes[count] = vk::WriteDescriptorSet::default()
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(info);
            count += 1;
        }
    }
    // SAFETY: upheld by caller.
    unsafe {
        gpu.push.cmd_push_descriptor_set(
            command,
            vk::PipelineBindPoint::GRAPHICS,
            gpu.layout_for(image),
            1,
            &writes[..count],
        )
    };
}

/// A native window's layers merged into its image before the frame draws:
/// `batches` name the layers' draw records, in paint order.
pub(super) struct Merge {
    pub(super) image: Arc<Image>,
    pub(super) batches: Vec<Batch>,
    /// The pixels drawn again, `[x, y, width, height]`, the rest kept as a
    /// submission drew them before; None draws the whole image.
    pub(super) area: Option<[u32; 4]>,
}

/// Renders each merge's layers into its image, or into its area, cleared
/// first, and makes the image readable by the frame's fragment shaders. Earlier submissions on
/// the queue may still sample an image: its writes wait for their reads.
///
/// # Safety
/// Recording into `command` outside any rendering; every image is retained
/// until the submission completes, and set 0 is bound.
unsafe fn record_merges(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    merges: &[Merge],
    pipeline: vk::Pipeline,
    barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) -> Result<()> {
    let d = &gpu.device;
    let fill_barriers = |barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>, to_draw: bool| {
        barriers.clear();
        barriers.extend(merges.iter().map(|merge| {
            if to_draw {
                // Cleared below: the old contents need not survive,
                // unless outside the area drawn.
                let old = match merge.area {
                    Some(_) => merge.image.sampled_layout,
                    None => vk::ImageLayout::UNDEFINED,
                };
                image_barrier(
                    merge.image.image,
                    old,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                )
                .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            } else {
                image_barrier(
                    merge.image.image,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    merge.image.sampled_layout,
                )
                .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                .dst_stage_mask(
                    vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::COMPUTE_SHADER,
                )
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
            }
        }));
    };
    // SAFETY: as the function's contract states.
    unsafe {
        fill_barriers(barriers, true);
        image_barriers(d, command, barriers.as_slice());
        let mut bound = vk::Pipeline::null();
        for merge in merges {
            let (width, height) = merge.image.size;
            // The clear and the draws stay within the render area.
            let [x, y, area_width, area_height] = merge.area.unwrap_or([0, 0, width, height]);
            let area = vk::Rect2D {
                offset: vk::Offset2D {
                    x: x as i32,
                    y: y as i32,
                },
                extent: vk::Extent2D {
                    width: area_width,
                    height: area_height,
                },
            };
            begin_color_pass(
                d,
                command,
                merge.image.view,
                (width, height),
                area,
                vk::AttachmentLoadOp::CLEAR,
                [0.0; 4],
            );
            for batch in &merge.batches {
                let wanted = match batch.image.ycbcr {
                    Some(ycbcr) => {
                        gpu.pipeline_in(Program::Compose, merge.image.format, ycbcr.layout)?
                    }
                    None => pipeline,
                };
                if bound != wanted {
                    d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, wanted);
                    bound = wanted;
                }
                push_images(gpu, command, &batch.image, batch.nearest, Some(&batch.look), None);
                d.cmd_draw(command, 4, batch.count, 0, batch.first);
            }
            d.cmd_end_rendering(command);
        }
        fill_barriers(barriers, false);
        image_barriers(d, command, barriers.as_slice());
    }
    Ok(())
}

/// What a composition records, in paint order.
pub(super) enum Step {
    Draws(Batch),
    Material(MaterialStep),
    Shapes { first: u32, count: u32 },
    TexQuads {
        image: Arc<Image>,
        nearest: bool,
        first: u32,
        count: u32,
        content: u64,
    },
}

/// SHM client pixels copied into a private image (`Gpu::upload_image`)
/// before the frame draws.
pub(super) struct Upload {
    pub(super) image: Arc<Image>,
    pub(super) frame: crate::ShmTextureFrame,
    /// No submission wrote the image yet: its contents are undefined.
    pub(super) fresh: bool,
}

/// 3D LUT texels copied into a newly allocated 3D look image
/// (`Gpu::look_image_staged`) inside the frame's command buffer before draws.
pub(super) struct LookUpload {
    pub(super) image: Arc<Image>,
    pub(super) size: u32,
    pub(super) texels_f16: Vec<u16>,
}

/// Staging kept by an idle frame between uploads; buffers larger than this are
/// freed only after `STAGING_IDLE_SHRINK_FRAMES` consecutive zero-upload frames.
const STAGING_KEPT: u64 = 16 << 20;
const STAGING_IDLE_SHRINK_FRAMES: u32 = 120;

/// How many draw, glass and clip records and path clip edges a frame's
/// record buffer holds, in that order. Each region is a power of two of at
/// least 64 records, so every region starts on a multiple of 256: any
/// device's storage offset alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Records {
    draws: usize,
    glasses: usize,
    clips: usize,
    edges: usize,
    shapes: usize,
    grad_stops: usize,
    tex_quads: usize,
    grades: usize,
    tex_indices: usize,
}

/// A path clip edge: x0, y0, x1, y1 in its clip's space.
type Edge = [f32; 4];

const _: () = {
    let mut i = 0;
    while i < Records::SIZES.len() {
        assert!(Records::SIZES[i] * 64 % 256 == 0);
        i += 1;
    }
};

impl Records {
    const SIZES: [usize; 9] = [
        std::mem::size_of::<Draw>(),
        std::mem::size_of::<Glass>(),
        std::mem::size_of::<ClipRecord>(),
        std::mem::size_of::<Edge>(),
        std::mem::size_of::<Shape>(),
        std::mem::size_of::<GradStop>(),
        std::mem::size_of::<TexQuad>(),
        std::mem::size_of::<ColorGrade>(),
        std::mem::size_of::<u32>(),
    ];

    fn counts(self) -> [usize; 9] {
        [
            self.draws,
            self.glasses,
            self.clips,
            self.edges,
            self.shapes,
            self.grad_stops,
            self.tex_quads,
            self.grades,
            self.tex_indices,
        ]
    }

    fn from_counts(
        [
            draws,
            glasses,
            clips,
            edges,
            shapes,
            grad_stops,
            tex_quads,
            grades,
            tex_indices,
        ]: [usize; 9],
    ) -> Self {
        Self {
            draws,
            glasses,
            clips,
            edges,
            shapes,
            grad_stops,
            tex_quads,
            grades,
            tex_indices,
        }
    }

    fn holds(self, wanted: Self) -> bool {
        self.counts()
            .into_iter()
            .zip(wanted.counts())
            .all(|(have, want)| want <= have)
    }

    /// Room for at least these records, never less than now.
    fn grown(self, wanted: Self) -> Self {
        let have = self.counts();
        let want = wanted.counts();
        Self::from_counts(std::array::from_fn(|i| {
            want[i].max(have[i]).next_power_of_two().max(64)
        }))
    }

    /// Each region's byte offset and length: draws, glass records, clips,
    /// edges, direct-draw shapes, gradient stops, direct-draw textured quads,
    /// client color grades, per-instance bindless texture slot indices.
    fn ranges(self) -> [(u64, u64); 9] {
        let counts = self.counts();
        let mut offset = 0u64;
        std::array::from_fn(|i| {
            let len = (counts[i] * Self::SIZES[i]) as u64;
            let range = (offset, len);
            offset += len;
            range
        })
    }

    fn size(self) -> u64 {
        let [.., (offset, range)] = self.ranges();
        offset + range
    }
}

/// A host-visible, host-coherent persistently mapped Vulkan buffer.
struct MappedBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u8,
    capacity: u64,
}

// SAFETY: `mapped` points into memory owned by this buffer; owners synchronize access.
unsafe impl Send for MappedBuffer {}

impl MappedBuffer {
    const EMPTY: Self = Self {
        buffer: vk::Buffer::null(),
        memory: vk::DeviceMemory::null(),
        mapped: std::ptr::null_mut(),
        capacity: 0,
    };

    fn new(
        gpu: &GpuInner,
        capacity: u64,
        usage: vk::BufferUsageFlags,
        what: &str,
    ) -> Result<Self> {
        let d = &gpu.device;
        let mut out = Self::EMPTY;
        // SAFETY: valid create/allocate/bind/map calls on the live device;
        // on failure `destroy` cleans up whatever was created.
        let init = unsafe {
            (|| -> Result<()> {
                out.buffer = d
                    .create_buffer(
                        &vk::BufferCreateInfo::default()
                            .size(capacity)
                            .usage(usage)
                            .sharing_mode(vk::SharingMode::EXCLUSIVE),
                        None,
                    )
                    .map_err(|e| vk_error(&format!("{what} buffer"), e))?;
                let requirements = d.get_buffer_memory_requirements(out.buffer);
                let host_coherent = vk::MemoryPropertyFlags::HOST_VISIBLE
                    | vk::MemoryPropertyFlags::HOST_COHERENT;
                let type_index = if usage.contains(vk::BufferUsageFlags::STORAGE_BUFFER) {
                    gpu.memory_type(
                        requirements.memory_type_bits,
                        vk::MemoryPropertyFlags::DEVICE_LOCAL | host_coherent,
                    )
                    .or_else(|| gpu.memory_type(requirements.memory_type_bits, host_coherent))
                } else {
                    gpu.memory_type(requirements.memory_type_bits, host_coherent)
                }
                .ok_or("Stagecraft found no host-visible memory")?;
                out.memory = d
                    .allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(requirements.size)
                            .memory_type_index(type_index),
                        None,
                    )
                    .map_err(|e| vk_error(&format!("{what} memory"), e))?;
                d.bind_buffer_memory(out.buffer, out.memory, 0)
                    .map_err(|e| vk_error(&format!("bind {what} memory"), e))?;
                out.mapped = d
                    .map_memory(out.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
                    .map_err(|e| vk_error(&format!("map {what} memory"), e))?
                    .cast();
                out.capacity = capacity;
                Ok(())
            })()
        };
        if let Err(err) = init {
            // SAFETY: nothing uses these handles yet.
            unsafe { out.destroy(d) };
            return Err(err);
        }
        Ok(out)
    }

    /// Destroys the buffer and frees its memory, resetting `self` to `EMPTY`.
    ///
    /// # Safety
    /// No pending GPU work references `self.buffer`.
    unsafe fn destroy(&mut self, d: &ash::Device) {
        // SAFETY: upheld by caller; Vulkan ignores null handles.
        unsafe {
            d.destroy_buffer(self.buffer, None);
            d.free_memory(self.memory, None);
        }
        *self = Self::EMPTY;
    }
}

/// Maps a CPU-backed SHM format to its native Vulkan image format and whether
/// the sampled image view forces alpha to 1.0 (`ComponentSwizzle::ONE`).
fn shm_vk_format(format: crate::client_buffer::ShmPixelFormat) -> (vk::Format, bool) {
    match format {
        crate::client_buffer::ShmPixelFormat::Rgba8 => (vk::Format::R8G8B8A8_UNORM, false),
        crate::client_buffer::ShmPixelFormat::Rgbx8 => (vk::Format::R8G8B8A8_UNORM, true),
        crate::client_buffer::ShmPixelFormat::Bgra8 => (vk::Format::B8G8R8A8_UNORM, false),
        crate::client_buffer::ShmPixelFormat::Bgrx8 => (vk::Format::B8G8R8A8_UNORM, true),
    }
}

/// Planned copy regions inside `RecordScratch::upload_regions` for one SHM upload.
struct UploadPlan {
    regions: std::ops::Range<usize>,
    /// True when the destination image preserves pixels outside `regions`
    /// (`SHADER_READ_ONLY_OPTIMAL` -> `TRANSFER_DST_OPTIMAL`).
    partial: bool,
}

/// Reusable per-frame scratch buffers for command recording, avoiding
/// per-submission heap allocations.
#[derive(Default)]
struct RecordScratch {
    acquire: Vec<vk::ImageMemoryBarrier2<'static>>,
    release: Vec<vk::ImageMemoryBarrier2<'static>>,
    repair_regions: Vec<vk::ImageCopy>,
    upload_plans: Vec<UploadPlan>,
    upload_regions: Vec<vk::BufferImageCopy>,
    look_copies: Vec<u64>,
    async_upload_mask: Vec<bool>,
    async_to_copy: Vec<vk::ImageMemoryBarrier2<'static>>,
    async_release: Vec<vk::ImageMemoryBarrier2<'static>>,
    bindless_table: BindlessTable,
    bindless_infos: Vec<vk::DescriptorImageInfo>,
    frost_done: Vec<bool>,
    batch_materials: Vec<usize>,
    chained_materials: Vec<usize>,
    material_barriers: Vec<vk::ImageMemoryBarrier2<'static>>,
    merge_barriers: Vec<vk::ImageMemoryBarrier2<'static>>,
    upload_barriers: Vec<vk::ImageMemoryBarrier2<'static>>,
}

/// Command resources for one submission in flight.
pub(super) struct Frame {
    gpu: Arc<GpuInner>,
    command: vk::CommandBuffer,
    /// Command buffer on `GpuInner::upload_queue` when async uploads are enabled.
    upload_command: vk::CommandBuffer,
    /// Timeline semaphore value of this frame's pending async upload (0 if none).
    upload_timeline_value: u64,
    /// Draw records, glass records, clips, then edges (`Records`).
    draws: MappedBuffer,
    records: Records,
    draws_set: vk::DescriptorSet,
    /// Per-frame bindless sampled-image descriptor set (null if unsupported).
    bindless_set: vk::DescriptorSet,
    /// Per-instance packed bindless texture slot indices (`tex_quads` then `draws`),
    /// kept outside `scratch` so `PassRecorder` can read it while mutating `scratch`.
    tex_slots: Vec<u32>,
    wait: vk::Semaphore,
    signal: vk::Semaphore,
    /// Signalled by every submission: completion stays known when its
    /// sync file could not be exported or copied.
    fence: vk::Fence,
    /// A submission was made and has not been seen complete.
    pub(super) in_flight: bool,
    /// `signal` was signalled with nothing to wait for it (its export
    /// failed): it is replaced before the next submission.
    signal_spent: bool,
    /// The submission's completion, while it may still run.
    pending: Option<OwnedFd>,
    pub(super) serial: u64,
    /// What the submission reads or writes, released when it completed.
    keep: Vec<Arc<Image>>,
    /// Reusable command-recording scratch vectors.
    scratch: RecordScratch,
    /// Host-visible source of the frame's uploads; empty until one.
    staging: MappedBuffer,
    /// Consecutive zero-upload frames while `staging.capacity > STAGING_KEPT`.
    staging_idle_frames: u32,
    /// Where the backdrop sample shader writes; empty until a sample is due.
    samples: MappedBuffer,
    /// The samples the pending submission writes: request id, grid, first
    /// cell.
    sampling: Vec<(u32, [u32; 2], u32)>,
    /// Samples of completed submissions, until the composer takes them.
    pub(super) sampled: Vec<crate::backdrop_sample::BackdropSample>,
    /// GPU timestamps of the pending submission (`gpu_timing`); null
    /// unless timing.
    queries: vk::QueryPool,
    /// The kind of each part the pending submission's timestamps end.
    query_kinds: Vec<u8>,
    /// Draw instances the pending submission draws.
    query_instances: u32,
    /// Last completed submission's GPU duration in microseconds (when timing is enabled).
    #[cfg(test)]
    last_gpu_us: Option<f64>,
    #[cfg(test)]
    last_draw_calls: u32,
    #[cfg(test)]
    last_push_descriptors: u32,
    #[cfg(test)]
    last_used_async_upload: bool,
}

/// Copies `src` into `dst` at byte offset `offset`.
///
/// # Safety
/// `dst.add(offset)` must be aligned for `T`, writable for `src.len()` items,
/// and non-overlapping with `src`.
unsafe fn copy_records<T>(dst: *mut u8, offset: u64, src: &[T]) {
    if !src.is_empty() {
        // SAFETY: upheld by caller.
        unsafe {
            std::ptr::copy_nonoverlapping(
                src.as_ptr(),
                dst.add(offset as usize).cast::<T>(),
                src.len(),
            );
        }
    }
}

/// GPU timing, a diagnostic: a timestamp after each part of a submission,
/// summed per kind of part and logged every 1000 submissions.
mod gpu_timing {
    use std::sync::Mutex;

    pub(super) const SLOTS: u32 = 512;
    /// What ran between a timestamp and the one before it.
    pub(super) const UPLOADS: u8 = 0;
    pub(super) const MERGES: u8 = 1;
    pub(super) const CLEAR: u8 = 2;
    pub(super) const DRAWS: u8 = 3;
    pub(super) const FROST: u8 = 4;
    pub(super) const GLASS: u8 = 5;
    pub(super) const WINDOW_GLASS: u8 = 6;
    pub(super) const REPAIR: u8 = 7;
    /// Draw batches by what they show: `DRAWS` shell slices drawn pixel for
    /// pixel, then placed slices, client textures and windows.
    pub(super) const DRAWS_PLACED: u8 = 8;
    pub(super) const DRAWS_TEXTURE: u8 = 9;
    pub(super) const DRAWS_WINDOW: u8 = 10;
    /// Backdrop samples: their redraws, reads and restoring redraws.
    pub(super) const SAMPLES: u8 = 11;
    const KINDS: usize = 12;
    const NAMES: [&str; KINDS] = [
        "uploads",
        "merges",
        "clear",
        "draws",
        "frosts",
        "glass",
        "window_glass",
        "repair",
        "draws_placed",
        "draws_texture",
        "draws_window",
        "samples",
    ];

    struct Sums {
        frames: u64,
        total: f64,
        parts: [f64; KINDS],
        counts: [u64; KINDS],
        instances: u64,
    }

    static SUMS: Mutex<Sums> = Mutex::new(Sums {
        frames: 0,
        total: 0.0,
        parts: [0.0; KINDS],
        counts: [0; KINDS],
        instances: 0,
    });

    /// Adds one submission: `ticks[0]` starts it, `ticks[i]` ends a part of
    /// kind `kinds[i - 1]`. `instances` counts its draw instances.
    pub(super) fn add(ticks: &[u64], kinds: &[u8], instances: u32, period_ns: f32) {
        if ticks.len() < 2 || kinds.len() + 1 != ticks.len() {
            return;
        }
        let us = |a: u64, b: u64| b.wrapping_sub(a) as f64 * f64::from(period_ns) / 1000.0;
        let mut sums = SUMS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sums.frames += 1;
        sums.total += us(ticks[0], ticks[ticks.len() - 1]);
        sums.instances += u64::from(instances);
        for (index, &kind) in kinds.iter().enumerate() {
            sums.parts[kind as usize] += us(ticks[index], ticks[index + 1]);
            sums.counts[kind as usize] += 1;
        }
        if sums.frames == 1000 {
            let f = sums.frames as f64;
            let parts: Vec<String> = (0..KINDS)
                .map(|kind| {
                    format!(
                        "{}={:.1}us/{:.3}",
                        NAMES[kind],
                        sums.parts[kind] / f,
                        sums.counts[kind] as f64 / f
                    )
                })
                .collect();
            tracing::info!(
                frames = sums.frames,
                total_us = format!("{:.0}", sums.total / f),
                instances = format!("{:.1}", sums.instances as f64 / f),
                parts = parts.join(" "),
                "Stagecraft GPU time per submission (part=time/count)"
            );
            *sums = Sums {
                frames: 0,
                total: 0.0,
                parts: [0.0; KINDS],
                counts: [0; KINDS],
                instances: 0,
            };
        }
    }
}

// SAFETY: `mapped` points into memory this frame owns; the frame is used by
// one thread at a time behind the composer's lock.
unsafe impl Send for Frame {}

impl Drop for Frame {
    fn drop(&mut self) {
        if self.in_flight {
            self.wait_fence();
        }
        if self.upload_timeline_value != 0 {
            if let Some(uq) = &self.gpu.upload_queue {
                uq.wait_upload(&self.gpu.device, self.upload_timeline_value);
            }
            self.upload_timeline_value = 0;
        }
        let d = &self.gpu.device;
        // SAFETY: the submission completed (above); the objects belong to
        // this frame. The descriptor sets return with their pools, which are
        // created without FREE_DESCRIPTOR_SET.
        unsafe {
            d.destroy_semaphore(self.wait, None);
            d.destroy_semaphore(self.signal, None);
            d.destroy_fence(self.fence, None);
            self.draws.destroy(d);
            self.staging.destroy(d);
            self.samples.destroy(d);
            d.destroy_query_pool(self.queries, None);
            d.free_command_buffers(self.gpu.command_pool, &[self.command]);
            if self.upload_command != vk::CommandBuffer::null()
                && let Some(uq) = &self.gpu.upload_queue
            {
                let pool = lock(&uq.command_pool);
                d.free_command_buffers(*pool, &[self.upload_command]);
            }
        }
    }
}

/// Whether `fd` became readable within `timeout_ms` (0 polls, -1 waits until it does).
pub(super) fn wait_fd(fd: BorrowedFd<'_>, timeout_ms: i32) -> bool {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let deadline = (timeout_ms >= 0)
        .then(|| std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64));
    loop {
        // An interrupted wait resumes with what is left of the timeout.
        let left = deadline.map_or(-1, |deadline| {
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
                .min(i32::MAX as u128) as i32
        });
        // SAFETY: one valid pollfd.
        let result = unsafe { libc::poll(&mut poll, 1, left) };
        if result >= 0 {
            return result > 0;
        }
        match std::io::Error::last_os_error().kind() {
            // Interrupted with time left (or no limit): wait again.
            std::io::ErrorKind::Interrupted if left != 0 => {}
            // poll could not allocate: an unbounded wait tries again.
            std::io::ErrorKind::OutOfMemory if timeout_ms < 0 => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            _ => return false,
        }
    }
}

impl Frame {
    pub(super) fn new(gpu: &Gpu) -> Result<Self> {
        let gpu = Arc::clone(&gpu.0);
        let d = &gpu.device;
        // SAFETY: allocations on the live device; Drop frees what was made.
        let command = unsafe {
            d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(gpu.command_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }
        .map_err(|e| vk_error("command buffer", e))?[0];
        // Diagnostic: names the composer's buffers in validation reports.
        if std::env::var_os("DENIAL_VULKAN_VALIDATION").is_some() {
            tracing::info!(?command, "Stagecraft frame command buffer");
        }
        let mut frame = Self {
            gpu: Arc::clone(&gpu),
            command,
            upload_command: vk::CommandBuffer::null(),
            upload_timeline_value: 0,
            draws: MappedBuffer::EMPTY,
            records: Records::default(),
            draws_set: vk::DescriptorSet::null(),
            bindless_set: vk::DescriptorSet::null(),
            tex_slots: Vec::new(),
            wait: vk::Semaphore::null(),
            signal: vk::Semaphore::null(),
            fence: vk::Fence::null(),
            in_flight: false,
            signal_spent: false,
            pending: None,
            serial: 0,
            keep: Vec::new(),
            scratch: RecordScratch::default(),
            staging: MappedBuffer::EMPTY,
            staging_idle_frames: 0,
            samples: MappedBuffer::EMPTY,
            sampling: Vec::new(),
            sampled: Vec::new(),
            queries: vk::QueryPool::null(),
            query_kinds: Vec::new(),
            query_instances: 0,
            #[cfg(test)]
            last_gpu_us: None,
            #[cfg(test)]
            last_draw_calls: 0,
            #[cfg(test)]
            last_push_descriptors: 0,
            #[cfg(test)]
            last_used_async_upload: false,
        };
        // SAFETY: as above.
        unsafe {
            frame.wait = d
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                .map_err(|e| vk_error("wait semaphore", e))?;
            frame.signal = export_semaphore(d)?;
            frame.fence = d
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(|e| vk_error("frame fence", e))?;
            let layouts = [gpu.draws_layout];
            frame.draws_set = d
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(gpu.descriptor_pool)
                        .set_layouts(&layouts),
                )
                .map_err(|e| vk_error("draw descriptor set", e))?[0];
            if gpu.bindless_slots > 0 {
                let bindless_layouts = [gpu.bindless_set_layout];
                frame.bindless_set = d
                    .allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(gpu.bindless_descriptor_pool)
                            .set_layouts(&bindless_layouts),
                    )
                    .map_err(|e| vk_error("bindless descriptor set", e))?[0];
            }
            if let Some(uq) = &gpu.upload_queue {
                let pool = lock(&uq.command_pool);
                frame.upload_command = d
                    .allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(*pool)
                            .level(vk::CommandBufferLevel::PRIMARY)
                            .command_buffer_count(1),
                    )
                    .map_err(|e| vk_error("upload command buffer", e))?[0];
            }
        }
        frame.reserve(Records::from_counts([1; 9]))?;
        if gpu.timing.is_some() {
            // SAFETY: a query pool on the live device; Drop destroys it.
            frame.queries = unsafe {
                d.create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(gpu_timing::SLOTS),
                    None,
                )
            }
            .map_err(|e| vk_error("timestamp queries", e))?;
        }
        Ok(frame)
    }

    /// Test hook: the frame is in flight on a submission that never ends
    /// (its fence is never submitted); `completion` stands for its sync
    /// file.
    #[cfg(test)]
    pub(super) fn set_stuck(&mut self, completion: OwnedFd) {
        self.pending = Some(completion);
        self.in_flight = true;
    }

    /// Test hook: the stuck submission ended.
    #[cfg(test)]
    pub(super) fn unstick(&mut self) {
        self.completed();
    }

    /// Forgets the submission's sync file, as when it could not be copied:
    /// only the fence tells completion.
    #[cfg(test)]
    pub(super) fn forget_completion(&mut self) {
        self.pending = None;
    }

    /// This frame's Vulkan fence handle, for waiting outside the state lock
    /// (`Gpu::wait_fence`).
    pub(super) fn fence_handle(&self) -> vk::Fence {
        self.fence
    }

    /// A copy of the pending submission's completion, None when the frame
    /// has none.
    pub(super) fn pending_completion(&self) -> Option<OwnedFd> {
        if !self.in_flight {
            return None;
        }
        self.pending
            .as_ref()
            .and_then(|fd| duplicate(fd.as_fd()).ok())
    }

    /// Whether the last submission completed; true when none is pending.
    /// Releases what it held once it has.
    pub(super) fn idle(&mut self) -> bool {
        if self.in_flight {
            // The sync file signals before the fence (signal operation
            // order): only the fence says the submission is over.
            // SAFETY: the fence belongs to this frame's device.
            match unsafe { self.gpu.device.get_fence_status(self.fence) } {
                Ok(true) => self.completed(),
                Ok(false) => return false,
                Err(error) => {
                    vk_error("frame fence", error);
                    return false;
                }
            }
        }
        if self.upload_timeline_value != 0 {
            if let Some(uq) = &self.gpu.upload_queue {
                if !uq.upload_done(&self.gpu.device, self.upload_timeline_value) {
                    return false;
                }
            }
            self.upload_timeline_value = 0;
        }
        self.keep.clear();
        true
    }

    /// Blocks until any in-flight submission on this frame completes.
    pub(super) fn wait_idle(&mut self) {
        if self.in_flight {
            self.wait_fence();
        }
        if self.upload_timeline_value != 0 {
            if let Some(uq) = &self.gpu.upload_queue {
                uq.wait_upload(&self.gpu.device, self.upload_timeline_value);
            }
            self.upload_timeline_value = 0;
        }
    }

    /// Waits until the submission is over: it completed, or the device is
    /// lost (its objects may then be destroyed). The wait ends: a GPU that
    /// stops completing work is reset, which signals or loses.
    fn wait_fence(&mut self) {
        loop {
            // SAFETY: the fence belongs to this frame's device.
            match unsafe {
                self.gpu
                    .device
                    .wait_for_fences(&[self.fence], true, u64::MAX)
            } {
                Ok(()) => {
                    self.completed();
                    return;
                }
                Err(vk::Result::ERROR_DEVICE_LOST) => {
                    vk_error("frame fence", vk::Result::ERROR_DEVICE_LOST);
                    self.in_flight = false;
                    self.pending = None;
                    self.sampling.clear();
                    return;
                }
                // Out of memory for the wait itself: the fence may still say
                // the work is over; until then what it uses stays held.
                Err(_) => {
                    // SAFETY: the fence belongs to this frame's device.
                    match unsafe { self.gpu.device.get_fence_status(self.fence) } {
                        Ok(true) => {
                            self.completed();
                            return;
                        }
                        Err(vk::Result::ERROR_DEVICE_LOST) => {
                            vk_error("frame fence", vk::Result::ERROR_DEVICE_LOST);
                            self.in_flight = false;
                            self.pending = None;
                            self.sampling.clear();
                            return;
                        }
                        _ => std::thread::sleep(std::time::Duration::from_millis(1)),
                    }
                }
            }
        }
    }

    /// The submission completed: what it held and measured is released.
    fn completed(&mut self) {
        self.in_flight = false;
        self.pending = None;
        self.upload_timeline_value = 0;
        {
            if let Some(period) = self.gpu.timing
                && !self.query_kinds.is_empty()
            {
                let mut ticks = vec![0u64; self.query_kinds.len() + 1];
                // SAFETY: the submission that wrote these completed.
                if unsafe {
                    self.gpu.device.get_query_pool_results(
                        self.queries,
                        0,
                        &mut ticks,
                        vk::QueryResultFlags::TYPE_64,
                    )
                }
                .is_ok()
                {
                    #[cfg(test)]
                    if ticks.len() >= 2 {
                        let elapsed = ticks[ticks.len() - 1].wrapping_sub(ticks[0]) as f64
                            * f64::from(period)
                            / 1000.0;
                        self.last_gpu_us = Some(elapsed);
                    }
                    gpu_timing::add(&ticks, &self.query_kinds, self.query_instances, period);
                }
                self.query_kinds.clear();
            }
        }
        if !self.sampling.is_empty() {
            let cells = self.samples.mapped.cast::<[f32; 4]>().cast_const();
            for (id, [columns, rows], first) in self.sampling.drain(..) {
                let count = (columns * rows) as usize;
                // SAFETY: the submission that wrote these cells completed;
                // `dispatch_sample` kept them inside the buffer.
                let values =
                    unsafe { std::slice::from_raw_parts(cells.add(first as usize), count) };
                self.sampled.push(crate::backdrop_sample::BackdropSample {
                    id,
                    columns: columns as u8,
                    rows: rows as u8,
                    cells: values.to_vec(),
                });
            }
        }
        self.keep.clear();
    }

    /// Request ids whose samples the pending submission writes.
    pub(super) fn sampling_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.sampling.iter().map(|&(id, ..)| id)
    }

    /// Whether this frame has an in-flight submission writing backdrop samples.
    pub(super) fn has_pending_samples(&self) -> bool {
        self.in_flight && !self.sampling.is_empty()
    }

    /// Makes room for a frame's backdrop samples.
    fn ensure_sample_buffer(&mut self) -> Result<()> {
        let capacity = SAMPLE_BYTES;
        if self.samples.capacity >= capacity {
            return Ok(());
        }
        let d = &self.gpu.device;
        // SAFETY: the frame is idle: nothing pending reads the old buffer.
        unsafe { self.samples.destroy(d) };
        self.samples = MappedBuffer::new(
            &self.gpu,
            capacity,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            "backdrop samples",
        )?;
        Ok(())
    }

    /// Makes the frame's backdrop samples visible to the host, which reads
    /// them once the submission completes.
    ///
    /// # Safety
    /// `command` is recording, outside rendering.
    unsafe fn finish_samples(&self, command: vk::CommandBuffer) {
        if self.sampling.is_empty() {
            return;
        }
        let host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
            .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // SAFETY: upheld by the caller.
        unsafe {
            self.gpu.device.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default().memory_barriers(&host),
            );
        }
    }

    #[cfg(test)]
    pub(super) fn wait_and_take_gpu_us(&mut self) -> Option<f64> {
        if self.in_flight {
            self.wait_fence();
        }
        self.last_gpu_us.take()
    }

    #[cfg(test)]
    pub(super) fn last_draw_calls(&self) -> u32 {
        self.last_draw_calls
    }

    #[cfg(test)]
    pub(super) fn last_push_descriptors(&self) -> u32 {
        self.last_push_descriptors
    }

    #[cfg(test)]
    pub(super) fn last_used_async_upload(&self) -> bool {
        self.last_used_async_upload
    }

    fn reserve(&mut self, wanted: Records) -> Result<()> {
        if self.records.holds(wanted) {
            return Ok(());
        }
        let records = self.records.grown(wanted);
        // SAFETY: the frame is idle (only called while recording); the old
        // buffer is no longer referenced by pending work.
        unsafe { self.draws.destroy(&self.gpu.device) };
        self.records = Records::default();
        self.draws = MappedBuffer::new(
            &self.gpu,
            records.size(),
            vk::BufferUsageFlags::STORAGE_BUFFER,
            "draw",
        )?;
        let infos = records.ranges().map(|(offset, range)| {
            [vk::DescriptorBufferInfo::default()
                .buffer(self.draws.buffer)
                .offset(offset)
                .range(range)]
        });
        let writes: [_; 9] = std::array::from_fn(|binding| {
            vk::WriteDescriptorSet::default()
                .dst_set(self.draws_set)
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&infos[binding])
        });
        // SAFETY: `self.draws_set` and `self.draws.buffer` are live.
        unsafe { self.gpu.device.update_descriptor_sets(&writes, &[]) };
        self.records = records;
        Ok(())
    }

    /// Makes the staging buffer hold `bytes`. Buffers larger than
    /// `STAGING_KEPT` are shrunk only after `STAGING_IDLE_SHRINK_FRAMES`
    /// consecutive zero-upload submissions so 1440p/4K SHM windows do not
    /// thrash staging allocations.
    fn reserve_staging(&mut self, bytes: u64) -> Result<()> {
        if bytes > 0 {
            self.staging_idle_frames = 0;
            if bytes <= self.staging.capacity {
                return Ok(());
            }
            // SAFETY: the frame is idle; no pending work reads the old buffer.
            unsafe { self.staging.destroy(&self.gpu.device) };
            let capacity = bytes.next_power_of_two().max(64 << 10);
            self.staging = MappedBuffer::new(
                &self.gpu,
                capacity,
                vk::BufferUsageFlags::TRANSFER_SRC,
                "staging",
            )?;
            return Ok(());
        }
        if self.staging.capacity > STAGING_KEPT {
            self.staging_idle_frames = self.staging_idle_frames.saturating_add(1);
            if self.staging_idle_frames >= STAGING_IDLE_SHRINK_FRAMES {
                // SAFETY: the frame is idle; no pending work reads the old buffer.
                unsafe { self.staging.destroy(&self.gpu.device) };
                self.staging_idle_frames = 0;
            }
        } else {
            self.staging_idle_frames = 0;
        }
        Ok(())
    }

    /// Records and submits one composition into `target`, which is cleared
    /// first: `steps` in order, drawing `draws` and `glasses`. `wait` is a
    /// sync_file the submission waits for before any command. Returns the
    /// submission's completion sync_file. The frame must be idle.
    ///
    /// A transparent overlay draws from draw `from` up. Its materials' frosts
    /// are made from `backdrop`, an image of the target's size and use, into
    /// whose area (as `area`) the steps first draw from the start, up to the
    /// last material made again.
    #[cfg(test)]
    pub(super) fn submit(
        &mut self,
        serial: u64,
        target: &Arc<Image>,
        draws: &[Draw],
        glasses: &[Glass],
        clips: &[ClipRecord],
        edges: &[Edge],
        merges: &[Merge],
        steps: &[Step],
        uploads: &[Upload],
        area: [i32; 4],
        from: u32,
        backdrop: Option<(&Arc<Image>, [i32; 4])>,
        repair: Option<Repair<'_>>,
        wait: Option<OwnedFd>,
    ) -> Result<Option<OwnedFd>> {
        self.submit_with_shapes(
            serial,
            target,
            draws,
            glasses,
            &[],
            None,
            clips,
            edges,
            &[],
            &[],
            &[],
            &[],
            [[0.0; 4]; 2],
            merges,
            steps,
            uploads,
            &[],
            area,
            from,
            None,
            backdrop,
            repair,
            &[],
            wait,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_with_shapes(
        &mut self,
        serial: u64,
        target: &Arc<Image>,
        draws: &[Draw],
        glasses: &[Glass],
        flat_overlays: &[[f32; 4]],
        flat_covers: Option<&[Option<[i32; 4]>]>,
        clips: &[ClipRecord],
        edges: &[Edge],
        shapes: &[Shape],
        grad_stops: &[GradStop],
        tex_quads: &[TexQuad],
        grades: &[ColorGrade],
        direct_ndc: [[f32; 4]; 2],
        merges: &[Merge],
        steps: &[Step],
        uploads: &[Upload],
        look_uploads: &[LookUpload],
        area: [i32; 4],
        from: u32,
        cover_strip: Option<(u32, [i32; 4])>,
        backdrop: Option<(&Arc<Image>, [i32; 4])>,
        repair: Option<Repair<'_>>,
        samples: &[SampleJob],
        wait: Option<OwnedFd>,
    ) -> Result<Option<OwnedFd>> {
        self.submit_with_shapes_and_bands(
            serial,
            target,
            draws,
            glasses,
            flat_overlays,
            flat_covers,
            clips,
            edges,
            shapes,
            grad_stops,
            tex_quads,
            grades,
            direct_ndc,
            merges,
            steps,
            uploads,
            look_uploads,
            area,
            None,
            from,
            cover_strip.map(|(cover, rect)| (cover, rect, false)),
            None,
            backdrop,
            repair,
            samples,
            wait,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_with_shapes_and_bands(
        &mut self,
        serial: u64,
        target: &Arc<Image>,
        draws: &[Draw],
        glasses: &[Glass],
        flat_overlays: &[[f32; 4]],
        flat_covers: Option<&[Option<[i32; 4]>]>,
        clips: &[ClipRecord],
        edges: &[Edge],
        shapes: &[Shape],
        grad_stops: &[GradStop],
        tex_quads: &[TexQuad],
        grades: &[ColorGrade],
        direct_ndc: [[f32; 4]; 2],
        merges: &[Merge],
        steps: &[Step],
        uploads: &[Upload],
        look_uploads: &[LookUpload],
        area: [i32; 4],
        extra_area: Option<[i32; 4]>,
        from: u32,
        cover_strip: Option<(u32, [i32; 4], bool)>,
        underlay: Option<UnderlayPass<'_>>,
        backdrop: Option<(&Arc<Image>, [i32; 4])>,
        repair: Option<Repair<'_>>,
        samples: &[SampleJob],
        wait: Option<OwnedFd>,
    ) -> Result<Option<OwnedFd>> {
        debug_assert!(!self.in_flight);
        if self.upload_timeline_value != 0 {
            if let Some(uq) = &self.gpu.upload_queue {
                uq.wait_upload(&self.gpu.device, self.upload_timeline_value);
            }
            self.upload_timeline_value = 0;
        }
        let d = &self.gpu.device;
        if self.signal_spent {
            // SAFETY: the frame is idle: nothing waits on the old semaphore.
            unsafe {
                let fresh = export_semaphore(d)?;
                d.destroy_semaphore(std::mem::replace(&mut self.signal, fresh), None);
            }
            self.signal_spent = false;
        }
        // SAFETY: the frame is idle: its fence is not in use.
        unsafe { d.reset_fences(&[self.fence]) }.map_err(|e| vk_error("reset frame fence", e))?;
        self.sampling.clear();
        if !samples.is_empty() {
            self.ensure_sample_buffer()?;
        }
        // What the frame redraws (left, top, right, bottom target pixels, as
        // `FrostPlan::region`):
        // the whole target replaces its contents, part of it keeps the rest,
        // nothing leaves the target alone.
        let (width, height) = target.size;
        let extra_area = extra_area
            .map(|r| target_to_vk_rect(r, (width, height)))
            .filter(|&r| !is_empty_rect(r));
        let whole = extra_area.is_none()
            && area[0] <= 0
            && area[1] <= 0
            && area[2] >= width as i32
            && area[3] >= height as i32;
        let area = target_to_vk_rect(area, (width, height));
        let draws_target = !is_empty_rect(area) || extra_area.is_some();
        let from_step = underlay
            .as_ref()
            .map_or(0, |u| u.split_step.min(steps.len()));
        let underlay_bake = underlay
            .as_ref()
            .filter(|u| u.bake && u.split_step > 0 && u.split_step <= steps.len() && u.image.size == target.size);
        let backdrop_last = steps
            .iter()
            .enumerate()
            .rposition(|(idx, step)| {
                idx >= from_step
                    && matches!(
                        step,
                        Step::Material(m)
                            if m.fresh
                                && m.frozen.is_none()
                                && m.chain_from.is_none()
                                && m.direct_source.is_none()
                    )
            })
            .map_or(0, |last| last + 1);
        let backdrop = backdrop
            .map(|(image, reads)| (image, target_to_vk_rect(reads, (width, height))))
            .filter(|&(image, reads)| {
                draws_target
                    && backdrop_last > 0
                    && !is_empty_rect(reads)
                    && image.size == target.size
            });
        // When an underlay plane is active and copyable, initialize `backdrop`
        // by copying `reads` from the baked underlay image instead of redrawing
        // `steps[0..from_step]` (which avoids re-rendering the static prefix
        // and prevents corrupting cached frosts below `from_step`).
        let backdrop_copies_underlay = matches!(
            (&underlay, &backdrop),
            (Some(u), Some((image, _)))
                if from_step > 0
                    && u.image.copyable
                    && image.copyable
                    && u.image.format == image.format
                    && u.image.size == image.size
        );
        let underlay_sampled = underlay.as_ref().is_some_and(|u| {
            steps.iter().skip(from_step).any(|step| {
                matches!(
                    step,
                    Step::Material(m)
                        if m.fresh
                            && m.frozen.is_none()
                            && m.direct_source
                                .as_ref()
                                .is_some_and(|src| Arc::ptr_eq(&src.image, u.image))
                )
            })
        });
        let underlay_read = underlay_sampled || backdrop_copies_underlay;
        let underlay_bake_read = underlay_bake.is_some() && underlay_read;
        let underlay_read_unbaked =
            underlay.is_some() && underlay_bake.is_none() && underlay_read;
        // When an underlay is already baked and neither backdrop nor samples
        // read steps below `from_step`, skip retaining or binding them.
        let skip_steps_below = if underlay_bake.is_none()
            && (backdrop.is_none() || backdrop_copies_underlay)
            && samples.is_empty()
        {
            from_step
        } else {
            0
        };
        // The rest of what the frame changes comes from the buffer shown
        // before it, copied in before the frame draws.
        let repair = repair.filter(|repair| {
            draws_target
                && !whole
                && !repair.rects.is_empty()
                && target.copyable
                && repair.source.copyable
                && repair.source.size == target.size
                && repair.source.format == target.format
                && !Arc::ptr_eq(repair.source, target)
        });
        self.scratch.repair_regions.clear();
        if let Some(repair) = &repair {
            for &rect in repair.rects {
                let r = target_to_vk_rect(rect, (width, height));
                if is_empty_rect(r) {
                    continue;
                }
                let offset = vk::Offset3D {
                    x: r.offset.x,
                    y: r.offset.y,
                    z: 0,
                };
                self.scratch.repair_regions.push(
                    vk::ImageCopy::default()
                        .src_subresource(color_layers())
                        .dst_subresource(color_layers())
                        .src_offset(offset)
                        .dst_offset(offset)
                        .extent(vk::Extent3D {
                            width: r.extent.width,
                            height: r.extent.height,
                            depth: 1,
                        }),
                );
            }
        }
        let repair = repair.filter(|_| !self.scratch.repair_regions.is_empty());
        let scene = SubmitScene {
            draws,
            glasses,
            flat_overlays,
            flat_covers,
            clips,
            edges,
            shapes,
            grad_stops,
            tex_quads,
            grades,
            direct_ndc,
        };
        self.reserve(scene.records())?;
        // Each SHM upload and staged 3D look LUT, packed into staging in order.
        self.scratch.upload_plans.clear();
        self.scratch.upload_regions.clear();
        self.scratch.look_copies.clear();
        let mut staged_bytes = 0u64;
        for upload in uploads {
            let (width, height) = upload.image.size;
            if (width, height) != (upload.frame.width(), upload.frame.height()) {
                return Err("Stagecraft: upload into an image of another size".into());
            }
            let plan = plan_shm_upload(
                width,
                height,
                upload.fresh,
                upload.image.last_shm_revision.load(Ordering::Acquire),
                upload.frame.previous_revision(),
                upload.frame.dirty_rects(),
                &mut self.scratch.upload_regions,
                &mut staged_bytes,
            );
            self.scratch.upload_plans.push(plan);
        }
        for look in look_uploads {
            // R16G16B16A16_SFLOAT texel block size is 8 bytes.
            staged_bytes = staged_bytes.next_multiple_of(8);
            self.scratch.look_copies.push(staged_bytes);
            staged_bytes += (look.texels_f16.len() * 2) as u64;
        }
        self.reserve_staging(staged_bytes)?;
        for (upload, plan) in uploads.iter().zip(&self.scratch.upload_plans) {
            let direct = upload.image.matches_shm_format(upload.frame.format());
            // SAFETY: staging holds `staged_bytes`, and no pending work
            // reads it (the frame is idle).
            unsafe {
                stage_shm_regions(
                    self.staging.mapped,
                    upload.frame.raw_pixels(),
                    upload.frame.width(),
                    upload.frame.format(),
                    direct,
                    &self.scratch.upload_regions[plan.regions.clone()],
                );
            }
        }
        for (look, &offset) in look_uploads.iter().zip(&self.scratch.look_copies) {
            // SAFETY: staging holds `staged_bytes`, `offset` is 8-byte aligned,
            // and no pending work reads it (the frame is idle).
            unsafe { copy_records(self.staging.mapped, offset, &look.texels_f16) };
        }
        // Populate the per-frame Vulkan 1.2 bindless sampled-image table and
        // per-instance slot indices (TexQuads first, then multi-batch simple
        // slice Draws). Any YCbCr image or overflow beyond BINDLESS_SLOTS stays
        // `BINDLESS_NONE` and automatically falls back to push descriptors.
        let use_bindless = self.bindless_set != vk::DescriptorSet::null() && !bindless_disabled();
        self.scratch.bindless_table.clear();
        self.tex_slots.clear();
        self.tex_slots
            .resize(scene.tex_quads.len() + scene.draws.len(), BINDLESS_NONE);
        if use_bindless {
            // Register consecutive `Step::TexQuads` runs (>= 2 steps) so
            // multi-texture runs (e.g. icon grids, emoji + text) collapse into
            // one instanced bindless draw while single-texture steps (full-screen
            // wallpapers, single glyph-atlas text runs) keep direct push
            // descriptors without `nonuniformEXT` waterfall loops or sampler
            // branching.
            let is_bindless_tex_step = |idx: usize| -> bool {
                if idx < skip_steps_below {
                    return false;
                }
                matches!(
                    steps.get(idx),
                    Some(Step::TexQuads { image, count, .. }) if *count > 0 && image.ycbcr.is_none()
                )
            };
            for (step_idx, step) in steps.iter().enumerate() {
                if !is_bindless_tex_step(step_idx) {
                    continue;
                }
                let Step::TexQuads {
                    image,
                    nearest,
                    first,
                    count,
                    ..
                } = step
                else {
                    unreachable!();
                };
                let prev_contiguous = step_idx > 0
                    && is_bindless_tex_step(step_idx - 1)
                    && matches!(
                        &steps[step_idx - 1],
                        Step::TexQuads { first: pf, count: pc, .. } if pf + pc == *first
                    );
                let next_contiguous = step_idx + 1 < steps.len()
                    && is_bindless_tex_step(step_idx + 1)
                    && matches!(
                        &steps[step_idx + 1],
                        Step::TexQuads { first: nf, .. } if first + count == *nf
                    );
                if !prev_contiguous && !next_contiguous {
                    continue;
                }
                if let Some(slot) = self
                    .scratch
                    .bindless_table
                    .register(image.view, image.sampled_layout)
                {
                    let packed = BindlessTable::pack_slot(slot, *nearest);
                    let start = *first as usize;
                    let end = start + *count as usize;
                    self.tex_slots[start..end].fill(packed);
                }
            }
            // Register consecutive simple-slice `Step::Draws` runs (>= 2 steps)
            // so multi-slice frames collapse into one instanced bindless draw
            // while single slices keep using the zero-SSBO push-constant path.
            let is_simple_draw_step = |idx: usize| -> bool {
                if idx < skip_steps_below {
                    return false;
                }
                let Some(Step::Draws(batch)) = steps.get(idx) else {
                    return false;
                };
                batch.count > 0
                    && batch.layers.is_none()
                    && batch.image.ycbcr.is_none()
                    && (batch.first..batch.first + batch.count)
                        .all(|i| scene.draws[i as usize].is_simple_slice())
            };
            let draw_base = scene.tex_quads.len();
            for (idx, step) in steps.iter().enumerate() {
                if idx < skip_steps_below {
                    continue;
                }
                let Step::Draws(batch) = step else {
                    continue;
                };
                if !is_simple_draw_step(idx) {
                    continue;
                }
                let prev_contiguous = idx > 0
                    && is_simple_draw_step(idx - 1)
                    && matches!(
                        &steps[idx - 1],
                        Step::Draws(prev) if prev.first + prev.count == batch.first
                    );
                let next_contiguous = idx + 1 < steps.len()
                    && is_simple_draw_step(idx + 1)
                    && matches!(
                        &steps[idx + 1],
                        Step::Draws(next) if batch.first + batch.count == next.first
                    );
                if !prev_contiguous && !next_contiguous {
                    continue;
                }
                if let Some(slot) = self
                    .scratch
                    .bindless_table
                    .register(batch.image.view, batch.image.sampled_layout)
                {
                    let packed = BindlessTable::pack_slot(slot, batch.nearest);
                    let start = draw_base + batch.first as usize;
                    let end = start + batch.count as usize;
                    self.tex_slots[start..end].fill(packed);
                }
            }
            if !self.scratch.bindless_table.is_empty() {
                self.scratch.bindless_infos.clear();
                self.scratch.bindless_infos.extend(
                    self.scratch.bindless_table.entries.iter().map(
                        |&(image_view, image_layout)| {
                            vk::DescriptorImageInfo::default()
                                .image_view(image_view)
                                .image_layout(image_layout)
                        },
                    ),
                );
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(self.bindless_set)
                    .dst_binding(0)
                    .dst_array_element(0)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&self.scratch.bindless_infos);
                // SAFETY: `self.bindless_set` belongs to this idle frame and
                // every referenced `ImageView` is retained in `self.keep`.
                unsafe { self.gpu.device.update_descriptor_sets(&[write], &[]) };
            }
        }
        // SAFETY: each region of the mapping starts on a 256-byte boundary,
        // holds at least these records (reserve), and no pending work reads it.
        unsafe {
            let [
                draw_at,
                glass_at,
                clip_at,
                edge_at,
                shape_at,
                grad_at,
                tex_at,
                grade_at,
                tex_idx_at,
            ] = self.records.ranges().map(|(offset, _)| offset);
            copy_records(self.draws.mapped, draw_at, scene.draws);
            copy_records(self.draws.mapped, glass_at, scene.glasses);
            copy_records(self.draws.mapped, clip_at, scene.clips);
            copy_records(self.draws.mapped, edge_at, scene.edges);
            copy_records(self.draws.mapped, shape_at, scene.shapes);
            copy_records(self.draws.mapped, grad_at, scene.grad_stops);
            copy_records(self.draws.mapped, tex_at, scene.tex_quads);
            copy_records(self.draws.mapped, grade_at, scene.grades);
            copy_records(self.draws.mapped, tex_idx_at, &self.tex_slots);
        }
        let gpu = Arc::clone(&self.gpu);
        let d = &gpu.device;
        let command = self.command;
        // Everything the submission reads or writes, target first.
        self.keep.clear();
        self.keep.push(Arc::clone(target));
        for upload in uploads {
            retain_image(&mut self.keep, &upload.image);
        }
        for look in look_uploads {
            retain_image(&mut self.keep, &look.image);
        }
        for merge in merges {
            let images = merge
                .batches
                .iter()
                .flat_map(|batch| [&batch.image, &batch.look])
                .chain(std::iter::once(&merge.image));
            for image in images {
                retain_image(&mut self.keep, image);
            }
        }
        let merge_pipeline = match merges.first() {
            Some(merge) => gpu.pipeline(Program::Compose, merge.image.format)?,
            None => vk::Pipeline::null(),
        };
        for (step_idx, step) in steps.iter().enumerate() {
            if step_idx < skip_steps_below {
                continue;
            }
            let layers = match step {
                Step::Draws(batch) => batch.layers.as_ref(),
                Step::Material(material) => material
                    .window
                    .as_ref()
                    .and_then(|window| window.layers.as_ref()),
                Step::Shapes { .. } | Step::TexQuads { .. } => None,
            };
            for image in layers.into_iter().flat_map(|layers| layers.iter()) {
                retain_image(&mut self.keep, image);
            }
            let images: [Option<&Arc<Image>>; 2] = match step {
                Step::Draws(batch) => [Some(&batch.image), Some(&batch.look)],
                Step::Shapes { .. } => [None, None],
                Step::TexQuads { image, .. } => [Some(image), None],
                Step::Material(MaterialStep {
                    frozen: Some((image, _)),
                    ..
                }) => [Some(image), None],
                Step::Material(material) => {
                    let frost = material
                        .frost
                        .as_ref()
                        .ok_or("Stagecraft: material without frost images")?;
                    [
                        Some(&frost.tile),
                        material.fresh.then_some(frost.scratch.as_ref()).flatten(),
                    ]
                }
            };
            let window = match step {
                Step::Material(MaterialStep {
                    window: Some(window),
                    ..
                }) => [Some(&window.image), Some(&window.look)],
                _ => [None, None],
            };
            let direct_src = match step {
                Step::Material(MaterialStep {
                    direct_source: Some(src),
                    ..
                }) => Some(&src.image),
                _ => None,
            };
            for image in images
                .into_iter()
                .chain(window)
                .chain(std::iter::once(direct_src))
                .flatten()
            {
                retain_image(&mut self.keep, image);
            }
        }
        let is_target_frost = |step: &Step| {
            matches!(
                step,
                Step::Material(material)
                    if material.fresh
                        && material.frozen.is_none()
                        && material.chain_from.is_none()
                        && material.direct_source.is_none()
            )
        };
        if let Some(u) = underlay_bake
            && steps[..u.split_step].iter().any(is_target_frost)
            && !u.image.copyable
        {
            return Err("Stagecraft: materials on an underlay it cannot copy".into());
        }
        let fresh_frost = steps
            .iter()
            .enumerate()
            .any(|(idx, step)| idx >= from_step && is_target_frost(step));
        if fresh_frost && !backdrop.map_or(target, |(image, _)| image).copyable {
            return Err("Stagecraft: materials on a target it cannot copy".into());
        }
        let foreign = vk::QUEUE_FAMILY_FOREIGN_EXT;
        // The backdrop's old contents are never shown again: discarded. After
        // its final frost batch, backdrop stays in SHADER_READ_ONLY_OPTIMAL
        // with no release back to FOREIGN because nothing else reads it; the
        // next frame (as backdrop or full target) waits on FRAGMENT/COMPUTE
        // frost reads before transitioning from UNDEFINED.
        let backdrop_acquire = || {
            let img = backdrop.map_or(vk::Image::null(), |(image, _)| image.image);
            let barrier = image_barrier(
                img,
                vk::ImageLayout::UNDEFINED,
                if backdrop_copies_underlay {
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL
                } else {
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
                },
            )
            .src_stage_mask(
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                    | vk::PipelineStageFlags2::COPY
                    | vk::PipelineStageFlags2::FRAGMENT_SHADER
                    | vk::PipelineStageFlags2::COMPUTE_SHADER,
            )
            .src_access_mask(
                vk::AccessFlags2::COLOR_ATTACHMENT_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
            );
            if backdrop_copies_underlay {
                barrier
                    .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            } else {
                barrier
                    .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                    .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            }
        };
        let is_copied_underlay = |image: &Arc<Image>| {
            backdrop_copies_underlay
                && underlay
                    .as_ref()
                    .is_some_and(|u| Arc::ptr_eq(image, u.image))
        };
        if backdrop_copies_underlay
            && underlay_bake.is_none()
            && let Some(u) = &underlay
        {
            retain_image(&mut self.keep, u.image);
        }
        // Sampled images stay GENERAL: ownership moves, the layout does not,
        // so the barriers carry no decompression.
        let sampled_barrier = |image: &Arc<Image>, acquire: bool| {
            let barrier =
                image_barrier(image.image, vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL);
            let copy = is_copied_underlay(image);
            let stages = vk::PipelineStageFlags2::FRAGMENT_SHADER
                | vk::PipelineStageFlags2::COMPUTE_SHADER
                | if copy {
                    vk::PipelineStageFlags2::COPY
                } else {
                    vk::PipelineStageFlags2::empty()
                };
            if acquire {
                barrier
                    .src_queue_family_index(foreign)
                    .dst_queue_family_index(gpu.family)
                    .dst_stage_mask(stages)
                    .dst_access_mask(
                        vk::AccessFlags2::SHADER_SAMPLED_READ
                            | if copy {
                                vk::AccessFlags2::TRANSFER_READ
                            } else {
                                vk::AccessFlags2::empty()
                            },
                    )
            } else {
                barrier
                    .src_queue_family_index(gpu.family)
                    .dst_queue_family_index(foreign)
                    .src_stage_mask(stages)
            }
        };
        let target_acquire = if repair.is_some() {
            // The repair copy took it already.
            image_barrier(
                target.image,
                vk::ImageLayout::GENERAL,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            )
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_access_mask(
                vk::AccessFlags2::COLOR_ATTACHMENT_READ
                    | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            )
        } else if whole {
            // The target's old contents are replaced: no ownership to take,
            // nothing to keep. Order after any earlier submission on this
            // queue that wrote, repair-copied, or frost-sampled this target.
            image_barrier(
                target.image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            )
            .src_stage_mask(
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                    | vk::PipelineStageFlags2::COPY
                    | vk::PipelineStageFlags2::FRAGMENT_SHADER
                    | vk::PipelineStageFlags2::COMPUTE_SHADER,
            )
            .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
        } else {
            // Outside the area the target keeps what GLES or an earlier
            // submission left in it. Intra-queue ordering after earlier
            // submissions is carried by `prior_target_work_barrier` below,
            // because `FOREIGN -> gpu.family` acquires ignore `src_stage_mask`.
            image_barrier(
                target.image,
                vk::ImageLayout::GENERAL,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            )
            .src_queue_family_index(foreign)
            .dst_queue_family_index(gpu.family)
            .dst_access_mask(
                vk::AccessFlags2::COLOR_ATTACHMENT_READ
                    | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            )
        }
        .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT);
        let underlay_bake_acquire = underlay_bake.map(|u| {
            image_barrier(
                u.image.image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            )
            .src_stage_mask(
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                    | vk::PipelineStageFlags2::COPY
                    | vk::PipelineStageFlags2::FRAGMENT_SHADER
                    | vk::PipelineStageFlags2::COMPUTE_SHADER,
            )
            .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
        });
        let underlay_bake_release = underlay_bake.map(|u| {
            if underlay_bake_read {
                image_barrier(
                    u.image.image,
                    vk::ImageLayout::GENERAL,
                    vk::ImageLayout::GENERAL,
                )
                .src_queue_family_index(gpu.family)
                .dst_queue_family_index(foreign)
                .src_stage_mask(
                    vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags2::COPY
                        | vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                )
                .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            } else {
                image_barrier(
                    u.image.image,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::ImageLayout::GENERAL,
                )
                .src_queue_family_index(gpu.family)
                .dst_queue_family_index(foreign)
                .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            }
        });
        let is_baking_underlay =
            |image: &Arc<Image>| underlay_bake.is_some_and(|u| Arc::ptr_eq(image, u.image));
        self.scratch.acquire.clear();
        self.scratch.acquire.extend(
            self.keep[1..]
                .iter()
                .filter(|image| image.external && !is_baking_underlay(image))
                .map(|image| sampled_barrier(image, true))
                .chain(draws_target.then_some(target_acquire))
                .chain(underlay_bake_acquire)
                .chain(backdrop.map(|_| backdrop_acquire())),
        );
        self.scratch.release.clear();
        self.scratch.release.extend(
            self.keep[1..]
                .iter()
                .filter(|image| image.external && !is_baking_underlay(image))
                .map(|image| sampled_barrier(image, false))
                .chain(underlay_bake_release)
                .chain(draws_target.then(|| {
                    image_barrier(
                        target.image,
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::ImageLayout::GENERAL,
                    )
                    .src_queue_family_index(gpu.family)
                    .dst_queue_family_index(foreign)
                    .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                    .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                })),
        );
        if let Some(u) = underlay_bake {
            retain_image(&mut self.keep, u.image);
        }
        if let Some(repair) = &repair {
            self.scratch.release.push(
                image_barrier(
                    repair.source.image,
                    vk::ImageLayout::GENERAL,
                    vk::ImageLayout::GENERAL,
                )
                .src_queue_family_index(gpu.family)
                .dst_queue_family_index(foreign)
                .src_stage_mask(vk::PipelineStageFlags2::COPY),
            );
            retain_image(&mut self.keep, repair.source);
        }
        // Kept after the barriers above: it is drawn, not sampled.
        if let Some((image, _)) = backdrop {
            retain_image(&mut self.keep, image);
        }
        let samples_impeller = self.keep[1..].iter().any(|image| image.impeller_written);
        let shell_gen = shell_queue::generation();
        let emit_shell_barrier = samples_impeller
            && shell_gen != gpu.last_shell_queue_gen.load(Ordering::Acquire);
        // Partition SHM uploads and 3D LUT uploads between the optional async
        // upload queue (synchronized with Vulkan 1.2 timeline semaphores) and
        // the inline graphics queue path.
        self.scratch.async_upload_mask.clear();
        let mut any_async_uploads = false;
        let mut any_inline_uploads = false;
        let use_async_upload = gpu.upload_queue.is_some()
            && self.upload_command != vk::CommandBuffer::null()
            && !async_upload_disabled();
        if let Some(uq) = gpu.upload_queue.as_ref().filter(|_| use_async_upload) {
            for plan in &self.scratch.upload_plans {
                // On a dedicated non-graphics queue family, partial SHM updates
                // preserve pixels owned by the graphics family so they stay
                // inline; full SHM uploads (UNDEFINED) and all 3D LUT uploads
                // run asynchronously on `uq`.
                let async_ok = !plan.regions.is_empty() && (!uq.cross_family || !plan.partial);
                self.scratch.async_upload_mask.push(async_ok);
                any_async_uploads |= async_ok;
                any_inline_uploads |= !async_ok && !plan.regions.is_empty();
            }
            if !look_uploads.is_empty() {
                any_async_uploads = true;
            }
        } else {
            self.scratch.async_upload_mask.resize(uploads.len(), false);
            any_inline_uploads = self
                .scratch
                .upload_plans
                .iter()
                .any(|p| !p.regions.is_empty())
                || !look_uploads.is_empty();
        }
        let async_looks = use_async_upload && !look_uploads.is_empty();
        let mut async_timeline_wait: Option<u64> = None;
        if any_async_uploads
            && let Some(uq) = &gpu.upload_queue
        {
            // SAFETY: `self.keep` already retains every upload/look destination
            // image and `self.staging` holds all staged payloads while idle.
            let timeline_val = unsafe {
                submit_async_uploads(
                    &gpu,
                    uq,
                    self.upload_command,
                    self.staging.buffer,
                    uploads,
                    &self.scratch.upload_plans,
                    &self.scratch.upload_regions,
                    &self.scratch.async_upload_mask,
                    if async_looks { look_uploads } else { &[] },
                    &self.scratch.look_copies,
                    &mut self.scratch.async_to_copy,
                    &mut self.scratch.async_release,
                    &mut self.scratch.acquire,
                )?
            };
            self.upload_timeline_value = timeline_val;
            async_timeline_wait = Some(timeline_val);
        }
        #[cfg(test)]
        {
            self.last_used_async_upload = async_timeline_wait.is_some();
        }
        // SAFETY: the frame is idle, every handle is live and retained by
        // `keep` until the submission completes.
        unsafe {
            // The pool resets a buffer implicitly when it begins again.
            d.begin_command_buffer(
                command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vk_error("begin commands", e))?;
            let mut stamps = GpuStamps::new(d, command, self.queries, self.gpu.timing.is_some());
            if stamps.enabled {
                d.cmd_reset_query_pool(command, self.queries, 0, gpu_timing::SLOTS);
            }
            stamps.stamp(None);
            if let Some(repair) = &repair {
                record_repair(
                    &gpu,
                    command,
                    repair.source,
                    target,
                    &self.scratch.repair_regions,
                );
                stamps.stamp(Some(gpu_timing::REPAIR));
            }
            if any_inline_uploads {
                record_uploads(
                    d,
                    command,
                    self.staging.buffer,
                    uploads,
                    &self.scratch.upload_plans,
                    &self.scratch.upload_regions,
                    &self.scratch.async_upload_mask,
                    if async_looks { &[] } else { look_uploads },
                    &self.scratch.look_copies,
                    &mut self.scratch.upload_barriers,
                    &mut self.scratch.acquire,
                );
            }
            // With the engine on this queue, its slice/texture passes precede
            // this submission and leave each image SHADER_READ_ONLY_OPTIMAL:
            // one barrier makes their writes visible to sampling. Only emitted
            // when the engine submitted on the shared queue since the last
            // barrier AND this submission actually samples an Impeller image
            // (skipped completely on client-only / fullscreen game frames).
            // Post-copy upload barriers are merged into `acquire` above.
            let mut memory_barriers = [vk::MemoryBarrier2::default(); 3];
            let mut memory_barrier_count = 0usize;
            if emit_shell_barrier {
                memory_barriers[memory_barrier_count] = vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(
                        vk::PipelineStageFlags2::FRAGMENT_SHADER
                            | vk::PipelineStageFlags2::COMPUTE_SHADER,
                    )
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ);
                memory_barrier_count += 1;
            }
            if draws_target && repair.is_none() && !whole {
                memory_barriers[memory_barrier_count] = prior_target_work_barrier(
                    vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                    vk::AccessFlags2::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                );
                memory_barrier_count += 1;
            }
            if underlay_read_unbaked {
                // `FOREIGN -> gpu.family` acquires ignore `src_stage_mask`, so
                // order compute/copy reads of an already-baked underlay image
                // after any earlier submission on this queue that baked it.
                memory_barriers[memory_barrier_count] = prior_target_work_barrier(
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::COPY,
                    vk::AccessFlags2::SHADER_SAMPLED_READ | vk::AccessFlags2::TRANSFER_READ,
                );
                memory_barrier_count += 1;
            }
            if memory_barrier_count > 0 || !self.scratch.acquire.is_empty() {
                d.cmd_pipeline_barrier2(
                    command,
                    &vk::DependencyInfo::default()
                        .memory_barriers(&memory_barriers[..memory_barrier_count])
                        .image_memory_barriers(&self.scratch.acquire),
                );
            }
            // Every pipeline layout shares set 0 and the push constants, so
            // set 0 stays bound throughout.
            d.cmd_bind_descriptor_sets(
                command,
                vk::PipelineBindPoint::GRAPHICS,
                gpu.layout,
                0,
                &[self.draws_set],
                &[],
            );
            stamps.stamp(Some(gpu_timing::UPLOADS));
            if !merges.is_empty() {
                record_merges(
                    &gpu,
                    command,
                    merges,
                    merge_pipeline,
                    &mut self.scratch.merge_barriers,
                )?;
            }
            stamps.stamp(Some(gpu_timing::MERGES));
            stamps.stamp(Some(gpu_timing::CLEAR));
            // Nothing changed: the target already shows the frame.
            let frame_bindless_set = if use_bindless && !self.scratch.bindless_table.is_empty() {
                self.bindless_set
            } else {
                vk::DescriptorSet::null()
            };
            let draws_any = draws_target || underlay_bake.is_some();
            let (query_kinds, query_instances) = if draws_any {
                self.scratch.frost_done.clear();
                self.scratch.frost_done.resize(steps.len(), false);
                let mut recorder = PassRecorder::new(
                    &gpu,
                    command,
                    target,
                    scene,
                    stamps,
                    frame_bindless_set,
                    &self.tex_slots,
                );
                if let Some(u) = underlay_bake {
                    let whole_vk = vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: vk::Extent2D { width, height },
                    };
                    recorder.record_into(
                        u.image,
                        0,
                        0,
                        None,
                        true,
                        false,
                        whole_vk,
                        &steps[..u.split_step],
                        true,
                        &mut self.scratch,
                    )?;
                    if underlay_bake_read {
                        image_barriers(
                            d,
                            command,
                            &[image_barrier(
                                u.image.image,
                                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                                vk::ImageLayout::GENERAL,
                            )
                            .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                            .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                            .dst_stage_mask(
                                vk::PipelineStageFlags2::COMPUTE_SHADER
                                    | vk::PipelineStageFlags2::FRAGMENT_SHADER
                                    | vk::PipelineStageFlags2::COPY,
                            )
                            .dst_access_mask(
                                vk::AccessFlags2::SHADER_SAMPLED_READ
                                    | vk::AccessFlags2::TRANSFER_READ,
                            )],
                        );
                    }
                }
                if from_step > 0 {
                    // Steps below `from_step` are already in the underlay image
                    // (baked above or in a prior frame): never re-run their
                    // frosts from a partial backdrop pass.
                    self.scratch.frost_done[..from_step].fill(true);
                }
                if let Some((image, reads)) = backdrop {
                    if backdrop_copies_underlay
                        && let Some(u) = &underlay
                    {
                        let offset = vk::Offset3D {
                            x: reads.offset.x,
                            y: reads.offset.y,
                            z: 0,
                        };
                        let copy = vk::ImageCopy::default()
                            .src_subresource(color_layers())
                            .dst_subresource(color_layers())
                            .src_offset(offset)
                            .dst_offset(offset)
                            .extent(vk::Extent3D {
                                width: reads.extent.width,
                                height: reads.extent.height,
                                depth: 1,
                            });
                        d.cmd_copy_image(
                            command,
                            u.image.image,
                            vk::ImageLayout::GENERAL,
                            image.image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &[copy],
                        );
                        image_barriers(
                            d,
                            command,
                            &[image_barrier(
                                image.image,
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                            )
                            .src_stage_mask(vk::PipelineStageFlags2::COPY)
                            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                            .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                            .dst_access_mask(
                                vk::AccessFlags2::COLOR_ATTACHMENT_READ
                                    | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                            )],
                        );
                        recorder.record_into(
                            image,
                            0,
                            from_step,
                            None,
                            true,
                            true,
                            reads,
                            &steps[..backdrop_last],
                            false,
                            &mut self.scratch,
                        )?;
                    } else {
                        recorder.record_into(
                            image,
                            0,
                            0,
                            None,
                            true,
                            false,
                            reads,
                            &steps[..backdrop_last],
                            false,
                            &mut self.scratch,
                        )?;
                    }
                }
                // Keep `frosts = true` on the target passes: `frost_done` tracks
                // every frost already completed by `underlay_bake` or `backdrop`,
                // so any direct-source or chained frost sitting at `idx >= backdrop_last`
                // still runs here while target-sampling frosts are never repeated.
                if !is_empty_rect(area) {
                    recorder.record_into(
                        target,
                        from,
                        from_step,
                        cover_strip,
                        true,
                        false,
                        area,
                        steps,
                        true,
                        &mut self.scratch,
                    )?;
                }
                if let Some(extra) = extra_area {
                    recorder.record_into(
                        target,
                        from,
                        from_step,
                        cover_strip,
                        true,
                        false,
                        extra,
                        steps,
                        true,
                        &mut self.scratch,
                    )?;
                }
                // A backdrop sample: the steps below the surface that asked
                // drawn again over its area, read there, and the area drawn
                // again as the frame shows it.
                let mut sample_pipeline = vk::Pipeline::null();
                // The samples' redraws and reads count as one part.
                let timed = recorder.stamps.enabled;
                recorder.stamps.enabled = false;
                let mut sampled = false;
                for job in samples.iter().filter(|_| draws_target) {
                    let rect = target_to_vk_rect(job.area, (width, height));
                    if is_empty_rect(rect) {
                        continue;
                    }
                    sampled = true;
                    if sample_pipeline == vk::Pipeline::null() {
                        sample_pipeline = gpu.sample_pipeline()?;
                    }
                    let drawn = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                        .dst_access_mask(
                            vk::AccessFlags2::COLOR_ATTACHMENT_READ
                                | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                        )];
                    d.cmd_pipeline_barrier2(
                        command,
                        &vk::DependencyInfo::default().memory_barriers(&drawn),
                    );
                    recorder.shapes_end = job.shapes_end;
                    let redrawn = recorder.record_into(
                        target,
                        0,
                        0,
                        None,
                        false,
                        false,
                        rect,
                        &steps[..job.below.min(steps.len())],
                        true,
                        &mut self.scratch,
                    );
                    recorder.shapes_end = None;
                    redrawn?;
                    image_barriers(
                        d,
                        command,
                        &[image_barrier(
                            target.image,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        )
                        .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)],
                    );
                    dispatch_sample(
                        &gpu,
                        command,
                        sample_pipeline,
                        &self.samples,
                        &mut self.sampling,
                        target.view,
                        job.id,
                        &job.pass,
                    );
                    image_barriers(
                        d,
                        command,
                        &[image_barrier(
                            target.image,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        )
                        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .src_access_mask(vk::AccessFlags2::NONE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                        .dst_access_mask(
                            vk::AccessFlags2::COLOR_ATTACHMENT_READ
                                | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                        )],
                    );
                    recorder.record_into(
                        target,
                        from,
                        from_step,
                        cover_strip,
                        false,
                        false,
                        rect,
                        steps,
                        true,
                        &mut self.scratch,
                    )?;
                }
                recorder.stamps.enabled = timed;
                if sampled {
                    recorder.stamps.stamp(Some(gpu_timing::SAMPLES));
                }
                #[cfg(test)]
                {
                    self.last_draw_calls = recorder.draw_calls;
                    self.last_push_descriptors = recorder.push_descriptors;
                }
                (recorder.stamps.kinds, recorder.instances)
            } else {
                #[cfg(test)]
                {
                    self.last_draw_calls = 0;
                    self.last_push_descriptors = 0;
                }
                (stamps.kinds, 0)
            };
            self.query_kinds = query_kinds;
            self.query_instances = query_instances;
            self.finish_samples(command);
            image_barriers(d, command, &self.scratch.release);
            d.end_command_buffer(command)
                .map_err(|e| vk_error("end commands", e))?;
        }
        let mut wait_storage = [vk::SemaphoreSubmitInfo::default(); 2];
        let mut wait_count = 0usize;
        if let Some(fd) = wait {
            // Ownership acquires run first, so the wait covers all commands.
            // SAFETY: `self.wait` is idle.
            wait_storage[wait_count] =
                unsafe { gpu.import_wait_semaphore(self.wait, fd, "import producer fence")? };
            wait_count += 1;
        }
        if let Some(timeline_val) = async_timeline_wait
            && let Some(uq) = &gpu.upload_queue
        {
            wait_storage[wait_count] = vk::SemaphoreSubmitInfo::default()
                .semaphore(uq.upload_timeline)
                .value(timeline_val)
                .stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER);
            wait_count += 1;
        }
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
        let mut signal_storage = [vk::SemaphoreSubmitInfo::default(); 2];
        signal_storage[0] = vk::SemaphoreSubmitInfo::default()
            .semaphore(self.signal)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS);
        let mut signal_count = 1usize;
        let graphics_timeline_val: u64;
        // SAFETY: recorded above; the queue is used only behind the
        // composer's lock and the shared queue lock. Allocating the graphics
        // timeline value inside `shell_queue::lock()` guarantees strictly
        // monotonic signal order on `gpu.queue`.
        unsafe {
            let _queue = shell_queue::lock();
            graphics_timeline_val = if let Some(uq) = &gpu.upload_queue {
                let val = uq.graphics_counter.next();
                signal_storage[signal_count] = vk::SemaphoreSubmitInfo::default()
                    .semaphore(uq.graphics_timeline)
                    .value(val)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS);
                signal_count += 1;
                val
            } else {
                0
            };
            let submit = vk::SubmitInfo2::default()
                .wait_semaphore_infos(&wait_storage[..wait_count])
                .command_buffer_infos(&commands)
                .signal_semaphore_infos(&signal_storage[..signal_count]);
            d.queue_submit2(gpu.queue, &[submit], self.fence)
        }
        .map_err(|e| vk_error("submit", e))?;
        if graphics_timeline_val != 0 {
            for image in &self.keep[1..] {
                image
                    .last_graphics_timeline
                    .fetch_max(graphics_timeline_val, Ordering::Release);
            }
        }
        if emit_shell_barrier {
            gpu.last_shell_queue_gen
                .fetch_max(shell_gen, Ordering::Release);
        }
        for upload in uploads {
            upload
                .image
                .last_shm_revision
                .store(upload.frame.revision, Ordering::Release);
        }
        self.serial = serial;
        self.in_flight = true;
        // SAFETY: the signal operation was just submitted.
        let exported = unsafe {
            gpu.semaphore_fd.get_semaphore_fd(
                &vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(self.signal)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
            )
        };
        let fd = match exported {
            Ok(fd) => fd,
            Err(error) => {
                // The signal stays signalled with nothing to wait for it; a
                // binary semaphore cannot be signalled again, so the next
                // submission takes a fresh one.
                self.signal_spent = true;
                // Nothing downstream can wait for the work: it finishes
                // here, before the target and the clients it read are
                // handed on. The fence tells when.
                let error = vk_error("export completion", error);
                self.wait_fence();
                return if device_lost() { Err(error) } else { Ok(None) };
            }
        };
        if fd < 0 {
            // SYNC_FD export of an already signalled payload.
            return Ok(None);
        }
        // SAFETY: the export returned a new descriptor this call owns.
        let completion = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Some(completion))
    }
}

fn retain_image(keep: &mut Vec<Arc<Image>>, image: &Arc<Image>) {
    if !keep.iter().any(|kept| Arc::ptr_eq(kept, image)) {
        keep.push(Arc::clone(image));
    }
}

/// Copies `regions` from `source` to `target` in `GENERAL`, acquiring both
/// from `FOREIGN` and ordering after earlier submissions on `gpu.queue`.
///
/// # Safety
/// Recording into `command` outside rendering; both images are retained.
unsafe fn record_repair(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    source: &Image,
    target: &Image,
    regions: &[vk::ImageCopy],
) {
    let acquire = |image: vk::Image, access: vk::AccessFlags2| {
        image_barrier(image, vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .dst_queue_family_index(gpu.family)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(access)
    };
    let to_copy = [
        acquire(source.image, vk::AccessFlags2::TRANSFER_READ),
        acquire(target.image, vk::AccessFlags2::TRANSFER_WRITE),
    ];
    let prior_work = [prior_target_work_barrier(
        vk::PipelineStageFlags2::COPY,
        vk::AccessFlags2::TRANSFER_READ | vk::AccessFlags2::TRANSFER_WRITE,
    )];
    // SAFETY: upheld by caller.
    unsafe {
        gpu.device.cmd_pipeline_barrier2(
            command,
            &vk::DependencyInfo::default()
                .memory_barriers(&prior_work)
                .image_memory_barriers(&to_copy),
        );
        gpu.device.cmd_copy_image(
            command,
            source.image,
            vk::ImageLayout::GENERAL,
            target.image,
            vk::ImageLayout::GENERAL,
            regions,
        );
    }
}

/// Plan either partial-rect or full-image `vk::BufferImageCopy` entries for an
/// SHM upload and advance `staged_bytes` by the exact packed staging payload.
#[allow(clippy::too_many_arguments)]
fn plan_shm_upload(
    width: u32,
    height: u32,
    fresh: bool,
    last_uploaded_revision: u64,
    previous_revision: Option<u64>,
    dirty_rects: Option<&[[u32; 4]]>,
    regions: &mut Vec<vk::BufferImageCopy>,
    staged_bytes: &mut u64,
) -> UploadPlan {
    let start = regions.len();
    let can_partial = !fresh
        && previous_revision.is_some_and(|prev| prev != 0 && prev == last_uploaded_revision);
    if can_partial && let Some(rects) = dirty_rects {
        for &[rx, ry, rw, rh] in rects {
            let x0 = rx.min(width);
            let y0 = ry.min(height);
            let x1 = rx.saturating_add(rw).min(width);
            let y1 = ry.saturating_add(rh).min(height);
            let cw = x1 - x0;
            let ch = y1 - y0;
            if cw == 0 || ch == 0 {
                continue;
            }
            *staged_bytes = staged_bytes.next_multiple_of(4);
            regions.push(
                vk::BufferImageCopy::default()
                    .buffer_offset(*staged_bytes)
                    .image_subresource(color_layers())
                    .image_offset(vk::Offset3D {
                        x: x0 as i32,
                        y: y0 as i32,
                        z: 0,
                    })
                    .image_extent(vk::Extent3D {
                        width: cw,
                        height: ch,
                        depth: 1,
                    }),
            );
            *staged_bytes += u64::from(cw) * u64::from(ch) * 4;
        }
        return UploadPlan {
            regions: start..regions.len(),
            partial: true,
        };
    }
    *staged_bytes = staged_bytes.next_multiple_of(4);
    regions.push(
        vk::BufferImageCopy::default()
            .buffer_offset(*staged_bytes)
            .image_subresource(color_layers())
            .image_extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            }),
    );
    *staged_bytes += u64::from(width) * u64::from(height) * 4;
    UploadPlan {
        regions: start..regions.len(),
        partial: false,
    }
}

/// Copies the planned SHM regions into the mapped staging buffer.
///
/// When `direct` is true (the Vulkan image's format and alpha swizzle match
/// `format`), pixels are copied directly without CPU swizzling or alpha fill.
/// Otherwise (legacy `R8G8B8A8_UNORM` image), pixels are converted to RGBA8 on
/// the fly into staging memory.
///
/// # Safety
/// `staging` must be writable across every `region.buffer_offset..` extent in
/// `regions`, and `raw` must hold tightly packed `frame_width * height * 4`
/// bytes covering all `regions`.
unsafe fn stage_shm_regions(
    staging: *mut u8,
    raw: &[u8],
    frame_width: u32,
    format: crate::client_buffer::ShmPixelFormat,
    direct: bool,
    regions: &[vk::BufferImageCopy],
) {
    let src_stride = frame_width as usize * 4;
    for region in regions {
        let rx = region.image_offset.x as usize;
        let ry = region.image_offset.y as usize;
        let rw = region.image_extent.width as usize;
        let rh = region.image_extent.height as usize;
        let row_bytes = rw * 4;
        let dst_base = region.buffer_offset as usize;
        if rx == 0 && rw == frame_width as usize {
            let src_start = ry * src_stride;
            let src_slice = &raw[src_start..src_start + rh * src_stride];
            if direct {
                // SAFETY: caller guarantees staging covers this range.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        src_slice.as_ptr(),
                        staging.add(dst_base),
                        src_slice.len(),
                    );
                }
            } else {
                // SAFETY: staging is exclusively owned by this idle frame and
                // covers `src_slice.len()` bytes starting at `dst_base`.
                let dst_slice = unsafe {
                    std::slice::from_raw_parts_mut(staging.add(dst_base), src_slice.len())
                };
                crate::client_buffer::copy_shm_as_rgba8(src_slice, dst_slice, format);
            }
        } else {
            for row in 0..rh {
                let src_start = (ry + row) * src_stride + rx * 4;
                let src_row = &raw[src_start..src_start + row_bytes];
                let dst_offset = dst_base + row * row_bytes;
                if direct {
                    // SAFETY: caller guarantees staging covers this range.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            src_row.as_ptr(),
                            staging.add(dst_offset),
                            row_bytes,
                        );
                    }
                } else {
                    // SAFETY: staging is exclusively owned by this idle frame.
                    let dst_row = unsafe {
                        std::slice::from_raw_parts_mut(staging.add(dst_offset), row_bytes)
                    };
                    crate::client_buffer::copy_shm_as_rgba8(src_row, dst_row, format);
                }
            }
        }
    }
}

/// Records and submits staged SHM and 3D look LUT copies on `uq` without
/// touching `shell_queue::lock()`, signaling `uq.upload_timeline` at a new
/// monotonic value. On cross-family upload queues, records queue-family
/// ownership release barriers on `upload_cmd` and appends matching acquire
/// barriers to `graphics_acquire`.
///
/// # Safety
/// `upload_cmd` is idle and belongs to `uq.command_pool`; `staging` holds the
/// bytes at each `plans`/`regions` and `look_copies` offset; every destination
/// image is retained in `Frame::keep`.
#[allow(clippy::too_many_arguments)]
unsafe fn submit_async_uploads(
    gpu: &GpuInner,
    uq: &UploadQueue,
    upload_cmd: vk::CommandBuffer,
    staging: vk::Buffer,
    uploads: &[Upload],
    plans: &[UploadPlan],
    regions: &[vk::BufferImageCopy],
    async_mask: &[bool],
    look_uploads: &[LookUpload],
    look_copies: &[u64],
    to_copy: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
    release: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
    graphics_acquire: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) -> Result<u64> {
    let d = &gpu.device;
    to_copy.clear();
    release.clear();
    let mut max_graphics_wait = 0u64;
    for ((upload, plan), &is_async) in uploads.iter().zip(plans).zip(async_mask) {
        if !is_async || plan.regions.is_empty() {
            continue;
        }
        if !upload.fresh {
            max_graphics_wait =
                max_graphics_wait.max(upload.image.last_graphics_timeline.load(Ordering::Acquire));
        }
        let old_layout = if plan.partial {
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        } else {
            vk::ImageLayout::UNDEFINED
        };
        let barrier = image_barrier(
            upload.image.image,
            old_layout,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        )
        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE);
        let barrier = if upload.fresh {
            barrier
        } else {
            barrier
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        };
        to_copy.push(barrier);
    }
    for look in look_uploads {
        to_copy.push(
            image_barrier(
                look.image.image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            )
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE),
        );
    }
    let mut push_post = |img: vk::Image| {
        if uq.cross_family {
            release.push(
                image_barrier(
                    img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                )
                .src_queue_family_index(uq.family)
                .dst_queue_family_index(gpu.family)
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE),
            );
            graphics_acquire.push(
                image_barrier(
                    img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                )
                .src_queue_family_index(uq.family)
                .dst_queue_family_index(gpu.family)
                .dst_stage_mask(
                    vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::COMPUTE_SHADER,
                )
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ),
            );
        } else {
            release.push(
                image_barrier(
                    img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                )
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE),
            );
        }
    };
    for ((upload, plan), &is_async) in uploads.iter().zip(plans).zip(async_mask) {
        if is_async && !plan.regions.is_empty() {
            push_post(upload.image.image);
        }
    }
    for look in look_uploads {
        push_post(look.image.image);
    }
    // SAFETY: upheld by caller.
    unsafe {
        d.begin_command_buffer(
            upload_cmd,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )
        .map_err(|e| vk_error("begin async upload", e))?;
        image_barriers(d, upload_cmd, to_copy.as_slice());
        for ((upload, plan), &is_async) in uploads.iter().zip(plans).zip(async_mask) {
            if !is_async {
                continue;
            }
            let copy_regions = &regions[plan.regions.clone()];
            if copy_regions.is_empty() {
                continue;
            }
            d.cmd_copy_buffer_to_image(
                upload_cmd,
                staging,
                upload.image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                copy_regions,
            );
        }
        for (look, &offset) in look_uploads.iter().zip(look_copies) {
            d.cmd_copy_buffer_to_image(
                upload_cmd,
                staging,
                look.image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .buffer_offset(offset)
                    .image_subresource(color_layers())
                    .image_extent(vk::Extent3D {
                        width: look.size,
                        height: look.size,
                        depth: look.size,
                    })],
            );
        }
        image_barriers(d, upload_cmd, release.as_slice());
        d.end_command_buffer(upload_cmd)
            .map_err(|e| vk_error("end async upload", e))?;
    }
    let mut waits = [vk::SemaphoreSubmitInfo::default(); 1];
    let wait_slice: &[vk::SemaphoreSubmitInfo] = if max_graphics_wait > 0 {
        waits[0] = vk::SemaphoreSubmitInfo::default()
            .semaphore(uq.graphics_timeline)
            .value(max_graphics_wait)
            .stage_mask(vk::PipelineStageFlags2::COPY);
        &waits
    } else {
        &[]
    };
    let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(upload_cmd)];
    // SAFETY: `uq.submit_lock` serializes queue submission so timeline signal
    // values are strictly monotonic on `uq.queue`.
    let timeline_val = {
        let _guard = lock(&uq.submit_lock);
        let val = uq.upload_counter.next();
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(uq.upload_timeline)
            .value(val)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(wait_slice)
            .command_buffer_infos(&commands)
            .signal_semaphore_infos(&signals);
        unsafe { d.queue_submit2(uq.queue, &[submit], vk::Fence::null()) }
            .map_err(|e| vk_error("submit async upload", e))?;
        val
    };
    Ok(timeline_val)
}

/// Copies staged SHM pixel buffers and newly allocated 3D look LUTs into their
/// destination images and appends the `TRANSFER_DST_OPTIMAL ->
/// SHADER_READ_ONLY_OPTIMAL` barriers to `post_copy` so the caller can merge
/// them with the frame's acquire barrier.
///
/// # Safety
/// Recording into `command` outside rendering; `staging` holds the bytes at
/// each `plans`/`regions` and `look_copies` offset and every destination image
/// is retained.
#[allow(clippy::too_many_arguments)]
unsafe fn record_uploads(
    d: &ash::Device,
    command: vk::CommandBuffer,
    staging: vk::Buffer,
    uploads: &[Upload],
    plans: &[UploadPlan],
    regions: &[vk::BufferImageCopy],
    skip_mask: &[bool],
    look_uploads: &[LookUpload],
    look_copies: &[u64],
    to_copy: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
    post_copy: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) {
    // Earlier submissions on this queue may still sample or write an SHM
    // image: the copy waits for both. Full uploads transition from UNDEFINED
    // to discard old contents; partial-rect uploads preserve undamaged texels
    // by transitioning from SHADER_READ_ONLY_OPTIMAL.
    to_copy.clear();
    for ((upload, plan), &skip) in uploads.iter().zip(plans).zip(skip_mask) {
        if skip || plan.regions.is_empty() {
            continue;
        }
        let old_layout = if plan.partial {
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        } else {
            vk::ImageLayout::UNDEFINED
        };
        let barrier = image_barrier(
            upload.image.image,
            old_layout,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        )
        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE);
        let barrier = if upload.fresh {
            barrier
        } else {
            barrier
                .src_stage_mask(
                    vk::PipelineStageFlags2::FRAGMENT_SHADER | vk::PipelineStageFlags2::COPY,
                )
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        };
        to_copy.push(barrier);
    }
    for look in look_uploads {
        to_copy.push(
            image_barrier(
                look.image.image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            )
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE),
        );
    }
    // SAFETY: upheld by caller.
    unsafe {
        image_barriers(d, command, to_copy.as_slice());
        for ((upload, plan), &skip) in uploads.iter().zip(plans).zip(skip_mask) {
            if skip {
                continue;
            }
            let copy_regions = &regions[plan.regions.clone()];
            if copy_regions.is_empty() {
                continue;
            }
            d.cmd_copy_buffer_to_image(
                command,
                staging,
                upload.image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                copy_regions,
            );
        }
        for (look, &offset) in look_uploads.iter().zip(look_copies) {
            d.cmd_copy_buffer_to_image(
                command,
                staging,
                look.image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .buffer_offset(offset)
                    .image_subresource(color_layers())
                    .image_extent(vk::Extent3D {
                        width: look.size,
                        height: look.size,
                        depth: look.size,
                    })],
            );
        }
    }
    for ((upload, plan), &skip) in uploads.iter().zip(plans).zip(skip_mask) {
        if skip || plan.regions.is_empty() {
            continue;
        }
        post_copy.push(
            image_barrier(
                upload.image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            )
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(
                vk::PipelineStageFlags2::FRAGMENT_SHADER
                    | vk::PipelineStageFlags2::COMPUTE_SHADER,
            )
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ),
        );
    }
    for look in look_uploads {
        post_copy.push(
            image_barrier(
                look.image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            )
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ),
        );
    }
}

/// Read-only scene record slices passed into one `Frame::submit_with_shapes` call.
#[derive(Clone, Copy)]
struct SubmitScene<'a> {
    draws: &'a [Draw],
    glasses: &'a [Glass],
    flat_overlays: &'a [[f32; 4]],
    flat_covers: Option<&'a [Option<[i32; 4]>]>,
    clips: &'a [ClipRecord],
    edges: &'a [Edge],
    shapes: &'a [Shape],
    grad_stops: &'a [GradStop],
    tex_quads: &'a [TexQuad],
    grades: &'a [ColorGrade],
    direct_ndc: [[f32; 4]; 2],
}

impl SubmitScene<'_> {
    fn records(&self) -> Records {
        Records {
            draws: self.draws.len(),
            glasses: self.glasses.len(),
            clips: self.clips.len(),
            edges: self.edges.len(),
            shapes: self.shapes.len(),
            grad_stops: self.grad_stops.len(),
            tex_quads: self.tex_quads.len(),
            grades: self.grades.len(),
            tex_indices: self.tex_quads.len() + self.draws.len(),
        }
    }
}

/// Writes GPU timestamp queries for a submission when `DENIAL_COMPOSER_GPU_TIMING`
/// is active.
struct GpuStamps<'a> {
    d: &'a ash::Device,
    command: vk::CommandBuffer,
    queries: vk::QueryPool,
    enabled: bool,
    started: bool,
    kinds: Vec<u8>,
}

impl<'a> GpuStamps<'a> {
    fn new(d: &'a ash::Device, command: vk::CommandBuffer, queries: vk::QueryPool, enabled: bool) -> Self {
        Self {
            d,
            command,
            queries,
            enabled,
            started: false,
            kinds: Vec::new(),
        }
    }

    unsafe fn stamp(&mut self, kind: Option<u8>) {
        let next = self.kinds.len() as u32 + u32::from(self.started);
        if !self.enabled || next >= gpu_timing::SLOTS {
            return;
        }
        // SAFETY: recording into a command buffer with a live reset query pool.
        unsafe {
            self.d.cmd_write_timestamp2(
                self.command,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                self.queries,
                next,
            );
        }
        match kind {
            Some(kind) => self.kinds.push(kind),
            None => self.started = true,
        }
    }
}

fn is_full_opacity(opacity: f32) -> bool {
    opacity >= 1.0 - 1e-4
}

fn slice_simple_program(opaque: bool, opacity: f32) -> Program {
    if opaque && is_full_opacity(opacity) {
        Program::SliceSimpleOpaque
    } else {
        Program::SliceSimple
    }
}

fn draw_timing_kind(draw: &Draw, nearest: bool) -> u8 {
    match draw.kind() {
        super::record::KIND_SLICE if nearest => gpu_timing::DRAWS,
        super::record::KIND_SLICE => gpu_timing::DRAWS_PLACED,
        super::record::KIND_TEXTURE => gpu_timing::DRAWS_TEXTURE,
        _ => gpu_timing::DRAWS_WINDOW,
    }
}

/// Small inline stack buffer of `vk::Rect2D`s that spills to a heap `Vec` only
/// if more than `N` rects are pushed.
struct InlineRects<const N: usize> {
    buf: [vk::Rect2D; N],
    len: usize,
    overflow: Option<Vec<vk::Rect2D>>,
}

impl<const N: usize> InlineRects<N> {
    fn new() -> Self {
        Self {
            buf: [vk::Rect2D::default(); N],
            len: 0,
            overflow: None,
        }
    }

    fn push(&mut self, rect: vk::Rect2D) {
        if let Some(vec) = &mut self.overflow {
            vec.push(rect);
        } else if self.len < N {
            self.buf[self.len] = rect;
            self.len += 1;
        } else {
            let mut vec = Vec::with_capacity(N * 2);
            vec.extend_from_slice(&self.buf);
            vec.push(rect);
            self.overflow = Some(vec);
        }
    }

    fn extend(&mut self, iter: impl IntoIterator<Item = vk::Rect2D>) {
        for rect in iter {
            self.push(rect);
        }
    }

    fn as_slice(&self) -> &[vk::Rect2D] {
        match &self.overflow {
            Some(vec) => vec.as_slice(),
            None => &self.buf[..self.len],
        }
    }

    fn clear(&mut self) {
        self.len = 0;
        if let Some(vec) = &mut self.overflow {
            vec.clear();
        }
    }

    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }
}

/// Bytes of a frame's backdrop sample buffer.
const SAMPLE_BYTES: u64 = crate::backdrop_sample::MAX_FRAME_CELLS as u64 * 16;

/// Records one backdrop sample of `view` (in `SHADER_READ_ONLY_OPTIMAL`)
/// for request `id`: `pass`'s cells averaged into the next cells of
/// `samples`, noted in `sampling`. False when the buffer has no room left.
///
/// # Safety
/// `command` is recording, outside rendering; `view` and `samples` are live
/// until the submission completes.
#[allow(clippy::too_many_arguments)]
unsafe fn dispatch_sample(
    gpu: &GpuInner,
    command: vk::CommandBuffer,
    pipeline: vk::Pipeline,
    samples: &MappedBuffer,
    sampling: &mut Vec<(u32, [u32; 2], u32)>,
    view: vk::ImageView,
    id: u32,
    pass: &SamplePass,
) -> bool {
    let cells = pass.grid[0] * pass.grid[1];
    let first: u32 = sampling.iter().map(|&(_, [c, r], _)| c * r).sum();
    if cells == 0
        || first + cells > crate::backdrop_sample::MAX_FRAME_CELLS
        || samples.capacity < SAMPLE_BYTES
    {
        return false;
    }
    let d = &gpu.device;
    let image = [vk::DescriptorImageInfo::default()
        .sampler(gpu.samplers[0])
        .image_view(view)
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
    let buffer = [vk::DescriptorBufferInfo::default()
        .buffer(samples.buffer)
        .offset(0)
        .range(SAMPLE_BYTES)];
    let writes = [
        vk::WriteDescriptorSet::default()
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&image),
        vk::WriteDescriptorSet::default()
            .dst_binding(1)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&buffer),
    ];
    // SAFETY: upheld by the caller.
    unsafe {
        d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, pipeline);
        gpu.push.cmd_push_descriptor_set(
            command,
            vk::PipelineBindPoint::COMPUTE,
            gpu.sample_layout,
            0,
            &writes,
        );
        let pass = SamplePass { first, ..*pass };
        push_compute_constants(d, command, gpu.sample_layout, &pass);
        d.cmd_dispatch(command, cells, 1, 1);
    }
    sampling.push((id, pass.grid, first));
    true
}

/// Records `steps` into one target image at a time (optional backdrop, then
/// final target), lazily resolving and caching pipelines for each format.
struct PassRecorder<'a> {
    gpu: &'a GpuInner,
    command: vk::CommandBuffer,
    size: (u32, u32),
    scene: SubmitScene<'a>,
    direct_ndc_rows: [[f32; 4]; 2],
    scene_from_target: Option<[[f32; 4]; 3]>,
    flat_covers: Option<&'a [Option<[i32; 4]>]>,
    into: &'a Image,
    pipelines: FormatPipelines<'a>,
    from: u32,
    from_step: usize,
    frosts: bool,
    stamps: GpuStamps<'a>,
    instances: u32,
    bindless_set: vk::DescriptorSet,
    tex_slots: &'a [u32],
    bound_bindless_set: bool,
    bound_pipeline: vk::Pipeline,
    bound_layout: vk::PipelineLayout,
    bound_binding0: Option<(vk::ImageView, bool, vk::PipelineLayout)>,
    bound_look: Option<vk::ImageView>,
    bound_frost: Option<vk::ImageView>,
    bound_layers: Option<([vk::ImageView; LAYERS], bool)>,
    direct_ndc_pushed: bool,
    current_scissor: vk::Rect2D,
    skip_shapes_before: Option<u32>,
    /// Shapes from this one on are not drawn: a backdrop sample's redraw
    /// stops below the surface that asked (`SampleJob`).
    shapes_end: Option<u32>,
    /// Optional target-space clip box for sub-rect passes without fresh frosts
    /// (such as backdrop samples and partial damage redraws), skipping steps
    /// and direct records completely outside the pass's render area.
    cull_area: Option<[i32; 4]>,
    /// Opt-in per-pass program breakdown when `DENIAL_STAGECRAFT_FRAME_LOG=1`.
    log_progs: Option<(vk::Rect2D, vk::AttachmentLoadOp, [u32; Program::COUNT])>,
    #[cfg(test)]
    draw_calls: u32,
    #[cfg(test)]
    push_descriptors: u32,
}

impl<'a> PassRecorder<'a> {
    fn new(
        gpu: &'a GpuInner,
        command: vk::CommandBuffer,
        target: &'a Image,
        scene: SubmitScene<'a>,
        stamps: GpuStamps<'a>,
        bindless_set: vk::DescriptorSet,
        tex_slots: &'a [u32],
    ) -> Self {
        let size = target.size;
        let (width, height) = size;
        let direct_ndc_rows: [[f32; 4]; 2] = if scene.direct_ndc[0] == [0.0; 4] {
            [
                [2.0 / width as f32, 0.0, -1.0, 0.0],
                [0.0, -2.0 / height as f32, 1.0, 0.0],
            ]
        } else {
            scene.direct_ndc
        };
        let scene_from_target: Option<[[f32; 4]; 3]> = {
            let [d00, d01, d02, _] = direct_ndc_rows[0];
            let [d10, d11, d12, _] = direct_ndc_rows[1];
            let det = d00 * d11 - d01 * d10;
            if det.abs() > 1e-12 && width > 0 && height > 0 {
                let inv = 1.0 / det;
                let sx = 2.0 / width as f32;
                let sy = -2.0 / height as f32;
                Some([
                    [
                        d11 * sx * inv,
                        -d01 * sy * inv,
                        (d11 * (-1.0 - d02) - d01 * (1.0 - d12)) * inv,
                        0.0,
                    ],
                    [
                        -d10 * sx * inv,
                        d00 * sy * inv,
                        (-d10 * (-1.0 - d02) + d00 * (1.0 - d12)) * inv,
                        0.0,
                    ],
                    [0.0, 0.0, 1.0, 0.0],
                ])
            } else {
                None
            }
        };
        Self {
            gpu,
            command,
            size,
            scene,
            direct_ndc_rows,
            scene_from_target,
            flat_covers: scene.flat_covers,
            into: target,
            pipelines: FormatPipelines::new(gpu, target.format),
            from: 0,
            from_step: 0,
            frosts: false,
            stamps,
            instances: 0,
            bindless_set,
            tex_slots,
            bound_bindless_set: false,
            bound_pipeline: vk::Pipeline::null(),
            bound_layout: vk::PipelineLayout::null(),
            bound_binding0: None,
            bound_look: None,
            bound_frost: None,
            bound_layers: None,
            direct_ndc_pushed: false,
            current_scissor: vk::Rect2D::default(),
            skip_shapes_before: None,
            shapes_end: None,
            cull_area: None,
            log_progs: None,
            #[cfg(test)]
            draw_calls: 0,
            #[cfg(test)]
            push_descriptors: 0,
        }
    }

    fn vk_rect(&self, area: [i32; 4]) -> vk::Rect2D {
        target_to_vk_rect(area, self.size)
    }

    fn target_rect(&self, r: vk::Rect2D) -> [i32; 4] {
        vk_to_target_rect(r, self.size.1)
    }

    fn scene_to_target(&self, x: f32, y: f32) -> (f32, f32) {
        let [r0, r1] = self.direct_ndc_rows;
        let nx = r0[0] * x + r0[1] * y + r0[2];
        let ny = r1[0] * x + r1[1] * y + r1[2];
        (
            (nx + 1.0) * self.size.0 as f32 * 0.5,
            (1.0 - ny) * self.size.1 as f32 * 0.5,
        )
    }

    fn is_pixel_aligned_rect(&self, [l, t, r, b]: [f32; 4]) -> bool {
        let [r0, r1] = self.direct_ndc_rows;
        if r0[1] != 0.0 || r1[0] != 0.0 {
            return false;
        }
        let (x0, y0) = self.scene_to_target(l, t);
        let (x1, y1) = self.scene_to_target(r, b);
        let pl = x0.min(x1);
        let pr = x0.max(x1);
        let pt = y0.min(y1);
        let pb = y0.max(y1);
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let aligned = |v: f32| (v - v.round()).abs() <= 1e-3;
        // Edges at or beyond the target viewport bounds are clipped cleanly by
        // the rasterizer with exact 1.0 coverage on every viewport pixel, so
        // zoomed full-screen wallpapers and scrims stay on the fast path.
        (pl <= 0.0 || aligned(pl))
            && (pt <= 0.0 || aligned(pt))
            && (pr >= w || aligned(pr))
            && (pb >= h || aligned(pb))
    }

    fn direct_target_bounds(&self, quad: [f32; 4]) -> [i32; 4] {
        let c0 = self.scene_to_target(quad[0], quad[1]);
        let c1 = self.scene_to_target(quad[2], quad[1]);
        let c2 = self.scene_to_target(quad[0], quad[3]);
        let c3 = self.scene_to_target(quad[2], quad[3]);
        let l = c0.0.min(c1.0).min(c2.0).min(c3.0);
        let t = c0.1.min(c1.1).min(c2.1).min(c3.1);
        let r = c0.0.max(c1.0).max(c2.0).max(c3.0);
        let b = c0.1.max(c1.1).max(c2.1).max(c3.1);
        [
            l.floor() as i32,
            t.floor() as i32,
            r.ceil() as i32,
            b.ceil() as i32,
        ]
    }

    fn flat_cover_of(&self, record: u32) -> Option<[i32; 4]> {
        if let Some(covers) = self.flat_covers
            && let Some(&cover) = covers.get(record as usize)
        {
            return cover;
        }
        self.scene.glasses[record as usize].flat_cover(
            self.scene.clips,
            self.scene.edges,
            self.size,
        )
    }

    /// Target-space opaque flat interior of glass `record`, if it can be drawn
    /// blend-free with `Program::GlassFlatOpaque`.
    fn opaque_flat_interior(&self, record: u32) -> Option<[i32; 4]> {
        if !self.scene.glasses[record as usize].is_opaque_flat() {
            return None;
        }
        self.flat_cover_of(record)
    }

    fn glass_flat_pass(&self, record: u32) -> super::record::GlassFlatPass {
        let mut fp = self.scene.glasses[record as usize].flat_pass();
        if let Some(&ov) = self.scene.flat_overlays.get(record as usize)
            && ov[3] > 0.0
        {
            fp.overlay = ov;
        }
        fp
    }

    /// Intersects `visible` (target-space scissor rects; empty means unclipped)
    /// with `pass_area` in memory space, discarding empty results.
    fn visible_areas(&self, visible: &[[i32; 4]], pass_area: vk::Rect2D) -> InlineRects<16> {
        let mut out = InlineRects::new();
        if visible.is_empty() {
            if !is_empty_rect(pass_area) {
                out.push(pass_area);
            }
            return out;
        }
        for &vis in visible {
            let r = intersect_rect(self.vk_rect(vis), pass_area);
            if !is_empty_rect(r) {
                out.push(r);
            }
        }
        out
    }

    /// Whether the first visible step overwrites every pixel of `area_rect`
    /// with blending disabled (or with holes punched strictly by later opaque
    /// occluders in the same single render pass), letting the initial render
    /// pass use `DONT_CARE`.
    fn first_overwrites(
        &self,
        steps: &[Step],
        area_rect: [i32; 4],
        has_target_frost: bool,
    ) -> bool {
        if self.from != 0 || self.from_step >= steps.len() {
            return false;
        }
        let scene = self.scene;
        let prebuilt = |m: &MaterialStep| {
            !m.fresh
                || m.frozen.is_some()
                || (self.frosts && (m.direct_source.is_some() || m.chain_from.is_some()))
        };
        let first_visible = steps[self.from_step..].iter().find(|step| match step {
            Step::Material(m) => !scene.glasses[m.record as usize].is_anchor(),
            Step::Draws(b) => {
                (b.first..b.first + b.count).any(|i| !scene.draws[i as usize].hidden())
            }
            Step::Shapes { first, count } => {
                (*first..*first + *count).any(|i| scene.shapes[i as usize].quad != [0.0; 4])
            }
            Step::TexQuads { first, count, .. } => {
                (*first..*first + *count).any(|i| scene.tex_quads[i as usize].quad != [0.0; 4])
            }
        });
        let unorm_target = self.into.format != vk::Format::R16G16B16A16_SFLOAT;
        // `cull_after_frosts` only populates `m.visible` by subtracting opaque
        // occluders that follow in paint order. When no mid-pass target frost
        // splits this render pass and the target is UNORM (where src_a == 1
        // multiplies dst by exact 0 without NaN), every punched-out pixel is
        // still overwritten in this same render pass.
        let holes_covered_in_pass = !has_target_frost && self.shapes_end.is_none() && unorm_target;
        match first_visible {
            Some(Step::Material(m))
                if prebuilt(m)
                    && (m.visible.is_empty() || holes_covered_in_pass)
                    && m.window.is_some() =>
            {
                let window = m.window.as_ref().unwrap();
                window.layers.is_none()
                    && window.image.ycbcr.is_none()
                    && scene.draws[window.draw as usize]
                        .window_glass_opaque_covers(
                            &scene.glasses[m.record as usize],
                            window.opaque_surface,
                            self.size,
                        )
                        .into_iter()
                        .flatten()
                        .any(|c| super::record::pixels_contain(c, area_rect))
            }
            Some(Step::Material(m))
                if prebuilt(m)
                    && (m.visible.is_empty() || holes_covered_in_pass)
                    && m.window.is_none() =>
            {
                self.opaque_flat_interior(m.record)
                    .is_some_and(|c| super::record::pixels_contain(c, area_rect))
                    || (unorm_target
                        && scene.glasses[m.record as usize]
                            .opaque_inscribed_rects(scene.clips, scene.edges, self.size)
                            .into_iter()
                            .flatten()
                            .any(|c| super::record::pixels_contain(c, area_rect)))
            }
            Some(Step::Draws(batch))
                if batch.layers.is_none()
                    && batch.image.ycbcr.is_none()
                    && batch.count == 1 =>
            {
                let d0 = &scene.draws[batch.first as usize];
                d0.is_opaque_client()
                    && ((d0.is_simple_slice()
                        && is_full_opacity(d0.opacity())
                        && d0
                            .opaque(None, None, self.size)
                            .into_iter()
                            .flatten()
                            .any(|c| super::record::pixels_contain(c, area_rect)))
                        || d0
                            .simple_interior_rect(
                                scene.clips,
                                self.scene_from_target.as_ref(),
                                self.size,
                            )
                            .is_some_and(|(interior, pass)| {
                                is_full_opacity(pass.opacity)
                                    && super::record::pixels_contain(interior, area_rect)
                            })
                        || (unorm_target
                            && d0.opaque_window_covers(batch.image.opaque, self.size, area_rect)))
            }
            Some(Step::TexQuads { first, count, .. }) if *count >= 1 => {
                let tq = &scene.tex_quads[*first as usize];
                tq.is_opaque_image()
                    && self.is_pixel_aligned_rect(tq.quad)
                    && super::record::pixels_contain(
                        self.direct_target_bounds(tq.quad),
                        area_rect,
                    )
            }
            _ => false,
        }
    }

    /// Folds leading fullscreen unclipped solid rects directly into hardware
    /// `AttachmentLoadOp::CLEAR` on the CPU, eliminating redundant full-target
    /// fills on Home, App Drawer, Shade, and Recents.
    fn fold_leading_clear(&self, steps: &[Step], area_rect: [i32; 4]) -> Option<(u32, [f32; 4])> {
        let Some(Step::Shapes { first, count }) = steps.first() else {
            return None;
        };
        let [r0, r1] = self.direct_ndc_rows;
        let axis_aligned = (r0[1] == 0.0 && r1[0] == 0.0) || (r0[0] == 0.0 && r1[1] == 0.0);
        if !axis_aligned {
            return None;
        }
        let mut rgba = [0.0f32; 4];
        let mut folded_end = *first;
        let mut folded_any = false;
        for idx in *first..*first + *count {
            if self.shapes_end.is_some_and(|end| idx >= end) {
                break;
            }
            let s = &self.scene.shapes[idx as usize];
            if s.quad == [0.0; 4] {
                folded_end = idx + 1;
                continue;
            }
            if !s.is_clear_fill() {
                break;
            }
            let ql = s.quad[0].max(s.rect[0]);
            let qt = s.quad[1].max(s.rect[1]);
            let qr = s.quad[2].min(s.rect[2]);
            let qb = s.quad[3].min(s.rect[3]);
            if qr <= ql || qb <= qt {
                break;
            }
            let c0 = self.scene_to_target(ql, qt);
            let c1 = self.scene_to_target(qr, qb);
            // Pixel `ix` covers `[ix, ix+1]` around center `ix+0.5`, so
            // `ceil(min)..floor(max)` has exact 1.0 coverage without padding.
            let inner = [
                c0.0.min(c1.0).ceil() as i32,
                c0.1.min(c1.1).ceil() as i32,
                c0.0.max(c1.0).floor() as i32,
                c0.1.max(c1.1).floor() as i32,
            ];
            if !super::record::pixels_contain(inner, area_rect) {
                break;
            }
            let op = s.params0[3];
            let sr = s.color[0] * op;
            let sg = s.color[1] * op;
            let sb = s.color[2] * op;
            let sa = (s.color[3] * op).clamp(0.0, 1.0);
            let inv = 1.0 - sa;
            rgba = [
                (sr + rgba[0] * inv).clamp(0.0, 1.0),
                (sg + rgba[1] * inv).clamp(0.0, 1.0),
                (sb + rgba[2] * inv).clamp(0.0, 1.0),
                (sa + rgba[3] * inv).clamp(0.0, 1.0),
            ];
            folded_end = idx + 1;
            folded_any = true;
        }
        folded_any.then_some((folded_end, rgba))
    }

    /// Returns whether `step` writes any pixel inside `other`'s frost read
    /// region, skipping exterior rounded-corner shadow spandrels that lie
    /// strictly outside `other`'s rounded window frame.
    fn step_writes_into_material_region(
        &self,
        step: &Step,
        other: &MaterialStep,
        other_corners: Option<[[i32; 4]; 4]>,
    ) -> bool {
        let region = other.plan.region;
        let scene = self.scene;
        match step {
            Step::Draws(batch) => {
                let first = batch.first.max(self.from);
                (first..batch.first + batch.count).any(|index| {
                    let draw = &scene.draws[index as usize];
                    !draw.hidden() && super::record::pixels_overlap(draw.bounds(self.size), region)
                })
            }
            Step::Shapes { first, count } => {
                let target = [0, 0, self.size.0 as i32, self.size.1 as i32];
                let sft = scene.glasses[other.record as usize].scene_from_target();
                (*first..*first + *count).any(|index| {
                    if self.shape_skipped(index) {
                        return false;
                    }
                    let sh = &scene.shapes[index as usize];
                    if sh.quad == [0.0; 4] {
                        return false;
                    }
                    let b = super::record::pixels_intersect(
                        self.direct_target_bounds(sh.quad),
                        target,
                    );
                    if !super::record::pixels_overlap(b, region) {
                        return false;
                    }
                    if let Some(boxes) = other_corners {
                        let c = sh.exterior_corner_spandrel(b, sft, scene.clips, scene.edges)
                            as usize;
                        if (1..=4).contains(&c) && super::record::pixels_contain(boxes[c - 1], b) {
                            return false;
                        }
                    }
                    true
                })
            }
            Step::TexQuads { first, count, .. } => (*first..*first + *count).any(|index| {
                let quad = scene.tex_quads[index as usize].quad;
                quad != [0.0; 4]
                    && super::record::pixels_overlap(self.direct_target_bounds(quad), region)
            }),
            Step::Material(m) => {
                if scene.glasses[m.record as usize].is_anchor() {
                    return false;
                }
                if !m.visible.is_empty() {
                    m.visible
                        .iter()
                        .any(|&v| super::record::pixels_overlap(v, region))
                } else if let Some(w) = &m.window {
                    super::record::pixels_overlap(scene.draws[w.draw as usize].bounds(self.size), region)
                } else {
                    super::record::pixels_overlap(
                        scene.glasses[m.record as usize].output_bounds(self.size),
                        region,
                    )
                }
            }
        }
    }

    /// Conservative union bounds for a render pass segment starting at `start`
    /// up to (not including) the next un-done frost break. Draw bounds are
    /// padded by 1 pixel so sub-pixel edges are never clipped by the scoped
    /// renderArea/scissor.
    fn segment_area(
        &self,
        steps: &[Step],
        start: usize,
        frost_done: &[bool],
        area: vk::Rect2D,
    ) -> vk::Rect2D {
        let scene = self.scene;
        let mut union: Option<[i32; 4]> = None;
        let mut include = |b: [i32; 4]| {
            union = Some(match union {
                Some([l, t, r, bot]) => [l.min(b[0]), t.min(b[1]), r.max(b[2]), bot.max(b[3])],
                None => b,
            });
        };
        let mut seg_reached = self.from == 0
            || steps[..start].iter().any(|s| {
                matches!(s, Step::Draws(batch) if batch.first + batch.count >= self.from)
            });
        for (idx, s) in steps.iter().enumerate().skip(start) {
            if let Step::Draws(batch) = s {
                seg_reached |= batch.first + batch.count >= self.from;
            }
            if let Step::Material(m) = s
                && m.fresh
                && self.frosts
                && m.frozen.is_none()
                && !frost_done[idx]
            {
                break;
            }
            match s {
                Step::Draws(batch) => {
                    if batch.first + batch.count <= self.from {
                        continue;
                    }
                    let first = batch.first.max(self.from);
                    for index in first..batch.first + batch.count {
                        let draw = &scene.draws[index as usize];
                        if !draw.hidden() {
                            include(pad_bounds(draw.bounds(self.size)));
                        }
                    }
                }
                Step::Shapes { first, count } if seg_reached => {
                    for index in *first..*first + *count {
                        if self.shape_skipped(index) {
                            continue;
                        }
                        let quad = scene.shapes[index as usize].quad;
                        if quad != [0.0; 4] {
                            include(pad_bounds(self.direct_target_bounds(quad)));
                        }
                    }
                }
                Step::TexQuads { first, count, .. } if seg_reached => {
                    for index in *first..*first + *count {
                        let quad = scene.tex_quads[index as usize].quad;
                        if quad != [0.0; 4] {
                            include(pad_bounds(self.direct_target_bounds(quad)));
                        }
                    }
                }
                Step::Material(m) if seg_reached => {
                    if !m.visible.is_empty() {
                        for &vis in &m.visible {
                            include(vis);
                        }
                    } else {
                        include(scene.glasses[m.record as usize].output_bounds(self.size));
                        if let Some(w) = &m.window {
                            include(pad_bounds(scene.draws[w.draw as usize].bounds(self.size)));
                        }
                    }
                }
                Step::Shapes { .. } | Step::TexQuads { .. } | Step::Material(_) => {}
            }
        }
        match union {
            Some(bounds) => intersect_rect(self.vk_rect(bounds), area),
            None => vk::Rect2D::default(),
        }
    }

    fn quad_overlaps_padded(&self, quad: [f32; 4], region: [i32; 4]) -> bool {
        quad != [0.0; 4]
            && super::record::pixels_overlap(pad_bounds(self.direct_target_bounds(quad)), region)
    }

    fn step_overlaps(&self, step: &Step, region: [i32; 4]) -> bool {
        match step {
            Step::Draws(batch) => {
                batch.first + batch.count > self.from
                    && (batch.first.max(self.from)..batch.first + batch.count).any(|index| {
                        let draw = &self.scene.draws[index as usize];
                        !draw.hidden()
                            && super::record::pixels_overlap(
                                pad_bounds(draw.bounds(self.size)),
                                region,
                            )
                    })
            }
            Step::Shapes { first, count } => (*first..*first + *count).any(|index| {
                !self.shape_skipped(index)
                    && self.quad_overlaps_padded(self.scene.shapes[index as usize].quad, region)
            }),
            Step::TexQuads { first, count, .. } => (*first..*first + *count).any(|index| {
                self.quad_overlaps_padded(self.scene.tex_quads[index as usize].quad, region)
            }),
            Step::Material(m) => {
                if self.scene.glasses[m.record as usize].is_anchor() {
                    return false;
                }
                if !m.visible.is_empty() {
                    m.visible
                        .iter()
                        .any(|&v| super::record::pixels_overlap(v, region))
                } else if let Some(w) = &m.window {
                    super::record::pixels_overlap(
                        pad_bounds(self.scene.draws[w.draw as usize].bounds(self.size)),
                        region,
                    ) || super::record::pixels_overlap(
                        self.scene.glasses[m.record as usize].output_bounds(self.size),
                        region,
                    )
                } else {
                    super::record::pixels_overlap(
                        self.scene.glasses[m.record as usize].output_bounds(self.size),
                        region,
                    )
                }
            }
        }
    }

    fn shape_program(&self, s: &Shape) -> Program {
        match (s.flags[0], s.flags[1], s.flags[2] > 0) {
            (super::record::SHAPE_KIND_RRECT, 0, false) => {
                if s.params0[0] <= 0.0
                    && s.radii_top == [0.0; 4]
                    && s.radii_bottom == [0.0; 4]
                    && s.quad[2] > s.quad[0]
                    && s.quad[3] > s.quad[1]
                {
                    let clamped = [
                        s.quad[0].max(s.rect[0]),
                        s.quad[1].max(s.rect[1]),
                        s.quad[2].min(s.rect[2]),
                        s.quad[3].min(s.rect[3]),
                    ];
                    if clamped[2] > clamped[0]
                        && clamped[3] > clamped[1]
                        && self.is_pixel_aligned_rect(clamped)
                    {
                        return if is_full_opacity(s.color[3] * s.params0[3]) {
                            Program::ShapeRectOpaque
                        } else {
                            Program::ShapeRect
                        };
                    }
                }
                Program::ShapeSimple
            }
            (super::record::SHAPE_KIND_RRECT, 1, false)
                if self
                    .scene
                    .clips
                    .get(s.aux[0] as usize)
                    .is_some_and(super::record::ClipRecord::is_axis_aligned_rrect) =>
            {
                Program::ShapeSimpleClipped
            }
            (super::record::SHAPE_KIND_RRECT, 0, true)
                if s.flags[2] == 2 && s.params0[2] < 0.5 =>
            {
                Program::ShapeLinear
            }
            (super::record::SHAPE_KIND_RRECT, 1, true)
                if s.flags[2] == 2
                    && s.params0[2] < 0.5
                    && self
                        .scene
                        .clips
                        .get(s.aux[0] as usize)
                        .is_some_and(super::record::ClipRecord::is_axis_aligned_rrect) =>
            {
                Program::ShapeLinearClipped
            }
            (super::record::SHAPE_KIND_PATH, 0, _) => Program::ShapePath,
            (super::record::SHAPE_KIND_PATH, _, _) => Program::ShapePathClipped,
            _ => Program::Shape,
        }
    }

    fn tex_program(&self, tq: &TexQuad) -> Program {
        match (tq.mode(), tq.flags[1] > 0) {
            (3, false) => Program::DirectTexBlur,
            (3, true) => Program::DirectTexBlurClipped,
            (0, false) if self.is_pixel_aligned_rect(tq.quad) => {
                if tq.is_opaque_image() {
                    Program::DirectTexImageOpaque
                } else {
                    Program::DirectTexImage
                }
            }
            (1 | 2, false) => Program::DirectTexGlyph,
            _ => Program::DirectTex,
        }
    }

    fn tex_program_bindless(&self, tq: &TexQuad) -> Program {
        match (tq.mode(), tq.flags[1] > 0) {
            (3, false) => Program::DirectTexBlurBindless,
            (3, true) => Program::DirectTexBlurClippedBindless,
            (0, false) if self.is_pixel_aligned_rect(tq.quad) => {
                if tq.is_opaque_image() {
                    Program::DirectTexImageBindlessOpaque
                } else {
                    Program::DirectTexImageBindless
                }
            }
            (1 | 2, false) => Program::DirectTexGlyphBindless,
            _ => Program::DirectTexBindless,
        }
    }

    fn tex_slot(&self, quad_index: u32) -> u32 {
        self.tex_slots
            .get(quad_index as usize)
            .copied()
            .unwrap_or(BINDLESS_NONE)
    }

    fn draw_slot(&self, draw_index: u32) -> u32 {
        self.tex_slots
            .get(self.scene.tex_quads.len() + draw_index as usize)
            .copied()
            .unwrap_or(BINDLESS_NONE)
    }

    /// Computes a 32x16 tile-aligned `DONT_CARE` interior sub-rect of `load_area`
    /// when an opaque flat glass covers at least half of `load_area` and all
    /// following steps in the segment can be cleanly replayed across disjoint tiles.
    fn tiled_resume_inner(
        &self,
        flat_interior: Option<[i32; 4]>,
        load_area: vk::Rect2D,
        _later_steps: &[Step],
    ) -> Option<vk::Rect2D> {
        #[cfg(test)]
        let tbdr = self
            .gpu
            .tbdr_override
            .load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(test))]
        let tbdr = self.gpu.tbdr;
        if !tbdr {
            return None;
        }
        let interior = flat_interior?;
        // Intersect and snap to 32x16 Vulkan tile boundaries directly in memory
        // space so the DONT_CARE interior and LOAD borders form an exact
        // disjoint partition of `load_area`.
        let raw = intersect_rect(self.vk_rect(interior), load_area);
        if is_empty_rect(raw) {
            return None;
        }
        let [lx0, ly0, lx1, ly1] = rect_edges(load_area);
        let [rx0, ry0, rx1, ry1] = rect_edges(raw);
        let snap_lo = |v: i32, edge: i32, align: i32| {
            if v <= edge {
                edge
            } else {
                ((v + align - 1) / align) * align
            }
        };
        let snap_hi = |v: i32, edge: i32, align: i32| {
            if v >= edge {
                edge
            } else {
                (v / align) * align
            }
        };
        let ix0 = snap_lo(rx0, lx0, 32);
        let iy0 = snap_lo(ry0, ly0, 16);
        let ix1 = snap_hi(rx1, lx1, 32);
        let iy1 = snap_hi(ry1, ly1, 16);
        if ix1 <= ix0 || iy1 <= iy0 {
            return None;
        }
        let inner_vk = rect_from_edges([ix0, iy0, ix1, iy1]);
        let inner_px = inner_vk.extent.width as u64 * inner_vk.extent.height as u64;
        let load_px = load_area.extent.width as u64 * load_area.extent.height as u64;
        (inner_px >= 128 * 128 && inner_px * 2 >= load_px).then_some(inner_vk)
    }

    /// On TBDR GPUs, when a frost-split `LOAD` resume spans distant top and
    /// bottom draws (e.g., an early sliding shade at `y=0..168` plus the home
    /// gesture pill at `y=2680..2694`), splits `load_area` into two disjoint
    /// memory-space bands around the largest empty horizontal gap so untouched
    /// middle tiles are neither loaded from nor written back to RAM.
    fn disjoint_resume_bands(
        &self,
        steps: &[Step],
        start: usize,
        end: usize,
        load_area: vk::Rect2D,
    ) -> Option<[vk::Rect2D; 2]> {
        #[cfg(test)]
        let tbdr = self
            .gpu
            .tbdr_override
            .load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(test))]
        let tbdr = self.gpu.tbdr;
        if !tbdr {
            return None;
        }
        let scene = self.scene;
        let mut rects = InlineRects::<64>::new();
        let mut push_target = |b: [i32; 4]| -> bool {
            let r = intersect_rect(self.vk_rect(b), load_area);
            if is_empty_rect(r) {
                return true;
            }
            if rects.len >= 64 {
                return false;
            }
            rects.push(r);
            true
        };
        for s in &steps[start..end] {
            match s {
                Step::Draws(batch) => {
                    if batch.first + batch.count <= self.from {
                        continue;
                    }
                    let first = batch.first.max(self.from);
                    for index in first..batch.first + batch.count {
                        let draw = &scene.draws[index as usize];
                        if !draw.hidden() && !push_target(pad_bounds(draw.bounds(self.size))) {
                            return None;
                        }
                    }
                }
                Step::Shapes { first, count } => {
                    for index in *first..*first + *count {
                        if self.shape_skipped(index) {
                            continue;
                        }
                        let quad = scene.shapes[index as usize].quad;
                        if quad != [0.0; 4]
                            && !push_target(pad_bounds(self.direct_target_bounds(quad)))
                        {
                            return None;
                        }
                    }
                }
                Step::TexQuads { first, count, .. } => {
                    for index in *first..*first + *count {
                        let quad = scene.tex_quads[index as usize].quad;
                        if quad != [0.0; 4]
                            && !push_target(pad_bounds(self.direct_target_bounds(quad)))
                        {
                            return None;
                        }
                    }
                }
                Step::Material(m) => {
                    if scene.glasses[m.record as usize].is_anchor() {
                        continue;
                    }
                    if !m.visible.is_empty() {
                        for &vis in &m.visible {
                            if !push_target(vis) {
                                return None;
                            }
                        }
                    } else {
                        if !push_target(scene.glasses[m.record as usize].output_bounds(self.size)) {
                            return None;
                        }
                        if let Some(w) = &m.window
                            && !push_target(pad_bounds(
                                scene.draws[w.draw as usize].bounds(self.size),
                            ))
                        {
                            return None;
                        }
                    }
                }
            }
        }
        let slice = rects.as_slice();
        if slice.len() < 2 {
            return None;
        }
        // Sort by top memory row and find the widest vertical gap separating
        // all earlier rectangles from all later rectangles.
        let mut order = [0usize; 64];
        let n = slice.len();
        for (i, slot) in order.iter_mut().take(n).enumerate() {
            *slot = i;
        }
        order[..n].sort_unstable_by_key(|&i| slice[i].offset.y);
        let mut max_y1 = slice[order[0]].offset.y + slice[order[0]].extent.height as i32;
        let mut best_gap = 0i32;
        let mut best_split = 0usize;
        for split in 1..n {
            let r = slice[order[split]];
            let gap = r.offset.y - max_y1;
            if gap > best_gap {
                best_gap = gap;
                best_split = split;
            }
            max_y1 = max_y1.max(r.offset.y + r.extent.height as i32);
        }
        if best_gap < 32 || best_split == 0 {
            return None;
        }
        let union_of = |indices: &[usize]| -> vk::Rect2D {
            let mut e = rect_edges(slice[indices[0]]);
            for &idx in &indices[1..] {
                let re = rect_edges(slice[idx]);
                e = [e[0].min(re[0]), e[1].min(re[1]), e[2].max(re[2]), e[3].max(re[3])];
            }
            rect_from_edges(e)
        };
        let band_a = union_of(&order[..best_split]);
        let band_b = union_of(&order[best_split..n]);
        let load_px = u64::from(load_area.extent.width) * u64::from(load_area.extent.height);
        let bands_px = u64::from(band_a.extent.width) * u64::from(band_a.extent.height)
            + u64::from(band_b.extent.width) * u64::from(band_b.extent.height);
        // Require at least 40% tile savings (and >= 8192 px saved) so two
        // small LOAD passes beat one tall LOAD pass cleanly.
        (bands_px * 5 <= load_px * 3 && load_px.saturating_sub(bands_px) >= 8192)
            .then_some([band_a, band_b])
    }

    /// Whether shape `index` is left out of this pass.
    fn shape_skipped(&self, index: u32) -> bool {
        self.skip_shapes_before.is_some_and(|cut| index < cut)
            || self.shapes_end.is_some_and(|end| index >= end)
    }

    fn invalidate_descriptors(&mut self) {
        self.bound_bindless_set = false;
        self.bound_binding0 = None;
        self.bound_look = None;
        self.bound_frost = None;
        self.bound_layers = None;
        self.direct_ndc_pushed = false;
    }

    unsafe fn ensure_bindless_set(&mut self) {
        debug_assert!(self.bindless_set != vk::DescriptorSet::null());
        if self.bound_layout != self.gpu.bindless_layout {
            self.invalidate_descriptors();
            self.bound_layout = self.gpu.bindless_layout;
        }
        if !self.bound_bindless_set {
            // SAFETY: recording into a command buffer with a live bindless set.
            unsafe {
                self.gpu.device.cmd_bind_descriptor_sets(
                    self.command,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.gpu.bindless_layout,
                    1,
                    &[self.bindless_set],
                    &[],
                );
            }
            self.bound_bindless_set = true;
        }
    }

    unsafe fn push<T: Copy>(&mut self, value: &T) {
        self.direct_ndc_pushed = false;
        // SAFETY: upheld by caller.
        unsafe {
            push_constants(&self.gpu.device, self.command, self.gpu.layout, value);
        }
    }

    unsafe fn ensure_direct_ndc(&mut self) {
        if !self.direct_ndc_pushed {
            let rows = self.direct_ndc_rows;
            // SAFETY: upheld by caller.
            unsafe {
                push_constants(&self.gpu.device, self.command, self.gpu.layout, &rows);
            }
            self.direct_ndc_pushed = true;
        }
    }

    unsafe fn set_scissor(&mut self, rect: vk::Rect2D) {
        if self.current_scissor != rect {
            // SAFETY: upheld by caller.
            unsafe { self.gpu.device.cmd_set_scissor(self.command, 0, &[rect]) };
            self.current_scissor = rect;
        }
    }

    unsafe fn ensure_images(
        &mut self,
        image: &Image,
        nearest: bool,
        look: Option<&Image>,
        frost: Option<&Image>,
    ) {
        let layout = self.gpu.layout_for(image);
        // SAFETY: upheld by caller.
        unsafe { self.ensure_images_in(layout, image, nearest, look, frost, None) }
    }

    /// `ensure_images` with a layered draw's further layers, in the `layout`
    /// `layered_layout` gives for them.
    unsafe fn ensure_images_in(
        &mut self,
        layout: vk::PipelineLayout,
        image: &Image,
        nearest: bool,
        look: Option<&Image>,
        frost: Option<&Image>,
        layers: Option<&Layers>,
    ) {
        if self.bound_layout != layout {
            self.invalidate_descriptors();
            self.bound_layout = layout;
        }
        // Chroma has half the luma's texels: it always filters, as a
        // conversion does. A texel's centre reads the same either way.
        let nearest = nearest
            && image.chroma.is_none()
            && layers.is_none_or(|layers| layers.iter().all(|layer| layer.chroma.is_none()));
        let b0_key = (image.view, nearest, layout);
        let need_b0 = self.bound_binding0 != Some(b0_key);
        let need_frost = frost.is_some_and(|f| self.bound_frost != Some(f.view));
        let need_look = look.is_some_and(|l| self.bound_look != Some(l.view));
        let layers_key = layers.map(|l| (std::array::from_fn(|i| l[i].view), nearest));
        let need_layers = layers_key.is_some() && self.bound_layers != layers_key;
        if !need_b0 && !need_frost && !need_look && !need_layers {
            return;
        }
        let gpu = self.gpu;
        let info = |img: &Image, nearest: bool| {
            [vk::DescriptorImageInfo::default()
                .sampler(gpu.samplers[usize::from(!nearest)])
                .image_view(img.view)
                .image_layout(img.sampled_layout)]
        };
        let infos = [
            need_b0.then(|| info(image, nearest)),
            need_frost.then(|| info(frost.unwrap(), false)),
            need_look.then(|| info(look.unwrap(), false)),
        ];
        let layer_infos: Option<[vk::DescriptorImageInfo; LAYERS]> = need_layers.then(|| {
            let l = layers.unwrap();
            std::array::from_fn(|layer| {
                vk::DescriptorImageInfo::default()
                    .sampler(gpu.samplers[usize::from(!nearest)])
                    .image_view(l[layer].view)
                    .image_layout(l[layer].sampled_layout)
            })
        });
        let mut writes = [vk::WriteDescriptorSet::default(); 4];
        let mut count = 0;
        for (binding, info) in infos.iter().enumerate() {
            if let Some(info) = info {
                writes[count] = vk::WriteDescriptorSet::default()
                    .dst_binding(binding as u32)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(info);
                count += 1;
            }
        }
        if let Some(layer_infos) = &layer_infos {
            writes[count] = vk::WriteDescriptorSet::default()
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(layer_infos);
            count += 1;
        }
        // SAFETY: upheld by caller.
        unsafe {
            gpu.push.cmd_push_descriptor_set(
                self.command,
                vk::PipelineBindPoint::GRAPHICS,
                layout,
                1,
                &writes[..count],
            );
        }
        #[cfg(test)]
        {
            self.push_descriptors += 1;
        }
        if need_b0 {
            self.bound_binding0 = Some(b0_key);
        }
        if need_frost {
            self.bound_frost = frost.map(|f| f.view);
        }
        if need_look {
            self.bound_look = look.map(|l| l.view);
        }
        if need_layers {
            self.bound_layers = layers_key;
        }
    }

    unsafe fn ensure_bound_image(&mut self, batch: &Batch, need_look: bool) {
        // SAFETY: upheld by caller.
        unsafe {
            self.ensure_images(
                &batch.image,
                batch.nearest,
                need_look.then_some(&batch.look),
                None,
            );
        }
    }

    unsafe fn use_pipeline(&mut self, wanted: vk::Pipeline, layout: vk::PipelineLayout) {
        if self.bound_layout != layout {
            self.invalidate_descriptors();
            self.bound_layout = layout;
        }
        if self.bound_pipeline != wanted {
            // SAFETY: recording into a command buffer with a live pipeline.
            unsafe {
                self.gpu.device.cmd_bind_pipeline(
                    self.command,
                    vk::PipelineBindPoint::GRAPHICS,
                    wanted,
                );
            }
            self.bound_pipeline = wanted;
        }
    }

    unsafe fn use_program(&mut self, program: Program) -> Result<()> {
        // SAFETY: upheld by caller.
        unsafe { self.use_program_with(program, FEATURES_ALL) }
    }

    /// `use_program` for draws that need no more than `features`
    /// (`record::FEATURE_*`): the pipeline specialized for them once built.
    unsafe fn use_program_with(&mut self, program: Program, features: u32) -> Result<()> {
        let layout = self.gpu.program_layout(program);
        // SAFETY: upheld by caller.
        unsafe { self.use_program_in(program, layout, features) }
    }

    /// `use_program_with` on the `layout` that samples the draw's images,
    /// which carries the conversions of its YCbCr ones.
    unsafe fn use_program_in(
        &mut self,
        program: Program,
        layout: vk::PipelineLayout,
        features: u32,
    ) -> Result<()> {
        if let Some((_, _, counts)) = &mut self.log_progs {
            counts[program as usize] += 1;
        }
        let wanted = self.pipelines.get_for(program, layout, features)?;
        // SAFETY: upheld by caller.
        unsafe { self.use_pipeline(wanted, layout) };
        Ok(())
    }

    fn flush_pass_log(&mut self) {
        let Some((area, load, counts)) = self.log_progs.take() else {
            return;
        };
        let load_str = match load {
            vk::AttachmentLoadOp::DONT_CARE => "dont_care",
            vk::AttachmentLoadOp::CLEAR => "clear",
            vk::AttachmentLoadOp::LOAD => "load",
            _ => "other",
        };
        let mut parts = Vec::new();
        for prog in Program::ALL {
            let n = counts[prog as usize];
            if n > 0 {
                parts.push(format!("{}:{n}", prog.name()));
            }
        }
        tracing::info!(
            fmt = ?self.into.format,
            area = format!("{}x{}", area.extent.width, area.extent.height),
            load = load_str,
            progs = parts.join(","),
            "stagecraft_pass"
        );
    }

    unsafe fn begin_rendering(
        &mut self,
        area: vk::Rect2D,
        load: vk::AttachmentLoadOp,
        clear_rgba: [f32; 4],
    ) {
        if super::frame_log_enabled() {
            self.flush_pass_log();
            self.log_progs = Some((area, load, [0; Program::COUNT]));
        }
        // SAFETY: recording; `self.into` is COLOR_ATTACHMENT_OPTIMAL.
        unsafe {
            begin_color_pass(
                &self.gpu.device,
                self.command,
                self.into.view,
                self.size,
                area,
                load,
                clear_rgba,
            );
        }
        self.current_scissor = area;
    }

    unsafe fn draw_standalone_glass(
        &mut self,
        record: u32,
        image: &Image,
        vis_areas: &[vk::Rect2D],
        restore_area: vk::Rect2D,
        opaque_frost: bool,
    ) -> Result<()> {
        let scene = self.scene;
        let g = &scene.glasses[record as usize];
        let glass_bounds = self.vk_rect(g.clipped_output_bounds(scene.clips, self.size));
        if is_empty_rect(glass_bounds) || vis_areas.is_empty() {
            return Ok(());
        }
        let flat_program = if opaque_frost && g.is_opaque_flat() {
            Program::GlassFlatOpaque
        } else {
            Program::GlassFlat
        };
        let plain_flat = g.is_plain_flat();
        let has_folded_overlay = scene
            .flat_overlays
            .get(record as usize)
            .is_some_and(|ov| ov[3] > 0.0);
        let mut flat_interiors = [vk::Rect2D::default(); 3];
        let mut flat_interior_count = 0usize;
        if !plain_flat {
            if has_folded_overlay {
                if let Some(r) = self.flat_cover_of(record) {
                    flat_interiors[0] = self.vk_rect(r);
                    flat_interior_count = 1;
                }
            } else {
                for r in g
                    .flat_interior_rects_with_edges(scene.clips, scene.edges)
                    .into_iter()
                    .flatten()
                {
                    flat_interiors[flat_interior_count] = self.vk_rect(r);
                    flat_interior_count += 1;
                }
            }
        }
        let flat_pass =
            (plain_flat || flat_interior_count > 0).then(|| self.glass_flat_pass(record));
        let mut flat_rects = InlineRects::<16>::new();
        let mut glass_rects = InlineRects::<16>::new();
        for &area_i in vis_areas {
            let clipped = intersect_rect(glass_bounds, area_i);
            if is_empty_rect(clipped) {
                continue;
            }
            if plain_flat {
                flat_rects.push(clipped);
            } else if flat_interior_count > 0 {
                let outer = clipped;
                let mut active_holes = [vk::Rect2D::default(); 3];
                let mut hole_count = 0usize;
                for &interior_vk in &flat_interiors[..flat_interior_count] {
                    let inner = intersect_rect(interior_vk, outer);
                    if (inner.extent.width as u64) * (inner.extent.height as u64) >= 32 * 32 {
                        active_holes[hole_count] = inner;
                        hole_count += 1;
                    }
                }
                if hole_count == 1 && active_holes[0] == outer {
                    flat_rects.push(outer);
                } else if hole_count > 0 {
                    for &h in &active_holes[..hole_count] {
                        flat_rects.push(h);
                    }
                    subtract_multi_rect_strips(outer, &active_holes[..hole_count], &mut glass_rects);
                } else {
                    glass_rects.push(clipped);
                }
            } else {
                glass_rects.push(clipped);
            }
        }
        if flat_rects.is_empty() && glass_rects.is_empty() {
            return Ok(());
        }
        let gpu = self.gpu;
        let d = &gpu.device;
        let command = self.command;
        // SAFETY: recording inside an active render pass; handles are retained.
        unsafe {
            self.ensure_images(image, false, None, None);
            if !flat_rects.is_empty() {
                self.use_program(flat_program)?;
                self.push(flat_pass.as_ref().unwrap());
                for &r in flat_rects.as_slice() {
                    self.set_scissor(r);
                    d.cmd_draw(command, 4, 1, 0, record);
                }
            }
            if !glass_rects.is_empty() {
                self.push(&g.pass(record));
                self.use_program_with(Program::Glass, g.features(scene.clips))?;
                for &r in glass_rects.as_slice() {
                    self.set_scissor(r);
                    d.cmd_draw(command, 4, 1, 0, record);
                }
            }
            self.set_scissor(restore_area);
            self.stamps.stamp(Some(gpu_timing::GLASS));
        }
        Ok(())
    }

    unsafe fn draw_batch(&mut self, batch: &Batch, cur_area: vk::Rect2D) -> Result<()> {
        let first = batch.first.max(self.from);
        let count = batch.first + batch.count - first;
        // SAFETY: forwarded from active render pass.
        unsafe { self.draw_batch_range(batch, first, count, cur_area) }
    }

    unsafe fn draw_batch_range(
        &mut self,
        batch: &Batch,
        first: u32,
        count: u32,
        cur_area: vk::Rect2D,
    ) -> Result<()> {
        let gpu = self.gpu;
        let d = &gpu.device;
        let command = self.command;
        let scene = self.scene;
        // The cases the batch's draws need: the compose pipelines are
        // specialized for them.
        let features = (first..first + count).fold(0, |features, i| {
            features | scene.draws[i as usize].features(scene.clips)
        });
        // SAFETY: recording inside an active render pass; handles are retained.
        unsafe {
            if let Some(layers) = &batch.layers {
                let features = (first..first + count).fold(0, |features, i| {
                    features | scene.draws[i as usize].layered_features(scene.draws, scene.clips)
                });
                let layout = gpu.layered_layout(&batch.image, layers)?;
                self.use_program_in(Program::ComposeLayered, layout, features)?;
                self.ensure_images_in(
                    layout,
                    &batch.image,
                    batch.nearest,
                    Some(&batch.look),
                    None,
                    Some(layers),
                );
                for draw_index in first..first + count {
                    self.push(&draw_index);
                    d.cmd_draw(command, 4, 1, 0, draw_index);
                }
                self.instances += count;
                self.stamps.stamp(Some(draw_timing_kind(
                    &scene.draws[first as usize],
                    batch.nearest,
                )));
                return Ok(());
            } else {
                let mut need_look = true;
                if count == 1 {
                    let d0 = &scene.draws[first as usize];
                    match batch.image.ycbcr {
                        Some(ycbcr) => {
                            self.use_program_in(Program::ComposeSingle, ycbcr.layout, features)?;
                            self.push(&first);
                        }
                        None if d0.is_simple_slice() => {
                            need_look = false;
                            let pass = d0.slice_simple_pass();
                            self.use_program(slice_simple_program(
                                d0.is_opaque_client(),
                                pass.opacity,
                            ))?;
                            self.push(&pass);
                        }
                        None => {
                            if let Some((interior, pass)) = d0.simple_interior_rect(
                                scene.clips,
                                self.scene_from_target.as_ref(),
                                self.size,
                            ) {
                                let outer =
                                    intersect_rect(self.vk_rect(d0.bounds(self.size)), cur_area);
                                let inner = intersect_rect(self.vk_rect(interior), outer);
                                if !is_empty_rect(inner)
                                    && (inner == outer
                                        || (inner.extent.width as u64)
                                            * (inner.extent.height as u64)
                                            >= 32 * 32)
                                {
                                    self.ensure_bound_image(batch, inner != outer);
                                    self.use_program(slice_simple_program(
                                        d0.is_opaque_client(),
                                        pass.opacity,
                                    ))?;
                                    self.push(&pass);
                                    self.set_scissor(inner);
                                    d.cmd_draw(command, 4, 1, 0, first);
                                    if inner != outer {
                                        let mut pushed = false;
                                        for strip in subtract_rect_strips(outer, inner) {
                                            if !pushed {
                                                self.push(&first);
                                                self.use_program_with(
                                                    Program::ComposeSingle,
                                                    features,
                                                )?;
                                                pushed = true;
                                            }
                                            self.set_scissor(strip);
                                            d.cmd_draw(command, 4, 1, 0, first);
                                        }
                                    }
                                    self.set_scissor(cur_area);
                                    self.instances += 1;
                                    self.stamps
                                        .stamp(Some(draw_timing_kind(d0, batch.nearest)));
                                    return Ok(());
                                }
                            }
                            self.use_program_with(Program::ComposeSingle, features)?;
                            self.push(&first);
                        }
                    }
                } else if let Some(ycbcr) = batch.image.ycbcr {
                    self.use_program_in(Program::Compose, ycbcr.layout, features)?;
                } else if (first..first + count)
                    .all(|i| scene.draws[i as usize].is_simple_slice())
                {
                    need_look = false;
                    let all_opaque = (first..first + count).all(|i| {
                        let di = &scene.draws[i as usize];
                        di.is_opaque_client() && is_full_opacity(di.opacity())
                    });
                    self.use_program(if all_opaque {
                        Program::SliceSimpleBatchOpaque
                    } else {
                        Program::SliceSimpleBatch
                    })?;
                } else {
                    self.use_program_with(Program::Compose, features)?;
                }
                self.ensure_bound_image(batch, need_look);
            }
            d.cmd_draw(command, 4, count, 0, first);
            #[cfg(test)]
            {
                self.draw_calls += 1;
            }
            self.instances += count;
            self.stamps.stamp(Some(draw_timing_kind(
                &scene.draws[first as usize],
                batch.nearest,
            )));
        }
        Ok(())
    }

    /// Merges 2+ consecutive contiguous simple-slice `Step::Draws` batches
    /// (with matching opaque blend state and valid bindless slots) into a
    /// single instanced bindless `vkCmdDraw` with zero push descriptors.
    /// Returns `Some(next_step_index)` when merged, else `None`.
    unsafe fn try_draw_simple_slices_bindless(
        &mut self,
        steps: &[Step],
        step_index: usize,
    ) -> Result<Option<usize>> {
        if self.bindless_set == vk::DescriptorSet::null() {
            return Ok(None);
        }
        let Step::Draws(first_batch) = &steps[step_index] else {
            return Ok(None);
        };
        if first_batch.layers.is_some() || first_batch.image.ycbcr.is_some() {
            return Ok(None);
        }
        let run_first = first_batch.first.max(self.from);
        let mut run_end = first_batch.first + first_batch.count;
        if run_end <= run_first || self.draw_slot(run_first) == BINDLESS_NONE {
            return Ok(None);
        }
        let scene = self.scene;
        let batch_is_simple = |first: u32, end: u32| -> Option<bool> {
            let mut all_opaque = true;
            for i in first..end {
                let d = &scene.draws[i as usize];
                if !d.is_simple_slice() {
                    return None;
                }
                all_opaque &= d.is_opaque_client() && is_full_opacity(d.opacity());
            }
            Some(all_opaque)
        };
        let Some(run_opaque) = batch_is_simple(run_first, run_end) else {
            return Ok(None);
        };
        let mut next_step = step_index + 1;
        let mut merged_steps = 1usize;
        while let Some(Step::Draws(nb)) = steps.get(next_step) {
            if nb.count == 0 {
                next_step += 1;
                continue;
            }
            if nb.layers.is_some()
                || nb.image.ycbcr.is_some()
                || nb.first != run_end
                || self.draw_slot(nb.first) == BINDLESS_NONE
            {
                break;
            }
            let nb_end = nb.first + nb.count;
            if batch_is_simple(nb.first, nb_end) != Some(run_opaque) {
                break;
            }
            run_end = nb_end;
            merged_steps += 1;
            next_step += 1;
        }
        if merged_steps < 2 {
            return Ok(None);
        }
        let total_count = run_end - run_first;
        let slot_base = scene.tex_quads.len() as u32;
        // SAFETY: recording inside an active render pass; handles are retained.
        unsafe {
            self.ensure_bindless_set();
            self.use_program(if run_opaque {
                Program::SliceSimpleBatchBindlessOpaque
            } else {
                Program::SliceSimpleBatchBindless
            })?;
            self.push(&slot_base);
            self.gpu
                .device
                .cmd_draw(self.command, 4, total_count, 0, run_first);
            #[cfg(test)]
            {
                self.draw_calls += 1;
            }
            self.instances += total_count;
            self.stamps.stamp(Some(draw_timing_kind(
                &scene.draws[run_first as usize],
                first_batch.nearest,
            )));
        }
        Ok(Some(next_step))
    }

    unsafe fn draw_direct_runs(
        &mut self,
        first: u32,
        count: u32,
        classify: impl Fn(&Self, u32) -> Option<Program>,
        mut before_draw: impl FnMut(&mut Self, Program),
    ) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let end = first + count;
        // SAFETY: recording inside an active render pass.
        unsafe {
            let mut cur = first;
            let mut next_prog = classify(self, cur);
            while cur < end {
                let Some(prog) = next_prog else {
                    cur += 1;
                    next_prog = (cur < end).then(|| classify(self, cur)).flatten();
                    continue;
                };
                let mut run_end = cur + 1;
                next_prog = None;
                while run_end < end {
                    let p = classify(self, run_end);
                    if p == Some(prog) {
                        run_end += 1;
                    } else {
                        next_prog = p;
                        break;
                    }
                }
                before_draw(self, prog);
                self.use_program(prog)?;
                self.ensure_direct_ndc();
                let run_count = run_end - cur;
                self.gpu.device.cmd_draw(self.command, 4, run_count, 0, cur);
                #[cfg(test)]
                {
                    self.draw_calls += 1;
                }
                self.instances += run_count;
                cur = run_end;
            }
            self.stamps.stamp(Some(gpu_timing::DRAWS));
        }
        Ok(())
    }

    unsafe fn draw_shapes_step(&mut self, first: u32, count: u32) -> Result<()> {
        let cull = self.cull_area;
        // SAFETY: upheld by caller.
        unsafe {
            self.draw_direct_runs(
                first,
                count,
                |this, idx| {
                    let s = &this.scene.shapes[idx as usize];
                    if this.shape_skipped(idx)
                        || s.quad == [0.0; 4]
                        || cull.is_some_and(|r| !this.quad_overlaps_padded(s.quad, r))
                    {
                        None
                    } else {
                        Some(this.shape_program(s))
                    }
                },
                |_, _| {},
            )
        }
    }

    unsafe fn draw_tex_quads_step(
        &mut self,
        image: &Image,
        nearest: bool,
        first: u32,
        count: u32,
    ) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let cull = self.cull_area;
        // SAFETY: upheld by caller.
        unsafe {
            self.draw_direct_runs(
                first,
                count,
                |this, idx| {
                    let tq = &this.scene.tex_quads[idx as usize];
                    if tq.quad == [0.0; 4]
                        || cull.is_some_and(|r| !this.quad_overlaps_padded(tq.quad, r))
                    {
                        None
                    } else {
                        Some(this.tex_program(tq))
                    }
                },
                |this, prog| {
                    // Blurred text shadows use bilinear tap-pairing, so always
                    // sample the glyph atlas with linear filtering there.
                    let run_nearest = nearest
                        && !matches!(prog, Program::DirectTexBlur | Program::DirectTexBlurClipped);
                    this.ensure_images(image, run_nearest, None, None);
                },
            )
        }
    }

    /// Draws a contiguous range of `TexQuad`s referencing arbitrary registered
    /// textures via the per-frame Vulkan 1.2 bindless sampled-image table with
    /// zero `vkCmdPushDescriptorSetKHR` calls.
    unsafe fn draw_tex_quads_bindless(&mut self, first: u32, count: u32) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let cull = self.cull_area;
        // SAFETY: upheld by caller.
        unsafe {
            self.draw_direct_runs(
                first,
                count,
                |this, idx| {
                    let tq = &this.scene.tex_quads[idx as usize];
                    if tq.quad == [0.0; 4]
                        || cull.is_some_and(|r| !this.quad_overlaps_padded(tq.quad, r))
                    {
                        None
                    } else {
                        Some(this.tex_program_bindless(tq))
                    }
                },
                |this, _| {
                    this.ensure_bindless_set();
                },
            )
        }
    }

    /// Draws an already-prepared `MaterialStep` (frozen, cached, or freshly
    /// resolved) inside the currently active render pass scoped to `pass_area`.
    unsafe fn draw_material_step(
        &mut self,
        material: &MaterialStep,
        pass_area: vk::Rect2D,
    ) -> Result<()> {
        if let Some((image, _)) = &material.frozen {
            let vis_areas = self.visible_areas(&material.visible, pass_area);
            // SAFETY: upheld by caller.
            unsafe {
                self.draw_standalone_glass(
                    material.record,
                    image,
                    vis_areas.as_slice(),
                    pass_area,
                    self.from == 0,
                )?;
            }
            return Ok(());
        }
        if self.scene.glasses[material.record as usize].is_anchor() {
            return Ok(());
        }
        let vis_areas = self.visible_areas(&material.visible, pass_area);
        if vis_areas.is_empty() {
            return Ok(());
        }
        let Some(frost) = &material.frost else {
            unreachable!("material frost resolved before drawing");
        };
        // SAFETY: upheld by caller.
        unsafe {
            if let Some(window) = &material.window {
                self.draw_window_material(
                    material,
                    window,
                    frost,
                    vis_areas.as_slice(),
                    pass_area,
                )?;
            } else {
                self.draw_standalone_glass(
                    material.record,
                    &frost.tile,
                    vis_areas.as_slice(),
                    pass_area,
                    self.from == 0,
                )?;
            }
        }
        Ok(())
    }

    /// Dispatches fresh compute frosts that sample directly from an opaque
    /// client window or underlay image (`m.direct_source.is_some()`) before
    /// the render pass starts, avoiding a target draw + barrier + reload.
    unsafe fn record_direct_source_frosts(
        &mut self,
        steps: &[Step],
        frost_done: &mut [bool],
        direct_materials: &mut Vec<usize>,
        barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
    ) -> Result<()> {
        direct_materials.clear();
        for (idx, step) in steps.iter().enumerate().skip(self.from_step) {
            if let Step::Material(m) = step
                && m.fresh
                && m.frozen.is_none()
                && m.direct_source.is_some()
                && !frost_done[idx]
            {
                direct_materials.push(idx);
                frost_done[idx] = true;
            }
        }
        if direct_materials.is_empty() {
            return Ok(());
        }
        // SAFETY: recording outside rendering; all source images were acquired
        // for COMPUTE_SHADER reads before `record_into`.
        unsafe {
            material::record_direct_source_batch(
                self.gpu,
                self.command,
                steps,
                direct_materials,
                barriers,
            )?;
            self.stamps.stamp(Some(gpu_timing::FROST));
        }
        Ok(())
    }

    /// Dispatches one or more topological waves of chained compute frosts
    /// (`frost_chain.comp`) whose parent materials are already finished
    /// (cached or marked in `frost_done`), outside any active render pass.
    unsafe fn record_ready_chained_frosts(
        &mut self,
        steps: &[Step],
        frost_done: &mut [bool],
        chained_materials: &mut Vec<usize>,
        barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
    ) -> Result<()> {
        loop {
            chained_materials.clear();
            for (idx, step) in steps.iter().enumerate().skip(self.from_step) {
                if let Step::Material(m) = step
                    && m.fresh
                    && m.frozen.is_none()
                    && !frost_done[idx]
                    && let Some(chain) = m.chain_from
                    && let Step::Material(parent) = &steps[chain.parent_step]
                    && (!parent.fresh || frost_done[chain.parent_step])
                {
                    chained_materials.push(idx);
                }
            }
            if chained_materials.is_empty() {
                break;
            }
            // SAFETY: upheld by caller.
            unsafe {
                material::record_chained_batch(
                    self.gpu,
                    self.command,
                    steps,
                    self.scene.glasses,
                    self.scene.flat_overlays,
                    chained_materials.as_slice(),
                    barriers,
                )?;
            }
            for &idx in chained_materials.iter() {
                frost_done[idx] = true;
            }
            // SAFETY: upheld by caller.
            unsafe {
                self.stamps.stamp(Some(gpu_timing::FROST));
            }
            self.bound_pipeline = vk::Pipeline::null();
            self.bound_layout = vk::PipelineLayout::null();
            self.invalidate_descriptors();
        }
        Ok(())
    }

    /// Replays draws, shapes, textured quads, and prepared materials in `steps`
    /// that overlap `region` (target space corresponding to `cur_area` in memory space).
    unsafe fn replay_overlapping_steps(
        &mut self,
        steps: &[Step],
        cur_area: vk::Rect2D,
        region: [i32; 4],
    ) -> Result<()> {
        for later in steps {
            if !self.step_overlaps(later, region) {
                continue;
            }
            // SAFETY: upheld by caller.
            unsafe {
                match later {
                    Step::Draws(batch) => self.draw_batch(batch, cur_area)?,
                    Step::Shapes { first, count } => self.draw_shapes_step(*first, *count)?,
                    Step::TexQuads {
                        image,
                        nearest,
                        first,
                        count,
                        ..
                    } => {
                        self.draw_tex_quads_step(image, *nearest, *first, *count)?;
                    }
                    Step::Material(m) => self.draw_material_step(m, cur_area)?,
                }
            }
        }
        Ok(())
    }

    unsafe fn run_tiled_resume(
        &mut self,
        material: &MaterialStep,
        frost: &Frost,
        load_area: vk::Rect2D,
        inner_vk: vk::Rect2D,
        later_steps: &[Step],
    ) -> Result<()> {
        let gpu = self.gpu;
        let d = &gpu.device;
        let command = self.command;
        let inner_target = self.target_rect(inner_vk);
        // SAFETY: recording outside any active render pass; handles are retained.
        unsafe {
            self.begin_rendering(inner_vk, vk::AttachmentLoadOp::DONT_CARE, [0.0; 4]);
            if let Some(window) = &material.window {
                let d_win = &self.scene.draws[window.draw as usize];
                let glass = &self.scene.glasses[material.record as usize];
                let layout = gpu.layout_for(&window.image);
                self.ensure_images_in(
                    layout,
                    &window.image,
                    window.nearest,
                    Some(&window.look),
                    Some(&frost.tile),
                    None,
                );
                if let Some(surf) = window.opaque_surface
                    && d_win.opaque_surface_covers(surf, inner_target, self.size)
                {
                    let simple_pass = d_win.slice_simple_pass();
                    self.push(&simple_pass);
                    self.use_program(slice_simple_program(true, simple_pass.opacity))?;
                } else {
                    let flat_pass = d_win.window_glass_flat_pass(glass, self.size);
                    self.push(&flat_pass);
                    self.use_program(Program::WindowGlassFlatOpaque)?;
                }
                d.cmd_draw(command, 4, 1, 0, window.draw);
                self.stamps.stamp(Some(gpu_timing::WINDOW_GLASS));
            } else {
                self.ensure_images(&frost.tile, false, None, None);
                let flat_pass = self.glass_flat_pass(material.record);
                self.push(&flat_pass);
                self.use_program(Program::GlassFlatOpaque)?;
                d.cmd_draw(command, 4, 1, 0, material.record);
                self.stamps.stamp(Some(gpu_timing::GLASS));
            }
            self.replay_overlapping_steps(later_steps, inner_vk, inner_target)?;
            d.cmd_end_rendering(command);
            for border_vk in subtract_rect_strips(load_area, inner_vk) {
                let border_target = self.target_rect(border_vk);
                self.begin_rendering(border_vk, vk::AttachmentLoadOp::LOAD, [0.0; 4]);
                if let Some(window) = &material.window {
                    self.draw_window_material(material, window, frost, &[border_vk], border_vk)?;
                } else {
                    self.draw_standalone_glass(
                        material.record,
                        &frost.tile,
                        &[border_vk],
                        border_vk,
                        true,
                    )?;
                }
                self.replay_overlapping_steps(later_steps, border_vk, border_target)?;
                d.cmd_end_rendering(command);
            }
        }
        Ok(())
    }

    unsafe fn draw_window_material(
        &mut self,
        material: &MaterialStep,
        window: &WindowDraw,
        frost: &Frost,
        vis_areas: &[vk::Rect2D],
        pass_area: vk::Rect2D,
    ) -> Result<()> {
        if vis_areas.is_empty() {
            return Ok(());
        }
        let gpu = self.gpu;
        let d = &gpu.device;
        let command = self.command;
        let scene = self.scene;
        let size = self.size;
        let d_win = &scene.draws[window.draw as usize];
        let glass = &scene.glasses[material.record as usize];
        // The cases the window and its material need; the window's clips
        // cut both.
        let features = d_win.features(scene.clips) | glass.shading_features();
        let opaque_covers =
            if self.from == 0 && window.layers.is_none() && window.image.ycbcr.is_none() {
                d_win.window_glass_opaque_covers(glass, window.opaque_surface, size)
            } else {
                [None, None]
            };
        let covers_vk = |r: vk::Rect2D| {
            let rr = vk_to_target_rect(r, size.1);
            opaque_covers
                .into_iter()
                .flatten()
                .any(|c| super::record::pixels_contain(c, rr))
        };
        let wg_program = |r: vk::Rect2D| {
            if covers_vk(r) {
                Program::WindowGlassOpaque
            } else {
                Program::WindowGlass
            }
        };
        let flat_interior = if window.layers.is_none() && window.image.ycbcr.is_none() {
            d_win.window_glass_flat_interior(glass, scene.clips, size)
        } else {
            None
        };
        let win_bounds = self.vk_rect(d_win.bounds(size));
        let win_push = [material.record, window.draw];
        let layout = match &window.layers {
            Some(layers) => gpu.layered_layout(&window.image, layers)?,
            None => gpu.layout_for(&window.image),
        };
        // SAFETY: recording inside an active render pass; handles are retained.
        unsafe {
            self.ensure_images_in(
                layout,
                &window.image,
                window.nearest,
                Some(&window.look),
                Some(&frost.tile),
                window.layers.as_ref(),
            );
            if window.layers.is_some() || window.image.ycbcr.is_some() {
                self.push(&win_push);
                let (program, features) = if window.layers.is_some() {
                    let layered = d_win.layered_features(scene.draws, scene.clips);
                    (Program::WindowGlassLayered, features | layered)
                } else {
                    (Program::WindowGlass, features)
                };
                self.use_program_in(program, layout, features)?;
                for &mat_area in vis_areas {
                    self.set_scissor(mat_area);
                    d.cmd_draw(command, 4, 1, 0, window.draw);
                }
            } else {
                for &mat_area in vis_areas {
                    let outer = intersect_rect(win_bounds, mat_area);
                    if is_empty_rect(outer) {
                        continue;
                    }
                    if let Some(interior) = flat_interior {
                        let inner = intersect_rect(self.vk_rect(interior), outer);
                        if (inner.extent.width as u64) * (inner.extent.height as u64) >= 64 * 64 {
                            if let Some(surf) = window.opaque_surface
                                && d_win.opaque_surface_covers(surf, self.target_rect(inner), size)
                            {
                                let simple_pass = d_win.slice_simple_pass();
                                self.push(&simple_pass);
                                self.use_program(slice_simple_program(
                                    true,
                                    simple_pass.opacity,
                                ))?;
                            } else {
                                let flat_pass = d_win.window_glass_flat_pass(glass, size);
                                self.push(&flat_pass);
                                self.use_program(if covers_vk(inner) {
                                    Program::WindowGlassFlatOpaque
                                } else {
                                    Program::WindowGlassFlat
                                })?;
                            }
                            self.set_scissor(inner);
                            d.cmd_draw(command, 4, 1, 0, window.draw);
                            let mut pushed_strip = false;
                            for strip in subtract_rect_strips(outer, inner) {
                                if !pushed_strip {
                                    self.push(&win_push);
                                    pushed_strip = true;
                                }
                                self.use_program_with(wg_program(strip), features)?;
                                self.set_scissor(strip);
                                d.cmd_draw(command, 4, 1, 0, window.draw);
                            }
                            continue;
                        }
                    }
                    self.push(&win_push);
                    self.use_program_with(wg_program(outer), features)?;
                    self.set_scissor(outer);
                    d.cmd_draw(command, 4, 1, 0, window.draw);
                }
            }
            self.set_scissor(pass_area);
            self.stamps.stamp(Some(gpu_timing::WINDOW_GLASS));
        }
        Ok(())
    }

    /// Records `steps` into `into`'s `area` from draw `from` up. A material
    /// made again makes its frost from `into` when `frosts`, else from the
    /// backdrop before. When `draw_after_last_frost` is false (the backdrop
    /// pass), stops as soon as every fresh frost is made instead of reopening
    /// a LOAD pass to draw the final material into an image nothing reads again.
    #[allow(clippy::too_many_arguments)]
    unsafe fn record_into(
        &mut self,
        into: &'a Image,
        from: u32,
        from_step: usize,
        cover_strip: Option<(u32, [i32; 4], bool)>,
        frosts: bool,
        preserve_existing: bool,
        area: vk::Rect2D,
        steps: &[Step],
        draw_after_last_frost: bool,
        scratch: &mut RecordScratch,
    ) -> Result<()> {
        if self.pipelines.format != into.format {
            self.pipelines = FormatPipelines::new(self.gpu, into.format);
        }
        self.into = into;
        self.from = from;
        self.from_step = from_step;
        self.frosts = frosts;
        self.bound_layout = vk::PipelineLayout::null();
        self.invalidate_descriptors();
        self.skip_shapes_before = None;
        let full_target = area.offset.x == 0
            && area.offset.y == 0
            && area.extent.width == self.size.0
            && area.extent.height == self.size.1;
        let area_rect = self.target_rect(area);
        self.cull_area = (!frosts && !full_target).then_some(area_rect);

        let gpu = self.gpu;
        let d = &gpu.device;
        let command = self.command;
        if scratch.frost_done.len() < steps.len() {
            scratch.frost_done.resize(steps.len(), false);
        }
        // SAFETY: recording outside rendering; compute direct-source frosts
        // (sampling client/underlay images directly) and then any chained
        // frosts whose parents are already cached or just completed, so none
        // of them split the main render pass.
        if frosts {
            unsafe {
                self.record_direct_source_frosts(
                    steps,
                    &mut scratch.frost_done,
                    &mut scratch.batch_materials,
                    &mut scratch.material_barriers,
                )?;
                self.record_ready_chained_frosts(
                    steps,
                    &mut scratch.frost_done,
                    &mut scratch.chained_materials,
                    &mut scratch.material_barriers,
                )?;
            }
        }
        let last_target_frost = frosts
            .then(|| {
                steps.iter().enumerate().rposition(|(idx, step)| {
                    idx >= from_step
                        && matches!(
                            step,
                            Step::Material(m)
                                if m.fresh
                                    && m.frozen.is_none()
                                    && m.chain_from.is_none()
                                    && m.direct_source.is_none()
                                    && !scratch.frost_done[idx]
                        )
                })
            })
            .flatten();
        if !draw_after_last_frost && last_target_frost.is_none() {
            return Ok(());
        }
        let first_overwrites = !preserve_existing
            && self.first_overwrites(steps, area_rect, last_target_frost.is_some());
        let clear_fold =
            if !preserve_existing && self.from == 0 && self.from_step == 0 && !first_overwrites {
                self.fold_leading_clear(steps, area_rect)
            } else {
                None
            };
        let (load, clear_rgba) = if preserve_existing {
            (vk::AttachmentLoadOp::LOAD, [0.0; 4])
        } else {
            match clear_fold {
                Some((_, rgba)) => (vk::AttachmentLoadOp::CLEAR, rgba),
                None if first_overwrites => (vk::AttachmentLoadOp::DONT_CARE, [0.0; 4]),
                None => (vk::AttachmentLoadOp::CLEAR, [0.0; 4]),
            }
        };
        // SAFETY: recording into a command buffer with live resources retained by Frame::keep.
        unsafe {
            self.begin_rendering(area, load, clear_rgba);
            self.skip_shapes_before = clear_fold.map(|(end, _)| end);
            let mut pass_area = area;
            let mut rendering = true;
            // For a transparent overlay over an inset direct-scanout client,
            // paint only the cover's backing strip (or steps 0..=cover when
            // the cover's top bar draws over a backdrop material) scissored to
            // its strip rect so the primary client body stays alpha=0 underneath.
            if let Some((cover_idx, strip_rect, over_material)) = cover_strip {
                let strip_scissor = intersect_rect(self.vk_rect(strip_rect), pass_area);
                if !is_empty_rect(strip_scissor) {
                    if over_material {
                        if let Some(cover_step) = steps.iter().position(|step| {
                            matches!(
                                step,
                                Step::Material(m)
                                    if m.window.as_ref().is_some_and(|w| w.draw == cover_idx)
                            )
                        }) {
                            self.set_scissor(strip_scissor);
                            for step in &steps[..=cover_step] {
                                match step {
                                    Step::Draws(batch) => {
                                        self.draw_batch_range(
                                            batch,
                                            batch.first,
                                            batch.count,
                                            strip_scissor,
                                        )?;
                                    }
                                    Step::Shapes { first, count } => {
                                        self.draw_shapes_step(*first, *count)?;
                                    }
                                    Step::TexQuads {
                                        image,
                                        nearest,
                                        first,
                                        count,
                                        ..
                                    } => {
                                        self.draw_tex_quads_step(image, *nearest, *first, *count)?;
                                    }
                                    Step::Material(material) => {
                                        self.draw_material_step(material, strip_scissor)?;
                                    }
                                }
                            }
                            self.set_scissor(pass_area);
                        }
                    } else if let Some(batch) = steps.iter().find_map(|step| match step {
                        Step::Draws(batch)
                            if batch.first <= cover_idx
                                && cover_idx < batch.first + batch.count =>
                        {
                            Some(batch)
                        }
                        _ => None,
                    }) {
                        self.set_scissor(strip_scissor);
                        self.draw_batch_range(batch, cover_idx, 1, strip_scissor)?;
                        self.set_scissor(pass_area);
                    }
                }
            }
            // A transparent overlay draws from draw `from` / step `from_step`
            // up: whatever lies below, materials included, shows on another
            // plane. Materials count from the cover's batch (or window draw) on.
            let mut reached = self.from == 0;
            let mut skip_until = self.from_step;
            for (step_index, step) in steps.iter().enumerate() {
                match step {
                    Step::Draws(batch) => reached |= batch.first + batch.count >= self.from,
                    Step::Material(m) => {
                        if m.window.as_ref().is_some_and(|w| w.draw + 1 >= self.from) {
                            reached = true;
                        }
                    }
                    _ => {}
                }
                if step_index < skip_until {
                    continue;
                }
                match step {
                    Step::Draws(batch) if batch.first + batch.count <= self.from => continue,
                    Step::Material(m) if m.window.as_ref().is_some_and(|w| w.draw < self.from) => {
                        continue;
                    }
                    Step::Material(_) | Step::Shapes { .. } | Step::TexQuads { .. }
                        if !reached =>
                    {
                        continue;
                    }
                    _ => {}
                }
                if !rendering
                    && !matches!(
                        step,
                        Step::Material(m)
                            if m.frozen.is_none()
                                && m.fresh
                                && self.frosts
                                && !scratch.frost_done[step_index]
                    )
                {
                    continue;
                }
                if let Some(cull) = self.cull_area
                    && !self.step_overlaps(step, cull)
                {
                    continue;
                }
                match step {
                    Step::Draws(batch) => {
                        if let Some(next_step) =
                            self.try_draw_simple_slices_bindless(steps, step_index)?
                        {
                            skip_until = next_step;
                        } else {
                            self.draw_batch(batch, pass_area)?;
                        }
                    }
                    Step::Shapes { first, count } => self.draw_shapes_step(*first, *count)?,
                    Step::TexQuads {
                        image,
                        nearest,
                        first,
                        count,
                        ..
                    } => {
                        if *count > 0
                            && self.bindless_set != vk::DescriptorSet::null()
                            && self.tex_slot(*first) != BINDLESS_NONE
                        {
                            let run_first = *first;
                            let mut run_end = *first + *count;
                            let mut next_step = step_index + 1;
                            let mut merged_steps = 1usize;
                            while let Some(Step::TexQuads {
                                first: nf,
                                count: nc,
                                ..
                            }) = steps.get(next_step)
                            {
                                if *nc == 0 {
                                    next_step += 1;
                                    continue;
                                }
                                if *nf == run_end && self.tex_slot(*nf) != BINDLESS_NONE {
                                    run_end += *nc;
                                    next_step += 1;
                                    merged_steps += 1;
                                } else {
                                    break;
                                }
                            }
                            if merged_steps >= 2 {
                                skip_until = next_step;
                                self.draw_tex_quads_bindless(run_first, run_end - run_first)?;
                            } else {
                                self.draw_tex_quads_step(image, *nearest, *first, *count)?;
                            }
                        } else {
                            self.draw_tex_quads_step(image, *nearest, *first, *count)?;
                        }
                    }
                    Step::Material(material) if material.frozen.is_some() => {
                        self.draw_material_step(material, pass_area)?;
                    }
                    Step::Material(material) => {
                        let Some(frost) = &material.frost else {
                            unreachable!("checked above");
                        };
                        if material.fresh && self.frosts && !scratch.frost_done[step_index] {
                            if rendering {
                                d.cmd_end_rendering(command);
                                rendering = false;
                            }
                            scratch.batch_materials.clear();
                            scratch.batch_materials.push(step_index);
                            scratch.frost_done[step_index] = true;
                            // Batch any later independent non-chained fresh frosts
                            // whose read region is untouched by intervening draws
                            // or materials, sharing one target transition and
                            // merged barriers.
                            if last_target_frost != Some(step_index) {
                                for (later_index, later) in
                                    steps.iter().enumerate().skip(step_index + 1)
                                {
                                    if let Step::Material(other) = later
                                        && other.fresh
                                        && other.frozen.is_none()
                                        && other.chain_from.is_none()
                                        && other.direct_source.is_none()
                                        && !scratch.frost_done[later_index]
                                    {
                                        let other_corners = other.window.as_ref().and_then(|w| {
                                            self.scene.draws[w.draw as usize]
                                                .rounded_corner_boxes(self.size)
                                        });
                                        let conflict =
                                            steps[step_index..later_index].iter().any(|prev| {
                                                self.step_writes_into_material_region(
                                                    prev,
                                                    other,
                                                    other_corners,
                                                )
                                            });
                                        if !conflict {
                                            scratch.batch_materials.push(later_index);
                                            scratch.frost_done[later_index] = true;
                                        }
                                    }
                                    if last_target_frost == Some(later_index) {
                                        break;
                                    }
                                }
                            }
                            let has_later_target_frost = steps
                                .iter()
                                .enumerate()
                                .skip(step_index + 1)
                                .any(|(idx, s)| {
                                    matches!(
                                        s,
                                        Step::Material(m)
                                            if m.fresh
                                                && m.frozen.is_none()
                                                && m.chain_from.is_none()
                                                && m.direct_source.is_none()
                                                && !scratch.frost_done[idx]
                                    )
                                });
                            let restore_target_attachment =
                                draw_after_last_frost || has_later_target_frost;
                            material::record_batch(
                                gpu,
                                command,
                                self.into,
                                steps,
                                &scratch.batch_materials,
                                restore_target_attachment,
                                &mut scratch.material_barriers,
                            )?;
                            self.stamps.stamp(Some(gpu_timing::FROST));
                            // Immediately compute any downstream chained frosts
                            // derived from the newly produced parent frost(s),
                            // avoiding a target round-trip and render-pass split.
                            self.record_ready_chained_frosts(
                                steps,
                                &mut scratch.frost_done,
                                &mut scratch.chained_materials,
                                &mut scratch.material_barriers,
                            )?;
                            let next_frost = steps
                                .iter()
                                .enumerate()
                                .skip(step_index + 1)
                                .find_map(|(idx, s)| {
                                    matches!(
                                        s,
                                        Step::Material(m)
                                            if m.fresh
                                                && m.frozen.is_none()
                                                && !scratch.frost_done[idx]
                                    )
                                    .then_some(idx)
                                });
                            // The frost passes bound compute/downsample/blur pipelines,
                            // pushed binding 0, and pushed compute/blur constants.
                            self.bound_pipeline = vk::Pipeline::null();
                            self.bound_layout = vk::PipelineLayout::null();
                            self.invalidate_descriptors();
                            if !draw_after_last_frost && next_frost.is_none() {
                                break;
                            }
                            // Scope the resumed pass to the union of steps drawn
                            // before the next frost break, avoiding tile
                            // loads/stores on untouched areas.
                            let load_area =
                                self.segment_area(steps, step_index, &scratch.frost_done, area);
                            if !is_empty_rect(load_area) {
                                let load_rect = self.target_rect(load_area);
                                let seg_end = next_frost.unwrap_or(steps.len());
                                let flat_interior = if self.from == 0 && material.visible.is_empty() {
                                    if let Some(window) = &material.window {
                                        if window.layers.is_none() && window.image.ycbcr.is_none() {
                                            let d_win = &self.scene.draws[window.draw as usize];
                                            let glass =
                                                &self.scene.glasses[material.record as usize];
                                            let covers = d_win.window_glass_opaque_covers(
                                                glass,
                                                window.opaque_surface,
                                                self.size,
                                            );
                                            d_win
                                                .window_glass_flat_interior(
                                                    glass,
                                                    self.scene.clips,
                                                    self.size,
                                                )
                                                .and_then(|fi| {
                                                    covers
                                                        .into_iter()
                                                        .flatten()
                                                        .map(|c| {
                                                            super::record::pixels_intersect(fi, c)
                                                        })
                                                        .filter(|&r| {
                                                            !super::record::pixels_empty(r)
                                                        })
                                                        .max_by_key(|r| {
                                                            i64::from(r[2] - r[0])
                                                                * i64::from(r[3] - r[1])
                                                        })
                                                })
                                        } else {
                                            None
                                        }
                                    } else {
                                        self.opaque_flat_interior(material.record)
                                    }
                                } else {
                                    None
                                };
                                let opaque_cover = flat_interior.is_some_and(|i| {
                                    super::record::pixels_contain(i, load_rect)
                                }) || (self.from == 0
                                    && material.visible.is_empty()
                                    && self.into.format != vk::Format::R16G16B16A16_SFLOAT
                                    && material.window.as_ref().is_some_and(|w| {
                                        w.layers.is_none()
                                            && w.image.ycbcr.is_none()
                                            && self.scene.draws[w.draw as usize]
                                                .window_glass_opaque_covers(
                                                    &self.scene.glasses[material.record as usize],
                                                    w.opaque_surface,
                                                    self.size,
                                                )
                                                .into_iter()
                                                .flatten()
                                                .any(|c| super::record::pixels_contain(c, load_rect))
                                    }));
                                let later_steps = &steps[step_index + 1..seg_end];
                                let tiled_inner = if !opaque_cover {
                                    self.tiled_resume_inner(flat_interior, load_area, later_steps)
                                } else {
                                    None
                                };
                                if let Some(inner_vk) = tiled_inner {
                                    self.run_tiled_resume(
                                        material,
                                        frost,
                                        load_area,
                                        inner_vk,
                                        later_steps,
                                    )?;
                                    skip_until = seg_end;
                                    rendering = false;
                                    continue;
                                }
                                if !opaque_cover
                                    && let Some([band_a, band_b]) = self.disjoint_resume_bands(
                                        steps,
                                        step_index,
                                        seg_end,
                                        load_area,
                                    )
                                {
                                    for band_vk in [band_a, band_b] {
                                        let band_target = self.target_rect(band_vk);
                                        self.begin_rendering(
                                            band_vk,
                                            vk::AttachmentLoadOp::LOAD,
                                            [0.0; 4],
                                        );
                                        self.replay_overlapping_steps(
                                            &steps[step_index..seg_end],
                                            band_vk,
                                            band_target,
                                        )?;
                                        d.cmd_end_rendering(command);
                                    }
                                    skip_until = seg_end;
                                    rendering = false;
                                    continue;
                                }
                                let load_op = if opaque_cover {
                                    vk::AttachmentLoadOp::DONT_CARE
                                } else {
                                    vk::AttachmentLoadOp::LOAD
                                };
                                self.begin_rendering(load_area, load_op, [0.0; 4]);
                                pass_area = load_area;
                                rendering = true;
                            }
                        }
                        if !rendering {
                            continue;
                        }
                        self.draw_material_step(material, pass_area)?;
                    }
                }
            }
            if rendering {
                d.cmd_end_rendering(command);
            }
            if self.log_progs.is_some() {
                self.flush_pass_log();
            }
        }
        Ok(())
    }
}

/// Maximum idle fallback transfer slots kept pooled on `GpuInner`.
const MAX_TRANSFER_SLOTS: usize = 4;

/// Reusable Vulkan command/sync objects for fallback image transfers.
struct TransferSlot {
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    wait: vk::Semaphore,
}

/// One ownership and layout change of images the engine's Vulkan renderer
/// samples while it composes a frame the composer could not stage. Lending
/// waits for `wait` (GLES writes) and moves each image from where the
/// composer keeps it (FOREIGN and GENERAL for shared images) into
/// SHADER_READ_ONLY_OPTIMAL on this queue; returning moves it back. Every
/// later submission on the queue, the engine's included, is in the barrier's
/// second scope. Keeps the images until its fence signals.
pub(super) struct Transfer {
    gpu: Arc<GpuInner>,
    slot: Option<TransferSlot>,
    submitted: bool,
    images: Vec<Arc<Image>>,
}

impl Gpu {
    pub(super) fn transfer(
        &self,
        images: Vec<Arc<Image>>,
        lend: bool,
        wait: Option<OwnedFd>,
    ) -> Result<Transfer> {
        let gpu = Arc::clone(&self.0);
        let d = &gpu.device;
        let reused = lock(&gpu.transfer_pool).pop();
        let (slot, was_reused) = match reused {
            Some(slot) => (slot, true),
            None => {
                let mut created = TransferSlot {
                    pool: vk::CommandPool::null(),
                    command: vk::CommandBuffer::null(),
                    fence: vk::Fence::null(),
                    wait: vk::Semaphore::null(),
                };
                // SAFETY: allocations on the live device; cleaned up on failure.
                let init = unsafe {
                    (|| -> Result<()> {
                        created.pool = d
                            .create_command_pool(
                                &vk::CommandPoolCreateInfo::default()
                                    .flags(vk::CommandPoolCreateFlags::TRANSIENT)
                                    .queue_family_index(gpu.family),
                                None,
                            )
                            .map_err(|e| vk_error("transfer command pool", e))?;
                        created.fence = d
                            .create_fence(&vk::FenceCreateInfo::default(), None)
                            .map_err(|e| vk_error("transfer fence", e))?;
                        created.wait = d
                            .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                            .map_err(|e| vk_error("transfer semaphore", e))?;
                        created.command = d
                            .allocate_command_buffers(
                                &vk::CommandBufferAllocateInfo::default()
                                    .command_pool(created.pool)
                                    .level(vk::CommandBufferLevel::PRIMARY)
                                    .command_buffer_count(1),
                            )
                            .map_err(|e| vk_error("transfer command buffer", e))?[0];
                        Ok(())
                    })()
                };
                if let Err(err) = init {
                    // SAFETY: nothing uses these handles yet; Vulkan ignores null handles.
                    unsafe {
                        d.destroy_semaphore(created.wait, None);
                        d.destroy_fence(created.fence, None);
                        d.destroy_command_pool(created.pool, None);
                    }
                    return Err(err);
                }
                (created, false)
            }
        };
        let command = slot.command;
        let fence = slot.fence;
        let wait_sem = slot.wait;
        let pool = slot.pool;
        let mut transfer = Transfer {
            gpu: Arc::clone(&gpu),
            slot: Some(slot),
            submitted: false,
            images,
        };
        if was_reused {
            // SAFETY: pooled slots are idle; resetting prepares them for reuse.
            unsafe {
                d.reset_fences(&[fence])
                    .map_err(|e| vk_error("reset transfer fence", e))?;
                d.reset_command_pool(pool, vk::CommandPoolResetFlags::empty())
                    .map_err(|e| vk_error("reset transfer command pool", e))?;
            }
        }
        let foreign = vk::QUEUE_FAMILY_FOREIGN_EXT;
        let barriers: Vec<_> = transfer
            .images
            .iter()
            .map(|image| {
                let (from, to) = if image.external {
                    if lend {
                        (foreign, gpu.family)
                    } else {
                        (gpu.family, foreign)
                    }
                } else {
                    (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
                };
                let (old_layout, new_layout) = if lend {
                    (
                        image.sampled_layout,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    )
                } else {
                    (
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        image.sampled_layout,
                    )
                };
                let barrier = image_barrier(image.image, old_layout, new_layout)
                    .src_queue_family_index(from)
                    .dst_queue_family_index(to)
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS);
                if lend {
                    barrier
                        .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                } else {
                    barrier
                }
            })
            .collect();
        // Lending also makes every earlier write on the queue (the engine's
        // slice renders) visible to sampling.
        let written = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)];
        let memory: &[vk::MemoryBarrier2] = if lend { &written } else { &[] };
        // SAFETY: recording into the command buffer owned by this transfer.
        unsafe {
            d.begin_command_buffer(
                command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vk_error("begin transfer", e))?;
            d.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default()
                    .memory_barriers(memory)
                    .image_memory_barriers(&barriers),
            );
            d.end_command_buffer(command)
                .map_err(|e| vk_error("end transfer", e))?;
        }
        let mut wait_storage = [vk::SemaphoreSubmitInfo::default(); 1];
        let waits: &[vk::SemaphoreSubmitInfo] = if let Some(fd) = wait {
            // SAFETY: `wait_sem` is idle; temporary import restores permanent
            // payload once the submitted wait completes.
            wait_storage[0] =
                unsafe { gpu.import_wait_semaphore(wait_sem, fd, "import transfer wait")? };
            &wait_storage
        } else {
            &[]
        };
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(waits)
            .command_buffer_infos(&commands);
        // SAFETY: recorded above; the queue is used behind the shared lock.
        unsafe {
            let _queue = shell_queue::lock();
            d.queue_submit2(gpu.queue, &[submit], fence)
        }
        .map_err(|e| vk_error("submit transfer", e))?;
        transfer.submitted = true;
        Ok(transfer)
    }
}

impl Transfer {
    /// Its submission completed.
    pub(super) fn done(&self) -> bool {
        let Some(slot) = &self.slot else {
            return true;
        };
        // SAFETY: a submitted fence of the live device.
        unsafe { self.gpu.device.get_fence_status(slot.fence) }.unwrap_or(true)
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        let d = &self.gpu.device;
        // SAFETY: a submitted fence of the live device. A device that hangs
        // gets two seconds.
        let idle = !self.submitted
            || unsafe { d.wait_for_fences(&[slot.fence], true, 2_000_000_000) }.is_ok();
        if !idle {
            // Still in use by a hung queue: keep everything it references.
            tracing::error!("Stagecraft transfer did not complete; leaking its images");
            std::mem::forget(std::mem::take(&mut self.images));
            return;
        }
        self.images.clear();
        if self.submitted && !device_lost() {
            let mut pool = lock(&self.gpu.transfer_pool);
            if pool.len() < MAX_TRANSFER_SLOTS {
                pool.push(slot);
                return;
            }
        }
        // SAFETY: nothing pending uses these objects any more.
        unsafe {
            d.destroy_semaphore(slot.wait, None);
            d.destroy_fence(slot.fence, None);
            d.destroy_command_pool(slot.pool, None);
        }
    }
}

/// Memory-space edges `[x0, y0, x1, y1]` of a Vulkan rect.
fn rect_edges(r: vk::Rect2D) -> [i32; 4] {
    [
        r.offset.x,
        r.offset.y,
        r.offset.x.saturating_add(r.extent.width as i32),
        r.offset.y.saturating_add(r.extent.height as i32),
    ]
}

/// Constructs a Vulkan rect from memory-space edges `[x0, y0, x1, y1]`.
fn rect_from_edges([x0, y0, x1, y1]: [i32; 4]) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D { x: x0, y: y0 },
        extent: vk::Extent2D {
            width: (x1 - x0).max(0) as u32,
            height: (y1 - y0).max(0) as u32,
        },
    }
}

fn is_empty_rect(r: vk::Rect2D) -> bool {
    r.extent.width == 0 || r.extent.height == 0
}

/// Intersects two Vulkan rects in memory coordinates.
fn intersect_rect(a: vk::Rect2D, b: vk::Rect2D) -> vk::Rect2D {
    let [ax0, ay0, ax1, ay1] = rect_edges(a);
    let [bx0, by0, bx1, by1] = rect_edges(b);
    rect_from_edges([ax0.max(bx0), ay0.max(by0), ax1.min(bx1), ay1.min(by1)])
}

/// Splits `outer \ inner` into up to 4 disjoint non-empty strips (top, bottom,
/// left, right) in memory coordinates.
fn subtract_rect_strips(
    outer: vk::Rect2D,
    inner: vk::Rect2D,
) -> impl Iterator<Item = vk::Rect2D> {
    let [ox0, oy0, ox1, oy1] = rect_edges(outer);
    let [ix0, iy0, ix1, iy1] = rect_edges(inner);
    [
        rect_from_edges([ox0, oy0, ox1, iy0]),
        rect_from_edges([ox0, iy1, ox1, oy1]),
        rect_from_edges([ox0, iy0, ix0, iy1]),
        rect_from_edges([ix1, iy0, ox1, iy1]),
    ]
    .into_iter()
    .filter(|&r| !is_empty_rect(r))
}

/// Subtracts 1..=3 disjoint `holes` from `outer` in memory coordinates and
/// appends the surviving hollow border strips to `out`.
fn subtract_multi_rect_strips(
    outer: vk::Rect2D,
    holes: &[vk::Rect2D],
    out: &mut InlineRects<16>,
) {
    if holes.len() == 1 {
        out.extend(subtract_rect_strips(outer, holes[0]));
        return;
    }
    let mut current = InlineRects::<16>::new();
    let mut next = InlineRects::<16>::new();
    current.push(outer);
    for &hole in holes {
        next.clear();
        for &piece in current.as_slice() {
            let cut = intersect_rect(piece, hole);
            if is_empty_rect(cut) {
                next.push(piece);
            } else {
                next.extend(subtract_rect_strips(piece, cut));
            }
        }
        std::mem::swap(&mut current, &mut next);
        if current.is_empty() {
            break;
        }
    }
    out.extend(current.as_slice().iter().copied());
}

/// Target-space `[left, top, right, bottom]` (bottom-up y, as `FrostPlan::region`)
/// to clamped memory-space `vk::Rect2D` (top-down y).
fn target_to_vk_rect(area: [i32; 4], (width, height): (u32, u32)) -> vk::Rect2D {
    let [left, top, right, bottom] = [
        area[0].clamp(0, width as i32),
        area[1].clamp(0, height as i32),
        area[2].clamp(0, width as i32),
        area[3].clamp(0, height as i32),
    ];
    vk::Rect2D {
        offset: vk::Offset2D {
            x: left,
            y: height as i32 - bottom,
        },
        extent: vk::Extent2D {
            width: (right - left).max(0) as u32,
            height: (bottom - top).max(0) as u32,
        },
    }
}

/// Inverse of `target_to_vk_rect`: memory-space `vk::Rect2D` (top-down y) back
/// to target-space `[left, top, right, bottom]` (bottom-up y).
fn vk_to_target_rect(r: vk::Rect2D, height: u32) -> [i32; 4] {
    [
        r.offset.x,
        height as i32 - (r.offset.y + r.extent.height as i32),
        r.offset.x + r.extent.width as i32,
        height as i32 - r.offset.y,
    ]
}

/// Pads a target-space pixel rect by 1 pixel on every side.
fn pad_bounds([l, t, r, b]: [i32; 4]) -> [i32; 4] {
    [
        l.saturating_sub(1),
        t.saturating_sub(1),
        r.saturating_add(1),
        b.saturating_add(1),
    ]
}

#[cfg(test)]
mod ycbcr_tests {
    use super::*;

    #[test]
    fn a_named_matrix_beats_the_size_guess() {
        let format = vk::Format::G8_B8R8_2PLANE_420_UNORM;
        let features = vk::FormatFeatureFlags::empty();
        let guess = ycbcr_key(format, features, (640, 480), None, false);
        assert_eq!(guess.model, vk::SamplerYcbcrModelConversion::YCBCR_601);
        assert_eq!(guess.range, vk::SamplerYcbcrRange::ITU_NARROW);
        let hd = ycbcr_key(format, features, (1920, 1080), None, false);
        assert_eq!(hd.model, vk::SamplerYcbcrModelConversion::YCBCR_709);
        let named = ycbcr_key(format, features, (640, 480), Some((6, 1)), true);
        assert_eq!(named.model, vk::SamplerYcbcrModelConversion::YCBCR_2020);
        assert_eq!(named.range, vk::SamplerYcbcrRange::ITU_FULL);
        assert!(named.swapped);
        let bt601 = ycbcr_key(format, features, (1920, 1080), Some((4, 2)), false);
        assert_eq!(bt601.model, vk::SamplerYcbcrModelConversion::YCBCR_601);
        assert_eq!(bt601.range, vk::SamplerYcbcrRange::ITU_NARROW);
    }

    #[test]
    fn intersect_rect_clamps_and_detects_disjoint() {
        let full = vk::Rect2D {
            offset: vk::Offset2D { x: 100, y: 200 },
            extent: vk::Extent2D {
                width: 500,
                height: 600,
            },
        };
        let sub = vk::Rect2D {
            offset: vk::Offset2D { x: 50, y: 300 },
            extent: vk::Extent2D {
                width: 200,
                height: 700,
            },
        };
        assert_eq!(rect_edges(intersect_rect(full, sub)), [100, 300, 250, 800]);
        let disjoint = vk::Rect2D {
            offset: vk::Offset2D { x: 700, y: 200 },
            extent: vk::Extent2D {
                width: 100,
                height: 100,
            },
        };
        let empty = intersect_rect(full, disjoint);
        assert_eq!(empty.extent.width, 0);
    }

    #[test]
    fn ycbcr_format_and_chroma_swap_cover_planar_and_semiplanar_fourccs() {
        assert_eq!(
            ycbcr_format(Fourcc::Nv12),
            Some(vk::Format::G8_B8R8_2PLANE_420_UNORM)
        );
        assert!(!ycbcr_chroma_swapped(Fourcc::Nv12));

        assert_eq!(
            ycbcr_format(Fourcc::Nv21),
            Some(vk::Format::G8_B8R8_2PLANE_420_UNORM)
        );
        assert!(ycbcr_chroma_swapped(Fourcc::Nv21));

        assert_eq!(
            ycbcr_format(Fourcc::Nv16),
            Some(vk::Format::G8_B8R8_2PLANE_422_UNORM)
        );
        assert!(!ycbcr_chroma_swapped(Fourcc::Nv16));

        assert_eq!(
            ycbcr_format(Fourcc::P010),
            Some(vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16)
        );
        assert!(!ycbcr_chroma_swapped(Fourcc::P010));

        assert_eq!(
            ycbcr_format(Fourcc::Yuv420),
            Some(vk::Format::G8_B8_R8_3PLANE_420_UNORM)
        );
        assert!(!ycbcr_chroma_swapped(Fourcc::Yuv420));

        assert_eq!(
            ycbcr_format(Fourcc::Yvu420),
            Some(vk::Format::G8_B8_R8_3PLANE_420_UNORM)
        );
        assert!(ycbcr_chroma_swapped(Fourcc::Yvu420));

        assert_eq!(ycbcr_format(Fourcc::Argb8888), None);
        assert_ne!(shaders_spv_hash(), 0);
    }

    #[test]
    fn shm_vk_format_preserves_native_bgra_and_opaque_alpha_swizzle() {
        use crate::client_buffer::ShmPixelFormat;
        assert_eq!(
            shm_vk_format(ShmPixelFormat::Rgba8),
            (vk::Format::R8G8B8A8_UNORM, false)
        );
        assert_eq!(
            shm_vk_format(ShmPixelFormat::Rgbx8),
            (vk::Format::R8G8B8A8_UNORM, true)
        );
        assert_eq!(
            shm_vk_format(ShmPixelFormat::Bgra8),
            (vk::Format::B8G8R8A8_UNORM, false)
        );
        assert_eq!(
            shm_vk_format(ShmPixelFormat::Bgrx8),
            (vk::Format::B8G8R8A8_UNORM, true)
        );
    }

    #[test]
    fn plan_and_stage_shm_partial_upload_packs_only_dirty_rects_and_falls_back_on_gap() {
        use crate::client_buffer::ShmPixelFormat;

        let mut regions = Vec::new();
        let mut staged_bytes = 0u64;
        // Fresh image always stages the entire 4x4 frame even with dirty_rects.
        let full = plan_shm_upload(
            4,
            4,
            true,
            0,
            Some(1),
            Some(&[[1, 1, 2, 2]]),
            &mut regions,
            &mut staged_bytes,
        );
        assert!(!full.partial);
        assert_eq!(full.regions, 0..1);
        assert_eq!(staged_bytes, 4 * 4 * 4);

        // Non-fresh with matching previous_revision packs only the 2x1 dirty rect.
        regions.clear();
        staged_bytes = 0;
        let partial = plan_shm_upload(
            4,
            4,
            false,
            7,
            Some(7),
            Some(&[[1, 2, 2, 1]]),
            &mut regions,
            &mut staged_bytes,
        );
        assert!(partial.partial);
        assert_eq!(partial.regions, 0..1);
        assert_eq!(staged_bytes, 2 * 1 * 4);
        assert_eq!(regions[0].image_offset, vk::Offset3D { x: 1, y: 2, z: 0 });
        assert_eq!(
            regions[0].image_extent,
            vk::Extent3D {
                width: 2,
                height: 1,
                depth: 1
            }
        );

        // Verify direct zero-swizzle staging vs legacy RGBA8 conversion staging.
        let mut raw = vec![0u8; 4 * 4 * 4];
        // Pixel (1, 2) = BGRA [10, 20, 30, 0], Pixel (2, 2) = BGRA [40, 50, 60, 0]
        raw[(2 * 4 + 1) * 4..(2 * 4 + 2) * 4].copy_from_slice(&[10, 20, 30, 0]);
        raw[(2 * 4 + 2) * 4..(2 * 4 + 3) * 4].copy_from_slice(&[40, 50, 60, 0]);

        let mut direct_staging = vec![0u8; staged_bytes as usize];
        // SAFETY: `direct_staging` has exact length `staged_bytes`.
        unsafe {
            stage_shm_regions(
                direct_staging.as_mut_ptr(),
                &raw,
                4,
                ShmPixelFormat::Bgrx8,
                true,
                &regions,
            );
        }
        assert_eq!(direct_staging, vec![10, 20, 30, 0, 40, 50, 60, 0]);

        let mut fallback_staging = vec![0u8; staged_bytes as usize];
        // SAFETY: `fallback_staging` has exact length `staged_bytes`.
        unsafe {
            stage_shm_regions(
                fallback_staging.as_mut_ptr(),
                &raw,
                4,
                ShmPixelFormat::Bgrx8,
                false,
                &regions,
            );
        }
        assert_eq!(fallback_staging, vec![30, 20, 10, 255, 60, 50, 40, 255]);

        // Missed intermediate revision forces full upload.
        regions.clear();
        staged_bytes = 0;
        let gap = plan_shm_upload(
            4,
            4,
            false,
            6,
            Some(7),
            Some(&[[1, 2, 2, 1]]),
            &mut regions,
            &mut staged_bytes,
        );
        assert!(!gap.partial);
        assert_eq!(staged_bytes, 4 * 4 * 4);
    }

    #[test]
    fn bindless_table_deduplicates_packs_nearest_and_falls_back_on_overflow() {
        use ash::vk::Handle;

        let mut table = BindlessTable::new(3);
        let v1 = vk::ImageView::from_raw(101);
        let v2 = vk::ImageView::from_raw(202);
        let v3 = vk::ImageView::from_raw(303);
        let v4 = vk::ImageView::from_raw(404);
        let ro = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let general = vk::ImageLayout::GENERAL;

        // First registration assigns dense slots 0, 1, 2.
        assert_eq!(table.register(v1, ro), Some(0));
        assert_eq!(table.register(v2, ro), Some(1));
        // Duplicate (same view + layout) reuses existing slot.
        assert_eq!(table.register(v1, ro), Some(0));
        // Same view in a different layout gets its own slot.
        assert_eq!(table.register(v1, general), Some(2));
        assert_eq!(table.len(), 3);

        // Overflow returns None for unseen entries while existing entries still resolve.
        assert_eq!(table.register(v3, ro), None);
        assert_eq!(table.register(v4, general), None);
        assert_eq!(table.register(v2, ro), Some(1));

        // Packing preserves slot index in bits 0..30 and nearest flag in bit 31.
        let linear = BindlessTable::pack_slot(2, false);
        let nearest = BindlessTable::pack_slot(2, true);
        assert_eq!(linear & 0x7fff_ffff, 2);
        assert_eq!(linear & BINDLESS_NEAREST_BIT, 0);
        assert_eq!(nearest & 0x7fff_ffff, 2);
        assert_eq!(nearest & BINDLESS_NEAREST_BIT, BINDLESS_NEAREST_BIT);
        assert_ne!(linear, BINDLESS_NONE);
        assert_ne!(nearest, BINDLESS_NONE);

        // Clearing resets capacity for the next frame.
        table.clear();
        assert!(table.is_empty());
        assert_eq!(table.register(v3, ro), Some(0));
    }

    #[test]
    fn bindless_table_zero_capacity_mru_wraparound_and_differential() {
        use ash::vk::Handle;

        // Capacity 0 always returns None and survives clear().
        let mut empty = BindlessTable::new(0);
        let v0 = vk::ImageView::from_raw(1);
        let ro = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let general = vk::ImageLayout::GENERAL;
        assert_eq!(empty.register(v0, ro), None);
        assert!(empty.is_empty());
        empty.clear();
        assert_eq!(empty.register(v0, ro), None);

        // MRU hit path and clear invalidation across 70,000 clear() cycles
        // (exercising full u16::MAX -> 0 -> 1 generation wraparound).
        let mut wrap = BindlessTable::new(16);
        let va = vk::ImageView::from_raw(0x7f00_0000_0040);
        let vb = vk::ImageView::from_raw(0x7f00_0000_0080);
        for frame in 0u32..70_000 {
            let first = vk::ImageView::from_raw(0x1000 + u64::from(frame & 31) * 64);
            let s0 = wrap.register(first, ro);
            assert_eq!(s0, Some(0), "frame {frame} first insert");
            // Immediate repeat exercises the MRU cache hit.
            assert_eq!(wrap.register(first, ro), Some(0), "frame {frame} MRU hit");
            if frame % 997 == 0 {
                assert_eq!(wrap.register(va, general), Some(1));
                assert_eq!(wrap.register(vb, ro), Some(2));
                assert_eq!(wrap.register(va, general), Some(1));
            }
            wrap.clear();
            assert!(wrap.is_empty());
        }
        // After wraparound, stale entries from earlier generations must not hit.
        assert_eq!(wrap.register(va, general), Some(0));
        assert_eq!(wrap.register(vb, ro), Some(1));

        // Differential test against a naive Vec::position reference at default
        // capacity (256) and non-default larger capacity (300).
        for capacity in [16usize, 256, 300] {
            let mut fast = BindlessTable::new(capacity);
            let mut reference: Vec<(vk::ImageView, vk::ImageLayout)> = Vec::new();
            let mut rng = 0x1234_5678_9abc_def0_u64;
            let mut next_u64 = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng
            };
            for _frame in 0..8 {
                fast.clear();
                reference.clear();
                for _draw in 0..(capacity * 4) {
                    let id = (next_u64() % (capacity as u64 + 32)) + 1;
                    let view = vk::ImageView::from_raw(0x7f80_0000_0000 + id * 64);
                    let layout = if (next_u64() & 3) == 0 { general } else { ro };
                    let expected = if let Some(pos) =
                        reference.iter().position(|&(v, l)| v == view && l == layout)
                    {
                        Some(pos as u32)
                    } else if reference.len() >= capacity {
                        None
                    } else {
                        let slot = reference.len() as u32;
                        reference.push((view, layout));
                        Some(slot)
                    };
                    assert_eq!(fast.register(view, layout), expected);
                }
                assert_eq!(fast.entries(), reference.as_slice());
            }
        }
    }

    #[test]
    fn timeline_counter_is_strictly_monotonic() {
        let counter = TimelineCounter::new();
        let mut prev = 0u64;
        for _ in 0..1024 {
            let next = counter.next();
            assert!(next > prev, "expected {next} > {prev}");
            assert_eq!(next, prev + 1);
            prev = next;
        }
    }

    #[test]
    fn select_upload_queue_family_prefers_same_family_then_dedicated_transfer() {
        let fine = vk::Extent3D {
            width: 1,
            height: 1,
            depth: 1,
        };
        let coarse = vk::Extent3D {
            width: 0,
            height: 0,
            depth: 0,
        };
        let family = |flags: vk::QueueFlags, count: u32, gran: vk::Extent3D| {
            vk::QueueFamilyProperties::default()
                .queue_flags(flags)
                .queue_count(count)
                .min_image_transfer_granularity(gran)
        };
        let gfx = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER;
        let compute_xfer = vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER;
        let pure_xfer = vk::QueueFlags::TRANSFER;

        // Without timeline semaphores, always stays inline.
        let nvidia = [
            family(gfx, 16, fine),
            family(pure_xfer, 2, fine),
            family(compute_xfer, 8, fine),
        ];
        assert_eq!(select_upload_queue_family(0, &nvidia, false), None);

        // Multi-queue graphics family (NVIDIA): uses second queue in same family.
        assert_eq!(
            select_upload_queue_family(0, &nvidia, true),
            Some(UploadQueueChoice::SameFamily { family: 0 })
        );

        // Single graphics queue + dedicated pure TRANSFER + COMPUTE|TRANSFER: prefers pure TRANSFER.
        let hybrid = [
            family(gfx, 1, fine),
            family(compute_xfer, 4, fine),
            family(pure_xfer, 1, fine),
        ];
        assert_eq!(
            select_upload_queue_family(0, &hybrid, true),
            Some(UploadQueueChoice::DedicatedFamily { family: 2 })
        );

        // Single graphics queue + COMPUTE|TRANSFER (RADV): uses family 1.
        let radv = [family(gfx, 1, fine), family(compute_xfer, 4, fine)];
        assert_eq!(
            select_upload_queue_family(0, &radv, true),
            Some(UploadQueueChoice::DedicatedFamily { family: 1 })
        );

        // Coarse transfer granularity is rejected so partial SHM copies stay legal.
        let coarse_xfer = [family(gfx, 1, fine), family(pure_xfer, 1, coarse)];
        assert_eq!(select_upload_queue_family(0, &coarse_xfer, true), None);

        // Single graphics queue only (e.g. mobile Turnip): stays inline.
        let single = [family(gfx, 1, fine)];
        assert_eq!(select_upload_queue_family(0, &single, true), None);
    }

    #[test]
    fn probe_global_priority_prefers_khr_and_tracks_query_support() {
        let make_ext = |name: &CStr| {
            let mut props = vk::ExtensionProperties::default();
            let bytes = name.to_bytes_with_nul();
            for (dst, &src) in props.extension_name.iter_mut().zip(bytes) {
                *dst = src as std::ffi::c_char;
            }
            props
        };

        // Neither priority extension present (even if query ext alone were advertised).
        assert_eq!(
            probe_global_priority_support(&[make_ext(ash::ext::global_priority_query::NAME)]),
            None
        );

        // Both KHR and EXT present: KHR wins and carries query support natively.
        assert_eq!(
            probe_global_priority_support(&[
                make_ext(ash::ext::global_priority::NAME),
                make_ext(ash::khr::global_priority::NAME),
            ]),
            Some(GlobalPrioritySupport {
                extension: ash::khr::global_priority::NAME,
                query_extension: true,
            })
        );

        // EXT alone without query extension.
        assert_eq!(
            probe_global_priority_support(&[make_ext(ash::ext::global_priority::NAME)]),
            Some(GlobalPrioritySupport {
                extension: ash::ext::global_priority::NAME,
                query_extension: false,
            })
        );

        // EXT paired with EXT_global_priority_query enables priority probing.
        assert_eq!(
            probe_global_priority_support(&[
                make_ext(ash::ext::global_priority::NAME),
                make_ext(ash::ext::global_priority_query::NAME),
            ]),
            Some(GlobalPrioritySupport {
                extension: ash::ext::global_priority::NAME,
                query_extension: true,
            })
        );
    }

    #[test]
    fn should_request_high_global_priority_respects_queried_priorities() {
        // Query unavailable: attempt HIGH and rely on ERROR_NOT_PERMITTED fallback.
        assert!(should_request_high_global_priority(None));

        // Queue family explicitly advertises HIGH (with or without REALTIME).
        assert!(should_request_high_global_priority(Some(&[
            vk::QueueGlobalPriorityKHR::LOW,
            vk::QueueGlobalPriorityKHR::MEDIUM,
            vk::QueueGlobalPriorityKHR::HIGH,
        ])));
        assert!(should_request_high_global_priority(Some(&[
            vk::QueueGlobalPriorityKHR::LOW,
            vk::QueueGlobalPriorityKHR::MEDIUM,
            vk::QueueGlobalPriorityKHR::HIGH,
            vk::QueueGlobalPriorityKHR::REALTIME,
        ])));

        // Queue family only supports LOW/MEDIUM or returned empty list.
        assert!(!should_request_high_global_priority(Some(&[
            vk::QueueGlobalPriorityKHR::LOW,
            vk::QueueGlobalPriorityKHR::MEDIUM,
        ])));
        assert!(!should_request_high_global_priority(Some(&[])));
    }

    #[test]
    fn create_device_global_priority_fallback_handles_granted_denied_and_errors() {
        // No HIGH priority requested -> single default attempt.
        let mut calls = Vec::new();
        let (dev, outcome) = create_device_with_global_priority_fallback(None, |ext| {
            calls.push(ext);
            Ok("medium-dev")
        })
        .expect("default medium succeeds");
        assert_eq!(dev, "medium-dev");
        assert_eq!(outcome, GlobalPriorityOutcome::DefaultMedium);
        assert_eq!(outcome.label(), "medium");
        assert_eq!(calls, vec![None]);

        // HIGH granted on first attempt.
        calls.clear();
        let (dev, outcome) = create_device_with_global_priority_fallback(
            Some(ash::khr::global_priority::NAME),
            |ext| {
                calls.push(ext);
                Ok("high-dev")
            },
        )
        .expect("high succeeds");
        assert_eq!(dev, "high-dev");
        assert_eq!(
            outcome,
            GlobalPriorityOutcome::HighGranted(ash::khr::global_priority::NAME)
        );
        assert_eq!(outcome.label(), "high");
        assert_eq!(calls, vec![Some(ash::khr::global_priority::NAME)]);

        // HIGH rejected with ERROR_NOT_PERMITTED_KHR -> retries without global priority.
        calls.clear();
        let (dev, outcome) = create_device_with_global_priority_fallback(
            Some(ash::khr::global_priority::NAME),
            |ext| {
                calls.push(ext);
                if ext.is_some() {
                    Err(vk::Result::ERROR_NOT_PERMITTED_KHR)
                } else {
                    Ok("fallback-dev")
                }
            },
        )
        .expect("fallback succeeds");
        assert_eq!(dev, "fallback-dev");
        assert_eq!(
            outcome,
            GlobalPriorityOutcome::FallbackNotPermitted(ash::khr::global_priority::NAME)
        );
        assert_eq!(outcome.label(), "medium");
        assert_eq!(calls, vec![Some(ash::khr::global_priority::NAME), None]);

        // EXT rejected with ERROR_NOT_PERMITTED_EXT -> same fallback path.
        calls.clear();
        let (_, outcome) = create_device_with_global_priority_fallback(
            Some(ash::ext::global_priority::NAME),
            |ext| {
                calls.push(ext);
                if ext.is_some() {
                    Err(vk::Result::ERROR_NOT_PERMITTED_EXT)
                } else {
                    Ok("fallback-ext-dev")
                }
            },
        )
        .expect("ext fallback succeeds");
        assert_eq!(
            outcome,
            GlobalPriorityOutcome::FallbackNotPermitted(ash::ext::global_priority::NAME)
        );
        assert_eq!(calls, vec![Some(ash::ext::global_priority::NAME), None]);

        // Unrelated vkCreateDevice error is NOT retried.
        calls.clear();
        let err = create_device_with_global_priority_fallback::<&str>(
            Some(ash::khr::global_priority::NAME),
            |ext| {
                calls.push(ext);
                Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY)
            },
        )
        .unwrap_err();
        assert_eq!(err, vk::Result::ERROR_OUT_OF_HOST_MEMORY);
        assert_eq!(calls, vec![Some(ash::khr::global_priority::NAME)]);

        // Fallback retry failure propagates cleanly.
        calls.clear();
        let err = create_device_with_global_priority_fallback::<&str>(
            Some(ash::khr::global_priority::NAME),
            |ext| {
                calls.push(ext);
                if ext.is_some() {
                    Err(vk::Result::ERROR_NOT_PERMITTED_KHR)
                } else {
                    Err(vk::Result::ERROR_INITIALIZATION_FAILED)
                }
            },
        )
        .unwrap_err();
        assert_eq!(err, vk::Result::ERROR_INITIALIZATION_FAILED);
        assert_eq!(calls, vec![Some(ash::khr::global_priority::NAME), None]);
    }

    #[test]
    fn cache_dir_prefers_denial_gpu_cache_dir_then_xdg_then_home() {
        use std::ffi::OsStr;
        use std::path::PathBuf;

        assert_eq!(
            cache_dir_from(
                Some(OsStr::new("/var/cache/denial")),
                Some(OsStr::new("/xdg/cache")),
                Some(OsStr::new("/home/user")),
            ),
            Some(PathBuf::from("/var/cache/denial"))
        );
        // Relative or empty DENIAL_GPU_CACHE_DIR is ignored.
        assert_eq!(
            cache_dir_from(
                Some(OsStr::new("relative/cache")),
                Some(OsStr::new("/xdg/cache")),
                Some(OsStr::new("/home/user")),
            ),
            Some(PathBuf::from("/xdg/cache/denial"))
        );
        assert_eq!(
            cache_dir_from(
                Some(OsStr::new("")),
                Some(OsStr::new("")),
                Some(OsStr::new("/home/user")),
            ),
            Some(PathBuf::from("/home/user/.cache/denial"))
        );
        assert_eq!(
            cache_dir_from(None, Some(OsStr::new("relative/xdg")), Some(OsStr::new("/home/user"))),
            Some(PathBuf::from("/home/user/.cache/denial"))
        );
        assert_eq!(
            cache_dir_from(None, None, Some(OsStr::new("relative/home"))),
            None
        );
        assert_eq!(cache_dir_from(None, None, None), None);
    }

    #[test]
    fn write_cache_file_replaces_atomically_and_reports_failures() {
        let root = std::env::temp_dir().join(format!(
            "stagecraft-write-cache-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let file = root.join("nested/cache.bin");
        assert!(write_cache_file(&file, b"first"));
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        assert!(write_cache_file(&file, b"second"));
        assert_eq!(std::fs::read(&file).unwrap(), b"second");

        // Writing beneath a regular file parent fails cleanly.
        let blocked = file.join("impossible.bin");
        assert!(!write_cache_file(&blocked, b"nope"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
