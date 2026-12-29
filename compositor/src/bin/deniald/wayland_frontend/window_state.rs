//! Window identity, placement, membership, and local-shell state.

use super::managed_window::{ClientWindowState, ManagedWindow};
use super::window_presentation::{ShellFullscreenUnderlay, ShellWindowPresentation};
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ManagedWindowPresentation {
    pub(super) fullscreen: bool,
    pub(super) maximized: bool,
    pub(super) server_side_decorated: bool,
    pub(super) client_title_bar: bool,
}

fn xdg_transient_parent_surface(window: &Window) -> Option<WlSurface> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|attributes| {
                attributes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .parent
                    .clone()
            })
    })
}

impl WaylandFrontend {
    pub(crate) fn window_root_surface(&self, window: &Window) -> Option<WlSurface> {
        window.wl_surface().map(|surface| surface.into_owned())
    }

    pub(super) fn keyboard_focus_for_window(&self, window: &Window) -> Option<KeyboardFocusTarget> {
        ManagedWindow::new(window)?.keyboard_focus_target()
    }

    /// Mints a one-shot token for a user launch initiated by Denial's shell.
    pub(crate) fn create_launch_activation_token(&mut self) -> String {
        self.xdg_activation_state
            .retain_tokens(|_, data| data.timestamp.elapsed() <= XDG_ACTIVATION_TOKEN_LIFETIME);
        let (token, _) = self.xdg_activation_state.create_external_token(None);
        token.to_string()
    }

    /// Raises a desktop window in both compositor and X11 stacking state.
    ///
    /// `Space` owns Denial's visual and Wayland hit-test order, but rootless
    /// Xwayland keeps an independent X stack. Leaving the latter unchanged can
    /// make an X client below the visible window continue receiving pointer
    /// events in their overlap.
    pub(super) fn raise_window(&mut self, window: &Window, activate: bool) {
        let family_root = self.transient_family_root(window);
        let mut raise_order = self.transient_stack_from(&family_root);
        if &family_root != window {
            // Preserve sibling order while making the explicitly activated
            // branch the topmost branch of its transient family.
            raise_order.extend(self.transient_stack_from(window));
        }
        for candidate in &raise_order {
            self.space
                .raise_element(candidate, activate && candidate == window);
        }
        if activate {
            // Dialogs float outside managed layouts, but activating one still
            // selects the parent's tile or scrolling column.
            self.activate_layout_window(&family_root);
        }
        let pinned_windows = {
            let raised_family_is_pinned = raise_order
                .iter()
                .any(|candidate| self.window_is_pinned(candidate));
            if raised_family_is_pinned {
                Vec::new()
            } else {
                let mut pinned_roots = Vec::new();
                for candidate in self
                    .space
                    .elements()
                    .filter(|candidate| self.window_is_pinned(candidate))
                {
                    let root = self.transient_family_root(candidate);
                    if !pinned_roots.contains(&root) {
                        pinned_roots.push(root);
                    }
                }
                let mut pinned = Vec::new();
                for root in pinned_roots {
                    for candidate in self.transient_stack_from(&root) {
                        if !pinned.contains(&candidate) {
                            pinned.push(candidate);
                        }
                    }
                }
                pinned
            }
        };
        for pinned in &pinned_windows {
            self.space.raise_element(pinned, false);
        }
        self.xwayland.raise_windows(&raise_order);
        self.xwayland.raise_windows(&pinned_windows);
    }

    pub(super) fn transient_parent_window(&self, window: &Window) -> Option<Window> {
        if window.toplevel().is_some() {
            return xdg_transient_parent_surface(window)
                .and_then(|parent| self.window_for_root_surface(&parent));
        }
        let parent_id = ManagedWindow::new(window)?.facts().transient_parent_id?;
        self.space
            .elements()
            .find(|candidate| {
                ManagedWindow::new(candidate).and_then(|window| window.facts().protocol_window_id)
                    == Some(parent_id)
            })
            .cloned()
    }

    fn transient_family_root(&self, window: &Window) -> Window {
        let mut root = window.clone();
        // A client must not be able to make compositor traversal unbounded
        // with a malformed transient cycle. Every successful step consumes
        // one possible mapped window in the family.
        for _ in 0..self.space.elements().count() {
            let Some(parent) = self.transient_parent_window(&root) else {
                break;
            };
            if parent == root {
                break;
            }
            root = parent;
        }
        root
    }

    fn transient_depth_below(&self, window: &Window, ancestor: &Window) -> Option<usize> {
        let mut current = window.clone();
        for depth in 0..=self.space.elements().count() {
            if &current == ancestor {
                return Some(depth);
            }
            let parent = self.transient_parent_window(&current)?;
            if parent == current {
                return None;
            }
            current = parent;
        }
        None
    }

    /// Returns one transient subtree in parent-before-child order while
    /// retaining the existing visual order between siblings.
    fn transient_stack_from(&self, root: &Window) -> Vec<Window> {
        let members = self
            .space
            .elements()
            .filter_map(|candidate| {
                self.transient_depth_below(candidate, root)
                    .map(|_| candidate.clone())
            })
            .collect::<Vec<_>>();
        let mut ordered: Vec<Window> = Vec::with_capacity(members.len());
        while ordered.len() < members.len() {
            let next = members.iter().find(|candidate| {
                !ordered.contains(*candidate)
                    && self
                        .transient_parent_window(candidate)
                        .is_none_or(|parent| {
                            !members.contains(&parent) || ordered.contains(&parent)
                        })
            });
            let Some(next) = next else {
                // Preserve a deterministic stack even for a malformed cycle;
                // traversal was already bounded while selecting the family.
                let remaining = members
                    .iter()
                    .filter(|candidate| !ordered.contains(*candidate))
                    .cloned()
                    .collect::<Vec<_>>();
                ordered.extend(remaining);
                break;
            };
            ordered.push(next.clone());
        }
        ordered
    }

    pub(super) fn window_for_id(&self, window_id: u64) -> Option<Window> {
        let surface = self.surfaces_by_id.get(&window_id)?;
        self.window_for_root_surface(surface)
    }

    pub(super) fn window_shell_fullscreen_locked(&self, window: &Window) -> bool {
        self.window_root_surface(window)
            .and_then(|root_surface| {
                self.window_record_for_surface(&root_surface.id())?
                    .shell_presentation
            })
            .is_some_and(ShellWindowPresentation::is_fullscreen)
    }

    /// Resolves the presentation state of every managed client window.
    ///
    /// XDG and Xwayland only differ in how their protocol state is read. From
    /// this boundary onward the Flutter scene, frame policy, input locking and
    /// native actions consume one backend-neutral state record.
    pub(super) fn managed_window_presentation(&self, window: &Window) -> ManagedWindowPresentation {
        let facts = ManagedWindow::new(window).map(|window| window.facts());
        let client = facts
            .map(|facts| facts.client_state)
            .unwrap_or_else(ClientWindowState::default);
        let root = self.window_root_surface(window);
        let shell_presentation = root
            .as_ref()
            .and_then(|root| self.window_record_for_surface(&root.id()))
            .and_then(|record| record.shell_presentation);
        let shell_fullscreen =
            shell_presentation.is_some_and(ShellWindowPresentation::is_fullscreen);
        let shell_maximized =
            shell_presentation.is_some_and(ShellWindowPresentation::has_maximized_underlay);
        let layout_maximized = root
            .as_ref()
            .is_some_and(|root| self.window_layout.is_maximized(&root.id()));
        let fullscreen = client.fullscreen || shell_fullscreen;
        ManagedWindowPresentation {
            fullscreen,
            maximized: !fullscreen && (client.maximized || shell_maximized || layout_maximized),
            server_side_decorated: facts.is_some_and(|facts| facts.server_side_decorated),
            client_title_bar: facts.is_some_and(|facts| facts.client_title_bar),
        }
    }

    pub(super) fn window_is_pinned(&self, window: &Window) -> bool {
        let own_id = self
            .window_root_surface(window)
            .and_then(|surface| self.surface_id(&surface));
        own_id.is_some_and(|window_id| self.window_id_is_pinned(window_id))
            || self
                .transient_parent_stable_id(window)
                .is_some_and(|window_id| self.window_id_is_pinned(window_id))
    }

    /// Pins `window_id` above every layout, or unpins it, and returns whether
    /// that changed anything. A client window leaves or rejoins its layout at
    /// once; a newly pinned one is raised, and activated only when `activate`
    /// says so (the user's shortcut, not a client's own request). X11 windows
    /// see the pin as `_NET_WM_STATE_ABOVE`.
    pub(super) fn set_window_pinned(
        &mut self,
        window_id: u64,
        window: Option<&Window>,
        pinned: bool,
        activate: bool,
    ) -> bool {
        let record = self.window_registry.ensure(WindowId::new(window_id));
        if record.pinned == pinned {
            return false;
        }
        record.pinned = pinned;
        let Some(window) = window else {
            return true;
        };
        #[cfg(feature = "xwayland")]
        if let Some(surface) = window.x11_surface()
            && surface.is_above() != pinned
            && let Err(error) = surface.set_above(pinned)
        {
            warn!(%error, window = surface.window_id(), "could not publish an X11 window's pin");
        }
        // Pinned windows are floating overlays in every layout. Reconcile
        // immediately so pinning collapses the vacated tile and restores the
        // saved stacking rectangle, while unpinning enrolls the current
        // floating rectangle as the next restore geometry.
        self.reconcile_window_layout(window);
        if pinned {
            self.raise_window(window, activate);
        }
        true
    }

    pub(super) fn window_geometry_locked(&self, window: &Window) -> bool {
        let Some(root_surface) = self.window_root_surface(window) else {
            return false;
        };
        let record = self.window_record_for_surface(&root_surface.id());
        if record
            .and_then(|record| record.shell_presentation)
            .is_some_and(ShellWindowPresentation::is_fullscreen)
            || record
                .and_then(|record| record.geometry_intent)
                .is_some_and(|intent| intent.authority == WindowGeometryAuthority::Exact)
        {
            return true;
        }
        let Some(window_id) = self.surface_id(&root_surface) else {
            return false;
        };
        self.input_layout.as_ref().is_some_and(|layout| {
            layout
                .windows
                .iter()
                .any(|region| region.window_id == window_id && region.geometry_locked())
        })
    }

    pub(super) fn exact_window_geometry(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        self.mobile_window_geometry(window)
            .or_else(|| self.recorded_exact_window_geometry(window))
    }

    /// The exact target last recorded for the window, ignoring the mobile
    /// policy. Mobile reconciliation compares against this: the policy
    /// rectangle itself would always match and suppress the configure.
    pub(super) fn recorded_exact_window_geometry(
        &self,
        window: &Window,
    ) -> Option<Rectangle<i32, Logical>> {
        self.window_root_surface(window).and_then(|surface| {
            self.window_record_for_surface(&surface.id())?
                .geometry_intent
                .as_ref()
                .filter(|intent| intent.authority == WindowGeometryAuthority::Exact)
                .map(|intent| intent.target)
        })
    }

    pub(super) fn window_geometry_authoritative(&self, window: &Window) -> bool {
        self.window_root_surface(window).is_some_and(|surface| {
            self.window_record_for_surface(&surface.id())
                .and_then(|record| record.geometry_intent)
                .is_some_and(|intent| intent.authority.persistent())
        })
    }

    pub(super) fn window_for_root_surface(&self, surface: &WlSurface) -> Option<Window> {
        // Fast O(1) lookup via output membership; fall back to `Space` so
        // windows mapped before membership assignment or during teardown
        // (when `window.alive()` is already false or membership was removed)
        // are never missed.
        if let Some(window) = self.output_window_membership.window_by_key(&surface.id()) {
            return Some(window.clone());
        }
        self.space
            .elements()
            .find(|window| self.window_root_surface(window).as_ref() == Some(surface))
            .cloned()
    }

    pub(super) fn window_identity(&self, window: &Window) -> Option<WindowIdentity> {
        ManagedWindow::new(window)?.identity()
    }

    pub(super) fn window_has_same_identity_sibling(
        &self,
        window: &Window,
        identity: &WindowIdentity,
    ) -> bool {
        self.space.elements().any(|candidate| {
            candidate != window && self.window_identity(candidate).as_ref() == Some(identity)
        })
    }

    pub(super) fn mark_client_geometry_state_request(&mut self, surface: &WlSurface) {
        if let Some(record) = self.ensure_window_record_for_surface(&surface.id()) {
            record.client_geometry_state_requested = true;
        }
    }

    pub(super) fn window_has_transient_parent(&self, window: &Window) -> bool {
        if window.toplevel().is_some() {
            return xdg_transient_parent_surface(window).is_some();
        }
        ManagedWindow::new(window)
            .is_some_and(|window| window.facts().transient_parent_id.is_some())
    }

    /// Reconciles a live XDG toplevel after either xdg-shell or xdg-foreign
    /// changes its parent. Both protocol paths update the same Smithay parent
    /// state, so layout membership, placement and stacking remain one policy.
    pub(super) fn reconcile_xdg_parent_change(&mut self, window: &Window) {
        let previous_target = self.window_geometry_target(window);
        self.reconcile_window_layout(window);
        self.reconcile_xdg_transient_window_placement(window);
        self.raise_window(window, false);
        if self.window_geometry_target(window) != previous_target {
            self.update_window_output_membership(window);
        }
    }

    pub(super) fn forget_xdg_transient_window_placement(&mut self, window: &Window) {
        if let Some(root) = window.toplevel().map(|toplevel| toplevel.wl_surface()) {
            if let Some(record) = self.window_record_for_surface_mut(&root.id()) {
                record.placed_transient_parent = None;
                record.placed_transient_parent_geometry = None;
            }
        }
    }

    pub(super) fn transient_parent_stable_id(&self, window: &Window) -> Option<u64> {
        self.transient_parent_window(window)
            .and_then(|parent| self.window_root_surface(&parent))
            .and_then(|root| self.surfaces.stable_id(&root.id()))
    }

    /// Places a parented XDG toplevel once its client-selected size exists and
    /// recenters it whenever the parent geometry changes.
    ///
    /// `new_toplevel` runs before the client can submit `set_parent`, and the
    /// initial size-less configure intentionally lets the client choose the
    /// dialog dimensions. The first committed buffer is therefore the first
    /// point where both halves of transient placement are authoritative.
    pub(super) fn reconcile_xdg_transient_window_placement(
        &mut self,
        window: &Window,
    ) -> Option<Rectangle<i32, Logical>> {
        if self.window_on_phone(window) {
            return None;
        }
        let root = window.toplevel()?.wl_surface();
        let object_id = root.id();
        let Some(parent_surface) = xdg_transient_parent_surface(window) else {
            if let Some(record) = self.window_record_for_surface_mut(&object_id) {
                record.placed_transient_parent = None;
                record.placed_transient_parent_geometry = None;
            }
            return None;
        };
        let client = ManagedWindow::new(window)?.facts().client_state;
        if client.fullscreen || client.maximized {
            return None;
        }
        let committed = window.geometry();
        if committed.size.w <= 0 || committed.size.h <= 0 {
            return None;
        }
        let parent = self.window_for_root_surface(&parent_surface)?;
        let parent_geometry = self.window_geometry_target(&parent);
        let parent_id = parent_surface.id();
        let (same_parent, same_parent_geometry) = self
            .window_record_for_surface(&object_id)
            .map_or((false, false), |record| {
                (
                    record.placed_transient_parent.as_ref() == Some(&parent_id),
                    record.placed_transient_parent_geometry == Some(parent_geometry),
                )
            });
        if same_parent && same_parent_geometry {
            return None;
        }
        let output_geometry = self
            .output_for_geometry(parent_geometry)
            .map(|output| output.logical_geometry)
            .or_else(|| self.fallback_output_geometry())?;
        let target = centered_transient_geometry(committed.size, parent_geometry, output_geometry);
        let geometry_changed = self.window_geometry_target(window) != target;
        if geometry_changed {
            self.set_window_geometry_target(window, target);
        }
        let record = self.ensure_window_record_for_surface(&object_id)?;
        record.placed_transient_parent = Some(parent_id.clone());
        record.placed_transient_parent_geometry = Some(parent_geometry);

        if let (Some(window_id), Some(parent_id)) =
            (self.surface_id(root), self.surface_id(&parent_surface))
            && let Some(parent_location) = self.workspace_location(parent_id)
        {
            self.window_registry
                .ensure(WindowId::new(window_id))
                .workspace = Some(parent_location);
        }

        if !same_parent {
            info!(
                x = target.loc.x,
                y = target.loc.y,
                width = target.size.w,
                height = target.size.h,
                parent = ?parent_id,
                "placed parented Wayland toplevel"
            );
        }
        geometry_changed.then_some(target)
    }

    /// Reconciles a transient subtree after its root moves or resizes.
    /// Parent-before-child order keeps nested dialogs centered on the updated
    /// geometry of their immediate parent.
    pub(super) fn reconcile_xdg_transient_descendant_placements(
        &mut self,
        parent: &Window,
    ) -> bool {
        let descendants = self.transient_stack_from(parent);
        descendants
            .into_iter()
            .filter(|candidate| candidate != parent && candidate.toplevel().is_some())
            .fold(false, |changed, candidate| {
                self.reconcile_xdg_transient_window_placement(&candidate)
                    .is_some()
                    || changed
            })
    }

    fn window_output_eligible(&self, entry: &WaylandOutput) -> bool {
        self.input_deck_output != Some(entry.id)
            && (self.input_deck_output.is_none() || entry.powered)
    }

    fn first_window_output(&self) -> Option<&WaylandOutput> {
        self.outputs
            .iter()
            .find(|entry| self.window_output_eligible(entry))
            .or_else(|| self.outputs.first())
    }

    pub(super) fn fallback_output_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        let pointer = Point::<i32, Logical>::from((
            self.pointer_location.x.floor() as i32,
            self.pointer_location.y.floor() as i32,
        ));
        self.outputs
            .iter()
            .find(|entry| {
                self.window_output_eligible(entry) && entry.logical_geometry.contains(pointer)
            })
            .or_else(|| self.first_window_output())
            .map(|entry| entry.logical_geometry)
    }

    /// Remembers where an XDG toplevel was created until its role metadata and
    /// client-selected size are committed. Some Chromium applications model
    /// small auxiliary panels as unparented toplevels rather than xdg_popup;
    /// their same-app sibling is the only reliable relationship they expose.
    pub(super) fn defer_initial_auxiliary_toplevel_placement(&mut self, surface: &WlSurface) {
        let pointer_location = Point::<i32, Logical>::from((
            self.pointer_location.x.floor() as i32,
            self.pointer_location.y.floor() as i32,
        ));
        let Some(output_id) = self
            .outputs
            .iter()
            .find(|output| {
                self.window_output_eligible(output)
                    && output.logical_geometry.contains(pointer_location)
            })
            .or_else(|| self.first_window_output())
            .map(|output| output.id)
        else {
            return;
        };
        if let Some(record) = self.ensure_window_record_for_surface(&surface.id()) {
            record.pending_auxiliary_toplevel_placement = Some(PendingAuxiliaryToplevelPlacement {
                pointer_location,
                output_id,
            });
        }
    }

    pub(super) fn restored_placement_for_identity(
        &self,
        identity: &WindowIdentity,
        fallback_output: Rectangle<i32, Logical>,
    ) -> Option<RestoredWindowPlacement> {
        // Desktop placement restoration must never pull a desk window back onto
        // the phone panel or onto an output reserved as an input deck.
        let phone_with_desk = self.phone_with_desk();
        let desktop_fallback = if phone_with_desk {
            self.outputs
                .iter()
                .find(|entry| {
                    self.window_output_eligible(entry)
                        && self.output_is_desk(entry)
                        && entry.logical_geometry == fallback_output
                })
                .or_else(|| {
                    self.outputs
                        .iter()
                        .find(|entry| self.window_output_eligible(entry) && self.output_is_desk(entry))
                })
                .map(|entry| entry.logical_geometry)
                .unwrap_or(fallback_output)
        } else {
            fallback_output
        };
        self.window_placements.restored_placement(
            identity,
            self.outputs
                .iter()
                .filter(|entry| {
                    self.window_output_eligible(entry)
                        && (!phone_with_desk || self.output_is_desk(entry))
                })
                .map(|entry| (entry.connector.clone(), entry.logical_geometry)),
            desktop_fallback,
        )
    }

    pub(super) fn window_placement_state(&self, window: &Window) -> WindowPlacementState {
        let state = ManagedWindow::new(window)
            .map(|window| {
                let client = window.facts().client_state;
                WindowPlacementState {
                    maximized: client.maximized,
                    fullscreen: client.fullscreen,
                }
            })
            .unwrap_or_default();
        let state = self
            .window_root_surface(window)
            .map_or(state, |root| WindowPlacementState {
                maximized: state.maximized
                    || self
                        .window_record_for_surface(&root.id())
                        .and_then(|record| record.shell_presentation)
                        .is_some_and(ShellWindowPresentation::has_maximized_underlay)
                    || self.window_layout.is_maximized(&root.id()),
                fullscreen: state.fullscreen
                    || self
                        .window_record_for_surface(&root.id())
                        .and_then(|record| record.shell_presentation)
                        .is_some_and(ShellWindowPresentation::is_fullscreen),
            });
        state
    }

    pub(super) fn apply_restored_window_state(
        &mut self,
        window: &Window,
        normal_geometry: Rectangle<i32, Logical>,
        state: WindowPlacementState,
    ) -> Rectangle<i32, Logical> {
        if !state.maximized && !state.fullscreen {
            return normal_geometry;
        }
        let Some(root) = self.window_root_surface(window) else {
            return normal_geometry;
        };
        let Some((output, output_geometry)) = self
            .output_for_geometry(normal_geometry)
            .map(|entry| (entry.output.clone(), entry.logical_geometry))
        else {
            return normal_geometry;
        };
        let object_id = root.id();
        let mut maximized_target = normal_geometry;
        if state.maximized {
            let frame = self.maximize_work_area(Some(&output), output_geometry);
            maximized_target = shell_content_geometry(frame, self.maximized_frame_for(window));
        }
        if state.fullscreen {
            self.ensure_window_record_for_surface(&object_id)
                .expect("managed window has no stable id")
                .shell_presentation = Some(ShellWindowPresentation::Fullscreen {
                return_geometry: if state.maximized {
                    maximized_target
                } else {
                    normal_geometry
                },
                underlay: if state.maximized {
                    ShellFullscreenUnderlay::Maximized { normal_geometry }
                } else {
                    ShellFullscreenUnderlay::Normal
                },
            });
            shell_content_geometry(output_geometry, self.frame_for(window))
        } else {
            self.ensure_window_record_for_surface(&object_id)
                .expect("managed window has no stable id")
                .shell_presentation = Some(ShellWindowPresentation::Maximized { normal_geometry });
            maximized_target
        }
    }

    pub(super) fn window_is_picture_in_picture(&self, window: &Window) -> bool {
        let Some(managed) = ManagedWindow::new(window) else {
            return false;
        };
        let (title, app_id) = managed.metadata();
        let app_id = (!app_id.is_empty()).then_some(app_id.as_str());
        super::window_rules::is_picture_in_picture(app_id, &title)
    }

    /// Pins a Picture-in-Picture window on its initial XDG commit so it floats
    /// always-on-top above every desktop layout and opens in the bottom-right
    /// corner when it has no saved position.
    pub(super) fn open_picture_in_picture(&mut self, window: &Window) {
        if self.window_on_phone(window) || self.window_has_transient_parent(window) {
            return;
        }
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        if toplevel.is_initial_configure_sent()
            || self.window_rule(window).is_some()
            || !self.window_is_picture_in_picture(window)
        {
            return;
        }
        let root = toplevel.wl_surface();
        let Some(window_id) = self.surface_id(root) else {
            return;
        };
        self.set_window_pinned(window_id, None, true, false);
        let has_saved_location = self.window_identity(window).is_some_and(|identity| {
            !self.window_has_same_identity_sibling(window, &identity)
                && self
                    .fallback_output_geometry()
                    .and_then(|fallback| self.restored_placement_for_identity(&identity, fallback))
                    .is_some()
        });
        let fallback_output = if has_saved_location {
            None
        } else {
            let geometry = self.window_geometry_target(window);
            self.output_for_geometry(geometry)
                .or_else(|| self.first_window_output())
                .map(|output| (output.id, output.logical_geometry))
        };
        let object_id = root.id();
        let Some(record) = self.ensure_window_record_for_surface(&object_id) else {
            return;
        };
        record.pending_auxiliary_toplevel_placement = None;
        if let Some((output_id, output_geometry)) = fallback_output {
            record.restored_position = true;
            record.pending_client_sized_placement = Some(PendingClientSizedPlacement {
                requested_location: output_geometry.loc,
                output_id,
                position: Some((1.0, 1.0)),
                margin: super::window_rules::PIP_MARGIN,
            });
        }
    }

    /// Pins a Picture-in-Picture window whose title arrives after the initial
    /// commit but before its first buffer (for example Chromium's PiP window).
    pub(super) fn adopt_picture_in_picture_before_first_buffer(&mut self, window: &Window) {
        if self.window_on_phone(window)
            || self.window_has_transient_parent(window)
            || self.window_is_pinned(window)
            || self.window_rule(window).is_some()
            || !self.window_is_picture_in_picture(window)
            // Let `open_picture_in_picture` handle windows whose PiP metadata
            // already arrived before the initial commit so saved positions restore.
            || !window
                .toplevel()
                .is_some_and(|toplevel| toplevel.is_initial_configure_sent())
        {
            return;
        }
        let Some(root) = self.window_root_surface(window) else {
            return;
        };
        let object_id = root.id();
        if self
            .window_record_for_surface(&object_id)
            .is_some_and(|record| record.shown)
        {
            return;
        }
        let Some(window_id) = self.surface_id(&root) else {
            return;
        };
        self.set_window_pinned(window_id, Some(window), true, false);
        let geometry = self.window_geometry_target(window);
        let Some(output) = self
            .output_for_geometry(geometry)
            .or_else(|| self.first_window_output())
        else {
            return;
        };
        let (output_id, output_geometry) = (output.id, output.logical_geometry);
        if let Some(record) = self.ensure_window_record_for_surface(&object_id) {
            record.pending_auxiliary_toplevel_placement = None;
            if record.pending_client_sized_placement.is_none() {
                record.restored_position = true;
                record.pending_client_sized_placement = Some(PendingClientSizedPlacement {
                    requested_location: output_geometry.loc,
                    output_id,
                    position: Some((1.0, 1.0)),
                    margin: super::window_rules::PIP_MARGIN,
                });
            }
        }
    }

    pub(super) fn restore_xdg_window_placement(
        &mut self,
        window: &Window,
    ) -> Option<(RestoredWindowPlacement, Rectangle<i32, Logical>)> {
        if self.window_on_phone(window) {
            return None;
        }
        if self.window_is_layout_managed(window) {
            return None;
        }
        let toplevel = window.toplevel()?;
        let root = toplevel.wl_surface();
        let object_id = root.id();
        if self
            .window_record_for_surface(&object_id)
            .is_some_and(|record| record.restored_position)
        {
            return None;
        }
        let (identity, has_parent, initial_configure_sent) = with_states(root, |states| {
            let Some(attributes) = states.data_map.get::<XdgToplevelSurfaceData>() else {
                return (None, false, false);
            };
            let attributes = attributes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                attributes
                    .app_id
                    .as_deref()
                    .and_then(WindowIdentity::wayland),
                attributes.parent.is_some(),
                attributes.initial_configure_sent,
            )
        });
        let identity = identity?;
        if super::super::welcome::centers_on_open(
            identity.app_id(),
            self.window_layout_manages_geometry(),
            has_parent,
        ) {
            // Welcome always starts centered in stacking mode, even if its
            // previous window was moved or maximized. Wait for client size.
            return None;
        }
        let fallback_output = self.fallback_output_geometry()?;
        let mut restored = self.restored_placement_for_identity(&identity, fallback_output)?;
        let client_state = WindowPlacementState {
            maximized: toplevel_has_state(toplevel, xdg_toplevel::State::Maximized),
            fullscreen: toplevel_has_state(toplevel, xdg_toplevel::State::Fullscreen),
        };
        // Picture-in-Picture players restore only their last position and
        // always keep the new video's aspect-ratio size.
        let saved_state = if self.window_is_picture_in_picture(window) {
            WindowPlacementState::default()
        } else {
            restored.state
        };
        let policy = initial_xdg_placement_policy(
            has_parent,
            self.window_has_same_identity_sibling(window, &identity),
            initial_configure_sent,
            self.window_record_for_surface(&object_id)
                .is_some_and(|record| record.client_geometry_state_requested),
            client_state,
            saved_state,
        );
        if policy == InitialXdgPlacementPolicy::SkipSaved {
            return None;
        }

        let (output_id, output_geometry) = self
            .output_for_geometry(restored.geometry)
            .map(|output| (output.id, output.logical_geometry))
            .or_else(|| {
                self.first_window_output()
                    .map(|output| (output.id, output.logical_geometry))
            })?;
        restored.geometry = clamp_window_geometry(restored.geometry, output_geometry);

        if policy == InitialXdgPlacementPolicy::ClientSized {
            // A zero-sized initial XDG configure is an explicit instruction
            // for the client to choose its own dimensions. Keep only Denial's
            // output/location intent until the first committed client
            // geometry exists; injecting the saved application size here
            // stretches independent auxiliary toplevels to the main window.
            toplevel.with_pending_state(|pending| pending.size = None);
            self.space.relocate_element(window, restored.geometry.loc);
            self.update_window_output_membership(window);
            let record = self.ensure_window_record_for_surface(&object_id)?;
            record.pending_client_sized_placement = Some(PendingClientSizedPlacement {
                requested_location: restored.geometry.loc,
                output_id,
                position: None,
                margin: 0,
            });
            record.restored_position = true;
            info!(
                backend = ?identity.backend(),
                app_id = identity.app_id(),
                x = restored.geometry.loc.x,
                y = restored.geometry.loc.y,
                saved_width = restored.geometry.size.w,
                saved_height = restored.geometry.size.h,
                "restored saved window location; client chooses initial size"
            );
            return None;
        }

        let (minimum, maximum) = with_states(root, |states| {
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let current = cached.current();
            (current.min_size, current.max_size)
        });
        restored.geometry.size = Size::from((
            constrain_dimension(restored.geometry.size.w, minimum.w, maximum.w),
            constrain_dimension(restored.geometry.size.h, minimum.h, maximum.h),
        ));
        restored.geometry = clamp_window_geometry(restored.geometry, output_geometry);
        let target = self.apply_restored_window_state(window, restored.geometry, restored.state);
        let size = super::app_scale::client_size(toplevel.wl_surface(), target.size);
        toplevel.with_pending_state(|pending| pending.size = Some(size));
        let authority = if restored.state.maximized || restored.state.fullscreen {
            WindowGeometryAuthority::Shell
        } else {
            WindowGeometryAuthority::Pending
        };
        self.set_window_geometry_target_with_authority(window, target, authority);
        self.ensure_window_record_for_surface(&object_id)?
            .restored_position = true;
        info!(
            backend = ?identity.backend(),
            app_id = identity.app_id(),
            x = target.loc.x,
            y = target.loc.y,
            width = target.size.w,
            height = target.size.h,
            maximized = restored.state.maximized,
            fullscreen = restored.state.fullscreen,
            "restored saved window placement"
        );
        Some((restored, target))
    }

    pub(super) fn defer_client_sized_window_placement(&mut self, window: &Window) -> bool {
        let Some(root) = self.window_root_surface(window) else {
            return false;
        };
        let geometry = self.window_geometry_target(window);
        let Some(output_id) = self
            .output_for_geometry(geometry)
            .map(|output| output.id)
            .or_else(|| self.first_window_output().map(|output| output.id))
        else {
            return false;
        };
        let object_id = root.id();
        let Some(record) = self.ensure_window_record_for_surface(&object_id) else {
            return false;
        };
        record.geometry_intent = None;
        record.pending_client_sized_placement = Some(PendingClientSizedPlacement {
            requested_location: geometry.loc,
            output_id,
            position: None,
            margin: 0,
        });
        true
    }

    pub(super) fn reconcile_client_sized_window_placement(
        &mut self,
        window: &Window,
    ) -> Option<Rectangle<i32, Logical>> {
        let root = self.window_root_surface(window)?;
        let object_id = root.id();
        let pending = self
            .window_record_for_surface(&object_id)?
            .pending_client_sized_placement?;
        let committed = window.geometry();
        if committed.size.w <= 0 || committed.size.h <= 0 {
            return None;
        }
        let output = self
            .outputs
            .iter()
            .find(|output| output.id == pending.output_id);
        let output_geometry = output
            .map(|output| output.logical_geometry)
            .or_else(|| self.fallback_output_geometry())?;
        let target = clamp_window_geometry(
            Rectangle::new(pending.requested_location, committed.size),
            output_geometry,
        );
        let target = pending.position.map_or(target, |position| {
            let area =
                self.maximize_work_area(output.map(|output| &output.output), output_geometry);
            let area = super::window_rules::inset_area(area, pending.margin);
            clamp_window_geometry(
                super::window_rules::aligned(committed.size, area, position),
                output_geometry,
            )
        });
        self.space.relocate_element(window, target.loc);
        self.update_window_output_membership(window);
        if self.window_is_pinned(window) {
            self.raise_window(window, false);
        }
        self.window_record_for_surface_mut(&object_id)?
            .pending_client_sized_placement = None;
        info!(
            x = target.loc.x,
            y = target.loc.y,
            width = target.size.w,
            height = target.size.h,
            "placed client-sized Wayland window"
        );
        Some(target)
    }

    /// Places a floating same-app toplevel at the pointer captured when it was
    /// created. Proper xdg_popup and parented xdg_toplevel surfaces retain
    /// their protocol placement, while regular tiled windows retain layout
    /// ownership.
    pub(super) fn reconcile_initial_auxiliary_toplevel_placement(
        &mut self,
        window: &Window,
    ) -> Option<Rectangle<i32, Logical>> {
        let root = self.window_root_surface(window)?;
        let object_id = root.id();
        let pending = self
            .window_record_for_surface(&object_id)?
            .pending_auxiliary_toplevel_placement?;
        let committed = window.geometry();
        if committed.size.w <= 0 || committed.size.h <= 0 {
            return None;
        }

        let has_same_app_sibling = self
            .window_identity(window)
            .is_some_and(|identity| self.window_has_same_identity_sibling(window, &identity));
        let center_welcome = self.window_identity(window).is_some_and(|identity| {
            super::super::welcome::centers_on_open(
                identity.app_id(),
                self.window_layout_manages_geometry(),
                self.window_has_transient_parent(window),
            )
        });
        let center_welcome = center_welcome && !self.window_on_phone(window);
        // Denial's own dialogs float pinned in every layout.
        let center_welcome = center_welcome || super::own_dialogs::from_dialog(&root);
        let should_place = center_welcome
            || should_place_auxiliary_toplevel_at_pointer(
                self.window_has_transient_parent(window),
                has_same_app_sibling,
                self.window_is_layout_managed(window),
            );
        self.window_record_for_surface_mut(&object_id)?
            .pending_auxiliary_toplevel_placement = None;
        if !should_place {
            return None;
        }

        let output_geometry = self
            .outputs
            .iter()
            .find(|output| output.id == pending.output_id)
            .map(|output| output.logical_geometry)
            .or_else(|| self.fallback_output_geometry())?;
        let target = if center_welcome {
            centered_transient_geometry(committed.size, output_geometry, output_geometry)
        } else {
            clamp_window_geometry(
                Rectangle::new(pending.pointer_location, committed.size),
                output_geometry,
            )
        };
        self.space.relocate_element(window, target.loc);
        self.update_window_output_membership(window);
        info!(
            x = target.loc.x,
            y = target.loc.y,
            width = target.size.w,
            height = target.size.h,
            center_welcome,
            "placed initial floating Wayland toplevel"
        );
        Some(target)
    }

    pub(super) fn remember_window_geometry(
        &mut self,
        window: &Window,
        geometry: Rectangle<i32, Logical>,
    ) {
        if self.window_has_transient_parent(window) {
            return;
        }
        let Some(identity) = self.window_identity(window) else {
            return;
        };
        let state = self.window_placement_state(window);
        let Some(output) = self.output_for_geometry(geometry) else {
            return;
        };
        let connector = output.connector.clone();
        let output_geometry = output.logical_geometry;
        if let Err(error) = self.window_placements.remember(
            identity.clone(),
            &connector,
            output_geometry,
            geometry,
            state,
        ) {
            warn!(
                %error,
                backend = ?identity.backend(),
                app_id = identity.app_id(),
                "could not persist window placement"
            );
        }
    }

    pub(super) fn remember_window_placement(&mut self, window: &Window) {
        let geometry = self
            .window_root_surface(window)
            .and_then(|root| {
                let record = self.window_record_for_surface(&root.id())?;
                if let Some(geometry) = record.layout_restore_geometry {
                    return Some(geometry);
                }
                if let Some(geometry) = record
                    .shell_presentation
                    .map(ShellWindowPresentation::normal_geometry)
                {
                    return Some(geometry);
                }
                record.restore_geometry
            })
            .unwrap_or_else(|| self.window_geometry_target(window));
        self.remember_window_geometry(window, geometry);
    }

    pub(crate) fn window_geometry_target(&self, window: &Window) -> Rectangle<i32, Logical> {
        self.window_root_surface(window)
            .and_then(|surface| {
                self.window_record_for_surface(&surface.id())?
                    .geometry_intent
                    .map(|intent| intent.target)
            })
            .or_else(|| self.space.element_geometry(window))
            .unwrap_or_else(|| window.bbox())
    }

    pub(super) fn update_window_output_membership(&mut self, window: &Window) {
        {
            let location = self
                .space
                .element_location(window)
                .unwrap_or_else(|| self.window_geometry_target(window).loc);
            super::window_outputs::refresh_window_outputs(
                window,
                location,
                self.outputs
                    .iter()
                    .map(|entry| (&entry.output, entry.logical_geometry)),
            );
        }
        let output_index = self.output_index_for_geometry(self.window_geometry_target(window));
        let output = output_index.map(|index| self.outputs[index].id);
        let toplevel_bounds = output_index.map(|index| {
            let output = &self.outputs[index];
            {
                if let Some(mobile) = self.mobile_window_geometry(window) {
                    return mobile.size;
                }
                let work_area =
                    self.maximize_work_area(Some(&output.output), output.logical_geometry);
                super::window_management::shell_content_geometry(work_area, self.frame_for(window))
                    .size
            }
        });
        let output_scale = output_index
            .map(|index| {
                self.outputs[index]
                    .output
                    .current_scale()
                    .fractional_scale()
            })
            .unwrap_or(1.0);
        // The output's transform, so a client can draw its buffers already
        // turned for the panel (Android's transform hint, through Droidloom):
        // such a buffer then goes on a plane without rotation.
        let output_transform = output_index
            .map(|index| self.outputs[index].output.current_transform())
            .unwrap_or(smithay::utils::Transform::Normal);
        window.with_surfaces(|surface, states| {
            let preferred_scale = Self::client_preferred_scale(surface, output_scale);
            with_fractional_scale(states, |fractional_scale| {
                fractional_scale.set_preferred_scale(preferred_scale);
            });
            smithay::wayland::compositor::send_surface_state(
                surface,
                states,
                preferred_scale.ceil() as i32,
                output_transform,
            );
        });
        if let Some(toplevel) = window.toplevel() {
            // XDG deliberately permits a size-less initial configure so a
            // client can choose its own dimensions. Publish the standard
            // maximum useful bounds at the same time; this lets clients make
            // that decision before attaching their first buffer without any
            // compositor-specific protocol or shell-geometry guesswork.
            let bounds = toplevel_bounds
                .map(|bounds| super::app_scale::client_bounds(toplevel.wl_surface(), bounds));
            toplevel.with_pending_state(|pending| pending.bounds = bounds);
        }
        let mut output_changed = false;
        if let Some(root_surface) = self.window_root_surface(window) {
            if let Some(window_id) = self.surface_id(&root_surface) {
                self.surfaces.set_input_root_id(root_surface.id(), window_id);
            } else {
                self.surfaces.remove_input_root_id(&root_surface.id());
            }
            output_changed = self
                .output_window_membership
                .update(root_surface.id(), window.clone(), output);
            self.send_window_system_insets(&root_surface);
        }
        if output_changed {
            self.refresh_color_feedback();
        }
    }

    pub(super) fn remove_window_output_membership(&mut self, surface: &WlSurface) {
        use smithay::desktop::space::SpaceElement;
        self.surfaces.remove_input_root_id(&surface.id());
        if let Some(window) = self.output_window_membership.remove(&surface.id()) {
            for entry in &self.outputs {
                window.output_leave(&entry.output);
            }
        }
    }

    pub(super) fn rebuild_window_output_membership(&mut self) {
        {
            self.surfaces.clear_input_root_ids();
            self.output_window_membership.clear();
        }
        let mut windows = std::mem::take(&mut self.window_membership_scratch);
        windows.clear();
        windows.extend(self.space.elements().cloned());
        for window in &windows {
            self.update_window_output_membership(window);
        }
        self.update_cursor_output_membership();
        self.window_membership_scratch = windows;
    }

    pub(crate) fn set_window_geometry_target(
        &mut self,
        window: &Window,
        target: Rectangle<i32, Logical>,
    ) {
        self.set_window_geometry_target_with_authority(
            window,
            target,
            WindowGeometryAuthority::Pending,
        );
    }

    pub(super) fn set_window_geometry_target_with_authority(
        &mut self,
        window: &Window,
        target: Rectangle<i32, Logical>,
        authority: WindowGeometryAuthority,
    ) {
        let Some(root_surface) = self.window_root_surface(window) else {
            return;
        };
        if let Some(record) = self.ensure_window_record_for_surface(&root_surface.id()) {
            record.vertical_restore_geometry = None;
        }
        let previous_intent = self
            .window_record_for_surface(&root_surface.id())
            .and_then(|record| record.geometry_intent);
        let intent = WindowGeometryIntent::for_contract(target, authority, previous_intent);
        let contract_changed = previous_intent
            .is_none_or(|previous| previous.target != target || previous.authority != authority);
        if let Some(managed) = ManagedWindow::new(window) {
            managed.prepare_geometry_target(target, contract_changed);
        }
        // Space stores an element's *global geometry location*, not its
        // wl_surface render origin.  Window::geometry().loc is only the local
        // offset of the client geometry inside that surface (CSD shadows and
        // X11 frame extents commonly make it non-zero).  Applying that offset
        // here a second time makes the published geometry and native hitboxes
        // diverge, and feeds the offset back into every configure/commit cycle.
        self.space.relocate_element(window, target.loc);
        let Some(record) = self.ensure_window_record_for_surface(&root_surface.id()) else {
            return;
        };
        if authority.persistent() {
            // A fullscreen, maximize, layout or shell target supersedes the
            // initial client-sized placement. Its first buffer can still have
            // the old size; do not publish that size as a later live placement.
            record.pending_client_sized_placement = None;
            record.pending_auxiliary_toplevel_placement = None;
        }
        if window.geometry().size == target.size && !authority.persistent() {
            // A move needs no client acknowledgement.  Reading the geometry
            // back from Space is already authoritative and avoids retaining a
            // stale target indefinitely when the client has no reason to
            // commit another buffer.
            record.geometry_intent = None;
        } else {
            record.geometry_intent = Some(intent);
        }
        self.update_window_output_membership(window);
        self.refresh_image_copy_constraints_if_changed();
    }

    pub(super) fn set_window_geometry_target_preserving_authority(
        &mut self,
        window: &Window,
        target: Rectangle<i32, Logical>,
    ) {
        let authority = self
            .window_root_surface(window)
            .and_then(|surface| self.window_record_for_surface(&surface.id()))
            .and_then(|record| record.geometry_intent)
            .map_or(WindowGeometryAuthority::Pending, |intent| intent.authority);
        self.set_window_geometry_target_with_authority(window, target, authority);
    }

    /// Reissues the existing geometry contract without changing its owner.
    /// Client configure requests use this while layout or shell policy owns
    /// the rectangle, so an acknowledgement cannot silently downgrade it to a
    /// one-shot pending target.
    #[cfg(feature = "xwayland")]
    pub(super) fn reassert_window_geometry_target(&mut self, window: &Window) {
        let Some(root_surface) = self.window_root_surface(window) else {
            return;
        };
        let surface_id = root_surface.id();
        let Some(intent) = self
            .window_record_for_surface_mut(&surface_id)
            .and_then(|record| record.geometry_intent.as_mut())
        else {
            return;
        };
        let target = intent.target;
        let authority = intent.authority;
        match intent.claim_reassertion() {
            WindowGeometryReassertionAction::Send => {
                if let Some(managed) = ManagedWindow::new(window) {
                    managed.prepare_geometry_target(target, true);
                }
            }
            WindowGeometryReassertionAction::ReportSuppressed => {
                warn!(
                    ?surface_id,
                    ?authority,
                    target_width = target.size.w,
                    target_height = target.size.h,
                    "suppressed repeated window geometry reassertion to prevent a configure loop"
                );
            }
            WindowGeometryReassertionAction::Suppress => {}
        }
        self.space.relocate_element(window, target.loc);
        self.update_window_output_membership(window);
        self.refresh_image_copy_constraints_if_changed();
    }

    pub(crate) fn prepare_window_interactive_resize(
        &self,
        window: &Window,
        size: Size<i32, Logical>,
        finished: bool,
    ) {
        if let Some(managed) = ManagedWindow::new(window) {
            managed.prepare_interactive_resize(size, finished);
        }
    }

    pub(crate) fn update_window_layout_preview(
        &mut self,
        window: &Window,
        size: Size<i32, Logical>,
    ) {
        let Some(root_surface) = self.window_root_surface(window) else {
            return;
        };
        let Some(record) = self.ensure_window_record_for_surface(&root_surface.id()) else {
            return;
        };
        if record.layout_preview_size.replace(size) == Some(size) {
            return;
        }

        let mut target = self.window_geometry_target(window);
        target.size = size;
        if let Some(managed) = ManagedWindow::new(window) {
            managed.prepare_layout_preview(target, false);
        }
    }

    pub(crate) fn finish_window_layout_preview(&mut self, window: &Window) {
        let Some(root_surface) = self.window_root_surface(window) else {
            return;
        };
        if self
            .window_record_for_surface_mut(&root_surface.id())
            .and_then(|record| record.layout_preview_size.take())
            .is_none()
        {
            return;
        }

        let target = self.window_geometry_target(window);
        if let Some(managed) = ManagedWindow::new(window) {
            managed.prepare_layout_preview(target, true);
        }
    }

    pub(crate) fn window_accepts_interactive_resize_updates(&self, window: &Window) -> bool {
        ManagedWindow::new(window)
            .is_some_and(|managed| managed.accepts_interactive_resize_updates())
    }

    pub(crate) fn window_accepts_grab_updates(&self, window: &Window) -> bool {
        ManagedWindow::new(window).is_some_and(|managed| {
            let facts = managed.facts();
            !facts.override_redirect
                && !facts.client_state.fullscreen
                && !facts.client_state.maximized
        })
    }

    pub(super) fn set_window_geometry_target_policy(
        &mut self,
        window: &Window,
        target: Rectangle<i32, Logical>,
        exact: bool,
    ) {
        let authority = if exact {
            WindowGeometryAuthority::Exact
        } else {
            self.window_root_surface(window)
                .and_then(|surface| self.window_record_for_surface(&surface.id()))
                .and_then(|record| record.geometry_intent)
                .filter(|intent| intent.target == target && intent.authority.persistent())
                .map_or(WindowGeometryAuthority::Pending, |intent| intent.authority)
        };
        self.set_window_geometry_target_with_authority(window, target, authority);
    }

    pub(super) fn clear_window_geometry_intent(&mut self, window: &Window) {
        if let Some(root_surface) = self.window_root_surface(window) {
            if let Some(record) = self.window_record_for_surface_mut(&root_surface.id()) {
                record.geometry_intent = None;
            }
        }
    }

    pub(super) fn reconcile_committed_window_geometry(&mut self, window: &Window) {
        let Some(root_surface) = self.window_root_surface(window) else {
            return;
        };
        let surface_id = root_surface.id();
        let Some(intent) = self
            .window_record_for_surface(&surface_id)
            .and_then(|record| record.geometry_intent)
        else {
            return;
        };
        let target = intent.target;
        let authority = intent.authority;
        let committed = window.geometry();
        // `target.loc` and Space's element location use the same global
        // geometry coordinate system.  `committed.loc` remains surface-local
        // and must affect rendering only (Space subtracts it internally).
        self.space.relocate_element(window, target.loc);
        let preview_size = self
            .window_record_for_surface(&surface_id)
            .and_then(|record| record.layout_preview_size);
        if committed_size_requires_reassertion(target.size, preview_size, committed.size)
            && !ManagedWindow::new(window)
                .is_some_and(|managed| managed.geometry_configure_in_flight())
        {
            let action = self
                .window_record_for_surface_mut(&surface_id)
                .and_then(|record| record.geometry_intent.as_mut())
                .map(WindowGeometryIntent::claim_reassertion)
                .unwrap_or(WindowGeometryReassertionAction::Suppress);
            match action {
                WindowGeometryReassertionAction::Send => {
                    if let Some(managed) = ManagedWindow::new(window) {
                        managed.reassert_geometry_target(target, authority.exact());
                    }
                }
                WindowGeometryReassertionAction::ReportSuppressed => {
                    warn!(
                        ?surface_id,
                        ?authority,
                        committed_width = committed.size.w,
                        committed_height = committed.size.h,
                        target_width = target.size.w,
                        target_height = target.size.h,
                        "suppressed repeated window geometry reassertion to prevent a configure/commit loop"
                    );
                }
                WindowGeometryReassertionAction::Suppress => {}
            }
        }
        if !intent.retained_after_commit(committed.size) {
            if let Some(record) = self.window_record_for_surface_mut(&surface_id) {
                record.geometry_intent = None;
            }
        }
    }

    /// The workspace a placement reports. A window placed before it is first
    /// published (a restored location, a window placed beside its app's
    /// other window) or moving onto another output joins that output's visible
    /// workspace immediately, matching `reconcile_workspace_assignment`.
    fn placement_workspace(&self, window_id: u64, output: OutputId) -> i64 {
        i64::from(
            self.workspace_location(window_id)
                .filter(|location| location.output == output)
                .map_or_else(
                    || self.active_workspace(output),
                    |location| location.workspace,
                ),
        )
    }

    pub(super) fn window_placement(
        &self,
        window: &Window,
        geometry: Rectangle<i32, Logical>,
        monitor_geometry: Rectangle<i32, Logical>,
        phase: WindowPlacementPhase,
        change: WindowPlacementChange,
    ) -> Option<WindowPlacement> {
        let root_surface = self.window_root_surface(window)?;
        let window_id = self.surface_id(&root_surface)?;
        let layout_space = self.managed_layout_space(window);
        let output = layout_space.map(|space| space.output).or_else(|| {
            self.output_for_geometry(monitor_geometry)
                .map(|entry| entry.id)
        })?;
        let monitor_id = i64::try_from(output.0).ok()?;
        Some(WindowPlacement {
            window_id,
            monitor_id,
            workspace_id: layout_space.map_or_else(
                || self.placement_workspace(window_id, output),
                |space| i64::from(space.workspace),
            ),
            phase,
            change,
            geometry: WindowGeometry {
                x: f64::from(geometry.loc.x) - self.atlas_origin.x,
                y: f64::from(geometry.loc.y) - self.atlas_origin.y,
                width: f64::from(geometry.size.w),
                height: f64::from(geometry.size.h),
            },
        })
    }

    pub(crate) fn replay_window_focus_event(&self) -> Option<PendingWindowEvent> {
        // Geometry, workspace ownership, minimize, maximize, and fullscreen
        // are already authoritative fields in the replacement generation's
        // first WindowSnapshot. Replaying their historical transitions after
        // that snapshot would make Dart reduce newer state a second time.
        // Keyboard focus is the only desktop window state absent from the
        // snapshot, so replay only that event after Flutter is ready.
        let focused_window_id = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .as_ref()
            .and_then(|focus| focus.wl_surface())
            .and_then(|surface| self.owning_toplevel_surface(&surface))
            .filter(|surface| !self.surface_is_minimized(&surface.id()))
            .as_ref()
            .and_then(|surface| self.surface_id(surface));
        focused_window_id.map(PendingWindowEvent::Activated)
    }

    pub(super) fn allocate_surface_id(&mut self) -> u64 {
        let maximum = i64::MAX as u64;
        let mut surface_id = self.next_surface_id.clamp(1, maximum);
        let first_candidate = surface_id;
        while self.surfaces_by_id.contains_key(&surface_id)
            || self.local_windows.contains(surface_id)
            || self.widgets.has_widget_id(surface_id)
        {
            surface_id = if surface_id == maximum {
                1
            } else {
                surface_id + 1
            };
            assert_ne!(
                surface_id, first_candidate,
                "exhausted positive Flutter texture identifiers"
            );
        }
        self.next_surface_id = if surface_id == maximum {
            1
        } else {
            surface_id + 1
        };
        surface_id
    }

    pub(super) fn register_surface(&mut self, surface: &WlSurface) -> u64 {
        if let Some(surface_id) = self.surfaces.stable_id(&surface.id()) {
            return surface_id;
        }
        let surface_id = self.allocate_surface_id();
        self.surfaces.set_stable_id(surface.id(), surface_id);
        self.surfaces_by_id.insert(surface_id, surface.clone());
        surface_id
    }

    pub(super) fn create_local_flutter_window(
        &mut self,
        app_id: String,
        title: String,
        mut geometry: WindowGeometry,
    ) -> Result<u64, LocalWindowError> {
        // Dart speaks in atlas-relative logical coordinates, while native
        // window state follows Space and remains global across topology moves.
        geometry.x += self.atlas_origin.x;
        geometry.y += self.atlas_origin.y;
        let surfaces_by_id = &self.surfaces_by_id;
        let window_id = self.local_windows.create(app_id, title, geometry, |id| {
            surfaces_by_id.contains_key(&id)
        })?;
        self.window_registry.ensure(WindowId::new(window_id));
        Ok(window_id)
    }

    pub(super) fn focused_local_flutter_window(&self) -> Option<u64> {
        self.local_windows.focused()
    }

    pub(crate) fn is_local_flutter_window(&self, window_id: u64) -> bool {
        self.local_windows.contains(window_id)
    }

    pub(super) fn focus_local_flutter_window(&mut self, window_id: u64) -> bool {
        self.local_windows.focus(window_id)
    }

    pub(super) fn clear_local_flutter_focus(&mut self) {
        self.local_windows.clear_focus();
    }

    pub(super) fn configure_local_flutter_window(
        &mut self,
        window_id: u64,
        mut geometry: WindowGeometry,
    ) -> bool {
        geometry.x += self.atlas_origin.x;
        geometry.y += self.atlas_origin.y;
        if let Some(record) = self.window_record_mut(window_id) {
            record.vertical_restore_geometry = None;
        }
        self.local_windows.configure(window_id, geometry)
    }

    pub(super) fn local_flutter_window_geometry(&self, window_id: u64) -> Option<WindowGeometry> {
        self.local_windows
            .get(window_id)
            .map(|window| window.geometry)
    }

    pub(crate) fn set_local_flutter_window_global_geometry(
        &mut self,
        window_id: u64,
        geometry: WindowGeometry,
    ) -> bool {
        if let Some(record) = self.window_record_mut(window_id) {
            record.vertical_restore_geometry = None;
        }
        self.local_windows.configure(window_id, geometry)
    }

    pub(super) fn local_flutter_window_placement(
        &self,
        window_id: u64,
        phase: WindowPlacementPhase,
        change: WindowPlacementChange,
    ) -> Option<WindowPlacement> {
        let geometry = self.local_windows.get(window_id)?.geometry;
        let global_geometry = Rectangle::<i32, Logical>::new(
            Point::from((
                geometry
                    .x
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
                geometry
                    .y
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
            )),
            Size::from((
                geometry.width.round().clamp(1.0, f64::from(i32::MAX)) as i32,
                geometry.height.round().clamp(1.0, f64::from(i32::MAX)) as i32,
            )),
        );
        let output = self.output_for_geometry(global_geometry)?.id;
        let monitor_id = i64::try_from(output.0).ok()?;
        Some(WindowPlacement {
            window_id,
            monitor_id,
            workspace_id: self.placement_workspace(window_id, output),
            phase,
            change,
            geometry: WindowGeometry {
                x: geometry.x - self.atlas_origin.x,
                y: geometry.y - self.atlas_origin.y,
                width: geometry.width,
                height: geometry.height,
            },
        })
    }

    pub(super) fn remove_local_flutter_window(&mut self, window_id: u64) -> bool {
        self.window_registry.remove(WindowId::new(window_id));
        self.workspace_focus_history
            .retain(|_, focused| *focused != window_id);
        self.local_windows.remove(window_id)
    }

    pub(super) fn set_local_flutter_window_minimized(
        &mut self,
        window_id: u64,
        minimized: bool,
    ) -> bool {
        let record = self.window_registry.ensure(WindowId::new(window_id));
        let changed = record.minimized != minimized;
        record.minimized = minimized;
        if !changed {
            return false;
        }
        if minimized {
            let fallback = self
                .local_flutter_window_geometry(window_id)
                .and_then(|geometry| {
                    let center = Point::<i32, Logical>::from((
                        (geometry.x + geometry.width / 2.0).round() as i32,
                        (geometry.y + geometry.height / 2.0).round() as i32,
                    ));
                    self.outputs
                        .iter()
                        .find(|output| output.logical_geometry.contains(center))
                        .map(|output| output.id)
                })
                .or(self.ticker_output)
                .or_else(|| self.outputs.first().map(|output| output.id));
            if let Some(fallback) = fallback {
                self.mark_window_minimized(window_id, fallback);
            }
        } else {
            self.restore_window_workspace(window_id);
        }
        self.invalidate_idle_inhibition();
        true
    }

    pub(super) fn set_surface_minimized(&mut self, surface: ObjectId, minimized: bool) -> bool {
        let Some(window_id) = self.surfaces.stable_id(&surface) else {
            return false;
        };
        let record = self.window_registry.ensure(WindowId::new(window_id));
        let changed = record.minimized != minimized;
        record.minimized = minimized;
        if changed {
            if minimized {
                let fallback = self
                    .space
                    .elements()
                    .find(|window| {
                        self.window_root_surface(window)
                            .is_some_and(|root| root.id() == surface)
                    })
                    .and_then(|window| {
                        self.output_for_geometry(self.window_geometry_target(window))
                    })
                    .map(|output| output.id)
                    .or(self.ticker_output)
                    .or_else(|| self.outputs.first().map(|output| output.id));
                if let Some(fallback) = fallback {
                    self.mark_window_minimized(window_id, fallback);
                }
            } else {
                self.restore_window_workspace(window_id);
            }
            self.minimized_changed(&surface, minimized);
            self.invalidate_idle_inhibition();
        }
        changed
    }

    pub(super) fn remove_surface_state(
        &mut self,
        surface: &WlSurface,
        remove_identity: bool,
    ) -> bool {
        let object_id = surface.id();
        let removes_toplevel = self.window_for_root_surface(surface).is_some();
        self.remove_window_output_membership(surface);
        self.idle_inhibitors.remove_surface(surface);
        self.orientation_locks.remove_surface(surface);
        self.invalidate_idle_inhibition();
        let stable_id = self.surfaces.stable_id(&object_id);
        let parent_surface = get_parent(surface);
        let layout_changed = self.window_layout.remove(&object_id);
        for record in self.window_registry.values_mut() {
            if record.placed_transient_parent.as_ref() == Some(&object_id) {
                record.placed_transient_parent = None;
                record.placed_transient_parent_geometry = None;
            }
        }
        if matches!(
            &self.cursor_status,
            CursorImageStatus::Surface(cursor_surface) if cursor_surface == surface
        ) {
            self.update_cursor_image(CursorImageStatus::default_named());
        }

        {
            let cached_route_is_stale =
                self.client_input_route_cache.as_ref().is_some_and(|route| {
                    &route.surface == surface
                        || route.layer_root.as_ref() == Some(surface)
                        || (removes_toplevel
                            && self.owning_toplevel_surface(&route.surface).as_ref()
                                == Some(surface))
                });
            let pointer_route_is_stale =
                self.client_pointer_capture.as_ref().is_some_and(|route| {
                    &route.surface == surface
                        || route.layer_root.as_ref() == Some(surface)
                        || (removes_toplevel
                            && self.owning_toplevel_surface(&route.surface).as_ref()
                                == Some(surface))
                });
            let stale_touch_slots = self
                .client_touch_routes
                .iter()
                .filter_map(|(slot, route)| {
                    (&route.surface == surface
                        || route.layer_root.as_ref() == Some(surface)
                        || (removes_toplevel
                            && self.owning_toplevel_surface(&route.surface).as_ref()
                                == Some(surface)))
                    .then_some(*slot)
                })
                .collect::<Vec<_>>();

            self.pending_frame_callback_windows.remove(&object_id);
            self.forget_minimized_window(&object_id);
            self.remove_surface_from_mobile_splits(&object_id);
            self.pending_layer_frame_callback_roots.remove(&object_id);
            self.parked_wallpaper_frame_roots.remove(&object_id);
            self.pending_input_method_frame_callbacks.remove(&object_id);
            self.pending_widget_frame_callback_roots.remove(&object_id);
            self.pending_cursor_frame_callback_roots.remove(&object_id);
            if let Some(stable_id) = stable_id {
                self.pointer_constraint_escape.forget_window(stable_id);
                self.pending_cursor_buffer_surface_ids.remove(&stable_id);
            }

            if cached_route_is_stale {
                self.client_input_route_cache = None;
            }
            if pointer_route_is_stale {
                self.client_pointer_capture = None;
                self.client_pointer_buttons.clear();
                self.client_pointer_presses.clear();
            }
            for slot in stale_touch_slots {
                self.client_touch_routes.remove(&slot);
            }
            if stable_id.is_some_and(|stable_id| {
                self.routed_pointer_target == RoutedPointerTarget::Client(stable_id)
            }) {
                self.set_routed_pointer_target(RoutedPointerTarget::Flutter);
            }
        }

        if let Some(stable_id) = stable_id {
            self.window_registry.remove(WindowId::new(stable_id));
            self.workspace_focus_history
                .retain(|_, focused| *focused != stable_id);
        }

        let detached_shm = if remove_identity {
            // If `wl_surface.destroy` arrived before role teardown, evict any
            // desktop `Window` still referencing this root surface from `Space`
            // atomically with removing its stable identity so it can never be
            // orphaned in `Space`.
            let orphaned_window = self
                .space
                .elements()
                .find(|window| self.window_root_surface(window).as_ref() == Some(surface))
                .cloned();
            if let Some(window) = orphaned_window {
                self.space.unmap_elem(&window);
            }
            let removed = self.surfaces.remove(&object_id);
            if let Some(stable_id) = removed.as_ref().and_then(|record| record.stable_id) {
                let removed_surface = self.surfaces_by_id.remove(&stable_id);
                debug_assert!(
                    removed_surface
                        .as_ref()
                        .is_none_or(|candidate| candidate == surface)
                );
            }
            removed.and_then(|record| record.shm)
        } else {
            self.surfaces.clear_transient(&object_id)
        };
        if let Some(shm) = detached_shm {
            let bytes = shm.tracked_bytes();
            debug_assert!(bytes <= self.shm_snapshot_bytes);
            self.shm_snapshot_bytes = self.shm_snapshot_bytes.saturating_sub(bytes);
        }
        if let Some(parent) = parent_surface {
            self.invalidate_ancestor_fast_rect_hits(&parent);
        }
        if layout_changed {
            // Role-destruction normally removes the window first, but a client
            // disconnect can destroy wl_surface directly. Reflow here as the
            // final safety net so surviving tiles still receive their resize.
            self.arrange_layout_windows();
        }
        layout_changed
    }
}
