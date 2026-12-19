//! Pointer input that programs make: the EIS connections the RemoteDesktop
//! portal hands out, and wlr virtual pointers while the automation protocols
//! are on. It takes the routes a mouse takes, so focus, grabs, shortcuts and
//! the shell treat it alike, and it counts as the user's activity.

use super::flutter_route::{
    route_absolute_pointer_motion, route_pointer_button, route_relative_pointer_motion,
    route_scroll,
};
use super::*;

/// Whether a program may press keys and buttons and move the pointer
/// through the automation protocols now: they are on, and the session is
/// not locked, so a program never unlocks it.
pub(super) fn automation_allowed(state: &RuntimeState) -> bool {
    state.frontend().settings.automation_protocols() && !state.secure_session_locked()
}

/// Moves the pointer by `delta` logical pixels. Returns whether clients need
/// a flush.
pub(super) fn relative_motion(
    state: &mut RuntimeState,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    time: InputTime,
) -> bool {
    state.note_user_activity();
    // The route takes device units, which it divides by the scene scale.
    let scale = state.frontend().atlas_scale;
    route_relative_pointer_motion(
        state,
        delta.upscale(scale),
        delta_unaccel.upscale(scale),
        time,
    )
}

/// Puts the pointer at `position`, in global logical coordinates.
pub(super) fn absolute_motion(
    state: &mut RuntimeState,
    position: Point<f64, Logical>,
    time: InputTime,
) -> bool {
    state.note_user_activity();
    route_absolute_pointer_motion(state, position, time)
}

/// A button the caller checked changes state: a press of something held or
/// a release of something free would leave Flutter and the clients
/// disagreeing about what is down.
pub(super) fn button(
    state: &mut RuntimeState,
    code: u32,
    button_state: ButtonState,
    time: InputTime,
) -> bool {
    state.note_user_activity();
    if button_state == ButtonState::Pressed {
        let frontend = state.frontend_mut();
        let output = frontend.output_id_at(frontend.pointer_location);
        frontend.note_press_output(output);
    }
    route_pointer_button(state, code, button_state, time)
}

pub(super) fn scroll<B: InputBackend, E: PointerAxisEvent<B>>(
    state: &mut RuntimeState,
    event: &E,
) -> bool {
    state.note_user_activity();
    route_scroll(state, event)
}
