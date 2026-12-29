//! Stagecraft, Denial's Vulkan scene composer (docs/STAGECRAFT.md). The
//! engine half is the Flutter fork's layered mode: it cuts each frame into
//! slices and stages them (`DenialStageScene`, embedder.h); this module draws
//! them. Wherever Vulkan opens the GPU, Denial renders with Vulkan alone: the
//! engine renders the shell with Impeller Vulkan on this module's device and
//! queue, into private slice images, and the composer draws each output frame
//! from them. Where Vulkan cannot open the GPU there
//! is no composer and everything renders with GLES; never half of each.
//!
//! Each output frame it can describe, the engine stages as an ordered list of
//! slices, client textures and windows; the composer draws that list into the
//! output buffer. A frame it cannot describe the engine composes itself, with
//! Vulkan, into composer storage (`engine_frames`).
//!
//! Synchronization:
//! - Slices are written on the composer's queue before the submission that
//!   shows them.
//! - Vulkan only reads client buffers, in `GENERAL` layout with FOREIGN
//!   ownership acquired and released in the same submission.
//! - Before GLES samples composer storage itself, its context waits for the
//!   last Vulkan submission (`prepare_gles_read`), and the next submission
//!   waits for that GLES work.
//! - The completion sync_file of a submission is the frame's fence for KMS,
//!   cross-GPU transfer and client buffer release.
//! - Within one raster transaction the last fence covers every earlier
//!   frame: a submission after a GLES present waits for GLES, and a GLES
//!   present after a submission waits for Vulkan. Client buffers sampled by
//!   either are released on that last fence.
//!
//! Backdrop materials (blur, glass) are drawn natively (`material.rs`): the
//! frame copies the target as drawn so far, blurs it into a frost and draws
//! the material from it, all within the frame's one submission. A frost is
//! kept per view and material and reused while the engine reports no damage
//! in its region, or its backdrop token says the scene below is unchanged.
//!
//! A frame redraws only what the engine reports changed since its output
//! buffer was last presented (the damage GLES composes and the scanout copy
//! takes), grown by the region of every frost made again; the rest of the
//! buffer keeps its pixels.

pub mod client_buffer;
pub mod client_visibility;
pub mod fast_map;
mod gl_api;
pub mod mapped_shm;
pub mod native_window;
pub mod native_window_pool;
pub mod surface_feedback;

pub use client_buffer::{DamageHistory, ExternalTextureSource, ShmPixelsId, ShmTextureFrame};
pub use gl_api::GlApi;
use smithay::backend::allocator::Buffer as _;
use smithay::backend::egl::display::EGLDisplayHandle;
use smithay::backend::renderer::gles::ffi as gl;

/// Scene ids of the cursor: its window and its texture.
pub mod cursor {
    pub const WINDOW: u64 = 1 << 61;
    pub const TEXTURE: i64 = (1 << 62) | WINDOW as i64;
}

/// What a window texture's copy does: the surface's own conversion into the
/// scene and its alpha mode, then its app's look.
#[derive(Clone)]
pub struct Grade {
    pub transform: Option<denial_color::color_space::SurfaceTransform>,
    pub alpha: denial_color::color_space::AlphaMode,
    pub look: Option<Arc<denial_color::output_color::Lut>>,
}

impl Grade {
    pub fn same(&self, other: &Self) -> bool {
        self.transform == other.transform
            && self.alpha == other.alpha
            && match (&self.look, &other.look) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    /// Converted HDR or extended content keeps more than 8 bits.
    pub fn float(&self) -> bool {
        self.transform.is_some_and(|transform| transform.float)
    }
}

#[path = "backdrop_sample.rs"]
pub mod backdrop_sample;
#[path = "batch_direct.rs"]
mod batch_direct;
pub use batch_direct::bench_support as batch_direct_bench;
#[path = "convert.rs"]
mod convert;
#[path = "device.rs"]
mod device;
#[path = "fast_hasher.rs"]
mod fast_hasher;
#[path = "material.rs"]
mod material;
#[path = "memory_ledger.rs"]
mod memory_ledger;
#[path = "path_simd.rs"]
mod path_simd;
#[path = "pipeline_store.rs"]
mod pipeline_store;
#[path = "plane_candidates.rs"]
pub mod plane_candidates;
#[doc(hidden)]
#[path = "quad_clip_simd.rs"]
pub mod quad_clip_simd;
#[path = "record.rs"]
mod record;
#[path = "rotation.rs"]
mod rotation;
#[path = "shell_queue.rs"]
mod shell_queue;
#[path = "slice_pool.rs"]
mod slice_pool;

use fast_map::FastHashMap as HashMap;
use std::hash::{Hash, Hasher};

#[doc(hidden)]
pub use device::BindlessTable;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use denial_flutter_engine::scene::{
    BLEND_DST, BLEND_SRC, BLEND_SRC_OVER, BorrowedDirectSlice, BorrowedScene, BorrowedSceneEntry,
    BorrowedSceneScratch, Clip, Matrix3, Rect, Sampling, SceneSource, SliceKey, SliceWriterVk,
};
use denial_flutter_engine::sys;
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf, WeakDmabuf};
use smithay::backend::allocator::gbm::{GbmBuffer, GbmDevice};
use smithay::backend::allocator::{Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use tracing::{info, warn};

pub use convert::ConvertKey;
pub use device::Image;
pub use device::ShellDevice;
use device::{
    Batch, DirectFrostSource, Frame, FrostChain, Gpu, Layers, LookUpload, MAX_FRAMES, MaterialStep,
    Merge, Step,
    Upload, Usage, WindowDraw,
};
use material::Frost;
pub use record::Placement;
#[doc(hidden)]
pub use record::bench_support;
pub use rotation::RotationLayer;
use record::{ClipRecord, ClipSpan, Draw, FrostPlan, Glass};
pub use shell_queue::instance_proc as shell_instance_proc;
use slice_pool::SlicePool;

use denial_color::output_color::Lut;

/// Whether this session renders in hardware and so tries the composer.
pub fn requested() -> bool {
    denial_core::composer::VULKAN_COMPOSER.load(Ordering::Relaxed)
}

/// The client buffer formats to advertise on the GPU behind the DRM node
/// `device_number`, out of what GLES imports (`formats`): with the composer,
/// only layouts it can sample (`device::sampled_client_formats`).
pub fn client_formats(
    device_number: libc::dev_t,
    formats: smithay::backend::allocator::format::FormatSet,
) -> smithay::backend::allocator::format::FormatSet {
    if !requested() {
        return formats;
    }
    match device::sampled_client_formats(device_number, &formats) {
        Ok(sampled) => {
            let dropped = formats.iter().count() - sampled.iter().count();
            tracing::info!(
                dropped,
                "client buffer layouts limited to what Stagecraft samples"
            );
            sampled
        }
        Err(error) => {
            tracing::warn!(%error, "client buffer layouts stay as GLES imports them");
            formats
        }
    }
}

/// Blocks until a completion fence signals. Failure paths only.
pub fn wait_completion(fence: &OwnedFd) {
    device::wait_fd(fence.as_fd(), -1);
}

/// Whether `fence` has signalled. Does not wait.
pub fn signalled(fence: &OwnedFd) -> bool {
    device::wait_fd(fence.as_fd(), 0)
}

/// A copy of `fence` for another waiter, or None once it signalled. A
/// failed copy waits for the fence here: a dependency is never dropped.
fn share(fence: &OwnedFd) -> Option<OwnedFd> {
    if device::wait_fd(fence.as_fd(), 0) {
        return None;
    }
    match fence.try_clone() {
        Ok(copy) => Some(copy),
        Err(error) => {
            warn!(%error, "could not share a Stagecraft fence; waiting on the CPU");
            device::wait_fd(fence.as_fd(), -1);
            None
        }
    }
}

/// The target pixels each engine damage rect touches.
fn target_damage(
    rects: &[sys::FlutterRect],
    output_from_scene: Matrix3,
    size: (u32, u32),
) -> impl Iterator<Item = [i32; 4]> + '_ {
    rects.iter().map(move |rect| {
        record::target_pixels(
            &output_from_scene,
            [rect.left, rect.top, rect.right, rect.bottom],
            size,
        )
    })
}

/// Whether any of `damage` touches where `bounds` (a draw's) and `region`
/// (what a frost reads) meet.
fn damage_reaches(damage: &[[i32; 4]], bounds: [i32; 4], region: [i32; 4]) -> bool {
    let read = record::pixels_intersect(bounds, region);
    !record::pixels_empty(read)
        && damage
            .iter()
            .any(|&rect| record::pixels_overlap(rect, read))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long a submission waits for a frame when all are in flight. Frames
/// complete within a refresh or two; past this the GPU is stuck.
const FRAME_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A client import unused for this many submissions is released: each live
/// shared import costs every submission (~0.7 µs on RADV), and re-importing
/// costs about 20 submissions' worth. An import whose buffer the client
/// destroyed goes at the next reap, submissions or not: the image holds only
/// Vulkan's own reference, never the client's `Dmabuf`.
const CLIENT_IMPORT_IDLE_SUBMITS: u64 = 64;

/// One version of a slice's storage.
struct Slice<I = Image> {
    image: Arc<I>,
    /// The engine still references this version.
    engine_ref: bool,
    /// The last submission that sampled it.
    last_serial: u64,
}

struct ClientImport {
    image: Arc<Image>,
    /// View that last sampled this import, and its composed submission serial.
    view_id: i64,
    last_view_serial: u64,
}

fn retain_client_import(
    view_serials: &HashMap<i64, u64>,
    view_id: i64,
    last_view_serial: u64,
) -> bool {
    view_serials
        .get(&view_id)
        .copied()
        .unwrap_or(0)
        .saturating_sub(last_view_serial)
        < CLIENT_IMPORT_IDLE_SUBMITS
}

/// A texture's SHM pixels, copied into an image of its own. Retired like
/// client imports, after `CLIENT_IMPORT_IDLE_SUBMITS` unused.
struct ShmImport {
    image: Arc<Image>,
    /// What a submitted upload left in it; None before the first.
    pixels: Option<crate::ShmPixelsId>,
    last_serial: u64,
}

/// What the frame must do on the handler's side once it is submitted.
pub struct SampledClient {
    pub texture_id: i64,
    pub generation: u64,
    pub source: crate::ExternalTextureSource,
}

impl SampledClient {
    /// Feeds the buffer into `state`: its storage and the revision of its
    /// pixels.
    fn hash_content(&self, state: &mut record::FastHasher) {
        state.write_i64(self.texture_id);
        state.write_u64(self.generation);
        match &self.source {
            crate::ExternalTextureSource::Dmabuf { dmabuf, .. } => dmabuf.weak().hash(state),
            crate::ExternalTextureSource::Shm(_) => state.write_u8(0),
        }
    }
}

/// What a slice version holds: a rewrite renders a new generation.
fn slice_content(key: &SliceKey) -> u64 {
    let mut content = record::FastHasher::new();
    content.write_u64(key.allocation);
    content.write_u64(key.generation);
    content.finish()
}

/// A submitted frame.
pub struct Submitted {
    /// Its completion; None when it already completed.
    pub completion: Option<OwnedFd>,
    /// Scene pixels it changed beyond the engine's damage, which the frame's
    /// damage must take for the scanout copy and the other buffers.
    pub added: Option<sys::FlutterRect>,
}

/// Outcome of [`SceneComposer::submit_or_skip`].
pub enum SubmitOutcome {
    Submitted(Submitted),
    /// The view already shows this exact frame: empty frame damage, no new
    /// frosts, uploads, merges, or direct scanout, and the caller did not
    /// require a present. Nothing was submitted to Vulkan.
    Unchanged,
}

/// Outcome of [`SceneComposer::replay_retained`].
pub enum ReplayOutcome {
    /// The retained scene was re-resolved with fresh client buffer(s) and
    /// submitted natively in Vulkan without waking Flutter.
    Submitted {
        submitted: Submitted,
        clients: Vec<SampledClient>,
        credits: Vec<SampledClient>,
        frame_damage: Vec<sys::FlutterRect>,
        buffer_damage: Vec<sys::FlutterRect>,
        shows_cursor: bool,
        direct: Option<plane_candidates::Direct>,
    },
    /// Every tracked client buffer matched the previously presented scene and
    /// no fresh frosts were required (`must_present` was false).
    Unchanged {
        clients: Vec<SampledClient>,
        credits: Vec<SampledClient>,
    },
    /// No compatible retained scene exists (missing, invalidated, client
    /// geometry/grade/type changed, or a GLES wait is owed). Caller falls back
    /// to Flutter.
    Fallback,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LayerRegion {
    pub(crate) bounds: [i32; 4],
    pub(crate) content: u64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LayerRegions {
    pub(crate) items: [LayerRegion; record::DRAW_LAYERS],
    pub(crate) count: u8,
}

#[derive(Clone)]
struct TrackedLayerSpec {
    sampled_texture_id: i64,
    quad: [f32; 4],
    uv: [[f32; 2]; 3],
    limits: [f32; 4],
    opacity: f32,
    grade: record::ClientGrade,
    size: (u32, u32),
    target_bounds: [i32; 4],
    opaque: bool,
    ycbcr: bool,
    /// The matrix of a layer sampled as its planes (`device::Chroma`).
    planes: Option<u32>,
    generation: u64,
    backing: Backing,
}

#[derive(Clone)]
enum TrackedClientKind {
    Single {
        sampled_texture_id: i64,
        image_ptr: usize,
        opaque: bool,
        ycbcr: bool,
        generation: u64,
        backing: Backing,
    },
    Layered {
        total_layers: usize,
        kept: [bool; record::DRAW_LAYERS],
        layers: Vec<TrackedLayerSpec>,
    },
}

/// Per-client-draw metadata captured during `stage` so eligible composed
/// frames can be retained and replayed without waking Flutter when only client
/// buffers update.
#[derive(Clone)]
struct TrackedClientSpec {
    scene_texture_id: i64,
    bounds: Rect,
    scene_from_texture: Matrix3,
    target_bounds: [i32; 4],
    draw_index: u32,
    size: (u32, u32),
    placement: Placement,
    grade: record::ClientGrade,
    look: Option<Weak<Lut>>,
    unseen_textures: Vec<i64>,
    kind: TrackedClientKind,
}

#[derive(Clone)]
struct RetainedLayerState {
    sampled_texture_id: i64,
    quad: [f32; 4],
    uv: [[f32; 2]; 3],
    limits: [f32; 4],
    opacity: f32,
    grade: record::ClientGrade,
    size: (u32, u32),
    target_bounds: [i32; 4],
    opaque: bool,
    ycbcr: bool,
    planes: Option<u32>,
    last_generation: u64,
    last_backing: Backing,
}

#[derive(Clone)]
enum RetainedClientKind {
    Single {
        sampled_texture_id: i64,
        opaque: bool,
        ycbcr: bool,
        last_generation: u64,
        last_backing: Backing,
    },
    Layered {
        total_layers: usize,
        kept: [bool; record::DRAW_LAYERS],
        layers: Vec<RetainedLayerState>,
    },
}

#[derive(Clone)]
struct RetainedClient {
    scene_texture_id: i64,
    bounds: Rect,
    scene_from_texture: Matrix3,
    target_bounds: [i32; 4],
    visible: bool,
    size: (u32, u32),
    placement: Placement,
    grade: record::ClientGrade,
    look: Option<Weak<Lut>>,
    unseen_textures: Vec<i64>,
    kind: RetainedClientKind,
}

impl RetainedClient {
    fn tracks_texture(&self, texture_id: i64) -> bool {
        if self.scene_texture_id == texture_id
            || crate::native_window::surface_texture(self.scene_texture_id) == texture_id
            || self.unseen_textures.contains(&texture_id)
        {
            return true;
        }
        match &self.kind {
            RetainedClientKind::Single {
                sampled_texture_id, ..
            } => *sampled_texture_id == texture_id,
            RetainedClientKind::Layered { layers, .. } => layers
                .iter()
                .any(|layer| layer.sampled_texture_id == texture_id),
        }
    }
}

#[derive(Clone, Copy)]
enum RetainedStepBinding {
    Batch { step_idx: usize, client_idx: usize },
    Window { step_idx: usize, client_idx: usize },
}

impl RetainedStepBinding {
    fn step_idx(self) -> usize {
        match self {
            Self::Batch { step_idx, .. } | Self::Window { step_idx, .. } => step_idx,
        }
    }
}

/// How a retained direct-scanout + overlay scene sources its primary KMS plane.
#[derive(Clone)]
enum RetainedDirectKind {
    /// Inset client body on the primary plane (`cover_client_idx`), backing
    /// strip and shell chrome on the overlay plane.
    Strip {
        cover_client_idx: usize,
        cover_layer_idx: Option<usize>,
    },
    /// Dedicated static hardware underlay (`steps[0..split_step]`) baked on
    /// the primary plane, desktop and apps (`steps[split_step..]`) on the
    /// transparent overlay plane.
    Underlay {
        split_step: usize,
        underlay_key: u64,
    },
}

/// Snapshot of a pure-Vulkan composed `Staged` scene taken before per-submit
/// frost resolution and post-frost culling mutate it.
///
/// Holds Stagecraft-owned slice `Arc<Image>`s and refcounted Impeller
/// `DirectImage` `Arc<Image>`s for `Step::TexQuads` (retained via
/// `DenialDirectTextureRetain`, immutable while Flutter is idle, and released
/// immediately when replaced, invalidated, or shut down), with zero client
/// buffers, zero client `Arc<Image>`s, and zero app LUT `Arc<Image>`s.
/// Direct-scanout + overlay metadata retained beside a `RetainedScene` for
/// inset mobile apps with a backing strip or static hardware underlays,
/// enabling zero-Flutter replay while the primary KMS plane holds either the
/// client body or the baked underlay buffer.
#[derive(Clone)]
struct RetainedDirect {
    kind: RetainedDirectKind,
    serial: u64,
    template: plane_candidates::Direct,
}

/// Pure invariant check for `State::underlay_replay_valid`: the imported
/// underlay image must exist at `size`, `underlay_baked` must hold
/// `underlay_key`, and the active underlay epoch must match `(split_step,
/// underlay_key)`.
fn underlay_state_matches(
    underlay_size: Option<(u32, u32)>,
    baked: Option<(u64, u64)>,
    active_epoch: Option<(usize, u64, u64)>,
    size: (u32, u32),
    split_step: usize,
    underlay_key: u64,
) -> bool {
    underlay_size == Some(size)
        && baked.is_some_and(|(baked_key, _)| baked_key == underlay_key)
        && active_epoch.is_some_and(|(active_split, active_key, _)| {
            active_split == split_step && active_key == underlay_key
        })
}

/// Whether `direct` uses Stagecraft's retained scene replay path (inset backing
/// strip or static hardware underlay with an active overlay) rather than
/// zero-Stagecraft client direct-scanout bypass.
fn direct_eligible_for_retained(direct: &plane_candidates::Direct) -> bool {
    if direct.overlay.is_none() {
        return false;
    }
    match (direct.strip.is_some(), direct.underlay.is_some()) {
        (true, false) => true,
        (false, true) => direct.transparent && direct.overlay_extra.is_none(),
        _ => false,
    }
}

#[derive(Default)]
struct RetainedScene {
    id: u64,
    view_id: i64,
    size: (u32, u32),
    output_from_scene: Matrix3,
    scene_revision: u64,
    draws: Vec<Draw>,
    glasses: Vec<Glass>,
    clips: Vec<ClipRecord>,
    edges: Vec<[f32; 4]>,
    shapes: Vec<record::Shape>,
    grad_stops: Vec<record::GradStop>,
    tex_quads: Vec<record::TexQuad>,
    grades: Vec<record::ColorGrade>,
    direct_ndc: [[f32; 4]; 2],
    steps: Vec<Step>,
    engine_tokens: Vec<Option<i64>>,
    backdrop_groups: Vec<Option<i64>>,
    outputs: Vec<[i32; 4]>,
    slices: Vec<SliceKey>,
    shown_textures: Vec<i64>,
    hidden_textures: Vec<i64>,
    missing_textures: Vec<(i64, Rect)>,
    clients: Vec<RetainedClient>,
    step_bindings: Vec<RetainedStepBinding>,
    direct: Option<RetainedDirect>,
}

impl RetainedScene {
    /// Clears every buffer and resets scalar state while preserving allocated
    /// vector capacities for reuse on the next captured frame. Dropping all
    /// `steps` (including `MaterialStep::frozen` and `Step::TexQuads`) and
    /// `clients` immediately releases every `Arc<Image>`, `Weak<Lut>`, and
    /// `Backing` handle.
    fn clear(&mut self) {
        let Self {
            id,
            view_id,
            size,
            output_from_scene,
            scene_revision,
            draws,
            glasses,
            clips,
            edges,
            shapes,
            grad_stops,
            tex_quads,
            grades,
            direct_ndc,
            steps,
            engine_tokens,
            backdrop_groups,
            outputs,
            slices,
            shown_textures,
            hidden_textures,
            missing_textures,
            clients,
            step_bindings,
            direct,
        } = self;
        *id = 0;
        *view_id = 0;
        *size = (0, 0);
        *output_from_scene = Matrix3::default();
        *scene_revision = 0;
        draws.clear();
        glasses.clear();
        clips.clear();
        edges.clear();
        shapes.clear();
        grad_stops.clear();
        tex_quads.clear();
        grades.clear();
        *direct_ndc = Default::default();
        steps.clear();
        engine_tokens.clear();
        backdrop_groups.clear();
        outputs.clear();
        slices.clear();
        shown_textures.clear();
        hidden_textures.clear();
        missing_textures.clear();
        clients.clear();
        step_bindings.clear();
        *direct = None;
    }

    /// Checks whether `staged` satisfies the structural invariants required
    /// for safe zero-Flutter scene retention.
    fn is_eligible(staged: &Staged) -> bool {
        let tracked_unseen: usize = staged
            .tracked_clients
            .iter()
            .map(|spec| spec.unseen_textures.len())
            .sum();
        staged
            .direct
            .as_ref()
            .is_none_or(direct_eligible_for_retained)
            && staged.scene_revision & ENGINE_COMPOSED == 0
            && staged.converted == 0
            && staged.merges.is_empty()
            && staged.merged_windows.is_empty()
            && staged.omitted.is_empty()
            && staged.credits.len() == tracked_unseen
            && !staged.clients.is_empty()
            && !staged.tracked_clients.is_empty()
    }

    fn tracks_texture(&self, texture_id: i64) -> bool {
        self.clients
            .iter()
            .any(|client| client.tracks_texture(texture_id))
    }

    fn tracks_missing_texture(&self, texture_id: i64) -> bool {
        self.missing_textures.iter().any(|&(missing_id, _)| {
            missing_id == texture_id
                || crate::native_window::surface_texture(missing_id) == texture_id
        })
    }

    fn tracks_all_textures(&self, dirty_textures: &[i64]) -> bool {
        !dirty_textures.is_empty()
            && dirty_textures.iter().all(|&texture_id| {
                !self.tracks_missing_texture(texture_id) && self.tracks_texture(texture_id)
            })
    }

    /// Populates `out` with a fresh mutable copy of this retained scene ready
    /// for client image injection, frost resolution, and submission.
    fn populate_staged(&self, out: &mut Staged) {
        out.clear();
        out.view_id = self.view_id;
        out.output_from_scene = self.output_from_scene;
        out.scene_revision = self.scene_revision;
        out.draws.extend_from_slice(&self.draws);
        out.glasses.extend_from_slice(&self.glasses);
        out.clips.extend_from_slice(&self.clips);
        out.edges.extend_from_slice(&self.edges);
        out.shapes.extend_from_slice(&self.shapes);
        out.grad_stops.extend_from_slice(&self.grad_stops);
        out.tex_quads.extend_from_slice(&self.tex_quads);
        out.grades.extend_from_slice(&self.grades);
        out.direct_ndc = self.direct_ndc;
        out.steps.extend(self.steps.iter().map(clone_step));
        // Clear engine backdrop tokens on replay so `resolve_frosts` hashes
        // steps below each material and reacts to updated client damage.
        out.backdrop_tokens.resize(self.glasses.len(), None);
        out.engine_tokens.extend_from_slice(&self.engine_tokens);
        out.backdrop_groups.extend_from_slice(&self.backdrop_groups);
        out.outputs.extend_from_slice(&self.outputs);
        out.slices.extend_from_slice(&self.slices);
        out.shown_textures.extend_from_slice(&self.shown_textures);
        out.hidden_textures.extend_from_slice(&self.hidden_textures);
    }
}

fn clone_step(step: &Step) -> Step {
    match step {
        Step::Draws(batch) => Step::Draws(Batch {
            image: Arc::clone(&batch.image),
            look: Arc::clone(&batch.look),
            nearest: batch.nearest,
            first: batch.first,
            count: batch.count,
            content: batch.content,
            damage_tracked: batch.damage_tracked,
            layers: batch.layers.clone(),
        }),
        Step::Material(material) => Step::Material(MaterialStep {
            record: material.record,
            plan: material.plan,
            frost: None,
            fresh: false,
            below: 0,
            made: 0,
            window: material.window.as_ref().map(|window| WindowDraw {
                draw: window.draw,
                image: Arc::clone(&window.image),
                look: Arc::clone(&window.look),
                nearest: window.nearest,
                content: window.content,
                layers: window.layers.clone(),
                opaque_surface: window.opaque_surface,
            }),
            frozen: material
                .frozen
                .as_ref()
                .map(|(image, content)| (Arc::clone(image), *content)),
            shared_with_leader: None,
            chain_from: None,
            direct_source: None,
            visible: Vec::new(),
        }),
        Step::Shapes { first, count } => Step::Shapes {
            first: *first,
            count: *count,
        },
        Step::TexQuads {
            image,
            nearest,
            first,
            count,
            content,
        } => Step::TexQuads {
            image: Arc::clone(image),
            nearest: *nearest,
            first: *first,
            count: *count,
            content: *content,
        },
    }
}

/// The scene rectangle holding target pixels `rect`.
fn scene_rect(output_from_scene: &Matrix3, rect: [i32; 4]) -> Option<sys::FlutterRect> {
    let [left, top, right, bottom] =
        record::map_bounds(&output_from_scene.inverse()?, rect.map(f64::from))?;
    Some(sys::FlutterRect {
        left,
        top,
        right,
        bottom,
    })
}

/// Appends scene-space damage rectangles for a changed retained client.
/// When the resolver provides Wayland sub-surface `unit_damage` rectangles
/// (`[u, v, w, h]` in `[0, 1]` of `client.bounds`), maps each through
/// `client.scene_from_texture`, expands by 2 scene pixels (matching Flutter's
/// `DiffContext::AddUnitDamage`), and clamps to `client.target_bounds` so
/// retained replays only redraw the changed sub-region instead of the full
/// client window. Falls back to the full `client.target_bounds` whenever
/// `unit_damage` is `None` or the transform/bounds are degenerate.
fn push_replay_client_damage(
    output_from_scene: &Matrix3,
    client: &RetainedClient,
    unit_damage: Option<&[[f64; 4]]>,
    out: &mut Vec<sys::FlutterRect>,
) -> bool {
    let Some(full_rect) = scene_rect(output_from_scene, client.target_bounds) else {
        return false;
    };
    let Some(rects) = unit_damage else {
        out.push(full_rect);
        return true;
    };
    if rects.is_empty() {
        return true;
    }
    let bw = f64::from(client.bounds.right - client.bounds.left);
    let bh = f64::from(client.bounds.bottom - client.bounds.top);
    if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
        out.push(full_rect);
        return true;
    }
    for &[u0, v0, uw, vh] in rects {
        if !u0.is_finite()
            || !v0.is_finite()
            || !uw.is_finite()
            || !vh.is_finite()
            || uw <= 0.0
            || vh <= 0.0
        {
            continue;
        }
        let u_start = u0.clamp(0.0, 1.0);
        let v_start = v0.clamp(0.0, 1.0);
        let u_end = (u0 + uw).clamp(0.0, 1.0);
        let v_end = (v0 + vh).clamp(0.0, 1.0);
        if u_end <= u_start || v_end <= v_start {
            continue;
        }
        let local_rect = [
            f64::from(client.bounds.left) + u_start * bw,
            f64::from(client.bounds.top) + v_start * bh,
            f64::from(client.bounds.left) + u_end * bw,
            f64::from(client.bounds.top) + v_end * bh,
        ];
        let Some([l, t, r, b]) = record::map_bounds(&client.scene_from_texture, local_rect) else {
            out.push(full_rect);
            return true;
        };
        let left = (l - 2.0).max(full_rect.left);
        let top = (t - 2.0).max(full_rect.top);
        let right = (r + 2.0).min(full_rect.right);
        let bottom = (b + 2.0).min(full_rect.bottom);
        if right > left && bottom > top {
            out.push(sys::FlutterRect {
                left,
                top,
                right,
                bottom,
            });
        }
    }
    true
}

/// What the engine reports changed in an output frame, in scene pixels.
#[derive(Clone, Copy)]
pub struct FrameDamage<'a> {
    /// Since the view's previous frame.
    pub frame: &'a [sys::FlutterRect],
    /// Since the output buffer was last presented: what the frame redraws.
    pub buffer: &'a [sys::FlutterRect],
}

/// A frame accepted by `stage`, presented with its view's root frame.
#[derive(Default)]
pub struct Staged {
    view_id: i64,
    /// Maps the engine's damage to target pixels.
    output_from_scene: Matrix3,
    /// The engine's layered build this frame shows: material order names
    /// the same material only within one.
    scene_revision: u64,
    draws: Vec<Draw>,
    glasses: Vec<Glass>,
    /// The clips draws and glass records name by `ClipSpan`.
    clips: Vec<ClipRecord>,
    /// The scene's path clip edges, which path clips name by index.
    edges: Vec<[f32; 4]>,
    /// Direct-drawn shape records (`Step::Shapes`).
    shapes: Vec<record::Shape>,
    /// Linear gradient stops referenced by `shapes`.
    grad_stops: Vec<record::GradStop>,
    /// Direct-drawn textured quad records (`Step::TexQuads`).
    tex_quads: Vec<record::TexQuad>,
    /// Native Vulkan client color grades (`window.glsl` binding 7).
    grades: Vec<record::ColorGrade>,
    /// Scene-to-NDC affine transform rows for direct-draw pipelines.
    direct_ndc: [[f32; 4]; 2],
    steps: Vec<Step>,
    /// Each material's backdrop token when it tracks all the frost reads,
    /// by record.
    backdrop_tokens: Vec<Option<i64>>,
    /// Each material's backdrop token as the engine names it, by record.
    engine_tokens: Vec<Option<i64>>,
    /// Each material's shared `BackdropGroup` identifier, by record.
    backdrop_groups: Vec<Option<i64>>,
    /// Per-record frost cache metadata (below snapshot, baked dim scale, glass
    /// hash) retained when a frost is created or reused, indexed by glass index.
    frost_meta: Vec<Option<FrostMeta>>,
    /// Per-record solid premultiplied overlay folded into `glass_flat.frag`
    /// inside a standalone glass's flat interior (`[0; 4]` when unused).
    flat_overlays: Vec<[f32; 4]>,
    /// Per-record cached `Glass::flat_cover` result, populated once per frame
    /// by `ensure_flat_covers` and shared across frost resolution, post-frost
    /// culling, and flat overlay folding.
    flat_covers: Vec<Option<[i32; 4]>>,
    /// Target pixels each material's draw can change, by record.
    outputs: Vec<[i32; 4]>,
    /// Per-material record flag set by `cull_with_scratch` when an opaque
    /// occluder above this material may have culled or split steps below it
    /// outside `material.plan.region`, forbidding whole-output frost expansion.
    expand_blocked: Vec<bool>,
    /// Diagnostic: cached frosts by why they were judged (a frost made
    /// below, plan, token, what they read, reused), and frosts without a
    /// cache.
    remade_why: [u32; 6],
    /// Frosts that took new images: none cached fit.
    frosts_allocated: u32,
    slices: Vec<SliceKey>,
    /// Shell slices the engine rendered again for this frame.
    slices_rewritten: u32,
    pub clients: Vec<SampledClient>,
    /// Inputs of merged windows reused as they are: shown again, not read.
    pub credits: Vec<SampledClient>,
    /// Buffers nothing can read: not shown, only let go so the texture
    /// moves on (no presentation feedback).
    pub omitted: Vec<SampledClient>,
    /// SHM pixels the frame copies before it draws.
    uploads: Vec<Upload>,
    /// Newly allocated 3D look LUTs copied into device images inside this
    /// frame's command buffer before draws.
    look_uploads: Vec<LookUpload>,
    /// Looks allocated during `stage` to commit into `state.looks` once this
    /// frame's submission succeeds.
    pending_looks: Vec<(Weak<Lut>, Arc<Image>)>,
    /// Native windows merged before the frame draws, and what each image
    /// holds once the submission succeeded.
    merges: Vec<Merge>,
    /// Every merged window this frame shows: its layers, its image and
    /// whether this frame draws it (else a submission drew it before).
    merged_windows: Vec<MergedWindow>,
    /// Merged windows shown from the image a submission drew.
    merges_reused: u32,
    /// Native windows drawn from their layers' own buffers, without a merge.
    layered: u32,
    /// Clients shown from an image GLES converted or copied.
    converted: u32,
    /// Target pixels draws paint opaque, by draw record, in draw order.
    covers: Vec<(u32, [i32; 4])>,
    /// Draws and materials hidden under opaque draws above them.
    culled_draws: u32,
    culled_materials: u32,
    /// Materials with a fresh frost that the cull after frosts left out as
    /// hidden, by record, for the frame log.
    dropped_fresh: Vec<u32>,
    /// Draws drawn only where covers above leave them visible.
    split_draws: u32,
    /// Each client texture's draw record, in draw order.
    client_draws: Vec<(i64, u32)>,
    /// Client textures with a draw that changes pixels, and those whose
    /// draws opaque draws above hide (`cull`). A texture off this target is
    /// neither: another output may show it.
    shown_textures: Vec<i64>,
    hidden_textures: Vec<i64>,
    /// Diagnostic: whether the topmost client drawn over the whole target
    /// covers it, else why not; None without such a client.
    full_cover: Option<Option<&'static str>>,
    /// The frame goes direct (`plane_candidates`): the composer draws only
    /// its overlay region.
    direct: Option<plane_candidates::Direct>,
    /// Scene texture IDs (and bounds) that resolved to `Client::Missing` during
    /// staging (for example, a hidden software cursor on touchscreen devices or
    /// an unmapped surface). Replay verifies they remain absent and falls back
    /// to Flutter as soon as any of them appears.
    missing_textures: Vec<(i64, Rect)>,
    /// Per-client-draw specs recorded during `stage` for scene retention.
    tracked_clients: Vec<TrackedClientSpec>,
    /// Per-layer target bounds and content hashes for layered draws, keyed by
    /// draw index (`batch.first`), used by `overlay_key_in_band` so scrolling
    /// a sub-layer below an overlay strip keeps the strip's overlay key intact.
    pub(crate) layer_regions: Vec<(u32, LayerRegions)>,
}

impl Staged {
    /// Clears every per-frame buffer and resets scalar state while preserving
    /// allocated vector and map capacities for reuse on the next frame.
    fn clear(&mut self) {
        let Self {
            view_id,
            output_from_scene,
            scene_revision,
            draws,
            glasses,
            clips,
            edges,
            shapes,
            grad_stops,
            tex_quads,
            grades,
            direct_ndc,
            steps,
            backdrop_tokens,
            engine_tokens,
            backdrop_groups,
            frost_meta,
            flat_overlays,
            flat_covers,
            outputs,
            expand_blocked,
            remade_why,
            frosts_allocated,
            slices,
            slices_rewritten,
            clients,
            credits,
            omitted,
            uploads,
            look_uploads,
            pending_looks,
            merges,
            merged_windows,
            merges_reused,
            layered,
            converted,
            covers,
            culled_draws,
            culled_materials,
            dropped_fresh,
            split_draws,
            client_draws,
            shown_textures,
            hidden_textures,
            full_cover,
            direct,
            missing_textures,
            tracked_clients,
            layer_regions,
        } = self;
        *view_id = 0;
        *output_from_scene = Matrix3::default();
        *scene_revision = 0;
        draws.clear();
        glasses.clear();
        clips.clear();
        edges.clear();
        shapes.clear();
        grad_stops.clear();
        tex_quads.clear();
        grades.clear();
        *direct_ndc = Default::default();
        steps.clear();
        backdrop_tokens.clear();
        engine_tokens.clear();
        backdrop_groups.clear();
        frost_meta.clear();
        flat_overlays.clear();
        flat_covers.clear();
        outputs.clear();
        expand_blocked.clear();
        *remade_why = [0; 6];
        *frosts_allocated = 0;
        slices.clear();
        *slices_rewritten = 0;
        clients.clear();
        credits.clear();
        omitted.clear();
        uploads.clear();
        look_uploads.clear();
        pending_looks.clear();
        merges.clear();
        merged_windows.clear();
        *merges_reused = 0;
        *layered = 0;
        *converted = 0;
        covers.clear();
        *culled_draws = 0;
        *culled_materials = 0;
        dropped_fresh.clear();
        *split_draws = 0;
        client_draws.clear();
        shown_textures.clear();
        hidden_textures.clear();
        *full_cover = None;
        *direct = None;
        missing_textures.clear();
        tracked_clients.clear();
        layer_regions.clear();
    }

    /// Populates `flat_covers` once per glass record if not already computed.
    fn ensure_flat_covers(&mut self, size: (u32, u32)) {
        if self.flat_covers.len() == self.glasses.len() {
            return;
        }
        self.flat_covers.clear();
        self.flat_covers.extend(
            self.glasses
                .iter()
                .map(|g| g.flat_cover(&self.clips, &self.edges, size)),
        );
    }

    /// Whether the frame goes direct, and how.
    pub fn direct(&self) -> Option<&plane_candidates::Direct> {
        self.direct.as_ref()
    }

    pub fn view_id(&self) -> i64 {
        self.view_id
    }

    pub fn shows_cursor(&self) -> bool {
        self.shown_textures
            .contains(&(crate::cursor::WINDOW as i64))
    }

    /// Diagnostic: notes whether `draw`, when it reaches over the whole
    /// target, covers it, and returns that finding.
    fn note_cover(
        &mut self,
        draw: &Draw,
        size: (u32, u32),
        why: impl FnOnce() -> Option<&'static str>,
    ) -> Option<Option<&'static str>> {
        let target = [0, 0, size.0 as i32, size.1 as i32];
        if record::pixels_contain(draw.bounds(size), target) {
            self.full_cover = Some(why());
            return self.full_cover;
        }
        None
    }

    fn material_bounds(&self, material: &MaterialStep, size: (u32, u32)) -> [i32; 4] {
        let output = self.outputs[material.record as usize];
        match &material.window {
            Some(window) => {
                record::pixels_union(output, self.draws[window.draw as usize].bounds(size))
            }
            None => output,
        }
    }

    fn push_material(
        &mut self,
        draw: record::MaterialDraw,
        backdrop_token: Option<i64>,
        backdrop_group: Option<i64>,
        frozen: Option<(Arc<Image>, u64)>,
        window: Option<WindowDraw>,
    ) {
        let record = self.glasses.len() as u32;
        self.glasses.push(draw.glass);
        // An untracked frost is kept by the engine's damage.
        self.backdrop_tokens
            .push(backdrop_token.filter(|_| draw.tracked));
        self.engine_tokens.push(backdrop_token);
        self.backdrop_groups.push(backdrop_group);
        self.outputs.push(draw.output);
        self.steps.push(Step::Material(MaterialStep {
            record,
            plan: draw.plan,
            frost: None,
            fresh: false,
            below: 0,
            made: 0,
            window,
            frozen,
            shared_with_leader: None,
            chain_from: None,
            direct_source: None,
            visible: Vec::new(),
        }));
    }
}

struct MergedWindow {
    texture_id: i64,
    /// Present when this window's keys must be stored into `state.merged` on
    /// submit (`drawn == true`); `None` when unchanged and reused directly
    /// from `state.merged`.
    keys: Option<Vec<MergeKey>>,
    image: Arc<Image>,
    drawn: bool,
}

struct SharedFrost {
    frost: Arc<Frost>,
    plan: FrostPlan,
    made: u64,
    fresh: bool,
    leader: u32,
    frost_scale: f32,
    frost_bias: [f32; 3],
}

struct ReusableFrost {
    above: bool,
    leader: u32,
    plan: FrostPlan,
    frost: Arc<Frost>,
    made: u64,
    fresh: bool,
    dim: DimTransform,
    below_snapshot: Arc<[DrawnSnap]>,
}

struct GroupCandidate {
    leader: u32,
    base_plan: FrostPlan,
    base_is_real: bool,
    anchor_region: Option<[i32; 4]>,
    region: Option<[i32; 4]>,
    count: usize,
    real_count: usize,
    members: Vec<u32>,
}

/// Reusable scratch vectors for `SceneComposer::stage_direct`.
#[derive(Default)]
struct DirectScratch {
    local_clips: Vec<ClipRecord>,
    local_clip_inscribed: Vec<Option<[f32; 4]>>,
    mat_clip_inscribed: Vec<Option<[f32; 4]>>,
    scratch_clips: Vec<ClipRecord>,
    wrapped_imgs: Vec<(Arc<device::Image>, u64)>,
    shape_runs: Vec<(u32, u32)>,
    strip_buf: Vec<[f32; 4]>,
    tex_runs: Vec<(u32, u32)>,
}

/// Reusable scratch vectors for `visible_rect_pieces_with_scratch`,
/// `subtract_sorted_holes_into`, and `cull_after_frosts`'s `clip_against`.
#[derive(Default)]
struct RectSplitScratch {
    holes: Vec<[f32; 4]>,
    parts: Vec<[f32; 4]>,
    parts_next: Vec<[f32; 4]>,
    pieces: Vec<[f32; 4]>,
    pieces_next: Vec<[f32; 4]>,
    scene_pieces: Vec<[f32; 4]>,
}

/// Reusable scratch buffers for `SceneComposer::stage` and `cull`.
#[derive(Default)]
struct StageScratch {
    reduced: Vec<Clip>,
    open: Vec<(ClipSpan, f32)>,
    strip_clips: Vec<ClipRecord>,
    merge_keys: Vec<MergeKey>,
    direct: DirectScratch,
    above: Vec<[i32; 4]>,
    above_below: Vec<[i32; 4]>,
    covered: Vec<u32>,
    reads: Vec<[i32; 4]>,
    mat_above_culls: Vec<(u32, u32)>,
    kept_steps: Vec<Step>,
    runs: Vec<(u32, u32)>,
    split: RectSplitScratch,
    batch_direct: batch_direct::BatchDirectScratch,
}

impl StageScratch {
    /// Drops any GPU resource references so scratch retains only capacities.
    fn clear_handles(&mut self) {
        self.merge_keys.clear();
        self.direct.wrapped_imgs.clear();
        self.kept_steps.clear();
        self.batch_direct.clear_handles();
    }
}

/// Reusable scratch buffers for `submit_or_skip`, `submit_locked`,
/// `resolve_frosts`, `cull_after_frosts`, `fold_glass_flat_overlays`, and
/// `prune_dormant_frosts`.
#[derive(Default)]
struct SubmitScratch {
    frame_damage: Vec<[i32; 4]>,
    fresh_leaders: Vec<u32>,
    repair_rects: Vec<[i32; 4]>,
    pieces: Vec<[f32; 4]>,
    active_frosts: Vec<FrostKey>,
    dormant_ages: Vec<u32>,
    group_candidates: HashMap<(bool, i64), Vec<GroupCandidate>>,
    group_primary: HashMap<i64, (usize, usize, std::cmp::Reverse<u32>)>,
    shared_groups: HashMap<u32, FrostPlan>,
    group_members: HashMap<u32, u32>,
    group_keys: HashMap<u32, FrostKey>,
    shared_resolved: HashMap<u32, SharedFrost>,
    resolved_reusable: Vec<ReusableFrost>,
    drawn: Vec<DrawnEntry>,
    below_scratch: Vec<usize>,
    snap_scratch: Vec<usize>,
    above: Vec<[i32; 4]>,
    above_next: Vec<[i32; 4]>,
    kept_steps: Vec<Step>,
    runs: Vec<(u32, u32)>,
    split: RectSplitScratch,
}

impl SubmitScratch {
    /// Drops any GPU resource references so scratch retains only capacities.
    fn clear_handles(&mut self) {
        self.shared_resolved.clear();
        self.resolved_reusable.clear();
        self.kept_steps.clear();
    }
}

enum ReplayClientUpdate {
    Single(i64, u64, Backing, Vec<i64>),
    Layered(Vec<(i64, u64, Backing)>, Vec<i64>),
}

fn apply_replay_updates(
    clients: &mut [RetainedClient],
    updates: impl Iterator<Item = ReplayClientUpdate>,
) {
    for (client, update) in clients.iter_mut().zip(updates) {
        match (&mut client.kind, update) {
            (
                RetainedClientKind::Single {
                    sampled_texture_id,
                    last_generation,
                    last_backing,
                    ..
                },
                ReplayClientUpdate::Single(id, generation, backing, unseen_textures),
            ) => {
                *sampled_texture_id = id;
                *last_generation = generation;
                *last_backing = backing;
                client.unseen_textures = unseen_textures;
            }
            (
                RetainedClientKind::Layered { layers, .. },
                ReplayClientUpdate::Layered(layer_updates, unseen_textures),
            ) => {
                for (layer, (id, generation, backing)) in layers.iter_mut().zip(layer_updates) {
                    layer.sampled_texture_id = id;
                    layer.last_generation = generation;
                    layer.last_backing = backing;
                }
                client.unseen_textures = unseen_textures;
            }
            _ => {}
        }
    }
}

struct ResolvedReplayLayer {
    sampled: SampledClient,
    declared_opaque: bool,
    backing: Backing,
    content: u64,
}

enum ResolvedReplayKind {
    Single {
        sampled: SampledClient,
        declared_opaque: bool,
        backing: Backing,
    },
    Layered {
        layers: Vec<ResolvedReplayLayer>,
    },
}

struct ResolvedReplayClient {
    look: Option<Arc<Lut>>,
    content: u64,
    changed: bool,
    unseen: Vec<SampledClient>,
    kind: ResolvedReplayKind,
}

/// Reusable scratch buffers for `SceneComposer::replay_retained`.
#[derive(Default)]
struct ReplayScratch {
    client_images: Vec<(Arc<Image>, Option<Layers>, Arc<Image>, u64, Option<LayerRegions>)>,
    updates: Vec<ReplayClientUpdate>,
    frame_damage: Vec<sys::FlutterRect>,
}

impl ReplayScratch {
    /// Drops any GPU image and buffer backing handles so scratch retains only
    /// capacities.
    fn clear_handles(&mut self) {
        self.client_images.clear();
        self.updates.clear();
        self.frame_damage.clear();
    }
}

fn stash_retained(slot: &mut Option<RetainedScene>, mut retained: RetainedScene) {
    retained.clear();
    *slot = Some(retained);
}

#[derive(Default)]
struct State {
    targets: HashMap<u32, Arc<Image>>,
    /// The transparent overlay buffer beside each output buffer, by the
    /// output buffer's framebuffer: what direct frames draw into.
    overlays: HashMap<u32, Arc<Image>>,
    /// What each overlay buffer holds but its glass (`Direct::held`).
    overlay_held: HashMap<u32, u64>,
    /// Per-framebuffer cached overlay band `(rect, key)` pairs for multi-band
    /// transparent overlays, so unchanged bands (e.g. static bottom home pill)
    /// are drawn once per swapchain buffer and skipped on later frames.
    overlay_band_held: HashMap<
        u32,
        [(Option<[i32; 4]>, Option<u64>); plane_candidates::MAX_OVERLAY_BANDS],
    >,
    /// Dedicated primary-plane underlay target image per view, imported once
    /// when KMS lazily allocates the view's hardware underlay buffer.
    underlays: HashMap<i64, Arc<Image>>,
    /// Currently baked `(underlay_key, baked_serial)` inside `underlays[view_id]`.
    underlay_baked: HashMap<i64, (u64, u64)>,
    /// Active uninterrupted underlay session `(split_step, underlay_key, epoch)`
    /// per view, used to enable exact partial-damage updates on `overlays[fb]`.
    underlay_active_epoch: HashMap<i64, (usize, u64, u64)>,
    /// Which `(view_id, underlay_epoch)` each overlay framebuffer currently
    /// holds cleanly across the whole output.
    underlay_overlay_epoch: HashMap<u32, (i64, u64)>,
    next_underlay_epoch: u64,
    slices: HashMap<u64, Slice>,
    clients: HashMap<WeakDmabuf, ClientImport>,
    /// By texture ID.
    uploads: HashMap<i64, ShmImport>,
    /// Merged native windows by texture ID: their image and the layers it
    /// holds (None until a submission drew them).
    merged: HashMap<i64, (Arc<Image>, Option<Vec<MergeKey>>)>,
    frames: Vec<Frame>,
    serial: u64,
    /// Composed submission serial per view, so activity on another output does
    /// not evict a direct-scanout output's live client imports.
    view_serials: HashMap<i64, u64>,
    completed: u64,
    ticket: u64,
    /// The view `ticket` was begun for.
    ticket_view: i64,
    staged: Option<(u64, Staged)>,
    staged_scratch: Option<Staged>,
    stage_scratch: StageScratch,
    submit_scratch: SubmitScratch,
    /// Reusable buffer of retired slice allocation IDs collected during `reap`.
    reap_retired: Vec<u64>,
    scratch: BorrowedSceneScratch,
    /// GLES sampled composer storage since the last submission.
    gles_read: bool,
    /// A failed submission: decline every later frame.
    broken: bool,
    /// Frosts by view and either material order or shared `BackdropGroup` id
    /// (group keys stay stable when sibling tiles slide on or off screen).
    frosts: HashMap<(i64, FrostKey), CachedFrost>,
    /// Views whose last frame the composer did not draw (GLES did, or none
    /// was presented): the engine's damage no longer says what changed
    /// since the composer's last frame, so the next one redraws and reports
    /// everything.
    unaccounted: Vec<i64>,
    /// Each view's output buffer as the composer last drew it whole, while
    /// the view has shown no frame since that the composer did not draw:
    /// what the next frame copies the changes of earlier frames from.
    shown: HashMap<i64, Arc<Image>>,
    /// Catch-up as before: frames draw again everything that changed since
    /// their buffer was last shown (`DENIAL_COMPOSER_CATCH_UP=redraw`).
    redraw_catch_up: bool,
    /// App looks as 3D images, while the look lives. Weak: the GLES grades
    /// hold the look too, and each side prunes on its own.
    looks: Vec<(Weak<Lut>, Arc<Image>)>,
    /// The last GLES output present's fence while it may still run: a
    /// submission waits for it, so Vulkan never overlaps a GLES read and the
    /// transaction's last fence covers both queues. The reverse holds by
    /// construction: GLES waits for every submission (handler).
    last_gles_fence: Option<OwnedFd>,
    tally: Tally,
    /// Diagnostic: the last `Staged::full_cover` logged, by view.
    full_covers: HashMap<i64, Option<Option<&'static str>>>,
    /// Retained pure-Vulkan composed scenes by view, replayed directly when
    /// only client buffers update and the shell UI is unchanged.
    retained: HashMap<i64, RetainedScene>,
    retained_scratch: Option<RetainedScene>,
    replay_scratch: ReplayScratch,
    replay_specs_scratch: Vec<RetainedClient>,
    replay_missing_scratch: Vec<(i64, Rect)>,
    replay_resolved_scratch: Vec<ResolvedReplayClient>,
    next_retained_id: u64,
    retained_reject: Option<&'static str>,
    /// The shell's backdrop sample requests (`backdrop_sample.rs`).
    backdrop: backdrop_sample::Sampler,
    /// Shared lock-free mirror of `backdrop` and per-frame pending backdrop
    /// sample work for main-thread fast-path checks.
    backdrop_fast: Arc<backdrop_sample::BackdropFastState>,
}

impl State {
    fn sync_backdrop_fast(&self) {
        let frames_have_samples = self
            .frames
            .iter()
            .any(|frame| frame.has_pending_samples() || !frame.sampled.is_empty());
        self.backdrop_fast.sync(&self.backdrop, frames_have_samples);
    }

    /// Picks a frame ready to record: prefers an already-idle frame (no fence
    /// ioctl), otherwise polls only the oldest in-flight frame by `serial`
    /// (submissions on Stagecraft's single graphics queue complete in FIFO
    /// serial order).
    fn find_idle_frame(&mut self) -> Option<usize> {
        let idx = find_idle_frame_index(
            &mut self.frames,
            |frame| frame.in_flight,
            |frame| frame.serial,
            Frame::idle,
        )?;
        self.completed = self.completed.max(self.frames[idx].serial);
        Some(idx)
    }
    fn next_underlay_epoch(&mut self) -> u64 {
        self.next_underlay_epoch = self.next_underlay_epoch.wrapping_add(1).max(1);
        self.next_underlay_epoch
    }

    fn next_retained_id(&mut self) -> u64 {
        self.next_retained_id = self.next_retained_id.wrapping_add(1).max(1);
        self.next_retained_id
    }

    fn recycle_retained(&mut self, retained: RetainedScene) {
        stash_retained(&mut self.retained_scratch, retained);
    }

    fn set_retained(&mut self, view_id: i64, retained: Option<RetainedScene>) {
        match retained {
            Some(retained) => {
                if let Some(previous) = self.retained.insert(view_id, retained) {
                    self.recycle_retained(previous);
                }
            }
            None => {
                self.remove_retained(view_id);
            }
        }
    }

    fn remove_retained(&mut self, view_id: i64) -> bool {
        if let Some(removed) = self.retained.remove(&view_id) {
            self.recycle_retained(removed);
            true
        } else {
            false
        }
    }

    fn remove_retained_matching(
        &mut self,
        mut predicate: impl FnMut(&RetainedScene) -> bool,
    ) -> bool {
        let mut removed_any = false;
        let retained_scratch = &mut self.retained_scratch;
        self.retained.retain(|_, retained| {
            if predicate(retained) {
                removed_any = true;
                let taken = std::mem::take(retained);
                stash_retained(retained_scratch, taken);
                false
            } else {
                true
            }
        });
        removed_any
    }

    fn clear_retained(&mut self) -> bool {
        if self.retained.is_empty() {
            return false;
        }
        for (_, removed) in self.retained.drain() {
            stash_retained(&mut self.retained_scratch, removed);
        }
        true
    }

    /// `view_id` showed a frame the composer did not draw.
    fn unaccount(&mut self, view_id: i64) {
        self.remove_retained(view_id);
        crate::client_visibility::forget(view_id);
        plane_candidates::overlay_lost(view_id);
        self.frosts.retain(|&(view, _), _| view != view_id);
        self.underlay_active_epoch.remove(&view_id);
        self.underlay_overlay_epoch
            .retain(|_, (view, _)| *view != view_id);
        self.partly_drawn(view_id);
    }

    /// Returns true when `view_id`'s imported hardware underlay image, baked
    /// key, and active underlay session epoch all still match `(size,
    /// split_step, underlay_key)`.
    fn underlay_replay_valid(
        &self,
        view_id: i64,
        size: (u32, u32),
        split_step: usize,
        underlay_key: u64,
    ) -> bool {
        underlay_state_matches(
            self.underlays.get(&view_id).map(|img| img.size),
            self.underlay_baked.get(&view_id).copied(),
            self.underlay_active_epoch.get(&view_id).copied(),
            size,
            split_step,
            underlay_key,
        )
    }

    /// `view_id`'s last buffer holds only part of its frame (a direct
    /// frame's overlay region): the next composed frame redraws everything.
    /// What it showed and hid is still known. Its frosts are made again,
    /// in the images they have: a direct frame with glass above its video
    /// makes them every frame.
    fn partly_drawn(&mut self, view_id: i64) {
        self.underlay_active_epoch.remove(&view_id);
        self.underlay_overlay_epoch
            .retain(|_, (view, _)| *view != view_id);
        if self.retained.get(&view_id).is_some_and(|retained| {
            !matches!(
                retained.direct,
                Some(RetainedDirect {
                    kind: RetainedDirectKind::Strip { .. },
                    ..
                })
            )
        }) {
            self.remove_retained(view_id);
        }
        for (_, cached) in self
            .frosts
            .iter_mut()
            .filter(|((view, _), _)| *view == view_id)
        {
            cached.stale = true;
        }
        self.shown.remove(&view_id);
        if !self.unaccounted.contains(&view_id) {
            self.unaccounted.push(view_id);
        }
    }

    /// An underlay direct frame updated only `overlays[fb]` (and optionally
    /// baked `underlays[view_id]`): `targets[fb]` is not current, so the next
    /// composed frame redraws whole, while `state.frosts` remain valid because
    /// the underlay below them is static and `resolve_frosts` tracks every
    /// step change.
    fn partly_drawn_underlay(&mut self, view_id: i64) {
        if self.retained.get(&view_id).is_some_and(|retained| {
            !matches!(
                retained.direct,
                Some(RetainedDirect {
                    kind: RetainedDirectKind::Underlay { .. },
                    ..
                })
            )
        }) {
            self.remove_retained(view_id);
        }
        self.shown.remove(&view_id);
        if !self.unaccounted.contains(&view_id) {
            self.unaccounted.push(view_id);
        }
    }

    /// Retains active frosts for `view_id` and keeps downscaled untracked
    /// frosts dormant for a bounded window so reopening a drawer/shade/folder
    /// over an unchanged backdrop hits the cache on frame 1, dropping
    /// immediately if any frame damage touches the cached region.
    fn prune_dormant_frosts(
        &mut self,
        view_id: i64,
        active_frosts: &[FrostKey],
        backdrop_groups: &[Option<i64>],
        frame_damage: &[[i32; 4]],
        dormant_ages: &mut Vec<u32>,
    ) {
        let update_dormant = |cached: &mut CachedFrost| -> bool {
            if cached.stale
                || cached.plan.halvings == 0
                || cached.backdrop_token.is_some()
                || cached.idle_frames >= DORMANT_FROST_TTL_FRAMES
                || frame_damage
                    .iter()
                    .any(|&d| record::pixels_overlap(d, cached.plan.region))
            {
                return false;
            }
            cached.idle_frames += 1;
            true
        };
        self.frosts.retain(|&(view, key), cached| {
            view != view_id
                || active_frosts.contains(&key)
                || matches!(key, FrostKey::Group(gid) if backdrop_groups.contains(&Some(gid)))
                || update_dormant(cached)
        });
        dormant_ages.clear();
        dormant_ages.extend(
            self.frosts
                .iter()
                .filter(|((v, _), c)| *v == view_id && c.idle_frames > 0)
                .map(|(_, c)| c.idle_frames),
        );
        if dormant_ages.len() > MAX_DORMANT_FROSTS_PER_VIEW {
            dormant_ages.sort_unstable();
            let cutoff = dormant_ages[MAX_DORMANT_FROSTS_PER_VIEW - 1];
            let mut kept = 0usize;
            self.frosts.retain(|&(v, _), c| {
                if v != view_id || c.idle_frames == 0 {
                    return true;
                }
                if c.idle_frames <= cutoff && kept < MAX_DORMANT_FROSTS_PER_VIEW {
                    kept += 1;
                    true
                } else {
                    false
                }
            });
        }
    }
}

/// Whether frames draw again what changed in earlier frames
/// (`DENIAL_COMPOSER_CATCH_UP=redraw`) rather than copying it from the
/// buffer shown last (`copy`, the default). Copying reads and writes those
/// pixels once; drawing them again may cost less where memory bandwidth is
/// scarcer than shading.
fn redraw_catch_up() -> bool {
    match std::env::var("DENIAL_COMPOSER_CATCH_UP").as_deref() {
        Ok("redraw") => true,
        Ok("copy") | Err(_) => false,
        Ok(other) => {
            warn!(
                value = other,
                "DENIAL_COMPOSER_CATCH_UP is copy or redraw; copying"
            );
            false
        }
    }
}

/// The scene revision bit of a frame the engine composed itself.
const ENGINE_COMPOSED: u64 = 1 << 63;

/// What composed the output frames while the composer is on, logged at 1,
/// 100, 1 000, 10 000… frames: how many Vulkan drew, how many GLES drew and
/// why, how often frosts are remade, how full the allocator's shared blocks
/// are, what the images in memory of their own take, and use per kind.
#[derive(Default)]
struct Tally {
    vulkan_frames: u64,
    /// Presented by GLES: the engine composed them, or the composer declined
    /// them (`declines`).
    gles_frames: u64,
    declines: Vec<(&'static str, u64)>,
    materials: u64,
    frosts_made: u64,
    /// Made because the engine tracks no token for them, or the composer
    /// samples beyond what it tracks.
    frosts_untracked: u64,
    /// Native windows merged with Vulkan, and shown again from their image.
    merges_made: u64,
    merges_reused: u64,
    /// Native windows drawn from their layers' own buffers instead.
    layered: u64,
    /// Clients shown from a GLES conversion or copy.
    converted: u64,
    /// Vulkan frames the engine composed itself after the composer declined
    /// its scene (`declines`).
    engine_frames: u64,
    /// Vulkan frames that redrew part of the target, none of it, and the
    /// share of target pixels redrawn over all Vulkan frames.
    partial_frames: u64,
    /// Diagnostic: shares of target pixels the engine's frame damage and the
    /// composer's added damage cover, summed over Vulkan frames; frosts by
    /// why they were judged (`Staged::remade_why`).
    engine_damage: f64,
    added_damage: f64,
    remade_why: [u64; 6],
    frosts_allocated: u64,
    empty_frames: u64,
    redrawn: f64,
    /// Draws and materials not drawn: opaque draws above hide them.
    culled_draws: u64,
    culled_materials: u64,
    /// Draws drawn only where opaque draws above leave them visible.
    split_draws: u64,
    /// Frames that copied earlier frames' changes from the buffer shown last.
    repaired: u64,
    /// Frames for which the engine rendered shell slices again, and how
    /// many slices.
    shell_frames: u64,
    slices_rewritten: u64,
    /// Slice images the engine took for a new version: from the pool, or
    /// freshly allocated.
    slices_pooled: u64,
    slices_allocated: u64,
    /// Composed frames replayed directly from a retained Stagecraft scene
    /// without waking Flutter.
    retained_replays: u64,
}

impl Tally {
    fn vulkan(
        &mut self,
        gpu: &Gpu,
        pool: &SlicePool,
        staged: &Staged,
        area: [i32; 4],
        size: (u32, u32),
        engine_damage: f64,
        added_damage: f64,
    ) {
        self.engine_damage += engine_damage;
        self.added_damage += added_damage;
        for (total, count) in self.remade_why.iter_mut().zip(staged.remade_why) {
            *total += u64::from(count);
        }
        self.frosts_allocated += u64::from(staged.frosts_allocated);
        let pixels = if record::pixels_empty(area) {
            0
        } else {
            i64::from(area[2] - area[0]) * i64::from(area[3] - area[1])
        };
        let whole = i64::from(size.0) * i64::from(size.1);
        self.partial_frames += u64::from(pixels != 0 && pixels < whole);
        self.empty_frames += u64::from(pixels == 0);
        self.redrawn += pixels as f64 / whole.max(1) as f64;
        for step in &staged.steps {
            if let Step::Material(material) = step {
                self.materials += 1;
                self.frosts_made += u64::from(material.fresh);
                self.frosts_untracked +=
                    u64::from(staged.backdrop_tokens[material.record as usize].is_none());
            }
        }
        self.merges_made += staged.merges.len() as u64;
        self.merges_reused += u64::from(staged.merges_reused);
        self.layered += u64::from(staged.layered);
        self.converted += u64::from(staged.converted);
        self.culled_draws += u64::from(staged.culled_draws);
        self.culled_materials += u64::from(staged.culled_materials);
        self.split_draws += u64::from(staged.split_draws);
        self.shell_frames += u64::from(staged.slices_rewritten > 0);
        self.slices_rewritten += u64::from(staged.slices_rewritten);
        self.engine_frames += u64::from(staged.scene_revision & ENGINE_COMPOSED != 0);
        self.vulkan_frames += 1;
        log_frame_breakdown(self.vulkan_frames, staged, pixels, whole, size);
        self.log(gpu, pool);
    }

    fn gles(&mut self, gpu: &Gpu, pool: &SlicePool) {
        self.gles_frames += 1;
        self.log(gpu, pool);
    }

    fn decline(&mut self, reason: &'static str) {
        match self.declines.iter_mut().find(|(known, _)| *known == reason) {
            Some((_, count)) => *count += 1,
            None => self.declines.push((reason, 1)),
        }
    }

    fn log(&self, gpu: &Gpu, pool: &SlicePool) {
        let frames = self.vulkan_frames + self.gles_frames;
        let mut mark = 1;
        while mark < frames {
            mark *= if mark == 1 { 100 } else { 10 };
        }
        if mark != frames {
            return;
        }
        let declines = self
            .declines
            .iter()
            .map(|(reason, count)| format!("{reason}: {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        let memory = gpu.memory_report();
        let (memory_used_mib, memory_blocks_mib) = memory_fill(&memory.blocks);
        let memory_kinds_mib = kinds_fill(&memory.kinds, pool.bytes());
        let device_vram_mib = gpu
            .device_local_memory()
            .map_or_else(|| "unreported".to_owned(), |sources| sources_fill(&sources));
        let memory_own_mib = format_args!(
            "{:.1} in {}",
            memory.own.1 as f64 / f64::from(1 << 20),
            memory.own.0
        );
        info!(
            vulkan_frames = self.vulkan_frames,
            gles_frames = self.gles_frames,
            %declines,
            materials = self.materials,
            frosts_made = self.frosts_made,
            frosts_untracked = self.frosts_untracked,
            merges_made = self.merges_made,
            merges_reused = self.merges_reused,
            layered_windows = self.layered,
            converted = self.converted,
            engine_frames = self.engine_frames,
            partial_frames = self.partial_frames,
            engine_damage_percent = format_args!(
                "{:.1}",
                self.engine_damage * 100.0 / self.vulkan_frames.max(1) as f64
            ),
            added_damage_percent = format_args!(
                "{:.1}",
                self.added_damage * 100.0 / self.vulkan_frames.max(1) as f64
            ),
            remade_below = self.remade_why[0],
            remade_plan = self.remade_why[1],
            remade_token = self.remade_why[2],
            remade_read = self.remade_why[3],
            reused = self.remade_why[4],
            uncached = self.remade_why[5],
            frosts_allocated = self.frosts_allocated,
            empty_frames = self.empty_frames,
            culled_draws = self.culled_draws,
            culled_materials = self.culled_materials,
            split_draws = self.split_draws,
            repaired_frames = self.repaired,
            shell_frames = self.shell_frames,
            slices_rewritten = self.slices_rewritten,
            slices_pooled = self.slices_pooled,
            slices_allocated = self.slices_allocated,
            retained_replays = self.retained_replays,
            redrawn_percent = format_args!(
                "{:.1}",
                self.redrawn * 100.0 / self.vulkan_frames.max(1) as f64
            ),
            %memory_used_mib,
            %memory_blocks_mib,
            %memory_own_mib,
            %memory_kinds_mib,
            %device_vram_mib,
            "output frames"
        );
    }
}

/// The allocator's blocks for the log, in MiB: in use over reserved in all,
/// and each block as in use/size, largest first.
fn memory_fill(blocks: &[(u64, u64)]) -> (String, String) {
    let mib = |bytes: u64| bytes as f64 / f64::from(1 << 20);
    let used = blocks.iter().map(|(used, _)| used).sum::<u64>();
    let size = blocks.iter().map(|(_, size)| size).sum::<u64>();
    let mut sorted = blocks.to_vec();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
    let each = sorted
        .iter()
        .map(|&(used, size)| format!("{:.1}/{:.0}", mib(used), mib(size)))
        .collect::<Vec<_>>()
        .join(" ");
    (format!("{:.1}/{:.0}", mib(used), mib(size)), each)
}

/// MiB per source of the device's video memory for the log, in the given
/// order (`MemoryLedger::device_local`).
fn sources_fill(sources: &[(String, u64)]) -> String {
    sources
        .iter()
        .map(|(source, bytes)| format!("{source} {:.1}", *bytes as f64 / f64::from(1 << 20)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// MiB in use per image kind for the log, largest first; slices name the
/// part idle in the pool.
fn kinds_fill(kinds: &[(String, u64)], pooled_slices: u64) -> String {
    let mib = |bytes: u64| bytes as f64 / f64::from(1 << 20);
    let mut sorted = kinds.to_vec();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    sorted
        .iter()
        .map(|(kind, bytes)| {
            if kind == "slice" {
                format!(
                    "slice {:.1} (pooled {:.1})",
                    mib(*bytes),
                    mib(pooled_slices)
                )
            } else {
                format!("{kind} {:.1}", mib(*bytes))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn frame_log_enabled() -> bool {
    static FRAME_LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FRAME_LOG.get_or_init(|| {
        std::env::var_os("DENIAL_STAGECRAFT_FRAME_LOG")
            .is_some_and(|v| !v.is_empty() && v != "0")
    })
}

/// Opt-in per-frame breakdown log (`DENIAL_STAGECRAFT_FRAME_LOG=1`).
fn log_frame_breakdown(frame: u64, staged: &Staged, pixels: i64, whole: i64, size: (u32, u32)) {
    if !frame_log_enabled() {
        return;
    }
    let (mut mats, mut fresh, mut flat_g, mut full_g) = (0u32, 0u32, 0u32, 0u32);
    let mut fresh_desc = Vec::new();
    for (step_idx, step) in staged.steps.iter().enumerate() {
        let Step::Material(m) = step else {
            continue;
        };
        mats += 1;
        let has_flat = staged
            .flat_covers
            .get(m.record as usize)
            .copied()
            .unwrap_or_else(|| {
                staged.glasses[m.record as usize].flat_cover(&staged.clips, &staged.edges, size)
            })
            .is_some();
        if has_flat {
            flat_g += 1;
        } else {
            full_g += 1;
        }
        if m.fresh {
            fresh += 1;
            let (w, h) = m.plan.region_size();
            let gid = staged
                .backdrop_groups
                .get(m.record as usize)
                .copied()
                .flatten()
                .unwrap_or(-1);
            let chain_tag = if m.direct_source.is_some() {
                ":dsrc".to_owned()
            } else {
                match m.chain_from {
                    Some(chain) => match &staged.steps[chain.parent_step] {
                        Step::Material(p) => format!(":c{}", p.record),
                        _ => String::new(),
                    },
                    None => diagnose_chain_reject(staged, step_idx, size)
                        .map(|why| format!(":x_{why}"))
                        .unwrap_or_default(),
                }
            };
            let anchor_tag = if staged.glasses[m.record as usize].is_anchor() {
                ":anchor"
            } else {
                ""
            };
            fresh_desc.push(format!(
                "r{}:g{}:h{}:{}x{}:s{:.1}{}{}",
                m.record, gid, m.plan.halvings, w, h, m.plan.raw_sigma[0], chain_tag, anchor_tag
            ));
        }
    }
    if fresh == 0
        && mats <= 2
        && staged.slices_rewritten == 0
        && staged.dropped_fresh.is_empty()
    {
        return;
    }
    let dropped = staged
        .dropped_fresh
        .iter()
        .map(|record| format!("r{record}"))
        .collect::<Vec<_>>()
        .join(",");
    let (mut sh_rect, mut sh_path, mut sh_other) = (0u32, 0u32, 0u32);
    for sh in &staged.shapes {
        if sh.flags[0] == record::SHAPE_KIND_PATH {
            sh_path += 1;
        } else if sh.is_flat_solid_rect() {
            sh_rect += 1;
        } else {
            sh_other += 1;
        }
    }
    let underlay_tag = match staged.direct.as_ref().and_then(|d| d.underlay.map(|(s, _)| (s, d.underlay_baked))) {
        Some((split, true)) => format!("s{split}:bake"),
        Some((split, false)) => format!("s{split}:hit"),
        None => String::new(),
    };
    tracing::info!(
        frame,
        redrawn_pct = format!("{:.0}", 100.0 * pixels as f64 / whole.max(1) as f64),
        mats,
        flat_g,
        full_g,
        fresh,
        why = format!("{:?}", staged.remade_why),
        frosts = fresh_desc.join(","),
        dropped,
        sh_rect,
        sh_path,
        sh_other,
        tex = staged.tex_quads.len(),
        slices = staged.slices_rewritten,
        ul = underlay_tag,
        "stagecraft_frame"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FrostKey {
    Record(u32),
    Group(i64),
}

/// Affine RGB transform `x -> scale * x + bias` applied by one or more peeled
/// uniform translucent scrims over an opaque target (`from == 0`).
#[derive(Clone, Copy, Debug)]
struct DimTransform {
    scale: f32,
    bias: [f32; 3],
}

impl DimTransform {
    const IDENTITY: Self = Self {
        scale: 1.0,
        bias: [0.0; 3],
    };

    fn approx_eq(self, other: Self) -> bool {
        (self.scale - other.scale).abs() <= 1e-6
            && (self.bias[0] - other.bias[0]).abs() <= 1e-6
            && (self.bias[1] - other.bias[1]).abs() <= 1e-6
            && (self.bias[2] - other.bias[2]).abs() <= 1e-6
    }

    /// Composes `self` (painted on top) over `inner` (painted below).
    fn over(self, inner: Self) -> Self {
        Self {
            scale: self.scale * inner.scale,
            bias: [
                self.bias[0] + self.scale * inner.bias[0],
                self.bias[1] + self.scale * inner.bias[1],
                self.bias[2] + self.scale * inner.bias[2],
            ],
        }
    }

    /// Returns `(scale, bias)` converting frost pixels with `baked` applied
    /// into frost pixels with `self` applied.
    fn adjust_from(self, baked: Self) -> (f32, [f32; 3]) {
        let s = self.scale / baked.scale;
        (
            s,
            [
                self.bias[0] - s * baked.bias[0],
                self.bias[1] - s * baked.bias[1],
                self.bias[2] - s * baked.bias[2],
            ],
        )
    }
}

impl Default for DimTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

struct FrostMeta {
    below_snapshot: Arc<[DrawnSnap]>,
    tracked_hash: u64,
    dim: DimTransform,
    glass_hash: u64,
    cache_key: FrostKey,
    /// Content hash of the chained parent frost + flat shading + child blur
    /// parameters when this frost was computed via `frost_chain.comp`.
    chained_key: Option<u64>,
}

impl Default for FrostMeta {
    fn default() -> Self {
        Self {
            below_snapshot: Arc::default(),
            tracked_hash: 0,
            dim: DimTransform::IDENTITY,
            glass_hash: 0,
            cache_key: FrostKey::Record(0),
            chained_key: None,
        }
    }
}

#[derive(Clone, Copy)]
struct DrawnSnap {
    bounds: [i32; 4],
    fingerprint: u64,
    interior: Option<([i32; 4], u64, bool)>,
    dim: Option<([i32; 4], DimTransform)>,
    /// Content hash of a `damage_tracked` client draw (buffer generation,
    /// storage handle, color grade, and LUT), used to ignore unrelated frame
    /// damage above a material when no tracked client below it actually
    /// committed a new buffer.
    tracked_content: u64,
    /// True when this snapshot entry comes from a `damage_tracked` client draw.
    tracked: bool,
    /// Non-zero (`1..=4` for `TL`/`TR`/`BL`/`BR`) when this entry is a small
    /// even-odd-path-clipped blurred rounded-rect shadow spandrel outside a
    /// rounded window corner.
    exterior_corner: u8,
}

struct CachedFrost {
    frost: Arc<Frost>,
    plan: FrostPlan,
    backdrop_token: Option<i64>,
    /// The engine's token for the material, tracked or not: what the engine
    /// asks the composer to pin.
    engine_token: Option<i64>,
    /// What it read below its material (`SceneComposer::resolve_frosts`).
    below: u64,
    /// Snapshot of drawn entries that produced `frost`, enabling exact
    /// subregion superset reuse when unrelated entries animate outside the
    /// current material's read region.
    below_snapshot: Arc<[DrawnSnap]>,
    /// Hash of `tracked_content` across `damage_tracked` clients below `frost`
    /// when it was last built or validated. While unchanged, frame damage from
    /// animations above the material cannot invalidate `frost`.
    tracked_hash: u64,
    /// Uniform translucent scrim affine transform baked into `frost` when it
    /// was rendered (`scale` in `[0.5, 1.0]`, identity when no trailing scrim
    /// was peeled).
    dim: DimTransform,
    /// Hash of the material's `Glass` record (with identity frost affine) so
    /// dirty-region isolation knows when the material itself did not change.
    glass_hash: u64,
    /// Chained frost cache fingerprint (`Some` when built from a parent frost
    /// via `frost_chain.comp`), enabling screen-space cache hits even as the
    /// parent sheet slides or changes outer bounds.
    chained_key: Option<u64>,
    /// The submission it was made for: what the materials above it read of
    /// it.
    made: u64,
    /// Made from a frame the next one does not build on (`partly_drawn`):
    /// only its images are reused.
    stale: bool,
    /// Consecutive frames of this view where this frost was not referenced
    /// (`0` while active). Bounded dormant retention lets reopening a drawer,
    /// folder, or shade over an unchanged backdrop hit the cached frost on
    /// frame 1 instead of rebuilding it twice.
    idle_frames: u32,
}

/// How many frames a downscaled untracked frost may stay dormant when its
/// widget closes (drawer, shade, folder) before being evicted.
const DORMANT_FROST_TTL_FRAMES: u32 = 300;
/// Maximum dormant frosts kept per view in `state.frosts`
/// (each downscaled 1/8-res full-screen frost is ~160 KiB).
const MAX_DORMANT_FROSTS_PER_VIEW: usize = 4;

pub struct SceneComposer {
    gpu: Gpu,
    placeholder: Arc<Image>,
    /// Bound as the look of clients without one; never read.
    no_look: Arc<Image>,
    gbm: Mutex<GbmDevice<DrmDeviceFd>>,
    slice_modifiers: Vec<Modifier>,
    /// What EGL renders ABGR16161616F with and Vulkan samples; empty when
    /// none, then half-float conversions decline.
    float_modifiers: Vec<Modifier>,
    /// Clients GLES converted for the composer (convert.rs). Taken after
    /// `state` when both are held.
    converts: Mutex<convert::Pool>,
    /// Lock-free mirror of `converts.unwaited` for `producer_wait` and
    /// `conversions_waited`.
    has_unwaited_conversions: AtomicBool,
    /// Lock-free mirror of `!converts.reads.is_empty()` for
    /// `has_converted_reads` and `take_converted_reads`.
    has_conversion_reads: AtomicBool,
    next_allocation: AtomicU64,
    dropped: Mutex<Vec<SliceKey>>,
    /// Retired slice images for later versions; taken before `state`'s
    /// allocator work, never while holding it the other way round.
    slice_pool: SlicePool,
    /// Lock-free mirror of `state.backdrop` and per-frame backdrop readbacks
    /// (`backdrop_sample.rs`).
    backdrop_fast: Arc<backdrop_sample::BackdropFastState>,
    state: Mutex<State>,
    /// Outputs that turn (rotation.rs). Taken after `state` when both are
    /// held.
    rotations: Mutex<rotation::Rotations>,
}

impl SceneComposer {
    /// `render_node` is the DRM node the raster context renders with;
    /// `render_modifiers` what EGL renders ABGR8888 with, `float_render`
    /// what it renders ABGR16161616F with.
    pub fn new(
        render_node: DrmDeviceFd,
        render_modifiers: &[Modifier],
        float_render: &[Modifier],
    ) -> Result<Self, String> {
        let gpu = Gpu::new(render_node.as_fd())?;
        let placeholder = gpu.placeholder()?;
        let no_look = gpu.look_image(1, &[0.0, 0.0, 0.0, 1.0])?;
        let sampled = gpu.0.sampled_modifiers(Fourcc::Abgr8888);
        let slice_modifiers: Vec<_> = render_modifiers
            .iter()
            .copied()
            .filter(|modifier| *modifier != Modifier::Invalid && sampled.contains(modifier))
            .collect();
        if slice_modifiers.is_empty() {
            return Err("no ABGR8888 modifier both EGL renders and Vulkan samples".into());
        }
        let float_sampled = gpu.0.sampled_modifiers(Fourcc::Abgr16161616f);
        let float_modifiers: Vec<_> = float_render
            .iter()
            .copied()
            .filter(|modifier| *modifier != Modifier::Invalid && float_sampled.contains(modifier))
            .collect();
        let gbm = GbmDevice::new(render_node)
            .map_err(|error| format!("Stagecraft GBM device: {error}"))?;
        info!(
            modifiers = ?slice_modifiers,
            float = ?float_modifiers,
            "Stagecraft slice storage"
        );
        let backdrop_fast = Arc::new(backdrop_sample::BackdropFastState::new());
        Ok(Self {
            gpu,
            placeholder,
            no_look,
            gbm: Mutex::new(gbm),
            slice_modifiers,
            float_modifiers,
            converts: convert::pool(),
            has_unwaited_conversions: AtomicBool::new(false),
            has_conversion_reads: AtomicBool::new(false),
            next_allocation: AtomicU64::new(1),
            dropped: Mutex::new(Vec::new()),
            slice_pool: SlicePool::new(),
            backdrop_fast: Arc::clone(&backdrop_fast),
            state: Mutex::new(State {
                redraw_catch_up: redraw_catch_up(),
                backdrop_fast,
                ..State::default()
            }),
            rotations: Mutex::default(),
        })
    }

    /// Imports the output buffer the engine renders into as `framebuffer`.
    /// A buffer that cannot be imported keeps its frames on GLES.
    pub fn add_target(&self, framebuffer: u32, dmabuf: &Dmabuf) {
        match self.gpu.import(dmabuf, Usage::Target, None) {
            Ok(image) => {
                self.gpu.0.warm_target_format(image.format);
                lock(&self.state).targets.insert(framebuffer, image);
            }
            Err(error) => warn!(framebuffer, %error, "output buffer stays on GLES composition"),
        }
    }

    /// Imports the transparent overlay buffer beside output buffer
    /// `framebuffer`, which its direct frames draw into. Whether it could.
    pub fn add_overlay(&self, framebuffer: u32, dmabuf: &Dmabuf) -> bool {
        match self.gpu.import(dmabuf, Usage::Target, None) {
            Ok(image) => {
                let mut state = lock(&self.state);
                state.overlays.insert(framebuffer, image);
                state.overlay_held.remove(&framebuffer);
                state.overlay_band_held.remove(&framebuffer);
                state.underlay_overlay_epoch.remove(&framebuffer);
                true
            }
            Err(error) => {
                warn!(framebuffer, %error, "overlay buffer not imported; direct frames draw opaque");
                false
            }
        }
    }

    /// Imports the dedicated primary-plane underlay buffer for `view_id`,
    /// which holds a baked static background prefix while moving shell UI
    /// renders into the transparent overlay plane.
    pub fn add_underlay(&self, view_id: i64, dmabuf: &Dmabuf) -> bool {
        match self.gpu.import(dmabuf, Usage::Target, None) {
            Ok(image) => {
                let removed = {
                    let mut state = lock(&self.state);
                    state.underlays.insert(view_id, image);
                    state.underlay_baked.remove(&view_id);
                    state.underlay_active_epoch.remove(&view_id);
                    state
                        .underlay_overlay_epoch
                        .retain(|_, (view, _)| *view != view_id);
                    state.remove_retained(view_id)
                };
                if removed {
                    self.reap_vulkan();
                }
                true
            }
            Err(error) => {
                warn!(view = view_id, %error, "hardware underlay buffer not imported");
                false
            }
        }
    }

    /// Drops any imported hardware underlay buffer and baked state for `view_id`
    /// (called on output rebuild/teardown).
    pub fn clear_underlay(&self, view_id: i64) {
        let removed = {
            let mut state = lock(&self.state);
            state.underlays.remove(&view_id);
            state.underlay_baked.remove(&view_id);
            state.underlay_active_epoch.remove(&view_id);
            state
                .underlay_overlay_epoch
                .retain(|_, (view, _)| *view != view_id);
            state.remove_retained(view_id)
        };
        if removed {
            self.reap_vulkan();
        }
    }

    /// True when `view_id`'s dedicated underlay buffer already holds `key` and
    /// its baking submission has completed on the GPU, so a `kept` frame may
    /// skip Vulkan submission altogether.
    pub fn underlay_ready(&self, view_id: i64, key: u64) -> bool {
        let state = lock(&self.state);
        state
            .underlay_baked
            .get(&view_id)
            .is_some_and(|&(baked_key, baked_serial)| {
                baked_key == key && baked_serial <= state.completed
            })
    }

    /// Releases finished Vulkan submissions, returns unused slice versions to
    /// the slice pool, and prunes idle client and SHM imports. Needs no GL/EGL
    /// context and may be called on any frame path.
    pub fn reap_vulkan(&self) {
        let dropped = std::mem::take(&mut *lock(&self.dropped));
        let retired = {
            let mut state = lock(&self.state);
            Self::reap_vulkan_locked(&mut state, dropped)
        };
        self.pool_retired_slices(retired);
    }

    fn reap_vulkan_locked(state: &mut State, dropped: Vec<SliceKey>) -> Vec<Arc<Image>> {
        // Submissions on the single Vulkan graphics queue complete in strict
        // FIFO order of `frame.serial`. Poll in-flight frames oldest-first and
        // stop at the first busy fence so we do not issue redundant
        // `vkGetFenceStatus` (`DRM_IOCTL_SYNCOBJ_WAIT`) ioctls on newer frames
        // that cannot have completed yet.
        let mut completed = state.completed;
        let mut in_flight: [(u64, usize); MAX_FRAMES] = [(0, 0); MAX_FRAMES];
        let mut in_flight_count = 0usize;
        for (idx, frame) in state.frames.iter_mut().enumerate() {
            if frame.in_flight {
                if in_flight_count < in_flight.len() {
                    in_flight[in_flight_count] = (frame.serial, idx);
                    in_flight_count += 1;
                } else if frame.idle() {
                    completed = completed.max(frame.serial);
                }
            } else if frame.idle() {
                completed = completed.max(frame.serial);
            }
        }
        in_flight[..in_flight_count].sort_unstable_by_key(|&(serial, _)| serial);
        for &(_, idx) in &in_flight[..in_flight_count] {
            let frame = &mut state.frames[idx];
            if frame.idle() {
                completed = completed.max(frame.serial);
            } else {
                break;
            }
        }
        state.completed = completed;
        Self::collect_samples(state);
        state.sync_backdrop_fast();
        let mut scratch = std::mem::take(&mut state.reap_retired);
        let staged_slices = state
            .staged
            .as_ref()
            .map_or(&[][..], |(_, staged)| staged.slices.as_slice());
        let retired = retire_slices(
            &mut state.slices,
            dropped,
            staged_slices,
            completed,
            &mut scratch,
        );
        state.reap_retired = scratch;
        let serial = state.serial;
        let view_serials = &state.view_serials;
        state.clients.retain(|weak, import| {
            !weak.is_gone()
                && retain_client_import(view_serials, import.view_id, import.last_view_serial)
        });
        state.uploads.retain(|_, import| {
            serial.saturating_sub(import.last_serial) < CLIENT_IMPORT_IDLE_SUBMITS
        });
        retired
    }

    /// Moves the samples of completed submissions to the sampler.
    fn collect_samples(state: &mut State) {
        let now = std::time::Instant::now();
        for frame in &mut state.frames {
            if !frame.sampled.is_empty() {
                state.backdrop.finished(frame.sampled.drain(..), now);
            }
        }
    }

    /// Replaces the shell's backdrop sample requests
    /// (`backdrop_sample.rs`). An empty list stops sampling.
    pub fn set_backdrop_samples(&self, requests: &[backdrop_sample::BackdropSampleRequest]) {
        let mut state = lock(&self.state);
        state.backdrop.set(requests, std::time::Instant::now());
        state.sync_backdrop_fast();
    }

    /// When a frame is wanted for a backdrop sample on a still screen: the
    /// last frames of a motion went past a request before it was due.
    pub fn backdrop_sample_catch_up_at(&self) -> Option<std::time::Instant> {
        match self.backdrop_fast.catch_up_at() {
            backdrop_sample::FastCatchUp::Exact(at) => at,
            backdrop_sample::FastCatchUp::SlowPath => lock(&self.state).backdrop.catch_up_at(),
        }
    }

    /// Whether a frame is wanted now for a backdrop sample on a still
    /// screen (`backdrop_sample_catch_up_at`). True once per such sample.
    pub fn take_backdrop_sample_catch_up(&self, now: std::time::Instant) -> bool {
        if !self.backdrop_fast.catch_up_due_or_slow(now) {
            return false;
        }
        let mut state = lock(&self.state);
        let wanted = state.backdrop.catch_up(now);
        state.sync_backdrop_fast();
        wanted
    }

    /// Samples taken since the last call, the newest per request. Looks at
    /// completed submissions without waiting for any.
    pub fn take_backdrop_samples(&self) -> Vec<backdrop_sample::BackdropSample> {
        if !self.backdrop_fast.samples_pending() {
            return Vec::new();
        }
        let mut state = lock(&self.state);
        if state.backdrop.is_empty() {
            state.sync_backdrop_fast();
            return Vec::new();
        }
        let completed = poll_frames_fifo_where(
            &mut state.frames,
            Frame::has_pending_samples,
            |frame| frame.serial,
            Frame::idle,
        );
        state.completed = state.completed.max(completed);
        Self::collect_samples(&mut state);
        let samples = state.backdrop.take();
        state.sync_backdrop_fast();
        samples
    }

    fn pool_retired_slices(&self, retired: Vec<Arc<Image>>) {
        // Runs outside `self.state`: `slice_pool` must never be acquired while
        // holding `self.state` (it may spawn/join its janitor or destroy
        // evicted Vulkan images).
        for image in retired {
            // A Vulkan-written version nothing else holds goes to the pool.
            if let Ok(image) = Arc::try_unwrap(image) {
                self.slice_pool.put(image);
            }
        }
    }

    /// Destroys retired GLES client-conversion targets whose Vulkan images are
    /// no longer held by any frame. Raster thread, raster context current.
    pub fn reap_gles(&self, gl: &crate::GlApi, display: &crate::EGLDisplayHandle) {
        self.reap_conversions(gl, display);
    }

    /// Releases what finished submissions held and destroys slice versions
    /// nothing uses any more. Raster thread, raster context current.
    pub fn reap(&self, gl: &crate::GlApi, display: &crate::EGLDisplayHandle) {
        self.reap_vulkan();
        self.reap_gles(gl, display);
    }

    /// Drops a texture's SHM image once its source is gone; frames that
    /// still sample it hold it until they complete.
    pub fn forget_texture(&self, texture_id: i64) {
        self.forget_conversions(texture_id);
        let (dropped_retained, retired) = {
            let mut state = lock(&self.state);
            let dropped_retained =
                state.remove_retained_matching(|retained| retained.tracks_texture(texture_id));
            (
                dropped_retained,
                (
                    state.uploads.remove(&texture_id),
                    state.merged.remove(&texture_id),
                ),
            )
        };
        drop(retired);
        if dropped_retained {
            self.reap_vulkan();
        }
    }

    /// Invalidates retained scene(s) for `view_id` (or all views when `None`)
    /// and immediately reaps any released slices back to `SlicePool`.
    pub fn invalidate_retained(&self, view_id: Option<i64>) {
        let removed = {
            let mut state = lock(&self.state);
            match view_id {
                Some(view_id) => state.remove_retained(view_id),
                None => state.clear_retained(),
            }
        };
        if removed {
            self.reap_vulkan();
        }
    }

    /// Returns whether `view_id` holds a retained scene that tracks every
    /// texture in `dirty_textures` and can attempt a pure-Vulkan replay.
    pub fn has_retained_for_textures(&self, view_id: i64, dirty_textures: &[i64]) -> bool {
        if dirty_textures.is_empty() || self.has_unwaited_conversions.load(Ordering::Acquire) {
            return false;
        }
        let state = lock(&self.state);
        if state.broken || state.gles_read {
            return false;
        }
        let Some(retained) = state.retained.get(&view_id) else {
            return false;
        };
        if !retained.tracks_all_textures(dirty_textures) {
            return false;
        }
        if let Some(direct) = &retained.direct {
            if let RetainedDirectKind::Underlay {
                split_step,
                underlay_key,
            } = direct.kind
                && !state.underlay_replay_valid(view_id, retained.size, split_step, underlay_key)
            {
                return false;
            }
            plane_candidates::can_replay_direct(view_id, direct.serial, &direct.template)
        } else {
            !state.unaccounted.contains(&view_id)
                && state.shown.contains_key(&view_id)
                && !plane_candidates::direct_ready_to_promote(view_id, retained.size)
        }
    }

    /// Diagnostic reason why `has_retained_for_textures` would decline `view_id`
    /// (used only when `DENIAL_RENDER_AUDIT=1` is active).
    pub fn retained_debug_status(&self, view_id: i64, dirty_textures: &[i64]) -> &'static str {
        if dirty_textures.is_empty() {
            return "sc_empty_dirty";
        }
        if self.has_unwaited_conversions.load(Ordering::Acquire) {
            return "sc_unwaited_conv";
        }
        let state = lock(&self.state);
        if state.broken {
            return "sc_broken";
        }
        if state.gles_read {
            return "sc_gles_read";
        }
        let Some(retained) = state.retained.get(&view_id) else {
            return state.retained_reject.unwrap_or("sc_no_retained");
        };
        if !retained.tracks_all_textures(dirty_textures) {
            return "sc_untracked_tex";
        }
        if let Some(direct) = &retained.direct {
            if let RetainedDirectKind::Underlay {
                split_step,
                underlay_key,
            } = direct.kind
                && !state.underlay_replay_valid(view_id, retained.size, split_step, underlay_key)
            {
                "sc_underlay_stale"
            } else if plane_candidates::can_replay_direct(view_id, direct.serial, &direct.template)
            {
                "sc_ok"
            } else {
                "sc_direct_stale"
            }
        } else if state.unaccounted.contains(&view_id) {
            "sc_unaccounted"
        } else if !state.shown.contains_key(&view_id) {
            "sc_no_shown"
        } else if plane_candidates::direct_ready_to_promote(view_id, retained.size) {
            "sc_promote_direct"
        } else {
            "sc_ok"
        }
    }

    /// None unless every buffer in `framebuffers` (at least one) was
    /// imported; then whether materials can copy from all of them.
    pub fn targets_copyable(&self, framebuffers: impl IntoIterator<Item = u32>) -> Option<bool> {
        let state = lock(&self.state);
        let mut copyable = None;
        for framebuffer in framebuffers {
            let target = state.targets.get(&framebuffer)?;
            copyable = Some(copyable.unwrap_or(true) && target.copyable);
        }
        copyable
    }

    /// An output frame of `view_id` GLES presented while the composer is
    /// on. Its damage never reached the composer: the view's frosts can no
    /// longer tell what changed below them.
    pub fn gles_presented(&self, view_id: i64) {
        let mut state = lock(&self.state);
        state.unaccount(view_id);
        state.tally.gles(&self.gpu, &self.slice_pool);
    }

    /// The view's last frame never reached the screen.
    pub fn frame_lost(&self, view_id: i64) {
        lock(&self.state).unaccount(view_id);
    }

    /// A direct frame of `view_id` the composer did not draw: none of its
    /// output buffer shows, unless it `kept` the overlay already on screen.
    pub fn direct_undrawn(&self, view_id: i64, kept: bool) {
        let mut state = lock(&self.state);
        if state.underlay_active_epoch.contains_key(&view_id) {
            state
                .underlay_overlay_epoch
                .retain(|_, (view, _)| *view != view_id);
            state.partly_drawn_underlay(view_id);
        } else {
            state.partly_drawn(view_id);
        }
        if !kept {
            plane_candidates::overlay_lost(view_id);
        }
    }

    /// Why the composer did not draw a staged frame.
    pub fn declined(&self, reason: &'static str) {
        lock(&self.state).tally.decline(reason);
    }

    pub fn begin(&self, view_id: i64) -> u64 {
        let mut state = lock(&self.state);
        if state.broken || state.targets.is_empty() {
            return 0;
        }
        if let Some((_, staged)) = state.staged.take() {
            state.unaccount(staged.view_id);
        }
        state.ticket = state.ticket.wrapping_add(1).max(1);
        state.ticket_view = view_id;
        state.ticket
    }

    /// Whether frame `ticket`'s view holds a frost made from the engine's
    /// backdrop `token`. The engine then leaves that backdrop's readback out
    /// of the frame's damage; should the frame make the frost again after
    /// all, it redraws the frost's region and reports it (`submit_locked`).
    pub fn pin_backdrop(&self, ticket: u64, token: i64) -> bool {
        // Diagnostic: DENIAL_COMPOSER_NO_PIN=1 measures without pins.
        static NO_PIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *NO_PIN.get_or_init(|| std::env::var_os("DENIAL_COMPOSER_NO_PIN").is_some()) {
            return false;
        }
        let state = lock(&self.state);
        let view_id = state.ticket_view;
        ticket == state.ticket
            && (!state.unaccounted.contains(&view_id)
                || state.underlay_active_epoch.contains_key(&view_id))
            && state.frosts.iter().any(|(&(view, _), cached)| {
                view == view_id
                    && !cached.stale
                    && cached.idle_frames == 0
                    && cached.engine_token == Some(token)
            })
    }

    /// Returns a finished `Staged` frame's backing allocations to the composer
    /// so the next frame reuses them instead of reallocating.
    pub fn recycle_staged(&self, mut staged: Staged) {
        staged.clear();
        lock(&self.state).staged_scratch = Some(staged);
    }

    /// A begun frame the composer will not draw: the engine composes it or
    /// drops it, after planning its damage (maybe with pins).
    /// The raster task ended: a staged frame its view's root present did
    /// not take is dropped with the client buffers it holds, and the view
    /// redraws whole.
    pub fn abandon_staged(&self) {
        let mut state = lock(&self.state);
        if let Some((_, mut staged)) = state.staged.take() {
            state.unaccount(staged.view_id);
            staged.clear();
            state.staged_scratch = Some(staged);
        }
    }

    pub fn cancel(&self, ticket: u64) {
        let mut state = lock(&self.state);
        if state
            .staged
            .as_ref()
            .is_some_and(|(staged, _)| *staged == ticket)
            && let Some((_, mut staged)) = state.staged.take()
        {
            staged.clear();
            state.staged_scratch = Some(staged);
        }
        if ticket == state.ticket {
            let view_id = state.ticket_view;
            state.unaccount(view_id);
        }
    }

    pub fn drop_engine_ref(&self, key: SliceKey) {
        lock(&self.dropped).push(key);
    }

    /// Storage GLES renders into and the composer samples: its buffer, the
    /// imported image, the EGLImage and the GL texture bound to it. The
    /// raster context is current. Takes no composer state.
    fn shared_storage(
        &self,
        width: u32,
        height: u32,
        fourcc: Fourcc,
        modifiers: &[Modifier],
        gl: &crate::GlApi,
        display: &smithay::backend::egl::EGLDisplay,
    ) -> Option<(GbmBuffer, Arc<Image>, usize, u32)> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return None;
        }
        // GBM picks among them: only those the image imports with, and
        // without one whose allocation did not import.
        let mut modifiers = self.gpu.0.importable(fourcc, (width, height), modifiers);
        let (bo, image, egl_image) = loop {
            if modifiers.is_empty() {
                warn!(
                    width,
                    height,
                    ?fourcc,
                    "no Stagecraft storage modifier imports at this size"
                );
                return None;
            }
            let bo = {
                let gbm = lock(&self.gbm);
                let raw = gbm
                    .create_buffer_object_with_modifiers::<()>(
                        width,
                        height,
                        fourcc,
                        modifiers.iter().copied(),
                    )
                    .map_err(
                        |error| warn!(%error, width, height, "Stagecraft storage allocation failed"),
                    )
                    .ok()?;
                GbmBuffer::from_bo(raw, false)
            };
            let dmabuf = bo
                .export()
                .map_err(|error| warn!(%error, "Stagecraft storage export failed"))
                .ok()?;
            let imported = self
                .gpu
                .import(&dmabuf, Usage::Sampled, None)
                .map_err(|error| error.to_string())
                .and_then(|image| {
                    display
                        .create_image_from_dmabuf(&dmabuf)
                        .map(|egl_image| (image, egl_image))
                        .map_err(|error| format!("EGLImage: {error}"))
                });
            match imported {
                Ok((image, egl_image)) => break (bo, image, egl_image),
                Err(error) => {
                    let chosen = smithay::backend::allocator::Buffer::format(&dmabuf).modifier;
                    warn!(%error, ?chosen, "Stagecraft storage import failed; trying another modifier");
                    let before = modifiers.len();
                    modifiers.retain(|modifier| *modifier != chosen);
                    if modifiers.len() == before {
                        return None;
                    }
                }
            }
        };
        let mut gl_texture = 0;
        let mut previous_texture = 0;
        // SAFETY: the raster context is current (the engine's contract for
        // acquire_writer, the stage's for conversions); the image is live.
        // The engine's texture binding is put back.
        let error = unsafe {
            let _ = (gl.get_error)();
            (gl.get_integer_v)(crate::gl::TEXTURE_BINDING_2D, &mut previous_texture);
            (gl.gen_textures)(1, &mut gl_texture);
            (gl.bind_texture)(crate::gl::TEXTURE_2D, gl_texture);
            (gl.image_target_texture)(crate::gl::TEXTURE_2D, egl_image.cast());
            (gl.bind_texture)(crate::gl::TEXTURE_2D, previous_texture as u32);
            (gl.get_error)()
        };
        if gl_texture == 0 || error != crate::gl::NO_ERROR {
            warn!(
                error = format_args!("{error:#x}"),
                "Stagecraft storage GL binding failed"
            );
            // SAFETY: as above; the texture and image have not escaped.
            unsafe {
                if gl_texture != 0 {
                    (gl.delete_textures)(1, &gl_texture);
                }
                smithay::backend::egl::ffi::egl::DestroyImageKHR(
                    display.get_display_handle().handle,
                    egl_image as *const std::ffi::c_void,
                );
            }
            return None;
        }
        Some((bo, image, egl_image as usize, gl_texture))
    }

    /// The device was lost: every later frame declines.
    pub fn broken(&self) -> bool {
        lock(&self.state).broken
    }

    /// The device the engine renders on.
    pub fn shell_device(&self) -> ShellDevice {
        self.gpu.shell_device()
    }

    /// Fresh private storage for one slice version the engine renders with
    /// Impeller Vulkan on the shared queue. Raster thread.
    pub fn acquire_writer_vk(&self, width: u32, height: u32) -> Option<SliceWriterVk> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return None;
        }
        // Try the slice pool before polling Vulkan fences: when a warm slice
        // already waits in the pool we avoid redundant per-slice
        // `vkGetFenceStatus` (`DRM_IOCTL_SYNCOBJ_WAIT`) ioctls. Only reap on a
        // pool miss so recently dropped/finished slices are reclaimed before
        // falling back to a fresh Vulkan allocation.
        let pooled = self.slice_pool.take(width, height).or_else(|| {
            self.reap_vulkan();
            self.slice_pool.take(width, height)
        });
        let max_target = {
            let mut state = lock(&self.state);
            state.tally.slices_pooled += u64::from(pooled.is_some());
            state.tally.slices_allocated += u64::from(pooled.is_none());
            if pooled.is_none() {
                state
                    .targets
                    .values()
                    .fold((0u32, 0u32), |(max_w, max_h), target| {
                        (max_w.max(target.size.0), max_h.max(target.size.1))
                    })
            } else {
                (0, 0)
            }
        };
        // A pooled image's contents are discarded: the engine clears every
        // slice it renders, from UNDEFINED.
        let image = if let Some(image) = pooled {
            image
        } else {
            // A miss gets storage a step larger, so a growing slice reuses
            // it for the next frames instead of allocating each one, capped at
            // the output target's 64-pixel-aligned extent so full-viewport
            // slices do not overshoot into the next ladder rung.
            let (cap_w, cap_h) = slice_target_cap(width, height, max_target);
            self.gpu
                .slice_image(
                    (slice_extent(width, cap_w), slice_extent(height, cap_h)),
                    ash::vk::ImageUsageFlags::COLOR_ATTACHMENT
                        | ash::vk::ImageUsageFlags::INPUT_ATTACHMENT
                        | ash::vk::ImageUsageFlags::SAMPLED
                        | ash::vk::ImageUsageFlags::TRANSFER_SRC
                        | ash::vk::ImageUsageFlags::TRANSFER_DST,
                )
                .map_err(|error| warn!(%error, width, height, "Stagecraft slice allocation failed"))
                .ok()?
        };
        let writer = SliceWriterVk {
            struct_size: 0,
            key: SliceKey {
                allocation: self.next_allocation.fetch_add(1, Ordering::Relaxed),
                generation: 1,
            },
            image: ash::vk::Handle::as_raw(image.image),
            image_view: ash::vk::Handle::as_raw(image.view),
            format: image.format.as_raw() as u32,
            layout: ash::vk::ImageLayout::UNDEFINED.as_raw() as u32,
            // A pooled image may be larger than asked for.
            width: image.size.0,
            height: image.size.1,
        };
        let slice = Slice {
            image: Arc::new(image),
            engine_ref: true,
            last_serial: 0,
        };
        lock(&self.state)
            .slices
            .insert(writer.key.allocation, slice);
        Some(writer)
    }

    /// The engine composes a frame itself from composer storage. GLES is
    /// already ordered after every submission; the next submission must
    /// wait for this read.
    pub fn prepare_gles_read(&self) {
        lock(&self.state).gles_read = true;
    }

    /// GLES presented an output frame fenced by `fence`.
    pub fn gles_fenced(&self, fence: &OwnedFd) {
        let shared = share(fence);
        lock(&self.state).last_gles_fence = shared;
    }

    /// Blocks until every submission completed. Failure paths only.
    pub fn wait_idle(&self) {
        let mut state = lock(&self.state);
        let mut completed = state.completed;
        for frame in &mut state.frames {
            frame.wait_idle();
            completed = completed.max(frame.serial);
        }
        state.completed = completed;
        state.sync_backdrop_fast();
    }

    pub fn take_staged(&self, view_id: i64) -> Option<Staged> {
        let mut state = lock(&self.state);
        if state
            .staged
            .as_ref()
            .is_some_and(|(_, staged)| staged.view_id == view_id)
        {
            state.staged.take().map(|(_, staged)| staged)
        } else {
            None
        }
    }

    /// What the next submission waits for on the GLES side: a fresh fence
    /// for GLES reads of composer storage or unwaited conversions, else the
    /// last output present's fence while it may still run.
    pub fn producer_wait(&self) -> ProducerWait {
        let mut state = lock(&self.state);
        // Slices precede the submission on the same queue.
        if state.gles_read || self.has_unwaited_conversions.load(Ordering::Acquire) {
            return ProducerWait::Fresh;
        }
        match state.last_gles_fence.as_ref().and_then(share) {
            Some(fence) => ProducerWait::Existing(fence),
            None => {
                state.last_gles_fence = None;
                ProducerWait::None
            }
        }
    }

    /// Draws `staged` into `framebuffer` after `wait`. Returns the
    /// submission's completion, None when it already completed.
    ///
    /// A failed submission draws nothing and leaves the composer usable:
    /// the view's next frame redraws and reports everything, and waits for
    /// all GLES work. Only a lost device disables the composer.
    pub fn submit(
        &self,
        staged: &mut Staged,
        framebuffer: u32,
        damage: FrameDamage<'_>,
        wait: Option<OwnedFd>,
    ) -> Result<Submitted, String> {
        match self.submit_or_skip(staged, framebuffer, damage, true, |_| Ok(wait))? {
            SubmitOutcome::Submitted(submitted) => Ok(submitted),
            SubmitOutcome::Unchanged => unreachable!("must_present submit never skips"),
        }
    }

    /// Captures a pure-Vulkan `RetainedScene` snapshot from `staged` prior to
    /// `resolve_frosts` / `cull_after_frosts` mutation. Returns `None` if any
    /// safety invariant is violated (e.g. borrowed Impeller images, GLES
    /// conversions, merged windows, aliased client images, or unknown step
    /// images).
    fn capture_retained(
        &self,
        state: &mut State,
        staged: &Staged,
        size: (u32, u32),
    ) -> Option<RetainedScene> {
        if !RetainedScene::is_eligible(staged) {
            let tracked_unseen: usize = staged
                .tracked_clients
                .iter()
                .map(|spec| spec.unseen_textures.len())
                .sum();
            state.retained_reject = Some(
                if staged
                    .direct
                    .as_ref()
                    .is_some_and(|d| !direct_eligible_for_retained(d))
                {
                    "cap_direct"
                } else if staged.scene_revision & ENGINE_COMPOSED != 0 {
                "cap_engine_composed"
            } else if staged.converted != 0 {
                "cap_converted"
            } else if !staged.merges.is_empty() {
                "cap_merges"
            } else if !staged.merged_windows.is_empty() {
                "cap_merged_windows"
            } else if !staged.omitted.is_empty() {
                "cap_omitted"
            } else if staged.credits.len() != tracked_unseen {
                "cap_credits"
            } else if staged.clients.is_empty() {
                "cap_no_clients"
            } else {
                "cap_no_tracked_clients"
            });
            return None;
        }
        // Reject aliasing where two distinct single-image scene texture IDs
        // happened to share the same underlying VkImage pointer.
        for (i, a) in staged.tracked_clients.iter().enumerate() {
            let TrackedClientKind::Single { image_ptr: ptr_a, .. } = a.kind else {
                continue;
            };
            for b in &staged.tracked_clients[i + 1..] {
                let TrackedClientKind::Single { image_ptr: ptr_b, .. } = b.kind else {
                    continue;
                };
                if ptr_a == ptr_b && a.scene_texture_id != b.scene_texture_id {
                    state.retained_reject = Some("cap_aliased");
                    return None;
                }
            }
        }
        let mut retained = state.retained_scratch.take().unwrap_or_default();
        retained.clear();
        let mut step_reject: Option<&'static str> = None;
        let populated = (|| -> Option<()> {
            retained.clients.reserve(staged.tracked_clients.len());
            let mut any_visible = false;
            for spec in &staged.tracked_clients {
                let draw = staged.draws.get(spec.draw_index as usize)?;
                let visible = !draw.hidden();
                any_visible |= visible;
                let kind = match &spec.kind {
                    TrackedClientKind::Single {
                        sampled_texture_id,
                        opaque,
                        ycbcr,
                        generation,
                        backing,
                        ..
                    } => RetainedClientKind::Single {
                        sampled_texture_id: *sampled_texture_id,
                        opaque: *opaque,
                        ycbcr: *ycbcr,
                        last_generation: *generation,
                        last_backing: backing.clone(),
                    },
                    TrackedClientKind::Layered {
                        total_layers,
                        kept,
                        layers,
                    } => RetainedClientKind::Layered {
                        total_layers: *total_layers,
                        kept: *kept,
                        layers: layers
                            .iter()
                            .map(|layer| RetainedLayerState {
                                sampled_texture_id: layer.sampled_texture_id,
                                quad: layer.quad,
                                uv: layer.uv,
                                limits: layer.limits,
                                opacity: layer.opacity,
                                grade: layer.grade,
                                size: layer.size,
                                target_bounds: layer.target_bounds,
                                opaque: layer.opaque,
                                ycbcr: layer.ycbcr,
                                planes: layer.planes,
                                last_generation: layer.generation,
                                last_backing: layer.backing.clone(),
                            })
                            .collect(),
                    },
                };
                retained.clients.push(RetainedClient {
                    scene_texture_id: spec.scene_texture_id,
                    bounds: spec.bounds,
                    scene_from_texture: spec.scene_from_texture,
                    target_bounds: spec.target_bounds,
                    visible,
                    size: spec.size,
                    placement: spec.placement,
                    grade: spec.grade,
                    look: spec.look.clone(),
                    unseen_textures: spec.unseen_textures.clone(),
                    kind,
                });
            }
            if !any_visible {
                step_reject = Some("cap_none_visible");
                return None;
            }
            if let Some(direct) = &staged.direct {
                let serial = plane_candidates::serial(staged.view_id);
                if serial == 0 {
                    step_reject = Some("cap_direct_untracked");
                    return None;
                }
                let kind = if let Some((split_step, underlay_key)) = direct.underlay {
                    if !direct_eligible_for_retained(direct)
                        || split_step == 0
                        || split_step >= staged.steps.len()
                        || direct.buffer.dmabuf.y_inverted()
                        || (direct.buffer.dmabuf.width(), direct.buffer.dmabuf.height()) != size
                        || state
                            .underlays
                            .get(&staged.view_id)
                            .is_none_or(|img| img.size != size)
                    {
                        step_reject = Some("cap_underlay_missing");
                        return None;
                    }
                    RetainedDirectKind::Underlay {
                        split_step,
                        underlay_key,
                    }
                } else {
                    let Some(cover_client_idx) = staged
                        .tracked_clients
                        .iter()
                        .position(|spec| spec.draw_index == direct.cover)
                    else {
                        step_reject = Some("cap_direct_untracked");
                        return None;
                    };
                    let cover_layer_idx =
                        match (direct.cover_layer, &retained.clients[cover_client_idx].kind) {
                            (None, RetainedClientKind::Single { .. }) => None,
                            (Some(raw_idx), RetainedClientKind::Layered { kept, .. })
                                if kept.get(raw_idx) == Some(&true) =>
                            {
                                Some(kept[..raw_idx].iter().filter(|&&k| k).count())
                            }
                            _ => {
                                step_reject = Some("cap_direct_untracked");
                                return None;
                            }
                        };
                    RetainedDirectKind::Strip {
                        cover_client_idx,
                        cover_layer_idx,
                    }
                };
                let mut template = direct.clone();
                template.buffer.guard = None;
                template.kept = false;
                template.underlay_baked = false;
                retained.direct = Some(RetainedDirect {
                    kind,
                    serial,
                    template,
                });
            }
            retained.steps.reserve(staged.steps.len());
            for (step_idx, step) in staged.steps.iter().enumerate() {
                match step {
                    Step::Draws(batch) => {
                        if batch.layers.is_some() {
                            if batch.count != 1 {
                                step_reject = Some("cap_batch_layers");
                                return None;
                            }
                            let Some(client_idx) =
                                staged.tracked_clients.iter().position(|spec| {
                                    spec.draw_index == batch.first
                                        && matches!(spec.kind, TrackedClientKind::Layered { .. })
                                })
                            else {
                                step_reject = Some("cap_batch_layers");
                                return None;
                            };
                            retained.steps.push(Step::Draws(Batch {
                                image: Arc::clone(&self.placeholder),
                                look: Arc::clone(&self.no_look),
                                nearest: batch.nearest,
                                first: batch.first,
                                count: batch.count,
                                content: batch.content,
                                damage_tracked: batch.damage_tracked,
                                layers: None,
                            }));
                            retained.step_bindings.push(RetainedStepBinding::Batch {
                                step_idx,
                                client_idx,
                            });
                            continue;
                        }
                        let ptr = Arc::as_ptr(&batch.image) as usize;
                        if let Some(client_idx) = staged.tracked_clients.iter().position(|spec| {
                            matches!(
                                spec.kind,
                                TrackedClientKind::Single { image_ptr, .. } if image_ptr == ptr
                            )
                        }) {
                            retained.steps.push(Step::Draws(Batch {
                                image: Arc::clone(&self.placeholder),
                                look: Arc::clone(&self.no_look),
                                nearest: batch.nearest,
                                first: batch.first,
                                count: batch.count,
                                content: batch.content,
                                damage_tracked: batch.damage_tracked,
                                layers: None,
                            }));
                            retained.step_bindings.push(RetainedStepBinding::Batch {
                                step_idx,
                                client_idx,
                            });
                        } else {
                            // Every non-client draw batch must reference either
                            // Stagecraft's placeholder or an immutable slice owned
                            // by `state.slices`.
                            let is_owned_slice = Arc::ptr_eq(&batch.image, &self.placeholder)
                                || staged.slices.iter().any(|key| {
                                    state
                                        .slices
                                        .get(&key.allocation)
                                        .is_some_and(|slice| Arc::ptr_eq(&slice.image, &batch.image))
                                });
                            if !is_owned_slice {
                                step_reject = Some("cap_unowned_batch");
                                return None;
                            }
                            retained.steps.push(clone_step(step));
                        }
                    }
                    Step::Material(material) => {
                        let cloned = match &material.window {
                            Some(window) => {
                                let Some(client_idx) = staged
                                    .tracked_clients
                                    .iter()
                                    .position(|spec| spec.draw_index == window.draw)
                                else {
                                    step_reject = Some("cap_win_untracked");
                                    return None;
                                };
                                retained.step_bindings.push(RetainedStepBinding::Window {
                                    step_idx,
                                    client_idx,
                                });
                                Step::Material(MaterialStep {
                                    record: material.record,
                                    plan: material.plan,
                                    frost: None,
                                    fresh: false,
                                    below: 0,
                                    made: 0,
                                    window: Some(WindowDraw {
                                        draw: window.draw,
                                        image: Arc::clone(&self.placeholder),
                                        look: Arc::clone(&self.no_look),
                                        nearest: window.nearest,
                                        content: window.content,
                                        layers: None,
                                        opaque_surface: window.opaque_surface,
                                    }),
                                    frozen: material
                                        .frozen
                                        .as_ref()
                                        .map(|(image, content)| (Arc::clone(image), *content)),
                                    shared_with_leader: None,
                                    chain_from: None,
                                    direct_source: None,
                                    visible: Vec::new(),
                                })
                            }
                            None => clone_step(step),
                        };
                        retained.steps.push(cloned);
                    }
                    Step::Shapes { .. } | Step::TexQuads { .. } => {
                        retained.steps.push(clone_step(step));
                    }
                }
            }
            if let Some(RetainedDirect {
                kind: RetainedDirectKind::Underlay { split_step, .. },
                ..
            }) = &retained.direct
                && retained
                    .step_bindings
                    .iter()
                    .any(|binding| binding.step_idx() < *split_step)
            {
                step_reject = Some("cap_underlay_client");
                return None;
            }
            Some(())
        })();
        if populated.is_none() {
            state.retained_reject = Some(step_reject.unwrap_or("cap_populate"));
            state.recycle_retained(retained);
            return None;
        }
        state.retained_reject = None;
        retained.id = state.next_retained_id();
        retained.view_id = staged.view_id;
        retained.size = size;
        retained.output_from_scene = staged.output_from_scene;
        retained.scene_revision = staged.scene_revision;
        retained.draws.extend_from_slice(&staged.draws);
        retained.glasses.extend_from_slice(&staged.glasses);
        retained.clips.extend_from_slice(&staged.clips);
        retained.edges.extend_from_slice(&staged.edges);
        retained.shapes.extend_from_slice(&staged.shapes);
        retained.grad_stops.extend_from_slice(&staged.grad_stops);
        retained.tex_quads.extend_from_slice(&staged.tex_quads);
        retained.grades.extend_from_slice(&staged.grades);
        retained.direct_ndc = staged.direct_ndc;
        retained.engine_tokens.extend_from_slice(&staged.engine_tokens);
        retained
            .backdrop_groups
            .extend_from_slice(&staged.backdrop_groups);
        retained.outputs.extend_from_slice(&staged.outputs);
        retained.slices.extend_from_slice(&staged.slices);
        retained
            .shown_textures
            .extend_from_slice(&staged.shown_textures);
        retained
            .hidden_textures
            .extend_from_slice(&staged.hidden_textures);
        retained
            .missing_textures
            .extend_from_slice(&staged.missing_textures);
        Some(retained)
    }

    /// Replays `view_id`'s retained composed scene directly into `framebuffer`
    /// with freshly resolved client buffer(s), recomputing damage and frosts
    /// natively in Vulkan without waking Flutter or touching EGL/GLES.
    pub fn replay_retained(
        &self,
        view_id: i64,
        framebuffer: u32,
        existing_damage: &[sys::FlutterRect],
        must_present: bool,
        resolve: &mut dyn Resolve,
        make_acquire_wait: impl FnOnce(Option<OwnedFd>, &[SampledClient]) -> Option<OwnedFd>,
    ) -> Result<ReplayOutcome, String> {
        if self.has_unwaited_conversions.load(Ordering::Acquire) {
            return Ok(ReplayOutcome::Fallback);
        }
        // Snapshot client specs into reusable scratch buffers outside
        // `self.state` so `resolve.client` never nests locks with `self.state`
        // and steady-state 120 Hz replays avoid per-frame heap allocations.
        let (retained_id, target_size, mut specs, mut missing_textures, mut resolved, is_direct) = {
            let mut state = lock(&self.state);
            if state.broken || state.gles_read {
                return Ok(ReplayOutcome::Fallback);
            }
            let Some(target) = state.targets.get(&framebuffer) else {
                return Ok(ReplayOutcome::Fallback);
            };
            let Some(retained) = state.retained.get(&view_id) else {
                return Ok(ReplayOutcome::Fallback);
            };
            if retained.size != target.size {
                return Ok(ReplayOutcome::Fallback);
            }
            let is_direct = if let Some(direct) = &retained.direct {
                if !plane_candidates::can_replay_direct(view_id, direct.serial, &direct.template) {
                    return Ok(ReplayOutcome::Fallback);
                }
                if let RetainedDirectKind::Underlay {
                    split_step,
                    underlay_key,
                } = direct.kind
                    && !state.underlay_replay_valid(view_id, target.size, split_step, underlay_key)
                {
                    return Ok(ReplayOutcome::Fallback);
                }
                if direct.template.transparent
                    && state
                        .overlays
                        .get(&framebuffer)
                        .is_none_or(|o| o.size != target.size)
                {
                    return Ok(ReplayOutcome::Fallback);
                }
                true
            } else {
                if state.unaccounted.contains(&view_id)
                    || !state.shown.contains_key(&view_id)
                    || plane_candidates::direct_ready_to_promote(view_id, target.size)
                {
                    return Ok(ReplayOutcome::Fallback);
                }
                false
            };
            let retained_id = retained.id;
            let target_size = target.size;
            let mut specs = std::mem::take(&mut state.replay_specs_scratch);
            let mut missing_textures = std::mem::take(&mut state.replay_missing_scratch);
            let mut resolved = std::mem::take(&mut state.replay_resolved_scratch);
            let retained = state.retained.get(&view_id).expect("checked retained");
            specs.clone_from(&retained.clients);
            missing_textures.clear();
            missing_textures.extend_from_slice(&retained.missing_textures);
            resolved.clear();
            resolved.reserve(specs.len());
            (
                retained_id,
                target_size,
                specs,
                missing_textures,
                resolved,
                is_direct,
            )
        };

        for &(missing_id, bounds) in &missing_textures {
            if !matches!(resolve.client(missing_id, bounds), Ok(Client::Missing)) {
                return Ok(ReplayOutcome::Fallback);
            }
        }

        for spec in &specs {
            let Ok(client) = resolve.client(spec.scene_texture_id, spec.bounds) else {
                return Ok(ReplayOutcome::Fallback);
            };
            let content = client.content();
            let declared_opaque = client.declared_opaque();
            let grade = client.color_grade();
            match &spec.kind {
                RetainedClientKind::Single {
                    sampled_texture_id,
                    last_generation,
                    last_backing,
                    ..
                } => {
                    let Client::Image {
                        placement,
                        sampled,
                        look,
                        unseen,
                    } = client
                    else {
                        return Ok(ReplayOutcome::Fallback);
                    };
                    if placement != spec.placement
                        || sampled.source.pixel_size() != spec.size
                        || grade != spec.grade
                    {
                        return Ok(ReplayOutcome::Fallback);
                    }
                    let same_look = match (&spec.look, &look) {
                        (None, None) => true,
                        (Some(prev), Some(curr)) => {
                            prev.as_ptr() == Arc::as_ptr(curr) && prev.strong_count() > 0
                        }
                        _ => false,
                    };
                    if !same_look {
                        return Ok(ReplayOutcome::Fallback);
                    }
                    let backing = Backing::of(&sampled.source);
                    let changed = sampled.texture_id != *sampled_texture_id
                        || sampled.generation != *last_generation
                        || backing != *last_backing;
                    resolved.push(ResolvedReplayClient {
                        look,
                        content,
                        changed,
                        unseen,
                        kind: ResolvedReplayKind::Single {
                            sampled,
                            declared_opaque,
                            backing,
                        },
                    });
                }
                RetainedClientKind::Layered {
                    total_layers,
                    kept,
                    layers: expected_layers,
                } => {
                    let Client::Merged {
                        placement,
                        merged,
                        look,
                    } = client
                    else {
                        return Ok(ReplayOutcome::Fallback);
                    };
                    if placement != spec.placement
                        || merged.size != spec.size
                        || grade != spec.grade
                        || merged.layers.len() != *total_layers
                    {
                        return Ok(ReplayOutcome::Fallback);
                    }
                    let same_look = match (&spec.look, &look) {
                        (None, None) => true,
                        (Some(prev), Some(curr)) => {
                            prev.as_ptr() == Arc::as_ptr(curr) && prev.strong_count() > 0
                        }
                        _ => false,
                    };
                    if !same_look {
                        return Ok(ReplayOutcome::Fallback);
                    }
                    let mut kept_layers = Vec::with_capacity(expected_layers.len());
                    let mut changed = false;
                    let mut expected_iter = expected_layers.iter();
                    for (layer, is_kept) in merged.layers.into_iter().zip(kept.iter().copied()) {
                        if !is_kept {
                            return Ok(ReplayOutcome::Fallback);
                        }
                        let Some(exp) = expected_iter.next() else {
                            return Ok(ReplayOutcome::Fallback);
                        };
                        if layer.quad != exp.quad
                            || layer.uv != exp.uv
                            || layer.limits != exp.limits
                            || layer.opacity != exp.opacity
                            || layer.color_grade() != exp.grade
                            || layer.sampled.source.pixel_size() != exp.size
                        {
                            return Ok(ReplayOutcome::Fallback);
                        }
                        let backing = Backing::of(&layer.sampled.source);
                        changed |= layer.sampled.texture_id != exp.sampled_texture_id
                            || layer.sampled.generation != exp.last_generation
                            || backing != exp.last_backing;
                        let layer_declared_opaque = layer.sampled.source.opaque();
                        let layer_content = merged_layer_content(&layer);
                        kept_layers.push(ResolvedReplayLayer {
                            sampled: layer.sampled,
                            declared_opaque: layer_declared_opaque,
                            backing,
                            content: layer_content,
                        });
                    }
                    if expected_iter.next().is_some() || kept_layers.is_empty() {
                        return Ok(ReplayOutcome::Fallback);
                    }
                    resolved.push(ResolvedReplayClient {
                        look,
                        content,
                        changed,
                        unseen: merged.unseen,
                        kind: ResolvedReplayKind::Layered {
                            layers: kept_layers,
                        },
                    });
                }
            }
        }

        let mut state = match self.lock_free_frame() {
            Ok(state) => state,
            Err(error) => {
                let mut state = lock(&self.state);
                specs.clear();
                missing_textures.clear();
                resolved.clear();
                state.replay_specs_scratch = specs;
                state.replay_missing_scratch = missing_textures;
                state.replay_resolved_scratch = resolved;
                if device::device_lost() {
                    state.broken = true;
                }
                state.unaccount(view_id);
                return Err(error);
            }
        };
        // Return snapshot scratch immediately (handles cleared) so every exit
        // path below preserves capacities without lingering buffer references.
        specs.clear();
        missing_textures.clear();
        state.replay_specs_scratch = specs;
        state.replay_missing_scratch = missing_textures;

        if state.broken
            || state.gles_read
            || self.has_unwaited_conversions.load(Ordering::Acquire)
            || (!is_direct
                && (state.unaccounted.contains(&view_id) || !state.shown.contains_key(&view_id)))
            || state
                .targets
                .get(&framebuffer)
                .is_none_or(|t| t.size != target_size)
            || state
                .retained
                .get(&view_id)
                .is_none_or(|retained| {
                    retained.id != retained_id || retained.direct.is_some() != is_direct
                })
        {
            resolved.clear();
            state.replay_resolved_scratch = resolved;
            return Ok(ReplayOutcome::Fallback);
        }

        let mut staged = state.staged_scratch.take().unwrap_or_default();
        let mut replay_scratch = std::mem::take(&mut state.replay_scratch);
        replay_scratch.clear_handles();
        let mut fallback = false;
        {
            let state_ref = &mut *state;
            let retained = state_ref.retained.get(&view_id).expect("checked retained");
            let live_direct = if let Some(ret_direct) = &retained.direct {
                if !plane_candidates::can_replay_direct(
                    view_id,
                    ret_direct.serial,
                    &ret_direct.template,
                ) || (ret_direct.template.transparent
                    && state_ref
                        .overlays
                        .get(&framebuffer)
                        .is_none_or(|o| o.size != target_size))
                {
                    fallback = true;
                    None
                } else {
                    match ret_direct.kind {
                        RetainedDirectKind::Strip {
                            cover_client_idx,
                            cover_layer_idx,
                        } => {
                            if let Some(cover_sampled) =
                                resolved.get(cover_client_idx).and_then(|cover_entry| {
                                    match (&cover_entry.kind, cover_layer_idx) {
                                        (ResolvedReplayKind::Single { sampled, .. }, None) => {
                                            Some(sampled)
                                        }
                                        (ResolvedReplayKind::Layered { layers }, Some(layer_idx)) => {
                                            layers.get(layer_idx).map(|layer| &layer.sampled)
                                        }
                                        _ => None,
                                    }
                                })
                                && let crate::ExternalTextureSource::Dmabuf {
                                    dmabuf,
                                    buffer_guard: Some(guard),
                                    ..
                                } = &cover_sampled.source
                                && !dmabuf.y_inverted()
                                && dmabuf.format() == ret_direct.template.buffer.dmabuf.format()
                                && (dmabuf.width(), dmabuf.height())
                                    == (
                                        ret_direct.template.buffer.dmabuf.width(),
                                        ret_direct.template.buffer.dmabuf.height(),
                                    )
                            {
                                let matrix = cover_sampled.source.color().and_then(|c| c.ycbcr);
                                let ycbcr = ret_direct.template.buffer.ycbcr.map(|_| {
                                    plane_candidates::Ycbcr::of(
                                        (dmabuf.width(), dmabuf.height()),
                                        matrix,
                                    )
                                });
                                if ycbcr == ret_direct.template.buffer.ycbcr {
                                    let mut direct = ret_direct.template.clone();
                                    direct.buffer.dmabuf = dmabuf.clone();
                                    direct.buffer.guard = Some(guard.clone());
                                    direct.kept = false;
                                    Some(direct)
                                } else {
                                    fallback = true;
                                    None
                                }
                            } else {
                                fallback = true;
                                None
                            }
                        }
                        RetainedDirectKind::Underlay {
                            split_step,
                            underlay_key,
                        } => {
                            if state_ref.underlay_replay_valid(
                                view_id,
                                target_size,
                                split_step,
                                underlay_key,
                            ) && let Some(dmabuf) = plane_candidates::underlay_dmabuf(view_id)
                                && dmabuf == ret_direct.template.buffer.dmabuf
                                && !dmabuf.y_inverted()
                                && (dmabuf.width(), dmabuf.height()) == target_size
                            {
                                let mut direct = ret_direct.template.clone();
                                direct.buffer.dmabuf = dmabuf;
                                direct.buffer.guard = None;
                                direct.kept = false;
                                direct.underlay_baked = false;
                                Some(direct)
                            } else {
                                fallback = true;
                                None
                            }
                        }
                    }
                }
            } else {
                None
            };
            retained.populate_staged(&mut staged);
            let serial = state_ref.serial;
            let view_serial = state_ref.view_serials.get(&view_id).copied().unwrap_or(0);
            replay_scratch.client_images.reserve(resolved.len());
            replay_scratch.updates.reserve(resolved.len());
            if !fallback {
            let import_sampled =
                |clients: &mut HashMap<smithay::backend::allocator::dmabuf::WeakDmabuf, ClientImport>,
                 uploads: &mut HashMap<i64, ShmImport>,
                 staged: &mut Staged,
                 sampled: &SampledClient|
                 -> Result<Arc<Image>, ()> {
                    match &sampled.source {
                        crate::ExternalTextureSource::Dmabuf { dmabuf, .. } => {
                            let weak = dmabuf.weak();
                            if let Some(import) = clients.get(&weak) {
                                Ok(Arc::clone(&import.image))
                            } else {
                                let matrix = sampled.source.color().and_then(|color| color.ycbcr);
                                let imported = if self.gpu.samples_planes(dmabuf) {
                                    self.gpu.import_planes(dmabuf, matrix)
                                } else {
                                    self.gpu.import(dmabuf, Usage::Sampled, matrix)
                                };
                                match imported {
                                    Ok(image) => {
                                        clients.insert(
                                            weak,
                                            ClientImport {
                                                image: Arc::clone(&image),
                                                view_id,
                                                last_view_serial: view_serial,
                                            },
                                        );
                                        Ok(image)
                                    }
                                    Err(_) => Err(()),
                                }
                            }
                        }
                        crate::ExternalTextureSource::Shm(frame) => self
                            .shm_image(
                                uploads,
                                serial,
                                &mut staged.uploads,
                                sampled.texture_id,
                                frame,
                            )
                            .map_err(|_| ()),
                    }
                };
            for (entry, client) in resolved.drain(..).zip(&retained.clients) {
                let Ok(look_image) =
                    self.look_image_in(&state_ref.looks, &mut staged, entry.look.as_ref())
                else {
                    fallback = true;
                    break;
                };
                match (entry.kind, &client.kind) {
                    (
                        ResolvedReplayKind::Single {
                            sampled,
                            declared_opaque,
                            backing,
                        },
                        RetainedClientKind::Single { opaque, ycbcr, .. },
                    ) => {
                        if resolved_once(&staged, &sampled).is_err() {
                            fallback = true;
                            break;
                        }
                        let Ok(image) = import_sampled(
                            &mut state_ref.clients,
                            &mut state_ref.uploads,
                            &mut staged,
                            &sampled,
                        ) else {
                            fallback = true;
                            break;
                        };
                        if image.size != client.size
                            || (image.opaque || declared_opaque) != *opaque
                            || image.ycbcr.is_some() != *ycbcr
                            || image.chroma.is_some()
                        {
                            fallback = true;
                            break;
                        }
                        if entry.changed && client.visible {
                            if replay_scratch.frame_damage.is_empty() {
                                replay_scratch.frame_damage.reserve(retained.clients.len() + 1);
                            }
                            if !push_replay_client_damage(
                                &staged.output_from_scene,
                                client,
                                resolve.unit_damage(client.scene_texture_id),
                                &mut replay_scratch.frame_damage,
                            ) {
                                fallback = true;
                                break;
                            }
                        }
                        let mut unseen_textures = Vec::with_capacity(entry.unseen.len());
                        let mut unseen_ok = true;
                        staged.clients.push(sampled);
                        for hidden in entry.unseen {
                            if resolved_once(&staged, &hidden).is_err() {
                                unseen_ok = false;
                                break;
                            }
                            unseen_textures.push(hidden.texture_id);
                            staged.credits.push(hidden);
                        }
                        if !unseen_ok {
                            fallback = true;
                            break;
                        }
                        let sampled = staged.clients.last().expect("pushed sampled client");
                        replay_scratch.updates.push(ReplayClientUpdate::Single(
                            sampled.texture_id,
                            sampled.generation,
                            backing,
                            unseen_textures,
                        ));
                        replay_scratch.client_images.push((
                            image,
                            None,
                            look_image,
                            entry.content,
                            None,
                        ));
                    }
                    (
                        ResolvedReplayKind::Layered { layers },
                        RetainedClientKind::Layered {
                            layers: expected_layers,
                            ..
                        },
                    ) => {
                        let mut imported_layers = Vec::with_capacity(record::DRAW_LAYERS);
                        let mut layer_updates = Vec::with_capacity(layers.len());
                        let mut regions = LayerRegions::default();
                        let mut layer_ok = layers.len() == expected_layers.len();
                        if layer_ok {
                            for (layer, exp) in layers.into_iter().zip(expected_layers) {
                                if resolved_once(&staged, &layer.sampled).is_err() {
                                    layer_ok = false;
                                    break;
                                }
                                let Ok(image) = import_sampled(
                                    &mut state_ref.clients,
                                    &mut state_ref.uploads,
                                    &mut staged,
                                    &layer.sampled,
                                ) else {
                                    layer_ok = false;
                                    break;
                                };
                                if image.size != exp.size
                                    || (image.opaque || layer.declared_opaque) != exp.opaque
                                    || image.ycbcr.is_some() != exp.ycbcr
                                    || image.chroma.as_ref().map(|chroma| chroma.matrix)
                                        != exp.planes
                                {
                                    layer_ok = false;
                                    break;
                                }
                                if (regions.count as usize) < record::DRAW_LAYERS {
                                    regions.items[regions.count as usize] = LayerRegion {
                                        bounds: exp.target_bounds,
                                        content: layer.content,
                                    };
                                    regions.count += 1;
                                }
                                layer_updates.push((
                                    layer.sampled.texture_id,
                                    layer.sampled.generation,
                                    layer.backing,
                                ));
                                staged.clients.push(layer.sampled);
                                push_layer(&mut imported_layers, image);
                            }
                        }
                        let mut unseen_textures = Vec::with_capacity(entry.unseen.len());
                        if layer_ok {
                            for hidden in entry.unseen {
                                if resolved_once(&staged, &hidden).is_err() {
                                    layer_ok = false;
                                    break;
                                }
                                unseen_textures.push(hidden.texture_id);
                                staged.credits.push(hidden);
                            }
                        }
                        if !layer_ok || imported_layers.is_empty() {
                            fallback = true;
                            break;
                        }
                        if entry.changed && client.visible {
                            if replay_scratch.frame_damage.is_empty() {
                                replay_scratch.frame_damage.reserve(retained.clients.len() + 1);
                            }
                            if !push_replay_client_damage(
                                &staged.output_from_scene,
                                client,
                                resolve.unit_damage(client.scene_texture_id),
                                &mut replay_scratch.frame_damage,
                            ) {
                                fallback = true;
                                break;
                            }
                        }
                        let mut iter = imported_layers.into_iter();
                        let lowest = iter.next().expect("non-empty layers");
                        let further: [Arc<Image>; device::LAYERS] =
                            std::array::from_fn(|_| {
                                iter.next().unwrap_or_else(|| Arc::clone(&self.placeholder))
                            });
                        replay_scratch
                            .updates
                            .push(ReplayClientUpdate::Layered(layer_updates, unseen_textures));
                        replay_scratch.client_images.push((
                            lowest,
                            Some(Arc::new(further)),
                            look_image,
                            entry.content,
                            (regions.count > 0).then_some(regions),
                        ));
                    }
                    _ => {
                        fallback = true;
                        break;
                    }
                }
            }
            }

            if !fallback {
                for &binding in &retained.step_bindings {
                    match binding {
                        RetainedStepBinding::Batch {
                            step_idx,
                            client_idx,
                        } => {
                            let (image, layers, look_image, content, regions) =
                                &replay_scratch.client_images[client_idx];
                            if let Some(Step::Draws(batch)) = staged.steps.get_mut(step_idx) {
                                batch.image = Arc::clone(image);
                                batch.layers = layers.clone();
                                batch.look = Arc::clone(look_image);
                                batch.content = *content;
                                if let Some(regions) = *regions {
                                    staged.layer_regions.push((batch.first, regions));
                                }
                            }
                        }
                        RetainedStepBinding::Window {
                            step_idx,
                            client_idx,
                        } => {
                            let (image, layers, look_image, content, regions) =
                                &replay_scratch.client_images[client_idx];
                            if let Some(Step::Material(material)) = staged.steps.get_mut(step_idx)
                                && let Some(window) = material.window.as_mut()
                            {
                                window.image = Arc::clone(image);
                                window.layers = layers.clone();
                                window.look = Arc::clone(look_image);
                                window.content = *content;
                                if let Some(regions) = *regions {
                                    staged.layer_regions.push((window.draw, regions));
                                }
                            }
                        }
                    }
                }
                if let Some(mut direct) = live_direct {
                    direct.band_keys = match direct.underlay {
                        Some((split_step, _)) => [
                            direct.overlay.and_then(|overlay| {
                                plane_candidates::overlay_key_from_step(
                                    &staged,
                                    split_step,
                                    overlay,
                                    target_size,
                                )
                            }),
                            None,
                        ],
                        None => plane_candidates::compute_direct_band_keys(
                            &staged,
                            direct.cover,
                            direct.strip,
                            direct.cover_over_material,
                            direct.overlay_rects(),
                            direct.transparent,
                            target_size,
                        ),
                    };
                    direct.key =
                        plane_candidates::combine_band_keys(direct.overlay_rects(), direct.band_keys);
                    direct.kept = direct.overlay.is_some()
                        && direct.key.is_some()
                        && plane_candidates::overlay_matches(view_id, direct.key);
                    staged.direct = Some(direct);
                }
            }
        }
        replay_scratch.client_images.clear();
        resolved.clear();
        state.replay_resolved_scratch = resolved;

        if fallback {
            replay_scratch.clear_handles();
            state.replay_scratch = replay_scratch;
            staged.clear();
            state.staged_scratch = Some(staged);
            return Ok(ReplayOutcome::Fallback);
        }

        let mut frosts_resolved = false;
        let any_pending_feedback = staged
            .clients
            .iter()
            .chain(&staged.credits)
            .any(|client| client.source.feedback().is_some_and(|token| token.pending()));
        if !must_present
            && !any_pending_feedback
            && staged.direct.is_none()
            && replay_scratch.frame_damage.is_empty()
            && staged.uploads.is_empty()
        {
            let mut scratch = std::mem::take(&mut state.submit_scratch);
            let res = Self::resolve_frosts_with_scratch(
                &state,
                &self.gpu,
                &mut staged,
                target_size,
                0,
                &[],
                &mut scratch,
            );
            scratch.clear_handles();
            state.submit_scratch = scratch;
            if let Err(error) = res {
                if device::device_lost() {
                    state.broken = true;
                }
                state.unaccount(view_id);
                replay_scratch.clear_handles();
                state.replay_scratch = replay_scratch;
                staged.clear();
                state.staged_scratch = Some(staged);
                return Err(error);
            }
            frosts_resolved = true;
            let any_fresh_frost = staged
                .steps
                .iter()
                .any(|step| matches!(step, Step::Material(material) if material.fresh));
            if !any_fresh_frost {
                if let Some(retained) = state.retained.get_mut(&view_id) {
                    apply_replay_updates(&mut retained.clients, replay_scratch.updates.drain(..));
                }
                let clients = std::mem::take(&mut staged.clients);
                let credits = std::mem::take(&mut staged.credits);
                replay_scratch.clear_handles();
                state.replay_scratch = replay_scratch;
                staged.clear();
                state.staged_scratch = Some(staged);
                drop(state);
                self.reap_vulkan();
                return Ok(ReplayOutcome::Unchanged { clients, credits });
            }
        }

        let total_damage = existing_damage.len() + replay_scratch.frame_damage.len();
        let mut buffer_damage = if total_damage > 0 {
            Vec::with_capacity(total_damage + 1)
        } else {
            Vec::new()
        };
        buffer_damage.extend_from_slice(existing_damage);
        buffer_damage.extend_from_slice(&replay_scratch.frame_damage);

        if let Some(undrawn) = staged.direct.as_ref()
            && (undrawn.overlay.is_none() || undrawn.kept)
            && undrawn.underlay.is_none_or(|(_, key)| {
                state
                    .underlay_baked
                    .get(&view_id)
                    .is_some_and(|&(baked_key, baked_serial)| {
                        baked_key == key && baked_serial <= state.completed
                    })
            })
        {
            let kept = undrawn.kept;
            let is_underlay = undrawn.underlay.is_some();
            if let Some(retained) = state.retained.get_mut(&view_id) {
                apply_replay_updates(&mut retained.clients, replay_scratch.updates.drain(..));
            }
            if is_underlay {
                state
                    .underlay_overlay_epoch
                    .retain(|_, (view, _)| *view != view_id);
                state.partly_drawn_underlay(view_id);
            } else {
                state.partly_drawn(view_id);
            }
            if !kept {
                plane_candidates::overlay_lost(view_id);
            }
            state.tally.retained_replays = state.tally.retained_replays.saturating_add(1);
            let frame_damage = std::mem::take(&mut replay_scratch.frame_damage);
            let shows_cursor = staged.shows_cursor();
            let clients = std::mem::take(&mut staged.clients);
            let credits = std::mem::take(&mut staged.credits);
            let direct = staged.direct.take();
            replay_scratch.clear_handles();
            state.replay_scratch = replay_scratch;
            staged.clear();
            state.staged_scratch = Some(staged);
            drop(state);
            self.reap_vulkan();
            return Ok(ReplayOutcome::Submitted {
                submitted: Submitted {
                    completion: None,
                    added: None,
                },
                clients,
                credits,
                frame_damage,
                buffer_damage,
                shows_cursor,
                direct,
            });
        }

        let existing_gles_wait = match state.last_gles_fence.as_ref().and_then(share) {
            Some(fence) => Some(fence),
            None => {
                state.last_gles_fence = None;
                None
            }
        };
        let wait = make_acquire_wait(existing_gles_wait, &staged.clients);
        let result = Self::submit_locked(
            &mut state,
            &self.gpu,
            &self.slice_pool,
            &mut staged,
            framebuffer,
            FrameDamage {
                frame: &replay_scratch.frame_damage,
                buffer: &buffer_damage,
            },
            wait,
            frosts_resolved,
        );
        let outcome = match result {
            Ok(submitted) => {
                if let Some(retained) = state.retained.get_mut(&view_id) {
                    apply_replay_updates(&mut retained.clients, replay_scratch.updates.drain(..));
                }
                state.tally.retained_replays = state.tally.retained_replays.saturating_add(1);
                let mut frame_damage = std::mem::take(&mut replay_scratch.frame_damage);
                if let Some(added) = submitted.added {
                    frame_damage.push(added);
                    buffer_damage.push(added);
                }
                let shows_cursor = staged.shows_cursor();
                let clients = std::mem::take(&mut staged.clients);
                let credits = std::mem::take(&mut staged.credits);
                let direct = staged.direct.take();
                Ok(ReplayOutcome::Submitted {
                    submitted,
                    clients,
                    credits,
                    frame_damage,
                    buffer_damage,
                    shows_cursor,
                    direct,
                })
            }
            Err(error) => {
                if device::device_lost() {
                    state.broken = true;
                }
                state.unaccount(view_id);
                Err(error)
            }
        };
        replay_scratch.clear_handles();
        state.replay_scratch = replay_scratch;
        staged.clear();
        state.staged_scratch = Some(staged);
        drop(state);
        self.reap_vulkan();
        outcome
    }

    /// Like [`Self::submit`], but when `must_present` is false and the staged
    /// frame changes nothing on a view Stagecraft already shows (empty frame
    /// damage, no fresh frosts, no uploads, merges, or direct scanout), skips
    /// GPU work and returns [`SubmitOutcome::Unchanged`] without invoking
    /// `make_wait` or waiting on other outputs' in-flight submissions.
    pub fn submit_or_skip(
        &self,
        staged: &mut Staged,
        framebuffer: u32,
        damage: FrameDamage<'_>,
        must_present: bool,
        make_wait: impl FnOnce(&Staged) -> Result<Option<OwnedFd>, String>,
    ) -> Result<SubmitOutcome, String> {
        let mut frosts_resolved = false;
        let mut candidate_retained = None;
        let mut captured_retained = false;
        if !must_present
            && staged.direct.is_none()
            && staged.uploads.is_empty()
            && staged.merges.is_empty()
        {
            let mut state = lock(&self.state);
            let view_id = staged.view_id;
            // A due backdrop sample needs this frame: a still screen draws
            // no other.
            if !state.unaccounted.contains(&view_id)
                && state.shown.contains_key(&view_id)
                && damage.frame.is_empty()
                && let Some(target) = state.targets.get(&framebuffer)
                && !state.backdrop.due(
                    std::time::Instant::now(),
                    &staged.output_from_scene,
                    target.size,
                )
            {
                let size = target.size;
                candidate_retained = self.capture_retained(&mut state, staged, size);
                captured_retained = true;
                let mut scratch = std::mem::take(&mut state.submit_scratch);
                let resolved = Self::resolve_frosts_with_scratch(
                    &state,
                    &self.gpu,
                    staged,
                    size,
                    0,
                    &[],
                    &mut scratch,
                );
                scratch.clear_handles();
                state.submit_scratch = scratch;
                if let Err(error) = resolved {
                    if let Some(retained) = candidate_retained {
                        state.recycle_retained(retained);
                    }
                    if device::device_lost() {
                        state.broken = true;
                    }
                    state.unaccount(view_id);
                    return Err(error);
                }
                frosts_resolved = true;
                let any_fresh_frost = staged
                    .steps
                    .iter()
                    .any(|step| matches!(step, Step::Material(material) if material.fresh));
                if !any_fresh_frost {
                    state.set_retained(view_id, candidate_retained);
                    crate::client_visibility::composed(
                        view_id,
                        &staged.shown_textures,
                        &staged.hidden_textures,
                    );
                    drop(state);
                    self.reap_vulkan();
                    return Ok(SubmitOutcome::Unchanged);
                }
            }
        }
        let wait = match make_wait(staged) {
            Ok(wait) => wait,
            Err(error) => {
                let mut state = lock(&self.state);
                if let Some(retained) = candidate_retained {
                    state.recycle_retained(retained);
                }
                state.unaccount(staged.view_id);
                return Err(error);
            }
        };
        let (mut state, result) = match self.lock_free_frame() {
            Ok(mut state) => {
                if !captured_retained
                    && let Some(target_size) = state.targets.get(&framebuffer).map(|t| t.size)
                {
                    candidate_retained = self.capture_retained(&mut state, staged, target_size);
                }
                let result = Self::submit_locked(
                    &mut state,
                    &self.gpu,
                    &self.slice_pool,
                    staged,
                    framebuffer,
                    damage,
                    wait,
                    frosts_resolved,
                );
                (state, result)
            }
            Err(error) => (lock(&self.state), Err(error)),
        };
        if result.is_err() {
            if let Some(retained) = candidate_retained {
                state.recycle_retained(retained);
            }
            if device::device_lost() {
                state.broken = true;
            }
            state.unaccount(staged.view_id);
        } else {
            state.set_retained(staged.view_id, candidate_retained);
            // `producer_wait` gave a fresh fence while conversions were
            // unwaited: this submission followed them.
            self.conversions_waited();
        }
        drop(state);
        self.reap_vulkan();
        result.map(SubmitOutcome::Submitted)
    }

    /// The state, once a frame is free to record or one more may be made.
    /// With every frame in flight, waits for the oldest outside the lock,
    /// for at most `FRAME_WAIT`: the GPU has stopped completing work.
    fn lock_free_frame(&self) -> Result<std::sync::MutexGuard<'_, State>, String> {
        let deadline = std::time::Instant::now() + FRAME_WAIT;
        loop {
            let mut state = lock(&self.state);
            if state.frames.len() < MAX_FRAMES || state.find_idle_frame().is_some() {
                return Ok(state);
            }
            if device::device_lost() {
                return Err("Stagecraft: device lost".into());
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "Stagecraft: no frame completed within {} ms",
                    FRAME_WAIT.as_millis()
                ));
            }
            let oldest = state
                .frames
                .iter()
                .filter(|frame| frame.in_flight)
                .min_by_key(|frame| frame.serial)
                .map(|frame| (frame.pending_completion(), frame.fence_handle()));
            drop(state);
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let waited = match oldest {
                Some((Some(completion), _)) => device::wait_fd(
                    completion.as_fd(),
                    left.as_millis().min(i32::MAX as u128) as i32,
                ),
                Some((None, fence)) => match self.gpu.wait_fence(fence, left) {
                    Ok(signaled) => signaled,
                    Err(error) => return Err(error),
                },
                None => {
                    std::thread::sleep(left.min(std::time::Duration::from_millis(1)));
                    false
                }
            };
            if waited {
                std::thread::yield_now();
            }
        }
    }

    fn submit_locked(
        state: &mut State,
        gpu: &Gpu,
        pool: &SlicePool,
        staged: &mut Staged,
        framebuffer: u32,
        damage: FrameDamage<'_>,
        wait: Option<OwnedFd>,
        frosts_resolved: bool,
    ) -> Result<Submitted, String> {
        let mut scratch = std::mem::take(&mut state.submit_scratch);
        let result = Self::submit_locked_with_scratch(
            state,
            gpu,
            pool,
            staged,
            framebuffer,
            damage,
            wait,
            frosts_resolved,
            &mut scratch,
        );
        scratch.clear_handles();
        state.submit_scratch = scratch;
        state.sync_backdrop_fast();
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_locked_with_scratch(
        state: &mut State,
        gpu: &Gpu,
        pool: &SlicePool,
        staged: &mut Staged,
        framebuffer: u32,
        damage: FrameDamage<'_>,
        wait: Option<OwnedFd>,
        frosts_resolved: bool,
        scratch: &mut SubmitScratch,
    ) -> Result<Submitted, String> {
        // A transparent direct frame draws into the overlay buffer beside
        // the output buffer, either from the draw above its client cover
        // (`from > 0`) or from the step above its static hardware underlay
        // (`from_step > 0`).
        let underlay_info = staged.direct.as_ref().and_then(|direct| direct.underlay);
        let from_step = underlay_info.map_or(0, |(split_step, _)| split_step);
        let from = staged
            .direct
            .as_ref()
            .filter(|direct| direct.transparent && direct.underlay.is_none())
            .map_or(0, |direct| direct.cover + 1);
        let transparent = from > 0 || from_step > 0;
        let target = if transparent {
            state.overlays.get(&framebuffer)
        } else {
            state.targets.get(&framebuffer)
        }
        .cloned()
        .ok_or("staged frame for an output buffer Stagecraft did not import")?;
        let index = match state.find_idle_frame() {
            Some(index) => index,
            None if state.frames.len() < MAX_FRAMES => {
                state.frames.push(Frame::new(gpu)?);
                state.frames.len() - 1
            }
            // `lock_free_frame` returns with a frame free or room for one.
            None => return Err("Stagecraft: every frame in flight".into()),
        };
        let (output_from_scene, size) = (staged.output_from_scene, target.size);
        let to_target = |rects| target_damage(rects, output_from_scene, size);
        let view_id = staged.view_id;
        let (underlay_img, bake_underlay, underlay_epoch) =
            if let Some((split_step, underlay_key)) = underlay_info {
                let img = state
                    .underlays
                    .get(&view_id)
                    .filter(|img| img.size == size)
                    .cloned()
                    .ok_or("staged underlay frame for a view without an imported underlay buffer")?;
                let bake = state
                    .underlay_baked
                    .get(&view_id)
                    .is_none_or(|&(baked_key, _)| baked_key != underlay_key);
                let fence_pending = bake
                    || state
                        .underlay_baked
                        .get(&view_id)
                        .is_some_and(|&(_, baked_serial)| baked_serial > state.completed);
                if let Some(direct) = staged.direct.as_mut() {
                    direct.underlay_baked = fence_pending;
                    direct.kept = false;
                }
                let epoch = match state.underlay_active_epoch.get(&view_id).copied() {
                    Some((prev_split, prev_key, epoch))
                        if prev_split == split_step && prev_key == underlay_key =>
                    {
                        epoch
                    }
                    _ => {
                        let epoch = state.next_underlay_epoch();
                        state
                            .underlay_active_epoch
                            .insert(view_id, (split_step, underlay_key, epoch));
                        epoch
                    }
                };
                (Some(img), bake, Some(epoch))
            } else {
                (None, false, None)
            };
        let unaccounted = state.unaccounted.contains(&view_id);
        scratch.frame_damage.clear();
        scratch.frame_damage.extend(to_target(damage.frame));
        let cover_over_material = staged
            .direct
            .as_ref()
            .is_some_and(|direct| {
                direct.transparent && direct.underlay.is_none() && direct.cover_over_material
            });
        let frost_from = if cover_over_material { 0 } else { from };
        if !frosts_resolved {
            let frame_damage = std::mem::take(&mut scratch.frame_damage);
            let res = Self::resolve_frosts_with_scratch(
                state,
                gpu,
                staged,
                size,
                frost_from,
                &frame_damage,
                scratch,
            );
            scratch.frame_damage = frame_damage;
            res?;
        }
        plan_direct_source_frosts_with(
            staged,
            size,
            underlay_img.as_ref().map(|img| (from_step, img)),
            true,
            from == 0,
        );
        if from == 0 {
            fold_glass_flat_overlays_from_with_scratch(staged, size, from_step, scratch);
            plan_chained_frosts_from(staged, size, from_step);
            resolve_cached_chained_frosts(state, gpu, staged, size, from_step)?;
            cull_after_frosts_from_with_scratch(staged, size, from_step, scratch);
        }
        // What the frame redraws: the buffer's damage, and every frost made
        // again with all it reads, so its copy sees this frame below it
        // (outside the damage the target holds the previous frame, the
        // material's own glass included).
        //
        // A frost made again may change what its material draws beyond what
        // the engine reports (the composer's blur reaches past the engine's
        // readback bounds, and GLES drew the last frame differently): that
        // is reported as damage too, so the scanout copy and the other
        // buffers take it. The rest of its region is redrawn as it was. A
        // frame after one the composer did not draw redraws and reports the
        // whole target.
        let whole = [0, 0, size.0 as i32, size.1 as i32];
        // A direct frame draws its overlay region alone: the rest of the
        // buffer is never shown, and the next composed frame redraws it.
        let region = staged.direct.as_ref().map(|direct| direct.overlay);
        let unaccounted = unaccounted && region.is_none();
        let mut added = if unaccounted { whole } else { [0; 4] };
        let mut inputs = [0; 4];
        // What the materials above a transparent frame's cover read.
        let mut reads = [0; 4];
        scratch.fresh_leaders.clear();
        scratch.fresh_leaders.extend(
            staged
                .steps
                .iter()
                .enumerate()
                .filter_map(|(idx, step)| match step {
                    Step::Material(m) if (bake_underlay || idx >= from_step) && m.fresh => {
                        Some(m.record)
                    }
                    _ => None,
                }),
        );
        let mut above = (from == 0 && from_step == 0) || cover_over_material;
        for (step_idx, step) in staged.steps.iter().enumerate() {
            if from_step > 0 && step_idx >= from_step {
                above = true;
            }
            if from_step > 0 && !bake_underlay && step_idx < from_step {
                continue;
            }
            match step {
                Step::Draws(batch) => above |= from_step == 0 && batch.first + batch.count >= from,
                Step::Material(material)
                    if material.fresh
                        || material
                            .shared_with_leader
                            .is_some_and(|leader| scratch.fresh_leaders.contains(&leader)) =>
                {
                    if step_idx >= from_step {
                        added =
                            record::pixels_union(added, staged.outputs[material.record as usize]);
                    }
                    if material.fresh
                        && material.chain_from.is_none()
                        && material.direct_source.is_none()
                    {
                        if step_idx >= from_step {
                            inputs = record::pixels_union(inputs, material.plan.region);
                        }
                        if above {
                            reads = record::pixels_union(reads, material.plan.region);
                        }
                    }
                }
                Step::Material(_) | Step::Shapes { .. } | Step::TexQuads { .. } => {}
            }
        }
        // Their frosts read the client below, which the overlay does not
        // hold: the frame first draws everything where they read into the
        // output buffer, unseen beside it, and makes them from that.
        let backdrop = match transparent && !record::pixels_empty(reads) {
            true => Some((
                state
                    .targets
                    .get(&framebuffer)
                    .cloned()
                    .ok_or("staged frame for an output buffer Stagecraft did not import")?,
                reads,
            )),
            false => None,
        };
        // What changed in earlier frames, which this buffer has not shown
        // yet, is copied from the buffer shown last, which holds it: the
        // frame draws only its own damage. A wallpaper that changes the whole
        // screen would otherwise make the next frame draw everything again.
        let own =
            to_target(damage.frame).fold(record::pixels_union(added, inputs), record::pixels_union);
        let own_px = u64::from((own[2] - own[0]).max(0) as u32)
            * u64::from((own[3] - own[1]).max(0) as u32);
        let whole_px = u64::from(whole[2].max(0) as u32) * u64::from(whole[3].max(0) as u32);
        // When the frame's own damage already covers >= 70% of the target,
        // repairing the thin untouched strips via unaligned AFBC vkCmdCopyImage
        // plus extra barriers and GENERAL acquire costs more than redrawing the
        // whole target in a single UNDEFINED/CLEAR pass.
        let prefer_whole = region.is_none()
            && !state.redraw_catch_up
            && whole_px > 0
            && own_px < whole_px
            && own_px * 10 >= whole_px * 7;
        let own = if prefer_whole { whole } else { own };
        let previous = state.shown.get(&view_id).filter(|_| {
            region.is_none() && !state.redraw_catch_up && !prefer_whole && !record::pixels_empty(own)
        });
        scratch.repair_rects.clear();
        if previous.is_some() {
            let own_f = own.map(|v| v as f32);
            for rect in to_target(damage.buffer) {
                scratch.pieces.clear();
                record::rect_subtract(rect.map(|v| v as f32), own_f, &mut scratch.pieces);
                scratch
                    .repair_rects
                    .extend(scratch.pieces.iter().map(|piece| piece.map(|v| v as i32)));
            }
        }
        // An overlay buffer holding what lies above already but the glass
        // draws the glass's area alone.
        let held = staged
            .direct
            .as_ref()
            .and_then(|direct| direct.held)
            .filter(|_| transparent);
        let partial = held
            .filter(|&(key, _)| state.overlay_held.get(&framebuffer) == Some(&key))
            .map(|(_, glass)| glass);
        if transparent {
            state.overlay_held.remove(&framebuffer);
        }
        let multi_band = staged
            .direct
            .as_ref()
            .filter(|direct| direct.transparent && direct.overlay_extra.is_some());
        let (area, extra_area, next_band_held) = if let Some(epoch) = underlay_epoch {
            // An underlay frame's transparent overlay plane spans the full
            // output; once each swapchain buffer is initialized cleanly for
            // this epoch, later frames redraw only `damage.buffer | added | inputs`.
            let overlay_area = if state.underlay_overlay_epoch.get(&framebuffer)
                == Some(&(view_id, epoch))
            {
                to_target(damage.buffer)
                    .fold(record::pixels_union(added, inputs), record::pixels_union)
            } else {
                whole
            };
            (overlay_area, None, None)
        } else if let Some(direct) = multi_band {
            let prev = state
                .overlay_band_held
                .get(&framebuffer)
                .copied()
                .unwrap_or([(None, None); plane_candidates::MAX_OVERLAY_BANDS]);
            let bands = direct.overlay_rects();
            let mut dirty = [[0i32; 4]; plane_candidates::MAX_OVERLAY_BANDS];
            let mut dirty_count = 0usize;
            let mut next_held = [(None, None); plane_candidates::MAX_OVERLAY_BANDS];
            for slot in 0..plane_candidates::MAX_OVERLAY_BANDS {
                let Some(rect) = bands[slot] else {
                    continue;
                };
                let live_glass_here =
                    held.is_some_and(|(_, glass_rect)| record::pixels_overlap(rect, glass_rect));
                let bkey = direct.band_keys[slot].filter(|_| !live_glass_here);
                next_held[slot] = (Some(rect), bkey);
                if bkey.is_some() && prev[slot] == (Some(rect), bkey) {
                    continue;
                }
                dirty[dirty_count] = rect;
                dirty_count += 1;
            }
            match dirty_count {
                0 => ([0; 4], None, Some(next_held)),
                1 => (dirty[0], None, Some(next_held)),
                _ => (dirty[0], Some(dirty[1]), Some(next_held)),
            }
        } else {
            let single = match (region, previous) {
                (Some(region), _) => partial.or(region).unwrap_or([0; 4]),
                (None, Some(_)) => own,
                (None, None) => to_target(damage.buffer).fold(own, record::pixels_union),
            };
            (single, None, None)
        };
        let repair = previous.map(|source| device::Repair {
            source,
            rects: &scratch.repair_rects,
        });
        staged.ensure_flat_covers(size);
        let serial = state.serial + 1;
        let sample_jobs = if state.backdrop.is_empty() {
            Vec::new()
        } else {
            let staged = &*staged;
            let layers = || {
                let mut layers = Vec::new();
                for (step_index, step) in staged.steps.iter().enumerate() {
                    match step {
                        Step::Draws(batch) => {
                            let range = batch.first as usize..(batch.first + batch.count) as usize;
                            for draw in &staged.draws[range] {
                                if draw.hidden() {
                                    continue;
                                }
                                let bounds = draw.bounds(size);
                                layers.push(if batch.image.impeller_written {
                                    backdrop_sample::Layer::Shell {
                                        bounds,
                                        step: step_index,
                                        shape: None,
                                    }
                                } else {
                                    backdrop_sample::Layer::Other { bounds }
                                });
                            }
                        }
                        Step::Shapes { first, count } => {
                            for shape in *first..*first + *count {
                                let quad = staged.shapes[shape as usize].quad;
                                if quad == [0.0; 4] {
                                    continue;
                                }
                                layers.push(backdrop_sample::Layer::Shell {
                                    bounds: backdrop_sample::direct_bounds(
                                        staged.direct_ndc,
                                        size,
                                        quad,
                                    ),
                                    step: step_index,
                                    shape: Some(shape),
                                });
                            }
                        }
                        Step::TexQuads { first, count, .. } => {
                            for quad in *first..*first + *count {
                                let quad = staged.tex_quads[quad as usize].quad;
                                if quad == [0.0; 4] {
                                    continue;
                                }
                                layers.push(backdrop_sample::Layer::Shell {
                                    bounds: backdrop_sample::direct_bounds(
                                        staged.direct_ndc,
                                        size,
                                        quad,
                                    ),
                                    step: step_index,
                                    shape: None,
                                });
                            }
                        }
                        Step::Material(material) => {
                            if let Some(&bounds) = staged.outputs.get(material.record as usize) {
                                layers.push(backdrop_sample::Layer::Other { bounds });
                            }
                        }
                    }
                }
                layers
            };
            state.backdrop.jobs(
                std::time::Instant::now(),
                &staged.output_from_scene,
                size,
                target.copyable,
                layers,
            )
        };
        // A redraw sample needs the frame to draw: a frame without damage
        // draws the sampled areas, which come out as they were.
        let area = if record::pixels_empty(area) {
            sample_jobs
                .iter()
                .fold(area, |area, job| record::pixels_union(area, job.area))
        } else {
            area
        };
        let cover_strip = staged
            .direct
            .as_ref()
            .filter(|direct| direct.transparent && direct.underlay.is_none())
            .and_then(|direct| {
                direct
                    .strip
                    .map(|rect| (direct.cover, rect, direct.cover_over_material))
            });
        let underlay_pass = underlay_img.as_ref().map(|image| device::UnderlayPass {
            image,
            split_step: from_step,
            bake: bake_underlay,
        });
        let completion = state.frames[index].submit_with_shapes_and_bands(
            serial,
            &target,
            &staged.draws,
            &staged.glasses,
            &staged.flat_overlays,
            Some(&staged.flat_covers),
            &staged.clips,
            &staged.edges,
            &staged.shapes,
            &staged.grad_stops,
            &staged.tex_quads,
            &staged.grades,
            staged.direct_ndc,
            &staged.merges,
            &staged.steps,
            &staged.uploads,
            &staged.look_uploads,
            area,
            extra_area,
            from,
            cover_strip,
            underlay_pass,
            backdrop.as_ref().map(|(image, reads)| (image, *reads)),
            repair,
            &sample_jobs,
            wait,
        )?;
        if !sample_jobs.is_empty() {
            let state = &mut *state;
            state.backdrop.recorded(state.frames[index].sampling_ids());
        }
        state.serial = serial;
        let view_serial = {
            let entry = state.view_serials.entry(view_id).or_default();
            *entry = entry.wrapping_add(1);
            *entry
        };
        // Commit any 3D look images uploaded in this submission only after
        // submission succeeded so a declined/skipped frame never caches an
        // uninitialized image.
        for (weak_lut, image) in staged.pending_looks.drain(..) {
            state.looks.push((weak_lut, image));
        }
        if !transparent {
            state.shown.insert(view_id, Arc::clone(&target));
            state.overlay_band_held.remove(&framebuffer);
            state.underlay_active_epoch.remove(&view_id);
            state
                .underlay_overlay_epoch
                .retain(|_, (view, _)| *view != view_id);
        } else {
            if let Some((key, _)) = held {
                state.overlay_held.insert(framebuffer, key);
            }
            if let Some(next_held) = next_band_held {
                state.overlay_band_held.insert(framebuffer, next_held);
            } else {
                state.overlay_band_held.remove(&framebuffer);
            }
            if let Some((_, underlay_key)) = underlay_info {
                if bake_underlay {
                    state.underlay_baked.insert(view_id, (underlay_key, serial));
                }
                if let Some(epoch) = underlay_epoch {
                    state
                        .underlay_overlay_epoch
                        .insert(framebuffer, (view_id, epoch));
                }
            } else {
                state.underlay_active_epoch.remove(&view_id);
                state.underlay_overlay_epoch.remove(&framebuffer);
            }
        }
        state.tally.repaired += u64::from(!scratch.repair_rects.is_empty());
        let coverage = |rect: [i32; 4]| {
            if record::pixels_empty(rect) {
                0.0
            } else {
                f64::from(rect[2] - rect[0]) * f64::from(rect[3] - rect[1])
                    / (f64::from(size.0) * f64::from(size.1)).max(1.0)
            }
        };
        let engine_damage = to_target(damage.frame).map(coverage).sum::<f64>().min(1.0);
        state.tally.vulkan(
            gpu,
            pool,
            staged,
            area,
            target.size,
            engine_damage,
            coverage(added),
        );
        crate::client_visibility::composed(
            staged.view_id,
            &staged.shown_textures,
            &staged.hidden_textures,
        );
        state.gles_read = false;
        state.last_gles_fence = None;
        for key in &staged.slices {
            if let Some(slice) = state.slices.get_mut(&key.allocation) {
                slice.last_serial = serial;
            }
        }
        // The merged images now hold these layers.
        for window in staged
            .merged_windows
            .drain(..)
            .filter(|window| window.drawn)
        {
            if let Some(keys) = window.keys {
                state
                    .merged
                    .insert(window.texture_id, (window.image, Some(keys)));
            }
        }
        for client in &staged.clients {
            match &client.source {
                crate::ExternalTextureSource::Dmabuf { dmabuf, .. } => {
                    if let Some(import) = state.clients.get_mut(&dmabuf.weak()) {
                        import.view_id = view_id;
                        import.last_view_serial = view_serial;
                    }
                }
                crate::ExternalTextureSource::Shm(_) => {
                    if let Some(import) = state.uploads.get_mut(&client.texture_id) {
                        import.last_serial = serial;
                        if let Some(upload) = staged
                            .uploads
                            .iter()
                            .find(|upload| Arc::ptr_eq(&upload.image, &import.image))
                        {
                            import.pixels = Some(upload.frame.pixels_id());
                        }
                    }
                }
            }
        }
        scratch.active_frosts.clear();
        for (step_idx, step) in staged.steps.iter().enumerate() {
            let Step::Material(material) = step else {
                continue;
            };
            if material.shared_with_leader.is_none()
                && let Some(frost) = &material.frost
            {
                let (meta, key) = match staged
                    .frost_meta
                    .get_mut(material.record as usize)
                    .and_then(Option::take)
                {
                    Some(meta) => {
                        let key = meta.cache_key;
                        (meta, key)
                    }
                    None => (FrostMeta::default(), FrostKey::Record(material.record)),
                };
                // A fresh material below an already-baked hardware underlay
                // split was skipped by the GPU submission: never insert its
                // uncomputed pixels into the frost cache.
                if step_idx < from_step && !bake_underlay && material.fresh {
                    state.frosts.remove(&(staged.view_id, key));
                    continue;
                }
                let entry = CachedFrost {
                    frost: Arc::clone(frost),
                    plan: material.plan,
                    backdrop_token: staged.backdrop_tokens[material.record as usize],
                    engine_token: staged.engine_tokens[material.record as usize],
                    below: material.below,
                    below_snapshot: meta.below_snapshot,
                    tracked_hash: meta.tracked_hash,
                    dim: meta.dim,
                    glass_hash: meta.glass_hash,
                    chained_key: meta.chained_key,
                    made: material.made,
                    stale: false,
                    idle_frames: 0,
                };
                scratch.active_frosts.push(key);
                state.frosts.insert((staged.view_id, key), entry);
            }
        }
        state.prune_dormant_frosts(
            staged.view_id,
            &scratch.active_frosts,
            &staged.backdrop_groups,
            &scratch.frame_damage,
            &mut scratch.dormant_ages,
        );
        if underlay_info.is_some() {
            state.partly_drawn_underlay(view_id);
            plane_candidates::overlay_drawn(view_id, staged.direct.as_ref().and_then(|d| d.key));
        } else if region.is_some() {
            state.partly_drawn(view_id);
            plane_candidates::overlay_drawn(view_id, staged.direct.as_ref().and_then(|d| d.key));
        } else if staged.scene_revision & ENGINE_COMPOSED != 0 {
            // The engine drew this frame: the next one the composer draws
            // redraws and reports the whole target, so no pixels of two
            // renderers mix.
            state.unaccount(view_id);
        } else {
            state.unaccounted.retain(|&view| view != view_id);
            plane_candidates::overlay_lost(view_id);
        }
        let added = ((region.is_none() || underlay_info.is_some()) && !record::pixels_empty(added))
            .then(|| scene_rect(&output_from_scene, added))
            .flatten();
        Ok(Submitted { completion, added })
    }

    /// Gives every material its frost: the cached one when what it reads is
    /// unchanged, else images to make it in (the cached ones when their
    /// sizes fit).
    ///
    /// A frost copies the target where its material reads, as the steps
    /// below the material drew it. A tracked backdrop token says whether
    /// that changed. Else the frost keeps a fingerprint of those steps:
    /// each draw's record, clips and image content (a slice's version, a
    /// client's buffer revision), and each lower material's glass and the
    /// submission its frost was made for. A client whose changes `damage`
    /// (this frame's, in target pixels) reports leaves its buffer out of
    /// the fingerprint: its new buffer changes the frost only where that
    /// damage reaches into the region, so a window repainting far from a
    /// material leaves its frost. Changes above a material, which the
    /// engine's damage also reports, leave its frost as it is.
    #[cfg(test)]
    fn resolve_frosts(
        state: &State,
        gpu: &Gpu,
        staged: &mut Staged,
        size: (u32, u32),
        from: u32,
        damage: &[[i32; 4]],
    ) -> Result<(), String> {
        Self::resolve_frosts_with_scratch(
            state,
            gpu,
            staged,
            size,
            from,
            damage,
            &mut SubmitScratch::default(),
        )
    }

    fn resolve_frosts_with_scratch(
        state: &State,
        gpu: &Gpu,
        staged: &mut Staged,
        size: (u32, u32),
        from: u32,
        damage: &[[i32; 4]],
        scratch: &mut SubmitScratch,
    ) -> Result<(), String> {
        let Some(last_material) = staged
            .steps
            .iter()
            .rposition(|step| matches!(step, Step::Material(_)))
        else {
            return Ok(());
        };
        staged.ensure_flat_covers(size);
        // The submission this frame becomes.
        let serial = state.serial + 1;
        let Staged {
            view_id,
            output_from_scene,
            draws,
            glasses,
            clips,
            edges,
            shapes,
            grad_stops,
            tex_quads,
            steps,
            backdrop_tokens,
            backdrop_groups,
            frost_meta,
            flat_covers,
            outputs,
            expand_blocked,
            remade_why,
            frosts_allocated,
            ..
        } = staged;
        let SubmitScratch {
            group_candidates,
            group_primary,
            shared_groups,
            group_members,
            group_keys,
            shared_resolved,
            resolved_reusable,
            drawn,
            below_scratch,
            snap_scratch,
            ..
        } = scratch;
        plan_backdrop_groups(
            steps,
            glasses,
            backdrop_groups,
            size,
            from,
            group_candidates,
            group_primary,
            shared_groups,
            group_members,
            group_keys,
        );
        shared_resolved.clear();
        resolved_reusable.clear();
        frost_meta.clear();
        frost_meta.resize_with(glasses.len(), || None);
        let axis_aligned = is_axis_aligned(output_from_scene);
        let scene_from_target = output_from_scene.inverse().map(|inv| record::rows(&inv));
        // When every non-frozen, non-window material carries a valid engine
        // backdrop token, reuse is decided by token + stacked lower-material
        // remakes alone: skip O(D) hashing of draws, shapes, and glyphs below
        // materials. Window materials keep `drawn` populated so moving/resizing
        // desktop windows can use whole-output superset expansion, subregion-
        // exact reuse, and same-frame cross-window frost sharing over a static
        // wallpaper.
        let all_tokenized = steps[..=last_material].iter().all(|step| match step {
            Step::Material(m) if m.frozen.is_none() => {
                m.window.is_none() && backdrop_tokens[m.record as usize].is_some()
            }
            _ => true,
        });
        drawn.clear();
        below_scratch.clear();
        let mut clip_cache = record::ClipHashCache::default();
        let mut above = from == 0;
        for step_idx in 0..=last_material {
            let (prev_steps, rest) = steps.split_at_mut(step_idx);
            let step = &mut rest[0];
            let material = match step {
                Step::Material(material) => material,
                other => {
                    if all_tokenized {
                        if let Step::Draws(batch) = other {
                            above |= batch.first + batch.count >= from;
                        }
                    } else {
                        record_drawn_step(
                            step_idx,
                            other,
                            output_from_scene,
                            axis_aligned,
                            scene_from_target,
                            draws,
                            clips,
                            edges,
                            shapes,
                            grad_stops,
                            tex_quads,
                            size,
                            from,
                            &mut above,
                            &mut clip_cache,
                            drawn,
                        );
                    }
                    continue;
                }
            };
            let record = material.record as usize;
            if let Some((_, content)) = &material.frozen {
                if !all_tokenized {
                    // No frost to make: what it draws is its record and frost.
                    let mut fingerprint = record::FastHasher::new();
                    fingerprint.write_u64(*content);
                    glasses[record].hash_into(clips, edges, &mut fingerprint);
                    drawn.push(DrawnEntry::plain(outputs[record], fingerprint.finish()));
                }
                continue;
            }
            if let Some(&leader) = group_members.get(&material.record)
                && let Some(shared) = shared_resolved.get(&leader)
            {
                glasses[record].place_frost(&shared.plan, shared.frost.last_storage());
                glasses[record].set_frost_affine(shared.frost_scale, shared.frost_bias);
                material.plan = shared.plan;
                material.frost = Some(Arc::clone(&shared.frost));
                material.fresh = false;
                material.direct_source = None;
                material.shared_with_leader = Some(shared.leader);
                material.below = 0;
                material.made = shared.made;
                remade_why[4] += 1;
                if all_tokenized {
                    if shared.fresh {
                        drawn.push(DrawnEntry {
                            snap: DrawnSnap {
                                bounds: outputs[record],
                                fingerprint: 0,
                                interior: None,
                                dim: None,
                                tracked_content: 0,
                                tracked: false,
                                exterior_corner: 0,
                            },
                            tracked: false,
                            remade: true,
                            direct_source_step: None,
                        });
                    }
                } else {
                    let mut fingerprint = record::FastHasher::new();
                    fingerprint.write_u64(material.made);
                    glasses[record].hash_into(clips, edges, &mut fingerprint);
                    drawn.push(DrawnEntry {
                        snap: DrawnSnap {
                            bounds: outputs[record],
                            fingerprint: fingerprint.finish(),
                            interior: None,
                            dim: None,
                            tracked_content: 0,
                            tracked: false,
                            exterior_corner: 0,
                        },
                        tracked: false,
                        remade: shared.fresh,
                        direct_source_step: None,
                    });
                }
                continue;
            }
            let is_group_leader = shared_groups.get(&material.record).copied();
            if glasses[record].is_anchor() && is_group_leader.is_none() {
                // Anchor with no visible real siblings in this BackdropGroup:
                // skip frost work completely.
                material.frost = None;
                material.fresh = false;
                material.direct_source = None;
                continue;
            }
            if let Some(shared_plan) = is_group_leader {
                material.plan = shared_plan;
            }
            let cache_key = group_keys
                .get(&material.record)
                .copied()
                .unwrap_or(FrostKey::Record(material.record));
            let token = backdrop_tokens[record];
            let use_drawn = token.is_none() || (material.window.is_some() && !all_tokenized);
            let peel_dim = from == 0 && use_drawn;
            let corner_boxes = material
                .window
                .as_ref()
                .and_then(|w| draws[w.draw as usize].rounded_corner_boxes(size));
            let covers_plan = |sup: &FrostPlan, sub: &FrostPlan| {
                if material.window.is_some() {
                    sup.covers_unaligned(sub)
                } else {
                    sup.covers(sub)
                }
            };
            let below_for = |region: [i32; 4], scratch: &mut Vec<usize>| {
                if all_tokenized {
                    let below_changed = drawn
                        .iter()
                        .any(|entry| entry.remade && record::pixels_overlap(entry.snap.bounds, region));
                    return (0u64, 0u64, false, below_changed, DimTransform::IDENTITY);
                }
                let (mut damaged, mut below_changed) = (false, false);
                let mut tracked_h = record::FastHasher::new();
                let (below, dim) = hash_below_region_for(
                    &drawn,
                    |e| &e.snap,
                    region,
                    peel_dim,
                    corner_boxes,
                    scratch,
                    |entry, used_interior| {
                        if !used_interior && entry.tracked {
                            tracked_h.write_u64(entry.snap.tracked_content);
                            if !damaged {
                                damaged = damage_reaches(damage, entry.snap.bounds, region);
                            }
                        }
                        below_changed |= entry.remade;
                    },
                );
                (below, tracked_h.finish(), damaged, below_changed, dim)
            };
            let cached = state.frosts.get(&(*view_id, cache_key)).or_else(|| {
                matches!(cache_key, FrostKey::Group(_))
                    .then(|| state.frosts.get(&(*view_id, FrostKey::Record(material.record))))
                    .flatten()
            });
            let is_unchanged = |cached: &CachedFrost, below: u64, tracked_hash: u64, damaged: bool| {
                !cached.stale
                    && if use_drawn && (token.is_none() || !cached.below_snapshot.is_empty()) {
                        let tracked_changed = cached.tracked_hash != tracked_hash;
                        cached.below == below && (!tracked_changed || !damaged)
                    } else {
                        match token {
                            Some(_) => cached.backdrop_token == token,
                            None => {
                                let tracked_changed = cached.tracked_hash != tracked_hash;
                                cached.below == below && (!tracked_changed || !damaged)
                            }
                        }
                    }
            };
            // A cached frost covering a cell-aligned superset of the needed
            // region (with the same blur kernel and unchanged backdrop under
            // either the whole cached region or strictly under the current
            // material's needed region) serves moving/shrinking sheets,
            // sliding untracked window cards (e.g. Recents), and moving or
            // resizing desktop windows without re-blurring.
            // Invariant: whenever `saved_below` is `Some((r, ..))`, `below_scratch`
            // holds the exact `drawn` indices from `collect_below` for `r`.
            let superset_ok = material.window.is_none() || use_drawn;
            let mut saved_below: Option<([i32; 4], u64, u64, bool, bool, DimTransform)> = None;
            let superset_hit = cached.and_then(|cached| {
                let compatible = cached.plan == material.plan
                    || (superset_ok && covers_plan(&cached.plan, &material.plan));
                if !compatible {
                    return None;
                }
                let (c_below, c_tracked, c_damaged, c_below_changed, c_dim) =
                    below_for(cached.plan.region, below_scratch);
                saved_below = Some((
                    cached.plan.region,
                    c_below,
                    c_tracked,
                    c_damaged,
                    c_below_changed,
                    c_dim,
                ));
                if !c_below_changed && is_unchanged(cached, c_below, c_tracked, c_damaged) {
                    let (f_scale, f_bias) = c_dim.adjust_from(cached.dim);
                    let stored_snap = if c_tracked != cached.tracked_hash && superset_ok && use_drawn
                    {
                        below_scratch.iter().map(|&idx| drawn[idx].snap).collect()
                    } else {
                        Arc::clone(&cached.below_snapshot)
                    };
                    return Some((cached, cached.below, c_tracked, stored_snap, f_scale, f_bias));
                }
                // Subregion-exact superset reuse: if unrelated animations or
                // damage occurred strictly outside `material.plan.region`
                // (which already includes full blur kernel margin + refraction
                // reach), every texel this material reads is still
                // bit-identical to `cached.frost`.
                if superset_ok
                    && use_drawn
                    && !cached.stale
                    && !cached.below_snapshot.is_empty()
                {
                    let (sub_below, sub_tracked, sub_damaged, sub_changed, sub_dim) =
                        if material.plan.region == cached.plan.region {
                            (c_below, c_tracked, c_damaged, c_below_changed, c_dim)
                        } else {
                            let res = below_for(material.plan.region, below_scratch);
                            saved_below = Some((
                                material.plan.region,
                                res.0,
                                res.1,
                                res.2,
                                res.3,
                                res.4,
                            ));
                            res
                        };
                    let mut snap_tracked_h = record::FastHasher::new();
                    let (snap_hash, snap_dim) = hash_below_region_for(
                        &cached.below_snapshot,
                        |s| s,
                        material.plan.region,
                        peel_dim,
                        corner_boxes,
                        snap_scratch,
                        |snap, used_interior| {
                            if !used_interior && snap.tracked {
                                snap_tracked_h.write_u64(snap.tracked_content);
                            }
                        },
                    );
                    let snap_tracked = snap_tracked_h.finish();
                    let sub_tracked_changed = sub_tracked != snap_tracked;
                    if !sub_changed
                        && (!sub_tracked_changed || !sub_damaged)
                        && sub_below == snap_hash
                    {
                        let baked = cached.dim.over(snap_dim);
                        if baked.scale >= 0.5 {
                            let c_actually_damaged =
                                c_damaged && c_tracked != cached.tracked_hash;
                            let (stored_below, stored_tracked, stored_snap) = if c_actually_damaged
                            {
                                (
                                    c_below ^ 1,
                                    cached.tracked_hash,
                                    poison_damaged_snapshot(
                                        &cached.below_snapshot,
                                        damage,
                                        cached.plan.region,
                                    ),
                                )
                            } else {
                                (
                                    cached.below,
                                    cached.tracked_hash,
                                    Arc::clone(&cached.below_snapshot),
                                )
                            };
                            let (f_scale, f_bias) = sub_dim.adjust_from(baked);
                            return Some((
                                cached,
                                stored_below,
                                stored_tracked,
                                stored_snap,
                                f_scale,
                                f_bias,
                            ));
                        }
                    }
                }
                None
            });
            // Same-frame cross-material frost reuse: if an earlier resolved
            // frost in this frame covers `material.plan` with an identical
            // backdrop over `material.plan.region` (for example non-overlapping
            // translucent tiled windows or window cards over the same wallpaper
            // and scrim), share that frost directly instead of blurring the
            // same backdrop again.
            let reusable_hit = if superset_hit.is_none()
                && is_group_leader.is_none()
                && superset_ok
                && use_drawn
                && resolved_reusable
                    .iter()
                    .any(|prev| prev.above == above && covers_plan(&prev.plan, &material.plan))
            {
                let (sub_below, sub_tracked, sub_damaged, sub_changed, sub_dim) =
                    if let Some((r, b, th, d, bc, dim)) = saved_below
                        && r == material.plan.region
                    {
                        (b, th, d, bc, dim)
                    } else {
                        let res = below_for(material.plan.region, below_scratch);
                        saved_below = Some((
                            material.plan.region,
                            res.0,
                            res.1,
                            res.2,
                            res.3,
                            res.4,
                        ));
                        res
                    };
                if !sub_changed {
                    resolved_reusable.iter().find_map(|prev| {
                        if prev.above != above || !covers_plan(&prev.plan, &material.plan) {
                            return None;
                        }
                        let mut snap_tracked_h = record::FastHasher::new();
                        let (snap_hash, snap_dim) = hash_below_region_for(
                            &prev.below_snapshot,
                            |s| s,
                            material.plan.region,
                            peel_dim,
                            corner_boxes,
                            snap_scratch,
                            |snap, used_interior| {
                                if !used_interior && snap.tracked {
                                    snap_tracked_h.write_u64(snap.tracked_content);
                                }
                            },
                        );
                        let snap_tracked = snap_tracked_h.finish();
                        if sub_below != snap_hash || (sub_tracked != snap_tracked && sub_damaged) {
                            return None;
                        }
                        let baked = prev.dim.over(snap_dim);
                        if baked.scale < 0.5 {
                            return None;
                        }
                        let (f_scale, f_bias) = sub_dim.adjust_from(baked);
                        Some((prev, f_scale, f_bias))
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let (drawn_made, entry_remade, isolated_dirty) =
                if let Some((prev, f_scale, f_bias)) = reusable_hit {
                    remade_why[4] += 1;
                    glasses[record].place_frost(&prev.plan, prev.frost.last_storage());
                    glasses[record].set_frost_affine(f_scale, f_bias);
                    material.plan = prev.plan;
                    material.frost = Some(Arc::clone(&prev.frost));
                    material.fresh = false;
                    material.direct_source = None;
                    material.shared_with_leader = Some(prev.leader);
                    material.below = 0;
                    material.made = prev.made;
                    (prev.made, prev.fresh, None)
                } else {
                    let (
                        frost,
                        kept,
                        below,
                        tracked_hash,
                        snapshot,
                        stored_dim,
                        frost_scale,
                        frost_bias,
                        dirty_why,
                    ) = if let Some((cached, c_below, c_tracked, c_snapshot, f_scale, f_bias)) =
                        superset_hit
                    {
                        remade_why[4] += 1;
                        material.plan = cached.plan;
                        material.direct_source = None;
                        (
                            Arc::clone(&cached.frost),
                            Some(cached.made),
                            c_below,
                            c_tracked,
                            c_snapshot,
                            cached.dim,
                            f_scale,
                            f_bias,
                            4usize,
                        )
                    } else {
                        // When a material with downscaled blur misses only because its
                        // region moved or grew over a static backdrop, or because its
                        // blur sigma stepped while already full-output over a static
                        // backdrop at the same halving level, keep/expand to the whole
                        // output once so subsequent frames (and non-overlapping
                        // siblings) reuse it via the superset paths above. When the
                        // backdrop below is actively changing, keep only the material's
                        // own bounds instead of re-blurring the full output every frame.
                        material.direct_source = None;
                        let mut expanded = false;
                        let mut whole_direct_used: Option<(DrawnSnap, DimTransform)> = None;
                        let full_region = [0, 0, size.0 as i32, size.1 as i32];
                        let can_expand_whole =
                            !expand_blocked.get(record).copied().unwrap_or(false);
                        // Whole-source direct frost expansion: when a moving/resizing
                        // window or panel sits strictly over a single fullscreen opaque
                        // direct-source image (e.g. static wallpaper, plus optional
                        // peeled scrims), compute a full-output direct-source frost once
                        // before Pass 1 starts (zero render-pass splits, zero ghost
                        // shadows) and cache its single-source snapshot for exact
                        // subregion reuse across all subsequent frames and sibling windows.
                        if superset_ok
                            && can_expand_whole
                            && from == 0
                            && use_drawn
                            && material.plan.halvings >= 2
                            && let Some(cached) = cached
                            && !cached.stale
                            && cached.plan.same_blur(&material.plan)
                            && !covers_plan(&cached.plan, &material.plan)
                            && let Some(whole_plan) =
                                material.plan.with_region(full_region, size)
                            && covers_plan(&whole_plan, &material.plan)
                            && material::uses_fused_compute(&whole_plan)
                        {
                            let (cur_below, cur_tracked, cur_damaged, cur_changed, cur_dim) =
                                if let Some((r, b, th, d, bc, dim)) = saved_below
                                    && r == material.plan.region
                                {
                                    (b, th, d, bc, dim)
                                } else {
                                    let res = below_for(material.plan.region, below_scratch);
                                    saved_below = Some((
                                        material.plan.region,
                                        res.0,
                                        res.1,
                                        res.2,
                                        res.3,
                                        res.4,
                                    ));
                                    res
                                };
                            let _ = cur_below;
                            let cur_tracked_changed = cur_tracked != cached.tracked_hash;
                            if !cur_changed
                                && (!cur_tracked_changed || !cur_damaged)
                                && below_scratch.len() == 1
                                && let Some((src_step_idx, src_item_idx)) =
                                    drawn[below_scratch[0]].direct_source_step
                                && let Some(whole_src) = direct_source_for_step(
                                    &prev_steps[src_step_idx],
                                    src_item_idx,
                                    draws,
                                    clips,
                                    edges,
                                    tex_quads,
                                    output_from_scene,
                                    scene_from_target.as_ref(),
                                    whole_plan.region,
                                    size,
                                )
                            {
                                material.plan = whole_plan;
                                material.direct_source = Some(whole_src);
                                whole_direct_used =
                                    Some((drawn[below_scratch[0]].snap, cur_dim));
                                expanded = true;
                            }
                        }
                        if !expanded
                            && superset_ok
                            && can_expand_whole
                            && material.plan.halvings >= 1
                            && let Some(cached) = cached
                            && !cached.stale
                            && ((cached.plan.same_blur(&material.plan)
                                && !covers_plan(&cached.plan, &material.plan))
                                || (material.window.is_none()
                                    && cached.plan.region == full_region
                                    && cached.plan.halvings == material.plan.halvings
                                    && !cached.plan.same_blur(&material.plan)))
                            && let Some(whole_plan) =
                                material.plan.with_region(full_region, size)
                            && covers_plan(&whole_plan, &material.plan)
                        {
                            let (old_below, old_tracked, old_damaged, old_below_changed, _) =
                                if let Some((r, b, th, d, bc, dim)) = saved_below
                                    && r == cached.plan.region
                                {
                                    (b, th, d, bc, dim)
                                } else {
                                    let res = below_for(cached.plan.region, below_scratch);
                                    saved_below = Some((
                                        cached.plan.region,
                                        res.0,
                                        res.1,
                                        res.2,
                                        res.3,
                                        res.4,
                                    ));
                                    res
                                };
                            if !old_below_changed
                                && is_unchanged(cached, old_below, old_tracked, old_damaged)
                            {
                                material.plan = whole_plan;
                                expanded = true;
                            }
                        }
                        if let Some((src_snap, cur_dim)) = whole_direct_used {
                            let why_idx = 1usize;
                            remade_why[why_idx] += 1;
                            let frost = match cached {
                                Some(cached) if cached.frost.fits(&material.plan) => {
                                    Arc::clone(&cached.frost)
                                }
                                _ => {
                                    *frosts_allocated += 1;
                                    Arc::new(Frost::with_room(gpu, material.plan)?)
                                }
                            };
                            let snap: Arc<[DrawnSnap]> = Arc::from([src_snap]);
                            let mut stored_tracked_h = record::FastHasher::new();
                            let (stored_below, _) = hash_below_region_for(
                                &snap,
                                |s| s,
                                material.plan.region,
                                false,
                                None,
                                snap_scratch,
                                |s, used_interior| {
                                    if !used_interior && s.tracked {
                                        stored_tracked_h.write_u64(s.tracked_content);
                                    }
                                },
                            );
                            let (f_scale, f_bias) =
                                cur_dim.adjust_from(DimTransform::IDENTITY);
                            (
                                frost,
                                None,
                                stored_below,
                                stored_tracked_h.finish(),
                                snap,
                                DimTransform::IDENTITY,
                                f_scale,
                                f_bias,
                                why_idx,
                            )
                        } else {
                            let (below, tracked_hash, damaged, below_changed, cur_dim) =
                                if let Some((r, b, th, d, bc, dim)) = saved_below
                                    && r == material.plan.region
                                {
                                    (b, th, d, bc, dim)
                                } else {
                                    below_for(material.plan.region, below_scratch)
                                };
                            // Diagnostic: why a cached frost is made again.
                            let why_idx = match cached {
                                Some(_) if below_changed => 0,
                                Some(cached) if expanded || cached.plan != material.plan => 1,
                                Some(cached)
                                    if !is_unchanged(cached, below, tracked_hash, damaged) =>
                                {
                                    2 + usize::from(token.is_none())
                                }
                                Some(_) => 4,
                                None => 5,
                            };
                            remade_why[why_idx] += 1;
                            let frost = match cached {
                                Some(cached) if cached.frost.fits(&material.plan) => {
                                    Arc::clone(&cached.frost)
                                }
                                _ => {
                                    *frosts_allocated += 1;
                                    Arc::new(Frost::with_room(gpu, material.plan)?)
                                }
                            };
                            let snap: Arc<[DrawnSnap]> = if superset_ok && use_drawn {
                                below_scratch.iter().map(|&idx| drawn[idx].snap).collect()
                            } else {
                                Arc::default()
                            };
                            (
                                frost,
                                None,
                                below,
                                tracked_hash,
                                snap,
                                cur_dim,
                                1.0f32,
                                [0.0; 3],
                                why_idx,
                            )
                        }
                    };
                    glasses[record].place_frost(&material.plan, frost.last_storage());
                    let fresh = kept.is_none();
                    let cur_glass_hash = if fresh {
                        let mut gh = record::FastHasher::new();
                        glasses[record].hash_into(clips, edges, &mut gh);
                        gh.finish()
                    } else {
                        cached.map_or(0, |c| c.glass_hash)
                    };
                    glasses[record].set_frost_affine(frost_scale, frost_bias);
                    let made = kept.unwrap_or(serial);
                    // Dirty-region isolation: if a cached standalone frost rebuilt only
                    // because a small subset of entries below it changed (and its own
                    // geometry/plan/dim stayed identical), compute the expanded dirty
                    // bounding box so higher frosts whose read region stays strictly
                    // outside that box do not cascade-rebuild.
                    let isolated_dirty = if fresh
                        && dirty_why == 3
                        && material.window.is_none()
                        && !glasses[record].is_anchor()
                        && let Some(prev) = cached
                        && prev.plan == material.plan
                        && prev.glass_hash == cur_glass_hash
                        && prev.dim.approx_eq(stored_dim)
                        && !prev.below_snapshot.is_empty()
                        && !snapshot.is_empty()
                    {
                        isolated_dirty_box(
                            &prev.below_snapshot,
                            &snapshot,
                            &material.plan,
                            outputs[record],
                        )
                        .map(|dirty_box| (prev.made, dirty_box))
                    } else {
                        None
                    };
                    let drawn_made = isolated_dirty.map_or(made, |(prev_made, _)| prev_made);
                    if superset_ok && use_drawn && !snapshot.is_empty() {
                        resolved_reusable.push(ReusableFrost {
                            above,
                            leader: material.record,
                            plan: material.plan,
                            frost: Arc::clone(&frost),
                            made: drawn_made,
                            fresh,
                            dim: stored_dim,
                            below_snapshot: Arc::clone(&snapshot),
                        });
                    }
                    frost_meta[record] = Some(FrostMeta {
                        below_snapshot: snapshot,
                        tracked_hash,
                        dim: stored_dim,
                        glass_hash: cur_glass_hash,
                        cache_key,
                        chained_key: None,
                    });
                    if is_group_leader.is_some() {
                        shared_resolved.insert(
                            material.record,
                            SharedFrost {
                                frost: Arc::clone(&frost),
                                plan: material.plan,
                                made,
                                fresh,
                                leader: material.record,
                                frost_scale,
                                frost_bias,
                            },
                        );
                    }
                    material.frost = Some(frost);
                    material.fresh = fresh;
                    material.shared_with_leader = None;
                    material.below = below;
                    material.made = drawn_made;
                    (drawn_made, fresh && isolated_dirty.is_none(), isolated_dirty)
                };
            if glasses[record].is_anchor() {
                // Frost-only anchor draws no pixels to the target.
                continue;
            }
            if all_tokenized {
                if entry_remade {
                    let bounds = match &material.window {
                        Some(window) => record::pixels_union(
                            outputs[record],
                            draws[window.draw as usize].bounds(size),
                        ),
                        None => outputs[record],
                    };
                    drawn.push(DrawnEntry {
                        snap: DrawnSnap {
                            bounds,
                            fingerprint: 0,
                            interior: None,
                            dim: None,
                            tracked_content: 0,
                            tracked: false,
                            exterior_corner: 0,
                        },
                        tracked: false,
                        remade: true,
                        direct_source_step: None,
                    });
                }
                continue;
            }
            // What the material draws, for the materials above it.
            let mut fingerprint = record::FastHasher::new();
            fingerprint.write_u64(drawn_made);
            glasses[record].hash_into(clips, edges, &mut fingerprint);
            let mut bounds = outputs[record];
            let interior = if let Some(window) = &material.window {
                let draw = &draws[window.draw as usize];
                fingerprint.write_u64(window.content);
                fingerprint.write_usize(Arc::as_ptr(&window.look) as usize);
                fingerprint.write_u8(u8::from(window.nearest));
                draw.hash_into(clips, edges, &mut fingerprint);
                bounds = record::pixels_union(bounds, draw.bounds(size));
                None
            } else {
                let glass = &glasses[record];
                flat_covers[record].map(|rect| {
                    let mut inner = record::FastHasher::new();
                    inner.write_u8(2);
                    glass.hash_flat_interior(drawn_made, &mut inner);
                    (rect, inner.finish(), from == 0 && glass.is_opaque_flat())
                })
            };
            drawn.push(DrawnEntry {
                snap: DrawnSnap {
                    bounds,
                    fingerprint: fingerprint.finish(),
                    interior,
                    dim: None,
                    tracked_content: 0,
                    tracked: false,
                    exterior_corner: 0,
                },
                tracked: false,
                remade: entry_remade,
                direct_source_step: None,
            });
            if let Some((_, dirty_box)) = isolated_dirty {
                drawn.push(DrawnEntry {
                    snap: DrawnSnap {
                        bounds: dirty_box,
                        fingerprint: serial,
                        interior: None,
                        dim: None,
                        tracked_content: 0,
                        tracked: false,
                        exterior_corner: 0,
                    },
                    tracked: false,
                    remade: true,
                    direct_source_step: None,
                });
            }
        }
        shared_resolved.clear();
        resolved_reusable.clear();
        Ok(())
    }

    /// Releases all Vulkan composer resources without touching GL/EGL. Used
    /// during teardown when the raster EGL context was never realized.
    pub fn shutdown_vulkan(&self) {
        let mut state = lock(&self.state);
        state.staged = None;
        state.staged_scratch = None;
        state.retained.clear();
        state.retained_scratch = None;
        state.stage_scratch.clear_handles();
        state.submit_scratch.clear_handles();
        state.replay_scratch.clear_handles();
        // Frames wait for their submissions as they drop.
        state.frames.clear();
        state.slices.clear();
        state.clients.clear();
        state.view_serials.clear();
        state.uploads.clear();
        state.merged.clear();
        state.frosts.clear();
        state.shown.clear();
        state.targets.clear();
        state.overlays.clear();
        state.overlay_held.clear();
        state.overlay_band_held.clear();
        state.looks.clear();
        state.last_gles_fence = None;
        state.sync_backdrop_fast();
    }

    /// Destroys every Vulkan and GL object. Render-thread shutdown, context current.
    pub fn shutdown(&self, gl: &crate::GlApi, display: &crate::EGLDisplayHandle) {
        self.shutdown_vulkan();
        self.shutdown_conversions(gl, display);
    }
}

fn is_axis_aligned(m: &Matrix3) -> bool {
    let m = m.0;
    (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0)
}

/// Maps a scene-space quad `[l, t, r, b]` through an affine `output_from_scene`
/// matrix to target-pixel bounds `(float_bounds, rounded_out_int_bounds)`.
#[inline(always)]
fn scene_quad_to_target(m: &Matrix3, q: [f32; 4]) -> ([f32; 4], [i32; 4]) {
    quad_clip_simd::scene_quad_to_target(m, q)
}

/// Target-pixel rectangle strictly covered by an axis-aligned scene-space rect
/// (`ceil` inside left/top, `floor` inside right/bottom), clamped to `target`.
#[inline(always)]
fn scene_rect_inner_cover(m: &Matrix3, r: [f32; 4], target: [i32; 4]) -> [i32; 4] {
    quad_clip_simd::scene_rect_inner_cover(m, r, target)
}

/// What each step drew so far in `resolve_frosts`, in paint order: its
/// snapshot (`bounds`, `fingerprint`, optional flat `interior`, optional
/// uniform black `dim`), whether content changes are left to `damage`, and
/// whether it is a material whose frost was remade this frame.
struct DrawnEntry {
    snap: DrawnSnap,
    tracked: bool,
    remade: bool,
    /// `(step_idx, item_idx)` for `Step::Draws` or `Step::TexQuads` entries
    /// eligible to serve a pre-planned whole-output direct-source frost.
    direct_source_step: Option<(usize, u32)>,
}

impl DrawnEntry {
    fn plain(bounds: [i32; 4], fingerprint: u64) -> Self {
        Self {
            snap: DrawnSnap {
                bounds,
                fingerprint,
                interior: None,
                dim: None,
                tracked_content: 0,
                tracked: false,
                exterior_corner: 0,
            },
            tracked: false,
            remade: false,
            direct_source_step: None,
        }
    }
}

/// Selects the slice indices that contribute to `region`, stopping below any
/// opaque interior overwrite, optionally ignoring exterior rounded-corner
/// shadow spandrels outside a rounded window frame, and optionally peeling
/// trailing uniform translucent scrims (writing indices into `matching` and
/// returning the composed `DimTransform`).
fn collect_below<T>(
    entries: &[T],
    snap_of: impl Fn(&T) -> &DrawnSnap,
    region: [i32; 4],
    peel_dim: bool,
    corner_boxes: Option<[[i32; 4]; 4]>,
    matching: &mut Vec<usize>,
) -> DimTransform {
    matching.clear();
    let skip_spandrel = |snap: &DrawnSnap| -> bool {
        let Some(boxes) = corner_boxes else {
            return false;
        };
        let c = snap.exterior_corner as usize;
        (1..=4).contains(&c) && record::pixels_contain(boxes[c - 1], snap.bounds)
    };
    let start = entries
        .iter()
        .rposition(|entry| {
            snap_of(entry)
                .interior
                .is_some_and(|(rect, _, opaque)| opaque && record::pixels_contain(rect, region))
        })
        .unwrap_or(0);
    matching.extend((start..entries.len()).filter(|&i| {
        let snap = snap_of(&entries[i]);
        record::pixels_overlap(snap.bounds, region) && !skip_spandrel(snap)
    }));
    let mut dim = DimTransform::IDENTITY;
    if peel_dim {
        while let Some(&last) = matching.last() {
            if let Some((d_rect, d_dim)) = snap_of(&entries[last]).dim
                && record::pixels_contain(d_rect, region)
                && dim.scale * d_dim.scale >= 0.5
            {
                dim = dim.over(d_dim);
                matching.pop();
            } else {
                break;
            }
        }
    }
    dim
}

/// Hashes the entries contributing to `region`, invoking `on_entry(entry,
/// used_interior)` for each matching entry. Returns `(hash, dim)`.
#[cfg(test)]
fn hash_below_region<T>(
    entries: &[T],
    snap_of: impl Fn(&T) -> &DrawnSnap,
    region: [i32; 4],
    peel_dim: bool,
    scratch: &mut Vec<usize>,
    on_entry: impl FnMut(&T, bool),
) -> (u64, DimTransform) {
    hash_below_region_for(entries, snap_of, region, peel_dim, None, scratch, on_entry)
}

fn hash_below_region_for<T>(
    entries: &[T],
    snap_of: impl Fn(&T) -> &DrawnSnap,
    region: [i32; 4],
    peel_dim: bool,
    corner_boxes: Option<[[i32; 4]; 4]>,
    scratch: &mut Vec<usize>,
    mut on_entry: impl FnMut(&T, bool),
) -> (u64, DimTransform) {
    let dim = collect_below(entries, &snap_of, region, peel_dim, corner_boxes, scratch);
    let mut h = record::FastHasher::new();
    for &idx in scratch.iter() {
        let entry = &entries[idx];
        let snap = snap_of(entry);
        let used_interior = if let Some((rect, inner_fp, _)) = snap.interior
            && record::pixels_contain(rect, region)
        {
            h.write_u64(inner_fp);
            true
        } else {
            h.write_u64(snap.fingerprint);
            false
        };
        on_entry(entry, used_interior);
    }
    (h.finish(), dim)
}

/// Pre-scans `steps` for `BackdropGroup` siblings on the same side of any
/// direct-overlay cover (`from`), sub-grouping members by matching blur
/// parameters so a single differently-blurred sibling never breaks sharing for
/// the rest of the group.
///
/// Writes:
/// - `shared_groups`: `leader_record -> shared_plan` for buckets with >= 2
///   members and at least one real (non-anchor) member.
/// - `group_members`: `member_record -> leader_record` for every member in
///   `shared_groups`.
/// - `group_keys`: `owner_record -> FrostKey::Group(gid)` for the single
///   primary bucket of each `gid` (largest real member count); secondary
///   buckets and standalone outliers fall back to `FrostKey::Record(record)`
///   so they never overwrite the primary group frost cache.
#[allow(clippy::too_many_arguments)]
fn find_idle_frame_index<F>(
    frames: &mut [F],
    mut is_in_flight: impl FnMut(&F) -> bool,
    mut serial: impl FnMut(&F) -> u64,
    mut poll_idle: impl FnMut(&mut F) -> bool,
) -> Option<usize> {
    // Check already-idle frames first so we issue zero fence ioctls when a
    // slot is already free.
    for (idx, frame) in frames.iter_mut().enumerate() {
        if !is_in_flight(frame) && poll_idle(frame) {
            return Some(idx);
        }
    }
    // Every frame is in flight: submissions on Stagecraft's single graphics
    // queue complete in FIFO serial order, so only the oldest in-flight frame
    // can become idle first.
    let oldest_idx = frames
        .iter()
        .enumerate()
        .filter(|(_, frame)| is_in_flight(frame))
        .min_by_key(|(_, frame)| serial(frame))
        .map(|(idx, _)| idx)?;
    if poll_idle(&mut frames[oldest_idx]) {
        Some(oldest_idx)
    } else {
        None
    }
}

/// Polls frames matching `predicate` in ascending `serial` order (FIFO
/// completion on the single graphics queue), stopping at the first busy frame.
/// Returns the highest completed `serial` observed.
fn poll_frames_fifo_where<F>(
    frames: &mut [F],
    mut predicate: impl FnMut(&F) -> bool,
    mut serial: impl FnMut(&F) -> u64,
    mut poll_idle: impl FnMut(&mut F) -> bool,
) -> u64 {
    let mut pending: [(u64, usize); MAX_FRAMES] = [(0, 0); MAX_FRAMES];
    let mut count = 0usize;
    let mut completed = 0u64;
    for (idx, frame) in frames.iter_mut().enumerate() {
        if predicate(frame) {
            if count < pending.len() {
                pending[count] = (serial(frame), idx);
                count += 1;
            } else if poll_idle(frame) {
                completed = completed.max(serial(frame));
            }
        }
    }
    pending[..count].sort_unstable_by_key(|&(serial, _)| serial);
    for &(_, idx) in &pending[..count] {
        let frame = &mut frames[idx];
        if poll_idle(frame) {
            completed = completed.max(serial(frame));
        } else {
            break;
        }
    }
    completed
}

#[cfg(test)]
mod frame_polling_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[derive(Debug)]
    struct MockFrame {
        serial: u64,
        in_flight: bool,
        fence_signaled: bool,
        has_samples: bool,
    }

    impl MockFrame {
        fn poll(&mut self, polled_serials: &mut Vec<u64>) -> bool {
            if !self.in_flight {
                return true;
            }
            polled_serials.push(self.serial);
            if self.fence_signaled {
                self.in_flight = false;
                self.has_samples = false;
                true
            } else {
                false
            }
        }
    }

    #[test]
    fn find_idle_frame_prefers_already_idle_without_polling_in_flight_fences() {
        let mut frames = [
            MockFrame {
                serial: 12,
                in_flight: true,
                fence_signaled: false,
                has_samples: false,
            },
            MockFrame {
                serial: 13,
                in_flight: true,
                fence_signaled: true,
                has_samples: false,
            },
            MockFrame {
                serial: 10,
                in_flight: false,
                fence_signaled: true,
                has_samples: false,
            },
        ];
        let mut polled = Vec::new();
        let idx = find_idle_frame_index(
            &mut frames,
            |f| f.in_flight,
            |f| f.serial,
            |f| f.poll(&mut polled),
        );
        assert_eq!(idx, Some(2));
        assert!(
            polled.is_empty(),
            "already-idle slot should be selected with zero fence polls"
        );
    }

    #[test]
    fn find_idle_frame_polls_oldest_in_flight_first_and_stops_when_busy() {
        // Unordered vec: oldest is serial 20 at index 2 (signaled).
        let mut frames = [
            MockFrame {
                serial: 22,
                in_flight: true,
                fence_signaled: false,
                has_samples: false,
            },
            MockFrame {
                serial: 21,
                in_flight: true,
                fence_signaled: false,
                has_samples: false,
            },
            MockFrame {
                serial: 20,
                in_flight: true,
                fence_signaled: true,
                has_samples: false,
            },
            MockFrame {
                serial: 23,
                in_flight: true,
                fence_signaled: false,
                has_samples: false,
            },
        ];
        let mut polled = Vec::new();
        let idx = find_idle_frame_index(
            &mut frames,
            |f| f.in_flight,
            |f| f.serial,
            |f| f.poll(&mut polled),
        );
        assert_eq!(idx, Some(2));
        assert_eq!(polled, vec![20]);
        assert!(!frames[2].in_flight);

        // Now mark index 2 in-flight again with serial 24 (busy), so oldest is serial 21 (busy).
        frames[2].serial = 24;
        frames[2].in_flight = true;
        frames[2].fence_signaled = false;
        polled.clear();
        let idx = find_idle_frame_index(
            &mut frames,
            |f| f.in_flight,
            |f| f.serial,
            |f| f.poll(&mut polled),
        );
        assert_eq!(idx, None);
        assert_eq!(
            polled,
            vec![21],
            "must poll only the oldest in-flight frame when it is still busy"
        );
    }

    #[test]
    fn poll_frames_fifo_where_only_polls_sampling_frames_oldest_first() {
        let mut frames = [
            MockFrame {
                serial: 35,
                in_flight: true,
                fence_signaled: false,
                has_samples: false,
            },
            MockFrame {
                serial: 33,
                in_flight: true,
                fence_signaled: false,
                has_samples: true,
            },
            MockFrame {
                serial: 31,
                in_flight: true,
                fence_signaled: true,
                has_samples: true,
            },
            MockFrame {
                serial: 30,
                in_flight: true,
                fence_signaled: true,
                has_samples: false,
            },
            MockFrame {
                serial: 34,
                in_flight: true,
                fence_signaled: false,
                has_samples: true,
            },
        ];
        let mut polled = Vec::new();
        let completed = poll_frames_fifo_where(
            &mut frames,
            |f| f.in_flight && f.has_samples,
            |f| f.serial,
            |f| f.poll(&mut polled),
        );
        assert_eq!(completed, 31);
        // Serials 30 and 35 have no samples (never polled); 31 completes, 33 is busy, so 34 is skipped.
        assert_eq!(polled, vec![31, 33]);
        assert!(!frames[2].in_flight);
        assert!(frames[1].in_flight);
        assert!(frames[4].in_flight);
    }

    #[test]
    fn state_sync_backdrop_fast_mirrors_sampler_and_catch_up_transitions() {
        let mut state = State::default();
        let fast = Arc::clone(&state.backdrop_fast);
        let now = Instant::now();
        let req = backdrop_sample::BackdropSampleRequest {
            id: 7,
            view_id: -1,
            rect: [0.0, 0.0, 100.0, 40.0],
            columns: 2,
            rows: 1,
            interval: Duration::from_millis(200),
        };

        state.sync_backdrop_fast();
        assert!(!fast.samples_pending());
        assert_eq!(fast.catch_up_at(), backdrop_sample::FastCatchUp::Exact(None));

        // Request set, unreadable target produces an immediate sample.
        state.backdrop.set(&[req], now);
        state.sync_backdrop_fast();
        assert!(!fast.samples_pending());

        let jobs = state
            .backdrop
            .jobs(now, &Matrix3::IDENTITY, (1000, 1000), false, Vec::new);
        assert!(jobs.is_empty());
        state.sync_backdrop_fast();
        assert!(fast.samples_pending());
        assert_eq!(state.backdrop.take().len(), 1);
        state.sync_backdrop_fast();
        assert!(!fast.samples_pending());

        // Drawing past schedules a catch-up deadline at now + 200ms.
        let _ = state.backdrop.jobs(
            now + Duration::from_millis(20),
            &Matrix3::IDENTITY,
            (1000, 1000),
            true,
            Vec::new,
        );
        state.sync_backdrop_fast();
        let due = now + Duration::from_millis(200);
        assert_eq!(
            fast.catch_up_at(),
            backdrop_sample::FastCatchUp::Exact(Some(due))
        );
        assert!(!fast.catch_up_due_or_slow(due - Duration::from_millis(1)));
        assert!(fast.catch_up_due_or_slow(due));

        assert!(state.backdrop.catch_up(due));
        state.sync_backdrop_fast();
        assert_eq!(fast.catch_up_at(), backdrop_sample::FastCatchUp::Exact(None));
        assert!(!fast.catch_up_due_or_slow(due));
    }
}

fn plan_backdrop_groups(
    steps: &[Step],
    glasses: &[Glass],
    backdrop_groups: &[Option<i64>],
    size: (u32, u32),
    from: u32,
    candidates: &mut HashMap<(bool, i64), Vec<GroupCandidate>>,
    group_primary: &mut HashMap<i64, (usize, usize, std::cmp::Reverse<u32>)>,
    shared_groups: &mut HashMap<u32, FrostPlan>,
    group_members: &mut HashMap<u32, u32>,
    group_keys: &mut HashMap<u32, FrostKey>,
) {
    shared_groups.clear();
    group_members.clear();
    group_keys.clear();
    if !backdrop_groups.iter().any(Option::is_some) {
        return;
    }
    candidates.clear();
    group_primary.clear();
    let mut scan_above = from == 0;
    for step in steps {
        match step {
            Step::Draws(batch) => scan_above |= batch.first + batch.count >= from,
            Step::Material(material)
                if material.frozen.is_none() && material.window.is_none() =>
            {
                let Some(gid) = backdrop_groups
                    .get(material.record as usize)
                    .copied()
                    .flatten()
                else {
                    continue;
                };
                let is_real = !glasses[material.record as usize].is_anchor();
                let buckets = candidates.entry((scan_above, gid)).or_default();
                let matches_bucket = |entry: &GroupCandidate| -> bool {
                    if material.plan.same_raw_blur(&entry.base_plan) {
                        return true;
                    }
                    // When a BackdropGroup has an explicit anchor (e.g. the
                    // mobile shade chrome group), children with transient
                    // entrance/swipe scale transforms still share the anchor's
                    // downsampled frost as long as they stay at the same
                    // halving level and within 35% of the anchor's sigma.
                    if entry.anchor_region.is_some()
                        && material.plan.halvings > 0
                        && material.plan.halvings == entry.base_plan.halvings
                    {
                        let bx = entry.base_plan.raw_sigma[0];
                        let by = entry.base_plan.raw_sigma[1];
                        let mx = material.plan.raw_sigma[0];
                        let my = material.plan.raw_sigma[1];
                        if bx > 0.0
                            && by > 0.0
                            && mx >= bx * 0.65
                            && mx <= bx * 1.35
                            && my >= by * 0.65
                            && my <= by * 1.35
                        {
                            return true;
                        }
                    }
                    false
                };
                if let Some(entry) = buckets.iter_mut().find(|entry| matches_bucket(entry)) {
                    if is_real
                        && (material.plan.levels() > entry.base_plan.levels()
                            || (!entry.base_is_real
                                && material.plan.same_raw_blur(&entry.base_plan)))
                    {
                        entry.base_plan = material.plan;
                        entry.base_is_real = true;
                    }
                    if is_real {
                        entry.region = Some(entry.region.map_or(
                            material.plan.region,
                            |prev| record::pixels_union(prev, material.plan.region),
                        ));
                        entry.real_count += 1;
                    } else {
                        entry.anchor_region = Some(entry.anchor_region.map_or(
                            material.plan.region,
                            |prev| record::pixels_union(prev, material.plan.region),
                        ));
                    }
                    entry.count += 1;
                    entry.members.push(material.record);
                } else {
                    buckets.push(GroupCandidate {
                        leader: material.record,
                        base_plan: material.plan,
                        base_is_real: is_real,
                        anchor_region: (!is_real).then_some(material.plan.region),
                        region: is_real.then_some(material.plan.region),
                        count: 1,
                        real_count: usize::from(is_real),
                        members: vec![material.record],
                    });
                }
            }
            Step::Material(_) | Step::Shapes { .. } | Step::TexQuads { .. } => {}
        }
    }
    for (&(_, gid), buckets) in candidates.iter() {
        for candidate in buckets {
            if candidate.real_count == 0 {
                continue;
            }
            let score = (
                candidate.real_count,
                candidate.count,
                std::cmp::Reverse(candidate.leader),
            );
            group_primary
                .entry(gid)
                .and_modify(|best| {
                    if score > *best {
                        *best = score;
                    }
                })
                .or_insert(score);
        }
    }
    for ((_, gid), buckets) in candidates.drain() {
        let primary_leader = group_primary
            .get(&gid)
            .map(|&(_, _, std::cmp::Reverse(leader))| leader);
        for candidate in buckets {
            if candidate.real_count == 0 {
                continue;
            }
            let is_primary = primary_leader == Some(candidate.leader);
            if candidate.count >= 2 {
                let Some(children) = candidate.region else {
                    continue;
                };
                // When a BackdropGroup has a fixed anchor (e.g. Quick Settings
                // panel), keep its full viewport region stable instead of
                // growing/shrinking as children slide in and out.
                let region = candidate
                    .anchor_region
                    .map_or(children, |ar| record::pixels_union(ar, children));
                if let Some(plan) = candidate.base_plan.with_region(region, size) {
                    shared_groups.insert(candidate.leader, plan);
                    for &member in &candidate.members {
                        group_members.insert(member, candidate.leader);
                    }
                    if is_primary {
                        group_keys.insert(candidate.leader, FrostKey::Group(gid));
                    }
                }
            } else if is_primary {
                group_keys.insert(candidate.leader, FrostKey::Group(gid));
            }
        }
    }
}

/// Builds a pre-planned `DirectFrostSource` covering `region` from a single
/// earlier `Step::TexQuads` or `Step::Draws` item when that source covers
/// `region` opaquely and without aliasing.
#[allow(clippy::too_many_arguments)]
fn direct_source_for_step(
    step: &Step,
    item_idx: u32,
    draws: &[Draw],
    clips: &[ClipRecord],
    edges: &[[f32; 4]],
    tex_quads: &[record::TexQuad],
    output_from_scene: &Matrix3,
    scene_from_target: Option<&[[f32; 4]; 3]>,
    region: [i32; 4],
    size: (u32, u32),
) -> Option<DirectFrostSource> {
    match step {
        Step::TexQuads { image, nearest, .. } => {
            if *nearest || image.ycbcr.is_some() {
                return None;
            }
            let tq = tex_quads.get(item_idx as usize)?;
            let (origin, scale, uv_limits, force_opaque, swap_axes) = tq.direct_frost_source_map(
                output_from_scene,
                clips,
                edges,
                scene_from_target,
                region,
                size,
                image.size,
            )?;
            Some(DirectFrostSource {
                image: Arc::clone(image),
                origin,
                scale,
                uv_limits,
                strip: None,
                force_opaque,
                swap_axes,
                preplanned: true,
            })
        }
        Step::Draws(batch) => {
            if batch.layers.is_some() || batch.image.ycbcr.is_some() {
                return None;
            }
            let draw = draws.get(item_idx as usize)?;
            let (origin, scale, uv_limits, strip, force_opaque, swap_axes) = draw
                .direct_frost_source_map(
                    clips,
                    edges,
                    scene_from_target,
                    region,
                    size,
                    batch.image.size,
                    batch.image.opaque,
                )?;
            Some(DirectFrostSource {
                image: Arc::clone(&batch.image),
                origin,
                scale,
                uv_limits,
                strip,
                force_opaque,
                swap_axes,
                preplanned: true,
            })
        }
        _ => None,
    }
}

/// Records a non-material step's painted footprints into `drawn` for higher
/// materials' frost fingerprinting in `resolve_frosts`.
#[allow(clippy::too_many_arguments)]
fn record_drawn_step(
    step_idx: usize,
    step: &Step,
    output_from_scene: &Matrix3,
    axis_aligned: bool,
    scene_from_target: Option<[[f32; 4]; 3]>,
    draws: &[Draw],
    clips: &[ClipRecord],
    edges: &[[f32; 4]],
    shapes: &[record::Shape],
    grad_stops: &[record::GradStop],
    tex_quads: &[record::TexQuad],
    size: (u32, u32),
    from: u32,
    above: &mut bool,
    clip_cache: &mut record::ClipHashCache,
    drawn: &mut Vec<DrawnEntry>,
) {
    if fast_hasher::hw_aes_enabled() {
        #[cfg(target_arch = "aarch64")]
        {
            #[target_feature(enable = "aes")]
            #[allow(clippy::too_many_arguments)]
            unsafe fn run_aes(
                step_idx: usize,
                step: &Step,
                output_from_scene: &Matrix3,
                axis_aligned: bool,
                scene_from_target: Option<[[f32; 4]; 3]>,
                draws: &[Draw],
                clips: &[ClipRecord],
                edges: &[[f32; 4]],
                shapes: &[record::Shape],
                grad_stops: &[record::GradStop],
                tex_quads: &[record::TexQuad],
                size: (u32, u32),
                from: u32,
                above: &mut bool,
                clip_cache: &mut record::ClipHashCache,
                drawn: &mut Vec<DrawnEntry>,
            ) {
                record_drawn_step_inner(
                    step_idx,
                    step,
                    output_from_scene,
                    axis_aligned,
                    scene_from_target,
                    draws,
                    clips,
                    edges,
                    shapes,
                    grad_stops,
                    tex_quads,
                    size,
                    from,
                    above,
                    clip_cache,
                    drawn,
                );
            }
            // SAFETY: `fast_hasher::hw_aes_enabled()` verified AArch64 `aes`.
            unsafe {
                run_aes(
                    step_idx,
                    step,
                    output_from_scene,
                    axis_aligned,
                    scene_from_target,
                    draws,
                    clips,
                    edges,
                    shapes,
                    grad_stops,
                    tex_quads,
                    size,
                    from,
                    above,
                    clip_cache,
                    drawn,
                );
            }
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "aes,sse4.1")]
            #[allow(clippy::too_many_arguments)]
            unsafe fn run_aes(
                step_idx: usize,
                step: &Step,
                output_from_scene: &Matrix3,
                axis_aligned: bool,
                scene_from_target: Option<[[f32; 4]; 3]>,
                draws: &[Draw],
                clips: &[ClipRecord],
                edges: &[[f32; 4]],
                shapes: &[record::Shape],
                grad_stops: &[record::GradStop],
                tex_quads: &[record::TexQuad],
                size: (u32, u32),
                from: u32,
                above: &mut bool,
                clip_cache: &mut record::ClipHashCache,
                drawn: &mut Vec<DrawnEntry>,
            ) {
                record_drawn_step_inner(
                    step_idx,
                    step,
                    output_from_scene,
                    axis_aligned,
                    scene_from_target,
                    draws,
                    clips,
                    edges,
                    shapes,
                    grad_stops,
                    tex_quads,
                    size,
                    from,
                    above,
                    clip_cache,
                    drawn,
                );
            }
            // SAFETY: `fast_hasher::hw_aes_enabled()` verified x86-64 `aes` + `sse4.1`.
            unsafe {
                run_aes(
                    step_idx,
                    step,
                    output_from_scene,
                    axis_aligned,
                    scene_from_target,
                    draws,
                    clips,
                    edges,
                    shapes,
                    grad_stops,
                    tex_quads,
                    size,
                    from,
                    above,
                    clip_cache,
                    drawn,
                );
            }
            return;
        }
    }
    record_drawn_step_inner(
        step_idx,
        step,
        output_from_scene,
        axis_aligned,
        scene_from_target,
        draws,
        clips,
        edges,
        shapes,
        grad_stops,
        tex_quads,
        size,
        from,
        above,
        clip_cache,
        drawn,
    );
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn record_drawn_step_inner(
    step_idx: usize,
    step: &Step,
    output_from_scene: &Matrix3,
    axis_aligned: bool,
    scene_from_target: Option<[[f32; 4]; 3]>,
    draws: &[Draw],
    clips: &[ClipRecord],
    edges: &[[f32; 4]],
    shapes: &[record::Shape],
    grad_stops: &[record::GradStop],
    tex_quads: &[record::TexQuad],
    size: (u32, u32),
    from: u32,
    above: &mut bool,
    clip_cache: &mut record::ClipHashCache,
    drawn: &mut Vec<DrawnEntry>,
) {
    match step {
        Step::Draws(batch) => {
            *above |= batch.first + batch.count >= from;
            for draw_idx in batch.first..batch.first + batch.count {
                let draw = &draws[draw_idx as usize];
                if draw.hidden() {
                    continue;
                }
                let mut fingerprint = record::FastHasher::new();
                if !batch.damage_tracked {
                    fingerprint.write_u64(batch.content);
                }
                fingerprint.write_usize(Arc::as_ptr(&batch.look) as usize);
                fingerprint.write_u8(u8::from(batch.nearest));
                draw.hash_into_cached(clips, edges, &mut fingerprint, clip_cache);
                let interior = (!batch.damage_tracked)
                    .then(|| draw.constant_sample_interior(size))
                    .flatten()
                    .map(|rect| {
                        let mut inner = record::FastHasher::new();
                        inner.write_u8(1);
                        inner.write_u64(batch.content);
                        inner.write_usize(Arc::as_ptr(&batch.look) as usize);
                        inner.write_u8(u8::from(batch.nearest));
                        draw.hash_constant_sample(&mut inner);
                        (rect, inner.finish(), false)
                    });
                drawn.push(DrawnEntry {
                    snap: DrawnSnap {
                        bounds: draw.bounds(size),
                        fingerprint: fingerprint.finish(),
                        interior,
                        dim: None,
                        tracked_content: if batch.damage_tracked { batch.content } else { 0 },
                        tracked: batch.damage_tracked,
                        exterior_corner: 0,
                    },
                    tracked: batch.damage_tracked,
                    remade: false,
                    direct_source_step: (batch.layers.is_none() && batch.image.ycbcr.is_none())
                        .then_some((step_idx, draw_idx)),
                });
            }
        }
        Step::Shapes { first, count } => {
            let target = [0, 0, size.0 as i32, size.1 as i32];
            for sh in &shapes[*first as usize..(*first + *count) as usize] {
                if sh.quad == [0.0; 4] {
                    continue;
                }
                let mut h = record::FastHasher::new();
                h.write_u8(2);
                sh.hash_into_cached(clips, grad_stops, edges, &mut h, clip_cache);
                // Solid filled rect/rrect (unclipped or axis-aligned clipped)
                // has a flat constant interior so sliding or resizing backing
                // sheets do not invalidate frosts sitting strictly inside them.
                let (max_rx, max_ry) = sh.max_radii();
                let interior = if axis_aligned
                    && sh.flags[0] == record::SHAPE_KIND_RRECT
                    && sh.flags[2] == 0
                    && sh.params0[0] <= 0.0
                    && let Some(inner_scene) = record::intersect(
                        [
                            sh.rect[0] + max_rx,
                            sh.rect[1] + max_ry,
                            sh.rect[2] - max_rx,
                            sh.rect[3] - max_ry,
                        ],
                        sh.quad,
                    )
                {
                    let ([mut tl, mut tt, mut tr, mut tb], _) =
                        scene_quad_to_target(output_from_scene, inner_scene);
                    let clip_ok = if sh.flags[1] > 0 {
                        if let Some(sft) = scene_from_target
                            && let Some([cl, ct, cr, cb]) = record::shrink_rect_by_clips(
                                [tl, tt, tr, tb],
                                &sft,
                                ClipSpan {
                                    first: sh.aux[0],
                                    count: sh.flags[1],
                                },
                                clips,
                                edges,
                            )
                        {
                            (tl, tt, tr, tb) = (cl, ct, cr, cb);
                            true
                        } else {
                            false
                        }
                    } else {
                        true
                    };
                    // Preserve exact screen edges when the rect reaches or
                    // crosses them (no interior AA edge).
                    let (w, h_px) = (size.0 as i32, size.1 as i32);
                    let left = if tl <= 0.0 { 0 } else { tl.ceil() as i32 + 1 };
                    let top = if tt <= 0.0 { 0 } else { tt.ceil() as i32 + 1 };
                    let right = if tr >= w as f32 { w } else { tr.floor() as i32 - 1 };
                    let bottom = if tb >= h_px as f32 {
                        h_px
                    } else {
                        tb.floor() as i32 - 1
                    };
                    let rect = record::pixels_intersect([left, top, right, bottom], target);
                    if clip_ok && !record::pixels_empty(rect) {
                        let mut inner = record::FastHasher::new();
                        inner.write_u8(3);
                        record::hash_f32_slice(&sh.color, &mut inner);
                        inner.write_u32(sh.params0[3].to_bits());
                        let opaque = from == 0 && sh.effective_alpha() >= 1.0 - 1e-4;
                        Some((rect, inner.finish(), opaque))
                    } else {
                        None
                    }
                } else {
                    None
                };
                // Unclipped axis-aligned uniform translucent fill over an
                // opaque main target transforms target RGB affinely by
                // `dst * (1 - alpha) + premul_rgb` inside its covered pixels.
                // Because Gaussian blur is linear and normalized, peeling this
                // scrim and applying the delta affine in the glass/window
                // shader preserves bit-identical output across scrim fades.
                let a = sh.effective_alpha().clamp(0.0, 1.0);
                let op = sh.params0[3].clamp(0.0, 1.0);
                let bias = [sh.color[0] * op, sh.color[1] * op, sh.color[2] * op];
                let dim = if from == 0
                    && axis_aligned
                    && sh.is_flat_solid_rect()
                    && a <= 0.5
                    && bias[0] >= 0.0
                    && bias[1] >= 0.0
                    && bias[2] >= 0.0
                    && bias[0] <= a + 1e-6
                    && bias[1] <= a + 1e-6
                    && bias[2] <= a + 1e-6
                    && let Some(inner_scene) = record::intersect(sh.rect, sh.quad)
                {
                    let rect = scene_rect_inner_cover(output_from_scene, inner_scene, target);
                    (!record::pixels_empty(rect)).then_some((
                        rect,
                        DimTransform {
                            scale: 1.0 - a,
                            bias,
                        },
                    ))
                } else {
                    None
                };
                let bounds = scene_quad_to_target(output_from_scene, sh.quad).1;
                let exterior_corner = scene_from_target.map_or(0, |sft| {
                    sh.exterior_corner_spandrel(
                        record::pixels_intersect(bounds, target),
                        &sft,
                        clips,
                        edges,
                    )
                });
                drawn.push(DrawnEntry {
                    snap: DrawnSnap {
                        bounds,
                        fingerprint: h.finish(),
                        interior,
                        dim,
                        tracked_content: 0,
                        tracked: false,
                        exterior_corner,
                    },
                    tracked: false,
                    remade: false,
                    direct_source_step: None,
                });
            }
        }
        Step::TexQuads {
            image,
            nearest,
            first,
            count,
            content,
        } => {
            let can_direct = !*nearest && image.ycbcr.is_none();
            let target = [0, 0, size.0 as i32, size.1 as i32];
            for tq_idx in *first..*first + *count {
                let tq = &tex_quads[tq_idx as usize];
                if tq.quad == [0.0; 4] {
                    continue;
                }
                let mut h = record::FastHasher::new();
                h.write_u8(3);
                h.write_u64(*content);
                h.write_u8(u8::from(*nearest));
                tq.hash_into_cached(clips, edges, &mut h, clip_cache);
                let fingerprint = h.finish();
                let interior = if from == 0 && axis_aligned && tq.is_opaque_image() {
                    let rect = scene_rect_inner_cover(output_from_scene, tq.quad, target);
                    (!record::pixels_empty(rect)).then_some((rect, fingerprint, true))
                } else {
                    None
                };
                drawn.push(DrawnEntry {
                    snap: DrawnSnap {
                        bounds: scene_quad_to_target(output_from_scene, tq.quad).1,
                        fingerprint,
                        interior,
                        dim: None,
                        tracked_content: 0,
                        tracked: false,
                        exterior_corner: 0,
                    },
                    tracked: false,
                    remade: false,
                    direct_source_step: (can_direct && tq.is_opaque_image())
                        .then_some((step_idx, tq_idx)),
                });
            }
        }
        Step::Material(_) => {}
    }
}

/// Computes the expanded dirty bounding box when a cached standalone frost
/// rebuilt only because a subset of entries below it changed, so higher frosts
/// outside that box do not cascade-rebuild.
fn isolated_dirty_box(
    old_s: &[DrawnSnap],
    new_s: &[DrawnSnap],
    plan: &FrostPlan,
    output: [i32; 4],
) -> Option<[i32; 4]> {
    let same = |a: &DrawnSnap, b: &DrawnSnap| {
        a.bounds == b.bounds
            && a.fingerprint == b.fingerprint
            && a.interior == b.interior
            && a.tracked == b.tracked
            && a.tracked_content == b.tracked_content
    };
    let mut dirty: Option<[i32; 4]> = None;
    let mut add = |r: [i32; 4]| {
        dirty = Some(dirty.map_or(r, |acc| record::pixels_union(acc, r)));
    };
    if old_s.len() == new_s.len() {
        for (a, b) in old_s.iter().zip(new_s) {
            if !same(a, b) {
                add(a.bounds);
                add(b.bounds);
            }
        }
    } else {
        let min_len = old_s.len().min(new_s.len());
        let pre = (0..min_len)
            .take_while(|&i| same(&old_s[i], &new_s[i]))
            .count();
        let suf = (0..min_len - pre)
            .take_while(|&i| same(&old_s[old_s.len() - 1 - i], &new_s[new_s.len() - 1 - i]))
            .count();
        for a in &old_s[pre..old_s.len() - suf] {
            add(a.bounds);
        }
        for b in &new_s[pre..new_s.len() - suf] {
            add(b.bounds);
        }
    }
    let d = dirty?;
    let cell = (1i32 << plan.halvings) as f32;
    let max_r = plan.radius[0].max(plan.radius[1]);
    let pad = ((max_r + 2.0) * cell + 96.0).ceil() as i32;
    let expanded = record::pixels_intersect(
        [
            d[0].saturating_sub(pad),
            d[1].saturating_sub(pad),
            d[2].saturating_add(pad),
            d[3].saturating_add(pad),
        ],
        output,
    );
    (!record::pixels_empty(expanded) && !record::pixels_contain(expanded, output))
        .then_some(expanded)
}

/// Storage for a slice extent the pool cannot serve: the next step of a
/// ladder of multiples of 64 about a fifth apart (..., 1408, 1728, 2112, 2560,
/// 3072, ...), at most 16384.
fn slice_step(extent: u32) -> u32 {
    let mut step: u32 = 64;
    while step < extent {
        step = (step + step / 5).div_ceil(64) * 64;
    }
    step.min(16384)
}

/// Output target cap `(cap_w, cap_h)` for a fresh slice of `(width, height)`
/// given the largest imported target `(max_w, max_h)`. Matches rotated
/// full-viewport slices `(max_h, max_w)` as well as upright `(max_w, max_h)`.
fn slice_target_cap(width: u32, height: u32, max_target: (u32, u32)) -> (u32, u32) {
    if width <= max_target.0 && height <= max_target.1 {
        max_target
    } else if width <= max_target.1 && height <= max_target.0 {
        (max_target.1, max_target.0)
    } else {
        max_target
    }
}

/// Storage for a slice extent the pool cannot serve: steps up the `slice_step`
/// ladder for growing slices, capped at `target_extent.next_multiple_of(64)`
/// when `extent <= target_extent` so full-viewport slices do not overshoot the
/// display into the next ladder rung.
fn slice_extent(extent: u32, target_extent: u32) -> u32 {
    let stepped = slice_step(extent);
    if target_extent > 0 && extent <= target_extent {
        let cap = target_extent.min(16384).next_multiple_of(64);
        stepped.min(cap)
    } else {
        stepped
    }
}

/// Marks `dropped` slices as no longer referenced by the engine and removes
/// every finished, unreferenced, unstaged slice with no external `Arc` holders
/// so the caller can return its storage to `SlicePool` after dropping `state`.
fn retire_slices<I>(
    slices: &mut HashMap<u64, Slice<I>>,
    dropped: Vec<SliceKey>,
    staged_slices: &[SliceKey],
    completed: u64,
    scratch: &mut Vec<u64>,
) -> Vec<Arc<I>> {
    for key in dropped {
        if let Some(slice) = slices.get_mut(&key.allocation) {
            slice.engine_ref = false;
        }
    }
    scratch.clear();
    scratch.extend(
        slices
            .iter()
            .filter(|(allocation, slice)| {
                !slice.engine_ref
                    && slice.last_serial <= completed
                    && !staged_slices
                        .iter()
                        .any(|key| key.allocation == **allocation)
                    && Arc::strong_count(&slice.image) == 1
            })
            .map(|(allocation, _)| *allocation),
    );
    let mut retired = Vec::with_capacity(scratch.len());
    for allocation in scratch.drain(..) {
        if let Some(slice) = slices.remove(&allocation) {
            retired.push(slice.image);
        }
    }
    retired
}

/// Sentinel fingerprint marking a damaged sub-region of a cached superset frost
/// whose texels outside the currently sampled subregion are no longer valid.
const DAMAGED_SNAPSHOT_FINGERPRINT: u64 = u64::MAX;

/// Appends poison entries for each `damage` rect overlapping `cached_region`
/// so a subsequent frame cannot reuse stale texels if the material later
/// moves into the damaged area after damage clears.
fn poison_damaged_snapshot(
    snapshot: &Arc<[DrawnSnap]>,
    damage: &[[i32; 4]],
    cached_region: [i32; 4],
) -> Arc<[DrawnSnap]> {
    let mut next: Option<Vec<DrawnSnap>> = None;
    for &rect in damage {
        let clipped = record::pixels_intersect(rect, cached_region);
        if record::pixels_empty(clipped) {
            continue;
        }
        let current = next.as_deref().unwrap_or(snapshot);
        if current.iter().any(|entry| {
            entry.fingerprint == DAMAGED_SNAPSHOT_FINGERPRINT
                && entry.interior.is_none()
                && entry.dim.is_none()
                && record::pixels_contain(entry.bounds, clipped)
        }) {
            continue;
        }
        next.get_or_insert_with(|| snapshot.to_vec())
            .push(DrawnSnap {
                bounds: clipped,
                fingerprint: DAMAGED_SNAPSHOT_FINGERPRINT,
                interior: None,
                dim: None,
                tracked_content: 0,
                tracked: false,
                exterior_corner: 0,
            });
    }
    match next {
        Some(vec) => Arc::from(vec),
        None => Arc::clone(snapshot),
    }
}

/// What a submission waits for on the GLES side.
pub enum ProducerWait {
    None,
    /// Create, flush and export a fence now.
    Fresh,
    /// The last output present's fence.
    Existing(OwnedFd),
}

/// What a client texture resolves to for one frame.
pub enum Client {
    /// The texture has no image: nothing is drawn (a window keeps its frame).
    Missing,
    /// A native window's surfaces, merged into an image of its own.
    Merged {
        placement: Placement,
        merged: MergedClient,
        look: Option<Arc<Lut>>,
    },
    /// `sampled.source` holds the pixels: a DMA-BUF or SHM.
    Image {
        placement: Placement,
        sampled: SampledClient,
        /// The app's look, graded as the client is sampled.
        look: Option<Arc<Lut>>,
        /// Current buffers of covered subsurfaces under this window: not drawn,
        /// still credited as shown.
        unseen: Vec<SampledClient>,
    },
    /// A buffer neither the composer nor GLES can read: not drawn, as the
    /// GLES pass leaves it out, and still counted as shown so the texture
    /// moves on to its next buffer.
    Omitted(SampledClient),
    /// `sampled`'s pixels as GLES grades them, drawn into `image`
    /// (`SceneComposer::converted`).
    Converted {
        placement: Placement,
        sampled: SampledClient,
        image: Arc<Image>,
    },
}

/// How a buffer's own colors, and its app's look when it `has_look`, become
/// the scene's.
fn source_grade(source: &crate::ExternalTextureSource, has_look: bool) -> record::ClientGrade {
    let color = source.color();
    let transform = color
        .as_deref()
        .and_then(|color| color.transform(denial_color::output_color::scene_encoding()));
    let alpha = color
        .as_deref()
        .map_or_else(Default::default, |color| color.alpha);
    record::ClientGrade::from_parts(transform, alpha, has_look)
}

impl Client {
    /// One buffer sampled as it is: the engine's frame damage reports what
    /// a new buffer changed (anything it cannot tell changes whole).
    fn damage_tracked(&self) -> bool {
        matches!(self, Self::Image { .. })
    }

    /// Native Vulkan color grade this client requires when sampled directly.
    /// `Client::Converted` was already graded by GLES.
    fn color_grade(&self) -> record::ClientGrade {
        match self {
            Self::Image { sampled, look, .. } => source_grade(&sampled.source, look.is_some()),
            Self::Merged { look, .. } => record::ClientGrade::from_parts(
                None,
                denial_color::color_space::AlphaMode::PremultipliedElectrical,
                look.is_some(),
            ),
            Self::Missing | Self::Omitted(_) | Self::Converted { .. } => record::ClientGrade::None,
        }
    }

    /// Its colors are changed as it is drawn, which no plane would do.
    fn graded(&self) -> bool {
        !self.color_grade().is_none()
            || matches!(self, Self::Merged { merged, .. }
                if merged.layers.iter().any(|layer| !layer.color_grade().is_none()))
    }

    /// What the client's image holds: equal values, equal pixels.
    fn content(&self) -> u64 {
        let mut content = record::FastHasher::new();
        match self {
            Self::Missing | Self::Omitted(_) => {}
            Self::Image { sampled, look, .. } => {
                sampled.hash_content(&mut content);
                self.color_grade().hash_into(&mut content);
                if let Some(look) = look {
                    content.write_usize(Arc::as_ptr(look) as usize);
                }
            }
            Self::Converted { sampled, .. } => {
                sampled.hash_content(&mut content);
            }
            Self::Merged { merged, look, .. } => {
                for layer in &merged.layers {
                    layer.sampled.hash_content(&mut content);
                    layer.color_grade().hash_into(&mut content);
                    let values = layer.quad.iter().chain(layer.uv.iter().flatten());
                    for value in values.chain(&layer.limits).chain([&layer.opacity]) {
                        content.write_u32(value.to_bits());
                    }
                }
                if let Some(look) = look {
                    content.write_usize(Arc::as_ptr(look) as usize);
                }
            }
        }
        content.finish()
    }

    /// The client's surface declared its pixels opaque through its opaque
    /// region: it hides what lies under it even when its buffer's format
    /// carries alpha.
    fn declared_opaque(&self) -> bool {
        match self {
            Self::Image { sampled, .. } | Self::Converted { sampled, .. } => {
                sampled.source.opaque()
            }
            Self::Missing | Self::Merged { .. } | Self::Omitted(_) => false,
        }
    }
}

/// What the handler resolves while the composer stages a scene. Neither
/// call may take the composer's state, which `stage` holds.
pub trait Resolve {
    /// What texture `texture_id` shows within `bounds`.
    fn client(&mut self, texture_id: i64, bounds: Rect) -> Result<Client, Decline>;
    /// `sampled` copied by GLES into an image the composer samples, for a
    /// buffer the composer could not import or upload; None when GLES
    /// cannot read it either, so the GLES pass leaves it out too.
    fn copy(&mut self, sampled: &SampledClient) -> Result<Option<Arc<Image>>, Decline>;
    /// Optional sub-surface unit damage rects (`[u, v, w, h]` in `[0, 1]`)
    /// for `texture_id` during retained replay. Returning `None` damages the
    /// client's full target bounds.
    fn unit_damage(&self, _texture_id: i64) -> Option<&[[f64; 4]]> {
        None
    }
}

fn merged_layer_content(layer: &MergedLayer) -> u64 {
    let mut content = record::FastHasher::new();
    layer.sampled.hash_content(&mut content);
    layer.color_grade().hash_into(&mut content);
    let values = layer.quad.iter().chain(layer.uv.iter().flatten());
    for value in values.chain(&layer.limits).chain([&layer.opacity]) {
        content.write_u32(value.to_bits());
    }
    content.finish()
}

fn layers_cover_whole(layers: &[(bool, record::Layer)], size: (u32, u32)) -> bool {
    if layers.iter().any(|&(opaque, ref placed)| opaque && placed.fills(size)) {
        return true;
    }
    let (w, h) = (size.0 as f32, size.1 as f32);
    let mut full_opaque = [[0.0f32; 4]; record::DRAW_LAYERS];
    let mut count = 0usize;
    for &(opaque, ref placed) in layers {
        if !opaque || placed.opacity != 1.0 || count >= record::DRAW_LAYERS {
            continue;
        }
        let [a, b, c] = placed.uv;
        let d = [b[0] + c[0] - a[0], b[1] + c[1] - a[1]];
        if ![a, b, c, d]
            .iter()
            .flatten()
            .all(|value| (0.0..=1.0).contains(value))
        {
            continue;
        }
        full_opaque[count] = placed.quad;
        count += 1;
    }
    for i in 0..count {
        for j in (i + 1)..count {
            let (a, b) = (full_opaque[i], full_opaque[j]);
            let vertical = a[0] <= 0.0
                && a[2] >= w
                && b[0] <= 0.0
                && b[2] >= w
                && ((a[1] <= 0.0 && b[3] >= h && b[1] <= a[3])
                    || (b[1] <= 0.0 && a[3] >= h && a[1] <= b[3]));
            let horizontal = a[1] <= 0.0
                && a[3] >= h
                && b[1] <= 0.0
                && b[3] >= h
                && ((a[0] <= 0.0 && b[2] >= w && b[0] <= a[2])
                    || (b[0] <= 0.0 && a[2] >= w && a[0] <= b[2]));
            if vertical || horizontal {
                return true;
            }
        }
    }
    false
}

struct LayeredTrackInput {
    sampled_texture_id: i64,
    grade: record::ClientGrade,
    opaque: bool,
    generation: u64,
    backing: Backing,
    content: u64,
}

struct ResolvedLayers {
    images: Vec<Arc<Image>>,
    layers: Vec<record::Layer>,
    track_inputs: Vec<LayeredTrackInput>,
}

/// What a texture or window entry samples.
struct ResolvedClient {
    /// The client's image; a layered window's lowest layer once `layer`
    /// placed its draw.
    image: Arc<Image>,
    /// The pixels `placement` addresses: the image's, or those of the
    /// window a layered client's layers make.
    size: (u32, u32),
    placement: Placement,
    look: Option<Arc<Lut>>,
    grade: record::ClientGrade,
    /// Its pixels hide what lies under them.
    opaque: bool,
    /// Texture IDs of covered or transparent subsurfaces credited alongside
    /// this client.
    unseen_textures: Vec<i64>,
    /// A native window drawn from its layers: their images, where each lies
    /// in the window (lowest first), and per-layer replay tracking inputs.
    layers: Option<ResolvedLayers>,
}

/// Adds one layer's images to those a layered draw samples in turn: its own
/// and, for one sampled as its planes, its chroma's.
fn push_layer(images: &mut Vec<Arc<Image>>, image: Arc<Image>) {
    let chroma = image.chroma.as_ref().map(|chroma| Arc::clone(&chroma.image));
    images.push(image);
    images.extend(chroma);
}

impl ResolvedClient {
    /// Makes `draw`, which samples the client whole, sample a layered
    /// client's layers: stores the records of its further layers in `draws`,
    /// with the layers' grades in `grades`, and returns their images plus optional retained-replay metadata. None
    /// for a client that is one image.
    fn layer(
        &mut self,
        draw: &mut Draw,
        draws: &mut Vec<Draw>,
        grades: &mut Vec<record::ColorGrade>,
        strip_local: Option<[f32; 4]>,
        target_size: (u32, u32),
    ) -> Result<(Option<Layers>, Option<TrackedClientKind>, Option<LayerRegions>), Decline> {
        let Some(ResolvedLayers {
            images,
            layers,
            track_inputs,
        }) = self.layers.take()
        else {
            return Ok((None, None, None));
        };
        let strip = match (&self.placement.strip, strip_local) {
            (Some(strip), Some(local)) => Some((local, [strip.texel[0] + 0.5, strip.texel[1] + 0.5])),
            (Some(_), None) => return Err("layered strip transform"),
            (None, _) => None,
        };
        let total_layers = layers.len();
        let mut layer_bounds = Vec::with_capacity(total_layers);
        for placed in &layers {
            layer_bounds.push(draw.layer_target_bounds(target_size, self.size, placed.quad, strip));
        }
        let mut slots = Vec::with_capacity(record::DRAW_LAYERS);
        for (image, layer) in images.iter().zip(&layers) {
            slots.push(*layer);
            if image.chroma.is_some() {
                slots.push(layer.chroma(image.size));
            }
        }
        let (mut further, kept_slots) =
            record::layered(draw, self.size, &slots, strip).ok_or("layered window")?;
        let mut kept_slots = kept_slots.into_iter();
        let mut kept = [false; record::DRAW_LAYERS];
        let mut tracked_layers = Vec::with_capacity(total_layers);
        let mut kept_images = Vec::with_capacity(slots.len());
        let mut regions = LayerRegions::default();
        for (index, (((image, placed), track), target_bounds)) in images
            .into_iter()
            .zip(layers)
            .zip(track_inputs)
            .zip(layer_bounds)
            .enumerate()
        {
            let is_kept = kept_slots.next().unwrap_or(false);
            // The chroma lies where the luma does.
            if image.chroma.is_some() && kept_slots.next() != Some(is_kept) {
                return Err("layered chroma");
            }
            if !is_kept {
                continue;
            }
            kept[index] = true;
            if (regions.count as usize) < record::DRAW_LAYERS {
                regions.items[regions.count as usize] = LayerRegion {
                    bounds: target_bounds,
                    content: track.content,
                };
                regions.count += 1;
            }
            record::grade_layer(&mut further, kept_images.len(), track.grade, grades);
            let planes = image.chroma.as_ref().map(|chroma| chroma.matrix);
            if let Some(matrix) = planes {
                record::chroma_layer(&mut further, kept_images.len() + 1, matrix);
            }
            tracked_layers.push(TrackedLayerSpec {
                sampled_texture_id: track.sampled_texture_id,
                quad: placed.quad,
                uv: placed.uv,
                limits: placed.limits,
                opacity: placed.opacity,
                grade: track.grade,
                size: image.size,
                target_bounds,
                opaque: track.opaque,
                ycbcr: image.ycbcr.is_some(),
                planes,
                generation: track.generation,
                backing: track.backing,
            });
            push_layer(&mut kept_images, image);
        }
        let mut kept_iter = kept_images.into_iter();
        // The placeholder stands in, with no opacity, for layers the window
        // does not have, or for all of them when none shows. Never the lowest
        // layer: a YCbCr one would ask for its sampler in every binding.
        let stand_in = Arc::clone(&self.image);
        if let Some(lowest) = kept_iter.next() {
            self.image = lowest;
        }
        let images: [Arc<Image>; device::LAYERS] =
            std::array::from_fn(|_| kept_iter.next().unwrap_or_else(|| Arc::clone(&stand_in)));
        draw.set_layers(draws.len() as u32);
        draws.extend(further);
        let tracked = (!tracked_layers.is_empty()).then_some(TrackedClientKind::Layered {
            total_layers,
            kept,
            layers: tracked_layers,
        });
        Ok((
            Some(Arc::new(images)),
            tracked,
            (regions.count > 0).then_some(regions),
        ))
    }
}

/// Whether every sampled RGB layer of `draw` maps one buffer texel to one
/// target pixel on `target_size`. Used to gate `Sampling::Nearest` so windows
/// scaled by an ancestor `TransformLayer` (such as recents cards or launch
/// animations under `PosedWindow`) automatically fall back to linear filtering
/// without requiring a Flutter repaint.
fn draw_unit_texel_scale(
    draw: &Draw,
    draws: &[Draw],
    image: &Image,
    layers: Option<&[Arc<Image>; device::LAYERS]>,
    target_size: (u32, u32),
) -> bool {
    let Some(further_images) = layers else {
        return image.ycbcr.is_some() || draw.unit_texel_scale(image.size, target_size);
    };
    let rgb_size = |img: &Image| img.ycbcr.is_none().then_some(img.size);
    let layer_sizes = [
        rgb_size(image),
        rgb_size(&further_images[0]),
        rgb_size(&further_images[1]),
        rgb_size(&further_images[2]),
    ];
    draw.layered_unit_texel_scale(draws, layer_sizes, target_size)
}

impl MergedClient {
    /// One draw can sample the layers themselves: they are few enough, one
    /// that `gpu` samples as its planes counting twice, each lies in the
    /// window as a rectangle of its buffer, and `placement` shows the
    /// window's image whole, with or without an inset backing strip.
    fn layerable(&self, gpu: &Gpu, placement: &Placement) -> bool {
        let whole = [0.0, 0.0, self.size.0 as f32, self.size.1 as f32];
        let slots = |layer: &MergedLayer| match &layer.sampled.source {
            crate::ExternalTextureSource::Dmabuf { dmabuf, .. } => {
                1 + usize::from(gpu.samples_planes(dmabuf))
            }
            crate::ExternalTextureSource::Shm(_) => 1,
        };
        placement.source == whole
            && self.layers.len() <= record::DRAW_LAYERS
            && self.layers.iter().map(slots).sum::<usize>() <= record::DRAW_LAYERS
            && self.layers.iter().all(|layer| {
                record::Layer {
                    quad: layer.quad,
                    uv: layer.uv,
                    limits: layer.limits,
                    opacity: layer.opacity,
                }
                .bounded()
            })
    }
}

/// A native window whose layers the composer merges, as the GLES pass
/// does: each layer's client drawn into the window's `size` image.
pub struct MergedClient {
    pub texture_id: i64,
    /// The window's app, for the copy warning.
    pub app: Option<Arc<str>>,
    pub size: (u32, u32),
    pub layers: Vec<MergedLayer>,
    /// Current buffers of layers outside the image: not drawn, still shown.
    pub unseen: Vec<SampledClient>,
}

/// One merged layer: its client, the image pixels it covers (`quad`), its
/// normalized texture coordinates at the quad's upper left, upper right
/// and lower left corners, the texel limits it samples within and its
/// opacity.
pub struct MergedLayer {
    pub sampled: SampledClient,
    pub quad: [f32; 4],
    pub uv: [[f32; 2]; 3],
    pub limits: [f32; 4],
    pub opacity: f32,
    /// What changed between the client's recent buffers.
    pub history: crate::DamageHistory,
}

impl MergedLayer {
    /// The grade of the layer's own colors; the window's look follows it.
    fn color_grade(&self) -> record::ClientGrade {
        source_grade(&self.sampled.source, false)
    }

    /// The image pixels that show `rects` of the client's buffer, as bounds
    /// `[left, top, right, bottom]` one pixel wider, for filtering, and
    /// within the quad; None when the mapping is degenerate.
    fn shown(&self, rects: &[[i32; 4]]) -> Option<[f64; 4]> {
        let (width, height) = self.sampled.source.pixel_size();
        let [upper_left, upper_right, lower_left] =
            self.uv.map(|[u, v]| [f64::from(u), f64::from(v)]);
        // The quad's corners sample these points: solve a point's position
        // along the quad's two edges from its texture coordinates.
        let across = [
            upper_right[0] - upper_left[0],
            upper_right[1] - upper_left[1],
        ];
        let down = [lower_left[0] - upper_left[0], lower_left[1] - upper_left[1]];
        let determinant = across[0] * down[1] - across[1] * down[0];
        if determinant.abs() < 1e-12 || width == 0 || height == 0 {
            return None;
        }
        let [left, top, right, bottom] = self.quad.map(f64::from);
        let position = |x: f64, y: f64| {
            let point = [
                x / f64::from(width) - upper_left[0],
                y / f64::from(height) - upper_left[1],
            ];
            let s = (point[0] * down[1] - point[1] * down[0]) / determinant;
            let t = (across[0] * point[1] - across[1] * point[0]) / determinant;
            [left + s * (right - left), top + t * (bottom - top)]
        };
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for &[x, y, w, h] in rects {
            let (x, y, w, h) = (f64::from(x), f64::from(y), f64::from(w), f64::from(h));
            for [px, py] in [
                position(x, y),
                position(x + w, y),
                position(x, y + h),
                position(x + w, y + h),
            ] {
                bounds = [
                    bounds[0].min(px),
                    bounds[1].min(py),
                    bounds[2].max(px),
                    bounds[3].max(py),
                ];
            }
        }
        Some([
            (bounds[0] - 1.0).max(left.min(right)),
            (bounds[1] - 1.0).max(top.min(bottom)),
            (bounds[2] + 1.0).min(left.max(right)),
            (bounds[3] + 1.0).min(top.max(bottom)),
        ])
    }
}

/// The storage a client's pixels live in, without keeping it.
#[derive(Clone, PartialEq)]
enum Backing {
    Dmabuf(smithay::backend::allocator::dmabuf::WeakDmabuf),
    Shm(crate::ShmPixelsId),
}

/// What a merged image shows of one layer: its client's storage and
/// generation (revisions count per kind of buffer), and where it lands.
#[derive(Clone, PartialEq)]
struct MergeKey {
    texture_id: i64,
    backing: Backing,
    generation: u64,
    quad: [f32; 4],
    uv: [[f32; 2]; 3],
    limits: [f32; 4],
    opacity: f32,
}

impl Backing {
    fn of(source: &crate::ExternalTextureSource) -> Self {
        match source {
            crate::ExternalTextureSource::Dmabuf { dmabuf, .. } => Self::Dmabuf(dmabuf.weak()),
            crate::ExternalTextureSource::Shm(frame) => Self::Shm(frame.pixels_id()),
        }
    }
}

impl MergeKey {
    fn new(layer: &MergedLayer) -> Self {
        Self {
            texture_id: layer.sampled.texture_id,
            backing: Backing::of(&layer.sampled.source),
            generation: layer.sampled.generation,
            quad: layer.quad,
            uv: layer.uv,
            limits: layer.limits,
            opacity: layer.opacity,
        }
    }
}

/// Why a frame stays with the engine.
pub type Decline = &'static str;

/// A client buffer as the composer reads it.
enum Resolved {
    /// Imported or uploaded.
    Read(Arc<Image>),
    /// Copied by GLES (`Resolve::copy`).
    Copied(Arc<Image>),
    /// Neither the composer nor GLES can read it.
    Unreadable,
}

/// Merged native window images the composer keeps, as the GLES pool's
/// budget.
const MERGED_BYTES: u64 = 512 << 20;

fn image_bytes((width, height): (u32, u32)) -> u64 {
    u64::from(width) * u64::from(height) * 4
}

/// The pixels of a merged image that change from the layers it `held` to
/// `keys`, `[x, y, width, height]`: None when the whole image is drawn
/// again, Some(None) when nothing that shows changed.
fn changed_area(
    held: &[MergeKey],
    keys: &[MergeKey],
    layers: &[MergedLayer],
    (width, height): (u32, u32),
) -> Option<Option<[u32; 4]>> {
    if held.len() != keys.len() {
        return None;
    }
    let mut bounds: Option<[f64; 4]> = None;
    for ((held, key), layer) in held.iter().zip(keys).zip(layers) {
        if held == key {
            continue;
        }
        // Only a new buffer in the same place, both DMA-BUFs: their
        // generations name one history.
        let same_place = held.texture_id == key.texture_id
            && held.quad == key.quad
            && held.uv == key.uv
            && held.limits == key.limits
            && held.opacity == key.opacity
            && matches!(
                (&held.backing, &key.backing),
                (Backing::Dmabuf(_), Backing::Dmabuf(_))
            );
        if !same_place {
            return None;
        }
        let rects = layer.history.between(held.generation, key.generation)?;
        if rects.is_empty() {
            continue;
        }
        let [left, top, right, bottom] = layer.shown(&rects)?;
        if right <= left || bottom <= top {
            continue;
        }
        bounds = Some(match bounds {
            None => [left, top, right, bottom],
            Some(b) => [
                b[0].min(left),
                b[1].min(top),
                b[2].max(right),
                b[3].max(bottom),
            ],
        });
    }
    let Some([left, top, right, bottom]) = bounds else {
        return Some(None);
    };
    let left = left.floor().clamp(0.0, f64::from(width)) as u32;
    let top = top.floor().clamp(0.0, f64::from(height)) as u32;
    let right = right.ceil().clamp(0.0, f64::from(width)) as u32;
    let bottom = bottom.ceil().clamp(0.0, f64::from(height)) as u32;
    if right <= left || bottom <= top {
        return Some(None);
    }
    Some(Some([left, top, right - left, bottom - top]))
}

/// Declines a scene whose texture shows other pixels than where it was
/// drawn before in it: draws share one image per texture, and the handler
/// credits each staged generation as sampled.
fn resolved_once(staged: &Staged, sampled: &SampledClient) -> Result<(), Decline> {
    let changed = staged
        .clients
        .iter()
        .chain(&staged.credits)
        .chain(&staged.omitted)
        .any(|seen| {
            seen.texture_id == sampled.texture_id && !seen.source.same_generation(&sampled.source)
        });
    if changed {
        return Err("texture changed while staging");
    }
    Ok(())
}

impl SceneComposer {
    /// The image showing a client's pixels: its DMA-BUF imported, or its
    /// SHM pixels copied into an image of the texture's own (queued in
    /// `uploads` unless the image holds them already). A YCbCr buffer's
    /// image samples through its conversion; for a layered draw, `planes`,
    /// one without a conversion samples as its planes.
    fn client_image(
        &self,
        state: &mut State,
        view_id: i64,
        uploads: &mut Vec<Upload>,
        sampled: &SampledClient,
        planes: bool,
        resolve: &mut dyn Resolve,
    ) -> Result<Resolved, Decline> {
        let dmabuf = match &sampled.source {
            crate::ExternalTextureSource::Dmabuf { dmabuf, .. } => dmabuf,
            crate::ExternalTextureSource::Shm(frame) => {
                return match self.shm_image(
                    &mut state.uploads,
                    state.serial,
                    uploads,
                    sampled.texture_id,
                    frame,
                ) {
                    Ok(image) => Ok(Resolved::Read(image)),
                    Err(_) => Self::copied(resolve, sampled),
                };
            }
        };
        let weak = dmabuf.weak();
        if let Some(import) = state.clients.get(&weak) {
            if import.image.chroma.is_some() && !planes {
                return Self::copied(resolve, sampled);
            }
            return Ok(Resolved::Read(Arc::clone(&import.image)));
        }
        // A buffer keeps the matrix of its first import.
        let matrix = sampled.source.color().and_then(|color| color.ycbcr);
        let imported = if planes && self.gpu.samples_planes(dmabuf) {
            self.gpu.import_planes(dmabuf, matrix)
        } else {
            self.gpu.import(dmabuf, Usage::Sampled, matrix)
        };
        let image = match imported {
            Ok(image) => image,
            Err(error) => {
                tracing::debug!(%error, "client buffer copied by GLES for Stagecraft");
                return Self::copied(resolve, sampled);
            }
        };
        let last_view_serial = state.view_serials.get(&view_id).copied().unwrap_or(0);
        state.clients.insert(
            weak,
            ClientImport {
                image: Arc::clone(&image),
                view_id,
                last_view_serial,
            },
        );
        Ok(Resolved::Read(image))
    }

    fn copied(resolve: &mut dyn Resolve, sampled: &SampledClient) -> Result<Resolved, Decline> {
        Ok(match resolve.copy(sampled)? {
            Some(image) => Resolved::Copied(image),
            None => Resolved::Unreadable,
        })
    }

    fn shm_image(
        &self,
        shm_uploads: &mut HashMap<i64, ShmImport>,
        serial: u64,
        uploads: &mut Vec<Upload>,
        texture_id: i64,
        frame: &crate::ShmTextureFrame,
    ) -> Result<Arc<Image>, Decline> {
        let size = (frame.width(), frame.height());
        let format = frame.format();
        if shm_uploads.get(&texture_id).is_none_or(|import| {
            import.image.size != size || !import.image.matches_shm_format(format)
        }) {
            let image = self
                .gpu
                .upload_image_with_format(size, format)
                .map_err(|error| {
                    tracing::warn!(%error, "SHM client stays on GLES composition");
                    "SHM image"
                })?;
            shm_uploads.insert(
                texture_id,
                ShmImport {
                    image,
                    pixels: None,
                    last_serial: serial,
                },
            );
        }
        let import = &shm_uploads[&texture_id];
        let image = Arc::clone(&import.image);
        // One copy per image and frame: a texture drawn twice shows the
        // first pixels it resolved to.
        let queued = uploads
            .iter()
            .any(|upload| Arc::ptr_eq(&upload.image, &image));
        if !queued
            && !import
                .pixels
                .as_ref()
                .is_some_and(|pixels| pixels.names(frame))
        {
            uploads.push(Upload {
                image: Arc::clone(&image),
                frame: frame.clone(),
                fresh: import.pixels.is_none(),
            });
        }
        Ok(image)
    }

    /// What a texture or window entry samples, with where it lands and its
    /// look; None when the texture has no image. Credits what the frame
    /// shows to `staged`.
    fn resolved_image(
        &self,
        state: &mut State,
        staged: &mut Staged,
        merge_keys: &mut Vec<MergeKey>,
        client: Client,
        allow_layered: bool,
        resolve: &mut dyn Resolve,
    ) -> Result<Option<ResolvedClient>, Decline> {
        let declared_opaque = client.declared_opaque();
        let grade = client.color_grade();
        let whole = |image: Arc<Image>, placement, look, grade, unseen_textures| {
            Some(ResolvedClient {
                size: image.size,
                opaque: image.opaque || declared_opaque,
                image,
                placement,
                look,
                grade,
                unseen_textures,
                layers: None,
            })
        };
        match client {
            Client::Missing => Ok(None),
            Client::Image {
                placement,
                sampled,
                look,
                unseen,
            } => {
                resolved_once(staged, &sampled)?;
                for hidden in &unseen {
                    resolved_once(staged, hidden)?;
                }
                match self.client_image(
                    state,
                    staged.view_id,
                    &mut staged.uploads,
                    &sampled,
                    false,
                    resolve,
                )? {
                    Resolved::Read(image) => {
                        let unseen_textures = unseen.iter().map(|c| c.texture_id).collect();
                        staged.clients.push(sampled);
                        staged.credits.extend(unseen);
                        Ok(whole(image, placement, look, grade, unseen_textures))
                    }
                    // GLES read it; the pool holds the buffer until a
                    // present follows that read.
                    Resolved::Copied(image) => {
                        let unseen_textures = unseen.iter().map(|c| c.texture_id).collect();
                        staged.converted += 1;
                        staged.credits.push(sampled);
                        staged.credits.extend(unseen);
                        Ok(whole(image, placement, look, grade, unseen_textures))
                    }
                    Resolved::Unreadable => {
                        staged.omitted.push(sampled);
                        staged.credits.extend(unseen);
                        Ok(None)
                    }
                }
            }
            Client::Omitted(sampled) => {
                resolved_once(staged, &sampled)?;
                staged.omitted.push(sampled);
                Ok(None)
            }
            Client::Converted {
                placement,
                sampled,
                image,
            } => {
                resolved_once(staged, &sampled)?;
                staged.converted += 1;
                staged.credits.push(sampled);
                Ok(whole(
                    image,
                    placement,
                    None,
                    record::ClientGrade::None,
                    Vec::new(),
                ))
            }
            Client::Merged {
                placement,
                merged,
                look,
            } => {
                if allow_layered && self.gpu.layered() && merged.layerable(&self.gpu, &placement) {
                    return self
                        .layered_client(state, staged, merged, placement, look, grade, resolve)
                        .map(Some);
                }
                let image = self.merged_image(state, staged, merge_keys, merged, resolve)?;
                Ok(whole(image, placement, look, grade, Vec::new()))
            }
        }
    }

    /// Resolves one native window layer's buffer, crediting it to `staged`,
    /// and returns `(image, opaque)`. `planes` as for `client_image`.
    fn resolve_layer_image(
        &self,
        state: &mut State,
        staged: &mut Staged,
        sampled: SampledClient,
        planes: bool,
        resolve: &mut dyn Resolve,
    ) -> Result<(Arc<Image>, bool), Decline> {
        resolved_once(staged, &sampled)?;
        let (image, copied) = match self.client_image(
            state,
            staged.view_id,
            &mut staged.uploads,
            &sampled,
            planes,
            resolve,
        )? {
                Resolved::Read(image) => (image, false),
                Resolved::Copied(image) => (image, true),
                // GLES cannot read it either and leaves the window to its surfaces.
                Resolved::Unreadable => return Err("native window input GLES cannot read"),
            };
        let opaque = image.opaque || sampled.source.opaque();
        if copied {
            staged.converted += 1;
            staged.credits.push(sampled);
        } else {
            staged.clients.push(sampled);
        }
        Ok((image, opaque))
    }

    /// A native window drawn from its layers: each layer's own image, which
    /// one draw samples where a merged image would hold it. Nothing is
    /// copied.
    #[allow(clippy::too_many_arguments)]
    fn layered_client(
        &self,
        state: &mut State,
        staged: &mut Staged,
        merged: MergedClient,
        placement: Placement,
        look: Option<Arc<Lut>>,
        grade: record::ClientGrade,
        resolve: &mut dyn Resolve,
    ) -> Result<ResolvedClient, Decline> {
        // A merged image of the window is not shown again.
        if !staged
            .merged_windows
            .iter()
            .any(|window| window.texture_id == merged.texture_id)
        {
            state.merged.remove(&merged.texture_id);
        }
        static NOTED: std::sync::Once = std::sync::Once::new();
        NOTED.call_once(|| {
            info!(
                window = merged.texture_id,
                app = merged.app.as_deref(),
                layers = merged.layers.len(),
                "native window drawn from its layers, without a merged image"
            );
        });
        let mut images = Vec::with_capacity(merged.layers.len());
        let mut layers = Vec::with_capacity(merged.layers.len());
        let mut track_inputs = Vec::with_capacity(merged.layers.len());
        let mut coverage = Vec::with_capacity(merged.layers.len());
        for layer in merged.layers {
            let layer_content = merged_layer_content(&layer);
            let sampled_texture_id = layer.sampled.texture_id;
            let generation = layer.sampled.generation;
            let backing = Backing::of(&layer.sampled.source);
            let grade = layer.color_grade();
            let (image, layer_opaque) =
                self.resolve_layer_image(state, staged, layer.sampled, true, resolve)?;
            let placed = record::Layer {
                quad: layer.quad,
                uv: layer.uv,
                limits: layer.limits,
                opacity: layer.opacity,
            };
            coverage.push((layer_opaque, placed));
            images.push(image);
            layers.push(placed);
            track_inputs.push(LayeredTrackInput {
                sampled_texture_id,
                grade,
                opaque: layer_opaque,
                generation,
                backing,
                content: layer_content,
            });
        }
        let opaque = layers_cover_whole(&coverage, merged.size);
        for hidden in &merged.unseen {
            resolved_once(staged, hidden)?;
        }
        let unseen_textures = merged.unseen.iter().map(|c| c.texture_id).collect();
        staged.credits.extend(merged.unseen);
        staged.layered += 1;
        Ok(ResolvedClient {
            // What its draw binds follows from the layers it keeps.
            image: Arc::clone(&self.placeholder),
            size: merged.size,
            placement,
            look,
            grade,
            opaque,
            unseen_textures,
            layers: Some(ResolvedLayers {
                images,
                layers,
                track_inputs,
            }),
        })
    }

    /// A native window's merged image: the one a submission drew when its
    /// layers are unchanged, else drawn again before this frame.
    fn merged_image(
        &self,
        state: &mut State,
        staged: &mut Staged,
        keys: &mut Vec<MergeKey>,
        merged: MergedClient,
        resolve: &mut dyn Resolve,
    ) -> Result<Arc<Image>, Decline> {
        // A merged image holds the scene's colors in 8 bits.
        if merged.layers.iter().any(|layer| !layer.color_grade().is_none()) {
            return Err("color conversion");
        }
        keys.clear();
        keys.extend(merged.layers.iter().map(MergeKey::new));
        // Shown twice in one frame: the first resolution stands.
        if let Some(window) = staged
            .merged_windows
            .iter()
            .find(|window| window.texture_id == merged.texture_id)
        {
            let prev_keys = window.keys.as_deref().or_else(|| {
                state
                    .merged
                    .get(&merged.texture_id)
                    .and_then(|(_, held)| held.as_deref())
            });
            if prev_keys != Some(keys.as_slice()) || window.image.size != merged.size {
                return Err("texture changed while staging");
            }
            return Ok(Arc::clone(&window.image));
        }
        let cached = state
            .merged
            .get(&merged.texture_id)
            .filter(|(image, _)| image.size == merged.size);
        let (reused, area) = match cached {
            Some((image, Some(held))) if held.as_slice() == keys.as_slice() => {
                (Some((Arc::clone(image), false)), None)
            }
            Some((image, Some(held))) => match changed_area(held, keys, &merged.layers, image.size)
            {
                Some(None) => (Some((Arc::clone(image), true)), None),
                other => (None, other.flatten()),
            },
            _ => (None, None),
        };
        if let Some((image, drawn)) = reused {
            staged
                .credits
                .extend(merged.layers.into_iter().map(|layer| layer.sampled));
            staged.credits.extend(merged.unseen);
            staged.merges_reused += 1;
            staged.merged_windows.push(MergedWindow {
                texture_id: merged.texture_id,
                keys: drawn.then(|| keys.clone()),
                image: Arc::clone(&image),
                drawn,
            });
            return Ok(image);
        }
        let image = match cached {
            Some((image, _)) => Arc::clone(image),
            None => {
                // Merged images in the cache, the one this replaces aside.
                let held: u64 = state
                    .merged
                    .iter()
                    .filter(|(texture_id, _)| **texture_id != merged.texture_id)
                    .map(|(_, (image, _))| image_bytes(image.size))
                    .sum();
                if held + image_bytes(merged.size) > MERGED_BYTES {
                    return Err("merged window memory");
                }
                self.gpu.merge_image(merged.size).map_err(|error| {
                    tracing::warn!(%error, "native window stays on GLES composition");
                    "merged window image"
                })?
            }
        };
        crate::native_window::warn_window_copied(
            merged.texture_id,
            merged.app.as_deref(),
            merged.layers.len(),
            merged.size,
            "Stagecraft",
        );
        let mut batches: Vec<Batch> = Vec::with_capacity(merged.layers.len());
        for layer in merged.layers {
            let (input, _) = self.resolve_layer_image(state, staged, layer.sampled, false, resolve)?;
            let draw = record::merged_layer(
                merged.size,
                layer.quad,
                layer.uv,
                layer.limits,
                layer.opacity,
            )
            .ok_or("merged layer")?;
            let index = staged.draws.len() as u32;
            staged.draws.push(draw);
            match batches.last_mut() {
                Some(last) if Arc::ptr_eq(&last.image, &input) => last.count += 1,
                _ => batches.push(Batch {
                    image: input,
                    look: Arc::clone(&self.no_look),
                    nearest: false,
                    first: index,
                    count: 1,
                    content: 0,
                    damage_tracked: false,
                    layers: None,
                }),
            }
        }
        staged.credits.extend(merged.unseen);
        staged.merges.push(Merge {
            image: Arc::clone(&image),
            batches,
            area,
        });
        // The cache takes the image once a submission drew it.
        staged.merged_windows.push(MergedWindow {
            texture_id: merged.texture_id,
            keys: Some(keys.clone()),
            image: Arc::clone(&image),
            drawn: true,
        });
        Ok(image)
    }

    /// The image for a client's look; the stand-in for none. New looks are
    /// allocated without blocking and uploaded inside this frame's command
    /// buffer (`staged.look_uploads`), then committed to `state.looks` once
    /// the submission succeeds.
    fn look_image(
        &self,
        state: &State,
        staged: &mut Staged,
        look: Option<&Arc<Lut>>,
    ) -> Result<Arc<Image>, Decline> {
        self.look_image_in(&state.looks, staged, look)
    }

    fn look_image_in(
        &self,
        looks: &[(Weak<Lut>, Arc<Image>)],
        staged: &mut Staged,
        look: Option<&Arc<Lut>>,
    ) -> Result<Arc<Image>, Decline> {
        let Some(look) = look else {
            return Ok(Arc::clone(&self.no_look));
        };
        if let Some((_, image)) = looks
            .iter()
            .chain(staged.pending_looks.iter())
            .find(|(held, _)| std::ptr::eq(held.as_ptr(), Arc::as_ptr(look)))
        {
            return Ok(Arc::clone(image));
        }
        let size = u32::try_from(look.size).map_err(|_| "app look size")?;
        let (image, upload) = self
            .gpu
            .look_image_staged(size, &look.texels)
            .map_err(|error| {
                tracing::warn!(%error, "app look stays on GLES composition");
                "app look upload"
            })?;
        staged.look_uploads.push(upload);
        staged
            .pending_looks
            .push((Arc::downgrade(look), Arc::clone(&image)));
        Ok(image)
    }

    /// Borrows the engine's scene zero-copy and builds its draws. `resolve`
    /// gives each texture's image as the engine would paint it; `copyable`
    /// says whether materials can copy from the view's output buffers. On
    /// success the frame waits for its view's root present.
    pub fn stage(
        &self,
        source: SceneSource<'_>,
        (width, height): (u32, u32),
        copyable: bool,
        resolve: &mut dyn Resolve,
    ) -> Result<(), Decline> {
        let mut state = lock(&self.state);
        if state.broken || source.ticket() != state.ticket {
            return Err("stale ticket");
        }
        let ticket = source.ticket();
        let mut scene_scratch = std::mem::take(&mut state.scratch);
        let mut staged = state.staged_scratch.take().unwrap_or_default();
        let mut stage_scratch = std::mem::take(&mut state.stage_scratch);
        // Looks that are gone; frames in flight keep their images.
        state.looks.retain(|(look, _)| look.strong_count() > 0);
        let result = (|| {
            let scene = source
                .borrow(&mut scene_scratch)
                .ok_or("scene Stagecraft cannot describe")?;
            let output_from_scene = scene.output_from_scene();
            let ndc_from_target = record::ndc_from_target(width, height);
            let ndc_from_scene = ndc_from_target.then(&output_from_scene);
            let scene_from_target = output_from_scene.inverse().ok_or("output transform")?;
            let scene_from_target_rows = record::rows(&scene_from_target);
            let [direct_ndc0, direct_ndc1, _] = record::rows(&ndc_from_scene);
            staged.clear();
            staged.view_id = scene.view_id();
            staged.output_from_scene = output_from_scene;
            staged.scene_revision = scene.revision();
            staged
                .draws
                .reserve(scene.entry_count() + scene.total_blits());
            staged.edges.extend_from_slice(scene.path_edges());
            staged.direct_ndc = [direct_ndc0, direct_ndc1];
            staged.slices_rewritten = scene.rewritten().len() as u32;
            let observing =
                denial_core::environment::planes() != denial_core::environment::Planes::Off;
            let mut observer = plane_candidates::Observer::default();
            let push = |staged: &mut Staged,
                        draw: Draw,
                        image: &Arc<Image>,
                        layers: Option<Layers>,
                        content: u64,
                        damage_tracked: bool,
                        look: &Arc<Image>,
                        nearest: bool| {
                let index = staged.draws.len() as u32;
                staged.draws.push(draw);
                if let Some(Step::Draws(last)) = staged.steps.last_mut()
                    && Arc::ptr_eq(&last.image, image)
                    && device::same_layers(&last.layers, &layers)
                    && last.content == content
                    && last.damage_tracked == damage_tracked
                    && Arc::ptr_eq(&last.look, look)
                    && last.nearest == nearest
                    && last.first + last.count == index
                {
                    last.count += 1;
                    return;
                }
                staged.steps.push(Step::Draws(Batch {
                    image: Arc::clone(image),
                    look: Arc::clone(look),
                    nearest,
                    first: index,
                    count: 1,
                    content,
                    damage_tracked,
                    layers,
                }));
            };
            // Each entry's clips, reduced to what the shaders evaluate and
            // stored once in the frame's clip buffer; consecutive entries
            // with the same clips share them.
            let screen = record::screen_in_scene(&output_from_scene, (width, height));
            // A 64th of a pixel: far below what an edge's coverage shows.
            let slack = screen.map_or(0.0, |screen| {
                (screen[2] - screen[0]) / width.max(1) as f32 / 64.0
            });
            {
                let StageScratch {
                    reduced,
                    open,
                    strip_clips,
                    merge_keys,
                    direct: direct_scratch,
                    ..
                } = &mut stage_scratch;
                reduced.clear();
                open.clear();
                let scene_clips = scene.clips();
                let mut last_clips = ClipSpan::default();
                let mut reduce = |range: std::ops::Range<usize>, records: &mut Vec<ClipRecord>| {
                    record::reduce_clips(&scene_clips[range], screen, slack, reduced);
                    last_clips = record::intern_clips(reduced, last_clips, records);
                    last_clips
                };
                for entry in scene.entries() {
                match entry {
                    BorrowedSceneEntry::Slice {
                        key,
                        bottom_up,
                        storage_width,
                        storage_height,
                        linear,
                        opacity,
                        blits,
                    } => {
                        let slice = state.slices.get(&key.allocation).ok_or("unknown slice")?;
                        if slice.image.size != (storage_width, storage_height) {
                            return Err("slice storage size");
                        }
                        let image = Arc::clone(&slice.image);
                        let content = slice_content(&key);
                        staged.slices.push(key);
                        for blit in blits {
                            let mut draw =
                                record::slice_blit(blit, image.size, bottom_up, &ndc_from_target);
                            record::fade(&mut draw, opacity);
                            if let Some(&(clips, opacity)) = open.last() {
                                record::inside_material(
                                    &mut draw,
                                    clips,
                                    opacity,
                                    &scene_from_target,
                                );
                            }
                            push(
                                &mut staged,
                                draw,
                                &image,
                                None,
                                content,
                                false,
                                &self.no_look,
                                !linear,
                            );
                        }
                    }
                    BorrowedSceneEntry::Direct(direct) => {
                        self.stage_direct(
                            direct,
                            &mut staged,
                            direct_scratch,
                            open.last().copied(),
                        )?;
                    }
                    BorrowedSceneEntry::Texture {
                        texture_id,
                        bounds,
                        local,
                    } => {
                        let clips = reduce(local.clips.clone(), &mut staged.clips);
                        let client = resolve.client(texture_id, *bounds)?;
                        if matches!(client, Client::Missing)
                            && !staged
                                .missing_textures
                                .iter()
                                .any(|&(id, _)| id == texture_id)
                        {
                            staged.missing_textures.push((texture_id, *bounds));
                        }
                        let image_spec = match &client {
                            Client::Image { sampled, look, .. } => Some((
                                sampled.texture_id,
                                sampled.generation,
                                Backing::of(&sampled.source),
                                look.as_ref().map(Arc::downgrade),
                            )),
                            _ => None,
                        };
                        let content = client.content();
                        let tracked = client.damage_tracked();
                        let plane = (observing && !client.graded())
                            .then(|| plane_candidates::source(&client))
                            .flatten();
                        let prev_converted = staged.converted;
                        let Some(mut client) = self.resolved_image(
                            &mut state,
                            &mut staged,
                            merge_keys,
                            client,
                            true,
                            resolve,
                        )?
                        else {
                            continue;
                        };
                        let opaque = client.opaque;
                        let client_size = client.size;
                        let client_placement = client.placement;
                        let client_grade = client.grade;
                        let client_look_weak = client.look.as_ref().map(Arc::downgrade);
                        let look_image =
                            self.look_image(&state, &mut staged, client.look.as_ref())?;
                        let mut draw = record::texture(
                            local,
                            clips,
                            &ndc_from_scene,
                            &client.placement,
                            client.size,
                        )
                        .ok_or("texture transform")?
                        .with_grade(client.grade, &mut staged.grades);
                        let strip_local = client_placement.strip.as_ref().map(|strip| {
                            [
                                strip.destination.left,
                                strip.destination.top,
                                strip.destination.right,
                                strip.destination.bottom,
                            ]
                        });
                        let (layers, layered_track, layer_regions) = client.layer(
                            &mut draw,
                            &mut staged.draws,
                            &mut staged.grades,
                            strip_local,
                            (width, height),
                        )?;
                        let unseen_textures = std::mem::take(&mut client.unseen_textures);
                        let image = client.image;
                        let shown_local = [
                            client_placement.destination.left,
                            client_placement.destination.top,
                            client_placement.destination.right,
                            client_placement.destination.bottom,
                        ];
                        let cover = staged.note_cover(&draw, (width, height), || {
                            draw.why_no_cover(opaque, Some(shown_local), strip_local, (width, height))
                        });
                        if let Some(plane) = plane {
                            observer.client(
                                plane,
                                &draw,
                                Some(shown_local),
                                strip_local,
                                true,
                                false,
                                cover,
                                staged.draws.len() as u32,
                                staged.glasses.len() as u32,
                                (width, height),
                            );
                        }
                        // Diagnostic: the first few clips that keep a client over
                        // the whole output from covering it.
                        if staged.full_cover == Some(Some("clipped")) {
                            log_clipped_cover(
                                "texture",
                                texture_id,
                                &scene,
                                local,
                                (width, height),
                                bounds,
                            );
                        }
                        let index = staged.draws.len() as u32;
                        if let Some(regions) = layer_regions {
                            staged.layer_regions.push((index, regions));
                        }
                        staged
                            .client_draws
                            .push((crate::native_window::surface_texture(texture_id), index));
                        if opaque {
                            for cover in draw
                                .opaque(Some(shown_local), strip_local, (width, height))
                                .into_iter()
                                .flatten()
                            {
                                staged.covers.push((index, cover));
                            }
                            if layers.is_none() {
                                draw = draw.with_opaque_client(true);
                            }
                        }
                        if staged.converted == prev_converted {
                            if let Some(kind) = layered_track {
                                staged.tracked_clients.push(TrackedClientSpec {
                                    scene_texture_id: texture_id,
                                    bounds: *bounds,
                                    scene_from_texture: local.scene_from_local,
                                    target_bounds: draw.bounds((width, height)),
                                    draw_index: index,
                                    size: client_size,
                                    placement: client_placement,
                                    grade: client_grade,
                                    look: client_look_weak,
                                    unseen_textures,
                                    kind,
                                });
                            } else if layers.is_none()
                                && let Some((sampled_texture_id, generation, backing, look)) =
                                    image_spec
                            {
                                staged.tracked_clients.push(TrackedClientSpec {
                                    scene_texture_id: texture_id,
                                    bounds: *bounds,
                                    scene_from_texture: local.scene_from_local,
                                    target_bounds: draw.bounds((width, height)),
                                    draw_index: index,
                                    size: client_size,
                                    placement: client_placement,
                                    grade: client_grade,
                                    look,
                                    unseen_textures,
                                    kind: TrackedClientKind::Single {
                                        sampled_texture_id,
                                        image_ptr: Arc::as_ptr(&image) as usize,
                                        opaque,
                                        ycbcr: image.ycbcr.is_some(),
                                        generation,
                                        backing,
                                    },
                                });
                            }
                        }
                        let nearest = local.sampling == Sampling::Nearest
                            && draw_unit_texel_scale(
                                &draw,
                                &staged.draws,
                                &image,
                                layers.as_deref(),
                                (width, height),
                            );
                        let tracked = tracked && layers.is_none();
                        push(
                            &mut staged,
                            draw,
                            &image,
                            layers,
                            content,
                            tracked,
                            &look_image,
                            nearest,
                        );
                    }
                    BorrowedSceneEntry::Window {
                        texture_id,
                        texture_bounds,
                        texture_transform,
                        surface_opacity,
                        style,
                        backdrop,
                        local,
                    } => {
                        let clips = reduce(local.clips.clone(), &mut staged.clips);
                        let client = resolve.client(texture_id, *texture_bounds)?;
                        if matches!(client, Client::Missing)
                            && !staged
                                .missing_textures
                                .iter()
                                .any(|&(id, _)| id == texture_id)
                        {
                            staged
                                .missing_textures
                                .push((texture_id, *texture_bounds));
                        }
                        let image_spec = match &client {
                            Client::Image { sampled, look, .. } => Some((
                                sampled.texture_id,
                                sampled.generation,
                                Backing::of(&sampled.source),
                                look.as_ref().map(Arc::downgrade),
                            )),
                            _ => None,
                        };
                        let content = client.content();
                        let tracked = client.damage_tracked();
                        let plane = (observing && !client.graded())
                            .then(|| plane_candidates::source(&client))
                            .flatten();
                        let prev_converted = staged.converted;
                        let allow_layered = match &client {
                            Client::Merged { placement, .. } => {
                                placement.strip.is_none()
                                    || record::window_strip(texture_transform, placement).is_some()
                            }
                            _ => true,
                        };
                        let mut client = self.resolved_image(
                            &mut state,
                            &mut staged,
                            merge_keys,
                            client,
                            allow_layered,
                            resolve,
                        )?;
                        let look = client.as_mut().and_then(|client| client.look.take());
                        let look_weak = look.as_ref().map(Arc::downgrade);
                        let grade = client
                            .as_ref()
                            .map_or(record::ClientGrade::None, |client| client.grade);
                        let client_size = client.as_ref().map(|client| client.size);
                        let look_image = self.look_image(&state, &mut staged, look.as_ref())?;
                        let mut draw = record::window(
                            local,
                            clips,
                            &ndc_from_scene,
                            style,
                            texture_transform,
                            surface_opacity,
                            client
                                .as_ref()
                                .map(|client| (&client.placement, client.size)),
                        )
                        .ok_or("window transform")?
                        .with_grade(grade, &mut staged.grades);
                        let strip_local = client.as_ref().and_then(|client| {
                            record::window_strip(texture_transform, &client.placement)
                        });
                        let (layers, layered_track, layer_regions) = match &mut client {
                            Some(client) => client.layer(
                                &mut draw,
                                &mut staged.draws,
                                &mut staged.grades,
                                strip_local,
                                (width, height),
                            )?,
                            None => (None, None, None),
                        };
                        let unseen_textures = client
                            .as_mut()
                            .map_or_else(Vec::new, |client| std::mem::take(&mut client.unseen_textures));
                        let opaque = client.as_ref().is_some_and(|client| client.opaque);
                        let image = client.map(|client| (client.image, client.placement));
                        // A frame without a surface samples nothing; the
                        // previous image or the placeholder keeps the
                        // descriptor valid.
                        let bound = match &image {
                            Some((image, _)) => Arc::clone(image),
                            None => match staged.steps.last() {
                                Some(Step::Draws(batch)) => Arc::clone(&batch.image),
                                _ => Arc::clone(&self.placeholder),
                            },
                        };
                        let nearest = local.sampling == Sampling::Nearest
                            && image.is_some()
                            && draw_unit_texel_scale(
                                &draw,
                                &staged.draws,
                                &bound,
                                layers.as_deref(),
                                (width, height),
                            );
                        let behind = match backdrop {
                            Some(material) => {
                                if !copyable {
                                    return Err("output buffer Stagecraft cannot copy");
                                }
                                record::window_material(
                                    material,
                                    style.material_bounds.as_ref(),
                                    local,
                                    clips,
                                    &output_from_scene,
                                    (width, height),
                                )?
                                .map(|behind| (material, behind))
                            }
                            None => None,
                        };
                        let surface = image.as_ref().and_then(|(_, placement)| {
                            opaque
                                .then(|| record::window_surface(texture_transform, placement))
                                .flatten()
                        });
                        let strip_local = image.as_ref().and_then(|(_, placement)| {
                            record::window_strip(texture_transform, placement)
                        });
                        let opaque_strip = opaque.then_some(strip_local).flatten();
                        // An opaque client (single or layered) covering the
                        // whole window content at full surface_opacity never
                        // enters window_glass.frag's frost branch, so skip the
                        // material and its frost pass.
                        let behind = if surface.is_some_and(|surf| {
                            draw.opaque_covers_window_content(surf, opaque_strip)
                        }) {
                            None
                        } else {
                            behind
                        };
                        let sub_cover_over_material = behind.is_some()
                            && layers.is_some()
                            && plane.as_ref().is_some_and(|p| p.has_sub_cover());
                        let cover =
                            staged.note_cover(&draw, (width, height), || match (&image, &behind) {
                                (None, _) => Some("window without a client image"),
                                (Some(_), Some(_)) if sub_cover_over_material => {
                                    let shown = image.as_ref().and_then(|(_, placement)| {
                                        record::window_surface(texture_transform, placement)
                                    });
                                    draw.why_no_cover(true, shown, strip_local, (width, height))
                                }
                                (Some(_), Some(_)) => Some("window over a material"),
                                (Some(_), None) => draw.why_no_cover(
                                    opaque,
                                    surface,
                                    opaque_strip,
                                    (width, height),
                                ),
                            });
                        if let Some(plane) = plane {
                            let shown = image.as_ref().and_then(|(_, placement)| {
                                record::window_surface(texture_transform, placement)
                            });
                            let [a, b, _, d, e, _, g, h, _] = texture_transform.0;
                            let upright =
                                a > 0.0 && e > 0.0 && b == 0.0 && d == 0.0 && g == 0.0 && h == 0.0;
                            observer.client(
                                plane,
                                &draw,
                                shown,
                                strip_local,
                                upright,
                                sub_cover_over_material,
                                cover,
                                staged.draws.len() as u32,
                                staged.glasses.len() as u32,
                                (width, height),
                            );
                        }
                        // Diagnostic, as for textures.
                        if staged.full_cover == Some(Some("clipped")) {
                            log_clipped_cover(
                                "window",
                                texture_id,
                                &scene,
                                local,
                                (width, height),
                                &style.bounds,
                            );
                        }
                        let draw_index = staged.draws.len() as u32;
                        if let Some(regions) = layer_regions {
                            staged.layer_regions.push((draw_index, regions));
                        }
                        if let Some((img, placement)) = &image {
                            staged.client_draws.push((
                                crate::native_window::surface_texture(texture_id),
                                draw_index,
                            ));
                            if staged.converted == prev_converted
                                && let Some(size) = client_size
                            {
                                if let Some(kind) = layered_track {
                                    staged.tracked_clients.push(TrackedClientSpec {
                                        scene_texture_id: texture_id,
                                        bounds: *texture_bounds,
                                        scene_from_texture: local.scene_from_local.then(texture_transform),
                                        target_bounds: draw.bounds((width, height)),
                                        draw_index,
                                        size,
                                        placement: *placement,
                                        grade,
                                        look: look_weak,
                                        unseen_textures,
                                        kind,
                                    });
                                } else if layers.is_none()
                                    && let Some((sampled_texture_id, generation, backing, look)) =
                                        image_spec
                                {
                                    staged.tracked_clients.push(TrackedClientSpec {
                                        scene_texture_id: texture_id,
                                        bounds: *texture_bounds,
                                        scene_from_texture: local.scene_from_local.then(texture_transform),
                                        target_bounds: draw.bounds((width, height)),
                                        draw_index,
                                        size,
                                        placement: *placement,
                                        grade,
                                        look,
                                        unseen_textures,
                                        kind: TrackedClientKind::Single {
                                            sampled_texture_id,
                                            image_ptr: Arc::as_ptr(img) as usize,
                                            opaque,
                                            ycbcr: img.ycbcr.is_some(),
                                            generation,
                                            backing,
                                        },
                                    });
                                }
                            }
                        }
                        let Some((material, behind)) = behind else {
                            if surface.is_some() {
                                let index = staged.draws.len() as u32;
                                for cover in draw
                                    .opaque(surface, opaque_strip, (width, height))
                                    .into_iter()
                                    .flatten()
                                {
                                    staged.covers.push((index, cover));
                                }
                                if layers.is_none() {
                                    draw = draw.with_opaque_client(true);
                                }
                            }
                            let tracked = tracked && layers.is_none();
                            push(
                                &mut staged,
                                draw,
                                &bound,
                                layers,
                                content,
                                tracked,
                                &look_image,
                                nearest,
                            );
                            continue;
                        };
                        // The window draws itself over its material, in one
                        // draw that samples the client and the frost.
                        let record = staged.glasses.len() as u32;
                        let index = staged.draws.len() as u32;
                        staged.draws.push(draw.with_glass(record));
                        staged.push_material(
                            behind,
                            material.backdrop_token,
                            None,
                            None,
                            Some(WindowDraw {
                                draw: index,
                                image: bound,
                                look: look_image,
                                nearest,
                                content,
                                layers,
                                opaque_surface: surface,
                            }),
                        );
                    }
                    BorrowedSceneEntry::MaterialBegin { material, local } => {
                        if !copyable {
                            return Err("output buffer Stagecraft cannot copy");
                        }
                        // Backdrop layers have no content clip (window
                        // materials do, and the engine keeps those).
                        if material.content_clip.is_some() {
                            return Err("material content clip");
                        }
                        // `src` is drawn as source-over: the layer is opaque
                        // where the material draws. `dst` with a `BackdropGroup`
                        // is a frost-only group anchor that draws no pixels.
                        let is_anchor = material.blend_mode == BLEND_DST
                            && material.backdrop_group.is_some();
                        if !is_anchor && !matches!(material.blend_mode, BLEND_SRC | BLEND_SRC_OVER)
                        {
                            return Err("material blend mode");
                        }
                        let clips = reduce(local.clips.clone(), &mut staged.clips);
                        open.push((clips, local.opacity));
                        // Drop viewport-covering hard clips, containing
                        // axis-aligned clips, and any soft ClipRRect already
                        // enforced by glass's own analytic rounded-box AA for
                        // the material surface itself, keeping the full `clips`
                        // on `open` for child draws.
                        let glass_rrect = material.glass.as_ref().map(|g| (&g.shape, g.radii));
                        let material_clips = strip_containing_clips(
                            clips,
                            &local.scene_from_local,
                            &material.bounds,
                            glass_rrect,
                            &scene_from_target_rows,
                            (width, height),
                            &mut staged.clips,
                            strip_clips,
                        );
                        let Some(mut draw) = record::material(
                            material,
                            local,
                            material_clips,
                            &output_from_scene,
                            (width, height),
                        )?
                        else {
                            continue;
                        };
                        if is_anchor {
                            draw.glass.set_anchor();
                            draw.output = [0; 4];
                        }
                        // Frozen glass samples the slice its frost was copied
                        // into, kept for the frame like the shown slices.
                        let frozen = match &material.frozen {
                            Some(frozen) => {
                                let slice = state
                                    .slices
                                    .get(&frozen.key.allocation)
                                    .ok_or("unknown frozen frost")?;
                                if slice.image.size != frozen.storage_size {
                                    return Err("frozen frost storage size");
                                }
                                staged.slices.push(frozen.key);
                                Some((Arc::clone(&slice.image), slice_content(&frozen.key)))
                            }
                            None => None,
                        };
                        staged.push_material(
                            draw,
                            material.backdrop_token,
                            material.backdrop_group,
                            frozen,
                            None,
                        );
                    }
                    BorrowedSceneEntry::MaterialEnd => {
                        open.pop();
                    }
                }
                }
            }
            cull_with_scratch(&mut staged, (width, height), &mut stage_scratch);
            batch_direct::batch_direct_steps_with_scratch(
                &mut staged,
                self.gpu.bindless_slots() > 0,
                &mut stage_scratch.batch_direct,
            );
            if observing {
                if staged.full_cover.is_none() {
                    plane_candidates::split_leading_fullscreen_steps(&mut staged, (width, height));
                }
                staged.direct = observer.finish(&staged, (width, height));
            }
            if !self.gpu.records_fit(
                staged.draws.len(),
                staged.glasses.len(),
                staged.clips.len(),
                staged.edges.len(),
                staged.shapes.len(),
                staged.grad_stops.len(),
                staged.tex_quads.len(),
                staged.grades.len(),
            ) {
                return Err("records exceed a storage buffer");
            }
            Ok(())
        })();
        stage_scratch.clear_handles();
        state.stage_scratch = stage_scratch;
        state.scratch = scene_scratch;
        match result {
            Ok(()) => {
                if state.full_covers.get(&staged.view_id) != Some(&staged.full_cover) {
                    state.full_covers.insert(staged.view_id, staged.full_cover);
                    match staged.full_cover {
                        Some(None) => info!(
                            view = staged.view_id,
                            "a client covers the whole output: what it hides is not drawn"
                        ),
                        Some(Some(why)) => info!(
                            view = staged.view_id,
                            why, "a client over the whole output is no cover"
                        ),
                        None => info!(view = staged.view_id, "no client over the whole output"),
                    }
                }
                state.remove_retained(staged.view_id);
                if let Some((_, mut displaced)) = state.staged.replace((ticket, staged)) {
                    displaced.clear();
                    state.staged_scratch = Some(displaced);
                }
                Ok(())
            }
            Err(reason) => {
                staged.clear();
                state.staged_scratch = Some(staged);
                Err(reason)
            }
        }
    }

    /// Stages one borrowed `ENTRY_DIRECT` slice into `staged`: wraps borrowed
    /// Impeller images, folds axis-aligned clips on the CPU, splits large
    /// hollow borders / rounded-clip solid sheets / wavy paths into fast-path
    /// interiors plus strips, and emits merged `Shapes` / `TexQuads` steps.
    fn stage_direct(
        &self,
        direct: BorrowedDirectSlice<'_>,
        staged: &mut Staged,
        scratch: &mut DirectScratch,
        mat_open: Option<(ClipSpan, f32)>,
    ) -> Result<(), Decline> {
        let mat_opacity = mat_open.map_or(1.0, |(_, op)| op);
        let edge_base = staged.edges.len() as u32;
        staged.edges.extend_from_slice(direct.edges);

        // Convert slice-local clips into ClipRecords; fold axis-aligned rect
        // clips and interior rrect clips on the CPU so shapes and text quads
        // inside drawers/shades/cards hit zero-SSBO fast paths and off-screen
        // draws are culled immediately.
        let DirectScratch {
            local_clips,
            local_clip_inscribed,
            mat_clip_inscribed,
            scratch_clips,
            wrapped_imgs,
            shape_runs,
            strip_buf,
            tex_runs,
        } = scratch;
        local_clips.clear();
        local_clips.extend(direct.clips.iter().map(|c| {
            match c.kind {
                0 => ClipRecord::rect(c.rect),
                1 => ClipRecord::rrect(
                    c.rect,
                    [c.radii[0], c.radii[1], c.radii[2], c.radii[3]],
                    [c.radii[4], c.radii[5], c.radii[6], c.radii[7]],
                ),
                2 => ClipRecord::oval(c.rect),
                _ => ClipRecord::path_clip_fill(
                    c.rect,
                    edge_base + c.edge_first,
                    c.edge_count,
                    c.even_odd != 0,
                ),
            }
        }));
        local_clip_inscribed.clear();
        local_clip_inscribed.extend(
            local_clips
                .iter()
                .map(|c| c.path_inscribed_scene_rect(&staged.edges, 1.5)),
        );
        mat_clip_inscribed.clear();
        if let Some((m_span, _)) = mat_open {
            let m0 = m_span.first as usize;
            let m1 = (m0 + m_span.count as usize).min(staged.clips.len());
            mat_clip_inscribed.extend(
                staged.clips[m0..m1]
                    .iter()
                    .map(|c| c.path_inscribed_scene_rect(&staged.edges, 1.5)),
            );
        }
        let mut last_kept_span = ClipSpan::default();
        let mut fold_direct_clips = |c_first: u32,
                                     c_count: u32,
                                     quad: &mut [f32; 4],
                                     mut uv_rect: Option<(&mut [f32; 4], bool)>,
                                     staged_clips: &mut Vec<ClipRecord>,
                                     edges: &[[f32; 4]]|
         -> Option<ClipSpan> {
            scratch_clips.clear();
            if let Some((m_span, _)) = mat_open {
                let m0 = m_span.first as usize;
                let m1 = (m0 + m_span.count as usize).min(staged_clips.len());
                if !fold_clip_slice(
                    &staged_clips[m0..m1],
                    edges,
                    Some(mat_clip_inscribed.as_slice()),
                    quad,
                    uv_rect.as_mut().map(|(uv, swap)| (&mut **uv, *swap)),
                    scratch_clips,
                ) {
                    return None;
                }
            }
            let l0 = c_first as usize;
            let l1 = (l0 + c_count as usize).min(local_clips.len());
            if !fold_clip_slice(
                &local_clips[l0..l1],
                edges,
                Some(&local_clip_inscribed[l0..l1]),
                quad,
                uv_rect,
                scratch_clips,
            ) {
                return None;
            }
            let span = record::intern_clip_records(scratch_clips, last_kept_span, staged_clips);
            if !span.is_empty() {
                last_kept_span = span;
            }
            Some(span)
        };

        // Wrap borrowed Impeller Vulkan images zero-copy.
        let raw_imgs = direct.images;
        wrapped_imgs.clear();
        wrapped_imgs.reserve(raw_imgs.len());
        for di in raw_imgs {
            let (Some(retain), Some(release)) = (di.retain, di.release) else {
                return Err("direct image missing lifetime hooks");
            };
            if di.image == 0 || di.image_view == 0 || di.width == 0 || di.height == 0 {
                return Err("direct image invalid handle");
            }
            // SAFETY: engine's retain returns an owned token for release.
            let token = unsafe { retain(di.user_data) };
            if token.is_null() {
                return Err("direct image retain failed");
            }
            let img = unsafe {
                self.gpu.wrap_borrowed_vk_image(
                    di.image,
                    di.image_view,
                    di.format,
                    di.layout,
                    (di.width, di.height),
                    release,
                    token,
                )
            };
            wrapped_imgs.push((img, di.content_id));
        }

        // Build Shape records (splitting large hollow stroked borders, rounded-clip
        // solid rects, and wavy path fills into fast interiors plus strips).
        let raw_stops = direct.grad_stops;
        let raw_shapes = direct.shapes;
        shape_runs.clear();
        shape_runs.reserve(raw_shapes.len());
        strip_buf.clear();
        for ds in raw_shapes {
            let radii = [
                [ds.radii[0], ds.radii[1]],
                [ds.radii[2], ds.radii[3]],
                [ds.radii[4], ds.radii[5]],
                [ds.radii[6], ds.radii[7]],
            ];
            let aa = ds.aa != 0;
            let mut sh = match ds.kind {
                0 => record::Shape::rect(ds.rect, ds.rgba, aa),
                1 => record::Shape::rrect(ds.rect, radii, ds.rgba, ds.stroke_width, aa),
                2 => {
                    let cx = 0.5 * (ds.rect[0] + ds.rect[2]);
                    let cy = 0.5 * (ds.rect[1] + ds.rect[3]);
                    let rad = 0.5 * (ds.rect[2] - ds.rect[0]);
                    record::Shape::circle(cx, cy, rad, ds.rgba, ds.stroke_width, aa)
                }
                3 => record::Shape::oval(ds.rect, ds.rgba, ds.stroke_width, aa),
                4 => record::Shape::rrect_blur(ds.rect, ds.radii[0], ds.blur_sigma, ds.rgba),
                _ => record::Shape::path(
                    ds.rect,
                    edge_base + ds.edge_first,
                    ds.edge_count,
                    ds.even_odd != 0,
                    ds.rgba,
                    aa,
                ),
            };
            let run_start = staged.shapes.len() as u32;
            let Some(mut cspan) = fold_direct_clips(
                ds.clip_first,
                ds.clip_count,
                &mut sh.quad,
                None,
                &mut staged.clips,
                &staged.edges,
            ) else {
                staged.culled_draws += 1;
                shape_runs.push((run_start, run_start));
                continue;
            };
            // Drop any soft ClipRRect that encloses this antialiased rounded
            // shape's own outer boundary (such as ShellBackdropBlur's
            // ClipRRect around a tile's matching drawRRect).
            if !cspan.is_empty()
                && sh.flags[0] == record::SHAPE_KIND_RRECT
                && sh.params0[1] > 0.5
            {
                let half_stroke = (sh.params0[0] * 0.5).max(0.0);
                let outer_rect = [
                    sh.rect[0] - half_stroke,
                    sh.rect[1] - half_stroke,
                    sh.rect[2] + half_stroke,
                    sh.rect[3] + half_stroke,
                ];
                let expand_r = |rx: f32, ry: f32| {
                    if rx > 0.0 && ry > 0.0 {
                        [rx + half_stroke, ry + half_stroke]
                    } else {
                        [rx, ry]
                    }
                };
                let outer_radii = [
                    expand_r(sh.radii_top[0], sh.radii_top[1]),
                    expand_r(sh.radii_top[2], sh.radii_top[3]),
                    expand_r(sh.radii_bottom[0], sh.radii_bottom[1]),
                    expand_r(sh.radii_bottom[2], sh.radii_bottom[3]),
                ];
                let c0 = cspan.first as usize;
                let c1 = c0 + cspan.count as usize;
                if staged.clips[c0..c1]
                    .iter()
                    .any(|cl| cl.encloses_scene_rrect(outer_rect, outer_radii))
                {
                    let mut filtered = Vec::with_capacity(cspan.count as usize);
                    filtered.extend(
                        staged.clips[c0..c1]
                            .iter()
                            .copied()
                            .filter(|cl| !cl.encloses_scene_rrect(outer_rect, outer_radii)),
                    );
                    cspan = record::intern_clip_records(
                        &filtered,
                        ClipSpan::default(),
                        &mut staged.clips,
                    );
                }
            }
            if ds.grad_count > 0 {
                let g0 = ds.grad_first as usize;
                let g1 = (g0 + ds.grad_count as usize).min(raw_stops.len());
                let (first, count) = record::push_grad_stops(
                    raw_stops[g0..g1].iter().map(|s| (s.stop, s.rgba)),
                    &mut staged.grad_stops,
                );
                sh = sh.with_linear_gradient(
                    [ds.grad_pts[0], ds.grad_pts[1]],
                    [ds.grad_pts[2], ds.grad_pts[3]],
                    ds.tile_mode,
                    ds.rgba[3],
                    first,
                    count,
                );
            }
            if !cspan.is_empty() {
                sh = sh.with_clips(cspan);
            }
            let total_op = ds.opacity * mat_opacity;
            if (total_op - 1.0).abs() > 1e-6 {
                sh = sh.with_opacity(total_op);
            }
            split_direct_shape(
                sh,
                ds.rgba,
                total_op,
                ds.grad_count > 0,
                &mut staged.clips,
                &staged.edges,
                strip_buf,
                &mut staged.shapes,
            );
            shape_runs.push((run_start, staged.shapes.len() as u32));
        }

        // Build TexQuad records.
        let raw_tex = direct.tex_quads;
        tex_runs.clear();
        tex_runs.reserve(raw_tex.len());
        for dt in raw_tex {
            let Some((img, _)) = wrapped_imgs.get(dt.image_idx as usize) else {
                return Err("direct tex quad invalid image index");
            };
            let mut rgba = dt.rgba;
            rgba[3] *= mat_opacity;
            let swap_uv = (dt.mode & record::TEX_FLAG_SWAP_UV) != 0;
            let mut tq = match dt.mode & record::TEX_MODE_MASK {
                0 => record::TexQuad::image(dt.dst, dt.src, img.size, rgba[3], dt.strict != 0)
                    .with_opaque(dt.use_alpha_channel != 0)
                    .with_swap_uv(swap_uv),
                1 => record::TexQuad::glyph(
                    dt.dst,
                    dt.src,
                    img.size,
                    rgba,
                    false,
                    dt.use_alpha_channel != 0,
                    dt.gamma_correct != 0,
                )
                .with_swap_uv(swap_uv),
                2 => record::TexQuad::glyph(
                    dt.dst,
                    dt.src,
                    img.size,
                    rgba,
                    true,
                    dt.use_alpha_channel != 0,
                    false,
                )
                .with_swap_uv(swap_uv),
                _ => record::TexQuad::glyph_blur_oriented(
                    dt.dst,
                    dt.src,
                    img.size,
                    rgba,
                    dt.blur_sigma,
                    dt.use_alpha_channel != 0,
                    swap_uv,
                ),
            };
            let run_start = staged.tex_quads.len() as u32;
            let Some(cspan) = fold_direct_clips(
                dt.clip_first,
                dt.clip_count,
                &mut tq.quad,
                Some((&mut tq.uv_rect, swap_uv)),
                &mut staged.clips,
                &staged.edges,
            ) else {
                staged.culled_draws += 1;
                tex_runs.push((run_start, run_start));
                continue;
            };
            if !cspan.is_empty() {
                tq = tq.with_clips(cspan);
            }
            staged.tex_quads.push(tq);
            tex_runs.push((run_start, staged.tex_quads.len() as u32));
        }

        // Emit Steps in exact paint order, merging adjacent batches.
        let step_range = |runs: &[(u32, u32)], first: u32, count: u32| -> Option<(u32, u32)> {
            let i0 = first as usize;
            let i1 = (i0 + count as usize).min(runs.len());
            if i0 >= i1 {
                return None;
            }
            let start = runs[i0].0;
            let len = runs[i1 - 1].1 - start;
            (len > 0).then_some((start, len))
        };
        for st in direct.steps {
            if st.count == 0 {
                continue;
            }
            if st.is_tex == 0 {
                let Some((first, count)) = step_range(shape_runs, st.first, st.count) else {
                    continue;
                };
                if let Some(Step::Shapes {
                    first: prev_first,
                    count: prev_count,
                }) = staged.steps.last_mut()
                    && *prev_first + *prev_count == first
                {
                    *prev_count += count;
                } else {
                    staged.steps.push(Step::Shapes { first, count });
                }
            } else {
                let Some((img, content_id)) = wrapped_imgs.get(st.image_idx as usize) else {
                    return Err("direct step invalid image index");
                };
                let Some((first, count)) = step_range(tex_runs, st.first, st.count) else {
                    continue;
                };
                let nearest = st.nearest != 0;
                if let Some(Step::TexQuads {
                    image: prev_img,
                    nearest: prev_nearest,
                    first: prev_first,
                    count: prev_count,
                    ..
                }) = staged.steps.last_mut()
                    && prev_img.view == img.view
                    && *prev_nearest == nearest
                    && *prev_first + *prev_count == first
                {
                    *prev_count += count;
                } else {
                    staged.steps.push(Step::TexQuads {
                        image: Arc::clone(img),
                        nearest,
                        first,
                        count,
                        content: *content_id,
                    });
                }
            }
        }
        Ok(())
    }
}

fn log_clipped_cover(
    kind: &str,
    texture_id: i64,
    scene: &BorrowedScene<'_>,
    local: &denial_flutter_engine::scene::EntryLocal,
    size: (u32, u32),
    bounds: &Rect,
) {
    static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
        let output_from_scene = scene.output_from_scene();
        info!(
            kind,
            texture_id,
            clips = ?&scene.clips()[local.clips.clone()],
            screen = ?record::screen_in_scene(&output_from_scene, size),
            output_from_scene = ?output_from_scene,
            scene_from_local = ?local.scene_from_local,
            ?bounds,
            "a clipped client over the whole output"
        );
    }
}

/// Drops viewport-covering hard rect clips, axis-aligned clips that strictly
/// contain `bounds`, and (for a glass surface) soft `ClipRRect` clips that
/// enclose its rounded shape once mapped through `scene_from_local`, returning
/// the tighter clip span (or `clips` unchanged when none drop or the transform
/// is projective).
#[allow(clippy::too_many_arguments)]
fn strip_containing_clips(
    clips: ClipSpan,
    scene_from_local: &Matrix3,
    bounds: &Rect,
    glass_rrect: Option<(&Rect, [[f32; 2]; 4])>,
    scene_from_target: &[[f32; 4]; 3],
    target_size: (u32, u32),
    records: &mut Vec<ClipRecord>,
    scratch: &mut Vec<ClipRecord>,
) -> ClipSpan {
    if clips.is_empty() {
        return clips;
    }
    let m = scene_from_local.0;
    if m[6] != 0.0 || m[7] != 0.0 || m[8] <= 0.0 {
        return clips;
    }
    let inv_w = 1.0 / m[8];
    let [mut sl, mut st, mut sr, mut sb] = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for (x, y) in [
        (bounds.left, bounds.top),
        (bounds.right, bounds.top),
        (bounds.left, bounds.bottom),
        (bounds.right, bounds.bottom),
    ] {
        let sx = (m[0] * x + m[1] * y + m[2]) * inv_w;
        let sy = (m[3] * x + m[4] * y + m[5]) * inv_w;
        sl = sl.min(sx);
        st = st.min(sy);
        sr = sr.max(sx);
        sb = sb.max(sy);
    }
    let sbox = [sl, st, sr, sb];
    let scene_rrect = glass_rrect.and_then(|(grect, gradii)| {
        let sx = m[0] * inv_w;
        let sy = m[4] * inv_w;
        if m[1] != 0.0
            || m[3] != 0.0
            || sx <= 0.0
            || sy <= 0.0
            || (sx - sy).abs() > 1e-4 * sx.max(sy)
        {
            return None;
        }
        let tx = m[2] * inv_w;
        let ty = m[5] * inv_w;
        let rect = [
            sx * grect.left + tx,
            sy * grect.top + ty,
            sx * grect.right + tx,
            sy * grect.bottom + ty,
        ];
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            return None;
        }
        let limit = ((rect[2] - rect[0]).min(rect[3] - rect[1])) * 0.5;
        let radii = gradii.map(|[rx, ry]| {
            let r = (rx * sx).min(ry * sy).clamp(0.0, limit);
            [r, r]
        });
        Some((rect, radii))
    });
    let drops = |cl: &ClipRecord| {
        cl.covers_target(scene_from_target, target_size)
            || cl.contains_scene_quad(sbox)
            || scene_rrect.is_some_and(|(r, rad)| cl.encloses_scene_rrect(r, rad))
    };
    let c0 = clips.first as usize;
    let c1 = c0 + clips.count as usize;
    if !records[c0..c1].iter().any(drops) {
        return clips;
    }
    scratch.clear();
    scratch.extend(
        records[c0..c1]
            .iter()
            .copied()
            .filter(|cl| !drops(cl)),
    );
    record::intern_clip_records(scratch, ClipSpan::default(), records)
}

/// Splits large hollow stroked borders, rounded-clip solid sheets, and wavy
/// path fills into fast-path interiors plus strips, pushing the resulting
/// shape record(s) into `out`.
#[allow(clippy::too_many_arguments)]
fn split_direct_shape(
    sh: record::Shape,
    rgba: [f32; 4],
    total_op: f32,
    has_grad: bool,
    clips: &mut Vec<ClipRecord>,
    edges: &[[f32; 4]],
    strip_buf: &mut Vec<[f32; 4]>,
    out: &mut Vec<record::Shape>,
) {
    let push_strips =
        |hole: [f32; 4], strip_buf: &mut Vec<[f32; 4]>, out: &mut Vec<record::Shape>| {
            strip_buf.clear();
            record::rect_subtract(sh.quad, hole, strip_buf);
            for &strip in strip_buf.iter() {
                let mut piece = sh;
                piece.quad = strip;
                out.push(piece);
            }
        };
    if sh.flags[0] == record::SHAPE_KIND_RRECT && sh.params0[0] > 0.0 {
        let pad = 0.5 * sh.params0[0] + 1.5;
        let (max_rx, max_ry) = sh.max_radii();
        let hole = [
            sh.rect[0] + pad.max(max_rx),
            sh.rect[1] + pad.max(max_ry),
            sh.rect[2] - pad.max(max_rx),
            sh.rect[3] - pad.max(max_ry),
        ];
        if hole[2] > hole[0]
            && hole[3] > hole[1]
            && (hole[2] - hole[0]) * (hole[3] - hole[1]) >= 16384.0
        {
            push_strips(hole, strip_buf, out);
            return;
        }
    } else if sh.flags[0] == record::SHAPE_KIND_RRECT
        && sh.flags[1] == 1
        && sh.flags[2] == 0
        && sh.params0[0] <= 0.0
        && sh.radii_top == [0.0; 4]
        && sh.radii_bottom == [0.0; 4]
    {
        let q = sh.quad;
        let area = (q[2] - q[0]).max(0.0) * (q[3] - q[1]).max(0.0);
        if area >= 100_000.0
            && let Some(cl) = clips.get(sh.aux[0] as usize).copied()
            && let Some((body, strips)) = cl.split_rect_rrect(sh.rect)
        {
            let clamp_piece = |mut piece: record::Shape, r: [f32; 4]| {
                piece.rect = r;
                piece.quad = record::intersect(r, sh.quad)?;
                Some(piece)
            };
            let mut body_sh = sh;
            body_sh.flags[1] = 0;
            body_sh.aux[0] = 0;
            if let Some(p) = clamp_piece(body_sh, body) {
                out.push(p);
            }
            for strip in strips.into_iter().flatten() {
                if let Some(p) = clamp_piece(sh, strip) {
                    out.push(p);
                }
            }
            return;
        }
    } else if sh.flags[0] == record::SHAPE_KIND_PATH && !has_grad && sh.flags[2] >= 5 {
        let ef = sh.aux[1] as usize;
        let ec = sh.flags[2] as usize;
        if let Some(path_edges) = edges.get(ef..ef.saturating_add(ec))
            && let Some(inner) =
                record::path_inscribed_interior(sh.rect, path_edges, sh.flags[3] != 0, 1.5)
        {
            let [ql, qt, qr, qb] = sh.quad;
            // Snap the safe interior strictly inside the integer pixel
            // grid so the solid body and outer path strips partition
            // `sh.quad` with zero overlap.
            let body = [
                inner[0].max(ql).ceil(),
                inner[1].max(qt).ceil(),
                inner[2].min(qr).floor(),
                inner[3].min(qb).floor(),
            ];
            if body[2] > body[0]
                && body[3] > body[1]
                && (body[2] - body[0]) * (body[3] - body[1]) >= 2048.0
            {
                let mut body_sh = record::Shape::rect(body, rgba, false);
                if (total_op - 1.0).abs() > 1e-6 {
                    body_sh = body_sh.with_opacity(total_op);
                }
                // Re-fold clips against the smaller interior body so
                // enclosing ClipRRect / ClipPath can drop cleanly.
                if sh.flags[1] > 0 {
                    let c0 = sh.aux[0] as usize;
                    let c1 = (c0 + sh.flags[1] as usize).min(clips.len());
                    let mut kept = Vec::new();
                    let mut body_quad = body_sh.quad;
                    if fold_clip_slice(
                        &clips[c0..c1],
                        edges,
                        None,
                        &mut body_quad,
                        None,
                        &mut kept,
                    ) {
                        body_sh.quad = body_quad;
                        body_sh.rect = body_quad;
                        let span = record::intern_clip_records(&kept, ClipSpan::default(), clips);
                        if !span.is_empty() {
                            body_sh = body_sh.with_clips(span);
                        }
                        out.push(body_sh);
                    }
                } else {
                    out.push(body_sh);
                }
                push_strips(body, strip_buf, out);
                return;
            }
        }
    }
    out.push(sh);
}

/// Folds `clips` onto `quad` (and optional `uv_rect`), appending surviving GPU
/// clips to `kept`. Reuses precomputed `inscribed` path interiors when
/// provided. Returns `false` if any clip culls the quad completely.
fn fold_clip_slice(
    clips: &[ClipRecord],
    edges: &[[f32; 4]],
    inscribed: Option<&[Option<[f32; 4]>]>,
    quad: &mut [f32; 4],
    mut uv_rect: Option<(&mut [f32; 4], bool)>,
    kept: &mut Vec<ClipRecord>,
) -> bool {
    for (i, cl) in clips.iter().enumerate() {
        let uv_arg = uv_rect.as_mut().map(|(uv, swap)| (&mut **uv, *swap));
        let fold = match inscribed {
            Some(pre) => cl.fold_quad_with_inscribed(
                quad,
                uv_arg,
                edges,
                pre.get(i).copied(),
            ),
            None => cl.fold_quad_with_edges(quad, uv_arg, edges),
        };
        match fold {
            record::ClipFold::Culled => return false,
            record::ClipFold::Drop => {}
            record::ClipFold::Keep => {
                if !kept.iter().any(|prev| prev == cl) {
                    kept.push(*cl);
                }
            }
        }
    }
    true
}

/// Subtracts `holes` (sorted largest first in place) from `rect`, writing
/// surviving pieces into `pieces` and skipping any hole whose subtraction
/// would exceed `max_pieces`.
fn subtract_sorted_holes_into(
    rect: [f32; 4],
    holes: &mut [[f32; 4]],
    max_pieces: usize,
    pieces: &mut Vec<[f32; 4]>,
    next: &mut Vec<[f32; 4]>,
) {
    holes.sort_unstable_by(|a, b| {
        let aa = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
        let bb = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
        bb.total_cmp(&aa)
    });
    pieces.clear();
    pieces.push(rect);
    for &hole in holes.iter() {
        next.clear();
        for &piece in pieces.iter() {
            record::rect_subtract(piece, hole, next);
        }
        if next.is_empty() {
            pieces.clear();
            return;
        }
        if next.len() > max_pieces {
            // Skip this smaller hole rather than discarding large occluders
            // already subtracted.
            continue;
        }
        std::mem::swap(pieces, next);
    }
}

/// The parts of a target-pixel rectangle `rect` that covers above leave
/// visible, when they spare enough pixels to be worth more draws: writes them
/// into `scratch.pieces` and returns `true`, else `false`. Pixels a frost
/// above reads (`reads`) stay drawn, even under a cover.
fn visible_rect_pieces_with_scratch(
    rect: [f32; 4],
    size: (u32, u32),
    above: &[[i32; 4]],
    reads: &[[i32; 4]],
    scratch: &mut RectSplitScratch,
) -> bool {
    /// Fewer spared pixels than this keep the draw whole.
    const MIN_SPARED: f32 = 16384.0;
    /// More pieces than this keep the draw whole.
    const MAX_PIECES: usize = 8;
    let overlaps_rect = |r: [f32; 4]| {
        r[0] < rect[2] && r[2] > rect[0] && r[1] < rect[3] && r[3] > rect[1]
    };
    let float = |r: [i32; 4]| r.map(|v| v as f32);
    // Zero-allocation early overlap check before subtracting `reads` or
    // touching scratch buffers.
    if above.is_empty() || !above.iter().any(|&c| overlaps_rect(float(c))) {
        return false;
    }
    let target = [0.0, 0.0, size.0 as f32, size.1 as f32];
    // What of a rectangle lies on the target.
    let area = |rect: [f32; 4]| {
        let [l, t, r, b] = [
            rect[0].max(target[0]),
            rect[1].max(target[1]),
            rect[2].min(target[2]),
            rect[3].min(target[3]),
        ];
        (r - l).max(0.0) * (b - t).max(0.0)
    };
    // Covers over the draw, less what frosts read.
    scratch.holes.clear();
    for &cover in above {
        let cover_f = float(cover);
        if !overlaps_rect(cover_f) {
            continue;
        }
        if reads.is_empty() {
            scratch.holes.push(cover_f);
            continue;
        }
        scratch.parts.clear();
        scratch.parts.push(cover_f);
        for &read in reads {
            let read_f = float(read);
            if read_f[0] >= cover_f[2]
                || read_f[2] <= cover_f[0]
                || read_f[1] >= cover_f[3]
                || read_f[3] <= cover_f[1]
            {
                continue;
            }
            scratch.parts_next.clear();
            for &part in &scratch.parts {
                record::rect_subtract(part, read_f, &mut scratch.parts_next);
            }
            std::mem::swap(&mut scratch.parts, &mut scratch.parts_next);
            if scratch.parts.is_empty() {
                break;
            }
        }
        for &part in &scratch.parts {
            if overlaps_rect(part) {
                scratch.holes.push(part);
            }
        }
    }
    if scratch.holes.is_empty() {
        return false;
    }
    subtract_sorted_holes_into(
        rect,
        &mut scratch.holes,
        MAX_PIECES,
        &mut scratch.pieces,
        &mut scratch.pieces_next,
    );
    scratch.pieces.retain(|&piece| area(piece) > 0.0);
    let spared = area(rect) - scratch.pieces.iter().map(|&piece| area(piece)).sum::<f32>();
    // Nothing left would mean a covered draw, which `hidden` leaves out.
    spared >= MIN_SPARED && !scratch.pieces.is_empty()
}

/// The parts of a flat draw that covers above leave visible, when they
/// spare enough pixels to be worth more draws: writes them into
/// `scratch.pieces` and returns `true`, else `false`.
fn visible_pieces_with_scratch(
    draw: &record::Draw,
    size: (u32, u32),
    above: &[[i32; 4]],
    reads: &[[i32; 4]],
    scratch: &mut RectSplitScratch,
) -> bool {
    let Some(rect) = draw.flat_rect(size) else {
        return false;
    };
    visible_rect_pieces_with_scratch(rect, size, above, reads, scratch)
}

/// Converts a target-pixel rectangle piece back into scene coordinates
/// (clamped to `quad`) for an axis-aligned `output_from_scene` matrix.
fn target_piece_to_scene(m: [f32; 9], quad: [f32; 4], piece: [f32; 4]) -> Option<[f32; 4]> {
    let scene = record::invert_axis_aligned_rect([m[0], m[1], m[2]], [m[3], m[4], m[5]], piece)?;
    record::intersect(quad, scene)
}

/// Returns a copy of `tq` cropped to `sub_quad` with linearly remapped UV coordinates.
fn tex_quad_piece(tq: record::TexQuad, sub_quad: [f32; 4]) -> record::TexQuad {
    let mut out = tq;
    out.uv_rect = record::remap_uv_oriented(tq.quad, tq.uv_rect, sub_quad, tq.swap_uv());
    out.quad = sub_quad;
    out
}

/// Why `cull` leaves a draw out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hidden {
    /// It changes no pixel of the target.
    OffTarget,
    /// Opaque draws above hold it whole.
    Covered,
}

fn hidden_in(target: [i32; 4], above: &[[i32; 4]], bounds: [i32; 4]) -> Option<Hidden> {
    let bounds = record::pixels_intersect(bounds, target);
    if record::pixels_empty(bounds) {
        Some(Hidden::OffTarget)
    } else if above
        .iter()
        .any(|&cover| record::pixels_contain(cover, bounds))
    {
        Some(Hidden::Covered)
    } else {
        None
    }
}

/// Adds `cover` to `above`, dropping any smaller rectangles already contained
/// inside it (and skipping `cover` when an existing rectangle contains it) so
/// large sheets immediately dominate smaller tiles above them.
fn push_cover(above: &mut Vec<[i32; 4]>, cover: [i32; 4]) {
    if above.iter().any(|&c| record::pixels_contain(c, cover)) {
        return;
    }
    above.retain(|&c| !record::pixels_contain(cover, c));
    above.push(cover);
}

#[allow(clippy::too_many_arguments)]
fn cull_draws_step(
    draws: &mut Vec<Draw>,
    culled_draws: &mut u32,
    split_draws: &mut u32,
    mut above_culls: Option<&mut u32>,
    batch: Batch,
    size: (u32, u32),
    above: &mut Vec<[i32; 4]>,
    reads: &[[i32; 4]],
    mut covers: Option<&mut Vec<(u32, [i32; 4])>>,
    mut covered_out: Option<&mut Vec<u32>>,
    cull_off_target: bool,
    runs: &mut Vec<(u32, u32)>,
    split: &mut RectSplitScratch,
    kept: &mut Vec<Step>,
) {
    if !cull_off_target && above.is_empty() {
        kept.push(Step::Draws(batch));
        return;
    }
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let mut shown = 0u32;
    runs.clear();
    let mut end = batch.first + batch.count;
    for index in (batch.first..batch.first + batch.count).rev() {
        let draw = &mut draws[index as usize];
        let why = hidden_in(target, above, draw.bounds(size));
        if let Some(why) = why.filter(|&w| cull_off_target || w == Hidden::Covered) {
            draw.hide();
            *culled_draws += 1;
            if why == Hidden::Covered {
                if let Some(ac) = above_culls.as_deref_mut() {
                    *ac += 1;
                }
                if let Some(out) = covered_out.as_deref_mut() {
                    out.push(index);
                }
            }
        } else {
            shown += 1;
            if visible_pieces_with_scratch(draw, size, above, reads, split) {
                let first = draws.len() as u32;
                let draw = draws[index as usize];
                draws[index as usize] = draw.piece(split.pieces[0], size);
                draws.extend(split.pieces[1..].iter().map(|&piece| draw.piece(piece, size)));
                *split_draws += 1;
                if let Some(ac) = above_culls.as_deref_mut() {
                    *ac += 1;
                }
                runs.push((index + 1, end - index - 1));
                runs.push((first, split.pieces.len() as u32 - 1));
                end = index + 1;
            }
        }
        if let Some(covers) = covers.as_deref_mut() {
            while let Some(&(cover_index, cover)) = covers.last()
                && cover_index >= index
            {
                covers.pop();
                if cover_index == index {
                    push_cover(above, cover);
                }
            }
        }
    }
    if shown > 0 {
        if runs.is_empty() {
            kept.push(Step::Draws(batch));
        } else {
            runs.push((batch.first, end - batch.first));
            for (first, count) in runs.drain(..).filter(|&(_, count)| count > 0) {
                kept.push(Step::Draws(Batch {
                    image: Arc::clone(&batch.image),
                    look: Arc::clone(&batch.look),
                    nearest: batch.nearest,
                    first,
                    count,
                    content: batch.content,
                    damage_tracked: batch.damage_tracked,
                    layers: batch.layers.clone(),
                }));
            }
        }
    }
}

/// Picks the visible target-space pieces for a splittable shape or image quad,
/// respecting frost `reads` and below-frost covers `above_below`. Writes
/// surviving pieces into `split.pieces` and returns `true` when splitting.
fn splittable_pieces_with_scratch(
    bf: [f32; 4],
    size: (u32, u32),
    above: &[[i32; 4]],
    above_below: &[[i32; 4]],
    reads: &[[i32; 4]],
    needed_by_frost: bool,
    split: &mut RectSplitScratch,
) -> bool {
    if !above.is_empty() && !needed_by_frost {
        visible_rect_pieces_with_scratch(bf, size, above, reads, split)
    } else if !above_below.is_empty() {
        visible_rect_pieces_with_scratch(bf, size, above_below, &[], split)
    } else {
        false
    }
}

trait DirectQuad: Copy {
    fn quad(&self) -> [f32; 4];
    fn set_quad(&mut self, quad: [f32; 4]);
    fn can_split(&self) -> bool;
    fn into_piece(self, sub_quad: [f32; 4]) -> Self;
    fn opaque_rect(&self) -> Option<[f32; 4]> {
        None
    }
    fn opaque_rects(
        &self,
        _clips: &[record::ClipRecord],
        _edges: &[[f32; 4]],
        output_from_scene: &Matrix3,
        size: (u32, u32),
        _include_rounded: bool,
    ) -> [Option<[i32; 4]>; 2] {
        let Some(rect) = self.opaque_rect() else {
            return [None, None];
        };
        let target = [0, 0, size.0 as i32, size.1 as i32];
        let inner = scene_rect_inner_cover(output_from_scene, rect, target);
        [(!record::pixels_empty(inner)).then_some(inner), None]
    }
    /// What a render pass's clear can stand for (`Shape::is_clear_fill`):
    /// the rectangle it fills and whether it is opaque.
    fn clear_fill(&self) -> Option<([f32; 4], bool)> {
        None
    }
}

impl DirectQuad for record::Shape {
    fn quad(&self) -> [f32; 4] {
        self.quad
    }
    fn set_quad(&mut self, quad: [f32; 4]) {
        self.quad = quad;
    }
    fn can_split(&self) -> bool {
        self.flags[0] == record::SHAPE_KIND_RRECT || self.flags[0] == record::SHAPE_KIND_RRECT_BLUR
    }
    fn into_piece(mut self, sub_quad: [f32; 4]) -> Self {
        self.quad = sub_quad;
        self
    }
    fn opaque_rect(&self) -> Option<[f32; 4]> {
        (self.is_flat_solid_rect() && self.effective_alpha() >= 1.0 - 1e-4).then_some(self.rect)
    }
    fn opaque_rects(
        &self,
        clips: &[record::ClipRecord],
        edges: &[[f32; 4]],
        output_from_scene: &Matrix3,
        size: (u32, u32),
        include_rounded: bool,
    ) -> [Option<[i32; 4]>; 2] {
        if include_rounded {
            self.opaque_inscribed_rects(clips, edges, output_from_scene, size)
        } else {
            let Some(rect) = self.opaque_rect() else {
                return [None, None];
            };
            let target = [0, 0, size.0 as i32, size.1 as i32];
            let inner = scene_rect_inner_cover(output_from_scene, rect, target);
            [(!record::pixels_empty(inner)).then_some(inner), None]
        }
    }
    fn clear_fill(&self) -> Option<([f32; 4], bool)> {
        let [ql, qt, qr, qb] = self.quad;
        let [rl, rt, rr, rb] = self.rect;
        self.is_clear_fill().then(|| {
            (
                [ql.max(rl), qt.max(rt), qr.min(rr), qb.min(rb)],
                self.effective_alpha() >= 1.0 - 1e-4,
            )
        })
    }
}

impl DirectQuad for record::TexQuad {
    fn quad(&self) -> [f32; 4] {
        self.quad
    }
    fn set_quad(&mut self, quad: [f32; 4]) {
        self.quad = quad;
    }
    fn can_split(&self) -> bool {
        self.mode() == record::TEX_MODE_IMAGE
    }
    fn into_piece(self, sub_quad: [f32; 4]) -> Self {
        tex_quad_piece(self, sub_quad)
    }
    fn opaque_rects(
        &self,
        _clips: &[record::ClipRecord],
        _edges: &[[f32; 4]],
        output_from_scene: &Matrix3,
        size: (u32, u32),
        _include_rounded: bool,
    ) -> [Option<[i32; 4]>; 2] {
        if !self.is_opaque_image() {
            return [None, None];
        }
        let target = [0, 0, size.0 as i32, size.1 as i32];
        let inner = scene_rect_inner_cover(output_from_scene, self.quad, target);
        if !record::pixels_empty(inner) {
            [Some(inner), None]
        } else {
            [None, None]
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn cull_direct_step<T: DirectQuad>(
    items: &mut Vec<T>,
    culled_draws: &mut u32,
    split_draws: &mut u32,
    mut above_culls: Option<&mut u32>,
    output_from_scene: &Matrix3,
    clips: &[record::ClipRecord],
    edges: &[[f32; 4]],
    include_rounded_occluders: bool,
    first: u32,
    count: u32,
    size: (u32, u32),
    above: &mut Vec<[i32; 4]>,
    mut above_below: Option<&mut Vec<[i32; 4]>>,
    reads: &[[i32; 4]],
    cull_off_target: bool,
    leading: bool,
    runs: &mut Vec<(u32, u32)>,
    split: &mut RectSplitScratch,
    mut emit: impl FnMut(u32, u32),
) {
    if !cull_off_target
        && !include_rounded_occluders
        && above.is_empty()
        && above_below.as_deref().is_none_or(Vec::is_empty)
    {
        emit(first, count);
        return;
    }
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let axis_aligned = is_axis_aligned(output_from_scene);
    let m = output_from_scene.0;
    // The fills the pass's clear will stand for (`fold_leading_clear`) stay
    // whole: cut around covers above, they no longer fill the target and
    // are drawn instead.
    let whole = if leading && axis_aligned {
        leading_clear_run(&items[..], first, count, |rect| {
            record::pixels_contain(
                scene_rect_inner_cover(output_from_scene, rect, target),
                target,
            )
        })
    } else {
        0..0
    };
    let mut shown = 0u32;
    runs.clear();
    let mut end = first + count;
    for index in (first..first + count).rev() {
        let item = items[index as usize];
        let quad = item.quad();
        if quad == [0.0; 4] {
            continue;
        }
        let (bf, b) = scene_quad_to_target(output_from_scene, quad);
        let needed_by_frost = reads.iter().any(|&r| record::pixels_overlap(r, b));
        let below_slice = above_below.as_deref().map_or(&[][..], Vec::as_slice);
        let hidden_why = |covers: &[[i32; 4]]| {
            hidden_in(target, covers, b).filter(|&w| cull_off_target || w == Hidden::Covered)
        };
        if hidden_why(below_slice).is_some() {
            items[index as usize].set_quad([0.0; 4]);
            *culled_draws += 1;
            continue;
        }
        if !needed_by_frost
            && let Some(why) = hidden_why(above)
        {
            items[index as usize].set_quad([0.0; 4]);
            *culled_draws += 1;
            if why == Hidden::Covered
                && let Some(ac) = above_culls.as_deref_mut()
            {
                *ac += 1;
            }
            continue;
        }
        shown += 1;
        if axis_aligned
            && !whole.contains(&index)
            && item.can_split()
            && splittable_pieces_with_scratch(
                bf,
                size,
                above,
                below_slice,
                reads,
                needed_by_frost,
                split,
            )
        {
            split.scene_pieces.clear();
            split.scene_pieces.extend(
                split
                    .pieces
                    .iter()
                    .filter_map(|&p| target_piece_to_scene(m, quad, p)),
            );
            if !split.scene_pieces.is_empty() {
                let extra_first = items.len() as u32;
                items[index as usize] = item.into_piece(split.scene_pieces[0]);
                for &sp in &split.scene_pieces[1..] {
                    items.push(item.into_piece(sp));
                }
                *split_draws += 1;
                if !above.is_empty()
                    && !needed_by_frost
                    && let Some(ac) = above_culls.as_deref_mut()
                {
                    *ac += 1;
                }
                if split.scene_pieces.len() > 1 {
                    runs.push((index + 1, end - index - 1));
                    runs.push((extra_first, split.scene_pieces.len() as u32 - 1));
                    end = index + 1;
                }
            }
        }
        // An unclipped opaque filled solid rectangle acts as an occluder for
        // everything below it, including behind frosts above it.
        // Rounded/clipped shapes wait until `cull_after_frosts()` so sliding
        // tiles never mutate geometry before `resolve_frosts()`.
        if axis_aligned {
            for inner in item
                .opaque_rects(clips, edges, output_from_scene, size, include_rounded_occluders)
                .into_iter()
                .flatten()
            {
                push_cover(above, inner);
                if let Some(ab) = above_below.as_deref_mut() {
                    push_cover(ab, inner);
                }
            }
        }
    }
    if shown > 0 {
        if runs.is_empty() {
            emit(first, count);
        } else {
            runs.push((first, end - first));
            for (r_first, r_count) in runs.drain(..).filter(|&(_, c)| c > 0) {
                emit(r_first, r_count);
            }
        }
    }
}

/// The fills from `first` that a pass's clear will stand for when this is
/// its first step, `fills` saying which rectangles fill the target. An
/// opaque fill over the whole target hides everything below it, which
/// culling then leaves out: the clear starts at the last one, or at the
/// first draw without one, and takes the fills right above.
fn leading_clear_run<T: DirectQuad>(
    items: &[T],
    first: u32,
    count: u32,
    fills: impl Fn([f32; 4]) -> bool,
) -> std::ops::Range<u32> {
    let full = |item: &T| item.clear_fill().filter(|&(rect, _)| fills(rect));
    let range = first..first + count;
    let start = range
        .clone()
        .rev()
        .find(|&index| full(&items[index as usize]).is_some_and(|(_, opaque)| opaque))
        .unwrap_or(first);
    let mut end = start;
    for index in start..range.end {
        let item = &items[index as usize];
        if item.quad() != [0.0; 4] && full(item).is_none() {
            break;
        }
        end = index + 1;
    }
    start..end
}

#[cfg(test)]
mod leading_clear_tests {
    use super::*;

    const SIZE: (u32, u32) = (1024, 512);
    const TARGET: [f32; 4] = [0.0, 0.0, 1024.0, 512.0];

    fn fill(rect: [f32; 4], alpha: f32) -> record::Shape {
        record::Shape {
            quad: rect,
            rect,
            color: [0.1, 0.2, 0.3, alpha],
            params0: [0.0, 0.0, 0.0, 1.0],
            flags: [record::SHAPE_KIND_RRECT, 0, 0, 0],
            ..Default::default()
        }
    }

    /// Culls `shapes` as one step under a cover in the target's middle;
    /// returns how many fills were cut around it.
    fn cut_around_a_cover(shapes: &mut Vec<record::Shape>, leading: bool) -> u32 {
        let mut above = vec![[256, 128, 768, 384]];
        let (mut culled, mut split) = (0, 0);
        let count = shapes.len() as u32;
        cull_direct_step(
            shapes,
            &mut culled,
            &mut split,
            None,
            &Matrix3::IDENTITY,
            &[],
            &[],
            false,
            0,
            count,
            SIZE,
            &mut above,
            None,
            &[],
            false,
            leading,
            &mut Vec::new(),
            &mut RectSplitScratch::default(),
            |_, _| {},
        );
        split
    }

    /// The frame's first fill over the whole target, with a translucent
    /// one over it, folds into the pass's clear: cut around a cover above,
    /// it would be drawn instead. Behind an earlier step it is cut.
    #[test]
    fn a_leading_fill_stays_whole_for_the_clear() {
        let fills = || vec![fill(TARGET, 1.0), fill(TARGET, 0.5)];
        let mut shapes = fills();
        assert_eq!(cut_around_a_cover(&mut shapes, true), 0);
        assert_eq!(shapes, fills());
        let mut shapes = fills();
        assert_eq!(cut_around_a_cover(&mut shapes, false), 2);
        assert!(shapes.len() > 2);
    }

    /// The clear starts at the last opaque fill over the whole target (all
    /// below it is culled) and takes the fills right above; without one,
    /// the fills from the first draw.
    #[test]
    fn the_clear_starts_at_the_last_opaque_fill() {
        let small = fill([8.0, 8.0, 32.0, 32.0], 1.0);
        let mut hidden = small;
        hidden.quad = [0.0; 4];
        let shapes = [
            small,
            fill(TARGET, 1.0),
            small,
            fill(TARGET, 1.0),
            hidden,
            fill(TARGET, 0.5),
            small,
            fill(TARGET, 0.5),
        ];
        let fills = |rect| {
            record::pixels_contain(
                scene_rect_inner_cover(&Matrix3::IDENTITY, rect, [0, 0, 1024, 512]),
                [0, 0, 1024, 512],
            )
        };
        assert_eq!(leading_clear_run(&shapes, 0, 8, fills), 3..6);
        let translucent = [fill(TARGET, 0.5), fill(TARGET, 0.25), small];
        assert_eq!(leading_clear_run(&translucent, 0, 3, fills), 0..2);
        assert_eq!(leading_clear_run(&translucent, 2, 1, fills), 2..2);
    }
}

#[cfg(test)]
fn cull(staged: &mut Staged, size: (u32, u32)) {
    cull_with_scratch(staged, size, &mut StageScratch::default());
}

/// Leaves out what opaque draws above hide: a hidden draw gets a quad
/// without area, a hidden material (its frost, its glass and the window
/// over it) its step. Only one cover must hold a hidden draw whole; the
/// target keeps what is below a cover, so a culled draw changes no pixel.
///
/// A cached frost of a material left out keeps taking the engine's damage,
/// so it is made again when the material shows again.
fn cull_with_scratch(staged: &mut Staged, size: (u32, u32), scratch: &mut StageScratch) {
    let StageScratch {
        above,
        above_below,
        covered,
        reads,
        mat_above_culls,
        kept_steps: kept,
        runs,
        split,
        ..
    } = scratch;
    above.clear();
    // Covers strictly below every material popped so far in the top-to-bottom
    // scan: these overwrite the target before any frost above reads it, so they
    // safely cull hidden shapes/quads even inside `reads`.
    above_below.clear();
    let mut covers = std::mem::take(&mut staged.covers);
    // Pixels past the target do not exist: only what a draw changes on it
    // must be covered, and a draw that changes nothing there is hidden.
    let target = [0, 0, size.0 as i32, size.1 as i32];
    // Draws hidden under covers: their clients are hidden on this target.
    covered.clear();
    // What the frosts of materials above read from the target: a cover
    // above them hides nothing there from the draws below.
    reads.clear();
    mat_above_culls.clear();
    staged.expand_blocked.clear();
    staged.expand_blocked.resize(staged.glasses.len(), false);
    let mut above_culls = 0u32;
    let mut steps = std::mem::take(&mut staged.steps);
    kept.clear();
    kept.reserve(steps.len());
    while let Some(step) = steps.pop() {
        match step {
            Step::Draws(batch) => cull_draws_step(
                &mut staged.draws,
                &mut staged.culled_draws,
                &mut staged.split_draws,
                Some(&mut above_culls),
                batch,
                size,
                above,
                reads,
                Some(&mut covers),
                Some(covered),
                true,
                runs,
                split,
                kept,
            ),
            Step::Material(material) => {
                if staged.glasses[material.record as usize].is_anchor() {
                    // A BackdropGroup anchor can expand its shared frost up to
                    // the whole target in resolve_frosts(); protect everything
                    // below it from pre-frost culling/splitting.
                    above_below.clear();
                    reads.push(target);
                    kept.push(Step::Material(material));
                    continue;
                }
                let bounds = staged.material_bounds(&material, size);
                if let Some(why) = hidden_in(target, above, bounds) {
                    staged.culled_materials += 1;
                    if let Some(window) = &material.window {
                        staged.draws[window.draw as usize].hide();
                        if why == Hidden::Covered {
                            covered.push(window.draw);
                        }
                    }
                } else {
                    mat_above_culls.push((material.record, above_culls));
                    above_below.clear();
                    reads.push(material.plan.region);
                    kept.push(Step::Material(material));
                }
            }
            Step::Shapes { first, count } => cull_direct_step(
                &mut staged.shapes,
                &mut staged.culled_draws,
                &mut staged.split_draws,
                Some(&mut above_culls),
                &staged.output_from_scene,
                &staged.clips,
                &staged.edges,
                false,
                first,
                count,
                size,
                above,
                Some(above_below),
                reads,
                true,
                steps.is_empty(),
                runs,
                split,
                |r_first, r_count| {
                    kept.push(Step::Shapes {
                        first: r_first,
                        count: r_count,
                    });
                },
            ),
            Step::TexQuads {
                image,
                nearest,
                first,
                count,
                content,
            } => cull_direct_step(
                &mut staged.tex_quads,
                &mut staged.culled_draws,
                &mut staged.split_draws,
                Some(&mut above_culls),
                &staged.output_from_scene,
                &staged.clips,
                &staged.edges,
                false,
                first,
                count,
                size,
                above,
                Some(above_below),
                reads,
                true,
                false,
                runs,
                split,
                |r_first, r_count| {
                    kept.push(Step::TexQuads {
                        image: Arc::clone(&image),
                        nearest,
                        first: r_first,
                        count: r_count,
                        content,
                    });
                },
            ),
        }
    }
    for &(record, culls_at) in mat_above_culls.iter() {
        if let Some(slot) = staged.expand_blocked.get_mut(record as usize) {
            *slot = above_culls > culls_at;
        }
    }
    kept.reverse();
    staged.steps = std::mem::replace(kept, steps);
    staged.covers = covers;
    for &(texture_id, index) in &staged.client_draws {
        if !staged.draws[index as usize].hidden() {
            if !staged.shown_textures.contains(&texture_id) {
                staged.shown_textures.push(texture_id);
            }
        }
    }
    for &(texture_id, index) in &staged.client_draws {
        if covered.contains(&index)
            && !staged.shown_textures.contains(&texture_id)
            && !staged.hidden_textures.contains(&texture_id)
        {
            staged.hidden_textures.push(texture_id);
        }
    }
}

fn rects_overlap_f32(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

fn pad_direct_quad(q: [f32; 4]) -> [f32; 4] {
    const PAD: f32 = 0.5;
    [q[0] - PAD, q[1] - PAD, q[2] + PAD, q[3] + PAD]
}

fn shape_batch_bucket(s: &record::Shape, clips: &[record::ClipRecord]) -> (u8, u64) {
    let prog = match (s.flags[0], s.flags[1], s.flags[2] > 0) {
        (record::SHAPE_KIND_RRECT, 0, false) => {
            if s.params0[0] <= 0.0
                && s.radii_top == [0.0; 4]
                && s.radii_bottom == [0.0; 4]
            {
                if s.color[3] * s.params0[3] >= 1.0 - 1e-4 {
                    0
                } else {
                    1
                }
            } else {
                2
            }
        }
        (record::SHAPE_KIND_RRECT, 1, false)
            if clips
                .get(s.aux[0] as usize)
                .is_some_and(record::ClipRecord::is_axis_aligned_rrect) =>
        {
            3
        }
        (record::SHAPE_KIND_PATH, 0, _) => 4,
        (record::SHAPE_KIND_PATH, _, _) => 5,
        _ => 6,
    };
    (prog, 0)
}

fn tex_batch_bucket(
    tq: &record::TexQuad,
    view: ash::vk::ImageView,
    nearest: bool,
    has_bindless: bool,
) -> (u8, u64) {
    let prog = match (tq.mode(), tq.flags[1] > 0) {
        (3, false) => 7,
        (3, true) => 8,
        (0, false) => 9,
        (1 | 2, false) => 10,
        _ => 11,
    };
    if has_bindless {
        (prog, 0)
    } else {
        let raw = ash::vk::Handle::as_raw(view);
        // Blurred text shadows always sample linearly; keep key aligned with draw_tex_quads_step.
        let eff_nearest = nearest && !matches!(prog, 7 | 8);
        (prog, raw.wrapping_mul(2) | u64::from(eff_nearest))
    }
}

/// Overlap-preserving 2D UI draw batcher for contiguous runs of direct
/// `Step::Shapes` and `Step::TexQuads` between `Step::Draws` / `Step::Material`
/// barriers.
///
/// Flutter traverses widget subtrees depth-first (e.g. for each grid icon:
/// card shape -> bitmap quad -> text glyphs), alternating graphics pipelines
/// 20-40 times per frame even when sibling widgets are spatially disjoint.
/// Assigning each primitive to the lowest Z-layer above every overlapping
/// earlier primitive of a different pipeline bucket (and at or above every
/// overlapping earlier primitive of the same bucket, preserving original order
/// within each `(layer, bucket)`) collapses alternating grids into a handful
/// of instanced draw calls while keeping every overlapping pixel pair in exact
/// original paint order.
#[cfg(test)]
fn batch_direct_steps(staged: &mut Staged, has_bindless: bool) {
    batch_direct::batch_direct_steps(staged, has_bindless);
}

#[cfg(test)]
fn cull_after_frosts(staged: &mut Staged, size: (u32, u32)) {
    cull_after_frosts_from_with_scratch(staged, size, 0, &mut SubmitScratch::default());
}

/// After `resolve_frosts`, leaves out or clips draws and cached materials
/// covered by cached-frost (or frozen) opaque glass / window-glass steps above
/// them on the main target. Steps below `min_step` (for example a hardware
/// underlay prefix) are preserved intact.
///
/// Invariant during the top-to-bottom scan: every rectangle in `above` will be
/// completely overwritten by an opaque cached-frost material after the current
/// step in paint order and before any fresh frost above reads it.
fn cull_after_frosts_from_with_scratch(
    staged: &mut Staged,
    size: (u32, u32),
    min_step: usize,
    scratch: &mut SubmitScratch,
) {
    let has_non_target_material = !staged.glasses.is_empty()
        && staged.steps.iter().any(|step| {
            matches!(
                step,
                Step::Material(m)
                    if !m.fresh
                        || m.frozen.is_some()
                        || m.chain_from.is_some()
                        || m.direct_source.is_some()
            )
        });
    let has_rounded_opaque_shape = staged
        .shapes
        .iter()
        .any(|s| s.is_opaque_filled_rrect() && !s.is_flat_solid_rect());
    if !has_non_target_material && !has_rounded_opaque_shape {
        return;
    }
    if !staged.glasses.is_empty() {
        staged.ensure_flat_covers(size);
    }
    const MIN_MATERIAL_SPARED: i64 = 16384;
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let rect_area = |r: [i32; 4]| -> i64 {
        i64::from((r[2] - r[0]).max(0)) * i64::from((r[3] - r[1]).max(0))
    };
    let subtract_rect_i32 =
        |r: [i32; 4], hole: [i32; 4], pieces: &mut Vec<[f32; 4]>, out: &mut Vec<[i32; 4]>| {
            pieces.clear();
            record::rect_subtract(r.map(|v| v as f32), hole.map(|v| v as f32), pieces);
            for piece in pieces.iter() {
                let p = piece.map(|v| v as i32);
                if !record::pixels_empty(p) {
                    out.push(p);
                }
            }
        };
    // Subtracts all covers in `above` from `bounds` (clamped to `target`).
    // Returns `Some((_, 0))` if fully covered, `Some((pieces, len))` (1..=24
    // rects on the stack) if the exposed pieces save at least
    // `MIN_MATERIAL_SPARED` (and at least 4096 px per piece), or `None` if
    // nothing meaningful can be clipped.
    let clip_against = |above: &[[i32; 4]],
                        bounds: [i32; 4],
                        split: &mut RectSplitScratch|
     -> Option<([[i32; 4]; 24], usize)> {
        let clamped = record::pixels_intersect(bounds, target);
        if record::pixels_empty(clamped) || above.is_empty() {
            return None;
        }
        if above
            .iter()
            .any(|&cover| record::pixels_contain(cover, clamped))
        {
            return Some(([[0; 4]; 24], 0));
        }
        if !above.iter().any(|&c| record::pixels_overlap(clamped, c)) {
            return None;
        }
        split.holes.clear();
        split.holes.extend(
            above
                .iter()
                .copied()
                .filter(|&c| record::pixels_overlap(clamped, c))
                .map(|c| c.map(|v| v as f32)),
        );
        subtract_sorted_holes_into(
            clamped.map(|v| v as f32),
            &mut split.holes,
            24,
            &mut split.pieces,
            &mut split.pieces_next,
        );
        let mut out = [[0i32; 4]; 24];
        let mut kept_count = 0usize;
        let mut kept_area = 0i64;
        for &p in &split.pieces {
            let pi = p.map(|v| v as i32);
            if !record::pixels_empty(pi) {
                if kept_count < out.len() {
                    out[kept_count] = pi;
                }
                kept_count += 1;
                kept_area += rect_area(pi);
            }
        }
        if kept_count == 0 {
            return Some((out, 0));
        }
        let min_spared = MIN_MATERIAL_SPARED.max(kept_count as i64 * 4096);
        if kept_count <= out.len() && rect_area(clamped) - kept_area >= min_spared {
            return Some((out, kept_count));
        }
        None
    };
    let SubmitScratch {
        above,
        above_next,
        pieces,
        kept_steps: kept,
        runs,
        split,
        ..
    } = scratch;
    above.clear();
    let mut steps = std::mem::take(&mut staged.steps);
    kept.clear();
    kept.reserve(steps.len());
    while let Some(step) = steps.pop() {
        if steps.len() < min_step {
            kept.push(step);
            continue;
        }
        match step {
            Step::Draws(batch) => cull_draws_step(
                &mut staged.draws,
                &mut staged.culled_draws,
                &mut staged.split_draws,
                None,
                batch,
                size,
                above,
                &[],
                None,
                None,
                false,
                runs,
                split,
                kept,
            ),
            Step::Material(mut material) => {
                let is_anchor = staged.glasses[material.record as usize].is_anchor();
                let reads_target = material.fresh
                    && material.frozen.is_none()
                    && material.chain_from.is_none()
                    && material.direct_source.is_none();
                let needed_by_above = kept.iter().any(|s| {
                    matches!(
                        s,
                        Step::Material(other)
                            if other.shared_with_leader == Some(material.record)
                                || other
                                    .chain_from
                                    .is_some_and(|c| c.parent_record == material.record)
                    )
                });
                if is_anchor || reads_target {
                    if !is_anchor {
                        let bounds = staged.material_bounds(&material, size);
                        match clip_against(above, bounds, split) {
                            Some((_, 0)) => {
                                if !needed_by_above {
                                    staged.culled_materials += 1;
                                    staged.dropped_fresh.push(material.record);
                                    if let Some(window) = &material.window {
                                        staged.draws[window.draw as usize].hide();
                                    }
                                    continue;
                                }
                                // Keep the step so its frost is built for the
                                // chained/shared material above, but skip
                                // drawing its own occluded glass/window.
                                material.visible.clear();
                                material.visible.push([0, 0, 0, 0]);
                            }
                            Some((pieces, len)) => {
                                material.visible.clear();
                                material.visible.extend_from_slice(&pieces[..len]);
                            }
                            None => {}
                        }
                    }
                    // An anchor draws nothing, but its step makes a fresh frost
                    // of its group whether that frost reads the target, chains
                    // off a frost below or samples a source: the members draw
                    // it, and the cache keeps it as made.
                    if !is_anchor || (material.frost.is_some() && material.fresh) {
                        if reads_target {
                            // Covers collected so far sit above this fresh
                            // frost, so subtract its read region from them so
                            // everything below still renders what it reads.
                            let region = material.plan.region;
                            above_next.clear();
                            above_next.reserve(above.len());
                            for cover in above.drain(..) {
                                subtract_rect_i32(cover, region, pieces, above_next);
                            }
                            std::mem::swap(above, above_next);
                        }
                        kept.push(Step::Material(material));
                    }
                    continue;
                }
                let bounds = staged.material_bounds(&material, size);
                match clip_against(above, bounds, split) {
                    Some((_, 0)) => {
                        if !needed_by_above {
                            staged.culled_materials += 1;
                            if let Some(window) = &material.window {
                                staged.draws[window.draw as usize].hide();
                            }
                            continue;
                        }
                        material.visible.clear();
                        material.visible.push([0, 0, 0, 0]);
                    }
                    Some((pieces, len)) => {
                        material.visible.clear();
                        material.visible.extend_from_slice(&pieces[..len]);
                    }
                    None => {}
                }
                let glass = &staged.glasses[material.record as usize];
                if let Some(window) = &material.window {
                    if window.layers.is_none() && window.image.ycbcr.is_none() {
                        let covers = staged.draws[window.draw as usize]
                            .window_glass_opaque_covers(glass, window.opaque_surface, size);
                        for cover in covers.into_iter().flatten() {
                            push_cover(above, cover);
                        }
                    }
                } else if glass.is_opaque_flat() {
                    let mut pushed = false;
                    for cover in glass
                        .opaque_inscribed_rects(&staged.clips, &staged.edges, size)
                        .into_iter()
                        .flatten()
                    {
                        push_cover(above, cover);
                        pushed = true;
                    }
                    if !pushed
                        && let Some(cover) = staged.flat_covers[material.record as usize]
                    {
                        push_cover(above, cover);
                    }
                }
                kept.push(Step::Material(material));
            }
            Step::Shapes { first, count } => cull_direct_step(
                &mut staged.shapes,
                &mut staged.culled_draws,
                &mut staged.split_draws,
                None,
                &staged.output_from_scene,
                &staged.clips,
                &staged.edges,
                true,
                first,
                count,
                size,
                above,
                None,
                &[],
                false,
                steps.is_empty(),
                runs,
                split,
                |r_first, r_count| {
                    kept.push(Step::Shapes {
                        first: r_first,
                        count: r_count,
                    });
                },
            ),
            Step::TexQuads {
                image,
                nearest,
                first,
                count,
                content,
            } => cull_direct_step(
                &mut staged.tex_quads,
                &mut staged.culled_draws,
                &mut staged.split_draws,
                None,
                &staged.output_from_scene,
                &staged.clips,
                &staged.edges,
                false,
                first,
                count,
                size,
                above,
                None,
                &[],
                false,
                false,
                runs,
                split,
                |r_first, r_count| {
                    kept.push(Step::TexQuads {
                        image: Arc::clone(&image),
                        nearest,
                        first: r_first,
                        count: r_count,
                        content,
                    });
                },
            ),
        }
    }
    kept.reverse();
    // Remap `chain_from.parent_step` indices if steps shifted during culling
    // or shape/quad splitting.
    if kept
        .iter()
        .any(|s| matches!(s, Step::Material(m) if m.chain_from.is_some()))
    {
        for idx in 0..kept.len() {
            let Some(parent_record) = (match &kept[idx] {
                Step::Material(m) => m.chain_from.map(|c| c.parent_record),
                _ => None,
            }) else {
                continue;
            };
            let new_parent = kept[..idx].iter().position(|s| {
                matches!(s, Step::Material(p) if p.record == parent_record)
            });
            if let Step::Material(m) = &mut kept[idx] {
                if let Some(parent_step) = new_parent {
                    if let Some(chain) = &mut m.chain_from {
                        chain.parent_step = parent_step;
                    }
                } else {
                    m.chain_from = None;
                }
            }
        }
    }
    staged.steps = std::mem::replace(kept, steps);
}

/// Folds an immediately-following unclipped solid translucent rectangle (such
/// as a shade or drawer backing tint) into a standalone opaque glass's
/// `GlassFlatPass.overlay` inside its flat interior, subtracting the flat
/// interior from the rectangle so only the narrow bevel border strips draw.
/// Steps below `min_step` (hardware underlay prefix) are left untouched.
fn fold_glass_flat_overlays_from_with_scratch(
    staged: &mut Staged,
    size: (u32, u32),
    min_step: usize,
    scratch: &mut SubmitScratch,
) {
    if !is_axis_aligned(&staged.output_from_scene) || staged.glasses.is_empty() {
        return;
    }
    staged.ensure_flat_covers(size);
    let m = staged.output_from_scene.0;
    let target = [0, 0, size.0 as i32, size.1 as i32];
    staged.flat_overlays.clear();
    staged.flat_overlays.resize(staged.glasses.len(), [0.0; 4]);

    let mut old_steps = std::mem::take(&mut staged.steps);
    let SubmitScratch {
        kept_steps: new_steps,
        split,
        ..
    } = scratch;
    new_steps.clear();
    new_steps.reserve(old_steps.len() + 4);
    let mut iter = old_steps.drain(..).enumerate().peekable();
    while let Some((step_idx, step)) = iter.next() {
        if step_idx < min_step {
            new_steps.push(step);
            continue;
        }
        let mut full_glass_fold: Option<(u32, [f32; 4], [f32; 4], ClipSpan, [f32; 4])> = None;
        let mut flat_fold: Option<(u32, [i32; 4])> = None;
        if let Step::Material(mat) = &step
            && mat.window.is_none()
            && mat.frozen.is_none()
            && mat.visible.is_empty()
        {
            let g = &staged.glasses[mat.record as usize];
            if g.is_opaque_flat() && !g.has_overlay() {
                if g.is_mode_glass()
                    && let Some((g_rect, g_radii)) = g.target_glass_shape()
                {
                    full_glass_fold =
                        Some((mat.record, g_rect, g_radii, g.clip_span(), g.quad_bounds()));
                }
                if let Some(fr) = staged.flat_covers[mat.record as usize]
                    && (i64::from(fr[2] - fr[0]) * i64::from(fr[3] - fr[1])) >= 64 * 64
                {
                    flat_fold = Some((mat.record, fr));
                }
            }
        }
        new_steps.push(step);
        if full_glass_fold.is_none() && flat_fold.is_none() {
            continue;
        }
        let Some(&(_, Step::Shapes { first, count })) = iter.peek() else {
            continue;
        };
        // Full-glass overlay fold: when the first overlapping shape after a
        // standalone `MODE_GLASS` is a matching translucent AA filled RRect
        // with identical clips, fold it directly into `Glass.overlay`
        // (`FEATURE_OVERLAY`, mathematically identical pixel-for-pixel
        // including the 1px AA edge), eliminating the entire Shape draw.
        if let Some((record, g_rect, g_radii, g_clips, g_quad)) = full_glass_fold {
            let g_bounds = record::pixels_intersect(
                [
                    g_quad[0].floor() as i32 - 1,
                    g_quad[1].floor() as i32 - 1,
                    g_quad[2].ceil() as i32 + 1,
                    g_quad[3].ceil() as i32 + 1,
                ],
                target,
            );
            let affine = m[6] == 0.0 && m[7] == 0.0 && m[8] == 1.0;
            let upright = affine && m[1] == 0.0 && m[3] == 0.0 && m[0] != 0.0 && m[4] != 0.0;
            let turned = affine && m[0] == 0.0 && m[4] == 0.0 && m[1] != 0.0 && m[3] != 0.0;
            if (upright || turned) && !record::pixels_empty(g_bounds) {
                let mut matched_full: Option<(u32, [f32; 4])> = None;
                for si in first..first + count {
                    let sh = staged.shapes[si as usize];
                    if sh.quad == [0.0; 4] {
                        continue;
                    }
                    let (bf, bi) = scene_quad_to_target(&staged.output_from_scene, sh.quad);
                    let b = record::pixels_intersect(bi, target);
                    if !record::pixels_overlap(b, g_bounds) {
                        continue;
                    }
                    // First shape overlapping this glass: fold if it is a
                    // matching translucent filled RRect (AA or non-AA clipped
                    // by the glass's own rounded boundary) with equivalent
                    // remaining clips.
                    let sh_scene_radii = [
                        [sh.radii_top[0], sh.radii_top[1]],
                        [sh.radii_top[2], sh.radii_top[3]],
                        [sh.radii_bottom[0], sh.radii_bottom[1]],
                        [sh.radii_bottom[2], sh.radii_bottom[3]],
                    ];
                    let g_clip_slice = &staged.clips
                        [g_clips.first as usize..(g_clips.first + g_clips.count) as usize];
                    let sh_clip_slice = &staged.clips
                        [sh.aux[0] as usize..(sh.aux[0] + sh.flags[1]) as usize];
                    let clips_match = sh_clip_slice
                        .iter()
                        .filter(|cl| !cl.encloses_scene_rrect(sh.rect, sh_scene_radii))
                        .eq(g_clip_slice.iter());
                    let a = sh.effective_alpha();
                    if sh.flags[0] == record::SHAPE_KIND_RRECT
                        && sh.flags[2] == 0
                        && sh.params0[0] <= 0.0
                        && clips_match
                        && a > 0.0
                        && a < 1.0 - 1e-4
                    {
                        let (sh_rect, _) = scene_quad_to_target(&staged.output_from_scene, sh.rect);
                        let rect_matches = (0..4).all(|k| (sh_rect[k] - g_rect[k]).abs() <= 0.15);
                        let target_f = [0.0, 0.0, size.0 as f32, size.1 as f32];
                        let quad_covered = record::intersect(bf, target_f)
                            .is_some_and(|bf_vis| {
                                (0..4).all(|k| (bf_vis[k] - g_quad[k]).abs() <= 1.5)
                            });
                        let scene_corner = |sr: bool, sb: bool| match (sr, sb) {
                            (false, false) => sh_scene_radii[0],
                            (true, false) => sh_scene_radii[1],
                            (true, true) => sh_scene_radii[2],
                            (false, true) => sh_scene_radii[3],
                        };
                        let sh_radii = if upright {
                            let (sx, sy) = (m[0].abs(), m[4].abs());
                            let (fx, fy) = (m[0] < 0.0, m[4] < 0.0);
                            let map = |sr: bool, sb: bool| {
                                let [rx, ry] = scene_corner(sr, sb);
                                [rx * sx, ry * sy]
                            };
                            [
                                map(fx, fy),
                                map(!fx, fy),
                                map(!fx, !fy),
                                map(fx, !fy),
                            ]
                        } else {
                            // tx = m[1] * sy + m[2], ty = m[3] * sx + m[5]
                            let (sx, sy) = (m[1].abs(), m[3].abs());
                            let (fx, fy) = (m[1] < 0.0, m[3] < 0.0);
                            let map = |sr: bool, sb: bool| {
                                let [rx, ry] = scene_corner(sr, sb);
                                [ry * sx, rx * sy]
                            };
                            [
                                map(fy, fx),
                                map(fy, !fx),
                                map(!fy, !fx),
                                map(!fy, fx),
                            ]
                        };
                        let radii_match = sh_radii
                            .into_iter()
                            .zip(g_radii)
                            .all(|([rx, ry], gr)| (rx - gr).abs() <= 0.15 && (ry - gr).abs() <= 0.15);
                        if rect_matches && quad_covered && radii_match {
                            let op = sh.params0[3];
                            matched_full = Some((
                                si,
                                [sh.color[0] * op, sh.color[1] * op, sh.color[2] * op, a],
                            ));
                        }
                    }
                    break;
                }
                if let Some((si, premul)) = matched_full {
                    staged.glasses[record as usize].set_overlay(premul);
                    staged.shapes[si as usize].quad = [0.0; 4];
                    continue;
                }
            }
        }
        let Some((record, flat_rect)) = flat_fold else {
            continue;
        };
        let mut folded_at: Option<(u32, bool, [f32; 4])> = None;
        for si in first..first + count {
            let sh = staged.shapes[si as usize];
            if sh.quad == [0.0; 4] {
                continue;
            }
            let (bf, bi) = scene_quad_to_target(&staged.output_from_scene, sh.quad);
            let b = record::pixels_intersect(bi, target);
            if !record::pixels_overlap(b, flat_rect) {
                continue;
            }
            // First shape in paint order overlapping `flat_rect`: fold it if it
            // is an unclipped solid translucent rectangle covering `flat_rect`.
            if sh.is_flat_solid_rect() {
                let op = sh.params0[3];
                let a = sh.effective_alpha();
                if a > 0.0
                    && a < 1.0 - 1e-4
                    && let Some(inner) = record::intersect(sh.rect, sh.quad)
                {
                    let cover =
                        scene_rect_inner_cover(&staged.output_from_scene, inner, target);
                    if record::pixels_contain(cover, flat_rect) {
                        let premul = [
                            sh.color[0] * op,
                            sh.color[1] * op,
                            sh.color[2] * op,
                            a,
                        ];
                        if record::pixels_contain(flat_rect, b) {
                            folded_at = Some((si, true, premul));
                        } else if visible_rect_pieces_with_scratch(
                            bf,
                            size,
                            &[flat_rect],
                            &[],
                            split,
                        ) {
                            split.scene_pieces.clear();
                            split.scene_pieces.extend(
                                split
                                    .pieces
                                    .iter()
                                    .filter_map(|&p| target_piece_to_scene(m, sh.quad, p)),
                            );
                            if !split.scene_pieces.is_empty() {
                                folded_at = Some((si, false, premul));
                            }
                        }
                    }
                }
            }
            break;
        }
        if let Some((si, fully_covered, premul)) = folded_at {
            let _ = iter.next();
            staged.flat_overlays[record as usize] = premul;
            if fully_covered {
                staged.shapes[si as usize].quad = [0.0; 4];
                new_steps.push(Step::Shapes { first, count });
            } else if split.scene_pieces.len() == 1 {
                staged.shapes[si as usize].quad = split.scene_pieces[0];
                new_steps.push(Step::Shapes { first, count });
            } else {
                let sh = staged.shapes[si as usize];
                let extra_first = staged.shapes.len() as u32;
                staged.shapes[si as usize].quad = split.scene_pieces[0];
                for &sp in &split.scene_pieces[1..] {
                    let mut piece = sh;
                    piece.quad = sp;
                    staged.shapes.push(piece);
                }
                let end = first + count;
                new_steps.push(Step::Shapes {
                    first,
                    count: si - first + 1,
                });
                new_steps.push(Step::Shapes {
                    first: extra_first,
                    count: split.scene_pieces.len() as u32 - 1,
                });
                if si + 1 < end {
                    new_steps.push(Step::Shapes {
                        first: si + 1,
                        count: end - (si + 1),
                    });
                }
            }
        }
    }
    drop(iter);
    staged.steps = std::mem::replace(new_steps, old_steps);
}

/// [`plan_direct_source_frosts_from`] without a hardware underlay.
#[cfg(test)]
fn plan_direct_source_frosts(staged: &mut Staged, size: (u32, u32)) {
    plan_direct_source_frosts_with(staged, size, None, true, true);
}

/// Identifies fresh compute frosts whose entire read region sits directly over
/// a single opaque upright client window (or opaque texture/slice draw) with
/// no intervening draws, shapes, or materials overlapping `plan.region` (other
/// than uniform translucent dim scrims peeled into `Glass`'s frost affine).
///
/// Marks `m.direct_source = Some(...)` so `frost_downsample.comp` /
/// `frost_fused.comp` sample the client/source image directly without drawing
/// it to the render target or backdrop buffer first. With a hardware
/// `underlay` (`(split_step, image)`), a frost at or above `split_step` that
/// finds nothing in between samples the baked underlay image instead.
#[cfg(test)]
fn plan_direct_source_frosts_from(
    staged: &mut Staged,
    size: (u32, u32),
    underlay: Option<(usize, &Arc<Image>)>,
) {
    plan_direct_source_frosts_with(staged, size, underlay, true, true);
}

fn plan_direct_source_frosts_with(
    staged: &mut Staged,
    size: (u32, u32),
    underlay: Option<(usize, &Arc<Image>)>,
    require_frost: bool,
    allow_dim: bool,
) {
    for step in &mut staged.steps {
        if let Step::Material(m) = step
            && !m.direct_source.as_ref().is_some_and(|s| s.preplanned)
        {
            m.direct_source = None;
        }
    }
    if staged.glasses.is_empty() {
        return;
    }
    let axis_aligned = is_axis_aligned(&staged.output_from_scene);
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let scene_from_target = staged.output_from_scene.inverse().map(|m| {
        [
            [m.0[0], m.0[1], m.0[2], 0.0],
            [m.0[3], m.0[4], m.0[5], 0.0],
            [m.0[6], m.0[7], m.0[8], 0.0],
        ]
    });
    let step_count = staged.steps.len();
    let underlay_split = underlay.map_or(0, |(split, _)| split);
    for m_idx in 0..step_count {
        let (m_record, region, can_peel_dim, corner_boxes) = match &staged.steps[m_idx] {
            Step::Material(m)
                if m.fresh
                    && m.frozen.is_none()
                    && m.chain_from.is_none()
                    && m.direct_source.is_none()
                    && (!require_frost || m.frost.is_some())
                    && material::uses_fused_compute(&m.plan) =>
            {
                let peel = allow_dim
                    && axis_aligned
                    && (m.window.is_some()
                        || staged
                            .backdrop_tokens
                            .get(m.record as usize)
                            .copied()
                            .flatten()
                            .is_none());
                let corners = m
                    .window
                    .as_ref()
                    .and_then(|w| staged.draws[w.draw as usize].rounded_corner_boxes(size));
                (m.record, m.plan.region, peel, corners)
            }
            _ => continue,
        };
        if record::pixels_empty(region) {
            continue;
        }
        let min_scan = if underlay.is_some() && m_idx >= underlay_split {
            underlay_split
        } else {
            0
        };
        let mut found: Option<DirectFrostSource> = None;
        let mut peeled_dim = DimTransform::IDENTITY;
        let mut blocked = false;
        'scan: for prev_idx in (min_scan..m_idx).rev() {
            match &staged.steps[prev_idx] {
                Step::Material(other) => {
                    if !staged.glasses[other.record as usize].is_anchor()
                        && record::pixels_overlap(staged.material_bounds(other, size), region)
                    {
                        blocked = true;
                        break 'scan;
                    }
                }
                Step::Shapes { first, count } => {
                    for si in (*first..*first + *count).rev() {
                        let sh = &staged.shapes[si as usize];
                        if sh.quad == [0.0; 4] {
                            continue;
                        }
                        let (_, bi) = scene_quad_to_target(&staged.output_from_scene, sh.quad);
                        let b = record::pixels_intersect(bi, target);
                        if !record::pixels_overlap(b, region) {
                            continue;
                        }
                        if let Some(boxes) = corner_boxes
                            && let Some(sft) = scene_from_target.as_ref()
                        {
                            let c = sh.exterior_corner_spandrel(
                                b,
                                sft,
                                &staged.clips,
                                &staged.edges,
                            ) as usize;
                            if (1..=4).contains(&c) && record::pixels_contain(boxes[c - 1], b) {
                                continue;
                            }
                        }
                        if can_peel_dim && sh.is_flat_solid_rect() {
                            let a = sh.effective_alpha().clamp(0.0, 1.0);
                            let op = sh.params0[3].clamp(0.0, 1.0);
                            let bias = [sh.color[0] * op, sh.color[1] * op, sh.color[2] * op];
                            if a <= 0.5
                                && peeled_dim.scale * (1.0 - a) >= 0.5
                                && bias[0] >= 0.0
                                && bias[1] >= 0.0
                                && bias[2] >= 0.0
                                && bias[0] <= a + 1e-6
                                && bias[1] <= a + 1e-6
                                && bias[2] <= a + 1e-6
                                && let Some(inner_scene) = record::intersect(sh.rect, sh.quad)
                                && record::pixels_contain(
                                    scene_rect_inner_cover(
                                        &staged.output_from_scene,
                                        inner_scene,
                                        target,
                                    ),
                                    region,
                                )
                            {
                                peeled_dim = peeled_dim.over(DimTransform {
                                    scale: 1.0 - a,
                                    bias,
                                });
                                continue;
                            }
                        }
                        blocked = true;
                        break 'scan;
                    }
                }
                Step::TexQuads {
                    image,
                    nearest,
                    first,
                    count,
                    ..
                } => {
                    for ti in (*first..*first + *count).rev() {
                        let tq = &staged.tex_quads[ti as usize];
                        if tq.quad == [0.0; 4] {
                            continue;
                        }
                        let (_, bi) = scene_quad_to_target(&staged.output_from_scene, tq.quad);
                        if !record::pixels_overlap(record::pixels_intersect(bi, target), region) {
                            continue;
                        }
                        if !*nearest
                            && image.ycbcr.is_none()
                            && let Some((origin, scale, uv_limits, force_opaque, swap_axes)) = tq
                                .direct_frost_source_map(
                                    &staged.output_from_scene,
                                    &staged.clips,
                                    &staged.edges,
                                    scene_from_target.as_ref(),
                                    region,
                                    size,
                                    image.size,
                                )
                        {
                            found = Some(DirectFrostSource {
                                image: Arc::clone(image),
                                origin,
                                scale,
                                uv_limits,
                                strip: None,
                                force_opaque,
                                swap_axes,
                                preplanned: false,
                            });
                        } else {
                            blocked = true;
                        }
                        break 'scan;
                    }
                }
                Step::Draws(batch) => {
                    for di in (batch.first..batch.first + batch.count).rev() {
                        let draw = &staged.draws[di as usize];
                        if draw.hidden() || !record::pixels_overlap(draw.bounds(size), region) {
                            continue;
                        }
                        if batch.layers.is_none()
                            && batch.image.ycbcr.is_none()
                            && let Some((
                                origin,
                                scale,
                                uv_limits,
                                strip,
                                force_opaque,
                                swap_axes,
                            )) = draw.direct_frost_source_map(
                                &staged.clips,
                                &staged.edges,
                                scene_from_target.as_ref(),
                                region,
                                size,
                                batch.image.size,
                                batch.image.opaque,
                            )
                        {
                            found = Some(DirectFrostSource {
                                image: Arc::clone(&batch.image),
                                origin,
                                scale,
                                uv_limits,
                                strip,
                                force_opaque,
                                swap_axes,
                                preplanned: false,
                            });
                        } else {
                            blocked = true;
                        }
                        // Either we matched the topmost opaque covering draw
                        // (everything below it is hidden) or an incompatible
                        // overlapping draw sits in front of anything lower.
                        break 'scan;
                    }
                }
            }
        }
        if found.is_none()
            && !blocked
            && let Some((split_step, u_img)) = underlay
            && m_idx >= split_step
            && u_img.copyable
            && u_img.size == size
        {
            let (tw, th) = (size.0 as f32, size.1 as f32);
            found = Some(DirectFrostSource {
                image: Arc::clone(u_img),
                origin: [0.0, 1.0],
                scale: [1.0 / tw, -1.0 / th],
                uv_limits: [0.5 / tw, 0.5 / th, 1.0 - 0.5 / tw, 1.0 - 0.5 / th],
                strip: None,
                force_opaque: true,
                swap_axes: false,
                preplanned: false,
            });
        }
        if let Some(src) = found {
            if let Step::Material(m) = &mut staged.steps[m_idx] {
                m.direct_source = Some(src);
            }
            if !peeled_dim.approx_eq(DimTransform::IDENTITY) {
                staged.glasses[m_record as usize]
                    .set_frost_affine(peeled_dim.scale, peeled_dim.bias);
                for step in &staged.steps[m_idx + 1..] {
                    if let Step::Material(other) = step
                        && other.shared_with_leader == Some(m_record)
                    {
                        staged.glasses[other.record as usize]
                            .set_frost_affine(peeled_dim.scale, peeled_dim.bias);
                    }
                }
                if let Some(meta) = staged
                    .frost_meta
                    .get_mut(m_record as usize)
                    .and_then(Option::as_mut)
                {
                    meta.dim = DimTransform::IDENTITY;
                }
            }
        }
    }
}

/// [`plan_chained_frosts_from`] over every step.
#[cfg(test)]
fn plan_chained_frosts(staged: &mut Staged, size: (u32, u32)) {
    plan_chained_frosts_with(staged, size, 0, true);
}

/// Identifies fresh stacked materials whose entire blur input is covered by an
/// earlier opaque-flat material (plus optional folded/uniform solid overlays)
/// and marks `chain_from` so `frost_chain.comp` computes them directly from
/// the parent's finished frost tile without splitting the main render pass or
/// re-downsampling the full-resolution target. Steps below `min_step` (a
/// hardware underlay prefix) are neither chained nor used as parents.
fn plan_chained_frosts_from(staged: &mut Staged, size: (u32, u32), min_step: usize) {
    plan_chained_frosts_with(staged, size, min_step, true);
}

fn child_outputs_within_parent(
    staged: &Staged,
    child_record: u32,
    parent_glass: &record::Glass,
    size: (u32, u32),
) -> bool {
    let mut any = false;
    if !staged.glasses[child_record as usize].is_anchor() {
        let out = staged.outputs[child_record as usize];
        if !record::pixels_empty(out) {
            if !parent_glass.opaque_contains_rect(&staged.clips, &staged.edges, out, size) {
                return false;
            }
            any = true;
        }
    }
    for step in &staged.steps {
        let Step::Material(other) = step else {
            continue;
        };
        if other.shared_with_leader != Some(child_record)
            || staged.glasses[other.record as usize].is_anchor()
        {
            continue;
        }
        let out = staged.outputs[other.record as usize];
        if !record::pixels_empty(out) {
            if !parent_glass.opaque_contains_rect(&staged.clips, &staged.edges, out, size) {
                return false;
            }
            any = true;
        }
    }
    any
}

/// Diagnostic helper used only when `DENIAL_STAGECRAFT_FRAME_LOG=1` is enabled:
/// reports why a fresh material sitting after an earlier material did not chain.
fn diagnose_chain_reject(staged: &Staged, child_idx: usize, size: (u32, u32)) -> Option<&'static str> {
    let Step::Material(child) = &staged.steps[child_idx] else {
        return None;
    };
    let parent_idx = (0..child_idx)
        .rev()
        .find(|&idx| matches!(staged.steps[idx], Step::Material(_)))?;
    if !is_axis_aligned(&staged.output_from_scene) {
        return Some("rot");
    }
    if child.frozen.is_some() || child.window.is_some() {
        return Some("cwin");
    }
    if !material::uses_chain_compute(&child.plan) {
        return Some("cplan");
    }
    let Step::Material(parent) = &staged.steps[parent_idx] else {
        return None;
    };
    if parent.frozen.is_some() || parent.window.is_some() {
        return Some("pwin");
    }
    if parent.frost.is_none() {
        return Some("pfrost");
    }
    if !parent.visible.is_empty() {
        return Some("pvis");
    }
    let parent_glass = &staged.glasses[parent.record as usize];
    if !parent_glass.is_opaque_flat() || parent_glass.is_shaped_blur() {
        return Some("pmode");
    }
    let Some(flat_rect) = staged
        .flat_covers
        .get(parent.record as usize)
        .copied()
        .flatten()
    else {
        return Some("noflat");
    };
    let child_region = child.plan.region;
    let child_area = i64::from((child_region[2] - child_region[0]).max(0))
        * i64::from((child_region[3] - child_region[1]).max(0));
    let heavy_blur = child.plan.raw_sigma[0].min(child.plan.raw_sigma[1]) >= 16.0;
    if !record::pixels_contain(flat_rect, child_region) {
        if !heavy_blur {
            return Some("light");
        }
        let opaque_ok = parent_glass
            .opaque_quad_cover(&staged.clips, &staged.edges, size)
            .is_some_and(|r| record::pixels_contain(r, child_region))
            || (parent_glass
                .quad_clip_bounds(&staged.clips, &staged.edges, size)
                .is_some_and(|r| record::pixels_contain(r, child_region))
                && child_outputs_within_parent(staged, child.record, parent_glass, size));
        if !opaque_ok {
            return Some("opaq");
        }
        let inter = record::pixels_intersect(flat_rect, child_region);
        let inter_area = i64::from((inter[2] - inter[0]).max(0))
            * i64::from((inter[3] - inter[1]).max(0));
        if inter_area * 5 < child_area * 4 {
            return Some("flat80");
        }
    }
    let (p_sx, p_sy) = material::downsample_steps(&parent.plan);
    let (c_sx, c_sy) = material::downsample_steps(&child.plan);
    if p_sx > c_sx || p_sy > c_sy || c_sx > 2 * p_sx || c_sy > 2 * p_sy {
        return Some("ds");
    }
    let parent_cov = parent.plan.covered();
    let child_cov = child.plan.covered();
    if parent_cov[0] > child_cov[0] + 1e-3
        || parent_cov[1] > child_cov[1] + 1e-3
        || parent_cov[2] < child_cov[2] - 1e-3
        || parent_cov[3] < child_cov[3] - 1e-3
    {
        return Some("cov");
    }
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let parent_folded = staged
        .flat_overlays
        .get(parent.record as usize)
        .copied()
        .unwrap_or([0.0; 4]);
    let mut extra_overlay = [0.0f32; 4];
    for mid in &staged.steps[parent_idx + 1..child_idx] {
        match mid {
            Step::Draws(batch) => {
                for di in batch.first..batch.first + batch.count {
                    let d = &staged.draws[di as usize];
                    if !d.hidden() && record::pixels_overlap(d.bounds(size), child_region) {
                        return Some("draw");
                    }
                }
            }
            Step::TexQuads { first, count, .. } => {
                for ti in *first..*first + *count {
                    let tq = &staged.tex_quads[ti as usize];
                    if tq.quad == [0.0; 4] {
                        continue;
                    }
                    let (_, bi) = scene_quad_to_target(&staged.output_from_scene, tq.quad);
                    if record::pixels_overlap(record::pixels_intersect(bi, target), child_region) {
                        return Some("tex");
                    }
                }
            }
            Step::Material(m) => {
                if !staged.glasses[m.record as usize].is_anchor()
                    && record::pixels_overlap(staged.outputs[m.record as usize], child_region)
                {
                    return Some("mat");
                }
            }
            Step::Shapes { first, count } => {
                for si in *first..*first + *count {
                    let sh = staged.shapes[si as usize];
                    if sh.quad == [0.0; 4] {
                        continue;
                    }
                    let (bf, bi) = scene_quad_to_target(&staged.output_from_scene, sh.quad);
                    let b = record::pixels_intersect(bi, target);
                    if !record::pixels_overlap(b, child_region) {
                        continue;
                    }
                    if !sh.is_flat_solid_rect() {
                        return Some("sh_kind");
                    }
                    let op = sh.params0[3];
                    let a = sh.effective_alpha();
                    let premul = [sh.color[0] * op, sh.color[1] * op, sh.color[2] * op, a];
                    let outside_flat = bf[2] <= flat_rect[0] as f32 + 1.0
                        || bf[0] >= flat_rect[2] as f32 - 1.0
                        || bf[3] <= flat_rect[1] as f32 + 1.0
                        || bf[1] >= flat_rect[3] as f32 - 1.0;
                    if parent_folded[3] > 0.0
                        && extra_overlay[3] == 0.0
                        && outside_flat
                        && (0..4).all(|k| (premul[k] - parent_folded[k]).abs() <= 1e-4)
                    {
                        continue;
                    }
                    if a > 0.0
                        && a < 1.0 - 1e-4
                        && let Some(inner) = record::intersect(sh.rect, sh.quad)
                        && record::pixels_contain(
                            scene_rect_inner_cover(&staged.output_from_scene, inner, target),
                            child_region,
                        )
                    {
                        let keep = 1.0 - a;
                        extra_overlay = [
                            premul[0] + extra_overlay[0] * keep,
                            premul[1] + extra_overlay[1] * keep,
                            premul[2] + extra_overlay[2] * keep,
                            a + extra_overlay[3] * keep,
                        ];
                        continue;
                    }
                    return Some("sh_rect");
                }
            }
        }
    }
    Some("other")
}

fn plan_chained_frosts_with(
    staged: &mut Staged,
    size: (u32, u32),
    min_step: usize,
    require_frost: bool,
) {
    for step in &mut staged.steps {
        if let Step::Material(m) = step {
            m.chain_from = None;
        }
    }
    if !is_axis_aligned(&staged.output_from_scene) || staged.glasses.len() < 2 {
        return;
    }
    staged.ensure_flat_covers(size);
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let step_count = staged.steps.len();

    for child_idx in min_step..step_count {
        let (child_record, child_plan, child_region, child_cov) = match &staged.steps[child_idx] {
            Step::Material(m)
                if m.fresh
                    && m.frozen.is_none()
                    && m.window.is_none()
                    && m.direct_source.is_none()
                    && (!require_frost || m.frost.is_some())
                    && material::uses_chain_compute(&m.plan) =>
            {
                (m.record, m.plan, m.plan.region, m.plan.covered())
            }
            _ => continue,
        };
        let (c_sx, c_sy) = material::downsample_steps(&child_plan);
        let child_area =
            i64::from((child_region[2] - child_region[0]).max(0))
                * i64::from((child_region[3] - child_region[1]).max(0));
        if child_area <= 0 {
            continue;
        }
        let heavy_blur = child_plan.raw_sigma[0].min(child_plan.raw_sigma[1]) >= 16.0;

        let mut found = None;
        for parent_idx in (min_step..child_idx).rev() {
            let (parent_record, parent_plan) = match &staged.steps[parent_idx] {
                Step::Material(p)
                    if p.frozen.is_none()
                        && p.window.is_none()
                        && (!require_frost || p.frost.is_some())
                        && p.visible.is_empty() =>
                {
                    (p.record, p.plan)
                }
                _ => continue,
            };
            let parent_glass = &staged.glasses[parent_record as usize];
            if !parent_glass.is_opaque_flat() || parent_glass.is_shaped_blur() {
                continue;
            }
            let Some(flat_rect) = staged.flat_covers[parent_record as usize] else {
                continue;
            };
            let strict_flat = record::pixels_contain(flat_rect, child_region);
            if !strict_flat {
                if !heavy_blur {
                    continue;
                }
                let opaque_ok = parent_glass
                    .opaque_quad_cover(&staged.clips, &staged.edges, size)
                    .is_some_and(|opaque_rect| record::pixels_contain(opaque_rect, child_region))
                    || (parent_glass
                        .quad_clip_bounds(&staged.clips, &staged.edges, size)
                        .is_some_and(|outer_rect| record::pixels_contain(outer_rect, child_region))
                        && child_outputs_within_parent(
                            staged,
                            child_record,
                            parent_glass,
                            size,
                        ));
                if !opaque_ok {
                    continue;
                }
                let inter = record::pixels_intersect(flat_rect, child_region);
                let inter_area = i64::from((inter[2] - inter[0]).max(0))
                    * i64::from((inter[3] - inter[1]).max(0));
                if inter_area * 5 < child_area * 4 {
                    continue;
                }
            }
            let (p_sx, p_sy) = material::downsample_steps(&parent_plan);
            if p_sx > c_sx || p_sy > c_sy || c_sx > 2 * p_sx || c_sy > 2 * p_sy {
                continue;
            }
            let parent_cov = parent_plan.covered();
            if parent_cov[0] > child_cov[0] + 1e-3
                || parent_cov[1] > child_cov[1] + 1e-3
                || parent_cov[2] < child_cov[2] - 1e-3
                || parent_cov[3] < child_cov[3] - 1e-3
            {
                continue;
            }

            let parent_folded = staged
                .flat_overlays
                .get(parent_record as usize)
                .copied()
                .unwrap_or([0.0; 4]);
            let mut extra_overlay = [0.0f32; 4];
            let mut blocked = false;
            for mid in &staged.steps[parent_idx + 1..child_idx] {
                match mid {
                    Step::Draws(batch) => {
                        for di in batch.first..batch.first + batch.count {
                            let d = &staged.draws[di as usize];
                            if !d.hidden() && record::pixels_overlap(d.bounds(size), child_region) {
                                blocked = true;
                                break;
                            }
                        }
                    }
                    Step::TexQuads { first, count, .. } => {
                        for ti in *first..*first + *count {
                            let tq = &staged.tex_quads[ti as usize];
                            if tq.quad == [0.0; 4] {
                                continue;
                            }
                            let (_, bi) =
                                scene_quad_to_target(&staged.output_from_scene, tq.quad);
                            if record::pixels_overlap(
                                record::pixels_intersect(bi, target),
                                child_region,
                            ) {
                                blocked = true;
                                break;
                            }
                        }
                    }
                    Step::Material(m) => {
                        if staged.glasses[m.record as usize].is_anchor() {
                            continue;
                        }
                        let mb = staged.outputs[m.record as usize];
                        if record::pixels_overlap(mb, child_region) {
                            blocked = true;
                            break;
                        }
                    }
                    Step::Shapes { first, count } => {
                        for si in *first..*first + *count {
                            let sh = staged.shapes[si as usize];
                            if sh.quad == [0.0; 4] {
                                continue;
                            }
                            let (bf, bi) =
                                scene_quad_to_target(&staged.output_from_scene, sh.quad);
                            let b = record::pixels_intersect(bi, target);
                            if !record::pixels_overlap(b, child_region) {
                                continue;
                            }
                            if !sh.is_flat_solid_rect() {
                                blocked = true;
                                break;
                            }
                            let op = sh.params0[3];
                            let a = sh.effective_alpha();
                            let premul = [
                                sh.color[0] * op,
                                sh.color[1] * op,
                                sh.color[2] * op,
                                a,
                            ];
                            // Border strips split outside `flat_rect` by
                            // `fold_glass_flat_overlays` share `parent_folded`
                            // and are already evaluated by `parent_flat.overlay`.
                            let outside_flat = bf[2] <= flat_rect[0] as f32 + 1.0
                                || bf[0] >= flat_rect[2] as f32 - 1.0
                                || bf[3] <= flat_rect[1] as f32 + 1.0
                                || bf[1] >= flat_rect[3] as f32 - 1.0;
                            if parent_folded[3] > 0.0
                                && extra_overlay[3] == 0.0
                                && outside_flat
                                && (0..4).all(|k| (premul[k] - parent_folded[k]).abs() <= 1e-4)
                            {
                                continue;
                            }
                            if a > 0.0
                                && a < 1.0 - 1e-4
                                && let Some(inner) = record::intersect(sh.rect, sh.quad)
                                && record::pixels_contain(
                                    scene_rect_inner_cover(&staged.output_from_scene, inner, target),
                                    child_region,
                                )
                            {
                                let keep = 1.0 - a;
                                extra_overlay = [
                                    premul[0] + extra_overlay[0] * keep,
                                    premul[1] + extra_overlay[1] * keep,
                                    premul[2] + extra_overlay[2] * keep,
                                    a + extra_overlay[3] * keep,
                                ];
                                continue;
                            }
                            blocked = true;
                            break;
                        }
                    }
                }
                if blocked {
                    break;
                }
            }
            if !blocked {
                found = Some(FrostChain {
                    parent_step: parent_idx,
                    parent_record,
                    extra_overlay,
                });
                break;
            }
        }
        if let Some(chain) = found
            && let Step::Material(m) = &mut staged.steps[child_idx]
        {
            m.chain_from = Some(chain);
        }
    }
}

/// Reuses cached chained frosts across frames when their parent frost and flat
/// shading did not change (even if the parent sheet slid or resized), and
/// expands a chained group frost once to match a full-screen parent frost so
/// sliding tiles reuse one screen-space chained frost with zero reallocations.
fn resolve_cached_chained_frosts(
    state: &State,
    gpu: &Gpu,
    staged: &mut Staged,
    size: (u32, u32),
    min_step: usize,
) -> Result<(), String> {
    let full_region = [0, 0, size.0 as i32, size.1 as i32];
    let step_count = staged.steps.len();
    for child_idx in min_step..step_count {
        let (child_record, child_plan, chain) = match &staged.steps[child_idx] {
            Step::Material(m) if m.fresh && m.frost.is_some() => match m.chain_from {
                Some(chain) => (m.record, m.plan, chain),
                None => continue,
            },
            _ => continue,
        };
        let (parent_record, parent_plan, parent_made, parent_fresh) =
            match &staged.steps[chain.parent_step] {
                Step::Material(p) => (p.record, p.plan, p.made, p.fresh),
                _ => continue,
            };
        let parent_glass = &staged.glasses[parent_record as usize];
        let mut parent_flat = parent_glass.flat_pass();
        if let Some(&ov) = staged.flat_overlays.get(parent_record as usize)
            && ov[3] > 0.0
        {
            parent_flat.overlay = ov;
        }
        let mut h = record::FastHasher::new();
        h.write_u64(parent_made);
        record::hash_f32_slice(&parent_glass.frost_map(), &mut h);
        record::hash_f32_slice(&parent_flat.frost_limits, &mut h);
        record::hash_f32_slice(&parent_flat.color_r, &mut h);
        record::hash_f32_slice(&parent_flat.color_g, &mut h);
        record::hash_f32_slice(&parent_flat.color_b, &mut h);
        record::hash_f32_slice(&parent_flat.overlay, &mut h);
        record::hash_f32_slice(&[parent_flat.mat_op, parent_flat.op], &mut h);
        h.write_u32(parent_flat.apply_color);
        record::hash_f32_slice(&chain.extra_overlay, &mut h);
        h.write_u32(child_plan.halvings);
        record::hash_f32_slice(&child_plan.sigma, &mut h);
        record::hash_f32_slice(&child_plan.radius, &mut h);
        let chain_fp = h.finish();

        let cache_key = staged
            .frost_meta
            .get(child_record as usize)
            .and_then(|m| m.as_ref())
            .map_or(FrostKey::Record(child_record), |m| m.cache_key);
        let cached = state.frosts.get(&(staged.view_id, cache_key));

        if !parent_fresh
            && let Some(cached) = cached
            && !cached.stale
            && cached.chained_key == Some(chain_fp)
            && cached.plan.covers(&child_plan)
        {
            let frost = Arc::clone(&cached.frost);
            let cached_plan = cached.plan;
            let cached_made = cached.made;
            let storage = frost.last_storage();
            staged.glasses[child_record as usize].place_frost(&cached_plan, storage);
            if let Step::Material(m) = &mut staged.steps[child_idx] {
                m.plan = cached_plan;
                m.frost = Some(Arc::clone(&frost));
                m.fresh = false;
                m.chain_from = None;
                m.below = cached.below;
                m.made = cached_made;
            }
            for step in &mut staged.steps[child_idx + 1..] {
                if let Step::Material(other) = step
                    && other.shared_with_leader == Some(child_record)
                {
                    staged.glasses[other.record as usize].place_frost(&cached_plan, storage);
                    other.plan = cached_plan;
                    other.frost = Some(Arc::clone(&frost));
                    other.fresh = false;
                    other.made = cached_made;
                }
            }
            if let Some(meta) = staged
                .frost_meta
                .get_mut(child_record as usize)
                .and_then(Option::as_mut)
            {
                meta.below_snapshot = Arc::clone(&cached.below_snapshot);
                meta.tracked_hash = cached.tracked_hash;
                meta.dim = cached.dim;
                meta.glass_hash = cached.glass_hash;
                meta.chained_key = Some(chain_fp);
            }
            continue;
        }

        // Expand a chained group frost (or repeating chained frost) once to the
        // parent's full-screen region so sliding children reuse one cached
        // chained frost across the entire animation without reallocating.
        let want_expand = child_plan.halvings >= 2
            && parent_plan.region == full_region
            && child_plan.region != full_region
            && (matches!(cache_key, FrostKey::Group(_))
                || cached.is_some_and(|c| !c.stale && c.chained_key == Some(chain_fp)));
        if want_expand
            && let Some(whole_plan) = child_plan.with_region(full_region, size)
            && whole_plan.covers(&child_plan)
            && material::uses_chain_compute(&whole_plan)
        {
            let p_cov = parent_plan.covered();
            let c_cov = whole_plan.covered();
            if p_cov[0] <= c_cov[0] + 1e-3
                && p_cov[1] <= c_cov[1] + 1e-3
                && p_cov[2] >= c_cov[2] - 1e-3
                && p_cov[3] >= c_cov[3] - 1e-3
            {
                let frost = match cached {
                    Some(c) if c.frost.fits(&whole_plan) => Arc::clone(&c.frost),
                    _ => {
                        staged.frosts_allocated += 1;
                        Arc::new(Frost::with_room(gpu, whole_plan)?)
                    }
                };
                let storage = frost.last_storage();
                staged.glasses[child_record as usize].place_frost(&whole_plan, storage);
                if let Step::Material(m) = &mut staged.steps[child_idx] {
                    m.plan = whole_plan;
                    m.frost = Some(Arc::clone(&frost));
                }
                for step in &mut staged.steps[child_idx + 1..] {
                    if let Step::Material(other) = step
                        && other.shared_with_leader == Some(child_record)
                    {
                        staged.glasses[other.record as usize].place_frost(&whole_plan, storage);
                        other.plan = whole_plan;
                        other.frost = Some(Arc::clone(&frost));
                    }
                }
            }
        }
        if let Some(meta) = staged
            .frost_meta
            .get_mut(child_record as usize)
            .and_then(Option::as_mut)
        {
            meta.chained_key = Some(chain_fp);
        }
    }
    Ok(())
}

#[cfg(test)]
mod retained_scene_tests {
    use super::*;

    fn sample_shm_client(texture_id: i64, revision: u64) -> SampledClient {
        let frame =
            crate::ShmTextureFrame::new_owned(2, 2, revision, vec![0u8; 16]).expect("shm frame");
        SampledClient {
            texture_id,
            generation: revision,
            source: crate::ExternalTextureSource::Shm(frame),
        }
    }

    fn eligible_staged_scene() -> Staged {
        let mut staged = Staged::default();
        staged.view_id = -1;
        staged.scene_revision = 7;
        let sampled = sample_shm_client(42, 1);
        let backing = Backing::of(&sampled.source);
        let bounds = Rect {
            left: 0.0,
            top: 0.0,
            right: 400.0,
            bottom: 300.0,
        };
        let placement = Placement::new(bounds, (2, 2), None).expect("valid placement");
        staged.clients.push(sampled);
        staged.tracked_clients.push(TrackedClientSpec {
            scene_texture_id: 42,
            bounds,
            scene_from_texture: Matrix3::IDENTITY,
            target_bounds: [0, 0, 400, 300],
            draw_index: 0,
            size: (2, 2),
            placement,
            grade: record::ClientGrade::None,
            look: None,
            unseen_textures: Vec::new(),
            kind: TrackedClientKind::Single {
                sampled_texture_id: 42,
                image_ptr: 0x1000,
                opaque: true,
                ycbcr: false,
                generation: 1,
                backing,
            },
        });
        staged
    }

    #[test]
    fn eligibility_accepts_pure_composed_and_rejects_unsafe_scenes() {
        let base = eligible_staged_scene();
        assert!(RetainedScene::is_eligible(&base));

        // Direct-scanout frames belong to Track 3A, not retained composition.
        let mut direct_staged = eligible_staged_scene();
        direct_staged.scene_revision = ENGINE_COMPOSED | 1;
        assert!(!RetainedScene::is_eligible(&direct_staged));

        // GLES-converted clients cannot replay without GLES.
        let mut converted = eligible_staged_scene();
        converted.converted = 1;
        assert!(!RetainedScene::is_eligible(&converted));

        // Layered multi-surface native windows are eligible for pure-Vulkan
        // retained replay without waking Flutter.
        let mut layered = eligible_staged_scene();
        layered.layered = 1;
        assert!(RetainedScene::is_eligible(&layered));

        // Direct-drawn textured quads (e.g. status bar glyphs/icons) are
        // eligible for zero-Flutter scene retention via refcounted Arc<Image>.
        let mut with_tex_quad = eligible_staged_scene();
        with_tex_quad.tex_quads.push(record::TexQuad::image(
            [0.0, 0.0, 10.0, 10.0],
            [0.0, 0.0, 10.0, 10.0],
            (10, 10),
            1.0,
            false,
        ));
        assert!(RetainedScene::is_eligible(&with_tex_quad));

        // Absent clients (for example, a hidden software cursor on touchscreen
        // devices) remain eligible; replay verifies they stay missing and falls
        // back to Flutter as soon as one appears.
        let mut missing = eligible_staged_scene();
        missing.missing_textures.push((
            77,
            Rect {
                left: 0.0,
                top: 0.0,
                right: 32.0,
                bottom: 32.0,
            },
        ));
        assert!(RetainedScene::is_eligible(&missing));

        // Omitted or credited clients still disqualify retention.
        let mut omitted = eligible_staged_scene();
        omitted.omitted.push(sample_shm_client(99, 1));
        assert!(!RetainedScene::is_eligible(&omitted));

        let mut credited = eligible_staged_scene();
        credited.credits.push(sample_shm_client(99, 1));
        assert!(!RetainedScene::is_eligible(&credited));

        // Unseen subsurfaces tracked on a client (such as a covered carrier or
        // hidden placeholder surface) stay eligible once credited 1-to-1.
        let mut unseen_tracked = eligible_staged_scene();
        unseen_tracked.tracked_clients[0].unseen_textures.push(99);
        unseen_tracked.credits.push(sample_shm_client(99, 1));
        assert!(RetainedScene::is_eligible(&unseen_tracked));
        // An additional untracked credit still disqualifies retention.
        unseen_tracked.credits.push(sample_shm_client(100, 1));
        assert!(!RetainedScene::is_eligible(&unseen_tracked));

        // Scenes with no client textures have nothing to replay.
        let mut no_clients = eligible_staged_scene();
        no_clients.clients.clear();
        assert!(!RetainedScene::is_eligible(&no_clients));

        // Direct shapes (pure POD, no borrowed VkImage) remain eligible.
        let mut with_shapes = eligible_staged_scene();
        with_shapes
            .shapes
            .push(record::Shape::rect([0.0, 0.0, 100.0, 50.0], [1.0; 4], false));
        with_shapes.steps.push(Step::Shapes { first: 0, count: 1 });
        assert!(RetainedScene::is_eligible(&with_shapes));
    }

    fn dummy_direct_dmabuf(width: u32, height: u32) -> Dmabuf {
        use smithay::backend::allocator::dmabuf::DmabufFlags;
        let mut builder = Dmabuf::builder(
            (width as i32, height as i32),
            Fourcc::Xrgb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let fd: std::os::fd::OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        assert!(builder.add_plane(fd, 0, width * 4));
        builder.build().expect("dummy dmabuf")
    }

    fn dummy_direct(
        size: (u32, u32),
        overlay: Option<[i32; 4]>,
        strip: Option<[i32; 4]>,
        underlay: Option<(usize, u64)>,
        transparent: bool,
    ) -> plane_candidates::Direct {
        plane_candidates::Direct {
            buffer: plane_candidates::PlaneBuffer {
                dmabuf: dummy_direct_dmabuf(size.0, size.1),
                guard: None,
                source: [0.0, 0.0, size.0 as f32, size.1 as f32],
                target: [0, 0, size.0 as i32, size.1 as i32],
                ycbcr: None,
            },
            overlay,
            overlay_extra: None,
            strip,
            output_height: size.1,
            transparent,
            cover: 0,
            cover_layer: None,
            cover_over_material: false,
            key: None,
            band_keys: [None; plane_candidates::MAX_OVERLAY_BANDS],
            kept: false,
            underlay,
            underlay_baked: false,
            held: None,
        }
    }

    #[test]
    fn eligibility_distinguishes_direct_bypass_strip_and_underlay() {
        let size = (400, 300);
        let whole = [0, 0, 400, 300];
        let strip_rect = [0, 260, 400, 300];

        // Bare client direct scanout belongs to Track 3A direct bypass, not retained replay.
        let mut bare = eligible_staged_scene();
        bare.direct = Some(dummy_direct(size, None, None, None, false));
        assert!(!RetainedScene::is_eligible(&bare));

        // Client + static overlay direct scanout also belongs to direct bypass.
        let mut client_overlay = eligible_staged_scene();
        client_overlay.direct = Some(dummy_direct(size, Some(strip_rect), None, None, true));
        assert!(!RetainedScene::is_eligible(&client_overlay));

        // Inset backing strip + overlay is eligible for retained replay.
        let mut strip = eligible_staged_scene();
        strip.direct = Some(dummy_direct(
            size,
            Some(strip_rect),
            Some(strip_rect),
            None,
            true,
        ));
        assert!(RetainedScene::is_eligible(&strip));

        // Hardware static underlay + transparent single overlay is eligible for retained replay.
        let mut underlay = eligible_staged_scene();
        underlay.direct = Some(dummy_direct(
            size,
            Some(whole),
            None,
            Some((1, 0xCAFE_BABEu64)),
            true,
        ));
        assert!(RetainedScene::is_eligible(&underlay));

        // Malformed underlays (no overlay, opaque overlay, extra band, or strip hybrid) reject.
        let mut ul_no_overlay = eligible_staged_scene();
        ul_no_overlay.direct = Some(dummy_direct(size, None, None, Some((1, 0xCAFE)), true));
        assert!(!RetainedScene::is_eligible(&ul_no_overlay));

        let mut ul_opaque = eligible_staged_scene();
        ul_opaque.direct = Some(dummy_direct(
            size,
            Some(whole),
            None,
            Some((1, 0xCAFE)),
            false,
        ));
        assert!(!RetainedScene::is_eligible(&ul_opaque));

        let mut ul_extra = eligible_staged_scene();
        let mut extra_direct = dummy_direct(size, Some(whole), None, Some((1, 0xCAFE)), true);
        extra_direct.overlay_extra = Some([0, 0, 64, 32]);
        ul_extra.direct = Some(extra_direct);
        assert!(!RetainedScene::is_eligible(&ul_extra));

        let mut ul_strip_hybrid = eligible_staged_scene();
        ul_strip_hybrid.direct = Some(dummy_direct(
            size,
            Some(whole),
            Some(strip_rect),
            Some((1, 0xCAFE)),
            true,
        ));
        assert!(!RetainedScene::is_eligible(&ul_strip_hybrid));
    }

    #[test]
    fn underlay_state_matches_enforces_size_baked_key_and_active_epoch() {
        let size = (1920, 1080);
        let split = 2;
        let key = 0xDEAD_BEEF_1234_5678u64;

        // Exact match passes.
        assert!(underlay_state_matches(
            Some(size),
            Some((key, 10)),
            Some((split, key, 1)),
            size,
            split,
            key
        ));

        // Missing or resized underlay image fails.
        assert!(!underlay_state_matches(
            None,
            Some((key, 10)),
            Some((split, key, 1)),
            size,
            split,
            key
        ));
        assert!(!underlay_state_matches(
            Some((1280, 720)),
            Some((key, 10)),
            Some((split, key, 1)),
            size,
            split,
            key
        ));

        // Missing or stale baked key fails.
        assert!(!underlay_state_matches(
            Some(size),
            None,
            Some((split, key, 1)),
            size,
            split,
            key
        ));
        assert!(!underlay_state_matches(
            Some(size),
            Some((key ^ 1, 10)),
            Some((split, key, 1)),
            size,
            split,
            key
        ));

        // Missing active epoch, mismatched split_step, or mismatched epoch key fails.
        assert!(!underlay_state_matches(
            Some(size),
            Some((key, 10)),
            None,
            size,
            split,
            key
        ));
        assert!(!underlay_state_matches(
            Some(size),
            Some((key, 10)),
            Some((split + 1, key, 1)),
            size,
            split,
            key
        ));
        assert!(!underlay_state_matches(
            Some(size),
            Some((key, 10)),
            Some((split, key ^ 2, 1)),
            size,
            split,
            key
        ));
    }

    #[test]
    fn partly_drawn_underlay_keeps_underlay_retained_while_partly_drawn_and_unaccount_drop_it() {
        let lut = test_lut();
        let size = (400, 300);
        let whole = [0, 0, 400, 300];
        let strip_rect = [0, 260, 400, 300];
        let key = 0x55AA_55AAu64;

        let make_underlay_retained = |view_id: i64| {
            let mut r = populated_retained_scene(view_id, 55, &lut);
            r.size = size;
            r.direct = Some(RetainedDirect {
                kind: RetainedDirectKind::Underlay {
                    split_step: 1,
                    underlay_key: key,
                },
                serial: 3,
                template: dummy_direct(size, Some(whole), None, Some((1, key)), true),
            });
            r
        };
        let make_strip_retained = |view_id: i64| {
            let mut r = populated_retained_scene(view_id, 56, &lut);
            r.size = size;
            r.direct = Some(RetainedDirect {
                kind: RetainedDirectKind::Strip {
                    cover_client_idx: 0,
                    cover_layer_idx: None,
                },
                serial: 4,
                template: dummy_direct(size, Some(strip_rect), Some(strip_rect), None, true),
            });
            r
        };

        let mut state = State::default();
        state.underlay_active_epoch.insert(-1, (1, key, 7));
        state.underlay_overlay_epoch.insert(10, (-1, 7));
        state.set_retained(-1, Some(make_underlay_retained(-1)));

        // `partly_drawn_underlay` retains the underlay scene and active epoch.
        state.partly_drawn_underlay(-1);
        assert!(state.retained.contains_key(&-1));
        assert_eq!(state.underlay_active_epoch.get(&-1), Some(&(1, key, 7)));

        // Non-underlay `partly_drawn` drops an underlay retained scene and clears its epoch.
        state.partly_drawn(-1);
        assert!(!state.retained.contains_key(&-1));
        assert!(!state.underlay_active_epoch.contains_key(&-1));
        assert!(state.underlay_overlay_epoch.is_empty());

        // Conversely, `partly_drawn` keeps a Strip retained scene, whereas
        // `partly_drawn_underlay` drops a Strip retained scene.
        state.set_retained(-2, Some(make_strip_retained(-2)));
        state.partly_drawn(-2);
        assert!(state.retained.contains_key(&-2));
        state.partly_drawn_underlay(-2);
        assert!(!state.retained.contains_key(&-2));

        // `unaccount` always drops an underlay retained scene and clears underlay epochs.
        state.underlay_active_epoch.insert(-3, (1, key, 9));
        state.underlay_overlay_epoch.insert(11, (-3, 9));
        state.set_retained(-3, Some(make_underlay_retained(-3)));
        state.unaccount(-3);
        assert!(!state.retained.contains_key(&-3));
        assert!(!state.underlay_active_epoch.contains_key(&-3));
        assert!(state.underlay_overlay_epoch.is_empty());

        // Without an imported underlay image in `state.underlays`, `underlay_replay_valid` is false.
        state.underlay_baked.insert(-4, (key, 1));
        state.underlay_active_epoch.insert(-4, (1, key, 1));
        assert!(!state.underlay_replay_valid(-4, size, 1, key));
    }

    #[test]
    fn retained_client_tracks_direct_and_native_window_textures() {
        let sampled = sample_shm_client(55, 2);
        let bounds = Rect {
            left: 10.0,
            top: 20.0,
            right: 210.0,
            bottom: 120.0,
        };
        let merged_id = (1_i64 << 62) | 55;
        let client = RetainedClient {
            scene_texture_id: merged_id,
            bounds,
            scene_from_texture: Matrix3::IDENTITY,
            target_bounds: [10, 20, 210, 120],
            visible: true,
            size: (2, 2),
            placement: Placement::new(bounds, (2, 2), None).expect("placement"),
            grade: record::ClientGrade::None,
            look: None,
            unseen_textures: Vec::new(),
            kind: RetainedClientKind::Single {
                sampled_texture_id: 55,
                opaque: true,
                ycbcr: false,
                last_generation: 2,
                last_backing: Backing::of(&sampled.source),
            },
        };
        let retained = RetainedScene {
            id: 1,
            view_id: -1,
            size: (1920, 1080),
            output_from_scene: Matrix3::default(),
            scene_revision: 1,
            draws: Vec::new(),
            glasses: Vec::new(),
            clips: Vec::new(),
            edges: Vec::new(),
            shapes: Vec::new(),
            grad_stops: Vec::new(),
            tex_quads: Vec::new(),
            grades: Vec::new(),
            direct_ndc: Default::default(),
            steps: Vec::new(),
            engine_tokens: Vec::new(),
            backdrop_groups: Vec::new(),
            outputs: Vec::new(),
            slices: Vec::new(),
            shown_textures: vec![55],
            hidden_textures: Vec::new(),
            missing_textures: vec![(
                (1_i64 << 62) | 88,
                Rect {
                    left: 0.0,
                    top: 0.0,
                    right: 32.0,
                    bottom: 32.0,
                },
            )],
            clients: vec![client],
            step_bindings: Vec::new(),
            direct: None,
        };

        assert!(retained.tracks_all_textures(&[55]));
        assert!(retained.tracks_all_textures(&[merged_id]));
        assert!(retained.tracks_all_textures(&[55, merged_id]));
        assert!(!retained.tracks_all_textures(&[]));
        assert!(!retained.tracks_all_textures(&[55, 999]));
        // A dirty missing texture (by scene or surface ID) forces Flutter fallback.
        assert!(!retained.tracks_all_textures(&[55, (1_i64 << 62) | 88]));
        assert!(!retained.tracks_all_textures(&[55, 88]));

        // A layered native window tracks its window ID plus every kept layer's
        // surface texture ID (such as Firefox's root SHM and WebRender DMA-BUF).
        let child = sample_shm_client(58, 3);
        let layered_client = RetainedClient {
            scene_texture_id: merged_id,
            bounds,
            scene_from_texture: Matrix3::IDENTITY,
            target_bounds: [10, 20, 210, 120],
            visible: true,
            size: (2, 2),
            placement: Placement::new(bounds, (2, 2), None).expect("placement"),
            grade: record::ClientGrade::None,
            look: None,
            unseen_textures: vec![61, 62],
            kind: RetainedClientKind::Layered {
                total_layers: 2,
                kept: [true, true, false, false],
                layers: vec![
                    RetainedLayerState {
                        sampled_texture_id: 55,
                        quad: [0.0, 0.0, 2.0, 2.0],
                        uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                        limits: [0.0, 0.0, 1.0, 1.0],
                        opacity: 1.0,
                        grade: record::ClientGrade::None,
                        size: (2, 2),
                        target_bounds: [0, 0, 2, 2],
                        opaque: false,
                        ycbcr: false,
                        planes: None,
                        last_generation: 2,
                        last_backing: Backing::of(&sampled.source),
                    },
                    RetainedLayerState {
                        sampled_texture_id: 58,
                        quad: [0.0, 0.0, 2.0, 2.0],
                        uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                        limits: [0.0, 0.0, 1.0, 1.0],
                        opacity: 1.0,
                        grade: record::ClientGrade::None,
                        size: (2, 2),
                        target_bounds: [0, 0, 2, 2],
                        opaque: false,
                        ycbcr: false,
                        planes: None,
                        last_generation: 3,
                        last_backing: Backing::of(&child.source),
                    },
                ],
            },
        };
        assert!(layered_client.tracks_texture(merged_id));
        assert!(layered_client.tracks_texture(55));
        assert!(layered_client.tracks_texture(58));
        assert!(layered_client.tracks_texture(61));
        assert!(layered_client.tracks_texture(62));
        assert!(!layered_client.tracks_texture(99));
    }

    #[test]
    fn layers_cover_whole_recognizes_tiling_opaque_pairs() {
        let uv = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let limits = [0.0, 0.0, 1.0, 1.0];
        let layer = |quad: [f32; 4], opacity: f32| record::Layer {
            quad,
            uv,
            limits,
            opacity,
        };
        let size = (1220, 2712);
        // Single full-window opaque layer covers whole.
        assert!(layers_cover_whole(
            &[(true, layer([0.0, 0.0, 1220.0, 2712.0], 1.0))],
            size,
        ));
        // Two vertically tiling opaque layers (top chrome + WebRender page) cover whole.
        assert!(layers_cover_whole(
            &[
                (true, layer([0.0, 0.0, 1220.0, 190.0], 1.0)),
                (true, layer([0.0, 190.0, 1220.0, 2712.0], 1.0)),
            ],
            size,
        ));
        // Gap between the two layers does not cover whole.
        assert!(!layers_cover_whole(
            &[
                (true, layer([0.0, 0.0, 1220.0, 180.0], 1.0)),
                (true, layer([0.0, 190.0, 1220.0, 2712.0], 1.0)),
            ],
            size,
        ));
        // Non-opaque top layer + opaque bottom layer does not cover whole.
        assert!(!layers_cover_whole(
            &[
                (false, layer([0.0, 0.0, 1220.0, 2712.0], 1.0)),
                (true, layer([0.0, 190.0, 1220.0, 2712.0], 1.0)),
            ],
            size,
        ));
    }

    #[test]
    fn invalidation_releases_retained_slice_arcs_for_reclamation() {
        let key = SliceKey {
            allocation: 7,
            generation: 1,
        };
        let slice_image = Arc::new(123u32);
        let retained_ref = Arc::clone(&slice_image);
        let mut slices = HashMap::default();
        slices.insert(
            key.allocation,
            Slice {
                image: slice_image,
                engine_ref: true,
                last_serial: 4,
            },
        );
        let mut scratch = Vec::new();

        // Engine drops its reference and submission 4 finishes, but the
        // retained scene still holds an Arc reference so the slice must not
        // be recycled yet.
        let retired = retire_slices(&mut slices, vec![key], &[], 4, &mut scratch);
        assert!(retired.is_empty());
        assert!(slices.contains_key(&key.allocation));

        // Dropping the retained scene releases its Arc; the next reap reclaims
        // the slice uniquely so SlicePool can reuse it.
        drop(retained_ref);
        let retired = retire_slices(&mut slices, Vec::new(), &[], 4, &mut scratch);
        assert_eq!(retired.len(), 1);
        assert!(!slices.contains_key(&key.allocation));
        assert_eq!(Arc::try_unwrap(retired.into_iter().next().unwrap()), Ok(123u32));
    }

    fn test_lut() -> Arc<Lut> {
        Arc::new(Lut {
            size: 2,
            title: None,
            texels: vec![0.0; 32],
        })
    }

    fn populated_retained_scene(view_id: i64, texture_id: i64, lut: &Arc<Lut>) -> RetainedScene {
        let sampled = sample_shm_client(texture_id, 3);
        let bounds = Rect {
            left: 10.0,
            top: 20.0,
            right: 210.0,
            bottom: 120.0,
        };
        let client = RetainedClient {
            scene_texture_id: texture_id,
            bounds,
            scene_from_texture: Matrix3::IDENTITY,
            target_bounds: [10, 20, 210, 120],
            visible: true,
            size: (2, 2),
            placement: Placement::new(bounds, (2, 2), None).expect("placement"),
            grade: record::ClientGrade::None,
            look: Some(Arc::downgrade(lut)),
            unseen_textures: Vec::new(),
            kind: RetainedClientKind::Single {
                sampled_texture_id: texture_id,
                opaque: true,
                ycbcr: false,
                last_generation: 3,
                last_backing: Backing::of(&sampled.source),
            },
        };
        RetainedScene {
            id: 9,
            view_id,
            size: (1920, 1080),
            output_from_scene: Matrix3([2.0, 0.0, 1.0, 0.0, 2.0, 3.0, 0.0, 0.0, 1.0]),
            scene_revision: 17,
            draws: vec![Draw::default()],
            glasses: vec![Glass::default()],
            clips: vec![ClipRecord::default()],
            edges: vec![[1.0, 2.0, 3.0, 4.0]],
            shapes: vec![record::Shape::default()],
            grad_stops: vec![record::GradStop::default()],
            tex_quads: vec![record::TexQuad::image(
                [0.0, 0.0, 16.0, 16.0],
                [0.0, 0.0, 16.0, 16.0],
                (16, 16),
                1.0,
                false,
            )],
            grades: vec![record::ColorGrade::default()],
            direct_ndc: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]],
            steps: vec![
                Step::Shapes { first: 0, count: 1 },
                Step::Material(MaterialStep {
                    record: 0,
                    plan: FrostPlan::NONE,
                    frost: None,
                    fresh: false,
                    below: 0,
                    made: 0,
                    window: None,
                    frozen: None,
                    shared_with_leader: None,
                    chain_from: None,
                    direct_source: None,
                    visible: vec![[0, 0, 10, 10]],
                }),
            ],
            engine_tokens: vec![Some(11)],
            backdrop_groups: vec![Some(12)],
            outputs: vec![[0, 0, 100, 100]],
            slices: vec![SliceKey {
                allocation: 7,
                generation: 2,
            }],
            shown_textures: vec![texture_id],
            hidden_textures: vec![texture_id + 1],
            missing_textures: vec![(texture_id + 2, bounds)],
            clients: vec![client],
            step_bindings: vec![RetainedStepBinding::Batch {
                step_idx: 0,
                client_idx: 0,
            }],
            direct: None,
        }
    }

    #[test]
    fn retained_scene_clear_resets_fields_drops_handles_and_preserves_capacities() {
        let lut = test_lut();
        let mut retained = populated_retained_scene(-1, 55, &lut);
        assert_eq!(Arc::weak_count(&lut), 1);

        let caps = [
            retained.draws.capacity(),
            retained.glasses.capacity(),
            retained.clips.capacity(),
            retained.edges.capacity(),
            retained.shapes.capacity(),
            retained.grad_stops.capacity(),
            retained.grades.capacity(),
            retained.steps.capacity(),
            retained.engine_tokens.capacity(),
            retained.backdrop_groups.capacity(),
            retained.outputs.capacity(),
            retained.slices.capacity(),
            retained.shown_textures.capacity(),
            retained.hidden_textures.capacity(),
            retained.missing_textures.capacity(),
            retained.clients.capacity(),
            retained.step_bindings.capacity(),
        ];
        assert!(caps.iter().all(|&cap| cap > 0));

        retained.clear();

        assert_eq!(retained.id, 0);
        assert_eq!(retained.view_id, 0);
        assert_eq!(retained.size, (0, 0));
        assert_eq!(
            retained.output_from_scene.0.map(f32::to_bits),
            Matrix3::default().0.map(f32::to_bits)
        );
        assert_eq!(retained.scene_revision, 0);
        assert_eq!(
            retained.direct_ndc.map(|row| row.map(f32::to_bits)),
            [[0u32; 4]; 2]
        );
        assert_eq!(Arc::weak_count(&lut), 0);

        assert!(retained.draws.is_empty());
        assert!(retained.glasses.is_empty());
        assert!(retained.clips.is_empty());
        assert!(retained.edges.is_empty());
        assert!(retained.shapes.is_empty());
        assert!(retained.grad_stops.is_empty());
        assert!(retained.grades.is_empty());
        assert!(retained.steps.is_empty());
        assert!(retained.engine_tokens.is_empty());
        assert!(retained.backdrop_groups.is_empty());
        assert!(retained.outputs.is_empty());
        assert!(retained.slices.is_empty());
        assert!(retained.shown_textures.is_empty());
        assert!(retained.hidden_textures.is_empty());
        assert!(retained.missing_textures.is_empty());
        assert!(retained.clients.is_empty());
        assert!(retained.step_bindings.is_empty());

        let after_caps = [
            retained.draws.capacity(),
            retained.glasses.capacity(),
            retained.clips.capacity(),
            retained.edges.capacity(),
            retained.shapes.capacity(),
            retained.grad_stops.capacity(),
            retained.grades.capacity(),
            retained.steps.capacity(),
            retained.engine_tokens.capacity(),
            retained.backdrop_groups.capacity(),
            retained.outputs.capacity(),
            retained.slices.capacity(),
            retained.shown_textures.capacity(),
            retained.hidden_textures.capacity(),
            retained.missing_textures.capacity(),
            retained.clients.capacity(),
            retained.step_bindings.capacity(),
        ];
        for (after, before) in after_caps.into_iter().zip(caps) {
            assert!(after >= before);
        }
    }

    #[test]
    fn state_retained_helpers_recycle_and_reuse_scratch() {
        let mut state = State::default();
        let lut_a = test_lut();
        let lut_b = test_lut();

        state.set_retained(1, Some(populated_retained_scene(1, 55, &lut_a)));
        state.set_retained(2, Some(populated_retained_scene(2, 77, &lut_b)));
        assert!(state.retained_scratch.is_none());
        assert_eq!(Arc::weak_count(&lut_a), 1);
        assert_eq!(Arc::weak_count(&lut_b), 1);

        // Replacing an existing retained scene clears and stashes the old one.
        state.set_retained(1, Some(populated_retained_scene(1, 66, &lut_a)));
        assert_eq!(Arc::weak_count(&lut_a), 1);
        {
            let scratch = state
                .retained_scratch
                .as_ref()
                .expect("displaced retained scene stashed");
            assert!(scratch.steps.is_empty());
            assert!(scratch.clients.is_empty());
            assert!(scratch.draws.capacity() > 0);
            assert!(scratch.steps.capacity() > 0);
            assert!(scratch.clients.capacity() > 0);
        }

        // Reuse the stashed scratch and verify no stale frame data leaks.
        let mut reused = state.retained_scratch.take().expect("scratch available");
        reused.clear();
        reused.view_id = 3;
        reused.scene_revision = 99;
        reused.shown_textures.extend_from_slice(&[88]);
        reused.steps.push(Step::Shapes { first: 0, count: 1 });
        let mut staged = Staged::default();
        reused.populate_staged(&mut staged);
        assert_eq!(staged.view_id, 3);
        assert_eq!(staged.scene_revision, 99);
        assert_eq!(staged.shown_textures, [88]);
        assert!(staged.hidden_textures.is_empty());
        assert_eq!(staged.steps.len(), 1);
        assert!(staged.draws.is_empty());
        state.recycle_retained(reused);
        assert!(state.retained_scratch.is_some());

        // `remove_retained_matching` (forget_texture path) extracts via take
        // and stashes the cleared scene while leaving unrelated views intact.
        state.retained_scratch = None;
        assert!(state.remove_retained_matching(|r| r.tracks_texture(66)));
        assert!(!state.retained.contains_key(&1));
        assert!(state.retained.contains_key(&2));
        assert_eq!(Arc::weak_count(&lut_a), 0);
        assert_eq!(Arc::weak_count(&lut_b), 1);
        assert!(
            state
                .retained_scratch
                .as_ref()
                .is_some_and(|s| s.clients.is_empty() && s.clients.capacity() > 0)
        );
        assert!(!state.remove_retained_matching(|r| r.tracks_texture(999)));

        // `partly_drawn` clears and stashes the view's retained scene.
        state.retained_scratch = None;
        state.partly_drawn(2);
        assert!(state.retained.is_empty());
        assert_eq!(Arc::weak_count(&lut_b), 0);
        assert!(state.unaccounted.contains(&2));
        assert!(
            state
                .retained_scratch
                .as_ref()
                .is_some_and(|s| s.steps.is_empty() && s.steps.capacity() > 0)
        );

        // `clear_retained` (invalidate_retained(None) path) drains all entries
        // and drops handles before stashing.
        state.retained_scratch = None;
        state.set_retained(1, Some(populated_retained_scene(1, 55, &lut_a)));
        state.set_retained(2, Some(populated_retained_scene(2, 77, &lut_b)));
        assert!(state.clear_retained());
        assert!(!state.clear_retained());
        assert!(state.retained.is_empty());
        assert_eq!(Arc::weak_count(&lut_a), 0);
        assert_eq!(Arc::weak_count(&lut_b), 0);
        assert!(
            state
                .retained_scratch
                .as_ref()
                .is_some_and(|s| s.clients.is_empty() && s.clients.capacity() > 0)
        );

        // `set_retained(..., None)` removes and recycles when present.
        state.retained_scratch = None;
        state.set_retained(4, Some(populated_retained_scene(4, 44, &lut_a)));
        assert_eq!(Arc::weak_count(&lut_a), 1);
        state.set_retained(4, None);
        assert!(!state.retained.contains_key(&4));
        assert_eq!(Arc::weak_count(&lut_a), 0);
        assert!(state.retained_scratch.is_some());
    }

    #[test]
    fn replay_scratch_clear_handles_preserves_capacities() {
        let sampled = sample_shm_client(42, 7);
        let mut scratch = ReplayScratch::default();
        scratch.client_images.reserve(4);
        scratch.updates.push(ReplayClientUpdate::Single(
            sampled.texture_id,
            sampled.generation,
            Backing::of(&sampled.source),
            Vec::new(),
        ));
        let images_cap = scratch.client_images.capacity();
        let updates_cap = scratch.updates.capacity();
        assert!(images_cap >= 4);
        assert!(updates_cap >= 1);

        scratch.clear_handles();

        assert!(scratch.client_images.is_empty());
        assert!(scratch.updates.is_empty());
        assert!(scratch.client_images.capacity() >= images_cap);
        assert!(scratch.updates.capacity() >= updates_cap);
    }

    #[test]
    fn client_import_retention_tracks_submits_per_view() {
        let mut view_serials = HashMap::default();
        view_serials.insert(1, 10);
        // Many composed frames on another output must not evict view 1's imports
        // while view 1 is in direct scanout.
        view_serials.insert(2, 10 + CLIENT_IMPORT_IDLE_SUBMITS * 10);
        assert!(retain_client_import(&view_serials, 1, 10));
        assert!(retain_client_import(&view_serials, 1, 1));

        // Once view 1 itself advances by CLIENT_IMPORT_IDLE_SUBMITS composed
        // frames without touching the buffer, the import is evicted.
        view_serials.insert(1, 10 + CLIENT_IMPORT_IDLE_SUBMITS - 1);
        assert!(retain_client_import(&view_serials, 1, 10));
        view_serials.insert(1, 10 + CLIENT_IMPORT_IDLE_SUBMITS);
        assert!(!retain_client_import(&view_serials, 1, 10));
    }

    #[test]
    fn backdrop_group_subgroups_by_blur_without_breaking_siblings() {
        let size = (1080u32, 2400u32);
        let make_plan = |rect: [f32; 4], sigma: f32| {
            let material = denial_flutter_engine::scene::Material {
                bounds: Rect {
                    left: rect[0],
                    top: rect[1],
                    right: rect[2],
                    bottom: rect[3],
                },
                sigma: [sigma, sigma],
                alpha_threshold: -1.0,
                blend_mode: BLEND_SRC_OVER,
                backdrop_token: None,
                backdrop_group: Some(21),
                content_clip: None,
                glass: None,
                frozen: None,
            };
            record::material(
                &material,
                &record::tests::plain_local(),
                ClipSpan::default(),
                &Matrix3::IDENTITY,
                size,
            )
            .expect("valid material")
            .expect("visible material")
        };

        // Records 0..3: three Quick Settings tiles at sigma 40.0.
        // Record 3: one peeking notification card at sigma 36.2.
        // Records 4..6: two secondary siblings at sigma 30.0.
        let draws = [
            make_plan([20.0, 100.0, 500.0, 300.0], 40.0),
            make_plan([540.0, 100.0, 1040.0, 300.0], 40.0),
            make_plan([20.0, 320.0, 500.0, 520.0], 40.0),
            make_plan([980.0, 100.0, 1076.0, 852.0], 36.2),
            make_plan([20.0, 600.0, 500.0, 800.0], 30.0),
            make_plan([540.0, 600.0, 1040.0, 800.0], 30.0),
        ];
        let glasses: Vec<Glass> = draws.iter().map(|d| d.glass).collect();
        let backdrop_groups = vec![Some(21); draws.len()];
        let steps: Vec<Step> = draws
            .iter()
            .enumerate()
            .map(|(i, d)| {
                Step::Material(MaterialStep {
                    record: i as u32,
                    plan: d.plan,
                    frost: None,
                    fresh: false,
                    below: 0,
                    made: 0,
                    window: None,
                    frozen: None,
                    shared_with_leader: None,
                    chain_from: None,
                    direct_source: None,
                    visible: Vec::new(),
                })
            })
            .collect();

        let mut scratch = SubmitScratch::default();
        plan_backdrop_groups(
            &steps,
            &glasses,
            &backdrop_groups,
            size,
            0,
            &mut scratch.group_candidates,
            &mut scratch.group_primary,
            &mut scratch.shared_groups,
            &mut scratch.group_members,
            &mut scratch.group_keys,
        );

        // Primary bucket (3 tiles at sigma 40.0) stays grouped under leader 0
        // and owns FrostKey::Group(21).
        assert!(scratch.shared_groups.contains_key(&0));
        assert_eq!(scratch.group_members.get(&0), Some(&0));
        assert_eq!(scratch.group_members.get(&1), Some(&0));
        assert_eq!(scratch.group_members.get(&2), Some(&0));
        assert_eq!(scratch.group_keys.get(&0), Some(&FrostKey::Group(21)));

        // Single outlier (record 3 at sigma 36.2) stays standalone and does
        // NOT claim FrostKey::Group(21).
        assert!(!scratch.shared_groups.contains_key(&3));
        assert!(!scratch.group_members.contains_key(&3));
        assert!(!scratch.group_keys.contains_key(&3));

        // Secondary bucket (records 4 and 5 at sigma 30.0) shares its own
        // frost under leader 4 without claiming FrostKey::Group(21).
        assert!(scratch.shared_groups.contains_key(&4));
        assert_eq!(scratch.group_members.get(&4), Some(&4));
        assert_eq!(scratch.group_members.get(&5), Some(&4));
        assert!(!scratch.group_keys.contains_key(&4));
    }

    #[test]
    fn anchored_backdrop_group_absorbs_transient_scaled_siblings() {
        let size = (1220, 2712);
        let mk_glass = |rect: [f32; 4], sigma: f32, anchor: bool| {
            let mut m = record::tests::glass_material(rect, [[0.0; 2]; 4]);
            m.sigma = [sigma, sigma];
            m.backdrop_group = Some(1);
            if anchor {
                m.blend_mode = BLEND_DST;
            }
            let mut draw = record::material(
                &m,
                &record::tests::plain_local(),
                ClipSpan::default(),
                &Matrix3::IDENTITY,
                size,
            )
            .expect("supported")
            .expect("visible");
            if anchor {
                draw.glass.set_anchor();
            }
            draw
        };
        let d0 = mk_glass([24.0, 200.0, 25.0, 2400.0], 45.2, true);
        let anchor_sigma = d0.plan.raw_sigma[0];
        let d1 = mk_glass([32.0, 400.0, 1188.0, 720.0], 41.2, false);
        let d2 = mk_glass([32.0, 760.0, 1188.0, 1080.0], 43.1, false);
        let d3 = mk_glass([32.0, 1120.0, 1188.0, 1440.0], 45.2, false);
        let glasses = vec![d0.glass, d1.glass, d2.glass, d3.glass];
        let backdrop_groups = vec![Some(1); 4];
        let steps: Vec<Step> = [d0.plan, d1.plan, d2.plan, d3.plan]
            .into_iter()
            .enumerate()
            .map(|(i, plan)| {
                Step::Material(MaterialStep {
                    record: i as u32,
                    plan,
                    frost: None,
                    fresh: false,
                    below: 0,
                    made: 0,
                    window: None,
                    frozen: None,
                    shared_with_leader: None,
                    chain_from: None,
                    direct_source: None,
                    visible: Vec::new(),
                })
            })
            .collect();

        let mut scratch = SubmitScratch::default();
        plan_backdrop_groups(
            &steps,
            &glasses,
            &backdrop_groups,
            size,
            0,
            &mut scratch.group_candidates,
            &mut scratch.group_primary,
            &mut scratch.shared_groups,
            &mut scratch.group_members,
            &mut scratch.group_keys,
        );

        let shared = scratch
            .shared_groups
            .get(&0)
            .expect("anchor leads the shared group");
        assert!(
            (shared.raw_sigma[0] - anchor_sigma).abs() < 1e-3,
            "anchor base sigma ({anchor_sigma}) must be preserved, got {}",
            shared.raw_sigma[0]
        );
        for rec in 0..4u32 {
            assert_eq!(scratch.group_members.get(&rec), Some(&0));
        }
        assert_eq!(scratch.group_keys.get(&0), Some(&FrostKey::Group(1)));
    }

    #[test]
    fn dim_transform_recovers_colored_scrim_and_folds_into_window_glass_flat() {
        // Overview scrim color (0xb2050608 at 0.5 opacity -> a = 0.34902).
        let scrim_a = (0xb2 as f32 / 255.0) * 0.5;
        let scrim_rgb = [5.0 / 255.0, 6.0 / 255.0, 8.0 / 255.0];
        let baked = DimTransform {
            scale: 1.0 - scrim_a,
            bias: scrim_rgb.map(|c| c * scrim_a),
        };
        let target_a = scrim_a * 0.4;
        let current = DimTransform {
            scale: 1.0 - target_a,
            bias: scrim_rgb.map(|c| c * target_a),
        };

        // Stacking a second scrim over `baked` matches sequential src-over.
        let extra = DimTransform {
            scale: 0.85,
            bias: [0.03, 0.02, 0.04],
        };
        let composed = extra.over(baked);
        let bg = [0.72f32, 0.41, 0.25];
        for i in 0..3 {
            let step1 = baked.scale * bg[i] + baked.bias[i];
            let step2 = extra.scale * step1 + extra.bias[i];
            let direct = composed.scale * bg[i] + composed.bias[i];
            assert!((step2 - direct).abs() < 1e-6);
        }

        // Adjusting from `baked` to `current` reproduces `current(bg)`.
        let (scale, bias) = current.adjust_from(baked);
        for i in 0..3 {
            let baked_px = baked.scale * bg[i] + baked.bias[i];
            let adjusted = scale * baked_px + bias[i];
            let expected = current.scale * bg[i] + current.bias[i];
            assert!((adjusted - expected).abs() < 1e-5);
        }

        // Folding `(scale, bias)` into `flat_color_rows` (used by both
        // `Glass::flat_pass` and `Draw::window_glass_flat_pass`) matches
        // `applyGlassColor` for plain blur windows.
        let mut glass = Glass::default();
        glass.set_frost_affine(scale, bias);
        let ([color_r, color_g, color_b], apply_color) = glass.flat_color_rows();
        assert_eq!(apply_color, 1);
        assert!((color_r[0] - scale).abs() < 1e-6);
        assert!((color_r[3] - bias[0]).abs() < 1e-6);
        assert!((color_g[1] - scale).abs() < 1e-6);
        assert!((color_g[3] - bias[1]).abs() < 1e-6);
        assert!((color_b[2] - scale).abs() < 1e-6);
        assert!((color_b[3] - bias[2]).abs() < 1e-6);
    }

    #[test]
    fn plan_chained_frosts_chains_stacked_blur_and_respects_intervening_draws() {
        let size = (1080u32, 2400u32);
        let parent_mat = denial_flutter_engine::scene::Material {
            bounds: Rect {
                left: 0.0,
                top: 0.0,
                right: 1080.0,
                bottom: 2400.0,
            },
            sigma: [28.0, 28.0],
            alpha_threshold: -1.0,
            blend_mode: BLEND_SRC_OVER,
            backdrop_token: None,
            backdrop_group: None,
            content_clip: None,
            glass: Some(denial_flutter_engine::scene::Glass {
                shape: Rect {
                    left: 0.0,
                    top: 0.0,
                    right: 1080.0,
                    bottom: 2400.0,
                },
                radii: [[0.0, 0.0], [0.0, 0.0], [44.0, 44.0], [44.0, 44.0]],
                thickness: 14.0,
                refraction: 0.5,
                dispersion: 0.0,
                saturation: 1.1,
                tint: 0xff1a_1f29,
                tint_strength: 0.25,
                brightness: 0.0,
                light_angle: 0.0,
                light_intensity: 0.5,
                edge_strength: 0.5,
                bevel_width_scale: 1.0,
                refraction_depth_scale: 1.0,
                rim_width: 1.0,
                rim_falloff: 1.0,
                opposite_light_strength: 0.0,
            }),
            frozen: None,
        };
        let parent_draw = record::material(
            &parent_mat,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            size,
        )
        .expect("valid parent glass")
        .expect("visible parent glass");
        let child_mat = denial_flutter_engine::scene::Material {
            bounds: Rect {
                left: 40.0,
                top: 120.0,
                right: 1040.0,
                bottom: 1800.0,
            },
            sigma: [48.0, 48.0],
            alpha_threshold: -1.0,
            blend_mode: BLEND_SRC_OVER,
            backdrop_token: None,
            backdrop_group: None,
            content_clip: None,
            glass: None,
            frozen: None,
        };
        let child_draw = record::material(
            &child_mat,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            size,
        )
        .expect("valid child blur")
        .expect("visible child blur");
        assert!(material::uses_staged_compute(&parent_draw.plan));
        assert!(material::uses_chain_compute(&child_draw.plan));

        let make_staged = |mid_shape: Option<record::Shape>| {
            let mut staged = Staged::default();
            staged.output_from_scene = Matrix3::IDENTITY;
            let mut parent_glass = parent_draw.glass;
            parent_glass.place_frost(&parent_draw.plan, (176, 384));
            staged.glasses = vec![parent_glass, child_draw.glass];
            staged.outputs = vec![parent_draw.output, child_draw.output];
            staged.steps.push(Step::Material(MaterialStep {
                record: 0,
                plan: parent_draw.plan,
                frost: None,
                fresh: true,
                below: 0,
                made: 0,
                window: None,
                frozen: None,
                shared_with_leader: None,
                chain_from: None,
                direct_source: None,
                visible: Vec::new(),
            }));
            if let Some(sh) = mid_shape {
                staged.shapes.push(sh);
                staged.steps.push(Step::Shapes { first: 0, count: 1 });
            }
            staged.steps.push(Step::Material(MaterialStep {
                record: 1,
                plan: child_draw.plan,
                frost: None,
                fresh: true,
                below: 0,
                made: 0,
                window: None,
                frozen: None,
                shared_with_leader: None,
                chain_from: None,
                direct_source: None,
                visible: Vec::new(),
            }));
            staged
        };

        // Case 1: full-screen solid translucent backing folded into parent's
        // flat_overlays (leaving narrow border strips outside flat_rect) still
        // chains child directly from parent with zero extra_overlay.
        let backing = record::Shape::rect([0.0, 0.0, 1080.0, 2400.0], [0.02, 0.03, 0.05, 0.4], false);
        let mut staged = make_staged(Some(backing));
        let mut scratch = SubmitScratch::default();
        fold_glass_flat_overlays_from_with_scratch(&mut staged, size, 0, &mut scratch);
        plan_chained_frosts_with(&mut staged, size, 0, false);
        let child_step = staged
            .steps
            .iter()
            .find_map(|s| match s {
                Step::Material(m) if m.record == 1 => Some(m),
                _ => None,
            })
            .expect("child step");
        let chain = child_step.chain_from.expect("expected chained frost");
        assert_eq!(chain.parent_step, 0);
        assert_eq!(chain.extra_overlay, [0.0; 4]);

        // Verify FrostChainPass maps child's region 1:1 onto parent's frost grid.
        let mut parent_flat = staged.glasses[0].flat_pass();
        parent_flat.overlay = staged.flat_overlays[0];
        let pass = material::chain_compute_constants(
            &staged.glasses[0],
            &parent_flat,
            chain.extra_overlay,
            &child_draw.plan,
        );
        assert!((pass.pixel_step[0] - 1.0 / 176.0).abs() < 1e-6);
        assert!((pass.pixel_step[1] - 1.0 / 384.0).abs() < 1e-6);
        assert_eq!(pass.rx_ry_flags & 0xff, child_draw.plan.radius[0] as u32);
        assert!((pass.overlay[3] - 0.4).abs() < 1e-5);
        assert!((pass.mat_scale - 0.6).abs() < 1e-5);

        // Case 2: a non-covering intermediate shape inside child's region blocks
        // chaining cleanly.
        let blocker = record::Shape::rect([200.0, 300.0, 500.0, 400.0], [1.0, 0.0, 0.0, 0.8], false);
        let mut blocked = make_staged(Some(blocker));
        fold_glass_flat_overlays_from_with_scratch(&mut blocked, size, 0, &mut scratch);
        plan_chained_frosts_with(&mut blocked, size, 0, false);
        let blocked_child = blocked
            .steps
            .iter()
            .find_map(|s| match s {
                Step::Material(m) if m.record == 1 => Some(m),
                _ => None,
            })
            .expect("child step");
        assert!(blocked_child.chain_from.is_none());

        // Case 3: a rounded-rect clipped parent whose bottom corner radii fall
        // inside a heavy child's blur margin still chains when every visible
        // child output sits inside the parent's corner-free interior.
        let rrect_clip = denial_flutter_engine::scene::Clip {
            scene_to_clip: Matrix3::IDENTITY,
            rect: Rect {
                left: 0.0,
                top: 0.0,
                right: 1080.0,
                bottom: 2400.0,
            },
            radii: [[0.0, 0.0], [0.0, 0.0], [56.0, 56.0], [56.0, 56.0]],
            path: None,
        };
        let mut rrect_staged = Staged::default();
        rrect_staged.output_from_scene = Matrix3::IDENTITY;
        let clip_span =
            record::intern_clips(&[rrect_clip], ClipSpan::default(), &mut rrect_staged.clips);
        let parent_rrect_draw = record::material(
            &parent_mat,
            &record::tests::plain_local(),
            clip_span,
            &Matrix3::IDENTITY,
            size,
        )
        .expect("valid clipped parent")
        .expect("visible clipped parent");
        let deep_child_mat = denial_flutter_engine::scene::Material {
            bounds: Rect {
                left: 74.0,
                top: 480.0,
                right: 1006.0,
                bottom: 2360.0,
            },
            sigma: [48.0, 48.0],
            alpha_threshold: -1.0,
            blend_mode: BLEND_SRC_OVER,
            backdrop_token: None,
            backdrop_group: None,
            content_clip: None,
            glass: None,
            frozen: None,
        };
        let deep_child_draw = record::material(
            &deep_child_mat,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            size,
        )
        .expect("valid deep child")
        .expect("visible deep child");
        assert_eq!(deep_child_draw.plan.region[3], 2400);
        let mut rrect_parent_glass = parent_rrect_draw.glass;
        rrect_parent_glass.place_frost(&parent_rrect_draw.plan, (176, 384));
        rrect_staged.glasses = vec![rrect_parent_glass, deep_child_draw.glass];
        rrect_staged.outputs = vec![parent_rrect_draw.output, deep_child_draw.output];
        rrect_staged.steps.push(Step::Material(MaterialStep {
            record: 0,
            plan: parent_rrect_draw.plan,
            frost: None,
            fresh: true,
            below: 0,
            made: 0,
            window: None,
            frozen: None,
            shared_with_leader: None,
            chain_from: None,
            direct_source: None,
            visible: Vec::new(),
        }));
        rrect_staged.steps.push(Step::Material(MaterialStep {
            record: 1,
            plan: deep_child_draw.plan,
            frost: None,
            fresh: true,
            below: 0,
            made: 0,
            window: None,
            frozen: None,
            shared_with_leader: None,
            chain_from: None,
            direct_source: None,
            visible: Vec::new(),
        }));
        plan_chained_frosts_with(&mut rrect_staged, size, 0, false);
        let rrect_child = rrect_staged
            .steps
            .iter()
            .find_map(|s| match s {
                Step::Material(m) if m.record == 1 => Some(m),
                _ => None,
            })
            .expect("deep child step");
        assert!(
            rrect_child.chain_from.is_some(),
            "child whose visible output lies inside parent's vertical corner-free bar should chain"
        );
    }

    #[test]
    fn batch_direct_steps_coalesces_non_overlapping_alternating_icons_and_preserves_overlaps() {
        let make_shape = |x: f32, y: f32, w: f32, h: f32, r: f32| {
            let mut s = record::Shape::default();
            s.flags = [record::SHAPE_KIND_RRECT, 0, 0, 0];
            s.quad = [x, y, x + w, y + h];
            s.rect = s.quad;
            s.radii_top = [r; 4];
            s.radii_bottom = [r; 4];
            s.color = [1.0, 1.0, 1.0, 1.0];
            s.params0[3] = 1.0;
            s
        };
        let make_rect_shape = |x: f32, y: f32, w: f32, h: f32| {
            let mut s = record::Shape::default();
            s.flags = [record::SHAPE_KIND_RRECT, 0, 0, 0];
            s.quad = [x, y, x + w, y + h];
            s.rect = s.quad;
            s.color = [0.2, 0.2, 0.2, 1.0];
            s.params0[3] = 1.0;
            s
        };
        let mut staged = Staged::default();
        // Simulate 4 disjoint grid cards each emitting: rounded bg -> inner rect -> path badge.
        // Without overlap-preserving batching, that alternates 12 pipeline transitions.
        for i in 0..4 {
            let x = (i as f32) * 120.0;
            let s0 = staged.shapes.len() as u32;
            staged.shapes.push(make_shape(x, 10.0, 100.0, 100.0, 16.0));
            let s1 = staged.shapes.len() as u32;
            staged.shapes.push(make_rect_shape(x + 20.0, 30.0, 60.0, 60.0));
            let s2 = staged.shapes.len() as u32;
            let mut path = make_shape(x + 30.0, 40.0, 20.0, 20.0, 0.0);
            path.flags[0] = record::SHAPE_KIND_PATH;
            staged.shapes.push(path);
            staged.steps.push(Step::Shapes { first: s0, count: 1 });
            staged.steps.push(Step::Shapes { first: s1, count: 1 });
            staged.steps.push(Step::Shapes { first: s2, count: 1 });
        }

        batch_direct_steps(&mut staged, true);

        // All 12 shapes collapse into 1 Step::Shapes ordered into 3 contiguous
        // pipeline runs (4 rrects, then 4 rects, then 4 paths) preserving exact
        // paint order on every overlapping card.
        assert_eq!(staged.steps.len(), 1);
        let Step::Shapes { first, count } = staged.steps[0] else {
            panic!("expected single merged Shapes step");
        };
        assert_eq!((first, count), (0, 12));
        // Layer 0: all 4 rrect backgrounds.
        for s in &staged.shapes[0..4] {
            assert_eq!(s.flags[0], record::SHAPE_KIND_RRECT);
            assert!(s.radii_top[0] > 0.0);
        }
        // Layer 1: all 4 inner rects (overlap their own rrect bg).
        for s in &staged.shapes[4..8] {
            assert_eq!(s.flags[0], record::SHAPE_KIND_RRECT);
            assert_eq!(s.radii_top[0], 0.0);
        }
        // Layer 2: all 4 path badges (overlap their own inner rect).
        for s in &staged.shapes[8..12] {
            assert_eq!(s.flags[0], record::SHAPE_KIND_PATH);
        }
    }

    #[test]
    fn sliding_shade_sheet_strips_viewport_clips_folds_rrect_overlay_and_chains_child() {
        let size = (1220u32, 2712u32);
        let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, size.1 as f32, 0.0, 0.0, 1.0]);
        let scene_from_target = output_from_scene.inverse().expect("invertible");
        let scene_from_target_rows = record::rows(&scene_from_target);
        let sheet_radii = [[0.0, 0.0], [0.0, 0.0], [48.0, 48.0], [48.0, 48.0]];

        for offset_y in [-400.0f32, 0.0f32] {
            let mut staged = Staged::default();
            staged.output_from_scene = output_from_scene;
            let shape_rect = [0.0, offset_y, 1220.0, offset_y + 2712.0];
            let vis_top = offset_y.max(0.0);
            let vis_bot = (offset_y + 2712.0).min(2712.0);

            let screen_clip = denial_flutter_engine::scene::Clip {
                scene_to_clip: Matrix3::IDENTITY,
                rect: Rect {
                    left: 0.0,
                    top: 0.0,
                    right: 1220.0,
                    bottom: 2712.0,
                },
                radii: [[0.0; 2]; 4],
                path: None,
            };
            let sheet_rrect_clip = denial_flutter_engine::scene::Clip {
                scene_to_clip: Matrix3::IDENTITY,
                rect: Rect {
                    left: shape_rect[0],
                    top: shape_rect[1],
                    right: shape_rect[2],
                    bottom: shape_rect[3],
                },
                radii: sheet_radii,
                path: None,
            };
            let raw_clips = record::intern_clips(
                &[screen_clip, sheet_rrect_clip],
                ClipSpan::default(),
                &mut staged.clips,
            );
            let mut parent_mat = record::tests::glass_material(shape_rect, sheet_radii);
            parent_mat.bounds = Rect {
                left: 0.0,
                top: vis_top,
                right: 1220.0,
                bottom: vis_bot,
            };
            parent_mat.sigma = [30.1, 30.1];
            let glass_rrect = parent_mat.glass.as_ref().map(|g| (&g.shape, g.radii));
            let mut scratch_clips = Vec::new();
            let stripped = strip_containing_clips(
                raw_clips,
                &Matrix3::IDENTITY,
                &parent_mat.bounds,
                glass_rrect,
                &scene_from_target_rows,
                size,
                &mut staged.clips,
                &mut scratch_clips,
            );
            assert!(
                stripped.is_empty(),
                "viewport ClipRect and matching sheet ClipRRect must both drop at offset_y={offset_y}"
            );
            let parent_draw = record::material(
                &parent_mat,
                &record::tests::plain_local(),
                stripped,
                &output_from_scene,
                size,
            )
            .expect("valid sheet glass")
            .expect("visible sheet glass");

            // Background RRect painted immediately inside the sheet: Flutter's
            // BoxDecoration emits `aa = false` so `stage_direct` keeps the
            // matching soft ClipRRect on `bg` while `strip_containing_clips`
            // drops it from `r0`. Full-glass folding must still fold `bg`.
            let mut bg = record::Shape::rrect(
                shape_rect,
                sheet_radii,
                [0.05, 0.06, 0.08, 0.375],
                0.0,
                false,
            );
            let bg_clip = record::intern_clips(
                &[sheet_rrect_clip],
                ClipSpan::default(),
                &mut staged.clips,
            );
            bg = bg.with_clips(bg_clip);
            bg.quad = [0.0, vis_top, 1220.0, vis_bot];
            staged.shapes.push(bg);

            // Chained child tile sitting on the upper half of the sheet.
            let tile_rect = [48.0, (offset_y + 420.0).max(40.0), 580.0, (offset_y + 620.0).max(240.0)];
            let mut child_mat = record::tests::glass_material(tile_rect, [[48.0, 48.0]; 4]);
            child_mat.sigma = [45.2, 45.2];
            let child_draw = record::material(
                &child_mat,
                &record::tests::plain_local(),
                ClipSpan::default(),
                &output_from_scene,
                size,
            )
            .expect("valid child tile")
            .expect("visible child tile");

            let mut parent_glass = parent_draw.glass;
            parent_glass.place_frost(&parent_draw.plan, (80, 176));
            staged.glasses = vec![parent_glass, child_draw.glass];
            staged.outputs = vec![parent_draw.output, child_draw.output];
            staged.steps.push(Step::Material(MaterialStep {
                record: 0,
                plan: parent_draw.plan,
                frost: None,
                fresh: true,
                below: 0,
                made: 0,
                window: None,
                frozen: None,
                shared_with_leader: None,
                chain_from: None,
                direct_source: None,
                visible: Vec::new(),
            }));
            staged.steps.push(Step::Shapes { first: 0, count: 1 });
            staged.steps.push(Step::Material(MaterialStep {
                record: 1,
                plan: child_draw.plan,
                frost: None,
                fresh: true,
                below: 0,
                made: 0,
                window: None,
                frozen: None,
                shared_with_leader: None,
                chain_from: None,
                direct_source: None,
                visible: Vec::new(),
            }));

            let mut submit_scratch = SubmitScratch::default();
            fold_glass_flat_overlays_from_with_scratch(&mut staged, size, 0, &mut submit_scratch);
            assert!(
                staged.glasses[0].has_overlay(),
                "sheet background RRect must fold into r0.overlay at offset_y={offset_y}"
            );
            assert_eq!(
                staged.shapes[0].quad,
                [0.0; 4],
                "folded background RRect must be elided at offset_y={offset_y}"
            );

            plan_chained_frosts_with(&mut staged, size, 0, false);
            let child_step = staged
                .steps
                .iter()
                .find_map(|s| match s {
                    Step::Material(m) if m.record == 1 => Some(m),
                    _ => None,
                })
                .expect("child step");
            assert!(
                child_step.chain_from.is_some(),
                "child tile must chain from sheet after background RRect fold at offset_y={offset_y}"
            );
        }
    }

    #[test]
    fn push_replay_client_damage_maps_subrects_and_falls_back_cleanly() {
        let bounds = Rect {
            left: 0.0,
            top: 0.0,
            right: 800.0,
            bottom: 600.0,
        };
        let scene_from_texture = Matrix3([1.0, 0.0, 100.0, 0.0, 1.0, 50.0, 0.0, 0.0, 1.0]);
        let client = RetainedClient {
            scene_texture_id: 7,
            bounds,
            scene_from_texture,
            target_bounds: [100, 50, 900, 650],
            visible: true,
            size: (800, 600),
            placement: Placement::new(bounds, (800, 600), None).expect("placement"),
            grade: record::ClientGrade::None,
            look: None,
            unseen_textures: Vec::new(),
            kind: RetainedClientKind::Single {
                sampled_texture_id: 7,
                opaque: true,
                ycbcr: false,
                last_generation: 1,
                last_backing: Backing::of(&sample_shm_client(7, 1).source),
            },
        };

        // Sub-surface damage maps into scene coords, expands by 2 px, and clamps to target_bounds.
        let mut out = Vec::new();
        assert!(push_replay_client_damage(
            &Matrix3::IDENTITY,
            &client,
            Some(&[[0.0, 0.25, 0.5, 0.25]]),
            &mut out,
        ));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].left, 100.0);
        assert_eq!(out[0].top, 198.0);
        assert_eq!(out[0].right, 502.0);
        assert_eq!(out[0].bottom, 352.0);

        // None (whole surface changed) damages full target_bounds.
        out.clear();
        assert!(push_replay_client_damage(
            &Matrix3::IDENTITY,
            &client,
            None,
            &mut out,
        ));
        assert_eq!(out.len(), 1);
        assert_eq!(
            (out[0].left, out[0].top, out[0].right, out[0].bottom),
            (100.0, 50.0, 900.0, 650.0)
        );

        // Empty unit damage emits zero rects.
        out.clear();
        assert!(push_replay_client_damage(
            &Matrix3::IDENTITY,
            &client,
            Some(&[]),
            &mut out,
        ));
        assert!(out.is_empty());
    }

    #[test]
    fn opaque_tex_quad_direct_source_map_and_occlusion_culling() {
        let size = (2944u32, 1840u32);
        let full = [0.0f32, 0.0, 2944.0, 1840.0];
        let opaque_wp = record::TexQuad::image(full, full, size, 1.0, false).with_opaque(true);
        assert!(opaque_wp.is_opaque_image());

        let non_opaque_wp = record::TexQuad::image(full, full, size, 1.0, false);
        assert!(!non_opaque_wp.is_opaque_image());

        let scene_from_target = record::rows(&Matrix3::IDENTITY);
        let region = [100, 200, 900, 1000];
        let (origin, scale, limits, force_opaque, swap_axes) = opaque_wp
            .direct_frost_source_map(
                &Matrix3::IDENTITY,
                &[],
                &[],
                Some(&scene_from_target),
                region,
                size,
                size,
            )
            .expect("opaque wallpaper TexQuad must map directly for compute frosts");
        assert!(force_opaque);
        assert!(!swap_axes);
        assert!((origin[0]).abs() < 1e-6);
        assert!((origin[1]).abs() < 1e-6);
        assert!((scale[0] - 1.0 / 2944.0).abs() < 1e-7);
        assert!((scale[1] - 1.0 / 1840.0).abs() < 1e-7);
        assert_eq!(limits, opaque_wp.uv_limits);

        // Non-opaque TexQuad must not match direct_frost_source_map.
        assert!(non_opaque_wp
            .direct_frost_source_map(
                &Matrix3::IDENTITY,
                &[],
                &[],
                Some(&scene_from_target),
                region,
                size,
                size,
            )
            .is_none());

        // Culling: an opaque full-screen TexQuad culls the ColoredBox rect below it.
        let mut staged = Staged::default();
        staged.output_from_scene = Matrix3::IDENTITY;
        staged
            .shapes
            .push(record::Shape::rect(full, [0.05, 0.05, 0.05, 1.0], false));
        staged.tex_quads.push(opaque_wp);
        staged.steps.push(Step::Shapes { first: 0, count: 1 });
        // Use cull_direct_step directly via DirectQuad::opaque_rects to avoid
        // needing a live Vulkan Image handle in headless unit tests.
        let rects = opaque_wp.opaque_rects(&[], &[], &Matrix3::IDENTITY, size, false);
        assert_eq!(rects[0], Some([0, 0, 2944, 1840]));
    }

    #[test]
    fn rotated_tex_quad_uv_remap_clip_fold_and_limits() {
        // 90-deg CCW rotated image: local (100x50) -> scene (50x100) at [40, 20, 90, 120].
        // u runs along scene Y reversed ([100 -> 0]), v runs along scene X ([0 -> 50]).
        let dst = [40.0f32, 20.0, 90.0, 120.0];
        let src = [100.0f32, 0.0, 0.0, 50.0];
        let tq = record::TexQuad::image(dst, src, (100, 50), 1.0, true)
            .with_opaque(true)
            .with_swap_uv(true);
        assert_eq!(tq.mode(), record::TEX_MODE_IMAGE);
        assert!(tq.swap_uv());
        assert!(tq.is_opaque_image());
        // uv_limits must stay ordered (u_min <= u_max, v_min <= v_max) even when src[0] > src[2].
        assert!(tq.uv_limits[0] < tq.uv_limits[2]);
        assert!(tq.uv_limits[1] < tq.uv_limits[3]);
        assert!((tq.uv_rect[0] - 1.0).abs() < 1e-6);
        assert!((tq.uv_rect[2] - 0.0).abs() < 1e-6);

        // Clip to left half in scene X ([40, 20, 65, 120]) and top half in scene Y ([40, 20, 90, 70]).
        let mut q = tq.quad;
        let mut uv = tq.uv_rect;
        let mut kept = Vec::new();
        let clip = ClipRecord::rect([40.0, 20.0, 65.0, 70.0]);
        assert!(fold_clip_slice(
            &[clip],
            &[],
            None,
            &mut q,
            Some((&mut uv, tq.swap_uv())),
            &mut kept,
        ));
        assert!(kept.is_empty());
        assert_eq!(q, [40.0, 20.0, 65.0, 70.0]);
        // Top half of scene Y -> u runs [1.0 -> 0.5]; left half of scene X -> v runs [0.0 -> 0.5].
        assert!((uv[0] - 1.0).abs() < 1e-6);
        assert!((uv[2] - 0.5).abs() < 1e-6);
        assert!((uv[1] - 0.0).abs() < 1e-6);
        assert!((uv[3] - 0.5).abs() < 1e-6);

        // tex_quad_piece must match the same oriented UV interpolation.
        let piece = tex_quad_piece(tq, [65.0, 70.0, 90.0, 120.0]);
        assert!((piece.uv_rect[0] - 0.5).abs() < 1e-6);
        assert!((piece.uv_rect[2] - 0.0).abs() < 1e-6);
        assert!((piece.uv_rect[1] - 0.5).abs() < 1e-6);
        assert!((piece.uv_rect[3] - 1.0).abs() < 1e-6);

        // Rotated blurred glyph keeps ordered tight uv_limits and sign-preserving UV pad.
        let blur = record::TexQuad::glyph_blur_oriented(
            [10.0, 20.0, 30.0, 50.0],
            [40.0, 10.0, 10.0, 30.0],
            (128, 128),
            [1.0, 1.0, 1.0, 1.0],
            2.0,
            false,
            true,
        );
        assert_eq!(blur.mode(), record::TEX_MODE_GLYPH_BLUR);
        assert!(blur.swap_uv());
        assert!(blur.uv_limits[0] < blur.uv_limits[2]);
        assert!(blur.uv_limits[1] < blur.uv_limits[3]);
        // Reversed u expanded outward past 40/128 on the high side and below 10/128 on the low side.
        assert!(blur.uv_rect[0] > 40.0 / 128.0);
        assert!(blur.uv_rect[2] < 10.0 / 128.0);
    }

    #[test]
    fn rotated_glass_geometry_flat_interior_and_overlay_fold() {
        // 90-degree CCW screen (scene 1840x2944 -> target 2944x1840):
        // tx = sy, ty = 1840 - sx.
        let output_from_scene = Matrix3([
            0.0, 1.0, 0.0, //
            -1.0, 0.0, 1840.0, //
            0.0, 0.0, 1.0,
        ]);
        let size = (2944u32, 1840u32);
        // Bottom-rounded sheet in scene space [0, 0, 1840, 2944] with bottom corners r=48.
        let mat_spec = record::tests::glass_material(
            [0.0, 0.0, 1840.0, 2944.0],
            [[0.0, 0.0], [0.0, 0.0], [48.0, 48.0], [48.0, 48.0]],
        );
        let drawn = record::material(
            &mat_spec,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &output_from_scene,
            size,
        )
        .expect("supported rotated glass")
        .expect("visible rotated glass");

        // target_glass_shape must succeed and map scene bottom corners (BR, BL)
        // to target right edge (TR, BR) under tx = sy, ty = 1840 - sx.
        let (shape_rect, radii) = drawn
            .glass
            .target_glass_shape()
            .expect("quarter-turn target_glass_shape");
        assert!((shape_rect[0] - 0.0).abs() < 1e-3);
        assert!((shape_rect[1] - 0.0).abs() < 1e-3);
        assert!((shape_rect[2] - 2944.0).abs() < 1e-3);
        assert!((shape_rect[3] - 1840.0).abs() < 1e-3);
        assert!(radii[0].abs() < 1e-3, "target TL maps from scene TR (r=0)");
        assert!((radii[1] - 48.0).abs() < 1e-3, "target TR maps from scene BR (r=48)");
        assert!((radii[2] - 48.0).abs() < 1e-3, "target BR maps from scene BL (r=48)");
        assert!(radii[3].abs() < 1e-3, "target BL maps from scene TL (r=0)");

        // Flat interior and opaque inscribed rects must both be non-empty.
        let flat = drawn
            .glass
            .flat_cover(&[], &[], size)
            .expect("quarter-turn glass flat_cover");
        assert!(flat[2] - flat[0] > 2800 && flat[3] - flat[1] > 1750);
        let rects = drawn.glass.flat_interior_rects_with_edges(&[], &[]);
        assert!(rects[0].is_some());
        let occ = drawn.glass.opaque_inscribed_rects(&[], &[], size);
        assert!(occ[0].is_some());
        assert!(drawn.glass.opaque_quad_cover(&[], &[], size).is_some());
        // Convex rounded-rect vertex test: a tile with 32px side margin and
        // bottom at x=2900 clears the r=48 rounded corners at target TR/BR,
        // while a box reaching into the actual corner spandrel (2940, 4) is rejected.
        assert!(drawn.glass.opaque_contains_rect(&[], &[], [100, 32, 2900, 1808], size));
        assert!(!drawn.glass.opaque_contains_rect(&[], &[], [100, 4, 2940, 1808], size));

        // Full-glass overlay fold must fold a matching translucent rounded rect
        // backing directly into Glass.overlay on quarter-turn outputs.
        let mut staged = Staged::default();
        staged.output_from_scene = output_from_scene;
        staged.glasses.push(drawn.glass);
        staged.outputs.push([0, 0, 2944, 1840]);
        staged.shapes.push(record::Shape::rrect(
            [0.0, 0.0, 1840.0, 2944.0],
            [[0.0, 0.0], [0.0, 0.0], [48.0, 48.0], [48.0, 48.0]],
            [0.1, 0.1, 0.12, 0.5],
            0.0,
            true,
        ));
        staged.steps.push(Step::Material(MaterialStep {
            record: 0,
            plan: drawn.plan,
            frost: None,
            fresh: true,
            frozen: None,
            below: 0,
            made: 1,
            window: None,
            visible: Vec::new(),
            shared_with_leader: None,
            direct_source: None,
            chain_from: None,
        }));
        staged.steps.push(Step::Shapes { first: 0, count: 1 });
        let mut scratch = SubmitScratch::default();
        fold_glass_flat_overlays_from_with_scratch(&mut staged, size, 0, &mut scratch);
        assert!(
            staged.glasses[0].has_overlay(),
            "quarter-turn glass must fold matching translucent RRect backing into overlay"
        );
        assert_eq!(
            staged.shapes[0].quad, [0.0; 4],
            "folded backing shape must be zeroed out"
        );
    }
}

#[cfg(test)]
#[path = "gpu_test.rs"]
mod gpu_test;
