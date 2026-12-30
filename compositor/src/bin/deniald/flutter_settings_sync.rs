//! Shell window state, persistent settings, shortcuts, bars, and output geometry.

use super::*;
use serde_json::json;

pub(super) fn synchronize_flutter_window_commands(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let commands = runtime.drain_window_commands().collect::<Vec<_>>();
    let widget_commands = runtime.drain_widget_commands().collect::<Vec<_>>();
    let secure_locked = events.secure_session_locked();
    if secure_locked {
        wayland_frontend::refuse_window_commands(events, commands);
    } else {
        wayland_frontend::apply_window_commands(events, commands)?;
    }
    if !widget_commands.is_empty() {
        wayland_frontend::apply_widget_commands(events, widget_commands, secure_locked);
    }
    while let Some(result) = events.window_events.place_results.pop_front() {
        runtime.send_window_place_result(result)?;
    }
    let widget_events = events
        .wayland
        .as_mut()
        .map(wayland_frontend::WaylandFrontend::drain_widget_events)
        .unwrap_or_default();
    for event in widget_events {
        runtime.send_widget_event(&event)?;
    }
    Ok(())
}

pub(super) fn synchronize_flutter_window_management(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    if let Some(catalog) = runtime.take_plugin_actions() {
        events.native_escape_shortcut.set_plugin_actions(&catalog);
        events.plugin_actions = catalog;
        if std::mem::take(&mut events.reopen_color_tuning) {
            let id = crate::plugin_actions::COLOR_TUNING_ACTION.to_owned();
            events.plugin_actions.queue(id, None);
        }
    }
    if let Some(pages) = runtime.take_settings_pages() {
        events.plugin_settings_pages = pages;
    }
    if let Some(rules) = runtime.take_window_rules() {
        events.frontend_mut().set_window_rules(rules);
    }
    wayland_frontend::synchronize_shell_drops(runtime, events)?;
    if events.secure_session_locked() {
        events.plugin_actions.pending.clear();
        events.pending_shell_actions.clear();
        events.pending_shortcut_launches.clear();
        while runtime.take_application_launch().is_some() {}
    } else {
        while let Some((generation, id, monitor)) = events.plugin_actions.pending.pop_front() {
            if generation == events.plugin_actions.generation && events.plugin_actions.contains(&id)
            {
                runtime.send_plugin_action(generation, &id, monitor)?;
            }
        }
        while let Some(target) = events.pending_shortcut_launches.pop_front() {
            let activation_token = Some(events.frontend_mut().create_launch_activation_token());
            let result = match target {
                native_shortcut::ShortcutTarget::Spawn {
                    command,
                    desktop_file_id,
                } => runtime.start_shortcut_application(
                    command,
                    false,
                    desktop_file_id.as_deref(),
                    activation_token.as_deref(),
                ),
                native_shortcut::ShortcutTarget::SpawnSh { command } => runtime
                    .start_shortcut_application(
                        vec!["sh".to_owned(), "-c".to_owned(), command],
                        true,
                        None,
                        activation_token.as_deref(),
                    ),
                native_shortcut::ShortcutTarget::DenialAction { .. }
                | native_shortcut::ShortcutTarget::PluginAction { .. } => continue,
            };
            if let Err(error) = result {
                warn!(%error, "could not launch command requested by shortcut");
            }
        }
        while let Some(launch) = runtime.take_application_launch() {
            let activation_token = Some(events.frontend_mut().create_launch_activation_token());
            if let Err(error) = runtime.start_application(launch, activation_token.as_deref()) {
                warn!(%error, "could not launch application requested by Flutter shell");
            }
        }
        while let Some(action) = events.pending_shell_actions.pop_front() {
            runtime.send_shell_action(action.action, action.monitor_id, action.workspace_id)?;
        }
    }
    runtime.send_launch_ends()?;
    // Also drain here when handing off or replacing the Flutter runtime.
    synchronize_flutter_window_commands(runtime, events)?;
    // Flush any floating-drag pointer sample before window placement events so
    // a fast motion-and-release batch updates Dart's snap zone before Move End.
    if let Some((x, y)) = events
        .wayland
        .as_mut()
        .and_then(wayland_frontend::WaylandFrontend::take_drag_position_update)
    {
        runtime.send_cursor_position(x, y)?;
    }
    if events.window_events.pending.is_empty() {
        return Ok(());
    }
    let mut pending = events.window_events.pending.drain_events();
    for event in pending.drain(..) {
        if event.is_activation() {
            // Window focus is last-writer-wins. An activation waiting for an
            // older, bufferless window must not fire after focus moved away.
            events.window_events.unpublished.remove_activations();
        }
        if events
            .window_events
            .published_ids
            .contains(&event.window_id())
        {
            send_flutter_window_event(runtime, event)?;
        } else {
            events.window_events.unpublished.push(event);
        }
    }
    events.window_events.pending.recycle_drained(pending);
    Ok(())
}

pub(super) fn synchronize_settings(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    synchronize_external_settings(runtime, events);
    if let Some(accent) = runtime.take_theme_accent() {
        events.resolved_theme_accent = DesktopAccentColor::from_srgb24(accent);
    }
    synchronize_control_settings(runtime, events)?;
    let commands = runtime.drain_settings_commands().collect::<Vec<_>>();
    for command in commands {
        match command {
            wire::SettingsCommand::ReadDocument { request_id } => {
                let (revision, document) = {
                    let settings = &events.frontend().settings;
                    (settings.revision(), settings.document_json())
                };
                match document {
                    Ok(document) => runtime.send_settings_document_response(
                        request_id,
                        revision,
                        Some(&document),
                        None,
                    )?,
                    Err(error) => runtime.send_settings_document_response(
                        request_id,
                        revision,
                        None,
                        Some(&error.to_string()),
                    )?,
                }
            }
            wire::SettingsCommand::WriteDocument {
                request_id,
                expected_revision,
                document,
            } => {
                let previous_keyboard_resize =
                    events.frontend().settings.resize_apps_above_keyboard();
                let (result, previous_prediction_languages) = {
                    let frontend = events.frontend_mut();
                    let previous_cursor_policy = frontend.settings.allow_client_cursor_surfaces();
                    let previous_cursor_size = frontend.settings.cursor_size();
                    let previous_apps_scale = frontend.settings.apps_scale();
                    let previous_prediction_languages =
                        frontend.settings.active_prediction_languages();
                    let result = frontend
                        .settings
                        .prepare_shell_update(expected_revision, &document)
                        .and_then(|prepared| frontend.settings.commit(prepared));
                    if result.is_ok()
                        && previous_cursor_policy
                            != frontend.settings.allow_client_cursor_surfaces()
                    {
                        frontend.queue_cursor_policy_update();
                    }
                    if result.is_ok()
                        && (previous_cursor_size != frontend.settings.cursor_size()
                            || previous_apps_scale != frontend.settings.apps_scale())
                    {
                        if let Err(error) = frontend.publish_xwayland_settings() {
                            warn!(%error, "could not update Xwayland settings");
                        }
                    }
                    (result, previous_prediction_languages)
                };
                if result.is_ok() {
                    sync_text_prediction_languages(events, &previous_prediction_languages);
                    sync_keyboard_resize(events, previous_keyboard_resize);
                    events.frontend().sync_automation_protocols();
                }
                let (revision, document) = {
                    let frontend = events.frontend_mut();
                    if result.is_ok() {
                        // The native-owned values are unchanged, but their
                        // revision token advanced with the shared document.
                        frontend.keyboard_configuration_changed = true;
                    }
                    (
                        frontend.settings.revision(),
                        result
                            .as_ref()
                            .ok()
                            .and_then(|()| frontend.settings.document_json().ok()),
                    )
                };
                runtime.send_settings_document_response(
                    request_id,
                    revision,
                    document.as_deref(),
                    result
                        .as_ref()
                        .err()
                        .map(|error| error.to_string())
                        .as_deref(),
                )?;
                if result.is_ok() {
                    events.input_device_capabilities_changed = true;
                }
            }
            wire::SettingsCommand::ReadKeyboard { request_id } => {
                send_keyboard_settings(runtime, events, request_id, None)?;
                events.frontend_mut().keyboard_configuration_changed = false;
            }
            wire::SettingsCommand::ReadInputDevices { request_id } => {
                send_input_device_settings(runtime, events, request_id, None)?;
                events.input_device_capabilities_changed = false;
            }
            wire::SettingsCommand::ConfigureKeyboard {
                request_id,
                expected_revision,
                keyboard,
            } => {
                let prepared = events
                    .frontend()
                    .settings
                    .prepare_keyboard_update(expected_revision, keyboard);
                let result = match prepared {
                    Ok(prepared) => {
                        let previous = events.frontend().settings.keyboard().clone();
                        let next = prepared.keyboard().clone();
                        match wayland_frontend::install_keyboard_settings(events, &next) {
                            Ok(_) => {
                                let commit = events.frontend_mut().settings.commit(prepared);
                                if let Err(error) = commit {
                                    if let Err(rollback_error) =
                                        wayland_frontend::install_keyboard_settings(
                                            events, &previous,
                                        )
                                    {
                                        return Err(format!(
                                            "keyboard settings commit failed ({error}) and the live keymap rollback failed ({rollback_error})"
                                        )
                                        .into());
                                    }
                                    Err(error)
                                } else {
                                    info!(
                                        revision = events.frontend().settings.revision(),
                                        layouts = next.layouts.len(),
                                        repeat_rate_hz = next.repeat_rate_hz,
                                        repeat_delay_ms = next.repeat_delay_ms,
                                        "applied persistent keyboard settings"
                                    );
                                    Ok(())
                                }
                            }
                            Err(error) => {
                                warn!(%error, "rejected keyboard configuration after XKB preflight");
                                // Convert the late Smithay error into the same
                                // bounded user-facing response as persistence
                                // failures.
                                send_keyboard_settings(
                                    runtime,
                                    events,
                                    request_id,
                                    Some(&error.to_string()),
                                )?;
                                continue;
                            }
                        }
                    }
                    Err(error) => Err(error),
                };
                send_keyboard_settings(
                    runtime,
                    events,
                    request_id,
                    result
                        .as_ref()
                        .err()
                        .map(|error| error.to_string())
                        .as_deref(),
                )?;
                if result.is_ok() {
                    events.input_device_capabilities_changed = true;
                }
            }
            wire::SettingsCommand::ConfigureTouchpad {
                request_id,
                expected_revision,
                touchpad,
            } => {
                let prepared = events
                    .frontend()
                    .settings
                    .prepare_touchpad_update(expected_revision, touchpad);
                let result = match prepared {
                    Ok(prepared) => {
                        let previous = events.frontend().settings.touchpad().clone();
                        let next = prepared.touchpad().clone();
                        match wayland_frontend::install_touchpad_settings(events, &next) {
                            Ok(()) => {
                                let commit = events.frontend_mut().settings.commit(prepared);
                                if let Err(error) = commit {
                                    if let Err(rollback_error) =
                                        wayland_frontend::install_touchpad_settings(
                                            events, &previous,
                                        )
                                    {
                                        return Err(format!(
                                            "touchpad settings commit failed ({error}) and the live configuration rollback failed ({rollback_error})"
                                        )
                                        .into());
                                    }
                                    Err(error)
                                } else {
                                    info!(
                                        revision = events.frontend().settings.revision(),
                                        tap_to_click = next.tap_to_click_enabled,
                                        natural_scroll = next.natural_scroll_enabled,
                                        scroll_speed_factor = next.scroll_speed_factor,
                                        scrolling_layout_swipe_speed_factor =
                                            next.scrolling_layout_swipe_speed_factor,
                                        "applied persistent touchpad settings"
                                    );
                                    Ok(())
                                }
                            }
                            Err(error) => {
                                if let Err(rollback_error) =
                                    wayland_frontend::install_touchpad_settings(events, &previous)
                                {
                                    return Err(format!(
                                        "touchpad configuration failed ({error}) and the live configuration rollback failed ({rollback_error})"
                                    )
                                    .into());
                                }
                                send_input_device_settings(
                                    runtime,
                                    events,
                                    request_id,
                                    Some(&error),
                                )?;
                                continue;
                            }
                        }
                    }
                    Err(error) => Err(error),
                };
                send_input_device_settings(
                    runtime,
                    events,
                    request_id,
                    result
                        .as_ref()
                        .err()
                        .map(|error| error.to_string())
                        .as_deref(),
                )?;
                if result.is_ok() {
                    events.frontend_mut().keyboard_configuration_changed = true;
                }
            }
            wire::SettingsCommand::ConfigureMouse {
                request_id,
                expected_revision,
                mouse,
            } => {
                let prepared = events
                    .frontend()
                    .settings
                    .prepare_mouse_update(expected_revision, mouse);
                let result = match prepared {
                    Ok(prepared) => {
                        let previous = events.frontend().settings.mouse().clone();
                        let next = prepared.mouse().clone();
                        match wayland_frontend::install_mouse_settings(events, &next) {
                            Ok(()) => {
                                let commit = events.frontend_mut().settings.commit(prepared);
                                if let Err(error) = commit {
                                    if let Err(rollback_error) =
                                        wayland_frontend::install_mouse_settings(events, &previous)
                                    {
                                        return Err(format!(
                                            "mouse settings commit failed ({error}) and the live configuration rollback failed ({rollback_error})"
                                        )
                                        .into());
                                    }
                                    Err(error)
                                } else {
                                    info!(
                                        revision = events.frontend().settings.revision(),
                                        speed = next.speed,
                                        "applied persistent mouse settings"
                                    );
                                    Ok(())
                                }
                            }
                            Err(error) => {
                                if let Err(rollback_error) =
                                    wayland_frontend::install_mouse_settings(events, &previous)
                                {
                                    return Err(format!(
                                        "mouse configuration failed ({error}) and the live configuration rollback failed ({rollback_error})"
                                    )
                                    .into());
                                }
                                send_input_device_settings(
                                    runtime,
                                    events,
                                    request_id,
                                    Some(&error),
                                )?;
                                continue;
                            }
                        }
                    }
                    Err(error) => Err(error),
                };
                send_input_device_settings(
                    runtime,
                    events,
                    request_id,
                    result
                        .as_ref()
                        .err()
                        .map(|error| error.to_string())
                        .as_deref(),
                )?;
                if result.is_ok() {
                    events.frontend_mut().keyboard_configuration_changed = true;
                }
            }
            wire::SettingsCommand::ReadShortcuts { request_id } => {
                send_shortcut_settings(runtime, events, request_id, None)?;
            }
            wire::SettingsCommand::ValidateShortcut {
                request_id,
                shortcut,
                existing_shortcut,
            } => {
                let (revision, validation) = {
                    let manager = &events.frontend().shortcuts;
                    (
                        manager.revision(),
                        manager.validate_shortcut(&shortcut, existing_shortcut.as_deref()),
                    )
                };
                runtime.send_shortcut_validation_response(request_id, revision, &validation)?;
            }
            wire::SettingsCommand::AddShortcut {
                request_id,
                expected_revision,
                shortcut,
            } => {
                let prepared = events
                    .frontend()
                    .shortcuts
                    .prepare_add(expected_revision, shortcut);
                apply_shortcut_update(runtime, events, request_id, prepared)?;
            }
            wire::SettingsCommand::UpdateShortcut {
                request_id,
                expected_revision,
                existing_shortcut,
                shortcut,
            } => {
                let prepared = events.frontend().shortcuts.prepare_update(
                    expected_revision,
                    &existing_shortcut,
                    shortcut,
                );
                apply_shortcut_update(runtime, events, request_id, prepared)?;
            }
            wire::SettingsCommand::RemoveShortcut {
                request_id,
                expected_revision,
                shortcut,
            } => {
                let prepared = events
                    .frontend()
                    .shortcuts
                    .prepare_remove(expected_revision, &shortcut);
                apply_shortcut_update(runtime, events, request_id, prepared)?;
            }
            wire::SettingsCommand::RestoreShortcuts {
                request_id,
                expected_revision,
            } => {
                let prepared = events
                    .frontend()
                    .shortcuts
                    .prepare_restore(expected_revision);
                apply_shortcut_update(runtime, events, request_id, prepared)?;
            }
        }
    }

    if std::mem::take(&mut events.frontend_mut().keyboard_configuration_changed) {
        send_keyboard_settings(runtime, events, 0, None)?;
    }
    if std::mem::take(&mut events.input_device_capabilities_changed) {
        send_input_device_settings(runtime, events, 0, None)?;
    }
    let frontend = events.frontend_mut();
    let kind = frontend.settings.window_layout_kind();
    if frontend.set_window_layout_kind(kind) {
        events.scene_sync.mark_dirty();
    }
    events.frontend_mut().apply_default_column_width();
    let frontend = events.frontend_mut();
    let settings = frontend.settings.workspace_settings();
    if frontend.set_workspace_settings(settings) {
        frontend.rebuild_window_layout();
        let workspace_states = frontend.workspace_state_snapshot();
        for (monitor_id, workspace_id) in workspace_states {
            events.queue_workspace_action(monitor_id, workspace_id);
        }
        events.scene_sync.mark_dirty();
    }
    if std::mem::take(&mut events.ring_settings_sync_pending) {
        let (revision, document) = {
            let settings = &events.frontend().settings;
            (settings.revision(), settings.document_json())
        };
        match document {
            Ok(document) => {
                runtime.send_settings_document_response(0, revision, Some(&document), None)?;
            }
            Err(error) => {
                warn!(%error, "could not serialize Denial settings after ring volume update");
            }
        }
    }
    publish_settings_document(events)?;
    synchronize_committed_theme(runtime, events)?;
    Ok(())
}

fn synchronize_external_settings(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) {
    if !std::mem::take(&mut events.settings_external_change_pending) {
        return;
    }
    crate::ambient_display::sync_capability(events);
    let prepared = match events.frontend().settings.prepare_external_reload() {
        Ok(None) => return,
        Err(error) => {
            warn!(%error, "rejected externally edited Denial settings");
            return;
        }
        Ok(Some(prepared)) => prepared,
    };

    let (
        previous_keyboard,
        previous_mouse,
        previous_touchpad,
        previous_cursor_policy,
        previous_cursor_size,
        previous_apps_scale,
        previous_prediction_languages,
        previous_keyboard_resize,
    ) = {
        let frontend = events.frontend();
        (
            frontend.settings.keyboard().clone(),
            frontend.settings.mouse().clone(),
            frontend.settings.touchpad().clone(),
            frontend.settings.allow_client_cursor_surfaces(),
            frontend.settings.cursor_size(),
            frontend.settings.apps_scale(),
            frontend.settings.active_prediction_languages(),
            frontend.settings.resize_apps_above_keyboard(),
        )
    };
    let next_keyboard = prepared.keyboard().clone();
    let next_mouse = prepared.mouse().clone();
    let next_touchpad = prepared.touchpad().clone();
    let keyboard_changed = next_keyboard != previous_keyboard;
    let mouse_changed = next_mouse != previous_mouse;
    let touchpad_changed = next_touchpad != previous_touchpad;
    let mut keyboard_attempted = false;
    let mut touchpad_attempted = false;
    let mut mouse_attempted = false;

    let apply = (|| -> Result<(), String> {
        if keyboard_changed {
            keyboard_attempted = true;
            wayland_frontend::install_keyboard_settings(events, &next_keyboard)
                .map_err(|error| error.to_string())?;
        }
        if touchpad_changed {
            touchpad_attempted = true;
            wayland_frontend::install_touchpad_settings(events, &next_touchpad)?;
        }
        if mouse_changed {
            mouse_attempted = true;
            wayland_frontend::install_mouse_settings(events, &next_mouse)?;
        }
        Ok(())
    })();
    if let Err(error) = apply {
        rollback_external_native_settings(
            events,
            &previous_keyboard,
            &previous_touchpad,
            &previous_mouse,
            keyboard_attempted,
            touchpad_attempted,
            mouse_attempted,
        );
        warn!(%error, "could not apply externally edited Denial settings");
        return;
    }

    let commit = events.frontend_mut().settings.commit(prepared);
    if let Err(error) = commit {
        rollback_external_native_settings(
            events,
            &previous_keyboard,
            &previous_touchpad,
            &previous_mouse,
            keyboard_attempted,
            touchpad_attempted,
            mouse_attempted,
        );
        warn!(%error, "externally edited Denial settings changed again before commit");
        // The racing edit has its own inotify event, but explicitly retain a
        // retry in case the events were coalesced into the dispatch we drained.
        events.settings_external_change_pending = true;
        return;
    }

    events.input_device_capabilities_changed = true;
    let frontend = events.frontend_mut();
    if previous_cursor_policy != frontend.settings.allow_client_cursor_surfaces() {
        frontend.queue_cursor_policy_update();
    }
    if (previous_cursor_size != frontend.settings.cursor_size()
        || previous_apps_scale != frontend.settings.apps_scale())
        && let Err(error) = frontend.publish_xwayland_settings()
    {
        warn!(%error, "could not update Xwayland settings");
    }
    // Even unchanged native sections carry the shared document revision.
    frontend.keyboard_configuration_changed = true;
    info!(
        revision = frontend.settings.revision(),
        path = %frontend.settings.path().display(),
        "applied externally edited Denial settings"
    );
    // The embedded shell owns the shell sections. Push the committed document
    // as the control-socket write path does; otherwise the shell keeps its
    // stale projection and replays it over the edit on its next write.
    let revision = frontend.settings.revision();
    let notified = frontend
        .settings
        .document_json()
        .map_err(|error| error.to_string())
        .and_then(|document| {
            runtime
                .send_settings_document_response(0, revision, Some(&document), None)
                .map_err(|error| error.to_string())
        });
    if let Err(error) = notified {
        warn!(%error, "could not notify the embedded shell of externally edited settings");
    }
    sync_text_prediction_languages(events, &previous_prediction_languages);
    sync_keyboard_resize(events, previous_keyboard_resize);
    events.frontend().sync_automation_protocols();
}

/// `osk.resizeApps` changed: resize or restore the window the keyboard
/// covers now, and republish the windows so the shell stops or starts
/// lifting them.
fn sync_keyboard_resize(events: &mut RuntimeState, previous: bool) {
    if events.frontend().settings.resize_apps_above_keyboard() == previous {
        return;
    }
    events.frontend_mut().refresh_keyboard_resize();
    events.scene_sync.mark_dirty();
}

fn sync_text_prediction_languages(events: &RuntimeState, previous: &[String]) {
    let Some(service) = events.text_prediction.as_ref() else {
        return;
    };
    let frontend = events.frontend();
    let next = frontend.settings.active_prediction_languages();
    if next == previous {
        return;
    }
    let (xkb_layout, xkb_variant) = frontend
        .settings
        .keyboard()
        .layouts
        .get(frontend.active_keyboard_layout)
        .map(|l| (l.layout.clone(), l.variant.clone()))
        .unwrap_or_else(|| ("us".to_owned(), String::new()));
    service.sync_languages(next, xkb_layout, xkb_variant);
}

fn rollback_external_native_settings(
    events: &mut RuntimeState,
    keyboard: &settings::KeyboardSettings,
    touchpad: &settings::TouchpadSettings,
    mouse: &settings::MouseSettings,
    keyboard_attempted: bool,
    touchpad_attempted: bool,
    mouse_attempted: bool,
) {
    if mouse_attempted && let Err(error) = wayland_frontend::install_mouse_settings(events, mouse) {
        warn!(%error, "could not roll back mouse settings after external edit failure");
    }
    if touchpad_attempted
        && let Err(error) = wayland_frontend::install_touchpad_settings(events, touchpad)
    {
        warn!(%error, "could not roll back touchpad settings after external edit failure");
    }
    if keyboard_attempted
        && let Err(error) = wayland_frontend::install_keyboard_settings(events, keyboard)
    {
        warn!(%error, "could not roll back keyboard settings after external edit failure");
    }
}

fn publish_settings_document(events: &mut RuntimeState) -> Result<(), Box<dyn Error>> {
    let Some(publisher) = events.output_control.as_ref() else {
        return Ok(());
    };
    let frontend = events.frontend();
    let revision = frontend.settings.revision();
    if events.published_settings_document_revision == Some(revision) {
        return Ok(());
    }
    synchronize_fingerprint_unlock(events);
    if publisher.publish_settings_document(revision, frontend.settings.document_json()?)
        || revision <= publisher.settings_document_revision()
    {
        events.published_settings_document_revision = Some(revision);
    }
    Ok(())
}

/// Hands the lock screen's fingerprint switch to authentication: at start
/// and after every settings revision.
pub(super) fn synchronize_fingerprint_unlock(events: &RuntimeState) {
    if let Some(authentication) = events.authentication.as_ref() {
        authentication.enable_fingerprint(events.frontend().settings.fingerprint_unlock());
    }
}

fn synchronize_committed_theme(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let snapshot = events
        .frontend()
        .settings
        .theme_snapshot()
        .with_accent(events.resolved_theme_accent);
    if events.published_theme_snapshot == Some(snapshot) {
        return Ok(());
    }
    if let Some(publisher) = events.portal_ipc.as_ref() {
        publisher.publish(snapshot);
    }
    if events
        .published_theme_snapshot
        .is_none_or(|previous| previous.effective_brightness != snapshot.effective_brightness)
    {
        runtime.send_platform_brightness(snapshot.effective_brightness)?;
    }
    events.published_theme_snapshot = Some(snapshot);
    Ok(())
}

fn write_settings_document(
    frontend: &mut wayland_frontend::WaylandFrontend,
    expected_revision: u64,
    document: &str,
) -> Result<(u64, String), OutputControlFailure> {
    let previous_cursor_policy = frontend.settings.allow_client_cursor_surfaces();
    let previous_cursor_size = frontend.settings.cursor_size();
    let previous_apps_scale = frontend.settings.apps_scale();
    frontend
        .settings
        .prepare_shell_update(expected_revision, document)
        .and_then(|prepared| frontend.settings.commit(prepared))
        .map_err(|error| OutputControlFailure::new("conflict", error.to_string()))?;
    if previous_cursor_policy != frontend.settings.allow_client_cursor_surfaces() {
        frontend.queue_cursor_policy_update();
    }
    if previous_cursor_size != frontend.settings.cursor_size()
        || previous_apps_scale != frontend.settings.apps_scale()
    {
        if let Err(error) = frontend.publish_xwayland_settings() {
            warn!(%error, "could not update Xwayland settings");
        }
    }
    frontend.keyboard_configuration_changed = true;
    frontend
        .settings
        .document_json()
        .map(|document| (frontend.settings.revision(), document))
        .map_err(|error| OutputControlFailure::new("failed", error.to_string()))
}

fn synchronize_control_settings(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    while let Some(request) = events.control.settings.pop_front() {
        let (command, reply) = request.into_parts();
        let result = match command {
            SettingsControlCommand::ReadDocument => {
                crate::ambient_display::sync_capability(events);
                let settings = &events.frontend().settings;
                settings
                    .document_json()
                    .map(|document| {
                        json!({
                            "revision": settings.revision(),
                            "document": document,
                        })
                    })
                    .map_err(|error| OutputControlFailure::new("failed", error.to_string()))
            }
            SettingsControlCommand::WriteDocument {
                expected_revision,
                document,
            } => {
                let previous_prediction_languages = events
                    .frontend()
                    .settings
                    .active_prediction_languages();
                let previous_keyboard_resize =
                    events.frontend().settings.resize_apps_above_keyboard();
                let result =
                    write_settings_document(events.frontend_mut(), expected_revision, &document);
                match result {
                    Ok((revision, document)) => {
                        events.input_device_capabilities_changed = true;
                        sync_text_prediction_languages(events, &previous_prediction_languages);
                        sync_keyboard_resize(events, previous_keyboard_resize);
                        events.frontend().sync_automation_protocols();
                        if let Err(error) = runtime.send_settings_document_response(
                            0,
                            revision,
                            Some(&document),
                            None,
                        ) {
                            warn!(%error, "could not notify the embedded shell of a settings update");
                        }
                        Ok(json!({
                            "revision": revision,
                            "document": document,
                        }))
                    }
                    Err(error) => Err(error),
                }
            }
            SettingsControlCommand::ReadKeyboard => control_keyboard_snapshot(events),
            SettingsControlCommand::WriteKeyboard {
                expected_revision,
                keyboard,
            } => apply_control_keyboard(events, expected_revision, keyboard),
            SettingsControlCommand::ReadInputDevices => control_input_snapshot(events),
            SettingsControlCommand::WriteTouchpad {
                expected_revision,
                touchpad,
            } => apply_control_touchpad(events, expected_revision, touchpad),
            SettingsControlCommand::WriteMouse {
                expected_revision,
                mouse,
            } => apply_control_mouse(events, expected_revision, mouse),
            SettingsControlCommand::ReadPluginPages => {
                Ok(json!({ "pages": events.plugin_settings_pages }))
            }
            SettingsControlCommand::ReadShortcuts => control_shortcut_snapshot(events),
            SettingsControlCommand::ValidateShortcut {
                shortcut,
                existing_shortcut,
            } => control_shortcut_validation(events, &shortcut, existing_shortcut.as_deref()),
            SettingsControlCommand::AddShortcut {
                expected_revision,
                shortcut,
            } => {
                let prepared = events
                    .frontend()
                    .shortcuts
                    .prepare_add(expected_revision, shortcut);
                apply_control_shortcut_update(events, prepared)
            }
            SettingsControlCommand::UpdateShortcut {
                expected_revision,
                existing_shortcut,
                shortcut,
            } => {
                let prepared = events.frontend().shortcuts.prepare_update(
                    expected_revision,
                    &existing_shortcut,
                    shortcut,
                );
                apply_control_shortcut_update(events, prepared)
            }
            SettingsControlCommand::RemoveShortcut {
                expected_revision,
                shortcut,
            } => {
                let prepared = events
                    .frontend()
                    .shortcuts
                    .prepare_remove(expected_revision, &shortcut);
                apply_control_shortcut_update(events, prepared)
            }
            SettingsControlCommand::RestoreShortcuts { expected_revision } => {
                let prepared = events
                    .frontend()
                    .shortcuts
                    .prepare_restore(expected_revision);
                apply_control_shortcut_update(events, prepared)
            }
        };
        let _ = reply.send(result);
    }
    Ok(())
}

fn control_failed(error: impl std::fmt::Display) -> OutputControlFailure {
    OutputControlFailure::new("failed", error.to_string())
}

fn control_conflict(error: impl std::fmt::Display) -> OutputControlFailure {
    OutputControlFailure::new("conflict", error.to_string())
}

fn control_keyboard_snapshot(
    events: &RuntimeState,
) -> Result<serde_json::Value, OutputControlFailure> {
    let frontend = events.frontend();
    let keyboard = frontend.settings.keyboard();
    Ok(json!({
        "revision": frontend.settings.revision(),
        "layouts": keyboard.layouts.iter().enumerate().map(|(index, layout)| json!({
            "layout": layout.layout,
            "variant": layout.variant,
            "display_name": frontend.keyboard_layout_names.get(index).cloned().unwrap_or_default(),
        })).collect::<Vec<_>>(),
        "options": keyboard.options,
        "repeat_delay_ms": keyboard.repeat_delay_ms,
        "repeat_rate_hz": keyboard.repeat_rate_hz,
        "active_layout": frontend.active_keyboard_layout,
    }))
}

fn control_input_snapshot(
    events: &RuntimeState,
) -> Result<serde_json::Value, OutputControlFailure> {
    let frontend = events.frontend();
    let touchpad = frontend.settings.touchpad();
    let mouse = frontend.settings.mouse();
    Ok(json!({
        "revision": frontend.settings.revision(),
        "input_deck": wayland_frontend::input_deck_snapshot(events),
        "has_touchpad": !events.input_devices.touchpads.is_empty(),
        "has_mouse": !events.input_devices.mice.is_empty(),
        "mouse_speed": mouse.speed,
        "mouse_acceleration_enabled": mouse.acceleration_enabled,
        "mouse_natural_scroll_enabled": mouse.natural_scroll_enabled,
        "tap_to_click_enabled": touchpad.tap_to_click_enabled,
        "natural_scroll_enabled": touchpad.natural_scroll_enabled,
        "scroll_speed_factor": touchpad.scroll_speed_factor,
        "scrolling_layout_swipe_speed_factor": touchpad.scrolling_layout_swipe_speed_factor,
    }))
}

fn apply_control_keyboard(
    events: &mut RuntimeState,
    expected_revision: u64,
    keyboard: settings::KeyboardSettings,
) -> Result<serde_json::Value, OutputControlFailure> {
    let prepared = events
        .frontend()
        .settings
        .prepare_keyboard_update(expected_revision, keyboard)
        .map_err(control_conflict)?;
    let previous = events.frontend().settings.keyboard().clone();
    let next = prepared.keyboard().clone();
    wayland_frontend::install_keyboard_settings(events, &next).map_err(control_failed)?;
    if let Err(error) = events.frontend_mut().settings.commit(prepared) {
        wayland_frontend::install_keyboard_settings(events, &previous).map_err(control_failed)?;
        return Err(control_failed(error));
    }
    events.input_device_capabilities_changed = true;
    control_keyboard_snapshot(events)
}

fn apply_control_touchpad(
    events: &mut RuntimeState,
    expected_revision: u64,
    touchpad: settings::TouchpadSettings,
) -> Result<serde_json::Value, OutputControlFailure> {
    let prepared = events
        .frontend()
        .settings
        .prepare_touchpad_update(expected_revision, touchpad)
        .map_err(control_conflict)?;
    let previous = events.frontend().settings.touchpad().clone();
    let next = prepared.touchpad().clone();
    wayland_frontend::install_touchpad_settings(events, &next).map_err(control_failed)?;
    if let Err(error) = events.frontend_mut().settings.commit(prepared) {
        wayland_frontend::install_touchpad_settings(events, &previous).map_err(control_failed)?;
        return Err(control_failed(error));
    }
    events.frontend_mut().keyboard_configuration_changed = true;
    control_input_snapshot(events)
}

fn apply_control_mouse(
    events: &mut RuntimeState,
    expected_revision: u64,
    mouse: settings::MouseSettings,
) -> Result<serde_json::Value, OutputControlFailure> {
    let prepared = events
        .frontend()
        .settings
        .prepare_mouse_update(expected_revision, mouse)
        .map_err(control_conflict)?;
    let previous = events.frontend().settings.mouse().clone();
    let next = prepared.mouse().clone();
    wayland_frontend::install_mouse_settings(events, &next).map_err(control_failed)?;
    if let Err(error) = events.frontend_mut().settings.commit(prepared) {
        wayland_frontend::install_mouse_settings(events, &previous).map_err(control_failed)?;
        return Err(control_failed(error));
    }
    events.frontend_mut().keyboard_configuration_changed = true;
    control_input_snapshot(events)
}

fn control_shortcut_snapshot(
    events: &RuntimeState,
) -> Result<serde_json::Value, OutputControlFailure> {
    let manager = &events.frontend().shortcuts;
    let inputs = native_shortcut::supported_inputs();
    Ok(json!({
        "revision": manager.revision(),
        "shortcuts": manager.file().shortcuts,
        "supported_actions": native_shortcut::ShortcutAction::ALL.iter().filter(|a| **a != native_shortcut::ShortcutAction::OpenApplications).collect::<Vec<_>>(),
        "plugin_actions": events.plugin_actions.actions,
        "action_generation": events.plugin_actions.generation,
        "supported_inputs": inputs.into_iter().map(|input| json!({
            "canonical": input.canonical,
            "kind": shortcut_input_kind_name(input.kind),
            "category": shortcut_input_category_name(input.category),
            "aliases": input.aliases,
        })).collect::<Vec<_>>(),
    }))
}

fn control_shortcut_validation(
    events: &RuntimeState,
    shortcut: &native_shortcut::ShortcutBinding,
    existing_shortcut: Option<&str>,
) -> Result<serde_json::Value, OutputControlFailure> {
    let manager = &events.frontend().shortcuts;
    let revision = manager.revision();
    Ok(
        match manager.validate_shortcut(shortcut, existing_shortcut) {
            native_shortcut::ShortcutValidation::Valid { canonical } => json!({
                "revision": revision,
                "kind": "valid",
                "canonical": canonical,
            }),
            native_shortcut::ShortcutValidation::Conflict { canonical, binding } => json!({
                "revision": revision,
                "kind": "conflict",
                "canonical": canonical,
                "conflict": binding,
            }),
            native_shortcut::ShortcutValidation::Invalid { error } => json!({
                "revision": revision,
                "kind": "invalid",
                "error": error,
            }),
        },
    )
}

fn apply_control_shortcut_update(
    events: &mut RuntimeState,
    prepared: Result<native_shortcut::PreparedShortcutUpdate, native_shortcut::ShortcutError>,
) -> Result<serde_json::Value, OutputControlFailure> {
    let mut prepared = prepared.map_err(control_conflict)?;
    let mut candidate_engine = prepared.take_engine();
    candidate_engine.set_plugin_actions(&events.plugin_actions);
    let previous_engine = std::mem::replace(&mut events.native_escape_shortcut, candidate_engine);
    if let Err(error) = events.frontend_mut().shortcuts.commit(prepared) {
        events.native_escape_shortcut = previous_engine;
        return Err(control_failed(error));
    }
    control_shortcut_snapshot(events)
}

const fn shortcut_input_kind_name(kind: native_shortcut::ShortcutInputKind) -> &'static str {
    match kind {
        native_shortcut::ShortcutInputKind::Key => "key",
        native_shortcut::ShortcutInputKind::Pointer => "pointer",
        native_shortcut::ShortcutInputKind::Gesture => "gesture",
    }
}

const fn shortcut_input_category_name(
    category: native_shortcut::ShortcutInputCategory,
) -> &'static str {
    match category {
        native_shortcut::ShortcutInputCategory::Modifier => "modifier",
        native_shortcut::ShortcutInputCategory::Navigation => "navigation",
        native_shortcut::ShortcutInputCategory::Editing => "editing",
        native_shortcut::ShortcutInputCategory::Punctuation => "punctuation",
        native_shortcut::ShortcutInputCategory::Function => "function",
        native_shortcut::ShortcutInputCategory::Media => "media",
        native_shortcut::ShortcutInputCategory::Hardware => "hardware",
        native_shortcut::ShortcutInputCategory::Special => "special",
        native_shortcut::ShortcutInputCategory::Gesture => "gesture",
        native_shortcut::ShortcutInputCategory::Pointer => "pointer",
    }
}

pub(super) fn apply_shortcut_update(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
    request_id: u64,
    prepared: Result<native_shortcut::PreparedShortcutUpdate, native_shortcut::ShortcutError>,
) -> Result<(), Box<dyn Error>> {
    let result = match prepared {
        Ok(mut prepared) => {
            let mut candidate_engine = prepared.take_engine();
            candidate_engine.set_plugin_actions(&events.plugin_actions);
            let previous_engine =
                std::mem::replace(&mut events.native_escape_shortcut, candidate_engine);
            let result = events.frontend_mut().shortcuts.commit(prepared);
            if result.is_err() {
                events.native_escape_shortcut = previous_engine;
            } else {
                info!(
                    revision = events.frontend().shortcuts.revision(),
                    "applied persistent shortcut configuration"
                );
            }
            result
        }
        Err(error) => Err(error),
    };
    send_shortcut_settings(
        runtime,
        events,
        request_id,
        result
            .as_ref()
            .err()
            .map(|error| error.to_string())
            .as_deref(),
    )
}

pub(super) fn send_shortcut_settings(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &RuntimeState,
    request_id: u64,
    error: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let manager = &events.frontend().shortcuts;
    let supported_inputs = native_shortcut::supported_inputs();
    runtime.send_shortcut_configuration_response(
        request_id,
        manager.revision(),
        &manager.file().shortcuts,
        &supported_inputs,
        &events.plugin_actions,
        error,
    )
}

pub(super) fn send_keyboard_settings(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &RuntimeState,
    request_id: u64,
    error: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let frontend = events.frontend();
    runtime.send_keyboard_settings_response(
        request_id,
        frontend.settings.revision(),
        frontend.settings.keyboard(),
        &frontend.keyboard_layout_names,
        frontend.active_keyboard_layout,
        error,
    )
}

pub(super) fn send_input_device_settings(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &RuntimeState,
    request_id: u64,
    error: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let frontend = events.frontend();
    runtime.send_input_device_capabilities_response(
        request_id,
        frontend.settings.revision(),
        wire::InputDeviceSettings {
            has_touchpad: !events.input_devices.touchpads.is_empty(),
            touchpad: frontend.settings.touchpad(),
            has_mouse: !events.input_devices.mice.is_empty(),
            mouse: frontend.settings.mouse(),
        },
        error,
    )
}

pub(super) fn synchronize_system_bar_configuration(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
    flutter_launcher: Option<&mut FlutterLauncher>,
) {
    let Some(work_area) = runtime.take_work_area_update() else {
        return;
    };
    events.frontend_mut().set_work_area(work_area.clone());
    if let Some(launcher) = flutter_launcher {
        launcher.set_work_area(work_area);
    }
    events.scene_sync.mark_dirty();
}

pub(super) fn send_flutter_window_event(
    runtime: &mut flutter_runtime::FlutterRuntime,
    event: PendingWindowEvent,
) -> Result<(), Box<dyn Error>> {
    match event {
        PendingWindowEvent::Activated(window_id) => runtime.send_window_activated(window_id),
        PendingWindowEvent::Action(window_id, action) => {
            runtime.send_window_action(window_id, action)
        }
        PendingWindowEvent::Placement(placement) => runtime.send_window_placement(placement),
    }
}

/// How outputs take a new rotation: the animated turn draws on the outputs
/// that turn, so it runs only when one of them is lit. An output that is off,
/// or waking with no frame shown yet, draws nothing, and its turn would wait
/// for ROTATION_LIMIT after the wake.
pub(super) fn rotation_transition<'a>(
    outputs: impl IntoIterator<Item = &'a ConnectedOutput>,
    scanouts: &[Scanout],
    scheduler: &output_scheduler::OutputScheduler,
) -> flutter_runtime::OutputGeometryTransition {
    let lit_turn = outputs.into_iter().any(|output| {
        scanouts.iter().any(|scanout| {
            scanout.output.id == output.id
                && scanout.output.transform != output.transform
                && scanout.powered
                && scheduler.shows_frames(output.id)
        })
    });
    if lit_turn {
        flutter_runtime::OutputGeometryTransition::AnimatedRotation
    } else {
        flutter_runtime::OutputGeometryTransition::Immediate
    }
}

pub(super) fn apply_automatic_orientation(
    scanouts: &mut [Scanout],
    swapchain: &mut RenderSwapchains,
    topology: &mut TopologyManager,
    configuration: &mut RuntimeOutputConfiguration,
    rotation: OutputTransform,
    scheduler: &output_scheduler::OutputScheduler,
    events: &mut RuntimeState,
    flutter: &mut flutter_runtime::FlutterRuntime,
) -> Result<(), Box<dyn Error>> {
    let mut staged_configuration = configuration.clone();
    staged_configuration.sensor_rotation = rotation;
    let outputs = scanouts
        .iter()
        .map(|scanout| {
            let mut output = scanout.output.clone();
            output.transform = staged_configuration.effective_transform(&output.name);
            output
        })
        .collect::<Vec<_>>();
    if outputs
        .iter()
        .zip(scanouts.iter())
        .all(|(output, scanout)| output.transform == scanout.output.transform)
    {
        configuration.sensor_rotation = rotation;
        return Ok(());
    }

    let transition = rotation_transition(&outputs, scanouts, scheduler);
    apply_resident_output_geometry(
        scanouts,
        swapchain,
        topology,
        configuration,
        ResidentGeometry {
            outputs,
            configuration: staged_configuration,
            transition,
        },
        events,
        flutter,
    )?;
    info!(
        ?rotation,
        "applied automatic orientation to resident Flutter output pools"
    );
    Ok(())
}

/// Output geometry for the resident Flutter pools to adopt in place.
pub(super) struct ResidentGeometry {
    pub(super) outputs: Vec<ConnectedOutput>,
    pub(super) configuration: RuntimeOutputConfiguration,
    pub(super) transition: flutter_runtime::OutputGeometryTransition,
}

pub(super) fn apply_resident_output_geometry(
    scanouts: &mut [Scanout],
    swapchain: &mut RenderSwapchains,
    topology: &mut TopologyManager,
    configuration: &mut RuntimeOutputConfiguration,
    geometry: ResidentGeometry,
    events: &mut RuntimeState,
    flutter: &mut flutter_runtime::FlutterRuntime,
) -> Result<(), Box<dyn Error>> {
    let ResidentGeometry {
        outputs,
        configuration: staged_configuration,
        transition,
    } = geometry;
    let previous_snapshot = topology.snapshot();
    let previous_atlas = AtlasPlan::for_snapshot(&previous_snapshot)
        .ok_or("resident output rollback has no previous Flutter desktop geometry")?;
    let mut staged_topology = topology.clone();
    let snapshot =
        update_topology_for_outputs(&mut staged_topology, &outputs, &staged_configuration)?;
    let atlas = AtlasPlan::for_snapshot(&snapshot)
        .ok_or("resident reconfiguration produced no Flutter desktop geometry")?;
    let plans = atlas
        .render_outputs(&snapshot)
        .ok_or("resident reconfiguration produced invalid render projections")?;
    let pools = swapchain.outputs();
    if plans.len() != pools.outputs.len()
        || plans.iter().any(|plan| {
            pools
                .for_output(plan.output_id)
                .is_none_or(|pool| pool.size != plan.target_size)
        })
    {
        return Err("resident reconfiguration changed a native output target".into());
    }
    let staged_scanouts = scanouts
        .iter()
        .map(|scanout| {
            let output = outputs
                .iter()
                .find(|output| output.id == scanout.output.id)
                .cloned()
                .ok_or("resident reconfiguration omitted a scanout")?;
            let source_rect = atlas
                .outputs
                .iter()
                .find(|planned| planned.id == output.id)
                .map(|planned| planned.source_rect)
                .ok_or("resident reconfiguration omitted an atlas output")?;
            Ok((output, source_rect))
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;

    let frontend = events.frontend_mut();
    if let Err(error) = frontend.update_topology(&snapshot) {
        if let Err(rollback_error) = frontend.update_topology(&previous_snapshot) {
            return Err(format!(
                "resident Wayland geometry update failed ({error}); rollback failed: {rollback_error}"
            )
            .into());
        }
        return Err(error);
    }
    if let Err(error) = flutter.reconfigure_output_geometry(&snapshot, &atlas, transition) {
        let flutter_rollback = flutter.reconfigure_output_geometry(
            &previous_snapshot,
            &previous_atlas,
            flutter_runtime::OutputGeometryTransition::Immediate,
        );
        let wayland_rollback = events.frontend_mut().update_topology(&previous_snapshot);
        if let Err(rollback_error) = flutter_rollback {
            return Err(format!(
                "resident Flutter geometry update failed ({error}); Flutter rollback failed: {rollback_error}"
            )
            .into());
        }
        if let Err(rollback_error) = wayland_rollback {
            return Err(format!(
                "resident Flutter geometry update failed ({error}); Wayland rollback failed: {rollback_error}"
            )
            .into());
        }
        return Err(error);
    }

    for (scanout, (output, source_rect)) in scanouts.iter_mut().zip(staged_scanouts) {
        scanout.output = output;
        scanout.source_rect = source_rect;
    }
    swapchain.set_desktop_size(atlas.pixel_size);
    let animation_started = flutter.output_rotation_animation_active();
    synchronize_resident_flutter_geometry_state(events, &atlas);
    events.output_control_dirty = true;
    *topology = staged_topology;
    events
        .frontend_mut()
        .set_scrolling_layout_axes(&staged_configuration.scrolling_layout_axes);
    *configuration = staged_configuration;
    info!(
        outputs = scanouts.len(),
        width = atlas.pixel_size.width,
        height = atlas.pixel_size.height,
        topology_epoch = atlas.topology_epoch,
        animated = animation_started,
        "updated Flutter output geometry without reallocating native buffers"
    );
    Ok(())
}

fn synchronize_resident_flutter_geometry_state(events: &mut RuntimeState, atlas: &AtlasPlan) {
    events
        .flutter_input
        .resize_preserving_state(atlas.pixel_size);
    events.synchronize_flutter_pointer_position();
    events.scene_sync.mark_dirty();
}
