//! Output geometry, external-texture staging, raster authorization, and presentation.

use super::*;

impl FlutterRuntime {
    /// Installs new logical geometry while retaining the engine, EGL contexts
    /// and native output pools. This path is valid only when connector IDs and
    /// native target extents are unchanged, as is the case for compositor-side
    /// rotation.
    pub fn reconfigure_output_geometry(
        &mut self,
        snapshot: &TopologySnapshot,
        atlas: &AtlasPlan,
        transition: OutputGeometryTransition,
    ) -> Result<(), Box<dyn Error>> {
        let plans = atlas
            .render_outputs(snapshot)
            .ok_or("Flutter render outputs do not match the updated topology")?;
        if plans.len() != self.render_outputs.len() {
            return Err("transform-only topology changed the physical output set".into());
        }

        let mut ffi_outputs = Vec::with_capacity(plans.len());
        let mut runtime_outputs = Vec::with_capacity(plans.len());
        for plan in plans {
            let resident = self
                .render_outputs
                .iter()
                .find(|output| output.output_id == plan.output_id)
                .ok_or("updated topology has no resident Flutter output")?;
            let atlas_output = atlas
                .outputs
                .iter()
                .find(|output| output.id == plan.output_id)
                .ok_or("updated Flutter output is absent from its atlas")?;
            let snapshot_output = snapshot
                .outputs
                .iter()
                .find(|output| output.id == plan.output_id)
                .ok_or("updated Flutter output is absent from its topology")?;
            if resident.render_view_id != plan.render_view_id
                || resident.target_size != plan.target_size
            {
                return Err("updated topology changed a resident physical render target".into());
            }
            ffi_outputs.push(RenderOutput {
                render_view_id: plan.render_view_id.get(),
                // Pool identity is structural. A logical projection update
                // must continue to match frames to the resident pool.
                configuration_generation: resident.configuration_generation,
                source_physical_x: f64::from(plan.source_rect.x),
                source_physical_y: f64::from(plan.source_rect.y),
                source_physical_width: f64::from(plan.source_rect.width),
                source_physical_height: f64::from(plan.source_rect.height),
                target_width: plan.target_size.width as usize,
                target_height: plan.target_size.height as usize,
                scale_120: plan.scale_120,
                source_to_target_transform: RenderOutputTransform {
                    scale_x: plan.source_to_target_transform.scale_x,
                    skew_x: plan.source_to_target_transform.skew_x,
                    translate_x: plan.source_to_target_transform.translate_x,
                    skew_y: plan.source_to_target_transform.skew_y,
                    scale_y: plan.source_to_target_transform.scale_y,
                    translate_y: plan.source_to_target_transform.translate_y,
                },
            });
            runtime_outputs.push(RuntimeRenderOutput {
                output_id: plan.output_id,
                render_view_id: plan.render_view_id,
                configuration_generation: resident.configuration_generation,
                target_size: resident.target_size,
                transform: snapshot_output.transform,
                logical_x: atlas_output.logical_rect.x - atlas.logical_origin.0,
                logical_y: atlas_output.logical_rect.y - atlas.logical_origin.1,
                logical_width: atlas_output.logical_rect.width,
                logical_height: atlas_output.logical_rect.height,
            });
        }

        if self.host.is_none() {
            return Err("Flutter runtime is shutting down".into());
        }
        let turns = match transition {
            OutputGeometryTransition::AnimatedRotation => runtime_outputs
                .iter()
                .filter_map(|output| {
                    let previous = self
                        .render_outputs
                        .iter()
                        .find(|previous| previous.output_id == output.output_id)?;
                    let delta = shortest_rotation_delta(previous.transform, output.transform);
                    (delta != 0).then_some((output.render_view_id.get(), delta))
                })
                .collect::<Vec<_>>(),
            OutputGeometryTransition::Immediate => Vec::new(),
        };
        if !turns.is_empty() {
            // Before the engine can draw the new geometry: the outputs keep
            // showing their last frame until the shell and the windows drew
            // at the new size, then turn it out.
            self.handler.begin_output_rotation(&turns);
            self.output_rotation = Some(Instant::now());
            denial_stagecraft::plane_candidates::block(
                denial_stagecraft::plane_candidates::Block::Rotation,
                true,
            );
        } else if transition == OutputGeometryTransition::Immediate {
            self.end_output_rotation();
        }
        let installed = match self.host.as_ref() {
            Some(host) => host
                .engine()
                .set_render_outputs_reusing(&ffi_outputs, &mut self.render_output_ffi_scratch)
                .map_err(Into::into),
            None => Err("Flutter runtime is shutting down".into()),
        }
        .and_then(|()| self.publish_output_geometry(snapshot, atlas, ffi_outputs, runtime_outputs));
        if installed.is_err() {
            self.end_output_rotation();
        }
        installed
    }

    pub(super) fn publish_output_geometry(
        &mut self,
        snapshot: &TopologySnapshot,
        atlas: &AtlasPlan,
        ffi_outputs: Vec<RenderOutput>,
        runtime_outputs: Vec<RuntimeRenderOutput>,
    ) -> Result<(), Box<dyn Error>> {
        let host = self
            .host
            .as_ref()
            .ok_or("Flutter runtime is shutting down")?;
        let device_pixel_ratio = f64::from(atlas.engine_scale_120) / f64::from(SCALE_BASE);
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
        self.device_pixel_ratio = device_pixel_ratio;
        let layout_update = self.wire.update_topology(snapshot, atlas)?;
        host.engine()
            .send_platform_message(wire::TO_FLUTTER_CHANNEL, layout_update)?;

        self.render_output_configuration = ffi_outputs;
        self.render_outputs = runtime_outputs;
        self.invalidate_retained_scenes();
        self.cursor_scene.bump_sync_revision();
        self.texture_output_membership.clear();
        self.reinstall_cursor_texture_membership();
        for output in &self.render_outputs {
            self.pending_output_updates
                .entry(output.output_id)
                .or_default()
                .extend(self.scene_texture_ids.iter().copied());
            self.pending_output_updates
                .entry(output.output_id)
                .or_default()
                .extend(self.cursor_texture_ids.iter().copied());
        }
        Ok(())
    }

    /// Whether an output turns: it holds its old frame or draws the turn.
    pub fn output_rotation_animation_active(&self) -> bool {
        self.output_rotation.is_some()
    }

    /// Whether Flutter needs the next output tick: it awaits a vsync, staged
    /// texture damage, or an output rotation frame.
    pub fn wants_output_ticks(&self) -> bool {
        self.handler.has_pending_vsync()
            || self.has_output_updates()
            || self.output_rotation_animation_active()
    }

    /// Moves an output rotation on: the outputs that hold their old frame
    /// turn once each drew it for two frames and no window on screen is
    /// still drawing its new size (`windows_resizing`), or after
    /// `ROTATION_HOLD_LIMIT`; the rotation ends once every output turned.
    /// Its frames are drawn on the raster thread (`FlutterGlHandler`).
    pub fn advance_output_rotation_animation(
        &mut self,
        now: Instant,
        windows_resizing: impl FnOnce() -> bool,
    ) -> Result<OutputRotationAdvance, Box<dyn Error>> {
        let Some(began) = self.output_rotation else {
            return Ok(OutputRotationAdvance::default());
        };
        let progress = self.handler.output_rotation_progress();
        let elapsed = now.saturating_duration_since(began);
        if progress.finished || elapsed >= ROTATION_LIMIT {
            if !progress.finished {
                warn!(
                    ?elapsed,
                    "output rotation did not finish; showing the outputs as they are"
                );
            } else {
                info!(?elapsed, "output rotation finished");
            }
            self.end_output_rotation();
        } else if progress.holding
            && (elapsed >= ROTATION_HOLD_LIMIT || (progress.held && !windows_resizing()))
        {
            debug!(?elapsed, "output rotation turns");
            self.handler.release_output_rotation();
        }
        Ok(OutputRotationAdvance { advanced: true })
    }

    /// Ends an output rotation, if one runs: the outputs show their frames
    /// as they are.
    pub(super) fn end_output_rotation(&mut self) {
        if self.output_rotation.take().is_some() {
            self.handler.end_output_rotation();
            self.invalidate_retained_scenes();
            denial_stagecraft::plane_candidates::block(
                denial_stagecraft::plane_candidates::Block::Rotation,
                false,
            );
        }
    }

    pub fn publish_output(&self, output: &ReadyOutputFrame) -> Result<(), Box<dyn Error>> {
        self.handler.publish_output(output).map_err(Into::into)
    }

    pub fn release_output(&self, output: OutputId, index: usize) -> Result<(), Box<dyn Error>> {
        self.handler
            .release_output(output, index)
            .map_err(Into::into)
    }

    pub(crate) fn retain_output(
        &self,
        output: OutputId,
        index: usize,
    ) -> Result<OutputBufferLease, Box<dyn Error>> {
        self.handler.retain_output(output, index)?;
        Ok(OutputBufferLease {
            handler: Arc::clone(&self.handler),
            output,
            index,
        })
    }

    /// Whether the engine reports where the shell scene changed.
    pub fn reports_scene_changes(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(|host| host.engine().reports_scene_changes())
    }

    /// Hands over each output drawn by the rasterizer, whether its shell scene
    /// changed (not only client buffers), and when.
    pub fn take_scene_changes(&mut self, mut draw: impl FnMut(OutputId, bool, Instant)) {
        self.handler
            .take_scene_changes(&mut self.scene_change_scratch);
        for (view_id, changed, at) in self.scene_change_scratch.drain(..) {
            if let Some(output) = self
                .render_outputs
                .iter()
                .find(|output| output.render_view_id.get() == view_id)
            {
                draw(output.output_id, changed, at);
            }
        }
    }

    pub(super) fn note_shell_hint_output(&mut self, output: OutputId) {
        if self
            .render_outputs
            .iter()
            .any(|candidate| candidate.output_id == output)
        {
            self.pending_shell_hint = Some((output, Instant::now()));
        }
    }

    pub(super) fn note_shell_hint_monitor(&mut self, monitor_id: Option<i64>) {
        if let Some(output) = monitor_id
            .and_then(|id| u64::try_from(id).ok())
            .map(OutputId)
        {
            self.note_shell_hint_output(output);
        }
    }

    pub(super) fn note_shell_hint_physical_point(&mut self, x: f64, y: f64) {
        let scale = self.device_pixel_ratio.max(1e-6);
        let logical_x = x / scale;
        let logical_y = y / scale;
        let output = self
            .render_outputs
            .iter()
            .find(|output| output.contains(logical_x, logical_y))
            .or_else(|| {
                self.render_outputs
                    .iter()
                    .find(|output| output.contains_inclusive(logical_x, logical_y))
            })
            .map(|output| output.output_id);
        if let Some(output) = output {
            self.pending_shell_hint = Some((output, Instant::now()));
        }
    }

    pub fn take_shell_hint(&mut self) -> Option<(OutputId, Instant)> {
        self.pending_shell_hint.take()
    }

    pub fn has_output_updates(&self) -> bool {
        !self.pending_output_updates.is_empty() || self.handler.has_sampled_queued_textures()
    }

    pub fn take_output_updates(&mut self) -> BTreeMap<OutputId, BTreeSet<i64>> {
        self.stage_sampled_queued_textures();
        mem::take(&mut self.pending_output_updates)
    }

    fn stage_sampled_queued_textures(&mut self) {
        self.changed_texture_scratch.clear();
        self.handler
            .take_sampled_queued_textures(&mut self.changed_texture_scratch);
        if !self.changed_texture_scratch.is_empty() {
            self.stage_changed_textures();
        }
    }

    pub fn recycle_output_updates(&mut self, mut updates: BTreeMap<OutputId, BTreeSet<i64>>) {
        for textures in updates.values_mut() {
            textures.clear();
        }
        updates.clear();
        debug_assert!(self.pending_output_updates.is_empty());
        self.pending_output_updates = updates;
    }

    pub(super) fn rebuild_texture_output_membership(
        &mut self,
        windows: &[wire::WindowDescription],
    ) {
        self.texture_output_membership.clear();
        for window in windows {
            let Some(outputs) = TextureOutputMembership::from_outputs(
                self.render_outputs
                    .iter()
                    .filter(|output| {
                        output.intersects(
                            window.geometry_x,
                            window.geometry_y,
                            window.geometry_width,
                            window.geometry_height,
                        )
                    })
                    .map(|output| output.output_id),
            ) else {
                continue;
            };
            let mut remember = |texture_id: u64| {
                if let Ok(texture_id) = i64::try_from(texture_id)
                    && texture_id > 0
                {
                    self.texture_output_membership
                        .insert(texture_id, outputs.clone());
                }
            };
            remember(window.texture_id);
            if let Some(client) = window.client_texture {
                remember(client.texture_id);
            }
            for surface in &window.surfaces {
                remember(surface.texture_id);
            }
        }
    }

    pub(super) fn stage_changed_textures(&mut self) {
        self.handler
            .expand_native_texture_changes(&mut self.changed_texture_scratch);
        for texture_id in self.changed_texture_scratch.drain(..) {
            if let Some(outputs) = self.texture_output_membership.get(&texture_id) {
                for output in outputs.outputs() {
                    self.pending_output_updates
                        .entry(*output)
                        .or_default()
                        .insert(texture_id);
                }
            } else {
                for output in &self.render_outputs {
                    self.pending_output_updates
                        .entry(output.output_id)
                        .or_default()
                        .insert(texture_id);
                }
            }
        }
    }

    pub fn with_frame_readiness<T>(
        &self,
        action: impl FnOnce(PendingFrame, &mut dyn FnMut(OutputId) -> bool) -> T,
    ) -> T {
        // Completion-aware engines acknowledge the actual work, including a
        // framework frame with no raster task. Only the pinned legacy engine
        // needs the old expiry fallback during isolated engine validation.
        let pending = PendingFrame {
            flutter_requested: self.handler.has_pending_vsync(),
        };
        let (result, expired) = self
            .handler
            .with_output_target_availability(Instant::now(), |target_available| {
                action(pending, target_available)
            });
        if expired > 0 {
            debug!(
                expired,
                "released output render authorizations which produced no raster task"
            );
        }
        result
    }

    pub fn output_target_available(&self, output: OutputId) -> bool {
        self.handler.output_target_available(output)
    }

    pub(super) fn collect_external_texture_updates(&mut self) {
        self.handler.advance_all_external_texture_sources(
            self.frame_interval,
            &mut self.pending_frame_texture_ids,
        );
        self.pending_frame_texture_ids.sort_unstable();
        self.pending_frame_texture_ids.dedup();
    }

    pub(super) fn publish_external_texture_transaction(&mut self) -> Result<bool, Box<dyn Error>> {
        if self.pending_frame_texture_ids.is_empty() {
            return Ok(false);
        }
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        engine.schedule_frame_for_external_textures(&self.pending_frame_texture_ids)?;
        self.pending_frame_texture_ids.clear();
        Ok(true)
    }

    /// Execute exactly the output work authorized by the display clocks.
    /// Callers must populate `request.cursor` for each request.
    pub fn render_authorized_outputs(
        &mut self,
        requests: &mut [OutputFrameRequest],
        texture_ids: impl IntoIterator<Item = i64>,
        flutter_output: Option<OutputId>,
    ) -> Result<FrameAction, Box<dyn Error>> {
        if !self.kms_frame_clock_enabled {
            return Err("the KMS Flutter frame clock is not enabled".into());
        }
        if requests.is_empty() {
            return Ok(FrameAction::Skip);
        }

        let lock_frame_token = self
            .lock_frame_gate
            .render_token(self.authentication.locked_epoch());
        for request in requests.iter_mut() {
            request.fingerprint_epoch = self.fingerprint_scene.render_epoch(request.tick.output);
            request.must_present |= request.fingerprint_epoch != 0 || lock_frame_token != 0;
        }
        let completion_id = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine()
            .supports_render_completion()
            .then(output_pipeline::next_render_request_id);
        self.handler.authorize_outputs(
            requests,
            &mut self.render_view_scratch,
            lock_frame_token,
            completion_id,
        );
        if self.render_view_scratch.is_empty() {
            return Ok(FrameAction::Skip);
        }

        let flutter_tick = flutter_output.and_then(|output_id| {
            let render_view_id = self
                .render_outputs
                .iter()
                .find(|output| output.output_id == output_id)?
                .render_view_id
                .get();
            self.render_view_scratch
                .contains(&render_view_id)
                .then(|| {
                    requests
                        .iter()
                        .find(|request| request.tick.output == output_id)
                        .map(|request| request.tick)
                })
                .flatten()
        });
        self.render_texture_scratch.clear();
        self.render_texture_scratch.extend(texture_ids);
        self.render_texture_scratch.sort_unstable();
        self.render_texture_scratch.dedup();
        self.changed_texture_scratch.clear();
        let output_interval = requests
            .iter()
            .map(|request| request.tick.nominal_interval)
            .min()
            .unwrap_or(self.frame_interval);
        self.handler.advance_external_texture_sources(
            &self.render_texture_scratch,
            output_interval,
            &mut self.changed_texture_scratch,
        );
        self.stage_changed_textures();

        let selected_tick = flutter_tick.unwrap_or_else(|| {
            requests
                .iter()
                .filter(|request| {
                    self.render_outputs
                        .iter()
                        .find(|output| output.output_id == request.tick.output)
                        .is_some_and(|output| {
                            self.render_view_scratch
                                .contains(&output.render_view_id.get())
                        })
                })
                .min_by_key(|request| request.tick.presentation_target)
                .map(|request| request.tick)
                .expect("an authorized render view has an output-timeline request")
        });

        let baton = if flutter_tick.is_some() {
            let (baton, _) = self.handler.take_next_vsync();
            let Some(baton) = baton else {
                self.handler
                    .cancel_output_authorizations(&self.render_view_scratch);
                return Err("a KMS-authorized Flutter frame has no AwaitVSync baton".into());
            };
            Some(baton)
        } else {
            None
        };

        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let now_nanos = engine.current_time_nanos();
        let observation_delay =
            Instant::now().saturating_duration_since(selected_tick.render_deadline);
        if let Some(audit) = &self.handler.render_audit {
            lock(audit).record_render_authorization(observation_delay);
        }
        let target_after_deadline = selected_tick
            .presentation_target
            .saturating_duration_since(selected_tick.render_deadline);
        let (mut frame_start_nanos, mut frame_target_nanos) =
            timeline_vsync_timestamps(now_nanos, observation_delay, target_after_deadline);
        if flutter_tick.is_some() {
            // Alternating between mixed-refresh outputs (e.g. 60 Hz then 240 Hz)
            // can produce a nearer physical target than the previous Dart frame.
            // Keep Dart's vsync target timestamp strictly monotonic.
            frame_target_nanos =
                frame_target_nanos.max(self.last_vsync_target_nanos.saturating_add(1));
            // When adaptive late-phase tick scheduling shifts `render_deadline`
            // closer to `presentation_target`, keep Flutter's `frame_start`
            // anchored one uniform refresh period before `frame_target` so Dart
            // AnimationController timestamps stay jitter-free at the panel's
            // cadence while touch/pointer events are sampled later.
            if selected_tick.effective_interval > target_after_deadline {
                let period_nanos = u64::try_from(selected_tick.effective_interval.as_nanos())
                    .unwrap_or(u64::MAX);
                frame_start_nanos = frame_target_nanos
                    .saturating_sub(period_nanos)
                    .min(now_nanos);
            }
        }

        // The engine damages a marked texture only where its client did.
        let mut texture_damage = self
            .handler
            .take_external_texture_damage(&self.render_texture_scratch);
        let cursor_placement = self.cursor_scene.scene_placement();
        let cursor_snapshot = cursor_placement.and_then(|_| {
            let refresh = self
                .render_texture_scratch
                .iter()
                .any(|id| self.cursor_texture_ids.contains(id) || *id == cursor_scene::ARTWORK);
            self.handler.cursor_inputs(refresh)
        });
        let cursor_update = self
            .cursor_scene
            .last_update
            .filter(|_| self.render_texture_scratch.contains(&cursor_scene::TEXTURE));
        if self.render_texture_scratch.contains(&cursor_scene::TEXTURE) {
            let outputs = self
                .render_outputs
                .iter()
                .filter(|o| self.render_view_scratch.contains(&o.render_view_id.get()))
                .map(|o| o.output_id);
            let rects = self.cursor_scene.damage(outputs);
            texture_damage.retain(|(id, _)| *id != cursor_scene::TEXTURE);
            texture_damage.push((cursor_scene::TEXTURE, rects));
            self.cursor_scene.audit_render(flutter_tick.is_some());
        }
        if !texture_damage.is_empty() {
            let damage = texture_damage
                .iter()
                .map(|(texture_id, rects)| denial_flutter_engine::TextureDamage {
                    texture_id: *texture_id,
                    rects,
                })
                .collect::<Vec<_>>();
            if let Err(error) = engine.set_texture_damage(&damage) {
                tracing::warn!(?error, "could not pass texture damage to Flutter");
            }
        }

        let render_result = if let Some(completion_id) = completion_id {
            let handler = self.handler.clone();
            let begin_handler = self.handler.clone();
            engine.render_outputs_with_completion(
                &self.render_view_scratch,
                &self.render_texture_scratch,
                flutter_tick.is_some(),
                frame_start_nanos,
                frame_target_nanos,
                completion_id,
                move |id| {
                    begin_handler.place_cursor(
                        cursor_placement,
                        cursor_snapshot.clone(),
                        cursor_update,
                    );
                    begin_handler.begin_output_authorization(id);
                },
                move |id| handler.complete_output_authorization(id),
            )
        } else {
            self.handler
                .place_cursor(cursor_placement, cursor_snapshot, cursor_update);
            engine.render_outputs(
                &self.render_view_scratch,
                &self.render_texture_scratch,
                flutter_tick.is_some(),
                frame_start_nanos,
                frame_target_nanos,
            )
        };
        if let Err(error) = render_result {
            if let Some(baton) = baton {
                self.handler.restore_vsync(baton);
            }
            self.handler
                .cancel_output_authorizations(&self.render_view_scratch);
            return Err(error.into());
        }

        if let Some(baton) = baton {
            if let Err(error) = engine.on_vsync(baton, frame_start_nanos, frame_target_nanos) {
                self.handler.restore_vsync(baton);
                self.handler
                    .cancel_output_authorizations(&self.render_view_scratch);
                return Err(error.into());
            }
            self.last_vsync_target_nanos = frame_target_nanos;
        }
        Ok(FrameAction::Render {
            flutter_output: flutter_tick.map(|tick| tick.output),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_membership_keeps_common_cases_inline() {
        let one = TextureOutputMembership::from_outputs([OutputId(1)].into_iter()).unwrap();
        let two =
            TextureOutputMembership::from_outputs([OutputId(1), OutputId(2)].into_iter()).unwrap();
        let many = TextureOutputMembership::from_outputs(
            [OutputId(1), OutputId(2), OutputId(3)].into_iter(),
        )
        .unwrap();

        assert!(matches!(one, TextureOutputMembership::One(_)));
        assert!(matches!(two, TextureOutputMembership::Two(_)));
        assert!(matches!(&many, TextureOutputMembership::Many(_)));
        assert_eq!(many.outputs(), [OutputId(1), OutputId(2), OutputId(3)]);
        assert!(TextureOutputMembership::from_outputs(std::iter::empty()).is_none());
    }
}
