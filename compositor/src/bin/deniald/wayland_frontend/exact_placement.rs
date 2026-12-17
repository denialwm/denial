//! Subsurfaces placed by a fraction of their parent (denial-exact-placement-v1).
//!
//! A client drawing in buffer pixels at a fractional scale names its
//! subsurfaces' pixel rectangles over its parent's pixel grid. The renderer
//! receives those edges unrounded, so a direct layer lands where the client's
//! own composition would have put it.

use super::*;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, GlobalDispatch, New};
use smithay::wayland::compositor::SurfaceData;
use std::sync::Mutex;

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
            wayland_scanner::generate_interfaces!("protocol/denial-exact-placement-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocol/denial-exact-placement-v1.xml");
    }
}

use protocol::server::denial_exact_placement_manager_v1::{self, DenialExactPlacementManagerV1};
use protocol::server::denial_exact_placement_v1::{self, DenialExactPlacementV1};

/// A rectangle on a grid over the parent's surface size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GridRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    grid_width: u32,
    grid_height: u32,
}

impl GridRect {
    /// The rectangle in logical coordinates, for a parent at `origin` with
    /// `size`.
    pub(super) fn place(
        self,
        origin: Point<f64, Logical>,
        size: Size<f64, Logical>,
    ) -> (Point<f64, Logical>, Size<f64, Logical>) {
        let column = size.w / f64::from(self.grid_width);
        let row = size.h / f64::from(self.grid_height);
        (
            Point::from((
                origin.x + f64::from(self.x) * column,
                origin.y + f64::from(self.y) * row,
            )),
            Size::from((f64::from(self.width) * column, f64::from(self.height) * row)),
        )
    }
}

/// Double-buffered placement of one surface; `None` without one.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ExactPlacementState(Option<GridRect>);

impl Cacheable for ExactPlacementState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Whether a surface has a live placement object.
#[derive(Default)]
struct PlacementObject(Mutex<bool>);

pub(super) fn init(display: &DisplayHandle) {
    display.create_global::<RuntimeState, DenialExactPlacementManagerV1, _>(1, ());
}

/// The surface's committed placement.
pub(super) fn current(states: &SurfaceData) -> Option<GridRect> {
    states.cached_state.get::<ExactPlacementState>().current().0
}

fn set_pending(surface: &WlSurface, rect: Option<GridRect>) {
    with_states(surface, |states| {
        states.cached_state.get::<ExactPlacementState>().pending().0 = rect;
    });
}

impl GlobalDispatch<DenialExactPlacementManagerV1, ()> for RuntimeState {
    fn can_view(client: Client, _data: &()) -> bool {
        super::security_context::is_unsandboxed_client(&client)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<DenialExactPlacementManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<DenialExactPlacementManagerV1, ()> for RuntimeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &DenialExactPlacementManagerV1,
        request: denial_exact_placement_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_exact_placement_manager_v1::Request::GetPlacement { id, surface } => {
                let exists = with_states(&surface, |states| {
                    let object = states
                        .data_map
                        .get_or_insert_threadsafe(PlacementObject::default);
                    let mut live = object.0.lock().unwrap_or_else(|p| p.into_inner());
                    std::mem::replace(&mut *live, true)
                });
                if exists {
                    resource.post_error(
                        denial_exact_placement_manager_v1::Error::PlacementExists,
                        "the surface already has a placement object",
                    );
                    return;
                }
                data_init.init(id, surface);
            }
            denial_exact_placement_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<DenialExactPlacementV1, WlSurface> for RuntimeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &DenialExactPlacementV1,
        request: denial_exact_placement_v1::Request,
        surface: &WlSurface,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_exact_placement_v1::Request::SetRectangle {
                x,
                y,
                width,
                height,
                grid_width,
                grid_height,
            } => {
                if grid_width == 0 || grid_height == 0 || width <= 0 || height <= 0 {
                    resource.post_error(
                        denial_exact_placement_v1::Error::InvalidGrid,
                        "a grid dimension is zero or the rectangle is empty",
                    );
                    return;
                }
                if surface.is_alive() {
                    set_pending(
                        surface,
                        Some(GridRect {
                            x,
                            y,
                            width,
                            height,
                            grid_width,
                            grid_height,
                        }),
                    );
                }
            }
            denial_exact_placement_v1::Request::Destroy => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        _resource: &DenialExactPlacementV1,
        surface: &WlSurface,
    ) {
        if !surface.is_alive() {
            return;
        }
        set_pending(surface, None);
        with_states(surface, |states| {
            if let Some(object) = states.data_map.get::<PlacementObject>() {
                *object.0.lock().unwrap_or_else(|p| p.into_inner()) = false;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_pixel_edges_land_on_the_parent_pixels() {
        // A 3392x2400 buffer shown at 1.5: the parent is 2261.33 logical
        // pixels wide in exact terms, 2261 as Wayland rounds it.
        let rect = GridRect {
            x: 1,
            y: 2,
            width: 1280,
            height: 720,
            grid_width: 3392,
            grid_height: 2400,
        };
        let (origin, size) = rect.place((10.0, 20.0).into(), (2261.0, 1600.0).into());
        let column = 2261.0 / 3392.0;
        assert_eq!(origin.x, 10.0 + column);
        assert_eq!(origin.y, 20.0 + 2.0 * 1600.0 / 2400.0);
        assert_eq!(size.w, 1280.0 * column);
        assert_eq!(size.h, 720.0 * 1600.0 / 2400.0);
        // The edge ratio matches the parent's own buffer mapping exactly.
        assert!((size.w / 2261.0 - 1280.0 / 3392.0).abs() < 1e-12);
    }
}
