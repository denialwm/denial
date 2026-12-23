//! Wayland scene snapshots, texture damage, input layout, and cursor synchronization.

use super::*;

pub(super) fn collect_flutter_output_damage(
    runtime: &mut flutter_runtime::FlutterRuntime,
    scheduler: &mut frame_scheduler::FrameScheduler,
) {
    if !runtime.has_output_updates() {
        return;
    }
    let updates = runtime.take_output_updates();
    for (output, texture_ids) in &updates {
        scheduler.mark_app_dirty(*output, texture_ids.iter().copied());
    }
    runtime.recycle_output_updates(updates);
}

pub(super) fn try_synchronize_flutter_buffers(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<bool, Box<dyn Error>> {
    if events.scene_sync.pending_metadata_revision().is_some() {
        return Ok(false);
    }

    let Some(buffer_revision) = events.scene_sync.pending_buffer_revision() else {
        return Ok(true);
    };
    let textures = if let Some(frontend) = events.wayland.as_mut() {
        let scene_sync = &events.scene_sync;
        frontend.flutter_dirty_textures(scene_sync.dirty_surface_ids(buffer_revision))
    } else {
        None
    };
    let Some(textures) = textures else {
        return Ok(false);
    };

    let (applied, textures) = runtime.try_sync_wayland_buffers(textures);
    events
        .frontend_mut()
        .recycle_flutter_dirty_textures(textures);
    if !applied {
        return Ok(false);
    }
    events.scene_sync.mark_buffers_synchronized(buffer_revision);
    Ok(true)
}

fn same_wallpaper_candidates(
    previous: &[wire::WindowDescription],
    current: &[wire::WindowDescription],
) -> bool {
    let is_candidate = |window: &&wire::WindowDescription| {
        matches!(
            window.content_kind,
            wire::WindowContentKind::LayerShellBackground
                | wire::WindowContentKind::LayerShellBottom
        )
    };
    let mut prev = previous.iter().filter(is_candidate);
    let mut next = current.iter().filter(is_candidate);
    loop {
        match (prev.next(), next.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) => {
                if a.content_kind != b.content_kind
                    || a.monitor_id != b.monitor_id
                    || a.app_id != b.app_id
                    || a.surface_width != b.surface_width
                    || a.surface_height != b.surface_height
                    || a.minimized != b.minimized
                    || (a.opacity > 0.0) != (b.opacity > 0.0)
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

pub(super) fn synchronize_flutter_scene(
    output_control: &output_control::OutputControlPublisher,
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let mut metadata_revision = events.scene_sync.pending_metadata_revision();
    let pending_buffer_revision = events.scene_sync.pending_buffer_revision();
    if metadata_revision.is_none() && pending_buffer_revision.is_none() {
        if events
            .wayland
            .as_mut()
            .is_some_and(wayland_frontend::WaylandFrontend::take_dmabuf_bindings_dirty)
        {
            runtime.drop_gone_dmabuf_bindings();
        }
        return Ok(());
    }

    if metadata_revision.is_none() && try_synchronize_flutter_buffers(runtime, events)? {
        if events
            .wayland
            .as_mut()
            .is_some_and(wayland_frontend::WaylandFrontend::take_dmabuf_bindings_dirty)
        {
            runtime.drop_gone_dmabuf_bindings();
        }
        return Ok(());
    }

    if metadata_revision.is_none() {
        // The surface index changed before this queued source could be
        // resolved. Fall back within the same dispatch and repair both the
        // metadata snapshot and texture registration set.
        events.scene_sync.mark_dirty();
        metadata_revision = events.scene_sync.pending_metadata_revision();
    }

    let revision = metadata_revision.expect("metadata fallback must be pending");
    let buffer_revision = events.scene_sync.buffer_revision();
    // Building the live-ID set walks every toplevel. It is only needed to
    // classify events which arrived before their first renderable buffer;
    // the steady-state scene publication normally has none.
    let live_window_ids = (!events.window_events.unpublished.is_empty()).then(|| {
        events
            .wayland
            .as_ref()
            .map(wayland_frontend::WaylandFrontend::live_toplevel_ids)
            .unwrap_or_default()
    });
    let (windows, widgets, split_dividers, textures) = events
        .wayland
        .as_mut()
        .map(|frontend| {
            let _ = frontend.take_dmabuf_bindings_dirty();
            frontend.flutter_scene(
                events.scene_sync.metadata_windows(),
                runtime.published_window_descriptions(),
            )
        })
        .transpose()?
        .unwrap_or_default();
    let flutter_runtime::SyncedWaylandScene {
        windows,
        textures,
        window_snapshot_changed,
    } = runtime.sync_wayland_scene(
        revision,
        windows,
        widgets,
        split_dividers,
        textures,
        events
            .wayland
            .as_ref()
            .map_or(&[], |frontend| frontend.kept_texture_ids()),
        &events.window_events.restored_ids,
    )?;
    if window_snapshot_changed {
        let current_windows = runtime.published_window_descriptions();
        if !output_control.has_published_wallpaper()
            || !same_wallpaper_candidates(&windows, current_windows)
        {
            output_control.publish_wallpaper(current_windows);
        }
        // Buffer-only commits take the texture-source fast path above. Rehash
        // IDs only when the published window-ID set actually changed.
        let non_layer_count = current_windows
            .iter()
            .filter(|window| !window.content_kind.is_layer_shell())
            .count();
        let ids_unchanged = events.window_events.published_ids.len() == non_layer_count
            && current_windows
                .iter()
                .filter(|window| !window.content_kind.is_layer_shell())
                .all(|window| events.window_events.published_ids.contains(&window.window_id));
        if !ids_unchanged {
            let mut published_window_ids = std::mem::take(&mut events.window_events.published_ids);
            published_window_ids.clear();
            published_window_ids.extend(runtime.synced_window_ids());
            events.window_events.published_ids = published_window_ids;
        }
        if !events.window_events.restored_ids.is_empty() {
            let published_window_ids = &events.window_events.published_ids;
            events
                .window_events
                .restored_ids
                .retain(|window_id| published_window_ids.contains(window_id));
        }
    }
    events
        .frontend_mut()
        .recycle_flutter_scene(windows, textures);
    // A later Wayland commit has a newer revision, so acknowledging this
    // captured revision cannot erase work that arrived while Flutter/KMS was
    // processing the previous frame.
    events
        .scene_sync
        .mark_metadata_synchronized(revision, buffer_revision);
    if events.window_events.unpublished.is_empty() {
        return Ok(());
    }
    // Events for a freshly mapped window were deferred because Dart could not
    // resolve that ID before this snapshot. Preserve their FIFO order and
    // discard only windows that disappeared before they were ever published.
    let mut unpublished = events.window_events.unpublished.drain_events();
    for event in unpublished.drain(..) {
        match window_event_disposition(
            events
                .window_events
                .published_ids
                .contains(&event.window_id()),
            live_window_ids
                .as_ref()
                .is_some_and(|window_ids| window_ids.contains(&event.window_id())),
        ) {
            WindowEventDisposition::Send => send_flutter_window_event(runtime, event)?,
            // A newly mapped toplevel can legitimately have no renderable
            // buffer yet. Keep its ordered events until a later commit makes
            // it publishable; discard only IDs that are no longer alive.
            WindowEventDisposition::Retain => {
                events.window_events.unpublished.push(event);
            }
            WindowEventDisposition::Drop => {}
        }
    }
    events
        .window_events
        .unpublished
        .recycle_drained(unpublished);
    Ok(())
}

pub(super) fn synchronize_flutter_input_layout(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let Some(layout) = runtime.take_input_layout_update() else {
        return Ok(());
    };
    let next_shell_capture = layout.keyboard_capture() || layout.exclusive_shell();
    let previous_shell_capture = events.frontend().shell_captures_keyboard();
    if next_shell_capture && !previous_shell_capture {
        wayland_frontend::suspend_keyboard_focus_for_shell(events);
    }
    let (previous, sampling_changed, routing_changed) =
        events.frontend_mut().install_input_layout(layout);
    let first_generation_layout = previous.is_none();
    if let Some(previous) = previous {
        runtime.recycle_input_layout(previous);
    }
    events.queue_replacement_flutter_rehydration_if_ready(first_generation_layout);
    if sampling_changed {
        // `expects_sample` is part of the external-texture mailbox contract,
        // not the Dart window metadata. Republish the scene when a window
        // enters or leaves Flutter's sampled set even if no client committed
        // another buffer during the visibility transition.
        events.scene_sync.mark_dirty();
    }
    if routing_changed {
        wayland_frontend::reconcile_flutter_pointer_route(events);
    }
    if previous_shell_capture && !next_shell_capture {
        wayland_frontend::restore_shell_keyboard_focus(events);
    }
    // InputLayout owns shell keyboard capture. Publish again after applying
    // it so releasing a local Flutter surface exposes an already-active
    // Wayland editor in this iteration instead of waiting for unrelated input.
    publish_software_keyboard_state(runtime, events)
}

pub(super) fn synchronize_wayland_cursor(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let frontend = events.frontend_mut();
    if let Some(shape) = runtime.take_mouse_cursor_request() {
        frontend.request_flutter_cursor_shape(shape);
    }
    let publication = frontend.take_cursor_state_update();
    let position = frontend.take_cursor_position_update();
    let output = frontend.cursor_output_id();
    runtime.set_cursor_output(output);
    if let Some(publication) = publication {
        let (state, textures) = frontend.flutter_cursor_state(publication);
        // FlutterRuntime assigns the monotonic cursor epoch only after it has
        // installed the associated texture set. Validate the compositor-owned
        // payload here without rejecting that intentionally unassigned epoch;
        // the wire encoder validates the complete state again after assignment.
        if let Err(error) = wire::validate_cursor_state_payload(&state) {
            warn!(
                %error,
                kind = ?state.kind,
                surfaces = state.surfaces.len(),
                textures = textures.len(),
                "dropping invalid cursor wire payload"
            );
            frontend.recycle_flutter_cursor_state(state, textures);
            return Ok(());
        }
        let (state, textures) = runtime.sync_cursor_state(state, textures, output)?;
        frontend.recycle_flutter_cursor_state(state, textures);
    } else if let Some(textures) = frontend.take_cursor_buffer_updates() {
        let textures = runtime.sync_cursor_buffers(textures)?;
        frontend.recycle_cursor_buffer_updates(textures);
    }
    let drag_position = frontend.take_drag_position_update();
    if let Some((x, y)) = drag_position.or_else(|| {
        (frontend.clipboard_drag_needs_position() || !runtime.has_stagecraft_cursor())
            .then_some(position)
            .flatten()
    }) {
        runtime.send_cursor_position(x, y)?;
    }
    runtime.update_cursor_scene(position)?;
    Ok(())
}
