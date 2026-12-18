//! Device discovery, renderer construction, initial modeset, and runtime launch.

use super::kms_session::log_shutdown;
use super::*;
use std::collections::HashMap;

/// How often to rescan while no connected display can be lit. A hotplug
/// uevent ends the wait sooner. The rescan also catches a connector whose
/// driver sends no uevent, and a lid opened over the only candidate panel.
const DISPLAY_WAIT_RESCAN: Duration = Duration::from_secs(1);

/// Holds the session until a connected display can be lit, as the running
/// compositor does after its last display disappears. A machine started
/// without a monitor then brings up the desktop when one is plugged in.
///
/// Returns `None` when the session is asked to end first.
fn await_presentable_outputs(
    event_loop: &mut EventLoop<'_, RuntimeState>,
    drm: &mut DrmDevice,
    drm_scanner: &mut ConnectorScanner,
    max_outputs: usize,
    configuration: &mut RuntimeOutputConfiguration,
    policy_journal: &mut output_policy::OutputPolicyJournal,
    mut covered: bool,
) -> Result<Option<ConfiguredOutputs>, Box<dyn Error>> {
    warn!("no connected display can be lit; waiting for one before starting the desktop");
    // The callbacks on this loop only record what happened. The desktop
    // starts with fresh runtime state once a display can be lit.
    let mut state = RuntimeState::default();
    loop {
        let timeout = state.lifecycle.seat_active().then_some(DISPLAY_WAIT_RESCAN);
        event_loop.dispatch(timeout, &mut state)?;
        if let Some(reason) = state.lifecycle.shutdown_reason() {
            log_shutdown(reason);
            return Ok(None);
        }
        if state.device_removed {
            return Err("the DRM device was removed while waiting for a display".into());
        }
        if state.lifecycle.take_pause_pending() && drm.is_active() {
            drm.pause();
            info!("libseat paused the session while it waits for a display");
        }
        if !state.lifecycle.seat_active() {
            continue;
        }
        if !drm.is_active() {
            if let Err(error) = drm.activate(false) {
                warn!(%error, "could not reacquire DRM master while waiting for a display");
                continue;
            }
            info!("libseat reactivated the session while it waits for a display");
        }
        // Without libinput yet, only logind can report the lid opening over
        // the one panel the preferences left available.
        if covered && let Ok(closed) = lid_switch::read_closed() {
            configuration.cover.lid_closed = closed;
        }
        let configured = connected_outputs(drm_scanner, drm, max_outputs, configuration)?;
        policy_journal.record(&configured.selection);
        if !configured.outputs.is_empty() {
            info!(
                outputs = configured.outputs.len(),
                "a display can be lit; starting the desktop"
            );
            return Ok(Some(configured));
        }
        covered = configured.selection.policy == output_policy::OutputPolicy::Covered;
    }
}

/// Bounded diagnostic runs wait at most this long for logind to activate the
/// session. A real login session waits until activation or until it is asked
/// to end: a tty login can start while another VT is still in front.
const SEAT_ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct SeatActivationWait {
    active: bool,
    shutdown: Option<ShutdownReason>,
}

trait SignalEvent {
    fn signal_kind(&self) -> Signal;
}

impl SignalEvent for calloop::signals::Event {
    fn signal_kind(&self) -> Signal {
        self.signal()
    }
}

fn seat_activation_timeout(runtime_limit: RuntimeLimit) -> Option<Duration> {
    (runtime_limit != RuntimeLimit::UntilLogout).then_some(SEAT_ACTIVATION_TIMEOUT)
}

fn seat_activation_shutdown_reason(signal: Signal) -> Option<ShutdownReason> {
    match signal {
        Signal::SIGINT => Some(ShutdownReason::Interrupt),
        Signal::SIGTERM => Some(ShutdownReason::Terminate),
        _ => None,
    }
}

/// Waits for logind to activate a session whose VT is not yet in front, such
/// as one started by a display manager before activation or by a tty login
/// while another program holds the console. The caller must already hold its
/// DRM device: libseat 0.8 learns of the activation only through that device's
/// `ResumeDevice`.
///
/// Returns `None` when the session is asked to end before it activates.
fn wait_for_seat_activation(
    session: &LibSeatSession,
    notifier: LibSeatSessionNotifier,
    signal_source: Option<Signals>,
    runtime_limit: RuntimeLimit,
) -> Result<Option<(LibSeatSessionNotifier, Option<Signals>)>, Box<dyn Error>> {
    if session.is_active() {
        return Ok(Some((notifier, signal_source)));
    }
    info!("waiting for logind to activate the session");
    wait_for_seat_activation_events(
        notifier,
        signal_source,
        seat_activation_timeout(runtime_limit),
    )
}

fn wait_for_seat_activation_events<S, T>(
    notifier: S,
    signal_source: Option<T>,
    timeout: Option<Duration>,
) -> Result<Option<(S, Option<T>)>, Box<dyn Error>>
where
    S: smithay::reexports::calloop::EventSource<Event = SessionEvent, Ret = ()> + 'static,
    S::Error: Error + Send + Sync + 'static,
    T: smithay::reexports::calloop::EventSource<Ret = ()> + 'static,
    T::Event: SignalEvent,
    T::Error: Error + Send + Sync + 'static,
{
    let started = Instant::now();
    let deadline = timeout.map(|limit| started + limit);
    let mut event_loop = EventLoop::<SeatActivationWait>::try_new()?;
    let session_dispatcher =
        Dispatcher::new(notifier, |event, _, state: &mut SeatActivationWait| {
            state.active = matches!(event, SessionEvent::ActivateSession);
        });
    let session_token = event_loop
        .handle()
        .register_dispatcher(session_dispatcher.clone())?;
    let signal_registration = signal_source
        .map(|signals| -> Result<_, Box<dyn Error>> {
            let dispatcher =
                Dispatcher::new(signals, |event, _, state: &mut SeatActivationWait| {
                    if let Some(reason) = seat_activation_shutdown_reason(event.signal_kind()) {
                        state.shutdown.get_or_insert(reason);
                    }
                });
            let token = event_loop
                .handle()
                .register_dispatcher(dispatcher.clone())?;
            Ok((dispatcher, token))
        })
        .transpose()?;

    let mut state = SeatActivationWait::default();
    while state.shutdown.is_none() && !state.active {
        let dispatch_timeout = match inactive_dispatch(Instant::now(), deadline) {
            InactiveDispatch::DeadlineReached => {
                return Err("logind did not activate the session".into());
            }
            InactiveDispatch::Wait(remaining) => remaining,
        };
        event_loop.dispatch(dispatch_timeout, &mut state)?;
    }

    event_loop.handle().remove(session_token);
    let signal_dispatcher = signal_registration.map(|(dispatcher, token)| {
        event_loop.handle().remove(token);
        dispatcher
    });
    drop(event_loop);

    if let Some(reason) = state.shutdown {
        log_shutdown(reason);
        return Ok(None);
    }

    info!(
        waited_ms = started.elapsed().as_millis(),
        "logind activated the session"
    );
    Ok(Some((
        session_dispatcher.into_source_inner(),
        signal_dispatcher.map(Dispatcher::into_source_inner),
    )))
}

/// Card and render-node aliases share one physical sysfs device. Paths and
/// DRM minor numbers identify nodes, not GPU ownership.
pub(super) fn physical_drm_identity(path: &Path) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let device = std::fs::metadata(path)?.rdev();
    let (major, minor) = (libc::major(device), libc::minor(device));
    Ok(std::fs::canonicalize(format!(
        "/sys/dev/char/{major}:{minor}/device"
    ))?)
}

pub(super) fn run(options: Options) -> Result<(), Box<dyn Error>> {
    let runtime_limit = options.runtime_limit();
    // calloop's signal source masks only the thread that creates it. Create it
    // before settings, libseat, RTKit, graphics drivers, or any Denial worker
    // can spawn threads so every descendant inherits the mask. A single thread
    // without it receives process-directed control signals with their default
    // action, and `denial-pc refresh` would then terminate the session.
    let signal_source = if runtime_limit != RuntimeLimit::TestOnly {
        Some(Signals::new(&[
            Signal::SIGINT,
            Signal::SIGTERM,
            Signal::SIGUSR1,
            Signal::SIGUSR2,
        ])?)
    } else {
        None
    };

    if runtime_limit == RuntimeLimit::UntilLogout && options.wayland {
        memory_protection::protect_session();
    }

    // Before this login takes the display, let the previous login's session
    // services finish stopping, so the session target starts them afresh.
    if runtime_limit == RuntimeLimit::UntilLogout
        && options.wayland
        && let Err(error) = finish_previous_graphical_session()
    {
        warn!(%error, "starting the graphical session while the previous one may still be stopping");
    }

    let preserve_predecessor = preserves_predecessor_kms_state(
        runtime_limit,
        denial_core::environment::flag("DENIAL_NO_PREDECESSOR"),
    );
    let mut output_configuration = RuntimeOutputConfiguration::from_options(&options);
    // An encrypted home stays unread until the PIN unlocks it: Denial starts
    // on its defaults and reads it then.
    if options.wayland && crate::authentication::home_key::initialize() {
        info!("the encrypted home is locked; starting on defaults until the PIN unlocks it");
    }
    let mut settings = options
        .wayland
        .then(settings::SettingsManager::load)
        .transpose()?;
    if let Some(settings) = settings.as_mut() {
        settings.rotation_lock_supported = options.flutter_bundle.is_some();
        if let Some(rotation) = settings.locked_sensor_rotation() {
            output_configuration.sensor_rotation = rotation;
        }
        settings.current_sensor_rotation = output_configuration.sensor_rotation;
        // A session started beside a monitor follows its flips from the first
        // frame; the phone's screen stays on until the monitor shows one.
        output_configuration.cover.monitor_covers = !settings.phone_screen_with_monitor();
    }
    let mut shortcuts = options.wayland.then(ShortcutManager::load).transpose()?;
    if let Some(settings) = settings.as_mut()
        && let Err(error) = settings.keyboard().compiled_layout_names()
    {
        warn!(
            %error,
            path = %settings.path().display(),
            "configured keyboard is unavailable; using the safe US keymap without overwriting the file"
        );
        settings.replace_invalid_keyboard_with_default();
    }
    if let Some(settings) = settings.as_ref() {
        output_control::restore_color(settings.color());
    }

    // The portal worker's emulated-input requests and inhibitors reach the
    // frame loop through this channel.
    let (portal_commands, portal_command_source) =
        smithay::reexports::calloop::channel::channel::<crate::portal_ipc::PortalCommand>();
    let portal_ipc_server = if options.flutter_bundle.is_some() && options.wayland {
        let initial = settings
            .as_ref()
            .expect("Wayland settings were loaded before portal IPC startup")
            .theme_snapshot();
        Some(PortalIpcServer::start(initial, portal_commands)?)
    } else {
        None
    };

    let (mut session, session_notifier) = LibSeatSession::new()?;
    // logind hands out the device of an inactive session and grants DRM
    // master when it activates the session.
    let owned_fd = session.open(
        Path::new(&options.device),
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
    )?;
    let Some((session_notifier, signal_source)) =
        wait_for_seat_activation(&session, session_notifier, signal_source, runtime_limit)?
    else {
        return Ok(());
    };
    // RTKit grants priority only to active local sessions. Prepare the policy
    // after libseat activation, but keep this thread ordinary until Flutter,
    // graphics drivers, and persistent compositor workers have initialized.
    cpu_scheduling::initialize();
    let seat_name = session.seat();
    let drm_device_id = std::fs::metadata(&options.device)?.rdev();

    // Only after activation: DrmDeviceFd decides once, here, whether it holds
    // DRM master and so must drop and reacquire it across VT switches.
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(owned_fd));
    let render_device = options.render_device.as_deref().unwrap_or(&options.device);
    let render_fd = if render_device == options.device {
        drm_fd.clone()
    } else {
        // Render nodes carry no KMS state and require neither DRM master nor
        // seat activation. Passing one through libseat asks logind to manage
        // it as a seat device, which rejects valid render nodes on systemd.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(render_device)
            .map_err(|error| {
                format!(
                    "could not open independent render device {}: {error}",
                    render_device.display()
                )
            })?;
        let owned_fd: OwnedFd = file.into();
        DrmDeviceFd::new(DeviceFd::from(owned_fd))
    };
    let (drm, drm_notifier) = DrmDevice::new(drm_fd.clone(), false)?;
    if !drm.is_atomic() {
        return Err("the selected DRM device does not expose atomic modesetting".into());
    }
    plane_color::enable(&drm, preserve_predecessor);
    if !preserve_predecessor {
        // A display manager can leave cursor or overlay planes latched when it
        // releases DRM master. Denial composites its cursor into the Flutter
        // scene, so take ownership of those planes before the first Denial
        // commit. Bounded diagnostics keep every predecessor plane untouched
        // because their restore snapshot owns primary planes only.
        kms_state::release_inherited_planes(&drm);
    }
    let mut kms = KmsContext::new(drm);
    let mut frame_event_loop = if runtime_limit != RuntimeLimit::TestOnly {
        let event_loop = EventLoop::<RuntimeState>::try_new()?;
        let mut presentation_clocks = HashMap::<
            crtc::Handle,
            (presentation_clock::FeedbackClock, Option<Instant>, u32),
        >::new();
        event_loop
            .handle()
            .insert_source(drm_notifier, move |event, metadata, state| match event {
                DrmEvent::VBlank(crtc) => {
                    state.pending.remove(&crtc);
                    state.vblank_events += 1;
                    // Preserve the physical edge before any other ready
                    // calloop source, Wayland traversal, or Flutter platform
                    // task is serviced.  The C++ runtime forwards the KMS
                    // presentation timestamp to Flutter; reducing the event
                    // to a bare CRTC here made the later OnVsync timestamp
                    // depend on batching latency instead.
                    let delivered_at = Instant::now();
                    let raw_timestamp = metadata.as_ref().and_then(|metadata| match metadata.time {
                        DrmEventTime::Monotonic(timestamp) => Some(timestamp),
                        DrmEventTime::Realtime(_) => None,
                    });
                    let raw_sequence = metadata.as_ref().map(|metadata| metadata.sequence);
                    let now = monotonic_now();
                    let (clock, last_report, invalid_run) = presentation_clocks.entry(crtc).or_default();
                    let timing = state.presentation_timings
                        .get(&crtc).copied().unwrap_or_default();
                    let feedback = clock.observe(now, raw_timestamp, raw_sequence, timing);
                    // A lone invalid stamp is a startup or wake transient. A
                    // run of them means the kernel's vblank counter stopped,
                    // which leaves the output clock untrained until it moves
                    // again: say so once per run, and when it recovers.
                    const STALE_FLIPS: u32 = 120;
                    if raw_timestamp.is_some() && feedback.timestamp.is_none() {
                        *invalid_run = invalid_run.saturating_add(1);
                        if *invalid_run == STALE_FLIPS {
                            warn!(?crtc, ?raw_timestamp, ?raw_sequence,
                                reason = feedback.timestamp_status, flips = STALE_FLIPS,
                                "DRM presentation timestamps stopped advancing; clients get the refresh edge after the last physical one, the output clock gets no feedback");
                        }
                    } else if feedback.timestamp.is_some() {
                        if *invalid_run >= STALE_FLIPS {
                            info!(?crtc, invalid_flips = *invalid_run,
                                "DRM presentation timestamps advance again");
                        }
                        *invalid_run = 0;
                    }
                    if render_audit_enabled() && (state.vblank_events <= 8
                        || last_report.is_none_or(|last| delivered_at.duration_since(last) >= Duration::from_secs(1))) {
                        info!(target: "deniald::render_audit", source = "drm_feedback", ?crtc,
                            raw_timestamp_us = ?raw_timestamp.map(|time| time.as_micros()),
                            monotonic_us = ?now.map(|time| time.as_micros()),
                            ?raw_sequence, timestamp_status = feedback.timestamp_status,
                            physical_timestamp = feedback.timestamp.is_some(),
                            valid_sequence = feedback.sequence.is_some(),
                            blanking_limit_us = timing.blanking_limit.as_micros(),
                            "DRM completion metadata audit");
                        *last_report = Some(delivered_at);
                    }
                    // Invalid timestamps still retire the completed buffer, but
                    // never train the output phase or masquerade as scanout time.
                    let presented_at = feedback.timestamp;
                    let observed_at = presented_at.zip(now)
                        .map(|(timestamp, now)| presentation_instant(delivered_at, now, timestamp))
                        .unwrap_or(delivered_at);
                    let sequence = feedback.sequence;
                    state.completed_page_flips.push_back(PageFlipCompletion {
                        crtc,
                        observed_at,
                        presented_at,
                        edge: feedback.edge,
                        sequence,
                    });
                }
                DrmEvent::Error(error) => state.error = Some(error.to_string()),
            })?;
        event_loop
            .handle()
            .insert_source(session_notifier, |event, _, state| match event {
                SessionEvent::PauseSession => {
                    if let Some(frontend) = state.wayland.as_mut() {
                        frontend.suspend_input_session();
                        info!("suspended libinput with the libseat session");
                    }
                    wayland_frontend::reset_all_input_devices(state);
                    state.lifecycle.pause_session();
                    // Another session has the seat: bypass charging may hold
                    // for it.
                    crate::charge_hold::follow(state);
                }
                SessionEvent::ActivateSession => {
                    if let Some(frontend) = state.wayland.as_mut() {
                        match frontend.resume_input_session() {
                            Ok(()) => info!("resumed libinput with the libseat session"),
                            Err(error) => {
                                error!(%error, "could not resume input after libseat activation")
                            }
                        }
                    }
                    // libinput sees no lid toggles while the session is away
                    // from its VT.
                    state.lid.request_reading();
                    state.lifecycle.activate_session();
                    crate::charge_hold::follow(state);
                }
            })?;
        event_loop.handle().insert_source(
            signal_source.ok_or("signal source was not prepared before worker startup")?,
            |event, _, state| {
                let reason = match event.signal() {
                    Signal::SIGINT => ShutdownReason::Interrupt,
                    Signal::SIGTERM => ShutdownReason::Terminate,
                    Signal::SIGUSR1 => {
                        state.flutter_reload_requested = true;
                        return;
                    }
                    Signal::SIGUSR2 => {
                        state.kms_reconfigure_requested = true;
                        state.topology_dirty = true;
                        info!("live KMS reconfiguration requested");
                        return;
                    }
                    _ => return,
                };
                session_end::begin(state, session_end::SessionEndGoal::Exit(reason));
            },
        )?;
        event_loop.handle().insert_source(
            UdevBackend::new(&seat_name)?,
            move |event, _, state| match event {
                UdevEvent::Added { device_id, .. } | UdevEvent::Changed { device_id }
                    if device_id == drm_device_id =>
                {
                    state.topology_dirty = true;
                }
                UdevEvent::Removed { device_id } if device_id == drm_device_id => {
                    state.device_removed = true;
                }
                _ => {}
            },
        )?;
        Some(event_loop)
    } else {
        None
    };

    let mut drm_scanner = ConnectorScanner::new();
    // Read only after the signal mask is in place: the D-Bus client starts a
    // worker thread.
    output_configuration.cover.lid_closed = lid_switch::startup_closed();
    let mut policy_journal = output_policy::OutputPolicyJournal::default();
    let mut configured = connected_outputs(
        &mut drm_scanner,
        &kms.drm,
        options.max_outputs,
        &output_configuration,
    )?;
    policy_journal.record(&configured.selection);
    if configured.outputs.is_empty() {
        let event_loop = frame_event_loop
            .as_mut()
            .filter(|_| runtime_limit == RuntimeLimit::UntilLogout)
            .ok_or_else(|| {
                format!(
                    "no connected display can be lit on {}",
                    options.device.display()
                )
            })?;
        let covered = configured.selection.policy == output_policy::OutputPolicy::Covered;
        let Some(presentable) = await_presentable_outputs(
            event_loop,
            &mut kms.drm,
            &mut drm_scanner,
            options.max_outputs,
            &mut output_configuration,
            &mut policy_journal,
            covered,
        )?
        else {
            return Ok(());
        };
        configured = presentable;
        if !preserve_predecessor {
            // Another session may have latched planes while this one waited
            // away from its VT.
            kms_state::release_inherited_planes(&kms.drm);
        }
    }
    if !preserve_predecessor {
        kms_state::release_unlit_outputs(&kms.drm, &configured.unlit, &configured.outputs);
    }
    let outputs = configured.outputs;

    let mut topology = topology_for_outputs(&outputs, &output_configuration)?;
    let snapshot = topology.snapshot();
    let atlas = AtlasPlan::for_snapshot(&snapshot).ok_or("topology produced no atlas")?;
    let mut wayland = if options.wayland {
        let event_loop = frame_event_loop
            .as_mut()
            .ok_or("Wayland frontend has no event loop")?;
        let mut frontend = wayland_frontend::WaylandFrontend::new(
            event_loop,
            &snapshot,
            session.clone(),
            &seat_name,
            drm_fd.clone(),
            render_fd.clone(),
            wayland_frontend::FrontendConfig {
                xwayland_enabled: options.xwayland,
                work_area: options.work_area.clone(),
                scrolling_layout_axes: output_configuration.scrolling_layout_axes.clone(),
                settings: settings
                    .take()
                    .expect("Wayland settings were loaded before frontend startup"),
                shortcuts: shortcuts
                    .take()
                    .expect("Wayland shortcuts were loaded before frontend startup"),
            },
        )?;
        frontend.set_dark_panels(configured.selection.dark_panels());
        let x11_display = frontend.xdisplay_name();
        info!(
            wayland_display = ?frontend.socket_name(),
            x11_display = ?x11_display,
            "Wayland frontend listening"
        );
        Some(frontend)
    } else {
        None
    };
    kms.scanouts.reserve(outputs.len());

    // Keep each CRTC on the primary plane it already shows: the kernel refuses
    // to move a plane to another CRTC in one commit, and Smithay otherwise
    // hands the first free plane to whichever output comes first.
    let inherited_planes = outputs
        .iter()
        .filter_map(|output| {
            let primary = kms.drm.planes(&output.crtc).ok()?.primary;
            primary.iter().find_map(|plane| {
                let shown = kms.drm.get_plane(plane.handle).ok()?.crtc() == Some(output.crtc);
                shown
                    .then(|| kms.drm.claim_plane(plane.handle, output.crtc))
                    .flatten()
            })
        })
        .collect::<Vec<_>>();
    for output in outputs {
        let original_mode = match kms.drm.get_crtc(output.crtc)?.mode() {
            Some(mode) => mode,
            None => {
                info!(
                    output = output.name,
                    crtc = ?output.crtc,
                    "selected output was inactive before Denial takeover"
                );
                output.mode
            }
        };
        let surface = kms
            .drm
            .create_surface(output.crtc, output.mode, &[output.connector])?;
        stage_output_vrr(&surface, &output)?;
        let plane_properties = AtlasPlaneProperties::load(&kms.drm, surface.plane())?;
        let source_rect = atlas
            .outputs
            .iter()
            .find(|planned| planned.id == output.id)
            .ok_or("output missing from atlas plan")?
            .source_rect;

        kms.scanouts.push(Scanout {
            output,
            surface,
            plane_properties,
            source_rect,
            original_mode,
            powered: true,
            refresh_mode: None,
            overlays: Default::default(),
        });
    }
    drop(inherited_planes);

    let gbm = GbmDevice::new(render_fd.clone()).map_err(|error| {
        // This fd is already open. GBM can return ENOENT when loading its
        // backend fails, so its errno must not imply a missing DRM node.
        format!(
            "GBM backend initialization failed for already-open DRM device {}: {error}. \
             The DRM device was opened successfully; the GBM error can instead refer to \
             loading a graphics driver or its dependencies. Check preceding Mesa loader \
             messages on stderr or in the display manager's session logs. On NixOS, \
             a package built with another Nixpkgs revision can use a glibc incompatible \
             with drivers in /run/opengl-driver; use the programs.denial module's \
             default package (pkgs.denial) to build against the host's dependencies.",
            render_device.display()
        )
    })?;
    let gbm_flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
    let mut allocator = GbmAllocator::new(gbm.clone(), gbm_flags);
    let scanout_gbm = GbmDevice::new(drm_fd.clone())?;
    let mut scanout_allocator = ScanoutAllocator::gbm(
        GbmAllocator::new(scanout_gbm, scanout_gbm_flags(false)),
        drm_fd.clone(),
        false,
    );
    // SAFETY: the GBM device outlives the EGL display, context, renderer and
    // every imported dmabuf created below. All of them are dropped in this
    // function before `gbm`, `render_fd`, and `drm_fd`.
    let egl_display = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(|error| {
        format!(
            "could not create EGL display for {}: {error}",
            render_device.display()
        )
    })?;
    scanout_allocator.enable_scene_transfer(gbm.clone(), render_fd.clone(), &egl_display)?;
    if let Ok(Some(node)) = smithay::backend::egl::EGLDevice::device_for_display(&egl_display)
        .and_then(|device| device.try_get_render_node())
        && let Some(path) = node.dev_path()
    {
        let actual = physical_drm_identity(&path)?;
        if actual != physical_drm_identity(render_device)? {
            return Err(format!(
                "EGL selected {} instead of requested scene GPU {}",
                path.display(),
                render_device.display()
            )
            .into());
        }
        info!(node=%path.display(), device=%actual.display(), "verified scene EGL device identity");
    }
    let render_outputs = atlas
        .render_outputs(&snapshot)
        .ok_or("initial Flutter output plans do not match topology")?;
    let mut swapchains = RenderSwapchains {
        desktop_size: atlas.pixel_size,
        swapchains: OutputSwapchains::allocate(
            &mut scanout_allocator,
            &render_outputs,
            &kms.scanouts,
            egl_display.dmabuf_render_formats(),
            options.flutter_offscreen_blit,
        )?,
    };
    let egl_context = egl_context::create_render_context(&egl_display)?;
    // SAFETY: `egl_context` is current only through this renderer and remains
    // alive for the renderer's entire lifetime.
    let mut renderer = unsafe { GlesRenderer::new(egl_context)? };
    if let Some(frontend) = wayland.as_mut() {
        frontend.init_renderer(&mut renderer)?;
    }
    kms_render::render_blank_output_swapchains(&mut renderer, swapchains.outputs_mut())?;

    info!(
        device = %options.device.display(),
        render_device = %render_device.display(),
        outputs = kms.scanouts.len(),
        atlas_width = atlas.pixel_size.width,
        atlas_height = atlas.pixel_size.height,
        "testing initial atomic scanout state"
    );

    let mut restore_state = if !preserve_predecessor {
        // The display manager/logind may disable its CRTC between libseat
        // activation and this point. A real login session hands KMS back by
        // releasing DRM master; it must not depend on cloning a greeter
        // framebuffer that may already have disappeared.
        let state = RestoreState::for_session_handoff(&kms.scanouts)?;
        info!("using display-manager KMS handoff without predecessor restore");
        state
    } else {
        let state = RestoreState::capture(&kms.drm, &kms.scanouts)?;
        state.test(&kms.drm)?;
        if state.owned_framebuffer_count() == 0 {
            // No primary plane was bound before Denial acquired DRM master.
            // There is no predecessor image to preserve, so use the same
            // non-primary-plane cleanup as an explicit session handoff.
            kms_state::release_inherited_planes(&kms.drm);
            info!(
                outputs = kms.scanouts.len(),
                "no predecessor KMS scanout detected; inactive state will be restored"
            );
        } else {
            info!(
                properties = state.property_count(),
                framebuffer_aliases = state.owned_framebuffer_count(),
                outputs = kms.scanouts.len(),
                "pre-Denial KMS state is atomically restorable"
            );
        }
        state
    };

    for scanout in &kms.scanouts {
        let (framebuffer, state) = current_scanout_state(scanout, &swapchains)?;
        scanout.surface.test_state([state], true)?;
        let mode = denial_kms::mode_refresh::output_mode(scanout.output.mode);
        info!(
            output = scanout.output.name,
            crtc = ?scanout.output.crtc,
            plane = ?scanout.surface.plane(),
            source = ?scanout.source_rect,
            ?framebuffer,
            refresh_millihz = mode.refresh,
            "atomic TEST_ONLY accepted"
        );
    }

    let output_control = if options.flutter_bundle.is_some() {
        use smithay::reexports::calloop::channel::Event as ChannelEvent;

        let initial = output_control_state(
            &drm_scanner,
            &kms.scanouts,
            &topology,
            &output_configuration,
            options.output_config.is_some(),
            None,
        )?;
        let (settings_revision, settings_document) = match wayland.as_ref() {
            Some(frontend) => (
                frontend.settings.revision(),
                frontend.settings.document_json()?,
            ),
            None => (1, "{}".to_owned()),
        };
        let (server, source) =
            OutputControlServer::start(initial, settings_revision, settings_document)?;
        frame_event_loop
            .as_mut()
            .ok_or("output control has no event loop")?
            .handle()
            .insert_source(source, |event, _, state: &mut RuntimeState| {
                if let ChannelEvent::Msg(request) = event {
                    state.receive_control(request);
                }
            })?;
        Some(server)
    } else {
        None
    };

    if portal_ipc_server.is_some() {
        use smithay::reexports::calloop::channel::Event as ChannelEvent;

        use crate::portal_ipc::PortalCommand;

        frame_event_loop
            .as_mut()
            .ok_or("the portal has no event loop")?
            .handle()
            .insert_source(
                portal_command_source,
                |event, _, state: &mut RuntimeState| {
                    let ChannelEvent::Msg(command) = event else {
                        return;
                    };
                    match command {
                        PortalCommand::Eis(command) => {
                            if state.wayland.is_some() {
                                wayland_frontend::eis_command(state, command);
                            }
                        }
                        PortalCommand::Inhibit { inhibits } => state.set_portal_inhibits(inhibits),
                        PortalCommand::UserActivity => state.note_portal_user_activity(),
                    }
                },
            )?;
    }

    let mut flutter_launcher = if let Some(bundle) = options.flutter_bundle.as_deref() {
        use smithay::reexports::calloop::channel::{Event as ChannelEvent, channel};

        let event_loop = frame_event_loop
            .as_mut()
            .ok_or("Flutter runtime has no event loop")?;
        let (sender, source) = channel();
        event_loop.handle().insert_source(
            source,
            |event, _, state: &mut RuntimeState| match event {
                ChannelEvent::Msg(flutter_runtime::RuntimeEvent::SampledBuffersReady {
                    fence,
                    batch,
                }) => state.sampled_buffer_releases.push((fence, batch)),
                ChannelEvent::Msg(event) => state.flutter_events.push(event),
                ChannelEvent::Closed => state.flutter_channel_closed = true,
            },
        )?;
        Some(FlutterLauncher::new(
            FlutterLaunchConfiguration {
                bundle,
                offscreen_blit: options.flutter_offscreen_blit,
                debug_bundle: options.flutter_debug_bundle.clone(),
                ui_workspace: options.flutter_ui_workspace.clone(),
            },
            sender,
            wayland
                .as_ref()
                .map(|frontend| frontend.socket_name().to_os_string()),
            wayland
                .as_ref()
                .and_then(|frontend| frontend.xdisplay_name()),
            output_control
                .as_ref()
                .map(OutputControlServer::socket_path_os_string),
            options.work_area.clone(),
            // A locked encrypted home opens only with the PIN.
            options.start_locked || crate::authentication::home_key::locked(),
        )?)
    } else {
        None
    };
    let mut flutter = if let Some(launcher) = flutter_launcher.as_mut() {
        Some(launcher.start(
            &renderer,
            swapchains.outputs(),
            &kms.scanouts,
            &snapshot,
            &atlas,
        )?)
    } else {
        None
    };

    if runtime_limit == RuntimeLimit::TestOnly {
        kms.pause();
        info!("TEST_ONLY complete; scanout was not changed and surface teardown is inert");
        return Ok(());
    }

    let gamma_control = Arc::new(Mutex::new(gamma_control::GammaController::default()));
    let mut systemd_environment_restore = None;
    let runtime_outcome = catch_unwind(AssertUnwindSafe(|| -> Result<_, Box<dyn Error>> {
        for scanout in &kms.scanouts {
            let (_, state) = current_scanout_state(scanout, &swapchains)?;
            scanout
                .surface
                .commit([state], false)
                .map_err(|error| format!("initial KMS commit failed: {error}"))?;
        }
        // A display manager, D-Bus activated desktop services, and optional
        // session managers must only observe Denial after the shell is alive
        // and every initial scanout has accepted a real commit. Publishing at
        // this boundary makes the standard activation environment double as
        // the compositor's readiness signal without coupling it to a launcher.
        if let Some(frontend) = wayland.as_ref() {
            match publish_session_activation_environment(
                frontend.socket_name(),
                frontend.xdisplay_name().as_deref(),
                output_control
                    .as_ref()
                    .map(|server| server.socket_path().as_os_str()),
                options.polkit_agent,
            ) {
                Ok(activation) => systemd_environment_restore = activation.into_systemd_restore(),
                Err(error) => {
                    warn!(%error, "could not activate the compositor session environment")
                }
            }
        }
        // Apps that keep the screen on call org.freedesktop.ScreenSaver
        // directly, which nothing activates; the portal owns it, so it
        // starts with the session instead of with the first portal call.
        if runtime_limit == RuntimeLimit::UntilLogout && portal_ipc_server.is_some() {
            crate::session_activation::start_portal();
        }
        // Non-systemd sessions also get the dedicated authentication agent.
        // This starts its backend only; the agent opens UI on a Polkit challenge.
        if runtime_limit == RuntimeLimit::UntilLogout
            && systemd_environment_restore.is_none()
            && wayland.is_some()
            && options.polkit_agent
            && std::env::var("DENIAL_POLKIT_AGENT").as_deref() != Ok("0")
            && let Some(runtime) = flutter.as_mut()
        {
            let binary = std::env::var("DENIAL_POLKIT_BINARY")
                .unwrap_or_else(|_| "denial-polkit-agent".into());
            if let Err(error) =
                runtime.start_startup_application(vec![binary], "dev.denial.Polkit.desktop")
            {
                warn!(%error, "could not start authentication agent");
            }
        }
        // Onboarding belongs to compositor startup, not a systemd/XDG
        // autostart generator (which may be absent or already active).
        // The native application checks its completion marker before opening a window.
        // Bounded diagnostics and tests must never launch user applications.
        if runtime_limit == RuntimeLimit::UntilLogout
            && wayland.is_some()
            && !crate::authentication::home_key::locked()
            && let Some(runtime) = flutter.as_mut()
            && let Some(arguments) = welcome::launch_arguments()
            && let Err(error) =
                runtime.start_startup_application(arguments, "org.denialwm.Welcome.desktop")
        {
            warn!(%error, "could not start Welcome");
        }
        // Denial was updated under a confirmed plugin composition. The plugin
        // manager rebuilds it in the background, keeps the user informed and
        // applies it at a quiet moment; the packaged shell runs meanwhile.
        if runtime_limit == RuntimeLimit::UntilLogout
            && wayland.is_some()
            && !crate::authentication::home_key::locked()
            && flutter_launcher
                .as_ref()
                .is_some_and(FlutterLauncher::plugin_rebuild_needed)
            && let Some(runtime) = flutter.as_mut()
        {
            if let Some(arguments) = plugin_bundle::resume_arguments() {
                if let Err(error) =
                    runtime.start_startup_application(arguments, "org.denialwm.Settings.desktop")
                {
                    warn!(%error, "could not start the plugin rebuild after a Denial update");
                }
            } else {
                info!(
                    "plugins need a rebuild for this Denial version; the plugin manager is not installed"
                );
            }
        }
        let (duration, frame_limit) = match runtime_limit {
            RuntimeLimit::Frames(frame_count) => (None, Some(frame_count)),
            RuntimeLimit::Duration(duration) => (Some(duration), None),
            RuntimeLimit::UntilLogout => (None, None),
            RuntimeLimit::TestOnly => {
                return Err("Flutter loop selected with an incompatible runtime limit".into());
            }
        };
        run_flutter_event_loop(FlutterEventLoopContext {
            renderer: &mut renderer,
            drm: &mut kms.drm,
            swapchain: &mut swapchains,
            scanouts: &mut kms.scanouts,
            restore_state: &mut restore_state,
            drm_scanner: &mut drm_scanner,
            allocator: &mut allocator,
            scanout_allocator: &mut scanout_allocator,
            topology: &mut topology,
            max_outputs: options.max_outputs,
            output_configuration,
            output_policy_journal: policy_journal,
            output_config: options.output_config.clone(),
            output_control: output_control
                .as_ref()
                .ok_or("Flutter output control was not initialized")?
                .publisher(),
            portal_ipc: portal_ipc_server.as_ref().map(PortalIpcServer::publisher),
            wayland: wayland.ok_or("--flutter-bundle requires --wayland")?,
            gamma_control: Arc::clone(&gamma_control),
            flutter: &mut flutter,
            flutter_launcher: flutter_launcher
                .as_mut()
                .ok_or("Flutter launcher was not initialized")?,
            duration,
            frame_limit,
            event_loop: frame_event_loop
                .as_mut()
                .ok_or("Flutter event loop has no event source")?,
        })
        .map_err(|error| format!("Flutter event loop failed: {error}").into())
    }));

    let current_fb = runtime_outcome
        .as_ref()
        .ok()
        .and_then(|result| result.as_ref().ok())
        .copied()
        .unwrap_or_else(|| swapchains.representative_framebuffer());

    let gamma_restore_failures = if kms.drm.is_active() {
        gamma_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restore_all(&kms.drm)
    } else {
        Vec::new()
    };
    if runtime_limit == RuntimeLimit::UntilLogout {
        // This is the last-resort teardown boundary for a real login session.
        // The orderly path already drains pending flips and releases master,
        // but an error or panic can leave the Flutter loop before reaching
        // that code. Never let such an exceptional exit fall through to the
        // synchronous atomic restore below: the display manager owns the next
        // modeset. The Flutter event loop only borrows its runtime, so an
        // exceptional return also retains the engine until after this handoff.
        kms.pause();
    }
    let restore = kms.restore_once(&restore_state, current_fb);
    let restored = restore.restored;
    let mut restore_failures = restore.failures;
    restore_failures.extend(gamma_restore_failures);

    if let Some(restore) = systemd_environment_restore.as_ref()
        && let Err(error) = stop_systemd_graphical_session(restore)
    {
        warn!(%error, "could not stop the Denial graphical-session target and restore its activation environment");
    }

    match runtime_outcome {
        Ok(Ok(_)) if restore_failures.is_empty() => {}
        Ok(Ok(_)) => return Err(restore_failures.join("; ").into()),
        Ok(Err(runtime_error)) => {
            let mut failures = vec![runtime_error.to_string()];
            failures.extend(restore_failures);
            return Err(failures.join("; ").into());
        }
        Err(payload) => {
            if !restore_failures.is_empty() {
                error!(
                    failures = ?restore_failures,
                    "KMS restore reported failures while containing a Rust panic"
                );
            }
            resume_unwind(payload);
        }
    }

    if restored {
        info!("KMS hold complete; original atomic state restored");
    } else {
        info!("KMS hold complete; DRM ownership released without atomic restore");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::channel::{Channel, Event as ChannelEvent, channel};
    use smithay::reexports::calloop::{EventSource, Poll, Readiness, Token, TokenFactory};

    impl SignalEvent for Signal {
        fn signal_kind(&self) -> Signal {
            *self
        }
    }

    struct MsgSource<E>(Channel<E>);

    impl<E> EventSource for MsgSource<E> {
        type Event = E;
        type Metadata = ();
        type Ret = ();
        type Error = std::io::Error;

        fn process_events<F>(
            &mut self,
            readiness: Readiness,
            token: Token,
            mut callback: F,
        ) -> Result<PostAction, Self::Error>
        where
            F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
        {
            self.0
                .process_events(readiness, token, |event, _| {
                    if let ChannelEvent::Msg(message) = event {
                        callback(message, &mut ());
                    }
                })
                .map_err(|error| std::io::Error::other(error.to_string()))
        }

        fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
            self.0.register(poll, factory)
        }

        fn reregister(
            &mut self,
            poll: &mut Poll,
            factory: &mut TokenFactory,
        ) -> calloop::Result<()> {
            self.0.reregister(poll, factory)
        }

        fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
            self.0.unregister(poll)
        }
    }

    #[test]
    fn until_logout_waits_without_timeout_while_bounded_runs_keep_limit() {
        assert_eq!(seat_activation_timeout(RuntimeLimit::UntilLogout), None);
        assert_eq!(
            seat_activation_timeout(RuntimeLimit::TestOnly),
            Some(SEAT_ACTIVATION_TIMEOUT)
        );
        assert_eq!(
            seat_activation_timeout(RuntimeLimit::Frames(1)),
            Some(SEAT_ACTIVATION_TIMEOUT)
        );
        assert_eq!(
            seat_activation_timeout(RuntimeLimit::Duration(Duration::from_secs(1))),
            Some(SEAT_ACTIVATION_TIMEOUT)
        );
    }

    #[test]
    fn unlimited_wait_returns_both_sources_after_activation() {
        let (session_tx, session_rx) = channel::<SessionEvent>();
        let (signal_tx, signal_rx) = channel::<Signal>();
        session_tx.send(SessionEvent::PauseSession).unwrap();
        signal_tx.send(Signal::SIGUSR1).unwrap();
        signal_tx.send(Signal::SIGUSR2).unwrap();

        let activator = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            session_tx.send(SessionEvent::ActivateSession).unwrap();
            session_tx
        });

        let (session_source, signal_source) = wait_for_seat_activation_events(
            MsgSource(session_rx),
            Some(MsgSource(signal_rx)),
            None,
        )
        .unwrap()
        .expect("activation should resume startup");
        let session_tx = activator.join().unwrap();

        // Both sources must be unregistered cleanly and reusable in the frame loop.
        let mut next_loop = EventLoop::<bool>::try_new().unwrap();
        next_loop
            .handle()
            .insert_source(session_source, |event, _, active| {
                *active = matches!(event, SessionEvent::ActivateSession);
            })
            .unwrap();
        next_loop
            .handle()
            .insert_source(signal_source.unwrap(), |_, _, _| {})
            .unwrap();
        session_tx.send(SessionEvent::ActivateSession).unwrap();
        let mut active = false;
        next_loop.dispatch(Duration::from_millis(50), &mut active).unwrap();
        assert!(active);
        drop(signal_tx);
    }

    #[test]
    fn shutdown_signals_end_unlimited_wait_cleanly() {
        for signal in [Signal::SIGINT, Signal::SIGTERM] {
            let (_session_tx, session_rx) = channel::<SessionEvent>();
            let (signal_tx, signal_rx) = channel::<Signal>();
            let stopper = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(15));
                signal_tx.send(signal).unwrap();
                signal_tx
            });

            let result = wait_for_seat_activation_events(
                MsgSource(session_rx),
                Some(MsgSource(signal_rx)),
                None,
            )
            .unwrap();
            let _signal_tx = stopper.join().unwrap();
            assert!(result.is_none());
        }
    }

    #[test]
    fn shutdown_wins_when_signal_and_activation_arrive_together() {
        let (session_tx, session_rx) = channel::<SessionEvent>();
        let (signal_tx, signal_rx) = channel::<Signal>();
        session_tx.send(SessionEvent::ActivateSession).unwrap();
        signal_tx.send(Signal::SIGTERM).unwrap();

        let result = wait_for_seat_activation_events(
            MsgSource(session_rx),
            Some(MsgSource(signal_rx)),
            None,
        )
        .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn bounded_wait_errors_when_session_never_activates() {
        let (_session_tx, session_rx) = channel::<SessionEvent>();
        let error = wait_for_seat_activation_events(
            MsgSource(session_rx),
            None::<MsgSource<Signal>>,
            Some(Duration::from_millis(20)),
        )
        .err()
        .expect("bounded wait should fail when activation never arrives");
        assert_eq!(error.to_string(), "logind did not activate the session");
    }
}
