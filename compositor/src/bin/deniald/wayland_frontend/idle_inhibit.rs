//! `zwp_idle_inhibit_manager_v1` integration for visible client surfaces.

use std::collections::HashMap;

use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState};

use super::{RuntimeState, WaylandFrontend};

#[derive(Debug)]
pub(super) struct IdleInhibitors {
    _manager: IdleInhibitManagerState,
    surfaces: HashMap<ObjectId, InhibitingSurface>,
}

#[derive(Debug)]
struct InhibitingSurface {
    surface: WlSurface,
    count: usize,
}

impl IdleInhibitors {
    pub(super) fn new(display: &smithay::reexports::wayland_server::DisplayHandle) -> Self {
        Self {
            _manager: IdleInhibitManagerState::new::<RuntimeState>(display),
            surfaces: HashMap::new(),
        }
    }

    fn inhibit(&mut self, surface: WlSurface) {
        let object_id = surface.id();
        self.surfaces
            .entry(object_id)
            .and_modify(|entry| entry.count = entry.count.saturating_add(1))
            .or_insert(InhibitingSurface { surface, count: 1 });
    }

    fn uninhibit(&mut self, surface: &WlSurface) {
        let object_id = surface.id();
        let remove = self.surfaces.get_mut(&object_id).is_some_and(|entry| {
            entry.count = entry.count.saturating_sub(1);
            entry.count == 0
        });
        if remove {
            self.surfaces.remove(&object_id);
        }
    }

    pub(super) fn remove_surface(&mut self, surface: &WlSurface) {
        self.surfaces.remove(&surface.id());
    }

    fn prune(&mut self) {
        self.surfaces
            .retain(|_, entry| entry.count > 0 && entry.surface.is_alive());
    }
}

impl WaylandFrontend {
    pub(super) fn invalidate_idle_inhibition(&mut self) {
        self.idle_inhibition_dirty = true;
        // What idling sees on screen is what bypass charging follows.
        self.charge_hold_dirty = true;
    }

    /// Whether windows were shown, hidden, opened or closed since the last
    /// call: bypass charging then looks again at which apps are on screen.
    pub(crate) fn take_charge_hold_dirty(&mut self) -> bool {
        std::mem::take(&mut self.charge_hold_dirty)
    }

    /// Whether a window of one of `settings`' apps is on screen: not
    /// minimized, not under the lock screen, and shown where it is.
    pub(crate) fn charge_hold_app_shown(
        &self,
        settings: &crate::charge_hold::ChargingSettings,
    ) -> bool {
        self.space.elements().any(|window| {
            let named = super::managed_window::ManagedWindow::new(window)
                .and_then(|managed| managed.identity())
                .is_some_and(|identity| settings.names(identity.app_id()));
            if !named || self.window_covered(window) {
                return false;
            }
            let Some(root) = self.window_root_surface(window) else {
                return false;
            };
            !self.surface_is_minimized(&root.id())
                && self
                    .surface_id(&root)
                    .is_some_and(|window_id| self.window_expects_sample(window_id))
        })
    }

    /// Whether a mapped, visible client surface, or an app through D-Bus,
    /// currently asks Denial to keep the displays awake. Hidden/minimized
    /// videos do not inhibit DPMS; D-Bus inhibitors name no window.
    pub(crate) fn idle_inhibited(&mut self) -> bool {
        if !self.idle_inhibition_dirty {
            return self.idle_inhibition_cached;
        }
        self.idle_inhibitors.prune();
        let inhibited = self.portal_idle_inhibit
            || self.idle_inhibitors.surfaces.values().any(|entry| {
                let Some(root) = self.owning_toplevel_surface(&entry.surface) else {
                    return false;
                };
                if self.surface_is_minimized(&root.id()) {
                    return false;
                }
                self.surface_id(&root)
                    .is_some_and(|window_id| self.window_expects_sample(window_id))
            });
        self.idle_inhibition_cached = inhibited;
        self.idle_inhibition_dirty = false;
        // Idle clients see the same inhibition as Denial's own display power.
        self.idle_notifier.set_is_inhibited(inhibited);
        inhibited
    }

    /// Hold idling off for an app that asked through D-Bus, or stop.
    pub(crate) fn set_portal_idle_inhibit(&mut self, inhibit: bool) {
        if std::mem::replace(&mut self.portal_idle_inhibit, inhibit) != inhibit {
            self.invalidate_idle_inhibition();
        }
    }

    /// Whether a visible window on the phone, or an app through D-Bus,
    /// holds idling off.
    pub(crate) fn phone_idle_inhibited(&mut self) -> bool {
        self.idle_inhibitors.prune();
        self.portal_idle_inhibit
            || self.idle_inhibitors.surfaces.values().any(|entry| {
                let Some(root) = self.owning_toplevel_surface(&entry.surface) else {
                    return false;
                };
                !self.surface_is_minimized(&root.id())
                    && self.root_on_phone(&root.id())
                    && self
                        .surface_id(&root)
                        .is_some_and(|window_id| self.window_expects_sample(window_id))
            })
    }
}

impl IdleInhibitHandler for RuntimeState {
    fn inhibit(&mut self, surface: WlSurface) {
        if let Some(frontend) = self.wayland.as_mut() {
            frontend.idle_inhibitors.inhibit(surface);
            frontend.invalidate_idle_inhibition();
        }
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(frontend) = self.wayland.as_mut() {
            frontend.idle_inhibitors.uninhibit(&surface);
            frontend.invalidate_idle_inhibition();
        }
    }
}
