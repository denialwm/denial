//! The handler's side of Stagecraft, the Vulkan scene composer: what each client texture
//! shows, and the composed present.

use super::stagecraft::{
    Client, ConvertKey, Decline, FrameDamage, Image, Placement, ProducerWait, ReplayOutcome,
    Resolve, SampledClient, SceneComposer, Staged, SubmitOutcome, Submitted,
};
use super::*;
use denial_flutter_engine::scene::{Rect, SceneSource, SliceKey};
use denial_stagecraft::plane_candidates::Direct;

/// Whether a submitted frame retains `RetainedColorState` for Stagecraft
/// zero-Flutter scene replay: composed frames, inset-strip direct frames, and
/// static hardware underlay frames with an active overlay.
fn direct_retains_color_state(direct: Option<&Direct>) -> bool {
    direct.is_none_or(|d| d.overlay.is_some() && (d.strip.is_some() || d.underlay.is_some()))
}

/// Snapshot of global color-management state captured when a Stagecraft scene
/// is retained. Any change invalidates the retained scene so Flutter re-stages
/// with updated transforms or LUTs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RetainedColorState {
    desktop_lut_generation: u64,
    desktop_look_present: bool,
    correction_enabled: bool,
    hdr_generation: u64,
    scene_encoding: crate::color_space::SceneEncoding,
    app_luts_active: bool,
}

impl RetainedColorState {
    pub(super) fn capture() -> Self {
        Self {
            desktop_lut_generation: crate::output_color::desktop_lut_generation(),
            desktop_look_present: crate::output_color::desktop_look_present(),
            correction_enabled: crate::output_color::correction_enabled(),
            hdr_generation: crate::output_color::hdr_generation(),
            scene_encoding: crate::output_color::scene_encoding(),
            app_luts_active: crate::output_color::app_luts_active(),
        }
    }

    pub(super) fn unchanged(&self) -> bool {
        *self == Self::capture()
    }
}

/// The composer when Vulkan opens the raster display's GPU: the shell then
/// renders with Vulkan too. Otherwise everything renders with GLES.
pub(super) fn create_scene_composer(
    egl_display: &smithay::backend::egl::EGLDisplay,
) -> Option<SceneComposer> {
    if !super::stagecraft::requested() {
        if denial_core::environment::flag("DENIAL_NO_VULKAN") {
            info!("DENIAL_NO_VULKAN: the shell and output frames render with GLES");
        }
        return None;
    }
    let created = (|| -> Result<SceneComposer, Box<dyn Error>> {
        let device = smithay::backend::egl::EGLDevice::device_for_display(egl_display)?;
        let node = device
            .try_get_render_node()?
            .ok_or("the raster EGL device has no render node")?;
        let path = node.dev_path().ok_or("the render node has no path")?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        let device = smithay::backend::drm::DrmDeviceFd::new(smithay::utils::DeviceFd::from(
            OwnedFd::from(file),
        ));
        let modifiers = |code| {
            egl_display
                .dmabuf_render_formats()
                .iter()
                .filter(|format| format.code == code)
                .map(|format| format.modifier)
                .collect::<Vec<_>>()
        };
        Ok(SceneComposer::new(
            device,
            &modifiers(Fourcc::Abgr8888),
            &modifiers(Fourcc::Abgr16161616f),
        )?)
    })();
    match created {
        Ok(composer) => {
            info!("Stagecraft enabled");
            Some(composer)
        }
        Err(error) => {
            warn!(%error, "Stagecraft unavailable; composing with GLES");
            None
        }
    }
}

pub(super) enum ComposerSubmit {
    Submitted(Submitted, Option<Direct>),
    Unchanged,
}

impl FlutterGlHandler {
    pub(super) fn composer_begin(&self, view_id: i64) -> u64 {
        self.scene_composer
            .as_ref()
            .map_or(0, |composer| composer.begin(view_id))
    }

    pub(super) fn composer_drop_engine_ref(&self, key: SliceKey) {
        if let Some(composer) = &self.scene_composer {
            composer.drop_engine_ref(key);
        }
    }

    pub(super) fn composer_cancel(&self, ticket: u64) {
        if let Some(composer) = &self.scene_composer {
            composer.cancel(ticket);
        }
    }

    /// The engine samples composer storage with GLES, after every
    /// submission.
    pub(super) fn composer_prepare_gles_read(&self) -> bool {
        if !lock(&self.gles_owed).is_empty() && !self.ensure_render_context_current() {
            self.composer_wait_idle();
            lock(&self.gles_owed).clear();
        } else {
            self.gles_catch_up();
        }
        if let Some(composer) = &self.scene_composer {
            composer.prepare_gles_read();
        }
        true
    }

    fn gles_wait_on(display: &smithay::backend::egl::EGLDisplay, fence: OwnedFd) -> bool {
        match EGLFence::import(display, fence).and_then(|fence| fence.wait(display)) {
            Ok(()) => true,
            Err(error) => {
                error!(%error, "GLES could not wait for Stagecraft");
                false
            }
        }
    }

    /// Queues the waits `gles_owed` holds, so the raster context's next
    /// commands run after every composer submission. Before any GLES command
    /// or fence on the raster context that touches composer storage, an
    /// output buffer or a client buffer the composer samples. Raster context
    /// current.
    pub(super) fn gles_catch_up(&self) {
        if lock(&self.gles_owed).is_empty() {
            return;
        }
        let context = lock(&self.render_context);
        self.gles_catch_up_on(context.display());
    }

    /// `gles_catch_up` with the render context's lock already held.
    pub(super) fn gles_catch_up_on(&self, display: &smithay::backend::egl::EGLDisplay) {
        let owed = std::mem::take(&mut *lock(&self.gles_owed));
        for fence in owed {
            if !super::stagecraft::signalled(&fence) && !Self::gles_wait_on(display, fence) {
                self.composer_wait_idle();
            }
        }
    }

    /// `glFinish`, which also waits for every composer submission. Under
    /// Stagecraft Vulkan the raster EGL context is bound lazily, so when no
    /// EGL context is current on this thread there is no GLES work to finish.
    pub(super) fn gles_finish(&self) {
        for fence in std::mem::take(&mut *lock(&self.gles_owed)) {
            super::stagecraft::wait_completion(&fence);
        }
        // SAFETY: `eglGetCurrentContext` is thread-local and lock-free (safe
        // even when a caller holds `self.render_context` locked); `glFinish`
        // runs only when a GLES context is current on this thread.
        if unsafe { egl_ffi::egl::GetCurrentContext() != egl_ffi::egl::NO_CONTEXT }
            && let Some(gl) = self.loaded_gl()
        {
            // SAFETY: an EGL context is current on this thread.
            unsafe { (gl.finish)() };
        }
    }

    pub(super) fn composer_stage(&self, source: SceneSource<'_>) -> bool {
        let Some(composer) = &self.scene_composer else {
            return false;
        };
        let view_id = source.view_id();
        if forced_fallback(&source) {
            composer.declined("forced engine composition");
            return false;
        }
        let Some(&(size, copyable)) = self.composer_view_info.get(&view_id) else {
            return false;
        };
        let mut resolver = StageResolver {
            handler: self,
            slots: std::mem::take(&mut *lock(&self.composer_stage_slots)),
        };
        match composer.stage(source, size, copyable, &mut resolver) {
            Ok(()) => true,
            Err(reason) => {
                // Counted in the composer's tally; the first few also say
                // which view.
                composer.declined(reason);
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    info!(view_id, reason, "output frame stays on GLES composition");
                }
                false
            }
        }
    }

    /// What a client texture shows this frame, as the engine would paint it.
    /// What `texture_id` shows within `bounds`, from its slot as `slots`
    /// first saw it in this stage: a texture drawn twice shows one buffer.
    fn composer_client(
        &self,
        texture_id: i64,
        bounds: Rect,
        slots: &mut HashMap<i64, Option<SlotView>>,
    ) -> Result<Client, Decline> {
        if self.uses_native_window_texture(texture_id) {
            return self.composer_merged_client(texture_id, bounds);
        }
        // Source, presentation and grade from one look at the slot, as the
        // engine resolves them together.
        let slot = slots.entry(texture_id).or_insert_with(|| {
            let (source, presentation) = {
                let sources = lock(&self.external_texture_sources);
                let slot = sources.get(&texture_id)?;
                (
                    slot.current.clone()?,
                    (slot.presentation.width > 0.0).then_some(slot.presentation),
                )
            };
            let grade = self.composer_grade(texture_id, &source);
            Some((source, presentation, grade))
        });
        let Some((source, presentation, grade)) = slot.clone() else {
            return Ok(Client::Missing);
        };
        self.composer_sampled(texture_id, source, presentation.as_ref(), grade, bounds)
    }

    /// What grade_external_texture grades for the GLES pass: the look of
    /// the app that shows `texture_id` and the conversion of `source`.
    pub(super) fn composer_grade(
        &self,
        texture_id: i64,
        source: &ExternalTextureSource,
    ) -> Option<Grade> {
        let look = self.app_look(texture_id);
        let color = source.color();
        let transform = color
            .as_deref()
            .and_then(|color| color.transform(crate::output_color::scene_encoding()));
        let alpha = color
            .as_deref()
            .map_or_else(Default::default, |color| color.alpha);
        (look.is_some() || transform.is_some() || alpha != Default::default()).then_some(Grade {
            transform,
            alpha,
            look,
        })
    }

    /// `source`, the current buffer of `texture_id`, within `bounds`.
    pub(super) fn composer_sampled(
        &self,
        texture_id: i64,
        source: ExternalTextureSource,
        presentation: Option<&denial_flutter_engine::ExternalTexturePresentation>,
        grade: Option<Grade>,
        bounds: Rect,
    ) -> Result<Client, Decline> {
        let (size, owned_native) = match &source {
            ExternalTextureSource::Dmabuf {
                dmabuf,
                buffer_guard,
                ..
            } => (
                (dmabuf.width() as u32, dmabuf.height() as u32),
                buffer_guard
                    .as_ref()
                    .is_some_and(|guard| guard.owned_native().is_some()),
            ),
            // Copied into an image of the texture's own as it is drawn.
            ExternalTextureSource::Shm(frame) => ((frame.width(), frame.height()), false),
        };
        let placement = Placement::new(bounds, size, presentation)
            .ok_or("presentation with a background strip")?;
        let sampled = SampledClient {
            texture_id,
            generation: source.generation(),
            source,
        };
        // Stagecraft evaluates SurfaceTransform, AlphaMode (Straight /
        // PremultipliedOptical), and app 3D look LUTs natively in Vulkan.
        // Only buffers the compositor itself wrote via GLES (`owned_native`)
        // take the GLES conversion pass here so GLES orders that copy after
        // its writes; unimportable buffers still fall back via `Resolve::copy`.
        if !owned_native {
            return Ok(Client::Image {
                look: grade.and_then(|grade| grade.look),
                placement,
                sampled,
                unseen: Vec::new(),
            });
        }
        Ok(match self.composer_convert(&sampled, grade)? {
            Some(image) => Client::Converted {
                placement,
                sampled,
                image,
            },
            None => Client::Omitted(sampled),
        })
    }

    /// GLES draws `sampled` through `grade` (None: an exact copy) into an
    /// image the composer samples; None when GLES cannot read the buffer,
    /// which the GLES pass then leaves out too. Raster context current.
    pub(super) fn composer_convert(
        &self,
        sampled: &SampledClient,
        grade: Option<Grade>,
    ) -> Result<Option<Arc<Image>>, Decline> {
        let composer = self.scene_composer.as_ref().ok_or("no Stagecraft")?;
        // As the GLES pass: a grade keeps half floats for converted HDR; a
        // copy keeps the source's depth.
        let float = grade
            .as_ref()
            .map_or_else(|| deep_source(&sampled.source), Grade::float);
        let source_size = sampled.source.pixel_size();
        let cached_key = (source_size.0 > 0 && source_size.1 > 0)
            .then(|| ConvertKey::new(sampled, source_size, float, grade.clone()));
        if let Some(key) = cached_key.as_ref()
            && let Some(image) = composer.converted_cached(sampled.texture_id, key)
        {
            return Ok(Some(image));
        }
        let display = {
            let mut context = lock(&self.render_context);
            if !context.make_current() {
                return Err("client conversion without the raster context");
            }
            context.display().clone()
        };
        let gl = self.ensure_gl().map_err(|_| "client conversion GLES procs")?;
        // GLES draws into images the composer may still read.
        self.gles_catch_up();
        let shader_blit = self
            .ensure_shader_blit()
            .map_err(|_| "client conversion program")?;
        let Some(prepared) =
            self.prepare_source_with_gl(sampled.texture_id, sampled.source.clone())
        else {
            return Ok(None);
        };
        let size = (
            u32::try_from(prepared.width).map_err(|_| "client size")?,
            u32::try_from(prepared.height).map_err(|_| "client size")?,
        );
        let look = match grade.as_ref().and_then(|grade| grade.look.as_ref()) {
            Some(look) => lock(&self.window_grades)
                .look_texture(gl, look)
                .map_err(|_| "app look texture")?,
            None => 0,
        };
        // alpha 0: the copy passes every channel through unchanged.
        let color = grade
            .as_ref()
            .map_or_else(CopyColor::default, |grade| grade.copy_color(look));
        let key = cached_key
            .filter(|key| key.size == size)
            .unwrap_or_else(|| ConvertKey::new(sampled, size, float, grade));
        let image = composer.converted(sampled, key, &gl, &display, |target| {
            self.draw_graded(
                prepared.name,
                prepared.external,
                target,
                PixelSize {
                    width: size.0,
                    height: size.1,
                },
                shader_blit,
                color,
            )
        })?;
        // The lease may go: GL keeps what its queued commands read. Looks
        // no grade holds any more go too.
        drop(prepared);
        lock(&self.window_grades).prune_looks(gl);
        Ok(Some(image))
    }

    /// Client buffers GLES read for conversions go back once a GLES fence
    /// placed now signals. End of every raster task.
    pub(super) fn composer_release_converted_reads(&self) {
        let Some(composer) = &self.scene_composer else {
            return;
        };
        if !composer.has_converted_reads() {
            return;
        }
        let mut render_context = lock(&self.render_context);
        let bound = !render_context.is_current();
        if bound && !render_context.make_current() {
            // Kept until a later raster task can fence them.
            return;
        }
        let gl = self.ensure_gl().ok();
        let holds = composer
            .take_converted_reads()
            .into_iter()
            .filter_map(|client| match client.source {
                ExternalTextureSource::Dmabuf {
                    buffer_guard: Some(guard),
                    ..
                } => Some(SampledBufferHold {
                    texture_id: client.texture_id,
                    generation: client.generation,
                    _buffer_guard: guard,
                }),
                // SHM pixels were copied as GLES uploaded them.
                _ => None,
            })
            .collect::<Vec<_>>();
        if !holds.is_empty() {
            self.gles_catch_up_on(render_context.display());
            let fence = match gl {
                Some(gl) => match EGLFence::create(render_context.display()).and_then(|fence| {
                    // SAFETY: the render context is current on this thread.
                    unsafe { (gl.flush)() };
                    fence.export()
                }) {
                    Ok(fence) => Some(fence),
                    Err(error) => {
                        warn!(%error, "converted client fence failed; finishing GLES instead");
                        self.gles_finish();
                        None
                    }
                },
                None => {
                    warn!("converted client fence skipped: GLES procs unavailable; finishing GLES instead");
                    self.gles_finish();
                    None
                }
            };
            self.publish_sampled_buffer_release(
                fence,
                Some(SampledBufferHoldBatch {
                    holds: Some(holds),
                    pool: Arc::downgrade(&self.sampled_buffer_batch_pool),
                }),
            );
        }
        if bound {
            render_context.clear_current();
        }
    }

    /// Releases what finished composer work held. Raster context current.
    pub(super) fn composer_reap(&self) {
        if let Some(composer) = &self.scene_composer {
            if let Ok(gl) = self.ensure_gl() {
                composer.reap(&gl, &self.display);
                // Looks only expired conversions held.
                lock(&self.window_grades).prune_looks(gl);
            } else {
                composer.reap_vulkan();
            }
        }
    }

    /// Releases finished Vulkan composer work and returns unused slice storage
    /// to the pool. Needs no GL/EGL context.
    pub(super) fn composer_reap_vulkan(&self) {
        if let Some(composer) = &self.scene_composer {
            composer.reap_vulkan();
        }
    }

    /// The staged scene for this view's root present, if the composer
    /// draws it.
    pub(super) fn composer_take_staged(&self, view_id: i64) -> Option<Staged> {
        self.scene_composer.as_ref()?.take_staged(view_id)
    }

    fn composer_has_unsampled_client(&self, staged: &Staged) -> bool {
        let sources = lock(&self.external_texture_sources);
        staged.clients.iter().chain(&staged.credits).any(|client| {
            sources.get(&client.texture_id).is_some_and(|slot| {
                !slot.current_sampled
                    && slot
                        .current
                        .as_ref()
                        .is_some_and(|source| source.generation() == client.generation)
            })
        })
    }

    /// Draws a staged frame into `framebuffer`: its completion fence (None
    /// when it already completed), or Err when the frame is lost. A direct
    /// frame (block 3) draws only its overlay region, nothing without one or
    /// when it keeps the overlay on screen (block 8), and comes back with
    /// how it goes direct. When `must_present` is false and the composed scene
    /// changed nothing, returns `ComposerSubmit::Unchanged` without touching
    /// Vulkan or KMS.
    pub(super) fn composer_submit(
        &self,
        mut staged: Staged,
        framebuffer: u32,
        damage: FrameDamage<'_>,
        must_present: bool,
    ) -> Result<ComposerSubmit, ()> {
        let composer: &SceneComposer = self.scene_composer.as_ref().ok_or(())?;
        let direct = staged.direct().cloned();
        if let Some(undrawn) = &direct
            && (undrawn.overlay.is_none() || undrawn.kept)
            && undrawn
                .underlay
                .is_none_or(|(_, key)| composer.underlay_ready(staged.view_id(), key))
        {
            // Nothing lies above the client, or the overlay on screen shows
            // it already: nothing to draw.
            composer.direct_undrawn(staged.view_id(), undrawn.kept);
            self.composer_sampled_by_frame(&staged);
            composer.recycle_staged(staged);
            return Ok(ComposerSubmit::Submitted(
                Submitted {
                    completion: None,
                    added: None,
                },
                direct,
            ));
        }
        let must_present = must_present
            || !staged.omitted.is_empty()
            || staged
                .clients
                .iter()
                .chain(&staged.credits)
                .any(|client| client.source.feedback().is_some_and(|token| token.pending()))
            || self.composer_has_unsampled_client(&staged);
        let view_id = staged.view_id();
        let color_state = RetainedColorState::capture();
        let outcome = composer.submit_or_skip(
            &mut staged,
            framebuffer,
            damage,
            must_present,
            |staged| {
                let wait = match composer.producer_wait() {
                    ProducerWait::None => None,
                    ProducerWait::Existing(fence) => Some(fence),
                    ProducerWait::Fresh => {
                        let mut context = lock(&self.render_context);
                        if !context.make_current() {
                            return Err("could not bind raster EGL context for Stagecraft fence"
                                .to_owned());
                        }
                        let gl = self.ensure_gl().map_err(|error| {
                            format!("could not load GLES procs for Stagecraft fence: {error}")
                        })?;
                        self.gles_catch_up_on(context.display());
                        let exported = EGLFence::create(context.display()).and_then(|fence| {
                            // SAFETY: the raster context was just made current above.
                            unsafe { (gl.flush)() };
                            fence.export()
                        });
                        match exported {
                            Ok(fence) => Some(fence),
                            Err(error) => {
                                return Err(format!(
                                    "could not fence GLES work for Stagecraft: {error}"
                                ));
                            }
                        }
                    }
                };
                Ok(with_pending_acquires(wait, staged, direct.as_ref()))
            },
        );
        let result = match outcome {
            Ok(SubmitOutcome::Unchanged) => {
                if direct_retains_color_state(direct.as_ref()) {
                    lock(&self.retained_color_states).insert(view_id, color_state);
                } else {
                    lock(&self.retained_color_states).remove(&view_id);
                }
                Ok(ComposerSubmit::Unchanged)
            }
            Ok(SubmitOutcome::Submitted(submitted)) => {
                if direct_retains_color_state(direct.as_ref()) {
                    lock(&self.retained_color_states).insert(view_id, color_state);
                } else {
                    lock(&self.retained_color_states).remove(&view_id);
                }
                // Every later GLES command, whatever it samples (cached
                // client images included) and whichever output it renders,
                // runs after this submission: one GPU-side wait.
                if let Some(completion) = &submitted.completion {
                    self.composer_gles_owe(completion);
                }
                self.composer_sampled_by_frame(&staged);
                let final_direct = staged.direct().cloned();
                Ok(ComposerSubmit::Submitted(submitted, final_direct))
            }
            Err(error) => {
                lock(&self.retained_color_states).remove(&view_id);
                if composer.broken() {
                    error!(%error, "Stagecraft device lost; it draws no more frames");
                } else {
                    error!(%error, "Stagecraft submission failed; frame not drawn");
                }
                Err(())
            }
        };
        composer.recycle_staged(staged);
        result
    }

    /// What a frame's clients learn once it is submitted: their buffers are
    /// held until the frame's fence, and their frames were shown.
    fn composer_sampled_by_frame(&self, staged: &Staged) {
        if staged.shows_cursor() {
            self.record_cursor_submit();
        }
        if !staged.clients.is_empty() {
            let mut sampled = None;
            for client in &staged.clients {
                if let ExternalTextureSource::Dmabuf {
                    buffer_guard: Some(guard),
                    ..
                } = &client.source
                {
                    let sampled =
                        sampled.get_or_insert_with(|| lock(&self.raster_sampled_buffers));
                    if !sampled.iter().any(|hold| {
                        hold.texture_id == client.texture_id
                            && hold.generation == client.generation
                    }) {
                        sampled.push(SampledBufferHold {
                            texture_id: client.texture_id,
                            generation: client.generation,
                            _buffer_guard: guard.clone(),
                        });
                    }
                }
            }
        }
        // Merged windows shown again from their image: their inputs reach
        // the screen, but the GPU read them earlier.
        if !staged.clients.is_empty() || !staged.credits.is_empty() {
            let mut sampled = None;
            for client in staged.clients.iter().chain(&staged.credits) {
                if let Some(feedback) = client.source.feedback().filter(|token| token.pending()) {
                    let sampled =
                        sampled.get_or_insert_with(|| lock(&self.raster_sampled_feedback));
                    if !sampled.iter().any(|token| token.same(&feedback)) {
                        sampled.push(feedback);
                    }
                }
            }
        }
        if !staged.clients.is_empty() || !staged.credits.is_empty() || !staged.omitted.is_empty() {
            let mut sampled_queued = Vec::new();
            {
                let mut sources = lock(&self.external_texture_sources);
                for client in staged
                    .clients
                    .iter()
                    .chain(&staged.credits)
                    .chain(&staged.omitted)
                {
                    let Some(slot) = sources.get_mut(&client.texture_id) else {
                        continue;
                    };
                    if slot.mark_sampled(client.generation) {
                        sampled_queued.push(client.texture_id);
                    }
                }
            }
            if !sampled_queued.is_empty() {
                self.note_sampled_queued_textures(sampled_queued);
            }
        }
    }

    /// A frame GLES composed while the composer is on; counted for output
    /// views (negative IDs) only.
    pub(super) fn composer_gles_presented(&self, view_id: i64) {
        if view_id < 0
            && let Some(composer) = &self.scene_composer
        {
            composer.gles_presented(view_id);
        }
    }

    /// A view's present failed: its next composed frame redraws whole.
    pub(super) fn composer_frame_lost(&self, view_id: i64) {
        if let Some(composer) = &self.scene_composer {
            composer.frame_lost(view_id);
        }
    }

    /// The GLES present's fence: the next submission waits for it.
    pub(super) fn composer_gles_fenced(&self, fence: &OwnedFd) {
        if let Some(composer) = &self.scene_composer {
            composer.gles_fenced(fence);
        }
    }

    /// Blocks until all composer work completed. Failure paths only.
    pub(super) fn composer_wait_idle(&self) {
        if let Some(composer) = &self.scene_composer {
            composer.wait_idle();
        }
    }

    /// Orders the raster context's later commands after `completion`: the
    /// wait is kept in `gles_owed` until the next GLES command.
    pub(super) fn composer_gles_owe(&self, completion: &OwnedFd) {
        match completion.try_clone() {
            Ok(fence) => {
                let mut owed = lock(&self.gles_owed);
                owed.retain(|fence| !super::stagecraft::signalled(fence));
                owed.push(fence);
            }
            Err(error) => {
                warn!(%error, "could not keep a composed frame's fence");
                super::stagecraft::wait_completion(completion);
            }
        }
    }

    /// `texture_id` as the GLES pass would paint it (prepared and graded
    /// the same way), copied exactly into an image the engine samples while
    /// it composes `ticket` itself. Raster context current.
    pub(super) fn composer_resolve_texture_vk(
        &self,
        ticket: u64,
        texture_id: i64,
    ) -> Option<denial_flutter_engine::scene::TextureImageVk> {
        let composer = self.scene_composer.as_ref()?;
        let display = {
            let mut context = lock(&self.render_context);
            if !context.make_current() {
                return None;
            }
            context.display().clone()
        };
        let gl = self.ensure_gl().ok()?;
        // GLES copies into images the composer may still read.
        self.gles_catch_up();
        let shader_blit = self.ensure_shader_blit().ok()?;
        // Native windows are ABGR8888: an 8-bit copy keeps them exactly.
        let (prepared, deep) = if self.uses_native_window_texture(texture_id) {
            (self.prepare_native_with_gl(texture_id)?, false)
        } else {
            let source = self.current_external_texture(texture_id)?;
            let deep = deep_source(&source);
            (self.prepare_source_with_gl(texture_id, source)?, deep)
        };
        let ungraded = prepared.name;
        let mut prepared = self.grade_external_texture(prepared);
        // A grade keeps half floats for converted HDR, a copy the source's
        // depth, as the GLES pass's textures do.
        let float = if prepared.name == ungraded {
            deep
        } else {
            lock(&self.window_grades)
                .graded
                .get(&texture_id)
                .filter(|graded| graded.binding.texture() == prepared.name)
                .is_some_and(|graded| graded.float)
        };
        let size = (
            u32::try_from(prepared.width).ok(),
            u32::try_from(prepared.height).ok(),
        );
        let image = match size {
            (Some(width), Some(height)) => composer
                .fallback_image(
                    ticket,
                    (width, height),
                    float,
                    &gl,
                    &display,
                    |target| {
                        self.draw_graded(
                            prepared.name,
                            prepared.external,
                            target,
                            PixelSize { width, height },
                            shader_blit,
                            CopyColor::default(),
                        )
                    },
                )
                .ok(),
            _ => None,
        };
        // What the GLES pass records for a painted texture: its buffer goes
        // back with this frame's fence, which follows the copy. A client
        // that could not be copied is not shown, so not credited.
        if let Some(buffer) = prepared.sampled_buffer.take() {
            self.record_sampled_buffer(texture_id, prepared.source_generation, buffer);
        }
        if image.is_some() {
            self.record_sampled_feedback(prepared.feedback.take());
            self.mark_external_texture_sampled(texture_id, prepared.source_generation);
            self.finish_native_samples(std::mem::take(&mut prepared.native_samples));
        }
        // GL keeps what its queued copy reads.
        drop(prepared);
        let (image, image_view, format, (width, height)) = image?.lent();
        let presentation = if texture_id == crate::flutter_runtime::cursor_scene::TEXTURE {
            self.cursor_image_placement()
        } else if self.uses_native_window_texture(texture_id) {
            self.native_window_presentation(texture_id)
        } else {
            let sources = lock(&self.external_texture_sources);
            sources
                .get(&texture_id)
                .map(|slot| slot.presentation)
                .filter(|presentation| presentation.width > 0.0)
        };
        Some(denial_flutter_engine::scene::TextureImageVk {
            image,
            image_view,
            format,
            width,
            height,
            has_presentation: presentation.is_some(),
            presentation: presentation.unwrap_or_default(),
            ..Default::default()
        })
    }

    /// Lends `ticket`'s copies to the engine's renderer once GLES wrote
    /// them. False: the engine skips the frame.
    pub(super) fn composer_lend_textures_vk(&self, ticket: u64) -> bool {
        let Some(composer) = &self.scene_composer else {
            return false;
        };
        let mut context = lock(&self.render_context);
        if !context.make_current() {
            return false;
        }
        let Ok(gl) = self.ensure_gl() else {
            return false;
        };
        self.gles_catch_up_on(context.display());
        let fence = EGLFence::create(context.display()).and_then(|fence| {
            // SAFETY: the raster context is current on this thread.
            unsafe { (gl.flush)() };
            fence.export()
        });
        drop(context);
        match fence {
            Ok(fence) => composer.lend_fallback(ticket, Some(fence)),
            Err(error) => {
                error!(%error, "could not fence client copies for the engine");
                false
            }
        }
    }

    /// The engine submitted its composition of `ticket` or gave it up.
    pub(super) fn composer_return_textures_vk(&self, ticket: u64) {
        if let Some(composer) = &self.scene_composer {
            composer.return_fallback(ticket);
        }
    }

    /// Whether the engine renders with Vulkan: exactly when the composer
    /// runs. It then composes a frame the composer cannot stage itself from
    /// client copies the composer lends.
    pub(super) fn composer_lends_textures(&self) -> bool {
        self.scene_composer.is_some()
    }

    /// Vulkan-only teardown without touching GL/EGL.
    pub(super) fn composer_shutdown_vulkan(&self) {
        lock(&self.retained_color_states).clear();
        if let Some(composer) = &self.scene_composer {
            composer.shutdown_vulkan();
        }
    }

    /// Render-thread shutdown, raster context current.
    pub(super) fn composer_shutdown(&self) {
        lock(&self.retained_color_states).clear();
        if let Some(composer) = &self.scene_composer {
            if let Ok(gl) = self.ensure_gl() {
                composer.shutdown(&gl, &self.display);
            } else {
                composer.shutdown_vulkan();
            }
        }
    }

    /// Returns true if `output` (`view_id`) holds a pure-Vulkan retained scene
    /// covering every texture in `dirty_textures`, with unchanged global color
    /// state and no GLES blit or cross-GPU transfer required.
    pub(in crate::flutter_runtime) fn can_replay_retained(
        &self,
        output: OutputId,
        view_id: i64,
        dirty_textures: &[i64],
    ) -> bool {
        let Some(composer) = &self.scene_composer else {
            return false;
        };
        let mut saw_target = false;
        for target in self
            .target_info
            .iter()
            .filter(|target| target.output_id == output && target.render_view_id.get() == view_id)
        {
            saw_target = true;
            if target.needs_blit || target.has_transfer {
                return false;
            }
        }
        if !saw_target {
            return false;
        }
        let color_ok = {
            let states = lock(&self.retained_color_states);
            states
                .get(&view_id)
                .is_some_and(RetainedColorState::unchanged)
        };
        if !color_ok {
            self.invalidate_retained_scenes(Some(view_id));
            return false;
        }
        composer.has_retained_for_textures(view_id, dirty_textures)
    }

    pub(in crate::flutter_runtime) fn diagnose_can_replay_retained(
        &self,
        output: OutputId,
        view_id: i64,
        dirty_textures: &[i64],
    ) -> &'static str {
        let Some(composer) = &self.scene_composer else {
            return "no_composer";
        };
        let mut saw_target = false;
        for target in self
            .target_info
            .iter()
            .filter(|target| target.output_id == output && target.render_view_id.get() == view_id)
        {
            saw_target = true;
            if target.needs_blit || target.has_transfer {
                return "blit_or_transfer";
            }
        }
        if !saw_target {
            return "no_target";
        }
        let color_ok = {
            let states = lock(&self.retained_color_states);
            states
                .get(&view_id)
                .is_some_and(RetainedColorState::unchanged)
        };
        if !color_ok {
            return "color_state";
        }
        composer.retained_debug_status(view_id, dirty_textures)
    }

    /// Pure-Vulkan, zero-GLES client resolution used by `ReplayResolver` on
    /// the compositor event loop thread.
    fn composer_client_for_replay(
        &self,
        texture_id: i64,
        bounds: Rect,
        slots: &mut HashMap<i64, Option<SlotView>>,
    ) -> Result<Client, Decline> {
        if self.uses_native_window_texture(texture_id) {
            return self.composer_merged_client_for_replay(texture_id, bounds);
        }
        let slot = slots.entry(texture_id).or_insert_with(|| {
            let (source, presentation) = {
                let sources = lock(&self.external_texture_sources);
                let slot = sources.get(&texture_id)?;
                (
                    slot.current.clone()?,
                    (slot.presentation.width > 0.0).then_some(slot.presentation),
                )
            };
            let grade = self.composer_grade(texture_id, &source);
            Some((source, presentation, grade))
        });
        let Some((source, presentation, grade)) = slot.clone() else {
            return Ok(Client::Missing);
        };
        let owned_native = matches!(
            &source,
            ExternalTextureSource::Dmabuf {
                buffer_guard: Some(guard),
                ..
            } if guard.owned_native().is_some()
        );
        if owned_native {
            return Err("replay client requires GLES conversion");
        }
        let size = source.pixel_size();
        let placement = Placement::new(bounds, size, presentation.as_ref())
            .ok_or("replay presentation with background strip")?;
        let sampled = SampledClient {
            texture_id,
            generation: source.generation(),
            source,
        };
        Ok(Client::Image {
            look: grade.and_then(|grade| grade.look),
            placement,
            sampled,
            unseen: Vec::new(),
        })
    }

    /// Replays `output`'s retained Stagecraft scene natively in Vulkan on the
    /// compositor thread, bypassing Flutter completely. Returns `None` on any
    /// decline/fallback after cleanly releasing the acquired broker slot.
    pub(in crate::flutter_runtime) fn try_replay_retained(
        &self,
        output: OutputId,
        request: OutputFrameRequest,
        dirty_textures: &[i64],
    ) -> Option<crate::flutter_runtime::RetainedReplayResult> {
        let composer = self.scene_composer.as_ref()?;
        let (view_id, framebuffer, existing_damage) =
            lock(&self.broker).acquire_for_replay(output, request)?;
        let Some(info) = self.target_info(framebuffer) else {
            lock(&self.broker).cancel_replay(view_id, framebuffer);
            return None;
        };
        if info.needs_blit || info.has_transfer {
            lock(&self.broker).cancel_replay(view_id, framebuffer);
            return None;
        }
        let mut damage_textures = dirty_textures.to_vec();
        self.expand_native_texture_changes(&mut damage_textures);
        let unit_damage = self.peek_external_texture_damage(&damage_textures);
        let mut resolver = ReplayResolver {
            handler: self,
            slots: HashMap::default(),
            unit_damage: &unit_damage,
        };
        let outcome = composer.replay_retained(
            view_id,
            framebuffer,
            &existing_damage,
            request.must_present,
            &mut resolver,
            with_pending_acquires_for_clients,
        );
        match outcome {
            Ok(ReplayOutcome::Submitted {
                submitted,
                clients,
                credits,
                frame_damage,
                buffer_damage,
                shows_cursor,
                direct,
            }) => {
                if shows_cursor {
                    self.record_cursor_submit();
                }
                if let Some(completion) = &submitted.completion {
                    self.composer_gles_owe(completion);
                }
                let mut holds = Vec::new();
                let mut feedback = Vec::new();
                let mut sampled_queued = Vec::new();
                {
                    let mut sources = lock(&self.external_texture_sources);
                    for client in &clients {
                        if let ExternalTextureSource::Dmabuf {
                            buffer_guard: Some(guard),
                            ..
                        } = &client.source
                            && !holds.iter().any(|hold: &SampledBufferHold| {
                                hold.texture_id == client.texture_id
                                    && hold.generation == client.generation
                            })
                        {
                            holds.push(SampledBufferHold {
                                texture_id: client.texture_id,
                                generation: client.generation,
                                _buffer_guard: guard.clone(),
                            });
                        }
                    }
                    for client in clients.iter().chain(&credits) {
                        if let Some(token) =
                            client.source.feedback().filter(|token| token.pending())
                            && !feedback.iter().any(|seen: &crate::surface_feedback::SurfaceFeedback| {
                                seen.same(&token)
                            })
                        {
                            feedback.push(token);
                        }
                        if let Some(slot) = sources.get_mut(&client.texture_id)
                            && slot.mark_sampled(client.generation)
                        {
                            sampled_queued.push(client.texture_id);
                        }
                    }
                }
                if !sampled_queued.is_empty() {
                    self.note_sampled_queued_textures(sampled_queued);
                }
                if !holds.is_empty() {
                    let release_fence = match submitted.completion.as_ref() {
                        Some(fence) => match fence.as_fd().try_clone_to_owned() {
                            Ok(cloned) => Some(cloned),
                            Err(error) => {
                                warn!(%error, "could not duplicate retained replay fence; waiting on CPU for sampled buffers");
                                super::stagecraft::wait_completion(fence);
                                None
                            }
                        },
                        None => None,
                    };
                    let batch = SampledBufferHoldBatch {
                        holds: Some(holds),
                        pool: Arc::downgrade(&self.sampled_buffer_batch_pool),
                    };
                    self.publish_sampled_buffer_release(release_fence, Some(batch));
                }
                let rendered_at = self.render_audit.as_ref().map(|_| Instant::now());
                let Some(ready) = lock(&self.broker).complete_replay(
                    view_id,
                    framebuffer,
                    &frame_damage,
                    &buffer_damage,
                    FrameCompletion {
                        fence: submitted.completion,
                        rendered_at,
                        feedback,
                        direct,
                    },
                ) else {
                    error!(
                        view_id,
                        framebuffer, "retained replay could not finalize its broker slot"
                    );
                    lock(&self.broker).cancel_replay(view_id, framebuffer);
                    self.invalidate_retained_scenes(Some(view_id));
                    return None;
                };
                let _ = self.take_external_texture_damage(&damage_textures);
                Some(crate::flutter_runtime::RetainedReplayResult::Ready(ready))
            }
            Ok(ReplayOutcome::Unchanged { clients, credits }) => {
                let mut sampled_queued = Vec::new();
                {
                    let mut sources = lock(&self.external_texture_sources);
                    for client in clients.iter().chain(&credits) {
                        if let Some(slot) = sources.get_mut(&client.texture_id)
                            && slot.mark_sampled(client.generation)
                        {
                            sampled_queued.push(client.texture_id);
                        }
                    }
                }
                if !sampled_queued.is_empty() {
                    self.note_sampled_queued_textures(sampled_queued);
                }
                let _ = self.take_external_texture_damage(&damage_textures);
                lock(&self.broker).cancel_replay(view_id, framebuffer);
                Some(crate::flutter_runtime::RetainedReplayResult::Unchanged)
            }
            Ok(ReplayOutcome::Fallback) => {
                lock(&self.broker).cancel_replay(view_id, framebuffer);
                None
            }
            Err(error) => {
                lock(&self.retained_color_states).remove(&view_id);
                lock(&self.broker).cancel_replay(view_id, framebuffer);
                if composer.broken() {
                    error!(%error, "Stagecraft device lost during retained scene replay");
                } else {
                    warn!(%error, "Stagecraft retained scene replay failed; falling back to Flutter");
                }
                None
            }
        }
    }
}

/// Pure-Vulkan resolver for `SceneComposer::replay_retained`; forbids GLES
/// fallback copies so the compositor event loop thread never touches EGL/GLES.
struct ReplayResolver<'a> {
    handler: &'a FlutterGlHandler,
    slots: HashMap<i64, Option<SlotView>>,
    unit_damage: &'a [(i64, Vec<[f64; 4]>)],
}

impl Resolve for ReplayResolver<'_> {
    fn client(&mut self, texture_id: i64, bounds: Rect) -> Result<Client, Decline> {
        self.handler
            .composer_client_for_replay(texture_id, bounds, &mut self.slots)
    }

    fn copy(&mut self, _sampled: &SampledClient) -> Result<Option<Arc<Image>>, Decline> {
        Err("retained scene replay forbids GLES copy")
    }

    fn unit_damage(&self, texture_id: i64) -> Option<&[[f64; 4]]> {
        self.unit_damage
            .iter()
            .find(|(id, _)| *id == texture_id)
            .map(|(_, rects)| rects.as_slice())
    }
}

fn with_pending_acquires_for_clients(
    mut wait: Option<OwnedFd>,
    clients: &[SampledClient],
) -> Option<OwnedFd> {
    for client in clients {
        let ExternalTextureSource::Dmabuf {
            buffer_guard: Some(guard),
            ..
        } = &client.source
        else {
            continue;
        };
        let Some(fence) = guard.pending_acquire() else {
            continue;
        };
        let merged = match &wait {
            Some(earlier) => crate::client_release::merge(earlier, fence),
            None => fence.try_clone(),
        };
        match merged {
            Ok(merged) => wait = Some(merged),
            Err(error) => {
                warn!(%error, "could not wait for a client on the GPU during replay; waiting here");
                guard.wait_acquire();
            }
        }
    }
    wait
}

/// A texture's buffer, presentation and grade as a stage first saw them.
pub(super) type SlotView = (
    ExternalTextureSource,
    Option<denial_flutter_engine::ExternalTexturePresentation>,
    Option<Grade>,
);

/// The handler's side of one `stage`.
struct StageResolver<'a> {
    handler: &'a FlutterGlHandler,
    slots: HashMap<i64, Option<SlotView>>,
}

impl Drop for StageResolver<'_> {
    fn drop(&mut self) {
        self.slots.clear();
        if self.slots.capacity() > 0 {
            let mut scratch = lock(&self.handler.composer_stage_slots);
            if self.slots.capacity() > scratch.capacity() {
                *scratch = std::mem::take(&mut self.slots);
            }
        }
    }
}

impl Resolve for StageResolver<'_> {
    fn client(&mut self, texture_id: i64, bounds: Rect) -> Result<Client, Decline> {
        self.handler
            .composer_client(texture_id, bounds, &mut self.slots)
    }

    fn copy(&mut self, sampled: &SampledClient) -> Result<Option<Arc<Image>>, Decline> {
        self.handler.composer_convert(sampled, None)
    }
}

/// `wait`, and every client the submission samples whose commit applied
/// before its producer finished it (`ScanoutLatch`): the GPU waits for those
/// fences too. The cover a plane shows is not sampled. Should a merge fail,
/// the CPU waits for that client.
fn with_pending_acquires(
    mut wait: Option<OwnedFd>,
    staged: &Staged,
    direct: Option<&Direct>,
) -> Option<OwnedFd> {
    for client in &staged.clients {
        let ExternalTextureSource::Dmabuf {
            dmabuf,
            buffer_guard: Some(guard),
            ..
        } = &client.source
        else {
            continue;
        };
        if direct.is_some_and(|direct| direct.buffer.dmabuf == *dmabuf) {
            continue;
        }
        let Some(fence) = guard.pending_acquire() else {
            continue;
        };
        let merged = match &wait {
            Some(earlier) => crate::client_release::merge(earlier, fence),
            None => fence.try_clone(),
        };
        match merged {
            Ok(merged) => wait = Some(merged),
            Err(error) => {
                warn!(%error, "could not wait for a client on the GPU; waiting here");
                guard.wait_acquire();
            }
        }
    }
    wait
}

/// `DENIAL_VULKAN_FORCE_FALLBACK=N`: every Nth scene of the Vulkan shell is
/// declined, so the engine composes it itself. A debugging switch for that
/// path, which real frames take only when the composer cannot draw one.
fn forced_fallback(source: &SceneSource<'_>) -> bool {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static EVERY: OnceLock<u64> = OnceLock::new();
    static SCENES: AtomicU64 = AtomicU64::new(0);
    let every = *EVERY.get_or_init(|| {
        std::env::var("DENIAL_VULKAN_FORCE_FALLBACK")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    });
    every != 0 && !source.engine_composed() && SCENES.fetch_add(1, Ordering::Relaxed) % every == 0
}

/// Whether an exact copy of a client's buffer needs half floats: anything
/// but 8-bit RGB channels (deeper or shallower channels, YUV) would change
/// in an RGBA8 copy.
fn deep_source(source: &ExternalTextureSource) -> bool {
    let ExternalTextureSource::Dmabuf { dmabuf, .. } = source else {
        return false;
    };
    !matches!(
        dmabuf.format().code,
        Fourcc::Argb8888
            | Fourcc::Xrgb8888
            | Fourcc::Abgr8888
            | Fourcc::Xbgr8888
            | Fourcc::Rgba8888
            | Fourcc::Rgbx8888
            | Fourcc::Bgra8888
            | Fourcc::Bgrx8888
            | Fourcc::Rgb888
            | Fourcc::Bgr888
            | Fourcc::R8
            | Fourcc::Gr88
            | Fourcc::Rg88
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use denial_stagecraft::plane_candidates::{Cover, PlaneBuffer};
    use smithay::backend::allocator::dmabuf::{Dmabuf, DmabufFlags};
    use smithay::backend::allocator::{Fourcc, Modifier};

    fn make_direct(
        overlay: Option<[i32; 4]>,
        strip: Option<[i32; 4]>,
        underlay: Option<(usize, u64)>,
    ) -> Direct {
        let mut builder = Dmabuf::builder(
            (256, 256),
            Fourcc::Xrgb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        assert!(builder.add_plane(fd, 0, 256 * 4));
        let cover = Cover::Buffer {
            buffer: PlaneBuffer {
                dmabuf: builder.build().unwrap(),
                guard: None,
                source: [0.0, 0.0, 256.0, 256.0],
                target: [0, 0, 256, 256],
                ycbcr: None,
            },
            above: 1,
            overlay: Some([0, 0, 256, 256]),
            overlay_extra: None,
            strip: None,
            cover_layer: None,
            cover_over_material: false,
            underlay: Some((1, 0x1)),
            glass: 0,
            reads: [0; 4],
            cursor: false,
            held: false,
        };
        let mut direct = cover
            .direct((256, 256), true, true)
            .expect("base direct template");
        direct.overlay = overlay;
        direct.strip = strip;
        direct.underlay = underlay;
        direct.transparent = overlay.is_some();
        direct
    }

    #[test]
    fn direct_retains_color_state_for_composed_strip_and_underlay_only() {
        let whole = [0, 0, 256, 256];
        let strip = [0, 224, 256, 256];

        assert!(direct_retains_color_state(None));
        assert!(direct_retains_color_state(Some(&make_direct(
            Some(strip),
            Some(strip),
            None
        ))));
        assert!(direct_retains_color_state(Some(&make_direct(
            Some(whole),
            None,
            Some((1, 0x1234))
        ))));

        assert!(!direct_retains_color_state(Some(&make_direct(
            None, None, None
        ))));
        assert!(!direct_retains_color_state(Some(&make_direct(
            Some(strip),
            None,
            None
        ))));
        assert!(!direct_retains_color_state(Some(&make_direct(
            None,
            None,
            Some((1, 0x1234))
        ))));
    }
}
