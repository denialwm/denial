//! Emulated input (EIS, the server side of libei).
//!
//! An app the user allowed through the RemoteDesktop portal gets one end of a
//! socket pair from deniald (`portal_ipc`); this module serves EIS on the
//! other. Each connection gets one seat with only the devices the user
//! allowed: a keyboard with the session's own keymap, and a relative and an
//! absolute pointer whose regions are the outputs' logical rectangles.
//!
//! Its events take the same routes as physical input, so focus, grabs,
//! shortcuts and the shell treat them alike. While the session is locked or
//! the shell is not running they are dropped: emulated input never unlocks
//! the session. A connection ends when the app closes it or the portal ends
//! its session; the keys and buttons it still holds are released then.

use std::collections::BTreeSet;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use denial_core::portal_protocol::{EIS_DEVICE_KEYBOARD, EIS_DEVICE_POINTER};
use smithay::backend::libei::{EiInput, EiInputConnection, EiInputEvent, EiInputSeat, EiRegion};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::reis::eis;

use super::super::super::portal_ipc::EisCommand;
use super::emulated;
use super::flutter_route::route_pointer_button;
use super::*;

/// One emulated-input connection: what the user allowed it, its seat once
/// the client finished the handshake, and what it holds down.
pub(in super::super) struct EisConnection {
    /// The portal's name for it.
    request: u32,
    token: RegistrationToken,
    devices: u32,
    seat: Option<EiInputSeat>,
    keys: BTreeSet<u32>,
    buttons: BTreeSet<u32>,
}

/// Carry out what the portal asked.
pub(in super::super::super) fn command(state: &mut RuntimeState, command: EisCommand) {
    match command {
        EisCommand::Open {
            request,
            socket,
            devices,
        } => open(state, request, socket, devices),
        EisCommand::Close { request } => close(state, |connection| connection.request == request),
        EisCommand::CloseAll => close(state, |_| true),
    }
}

fn open(state: &mut RuntimeState, request: u32, socket: OwnedFd, devices: u32) {
    let context = match eis::Context::new(UnixStream::from(socket)) {
        Ok(context) => context,
        Err(error) => {
            warn!(%error, "could not serve an emulated-input connection");
            return;
        }
    };
    let inserted = state.frontend().loop_handle.insert_source(
        EiInput::new(context),
        move |event, ei, state: &mut RuntimeState| handle(state, request, event, ei),
    );
    match inserted {
        Ok(token) => {
            state.frontend_mut().eis_connections.push(EisConnection {
                request,
                token,
                devices,
                seat: None,
                keys: BTreeSet::new(),
                buttons: BTreeSet::new(),
            });
            info!(request, devices, "emulated-input connection opened");
        }
        Err(error) => warn!(%error, "could not serve an emulated-input connection"),
    }
}

/// End the matching connections: their sockets close, so their clients see
/// the end, and what they held is released.
fn close(state: &mut RuntimeState, matches: impl Fn(&EisConnection) -> bool) {
    let frontend = state.frontend_mut();
    let (closed, kept) = std::mem::take(&mut frontend.eis_connections)
        .into_iter()
        .partition::<Vec<_>, _>(|connection| matches(connection));
    frontend.eis_connections = kept;
    for connection in closed {
        state.frontend().loop_handle.remove(connection.token);
        info!(
            request = connection.request,
            "emulated-input connection ended"
        );
        release(state, connection);
    }
}

fn handle(state: &mut RuntimeState, request: u32, event: EiInputEvent, ei: &mut EiInputConnection) {
    match event {
        EiInputEvent::Connected => {
            let frontend = state.frontend_mut();
            let Some(index) = frontend
                .eis_connections
                .iter()
                .position(|connection| connection.request == request)
            else {
                return;
            };
            let seat = ei.add_seat("default");
            add_devices(frontend, &seat, frontend.eis_connections[index].devices);
            frontend.eis_connections[index].seat = Some(seat);
        }
        // The source removes itself after this event.
        EiInputEvent::Disconnected => {
            let frontend = state.frontend_mut();
            if let Some(index) = frontend
                .eis_connections
                .iter()
                .position(|connection| connection.request == request)
            {
                let connection = frontend.eis_connections.remove(index);
                info!(request, "emulated-input connection closed");
                release(state, connection);
            }
        }
        EiInputEvent::Event(event) => {
            if state.secure_session_locked() {
                return;
            }
            if route(state, request, event)
                && let Err(error) = state.frontend_mut().display_handle.flush_clients()
            {
                warn!(%error, "could not flush Wayland clients after emulated input");
            }
        }
        // Text by keysym or UTF-8 needs a text device, which no seat offers.
        EiInputEvent::TextKeysym { .. } | EiInputEvent::TextUtf8 { .. } => {}
    }
}

/// Whether a key or button changes state, tracked per connection. A press of
/// something held or a release of something free would leave Flutter and the
/// clients disagreeing about what is down.
fn transition(
    state: &mut RuntimeState,
    request: u32,
    key: Option<u32>,
    button: Option<u32>,
    pressed: bool,
) -> bool {
    let Some(connection) = state
        .frontend_mut()
        .eis_connections
        .iter_mut()
        .find(|connection| connection.request == request)
    else {
        return false;
    };
    let (held, code) = match (key, button) {
        (Some(code), _) => (&mut connection.keys, code),
        (None, Some(code)) => (&mut connection.buttons, code),
        (None, None) => return false,
    };
    if pressed {
        held.insert(code)
    } else {
        held.remove(&code)
    }
}

/// Route one event. Returns whether clients need a flush.
fn route(state: &mut RuntimeState, request: u32, event: InputEvent<EiInput>) -> bool {
    match event {
        InputEvent::Keyboard { event } => {
            let keycode = event.key_code();
            let key_state = event.state();
            transition(
                state,
                request,
                Some(keycode.raw()),
                None,
                key_state == KeyState::Pressed,
            ) && process_keyboard_transition(state, keycode, key_state, event.time())
        }
        // EI deltas are logical pixels.
        InputEvent::PointerMotion { event } => {
            emulated::relative_motion(state, event.delta(), event.delta_unaccel(), event.time())
        }
        InputEvent::PointerMotionAbsolute { event } => {
            // Region coordinates are global logical ones: every region is an
            // output's logical rectangle.
            let position = Point::from((event.x(), event.y()));
            emulated::absolute_motion(state, position, event.time())
        }
        InputEvent::PointerButton { event } => {
            let code = event.button_code();
            let button_state = event.state();
            let pressed = button_state == ButtonState::Pressed;
            transition(state, request, None, Some(code), pressed)
                && emulated::button(state, code, button_state, event.time())
        }
        InputEvent::PointerAxis { event } => emulated::scroll(state, &event),
        _ => false,
    }
}

fn release(state: &mut RuntimeState, connection: EisConnection) {
    let time = InputTime::now();
    let mut flush = false;
    for code in connection.buttons {
        flush |= route_pointer_button(state, code, ButtonState::Released, time);
    }
    for key in connection.keys {
        flush |= process_keyboard_transition(state, Keycode::new(key), KeyState::Released, time);
    }
    if flush && let Err(error) = state.frontend_mut().display_handle.flush_clients() {
        warn!(%error, "could not flush Wayland clients after emulated input ended");
    }
}

fn add_devices(frontend: &WaylandFrontend, seat: &EiInputSeat, devices: u32) {
    if devices & EIS_DEVICE_KEYBOARD != 0 {
        add_keyboard(frontend, seat);
    }
    if devices & EIS_DEVICE_POINTER != 0 {
        seat.add_pointer("Denial emulated pointer");
        seat.add_pointer_absolute("Denial emulated absolute pointer", &regions(frontend));
    }
}

/// The keyboard sends key codes, so it must know the session's keymap to
/// pick the code for a symbol.
fn add_keyboard(frontend: &WaylandFrontend, seat: &EiInputSeat) {
    let names = frontend.settings.keyboard().xkb_names();
    let config = XkbConfig {
        rules: "evdev",
        model: "pc105",
        layout: &names.layout,
        variant: &names.variant,
        options: Some(names.options.clone()),
    };
    if let Err(error) = seat.add_keyboard("Denial emulated keyboard", config) {
        warn!(%error, "could not give an emulated-input connection the session keymap");
    }
}

fn regions(frontend: &WaylandFrontend) -> Vec<EiRegion> {
    frontend
        .outputs
        .iter()
        .filter(|output| output.logical_geometry.size.w > 0)
        .map(|output| EiRegion {
            rect: output.logical_geometry,
            scale: output.capture_size.w as f32 / output.logical_geometry.size.w as f32,
            mapping_id: Some(output.connector.clone()),
        })
        .collect()
}

impl WaylandFrontend {
    /// Outputs moved, appeared or went away: absolute pointers get the new
    /// regions.
    pub(in super::super) fn refresh_eis_regions(&self) {
        let mut seats = self
            .eis_connections
            .iter()
            .filter(|connection| connection.devices & EIS_DEVICE_POINTER != 0)
            .filter_map(|connection| connection.seat.as_ref())
            .peekable();
        if seats.peek().is_none() {
            return;
        }
        let regions = regions(self);
        for seat in seats {
            seat.update_regions(&regions);
        }
    }

    /// The keymap changed: keyboards get the new one.
    pub(in super::super) fn refresh_eis_keymaps(&self) {
        for connection in &self.eis_connections {
            if connection.devices & EIS_DEVICE_KEYBOARD != 0
                && let Some(seat) = connection.seat.as_ref()
            {
                add_keyboard(self, seat);
            }
        }
    }
}
