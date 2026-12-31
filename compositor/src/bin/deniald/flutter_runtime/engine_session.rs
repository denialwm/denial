//! Flutter engine startup, input ingress, lifecycle, and task reception.

use std::ffi::OsStr;

use super::*;

#[cfg(test)]
#[path = "engine_session/tests.rs"]
mod tests;

/// Unstarted renderer, including the actual contexts and complete FBO table.
/// Consuming this transfers those resources to an engine without another import.
/// Dropping an unused preparation releases them through FlutterGlHandler::drop.
pub(crate) struct PreparedFlutterRenderer {
    handler: Arc<FlutterGlHandler>,
    configuration: PreparedRendererConfiguration,
}

#[derive(Debug, PartialEq, Eq)]
struct PreparedOutputPool {
    output_id: OutputId,
    render_view_id: RenderViewId,
    configuration_generation: u64,
    size: PixelSize,
    initial_scanout: usize,
    // Keep the native allocations alive and compare their identity, not just
    // dimensions/format: a newly allocated pool requires newly imported FBOs.
    dmabufs: Vec<(Dmabuf, Option<Dmabuf>)>,
    overlays: Vec<Option<Dmabuf>>,
    transfer_ids: Vec<usize>,
}

#[derive(Debug, PartialEq, Eq)]
struct PreparedRendererConfiguration {
    pools: Vec<PreparedOutputPool>,
    desktop_size: PixelSize,
    offscreen_blit: bool,
}

impl PreparedRendererConfiguration {
    fn new(
        pools: &[OutputRenderTargetPool<'_>],
        desktop_size: PixelSize,
        offscreen_blit: bool,
    ) -> Self {
        Self {
            pools: pools
                .iter()
                .map(|pool| PreparedOutputPool {
                    output_id: pool.output_id,
                    render_view_id: pool.render_view_id,
                    configuration_generation: pool.configuration_generation,
                    size: pool.size,
                    initial_scanout: pool.initial_scanout,
                    transfer_ids: pool
                        .transfers
                        .iter()
                        .map(|target| {
                            target
                                .as_ref()
                                .map_or(0, |target| Arc::as_ptr(target) as usize)
                        })
                        .collect(),
                    dmabufs: pool
                        .dmabufs
                        .iter()
                        .map(|(scanout, render)| ((*scanout).clone(), render.map(Clone::clone)))
                        .collect(),
                    overlays: pool
                        .overlays
                        .iter()
                        .map(|overlay| overlay.map(Clone::clone))
                        .collect(),
                })
                .collect(),
            desktop_size,
            offscreen_blit,
        }
    }

    fn validate(&self, expected: &Self) -> Result<(), Box<dyn Error>> {
        if self != expected {
            return Err("prepared Flutter renderer does not match the runtime output pools or configuration".into());
        }
        Ok(())
    }
}

impl PreparedFlutterRenderer {
    pub(crate) fn new<'a>(
        shared_context: &EGLContext,
        output_pools: impl IntoIterator<Item = OutputRenderTargetPool<'a>>,
        desktop_size: PixelSize,
        offscreen_blit: bool,
        events: Sender<RuntimeEvent>,
    ) -> Result<Self, Box<dyn Error>> {
        let output_pools = output_pools.into_iter().collect::<Vec<_>>();
        let configuration =
            PreparedRendererConfiguration::new(&output_pools, desktop_size, offscreen_blit);
        let render_context =
            egl_context::LazySharedEglContext::new_deferred("Flutter raster", shared_context);
        let resource_context =
            egl_context::LazySharedEglContext::new_deferred("Flutter resource", shared_context);
        let handler = FlutterGlHandler::new(
            render_context,
            resource_context,
            output_pools,
            desktop_size,
            offscreen_blit,
            events,
            0,
        )?;
        Ok(Self {
            handler,
            configuration,
        })
    }

    fn into_handler(
        mut self,
        expected: &PreparedRendererConfiguration,
        generation: u64,
        scan_vm_service_uri: bool,
    ) -> Result<Arc<FlutterGlHandler>, Box<dyn Error>> {
        self.configuration.validate(expected)?;
        // No engine or callback can own this handler yet. Assign the generation
        // only at handoff, before it becomes visible to Flutter's threads.
        let handler =
            Arc::get_mut(&mut self.handler).ok_or("prepared Flutter renderer is already shared")?;
        handler.assign_generation(generation);
        handler.assign_scan_vm_service_uri(scan_vm_service_uri);
        *lock(&self.handler.completion_owner) = Arc::downgrade(&self.handler);
        info!(
            generation,
            "starting Flutter with retained prepared output targets"
        );
        Ok(self.handler)
    }
}

/// The launcher's half of an engine start: which bundle runs, and the session
/// services the engine stays wired to for its whole life.
pub(crate) struct FlutterLaunch<'a> {
    pub(crate) factory: &'a FlutterRuntimeFactory,
    pub(crate) generation: u64,
    pub(crate) offscreen_blit: bool,
    pub(crate) events: Sender<RuntimeEvent>,
    pub(crate) authentication: Arc<crate::authentication::AuthenticationController>,
    pub(crate) clipboard: crate::clipboard::ClipboardManager,
    pub(crate) work_area: crate::options::WorkAreaOptions,
    pub(crate) wayland_display: Option<OsString>,
    pub(crate) x11_display: Option<OsString>,
    pub(crate) output_control_socket: Option<OsString>,
}

impl FlutterRuntime {
    pub(crate) fn start<'a>(
        launch: FlutterLaunch<'_>,
        shared_context: &EGLContext,
        output_pools: impl IntoIterator<Item = OutputRenderTargetPool<'a>>,
        snapshot: &TopologySnapshot,
        atlas: &AtlasPlan,
        refresh_millihz: u32,
        prepared: Option<PreparedFlutterRenderer>,
    ) -> Result<Self, Box<dyn Error>> {
        let FlutterLaunch {
            factory,
            generation,
            offscreen_blit,
            events,
            authentication,
            clipboard,
            work_area,
            wayland_display,
            x11_display,
            output_control_socket,
        } = launch;
        let wire = WireBridge::new(snapshot, atlas, work_area)?;
        let render_outputs = atlas
            .render_outputs(snapshot)
            .ok_or("Flutter render outputs do not match the topology snapshot")?;
        let runtime_render_outputs = render_outputs
            .iter()
            .map(|output| {
                let atlas_output = atlas
                    .outputs
                    .iter()
                    .find(|candidate| candidate.id == output.output_id)
                    .expect("validated render output is absent from its atlas");
                let snapshot_output = snapshot
                    .outputs
                    .iter()
                    .find(|candidate| candidate.id == output.output_id)
                    .expect("validated render output is absent from its topology");
                RuntimeRenderOutput {
                    output_id: output.output_id,
                    render_view_id: output.render_view_id,
                    configuration_generation: output.configuration_generation,
                    target_size: output.target_size,
                    transform: snapshot_output.transform,
                    logical_x: atlas_output.logical_rect.x - atlas.logical_origin.0,
                    logical_y: atlas_output.logical_rect.y - atlas.logical_origin.1,
                    logical_width: atlas_output.logical_rect.width,
                    logical_height: atlas_output.logical_rect.height,
                }
            })
            .collect::<Vec<_>>();
        let output_pools = output_pools.into_iter().collect::<Vec<_>>();
        let expected =
            PreparedRendererConfiguration::new(&output_pools, atlas.pixel_size, offscreen_blit);
        let prepared = match prepared {
            Some(prepared) => prepared,
            None => PreparedFlutterRenderer::new(
                shared_context,
                output_pools,
                atlas.pixel_size,
                offscreen_blit,
                events,
            )?,
        };
        let handler = prepared.into_handler(
            &expected,
            generation,
            factory.project.runtime.exposes_vm_service(),
        )?;
        // The engine before this one is gone, and with it the last frame of any
        // output that left.
        crate::client_visibility::retain_views(|view_id| {
            runtime_render_outputs
                .iter()
                .any(|output| output.render_view_id.get() == view_id)
        });
        // The output pools are already built: an HDR output among them makes
        // the scene extended, and Impeller must keep its range.
        let project = EngineProject {
            float_color: crate::output_color::scene_encoding().extended,
            persistent_cache_path: resolve_impeller_cache_dir(),
            ..factory.project.clone()
        };
        let host = EngineHost::start_with_library_and_priority_setter(
            &project,
            handler.clone(),
            Arc::clone(&factory.library),
            Some(crate::cpu_scheduling::set_flutter_thread_priority),
        )?;
        host.engine()
            .register_external_texture(cursor_scene::TEXTURE)?;
        if let Some(locale) = locale_from_environment(|name| std::env::var(name).ok()) {
            host.engine()
                .update_locales(std::slice::from_ref(&locale))?;
        }
        let refresh_hz = f64::from(refresh_millihz) / 1_000.0;
        let device_pixel_ratio = f64::from(atlas.engine_scale_120) / f64::from(SCALE_BASE);
        host.engine().notify_displays(
            sys::FlutterEngineDisplaysUpdateType_kFlutterEngineDisplaysUpdateTypeStartup,
            &[sys::FlutterEngineDisplay {
                struct_size: mem::size_of::<sys::FlutterEngineDisplay>(),
                display_id: 0,
                single_display: true,
                refresh_rate: refresh_hz,
                width: atlas.pixel_size.width as usize,
                height: atlas.pixel_size.height as usize,
                device_pixel_ratio,
            }],
        )?;
        host.engine()
            .send_window_metrics(&sys::FlutterWindowMetricsEvent {
                struct_size: mem::size_of::<sys::FlutterWindowMetricsEvent>(),
                width: atlas.pixel_size.width as usize,
                height: atlas.pixel_size.height as usize,
                pixel_ratio: device_pixel_ratio,
                display_id: 0,
                view_id: 0,
                ..sys::FlutterWindowMetricsEvent::default()
            })?;
        let render_outputs = render_outputs
            .into_iter()
            .map(|output| RenderOutput {
                render_view_id: output.render_view_id.get(),
                configuration_generation: output.configuration_generation,
                source_physical_x: f64::from(output.source_rect.x),
                source_physical_y: f64::from(output.source_rect.y),
                source_physical_width: f64::from(output.source_rect.width),
                source_physical_height: f64::from(output.source_rect.height),
                target_width: output.target_size.width as usize,
                target_height: output.target_size.height as usize,
                scale_120: output.scale_120,
                source_to_target_transform: RenderOutputTransform {
                    scale_x: output.source_to_target_transform.scale_x,
                    skew_x: output.source_to_target_transform.skew_x,
                    translate_x: output.source_to_target_transform.translate_x,
                    skew_y: output.source_to_target_transform.skew_y,
                    scale_y: output.source_to_target_transform.scale_y,
                    translate_y: output.source_to_target_transform.translate_y,
                },
            })
            .collect::<Vec<_>>();
        host.engine().set_render_outputs(&render_outputs)?;
        let render_output_count = render_outputs.len();
        let frame_interval = Duration::from_secs_f64(1.0 / refresh_hz.max(1.0));
        info!(
            bundle = %factory.bundle.display(),
            refresh_hz,
            width = atlas.pixel_size.width,
            height = atlas.pixel_size.height,
            device_pixel_ratio,
            native_fence = true,
            resource_cache_max_mib =
                factory.project.resource_cache_max_bytes_threshold / (1024 * 1024),
            output_targets = render_outputs.len(),
            render_completion = host.engine().supports_render_completion(),
            "started Rust Flutter embedder with native physical-output raster targets"
        );
        Ok(Self {
            host: Some(host),
            handler,
            wire,
            text_input: text_input::TextInputPlugin::default(),
            unanswered_key_events: VecDeque::new(),
            platform: platform::PlatformPlugin::new(clipboard.clone()),
            mouse_cursor: mouse_cursor::MouseCursorPlugin::default(),
            clipboard,
            published_clipboard_revision: 0,
            published_weather_revision: 0,
            published_rotation_offer: 0,
            accepted_rotation_offer: None,
            lock_camera_request: None,
            published_lock_camera: crate::lock_camera::CLOSED_PACKET,
            pending_stay_awake: None,
            published_stay_awake: false,
            system_commands: system_command::SystemCommandHandler::new(
                wayland_display,
                x11_display,
                output_control_socket,
            ),
            authentication,
            pending_audio_requests: VecDeque::with_capacity(16),
            pending_brightness_requests: VecDeque::with_capacity(16),
            pending_flashlight_requests: VecDeque::with_capacity(8),
            pending_activation_tokens: VecDeque::with_capacity(MAX_PENDING_ACTIVATION_TOKENS),
            pending_software_dimming_requests: VecDeque::with_capacity(16),
            pending_ui_development_commands: VecDeque::with_capacity(8),
            input_deck_commands: VecDeque::new(),
            shell_drop_reply: None,
            input_deck_snapshot: None,
            pending_idle_policy: None,
            pending_display_power: None,
            pending_ambient_display_ready: false,
            pending_ambient_display_redraw: false,
            backdrop_sampling: false,
            pending_backdrop_redraw: false,
            pending_user_verification: VecDeque::new(),
            pending_vm_service_uri: None,
            generation,
            scheduled_tasks: BinaryHeap::with_capacity(INITIAL_PLATFORM_TASK_BATCH_CAPACITY),
            platform_task_scratch: Vec::with_capacity(INITIAL_PLATFORM_TASK_BATCH_CAPACITY),
            next_platform_task_order: 0,
            registered_external_textures: HashSet::default(),
            scene_texture_ids: HashSet::default(),
            cursor_texture_ids: HashSet::default(),
            retired_cursor_texture_ids: BTreeMap::new(),
            cursor_epoch: 0,
            cursor_scene: cursor_scene::CursorScene::new(project.assets.clone()),
            cursor_output: None,
            render_outputs: runtime_render_outputs,
            render_output_configuration: render_outputs,
            output_rotation: None,
            render_output_ffi_scratch: RenderOutputFfiScratch::with_capacity(render_output_count),
            texture_output_membership: HashMap::default(),
            pending_output_updates: BTreeMap::new(),
            changed_texture_scratch: Vec::new(),
            render_view_scratch: Vec::with_capacity(render_output_count),
            render_texture_scratch: Vec::new(),
            scene_change_scratch: Vec::new(),
            pending_shell_hint: None,
            screenshot_texture_id: None,
            scene_texture_id_scratch: Vec::new(),
            window_close_texture_leases: WindowCloseTextureLeases::default(),
            retiring_native_textures: HashMap::default(),
            pending_frame_texture_ids: Vec::new(),
            pointer_event_scratch: Vec::with_capacity(64),
            key_event_scratch: Vec::with_capacity(160),
            device_pixel_ratio,
            frame_interval,
            kms_frame_clock_enabled: false,
            outputs_visible: None,
            lock_frame_gate: lock_frame::LockFrameGate::default(),
            fingerprint_scene: fingerprint_scene::FingerprintScene::default(),
            published_text_input_state: None,
            frame_ready_observed: false,
            first_frame_received: false,
            last_vsync_target_nanos: 0,
            last_pointer_timestamp_micros: 0,
            touch_timing: input::TouchTimingAudit::default(),
        })
    }

    /// Delivers one bounded input batch and leaves the rest queued in order.
    /// Motion is already latest-only within each semantic tail; limiting the
    /// batch keeps an input flood from monopolizing the compositor between
    /// physical display deadlines without dropping transitions.
    pub fn process_input_batch(&mut self, input: &mut InputQueue) -> Result<bool, Box<dyn Error>> {
        if input.events.is_empty() {
            return Ok(false);
        }
        let engine_now = usize::try_from(self.host().engine().current_time_nanos() / 1_000)
            .unwrap_or(usize::MAX);
        // The engine consumes this slice synchronously. Reuse its backing
        // allocation because libinput commonly wakes us once per pointer
        // sample, which otherwise causes one allocator round-trip per event.
        let mut pointer_events = mem::take(&mut self.pointer_event_scratch);
        pointer_events.clear();
        pointer_events.reserve(
            input
                .events
                .len()
                .min(MAX_INPUT_EVENTS_PER_COMPOSITOR_ITERATION),
        );
        let mut key_message = mem::take(&mut self.key_event_scratch);
        let mut last_pointer_point = None;
        for _ in 0..MAX_INPUT_EVENTS_PER_COMPOSITOR_ITERATION {
            let Some(event) = input.events.pop_front() else {
                break;
            };
            match event {
                InputRecord::Pointer(event) => {
                    last_pointer_point = Some((event.x, event.y));
                    // Prefer the device's sample time, which Flutter's touch
                    // resampling and velocity tracking interpolate against.
                    // Never stamp the future, and keep the stamps strictly
                    // increasing across devices as before.
                    let sampled_at = event
                        .sampled_at_micros
                        .and_then(|micros| usize::try_from(micros).ok());
                    let timestamp = sampled_at
                        .map_or(engine_now, |micros| micros.min(engine_now))
                        .max(self.last_pointer_timestamp_micros.saturating_add(1));
                    if let Some(sampled_at) = sampled_at {
                        self.touch_timing
                            .record(event.device, event.phase, sampled_at, engine_now);
                    }
                    pointer_events.push(sys::FlutterPointerEvent {
                        struct_size: mem::size_of::<sys::FlutterPointerEvent>(),
                        phase: event.phase,
                        timestamp,
                        x: event.x,
                        y: event.y,
                        device: event.device,
                        signal_kind: event.signal_kind,
                        scroll_delta_x: flutter_physical_scroll_delta(
                            event.scroll_x,
                            self.device_pixel_ratio,
                        ),
                        scroll_delta_y: flutter_physical_scroll_delta(
                            event.scroll_y,
                            self.device_pixel_ratio,
                        ),
                        pan_x: flutter_physical_scroll_delta(event.pan_x, self.device_pixel_ratio),
                        pan_y: flutter_physical_scroll_delta(event.pan_y, self.device_pixel_ratio),
                        scale: event.scale,
                        rotation: event.rotation,
                        device_kind: event.device_kind,
                        buttons: event.buttons,
                        view_id: 0,
                        ..sys::FlutterPointerEvent::default()
                    });
                    self.last_pointer_timestamp_micros = timestamp;
                }
                InputRecord::Keyboard(event) => {
                    self.flush_pointer_events(&mut pointer_events)?;
                    self.send_flutter_keyboard_record(event, &mut key_message)?;
                }
            }
        }
        self.flush_pointer_events(&mut pointer_events)?;
        if let Some((x, y)) = last_pointer_point {
            self.note_shell_hint_physical_point(x, y);
        }
        self.pointer_event_scratch = pointer_events;
        self.key_event_scratch = key_message;
        Ok(!input.events.is_empty())
    }

    /// Retires raster-completion wakeups before ordinary Flutter messages.
    /// The raster thread publishes the completed target before sending this
    /// event, so observing it here makes that target available to the KMS lane
    /// without running platform tasks, settings, or other callback traffic.
    pub fn observe_frame_ready_events(&mut self, events: &mut Vec<RuntimeEvent>) {
        let generation = self.generation;
        let mut observed = false;
        events.retain(|event| match event {
            RuntimeEvent::FrameReady {
                generation: event_generation,
            } if *event_generation == generation => {
                observed = true;
                false
            }
            _ => true,
        });
        if observed {
            self.handler.acknowledge_frame_ready();
            self.frame_ready_observed = true;
            self.first_frame_received = true;
        }
    }

    pub(super) fn send_flutter_keyboard_record(
        &mut self,
        event: KeyboardRecord,
        key_message: &mut Vec<u8>,
    ) -> Result<(), Box<dyn Error>> {
        encode_key_event(event, key_message);
        self.host()
            .send_key_event(FLUTTER_KEY_EVENT_CHANNEL, key_message)?;
        self.unanswered_key_events.push_back(event);
        Ok(())
    }

    /// The framework answered the oldest key event still waiting. A key a
    /// widget handled, such as Ctrl+Backspace through the shell's text
    /// editing shortcuts, is done; one it did not handle is typed into the
    /// focused field here, as Flutter's own Linux embedder does. Waiting for
    /// the answer keeps the two from editing the same text twice.
    fn finish_key_event(&mut self, handled: bool) -> Result<(), Box<dyn Error>> {
        let Some(event) = self.unanswered_key_events.pop_front() else {
            return Ok(());
        };
        if handled
            || !event.pressed
            || (event.unicode != 0 && event.modifiers & (GLFW_MOD_CONTROL | GLFW_MOD_ALT) != 0)
        {
            return Ok(());
        }
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let text_messages = self.text_input.on_key_pressed(event.keycode, event.unicode);
        for message in text_messages {
            engine.send_platform_message(text_input::CHANNEL, message)?;
        }
        Ok(())
    }

    pub(super) fn flush_pointer_events(
        &self,
        events: &mut Vec<sys::FlutterPointerEvent>,
    ) -> Result<(), EngineError> {
        if !events.is_empty() {
            self.host().engine().send_pointer_events(events)?;
            events.clear();
        }
        Ok(())
    }

    pub fn process_events(
        &mut self,
        events: impl IntoIterator<Item = RuntimeEvent>,
    ) -> Result<(), Box<dyn Error>> {
        for event in events {
            match event {
                RuntimeEvent::PlatformTasksReady { generation }
                    if generation == self.generation =>
                {
                    self.receive_platform_tasks()?;
                }
                RuntimeEvent::Engine {
                    generation,
                    event: EngineEvent::Vsync(baton),
                } if generation == self.generation => {
                    if !self.kms_frame_clock_enabled {
                        if !self.handler.try_request_frame() {
                            return Err(
                                "Flutter requested a timed vsync while its producer was busy"
                                    .into(),
                            );
                        }
                        self.collect_external_texture_updates();
                        if let Err(error) = self.publish_external_texture_transaction() {
                            self.handler.cancel_requested_frame();
                            return Err(error);
                        }
                        if let Err(error) = self
                            .host()
                            .engine()
                            .on_vsync_after(baton, self.frame_interval)
                        {
                            self.handler.cancel_requested_frame();
                            return Err(error.into());
                        }
                        self.handler.complete_vsync(baton);
                    }
                }
                RuntimeEvent::Engine {
                    generation,
                    event: EngineEvent::PlatformMessage(message),
                } if generation == self.generation => {
                    self.handle_platform_message(message)?;
                }
                RuntimeEvent::Engine {
                    generation,
                    event: EngineEvent::KeyEventReply { handled },
                } if generation == self.generation => {
                    self.finish_key_event(handled)?;
                }
                RuntimeEvent::FrameReady { generation } if generation == self.generation => {
                    self.handler.acknowledge_frame_ready();
                    self.frame_ready_observed = true;
                    self.first_frame_received = true;
                }
                RuntimeEvent::QueueOverflow { generation, queue }
                    if generation == self.generation =>
                {
                    return Err(format!("Flutter {queue} queue exceeded its safety limit").into());
                }
                RuntimeEvent::FatalRender { generation, reason }
                    if generation == self.generation =>
                {
                    return Err(reason.into());
                }
                RuntimeEvent::VmServiceUri { generation, uri } if generation == self.generation => {
                    self.pending_vm_service_uri = Some(uri);
                }
                RuntimeEvent::Engine { .. }
                | RuntimeEvent::PlatformTasksReady { .. }
                | RuntimeEvent::QueueOverflow { .. }
                | RuntimeEvent::FatalRender { .. }
                | RuntimeEvent::VmServiceUri { .. }
                | RuntimeEvent::FrameReady { .. }
                | RuntimeEvent::SampledBuffersReady { .. } => {}
            }
        }
        self.run_due_tasks()?;
        if !self.window_close_texture_leases.is_empty() {
            self.expire_window_close_texture_leases()?;
        }
        if !self.retiring_native_textures.is_empty() {
            self.expire_retiring_native_textures(Instant::now())?;
        }
        if self.authentication.has_pending_events() {
            self.publish_authentication_events()?;
        }
        self.synchronize_lock_frame()?;
        Ok(())
    }

    pub(super) fn publish_authentication_events(&mut self) -> Result<(), Box<dyn Error>> {
        while let Some(event) = self.authentication.try_event() {
            self.host()
                .engine()
                .send_platform_message(crate::authentication::STATE_CHANNEL, &event.encode())?;
        }
        Ok(())
    }

    pub(super) fn receive_platform_tasks(&mut self) -> Result<(), Box<dyn Error>> {
        self.handler
            .take_platform_tasks(&mut self.platform_task_scratch);
        for PendingPlatformTask { task, permit } in self.platform_task_scratch.drain(..) {
            let order = self.next_platform_task_order;
            self.next_platform_task_order = order
                .checked_add(1)
                .ok_or("Flutter platform task ordering sequence exhausted")?;
            self.scheduled_tasks.push(QueuedPlatformTask {
                task,
                permit,
                order,
            });
        }
        Ok(())
    }

    /// How long the loop may sleep before the runtime has timed work: the
    /// next platform task, or a close-frame lease or texture retirement that
    /// runs out. New tasks wake the loop through `PlatformTasksReady`.
    pub fn next_dispatch_timeout(&self, now: Instant) -> Duration {
        let task = if self.scheduled_tasks.is_empty() {
            None
        } else {
            let engine_now = self.host().engine().current_time_nanos();
            platform_task_dispatch_timeout(&self.scheduled_tasks, engine_now)
        };
        let expiry = self
            .window_close_texture_leases
            .next_expiry()
            .into_iter()
            .chain(self.cursor_scene.deadline)
            .chain(self.retiring_native_textures.values().copied())
            .chain(self.backdrop_sample_catch_up_at())
            .min()
            .map(|deadline| deadline.saturating_duration_since(now));
        task.into_iter()
            .chain(expiry)
            .min()
            .unwrap_or(Duration::MAX)
    }

    pub fn take_ready_frame(
        &mut self,
        output_available: impl FnMut(OutputId) -> bool,
    ) -> Option<ReadyOutputFrame> {
        if !self.frame_ready_observed {
            return None;
        }
        let ready = self.handler.take_ready_frame(output_available);
        self.frame_ready_observed = self.handler.has_ready_frames();
        ready
    }

    /// Queues a compositor-thread retained scene replay frame for handoff once
    /// the output's Ready slot opens under `DENIAL_RENDER_AHEAD`.
    pub(crate) fn enqueue_retained_ready_frame(&mut self, ready: ReadyOutputFrame) {
        self.handler.enqueue_ready_frame(ready);
        self.frame_ready_observed = true;
    }

    pub fn take_noop_renders(&mut self, complete: impl FnMut(OutputId, u64)) {
        self.handler.take_noop_renders(complete);
        self.frame_ready_observed = self.handler.has_ready_frames();
    }

    pub fn enable_kms_frame_clock(&mut self) {
        self.kms_frame_clock_enabled = true;
    }

    /// Mirrors physical desktop visibility into Flutter's standard lifecycle.
    ///
    /// A desktop whose outputs are all powered off is equivalent to a hidden
    /// desktop window: the framework retains widget state and timers while
    /// disabling frame production until visibility is restored.
    pub fn set_outputs_visible(&mut self, visible: bool) -> Result<(), Box<dyn Error>> {
        if self.outputs_visible == Some(visible) {
            return Ok(());
        }
        let state = if visible {
            FLUTTER_LIFECYCLE_RESUMED
        } else {
            FLUTTER_LIFECYCLE_HIDDEN
        };
        self.host()
            .engine()
            .send_platform_message(FLUTTER_LIFECYCLE_CHANNEL, state)?;
        self.outputs_visible = Some(visible);
        crate::cpu_scheduling::outputs_visible(visible);
        info!(
            visible,
            lifecycle = std::str::from_utf8(state).unwrap_or("unknown"),
            "synchronized Flutter desktop visibility"
        );
        Ok(())
    }
}

fn gpu_cache_dir_from(
    gpu_cache_dir: Option<&OsStr>,
    xdg_cache_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = gpu_cache_dir
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(dir);
    }
    let base = xdg_cache_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".cache"))
        })?;
    Some(base.join("denial"))
}

fn prepare_impeller_cache_dir(
    gpu_cache_dir: Option<&OsStr>,
    xdg_cache_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let path = gpu_cache_dir_from(gpu_cache_dir, xdg_cache_home, home)?.join("impeller");
    if path.is_dir() {
        return Some(path);
    }
    match std::fs::create_dir_all(&path) {
        Ok(()) => Some(path),
        Err(error) => {
            debug!(
                path = %path.display(),
                %error,
                "could not prepare Flutter Impeller persistent cache directory; continuing without persistent cache"
            );
            None
        }
    }
}

fn resolve_impeller_cache_dir() -> Option<PathBuf> {
    prepare_impeller_cache_dir(
        std::env::var_os("DENIAL_GPU_CACHE_DIR").as_deref(),
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}
