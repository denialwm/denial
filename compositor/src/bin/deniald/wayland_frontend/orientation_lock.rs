//! Per-surface display orientation locks (`denial-orientation-v1`).
//!
//! A client whose surface rotates its own UI elements in place (such as a
//! camera viewfinder) can lock the phone's internal panel to its natural
//! orientation while that surface is on screen, without changing the user's
//! persistent `rotationLock` setting.

use super::*;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, GlobalDispatch, New, WEnum};

pub mod protocol {
    pub mod server {
        #![allow(
            dead_code,
            non_camel_case_types,
            non_upper_case_globals,
            non_snake_case,
            unused_imports,
            unused_unsafe,
            unused_variables,
            clippy::all,
            missing_docs
        )]
        use wayland_server;
        use wayland_server::protocol::*;
        pub mod __interfaces {
            use wayland_server::backend as wayland_backend;
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocol/denial-orientation-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocol/denial-orientation-v1.xml");
    }
}

use protocol::server::denial_orientation_lock_v1::{self, DenialOrientationLockV1};
use protocol::server::denial_orientation_manager_v1::{
    self, DenialOrientationManagerV1, Orientation,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LockedOrientation {
    Any,
    Natural,
}

impl LockedOrientation {
    fn from_protocol(value: WEnum<Orientation>) -> Option<Self> {
        match value {
            WEnum::Value(Orientation::Any) => Some(Self::Any),
            WEnum::Value(Orientation::Natural) => Some(Self::Natural),
            WEnum::Unknown(_) => None,
        }
    }

    fn output_transform(self) -> Option<OutputTransform> {
        match self {
            Self::Any => None,
            Self::Natural => Some(OutputTransform::Normal),
        }
    }
}

#[derive(Debug)]
struct OrientationLock {
    resource: DenialOrientationLockV1,
    surface: WlSurface,
    orientation: LockedOrientation,
}

#[derive(Debug, Default)]
pub(super) struct OrientationLocks {
    objects: Vec<OrientationLock>,
}

impl OrientationLocks {
    pub(super) fn remove_surface(&mut self, surface: &WlSurface) {
        self.objects.retain(|object| object.surface != *surface);
    }

    fn has_surface(&self, surface: &WlSurface) -> bool {
        self.objects
            .iter()
            .any(|object| object.surface == *surface && object.surface.is_alive())
    }
}

pub(super) fn init(display: &DisplayHandle) {
    display.create_global::<RuntimeState, DenialOrientationManagerV1, _>(1, ());
}

impl GlobalDispatch<DenialOrientationManagerV1, ()> for RuntimeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<DenialOrientationManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<DenialOrientationManagerV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialOrientationManagerV1,
        request: denial_orientation_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_orientation_manager_v1::Request::GetLock {
                id,
                surface,
                orientation,
            } => {
                let Some(frontend) = state.wayland.as_mut() else {
                    return;
                };
                if frontend.orientation_locks.has_surface(&surface) {
                    resource.post_error(
                        denial_orientation_manager_v1::Error::LockExists,
                        "the surface already has an orientation lock object",
                    );
                    return;
                }
                let Some(orientation) = LockedOrientation::from_protocol(orientation) else {
                    resource.post_error(
                        denial_orientation_manager_v1::Error::InvalidOrientation,
                        "invalid orientation lock value",
                    );
                    return;
                };
                let lock = data_init.init(id, ());
                frontend.orientation_locks.objects.push(OrientationLock {
                    resource: lock,
                    surface,
                    orientation,
                });
            }
            denial_orientation_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<DenialOrientationLockV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialOrientationLockV1,
        request: denial_orientation_lock_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_orientation_lock_v1::Request::SetOrientation { orientation } => {
                let Some(orientation) = LockedOrientation::from_protocol(orientation) else {
                    resource.post_error(
                        denial_orientation_manager_v1::Error::InvalidOrientation,
                        "invalid orientation lock value",
                    );
                    return;
                };
                if let Some(frontend) = state.wayland.as_mut()
                    && let Some(object) = frontend
                        .orientation_locks
                        .objects
                        .iter_mut()
                        .find(|object| object.resource == *resource)
                {
                    object.orientation = orientation;
                }
            }
            denial_orientation_lock_v1::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &DenialOrientationLockV1,
        _: &(),
    ) {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend
                .orientation_locks
                .objects
                .retain(|object| object.resource != *resource);
        }
    }
}

impl WaylandFrontend {
    /// Display rotation requested by the topmost visible mobile toplevel on
    /// the internal panel, if any. Desktop layout, external monitors, split
    /// panes, minimized windows and windows covered by the lock screen never
    /// lock orientation.
    pub(crate) fn surface_locked_rotation(&self) -> Option<OutputTransform> {
        if !self.mobile_shell || self.orientation_locks.objects.is_empty() {
            return None;
        }
        let top_root = self.space.elements().rev().find_map(|window| {
            if self.window_covered(window) || self.mobile_window_geometry(window).is_none() {
                return None;
            }
            let root = self.window_root_surface(window)?;
            if self.surface_is_minimized(&root.id())
                || !self
                    .surface_id(&root)
                    .is_some_and(|window_id| self.window_expects_sample(window_id))
            {
                return None;
            }
            Some(root)
        })?;
        self.orientation_locks.objects.iter().find_map(|object| {
            if !object.surface.is_alive() {
                return None;
            }
            let matches = object.surface == top_root
                || self
                    .owning_toplevel_surface(&object.surface)
                    .as_ref()
                    == Some(&top_root);
            matches
                .then(|| object.orientation.output_transform())
                .flatten()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_orientation_values_map_to_expected_transforms() {
        assert_eq!(
            LockedOrientation::from_protocol(WEnum::Value(Orientation::Any)),
            Some(LockedOrientation::Any)
        );
        assert_eq!(
            LockedOrientation::from_protocol(WEnum::Value(Orientation::Natural)),
            Some(LockedOrientation::Natural)
        );
        assert_eq!(LockedOrientation::from_protocol(WEnum::Unknown(99)), None);
        assert_eq!(LockedOrientation::Any.output_transform(), None);
        assert_eq!(
            LockedOrientation::Natural.output_transform(),
            Some(OutputTransform::Normal)
        );
    }

    #[test]
    fn surface_lock_takes_precedence_over_user_lock_and_sensor() {
        let user_locked = Some(OutputTransform::Rotate90);
        let sensor = OutputTransform::Rotate270;
        let surface_locked = LockedOrientation::Natural.output_transform();

        assert_eq!(
            crate::orientation_sensor::select_rotation(sensor, surface_locked.or(user_locked)),
            OutputTransform::Normal
        );
        assert_eq!(
            crate::orientation_sensor::select_rotation(
                sensor,
                LockedOrientation::Any.output_transform().or(user_locked),
            ),
            OutputTransform::Rotate90
        );
        assert_eq!(
            crate::orientation_sensor::select_rotation(
                sensor,
                LockedOrientation::Any.output_transform().or(None),
            ),
            OutputTransform::Rotate270
        );
    }
}
