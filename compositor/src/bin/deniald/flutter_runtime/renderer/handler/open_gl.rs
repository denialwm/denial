//! Flutter OpenGL embedder callbacks and raster-thread presentation ingress.

use super::*;

struct RenderAuditCallbackTimer<'a> {
    audit: Option<&'a Mutex<RenderDamageAudit>>,
    stage: RenderAuditStage,
    started_at: Option<Instant>,
}

impl<'a> RenderAuditCallbackTimer<'a> {
    fn new(audit: Option<&'a Mutex<RenderDamageAudit>>, stage: RenderAuditStage) -> Self {
        Self {
            audit,
            stage,
            started_at: audit.map(|_| Instant::now()),
        }
    }

    fn started_at(&self) -> Option<Instant> {
        self.started_at
    }
}

impl Drop for RenderAuditCallbackTimer<'_> {
    fn drop(&mut self) {
        if let (Some(audit), Some(started_at)) = (self.audit, self.started_at) {
            lock(audit).record_stage(self.stage, started_at.elapsed());
        }
    }
}

impl FlutterGlHandler {
    pub(super) fn prepare_source_with_gl(
        &self,
        texture_id: i64,
        source: ExternalTextureSource,
    ) -> Option<PreparedExternalTexture> {
        self.destroy_retired_external_bindings();
        // GLES reads it as the CPU returns: a buffer latched before its
        // producer finished it must be finished first (`ScanoutLatch`).
        if let ExternalTextureSource::Dmabuf {
            buffer_guard: Some(guard),
            ..
        } = &source
        {
            guard.wait_acquire();
        }
        let source_generation = source.generation();
        let feedback = source.feedback();
        let color = source.color();
        let Some(lease_permit) = self.external_texture_resource_budget.try_acquire() else {
            warn!(
                texture_id,
                limit = MAX_LIVE_EXTERNAL_TEXTURE_RESOURCES,
                "rejected Flutter external texture lease after resource limit"
            );
            return None;
        };
        let (width, height, name, external, lease, sampled_buffer) = match source {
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
                if width == 0 || height == 0 {
                    return None;
                }
                let owned_shm = buffer_guard
                    .as_ref()
                    .and_then(ExternalBufferGuard::owned_shm)
                    .cloned();
                let owned_native = buffer_guard
                    .as_ref()
                    .and_then(ExternalBufferGuard::owned_native)
                    .cloned();
                let cached = if owned_native.is_some() {
                    None
                } else if owned_shm.is_some() {
                    self.cached_shm_binding(texture_id, source_generation)
                } else {
                    self.cached_dmabuf_binding(texture_id, &dmabuf)
                };
                let binding = if let Some(binding) = cached {
                    binding
                } else {
                    let Some(binding_permit) = self.external_texture_resource_budget.try_acquire()
                    else {
                        warn!(
                            texture_id,
                            limit = MAX_LIVE_EXTERNAL_TEXTURE_RESOURCES,
                            "rejected dma-buf EGLImage after external texture resource limit"
                        );
                        return None;
                    };
                    let context = lock(&self.render_context);
                    // As smithay's GlesRenderer: a layout EGL cannot render
                    // to is sampled only as an external texture. So is YCbCr
                    // that it can render to (Adreno, linear NV12): a plain
                    // texture samples it without the conversion to RGB.
                    let external =
                        denial_stagecraft::plane_candidates::yuv(dmabuf.format().code)
                            || !context
                                .display()
                                .dmabuf_render_formats()
                                .contains(&dmabuf.format());
                    let target = if external {
                        gl::TEXTURE_EXTERNAL_OES
                    } else {
                        gl::TEXTURE_2D
                    };
                    // A YCbCr surface that names its matrix samples with it.
                    let matrix = color.as_deref().and_then(|color| color.ycbcr);
                    let display = context.display();
                    let image = match matrix.map_or_else(
                        || display.create_image_from_dmabuf(&dmabuf),
                        |matrix| create_ycbcr_image(display, &dmabuf, matrix),
                    ) {
                        Ok(image) => image,
                        Err(error) => {
                            if self.first_import_failure(texture_id) {
                                warn!(
                                    %error,
                                    texture_id,
                                    "could not import Wayland dma-buf for Flutter; \
                                     further failures of this texture are logged at debug"
                                );
                            } else {
                                debug!(%error, texture_id, "could not import Wayland dma-buf for Flutter");
                            }
                            return None;
                        }
                    };
                    drop(context);
                    let Ok(gl) = self.ensure_gl() else {
                        // SAFETY: `image` was created on `self.display` and has
                        // not escaped this call.
                        unsafe {
                            egl_ffi::egl::DestroyImageKHR(self.display.handle, image);
                        }
                        return None;
                    };
                    let mut name = 0;
                    if let Some(error) = self.take_gl_error() {
                        warn!(
                            error = format_args!("{error:#x}"),
                            texture_id, "discarded stale GLES error before dma-buf import"
                        );
                    }
                    // SAFETY: the Flutter render context is current on this callback thread.
                    unsafe {
                        (gl.gen_textures)(1, &mut name);
                        (gl.bind_texture)(target, name);
                        (gl.tex_parameter_i)(
                            target,
                            gl::TEXTURE_MIN_FILTER,
                            gl::LINEAR as i32,
                        );
                        (gl.tex_parameter_i)(
                            target,
                            gl::TEXTURE_MAG_FILTER,
                            gl::LINEAR as i32,
                        );
                        (gl.tex_parameter_i)(
                            target,
                            gl::TEXTURE_WRAP_S,
                            gl::CLAMP_TO_EDGE as i32,
                        );
                        (gl.tex_parameter_i)(
                            target,
                            gl::TEXTURE_WRAP_T,
                            gl::CLAMP_TO_EDGE as i32,
                        );
                        (gl.image_target_texture)(target, image.cast());
                    }
                    let gl_error = self.take_gl_error();
                    if name == 0 || gl_error.is_some() {
                        // SAFETY: the texture, when allocated, belongs to the
                        // current render context and has not escaped this call.
                        unsafe {
                            if name != 0 {
                                (gl.delete_textures)(1, &name);
                            }
                        }
                        // SAFETY: the image was created on this EGL display and
                        // has not been installed in a cache entry.
                        unsafe {
                            egl_ffi::egl::DestroyImageKHR(self.display.handle, image);
                        }
                        if let Some(error) = gl_error {
                            if self.first_import_failure(texture_id) {
                                warn!(
                                    error = format_args!("{error:#x}"),
                                    texture_id,
                                    "rejected Wayland dma-buf after GLES import failure; \
                                     further failures of this texture are logged at debug"
                                );
                            } else {
                                debug!(
                                    error = format_args!("{error:#x}"),
                                    texture_id,
                                    "rejected Wayland dma-buf after GLES import failure"
                                );
                            }
                        }
                        return None;
                    }
                    self.import_succeeded(texture_id);
                    if external {
                        static LOGGED: std::sync::Once = std::sync::Once::new();
                        LOGGED.call_once(|| {
                            info!(
                                texture_id,
                                format = ?dmabuf.format(),
                                "sampling client dma-bufs EGL imports only as external textures"
                            );
                        });
                    }
                    let binding = Arc::new(CachedTextureBinding {
                        binding: Some(ExternalTextureBinding {
                            dmabuf_image: Some(image as usize),
                            _owned_shm: owned_shm.clone(),
                            _owned_native: owned_native.clone(),
                            texture: name,
                            external,
                            _resource_permit: binding_permit,
                        }),
                        retirements: Arc::clone(&self.retired_external_bindings),
                    });
                    if owned_native.is_some() {
                        // Native output bindings are cached only by the merged
                        // image cache. Old revisions must retire promptly.
                    } else if owned_shm.is_some() {
                        self.cache_shm_binding(texture_id, source_generation, Arc::clone(&binding));
                    } else {
                        self.cache_dmabuf_binding(texture_id, &dmabuf, Arc::clone(&binding));
                    }
                    // An insertion can evict an inactive LRU entry. Its Drop
                    // only queued GL objects, and this callback owns a current
                    // render context, so reclaim them immediately.
                    self.destroy_retired_external_bindings();
                    binding
                };
                let name = binding.texture();
                if name == 0 {
                    return None;
                }
                let external = binding.external();
                let sampled_buffer = buffer_guard.clone();
                (
                    width,
                    height,
                    name,
                    external,
                    ExternalTextureLeaseResource::Dmabuf {
                        _binding: binding,
                        _buffer_guard: buffer_guard,
                        _resource_permit: lease_permit,
                    },
                    sampled_buffer,
                )
            }
            ExternalTextureSource::Shm(frame) => {
                let width = usize::try_from(frame.width).unwrap_or_default();
                let height = usize::try_from(frame.height).unwrap_or_default();
                if width == 0 || height == 0 {
                    return None;
                }
                let Ok(width_i32) = i32::try_from(frame.width) else {
                    return None;
                };
                let Ok(height_i32) = i32::try_from(frame.height) else {
                    return None;
                };
                let binding = if let Some(binding) =
                    self.cached_shm_binding(texture_id, frame.revision)
                {
                    binding
                } else {
                    let Some(binding_permit) = self.external_texture_resource_budget.try_acquire()
                    else {
                        warn!(
                            texture_id,
                            limit = MAX_LIVE_EXTERNAL_TEXTURE_RESOURCES,
                            "rejected SHM upload after external texture resource limit"
                        );
                        return None;
                    };
                    let Ok(gl) = self.ensure_gl() else {
                        return None;
                    };
                    let mut name = 0;
                    if let Some(error) = self.take_gl_error() {
                        warn!(
                            error = format_args!("{error:#x}"),
                            texture_id, "discarded stale GLES error before SHM upload"
                        );
                    }
                    // SHM snapshots are tightly packed RGBA8, so the default
                    // four-byte unpack alignment is valid for every row.
                    // SAFETY: Flutter invokes this callback with the render
                    // context current; `frame.pixels()` contains the complete
                    // validated width-by-height RGBA payload.
                    unsafe {
                        (gl.gen_textures)(1, &mut name);
                        (gl.bind_texture)(gl::TEXTURE_2D, name);
                        (gl.tex_parameter_i)(
                            gl::TEXTURE_2D,
                            gl::TEXTURE_MIN_FILTER,
                            gl::LINEAR as i32,
                        );
                        (gl.tex_parameter_i)(
                            gl::TEXTURE_2D,
                            gl::TEXTURE_MAG_FILTER,
                            gl::LINEAR as i32,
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
                        (gl.tex_image_2d)(
                            gl::TEXTURE_2D,
                            0,
                            gl::RGBA as i32,
                            width_i32,
                            height_i32,
                            0,
                            gl::RGBA,
                            gl::UNSIGNED_BYTE,
                            frame.pixels().as_ptr().cast(),
                        );
                    }
                    let gl_error = self.take_gl_error();
                    if name == 0 || gl_error.is_some() {
                        // SAFETY: the texture, when allocated, belongs to the
                        // current render context and has not escaped this call.
                        unsafe {
                            if name != 0 {
                                (gl.delete_textures)(1, &name);
                            }
                        }
                        if let Some(error) = gl_error {
                            warn!(
                                error = format_args!("{error:#x}"),
                                texture_id,
                                "rejected Wayland SHM texture after GLES upload failure"
                            );
                        }
                        return None;
                    }
                    let revision = frame.revision;
                    let binding = Arc::new(CachedTextureBinding {
                        binding: Some(ExternalTextureBinding {
                            dmabuf_image: None,
                            _owned_shm: None,
                            _owned_native: None,
                            texture: name,
                            external: false,
                            _resource_permit: binding_permit,
                        }),
                        retirements: Arc::clone(&self.retired_external_bindings),
                    });
                    self.cache_shm_binding(texture_id, revision, Arc::clone(&binding));
                    self.destroy_retired_external_bindings();
                    binding
                };
                let name = binding.texture();
                if name == 0 {
                    return None;
                }
                (
                    width,
                    height,
                    name,
                    false,
                    ExternalTextureLeaseResource::Shm {
                        _binding: binding,
                        _resource_permit: lease_permit,
                    },
                    None,
                )
            }
        };
        if width == 0 || height == 0 {
            return None;
        }
        Some(PreparedExternalTexture {
            texture_id,
            source_generation,
            feedback,
            color,
            width,
            height,
            name,
            external,
            resource: lease,
            sampled_buffer,
            native_samples: Vec::new(),
        })
    }
}

impl FlutterGlHandler {
    /// Lazily binds the raster EGL context on the calling thread when a GLES
    /// fallback path (client conversion, scanout blit, retired GL binding
    /// cleanup, or GLES fencing) actually needs it.
    pub(super) fn ensure_render_context_current(&self) -> bool {
        lock(&self.render_context).make_current() && self.ensure_gl().is_ok()
    }

    /// Fences the raster context's work for this present. On failure the
    /// frame's samples are finished and released and the runtime is told.
    fn present_gles_fence(&self) -> Option<OwnedFd> {
        let mut context = lock(&self.render_context);
        if !context.make_current() {
            drop(context);
            let reason = "could not bind raster EGL context for Flutter native fence".to_owned();
            error!("{reason}");
            self.gles_finish();
            let sampled = self.seal_sampled_buffers();
            let _ = self.publish_sampled_buffer_release(None, sampled);
            let _ = self.events.send(RuntimeEvent::FatalRender {
                generation: self.generation,
                reason,
            });
            return None;
        }
        let gl = match self.ensure_gl() {
            Ok(gl) => gl,
            Err(error) => {
                drop(context);
                let reason = format!("could not load GLES procs for Flutter native fence: {error}");
                error!("{reason}");
                self.gles_finish();
                let sampled = self.seal_sampled_buffers();
                let _ = self.publish_sampled_buffer_release(None, sampled);
                let _ = self.events.send(RuntimeEvent::FatalRender {
                    generation: self.generation,
                    reason,
                });
                return None;
            }
        };
        // The fence also follows the composer's submissions.
        self.gles_catch_up_on(context.display());
        let created_fence = {
            let _stage = RenderAuditCallbackTimer::new(
                self.render_audit.as_ref(),
                RenderAuditStage::PresentFenceCreate,
            );
            EGLFence::create(context.display())
        };
        let fence = match created_fence {
            Ok(fence) => {
                // The fence follows Flutter's render commands. Flushing
                // publishes the native sync_file without waiting for GPU
                // completion on the raster thread.
                // SAFETY: present runs with the raster context current.
                {
                    let _stage = RenderAuditCallbackTimer::new(
                        self.render_audit.as_ref(),
                        RenderAuditStage::PresentFlush,
                    );
                    // SAFETY: present owns the current raster GLES context.
                    unsafe { (gl.flush)() };
                }
                let exported_fence = {
                    let _stage = RenderAuditCallbackTimer::new(
                        self.render_audit.as_ref(),
                        RenderAuditStage::PresentFenceExport,
                    );
                    fence.export()
                };
                match exported_fence {
                    Ok(fence) => Some(fence),
                    Err(error) => {
                        let reason =
                            format!("could not export the required Flutter native fence: {error}");
                        error!(%error, "required Flutter native fence export failed");
                        // Complete outstanding sampling only so teardown
                        // can release imported client buffers safely. This
                        // frame is not published as an unfenced fallback.
                        self.gles_finish();
                        let sampled = self.seal_sampled_buffers();
                        let _ = self.publish_sampled_buffer_release(None, sampled);
                        let _ = self.events.send(RuntimeEvent::FatalRender {
                            generation: self.generation,
                            reason,
                        });
                        return None;
                    }
                }
            }
            Err(error) => {
                let reason = format!("could not create the required Flutter native fence: {error}");
                error!(%error, "required Flutter native fence creation failed");
                // Complete outstanding sampling only so teardown can
                // release imported client buffers safely. This frame is
                // not published as an unfenced fallback.
                self.gles_finish();
                let sampled = self.seal_sampled_buffers();
                let _ = self.publish_sampled_buffer_release(None, sampled);
                let _ = self.events.send(RuntimeEvent::FatalRender {
                    generation: self.generation,
                    reason,
                });
                return None;
            }
        };
        fence
    }
}

impl OpenGlHandler for FlutterGlHandler {
    fn make_current(&self) -> bool {
        if self.shutdown_started.load(Ordering::Acquire) {
            return false;
        }
        let _audit_timer = RenderAuditCallbackTimer::new(
            self.render_audit.as_ref(),
            RenderAuditStage::ContextMakeCurrent,
        );
        // Under Stagecraft Vulkan (`FlutterRendererType_kVulkan`), Impeller
        // Vulkan never calls OpenGL on the raster thread; `denial_begin_frame`
        // only marks the start of a raster pass. Defer binding `render_context`
        // until an actual GLES fallback path (conversion, scanout blit, or
        // GLES fencing) runs, so pure-Vulkan frames issue zero EGL calls.
        let current = if self.scene_composer.is_some() {
            true
        } else {
            lock(&self.render_context).make_current()
        };
        if current {
            self.collect_gpu_timings();
        }
        if current && self.begin_raster_frame() {
            if let Some(audit) = &self.render_audit {
                lock(audit).record_raster_start(Instant::now());
            }
            debug_assert!(lock(&self.sampled_buffer_release_fence).is_none());
            lock(&self.raster_sampled_feedback).clear();
            lock(&self.broker).begin_transaction();
        }
        current
    }

    fn clear_current(&self) -> bool {
        let mut render_context = lock(&self.render_context);
        if render_context.is_current() {
            return render_context.clear_current();
        }
        drop(render_context);

        let mut resource_context = lock(&self.resource_context);
        if resource_context.is_current() {
            return resource_context.clear_current();
        }

        // Flutter may pair clear_current with a failed make-current callback.
        // In that case this thread owns neither Denial context and there is
        // nothing to release.
        true
    }

    fn make_resource_current(&self) -> bool {
        if self.shutdown_started.load(Ordering::Acquire) {
            return false;
        }
        lock(&self.resource_context).make_current()
    }

    fn begin_shutdown(&self) {
        self.shutdown_started.store(true, Ordering::Release);
    }

    fn shutdown_on_render_thread(&self) -> bool {
        self.destroy_targets()
    }

    fn scene_composer_enabled(&self) -> bool {
        self.scene_composer.is_some()
    }

    fn scene_changed(&self, view_id: i64, changed: bool) {
        self.record_scene_change(view_id, changed);
    }

    fn scene_begin(&self, view_id: i64) -> u64 {
        self.composer_begin(view_id)
    }

    fn scene_acquire_writer(
        &self,
        _ticket: u64,
        width: u32,
        height: u32,
    ) -> Option<denial_flutter_engine::scene::SliceWriter> {
        // The engine renders the shell with GLES only without the composer,
        // and then into its own targets.
        let _ = (width, height);
        None
    }

    fn scene_acquire_writer_vk(
        &self,
        _ticket: u64,
        width: u32,
        height: u32,
    ) -> Option<denial_flutter_engine::scene::SliceWriterVk> {
        self.scene_composer
            .as_ref()?
            .acquire_writer_vk(width, height)
    }

    fn scene_resolve_texture_vk(
        &self,
        ticket: u64,
        texture_id: i64,
    ) -> Option<denial_flutter_engine::scene::TextureImageVk> {
        self.composer_resolve_texture_vk(ticket, texture_id)
    }

    fn scene_lend_textures_vk(&self, ticket: u64) -> bool {
        self.composer_lend_textures_vk(ticket)
    }

    fn scene_return_textures_vk(&self, ticket: u64) {
        self.composer_return_textures_vk(ticket);
    }

    fn scene_lends_textures(&self) -> bool {
        self.composer_lends_textures()
    }

    fn vulkan_renderer(&self) -> Option<denial_flutter_engine::VulkanRenderer> {
        use ash::vk::Handle;
        let device = self.scene_composer.as_ref()?.shell_device();
        Some(denial_flutter_engine::VulkanRenderer {
            version: device.version,
            instance: device.instance.as_raw() as *mut c_void,
            physical_device: device.physical.as_raw() as *mut c_void,
            device: device.device.as_raw() as *mut c_void,
            queue_family_index: device.family,
            queue: device.queue.as_raw() as *mut c_void,
            instance_extensions: device.instance_extensions,
            device_extensions: device.device_extensions,
        })
    }

    fn resolve_vulkan_proc(&self, instance: *mut c_void, name: &CStr) -> *mut c_void {
        use ash::vk::Handle;
        // SAFETY: the engine resolves on the instance it was given, or null
        // for global commands, with a NUL-terminated name.
        let function = unsafe {
            super::stagecraft::shell_instance_proc(
                ash::vk::Instance::from_raw(instance as u64),
                name.as_ptr(),
            )
        };
        function.map_or(std::ptr::null_mut(), |function| function as *mut c_void)
    }

    fn scene_stage(&self, scene: denial_flutter_engine::scene::SceneSource<'_>) -> bool {
        self.composer_stage(scene)
    }

    fn scene_drop_engine_ref(&self, key: denial_flutter_engine::scene::SliceKey) {
        self.composer_drop_engine_ref(key);
    }

    fn scene_cancel(&self, ticket: u64) {
        self.composer_cancel(ticket);
    }

    fn scene_prepare_gles_read(&self, _view_id: i64) -> bool {
        self.composer_prepare_gles_read()
    }

    fn scene_pin_backdrop(&self, ticket: u64, token: i64) -> bool {
        self.scene_composer
            .as_ref()
            .is_some_and(|composer| composer.pin_backdrop(ticket, token))
    }

    fn raster_idle(&self) {
        let audit_timer = RenderAuditCallbackTimer::new(
            self.render_audit.as_ref(),
            RenderAuditStage::RasterIdleCallback,
        );
        if let (Some(audit), Some(started_at)) = (&self.render_audit, audit_timer.started_at()) {
            lock(audit).record_raster_idle(started_at);
        }
        // The host posts this sentinel behind Flutter's current render work.
        // If present() already sealed the transaction this is idempotent; if
        // the transaction had no present callback it supplies the missing
        // REQUESTED/RASTERIZING -> IDLE transition.
        //
        // A view's root present runs in the same raster task as its
        // present_view, so a handoff or Rendering target left at this point
        // was abandoned. Keeping either would block every later frame.
        let stale_handoff = lock(&self.pending_output_presentation).take();
        let (ready, abandoned, completed_in_transaction) = {
            let mut broker = lock(&self.broker);
            let ready = broker.finish_transaction();
            let abandoned = broker.retire_abandoned_renders();
            let completed = broker.completed_in_transaction();
            (ready, abandoned, completed)
        };
        if stale_handoff.is_some() || abandoned != 0 {
            error!(
                view_id = ?stale_handoff.map(|handoff| handoff.view_id),
                abandoned,
                "Flutter raster task ended without presenting its output"
            );
            self.notify_frame_ready();
        }
        lock(&self.raster_sampled_feedback).clear();
        // A view's root present takes its staged frame in this task. Abandon
        // any unpresented staged frame before reaping so its retired slices
        // and conversion targets can be reclaimed immediately.
        if let Some(composer) = &self.scene_composer {
            composer.abandon_staged();
        }
        // Retired composer storage goes back even when no frame presented.
        // Pure-Vulkan slice and frame reaping needs no EGL context; GLES
        // conversion cleanup runs only when the raster context is current.
        let context_current = lock(&self.render_context).is_current();
        if context_current {
            self.composer_reap();
        } else {
            self.composer_reap_vulkan();
        }
        // Client buffers GLES read for the composer go back behind a fence
        // of their own, whether or not a frame presented.
        self.composer_release_converted_reads();
        let previous = self.finish_producer_frame();
        if !ready.is_empty() {
            let sampled = self.seal_sampled_buffers();
            if let Some(audit) = &self.render_audit {
                lock(audit).record_sampled_textures(sampled.as_ref());
            }
            let release_fence = lock(&self.sampled_buffer_release_fence).take();
            self.publish_sampled_buffer_release(release_fence, sampled);
            self.publish_ready_frames(ready);
        } else {
            lock(&self.sampled_buffer_release_fence).take();
            if !completed_in_transaction
                && let Some(audit) = &self.render_audit
            {
                lock(audit).record_empty_transaction();
            }
            if matches!(
                previous,
                FlutterProducerState::Requested | FlutterProducerState::Rasterizing
            ) {
                self.rearm_abandoned_samples();
            }
            let batch = self.seal_sampled_buffers();
            if batch.is_some() {
                // Any sampled buffers still unsealed here came from an
                // abandoned view without an exportable fence.
                self.gles_finish();
                self.publish_sampled_buffer_release(None, batch);
            }
        }
    }

    fn surface_transformation(&self) -> sys::FlutterTransformation {
        // The legacy root surface is never presented. Denial's engine applies
        // the OpenGL Y inversion independently while preparing each physical
        // render view, using that target's native height.
        sys::FlutterTransformation {
            scaleX: 1.0,
            skewX: 0.0,
            transX: 0.0,
            skewY: 0.0,
            scaleY: 1.0,
            transY: 0.0,
            pers0: 0.0,
            pers1: 0.0,
            pers2: 1.0,
        }
    }

    fn framebuffer(&self, width: u32, height: u32) -> u32 {
        debug!(
            width,
            height, "ignored legacy Flutter root-surface FBO request"
        );
        0
    }

    fn create_backing_store(&self, request: BackingStoreRequest) -> Option<CompositorBackingStore> {
        let _audit_timer = RenderAuditCallbackTimer::new(
            self.render_audit.as_ref(),
            RenderAuditStage::BackingStore,
        );
        let (Ok(width), Ok(height)) = (u32::try_from(request.width), u32::try_from(request.height))
        else {
            error!(
                render_view_id = request.view_id,
                width = request.width,
                height = request.height,
                reason = "invalid_dimensions",
                "could not acquire Flutter embedder backing store"
            );
            return None;
        };
        let size = PixelSize::new(width, height);
        let (acquisition, transaction) = {
            let mut broker = lock(&self.broker);
            let acquisition = broker.acquire(request.view_id, size);
            (acquisition, broker.transaction)
        };
        let framebuffer = match acquisition {
            Ok(framebuffer) => framebuffer,
            Err(blocked) => {
                if let Some(audit) = &self.render_audit {
                    lock(audit).record_target_blocked(blocked);
                }
                error!(
                    render_view_id = request.view_id,
                    width = size.width,
                    height = size.height,
                    transaction,
                    reason = ?blocked,
                    "could not acquire Flutter embedder backing store"
                );
                // Every independently clocked output can temporarily retain a
                // scanning generation, an atomic submission awaiting page flip,
                // and a newer ready generation. Exhaustion remains ordinary
                // producer backpressure if a supported topology reaches its
                // bounded worst case. Flutter accepts FBO 0 as a skipped frame;
                // present() completes that no-op successfully so it returns to
                // AwaitVSync instead of entering a retry storm that could starve
                // the page flip which frees the next target.
                return None;
            }
        };
        if self.scene_composer.is_none() {
            // Leave the selected FBO current as required by the embedder OpenGL
            // contract. Denial's versioned engine stack queries the attached
            // level-zero texture and wraps it as borrowed storage; Skia owns the
            // stencil and dynamic-MSAA resources used to render into it. Under
            // Vulkan (`scene_composer.is_some()`), Flutter renders via
            // `DenialDescribedRenderTarget` and never touches the GLES FBO.
            let gl = self
                .loaded_gl()
                .expect("pure-GLES mode loaded GlApi at startup");
            // SAFETY: Flutter calls this with the render context current.
            unsafe {
                (gl.bind_framebuffer)(gl::FRAMEBUFFER, framebuffer);
                (gl.viewport)(0, 0, size.width as i32, size.height as i32);
            }
            if let Some(gpu_timing) = &self.gpu_timing {
                lock(gpu_timing).begin(framebuffer);
            }
        }
        let format = self
            .target_info(framebuffer)
            .map_or(gl::RGBA8, |target| target.gl_format);
        Some(CompositorBackingStore {
            framebuffer,
            format,
            // The pool owns the target. This identity makes a malformed or
            // cross-view present observable without allocating a callback
            // baton for every raster pass.
            user_data: framebuffer as usize,
        })
    }

    fn collect_backing_store(&self, backing_store: CompositorBackingStore) -> bool {
        // Flutter returns only its temporary render-target borrow. The native
        // target stays in OutputBufferBroker and is recycled after KMS ownership is
        // released, not when the engine destroys its wrapper.
        backing_store.user_data == backing_store.framebuffer as usize
            && self.target_info(backing_store.framebuffer).is_some()
    }

    fn present_view(&self, view: PresentView<'_>) -> bool {
        let Some(target) = self.target_info.iter().find(|target| {
            target.render_view_id.get() == view.view_id
                && target.render_framebuffer == view.backing_store.framebuffer
        }) else {
            error!(
                view_id = view.view_id,
                framebuffer = view.backing_store.framebuffer,
                "Flutter compositor presented an unknown output backing store"
            );
            return false;
        };
        if view.backing_store.user_data != view.backing_store.framebuffer as usize
            || view.offset_x != 0.0
            || view.offset_y != 0.0
            || view.width != f64::from(target.size.width)
            || view.height != f64::from(target.size.height)
            || !lock(&self.broker).validate_backing_store(
                view.view_id,
                view.backing_store.framebuffer,
                target.size,
            )
        {
            error!(
                view_id = view.view_id,
                framebuffer = view.backing_store.framebuffer,
                offset_x = view.offset_x,
                offset_y = view.offset_y,
                width = view.width,
                height = view.height,
                expected_width = target.size.width,
                expected_height = target.size.height,
                output_id = target.output_id.0,
                configuration_generation = target.configuration_generation,
                buffer_index = target.buffer_index,
                "Flutter compositor presented an invalid physical-output layer"
            );
            return false;
        }
        let mut pending = lock(&self.pending_output_presentation);
        if pending.is_some() {
            error!(view_id = view.view_id, "nested Flutter output presentation");
            return false;
        }
        *pending = Some(PendingOutputPresentation {
            view_id: view.view_id,
            framebuffer: view.backing_store.framebuffer,
            presentation_time_nanos: view.presentation_time_nanos,
        });
        // The external-view callback identifies the physical backing store.
        // Exact frame and buffer damage arrive immediately afterwards through
        // the root SurfaceFrame's standard present-with-info callback.
        true
    }

    fn present(&self, frame: PresentFrame<'_>) -> bool {
        let Some(pending) = lock(&self.pending_output_presentation).take() else {
            if frame.framebuffer == 0 {
                // A raster task with no compositor layer still submits its
                // otherwise unused root SurfaceFrame. A frame the composer
                // did not draw ends here too: what earlier attempts left to
                // the composer is released, or retries would pile it up.
                if lock(&self.render_context).is_current() {
                    self.composer_reap();
                } else {
                    self.composer_reap_vulkan();
                }
                return true;
            }
            error!(
                framebuffer = frame.framebuffer,
                "legacy Flutter surface attempted to bypass output compositor"
            );
            return false;
        };
        if frame.framebuffer != 0 {
            error!(
                view_id = pending.view_id,
                framebuffer = frame.framebuffer,
                "Flutter output damage bypassed the root presentation handoff"
            );
            return false;
        }
        let view_id = pending.view_id;
        let framebuffer = pending.framebuffer;
        let target_info = self.target_info(framebuffer);
        let has_transfer = target_info.is_some_and(|target| target.has_transfer);
        // A turning output's frames repaint whole: what the turn draws over
        // them covers every pixel.
        let rotation = match target_info {
            Some(target) if self.rotating.load(Ordering::Acquire) => {
                let frame_time = match pending.presentation_time_nanos {
                    0 => crate::presentation_clock::monotonic_now()
                        .map_or(0, |now| now.as_nanos() as u64),
                    time => time,
                };
                self.rotation_frame(view_id, frame_time)
                    .map(|rotation| (rotation, target.size))
            }
            _ => None,
        };
        let whole;
        let frame = match &rotation {
            Some((_, size)) => {
                whole = [sys::FlutterRect {
                    left: 0.0,
                    top: 0.0,
                    right: f64::from(size.width),
                    bottom: f64::from(size.height),
                }];
                PresentFrame {
                    framebuffer: frame.framebuffer,
                    frame_damage: &whole,
                    buffer_damage: &whole,
                }
            }
            None => frame,
        };
        let _audit_timer = RenderAuditCallbackTimer::new(
            self.render_audit.as_ref(),
            RenderAuditStage::PresentCallback,
        );
        self.begin_present();
        let mut skipped_noop = false;
        let presented = (|| {
            // Surface removal and cache eviction can happen on the platform
            // thread, where issuing GL/EGL destruction calls is forbidden. A
            // raster present owns the render context, so reclaim those queued
            // resources even when no further external texture is populated.
            {
                let _stage = RenderAuditCallbackTimer::new(
                    self.render_audit.as_ref(),
                    RenderAuditStage::PresentRetire,
                );
                if self
                    .retired_external_bindings
                    .pending
                    .load(Ordering::Relaxed)
                    && self.ensure_render_context_current()
                {
                    self.destroy_retired_external_bindings();
                }
                if lock(&self.render_context).is_current() {
                    self.composer_reap();
                } else {
                    self.composer_reap_vulkan();
                }
            }
            // A staged scene is drawn by Vulkan; the engine rendered nothing
            // into this buffer.
            // Some(None): composed, and already complete.
            let mut added_damage = None;
            let mut direct = None;
            let mut composed = match self.composer_take_staged(view_id) {
                Some(staged) => {
                    let must_present = rotation.is_some()
                        || lock(&self.broker).request_must_present(view_id, framebuffer)
                        || !lock(&self.raster_sampled_buffers).is_empty()
                        || !lock(&self.raster_sampled_feedback).is_empty();
                    match self.composer_submit(
                        staged,
                        framebuffer,
                        super::stagecraft::FrameDamage {
                            frame: frame.frame_damage,
                            buffer: frame.buffer_damage,
                        },
                        must_present,
                    ) {
                        Ok(super::scene_composer::ComposerSubmit::Unchanged) => {
                            let Some((output_id, dirty_serial)) =
                                lock(&self.broker).complete_noop(view_id, framebuffer)
                            else {
                                error!(
                                    view_id,
                                    framebuffer,
                                    "Flutter presented an unchanged output FBO that was not rendering"
                                );
                                return false;
                            };
                            lock(&self.completed_noop_renders).push((output_id, dirty_serial));
                            self.notify_frame_ready();
                            skipped_noop = true;
                            return true;
                        }
                        Ok(super::scene_composer::ComposerSubmit::Submitted(
                            submitted,
                            frame_direct,
                        )) => {
                            added_damage = submitted.added;
                            direct = frame_direct;
                            Some(submitted.completion)
                        }
                        Err(()) => return false,
                    }
                }
                None => {
                    self.composer_gles_presented(view_id);
                    None
                }
            };
            // The turn draws over the frame; the renderer that holds its
            // snapshot draws it. After a composer draw its completion is the
            // frame's; after a GLES draw, GLES fences the frame.
            let mut gles_after = false;
            if let Some((rotation, size)) = &rotation
                && rotation.draws()
                && direct.is_none()
                && let Some(completion) = self.draw_rotation(
                    view_id,
                    framebuffer,
                    *size,
                    rotation,
                    composed.is_some(),
                    &mut gles_after,
                )
            {
                composed = Some(completion);
            }
            // What the composer changed beyond the engine's damage joins
            // the frame's: the scanout copy and the other buffers take it.
            let frame_damage;
            let buffer_damage;
            let frame = match added_damage {
                Some(rect) => {
                    frame_damage = [frame.frame_damage, &[rect]].concat();
                    buffer_damage = [frame.buffer_damage, &[rect]].concat();
                    PresentFrame {
                        framebuffer: frame.framebuffer,
                        frame_damage: &frame_damage,
                        buffer_damage: &buffer_damage,
                    }
                }
                None => frame,
            };
            if composed.is_none()
                && self.scene_composer.is_none()
                && let Some(gpu_timing) = &self.gpu_timing
            {
                let _stage = RenderAuditCallbackTimer::new(
                    self.render_audit.as_ref(),
                    RenderAuditStage::PresentGpuMarkers,
                );
                lock(gpu_timing).mark_flutter_complete(framebuffer);
            }
            let needs_blit = target_info.is_some_and(|target| target.needs_blit);
            if direct.is_some() && (needs_blit || has_transfer) {
                // The display reads a copy of this buffer, which a direct
                // frame drew only in part: never again this session.
                denial_stagecraft::plane_candidates::disable("output buffer copied for scanout");
                self.composer_wait_idle();
                let sampled = self.seal_sampled_buffers();
                self.gles_finish();
                let _ = self.publish_sampled_buffer_release(None, sampled);
                return false;
            }
            // GLES already waits for the submission (composer_submit), so the
            // copy to scanout reads what Vulkan drew. `scanout_area` is only
            // needed for a scanout copy or cross-GPU transfer.
            let scanout_area = if needs_blit || has_transfer {
                let area = {
                    let _stage = RenderAuditCallbackTimer::new(
                        self.render_audit.as_ref(),
                        RenderAuditStage::PresentBlit,
                    );
                    if needs_blit && !self.ensure_render_context_current() {
                        None
                    } else {
                        self.blit_to_scanout(framebuffer, frame.buffer_damage)
                    }
                };
                let Some(area) = area else {
                    // Vulkan may still read what this transaction sampled.
                    self.composer_wait_idle();
                    if self.scene_composer.is_none()
                        && let Some(gpu_timing) = &self.gpu_timing
                    {
                        let _stage = RenderAuditCallbackTimer::new(
                            self.render_audit.as_ref(),
                            RenderAuditStage::PresentGpuMarkers,
                        );
                        lock(gpu_timing).finish(framebuffer);
                    }
                    let sampled = self.seal_sampled_buffers();
                    // A failed copy cannot produce a KMS fence. Finish Flutter's
                    // sampling before releasing client buffers, then let the next
                    // acquisition invalidate and recycle this rendering slot.
                    self.gles_finish();
                    let _ = self.publish_sampled_buffer_release(None, sampled);
                    return false;
                };
                area
            } else {
                None
            };
            let used_composer = composed.is_some();
            if !used_composer
                && self.scene_composer.is_none()
                && let Some(gpu_timing) = &self.gpu_timing
            {
                let _stage = RenderAuditCallbackTimer::new(
                    self.render_audit.as_ref(),
                    RenderAuditStage::PresentGpuMarkers,
                );
                lock(gpu_timing).finish(framebuffer);
            }
            let fence = match composed {
                // Without a copy, Vulkan's completion is the frame's fence.
                Some(Some(completion)) if !needs_blit && !gles_after => Some(completion),
                // Direct-scanout undrawn frame or already-completed Vulkan
                // submission without a scanout copy or cross-GPU transfer:
                // nothing on GLES to flush or fence.
                Some(None) if !needs_blit && !has_transfer && !gles_after => None,
                _ => match self.present_gles_fence() {
                    Some(fence) => {
                        self.composer_gles_fenced(&fence);
                        Some(fence)
                    }
                    None => {
                        self.composer_wait_idle();
                        return false;
                    }
                },
            };
            let _publish_stage = RenderAuditCallbackTimer::new(
                self.render_audit.as_ref(),
                RenderAuditStage::PresentPublish,
            );
            if let Some(fence) = fence.as_ref()
                && let Err(error) = self
                    .gpu_deadline_hints
                    .set(fence.as_fd(), pending.presentation_time_nanos)
            {
                // This is an optional scheduling hint. Its failure never
                // changes fence ownership or blocks normal presentation.
                debug!(%error, "GPU presentation deadline hints unavailable");
            }
            if let Some(audit) = &self.render_audit {
                lock(audit).record_present(
                    view_id,
                    target_info.map_or(self.desktop_size, |target| target.size),
                    frame.frame_damage,
                    frame.buffer_damage,
                );
            }
            let has_sampled_buffers = !lock(&self.raster_sampled_buffers).is_empty();
            if has_sampled_buffers {
                let release_fence = match fence.as_ref() {
                    Some(fence) => match fence.as_fd().try_clone_to_owned() {
                        Ok(fence) => Some(fence),
                        Err(error) => {
                            warn!(%error, "could not duplicate Flutter render fence; using glFinish for sampled buffers");
                            self.gles_finish();
                            // The fence may be Vulkan's, which glFinish does not
                            // cover.
                            super::stagecraft::wait_completion(fence);
                            None
                        }
                    },
                    None => {
                        // Fence-less GLES output presentation is only reachable
                        // after a synchronous GL completion fallback; an already
                        // completed or direct-undrawn Vulkan frame needs no GL
                        // finish.
                        if !used_composer {
                            self.gles_finish();
                        }
                        None
                    }
                };
                *lock(&self.sampled_buffer_release_fence) = release_fence;
            }
            let rendered_at = self.render_audit.as_ref().map(|_| Instant::now());
            let sampled_feedback = std::mem::take(&mut *lock(&self.raster_sampled_feedback));
            if has_transfer
                && let Some(transfer) = self.transfers.get(&framebuffer)
            {
                let Some(source_fence) = fence else {
                    return false;
                };
                if !lock(&self.broker).begin_transfer(framebuffer) {
                    return false;
                }
                // Client surfaces were sampled only by Flutter, not by later
                // stages. Their release follows the source writer, while KMS
                // receives only the final destination writer's completion.
                if has_sampled_buffers {
                    let sampled = self.seal_sampled_buffers();
                    let source_release = lock(&self.sampled_buffer_release_fence).take();
                    self.publish_sampled_buffer_release(source_release, sampled);
                }
                let owner = lock(&self.completion_owner).clone();
                let frame_damage = frame.frame_damage.to_vec();
                let buffer_damage = frame.buffer_damage.to_vec();
                let submitted = transfer.submit(source_fence, scanout_area, Box::new(move |completion| {
                    let Some(handler) = owner.upgrade() else { return; };
                    if handler.shutdown_started.load(Ordering::Acquire) { return; }
                    match completion {
                        Ok(final_fence) => {
                            let mut broker = lock(&handler.broker);
                            let completion = FrameCompletion {
                                fence: Some(final_fence),
                                rendered_at,
                                feedback: sampled_feedback,
                                direct: None,
                            };
                            if !broker.mark_ready_with_feedback(view_id, framebuffer,
                                &frame_damage, &buffer_damage, completion) {
                                drop(broker);
                                let _ = handler.events.send(RuntimeEvent::FatalRender {
                                    generation: handler.generation,
                                    reason: "cross-GPU completion did not match its pinned source slot".into(),
                                });
                                return;
                            }
                            let ready = broker.finish_transfer(framebuffer);
                            drop(broker);
                            if let Some(audit) = &handler.render_audit {
                                lock(audit).record_output_ready(Instant::now());
                            }
                            handler.publish_ready_frames(ready);
                        }
                        Err(reason) => {
                            // Completion uncertainty is terminal: keep the slot
                            // Transferring and preserve its leases for diagnosis.
                            error!(framebuffer, %reason, "cross-GPU presentation transfer failed");
                            let _ = handler.events.send(RuntimeEvent::FatalRender {
                                generation: handler.generation, reason,
                            });
                        }
                    }
                }));
                if let Err(error) = submitted {
                    let _ = self.events.send(RuntimeEvent::FatalRender {
                        generation: self.generation,
                        reason: format!("could not submit cross-GPU transfer: {error}"),
                    });
                    return false;
                }
                return true;
            }
            let ready = {
                let mut broker = lock(&self.broker);
                if !broker.mark_ready_with_feedback(
                    view_id,
                    framebuffer,
                    frame.frame_damage,
                    frame.buffer_damage,
                    FrameCompletion {
                        fence,
                        rendered_at,
                        feedback: sampled_feedback,
                        direct,
                    },
                ) {
                    error!(
                        view_id,
                        framebuffer, "Flutter presented an output FBO that was not rendering"
                    );
                    return false;
                }
                broker.finish_framebuffer(framebuffer)
            };
            if has_sampled_buffers {
                let sampled = self.seal_sampled_buffers();
                if let Some(audit) = &self.render_audit {
                    lock(audit).record_sampled_textures(sampled.as_ref());
                }
                let release_fence = lock(&self.sampled_buffer_release_fence).take();
                self.publish_sampled_buffer_release(release_fence, sampled);
            } else if let Some(audit) = &self.render_audit {
                lock(audit).record_sampled_textures(None);
            }
            self.publish_ready_frames(ready);
            true
        })();
        if !presented {
            // Whatever the composer drew never reached the screen: the
            // view's next frame redraws and reports everything.
            self.composer_frame_lost(view_id);
        }
        if presented
            && !skipped_noop
            && !has_transfer
            && let Some(audit) = &self.render_audit
        {
            lock(audit).record_output_ready(Instant::now());
        }
        presented
    }

    fn populate_existing_damage(&self, framebuffer: isize, damage: &mut Vec<sys::FlutterRect>) {
        let _audit_timer = RenderAuditCallbackTimer::new(
            self.render_audit.as_ref(),
            RenderAuditStage::ExistingDamage,
        );
        if framebuffer == 0 {
            return;
        }
        if !lock(&self.broker).populate_existing_damage(framebuffer, damage) {
            // Flutter should only ask about an FBO returned by framebuffer().
            // Unknown IDs still degrade safely instead of declaring no damage.
            warn!(
                framebuffer,
                "Flutter requested damage for an unknown output FBO"
            );
            let size = u32::try_from(framebuffer)
                .ok()
                .and_then(|framebuffer| self.target_info(framebuffer))
                .map_or(self.desktop_size, |target| target.size);
            damage.push(sys::FlutterRect {
                left: 0.0,
                top: 0.0,
                right: f64::from(size.width),
                bottom: f64::from(size.height),
            });
        }
    }

    fn resolve_proc(&self, name: &CStr) -> *mut c_void {
        let Ok(name) = name.to_str() else {
            return ptr::null_mut();
        };
        // SAFETY: Flutter asks for procedures while one of our EGL contexts is
        // current on the calling engine thread.
        unsafe { get_proc_address(name).cast_mut() }
    }

    fn external_texture_callback_may_modify_gl(&self, texture_id: i64) -> bool {
        !self.prepare_external_texture_without_gl(texture_id)
    }

    fn external_texture_presentation(
        &self,
        texture_id: i64,
    ) -> Option<denial_flutter_engine::ExternalTexturePresentation> {
        if texture_id == crate::flutter_runtime::cursor_scene::TEXTURE {
            return self.cursor_image_placement();
        }
        if self.uses_native_window_texture(texture_id) {
            return self.native_window_presentation(texture_id);
        }
        let sources = lock(&self.external_texture_sources);
        let presentation = sources.get(&texture_id)?.presentation;
        (presentation.width > 0.0).then_some(presentation)
    }

    fn populate_external_texture(
        &self,
        texture_id: i64,
        _width: usize,
        _height: usize,
        texture: &mut sys::FlutterOpenGLTexture,
    ) -> bool {
        let _audit_timer = RenderAuditCallbackTimer::new(
            self.render_audit.as_ref(),
            RenderAuditStage::ExternalTexture,
        );
        let prepared = lock(&self.prepared_external_texture).take();
        let prepared = prepared.or_else(|| {
            if self.uses_native_window_texture(texture_id) {
                self.prepare_native_with_gl(texture_id)
            } else {
                self.prepare_source_with_gl(texture_id, self.current_external_texture(texture_id)?)
            }
        });
        let Some(prepared) = prepared else {
            return false;
        };
        if prepared.texture_id != texture_id {
            error!(
                texture_id,
                prepared_texture_id = prepared.texture_id,
                "external texture preflight did not match Flutter callback"
            );
            return false;
        }
        let prepared = self.grade_external_texture(prepared);
        let lease =
            self.lease_external_texture(texture_id, prepared.source_generation, prepared.resource);
        *texture = sys::FlutterOpenGLTexture {
            target: if prepared.external {
                gl::TEXTURE_EXTERNAL_OES
            } else {
                gl::TEXTURE_2D
            },
            name: prepared.name,
            format: gl::RGBA8,
            user_data: Box::into_raw(lease).cast(),
            destruction_callback: Some(retire_external_texture),
            width: prepared.width,
            height: prepared.height,
        };
        if let Some(buffer) = prepared.sampled_buffer {
            self.record_sampled_buffer(texture_id, prepared.source_generation, buffer);
        }
        self.record_sampled_feedback(prepared.feedback);
        self.mark_external_texture_sampled(texture_id, prepared.source_generation);
        self.finish_native_samples(prepared.native_samples);
        true
    }

    fn event(&self, event: EngineEvent) {
        if let EngineEvent::PlatformTask(task) = &event {
            let Some(permit) = self.platform_task_budget.try_acquire() else {
                error!(
                    runner = task.runner,
                    task = task.task,
                    limit = MAX_PENDING_PLATFORM_TASKS,
                    "dropped Flutter platform task after pending task limit"
                );
                self.report_queue_overflow("platform task");
                return;
            };
            if !self.platform_tasks.push(PendingPlatformTask {
                task: *task,
                permit,
            }) {
                return;
            }
            if self
                .events
                .send(RuntimeEvent::PlatformTasksReady {
                    generation: self.generation,
                })
                .is_err()
            {
                self.platform_tasks.discard_after_failed_wakeup();
            }
            return;
        }
        // AwaitVSync batons are one-shot obligations owned by the embedder.
        // Keep an independent record before handing the event to calloop so a
        // topology restart can fulfil batons that have not reached the main
        // thread yet. Flutter shutdown may otherwise race a blocked animator.
        if let EngineEvent::Vsync(baton) = &event {
            match lock(&self.pending_vsync_batons).register(*baton) {
                VsyncRegistration::Accepted => {}
                VsyncRegistration::Duplicate => {
                    warn!(baton, "ignored duplicate pending Flutter vsync baton");
                    return;
                }
                VsyncRegistration::AtCapacity => {
                    error!(
                        baton,
                        limit = MAX_PENDING_VSYNC_BATONS,
                        "dropped Flutter vsync request after pending baton limit"
                    );
                    self.report_queue_overflow("vsync baton");
                    return;
                }
            }
        }
        let _ = self.events.send(RuntimeEvent::Engine {
            generation: self.generation,
            event,
        });
    }

    fn log(&self, tag: &str, message: &str) {
        if tag.is_empty() {
            eprintln!("flutter: {message}");
        } else {
            eprintln!("flutter[{tag}]: {message}");
        }
        if !self.scan_vm_service_uri {
            return;
        }
        let Some(uri) = vm_service_uri_from_log(message) else {
            return;
        };
        let _ = self.events.send(RuntimeEvent::VmServiceUri {
            generation: self.generation,
            uri: uri.to_owned(),
        });
    }
}

impl FlutterGlHandler {
    /// The render audit's memory record: every texture and renderbuffer this
    /// handler allocated storage for. Imported buffers are counted, not
    /// sized: their storage belongs to the client or to the output pool.
    fn report_texture_memory(&self) {
        let (depth_stencils, depth_stencil_bytes, targets) = {
            let mut outputs = Vec::new();
            let mut bytes = 0u64;
            for target in self.target_info.iter() {
                if !outputs.contains(&target.output_id) {
                    outputs.push(target.output_id);
                    // DEPTH24_STENCIL8, one per output.
                    bytes += u64::from(target.size.width) * u64::from(target.size.height) * 4;
                }
            }
            (outputs.len(), bytes, self.target_info.len())
        };
        let (graded_windows, graded_textures, graded_bytes, graded_sizes, looks) = {
            let grades = lock(&self.window_grades);
            let mut textures = 0usize;
            let mut bytes = 0u64;
            let mut sizes = Vec::new();
            for graded in grades.graded.values() {
                let copies = 1 + graded.spares.len();
                let pixel = if graded.float { 8 } else { 4 };
                textures += copies;
                bytes += (graded.size.0 * graded.size.1 * pixel * copies) as u64;
                sizes.push(format!(
                    "{}x{}x{copies}{}",
                    graded.size.0,
                    graded.size.1,
                    if graded.float { "f" } else { "" }
                ));
            }
            (
                grades.graded.len(),
                textures,
                bytes,
                sizes.join(","),
                grades.looks.len(),
            )
        };
        let (uploaded_textures, uploaded_bytes) = {
            let cache = lock(&self.shm_texture_cache);
            cache
                .values()
                .fold((0usize, 0u64), |(count, bytes), binding| {
                    (count + 1, bytes + binding.uploaded_bytes())
                })
        };
        info!(
            target: "deniald::render_audit",
            source = "textures",
            output_targets = targets,
            depth_stencils,
            depth_stencil_bytes,
            graded_windows,
            graded_textures,
            graded_bytes,
            graded_sizes = %graded_sizes,
            looks,
            uploaded_textures,
            uploaded_bytes,
            "Compositor texture memory audit"
        );
    }

    fn collect_gpu_timings(&self) {
        if let Some(audit) = &self.render_audit
            && lock(audit).texture_report_due()
        {
            self.report_texture_memory();
        }
        let Some(gpu_timing) = &self.gpu_timing else {
            return;
        };
        if !lock(&self.render_context).is_current() {
            return;
        }
        let update = lock(gpu_timing).poll();
        if let Some(audit) = &self.render_audit {
            let completed = update
                .completed
                .into_iter()
                .map(|timing| (timing.flutter, timing.scanout_blit, timing.frame))
                .collect();
            lock(audit).record_gpu_timing(
                completed,
                update.disjoint,
                update.abandoned,
                update.pending,
            );
        }
    }
}

/// A dma-buf EGLImage as smithay's `create_image_from_dmabuf` makes it, with
/// EGL's YCbCr hints for `(coefficients, range)` in
/// `wp_color_representation_surface_v1` codes. Unknown coefficients keep
/// EGL's default matrix.
fn create_ycbcr_image(
    display: &smithay::backend::egl::EGLDisplay,
    dmabuf: &Dmabuf,
    (coefficients, range): (u32, u32),
) -> Result<egl_ffi::egl::types::EGLImage, smithay::backend::egl::Error> {
    use egl_ffi::egl;
    use smithay::backend::allocator::Buffer;
    use std::os::fd::AsRawFd;
    let format = dmabuf.format();
    let mut attributes: Vec<i32> = vec![
        egl::WIDTH as i32,
        dmabuf.width() as i32,
        egl::HEIGHT as i32,
        dmabuf.height() as i32,
        egl::LINUX_DRM_FOURCC_EXT as i32,
        format.code as u32 as i32,
    ];
    const PLANES: [[u32; 5]; 4] = [
        [
            egl::DMA_BUF_PLANE0_FD_EXT,
            egl::DMA_BUF_PLANE0_OFFSET_EXT,
            egl::DMA_BUF_PLANE0_PITCH_EXT,
            egl::DMA_BUF_PLANE0_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE0_MODIFIER_HI_EXT,
        ],
        [
            egl::DMA_BUF_PLANE1_FD_EXT,
            egl::DMA_BUF_PLANE1_OFFSET_EXT,
            egl::DMA_BUF_PLANE1_PITCH_EXT,
            egl::DMA_BUF_PLANE1_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE1_MODIFIER_HI_EXT,
        ],
        [
            egl::DMA_BUF_PLANE2_FD_EXT,
            egl::DMA_BUF_PLANE2_OFFSET_EXT,
            egl::DMA_BUF_PLANE2_PITCH_EXT,
            egl::DMA_BUF_PLANE2_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE2_MODIFIER_HI_EXT,
        ],
        [
            egl::DMA_BUF_PLANE3_FD_EXT,
            egl::DMA_BUF_PLANE3_OFFSET_EXT,
            egl::DMA_BUF_PLANE3_PITCH_EXT,
            egl::DMA_BUF_PLANE3_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE3_MODIFIER_HI_EXT,
        ],
    ];
    let modifier = u64::from(format.modifier);
    for (names, ((fd, offset), stride)) in PLANES
        .iter()
        .zip(dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides()))
    {
        attributes.extend([
            names[0] as i32,
            fd.as_raw_fd(),
            names[1] as i32,
            offset as i32,
            names[2] as i32,
            stride as i32,
        ]);
        if format.modifier != smithay::backend::allocator::Modifier::Invalid {
            attributes.extend([
                names[3] as i32,
                (modifier & 0xFFFF_FFFF) as i32,
                names[4] as i32,
                (modifier >> 32) as i32,
            ]);
        }
    }
    let space = match coefficients {
        2 => Some(egl::ITU_REC709_EXT),
        4 => Some(egl::ITU_REC601_EXT),
        6 => Some(egl::ITU_REC2020_EXT),
        _ => None,
    };
    if let Some(space) = space {
        attributes.extend([egl::YUV_COLOR_SPACE_HINT_EXT as i32, space as i32]);
    }
    let range = if range == 1 {
        egl::YUV_FULL_RANGE_EXT
    } else {
        egl::YUV_NARROW_RANGE_EXT
    };
    attributes.extend([
        egl::SAMPLE_RANGE_HINT_EXT as i32,
        range as i32,
        egl::NONE as i32,
    ]);
    // SAFETY: the attribute list ends in NONE and names descriptors the
    // dma-buf keeps open for this call; EGL duplicates what it keeps.
    let image = unsafe {
        egl::CreateImageKHR(
            **display.get_display_handle(),
            egl::NO_CONTEXT,
            egl::LINUX_DMA_BUF_EXT,
            std::ptr::null(),
            attributes.as_ptr(),
        )
    };
    if image == egl::NO_IMAGE_KHR {
        Err(smithay::backend::egl::Error::EGLImageCreationFailed)
    } else {
        Ok(image)
    }
}
