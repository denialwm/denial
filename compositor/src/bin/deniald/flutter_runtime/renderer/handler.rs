//! Flutter embedder callbacks and the renderer's runtime-facing handler.

use super::*;

#[path = "handler/gpu_deadline.rs"]
mod gpu_deadline;
#[path = "handler/native_client.rs"]
pub(super) mod native_client;
#[path = "handler/open_gl.rs"]
mod open_gl;
#[path = "handler/rotation.rs"]
mod rotation;
#[path = "handler/scene_composer.rs"]
mod scene_composer;
use denial_stagecraft as stagecraft;
use native_client::NativeClientState;
pub(crate) use stagecraft::client_formats;

/// Window grading on the render thread: one 3D texture per app look, and
/// the graded copy of each window texture that needs one.
/// What a present changed in the buffer KMS shows since that buffer was last
/// presented: pixel rectangles `[x, y, width, height]` counted in memory rows
/// from the buffer's start, or None for all of it.
pub(in crate::flutter_runtime) type ScanoutArea = Option<Vec<[i32; 4]>>;

#[derive(Default)]
struct WindowGrades {
    looks: Vec<(Arc<crate::output_color::Lut>, u32)>,
    graded: HashMap<i64, GradedTexture>,
}

pub(in crate::flutter_runtime) use denial_stagecraft::Grade;

/// The GLES copy pass for a window's grade.
trait GradeCopy {
    fn copy_color(&self, look: u32) -> CopyColor;
    fn conversion(&self) -> Option<Conversion>;
}

impl GradeCopy for Grade {
    /// The copy pass that grades with look texture `look` (0 for none).
    fn copy_color(&self, look: u32) -> CopyColor {
        CopyColor {
            look,
            alpha: self.alpha as i32 + 1,
            convert: self.conversion(),
            gamut: None,
            pq_white: 0.0,
        }
    }

    fn conversion(&self) -> Option<Conversion> {
        match self.transform {
            Some(transform) => Some(Conversion {
                decode: transform.decode,
                params: transform.params,
                matrix: transform.matrix,
                luma: transform.luma,
                tone: transform.tone,
            }),
            // Alpha premultiplied in light needs the decode even when the
            // pixels are the scene encoding.
            None if self.alpha == crate::color_space::AlphaMode::PremultipliedOptical => {
                Some(Conversion {
                    decode: 0,
                    params: [2.2, 0.0, 0.0, 0.0],
                    matrix: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    luma: [0.2126, 0.7152, 0.0722],
                    tone: [1.0, 1.0, 1.0, 0.0],
                })
            }
            None => None,
        }
    }
}

struct GradedTexture {
    /// The source texture name and generation this copy was graded from.
    source: (u32, u64),
    grade: Grade,
    size: (usize, usize),
    float: bool,
    binding: Arc<CachedTextureBinding>,
    /// Earlier copies of this size and format; one the engine has let go is
    /// regraded instead of allocating, since the engine holds the last image
    /// while the next buffer is graded.
    spares: Vec<Arc<CachedTextureBinding>>,
}

const MAX_GRADED_SPARES: usize = 2;

impl WindowGrades {
    fn look_texture(
        &mut self,
        gl: GlApi,
        look: &Arc<crate::output_color::Lut>,
    ) -> Result<u32, u32> {
        if let Some((_, texture)) = self.looks.iter().find(|(held, _)| Arc::ptr_eq(held, look)) {
            return Ok(*texture);
        }
        let texture = create_look_texture(gl, &look.texels, look.size)?;
        self.looks.push((Arc::clone(look), texture));
        Ok(texture)
    }

    /// Delete looks no app and no graded copy holds any more.
    fn prune_looks(&mut self, gl: GlApi) {
        self.looks.retain(|(look, texture)| {
            let held = Arc::strong_count(look) > 1;
            if !held {
                delete_look_texture(gl, *texture);
            }
            held
        });
    }

    fn clear(&mut self, gl: GlApi) {
        self.graded.clear();
        for (_, texture) in self.looks.drain(..) {
            delete_look_texture(gl, texture);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingOutputPresentation {
    view_id: i64,
    framebuffer: u32,
    presentation_time_nanos: u64,
}

/// Immutable per-target metadata queried on the raster hot path without
/// locking `targets`.
#[derive(Clone, Copy, Debug)]
pub(super) struct GlTargetInfo {
    pub(super) output_id: OutputId,
    pub(super) render_view_id: RenderViewId,
    pub(super) configuration_generation: u64,
    pub(super) size: PixelSize,
    pub(super) buffer_index: usize,
    pub(super) render_framebuffer: u32,
    pub(super) gl_format: u32,
    pub(super) needs_blit: bool,
    pub(super) has_transfer: bool,
}

pub(in crate::flutter_runtime) struct FlutterGlHandler {
    render_context: Mutex<ContextBinding>,
    resource_context: Mutex<ContextBinding>,
    display: Arc<EGLDisplayHandle>,
    gl: std::sync::OnceLock<GlApi>,
    target_info: Box<[GlTargetInfo]>,
    targets: Mutex<Vec<GlTarget>>,
    transfers: HashMap<u32, Arc<crate::gpu_transfer::TransferTarget>>,
    pub(in crate::flutter_runtime) completion_owner: Mutex<Weak<FlutterGlHandler>>,
    shader_blit: Mutex<Option<ShaderBlit>>,
    /// The copy for external textures, made the first time one is copied.
    external_shader_blit: Mutex<Option<ShaderBlit>>,
    /// Persistent scratch FBO reused by `draw_graded` instead of allocating
    /// and deleting one per conversion or graded window copy.
    convert_fbo: Mutex<u32>,
    /// App ids by external texture, for app looks.
    texture_apps: Mutex<HashMap<i64, Arc<str>>>,
    window_grades: Mutex<WindowGrades>,
    depth_stencils: Mutex<Vec<u32>>,
    broker: Mutex<OutputBufferBroker>,
    pending_output_presentation: Mutex<Option<PendingOutputPresentation>>,
    gpu_deadline_hints: gpu_deadline::GpuDeadlineHints,
    external_texture_sources: Mutex<HashMap<i64, ExternalTextureSlot>>,
    /// Textures whose `current` buffer was sampled while a queued successor
    /// waits to advance on the next output tick.
    sampled_queued_textures: Mutex<Vec<i64>>,
    has_sampled_queued_textures: AtomicBool,
    native_clients: Mutex<NativeClientState>,
    cursor_placed: AtomicBool,
    native_fallback_pending: AtomicBool,
    raster_sampled_buffers: Mutex<Vec<SampledBufferHold>>,
    raster_sampled_feedback: Mutex<Vec<crate::surface_feedback::SurfaceFeedback>>,
    sampled_buffer_release_fence: Mutex<Option<OwnedFd>>,
    sampled_buffer_batch_pool: Arc<SampledBufferBatchPool>,
    /// Keyed weakly: an entry whose buffer is gone can never be sampled
    /// again, and only pins the storage the client meant to free.
    dmabuf_texture_cache:
        Mutex<PartitionedRecencyCache<i64, WeakDmabuf, Arc<CachedTextureBinding>>>,
    shm_texture_cache: Mutex<RecencyCache<(i64, u64), Arc<CachedTextureBinding>>>,
    /// Textures whose last client-buffer import failed and was logged. A
    /// buffer that never imports is retried every frame; it is logged once.
    failed_import_textures: Mutex<HashSet<i64>>,
    retired_external_bindings: Arc<RetiredExternalBindingQueue>,
    retired_external_binding_scratch: Mutex<Vec<ExternalTextureBinding>>,
    external_texture_lease_pool: Arc<ExternalTextureLeasePool>,
    leased_buffers: Mutex<HashMap<i64, Vec<Weak<LeasedBuffer>>>>,
    prepared_external_texture: Mutex<Option<PreparedExternalTexture>>,
    external_texture_resource_budget: Arc<ExternalTextureResourceBudget>,
    pending_vsync_batons: Mutex<PendingVsyncBatons>,
    platform_task_budget: Arc<PlatformTaskBudget>,
    platform_tasks: CoalescedInbox<PendingPlatformTask>,
    ready_frames: Mutex<VecDeque<ReadyOutputFrame>>,
    /// Unchanged Stagecraft renders retired without a GPU submit or KMS flip.
    completed_noop_renders: Mutex<Vec<(OutputId, u64)>>,
    frame_ready_wakeup: CoalescedWakeup,
    queue_overflow_wakeup: CoalescedWakeup,
    pub(in crate::flutter_runtime) render_audit: Option<Mutex<RenderDamageAudit>>,
    gpu_timing: Option<Mutex<GpuTimingState>>,
    events: Sender<RuntimeEvent>,
    generation: u64,
    scan_vm_service_uri: bool,
    desktop_size: PixelSize,
    producer: ProducerArbiter,
    shutdown_started: AtomicBool,
    /// `None` where Vulkan cannot open the GPU: frames stay on GLES.
    scene_composer: Option<stagecraft::SceneComposer>,
    /// Whether Stagecraft's GPU supports multi-layer native window draws
    /// without merging into an intermediate image.
    composer_layered: bool,
    /// Precomputed `(size, copyable)` per render view for Stagecraft staging.
    composer_view_info: HashMap<i64, ((u32, u32), bool)>,
    /// Recycled per-frame slot lookup scratch for `StageResolver`.
    composer_stage_slots: Mutex<HashMap<i64, Option<scene_composer::SlotView>>>,
    /// Composer submissions the raster context has not waited for yet. With
    /// the Vulkan shell GLES draws nothing in most frames: the wait is
    /// queued before its next command (`gles_catch_up`), not per frame.
    gles_owed: Mutex<Vec<OwnedFd>>,
    /// Output views drawn by the rasterizer, whether the shell scene itself
    /// changed (not only client buffers), and when. The frame scheduler reads
    /// them to clock the shell from the outputs it moves on and retire hints
    /// or quiet outputs promptly.
    scene_changes: Mutex<Vec<(i64, bool, Instant)>>,
    /// Snapshot of global color-management state captured per render view when
    /// Stagecraft retained its last composed scene.
    retained_color_states: Mutex<HashMap<i64, scene_composer::RetainedColorState>>,
    /// Outputs that turn (rotation.rs).
    rotations: Mutex<rotation::Rotations>,
    /// Whether `rotations` holds anything: the raster thread's check per
    /// frame.
    rotating: AtomicBool,
}

impl FlutterGlHandler {
    pub(super) fn ensure_gl(&self) -> Result<GlApi, Box<dyn Error>> {
        if let Some(&gl) = self.gl.get() {
            return Ok(gl);
        }
        let gl = GlApi::load()?;
        let _ = self.gl.set(gl);
        Ok(gl)
    }

    pub(super) fn loaded_gl(&self) -> Option<GlApi> {
        self.gl.get().copied()
    }

    pub(in crate::flutter_runtime) fn assign_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    pub(in crate::flutter_runtime) fn assign_scan_vm_service_uri(&mut self, enabled: bool) {
        self.scan_vm_service_uri = enabled;
    }

    pub(in crate::flutter_runtime) fn new<'a>(
        mut render_context: egl_context::LazySharedEglContext,
        mut resource_context: egl_context::LazySharedEglContext,
        output_pools: impl IntoIterator<Item = OutputRenderTargetPool<'a>>,
        desktop_size: PixelSize,
        offscreen_blit: bool,
        events: Sender<RuntimeEvent>,
        generation: u64,
    ) -> Result<Arc<Self>, Box<dyn Error>> {
        let output_pools = output_pools.into_iter().collect::<Vec<_>>();
        let display = render_context.display().get_display_handle();
        let render_audit_active = render_audit_enabled();
        let scene_composer = scene_composer::create_scene_composer(render_context.display());
        let any_offscreen = offscreen_blit
            || output_pools
                .iter()
                .any(|pool| pool.dmabufs.iter().any(|(_, render)| render.is_some()));

        let mut depth_stencils = Vec::new();
        let mut targets = Vec::new();
        let mut broker_descriptors = Vec::new();
        let mut transfers = HashMap::default();
        let mut composer_view_info = HashMap::default();
        let mut shader_blit = None;
        let gl_slot = std::sync::OnceLock::new();
        let mut gpu_timing = None;
        let mut zero_egl_vulkan = false;

        // Pure-Vulkan startup fast path: when Stagecraft is active and no
        // output needs a GLES offscreen scanout copy, register every pool
        // directly with Vulkan using synthetic non-zero FBO IDs so neither
        // `render_context` nor `resource_context` calls `eglCreateContext`.
        if let Some(composer) = &scene_composer
            && !any_offscreen
        {
            let mut next_synthetic_fbo = 1u32;
            let mut all_imported = true;
            for pool in &output_pools {
                let target_start = targets.len();
                let mut transparent = true;
                for (buffer_index, (scanout_dmabuf, _)) in pool.dmabufs.iter().enumerate() {
                    let scanout_format = AllocatorBuffer::format(*scanout_dmabuf);
                    let fbo = next_synthetic_fbo;
                    next_synthetic_fbo = next_synthetic_fbo
                        .checked_add(1)
                        .ok_or("Flutter output target count exceeds u32")?;
                    let target = GlTarget {
                        output_id: pool.output_id,
                        render_view_id: pool.render_view_id,
                        configuration_generation: pool.configuration_generation,
                        size: pool.size,
                        buffer_index,
                        gl_backed: false,
                        scanout_image: 0,
                        render_image: 0,
                        scanout_texture: 0,
                        scanout_framebuffer: 0,
                        render_texture: 0,
                        render_framebuffer: fbo,
                        gl_format: if scanout_format.code == Fourcc::Xrgb2101010 {
                            gl::RGB10_A2
                        } else {
                            gl::RGBA8
                        },
                        gamut: pool.color.map(|color| color.matrix),
                        pq_white: pool.color.map_or(0.0, |color| color.pq_white),
                        copied: None,
                    };
                    if let Some(Some(transfer)) = pool.transfers.get(buffer_index) {
                        transfers.insert(fbo, Arc::clone(transfer));
                    }
                    composer.add_target(fbo, scanout_dmabuf);
                    transparent &= pool
                        .overlays
                        .get(buffer_index)
                        .copied()
                        .flatten()
                        .is_some_and(|overlay| composer.add_overlay(fbo, overlay));
                    targets.push(target);
                }
                denial_stagecraft::plane_candidates::transparent(
                    pool.render_view_id.get(),
                    transparent,
                );
                denial_stagecraft::plane_candidates::clear_underlay(pool.render_view_id.get());
                composer.clear_underlay(pool.render_view_id.get());
                let framebuffers = targets[target_start..]
                    .iter()
                    .map(|target| target.render_framebuffer)
                    .collect::<Vec<_>>();
                if let Some(copyable) = composer.targets_copyable(framebuffers.iter().copied()) {
                    composer_view_info.insert(
                        pool.render_view_id.get(),
                        ((pool.size.width, pool.size.height), copyable),
                    );
                } else {
                    all_imported = false;
                    break;
                }
                broker_descriptors.push((
                    pool.output_id,
                    pool.render_view_id,
                    pool.configuration_generation,
                    pool.size,
                    pool.initial_scanout,
                    framebuffers,
                ));
            }
            if all_imported && targets.len() >= 3 {
                zero_egl_vulkan = true;
            } else {
                targets.clear();
                transfers.clear();
                composer_view_info.clear();
                broker_descriptors.clear();
                composer.shutdown_vulkan();
            }
        }

        if !zero_egl_vulkan {
            if scene_composer.is_none() {
                // Pure-GLES sessions still realize both shared contexts eagerly
                // at startup so context-creation errors surface immediately.
                resource_context.get_or_create()?;
            }
            let raw_render = render_context.get_or_create()?;
            // SAFETY: this context was just created and has never been current on
            // another thread. It is unbound before ownership reaches Flutter.
            unsafe { raw_render.make_current()? };
            let gl = GlApi::load()?;
            let _ = gl_slot.set(gl);
            gpu_timing = render_audit_active.then(GpuTimingState::load).flatten();
            info!(
                offscreen_blit,
                "creating Flutter physical-output texture targets"
            );
            let needs_gles_stencil = scene_composer.is_none();

            for pool in &output_pools {
                let width = i32::try_from(pool.size.width)
                    .map_err(|_| "Flutter output width exceeds GLES")?;
                let height = i32::try_from(pool.size.height)
                    .map_err(|_| "Flutter output height exceeds GLES")?;
                let mut depth_stencil = 0;
                // Impeller GLES wraps Denial's supplied FBO. One packed attachment
                // can be shared by one output's rotating FBOs because the raster
                // runner is serial and clears it for each render pass. With the
                // composer the engine renders with Vulkan and never draws into
                // these FBOs: they get none.
                let allocation_error = if !needs_gles_stencil {
                    gl::NO_ERROR
                } else {
                    // SAFETY: this new GLES context is current and the arguments
                    // and output pointer are valid.
                    unsafe {
                        let _ = (gl.get_error)();
                        (gl.gen_renderbuffers)(1, &mut depth_stencil);
                        (gl.bind_renderbuffer)(gl::RENDERBUFFER, depth_stencil);
                        (gl.renderbuffer_storage)(
                            gl::RENDERBUFFER,
                            gl::DEPTH24_STENCIL8,
                            width,
                            height,
                        );
                    }
                    depth_stencils.push(depth_stencil);
                    // SAFETY: the same GLES context remains current.
                    unsafe { (gl.get_error)() }
                };
                if needs_gles_stencil && (depth_stencil == 0 || allocation_error != gl::NO_ERROR) {
                    warn!(
                        renderbuffer = depth_stencil,
                        error = format_args!("{allocation_error:#x}"),
                        "Impeller GLES depth/stencil allocation failed"
                    );
                    destroy_depth_stencils(gl, &mut depth_stencils);
                    destroy_targets(gl, &display, &mut targets);
                    raw_render.unbind()?;
                    return Err("could not allocate Impeller GLES depth/stencil storage".into());
                }

                let target_start = targets.len();
                let mut transparent = true;
                for (buffer_index, (scanout_dmabuf, render_dmabuf)) in
                    pool.dmabufs.iter().enumerate()
                {
                    let scanout_format = AllocatorBuffer::format(*scanout_dmabuf);
                    // Gamut-corrected outputs render off-screen even when the
                    // rest of the session renders straight into scanout.
                    let offscreen = offscreen_blit || render_dmabuf.is_some();
                    let image = match render_view(scanout_dmabuf).and_then(|view| {
                        Ok(raw_render.display().create_image_from_dmabuf(&view)?)
                    }) {
                        Ok(image) => image,
                        Err(error) => {
                            destroy_targets(gl, &display, &mut targets);
                            destroy_depth_stencils(gl, &mut depth_stencils);
                            raw_render.unbind()?;
                            return Err(error);
                        }
                    };
                    let mut target = GlTarget {
                        output_id: pool.output_id,
                        render_view_id: pool.render_view_id,
                        configuration_generation: pool.configuration_generation,
                        size: pool.size,
                        buffer_index,
                        gl_backed: true,
                        scanout_image: image as usize,
                        render_image: 0,
                        scanout_texture: 0,
                        scanout_framebuffer: 0,
                        render_texture: 0,
                        render_framebuffer: 0,
                        gl_format: match render_dmabuf
                            .map(|dmabuf| AllocatorBuffer::format(dmabuf).code)
                        {
                            Some(Fourcc::Abgr16161616f) => gl::RGBA16F,
                            _ if scanout_format.code == Fourcc::Xrgb2101010 => gl::RGB10_A2,
                            _ => gl::RGBA8,
                        },
                        gamut: pool.color.map(|color| color.matrix),
                        pq_white: pool.color.map_or(0.0, |color| color.pq_white),
                        copied: None,
                    };
                    let import_error;
                    // SAFETY: a compatible GLES context is current and all output
                    // pointers reference live local integers.
                    unsafe {
                        // Attribute a driver error to this import, not to a prior
                        // output or depth/stencil allocation.
                        let _ = (gl.get_error)();
                        (gl.gen_textures)(1, &mut target.scanout_texture);
                        (gl.bind_texture)(gl::TEXTURE_2D, target.scanout_texture);
                        (gl.tex_parameter_i)(
                            gl::TEXTURE_2D,
                            gl::TEXTURE_MIN_FILTER,
                            gl::NEAREST as i32,
                        );
                        (gl.tex_parameter_i)(
                            gl::TEXTURE_2D,
                            gl::TEXTURE_MAG_FILTER,
                            gl::NEAREST as i32,
                        );
                        (gl.tex_parameter_i)(
                            gl::TEXTURE_2D,
                            gl::TEXTURE_WRAP_S,
                            gl::CLAMP_TO_EDGE as i32,
                        );
                        (gl.tex_parameter_i)(
                            gl::TEXTURE_2D,
                            gl::TEXTURE_WRAP_T,
                            gl::CLAMP_TO_EDGE as i32,
                        );
                        (gl.image_target_texture)(gl::TEXTURE_2D, image.cast());
                        import_error = (gl.get_error)();
                        (gl.gen_framebuffers)(1, &mut target.scanout_framebuffer);
                        (gl.bind_framebuffer)(gl::FRAMEBUFFER, target.scanout_framebuffer);
                        (gl.framebuffer_texture_2d)(
                            gl::FRAMEBUFFER,
                            gl::COLOR_ATTACHMENT0,
                            gl::TEXTURE_2D,
                            target.scanout_texture,
                            0,
                        );
                        if !offscreen && depth_stencil != 0 {
                            (gl.framebuffer_renderbuffer)(
                                gl::FRAMEBUFFER,
                                gl::DEPTH_STENCIL_ATTACHMENT,
                                gl::RENDERBUFFER,
                                depth_stencil,
                            );
                        }
                    }
                    // Direct mode exposes this imported texture to Flutter. Offscreen
                    // mode keeps it only as the destination of the final native-size
                    // copy, so effects and partial repaint never need to read it.
                    let mut actual_samples = 0;
                    let mut actual_stencil_bits = 0;
                    // SAFETY: the same compatible GLES context remains current, the
                    // newly created framebuffer is still bound, and the output
                    // pointer references a live local integer.
                    let (framebuffer_status, attachment_error) = unsafe {
                        let attachment_error = (gl.get_error)();
                        let status = (gl.check_framebuffer_status)(gl::FRAMEBUFFER);
                        (gl.get_integer_v)(gl::SAMPLES, &mut actual_samples);
                        (gl.get_integer_v)(gl::STENCIL_BITS, &mut actual_stencil_bits);
                        (status, attachment_error)
                    };
                    if target.scanout_texture == 0
                        || target.scanout_framebuffer == 0
                        || import_error != gl::NO_ERROR
                        || attachment_error != gl::NO_ERROR
                        || framebuffer_status != gl::FRAMEBUFFER_COMPLETE
                        || (!offscreen && actual_samples > 1)
                        || (needs_gles_stencil && !offscreen && actual_stencil_bits < 8)
                    {
                        warn!(
                            output = ?pool.output_id,
                            buffer_index,
                            width,
                            height,
                            format = ?scanout_dmabuf.format(),
                            import_error = format_args!("{import_error:#x}"),
                            attachment_error = format_args!("{attachment_error:#x}"),
                            texture = target.scanout_texture,
                            framebuffer = target.scanout_framebuffer,
                            status = framebuffer_status,
                            actual_samples,
                            actual_stencil_bits,
                            "Flutter output scanout FBO creation failed"
                        );
                        let mut failed = vec![target];
                        destroy_targets(gl, &display, &mut failed);
                        destroy_targets(gl, &display, &mut targets);
                        destroy_depth_stencils(gl, &mut depth_stencils);
                        raw_render.unbind()?;
                        return Err(format!(
                            "Flutter output {:?} buffer {buffer_index} ({width}x{height}, {:?}) scanout framebuffer failed: status={framebuffer_status:#x}, import_error={import_error:#x}, attachment_error={attachment_error:#x}",
                            pool.output_id, scanout_dmabuf.format(),
                        ).into());
                    }

                    if offscreen {
                        let Some(render_dmabuf) = render_dmabuf else {
                            let mut failed = vec![target];
                            destroy_targets(gl, &display, &mut failed);
                            destroy_targets(gl, &display, &mut targets);
                            destroy_depth_stencils(gl, &mut depth_stencils);
                            raw_render.unbind()?;
                            return Err(
                                "offscreen blit target is missing its render DMA-BUF".into()
                            );
                        };
                        // The scene matches scanout, or is half float for an HDR
                        // output whose copy encodes PQ. The allocator chose and
                        // checked its layout.
                        let render_format = AllocatorBuffer::format(*render_dmabuf);
                        if render_format.code != scanout_format.code
                            && render_format.code != Fourcc::Abgr16161616f
                        {
                            let mut failed = vec![target];
                            destroy_targets(gl, &display, &mut failed);
                            destroy_targets(gl, &display, &mut targets);
                            destroy_depth_stencils(gl, &mut depth_stencils);
                            raw_render.unbind()?;
                            return Err(format!(
                                "offscreen Flutter render target {render_format:?} does not match {:?} scanout",
                                scanout_format.code
                            )
                            .into());
                        }
                        let render_image = match render_view(render_dmabuf).and_then(|view| {
                            Ok(raw_render.display().create_image_from_dmabuf(&view)?)
                        }) {
                            Ok(image) => image,
                            Err(error) => {
                                let mut failed = vec![target];
                                destroy_targets(gl, &display, &mut failed);
                                destroy_targets(gl, &display, &mut targets);
                                destroy_depth_stencils(gl, &mut depth_stencils);
                                raw_render.unbind()?;
                                return Err(error);
                            }
                        };
                        target.render_image = render_image as usize;
                        // Flutter's root target is the scene GBM DMA-BUF: LINEAR
                        // under `--flutter-offscreen-blit`, so backdrop reads cannot
                        // inherit UBWC compression, else the scanout's layout.
                        // SAFETY: the compatible GLES context remains current and all
                        // names and attachment dimensions belong to this handler.
                        unsafe {
                            let _ = (gl.get_error)();
                            (gl.gen_textures)(1, &mut target.render_texture);
                            (gl.bind_texture)(gl::TEXTURE_2D, target.render_texture);
                            (gl.tex_parameter_i)(
                                gl::TEXTURE_2D,
                                gl::TEXTURE_MIN_FILTER,
                                gl::NEAREST as i32,
                            );
                            (gl.tex_parameter_i)(
                                gl::TEXTURE_2D,
                                gl::TEXTURE_MAG_FILTER,
                                gl::NEAREST as i32,
                            );
                            (gl.tex_parameter_i)(
                                gl::TEXTURE_2D,
                                gl::TEXTURE_WRAP_S,
                                gl::CLAMP_TO_EDGE as i32,
                            );
                            (gl.tex_parameter_i)(
                                gl::TEXTURE_2D,
                                gl::TEXTURE_WRAP_T,
                                gl::CLAMP_TO_EDGE as i32,
                            );
                            (gl.image_target_texture)(gl::TEXTURE_2D, render_image.cast());
                            (gl.gen_framebuffers)(1, &mut target.render_framebuffer);
                            (gl.bind_framebuffer)(gl::FRAMEBUFFER, target.render_framebuffer);
                            (gl.framebuffer_texture_2d)(
                                gl::FRAMEBUFFER,
                                gl::COLOR_ATTACHMENT0,
                                gl::TEXTURE_2D,
                                target.render_texture,
                                0,
                            );
                            if depth_stencil != 0 {
                                (gl.framebuffer_renderbuffer)(
                                    gl::FRAMEBUFFER,
                                    gl::DEPTH_STENCIL_ATTACHMENT,
                                    gl::RENDERBUFFER,
                                    depth_stencil,
                                );
                            }
                        }
                        actual_samples = 0;
                        actual_stencil_bits = 0;
                        // SAFETY: the newly created render framebuffer is still bound
                        // in the current compatible GLES context.
                        let render_status = unsafe {
                            let status = (gl.check_framebuffer_status)(gl::FRAMEBUFFER);
                            (gl.get_integer_v)(gl::SAMPLES, &mut actual_samples);
                            (gl.get_integer_v)(gl::STENCIL_BITS, &mut actual_stencil_bits);
                            status
                        };
                        // SAFETY: querying the current context's error queue has no
                        // additional pointer or object-lifetime requirements.
                        let render_error = unsafe { (gl.get_error)() };
                        if target.render_texture == 0
                            || target.render_framebuffer == 0
                            || render_status != gl::FRAMEBUFFER_COMPLETE
                            || render_error != gl::NO_ERROR
                            || actual_samples > 1
                            || (needs_gles_stencil && actual_stencil_bits < 8)
                        {
                            warn!(
                                texture = target.render_texture,
                                framebuffer = target.render_framebuffer,
                                status = render_status,
                                error = format_args!("{render_error:#x}"),
                                actual_samples,
                                actual_stencil_bits,
                                "Flutter offscreen output FBO creation failed"
                            );
                            let mut failed = vec![target];
                            destroy_targets(gl, &display, &mut failed);
                            destroy_targets(gl, &display, &mut targets);
                            destroy_depth_stencils(gl, &mut depth_stencils);
                            raw_render.unbind()?;
                            return Err(
                                "a Flutter offscreen output framebuffer is incomplete".into()
                            );
                        }
                    } else {
                        target.render_framebuffer = target.scanout_framebuffer;
                    }
                    if let Some(Some(transfer)) = pool.transfers.get(buffer_index) {
                        transfers.insert(target.render_framebuffer, Arc::clone(transfer));
                    }
                    if let Some(composer) = &scene_composer {
                        composer.add_target(
                            target.render_framebuffer,
                            render_dmabuf.unwrap_or(scanout_dmabuf),
                        );
                        // Direct frames draw into the transparent buffer beside
                        // it; the view has them when every buffer has one.
                        transparent &= pool
                            .overlays
                            .get(buffer_index)
                            .copied()
                            .flatten()
                            .is_some_and(|overlay| {
                                composer.add_overlay(target.render_framebuffer, overlay)
                            });
                    }
                    targets.push(target);
                }
                if let Some(composer) = &scene_composer {
                    denial_stagecraft::plane_candidates::transparent(
                        pool.render_view_id.get(),
                        transparent,
                    );
                    denial_stagecraft::plane_candidates::clear_underlay(pool.render_view_id.get());
                    composer.clear_underlay(pool.render_view_id.get());
                }
                let framebuffers = targets[target_start..]
                    .iter()
                    .map(|target| target.render_framebuffer)
                    .collect::<Vec<_>>();
                if let Some(composer) = &scene_composer
                    && let Some(copyable) = composer.targets_copyable(framebuffers.iter().copied())
                {
                    composer_view_info.insert(
                        pool.render_view_id.get(),
                        ((pool.size.width, pool.size.height), copyable),
                    );
                }
                broker_descriptors.push((
                    pool.output_id,
                    pool.render_view_id,
                    pool.configuration_generation,
                    pool.size,
                    pool.initial_scanout,
                    framebuffers,
                ));
            }
            let eager_shader_blit =
                scene_composer.is_none() || targets.iter().any(|target| target.needs_blit());
            shader_blit = if eager_shader_blit {
                match create_shader_blit(gl) {
                    Ok(pipeline) => Some(pipeline),
                    Err(error) => {
                        destroy_targets(gl, &display, &mut targets);
                        destroy_depth_stencils(gl, &mut depth_stencils);
                        raw_render.unbind()?;
                        return Err(error);
                    }
                }
            } else {
                None
            };
            // SAFETY: zero is the default GLES object and the context is current.
            unsafe {
                (gl.use_program)(0);
                (gl.bind_framebuffer)(gl::FRAMEBUFFER, 0);
                (gl.bind_texture)(gl::TEXTURE_2D, 0);
                (gl.bind_renderbuffer)(gl::RENDERBUFFER, 0);
            }
            raw_render.unbind()?;

            if targets.len() < 3 {
                // SAFETY: Flutter does not own this context yet.
                unsafe { raw_render.make_current()? };
                destroy_shader_blit(gl, &mut shader_blit);
                destroy_targets(gl, &display, &mut targets);
                destroy_depth_stencils(gl, &mut depth_stencils);
                raw_render.unbind()?;
                return Err("Flutter presentation needs physical output buffer pools".into());
            }
        }
        let broker = match OutputBufferBroker::new(broker_descriptors.iter().map(
            |(output_id, render_view_id, configuration_generation, size, initial, framebuffers)| {
                OutputPoolDescriptor {
                    output_id: *output_id,
                    render_view_id: *render_view_id,
                    configuration_generation: *configuration_generation,
                    size: *size,
                    initial_scanout: *initial,
                    framebuffers,
                }
            },
        )) {
            Ok(broker) => broker,
            Err(error) => {
                if let Some(gl) = gl_slot.get().copied()
                    && let Some(raw_render) = render_context.get()
                {
                    // Keep the constructor's new validation path leak-free: GL
                    // targets do not own automatic destructors.
                    // SAFETY: target construction has finished, the render
                    // context is unbound, and Flutter does not own it yet.
                    unsafe { raw_render.make_current()? };
                    destroy_shader_blit(gl, &mut shader_blit);
                    destroy_targets(gl, &display, &mut targets);
                    destroy_depth_stencils(gl, &mut depth_stencils);
                    raw_render.unbind()?;
                } else if let Some(composer) = &scene_composer {
                    composer.shutdown_vulkan();
                }
                return Err(error.into());
            }
        };
        if zero_egl_vulkan {
            info!(
                outputs = broker.pools.len(),
                buffers = targets.len(),
                "registered native output pools with Stagecraft Vulkan (zero EGL contexts created)"
            );
        } else {
            info!(
                outputs = broker.pools.len(),
                buffers = targets.len(),
                offscreen_blit,
                render_modifier = ?offscreen_blit.then_some(Modifier::Linear),
                "imported native output pools into Flutter EGL context"
            );
        }
        let render_audit = render_audit_active.then(|| {
            info!(
                target: "deniald::render_audit",
                width = desktop_size.width,
                height = desktop_size.height,
                gpu_timestamps = gpu_timing.is_some(),
                "Flutter physical-output render audit enabled"
            );
            Mutex::new(RenderDamageAudit::new())
        });

        // Capability probing happens before Flutter owns this context in pure
        // GLES mode. Under Stagecraft Vulkan, NativeWindowGl and its render-node
        // pool initialize lazily only if a GLES fallback merge is requested.
        let native_clients = if scene_composer.is_some() {
            NativeClientState::deferred()
        } else {
            let gl = *gl_slot.get().expect("pure GLES loaded GlApi");
            let raw_render = render_context
                .get()
                .expect("pure GLES created render_context");
            // SAFETY: Flutter does not own this context yet.
            unsafe { raw_render.make_current()? };
            let mut native_clients = NativeClientState::new(raw_render, gl, &display);
            if let Err(error) = raw_render.unbind() {
                native_clients.destroy();
                return Err(error.into());
            }
            native_clients
        };
        let target_info = targets
            .iter()
            .map(|target| GlTargetInfo {
                output_id: target.output_id,
                render_view_id: target.render_view_id,
                configuration_generation: target.configuration_generation,
                size: target.size,
                buffer_index: target.buffer_index,
                render_framebuffer: target.render_framebuffer,
                gl_format: target.gl_format,
                needs_blit: target.needs_blit(),
                has_transfer: transfers.contains_key(&target.render_framebuffer),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let composer_layered = scene_composer
            .as_ref()
            .is_some_and(composer_supports_layered);
        Ok(Arc::new(Self {
            render_context: Mutex::new(ContextBinding::new(render_context)),
            resource_context: Mutex::new(ContextBinding::new(resource_context)),
            display,
            gl: gl_slot,
            target_info,
            targets: Mutex::new(targets),
            transfers,
            completion_owner: Mutex::new(Weak::new()),
            shader_blit: Mutex::new(shader_blit),
            external_shader_blit: Mutex::new(None),
            convert_fbo: Mutex::new(0),
            texture_apps: Mutex::new(HashMap::default()),
            window_grades: Mutex::new(WindowGrades::default()),
            depth_stencils: Mutex::new(depth_stencils),
            broker: Mutex::new(broker),
            pending_output_presentation: Mutex::new(None),
            gpu_deadline_hints: gpu_deadline::GpuDeadlineHints::default(),
            external_texture_sources: Mutex::new(HashMap::default()),
            sampled_queued_textures: Mutex::new(Vec::new()),
            has_sampled_queued_textures: AtomicBool::new(false),
            native_clients: Mutex::new(native_clients),
            cursor_placed: AtomicBool::new(false),
            native_fallback_pending: AtomicBool::new(false),
            raster_sampled_buffers: Mutex::new(Vec::new()),
            raster_sampled_feedback: Mutex::new(Vec::new()),
            sampled_buffer_release_fence: Mutex::new(None),
            gles_owed: Mutex::new(Vec::new()),
            sampled_buffer_batch_pool: Arc::new(Mutex::new(Vec::with_capacity(
                MAX_RECYCLED_SAMPLED_BUFFER_BATCHES,
            ))),
            dmabuf_texture_cache: Mutex::new(PartitionedRecencyCache::new(
                MAX_CACHED_DMABUF_BINDINGS_PER_TEXTURE,
            )),
            shm_texture_cache: Mutex::new(RecencyCache::new(MAX_CACHED_SHM_BINDINGS)),
            failed_import_textures: Mutex::new(HashSet::default()),
            retired_external_bindings: Arc::new(RetiredExternalBindingQueue::new()),
            retired_external_binding_scratch: Mutex::new(Vec::new()),
            external_texture_lease_pool: Arc::new(Mutex::new(Vec::with_capacity(
                MAX_CACHED_EXTERNAL_TEXTURE_LEASES,
            ))),
            leased_buffers: Mutex::new(HashMap::default()),
            prepared_external_texture: Mutex::new(None),
            external_texture_resource_budget: Arc::new(ExternalTextureResourceBudget::default()),
            pending_vsync_batons: Mutex::new(PendingVsyncBatons::default()),
            platform_task_budget: Arc::new(PlatformTaskBudget::default()),
            platform_tasks: CoalescedInbox::with_capacity(INITIAL_PLATFORM_TASK_BATCH_CAPACITY),
            ready_frames: Mutex::new(VecDeque::with_capacity(8)),
            completed_noop_renders: Mutex::new(Vec::new()),
            frame_ready_wakeup: CoalescedWakeup::default(),
            queue_overflow_wakeup: CoalescedWakeup::default(),
            render_audit,
            gpu_timing: gpu_timing.map(Mutex::new),
            events,
            generation,
            scan_vm_service_uri: false,
            desktop_size,
            producer: ProducerArbiter::new(),
            shutdown_started: AtomicBool::new(false),
            scene_composer,
            composer_layered,
            composer_view_info,
            composer_stage_slots: Mutex::new(HashMap::default()),
            scene_changes: Mutex::new(Vec::new()),
            retained_color_states: Mutex::new(HashMap::default()),
            rotations: Mutex::default(),
            rotating: AtomicBool::new(false),
        }))
    }

    pub(super) fn target_info(&self, render_framebuffer: u32) -> Option<&GlTargetInfo> {
        self.target_info
            .iter()
            .find(|target| target.render_framebuffer == render_framebuffer)
    }

    /// Imports lazily allocated transparent overlay buffers for one output
    /// into Stagecraft's `SceneComposer` and publishes transparency readiness.
    pub(in crate::flutter_runtime) fn register_output_overlays(
        &self,
        output_id: OutputId,
        render_view_id: RenderViewId,
        overlays: &[&Dmabuf],
    ) -> bool {
        let Some(composer) = &self.scene_composer else {
            return false;
        };
        let mut matched = 0usize;
        let mut all_ok = true;
        for target in self.target_info.iter().filter(|target| {
            target.output_id == output_id && target.render_view_id == render_view_id
        }) {
            matched += 1;
            all_ok &= overlays
                .get(target.buffer_index)
                .is_some_and(|dmabuf| composer.add_overlay(target.render_framebuffer, dmabuf));
        }
        let transparent = matched > 0 && all_ok;
        denial_stagecraft::plane_candidates::transparent(render_view_id.get(), transparent);
        transparent
    }

    /// Imports a lazily allocated primary-plane underlay buffer into
    /// Stagecraft and publishes it to `plane_candidates`.
    pub(in crate::flutter_runtime) fn register_output_underlay(
        &self,
        render_view_id: RenderViewId,
        underlay: &Dmabuf,
    ) -> bool {
        let Some(composer) = &self.scene_composer else {
            return false;
        };
        if !composer.add_underlay(render_view_id.get(), underlay) {
            return false;
        }
        denial_stagecraft::plane_candidates::set_underlay(
            render_view_id.get(),
            Some(underlay.clone()),
        );
        true
    }

    /// Raster thread, after an output view's draw.
    pub(in crate::flutter_runtime) fn record_scene_change(&self, view_id: i64, changed: bool) {
        lock(&self.scene_changes).push((view_id, changed, Instant::now()));
    }

    pub(in crate::flutter_runtime) fn take_scene_changes(
        &self,
        into: &mut Vec<(i64, bool, Instant)>,
    ) {
        into.append(&mut lock(&self.scene_changes));
    }

    pub(in crate::flutter_runtime) fn take_ready_frame(
        &self,
        mut output_available: impl FnMut(OutputId) -> bool,
    ) -> Option<ReadyOutputFrame> {
        let mut frames = lock(&self.ready_frames);
        let index = frames
            .iter()
            .position(|frame| output_available(frame.output_id))?;
        frames.remove(index)
    }

    pub(in crate::flutter_runtime) fn take_noop_renders(
        &self,
        mut complete: impl FnMut(OutputId, u64),
    ) {
        let completed = {
            let mut queue = lock(&self.completed_noop_renders);
            if queue.is_empty() {
                return;
            }
            std::mem::take(&mut *queue)
        };
        for (output, dirty_serial) in completed {
            complete(output, dirty_serial);
        }
    }

    pub(in crate::flutter_runtime) fn has_ready_frames(&self) -> bool {
        !lock(&self.ready_frames).is_empty() || !lock(&self.completed_noop_renders).is_empty()
    }

    pub(in crate::flutter_runtime) fn has_ready_frame_for(&self, output: OutputId) -> bool {
        lock(&self.ready_frames)
            .iter()
            .any(|frame| frame.output_id == output)
            || lock(&self.completed_noop_renders)
                .iter()
                .any(|(candidate, _)| *candidate == output)
    }

    pub(in crate::flutter_runtime) fn publish_output(
        &self,
        output: &ReadyOutputFrame,
    ) -> Result<(), &'static str> {
        lock(&self.broker).publish(output)
    }

    pub(in crate::flutter_runtime) fn authorize_outputs(
        &self,
        requests: &[OutputFrameRequest],
        views: &mut Vec<i64>,
        lock_frame_token: u64,
        completion_id: Option<u64>,
    ) {
        views.clear();
        let mut broker = lock(&self.broker);
        let now = Instant::now();
        for request in requests {
            let mut request = *request;
            request.lock_frame_token = lock_frame_token;
            if let Some(view) = broker.authorize(request, now, completion_id) {
                views.push(view);
            }
        }
    }

    pub(in crate::flutter_runtime) fn output_target_available(&self, output: OutputId) -> bool {
        lock(&self.broker).target_available(output)
    }

    pub(in crate::flutter_runtime) fn with_output_target_availability<T>(
        &self,
        now: Instant,
        action: impl FnOnce(&mut dyn FnMut(OutputId) -> bool) -> T,
    ) -> (T, usize) {
        let mut broker = lock(&self.broker);
        let expired = broker.expire_authorizations(now);
        let mut target_available = |output| broker.target_available(output);
        (action(&mut target_available), expired)
    }

    pub(in crate::flutter_runtime) fn cancel_output_authorizations(&self, render_view_ids: &[i64]) {
        lock(&self.broker).cancel_authorizations(render_view_ids);
    }

    pub(in crate::flutter_runtime) fn begin_output_authorization(&self, completion_id: u64) {
        lock(&self.broker).begin_authorization(completion_id);
    }

    pub(in crate::flutter_runtime) fn complete_output_authorization(&self, completion_id: u64) {
        if lock(&self.broker).complete_authorization(completion_id) > 0 {
            // A no-scene or skipped request has no present callback to wake the
            // event loop. Keep its dirty work pending for the next output tick.
            self.notify_frame_ready();
        }
    }

    pub(in crate::flutter_runtime) fn release_output(
        &self,
        output: OutputId,
        index: usize,
    ) -> Result<(), &'static str> {
        lock(&self.broker).release_output(output, index)
    }

    pub(in crate::flutter_runtime) fn retain_output(
        &self,
        output: OutputId,
        index: usize,
    ) -> Result<(), &'static str> {
        lock(&self.broker).retain_output(output, index)
    }

    pub(in crate::flutter_runtime) fn set_external_texture_sources(
        &self,
        frames: impl IntoIterator<Item = ExternalTextureFrame>,
        changed: &mut Vec<i64>,
    ) {
        self.stage_texture_sources(frames, changed, false);
    }

    pub(in crate::flutter_runtime) fn stage_texture_sources(
        &self,
        frames: impl IntoIterator<Item = ExternalTextureFrame>,
        changed: &mut Vec<i64>,
        cursor_on_plane: bool,
    ) {
        let now = Instant::now();
        let mut sources = lock(&self.external_texture_sources);
        for ExternalTextureFrame {
            texture_id,
            source,
            expects_sample,
            hidden,
            presentation,
            damage,
            layer,
        } in frames
        {
            let slot = sources.entry(texture_id).or_default();
            if cursor_on_plane {
                // The cursor plane consumes this stream independently. Stagecraft
                // must see the latest image immediately on the handoff frame,
                // even when its previous image was never sampled by a shader.
                slot.reset_cursor_queue();
            }
            let latest_only = slot.latest_only;
            let queued = slot.queue(
                source,
                expects_sample,
                presentation,
                layer,
                damage.as_ref(),
                now,
            );
            if queued | (hidden && slot.keep_newest()) {
                changed.push(texture_id);
            }
            if slot.latest_only != latest_only {
                debug!(
                    texture_id,
                    latest_only = slot.latest_only,
                    "external texture client pace changed"
                );
            }
        }
    }

    pub(in crate::flutter_runtime) fn advance_external_texture_sources(
        &self,
        texture_ids: &[i64],
        output_interval: Duration,
        deferred: &mut Vec<i64>,
    ) {
        let mut sources = lock(&self.external_texture_sources);
        for texture_id in texture_ids {
            if let Some(slot) = sources.get_mut(texture_id) {
                slot.advance(output_interval);
                // Sample-gated slots are staged when the raster thread actually
                // samples `current`, preventing hidden textures from re-dirtying
                // outputs on every tick.
                if slot.has_queued() && !slot.waiting_for_sample() {
                    deferred.push(*texture_id);
                }
            }
        }
    }

    /// What changed in each of `texture_ids` since its damage was last
    /// taken, as unit rects of the rect the engine paints it into. Textures
    /// that changed whole, or are not known, are left out: the engine
    /// damages them whole. A native window texture changed where its layers
    /// did.
    pub(in crate::flutter_runtime) fn take_external_texture_damage(
        &self,
        texture_ids: &[i64],
    ) -> Vec<(i64, Vec<[f64; 4]>)> {
        self.external_texture_damage(texture_ids, true)
    }

    /// Side-effect-free variant of `take_external_texture_damage` used while
    /// attempting a retained scene replay so a fallback leaves client damage
    /// intact for Flutter on the same tick.
    pub(super) fn peek_external_texture_damage(
        &self,
        texture_ids: &[i64],
    ) -> Vec<(i64, Vec<[f64; 4]>)> {
        self.external_texture_damage(texture_ids, false)
    }

    fn external_texture_damage(
        &self,
        texture_ids: &[i64],
        consume: bool,
    ) -> Vec<(i64, Vec<[f64; 4]>)> {
        if texture_ids.is_empty() {
            return Vec::new();
        }
        let windows = self.native_window_plans(texture_ids, consume);
        let mut sources = lock(&self.external_texture_sources);
        if !windows.iter().any(|(_, plan)| plan.is_some()) {
            let mut damage = Vec::new();
            for &texture_id in texture_ids {
                if let Some(slot) = sources.get_mut(&texture_id) {
                    let has_canvas = slot.canvas_size().is_some();
                    let rects = if consume {
                        let _ = slot.take_layer_change();
                        slot.take_unit_damage()
                    } else {
                        slot.peek_unit_damage()
                    };
                    if let Some(rects) = rects
                        && has_canvas
                    {
                        damage.push((texture_id, rects));
                    }
                }
            }
            return damage;
        }
        // Per input texture: its unit rects and canvas size, None if whole.
        let mut taken = map_with_capacity(texture_ids.len());
        let mut moved = Vec::new();
        for &texture_id in texture_ids {
            if let Some(slot) = sources.get_mut(&texture_id) {
                let canvas = slot.canvas_size();
                // A layer placed anew changed more than its new rect.
                let layer_moved = if consume {
                    slot.take_layer_change()
                } else {
                    slot.layer_changed()
                };
                if layer_moved {
                    moved.push(texture_id);
                }
                let unit = if consume {
                    slot.take_unit_damage()
                } else {
                    slot.peek_unit_damage()
                };
                taken.insert(texture_id, unit.zip(canvas));
            }
        }
        let mut damage = Vec::with_capacity(taken.len() + windows.len());
        for (texture_id, plan) in windows {
            let Some(plan) = plan else {
                continue;
            };
            if let Some(rects) = Self::native_window_damage(&plan, &taken, &moved, &sources) {
                damage.push((texture_id, rects));
            }
        }
        for (texture_id, entry) in taken {
            if let Some((rects, _)) = entry {
                damage.push((texture_id, rects));
            }
        }
        damage
    }

    pub(in crate::flutter_runtime) fn advance_all_external_texture_sources(
        &self,
        output_interval: Duration,
        changed: &mut Vec<i64>,
    ) {
        let mut sources = lock(&self.external_texture_sources);
        for (texture_id, slot) in sources.iter_mut() {
            if slot.advance(output_interval) {
                changed.push(*texture_id);
            }
        }
    }

    pub(in crate::flutter_runtime) fn current_external_texture(
        &self,
        texture_id: i64,
    ) -> Option<ExternalTextureSource> {
        lock(&self.external_texture_sources)
            .get(&texture_id)?
            .current
            .clone()
    }

    pub(in crate::flutter_runtime) fn capture_direct_bypass_baseline(
        &self,
        direct: &denial_stagecraft::plane_candidates::Direct,
        metadata_revision: u64,
    ) -> Option<DirectBypassBaseline> {
        // Only pure direct scanout or a deterministic transparent overlay that
        // does not depend on the cover's pixels (no backing strip) can bypass
        // Flutter and Stagecraft completely.
        if direct.strip.is_some()
            || direct.underlay.is_some()
            || (direct.overlay.is_some() && (!direct.transparent || direct.key.is_none()))
        {
            return None;
        }
        if direct.buffer.dmabuf.y_inverted() {
            return None;
        }
        let guard = direct.buffer.guard.as_ref()?;
        if guard.owned_native().is_some() {
            return None;
        }
        let latch = guard.latch();
        let matched = {
            let sources = lock(&self.external_texture_sources);
            let mut found = None;
            for (&texture_id, slot) in sources.iter() {
                let Some((source, presentation, layer)) =
                    slot.match_direct_source(&direct.buffer.dmabuf, latch)
                else {
                    continue;
                };
                if found.is_some() {
                    // Require a unique owning texture slot.
                    return None;
                }
                found = Some((texture_id, source.clone(), presentation, layer));
            }
            found?
        };
        let (texture_id, source, presentation, layer) = matched;
        if self.composer_grade(texture_id, &source).is_some() {
            return None;
        }
        let mut dependents = vec![texture_id];
        self.expand_native_texture_changes(&mut dependents);
        let merged_texture_id = match dependents.as_slice() {
            [single] if *single == texture_id => None,
            [first, second] if *first == texture_id => Some(*second),
            _ => return None,
        };
        let ExternalTextureSource::Dmabuf {
            dmabuf,
            color,
            opaque,
            ..
        } = source
        else {
            return None;
        };
        Some(DirectBypassBaseline {
            texture_id,
            merged_texture_id,
            metadata_revision,
            format: AllocatorBuffer::format(&dmabuf),
            size: (dmabuf.width(), dmabuf.height()),
            presentation,
            layer,
            color,
            opaque,
            desktop_lut_generation: crate::output_color::desktop_lut_generation(),
            desktop_look_present: crate::output_color::desktop_look_present(),
            correction_enabled: crate::output_color::correction_enabled(),
            hdr_generation: crate::output_color::hdr_generation(),
            scene_encoding: crate::output_color::scene_encoding(),
        })
    }

    pub(in crate::flutter_runtime) fn try_consume_direct_bypass(
        &self,
        baseline: &DirectBypassBaseline,
        output_interval: Duration,
    ) -> Option<DirectBypassCandidate> {
        if !baseline.color_state_unchanged() || self.app_look(baseline.texture_id).is_some() {
            return None;
        }
        let mut dependents = vec![baseline.texture_id];
        self.expand_native_texture_changes(&mut dependents);
        let dependents_match = match (baseline.merged_texture_id, dependents.as_slice()) {
            (None, [single]) => *single == baseline.texture_id,
            (Some(merged), [first, second]) => {
                *first == baseline.texture_id
                    && *second == merged
                    && self.uses_native_window_texture(merged)
            }
            _ => false,
        };
        if !dependents_match {
            return None;
        }
        let (candidate, more_queued) = {
            let mut sources = lock(&self.external_texture_sources);
            sources
                .get_mut(&baseline.texture_id)?
                .try_consume_bypass(baseline, output_interval)?
        };
        if more_queued {
            self.note_sampled_queued_textures([baseline.texture_id]);
        }
        Some(candidate)
    }

    pub(in crate::flutter_runtime) fn mark_external_texture_sampled(
        &self,
        texture_id: i64,
        generation: u64,
    ) {
        let woke = {
            let mut sources = lock(&self.external_texture_sources);
            sources
                .get_mut(&texture_id)
                .is_some_and(|slot| slot.mark_sampled(generation))
        };
        if woke {
            self.note_sampled_queued_textures([texture_id]);
        }
    }

    pub(super) fn note_sampled_queued_textures(&self, texture_ids: impl IntoIterator<Item = i64>) {
        let mut iter = texture_ids.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        let mut queued = lock(&self.sampled_queued_textures);
        for texture_id in iter {
            if !queued.contains(&texture_id) {
                queued.push(texture_id);
            }
        }
        self.has_sampled_queued_textures
            .store(true, Ordering::Release);
    }

    pub(in crate::flutter_runtime) fn has_sampled_queued_textures(&self) -> bool {
        self.has_sampled_queued_textures.load(Ordering::Acquire)
    }

    pub(in crate::flutter_runtime) fn take_sampled_queued_textures(&self, out: &mut Vec<i64>) {
        if !self.has_sampled_queued_textures.load(Ordering::Acquire) {
            return;
        }
        let mut queued = lock(&self.sampled_queued_textures);
        out.append(&mut *queued);
        self.has_sampled_queued_textures
            .store(false, Ordering::Release);
    }

    fn record_sampled_feedback(&self, feedback: Option<crate::surface_feedback::SurfaceFeedback>) {
        if let Some(feedback) = feedback.filter(|token| token.pending()) {
            let mut sampled = lock(&self.raster_sampled_feedback);
            if !sampled.iter().any(|token| token.same(&feedback)) {
                sampled.push(feedback);
            }
        }
    }

    pub(in crate::flutter_runtime) fn record_sampled_buffer(
        &self,
        texture_id: i64,
        generation: u64,
        buffer_guard: ExternalBufferGuard,
    ) {
        let mut sampled = lock(&self.raster_sampled_buffers);
        if sampled
            .iter()
            .any(|hold| hold.texture_id == texture_id && hold.generation == generation)
        {
            return;
        }
        sampled.push(SampledBufferHold {
            texture_id,
            generation,
            _buffer_guard: buffer_guard,
        });
    }

    pub(in crate::flutter_runtime) fn seal_sampled_buffers(
        &self,
    ) -> Option<SampledBufferHoldBatch> {
        let mut sampled = lock(&self.raster_sampled_buffers);
        if sampled.is_empty() {
            return None;
        }
        let mut replacement = lock(&self.sampled_buffer_batch_pool)
            .pop()
            .unwrap_or_default();
        debug_assert!(replacement.is_empty());
        mem::swap(&mut *sampled, &mut replacement);
        Some(SampledBufferHoldBatch {
            holds: Some(replacement),
            pool: Arc::downgrade(&self.sampled_buffer_batch_pool),
        })
    }

    pub(in crate::flutter_runtime) fn rearm_abandoned_samples(&self) {
        let sampled = lock(&self.raster_sampled_buffers);
        if sampled.is_empty() {
            return;
        }
        let mut sources = lock(&self.external_texture_sources);
        for hold in sampled.iter() {
            let Some(slot) = sources.get_mut(&hold.texture_id) else {
                continue;
            };
            if slot
                .current
                .as_ref()
                .is_some_and(|source| source.generation() == hold.generation)
            {
                slot.current_sampled = false;
            }
        }
    }

    pub(in crate::flutter_runtime) fn publish_sampled_buffer_release(
        &self,
        fence: Option<OwnedFd>,
        batch: Option<SampledBufferHoldBatch>,
    ) -> bool {
        let Some(mut batch) = batch else {
            return true;
        };
        if let Some(fence) = &fence {
            // Without a duplicate the batch keeps the releases until the
            // event loop sees the fence.
            match fence.try_clone() {
                Ok(shared) => batch.sampled_by(&Arc::new(shared)),
                Err(error) => warn!(%error, "could not share a sampled-buffer fence"),
            }
        }
        match self
            .events
            .send(RuntimeEvent::SampledBuffersReady { fence, batch })
        {
            Ok(()) => true,
            Err(error) => {
                // The event-loop owner disappeared before it could watch the
                // sync_file. Complete the command stream before retaining the
                // orphaned event through process teardown.
                self.gles_finish();
                // The compositor receiver no longer exists, so there is no
                // sound Wayland thread on which to release these guards.
                // Preserve them through process teardown instead of running
                // wl_buffer.release from Flutter's raster thread.
                mem::forget(error);
                false
            }
        }
    }

    pub(in crate::flutter_runtime) fn remove_external_texture_source(&self, texture_id: i64) {
        self.remove_native_window(texture_id);
        lock(&self.external_texture_sources).remove(&texture_id);
        if self.has_sampled_queued_textures.load(Ordering::Acquire) {
            let mut queued = lock(&self.sampled_queued_textures);
            queued.retain(|&id| id != texture_id);
            if queued.is_empty() {
                self.has_sampled_queued_textures
                    .store(false, Ordering::Release);
            }
        }
        let retired_dmabufs = lock(&self.dmabuf_texture_cache).remove(&texture_id);
        let retired_shm =
            lock(&self.shm_texture_cache).remove_where(|(owner, _)| *owner == texture_id);
        let retired_grade = lock(&self.window_grades).graded.remove(&texture_id);
        if let Some(composer) = &self.scene_composer {
            composer.forget_texture(texture_id);
        }
        // Dropping a cache reference never issues GL calls. If no Flutter
        // lease still references the binding, its Drop queues destruction for
        // the next callback with the raster context current.
        drop((retired_dmabufs, retired_shm, retired_grade));
    }

    /// Records a failed client-buffer import. True when it is the first
    /// failure since the texture last imported, so it is worth a warning.
    pub(in crate::flutter_runtime) fn first_import_failure(&self, texture_id: i64) -> bool {
        let mut failed = lock(&self.failed_import_textures);
        if failed.len() >= MAX_LOGGED_IMPORT_FAILURES && !failed.contains(&texture_id) {
            failed.clear();
        }
        failed.insert(texture_id)
    }

    pub(in crate::flutter_runtime) fn import_succeeded(&self, texture_id: i64) {
        let mut failed = lock(&self.failed_import_textures);
        if !failed.is_empty() {
            failed.remove(&texture_id);
        }
    }

    pub(in crate::flutter_runtime) fn cached_dmabuf_binding(
        &self,
        texture_id: i64,
        dmabuf: &Dmabuf,
    ) -> Option<Arc<CachedTextureBinding>> {
        let dmabuf = dmabuf.weak();
        lock(&self.dmabuf_texture_cache).get_by(&texture_id, |cached| *cached == dmabuf)
    }

    pub(in crate::flutter_runtime) fn cache_dmabuf_binding(
        &self,
        texture_id: i64,
        dmabuf: &Dmabuf,
        binding: Arc<CachedTextureBinding>,
    ) {
        let retired = {
            let mut cache = lock(&self.dmabuf_texture_cache);
            // A buffer destroyed while it was still shown is gone only once
            // its surface shows another one, which no destruction announces.
            let gone = cache.remove_where(WeakDmabuf::is_gone);
            (gone, cache.insert(texture_id, dmabuf.weak(), binding))
        };
        drop(retired);
    }

    /// Drops the bindings of client buffers that no longer exist. Nothing
    /// can sample them again, and each keeps its EGLImage, and with it the
    /// buffer's memory, until the cache bound pushes it out.
    pub(in crate::flutter_runtime) fn drop_gone_dmabuf_bindings(&self) {
        let gone = lock(&self.dmabuf_texture_cache).remove_where(WeakDmabuf::is_gone);
        // As for an evicted binding: GL deletion waits for the next callback
        // with the render context current.
        drop(gone);
    }

    pub(in crate::flutter_runtime) fn cached_shm_binding(
        &self,
        texture_id: i64,
        revision: u64,
    ) -> Option<Arc<CachedTextureBinding>> {
        lock(&self.shm_texture_cache)
            .get_by(|(owner, cached_revision)| *owner == texture_id && *cached_revision == revision)
    }

    pub(in crate::flutter_runtime) fn cache_shm_binding(
        &self,
        texture_id: i64,
        revision: u64,
        binding: Arc<CachedTextureBinding>,
    ) {
        let (retired, obsolete) = {
            let mut cache = lock(&self.shm_texture_cache);
            let retired = cache.insert((texture_id, revision), binding);
            let obsolete = cache
                .trim_matching_to(MAX_CACHED_SHM_REVISIONS_PER_TEXTURE, |(owner, _)| {
                    *owner == texture_id
                });
            (retired, obsolete)
        };
        // Eviction releases only the cache's Arc. Flutter's live image leases
        // still own their bindings; GL deletion remains deferred until their
        // final release and a callback with the render context current.
        drop((retired, obsolete));
    }

    pub(in crate::flutter_runtime) fn lease_external_texture(
        &self,
        texture_id: i64,
        generation: u64,
        mut resource: ExternalTextureLeaseResource,
    ) -> Box<ExternalTextureLease> {
        let mut lease = lock(&self.external_texture_lease_pool)
            .pop()
            .unwrap_or_else(|| {
                Box::new(ExternalTextureLease {
                    resource: None,
                    buffer: None,
                    pool: Arc::downgrade(&self.external_texture_lease_pool),
                })
            });
        debug_assert!(lease.resource.is_none() && lease.buffer.is_none());
        lease.buffer = resource.take_buffer_guard().map(|guard| {
            let buffer = Arc::new(Mutex::new(Some(SampledBufferHold {
                texture_id,
                generation,
                _buffer_guard: guard,
            })));
            let mut leased = lock(&self.leased_buffers);
            let buffers = leased.entry(texture_id).or_default();
            buffers.retain(|leased| leased.strong_count() > 0);
            buffers.push(Arc::downgrade(&buffer));
            buffer
        });
        lease.resource = Some(resource);
        lease
    }

    /// Detaches the buffers of an unregistered texture from the engine images
    /// which still hold them. Release them with `release_unregistered_buffers`
    /// on the render thread.
    pub(in crate::flutter_runtime) fn take_leased_buffers(
        &self,
        texture_id: i64,
    ) -> Vec<Weak<LeasedBuffer>> {
        let mut buffers = lock(&self.leased_buffers)
            .remove(&texture_id)
            .unwrap_or_default();
        buffers.retain(|leased| leased.strong_count() > 0);
        buffers
    }

    /// Runs on the render thread after the engine unregistered the texture
    /// that owned `buffers`, so no later frame can sample them. A fence placed
    /// here follows every frame which could, and the buffers then take the
    /// ordinary sampled-buffer release path.
    pub(in crate::flutter_runtime) fn release_unregistered_buffers(
        &self,
        buffers: Vec<Weak<LeasedBuffer>>,
    ) {
        let holds = buffers
            .iter()
            .filter_map(Weak::upgrade)
            .filter_map(|leased| lock(&leased).take())
            .collect::<Vec<_>>();
        if holds.is_empty() {
            return;
        }
        let mut render_context = lock(&self.render_context);
        let bound = !render_context.is_current();
        if bound && !render_context.make_current() {
            // The engine images keep their buffers until Flutter retires them.
            return;
        }
        let gl = self.ensure_gl().ok();
        // Composer frames sampled them too.
        self.gles_catch_up_on(render_context.display());
        let fence = match (gl, EGLFence::create(render_context.display())) {
            (Some(gl), Ok(fence)) => {
                // SAFETY: the render context is current on this thread.
                unsafe { (gl.flush)() };
                fence
                    .export()
                    .inspect_err(|error| warn!(%error, "unregistered texture fence export failed"))
                    .ok()
            }
            (None, _) => {
                warn!("could not load GLES procs for unregistered texture fence");
                None
            }
            (_, Err(error)) => {
                warn!(%error, "unregistered texture fence creation failed");
                None
            }
        };
        if fence.is_none() {
            self.gles_finish();
        }
        self.publish_sampled_buffer_release(
            fence,
            Some(SampledBufferHoldBatch {
                holds: Some(holds),
                pool: Arc::downgrade(&self.sampled_buffer_batch_pool),
            }),
        );
        if bound {
            render_context.clear_current();
        }
    }

    pub(in crate::flutter_runtime) fn complete_vsync(&self, baton: isize) {
        lock(&self.pending_vsync_batons).complete(baton);
    }

    pub(in crate::flutter_runtime) fn take_pending_vsync_batons(&self) -> VecDeque<isize> {
        lock(&self.pending_vsync_batons).take_all()
    }

    pub(in crate::flutter_runtime) fn take_next_vsync(&self) -> (Option<isize>, bool) {
        let mut pending = lock(&self.pending_vsync_batons);
        let baton = pending.take_next();
        (baton, pending.has_pending())
    }

    pub(in crate::flutter_runtime) fn restore_vsync(&self, baton: isize) {
        lock(&self.pending_vsync_batons).restore_front(baton);
    }

    pub(in crate::flutter_runtime) fn has_pending_vsync(&self) -> bool {
        lock(&self.pending_vsync_batons).has_pending()
    }

    pub(in crate::flutter_runtime) fn try_request_frame(&self) -> bool {
        self.producer.try_request()
    }

    pub(in crate::flutter_runtime) fn cancel_requested_frame(&self) {
        self.producer.cancel_request();
    }

    pub(in crate::flutter_runtime) fn begin_raster_frame(&self) -> bool {
        self.producer.begin_raster()
    }

    pub(in crate::flutter_runtime) fn begin_present(&self) {
        self.producer.begin_present();
    }

    pub(in crate::flutter_runtime) fn finish_producer_frame(&self) -> FlutterProducerState {
        self.producer.finish()
    }

    pub(in crate::flutter_runtime) fn acknowledge_frame_ready(&self) {
        self.frame_ready_wakeup.acknowledge();
    }

    pub(in crate::flutter_runtime) fn publish_ready_frames(
        &self,
        frames: Vec<ReadyOutputFrame>,
    ) -> bool {
        if frames.is_empty() {
            return true;
        }
        lock(&self.ready_frames).extend(frames);
        self.notify_frame_ready()
    }

    /// Parks a compositor-thread retained scene replay frame in `ready_frames`
    /// while `DENIAL_RENDER_AHEAD` holds an earlier frame in the output's Ready
    /// slot; the caller is already on the event-loop thread so no channel
    /// wakeup is needed.
    pub(in crate::flutter_runtime) fn enqueue_ready_frame(&self, frame: ReadyOutputFrame) {
        lock(&self.ready_frames).push_back(frame);
    }

    fn notify_frame_ready(&self) -> bool {
        if !self.frame_ready_wakeup.begin() {
            return true;
        }
        let sent = self
            .events
            .send(RuntimeEvent::FrameReady {
                generation: self.generation,
            })
            .is_ok();
        if !sent {
            self.frame_ready_wakeup.acknowledge();
        }
        sent
    }

    pub(in crate::flutter_runtime) fn take_platform_tasks(
        &self,
        output: &mut Vec<PendingPlatformTask>,
    ) {
        self.platform_tasks.take_into(output);
    }

    pub(in crate::flutter_runtime) fn report_queue_overflow(&self, queue: &'static str) {
        if !self.queue_overflow_wakeup.begin() {
            return;
        }
        if self
            .events
            .send(RuntimeEvent::QueueOverflow {
                generation: self.generation,
                queue,
            })
            .is_err()
        {
            self.queue_overflow_wakeup.acknowledge();
        }
    }

    /// Copies a presented scene target to its scanout buffer. `repainted` is
    /// the frame's buffer damage: what Flutter repainted in the scene target
    /// since this pair was last presented.
    /// Copies the scene target into the buffer KMS shows when they differ.
    /// Returns what changed in that buffer since it was last presented
    /// (`ScanoutArea`), or None when the copy failed.
    pub(in crate::flutter_runtime) fn blit_to_scanout(
        &self,
        render_framebuffer: u32,
        repainted: &[sys::FlutterRect],
    ) -> Option<ScanoutArea> {
        let Some(info) = self.target_info(render_framebuffer) else {
            error!(
                framebuffer = render_framebuffer,
                "Flutter presented an unknown physical-output target"
            );
            return None;
        };
        let mut region = DamageRegion::empty(info.size.width, info.size.height);
        region.replace_from_flutter(repainted);
        let mut rects = [[0; 4]; MAX_DAMAGE_RECTS];
        let count = region.write_pixel_rects(&mut rects);
        if !info.needs_blit {
            // KMS shows the scene target itself: what the frame repainted.
            return Some((!region.is_full()).then(|| rects[..count].to_vec()));
        }
        // The copy reads what the composer drew.
        self.gles_catch_up();
        let gl = match self.ensure_gl() {
            Ok(gl) => gl,
            Err(error) => {
                error!(%error, "could not load GLES procs for scanout copy");
                return None;
            }
        };

        let mut shader_blit_slot = lock(&self.shader_blit);
        if shader_blit_slot.is_none() {
            match create_shader_blit(gl) {
                Ok(pipeline) => *shader_blit_slot = Some(pipeline),
                Err(error) => {
                    drop(shader_blit_slot);
                    error!(%error, "could not create offscreen Flutter shader-copy pipeline");
                    return None;
                }
            }
        }
        let shader_blit = shader_blit_slot
            .as_mut()
            .expect("shader_blit initialized above");
        let look_generation = crate::output_color::desktop_lut_generation();
        if shader_blit.look_generation != look_generation {
            let lut = crate::output_color::desktop_lut();
            let texels = lut.as_deref().map(|lut| (lut.texels.as_slice(), lut.size));
            if let Err(error) = replace_desktop_look(gl, shader_blit, texels, look_generation) {
                error!(
                    error = format_args!("{error:#x}"),
                    "could not upload the desktop look; showing the scene without it"
                );
            }
        }
        let shader_blit = *shader_blit;
        drop(shader_blit_slot);

        let mut targets = lock(&self.targets);
        let Some(target) = targets
            .iter_mut()
            .find(|target| target.render_framebuffer == render_framebuffer)
        else {
            drop(targets);
            error!(
                framebuffer = render_framebuffer,
                "Flutter presented an unknown physical-output target"
            );
            return None;
        };
        // The switch compares a display with and without correction; a PQ
        // display always needs its BT.2020 matrix.
        let gamut = target
            .gamut
            .filter(|_| target.pq_white > 0.0 || crate::output_color::correction_enabled());
        let state = CopyState {
            look_generation: shader_blit.look_generation,
            look_texture: shader_blit.look_texture,
            corrected: gamut.is_some(),
        };
        // The rest of the scanout buffer still shows its scene target unless
        // the buffer is new or the color state moved since its last copy.
        let same_state = target.copied.replace(state) == Some(state);
        let target = *target;
        drop(targets);
        let area = (same_state && !region.is_full()).then(|| &rects[..count]);
        if area.is_some_and(<[_]>::is_empty) {
            return Some(Some(Vec::new()));
        }

        let color = CopyColor {
            look: shader_blit.look_texture,
            alpha: 0,
            convert: None,
            gamut,
            pq_white: target.pq_white,
        };
        let copied = if self.scene_composer.is_none() {
            copy_to_scanout(
                gl,
                target.render_texture,
                target.scanout_framebuffer,
                target.size,
                shader_blit,
                color,
                area,
            )
        } else {
            super::super::gl_resources::copy_to_scanout_with_state(
                gl,
                target.render_texture,
                target.scanout_framebuffer,
                target.size,
                shader_blit,
                color,
                area,
                false,
            )
        };
        if let Err(error) = copied {
            // The buffer may hold part of this copy.
            if let Some(target) = lock(&self.targets)
                .iter_mut()
                .find(|target| target.render_framebuffer == render_framebuffer)
            {
                target.copied = None;
            }
            error!(
                framebuffer = render_framebuffer,
                scanout_framebuffer = target.scanout_framebuffer,
                error = format_args!("{error:#x}"),
                "Flutter scene-to-scanout shader copy failed"
            );
            return None;
        }
        Some(area.map(<[_]>::to_vec))
    }

    pub(in crate::flutter_runtime) fn set_texture_apps(&self, apps: HashMap<i64, Arc<str>>) {
        *lock(&self.texture_apps) = apps;
    }

    /// The app whose window `texture_id` shows.
    fn texture_app(&self, texture_id: i64) -> Option<Arc<str>> {
        lock(&self.texture_apps).get(&texture_id).cloned()
    }

    pub(in crate::flutter_runtime) fn app_texture_ids(&self, app_id: &str) -> Vec<i64> {
        lock(&self.texture_apps)
            .iter()
            .filter(|(_, app)| &***app == app_id)
            .map(|(texture_id, _)| *texture_id)
            .collect()
    }

    fn app_look(&self, texture_id: i64) -> Option<Arc<crate::output_color::Lut>> {
        if !crate::output_color::app_luts_active() {
            return None;
        }
        let app = lock(&self.texture_apps).get(&texture_id).cloned()?;
        crate::output_color::app_lut(&app)
    }

    /// Give Flutter the graded copy of a window texture: converted from the
    /// surface's own colors and graded with its app's look. A copy is graded
    /// once per client buffer and grade; the engine image holds it.
    fn grade_external_texture(
        &self,
        mut prepared: PreparedExternalTexture,
    ) -> PreparedExternalTexture {
        let look = self.app_look(prepared.texture_id);
        let color = prepared.color.as_deref();
        let transform =
            color.and_then(|color| color.transform(crate::output_color::scene_encoding()));
        let alpha = color.map_or_else(Default::default, |color| color.alpha);
        let mut grades = lock(&self.window_grades);
        if look.is_none() && transform.is_none() && alpha == Default::default() {
            if grades.graded.remove(&prepared.texture_id).is_some()
                && let Some(gl) = self.loaded_gl()
            {
                grades.prune_looks(gl);
            }
            return prepared;
        }
        let grade = Grade {
            transform,
            alpha,
            look,
        };
        let source = (prepared.name, prepared.source_generation);
        let size = (prepared.width, prepared.height);
        let current = grades
            .graded
            .get(&prepared.texture_id)
            .filter(|graded| {
                graded.source == source && graded.size == size && graded.grade.same(&grade)
            })
            .map(|graded| Arc::clone(&graded.binding));
        let binding = match current {
            Some(binding) => binding,
            None => match self.render_grade(&mut grades, &prepared, grade) {
                Ok(binding) => binding,
                Err(error) => {
                    warn!(
                        texture_id = prepared.texture_id,
                        error = format_args!("{error:#x}"),
                        "could not grade a window; showing its pixels unconverted"
                    );
                    return prepared;
                }
            },
        };
        prepared.name = binding.texture();
        prepared.external = false;
        prepared.resource = ExternalTextureLeaseResource::Graded {
            _source: Box::new(prepared.resource),
            _graded: binding,
        };
        prepared
    }

    fn render_grade(
        &self,
        grades: &mut WindowGrades,
        prepared: &PreparedExternalTexture,
        grade: Grade,
    ) -> Result<Arc<CachedTextureBinding>, u32> {
        let gl = self.ensure_gl().map_err(|_| gl::INVALID_OPERATION)?;
        let shader_blit = self.ensure_shader_blit()?;
        let look_texture = match &grade.look {
            Some(look) => grades.look_texture(gl, look)?,
            None => 0,
        };
        let size = (prepared.width, prepared.height);
        let float = grade.float();
        let pixel_size = PixelSize {
            width: u32::try_from(size.0).map_err(|_| gl::INVALID_VALUE)?,
            height: u32::try_from(size.1).map_err(|_| gl::INVALID_VALUE)?,
        };
        // Overwrite a copy no engine image samples any more; otherwise
        // allocate one. Copies of another size or format are dropped.
        let mut spares = match grades.graded.remove(&prepared.texture_id) {
            Some(previous) if previous.size == size && previous.float == float => {
                let mut spares = previous.spares;
                spares.push(previous.binding);
                spares
            }
            _ => Vec::new(),
        };
        let target = match spares
            .iter()
            .position(|spare| Arc::strong_count(spare) == 1)
        {
            Some(free) => spares.swap_remove(free),
            None => self.create_graded_texture(pixel_size, float)?,
        };
        while spares.len() > MAX_GRADED_SPARES {
            spares.remove(0);
        }
        self.draw_graded(
            prepared.name,
            prepared.external,
            target.texture(),
            pixel_size,
            shader_blit,
            grade.copy_color(look_texture),
        )?;
        grades.graded.insert(
            prepared.texture_id,
            GradedTexture {
                source: (prepared.name, prepared.source_generation),
                grade,
                size,
                float,
                binding: Arc::clone(&target),
                spares,
            },
        );
        grades.prune_looks(gl);
        Ok(target)
    }

    /// Draws texture `source` (an external texture when `external`) through
    /// `color` into texture `target` of `size`. The render context is
    /// current.
    fn draw_graded(
        &self,
        source: u32,
        external: bool,
        target: u32,
        size: PixelSize,
        shader_blit: ShaderBlit,
        color: CopyColor,
    ) -> Result<(), u32> {
        let gl = self.ensure_gl().map_err(|_| gl::INVALID_OPERATION)?;
        let shader_blit = if external {
            self.external_shader_blit()?
        } else {
            shader_blit
        };
        let preserve_gl_state = self.scene_composer.is_none();
        let mut fbo = lock(&self.convert_fbo);
        let mut previous_framebuffer = 0;
        // SAFETY: the caller keeps the render context current; the target
        // texture belongs to it.
        unsafe {
            if preserve_gl_state {
                (gl.get_integer_v)(gl::DRAW_FRAMEBUFFER_BINDING, &mut previous_framebuffer);
            }
            if *fbo == 0 {
                (gl.gen_framebuffers)(1, &mut *fbo);
                if *fbo == 0 {
                    return Err(gl::OUT_OF_MEMORY);
                }
            }
            let framebuffer = *fbo;
            (gl.bind_framebuffer)(gl::DRAW_FRAMEBUFFER, framebuffer);
            (gl.framebuffer_texture_2d)(
                gl::DRAW_FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                target,
                0,
            );
        }
        let copied = super::super::gl_resources::copy_to_bound_framebuffer(
            gl,
            source,
            size,
            shader_blit,
            color,
            None,
            preserve_gl_state,
        );
        // `convert_fbo` remains the draw binding. Detach `target` so the
        // scratch FBO never pins recycled or deleted textures, then restore
        // the caller's framebuffer (or 0 when no GLES shell state is saved).
        // SAFETY: the render context remains current and `*fbo` is live.
        unsafe {
            (gl.framebuffer_texture_2d)(
                gl::DRAW_FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                0,
                0,
            );
            (gl.bind_framebuffer)(gl::DRAW_FRAMEBUFFER, previous_framebuffer as u32);
        }
        copied
    }

    /// The copy program for 2D textures. The render context is current.
    pub(super) fn ensure_shader_blit(&self) -> Result<ShaderBlit, u32> {
        let gl = self.ensure_gl().map_err(|_| gl::INVALID_OPERATION)?;
        let mut slot = lock(&self.shader_blit);
        if let Some(shader_blit) = *slot {
            return Ok(shader_blit);
        }
        match create_shader_blit(gl) {
            Ok(shader_blit) => Ok(*slot.insert(shader_blit)),
            Err(error) => {
                warn!(%error, "could not make the copy program for 2D textures");
                Err(gl::INVALID_OPERATION)
            }
        }
    }

    /// The copy program for external textures. The render context is
    /// current.
    fn external_shader_blit(&self) -> Result<ShaderBlit, u32> {
        let gl = self.ensure_gl().map_err(|_| gl::INVALID_OPERATION)?;
        let mut slot = lock(&self.external_shader_blit);
        if let Some(shader_blit) = *slot {
            return Ok(shader_blit);
        }
        match create_external_shader_blit(gl) {
            Ok(shader_blit) => Ok(*slot.insert(shader_blit)),
            Err(error) => {
                warn!(%error, "could not make the copy program for external textures");
                Err(gl::INVALID_OPERATION)
            }
        }
    }

    fn create_graded_texture(
        &self,
        size: PixelSize,
        float: bool,
    ) -> Result<Arc<CachedTextureBinding>, u32> {
        let gl = self.ensure_gl().map_err(|_| gl::INVALID_OPERATION)?;
        let (internal_format, kind) = if float {
            (gl::RGBA16F, gl::HALF_FLOAT)
        } else {
            (gl::RGBA8, gl::UNSIGNED_BYTE)
        };
        let permit = self
            .external_texture_resource_budget
            .try_acquire()
            .ok_or(gl::OUT_OF_MEMORY)?;
        let mut texture = 0;
        let mut previous_texture = 0;
        // SAFETY: the render context is current; no pixels are read.
        let error = unsafe {
            (gl.get_integer_v)(gl::TEXTURE_BINDING_2D, &mut previous_texture);
            (gl.gen_textures)(1, &mut texture);
            (gl.bind_texture)(gl::TEXTURE_2D, texture);
            for (name, value) in [
                (gl::TEXTURE_MIN_FILTER, gl::LINEAR),
                (gl::TEXTURE_MAG_FILTER, gl::LINEAR),
                (gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE),
                (gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE),
            ] {
                (gl.tex_parameter_i)(gl::TEXTURE_2D, name, value as i32);
            }
            (gl.tex_image_2d)(
                gl::TEXTURE_2D,
                0,
                internal_format as i32,
                size.width as i32,
                size.height as i32,
                0,
                gl::RGBA,
                kind,
                ptr::null(),
            );
            let error = (gl.get_error)();
            (gl.bind_texture)(gl::TEXTURE_2D, previous_texture as u32);
            error
        };
        if texture == 0 || error != gl::NO_ERROR {
            // SAFETY: the texture, when made, has not escaped this call.
            unsafe { (gl.delete_textures)(1, &texture) };
            return Err(if error == gl::NO_ERROR {
                gl::OUT_OF_MEMORY
            } else {
                error
            });
        }
        Ok(Arc::new(CachedTextureBinding {
            binding: Some(ExternalTextureBinding {
                dmabuf_image: None,
                _owned_shm: None,
                _owned_native: None,
                texture,
                external: false,
                _resource_permit: permit,
            }),
            retirements: Arc::clone(&self.retired_external_bindings),
        }))
    }

    pub(in crate::flutter_runtime) fn destroy_targets(&self) -> bool {
        let mut targets = lock(&self.targets);
        let mut shader_blit = lock(&self.shader_blit);
        let mut external_shader_blit = lock(&self.external_shader_blit);
        let mut depth_stencils = lock(&self.depth_stencils);
        let mut convert_fbo = lock(&self.convert_fbo);
        if targets.is_empty()
            && shader_blit.is_none()
            && external_shader_blit.is_none()
            && depth_stencils.is_empty()
            && *convert_fbo == 0
        {
            return true;
        }
        let mut context = lock(&self.render_context);
        if !context.is_created() {
            // Pure-Vulkan session where no GLES fallback ever realized the
            // raster EGL context: release Vulkan state cleanly with zero EGL
            // context creation.
            drop(context);
            self.composer_shutdown_vulkan();
            lock(&self.native_clients).destroy();
            let cached_dmabufs = lock(&self.dmabuf_texture_cache).drain();
            let cached_shm = lock(&self.shm_texture_cache).drain();
            drop((cached_dmabufs, cached_shm));
            targets.clear();
            return true;
        }
        let Some(raw_context) = context.context.get() else {
            return true;
        };
        // SAFETY: either no engine has received this handler, or EngineHost
        // has shut down and joined its workers. A failed shutdown leaks its
        // callback-state Arc, preventing the final handler drop and cleanup.
        if let Err(error) = unsafe { raw_context.make_current() } {
            error!(%error, "could not bind Flutter context for output-target cleanup");
            return false;
        }
        context.owner = Some(thread::current().id());
        drop(context);
        let gl = match self.ensure_gl() {
            Ok(gl) => gl,
            Err(error) => {
                error!(%error, "could not load GLES procs for output-target cleanup");
                self.composer_shutdown_vulkan();
                targets.clear();
                return lock(&self.render_context).clear_current();
            }
        };
        self.composer_shutdown();
        let mut context = lock(&self.render_context);
        lock(&self.native_clients).destroy();
        let cached_dmabufs = lock(&self.dmabuf_texture_cache).drain();
        let cached_shm = lock(&self.shm_texture_cache).drain();
        drop((cached_dmabufs, cached_shm));
        self.destroy_retired_external_bindings();
        if let Some(gpu_timing) = &self.gpu_timing {
            lock(gpu_timing).clear();
        }
        lock(&self.window_grades).clear(gl);
        self.destroy_retired_external_bindings();
        if *convert_fbo != 0 {
            let fbo = *convert_fbo;
            // SAFETY: the render context is current and `fbo` was created in it.
            unsafe { (gl.delete_framebuffers)(1, &fbo) };
            *convert_fbo = 0;
        }
        self.destroy_rotation_gl(gl);
        destroy_shader_blit(gl, &mut shader_blit);
        destroy_shader_blit(gl, &mut external_shader_blit);
        destroy_targets(gl, &self.display, &mut targets);
        destroy_depth_stencils(gl, &mut depth_stencils);
        // The Flutter raster context disables implicit flush on release, so
        // flush explicitly so Mesa drops the deleted target BOs immediately.
        // SAFETY: the Flutter render context is current above.
        unsafe { (gl.flush)() };
        context.clear_current()
    }

    pub(in crate::flutter_runtime) fn destroy_retired_external_bindings(&self) {
        // The flag is a hint in front of the mutex-protected queue. Missing a
        // concurrent transition here only defers reclamation to the next
        // callback; it cannot lose the queued binding or clear the flag.
        if !self
            .retired_external_bindings
            .pending
            .load(Ordering::Relaxed)
        {
            return;
        }
        if !self
            .retired_external_bindings
            .pending
            .swap(false, Ordering::Relaxed)
        {
            return;
        }
        let mut retired = lock(&self.retired_external_binding_scratch);
        debug_assert!(retired.is_empty());
        {
            let mut pending = lock(&self.retired_external_bindings.bindings);
            mem::swap(&mut *retired, &mut *pending);
        }
        if retired.is_empty() {
            return;
        }
        let Ok(gl) = self.ensure_gl() else {
            return;
        };
        let shutting_down = self.shutdown_started.load(Ordering::Acquire);
        if shutting_down
            && retired
                .iter()
                .any(|binding| binding._owned_native.is_some())
        {
            // Teardown only: no future present can supply a reader fence.
            self.gles_finish();
        }
        for binding in retired.drain(..) {
            if !shutting_down && let Some(storage) = &binding._owned_native {
                // The engine can release an image after its last draw was
                // queued. Delay BO reuse until a fence after that last reader,
                // even if its initial composition fence completed long ago.
                self.record_sampled_buffer(
                    i64::MIN,
                    storage.allocation_id,
                    ExternalBufferGuard::OwnedNative {
                        storage: Arc::clone(storage),
                    },
                );
            }
            // SAFETY: this is called only with the Flutter render context
            // current, and every object was created by that context.
            unsafe {
                if binding.texture != 0 {
                    (gl.delete_textures)(1, &binding.texture);
                }
                if let Some(image) = binding.dmabuf_image
                    && image != 0
                {
                    egl_ffi::egl::DestroyImageKHR(
                        self.display.handle,
                        image as egl_ffi::egl::types::EGLImageKHR,
                    );
                }
            }
        }
        // The driver lets go of the deleted textures' storage only when the
        // context next flushes, which may be long after the last client
        // that needed GLES went away: until then a closed app's buffers stay.
        // SAFETY: the Flutter render context is current, as above.
        unsafe { (gl.flush)() };
    }

    /// Reserves a cache hit for the immediately following Flutter texture
    /// callback without issuing GL calls. Holding the binding and Wayland
    /// guard here closes the race between the engine's preflight and callback.
    pub(in crate::flutter_runtime) fn prepare_external_texture_without_gl(
        &self,
        texture_id: i64,
    ) -> bool {
        let mut prepared_slot = lock(&self.prepared_external_texture);
        if prepared_slot.take().is_some() {
            return false;
        }
        // Grading draws, so an app look always takes the GL path.
        if self.app_look(texture_id).is_some() {
            return false;
        }
        if self
            .retired_external_bindings
            .pending
            .load(Ordering::Relaxed)
        {
            return false;
        }
        if self.uses_native_window_texture(texture_id) {
            *prepared_slot = self.prepare_native_without_gl(texture_id);
            return prepared_slot.is_some();
        }
        let Some(source) = self.current_external_texture(texture_id) else {
            return false;
        };
        // The engine samples it: a buffer latched before its producer
        // finished it must be finished first (`ScanoutLatch`).
        if let ExternalTextureSource::Dmabuf {
            buffer_guard: Some(guard),
            ..
        } = &source
        {
            guard.wait_acquire();
        }
        let color = source.color();
        // So does a surface whose pixels need converting.
        if color
            .as_deref()
            .is_some_and(|color| color.needs_pass(crate::output_color::scene_encoding()))
        {
            return false;
        }
        let source_generation = source.generation();
        let feedback = source.feedback();
        let Some(lease_permit) = self.external_texture_resource_budget.try_acquire() else {
            return false;
        };
        let (width, height, binding, resource, sampled_buffer) = match source {
            ExternalTextureSource::Dmabuf {
                dmabuf,
                buffer_guard,
                revision: _,
                feedback: _,
                color: _,
                opaque: _,
            } => {
                let dmabuf_width = dmabuf.width();
                let dmabuf_height = dmabuf.height();
                let width = usize::try_from(dmabuf_width).unwrap_or_default();
                let height = usize::try_from(dmabuf_height).unwrap_or_default();
                let cached = if buffer_guard
                    .as_ref()
                    .and_then(ExternalBufferGuard::owned_shm)
                    .is_some()
                {
                    self.cached_shm_binding(texture_id, source_generation)
                } else {
                    self.cached_dmabuf_binding(texture_id, &dmabuf)
                };
                let Some(binding) = cached else {
                    return false;
                };
                let sampled_buffer = buffer_guard.clone();
                let resource = ExternalTextureLeaseResource::Dmabuf {
                    _binding: Arc::clone(&binding),
                    _buffer_guard: buffer_guard,
                    _resource_permit: lease_permit,
                };
                (width, height, binding, resource, sampled_buffer)
            }
            ExternalTextureSource::Shm(frame) => {
                let width = usize::try_from(frame.width).unwrap_or_default();
                let height = usize::try_from(frame.height).unwrap_or_default();
                let Some(binding) = self.cached_shm_binding(texture_id, frame.revision) else {
                    return false;
                };
                let resource = ExternalTextureLeaseResource::Shm {
                    _binding: Arc::clone(&binding),
                    _resource_permit: lease_permit,
                };
                (width, height, binding, resource, None)
            }
        };
        let name = binding.texture();
        if width == 0 || height == 0 || name == 0 {
            return false;
        }
        let external = binding.external();
        *prepared_slot = Some(PreparedExternalTexture {
            texture_id,
            source_generation,
            feedback,
            color,
            width,
            height,
            name,
            external,
            resource,
            sampled_buffer,
            native_samples: Vec::new(),
        });
        true
    }

    /// Drain the bounded GLES error queue while the Flutter render context is
    /// current. Returning the first error lets callers reject a partially
    /// created texture without caching or publishing it to Flutter.
    pub(in crate::flutter_runtime) fn take_gl_error(&self) -> Option<u32> {
        const GL_NO_ERROR: u32 = 0;
        const MAX_DRAINED_ERRORS: usize = 16;

        let gl = self.ensure_gl().ok()?;
        let mut first = None;
        for _ in 0..MAX_DRAINED_ERRORS {
            // SAFETY: every caller runs from a Flutter callback with this
            // handler's render context current.
            let error = unsafe { (gl.get_error)() };
            if error == GL_NO_ERROR {
                break;
            }
            first.get_or_insert(error);
        }
        first
    }

    /// Replaces the shell's backdrop sample requests; nothing without
    /// Stagecraft.
    pub(in crate::flutter_runtime) fn set_backdrop_samples(
        &self,
        requests: &[stagecraft::backdrop_sample::BackdropSampleRequest],
    ) {
        if let Some(composer) = &self.scene_composer {
            composer.set_backdrop_samples(requests);
        }
    }

    /// When a still screen wants a frame for a backdrop sample.
    pub(in crate::flutter_runtime) fn backdrop_sample_catch_up_at(&self) -> Option<Instant> {
        self.scene_composer
            .as_ref()
            .and_then(stagecraft::SceneComposer::backdrop_sample_catch_up_at)
    }

    /// Whether a still screen wants a frame for a backdrop sample now.
    pub(in crate::flutter_runtime) fn take_backdrop_sample_catch_up(&self, now: Instant) -> bool {
        self.scene_composer
            .as_ref()
            .is_some_and(|composer| composer.take_backdrop_sample_catch_up(now))
    }

    /// Backdrop samples taken since the last call.
    pub(in crate::flutter_runtime) fn take_backdrop_samples(
        &self,
    ) -> Vec<stagecraft::backdrop_sample::BackdropSample> {
        self.scene_composer
            .as_ref()
            .map(stagecraft::SceneComposer::take_backdrop_samples)
            .unwrap_or_default()
    }

    pub(in crate::flutter_runtime) fn invalidate_retained_scenes(&self, view_id: Option<i64>) {
        {
            let mut states = lock(&self.retained_color_states);
            match view_id {
                Some(view_id) => {
                    states.remove(&view_id);
                }
                None => states.clear(),
            }
        }
        if let Some(composer) = &self.scene_composer {
            composer.invalidate_retained(view_id);
        }
    }
}

impl Drop for FlutterGlHandler {
    fn drop(&mut self) {
        // Also covers abandoned preparations and startup failures. Successful
        // runtime shutdown already drains the targets; cleanup is idempotent.
        let _ = self.destroy_targets();
    }
}

/// Mirrors `stagecraft`'s `GpuInner::layered` limit check so native window
/// staging skips cloning `DamageHistory` when Stagecraft will draw layers
/// directly instead of merging into an intermediate image.
fn composer_supports_layered(composer: &stagecraft::SceneComposer) -> bool {
    const LAYERED_COMPONENTS: u32 = 120;
    let device = composer.shell_device();
    // SAFETY: `device.instance` is live for the composer's lifetime and the
    // procedure name is NUL-terminated.
    let proc_fn = unsafe {
        stagecraft::shell_instance_proc(device.instance, c"vkGetPhysicalDeviceProperties".as_ptr())
    };
    let Some(proc_fn) = proc_fn else {
        return false;
    };
    // SAFETY: `vkGetPhysicalDeviceProperties` matches
    // `ash::vk::PFN_vkGetPhysicalDeviceProperties`.
    let get_properties = unsafe {
        mem::transmute::<unsafe extern "system" fn(), ash::vk::PFN_vkGetPhysicalDeviceProperties>(
            proc_fn,
        )
    };
    let mut properties = ash::vk::PhysicalDeviceProperties::default();
    // SAFETY: `device.physical` belongs to `device.instance` and `properties`
    // is a valid writable output struct.
    unsafe { get_properties(device.physical, &mut properties) };
    properties
        .limits
        .max_vertex_output_components
        .min(properties.limits.max_fragment_input_components)
        >= LAYERED_COMPONENTS
}

pub(in crate::flutter_runtime) fn vm_service_uri_from_log(message: &str) -> Option<&str> {
    const MAX_VM_SERVICE_URI_BYTES: usize = 2048;
    const ANNOUNCEMENT: &str = "The Dart VM service is listening on ";
    const LOOPBACK_PREFIX: &str = "http://127.0.0.1:";
    let start = message
        .find(ANNOUNCEMENT)?
        .checked_add(ANNOUNCEMENT.len())?;
    let uri = message[start..]
        .split_ascii_whitespace()
        .next()?
        .trim_end_matches(['.', ',', ';']);
    if uri.len() > MAX_VM_SERVICE_URI_BYTES {
        return None;
    }
    let authority_and_path = uri.strip_prefix(LOOPBACK_PREFIX)?;
    let (port, authentication_path) = authority_and_path.split_once('/')?;
    if port.parse::<u16>().ok().is_none_or(|port| port == 0)
        || authentication_path.is_empty()
        || !authentication_path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'=' | b'_' | b'-'))
    {
        return None;
    }
    Some(uri)
}
