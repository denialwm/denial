//! Graphics-tablet device lifecycle, output mapping, and tablet-v2 dispatch.

use super::*;

use smithay::backend::input::{
    InputTime, ProximityState, TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent,
    TabletToolTipEvent, TabletToolTipState,
};
use smithay::input::tablet::tool::{
    AxisFrame, ButtonEvent as ToolButtonEvent, DownEvent as ToolDownEvent,
    MotionEvent as ToolMotionEvent, ProximityInEvent, ProximityOutEvent, TabletToolHandle,
    UpEvent as ToolUpEvent,
};
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait};
use smithay::input::touch::{
    DownEvent as TouchDownEvent, MotionEvent as TouchMotionEvent, UpEvent as TouchUpEvent,
};
use smithay::reexports::wayland_server::Resource;

/// Virtual touch slot used when the focused client does not bind
/// `zwp_tablet_v2`. Kept far above libinput's finger slots and
/// `trigger_touch::TRIGGER_SLOT_BASE` (0x1000).
const STYLUS_TOUCH_SLOT: i32 = 0x2000;

#[derive(Clone, Copy)]
struct TabletOutputMapping {
    bounds: Rectangle<i32, Logical>,
    transform: OutputTransform,
}

fn preferred_tablet_output_index(
    associated_output: Option<&str>,
    retained_output: Option<&str>,
    pointer: Point<i32, Logical>,
    outputs: &[(&str, Rectangle<i32, Logical>)],
) -> Option<usize> {
    associated_output
        .and_then(|name| outputs.iter().position(|(candidate, _)| *candidate == name))
        .or_else(|| {
            retained_output
                .and_then(|name| outputs.iter().position(|(candidate, _)| *candidate == name))
        })
        .or_else(|| {
            outputs
                .iter()
                .position(|(_, geometry)| geometry.contains(pointer))
        })
        .or((!outputs.is_empty()).then_some(0))
}

fn tablet_output_mapping(
    frontend: &mut WaylandFrontend,
    device: &LibinputDevice,
) -> Option<TabletOutputMapping> {
    if let Some(output) = frontend
        .tablet_output_mappings
        .get(device.sysname())
        .and_then(|connector| {
            frontend
                .outputs
                .iter()
                .find(|output| &output.connector == connector)
        })
    {
        return Some(TabletOutputMapping {
            bounds: output.logical_geometry,
            transform: output.transform,
        });
    }

    let device_id = device.sysname().to_owned();
    let associated_output = device.output_name().map(|name| name.into_owned());
    let retained_output = frontend.tablet_output_mappings.get(&device_id).cloned();
    let pointer = frontend.pointer_location.to_i32_round();
    let candidates = frontend
        .outputs
        .iter()
        .map(|output| (output.connector.as_str(), output.logical_geometry))
        .collect::<Vec<_>>();
    let index = preferred_tablet_output_index(
        associated_output.as_deref(),
        retained_output.as_deref(),
        pointer,
        &candidates,
    )?;
    let output = &frontend.outputs[index];
    if retained_output.as_deref() != Some(output.connector.as_str()) {
        info!(
            device = %device.name(),
            device_id,
            output = %output.connector,
            associated_output = ?associated_output,
            "mapped graphics tablet to output"
        );
    }
    frontend
        .tablet_output_mappings
        .insert(device_id, output.connector.clone());
    Some(TabletOutputMapping {
        bounds: output.logical_geometry,
        transform: output.transform,
    })
}

fn tablet_position<E>(frontend: &mut WaylandFrontend, event: &E) -> Option<Point<f64, Logical>>
where
    E: AbsolutePositionEvent<LibinputInputBackend> + Event<LibinputInputBackend>,
{
    let mapping = tablet_output_mapping(frontend, &event.device())?;
    let position = output_bound_absolute_position(event, mapping.bounds, mapping.transform);
    Some(frontend.clamp_pointer(position))
}

fn tool_handle<E>(state: &mut RuntimeState, event: &E) -> TabletToolHandle<RuntimeState>
where
    E: TabletToolEvent<LibinputInputBackend>,
{
    let (tablet_seat, display_handle) = {
        let frontend = state.frontend();
        (frontend.seat.tablet_seat(), frontend.display_handle.clone())
    };
    let descriptor = event.tool();
    tablet_seat
        .get_tool(&descriptor)
        .unwrap_or_else(|| tablet_seat.add_wp_tool(state, &display_handle, &descriptor))
}

fn axis_frame<E>(event: &E) -> AxisFrame
where
    E: TabletToolEvent<LibinputInputBackend>,
{
    AxisFrame {
        pressure: event
            .pressure_has_changed()
            .then(|| event.pressure().clamp(0.0, 1.0)),
        distance: event
            .distance_has_changed()
            .then(|| event.distance().clamp(0.0, 1.0)),
        tilt: event.tilt_has_changed().then(|| event.tilt()),
        rotation: event.rotation_has_changed().then(|| event.rotation()),
        slider: event
            .slider_has_changed()
            .then(|| event.slider_position().clamp(-1.0, 1.0)),
        wheel: event
            .wheel_has_changed()
            .then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
    }
}

fn tablet_focus(
    state: &mut RuntimeState,
    position: Point<f64, Logical>,
) -> (
    Option<(WlSurface, Point<f64, Logical>)>,
    Option<ClientInputRoute>,
) {
    match state.frontend_mut().input_route_with_focus(position) {
        Some((route, focus)) => {
            let (surface, location) = focus.unwrap_or_else(|| route.focus_at(position));
            (Some((surface.0, location)), Some(route.clone()))
        }
        None => (None, None),
    }
}

/// The pen's position in Flutter's physical pixels. `route_tool_motion` has
/// just moved the pointer there.
fn shell_pen_position(state: &RuntimeState) -> (f64, f64) {
    let frontend = state.frontend();
    let scene = frontend.pointer_location - frontend.atlas_origin;
    let scale = frontend.atlas_scale;
    (scene.x * scale, scene.y * scale)
}

/// Whether the tablet is a screen: libinput calibrates only those, which it
/// knows from the kernel and from libwacom.
fn writes_on_screen(device: &LibinputDevice) -> bool {
    device.config_calibration_has_matrix()
}

fn client_supports_tablet(tool: &TabletToolHandle<RuntimeState>, surface: &WlSurface) -> bool {
    surface
        .client()
        .is_some_and(|client| tool.client_tools(&client).next().is_some())
}

fn stylus_touch_active(state: &RuntimeState) -> bool {
    state
        .frontend()
        .client_touch_routes
        .contains_key(&STYLUS_TOUCH_SLOT)
}

fn stylus_touch_down(
    state: &mut RuntimeState,
    route: ClientInputRoute,
    position: Point<f64, Logical>,
    serial: smithay::utils::Serial,
    time: InputTime,
) {
    {
        let frontend = state.frontend_mut();
        frontend.set_pointer_cursor_visible(false);
        frontend.text_input.note_client_touch();
    }
    let (focus, location) = route.touch_at(position);
    let touch = state
        .frontend()
        .seat
        .get_touch()
        .expect("seat has no touch");
    touch.down(
        state,
        Some(focus),
        &TouchDownEvent {
            slot: Some(STYLUS_TOUCH_SLOT as u32).into(),
            location,
            serial,
            time,
        },
    );
    touch.frame(state);
    state
        .frontend_mut()
        .client_touch_routes
        .insert(STYLUS_TOUCH_SLOT, route);
}

fn stylus_touch_motion(
    state: &mut RuntimeState,
    position: Point<f64, Logical>,
    time: InputTime,
) -> bool {
    let motion_target = {
        let frontend = state.frontend();
        frontend
            .client_touch_routes
            .get(&STYLUS_TOUCH_SLOT)
            .map(|route| {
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
                slot: Some(STYLUS_TOUCH_SLOT as u32).into(),
                location,
                time,
            },
        );
        touch.frame(state);
        return true;
    }
    false
}

fn stylus_touch_up(state: &mut RuntimeState, time: InputTime) -> bool {
    if state
        .frontend_mut()
        .client_touch_routes
        .remove(&STYLUS_TOUCH_SLOT)
        .is_none()
    {
        return false;
    }
    let touch = state
        .frontend()
        .seat
        .get_touch()
        .expect("seat has no touch");
    touch.up(
        state,
        &TouchUpEvent {
            slot: Some(STYLUS_TOUCH_SLOT as u32).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time,
        },
    );
    touch.frame(state);
    true
}

struct RoutedToolMotion {
    tool: TabletToolHandle<RuntimeState>,
    position: Point<f64, Logical>,
    route: Option<ClientInputRoute>,
    tablet_client: bool,
}

/// Move the tool to the event's position, entering proximity first when the
/// tool is not yet over a tablet. The caller adds its own events and ends the
/// tool frame.
fn route_tool_motion<E>(state: &mut RuntimeState, event: &E) -> Option<RoutedToolMotion>
where
    E: TabletToolEvent<LibinputInputBackend>,
{
    let position = {
        let frontend = state.frontend_mut();
        tablet_position(frontend, event)?
    };
    let tool = tool_handle(state, event);
    let touch_grab = stylus_touch_active(state) || state.flutter_input.stylus_active();
    let (focus, route) = if touch_grab {
        (None, None)
    } else {
        tablet_focus(state, position)
    };
    let tablet_client = focus
        .as_ref()
        .is_some_and(|(surface, _)| client_supports_tablet(&tool, surface));
    let cursor_client = focus
        .as_ref()
        .filter(|_| tablet_client)
        .and_then(|(surface, _)| Some(surface.client()?.id()));
    let tablet_focus = if tablet_client { focus } else { None };
    let serial = SERIAL_COUNTER.next_serial();
    let time = event.time();
    if tool.current_tablet().is_none() {
        let (tablet_seat, display_handle) = {
            let frontend = state.frontend();
            (frontend.seat.tablet_seat(), frontend.display_handle.clone())
        };
        let descriptor = TabletDescriptor::from(&event.device());
        let tablet = tablet_seat
            .get_tablet(&descriptor)
            .unwrap_or_else(|| tablet_seat.add_wp_tablet(&display_handle, &descriptor));
        tool.proximity_in(
            state,
            tablet_focus,
            tablet,
            &ProximityInEvent {
                location: position,
                axis: Some(axis_frame(event)),
                serial,
                time,
            },
        );
    } else {
        tool.axis(state, axis_frame(event));
        tool.motion(
            state,
            tablet_focus,
            &ToolMotionEvent {
                location: position,
                serial,
                time,
            },
        );
    }
    {
        let frontend = state.frontend_mut();
        frontend.pointer_location = position;
        match cursor_client {
            Some(client) => {
                frontend.move_pen_cursor(client, || writes_on_screen(&event.device()));
            }
            None => {
                frontend.end_pen_cursor();
                frontend.set_pointer_cursor_visible(false);
            }
        }
    }
    Some(RoutedToolMotion {
        tool,
        position,
        route,
        tablet_client,
    })
}

pub(super) fn register_device(state: &mut RuntimeState, device: &LibinputDevice) -> bool {
    if !Device::has_capability(device, DeviceCapability::TabletTool) {
        return false;
    }
    let (tablet_seat, display_handle) = {
        let frontend = state.frontend();
        (frontend.seat.tablet_seat(), frontend.display_handle.clone())
    };
    tablet_seat.add_wp_tablet(&display_handle, &TabletDescriptor::from(device));
    info!(
        device = %device.name(),
        device_id = device.sysname(),
        associated_output = ?device.output_name(),
        "registered graphics tablet"
    );
    true
}

pub(super) fn unregister_device(state: &mut RuntimeState, device: &LibinputDevice) -> bool {
    if !Device::has_capability(device, DeviceCapability::TabletTool) {
        return false;
    }
    let tablet_seat = state.frontend().seat.tablet_seat();
    tablet_seat.remove_tablet(&TabletDescriptor::from(device));
    if tablet_seat.count_tablets() == 0 {
        tablet_seat.clear_tools();
    }
    state
        .frontend_mut()
        .tablet_output_mappings
        .remove(device.sysname());
    info!(
        device = %device.name(),
        device_id = device.sysname(),
        "unregistered graphics tablet"
    );
    true
}

pub(super) fn process_event(
    state: &mut RuntimeState,
    event: &InputEvent<LibinputInputBackend>,
) -> bool {
    if state.secure_session_locked() {
        let tool = match event {
            InputEvent::TabletToolAxis { event, .. } => Some((event.tool(), event.time())),
            InputEvent::TabletToolProximity { event, .. } => Some((event.tool(), event.time())),
            InputEvent::TabletToolTip { event, .. } => Some((event.tool(), event.time())),
            InputEvent::TabletToolButton { event, .. } => Some((event.tool(), event.time())),
            _ => None,
        };
        if let Some((tool, time)) = tool {
            state.flutter_input.cancel_stylus();
            stylus_touch_up(state, time);
            let tablet_seat = state.frontend().seat.tablet_seat();
            if let Some(handle) = tablet_seat.get_tool(&tool) {
                if handle.current_tablet().is_some() {
                    let serial = SERIAL_COUNTER.next_serial();
                    handle.proximity_out(state, &ProximityOutEvent { serial, time });
                    handle.frame(state, time);
                }
            }
            tablet_seat.remove_tool(&tool);
            state.frontend_mut().end_pen_cursor();
            return true;
        }
    }

    match event {
        InputEvent::TabletToolAxis { event, .. } => {
            if let Some(result) = route_tool_motion(state, event) {
                // A pen that went down on the shell or a touch-fallback client
                // drags that target until it lifts, also across windows, as a
                // finger does.
                if state.flutter_input.stylus_active() {
                    let (x, y) = shell_pen_position(state);
                    state.flutter_input.stylus_move(x, y, event.time().micros());
                } else {
                    stylus_touch_motion(state, result.position, event.time());
                }
                result.tool.frame(state, event.time());
                return true;
            }
            false
        }
        InputEvent::TabletToolProximity { event, .. } => match event.state() {
            ProximityState::In => {
                if let Some(result) = route_tool_motion(state, event) {
                    result.tool.frame(state, event.time());
                    return true;
                }
                false
            }
            ProximityState::Out => {
                state.flutter_input.stylus_up(event.time().micros());
                stylus_touch_up(state, event.time());
                let frontend = state.frontend_mut();
                frontend.end_pen_cursor();
                frontend.set_pointer_cursor_visible(false);
                let tool = frontend.seat.tablet_seat().get_tool(&event.tool());
                frontend
                    .tablet_output_mappings
                    .remove(event.device().sysname());
                if let Some(tool) = tool.filter(|tool| tool.current_tablet().is_some()) {
                    let serial = SERIAL_COUNTER.next_serial();
                    tool.proximity_out(
                        state,
                        &ProximityOutEvent {
                            serial,
                            time: event.time(),
                        },
                    );
                    tool.frame(state, event.time());
                }
                true
            }
        },
        InputEvent::TabletToolTip { event, .. } => {
            let Some(result) = route_tool_motion(state, event) else {
                return true;
            };
            let tool = result.tool;
            match TabletToolTipEvent::tip_state(event) {
                TabletToolTipState::Down => {
                    let press_output = state.frontend().output_id_at(result.position);
                    state.frontend_mut().note_press_output(press_output);
                    if stylus_touch_active(state) || state.flutter_input.stylus_active() {
                        tool.frame(state, event.time());
                        return true;
                    }
                    let serial = SERIAL_COUNTER.next_serial();
                    if let Some(route) = result.route {
                        if super::flutter_route::activate_client_route(state, &route, serial) {
                            state.scene_sync.mark_dirty();
                        }
                        if result.tablet_client {
                            state
                                .frontend_mut()
                                .note_client_press(&route.surface, serial);
                            tool.down(
                                state,
                                &ToolDownEvent {
                                    serial,
                                    time: event.time(),
                                },
                            );
                        } else {
                            // The client does not bind zwp_tablet_v2: fall back
                            // to a virtual touch slot so tapping, scrolling and
                            // dragging work like a finger without a mouse cursor.
                            stylus_touch_down(state, route, result.position, serial, event.time());
                        }
                    } else {
                        // No window under the tip: the shell takes it as a
                        // finger, a stylus contact Flutter's taps and scrolls
                        // accept.
                        let (x, y) = shell_pen_position(state);
                        state.flutter_input.stylus_down(x, y, event.time().micros());
                    }
                }
                TabletToolTipState::Up => {
                    state.flutter_input.stylus_up(event.time().micros());
                    if !stylus_touch_up(state, event.time()) {
                        tool.up(
                            state,
                            &ToolUpEvent {
                                serial: SERIAL_COUNTER.next_serial(),
                                time: event.time(),
                            },
                        );
                    }
                }
            }
            tool.frame(state, event.time());
            true
        }
        InputEvent::TabletToolButton { event, .. } => {
            let Some(result) = route_tool_motion(state, event) else {
                return true;
            };
            result.tool.button(
                state,
                &ToolButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    button: event.button(),
                    state: TabletToolButtonEvent::button_state(event),
                    time: event.time(),
                },
            );
            result.tool.frame(state, event.time());
            true
        }
        _ => false,
    }
}
