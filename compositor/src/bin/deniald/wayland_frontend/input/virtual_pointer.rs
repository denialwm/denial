//! wlr virtual pointers (`zwlr_virtual_pointer_manager_v1`), for programs
//! such as wlrctl that move, click and scroll the pointer.
//!
//! Denial offers the global only while the user has turned on the
//! automation protocols in Settings (`automation.protocols`, off by default),
//! and only to programs on its session socket that are not sandboxed:
//! Xwayland and apps with a security context never see it. Apps that should
//! ask the user first use the RemoteDesktop portal (`eis`) instead.
//!
//! The global follows the setting for programs that connect after it
//! changes; a pointer made earlier stops moving and pressing the moment it is
//! turned off. Events take the routes of the portal's emulated input. While
//! the session is locked they are dropped, so a program never unlocks it.
//! Releases of buttons Denial pressed always pass, and a pointer that goes
//! away releases what it holds, so no button stays down.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use smithay::output::Output;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::wayland::virtual_pointer::{
    VirtualPointerBackend, VirtualPointerDevice, VirtualPointerHandler, VirtualPointerManagerState,
};

use super::super::security_context;
use super::emulated;
use super::*;

/// The global, and what each virtual pointer holds down.
pub(in super::super) struct VirtualPointers {
    _state: VirtualPointerManagerState,
    /// Whether programs that connect now see the global.
    offered: Arc<AtomicBool>,
    buttons: HashMap<VirtualPointerDevice, BTreeSet<u32>>,
}

impl VirtualPointers {
    pub(in super::super) fn new(display: &DisplayHandle, offered: bool) -> Self {
        let offered = Arc::new(AtomicBool::new(offered));
        let shown = Arc::clone(&offered);
        let state = VirtualPointerManagerState::new::<RuntimeState, _>(display, move |client| {
            shown.load(Ordering::Relaxed) && security_context::is_public_session_client(client)
        });
        Self {
            _state: state,
            offered,
            buttons: HashMap::new(),
        }
    }

    /// Whether programs that connect from now on see the global.
    pub(in super::super) fn offer(&self, offered: bool) {
        self.offered.store(offered, Ordering::Relaxed);
    }
}

impl WaylandFrontend {
    /// Offers the global, or stops, as `automation.protocols` says.
    pub(crate) fn sync_automation_protocols(&self) {
        self.virtual_pointers
            .offer(self.settings.automation_protocols());
    }
}

impl VirtualPointerHandler for RuntimeState {
    fn process_virtual_pointer_event(&mut self, event: InputEvent<VirtualPointerBackend>) {
        if route(self, event)
            && let Err(error) = self.frontend_mut().display_handle.flush_clients()
        {
            warn!(%error, "could not flush Wayland clients after virtual pointer input");
        }
    }
}

/// Whether a program may move and press the pointer now.
fn allowed(state: &RuntimeState) -> bool {
    state.frontend().settings.automation_protocols() && !state.secure_session_locked()
}

/// Route one event. Returns whether clients need a flush.
fn route(state: &mut RuntimeState, event: InputEvent<VirtualPointerBackend>) -> bool {
    // A client stamps its requests on a clock of its own.
    let time = InputTime::now();
    match event {
        InputEvent::DeviceAdded { device } => {
            info!("a program made a virtual pointer");
            state
                .frontend_mut()
                .virtual_pointers
                .buttons
                .insert(device, BTreeSet::new());
            false
        }
        InputEvent::DeviceRemoved { device } => {
            state
                .frontend_mut()
                .virtual_pointers
                .buttons
                .remove(&device);
            false
        }
        InputEvent::PointerButton { event } => {
            let code = event.button_code();
            let button_state = event.state();
            let pressed = button_state == ButtonState::Pressed;
            if pressed && !allowed(state) {
                return false;
            }
            let Some(held) = state
                .frontend_mut()
                .virtual_pointers
                .buttons
                .get_mut(&event.device())
            else {
                return false;
            };
            let changed = if pressed {
                held.insert(code)
            } else {
                held.remove(&code)
            };
            changed && emulated::button(state, code, button_state, time)
        }
        _ if !allowed(state) => false,
        // Deltas are logical pixels, as on wlroots.
        InputEvent::PointerMotion { event } => {
            emulated::relative_motion(state, event.delta(), event.delta_unaccel(), time)
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let Some(area) = absolute_area(state.frontend(), event.device().output()) else {
                return false;
            };
            let position = Point::from((
                f64::from(area.loc.x) + event.x_transformed(area.size.w),
                f64::from(area.loc.y) + event.y_transformed(area.size.h),
            ));
            emulated::absolute_motion(state, position, time)
        }
        InputEvent::PointerAxis { event } => emulated::scroll(state, &event),
        _ => false,
    }
}

/// Where absolute motion lands: the output the pointer was made for, else the
/// rectangle around every output, as wlroots maps it.
fn absolute_area(
    frontend: &WaylandFrontend,
    output: Option<Output>,
) -> Option<Rectangle<i32, Logical>> {
    let mut areas = frontend.outputs.iter().filter(|candidate| {
        candidate.logical_geometry.size.w > 0 && candidate.logical_geometry.size.h > 0
    });
    match output {
        Some(output) => areas
            .find(|candidate| candidate.output == output)
            .map(|candidate| candidate.logical_geometry),
        None => areas
            .map(|candidate| candidate.logical_geometry)
            .reduce(|around, next| around.merge(next)),
    }
}
