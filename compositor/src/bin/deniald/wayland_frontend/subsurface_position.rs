//! A subsurface moves with its parent's commit.
//!
//! `wl_subsurface.set_position` takes effect when the parent's state is
//! applied, whether the subsurface is synchronized or not. Smithay keeps the
//! position in the subsurface's own state, so a desynchronized subsurface
//! moved with its own commit and never with its parent's: a page and the bar
//! above it could not move in one frame. Here the parent's commit carries the
//! positions of its subsurfaces, through its blockers and its own
//! synchronized parents, and a subsurface's own commit leaves its position
//! alone.

use std::sync::{Mutex, MutexGuard};

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource, Weak};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{
    Cacheable, SubsurfaceCachedState, SurfaceData, add_post_commit_hook, add_pre_commit_hook,
    get_children, get_parent, with_states,
};

/// The positions one commit of a parent gives its subsurfaces.
#[derive(Default)]
struct ChildPositions(Vec<(Weak<WlSurface>, Point<i32, Logical>)>);

impl Cacheable for ChildPositions {
    fn commit(&mut self, _display: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, into: &mut Self, _display: &DisplayHandle) {
        // In commit order: the last position of a subsurface wins.
        into.0.extend(self.0);
    }
}

/// Where the parent's last applied commit put a subsurface. `None` before
/// the first one: Smithay shows a new subsurface at its own commit already,
/// and there it belongs at the position it asked for.
#[derive(Default)]
struct AppliedPosition(Mutex<Option<Point<i32, Logical>>>);

impl AppliedPosition {
    fn lock(&self) -> MutexGuard<'_, Option<Point<i32, Logical>>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Marks a surface that has the commit hooks.
struct Hooked;

/// Makes the new subsurface `surface` move with `parent`'s commits.
pub(super) fn track<D: 'static>(surface: &WlSurface, parent: &WlSurface) {
    with_states(surface, |states| {
        *states
            .data_map
            .get_or_insert_threadsafe(AppliedPosition::default)
            .lock() = None;
    });
    install_hooks::<D>(surface);
    install_hooks::<D>(parent);
}

/// Converts the applied position of the surface behind `states` along with
/// Smithay's own copies of it.
pub(super) fn convert(
    states: &SurfaceData,
    convert: impl FnOnce(Point<i32, Logical>) -> Point<i32, Logical>,
) {
    if let Some(applied) = states.data_map.get::<AppliedPosition>() {
        let mut applied = applied.lock();
        *applied = applied.map(convert);
    }
}

fn install_hooks<D: 'static>(surface: &WlSurface) {
    if !with_states(surface, |states| {
        states.data_map.insert_if_missing_threadsafe(|| Hooked)
    }) {
        return;
    }
    add_pre_commit_hook::<D, _>(surface, |_, _, surface| take_child_positions(surface));
    add_post_commit_hook::<D, _>(surface, |_, _, surface| {
        keep_own_position(surface);
        place_children(surface);
    });
}

/// Puts the positions asked for `parent`'s subsurfaces into its commit.
fn take_child_positions(parent: &WlSurface) {
    let positions: Vec<_> = get_children(parent)
        .into_iter()
        .map(|child| {
            let position = with_states(&child, |states| {
                states
                    .cached_state
                    .get::<SubsurfaceCachedState>()
                    .pending()
                    .location
            });
            (child.downgrade(), position)
        })
        .collect();
    if !positions.is_empty() {
        with_states(parent, |states| {
            states.cached_state.get::<ChildPositions>().pending().0 = positions;
        });
    }
}

/// Undoes what `surface`'s own commit did to its position.
fn keep_own_position(surface: &WlSurface) {
    with_states(surface, |states| {
        if let Some(applied) = states.data_map.get::<AppliedPosition>()
            && let Some(position) = *applied.lock()
        {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location = position;
        }
    });
}

/// Moves `parent`'s subsurfaces to where its applied commit puts them.
fn place_children(parent: &WlSurface) {
    let positions = with_states(parent, |states| {
        std::mem::take(&mut states.cached_state.get::<ChildPositions>().current().0)
    });
    for (child, position) in positions {
        let Ok(child) = child.upgrade() else {
            continue;
        };
        if get_parent(&child).as_ref() != Some(parent) {
            continue;
        }
        with_states(&child, |states| {
            if let Some(applied) = states.data_map.get::<AppliedPosition>() {
                *applied.lock() = Some(position);
            }
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location = position;
        });
    }
}

#[cfg(test)]
#[path = "subsurface_position_tests.rs"]
mod tests;
