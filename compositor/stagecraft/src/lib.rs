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
mod gl_api;
pub mod mapped_shm;
pub mod native_window;
pub mod native_window_pool;
pub mod surface_feedback;

pub use client_buffer::{DamageHistory, ExternalTextureSource, ShmPixelsId, ShmTextureFrame};
pub use gl_api::GlApi;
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

#[path = "convert.rs"]
mod convert;
#[path = "device.rs"]
mod device;
#[path = "material.rs"]
mod material;
#[path = "memory_ledger.rs"]
mod memory_ledger;
#[path = "plane_candidates.rs"]
pub mod plane_candidates;
#[path = "record.rs"]
mod record;
#[path = "shell_queue.rs"]
mod shell_queue;
#[path = "slice_pool.rs"]
mod slice_pool;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use denial_flutter_engine::scene::{
    BLEND_DST, BLEND_SRC, BLEND_SRC_OVER, Matrix3, Rect, Sampling, Scene, SceneEntry, SceneSource,
    SliceKey,
    SliceWriterVk,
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
    Batch, Frame, Gpu, Layers, MAX_FRAMES, MaterialStep, Merge, Step, Upload, Usage, WindowDraw,
};
use material::Frost;
pub use record::Placement;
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
struct Slice {
    /// GLES-written slices only; zero GL names for Vulkan-written ones.
    _bo: Option<GbmBuffer>,
    egl_image: usize,
    gl_texture: u32,
    image: Arc<Image>,
    /// The engine still references this version.
    engine_ref: bool,
    /// The last submission that sampled it.
    last_serial: u64,
}

struct ClientImport {
    image: Arc<Image>,
    last_serial: u64,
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
    fn hash_content(&self, state: &mut DefaultHasher) {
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
    let mut content = DefaultHasher::new();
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

/// What the engine reports changed in an output frame, in scene pixels.
#[derive(Clone, Copy)]
pub struct FrameDamage<'a> {
    /// Since the view's previous frame.
    pub frame: &'a [sys::FlutterRect],
    /// Since the output buffer was last presented: what the frame redraws.
    pub buffer: &'a [sys::FlutterRect],
}

/// A frame accepted by `stage`, presented with its view's root frame.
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
    /// Per-record snapshot of drawn entries below the material, retained when
    /// a frost is created or reused so subregion superset hits stay valid even
    /// when unrelated elements move outside the current material's read region.
    below_snapshots: HashMap<u32, Vec<DrawnSnap>>,
    /// Per-record dim multiplier baked into each frost (1.0 without peeling).
    dim_scales: HashMap<u32, f32>,
    /// Per-record glass hash (excluding frost placement) for dirty-region isolation.
    glass_hashes: HashMap<u32, u64>,
    /// Per-record solid premultiplied overlay folded into `glass_flat.frag`
    /// inside a standalone glass's flat interior (`[0; 4]` when unused).
    flat_overlays: Vec<[f32; 4]>,
    /// Target pixels each material's draw can change, by record.
    outputs: Vec<[i32; 4]>,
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
}

impl Staged {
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
}

struct MergedWindow {
    texture_id: i64,
    keys: Vec<MergeKey>,
    image: Arc<Image>,
    drawn: bool,
}

#[derive(Default)]
struct State {
    targets: HashMap<u32, Arc<Image>>,
    /// The transparent overlay buffer beside each output buffer, by the
    /// output buffer's framebuffer: what direct frames draw into.
    overlays: HashMap<u32, Arc<Image>>,
    /// What each overlay buffer holds but its glass (`Direct::held`).
    overlay_held: HashMap<u32, u64>,
    slices: HashMap<u64, Slice>,
    clients: HashMap<WeakDmabuf, ClientImport>,
    /// By texture ID.
    uploads: HashMap<i64, ShmImport>,
    /// Merged native windows by texture ID: their image and the layers it
    /// holds (None until a submission drew them).
    merged: HashMap<i64, (Arc<Image>, Option<Vec<MergeKey>>)>,
    frames: Vec<Frame>,
    serial: u64,
    completed: u64,
    ticket: u64,
    /// The view `ticket` was begun for.
    ticket_view: i64,
    staged: Option<(u64, Staged)>,
    scratch: Scene,
    /// The last submission's completion while it may still run.
    last_completion: Option<OwnedFd>,
    /// GLES sampled composer storage since the last submission.
    gles_read: bool,
    /// A failed submission: decline every later frame.
    broken: bool,
    /// Frosts by view and material order, as last submitted.
    frosts: HashMap<(i64, u32), CachedFrost>,
    /// Shared `BackdropGroup` frosts by `(view_id, group_id)` so tiles/cards
    /// sliding on or off screen do not shift the group leader's cache key.
    group_frosts: HashMap<(i64, i64), CachedFrost>,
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
}

impl State {
    /// `view_id` showed a frame the composer did not draw.
    fn unaccount(&mut self, view_id: i64) {
        crate::client_visibility::forget(view_id);
        plane_candidates::overlay_lost(view_id);
        self.frosts.retain(|&(view, _), _| view != view_id);
        self.group_frosts.retain(|&(view, _), _| view != view_id);
        self.partly_drawn(view_id);
    }

    /// `view_id`'s last buffer holds only part of its frame (a direct
    /// frame's overlay region): the next composed frame redraws everything.
    /// What it showed and hid is still known. Its frosts are made again,
    /// in the images they have: a direct frame with glass above its video
    /// makes them every frame.
    fn partly_drawn(&mut self, view_id: i64) {
        for (_, cached) in self
            .frosts
            .iter_mut()
            .filter(|((view, _), _)| *view == view_id)
        {
            cached.stale = true;
        }
        for (_, cached) in self
            .group_frosts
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
        static FRAME_LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FRAME_LOG.get_or_init(|| {
            std::env::var_os("DENIAL_STAGECRAFT_FRAME_LOG")
                .is_some_and(|v| !v.is_empty() && v != "0")
        }) {
            let mut mats = 0u32;
            let mut fresh = 0u32;
            let mut flat_g = 0u32;
            let mut full_g = 0u32;
            let mut fresh_desc: Vec<String> = Vec::new();
            for step in &staged.steps {
                if let Step::Material(m) = step {
                    mats += 1;
                    let g = &staged.glasses[m.record as usize];
                    if g.is_plain_flat()
                        || g.flat_interior_rect_with_edges(&staged.clips, &staged.edges)
                            .is_some()
                    {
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
                        fresh_desc.push(format!(
                            "r{}:g{}:h{}:{}x{}:s{:.1}",
                            m.record, gid, m.plan.halvings, w, h, m.plan.raw_sigma[0]
                        ));
                    }
                }
            }
            if fresh > 0 || mats > 2 || staged.slices_rewritten > 0 {
                let mut sh_rect = 0u32;
                let mut sh_path = 0u32;
                let mut sh_other = 0u32;
                for sh in &staged.shapes {
                    if sh.flags[0] == record::SHAPE_KIND_PATH {
                        sh_path += 1;
                    } else if sh.flags[0] == record::SHAPE_KIND_RRECT
                        && sh.flags[1] == 0
                        && sh.flags[2] == 0
                        && sh.params0[0] <= 0.0
                        && sh.radii_top == [0.0; 4]
                        && sh.radii_bottom == [0.0; 4]
                    {
                        sh_rect += 1;
                    } else {
                        sh_other += 1;
                    }
                }
                tracing::info!(
                    frame = self.vulkan_frames,
                    redrawn_pct = format!("{:.0}", 100.0 * pixels as f64 / whole.max(1) as f64),
                    mats,
                    flat_g,
                    full_g,
                    fresh,
                    why = format!("{:?}", staged.remade_why),
                    frosts = fresh_desc.join(","),
                    sh_rect,
                    sh_path,
                    sh_other,
                    tex = staged.tex_quads.len(),
                    slices = staged.slices_rewritten,
                    "stagecraft_frame"
                );
            }
        }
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

#[derive(Clone, Copy)]
struct DrawnSnap {
    bounds: [i32; 4],
    fingerprint: u64,
    interior: Option<([i32; 4], u64, bool)>,
    dim: Option<([i32; 4], f32)>,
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
    below_snapshot: Vec<DrawnSnap>,
    /// Uniform black dim multiplier baked into `frost` when it was rendered
    /// (in `[0.5, 1.0]`, 1.0 when no trailing dim scrim was peeled).
    dim_scale: f32,
    /// Hash of the material's `Glass` record (with `frost_scale = 1.0`) so
    /// dirty-region isolation knows when the material itself did not change.
    glass_hash: u64,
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
/// Maximum dormant frosts kept per view across `frosts` and `group_frosts`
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
    next_allocation: AtomicU64,
    dropped: Mutex<Vec<SliceKey>>,
    /// Retired slice images for later versions; taken before `state`'s
    /// allocator work, never while holding it the other way round.
    slice_pool: SlicePool,
    state: Mutex<State>,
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
        Ok(Self {
            gpu,
            placeholder,
            no_look,
            gbm: Mutex::new(gbm),
            slice_modifiers,
            float_modifiers,
            converts: convert::pool(),
            next_allocation: AtomicU64::new(1),
            dropped: Mutex::new(Vec::new()),
            slice_pool: SlicePool::new(),
            state: Mutex::new(State {
                targets: HashMap::new(),
                overlays: HashMap::new(),
                overlay_held: HashMap::new(),
                slices: HashMap::new(),
                clients: HashMap::new(),
                uploads: HashMap::new(),
                merged: HashMap::new(),
                frames: Vec::new(),
                serial: 0,
                completed: 0,
                ticket: 0,
                ticket_view: 0,
                staged: None,
                scratch: Scene::default(),
                last_completion: None,
                gles_read: false,
                broken: false,
                frosts: HashMap::new(),
                group_frosts: HashMap::new(),
                unaccounted: Vec::new(),
                shown: HashMap::new(),
                redraw_catch_up: redraw_catch_up(),
                last_gles_fence: None,
                looks: Vec::new(),
                tally: Tally::default(),
                full_covers: HashMap::new(),
            }),
        })
    }

    /// Imports the output buffer the engine renders into as `framebuffer`.
    /// A buffer that cannot be imported keeps its frames on GLES.
    pub fn add_target(&self, framebuffer: u32, dmabuf: &Dmabuf) {
        match self.gpu.import(dmabuf, Usage::Target, None) {
            Ok(image) => {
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
                true
            }
            Err(error) => {
                warn!(framebuffer, %error, "overlay buffer not imported; direct frames draw opaque");
                false
            }
        }
    }

    /// Releases what finished submissions held and destroys slice versions
    /// nothing uses any more. Raster thread, raster context current.
    pub fn reap(&self, gl: &crate::GlApi, display: &crate::EGLDisplayHandle) {
        self.reap_conversions(gl, display);
        let dropped = std::mem::take(&mut *lock(&self.dropped));
        let mut state = lock(&self.state);
        let mut completed = state.completed;
        for frame in &mut state.frames {
            if frame.idle() {
                completed = completed.max(frame.serial);
            }
        }
        state.completed = completed;
        if state
            .last_completion
            .as_ref()
            .is_some_and(|fd| device::wait_fd(fd.as_fd(), 0))
        {
            state.last_completion = None;
        }
        for key in dropped {
            if let Some(slice) = state.slices.get_mut(&key.allocation) {
                slice.engine_ref = false;
            }
        }
        let staged: Vec<SliceKey> = state
            .staged
            .as_ref()
            .map(|(_, staged)| staged.slices.clone())
            .unwrap_or_default();
        let retired: Vec<u64> = state
            .slices
            .iter()
            .filter(|(allocation, slice)| {
                !slice.engine_ref
                    && slice.last_serial <= completed
                    && !staged.iter().any(|key| key.allocation == **allocation)
            })
            .map(|(allocation, _)| *allocation)
            .collect();
        let serial = state.serial;
        for allocation in retired {
            let Some(slice) = state.slices.remove(&allocation) else {
                continue;
            };
            destroy_gl(gl, display, &slice);
            // A Vulkan-written version nothing else holds goes to the pool.
            if slice.egl_image == 0
                && let Ok(image) = Arc::try_unwrap(slice.image)
            {
                self.slice_pool.put(image);
            }
        }
        state.clients.retain(|weak, import| {
            !weak.is_gone() && serial - import.last_serial < CLIENT_IMPORT_IDLE_SUBMITS
        });
        state
            .uploads
            .retain(|_, import| serial - import.last_serial < CLIENT_IMPORT_IDLE_SUBMITS);
    }

    /// Drops a texture's SHM image once its source is gone; frames that
    /// still sample it hold it until they complete.
    pub fn forget_texture(&self, texture_id: i64) {
        self.forget_conversions(texture_id);
        let mut state = lock(&self.state);
        let retired = (
            state.uploads.remove(&texture_id),
            state.merged.remove(&texture_id),
        );
        drop(state);
        drop(retired);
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
        state.partly_drawn(view_id);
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
            && !state.unaccounted.contains(&view_id)
            && (state.frosts.iter().any(|(&(view, _), cached)| {
                view == view_id
                    && !cached.stale
                    && cached.idle_frames == 0
                    && cached.engine_token == Some(token)
            }) || state.group_frosts.iter().any(|(&(view, _), cached)| {
                view == view_id
                    && !cached.stale
                    && cached.idle_frames == 0
                    && cached.engine_token == Some(token)
            }))
    }

    /// A begun frame the composer will not draw: the engine composes it or
    /// drops it, after planning its damage (maybe with pins).
    /// The raster task ended: a staged frame its view's root present did
    /// not take is dropped with the client buffers it holds, and the view
    /// redraws whole.
    pub fn abandon_staged(&self) {
        let mut state = lock(&self.state);
        if let Some((_, staged)) = state.staged.take() {
            state.unaccount(staged.view_id);
        }
    }

    pub fn cancel(&self, ticket: u64) {
        let mut state = lock(&self.state);
        if state
            .staged
            .as_ref()
            .is_some_and(|(staged, _)| *staged == ticket)
        {
            state.staged = None;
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
        // The engine renders into storage at least its size. A pooled image
        // a little larger serves: slices change size as the shell moves
        // (recents cards, the overview).
        let pooled = self.slice_pool.take(width, height);
        {
            let mut state = lock(&self.state);
            state.tally.slices_pooled += u64::from(pooled.is_some());
            state.tally.slices_allocated += u64::from(pooled.is_none());
        }
        // A pooled image's contents are discarded: the engine clears every
        // slice it renders, from UNDEFINED.
        let image = if let Some(image) = pooled {
            image
        } else {
            // A miss gets storage a step larger, so a growing slice reuses
            // it for the next frames instead of allocating each one.
            self.gpu
                .slice_image(
                    (slice_step(width), slice_step(height)),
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
            _bo: None,
            egl_image: 0,
            gl_texture: 0,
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
        let state = lock(&self.state);
        if let Some(fence) = &state.last_completion
            && !device::wait_fd(fence.as_fd(), -1)
        {
            tracing::error!("could not wait for Stagecraft's last submission");
        }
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
        if state.gles_read || lock(&self.converts).unwaited {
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
        let (mut state, result) = match self.lock_free_frame() {
            Ok(mut state) => {
                let result = Self::submit_locked(
                    &mut state,
                    &self.gpu,
                    &self.slice_pool,
                    staged,
                    framebuffer,
                    damage,
                    wait,
                );
                (state, result)
            }
            Err(error) => (lock(&self.state), Err(error)),
        };
        if result.is_err() {
            if device::device_lost() {
                state.broken = true;
            }
            state.unaccount(staged.view_id);
        } else {
            // `producer_wait` gave a fresh fence while conversions were
            // unwaited: this submission followed them.
            self.conversions_waited();
        }
        result
    }

    /// The state, once a frame is free to record or one more may be made.
    /// With every frame in flight, waits for the oldest outside the lock,
    /// for at most `FRAME_WAIT`: the GPU has stopped completing work.
    fn lock_free_frame(&self) -> Result<std::sync::MutexGuard<'_, State>, String> {
        let deadline = std::time::Instant::now() + FRAME_WAIT;
        loop {
            let mut state = lock(&self.state);
            if state.frames.len() < MAX_FRAMES || state.frames.iter_mut().any(Frame::idle) {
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
                .min_by_key(|frame| frame.serial)
                .and_then(Frame::pending_completion);
            drop(state);
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let waited = match oldest {
                Some(completion) => device::wait_fd(
                    completion.as_fd(),
                    left.as_millis().min(i32::MAX as u128) as i32,
                ),
                // Tracked by its fence alone (its completion could not be
                // exported or copied): look again shortly.
                None => {
                    std::thread::sleep(left.min(std::time::Duration::from_millis(1)));
                    false
                }
            };
            if waited {
                // The sync file signals just before the fence: let the
                // fence catch up rather than spin on the lock.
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
    ) -> Result<Submitted, String> {
        // A transparent direct frame draws into the overlay buffer beside
        // the output buffer, from the draw above its cover.
        let from = staged
            .direct
            .as_ref()
            .filter(|direct| direct.transparent)
            .map_or(0, |direct| direct.cover + 1);
        let transparent = from > 0;
        let target = if transparent {
            state.overlays.get(&framebuffer)
        } else {
            state.targets.get(&framebuffer)
        }
        .cloned()
        .ok_or("staged frame for an output buffer Stagecraft did not import")?;
        let index = match state.frames.iter_mut().position(Frame::idle) {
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
        let unaccounted = state.unaccounted.contains(&view_id);
        let frame_damage: Vec<[i32; 4]> = to_target(damage.frame).collect();
        Self::resolve_frosts(state, gpu, staged, size, from, &frame_damage)?;
        if from == 0 {
            cull_after_frosts(staged, size);
            fold_glass_flat_overlays(staged, size);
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
        let fresh_leaders: Vec<u32> = staged
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Material(m) if m.fresh => Some(m.record),
                _ => None,
            })
            .collect();
        let mut above = from == 0;
        for step in &staged.steps {
            match step {
                Step::Draws(batch) => above |= batch.first + batch.count >= from,
                Step::Material(material)
                    if material.fresh
                        || material
                            .shared_with_leader
                            .is_some_and(|leader| fresh_leaders.contains(&leader)) =>
                {
                    added = record::pixels_union(added, staged.outputs[material.record as usize]);
                    if material.fresh {
                        inputs = record::pixels_union(inputs, material.plan.region);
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
        let mut repair_rects = Vec::new();
        if previous.is_some() {
            let own_f = own.map(|v| v as f32);
            let mut pieces = Vec::new();
            for rect in to_target(damage.buffer) {
                pieces.clear();
                record::rect_subtract(rect.map(|v| v as f32), own_f, &mut pieces);
                repair_rects.extend(pieces.iter().map(|piece| piece.map(|v| v as i32)));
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
        let area = match (region, previous) {
            (Some(region), _) => partial.or(region).unwrap_or([0; 4]),
            (None, Some(_)) => own,
            (None, None) => to_target(damage.buffer).fold(own, record::pixels_union),
        };
        let repair = previous.map(|source| device::Repair {
            source,
            rects: &repair_rects,
        });
        // Client buffers pass to the composer and back to their owner in
        // each submission; one still running may not have handed back what
        // this one takes: start after it. (A GLES wait already follows it.)
        let wait = wait.or_else(|| state.last_completion.as_ref().and_then(share));
        let serial = state.serial + 1;
        let completion = state.frames[index].submit_with_shapes(
            serial,
            &target,
            &staged.draws,
            &staged.glasses,
            &staged.flat_overlays,
            &staged.clips,
            &staged.edges,
            &staged.shapes,
            &staged.grad_stops,
            &staged.tex_quads,
            staged.direct_ndc,
            &staged.merges,
            &staged.steps,
            &staged.uploads,
            area,
            from,
            backdrop.as_ref().map(|(image, reads)| (image, *reads)),
            repair,
            wait,
        )?;
        state.serial = serial;
        if !transparent {
            state.shown.insert(view_id, Arc::clone(&target));
        } else if let Some((key, _)) = held {
            state.overlay_held.insert(framebuffer, key);
        }
        state.tally.repaired += u64::from(!repair_rects.is_empty());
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
        for upload in &staged.uploads {
            if let Some(import) = state
                .uploads
                .values_mut()
                .find(|import| Arc::ptr_eq(&import.image, &upload.image))
            {
                import.pixels = Some(upload.frame.pixels_id());
            }
        }
        // The merged images now hold these layers.
        for window in staged
            .merged_windows
            .drain(..)
            .filter(|window| window.drawn)
        {
            state
                .merged
                .insert(window.texture_id, (window.image, Some(window.keys)));
        }
        let mut sampled = |image: &Arc<Image>| {
            for import in state.clients.values_mut() {
                if Arc::ptr_eq(&import.image, image) {
                    import.last_serial = serial;
                }
            }
            for import in state.uploads.values_mut() {
                if Arc::ptr_eq(&import.image, image) {
                    import.last_serial = serial;
                }
            }
        };
        for batch in staged.merges.iter().flat_map(|merge| &merge.batches) {
            sampled(&batch.image);
        }
        let mut active_frost_records: Vec<u32> = Vec::new();
        let mut active_group_ids: Vec<i64> = Vec::new();
        for step in &staged.steps {
            let layers = match step {
                Step::Draws(batch) => batch.layers.as_ref(),
                Step::Material(material) => material
                    .window
                    .as_ref()
                    .and_then(|window| window.layers.as_ref()),
                Step::Shapes { .. } | Step::TexQuads { .. } => None,
            };
            for image in layers.into_iter().flat_map(|layers| layers.iter()) {
                sampled(image);
            }
            match step {
                Step::Draws(batch) => sampled(&batch.image),
                Step::Shapes { .. } => {}
                Step::TexQuads { image, .. } => sampled(image),
                Step::Material(material) => {
                    if let Some(window) = &material.window {
                        sampled(&window.image);
                    }
                    if material.shared_with_leader.is_none()
                        && let Some(frost) = &material.frost
                    {
                        let entry = CachedFrost {
                            frost: Arc::clone(frost),
                            plan: material.plan,
                            backdrop_token: staged.backdrop_tokens[material.record as usize],
                            engine_token: staged.engine_tokens[material.record as usize],
                            below: material.below,
                            below_snapshot: staged
                                .below_snapshots
                                .remove(&material.record)
                                .unwrap_or_default(),
                            dim_scale: staged
                                .dim_scales
                                .remove(&material.record)
                                .unwrap_or(1.0),
                            glass_hash: staged
                                .glass_hashes
                                .remove(&material.record)
                                .unwrap_or(0),
                            made: material.made,
                            stale: false,
                            idle_frames: 0,
                        };
                        if material.window.is_none()
                            && let Some(gid) = staged
                                .backdrop_groups
                                .get(material.record as usize)
                                .copied()
                                .flatten()
                        {
                            active_group_ids.push(gid);
                            state.group_frosts.insert((staged.view_id, gid), entry);
                        } else {
                            active_frost_records.push(material.record);
                            state.frosts.insert((staged.view_id, material.record), entry);
                        }
                    }
                }
            }
        }
        // Materials this view no longer shows: keep downscaled untracked frosts
        // dormant for a bounded window so reopening a drawer/shade/folder over
        // an unchanged backdrop hits the cache on frame 1, dropping immediately
        // if any frame damage touches the cached region.
        let frame_damage: Vec<[i32; 4]> = to_target(damage.frame).collect();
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
        state.frosts.retain(|&(view, order), cached| {
            view != staged.view_id
                || active_frost_records.contains(&order)
                || update_dormant(cached)
        });
        state.group_frosts.retain(|&(view, gid), cached| {
            view != staged.view_id
                || active_group_ids.contains(&gid)
                || staged.backdrop_groups.iter().any(|&g| g == Some(gid))
                || update_dormant(cached)
        });
        let mut dormant_ages: Vec<u32> = state
            .frosts
            .iter()
            .filter(|((v, _), c)| *v == staged.view_id && c.idle_frames > 0)
            .map(|(_, c)| c.idle_frames)
            .chain(
                state
                    .group_frosts
                    .iter()
                    .filter(|((v, _), c)| *v == staged.view_id && c.idle_frames > 0)
                    .map(|(_, c)| c.idle_frames),
            )
            .collect();
        if dormant_ages.len() > MAX_DORMANT_FROSTS_PER_VIEW {
            dormant_ages.sort_unstable();
            let cutoff = dormant_ages[MAX_DORMANT_FROSTS_PER_VIEW - 1];
            let mut kept = 0usize;
            state.frosts.retain(|&(v, _), c| {
                if v != staged.view_id || c.idle_frames == 0 {
                    return true;
                }
                if c.idle_frames <= cutoff && kept < MAX_DORMANT_FROSTS_PER_VIEW {
                    kept += 1;
                    true
                } else {
                    false
                }
            });
            state.group_frosts.retain(|&(v, _), c| {
                if v != staged.view_id || c.idle_frames == 0 {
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
        state.last_completion = completion.as_ref().and_then(share);
        if region.is_some() {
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
        let added = (region.is_none() && !record::pixels_empty(added))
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
    fn resolve_frosts(
        state: &State,
        gpu: &Gpu,
        staged: &mut Staged,
        size: (u32, u32),
        from: u32,
        damage: &[[i32; 4]],
    ) -> Result<(), String> {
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
            below_snapshots,
            dim_scales,
            glass_hashes,
            outputs,
            remade_why,
            frosts_allocated,
            ..
        } = staged;
        // Pre-scan for `BackdropGroup` siblings with matching blur parameters
        // on the same side of any direct-overlay cover: they share one frost
        // over the union of their read regions, avoiding per-tile frost passes
        // and render-pass breaks.
        struct GroupCandidate {
            leader: u32,
            base_plan: FrostPlan,
            base_is_real: bool,
            anchor_region: Option<[i32; 4]>,
            region: Option<[i32; 4]>,
            count: usize,
            real_count: usize,
            compatible: bool,
        }
        let mut candidates: HashMap<(bool, i64), GroupCandidate> = HashMap::new();
        let mut scan_above = from == 0;
        for step in steps.iter() {
            match step {
                Step::Draws(batch) => {
                    scan_above |= batch.first + batch.count >= from;
                }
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
                    let key = (scan_above, gid);
                    match candidates.get_mut(&key) {
                        Some(entry) => {
                            if material.plan.same_raw_blur(&entry.base_plan) {
                                if is_real
                                    && (!entry.base_is_real
                                        || material.plan.levels() > entry.base_plan.levels())
                                {
                                    entry.base_plan = material.plan;
                                    entry.base_is_real = true;
                                }
                                if is_real {
                                    entry.region = Some(match entry.region {
                                        Some(prev) => {
                                            record::pixels_union(prev, material.plan.region)
                                        }
                                        None => material.plan.region,
                                    });
                                    entry.real_count += 1;
                                } else {
                                    entry.anchor_region = Some(match entry.anchor_region {
                                        Some(prev) => {
                                            record::pixels_union(prev, material.plan.region)
                                        }
                                        None => material.plan.region,
                                    });
                                }
                                entry.count += 1;
                            } else {
                                entry.compatible = false;
                            }
                        }
                        None => {
                            candidates.insert(
                                key,
                                GroupCandidate {
                                    leader: material.record,
                                    base_plan: material.plan,
                                    base_is_real: is_real,
                                    anchor_region: (!is_real).then_some(material.plan.region),
                                    region: is_real.then_some(material.plan.region),
                                    count: 1,
                                    real_count: usize::from(is_real),
                                    compatible: true,
                                },
                            );
                        }
                    }
                }
                Step::Material(_) | Step::Shapes { .. } | Step::TexQuads { .. } => {}
            }
        }
        let shared_groups: HashMap<(bool, i64), (u32, FrostPlan)> = candidates
            .into_iter()
            .filter_map(|(key, candidate)| {
                if !candidate.compatible || candidate.count < 2 || candidate.real_count == 0 {
                    return None;
                }
                let children = candidate.region?;
                // When a BackdropGroup has a fixed anchor (e.g. Quick Settings
                // panel), keep its full viewport region stable instead of
                // growing/shrinking as children slide in and out.
                let region = candidate
                    .anchor_region
                    .map_or(children, |ar| record::pixels_union(ar, children));
                let plan = candidate.base_plan.with_region(region, size)?;
                Some((key, (candidate.leader, plan)))
            })
            .collect();
        let mut shared_resolved: HashMap<
            (bool, i64),
            (Arc<Frost>, FrostPlan, u64, bool, u32, f32),
        > = HashMap::new();

        // What each step drew so far, in paint order: where, a fingerprint
        // of what, whether its content changes are left to `damage`, whether
        // it is a material whose frost was remade this frame, an optional
        // target-space interior `(rect, fingerprint, opaque_overwrite)` where
        // its pixels depend only on `interior_fingerprint` (not moving outer
        // bounds/corners/clips), and an optional uniform black dim `(rect, scale)`
        // that scales opaque target pixels linearly by `scale` inside `rect`.
        struct DrawnEntry {
            bounds: [i32; 4],
            fingerprint: u64,
            tracked: bool,
            remade: bool,
            interior: Option<([i32; 4], u64, bool)>,
            dim: Option<([i32; 4], f32)>,
        }
        let Some(last_material) = steps.iter().rposition(|step| matches!(step, Step::Material(_)))
        else {
            return Ok(());
        };
        let mut drawn: Vec<DrawnEntry> = Vec::new();
        let mut above = from == 0;
        for step in &mut steps[..=last_material] {
            let material = match step {
                Step::Draws(batch) => {
                    above |= batch.first + batch.count >= from;
                    let range = batch.first as usize..(batch.first + batch.count) as usize;
                    for draw in &draws[range] {
                        let mut fingerprint = DefaultHasher::new();
                        if !batch.damage_tracked {
                            fingerprint.write_u64(batch.content);
                        }
                        fingerprint.write_usize(Arc::as_ptr(&batch.look) as usize);
                        fingerprint.write_u8(u8::from(batch.nearest));
                        draw.hash_into(clips, edges, &mut fingerprint);
                        let interior = (!batch.damage_tracked)
                            .then(|| draw.constant_sample_interior(size))
                            .flatten()
                            .map(|rect| {
                                let mut inner = DefaultHasher::new();
                                inner.write_u8(1);
                                inner.write_u64(batch.content);
                                inner.write_usize(Arc::as_ptr(&batch.look) as usize);
                                inner.write_u8(u8::from(batch.nearest));
                                draw.hash_constant_sample(&mut inner);
                                (rect, inner.finish(), false)
                            });
                        drawn.push(DrawnEntry {
                            bounds: draw.bounds(size),
                            fingerprint: fingerprint.finish(),
                            tracked: batch.damage_tracked,
                            remade: false,
                            interior,
                            dim: None,
                        });
                    }
                    continue;
                }
                Step::Material(material) => material,
                Step::Shapes { first, count } => {
                    let m = output_from_scene.0;
                    let axis_aligned =
                        (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0);
                    let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                    let scene_bounds_to_target = |quad: [f32; 4]| -> [i32; 4] {
                        let c0 = pt(quad[0], quad[1]);
                        let c1 = pt(quad[2], quad[1]);
                        let c2 = pt(quad[0], quad[3]);
                        let c3 = pt(quad[2], quad[3]);
                        [
                            c0.0.min(c1.0).min(c2.0).min(c3.0).floor() as i32,
                            c0.1.min(c1.1).min(c2.1).min(c3.1).floor() as i32,
                            c0.0.max(c1.0).max(c2.0).max(c3.0).ceil() as i32,
                            c0.1.max(c1.1).max(c2.1).max(c3.1).ceil() as i32,
                        ]
                    };
                    for sh in &shapes[*first as usize..(*first + *count) as usize] {
                        let mut sh_norm = *sh;
                        sh_norm.aux[0] = 0;
                        sh_norm.aux[1] = 0;
                        let mut h = DefaultHasher::new();
                        h.write_u8(2);
                        // SAFETY: Shape is #[repr(C)] plain f32/u32 with no padding.
                        let bytes = unsafe {
                            std::slice::from_raw_parts(
                                (&sh_norm as *const record::Shape).cast::<u8>(),
                                std::mem::size_of::<record::Shape>(),
                            )
                        };
                        h.write(bytes);
                        if sh.flags[1] > 0 {
                            let c0 = sh.aux[0] as usize;
                            let c1 = (c0 + sh.flags[1] as usize).min(clips.len());
                            for cl in &clips[c0..c1] {
                                let cl_norm = cl.normalized_for_hash();
                                let cb = unsafe {
                                    std::slice::from_raw_parts(
                                        (&cl_norm as *const ClipRecord).cast::<u8>(),
                                        std::mem::size_of::<ClipRecord>(),
                                    )
                                };
                                h.write(cb);
                            }
                        }
                        if sh.flags[0] == record::SHAPE_KIND_RRECT && sh.flags[2] > 0 {
                            let g0 = sh.aux[1] as usize;
                            let g1 = (g0 + sh.flags[2] as usize).min(grad_stops.len());
                            for gs in &grad_stops[g0..g1] {
                                let gb = unsafe {
                                    std::slice::from_raw_parts(
                                        (gs as *const record::GradStop).cast::<u8>(),
                                        std::mem::size_of::<record::GradStop>(),
                                    )
                                };
                                h.write(gb);
                            }
                        } else if sh.flags[0] == record::SHAPE_KIND_PATH && sh.flags[2] > 0 {
                            let e0 = sh.aux[1] as usize;
                            let e1 = (e0 + sh.flags[2] as usize).min(edges.len());
                            for e in &edges[e0..e1] {
                                for v in e {
                                    h.write_u32(v.to_bits());
                                }
                            }
                        }
                        // Solid filled rect/rrect (unclipped or axis-aligned
                        // clipped) has a flat constant interior so sliding or
                        // resizing backing sheets do not invalidate frosts
                        // sitting strictly inside them.
                        let interior = if axis_aligned
                            && sh.flags[0] == record::SHAPE_KIND_RRECT
                            && sh.flags[2] == 0
                            && sh.params0[0] <= 0.0
                        {
                            let max_rx = sh.radii_top[0]
                                .max(sh.radii_top[2])
                                .max(sh.radii_bottom[0])
                                .max(sh.radii_bottom[2]);
                            let max_ry = sh.radii_top[1]
                                .max(sh.radii_top[3])
                                .max(sh.radii_bottom[1])
                                .max(sh.radii_bottom[3]);
                            let il = (sh.rect[0] + max_rx).max(sh.quad[0]);
                            let it = (sh.rect[1] + max_ry).max(sh.quad[1]);
                            let ir = (sh.rect[2] - max_rx).min(sh.quad[2]);
                            let ib = (sh.rect[3] - max_ry).min(sh.quad[3]);
                            if ir > il && ib > it {
                                let r0 = pt(il, it);
                                let r1 = pt(ir, ib);
                                let mut tl = r0.0.min(r1.0);
                                let mut tt = r0.1.min(r1.1);
                                let mut tr = r0.0.max(r1.0);
                                let mut tb = r0.1.max(r1.1);
                                let clip_ok = if sh.flags[1] > 0 {
                                    let det = m[0] * m[4] - m[1] * m[3];
                                    if det.abs() > 1e-6 {
                                        let inv = 1.0 / det;
                                        let a00 = m[4] * inv;
                                        let a01 = -m[1] * inv;
                                        let a02 = (m[1] * m[5] - m[2] * m[4]) * inv;
                                        let a10 = -m[3] * inv;
                                        let a11 = m[0] * inv;
                                        let a12 = (m[2] * m[3] - m[0] * m[5]) * inv;
                                        let scene_from_target = [
                                            [a00, a01, a02, 0.0],
                                            [a10, a11, a12, 0.0],
                                            [0.0, 0.0, 1.0, 0.0],
                                        ];
                                        if let Some([cl, ct, cr, cb]) =
                                            record::shrink_rect_by_clips(
                                                [tl, tt, tr, tb],
                                                &scene_from_target,
                                                ClipSpan {
                                                    first: sh.aux[0],
                                                    count: sh.flags[1],
                                                },
                                                clips,
                                                edges,
                                            )
                                        {
                                            tl = cl;
                                            tt = ct;
                                            tr = cr;
                                            tb = cb;
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    }
                                } else {
                                    true
                                };
                                // Preserve exact screen edges when the rect
                                // reaches or crosses them (no interior AA edge).
                                let w = size.0 as i32;
                                let h_px = size.1 as i32;
                                let left = if tl <= 0.0 {
                                    0
                                } else {
                                    tl.ceil() as i32 + 1
                                };
                                let top = if tt <= 0.0 {
                                    0
                                } else {
                                    tt.ceil() as i32 + 1
                                };
                                let right = if tr >= w as f32 {
                                    w
                                } else {
                                    tr.floor() as i32 - 1
                                };
                                let bottom = if tb >= h_px as f32 {
                                    h_px
                                } else {
                                    tb.floor() as i32 - 1
                                };
                                let rect =
                                    record::pixels_intersect([left, top, right, bottom], [0, 0, w, h_px]);
                                if clip_ok && !record::pixels_empty(rect) {
                                    let mut inner = DefaultHasher::new();
                                    inner.write_u8(3);
                                    for c in sh.color {
                                        inner.write_u32(c.to_bits());
                                    }
                                    inner.write_u32(sh.params0[3].to_bits());
                                    let opaque =
                                        from == 0 && sh.color[3] * sh.params0[3] >= 1.0 - 1e-4;
                                    Some((rect, inner.finish(), opaque))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        // Unclipped axis-aligned pure-black translucent fill
                        // over an opaque main target scales target RGB linearly
                        // by `(1 - alpha)` inside its exact covered pixels.
                        let dim = if from == 0
                            && axis_aligned
                            && sh.flags[0] == record::SHAPE_KIND_RRECT
                            && sh.flags[1] == 0
                            && sh.flags[2] == 0
                            && sh.params0[0] <= 0.0
                            && sh.radii_top == [0.0; 4]
                            && sh.radii_bottom == [0.0; 4]
                            && sh.color[0] == 0.0
                            && sh.color[1] == 0.0
                            && sh.color[2] == 0.0
                        {
                            let a = (sh.color[3] * sh.params0[3]).clamp(0.0, 1.0);
                            if a <= 0.5 {
                                let il = sh.rect[0].max(sh.quad[0]);
                                let it = sh.rect[1].max(sh.quad[1]);
                                let ir = sh.rect[2].min(sh.quad[2]);
                                let ib = sh.rect[3].min(sh.quad[3]);
                                if ir > il && ib > it {
                                    let r0 = pt(il, it);
                                    let r1 = pt(ir, ib);
                                    let rect = record::pixels_intersect(
                                        [
                                            r0.0.min(r1.0).ceil() as i32,
                                            r0.1.min(r1.1).ceil() as i32,
                                            r0.0.max(r1.0).floor() as i32,
                                            r0.1.max(r1.1).floor() as i32,
                                        ],
                                        [0, 0, size.0 as i32, size.1 as i32],
                                    );
                                    (!record::pixels_empty(rect)).then_some((rect, 1.0 - a))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        drawn.push(DrawnEntry {
                            bounds: scene_bounds_to_target(sh.quad),
                            fingerprint: h.finish(),
                            tracked: false,
                            remade: false,
                            interior,
                            dim,
                        });
                    }
                    continue;
                }
                Step::TexQuads {
                    nearest,
                    first,
                    count,
                    content,
                    ..
                } => {
                    let scene_bounds_to_target = |quad: [f32; 4]| -> [i32; 4] {
                        let m = output_from_scene.0;
                        let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                        let c0 = pt(quad[0], quad[1]);
                        let c1 = pt(quad[2], quad[1]);
                        let c2 = pt(quad[0], quad[3]);
                        let c3 = pt(quad[2], quad[3]);
                        [
                            c0.0.min(c1.0).min(c2.0).min(c3.0).floor() as i32,
                            c0.1.min(c1.1).min(c2.1).min(c3.1).floor() as i32,
                            c0.0.max(c1.0).max(c2.0).max(c3.0).ceil() as i32,
                            c0.1.max(c1.1).max(c2.1).max(c3.1).ceil() as i32,
                        ]
                    };
                    for tq in &tex_quads[*first as usize..(*first + *count) as usize] {
                        let mut tq_norm = *tq;
                        tq_norm.flags[2] = 0;
                        let mut h = DefaultHasher::new();
                        h.write_u8(3);
                        h.write_u64(*content);
                        h.write_u8(u8::from(*nearest));
                        let bytes = unsafe {
                            std::slice::from_raw_parts(
                                (&tq_norm as *const record::TexQuad).cast::<u8>(),
                                std::mem::size_of::<record::TexQuad>(),
                            )
                        };
                        h.write(bytes);
                        if tq.flags[1] > 0 {
                            let c0 = tq.flags[2] as usize;
                            let c1 = (c0 + tq.flags[1] as usize).min(clips.len());
                            for cl in &clips[c0..c1] {
                                let cl_norm = cl.normalized_for_hash();
                                let cb = unsafe {
                                    std::slice::from_raw_parts(
                                        (&cl_norm as *const ClipRecord).cast::<u8>(),
                                        std::mem::size_of::<ClipRecord>(),
                                    )
                                };
                                h.write(cb);
                            }
                        }
                        drawn.push(DrawnEntry {
                            bounds: scene_bounds_to_target(tq.quad),
                            fingerprint: h.finish(),
                            tracked: false,
                            remade: false,
                            interior: None,
                            dim: None,
                        });
                    }
                    continue;
                }
            };
            let record = material.record as usize;
            if let Some((_, content)) = &material.frozen {
                // No frost to make: what it draws is its record and frost.
                let mut fingerprint = DefaultHasher::new();
                fingerprint.write_u64(*content);
                glasses[record].hash_into(clips, edges, &mut fingerprint);
                drawn.push(DrawnEntry {
                    bounds: outputs[record],
                    fingerprint: fingerprint.finish(),
                    tracked: false,
                    remade: false,
                    interior: None,
                    dim: None,
                });
                continue;
            }
            let group_key = (material.window.is_none())
                .then(|| backdrop_groups.get(record).copied().flatten())
                .flatten()
                .map(|gid| (above, gid));
            if let Some(key) = group_key
                && let Some((
                    shared_frost,
                    shared_plan,
                    leader_made,
                    leader_fresh,
                    leader_record,
                    leader_frost_scale,
                )) = shared_resolved.get(&key)
            {
                glasses[record].place_frost(shared_plan, shared_frost.last_storage());
                glasses[record].set_frost_scale(*leader_frost_scale);
                material.plan = *shared_plan;
                material.frost = Some(Arc::clone(shared_frost));
                material.fresh = false;
                material.shared_with_leader = Some(*leader_record);
                material.below = 0;
                material.made = *leader_made;
                remade_why[4] += 1;
                let mut fingerprint = DefaultHasher::new();
                fingerprint.write_u64(material.made);
                glasses[record].hash_into(clips, edges, &mut fingerprint);
                drawn.push(DrawnEntry {
                    bounds: outputs[record],
                    fingerprint: fingerprint.finish(),
                    tracked: false,
                    remade: *leader_fresh,
                    interior: None,
                    dim: None,
                });
                continue;
            }
            let is_group_leader = group_key.and_then(|key| {
                shared_groups
                    .get(&key)
                    .filter(|&&(leader, _)| leader == material.record)
                    .map(|&(_, plan)| (key, plan))
            });
            if glasses[record].is_anchor() && is_group_leader.is_none() {
                // Anchor with no visible real siblings in this BackdropGroup:
                // skip frost work completely.
                material.frost = None;
                material.fresh = false;
                continue;
            }
            if let Some((_, shared_plan)) = is_group_leader {
                material.plan = shared_plan;
            }
            let peel_dim = from == 0 && material.window.is_none();
            let below_for = |region: [i32; 4]| {
                // An opaque flat-interior glass covering all of `region`
                // overwrites every pixel below it, so earlier entries cannot
                // affect `region`.
                let start = drawn
                    .iter()
                    .rposition(|entry| {
                        entry.interior.is_some_and(|(rect, _, opaque)| {
                            opaque && record::pixels_contain(rect, region)
                        })
                    })
                    .unwrap_or(0);
                let matching: Vec<usize> = (start..drawn.len())
                    .filter(|&i| record::pixels_overlap(drawn[i].bounds, region))
                    .collect();
                let mut end = matching.len();
                let mut dim_scale = 1.0f32;
                if peel_dim {
                    while end > 0 {
                        let entry = &drawn[matching[end - 1]];
                        if let Some((d_rect, d_scale)) = entry.dim
                            && record::pixels_contain(d_rect, region)
                            && dim_scale * d_scale >= 0.5
                        {
                            dim_scale *= d_scale;
                            end -= 1;
                        } else {
                            break;
                        }
                    }
                }
                let mut below = DefaultHasher::new();
                let mut damaged = false;
                let mut below_changed = false;
                for &idx in &matching[..end] {
                    let entry = &drawn[idx];
                    if let Some((rect, inner_fp, _)) = entry.interior
                        && record::pixels_contain(rect, region)
                    {
                        below.write_u64(inner_fp);
                    } else {
                        below.write_u64(entry.fingerprint);
                        damaged = damaged
                            || (entry.tracked && damage_reaches(damage, entry.bounds, region));
                    }
                    below_changed |= entry.remade;
                }
                (below.finish(), damaged, below_changed, dim_scale)
            };
            let snap_below = |region: [i32; 4]| -> Vec<DrawnSnap> {
                let start = drawn
                    .iter()
                    .rposition(|entry| {
                        entry.interior.is_some_and(|(rect, _, opaque)| {
                            opaque && record::pixels_contain(rect, region)
                        })
                    })
                    .unwrap_or(0);
                let matching: Vec<usize> = (start..drawn.len())
                    .filter(|&i| record::pixels_overlap(drawn[i].bounds, region))
                    .collect();
                let mut end = matching.len();
                let mut dim_scale = 1.0f32;
                if peel_dim {
                    while end > 0 {
                        let entry = &drawn[matching[end - 1]];
                        if let Some((d_rect, d_scale)) = entry.dim
                            && record::pixels_contain(d_rect, region)
                            && dim_scale * d_scale >= 0.5
                        {
                            dim_scale *= d_scale;
                            end -= 1;
                        } else {
                            break;
                        }
                    }
                }
                matching[..end]
                    .iter()
                    .map(|&idx| {
                        let entry = &drawn[idx];
                        DrawnSnap {
                            bounds: entry.bounds,
                            fingerprint: entry.fingerprint,
                            interior: entry.interior,
                            dim: entry.dim,
                        }
                    })
                    .collect()
            };
            let hash_snap_region = |snap: &[DrawnSnap], region: [i32; 4]| -> (u64, f32) {
                let start = snap
                    .iter()
                    .rposition(|entry| {
                        entry.interior.is_some_and(|(rect, _, opaque)| {
                            opaque && record::pixels_contain(rect, region)
                        })
                    })
                    .unwrap_or(0);
                let matching: Vec<usize> = (start..snap.len())
                    .filter(|&i| record::pixels_overlap(snap[i].bounds, region))
                    .collect();
                let mut end = matching.len();
                let mut dim_scale = 1.0f32;
                if peel_dim {
                    while end > 0 {
                        let entry = &snap[matching[end - 1]];
                        if let Some((d_rect, d_scale)) = entry.dim
                            && record::pixels_contain(d_rect, region)
                            && dim_scale * d_scale >= 0.5
                        {
                            dim_scale *= d_scale;
                            end -= 1;
                        } else {
                            break;
                        }
                    }
                }
                let mut h = DefaultHasher::new();
                for &idx in &matching[..end] {
                    let entry = &snap[idx];
                    if let Some((rect, inner_fp, _)) = entry.interior
                        && record::pixels_contain(rect, region)
                    {
                        h.write_u64(inner_fp);
                    } else {
                        h.write_u64(entry.fingerprint);
                    }
                }
                (h.finish(), dim_scale)
            };
            let token = backdrop_tokens[record];
            let cached = group_key
                .and_then(|(_, gid)| state.group_frosts.get(&(*view_id, gid)))
                .or_else(|| state.frosts.get(&(*view_id, material.record)));
            let is_unchanged = |cached: &CachedFrost, below: u64, damaged: bool| {
                !cached.stale
                    && match token {
                        Some(_) => cached.backdrop_token == token,
                        None => cached.below == below && !damaged,
                    }
            };
            // A cached frost covering a cell-aligned superset of the needed
            // region (with the same blur kernel and unchanged backdrop under
            // either the whole cached region or strictly under the current
            // material's needed region) serves moving/shrinking sheets and
            // sliding untracked window cards (e.g. Recents) without re-blurring.
            let superset_ok = material.window.is_none() || token.is_none();
            let superset_hit = cached.and_then(|cached| {
                let compatible = cached.plan == material.plan
                    || (superset_ok && cached.plan.covers(&material.plan));
                if !compatible {
                    return None;
                }
                let (c_below, c_damaged, c_below_changed, c_dim) = below_for(cached.plan.region);
                if !c_below_changed && is_unchanged(cached, c_below, c_damaged) {
                    return Some((cached, cached.below, c_dim / cached.dim_scale));
                }
                // Subregion-exact superset reuse: if unrelated animations moved
                // outside `material.plan.region` (which already includes full
                // blur kernel margin + refraction reach), every texel this
                // material reads is still bit-identical to `cached.frost`.
                if superset_ok
                    && token.is_none()
                    && !cached.stale
                    && !c_damaged
                    && !cached.below_snapshot.is_empty()
                {
                    let (sub_below, sub_damaged, sub_changed, sub_dim) =
                        below_for(material.plan.region);
                    let (snap_hash, snap_dim) =
                        hash_snap_region(&cached.below_snapshot, material.plan.region);
                    if !sub_changed && !sub_damaged && sub_below == snap_hash {
                        let baked = cached.dim_scale * snap_dim;
                        if baked >= 0.5 {
                            return Some((cached, cached.below, sub_dim / baked));
                        }
                    }
                }
                None
            });
            let (frost, kept, below, snapshot, stored_dim_scale, frost_scale, dirty_why) =
                if let Some((cached, c_below, f_scale)) = superset_hit {
                    remade_why[4] += 1;
                    material.plan = cached.plan;
                    (
                        Arc::clone(&cached.frost),
                        Some(cached.made),
                        c_below,
                        cached.below_snapshot.clone(),
                        cached.dim_scale,
                        f_scale,
                        4usize,
                    )
                } else {
                    // When a material with downscaled blur misses only because its
                    // region moved or grew over a static backdrop, expand the frost
                    // once to the whole output so the rest of the slide/swipe reuses
                    // it via the superset path above (subregion snapshots keep it
                    // immune to unrelated outside animations). Also keep an already
                    // full-output plan instead of shrinking back to a sliver and
                    // ping-ponging on the very next frame.
                    let mut expanded = false;
                    let full_region = [0, 0, size.0 as i32, size.1 as i32];
                    if superset_ok
                        && material.plan.halvings >= 1
                        && let Some(cached) = cached
                        && !cached.stale
                        && cached.plan.same_blur(&material.plan)
                    {
                        if cached.plan.region == full_region
                            && let Some(whole_plan) = material.plan.with_region(full_region, size)
                            && whole_plan.covers(&material.plan)
                        {
                            material.plan = whole_plan;
                            expanded = true;
                        } else if !cached.plan.covers(&material.plan) {
                            let (old_below, old_damaged, old_below_changed, _) =
                                below_for(cached.plan.region);
                            if !old_below_changed
                                && is_unchanged(cached, old_below, old_damaged)
                                && let Some(whole_plan) =
                                    material.plan.with_region(full_region, size)
                                && whole_plan.covers(&material.plan)
                            {
                                material.plan = whole_plan;
                                expanded = true;
                            }
                        }
                    }
                    let (below, damaged, below_changed, cur_dim) = below_for(material.plan.region);
                    // Diagnostic: why a cached frost is made again.
                    let why_idx = match cached {
                        Some(_) if below_changed => 0,
                        Some(cached) if expanded || cached.plan != material.plan => 1,
                        Some(cached) if !is_unchanged(cached, below, damaged) => {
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
                    let snap = if superset_ok && token.is_none() {
                        snap_below(material.plan.region)
                    } else {
                        Vec::new()
                    };
                    (frost, None, below, snap, cur_dim, 1.0f32, why_idx)
                };
            glasses[record].place_frost(&material.plan, frost.last_storage());
            let mut gh = DefaultHasher::new();
            glasses[record].hash_into(clips, edges, &mut gh);
            let cur_glass_hash = gh.finish();
            glasses[record].set_frost_scale(frost_scale);
            let fresh = kept.is_none();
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
                && (prev.dim_scale - stored_dim_scale).abs() <= 1e-6
                && !prev.below_snapshot.is_empty()
                && !snapshot.is_empty()
            {
                let old_s = prev.below_snapshot.as_slice();
                let new_s = snapshot.as_slice();
                let mut dirty: Option<[i32; 4]> = None;
                let mut add_dirty = |r: [i32; 4]| {
                    dirty = Some(match dirty {
                        Some(acc) => record::pixels_union(acc, r),
                        None => r,
                    });
                };
                if old_s.len() == new_s.len() {
                    for (a, b) in old_s.iter().zip(new_s.iter()) {
                        if a.bounds != b.bounds
                            || a.fingerprint != b.fingerprint
                            || a.interior != b.interior
                        {
                            add_dirty(a.bounds);
                            add_dirty(b.bounds);
                        }
                    }
                } else {
                    let mut pre = 0usize;
                    let min_len = old_s.len().min(new_s.len());
                    while pre < min_len
                        && old_s[pre].bounds == new_s[pre].bounds
                        && old_s[pre].fingerprint == new_s[pre].fingerprint
                        && old_s[pre].interior == new_s[pre].interior
                    {
                        pre += 1;
                    }
                    let mut suf = 0usize;
                    while suf < min_len - pre {
                        let a = &old_s[old_s.len() - 1 - suf];
                        let b = &new_s[new_s.len() - 1 - suf];
                        if a.bounds == b.bounds
                            && a.fingerprint == b.fingerprint
                            && a.interior == b.interior
                        {
                            suf += 1;
                        } else {
                            break;
                        }
                    }
                    for a in &old_s[pre..old_s.len() - suf] {
                        add_dirty(a.bounds);
                    }
                    for b in &new_s[pre..new_s.len() - suf] {
                        add_dirty(b.bounds);
                    }
                }
                dirty.and_then(|d| {
                    let cell = (1i32 << material.plan.halvings) as f32;
                    let max_r = material.plan.radius[0].max(material.plan.radius[1]);
                    let pad = ((max_r + 2.0) * cell + 96.0).ceil() as i32;
                    let expanded = record::pixels_intersect(
                        [
                            d[0].saturating_sub(pad),
                            d[1].saturating_sub(pad),
                            d[2].saturating_add(pad),
                            d[3].saturating_add(pad),
                        ],
                        outputs[record],
                    );
                    (!record::pixels_empty(expanded)
                        && !record::pixels_contain(expanded, outputs[record]))
                    .then_some((prev.made, expanded))
                })
            } else {
                None
            };
            if !snapshot.is_empty() {
                below_snapshots.insert(material.record, snapshot);
            }
            dim_scales.insert(material.record, stored_dim_scale);
            glass_hashes.insert(material.record, cur_glass_hash);
            if let Some((key, _)) = is_group_leader {
                shared_resolved.insert(
                    key,
                    (
                        Arc::clone(&frost),
                        material.plan,
                        made,
                        fresh,
                        material.record,
                        frost_scale,
                    ),
                );
            }
            material.frost = Some(frost);
            material.fresh = fresh;
            material.shared_with_leader = None;
            material.below = below;
            let drawn_made = isolated_dirty.map_or(made, |(prev_made, _)| prev_made);
            material.made = drawn_made;
            if glasses[record].is_anchor() {
                // Frost-only anchor draws no pixels to the target.
                continue;
            }
            // What the material draws, for the materials above it.
            let mut fingerprint = DefaultHasher::new();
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
                let flat_rect = if glass.is_plain_flat() {
                    glass.plain_flat_cover(size)
                } else {
                    glass.flat_interior_rect_with_edges(clips, edges)
                };
                flat_rect.map(|rect| {
                    let mut inner = DefaultHasher::new();
                    inner.write_u8(2);
                    glass.hash_flat_interior(drawn_made, &mut inner);
                    (rect, inner.finish(), from == 0 && glass.is_opaque_flat())
                })
            };
            drawn.push(DrawnEntry {
                bounds,
                fingerprint: fingerprint.finish(),
                tracked: false,
                remade: fresh && isolated_dirty.is_none(),
                interior,
                dim: None,
            });
            if let Some((_, dirty_box)) = isolated_dirty {
                drawn.push(DrawnEntry {
                    bounds: dirty_box,
                    fingerprint: serial,
                    tracked: false,
                    remade: true,
                    interior: None,
                    dim: None,
                });
            }
        }
        Ok(())
    }

    /// Destroys every GL object. Render-thread shutdown, context current.
    pub fn shutdown(&self, gl: &crate::GlApi, display: &crate::EGLDisplayHandle) {
        let mut state = lock(&self.state);
        state.staged = None;
        // Frames wait for their submissions as they drop.
        state.frames.clear();
        for (_, slice) in state.slices.drain() {
            destroy_gl(gl, display, &slice);
        }
        state.clients.clear();
        state.uploads.clear();
        state.frosts.clear();
        state.group_frosts.clear();
        state.shown.clear();
        state.targets.clear();
        state.overlays.clear();
        state.overlay_held.clear();
        drop(state);
        self.shutdown_conversions(gl, display);
    }
}

/// Storage for a slice extent the pool cannot serve: the next step of a
/// ladder of multiples of 64 about a fifth apart (…, 1408, 1728, 2112, 2560,
/// 3072, …), at most 16384.
fn slice_step(extent: u32) -> u32 {
    let mut step: u32 = 64;
    while step < extent {
        step = (step + step / 5).div_ceil(64) * 64;
    }
    step.min(16384)
}

fn destroy_gl(gl: &crate::GlApi, display: &crate::EGLDisplayHandle, slice: &Slice) {
    if slice.egl_image == 0 {
        return;
    }
    // SAFETY: the raster context is current; the engine no longer uses the
    // texture (drop_engine_ref) and GL keeps storage alive for its own queued
    // commands.
    unsafe {
        if slice.gl_texture != 0 {
            (gl.delete_textures)(1, &slice.gl_texture);
        }
        smithay::backend::egl::ffi::egl::DestroyImageKHR(
            display.handle,
            slice.egl_image as *const std::ffi::c_void,
        );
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

impl Client {
    /// One buffer sampled as it is: the engine's frame damage reports what
    /// a new buffer changed (anything it cannot tell changes whole).
    fn damage_tracked(&self) -> bool {
        matches!(self, Self::Image { .. })
    }

    /// What the client's image holds: equal values, equal pixels.
    fn content(&self) -> u64 {
        let mut content = DefaultHasher::new();
        match self {
            Self::Missing | Self::Omitted(_) => {}
            Self::Image { sampled, .. } | Self::Converted { sampled, .. } => {
                sampled.hash_content(&mut content);
            }
            Self::Merged { merged, .. } => {
                for layer in &merged.layers {
                    layer.sampled.hash_content(&mut content);
                    let values = layer.quad.iter().chain(layer.uv.iter().flatten());
                    for value in values.chain(&layer.limits).chain([&layer.opacity]) {
                        content.write_u32(value.to_bits());
                    }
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
    /// Its pixels hide what lies under them.
    opaque: bool,
    /// A native window drawn from its layers: their images and where each
    /// lies in the window, lowest first.
    layers: Option<(Vec<Arc<Image>>, Vec<record::Layer>)>,
}

impl ResolvedClient {
    /// Makes `draw`, which samples the client whole, sample a layered
    /// client's layers: stores the records of its further layers in `draws`
    /// and returns their images. None for a client that is one image.
    fn layer(&mut self, draw: &mut Draw, draws: &mut Vec<Draw>) -> Result<Option<Layers>, Decline> {
        let Some((images, layers)) = self.layers.take() else {
            return Ok(None);
        };
        let (further, kept) = record::layered(draw, self.size, &layers).ok_or("layered window")?;
        let mut kept = images
            .into_iter()
            .zip(kept)
            .filter_map(|(image, kept)| kept.then_some(image));
        // A window none of whose layers shows samples a stand-in, with no
        // opacity.
        if let Some(lowest) = kept.next() {
            self.image = lowest;
        }
        let stand_in = &self.image;
        let images: [Arc<Image>; device::LAYERS] =
            std::array::from_fn(|_| kept.next().unwrap_or_else(|| Arc::clone(stand_in)));
        draw.set_layers(draws.len() as u32);
        draws.extend(further);
        Ok(Some(Arc::new(images)))
    }
}

impl MergedClient {
    /// One draw can sample the layers themselves: they are few enough,
    /// each lies in the window as a rectangle of its buffer, and
    /// `placement` shows the window's image whole, as every window's does
    /// (a cursor's may crop it).
    fn layerable(&self, placement: &Placement) -> bool {
        let whole = [0.0, 0.0, self.size.0 as f32, self.size.1 as f32];
        placement.strip.is_none()
            && placement.source == whole
            && self.layers.len() <= record::DRAW_LAYERS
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
    /// `uploads` unless the image holds them already).
    ///
    /// A YCbCr buffer samples through its conversion only where `converts`:
    /// a draw of its own. Layered and merged draws share one layout for
    /// every layer, so there GLES copies it to RGB.
    fn client_image(
        &self,
        state: &mut State,
        uploads: &mut Vec<Upload>,
        sampled: &SampledClient,
        resolve: &mut dyn Resolve,
        converts: bool,
    ) -> Result<Resolved, Decline> {
        match self.client_image_any(state, uploads, sampled, resolve)? {
            Resolved::Read(image) if image.ycbcr.is_some() && !converts => {
                Self::copied(resolve, sampled)
            }
            resolved => Ok(resolved),
        }
    }

    fn client_image_any(
        &self,
        state: &mut State,
        uploads: &mut Vec<Upload>,
        sampled: &SampledClient,
        resolve: &mut dyn Resolve,
    ) -> Result<Resolved, Decline> {
        let dmabuf = match &sampled.source {
            crate::ExternalTextureSource::Dmabuf { dmabuf, .. } => dmabuf,
            crate::ExternalTextureSource::Shm(frame) => {
                return match self.shm_image(state, uploads, sampled.texture_id, frame) {
                    Ok(image) => Ok(Resolved::Read(image)),
                    Err(_) => Self::copied(resolve, sampled),
                };
            }
        };
        let weak = dmabuf.weak();
        if let Some(import) = state.clients.get(&weak) {
            return Ok(Resolved::Read(Arc::clone(&import.image)));
        }
        // A buffer keeps the matrix of its first import.
        let matrix = sampled.source.color().and_then(|color| color.ycbcr);
        let image = match self.gpu.import(dmabuf, Usage::Sampled, matrix) {
            Ok(image) => image,
            Err(error) => {
                tracing::debug!(%error, "client buffer copied by GLES for Stagecraft");
                return Self::copied(resolve, sampled);
            }
        };
        state.clients.insert(
            weak,
            ClientImport {
                image: Arc::clone(&image),
                last_serial: state.serial,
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
        state: &mut State,
        uploads: &mut Vec<Upload>,
        texture_id: i64,
        frame: &crate::ShmTextureFrame,
    ) -> Result<Arc<Image>, Decline> {
        let size = (frame.width(), frame.height());
        if state
            .uploads
            .get(&texture_id)
            .is_none_or(|import| import.image.size != size)
        {
            let image = self.gpu.upload_image(size).map_err(|error| {
                tracing::warn!(%error, "SHM client stays on GLES composition");
                "SHM image"
            })?;
            state.uploads.insert(
                texture_id,
                ShmImport {
                    image,
                    pixels: None,
                    last_serial: state.serial,
                },
            );
        }
        let import = &state.uploads[&texture_id];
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
        client: Client,
        resolve: &mut dyn Resolve,
    ) -> Result<Option<ResolvedClient>, Decline> {
        let declared_opaque = client.declared_opaque();
        let whole = |image: Arc<Image>, placement, look| {
            Some(ResolvedClient {
                size: image.size,
                opaque: image.opaque || declared_opaque,
                image,
                placement,
                look,
                layers: None,
            })
        };
        match client {
            Client::Missing => Ok(None),
            Client::Image {
                placement,
                sampled,
                look,
            } => {
                resolved_once(staged, &sampled)?;
                match self.client_image(state, &mut staged.uploads, &sampled, resolve, true)? {
                    Resolved::Read(image) => {
                        staged.clients.push(sampled);
                        Ok(whole(image, placement, look))
                    }
                    // GLES read it; the pool holds the buffer until a
                    // present follows that read.
                    Resolved::Copied(image) => {
                        staged.converted += 1;
                        staged.credits.push(sampled);
                        Ok(whole(image, placement, look))
                    }
                    Resolved::Unreadable => {
                        staged.omitted.push(sampled);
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
                Ok(whole(image, placement, None))
            }
            Client::Merged {
                placement,
                merged,
                look,
            } => {
                if self.gpu.layered() && merged.layerable(&placement) {
                    return self
                        .layered_client(state, staged, merged, placement, look, resolve)
                        .map(Some);
                }
                let image = self.merged_image(state, staged, merged, resolve)?;
                Ok(whole(image, placement, look))
            }
        }
    }

    /// A native window drawn from its layers: each layer's own image, which
    /// one draw samples where a merged image would hold it. Nothing is
    /// copied.
    fn layered_client(
        &self,
        state: &mut State,
        staged: &mut Staged,
        merged: MergedClient,
        placement: Placement,
        look: Option<Arc<Lut>>,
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
        let mut opaque = false;
        for layer in merged.layers {
            resolved_once(staged, &layer.sampled)?;
            let (image, copied) = match self.client_image(
                state,
                &mut staged.uploads,
                &layer.sampled,
                resolve,
                false,
            )? {
                Resolved::Read(image) => (image, false),
                Resolved::Copied(image) => (image, true),
                // As the merge: GLES cannot read it either and leaves
                // the window to its surfaces.
                Resolved::Unreadable => return Err("native window input GLES cannot read"),
            };
            let placed = record::Layer {
                quad: layer.quad,
                uv: layer.uv,
                limits: layer.limits,
                opacity: layer.opacity,
            };
            opaque |= (image.opaque || layer.sampled.source.opaque()) && placed.fills(merged.size);
            images.push(image);
            layers.push(placed);
            if copied {
                staged.converted += 1;
                staged.credits.push(layer.sampled);
            } else {
                staged.clients.push(layer.sampled);
            }
        }
        staged.credits.extend(merged.unseen);
        staged.layered += 1;
        Ok(ResolvedClient {
            // What its draw binds follows from the layers it keeps.
            image: Arc::clone(&self.placeholder),
            size: merged.size,
            placement,
            look,
            opaque,
            layers: Some((images, layers)),
        })
    }

    /// A native window's merged image: the one a submission drew when its
    /// layers are unchanged, else drawn again before this frame.
    fn merged_image(
        &self,
        state: &mut State,
        staged: &mut Staged,
        merged: MergedClient,
        resolve: &mut dyn Resolve,
    ) -> Result<Arc<Image>, Decline> {
        let keys: Vec<MergeKey> = merged.layers.iter().map(MergeKey::new).collect();
        // Shown twice in one frame: the first resolution stands.
        if let Some(window) = staged
            .merged_windows
            .iter()
            .find(|window| window.texture_id == merged.texture_id)
        {
            if window.keys != keys || window.image.size != merged.size {
                return Err("texture changed while staging");
            }
            return Ok(Arc::clone(&window.image));
        }
        let cached = state
            .merged
            .get(&merged.texture_id)
            .filter(|(image, _)| image.size == merged.size);
        if let Some((image, Some(held))) = cached
            && *held == keys
        {
            let image = Arc::clone(image);
            staged
                .credits
                .extend(merged.layers.into_iter().map(|layer| layer.sampled));
            staged.credits.extend(merged.unseen);
            staged.merges_reused += 1;
            staged.merged_windows.push(MergedWindow {
                texture_id: merged.texture_id,
                keys,
                image: Arc::clone(&image),
                drawn: false,
            });
            return Ok(image);
        }
        // What changed since the image was last drawn, when only its
        // layers' buffers did: the rest of the image stays.
        let area = match cached {
            Some((image, Some(held))) => changed_area(held, &keys, &merged.layers, image.size),
            _ => None,
        };
        if let Some(None) = area {
            // Nothing that shows changed.
            let image = Arc::clone(&cached.expect("changed from a drawn image").0);
            staged
                .credits
                .extend(merged.layers.into_iter().map(|layer| layer.sampled));
            staged.credits.extend(merged.unseen);
            staged.merges_reused += 1;
            staged.merged_windows.push(MergedWindow {
                texture_id: merged.texture_id,
                keys,
                image: Arc::clone(&image),
                drawn: true,
            });
            return Ok(image);
        }
        let area = area.flatten();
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
            resolved_once(staged, &layer.sampled)?;
            let (input, copied) = match self.client_image(
                state,
                &mut staged.uploads,
                &layer.sampled,
                resolve,
                false,
            )? {
                Resolved::Read(image) => (image, false),
                Resolved::Copied(image) => (image, true),
                // The GLES merge cannot read it either and leaves the
                // window to its surfaces.
                Resolved::Unreadable => return Err("native window input GLES cannot read"),
            };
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
            if copied {
                staged.converted += 1;
                staged.credits.push(layer.sampled);
            } else {
                staged.clients.push(layer.sampled);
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
            keys,
            image: Arc::clone(&image),
            drawn: true,
        });
        Ok(image)
    }

    /// The image for a client's look; the stand-in for none.
    fn look_image(
        &self,
        state: &mut State,
        look: Option<&Arc<Lut>>,
    ) -> Result<Arc<Image>, Decline> {
        let Some(look) = look else {
            return Ok(Arc::clone(&self.no_look));
        };
        if let Some((_, image)) = state
            .looks
            .iter()
            .find(|(held, _)| std::ptr::eq(held.as_ptr(), Arc::as_ptr(look)))
        {
            return Ok(Arc::clone(image));
        }
        let size = u32::try_from(look.size).map_err(|_| "app look size")?;
        let image = self.gpu.look_image(size, &look.texels).map_err(|error| {
            tracing::warn!(%error, "app look stays on GLES composition");
            "app look upload"
        })?;
        state.looks.push((Arc::downgrade(look), Arc::clone(&image)));
        Ok(image)
    }

    /// Copies the engine's scene and builds its draws. `resolve` gives each
    /// texture's image as the engine would paint it; `copyable` says whether
    /// materials can copy from the view's output buffers. On success the
    /// frame waits for its view's root present.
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
        let mut scene = std::mem::take(&mut state.scratch);
        // Looks that are gone; frames in flight keep their images.
        state.looks.retain(|(look, _)| look.strong_count() > 0);
        let result = (|| {
            if !source.copy_into(&mut scene) {
                return Err("scene Stagecraft cannot describe");
            }
            let ndc_from_target = record::ndc_from_target(width, height);
            let ndc_from_scene = ndc_from_target.then(&scene.output_from_scene);
            let scene_from_target = scene
                .output_from_scene
                .inverse()
                .ok_or("output transform")?;
            let mut staged = Staged {
                view_id: scene.view_id,
                output_from_scene: scene.output_from_scene,
                scene_revision: scene.revision,
                draws: Vec::with_capacity(scene.entries.len() + scene.blits.len()),
                glasses: Vec::new(),
                clips: Vec::new(),
                edges: scene.path_edges.clone(),
                shapes: Vec::new(),
                grad_stops: Vec::new(),
                tex_quads: Vec::new(),
                direct_ndc: [
                    [
                        ndc_from_scene.0[0],
                        ndc_from_scene.0[1],
                        ndc_from_scene.0[2],
                        0.0,
                    ],
                    [
                        ndc_from_scene.0[3],
                        ndc_from_scene.0[4],
                        ndc_from_scene.0[5],
                        0.0,
                    ],
                ],
                steps: Vec::new(),
                backdrop_tokens: Vec::new(),
                engine_tokens: Vec::new(),
                backdrop_groups: Vec::new(),
                below_snapshots: HashMap::new(),
                dim_scales: HashMap::new(),
                glass_hashes: HashMap::new(),
                flat_overlays: Vec::new(),
                outputs: Vec::new(),
                remade_why: [0; 6],
                frosts_allocated: 0,
                slices: Vec::new(),
                slices_rewritten: scene.rewritten.len() as u32,
                clients: Vec::new(),
                credits: Vec::new(),
                omitted: Vec::new(),
                uploads: Vec::new(),
                merges: Vec::new(),
                merged_windows: Vec::new(),
                merges_reused: 0,
                layered: 0,
                converted: 0,
                covers: Vec::new(),
                culled_draws: 0,
                culled_materials: 0,
                split_draws: 0,
                client_draws: Vec::new(),
                shown_textures: Vec::new(),
                hidden_textures: Vec::new(),
                full_cover: None,
                direct: None,
            };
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
            let screen = record::screen_in_scene(&scene.output_from_scene, (width, height));
            // A 64th of a pixel: far below what an edge's coverage shows.
            let slack = screen.map_or(0.0, |screen| {
                (screen[2] - screen[0]) / width.max(1) as f32 / 64.0
            });
            let mut reduced = Vec::new();
            let mut last_clips = ClipSpan::default();
            let mut reduce = |range: std::ops::Range<usize>, records: &mut Vec<ClipRecord>| {
                record::reduce_clips(&scene.clips[range], screen, slack, &mut reduced);
                last_clips = record::intern_clips(&reduced, last_clips, records);
                last_clips
            };
            // Open materials, innermost last: the clips and opacity of the
            // slices they contain. Cuts inside carry the material's mutators
            // in their own.
            let mut open: Vec<(ClipSpan, f32)> = Vec::new();
            for entry in &scene.entries {
                match entry {
                    SceneEntry::Slice {
                        key,
                        bottom_up,
                        storage_width,
                        storage_height,
                        linear,
                        opacity,
                        blits,
                    } => {
                        let slice = state.slices.get(&key.allocation).ok_or("unknown slice")?;
                        if slice.image.size != (*storage_width, *storage_height) {
                            return Err("slice storage size");
                        }
                        let image = Arc::clone(&slice.image);
                        let content = slice_content(key);
                        staged.slices.push(*key);
                        for blit in &scene.blits[blits.clone()] {
                            let mut draw =
                                record::slice_blit(blit, image.size, *bottom_up, &ndc_from_target);
                            record::fade(&mut draw, *opacity);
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
                                !*linear,
                            );
                        }
                    }
                    SceneEntry::Direct {
                        shapes: s_range,
                        grad_stops: g_range,
                        clips: c_range,
                        edges: e_range,
                        tex_quads: t_range,
                        images: i_range,
                        steps: st_range,
                    } => {
                        let mat_open = open.last().copied();
                        let mat_opacity = mat_open.map_or(1.0, |(_, op)| op);
                        let edge_base = staged.edges.len() as u32;
                        staged
                            .edges
                            .extend_from_slice(&scene.direct_edges[e_range.clone()]);

                        // Convert slice-local clips into ClipRecords; fold axis-aligned
                        // rect clips and interior rrect clips on the CPU so shapes and
                        // text quads inside drawers/shades/cards hit zero-SSBO fast
                        // paths and off-screen draws are culled immediately.
                        let local_clips: Vec<ClipRecord> = scene.direct_clips[c_range.clone()]
                            .iter()
                            .map(|c| match c.kind {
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
                            })
                            .collect();
                        let mut scratch_clips: Vec<ClipRecord> = Vec::new();
                        let mut last_kept_clips: Vec<ClipRecord> = Vec::new();
                        let mut last_kept_span = ClipSpan::default();
                        let mut fold_direct_clips =
                            |c_first: u32,
                             c_count: u32,
                             quad: &mut [f32; 4],
                             mut uv_rect: Option<&mut [f32; 4]>,
                             staged_clips: &mut Vec<ClipRecord>|
                             -> Option<ClipSpan> {
                                scratch_clips.clear();
                                if let Some((m_span, _)) = mat_open {
                                    let m0 = m_span.first as usize;
                                    let m1 = (m0 + m_span.count as usize).min(staged_clips.len());
                                    for i in m0..m1 {
                                        let cl = staged_clips[i];
                                        match cl.fold_quad_with_edges(
                                            quad,
                                            uv_rect.as_deref_mut(),
                                            &staged.edges,
                                        ) {
                                            record::ClipFold::Culled => return None,
                                            record::ClipFold::Drop => {}
                                            record::ClipFold::Keep => scratch_clips.push(cl),
                                        }
                                    }
                                }
                                let l0 = c_first as usize;
                                let l1 = (l0 + c_count as usize).min(local_clips.len());
                                for &cl in &local_clips[l0..l1] {
                                    match cl.fold_quad_with_edges(
                                        quad,
                                        uv_rect.as_deref_mut(),
                                        &staged.edges,
                                    ) {
                                        record::ClipFold::Culled => return None,
                                        record::ClipFold::Drop => {}
                                        record::ClipFold::Keep => scratch_clips.push(cl),
                                    }
                                }
                                if scratch_clips.is_empty() {
                                    return Some(ClipSpan::default());
                                }
                                if scratch_clips == last_kept_clips && !last_kept_span.is_empty() {
                                    return Some(last_kept_span);
                                }
                                let first = staged_clips.len() as u32;
                                staged_clips.extend_from_slice(&scratch_clips);
                                let span = ClipSpan {
                                    first,
                                    count: scratch_clips.len() as u32,
                                };
                                last_kept_clips.clear();
                                last_kept_clips.extend_from_slice(&scratch_clips);
                                last_kept_span = span;
                                Some(span)
                            };
                        // Wrap borrowed Impeller Vulkan images zero-copy.
                        let raw_imgs = &scene.direct_images[i_range.clone()];
                        let mut wrapped_imgs: Vec<(Arc<device::Image>, u64)> =
                            Vec::with_capacity(raw_imgs.len());
                        for di in raw_imgs {
                            let (Some(retain), Some(release)) = (di.retain, di.release) else {
                                return Err("direct image missing lifetime hooks");
                            };
                            if di.image == 0 || di.image_view == 0 || di.width == 0 || di.height == 0
                            {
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

                        // Build Shape records (splitting large hollow stroked borders into 4
                        // disjoint strip quads so the GPU skips their empty interior).
                        let raw_stops = &scene.direct_grad_stops[g_range.clone()];
                        let raw_shapes = &scene.direct_shapes[s_range.clone()];
                        let mut shape_runs: Vec<(u32, u32)> = Vec::with_capacity(raw_shapes.len());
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
                                1 => record::Shape::rrect(
                                    ds.rect,
                                    radii,
                                    ds.rgba,
                                    ds.stroke_width,
                                    aa,
                                ),
                                2 => {
                                    let cx = 0.5 * (ds.rect[0] + ds.rect[2]);
                                    let cy = 0.5 * (ds.rect[1] + ds.rect[3]);
                                    let rad = 0.5 * (ds.rect[2] - ds.rect[0]);
                                    record::Shape::circle(
                                        cx,
                                        cy,
                                        rad,
                                        ds.rgba,
                                        ds.stroke_width,
                                        aa,
                                    )
                                }
                                3 => record::Shape::oval(ds.rect, ds.rgba, ds.stroke_width, aa),
                                4 => record::Shape::rrect_blur(
                                    ds.rect,
                                    ds.radii[0],
                                    ds.blur_sigma,
                                    ds.rgba,
                                ),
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
                            let Some(cspan) = fold_direct_clips(
                                ds.clip_first,
                                ds.clip_count,
                                &mut sh.quad,
                                None,
                                &mut staged.clips,
                            ) else {
                                staged.culled_draws += 1;
                                shape_runs.push((run_start, run_start));
                                continue;
                            };
                            if ds.grad_count > 0 {
                                let g0 = ds.grad_first as usize;
                                let g1 = (g0 + ds.grad_count as usize).min(raw_stops.len());
                                let pairs: Vec<(f32, [f32; 4])> = raw_stops[g0..g1]
                                    .iter()
                                    .map(|s| (s.stop, s.rgba))
                                    .collect();
                                let (first, count) =
                                    record::push_grad_stops(&pairs, &mut staged.grad_stops);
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
                            let mut split_done = false;
                            if sh.flags[0] == record::SHAPE_KIND_RRECT && sh.params0[0] > 0.0 {
                                let pad = 0.5 * sh.params0[0] + 1.5;
                                let max_rx = sh.radii_top[0]
                                    .max(sh.radii_top[2])
                                    .max(sh.radii_bottom[0])
                                    .max(sh.radii_bottom[2]);
                                let max_ry = sh.radii_top[1]
                                    .max(sh.radii_top[3])
                                    .max(sh.radii_bottom[1])
                                    .max(sh.radii_bottom[3]);
                                let hl = sh.rect[0] + pad.max(max_rx);
                                let ht = sh.rect[1] + pad.max(max_ry);
                                let hr = sh.rect[2] - pad.max(max_rx);
                                let hb = sh.rect[3] - pad.max(max_ry);
                                if hr > hl && hb > ht && (hr - hl) * (hb - ht) >= 16384.0 {
                                    let [ql, qt, qr, qb] = sh.quad;
                                    let strips = [
                                        [ql, qt, qr, ht.min(qb)],
                                        [ql, hb.max(qt), qr, qb],
                                        [ql, ht.max(qt), hl.min(qr), hb.min(qb)],
                                        [hr.max(ql), ht.max(qt), qr, hb.min(qb)],
                                    ];
                                    for strip in strips {
                                        if strip[2] > strip[0] && strip[3] > strip[1] {
                                            let mut piece = sh;
                                            piece.quad = strip;
                                            staged.shapes.push(piece);
                                        }
                                    }
                                    split_done = true;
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
                                    && let Some(cl) = staged.clips.get(sh.aux[0] as usize).copied()
                                    && let Some((body, strips)) = cl.split_rect_rrect(sh.rect)
                                {
                                    let mut body_sh = sh;
                                    body_sh.rect = body;
                                    body_sh.quad = [
                                        body[0].max(sh.quad[0]),
                                        body[1].max(sh.quad[1]),
                                        body[2].min(sh.quad[2]),
                                        body[3].min(sh.quad[3]),
                                    ];
                                    body_sh.flags[1] = 0;
                                    body_sh.aux[0] = 0;
                                    if body_sh.quad[2] > body_sh.quad[0]
                                        && body_sh.quad[3] > body_sh.quad[1]
                                    {
                                        staged.shapes.push(body_sh);
                                    }
                                    for strip in strips {
                                        let mut strip_sh = sh;
                                        strip_sh.rect = strip;
                                        strip_sh.quad = [
                                            strip[0].max(sh.quad[0]),
                                            strip[1].max(sh.quad[1]),
                                            strip[2].min(sh.quad[2]),
                                            strip[3].min(sh.quad[3]),
                                        ];
                                        if strip_sh.quad[2] > strip_sh.quad[0]
                                            && strip_sh.quad[3] > strip_sh.quad[1]
                                        {
                                            staged.shapes.push(strip_sh);
                                        }
                                    }
                                    split_done = true;
                                }
                            } else if sh.flags[0] == record::SHAPE_KIND_PATH
                                && ds.grad_count == 0
                                && sh.flags[2] >= 5
                            {
                                let ef = sh.aux[1] as usize;
                                let ec = sh.flags[2] as usize;
                                if let Some(path_edges) = staged.edges.get(ef..ef.saturating_add(ec))
                                    && let Some(inner) = record::path_inscribed_interior(
                                        sh.rect,
                                        path_edges,
                                        sh.flags[3] != 0,
                                        1.5,
                                    )
                                {
                                    let [ql, qt, qr, qb] = sh.quad;
                                    // Snap the safe interior strictly inside the integer
                                    // pixel grid so the solid body and outer path strips
                                    // partition `sh.quad` with zero overlap.
                                    let bl = inner[0].max(ql).ceil();
                                    let bt = inner[1].max(qt).ceil();
                                    let br = inner[2].min(qr).floor();
                                    let bb = inner[3].min(qb).floor();
                                    if br > bl && bb > bt && (br - bl) * (bb - bt) >= 2048.0 {
                                        let body = [bl, bt, br, bb];
                                        let mut body_sh = record::Shape::rrect(
                                            body,
                                            [[0.0; 2]; 4],
                                            ds.rgba,
                                            0.0,
                                            false,
                                        );
                                        if (total_op - 1.0).abs() > 1e-6 {
                                            body_sh = body_sh.with_opacity(total_op);
                                        }
                                        // Re-fold clips against the smaller interior body so
                                        // enclosing ClipRRect / ClipPath can drop cleanly.
                                        if sh.flags[1] > 0 {
                                            let c0 = sh.aux[0] as usize;
                                            let c1 = (c0 + sh.flags[1] as usize)
                                                .min(staged.clips.len());
                                            let mut kept = Vec::new();
                                            let mut body_quad = body_sh.quad;
                                            let mut culled = false;
                                            for i in c0..c1 {
                                                let cl = staged.clips[i];
                                                match cl.fold_quad_with_edges(
                                                    &mut body_quad,
                                                    None,
                                                    &staged.edges,
                                                ) {
                                                    record::ClipFold::Culled => {
                                                        culled = true;
                                                        break;
                                                    }
                                                    record::ClipFold::Drop => {}
                                                    record::ClipFold::Keep => kept.push(cl),
                                                }
                                            }
                                            if !culled {
                                                body_sh.quad = body_quad;
                                                body_sh.rect = body_quad;
                                                if !kept.is_empty() {
                                                    let first = staged.clips.len() as u32;
                                                    let count = kept.len() as u32;
                                                    staged.clips.extend_from_slice(&kept);
                                                    body_sh = body_sh
                                                        .with_clips(ClipSpan { first, count });
                                                }
                                                staged.shapes.push(body_sh);
                                            }
                                        } else {
                                            staged.shapes.push(body_sh);
                                        }
                                        let strips = [
                                            [ql, qt, qr, bt.min(qb)],
                                            [ql, bb.max(qt), qr, qb],
                                            [ql, bt.max(qt), bl.min(qr), bb.min(qb)],
                                            [br.max(ql), bt.max(qt), qr, bb.min(qb)],
                                        ];
                                        for strip in strips {
                                            if strip[2] > strip[0] && strip[3] > strip[1] {
                                                let mut piece = sh;
                                                piece.quad = strip;
                                                staged.shapes.push(piece);
                                            }
                                        }
                                        split_done = true;
                                    }
                                }
                            }
                            if !split_done {
                                staged.shapes.push(sh);
                            }
                            shape_runs.push((run_start, staged.shapes.len() as u32));
                        }

                        // Build TexQuad records.
                        let raw_tex = &scene.direct_tex_quads[t_range.clone()];
                        let mut tex_runs: Vec<(u32, u32)> = Vec::with_capacity(raw_tex.len());
                        for dt in raw_tex {
                            let Some((img, _)) = wrapped_imgs.get(dt.image_idx as usize) else {
                                return Err("direct tex quad invalid image index");
                            };
                            let mut rgba = dt.rgba;
                            rgba[3] *= mat_opacity;
                            let mut tq = match dt.mode {
                                0 => record::TexQuad::image(
                                    dt.dst,
                                    dt.src,
                                    img.size,
                                    rgba[3],
                                    dt.strict != 0,
                                ),
                                1 => record::TexQuad::glyph(
                                    dt.dst,
                                    dt.src,
                                    img.size,
                                    rgba,
                                    false,
                                    dt.use_alpha_channel != 0,
                                    dt.gamma_correct != 0,
                                ),
                                2 => record::TexQuad::glyph(
                                    dt.dst,
                                    dt.src,
                                    img.size,
                                    rgba,
                                    true,
                                    dt.use_alpha_channel != 0,
                                    false,
                                ),
                                _ => record::TexQuad::glyph_blur(
                                    dt.dst,
                                    dt.src,
                                    img.size,
                                    rgba,
                                    dt.blur_sigma,
                                    dt.use_alpha_channel != 0,
                                ),
                            };
                            let run_start = staged.tex_quads.len() as u32;
                            let Some(cspan) = fold_direct_clips(
                                dt.clip_first,
                                dt.clip_count,
                                &mut tq.quad,
                                Some(&mut tq.uv_rect),
                                &mut staged.clips,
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
                        for st in &scene.direct_steps[st_range.clone()] {
                            if st.count == 0 {
                                continue;
                            }
                            if st.is_tex == 0 {
                                let i0 = st.first as usize;
                                let i1 = (i0 + st.count as usize).min(shape_runs.len());
                                if i0 >= i1 {
                                    continue;
                                }
                                let first = shape_runs[i0].0;
                                let count = shape_runs[i1 - 1].1 - first;
                                if count == 0 {
                                    continue;
                                }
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
                                let Some((img, content_id)) =
                                    wrapped_imgs.get(st.image_idx as usize)
                                else {
                                    return Err("direct step invalid image index");
                                };
                                let i0 = st.first as usize;
                                let i1 = (i0 + st.count as usize).min(tex_runs.len());
                                if i0 >= i1 {
                                    continue;
                                }
                                let first = tex_runs[i0].0;
                                let count = tex_runs[i1 - 1].1 - first;
                                if count == 0 {
                                    continue;
                                }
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
                    }
                    SceneEntry::Texture {
                        texture_id,
                        bounds,
                        local,
                    } => {
                        let clips = reduce(local.clips.clone(), &mut staged.clips);
                        let client = resolve.client(*texture_id, *bounds)?;
                        let content = client.content();
                        let tracked = client.damage_tracked();
                        let plane = observing
                            .then(|| plane_candidates::source(&client))
                            .flatten();
                        let Some(mut client) =
                            self.resolved_image(&mut state, &mut staged, client, resolve)?
                        else {
                            continue;
                        };
                        let opaque = client.opaque;
                        let look_image = self.look_image(&mut state, client.look.as_ref())?;
                        let mut draw = record::texture(
                            local,
                            clips,
                            &ndc_from_scene,
                            &client.placement,
                            client.size,
                        )
                        .ok_or("texture transform")?
                        .with_look(client.look.is_some());
                        let layers = client.layer(&mut draw, &mut staged.draws)?;
                        let image = client.image;
                        let cover = staged.note_cover(&draw, (width, height), || {
                            draw.why_no_cover(opaque, None, (width, height))
                        });
                        if let Some(plane) = plane {
                            let shown = &client.placement.destination;
                            observer.client(
                                plane,
                                &draw,
                                Some([shown.left, shown.top, shown.right, shown.bottom]),
                                true,
                                cover,
                                staged.draws.len() as u32,
                                staged.glasses.len() as u32,
                                (width, height),
                            );
                        }
                        // Diagnostic: the first few clips that keep a client over
                        // the whole output from covering it.
                        if staged.full_cover == Some(Some("clipped")) {
                            static SEEN: std::sync::atomic::AtomicU32 =
                                std::sync::atomic::AtomicU32::new(0);
                            if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                                info!(
                                    texture_id,
                                    clips = ?&scene.clips[local.clips.clone()],
                                    screen = ?record::screen_in_scene(&scene.output_from_scene, (width, height)),
                                    output_from_scene = ?scene.output_from_scene,
                                    scene_from_local = ?local.scene_from_local,
                                    bounds = ?bounds,
                                    placement = ?client.placement,
                                    "a clipped client over the whole output"
                                );
                            }
                        }
                        let index = staged.draws.len() as u32;
                        staged
                            .client_draws
                            .push((crate::native_window::surface_texture(*texture_id), index));
                        if opaque {
                            for cover in draw.opaque(None, (width, height)).into_iter().flatten() {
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
                            &image,
                            layers,
                            content,
                            tracked,
                            &look_image,
                            local.sampling == Sampling::Nearest,
                        );
                    }
                    SceneEntry::Window {
                        texture_id,
                        texture_bounds,
                        texture_transform,
                        surface_opacity,
                        style,
                        backdrop,
                        local,
                    } => {
                        let clips = reduce(local.clips.clone(), &mut staged.clips);
                        let client = resolve.client(*texture_id, *texture_bounds)?;
                        let content = client.content();
                        let tracked = client.damage_tracked();
                        let plane = observing
                            .then(|| plane_candidates::source(&client))
                            .flatten();
                        let mut client =
                            self.resolved_image(&mut state, &mut staged, client, resolve)?;
                        let look = client.as_mut().and_then(|client| client.look.take());
                        let look_image = self.look_image(&mut state, look.as_ref())?;
                        let mut draw = record::window(
                            local,
                            clips,
                            &ndc_from_scene,
                            style,
                            texture_transform,
                            *surface_opacity,
                            client
                                .as_ref()
                                .map(|client| (&client.placement, client.size)),
                        )
                        .ok_or("window transform")?
                        .with_look(look.is_some());
                        let layers = match &mut client {
                            Some(client) => client.layer(&mut draw, &mut staged.draws)?,
                            None => None,
                        };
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
                        let nearest = local.sampling == Sampling::Nearest;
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
                                    &scene.output_from_scene,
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
                        // An opaque client covering the whole window content at
                        // full surface_opacity never enters window_glass.frag's
                        // frost branch, so skip the material and its frost pass.
                        let behind = if layers.is_none()
                            && surface.is_some_and(|surf| draw.opaque_covers_window_content(surf))
                        {
                            None
                        } else {
                            behind
                        };
                        let cover =
                            staged.note_cover(&draw, (width, height), || match (&image, &behind) {
                                (None, _) => Some("window without a client image"),
                                (Some(_), Some(_)) => Some("window over a material"),
                                (Some(_), None) => {
                                    draw.why_no_cover(opaque, surface, (width, height))
                                }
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
                                upright,
                                cover,
                                staged.draws.len() as u32,
                                staged.glasses.len() as u32,
                                (width, height),
                            );
                        }
                        // Diagnostic, as for textures.
                        if staged.full_cover == Some(Some("clipped")) {
                            static SEEN: std::sync::atomic::AtomicU32 =
                                std::sync::atomic::AtomicU32::new(0);
                            if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                                info!(
                                    texture_id,
                                    clips = ?&scene.clips[local.clips.clone()],
                                    screen = ?record::screen_in_scene(&scene.output_from_scene, (width, height)),
                                    output_from_scene = ?scene.output_from_scene,
                                    scene_from_local = ?local.scene_from_local,
                                    bounds = ?style.bounds,
                                    content = ?style.content_bounds,
                                    "a clipped window over the whole output"
                                );
                            }
                        }
                        if image.is_some() {
                            staged.client_draws.push((
                                crate::native_window::surface_texture(*texture_id),
                                staged.draws.len() as u32,
                            ));
                        }
                        let Some((material, behind)) = behind else {
                            if surface.is_some() {
                                let index = staged.draws.len() as u32;
                                for cover in
                                    draw.opaque(surface, (width, height)).into_iter().flatten()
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
                        staged.glasses.push(behind.glass);
                        staged
                            .backdrop_tokens
                            .push(material.backdrop_token.filter(|_| behind.tracked));
                        staged.engine_tokens.push(material.backdrop_token);
                        staged.backdrop_groups.push(None);
                        staged.outputs.push(behind.output);
                        staged.steps.push(Step::Material(MaterialStep {
                            record,
                            plan: behind.plan,
                            frost: None,
                            fresh: false,
                            below: 0,
                            made: 0,
                            frozen: None,
                            shared_with_leader: None,
                            visible: Vec::new(),
                            window: Some(WindowDraw {
                                draw: index,
                                image: bound,
                                look: look_image,
                                nearest,
                                content,
                                layers,
                                opaque_surface: surface,
                            }),
                        }));
                    }
                    SceneEntry::MaterialBegin { material, local } => {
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
                        // Drop any containing axis-aligned clips for the material
                        // surface itself (e.g. PageView ClipRect around Quick
                        // Tiles strictly inside the viewport), keeping the full
                        // `clips` on `open` for child draws.
                        let material_clips = if !clips.is_empty() {
                            let m = local.scene_from_local.0;
                            if m[6] == 0.0 && m[7] == 0.0 && m[8] > 0.0 {
                                let inv_w = 1.0 / m[8];
                                let b = &material.bounds;
                                let corners = [
                                    (b.left, b.top),
                                    (b.right, b.top),
                                    (b.left, b.bottom),
                                    (b.right, b.bottom),
                                ];
                                let mut sl = f32::INFINITY;
                                let mut st = f32::INFINITY;
                                let mut sr = f32::NEG_INFINITY;
                                let mut sb = f32::NEG_INFINITY;
                                for (x, y) in corners {
                                    let sx = (m[0] * x + m[1] * y + m[2]) * inv_w;
                                    let sy = (m[3] * x + m[4] * y + m[5]) * inv_w;
                                    sl = sl.min(sx);
                                    st = st.min(sy);
                                    sr = sr.max(sx);
                                    sb = sb.max(sy);
                                }
                                let sbox = [sl, st, sr, sb];
                                let c0 = clips.first as usize;
                                let c1 = c0 + clips.count as usize;
                                let any_drop = staged.clips[c0..c1]
                                    .iter()
                                    .any(|cl| cl.contains_scene_quad(sbox));
                                if any_drop {
                                    let kept_clips: Vec<ClipRecord> = staged.clips[c0..c1]
                                        .iter()
                                        .copied()
                                        .filter(|cl| !cl.contains_scene_quad(sbox))
                                        .collect();
                                    if kept_clips.is_empty() {
                                        ClipSpan::default()
                                    } else {
                                        let first = staged.clips.len() as u32;
                                        let count = kept_clips.len() as u32;
                                        staged.clips.extend_from_slice(&kept_clips);
                                        ClipSpan { first, count }
                                    }
                                } else {
                                    clips
                                }
                            } else {
                                clips
                            }
                        } else {
                            clips
                        };
                        let Some(mut draw) = record::material(
                            material,
                            local,
                            material_clips,
                            &scene.output_from_scene,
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
                        let record = staged.glasses.len() as u32;
                        staged.glasses.push(draw.glass);
                        // An untracked frost is kept by the engine's damage.
                        staged
                            .backdrop_tokens
                            .push(material.backdrop_token.filter(|_| draw.tracked));
                        staged.engine_tokens.push(material.backdrop_token);
                        staged.backdrop_groups.push(material.backdrop_group);
                        staged.outputs.push(draw.output);
                        staged.steps.push(Step::Material(MaterialStep {
                            record,
                            plan: draw.plan,
                            frost: None,
                            fresh: false,
                            below: 0,
                            made: 0,
                            window: None,
                            frozen,
                            shared_with_leader: None,
                            visible: Vec::new(),
                        }));
                    }
                    SceneEntry::MaterialEnd => {
                        open.pop();
                    }
                }
            }
            cull(&mut staged, (width, height));
            if observing {
                staged.direct = observer.finish(&staged, (width, height));
            }
            if !self.gpu.records_fit(
                staged.draws.len(),
                staged.glasses.len(),
                staged.clips.len(),
                staged.edges.len(),
            ) {
                return Err("records exceed a storage buffer");
            }
            Ok(staged)
        })();
        match result {
            Ok(staged) => {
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
                let ticket = scene.ticket;
                state.scratch = scene;
                state.staged = Some((ticket, staged));
                Ok(())
            }
            Err(reason) => {
                state.scratch = scene;
                Err(reason)
            }
        }
    }
}

/// The parts of a target-pixel rectangle `rect` that covers above leave
/// visible, when they spare enough pixels to be worth more draws; None
/// otherwise. Pixels a frost above reads (`reads`) stay drawn, even under a
/// cover.
fn visible_rect_pieces(
    rect: [f32; 4],
    size: (u32, u32),
    above: &[[i32; 4]],
    reads: &[[i32; 4]],
) -> Option<Vec<[f32; 4]>> {
    /// Fewer spared pixels than this keep the draw whole.
    const MIN_SPARED: f32 = 16384.0;
    /// More pieces than this keep the draw whole.
    const MAX_PIECES: usize = 8;
    let target = [0.0, 0.0, size.0 as f32, size.1 as f32];
    let float = |r: [i32; 4]| r.map(|v| v as f32);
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
    let mut holes = Vec::new();
    for &cover in above {
        let mut parts = vec![float(cover)];
        for &read in reads {
            let mut next = Vec::new();
            for part in parts {
                record::rect_subtract(part, float(read), &mut next);
            }
            parts = next;
        }
        holes.extend(parts.into_iter().filter(|hole| {
            hole[0] < rect[2] && hole[2] > rect[0] && hole[1] < rect[3] && hole[3] > rect[1]
        }));
    }
    if holes.is_empty() {
        return None;
    }
    // Subtract largest covers first so a fullscreen sheet absorbs smaller
    // tiles before intermediate piece count can exceed `MAX_PIECES`.
    holes.sort_by(|a, b| {
        let aa = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
        let bb = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
        bb.total_cmp(&aa)
    });
    let mut pieces = vec![rect];
    for hole in holes {
        let mut next = Vec::new();
        for &piece in &pieces {
            record::rect_subtract(piece, hole, &mut next);
        }
        if next.len() > MAX_PIECES {
            // Skip this smaller hole rather than discarding large occluders
            // already subtracted.
            continue;
        }
        pieces = next;
    }
    pieces.retain(|&piece| area(piece) > 0.0);
    let spared = area(rect) - pieces.iter().map(|&piece| area(piece)).sum::<f32>();
    // Nothing left would mean a covered draw, which `hidden` leaves out.
    (spared >= MIN_SPARED && !pieces.is_empty()).then_some(pieces)
}

/// The parts of a flat draw that covers above leave visible, when they
/// spare enough pixels to be worth more draws; None otherwise. Pixels a
/// frost above reads (`reads`) stay drawn, even under a cover.
fn visible_pieces(
    draw: &record::Draw,
    size: (u32, u32),
    above: &[[i32; 4]],
    reads: &[[i32; 4]],
) -> Option<Vec<[f32; 4]>> {
    let rect = draw.flat_rect(size)?;
    visible_rect_pieces(rect, size, above, reads)
}

/// Converts a target-pixel rectangle piece back into scene coordinates
/// (clamped to `quad`) for an axis-aligned `output_from_scene` matrix.
fn target_piece_to_scene(m: [f32; 9], quad: [f32; 4], piece: [f32; 4]) -> Option<[f32; 4]> {
    let (sl, st, sr, sb) = if m[1] == 0.0 && m[3] == 0.0 && m[0] != 0.0 && m[4] != 0.0 {
        let x0 = (piece[0] - m[2]) / m[0];
        let x1 = (piece[2] - m[2]) / m[0];
        let y0 = (piece[1] - m[5]) / m[4];
        let y1 = (piece[3] - m[5]) / m[4];
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    } else if m[0] == 0.0 && m[4] == 0.0 && m[1] != 0.0 && m[3] != 0.0 {
        let y0 = (piece[0] - m[2]) / m[1];
        let y1 = (piece[2] - m[2]) / m[1];
        let x0 = (piece[1] - m[5]) / m[3];
        let x1 = (piece[3] - m[5]) / m[3];
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    } else {
        return None;
    };
    let nl = quad[0].max(sl);
    let nt = quad[1].max(st);
    let nr = quad[2].min(sr);
    let nb = quad[3].min(sb);
    (nl < nr && nt < nb).then_some([nl, nt, nr, nb])
}

/// Returns a copy of `tq` cropped to `sub_quad` with linearly remapped UV coordinates.
fn tex_quad_piece(tq: record::TexQuad, sub_quad: [f32; 4]) -> record::TexQuad {
    let mut out = tq;
    let [ql, qt, qr, qb] = tq.quad;
    let qw = qr - ql;
    let qh = qb - qt;
    if qw > 0.0 && qh > 0.0 {
        let du = (tq.uv_rect[2] - tq.uv_rect[0]) / qw;
        let dv = (tq.uv_rect[3] - tq.uv_rect[1]) / qh;
        out.uv_rect = [
            tq.uv_rect[0] + (sub_quad[0] - ql) * du,
            tq.uv_rect[1] + (sub_quad[1] - qt) * dv,
            tq.uv_rect[0] + (sub_quad[2] - ql) * du,
            tq.uv_rect[1] + (sub_quad[3] - qt) * dv,
        ];
    }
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

/// Leaves out what opaque draws above hide: a hidden draw gets a quad
/// without area, a hidden material (its frost, its glass and the window
/// over it) its step. Only one cover must hold a hidden draw whole; the
/// target keeps what is below a cover, so a culled draw changes no pixel.
///
/// A cached frost of a material left out keeps taking the engine's damage,
/// so it is made again when the material shows again.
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

fn cull(staged: &mut Staged, size: (u32, u32)) {
    let mut above: Vec<[i32; 4]> = Vec::new();
    // Covers strictly below every material popped so far in the top-to-bottom
    // scan: these overwrite the target before any frost above reads it, so they
    // safely cull hidden shapes/quads even inside `reads`.
    let mut above_below: Vec<[i32; 4]> = Vec::new();
    let mut covers = std::mem::take(&mut staged.covers);
    // Pixels past the target do not exist: only what a draw changes on it
    // must be covered, and a draw that changes nothing there is hidden.
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let hidden = |above: &[[i32; 4]], bounds: [i32; 4]| {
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
    };
    // Draws hidden under covers: their clients are hidden on this target.
    let mut covered = Vec::new();
    // What the frosts of materials above read from the target: a cover
    // above them hides nothing there from the draws below.
    let mut reads: Vec<[i32; 4]> = Vec::new();
    let mut steps = std::mem::take(&mut staged.steps);
    let mut kept = Vec::with_capacity(steps.len());
    while let Some(step) = steps.pop() {
        match step {
            Step::Draws(batch) => {
                let mut shown = 0;
                // The batch's runs of draws, topmost first: a draw split
                // into pieces is followed by its pieces, at the end of the
                // draw records.
                let mut runs: Vec<(u32, u32)> = Vec::new();
                let mut end = batch.first + batch.count;
                for index in (batch.first..batch.first + batch.count).rev() {
                    let draw = &mut staged.draws[index as usize];
                    if let Some(why) = hidden(&above, draw.bounds(size)) {
                        draw.hide();
                        staged.culled_draws += 1;
                        if why == Hidden::Covered {
                            covered.push(index);
                        }
                    } else {
                        shown += 1;
                        if let Some(pieces) = visible_pieces(draw, size, &above, &reads) {
                            let first = staged.draws.len() as u32;
                            let draw = staged.draws[index as usize];
                            staged.draws[index as usize] = draw.piece(pieces[0], size);
                            staged
                                .draws
                                .extend(pieces[1..].iter().map(|&piece| draw.piece(piece, size)));
                            staged.split_draws += 1;
                            runs.push((index + 1, end - index - 1));
                            runs.push((first, pieces.len() as u32 - 1));
                            end = index + 1;
                        }
                    }
                    while let Some(&(cover_index, cover)) = covers.last()
                        && cover_index >= index
                    {
                        covers.pop();
                        if cover_index == index {
                            push_cover(&mut above, cover);
                        }
                    }
                }
                runs.push((batch.first, end - batch.first));
                if shown > 0 {
                    for (first, count) in runs.into_iter().filter(|&(_, count)| count > 0) {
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
                let output = staged.outputs[material.record as usize];
                let bounds = match &material.window {
                    Some(window) => record::pixels_union(
                        output,
                        staged.draws[window.draw as usize].bounds(size),
                    ),
                    None => output,
                };
                if let Some(why) = hidden(&above, bounds) {
                    staged.culled_materials += 1;
                    if let Some(window) = &material.window {
                        staged.draws[window.draw as usize].hide();
                        if why == Hidden::Covered {
                            covered.push(window.draw);
                        }
                    }
                } else {
                    above_below.clear();
                    reads.push(material.plan.region);
                    kept.push(Step::Material(material));
                }
            }
            Step::Shapes { first, count } => {
                let m = staged.output_from_scene.0;
                let axis_aligned =
                    (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0);
                let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                let mut shown = 0u32;
                let mut runs: Vec<(u32, u32)> = Vec::new();
                let mut end = first + count;
                for index in (first..first + count).rev() {
                    let sh = staged.shapes[index as usize];
                    if sh.quad == [0.0; 4] {
                        continue;
                    }
                    let q = sh.quad;
                    let c0 = pt(q[0], q[1]);
                    let c1 = pt(q[2], q[1]);
                    let c2 = pt(q[0], q[3]);
                    let c3 = pt(q[2], q[3]);
                    let bf = [
                        c0.0.min(c1.0).min(c2.0).min(c3.0),
                        c0.1.min(c1.1).min(c2.1).min(c3.1),
                        c0.0.max(c1.0).max(c2.0).max(c3.0),
                        c0.1.max(c1.1).max(c2.1).max(c3.1),
                    ];
                    let b = [
                        bf[0].floor() as i32,
                        bf[1].floor() as i32,
                        bf[2].ceil() as i32,
                        bf[3].ceil() as i32,
                    ];
                    let needed_by_frost = reads.iter().any(|&r| record::pixels_overlap(r, b));
                    if hidden(&above_below, b).is_some()
                        || (!needed_by_frost && hidden(&above, b).is_some())
                    {
                        staged.shapes[index as usize].quad = [0.0; 4];
                        staged.culled_draws += 1;
                    } else {
                        shown += 1;
                        let is_flat_solid_rect = axis_aligned
                            && sh.flags[0] == record::SHAPE_KIND_RRECT
                            && sh.flags[1] == 0
                            && sh.flags[2] == 0
                            && sh.params0[0] <= 0.0
                            && sh.radii_top == [0.0; 4]
                            && sh.radii_bottom == [0.0; 4];
                        let split_pieces = if is_flat_solid_rect {
                            if !above.is_empty() && !needed_by_frost {
                                visible_rect_pieces(bf, size, &above, &reads)
                            } else if !above_below.is_empty() {
                                visible_rect_pieces(bf, size, &above_below, &[])
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(pieces) = split_pieces {
                            let scene_pieces: Vec<[f32; 4]> = pieces
                                .into_iter()
                                .filter_map(|p| target_piece_to_scene(m, sh.quad, p))
                                .collect();
                            if !scene_pieces.is_empty() {
                                let extra_first = staged.shapes.len() as u32;
                                staged.shapes[index as usize].quad = scene_pieces[0];
                                for &sp in &scene_pieces[1..] {
                                    let mut piece = sh;
                                    piece.quad = sp;
                                    staged.shapes.push(piece);
                                }
                                staged.split_draws += 1;
                                if scene_pieces.len() > 1 {
                                    runs.push((index + 1, end - index - 1));
                                    runs.push((extra_first, scene_pieces.len() as u32 - 1));
                                    end = index + 1;
                                }
                            }
                        }
                        // An unclipped opaque filled solid rectangle acts as an occluder
                        // for everything below it, including behind frosts above it.
                        // Rounded/clipped shapes wait until `cull_after_frosts()` so
                        // sliding tiles never mutate geometry before `resolve_frosts()`.
                        if is_flat_solid_rect && sh.color[3] * sh.params0[3] >= 1.0 - 1e-4 {
                            let r = sh.rect;
                            let r0 = pt(r[0], r[1]);
                            let r1 = pt(r[2], r[3]);
                            let inner = record::pixels_intersect(
                                [
                                    r0.0.min(r1.0).ceil() as i32,
                                    r0.1.min(r1.1).ceil() as i32,
                                    r0.0.max(r1.0).floor() as i32,
                                    r0.1.max(r1.1).floor() as i32,
                                ],
                                target,
                            );
                            if !record::pixels_empty(inner) {
                                push_cover(&mut above, inner);
                                push_cover(&mut above_below, inner);
                            }
                        }
                    }
                }
                runs.push((first, end - first));
                if shown > 0 {
                    for (r_first, r_count) in runs.into_iter().filter(|&(_, c)| c > 0) {
                        kept.push(Step::Shapes {
                            first: r_first,
                            count: r_count,
                        });
                    }
                }
            }
            Step::TexQuads {
                image,
                nearest,
                first,
                count,
                content,
            } => {
                let m = staged.output_from_scene.0;
                let axis_aligned =
                    (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0);
                let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                let mut shown = 0u32;
                let mut runs: Vec<(u32, u32)> = Vec::new();
                let mut end = first + count;
                for index in (first..first + count).rev() {
                    let tq = staged.tex_quads[index as usize];
                    if tq.quad == [0.0; 4] {
                        continue;
                    }
                    let q = tq.quad;
                    let c0 = pt(q[0], q[1]);
                    let c1 = pt(q[2], q[1]);
                    let c2 = pt(q[0], q[3]);
                    let c3 = pt(q[2], q[3]);
                    let bf = [
                        c0.0.min(c1.0).min(c2.0).min(c3.0),
                        c0.1.min(c1.1).min(c2.1).min(c3.1),
                        c0.0.max(c1.0).max(c2.0).max(c3.0),
                        c0.1.max(c1.1).max(c2.1).max(c3.1),
                    ];
                    let b = [
                        bf[0].floor() as i32,
                        bf[1].floor() as i32,
                        bf[2].ceil() as i32,
                        bf[3].ceil() as i32,
                    ];
                    let needed_by_frost = reads.iter().any(|&r| record::pixels_overlap(r, b));
                    if hidden(&above_below, b).is_some()
                        || (!needed_by_frost && hidden(&above, b).is_some())
                    {
                        staged.tex_quads[index as usize].quad = [0.0; 4];
                        staged.culled_draws += 1;
                    } else {
                        shown += 1;
                        let split_pieces = if axis_aligned
                            && tq.flags[0] == record::TEX_MODE_IMAGE
                            && tq.flags[1] == 0
                        {
                            if !above.is_empty() && !needed_by_frost {
                                visible_rect_pieces(bf, size, &above, &reads)
                            } else if !above_below.is_empty() {
                                visible_rect_pieces(bf, size, &above_below, &[])
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(pieces) = split_pieces {
                            let scene_pieces: Vec<[f32; 4]> = pieces
                                .into_iter()
                                .filter_map(|p| target_piece_to_scene(m, tq.quad, p))
                                .collect();
                            if !scene_pieces.is_empty() {
                                let extra_first = staged.tex_quads.len() as u32;
                                staged.tex_quads[index as usize] =
                                    tex_quad_piece(tq, scene_pieces[0]);
                                for &sp in &scene_pieces[1..] {
                                    staged.tex_quads.push(tex_quad_piece(tq, sp));
                                }
                                staged.split_draws += 1;
                                if scene_pieces.len() > 1 {
                                    runs.push((index + 1, end - index - 1));
                                    runs.push((extra_first, scene_pieces.len() as u32 - 1));
                                    end = index + 1;
                                }
                            }
                        }
                    }
                }
                runs.push((first, end - first));
                if shown > 0 {
                    for (r_first, r_count) in runs.into_iter().filter(|&(_, c)| c > 0) {
                        kept.push(Step::TexQuads {
                            image: Arc::clone(&image),
                            nearest,
                            first: r_first,
                            count: r_count,
                            content,
                        });
                    }
                }
            }
        }
    }
    kept.reverse();
    staged.steps = kept;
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

/// After `resolve_frosts`, leaves out or clips draws and cached materials
/// covered by cached-frost (or frozen) opaque glass / window-glass steps above
/// them on the main target.
///
/// Invariant during the top-to-bottom scan: every rectangle in `above` will be
/// completely overwritten by an opaque cached-frost material after the current
/// step in paint order and before any fresh frost above reads it.
fn cull_after_frosts(staged: &mut Staged, size: (u32, u32)) {
    const MIN_MATERIAL_SPARED: i64 = 16384;
    let target = [0, 0, size.0 as i32, size.1 as i32];
    let rect_area = |r: [i32; 4]| -> i64 {
        i64::from((r[2] - r[0]).max(0)) * i64::from((r[3] - r[1]).max(0))
    };
    let subtract_rect_i32 = |r: [i32; 4], hole: [i32; 4], out: &mut Vec<[i32; 4]>| {
        let mut pieces = Vec::new();
        record::rect_subtract(
            r.map(|v| v as f32),
            hole.map(|v| v as f32),
            &mut pieces,
        );
        for piece in pieces {
            let p = piece.map(|v| v as i32);
            if !record::pixels_empty(p) {
                out.push(p);
            }
        }
    };
    // Subtracts all covers in `above` from `bounds` (clamped to `target`).
    // Returns `Some(empty)` if fully covered, `Some(pieces)` (1..=6 rects) if
    // the exposed pieces save at least `MIN_MATERIAL_SPARED` pixels (for
    // example the 4 thin bevel border strips around a full-screen rounded glass
    // shade), or `None` if nothing meaningful can be clipped.
    let clip_against = |above: &[[i32; 4]], bounds: [i32; 4]| -> Option<Vec<[i32; 4]>> {
        let clamped = record::pixels_intersect(bounds, target);
        if record::pixels_empty(clamped) || above.is_empty() {
            return None;
        }
        if above
            .iter()
            .any(|&cover| record::pixels_contain(cover, clamped))
        {
            return Some(Vec::new());
        }
        let mut sorted: Vec<[i32; 4]> = above
            .iter()
            .copied()
            .filter(|&c| record::pixels_overlap(clamped, c))
            .collect();
        sorted.sort_by_key(|&c| std::cmp::Reverse(rect_area(c)));
        let mut pieces = vec![clamped];
        for cover in sorted {
            if !pieces.iter().any(|&p| record::pixels_overlap(p, cover)) {
                continue;
            }
            let mut next = Vec::with_capacity(pieces.len() + 4);
            for &piece in &pieces {
                subtract_rect_i32(piece, cover, &mut next);
            }
            if next.is_empty() {
                return Some(Vec::new());
            }
            if next.len() > 8 {
                continue;
            }
            pieces = next;
        }
        if pieces.len() <= 6 {
            let kept_area: i64 = pieces.iter().map(|&p| rect_area(p)).sum();
            if rect_area(clamped) - kept_area >= MIN_MATERIAL_SPARED {
                return Some(pieces);
            }
        }
        None
    };
    let is_covered = |above: &[[i32; 4]], bounds: [i32; 4]| {
        let bounds = record::pixels_intersect(bounds, target);
        !record::pixels_empty(bounds)
            && above
                .iter()
                .any(|&cover| record::pixels_contain(cover, bounds))
    };
    let mut above: Vec<[i32; 4]> = Vec::new();
    let mut steps = std::mem::take(&mut staged.steps);
    let mut kept = Vec::with_capacity(steps.len());
    while let Some(step) = steps.pop() {
        match step {
            Step::Draws(batch) => {
                if above.is_empty() {
                    kept.push(Step::Draws(batch));
                    continue;
                }
                let mut shown = 0u32;
                let mut runs: Vec<(u32, u32)> = Vec::new();
                let mut end = batch.first + batch.count;
                for index in (batch.first..batch.first + batch.count).rev() {
                    let draw = &mut staged.draws[index as usize];
                    if is_covered(&above, draw.bounds(size)) {
                        draw.hide();
                        staged.culled_draws += 1;
                    } else {
                        shown += 1;
                        // `above` already excludes every higher fresh frost's
                        // read region, so no `&reads` subtraction is needed.
                        if let Some(pieces) = visible_pieces(draw, size, &above, &[]) {
                            let first = staged.draws.len() as u32;
                            let draw = staged.draws[index as usize];
                            staged.draws[index as usize] = draw.piece(pieces[0], size);
                            staged
                                .draws
                                .extend(pieces[1..].iter().map(|&piece| draw.piece(piece, size)));
                            staged.split_draws += 1;
                            runs.push((index + 1, end - index - 1));
                            runs.push((first, pieces.len() as u32 - 1));
                            end = index + 1;
                        }
                    }
                }
                runs.push((batch.first, end - batch.first));
                if shown > 0 {
                    for (first, count) in runs.into_iter().filter(|&(_, count)| count > 0) {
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
            Step::Material(mut material) => {
                if staged.glasses[material.record as usize].is_anchor() {
                    if material.frost.is_some() && material.fresh && material.frozen.is_none() {
                        let region = material.plan.region;
                        let mut next = Vec::with_capacity(above.len());
                        for cover in above.drain(..) {
                            subtract_rect_i32(cover, region, &mut next);
                        }
                        above = next;
                        kept.push(Step::Material(material));
                    }
                    continue;
                }
                if material.fresh && material.frozen.is_none() {
                    // Covers collected so far sit above this fresh frost, so
                    // subtract its read region from them so everything below
                    // still renders what this frost reads.
                    let region = material.plan.region;
                    let mut next = Vec::with_capacity(above.len());
                    for cover in above.drain(..) {
                        subtract_rect_i32(cover, region, &mut next);
                    }
                    above = next;
                    kept.push(Step::Material(material));
                    continue;
                }
                let output = staged.outputs[material.record as usize];
                let bounds = match &material.window {
                    Some(window) => record::pixels_union(
                        output,
                        staged.draws[window.draw as usize].bounds(size),
                    ),
                    None => output,
                };
                match clip_against(&above, bounds) {
                    Some(pieces) if pieces.is_empty() => {
                        staged.culled_materials += 1;
                        if let Some(window) = &material.window {
                            staged.draws[window.draw as usize].hide();
                        }
                        continue;
                    }
                    Some(pieces) => {
                        material.visible = pieces;
                    }
                    None => {}
                }
                let glass = &staged.glasses[material.record as usize];
                if let Some(window) = &material.window {
                    if window.layers.is_none() && window.image.ycbcr.is_none() {
                        let covers = staged.draws[window.draw as usize]
                            .window_glass_opaque_covers(glass, window.opaque_surface, size);
                        for cover in covers.into_iter().flatten() {
                            push_cover(&mut above, cover);
                        }
                    }
                } else if glass.is_opaque_flat() {
                    let cover = if glass.is_plain_flat() {
                        glass.plain_flat_cover(size)
                    } else {
                        glass.flat_interior_rect_with_edges(&staged.clips, &staged.edges)
                    };
                    if let Some(cover) = cover {
                        push_cover(&mut above, cover);
                    }
                }
                kept.push(Step::Material(material));
            }
            Step::Shapes { first, count } => {
                let m = staged.output_from_scene.0;
                let axis_aligned =
                    (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0);
                let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                let mut shown = 0u32;
                let mut runs: Vec<(u32, u32)> = Vec::new();
                let mut end = first + count;
                for index in (first..first + count).rev() {
                    let sh = staged.shapes[index as usize];
                    if sh.quad == [0.0; 4] {
                        continue;
                    }
                    let q = sh.quad;
                    let c0 = pt(q[0], q[1]);
                    let c1 = pt(q[2], q[1]);
                    let c2 = pt(q[0], q[3]);
                    let c3 = pt(q[2], q[3]);
                    let bf = [
                        c0.0.min(c1.0).min(c2.0).min(c3.0),
                        c0.1.min(c1.1).min(c2.1).min(c3.1),
                        c0.0.max(c1.0).max(c2.0).max(c3.0),
                        c0.1.max(c1.1).max(c2.1).max(c3.1),
                    ];
                    let b = record::pixels_intersect(
                        [
                            bf[0].floor() as i32,
                            bf[1].floor() as i32,
                            bf[2].ceil() as i32,
                            bf[3].ceil() as i32,
                        ],
                        target,
                    );
                    if record::pixels_empty(b)
                        || above.iter().any(|&cover| record::pixels_contain(cover, b))
                    {
                        staged.shapes[index as usize].quad = [0.0; 4];
                        staged.culled_draws += 1;
                    } else {
                        shown += 1;
                        let is_flat_solid_rect = axis_aligned
                            && sh.flags[0] == record::SHAPE_KIND_RRECT
                            && sh.flags[1] == 0
                            && sh.flags[2] == 0
                            && sh.params0[0] <= 0.0
                            && sh.radii_top == [0.0; 4]
                            && sh.radii_bottom == [0.0; 4];
                        if is_flat_solid_rect
                            && !above.is_empty()
                            && let Some(pieces) = visible_rect_pieces(bf, size, &above, &[])
                        {
                            let scene_pieces: Vec<[f32; 4]> = pieces
                                .into_iter()
                                .filter_map(|p| target_piece_to_scene(m, sh.quad, p))
                                .collect();
                            if !scene_pieces.is_empty() {
                                let extra_first = staged.shapes.len() as u32;
                                staged.shapes[index as usize].quad = scene_pieces[0];
                                for &sp in &scene_pieces[1..] {
                                    let mut piece = sh;
                                    piece.quad = sp;
                                    staged.shapes.push(piece);
                                }
                                staged.split_draws += 1;
                                if scene_pieces.len() > 1 {
                                    runs.push((index + 1, end - index - 1));
                                    runs.push((extra_first, scene_pieces.len() as u32 - 1));
                                    end = index + 1;
                                }
                            }
                        }
                        if is_flat_solid_rect && sh.color[3] * sh.params0[3] >= 1.0 - 1e-4 {
                            let r = sh.rect;
                            let r0 = pt(r[0], r[1]);
                            let r1 = pt(r[2], r[3]);
                            let inner = record::pixels_intersect(
                                [
                                    r0.0.min(r1.0).ceil() as i32,
                                    r0.1.min(r1.1).ceil() as i32,
                                    r0.0.max(r1.0).floor() as i32,
                                    r0.1.max(r1.1).floor() as i32,
                                ],
                                target,
                            );
                            if !record::pixels_empty(inner) {
                                push_cover(&mut above, inner);
                            }
                        }
                    }
                }
                runs.push((first, end - first));
                if shown > 0 {
                    for (r_first, r_count) in runs.into_iter().filter(|&(_, c)| c > 0) {
                        kept.push(Step::Shapes {
                            first: r_first,
                            count: r_count,
                        });
                    }
                }
            }
            Step::TexQuads {
                image,
                nearest,
                first,
                count,
                content,
            } => {
                let m = staged.output_from_scene.0;
                let axis_aligned =
                    (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0);
                let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                let mut shown = 0u32;
                let mut runs: Vec<(u32, u32)> = Vec::new();
                let mut end = first + count;
                for index in (first..first + count).rev() {
                    let tq = staged.tex_quads[index as usize];
                    if tq.quad == [0.0; 4] {
                        continue;
                    }
                    let q = tq.quad;
                    let c0 = pt(q[0], q[1]);
                    let c1 = pt(q[2], q[1]);
                    let c2 = pt(q[0], q[3]);
                    let c3 = pt(q[2], q[3]);
                    let bf = [
                        c0.0.min(c1.0).min(c2.0).min(c3.0),
                        c0.1.min(c1.1).min(c2.1).min(c3.1),
                        c0.0.max(c1.0).max(c2.0).max(c3.0),
                        c0.1.max(c1.1).max(c2.1).max(c3.1),
                    ];
                    let b = record::pixels_intersect(
                        [
                            bf[0].floor() as i32,
                            bf[1].floor() as i32,
                            bf[2].ceil() as i32,
                            bf[3].ceil() as i32,
                        ],
                        target,
                    );
                    if record::pixels_empty(b)
                        || above.iter().any(|&cover| record::pixels_contain(cover, b))
                    {
                        staged.tex_quads[index as usize].quad = [0.0; 4];
                        staged.culled_draws += 1;
                    } else {
                        shown += 1;
                        if axis_aligned
                            && tq.flags[0] == record::TEX_MODE_IMAGE
                            && tq.flags[1] == 0
                            && !above.is_empty()
                            && let Some(pieces) = visible_rect_pieces(bf, size, &above, &[])
                        {
                            let scene_pieces: Vec<[f32; 4]> = pieces
                                .into_iter()
                                .filter_map(|p| target_piece_to_scene(m, tq.quad, p))
                                .collect();
                            if !scene_pieces.is_empty() {
                                let extra_first = staged.tex_quads.len() as u32;
                                staged.tex_quads[index as usize] =
                                    tex_quad_piece(tq, scene_pieces[0]);
                                for &sp in &scene_pieces[1..] {
                                    staged.tex_quads.push(tex_quad_piece(tq, sp));
                                }
                                staged.split_draws += 1;
                                if scene_pieces.len() > 1 {
                                    runs.push((index + 1, end - index - 1));
                                    runs.push((extra_first, scene_pieces.len() as u32 - 1));
                                    end = index + 1;
                                }
                            }
                        }
                    }
                }
                runs.push((first, end - first));
                if shown > 0 {
                    for (r_first, r_count) in runs.into_iter().filter(|&(_, c)| c > 0) {
                        kept.push(Step::TexQuads {
                            image: Arc::clone(&image),
                            nearest,
                            first: r_first,
                            count: r_count,
                            content,
                        });
                    }
                }
            }
        }
    }
    kept.reverse();
    staged.steps = kept;
}

/// Folds an immediately-following unclipped solid translucent rectangle (such
/// as a shade or drawer backing tint) into a standalone opaque glass's
/// `GlassFlatPass.overlay` inside its flat interior, subtracting the flat
/// interior from the rectangle so only the narrow bevel border strips draw.
fn fold_glass_flat_overlays(staged: &mut Staged, size: (u32, u32)) {
    let m = staged.output_from_scene.0;
    let axis_aligned = (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0);
    if !axis_aligned || staged.glasses.is_empty() {
        return;
    }
    let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
    let target = [0, 0, size.0 as i32, size.1 as i32];
    staged.flat_overlays.clear();
    staged.flat_overlays.resize(staged.glasses.len(), [0.0; 4]);

    let old_steps = std::mem::take(&mut staged.steps);
    let mut new_steps = Vec::with_capacity(old_steps.len() + 4);
    let mut iter = old_steps.into_iter().peekable();
    while let Some(step) = iter.next() {
        let mut flat_fold: Option<(u32, [i32; 4])> = None;
        if let Step::Material(mat) = &step
            && mat.window.is_none()
            && mat.frozen.is_none()
            && mat.visible.is_empty()
        {
            let g = &staged.glasses[mat.record as usize];
            if g.is_opaque_flat() && !g.has_overlay() {
                let flat_rect = if g.is_plain_flat() {
                    g.plain_flat_cover(size)
                } else {
                    g.flat_interior_rect_with_edges(&staged.clips, &staged.edges)
                };
                if let Some(fr) = flat_rect
                    && (i64::from(fr[2] - fr[0]) * i64::from(fr[3] - fr[1])) >= 64 * 64
                {
                    flat_fold = Some((mat.record, fr));
                }
            }
        }
        new_steps.push(step);
        let Some((record, flat_rect)) = flat_fold else {
            continue;
        };
        let Some(&Step::Shapes { first, count }) = iter.peek() else {
            continue;
        };
        let mut folded_at: Option<(u32, Vec<[f32; 4]>, [f32; 4])> = None;
        for si in first..first + count {
            let sh = staged.shapes[si as usize];
            if sh.quad == [0.0; 4] {
                continue;
            }
            let q = sh.quad;
            let c0 = pt(q[0], q[1]);
            let c1 = pt(q[2], q[1]);
            let c2 = pt(q[0], q[3]);
            let c3 = pt(q[2], q[3]);
            let bf = [
                c0.0.min(c1.0).min(c2.0).min(c3.0),
                c0.1.min(c1.1).min(c2.1).min(c3.1),
                c0.0.max(c1.0).max(c2.0).max(c3.0),
                c0.1.max(c1.1).max(c2.1).max(c3.1),
            ];
            let b = record::pixels_intersect(
                [
                    bf[0].floor() as i32,
                    bf[1].floor() as i32,
                    bf[2].ceil() as i32,
                    bf[3].ceil() as i32,
                ],
                target,
            );
            if !record::pixels_overlap(b, flat_rect) {
                continue;
            }
            // First shape in paint order overlapping `flat_rect`: fold it if it
            // is an unclipped solid translucent rectangle covering `flat_rect`.
            let is_flat_solid_rect = sh.flags[0] == record::SHAPE_KIND_RRECT
                && sh.flags[1] == 0
                && sh.flags[2] == 0
                && sh.params0[0] <= 0.0
                && sh.radii_top == [0.0; 4]
                && sh.radii_bottom == [0.0; 4];
            if is_flat_solid_rect {
                let op = sh.params0[3];
                let a = sh.color[3] * op;
                if a > 0.0 && a < 1.0 - 1e-4 {
                    let il = sh.rect[0].max(sh.quad[0]);
                    let it = sh.rect[1].max(sh.quad[1]);
                    let ir = sh.rect[2].min(sh.quad[2]);
                    let ib = sh.rect[3].min(sh.quad[3]);
                    if ir > il && ib > it {
                        let r0 = pt(il, it);
                        let r1 = pt(ir, ib);
                        let cover = record::pixels_intersect(
                            [
                                r0.0.min(r1.0).ceil() as i32,
                                r0.1.min(r1.1).ceil() as i32,
                                r0.0.max(r1.0).floor() as i32,
                                r0.1.max(r1.1).floor() as i32,
                            ],
                            target,
                        );
                        if record::pixels_contain(cover, flat_rect) {
                            let premul = [
                                sh.color[0] * op,
                                sh.color[1] * op,
                                sh.color[2] * op,
                                a,
                            ];
                            if record::pixels_contain(flat_rect, b) {
                                folded_at = Some((si, Vec::new(), premul));
                            } else if let Some(pieces) =
                                visible_rect_pieces(bf, size, &[flat_rect], &[])
                            {
                                let scene_pieces: Vec<[f32; 4]> = pieces
                                    .into_iter()
                                    .filter_map(|p| target_piece_to_scene(m, sh.quad, p))
                                    .collect();
                                if !scene_pieces.is_empty() {
                                    folded_at = Some((si, scene_pieces, premul));
                                }
                            }
                        }
                    }
                }
            }
            break;
        }
        if let Some((si, scene_pieces, premul)) = folded_at {
            let _ = iter.next();
            staged.flat_overlays[record as usize] = premul;
            if scene_pieces.is_empty() {
                staged.shapes[si as usize].quad = [0.0; 4];
                new_steps.push(Step::Shapes { first, count });
            } else if scene_pieces.len() == 1 {
                staged.shapes[si as usize].quad = scene_pieces[0];
                new_steps.push(Step::Shapes { first, count });
            } else {
                let sh = staged.shapes[si as usize];
                let extra_first = staged.shapes.len() as u32;
                staged.shapes[si as usize].quad = scene_pieces[0];
                for &sp in &scene_pieces[1..] {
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
                    count: scene_pieces.len() as u32 - 1,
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
    staged.steps = new_steps;
}

#[cfg(test)]
#[path = "gpu_test.rs"]
mod gpu_test;
