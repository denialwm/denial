//! Stable window identity and compositor-owned per-window state.
//!
//! Protocol objects are adapters at the edge. Once a surface becomes a window,
//! policy is keyed by `WindowId` so the rest of the compositor does not need to
//! care whether the client arrived through XDG shell or Xwayland.

use denial_stagecraft::fast_map::FastHashMap as HashMap;

use super::*;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) struct WindowId(u64);

impl WindowId {
    pub(super) fn new(raw: u64) -> Self {
        debug_assert_ne!(raw, 0);
        Self(raw)
    }

    pub(super) const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Default)]
pub(super) struct WindowRecord {
    pub(super) geometry_intent: Option<WindowGeometryIntent>,
    pub(super) layout_preview_size: Option<Size<i32, Logical>>,
    pub(super) restore_geometry: Option<Rectangle<i32, Logical>>,
    pub(super) layout_restore_geometry: Option<Rectangle<i32, Logical>>,
    pub(super) mobile_restore: Option<(WindowGeometryIntent, WindowPlacementState)>,
    /// Where the window was on a desk while it is on the phone.
    pub(super) desk_placement: Option<phone_desk::DeskPlacement>,
    pub(super) layout_insertion_anchor: Option<ObjectId>,
    pub(super) restored_position: bool,
    pub(super) client_geometry_state_requested: bool,
    /// The root surface has shown a buffer since it last mapped. Until then a
    /// size hint that arrives with the first buffer still decides tiling.
    pub(super) shown: bool,
    /// The client asked for full screen while on the phone: it gets the whole
    /// output and the shell hides the status bar over it.
    pub(super) mobile_fullscreen: bool,
    pub(super) pending_client_sized_placement: Option<PendingClientSizedPlacement>,
    pub(super) pending_auxiliary_toplevel_placement: Option<PendingAuxiliaryToplevelPlacement>,
    pub(super) placed_transient_parent: Option<ObjectId>,
    pub(super) placed_transient_parent_geometry: Option<Rectangle<i32, Logical>>,
    pub(super) shell_presentation: Option<window_presentation::ShellWindowPresentation>,
    pub(super) vertical_restore_geometry: Option<(f64, f64)>,
    pub(super) minimized: bool,
    pub(super) pinned: bool,
    /// Out of the layouts, by a window rule.
    pub(super) floating: bool,
    pub(super) visible: bool,
    pub(super) workspace: Option<workspace::WorkspaceLocation>,
    pub(super) minimized_output: Option<OutputId>,
    /// When the window last got the keyboard, counted over all windows
    /// (`WindowRegistry::note_focus`). `None`: not since it came to its
    /// workspace, which then has no reason to bring it to the front.
    pub(super) last_focus: Option<u64>,
}

#[derive(Default)]
pub(super) struct WindowRegistry {
    windows: HashMap<WindowId, WindowRecord>,
    focus_count: u64,
}

impl WindowRegistry {
    pub(super) fn ensure(&mut self, id: WindowId) -> &mut WindowRecord {
        self.windows.entry(id).or_default()
    }

    pub(super) fn get(&self, id: WindowId) -> Option<&WindowRecord> {
        self.windows.get(&id)
    }

    pub(super) fn get_mut(&mut self, id: WindowId) -> Option<&mut WindowRecord> {
        self.windows.get_mut(&id)
    }

    pub(super) fn remove(&mut self, id: WindowId) -> Option<WindowRecord> {
        self.windows.remove(&id)
    }

    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut WindowRecord> {
        self.windows.values_mut()
    }

    /// The keyboard goes to this window.
    pub(super) fn note_focus(&mut self, id: WindowId) {
        if let Some(record) = self.windows.get_mut(&id) {
            self.focus_count += 1;
            record.last_focus = Some(self.focus_count);
        }
    }

    /// The window that had the keyboard last among those of a workspace.
    pub(super) fn last_focused(&self, location: workspace::WorkspaceLocation) -> Option<WindowId> {
        self.windows
            .iter()
            .filter(|(_, record)| record.workspace == Some(location))
            .filter_map(|(&id, record)| Some((record.last_focus?, id)))
            .max()
            .map(|(_, id)| id)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (WindowId, &WindowRecord)> {
        self.windows.iter().map(|(&id, record)| (id, record))
    }
}

impl WaylandFrontend {
    pub(super) fn window_id_for_surface(&self, surface: &ObjectId) -> Option<WindowId> {
        self.surfaces.stable_id(surface).map(WindowId::new)
    }

    pub(super) fn window_record(&self, id: u64) -> Option<&WindowRecord> {
        self.window_registry.get(WindowId::new(id))
    }

    pub(super) fn window_record_mut(&mut self, id: u64) -> Option<&mut WindowRecord> {
        self.window_registry.get_mut(WindowId::new(id))
    }

    pub(super) fn window_record_for_surface(&self, surface: &ObjectId) -> Option<&WindowRecord> {
        self.window_registry
            .get(self.window_id_for_surface(surface)?)
    }

    pub(super) fn window_record_for_surface_mut(
        &mut self,
        surface: &ObjectId,
    ) -> Option<&mut WindowRecord> {
        let id = self.window_id_for_surface(surface)?;
        self.window_registry.get_mut(id)
    }

    pub(super) fn ensure_window_record_for_surface(
        &mut self,
        surface: &ObjectId,
    ) -> Option<&mut WindowRecord> {
        let id = self.window_id_for_surface(surface)?;
        Some(self.window_registry.ensure(id))
    }

    pub(super) fn register_window(&mut self, surface: &WlSurface) -> WindowId {
        let id = WindowId::new(self.register_surface(surface));
        self.window_registry.ensure(id);
        id
    }

    pub(super) fn window_is_minimized(&self, id: u64) -> bool {
        self.window_record(id)
            .is_some_and(|record| record.minimized)
    }

    pub(super) fn surface_is_minimized(&self, surface: &ObjectId) -> bool {
        self.window_record_for_surface(surface)
            .is_some_and(|record| record.minimized)
    }

    pub(super) fn window_id_is_pinned(&self, id: u64) -> bool {
        self.window_record(id).is_some_and(|record| record.pinned)
    }

    pub(super) fn window_id_is_visible(&self, id: u64) -> bool {
        self.window_record(id).is_some_and(|record| record.visible)
    }

    pub(super) fn window_expects_sample(&self, id: u64) -> bool {
        !self.input_visibility_known || self.window_id_is_visible(id)
    }

    pub(super) fn surface_expects_sample(&self, id: u64) -> bool {
        // Cursor and newly published surfaces have no desktop visibility
        // entry yet. Preserve their conservative lifetime contract. Once
        // known, a covered child must not wait for a sample that cannot occur.
        !self.input_visibility_known
            || !self.scene_surface_windows.contains_key(&id)
            || self.sampled_surface_ids.contains(&id)
    }

    pub(super) fn clear_visible_windows(&mut self) {
        for record in self.window_registry.values_mut() {
            record.visible = false;
        }
    }

    pub(super) fn take_shell_presentation(
        &mut self,
        surface: &ObjectId,
    ) -> Option<window_presentation::ShellWindowPresentation> {
        self.window_record_for_surface_mut(surface)?
            .shell_presentation
            .take()
    }

    pub(super) fn set_shell_presentation(
        &mut self,
        surface: &ObjectId,
        presentation: window_presentation::ShellWindowPresentation,
    ) {
        if let Some(record) = self.ensure_window_record_for_surface(surface) {
            record.shell_presentation = Some(presentation);
        }
    }

    pub(super) fn take_restore_geometry(
        &mut self,
        surface: &ObjectId,
    ) -> Option<Rectangle<i32, Logical>> {
        self.window_record_for_surface_mut(surface)?
            .restore_geometry
            .take()
    }

    pub(super) fn clear_restore_geometry(&mut self, surface: &ObjectId) {
        if let Some(record) = self.window_record_for_surface_mut(surface) {
            record.restore_geometry = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(output: u64, workspace: u8) -> workspace::WorkspaceLocation {
        workspace::WorkspaceLocation {
            output: OutputId(output),
            workspace,
        }
    }

    fn registry(windows: &[(u64, workspace::WorkspaceLocation)]) -> WindowRegistry {
        let mut registry = WindowRegistry::default();
        for &(id, location) in windows {
            registry.ensure(WindowId::new(id)).workspace = Some(location);
        }
        registry
    }

    #[test]
    fn a_workspace_remembers_the_window_that_had_the_keyboard_last() {
        let (here, there) = (place(1, 1), place(1, 2));
        let mut registry = registry(&[(10, here), (11, here), (12, there), (13, here)]);
        assert_eq!(registry.last_focused(here), None);
        for id in [11, 10, 11, 12] {
            registry.note_focus(WindowId::new(id));
        }
        assert_eq!(registry.last_focused(here), Some(WindowId::new(11)));
        assert_eq!(registry.last_focused(there), Some(WindowId::new(12)));
        // Its dialog had the keyboard, and closed while the workspace was away.
        registry.note_focus(WindowId::new(13));
        assert_eq!(registry.last_focused(here), Some(WindowId::new(13)));
        registry.remove(WindowId::new(13));
        assert_eq!(registry.last_focused(here), Some(WindowId::new(11)));
    }

    #[test]
    fn a_window_is_remembered_where_it_is_now() {
        let (left, right) = (place(1, 1), place(2, 1));
        let mut registry = registry(&[(10, left), (20, right)]);
        for id in [10, 20] {
            registry.note_focus(WindowId::new(id));
        }
        // A new window gets the keyboard before it has a workspace.
        registry.ensure(WindowId::new(11));
        registry.note_focus(WindowId::new(11));
        assert_eq!(registry.last_focused(left), Some(WindowId::new(10)));
        registry.ensure(WindowId::new(11)).workspace = Some(left);
        assert_eq!(registry.last_focused(left), Some(WindowId::new(11)));
        // Dragged to the other display, it is that display's window.
        registry.ensure(WindowId::new(11)).workspace = Some(right);
        assert_eq!(registry.last_focused(left), Some(WindowId::new(10)));
        assert_eq!(registry.last_focused(right), Some(WindowId::new(11)));
    }
}
