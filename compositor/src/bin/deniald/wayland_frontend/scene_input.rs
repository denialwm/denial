//! Published input scene, pointer projection, callbacks, and popup constraints.

use super::*;

/// The output after (or before) `current`, ordered by left edge and then by
/// top edge, wrapping around. Without a current output, the first (or last).
/// None with fewer than two outputs.
pub(super) fn adjacent_output(
    outputs: &[(OutputId, Rectangle<i32, Logical>)],
    current: Option<OutputId>,
    forward: bool,
) -> Option<(OutputId, Rectangle<i32, Logical>)> {
    if outputs.len() < 2 {
        return None;
    }
    let mut ordered = outputs.to_vec();
    ordered.sort_by_key(|(id, area)| (area.loc.x, area.loc.y, id.0));
    let count = ordered.len();
    let position = current.and_then(|current| ordered.iter().position(|(id, _)| *id == current));
    let index = match position {
        Some(index) if forward => (index + 1) % count,
        Some(index) => (index + count - 1) % count,
        None if forward => 0,
        None => count - 1,
    };
    Some(ordered[index])
}

pub(super) fn constrain_pointer_to_outputs(
    position: Point<f64, Logical>,
    outputs: impl IntoIterator<Item = Rectangle<i32, Logical>>,
) -> Option<Point<f64, Logical>> {
    let mut closest = None;
    for output in outputs {
        if output.size.w <= 0 || output.size.h <= 0 {
            continue;
        }

        let left = f64::from(output.loc.x);
        let top = f64::from(output.loc.y);
        let right = left + f64::from(output.size.w);
        let bottom = top + f64::from(output.size.h);
        if position.x >= left && position.x < right && position.y >= top && position.y < bottom {
            return Some(position);
        }

        // Logical output rectangles are half-open. Use the immediately
        // preceding representable coordinate at their far edges so the
        // projection remains inside the chosen output without sacrificing
        // subpixel motion across an adjoining output boundary.
        let projected = Point::from((
            position.x.clamp(left, right.next_down()),
            position.y.clamp(top, bottom.next_down()),
        ));
        let dx = position.x - projected.x;
        let dy = position.y - projected.y;
        let distance_squared = dx.mul_add(dx, dy * dy);
        if closest
            .as_ref()
            .is_none_or(|(best_distance, _)| distance_squared < *best_distance)
        {
            closest = Some((distance_squared, projected));
        }
    }
    closest.map(|(_, position)| position)
}

impl WaylandFrontend {
    pub(super) fn queue_cursor_state_for_flutter_generation(&mut self) {
        self.pending_drag_icon = true;
        self.published_cursor_state = None;
        if !self.pointer_cursor_visible {
            self.pending_cursor_state = Some(CursorPublication::Hidden);
            self.pending_cursor_position = None;
            return;
        }
        match self.routed_pointer_target {
            RoutedPointerTarget::Flutter => {
                self.pending_cursor_state = None;
                self.pending_cursor_position = Some(self.flutter_scene_pointer_position());
                self.pending_cursor_state = Some(CursorPublication::Named("default"));
            }
            RoutedPointerTarget::Client(_) => {
                self.pending_cursor_state = Some(self.resolved_client_cursor_publication());
                self.pending_cursor_position = Some(self.flutter_scene_pointer_position());
            }
        }
    }

    pub(crate) fn reset_flutter_input_generation(&mut self) -> bool {
        // The replacement engine has not observed the old generation's
        // layout, pressed keys, or active touch sequences. Forget them so a
        // later release/up cannot be delivered to the new engine without its
        // matching press/down. Client captures and routes remain untouched.
        self.input_layout = None;
        // The frame is the replacement's to declare; it is settled once the
        // replacement is up, so windows are not laid out twice in between.
        self.shell_frames_declared = false;
        let released_shell_focus = self.text_input.shell_captures_keyboard();
        self.text_input.set_shell_capture(false);
        self.text_input.retire_flutter_generation();
        self.synchronize_input_method();
        self.clear_visible_windows();
        self.input_visibility_known = false;
        self.invalidate_idle_inhibition();
        self.client_input_route_cache = None;
        self.flutter_touch_slots.clear();
        self.flutter_observed_touch_slots.clear();
        self.flutter_touch_press = None;
        // Cursor publication belongs to the Flutter engine generation too.
        // Replay native client state to the replacement renderer, while a
        // Flutter-owned route will select its shape after the fresh Add/Hover.
        self.queue_cursor_state_for_flutter_generation();
        input::retire_flutter_generation_keys(
            &mut self.flutter_keyboard_keys,
            &mut self.retired_keyboard_keys,
        );
        released_shell_focus
    }

    /// The outputs the pointer can reach: every output but a phone used as
    /// an input deck, and while there is one, only those that are on.
    fn pointer_outputs(&self) -> impl Iterator<Item = &WaylandOutput> {
        self.outputs.iter().filter(|output| {
            self.input_deck_output != Some(output.id)
                && (self.input_deck_output.is_none() || output.powered)
        })
    }

    /// The monitor after (or before) the one under the pointer, as
    /// [`adjacent_output`] orders them, with the middle of its area. None
    /// with fewer than two monitors.
    pub(super) fn adjacent_pointer_output(
        &self,
        forward: bool,
    ) -> Option<(OutputId, Point<f64, Logical>)> {
        let outputs = self
            .pointer_outputs()
            .map(|output| (output.id, output.logical_geometry))
            .collect::<Vec<_>>();
        let (id, area) = adjacent_output(&outputs, self.pointer_output_id(), forward)?;
        let middle = Point::from((
            f64::from(area.loc.x) + f64::from(area.size.w) / 2.0,
            f64::from(area.loc.y) + f64::from(area.size.h) / 2.0,
        ));
        Some((id, middle))
    }

    pub(super) fn clamp_pointer(&self, position: Point<f64, Logical>) -> Point<f64, Logical> {
        if let Some(position) = constrain_pointer_to_outputs(
            position,
            self.pointer_outputs().map(|output| output.logical_geometry),
        ) {
            return position;
        }

        // A live topology always has an output, but retain the bounding-box
        // fallback for defensive behavior during incomplete initialization.
        let right = f64::from(self.desktop_bounds.loc.x + self.desktop_bounds.size.w - 1);
        let bottom = f64::from(self.desktop_bounds.loc.y + self.desktop_bounds.size.h - 1);
        Point::from((
            position
                .x
                .clamp(f64::from(self.desktop_bounds.loc.x), right),
            position
                .y
                .clamp(f64::from(self.desktop_bounds.loc.y), bottom),
        ))
    }

    /// Projects the compositor-owned logical pointer into Flutter's physical
    /// atlas pixels, as required by `FlutterPointerEvent`.
    pub(crate) fn flutter_pointer_position_physical(&self) -> (f64, f64) {
        (
            (self.pointer_location.x - self.atlas_origin.x) * self.atlas_scale,
            (self.pointer_location.y - self.atlas_origin.y) * self.atlas_scale,
        )
    }

    /// Projects the compositor-owned pointer into Flutter framework logical
    /// coordinates. Structured messages consumed directly by Dart do not pass
    /// through Flutter's physical-to-logical pointer-event conversion.
    pub(super) fn flutter_scene_pointer_position(&self) -> (f64, f64) {
        (
            self.pointer_location.x - self.atlas_origin.x,
            self.pointer_location.y - self.atlas_origin.y,
        )
    }

    /// Output currently under the compositor pointer, if any.
    pub(crate) fn pointer_output_id(&self) -> Option<OutputId> {
        self.output_id_at(self.pointer_location)
    }

    pub(super) fn control_output_under_pointer(&self) -> Option<(&str, i64)> {
        let pointer = Point::from((
            self.pointer_location.x.floor() as i32,
            self.pointer_location.y.floor() as i32,
        ));
        self.outputs.iter().find_map(|entry| {
            if !entry.logical_geometry.contains(pointer) {
                return None;
            }
            Some((entry.connector.as_str(), i64::try_from(entry.id.0).ok()?))
        })
    }

    pub fn sampled_frame_presented(
        &mut self,
        presented: crate::PresentedOutput,
        sampled: &[crate::surface_feedback::SurfaceFeedback],
    ) -> bool {
        let Some(entry) = self.outputs.iter().find(|entry| entry.id == presented.id) else {
            return false;
        };
        self.presentation.presented_sampled(
            &entry.output,
            sampled,
            presented.edge,
            Instant::now().saturating_duration_since(presented.observed_at),
            presented.sequence,
        )
    }

    pub fn outputs_presented(
        &mut self,
        outputs: &[crate::PresentedOutput],
    ) -> Result<(), Box<dyn Error>> {
        if outputs.is_empty() {
            return Ok(());
        }
        for presented_output in outputs.iter().copied() {
            self.frame_timeline
                .presented(presented_output.id, presented_output.logical_sequence);
        }
        Ok(())
    }

    /// Whether an output tick would deliver anything to clients: a frame
    /// callback, a grant to an armed frame timeline, or a screencopy.
    pub fn wants_frame_ticks(&self) -> bool {
        !self.pending_frame_callback_windows.is_empty()
            || !self.pending_layer_frame_callback_roots.is_empty()
            || self.parked_wallpaper_shown()
            || !self.pending_cursor_frame_callback_roots.is_empty()
            || !self.pending_drag_frame_callback_roots.is_empty()
            || !self.pending_input_method_frame_callbacks.is_empty()
            || self
                .widgets
                .has_live_frame_callbacks(&self.pending_widget_frame_callback_roots)
            || self.frame_timeline.has_active_subscription()
            || self.has_pending_screencopies()
    }

    /// The surface tree of a parked wallpaper is shown again, and no app
    /// pauses it.
    fn parked_wallpaper_shown(&self) -> bool {
        if self.parked_wallpaper_frame_roots.is_empty() {
            return false;
        }
        let key = (
            crate::client_visibility::generation(),
            self.settings.revision(),
            self.output_window_membership.generation(),
            self.parked_wallpaper_frame_roots.generation(),
        );
        if let Some((cached_key, shown)) = self.parked_wallpaper_shown_cache.get()
            && cached_key == key
        {
            return shown;
        }
        let shown = crate::client_visibility::with_views(|views| {
            parked_wallpaper_shown_in(
                &views,
                &self.outputs,
                &self.parked_wallpaper_frame_roots,
                &self.surfaces,
                self.settings.pause_wallpaper_under_apps(),
                &self.output_window_membership,
            )
        });
        self.parked_wallpaper_shown_cache.set(Some((key, shown)));
        shown
    }

    fn parked_wallpaper_shown_with_views(
        &self,
        views: &crate::client_visibility::Views<'_>,
        pause_wallpaper_under_apps: bool,
    ) -> bool {
        if self.parked_wallpaper_frame_roots.is_empty() {
            return false;
        }
        let key = (
            crate::client_visibility::generation(),
            self.settings.revision(),
            self.output_window_membership.generation(),
            self.parked_wallpaper_frame_roots.generation(),
        );
        if let Some((cached_key, shown)) = self.parked_wallpaper_shown_cache.get()
            && cached_key == key
        {
            return shown;
        }
        let shown = parked_wallpaper_shown_in(
            views,
            &self.outputs,
            &self.parked_wallpaper_frame_roots,
            &self.surfaces,
            pause_wallpaper_under_apps,
            &self.output_window_membership,
        );
        self.parked_wallpaper_shown_cache.set(Some((key, shown)));
        shown
    }

    fn record_next_output_tick(&mut self, tick: FrameTick) {
        let next = (tick.output, tick.presentation_target, tick.nominal_interval);
        match self
            .next_output_ticks
            .iter_mut()
            .find(|(output, ..)| *output == tick.output)
        {
            Some(entry) => *entry = next,
            None => self.next_output_ticks.push(next),
        }
    }

    /// When the buffer `surface` commits now must be ready: the next tick of
    /// the output it is shown on, where the frame scheduler takes it. `None`
    /// for a surface on no ticking output.
    pub(super) fn client_buffer_deadline(&self, surface: &WlSurface) -> Option<Instant> {
        let output = self.surface_output_id(surface)?;
        let &(_, tick, period) = self
            .next_output_ticks
            .iter()
            .find(|(each, ..)| *each == output)?;
        let now = Instant::now();
        if tick > now {
            return Some(tick);
        }
        // The tick is due and not yet taken, or the output idled: the buffer
        // goes into the first tick still ahead on the same phase.
        let period = period.as_nanos().max(1);
        let late = now.duration_since(tick).as_nanos();
        let ahead = (late / period + 1) * period;
        Some(tick + Duration::from_nanos(ahead as u64))
    }

    pub fn frame_tick(
        &mut self,
        tick: FrameTick,
        direct_lead: Option<std::time::Duration>,
        unused: bool,
    ) -> Result<(), Box<dyn Error>> {
        self.record_next_output_tick(tick);
        let callback_time = self.presentation.timeline_time(tick.render_deadline);
        let mut sent = self.publish_frame_grant(tick, direct_lead, unused);
        let callback_millis = callback_time.as_millis() as u32;
        if !self.pending_frame_callback_windows.is_empty()
            || !self.parked_wallpaper_frame_roots.is_empty()
            || !self.pending_layer_frame_callback_roots.is_empty()
        {
            let pause_wallpaper_under_apps = self.settings.pause_wallpaper_under_apps();
            let off_workspace_hz = self.settings.off_workspace_frame_rate();
            crate::client_visibility::with_views(|views| {
                if !self.pending_frame_callback_windows.is_empty() {
                    for window in self.output_window_membership.windows(tick.output) {
                        let Some(root) = window.wl_surface() else {
                            continue;
                        };
                        let root_id = root.id();
                        if !self.pending_frame_callback_windows.contains(&root_id) {
                            continue;
                        }
                        // A window the composer hides whole gets one callback a
                        // second; a window on an inactive workspace gets the
                        // configured off-workspace cadence until Overview
                        // (Super+A) or a workspace switch shows it again.
                        let resize_wake = self.resize_wake_active(&root_id);
                        let occluded = !resize_wake
                            && surfaces_hidden_in(&views, &self.surfaces, |each| {
                                window.with_surfaces(|surface, _| each(surface))
                            });
                        let inactive_workspace = self.window_on_inactive_workspace(window);
                        let shown_in_shell = self.input_visibility_known
                            && self
                                .surfaces
                                .stable_id(&root_id)
                                .is_some_and(|id| self.window_id_is_visible(id));
                        let shown_on_output = inactive_workspace
                            && !shown_in_shell
                            && surfaces_seen_in(&views, &self.surfaces, |each| {
                                window.with_surfaces(|surface, _| each(surface))
                            });
                        match resolve_window_frame_cadence(
                            resize_wake,
                            occluded,
                            inactive_workspace,
                            shown_in_shell,
                            shown_on_output,
                            off_workspace_hz,
                        ) {
                            WindowFrameCadence::Output => {
                                self.surfaces.clear_hidden_frame(&root_id);
                            }
                            WindowFrameCadence::OnceASecond => {
                                if self.surfaces.hidden_frame_waits(
                                    root_id.clone(),
                                    tick.render_deadline,
                                    HIDDEN_FRAME_INTERVAL,
                                ) {
                                    continue;
                                }
                            }
                            WindowFrameCadence::OffWorkspace(hz) => {
                                if let Some(interval) =
                                    super::super::settings::off_workspace_frame_interval(
                                        Some(hz),
                                        tick.nominal_interval,
                                    )
                                    && self.surfaces.hidden_frame_waits(
                                        root_id.clone(),
                                        tick.render_deadline,
                                        interval,
                                    )
                                {
                                    continue;
                                }
                            }
                        }
                        self.pending_frame_callback_windows.remove(&root_id);
                        sent = sent.saturating_add(presentation::send_window_frame_callbacks(
                            window,
                            callback_time,
                        ));
                    }
                }
                if !self.parked_wallpaper_frame_roots.is_empty()
                    && self.parked_wallpaper_shown_with_views(&views, pause_wallpaper_under_apps)
                {
                    // Checked again below, layer by layer.
                    let parked = self.parked_wallpaper_frame_roots.take();
                    self.pending_layer_frame_callback_roots.extend(parked);
                }
                if !self.pending_layer_frame_callback_roots.is_empty()
                    && let Some(output) = self.outputs.iter().find(|output| output.id == tick.output)
                {
                    let paused = wallpaper_paused_on_in(
                        &views,
                        pause_wallpaper_under_apps,
                        &self.output_window_membership,
                        &self.surfaces,
                        tick.output,
                    );
                    let map = layer_map_for_output(&output.output);
                    for layer in map.layers() {
                        let root = layer.wl_surface();
                        if !self.pending_layer_frame_callback_roots.contains(&root.id()) {
                            continue;
                        }
                        // A wallpaper no output shows waits, without ticks, until
                        // one does: not even a frame a second. So does one an app
                        // pauses.
                        if layer.layer() == WlrLayer::Background
                            && (paused
                                || surfaces_unseen_in(&views, &self.surfaces, |each| {
                                    layer.with_surfaces(|surface, _| each(surface))
                                }))
                        {
                            self.pending_layer_frame_callback_roots.remove(&root.id());
                            self.parked_wallpaper_frame_roots.insert(root.id());
                            continue;
                        }
                        // A wallpaper under a fullscreen window, say.
                        if surfaces_hidden_in(&views, &self.surfaces, |each| {
                            layer.with_surfaces(|surface, _| each(surface))
                        }) && self.surfaces.hidden_frame_waits(
                            root.id(),
                            tick.render_deadline,
                            HIDDEN_FRAME_INTERVAL,
                        ) {
                            continue;
                        }
                        self.pending_layer_frame_callback_roots.remove(&root.id());
                        sent = sent.saturating_add(presentation::send_surface_frame_callbacks(
                            root,
                            callback_millis,
                        ));
                        for (popup, _) in PopupManager::popups_for_surface(root) {
                            sent = sent.saturating_add(presentation::send_surface_frame_callbacks(
                                popup.wl_surface(),
                                callback_millis,
                            ));
                        }
                    }
                }
            });
        }
        if !self.pending_cursor_frame_callback_roots.is_empty()
            && cursor_frame_callback_matches(self.cursor_output, tick.output)
        {
            let pending = std::mem::take(&mut self.pending_cursor_frame_callback_roots);
            for root_id in pending {
                let Some(surface) = self
                    .surfaces
                    .stable_id(&root_id)
                    .and_then(|surface_id| self.surfaces_by_id.get(&surface_id))
                else {
                    continue;
                };
                sent = sent.saturating_add(presentation::send_surface_frame_callbacks(
                    surface,
                    callback_millis,
                ));
            }
        }
        if cursor_frame_callback_matches(self.cursor_output, tick.output) {
            let pending = std::mem::take(&mut self.pending_drag_frame_callback_roots);
            for root_id in pending {
                if let Some(surface) = self
                    .surfaces
                    .stable_id(&root_id)
                    .and_then(|id| self.surfaces_by_id.get(&id))
                {
                    sent = sent.saturating_add(presentation::send_surface_frame_callbacks(
                        surface,
                        callback_millis,
                    ));
                }
            }
        }
        if !self.pending_input_method_frame_callbacks.is_empty() {
            for popup in self.input_method.visible_popups() {
                if self
                    .pending_input_method_frame_callbacks
                    .contains(&popup.surface().id())
                    && self
                        .surface_id(popup.surface())
                        .is_some_and(|surface_id| self.window_id_is_visible(surface_id))
                {
                    self.pending_input_method_frame_callbacks
                        .remove(&popup.surface().id());
                    sent = sent.saturating_add(presentation::send_surface_frame_callbacks(
                        popup.surface(),
                        callback_millis,
                    ));
                }
            }
        }
        if !self.pending_widget_frame_callback_roots.is_empty() {
            let ready_roots: Vec<ObjectId> = self
                .pending_widget_frame_callback_roots
                .iter()
                .filter(|root_id| {
                    if !self.widgets.surface_is_live(root_id) {
                        return false;
                    }
                    let Some(surface) = self
                        .surfaces
                        .stable_id(root_id)
                        .and_then(|id| self.surfaces_by_id.get(&id))
                    else {
                        return false;
                    };
                    self.widget_surface_output_id(surface)
                        .is_none_or(|output_id| output_id == tick.output)
                })
                .cloned()
                .collect();
            for root_id in ready_roots {
                self.pending_widget_frame_callback_roots.remove(&root_id);
                if let Some(surface) = self
                    .surfaces
                    .stable_id(&root_id)
                    .and_then(|id| self.surfaces_by_id.get(&id))
                {
                    sent = sent.saturating_add(presentation::send_surface_frame_callbacks(
                        surface,
                        callback_millis,
                    ));
                }
            }
        }
        if sent == 0 {
            return Ok(());
        }
        self.display_handle.flush_clients()?;
        Ok(())
    }

    pub(super) fn unconstrain_popup(&self, popup: &PopupSurface) {
        let popup_kind = PopupKind::Xdg(popup.clone());
        let Ok(root) = find_popup_root_surface(&popup_kind) else {
            return;
        };
        let Some(window) = self.space.elements().find(|window| {
            window
                .toplevel()
                .is_some_and(|top| top.wl_surface() == &root)
        }) else {
            return;
        };
        let window_geometry = self.space.element_geometry(window).unwrap_or_default();
        // The positioner and the popup offsets are in the client's units.
        let factor = super::app_scale::factor(&root);
        let logical = |point| super::app_scale::scale_point(point, factor);
        let parent_offset = get_popup_toplevel_coords(&popup_kind);
        let positioner = popup.with_pending_state(|state| state.positioner);
        let desired_geometry = positioner.get_geometry();
        let anchor = saturating_point_add(
            window_geometry.loc,
            logical(saturating_point_add(
                saturating_point_add(parent_offset, positioner.anchor_rect.loc),
                Point::from((
                    positioner.anchor_rect.size.w / 2,
                    positioner.anchor_rect.size.h / 2,
                )),
            )),
        );
        let desired_global = Rectangle::new(
            saturating_point_add(
                window_geometry.loc,
                logical(saturating_point_add(parent_offset, desired_geometry.loc)),
            ),
            super::app_scale::scale_size(desired_geometry.size, factor),
        );
        let output_geometry = choose_popup_output(
            self.outputs
                .iter()
                .filter_map(|entry| self.space.output_geometry(&entry.output)),
            anchor,
            desired_global,
        );
        let Some(output_geometry) = output_geometry else {
            return;
        };
        let mut target = output_geometry;
        if let Some(mobile) = self.mobile_window_geometry(window) {
            target = mobile;
        }
        let target = Rectangle::new(
            saturating_point_sub(
                super::app_scale::scale_point(
                    saturating_point_sub(target.loc, window_geometry.loc),
                    factor.recip(),
                ),
                parent_offset,
            ),
            super::app_scale::scale_size(target.size, factor.recip()),
        );
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

fn surfaces_unseen_in(
    views: &crate::client_visibility::Views<'_>,
    surfaces_table: &SurfaceTable,
    surfaces: impl FnOnce(&mut dyn FnMut(&WlSurface)),
) -> bool {
    views.unseen_by(|each| {
        surfaces(&mut |surface| {
            if let Some(id) = surfaces_table.stable_id(&surface.id()) {
                each(id as i64);
            }
        });
    })
}

fn surfaces_seen_in(
    views: &crate::client_visibility::Views<'_>,
    surfaces_table: &SurfaceTable,
    surfaces: impl FnOnce(&mut dyn FnMut(&WlSurface)),
) -> bool {
    views.seen_by(|each| {
        surfaces(&mut |surface| {
            if let Some(id) = surfaces_table.stable_id(&surface.id()) {
                each(id as i64);
            }
        });
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowFrameCadence {
    /// Every tick of the output it is on.
    Output,
    /// On an inactive workspace and not shown in workspace overview/preview:
    /// capped at the configured rate in Hz.
    OffWorkspace(u32),
    /// Occluded whole by opaque draws above it: one callback a second.
    OnceASecond,
}

fn resolve_window_frame_cadence(
    resize_wake: bool,
    occluded_on_output: bool,
    inactive_workspace: bool,
    shown_in_shell: bool,
    shown_on_output: bool,
    off_workspace_hz: Option<u32>,
) -> WindowFrameCadence {
    if resize_wake {
        return WindowFrameCadence::Output;
    }
    if occluded_on_output {
        return WindowFrameCadence::OnceASecond;
    }
    if inactive_workspace
        && !shown_in_shell
        && !shown_on_output
        && let Some(hz) = off_workspace_hz
    {
        return WindowFrameCadence::OffWorkspace(hz);
    }
    WindowFrameCadence::Output
}

impl WaylandFrontend {
    /// Current frame-callback cadence of `window`, matching `frame_tick`.
    pub(super) fn window_frame_cadence(&self, window: &Window) -> WindowFrameCadence {
        let off_workspace_hz = self.settings.off_workspace_frame_rate();
        let root = self.window_root_surface(window);
        let resize_wake = root
            .as_ref()
            .is_some_and(|root| self.resize_wake_active(&root.id()));
        let inactive_workspace = self.window_on_inactive_workspace(window);
        let shown_in_shell = self.input_visibility_known
            && root
                .as_ref()
                .and_then(|root| self.surface_id(root))
                .is_some_and(|id| self.window_id_is_visible(id));
        crate::client_visibility::with_views(|views| {
            let occluded = !resize_wake
                && surfaces_hidden_in(&views, &self.surfaces, |each| {
                    window.with_surfaces(|surface, _| each(surface));
                });
            let shown_on_output = inactive_workspace
                && !shown_in_shell
                && surfaces_seen_in(&views, &self.surfaces, |each| {
                    window.with_surfaces(|surface, _| each(surface));
                });
            resolve_window_frame_cadence(
                resize_wake,
                occluded,
                inactive_workspace,
                shown_in_shell,
                shown_on_output,
                off_workspace_hz,
            )
        })
    }
}

fn surfaces_hidden_in(
    views: &crate::client_visibility::Views<'_>,
    surfaces_table: &SurfaceTable,
    surfaces: impl FnOnce(&mut dyn FnMut(&WlSurface)),
) -> bool {
    views.all_hidden_by(|each| {
        surfaces(&mut |surface| {
            if let Some(id) = surfaces_table.stable_id(&surface.id()) {
                each(id as i64);
            }
        });
    })
}

/// With `appearance.pauseLiveWallpaperUnderApps`, whether an app shows on
/// `output`: its wallpaper client pauses there, its last frame kept, even
/// under a translucent app.
fn wallpaper_paused_on_in(
    views: &crate::client_visibility::Views<'_>,
    pause_wallpaper_under_apps: bool,
    output_window_membership: &OutputWindowMembership<ObjectId, Window>,
    surfaces_table: &SurfaceTable,
    output: OutputId,
) -> bool {
    pause_wallpaper_under_apps
        && views.has_shown()
        && output_window_membership.windows(output).any(|window| {
            surfaces_seen_in(views, surfaces_table, |each| {
                window.with_surfaces(|surface, _| each(surface))
            })
        })
}

/// The surface tree of a parked wallpaper is shown again, and no app pauses it.
fn parked_wallpaper_shown_in(
    views: &crate::client_visibility::Views<'_>,
    outputs: &[WaylandOutput],
    parked_wallpaper_frame_roots: &ParkedWallpaperRoots,
    surfaces_table: &SurfaceTable,
    pause_wallpaper_under_apps: bool,
    output_window_membership: &OutputWindowMembership<ObjectId, Window>,
) -> bool {
    outputs.iter().any(|entry| {
        let map = layer_map_for_output(&entry.output);
        let mut paused: Option<bool> = None;
        map.layers().any(|layer| {
            let root = layer.wl_surface();
            parked_wallpaper_frame_roots.contains(&root.id())
                && !surfaces_unseen_in(views, surfaces_table, |each| {
                    with_surface_tree_downward(
                        root,
                        (),
                        |_, _, _| TraversalAction::DoChildren(()),
                        |surface, _, _| each(surface),
                        |_, _, _| true,
                    )
                })
                && !*paused.get_or_insert_with(|| {
                    wallpaper_paused_on_in(
                        views,
                        pause_wallpaper_under_apps,
                        output_window_membership,
                        surfaces_table,
                        entry.id,
                    )
                })
        })
    })
}

#[cfg(test)]
mod adjacent_output_tests {
    use super::*;

    fn area(x: i32, y: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (1920, 1080).into())
    }

    #[test]
    fn steps_through_monitors_by_position_and_wraps() {
        // Listed out of order: the middle monitor first.
        let outputs = [
            (OutputId(7), area(1920, 0)),
            (OutputId(3), area(3840, 0)),
            (OutputId(5), area(0, 0)),
        ];
        let next = |current, forward| {
            adjacent_output(&outputs, Some(OutputId(current)), forward).map(|(id, _)| id.0)
        };
        assert_eq!(next(5, true), Some(7));
        assert_eq!(next(7, true), Some(3));
        assert_eq!(next(3, true), Some(5));
        assert_eq!(next(5, false), Some(3));
        assert_eq!(next(7, false), Some(5));
    }

    #[test]
    fn stacked_monitors_go_top_to_bottom_and_lost_pointer_starts_at_an_end() {
        let outputs = [(OutputId(2), area(0, 1080)), (OutputId(1), area(0, 0))];
        assert_eq!(
            adjacent_output(&outputs, Some(OutputId(1)), true).map(|(id, _)| id),
            Some(OutputId(2))
        );
        assert_eq!(
            adjacent_output(&outputs, None, true).map(|(id, _)| id),
            Some(OutputId(1))
        );
        assert_eq!(
            adjacent_output(&outputs, None, false).map(|(id, _)| id),
            Some(OutputId(2))
        );
    }

    #[test]
    fn a_single_monitor_has_no_neighbor() {
        assert_eq!(
            adjacent_output(&[(OutputId(1), area(0, 0))], Some(OutputId(1)), true),
            None
        );
        assert_eq!(adjacent_output(&[], None, false), None);
    }

    #[test]
    fn off_workspace_cadence_throttles_hidden_and_unthrottles_in_overview() {
        // Active workspace window runs at output rate.
        assert_eq!(
            resolve_window_frame_cadence(false, false, false, true, true, Some(30)),
            WindowFrameCadence::Output
        );
        // Occluded active window keeps OnceASecond.
        assert_eq!(
            resolve_window_frame_cadence(false, true, false, true, false, Some(30)),
            WindowFrameCadence::OnceASecond
        );
        // Off-workspace window throttles to configured rate when off screen.
        assert_eq!(
            resolve_window_frame_cadence(false, false, true, false, false, Some(30)),
            WindowFrameCadence::OffWorkspace(30)
        );
        // Opening workspace overview (Super+A) puts it in visibleSurfaceIds -> unthrottled.
        assert_eq!(
            resolve_window_frame_cadence(false, false, true, true, false, Some(30)),
            WindowFrameCadence::Output
        );
        // Departing overview / workspace slide still shown on output -> unthrottled.
        assert_eq!(
            resolve_window_frame_cadence(false, false, true, false, true, Some(30)),
            WindowFrameCadence::Output
        );
        // Disabling off-workspace throttling (0 -> None) keeps full output rate.
        assert_eq!(
            resolve_window_frame_cadence(false, false, true, false, false, None),
            WindowFrameCadence::Output
        );
        // Resize wake overrides throttling.
        assert_eq!(
            resolve_window_frame_cadence(true, true, true, false, false, Some(30)),
            WindowFrameCadence::Output
        );
    }
}
