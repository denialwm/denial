//! The composer's Vulkan device: one graphics queue on the GPU the raster
//! context renders with, DMA-BUF imports, pipelines (compose and glass per
//! target format, blur for frost) and per-frame command resources.
//!
//! Every per-frame driver call is deliberate: one command buffer, one
//! descriptor push per distinct image, one instanced draw per run of draws
//! that share an image, one draw per material (plus its frost passes when the
//! scene below it changed), one submit, one semaphore export. Imports,
//! pipelines and descriptor sets are made once and reused.

use ash::{Entry, vk};
use denial_kms::drm_vulkan::DrmInstance;
use gpu_allocator::{
    AllocationSizes, MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme, Allocator, AllocatorCreateDesc},
};
use smithay::backend::allocator::{Buffer, Fourcc, Modifier, dmabuf::Dmabuf, format::FormatSet};
use std::{
    collections::HashMap,
    ffi::CStr,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
    sync::{Arc, Mutex},
};

use super::material::{self, Frost};
use super::memory_ledger::{self, MemoryLedger};
use super::record::{ClipRecord, Draw, FrostPlan, Glass, GradStop, Shape, TexQuad};
use super::shell_queue;

type Result<T> = std::result::Result<T, String>;

/// The composer's device was lost: nothing it submits runs any more.
static DEVICE_LOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether any composer call reported `VK_ERROR_DEVICE_LOST`.
pub(super) fn device_lost() -> bool {
    DEVICE_LOST.load(std::sync::atomic::Ordering::Acquire)
}

fn vk_error(stage: &str, error: vk::Result) -> String {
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

/// The three pipelines' shaders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Program {
    /// Slices, client textures and windows.
    Compose,
    /// A material's frost, plain or as glass.
    Glass,
    /// Unclipped plain blur or flat interior of an axis-aligned glass surface.
    GlassFlat,
    /// `GlassFlat` with blending disabled for full-opacity glass interiors.
    GlassFlatOpaque,
    /// One direction of the frost's Gaussian; renders frost images.
    Blur,
    /// Multi-level box downsample from the target into a frost's final level.
    Downsample,
    /// Single-instance `Compose`: reads `draws[pass.draw]` in the preamble.
    ComposeSingle,
    /// Unclipped, ungraded single-instance slice or texture draw.
    SliceSimple,
    /// `SliceSimple` with blending disabled for full-opacity opaque clients.
    SliceSimpleOpaque,
    /// Unclipped, ungraded multi-instance slice or texture batch.
    SliceSimpleBatch,
    /// `SliceSimpleBatch` with blending disabled for full-opacity opaque clients.
    SliceSimpleBatchOpaque,
    /// A window over its material: the client and the frost in one draw.
    WindowGlass,
    /// `WindowGlass` with blending disabled when output alpha is guaranteed 1.
    WindowGlassOpaque,
    /// Flat-interior fast path for an unclipped, ungraded translucent window.
    WindowGlassFlat,
    /// `WindowGlassFlat` with blending disabled when output alpha is guaranteed 1.
    WindowGlassFlatOpaque,
    /// `Compose` for a native window drawn from its layers (`Layers`).
    ComposeLayered,
    /// `WindowGlass` for a native window drawn from its layers.
    WindowGlassLayered,
    /// Direct-draw analytical SDF shapes, gradients, blurred RRect shadows and
    /// filled polygon paths.
    Shape,
    /// Minimal 1-varying shader for unclipped, pixel-aligned solid filled rects.
    ShapeRect,
    /// `ShapeRect` with blending disabled for full-opacity solid filled rects.
    ShapeRectOpaque,
    /// Zero-SSBO, zero-clip fast path for unclipped solid rect/rrect/circle/oval shapes.
    ShapeSimple,
    /// Zero-SSBO fast path for solid rect/rrect/circle/oval shapes with one
    /// axis-aligned ClipRect/ClipRRect passed in flat varyings.
    ShapeSimpleClipped,
    /// Zero-SSBO, zero-clip fast path for unclipped filled polygon paths.
    ShapePath,
    /// Zero-SSBO fast path for clipped filled polygon paths.
    ShapePathClipped,
    /// Direct-draw single-tap textured quads: clipped images/glyphs or fractional edges.
    DirectTex,
    /// Zero-SSBO, zero-clip fast path for unclipped integer-aligned RGBA images.
    DirectTexImage,
    /// Zero-SSBO, zero-clip fast path for unclipped crisp alpha/color glyphs.
    DirectTexGlyph,
    /// Dedicated 5x5 bilinearly-paired Gaussian shader for unclipped blurred text shadows.
    DirectTexBlur,
    /// Dedicated 5x5 bilinearly-paired Gaussian shader for clipped blurred text shadows.
    DirectTexBlurClipped,
}

impl Program {
    pub(super) const ALL: [Self; 29] = [
        Self::Compose,
        Self::ComposeSingle,
        Self::SliceSimple,
        Self::SliceSimpleOpaque,
        Self::SliceSimpleBatch,
        Self::SliceSimpleBatchOpaque,
        Self::Glass,
        Self::GlassFlat,
        Self::GlassFlatOpaque,
        Self::Blur,
        Self::Downsample,
        Self::WindowGlass,
        Self::WindowGlassOpaque,
        Self::WindowGlassFlat,
        Self::WindowGlassFlatOpaque,
        Self::ComposeLayered,
        Self::WindowGlassLayered,
        Self::Shape,
        Self::ShapeRect,
        Self::ShapeRectOpaque,
        Self::ShapeSimple,
        Self::ShapeSimpleClipped,
        Self::ShapePath,
        Self::ShapePathClipped,
        Self::DirectTex,
        Self::DirectTexImage,
        Self::DirectTexGlyph,
        Self::DirectTexBlur,
        Self::DirectTexBlurClipped,
    ];

    fn spirv(self) -> (&'static [u8], &'static [u8]) {
        match self {
            Self::Compose => (
                include_bytes!("shaders/compose.vert.spv"),
                include_bytes!("shaders/compose.frag.spv"),
            ),
            Self::ComposeSingle => (
                include_bytes!("shaders/window_glass.vert.spv"),
                include_bytes!("shaders/compose_single.frag.spv"),
            ),
            Self::SliceSimple | Self::SliceSimpleOpaque => (
                include_bytes!("shaders/slice_simple.vert.spv"),
                include_bytes!("shaders/slice_simple.frag.spv"),
            ),
            Self::SliceSimpleBatch | Self::SliceSimpleBatchOpaque => (
                include_bytes!("shaders/slice_simple_batch.vert.spv"),
                include_bytes!("shaders/slice_simple_batch.frag.spv"),
            ),
            Self::Glass => (
                include_bytes!("shaders/glass.vert.spv"),
                include_bytes!("shaders/glass.frag.spv"),
            ),
            Self::GlassFlat | Self::GlassFlatOpaque => (
                include_bytes!("shaders/glass_flat.vert.spv"),
                include_bytes!("shaders/glass_flat.frag.spv"),
            ),
            Self::Blur => (
                include_bytes!("shaders/blur.vert.spv"),
                include_bytes!("shaders/blur.frag.spv"),
            ),
            Self::Downsample => (
                include_bytes!("shaders/blur.vert.spv"),
                include_bytes!("shaders/downsample.frag.spv"),
            ),
            Self::WindowGlass | Self::WindowGlassOpaque => (
                include_bytes!("shaders/window_glass.vert.spv"),
                include_bytes!("shaders/window_glass.frag.spv"),
            ),
            Self::WindowGlassFlat | Self::WindowGlassFlatOpaque => (
                include_bytes!("shaders/window_glass_flat.vert.spv"),
                include_bytes!("shaders/window_glass_flat.frag.spv"),
            ),
            Self::ComposeLayered => (
                include_bytes!("shaders/compose_layered.vert.spv"),
                include_bytes!("shaders/compose_layered.frag.spv"),
            ),
            Self::WindowGlassLayered => (
                include_bytes!("shaders/window_glass_layered.vert.spv"),
                include_bytes!("shaders/window_glass_layered.frag.spv"),
            ),
            Self::Shape => (
                include_bytes!("shaders/shape.vert.spv"),
                include_bytes!("shaders/shape.frag.spv"),
            ),
            Self::ShapeRect | Self::ShapeRectOpaque => (
                include_bytes!("shaders/shape_rect.vert.spv"),
                include_bytes!("shaders/shape_rect.frag.spv"),
            ),
            Self::ShapeSimple => (
                include_bytes!("shaders/shape_simple.vert.spv"),
                include_bytes!("shaders/shape_simple.frag.spv"),
            ),
            Self::ShapeSimpleClipped => (
                include_bytes!("shaders/shape_simple_clipped.vert.spv"),
                include_bytes!("shaders/shape_simple_clipped.frag.spv"),
            ),
            Self::ShapePath => (
                include_bytes!("shaders/shape_path.vert.spv"),
                include_bytes!("shaders/shape_path.frag.spv"),
            ),
            Self::ShapePathClipped => (
                include_bytes!("shaders/shape_path.vert.spv"),
                include_bytes!("shaders/shape_path_clipped.frag.spv"),
            ),
            Self::DirectTex => (
                include_bytes!("shaders/direct_tex.vert.spv"),
                include_bytes!("shaders/direct_tex.frag.spv"),
            ),
            Self::DirectTexImage => (
                include_bytes!("shaders/direct_tex_image.vert.spv"),
                include_bytes!("shaders/direct_tex_image.frag.spv"),
            ),
            Self::DirectTexGlyph => (
                include_bytes!("shaders/direct_tex_glyph.vert.spv"),
                include_bytes!("shaders/direct_tex_glyph.frag.spv"),
            ),
            Self::DirectTexBlur => (
                include_bytes!("shaders/direct_tex_blur.vert.spv"),
                include_bytes!("shaders/direct_tex_blur.frag.spv"),
            ),
            Self::DirectTexBlurClipped => (
                include_bytes!("shaders/direct_tex_blur.vert.spv"),
                include_bytes!("shaders/direct_tex_blur_clipped.frag.spv"),
            ),
        }
    }
}

/// Further layers a layered draw samples beside its own image.
pub(super) const LAYERS: usize = 3;

/// Components the layered programs pass between their stages
/// (draw_varyings.glsl with LAYERED): 30 locations, the 20 every draw has
/// and a coordinate pair, limits and coverage per further layer and the
/// opacities, counted as four components each, as drivers that count
/// locations do.
const LAYERED_COMPONENTS: u32 = (20 + LAYERS as u32 * 3 + 1) * 4;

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

/// What a target additionally needs for materials to sample and repair to copy from it.
const COPY_USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::TRANSFER_SRC.as_raw() | vk::ImageUsageFlags::SAMPLED.as_raw(),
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
        Fourcc::P010 => Some(vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16),
        // Planes Y, Cr, Cb: the conversion swaps the chroma back.
        Fourcc::Yvu420 => Some(vk::Format::G8_B8_R8_3PLANE_420_UNORM),
        _ => None,
    }
}

/// How a YCbCr image's samples become RGB.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct YcbcrKey {
    format: vk::Format,
    model: vk::SamplerYcbcrModelConversion,
    range: vk::SamplerYcbcrRange,
    /// The format stores Cr before Cb (YVU420).
    swapped: bool,
    x_offset: vk::ChromaLocation,
    y_offset: vk::ChromaLocation,
    filter: vk::Filter,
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

/// The image set's bindings: the sampled image, with `immutable` as its
/// sampler when given; a window's frost; the client's look; a layered
/// window's further layers.
fn image_bindings(immutable: Option<&[vk::Sampler]>) -> [vk::DescriptorSetLayoutBinding<'_>; 4] {
    let sampled = |binding: u32| {
        vk::DescriptorSetLayoutBinding::default()
            .binding(binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
    };
    let first = match immutable {
        Some(samplers) => sampled(0).immutable_samplers(samplers),
        None => sampled(0),
    };
    [
        first,
        sampled(1),
        sampled(2),
        sampled(3).descriptor_count(LAYERS as u32),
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

/// Whether `physical` is the GPU behind the DRM node `device_number`, and
/// its API version when it is.
fn drm_node_version(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    device_number: libc::dev_t,
) -> Option<u32> {
    // SAFETY: the device belongs to this instance.
    let extensions =
        unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    if !extensions.iter().any(|extension| {
        extension
            .extension_name_as_c_str()
            .is_ok_and(|own| own == ash::ext::physical_device_drm::NAME)
    }) {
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
    let physical = physicals
        .into_iter()
        .find(|&physical| drm_node_version(instance, physical, device_number).is_some());
    let filtered = physical.map(|physical| {
        let mut support: HashMap<vk::Format, Vec<ModifierSupport>> = HashMap::new();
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
    /// The layered programs fit the GPU: it passes their varyings from
    /// the vertex to the fragment shader (`LAYERED_COMPONENTS`).
    layered: bool,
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
    /// Vertex and fragment module per program, in `Program::ALL` order.
    modules: [(vk::ShaderModule, vk::ShaderModule); Program::ALL.len()],
    /// Nearest, linear.
    pub(super) samplers: [vk::Sampler; 2],
    command_pool: vk::CommandPool,
    descriptor_pool: vk::DescriptorPool,
    /// By program, target format and pipeline layout (the shared one, or a
    /// YCbCr conversion's).
    pipelines: Mutex<HashMap<(Program, vk::Format, vk::PipelineLayout), vk::Pipeline>>,
    /// The device samples YCbCr images through conversions.
    ycbcr_conversion: bool,
    /// Conversions made so far, kept for the device's life.
    ycbcr: Mutex<Vec<(YcbcrKey, Ycbcr)>>,
    modifiers: Mutex<HashMap<vk::Format, Vec<ModifierSupport>>>,
    /// Largest importable extent per format, modifier and usage; None when
    /// the combination cannot be imported.
    extents: Mutex<HashMap<(vk::Format, u64, vk::ImageUsageFlags), Option<(u32, u32)>>>,
    /// Memory of private images: blocks bound once, images placed in them.
    /// A dedicated allocation maps its memory through the kernel every
    /// time (a quarter millisecond for a frost on a Moto), and frosts and
    /// slices come and go while the shell animates. None once dropped.
    allocator: Mutex<Option<Allocator>>,
    /// The driver's memory reports, when it gives them; the device holds a
    /// pointer to it until destroyed.
    ledger: Option<Box<MemoryLedger>>,
}

impl Drop for GpuInner {
    fn drop(&mut self) {
        // SAFETY: every image, frame and pipeline holds an Arc to this owner,
        // so all work using these objects completed or was abandoned with
        // the device idle (Frame::drop waits).
        unsafe {
            {
                let _queue = shell_queue::lock();
                let _ = self.device.device_wait_idle();
            }
            // Its blocks go before the device; every image holding one of
            // its allocations is gone with its Arc to this owner.
            drop(lock(&self.allocator).take());
            for (_, pipeline) in lock(&self.pipelines).drain() {
                self.device.destroy_pipeline(pipeline, None);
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
                .destroy_descriptor_pool(self.descriptor_pool, None);
            self.device.destroy_command_pool(self.command_pool, None);
            for sampler in self.samplers {
                self.device.destroy_sampler(sampler, None);
            }
            for (vertex, fragment) in self.modules {
                self.device.destroy_shader_module(vertex, None);
                self.device.destroy_shader_module(fragment, None);
            }
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device
                .destroy_descriptor_set_layout(self.draws_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.image_layout, None);
            self.device.destroy_device(None);
        }
    }
}

fn device_number(fd: RawFd) -> Result<libc::dev_t> {
    // SAFETY: fstat writes into a valid out-pointer for a live descriptor.
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(format!(
            "Stagecraft render node: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(stat.st_rdev)
}

fn file_identity(fd: BorrowedFd<'_>) -> Result<(libc::dev_t, libc::ino_t)> {
    // SAFETY: as above.
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(format!(
            "Stagecraft DMA-BUF: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok((stat.st_dev, stat.st_ino))
}

fn duplicate(fd: BorrowedFd<'_>) -> Result<OwnedFd> {
    fd.try_clone_to_owned()
        .map_err(|error| format!("Stagecraft could not duplicate a descriptor: {error}"))
}

/// The composer's GPU. Cloning shares it.
#[derive(Clone)]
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
            let has = |name: &CStr| {
                extensions.iter().any(|extension| {
                    extension
                        .extension_name_as_c_str()
                        .is_ok_and(|own| own == name)
                })
            };
            let Some(api_version) = drm_node_version(instance, physical, device_number) else {
                continue;
            };
            if api_version < vk::API_VERSION_1_3 || required.iter().any(|name| !has(name)) {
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
            matched = Some((physical, family as u32));
            break;
        }
        let Some((physical, family)) = matched else {
            return Err("Stagecraft found no Vulkan device for the render node".into());
        };
        let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true);
        let mut device_extensions: Vec<&'static CStr> = required.to_vec();
        // Impeller enables what the hardware has of these and assumes the
        // embedder did the same.
        // SAFETY: a query on a device of this instance.
        let extensions =
            unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
        if !extensions.iter().any(|ext| {
            ext.extension_name_as_c_str()
                .is_ok_and(|own| own == ash::khr::swapchain::NAME)
        }) {
            return Err("Vulkan shell needs VK_KHR_swapchain".into());
        }
        device_extensions.push(ash::khr::swapchain::NAME);
        let reports = extensions.iter().any(|ext| {
            ext.extension_name_as_c_str()
                .is_ok_and(|own| own == ash::ext::device_memory_report::NAME)
        });
        let mut supported11 = vk::PhysicalDeviceVulkan11Features::default();
        let mut supported_reports = vk::PhysicalDeviceDeviceMemoryReportFeaturesEXT::default();
        let mut supported = vk::PhysicalDeviceFeatures2::default().push_next(&mut supported11);
        if reports {
            supported = supported.push_next(&mut supported_reports);
        }
        // SAFETY: a query on a Vulkan 1.3 device of this instance.
        unsafe { instance.get_physical_device_features2(physical, &mut supported) };
        let base = supported.features;
        // The driver reports every memory object to the ledger, for the
        // log's memory breakdown (memory_ledger.rs).
        let ledger = (reports && supported_reports.device_memory_report == vk::TRUE).then(|| {
            // SAFETY: a query on a device of this instance.
            let memory = unsafe { instance.get_physical_device_memory_properties(physical) };
            Box::new(MemoryLedger::new(&memory))
        });
        if ledger.is_some() {
            device_extensions.push(ash::ext::device_memory_report::NAME);
        }
        let mut reports_feature =
            vk::PhysicalDeviceDeviceMemoryReportFeaturesEXT::default().device_memory_report(true);
        let mut reports_create = vk::DeviceDeviceMemoryReportCreateInfoEXT::default()
            .pfn_user_callback(Some(memory_ledger::report))
            .user_data(ledger.as_deref().map_or(std::ptr::null_mut(), |ledger| {
                std::ptr::from_ref(ledger).cast_mut().cast()
            }));
        let mut features = vk::PhysicalDeviceFeatures2::default().features(
            vk::PhysicalDeviceFeatures::default()
                .fill_mode_non_solid(base.fill_mode_non_solid == vk::TRUE)
                .sampler_anisotropy(base.sampler_anisotropy == vk::TRUE),
        );
        let ycbcr_conversion = supported11.sampler_ycbcr_conversion == vk::TRUE;
        let mut features11 = vk::PhysicalDeviceVulkan11Features::default()
            .uniform_and_storage_buffer16_bit_access(
                supported11.uniform_and_storage_buffer16_bit_access == vk::TRUE,
            )
            .sampler_ycbcr_conversion(ycbcr_conversion);
        let priorities = [1.0];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&priorities)];
        let names: Vec<_> = device_extensions.iter().map(|name| name.as_ptr()).collect();
        let mut create = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&names)
            .push_next(&mut features13)
            .push_next(&mut features11)
            .push_next(&mut features);
        if ledger.is_some() {
            create = create
                .push_next(&mut reports_feature)
                .push_next(&mut reports_create);
        }
        // SAFETY: extensions and features were checked above.
        let device = unsafe { instance.create_device(physical, &create, None) }
            .map_err(|e| vk_error("create device", e))?;
        // SAFETY: queries with a validated family.
        let (memory, queue, limits) = unsafe {
            (
                instance.get_physical_device_memory_properties(physical),
                device.get_device_queue(family, 0),
                instance.get_physical_device_properties(physical).limits,
            )
        };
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
            layered: limits
                .max_vertex_output_components
                .min(limits.max_fragment_input_components)
                >= LAYERED_COMPONENTS,
            timing: (std::env::var_os("DENIAL_COMPOSER_GPU_TIMING").is_some()
                && limits.timestamp_compute_and_graphics == vk::TRUE)
                .then_some(limits.timestamp_period),
            draws_layout: vk::DescriptorSetLayout::null(),
            image_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            modules: [(vk::ShaderModule::null(), vk::ShaderModule::null()); Program::ALL.len()],
            samplers: [vk::Sampler::null(); 2],
            command_pool: vk::CommandPool::null(),
            descriptor_pool: vk::DescriptorPool::null(),
            pipelines: Mutex::new(HashMap::new()),
            ycbcr_conversion,
            ycbcr: Mutex::new(Vec::new()),
            modifiers: Mutex::new(HashMap::new()),
            extents: Mutex::new(HashMap::new()),
            allocator: Mutex::new(None),
        };
        // From here on, Drop destroys whatever was created (null handles are
        // ignored by vkDestroy*).
        inner.create_objects()?;
        // 32 MiB blocks hold a full-screen phone slice; a desktop that needs
        // more blocks gets them doubled, up to 128 MiB.
        inner.allocator = Mutex::new(Some(
            Allocator::new(&AllocatorCreateDesc {
                instance: inner.vulkan.instance.clone(),
                device: inner.device.clone(),
                physical_device: physical,
                debug_settings: Default::default(),
                buffer_device_address: false,
                allocation_sizes: AllocationSizes::new(32 << 20, 4 << 20)
                    .with_max_device_memblock_size(128 << 20),
            })
            .map_err(|e| format!("Stagecraft allocator: {e}"))?,
        ));
        // SAFETY: the name is a NUL-terminated array of the live device.
        let properties = unsafe {
            inner
                .vulkan
                .instance
                .get_physical_device_properties(physical)
        };
        tracing::info!(
            device = %properties.device_name_as_c_str().map(|name| name.to_string_lossy()).unwrap_or_default(),
            drm_major = libc::major(device_number),
            drm_minor = libc::minor(device_number),
            family,
            "Stagecraft initialized; the shell renders with Vulkan"
        );
        Ok(Self(Arc::new(inner)))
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
    fn create_objects(&mut self) -> Result<()> {
        let d = &self.device;
        let stages = vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
        let records = |binding: u32| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(stages)
        };
        // Draws, glass records, clips, path clip edges, direct-draw shapes,
        // gradient stops, direct-draw textured quads.
        let draws = [
            records(0),
            records(1),
            records(2),
            records(3),
            records(4),
            records(5),
            records(6),
        ];
        // The sampled image; a window over its material also samples its
        // frost (binding 1, pushed only for that program); binding 2 is the
        // client's look; binding 3 holds a layered window's further layers
        // (pushed only for the layered programs).
        let image = image_bindings(None);
        let code = |bytes: &[u8]| -> Vec<u32> {
            bytes
                .chunks_exact(4)
                .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                .collect()
        };
        // SAFETY: valid create infos on the live device; results are stored
        // in self, which destroys them.
        unsafe {
            self.draws_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&draws),
                    None,
                )
                .map_err(|e| vk_error("draw set layout", e))?;
            self.image_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default()
                        .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                        .bindings(&image),
                    None,
                )
                .map_err(|e| vk_error("image set layout", e))?;
            let sets = [self.draws_layout, self.image_layout];
            let constants = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                .size(std::mem::size_of::<BlurPass>() as u32)];
            self.layout = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&sets)
                        .push_constant_ranges(&constants),
                    None,
                )
                .map_err(|e| vk_error("pipeline layout", e))?;
            for (index, program) in Program::ALL.into_iter().enumerate() {
                let (vertex, fragment) = program.spirv();
                let module = |bytes: &[u8]| {
                    d.create_shader_module(
                        &vk::ShaderModuleCreateInfo::default().code(&code(bytes)),
                        None,
                    )
                    .map_err(|e| vk_error("shader", e))
                };
                self.modules[index].0 = module(vertex)?;
                self.modules[index].1 = module(fragment)?;
            }
            for (index, filter) in [vk::Filter::NEAREST, vk::Filter::LINEAR]
                .into_iter()
                .enumerate()
            {
                self.samplers[index] = d
                    .create_sampler(
                        &vk::SamplerCreateInfo::default()
                            .mag_filter(filter)
                            .min_filter(filter)
                            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                            .max_lod(0.0),
                        None,
                    )
                    .map_err(|e| vk_error("sampler", e))?;
            }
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
                .descriptor_count(7 * MAX_FRAMES as u32)];
            self.descriptor_pool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(MAX_FRAMES as u32)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(|e| vk_error("descriptor pool", e))?;
        }
        Ok(())
    }

    pub(super) fn pipeline(&self, program: Program, format: vk::Format) -> Result<vk::Pipeline> {
        self.pipeline_in(program, format, self.layout)
    }

    /// The pipeline of `program` that samples `image` at binding 0: through
    /// its YCbCr conversion when it has one.
    pub(super) fn pipeline_for(
        &self,
        program: Program,
        format: vk::Format,
        image: &Image,
    ) -> Result<vk::Pipeline> {
        self.pipeline_in(program, format, self.layout_for(image))
    }

    /// The pipeline layout that samples `image` at binding 0.
    pub(super) fn layout_for(&self, image: &Image) -> vk::PipelineLayout {
        image.ycbcr.map_or(self.layout, |ycbcr| ycbcr.layout)
    }

    fn pipeline_in(
        &self,
        program: Program,
        format: vk::Format,
        layout: vk::PipelineLayout,
    ) -> Result<vk::Pipeline> {
        let mut pipelines = lock(&self.pipelines);
        if let Some(pipeline) = pipelines.get(&(program, format, layout)) {
            return Ok(*pipeline);
        }
        let (vertex, fragment) = self.modules[Program::ALL
            .iter()
            .position(|own| *own == program)
            .expect("every program has modules")];
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vertex)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fragment)
                .name(c"main"),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        // Quads are 4-vertex strips; the frost passes draw one fullscreen triangle.
        let frost_pass = matches!(program, Program::Blur | Program::Downsample);
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(
            if frost_pass {
                vk::PrimitiveTopology::TRIANGLE_LIST
            } else {
                vk::PrimitiveTopology::TRIANGLE_STRIP
            },
        );
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        // Premultiplied source over; frost passes and opaque glass paths replace.
        let blend = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(
                !frost_pass
                    && !matches!(
                        program,
                        Program::SliceSimpleOpaque
                            | Program::SliceSimpleBatchOpaque
                            | Program::GlassFlatOpaque
                            | Program::WindowGlassOpaque
                            | Program::WindowGlassFlatOpaque
                            | Program::ShapeRectOpaque
                    ),
            )
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .alpha_blend_op(vk::BlendOp::ADD)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
        let formats = [format];
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let create = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .push_next(&mut rendering);
        // SAFETY: valid create info; the pipeline is stored and destroyed in Drop.
        let pipeline = unsafe {
            self.device
                .create_graphics_pipelines(vk::PipelineCache::null(), &[create], None)
        }
        .map_err(|(_, e)| vk_error("pipeline", e))?[0];
        pipelines.insert((program, format, layout), pipeline);
        Ok(pipeline)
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
                ycbcr.sampler = d.create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(key.filter)
                        .min_filter(key.filter)
                        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .max_lod(0.0)
                        .push_next(&mut info),
                    None,
                )?;
                let samplers = [ycbcr.sampler];
                let bindings = image_bindings(Some(&samplers));
                ycbcr.image_layout = d.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default()
                        .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                        .bindings(&bindings),
                    None,
                )?;
                let sets = [self.draws_layout, ycbcr.image_layout];
                let constants = [vk::PushConstantRange::default()
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                    .size(std::mem::size_of::<BlurPass>() as u32)];
                ycbcr.layout = d.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&sets)
                        .push_constant_ranges(&constants),
                    None,
                )?;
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
        tracing::info!(
            ?key,
            "Stagecraft samples YCbCr clients through a conversion"
        );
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
    memory: vk::DeviceMemory,
    /// Where a private image lives in the allocator's blocks; `memory` is
    /// then null.
    allocation: Option<Allocation>,
    pub(super) view: vk::ImageView,
    pub(super) format: vk::Format,
    pub(super) size: (u32, u32),
    /// The layout it is sampled in.
    pub(super) sampled_layout: vk::ImageLayout,
    /// Shared with other users: ownership moves through FOREIGN.
    pub(super) external: bool,
    /// A target materials can copy from.
    pub(super) copyable: bool,
    /// Sampled with alpha one: a format without alpha.
    pub(super) opaque: bool,
    /// The conversion a YCbCr image is sampled through.
    pub(super) ycbcr: Option<Ycbcr>,
    /// Present when this image is borrowed zero-copy from Impeller's Vulkan
    /// context on the same device.
    borrowed_release: Option<BorrowedRelease>,
}

impl Image {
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
            self.gpu.device.free_memory(self.memory, None);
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
    /// Wraps an existing Vulkan image/view owned by Impeller on the same
    /// Vulkan device without copying. `release(ctx)` is invoked once every
    /// Stagecraft submission that sampled the image has completed.
    #[allow(dead_code)]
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
        Arc::new(Image {
            gpu: Arc::clone(&self.0),
            image: vk::Image::from_raw(image_raw),
            memory: vk::DeviceMemory::null(),
            allocation: None,
            view: vk::ImageView::from_raw(view_raw),
            format: vk::Format::from_raw(format_raw as i32),
            size,
            sampled_layout: vk::ImageLayout::from_raw(layout_raw as i32),
            external: false,
            copyable: false,
            opaque: false,
            ycbcr: None,
            borrowed_release: Some(BorrowedRelease { release, ctx }),
        })
    }

    /// Whether a frame's record buffer can hold these records: each region
    /// must fit one storage descriptor.
    pub(super) fn records_fit(
        &self,
        draws: usize,
        glasses: usize,
        clips: usize,
        edges: usize,
    ) -> bool {
        Records::default()
            .grown(draws, glasses, clips, edges, 1, 1, 1)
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
        let gpu = &self.0;
        let format = dmabuf.format();
        let yuv = match vulkan_format(format.code) {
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
        let mut handles = dmabuf.handles();
        let first = handles.next().ok_or("Stagecraft DMA-BUF has no plane")?;
        let identity = file_identity(first)?;
        for handle in handles {
            if file_identity(handle)? != identity {
                return Err("Stagecraft does not import disjoint planes".into());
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
        let create = vk::ImageCreateInfo::default()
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
        let d = &gpu.device;
        // SAFETY: the modifier, plane count and extent were validated above.
        let image = unsafe { d.create_image(&create, None) }.map_err(|e| vk_error("image", e))?;
        let mut imported = Image {
            gpu: Arc::clone(gpu),
            image,
            memory: vk::DeviceMemory::null(),
            allocation: None,
            view: vk::ImageView::null(),
            format: vk_format,
            size: (width, height),
            sampled_layout: vk::ImageLayout::GENERAL,
            external: true,
            copyable,
            opaque: opaque && usage == Usage::Sampled,
            ycbcr: None,
            borrowed_release: None,
        };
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
        imported.memory = unsafe { d.allocate_memory(&allocate, None) }
            .map_err(|e| vk_error("import memory", e))?;
        let _ = fd.into_raw_fd();
        // SAFETY: the memory was allocated for this image.
        unsafe { d.bind_image_memory(image, imported.memory, 0) }
            .map_err(|e| vk_error("bind memory", e))?;
        if yuv.is_ok() {
            let swapped = format.code == Fourcc::Yvu420;
            let ycbcr = gpu.ycbcr(ycbcr_key(
                vk_format,
                features,
                (width, height),
                matrix,
                swapped,
            ))?;
            imported.ycbcr = Some(ycbcr);
            // A converted view keeps identity components: the conversion
            // gives alpha one.
            let mut info = vk::SamplerYcbcrConversionInfo::default().conversion(ycbcr.conversion);
            let view = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(vk_format)
                .subresource_range(color_range())
                .push_next(&mut info);
            // SAFETY: a view of the bound image through its conversion.
            imported.view = unsafe { d.create_image_view(&view, None) }
                .map_err(|e| vk_error("image view", e))?;
            return Ok(Arc::new(imported));
        }
        let alpha = if opaque && usage == Usage::Sampled {
            vk::ComponentSwizzle::ONE
        } else {
            vk::ComponentSwizzle::IDENTITY
        };
        let view = vk::ImageViewCreateInfo::default()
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
        // SAFETY: a view of the bound image.
        imported.view =
            unsafe { d.create_image_view(&view, None) }.map_err(|e| vk_error("image view", e))?;
        Ok(Arc::new(imported))
    }
}

impl Gpu {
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
        self.allocate_private("slice", size, 1, usage, true)
    }

    fn allocate_private(
        &self,
        kind: &'static str,
        size: (u32, u32),
        levels: u32,
        usage: vk::ImageUsageFlags,
        own_memory: bool,
    ) -> Result<Image> {
        let gpu = &self.0;
        let d = &gpu.device;
        let create = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(FROST_FORMAT)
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
        let mut private = Image {
            gpu: Arc::clone(gpu),
            image,
            memory: vk::DeviceMemory::null(),
            allocation: None,
            view: vk::ImageView::null(),
            format: FROST_FORMAT,
            size,
            sampled_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            external: false,
            copyable: false,
            opaque: false,
            ycbcr: None,
            borrowed_release: None,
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
                        .format(FROST_FORMAT)
                        .subresource_range(level_range(levels - 1, 1)),
                    None,
                )
                .map_err(|e| vk_error("private image view", e))?;
        }
        Ok(private)
    }
}

impl Gpu {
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
            let to_clear = [vk::ImageMemoryBarrier2::default()
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_stage_mask(vk::PipelineStageFlags2::CLEAR)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .image(image)
                .subresource_range(color_range())];
            d.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default().image_memory_barriers(&to_clear),
            );
            d.cmd_clear_color_image(
                command,
                image,
                vk::ImageLayout::GENERAL,
                &vk::ClearColorValue { float32: [0.0; 4] },
                &[color_range()],
            );
            let to_sample = [vk::ImageMemoryBarrier2::default()
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .src_stage_mask(vk::PipelineStageFlags2::CLEAR)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                .image(image)
                .subresource_range(color_range())];
            d.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default().image_memory_barriers(&to_sample),
            );
        })?;
        Ok(Arc::new(placeholder))
    }

    /// A private RGBA8 image SHM client pixels are copied into, sampled in
    /// `GENERAL`. Its contents are undefined until the first upload.
    pub(super) fn upload_image(&self, size: (u32, u32)) -> Result<Arc<Image>> {
        // SAFETY: a query on the live instance.
        let largest = unsafe {
            self.0
                .vulkan
                .instance
                .get_physical_device_properties(self.0.physical)
        }
        .limits
        .max_image_dimension2_d;
        if size.0 > largest || size.1 > largest {
            return Err(format!("Stagecraft: SHM image above {largest} pixels").into());
        }
        let mut image = self.private_image(
            "wl_shm copy",
            size,
            1,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )?;
        image.sampled_layout = vk::ImageLayout::GENERAL;
        Ok(Arc::new(image))
    }

    /// A merged native window's image: its layers render into it, then the
    /// frame samples it like a client buffer.
    pub(super) fn merge_image(&self, size: (u32, u32)) -> Result<Arc<Image>> {
        // SAFETY: a query on the live instance.
        let limits = unsafe {
            self.0
                .vulkan
                .instance
                .get_physical_device_properties(self.0.physical)
        }
        .limits;
        // Sampled, and drawn into as a framebuffer.
        let width = limits
            .max_image_dimension2_d
            .min(limits.max_framebuffer_width);
        let height = limits
            .max_image_dimension2_d
            .min(limits.max_framebuffer_height);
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

    /// Records `commands` into a one-off command buffer, submits it and
    /// waits for the queue. Rare setup work only.
    fn one_off(
        &self,
        what: &'static str,
        commands: impl FnOnce(&ash::Device, vk::CommandBuffer),
    ) -> Result<()> {
        let gpu = &self.0;
        let d = &gpu.device;
        // SAFETY: a one-off submission on the live device; the buffer is
        // freed after the queue went idle.
        unsafe {
            let command = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(gpu.command_pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(|e| vk_error(what, e))?[0];
            let result = (|| {
                d.begin_command_buffer(
                    command,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                commands(d, command);
                d.end_command_buffer(command)?;
                let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
                let _queue = shell_queue::lock();
                d.queue_submit2(
                    gpu.queue,
                    &[vk::SubmitInfo2::default().command_buffer_infos(&commands)],
                    vk::Fence::null(),
                )?;
                d.queue_wait_idle(gpu.queue)
            })();
            d.free_command_buffers(gpu.command_pool, &[command]);
            result.map_err(|e| vk_error(what, e))
        }
    }

    /// An app look as a filtered RGBA16F 3D image: `size`³ RGBA texels, red
    /// fastest (the `.cube` order), as GLES uploads it.
    pub(super) fn look_image(&self, size: u32, texels: &[f32]) -> Result<Arc<Image>> {
        let gpu = &self.0;
        let d = &gpu.device;
        if size == 0 || texels.len() != (size as usize).pow(3) * 4 {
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
        let mut look = Image {
            gpu: Arc::clone(gpu),
            image,
            memory: vk::DeviceMemory::null(),
            allocation: None,
            view: vk::ImageView::null(),
            format,
            size: (size, size),
            sampled_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            external: false,
            copyable: false,
            opaque: false,
            ycbcr: None,
            borrowed_release: None,
        };
        let bytes = (texels.len() * 2) as vk::DeviceSize;
        // SAFETY: allocations on the live device; the staging buffer is
        // destroyed below, after the one-off copy completed.
        unsafe {
            let requirements = d.get_image_memory_requirements(image);
            let type_index = gpu
                .memory_type(
                    requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                )
                .ok_or("Stagecraft found no device memory")?;
            look.memory = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(requirements.size)
                        .memory_type_index(type_index),
                    None,
                )
                .map_err(|e| vk_error("look memory", e))?;
            d.bind_image_memory(image, look.memory, 0)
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
            let staging = d
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(bytes)
                        .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE),
                    None,
                )
                .map_err(|e| vk_error("look staging", e))?;
            let uploaded = (|| -> Result<()> {
                let requirements = d.get_buffer_memory_requirements(staging);
                let type_index = gpu
                    .memory_type(
                        requirements.memory_type_bits,
                        vk::MemoryPropertyFlags::HOST_VISIBLE
                            | vk::MemoryPropertyFlags::HOST_COHERENT,
                    )
                    .ok_or("Stagecraft found no host-visible memory")?;
                let memory = d
                    .allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(requirements.size)
                            .memory_type_index(type_index),
                        None,
                    )
                    .map_err(|e| vk_error("look staging memory", e))?;
                let copied = (|| -> Result<()> {
                    d.bind_buffer_memory(staging, memory, 0)
                        .map_err(|e| vk_error("bind look staging", e))?;
                    let mapped = d
                        .map_memory(memory, 0, bytes, vk::MemoryMapFlags::empty())
                        .map_err(|e| vk_error("map look staging", e))?;
                    let halves = std::slice::from_raw_parts_mut(mapped.cast::<u16>(), texels.len());
                    for (half, texel) in halves.iter_mut().zip(texels) {
                        *half = f16_bits(*texel);
                    }
                    d.unmap_memory(memory);
                    self.one_off("look upload", |d, command| {
                        let to_copy = [vk::ImageMemoryBarrier2::default()
                            .old_layout(vk::ImageLayout::UNDEFINED)
                            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                            .image(image)
                            .subresource_range(color_range())];
                        d.cmd_pipeline_barrier2(
                            command,
                            &vk::DependencyInfo::default().image_memory_barriers(&to_copy),
                        );
                        d.cmd_copy_buffer_to_image(
                            command,
                            staging,
                            image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &[vk::BufferImageCopy::default()
                                .image_subresource(vk::ImageSubresourceLayers {
                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                    mip_level: 0,
                                    base_array_layer: 0,
                                    layer_count: 1,
                                })
                                .image_extent(vk::Extent3D {
                                    width: size,
                                    height: size,
                                    depth: size,
                                })],
                        );
                        let to_sample = [vk::ImageMemoryBarrier2::default()
                            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .src_stage_mask(vk::PipelineStageFlags2::COPY)
                            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                            .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                            .image(image)
                            .subresource_range(color_range())];
                        d.cmd_pipeline_barrier2(
                            command,
                            &vk::DependencyInfo::default().image_memory_barriers(&to_sample),
                        );
                    })
                })();
                d.free_memory(memory, None);
                copied
            })();
            d.destroy_buffer(staging, None);
            uploaded?;
        }
        Ok(Arc::new(look))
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

pub(super) fn level_range(first: u32, count: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: first,
        level_count: count,
        base_array_layer: 0,
        layer_count: 1,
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

/// The composer's pipelines for one target format.
struct Pipelines {
    compose: vk::Pipeline,
    compose_single: vk::Pipeline,
    slice_simple: vk::Pipeline,
    slice_simple_opaque: vk::Pipeline,
    slice_simple_batch: vk::Pipeline,
    slice_simple_batch_opaque: vk::Pipeline,
    glass: vk::Pipeline,
    glass_flat: vk::Pipeline,
    glass_flat_opaque: vk::Pipeline,
    window_glass: vk::Pipeline,
    window_glass_opaque: vk::Pipeline,
    window_glass_flat: vk::Pipeline,
    window_glass_flat_opaque: vk::Pipeline,
    compose_layered: vk::Pipeline,
    window_glass_layered: vk::Pipeline,
    shape: vk::Pipeline,
    shape_rect: vk::Pipeline,
    shape_rect_opaque: vk::Pipeline,
    shape_simple: vk::Pipeline,
    shape_simple_clipped: vk::Pipeline,
    shape_path: vk::Pipeline,
    shape_path_clipped: vk::Pipeline,
    direct_tex: vk::Pipeline,
    direct_tex_image: vk::Pipeline,
    direct_tex_glyph: vk::Pipeline,
    direct_tex_blur: vk::Pipeline,
    direct_tex_blur_clipped: vk::Pipeline,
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
    d: &ash::Device,
    command: vk::CommandBuffer,
    merges: &[Merge],
    pipeline: vk::Pipeline,
    push_images: &dyn Fn(&Image, bool, Option<&Image>, Option<&Image>),
) {
    let barriers = |to_draw: bool| -> Vec<_> {
        merges
            .iter()
            .map(|merge| {
                let barrier = vk::ImageMemoryBarrier2::default()
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(merge.image.image)
                    .subresource_range(color_range());
                if to_draw {
                    // Cleared below: the old contents need not survive,
                    // unless outside the area drawn.
                    barrier
                        .old_layout(match merge.area {
                            Some(_) => merge.image.sampled_layout,
                            None => vk::ImageLayout::UNDEFINED,
                        })
                        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                        .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                        .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                } else {
                    barrier
                        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .new_layout(merge.image.sampled_layout)
                        .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                }
            })
            .collect()
    };
    // SAFETY: as the function's contract states.
    unsafe {
        d.cmd_pipeline_barrier2(
            command,
            &vk::DependencyInfo::default().image_memory_barriers(&barriers(true)),
        );
        d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, pipeline);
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
            let color = [vk::RenderingAttachmentInfo::default()
                .image_view(merge.image.view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue {
                    color: vk::ClearColorValue { float32: [0.0; 4] },
                })];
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
            for batch in &merge.batches {
                push_images(&batch.image, batch.nearest, Some(&batch.look), None);
                d.cmd_draw(command, 4, batch.count, 0, batch.first);
            }
            d.cmd_end_rendering(command);
        }
        d.cmd_pipeline_barrier2(
            command,
            &vk::DependencyInfo::default().image_memory_barriers(&barriers(false)),
        );
    }
}

/// What a composition records, in paint order.
pub(super) enum Step {
    Draws(Batch),
    Material(MaterialStep),
    #[allow(dead_code)]
    Shapes { first: u32, count: u32 },
    #[allow(dead_code)]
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

/// Staging kept by an idle frame between uploads; more is freed.
const STAGING_KEPT: u64 = 4 << 20;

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
}

/// A path clip edge: x0, y0, x1, y1 in its clip's space.
type Edge = [f32; 4];

const _: () = assert!(std::mem::size_of::<Draw>() * 64 % 256 == 0);
const _: () = assert!(std::mem::size_of::<Glass>() * 64 % 256 == 0);
const _: () = assert!(std::mem::size_of::<ClipRecord>() * 64 % 256 == 0);
const _: () = assert!(std::mem::size_of::<Edge>() * 64 % 256 == 0);
const _: () = assert!(std::mem::size_of::<Shape>() * 64 % 256 == 0);
const _: () = assert!(std::mem::size_of::<GradStop>() * 64 % 256 == 0);
const _: () = assert!(std::mem::size_of::<TexQuad>() * 64 % 256 == 0);

impl Records {
    fn holds(
        self,
        draws: usize,
        glasses: usize,
        clips: usize,
        edges: usize,
        shapes: usize,
        grad_stops: usize,
        tex_quads: usize,
    ) -> bool {
        draws <= self.draws
            && glasses <= self.glasses
            && clips <= self.clips
            && edges <= self.edges
            && shapes <= self.shapes
            && grad_stops <= self.grad_stops
            && tex_quads <= self.tex_quads
    }

    /// Room for at least these records, never less than now.
    fn grown(
        self,
        draws: usize,
        glasses: usize,
        clips: usize,
        edges: usize,
        shapes: usize,
        grad_stops: usize,
        tex_quads: usize,
    ) -> Self {
        let room = |wanted: usize, now: usize| wanted.max(now).next_power_of_two().max(64);
        Self {
            draws: room(draws, self.draws),
            glasses: room(glasses, self.glasses),
            clips: room(clips, self.clips),
            edges: room(edges, self.edges),
            shapes: room(shapes, self.shapes),
            grad_stops: room(grad_stops, self.grad_stops),
            tex_quads: room(tex_quads, self.tex_quads),
        }
    }

    /// Each region's byte offset and length: draws, glass records, clips,
    /// edges, direct-draw shapes, gradient stops, direct-draw textured quads.
    fn ranges(self) -> [(u64, u64); 7] {
        let draws = (self.draws * std::mem::size_of::<Draw>()) as u64;
        let glasses = (self.glasses * std::mem::size_of::<Glass>()) as u64;
        let clips = (self.clips * std::mem::size_of::<ClipRecord>()) as u64;
        let edges = (self.edges * std::mem::size_of::<Edge>()) as u64;
        let shapes = (self.shapes * std::mem::size_of::<Shape>()) as u64;
        let grad_stops = (self.grad_stops * std::mem::size_of::<GradStop>()) as u64;
        let tex_quads = (self.tex_quads * std::mem::size_of::<TexQuad>()) as u64;
        let o1 = draws;
        let o2 = o1 + glasses;
        let o3 = o2 + clips;
        let o4 = o3 + edges;
        let o5 = o4 + shapes;
        let o6 = o5 + grad_stops;
        [
            (0, draws),
            (o1, glasses),
            (o2, clips),
            (o3, edges),
            (o4, shapes),
            (o5, grad_stops),
            (o6, tex_quads),
        ]
    }

    fn size(self) -> u64 {
        let [.., (offset, range)] = self.ranges();
        offset + range
    }
}

/// Command resources for one submission in flight.
pub(super) struct Frame {
    gpu: Arc<GpuInner>,
    command: vk::CommandBuffer,
    /// Draw records, glass records, clips, then edges (`Records`).
    draws: vk::Buffer,
    draws_memory: vk::DeviceMemory,
    mapped: *mut u8,
    records: Records,
    draws_set: vk::DescriptorSet,
    wait: vk::Semaphore,
    signal: vk::Semaphore,
    /// Signalled by every submission: completion stays known when its
    /// sync file could not be exported or copied.
    fence: vk::Fence,
    /// A submission was made and has not been seen complete.
    in_flight: bool,
    /// `signal` was signalled with nothing to wait for it (its export
    /// failed): it is replaced before the next submission.
    signal_spent: bool,
    /// The submission's completion, while it may still run.
    pending: Option<OwnedFd>,
    pub(super) serial: u64,
    /// What the submission reads or writes, released when it completed.
    keep: Vec<Arc<Image>>,
    /// Host-visible source of the frame's uploads; null until one.
    staging: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    staging_mapped: *mut u8,
    staging_capacity: u64,
    /// GPU timestamps of the pending submission (`gpu_timing`); null
    /// unless timing.
    queries: vk::QueryPool,
    /// The kind of each part the pending submission's timestamps end.
    query_kinds: Vec<u8>,
    /// Draw instances the pending submission draws.
    query_instances: u32,
    /// Last completed submission's GPU duration in microseconds (when timing is enabled).
    last_gpu_us: Option<f64>,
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
    const NAMES: [&str; 11] = [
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
    ];

    struct Sums {
        frames: u64,
        total: f64,
        parts: [f64; 11],
        counts: [u64; 11],
        instances: u64,
    }

    static SUMS: Mutex<Sums> = Mutex::new(Sums {
        frames: 0,
        total: 0.0,
        parts: [0.0; 11],
        counts: [0; 11],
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
            let parts: Vec<String> = (0..11)
                .map(|kind| {
                    format!(
                        "{}={:.0}us/{:.1}",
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
                parts: [0.0; 11],
                counts: [0; 11],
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
        let d = &self.gpu.device;
        // SAFETY: the submission completed (above); the objects belong to
        // this frame. The descriptor set returns with the pool, which is
        // created without FREE_DESCRIPTOR_SET.
        unsafe {
            d.destroy_semaphore(self.wait, None);
            d.destroy_semaphore(self.signal, None);
            d.destroy_fence(self.fence, None);
            d.destroy_buffer(self.draws, None);
            d.free_memory(self.draws_memory, None);
            d.destroy_buffer(self.staging, None);
            d.free_memory(self.staging_memory, None);
            d.destroy_query_pool(self.queries, None);
            d.free_command_buffers(self.gpu.command_pool, &[self.command]);
        }
    }
}

trait AsFdRef {
    fn as_fd_ref(&self) -> BorrowedFd<'_>;
}

impl AsFdRef for OwnedFd {
    fn as_fd_ref(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.as_fd()
    }
}

/// Whether a sync_file signaled within `timeout_ms` (0 polls, -1 waits).
/// Whether `fd` became readable within `timeout_ms` (-1: until it does).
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
            draws: vk::Buffer::null(),
            draws_memory: vk::DeviceMemory::null(),
            mapped: std::ptr::null_mut(),
            records: Records::default(),
            draws_set: vk::DescriptorSet::null(),
            wait: vk::Semaphore::null(),
            signal: vk::Semaphore::null(),
            fence: vk::Fence::null(),
            in_flight: false,
            signal_spent: false,
            pending: None,
            serial: 0,
            keep: Vec::new(),
            staging: vk::Buffer::null(),
            staging_memory: vk::DeviceMemory::null(),
            staging_mapped: std::ptr::null_mut(),
            staging_capacity: 0,
            queries: vk::QueryPool::null(),
            query_kinds: Vec::new(),
            query_instances: 0,
            last_gpu_us: None,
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
        }
        frame.reserve(1, 1, 1, 1, 1, 1, 1)?;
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

    /// A copy of the pending submission's completion, None when the frame
    /// has none.
    pub(super) fn pending_completion(&self) -> Option<OwnedFd> {
        if !self.in_flight {
            return None;
        }
        self.pending
            .as_ref()
            .and_then(|fd| duplicate(fd.as_fd_ref()).ok())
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
        self.keep.clear();
        true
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
        self.keep.clear();
    }

    #[cfg(test)]
    pub(super) fn wait_and_take_gpu_us(&mut self) -> Option<f64> {
        if self.in_flight {
            self.wait_fence();
        }
        self.last_gpu_us.take()
    }

    fn reserve(
        &mut self,
        draws: usize,
        glasses: usize,
        clips: usize,
        edges: usize,
        shapes: usize,
        grad_stops: usize,
        tex_quads: usize,
    ) -> Result<()> {
        if self
            .records
            .holds(draws, glasses, clips, edges, shapes, grad_stops, tex_quads)
        {
            return Ok(());
        }
        let records = self
            .records
            .grown(draws, glasses, clips, edges, shapes, grad_stops, tex_quads);
        let gpu = Arc::clone(&self.gpu);
        let d = &gpu.device;
        // SAFETY: the frame is idle (only called while recording); the old
        // buffer is no longer referenced by pending work.
        unsafe {
            d.destroy_buffer(self.draws, None);
            d.free_memory(self.draws_memory, None);
            self.draws = vk::Buffer::null();
            self.draws_memory = vk::DeviceMemory::null();
            self.mapped = std::ptr::null_mut();
            self.records = Records::default();
            self.draws = d
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(records.size())
                        .usage(vk::BufferUsageFlags::STORAGE_BUFFER)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE),
                    None,
                )
                .map_err(|e| vk_error("draw buffer", e))?;
            let requirements = d.get_buffer_memory_requirements(self.draws);
            let type_index = gpu
                .memory_type(
                    requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
                .ok_or("Stagecraft found no host-visible memory")?;
            self.draws_memory = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(requirements.size)
                        .memory_type_index(type_index),
                    None,
                )
                .map_err(|e| vk_error("draw memory", e))?;
            d.bind_buffer_memory(self.draws, self.draws_memory, 0)
                .map_err(|e| vk_error("bind draw memory", e))?;
            self.mapped = d
                .map_memory(
                    self.draws_memory,
                    0,
                    vk::WHOLE_SIZE,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(|e| vk_error("map draw memory", e))?
                .cast();
            let infos = records.ranges().map(|(offset, range)| {
                [vk::DescriptorBufferInfo::default()
                    .buffer(self.draws)
                    .offset(offset)
                    .range(range)]
            });
            let writes: [_; 7] = std::array::from_fn(|binding| {
                vk::WriteDescriptorSet::default()
                    .dst_set(self.draws_set)
                    .dst_binding(binding as u32)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&infos[binding])
            });
            d.update_descriptor_sets(&writes, &[]);
        }
        self.records = records;
        Ok(())
    }

    /// Makes the staging buffer hold `bytes` (none frees it, as does a
    /// frame without uploads holding more than `STAGING_KEPT`).
    fn reserve_staging(&mut self, bytes: u64) -> Result<()> {
        if bytes <= self.staging_capacity && (bytes > 0 || self.staging_capacity <= STAGING_KEPT) {
            return Ok(());
        }
        let capacity = bytes.next_power_of_two().max(64 << 10);
        let gpu = Arc::clone(&self.gpu);
        let d = &gpu.device;
        // SAFETY: the frame is idle; no pending work reads the old buffer.
        unsafe {
            d.destroy_buffer(self.staging, None);
            d.free_memory(self.staging_memory, None);
            self.staging = vk::Buffer::null();
            self.staging_memory = vk::DeviceMemory::null();
            self.staging_mapped = std::ptr::null_mut();
            self.staging_capacity = 0;
            if bytes == 0 {
                return Ok(());
            }
            self.staging = d
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(capacity)
                        .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE),
                    None,
                )
                .map_err(|e| vk_error("staging buffer", e))?;
            let requirements = d.get_buffer_memory_requirements(self.staging);
            let type_index = gpu
                .memory_type(
                    requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
                .ok_or("Stagecraft found no host-visible memory")?;
            self.staging_memory = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(requirements.size)
                        .memory_type_index(type_index),
                    None,
                )
                .map_err(|e| vk_error("staging memory", e))?;
            d.bind_buffer_memory(self.staging, self.staging_memory, 0)
                .map_err(|e| vk_error("bind staging memory", e))?;
            self.staging_mapped = d
                .map_memory(
                    self.staging_memory,
                    0,
                    vk::WHOLE_SIZE,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(|e| vk_error("map staging memory", e))?
                .cast();
        }
        self.staging_capacity = capacity;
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
    #[cfg_attr(not(test), allow(dead_code))]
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
            clips,
            edges,
            &[],
            &[],
            &[],
            [[0.0; 4]; 2],
            merges,
            steps,
            uploads,
            area,
            from,
            backdrop,
            repair,
            wait,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_with_shapes(
        &mut self,
        serial: u64,
        target: &Arc<Image>,
        draws: &[Draw],
        glasses: &[Glass],
        flat_overlays: &[[f32; 4]],
        clips: &[ClipRecord],
        edges: &[Edge],
        shapes: &[Shape],
        grad_stops: &[GradStop],
        tex_quads: &[TexQuad],
        direct_ndc: [[f32; 4]; 2],
        merges: &[Merge],
        steps: &[Step],
        uploads: &[Upload],
        area: [i32; 4],
        from: u32,
        backdrop: Option<(&Arc<Image>, [i32; 4])>,
        repair: Option<Repair<'_>>,
        wait: Option<OwnedFd>,
    ) -> Result<Option<OwnedFd>> {
        debug_assert!(!self.in_flight);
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
        // What the frame redraws (left, top, right, bottom target pixels, as
        // `FrostPlan::region`):
        // the whole target replaces its contents, part of it keeps the rest,
        // nothing leaves the target alone.
        let (width, height) = target.size;
        let whole =
            area[0] <= 0 && area[1] <= 0 && area[2] >= width as i32 && area[3] >= height as i32;
        // Target rows count up from the bottom (`record::ndc_from_target`):
        // Vulkan row H - y, as the frost copies map them.
        let rect = |area: [i32; 4]| {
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
        };
        // Inverse of `rect`: memory-space vk::Rect2D (top-down y) back to
        // target-space [left, top, right, bottom] (bottom-up y).
        let target_rect = |r: vk::Rect2D| -> [i32; 4] {
            [
                r.offset.x,
                height as i32 - (r.offset.y + r.extent.height as i32),
                r.offset.x + r.extent.width as i32,
                height as i32 - r.offset.y,
            ]
        };
        // Clamped memory-space [x0, y0, x1, y1] -> vk::Rect2D without flipping y.
        let memory_rect = |[x0, y0, x1, y1]: [i32; 4]| -> vk::Rect2D {
            let [x0, y0, x1, y1] = [
                x0.clamp(0, width as i32),
                y0.clamp(0, height as i32),
                x1.clamp(0, width as i32),
                y1.clamp(0, height as i32),
            ];
            vk::Rect2D {
                offset: vk::Offset2D { x: x0, y: y0 },
                extent: vk::Extent2D {
                    width: (x1 - x0).max(0) as u32,
                    height: (y1 - y0).max(0) as u32,
                },
            }
        };
        let empty = |rect: vk::Rect2D| rect.extent.width == 0 || rect.extent.height == 0;
        let area = rect(area);
        let draws_target = !empty(area);
        let backdrop = backdrop
            .map(|(image, reads)| (image, rect(reads)))
            .filter(|&(image, reads)| draws_target && !empty(reads) && image.size == target.size);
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
        let layer = || vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let repair_regions: Vec<vk::ImageCopy> = repair
            .iter()
            .flat_map(|repair| repair.rects)
            .filter_map(|&[l, t, r, b]| {
                let [l, t, r, b] = [
                    l.clamp(0, width as i32),
                    t.clamp(0, height as i32),
                    r.clamp(0, width as i32),
                    b.clamp(0, height as i32),
                ];
                (r > l && b > t).then(|| {
                    let offset = vk::Offset3D {
                        x: l,
                        y: height as i32 - b,
                        z: 0,
                    };
                    vk::ImageCopy::default()
                        .src_subresource(layer())
                        .dst_subresource(layer())
                        .src_offset(offset)
                        .dst_offset(offset)
                        .extent(vk::Extent3D {
                            width: (r - l) as u32,
                            height: (b - t) as u32,
                            depth: 1,
                        })
                })
            })
            .collect();
        let repair = repair.filter(|_| !repair_regions.is_empty());
        self.reserve(
            draws.len(),
            glasses.len(),
            clips.len(),
            edges.len(),
            shapes.len(),
            grad_stops.len(),
            tex_quads.len(),
        )?;
        // Each upload's pixels, packed into staging in order.
        let mut copies = Vec::with_capacity(uploads.len());
        let mut staged_bytes = 0u64;
        for upload in uploads {
            let pixels = upload.frame.pixels();
            if upload.image.size != (upload.frame.width(), upload.frame.height()) {
                return Err("Stagecraft: upload into an image of another size".into());
            }
            copies.push((staged_bytes, pixels));
            staged_bytes += pixels.len() as u64;
        }
        self.reserve_staging(staged_bytes)?;
        for &(offset, pixels) in &copies {
            // SAFETY: staging holds `staged_bytes`, and no pending work
            // reads it (the frame is idle).
            unsafe {
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr(),
                    self.staging_mapped.add(offset as usize),
                    pixels.len(),
                );
            }
        }
        // SAFETY: each region of the mapping holds at least these records
        // (reserve), and no pending work reads it.
        unsafe {
            let [draw_at, glass_at, clip_at, edge_at, shape_at, grad_at, tex_at] =
                self.records.ranges().map(|(offset, _)| offset as usize);
            std::ptr::copy_nonoverlapping(
                draws.as_ptr(),
                self.mapped.add(draw_at).cast::<Draw>(),
                draws.len(),
            );
            std::ptr::copy_nonoverlapping(
                glasses.as_ptr(),
                self.mapped.add(glass_at).cast::<Glass>(),
                glasses.len(),
            );
            std::ptr::copy_nonoverlapping(
                clips.as_ptr(),
                self.mapped.add(clip_at).cast::<ClipRecord>(),
                clips.len(),
            );
            std::ptr::copy_nonoverlapping(
                edges.as_ptr(),
                self.mapped.add(edge_at).cast::<Edge>(),
                edges.len(),
            );
            std::ptr::copy_nonoverlapping(
                shapes.as_ptr(),
                self.mapped.add(shape_at).cast::<Shape>(),
                shapes.len(),
            );
            std::ptr::copy_nonoverlapping(
                grad_stops.as_ptr(),
                self.mapped.add(grad_at).cast::<GradStop>(),
                grad_stops.len(),
            );
            std::ptr::copy_nonoverlapping(
                tex_quads.as_ptr(),
                self.mapped.add(tex_at).cast::<TexQuad>(),
                tex_quads.len(),
            );
        }
        let gpu = Arc::clone(&self.gpu);
        let d = &gpu.device;
        let command = self.command;
        // Everything the submission reads or writes, target first.
        self.keep.clear();
        self.keep.push(Arc::clone(target));
        for upload in uploads {
            if !self
                .keep
                .iter()
                .any(|kept| Arc::ptr_eq(kept, &upload.image))
            {
                self.keep.push(Arc::clone(&upload.image));
            }
        }
        for merge in merges {
            let images = merge
                .batches
                .iter()
                .flat_map(|batch| [&batch.image, &batch.look])
                .chain(std::iter::once(&merge.image));
            for image in images {
                if !self.keep.iter().any(|kept| Arc::ptr_eq(kept, image)) {
                    self.keep.push(Arc::clone(image));
                }
            }
        }
        let merge_pipeline = match merges.first() {
            Some(merge) => gpu.pipeline(Program::Compose, merge.image.format)?,
            None => vk::Pipeline::null(),
        };
        let mut layered = false;
        for step in steps {
            let layers = match step {
                Step::Draws(batch) => batch.layers.as_ref(),
                Step::Material(material) => material
                    .window
                    .as_ref()
                    .and_then(|window| window.layers.as_ref()),
                Step::Shapes { .. } | Step::TexQuads { .. } => None,
            };
            for image in layers.into_iter().flat_map(|layers| layers.iter()) {
                layered = true;
                if !self.keep.iter().any(|kept| Arc::ptr_eq(kept, image)) {
                    self.keep.push(Arc::clone(image));
                }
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
                    [Some(&frost.tile), Some(&frost.scratch)]
                }
            };
            let window = match step {
                Step::Material(MaterialStep {
                    window: Some(window),
                    ..
                }) => [Some(&window.image), Some(&window.look)],
                _ => [None, None],
            };
            for image in images.into_iter().chain(window).flatten() {
                if !self.keep.iter().any(|kept| Arc::ptr_eq(kept, image)) {
                    self.keep.push(Arc::clone(image));
                }
            }
        }
        let pipelines = |format: vk::Format| -> Result<Pipelines> {
            Ok(Pipelines {
                compose: gpu.pipeline(Program::Compose, format)?,
                compose_single: gpu.pipeline(Program::ComposeSingle, format)?,
                slice_simple: gpu.pipeline(Program::SliceSimple, format)?,
                slice_simple_opaque: gpu.pipeline(Program::SliceSimpleOpaque, format)?,
                slice_simple_batch: gpu.pipeline(Program::SliceSimpleBatch, format)?,
                slice_simple_batch_opaque: gpu.pipeline(Program::SliceSimpleBatchOpaque, format)?,
                glass: gpu.pipeline(Program::Glass, format)?,
                glass_flat: gpu.pipeline(Program::GlassFlat, format)?,
                glass_flat_opaque: gpu.pipeline(Program::GlassFlatOpaque, format)?,
                window_glass: gpu.pipeline(Program::WindowGlass, format)?,
                window_glass_opaque: gpu.pipeline(Program::WindowGlassOpaque, format)?,
                window_glass_flat: gpu.pipeline(Program::WindowGlassFlat, format)?,
                window_glass_flat_opaque: gpu.pipeline(Program::WindowGlassFlatOpaque, format)?,
                // Made when a frame first draws a window from its layers.
                compose_layered: match layered {
                    true => gpu.pipeline(Program::ComposeLayered, format)?,
                    false => vk::Pipeline::null(),
                },
                window_glass_layered: match layered {
                    true => gpu.pipeline(Program::WindowGlassLayered, format)?,
                    false => vk::Pipeline::null(),
                },
                shape: match shapes.is_empty() {
                    false => gpu.pipeline(Program::Shape, format)?,
                    true => vk::Pipeline::null(),
                },
                shape_rect: match shapes.is_empty() {
                    false => gpu.pipeline(Program::ShapeRect, format)?,
                    true => vk::Pipeline::null(),
                },
                shape_rect_opaque: match shapes.is_empty() {
                    false => gpu.pipeline(Program::ShapeRectOpaque, format)?,
                    true => vk::Pipeline::null(),
                },
                shape_simple: match shapes.is_empty() {
                    false => gpu.pipeline(Program::ShapeSimple, format)?,
                    true => vk::Pipeline::null(),
                },
                shape_simple_clipped: match shapes.is_empty() {
                    false => gpu.pipeline(Program::ShapeSimpleClipped, format)?,
                    true => vk::Pipeline::null(),
                },
                shape_path: match shapes.is_empty() {
                    false => gpu.pipeline(Program::ShapePath, format)?,
                    true => vk::Pipeline::null(),
                },
                shape_path_clipped: match shapes.is_empty() {
                    false => gpu.pipeline(Program::ShapePathClipped, format)?,
                    true => vk::Pipeline::null(),
                },
                direct_tex: match tex_quads.is_empty() {
                    false => gpu.pipeline(Program::DirectTex, format)?,
                    true => vk::Pipeline::null(),
                },
                direct_tex_image: match tex_quads.is_empty() {
                    false => gpu.pipeline(Program::DirectTexImage, format)?,
                    true => vk::Pipeline::null(),
                },
                direct_tex_glyph: match tex_quads.is_empty() {
                    false => gpu.pipeline(Program::DirectTexGlyph, format)?,
                    true => vk::Pipeline::null(),
                },
                direct_tex_blur: match tex_quads.is_empty() {
                    false => gpu.pipeline(Program::DirectTexBlur, format)?,
                    true => vk::Pipeline::null(),
                },
                direct_tex_blur_clipped: match tex_quads.is_empty() {
                    false => gpu.pipeline(Program::DirectTexBlurClipped, format)?,
                    true => vk::Pipeline::null(),
                },
            })
        };
        let target_pipelines = pipelines(target.format)?;
        let backdrop_pipelines = match backdrop {
            Some((image, _)) => Some(pipelines(image.format)?),
            None => None,
        };
        let fresh_frost = steps
            .iter()
            .any(|step| matches!(step, Step::Material(material) if material.fresh));
        if fresh_frost && !backdrop.map_or(target, |(image, _)| image).copyable {
            return Err("Stagecraft: materials on a target it cannot copy".into());
        }
        // The backdrop's old contents are never shown again: discarded.
        let backdrop_barrier = |release: bool| {
            let barrier = vk::ImageMemoryBarrier2::default()
                .image(backdrop.map_or(vk::Image::null(), |(image, _)| image.image))
                .subresource_range(color_range());
            match release {
                false => barrier
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                    .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE),
                true => barrier
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(gpu.family)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                    .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                    .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE),
            }
        };
        let foreign = vk::QUEUE_FAMILY_FOREIGN_EXT;
        // Sampled images stay GENERAL: ownership moves, the layout does not,
        // so the barriers carry no decompression.
        let sampled_barrier = |image: vk::Image, acquire: bool| {
            let barrier = vk::ImageMemoryBarrier2::default()
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .image(image)
                .subresource_range(color_range());
            if acquire {
                barrier
                    .src_queue_family_index(foreign)
                    .dst_queue_family_index(gpu.family)
                    .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
            } else {
                barrier
                    .src_queue_family_index(gpu.family)
                    .dst_queue_family_index(foreign)
                    .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            }
        };
        let target_acquire = if repair.is_some() {
            // The repair copy took it already.
            vk::ImageMemoryBarrier2::default()
                .old_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_access_mask(
                    vk::AccessFlags2::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                )
        } else if whole {
            // The target's old contents are replaced: no ownership to take,
            // nothing to keep.
            vk::ImageMemoryBarrier2::default()
                .old_layout(vk::ImageLayout::UNDEFINED)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
        } else {
            // Outside the area the target keeps what GLES or an earlier
            // submission left in it.
            vk::ImageMemoryBarrier2::default()
                .old_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(foreign)
                .dst_queue_family_index(gpu.family)
                .dst_access_mask(
                    vk::AccessFlags2::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                )
        }
        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
        .image(target.image)
        .subresource_range(color_range());
        let acquire: Vec<_> = self.keep[1..]
            .iter()
            .filter(|image| image.external)
            .map(|image| sampled_barrier(image.image, true))
            .chain(draws_target.then_some(target_acquire))
            .chain(backdrop.map(|_| backdrop_barrier(false)))
            .collect();
        let release: Vec<_> = self.keep[1..]
            .iter()
            .filter(|image| image.external)
            .map(|image| sampled_barrier(image.image, false))
            .chain(draws_target.then(|| {
                vk::ImageMemoryBarrier2::default()
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(gpu.family)
                    .dst_queue_family_index(foreign)
                    .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                    .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                    .image(target.image)
                    .subresource_range(color_range())
            }))
            .chain(backdrop.map(|_| backdrop_barrier(true)))
            .collect();
        let mut release = release;
        if let Some(repair) = &repair {
            release.push(
                vk::ImageMemoryBarrier2::default()
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(gpu.family)
                    .dst_queue_family_index(foreign)
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .image(repair.source.image)
                    .subresource_range(color_range()),
            );
            self.keep.push(Arc::clone(repair.source));
        }
        // Kept after the barriers above: it is drawn, not sampled.
        if let Some((image, _)) = backdrop {
            self.keep.push(Arc::clone(image));
        }
        let attachment = |into: &Image, load: vk::AttachmentLoadOp, clear_rgba: [f32; 4]| {
            [vk::RenderingAttachmentInfo::default()
                .image_view(into.view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(load)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue {
                    color: vk::ClearColorValue {
                        float32: clear_rgba,
                    },
                })]
        };
        // Renders into `into`'s `area` (the target's, or the backdrop's):
        // cleared at the start, loaded after a material's frost passes.
        let begin_with = |into: &Image,
                          area: vk::Rect2D,
                          load: vk::AttachmentLoadOp,
                          clear_rgba: [f32; 4]| {
            let color = attachment(into, load, clear_rgba);
            // SAFETY: recording; `into` is COLOR_ATTACHMENT_OPTIMAL.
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
        };
        let begin = |into: &Image, area: vk::Rect2D, load: vk::AttachmentLoadOp| {
            begin_with(into, area, load, [0.0; 4]);
        };
        // Binding 0, the client's look (binding 2) and, for a window over
        // its material, its frost (binding 1). The glass program reads
        // binding 0 only. A YCbCr image at binding 0 pushes into its
        // conversion's layout, whose binding 0 holds the sampler.
        let push_images =
            |image: &Image, nearest: bool, look: Option<&Image>, frost: Option<&Image>| {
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
                // SAFETY: recording; the images are retained by `keep`.
                unsafe {
                    gpu.push.cmd_push_descriptor_set(
                        command,
                        vk::PipelineBindPoint::GRAPHICS,
                        gpu.layout_for(image),
                        1,
                        &writes[..count],
                    )
                };
            };
        // Binding 3: a layered draw's further layers.
        let push_layers = |layers: &Layers, nearest: bool| {
            let infos: [vk::DescriptorImageInfo; LAYERS] = std::array::from_fn(|layer| {
                vk::DescriptorImageInfo::default()
                    .sampler(gpu.samplers[usize::from(!nearest)])
                    .image_view(layers[layer].view)
                    .image_layout(layers[layer].sampled_layout)
            });
            let writes = [vk::WriteDescriptorSet::default()
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&infos)];
            // SAFETY: recording; the images are retained by `keep`.
            unsafe {
                gpu.push.cmd_push_descriptor_set(
                    command,
                    vk::PipelineBindPoint::GRAPHICS,
                    gpu.layout,
                    1,
                    &writes,
                )
            };
        };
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
            let timing = self.gpu.timing.is_some();
            let queries = self.queries;
            // Kinds of the parts stamped so far; the first stamp starts.
            let kinds = std::cell::RefCell::new(Vec::<u8>::new());
            let started = std::cell::Cell::new(false);
            let stamp = |kind: Option<u8>| {
                let mut kinds = kinds.borrow_mut();
                let next = kinds.len() as u32 + u32::from(started.get());
                if !timing || next >= gpu_timing::SLOTS {
                    return;
                }
                d.cmd_write_timestamp2(
                    command,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    queries,
                    next,
                );
                match kind {
                    Some(kind) => kinds.push(kind),
                    None => started.set(true),
                }
            };
            if timing {
                d.cmd_reset_query_pool(command, queries, 0, gpu_timing::SLOTS);
            }
            stamp(None);
            if let Some(repair) = &repair {
                // Earlier submissions on this queue wrote the source and may
                // still read the target: the copy waits for both. Both stay
                // GENERAL, so nothing decompresses.
                let acquire = |image: vk::Image, access: vk::AccessFlags2| {
                    vk::ImageMemoryBarrier2::default()
                        .old_layout(vk::ImageLayout::GENERAL)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_queue_family_index(foreign)
                        .dst_queue_family_index(gpu.family)
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                        .dst_access_mask(access)
                        .image(image)
                        .subresource_range(color_range())
                };
                let to_copy = [
                    acquire(repair.source.image, vk::AccessFlags2::TRANSFER_READ),
                    acquire(target.image, vk::AccessFlags2::TRANSFER_WRITE),
                ];
                d.cmd_pipeline_barrier2(
                    command,
                    &vk::DependencyInfo::default().image_memory_barriers(&to_copy),
                );
                d.cmd_copy_image(
                    command,
                    repair.source.image,
                    vk::ImageLayout::GENERAL,
                    target.image,
                    vk::ImageLayout::GENERAL,
                    &repair_regions,
                );
                stamp(Some(gpu_timing::REPAIR));
            }
            if !uploads.is_empty() {
                // Earlier submissions on this queue may still sample or
                // write the image: the copy waits for both.
                let to_copy: Vec<_> = uploads
                    .iter()
                    .map(|upload| {
                        let barrier = vk::ImageMemoryBarrier2::default()
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                            .image(upload.image.image)
                            .subresource_range(color_range());
                        if upload.fresh {
                            barrier.old_layout(vk::ImageLayout::UNDEFINED)
                        } else {
                            barrier
                                .old_layout(vk::ImageLayout::GENERAL)
                                .src_stage_mask(
                                    vk::PipelineStageFlags2::FRAGMENT_SHADER
                                        | vk::PipelineStageFlags2::COPY,
                                )
                                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                        }
                    })
                    .collect();
                d.cmd_pipeline_barrier2(
                    command,
                    &vk::DependencyInfo::default().image_memory_barriers(&to_copy),
                );
                for (upload, &(offset, _)) in uploads.iter().zip(&copies) {
                    let (width, height) = upload.image.size;
                    d.cmd_copy_buffer_to_image(
                        command,
                        self.staging,
                        upload.image.image,
                        vk::ImageLayout::GENERAL,
                        &[vk::BufferImageCopy::default()
                            .buffer_offset(offset)
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D {
                                width,
                                height,
                                depth: 1,
                            })],
                    );
                }
                let to_sample: Vec<_> = uploads
                    .iter()
                    .map(|upload| {
                        vk::ImageMemoryBarrier2::default()
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .src_stage_mask(vk::PipelineStageFlags2::COPY)
                            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                            .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                            .image(upload.image.image)
                            .subresource_range(color_range())
                    })
                    .collect();
                d.cmd_pipeline_barrier2(
                    command,
                    &vk::DependencyInfo::default().image_memory_barriers(&to_sample),
                );
            }
            // With the engine on this queue, its slice passes precede this
            // submission and leave each slice SHADER_READ_ONLY_OPTIMAL, the
            // layout the composer samples it in: one barrier makes their
            // writes, and the layout transitions whatever stage Impeller
            // ended them in, visible to sampling.
            let slices_written = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)];
            let memory: &[vk::MemoryBarrier2] = &slices_written;
            d.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default()
                    .memory_barriers(memory)
                    .image_memory_barriers(&acquire),
            );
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
            stamp(Some(gpu_timing::UPLOADS));
            if !merges.is_empty() {
                record_merges(d, command, merges, merge_pipeline, &push_images);
            }
            stamp(Some(gpu_timing::MERGES));
            stamp(Some(gpu_timing::CLEAR));
            let instances = std::cell::Cell::new(0u32);
            // The bound pipeline; null when unknown.
            let pipeline = std::cell::Cell::new(vk::Pipeline::null());
            let use_pipeline = |wanted: vk::Pipeline| {
                if pipeline.get() != wanted {
                    d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, wanted);
                    pipeline.set(wanted);
                }
            };
            // Push constants for glass, window glass, and zero-SSBO flat/slice
            // fast paths. All share the layout's VERTEX | FRAGMENT 128-byte range.
            let push_stages = vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
            let push_glass = |record: u32| {
                d.cmd_push_constants(command, gpu.layout, push_stages, 0, &record.to_ne_bytes());
            };
            let push_window_glass = |record: u32, draw: u32| {
                let mut bytes = [0u8; 8];
                bytes[..4].copy_from_slice(&record.to_ne_bytes());
                bytes[4..].copy_from_slice(&draw.to_ne_bytes());
                d.cmd_push_constants(command, gpu.layout, push_stages, 0, &bytes);
            };
            let push_slice_simple = |pass: &super::record::SliceSimplePass| {
                // SAFETY: `SliceSimplePass` is a `#[repr(C)]` struct of plain
                // `f32` fields with no padding bytes.
                let bytes = std::slice::from_raw_parts(
                    (pass as *const super::record::SliceSimplePass).cast::<u8>(),
                    std::mem::size_of::<super::record::SliceSimplePass>(),
                );
                d.cmd_push_constants(command, gpu.layout, push_stages, 0, bytes);
            };
            let push_glass_flat = |pass: &super::record::GlassFlatPass| {
                // SAFETY: `GlassFlatPass` is a `#[repr(C)]` struct of plain
                // `f32`/`u32` fields with no padding bytes.
                let bytes = std::slice::from_raw_parts(
                    (pass as *const super::record::GlassFlatPass).cast::<u8>(),
                    std::mem::size_of::<super::record::GlassFlatPass>(),
                );
                d.cmd_push_constants(command, gpu.layout, push_stages, 0, bytes);
            };
            let push_window_glass_flat = |pass: &super::record::WindowGlassFlatPass| {
                // SAFETY: `WindowGlassFlatPass` is a `#[repr(C)]` struct of
                // plain `f32`/`u32` fields with no padding bytes.
                let bytes = std::slice::from_raw_parts(
                    (pass as *const super::record::WindowGlassFlatPass).cast::<u8>(),
                    std::mem::size_of::<super::record::WindowGlassFlatPass>(),
                );
                d.cmd_push_constants(command, gpu.layout, push_stages, 0, bytes);
            };
            // Records `steps` into `into`'s `area` from draw `from` up, with
            // its format's `pipelines`; a material made again makes its
            // frost from `into` when `frosts`, else from the backdrop
            // before. When `draw_after_last_frost` is false (the backdrop
            // pass), stops as soon as every fresh frost is made instead of
            // reopening a LOAD pass to draw the final material into an
            // image nothing reads again.
            let run = |into: &Image,
                       area: vk::Rect2D,
                       pipelines: &Pipelines,
                       from: u32,
                       frosts: bool,
                       steps: &[Step],
                       draw_after_last_frost: bool|
             -> Result<()> {
                let &Pipelines {
                    compose,
                    compose_single,
                    slice_simple,
                    slice_simple_opaque,
                    slice_simple_batch,
                    slice_simple_batch_opaque,
                    glass,
                    glass_flat,
                    glass_flat_opaque,
                    window_glass,
                    window_glass_opaque,
                    window_glass_flat,
                    window_glass_flat_opaque,
                    compose_layered,
                    window_glass_layered,
                    shape,
                    shape_rect,
                    shape_rect_opaque,
                    shape_simple,
                    shape_simple_clipped,
                    shape_path,
                    shape_path_clipped,
                    direct_tex,
                    direct_tex_image,
                    direct_tex_glyph,
                    direct_tex_blur,
                    direct_tex_blur_clipped,
                } = pipelines;
                let area_rect = target_rect(area);
                // Skip the initial target clear when the very first step is a
                // cached-frost opaque glass or window that overwrites every
                // pixel of `area` with blending disabled.
                let first_overwrites = from == 0
                    && match steps.first() {
                        Some(Step::Material(m))
                            if (!m.fresh || m.frozen.is_some())
                                && m.visible.is_empty()
                                && m.window.is_some() =>
                        {
                            let window = m.window.as_ref().unwrap();
                            window.layers.is_none()
                                && window.image.ycbcr.is_none()
                                && draws[window.draw as usize]
                                    .window_glass_opaque_covers(
                                        &glasses[m.record as usize],
                                        window.opaque_surface,
                                        (width, height),
                                    )
                                    .into_iter()
                                    .flatten()
                                    .any(|c| super::record::pixels_contain(c, area_rect))
                        }
                        Some(Step::Material(m))
                            if (!m.fresh || m.frozen.is_some())
                                && m.visible.is_empty()
                                && m.window.is_none() =>
                        {
                            let g = &glasses[m.record as usize];
                            g.is_opaque_flat()
                                && (if g.is_plain_flat() {
                                    g.plain_flat_cover((width, height))
                                } else {
                                    g.flat_interior_rect_with_edges(clips, edges)
                                })
                                .is_some_and(|c| super::record::pixels_contain(c, area_rect))
                        }
                        Some(Step::Draws(batch))
                            if batch.layers.is_none()
                                && batch.image.ycbcr.is_none()
                                && batch.count == 1 =>
                        {
                            let d0 = &draws[batch.first as usize];
                            d0.is_simple_slice()
                                && d0.is_opaque_client()
                                && d0.opacity() >= 1.0 - 1e-4
                                && d0
                                    .opaque(None, (width, height))
                                    .into_iter()
                                    .flatten()
                                    .any(|c| super::record::pixels_contain(c, area_rect))
                        }
                        _ => false,
                    };
                let direct_ndc_rows: [[f32; 4]; 2] = if direct_ndc[0] == [0.0; 4] {
                    [
                        [2.0 / width as f32, 0.0, -1.0, 0.0],
                        [0.0, -2.0 / height as f32, 1.0, 0.0],
                    ]
                } else {
                    direct_ndc
                };
                // Fold leading fullscreen unclipped solid rects directly into
                // hardware AttachmentLoadOp::CLEAR on the CPU, eliminating
                // redundant 2.6M-pixel fills on Home, App Drawer, Shade, and Recents.
                let clear_fold: Option<(u32, [f32; 4])> = if from == 0 && !first_overwrites {
                    if let Some(Step::Shapes { first, count }) = steps.first() {
                        let w = width as f32;
                        let h = height as f32;
                        let r0 = direct_ndc_rows[0];
                        let r1 = direct_ndc_rows[1];
                        let axis_aligned =
                            (r0[1] == 0.0 && r1[0] == 0.0) || (r0[0] == 0.0 && r1[1] == 0.0);
                        if axis_aligned {
                            let to_t = |x: f32, y: f32| {
                                let nx = r0[0] * x + r0[1] * y + r0[2];
                                let ny = r1[0] * x + r1[1] * y + r1[2];
                                ((nx + 1.0) * 0.5 * w, (1.0 - ny) * 0.5 * h)
                            };
                            let mut rgba = [0.0f32; 4];
                            let mut folded_end = *first;
                            let mut folded_any = false;
                            for idx in *first..*first + *count {
                                let s = &shapes[idx as usize];
                                if s.quad == [0.0; 4] {
                                    folded_end = idx + 1;
                                    continue;
                                }
                                if s.flags != [super::record::SHAPE_KIND_RRECT, 0, 0, 0]
                                    || s.params0[0] > 0.0
                                    || s.radii_top != [0.0; 4]
                                    || s.radii_bottom != [0.0; 4]
                                {
                                    break;
                                }
                                let ql = s.quad[0].max(s.rect[0]);
                                let qt = s.quad[1].max(s.rect[1]);
                                let qr = s.quad[2].min(s.rect[2]);
                                let qb = s.quad[3].min(s.rect[3]);
                                if qr <= ql || qb <= qt {
                                    break;
                                }
                                let c0 = to_t(ql, qt);
                                let c1 = to_t(qr, qb);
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
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((_, rgba)) = clear_fold {
                    begin_with(into, area, vk::AttachmentLoadOp::CLEAR, rgba);
                } else {
                    begin(
                        into,
                        area,
                        if first_overwrites {
                            vk::AttachmentLoadOp::DONT_CARE
                        } else {
                            vk::AttachmentLoadOp::CLEAR
                        },
                    );
                }
                let skip_shapes_before = clear_fold.map(|(end, _)| end);
                let mut pass_area = area;
                let mut rendering = true;
                pipeline.set(vk::Pipeline::null());
                let mut bound: Option<(vk::ImageView, bool, vk::ImageView)> = None;
                // A transparent overlay draws from draw `from` up: whatever lies
                // below, materials included, shows on another plane. Materials
                // count from the cover's batch on.
                let mut reached = from == 0;
                let mut frost_done = vec![false; steps.len()];
                let scene_from_target: Option<[[f32; 4]; 3]> = {
                    let d00 = direct_ndc_rows[0][0];
                    let d01 = direct_ndc_rows[0][1];
                    let d02 = direct_ndc_rows[0][2];
                    let d10 = direct_ndc_rows[1][0];
                    let d11 = direct_ndc_rows[1][1];
                    let d12 = direct_ndc_rows[1][2];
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
                let direct_target_bounds = |quad: [f32; 4]| -> [i32; 4] {
                    let pt = |x: f32, y: f32| -> (f32, f32) {
                        let nx = direct_ndc_rows[0][0] * x + direct_ndc_rows[0][1] * y + direct_ndc_rows[0][2];
                        let ny = direct_ndc_rows[1][0] * x + direct_ndc_rows[1][1] * y + direct_ndc_rows[1][2];
                        ((nx + 1.0) * width as f32 * 0.5, (1.0 - ny) * height as f32 * 0.5)
                    };
                    let c0 = pt(quad[0], quad[1]);
                    let c1 = pt(quad[2], quad[1]);
                    let c2 = pt(quad[0], quad[3]);
                    let c3 = pt(quad[2], quad[3]);
                    let l = c0.0.min(c1.0).min(c2.0).min(c3.0);
                    let t = c0.1.min(c1.1).min(c2.1).min(c3.1);
                    let r = c0.0.max(c1.0).max(c2.0).max(c3.0);
                    let b = c0.1.max(c1.1).max(c2.1).max(c3.1);
                    [l.floor() as i32, t.floor() as i32, r.ceil() as i32, b.ceil() as i32]
                };
                let push_step_bounds = |step: &Step, written: &mut Vec<[i32; 4]>| match step {
                    Step::Draws(batch) => {
                        let first = batch.first.max(from);
                        for index in first..batch.first + batch.count {
                            written.push(draws[index as usize].bounds((width, height)));
                        }
                    }
                    Step::Shapes { first, count } => {
                        for index in *first..*first + *count {
                            written.push(direct_target_bounds(shapes[index as usize].quad));
                        }
                    }
                    Step::TexQuads { first, count, .. } => {
                        for index in *first..*first + *count {
                            written.push(direct_target_bounds(tex_quads[index as usize].quad));
                        }
                    }
                    Step::Material(m) => {
                        if glasses[m.record as usize].is_anchor() {
                            return;
                        }
                        if !m.visible.is_empty() {
                            written.extend(m.visible.iter().copied());
                        } else if let Some(w) = &m.window {
                            written.push(draws[w.draw as usize].bounds((width, height)));
                        } else {
                            written.push(glasses[m.record as usize].output_bounds((width, height)));
                        }
                    }
                };
                // Conservative union bounds for a render pass segment starting
                // at `start` up to (not including) the next un-done frost break.
                // Draw bounds are padded by 1 pixel so sub-pixel edges are
                // never clipped by the scoped renderArea/scissor.
                let segment_area = |start: usize, frost_done: &[bool]| -> vk::Rect2D {
                    let mut union: Option<[i32; 4]> = None;
                    let mut include = |b: [i32; 4]| {
                        union = Some(match union {
                            Some([l, t, r, bot]) => [
                                l.min(b[0]),
                                t.min(b[1]),
                                r.max(b[2]),
                                bot.max(b[3]),
                            ],
                            None => b,
                        });
                    };
                    let mut seg_reached = from == 0
                        || steps[..start].iter().any(|s| {
                            matches!(s, Step::Draws(batch) if batch.first + batch.count >= from)
                        });
                    for (idx, s) in steps.iter().enumerate().skip(start) {
                        if let Step::Draws(batch) = s {
                            seg_reached |= batch.first + batch.count >= from;
                        }
                        if let Step::Material(m) = s
                            && m.fresh
                            && frosts
                            && m.frozen.is_none()
                            && !frost_done[idx]
                        {
                            break;
                        }
                        match s {
                            Step::Draws(batch) => {
                                if batch.first + batch.count <= from {
                                    continue;
                                }
                                let first = batch.first.max(from);
                                for index in first..batch.first + batch.count {
                                    let [l, t, r, b] =
                                        draws[index as usize].bounds((width, height));
                                    include([
                                        l.saturating_sub(1),
                                        t.saturating_sub(1),
                                        r.saturating_add(1),
                                        b.saturating_add(1),
                                    ]);
                                }
                            }
                            Step::Shapes { first, count } if seg_reached => {
                                for index in *first..*first + *count {
                                    let [l, t, r, b] =
                                        direct_target_bounds(shapes[index as usize].quad);
                                    include([
                                        l.saturating_sub(1),
                                        t.saturating_sub(1),
                                        r.saturating_add(1),
                                        b.saturating_add(1),
                                    ]);
                                }
                            }
                            Step::TexQuads { first, count, .. } if seg_reached => {
                                for index in *first..*first + *count {
                                    let [l, t, r, b] =
                                        direct_target_bounds(tex_quads[index as usize].quad);
                                    include([
                                        l.saturating_sub(1),
                                        t.saturating_sub(1),
                                        r.saturating_add(1),
                                        b.saturating_add(1),
                                    ]);
                                }
                            }
                            Step::Material(m) if seg_reached => {
                                if !m.visible.is_empty() {
                                    for &vis in &m.visible {
                                        include(vis);
                                    }
                                } else {
                                    include(glasses[m.record as usize].output_bounds((width, height)));
                                    if let Some(w) = &m.window {
                                        let [l, t, r, b] =
                                            draws[w.draw as usize].bounds((width, height));
                                        include([
                                            l.saturating_sub(1),
                                            t.saturating_sub(1),
                                            r.saturating_add(1),
                                            b.saturating_add(1),
                                        ]);
                                    }
                                }
                            }
                            Step::Shapes { .. }
                            | Step::TexQuads { .. }
                            | Step::Material(_) => {}
                        }
                    }
                    match union {
                        Some(bounds) => intersect_rect(rect(bounds), area),
                        None => vk::Rect2D::default(),
                    }
                };
                let draw_standalone_glass = |record: u32,
                                             image: &Image,
                                             vis_areas: &[vk::Rect2D],
                                             restore_area: vk::Rect2D,
                                             opaque_frost: bool| {
                    let g = &glasses[record as usize];
                    let glass_bounds = rect(g.clipped_output_bounds(clips, (width, height)));
                    if empty(glass_bounds) || vis_areas.is_empty() {
                        return;
                    }
                    let flat_pipeline = if opaque_frost && g.is_opaque_flat() {
                        glass_flat_opaque
                    } else {
                        glass_flat
                    };
                    let plain_flat = g.is_plain_flat();
                    let flat_interior = (!plain_flat)
                        .then(|| g.flat_interior_rect_with_edges(clips, edges).map(rect))
                        .flatten();
                    let flat_pass = (plain_flat || flat_interior.is_some()).then(|| {
                        let mut fp = g.flat_pass();
                        if let Some(&ov) = flat_overlays.get(record as usize)
                            && ov[3] > 0.0
                        {
                            fp.overlay = ov;
                        }
                        fp
                    });
                    let mut flat_rects: Vec<vk::Rect2D> = Vec::new();
                    let mut glass_rects: Vec<vk::Rect2D> = Vec::new();
                    for &area_i in vis_areas {
                        let clipped = intersect_rect(glass_bounds, area_i);
                        if empty(clipped) {
                            continue;
                        }
                        if plain_flat {
                            flat_rects.push(clipped);
                        } else if let Some(interior_vk) = flat_interior {
                            let outer = clipped;
                            let inner = intersect_rect(interior_vk, outer);
                            if inner == outer {
                                flat_rects.push(inner);
                            } else if (inner.extent.width as u64) * (inner.extent.height as u64)
                                >= 32 * 32
                            {
                                flat_rects.push(inner);
                                let ox0 = outer.offset.x;
                                let oy0 = outer.offset.y;
                                let ox1 = ox0 + outer.extent.width as i32;
                                let oy1 = oy0 + outer.extent.height as i32;
                                let ix0 = inner.offset.x;
                                let iy0 = inner.offset.y;
                                let ix1 = ix0 + inner.extent.width as i32;
                                let iy1 = iy0 + inner.extent.height as i32;
                                for strip in [
                                    memory_rect([ox0, oy0, ox1, iy0]),
                                    memory_rect([ox0, iy1, ox1, oy1]),
                                    memory_rect([ox0, iy0, ix0, iy1]),
                                    memory_rect([ix1, iy0, ox1, iy1]),
                                ] {
                                    if !empty(strip) {
                                        glass_rects.push(strip);
                                    }
                                }
                            } else {
                                glass_rects.push(clipped);
                            }
                        } else {
                            glass_rects.push(clipped);
                        }
                    }
                    if flat_rects.is_empty() && glass_rects.is_empty() {
                        return;
                    }
                    push_images(image, false, None, None);
                    if !flat_rects.is_empty() {
                        use_pipeline(flat_pipeline);
                        push_glass_flat(flat_pass.as_ref().unwrap());
                        for r in flat_rects {
                            d.cmd_set_scissor(command, 0, &[r]);
                            d.cmd_draw(command, 4, 1, 0, record);
                        }
                    }
                    if !glass_rects.is_empty() {
                        push_glass(record);
                        use_pipeline(glass);
                        for r in glass_rects {
                            d.cmd_set_scissor(command, 0, &[r]);
                            d.cmd_draw(command, 4, 1, 0, record);
                        }
                    }
                    d.cmd_set_scissor(command, 0, &[restore_area]);
                    stamp(Some(gpu_timing::GLASS));
                };
                let draw_batch = |batch: &Batch,
                                  cur_area: vk::Rect2D,
                                  bound: &mut Option<(vk::ImageView, bool, vk::ImageView)>|
                 -> Result<()> {
                    let first = batch.first.max(from);
                    let count = batch.first + batch.count - first;
                    let key = (batch.image.view, batch.nearest, batch.look.view);
                    if let Some(layers) = &batch.layers {
                        use_pipeline(compose_layered);
                        push_images(&batch.image, batch.nearest, Some(&batch.look), None);
                        push_layers(layers, batch.nearest);
                        *bound = Some(key);
                    } else {
                        if count == 1 {
                            match batch.image.ycbcr {
                                Some(_) => {
                                    use_pipeline(gpu.pipeline_for(
                                        Program::ComposeSingle,
                                        into.format,
                                        &batch.image,
                                    )?);
                                    push_glass(first);
                                }
                                None if draws[first as usize].is_simple_slice() => {
                                    let d0 = &draws[first as usize];
                                    let pass = d0.slice_simple_pass();
                                    use_pipeline(
                                        if d0.is_opaque_client() && pass.opacity >= 1.0 - 1e-4 {
                                            slice_simple_opaque
                                        } else {
                                            slice_simple
                                        },
                                    );
                                    push_slice_simple(&pass);
                                }
                                None => {
                                    let d0 = &draws[first as usize];
                                    if let Some((interior, pass)) = d0.simple_interior_rect(
                                        clips,
                                        scene_from_target.as_ref(),
                                        (width, height),
                                    ) {
                                        let outer = intersect_rect(
                                            rect(d0.bounds((width, height))),
                                            cur_area,
                                        );
                                        let inner = intersect_rect(rect(interior), outer);
                                        if !empty(inner)
                                            && (inner == outer
                                                || (inner.extent.width as u64)
                                                    * (inner.extent.height as u64)
                                                    >= 32 * 32)
                                        {
                                            if *bound != Some(key) {
                                                push_images(
                                                    &batch.image,
                                                    batch.nearest,
                                                    Some(&batch.look),
                                                    None,
                                                );
                                                *bound = Some(key);
                                            }
                                            use_pipeline(
                                                if d0.is_opaque_client()
                                                    && pass.opacity >= 1.0 - 1e-4
                                                {
                                                    slice_simple_opaque
                                                } else {
                                                    slice_simple
                                                },
                                            );
                                            push_slice_simple(&pass);
                                            d.cmd_set_scissor(command, 0, &[inner]);
                                            d.cmd_draw(command, 4, 1, 0, first);
                                            if inner != outer {
                                                let ox0 = outer.offset.x;
                                                let oy0 = outer.offset.y;
                                                let ox1 = ox0 + outer.extent.width as i32;
                                                let oy1 = oy0 + outer.extent.height as i32;
                                                let ix0 = inner.offset.x;
                                                let iy0 = inner.offset.y;
                                                let ix1 = ix0 + inner.extent.width as i32;
                                                let iy1 = iy0 + inner.extent.height as i32;
                                                let strips = [
                                                    memory_rect([ox0, oy0, ox1, iy0]),
                                                    memory_rect([ox0, iy1, ox1, oy1]),
                                                    memory_rect([ox0, iy0, ix0, iy1]),
                                                    memory_rect([ix1, iy0, ox1, iy1]),
                                                ];
                                                let mut pushed = false;
                                                for strip in strips {
                                                    if !empty(strip) {
                                                        if !pushed {
                                                            push_glass(first);
                                                            use_pipeline(compose_single);
                                                            pushed = true;
                                                        }
                                                        d.cmd_set_scissor(command, 0, &[strip]);
                                                        d.cmd_draw(command, 4, 1, 0, first);
                                                    }
                                                }
                                            }
                                            d.cmd_set_scissor(command, 0, &[cur_area]);
                                            instances.set(instances.get() + 1);
                                            stamp(Some(match d0.kind() {
                                                super::record::KIND_SLICE if batch.nearest => {
                                                    gpu_timing::DRAWS
                                                }
                                                super::record::KIND_SLICE => {
                                                    gpu_timing::DRAWS_PLACED
                                                }
                                                super::record::KIND_TEXTURE => {
                                                    gpu_timing::DRAWS_TEXTURE
                                                }
                                                _ => gpu_timing::DRAWS_WINDOW,
                                            }));
                                            return Ok(());
                                        }
                                    }
                                    use_pipeline(compose_single);
                                    push_glass(first);
                                }
                            }
                        } else {
                            use_pipeline(match batch.image.ycbcr {
                                Some(_) => gpu.pipeline_for(
                                    Program::Compose,
                                    into.format,
                                    &batch.image,
                                )?,
                                None if (first..first + count)
                                    .all(|i| draws[i as usize].is_simple_slice()) =>
                                {
                                    if (first..first + count).all(|i| {
                                        let di = &draws[i as usize];
                                        di.is_opaque_client() && di.opacity() >= 1.0 - 1e-4
                                    }) {
                                        slice_simple_batch_opaque
                                    } else {
                                        slice_simple_batch
                                    }
                                }
                                None => compose,
                            });
                        }
                        if *bound != Some(key) {
                            push_images(&batch.image, batch.nearest, Some(&batch.look), None);
                            *bound = Some(key);
                        }
                    }
                    d.cmd_draw(command, 4, count, 0, first);
                    instances.set(instances.get() + count);
                    stamp(Some(match draws[first as usize].kind() {
                        super::record::KIND_SLICE if batch.nearest => gpu_timing::DRAWS,
                        super::record::KIND_SLICE => gpu_timing::DRAWS_PLACED,
                        super::record::KIND_TEXTURE => gpu_timing::DRAWS_TEXTURE,
                        _ => gpu_timing::DRAWS_WINDOW,
                    }));
                    Ok(())
                };
                let batch_overlaps = |batch: &Batch, region: [i32; 4]| -> bool {
                    if batch.first + batch.count <= from {
                        return false;
                    }
                    let first = batch.first.max(from);
                    (first..batch.first + batch.count).any(|index| {
                        let [l, t, r, b] = draws[index as usize].bounds((width, height));
                        super::record::pixels_overlap(
                            [
                                l.saturating_sub(1),
                                t.saturating_sub(1),
                                r.saturating_add(1),
                                b.saturating_add(1),
                            ],
                            region,
                        )
                    })
                };
                let int_edge = |v: f32| (v - v.round()).abs() <= 1e-3;
                let scene_is_axis_aligned =
                    direct_ndc_rows[0][1] == 0.0 && direct_ndc_rows[1][0] == 0.0;
                let to_px_x = |sx: f32| {
                    (direct_ndc_rows[0][0] * sx + direct_ndc_rows[0][2] + 1.0) * width as f32 * 0.5
                };
                let to_px_y = |sy: f32| {
                    (1.0 - (direct_ndc_rows[1][1] * sy + direct_ndc_rows[1][2]))
                        * height as f32
                        * 0.5
                };
                let shape_pipe = |s: &super::record::Shape| -> vk::Pipeline {
                    match (s.flags[0], s.flags[1], s.flags[2] > 0) {
                        (super::record::SHAPE_KIND_RRECT, 0, false) => {
                            if scene_is_axis_aligned
                                && s.params0[0] <= 0.0
                                && s.radii_top == [0.0; 4]
                                && s.radii_bottom == [0.0; 4]
                                && s.quad[2] > s.quad[0]
                                && s.quad[3] > s.quad[1]
                            {
                                let cl = s.quad[0].max(s.rect[0]);
                                let ct = s.quad[1].max(s.rect[1]);
                                let cr = s.quad[2].min(s.rect[2]);
                                let cb = s.quad[3].min(s.rect[3]);
                                if cr > cl && cb > ct {
                                    let pl = to_px_x(cl);
                                    let pr = to_px_x(cr);
                                    let pt = to_px_y(ct);
                                    let pb = to_px_y(cb);
                                    if int_edge(pl) && int_edge(pt) && int_edge(pr) && int_edge(pb)
                                    {
                                        if s.color[3] * s.params0[3] >= 1.0 - 1e-4 {
                                            return shape_rect_opaque;
                                        }
                                        return shape_rect;
                                    }
                                }
                            }
                            shape_simple
                        }
                        (super::record::SHAPE_KIND_RRECT, 1, false)
                            if clips
                                .get(s.aux[0] as usize)
                                .is_some_and(super::record::ClipRecord::is_axis_aligned_rrect) =>
                        {
                            shape_simple_clipped
                        }
                        (super::record::SHAPE_KIND_PATH, 0, _) => shape_path,
                        (super::record::SHAPE_KIND_PATH, _, _) => shape_path_clipped,
                        _ => shape,
                    }
                };
                let tex_pipe = |tq: &super::record::TexQuad| -> vk::Pipeline {
                    let mode = tq.flags[0];
                    let clipped = tq.flags[1] > 0;
                    match (mode, clipped) {
                        (3, false) => direct_tex_blur,
                        (3, true) => direct_tex_blur_clipped,
                        (0, false) => {
                            if scene_is_axis_aligned
                                && int_edge(to_px_x(tq.quad[0]))
                                && int_edge(to_px_y(tq.quad[1]))
                                && int_edge(to_px_x(tq.quad[2]))
                                && int_edge(to_px_y(tq.quad[3]))
                            {
                                direct_tex_image
                            } else {
                                direct_tex
                            }
                        }
                        (1 | 2, false) => direct_tex_glyph,
                        _ => direct_tex,
                    }
                };
                let draw_shapes_step = |first: u32, count: u32| {
                    if count == 0 {
                        return;
                    }
                    let bytes = std::slice::from_raw_parts(
                        direct_ndc_rows.as_ptr().cast::<u8>(),
                        std::mem::size_of::<[[f32; 4]; 2]>(),
                    );
                    d.cmd_push_constants(command, gpu.layout, push_stages, 0, bytes);
                    let end = first + count;
                    let mut cur = first;
                    let is_skipped = |idx: u32| {
                        skip_shapes_before.is_some_and(|cut| idx < cut)
                            || shapes[idx as usize].quad == [0.0; 4]
                    };
                    while cur < end {
                        if is_skipped(cur) {
                            cur += 1;
                            continue;
                        }
                        let pipe = shape_pipe(&shapes[cur as usize]);
                        let mut run_end = cur + 1;
                        while run_end < end
                            && !is_skipped(run_end)
                            && shape_pipe(&shapes[run_end as usize]) == pipe
                        {
                            run_end += 1;
                        }
                        use_pipeline(pipe);
                        let run_count = run_end - cur;
                        d.cmd_draw(command, 4, run_count, 0, cur);
                        instances.set(instances.get() + run_count);
                        cur = run_end;
                    }
                    stamp(Some(gpu_timing::DRAWS));
                };
                let draw_tex_quads_step = |image: &Image,
                                           nearest: bool,
                                           first: u32,
                                           count: u32,
                                           bound: &mut Option<(vk::ImageView, bool, vk::ImageView)>| {
                    if count == 0 {
                        return;
                    }
                    *bound = None;
                    let bytes = std::slice::from_raw_parts(
                        direct_ndc_rows.as_ptr().cast::<u8>(),
                        std::mem::size_of::<[[f32; 4]; 2]>(),
                    );
                    d.cmd_push_constants(command, gpu.layout, push_stages, 0, bytes);
                    let end = first + count;
                    let mut cur = first;
                    let mut pushed_nearest: Option<bool> = None;
                    while cur < end {
                        let pipe = tex_pipe(&tex_quads[cur as usize]);
                        let mut run_end = cur + 1;
                        while run_end < end && tex_pipe(&tex_quads[run_end as usize]) == pipe {
                            run_end += 1;
                        }
                        // Blurred text shadows use bilinear tap-pairing, so always
                        // sample the glyph atlas with linear filtering there.
                        let run_nearest =
                            nearest && pipe != direct_tex_blur && pipe != direct_tex_blur_clipped;
                        if pushed_nearest != Some(run_nearest) {
                            push_images(image, run_nearest, None, None);
                            pushed_nearest = Some(run_nearest);
                        }
                        use_pipeline(pipe);
                        let run_count = run_end - cur;
                        d.cmd_draw(command, 4, run_count, 0, cur);
                        instances.set(instances.get() + run_count);
                        cur = run_end;
                    }
                    stamp(Some(gpu_timing::DRAWS));
                };
                let shapes_overlap = |first: u32, count: u32, region: [i32; 4]| -> bool {
                    (first..first + count).any(|index| {
                        let q = shapes[index as usize].quad;
                        if q == [0.0; 4] {
                            return false;
                        }
                        let [l, t, r, b] = direct_target_bounds(q);
                        super::record::pixels_overlap(
                            [
                                l.saturating_sub(1),
                                t.saturating_sub(1),
                                r.saturating_add(1),
                                b.saturating_add(1),
                            ],
                            region,
                        )
                    })
                };
                let tex_quads_overlap = |first: u32, count: u32, region: [i32; 4]| -> bool {
                    (first..first + count).any(|index| {
                        let q = tex_quads[index as usize].quad;
                        if q == [0.0; 4] {
                            return false;
                        }
                        let [l, t, r, b] = direct_target_bounds(q);
                        super::record::pixels_overlap(
                            [
                                l.saturating_sub(1),
                                t.saturating_sub(1),
                                r.saturating_add(1),
                                b.saturating_add(1),
                            ],
                            region,
                        )
                    })
                };
                let mut skip_until = 0usize;
                for (step_index, step) in steps.iter().enumerate() {
                    if let Step::Draws(batch) = step {
                        reached |= batch.first + batch.count >= from;
                    }
                    if step_index < skip_until {
                        continue;
                    }
                    match step {
                        Step::Draws(batch) if batch.first + batch.count <= from => continue,
                        Step::Material(_) | Step::Shapes { .. } | Step::TexQuads { .. }
                            if !reached =>
                        {
                            continue;
                        }
                        _ => {}
                    }
                    match step {
                        Step::Draws(batch) => {
                            if !rendering {
                                continue;
                            }
                            draw_batch(batch, pass_area, &mut bound)?;
                        }
                        Step::Shapes { first, count } => {
                            if !rendering {
                                continue;
                            }
                            draw_shapes_step(*first, *count);
                        }
                        Step::TexQuads {
                            image,
                            nearest,
                            first,
                            count,
                            ..
                        } => {
                            if !rendering {
                                continue;
                            }
                            draw_tex_quads_step(image, *nearest, *first, *count, &mut bound);
                        }
                        Step::Material(MaterialStep {
                            frozen: Some((image, _)),
                            record,
                            visible,
                            ..
                        }) => {
                            if !rendering {
                                continue;
                            }
                            bound = None;
                            if visible.is_empty() {
                                draw_standalone_glass(*record, image, &[pass_area], pass_area, false);
                            } else {
                                let mut frozen_vis = Vec::with_capacity(visible.len());
                                for &vis in visible {
                                    let mat_area = intersect_rect(rect(vis), pass_area);
                                    if !empty(mat_area) {
                                        frozen_vis.push(mat_area);
                                    }
                                }
                                draw_standalone_glass(*record, image, &frozen_vis, pass_area, false);
                            }
                        }
                        Step::Material(material) => {
                            let Some(frost) = &material.frost else {
                                unreachable!("checked above");
                            };
                            if material.fresh && frosts && !frost_done[step_index] {
                                if rendering {
                                    d.cmd_end_rendering(command);
                                    rendering = false;
                                }
                                let mut batch: Vec<(&Frost, &FrostPlan)> =
                                    vec![(frost, &material.plan)];
                                frost_done[step_index] = true;
                                // Batch any later fresh frosts whose read region
                                // is untouched by intervening draws or materials,
                                // sharing one target transition and merged barriers.
                                let mut written = Vec::new();
                                push_step_bounds(step, &mut written);
                                for (later_index, later) in
                                    steps.iter().enumerate().skip(step_index + 1)
                                {
                                    if let Step::Material(other) = later
                                        && other.fresh
                                        && other.frozen.is_none()
                                        && !frost_done[later_index]
                                        && !written.iter().any(|&w| {
                                            super::record::pixels_overlap(w, other.plan.region)
                                        })
                                    {
                                        let Some(other_frost) = &other.frost else {
                                            unreachable!("checked above");
                                        };
                                        batch.push((other_frost, &other.plan));
                                        frost_done[later_index] = true;
                                    }
                                    push_step_bounds(later, &mut written);
                                }
                                material::record_batch(&gpu, command, into, &batch)?;
                                stamp(Some(gpu_timing::FROST));
                                // The frost passes bound the downsample/blur pipelines.
                                pipeline.set(vk::Pipeline::null());
                                if !draw_after_last_frost
                                    && !steps.iter().enumerate().skip(step_index + 1).any(
                                        |(idx, later)| {
                                            matches!(
                                                later,
                                                Step::Material(other)
                                                    if other.fresh
                                                        && other.frozen.is_none()
                                                        && !frost_done[idx]
                                            )
                                        },
                                    )
                                {
                                    break;
                                }
                                // Scope the resumed pass to the union of steps
                                // drawn before the next frost break, avoiding
                                // tile loads/stores on untouched areas. If the
                                // first step is an opaque flat glass that covers
                                // the whole pass area on the main target, skip
                                // the tile preload with DONT_CARE. If its flat
                                // interior covers most of the pass area (e.g. a
                                // full-screen shade with rounded bottom corners
                                // or edge bevels), run a 32x16 tile-aligned
                                // DONT_CARE interior pass and tiny LOAD passes
                                // on the disjoint border strips.
                                let load_area = segment_area(step_index, &frost_done);
                                if !empty(load_area) {
                                    let load_rect = target_rect(load_area);
                                    let seg_end = steps
                                        .iter()
                                        .enumerate()
                                        .skip(step_index + 1)
                                        .find_map(|(idx, later)| {
                                            matches!(
                                                later,
                                                Step::Material(other)
                                                    if other.fresh
                                                        && other.frozen.is_none()
                                                        && !frost_done[idx]
                                            )
                                            .then_some(idx)
                                        })
                                        .unwrap_or(steps.len());
                                    let g = &glasses[material.record as usize];
                                    let flat_interior = (from == 0
                                        && material.window.is_none()
                                        && g.is_opaque_flat())
                                    .then(|| {
                                        if g.is_plain_flat() {
                                            g.plain_flat_cover((width, height))
                                        } else {
                                            g.flat_interior_rect_with_edges(clips, edges)
                                        }
                                    })
                                    .flatten();
                                    let opaque_cover = flat_interior.is_some_and(|i| {
                                        super::record::pixels_contain(i, load_rect)
                                    });
                                    let tiled_inner = if !opaque_cover
                                        && steps[step_index + 1..seg_end].iter().all(|s| {
                                            matches!(
                                                s,
                                                Step::Draws(_)
                                                    | Step::Shapes { .. }
                                                    | Step::TexQuads { .. }
                                            )
                                        })
                                    {
                                        flat_interior.and_then(|interior| {
                                            // Intersect and snap to 32x16 Vulkan tile
                                            // boundaries directly in memory space so the
                                            // DONT_CARE interior and LOAD borders form an
                                            // exact disjoint partition of `load_area`.
                                            let raw = intersect_rect(rect(interior), load_area);
                                            if empty(raw) {
                                                return None;
                                            }
                                            let lx0 = load_area.offset.x;
                                            let ly0 = load_area.offset.y;
                                            let lx1 = lx0 + load_area.extent.width as i32;
                                            let ly1 = ly0 + load_area.extent.height as i32;
                                            let rx0 = raw.offset.x;
                                            let ry0 = raw.offset.y;
                                            let rx1 = rx0 + raw.extent.width as i32;
                                            let ry1 = ry0 + raw.extent.height as i32;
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
                                            let inner_vk = memory_rect([ix0, iy0, ix1, iy1]);
                                            let inner_px = inner_vk.extent.width as u64
                                                * inner_vk.extent.height as u64;
                                            let load_px = load_area.extent.width as u64
                                                * load_area.extent.height as u64;
                                            (inner_px >= 128 * 128 && inner_px * 2 >= load_px)
                                                .then_some(inner_vk)
                                        })
                                    } else {
                                        None
                                    };
                                    if let Some(inner_vk) = tiled_inner {
                                        let inner_target = target_rect(inner_vk);
                                        begin(into, inner_vk, vk::AttachmentLoadOp::DONT_CARE);
                                        pipeline.set(vk::Pipeline::null());
                                        push_images(&frost.tile, false, None, None);
                                        let mut flat_pass = glasses[material.record as usize].flat_pass();
                                        if let Some(&ov) = flat_overlays.get(material.record as usize)
                                            && ov[3] > 0.0
                                        {
                                            flat_pass.overlay = ov;
                                        }
                                        push_glass_flat(&flat_pass);
                                        use_pipeline(glass_flat_opaque);
                                        d.cmd_draw(command, 4, 1, 0, material.record);
                                        stamp(Some(gpu_timing::GLASS));
                                        bound = None;
                                        for later in &steps[step_index + 1..seg_end] {
                                            match later {
                                                Step::Draws(later_batch)
                                                    if batch_overlaps(later_batch, inner_target) =>
                                                {
                                                    draw_batch(later_batch, inner_vk, &mut bound)?;
                                                }
                                                Step::Shapes { first, count }
                                                    if shapes_overlap(
                                                        *first,
                                                        *count,
                                                        inner_target,
                                                    ) =>
                                                {
                                                    draw_shapes_step(*first, *count);
                                                }
                                                Step::TexQuads {
                                                    image,
                                                    nearest,
                                                    first,
                                                    count,
                                                    ..
                                                } if tex_quads_overlap(
                                                    *first,
                                                    *count,
                                                    inner_target,
                                                ) =>
                                                {
                                                    draw_tex_quads_step(
                                                        image,
                                                        *nearest,
                                                        *first,
                                                        *count,
                                                        &mut bound,
                                                    );
                                                }
                                                _ => {}
                                            }
                                        }
                                        d.cmd_end_rendering(command);
                                        let lx0 = load_area.offset.x;
                                        let ly0 = load_area.offset.y;
                                        let lx1 = lx0 + load_area.extent.width as i32;
                                        let ly1 = ly0 + load_area.extent.height as i32;
                                        let ix0 = inner_vk.offset.x;
                                        let iy0 = inner_vk.offset.y;
                                        let ix1 = ix0 + inner_vk.extent.width as i32;
                                        let iy1 = iy0 + inner_vk.extent.height as i32;
                                        let borders = [
                                            memory_rect([lx0, ly0, lx1, iy0]),
                                            memory_rect([lx0, iy1, lx1, ly1]),
                                            memory_rect([lx0, iy0, ix0, iy1]),
                                            memory_rect([ix1, iy0, lx1, iy1]),
                                        ];
                                        for border_vk in borders {
                                            if empty(border_vk) {
                                                continue;
                                            }
                                            let border_target = target_rect(border_vk);
                                            begin(into, border_vk, vk::AttachmentLoadOp::LOAD);
                                            pipeline.set(vk::Pipeline::null());
                                            draw_standalone_glass(
                                                material.record,
                                                &frost.tile,
                                                &[border_vk],
                                                border_vk,
                                                true,
                                            );
                                            bound = None;
                                            for later in &steps[step_index + 1..seg_end] {
                                                match later {
                                                    Step::Draws(later_batch)
                                                        if batch_overlaps(
                                                            later_batch,
                                                            border_target,
                                                        ) =>
                                                    {
                                                        draw_batch(
                                                            later_batch,
                                                            border_vk,
                                                            &mut bound,
                                                        )?;
                                                    }
                                                    Step::Shapes { first, count }
                                                        if shapes_overlap(
                                                            *first,
                                                            *count,
                                                            border_target,
                                                        ) =>
                                                    {
                                                        draw_shapes_step(*first, *count);
                                                    }
                                                    Step::TexQuads {
                                                        image,
                                                        nearest,
                                                        first,
                                                        count,
                                                        ..
                                                    } if tex_quads_overlap(
                                                        *first,
                                                        *count,
                                                        border_target,
                                                    ) =>
                                                    {
                                                        draw_tex_quads_step(
                                                            image,
                                                            *nearest,
                                                            *first,
                                                            *count,
                                                            &mut bound,
                                                        );
                                                    }
                                                    _ => {}
                                                }
                                            }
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
                                    begin(into, load_area, load_op);
                                    pass_area = load_area;
                                    rendering = true;
                                }
                            }
                            if !rendering || glasses[material.record as usize].is_anchor() {
                                continue;
                            }
                            let mut vis_areas = Vec::with_capacity(material.visible.len().max(1));
                            if material.visible.is_empty() {
                                if !empty(pass_area) {
                                    vis_areas.push(pass_area);
                                }
                            } else {
                                for &vis in &material.visible {
                                    let mat_area = intersect_rect(rect(vis), pass_area);
                                    if !empty(mat_area) {
                                        vis_areas.push(mat_area);
                                    }
                                }
                            }
                            if vis_areas.is_empty() {
                                continue;
                            }
                            bound = None;
                            if let Some(window) = &material.window {
                                push_images(
                                    &window.image,
                                    window.nearest,
                                    Some(&window.look),
                                    Some(&frost.tile),
                                );
                                let opaque_covers = if from == 0
                                    && window.layers.is_none()
                                    && window.image.ycbcr.is_none()
                                {
                                    draws[window.draw as usize].window_glass_opaque_covers(
                                        &glasses[material.record as usize],
                                        window.opaque_surface,
                                        (width, height),
                                    )
                                } else {
                                    [None, None]
                                };
                                let covers_vk = |r: vk::Rect2D| {
                                    let rr = target_rect(r);
                                    opaque_covers
                                        .into_iter()
                                        .flatten()
                                        .any(|c| super::record::pixels_contain(c, rr))
                                };
                                let flat_interior = if window.layers.is_none()
                                    && window.image.ycbcr.is_none()
                                {
                                    draws[window.draw as usize].window_glass_flat_interior(
                                        &glasses[material.record as usize],
                                        clips,
                                        (width, height),
                                    )
                                } else {
                                    None
                                };
                                let win_bounds =
                                    rect(draws[window.draw as usize].bounds((width, height)));
                                for &mat_area in &vis_areas {
                                    if let Some(layers) = &window.layers {
                                        push_window_glass(material.record, window.draw);
                                        use_pipeline(window_glass_layered);
                                        push_layers(layers, window.nearest);
                                        if mat_area != pass_area {
                                            d.cmd_set_scissor(command, 0, &[mat_area]);
                                        }
                                        d.cmd_draw(command, 4, 1, 0, window.draw);
                                    } else if window.image.ycbcr.is_some() {
                                        push_window_glass(material.record, window.draw);
                                        use_pipeline(gpu.pipeline_for(
                                            Program::WindowGlass,
                                            into.format,
                                            &window.image,
                                        )?);
                                        if mat_area != pass_area {
                                            d.cmd_set_scissor(command, 0, &[mat_area]);
                                        }
                                        d.cmd_draw(command, 4, 1, 0, window.draw);
                                    } else if let Some(interior) = flat_interior {
                                        let outer = intersect_rect(win_bounds, mat_area);
                                        if empty(outer) {
                                            continue;
                                        }
                                        let inner = intersect_rect(rect(interior), outer);
                                        if (inner.extent.width as u64)
                                            * (inner.extent.height as u64)
                                            >= 64 * 64
                                        {
                                            let ox0 = outer.offset.x;
                                            let oy0 = outer.offset.y;
                                            let ox1 = ox0 + outer.extent.width as i32;
                                            let oy1 = oy0 + outer.extent.height as i32;
                                            let ix0 = inner.offset.x;
                                            let iy0 = inner.offset.y;
                                            let ix1 = ix0 + inner.extent.width as i32;
                                            let iy1 = iy0 + inner.extent.height as i32;
                                            let d_win = &draws[window.draw as usize];
                                            if let Some(surf) = window.opaque_surface
                                                && d_win.opaque_surface_covers(
                                                    surf,
                                                    target_rect(inner),
                                                    (width, height),
                                                )
                                            {
                                                let simple_pass = d_win.slice_simple_pass();
                                                push_slice_simple(&simple_pass);
                                                use_pipeline(
                                                    if simple_pass.opacity >= 1.0 - 1e-4 {
                                                        slice_simple_opaque
                                                    } else {
                                                        slice_simple
                                                    },
                                                );
                                            } else {
                                                let flat_pass = d_win.window_glass_flat_pass(
                                                    &glasses[material.record as usize],
                                                    (width, height),
                                                );
                                                push_window_glass_flat(&flat_pass);
                                                use_pipeline(if covers_vk(inner) {
                                                    window_glass_flat_opaque
                                                } else {
                                                    window_glass_flat
                                                });
                                            }
                                            d.cmd_set_scissor(command, 0, &[inner]);
                                            d.cmd_draw(command, 4, 1, 0, window.draw);
                                            let strips = [
                                                memory_rect([ox0, oy0, ox1, iy0]),
                                                memory_rect([ox0, iy1, ox1, oy1]),
                                                memory_rect([ox0, iy0, ix0, iy1]),
                                                memory_rect([ix1, iy0, ox1, iy1]),
                                            ];
                                            let mut pushed_strip = false;
                                            for strip in strips {
                                                if !empty(strip) {
                                                    if !pushed_strip {
                                                        push_window_glass(
                                                            material.record,
                                                            window.draw,
                                                        );
                                                        pushed_strip = true;
                                                    }
                                                    use_pipeline(if covers_vk(strip) {
                                                        window_glass_opaque
                                                    } else {
                                                        window_glass
                                                    });
                                                    d.cmd_set_scissor(command, 0, &[strip]);
                                                    d.cmd_draw(command, 4, 1, 0, window.draw);
                                                }
                                            }
                                        } else {
                                            push_window_glass(material.record, window.draw);
                                            use_pipeline(if covers_vk(outer) {
                                                window_glass_opaque
                                            } else {
                                                window_glass
                                            });
                                            d.cmd_set_scissor(command, 0, &[outer]);
                                            d.cmd_draw(command, 4, 1, 0, window.draw);
                                        }
                                    } else {
                                        let outer = intersect_rect(win_bounds, mat_area);
                                        if empty(outer) {
                                            continue;
                                        }
                                        push_window_glass(material.record, window.draw);
                                        use_pipeline(if covers_vk(outer) {
                                            window_glass_opaque
                                        } else {
                                            window_glass
                                        });
                                        if mat_area != pass_area {
                                            d.cmd_set_scissor(command, 0, &[mat_area]);
                                        }
                                        d.cmd_draw(command, 4, 1, 0, window.draw);
                                    }
                                }
                                d.cmd_set_scissor(command, 0, &[pass_area]);
                                stamp(Some(gpu_timing::WINDOW_GLASS));
                            } else {
                                draw_standalone_glass(
                                    material.record,
                                    &frost.tile,
                                    &vis_areas,
                                    pass_area,
                                    from == 0,
                                );
                            }
                        }
                    }
                }
                if rendering {
                    d.cmd_end_rendering(command);
                }
                Ok(())
            };
            // Nothing changed: the target already shows the frame.
            if draws_target {
                if let (Some((image, reads)), Some(pipelines)) = (backdrop, &backdrop_pipelines) {
                    let last = steps
                        .iter()
                        .rposition(
                            |step| matches!(step, Step::Material(material) if material.fresh),
                        )
                        .map_or(0, |last| last + 1);
                    if last > 0 {
                        run(image, reads, pipelines, 0, true, &steps[..last], false)?;
                    }
                }
                run(
                    target,
                    area,
                    &target_pipelines,
                    from,
                    backdrop.is_none(),
                    steps,
                    true,
                )?;
            }
            self.query_kinds = kinds.into_inner();
            self.query_instances = instances.get();
            d.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default().image_memory_barriers(&release),
            );
            d.end_command_buffer(command)
                .map_err(|e| vk_error("end commands", e))?;
        }
        let waits = if let Some(fd) = wait {
            // SAFETY: a temporary import consumes the descriptor on success.
            unsafe {
                gpu.semaphore_fd.import_semaphore_fd(
                    &vk::ImportSemaphoreFdInfoKHR::default()
                        .semaphore(self.wait)
                        .flags(vk::SemaphoreImportFlags::TEMPORARY)
                        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                        .fd(fd.as_raw_fd()),
                )
            }
            .map_err(|e| vk_error("import producer fence", e))?;
            let _ = fd.into_raw_fd();
            // Ownership acquires run first, so the wait covers all commands.
            vec![
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.wait)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
            ]
        } else {
            Vec::new()
        };
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.signal)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(&waits)
            .command_buffer_infos(&commands)
            .signal_semaphore_infos(&signals);
        // SAFETY: recorded above; the queue is used only behind the
        // composer's lock and the shared queue lock.
        unsafe {
            let _queue = shell_queue::lock();
            d.queue_submit2(gpu.queue, &[submit], self.fence)
        }
        .map_err(|e| vk_error("submit", e))?;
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
        match duplicate({
            use std::os::fd::AsFd;
            completion.as_fd()
        }) {
            Ok(pending) => self.pending = Some(pending),
            // Without a copy the fence tells completion.
            Err(_) => {}
        }
        Ok(Some(completion))
    }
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
    pool: vk::CommandPool,
    wait: vk::Semaphore,
    fence: vk::Fence,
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
        let mut transfer = Transfer {
            gpu: Arc::clone(&gpu),
            pool: vk::CommandPool::null(),
            wait: vk::Semaphore::null(),
            fence: vk::Fence::null(),
            submitted: false,
            images,
        };
        // SAFETY: objects on the live device, destroyed by Drop; the pool is
        // this transfer's own, so no other thread records into it.
        let command = unsafe {
            transfer.pool = d
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .flags(vk::CommandPoolCreateFlags::TRANSIENT)
                        .queue_family_index(gpu.family),
                    None,
                )
                .map_err(|e| vk_error("transfer command pool", e))?;
            transfer.fence = d
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(|e| vk_error("transfer fence", e))?;
            d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(transfer.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .map_err(|e| vk_error("transfer command buffer", e))?[0]
        };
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
                let barrier = vk::ImageMemoryBarrier2::default()
                    .src_queue_family_index(from)
                    .dst_queue_family_index(to)
                    .image(image.image)
                    .subresource_range(color_range());
                if lend {
                    barrier
                        .old_layout(image.sampled_layout)
                        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                        .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                } else {
                    barrier
                        .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                        .new_layout(image.sampled_layout)
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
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
        // SAFETY: recording into the command buffer allocated above.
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
        let waits = match wait {
            Some(fd) => {
                // SAFETY: a semaphore on the live device, destroyed by Drop;
                // a temporary import consumes the descriptor on success.
                unsafe {
                    transfer.wait = d
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                        .map_err(|e| vk_error("transfer semaphore", e))?;
                    gpu.semaphore_fd
                        .import_semaphore_fd(
                            &vk::ImportSemaphoreFdInfoKHR::default()
                                .semaphore(transfer.wait)
                                .flags(vk::SemaphoreImportFlags::TEMPORARY)
                                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                                .fd(fd.as_raw_fd()),
                        )
                        .map_err(|e| vk_error("import transfer wait", e))?;
                }
                let _ = fd.into_raw_fd();
                vec![
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(transfer.wait)
                        .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                ]
            }
            None => Vec::new(),
        };
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(&waits)
            .command_buffer_infos(&commands);
        // SAFETY: recorded above; the queue is used behind the shared lock.
        unsafe {
            let _queue = shell_queue::lock();
            d.queue_submit2(gpu.queue, &[submit], transfer.fence)
        }
        .map_err(|e| vk_error("submit transfer", e))?;
        transfer.submitted = true;
        Ok(transfer)
    }
}

impl Gpu {
    /// Blocks until the shared queue is idle. Failure paths only.
    pub(super) fn wait_queue_idle(&self) {
        let _queue = shell_queue::lock();
        // SAFETY: the queue is used behind the shared lock.
        if let Err(error) = unsafe { self.0.device.queue_wait_idle(self.0.queue) } {
            tracing::error!(%error, "could not wait for Stagecraft's queue");
        }
    }
}

impl Transfer {
    /// Its submission completed.
    pub(super) fn done(&self) -> bool {
        // SAFETY: a submitted fence of the live device.
        unsafe { self.gpu.device.get_fence_status(self.fence) }.unwrap_or(true)
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        // SAFETY: a submitted fence of the live device. A device that hangs
        // gets two seconds.
        let idle = !self.submitted
            || unsafe { d.wait_for_fences(&[self.fence], true, 2_000_000_000) }.is_ok();
        if !idle {
            // Still in use by a hung queue: keep everything it references.
            tracing::error!("Stagecraft transfer did not complete; leaking its images");
            std::mem::forget(std::mem::take(&mut self.images));
            return;
        }
        // SAFETY: nothing pending uses these objects any more.
        unsafe {
            if self.wait != vk::Semaphore::null() {
                d.destroy_semaphore(self.wait, None);
            }
            if self.fence != vk::Fence::null() {
                d.destroy_fence(self.fence, None);
            }
            if self.pool != vk::CommandPool::null() {
                d.destroy_command_pool(self.pool, None);
            }
        }
    }
}

/// Intersects two Vulkan rects in memory coordinates.
fn intersect_rect(a: vk::Rect2D, b: vk::Rect2D) -> vk::Rect2D {
    let left = a.offset.x.max(b.offset.x);
    let top = a.offset.y.max(b.offset.y);
    let right = (a.offset.x.saturating_add(a.extent.width as i32))
        .min(b.offset.x.saturating_add(b.extent.width as i32));
    let bottom = (a.offset.y.saturating_add(a.extent.height as i32))
        .min(b.offset.y.saturating_add(b.extent.height as i32));
    vk::Rect2D {
        offset: vk::Offset2D { x: left, y: top },
        extent: vk::Extent2D {
            width: (right - left).max(0) as u32,
            height: (bottom - top).max(0) as u32,
        },
    }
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
        assert_eq!(
            intersect_rect(full, sub),
            vk::Rect2D {
                offset: vk::Offset2D { x: 100, y: 300 },
                extent: vk::Extent2D {
                    width: 150,
                    height: 500,
                },
            }
        );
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
}
