//! Per-surface opt-outs and native mobile client geometry.

use super::managed_window::ManagedWindow;
use super::*;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, GlobalDispatch, New};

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
            wayland_scanner::generate_interfaces!("protocol/denial-insets-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocol/denial-insets-v1.xml");
    }
}

use protocol::server::denial_insets_manager_v1::{self, DenialInsetsManagerV1};
use protocol::server::denial_keyboard_inset_v1::{self, DenialKeyboardInsetV1};
use protocol::server::denial_system_insets_v1::{self, DenialSystemInsetsV1};

#[cfg(test)]
#[path = "insets/tests.rs"]
mod tests;

pub(super) fn configure_mobile_toplevel(
    toplevel: &ToplevelSurface,
    size: Size<i32, Logical>,
    fullscreen: bool,
) {
    let size = super::app_scale::client_size(toplevel.wl_surface(), size);
    toplevel.with_pending_state(|pending| {
        pending.size = Some(size);
        if fullscreen {
            pending.states.set(xdg_toplevel::State::Fullscreen);
        } else {
            pending.states.unset(xdg_toplevel::State::Fullscreen);
            pending.fullscreen_output = None;
        }
        pending.states.unset(xdg_toplevel::State::Maximized);
        // Mobile clients fill their assigned rectangle, including dialogs and
        // clients managing their own insets. Leave unrelated state bits alone.
        for edge in [
            xdg_toplevel::State::TiledLeft,
            xdg_toplevel::State::TiledRight,
            xdg_toplevel::State::TiledTop,
            xdg_toplevel::State::TiledBottom,
        ] {
            pending.states.set(edge);
        }
    });
    // Smithay compares with the last sent/acked state and filters unsupported
    // tiled states for legacy clients. Reconciliation must not force a configure.
    toplevel.send_pending_configure();
}

pub(super) fn configure_desktop_toplevel(
    toplevel: &ToplevelSurface,
    size: Size<i32, Logical>,
    state: WindowPlacementState,
) {
    let size = super::app_scale::client_size(toplevel.wl_surface(), size);
    toplevel.with_pending_state(|pending| {
        pending.size = Some(size);
        pending.states.unset(xdg_toplevel::State::Resizing);
        if !state.fullscreen {
            pending.fullscreen_output = None;
        }
        for edge in [
            xdg_toplevel::State::TiledLeft,
            xdg_toplevel::State::TiledRight,
            xdg_toplevel::State::TiledTop,
            xdg_toplevel::State::TiledBottom,
        ] {
            pending.states.unset(edge);
        }
        for (flag, enabled) in [
            (xdg_toplevel::State::Fullscreen, state.fullscreen),
            (xdg_toplevel::State::Maximized, state.maximized),
        ] {
            if enabled {
                pending.states.set(flag);
            } else {
                pending.states.unset(flag);
            }
        }
    });
    toplevel.send_pending_configure();
}

/// Mobile-only windows have no previous desktop placement. Retain the client
/// size where it fits and center it inside the desktop's reserved work area.
fn initial_desktop_geometry(
    size: Size<i32, Logical>,
    bounds: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let size = Size::from((
        size.w.clamp(1, bounds.size.w.max(1)),
        size.h.clamp(1, bounds.size.h.max(1)),
    ));
    topology::centered_transient_geometry(size, bounds, bounds)
}

/// The strip the home pill and its gesture take at the bottom of a phone
/// window: twice the pill's centre line (`gesturePillCentre` in the shell).
pub(super) const MOBILE_HOME_INSET: u32 = 24;

struct SelfManagedInsets;

pub(super) fn self_managed(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        states.data_map.get::<SelfManagedInsets>().is_some()
    })
}

/// Surfaces laid out around the on-screen keyboard instead of being lifted
/// by the shell, the keyboard height the shell last reported, and the phone
/// window resized to the space above it (`osk.resizeApps`).
#[derive(Debug, Default)]
pub(super) struct KeyboardInsets {
    objects: Vec<KeyboardInset>,
    pub(super) height: u32,
    resized: Option<WlSurface>,
}

#[derive(Debug)]
struct KeyboardInset {
    resource: DenialKeyboardInsetV1,
    surface: WlSurface,
    sent: u32,
}

/// Surfaces told how much of them the status bar and home pill cover.
#[derive(Debug, Default)]
pub(super) struct SystemInsets {
    objects: Vec<SystemInset>,
}

#[derive(Debug)]
struct SystemInset {
    resource: DenialSystemInsetsV1,
    surface: WlSurface,
    sent: (u32, u32),
}

pub(super) fn init(display: &DisplayHandle) {
    display.create_global::<RuntimeState, DenialInsetsManagerV1, _>(3, ());
}

impl GlobalDispatch<DenialInsetsManagerV1, ()> for RuntimeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<DenialInsetsManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<DenialInsetsManagerV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialInsetsManagerV1,
        request: denial_insets_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_insets_manager_v1::Request::SetSelfManaged { surface } => {
                if self_managed(&surface) {
                    return;
                }
                if with_renderer_surface_state(&surface, |state| state.buffer().is_some())
                    .unwrap_or(false)
                {
                    resource.post_error(
                        denial_insets_manager_v1::Error::MappedSurface,
                        "declare self-managed insets before attaching the initial buffer",
                    );
                    return;
                }
                with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(|| SelfManagedInsets);
                });
                if let Some(frontend) = state.wayland.as_mut()
                    && let Some(window) = frontend.window_for_root_surface(&surface)
                {
                    frontend.configure_mobile_window(&window);
                }
                state.scene_sync.mark_dirty();
            }
            denial_insets_manager_v1::Request::GetKeyboardInset { id, surface } => {
                let Some(frontend) = state.wayland.as_mut() else {
                    return;
                };
                if frontend.keyboard_inset_surface(&surface) {
                    resource.post_error(
                        denial_insets_manager_v1::Error::KeyboardInsetExists,
                        "the surface already has a keyboard inset object",
                    );
                    return;
                }
                let resource = data_init.init(id, ());
                let height = frontend.keyboard_inset_height(&surface);
                resource.inset(height, 0);
                frontend.keyboard_insets.objects.push(KeyboardInset {
                    resource,
                    surface,
                    sent: height,
                });
                // The shell stops lifting the surface's window.
                state.scene_sync.mark_dirty();
            }
            denial_insets_manager_v1::Request::GetSystemInsets { id, surface } => {
                let Some(frontend) = state.wayland.as_mut() else {
                    return;
                };
                if frontend
                    .system_insets
                    .objects
                    .iter()
                    .any(|object| object.surface == surface)
                {
                    resource.post_error(
                        denial_insets_manager_v1::Error::SystemInsetsExists,
                        "the surface already has a system insets object",
                    );
                    return;
                }
                let resource = data_init.init(id, ());
                let sent = frontend.system_insets_for(&surface);
                resource.insets(sent.0, sent.1);
                frontend.system_insets.objects.push(SystemInset {
                    resource,
                    surface,
                    sent,
                });
            }
            denial_insets_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<DenialKeyboardInsetV1, ()> for RuntimeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &DenialKeyboardInsetV1,
        _request: denial_keyboard_inset_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &DenialKeyboardInsetV1, _: &()) {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend
                .keyboard_insets
                .objects
                .retain(|object| object.resource != *resource);
        }
        state.scene_sync.mark_dirty();
    }
}

impl Dispatch<DenialSystemInsetsV1, ()> for RuntimeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &DenialSystemInsetsV1,
        _request: denial_system_insets_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &DenialSystemInsetsV1, _: &()) {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend
                .system_insets
                .objects
                .retain(|object| object.resource != *resource);
        }
    }
}

impl WaylandFrontend {
    /// The status bar and home pill cover a window only in the mobile
    /// presentation, on the phone, with mobile placement and not full screen.
    /// Desks, the desktop layout and full-screen windows have no shell bars
    /// over them. A surface not mapped yet takes what the phone would give it.
    fn system_insets_for(&self, surface: &WlSurface) -> (u32, u32) {
        if !self.mobile_shell || !self.surface_on_phone(surface) {
            return (0, 0);
        }
        let root = self
            .owning_toplevel_surface(surface)
            .unwrap_or_else(|| surface.clone());
        if self.mobile_fullscreen(&root) || self.surface_in_mobile_split(&root.id()) {
            return (0, 0);
        }
        let window = self.window_for_root_surface(&root);
        if let Some(window) = &window
            && self.mobile_window_geometry(window).is_none()
        {
            return (0, 0);
        }
        let top = self
            .mobile_output(window.as_ref())
            .map_or(status_bar::USUAL_HEIGHT, |output| output.status_inset);
        // A window resized above the keyboard ends where the keyboard
        // starts, so the home pill sits over the keyboard instead.
        let bottom = if self.keyboard_insets.resized.as_ref() == Some(&root) {
            0
        } else {
            MOBILE_HOME_INSET
        };
        (
            super::app_scale::client_length(surface, top.unsigned_abs()),
            super::app_scale::client_length(surface, bottom),
        )
    }

    /// Tell every system insets object whose heights changed.
    pub(super) fn send_system_insets(&mut self) {
        self.send_system_insets_where(|_| true);
    }

    /// Tell the window of `root` when its heights changed: it moved between
    /// the phone and a desk, or mapped.
    pub(super) fn send_window_system_insets(&mut self, root: &WlSurface) {
        self.send_system_insets_where(|surface| surface == root);
    }

    fn send_system_insets_where(&mut self, mut filter: impl FnMut(&WlSurface) -> bool) {
        let insets = self
            .system_insets
            .objects
            .iter()
            .map(|object| filter(&object.surface).then(|| self.system_insets_for(&object.surface)))
            .collect::<Vec<_>>();
        for (object, insets) in self.system_insets.objects.iter_mut().zip(insets) {
            let Some(insets) = insets else {
                continue;
            };
            if object.sent != insets && object.surface.is_alive() {
                object.resource.insets(insets.0, insets.1);
                object.sent = insets;
            }
        }
    }
}

impl WaylandFrontend {
    /// Whether the surface is laid out around the on-screen keyboard, so the
    /// shell must not lift its window.
    pub(super) fn keyboard_inset_surface(&self, surface: &WlSurface) -> bool {
        self.keyboard_insets
            .objects
            .iter()
            .any(|object| object.surface == *surface)
    }

    /// Only mobile app windows reach the bottom of the output, so only the
    /// mobile presentation reports the keyboard over them, and only to
    /// windows on the phone: the keyboard never shows on a desk. The shell
    /// gives the height in logical pixels; the client gets its own.
    fn keyboard_inset_height(&self, surface: &WlSurface) -> u32 {
        if self.mobile_shell && self.surface_on_phone(surface) {
            let height = self
                .mobile_split_keyboard_overlap(surface)
                .unwrap_or(self.keyboard_insets.height);
            super::app_scale::client_length(surface, height)
        } else {
            0
        }
    }

    fn surface_on_phone(&self, surface: &WlSurface) -> bool {
        if !self.phone_with_desk() {
            return true;
        }
        self.owning_toplevel_surface(surface)
            .is_none_or(|root| self.root_on_phone(&root.id()))
    }

    /// Whether any software keyboard (slide-in panel or input deck) is visible.
    pub(super) fn software_keyboard_visible(&self) -> bool {
        self.keyboard_insets.height > 0 || self.input_deck_output.is_some()
    }

    /// The shell's keyboard starts moving to `height` logical pixels over
    /// `duration` milliseconds.
    pub(super) fn set_keyboard_height(&mut self, height: u32, duration: u32) {
        self.keyboard_insets.height = height;
        self.send_keyboard_insets(duration);
        self.refresh_keyboard_resize();
    }

    /// Whether the shell should leave the window of root `surface` in place
    /// when the keyboard shows: with `osk.resizeApps` the compositor resizes
    /// it above the keyboard instead. Clients laid out around the keyboard
    /// themselves (denial-insets-v1) keep doing so, and a full-screen window
    /// keeps its size, as on Android, so the shell lifts it as before.
    pub(super) fn resizes_above_keyboard(&self, surface: &WlSurface) -> bool {
        self.settings.resize_apps_above_keyboard()
            && self.mobile_shell
            && !self.keyboard_inset_surface(surface)
            && !self.mobile_fullscreen(surface)
            && self.surface_on_phone(surface)
    }

    /// The phone window the on-screen keyboard types into, when
    /// `osk.resizeApps` resizes it to the space above the keyboard.
    fn keyboard_resize_target(&self) -> Option<WlSurface> {
        if self.keyboard_insets.height == 0 {
            return None;
        }
        // The shell taking the keyboard focus (the shade, a gesture) leaves
        // the window as it is until another window takes it.
        let root = match self.text_input.focus_surface() {
            Some(surface) => self.owning_toplevel_surface(surface)?,
            None => self.keyboard_insets.resized.clone()?,
        };
        if !self.resizes_above_keyboard(&root) {
            return None;
        }
        let window = self.window_for_root_surface(&root)?;
        self.mobile_window_geometry(&window)?;
        Some(root)
    }

    /// Resize the window the keyboard types into once to the space between
    /// the status bar and where the keyboard settles, and give back the full
    /// height to the window it no longer covers. Called when the keyboard
    /// starts moving, the keyboard focus or the setting changes; never per
    /// animation frame.
    pub(crate) fn refresh_keyboard_resize(&mut self) {
        let target = self.keyboard_resize_target();
        let previous = std::mem::replace(&mut self.keyboard_insets.resized, target.clone());
        let mut roots = previous.into_iter().collect::<Vec<_>>();
        if let Some(target) = target
            && !roots.contains(&target)
        {
            roots.push(target);
        }
        for root in roots {
            if let Some(window) = self.window_for_root_surface(&root) {
                self.configure_mobile_window(&window);
            }
            self.send_window_system_insets(&root);
        }
        if self.mobile_shell {
            self.arrange_mobile_split_groups();
        }
    }

    fn send_keyboard_insets(&mut self, duration: u32) {
        let heights = self
            .keyboard_insets
            .objects
            .iter()
            .map(|object| self.keyboard_inset_height(&object.surface))
            .collect::<Vec<_>>();
        for (object, height) in self.keyboard_insets.objects.iter_mut().zip(heights) {
            if object.sent != height && object.surface.is_alive() {
                object.resource.inset(height, duration);
                object.sent = height;
            }
        }
    }
}

impl WaylandFrontend {
    pub(super) fn set_mobile_presentation(&mut self, mobile: bool) -> bool {
        if self.mobile_shell == mobile {
            return false;
        }
        let windows = self.space.elements().cloned().collect::<Vec<_>>();
        if mobile {
            // Save desktop targets before mobile policy overwrites them. The
            // layout keeps its own normal rectangles for a later return.
            for window in &windows {
                let Some(root) = self.window_root_surface(window) else {
                    continue;
                };
                let target = self.window_geometry_target(window);
                let state = self.window_placement_state(window);
                if let Some(record) = self.ensure_window_record_for_surface(&root.id()) {
                    let intent = record.geometry_intent.unwrap_or_else(|| {
                        WindowGeometryIntent::for_contract(
                            target,
                            WindowGeometryAuthority::Pending,
                            None,
                        )
                    });
                    record.mobile_restore = Some((intent, state));
                }
            }
            self.mobile_shell = true;
            for window in &windows {
                self.configure_mobile_window(window);
            }
        } else {
            // Filter before changing the mode so system UI and unmanaged X11
            // surfaces retain their independent placement policy.
            let windows = windows
                .into_iter()
                .filter(|window| {
                    self.mobile_window_geometry(window).is_some()
                        || self.window_in_mobile_split(window)
                })
                .collect::<Vec<_>>();
            self.clear_mobile_split_groups();
            self.mobile_shell = false;
            // A window keeps its full-screen wish (`mobile_fullscreen`) for
            // the way back: a client that asked once, when it mapped, does not
            // ask again. Only the phone reads it.
            for window in &windows {
                let Some(root) = self.window_root_surface(window) else {
                    continue;
                };
                let saved = self
                    .window_record_for_surface_mut(&root.id())
                    .and_then(|record| record.mobile_restore.take());
                let (mut target, mut authority, mut state) = if let Some((intent, state)) = saved {
                    (intent.target, intent.authority, state)
                } else {
                    let current = self.window_geometry_target(window);
                    let Some(output) = self.output_for_geometry(current) else {
                        continue;
                    };
                    let output_geometry = output.logical_geometry;
                    let bounds = self.maximize_work_area(Some(&output.output), output_geometry);
                    let bounds = shell_content_geometry(bounds, self.frame_for(window));
                    if let Some(saved) = self.saved_desktop_placement(window, output_geometry) {
                        let authority = if saved.state.maximized || saved.state.fullscreen {
                            WindowGeometryAuthority::Shell
                        } else {
                            WindowGeometryAuthority::Pending
                        };
                        (
                            self.apply_restored_window_state(window, saved.geometry, saved.state),
                            authority,
                            saved.state,
                        )
                    } else {
                        (
                            initial_desktop_geometry(current.size, bounds),
                            WindowGeometryAuthority::Pending,
                            WindowPlacementState::default(),
                        )
                    }
                };
                if !self.window_layout.manages_geometry()
                    && !state.fullscreen
                    && let Some(record) = self.window_record_for_surface_mut(&root.id())
                    && record.shell_presentation.is_none()
                    && let Some(normal) = record.layout_restore_geometry.take()
                {
                    target = normal;
                    authority = WindowGeometryAuthority::Pending;
                    state.maximized = false;
                }
                if let Some(toplevel) = window.toplevel() {
                    configure_desktop_toplevel(toplevel, target.size, state);
                }
                self.set_window_geometry_target_with_authority(window, target, authority);
            }
            self.rebuild_window_layout();
        }
        self.send_keyboard_insets(0);
        self.refresh_keyboard_resize();
        self.send_system_insets();
        self.client_input_route_cache = None;
        info!(mobile, "changed native window presentation");
        true
    }

    /// Where the desktop had `window`'s app last, for a window that opened in
    /// the mobile presentation: its size now is the phone's screen, which says
    /// nothing about the desktop.
    fn saved_desktop_placement(
        &self,
        window: &Window,
        output: Rectangle<i32, Logical>,
    ) -> Option<RestoredWindowPlacement> {
        if self.window_layout.manages_geometry() || self.window_has_transient_parent(window) {
            return None;
        }
        let identity = self.window_identity(window)?;
        if self.window_has_same_identity_sibling(window, &identity) {
            return None;
        }
        let mut saved = self.restored_placement_for_identity(&identity, output)?;
        let bounds = self
            .output_for_geometry(saved.geometry)
            .map_or(output, |output| output.logical_geometry);
        saved.geometry = clamp_window_geometry(saved.geometry, bounds);
        Some(saved)
    }

    /// The output `window` fills in the mobile presentation: the one it is
    /// on, or the phone's, which a window not placed yet gets.
    pub(super) fn mobile_output(&self, window: Option<&Window>) -> Option<&WaylandOutput> {
        window
            .and_then(|window| self.output_for_geometry(self.window_geometry_target(window)))
            .or_else(|| self.phone_output())
            .or_else(|| self.fallback_output())
    }

    /// Where the mobile presentation has `window`: below the status bar,
    /// unless it fills the screen or lays itself out around the bar. Output
    /// scaling is applied by the ordinary client configure/viewport and native
    /// texture projection.
    pub(super) fn mobile_window_geometry(
        &self,
        window: &Window,
    ) -> Option<Rectangle<i32, Logical>> {
        if !self.mobile_shell
            || self.window_in_mobile_split(window)
            || ManagedWindow::new(window).is_some_and(|window| window.facts().override_redirect)
        {
            return None;
        }
        let root = self.window_root_surface(window)?;
        let system_ui = window.toplevel().is_some_and(|toplevel| {
            with_states(toplevel.wl_surface(), |states| {
                let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() else {
                    return false;
                };
                let data = data.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                data.app_id
                    .as_deref()
                    .into_iter()
                    .chain(data.title.as_deref())
                    .any(|name| name == "denia-home" || name.starts_with("denia-systemui"))
            })
        });
        if system_ui {
            return None;
        }
        let output = self.mobile_output(Some(window))?;
        // A window on a desk keeps desktop placement.
        if self.output_is_desk(output) {
            return None;
        }
        let mut geometry = output.logical_geometry;
        let top = if self_managed(&root) || self.mobile_fullscreen(&root) {
            0
        } else {
            output.status_inset.min((geometry.size.h - 1).max(0))
        };
        geometry.loc.y += top;
        geometry.size.h -= top;
        if self.keyboard_insets.resized.as_ref() == Some(&root) {
            let height = i32::try_from(self.keyboard_insets.height).unwrap_or(i32::MAX);
            geometry.size.h = geometry.size.h.saturating_sub(height).max(1);
        }
        Some(geometry)
    }

    fn mobile_fullscreen(&self, root: &WlSurface) -> bool {
        self.window_record_for_surface(&root.id())
            .is_some_and(|record| record.mobile_fullscreen)
    }

    /// A phone window's own full-screen request: it fills the output, or
    /// returns below the status bar. Elsewhere (Desktop view, a desk) the
    /// request is only kept for the phone, and the caller applies it.
    pub(super) fn set_mobile_fullscreen(&mut self, window: &Window, fullscreen: bool) -> bool {
        let in_split = self.window_in_mobile_split(window);
        if self.mobile_window_geometry(window).is_none() && !in_split {
            if let Some(record) = self
                .window_root_surface(window)
                .and_then(|root| self.window_record_for_surface_mut(&root.id()))
            {
                record.mobile_fullscreen = fullscreen;
            }
            return false;
        }
        let Some(record) = self
            .window_root_surface(window)
            .and_then(|root| self.ensure_window_record_for_surface(&root.id()))
        else {
            return false;
        };
        record.mobile_fullscreen = fullscreen;
        // Full screen gives back the room it took for the keyboard; leaving
        // it with the keyboard up takes that room.
        self.refresh_keyboard_resize();
        if in_split {
            self.arrange_mobile_split_groups();
        } else {
            self.configure_mobile_window(window);
        }
        self.send_system_insets();
        true
    }

    pub(super) fn configure_mobile_window(&mut self, window: &Window) {
        let Some(target) = self.mobile_window_geometry(window) else {
            return;
        };
        if let Some(toplevel) = window.toplevel() {
            configure_mobile_toplevel(
                toplevel,
                target.size,
                self.mobile_fullscreen(toplevel.wl_surface()),
            );
        }
        // An unchanged geometry target can still need a state-only configure.
        // Avoid rewriting geometry/authority when only XDG state has changed.
        if self.recorded_exact_window_geometry(window) == Some(target) {
            return;
        }
        self.set_window_geometry_target_with_authority(
            window,
            target,
            WindowGeometryAuthority::Exact,
        );
    }

    /// Rescales cached client-space surface state after `apps_scale` changes so
    /// subsurfaces and viewports configured at the previous scale stay aligned
    /// with subsequent window geometry commits.
    pub(super) fn rescale_client_surfaces(
        &mut self,
        client: &Client,
        old_scale: f64,
        new_scale: f64,
    ) {
        let surfaces: Vec<WlSurface> = self
            .surfaces_by_id
            .values()
            .filter(|surface| surface.client().as_ref() == Some(client))
            .cloned()
            .collect();
        for surface in &surfaces {
            super::app_scale::rescale_surface(surface, old_scale, new_scale);
        }
        for surface in &surfaces {
            if is_sync_subsurface(surface) {
                continue;
            }
            let ready = with_states(surface, |states| {
                states.data_map.get::<RendererSurfaceStateUserData>().is_some()
                    && states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .buffer
                        .is_none()
            });
            if ready {
                on_commit_buffer_handler::<RuntimeState>(surface);
            }
        }
        let windows: Vec<Window> = self
            .space
            .elements()
            .filter(|window| {
                self.window_root_surface(window)
                    .and_then(|root| root.client())
                    .as_ref()
                    == Some(client)
            })
            .cloned()
            .collect();
        for window in &windows {
            window.on_commit();
            self.update_window_output_membership(window);
        }
        for entry in &self.outputs {
            entry.output.change_current_state(None, None, None, None);
        }
        self.send_system_insets();
        self.send_keyboard_insets(0);
    }

    /// `apps.scale` enlarges an app only as far as it still fits the phone:
    /// one that cannot get narrow enough would leave a strip of wallpaper
    /// under it, or lose its sides.
    pub(super) fn fit_enlarged_app(&mut self, window: &Window) {
        let Some(root) = self.window_root_surface(window) else {
            return;
        };
        if super::app_scale::factor(&root) <= 1.0 {
            return;
        }
        let Some(geometry) = self.mobile_window_geometry(window) else {
            return;
        };
        let Some((old_scale, new_scale)) = super::app_scale::fit_width(&root, geometry.size.w)
        else {
            return;
        };
        if let Some(client) = root.client() {
            self.rescale_client_surfaces(&client, old_scale, new_scale);
        } else {
            for entry in &self.outputs {
                entry.output.change_current_state(None, None, None, None);
            }
            self.update_window_output_membership(window);
        }
        self.configure_mobile_window(window);
    }

    pub(super) fn mobile_window_inset(&self, window: &Window) -> i32 {
        let Some(geometry) = self.mobile_window_geometry(window) else {
            return 0;
        };
        self.output_for_geometry(geometry).map_or(0, |output| {
            (geometry.loc.y - output.logical_geometry.loc.y).max(0)
        })
    }
}

impl WaylandFrontend {
    /// Project a larger window canvas around the original client buffer. Single
    /// main-surface windows draw the reserved strip inside their TextureLayer;
    /// multi-surface windows leave their clipped layer inputs untouched so
    /// `NativeWindowPlan` composes the content and projects the strip from the
    /// combined top-edge pixels.
    pub(super) fn project_mobile_inset(
        &self,
        window: &Window,
        content: Rectangle<i32, Logical>,
        layers: &mut [SurfaceLayerDescription],
        textures: &mut [ExternalTextureFrame],
    ) -> Rectangle<i32, Logical> {
        let top = self.mobile_window_inset(window);
        if top <= 0 {
            return content;
        }
        let root_id = self
            .window_root_surface(window)
            .and_then(|root| self.surface_id(&root));
        let frame = Rectangle::new(
            (content.loc.x, content.loc.y - top).into(),
            (content.size.w, content.size.h.saturating_add(top)).into(),
        );
        // Clip ordinary children in source geometry, without adding Flutter
        // clip layers. Popups retain their own surface-tree coordinates.
        for layer in layers
            .iter_mut()
            .filter(|layer| layer.popup_root_surface_id == 0)
        {
            clip_layer_to_content(layer, content, Some(layer.surface_id) == root_id);
            if layer.texture_id == 0
                && let Some(texture) = textures
                    .iter_mut()
                    .find(|texture| texture.texture_id == layer.surface_id as i64)
            {
                texture.expects_sample = false;
            }
        }
        let mut painted_main_count = 0usize;
        let mut sole_painted_main = None;
        for (index, layer) in layers.iter().enumerate() {
            if layer.popup_root_surface_id == 0
                && layer.texture_id > 0
                && layer.opacity > 0.0
                && layer.surface_width > 0.0
                && layer.surface_height > 0.0
            {
                painted_main_count += 1;
                if painted_main_count == 1 {
                    sole_painted_main = Some(index);
                }
            }
        }
        if painted_main_count >= 2 {
            // Multiple main surfaces (for example Firefox's transparent GTK3
            // carrier root plus its WebRender subsurface): keep every layer as
            // a crop-only input in `content` so `NativeWindowPlan` composites
            // them and projects the status-bar strip from the visible result.
            return frame;
        }
        let target_index = if let Some(index) = sole_painted_main {
            // If the root was clipped to 0x0 while a single subsurface supplies
            // all visible content, stop sampling the empty root and project the
            // inset directly onto that sole visible subsurface.
            if let Some(root_id) = root_id
                && layers[index].surface_id != root_id
                && let Some(root_layer) = layers
                    .iter_mut()
                    .find(|layer| layer.surface_id == root_id && layer.surface_width <= 0.0)
            {
                root_layer.texture_id = 0;
                if let Some(texture) = textures
                    .iter_mut()
                    .find(|texture| texture.texture_id == root_id as i64)
                {
                    texture.expects_sample = false;
                }
            }
            index
        } else if let Some(root_id) = root_id
            && let Some(root_index) = layers
                .iter()
                .position(|layer| layer.surface_id == root_id && layer.texture_id > 0)
        {
            root_index
        } else {
            return content;
        };
        let scale = self
            .output_for_geometry(self.window_geometry_target(window))
            .map_or(1.0, |output| {
                output.output.current_scale().fractional_scale()
            });
        let width = (f64::from(frame.size.w) * scale).round().max(1.0);
        let height = (f64::from(frame.size.h) * scale).round().max(1.0);
        let sx = width / f64::from(frame.size.w);
        let sy = height / f64::from(frame.size.h);
        let target = &mut layers[target_index];
        let target_id = target.surface_id;
        let target_texture = textures
            .iter_mut()
            .find(|texture| texture.texture_id == target_id as i64);
        // A cropped surface is published in canvas coordinates; this
        // presentation replaces that canvas, so address the buffer directly.
        let source = super::surface_pipeline::canvas_rect_to_buffer(
            target_texture
                .as_ref()
                .and_then(|texture| texture.presentation.as_ref()),
            [
                target.texture_source_x,
                target.texture_source_y,
                target.texture_source_width,
                target.texture_source_height,
            ],
        );
        let dest_x = ((target.surface_x - f64::from(frame.loc.x)) * sx).clamp(0.0, width);
        let dest_y = ((target.surface_y - f64::from(frame.loc.y)) * sy).clamp(0.0, height);
        let dest_w = (target.surface_width * sx).min(width - dest_x).max(0.0);
        let dest_h = (target.surface_height * sy).min(height - dest_y).max(0.0);
        let bg_h = (f64::from(top) * sy).clamp(0.0, height);
        let presentation = denial_flutter_engine::ExternalTexturePresentation {
            struct_size: std::mem::size_of::<denial_flutter_engine::ExternalTexturePresentation>(),
            width,
            height,
            source,
            destination: [dest_x, dest_y, dest_w, dest_h],
            background: [0.0, 0.0, width, bg_h],
            // The engine samples the current app image; black is the empty-source fallback.
            background_argb: 0xff000000,
        };
        if let Some(texture) = target_texture {
            texture.presentation = Some(presentation);
        }
        target.width = width as u32;
        target.height = height as u32;
        target.surface_x = f64::from(frame.loc.x);
        target.surface_y = f64::from(frame.loc.y);
        target.surface_width = f64::from(frame.size.w);
        target.surface_height = f64::from(frame.size.h);
        target.texture_source_x = 0.0;
        target.texture_source_y = 0.0;
        target.texture_source_width = width;
        target.texture_source_height = height;
        frame
    }
}

fn clip_layer_to_content(
    layer: &mut SurfaceLayerDescription,
    content: Rectangle<i32, Logical>,
    root: bool,
) {
    if layer.surface_width <= 0.0 || layer.surface_height <= 0.0 {
        return;
    }
    let orig_right = layer.surface_x + layer.surface_width;
    let orig_bottom = layer.surface_y + layer.surface_height;
    let left = layer.surface_x.max(f64::from(content.loc.x));
    let top = layer.surface_y.max(f64::from(content.loc.y));
    let right = orig_right.min(f64::from(content.loc.x + content.size.w));
    let bottom = orig_bottom.min(f64::from(content.loc.y + content.size.h));
    if left == layer.surface_x
        && top == layer.surface_y
        && right == orig_right
        && bottom == orig_bottom
    {
        return;
    }
    if right <= left || bottom <= top {
        if root {
            // Keep the root texture as the virtual canvas for the strip even
            // when all client content is supplied by subsurfaces.
            layer.surface_width = 0.0;
            layer.surface_height = 0.0;
            layer.texture_source_width = 0.0;
            layer.texture_source_height = 0.0;
        } else {
            // Preserve non-empty protocol geometry and parent identity for
            // descendants, but do not paint or wait to sample this buffer.
            layer.texture_id = 0;
        }
        return;
    }
    let orig_src_right = layer.texture_source_x + layer.texture_source_width;
    let orig_src_bottom = layer.texture_source_y + layer.texture_source_height;
    let sx = layer.texture_source_width / layer.surface_width;
    let sy = layer.texture_source_height / layer.surface_height;
    let new_src_x = if left == layer.surface_x {
        layer.texture_source_x
    } else {
        (layer.texture_source_x + (left - layer.surface_x) * sx).min(orig_src_right)
    };
    let new_src_y = if top == layer.surface_y {
        layer.texture_source_y
    } else {
        (layer.texture_source_y + (top - layer.surface_y) * sy).min(orig_src_bottom)
    };
    let new_surface_w = (right - left).max(0.0);
    let new_surface_h = (bottom - top).max(0.0);
    let max_src_w = (orig_src_right - new_src_x).max(0.0);
    let max_src_h = (orig_src_bottom - new_src_y).max(0.0);
    layer.texture_source_x = new_src_x;
    layer.texture_source_y = new_src_y;
    layer.texture_source_width = if right == orig_right {
        max_src_w
    } else {
        (new_surface_w * sx).min(max_src_w)
    };
    layer.texture_source_height = if bottom == orig_bottom {
        max_src_h
    } else {
        (new_surface_h * sy).min(max_src_h)
    };
    layer.surface_x = left;
    layer.surface_y = top;
    layer.surface_width = new_surface_w;
    layer.surface_height = new_surface_h;
}

#[cfg(test)]
mod inset_clip_tests {
    use super::*;

    #[test]
    fn clip_layer_to_content_preserves_exact_source_bounds_without_ulp_overshoot() {
        // Reproduces 611.0 * (814.0 / 611.0) == 814.0000000000001 in f64 on
        // 1.5x app-scaled surfaces inset below a phone status bar.
        let mut layer = SurfaceLayerDescription {
            surface_id: 1,
            parent_surface_id: 0,
            popup_root_surface_id: 0,
            role: SurfaceRoleDescription::Root,
            texture_id: 1,
            width: 814,
            height: 1744,
            surface_x: 0.0,
            surface_y: 0.0,
            surface_width: 611.0,
            surface_height: 1308.0,
            texture_source_x: 0.0,
            texture_source_y: 0.0,
            texture_source_width: 814.0,
            texture_source_height: 1744.0,
            transform: 0,
            scale_120: 240,
            composition_order: 0,
            opacity: 1.0,
            opaque: true,
            window_geometry: None,
        };
        let content = Rectangle::new((0, 0).into(), (611, 1308).into());
        clip_layer_to_content(&mut layer, content, true);
        assert_eq!(layer.texture_source_width, 814.0);
        assert_eq!(layer.texture_source_height, 1744.0);

        // Clipping one axis must still keep the untouched axis exact and never
        // exceed the original source bounds on the clipped axis.
        let clipped_content = Rectangle::new((0, 0).into(), (610, 1308).into());
        clip_layer_to_content(&mut layer, clipped_content, true);
        assert!(layer.texture_source_x + layer.texture_source_width <= 814.0);
        assert_eq!(layer.texture_source_height, 1744.0);
    }
}
