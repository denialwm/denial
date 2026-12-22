//! Mobile split groups built on `denial_window_layout::SplitTree`.
//!
//! Mobile windows start standalone and full-bleed. The user enters split view
//! explicitly from Recents by holding and dragging a preview onto another
//! preview, and exits by holding and separating a tile back out in Recents.
//! Groups always hold at least two windows; dropping to one dissolves the
//! group and restores ordinary full-bleed mobile presentation.

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use tracing::info;

use super::super::window_layout::{
    LayoutAxis, LayoutDirection, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, SplitTree,
};
use super::super::wire::{SplitDividerDescription, WindowGeometry};
use super::insets::{MOBILE_HOME_INSET, MOBILE_STATUS_INSET, configure_mobile_toplevel};
use super::managed_window::ManagedWindow;
use super::{WaylandFrontend, WindowGeometryAuthority};

/// Outer breathing room around a mobile split layout, in logical pixels.
pub(super) const MOBILE_SPLIT_OUTER_INSET: i32 = 8;

/// Gap between adjacent mobile split tiles, wide enough to seat the pill handle.
pub(super) const MOBILE_SPLIT_GAP: i32 = 12;

/// Minimum output dimensions for multi-way Dwindle splitting beyond two panes.
const MULTI_SPLIT_MIN_SHORTEST_SIDE: i32 = 720;
const MULTI_SPLIT_MIN_WIDTH: i32 = 1000;

/// Minimum dimensions each resulting half must retain when splitting a tile
/// beyond two panes on a landscape tablet.
const MULTI_SPLIT_MIN_TILE_WIDTH: i32 = 260;
const MULTI_SPLIT_MIN_TILE_HEIGHT: i32 = 220;

#[derive(Clone, Debug)]
struct MobileSplitGroup {
    id: u64,
    tree: SplitTree<ObjectId>,
}

#[derive(Debug)]
pub(super) struct MobileSplitState {
    next_group_id: u64,
    groups: Vec<MobileSplitGroup>,
    dividers: Vec<SplitDividerDescription>,
}

impl Default for MobileSplitState {
    fn default() -> Self {
        Self {
            next_group_id: 1,
            groups: Vec::new(),
            dividers: Vec::new(),
        }
    }
}

impl MobileSplitState {
    pub(super) fn clear(&mut self) -> Vec<ObjectId> {
        let mut released = Vec::new();
        for group in self.groups.drain(..) {
            released.extend(group.tree.window_ids());
        }
        self.dividers.clear();
        released
    }

    pub(super) fn group_id_for(&self, root: &ObjectId) -> Option<u64> {
        self.groups
            .iter()
            .find_map(|group| group.tree.contains(root).then_some(group.id))
    }

    pub(super) fn siblings_of(&self, root: &ObjectId) -> Vec<ObjectId> {
        let Some(group) = self.groups.iter().find(|group| group.tree.contains(root)) else {
            return Vec::new();
        };
        group
            .tree
            .window_ids()
            .into_iter()
            .filter(|candidate| candidate != root)
            .collect()
    }

    pub(super) fn dividers(&self) -> &[SplitDividerDescription] {
        &self.dividers
    }

    fn take_next_group_id(&mut self) -> u64 {
        let id = self.next_group_id.max(1);
        self.next_group_id = id.wrapping_add(1).max(1);
        id
    }
}

pub(super) fn can_multi_split_output(output_size: Size<i32, Logical>) -> bool {
    output_size.w > output_size.h
        && output_size.w.min(output_size.h) >= MULTI_SPLIT_MIN_SHORTEST_SIDE
        && output_size.w >= MULTI_SPLIT_MIN_WIDTH
}

fn split_direction_matches_natural_axis(
    direction: Option<LayoutDirection>,
    output_size: Size<i32, Logical>,
) -> bool {
    match direction {
        None => true,
        Some(LayoutDirection::Left | LayoutDirection::Right) => output_size.w >= output_size.h,
        Some(LayoutDirection::Up | LayoutDirection::Down) => output_size.h > output_size.w,
    }
}

pub(super) fn mobile_split_work_area_for(
    output: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let top = (MOBILE_STATUS_INSET + MOBILE_SPLIT_OUTER_INSET).min((output.size.h - 2).max(0));
    let bottom = (MOBILE_HOME_INSET as i32 + MOBILE_SPLIT_OUTER_INSET)
        .min((output.size.h - top - 2).max(0));
    let side = MOBILE_SPLIT_OUTER_INSET.min(((output.size.w - 2) / 2).max(0));
    Rectangle::new(
        Point::from((output.loc.x + side, output.loc.y + top)),
        Size::from((
            (output.size.w - side * 2).max(2),
            (output.size.h - top - bottom).max(2),
        )),
    )
}

impl WaylandFrontend {
    pub(super) fn surface_in_mobile_split(&self, root: &ObjectId) -> bool {
        self.mobile_shell && self.mobile_splits.group_id_for(root).is_some()
    }

    pub(super) fn window_in_mobile_split(&self, window: &Window) -> bool {
        if !self.mobile_shell {
            return false;
        }
        self.window_root_surface(window)
            .is_some_and(|root| self.mobile_splits.group_id_for(&root.id()).is_some())
    }

    pub(super) fn mobile_split_group_id_for_surface(&self, root: &ObjectId) -> u64 {
        if !self.mobile_shell {
            return 0;
        }
        self.mobile_splits.group_id_for(root).unwrap_or(0)
    }

    pub(super) fn mobile_split_dividers(&self) -> Vec<SplitDividerDescription> {
        if !self.mobile_shell {
            return Vec::new();
        }
        self.mobile_splits.dividers().to_vec()
    }

    fn mobile_split_output_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.phone_output()
            .map(|output| output.logical_geometry)
            .or_else(|| self.fallback_output_geometry())
    }

    fn mobile_split_eligible(&self, window: &Window) -> bool {
        if !self.mobile_shell || !self.window_on_phone(window) {
            return false;
        }
        let Some(root) = self.window_root_surface(window) else {
            return false;
        };
        if !root.is_alive() || self.window_has_transient_parent(window) {
            return false;
        }
        ManagedWindow::new(window).is_some_and(|managed| {
            let facts = managed.facts();
            !facts.override_redirect && !facts.auxiliary
        })
    }

    /// Joins `window_id` into `target_window_id`'s mobile split group, creating
    /// a new two-window split group when `target_window_id` is standalone.
    pub(super) fn join_mobile_split_group(
        &mut self,
        window_id: u64,
        target_window_id: u64,
        direction: Option<LayoutDirection>,
    ) -> bool {
        if !self.mobile_shell || window_id == 0 || target_window_id == 0 || window_id == target_window_id
        {
            return false;
        }
        let (Some(window), Some(target)) =
            (self.window_for_id(window_id), self.window_for_id(target_window_id))
        else {
            return false;
        };
        if !self.mobile_split_eligible(&window) || !self.mobile_split_eligible(&target) {
            return false;
        }
        let (Some(window_root), Some(target_root)) = (
            self.window_root_surface(&window).map(|s| s.id()),
            self.window_root_surface(&target).map(|s| s.id()),
        ) else {
            return false;
        };
        let Some(output_geometry) = self.mobile_split_output_geometry() else {
            return false;
        };
        let work_area = mobile_split_work_area_for(output_geometry);

        // If target already belongs to a group, enforce landscape / screen-estate
        // limits before adding a 3rd+ pane.
        let target_group_index = self
            .mobile_splits
            .groups
            .iter()
            .position(|group| group.tree.contains(&target_root));
        if let Some(group_index) = target_group_index {
            let already_same_group = self.mobile_splits.groups[group_index]
                .tree
                .contains(&window_root);
            let leaf_count = self.mobile_splits.groups[group_index].tree.leaf_count();
            if !already_same_group {
                if !can_multi_split_output(output_geometry.size) {
                    return false;
                }
                let (placements, _) = self.mobile_splits.groups[group_index]
                    .tree
                    .arrange_with_dividers(work_area, MOBILE_SPLIT_GAP);
                if let Some(target_rect) = placements
                    .iter()
                    .find(|placement| placement.window == target_root)
                    .map(|placement| placement.geometry)
                {
                    let split_axis = match direction {
                        Some(LayoutDirection::Left | LayoutDirection::Right) => {
                            LayoutAxis::Horizontal
                        }
                        Some(LayoutDirection::Up | LayoutDirection::Down) => LayoutAxis::Vertical,
                        None => {
                            if target_rect.size.w >= target_rect.size.h {
                                LayoutAxis::Horizontal
                            } else {
                                LayoutAxis::Vertical
                            }
                        }
                    };
                    let fits = match split_axis {
                        LayoutAxis::Horizontal => {
                            (target_rect.size.w - MOBILE_SPLIT_GAP) / 2 >= MULTI_SPLIT_MIN_TILE_WIDTH
                                && target_rect.size.h >= MULTI_SPLIT_MIN_TILE_HEIGHT
                        }
                        LayoutAxis::Vertical => {
                            target_rect.size.w >= MULTI_SPLIT_MIN_TILE_WIDTH
                                && (target_rect.size.h - MOBILE_SPLIT_GAP) / 2
                                    >= MULTI_SPLIT_MIN_TILE_HEIGHT
                        }
                    };
                    if !fits {
                        return false;
                    }
                }
                let _ = leaf_count;
            } else if leaf_count <= 2 && direction.is_none() {
                return false;
            }
        }

        // Remove `window_root` from any existing group first.
        let dissolved_survivors = self.detach_root_from_mobile_splits(&window_root);

        // Re-locate target's group after potential dissolution above.
        if let Some(group) = self
            .mobile_splits
            .groups
            .iter_mut()
            .find(|group| group.tree.contains(&target_root))
        {
            let pin_axis = direction.is_some();
            if !group
                .tree
                .split_beside(&target_root, window_root.clone(), direction, pin_axis)
            {
                return false;
            }
            info!(
                group_id = group.id,
                window_id,
                target_window_id,
                leaves = group.tree.leaf_count(),
                "added window to mobile split group"
            );
        } else {
            let adaptive_axis = split_direction_matches_natural_axis(direction, output_geometry.size);
            let group_id = self.mobile_splits.take_next_group_id();
            let tree = SplitTree::new_pair(
                target_root.clone(),
                window_root.clone(),
                direction,
                adaptive_axis,
            );
            self.mobile_splits.groups.push(MobileSplitGroup {
                id: group_id,
                tree,
            });
            info!(
                group_id,
                window_id,
                target_window_id,
                adaptive_axis,
                "created mobile split group"
            );
        }

        for survivor in dissolved_survivors {
            if survivor != target_root
                && survivor != window_root
                && let Some(window) = self.window_for_object_id(&survivor)
            {
                if let Some(target) = self.mobile_window_geometry(&window) {
                    self.wake_minimized_for_resize(&window, target.size);
                }
                self.configure_mobile_window(&window);
            }
        }

        self.arrange_mobile_split_groups();
        self.send_system_insets();
        true
    }

    /// Separates `window_id` from its mobile split group, dissolving the group
    /// if only one window remains and restoring full-bleed mobile geometry.
    pub(super) fn leave_mobile_split_group(&mut self, window_id: u64) -> bool {
        let Some(window) = self.window_for_id(window_id) else {
            return false;
        };
        let Some(root) = self.window_root_surface(&window).map(|s| s.id()) else {
            return false;
        };
        if !self.remove_surface_from_mobile_splits(&root) {
            return false;
        }
        if let Some(target) = self.mobile_window_geometry(&window) {
            self.wake_minimized_for_resize(&window, target.size);
        }
        self.configure_mobile_window(&window);
        self.send_system_insets();
        info!(window_id, "separated window from mobile split group");
        true
    }

    /// Removes a closed, detached, or moved-to-desk root surface from mobile
    /// split groups. Any lone surviving window returns to full-bleed mobile.
    pub(super) fn remove_surface_from_mobile_splits(&mut self, root: &ObjectId) -> bool {
        if self.mobile_splits.group_id_for(root).is_none() {
            return false;
        }
        let dissolved_survivors = self.detach_root_from_mobile_splits(root);
        for survivor in dissolved_survivors {
            if let Some(window) = self.window_for_object_id(&survivor) {
                if let Some(target) = self.mobile_window_geometry(&window) {
                    self.wake_minimized_for_resize(&window, target.size);
                }
                self.configure_mobile_window(&window);
            }
        }
        self.arrange_mobile_split_groups();
        self.send_system_insets();
        true
    }

    /// Updates a split divider's ratio and configures all affected tiles once.
    pub(super) fn resize_mobile_split_divider(
        &mut self,
        group_id: u64,
        path: u64,
        ratio: f64,
    ) -> bool {
        if !self.mobile_shell || group_id == 0 || !ratio.is_finite() {
            return false;
        }
        let clamped = ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
        let Some(group) = self
            .mobile_splits
            .groups
            .iter_mut()
            .find(|group| group.id == group_id)
        else {
            return false;
        };
        if !group.tree.set_divider_ratio(path, clamped) {
            return false;
        }
        self.arrange_mobile_split_groups();
        true
    }

    /// Restores every minimized sibling sharing `window`'s mobile split group
    /// so tapping or switching to a split brings all of its panes live together.
    pub(super) fn restore_mobile_split_siblings(&mut self, window: &Window) {
        if !self.mobile_shell {
            return;
        }
        let Some(root) = self.window_root_surface(window).map(|s| s.id()) else {
            return;
        };
        let siblings = self.mobile_splits.siblings_of(&root);
        if siblings.is_empty() {
            return;
        }
        for sibling_root in siblings {
            let Some(sibling) = self.window_for_object_id(&sibling_root) else {
                continue;
            };
            let resumed = self.set_surface_minimized(sibling_root, false);
            if resumed && let Some(managed) = ManagedWindow::new(&sibling) {
                managed.prepare_minimized(false, self.window_covered(&sibling));
            }
            self.raise_window(&sibling, false);
        }
        self.arrange_mobile_split_groups();
    }

    /// Clears all mobile split groups when leaving mobile presentation.
    pub(super) fn clear_mobile_split_groups(&mut self) {
        self.mobile_splits.clear();
    }

    /// Computes and applies tile rectangles for every mobile split group and
    /// refreshes the published divider descriptions.
    pub(super) fn arrange_mobile_split_groups(&mut self) -> bool {
        if !self.mobile_shell || self.mobile_splits.groups.is_empty() {
            self.mobile_splits.dividers.clear();
            return false;
        }
        let Some(output_geometry) = self.mobile_split_output_geometry() else {
            self.mobile_splits.dividers.clear();
            return false;
        };
        let base_work_area = mobile_split_work_area_for(output_geometry);

        // Drop stale or desk-moved leaves first.
        let stale_roots = self
            .mobile_splits
            .groups
            .iter()
            .flat_map(|group| group.tree.window_ids())
            .filter(|root| {
                self.window_for_object_id(root)
                    .is_none_or(|window| !self.window_on_phone(&window))
            })
            .collect::<Vec<_>>();
        let mut dissolved_survivors = Vec::new();
        for stale in stale_roots {
            dissolved_survivors.extend(self.detach_root_from_mobile_splits(&stale));
        }
        for survivor in dissolved_survivors {
            if let Some(window) = self.window_for_object_id(&survivor) {
                if let Some(target) = self.mobile_window_geometry(&window) {
                    self.wake_minimized_for_resize(&window, target.size);
                }
                self.configure_mobile_window(&window);
            }
        }

        // Refresh client minimum-size hints for every leaf in every group.
        let min_updates = self
            .mobile_splits
            .groups
            .iter()
            .flat_map(|group| group.tree.window_ids())
            .filter_map(|root| {
                let window = self.window_for_object_id(&root)?;
                let min = ManagedWindow::new(&window)?.facts().minimum_size;
                Some((root, min))
            })
            .collect::<Vec<_>>();
        for (root, min) in min_updates {
            for group in &mut self.mobile_splits.groups {
                if group.tree.contains(&root) {
                    group.tree.update_minimum_size(&root, min);
                }
            }
        }

        let mut next_dividers = Vec::new();
        let mut changed = false;
        let atlas_origin = self.atlas_origin;
        let keyboard_height = if self.settings.resize_apps_above_keyboard() {
            i32::try_from(self.keyboard_insets.height).unwrap_or(0)
        } else {
            0
        };

        let group_plans = self
            .mobile_splits
            .groups
            .iter()
            .map(|group| {
                let (_, probe_dividers) =
                    group.tree.arrange_with_dividers(base_work_area, MOBILE_SPLIT_GAP);
                let has_vertical_split = probe_dividers
                    .iter()
                    .any(|divider| divider.axis == LayoutAxis::Vertical);
                let mut work_area = base_work_area;
                if keyboard_height > 0 && !has_vertical_split {
                    let keyboard_top = output_geometry.loc.y + output_geometry.size.h - keyboard_height;
                    let max_bottom = keyboard_top.saturating_sub(MOBILE_SPLIT_OUTER_INSET);
                    let current_bottom = work_area.loc.y + work_area.size.h;
                    if max_bottom < current_bottom {
                        work_area.size.h = (max_bottom - work_area.loc.y).max(2);
                    }
                }
                let (placements, dividers) =
                    group.tree.arrange_with_dividers(work_area, MOBILE_SPLIT_GAP);
                (group.id, placements, dividers)
            })
            .collect::<Vec<_>>();

        for (group_id, placements, dividers) in group_plans {
            for divider in dividers {
                let (Some(first_id), Some(second_id)) = (
                    self.surfaces.stable_id(&divider.first_window),
                    self.surfaces.stable_id(&divider.second_window),
                ) else {
                    continue;
                };
                next_dividers.push(SplitDividerDescription {
                    group_id,
                    path: divider.path,
                    axis: match divider.axis {
                        LayoutAxis::Horizontal => 0,
                        LayoutAxis::Vertical => 1,
                    },
                    ratio: divider.ratio,
                    rect: WindowGeometry {
                        x: f64::from(divider.geometry.loc.x) - atlas_origin.x,
                        y: f64::from(divider.geometry.loc.y) - atlas_origin.y,
                        width: f64::from(divider.geometry.size.w),
                        height: f64::from(divider.geometry.size.h),
                    },
                    bounds: WindowGeometry {
                        x: f64::from(divider.bounds.loc.x) - atlas_origin.x,
                        y: f64::from(divider.bounds.loc.y) - atlas_origin.y,
                        width: f64::from(divider.bounds.size.w),
                        height: f64::from(divider.bounds.size.h),
                    },
                    first_window_id: first_id,
                    second_window_id: second_id,
                });
            }

            for placement in placements {
                let Some(window) = self.window_for_object_id(&placement.window) else {
                    continue;
                };
                let fullscreen = self
                    .window_record_for_surface(&placement.window)
                    .is_some_and(|record| record.mobile_fullscreen);
                if fullscreen {
                    if let Some(toplevel) = window.toplevel() {
                        configure_mobile_toplevel(toplevel, output_geometry.size, true);
                    }
                    if self.window_geometry_target(&window) != output_geometry {
                        self.set_window_geometry_target_with_authority(
                            &window,
                            output_geometry,
                            WindowGeometryAuthority::Exact,
                        );
                        changed = true;
                    }
                    continue;
                }
                let target = placement.geometry;
                let previous = self.window_geometry_target(&window);
                let committed_mismatch = self
                    .window_root_surface(&window)
                    .is_some_and(|root_surface| {
                        let expected = super::app_scale::client_size(&root_surface, target.size);
                        let committed = window.geometry().size;
                        (committed.w - expected.w).abs() > 4
                            || (committed.h - expected.h).abs() > 4
                    });
                if previous.size != target.size || committed_mismatch {
                    self.wake_minimized_for_resize(&window, target.size);
                }
                if let Some(toplevel) = window.toplevel() {
                    configure_mobile_toplevel(toplevel, target.size, false);
                }
                let authority_matches = self
                    .window_record_for_surface(&placement.window)
                    .and_then(|record| record.geometry_intent)
                    .is_some_and(|intent| {
                        intent.authority == WindowGeometryAuthority::Layout
                            && intent.target == target
                    });
                if previous != target || !authority_matches {
                    self.set_window_geometry_target_with_authority(
                        &window,
                        target,
                        WindowGeometryAuthority::Layout,
                    );
                    changed = true;
                }
            }
        }

        if self.mobile_splits.dividers != next_dividers {
            self.mobile_splits.dividers = next_dividers;
            changed = true;
        }
        changed
    }

    /// Computes how many logical pixels of the on-screen keyboard overlap
    /// `surface`'s split tile, so top tiles receive zero keyboard inset.
    pub(super) fn mobile_split_keyboard_overlap(&self, surface: &WlSurface) -> Option<u32> {
        let root = self
            .owning_toplevel_surface(surface)
            .unwrap_or_else(|| surface.clone());
        if !self.surface_in_mobile_split(&root.id()) {
            return None;
        }
        let height = i32::try_from(self.keyboard_insets.height).unwrap_or(0);
        if height <= 0 {
            return Some(0);
        }
        let output = self.mobile_split_output_geometry()?;
        let window = self.window_for_root_surface(&root)?;
        let geometry = self.window_geometry_target(&window);
        let keyboard_top = output.loc.y + output.size.h - height;
        let window_bottom = geometry.loc.y + geometry.size.h;
        Some(u32::try_from((window_bottom - keyboard_top).max(0)).unwrap_or(0))
    }

    fn detach_root_from_mobile_splits(&mut self, root: &ObjectId) -> Vec<ObjectId> {
        let mut survivors = Vec::new();
        let mut group_index = 0;
        while group_index < self.mobile_splits.groups.len() {
            if self.mobile_splits.groups[group_index].tree.remove(root) {
                if self.mobile_splits.groups[group_index].tree.leaf_count() < 2 {
                    let removed = self.mobile_splits.groups.remove(group_index);
                    survivors.extend(removed.tree.window_ids());
                    continue;
                }
            }
            group_index += 1;
        }
        survivors
    }

    pub(super) fn window_for_object_id(&self, root: &ObjectId) -> Option<Window> {
        self.space.elements().find_map(|window| {
            (self.window_root_surface(window).map(|s| s.id()) == Some(root.clone()))
                .then(|| window.clone())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_split_policy_allows_only_landscape_with_enough_space() {
        assert!(!can_multi_split_output(Size::from((412, 915))));
        assert!(!can_multi_split_output(Size::from((915, 412))));
        assert!(!can_multi_split_output(Size::from((800, 1280))));
        assert!(!can_multi_split_output(Size::from((960, 720))));
        assert!(can_multi_split_output(Size::from((1280, 720))));
        assert!(can_multi_split_output(Size::from((1280, 800))));
    }

    #[test]
    fn mobile_split_work_area_reserves_status_home_and_outer_insets() {
        let output = Rectangle::new((10, 20).into(), (800, 1280).into());
        let area = mobile_split_work_area_for(output);
        assert_eq!(area.loc.x, 10 + MOBILE_SPLIT_OUTER_INSET);
        assert_eq!(
            area.loc.y,
            20 + MOBILE_STATUS_INSET + MOBILE_SPLIT_OUTER_INSET
        );
        assert_eq!(area.size.w, 800 - MOBILE_SPLIT_OUTER_INSET * 2);
        assert_eq!(
            area.size.h,
            1280 - MOBILE_STATUS_INSET
                - i32::try_from(MOBILE_HOME_INSET).unwrap()
                - MOBILE_SPLIT_OUTER_INSET * 2
        );
    }

    #[test]
    fn split_direction_axis_matches_screen_orientation() {
        let portrait = Size::from((412, 915));
        let landscape = Size::from((915, 412));
        assert!(split_direction_matches_natural_axis(None, portrait));
        assert!(split_direction_matches_natural_axis(
            Some(LayoutDirection::Up),
            portrait
        ));
        assert!(split_direction_matches_natural_axis(
            Some(LayoutDirection::Down),
            portrait
        ));
        assert!(!split_direction_matches_natural_axis(
            Some(LayoutDirection::Left),
            portrait
        ));
        assert!(split_direction_matches_natural_axis(
            Some(LayoutDirection::Left),
            landscape
        ));
        assert!(split_direction_matches_natural_axis(
            Some(LayoutDirection::Right),
            landscape
        ));
        assert!(!split_direction_matches_natural_axis(
            Some(LayoutDirection::Up),
            landscape
        ));
    }
}
