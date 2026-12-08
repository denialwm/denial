//! Published input scene, pointer projection, callbacks, and popup constraints.

use super::*;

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
    fn layer_surface_under(
        &self,
        position: Point<f64, Logical>,
        kinds: &[WlrLayer],
    ) -> Option<(ClientSurface, Point<f64, Logical>)> {
        let sample =
            Point::<i32, Logical>::from((position.x.floor() as i32, position.y.floor() as i32));
        let output = self
            .outputs
            .iter()
            .find(|output| output.logical_geometry.contains(sample))?;
        let output_origin = output.logical_geometry.loc;
        let output_position = position - output_origin.to_f64();
        let map = layer_map_for_output(&output.output);
        for kind in kinds {
            for layer in map.layers_on(*kind).rev() {
                let Some(geometry) = map.layer_geometry(layer) else {
                    continue;
                };
                let Some((surface, offset)) = layer.surface_under(
                    output_position - geometry.loc.to_f64(),
                    WindowSurfaceType::ALL,
                ) else {
                    continue;
                };
                let global_origin =
                    saturating_point_add(saturating_point_add(output_origin, geometry.loc), offset);
                return Some((surface.into(), global_origin.to_f64()));
            }
        }
        None
    }

    #[cfg(feature = "flutter")]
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

    #[cfg(feature = "flutter")]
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

    pub(super) fn surface_under(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(ClientSurface, Point<f64, Logical>)> {
        self.layer_surface_under(position, &[WlrLayer::Overlay, WlrLayer::Top])
            .or_else(|| {
                // Not Space::element_under: it places popups by their
                // client's offsets, which app_scale makes another unit.
                self.space.elements().rev().find_map(|window| {
                    let location = saturating_point_sub(
                        self.space.element_location(window)?,
                        window.geometry().loc,
                    );
                    window_surface_under(window, position - location.to_f64()).map(
                        |(surface, offset)| {
                            (
                                surface.into(),
                                saturating_point_add(offset, location).to_f64(),
                            )
                        },
                    )
                })
            })
            .or_else(|| {
                self.layer_surface_under(position, &[WlrLayer::Bottom, WlrLayer::Background])
            })
    }

    pub(super) fn clamp_pointer(&self, position: Point<f64, Logical>) -> Point<f64, Logical> {
        if let Some(position) = constrain_pointer_to_outputs(
            position,
            self.outputs
                .iter()
                .filter(|output| {
                    #[cfg(feature = "flutter")]
                    {
                        return self.input_deck_output != Some(output.id)
                            && (self.input_deck_output.is_none() || output.powered);
                    }
                    #[cfg(not(feature = "flutter"))]
                    {
                        let _ = output;
                        true
                    }
                })
                .map(|output| output.logical_geometry),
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
    #[cfg(feature = "flutter")]
    pub(crate) fn flutter_pointer_position_physical(&self) -> (f64, f64) {
        (
            (self.pointer_location.x - self.atlas_origin.x) * self.atlas_scale,
            (self.pointer_location.y - self.atlas_origin.y) * self.atlas_scale,
        )
    }

    /// Projects the compositor-owned pointer into Flutter framework logical
    /// coordinates. Structured messages consumed directly by Dart do not pass
    /// through Flutter's physical-to-logical pointer-event conversion.
    #[cfg(feature = "flutter")]
    pub(super) fn flutter_scene_pointer_position(&self) -> (f64, f64) {
        (
            self.pointer_location.x - self.atlas_origin.x,
            self.pointer_location.y - self.atlas_origin.y,
        )
    }

    /// Output currently under the compositor pointer, if any.
    #[cfg(feature = "flutter")]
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

    pub fn render(
        &mut self,
        renderer: &mut GlesRenderer,
        dmabuf: &mut Dmabuf,
    ) -> Result<(), Box<dyn Error>> {
        let mut framebuffer = renderer.bind(dmabuf)?;
        let output_result = smithay::desktop::space::render_output::<
            _,
            WaylandSurfaceRenderElement<GlesRenderer>,
            _,
            _,
        >(
            &self.atlas_output,
            renderer,
            &mut framebuffer,
            1.0,
            0,
            [&self.space],
            &[],
            &mut self.damage_tracker,
            [0.015, 0.02, 0.035, 1.0],
        )?;
        drop(output_result);

        if !matches!(self.cursor_status, CursorImageStatus::Hidden) {
            let logical_cursor = self.pointer_location - self.atlas_origin;
            let cursor_rect = Rectangle::<i32, Physical>::new(
                (
                    (logical_cursor.x * self.atlas_scale).round() as i32,
                    (logical_cursor.y * self.atlas_scale).round() as i32,
                )
                    .into(),
                (12, 20).into(),
            );
            let mut frame =
                renderer.render(&mut framebuffer, self.atlas_size, Transform::Normal)?;
            frame.clear(Color32F::new(0.96, 0.98, 1.0, 1.0), &[cursor_rect])?;
            frame.finish()?.wait()?;
        }
        Ok(())
    }

    pub fn frame_submitted(&mut self) -> Result<(), Box<dyn Error>> {
        debug_assert!(self.seat.get_keyboard().is_some());
        debug_assert!(self.seat.get_pointer().is_some());
        debug_assert!(self.seat.get_touch().is_some());
        let elapsed = self.start_time.elapsed();
        let windows = self
            .space
            .elements()
            .map(|window| {
                // A frame callback is one-shot even when the atlas spans several
                // CRTCs. Attribute it to the physical output owning this window
                // instead of sending once per output (or hardcoding output zero).
                let frame_output = self
                    .output_for_geometry(self.window_geometry_target(window))
                    .map(|entry| entry.output.clone())
                    .unwrap_or_else(|| self.atlas_output.clone());
                (window.clone(), frame_output)
            })
            .collect::<Vec<_>>();
        self.presentation.submitted(windows, elapsed);
        self.display_handle.flush_clients()?;
        Ok(())
    }

    #[cfg(feature = "flutter")]
    pub fn sampled_frame_presented(
        &mut self,
        presented: crate::PresentedOutput,
        sampled: &[crate::surface_feedback::SurfaceFeedback],
    ) -> Result<(), Box<dyn Error>> {
        if let Some(entry) = self.outputs.iter().find(|entry| entry.id == presented.id) {
            if self.presentation.presented_sampled(
                &entry.output,
                sampled,
                presented.edge,
                Instant::now().saturating_duration_since(presented.observed_at),
                presented.sequence,
            ) {
                self.display_handle.flush_clients()?;
            }
        }
        Ok(())
    }

    #[cfg(feature = "flutter")]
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
    #[cfg(feature = "flutter")]
    pub fn wants_frame_ticks(&self) -> bool {
        !self.pending_frame_callback_windows.is_empty()
            || !self.pending_layer_frame_callback_roots.is_empty()
            || self.parked_wallpaper_shown()
            || !self.pending_cursor_frame_callback_roots.is_empty()
            || !self.pending_drag_frame_callback_roots.is_empty()
            || !self.pending_input_method_frame_callbacks.is_empty()
            || self.frame_timeline.has_active_subscription()
            || self.has_pending_screencopies()
    }

    /// The surface tree of a parked wallpaper is shown again, and no app
    /// pauses it.
    #[cfg(feature = "flutter")]
    fn parked_wallpaper_shown(&self) -> bool {
        if self.parked_wallpaper_frame_roots.is_empty() {
            return false;
        }
        crate::client_visibility::with_views(|views| {
            parked_wallpaper_shown_in(
                &views,
                &self.outputs,
                &self.parked_wallpaper_frame_roots,
                &self.surface_ids,
                self.settings.pause_wallpaper_under_apps(),
                &self.output_window_membership,
            )
        })
    }

    #[cfg(feature = "flutter")]
    pub fn frame_tick(
        &mut self,
        tick: FrameTick,
        direct_lead: Option<std::time::Duration>,
        unused: bool,
    ) -> Result<(), Box<dyn Error>> {
        let callback_time = self.presentation.timeline_time(tick.render_deadline);
        let mut sent = self.publish_frame_grant(tick, direct_lead, unused);
        let callback_millis = callback_time.as_millis() as u32;
        if !self.pending_frame_callback_windows.is_empty()
            || !self.parked_wallpaper_frame_roots.is_empty()
            || !self.pending_layer_frame_callback_roots.is_empty()
        {
            let pause_wallpaper_under_apps = self.settings.pause_wallpaper_under_apps();
            crate::client_visibility::with_views(|views| {
                if !self.pending_frame_callback_windows.is_empty() {
                    for window in self.output_window_membership.windows(tick.output) {
                        let Some(root) = window.wl_surface() else {
                            continue;
                        };
                        if !self.pending_frame_callback_windows.contains(&root.id()) {
                            continue;
                        }
                        // A window the composer hides whole draws frames nobody sees:
                        // it gets one a second, as long as it stays hidden.
                        if surfaces_hidden_in(&views, &self.surface_ids, |each| {
                            window.with_surfaces(|surface, _| each(surface))
                        }) && hidden_frame_waits(
                            &mut self.hidden_surface_frames,
                            root.id(),
                            tick.render_deadline,
                        ) {
                            continue;
                        }
                        self.pending_frame_callback_windows.remove(&root.id());
                        sent = sent.saturating_add(presentation::send_window_frame_callbacks(
                            window,
                            callback_time,
                        ));
                    }
                }
                if !self.parked_wallpaper_frame_roots.is_empty()
                    && parked_wallpaper_shown_in(
                        &views,
                        &self.outputs,
                        &self.parked_wallpaper_frame_roots,
                        &self.surface_ids,
                        pause_wallpaper_under_apps,
                        &self.output_window_membership,
                    )
                {
                    // Checked again below, layer by layer.
                    let parked = std::mem::take(&mut self.parked_wallpaper_frame_roots);
                    self.pending_layer_frame_callback_roots.extend(parked);
                }
                if !self.pending_layer_frame_callback_roots.is_empty()
                    && let Some(output) = self.outputs.iter().find(|output| output.id == tick.output)
                {
                    let paused = wallpaper_paused_on_in(
                        &views,
                        pause_wallpaper_under_apps,
                        &self.output_window_membership,
                        &self.surface_ids,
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
                                || surfaces_unseen_in(&views, &self.surface_ids, |each| {
                                    layer.with_surfaces(|surface, _| each(surface))
                                }))
                        {
                            self.pending_layer_frame_callback_roots.remove(&root.id());
                            self.parked_wallpaper_frame_roots.insert(root.id());
                            continue;
                        }
                        // A wallpaper under a fullscreen window, say.
                        if surfaces_hidden_in(&views, &self.surface_ids, |each| {
                            layer.with_surfaces(|surface, _| each(surface))
                        }) && hidden_frame_waits(
                            &mut self.hidden_surface_frames,
                            root.id(),
                            tick.render_deadline,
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
                    .surface_ids
                    .get(&root_id)
                    .and_then(|surface_id| self.surfaces_by_id.get(surface_id))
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
                    .surface_ids
                    .get(&root_id)
                    .and_then(|id| self.surfaces_by_id.get(id))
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
        if sent == 0 {
            return Ok(());
        }
        self.display_handle.flush_clients()?;
        Ok(())
    }

    pub fn after_present(&mut self) -> Result<(), Box<dyn Error>> {
        self.presentation.presented();
        self.space.refresh();
        for output in &self.outputs {
            layer_map_for_output(&output.output).cleanup();
        }
        self.popups.cleanup();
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
        #[cfg(feature = "flutter")]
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

/// The surface of `window` under `point`, relative to where it is drawn:
/// Window::surface_under with its popups placed in logical pixels.
fn window_surface_under(
    window: &Window,
    point: Point<f64, Logical>,
) -> Option<(WlSurface, Point<i32, Logical>)> {
    let Some(toplevel) = window.toplevel() else {
        return window.surface_under(point, WindowSurfaceType::ALL);
    };
    let root = toplevel.wl_surface();
    for (popup, location) in PopupManager::popups_for_surface(root) {
        let offset = saturating_point_sub(
            saturating_point_add(
                window.geometry().loc,
                super::app_scale::logical_point(root, location),
            ),
            popup.geometry().loc,
        );
        if let Some(under) = smithay::desktop::utils::under_from_surface_tree(
            popup.wl_surface(),
            point,
            offset,
            WindowSurfaceType::ALL,
        ) {
            return Some(under);
        }
    }
    window.surface_under(
        point,
        WindowSurfaceType::ALL.difference(WindowSurfaceType::POPUP),
    )
}

#[cfg(feature = "flutter")]
fn surfaces_unseen_in(
    views: &crate::client_visibility::Views<'_>,
    surface_ids: &HashMap<ObjectId, u64>,
    surfaces: impl FnOnce(&mut dyn FnMut(&WlSurface)),
) -> bool {
    views.unseen_by(|each| {
        surfaces(&mut |surface| {
            if let Some(id) = surface_ids.get(&surface.id()).copied() {
                each(id as i64);
            }
        });
    })
}

#[cfg(feature = "flutter")]
fn surfaces_seen_in(
    views: &crate::client_visibility::Views<'_>,
    surface_ids: &HashMap<ObjectId, u64>,
    surfaces: impl FnOnce(&mut dyn FnMut(&WlSurface)),
) -> bool {
    views.seen_by(|each| {
        surfaces(&mut |surface| {
            if let Some(id) = surface_ids.get(&surface.id()).copied() {
                each(id as i64);
            }
        });
    })
}

#[cfg(feature = "flutter")]
fn surfaces_hidden_in(
    views: &crate::client_visibility::Views<'_>,
    surface_ids: &HashMap<ObjectId, u64>,
    surfaces: impl FnOnce(&mut dyn FnMut(&WlSurface)),
) -> bool {
    views.all_hidden_by(|each| {
        surfaces(&mut |surface| {
            if let Some(id) = surface_ids.get(&surface.id()).copied() {
                each(id as i64);
            }
        });
    })
}

/// With `appearance.pauseLiveWallpaperUnderApps`, whether an app shows on
/// `output`: its wallpaper client pauses there, its last frame kept, even
/// under a translucent app.
#[cfg(feature = "flutter")]
fn wallpaper_paused_on_in(
    views: &crate::client_visibility::Views<'_>,
    pause_wallpaper_under_apps: bool,
    output_window_membership: &OutputWindowMembership<ObjectId, Window>,
    surface_ids: &HashMap<ObjectId, u64>,
    output: OutputId,
) -> bool {
    pause_wallpaper_under_apps
        && views.has_shown()
        && output_window_membership.windows(output).any(|window| {
            surfaces_seen_in(views, surface_ids, |each| {
                window.with_surfaces(|surface, _| each(surface))
            })
        })
}

/// The surface tree of a parked wallpaper is shown again, and no app pauses it.
#[cfg(feature = "flutter")]
fn parked_wallpaper_shown_in(
    views: &crate::client_visibility::Views<'_>,
    outputs: &[WaylandOutput],
    parked_wallpaper_frame_roots: &HashSet<ObjectId>,
    surface_ids: &HashMap<ObjectId, u64>,
    pause_wallpaper_under_apps: bool,
    output_window_membership: &OutputWindowMembership<ObjectId, Window>,
) -> bool {
    outputs.iter().any(|entry| {
        let map = layer_map_for_output(&entry.output);
        let mut paused: Option<bool> = None;
        map.layers().any(|layer| {
            let root = layer.wl_surface();
            parked_wallpaper_frame_roots.contains(&root.id())
                && !surfaces_unseen_in(views, surface_ids, |each| {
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
                        surface_ids,
                        entry.id,
                    )
                })
        })
    })
}

/// Whether a hidden surface tree rooted at `root` waits for its frame
/// callbacks: it got them less than `HIDDEN_FRAME_INTERVAL` before `now`.
/// Notes the delivery when it does not wait.
#[cfg(feature = "flutter")]
fn hidden_frame_waits(
    frames: &mut HashMap<ObjectId, Instant>,
    root: ObjectId,
    now: Instant,
) -> bool {
    if frames
        .get(&root)
        .is_some_and(|last| now.saturating_duration_since(*last) < HIDDEN_FRAME_INTERVAL)
    {
        return true;
    }
    frames.insert(root, now);
    false
}
