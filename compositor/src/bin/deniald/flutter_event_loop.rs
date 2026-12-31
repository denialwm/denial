//! Bounded calloop dispatch for Flutter, Wayland, KMS, and control-plane events.

use super::kms_pipeline::{
    HotplugRequest, ResidentModeRequest, apply_hotplug_topology, apply_resident_mode_topology,
};
use super::kms_session::{
    log_shutdown, recover_stalled_kms_presentation, service_session_lifecycle,
};
use super::*;
use output_apply::output_properties_changed;
use reconfiguration::{OutputTopologyObservation, take_topology_reconfiguration_request};
use smithay::reexports::calloop::channel::{Event as ChannelEvent, channel};
use smithay::reexports::calloop::ping::make_ping;

#[path = "flutter_event_loop/frames.rs"]
mod frames;
#[path = "flutter_event_loop/output_apply.rs"]
mod output_apply;
#[path = "flutter_event_loop/reconfiguration.rs"]
mod reconfiguration;
#[path = "flutter_event_loop/screenshots.rs"]
mod screenshots;
#[path = "flutter_event_loop/services.rs"]
mod services;

const BACKGROUND_SERVICE_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);
const BACKGROUND_MAINTENANCE_INTERVAL: Duration = Duration::from_millis(100);
const STARTUP_HEAP_TRIM_DELAY: Duration = Duration::from_secs(5);

/// Decides when to return freed glibc arena pages to the kernel: once after
/// startup settles on a quiescent turn, and on every transition to DPMS-off.
struct HeapTrimPolicy {
    startup_trim_at: Option<Instant>,
    any_output_powered: bool,
}

impl HeapTrimPolicy {
    fn new(started: Instant, any_output_powered: bool) -> Self {
        Self {
            startup_trim_at: started.checked_add(STARTUP_HEAP_TRIM_DELAY),
            any_output_powered,
        }
    }

    fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        match self.startup_trim_at {
            Some(trim_at) if trim_at > now => timeout.min(trim_at.saturating_duration_since(now)),
            _ => timeout,
        }
    }

    fn should_trim(&mut self, now: Instant, frames_wanted: bool, any_powered: bool) -> bool {
        let transitioned_to_dpms_off = self.any_output_powered && !any_powered;
        self.any_output_powered = any_powered;
        let startup_due = !frames_wanted
            && self
                .startup_trim_at
                .is_some_and(|trim_at| now >= trim_at);
        if transitioned_to_dpms_off || startup_due {
            self.startup_trim_at = None;
            true
        } else {
            false
        }
    }
}

/// Runs a background check after the loop wakes, at most once per interval
/// unless urgent work bypasses the cooldown.
///
/// The loop has no periodic tick: it wakes for its sources, for deadlines it
/// knows of, and for workers through `loop_wake`; non-urgent event bursts
/// never arm a trailing idle timer.
struct Cadence {
    interval: Duration,
    next: Option<Instant>,
}

impl Cadence {
    const fn new(interval: Duration) -> Self {
        Self {
            interval,
            next: None,
        }
    }

    /// Notes a loop iteration and says whether the check runs in it.
    fn turn(&mut self, now: Instant, urgent: bool) -> bool {
        let due = urgent || self.next.is_none_or(|next| now >= next);
        if due {
            self.next = now.checked_add(self.interval);
        }
        due
    }
}

/// Shell services, and the idle and DPMS evaluation.
struct BackgroundCadences {
    services: Cadence,
    maintenance: Cadence,
}

impl BackgroundCadences {
    const fn new() -> Self {
        Self {
            services: Cadence::new(BACKGROUND_SERVICE_INTERVAL),
            maintenance: Cadence::new(BACKGROUND_MAINTENANCE_INTERVAL),
        }
    }
}

fn interactive_service_work_pending(events: &RuntimeState, now: Instant) -> bool {
    !events.plugin_actions.pending.is_empty()
        || !events.pending_shell_actions.is_empty()
        || !events.pending_shortcut_launches.is_empty()
        || !events.window_events.pending.is_empty()
        || !events.pending_notification_events.is_empty()
        || !events.control.system.is_empty()
        || !events.control.settings.is_empty()
        || events
            .control
            .system_waits
            .iter()
            .any(|wait| now >= wait.expires_at())
        || events.settings_external_change_pending
        || events.charge_hold.changed
        || events.weather.has_pending_update()
        || events.fcitx_keyboard.has_pending_update()
        || events.pending_text_prediction.is_some()
        || events
            .wayland
            .as_ref()
            .is_some_and(wayland_frontend::WaylandFrontend::has_shell_drop_events)
        || events
            .wayland
            .as_ref()
            .is_some_and(wayland_frontend::WaylandFrontend::has_widget_events)
}

fn output_transaction_waiting(
    ready_output_apply: bool,
    pending_output_apply: bool,
    resident_geometry_reconfigure_requested: bool,
) -> bool {
    ready_output_apply || pending_output_apply || resident_geometry_reconfigure_requested
}

fn gamma_topology_changed<T: Copy + PartialEq>(
    known: Option<&[T]>,
    current: impl ExactSizeIterator<Item = T>,
) -> bool {
    known.is_none_or(|known| known.len() != current.len() || known.iter().copied().ne(current))
}

fn gamma_work_pending(
    topology_changed: bool,
    internal_request: bool,
    external_request: bool,
    force_reapply: bool,
) -> bool {
    topology_changed || internal_request || external_request || force_reapply
}

fn create_frame_schedulers(
    drm: &DrmDevice,
    volition_events: &output_scheduler::VolitionEvents,
    scanouts: &[Scanout],
    swapchain: &RenderSwapchains,
    flutter: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<
    (
        output_scheduler::OutputScheduler,
        frame_scheduler::FrameScheduler,
    ),
    Box<dyn Error>,
> {
    // Refresh this CRTC timing policy at every initial/modeset/recovery
    // scheduler boundary before constructing `OutputScheduler`, so initial
    // pipeline blanking and future metadata both observe the active mode.
    events.presentation_timings = scanouts
        .iter()
        .filter(|s| s.powered)
        .map(|s| {
            (
                s.output.crtc,
                presentation_clock::mode_timing(&s.shown_mode()),
            )
        })
        .collect();
    let scheduler = output_scheduler::OutputScheduler::new(
        drm,
        volition_events.clone(),
        scanouts,
        swapchain.outputs(),
        flutter,
        events,
    )?;
    let mut frame_scheduler = frame_scheduler::FrameScheduler::new(scanouts, Instant::now());
    frame_scheduler.set_clock_by_motion(flutter.reports_scene_changes());
    Ok((scheduler, frame_scheduler))
}

fn process_flutter_event_batch(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    if events.flutter_input.has_pending() {
        runtime.process_input_batch(&mut events.flutter_input)?;
    }
    // Drain in place so the callback queue retains its allocation across the
    // steady-state AwaitVSync and platform-task hot path.
    let event_count = events
        .flutter_events
        .len()
        .min(MAX_FLUTTER_EVENTS_PER_ITERATION);
    runtime.process_events(events.flutter_events.drain(..event_count))?;
    if runtime.take_native_window_fallback() {
        events.scene_sync.mark_dirty();
    }
    synchronize_authentication_boundary(events);
    if events.home_unlock_pending {
        read_unlocked_home(runtime, events);
    }
    if let Some(hold) = runtime.take_stay_awake_request() {
        events.request_stay_awake(hold);
    }
    runtime.publish_stay_awake(events.frontend().stay_awake())?;
    if let Some(request) = runtime.take_lock_camera_request() {
        serve_lock_camera_request(runtime, events, request);
    }
    wayland_frontend::synchronize_over_lock_window(events);
    runtime.publish_lock_camera(events.lock_camera.packet())?;
    synchronize_flutter_window_commands(runtime, events)?;
    Ok(())
}

/// The shell asks for the camera over the lock screen, or left it.
fn serve_lock_camera_request(
    runtime: &flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
    request: lock_camera::Request,
) {
    if request == lock_camera::Request::Leave {
        wayland_frontend::leave_lock_camera(events);
        return;
    }
    let allowed = events.lock_camera_allowed();
    let open = events
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.lock_camera_window(&events.lock_camera).is_some());
    let Some(report) = events.lock_camera.open(Instant::now(), allowed, open) else {
        return;
    };
    let app = events.frontend().settings.camera_app().to_owned();
    if let Err(error) = runtime.start_lock_camera(app, report) {
        warn!(%error, "could not start the camera for the lock screen");
        events.lock_camera.refuse();
    }
}

fn dispatch_when_background_slice_expires(
    started: Instant,
    event_loop: &mut EventLoop<'_, RuntimeState>,
    events: &mut RuntimeState,
) -> Result<bool, Box<dyn Error>> {
    if started.elapsed() < COMPOSITOR_BACKGROUND_SLICE {
        return Ok(false);
    }
    event_loop.dispatch(Duration::ZERO, events)?;
    Ok(true)
}

fn synchronize_periodic_power_configuration(
    runtime: &mut flutter_runtime::FlutterRuntime,
    flutter_launcher: &mut FlutterLauncher,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    if flutter_launcher.synchronize_ui_development(runtime)? {
        events.flutter_reload_requested = true;
    }
    synchronize_idle_dpms_configuration(runtime, events);
    Ok(())
}

fn synchronize_periodic_shell_services(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    synchronize_clipboard(runtime, events)?;
    synchronize_system_control_events(runtime, events)?;
    synchronize_notification_events(runtime, events)?;
    synchronize_xembed_tray(runtime, events)?;
    synchronize_activation_tokens(runtime, events)?;
    synchronize_shell_keyboard(runtime, events)?;
    synchronize_settings(runtime, events)?;
    let settings_revision = events.frontend().settings.revision();
    if events.weather.stale(settings_revision) {
        let weather_settings = events.frontend().settings.weather();
        events
            .weather
            .synchronize_settings(settings_revision, weather_settings);
    }
    events.weather.publish(runtime)?;
    events.fcitx_keyboard.publish(runtime)?;
    crate::charge_hold::publish(runtime, events)?;
    Ok(())
}

fn synchronize_flutter_scene_and_input(
    output_control: &output_control::OutputControlPublisher,
    runtime: &mut flutter_runtime::FlutterRuntime,
    background_services_due: bool,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    if background_services_due {
        synchronize_flutter_window_management(runtime, events)?;
    }
    synchronize_flutter_scene(output_control, runtime, events)?;
    synchronize_flutter_input_layout(runtime, events)?;
    synchronize_wayland_cursor(runtime, events)
}

fn output_control_publication_deferred(events: &RuntimeState) -> bool {
    events.resident_geometry_reconfigure_requested
}

fn output_control_publication_became_dirty(was_dirty: bool, is_dirty: bool) -> bool {
    !was_dirty && is_dirty
}

/// What the Flutter KMS loop works with for its whole run: the devices and
/// render state it borrows from startup, the frame schedulers, and the output
/// configuration with the requests that change it.
struct Session<'a, 'event_loop> {
    renderer: &'a mut GlesRenderer,
    drm: &'a mut DrmDevice,
    swapchain: &'a mut RenderSwapchains,
    scanouts: &'a mut Vec<Scanout>,
    restore_state: &'a mut RestoreState,
    drm_scanner: &'a mut ConnectorScanner,
    allocator: &'a mut GbmAllocator<DrmDeviceFd>,
    scanout_allocator: &'a mut ScanoutAllocator,
    topology: &'a mut TopologyManager,
    event_loop: &'a mut EventLoop<'event_loop, RuntimeState>,
    flutter: &'a mut flutter_runtime::FlutterRuntime,
    flutter_launcher: &'a mut FlutterLauncher,
    events: RuntimeState,
    scheduler: output_scheduler::OutputScheduler,
    frame_scheduler: frame_scheduler::FrameScheduler,
    bypass_tracker: frames::DirectBypassTracker,
    volition_events: output_scheduler::VolitionEvents,
    worker_wake: Arc<std::sync::atomic::AtomicBool>,
    screenshot_manager: Option<screenshot::ScreenshotManager>,
    background: BackgroundCadences,
    heap_trim: HeapTrimPolicy,
    ui_floor: cpu_scheduling::UiFloor,
    gamma_topology: Option<Vec<(OutputId, crtc::Handle)>>,
    max_outputs: usize,
    output_config: Option<PathBuf>,
    output_control: output_control::OutputControlPublisher,
    output_configuration: RuntimeOutputConfiguration,
    policy_journal: output_policy::OutputPolicyJournal,
    ready_output_apply: Option<(PendingOutputApply, Vec<ConnectedConnector>)>,
    pending_output_success: Option<PendingOutputApply>,
    pending_output_confirmation_success: VecDeque<PendingOutputConfirmation>,
    active_output_confirmation: Option<ActiveOutputConfirmation>,
    pending_sensor_rotation: OutputTransform,
    /// The turn the user took while rotation is locked, until the lock holds it.
    taken_rotation: Option<OutputTransform>,
    pending_turn: orientation_sensor::PendingTurn,
    sensors: services::Sensors,
    outputs_disconnected: bool,
    /// Gamma changes wait for a modeset to end.
    dimming_deferred: bool,
    deadline: Option<Instant>,
    frame_limit: Option<u64>,
    raster_frames: u64,
    delivered_vsyncs: u64,
    /// Page flips presented by schedulers that were since replaced.
    retired_output_flips: u64,
    /// Zero-engine direct-scanout bypass frames published by replaced schedulers.
    retired_direct_bypass_frames: u64,
    /// Zero-engine Stagecraft retained scene replay frames published by replaced schedulers.
    retired_retained_replay_frames: u64,
}

impl Session<'_, '_> {
    /// Installs fresh schedulers for the current scanouts, keeping the count of
    /// page flips the old one presented.
    fn replace_frame_schedulers(&mut self) -> Result<(), Box<dyn Error>> {
        self.retired_output_flips = self
            .retired_output_flips
            .saturating_add(self.scheduler.presented_frames());
        self.retired_direct_bypass_frames = self
            .retired_direct_bypass_frames
            .saturating_add(self.scheduler.direct_bypass_frames());
        self.retired_retained_replay_frames = self
            .retired_retained_replay_frames
            .saturating_add(self.scheduler.retained_replay_frames());
        self.flutter.invalidate_retained_scenes();
        (self.scheduler, self.frame_scheduler) = create_frame_schedulers(
            self.drm,
            &self.volition_events,
            self.scanouts,
            self.swapchain,
            self.flutter,
            &mut self.events,
        )?;
        self.bypass_tracker.reset();
        Ok(())
    }

    fn install_pending_ready_fence_watches(&mut self) -> Result<(), Box<dyn Error>> {
        for watch in self.scheduler.drain_ready_fence_watches() {
            install_ready_fence_watch(self.event_loop, &mut self.events, watch)?;
        }
        Ok(())
    }

    fn drain_frames_before_reconfiguration(&mut self) -> Result<(), Box<dyn Error>> {
        let Self {
            flutter,
            scheduler,
            swapchain,
            scanout_allocator,
            scanouts,
            events,
            event_loop,
            deadline,
            ..
        } = self;
        let deadline = *deadline;
        // Flutter keeps drawing while the frames drain, so a gesture it
        // animates must see its end: without the finger's release a held
        // slider animates forever and the drain never finishes.
        if events.flutter_input.has_pending() {
            flutter.process_input_batch(&mut events.flutter_input)?;
        }
        submit_ready_frames(
            flutter,
            scheduler,
            swapchain,
            scanout_allocator,
            scanouts,
            events,
        )?;
        for watch in scheduler.drain_ready_fence_watches() {
            install_ready_fence_watch(event_loop, events, watch)?;
        }
        let now = Instant::now();
        let timeout = deadline.map_or(Duration::from_millis(50), |deadline| {
            Duration::from_millis(50).min(deadline.saturating_duration_since(now))
        });
        // As in `run`: send events queued outside a client dispatch first.
        events.frontend_mut().display_handle.flush_clients()?;
        event_loop.dispatch(timeout, events)?;
        Ok(())
    }

    fn handle_ui_development_requests(&mut self, now: Instant) {
        let Self {
            scheduler,
            events,
            flutter,
            flutter_launcher,
            ..
        } = self;
        while let Some(request) = events.control.ui_development.pop_front() {
            let runtime = &mut **flutter;
            let is_query = request.command.kind() == ui_development::CommandKind::Query;
            let (reload_requested, state) =
                flutter_launcher.handle_external_ui_development(runtime, request.command.clone());
            if reload_requested {
                events.flutter_reload_requested = true;
            }
            // The plugin manager applies a rebuilt composition only while the
            // user is not in the middle of something.
            let state = state.with_session_activity(ui_development::SessionActivity {
                locked: events.secure_session_locked(),
                input_idle_ms: u64::try_from(events.idle_policy.idle_for(now).as_millis())
                    .unwrap_or(u64::MAX),
                shell_captures_keyboard: events.frontend().shell_captures_keyboard(),
                idle_inhibited: events.frontend_mut().idle_inhibited(),
            });
            let state =
                state.with_native_client_composition(runtime.native_client_composition_stats());
            let state = if is_query {
                state.with_output_frame_delivery(scheduler.delivery_trace_snapshot())
            } else {
                state
            };
            if !is_query && let Some(error) = state.error_message() {
                request.reply(Err(output_control::OutputControlFailure::new(
                    "rejected", error,
                )));
            } else {
                request.reply(Ok(state));
            }
        }
    }

    /// Whether anything consumes the next output tick. Otherwise the loop sleeps
    /// through output edges instead of waking at every refresh with nothing to
    /// render or deliver.
    fn output_ticks_wanted(&self) -> bool {
        let Self {
            flutter: runtime,
            frame_scheduler,
            screenshot_manager,
            events,
            ..
        } = self;
        self.scheduler.cursor_pending()
            || frame_scheduler.wants_ticks()
            || runtime.wants_output_ticks()
            || events.scene_sync.pending_metadata_revision().is_some()
            || events.scene_sync.pending_buffer_revision().is_some()
            || screenshot_manager
                .as_ref()
                .is_some_and(|manager| manager.request_id().is_some())
            || events.frontend().wants_frame_ticks()
    }

    fn next_dispatch_timeout(&self, now: Instant) -> Option<Duration> {
        let Self {
            flutter: runtime,
            frame_scheduler,
            events,
            drm,
            scheduler,
            deadline,
            ..
        } = self;
        let deadline = *deadline;
        let mut timeout =
            frame_scheduler.limit_dispatch_timeout(now, runtime.next_dispatch_timeout(now));
        if let Some(until) = events.frontend().direct_slot_deadline() {
            timeout = timeout.min(until.saturating_duration_since(now));
        }
        timeout = events.idle_policy.limit_dispatch_timeout(now, timeout);
        timeout = events.power_button.limit_dispatch_timeout(now, timeout);
        timeout = events.dpms_topology.limit_dispatch_timeout(now, timeout);
        // The always-on display waits while a panel powers up or down.
        if !scheduler.switching_power() {
            timeout = events.ambient_display.limit_dispatch_timeout(now, timeout);
        }
        timeout = events.wake_orientation.limit_dispatch_timeout(now, timeout);
        timeout = self.pending_turn.limit_dispatch_timeout(now, timeout);
        timeout = self.heap_trim.limit_dispatch_timeout(now, timeout);
        if let Some(release) = events.frontend().capture_snapshots_release_at() {
            timeout = timeout.min(release.saturating_duration_since(now));
        }
        if let Some(wake_deadline) = events.frontend().resize_wake_deadline() {
            timeout = timeout.min(wake_deadline.saturating_duration_since(now));
        }
        if let Some(expiry) = events
            .control
            .system_waits
            .iter()
            .map(PendingSystemControlWait::expires_at)
            .min()
        {
            timeout = timeout.min(expiry.saturating_duration_since(now));
        }
        // A fingerprint unlock settles on a short delay after the display wakes.
        if events.fingerprint.active()
            || events
                .authentication
                .as_ref()
                .is_some_and(|authentication| authentication.fingerprint_unlock_pending())
        {
            timeout = timeout.min(Duration::from_millis(20));
        }
        if drm.is_active() {
            timeout = scheduler.limit_presentation_watchdog_timeout(now, timeout);
            timeout = scheduler.limit_vrr_refresh_timeout(now, timeout);
        }
        if events.flutter_input.has_pending()
            || !events.flutter_events.is_empty()
            || !events.volition_events.is_empty()
            || (!events.completed_page_flips.is_empty() && self.volition_events.has_pending())
            || (self.dimming_deferred && !scheduler.modeset_in_flight())
        {
            timeout = Duration::ZERO;
        }
        match deadline {
            Some(deadline) if now >= deadline => None,
            Some(deadline) => Some(timeout.min(deadline.saturating_duration_since(now))),
            None => Some(timeout),
        }
    }

    /// Runs until the session ends: a shutdown request, the shell logging
    /// out, or the finite run's deadline or frame limit.
    fn run(&mut self) -> Result<(), Box<dyn Error>> {
        let mut next_iteration_now: Option<Instant> = None;
        loop {
            if self.service_kms_lifecycle()? {
                next_iteration_now = None;
                continue;
            }
            // Its commits block, and would wait for a panel that is powering
            // up or down.
            self.dimming_deferred = self.scheduler.modeset_in_flight();
            if !self.dimming_deferred {
                self.synchronize_software_dimming()?;
            }
            self.synchronize_backdrop_samples()?;
            self.events.frontend_mut().reap_capture_source_reads();
            let iteration_now = next_iteration_now.take().unwrap_or_else(Instant::now);
            if self.events.dpms_topology.service_deadline(iteration_now) {
                self.events.topology_dirty = true;
                info!("DPMS wake topology grace expired; applying the observed connector state");
            }
            let flutter_background_event = self
                .events
                .flutter_events
                .iter()
                .any(flutter_runtime::RuntimeEvent::queues_background_service_work);
            let worker_woke = self
                .worker_wake
                .swap(false, std::sync::atomic::Ordering::AcqRel);
            let ui_development_due = self
                .flutter_launcher
                .ui_development_deadline(iteration_now)
                .is_some_and(|deadline| iteration_now >= deadline);
            let background_services_due = self.background.services.turn(
                iteration_now,
                flutter_background_event
                    || worker_woke
                    || ui_development_due
                    || interactive_service_work_pending(&self.events, iteration_now),
            );
            self.events.update_sleep_hold();
            let background_maintenance_due = self.background.maintenance.turn(
                iteration_now,
                self.events
                    .idle_policy
                    .next_deadline()
                    .is_some_and(|deadline| iteration_now >= deadline),
            );
            self.events.frontend_mut().settings.current_sensor_rotation =
                self.output_configuration.sensor_rotation;
            self.events.wake_orientation.expire(iteration_now);
            if let Some(orientation) = self.events.pending_orientation.take() {
                orientation.update_rotation(&mut self.pending_sensor_rotation);
                debug!(?orientation, rotation = ?self.pending_sensor_rotation, "observed device orientation");
            }
            if self.acknowledge_render_events()? {
                continue;
            }
            self.synchronize_rotation_offer()?;
            self.apply_pending_sensor_orientation(iteration_now)?;
            self.events.fingerprint.synchronize_sensor_transform(
                self.events.authentication.as_deref(),
                &self.scanouts,
            );
            self.synchronize_sensors();
            self.apply_pending_lid_position();
            self.apply_phone_screen_setting();
            self.adopt_unlocked_home();
            self.expire_output_confirmation(iteration_now);
            let current_output_snapshot = self.publish_output_control_updates()?;
            if let Some(reason) = self.events.lifecycle.shutdown_reason() {
                log_shutdown(reason);
                return Ok(());
            }
            if self
                .deadline
                .is_some_and(|deadline| iteration_now >= deadline)
            {
                return Ok(());
            }
            if self
                .frame_limit
                .is_some_and(|limit| self.raster_frames >= limit)
            {
                return Ok(());
            }
            if self.events.device_removed {
                return Err("the active DRM device was removed in Flutter event loop".into());
            }

            // A presenting scanout whose connector vanished has no valid target,
            // so keep its old scheduler quiescent until a fresh scan can rebuild
            // it. Blanked scanouts stay outside the scheduler while retaining
            // their trained connector and CRTC state.
            let scanout_rebased = self.events.scanout_rebased
                || (self.outputs_disconnected
                    && self.scanouts.iter().any(|scanout| scanout.powered));
            // Keep this as a level-triggered recovery latch until the topology
            // transaction installs a fresh scheduler. Consuming it here lets an
            // unrelated publication boundary skip topology repair for one
            // iteration; the stale scheduler then immediately redetects the same
            // submitted frame and can spin in KMS recovery with every CRTC off.
            let background_started = if scanout_rebased {
                self.events.frontend_mut().close_direct_slot(false)?;
                cancel_active_screenshot(
                    &mut self.screenshot_manager,
                    self.flutter,
                    true,
                    "scanout state changed",
                )?;
                iteration_now
            } else {
                if self.service_page_flip_completions(iteration_now, background_services_due)? {
                    continue;
                }
                self.publish_completed_flutter_frames()?;
                if self.pending_turn_begins(iteration_now) {
                    // The flip or the frame handled above was the last one a
                    // turn waited for: it begins before the next tick.
                    continue;
                }
                self.service_direct_slot()?;

                // The output timeline is driven by its own dispatch deadline.
                // An unrelated Wayland, input, or acquire-fence wake cannot
                // produce a tick, and frame readiness remains latched until one.
                let tick_now = Instant::now();
                let ticked = self.frame_scheduler.output_tick_due(tick_now);
                if ticked {
                    self.schedule_next_flutter_frame()?;
                    self.dispatch_output_ticks()?;
                }
                let screenshot_waiting = self
                    .screenshot_manager
                    .as_ref()
                    .is_some_and(|manager| manager.waiting_since().is_some());
                self.capture_waiting_screenshots()?;
                if ticked || screenshot_waiting {
                    Instant::now()
                } else {
                    tick_now
                }
            };
            if let Some(error) = self.events.error.take() {
                return Err(format!("DRM event error in Flutter event loop: {error}").into());
            }

            if self.synchronize_power_policy(
                background_services_due,
                background_maintenance_due,
                scanout_rebased,
                background_started,
            )? {
                // Publish DPMS changes at the single loop-boundary gate above
                // before processing more compositor or Flutter work.
                continue;
            }

            self.handle_ui_development_requests(background_started);

            if self.handle_output_confirmation_requests() {
                continue;
            }
            if self.acquire_pending_output_apply(scanout_rebased)? {
                continue;
            }
            if self.service_ready_output_apply(scanout_rebased, current_output_snapshot.as_ref())? {
                continue;
            }

            if let Some(request) =
                take_topology_reconfiguration_request(scanout_rebased, &mut self.events)
            {
                match self.observe_output_topology(request)? {
                    OutputTopologyObservation::Stable => {
                        // EDID may arrive late or change with no mode/CRTC change.
                        // Publish it without rebuilding KMS/Flutter scanouts.
                        let frontend = self.events.frontend_mut();
                        if frontend.output_metadata_changed() {
                            frontend.update_topology(&self.topology.snapshot())?;
                        }
                    }
                    OutputTopologyObservation::WaitingForOutputs => continue,
                    OutputTopologyObservation::Reconfigure(observed) => {
                        self.apply_observed_output_topology(request, observed)?;
                        continue;
                    }
                }
            }
            self.events
                .frontend_mut()
                .synchronize_headset_leases(self.drm, self.drm_scanner.headsets());
            if self.events.output_control_dirty {
                continue;
            }

            if self.service_flutter_reload()? {
                continue;
            }

            // Close/focus/configure are interactive commands, not periodic service
            // work. Drain them before a spent background slice can defer them;
            // otherwise busy frames can indefinitely postpone an app's close.
            process_flutter_event_batch(self.flutter, &mut self.events)?;
            // A shell display-power request (such as double-tap to sleep on a
            // quiet lock screen) is interactive work: drain it immediately and
            // run the power-policy gate before the loop can sleep idle.
            if synchronize_requested_display_power(self.flutter, self.scanouts, &mut self.events) {
                continue;
            }
            // The always-on display reads the shell's READY and REDRAW in the
            // power step above: go round again now, not at the next unrelated
            // wake, which left a new always-on picture waiting for the one
            // after it.
            if self.flutter.ambient_display_message_pending() && !self.scheduler.switching_power() {
                continue;
            }
            // Apply scene work-area changes before its input layout can switch
            // native presentation and restore desktop window geometry. This is
            // interactive state, so it must not wait for periodic shell services.
            synchronize_system_bar_configuration(
                self.flutter,
                &mut self.events,
                Some(&mut *self.flutter_launcher),
            );
            if dispatch_when_background_slice_expires(
                background_started,
                self.event_loop,
                &mut self.events,
            )? {
                continue;
            }
            if background_services_due {
                synchronize_periodic_power_configuration(
                    self.flutter,
                    self.flutter_launcher,
                    &mut self.events,
                )?;
            }
            self.cancel_invalid_screenshot_selection()?;
            if background_services_due {
                synchronize_periodic_shell_services(self.flutter, &mut self.events)?;
                if dispatch_when_background_slice_expires(
                    background_started,
                    self.event_loop,
                    &mut self.events,
                )? {
                    continue;
                }
            }
            if self
                .events
                .frontend_mut()
                .process_widget_snapshots(self.renderer, false)?
            {
                self.events.scene_sync.mark_dirty();
            }
            synchronize_flutter_scene_and_input(
                &self.output_control,
                self.flutter,
                background_services_due,
                &mut self.events,
            )?;
            let mut cursor_demand = frame_scheduler::CaptureCursorDemand::default();
            self.events
                .frontend()
                .screencopy_cursor_demand(&mut cursor_demand);
            if self
                .screenshot_manager
                .as_ref()
                .is_some_and(|manager| manager.waiting_since().is_some())
            {
                for output in self.scheduler.screen_outputs() {
                    cursor_demand.want(output, false);
                }
            }
            self.scheduler.sync_cursor(
                self.flutter,
                self.swapchain.outputs(),
                &self.events,
                &cursor_demand,
            );
            self.compose_for_waiting_captures();
            frames::collect_flutter_output_damage_tracked(
                self.flutter,
                &mut self.frame_scheduler,
                &mut self.bypass_tracker,
            );
            if dispatch_when_background_slice_expires(
                background_started,
                self.event_loop,
                &mut self.events,
            )? {
                continue;
            }
            let screenshot_cancelled = self.flutter.take_screenshot_cancelled();
            let screenshot_request = self.flutter.take_screenshot_requested().or_else(|| {
                std::mem::take(&mut self.events.screenshot_requested).then_some(
                    flutter_runtime::system_command::ScreenshotRequest {
                        request_id: None,
                        region: None,
                    },
                )
            });
            if std::mem::take(&mut self.events.power_menu_requested)
                && let Err(error) = self.flutter.send_power_menu()
            {
                warn!(%error, "could not ask the shell for its power menu");
            }
            if self.events.session_end.take_announcement()
                && let Err(error) = self.flutter.send_session_ending()
            {
                warn!(%error, "could not tell the shell that the session is ending");
            }
            if self.flutter.take_logout_requested() {
                info!("Flutter requested session logout");
                // The session ends at the shutdown check above, once the apps
                // have quit while their display was still there.
                crate::session_end::begin(
                    &mut self.events,
                    crate::session_end::SessionEndGoal::Exit(
                        crate::lifecycle::ShutdownReason::Logout,
                    ),
                );
            }
            if self.flutter.take_restart_requested() {
                info!("Flutter requested a Denial restart");
                crate::lifecycle::request_restart();
                return Ok(());
            }
            if self.events.flutter_channel_closed {
                return Err("Flutter callback channel closed while the engine was running".into());
            }
            let frontend = self.events.frontend_mut();
            frontend.process_pending_dmabufs(self.renderer)?;
            frontend.process_toplevel_screencopies(self.renderer)?;
            if frontend
                .capture_snapshots_release_at()
                .is_some_and(|release| background_started >= release)
            {
                frontend.release_idle_capture_snapshots(self.renderer, background_started)?;
            }
            if frontend
                .resize_wake_deadline()
                .is_some_and(|deadline| background_started >= deadline)
            {
                frontend.expire_resize_wakes(background_started);
            }

            if self.begin_pending_screenshot_selection()? {
                continue;
            }
            self.handle_cancelled_screenshot(screenshot_cancelled)?;
            self.handle_screenshot_request(screenshot_request)?;

            let frames_wanted = self.output_ticks_wanted();
            self.frame_scheduler.idle_ticks(!frames_wanted);
            let now = Instant::now();
            let any_powered = self.scanouts.iter().any(|scanout| scanout.powered);
            let transitioned_to_dpms_off = self.heap_trim.any_output_powered && !any_powered;
            if transitioned_to_dpms_off {
                self.events
                    .frontend_mut()
                    .queue_persistence_widget_snapshots(now, true);
            } else if !frames_wanted && any_powered {
                self.events
                    .frontend_mut()
                    .queue_persistence_widget_snapshots(now, false);
            }
            if self.heap_trim.should_trim(now, frames_wanted, any_powered) {
                crate::trim_allocator_heap();
            }
            // Frame requests stay pending while every display is powered off, but
            // nothing can present then, so they do not hold the UI floor raised.
            self.ui_floor.update(frames_wanted && any_powered, now);
            let Some(dispatch_timeout) = self.next_dispatch_timeout(now) else {
                return Ok(());
            };
            let mut dispatch_timeout = self.ui_floor.limit_dispatch_timeout(now, dispatch_timeout);
            // An unconfirmed output configuration rolls back at its deadline even
            // if nothing else happens.
            for deadline in self
                .active_output_confirmation
                .as_ref()
                .map(|confirmation| confirmation.deadline)
                .into_iter()
                .chain(self.flutter_launcher.ui_development_deadline(now))
                .chain(self.events.night_light.deadline(now))
                .chain(self.events.lock_camera.deadline())
            {
                dispatch_timeout = dispatch_timeout.min(deadline.saturating_duration_since(now));
            }
            if self.events.frontend().has_in_flight_widget_snapshots() {
                dispatch_timeout = dispatch_timeout.min(Duration::from_millis(2));
            }
            self.install_pending_ready_fence_watches()?;
            // Events queued outside a client dispatch, such as a buffer
            // release on its GPU fence, wait in each client's buffer until a
            // flush. Send them before sleeping, as libwayland's loop does; an
            // empty flush makes no syscall.
            self.events
                .frontend_mut()
                .sync_foreign_toplevel_management();
            self.events.frontend_mut().display_handle.flush_clients()?;
            self.event_loop
                .dispatch(dispatch_timeout, &mut self.events)?;
            if !frames_wanted {
                let woke_at = Instant::now();
                self.frame_scheduler.resume_ticks(woke_at);
                next_iteration_now = Some(woke_at);
            }
        }
    }

    fn shutdown(&mut self, restore_framebuffer: bool) -> Result<(), Box<dyn Error>> {
        if let Some(frontend) = self.events.wayland.as_mut() {
            frontend.queue_persistence_widget_snapshots(Instant::now(), true);
            let _ = frontend.process_widget_snapshots(self.renderer, true);
        }
        cancel_active_screenshot(
            &mut self.screenshot_manager,
            self.flutter,
            false,
            "compositor is shutting down",
        )?;
        if self.drm.is_active() {
            let failures = self
                .events
                .gamma_control
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .restore_all(self.drm);
            for error in failures {
                warn!(%error, "could not restore DRM gamma state during shutdown");
            }
        }
        self.quiesce_flutter_page_flips(restore_framebuffer);
        self.scheduler.shutdown_volition();
        self.flutter
            .shutdown()
            .map_err(|error| format!("Flutter engine shutdown failed: {error}"))?;
        Ok(())
    }

    /// Drains submitted page flips before teardown, then hands DRM master
    /// back when `release_drm_master` asks for it.
    fn quiesce_flutter_page_flips(&mut self, release_drm_master: bool) {
        let Self {
            flutter: runtime,
            scheduler,
            drm,
            swapchain,
            scanouts,
            event_loop,
            events,
            ..
        } = self;
        const PAGE_FLIP_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
        const MAX_DISPATCH_SLICE: Duration = Duration::from_millis(20);

        let deadline = Instant::now() + PAGE_FLIP_DRAIN_TIMEOUT;
        while scheduler.has_submitted() && drm.is_active() {
            let now = Instant::now();
            if now >= deadline {
                warn!(
                    timeout_ms = PAGE_FLIP_DRAIN_TIMEOUT.as_millis(),
                    "KMS page flips did not quiesce during shutdown; releasing DRM master without atomic restore"
                );
                drm.pause();
                break;
            }

            if let Err(error) = event_loop.dispatch(
                MAX_DISPATCH_SLICE.min(deadline.saturating_duration_since(now)),
                events,
            ) {
                warn!(
                    %error,
                    "event dispatch failed while draining shutdown page flips; releasing DRM master"
                );
                drm.pause();
                return;
            }
            if let Err(error) = service_session_lifecycle(
                drm,
                scanouts,
                &**swapchain,
                event_loop,
                events,
                Some(deadline),
            ) {
                warn!(
                    %error,
                    "session transition failed while draining shutdown page flips; releasing DRM master"
                );
                drm.pause();
                return;
            }
            if let Err(error) = install_sampled_buffer_releases(event_loop, events) {
                warn!(%error, "could not install sampled-buffer release fence during shutdown");
                drm.pause();
                return;
            }
            if !drm.is_active() {
                break;
            }
            if events.scanout_rebased {
                // Resume establishes a synchronous scanout state and invalidates
                // every pre-pause scheduler ownership record. Teardown does not
                // need to rebuild the runtime: release master and let the next
                // compositor establish its own modeset.
                warn!("KMS session was rebased during shutdown; skipping atomic restore");
                drm.pause();
                break;
            }
            if let Some(error) = events.error.take() {
                warn!(
                    error,
                    "DRM event failed while draining shutdown page flips; skipping atomic restore"
                );
                drm.pause();
                break;
            }
            if let Err(error) = scheduler.retire_completions_for_shutdown(
                runtime,
                swapchain.outputs_mut(),
                scanouts,
                events,
            ) {
                warn!(
                    %error,
                    "page-flip retirement failed during shutdown; releasing DRM master"
                );
                drm.pause();
                return;
            }
            for watch in scheduler.drain_ready_fence_watches() {
                if let Err(error) = install_ready_fence_watch(event_loop, events, watch) {
                    warn!(%error, "could not install ready-fence watch during shutdown");
                    drm.pause();
                    return;
                }
            }
        }

        if drm.is_active() {
            // The next DRM master may not know plane color pipelines.
            plane_color::reset_planes(&**drm);
        }
        if release_drm_master && drm.is_active() {
            // Closing a full display-manager session is an ownership handoff,
            // not a temporary KMS experiment. Release the device before Flutter
            // destroys its contexts and buffers; the display manager will
            // establish its own mode when logind activates it.
            // KmsContext::restore_once observes the inactive device and deliberately
            // skips every blocking atomic ioctl.
            drm.pause();
            info!("released DRM master for graphical-session handoff");
        }
    }
}

pub(super) struct FlutterEventLoopContext<'a, 'event_loop> {
    pub(super) renderer: &'a mut GlesRenderer,
    pub(super) drm: &'a mut DrmDevice,
    pub(super) swapchain: &'a mut RenderSwapchains,
    pub(super) scanouts: &'a mut Vec<Scanout>,
    pub(super) restore_state: &'a mut RestoreState,
    pub(super) drm_scanner: &'a mut ConnectorScanner,
    pub(super) allocator: &'a mut GbmAllocator<DrmDeviceFd>,
    pub(super) scanout_allocator: &'a mut ScanoutAllocator,
    pub(super) topology: &'a mut TopologyManager,
    pub(super) max_outputs: usize,
    pub(super) output_configuration: RuntimeOutputConfiguration,
    pub(super) output_policy_journal: output_policy::OutputPolicyJournal,
    pub(super) output_config: Option<PathBuf>,
    pub(super) output_control: output_control::OutputControlPublisher,
    pub(super) portal_ipc: Option<portal_ipc::PortalIpcPublisher>,
    pub(super) wayland: wayland_frontend::WaylandFrontend,
    pub(super) gamma_control: Arc<Mutex<gamma_control::GammaController>>,
    // The startup boundary retains ownership so an error or unwind cannot
    // destroy the engine before that boundary releases DRM master.
    pub(super) flutter: &'a mut Option<flutter_runtime::FlutterRuntime>,
    pub(super) flutter_launcher: &'a mut FlutterLauncher,
    pub(super) duration: Option<Duration>,
    pub(super) frame_limit: Option<u64>,
    pub(super) event_loop: &'a mut EventLoop<'event_loop, RuntimeState>,
}

pub(super) fn run_flutter_event_loop(
    context: FlutterEventLoopContext<'_, '_>,
) -> Result<framebuffer::Handle, Box<dyn Error>> {
    let FlutterEventLoopContext {
        renderer,
        drm,
        swapchain,
        scanouts,
        restore_state,
        drm_scanner,
        allocator,
        scanout_allocator,
        topology,
        max_outputs,
        output_configuration,
        output_policy_journal: policy_journal,
        output_config,
        output_control,
        portal_ipc,
        wayland,
        gamma_control,
        flutter,
        flutter_launcher,
        duration,
        frame_limit,
        event_loop,
    } = context;
    let started = Instant::now();
    let deadline = duration
        .map(|duration| {
            started
                .checked_add(duration)
                .ok_or("Flutter session duration exceeds the monotonic clock range")
        })
        .transpose()?;
    let system_controls = SystemControls::new()?;
    system_controls.watch_audio_activity();
    let system_controls = Some(system_controls);
    let notification_server = services::start_notification_server(event_loop)?;
    // The startup boundary owns the runtime; it stays alive for the whole
    // loop. A replacement that cannot start, nor restart the old shell,
    // shuts it down and ends the loop.
    let flutter = flutter
        .as_mut()
        .ok_or("Flutter runtime was not initialized")?;
    let initial_runtime = &*flutter;
    let authentication = Some(initial_runtime.authentication());
    let clipboard = initial_runtime.clipboard();
    let native_escape_shortcut = wayland.shortcuts.engine();
    let settings_path = wayland.settings.path().to_path_buf();
    let defaults_paths = wayland.settings.defaults_watch_paths();
    let initial_theme_snapshot = portal_ipc.as_ref().map(|publisher| publisher.snapshot());
    let initial_settings_document_revision = output_control.settings_document_revision();
    let mut events = RuntimeState {
        wayland: Some(wayland),
        gamma_control,
        native_escape_shortcut,
        clipboard,
        system_controls,
        notification_server,
        portal_ipc,
        published_theme_snapshot: initial_theme_snapshot,
        published_settings_document_revision: Some(initial_settings_document_revision),
        resolved_theme_accent: initial_theme_snapshot
            .map_or_else(DesktopAccentColor::default, |snapshot| {
                snapshot.accent_color
            }),
        authentication,
        flutter_input: flutter_runtime::InputQueue::new(swapchain.desktop_size()),
        output_control: Some(output_control.clone()),
        ..RuntimeState::default()
    };
    // Apply the startup lock boundary immediately when launched with
    // --start-locked so windows_covered and input_method_blocked are enforced
    // before the first event-loop iteration runs.
    synchronize_authentication_boundary(&mut events);
    synchronize_fingerprint_unlock(&events);
    if let Err(error) = settings_watch::install(&event_loop.handle(), &settings_path) {
        warn!(%error, path = %settings_path.display(), "could not watch Denial settings for external edits");
    }
    // System defaults reload live too, in the directories that exist now.
    for path in &defaults_paths {
        if let Err(error) = settings_watch::install(&event_loop.handle(), path) {
            warn!(%error, path = %path.display(), "could not watch the system settings defaults");
        }
    }
    let ambient_profile = Path::new(crate::ambient_display::PROFILE_PATH);
    if ambient_profile.parent().is_some_and(Path::is_dir)
        && let Err(error) = settings_watch::install(&event_loop.handle(), ambient_profile)
    {
        warn!(%error, path = %ambient_profile.display(), "could not watch the always-on display profile");
    }
    if let Err(error) = crate::charge_hold::watch(&event_loop.handle(), &mut events.charge_hold) {
        warn!(%error, "could not watch the power supplies for bypass charging");
    }
    let initial_weather = events.frontend().settings.weather();
    events.weather.start(initial_weather);
    events.fcitx_keyboard.start();
    let sensors = services::start_sensors(event_loop)?;
    events.text_prediction = services::start_text_prediction(event_loop)?;
    let (volition_wake, volition_wake_source) = make_ping()?;
    // Queued Volition records are acknowledged at the top of each iteration.
    event_loop
        .handle()
        .insert_source(volition_wake_source, |(), _, _: &mut RuntimeState| {})?;
    let volition_events = output_scheduler::VolitionEvents::new(volition_wake);
    let (loop_wake, loop_wake_source) = make_ping()?;
    let worker_wake = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_wake_signal = Arc::clone(&worker_wake);
    // Workers publish shared state and then ping; the next iteration reads it.
    event_loop
        .handle()
        .insert_source(loop_wake_source, move |(), _, _: &mut RuntimeState| {
            worker_wake_signal.store(true, std::sync::atomic::Ordering::Release);
        })?;
    crate::loop_wake::install(loop_wake);
    let (lid_readings, lid_reading_source) = channel();
    event_loop.handle().insert_source(
        lid_reading_source,
        |event, _, state: &mut RuntimeState| {
            if let ChannelEvent::Msg(reading) = event {
                state.lid.note_reading(reading);
            }
        },
    )?;
    events.lid = lid_switch::LidSwitch::new(lid_readings);
    events.synchronize_flutter_pointer_position();
    let (scheduler, frame_scheduler) = create_frame_schedulers(
        drm,
        &volition_events,
        scanouts,
        swapchain,
        flutter,
        &mut events,
    )?;
    let any_output_powered = scanouts.iter().any(|scanout| scanout.powered);
    flutter.set_outputs_visible(any_output_powered)?;
    let screenshot_manager = match screenshot::ScreenshotManager::new(events.clipboard.clone()) {
        Ok(manager) => Some(manager),
        Err(error) => {
            warn!(%error, "screenshot writer is unavailable");
            None
        }
    };
    let pending_sensor_rotation = output_configuration.sensor_rotation;
    let background = BackgroundCadences::new();
    let heap_trim = HeapTrimPolicy::new(started, any_output_powered);
    let ui_floor = cpu_scheduling::UiFloor::new(Instant::now());

    // Any native helper inadvertently created by an elevated Flutter thread
    // is normalized before the compositor itself becomes realtime.
    cpu_scheduling::contain_unregistered_priority_threads();
    cpu_scheduling::promote_compositor_thread();
    // Tighten Linux timer slack to 1 ns (matching Volition) so calloop
    // frame-clock wakes do not absorb timer-coalescing jitter.
    #[cfg(target_os = "linux")]
    let _ = rustix::thread::set_current_timer_slack(std::num::NonZeroU64::new(1));

    let mut session = Session {
        renderer,
        drm,
        swapchain,
        scanouts,
        restore_state,
        drm_scanner,
        allocator,
        scanout_allocator,
        topology,
        event_loop,
        flutter,
        flutter_launcher,
        events,
        scheduler,
        frame_scheduler,
        bypass_tracker: frames::DirectBypassTracker::default(),
        volition_events,
        worker_wake,
        screenshot_manager,
        background,
        heap_trim,
        ui_floor,
        gamma_topology: None,
        max_outputs,
        output_config,
        output_control,
        output_configuration,
        policy_journal,
        ready_output_apply: None,
        pending_output_success: None,
        pending_output_confirmation_success: VecDeque::new(),
        active_output_confirmation: None,
        pending_sensor_rotation,
        taken_rotation: None,
        pending_turn: orientation_sensor::PendingTurn::default(),
        sensors,
        outputs_disconnected: false,
        dimming_deferred: false,
        deadline,
        frame_limit,
        raster_frames: 0,
        delivered_vsyncs: 0,
        retired_output_flips: 0,
        retired_direct_bypass_frames: 0,
        retired_retained_replay_frames: 0,
    };
    session.run()?;
    // A real login session hands KMS ownership back to its display manager.
    // Restoring the framebuffer captured before Denial started is both
    // unnecessary and dangerous here: an atomic commit can wait forever on a
    // fence owned by the compositor which is currently tearing down. Finite
    // KMS tests still restore their captured state after a successful drain.
    session.shutdown(duration.is_none())?;

    let elapsed = started.elapsed();
    let output_page_flips = session
        .retired_output_flips
        .saturating_add(session.scheduler.presented_frames());
    let direct_bypass_frames = session
        .retired_direct_bypass_frames
        .saturating_add(session.scheduler.direct_bypass_frames());
    let retained_replay_frames = session
        .retired_retained_replay_frames
        .saturating_add(session.scheduler.retained_replay_frames());
    info!(
        raster_frames = session.raster_frames,
        direct_bypass_frames,
        retained_replay_frames,
        output_page_flips,
        delivered_vsyncs = session.delivered_vsyncs,
        elapsed_ms = elapsed.as_secs_f64() * 1_000.0,
        raster_frames_per_second = session.raster_frames as f64 / elapsed.as_secs_f64(),
        finite = duration.is_some(),
        "independently clocked Flutter KMS session complete"
    );
    Ok(session.swapchain.representative_framebuffer())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        HeapTrimPolicy, RuntimeState, STARTUP_HEAP_TRIM_DELAY, gamma_topology_changed,
        gamma_work_pending, output_control_publication_became_dirty,
        output_control_publication_deferred, output_transaction_waiting,
    };

    #[test]
    fn gamma_gate_runs_at_initialization_and_only_for_new_work() {
        assert!(gamma_topology_changed::<u8>(None, [].into_iter()));
        assert!(!gamma_topology_changed(Some(&[1, 2]), [1, 2].into_iter()));
        assert!(gamma_topology_changed(Some(&[1, 2]), [2, 1].into_iter()));
        assert!(gamma_topology_changed(Some(&[1, 2]), [1, 3].into_iter()));
        assert!(!gamma_work_pending(false, false, false, false));
        assert!(gamma_work_pending(false, true, false, false));
        assert!(gamma_work_pending(false, false, true, false));
        assert!(gamma_work_pending(false, false, false, true));
        assert!(gamma_work_pending(true, false, false, false));
    }

    #[test]
    fn resident_geometry_rollback_stops_frame_production_while_targets_drain() {
        assert!(output_transaction_waiting(false, false, true));
    }

    #[test]
    fn idle_output_transaction_does_not_stop_frame_production() {
        assert!(!output_transaction_waiting(false, false, false));
    }

    #[test]
    fn output_control_publication_waits_for_resident_geometry_reconfiguration() {
        let mut events = RuntimeState::default();
        assert!(!output_control_publication_deferred(&events));

        events.topology_dirty = true;
        assert!(!output_control_publication_deferred(&events));
        events.resident_geometry_reconfigure_requested = true;
        assert!(output_control_publication_deferred(&events));
    }

    #[test]
    fn deferred_dirty_publication_does_not_starve_rollback_reconfiguration() {
        assert!(output_control_publication_became_dirty(false, true));
        assert!(!output_control_publication_became_dirty(true, true));
    }

    #[test]
    fn heap_trim_runs_once_after_startup_quiescence_and_on_dpms_off() {
        let start = Instant::now();
        let mut policy = HeapTrimPolicy::new(start, true);

        // Before the startup delay, no trim fires and dispatch wakes at the deadline.
        let early = start + Duration::from_secs(2);
        assert!(!policy.should_trim(early, false, true));
        assert_eq!(
            policy.limit_dispatch_timeout(early, Duration::from_secs(30)),
            STARTUP_HEAP_TRIM_DELAY - Duration::from_secs(2)
        );

        // At the startup deadline during active frames, trim is deferred without
        // forcing a zero-timeout spin.
        let due = start + STARTUP_HEAP_TRIM_DELAY;
        assert!(!policy.should_trim(due, true, true));
        assert_eq!(
            policy.limit_dispatch_timeout(due, Duration::from_secs(30)),
            Duration::from_secs(30)
        );

        // On the first quiescent turn, the startup trim fires once and disarms.
        assert!(policy.should_trim(due, false, true));
        assert!(!policy.should_trim(due + Duration::from_secs(1), false, true));

        // Transitioning all outputs to DPMS-off trims once, not on every tick while off.
        assert!(policy.should_trim(due + Duration::from_secs(2), true, false));
        assert!(!policy.should_trim(due + Duration::from_secs(3), false, false));

        // Waking up does not trim; the next DPMS-off transition trims again.
        assert!(!policy.should_trim(due + Duration::from_secs(4), false, true));
        assert!(policy.should_trim(due + Duration::from_secs(5), false, false));
    }
}
