//! Frame production and presentation: render events, page flips, output
//! ticks, and the display power that decides which outputs present.

use super::*;

#[derive(Debug)]
struct OutputBypassDirtiness {
    /// True whenever anything other than pure client texture updates dirtied
    /// this output (Dart frame, fingerprint, output rotation, refresh switch,
    /// repaint request, power/topology reconfigure). Starts true until a
    /// normal Flutter frame completes on this output.
    shell_dirty: bool,
    shell_epoch: u64,
    dirty_textures: BTreeMap<i64, u64>,
    /// Dispatched normal Flutter renders `(dirty_serial, shell_epoch,
    /// global_shell_epoch, seq)` so completing an older render only retires
    /// the dirtiness it actually covered.
    dispatched_flutter: Vec<(u64, u64, u64, u64)>,
    /// Client texture IDs presented via zero-engine bypass or retained replay
    /// since the last Flutter render on this output, forwarded when Flutter resumes.
    bypassed_textures: BTreeSet<i64>,
    /// Wayland scene metadata revision active when the last normal Flutter
    /// frame completed on this output (gates retained scene replay).
    retained_metadata_revision: Option<u64>,
}

impl Default for OutputBypassDirtiness {
    fn default() -> Self {
        Self {
            shell_dirty: true,
            shell_epoch: 0,
            dirty_textures: BTreeMap::new(),
            dispatched_flutter: Vec::new(),
            bypassed_textures: BTreeSet::new(),
            retained_metadata_revision: None,
        }
    }
}

/// Tracks per-output shell vs client-texture dirtiness alongside
/// `FrameScheduler` so zero-engine direct-scanout bypass and retained scene
/// replay trigger only when client textures are the sole change on an output.
#[derive(Debug, Default)]
pub(super) struct DirectBypassTracker {
    outputs: BTreeMap<OutputId, OutputBypassDirtiness>,
    global_shell_epoch: u64,
    seq: u64,
}

impl DirectBypassTracker {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1).max(1);
        self.seq
    }

    pub(super) fn reset(&mut self) {
        self.outputs.clear();
        self.global_shell_epoch = self.global_shell_epoch.wrapping_add(1);
    }

    pub(super) fn mark_all_shell_dirty(&mut self) {
        self.global_shell_epoch = self.global_shell_epoch.wrapping_add(1);
        for state in self.outputs.values_mut() {
            state.shell_dirty = true;
            state.shell_epoch = state.shell_epoch.wrapping_add(1);
            state.retained_metadata_revision = None;
        }
    }

    pub(super) fn mark_shell_dirty(&mut self, output: OutputId) {
        let state = self.outputs.entry(output).or_default();
        state.shell_dirty = true;
        state.shell_epoch = state.shell_epoch.wrapping_add(1);
        state.retained_metadata_revision = None;
    }

    pub(super) fn record_texture_updates(
        &mut self,
        output: OutputId,
        texture_ids: impl IntoIterator<Item = i64>,
    ) {
        let seq = self.next_seq();
        let state = self.outputs.entry(output).or_default();
        for texture_id in texture_ids {
            state.dirty_textures.insert(texture_id, seq);
        }
    }

    pub(super) fn can_bypass(
        &self,
        output: OutputId,
        baseline: &flutter_runtime::DirectBypassBaseline,
    ) -> bool {
        let Some(state) = self.outputs.get(&output) else {
            return false;
        };
        if state.shell_dirty || state.dirty_textures.is_empty() {
            return false;
        }
        state.dirty_textures.contains_key(&baseline.texture_id)
            && state
                .dirty_textures
                .keys()
                .all(|&texture_id| baseline.allows_dirty_texture(texture_id))
    }

    /// Returns the dirty client texture IDs eligible for a zero-Flutter
    /// retained Stagecraft scene replay on `output` when its shell UI is clean
    /// and Wayland scene metadata matches `metadata_revision`.
    pub(super) fn retained_dirty_textures(
        &self,
        output: OutputId,
        metadata_revision: u64,
    ) -> Option<Vec<i64>> {
        let state = self.outputs.get(&output)?;
        if state.shell_dirty
            || state.dirty_textures.is_empty()
            || state.retained_metadata_revision != Some(metadata_revision)
        {
            return None;
        }
        Some(state.dirty_textures.keys().copied().collect())
    }

    pub(super) fn diagnose_retained_decline(
        &self,
        output: OutputId,
        metadata_revision: u64,
    ) -> &'static str {
        let Some(state) = self.outputs.get(&output) else {
            return "tracker_no_output";
        };
        if state.shell_dirty {
            return "tracker_shell_dirty";
        }
        if state.dirty_textures.is_empty() {
            return "tracker_no_dirty_tex";
        }
        if state.retained_metadata_revision != Some(metadata_revision) {
            return "tracker_meta_mismatch";
        }
        "tracker_ok"
    }

    pub(super) fn note_flutter_dispatched(&mut self, output: OutputId, dirty_serial: u64) {
        let global_epoch = self.global_shell_epoch;
        let seq = self.seq;
        let state = self.outputs.entry(output).or_default();
        if state.dispatched_flutter.len() >= 8 {
            state.dispatched_flutter.remove(0);
        }
        state
            .dispatched_flutter
            .push((dirty_serial, state.shell_epoch, global_epoch, seq));
    }

    pub(super) fn complete_flutter_render(
        &mut self,
        output: OutputId,
        dirty_serial: u64,
        output_still_dirty: bool,
        metadata_revision: Option<u64>,
    ) {
        let global_epoch = self.global_shell_epoch;
        let state = self.outputs.entry(output).or_default();
        if let Some(pos) = state
            .dispatched_flutter
            .iter()
            .position(|(serial, _, _, _)| *serial == dirty_serial)
        {
            let (_, shell_epoch, dispatched_global, seq) = state.dispatched_flutter[pos];
            state.dispatched_flutter.drain(..=pos);
            if state.shell_epoch == shell_epoch && global_epoch == dispatched_global {
                state.shell_dirty = false;
                state.retained_metadata_revision = metadata_revision;
            }
            state.dirty_textures.retain(|_, tex_seq| *tex_seq > seq);
            state.bypassed_textures.clear();
        } else if !output_still_dirty {
            state.shell_dirty = false;
            state.retained_metadata_revision = metadata_revision;
            state.dirty_textures.clear();
            state.bypassed_textures.clear();
            state.dispatched_flutter.clear();
        }
    }

    pub(super) fn complete_bypass(
        &mut self,
        output: OutputId,
        baseline: &flutter_runtime::DirectBypassBaseline,
        output_still_dirty: bool,
    ) {
        let state = self.outputs.entry(output).or_default();
        state.dirty_textures.remove(&baseline.texture_id);
        if let Some(merged) = baseline.merged_texture_id {
            state.dirty_textures.remove(&merged);
        }
        if !output_still_dirty {
            state.dirty_textures.clear();
        }
        state.bypassed_textures.insert(baseline.texture_id);
        if let Some(merged) = baseline.merged_texture_id {
            state.bypassed_textures.insert(merged);
        }
    }

    pub(super) fn complete_retained_replay(
        &mut self,
        output: OutputId,
        texture_ids: &[i64],
        output_still_dirty: bool,
    ) {
        let state = self.outputs.entry(output).or_default();
        for &texture_id in texture_ids {
            state.dirty_textures.remove(&texture_id);
            state.bypassed_textures.insert(texture_id);
        }
        if !output_still_dirty {
            state.dirty_textures.clear();
        }
    }

    pub(super) fn take_bypassed_textures_for_resume(
        &mut self,
        output: OutputId,
        out: &mut Vec<i64>,
    ) {
        if let Some(state) = self.outputs.get_mut(&output)
            && !state.bypassed_textures.is_empty()
        {
            out.extend(std::mem::take(&mut state.bypassed_textures));
        }
    }
}

pub(super) fn collect_flutter_output_damage_tracked(
    runtime: &mut flutter_runtime::FlutterRuntime,
    frame_scheduler: &mut frame_scheduler::FrameScheduler,
    bypass_tracker: &mut DirectBypassTracker,
) {
    if !runtime.has_output_updates() {
        return;
    }
    runtime.for_each_output_update(|output, texture_ids| {
        bypass_tracker.record_texture_updates(output, texture_ids.iter().copied());
    });
    collect_flutter_output_damage(runtime, frame_scheduler);
}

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
            install_ready_fence_watch(event_loop, events, watch)?;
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
            scheduler,
            frame_scheduler,
            gamma_topology: known_topology,
            ..
        } = self;
        let presented_luts = scheduler.take_presented_luts();
        if !presented_luts.is_empty() {
            let mut controller = events
                .gamma_control
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (output, blob) in presented_luts {
                controller.flip_presented(drm, output, blob);
            }
        }
        let requests = flutter
            .drain_software_dimming_requests()
            .collect::<Vec<_>>();
        let powered = scanouts.iter().any(|scanout| scanout.powered);
        let night_changed = events
            .wayland
            .as_ref()
            .and_then(|frontend| {
                let settings = &frontend.settings;
                events.night_light.service(
                    settings.revision(),
                    || settings.night_light(),
                    powered,
                    Instant::now(),
                )
            })
            .inspect(|stage| {
                events
                    .gamma_control
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_night(*stage);
            })
            .is_some();
        let topology_changed = gamma_topology_changed(
            known_topology.as_deref(),
            scanouts
                .iter()
                .map(|scanout| (scanout.output.id, scanout.output.crtc)),
        );
        let external_changes_pending = events.frontend().has_pending_gamma_changes();
        if !gamma_work_pending(
            topology_changed,
            night_changed || !requests.is_empty() || !events.control.software_dimming.is_empty(),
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
        // Night light's fade steps change the LUT with the flips: a blocking
        // GAMMA_LUT ioctl per step held this thread a frame or two each time.
        // Anything else that changes a LUT sets it at once, as always, unless
        // the output's flips still carry one (they would undo it).
        let night_only = night_changed
            && !topology_changed
            && !force_gamma_reapply
            && requests.is_empty()
            && events.control.software_dimming.is_empty()
            && !external_changes_pending;
        let presenting = scanouts
            .iter()
            .filter(|scanout| scanout.powered)
            .map(|scanout| scanout.output.id)
            .collect::<Vec<_>>();
        let flip = |output: OutputId| {
            presenting.contains(&output) && (night_only || scheduler.crtc_lut_pending(output))
        };
        let sync = gamma_control::synchronize_gamma_control(
            drm,
            scanouts,
            events,
            &requests,
            force_gamma_reapply,
            flip,
        );
        for output in sync.set_now {
            scheduler.clear_crtc_lut(output);
        }
        for (output, property, blob) in sync.flips {
            if scheduler.queue_crtc_lut(output, property, blob) {
                frame_scheduler.force_output_present(output);
            } else {
                events
                    .gamma_control
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_now(drm, output);
            }
        }
        for state in sync.states {
            flutter.send_software_dimming_state(state)?;
        }
        Ok(())
    }

    /// A still screen draws no frames: new backdrop sample requests ask for
    /// one, and so does a sample the last frames of a motion went past.
    /// Samples Stagecraft took go to the shell.
    pub(super) fn synchronize_backdrop_samples(&mut self) -> Result<(), Box<dyn Error>> {
        if self.flutter.take_backdrop_sample_redraw(Instant::now()) {
            self.frame_scheduler.mark_all_dirty();
        }
        self.flutter.forward_backdrop_samples()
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
            bypass_tracker,
            output_configuration,
            ..
        } = self;
        // A finger on a panel powering up or down is served once it is lit or
        // dark: a dark one wakes for it.
        let (changed, power) = if scheduler.switching_power() {
            (false, Vec::new())
        } else {
            events
                .fingerprint
                .service(drm, renderer, scanouts, &events.ambient_display, flutter)?
        };
        for (output, powered) in power {
            events.output_power_requests.insert(output, powered);
        }
        crate::fingerprint_verify::service(events);
        crate::user_verify::service(flutter, events);
        if changed {
            frame_scheduler.mark_all_dirty();
            bypass_tracker.mark_all_shell_dirty();
            wayland_frontend::reset_all_input_devices(events);
        }
        if std::mem::take(&mut events.control.repaint_outputs) {
            frame_scheduler.mark_all_dirty();
            bypass_tracker.mark_all_shell_dirty();
        }
        for app_id in std::mem::take(&mut events.control.repaint_apps) {
            let textures = flutter.app_texture_ids(&app_id);
            for scanout in scanouts.iter() {
                frame_scheduler.mark_app_dirty(scanout.output.id, textures.iter().copied());
            }
            bypass_tracker.mark_all_shell_dirty();
        }
        let runtime = &mut **flutter;
        let pools = swapchain.outputs_mut();
        scheduler.discover_refresh(drm, scanouts, pools);
        request_refresh_rates(
            scheduler,
            scanouts,
            frame_scheduler,
            bypass_tracker,
            events,
            background_services_due,
        );
        scheduler.handle_completions(runtime, pools, scanouts, events, |output| {
            frame_scheduler.next_tick(output)
        })?;
        for watch in scheduler.drain_ready_fence_watches() {
            install_ready_fence_watch(event_loop, events, watch)?;
        }
        follow_refresh_switches(scheduler, scanouts, frame_scheduler, bypass_tracker, events);
        // After completions, so a color commit waits for as few flips as
        // possible, and never for a panel powering up or down.
        if !scheduler.modeset_in_flight() {
            synchronize_plane_color(drm, pools, scanouts, events);
        }
        for presented in scheduler
            .presented_outputs()
            .iter()
            .filter(|presented| presented.presented_at.is_some())
        {
            frame_scheduler.observe_presentation(
                presented.id,
                presented.timeline_target,
                presented.observed_at,
                presented.sequence,
                !scheduler.output_is_vrr(presented.id),
                presented.wake_from_idle,
            );
            if let Some(budget) = presented.budget {
                frame_scheduler.observe_presentation_budget(presented.id, budget);
            }
        }
        if output_configuration.cover.monitor_covers {
            for presented in scheduler.presented_outputs() {
                let Some(scanout) = scanouts
                    .iter()
                    .find(|scanout| scanout.output.id == presented.id)
                else {
                    continue;
                };
                let flip = if presented.presented_at.is_some() {
                    output_policy::MonitorFlip::Timed
                } else {
                    output_policy::MonitorFlip::Untimed
                };
                follow_monitor(output_configuration, &scanout.output.name, flip, events);
            }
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
        if output_configuration.cover.monitor_covers {
            follow_monitor(
                output_configuration,
                output,
                output_policy::MonitorFlip::Stalled,
                events,
            );
        }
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
            bypass_tracker,
            raster_frames,
            ..
        } = self;
        // Raster completion is published before its callback wakeup. Retire that
        // wakeup and transfer the finished batch before the timeline decision.
        runtime.observe_frame_ready_events(&mut events.flutter_events);
        let metadata_revision = events
            .scene_sync
            .pending_metadata_revision()
            .is_none()
            .then(|| events.scene_sync.metadata_revision());
        runtime.take_noop_renders(|output, dirty_serial| {
            frame_scheduler.complete_render(output, dirty_serial);
            bypass_tracker.complete_flutter_render(
                output,
                dirty_serial,
                frame_scheduler.output_dirty(output),
                metadata_revision,
            );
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
            install_ready_fence_watch(event_loop, events, watch)?;
        }
        let mut published = false;
        loop {
            let Some(ready) =
                runtime.take_ready_frame(|output| scheduler.ready_handoff_available(output))
            else {
                break;
            };
            if ready.retained_replay {
                if let Some(watch) =
                    scheduler.publish_retained_replay(runtime, ready, metadata_revision)?
                {
                    install_ready_fence_watch(event_loop, events, watch)?;
                }
                *raster_frames = raster_frames.saturating_add(1);
                published = true;
                continue;
            }
            let output = ready.output_id;
            let dirty_serial = ready.request.dirty_serial;
            if let Some(watch) = scheduler.publish_ready(runtime, ready, metadata_revision)? {
                install_ready_fence_watch(event_loop, events, watch)?;
            }
            frame_scheduler.complete_render(output, dirty_serial);
            bypass_tracker.complete_flutter_render(
                output,
                dirty_serial,
                frame_scheduler.output_dirty(output),
                metadata_revision,
            );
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
                install_ready_fence_watch(event_loop, events, watch)?;
            }
        }
        Ok(())
    }

    pub(super) fn schedule_next_flutter_frame(&mut self) -> Result<(), Box<dyn Error>> {
        let Self {
            flutter: runtime,
            scheduler,
            swapchain,
            scanout_allocator,
            scanouts,
            event_loop,
            screenshot_manager,
            ready_output_apply,
            frame_limit,
            raster_frames,
            delivered_vsyncs,
            frame_scheduler,
            bypass_tracker,
            pending_turn,
            events,
            ..
        } = self;
        let ready_output_apply = ready_output_apply.is_some();
        let frame_limit = *frame_limit;
        // Publish a Wayland buffer committed immediately before an output
        // deadline so the same timer decision sees its dirty state.
        try_synchronize_flutter_buffers(runtime, events)?;
        let frame_now = Instant::now();
        if runtime.output_rotation_animation_active() && frame_scheduler.output_tick_due(frame_now)
        {
            let advance = runtime.advance_output_rotation_animation(frame_now, || {
                events.frontend().windows_on_screen_resizing()
            })?;
            if advance.advanced {
                frame_scheduler.mark_all_dirty();
                bypass_tracker.mark_all_shell_dirty();
            }
        }
        collect_flutter_output_damage_tracked(runtime, frame_scheduler, bypass_tracker);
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
        if transaction_waiting || frame_limit.is_some_and(|limit| *raster_frames >= limit) {
            return Ok(());
        }
        let mut flutter_requested = false;
        let frame_action = runtime.with_frame_readiness(|pending, target_available| {
            flutter_requested = pending.flutter_requested;
            frame_scheduler.step_with_output_readiness(frame_now, pending, |output| {
                let target = target_available(output);
                let held = pending_turn.holds(frame_now, output, || {
                    scheduler.output_frames(output, !target)
                });
                (scheduler.render_available(output) && !held, target)
            })
        });
        if flutter_requested {
            bypass_tracker.mark_all_shell_dirty();
        }
        if let frame_scheduler::FrameAction::Render { flutter_output } = frame_action {
            if flutter_output.is_some() {
                bypass_tracker.mark_all_shell_dirty();
            }
            let rotation_active = runtime.output_rotation_animation_active();
            let screenshot_waiting = screenshot_manager
                .as_ref()
                .is_some_and(|manager| manager.waiting_since().is_some());
            let captures_hold = events.frontend().captures_hold_composition();
            let metadata_pending = events.scene_sync.pending_metadata_revision().is_some();
            let metadata_revision = events.scene_sync.metadata_revision();
            let global_bypass_allowed = flutter_output.is_none()
                && !flutter_requested
                && !rotation_active
                && !screenshot_waiting
                && !captures_hold
                && !metadata_pending;

            let (planned_requests, planned_textures) = {
                let (requests, texture_ids) = frame_scheduler.render_requests_and_textures_mut();
                for request in requests.iter_mut() {
                    let output = request.tick.output;
                    let cursor = runtime.frame_cursor(output);
                    request.cursor = cursor;
                    request.must_present |= rotation_active
                        || pending_turn.turns(output)
                        || screenshot_waiting
                        || scheduler.output_must_present(output, cursor)
                        || events.frontend().has_pending_screencopy_for_output(output);
                }
                (requests.to_vec(), texture_ids.collect::<Vec<_>>())
            };

            let mut bypassed = Vec::new();
            let mut replayed = Vec::new();
            let mut flutter_requests = Vec::with_capacity(planned_requests.len());
            for request in planned_requests {
                let output = request.tick.output;
                let can_try_bypass = global_bypass_allowed
                    && !pending_turn.turns(output)
                    && !events.fingerprint.strict_epoch_for(output)
                    && !events.fingerprint.exclusive_for(output);
                if can_try_bypass
                    && let Some(baseline) =
                        scheduler.direct_bypass_baseline(output, scanouts, request.cursor)
                    && baseline.metadata_revision == metadata_revision
                    && bypass_tracker.can_bypass(output, &baseline)
                    && let Some(candidate) = runtime.try_consume_direct_bypass(
                        output,
                        &baseline,
                        request.tick.nominal_interval,
                    )
                {
                    scheduler.publish_direct_bypass(request, candidate, scanouts)?;
                    bypassed.push((output, request.dirty_serial, baseline));
                } else if can_try_bypass
                    && scheduler.retained_replay_eligible(output, request.cursor)
                    && let Some(dirty_textures) =
                        bypass_tracker.retained_dirty_textures(output, metadata_revision)
                    && let Some(replay) =
                        runtime.try_replay_retained_scene(output, request, &dirty_textures)
                {
                    match replay {
                        flutter_runtime::RetainedReplayResult::Ready(ready) => {
                            if scheduler.ready_handoff_available(output) {
                                if let Some(watch) = scheduler.publish_retained_replay(
                                    runtime,
                                    ready,
                                    Some(metadata_revision),
                                )? {
                                    install_ready_fence_watch(event_loop, events, watch)?;
                                }
                                *raster_frames = raster_frames.saturating_add(1);
                            } else {
                                runtime.enqueue_retained_ready_frame(ready);
                            }
                        }
                        flutter_runtime::RetainedReplayResult::Unchanged => {}
                    }
                    replayed.push((output, request.dirty_serial, dirty_textures));
                } else {
                    if super::render_audit_enabled() && global_bypass_allowed {
                        use std::sync::atomic::{AtomicU64, Ordering};
                        static SKIP_COUNT: AtomicU64 = AtomicU64::new(0);
                        let count = SKIP_COUNT.fetch_add(1, Ordering::Relaxed);
                        if count % 120 == 10 {
                            let reason = if !can_try_bypass {
                                "fp_strict_or_excl"
                            } else if !scheduler.retained_replay_eligible(output, request.cursor) {
                                "sched_ineligible"
                            } else if let Some(dirty_textures) =
                                bypass_tracker.retained_dirty_textures(output, metadata_revision)
                            {
                                runtime.diagnose_retained_replay_decline(output, &dirty_textures)
                            } else {
                                bypass_tracker.diagnose_retained_decline(output, metadata_revision)
                            };
                            info!(
                                output = ?output,
                                reason,
                                skips = count,
                                "render_audit: retained_replay_skip"
                            );
                        }
                    }
                    flutter_requests.push(request);
                }
            }
            if !bypassed.is_empty() || !replayed.is_empty() {
                for (output, dirty_serial, baseline) in &bypassed {
                    frame_scheduler.complete_render(*output, *dirty_serial);
                    bypass_tracker.complete_bypass(
                        *output,
                        baseline,
                        frame_scheduler.output_dirty(*output),
                    );
                }
                for (output, dirty_serial, dirty_textures) in &replayed {
                    frame_scheduler.complete_render(*output, *dirty_serial);
                    bypass_tracker.complete_retained_replay(
                        *output,
                        dirty_textures,
                        frame_scheduler.output_dirty(*output),
                    );
                }
                submit_ready_frames(
                    runtime,
                    scheduler,
                    swapchain,
                    scanout_allocator,
                    scanouts,
                    events,
                )?;
                for watch in scheduler.drain_ready_fence_watches() {
                    install_ready_fence_watch(event_loop, events, watch)?;
                }
            }
            if !flutter_requests.is_empty() {
                let mut flutter_textures = planned_textures;
                if !bypassed.is_empty() || !replayed.is_empty() {
                    flutter_textures.retain(|&texture_id| {
                        !bypassed
                            .iter()
                            .any(|(_, _, baseline)| baseline.allows_dirty_texture(texture_id))
                            && !replayed
                                .iter()
                                .any(|(_, _, textures)| textures.contains(&texture_id))
                    });
                }
                let mut resume_textures = Vec::new();
                for request in &flutter_requests {
                    bypass_tracker
                        .take_bypassed_textures_for_resume(request.tick.output, &mut resume_textures);
                }
                for texture_id in resume_textures {
                    if runtime.is_texture_registered(texture_id) {
                        flutter_textures.push(texture_id);
                    }
                }
                let action = runtime.render_authorized_outputs(
                    &mut flutter_requests,
                    flutter_textures,
                    flutter_output,
                )?;
                if let frame_scheduler::FrameAction::Render {
                    flutter_output: dispatched_flutter,
                } = action
                {
                    for request in &flutter_requests {
                        bypass_tracker
                            .note_flutter_dispatched(request.tick.output, request.dirty_serial);
                    }
                    if dispatched_flutter.is_some() {
                        frame_scheduler.flutter_frame_dispatched();
                        *delivered_vsyncs = delivered_vsyncs.saturating_add(1);
                    }
                }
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

    /// Whether the open slot's buffer was handed to KMS or the engine.
    fn render_direct_slot(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some((tick, texture)) = self.events.frontend().ready_direct_slot() else {
            return Ok(false);
        };
        if output_transaction_waiting(
            self.ready_output_apply.is_some(),
            !self.events.control.output_applies.is_empty(),
            self.events.resident_geometry_reconfigure_requested,
        ) || self.pending_turn.turns(tick.output)
            || !self.scheduler.render_available(tick.output)
            || !self
                .flutter
                .with_frame_readiness(|_, available| available(tick.output))
        {
            return Ok(false);
        }
        try_synchronize_flutter_buffers(self.flutter, &mut self.events)?;
        collect_flutter_output_damage_tracked(
            self.flutter,
            &mut self.frame_scheduler,
            &mut self.bypass_tracker,
        );
        let Some(mut request) = self
            .frame_scheduler
            .direct_slot_request(tick, texture, Instant::now())
        else {
            return Ok(false);
        };
        let output = request.tick.output;
        request.cursor = self.flutter.frame_cursor(output);
        let screenshot_waiting = self
            .screenshot_manager
            .as_ref()
            .is_some_and(|manager| manager.waiting_since().is_some());
        let can_try_bypass = !self.flutter.has_pending_vsync()
            && !self.flutter.output_rotation_animation_active()
            && !screenshot_waiting
            && !self.events.frontend().captures_hold_composition()
            && self.events.scene_sync.pending_metadata_revision().is_none()
            && !self.events.fingerprint.strict_epoch_for(output)
            && !self.events.fingerprint.exclusive_for(output);
        if can_try_bypass
            && let Some(baseline) =
                self.scheduler
                    .direct_bypass_baseline(output, self.scanouts, request.cursor)
            && baseline.texture_id == texture
            && baseline.metadata_revision == self.events.scene_sync.metadata_revision()
            && self.bypass_tracker.can_bypass(output, &baseline)
            && let Some(candidate) = self.flutter.try_consume_direct_bypass(
                output,
                &baseline,
                request.tick.nominal_interval,
            )
        {
            self.scheduler
                .publish_direct_bypass(request, candidate, self.scanouts)?;
            self.frame_scheduler
                .complete_render(output, request.dirty_serial);
            self.bypass_tracker.complete_bypass(
                output,
                &baseline,
                self.frame_scheduler.output_dirty(output),
            );
            submit_ready_frames(
                self.flutter,
                &mut self.scheduler,
                self.swapchain,
                self.scanout_allocator,
                self.scanouts,
                &mut self.events,
            )?;
            for watch in self.scheduler.drain_ready_fence_watches() {
                install_ready_fence_watch(self.event_loop, &mut self.events, watch)?;
            }
            return Ok(true);
        }
        let mut textures = vec![texture];
        let mut resume_textures = Vec::new();
        self.bypass_tracker
            .take_bypassed_textures_for_resume(output, &mut resume_textures);
        for id in resume_textures {
            if self.flutter.is_texture_registered(id) {
                textures.push(id);
            }
        }
        let rendered = matches!(
            self.flutter
                .render_authorized_outputs(&mut [request], textures, None)?,
            frame_scheduler::FrameAction::Render { .. }
        );
        if rendered {
            self.bypass_tracker
                .note_flutter_dispatched(output, request.dirty_serial);
        }
        Ok(rendered)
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
            bypass_tracker,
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
        // A finger that asked for the PIN lights the screen as the wake key
        // does, for the keypad.
        events.wake_key_pressed |= events
            .authentication
            .as_ref()
            .is_some_and(|authentication| authentication.take_fingerprint_pin_wake());
        dpms::synchronize_wake_key(scanouts, events);
        synchronize_power_button(scanouts, events);
        synchronize_fingerprint_display_wake(scanouts, scheduler, events, now);
        synchronize_sleep_transition(scanouts, events);
        // Requests stay queued while a panel powers up or down.
        let switching_power = scheduler.switching_power();
        if !scanout_rebased && !switching_power {
            ambient_display::hold_power_off(flutter, scheduler, scanouts, events, now);
        }
        if !scanout_rebased && (switching_power || !events.output_power_requests.is_empty()) {
            let power_changed = if switching_power {
                finish_output_power_off(flutter, scheduler, scanouts, events)?
            } else {
                apply_output_power_requests(flutter, scheduler, swapchain, scanouts, events)?
            };
            for watch in scheduler.drain_ready_fence_watches() {
                install_ready_fence_watch(event_loop, events, watch)?;
            }
            if power_changed {
                flutter.invalidate_retained_scenes();
                frame_scheduler.reconfigure(scanouts, Instant::now());
                bypass_tracker.mark_all_shell_dirty();
            }
        }
        if !scheduler.switching_power() {
            ambient_display::synchronize_wake(flutter, scanouts, events, now);
        }
        wayland_frontend::cancel_darkened_touches(events);
        release_sleep_delay_if_ready(scanouts, events);
        let lit = scanouts.iter().any(|scanout| {
            scanout.powered
                && !events.ambient_display.refreshing(scanout.output.id)
                && !events.fingerprint.exclusive_for(scanout.output.id)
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
    scanouts: &[Scanout],
    events: &mut RuntimeState,
) {
    let look = output_color::desktop_look_present();
    let mut rebuild = false;
    let mut crtc_graded = Vec::new();
    let mut crtc_gamuts = Vec::new();
    for pool in &mut pools.outputs {
        let copies = look && output_color::look_would_copy(pool.output_id, pool.crtc);
        let gamut_refused =
            pool.crtc_gamut.is_some() && output_color::crtc_gamut_refused(pool.output_id);
        // A rebuild restarts the shell and shows a black frame on every
        // output. A look that needs the copy gets it at once; a copy the
        // look no longer needs only costs power, so it goes once every
        // output is off, unseen, instead of at each edit that crosses zero.
        rebuild |= gamut_refused
            || match pool.copies_for_look {
                Some(false) => copies,
                Some(true) => !copies && !scanouts.iter().any(|scanout| scanout.powered),
                None => false,
            };
        // The CRTC shows the grade only once the pool stopped copying it.
        if pool.crtc.any() && pool.copies_for_look == Some(false) && !copies {
            crtc_graded.push((pool.output_id, pool.crtc));
        }
        // The CRTC shows SDR gamut correction only while no desktop look
        // requires the copy and the driver has not refused CRTC gamut.
        if let Some(matrix) = pool.crtc_gamut
            && pool.copies_for_look == Some(false)
            && !copies
            && !gamut_refused
        {
            crtc_gamuts.push((pool.output_id, matrix));
        }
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
    if output_color::set_crtc_graded(crtc_graded) | output_color::set_crtc_gamuts(crtc_gamuts) {
        events.gamma_reapply_requested = true;
    }
    plane_color::set_look_ready(!pools.outputs.iter().any(|pool| {
        pool.copies_for_look == Some(false)
            && output_color::look_would_copy(pool.output_id, pool.crtc)
    }));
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
    bypass_tracker: &mut DirectBypassTracker,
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
        // The always-on picture's rate wins while it shows: it is the
        // panel's own.
        let hold = events.ambient_display.refresh_hold(output).or_else(|| {
            held.filter(|_| crate::output_policy::is_internal_panel(&scanout.output.name))
        });
        if scheduler.request_refresh(output, vote, hold) {
            info!(
                output = scanout.output.name,
                frame_rate_millihertz = vote,
                hold_millihertz = hold,
                "refresh: switching for a hold or fullscreen content"
            );
            frame_scheduler.mark_output_dirty(output);
            bypass_tracker.mark_shell_dirty(output);
        }
    }
}

/// The outputs whose flip switched their refresh: their frame clock,
/// presentation timing and wl_output follow.
fn follow_refresh_switches(
    scheduler: &mut output_scheduler::OutputScheduler,
    scanouts: &mut [Scanout],
    frame_scheduler: &mut frame_scheduler::FrameScheduler,
    bypass_tracker: &mut DirectBypassTracker,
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
    bypass_tracker.mark_all_shell_dirty();
}

#[cfg(test)]
mod direct_bypass_tracker_tests {
    use super::*;

    fn test_baseline(
        texture_id: i64,
        merged_texture_id: Option<i64>,
    ) -> flutter_runtime::DirectBypassBaseline {
        flutter_runtime::DirectBypassBaseline::for_test(texture_id, merged_texture_id)
    }

    #[test]
    fn tracker_allows_only_clean_shell_with_matching_direct_texture_and_resumes_cleanly() {
        let output = OutputId(1);
        let baseline = test_baseline(101, None);
        let mut tracker = DirectBypassTracker::default();

        // Untracked / initial output cannot bypass before a normal Flutter render completes.
        tracker.record_texture_updates(output, [101]);
        assert!(!tracker.can_bypass(output, &baseline));

        // First normal Flutter render completes -> shell is now clean.
        tracker.note_flutter_dispatched(output, 1);
        tracker.complete_flutter_render(output, 1, false, Some(5));

        // No dirty texture yet -> nothing to bypass.
        assert!(!tracker.can_bypass(output, &baseline));

        // Direct client commits a fresh frame -> eligible for bypass!
        tracker.record_texture_updates(output, [101]);
        assert!(tracker.can_bypass(output, &baseline));

        // Bypass completes and records texture 101 for future Flutter resume.
        tracker.complete_bypass(output, &baseline, false);
        assert!(!tracker.can_bypass(output, &baseline));

        // Another client texture dirty alongside direct texture -> fallback.
        tracker.record_texture_updates(output, [101, 202]);
        assert!(!tracker.can_bypass(output, &baseline));

        // Shell becomes dirty (e.g. Dart frame / OSD) -> fallback, and resume
        // hands bypassed texture 101 back to Flutter so damage catches up.
        tracker.mark_all_shell_dirty();
        assert!(!tracker.can_bypass(output, &baseline));
        let mut resume = Vec::new();
        tracker.take_bypassed_textures_for_resume(output, &mut resume);
        assert_eq!(resume, vec![101]);
        // Second take is empty.
        resume.clear();
        tracker.take_bypassed_textures_for_resume(output, &mut resume);
        assert!(resume.is_empty());

        // Normal Flutter render dispatches; while it is in-flight, direct client
        // commits another buffer. Completing the older Flutter render must clear
        // shell_dirty while keeping texture 101 pending for immediate bypass.
        tracker.note_flutter_dispatched(output, 2);
        tracker.record_texture_updates(output, [101]);
        tracker.complete_flutter_render(output, 2, true, Some(5));
        assert!(tracker.can_bypass(output, &baseline));
    }

    #[test]
    fn tracker_supports_merged_native_window_dependent_texture_and_blocks_on_shell_dirty() {
        let output = OutputId(2);
        let merged = (1_i64 << 62) | 9;
        let baseline = test_baseline(55, Some(merged));
        let mut tracker = DirectBypassTracker::default();

        tracker.note_flutter_dispatched(output, 1);
        tracker.complete_flutter_render(output, 1, false, Some(5));

        // Both surface texture 55 and its dependent merged texture are allowed.
        tracker.record_texture_updates(output, [55, merged]);
        assert!(tracker.can_bypass(output, &baseline));
        tracker.complete_bypass(output, &baseline, false);

        // Only the merged texture without the surface texture is not enough.
        tracker.record_texture_updates(output, [merged]);
        assert!(!tracker.can_bypass(output, &baseline));

        // Per-output shell dirty (e.g. refresh switch) blocks bypass until next
        // Flutter render completes, and reset clears all state.
        tracker.record_texture_updates(output, [55, merged]);
        tracker.mark_shell_dirty(output);
        assert!(!tracker.can_bypass(output, &baseline));
        tracker.reset();
        tracker.record_texture_updates(output, [55, merged]);
        assert!(!tracker.can_bypass(output, &baseline));
    }

    #[test]
    fn tracker_gates_retained_replay_on_clean_shell_and_metadata_revision_and_resumes() {
        let output = OutputId(3);
        let mut tracker = DirectBypassTracker::default();

        // Dirty textures before first Flutter render cannot replay.
        tracker.record_texture_updates(output, [201, 202]);
        assert!(tracker.retained_dirty_textures(output, 10).is_none());

        // Complete a normal Flutter render at metadata revision 10.
        tracker.note_flutter_dispatched(output, 1);
        tracker.complete_flutter_render(output, 1, false, Some(10));
        assert!(tracker.retained_dirty_textures(output, 10).is_none());

        // Multiple client windows update while shell is clean -> retained replay
        // receives all dirty textures when metadata revision matches.
        tracker.record_texture_updates(output, [201, 202]);
        assert_eq!(
            tracker.retained_dirty_textures(output, 10),
            Some(vec![201, 202])
        );
        // Metadata revision bump immediately blocks retained replay.
        assert!(tracker.retained_dirty_textures(output, 11).is_none());

        // Completing retained replay clears dirty_textures and queues them for
        // resume when Flutter later wakes up.
        tracker.complete_retained_replay(output, &[201, 202], false);
        assert!(tracker.retained_dirty_textures(output, 10).is_none());

        // Shell becomes dirty -> blocks replay, and resume hands back replayed textures.
        tracker.record_texture_updates(output, [201]);
        tracker.mark_shell_dirty(output);
        assert!(tracker.retained_dirty_textures(output, 10).is_none());
        let mut resume = Vec::new();
        tracker.take_bypassed_textures_for_resume(output, &mut resume);
        assert_eq!(resume, vec![201, 202]);
    }
}

/// Follows whether the monitor `output` shows its frames, while a monitor
/// may cover the phone's screen. Only one that shows them covers it, and the
/// screen lights again when they stop (`output_policy::MonitorChecks`).
fn follow_monitor(
    configuration: &mut RuntimeOutputConfiguration,
    output: &str,
    flip: output_policy::MonitorFlip,
    events: &mut RuntimeState,
) {
    let Some(change) = configuration.cover.monitors.record(output, flip) else {
        return;
    };
    match change {
        output_policy::MonitorChange::Shown => info!(output, "the monitor showed its first frame"),
        output_policy::MonitorChange::Failed => warn!(
            output,
            ?flip,
            "the monitor is not showing frames; the phone screen stays on until the monitor \
             is connected again"
        ),
    }
    events.topology_dirty = true;
}
