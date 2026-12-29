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
    SurfaceCachedState, ToplevelCachedState, ToplevelConfigure, ToplevelState, ToplevelSurface,
    XdgToplevelSurfaceData, XdgToplevelSurfaceRoleAttributes,
};
#[cfg(feature = "xwayland")]
use smithay::xwayland::xwm::{MwmDecorationsHint, WmWindowType, X11Surface};
#[cfg(feature = "xwayland")]
use tracing::warn;

use super::app_scale::client_size;
use super::{KeyboardFocusTarget, WindowIdentity};

/// A client's window title or app id as Denial passes it on: cut at the first
/// NUL, as X11 and C clients read it. Wayland string arguments cannot carry
/// NUL, and wayland-server panics on one (an X11 `_NET_WM_NAME` of
/// `"ProtonFixes\0"` restarted the session), so every title and app id is
/// read through here.
pub(super) fn protocol_text(text: &str) -> &str {
    text.split('\0').next().unwrap_or_default()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResizeConfigureIntent {
    NotNeeded,
    Send,
    Throttled,
}

fn latest_configure<'a>(
    pending_configures: &'a [ToplevelConfigure],
    last_acked: Option<&'a ToplevelConfigure>,
) -> Option<&'a ToplevelConfigure> {
    pending_configures.last().or(last_acked)
}

fn toplevel_last_sent_configure(
    role: &XdgToplevelSurfaceRoleAttributes,
) -> Option<&ToplevelConfigure> {
    latest_configure(role.pending_configures(), role.last_acked.as_ref())
}

fn toplevel_effective_server_state(
    role: &XdgToplevelSurfaceRoleAttributes,
) -> Option<&ToplevelState> {
    role.server_pending
        .as_ref()
        .or_else(|| toplevel_last_sent_configure(role).map(|configure| &configure.state))
}

fn toplevel_client_window_state(role: &XdgToplevelSurfaceRoleAttributes) -> ClientWindowState {
    toplevel_effective_server_state(role)
        .map(|state| ClientWindowState {
            fullscreen: state.states.contains(xdg_toplevel::State::Fullscreen),
            maximized: state.states.contains(xdg_toplevel::State::Maximized),
            resizing: state.states.contains(xdg_toplevel::State::Resizing),
        })
        .unwrap_or_default()
}

fn toplevel_state_differs_only_in_size(pending: &ToplevelState, sent: &ToplevelState) -> bool {
    let ToplevelState {
        size: pending_size,
        bounds: pending_bounds,
        states: pending_states,
        fullscreen_output: pending_fullscreen_output,
        decoration_mode: pending_decoration_mode,
        capabilities: pending_capabilities,
    } = pending;
    let ToplevelState {
        size: sent_size,
        bounds: sent_bounds,
        states: sent_states,
        fullscreen_output: sent_fullscreen_output,
        decoration_mode: sent_decoration_mode,
        capabilities: sent_capabilities,
    } = sent;
    pending_size != sent_size
        && pending_bounds == sent_bounds
        && pending_states == sent_states
        && pending_fullscreen_output == sent_fullscreen_output
        && pending_decoration_mode == sent_decoration_mode
        && pending_capabilities == sent_capabilities
}

fn resize_configure_intent(
    pending: Option<&ToplevelState>,
    sent: &ToplevelState,
    committed: Option<&ToplevelState>,
    force: bool,
    configure_in_flight: bool,
) -> ResizeConfigureIntent {
    let Some(pending) = pending.filter(|candidate| *candidate != sent) else {
        return if force {
            if configure_in_flight {
                ResizeConfigureIntent::Throttled
            } else {
                ResizeConfigureIntent::Send
            }
        } else {
            ResizeConfigureIntent::NotNeeded
        };
    };
    // Match niri: throttle only size-only changes. Activation, constraints and
    // the start/end of interactive resizing must remain immediately deliverable.
    if committed.is_some_and(|committed| committed.size != sent.size)
        && toplevel_state_differs_only_in_size(pending, sent)
    {
        ResizeConfigureIntent::Throttled
    } else {
        ResizeConfigureIntent::Send
    }
}

fn configure_in_flight(sent_serial: Option<Serial>, committed_serial: Option<Serial>) -> bool {
    sent_serial.is_some_and(|sent| committed_serial.is_none_or(|committed| committed < sent))
}

fn send_paced_resize_configure(toplevel: &ToplevelSurface, force: bool) {
    if !toplevel.wl_surface().is_alive() {
        return;
    }
    let should_send = with_states(toplevel.wl_surface(), |states| {
        let Some(role) = states.data_map.get::<XdgToplevelSurfaceData>() else {
            return false;
        };
        let role = role.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !role.initial_configure_sent {
            return false;
        }
        if !force && role.server_pending.is_none() {
            return false;
        }
        let last_sent = toplevel_last_sent_configure(&role);
        let default_sent;
        let sent = if let Some(configure) = last_sent {
            &configure.state
        } else {
            default_sent = ToplevelState::default();
            &default_sent
        };
        let sent_serial = last_sent.map(|configure| configure.serial);
        let mut cached = states.cached_state.get::<ToplevelCachedState>();
        let committed = cached.current().last_acked.as_ref();
        let committed_state = committed.map(|configure| &configure.state);
        let committed_serial = committed.map(|configure| configure.serial);
        resize_configure_intent(
            role.server_pending.as_ref(),
            sent,
            committed_state,
            force,
            configure_in_flight(sent_serial, committed_serial),
        ) == ResizeConfigureIntent::Send
    });
    if should_send {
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

/// Whether a Motif decoration hint asks for neither border nor title bar:
/// `decorations = 0`, as Electron's `frame: false` sets, or `ALL` minus
/// both.
#[cfg(feature = "xwayland")]
fn motif_asks_frameless(decorations: Option<MwmDecorationsHint>) -> bool {
    decorations.is_some_and(|decorations| {
        let all = decorations.contains(MwmDecorationsHint::ALL);
        all == decorations.contains(MwmDecorationsHint::TITLE)
            && all == decorations.contains(MwmDecorationsHint::BORDER)
    })
}

/// A bar or widget that asks for no frame at all and draws with alpha draws
/// its own shape, so Denial's frame would outline its transparent area. An
/// ordinary application window keeps the frame without its title bar, also
/// when its buffer has alpha, as Steam's main window does.
#[cfg(feature = "xwayland")]
#[derive(Default)]
struct X11OwnShape {
    asks_frameless: Cell<bool>,
    alpha: Cell<bool>,
    /// The client itself asked to stay above; `_NET_WM_STATE_ABOVE` alone may
    /// be the user's pin, which must not take a frame away.
    asks_above: Cell<bool>,
    shown: Cell<bool>,
}

/// Whether an X11 window presents itself as a bar or a widget rather than as
/// an application window.
#[cfg(feature = "xwayland")]
fn x11_is_widget(window_type: Option<WmWindowType>, asks_above: bool, skips_taskbar: bool) -> bool {
    asks_above
        || skips_taskbar
        || matches!(
            window_type,
            Some(
                WmWindowType::Desktop
                    | WmWindowType::Dock
                    | WmWindowType::Splash
                    | WmWindowType::Toolbar
                    | WmWindowType::Utility
            )
        )
}

/// Whether an X11 window's type alone says it has no frame.
#[cfg(feature = "xwayland")]
fn x11_type_is_frameless(window_type: Option<WmWindowType>) -> bool {
    matches!(window_type, Some(WmWindowType::Dock | WmWindowType::Splash))
}

/// Notes the client's own request to stay above or not. True when it changed.
#[cfg(feature = "xwayland")]
pub(super) fn note_x11_asks_above(surface: &X11Surface, above: bool) -> bool {
    let data = surface.user_data();
    data.insert_if_missing(X11OwnShape::default);
    data.get::<X11OwnShape>()
        .is_some_and(|shape| shape.asks_above.replace(above) != above)
}

/// The window is shown for the first time: until now only the client can have
/// set its state, so staying above is its own wish.
#[cfg(feature = "xwayland")]
pub(super) fn note_x11_first_shown(surface: &X11Surface) {
    let data = surface.user_data();
    data.insert_if_missing(X11OwnShape::default);
    if let Some(shape) = data.get::<X11OwnShape>()
        && !shape.shown.replace(true)
    {
        shape.asks_above.set(surface.is_above());
    }
}

/// Reads the window's Motif hint and the buffer it shows again, after the
/// hint changed or once its surface is known: the buffer may have come
/// first.
#[cfg(feature = "xwayland")]
pub(super) fn refresh_x11_own_shape(surface: &X11Surface) {
    let data = surface.user_data();
    data.insert_if_missing(X11OwnShape::default);
    let Some(shape) = data.get::<X11OwnShape>() else {
        return;
    };
    let asks_frameless = motif_asks_frameless(surface.motif_hints().decorations);
    shape.asks_frameless.set(asks_frameless);
    let alpha = asks_frameless
        && surface.wl_surface().is_some_and(|root| {
            smithay::backend::renderer::utils::with_renderer_surface_state(&root, |state| {
                state
                    .buffer()
                    .is_some_and(|buffer| buffer_has_alpha(buffer))
            })
            .unwrap_or(false)
        });
    shape.alpha.set(alpha);
}

/// Notes whether the buffer a frameless-asking X11 window just attached has
/// alpha. True when that changed whether the window draws its own shape.
#[cfg(feature = "xwayland")]
pub(super) fn note_x11_buffer_alpha(
    surface: &X11Surface,
    buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
) -> bool {
    let Some(shape) = surface.user_data().get::<X11OwnShape>() else {
        return false;
    };
    if !shape.asks_frameless.get() {
        return false;
    }
    let alpha = buffer_has_alpha(buffer);
    shape.alpha.replace(alpha) != alpha
}

#[cfg(feature = "xwayland")]
fn buffer_has_alpha(
    buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
) -> bool {
    use smithay::backend::allocator::{Buffer as _, Fourcc};
    use smithay::reexports::wayland_server::protocol::wl_shm::Format;
    if let Ok(dmabuf) = smithay::wayland::dmabuf::get_dmabuf(buffer) {
        return matches!(
            dmabuf.format().code,
            Fourcc::Argb8888
                | Fourcc::Abgr8888
                | Fourcc::Rgba8888
                | Fourcc::Bgra8888
                | Fourcc::Argb2101010
                | Fourcc::Abgr2101010
                | Fourcc::Rgba1010102
                | Fourcc::Bgra1010102
                | Fourcc::Abgr16161616f
        );
    }
    smithay::wayland::shm::with_buffer_contents(buffer, |_, _, data| {
        matches!(
            data.format,
            Format::Argb8888
                | Format::Abgr8888
                | Format::Rgba8888
                | Format::Bgra8888
                | Format::Argb2101010
                | Format::Abgr2101010
                | Format::Rgba1010102
                | Format::Bgra1010102
        )
    })
    .unwrap_or(false)
}

#[cfg(feature = "xwayland")]
fn x11_draws_own_shape(surface: &X11Surface) -> bool {
    surface
        .user_data()
        .get::<X11OwnShape>()
        .is_some_and(|shape| {
            shape.asks_frameless.get()
                && shape.alpha.get()
                && x11_is_widget(
                    surface.window_type(),
                    shape.asks_above.get(),
                    surface.is_skip_taskbar(),
                )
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
                let alive = toplevel.wl_surface().is_alive();
                let (minimum_size, maximum_size, client_state, client_title_bar) =
                    with_states(toplevel.wl_surface(), |states| {
                        let (minimum_size, maximum_size) = {
                            let mut cached = states.cached_state.get::<SurfaceCachedState>();
                            let current = cached.current();
                            (current.min_size, current.max_size)
                        };
                        if !alive {
                            return (
                                minimum_size,
                                maximum_size,
                                ClientWindowState::default(),
                                false,
                            );
                        }
                        let client_state = states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .map(|attributes| {
                                let attributes = attributes
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                toplevel_client_window_state(&attributes)
                            })
                            .unwrap_or_default();
                        let client_title_bar =
                            client_draws_title_bar(states.data_map.get::<ClientTitleBar>());
                        (minimum_size, maximum_size, client_state, client_title_bar)
                    });
                ManagedWindowFacts {
                    client_state,
                    server_side_decorated: true,
                    client_title_bar,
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
                    // Motif hints take only Denial's title bar away
                    // (`client_title_bar`), except from a bar or widget that
                    // draws its own shape. Docks and splash screens have no
                    // frame at all. Protocol-level popups and override-redirect surfaces are
                    // excluded from the managed toplevel frame, and so is a
                    // window that lets clicks through part of its rectangle:
                    // a frame around a desktop pet's transparent area would
                    // float on the screen.
                    server_side_decorated: !surface.is_override_redirect()
                        && !protocol_popup
                        && !x11_type_is_frameless(surface.window_type())
                        && !x11_click_through(surface)
                        && !x11_draws_own_shape(surface),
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
                        title.push_str(protocol_text(value));
                    }
                    if let Some(value) = &attributes.app_id {
                        app_id.push_str(protocol_text(value));
                    }
                });
            }
            #[cfg(feature = "xwayland")]
            ManagedWindowProtocol::X11(surface) => {
                title.push_str(protocol_text(&surface.title()));
                app_id.push_str(protocol_text(&surface.class()));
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
                if state_changed || client_maximized != maximized || force_resize {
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
                send_paced_resize_configure(toplevel, force);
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
            ManagedWindowProtocol::Xdg(toplevel) => with_states(toplevel.wl_surface(), |states| {
                let Some(role) = states.data_map.get::<XdgToplevelSurfaceData>() else {
                    return false;
                };
                let role = role.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let sent_serial =
                    toplevel_last_sent_configure(&role).map(|configure| configure.serial);
                if sent_serial.is_none() {
                    return false;
                }
                let mut cached = states.cached_state.get::<ToplevelCachedState>();
                let committed_serial = cached
                    .current()
                    .last_acked
                    .as_ref()
                    .map(|configure| configure.serial);
                configure_in_flight(sent_serial, committed_serial)
            }),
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
                send_paced_resize_configure(toplevel, true);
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
        toplevel_effective_server_state(&attributes)
            .is_some_and(|state| state.states.contains(xdg_state))
    })
}

/// Whether the client draws its own title bar, as it asked with
/// xdg-decoration (`set_client_title_bar`). Absent while the client has not
/// used xdg-decoration for the window.
#[derive(Default)]
struct ClientTitleBar(AtomicBool);

/// Whether a window's client draws its own title bar. By xdg-decoration, a
/// client that negotiates nothing keeps decorating itself: GTK, and Firefox
/// with it, does not speak the protocol and draws its own.
fn client_draws_title_bar(negotiated: Option<&ClientTitleBar>) -> bool {
    negotiated.is_none_or(|draws| draws.0.load(Ordering::Relaxed))
}

pub(super) fn set_client_title_bar(surface: &ToplevelSurface, draws: bool) {
    with_states(surface.wl_surface(), |states| {
        states
            .data_map
            .get_or_insert_threadsafe(ClientTitleBar::default)
            .0
            .store(draws, Ordering::Relaxed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_that_negotiates_no_decoration_draws_its_title_bar() {
        assert!(client_draws_title_bar(None));
        let negotiated = |draws| ClientTitleBar(AtomicBool::new(draws));
        assert!(client_draws_title_bar(Some(&negotiated(true))));
        assert!(!client_draws_title_bar(Some(&negotiated(false))));
    }

    #[cfg(feature = "xwayland")]
    #[test]
    fn only_a_hint_without_border_and_title_asks_for_no_frame() {
        use MwmDecorationsHint as Hint;
        assert!(!motif_asks_frameless(None));
        assert!(motif_asks_frameless(Some(Hint::empty())));
        assert!(motif_asks_frameless(Some(
            Hint::ALL | Hint::TITLE | Hint::BORDER
        )));
        assert!(!motif_asks_frameless(Some(Hint::BORDER)));
        assert!(!motif_asks_frameless(Some(Hint::ALL | Hint::TITLE)));
        assert!(!motif_asks_frameless(Some(Hint::ALL)));
    }

    #[cfg(feature = "xwayland")]
    #[test]
    fn an_application_window_is_no_widget() {
        // Steam's main window: normal, not above, in the taskbar.
        assert!(!x11_is_widget(Some(WmWindowType::Normal), false, false));
        assert!(!x11_is_widget(None, false, false));
        assert!(!x11_is_widget(Some(WmWindowType::Dialog), false, false));
        assert!(x11_is_widget(Some(WmWindowType::Normal), true, false));
        assert!(x11_is_widget(Some(WmWindowType::Normal), false, true));
        assert!(x11_is_widget(Some(WmWindowType::Dock), false, false));
    }

    #[cfg(feature = "xwayland")]
    #[test]
    fn only_docks_and_splash_screens_are_frameless_by_type() {
        assert!(x11_type_is_frameless(Some(WmWindowType::Dock)));
        assert!(x11_type_is_frameless(Some(WmWindowType::Splash)));
        assert!(!x11_type_is_frameless(Some(WmWindowType::Normal)));
        assert!(!x11_type_is_frameless(Some(WmWindowType::Dialog)));
        assert!(!x11_type_is_frameless(Some(WmWindowType::Utility)));
        assert!(!x11_type_is_frameless(None));
    }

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
        let sent = sized(900);
        let mut committed = Some(sized(800));
        let sent_serial = Some(Serial::from(20));
        let mut committed_serial = Some(Serial::from(19));
        let in_flight = configure_in_flight(sent_serial, committed_serial);
        assert!(in_flight);
        assert_eq!(
            resize_configure_intent(None, &sent, committed.as_ref(), true, in_flight),
            ResizeConfigureIntent::Throttled
        );
        committed_serial = sent_serial;
        committed = Some(sent.clone());
        let in_flight = configure_in_flight(sent_serial, committed_serial);
        assert!(!in_flight);
        assert_eq!(
            resize_configure_intent(None, &sent, committed.as_ref(), true, in_flight),
            ResizeConfigureIntent::Send
        );
    }

    #[test]
    fn resize_commit_serial_comparison_handles_wraparound() {
        assert!(configure_in_flight(
            Some(Serial::from(1)),
            Some(Serial::from(u32::MAX)),
        ));
        assert!(!configure_in_flight(None, None));
        assert!(!configure_in_flight(None, Some(Serial::from(1))));
        assert!(configure_in_flight(Some(Serial::from(1)), None));
        assert!(!configure_in_flight(
            Some(Serial::from(20)),
            Some(Serial::from(20)),
        ));
    }

    #[test]
    fn non_size_bounds_changes_bypass_outstanding_size_request() {
        let committed = sized(800);
        let sent = sized(900);
        let mut with_bounds = sent.clone();
        with_bounds.size = Some(Size::from((930, 600)));
        with_bounds.bounds = Some(Size::from((1920, 1080)));
        assert_eq!(
            resize_configure_intent(Some(&with_bounds), &sent, Some(&committed), false, true),
            ResizeConfigureIntent::Send
        );
    }

    #[test]
    fn effective_server_state_borrows_pending_then_latest_configure_without_cloning() {
        let mut role = XdgToplevelSurfaceRoleAttributes::default();
        assert!(toplevel_effective_server_state(&role).is_none());
        assert_eq!(toplevel_client_window_state(&role), ClientWindowState::default());

        let mut acked_state = sized(800);
        acked_state.states.set(xdg_toplevel::State::Maximized);
        role.last_acked = Some(ToplevelConfigure {
            state: acked_state,
            serial: Serial::from(10),
        });
        let acked_ref = &role.last_acked.as_ref().unwrap().state;
        assert!(std::ptr::eq(
            toplevel_effective_server_state(&role).unwrap(),
            acked_ref,
        ));
        assert_eq!(
            toplevel_client_window_state(&role),
            ClientWindowState {
                fullscreen: false,
                maximized: true,
                resizing: false,
            }
        );

        let mut pending_state = sized(900);
        pending_state.states.set(xdg_toplevel::State::Fullscreen);
        pending_state.states.set(xdg_toplevel::State::Resizing);
        role.server_pending = Some(pending_state);
        let pending_ref = role.server_pending.as_ref().unwrap();
        assert!(std::ptr::eq(
            toplevel_effective_server_state(&role).unwrap(),
            pending_ref,
        ));
        assert_eq!(
            toplevel_client_window_state(&role),
            ClientWindowState {
                fullscreen: true,
                maximized: false,
                resizing: true,
            }
        );
        assert_eq!(
            toplevel_last_sent_configure(&role).map(|configure| configure.serial),
            Some(Serial::from(10)),
        );

        let unacked = [
            ToplevelConfigure {
                state: sized(910),
                serial: Serial::from(11),
            },
            ToplevelConfigure {
                state: sized(920),
                serial: Serial::from(12),
            },
        ];
        assert!(std::ptr::eq(
            latest_configure(&unacked, role.last_acked.as_ref()).unwrap(),
            &unacked[1],
        ));
        assert!(std::ptr::eq(
            latest_configure(&[], role.last_acked.as_ref()).unwrap(),
            role.last_acked.as_ref().unwrap(),
        ));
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
