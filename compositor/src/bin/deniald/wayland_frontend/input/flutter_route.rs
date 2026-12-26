//! Flutter-owned touch, pointer, gesture, and axis dispatch.

use smithay::desktop::PopupUngrabStrategy;
use smithay::wayland::seat::WaylandFocus;

use super::super::focus::request_keyboard_focus;
use super::*;

pub(super) fn apply_touch_gesture_update(
    state: &mut RuntimeState,
    update: TouchGestureUpdate,
) -> bool {
    let actions_pending = !update.actions.is_empty();
    let canceled_client_route = cancel_captured_touch_routes(state, &update.captured_slots);
    touch_gestures::apply_actions(state, update.actions);
    canceled_client_route || actions_pending
}

/// Claims active shared touch contacts targeting `target_widget_id` (or all
/// observed widget contacts when `target_widget_id == 0`), transferring full
/// ownership to Flutter, silently retiring their Smithay touch slots, and
/// emitting per-instance `denial_widget_v1.cancel_touch` without client-wide
/// `wl_touch.cancel`.
pub(in super::super) fn claim_widget_touch(
    state: &mut RuntimeState,
    target_widget_id: u64,
) -> bool {
    let (claimed, touch) = {
        let frontend = state.frontend_mut();
        let claimed: Vec<(i32, u64)> = frontend
            .flutter_observed_touch_slots
            .iter()
            .filter(|(_, widget_id)| target_widget_id == 0 || **widget_id == target_widget_id)
            .map(|(&slot, &widget_id)| (slot, widget_id))
            .collect();
        if claimed.is_empty() {
            return false;
        }
        for &(slot, _) in &claimed {
            frontend.flutter_observed_touch_slots.remove(&slot);
            frontend.flutter_touch_slots.insert(slot);
            frontend.client_touch_routes.remove(&slot);
            frontend.edge_swipe_candidates.remove(&slot);
        }
        if frontend.client_touch_routes.is_empty() {
            frontend.client_touch_frame_pending = false;
        }
        let touch = frontend.seat.get_touch().expect("seat has no touch");
        (claimed, touch)
    };
    let touch_slots: Vec<smithay::backend::input::TouchSlot> = claimed
        .iter()
        .map(|&(slot, _)| Some(slot as u32).into())
        .collect();
    denial_core::touch_grab::retire_touch_slots(&touch, state, &touch_slots);
    let mut cancelled_widgets = HashSet::new();
    let frontend = state.frontend();
    for (_, widget_id) in claimed {
        if cancelled_widgets.insert(widget_id) {
            frontend.widgets.send_cancel_touch(widget_id);
        }
    }
    true
}

pub(in super::super) fn cancel_captured_touch_routes(
    state: &mut RuntimeState,
    slots: &[i32],
) -> bool {
    if slots.is_empty() {
        return false;
    }
    let (flutter_slots, widget_slots, widget_ids, cancel_non_widget_client, touch) = {
        let frontend = state.frontend_mut();
        let mut flutter_slots = Vec::new();
        let mut widget_slots = Vec::new();
        let mut widget_ids = HashSet::new();
        let mut cancel_non_widget_client = false;
        for &slot in slots {
            let removed_flutter = frontend.flutter_touch_slots.remove(&slot);
            let removed_observed = frontend.flutter_observed_touch_slots.remove(&slot);
            if removed_flutter || removed_observed.is_some() {
                flutter_slots.push(slot);
            }
            if let Some(route) = frontend.client_touch_routes.get(&slot) {
                if let Some(widget_id) = route.widget_id {
                    widget_ids.insert(widget_id);
                } else {
                    cancel_non_widget_client = true;
                }
            }
        }
        if !cancel_non_widget_client && !widget_ids.is_empty() {
            // denial_widget_v1.cancel_touch cancels every active contact on
            // that widget instance, so retire all of its slots together.
            widget_slots = frontend
                .client_touch_routes
                .iter()
                .filter_map(|(&slot, route)| {
                    route
                        .widget_id
                        .is_some_and(|id| widget_ids.contains(&id))
                        .then_some(slot)
                })
                .collect();
            for &slot in &widget_slots {
                frontend.client_touch_routes.remove(&slot);
                frontend.edge_swipe_candidates.remove(&slot);
                if frontend
                    .flutter_observed_touch_slots
                    .remove(&slot)
                    .is_some()
                {
                    frontend.flutter_touch_slots.insert(slot);
                }
            }
        }
        if cancel_non_widget_client {
            for (observed_slot, _) in frontend.flutter_observed_touch_slots.drain() {
                flutter_slots.push(observed_slot);
            }
            frontend.client_touch_routes.clear();
            frontend.client_touch_frame_pending = false;
        } else if frontend.client_touch_routes.is_empty() {
            frontend.client_touch_frame_pending = false;
        }
        let touch = (cancel_non_widget_client || !widget_slots.is_empty())
            .then(|| frontend.seat.get_touch().expect("seat has no touch"));
        (
            flutter_slots,
            widget_slots,
            widget_ids,
            cancel_non_widget_client,
            touch,
        )
    };
    state.flutter_input.cancel_touch_slots(&flutter_slots);
    if state
        .frontend()
        .shell_touch_grab_slot
        .is_some_and(|slot| slots.contains(&slot))
    {
        end_shell_touch_grab(state, InputTime::now());
    }
    if cancel_non_widget_client {
        if let Some(touch) = touch {
            touch.cancel(state);
            if touch.is_grabbed() {
                touch.unset_grab(state);
            }
        }
    } else if !widget_slots.is_empty() {
        if let Some(touch) = touch {
            let retire_slots: Vec<smithay::backend::input::TouchSlot> = widget_slots
                .iter()
                .map(|&slot| Some(slot as u32).into())
                .collect();
            denial_core::touch_grab::retire_touch_slots(&touch, state, &retire_slots);
        }
        let frontend = state.frontend();
        for widget_id in widget_ids {
            frontend.widgets.send_cancel_touch(widget_id);
        }
    }
    cancel_non_widget_client || !widget_slots.is_empty()
}

/// Hands a finger a client holds to `grab`, the move or resize the client
/// asked for. The client's touch is cancelled; from here on the finger drives
/// the grab as one on the shell's own title bar does.
pub(super) fn start_client_touch_grab<G>(state: &mut RuntimeState, press: ClientTouchPress, grab: G)
where
    G: PointerGrab<RuntimeState> + 'static,
{
    // A window gesture that was still watching the finger lets go of it.
    let gesture = state
        .frontend_mut()
        .touch_gestures
        .cancel_at(press.slot, InputTime::now().micros());
    apply_touch_gesture_update(state, gesture);
    cancel_captured_touch_routes(state, &[press.slot]);
    state.frontend_mut().shell_touch_grab_slot = Some(press.slot);
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    let serial = SERIAL_COUNTER.next_serial();
    // The grab goes in before its press: it clears the pointer's focus, and
    // the window the mouse rests on must not see a click.
    pointer.set_grab(state, grab, serial, Focus::Clear);
    pointer.button(
        state,
        &ButtonEvent {
            button: BTN_LEFT,
            state: ButtonState::Pressed,
            serial,
            time: press.time,
        },
    );
    pointer.frame(state);
}

/// Moves the window grab a contact drives to where the contact is now.
fn move_shell_touch_grab(
    state: &mut RuntimeState,
    position: Point<f64, Logical>,
    time: InputTime,
) -> bool {
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    if !pointer.is_grabbed() {
        // The grab ended by itself. The contact has nothing left to drive.
        return false;
    }
    // The cursor stays where the mouse left it: only the grab follows the
    // contact.
    pointer.motion(
        state,
        None,
        &MotionEvent {
            location: position,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        },
    );
    pointer.frame(state);
    true
}

/// Ends the window grab a contact drives: the contact lifted or was taken
/// away. Returns whether a contact drove one.
pub(in super::super) fn end_shell_touch_grab(state: &mut RuntimeState, time: InputTime) -> bool {
    let Some(frontend) = state.wayland.as_mut() else {
        return false;
    };
    if frontend.shell_touch_grab_slot.take().is_none() {
        return false;
    }
    frontend.shell_window_grab_active = false;
    let pointer = frontend.seat.get_pointer().expect("seat has no pointer");
    if !pointer.is_grabbed() {
        return true;
    }
    // The grab began with a primary press seeded for it; this is its release.
    pointer.button(
        state,
        &ButtonEvent {
            button: BTN_LEFT,
            state: ButtonState::Released,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        },
    );
    pointer.frame(state);
    true
}

/// Follows a client contact that started in a shell edge-swipe region. Once
/// it travels inward, the client's touch is cancelled and the contact is
/// handed to Flutter. Returns whether the contact now belongs to Flutter.
fn claim_edge_swipe(
    state: &mut RuntimeState,
    slot: i32,
    position: Point<f64, Logical>,
    time_usec: u64,
) -> bool {
    use super::edge_swipe::EdgeSwipeDecision;

    let candidate = {
        let frontend = state.frontend_mut();
        let Some(candidate) = frontend.edge_swipe_candidates.get(&slot).copied() else {
            return false;
        };
        if !frontend.client_touch_routes.contains_key(&slot) {
            frontend.edge_swipe_candidates.remove(&slot);
            return false;
        }
        match candidate.decide(position) {
            EdgeSwipeDecision::Pending => return false,
            EdgeSwipeDecision::Release => {
                frontend.edge_swipe_candidates.remove(&slot);
                return false;
            }
            EdgeSwipeDecision::Claim => candidate,
        }
    };
    // Shared widget touches are already streaming to Flutter from Down. Promote
    // them with per-instance cancel_touch instead of replaying Down or sending
    // client-wide wl_touch.cancel.
    if let Some(&widget_id) = state.frontend().flutter_observed_touch_slots.get(&slot) {
        claim_widget_touch(state, widget_id);
        return true;
    }
    // wl_touch.cancel retires every contact of the client, including any
    // other candidate.
    cancel_captured_touch_routes(state, &[slot]);
    let (down, current) = {
        let frontend = state.frontend_mut();
        frontend.edge_swipe_candidates.clear();
        frontend.flutter_touch_slots.insert(slot);
        let scale = frontend.atlas_scale;
        let physical = |point: Point<f64, Logical>| {
            let scene = point - frontend.atlas_origin;
            (scene.x * scale, scene.y * scale)
        };
        (physical(candidate.origin), physical(position))
    };
    state.flutter_input.handle_claimed_touch(
        slot,
        down,
        candidate.origin_time_usec,
        current,
        time_usec,
    );
    true
}

pub(super) fn process_flutter_input_event(
    state: &mut RuntimeState,
    event: InputEvent<LibinputInputBackend>,
    touch_mapping: Option<(Rectangle<i32, Logical>, OutputTransform)>,
) -> bool {
    debug_assert!(!matches!(&event, InputEvent::Keyboard { .. }));
    let secure_locked = state.secure_session_locked();
    match &event {
        InputEvent::PointerMotion { event: motion, .. } => route_relative_pointer_motion(
            state,
            motion.delta(),
            motion.delta_unaccel(),
            motion.time(),
        ),
        InputEvent::PointerMotionAbsolute { event: motion, .. } => {
            let position = {
                let frontend = state.frontend();
                motion.position_transformed(frontend.desktop_bounds.size)
                    + frontend.desktop_bounds.loc.to_f64()
            };
            route_absolute_pointer_motion(state, position, motion.time())
        }
        InputEvent::PointerButton { event: button, .. } => {
            route_pointer_button(state, button.button_code(), button.state(), button.time())
        }
        InputEvent::PointerAxis { event: axis, .. } => route_scroll(state, axis),
        InputEvent::TouchDown {
            event: touch_event, ..
        } => {
            let serial = SERIAL_COUNTER.next_serial();
            let slot = i32::from(touch_event.slot());
            state.frontend_mut().edge_swipe_candidates.remove(&slot);
            let (position, scene_position, software_keyboard_touch, deck_origin) = {
                let frontend = state.frontend_mut();
                let position = {
                    let (bounds, transform) = touch_mapping
                        .unwrap_or_else(|| touch_device_mapping(frontend, &touch_event.device()));
                    output_bound_absolute_position(touch_event, bounds, transform)
                };
                let scene_position = position - frontend.atlas_origin;
                let deck_origin = frontend.input_deck_output.and_then(|id| {
                    frontend
                        .outputs
                        .iter()
                        .find(|output| {
                            output.id == id
                                && output.logical_geometry.contains(Point::from((
                                    position.x.floor() as i32,
                                    position.y.floor() as i32,
                                )))
                        })
                        .map(|output| output.logical_geometry.loc.to_f64())
                });
                let deck_touch = deck_origin.is_some();
                if !deck_touch {
                    frontend.set_pointer_cursor_visible(false);
                }
                (
                    position,
                    scene_position,
                    deck_touch
                        || software_keyboard_owns_touch(
                            frontend.input_layout.as_ref(),
                            scene_position,
                        ),
                    deck_origin,
                )
            };
            let deck_touch = deck_origin.is_some();
            let palm = deck_origin.is_some_and(|origin| {
                let at = position - origin;
                state.input_deck.on_palm_rest(at.x, at.y)
            });
            if deck_touch && !palm && !secure_locked {
                let directions = swipe_scroll_directions(state, None);
                let update = state.input_deck.screen_gestures.down(
                    slot,
                    (position.x, position.y),
                    directions,
                );
                let consume = update.consume;
                let changed = super::super::input_deck::apply_screen_gesture_update(state, update);
                if consume {
                    return changed;
                }
            }
            let swipe_directions = swipe_scroll_directions(state, Some(position));
            let (gesture, precomputed_target) = if deck_touch {
                (TouchGestureUpdate::default(), None)
            } else {
                let frontend = state.frontend_mut();
                frontend
                    .touch_gestures
                    .set_swipe_directions(swipe_directions);
                let phone = frontend.point_on_phone(position);
                let (target, precomputed_target) =
                    if !secure_locked && !phone && !software_keyboard_touch {
                        let (touch_target, input_target) = frontend.touch_down_hit_test(position);
                        (touch_target, Some(input_target))
                    } else {
                        (None, None)
                    };
                let desktop_background = !secure_locked
                    && !phone
                    && !software_keyboard_touch
                    && target.is_none()
                    && frontend
                        .input_layout
                        .as_ref()
                        .is_some_and(|layout| !layout.exclusive_shell());
                let time = touch_event.time().micros();
                let gesture = if desktop_background {
                    frontend
                        .touch_gestures
                        .down_on_desktop_at(slot, position, time)
                } else {
                    frontend
                        .touch_gestures
                        .down_at(slot, position, target, time)
                };
                (gesture, precomputed_target)
            };
            let gesture_consumed = gesture.consume;
            let flush_clients = apply_touch_gesture_update(state, gesture);
            if gesture_consumed {
                return flush_clients;
            }
            let target = if software_keyboard_touch {
                InputTarget::Flutter
            } else if secure_locked {
                state.frontend_mut().locked_input_target(position)
            } else if !flush_clients && let Some(target) = precomputed_target {
                target
            } else {
                state.frontend_mut().input_target(position)
            };
            match target {
                InputTarget::Flutter => {
                    let frontend = state.frontend_mut();
                    if !software_keyboard_touch {
                        frontend.text_input.note_flutter_touch();
                    }
                    frontend.flutter_touch_slots.insert(slot);
                    frontend.flutter_touch_press = Some(FlutterTouchPress {
                        slot,
                        time: touch_event.time(),
                        location: position,
                    });
                    let scale = frontend.atlas_scale;
                    state.flutter_input.handle_touch_at(
                        &event,
                        scene_position.x * scale,
                        scene_position.y * scale,
                    );
                    false
                }
                InputTarget::Client(mut route) => {
                    if state
                        .wayland
                        .as_ref()
                        .and_then(|frontend| frontend.input_layout.as_ref())
                        .is_some_and(InputLayoutSnapshot::observes_client_pointer_presses)
                    {
                        state.queue_shell_action(
                            super::super::super::wire::ShellAction::ClientPointerPressed,
                            None,
                        );
                    }
                    let touch = state
                        .frontend()
                        .seat
                        .get_touch()
                        .expect("seat has no touch");
                    // TouchSessionGrab delivers every subsequent contact to the
                    // session's initial focus. Reconcile route ownership with
                    // that focus so a second finger over widget B while finger
                    // 1 is on window A (or widget A) is never observed or
                    // cancelled as widget B.
                    let active_session_focus = touch
                        .with_grab(|_, grab| {
                            grab.downcast_ref::<denial_core::touch_grab::TouchSessionGrab<RuntimeState>>()
                                .and_then(|grab| grab.focus().cloned())
                        })
                        .flatten();
                    let focus_matches_route = if let Some(session_focus) = active_session_focus {
                        let session_widget_id = state
                            .frontend()
                            .widgets
                            .widget_id_for_surface(&session_focus);
                        let matches = match (route.widget_id, session_widget_id) {
                            (Some(hit_id), Some(focus_id)) => hit_id == focus_id,
                            (None, None) => true,
                            _ => false,
                        };
                        if !matches {
                            if let Some(session_route) = state
                                .frontend()
                                .client_touch_routes
                                .values()
                                .find(|existing| existing.widget_id == session_widget_id)
                                .cloned()
                            {
                                route = session_route;
                            } else {
                                route.widget_id = session_widget_id;
                                route.surface = (*session_focus).clone();
                                if session_widget_id.is_some() {
                                    route.window = None;
                                    route.layer_root = None;
                                }
                            }
                        }
                        matches
                    } else {
                        true
                    };
                    // Over the lock screen the keyboard stays with the lock
                    // screen: a touch does not activate the window.
                    let scene_changed =
                        !secure_locked && activate_client_route(state, &route, serial);
                    if let Some(widget_id) = route.widget_id {
                        state.frontend_mut().widgets.note_input_serial(
                            widget_id,
                            serial,
                            std::time::Instant::now(),
                        );
                    }
                    state.frontend_mut().text_input.note_client_touch();
                    let (focus, location) = route.touch_at(position);
                    touch.down(
                        state,
                        Some(focus),
                        &DownEvent {
                            slot: touch_event.slot(),
                            location,
                            serial,
                            time: touch_event.time(),
                        },
                    );
                    let shared_widget_id =
                        (focus_matches_route && !secure_locked && route.region.shared_touch())
                            .then_some(route.widget_id)
                            .flatten();
                    let scale = {
                        let frontend = state.frontend_mut();
                        frontend.client_touch_routes.insert(slot, route);
                        frontend.client_touch_presses.insert(
                            slot,
                            ClientTouchPress {
                                slot,
                                serial,
                                time: touch_event.time(),
                                location: position,
                            },
                        );
                        frontend.client_touch_frame_pending = true;
                        let candidate = frontend.input_layout.as_ref().and_then(|layout| {
                            super::edge_swipe::EdgeSwipeCandidate::at(
                                &layout.edge_swipe_regions,
                                scene_position,
                                position,
                                touch_event.time().micros(),
                            )
                        });
                        if let Some(candidate) = candidate {
                            frontend.edge_swipe_candidates.insert(slot, candidate);
                        }
                        if let Some(widget_id) = shared_widget_id {
                            frontend
                                .flutter_observed_touch_slots
                                .insert(slot, widget_id);
                        }
                        frontend.atlas_scale
                    };
                    if shared_widget_id.is_some() {
                        state.flutter_input.handle_touch_at(
                            &event,
                            scene_position.x * scale,
                            scene_position.y * scale,
                        );
                    }
                    if scene_changed {
                        state.scene_sync.mark_dirty();
                    }
                    true
                }
            }
        }
        InputEvent::TouchMotion {
            event: touch_event, ..
        } => {
            let slot = i32::from(touch_event.slot());
            let (position, scene_position) = {
                let frontend = state.frontend();
                let position = {
                    let (bounds, transform) = touch_mapping
                        .unwrap_or_else(|| touch_device_mapping(frontend, &touch_event.device()));
                    output_bound_absolute_position(touch_event, bounds, transform)
                };
                (position, position - frontend.atlas_origin)
            };
            let deck_contact = state.input_deck.screen_gestures.contains(slot);
            if deck_contact {
                let update = state.input_deck.screen_gestures.motion(
                    slot,
                    (position.x, position.y),
                    touch_event.time().micros(),
                );
                let consume = update.consume;
                let changed = super::super::input_deck::apply_screen_gesture_update(state, update);
                if consume {
                    return changed;
                }
            }
            let gesture = if deck_contact {
                TouchGestureUpdate::default()
            } else {
                state.frontend_mut().touch_gestures.motion_at(
                    slot,
                    position,
                    touch_event.time().micros(),
                )
            };
            let gesture_consumed = gesture.consume;
            let flush_clients = apply_touch_gesture_update(state, gesture);
            if gesture_consumed {
                return flush_clients;
            }
            if state.frontend().shell_touch_grab_slot == Some(slot) {
                return move_shell_touch_grab(state, position, touch_event.time());
            }
            let flutter_target = state.frontend().flutter_touch_slots.contains(&slot);
            if flutter_target {
                let scale = state.frontend().atlas_scale;
                state.flutter_input.handle_touch_at(
                    &event,
                    scene_position.x * scale,
                    scene_position.y * scale,
                );
                return false;
            }
            let observed_widget = state
                .frontend()
                .flutter_observed_touch_slots
                .contains_key(&slot);
            if claim_edge_swipe(state, slot, position, touch_event.time().micros()) {
                if observed_widget {
                    let scale = state.frontend().atlas_scale;
                    state.flutter_input.handle_touch_at(
                        &event,
                        scene_position.x * scale,
                        scene_position.y * scale,
                    );
                }
                return true;
            }
            if observed_widget {
                let scale = state.frontend().atlas_scale;
                state.flutter_input.handle_touch_at(
                    &event,
                    scene_position.x * scale,
                    scene_position.y * scale,
                );
            }
            let motion_target = {
                let frontend = state.frontend();
                frontend.client_touch_routes.get(&slot).map(|route| {
                    let touch = frontend.seat.get_touch().expect("seat has no touch");
                    if touch.is_grabbed() {
                        (touch, None, route.touch_location(position))
                    } else {
                        let (focus, location) = route.touch_at(position);
                        (touch, Some(focus), location)
                    }
                })
            };
            if let Some((touch, focus, location)) = motion_target {
                touch.motion(
                    state,
                    focus,
                    &TouchMotionEvent {
                        slot: touch_event.slot(),
                        location,
                        time: touch_event.time(),
                    },
                );
                state.frontend_mut().client_touch_frame_pending = true;
                true
            } else {
                false
            }
        }
        InputEvent::TouchUp {
            event: touch_event, ..
        } => {
            let slot = i32::from(touch_event.slot());
            state.frontend_mut().edge_swipe_candidates.remove(&slot);
            let deck_contact = state.input_deck.screen_gestures.contains(slot);
            if deck_contact {
                let update =
                    state
                        .input_deck
                        .screen_gestures
                        .up(slot, false, touch_event.time().micros());
                let consume = update.consume;
                let changed = super::super::input_deck::apply_screen_gesture_update(state, update);
                if consume {
                    return changed;
                }
            }
            let gesture = if deck_contact {
                TouchGestureUpdate::default()
            } else {
                state
                    .frontend_mut()
                    .touch_gestures
                    .up_at(slot, touch_event.time().micros())
            };
            let gesture_consumed = gesture.consume;
            let flush_clients = apply_touch_gesture_update(state, gesture);
            if gesture_consumed {
                return flush_clients;
            }
            if state.frontend().shell_touch_grab_slot == Some(slot) {
                return end_shell_touch_grab(state, touch_event.time());
            }
            let flutter_target = state.frontend_mut().flutter_touch_slots.remove(&slot);
            if flutter_target {
                state.flutter_input.handle(&event);
                return false;
            }
            if state
                .frontend_mut()
                .flutter_observed_touch_slots
                .remove(&slot)
                .is_some()
            {
                state.flutter_input.handle(&event);
            }
            let client_target = state
                .frontend_mut()
                .client_touch_routes
                .remove(&slot)
                .is_some();
            if client_target {
                let touch = state
                    .frontend()
                    .seat
                    .get_touch()
                    .expect("seat has no touch");
                touch.up(
                    state,
                    &UpEvent {
                        slot: touch_event.slot(),
                        serial: SERIAL_COUNTER.next_serial(),
                        time: touch_event.time(),
                    },
                );
                state.frontend_mut().client_touch_frame_pending = true;
            }
            client_target
        }
        InputEvent::TouchFrame { .. }
            if std::mem::take(&mut state.frontend_mut().client_touch_frame_pending) =>
        {
            let touch = state
                .frontend()
                .seat
                .get_touch()
                .expect("seat has no touch");
            touch.frame(state);
            true
        }
        InputEvent::TouchFrame { .. } => false,
        InputEvent::TouchCancel {
            event: touch_event, ..
        } => {
            let slot = i32::from(touch_event.slot());
            state.frontend_mut().edge_swipe_candidates.remove(&slot);
            let deck_contact = state.input_deck.screen_gestures.contains(slot);
            if deck_contact {
                let update =
                    state
                        .input_deck
                        .screen_gestures
                        .up(slot, true, touch_event.time().micros());
                let consume = update.consume;
                let changed = super::super::input_deck::apply_screen_gesture_update(state, update);
                if consume {
                    return changed;
                }
            }
            let gesture = if deck_contact {
                TouchGestureUpdate::default()
            } else {
                state
                    .frontend_mut()
                    .touch_gestures
                    .cancel_at(slot, touch_event.time().micros())
            };
            let gesture_consumed = gesture.consume;
            let flush_clients = apply_touch_gesture_update(state, gesture);
            if gesture_consumed {
                return flush_clients;
            }
            if state.frontend().shell_touch_grab_slot == Some(slot) {
                return end_shell_touch_grab(state, touch_event.time());
            }
            let flutter_target = state.frontend_mut().flutter_touch_slots.remove(&slot);
            if flutter_target {
                state.flutter_input.handle(&event);
                false
            } else {
                let observed = state
                    .frontend_mut()
                    .flutter_observed_touch_slots
                    .remove(&slot)
                    .is_some();
                if observed {
                    state.flutter_input.handle(&event);
                }
                let removed_route = state.frontend_mut().client_touch_routes.remove(&slot);
                if let Some(route) = removed_route {
                    let touch = state
                        .frontend()
                        .seat
                        .get_touch()
                        .expect("seat has no touch");
                    if let Some(widget_id) = route.widget_id {
                        let mut retire_slots = vec![touch_event.slot()];
                        let extra_slots: Vec<i32> = state
                            .frontend()
                            .client_touch_routes
                            .iter()
                            .filter_map(|(&other_slot, other_route)| {
                                (other_route.widget_id == Some(widget_id)).then_some(other_slot)
                            })
                            .collect();
                        {
                            let frontend = state.frontend_mut();
                            for other_slot in extra_slots {
                                frontend.client_touch_routes.remove(&other_slot);
                                frontend.edge_swipe_candidates.remove(&other_slot);
                                if frontend
                                    .flutter_observed_touch_slots
                                    .remove(&other_slot)
                                    .is_some()
                                {
                                    frontend.flutter_touch_slots.insert(other_slot);
                                }
                                retire_slots.push(Some(other_slot as u32).into());
                            }
                        }
                        denial_core::touch_grab::retire_touch_slots(&touch, state, &retire_slots);
                        let frontend = state.frontend_mut();
                        if frontend.client_touch_routes.is_empty() {
                            frontend.client_touch_frame_pending = false;
                        }
                        frontend.widgets.send_cancel_touch(widget_id);
                    } else {
                        touch.cancel(state);
                        let orphaned_observed: Vec<i32> = {
                            let frontend = state.frontend_mut();
                            frontend.client_touch_routes.clear();
                            frontend.client_touch_frame_pending = false;
                            frontend
                                .flutter_observed_touch_slots
                                .drain()
                                .map(|(observed_slot, _)| observed_slot)
                                .collect()
                        };
                        state.flutter_input.cancel_touch_slots(&orphaned_observed);
                    }
                    true
                } else {
                    false
                }
            }
        }
        _ => false,
    }
}

pub(super) fn deliver_routed_flutter_pointer_motion(
    state: &mut RuntimeState,
    target: RoutedPointerTarget,
) {
    let position = state.compositor_pointer_in_flutter_pixels();
    let Some((x, y)) = position else {
        return;
    };
    if let Some(frontend) = state.wayland.as_mut() {
        frontend.queue_cursor_position();
    }
    match target {
        RoutedPointerTarget::Flutter => state.flutter_input.handle_pointer_motion_at(x, y),
        RoutedPointerTarget::Client(_) => {
            // This is intentionally retried for every client-routed sample.
            // A Flutter-owned drag keeps its Down lifecycle until drop, so the
            // first eligible Remove can occur after the route itself changed.
            state.flutter_input.handle_pointer_leave_at(x, y);
        }
    }
}

fn resolve_pointer_motion_target(
    frontend: &mut WaylandFrontend,
    position: Point<f64, Logical>,
    secure_locked: bool,
    flutter_captured: bool,
) -> (PointerMotionTarget, Option<Option<ClientInputRoute>>) {
    if secure_locked || (flutter_captured && !frontend.clipboard_drag_active) {
        return (PointerMotionTarget::FLUTTER, None);
    }
    if let Some(route) = frontend.client_pointer_capture.as_ref() {
        return (PointerMotionTarget::client(route, position), None);
    }
    let focus_follows = frontend.settings.focus_follows_cursor();
    let current_entered = frontend.cursor_entered_window;
    match frontend.input_route_with_focus(position) {
        Some((route, focus)) => {
            let focus = focus.unwrap_or_else(|| route.focus_at(position));
            let target = PointerMotionTarget::client_with_focus(route, focus);
            let focus_route = if focus_follows {
                let window_route = route.window.is_some().then_some(route);
                let entered = window_route.map(|route| route.region.window_id);
                (entered != current_entered).then(|| window_route.cloned())
            } else {
                None
            };
            (target, focus_route)
        }
        None => {
            let focus_route = (focus_follows && current_entered.is_some()).then_some(None);
            (PointerMotionTarget::FLUTTER, focus_route)
        }
    }
}

/// Pointer motion by a device delta, in device units before the scene scale.
pub(super) fn route_relative_pointer_motion(
    state: &mut RuntimeState,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    time: InputTime,
) -> bool {
    let secure_locked = state.secure_session_locked();
    let flutter_captured = state.flutter_input.pointer_captured();
    let (position, target, focus_route, relative) = {
        let frontend = state.frontend_mut();
        frontend.set_pointer_cursor_visible(true);
        let scale = frontend.atlas_scale.max(f64::EPSILON);
        let delta = Point::from((delta.x / scale, delta.y / scale));
        let position = frontend.clamp_pointer(frontend.pointer_location + delta);
        let (target, focus_route) =
            resolve_pointer_motion_target(frontend, position, secure_locked, flutter_captured);
        let relative = RelativeMotionEvent {
            delta,
            delta_unaccel: Point::from((delta_unaccel.x / scale, delta_unaccel.y / scale)),
            time,
        };
        (position, target, focus_route, relative)
    };
    let routed = route_pointer_motion(state, position, target, time, Some(relative));
    focus_window_under_cursor(state, focus_route);
    routed
}

/// Pointer motion to a desktop position, in global logical coordinates.
pub(super) fn route_absolute_pointer_motion(
    state: &mut RuntimeState,
    position: Point<f64, Logical>,
    time: InputTime,
) -> bool {
    let secure_locked = state.secure_session_locked();
    let flutter_captured = state.flutter_input.pointer_captured();
    let (position, target, focus_route) = {
        let frontend = state.frontend_mut();
        frontend.set_pointer_cursor_visible(true);
        let position = frontend.clamp_pointer(position);
        let (target, focus_route) =
            resolve_pointer_motion_target(frontend, position, secure_locked, flutter_captured);
        (position, target, focus_route)
    };
    let routed = route_pointer_motion(state, position, target, time, None);
    focus_window_under_cursor(state, focus_route);
    routed
}

/// A scroll from any input backend, to the shell or the client under the
/// pointer. Returns whether clients need a flush.
pub(super) fn route_scroll<B: InputBackend, E: PointerAxisEvent<B>>(
    state: &mut RuntimeState,
    axis: &E,
) -> bool {
    let secure_locked = state.secure_session_locked();
    state.frontend_mut().set_pointer_cursor_visible(true);
    let pointer_grabbed = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer")
        .is_grabbed();
    let flutter_captured = state.flutter_input.pointer_captured();
    let flutter_target = {
        let frontend = state.frontend_mut();
        if secure_locked || flutter_captured {
            true
        } else if frontend.client_pointer_capture.is_some() {
            false
        } else {
            let position = frontend.pointer_location;
            frontend.input_route(position).is_none()
        }
    };
    if flutter_target && (secure_locked || !pointer_grabbed) {
        state.synchronize_flutter_pointer_position();
        let scroll_speed_factor = state.frontend().settings.touchpad().scroll_speed_factor;
        state
            .flutter_input
            .handle_pointer_axis(axis, scroll_speed_factor);
        false
    } else {
        state.flutter_input.finish_touchpad_pan();
        route_pointer_axis(state, axis);
        true
    }
}

pub(in super::super) fn route_pointer_motion(
    state: &mut RuntimeState,
    position: Point<f64, Logical>,
    target: PointerMotionTarget,
    time: InputTime,
    relative: Option<RelativeMotionEvent>,
) -> bool {
    let PointerMotionTarget {
        routed: routed_target,
        focus: under,
    } = target;
    super::super::clipboard_io::release_deferred_clipboard_capture(
        state,
        under.as_ref().map(|(surface, _)| &surface.0),
    );
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    if under.is_none() && pointer.current_focus().is_none() && !pointer.is_grabbed() {
        // Flutter owns this part of the scene and no Wayland client can
        // observe relative or absolute pointer traffic here. Once the leave
        // edge has cleared Smithay's focus, keep cursor state current without
        // constructing protocol events or consuming a serial per sample.
        {
            let frontend = state.frontend_mut();
            frontend.pointer_location = position;
            frontend.set_routed_pointer_target(routed_target);
        }
        deliver_routed_flutter_pointer_motion(state, routed_target);
        return false;
    }
    let blocked = pointer_constraint_blocks_motion(&pointer, &under, position, |surface| {
        pointer_constraint_reactivation_suppressed(state, surface)
    });
    if let Some(relative) = relative {
        let relative_focus = if blocked {
            pointer
                .current_focus()
                .map(|surface| (surface, Point::from((0.0, 0.0))))
        } else {
            under.clone()
        };
        pointer.relative_motion(state, relative_focus, &relative);
    }
    if blocked {
        pointer.frame(state);
        return true;
    }
    {
        let frontend = state.frontend_mut();
        frontend.pointer_location = position;
        frontend.set_routed_pointer_target(routed_target);
    }
    pointer.motion(
        state,
        under,
        &MotionEvent {
            location: position,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        },
    );
    pointer.frame(state);
    deliver_routed_flutter_pointer_motion(state, routed_target);
    true
}

pub(super) fn flutter_pointer_endpoint_is_synchronized(
    current: RoutedPointerTarget,
    desired: RoutedPointerTarget,
    lifecycle_active: bool,
    flutter_capture_active: bool,
) -> bool {
    if current != desired {
        return false;
    }
    match desired {
        RoutedPointerTarget::Flutter => lifecycle_active,
        RoutedPointerTarget::Client(_) => !lifecycle_active || flutter_capture_active,
    }
}

pub(crate) fn reconcile_flutter_pointer_route(state: &mut RuntimeState) {
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    if pointer.is_grabbed() {
        return;
    }
    let secure_locked = state.secure_session_locked();
    let flutter_captured = state.flutter_input.pointer_captured();
    let lifecycle_active = state.flutter_input.mouse_lifecycle_active();
    let (position, target, current_target, time) = {
        let frontend = state.frontend_mut();
        let position = frontend.pointer_location;
        let target = if secure_locked || (flutter_captured && !frontend.clipboard_drag_active) {
            PointerMotionTarget::FLUTTER
        } else if let Some(route) = frontend.client_pointer_capture.as_ref() {
            PointerMotionTarget::client(route, position)
        } else {
            let mut target = frontend.pointer_motion_target(position);
            if !frontend.pointer_cursor_visible {
                // A hidden cursor, which starts at the center of the screen
                // and is left behind by touch, is nowhere a client can see:
                // entering the window under its spot would show hover there.
                // The shell side is routed as before.
                target.focus = None;
            }
            target
        };
        (
            position,
            target,
            frontend.routed_pointer_target,
            InputTime::now(),
        )
    };
    if flutter_pointer_endpoint_is_synchronized(
        current_target,
        target.routed,
        lifecycle_active,
        flutter_captured,
    ) {
        return;
    }
    route_pointer_motion(state, position, target, time, None);
}

pub(super) fn pointer_constraint_blocks_motion<D>(
    pointer: &PointerHandle<D>,
    proposed_focus: &Option<(D::PointerFocus, Point<f64, Logical>)>,
    proposed_location: Point<f64, Logical>,
    reactivation_suppressed: impl FnOnce(&WlSurface) -> bool,
) -> bool
where
    D: smithay::input::SeatHandler
        + smithay::wayland::pointer_constraints::PointerConstraintsHandler
        + 'static,
    D::PointerFocus: WaylandFocus,
{
    let Some(current_focus) = pointer.current_focus() else {
        return false;
    };
    let Some(current_surface) = current_focus.wl_surface() else {
        return false;
    };
    // Evaluate before `with_pointer_constraint`: Smithay holds the surface's
    // `SurfaceData` mutex for the closure, and looking up the owning window via
    // `get_parent` inside it recursively locks the same mutex and deadlocks.
    let suppressed = reactivation_suppressed(&current_surface);
    with_pointer_constraint(&current_surface, pointer, |constraint| {
        let Some(constraint) = constraint else {
            return false;
        };
        if suppressed {
            // SUPER+Escape is an explicit user override. Even if Xwayland
            // replaces its constraint before the pointer leaves the game,
            // keep it inactive until a plain click acknowledges re-entry.
            constraint.deactivate();
            return false;
        }
        if !constraint.is_active() {
            // SUPER+A/TAB deliberately deactivates the client's constraint
            // before the shell overlay takes the pointer. Do not immediately
            // reactivate it while motion is trying to leave that surface.
            let remains_on_focused_surface = proposed_focus
                .as_ref()
                .is_some_and(|(surface, _)| surface == &current_focus);
            if !remains_on_focused_surface {
                return false;
            }
            constraint.activate();
        }
        match &*constraint {
            PointerConstraint::Locked(_) => true,
            PointerConstraint::Confined(_) => {
                let Some((surface, origin)) = proposed_focus else {
                    return true;
                };
                if surface != &current_focus {
                    return true;
                }
                constraint.region().is_some_and(|region| {
                    !region.contains((proposed_location - *origin).to_i32_round())
                })
            }
        }
    })
}

pub(super) fn pointer_constraint_reactivation_suppressed(
    state: &RuntimeState,
    surface: &WlSurface,
) -> bool {
    state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.pointer_constraint_released_for_surface(surface))
}

/// A wheel turned with a chord a shortcut names. The layout scrolls by as
/// much as the wheel turned; anything else happens once per step.
fn route_wheel_shortcut<B: InputBackend, E: PointerAxisEvent<B>>(
    state: &mut RuntimeState,
    event: &E,
) -> bool {
    if event.source() != AxisSource::Wheel || state.secure_session_locked() {
        return false;
    }
    let steps = |axis| {
        event
            .amount_v120(axis)
            .map(|v120| v120 / V120_UNITS_PER_WHEEL_STEP)
            .or_else(|| event.amount(axis).map(|angle| angle / WHEEL_ANGLE_PER_STEP))
            .unwrap_or(0.0)
    };
    let Some((wheel, steps)) = wheel_turn(steps(Axis::Horizontal), steps(Axis::Vertical)) else {
        return false;
    };
    let recording = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.shortcut_recording.listening());
    if recording {
        let taken = intercept_pointer_shortcut(state, wheel, true);
        return intercept_pointer_shortcut(state, wheel, false) || taken;
    }
    let Some(disposition) = state.native_escape_shortcut.peek(wheel) else {
        return false;
    };
    if !disposition.survives_shortcuts_inhibit()
        && state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.shortcuts_inhibit.active())
    {
        return false;
    }
    if let ShortcutDisposition::RequestScrollLayout { up } = disposition {
        let handled = scroll_layout_by_wheel_steps(state, up, steps);
        if handled {
            state.native_escape_shortcut.note_pointer_axis();
        }
        return handled;
    }
    // A chord with Super is one from its first movement on.
    state.native_escape_shortcut.note_pointer_axis();
    for _ in 0..state.native_escape_shortcut.turn_wheel(wheel, steps) {
        intercept_pointer_shortcut(state, wheel, true);
        intercept_pointer_shortcut(state, wheel, false);
    }
    true
}

pub(super) fn route_pointer_axis<B: InputBackend, E: PointerAxisEvent<B>>(
    state: &mut RuntimeState,
    event: &E,
) {
    if route_wheel_shortcut(state, event) {
        return;
    }
    let source = event.source();
    let horizontal_amount = event.amount(Axis::Horizontal);
    let vertical_amount = event.amount(Axis::Vertical);
    let horizontal_v120 = event.amount_v120(Axis::Horizontal);
    let vertical_v120 = event.amount_v120(Axis::Vertical);
    let scroll_speed_factor = state.frontend().settings.touchpad().scroll_speed_factor;
    let horizontal = logical_axis_scroll_delta(
        source,
        horizontal_amount,
        horizontal_v120,
        scroll_speed_factor,
    );
    let vertical =
        logical_axis_scroll_delta(source, vertical_amount, vertical_v120, scroll_speed_factor);
    let mut frame = AxisFrame::new(event.time()).source(source);
    if horizontal != 0.0 {
        frame = frame.value(Axis::Horizontal, horizontal);
        if let Some(v120) = horizontal_v120 {
            frame = frame.v120(Axis::Horizontal, v120 as i32);
        }
    }
    if vertical != 0.0 {
        frame = frame.value(Axis::Vertical, vertical);
        if let Some(v120) = vertical_v120 {
            frame = frame.v120(Axis::Vertical, v120 as i32);
        }
    }
    if source == AxisSource::Finger {
        if horizontal_amount == Some(0.0) {
            frame = frame.stop(Axis::Horizontal);
        }
        if vertical_amount == Some(0.0) {
            frame = frame.stop(Axis::Vertical);
        }
    }
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    pointer.axis(state, frame);
    pointer.frame(state);
}

/// End the active XDG popup grab before a press on another client's surface.
///
/// Smithay's popup pointer grab would dismiss the popup chain itself, but only
/// while it still owns the press, so the press would reach its client without
/// the activation an ordinary press receives. Returns whether the grab ended.
fn dismiss_foreign_popup_grab(
    state: &mut RuntimeState,
    pointer: &PointerHandle<RuntimeState>,
    surface: &WlSurface,
    serial: Serial,
    time: InputTime,
) -> bool {
    let Some(mut grab) = state.frontend_mut().client_popup_grab.take() else {
        return false;
    };
    if grab.has_ended() || !pointer.has_grab(grab.serial()) {
        return false;
    }
    let owner = grab
        .current_grab()
        .and_then(|focus| focus.wl_surface().and_then(|surface| surface.client()));
    if owner.is_some() && owner == surface.client() {
        state.frontend_mut().client_popup_grab = Some(grab);
        return false;
    }
    grab.ungrab(PopupUngrabStrategy::All);
    pointer.unset_grab(state, serial, time);
    true
}

/// Focus follows the cursor (`layout.focusFollowsCursor`): entering another
/// window activates it as a click would. That raises it too, because a client
/// never holds the keyboard under another visible window. Only an idle
/// pointer moves the focus: no button held, no grab or capture, the shell not
/// holding the keyboard, the session not locked. Leaving windows for the
/// shell or the desktop keeps the focus where it is.
fn focus_window_under_cursor(
    state: &mut RuntimeState,
    route_update: Option<Option<ClientInputRoute>>,
) {
    let Some(route) = route_update else {
        return;
    };
    let idle = !state.secure_session_locked() && !state.flutter_input.pointer_captured() && {
        let frontend = state.frontend();
        frontend.client_pointer_capture.is_none()
            && frontend.wayland_pointer_buttons.is_empty()
            && !frontend.shell_captures_keyboard()
            && !frontend
                .seat
                .get_pointer()
                .is_some_and(|pointer| pointer.is_grabbed())
            && !frontend
                .seat
                .get_keyboard()
                .is_some_and(|keyboard| keyboard.is_grabbed())
    };
    if !idle {
        return;
    }
    let entered = route.as_ref().map(|route| route.region.window_id);
    {
        let frontend = state.frontend_mut();
        if entered == frontend.cursor_entered_window {
            return;
        }
        frontend.cursor_entered_window = entered;
    }
    let Some(route) = route else {
        return;
    };
    if activate_client_route(state, &route, SERIAL_COUNTER.next_serial()) {
        state.scene_sync.mark_dirty();
    }
}

pub(super) fn activate_client_route(
    state: &mut RuntimeState,
    route: &ClientInputRoute,
    serial: Serial,
) -> bool {
    let Some(target_window) = route.window.as_ref() else {
        if let Some(layer_root) = route.layer_root.as_ref() {
            let keyboard_focus = state
                .frontend()
                .layer_keyboard_focus_for_surface(layer_root);
            if let Some(keyboard_focus) = keyboard_focus {
                let keyboard = state
                    .frontend()
                    .seat
                    .get_keyboard()
                    .expect("seat has no keyboard");
                if keyboard.current_focus().as_ref() != Some(&keyboard_focus) {
                    request_keyboard_focus(state, &keyboard, Some(keyboard_focus), serial);
                }
            }
        }
        // Input-method candidate surfaces receive pointer/touch input without
        // stealing the keyboard focus from the editor they serve. Layer-shell
        // surfaces use their committed keyboard-interactivity mode above.
        return false;
    };
    let keyboard = state
        .frontend()
        .seat
        .get_keyboard()
        .expect("seat has no keyboard");
    let Some(keyboard_focus) = state.frontend().keyboard_focus_for_window(target_window) else {
        // Client-owned popup windows still receive the pointer/touch event,
        // but must not replace their managed owner's activation or focus.
        return false;
    };
    let scene_changed = {
        let frontend = state.frontend_mut();
        let mut changed = frontend.space.elements().next_back() != Some(target_window);
        // Always offer the raise to XWM too: Space may already be correct
        // while Xwayland's independent X stack is stale.
        frontend.raise_window(target_window, true);
        for window in frontend.space.elements() {
            let activation_changed = window.set_activated(window == target_window);
            changed |= activation_changed;
            if activation_changed && let Some(toplevel) = window.toplevel() {
                toplevel.send_pending_configure();
            }
        }
        changed
    };
    if keyboard.current_focus().as_ref() != Some(&keyboard_focus) {
        request_keyboard_focus(state, &keyboard, Some(keyboard_focus), serial);
        state
            .window_events
            .pending
            .push(PendingWindowEvent::Activated(route.region.window_id));
    }
    scene_changed
}

pub(in super::super) fn release_client_geometry_for_shell_grab(
    state: &mut RuntimeState,
    window: &smithay::desktop::Window,
) {
    let was_maximized = state
        .frontend()
        .managed_window_presentation(window)
        .maximized;
    let client_constraints_cleared =
        super::super::window_management::clear_client_geometry_constraints(window);

    let target = {
        let frontend = state.frontend_mut();
        // The layout owns a tiled window's geometry and places it again below.
        // The geometry it had before it was tiled is kept for when it leaves
        // the layout and is never its size meanwhile: told that size first, a
        // client that draws every configure showed one frame at it.
        let layout_managed = frontend.window_is_layout_managed(window);
        let root = frontend.window_root_surface(window);
        let (restore, shell_owned) = root.as_ref().map_or((None, false), |surface| {
            let surface_id = surface.id();
            let presentation = frontend.take_shell_presentation(&surface_id);
            let shell_owned = presentation.is_some();
            if !layout_managed && was_maximized {
                // The drag takes over the maximized rectangle. Only an explicit
                // restore should apply the saved normal rectangle.
                frontend.clear_restore_geometry(&surface_id);
            }
            if layout_managed || was_maximized {
                return (Some(frontend.window_geometry_target(window)), shell_owned);
            }
            let restore = presentation
                .map(|presentation| presentation.normal_geometry())
                .or_else(|| {
                    frontend
                        .window_record_for_surface(&surface_id)
                        .and_then(|record| record.layout_restore_geometry)
                })
                .or_else(|| frontend.take_restore_geometry(&surface_id));
            (restore, shell_owned)
        });
        if let Some(restore) = restore {
            frontend.set_window_geometry_target(window, restore);
            Some(restore)
        } else if client_constraints_cleared || shell_owned {
            Some(frontend.window_geometry_target(window))
        } else {
            None
        }
    };
    let Some(target) = target else {
        return;
    };
    // A tiled window's client is told only where the layout puts it.
    let frontend = state.frontend_mut();
    let target = if frontend.window_is_layout_managed(window) {
        frontend.arrange_layout_windows();
        frontend.window_geometry_target(window)
    } else {
        target
    };
    if let Some(window) = super::super::managed_window::ManagedWindow::new(window) {
        window.prepare_shell_geometry(target);
    }
    state.scene_sync.mark_dirty();
}

pub(super) fn begin_local_super_pointer_grab(
    state: &mut RuntimeState,
    region: InputWindowRegion,
    action: SuperPointerAction,
    button: u32,
    serial: Serial,
) -> bool {
    if region.geometry_locked() {
        return false;
    }
    let Some((position, geometry)) = state.wayland.as_ref().and_then(|frontend| {
        frontend
            .local_flutter_window_geometry(region.window_id)
            .map(|geometry| (frontend.pointer_location, geometry))
    }) else {
        return false;
    };
    if !super::super::window_management::activate_local_flutter_window(state, region.window_id) {
        return false;
    }
    if matches!(action, SuperPointerAction::Move) {
        state.frontend_mut().queue_drag_position(position);
    }
    super::super::window_management::queue_local_flutter_window_placement(
        state,
        region.window_id,
        WindowPlacementPhase::Begin,
        match action {
            SuperPointerAction::Move => WindowPlacementChange::Move,
            SuperPointerAction::Resize => WindowPlacementChange::Resize,
        },
    );
    let start_data = GrabStartData {
        focus: None,
        button,
        location: position,
    };
    let grab = match action {
        SuperPointerAction::Move => {
            LocalFlutterWindowGrab::new_move(start_data, region.window_id, geometry)
        }
        SuperPointerAction::Resize => {
            let global_geometry = Rectangle::new(
                Point::from((geometry.x.round() as i32, geometry.y.round() as i32)),
                (
                    geometry.width.round() as i32,
                    geometry.height.round() as i32,
                )
                    .into(),
            );
            let edge = resize_edge_for_geometry(position, global_geometry);
            let edges = ResizeEdges::from_xdg(edge).expect("corner is a valid resize edge");
            LocalFlutterWindowGrab::new_resize(start_data, region.window_id, geometry, edges)
        }
    };
    state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer")
        .set_grab(state, grab, serial, Focus::Clear);
    true
}

pub(super) fn begin_super_pointer_grab(
    state: &mut RuntimeState,
    route: &ClientInputRoute,
    action: SuperPointerAction,
    button: u32,
    serial: Serial,
) -> bool {
    let Some(window) = route.window.clone() else {
        return false;
    };
    // The published fullscreen state suppresses SUPER+LMB/RMB. Every other
    // client or shell geometry constraint is released before selecting the
    // common managed-layout or floating grab implementation.
    if route.region.geometry_locked() {
        return false;
    }
    let layout_managed = state.frontend().window_is_layout_managed(&window);
    if layout_managed || matches!(action, SuperPointerAction::Resize) {
        release_client_geometry_for_shell_grab(state, &window);
    }
    let layout_managed = state.frontend().window_is_layout_managed(&window);
    if layout_managed {
        let (position, geometry) = {
            let frontend = state.frontend();
            (
                frontend.pointer_location,
                frontend.window_geometry_target(&window),
            )
        };
        let start_data = GrabStartData {
            focus: Some(route.focus_at(position)),
            button,
            location: position,
        };
        activate_client_route(state, route, serial);
        state
            .frontend_mut()
            .set_compositor_pointer_grab_active(true);
        super::super::queue_transient_window_placement(
            state,
            &window,
            geometry,
            WindowPlacementPhase::Begin,
            match action {
                SuperPointerAction::Move => WindowPlacementChange::Move,
                SuperPointerAction::Resize => WindowPlacementChange::Resize,
            },
        );
        let pointer = state
            .frontend()
            .seat
            .get_pointer()
            .expect("seat has no pointer");
        match action {
            SuperPointerAction::Move => pointer.set_grab(
                state,
                TileMoveGrab::new(start_data, window, geometry),
                serial,
                Focus::Clear,
            ),
            SuperPointerAction::Resize => {
                // Both physical axes are interactive. The layout decides whether
                // this is a shared boundary or a lone tile's trailing cross edge.
                let edges = LayoutResizeEdges::from_pointer(position, geometry, None);
                pointer.set_grab(
                    state,
                    TileResizeGrab::new(start_data, window, edges),
                    serial,
                    Focus::Clear,
                );
            }
        }
        return true;
    }
    let (position, initial_location, geometry) = {
        let frontend = state.frontend();
        (
            frontend.pointer_location,
            frontend.space.element_location(&window).unwrap_or_default(),
            frontend.window_geometry_target(&window),
        )
    };
    let start_data = GrabStartData {
        focus: Some(route.focus_at(position)),
        button,
        location: position,
    };

    activate_client_route(state, route, serial);
    state
        .frontend_mut()
        .set_compositor_pointer_grab_active(true);
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    match action {
        SuperPointerAction::Move => {
            let pending_restore =
                super::super::window_management::deferred_move_restore(state.frontend(), &window);
            if pending_restore.is_none() {
                state.frontend_mut().queue_drag_position(position);
                super::super::queue_window_placement(
                    state,
                    &window,
                    geometry,
                    WindowPlacementPhase::Begin,
                    WindowPlacementChange::Move,
                );
            }
            pointer.set_grab(
                state,
                MoveSurfaceGrab::new_compositor(
                    start_data,
                    window,
                    initial_location,
                    pending_restore,
                ),
                serial,
                Focus::Clear,
            );
        }
        SuperPointerAction::Resize => {
            let edge = resize_edge_for_geometry(position, geometry);
            let edges = ResizeEdges::from_xdg(edge).expect("corner is a valid resize edge");
            super::super::queue_window_placement(
                state,
                &window,
                geometry,
                WindowPlacementPhase::Begin,
                WindowPlacementChange::Resize,
            );
            let prepared = state.wayland.as_ref().is_some_and(|frontend| {
                if !frontend.window_accepts_grab_updates(&window) {
                    return false;
                }
                frontend.prepare_window_interactive_resize(&window, geometry.size, false);
                true
            });
            if !prepared {
                state
                    .frontend_mut()
                    .set_compositor_pointer_grab_active(false);
                return false;
            }
            pointer.set_grab(
                state,
                ResizeSurfaceGrab::new_compositor(
                    start_data,
                    window,
                    edges,
                    initial_location,
                    geometry.size,
                ),
                serial,
                Focus::Clear,
            );
        }
    }
    true
}

/// Starts a compositor-owned move or resize of `window_id` from the pointer
/// press the shell holds: the press went down on something the shell draws,
/// a title bar or a border, and the shell asks for the window to follow.
///
/// `edges` (`WINDOW_RESIZE_*`) makes it a resize. Flutter keeps the press it
/// began with and is told when the button comes up, so its own gesture ends
/// normally; the window itself has one writer for the whole drag, this grab.
pub(in super::super) fn begin_shell_window_grab(
    state: &mut RuntimeState,
    window_id: u64,
    edges: Option<u32>,
) -> bool {
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    if state.secure_session_locked()
        || pointer.is_grabbed()
        || state.frontend().clipboard_drag_active
        || state.frontend().shell_window_grab_active
    {
        warn!(
            window_id,
            "refused a shell window drag: the pointer is not free"
        );
        return false;
    }
    let edges = match edges {
        None => None,
        Some(edges) => {
            let Some(edges) = xdg_toplevel::ResizeEdge::try_from(edges)
                .ok()
                .and_then(ResizeEdges::from_xdg)
            else {
                return false;
            };
            Some(edges)
        }
    };
    let change = if edges.is_some() {
        WindowPlacementChange::Resize
    } else {
        WindowPlacementChange::Move
    };
    // A drag starts from what the shell holds: the primary button, or failing
    // that its latest contact, which then drives the grab as the button would.
    let (press, touch_slot) = {
        let frontend = state.frontend();
        let button = state
            .flutter_input
            .pointer_captured()
            .then_some(frontend.flutter_pointer_press)
            .flatten();
        let touch = frontend
            .flutter_touch_press
            .filter(|touch| frontend.flutter_touch_slots.contains(&touch.slot));
        match (button, touch) {
            (Some(press), _) => (press, None),
            (None, Some(touch)) => (
                FlutterPointerPress {
                    button: BTN_LEFT,
                    serial: SERIAL_COUNTER.next_serial(),
                    time: touch.time,
                    location: touch.location,
                },
                Some(touch.slot),
            ),
            (None, None) => {
                // The other buttons have no press to hand over.
                warn!(
                    window_id,
                    "refused a shell window drag: the shell holds no primary press or touch"
                );
                return false;
            }
        }
    };
    let serial = press.serial;
    let local = state.frontend().is_local_flutter_window(window_id);

    // Everything that can still refuse is decided before the press is taken.
    enum Target {
        Local(super::super::super::wire::WindowGeometry),
        Tiled(smithay::desktop::Window, Rectangle<i32, Logical>),
        Floating(
            smithay::desktop::Window,
            Point<i32, Logical>,
            Rectangle<i32, Logical>,
        ),
    }
    let target = if local {
        let Some(geometry) = state.frontend().local_flutter_window_geometry(window_id) else {
            return false;
        };
        Target::Local(geometry)
    } else {
        let Some(window) = state.frontend().window_for_id(window_id) else {
            warn!(window_id, "refused a shell window drag of a stale window");
            return false;
        };
        {
            let frontend = state.frontend();
            // Fullscreen and compositor-owned viewports do not move.
            if frontend.managed_window_presentation(&window).fullscreen
                || frontend.exact_window_geometry(&window).is_some()
                || frontend.mobile_window_geometry(&window).is_some()
            {
                return false;
            }
        }
        let layout_managed = state.frontend().window_is_layout_managed(&window);
        if layout_managed || edges.is_some() {
            release_client_geometry_for_shell_grab(state, &window);
        }
        let frontend = state.frontend();
        let geometry = frontend.window_geometry_target(&window);
        if frontend.window_is_layout_managed(&window) {
            Target::Tiled(window, geometry)
        } else {
            if edges.is_some() && !frontend.window_accepts_grab_updates(&window) {
                return false;
            }
            let location = frontend.space.element_location(&window).unwrap_or_default();
            Target::Floating(window, location, geometry)
        }
    };

    state.frontend_mut().flutter_pointer_press = None;
    match &target {
        Target::Local(_) => {
            if !super::super::window_management::activate_local_flutter_window(state, window_id) {
                return false;
            }
        }
        Target::Tiled(window, _) | Target::Floating(window, _, _) => {
            super::super::window_management::activate_window(state, window, serial);
        }
    }
    // Shell-owned pointer presses deliberately do not enter Smithay's seat
    // state. Seed the press now so the grab can tell when it is released.
    pointer.button(
        state,
        &ButtonEvent {
            button: press.button,
            state: ButtonState::Pressed,
            serial,
            time: press.time,
        },
    );
    let start_data = GrabStartData {
        focus: None,
        button: press.button,
        location: press.location,
    };
    state.frontend_mut().shell_window_grab_active = true;
    if let Some(slot) = touch_slot {
        // The contact is the grab's from here on. The shell sees it cancelled,
        // so none of its gestures goes on beside the drag.
        let frontend = state.frontend_mut();
        frontend.flutter_touch_press = None;
        frontend.flutter_touch_slots.remove(&slot);
        frontend.shell_touch_grab_slot = Some(slot);
        state.flutter_input.cancel_touch_slots(&[slot]);
    }
    match target {
        Target::Local(geometry) => {
            if edges.is_none() {
                state.frontend_mut().queue_drag_position(press.location);
            }
            super::super::window_management::queue_local_flutter_window_placement(
                state,
                window_id,
                WindowPlacementPhase::Begin,
                change,
            );
            let grab = match edges {
                None => LocalFlutterWindowGrab::new_move(start_data, window_id, geometry),
                Some(edges) => {
                    LocalFlutterWindowGrab::new_resize(start_data, window_id, geometry, edges)
                }
            };
            pointer.set_grab(state, grab, serial, Focus::Clear);
        }
        Target::Tiled(window, geometry) => {
            state
                .frontend_mut()
                .set_compositor_pointer_grab_active(true);
            super::super::queue_transient_window_placement(
                state,
                &window,
                geometry,
                WindowPlacementPhase::Begin,
                change,
            );
            match edges {
                None => pointer.set_grab(
                    state,
                    TileMoveGrab::new(start_data, window, geometry),
                    serial,
                    Focus::Clear,
                ),
                // The layout decides which boundary the pointer drives.
                Some(_) => {
                    let edges = LayoutResizeEdges::from_pointer(press.location, geometry, None);
                    pointer.set_grab(
                        state,
                        TileResizeGrab::new(start_data, window, edges),
                        serial,
                        Focus::Clear,
                    );
                }
            }
        }
        Target::Floating(window, location, geometry) => {
            state
                .frontend_mut()
                .set_compositor_pointer_grab_active(true);
            match edges {
                None => {
                    let pending_restore = super::super::window_management::deferred_move_restore(
                        state.frontend(),
                        &window,
                    );
                    if pending_restore.is_none() {
                        state.frontend_mut().queue_drag_position(press.location);
                        super::super::queue_window_placement(
                            state,
                            &window,
                            geometry,
                            WindowPlacementPhase::Begin,
                            change,
                        );
                    }
                    pointer.set_grab(
                        state,
                        MoveSurfaceGrab::new_compositor(
                            start_data,
                            window,
                            location,
                            pending_restore,
                        ),
                        serial,
                        Focus::Clear,
                    );
                }
                Some(edges) => {
                    super::super::queue_window_placement(
                        state,
                        &window,
                        geometry,
                        WindowPlacementPhase::Begin,
                        change,
                    );
                    state.frontend().prepare_window_interactive_resize(
                        &window,
                        geometry.size,
                        false,
                    );
                    pointer.set_grab(
                        state,
                        ResizeSurfaceGrab::new_compositor(
                            start_data,
                            window,
                            edges,
                            location,
                            geometry.size,
                        ),
                        serial,
                        Focus::Clear,
                    );
                }
            }
        }
    }
    pointer.frame(state);
    state.scene_sync.mark_dirty();
    true
}

pub(in super::super) fn route_pointer_button(
    state: &mut RuntimeState,
    button_code: u32,
    button_state: ButtonState,
    time: InputTime,
) -> bool {
    let secure_locked = state.secure_session_locked();
    let serial = SERIAL_COUNTER.next_serial();
    state.frontend_mut().set_pointer_cursor_visible(true);
    state
        .native_escape_shortcut
        .note_pointer_button(button_state == ButtonState::Pressed);
    if retired_pointer_button_consumes_transition(
        &mut state.frontend_mut().retired_pointer_buttons,
        button_code,
        button_state,
    ) {
        return true;
    }
    if is_shortcut_button(button_code)
        && intercept_pointer_shortcut(state, button_code, button_state == ButtonState::Pressed)
    {
        return true;
    }
    let pointer = state
        .frontend()
        .seat
        .get_pointer()
        .expect("seat has no pointer");
    let pointer_grabbed = pointer.is_grabbed();
    let flutter_captured = state.flutter_input.pointer_captured();
    let clipboard_drag_active = state.frontend().clipboard_drag_active;
    let (target, local_window_region) = {
        let frontend = state.frontend_mut();
        let target = if secure_locked || (flutter_captured && !frontend.clipboard_drag_active) {
            InputTarget::Flutter
        } else if let Some(route) = frontend.client_pointer_capture.clone() {
            InputTarget::Client(route)
        } else {
            let position = frontend.pointer_location;
            frontend.input_target(position)
        };
        let local_window_region =
            if !secure_locked && !flutter_captured && matches!(&target, InputTarget::Flutter) {
                frontend.local_flutter_window_region_at(frontend.pointer_location)
            } else {
                None
            };
        (target, local_window_region)
    };
    let pointer_grabbed = if pointer_grabbed
        && button_state == ButtonState::Pressed
        && let InputTarget::Client(route) = &target
    {
        !dismiss_foreign_popup_grab(state, &pointer, &route.surface, serial, time)
    } else {
        pointer_grabbed
    };
    let client_held_button = state
        .frontend()
        .client_pointer_buttons
        .contains(&button_code);
    if button_state == ButtonState::Released {
        state
            .frontend_mut()
            .forget_client_pointer_button(button_code);
    }
    // Secondary mouse clicks over a shared grid widget route to Flutter so
    // desktop/tablet pointer users can enter the widget resize/configure frame.
    let target = if !secure_locked
        && !pointer_grabbed
        && button_code == BTN_RIGHT
        && !client_held_button
        && matches!(
            &target,
            InputTarget::Client(route)
                if route.widget_id.is_some() && route.region.shared_touch()
        ) {
        InputTarget::Flutter
    } else {
        target
    };
    // SUPER is compositor-owned and deliberately never enters the
    // client-facing seat state. Use the native physical-key tracker
    // for compositor pointer chords instead of Smithay's modifiers.
    let logo = state.native_escape_shortcut.super_pressed();
    let super_action = super_pointer_action(logo, button_code);
    let began_super_grab = if !pointer_grabbed
        && button_state == ButtonState::Pressed
        && let Some(action) = super_action
    {
        match (&target, local_window_region) {
            (InputTarget::Client(route), _) => {
                begin_super_pointer_grab(state, route, action, button_code, serial)
            }
            (InputTarget::Flutter, Some(region)) => {
                begin_local_super_pointer_grab(state, region, action, button_code, serial)
            }
            _ => false,
        }
    } else {
        false
    };
    if began_super_grab {
        update_pressed_buttons(
            &mut state.frontend_mut().wayland_pointer_buttons,
            button_code,
            ButtonState::Pressed,
        );
        pointer.button(
            state,
            &ButtonEvent {
                button: button_code,
                state: ButtonState::Pressed,
                serial,
                time: time,
            },
        );
        pointer.frame(state);
        state.scene_sync.mark_dirty();
        return true;
    }
    if !logo
        && button_state == ButtonState::Pressed
        && let InputTarget::Client(route) = &target
        && state
            .frontend_mut()
            .resume_pointer_constraint_for_route(route)
    {
        state.scene_sync.mark_dirty();
    }
    let mut scene_changed = false;
    if button_state == ButtonState::Pressed
        && matches!(&target, InputTarget::Client(_))
        && state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.input_layout.as_ref())
            .is_some_and(InputLayoutSnapshot::observes_client_pointer_presses)
    {
        state.queue_shell_action(
            super::super::super::wire::ShellAction::ClientPointerPressed,
            None,
        );
    }
    if matches!(&target, InputTarget::Flutter) {
        let frontend = state.frontend_mut();
        match button_state {
            ButtonState::Pressed if button_code == BTN_LEFT => {
                frontend.flutter_pointer_press = Some(FlutterPointerPress {
                    button: button_code,
                    serial,
                    time: time,
                    location: frontend.pointer_location,
                });
            }
            ButtonState::Released
                if frontend
                    .flutter_pointer_press
                    .is_some_and(|press| press.button == button_code) =>
            {
                frontend.flutter_pointer_press = None;
            }
            _ => {}
        }
    }
    if button_state == ButtonState::Released
        && state.frontend().shell_touch_grab_slot.is_none()
        && std::mem::take(&mut state.frontend_mut().shell_window_grab_active)
        && pointer_grabbed
        && !secure_locked
    {
        // The grab consumes this release. Flutter still holds the press the
        // drag began with; without its release the shell's gesture, and its
        // pointer capture, would never end.
        state.synchronize_flutter_pointer_position();
        state
            .flutter_input
            .handle_pointer_button(button_code, button_state);
    }
    if clipboard_drag_active && button_state == ButtonState::Released {
        // A compositor-owned DnD grab still mirrors the terminal
        // release into Flutter. This completes the original shell
        // gesture so its card preview can settle instead of being
        // abandoned when Smithay receives the actual drop.
        state.synchronize_flutter_pointer_position();
        state
            .flutter_input
            .handle_pointer_button(button_code, button_state);
        state.frontend_mut().set_clipboard_drag_active(false);
    }
    match target {
        InputTarget::Flutter if secure_locked || !pointer_grabbed => {
            state.synchronize_flutter_pointer_position();
            state
                .flutter_input
                .handle_pointer_button(button_code, button_state);
            false
        }
        target => {
            if button_state == ButtonState::Pressed
                && let InputTarget::Client(route) = &target
            {
                let frontend = state.frontend_mut();
                if let Some(widget_id) = route.widget_id {
                    frontend.widgets.note_input_serial(
                        widget_id,
                        serial,
                        std::time::Instant::now(),
                    );
                }
                frontend.remember_client_pointer_press(route, serial, button_code);
                if !pointer_grabbed {
                    frontend.client_pointer_capture = Some(route.clone());
                    frontend.client_pointer_buttons.insert(button_code);
                    scene_changed = activate_client_route(state, route, serial);
                }
            }
            update_pressed_buttons(
                &mut state.frontend_mut().wayland_pointer_buttons,
                button_code,
                button_state,
            );
            pointer.button(
                state,
                &ButtonEvent {
                    button: button_code,
                    state: button_state,
                    serial,
                    time: time,
                },
            );
            pointer.frame(state);
            if button_state == ButtonState::Released {
                let frontend = state.frontend_mut();
                frontend.client_pointer_buttons.remove(&button_code);
                if frontend.client_pointer_buttons.is_empty() && !pointer.is_grabbed() {
                    frontend.client_pointer_capture = None;
                }
            }
            if scene_changed {
                state.scene_sync.mark_dirty();
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::input::{Seat, SeatHandler, SeatState};
    use smithay::reexports::wayland_protocols::wp::pointer_constraints::zv1::server::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
    use smithay::reexports::wayland_server::backend::ClientData;
    use smithay::reexports::wayland_server::protocol::wl_compositor::WlCompositor;
    use smithay::reexports::wayland_server::{Client, Display, Resource};
    use smithay::wayland::GlobalData;
    use smithay::wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState};
    use smithay::wayland::pointer_constraints::{PointerConstraintsHandler, PointerConstraintsState};
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    struct ConstraintTestState {
        compositor: CompositorState,
        seat_state: SeatState<Self>,
        _constraints: PointerConstraintsState,
        surface: Option<WlSurface>,
    }

    #[derive(Default)]
    struct TestClient(CompositorClientState);
    impl ClientData for TestClient {}

    impl CompositorHandler for ConstraintTestState {
        fn compositor_state(&mut self) -> &mut CompositorState {
            &mut self.compositor
        }

        fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
            &client.get_data::<TestClient>().unwrap().0
        }

        fn new_surface(&mut self, surface: &WlSurface) {
            self.surface = Some(surface.clone());
        }

        fn commit(&mut self, _: &WlSurface) {}
    }

    impl SeatHandler for ConstraintTestState {
        type KeyboardFocus = WlSurface;
        type PointerFocus = WlSurface;
        type TouchFocus = WlSurface;

        fn seat_state(&mut self) -> &mut SeatState<Self> {
            &mut self.seat_state
        }
    }

    impl PointerConstraintsHandler for ConstraintTestState {
        fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.activate();
                }
            });
        }

        fn cursor_position_hint(
            &mut self,
            _: &WlSurface,
            _: &PointerHandle<Self>,
            _: Point<f64, Logical>,
        ) {
        }
    }

    smithay::delegate_dispatch2!(ConstraintTestState);

    #[test]
    fn pointer_constraint_suppression_does_not_deadlock_on_surface_parent_lookup() {
        let (done, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut display = Display::<ConstraintTestState>::new().unwrap();
            let mut handle = display.handle();
            let mut seat_state = SeatState::<ConstraintTestState>::new();
            let mut seat: Seat<ConstraintTestState> = seat_state.new_wl_seat(&handle, "seat0");
            let pointer = seat.add_pointer();
            let mut state = ConstraintTestState {
                compositor: CompositorState::new::<ConstraintTestState>(&handle),
                seat_state,
                _constraints: PointerConstraintsState::new::<ConstraintTestState>(&handle),
                surface: None,
            };

            let (mut writer, reader) = UnixStream::pair().unwrap();
            let client = handle
                .insert_client(reader, Arc::new(TestClient::default()))
                .unwrap();
            let compositor = client
                .create_resource::<WlCompositor, _, ConstraintTestState>(&handle, 6, GlobalData)
                .unwrap();
            let constraints = client
                .create_resource::<ZwpPointerConstraintsV1, _, ConstraintTestState>(
                    &handle, 1, GlobalData,
                )
                .unwrap();

            fn send(writer: &mut UnixStream, words: &[u32]) {
                for word in words {
                    writer.write_all(&word.to_ne_bytes()).unwrap();
                }
            }

            // wl_display(1).get_registry(id=2)
            send(&mut writer, &[1, (12_u32 << 16) | 1, 2]);
            // wl_registry(2).bind(name=1 "wl_seat", version=5, new_id=3)
            let iface = b"wl_seat\0";
            let mut bind = vec![
                2,
                (((4 + 4 + 4 + 4 + iface.len() + 4 + 4) as u32) << 16),
                1,
                iface.len() as u32,
            ];
            for chunk in iface.chunks_exact(4) {
                bind.push(u32::from_ne_bytes(chunk.try_into().unwrap()));
            }
            bind.push(5);
            bind.push(3);
            send(&mut writer, &bind);
            // wl_compositor.create_surface(id=4)
            send(
                &mut writer,
                &[compositor.id().protocol_id(), 12_u32 << 16, 4],
            );
            // wl_seat(3).get_pointer(id=5)
            send(&mut writer, &[3, 12_u32 << 16, 5]);
            // zwp_pointer_constraints_v1.lock_pointer(id=6, surface=4, pointer=5, region=0, lifetime=2)
            send(
                &mut writer,
                &[
                    constraints.id().protocol_id(),
                    (28_u32 << 16) | 1,
                    6,
                    4,
                    5,
                    0,
                    2,
                ],
            );
            display.dispatch_clients(&mut state).unwrap();

            let surface = state
                .surface
                .clone()
                .expect("create_surface was dispatched");
            let was_active = with_pointer_constraint(&surface, &pointer, |constraint| {
                constraint.is_some_and(|c| c.is_active())
            });
            assert!(
                was_active,
                "lock_pointer constraint must be created and active"
            );
            let focus = Some((surface.clone(), Point::from((0.0, 0.0))));
            pointer.motion(
                &mut state,
                focus.clone(),
                &MotionEvent {
                    location: Point::from((10.0, 10.0)),
                    serial: SERIAL_COUNTER.next_serial(),
                    time: InputTime::now(),
                },
            );

            // Mirror `pointer_constraint_released_for_surface` -> `get_parent(surface)`:
            // if evaluated inside `with_pointer_constraint`, Smithay's surface lock
            // self-deadlocks immediately on this thread.
            let blocked = pointer_constraint_blocks_motion(
                &pointer,
                &focus,
                Point::from((12.0, 10.0)),
                |focused| {
                    assert!(get_parent(focused).is_none());
                    true
                },
            );
            assert!(!blocked);
            let still_active = with_pointer_constraint(&surface, &pointer, |constraint| {
                constraint.is_some_and(|c| c.is_active())
            });
            assert!(!still_active);
            done.send(()).unwrap();
        });
        result
            .recv_timeout(Duration::from_secs(2))
            .expect("pointer_constraint_blocks_motion deadlocked re-entering Smithay surface lock");
        worker.join().unwrap();
    }
}
