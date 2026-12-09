//! `ext_idle_notifier_v1`: clients learn when the user has been idle for a
//! timeout they choose, and when activity resumes. Activity is the same user
//! input that resets Denial's own inactivity policy. Idle notifications honor
//! visible idle inhibitors; input-idle notifications (version 2) do not.

use denial_core::topology::OutputId;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};

use super::super::ambient_display::AmbientDisplay;
use super::{RuntimeState, WaylandFrontend};

impl WaylandFrontend {
    /// The user acted: running idle timeouts restart, and idle clients resume.
    pub(crate) fn note_idle_activity(&mut self) {
        self.idle_notifier.notify_activity(&self.seat);
    }

    /// Whether any output that general user activity can wake is currently
    /// powered off or covered by the always-on display.
    pub(crate) fn any_output_needs_activity_wake(
        &self,
        ignored_output: Option<OutputId>,
        ambient_display: &AmbientDisplay,
    ) -> bool {
        self.outputs.iter().any(|output| {
            Some(output.id) != ignored_output
                && (!output.powered || ambient_display.covers(output.id))
        })
    }
}

impl IdleNotifierHandler for RuntimeState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.frontend_mut().idle_notifier
    }
}

pub(super) fn new(
    display: &smithay::reexports::wayland_server::DisplayHandle,
    loop_handle: smithay::reexports::calloop::LoopHandle<'static, RuntimeState>,
) -> IdleNotifierState<RuntimeState> {
    IdleNotifierState::new(display, loop_handle)
}
