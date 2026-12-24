//! Authentication, clipboard, controls, notifications, and software-keyboard synchronization.

use super::*;
use serde_json::json;

pub(super) fn synchronize_fingerprint_display_wake(
    scanouts: &[Scanout],
    scheduler: &output_scheduler::OutputScheduler,
    events: &mut RuntimeState,
    now: Instant,
) {
    // Do not scan outputs or acquire the authentication mutex on unrelated
    // client/KMS wakes. Keep servicing every active unlock until it settles.
    if !events
        .authentication
        .as_ref()
        .is_some_and(|auth| auth.fingerprint_unlock_pending())
    {
        return;
    }
    let outputs_ready = !scanouts.is_empty()
        && scanouts.iter().all(|scanout| {
            scanout.powered
                && scheduler.ready_for_unlock(scanout.output.id)
                && events.output_power_requests.get(&scanout.output.id) != Some(&false)
        });
    let wake = events
        .authentication
        .as_ref()
        .is_some_and(|authentication| authentication.advance_fingerprint_unlock(now, outputs_ready));
    if wake {
        events.fingerprint.authenticated_wake();
        events.note_user_activity();
        for scanout in scanouts {
            events.output_power_requests.insert(scanout.output.id, true);
        }
    }
}

/// The encrypted home the PIN just unlocked: the person's settings reload as
/// a live edit does, the session's programs start, their shortcuts and
/// window placements are read, and Welcome starts if it never ran.
pub(super) fn read_unlocked_home(
    runtime: &flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) {
    events.home_unlock_pending = false;
    info!("the encrypted home is unlocked; reading the person's files");
    events.settings_external_change_pending = true;
    super::session_activation::start_unlocked_session();
    if let Some(mut engine) = events.frontend_mut().read_unlocked_home() {
        engine.set_plugin_actions(&events.plugin_actions);
        events.native_escape_shortcut = engine;
    }
    if let Some(arguments) = super::welcome::launch_arguments()
        && let Err(error) =
            runtime.start_startup_application(arguments, "org.denialwm.Welcome.desktop")
    {
        warn!(%error, "could not start Welcome");
    }
}

pub(super) fn synchronize_authentication_boundary(events: &mut RuntimeState) {
    let locked = events
        .authentication
        .as_ref()
        .is_some_and(|authentication| authentication.locked());
    if locked == events.session_lock_applied {
        return;
    }

    if !locked {
        events.fingerprint.unlocked();
    }

    // Balance every client-visible press and cancel every active pointer,
    // touch or keyboard grab before changing the routing boundary. On unlock,
    // this also prevents the Enter used for PAM submission from leaking into
    // the previously focused application.
    wayland_frontend::reset_all_input_devices(events);
    events.session_lock_applied = locked;
    if events
        .wayland
        .as_mut()
        .is_some_and(|frontend| frontend.set_input_method_blocked(locked))
    {
        events.scene_sync.mark_dirty();
    }
    events.frontend_mut().set_windows_covered(locked);
    if locked {
        events.pending_shell_actions.clear();
        events.plugin_actions.pending.clear();
    } else {
        events.home_unlock_pending |= super::authentication::home_key::take_unlocked();
        // Fingerprint authentication can succeed without keyboard or pointer
        // activity. Wake idle-blanked outputs and restart the idle deadlines
        // before allowing the unlocked session to accept input.
        events.note_user_activity();
        if let Some(authentication) = events.authentication.as_ref() {
            authentication.acknowledge_unlocked_boundary();
        }
    }
    // The security boundary changes routing, not Wayland scene metadata. The
    // input-method branch above dirties the scene when blocking it actually
    // changes a visible popup; forcing an unconditional full scene traversal
    // here would put unrelated synchronous work on the first lock/unlock frame.
    info!(locked, "Denial native session security state changed");
}

pub(super) fn synchronize_clipboard(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let locked = events.secure_session_locked();
    events.clipboard.set_locked(locked);
    if locked || !events.clipboard.has_pending_capture() {
        wayland_frontend::cancel_clipboard_captures(events);
    }
    if locked {
        wayland_frontend::cancel_primary_copy(events);
        if let Some(frontend) = events.wayland.as_mut() {
            frontend.clear_primary_selection_tracker();
        }
        events.pending_flutter_paste = None;
        events.clipboard.take_actions();
    } else {
        let actions = events.clipboard.take_actions();
        wayland_frontend::apply_clipboard_actions(events, actions);
        if let Some(text) = events.pending_flutter_paste.take() {
            let _ = runtime.flutter_paste_text(&text)?;
        }
    }
    runtime.publish_clipboard_state()
}

pub(super) fn synchronize_system_control_events(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    expire_system_control_waits(events);
    if events.system_controls.is_none() {
        runtime.drain_audio_requests().for_each(drop);
        runtime.drain_brightness_requests().for_each(drop);
        runtime.drain_flashlight_requests().for_each(drop);
        while let Some(request) = events.control.system.pop_front() {
            let (_, reply) = request.into_parts();
            let _ = reply.send(Err(OutputControlFailure::new(
                "unavailable",
                "native system controls are unavailable",
            )));
        }
        return Ok(());
    }
    if events.secure_session_locked() {
        let ringing = events.phone_call_ringing();
        for request in runtime.drain_audio_requests() {
            match request {
                system_controls::AudioRequest::ReadCallVolume
                | system_controls::AudioRequest::SetCallVolume(_) => {
                    if let Some(controls) = events.system_controls.as_ref() {
                        controls.handle_audio_request(request);
                    }
                }
                system_controls::AudioRequest::SetRingVolume(percent) if ringing => {
                    apply_ring_volume_request(events, percent);
                }
                _ => {}
            }
        }
        // A read changes nothing, and the shell shows no brightness slider
        // without its answer.
        if let Some(controls) = events.system_controls.as_ref() {
            for request in runtime.drain_brightness_requests() {
                if matches!(request, system_controls::BrightnessRequest::Read { .. }) {
                    controls.handle_brightness_request(request);
                }
            }
            // The phone's lock screen has a button for the flashlight.
            let phone = events.frontend().mobile_shell();
            for request in runtime.drain_flashlight_requests() {
                if phone || matches!(request, system_controls::FlashlightRequest::Read) {
                    controls.handle_flashlight_request(request);
                }
            }
        }
        while let Some(request) = events.control.system.pop_front() {
            let (_, reply) = request.into_parts();
            let _ = reply.send(Err(OutputControlFailure::new(
                "locked",
                "system controls are unavailable while the session is locked",
            )));
        }
    } else {
        for request in runtime.drain_audio_requests() {
            match request {
                system_controls::AudioRequest::SetRingVolume(percent) => {
                    apply_ring_volume_request(events, percent);
                }
                other => {
                    if let Some(controls) = events.system_controls.as_ref() {
                        controls.handle_audio_request(other);
                    }
                }
            }
        }
        if let Some(controls) = events.system_controls.as_ref() {
            for request in runtime.drain_brightness_requests() {
                controls.handle_brightness_request(request);
            }
            for request in runtime.drain_flashlight_requests() {
                controls.handle_flashlight_request(request);
            }
            while let Some(request) = events.control.system.pop_front() {
                let (command, reply) = request.into_parts();
                let (accepted, wait) = match command {
                    SystemControlCommand::Audio(request) => {
                        let wait = match &request {
                            system_controls::AudioRequest::ReadLevel => {
                                Some(SystemControlWaitKind::AudioLevel)
                            }
                            system_controls::AudioRequest::RequestStreams => {
                                Some(SystemControlWaitKind::AudioStreams)
                            }
                            system_controls::AudioRequest::RequestDevices => {
                                Some(SystemControlWaitKind::AudioDevices)
                            }
                            system_controls::AudioRequest::RequestInputs
                            | system_controls::AudioRequest::Change(_)
                            | system_controls::AudioRequest::SetLevel { .. }
                            | system_controls::AudioRequest::SetCallVolume(_)
                            | system_controls::AudioRequest::ReadCallVolume
                            | system_controls::AudioRequest::SetAnyCallVolume(_)
                            | system_controls::AudioRequest::SetRingVolume(_)
                            | system_controls::AudioRequest::SetStreamLevel { .. }
                            | system_controls::AudioRequest::SetDevice { .. } => None,
                        };
                        (controls.handle_audio_request(request), wait)
                    }
                    SystemControlCommand::Brightness(request) => {
                        let wait = match &request {
                            system_controls::BrightnessRequest::Read { monitor_id, .. } => {
                                Some(SystemControlWaitKind::Brightness(*monitor_id))
                            }
                            system_controls::BrightnessRequest::Set { .. } => None,
                        };
                        (controls.handle_brightness_request(request), wait)
                    }
                    SystemControlCommand::Flashlight(request) => {
                        let wait = match &request {
                            system_controls::FlashlightRequest::Read => {
                                Some(SystemControlWaitKind::Flashlight)
                            }
                            system_controls::FlashlightRequest::Set { .. }
                            | system_controls::FlashlightRequest::Toggle => None,
                        };
                        (controls.handle_flashlight_request(request), wait)
                    }
                };
                if !accepted {
                    let _ = reply.send(Err(OutputControlFailure::new(
                        "busy",
                        "the native system-control queue is full",
                    )));
                } else if let Some(kind) = wait {
                    const MAX_PENDING_SYSTEM_CONTROL_WAITS: usize = 64;
                    if events.control.system_waits.len() >= MAX_PENDING_SYSTEM_CONTROL_WAITS {
                        let _ = reply.send(Err(OutputControlFailure::new(
                            "busy",
                            "too many system-control reads are pending",
                        )));
                    } else {
                        events
                            .control
                            .system_waits
                            .push_back(PendingSystemControlWait::new(kind, reply));
                    }
                } else {
                    let _ = reply.send(Ok(json!({"accepted": true})));
                }
            }
        }
    }
    while let Some((previous, percent)) = events.pending_ring_volume_events.pop_front() {
        runtime.send_system_control_event(&system_controls::SystemControlEvent::RingVolume {
            previous,
            percent,
        })?;
    }
    let Some(controls) = events.system_controls.as_ref() else {
        return Ok(());
    };
    let mut audio_activity = None;
    let ringing = events.phone_call_ringing();
    if controls.take_event_signal() {
        while let Some(mut event) = controls.try_event() {
            if let system_controls::SystemControlEvent::AudioActivity(activity) = &mut event {
                if let Some(wayland) = events.wayland.as_ref() {
                    wayland.name_stream_apps(&mut activity.playing);
                    wayland.name_stream_apps(&mut activity.recording);
                }
                audio_activity = Some(std::mem::take(activity));
                continue;
            }
            if let (
                Some(wayland),
                system_controls::SystemControlEvent::AudioStreams(streams)
                | system_controls::SystemControlEvent::AudioInputs(
                    system_controls::AudioInputState { streams, .. },
                ),
            ) = (events.wayland.as_ref(), &mut event)
            {
                wayland.name_stream_apps(streams);
            }
            resolve_system_control_waits(&mut events.control.system_waits, &event);
            if ringing
                && matches!(
                    event,
                    system_controls::SystemControlEvent::AudioLevel {
                        from_key: false,
                        request_serial: 0,
                        ..
                    }
                )
            {
                continue;
            }
            runtime.send_system_control_event(&event)?;
        }
    }
    if let Some(activity) = audio_activity {
        events.set_audio_activity(activity);
    }
    Ok(())
}

fn apply_ring_volume_request(events: &mut RuntimeState, percent: u8) {
    let Some(frontend) = events.wayland.as_mut() else {
        return;
    };
    match frontend
        .settings
        .set_ring_volume(f64::from(percent.min(100)) / 100.0)
    {
        Ok(_) => {
            events.ring_settings_sync_pending = true;
        }
        Err(error) => {
            warn!(%error, "could not set ring volume");
        }
    }
}

fn expire_system_control_waits(events: &mut RuntimeState) {
    let pending = events.control.system_waits.len();
    if pending == 0 {
        return;
    }
    let now = Instant::now();
    for _ in 0..pending {
        let Some(wait) = events.control.system_waits.pop_front() else {
            break;
        };
        if wait.expired(now) {
            let _ = wait.reply.send(Err(OutputControlFailure::new(
                "timeout",
                "the native system-control worker did not answer in time",
            )));
        } else {
            events.control.system_waits.push_back(wait);
        }
    }
}

fn resolve_system_control_waits(
    pending_waits: &mut VecDeque<PendingSystemControlWait>,
    update: &system_controls::SystemControlEvent,
) {
    let (kind, result) = match update {
        system_controls::SystemControlEvent::CallVolume { .. }
        | system_controls::SystemControlEvent::CallVolumeSnapshot { .. }
        | system_controls::SystemControlEvent::RingVolume { .. }
        | system_controls::SystemControlEvent::AudioInputs(_)
        | system_controls::SystemControlEvent::AudioActivity(_) => return,
        system_controls::SystemControlEvent::AudioLevel {
            level,
            muted,
            limit_reached,
            request_serial,
            ..
        } => (
            SystemControlWaitKind::AudioLevel,
            json!({
                "level": level.clamp(0.0, 1.0),
                "muted": muted,
                "limit_reached": limit_reached,
                "request_serial": request_serial,
            }),
        ),
        system_controls::SystemControlEvent::AudioStreams(streams) => (
            SystemControlWaitKind::AudioStreams,
            json!({
                "streams": streams.iter().map(|stream| json!({
                    "id": stream.id,
                    "name": stream.name,
                    "level": f64::from(stream.level_percent.min(100)) / 100.0,
                    "muted": stream.muted,
                })).collect::<Vec<_>>(),
            }),
        ),
        system_controls::SystemControlEvent::AudioDevices(devices) => (
            SystemControlWaitKind::AudioDevices,
            json!({
                "devices": devices.iter().map(|device| json!({
                    "name": device.name,
                    "description": device.description,
                    "active": device.active,
                    "available": device.available,
                })).collect::<Vec<_>>(),
            }),
        ),
        system_controls::SystemControlEvent::BrightnessLevel {
            monitor_id, level, ..
        } => (
            SystemControlWaitKind::Brightness(*monitor_id),
            json!({
                "monitor_id": monitor_id,
                "level": level.clamp(0.0, 1.0),
            }),
        ),
        system_controls::SystemControlEvent::FlashlightState {
            available,
            on,
            level,
        } => (
            SystemControlWaitKind::Flashlight,
            json!({
                "available": available,
                "on": on,
                "level": level.clamp(0.0, 1.0),
            }),
        ),
    };
    let pending = pending_waits.len();
    for _ in 0..pending {
        let Some(wait) = pending_waits.pop_front() else {
            break;
        };
        if wait.kind == kind {
            let _ = wait.reply.send(Ok(result.clone()));
        } else {
            pending_waits.push_back(wait);
        }
    }
}

pub(super) fn synchronize_notification_events(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    while let Some(event) = events.pending_notification_events.pop_front() {
        runtime.send_notification_event(&event)?;
    }

    let commands = runtime.drain_notification_commands().collect::<Vec<_>>();
    if events.secure_session_locked() {
        return Ok(());
    }
    let Some(server) = events.notification_server.as_ref() else {
        return Ok(());
    };
    for command in commands {
        let (notification_id, queued) = match command {
            wire::NotificationCommand::Dismiss { notification_id } => {
                (notification_id, server.dismiss(notification_id))
            }
            wire::NotificationCommand::InvokeAction {
                notification_id,
                action_key,
            } => {
                let activation_token = events
                    .wayland
                    .as_mut()
                    .map(wayland_frontend::WaylandFrontend::create_launch_activation_token);
                (
                    notification_id,
                    server.invoke_action(notification_id, action_key, activation_token),
                )
            }
            wire::NotificationCommand::InvokeDefault { notification_id } => {
                let activation_token = events
                    .wayland
                    .as_mut()
                    .map(wayland_frontend::WaylandFrontend::create_launch_activation_token);
                (
                    notification_id,
                    server.invoke_default(notification_id, activation_token),
                )
            }
        };
        if !queued {
            warn!(
                notification_id,
                "could not queue Flutter notification command"
            );
        }
    }
    Ok(())
}

pub(super) fn synchronize_xembed_tray(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    if let Some(xwayland) = events.wayland.as_ref().map(|frontend| &frontend.xwayland)
        && xwayland.take_xembed_event_signal()
    {
        while let Some(event) = xwayland.try_xembed_event() {
            if let Err(error) = runtime.send_xembed_tray_event(&event) {
                warn!(
                    %error,
                    window = event.window_id,
                    kind = ?event.kind,
                    "dropping XEmbed tray event that Flutter could not accept"
                );
            }
        }
    }

    if events.secure_session_locked() {
        runtime.drain_xembed_tray_commands().for_each(drop);
        return Ok(());
    }
    let Some(xwayland) = events.wayland.as_ref().map(|frontend| &frontend.xwayland) else {
        return Ok(());
    };
    for command in runtime.drain_xembed_tray_commands() {
        if !xwayland.invoke_xembed(command) {
            warn!(
                window = command.window_id,
                "could not queue Flutter XEmbed tray command"
            );
        }
    }
    Ok(())
}

/// Mints the XDG activation tokens the shell asked for, so an app it asks to
/// show itself (a tray click) may take the focus.
pub(super) fn synchronize_activation_tokens(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let requests = runtime.drain_activation_token_requests().collect::<Vec<_>>();
    if requests.is_empty() || events.secure_session_locked() {
        return Ok(());
    }
    let Some(frontend) = events.wayland.as_mut() else {
        return Ok(());
    };
    for id in requests {
        let token = frontend.create_launch_activation_token();
        runtime.send_activation_token(id, &token)?;
    }
    Ok(())
}

pub(super) fn synchronize_shell_keyboard(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    if let Some((generation, snapshot)) = runtime.take_text_input_state()
        && events
            .wayland
            .as_mut()
            .is_some_and(|frontend| frontend.observe_flutter_text_editor(generation, snapshot))
    {
        events.scene_sync.mark_dirty();
    }

    deliver_flutter_input_method_transactions(runtime, events)?;
    if let Some((generation, snapshot)) = runtime.take_text_input_state()
        && events
            .wayland
            .as_mut()
            .is_some_and(|frontend| frontend.observe_flutter_text_editor(generation, snapshot))
    {
        events.scene_sync.mark_dirty();
    }
    wayland_frontend::synchronize_input_deck(runtime, events)?;
    publish_software_keyboard_state(runtime, events)?;
    if let Some(request) = runtime.take_text_prediction_request()
        && !events.secure_session_locked()
        && let Some(service) = events.text_prediction.as_ref()
    {
        let (xkb_layout, xkb_variant, languages) = events
            .wayland
            .as_ref()
            .map(|frontend| {
                let keyboard = frontend.settings.keyboard();
                let (layout, variant) = keyboard
                    .layouts
                    .get(frontend.active_keyboard_layout)
                    .map(|l| (l.layout.clone(), l.variant.clone()))
                    .unwrap_or_else(|| ("us".to_owned(), String::new()));
                (
                    layout,
                    variant,
                    frontend.settings.active_prediction_languages(),
                )
            })
            .unwrap_or_else(|| ("us".to_owned(), String::new(), vec!["en".to_owned()]));
        service.ask(request, xkb_layout, xkb_variant, languages);
    }
    if let Some(prediction) = events.pending_text_prediction.take() {
        runtime.send_text_prediction(&prediction)?;
    }
    let commands = runtime.drain_keyboard_commands().collect::<Vec<_>>();
    // The OSK is a virtual keyboard source. Rust converts each intent into
    // complete key transitions and feeds the same focus/XKB/seat-or-Flutter
    // router used by libinput; there is no separate text-delivery path.
    let mut flush_wayland_clients = false;
    for command in commands {
        let flutter_target = events
            .wayland
            .as_ref()
            .is_some_and(wayland_frontend::WaylandFrontend::text_input_targets_flutter);
        let delivered = match (&command, flutter_target) {
            (wire::KeyboardCommand::Copy, true) => {
                if !events.secure_session_locked()
                    && let Some(selected) = runtime.flutter_copy_selection()
                {
                    let _ = events.clipboard.set_text(&selected);
                    true
                } else {
                    false
                }
            }
            (wire::KeyboardCommand::Cut, true) => {
                if !events.secure_session_locked()
                    && let Some(selected) = runtime.flutter_cut_selection()?
                {
                    let _ = events.clipboard.set_text(&selected);
                    true
                } else {
                    false
                }
            }
            (wire::KeyboardCommand::Paste, true) => {
                if !events.secure_session_locked()
                    && let Some(text) = events.clipboard.current_text()
                {
                    runtime.flutter_paste_text(&text)?
                } else {
                    false
                }
            }
            (wire::KeyboardCommand::SelectAll, true) => {
                !events.secure_session_locked() && runtime.flutter_select_all()?
            }
            _ => wayland_frontend::dispatch_shell_keyboard(events, &command),
        };
        flush_wayland_clients |= delivered;
        if !delivered {
            warn!(
                ?command,
                "virtual keyboard could not produce this key transition"
            );
        }
    }
    // Shell-keyboard text committed to a Flutter editor, or a Copy/Cut that
    // updated clipboard state.
    if let Some((generation, snapshot)) = runtime.take_text_input_state() {
        if events
            .wayland
            .as_mut()
            .is_some_and(|frontend| frontend.observe_flutter_text_editor(generation, snapshot))
        {
            events.scene_sync.mark_dirty();
        }
        publish_software_keyboard_state(runtime, events)?;
    }
    synchronize_clipboard(runtime, events)?;
    deliver_flutter_input_method_transactions(runtime, events)?;
    if flush_wayland_clients && let Some(frontend) = events.wayland.as_mut() {
        frontend.display_handle.flush_clients()?;
    }
    Ok(())
}

fn deliver_flutter_input_method_transactions(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let input_method_transactions = events
        .wayland
        .as_mut()
        .map(|frontend| {
            frontend
                .drain_flutter_input_method_transactions()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !events.secure_session_locked() {
        for (generation, client_id, transaction) in input_method_transactions {
            if !runtime.dispatch_input_method_to_flutter(generation, client_id, &transaction)? {
                debug!(
                    generation,
                    client_id, "input-method transaction lost its Flutter editor"
                );
            }
        }
    }
    Ok(())
}

pub(super) fn publish_software_keyboard_state(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &RuntimeState,
) -> Result<(), Box<dyn Error>> {
    runtime.publish_text_input_state(events.frontend().software_keyboard_state())
}
