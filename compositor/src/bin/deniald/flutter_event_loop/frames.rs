//! Frame production and presentation: render events, page flips, output
//! ticks, and the display power that decides which outputs present.

use super::*;

impl Session<'_, '_> {
    pub(super) fn service_kms_lifecycle(&mut self) -> Result<bool, Box<dyn Error>> {
        let Self {
            drm,
            scanouts,
            swapchain,
            event_loop,
            events,
            scheduler,
            deadline,
            ..
        } = self;
        let deadline = *deadline;
        if events
            .lifecycle
            .requires_kms_service(drm.is_active(), events.device_removed)
            && let Err(error) =
                service_session_lifecycle(drm, scanouts, &**swapchain, event_loop, events, deadline)
        {
            if !error.is::<kms_session::KmsResumeError>() {
                return Err(error);
            }
            warn!(%error, "scheduling KMS recovery after session resume failed");
            events.kms_presentation_recovery_requested = true;
        }
        if !events.kms_presentation_recovery_requested {
            return Ok(false);
        }
        events.kms_presentation_recovery_requested = false;
        scheduler.shutdown_volition();
        recover_stalled_kms_presentation(drm, event_loop, events)?;
        Ok(true)
    }

    pub(super) fn acknowledge_render_events(&mut self) -> Result<bool, Box<dyn Error>> {
        let Self {
            drm,
            scanouts,
            event_loop,
            events,
            flutter,
            scheduler,
            volition_events,
            ..
        } = self;
        if !events.sampled_buffer_releases.is_empty() {
            install_sampled_buffer_releases(event_loop, events)?;
        }
        if !events.ready_fence_signals.is_empty() {
            scheduler.acknowledge_ready_fences(flutter, events.ready_fence_signals.drain(..))?;
        }
        volition_events.drain_into(&mut events.volition_events);
        if events.volition_events.is_empty() {
            return Ok(false);
        }
        let mut pending_volition = std::mem::take(&mut events.volition_events);
        let result = scheduler.acknowledge_volition_events(
            drm,
            flutter,
            pending_volition.drain(..),
            scanouts,
            events,
        );
        pending_volition.clear();
        if events.volition_events.is_empty() {
            events.volition_events = pending_volition;
        }
        let stall = result?;
        for watch in scheduler.drain_ready_fence_watches() {
            install_ready_fence_watch(event_loop, watch)?;
        }
        let Some(stall) = stall else {
            return Ok(false);
        };
        let commit = stall.commit();
        error!(
            stream = commit.stream,
            framebuffer_index = commit.frame,
            %stall,
            "KMS lookahead lost a usable presentation state; rebuilding the DRM and render stack in this session"
        );
        scheduler.shutdown_volition();
        recover_stalled_kms_presentation(drm, event_loop, events)?;
        Ok(true)
    }

    pub(super) fn synchronize_software_dimming(&mut self) -> Result<(), Box<dyn Error>> {
        let Self {
            drm,
            scanouts,
            events,
            flutter,
            gamma_topology: known_topology,
            ..
        } = self;
        let requests = flutter
            .drain_software_dimming_requests()
            .collect::<Vec<_>>();
        let topology_changed = gamma_topology_changed(
            known_topology.as_deref(),
            scanouts
                .iter()
                .map(|scanout| (scanout.output.id, scanout.output.crtc)),
        );
        let external_changes_pending = events.frontend().has_pending_gamma_changes();
        if !gamma_work_pending(
            topology_changed,
            !requests.is_empty() || !events.control.software_dimming.is_empty(),
            external_changes_pending,
            events.gamma_reapply_requested || events.scanout_rebased,
        ) {
            return Ok(());
        }
        if topology_changed {
            *known_topology = Some(
                scanouts
                    .iter()
                    .map(|scanout| (scanout.output.id, scanout.output.crtc))
                    .collect(),
            );
        }
        let gamma_reapply_requested = std::mem::take(&mut events.gamma_reapply_requested);
        let force_gamma_reapply = events.scanout_rebased || gamma_reapply_requested;
        let states = gamma_control::synchronize_gamma_control(
            drm,
            scanouts,
            events,
            &requests,
            force_gamma_reapply,
        );
        for state in states {
            flutter.send_software_dimming_state(state)?;
        }
        Ok(())
    }

    pub(super) fn service_page_flip_completions(
        &mut self,
        iteration_now: Instant,
        background_services_due: bool,
    ) -> Result<bool, Box<dyn Error>> {
        let Self {
            renderer,
            drm,
            swapchain,
            scanouts,
            event_loop,
            events,
            flutter,
            scheduler,
            frame_scheduler,
            ..
        } = self;
        let (changed, power) = events
            .fingerprint
            .service(drm, renderer, scanouts, flutter)?;
        for (output, powered) in power {
            events.output_power_requests.insert(output, powered);
        }
        crate::fingerprint_verify::service(events);
        crate::user_verify::service(flutter, events);
        if changed {
            frame_scheduler.mark_all_dirty();
            wayland_frontend::reset_all_input_devices(events);
        }
        if std::mem::take(&mut events.control.repaint_outputs) {
            frame_scheduler.mark_all_dirty();
        }
        for app_id in std::mem::take(&mut events.control.repaint_apps) {
            let textures = flutter.app_texture_ids(&app_id);
            for scanout in scanouts.iter() {
                frame_scheduler.mark_app_dirty(scanout.output.id, textures.iter().copied());
            }
        }
        let runtime = &mut **flutter;
        let pools = swapchain.outputs_mut();
        scheduler.discover_refresh(drm, scanouts, pools);
        request_refresh_rates(
            scheduler,
            scanouts,
            frame_scheduler,
            events,
            background_services_due,
        );
        scheduler.handle_completions(runtime, pools, scanouts, events, |output| {
            frame_scheduler.next_tick(output)
        })?;
        for watch in scheduler.drain_ready_fence_watches() {
            install_ready_fence_watch(event_loop, watch)?;
        }
        follow_refresh_switches(scheduler, scanouts, frame_scheduler, events);
        // After completions, so a color commit waits for as few flips as
        // possible.
        synchronize_plane_color(drm, pools, events);
        for presented in scheduler
            .presented_outputs()
            .iter()
            .filter(|presented| presented.presented_at.is_some())
        {
            frame_scheduler.observe_presentation(
                presented.id,
                presented.timeline_target,
                presented.observed_at,
            );
        }
        if !drm.is_active() {
            return Ok(false);
        }
        scheduler.refresh_idle_vrr(pools, scanouts, iteration_now);
        let Some(stall) = scheduler.presentation_stall(iteration_now) else {
            return Ok(false);
        };
        let output = scanouts
            .get(stall.scanout_index)
            .map(|scanout| scanout.output.name.as_str())
            .unwrap_or("unknown");
        error!(
            output,
            framebuffer_index = stall.framebuffer_index,
            pending_frames = stall.pending_frames,
            stalled_ms = stall.elapsed.as_millis(),
            "KMS presentation stopped making progress; rebuilding the DRM and render stack in this session"
        );
        // A DPMS wake can accept a commit while its link is still training and
        // then withhold the flip event. Recover synchronously without ending the
        // display-manager session.
        scheduler.shutdown_volition();
        recover_stalled_kms_presentation(drm, event_loop, events)?;
        Ok(true)
    }

    pub(super) fn publish_completed_flutter_frames(&mut self) -> Result<(), Box<dyn Error>> {
        let Self {
            flutter: runtime,
            scheduler,
            swapchain,
            scanout_allocator,
            scanouts,
            events,
            event_loop,
            frame_scheduler,
            raster_frames,
            ..
        } = self;
        // Raster completion is published before its callback wakeup. Retire that
        // wakeup and transfer the finished batch before the timeline decision.
        runtime.observe_frame_ready_events(&mut events.flutter_events);
        runtime.take_noop_renders(|output, dirty_serial| {
            frame_scheduler.complete_render(output, dirty_serial);
        });
        submit_ready_frames(
            runtime,
            scheduler,
            swapchain,
            scanout_allocator,
            scanouts,
            events,
        )?;
        for watch in scheduler.drain_ready_fence_watches() {
            install_ready_fence_watch(event_loop, watch)?;
        }
        let mut published = false;
        loop {
            let Some(ready) =
                runtime.take_ready_frame(|output| scheduler.ready_handoff_available(output))
            else {
                break;
            };
            let output = ready.output_id;
            let dirty_serial = ready.request.dirty_serial;
            if let Some(watch) = scheduler.publish_ready(runtime, ready)? {
                install_ready_fence_watch(event_loop, watch)?;
            }
            frame_scheduler.complete_render(output, dirty_serial);
            *raster_frames = raster_frames.saturating_add(1);
            published = true;
        }
        // A freshly published frame may be ready for handoff immediately. Keep
        // that submission on this wake even when no output timeline tick is due.
        if published {
            submit_ready_frames(
                runtime,
                scheduler,
                swapchain,
                scanout_allocator,
                scanouts,
                events,
            )?;
            for watch in scheduler.drain_ready_fence_watches() {
                install_ready_fence_watch(event_loop, watch)?;
            }
        }
        Ok(())
    }

    pub(super) fn schedule_next_flutter_frame(&mut self) -> Result<(), Box<dyn Error>> {
        let Self {
            flutter: runtime,
            scheduler,
            topology,
            screenshot_manager,
            ready_output_apply,
            frame_limit,
            raster_frames,
            delivered_vsyncs,
            frame_scheduler,
            events,
            ..
        } = self;
        let ready_output_apply = ready_output_apply.is_some();
        let (frame_limit, raster_frames) = (*frame_limit, *raster_frames);
        // Publish a Wayland buffer committed immediately before an output
        // deadline so the same timer decision sees its dirty state.
        try_synchronize_flutter_buffers(runtime, events)?;
        let frame_now = Instant::now();
        if runtime.output_rotation_animation_active() && frame_scheduler.output_tick_due(frame_now)
        {
            let advance = runtime.advance_output_rotation_animation(frame_now)?;
            if advance.advanced {
                frame_scheduler.mark_all_dirty();
            }
            if advance.geometry_published {
                let snapshot = topology.snapshot();
                let atlas = AtlasPlan::for_snapshot(&snapshot)
                    .ok_or("animated output resize produced no Flutter desktop geometry")?;
                synchronize_resident_flutter_geometry_state(events, &atlas);
            }
        }
        collect_flutter_output_damage(runtime, frame_scheduler);
        frame_scheduler.set_pointer_output(events.frontend().pointer_output_id());
        runtime.take_scene_changes(|output, changed, at| {
            frame_scheduler.record_shell_scene_draw(output, changed, at);
        });
        if let Some((output, at)) = runtime.take_shell_hint() {
            frame_scheduler.hint_shell_output(output, at);
        }

        let transaction_waiting = output_transaction_waiting(
            ready_output_apply,
            !events.control.output_applies.is_empty(),
            events.resident_geometry_reconfigure_requested,
        );
        if transaction_waiting || frame_limit.is_some_and(|limit| raster_frames >= limit) {
            return Ok(());
        }
        let frame_action = runtime.with_frame_readiness(|pending, target_available| {
            frame_scheduler.step_with_output_readiness(frame_now, pending, |output| {
                (scheduler.render_available(output), target_available(output))
            })
        });
        if let frame_scheduler::FrameAction::Render { flutter_output } = frame_action {
            let rotation_active = runtime.output_rotation_animation_active();
            let screenshot_waiting = screenshot_manager
                .as_ref()
                .is_some_and(|manager| manager.waiting_since().is_some());
            let action = {
                let (requests, texture_ids) = frame_scheduler.render_requests_and_textures_mut();
                for request in requests.iter_mut() {
                    let output = request.tick.output;
                    let cursor = runtime.frame_cursor(output);
                    request.cursor = cursor;
                    request.must_present |= rotation_active
                        || screenshot_waiting
                        || scheduler.output_must_present(output, cursor)
                        || events.frontend().has_pending_screencopy_for_output(output);
                }
                runtime.render_authorized_outputs(requests, texture_ids, flutter_output)?
            };
            if let frame_scheduler::FrameAction::Render {
                flutter_output: Some(_),
            } = action
            {
                frame_scheduler.flutter_frame_dispatched();
                *delivered_vsyncs = delivered_vsyncs.saturating_add(1);
            }
        }
        Ok(())
    }

    /// Reuse an unspent logical tick only after the accepted direct buffer
    /// dirtied its texture. A synchronized child may precede its parent.
    ///
    /// The slot's latch bounds when a buffer is accepted, not when this wake
    /// renders it: a buffer accepted just before it is still rendered for
    /// the same flip. Without one, the slot ends at the latch.
    pub(super) fn service_direct_slot(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(until) = self.events.frontend().direct_slot_deadline() else {
            return Ok(());
        };
        let expired = Instant::now() >= until;
        let rendered = self.render_direct_slot()?;
        if rendered || expired {
            self.events.frontend_mut().close_direct_slot(rendered)?;
        }
        Ok(())
    }

    /// Whether the open slot's buffer was handed to the engine.
    fn render_direct_slot(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some((tick, texture)) = self.events.frontend().ready_direct_slot() else {
            return Ok(false);
        };
        if output_transaction_waiting(
            self.ready_output_apply.is_some(),
            !self.events.control.output_applies.is_empty(),
            self.events.resident_geometry_reconfigure_requested,
        ) || !self.scheduler.render_available(tick.output)
            || !self
                .flutter
                .with_frame_readiness(|_, available| available(tick.output))
        {
            return Ok(false);
        }
        try_synchronize_flutter_buffers(self.flutter, &mut self.events)?;
        collect_flutter_output_damage(self.flutter, &mut self.frame_scheduler);
        let Some(mut request) = self
            .frame_scheduler
            .direct_slot_request(tick, texture, Instant::now())
        else {
            return Ok(false);
        };
        request.cursor = self.flutter.frame_cursor(request.tick.output);
        Ok(matches!(
            self.flutter
                .render_authorized_outputs(&mut [request], [texture], None)?,
            frame_scheduler::FrameAction::Render { .. }
        ))
    }

    pub(super) fn dispatch_output_ticks(&mut self) -> Result<(), Box<dyn Error>> {
        let Self {
            renderer,
            flutter: runtime,
            scheduler,
            swapchain,
            scanouts,
            events,
            frame_scheduler,
            ..
        } = self;
        for tick in frame_scheduler.output_ticks().iter().copied() {
            let unused = !frame_scheduler
                .render_requests()
                .iter()
                .any(|r| r.tick.output == tick.output);
            if unused {
                scheduler.cursor_tick(
                    tick.output,
                    swapchain.outputs(),
                    scanouts,
                    Instant::now(),
                );
            }
            events.frontend_mut().frame_tick(
                tick,
                scheduler.direct_submit_lead(tick),
                unused && !frame_scheduler.output_dirty(tick.output),
            )?;
            scheduler.process_screencopies_at_tick(
                tick,
                renderer,
                runtime,
                swapchain.outputs(),
                scanouts,
                events,
            )?;
        }
        Ok(())
    }

    pub(super) fn synchronize_power_policy(
        &mut self,
        background_services_due: bool,
        background_maintenance_due: bool,
        scanout_rebased: bool,
        now: Instant,
    ) -> Result<bool, Box<dyn Error>> {
        let Self {
            scanouts,
            swapchain,
            scheduler,
            frame_scheduler,
            flutter,
            event_loop,
            events,
            ..
        } = self;
        let output_control_was_dirty = events.output_control_dirty;
        if background_services_due {
            collect_output_power_requests(events);
        }
        if background_maintenance_due {
            synchronize_idle_dpms(scanouts, events, now);
        }
        dpms::synchronize_wake_key(scanouts, events);
        synchronize_power_button(scanouts, events);
        synchronize_fingerprint_display_wake(scanouts, scheduler, events, now);
        synchronize_sleep_transition(scanouts, events);
        if !scanout_rebased {
            ambient_display::hold_power_off(flutter, scheduler, scanouts, events, now);
        }
        if !scanout_rebased && !events.output_power_requests.is_empty() {
            let power_changed =
                apply_output_power_requests(flutter, scheduler, swapchain, scanouts, events)?;
            for watch in scheduler.drain_ready_fence_watches() {
                install_ready_fence_watch(event_loop, watch)?;
            }
            if power_changed {
                frame_scheduler.reconfigure(scanouts, Instant::now());
            }
        }
        ambient_display::synchronize_wake(flutter, scanouts, events, now);
        release_sleep_delay_if_ready(scanouts, events);
        let lit = scanouts.iter().any(|scanout| {
            scanout.powered && !events.ambient_display.refreshing(scanout.output.id)
        });
        events.wifi_power_save.sync(lit);
        crate::charge_hold::synchronize(events);
        let revision = events.frontend().settings.revision();
        if events.lights.stale(revision, lit) {
            let wanted = events.frontend().settings.lights();
            events.lights.apply(revision, lit, &wanted);
        }
        // The output publisher normally clears this bit at the start of the
        // iteration, so a transition to dirty here asks for one publication
        // boundary before more work. During confirmation rollback publication is
        // deliberately deferred while the old geometry is still resident. That
        // pre-existing dirty bit must not keep short-circuiting the loop before
        // the topology transaction which can actually complete the rollback.
        Ok(output_control_publication_became_dirty(
            output_control_was_dirty,
            events.output_control_dirty,
        ))
    }
}

/// Commits every output's plane to the current desktop look and correction
/// (a few atomic loads when nothing changed). A plane that refuses its table
/// is turned off for the session, and the outputs are rebuilt so the scene
/// copy applies them instead. Outputs that copy their scene only for the
/// look are rebuilt when it comes or goes.
fn synchronize_plane_color(
    drm: &DrmDevice,
    pools: &mut kms_state::OutputSwapchains,
    events: &mut RuntimeState,
) {
    let look = output_color::desktop_look_present();
    let mut rebuild = false;
    for pool in &mut pools.outputs {
        rebuild |= pool.copies_for_look.is_some_and(|built| built != look);
        let Some(color) = &mut pool.plane_color else {
            continue;
        };
        let shows = color.shows();
        if let Err(error) = color.sync(drm) {
            if shows {
                warn!(output = ?pool.output_id, %error, "the display refused its color table; rebuilding outputs to copy the scene instead");
                match color.refuse(drm) {
                    Ok(()) => rebuild = true,
                    Err(error) => {
                        error!(output = ?pool.output_id, %error, "could not turn off the plane's color table; the output keeps it");
                    }
                }
            } else {
                error!(output = ?pool.output_id, %error, "could not turn off the plane's color table; the scene copy may apply color twice");
            }
        }
    }
    plane_color::set_look_ready(
        !pools
            .outputs
            .iter()
            .any(|pool| pool.copies_for_look == Some(false)),
    );
    if rebuild && !events.kms_reconfigure_requested {
        info!("rebuilding output pools for a display color change");
        events.kms_reconfigure_requested = true;
        events.topology_dirty = true;
    }
}

/// Asks each output for the held rate, the rate its fullscreen client's
/// content wants, or the user's rate (`output_scheduler::refresh_switch`).
/// A hold (`refresh.hold`) is for the built-in panels; the latest wins.
fn request_refresh_rates(
    scheduler: &mut output_scheduler::OutputScheduler,
    scanouts: &[Scanout],
    frame_scheduler: &mut frame_scheduler::FrameScheduler,
    events: &mut RuntimeState,
    background_services_due: bool,
) {
    let Some(frontend) = events.wayland.as_mut() else {
        return;
    };
    if let Some(announcement) = scheduler.take_refresh_announcement() {
        for scanout in scanouts {
            let rates = announcement
                .iter()
                .find(|(output, _)| *output == scanout.output.id)
                .map(|(_, rates)| rates.clone())
                .unwrap_or_default();
            frontend.set_output_refresh_rates(scanout.output.id, rates);
        }
    }
    frontend.update_cpu_floors();
    let votes = frontend.refresh_votes();
    // A holder that exited without letting go loses its hold.
    if background_services_due && !events.control.refresh_holds.is_empty() {
        events.control.refresh_holds.retain(|hold| {
            let alive = hold.alive();
            if !alive {
                info!(holder = %hold.holder, "refresh: hold ended with its process");
            }
            alive
        });
    }
    let held = events
        .control
        .refresh_holds
        .last()
        .map(|hold| hold.millihertz);
    for scanout in scanouts.iter().filter(|scanout| scanout.powered) {
        let output = scanout.output.id;
        let vote = votes
            .iter()
            .find(|(id, _)| *id == output)
            .map(|(_, rate)| *rate);
        let hold = held.filter(|_| crate::output_policy::is_internal_panel(&scanout.output.name));
        if scheduler.request_refresh(output, vote, hold) {
            info!(
                output = scanout.output.name,
                frame_rate_millihertz = vote,
                hold_millihertz = hold,
                "refresh: switching for a hold or fullscreen content"
            );
            frame_scheduler.mark_output_dirty(output);
        }
    }
}

/// The outputs whose flip switched their refresh: their frame clock,
/// presentation timing and wl_output follow.
fn follow_refresh_switches(
    scheduler: &mut output_scheduler::OutputScheduler,
    scanouts: &mut [Scanout],
    frame_scheduler: &mut frame_scheduler::FrameScheduler,
    events: &mut RuntimeState,
) {
    let changes = scheduler.take_refresh_changes();
    if changes.is_empty() {
        return;
    }
    for (output, mode) in changes {
        let Some(scanout) = scanouts
            .iter_mut()
            .find(|scanout| scanout.output.id == output)
        else {
            continue;
        };
        scanout.refresh_mode = (mode != scanout.output.mode).then_some(mode);
        events
            .presentation_timings
            .insert(scanout.output.crtc, presentation_clock::mode_timing(&mode));
        if let Some(frontend) = events.wayland.as_mut() {
            frontend.output_refresh_shown(
                output,
                output_scheduler::millihertz(mode),
                output_scheduler::millihertz(scanout.output.mode),
            );
        }
        info!(
            output = scanout.output.name,
            refresh = mode.vrefresh(),
            "refresh: output switched without a modeset"
        );
    }
    frame_scheduler.reconfigure(scanouts, Instant::now());
}
