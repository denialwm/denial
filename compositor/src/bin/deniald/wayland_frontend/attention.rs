//! Windows that ask for the user without having the focus.
//!
//! An app asks with an activation it has no right to (xdg-activation), or with
//! the X11 attention state or urgency hint. Getting the focus ends it.

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::IsAlive;

use super::WaylandFrontend;

impl WaylandFrontend {
    /// Returns whether the shell has to hear about it.
    pub(super) fn set_wants_attention(&mut self, window: &Window, wants: bool) -> bool {
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .is_some_and(|focus| self.keyboard_focus_for_window(window) == Some(focus));
        let wants = wants && !focused;
        if wants == self.attention.contains(window) {
            return false;
        }
        self.attention
            .retain(|asking| asking.alive() && asking != window);
        if wants {
            self.attention.push(window.clone());
        }
        true
    }

    pub(super) fn wants_attention(&self, window: &Window) -> bool {
        self.attention.contains(window)
    }

    /// The window of `surface` has the focus now.
    pub(super) fn attention_focus_changed(&mut self, surface: Option<&WlSurface>) -> bool {
        if self.attention.is_empty() {
            return false;
        }
        let Some(window) = surface.and_then(|surface| self.window_for_root_surface(surface)) else {
            return false;
        };
        if !self.attention.contains(&window) {
            return false;
        }
        self.attention
            .retain(|asking| asking.alive() && asking != &window);
        #[cfg(feature = "xwayland")]
        if let Some(surface) = window.x11_surface() {
            let _ = surface.set_demands_attention(false);
        }
        true
    }
}
