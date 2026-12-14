//! What an output rotation waits for before it turns.

use smithay::reexports::wayland_server::Resource;

use super::WaylandFrontend;
use super::managed_window::ManagedWindow;

impl WaylandFrontend {
    /// Whether a window on screen (not minimized, not under the lock
    /// screen) has not yet drawn the size it was last configured to. An
    /// output rotation shows its old frame until none has.
    pub(crate) fn windows_on_screen_resizing(&self) -> bool {
        self.space.elements().any(|window| {
            if self.window_covered(window) {
                return false;
            }
            let Some(root) = self.window_root_surface(window) else {
                return false;
            };
            !self.surface_is_minimized(&root.id())
                && self
                    .surface_id(&root)
                    .is_some_and(|window_id| self.window_expects_sample(window_id))
                && ManagedWindow::new(window)
                    .is_some_and(|managed| managed.geometry_configure_in_flight())
        })
    }
}
