//! Denial's scene composer extension: the engine renders shell slices into
//! storage the embedder provides and hands each output frame's ordered entry
//! list to the embedder, which composes it. Mirrors `DenialFlutterScene*` in
//! the fork's `embedder.h`; kept out of the bindings generated from upstream.

use std::ffi::c_void;

use crate::sys;

/// One immutable version of a slice's storage.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SliceKey {
    pub allocation: u64,
    pub generation: u64,
}

/// Writable slice storage the embedder bound on the raster context.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SliceWriter {
    pub struct_size: usize,
    pub key: SliceKey,
    pub gl_name: u32,
    pub width: u32,
    pub height: u32,
}

/// Slice storage the engine renders with Impeller Vulkan on the embedder's
/// queue: a VkImage and a view of all of it, in `layout`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SliceWriterVk {
    pub struct_size: usize,
    pub key: SliceKey,
    pub image: u64,
    pub image_view: u64,
    /// VkFormat; R8G8B8A8_UNORM.
    pub format: u32,
    /// VkImageLayout.
    pub layout: u32,
    pub width: u32,
    pub height: u32,
}

/// `DenialFlutterTextureImageVK`: a client image lent to the engine while it
/// composes a frame the composer could not stage.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TextureImageVk {
    pub struct_size: usize,
    pub image: u64,
    pub image_view: u64,
    /// VkFormat: R8G8B8A8_UNORM, B8G8R8A8_UNORM or R16G16B16A16_SFLOAT.
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub has_presentation: bool,
    pub presentation: crate::ExternalTexturePresentation,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SliceBlit {
    /// Left, top, right, bottom in storage pixels (`FlutterRect` layout).
    pub source: [f64; 4],
    /// Left, top, right, bottom in target pixels.
    pub destination: [f64; 4],
}

pub const ENTRY_SLICE: u32 = 1;
pub const ENTRY_TEXTURE: u32 = 2;
pub const ENTRY_WINDOW: u32 = 3;
pub const ENTRY_MATERIAL_BEGIN: u32 = 4;
pub const ENTRY_MATERIAL_END: u32 = 5;
pub const ENTRY_WINDOW_MATERIAL: u32 = 6;
pub const ENTRY_DIRECT: u32 = 7;

/// `kDenialFlutterPlatformViewMutationTypeClipPath`.
const MUTATION_CLIP_PATH: sys::FlutterPlatformViewMutationType = 0x4450_0001;
/// `kDenialFlutterClipPathFillEvenOdd`.
const CLIP_PATH_FILL_EVEN_ODD: u32 = 1;

const MATERIAL_BLUR: u32 = 1;
const MATERIAL_GLASS: u32 = 2;

/// `DlBlendMode::kSrc`.
pub const BLEND_SRC: u32 = 1;
/// `DlBlendMode::kDst` (frost-only `BackdropGroup` anchor).
pub const BLEND_DST: u32 = 2;
/// `DlBlendMode::kSrcOver`.
pub const BLEND_SRC_OVER: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    Nearest,
    Linear,
    MipmapLinear,
    Cubic,
}

impl Sampling {
    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::Nearest,
            2 => Self::MipmapLinear,
            3 => Self::Cubic,
            _ => Self::Linear,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectClip {
    pub kind: u32,
    pub even_odd: u32,
    pub edge_first: u32,
    pub edge_count: u32,
    pub rect: [f32; 4],
    pub radii: [f32; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectGradStop {
    pub rgba: [f32; 4],
    pub stop: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectShape {
    pub kind: u32,
    pub aa: u32,
    pub even_odd: u32,
    pub tile_mode: u32,
    pub clip_first: u32,
    pub clip_count: u32,
    pub grad_first: u32,
    pub grad_count: u32,
    pub edge_first: u32,
    pub edge_count: u32,
    pub rect: [f32; 4],
    pub radii: [f32; 8],
    pub rgba: [f32; 4],
    pub stroke_width: f32,
    pub blur_sigma: f32,
    pub opacity: f32,
    pub grad_pts: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectTexQuad {
    pub mode: u32,
    pub image_idx: u32,
    pub nearest: u32,
    pub strict: u32,
    pub clip_first: u32,
    pub clip_count: u32,
    pub use_alpha_channel: u32,
    pub gamma_correct: u32,
    pub dst: [f32; 4],
    pub src: [f32; 4],
    pub rgba: [f32; 4],
    pub blur_sigma: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DirectImage {
    pub image: u64,
    pub image_view: u64,
    pub format: u32,
    pub layout: u32,
    pub width: u32,
    pub height: u32,
    pub content_id: u64,
    pub retain: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub release: Option<unsafe extern "C" fn(*mut c_void)>,
    pub user_data: *mut c_void,
}

impl PartialEq for DirectImage {
    fn eq(&self, other: &Self) -> bool {
        self.image == other.image
            && self.image_view == other.image_view
            && self.format == other.format
            && self.layout == other.layout
            && self.width == other.width
            && self.height == other.height
            && self.content_id == other.content_id
    }
}

// SAFETY: `DirectImage` pointers are only read synchronously during `stage` on
// the raster thread while the engine's scene arrays are alive.
unsafe impl Send for DirectImage {}
// SAFETY: `DirectImage` is read-only during synchronous `stage` callbacks.
unsafe impl Sync for DirectImage {}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectStep {
    pub is_tex: u32,
    pub image_idx: u32,
    pub nearest: u32,
    pub first: u32,
    pub count: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawDirectSlice {
    pub struct_size: usize,
    pub shape_count: usize,
    pub shapes: *const DirectShape,
    pub grad_stop_count: usize,
    pub grad_stops: *const DirectGradStop,
    pub clip_count: usize,
    pub clips: *const DirectClip,
    pub edge_count: usize,
    pub edges: *const [f32; 4],
    pub tex_quad_count: usize,
    pub tex_quads: *const DirectTexQuad,
    pub image_count: usize,
    pub images: *const DirectImage,
    pub step_count: usize,
    pub steps: *const DirectStep,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawEntry {
    pub struct_size: usize,
    pub kind: u32,
    pub slice: SliceKey,
    pub slice_bottom_up: bool,
    pub slice_storage_width: u32,
    pub slice_storage_height: u32,
    pub blit_count: usize,
    pub blits: *const SliceBlit,
    pub texture_id: i64,
    pub texture_bounds: sys::FlutterRect,
    pub texture_transform: sys::FlutterTransformation,
    pub sampling: u32,
    pub surface_opacity: f64,
    pub freeze: bool,
    pub window_bounds: sys::FlutterRect,
    pub content_bounds: sys::FlutterRect,
    pub has_material_bounds: bool,
    pub material_bounds: sys::FlutterRect,
    pub radius: f64,
    pub frame_color: u32,
    pub direct_texture: bool,
    pub mutation_count: usize,
    pub mutations: *const sys::FlutterPlatformViewMutation,
    pub material: *const RawMaterial,
    pub clip_path_count: usize,
    pub clip_paths: *const RawClipPath,
    pub direct: *const RawDirectSlice,
}

/// `DenialFlutterClipPath`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawClipPath {
    pub fill: u32,
    pub point_count: usize,
    pub points: *const sys::FlutterPoint,
    pub contour_count: usize,
    pub contour_ends: *const u32,
}

/// `DenialFlutterMaterial`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawMaterial {
    pub struct_size: usize,
    pub filter: u32,
    pub blend_mode: u32,
    pub bounds: sys::FlutterRect,
    pub has_content_clip: bool,
    pub content_clip: sys::FlutterRect,
    pub has_backdrop_token: bool,
    pub backdrop_token: i64,
    pub sigma_x: f64,
    pub sigma_y: f64,
    pub shape: sys::FlutterRoundedRect,
    pub thickness: f64,
    pub refraction: f64,
    pub dispersion: f64,
    pub saturation: f64,
    pub tint: u32,
    pub tint_strength: f64,
    pub brightness: f64,
    pub light_angle: f64,
    pub light_intensity: f64,
    pub edge_strength: f64,
    pub bevel_width_scale: f64,
    pub refraction_depth_scale: f64,
    pub rim_width: f64,
    pub rim_falloff: f64,
    pub opposite_light_strength: f64,
    pub alpha_threshold: f64,
    pub has_frozen_frost: bool,
    pub frozen_frost: SliceKey,
    pub frozen_frost_bottom_up: bool,
    pub frozen_frost_storage_width: u32,
    pub frozen_frost_storage_height: u32,
    pub frozen_frost_width: u32,
    pub frozen_frost_height: u32,
    pub frozen_frost_rect: sys::FlutterRect,
    pub frozen_overlay: [f64; 4],
    pub frozen_opacity: f64,
    pub has_backdrop_group: bool,
    pub backdrop_group: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawScene {
    pub struct_size: usize,
    pub view_id: i64,
    pub ticket: u64,
    pub scene_revision: u64,
    pub width: u32,
    pub height: u32,
    pub output_from_scene: sys::FlutterTransformation,
    pub entry_count: usize,
    pub entries: *const RawEntry,
    pub rewritten_count: usize,
    pub rewritten: *const SliceKey,
}

#[repr(C)]
pub(crate) struct RawComposer {
    pub struct_size: usize,
    pub user_data: *mut c_void,
    pub begin: unsafe extern "C" fn(*mut c_void, i64) -> u64,
    pub acquire_writer: unsafe extern "C" fn(*mut c_void, u64, u32, u32, *mut SliceWriter) -> bool,
    pub stage: unsafe extern "C" fn(*mut c_void, *const RawScene) -> bool,
    pub drop_engine_ref: unsafe extern "C" fn(*mut c_void, SliceKey),
    pub cancel: unsafe extern "C" fn(*mut c_void, u64),
    pub prepare_gles_read: unsafe extern "C" fn(*mut c_void, i64) -> bool,
    pub pin_backdrop: unsafe extern "C" fn(*mut c_void, u64, i64) -> bool,
    pub acquire_writer_vk:
        unsafe extern "C" fn(*mut c_void, u64, u32, u32, *mut SliceWriterVk) -> bool,
    pub resolve_texture_vk:
        Option<unsafe extern "C" fn(*mut c_void, u64, i64, *mut TextureImageVk) -> bool>,
    pub lend_textures_vk: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    pub return_textures_vk: Option<unsafe extern "C" fn(*mut c_void, u64)>,
}

/// A 2D projective transform, row-major: `[x', y', w'] = M * [x, y, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix3(pub [f32; 9]);

impl Default for Matrix3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix3 {
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    pub fn from_flutter(t: &sys::FlutterTransformation) -> Self {
        Self([
            t.scaleX as f32,
            t.skewX as f32,
            t.transX as f32,
            t.skewY as f32,
            t.scaleY as f32,
            t.transY as f32,
            t.pers0 as f32,
            t.pers1 as f32,
            t.pers2 as f32,
        ])
    }

    /// `self * other`: applies `other` first.
    pub fn then(&self, other: &Self) -> Self {
        let a = &self.0;
        let b = &other.0;
        let mut out = [0.0; 9];
        for row in 0..3 {
            for column in 0..3 {
                out[row * 3 + column] = (0..3).map(|k| a[row * 3 + k] * b[k * 3 + column]).sum();
            }
        }
        Self(out)
    }

    pub fn inverse(&self) -> Option<Self> {
        let m = &self.0;
        let cofactor = [
            m[4] * m[8] - m[5] * m[7],
            m[2] * m[7] - m[1] * m[8],
            m[1] * m[5] - m[2] * m[4],
            m[5] * m[6] - m[3] * m[8],
            m[0] * m[8] - m[2] * m[6],
            m[2] * m[3] - m[0] * m[5],
            m[3] * m[7] - m[4] * m[6],
            m[1] * m[6] - m[0] * m[7],
            m[0] * m[4] - m[1] * m[3],
        ];
        let determinant = m[0] * cofactor[0] + m[1] * cofactor[3] + m[2] * cofactor[6];
        if !determinant.is_finite() || determinant == 0.0 {
            return None;
        }
        let inv_det = 1.0 / determinant;
        if !inv_det.is_finite() {
            return None;
        }
        let inverse = cofactor.map(|value| value * inv_det);
        inverse
            .iter()
            .all(|value| value.is_finite())
            .then_some(Self(inverse))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Rect {
    fn from_flutter(rect: &sys::FlutterRect) -> Self {
        Self {
            left: rect.left as f32,
            top: rect.top as f32,
            right: rect.right as f32,
            bottom: rect.bottom as f32,
        }
    }
}

/// A clip in the coordinate space its transform stack had when it was pushed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    /// Scene coordinates of the entry's outermost space to the clip's space.
    pub scene_to_clip: Matrix3,
    pub rect: Rect,
    /// Corner radii (x, y) upper-left, upper-right, lower-right, lower-left;
    /// all zero for a hard-edged rectangle clip.
    pub radii: [[f32; 2]; 4],
    /// A path clip: `rect` is its bounds, the path its edges.
    pub path: Option<ClipPath>,
}

/// A path clip's polygon edges: `count` of the scene's `path_edges` from
/// `first`, filled by the nonzero or the even-odd rule. No edges: the clip
/// holds nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipPath {
    pub first: u32,
    pub count: u32,
    pub even_odd: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowStyle {
    pub bounds: Rect,
    pub content_bounds: Rect,
    pub material_bounds: Option<Rect>,
    pub radius: f32,
    /// Non-premultiplied 0xAARRGGBB.
    pub frame_color: u32,
    pub direct_texture: bool,
}

/// Denial glass parameters, as `DlGlassImageFilter` (lengths in the
/// material's local coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glass {
    pub shape: Rect,
    /// Corner radii (x, y) upper-left, upper-right, lower-right, lower-left.
    pub radii: [[f32; 2]; 4],
    pub thickness: f32,
    pub refraction: f32,
    pub dispersion: f32,
    pub saturation: f32,
    /// Non-premultiplied 0xAARRGGBB.
    pub tint: u32,
    pub tint_strength: f32,
    pub brightness: f32,
    pub light_angle: f32,
    pub light_intensity: f32,
    pub edge_strength: f32,
    pub bevel_width_scale: f32,
    pub refraction_depth_scale: f32,
    pub rim_width: f32,
    pub rim_falloff: f32,
    pub opposite_light_strength: f32,
}

/// Glass over a frost made once for a whole scene: a slice version whose
/// top-left `size` pixels cover `rect` (material-local), refracted and lit
/// in place of a blur of the scene below.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrozenFrost {
    pub key: SliceKey,
    pub bottom_up: bool,
    pub storage_size: (u32, u32),
    pub size: (u32, u32),
    pub rect: Rect,
    /// Drawn over the material within its shape, premultiplied RGBA.
    pub overlay: [f32; 4],
    /// Fades the material, not the overlay.
    pub opacity: f32,
}

/// A backdrop material: the scene below it, blurred (and shaded as glass),
/// then the entries up to its end, composited as one layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    /// None: a plain Gaussian blur.
    pub glass: Option<Glass>,
    /// Gaussian standard deviation, local units.
    pub sigma: [f32; 2],
    /// `DlBlendMode` of the layer.
    pub blend_mode: u32,
    /// The layer's bounds, local.
    pub bounds: Rect,
    /// Clips the material's children, local.
    pub content_clip: Option<Rect>,
    /// Changes whenever the scene below the material changes; None when the
    /// engine does not track it.
    pub backdrop_token: Option<i64>,
    /// Shared backdrop group identifier when the material came from
    /// `BackdropFilter.grouped`.
    pub backdrop_group: Option<i64>,
    /// Behind a window: the client alpha the material needs, 0..1.
    pub alpha_threshold: f32,
    /// Glass over a frost made once for the scene, instead of the scene
    /// below; such a material has no content.
    pub frozen: Option<FrozenFrost>,
}

fn flutter_radii(shape: &sys::FlutterRoundedRect) -> [[f32; 2]; 4] {
    let radius = |size: &sys::FlutterSize| [size.width as f32, size.height as f32];
    [
        radius(&shape.upper_left_corner_radius),
        radius(&shape.upper_right_corner_radius),
        radius(&shape.lower_right_corner_radius),
        radius(&shape.lower_left_corner_radius),
    ]
}

impl Material {
    fn from_raw(raw: &RawMaterial) -> Option<Self> {
        let glass = match raw.filter {
            MATERIAL_BLUR => None,
            MATERIAL_GLASS => Some(Glass {
                shape: Rect::from_flutter(&raw.shape.rect),
                radii: flutter_radii(&raw.shape),
                thickness: raw.thickness as f32,
                refraction: raw.refraction as f32,
                dispersion: raw.dispersion as f32,
                saturation: raw.saturation as f32,
                tint: raw.tint,
                tint_strength: raw.tint_strength as f32,
                brightness: raw.brightness as f32,
                light_angle: raw.light_angle as f32,
                light_intensity: raw.light_intensity as f32,
                edge_strength: raw.edge_strength as f32,
                bevel_width_scale: raw.bevel_width_scale as f32,
                refraction_depth_scale: raw.refraction_depth_scale as f32,
                rim_width: raw.rim_width as f32,
                rim_falloff: raw.rim_falloff as f32,
                opposite_light_strength: raw.opposite_light_strength as f32,
            }),
            _ => return None,
        };
        let has_group_fields = raw.struct_size >= std::mem::size_of::<RawMaterial>();
        Some(Self {
            glass,
            sigma: [raw.sigma_x as f32, raw.sigma_y as f32],
            blend_mode: raw.blend_mode,
            bounds: Rect::from_flutter(&raw.bounds),
            content_clip: raw
                .has_content_clip
                .then(|| Rect::from_flutter(&raw.content_clip)),
            backdrop_token: raw.has_backdrop_token.then_some(raw.backdrop_token),
            backdrop_group: (has_group_fields && raw.has_backdrop_group)
                .then_some(raw.backdrop_group),
            alpha_threshold: raw.alpha_threshold as f32,
            frozen: (raw.has_frozen_frost && glass.is_some()).then(|| FrozenFrost {
                key: raw.frozen_frost,
                bottom_up: raw.frozen_frost_bottom_up,
                storage_size: (
                    raw.frozen_frost_storage_width,
                    raw.frozen_frost_storage_height,
                ),
                size: (raw.frozen_frost_width, raw.frozen_frost_height),
                rect: Rect::from_flutter(&raw.frozen_frost_rect),
                overlay: raw.frozen_overlay.map(|v| v as f32),
                opacity: raw.frozen_opacity as f32,
            }),
        })
    }
}

/// What the mutator stack resolves to for a texture, window or material.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryLocal {
    /// Entry-local coordinates to scene coordinates.
    pub scene_from_local: Matrix3,
    pub opacity: f32,
    /// Range into [`Scene::clips`].
    pub clips: std::ops::Range<usize>,
    pub sampling: Sampling,
    pub freeze: bool,
}

/// Ranges into [`Scene`]'s direct-draw arrays for one `SceneEntry::Direct`.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectRanges {
    pub shapes: std::ops::Range<usize>,
    pub grad_stops: std::ops::Range<usize>,
    pub clips: std::ops::Range<usize>,
    pub edges: std::ops::Range<usize>,
    pub tex_quads: std::ops::Range<usize>,
    pub images: std::ops::Range<usize>,
    pub steps: std::ops::Range<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SceneEntry {
    Slice {
        key: SliceKey,
        bottom_up: bool,
        storage_width: u32,
        storage_height: u32,
        /// A placed slice: its blit scales, sampled linearly. Otherwise
        /// blits copy pixel for pixel, nearest.
        linear: bool,
        /// The group opacity a placed slice draws at; 1 for the others.
        opacity: f32,
        /// Range into [`Scene::blits`].
        blits: std::ops::Range<usize>,
    },
    Texture {
        texture_id: i64,
        bounds: Rect,
        local: EntryLocal,
    },
    Window {
        texture_id: i64,
        texture_bounds: Rect,
        texture_transform: Matrix3,
        surface_opacity: f32,
        style: WindowStyle,
        /// The material behind the client, where its alpha lets it show.
        backdrop: Option<Material>,
        local: EntryLocal,
    },
    MaterialBegin {
        material: Material,
        local: EntryLocal,
    },
    /// Closes the innermost open material.
    MaterialEnd,
    /// Direct-drawn UI slice rendered straight into scanout by Stagecraft.
    Direct(DirectRanges),
}

/// One staged output frame. Kept by the embedder and refilled every frame,
/// so staging allocates only when a scene outgrows every earlier one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub view_id: i64,
    pub ticket: u64,
    pub revision: u64,
    pub width: u32,
    pub height: u32,
    pub output_from_scene: Matrix3,
    pub entries: Vec<SceneEntry>,
    pub blits: Vec<SliceBlit>,
    pub clips: Vec<Clip>,
    /// Path clips' edges in their clips' spaces: x0, y0, x1, y1. Edges
    /// along x are left out; they never cross a row.
    pub path_edges: Vec<[f32; 4]>,
    pub rewritten: Vec<SliceKey>,
    pub direct_shapes: Vec<DirectShape>,
    pub direct_grad_stops: Vec<DirectGradStop>,
    pub direct_clips: Vec<DirectClip>,
    pub direct_edges: Vec<[f32; 4]>,
    pub direct_tex_quads: Vec<DirectTexQuad>,
    pub direct_images: Vec<DirectImage>,
    pub direct_steps: Vec<DirectStep>,
}

/// Zero-copy borrowed view of one `ENTRY_DIRECT` slice's arrays, valid while
/// the underlying [`SceneSource`] or [`Scene`] is borrowed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorrowedDirectSlice<'a> {
    pub shapes: &'a [DirectShape],
    pub grad_stops: &'a [DirectGradStop],
    pub clips: &'a [DirectClip],
    pub edges: &'a [[f32; 4]],
    pub tex_quads: &'a [DirectTexQuad],
    pub images: &'a [DirectImage],
    pub steps: &'a [DirectStep],
}

/// One entry of a [`BorrowedScene`], borrowing bulk `Slice` blits and `Direct`
/// arrays directly from the engine's `RawScene` without copying.
#[derive(Clone, Copy, Debug)]
pub enum BorrowedSceneEntry<'a> {
    Slice {
        key: SliceKey,
        bottom_up: bool,
        storage_width: u32,
        storage_height: u32,
        linear: bool,
        opacity: f32,
        blits: &'a [SliceBlit],
    },
    Texture {
        texture_id: i64,
        bounds: &'a Rect,
        local: &'a EntryLocal,
    },
    Window {
        texture_id: i64,
        texture_bounds: &'a Rect,
        texture_transform: &'a Matrix3,
        surface_opacity: f32,
        style: &'a WindowStyle,
        backdrop: Option<&'a Material>,
        local: &'a EntryLocal,
    },
    MaterialBegin {
        material: &'a Material,
        local: &'a EntryLocal,
    },
    MaterialEnd,
    Direct(BorrowedDirectSlice<'a>),
}

enum BorrowedEntryMeta {
    Slice {
        key: SliceKey,
        bottom_up: bool,
        storage_width: u32,
        storage_height: u32,
        linear: bool,
        opacity: f32,
        entry_idx: usize,
    },
    Texture {
        texture_id: i64,
        bounds: Rect,
        local: EntryLocal,
    },
    Window {
        texture_id: i64,
        texture_bounds: Rect,
        texture_transform: Matrix3,
        surface_opacity: f32,
        style: WindowStyle,
        backdrop: Option<Material>,
        local: EntryLocal,
    },
    MaterialBegin {
        material: Material,
        local: EntryLocal,
    },
    MaterialEnd,
    Direct {
        entry_idx: usize,
    },
}

/// Reusable scratch storage for [`SceneSource::borrow`]. Keeps only per-entry
/// metadata, resolved mutation clips, and path edges; bulk direct-draw arrays,
/// slice blits, and rewritten slice keys stay borrowed directly from the
/// engine's `RawScene` with zero copying.
#[derive(Default)]
pub struct BorrowedSceneScratch {
    entries: Vec<BorrowedEntryMeta>,
    clips: Vec<Clip>,
    path_edges: Vec<[f32; 4]>,
}

/// Validated zero-copy view of a [`SceneSource`], borrowing bulk C++ arrays
/// directly for the lifetime `'a` of the synchronous `stage` call.
pub struct BorrowedScene<'a> {
    raw: &'a RawScene,
    entry_stride: usize,
    output_from_scene: Matrix3,
    rewritten: &'a [SliceKey],
    total_blits: usize,
    scratch: &'a BorrowedSceneScratch,
}

impl<'a> BorrowedScene<'a> {
    pub fn view_id(&self) -> i64 {
        self.raw.view_id
    }

    pub fn ticket(&self) -> u64 {
        self.raw.ticket
    }

    pub fn revision(&self) -> u64 {
        self.raw.scene_revision
    }

    pub fn width(&self) -> u32 {
        self.raw.width
    }

    pub fn height(&self) -> u32 {
        self.raw.height
    }

    pub fn output_from_scene(&self) -> Matrix3 {
        self.output_from_scene
    }

    pub fn rewritten(&self) -> &'a [SliceKey] {
        self.rewritten
    }

    pub fn clips(&self) -> &'a [Clip] {
        &self.scratch.clips
    }

    pub fn path_edges(&self) -> &'a [[f32; 4]] {
        &self.scratch.path_edges
    }

    pub fn entry_count(&self) -> usize {
        self.scratch.entries.len()
    }

    pub fn total_blits(&self) -> usize {
        self.total_blits
    }

    /// Iterates validated scene entries in paint order, yielding zero-copy
    /// slices into the engine's `RawScene` arrays for `Slice` and `Direct`.
    pub fn entries(&self) -> impl Iterator<Item = BorrowedSceneEntry<'a>> + '_ {
        let entries_ptr = self.raw.entries.cast::<u8>();
        let stride = self.entry_stride;
        self.scratch.entries.iter().map(move |meta| match meta {
            BorrowedEntryMeta::Slice {
                key,
                bottom_up,
                storage_width,
                storage_height,
                linear,
                opacity,
                entry_idx,
            } => {
                // SAFETY: `borrow_scene` verified `entry_idx < raw.entry_count`,
                // `!raw.entries.is_null()`, and `stride >= V1_ENTRY_SIZE` (which
                // includes both `blit_count` and `blits`). The engine keeps the
                // arrays alive for `'a`.
                let blits = unsafe {
                    let base = entries_ptr.add(*entry_idx * stride);
                    let count = base
                        .add(std::mem::offset_of!(RawEntry, blit_count))
                        .cast::<usize>()
                        .read_unaligned();
                    let ptr = base
                        .add(std::mem::offset_of!(RawEntry, blits))
                        .cast::<*const SliceBlit>()
                        .read_unaligned();
                    borrowed(ptr, count)
                };
                BorrowedSceneEntry::Slice {
                    key: *key,
                    bottom_up: *bottom_up,
                    storage_width: *storage_width,
                    storage_height: *storage_height,
                    linear: *linear,
                    opacity: *opacity,
                    blits,
                }
            }
            BorrowedEntryMeta::Texture {
                texture_id,
                bounds,
                local,
            } => BorrowedSceneEntry::Texture {
                texture_id: *texture_id,
                bounds,
                local,
            },
            BorrowedEntryMeta::Window {
                texture_id,
                texture_bounds,
                texture_transform,
                surface_opacity,
                style,
                backdrop,
                local,
            } => BorrowedSceneEntry::Window {
                texture_id: *texture_id,
                texture_bounds,
                texture_transform,
                surface_opacity: *surface_opacity,
                style,
                backdrop: backdrop.as_ref(),
                local,
            },
            BorrowedEntryMeta::MaterialBegin { material, local } => {
                BorrowedSceneEntry::MaterialBegin { material, local }
            }
            BorrowedEntryMeta::MaterialEnd => BorrowedSceneEntry::MaterialEnd,
            BorrowedEntryMeta::Direct { entry_idx } => {
                // SAFETY: `borrow_scene` verified `stride == size_of::<RawEntry>()`,
                // `entry_idx < raw.entry_count`, `!direct.is_null()`, and
                // `(*direct).struct_size == size_of::<RawDirectSlice>()`. The
                // engine keeps all pointed-to arrays alive for `'a`.
                let d = unsafe {
                    let base = entries_ptr.add(*entry_idx * stride);
                    let direct_ptr = base
                        .add(std::mem::offset_of!(RawEntry, direct))
                        .cast::<*const RawDirectSlice>()
                        .read_unaligned();
                    &*direct_ptr
                };
                // SAFETY: upheld by `SceneSource::new` for lifetime `'a`.
                let slice = unsafe {
                    BorrowedDirectSlice {
                        shapes: borrowed(d.shapes, d.shape_count),
                        grad_stops: borrowed(d.grad_stops, d.grad_stop_count),
                        clips: borrowed(d.clips, d.clip_count),
                        edges: borrowed(d.edges, d.edge_count),
                        tex_quads: borrowed(d.tex_quads, d.tex_quad_count),
                        images: borrowed(d.images, d.image_count),
                        steps: borrowed(d.steps, d.step_count),
                    }
                };
                BorrowedSceneEntry::Direct(slice)
            }
        })
    }
}

impl Scene {
    /// Returns a [`BorrowedDirectSlice`] view over one `SceneEntry::Direct`
    /// entry's owned ranges.
    pub fn direct_slice(&self, ranges: &DirectRanges) -> BorrowedDirectSlice<'_> {
        BorrowedDirectSlice {
            shapes: &self.direct_shapes[ranges.shapes.clone()],
            grad_stops: &self.direct_grad_stops[ranges.grad_stops.clone()],
            clips: &self.direct_clips[ranges.clips.clone()],
            edges: &self.direct_edges[ranges.edges.clone()],
            tex_quads: &self.direct_tex_quads[ranges.tex_quads.clone()],
            images: &self.direct_images[ranges.images.clone()],
            steps: &self.direct_steps[ranges.steps.clone()],
        }
    }
}

/// The engine's borrowed scene, valid only during the `stage` callback.
pub struct SceneSource<'a> {
    raw: &'a RawScene,
}

impl<'a> SceneSource<'a> {
    /// # Safety
    /// `raw` and every array it points at must stay valid for `'a`.
    pub(crate) unsafe fn new(raw: &'a RawScene) -> SceneSource<'a> {
        SceneSource { raw }
    }

    pub fn view_id(&self) -> i64 {
        self.raw.view_id
    }

    pub fn ticket(&self) -> u64 {
        self.raw.ticket
    }

    /// A scene of one slice the engine composed itself, after the composer
    /// declined the frame's own scene.
    pub fn engine_composed(&self) -> bool {
        self.raw.scene_revision & (1 << 63) != 0
    }

    /// Validates the engine's scene and returns a zero-copy [`BorrowedScene`]
    /// backed by `scratch` for per-entry metadata and resolved clips. Bulk
    /// direct-draw arrays, slice blits, and rewritten slice keys are borrowed
    /// straight from the engine's `RawScene` with zero copying.
    pub fn borrow<'b>(&'b self, scratch: &'b mut BorrowedSceneScratch) -> Option<BorrowedScene<'b>>
    where
        'a: 'b,
    {
        // SAFETY: SceneSource is only created for the duration of `stage`,
        // whose arrays the engine keeps valid for that call.
        unsafe { borrow_scene(self.raw, scratch) }
    }

    /// Copies the scene into `scene`, reusing its buffers. False when the
    /// engine described something this embedder cannot show exactly; `scene`
    /// is then partly overwritten, so copy into a scratch scene.
    pub fn copy_into(&self, scene: &mut Scene) -> bool {
        // SAFETY: SceneSource is only created for the duration of `stage`,
        // whose arrays the engine keeps valid for that call.
        unsafe { copy_scene(self.raw, scene) }
    }
}

unsafe fn borrowed<'a, T>(pointer: *const T, count: usize) -> &'a [T] {
    if count == 0 || pointer.is_null() {
        &[]
    } else {
        // SAFETY: upheld by the caller.
        unsafe { std::slice::from_raw_parts(pointer, count) }
    }
}

unsafe fn extend_borrowed<T: Copy>(
    out: &mut Vec<T>,
    pointer: *const T,
    count: usize,
) -> std::ops::Range<usize> {
    let start = out.len();
    // SAFETY: upheld by the caller.
    out.extend_from_slice(unsafe { borrowed(pointer, count) });
    start..out.len()
}

/// Copies a `#[repr(C)]` struct led by `struct_size: usize` when that size
/// matches `allowed_a` or `allowed_b` (both `<= size_of::<T>()`), zero-filling
/// trailing fields. Returns `(value, struct_size)`.
unsafe fn read_versioned<T: Copy>(
    src: *const u8,
    allowed_a: usize,
    allowed_b: usize,
) -> Option<(T, usize)> {
    debug_assert!(allowed_a <= std::mem::size_of::<T>() && allowed_b <= std::mem::size_of::<T>());
    if src.is_null() {
        return None;
    }
    // SAFETY: `src` is non-null and led by `struct_size: usize`.
    let size = unsafe { src.cast::<usize>().read() };
    if size != allowed_a && size != allowed_b {
        return None;
    }
    // SAFETY: `T` is a plain-data `#[repr(C)]` FFI struct valid when zeroed.
    let mut out = unsafe { std::mem::zeroed::<T>() };
    // SAFETY: `size <= size_of::<T>()` and `src` holds at least `size` readable bytes.
    unsafe { std::ptr::copy_nonoverlapping(src, std::ptr::from_mut(&mut out).cast::<u8>(), size) };
    Some((out, size))
}

/// Appends a path's polygon edges to `edges`. None when the contours do not
/// fit the points.
///
/// # Safety
/// The path's arrays must be valid for this call.
unsafe fn path_edges(path: &RawClipPath, edges: &mut Vec<[f32; 4]>) -> Option<ClipPath> {
    // SAFETY: upheld by the caller.
    let points = unsafe { borrowed(path.points, path.point_count) };
    // SAFETY: upheld by the caller.
    let ends = unsafe { borrowed(path.contour_ends, path.contour_count) };
    let first = edges.len();
    let mut start = 0usize;
    for &end in ends {
        let end = end as usize;
        if end <= start || end > points.len() {
            return None;
        }
        let contour = &points[start..end];
        for (index, a) in contour.iter().enumerate() {
            let b = &contour[(index + 1) % contour.len()];
            if a.y != b.y {
                edges.push([a.x as f32, a.y as f32, b.x as f32, b.y as f32]);
            }
        }
        start = end;
    }
    Some(ClipPath {
        first: u32::try_from(first).ok()?,
        count: u32::try_from(edges.len() - first).ok()?,
        even_odd: path.fill == CLIP_PATH_FILL_EVEN_ODD,
    })
}

/// None when a clip's space cannot be inverted (the clip cannot be dropped)
/// or a mutation is not one this build knows.
///
/// # Safety
/// The path clips' arrays must be valid for this call.
unsafe fn resolve_mutations(
    mutations: &[sys::FlutterPlatformViewMutation],
    paths: &[RawClipPath],
    clips: &mut Vec<Clip>,
    edges: &mut Vec<[f32; 4]>,
) -> Option<(Matrix3, f32)> {
    let mut transform = Matrix3::IDENTITY;
    let mut opacity = 1.0f32;
    let mut paths = paths.iter();
    for mutation in mutations {
        match mutation.type_ {
            sys::FlutterPlatformViewMutationType_kFlutterPlatformViewMutationTypeOpacity => {
                // SAFETY: the type tag selects the union member.
                opacity *= unsafe { mutation.__bindgen_anon_1.opacity } as f32;
            }
            sys::FlutterPlatformViewMutationType_kFlutterPlatformViewMutationTypeTransformation => {
                // SAFETY: the type tag selects the union member.
                let matrix =
                    Matrix3::from_flutter(unsafe { &mutation.__bindgen_anon_1.transformation });
                transform = transform.then(&matrix);
            }
            sys::FlutterPlatformViewMutationType_kFlutterPlatformViewMutationTypeClipRect => {
                // SAFETY: the type tag selects the union member.
                let rect = Rect::from_flutter(unsafe { &mutation.__bindgen_anon_1.clip_rect });
                let scene_to_clip = transform.inverse()?;
                clips.push(Clip { scene_to_clip, rect, radii: [[0.0; 2]; 4], path: None });
            }
            sys::FlutterPlatformViewMutationType_kFlutterPlatformViewMutationTypeClipRoundedRect => {
                // SAFETY: the type tag selects the union member.
                let rounded = unsafe { &mutation.__bindgen_anon_1.clip_rounded_rect };
                clips.push(Clip {
                    scene_to_clip: transform.inverse()?,
                    rect: Rect::from_flutter(&rounded.rect),
                    radii: flutter_radii(rounded),
                    path: None,
                });
            }
            MUTATION_CLIP_PATH => {
                // SAFETY: the type tag selects the union member: the bounds.
                let rect = Rect::from_flutter(unsafe { &mutation.__bindgen_anon_1.clip_rect });
                // SAFETY: upheld by the caller.
                let path = unsafe { path_edges(paths.next()?, edges) }?;
                clips.push(Clip {
                    scene_to_clip: transform.inverse()?,
                    rect,
                    radii: [[0.0; 2]; 4],
                    path: Some(path),
                });
            }
            _ => return None,
        }
    }
    // Every path clip belongs to one mutation.
    paths.next().is_none().then_some((transform, opacity))
}

/// # Safety
/// `raw` and every array it points at must stay valid for `'a`.
unsafe fn borrow_scene<'a>(
    raw: &'a RawScene,
    scratch: &'a mut BorrowedSceneScratch,
) -> Option<BorrowedScene<'a>> {
    if raw.struct_size != std::mem::size_of::<RawScene>() {
        return None;
    }
    scratch.entries.clear();
    scratch.clips.clear();
    scratch.path_edges.clear();
    let output_from_scene = Matrix3::from_flutter(&raw.output_from_scene);
    // SAFETY: upheld by the caller for `'a`.
    let rewritten = unsafe { borrowed(raw.rewritten, raw.rewritten_count) };
    if raw.entry_count > 0 && raw.entries.is_null() {
        return None;
    }
    scratch.entries.reserve(raw.entry_count);
    const V1_ENTRY_SIZE: usize = std::mem::offset_of!(RawEntry, direct);
    let mut entry_stride = 0usize;
    let mut total_blits = 0usize;
    for idx in 0..raw.entry_count {
        let (allowed_a, allowed_b) = if idx == 0 {
            (V1_ENTRY_SIZE, std::mem::size_of::<RawEntry>())
        } else {
            (entry_stride, entry_stride)
        };
        // SAFETY: `raw.entries` has `raw.entry_count` contiguous elements of
        // `entry_stride` bytes (established by index 0).
        let src = unsafe { raw.entries.cast::<u8>().add(idx * entry_stride) };
        // SAFETY: `src` points to a valid `RawEntry` prefix of `entry_stride` bytes.
        let (entry, size) = unsafe { read_versioned::<RawEntry>(src, allowed_a, allowed_b) }?;
        entry_stride = size;
        let entry = &entry;
        match entry.kind {
            ENTRY_DIRECT => {
                if entry_stride < std::mem::size_of::<RawEntry>() || entry.direct.is_null() {
                    return None;
                }
                // SAFETY: `entry.direct` is non-null and valid for `'a`.
                let d = unsafe { &*entry.direct };
                if d.struct_size != std::mem::size_of::<RawDirectSlice>() {
                    return None;
                }
                scratch.entries.push(BorrowedEntryMeta::Direct { entry_idx: idx });
            }
            ENTRY_SLICE => {
                let blit_count = if entry.blits.is_null() {
                    0
                } else {
                    entry.blit_count
                };
                total_blits = total_blits.saturating_add(blit_count);
                let linear = Sampling::from_raw(entry.sampling) != Sampling::Nearest;
                scratch.entries.push(BorrowedEntryMeta::Slice {
                    key: entry.slice,
                    bottom_up: entry.slice_bottom_up,
                    storage_width: entry.slice_storage_width,
                    storage_height: entry.slice_storage_height,
                    linear,
                    opacity: if linear {
                        entry.surface_opacity as f32
                    } else {
                        1.0
                    },
                    entry_idx: idx,
                });
            }
            ENTRY_MATERIAL_END => scratch.entries.push(BorrowedEntryMeta::MaterialEnd),
            ENTRY_TEXTURE | ENTRY_WINDOW | ENTRY_MATERIAL_BEGIN | ENTRY_WINDOW_MATERIAL => {
                let first = scratch.clips.len();
                // SAFETY: upheld by the caller.
                let mutations = unsafe { borrowed(entry.mutations, entry.mutation_count) };
                // SAFETY: upheld by the caller.
                let paths = unsafe { borrowed(entry.clip_paths, entry.clip_path_count) };
                // SAFETY: upheld by the caller.
                let (scene_from_local, opacity) = unsafe {
                    resolve_mutations(
                        mutations,
                        paths,
                        &mut scratch.clips,
                        &mut scratch.path_edges,
                    )
                }?;
                let local = EntryLocal {
                    scene_from_local,
                    opacity,
                    clips: first..scratch.clips.len(),
                    sampling: Sampling::from_raw(entry.sampling),
                    freeze: entry.freeze,
                };
                let material = if matches!(entry.kind, ENTRY_MATERIAL_BEGIN | ENTRY_WINDOW_MATERIAL)
                {
                    const V1_SIZE: usize = std::mem::offset_of!(RawMaterial, has_backdrop_group);
                    // SAFETY: struct_size leads RawMaterial; accept both layouts.
                    let (raw_mat, _) = unsafe {
                        read_versioned::<RawMaterial>(
                            entry.material.cast::<u8>(),
                            V1_SIZE,
                            std::mem::size_of::<RawMaterial>(),
                        )
                    }?;
                    Some(Material::from_raw(&raw_mat)?)
                } else {
                    None
                };
                scratch.entries.push(if entry.kind == ENTRY_MATERIAL_BEGIN {
                    let material = material?;
                    BorrowedEntryMeta::MaterialBegin { material, local }
                } else if entry.kind == ENTRY_TEXTURE {
                    BorrowedEntryMeta::Texture {
                        texture_id: entry.texture_id,
                        bounds: Rect::from_flutter(&entry.texture_bounds),
                        local,
                    }
                } else {
                    BorrowedEntryMeta::Window {
                        texture_id: entry.texture_id,
                        texture_bounds: Rect::from_flutter(&entry.texture_bounds),
                        texture_transform: Matrix3::from_flutter(&entry.texture_transform),
                        surface_opacity: entry.surface_opacity as f32,
                        style: WindowStyle {
                            bounds: Rect::from_flutter(&entry.window_bounds),
                            content_bounds: Rect::from_flutter(&entry.content_bounds),
                            material_bounds: entry
                                .has_material_bounds
                                .then(|| Rect::from_flutter(&entry.material_bounds)),
                            radius: entry.radius as f32,
                            frame_color: entry.frame_color,
                            direct_texture: entry.direct_texture,
                        },
                        backdrop: material,
                        local,
                    }
                });
            }
            _ => return None,
        }
    }
    Some(BorrowedScene {
        raw,
        entry_stride,
        output_from_scene,
        rewritten,
        total_blits,
        scratch,
    })
}

/// # Safety
/// `raw` and every array it points at must be valid for this call.
unsafe fn copy_scene(raw: &RawScene, scene: &mut Scene) -> bool {
    // V1 layouts exactly: entries are iterated with this build's stride.
    if raw.struct_size != std::mem::size_of::<RawScene>() {
        return false;
    }
    scene.entries.clear();
    scene.blits.clear();
    scene.clips.clear();
    scene.path_edges.clear();
    scene.rewritten.clear();
    scene.direct_shapes.clear();
    scene.direct_grad_stops.clear();
    scene.direct_clips.clear();
    scene.direct_edges.clear();
    scene.direct_tex_quads.clear();
    scene.direct_images.clear();
    scene.direct_steps.clear();
    scene.view_id = raw.view_id;
    scene.ticket = raw.ticket;
    scene.revision = raw.scene_revision;
    scene.width = raw.width;
    scene.height = raw.height;
    scene.output_from_scene = Matrix3::from_flutter(&raw.output_from_scene);
    // SAFETY: upheld by the caller.
    scene
        .rewritten
        .extend_from_slice(unsafe { borrowed(raw.rewritten, raw.rewritten_count) });
    if raw.entry_count > 0 && raw.entries.is_null() {
        return false;
    }
    const V1_ENTRY_SIZE: usize = std::mem::offset_of!(RawEntry, direct);
    let mut entry_stride = 0usize;
    for idx in 0..raw.entry_count {
        let (allowed_a, allowed_b) = if idx == 0 {
            (V1_ENTRY_SIZE, std::mem::size_of::<RawEntry>())
        } else {
            (entry_stride, entry_stride)
        };
        // SAFETY: `raw.entries` has `raw.entry_count` contiguous elements of
        // `entry_stride` bytes (established by index 0).
        let src = unsafe { raw.entries.cast::<u8>().add(idx * entry_stride) };
        // SAFETY: `src` points to a valid `RawEntry` prefix of `entry_stride` bytes.
        let Some((entry, size)) = (unsafe { read_versioned::<RawEntry>(src, allowed_a, allowed_b) })
        else {
            return false;
        };
        entry_stride = size;
        let entry = &entry;
        match entry.kind {
            ENTRY_DIRECT => {
                if entry.direct.is_null() {
                    return false;
                }
                // SAFETY: `entry.direct` is non-null and valid for this call.
                let d = unsafe { &*entry.direct };
                if d.struct_size != std::mem::size_of::<RawDirectSlice>() {
                    return false;
                }
                // SAFETY: upheld by the caller.
                let direct = unsafe {
                    SceneEntry::Direct(DirectRanges {
                        shapes: extend_borrowed(&mut scene.direct_shapes, d.shapes, d.shape_count),
                        grad_stops: extend_borrowed(
                            &mut scene.direct_grad_stops,
                            d.grad_stops,
                            d.grad_stop_count,
                        ),
                        clips: extend_borrowed(&mut scene.direct_clips, d.clips, d.clip_count),
                        edges: extend_borrowed(&mut scene.direct_edges, d.edges, d.edge_count),
                        tex_quads: extend_borrowed(
                            &mut scene.direct_tex_quads,
                            d.tex_quads,
                            d.tex_quad_count,
                        ),
                        images: extend_borrowed(&mut scene.direct_images, d.images, d.image_count),
                        steps: extend_borrowed(&mut scene.direct_steps, d.steps, d.step_count),
                    })
                };
                scene.entries.push(direct);
            }
            ENTRY_SLICE => {
                // SAFETY: upheld by the caller.
                let blits =
                    unsafe { extend_borrowed(&mut scene.blits, entry.blits, entry.blit_count) };
                let linear = Sampling::from_raw(entry.sampling) != Sampling::Nearest;
                scene.entries.push(SceneEntry::Slice {
                    key: entry.slice,
                    bottom_up: entry.slice_bottom_up,
                    storage_width: entry.slice_storage_width,
                    storage_height: entry.slice_storage_height,
                    linear,
                    opacity: if linear {
                        entry.surface_opacity as f32
                    } else {
                        1.0
                    },
                    blits,
                });
            }
            ENTRY_MATERIAL_END => scene.entries.push(SceneEntry::MaterialEnd),
            ENTRY_TEXTURE | ENTRY_WINDOW | ENTRY_MATERIAL_BEGIN | ENTRY_WINDOW_MATERIAL => {
                let first = scene.clips.len();
                // SAFETY: upheld by the caller.
                let mutations = unsafe { borrowed(entry.mutations, entry.mutation_count) };
                // SAFETY: upheld by the caller.
                let paths = unsafe { borrowed(entry.clip_paths, entry.clip_path_count) };
                // SAFETY: upheld by the caller.
                let Some((scene_from_local, opacity)) = (unsafe {
                    resolve_mutations(mutations, paths, &mut scene.clips, &mut scene.path_edges)
                }) else {
                    return false;
                };
                let local = EntryLocal {
                    scene_from_local,
                    opacity,
                    clips: first..scene.clips.len(),
                    sampling: Sampling::from_raw(entry.sampling),
                    freeze: entry.freeze,
                };
                let material = if matches!(entry.kind, ENTRY_MATERIAL_BEGIN | ENTRY_WINDOW_MATERIAL)
                {
                    const V1_SIZE: usize = std::mem::offset_of!(RawMaterial, has_backdrop_group);
                    // SAFETY: struct_size leads RawMaterial; accept both the
                    // previous layout (without backdrop_group) and the current
                    // one by copying only the prefix the engine initialized.
                    let Some((raw, _)) = (unsafe {
                        read_versioned::<RawMaterial>(
                            entry.material.cast::<u8>(),
                            V1_SIZE,
                            std::mem::size_of::<RawMaterial>(),
                        )
                    }) else {
                        return false;
                    };
                    let Some(material) = Material::from_raw(&raw) else {
                        return false;
                    };
                    Some(material)
                } else {
                    None
                };
                scene.entries.push(if entry.kind == ENTRY_MATERIAL_BEGIN {
                    let Some(material) = material else {
                        return false;
                    };
                    SceneEntry::MaterialBegin { material, local }
                } else if entry.kind == ENTRY_TEXTURE {
                    SceneEntry::Texture {
                        texture_id: entry.texture_id,
                        bounds: Rect::from_flutter(&entry.texture_bounds),
                        local,
                    }
                } else {
                    SceneEntry::Window {
                        texture_id: entry.texture_id,
                        texture_bounds: Rect::from_flutter(&entry.texture_bounds),
                        texture_transform: Matrix3::from_flutter(&entry.texture_transform),
                        surface_opacity: entry.surface_opacity as f32,
                        style: WindowStyle {
                            bounds: Rect::from_flutter(&entry.window_bounds),
                            content_bounds: Rect::from_flutter(&entry.content_bounds),
                            material_bounds: entry
                                .has_material_bounds
                                .then(|| Rect::from_flutter(&entry.material_bounds)),
                            radius: entry.radius as f32,
                            frame_color: entry.frame_color,
                            direct_texture: entry.direct_texture,
                        },
                        backdrop: material,
                        local,
                    }
                });
            }
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_composition_applies_right_operand_first() {
        let translate = Matrix3([1.0, 0.0, 10.0, 0.0, 1.0, 20.0, 0.0, 0.0, 1.0]);
        let scale = Matrix3([2.0, 0.0, 0.0, 0.0, 3.0, 0.0, 0.0, 0.0, 1.0]);
        // translate * scale maps (1, 1) to (12, 23).
        let m = translate.then(&scale).0;
        assert_eq!((m[0] + m[1] + m[2], m[3] + m[4] + m[5]), (12.0, 23.0));
        let inverse = translate.then(&scale).inverse().unwrap().0;
        let x = inverse[0] * 12.0 + inverse[1] * 23.0 + inverse[2];
        let y = inverse[3] * 12.0 + inverse[4] * 23.0 + inverse[5];
        assert!((x - 1.0).abs() < 1e-5 && (y - 1.0).abs() < 1e-5);
    }

    #[test]
    fn raw_layout_matches_the_c_header() {
        // Checked against the fork's embedder.h on x86-64 and AArch64 (LP64).
        assert_eq!(std::mem::size_of::<SliceKey>(), 16);
        assert_eq!(std::mem::size_of::<SliceWriter>(), 40);
        assert_eq!(std::mem::size_of::<SliceBlit>(), 64);
        assert_eq!(std::mem::size_of::<RawEntry>(), 368);
        assert_eq!(std::mem::offset_of!(RawEntry, direct), 360);
        assert_eq!(std::mem::size_of::<DirectClip>(), 64);
        assert_eq!(std::mem::size_of::<DirectGradStop>(), 20);
        assert_eq!(std::mem::size_of::<DirectShape>(), 132);
        assert_eq!(std::mem::size_of::<DirectTexQuad>(), 84);
        assert_eq!(std::mem::size_of::<DirectImage>(), 64);
        assert_eq!(std::mem::size_of::<DirectStep>(), 20);
        assert_eq!(std::mem::size_of::<RawDirectSlice>(), 120);
        assert_eq!(std::mem::offset_of!(RawEntry, material), 336);
        assert_eq!(std::mem::offset_of!(RawEntry, clip_paths), 352);
        assert_eq!(std::mem::size_of::<RawClipPath>(), 40);
        assert_eq!(std::mem::size_of::<RawMaterial>(), 480);
        assert_eq!(std::mem::offset_of!(RawMaterial, has_frozen_frost), 344);
        assert_eq!(std::mem::offset_of!(RawMaterial, has_backdrop_group), 464);
        assert_eq!(std::mem::offset_of!(RawMaterial, backdrop_group), 472);
        assert_eq!(std::mem::offset_of!(RawMaterial, frozen_frost), 352);
        assert_eq!(
            std::mem::offset_of!(RawMaterial, frozen_frost_bottom_up),
            368
        );
        assert_eq!(
            std::mem::offset_of!(RawMaterial, frozen_frost_storage_width),
            372
        );
        assert_eq!(std::mem::offset_of!(RawMaterial, frozen_frost_width), 380);
        assert_eq!(std::mem::offset_of!(RawMaterial, frozen_frost_rect), 392);
        assert_eq!(std::mem::offset_of!(RawMaterial, frozen_overlay), 424);
        assert_eq!(std::mem::offset_of!(RawMaterial, frozen_opacity), 456);
        assert_eq!(std::mem::offset_of!(RawMaterial, content_clip), 56);
        assert_eq!(std::mem::offset_of!(RawMaterial, backdrop_token), 96);
        assert_eq!(std::mem::offset_of!(RawMaterial, shape), 120);
        assert_eq!(std::mem::offset_of!(RawMaterial, tint), 248);
        assert_eq!(
            std::mem::offset_of!(RawMaterial, opposite_light_strength),
            328
        );
        assert_eq!(std::mem::offset_of!(RawEntry, texture_id), 64);
        assert_eq!(std::mem::offset_of!(RawEntry, sampling), 176);
        assert_eq!(std::mem::offset_of!(RawEntry, surface_opacity), 184);
        assert_eq!(std::mem::offset_of!(RawEntry, frame_color), 312);
        assert_eq!(std::mem::offset_of!(RawEntry, mutations), 328);
        assert_eq!(std::mem::size_of::<RawScene>(), 144);
        assert_eq!(std::mem::offset_of!(RawScene, entries), 120);
        assert_eq!(std::mem::offset_of!(RawScene, rewritten), 136);
        assert_eq!(std::mem::size_of::<SliceWriterVk>(), 56);
        assert_eq!(std::mem::size_of::<RawComposer>(), 104);
        assert_eq!(std::mem::offset_of!(RawComposer, resolve_texture_vk), 80);
        assert_eq!(std::mem::offset_of!(RawComposer, return_textures_vk), 96);
        assert_eq!(std::mem::offset_of!(TextureImageVk, has_presentation), 36);
        assert_eq!(std::mem::offset_of!(TextureImageVk, presentation), 40);
        assert_eq!(std::mem::size_of::<TextureImageVk>(), 168);
        assert_eq!(std::mem::offset_of!(RawComposer, acquire_writer_vk), 72);
        assert_eq!(std::mem::offset_of!(RawComposer, prepare_gles_read), 56);
        assert_eq!(std::mem::offset_of!(RawComposer, pin_backdrop), 64);
    }

    #[test]
    fn borrow_matches_copy_into_with_zero_copy_arrays() {
        let blits = [
            SliceBlit {
                source: [0.0, 0.0, 100.0, 50.0],
                destination: [10.0, 20.0, 110.0, 70.0],
            },
            SliceBlit {
                source: [0.0, 50.0, 100.0, 100.0],
                destination: [10.0, 70.0, 110.0, 120.0],
            },
        ];
        let shapes = [DirectShape {
            kind: 1,
            aa: 1,
            even_odd: 0,
            tile_mode: 0,
            clip_first: 0,
            clip_count: 1,
            grad_first: 0,
            grad_count: 2,
            edge_first: 0,
            edge_count: 0,
            rect: [0.0, 0.0, 200.0, 100.0],
            radii: [8.0; 8],
            rgba: [0.2, 0.4, 0.6, 1.0],
            stroke_width: 0.0,
            blur_sigma: 0.0,
            opacity: 1.0,
            grad_pts: [0.0, 0.0, 200.0, 100.0],
        }];
        let grad_stops = [
            DirectGradStop {
                rgba: [1.0, 0.0, 0.0, 1.0],
                stop: 0.0,
            },
            DirectGradStop {
                rgba: [0.0, 0.0, 1.0, 1.0],
                stop: 1.0,
            },
        ];
        let clips = [DirectClip {
            kind: 0,
            even_odd: 0,
            edge_first: 0,
            edge_count: 0,
            rect: [0.0, 0.0, 500.0, 500.0],
            radii: [0.0; 8],
        }];
        let edges = [[0.0_f32, 0.0, 10.0, 20.0]];
        let tex_quads = [DirectTexQuad {
            mode: 1,
            image_idx: 0,
            nearest: 0,
            strict: 0,
            clip_first: 0,
            clip_count: 1,
            use_alpha_channel: 1,
            gamma_correct: 0,
            dst: [5.0, 5.0, 25.0, 25.0],
            src: [0.0, 0.0, 20.0, 20.0],
            rgba: [1.0, 1.0, 1.0, 1.0],
            blur_sigma: 0.0,
        }];
        let images = [DirectImage {
            image: 0x1111,
            image_view: 0x2222,
            format: 37,
            layout: 5,
            width: 64,
            height: 64,
            content_id: 99,
            retain: None,
            release: None,
            user_data: std::ptr::null_mut(),
        }];
        let steps = [
            DirectStep {
                is_tex: 0,
                image_idx: 0,
                nearest: 0,
                first: 0,
                count: 1,
            },
            DirectStep {
                is_tex: 1,
                image_idx: 0,
                nearest: 0,
                first: 0,
                count: 1,
            },
        ];
        let raw_direct = RawDirectSlice {
            struct_size: std::mem::size_of::<RawDirectSlice>(),
            shape_count: shapes.len(),
            shapes: shapes.as_ptr(),
            grad_stop_count: grad_stops.len(),
            grad_stops: grad_stops.as_ptr(),
            clip_count: clips.len(),
            clips: clips.as_ptr(),
            edge_count: edges.len(),
            edges: edges.as_ptr(),
            tex_quad_count: tex_quads.len(),
            tex_quads: tex_quads.as_ptr(),
            image_count: images.len(),
            images: images.as_ptr(),
            step_count: steps.len(),
            steps: steps.as_ptr(),
        };
        let rewritten = [SliceKey {
            allocation: 42,
            generation: 7,
        }];
        // SAFETY: `RawEntry` is a `#[repr(C)]` plain-data FFI struct.
        let mut slice_entry: RawEntry = unsafe { std::mem::zeroed() };
        slice_entry.struct_size = std::mem::size_of::<RawEntry>();
        slice_entry.kind = ENTRY_SLICE;
        slice_entry.slice = SliceKey {
            allocation: 1,
            generation: 2,
        };
        slice_entry.slice_storage_width = 100;
        slice_entry.slice_storage_height = 100;
        slice_entry.blit_count = blits.len();
        slice_entry.blits = blits.as_ptr();
        slice_entry.sampling = 1;
        slice_entry.surface_opacity = 0.75;

        // SAFETY: `RawEntry` is a `#[repr(C)]` plain-data FFI struct.
        let mut direct_entry: RawEntry = unsafe { std::mem::zeroed() };
        direct_entry.struct_size = std::mem::size_of::<RawEntry>();
        direct_entry.kind = ENTRY_DIRECT;
        direct_entry.direct = &raw_direct;

        let entries = [slice_entry, direct_entry];
        let raw_scene = RawScene {
            struct_size: std::mem::size_of::<RawScene>(),
            view_id: 3,
            ticket: 19,
            scene_revision: 55,
            width: 1080,
            height: 2400,
            output_from_scene: sys::FlutterTransformation {
                scaleX: 1.0,
                skewX: 0.0,
                transX: 0.0,
                skewY: 0.0,
                scaleY: 1.0,
                transY: 0.0,
                pers0: 0.0,
                pers1: 0.0,
                pers2: 1.0,
            },
            entry_count: entries.len(),
            entries: entries.as_ptr(),
            rewritten_count: rewritten.len(),
            rewritten: rewritten.as_ptr(),
        };

        // SAFETY: `raw_scene` and all referenced arrays live for the test scope.
        let source = unsafe { SceneSource::new(&raw_scene) };
        let mut copied = Scene::default();
        assert!(source.copy_into(&mut copied));

        let mut scratch = BorrowedSceneScratch::default();
        let borrowed = source.borrow(&mut scratch).expect("valid scene borrows");
        assert_eq!(borrowed.view_id(), copied.view_id);
        assert_eq!(borrowed.ticket(), copied.ticket);
        assert_eq!(borrowed.revision(), copied.revision);
        assert_eq!(borrowed.width(), copied.width);
        assert_eq!(borrowed.height(), copied.height);
        assert_eq!(borrowed.output_from_scene(), copied.output_from_scene);
        assert_eq!(borrowed.rewritten(), copied.rewritten.as_slice());
        assert!(std::ptr::eq(borrowed.rewritten().as_ptr(), rewritten.as_ptr()));
        assert_eq!(borrowed.entry_count(), copied.entries.len());
        assert_eq!(borrowed.total_blits(), copied.blits.len());

        let borrowed_entries: Vec<_> = borrowed.entries().collect();
        match borrowed_entries[0] {
            BorrowedSceneEntry::Slice {
                key,
                linear,
                opacity,
                blits: b,
                ..
            } => {
                assert_eq!(key, slice_entry.slice);
                assert!(linear);
                assert_eq!(opacity, 0.75);
                assert_eq!(b, &blits);
                assert!(std::ptr::eq(b.as_ptr(), blits.as_ptr()));
            }
            other => panic!("expected Slice entry, got {other:?}"),
        }
        match borrowed_entries[1] {
            BorrowedSceneEntry::Direct(d) => {
                let SceneEntry::Direct(ref ranges) = copied.entries[1] else {
                    panic!("expected copied Direct entry");
                };
                assert_eq!(d, copied.direct_slice(ranges));
                assert!(std::ptr::eq(d.shapes.as_ptr(), shapes.as_ptr()));
                assert!(std::ptr::eq(d.grad_stops.as_ptr(), grad_stops.as_ptr()));
                assert!(std::ptr::eq(d.clips.as_ptr(), clips.as_ptr()));
                assert!(std::ptr::eq(d.edges.as_ptr(), edges.as_ptr()));
                assert!(std::ptr::eq(d.tex_quads.as_ptr(), tex_quads.as_ptr()));
                assert!(std::ptr::eq(d.images.as_ptr(), images.as_ptr()));
                assert!(std::ptr::eq(d.steps.as_ptr(), steps.as_ptr()));
            }
            other => panic!("expected Direct entry, got {other:?}"),
        }
    }
}
