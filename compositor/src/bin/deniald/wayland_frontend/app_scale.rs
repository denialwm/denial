//! Apps drawn larger than the shell. A Wayland client that connects while
//! the apps scale is above 1 gets its inverse as Smithay's client scale: it
//! sees the screen that many times smaller and draws at that many times the
//! screen's fractional scale, so it fills the same pixels larger. Droidloom
//! keeps the screen's scale; it sizes Android apps by its own density.
//!
//! Smithay converts surfaces, input and outputs by the client scale. XDG
//! sizes, window geometry and popup positions stay in the client's units:
//! Denial converts what it sends and receives here. A client that makes a
//! layer surface is part of the desktop, not an app, and goes back to the
//! screen's scale.

use std::collections::VecDeque;
use std::sync::Mutex;

use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{
    RegionAttributes, SubsurfaceCachedState, SurfaceAttributes, with_states,
};
use smithay::wayland::shell::xdg::SurfaceCachedState;
use smithay::wayland::viewporter::ViewportCachedState;

use super::handlers::DenialClientState;

/// How many sizes asked of one window are remembered: those still in flight.
const ASKED_SIZES: usize = 4;

/// The scale a client connecting from `pid` draws apps at.
pub(super) fn connection_scale(pid: Option<i32>, apps_scale: f64) -> f64 {
    if apps_scale == 1.0 || pid.is_some_and(is_droidloom) {
        1.0
    } else {
        apps_scale
    }
}

fn is_droidloom(pid: i32) -> bool {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|program| {
            program
                .file_name()
                .map(|name| name.to_string_lossy().starts_with("droidloom"))
        })
        .unwrap_or(false)
}

/// How many logical pixels one of `client`'s own is.
pub(super) fn client_factor(client: &Client) -> f64 {
    client
        .get_data::<DenialClientState>()
        .map_or(1.0, DenialClientState::apps_scale)
}

/// How many logical pixels one of the own pixels of `surface`'s client is.
pub(super) fn factor(surface: &WlSurface) -> f64 {
    surface
        .client()
        .map_or(1.0, |client| client_factor(&client))
}

/// `length` logical pixels in `surface`'s client's own pixels, which the
/// insets protocol speaks in: a client drawing apps larger sees the screen,
/// and so the shell's bars and keyboard over it, that many times smaller.
pub(super) fn client_length(surface: &WlSurface, length: u32) -> u32 {
    length_in(factor(surface), length)
}

fn length_in(factor: f64, length: u32) -> u32 {
    if factor == 1.0 {
        return length;
    }
    (f64::from(length) / factor).round() as u32
}

/// Puts the client of a new layer surface back at the screen's scale.
/// Returns the previous scale when it was drawing apps larger, so existing
/// surfaces and outputs can be rescaled and notified.
pub(super) fn leave_apps(surface: &WlSurface) -> Option<f64> {
    let client = surface.client()?;
    let data = client.get_data::<DenialClientState>()?;
    let previous = data.apps_scale();
    if previous == 1.0 {
        return None;
    }
    data.set_apps_scale(1.0);
    Some(previous)
}

/// The sizes Denial asked of a window, in its client's units and in logical
/// pixels: the size the client commits maps back to exactly the one asked,
/// never to a neighbour that would make Denial ask again.
#[derive(Default)]
struct AskedSizes(Mutex<VecDeque<(Size<i32, Logical>, Size<i32, Logical>)>>);

/// `size`, logical, in the units of `surface`'s client, remembered so its
/// commit maps back to `size`. A zero side stays zero: the client chooses.
///
/// Rounds up to whole client pixels when enlarging apps so a buffer rendered at
/// `preferred_scale` always covers the full logical target and can be cropped
/// 1:1 instead of upscaled by one physical pixel (for example `608 / 1.5 =
/// 405.33 -> 406`, giving 1218 px for a 1216 px panel instead of 1215 px).
pub(super) fn client_size(surface: &WlSurface, size: Size<i32, Logical>) -> Size<i32, Logical> {
    let factor = factor(surface);
    if factor == 1.0 {
        return size;
    }
    let client = client_size_for(size, factor);
    with_states(surface, |states| {
        let asked = states
            .data_map
            .get_or_insert_threadsafe(AskedSizes::default);
        let mut asked = asked
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        asked.retain(|&(sent, _)| sent != client);
        if asked.len() == ASKED_SIZES {
            asked.pop_front();
        }
        asked.push_back((client, size));
    });
    client
}

/// `size`, logical, in the units of `surface`'s client, not remembered.
pub(super) fn client_bounds(surface: &WlSurface, size: Size<i32, Logical>) -> Size<i32, Logical> {
    client_size_for(size, factor(surface))
}

fn client_size_for(size: Size<i32, Logical>, factor: f64) -> Size<i32, Logical> {
    if factor <= 1.0 {
        return size;
    }
    let side = |value: i32| {
        if value > 0 {
            // Subtract a tiny epsilon before ceiling so exact quotients (e.g.
            // `762 / 1.524 = 500.0`) never overshoot by 1 due to f64 ULP drift.
            ((f64::from(value) / factor) - 1e-9)
                .ceil()
                .clamp(1.0, f64::from(i32::MAX)) as i32
        } else {
            value
        }
    };
    Size::from((side(size.w), side(size.h)))
}

/// Puts the window geometry and size limits `surface` committed in logical
/// pixels. Smithay replaces them with the client's on every applied commit
/// and calls the commit handler once after, which calls this first.
pub(super) fn convert_committed(surface: &WlSurface) {
    let factor = factor(surface);
    if factor == 1.0 {
        return;
    }
    with_states(surface, |states| {
        let asked = states
            .data_map
            .get::<AskedSizes>()
            .map(|asked| {
                asked
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
            })
            .unwrap_or_default();
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        if let Some(geometry) = current.geometry.as_mut() {
            geometry.loc = scale_point(geometry.loc, factor);
            geometry.size = asked
                .iter()
                .find(|&&(sent, _)| sent == geometry.size)
                .map_or_else(|| scale_size(geometry.size, factor), |&(_, size)| size);
        }
        current.min_size = scale_size(current.min_size, factor);
        current.max_size = scale_size(current.max_size, factor);
    });
}

/// Lowers the scale `surface`'s client draws apps at where its narrowest
/// window would be wider than `width`, logical, but never below the screen's
/// own scale. Returns `(previous_scale, new_scale)` when it changed, so
/// existing surfaces, outputs, scale and size can be updated. The size limits
/// must be converted already.
pub(super) fn fit_width(surface: &WlSurface, width: i32) -> Option<(f64, f64)> {
    let client = surface.client()?;
    let data = client.get_data::<DenialClientState>()?;
    let minimum = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .min_size
            .w
    });
    let previous = data.apps_scale();
    let fitting = fitting_scale(previous, minimum, width)?;
    data.set_apps_scale(fitting);
    Some((previous, fitting))
}

/// Rescales cached surface coordinates that Smithay converted at `old_scale`
/// (before `set_apps_scale` lowered the client's scale to `new_scale`).
///
/// Because `old_scale > 1.0`, dividing by `old_scale` and rounding recovers the
/// exact integer client coordinate before applying `new_scale`. This keeps
/// subsurfaces positioned before `fit_width` (such as Firefox's WebRender
/// subsurface) aligned with the reconfigured window geometry.
pub(super) fn rescale_surface(surface: &WlSurface, old_scale: f64, new_scale: f64) {
    if old_scale <= 0.0 || new_scale <= 0.0 || (old_scale - new_scale).abs() < f64::EPSILON {
        return;
    }
    with_states(surface, |states| {
        {
            let mut cached = states.cached_state.get::<SubsurfaceCachedState>();
            let current = cached.current();
            current.location = rescale_point(current.location, old_scale, new_scale);
            let pending = cached.pending();
            pending.location = rescale_point(pending.location, old_scale, new_scale);
        }
        super::subsurface_position::convert(states, |position| {
            rescale_point(position, old_scale, new_scale)
        });
        {
            let mut cached = states.cached_state.get::<ViewportCachedState>();
            if let Some(dst) = cached.current().dst.as_mut() {
                *dst = rescale_size(*dst, old_scale, new_scale);
            }
            if let Some(dst) = cached.pending().dst.as_mut() {
                *dst = rescale_size(*dst, old_scale, new_scale);
            }
        }
        {
            let mut cached = states.cached_state.get::<SurfaceAttributes>();
            rescale_surface_attributes(cached.current(), old_scale, new_scale);
            rescale_surface_attributes(cached.pending(), old_scale, new_scale);
        }
        {
            // Only `current()` has been converted by `convert_committed`;
            // `pending()` remains in raw client units until committed.
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let current = cached.current();
            if let Some(geometry) = current.geometry.as_mut() {
                *geometry = rescale_rect(*geometry, old_scale, new_scale);
            }
            current.min_size = rescale_size(current.min_size, old_scale, new_scale);
            current.max_size = rescale_size(current.max_size, old_scale, new_scale);
        }
        if let Some(asked) = states.data_map.get::<AskedSizes>() {
            asked
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
    });
}

fn rescale_surface_attributes(attrs: &mut SurfaceAttributes, old_scale: f64, new_scale: f64) {
    if let Some(region) = attrs.opaque_region.as_mut() {
        rescale_region(region, old_scale, new_scale);
    }
    if let Some(region) = attrs.input_region.as_mut() {
        rescale_region(region, old_scale, new_scale);
    }
    if let Some(delta) = attrs.buffer_delta.as_mut() {
        *delta = rescale_point(*delta, old_scale, new_scale);
    }
}

fn rescale_region(region: &mut RegionAttributes, old_scale: f64, new_scale: f64) {
    for (_, rect) in &mut region.rects {
        *rect = rescale_rect(*rect, old_scale, new_scale);
    }
}

fn rescale_i32(value: i32, old_scale: f64, new_scale: f64) -> i32 {
    let client = (f64::from(value) / old_scale).round();
    let scaled = if new_scale == 1.0 {
        client
    } else {
        (client * new_scale).round()
    };
    scaled.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn rescale_point(point: Point<i32, Logical>, old_scale: f64, new_scale: f64) -> Point<i32, Logical> {
    Point::from((
        rescale_i32(point.x, old_scale, new_scale),
        rescale_i32(point.y, old_scale, new_scale),
    ))
}

fn rescale_size(size: Size<i32, Logical>, old_scale: f64, new_scale: f64) -> Size<i32, Logical> {
    let side = |value: i32| {
        if value > 0 {
            rescale_i32(value, old_scale, new_scale).max(1)
        } else {
            value
        }
    };
    Size::from((side(size.w), side(size.h)))
}

fn rescale_rect(
    rect: Rectangle<i32, Logical>,
    old_scale: f64,
    new_scale: f64,
) -> Rectangle<i32, Logical> {
    Rectangle::new(
        rescale_point(rect.loc, old_scale, new_scale),
        rescale_size(rect.size, old_scale, new_scale),
    )
}

/// The scale below `scale` that brings `minimum`, a width at `scale`, down to
/// `width`. None where it fits as it is or `scale` enlarges nothing.
fn fitting_scale(scale: f64, minimum: i32, width: i32) -> Option<f64> {
    (scale > 1.0 && width > 0 && minimum > width)
        .then(|| (scale * f64::from(width) / f64::from(minimum)).max(1.0))
}

fn resolve_implicit_geometry_size(
    asked: &VecDeque<(Size<i32, Logical>, Size<i32, Logical>)>,
    bbox: Size<i32, Logical>,
    factor: f64,
) -> Option<Size<i32, Logical>> {
    if factor == 1.0 || bbox.w <= 0 || bbox.h <= 0 {
        return None;
    }
    asked.iter().rev().find_map(|&(sent, size)| {
        (scale_size(sent, factor) == bbox
            && size != bbox
            && size.w > 0
            && size.h > 0
            && size.w <= bbox.w
            && size.h <= bbox.h)
            .then_some(size)
    })
}

/// Effective window geometry before `snap_implicit_geometry` applies on a root
/// commit, so unchanged implicit-geometry frames do not appear to change size.
pub(super) fn effective_window_geometry(
    surface: &WlSurface,
    window: &smithay::desktop::Window,
) -> Rectangle<i32, Logical> {
    let geometry = window.geometry();
    let factor = factor(surface);
    if factor == 1.0 || geometry.size.w <= 0 || geometry.size.h <= 0 {
        return geometry;
    }
    with_states(surface, |states| {
        if states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .is_some()
        {
            return geometry;
        }
        let Some(asked) = states.data_map.get::<AskedSizes>() else {
            return geometry;
        };
        let asked = asked
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        resolve_implicit_geometry_size(&asked, geometry.size, factor)
            .map_or(geometry, |size| Rectangle::new(geometry.loc, size))
    })
}

/// Snaps an undeclared window geometry (client omitted `set_window_geometry`)
/// whose scaled surface bbox matches the rounded size Denial asked for back to
/// the exact logical size asked. Prevents configure loops and 1-pixel overflow
/// clips on scaled mobile and desktop apps.
pub(super) fn snap_implicit_geometry(surface: &WlSurface, bbox: Rectangle<i32, Logical>) {
    let factor = factor(surface);
    if factor == 1.0 || bbox.size.w <= 0 || bbox.size.h <= 0 {
        return;
    }
    with_states(surface, |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        if current.geometry.is_some() {
            return;
        }
        let Some(asked) = states.data_map.get::<AskedSizes>() else {
            return;
        };
        let asked = asked
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(size) = resolve_implicit_geometry_size(&asked, bbox.size, factor) {
            current.geometry = Some(Rectangle::new(bbox.loc, size));
        }
    });
}

/// A point of `surface`'s client, such as a popup's offset, in logical pixels.
pub(super) fn logical_point(
    surface: &WlSurface,
    point: Point<i32, Logical>,
) -> Point<i32, Logical> {
    scale_point(point, factor(surface))
}

/// A rectangle of `client`, such as a text cursor, in logical pixels.
pub(super) fn logical_rectangle(
    client: &Client,
    rectangle: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let factor = client_factor(client);
    Rectangle::new(
        scale_point(rectangle.loc, factor),
        scale_size(rectangle.size, factor),
    )
}

pub(super) fn scale_point(point: Point<i32, Logical>, by: f64) -> Point<i32, Logical> {
    if by == 1.0 {
        return point;
    }
    Point::from((scale(point.x, by), scale(point.y, by)))
}

pub(super) fn scale_size(size: Size<i32, Logical>, by: f64) -> Size<i32, Logical> {
    if by == 1.0 {
        return size;
    }
    let side = |value: i32| {
        if value > 0 {
            scale(value, by).max(1)
        } else {
            value
        }
    };
    Size::from((side(size.w), side(size.h)))
}

fn scale(value: i32, by: f64) -> i32 {
    (f64::from(value) * by)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Recovers the unrounded logical coordinate `client * factor` from a value
/// Smithay stored as `round(client * factor)` when `factor > 1.0`. Because
/// adjacent client integers map at least `factor > 1.0` apart, dividing by
/// `factor` and rounding recovers the exact integer client coordinate.
fn exact_logical_i32(value: i32, factor: f64) -> f64 {
    if factor <= 1.0 + 1e-6 {
        return f64::from(value);
    }
    (f64::from(value) / factor).round() * factor
}

/// Unrounded logical point for a subsurface offset stored by Smithay at
/// `client_scale = 1 / factor`.
pub(super) fn exact_logical_point(point: Point<i32, Logical>, factor: f64) -> Point<f64, Logical> {
    Point::from((
        exact_logical_i32(point.x, factor),
        exact_logical_i32(point.y, factor),
    ))
}

/// Unrounded logical size for a surface destination stored by Smithay at
/// `client_scale = 1 / factor`.
pub(super) fn exact_logical_size(size: Size<i32, Logical>, factor: f64) -> Size<f64, Logical> {
    Size::from((
        exact_logical_i32(size.w, factor),
        exact_logical_i32(size.h, factor),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_sides_stay_for_the_client_to_choose() {
        assert_eq!(scale_size(Size::from((0, 801)), 0.5), Size::from((0, 401)));
        assert_eq!(scale_size(Size::from((1, 1)), 0.25), Size::from((1, 1)));
    }

    #[test]
    fn points_round_to_the_nearest_pixel() {
        assert_eq!(
            scale_point(Point::from((-3, 7)), 1.5),
            Point::from((-5, 11))
        );
    }

    #[test]
    fn an_app_too_wide_for_the_phone_is_enlarged_less() {
        // Firefox is never narrower than 500 of its pixels: 875 at 1.75, on
        // a screen 762 wide.
        let minimum = scale_size(Size::from((500, 120)), 1.75).w;
        let fitting = fitting_scale(1.75, minimum, 762).unwrap();
        assert_eq!(scale_size(Size::from((762, 1168)), fitting.recip()).w, 500);
        assert_eq!(scale_size(Size::from((500, 120)), fitting).w, 762);
        assert_eq!(fitting_scale(fitting, 762, 762), None);
        assert_eq!(fitting_scale(1.75, 700, 762), None);
        // Too wide at the screen's own scale as well.
        assert_eq!(fitting_scale(1.5, 1500, 762), Some(1.0));
        assert_eq!(fitting_scale(1.0, 1500, 762), None);
    }

    #[test]
    fn inset_lengths_are_in_the_clients_pixels() {
        // The shell's 414 px keyboard over an app drawn at App size 1.5.
        assert_eq!(length_in(1.5, 414), 276);
        assert_eq!(length_in(1.5, 48), 32);
        assert_eq!(length_in(1.0, 414), 414);
        assert_eq!(length_in(1.25, 0), 0);
    }

    #[test]
    fn implicit_geometry_snaps_rounded_client_bbox_back_to_asked_size() {
        // At apps_scale = 1.5, asking for 610x1308 sends 407x872, whose scaled
        // surface bbox rounds to 611x1308.
        let mut asked = VecDeque::new();
        let logical = Size::from((610, 1308));
        let sent = scale_size(logical, 1.5_f64.recip());
        assert_eq!(sent, Size::from((407, 872)));
        asked.push_back((sent, logical));

        let bbox = scale_size(sent, 1.5);
        assert_eq!(bbox, Size::from((611, 1308)));
        assert_eq!(resolve_implicit_geometry_size(&asked, bbox, 1.5), Some(logical));

        // An unrelated client size is never snapped.
        assert_eq!(
            resolve_implicit_geometry_size(&asked, Size::from((600, 900)), 1.5),
            None
        );

        // If rounding produced a smaller bbox than asked (e.g. 1.75 scale),
        // snapping is skipped so geometry never exceeds the surface bbox.
        let mut asked_down = VecDeque::new();
        let logical_down = Size::from((608, 1308));
        let sent_down = scale_size(logical_down, 1.75_f64.recip());
        asked_down.push_back((sent_down, logical_down));
        let bbox_down = scale_size(sent_down, 1.75);
        assert_eq!(bbox_down.w, 607);
        assert_eq!(resolve_implicit_geometry_size(&asked_down, bbox_down, 1.75), None);
    }

    #[test]
    fn rescaling_cached_coordinates_recovers_exact_client_offsets() {
        // Firefox sets subsurface position (20, 20) while apps_scale is 1.5
        // (stored as (30, 30)), then fit_width lowers apps_scale to 610/512.
        let old_scale = 1.5;
        let new_scale = 610.0 / 512.0;
        let initial = scale_point(Point::from((20, 20)), old_scale);
        assert_eq!(initial, Point::from((30, 30)));
        assert_eq!(
            rescale_point(initial, old_scale, new_scale),
            scale_point(Point::from((20, 20)), new_scale)
        );
        assert_eq!(rescale_point(initial, old_scale, new_scale), Point::from((24, 24)));

        // Leaving apps scale back to 1.0 restores exact client coordinates.
        assert_eq!(rescale_point(initial, old_scale, 1.0), Point::from((20, 20)));
        let neg = scale_point(Point::from((-200, -198)), old_scale);
        assert_eq!(rescale_point(neg, old_scale, 1.0), Point::from((-200, -198)));

        // Viewport sizes and zero limits stay consistent across scale drops.
        let dst = scale_size(Size::from((512, 1098)), old_scale);
        assert_eq!(
            rescale_size(dst, old_scale, new_scale),
            scale_size(Size::from((512, 1098)), new_scale)
        );
        assert_eq!(rescale_size(Size::from((0, 0)), old_scale, new_scale), Size::from((0, 0)));
    }

    #[test]
    fn client_size_rounds_up_so_enlarged_buffers_cover_the_screen() {
        // RedMagic 11 Pro (1216x2688 -> 608x1344 logical at 2x), apps_scale 1.5:
        // 608 / 1.5 = 405.33 -> 406 (1218 px buffer, cropped 1:1 to 1216 px).
        assert_eq!(client_size_for(Size::from((608, 1344)), 1.5), Size::from((406, 896)));
        // Moto Edge 70 (1220x2712 -> 610x1356 logical at 2x):
        assert_eq!(client_size_for(Size::from((610, 1356)), 1.5), Size::from((407, 904)));
        // OnePlus 12R (1264x2780 -> 632x1390 logical at 2x):
        assert_eq!(client_size_for(Size::from((632, 1390)), 1.5), Size::from((422, 927)));
        // Exact quotients must not overshoot by 1 due to floating-point drift.
        let minimum = scale_size(Size::from((500, 120)), 1.75).w;
        let fitting = fitting_scale(1.75, minimum, 762).unwrap();
        assert_eq!(client_size_for(Size::from((762, 1168)), fitting).w, 500);
        // Zero sides remain zero; scale 1.0 stays unchanged.
        assert_eq!(client_size_for(Size::from((0, 608)), 1.5), Size::from((0, 406)));
        assert_eq!(client_size_for(Size::from((608, 1344)), 1.0), Size::from((608, 1344)));
    }

    #[test]
    fn exact_logical_recovers_unrounded_surface_geometry() {
        // Moto Edge 70 Vector5 at apps_scale = 1.5:
        // client root 407x904 -> Smithay 611x1356 -> exact 610.5x1356.0.
        assert_eq!(
            exact_logical_size(scale_size(Size::from((407, 904)), 1.5), 1.5),
            Size::from((610.5, 1356.0))
        );
        // Firefox subsurface offset (0, 93) and size (407, 811) ->
        // exact (0.0, 139.5) and (610.5, 1216.5): 139.5 + 1216.5 == 1356.0.
        assert_eq!(
            exact_logical_point(scale_point(Point::from((0, 93)), 1.5), 1.5),
            Point::from((0.0, 139.5))
        );
        assert_eq!(
            exact_logical_size(scale_size(Size::from((407, 811)), 1.5), 1.5),
            Size::from((610.5, 1216.5))
        );
        // Negative subsurface offsets recover exact client units too.
        assert_eq!(
            exact_logical_point(scale_point(Point::from((-5, -3)), 1.5), 1.5),
            Point::from((-7.5, -4.5))
        );
        // Scale 1.0 passes through unchanged.
        assert_eq!(
            exact_logical_size(Size::from((608, 1344)), 1.0),
            Size::from((608.0, 1344.0))
        );
    }
}
