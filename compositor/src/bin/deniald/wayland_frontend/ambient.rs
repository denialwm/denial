//! Always-on pictures (`protocol/denial-ambient-v1.xml`): layer surfaces an
//! app keeps on the always-on display, such as a pet in its room.
//!
//! The shell shows one of them there and nowhere else: the window description
//! says it is ambient, and which frame its last picture answers. Which one is
//! the user's choice (`AlwaysOnPicture`): a surface that is not chosen is
//! neither published nor asked for pictures, so its app never lights the
//! output. The choice follows the settings while the always-on picture is not
//! up, and stays as it is while it is.
//!
//! While the always-on clock shows, `ambient_display` asks for a picture on
//! the interval's grid (`ambient_frame`); the app commits one, the shell sees
//! the answer and asks deniald to light the output for it (REDRAW), as for
//! any change to the always-on picture.
//!
//! The interval is the app's hint rounded up to a whole number of seconds
//! that divides a minute, one minute without a hint. Device, user and
//! battery limits come later; the protocol already lets them in.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use super::*;
use crate::settings::AlwaysOnPicture;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, GlobalDispatch, New};
use smithay::wayland::compositor::get_role;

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
            wayland_scanner::generate_interfaces!("protocol/denial-ambient-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocol/denial-ambient-v1.xml");
    }
}

use protocol::server::denial_ambient_manager_v1::{self, DenialAmbientManagerV1};
use protocol::server::denial_ambient_surface_v1::{self, DenialAmbientSurfaceV1};

/// Intervals an app can get, in seconds: those that divide a minute, so
/// every grid meets the clock's minute.
const INTERVALS: [u64; 12] = [1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60];

/// Without a hint: the clock's own pace.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);

pub(super) fn init(display: &DisplayHandle) {
    display.create_global::<RuntimeState, DenialAmbientManagerV1, _>(1, ());
}

/// The interval granted for a hint: the shortest of `INTERVALS` no shorter
/// than it.
pub(super) fn granted(hint: Option<Duration>) -> Duration {
    let Some(hint) = hint.filter(|hint| !hint.is_zero()) else {
        return DEFAULT_INTERVAL;
    };
    INTERVALS
        .iter()
        .map(|&seconds| Duration::from_secs(seconds))
        .find(|&interval| interval >= hint)
        .unwrap_or(DEFAULT_INTERVAL)
}

/// The always-on surfaces known to the frontend, newest last.
#[derive(Default)]
pub(super) struct AmbientSurfaces {
    surfaces: Vec<WlSurface>,
    /// Whose picture the always-on display shows, and the settings revision
    /// it was read at.
    choice: AlwaysOnPicture,
    chosen_at: Option<u64>,
}

/// An always-on surface's state, kept in its surface's data map.
#[derive(Default)]
struct AmbientState {
    /// The layer surface's namespace: the app's desktop entry id.
    namespace: String,
    /// The protocol object; none once it is destroyed.
    resource: Option<DenialAmbientSurfaceV1>,
    hint: Option<Duration>,
    /// The interval last sent with configure.
    configured: Option<Duration>,
    /// The last frame sent, and whether a commit has answered it.
    serial: u32,
    asked: bool,
    /// The frame the picture now attached answers; zero before any.
    answered: u32,
}

fn with_ambient<T>(surface: &WlSurface, f: impl FnOnce(&mut AmbientState) -> T) -> Option<T> {
    if !surface.is_alive() {
        return None;
    }
    with_states(surface, |states| {
        let state = states.data_map.get::<Mutex<AmbientState>>()?;
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        state.resource.is_some().then(|| f(&mut state))
    })
}

impl WaylandFrontend {
    /// The always-on surface that shows: the newest alive one the user's
    /// choice allows.
    fn shown_ambient(&self) -> Option<&WlSurface> {
        let choice = &self.ambient.choice;
        self.ambient.surfaces.iter().rev().find(|surface| {
            with_ambient(surface, |state| choice.allows(&state.namespace)) == Some(true)
        })
    }

    /// Reads whose picture the always-on display shows, when the settings
    /// changed. True when another one is chosen: the scene then shows it.
    /// Called while the always-on picture is not up.
    pub(crate) fn follow_ambient_choice(&mut self) -> bool {
        let revision = self.settings.revision();
        if self.ambient.chosen_at == Some(revision) {
            return false;
        }
        self.ambient.chosen_at = Some(revision);
        let choice = self.settings.always_on_picture();
        let changed = choice != self.ambient.choice;
        self.ambient.choice = choice;
        changed
    }

    /// The namespace a mapped layer surface was made with.
    fn layer_namespace(&self, surface: &WlSurface) -> Option<String> {
        self.outputs.iter().find_map(|output| {
            layer_map_for_output(&output.output)
                .layers()
                .find(|layer| layer.wl_surface() == surface)
                .map(|layer| layer.namespace().to_owned())
        })
    }

    /// The interval the shown always-on surface gets, if there is one.
    pub(crate) fn ambient_interval(&self) -> Option<Duration> {
        let surface = self.shown_ambient()?;
        with_ambient(surface, |state| granted(state.hint))
    }

    /// Asks the shown always-on surface for the picture at `show`, boot
    /// time, which stays until `until`. Configures a new interval first.
    /// False when there is no surface to ask.
    pub(crate) fn ambient_frame(&mut self, show: Duration, until: Duration) -> bool {
        let Some(surface) = self.shown_ambient().cloned() else {
            return false;
        };
        with_ambient(&surface, |state| {
            let Some(resource) = state.resource.clone() else {
                return false;
            };
            let interval = granted(state.hint);
            if state.configured != Some(interval) {
                state.configured = Some(interval);
                resource.configure(u32::try_from(interval.as_millis()).unwrap_or(u32::MAX));
            }
            state.serial = state.serial.wrapping_add(1).max(1);
            state.asked = true;
            let (show_hi, show_lo, show_nsec) = split(show);
            let (until_hi, until_lo, until_nsec) = split(until);
            resource.frame(
                state.serial,
                show_hi,
                show_lo,
                show_nsec,
                until_hi,
                until_lo,
                until_nsec,
            );
            true
        })
        .unwrap_or(false)
    }

    /// The frame a layer's picture answers, if the layer is the shown
    /// always-on surface. Called for every layer published.
    pub(super) fn ambient_presentation(&self, surface: &WlSurface) -> Option<u32> {
        if self.shown_ambient() != Some(surface) {
            return None;
        }
        with_ambient(surface, |state| state.answered)
    }

    /// Whether a layer is an always-on surface, shown or not: the shell
    /// never draws one elsewhere.
    pub(super) fn is_ambient(surface: &WlSurface) -> bool {
        with_ambient(surface, |_| ()).is_some()
    }
}

fn split(time: Duration) -> (u32, u32, u32) {
    let seconds = time.as_secs();
    ((seconds >> 32) as u32, seconds as u32, time.subsec_nanos())
}

/// A commit with a buffer answers the frame the surface owes: the shell
/// learns of it with the next scene and draws it.
pub(super) fn committed(state: &mut RuntimeState, surface: &WlSurface) {
    let answered = with_ambient(surface, |ambient| {
        if !ambient.asked {
            return false;
        }
        ambient.asked = false;
        ambient.answered = ambient.serial;
        true
    });
    if answered == Some(true) {
        state.scene_sync.mark_dirty();
    }
}

impl GlobalDispatch<DenialAmbientManagerV1, ()> for RuntimeState {
    fn can_view(client: Client, _data: &()) -> bool {
        super::security_context::is_unsandboxed_client(&client)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<DenialAmbientManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

/// An ambient surface object's surface.
pub(super) struct AmbientUserData {
    surface: WlSurface,
}

impl Dispatch<DenialAmbientManagerV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialAmbientManagerV1,
        request: denial_ambient_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_ambient_manager_v1::Request::GetAmbientSurface { id, surface } => {
                let ambient = data_init.init(
                    id,
                    AmbientUserData {
                        surface: surface.clone(),
                    },
                );
                if get_role(&surface) != Some(LAYER_SURFACE_ROLE) {
                    resource.post_error(
                        denial_ambient_manager_v1::Error::Role,
                        "an always-on picture must be a layer surface",
                    );
                    return;
                }
                let namespace = state
                    .wayland
                    .as_ref()
                    .and_then(|frontend| frontend.layer_namespace(&surface))
                    .unwrap_or_default();
                let taken = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(|| Mutex::new(AmbientState::default()));
                    let mut state = states
                        .data_map
                        .get::<Mutex<AmbientState>>()
                        .expect("ambient state")
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if state.resource.is_some() {
                        return true;
                    }
                    *state = AmbientState {
                        namespace: namespace.clone(),
                        resource: Some(ambient.clone()),
                        ..AmbientState::default()
                    };
                    false
                });
                if taken {
                    resource.post_error(
                        denial_ambient_manager_v1::Error::AlreadyConstructed,
                        "the surface already has an ambient surface object",
                    );
                    return;
                }
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.ambient.surfaces.retain(|known| known.is_alive());
                    frontend.ambient.surfaces.push(surface);
                }
                tracing::info!(namespace, "an app keeps a picture on the always-on display");
                // The shell learns it is ambient, and stops showing it as a
                // layer.
                state.scene_sync.mark_dirty();
            }
            denial_ambient_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<DenialAmbientSurfaceV1, AmbientUserData> for RuntimeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &DenialAmbientSurfaceV1,
        request: denial_ambient_surface_v1::Request,
        data: &AmbientUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            // Applied with the next frame, which configures it first.
            denial_ambient_surface_v1::Request::SetIntervalHint { milliseconds } => {
                with_ambient(&data.surface, |state| {
                    state.hint = Some(Duration::from_millis(u64::from(milliseconds)));
                });
            }
            denial_ambient_surface_v1::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &DenialAmbientSurfaceV1,
        data: &AmbientUserData,
    ) {
        let was = with_ambient(&data.surface, |ambient| *ambient = AmbientState::default());
        if let Some(frontend) = state.wayland.as_mut() {
            frontend
                .ambient
                .surfaces
                .retain(|surface| surface != &data.surface && surface.is_alive());
        }
        if was.is_some() {
            state.scene_sync.mark_dirty();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_round_up_to_a_divisor_of_the_minute() {
        assert_eq!(granted(None), Duration::from_secs(60));
        assert_eq!(granted(Some(Duration::ZERO)), Duration::from_secs(60));
        assert_eq!(
            granted(Some(Duration::from_millis(1))),
            Duration::from_secs(1)
        );
        assert_eq!(
            granted(Some(Duration::from_millis(1000))),
            Duration::from_secs(1)
        );
        assert_eq!(
            granted(Some(Duration::from_millis(7000))),
            Duration::from_secs(10)
        );
        assert_eq!(
            granted(Some(Duration::from_secs(45))),
            Duration::from_secs(60)
        );
        assert_eq!(
            granted(Some(Duration::from_secs(600))),
            Duration::from_secs(60)
        );
    }
}
