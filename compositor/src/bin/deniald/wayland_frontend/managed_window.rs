//! The protocol boundary for managed client windows.
//!
//! XDG and Xwayland enter Denial through different protocol callbacks, but
//! they become the same Smithay [`Window`] before shell policy sees them.
//! This adapter is the only place where managed-window policy may interpret
//! backend-specific state. Everything above it consumes [`ManagedWindowFacts`]
//! and invokes backend-neutral operations.

#[cfg(feature = "xwayland")]
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output;
use smithay::utils::{Logical, Rectangle, Serial, Size};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{
    SurfaceCachedState, ToplevelCachedState, ToplevelState, ToplevelSurface, XdgToplevelSurfaceData,
};
#[cfg(feature = "xwayland")]
use smithay::xwayland::xwm::{MwmDecorationsHint, WmWindowType, X11Surface};
#[cfg(feature = "xwayland")]
use tracing::warn;

use super::app_scale::client_size;
use super::{KeyboardFocusTarget, WindowIdentity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResizeConfigureIntent {
    NotNeeded,
    Send,
    Throttled,
}

fn resize_configure_intent(
    pending: Option<&ToplevelState>,
    sent: &ToplevelState,
    committed: Option<&ToplevelState>,
    force: bool,
    configure_in_flight: bool,
) -> ResizeConfigureIntent {
    let pending = pending.unwrap_or(sent);
    if pending == sent {
        return if force {
            if configure_in_flight {
                ResizeConfigureIntent::Throttled
            } else {
                ResizeConfigureIntent::Send
            }
        } else {
            ResizeConfigureIntent::NotNeeded
        };
    }
    let mut sent_with_pending_size = sent.clone();
    sent_with_pending_size.size = pending.size;
    // Match niri: throttle only size-only changes. Activation, constraints and
    // the start/end of interactive resizing must remain immediately deliverable.
    if *pending == sent_with_pending_size
        && committed.is_some_and(|committed| committed.size != sent.size)
    {
        ResizeConfigureIntent::Throttled
    } else {
        ResizeConfigureIntent::Send
    }
}

#[derive(Debug)]
struct ResizeConfigureSnapshot {
    pending: Option<ToplevelState>,
    sent: ToplevelState,
    committed: Option<ToplevelState>,
    sent_serial: Option<Serial>,
    committed_serial: Option<Serial>,
}

impl ResizeConfigureSnapshot {
    fn read(toplevel: &ToplevelSurface) -> Self {
        with_states(toplevel.wl_surface(), |states| {
            let role = states.data_map.get::<XdgToplevelSurfaceData>().unwrap();
            let role = role.lock().unwrap_or_else(|p| p.into_inner());
            let committed = states
                .cached_state
                .get::<ToplevelCachedState>()
                .current()
                .last_acked
                .clone();
            Self {
                pending: role.server_pending.clone(),
                sent: role.current_server_state(),
                committed: committed.as_ref().map(|configure| configure.state.clone()),
                sent_serial: role
                    .pending_configures()
                    .last()
                    .or(role.last_acked.as_ref())
                    .map(|configure| configure.serial),
                committed_serial: committed.map(|configure| configure.serial),
            }
        })
    }

    fn in_flight(&self) -> bool {
        self.sent_serial.is_some_and(|sent| {
            self.committed_serial
                .is_none_or(|committed| committed < sent)
        })
    }
}

fn send_paced_resize_configure(toplevel: &ToplevelSurface, force: bool) {
    if !toplevel.wl_surface().is_alive() || !toplevel.is_initial_configure_sent() {
        return;
    }
    let snapshot = ResizeConfigureSnapshot::read(toplevel);
    let intent = resize_configure_intent(
        snapshot.pending.as_ref(),
        &snapshot.sent,
        snapshot.committed.as_ref(),
        force,
        snapshot.in_flight(),
    );
    if intent == ResizeConfigureIntent::Send {
        toplevel.send_configure();
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ClientWindowState {
    pub(super) fullscreen: bool,
    pub(super) maximized: bool,
    pub(super) resizing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ManagedWindowFacts {
    pub(super) client_state: ClientWindowState,
    pub(super) server_side_decorated: bool,
    /// The client draws its own title bar; the shell's frame leaves its
    /// title bar out.
    pub(super) client_title_bar: bool,
    pub(super) auxiliary: bool,
    pub(super) override_redirect: bool,
    pub(super) minimum_size: Size<i32, Logical>,
    pub(super) maximum_size: Size<i32, Logical>,
    pub(super) x11: bool,
    pub(super) protocol_window_id: Option<u32>,
    pub(super) transient_parent_id: Option<u32>,
    pub(super) opacity: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ClientStateRequestKind {
    Maximize,
    Unmaximize,
    Fullscreen,
    Unfullscreen,
}

enum ManagedWindowProtocol<'a> {
    Xdg(&'a ToplevelSurface),
    #[cfg(feature = "xwayland")]
    X11(&'a X11Surface),
}

/// The X11 window's input region leaves part of its rectangle to what is
/// below, as a desktop pet's does around its body.
#[cfg(feature = "xwayland")]
struct X11ClickThrough(Cell<bool>);

/// Records whether the X11 window lets clicks through part of its rectangle.
#[cfg(feature = "xwayland")]
pub(super) fn set_x11_click_through(surface: &X11Surface, click_through: bool) {
    let data = surface.user_data();
    data.insert_if_missing(|| X11ClickThrough(Cell::new(false)));
    if let Some(state) = data.get::<X11ClickThrough>() {
        state.0.set(click_through);
    }
}

/// Whether an X11 client's Motif decoration hint leaves the title bar out,
/// as Steam's does: it draws its own. Without the hint every decoration is
/// wanted; with `ALL` the listed parts are the ones left out, without it the
/// listed parts are the only ones wanted.
#[cfg(feature = "xwayland")]
fn motif_hides_title_bar(decorations: Option<MwmDecorationsHint>) -> bool {
    decorations.is_some_and(|decorations| {
        decorations.contains(MwmDecorationsHint::ALL)
            == decorations.contains(MwmDecorationsHint::TITLE)
    })
}

#[cfg(feature = "xwayland")]
fn x11_click_through(surface: &X11Surface) -> bool {
    surface
        .user_data()
        .get::<X11ClickThrough>()
        .is_some_and(|state| state.0.get())
}

fn prepare_geometry_reassertion(
    pending: &mut ToplevelState,
    target_size: Size<i32, Logical>,
    exact: bool,
) {
    if exact {
        pending.states.unset(xdg_toplevel::State::Resizing);
        pending.states.unset(xdg_toplevel::State::Fullscreen);
        pending.states.unset(xdg_toplevel::State::Maximized);
        pending.fullscreen_output = None;
    }
    pending.size = Some(target_size);
}

/// A managed Denial client window after its protocol has been normalized.
pub(super) struct ManagedWindow<'a> {
    protocol: ManagedWindowProtocol<'a>,
}

impl<'a> ManagedWindow<'a> {
    pub(super) fn new(window: &'a Window) -> Option<Self> {
        let protocol = match window.toplevel() {
            Some(toplevel) => ManagedWindowProtocol::Xdg(toplevel),
            None => {
                #[cfg(feature = "xwayland")]
                {
                    ManagedWindowProtocol::X11(window.x11_surface()?)
                }
                #[cfg(not(feature = "xwayland"))]
                {
                    return None;
                }
            }
        };
        Some(Self { protocol })
    }

    pub(super) fn facts(&self) -> ManagedWindowFacts {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                let (minimum_size, maximum_size) = with_states(toplevel.wl_surface(), |states| {
                    let mut cached = states.cached_state.get::<SurfaceCachedState>();
                    let current = cached.current();
                    (current.min_size, current.max_size)
                });
                ManagedWindowFacts {
                    client_state: ClientWindowState {
                        fullscreen: toplevel_has_state(toplevel, xdg_toplevel::State::Fullscreen),
                        maximized: toplevel_has_state(toplevel, xdg_toplevel::State::Maximized),
                        resizing: toplevel_has_state(toplevel, xdg_toplevel::State::Resizing),
                    },
                    server_side_decorated: true,
                    client_title_bar: toplevel_draws_title_bar(toplevel),
                    auxiliary: false,
                    override_redirect: false,
                    minimum_size,
                    maximum_size,
                    x11: false,
                    protocol_window_id: None,
                    transient_parent_id: None,
                    opacity: 1.0,
                }
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                let auxiliary = !matches!(surface.window_type(), None | Some(WmWindowType::Normal));
                let protocol_popup = matches!(
                    surface.window_type(),
                    Some(
                        WmWindowType::Combo
                            | WmWindowType::Dnd
                            | WmWindowType::DropdownMenu
                            | WmWindowType::Menu
                            | WmWindowType::Notification
                            | WmWindowType::PopupMenu
                            | WmWindowType::Tooltip
                    )
                );
                ManagedWindowFacts {
                    client_state: ClientWindowState {
                        fullscreen: surface.is_fullscreen(),
                        maximized: surface.is_maximized(),
                        resizing: false,
                    },
                    // Motif hints do not take Denial's frame away, only its
                    // title bar (`client_title_bar`). Protocol-level popups and override-redirect surfaces are
                    // excluded from the managed toplevel frame, and so is a
                    // window that lets clicks through part of its rectangle:
                    // a frame around a desktop pet's transparent area would
                    // float on the screen.
                    server_side_decorated: !surface.is_override_redirect()
                        && !protocol_popup
                        && !x11_click_through(surface),
                    client_title_bar: motif_hides_title_bar(surface.motif_hints().decorations),
                    auxiliary,
                    override_redirect: surface.is_override_redirect(),
                    minimum_size: surface.min_size().unwrap_or_else(|| Size::from((0, 0))),
                    maximum_size: surface.max_size().unwrap_or_else(|| Size::from((0, 0))),
                    x11: true,
                    protocol_window_id: Some(surface.window_id()),
                    transient_parent_id: surface.is_transient_for(),
                    opacity: normalized_x11_opacity(surface.opacity()),
                }
            }
        }
    }

    pub(super) fn keyboard_focus_target(&self) -> Option<KeyboardFocusTarget> {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                Some(KeyboardFocusTarget::Wayland(toplevel.wl_surface().clone()))
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                // Override-redirect windows are client-owned popups, not XWM
                // activation targets. Focusing one dismisses clients such as
                // Steam when their managed owner receives FocusOut.
                if surface.is_override_redirect() {
                    return None;
                }
                // Preserve X11Surface so Smithay performs the ICCCM focus
                // handshake as well as forwarding wl_keyboard events.
                surface.wl_surface()?;
                Some(KeyboardFocusTarget::X11(surface.clone()))
            }
        }
    }

    pub(super) fn metadata(&self) -> (String, String) {
        let mut title = String::new();
        let mut app_id = String::new();
        self.write_metadata(&mut title, &mut app_id);
        (title, app_id)
    }

    pub(super) fn write_metadata(&self, title: &mut String, app_id: &mut String) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                with_states(toplevel.wl_surface(), |states| {
                    let Some(attributes) = states.data_map.get::<XdgToplevelSurfaceData>() else {
                        return;
                    };
                    let attributes = attributes
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(value) = &attributes.title {
                        title.push_str(value);
                    }
                    if let Some(value) = &attributes.app_id {
                        app_id.push_str(value);
                    }
                });
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                title.push_str(&surface.title());
                app_id.push_str(&surface.class());
            }
        }
    }

    pub(super) fn identity(&self) -> Option<WindowIdentity> {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => with_states(toplevel.wl_surface(), |states| {
                let attributes = states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()?
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                WindowIdentity::wayland(attributes.app_id.as_deref()?)
            }),
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => (!surface.is_override_redirect())
                .then(|| surface.class())
                .and_then(|class| WindowIdentity::x11(&class)),
        }
    }

    #[cfg(feature = "flutter")]
    pub(super) fn title(&self) -> String {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => with_states(toplevel.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()?
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .title
                    .clone()
            })
            .unwrap_or_default(),
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => surface.title(),
        }
    }

    pub(super) fn can_store_client_restore(&self) -> bool {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => toplevel.is_initial_configure_sent(),
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => true,
        }
    }

    /// Publishes a backend-neutral activation change. `Window::set_activated`
    /// updates common Smithay state; only XDG needs an additional configure
    /// handshake, which stays behind this protocol boundary.
    pub(super) fn prepare_activation(&self, publish: bool) {
        if !publish {
            return;
        }
        if let ManagedWindowProtocol::Xdg(toplevel) = self.protocol
            && toplevel.wl_surface().is_alive()
        {
            toplevel.send_pending_configure();
        }
    }

    /// Applies the terminal protocol state for one normalized client request.
    /// Output selection, restore ownership, layout policy, and geometry are
    /// deliberately resolved before reaching this boundary.
    pub(super) fn prepare_client_state_request(
        &self,
        request: ClientStateRequestKind,
        target_size: Option<Size<i32, Logical>>,
        fullscreen_output: Option<wl_output::WlOutput>,
    ) -> bool {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                if !toplevel.wl_surface().is_alive() {
                    return false;
                }
                let target_size = target_size.map(|size| client_size(toplevel.wl_surface(), size));
                let changed = toplevel.with_pending_state(|pending| match request {
                    ClientStateRequestKind::Maximize => {
                        let mut changed = pending.states.set(xdg_toplevel::State::Maximized);
                        changed |= pending.states.unset(xdg_toplevel::State::Fullscreen);
                        changed |= pending.states.unset(xdg_toplevel::State::Resizing);
                        pending.fullscreen_output = None;
                        pending.size = target_size;
                        changed
                    }
                    ClientStateRequestKind::Unmaximize => {
                        let changed = pending.states.unset(xdg_toplevel::State::Maximized);
                        if changed && !pending.states.contains(xdg_toplevel::State::Fullscreen) {
                            pending.size = target_size;
                        }
                        changed
                    }
                    ClientStateRequestKind::Fullscreen => {
                        let mut changed = pending.states.set(xdg_toplevel::State::Fullscreen);
                        changed |= pending.states.unset(xdg_toplevel::State::Maximized);
                        changed |= pending.states.unset(xdg_toplevel::State::Resizing);
                        pending.fullscreen_output = fullscreen_output;
                        pending.size = target_size;
                        changed
                    }
                    ClientStateRequestKind::Unfullscreen => {
                        let changed = pending.states.unset(xdg_toplevel::State::Fullscreen);
                        if changed {
                            pending.fullscreen_output = None;
                            if !pending.states.contains(xdg_toplevel::State::Maximized) {
                                pending.size = target_size;
                            }
                        }
                        changed
                    }
                });
                if changed && toplevel.is_initial_configure_sent() {
                    toplevel.send_configure();
                }
                changed
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                let before = self.facts().client_state;
                let changed = match request {
                    ClientStateRequestKind::Maximize => {
                        if before.fullscreen
                            && let Err(error) = surface.set_fullscreen(false)
                        {
                            warn!(%error, window = surface.window_id(), "could not clear fullscreen state");
                        }
                        if !before.maximized
                            && let Err(error) = surface.set_maximized(true)
                        {
                            warn!(%error, window = surface.window_id(), "could not maximize window");
                        }
                        // The client may have set the state itself before it
                        // mapped: Denial still has to place the window.
                        true
                    }
                    ClientStateRequestKind::Unmaximize => {
                        if before.maximized
                            && let Err(error) = surface.set_maximized(false)
                        {
                            warn!(%error, window = surface.window_id(), "could not restore window");
                        }
                        before.maximized
                    }
                    ClientStateRequestKind::Fullscreen => {
                        if before.maximized
                            && let Err(error) = surface.set_maximized(false)
                        {
                            warn!(%error, window = surface.window_id(), "could not clear maximized state");
                        }
                        if !before.fullscreen
                            && let Err(error) = surface.set_fullscreen(true)
                        {
                            warn!(%error, window = surface.window_id(), "could not fullscreen window");
                        }
                        // As for maximize: a state the client set before it
                        // mapped still needs Denial's geometry.
                        true
                    }
                    ClientStateRequestKind::Unfullscreen => {
                        if before.fullscreen
                            && let Err(error) = surface.set_fullscreen(false)
                        {
                            warn!(%error, window = surface.window_id(), "could not leave fullscreen");
                        }
                        before.fullscreen
                    }
                };
                changed
            }
        }
    }

    /// Clears client-owned fullscreen/maximize constraints before a shell
    /// operation takes geometry ownership.
    pub(super) fn clear_geometry_constraints(&self) -> bool {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                if !toplevel.wl_surface().is_alive() {
                    return false;
                }
                toplevel.with_pending_state(|pending| {
                    let fullscreen = pending.states.unset(xdg_toplevel::State::Fullscreen);
                    let maximized = pending.states.unset(xdg_toplevel::State::Maximized);
                    if fullscreen {
                        pending.fullscreen_output = None;
                    }
                    fullscreen || maximized
                })
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                let fullscreen = surface.is_fullscreen();
                let maximized = surface.is_maximized();
                if fullscreen && let Err(error) = surface.set_fullscreen(false) {
                    warn!(%error, window = surface.window_id(), "could not clear X11 fullscreen for shell geometry");
                }
                if maximized && let Err(error) = surface.set_maximized(false) {
                    warn!(%error, window = surface.window_id(), "could not clear X11 maximized state for shell geometry");
                }
                fullscreen || maximized
            }
        }
    }

    /// Performs the protocol handshake for a shell-owned geometry target.
    /// The target itself is applied once by `set_window_geometry_target`.
    pub(super) fn prepare_shell_geometry(&self, target: Rectangle<i32, Logical>) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                let size = client_size(toplevel.wl_surface(), target.size);
                toplevel.with_pending_state(|pending| {
                    pending.states.unset(xdg_toplevel::State::Resizing);
                    pending.size = Some(size);
                });
                send_paced_resize_configure(toplevel, false);
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => {}
        }
    }

    /// Performs the protocol handshake for a compositor-owned tile target.
    pub(super) fn prepare_tiled_geometry(
        &self,
        target: Rectangle<i32, Logical>,
        force_resize: bool,
        maximized: bool,
    ) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                let client_maximized = toplevel_has_state(toplevel, xdg_toplevel::State::Maximized);
                let size = client_size(toplevel.wl_surface(), target.size);
                let state_changed = toplevel.with_pending_state(|pending| {
                    pending.states.unset(xdg_toplevel::State::Resizing);
                    let changed = if maximized {
                        pending.states.set(xdg_toplevel::State::Maximized)
                    } else {
                        pending.states.unset(xdg_toplevel::State::Maximized)
                    };
                    pending.size = Some(size);
                    changed
                });
                if toplevel.is_initial_configure_sent()
                    && (state_changed || client_maximized != maximized || force_resize)
                {
                    send_paced_resize_configure(toplevel, false);
                }
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                if surface.is_maximized() != maximized {
                    if let Err(error) = surface.set_maximized(maximized) {
                        warn!(%error, window = surface.window_id(), maximized, "could not update maximize state for tiled window");
                    }
                }
            }
        }
    }

    pub(super) fn prepare_restore_size(&self, size: Size<i32, Logical>, force: bool) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                let size = client_size(toplevel.wl_surface(), size);
                toplevel.with_pending_state(|pending| pending.size = Some(size));
                if toplevel.is_initial_configure_sent() {
                    send_paced_resize_configure(toplevel, force);
                }
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => {}
        }
    }

    pub(super) fn prepare_interactive_resize(&self, size: Size<i32, Logical>, finished: bool) {
        if let ManagedWindowProtocol::Xdg(toplevel) = self.protocol
            && toplevel.wl_surface().is_alive()
        {
            let size = client_size(toplevel.wl_surface(), size);
            toplevel.with_pending_state(|pending| {
                if finished {
                    pending.states.unset(xdg_toplevel::State::Resizing);
                } else {
                    pending.states.set(xdg_toplevel::State::Resizing);
                }
                pending.size = Some(size);
            });
            send_paced_resize_configure(toplevel, false);
        }
    }

    /// Requests a speculative client size for a layout drop preview.
    ///
    /// The frontend deliberately keeps its authoritative geometry contract
    /// unchanged. XDG clients receive normal interactive-resize state while
    /// X11 clients need the complete temporary ConfigureWindow rectangle.
    #[cfg(feature = "flutter")]
    pub(super) fn prepare_layout_preview(&self, target: Rectangle<i32, Logical>, finished: bool) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) if toplevel.wl_surface().is_alive() => {
                let size = client_size(toplevel.wl_surface(), target.size);
                toplevel.with_pending_state(|pending| {
                    if finished {
                        pending.states.unset(xdg_toplevel::State::Resizing);
                    } else {
                        pending.states.set(xdg_toplevel::State::Resizing);
                    }
                    pending.size = Some(size);
                });
                send_paced_resize_configure(toplevel, false);
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface)
                if !surface.is_override_redirect() && surface.last_configure() != target =>
            {
                if let Err(error) = surface.configure(target) {
                    warn!(%error, window = surface.window_id(), "could not configure layout preview geometry");
                }
            }
            _ => {}
        }
    }

    pub(super) fn accepts_interactive_resize_updates(&self) -> bool {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                toplevel.wl_surface().is_alive()
                    && toplevel.with_pending_state(|pending| {
                        pending.states.contains(xdg_toplevel::State::Resizing)
                            && !pending.states.contains(xdg_toplevel::State::Fullscreen)
                            && !pending.states.contains(xdg_toplevel::State::Maximized)
                    })
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                !surface.is_override_redirect()
                    && !surface.is_fullscreen()
                    && !surface.is_maximized()
            }
        }
    }

    /// Acknowledging a configure alone is insufficient: its state must have
    /// reached a root-surface commit before a size mismatch merits reassertion.
    pub(super) fn geometry_configure_in_flight(&self) -> bool {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                ResizeConfigureSnapshot::read(toplevel).in_flight()
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => false,
        }
    }

    pub(super) fn flush_pending_resize(&self) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                send_paced_resize_configure(toplevel, false);
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => {}
        }
    }

    /// Sends the backend's terminal geometry operation. XDG size negotiation
    /// is prepared by the higher-level operation that owns its configure
    /// serial; X11 receives its ConfigureWindow here.
    pub(super) fn prepare_geometry_target(&self, target: Rectangle<i32, Logical>, force: bool) {
        #[cfg(feature = "xwayland")]
        {
            if let ManagedWindowProtocol::X11(surface) = self.protocol
                && !surface.is_override_redirect()
                && (force || surface.last_configure() != target)
                && let Err(error) = surface.configure(target)
            {
                warn!(%error, window = surface.window_id(), "could not configure managed window geometry");
            }
        }
        #[cfg(not(feature = "xwayland"))]
        let _ = (target, force);
    }

    /// Reassert a compositor-owned target after a client committed a
    /// different buffer. This is one normalized operation; only the terminal
    /// protocol handshake differs.
    pub(super) fn reassert_geometry_target(&self, target: Rectangle<i32, Logical>, exact: bool) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                let size = client_size(toplevel.wl_surface(), target.size);
                toplevel.with_pending_state(|pending| {
                    prepare_geometry_reassertion(pending, size, exact);
                });
                if toplevel.is_initial_configure_sent() {
                    send_paced_resize_configure(toplevel, true);
                }
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => self.prepare_geometry_target(target, true),
        }
    }

    pub(super) fn close(&self) -> bool {
        match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => {
                toplevel.send_close();
                true
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                if let Err(error) = surface.close() {
                    warn!(%error, "could not close managed window");
                    false
                } else {
                    true
                }
            }
        }
    }

    /// Acknowledges Denial's common minimized visibility state. X11 remains
    /// mapped while minimized so its live Flutter texture cannot go stale.
    /// A window `covered` by the lock screen stays suspended when restored.
    pub(super) fn prepare_minimized(&self, minimized: bool, covered: bool) {
        match self.protocol {
            ManagedWindowProtocol::Xdg(_) => self.prepare_suspended(minimized || covered),
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) if !minimized => {
                if let Err(error) = surface.set_hidden(false) {
                    warn!(%error, window = surface.window_id(), "could not restore managed window");
                }
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => {}
        }
    }

    /// Sets xdg `suspended`: the window cannot be seen. X11 has no such state.
    pub(super) fn prepare_suspended(&self, suspended: bool) {
        let toplevel = match self.protocol {
            ManagedWindowProtocol::Xdg(toplevel) => toplevel,
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(_) => return,
        };
        let changed = toplevel.with_pending_state(|pending| {
            if suspended {
                pending.states.set(xdg_toplevel::State::Suspended)
            } else {
                pending.states.unset(xdg_toplevel::State::Suspended)
            }
        });
        if changed {
            toplevel.send_pending_configure();
        }
    }
}

#[cfg(feature = "xwayland")]
fn normalized_x11_opacity(opacity: Option<u32>) -> f32 {
    opacity.map_or(1.0, |value| value as f32 / u32::MAX as f32)
}

pub(super) fn toplevel_has_state(
    surface: &ToplevelSurface,
    xdg_state: xdg_toplevel::State,
) -> bool {
    if !surface.wl_surface().is_alive() {
        return false;
    }
    with_states(surface.wl_surface(), |states| {
        let Some(attributes) = states.data_map.get::<XdgToplevelSurfaceData>() else {
            return false;
        };
        let attributes = attributes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        attributes
            .server_pending
            .clone()
            .unwrap_or_else(|| attributes.current_server_state())
            .states
            .contains(xdg_state)
    })
}

/// Whether the client draws its own title bar, as it asked with
/// xdg-decoration (`set_client_title_bar`).
#[derive(Default)]
struct ClientTitleBar(AtomicBool);

pub(super) fn set_client_title_bar(surface: &ToplevelSurface, draws: bool) {
    with_states(surface.wl_surface(), |states| {
        states
            .data_map
            .get_or_insert_threadsafe(ClientTitleBar::default)
            .0
            .store(draws, Ordering::Relaxed);
    });
}

fn toplevel_draws_title_bar(surface: &ToplevelSurface) -> bool {
    if !surface.wl_surface().is_alive() {
        return false;
    }
    with_states(surface.wl_surface(), |states| {
        states
            .data_map
            .get::<ClientTitleBar>()
            .is_some_and(|draws| draws.0.load(Ordering::Relaxed))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "xwayland")]
    #[test]
    fn a_motif_hint_without_the_title_bar_hides_only_the_title_bar() {
        use MwmDecorationsHint as Hint;
        // No hint, or every decoration: Denial's title bar stays.
        assert!(!motif_hides_title_bar(None));
        assert!(!motif_hides_title_bar(Some(Hint::ALL)));
        assert!(!motif_hides_title_bar(Some(Hint::TITLE | Hint::BORDER)));
        // No decorations at all (Steam), or all but the title bar.
        assert!(motif_hides_title_bar(Some(Hint::empty())));
        assert!(motif_hides_title_bar(Some(Hint::BORDER | Hint::RESIZEH)));
        assert!(motif_hides_title_bar(Some(Hint::ALL | Hint::TITLE)));
    }

    fn sized(width: i32) -> ToplevelState {
        ToplevelState {
            size: Some(Size::from((width, 600))),
            ..Default::default()
        }
    }

    #[test]
    fn resize_burst_waits_for_commit_then_sends_only_latest_size() {
        let committed = sized(800);
        let sent = sized(900);
        for width in [910, 920, 930] {
            assert_eq!(
                resize_configure_intent(Some(&sized(width)), &sent, Some(&committed), false, true),
                ResizeConfigureIntent::Throttled
            );
        }
        // An ack is not a commit. Only the committed state opens the gate,
        // even if the actual client geometry does not match the requested size.
        let latest = sized(930);
        assert_eq!(
            resize_configure_intent(Some(&latest), &sent, Some(&sent), false, false),
            ResizeConfigureIntent::Send
        );
        assert_eq!(
            resize_configure_intent(None, &latest, Some(&sent), false, true),
            ResizeConfigureIntent::NotNeeded
        );
    }

    #[test]
    fn resize_state_changes_bypass_outstanding_size_request() {
        let committed = sized(800);
        let mut sent = sized(900);
        sent.states.set(xdg_toplevel::State::Resizing);
        let mut finished = sent.clone();
        finished.size = Some(Size::from((930, 600)));
        finished.states.unset(xdg_toplevel::State::Resizing);
        assert_eq!(
            resize_configure_intent(Some(&finished), &sent, Some(&committed), false, true),
            ResizeConfigureIntent::Send
        );
        let mut activated = sent.clone();
        activated.states.set(xdg_toplevel::State::Activated);
        assert_eq!(
            resize_configure_intent(Some(&activated), &sent, Some(&committed), false, true),
            ResizeConfigureIntent::Send
        );
        let mut maximized = sent.clone();
        maximized.states.set(xdg_toplevel::State::Maximized);
        assert_eq!(
            resize_configure_intent(Some(&maximized), &sent, Some(&committed), false, true),
            ResizeConfigureIntent::Send
        );
    }

    #[test]
    fn returning_to_last_requested_size_cancels_deferred_resize() {
        let committed = sized(800);
        let sent = sized(900);
        assert_eq!(
            resize_configure_intent(Some(&sent), &sent, Some(&committed), false, true),
            ResizeConfigureIntent::NotNeeded
        );
        assert_eq!(
            resize_configure_intent(Some(&sent), &sent, Some(&sent), false, false),
            ResizeConfigureIntent::NotNeeded
        );
    }

    #[test]
    fn forced_reassertion_waits_for_commit_even_after_ack() {
        let mut snapshot = ResizeConfigureSnapshot {
            pending: None,
            sent: sized(900),
            committed: Some(sized(800)),
            sent_serial: Some(Serial::from(20)),
            committed_serial: Some(Serial::from(19)),
        };
        assert!(snapshot.in_flight());
        assert_eq!(
            resize_configure_intent(
                None,
                &snapshot.sent,
                snapshot.committed.as_ref(),
                true,
                snapshot.in_flight()
            ),
            ResizeConfigureIntent::Throttled
        );
        snapshot.committed_serial = snapshot.sent_serial;
        snapshot.committed = Some(snapshot.sent.clone());
        assert!(!snapshot.in_flight());
        assert_eq!(
            resize_configure_intent(
                None,
                &snapshot.sent,
                snapshot.committed.as_ref(),
                true,
                snapshot.in_flight()
            ),
            ResizeConfigureIntent::Send
        );
    }

    #[test]
    fn resize_commit_serial_comparison_handles_wraparound() {
        let snapshot = ResizeConfigureSnapshot {
            pending: None,
            sent: sized(900),
            committed: Some(sized(800)),
            sent_serial: Some(Serial::from(1)),
            committed_serial: Some(Serial::from(u32::MAX)),
        };
        assert!(snapshot.in_flight());
    }

    #[test]
    fn ordinary_geometry_reassertion_preserves_live_resize_state() {
        let mut pending = ToplevelState::default();
        pending.states.set(xdg_toplevel::State::Resizing);

        prepare_geometry_reassertion(&mut pending, Size::from((900, 700)), false);

        assert!(pending.states.contains(xdg_toplevel::State::Resizing));
        assert_eq!(pending.size, Some(Size::from((900, 700))));
    }

    #[test]
    fn exact_geometry_reassertion_clears_client_constraints() {
        let mut pending = ToplevelState::default();
        pending.states.set(xdg_toplevel::State::Resizing);
        pending.states.set(xdg_toplevel::State::Fullscreen);
        pending.states.set(xdg_toplevel::State::Maximized);

        prepare_geometry_reassertion(&mut pending, Size::from((1080, 1920)), true);

        assert!(!pending.states.contains(xdg_toplevel::State::Resizing));
        assert!(!pending.states.contains(xdg_toplevel::State::Fullscreen));
        assert!(!pending.states.contains(xdg_toplevel::State::Maximized));
        assert_eq!(pending.size, Some(Size::from((1080, 1920))));
    }
}
