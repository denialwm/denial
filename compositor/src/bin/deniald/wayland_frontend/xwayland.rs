use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::fd::OwnedFd;
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use denial_core::topology::SCALE_BASE;
use smithay::desktop::Window;
use smithay::reexports::calloop::channel::Event as ChannelEvent;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, LoopHandle, RegistrationToken};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{CompositorClientState, add_pre_commit_hook, with_states};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::{
    clear_data_device_selection, current_data_device_selection_userdata,
    request_data_device_client_selection, set_data_device_selection,
};
use smithay::wayland::selection::primary_selection::{
    clear_primary_selection, current_primary_selection_userdata,
    request_primary_client_selection, set_primary_selection,
};
use smithay::wayland::xwayland_keyboard_grab::{
    XWaylandKeyboardGrabHandler, XWaylandKeyboardGrabState,
};
use smithay::wayland::xwayland_shell::{
    XWaylandShellCachedState, XWaylandShellHandler, XWaylandShellState,
};
use smithay::xwayland::xwm::settings::Value as XSettingValue;
use smithay::xwayland::xwm::{Reorder, ResizeEdge, WmWindowProperty, XwmId};
use smithay::xwayland::{
    X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler,
};
use tracing::{debug, error, info, warn};

use super::super::PendingWindowEvent;
use super::super::RuntimeState;
use super::focus::request_keyboard_focus;
use super::input::WindowPress;
use super::window_management::activate_window;
use super::window_management::{
    ManagedClientStateRequest, apply_managed_client_state_request, deferred_move_restore,
    managed_client_grab_allowed, managed_client_move_grab_allowed, store_client_restore_geometry,
};
use super::window_management::{
    apply_managed_minimize, queue_restored_window_state, queue_window_placement,
};
use super::{
    KeyboardFocusTarget, MoveSurfaceGrab, ResizeEdges, ResizeSurfaceGrab, WindowIdentity,
    centered_transient_geometry, clamp_window_geometry, constrain_dimension,
    pointer_grab_drives_window,
};
use super::{WindowPlacementChange, WindowPlacementPhase};

#[path = "xwayland/frame_input.rs"]
mod frame_input;

const XWAYLAND_BASE_DPI: u32 = 96;
const XWAYLAND_SCALE_MODE_ENV: &str = "DENIAL_XWAYLAND_SCALE_MODE";
/// An Xwayland that exits sooner than this after starting is not restarted
/// again: it would only exit again.
const XWAYLAND_RESTART_MIN_UPTIME: Duration = Duration::from_secs(10);
/// How long a restart waits for the old server to let go of the display.
const XWAYLAND_RESTART_RETRY: Duration = Duration::from_millis(100);
const XWAYLAND_RESTART_ATTEMPTS: u32 = 50;

/// The complete optional Xwayland subsystem.
///
/// Keeping every X11-owned resource behind this boundary makes runtime
/// disablement an absent value and compile-time disablement an empty facade.
pub(crate) struct XWaylandState {
    active: Option<ActiveXWayland>,
}

struct ActiveXWayland {
    shell_state: XWaylandShellState,
    _keyboard_grab_state: XWaylandKeyboardGrabState,
    xwm: Option<X11Wm>,
    frame_input: Option<frame_input::FrameInputShapes>,
    frame_input_source: Option<RegistrationToken>,
    xembed_tray: Option<super::super::xembed_tray::XEmbedTray>,
    client: Client,
    /// The server's event source. It holds the display's lock and socket, so
    /// removing it frees the display number for a restart.
    source: Option<RegistrationToken>,
    started: Instant,
    loop_handle: LoopHandle<'static, RuntimeState>,
    scale_mode: XWaylandScaleMode,
    scale_120: u32,
    /// The settings' apps scale, which X11 apps get through their DPI.
    apps_scale: f64,
    display: u32,
    resource_dpi: ResourceDpiPublisher,
    last_configure_geometry: HashMap<u32, Rectangle<i32, Logical>>,
}

impl ActiveXWayland {
    /// The scale X11 apps draw at: Xwayland's, times the apps scale.
    fn app_scale_120(&self) -> u32 {
        app_scale_120(self.scale_120, self.apps_scale)
    }
}

fn app_scale_120(scale_120: u32, apps_scale: f64) -> u32 {
    (f64::from(scale_120) * apps_scale).round() as u32
}

impl XWaylandState {
    pub(super) fn start(
        enabled: bool,
        event_loop: &mut EventLoop<'static, RuntimeState>,
        display_handle: &DisplayHandle,
        engine_scale_120: u32,
        settings: &super::SettingsManager,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if !enabled {
            info!("Xwayland disabled for this session");
            return Ok(Self { active: None });
        }

        let shell_state = XWaylandShellState::new::<RuntimeState>(display_handle);
        let keyboard_grab_state = XWaylandKeyboardGrabState::new::<RuntimeState>(display_handle);
        let scale_mode = scale_mode_from_environment();
        let scale_120 = scale_for_engine(engine_scale_120, scale_mode);
        let apps_scale = settings.apps_scale();
        let loop_handle = event_loop.handle();
        let (source, client, xdisplay) = spawn_server(
            &loop_handle,
            display_handle,
            None,
            scale_120,
            apps_scale,
            settings.cursor_size(),
        )?;

        Ok(Self {
            active: Some(ActiveXWayland {
                shell_state,
                _keyboard_grab_state: keyboard_grab_state,
                xwm: None,
                frame_input: None,
                frame_input_source: None,
                xembed_tray: None,
                client,
                source: Some(source),
                started: Instant::now(),
                loop_handle,
                scale_mode,
                scale_120,
                apps_scale,
                display: xdisplay,
                resource_dpi: ResourceDpiPublisher::default(),
                last_configure_geometry: HashMap::new(),
            }),
        })
    }

    pub(super) fn display_name(&self) -> Option<OsString> {
        self.active
            .as_ref()
            .map(|active| OsString::from(format!(":{}", active.display)))
    }

    /// Xwayland's own Wayland connection.
    pub(super) fn client_id(&self) -> Option<ClientId> {
        self.active.as_ref().map(|active| active.client.id())
    }

    pub(super) fn raise_windows(&mut self, windows: &[Window]) {
        let Some(xwm) = self.active.as_mut().and_then(|active| active.xwm.as_mut()) else {
            return;
        };
        for window in windows {
            let Some(surface) = window.x11_surface() else {
                continue;
            };
            // Override-redirect popups are absent from XWM's EWMH stack and
            // are already placed by Xwayland at map time.
            if surface.is_override_redirect() {
                continue;
            }
            if let Err(error) = xwm.raise_window(surface) {
                warn!(
                    %error,
                    window = surface.window_id(),
                    "could not synchronize X11 stacking order"
                );
            }
        }
    }

    pub(super) fn publish_selection(
        &mut self,
        selection: SelectionTarget,
        mime_types: Option<Vec<String>>,
    ) -> Result<(), String> {
        let Some(xwm) = self.active.as_mut().and_then(|active| active.xwm.as_mut()) else {
            return Ok(());
        };
        xwm.new_selection(selection, mime_types)
            .map_err(|error| error.to_string())
    }

    pub(super) fn send_selection(
        &mut self,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) -> Result<(), String> {
        self.active
            .as_mut()
            .and_then(|active| active.xwm.as_mut())
            .ok_or_else(|| "Xwayland clipboard owner disappeared".to_owned())?
            .send_selection(selection, mime_type, fd)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn take_xembed_event_signal(&self) -> bool {
        self.active
            .as_ref()
            .and_then(|active| active.xembed_tray.as_ref())
            .is_some_and(super::super::xembed_tray::XEmbedTray::take_event_signal)
    }

    pub(crate) fn try_xembed_event(&self) -> Option<crate::xembed_tray_protocol::XEmbedTrayEvent> {
        self.active
            .as_ref()
            .and_then(|active| active.xembed_tray.as_ref())
            .and_then(super::super::xembed_tray::XEmbedTray::try_event)
    }

    pub(crate) fn invoke_xembed(
        &self,
        command: crate::xembed_tray_protocol::XEmbedTrayCommand,
    ) -> bool {
        self.active
            .as_ref()
            .and_then(|active| active.xembed_tray.as_ref())
            .is_some_and(|tray| tray.invoke(command))
    }

    pub(crate) fn request_xembed_replay(&self) {
        if let Some(tray) = self
            .active
            .as_ref()
            .and_then(|active| active.xembed_tray.as_ref())
        {
            tray.request_replay();
        }
    }
}

pub(super) fn client_compositor_state(client: &Client) -> Option<&CompositorClientState> {
    client
        .get_data::<XWaylandClientData>()
        .map(|data| &data.compositor_state)
}

pub(super) fn is_client(client: &Client) -> bool {
    client.get_data::<XWaylandClientData>().is_some()
}

/// The Xwayland serial this surface last handed to Smithay.
struct PassedXwaylandSerial(Mutex<Option<u64>>);

/// Lets each Xwayland serial reach Smithay's xwayland_shell commit hook once.
///
/// Smithay keeps a surface's serial pending after every commit, and its hook
/// adds a destruction hook on each commit that does not pair the serial, so a
/// window drawing at 240 fps gained 240 hooks a second until it closed. The
/// first commit with a serial is enough: it pairs the surface with a waiting
/// X11 window, or records the serial so the X11 side pairs through it later.
/// Denial installs this hook when the surface is created, before Xwayland
/// asks for its xwayland_shell role, so it runs before Smithay's.
pub(super) fn pass_each_serial_once(surface: &WlSurface) {
    add_pre_commit_hook::<RuntimeState, _>(surface, |_state, _display, surface| {
        with_states(surface, |states| {
            let mut cached = states.cached_state.get::<XWaylandShellCachedState>();
            let pending = cached.pending();
            let Some(serial) = pending.serial else {
                return;
            };
            let passed = states
                .data_map
                .get_or_insert_threadsafe(|| PassedXwaylandSerial(Mutex::new(None)));
            let mut passed = passed
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *passed == Some(serial) {
                pending.serial = None;
            } else {
                *passed = Some(serial);
            }
        });
    });
}

pub(super) fn surface_client_scale(surface: &WlSurface) -> Option<f64> {
    surface.client().and_then(|client| {
        client
            .get_data::<XWaylandClientData>()
            .map(|data| data.compositor_state.client_scale())
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum XWaylandScaleMode {
    Fractional,
    Integer,
}

impl XWaylandScaleMode {
    fn parse(value: Option<&OsStr>) -> Option<Self> {
        match value.and_then(OsStr::to_str).map(str::trim) {
            None | Some("") | Some("fractional") => Some(Self::Fractional),
            Some("integer") => Some(Self::Integer),
            Some(_) => None,
        }
    }
}

pub(super) fn scale_mode_from_environment() -> XWaylandScaleMode {
    let value = std::env::var_os(XWAYLAND_SCALE_MODE_ENV);
    match XWaylandScaleMode::parse(value.as_deref()) {
        Some(mode) => mode,
        None => {
            warn!(
                variable = XWAYLAND_SCALE_MODE_ENV,
                value = ?value,
                "ignored invalid Xwayland scale mode; expected fractional or integer"
            );
            XWaylandScaleMode::Fractional
        }
    }
}

pub(super) fn scale_for_engine(engine_scale_120: u32, mode: XWaylandScaleMode) -> u32 {
    let scale_120 = engine_scale_120.max(SCALE_BASE);
    match mode {
        XWaylandScaleMode::Fractional => scale_120,
        XWaylandScaleMode::Integer => scale_120.div_ceil(SCALE_BASE).saturating_mul(SCALE_BASE),
    }
}

pub(super) fn client_scale(scale_120: u32) -> f64 {
    f64::from(scale_120.max(SCALE_BASE)) / f64::from(SCALE_BASE)
}

fn scaled_dpi(scale_120: u32, integer_scale: u32) -> u32 {
    let numerator = u64::from(XWAYLAND_BASE_DPI).saturating_mul(u64::from(scale_120));
    let denominator = u64::from(SCALE_BASE).saturating_mul(u64::from(integer_scale.max(1)));
    let rounded = numerator.saturating_add(denominator / 2) / denominator;
    u32::try_from(rounded).unwrap_or(u32::MAX)
}

pub(super) fn dpi(scale_120: u32) -> u32 {
    scaled_dpi(scale_120.max(SCALE_BASE), 1)
}

fn gdk_window_scale(scale_120: u32) -> u32 {
    scale_120.max(SCALE_BASE) / SCALE_BASE
}

fn gdk_unscaled_dpi(scale_120: u32) -> u32 {
    scaled_dpi(scale_120.max(SCALE_BASE), gdk_window_scale(scale_120))
}

pub(super) fn publish_settings(
    xwm: &mut X11Wm,
    scale_120: u32,
    cursor_size: u32,
) -> Result<(), smithay::xwayland::xwm::SettingsError> {
    let xft_dpi = i32::try_from(dpi(scale_120).saturating_mul(1024)).unwrap_or(i32::MAX);
    let unscaled_dpi =
        i32::try_from(gdk_unscaled_dpi(scale_120).saturating_mul(1024)).unwrap_or(i32::MAX);
    let window_scale = i32::try_from(gdk_window_scale(scale_120)).unwrap_or(i32::MAX);
    let mut settings = vec![
        (
            "Gdk/WindowScalingFactor".to_owned(),
            XSettingValue::Integer(window_scale),
        ),
        (
            "Gdk/UnscaledDPI".to_owned(),
            XSettingValue::Integer(unscaled_dpi),
        ),
        (
            "Gtk/CursorThemeSize".to_owned(),
            XSettingValue::Integer(i32::try_from(cursor_size).unwrap_or(i32::MAX)),
        ),
        // XSettings is visible only to GTK's X11 backend. Publishing the XIM
        // arm here leaves native Wayland clients on GTK's automatic context.
        (
            "Gtk/IMModule".to_owned(),
            XSettingValue::String(
                crate::settings::x11_gtk_input_method_backend_fallback().to_owned(),
            ),
        ),
        ("Xft/DPI".to_owned(), XSettingValue::Integer(xft_dpi)),
    ];
    if crate::xcursor_sentinel::is_active() {
        settings.push((
            "Gtk/CursorThemeName".to_owned(),
            XSettingValue::String(crate::xcursor_sentinel::THEME_NAME.to_owned()),
        ));
    }
    xwm.set_xsettings(settings.into_iter())
}

/// Idle timeout before the `denial-x11-resources` worker exits so steady-state
/// sessions do not keep a thread parked for rare DPI changes.
const RESOURCE_DPI_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Qt's and Xlib's X11 clients take their DPI from `Xft.dpi` in the root
/// window's RESOURCE_MANAGER, not from XSETTINGS, so it carries the same DPI.
/// A single coalescing worker serializes updates so rapid scale changes never
/// race on RESOURCE_MANAGER or spawn unbounded OS threads, and exits after
/// inactivity so it uses zero threads at rest.
#[derive(Default)]
struct ResourceDpiSlot {
    pending: Option<(u32, u32)>,
    running: bool,
    closed: bool,
}

impl ResourceDpiSlot {
    fn queue(&mut self, display_number: u32, dpi: u32) {
        self.pending = Some((display_number, dpi));
    }

    fn take(&mut self) -> Option<(u32, u32)> {
        self.pending.take()
    }
}

#[derive(Default)]
struct ResourceDpiPublisher {
    shared: Arc<(Mutex<ResourceDpiSlot>, Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ResourceDpiPublisher {
    fn publish(&mut self, display_number: u32, dpi: u32) {
        let should_spawn = {
            let (lock, cvar) = &*self.shared;
            let mut slot = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.queue(display_number, dpi);
            if slot.running {
                cvar.notify_one();
                false
            } else {
                slot.running = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        // Reap any previous idle worker that already exited before spawning its
        // replacement so two workers never overlap on RESOURCE_MANAGER.
        if let Some(previous) = self.worker.take() {
            let _ = previous.join();
        }
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("denial-x11-resources".into())
            .spawn(move || {
                let (lock, cvar) = &*shared;
                loop {
                    let task = {
                        let mut slot = lock
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let mut deadline = None;
                        loop {
                            if let Some(task) = slot.take() {
                                break Some(task);
                            }
                            if slot.closed {
                                slot.running = false;
                                break None;
                            }
                            let until = *deadline
                                .get_or_insert_with(|| Instant::now() + RESOURCE_DPI_IDLE_TIMEOUT);
                            let Some(remaining) = until.checked_duration_since(Instant::now())
                            else {
                                slot.running = false;
                                break None;
                            };
                            let (guard, timeout) = cvar
                                .wait_timeout(slot, remaining)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            slot = guard;
                            if timeout.timed_out() && slot.pending.is_none() {
                                slot.running = false;
                                break None;
                            }
                        }
                    };
                    let Some(task) = task else {
                        break;
                    };
                    if let Err(error) = set_resource_dpi(task.0, task.1) {
                        warn!(
                            %error,
                            display_number = task.0,
                            "could not publish Xft.dpi to X11 resources"
                        );
                    }
                }
            }) {
            Ok(handle) => self.worker = Some(handle),
            Err(error) => {
                let (lock, _) = &*self.shared;
                let mut slot = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                slot.running = false;
                warn!(%error, "could not start the X11 resources thread");
            }
        }
    }
}

impl Drop for ResourceDpiPublisher {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut slot = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.closed = true;
            slot.pending = None;
            cvar.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn set_resource_dpi(
    display: u32,
    dpi: u32,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    let (connection, screen) = x11rb::connect(Some(&format!(":{display}")))?;
    let root = connection.setup().roots[screen].root;
    let current = connection
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            u32::MAX / 4,
        )?
        .reply()?;
    let resources = with_resource_dpi(&String::from_utf8_lossy(&current.value), dpi);
    connection.change_property8(
        PropMode::REPLACE,
        root,
        AtomEnum::RESOURCE_MANAGER,
        AtomEnum::STRING,
        resources.as_bytes(),
    )?;
    connection.flush()?;
    Ok(())
}

/// The resources with `Xft.dpi` set to `dpi`, others kept as they are.
fn with_resource_dpi(resources: &str, dpi: u32) -> String {
    let mut merged = String::with_capacity(resources.len() + 16);
    for line in resources
        .lines()
        .filter(|line| !line.trim_start().starts_with("Xft.dpi:"))
    {
        merged.push_str(line);
        merged.push('\n');
    }
    merged.push_str(&format!("Xft.dpi:\t{dpi}\n"));
    merged
}

impl super::WaylandFrontend {
    pub(super) fn set_xwayland_scale(
        &mut self,
        engine_scale_120: u32,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let Some(active) = self.xwayland.active.as_mut() else {
            return Ok(false);
        };
        let scale_120 = scale_for_engine(engine_scale_120, active.scale_mode);
        if scale_120 == active.scale_120 {
            return Ok(false);
        }

        active
            .client
            .get_data::<XWaylandClientData>()
            .ok_or("Xwayland client is missing compositor state")?
            .compositor_state
            .set_client_scale(client_scale(scale_120));
        active.scale_120 = scale_120;
        let app_scale_120 = active.app_scale_120();
        if let Some(xwm) = active.xwm.as_mut() {
            publish_settings(xwm, app_scale_120, self.settings.cursor_size())?;
            active
                .resource_dpi
                .publish(active.display, dpi(app_scale_120));
        }
        Ok(true)
    }

    pub(crate) fn publish_xwayland_settings(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let cursor_size = self.settings.cursor_size();
        if let Some(active) = self.xwayland.active.as_mut() {
            active.apps_scale = self.settings.apps_scale();
            let app_scale_120 = active.app_scale_120();
            if let Some(xwm) = active.xwm.as_mut() {
                publish_settings(xwm, app_scale_120, cursor_size)?;
                active
                    .resource_dpi
                    .publish(active.display, dpi(app_scale_120));
            }
        }
        Ok(())
    }

    pub(super) fn reconfigure_x11_for_scale(&self) -> Result<(), Box<dyn std::error::Error>> {
        for window in self.space.elements() {
            let Some(surface) = window.x11_surface() else {
                continue;
            };
            if !surface.is_override_redirect() {
                surface.configure(self.window_geometry_target(window))?;
            }
        }
        Ok(())
    }
}

/// Starts an Xwayland server and its event source, which starts the window
/// manager once the server is ready. `display` asks for that display number.
fn spawn_server(
    loop_handle: &LoopHandle<'static, RuntimeState>,
    display_handle: &DisplayHandle,
    display: Option<u32>,
    scale_120: u32,
    apps_scale: f64,
    cursor_size: u32,
) -> Result<(RegistrationToken, Client, u32), Box<dyn std::error::Error>> {
    let xwayland_args = [
        "-dpi".to_owned(),
        dpi(app_scale_120(scale_120, apps_scale)).to_string(),
    ];
    let mut environment = vec![(
        OsString::from("XCURSOR_SIZE"),
        OsString::from(cursor_size.to_string()),
    )];
    // Xwayland starts through this program, which clears the signal mask
    // calloop set in the thread Smithay forks from.
    environment.extend(crate::xwayland_exec::environment()?);
    if let Some(cursor_environment) = crate::xcursor_sentinel::environment() {
        environment.extend(
            cursor_environment
                .into_iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        );
    }

    // Smithay has no pre-exec hook here. Temporarily widen this spawning
    // thread, synchronized with our guard, so Xwayland gets the app domain.
    let (source, client) = crate::cpu_scheduling::with_application_affinity(|| {
        XWayland::spawn(
            display_handle,
            display,
            environment,
            xwayland_args,
            true,
            Stdio::null(),
            Stdio::null(),
            |_| {},
        )
    })?;
    client
        .get_data::<XWaylandClientData>()
        .expect("Xwayland client is missing compositor state")
        .compositor_state
        .set_client_scale(client_scale(scale_120));
    let xdisplay = source.display_number();
    let xwm_loop_handle = loop_handle.clone();
    let xwm_display_handle = display_handle.clone();
    let xwm_client = client.clone();
    let token = loop_handle.insert_source(source, move |event, _, state| match event {
        XWaylandEvent::Ready {
            x11_socket,
            display_number,
        } => match X11Wm::start_wm(
            xwm_loop_handle.clone(),
            &xwm_display_handle,
            x11_socket,
            xwm_client.clone(),
        ) {
            Ok(mut xwm) => {
                let Some(frontend) = state.wayland.as_mut() else {
                    error!(
                        display_number,
                        "Xwayland became ready without Wayland frontend state"
                    );
                    return;
                };
                let cursor_size = frontend.settings.cursor_size();
                let active = frontend
                    .xwayland
                    .active
                    .as_mut()
                    .expect("Xwayland became ready after being disabled");
                if let Err(error) = publish_settings(&mut xwm, active.app_scale_120(), cursor_size)
                {
                    error!(%error, "could not publish Xwayland settings");
                }
                let initial_dpi = dpi(active.app_scale_120());
                active.resource_dpi.publish(active.display, initial_dpi);
                active.xwm = Some(xwm);
                if let Some((shapes, source)) = start_frame_input(&xwm_loop_handle, active.display)
                {
                    active.frame_input = Some(shapes);
                    active.frame_input_source = Some(source);
                }
                match super::super::xembed_tray::XEmbedTray::start(OsString::from(format!(
                    ":{}",
                    active.display
                ))) {
                    Ok(tray) => active.xembed_tray = Some(tray),
                    Err(error) => {
                        warn!(%error, "could not start the XEmbed tray host")
                    }
                }
                info!(
                    display = %format_args!(":{display_number}"),
                    scale = client_scale(active.scale_120),
                    scale_mode = ?active.scale_mode,
                    dpi = dpi(active.app_scale_120()),
                    cursor_size,
                    "Xwayland is ready"
                );
                state.scene_sync.mark_dirty();
            }
            Err(error) => {
                error!(
                    %error,
                    display_number,
                    "could not start the Xwayland window manager"
                );
            }
        },
        XWaylandEvent::Error => {
            error!(
                display = %format_args!(":{xdisplay}"),
                "Xwayland exited during startup"
            );
        }
    })?;
    Ok((token, client, xdisplay))
}

/// Starts Xwayland again after it went away, on the same display number so
/// `DISPLAY` stays right for the session. The windows of the old server are
/// gone with it. A server that keeps exiting soon after it starts is left
/// stopped.
fn restart_xwayland(state: &mut RuntimeState) {
    restart_xwayland_attempt(state, 1);
}

fn restart_xwayland_attempt(state: &mut RuntimeState, attempt: u32) {
    if state.lifecycle.shutdown_reason().is_some() {
        return;
    }
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    let cursor_size = frontend.settings.cursor_size();
    let display_handle = frontend.display_handle.clone();
    let Some(active) = frontend.xwayland.active.as_mut() else {
        return;
    };
    if active.xwm.is_some() {
        return;
    }
    let uptime = active.started.elapsed();
    if uptime < XWAYLAND_RESTART_MIN_UPTIME {
        error!(
            uptime_ms = uptime.as_millis(),
            "Xwayland exited soon after starting; X11 apps stay unavailable until Denial restarts"
        );
        return;
    }
    // The old source holds the display's lock and socket.
    if let Some(source) = active.source.take() {
        active.loop_handle.remove(source);
    }
    match spawn_server(
        &active.loop_handle,
        &display_handle,
        Some(active.display),
        active.scale_120,
        active.apps_scale,
        cursor_size,
    ) {
        Ok((source, client, display_number)) => {
            active.source = Some(source);
            active.client = client;
            active.display = display_number;
            active.started = Instant::now();
            active.last_configure_geometry.clear();
            warn!(display = %format_args!(":{display_number}"), "restarted Xwayland");
        }
        // The old server may still hold the display's sockets while it exits,
        // after the window manager already saw its connection close.
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::AddrInUse)
                && attempt < XWAYLAND_RESTART_ATTEMPTS =>
        {
            debug!(%error, attempt, "the X11 display is still held; trying Xwayland again");
            let retry = active.loop_handle.insert_source(
                Timer::from_duration(XWAYLAND_RESTART_RETRY),
                move |_, _, state| {
                    restart_xwayland_attempt(state, attempt + 1);
                    TimeoutAction::Drop
                },
            );
            if let Err(error) = retry {
                error!(%error, "could not restart Xwayland; X11 apps stay unavailable until Denial restarts");
            }
        }
        Err(error) => {
            error!(%error, "could not restart Xwayland; X11 apps stay unavailable until Denial restarts");
        }
    }
}

fn window_for_x11(state: &RuntimeState, surface: &X11Surface) -> Option<Window> {
    state
        .wayland
        .as_ref()?
        .space
        .elements()
        .find(|window| window.x11_surface() == Some(surface))
        .cloned()
}

/// Starts copying X11 input regions onto window frames. Without it, windows
/// still work; only their click-through holes are lost.
fn start_frame_input(
    loop_handle: &LoopHandle<'static, RuntimeState>,
    display: u32,
) -> Option<(frame_input::FrameInputShapes, RegistrationToken)> {
    let (shapes, source) = match frame_input::FrameInputShapes::connect(display) {
        Ok(started) => started,
        Err(error) => {
            warn!(%error, "X11 windows keep no click-through regions");
            return None;
        }
    };
    let inserted = loop_handle.insert_source(source, |event, _, state| {
        let ChannelEvent::Msg(event) = event else {
            return;
        };
        let Some(shapes) = state.frontend_mut().xwayland.frame_input() else {
            return;
        };
        match shapes.handle(event) {
            Ok(Some(change)) => apply_click_through(state, change),
            Ok(None) => {}
            Err(error) => warn!(%error, "could not copy an X11 input region"),
        }
    });
    match inserted {
        Ok(source) => Some((shapes, source)),
        Err(error) => {
            warn!(%error, "X11 windows keep no click-through regions");
            None
        }
    }
}

/// A window that lets clicks through part of its rectangle is drawn without
/// Denial's frame; one that stops doing so gets it back.
fn apply_click_through(state: &mut RuntimeState, change: frame_input::ClickThroughChange) {
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    let Some(element) = frontend
        .space
        .elements()
        .find(|window| {
            window
                .x11_surface()
                .is_some_and(|surface| surface.window_id() == change.window)
        })
        .cloned()
    else {
        return;
    };
    if let Some(surface) = element.x11_surface() {
        super::managed_window::set_x11_click_through(surface, change.click_through);
    }
    // The frame decides the window's content geometry in a layout.
    frontend.reconcile_window_layout(&element);
    state.scene_sync.mark_dirty();
}

impl XWaylandState {
    fn frame_input(&mut self) -> Option<&mut frame_input::FrameInputShapes> {
        self.active.as_mut()?.frame_input.as_mut()
    }
}

fn root_surface_for_x11(surface: &X11Surface) -> Option<WlSurface> {
    surface.wl_surface()
}

fn initial_map_activates(override_redirect: bool) -> bool {
    !override_redirect
}

fn constrain_x11_size_to_output(
    mut geometry: Rectangle<i32, Logical>,
    output: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    geometry.size = Size::from((
        geometry.size.w.clamp(1, output.size.w.max(1)),
        geometry.size.h.clamp(1, output.size.h.max(1)),
    ));
    geometry
}

fn x11_monitor_geometry(
    geometry: Rectangle<i32, Logical>,
    physical_outputs: impl IntoIterator<Item = Rectangle<i32, Logical>>,
) -> Option<Rectangle<i32, Logical>> {
    let center = Point::from((
        geometry.loc.x.saturating_add(geometry.size.w / 2),
        geometry.loc.y.saturating_add(geometry.size.h / 2),
    ));
    super::choose_popup_output(physical_outputs, center, geometry)
}

fn initial_managed_x11_geometry(
    mut requested: Rectangle<i32, Logical>,
    output: Rectangle<i32, Logical>,
    anchor: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    if requested.size.w <= 0 || requested.size.h <= 0 {
        requested.size = Size::from((800, 600));
    }
    requested = constrain_x11_size_to_output(requested, output);
    centered_transient_geometry(requested.size, anchor, output)
}

fn map_x11_window(state: &mut RuntimeState, surface: X11Surface, override_redirect: bool) {
    if window_for_x11(state, &surface).is_some() {
        return;
    }
    if override_redirect && surface.class() == "denial-xembed-tray" {
        info!(
            window = surface.window_id(),
            "mapped the hidden XEmbed tray host"
        );
        return;
    }

    let geometry = surface.last_configure();
    let window = Window::new_x11_window(surface.clone());
    let (configured, restored_record) = {
        let frontend = state.frontend_mut();
        let (configured, restored_record) = if override_redirect {
            (geometry, None)
        } else {
            let transient_parent = surface.is_transient_for().and_then(|parent_id| {
                frontend.space.elements().find_map(|candidate| {
                    candidate
                        .x11_surface()
                        .filter(|candidate| candidate.window_id() == parent_id)
                        .map(|_| frontend.window_geometry_target(candidate))
                })
            });
            let pointer = Point::<i32, Logical>::from((
                frontend.pointer_location.x.floor() as i32,
                frontend.pointer_location.y.floor() as i32,
            ));
            let output = transient_parent
                .and_then(|parent| {
                    frontend
                        .output_for_geometry(parent)
                        .map(|entry| entry.logical_geometry)
                })
                .or_else(|| {
                    frontend
                        .outputs
                        .iter()
                        .find(|entry| entry.logical_geometry.contains(pointer))
                        .map(|entry| entry.logical_geometry)
                })
                .or_else(|| frontend.outputs.first().map(|entry| entry.logical_geometry))
                .unwrap_or(frontend.desktop_bounds);
            let initial =
                initial_managed_x11_geometry(geometry, output, transient_parent.unwrap_or(output));
            let placed = frontend
                .window_rule(&window)
                .and_then(|rule| frontend.rule_geometry(&rule, initial));
            let identity = WindowIdentity::x11(&surface.class());
            let restored = identity.and_then(|identity| {
                (transient_parent.is_none()
                    && placed.is_none()
                    && !frontend.window_layout_manages_geometry())
                .then(|| frontend.restored_placement_for_identity(&identity, output))
                .flatten()
                .map(|restored| (identity, restored))
            });
            match restored {
                Some((identity, mut restored)) => {
                    let minimum = surface.min_size().unwrap_or_else(|| Size::from((1, 1)));
                    let maximum = surface.max_size().unwrap_or_else(|| Size::from((0, 0)));
                    restored.geometry.size = Size::from((
                        constrain_dimension(restored.geometry.size.w, minimum.w, maximum.w),
                        constrain_dimension(restored.geometry.size.h, minimum.h, maximum.h),
                    ));
                    if let Some(output) = frontend.output_for_geometry(restored.geometry) {
                        restored.geometry =
                            clamp_window_geometry(restored.geometry, output.logical_geometry);
                    }
                    let target = frontend.apply_restored_window_state(
                        &window,
                        restored.geometry,
                        restored.state,
                    );
                    (target, Some((identity, restored)))
                }
                None => (placed.unwrap_or(initial), None),
            }
        };
        // Override-redirect surfaces are client-owned popups. Mapping one may
        // raise it visually, but must not clear the managed owner's active
        // state or publish the popup itself as the active desktop window.
        frontend.space.map_element(
            window.clone(),
            configured.loc,
            initial_map_activates(override_redirect),
        );
        frontend.update_window_output_membership(&window);
        if !override_redirect {
            frontend.announce_foreign_toplevel(&window);
            for candidate in frontend.space.elements() {
                let changed = candidate.set_activated(candidate == &window);
                if changed && let Some(toplevel) = candidate.toplevel() {
                    toplevel.send_pending_configure();
                }
            }
        }
        (configured, restored_record)
    };

    if let Some((identity, restored)) = restored_record.as_ref() {
        info!(
            backend = ?identity.backend(),
            app_id = identity.app_id(),
            x = configured.loc.x,
            y = configured.loc.y,
            width = configured.size.w,
            height = configured.size.h,
            maximized = restored.state.maximized,
            fullscreen = restored.state.fullscreen,
            "restored saved window placement"
        );
    }

    if !override_redirect && let Err(error) = surface.configure(configured) {
        warn!(%error, window = surface.window_id(), "could not configure a new X11 window");
    }
    if !override_redirect {
        // Publish the compositor's bounded geometry immediately. The game's
        // first buffer may still have virtual-desktop dimensions until it
        // handles ConfigureNotify; exposing that stale size to Flutter makes
        // the window span both monitors for at least one scene generation.
        state
            .frontend_mut()
            .set_window_geometry_target(&window, configured);
        import_x11_above(state.frontend_mut(), &surface);
        let opened_away = assign_x11_by_rule(state.frontend_mut(), &window);
        state.frontend_mut().reconcile_window_layout(&window);
        state.frontend_mut().configure_mobile_window(&window);
        if let Some((_, restored)) = restored_record {
            queue_restored_window_state(state, &window, restored, configured);
        }
        import_x11_client_state(state, &window, &surface);

        let keyboard = state
            .frontend()
            .seat
            .get_keyboard()
            .expect("seat has no keyboard");
        request_keyboard_focus(
            state,
            &keyboard,
            Some(KeyboardFocusTarget::X11(surface.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        if let Some(window_id) = state.wayland.as_ref().and_then(|frontend| {
            surface
                .wl_surface()
                .and_then(|root| frontend.surface_id(&root))
        }) {
            state
                .window_events
                .pending
                .push(PendingWindowEvent::Activated(window_id));
        }
        // Last: a window opened on a hidden workspace gives the focus back.
        if let Some(opened) = opened_away {
            super::window_rules::settle(state, opened);
        }
        state.frontend_mut().sync_window_suspended(&window);
    }
    state.scene_sync.mark_dirty();
    info!(
        window = surface.window_id(),
        override_redirect,
        title = surface.title(),
        class = surface.class(),
        "mapped X11 window"
    );
}

/// A client's own `_NET_WM_STATE_ABOVE` request pins or unpins its window
/// like the user's shortcut, without taking focus.
fn set_x11_above(state: &mut RuntimeState, surface: &X11Surface, above: bool) {
    if surface.is_override_redirect() {
        return;
    }
    // Before the pin, whose layout reconcile reads it for the frame.
    let asks_changed = super::managed_window::note_x11_asks_above(surface, above);
    let window = window_for_x11(state, surface);
    let frontend = state.frontend_mut();
    let window_id = surface
        .wl_surface()
        .and_then(|root| frontend.surface_id(&root));
    match (window, window_id) {
        (Some(window), Some(window_id)) => {
            if frontend.set_window_pinned(window_id, Some(&window), above, false) {
                state.scene_sync.mark_dirty();
            } else if asks_changed {
                frontend.reconcile_window_layout(&window);
                state.scene_sync.mark_dirty();
            }
        }
        // Not shown yet: keep the state on the X11 side, where the window's
        // map or surface association picks it up.
        _ => {
            if let Err(error) = surface.set_above(above) {
                warn!(%error, window = surface.window_id(), "could not set an X11 window's pin");
            }
        }
    }
}

/// Applies the fullscreen or maximized state an X11 window set before it was
/// mapped, once it is both mapped and joined to its Wayland surface, the later
/// of the two. EWMH lets a client set `_NET_WM_STATE` before mapping; games
/// and Steam's Big Picture start fullscreen that way and send no request
/// afterwards, so without this they kept a normal window under the shell's
/// bar. The window's first geometry becomes the one it returns to.
fn import_x11_client_state(state: &mut RuntimeState, window: &Window, surface: &X11Surface) {
    let Some(root) = surface.wl_surface() else {
        return;
    };
    let request = if surface.is_fullscreen() {
        ManagedClientStateRequest::Fullscreen(None)
    } else if surface.is_maximized() {
        ManagedClientStateRequest::Maximize
    } else {
        return;
    };
    let current = state.frontend().window_geometry_target(window);
    if current.size.w > 0 && current.size.h > 0 {
        store_client_restore_geometry(state, &root, current);
    }
    info!(
        window = surface.window_id(),
        fullscreen = surface.is_fullscreen(),
        "applying the state an X11 window set before it was mapped"
    );
    apply_managed_client_state_request(state, window, request);
}

/// Pins a window that asked to stay above before it was shown, once it has
/// its window id. Runs before the window's layout reconcile, which then
/// floats it. Only ever pins: a pin the window already holds stays.
fn import_x11_above(frontend: &mut super::WaylandFrontend, surface: &X11Surface) {
    if surface.is_override_redirect() || !surface.is_above() {
        return;
    }
    if let Some(window_id) = surface
        .wl_surface()
        .and_then(|root| frontend.surface_id(&root))
    {
        frontend
            .window_registry
            .ensure(super::WindowId::new(window_id))
            .pinned = true;
    }
}

/// Gives an X11 window what its rule says, once it has its window id.
fn assign_x11_by_rule(
    frontend: &mut super::WaylandFrontend,
    window: &Window,
) -> Option<super::window_rules::OpenedAway> {
    let rule = frontend.window_rule(window)?;
    frontend.assign_by_rule(window, &rule)
}

fn unmap_x11_window(state: &mut RuntimeState, surface: &X11Surface) {
    let Some(window) = window_for_x11(state, surface) else {
        return;
    };
    let keyboard = state
        .frontend()
        .seat
        .get_keyboard()
        .expect("seat has no keyboard");
    let was_focused = matches!(
        keyboard.current_focus(),
        Some(KeyboardFocusTarget::X11(ref focused)) if focused == surface
    );
    let next_focus = {
        let frontend = state.frontend_mut();
        frontend.invalidate_window_input_routes(&window);
        let was_layout_managed = frontend.window_is_layout_managed(&window);
        frontend.remove_window_from_layout(&window, true);
        if !was_layout_managed {
            frontend.remember_window_placement(&window);
        }
        if let Some(root) = frontend.window_root_surface(&window) {
            frontend.forget_minimized_window(&root.id());
            frontend.remove_foreign_toplevel(&root);
            frontend.remove_window_output_membership(&root);
        }
        frontend.space.unmap_elem(&window);
        if was_focused {
            let next = frontend
                .space
                .elements()
                .rfind(|candidate| {
                    candidate
                        .x11_surface()
                        .is_none_or(|x11| !x11.is_override_redirect())
                })
                .cloned();
            for candidate in frontend.space.elements() {
                let changed = candidate.set_activated(next.as_ref() == Some(candidate));
                if changed && let Some(toplevel) = candidate.toplevel() {
                    toplevel.send_pending_configure();
                }
            }
            next.and_then(|window| frontend.keyboard_focus_for_window(&window))
        } else {
            None
        }
    };
    if !surface.is_override_redirect()
        && let Err(error) = surface.set_mapped(false)
    {
        warn!(%error, window = surface.window_id(), "could not unmap X11 window");
    }
    if was_focused {
        let next_window_id = next_focus.as_ref().and_then(|focus| {
            let root = focus.wl_surface()?;
            state
                .wayland
                .as_ref()
                .and_then(|frontend| frontend.surface_id(&root))
        });
        request_keyboard_focus(state, &keyboard, next_focus, SERIAL_COUNTER.next_serial());
        if let Some(window_id) = next_window_id {
            state
                .window_events
                .pending
                .push(PendingWindowEvent::Activated(window_id));
        }
    }
    state.scene_sync.mark_dirty();
}

impl XWaylandShellHandler for RuntimeState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self
            .frontend_mut()
            .xwayland
            .active
            .as_mut()
            .expect("Xwayland shell requested while Xwayland is disabled")
            .shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        super::managed_window::note_x11_first_shown(&surface);
        super::managed_window::refresh_x11_own_shape(&surface);
        let frontend = self.frontend_mut();
        let stable_id = frontend.register_window(&wl_surface).get();
        let mapped_window = {
            frontend
                .space
                .elements()
                .find(|window| window.x11_surface() == Some(&surface))
                .cloned()
        };
        let mut opened_away = None;
        if let Some(window) = mapped_window.as_ref() {
            // Xwayland may map the X11 window before its wl_surface becomes
            // associated. The initial map cannot index a root surface in that
            // ordering, so finish the one-time membership update here.
            frontend.update_window_output_membership(window);
            if !surface.is_override_redirect() {
                frontend.announce_foreign_toplevel(window);
            }
            import_x11_above(frontend, &surface);
            if !surface.is_override_redirect() {
                opened_away = assign_x11_by_rule(frontend, window);
            }
            frontend.reconcile_window_layout(window);
            frontend.configure_mobile_window(window);
        }
        let focused = matches!(
            frontend
                .seat
                .get_keyboard()
                .and_then(|keyboard| keyboard.current_focus()),
            Some(KeyboardFocusTarget::X11(ref candidate)) if candidate == &surface
        );
        debug!(
            window = surface.window_id(),
            surface = ?wl_surface.id(),
            "associated X11 window with Wayland surface"
        );
        if let Some(window) = mapped_window.as_ref()
            && !surface.is_override_redirect()
        {
            import_x11_client_state(self, window, &surface);
        }
        if focused {
            self.window_events
                .pending
                .push(PendingWindowEvent::Activated(stable_id));
        }
        if let Some(opened) = opened_away {
            super::window_rules::settle(self, opened);
        }
        if let Some(window) = mapped_window.as_ref()
            && !surface.is_override_redirect()
        {
            self.frontend_mut().sync_window_suspended(window);
        }
        self.scene_sync.mark_dirty();
    }
}

impl XWaylandKeyboardGrabHandler for RuntimeState {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<KeyboardFocusTarget> {
        let frontend = self.wayland.as_ref()?;
        let window = frontend.window_for_root_surface(surface)?;
        frontend.keyboard_focus_for_window(&window)
    }
}

impl XwmHandler for RuntimeState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.frontend_mut()
            .xwayland
            .active
            .as_mut()
            .expect("Xwayland handler requested while Xwayland is disabled")
            .xwm
            .as_mut()
            .expect("missing Xwayland window manager")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(error) = window.set_mapped(true) {
            warn!(%error, window = window.window_id(), "could not grant X11 map request");
            return;
        }
        if let Some(frame) = window.mapped_window_id()
            && let Some(shapes) = self.frontend_mut().xwayland.frame_input()
        {
            let size = window.geometry().size;
            let size = (
                u16::try_from(size.w).unwrap_or(u16::MAX),
                u16::try_from(size.h).unwrap_or(u16::MAX),
            );
            if let Err(error) = shapes.follow(window.window_id(), frame, size) {
                warn!(%error, window = window.window_id(), "could not follow an X11 input region");
            }
        }
        map_x11_window(self, window, false);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        map_x11_window(self, window, true);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(active) = self.frontend_mut().xwayland.active.as_mut() {
            active.last_configure_geometry.remove(&window.window_id());
            if let Some(shapes) = active.frame_input.as_mut() {
                shapes.forget(window.window_id());
            }
        }
        // Mapped again, it is followed afresh and reported only if it lets
        // clicks through then.
        super::managed_window::set_x11_click_through(&window, false);
        unmap_x11_window(self, &window);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(active) = self.frontend_mut().xwayland.active.as_mut() {
            active.last_configure_geometry.remove(&window.window_id());
            if let Some(shapes) = active.frame_input.as_mut() {
                shapes.forget(window.window_id());
            }
        }
        unmap_x11_window(self, &window);
        if let Some(root) = root_surface_for_x11(&window) {
            self.frontend_mut().remove_surface_state(&root, false);
        }
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _x: Option<i32>,
        _y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let element = window_for_x11(self, &window);
        let geometry_authoritative = element
            .as_ref()
            .is_some_and(|element| self.frontend().window_geometry_authoritative(element));
        let mut geometry = element.as_ref().map_or_else(
            || window.last_configure(),
            |element| self.frontend().window_geometry_target(element),
        );
        let layout_managed = element
            .as_ref()
            .is_some_and(|element| self.frontend().window_is_layout_managed(element));
        if geometry_authoritative || layout_managed {
            if let Some(element) = element {
                self.frontend_mut()
                    .reassert_window_geometry_target(&element);
            }
            self.scene_sync.mark_dirty();
            return;
        }
        if let Some(width) = width {
            geometry.size.w = i32::try_from(width).unwrap_or(i32::MAX).clamp(1, 16_384);
        }
        if let Some(height) = height {
            geometry.size.h = i32::try_from(height).unwrap_or(i32::MAX).clamp(1, 16_384);
        }
        if let Some(element) = element {
            let output_geometry = {
                let frontend = self.frontend();
                x11_monitor_geometry(
                    frontend.window_geometry_target(&element),
                    frontend.outputs.iter().map(|entry| entry.logical_geometry),
                )
            };
            if let Some(output_geometry) = output_geometry {
                if window.is_fullscreen() || window.is_maximized() {
                    geometry = output_geometry;
                } else {
                    geometry = constrain_x11_size_to_output(geometry, output_geometry);
                }
            }
            self.frontend_mut()
                .set_window_geometry_target(&element, geometry);
        } else if let Err(error) = window.configure(geometry) {
            warn!(%error, window = window.window_id(), "could not grant unmapped X11 configure request");
        }
        self.scene_sync.mark_dirty();
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        let Some(element) = window_for_x11(self, &window) else {
            return;
        };
        let frontend = self.frontend_mut();
        let previous_location = frontend.space.element_location(&element);
        let previous_geometry = frontend
            .xwayland
            .active
            .as_mut()
            .and_then(|active| active.last_configure_geometry.insert(window.window_id(), geometry));
        if window.is_override_redirect() {
            if previous_location == Some(geometry.loc) && previous_geometry == Some(geometry) {
                return;
            }
            // Override-redirect geometry belongs to the client. Menus, combo
            // boxes and other popup surfaces must follow it exactly.
            frontend
                .space
                .map_element(element.clone(), geometry.loc, false);
        } else {
            // ConfigureNotify also follows compositor-issued X11 configures.
            // Feeding that notification back into Space gives the client a
            // second location authority and makes moves drift by frame extents
            // or by a stale pre-grab coordinate. Managed placement is always
            // owned by the compositor.
            let target = frontend.window_geometry_target(&element);
            if previous_location == Some(target.loc)
                && (previous_geometry == Some(geometry) || geometry == target)
            {
                return;
            }
            if previous_location != Some(target.loc) {
                frontend.space.relocate_element(&element, target.loc);
            }
        }
        frontend.update_window_output_membership(&element);
        frontend.refresh_image_copy_constraints_if_changed();
        self.scene_sync.mark_dirty();
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if !x11_property_affects_scene(property) {
            return;
        }
        if matches!(property, WmWindowProperty::MotifHints) {
            super::managed_window::refresh_x11_own_shape(&window);
        }
        let Some(element) = window_for_x11(self, &window) else {
            return;
        };
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class) {
            self.frontend_mut().update_foreign_toplevel(&element);
        }
        if matches!(property, WmWindowProperty::Hints) {
            let urgent = window.hints().is_some_and(|hints| hints.urgent);
            if urgent && self.frontend_mut().set_wants_attention(&element, true) {
                self.scene_sync.mark_dirty();
            }
            return;
        }
        if x11_property_affects_layout(property) {
            self.frontend_mut().reconcile_window_layout(&element);
            self.scene_sync.mark_dirty();
            return;
        }
        let window_id = {
            let frontend = self.frontend();
            frontend
                .window_root_surface(&element)
                .and_then(|root| frontend.surface_id(&root))
        };
        if let Some(window_id) = window_id {
            self.scene_sync.mark_window_dirty(window_id);
        } else {
            self.scene_sync.mark_dirty();
        }
    }

    fn demands_attention_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(element) = window_for_x11(self, &window)
            && self.frontend_mut().set_wants_attention(&element, true)
        {
            let _ = window.set_demands_attention(true);
            self.scene_sync.mark_dirty();
        }
    }

    fn undemands_attention_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(element) = window_for_x11(self, &window)
            && self.frontend_mut().set_wants_attention(&element, false)
        {
            let _ = window.set_demands_attention(false);
            self.scene_sync.mark_dirty();
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window) = window_for_x11(self, &window) {
            apply_managed_client_state_request(self, &window, ManagedClientStateRequest::Maximize);
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window) = window_for_x11(self, &window) {
            apply_managed_client_state_request(
                self,
                &window,
                ManagedClientStateRequest::Unmaximize,
            );
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window) = window_for_x11(self, &window) {
            apply_managed_client_state_request(
                self,
                &window,
                ManagedClientStateRequest::Fullscreen(None),
            );
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window) = window_for_x11(self, &window) {
            apply_managed_client_state_request(
                self,
                &window,
                ManagedClientStateRequest::Unfullscreen,
            );
        }
    }

    fn above_request(&mut self, _xwm: XwmId, _window: X11Surface) {
        set_x11_above(self, &_window, true);
    }

    fn unabove_request(&mut self, _xwm: XwmId, _window: X11Surface) {
        set_x11_above(self, &_window, false);
    }

    fn minimize_request(&mut self, _xwm: XwmId, _window: X11Surface) {
        if let Some(window) = window_for_x11(self, &_window) {
            apply_managed_minimize(self, &window, true);
        }
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window) = window_for_x11(self, &window) {
            apply_managed_minimize(self, &window, false);
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32, edge: ResizeEdge) {
        let Some(element) = window_for_x11(self, &window) else {
            return;
        };
        if !managed_client_grab_allowed(self, &element) {
            return;
        }
        let pointer = self
            .frontend()
            .seat
            .get_pointer()
            .expect("seat has no pointer");
        if pointer_grab_drives_window(&pointer, &element) {
            debug!(
                window = window.window_id(),
                "ignored repeated X11 resize during an active grab"
            );
            return;
        }
        let Some(press) = WindowPress::on_window(self, &element) else {
            debug!(
                window = window.window_id(),
                "ignored X11 resize without a pointer grab or a finger on the window"
            );
            return;
        };
        let geometry = self.frontend().window_geometry_target(&element);
        queue_window_placement(
            self,
            &element,
            geometry,
            WindowPlacementPhase::Begin,
            WindowPlacementChange::Resize,
        );
        self.frontend()
            .prepare_window_interactive_resize(&element, geometry.size, false);
        press.start_grab(self, SERIAL_COUNTER.next_serial(), |start_data| {
            ResizeSurfaceGrab::new(
                start_data,
                element,
                ResizeEdges::from_x11(edge),
                geometry.loc,
                geometry.size,
            )
        });
        self.scene_sync.mark_dirty();
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        let Some(element) = window_for_x11(self, &window) else {
            return;
        };
        if !managed_client_move_grab_allowed(self, &element) {
            return;
        }
        let pointer = self
            .frontend()
            .seat
            .get_pointer()
            .expect("seat has no pointer");
        if pointer_grab_drives_window(&pointer, &element) {
            debug!(
                window = window.window_id(),
                "ignored repeated X11 move during an active grab"
            );
            return;
        }
        let Some(press) = WindowPress::on_window(self, &element) else {
            debug!(
                window = window.window_id(),
                "ignored X11 move without a pointer grab or a finger on the window"
            );
            return;
        };
        let (initial_location, pending_restore) = {
            let frontend = self.frontend();
            (
                frontend
                    .space
                    .element_location(&element)
                    .unwrap_or_default(),
                deferred_move_restore(frontend, &element),
            )
        };
        // Flutter follows a native move through a retained paint translation
        // that is enabled only by this begin packet. Without it, every update
        // during the grab stays invisible until the end packet commits.
        if pending_restore.is_none() {
            self.frontend_mut().queue_drag_position(press.location());
            let geometry = self.frontend().window_geometry_target(&element);
            queue_window_placement(
                self,
                &element,
                geometry,
                WindowPlacementPhase::Begin,
                WindowPlacementChange::Move,
            );
        }
        press.start_grab(self, SERIAL_COUNTER.next_serial(), |start_data| {
            MoveSurfaceGrab::new(start_data, element, initial_location, pending_restore)
        });
        self.scene_sync.mark_dirty();
    }

    fn active_window_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _timestamp: u32,
        _currently_active_window: Option<X11Surface>,
    ) {
        if !self.client_activation_permitted() {
            debug!(
                window = window.window_id(),
                "rejected X11 activation while locked"
            );
            return;
        }
        let Some(window) = window_for_x11(self, &window) else {
            return;
        };
        if activate_window(self, &window, SERIAL_COUNTER.next_serial()) {
            debug!("honored X11 active-window request");
        }
    }

    fn allow_selection_access(&mut self, xwm: XwmId, _selection: SelectionTarget) -> bool {
        if self.secure_session_locked() {
            return false;
        }
        self.wayland
            .as_ref()
            .and_then(|frontend| frontend.seat.get_keyboard())
            .and_then(|keyboard| keyboard.current_focus())
            .and_then(|focus| focus.wl_surface().map(|surface| surface.into_owned()))
            .and_then(|surface| {
                self.wayland.as_ref()?.space.elements().find_map(|window| {
                    let x11 = window.x11_surface()?;
                    (x11.wl_surface().as_ref() == Some(&surface)).then(|| x11.xwm_id())
                })
            })
            .flatten()
            == Some(xwm)
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if self.secure_session_locked() {
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                let retained_item_id =
                    current_data_device_selection_userdata(&self.frontend().seat)
                        .and_then(|selection| selection.history_item_id());
                if let Some(item_id) = retained_item_id {
                    super::clipboard_io::send_retained_selection(self, item_id, &mime_type, fd);
                    return;
                }
                if let Err(error) =
                    request_data_device_client_selection(&self.frontend().seat, mime_type, fd)
                {
                    error!(%error, "could not send Wayland clipboard data to Xwayland");
                }
            }
            SelectionTarget::Primary => {
                if let Err(error) =
                    request_primary_client_selection(&self.frontend().seat, mime_type, fd)
                {
                    debug!(%error, "could not send Wayland primary selection data to Xwayland");
                }
            }
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if self.secure_session_locked() {
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                super::clipboard_io::observe_selection(
                    self,
                    super::clipboard_io::CaptureOwner::Xwayland,
                    &mime_types,
                );
                let frontend = self.frontend();
                set_data_device_selection(
                    &frontend.display_handle,
                    &frontend.seat,
                    mime_types,
                    super::super::clipboard::ClipboardSelection::Xwayland,
                );
            }
            SelectionTarget::Primary => {
                super::clipboard_io::observe_primary_selection(
                    self,
                    super::clipboard_io::CaptureOwner::Xwayland,
                    &mime_types,
                );
                let frontend = self.frontend();
                set_primary_selection(
                    &frontend.display_handle,
                    &frontend.seat,
                    mime_types,
                    super::super::clipboard::ClipboardSelection::Xwayland,
                );
            }
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        if self.secure_session_locked() {
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                let xwayland_owned = self
                    .wayland
                    .as_ref()
                    .and_then(|frontend| current_data_device_selection_userdata(&frontend.seat))
                    .is_some_and(|selection| selection.is_xwayland());
                if xwayland_owned {
                    super::clipboard_io::observe_selection(
                        self,
                        super::clipboard_io::CaptureOwner::Xwayland,
                        &[],
                    );
                    let frontend = self.frontend();
                    clear_data_device_selection(&frontend.display_handle, &frontend.seat);
                }
            }
            SelectionTarget::Primary => {
                let xwayland_owned = self
                    .wayland
                    .as_ref()
                    .and_then(|frontend| current_primary_selection_userdata(&frontend.seat))
                    .is_some_and(|selection| selection.is_xwayland());
                if xwayland_owned {
                    super::clipboard_io::observe_primary_selection(
                        self,
                        super::clipboard_io::CaptureOwner::Xwayland,
                        &[],
                    );
                    let frontend = self.frontend();
                    clear_primary_selection(&frontend.display_handle, &frontend.seat);
                }
            }
        }
    }

    fn disconnected(&mut self, _xwm: XwmId) {
        warn!("lost the Xwayland window-manager connection");
        let Some(active) = self
            .wayland
            .as_mut()
            .and_then(|frontend| frontend.xwayland.active.as_mut())
        else {
            return;
        };
        active.xwm = None;
        active.frame_input = None;
        if let Some(source) = active.frame_input_source.take() {
            active.loop_handle.remove(source);
        }
        {
            active.xembed_tray = None;
        }
        let loop_handle = active.loop_handle.clone();
        // The server's windows went with it: take them off the desktop.
        let windows = self
            .frontend()
            .space
            .elements()
            .filter_map(|window| window.x11_surface().cloned())
            .collect::<Vec<_>>();
        for window in windows {
            unmap_x11_window(self, &window);
            if let Some(root) = root_surface_for_x11(&window) {
                self.frontend_mut().remove_surface_state(&root, false);
            }
        }
        // Not from inside the window manager's own teardown.
        loop_handle.insert_idle(restart_xwayland);
    }
}

const fn x11_property_affects_layout(property: WmWindowProperty) -> bool {
    matches!(
        property,
        WmWindowProperty::NormalHints
            | WmWindowProperty::TransientFor
            | WmWindowProperty::WindowType
            | WmWindowProperty::MotifHints
    )
}

const fn x11_property_affects_scene(property: WmWindowProperty) -> bool {
    matches!(
        property,
        WmWindowProperty::Title
            | WmWindowProperty::Class
            | WmWindowProperty::Hints
            | WmWindowProperty::NormalHints
            | WmWindowProperty::TransientFor
            | WmWindowProperty::WindowType
            | WmWindowProperty::MotifHints
            | WmWindowProperty::Opacity
    )
}

#[cfg(test)]
mod tests {
    use super::{
        ResourceDpiSlot, WmWindowProperty, initial_map_activates, with_resource_dpi,
        x11_property_affects_scene,
    };

    #[test]
    fn resource_dpi_replaces_its_line_and_keeps_the_others() {
        assert_eq!(with_resource_dpi("", 144), "Xft.dpi:\t144\n");
        assert_eq!(
            with_resource_dpi("Xcursor.size:\t32\nXft.dpi:\t96\n", 192),
            "Xcursor.size:\t32\nXft.dpi:\t192\n"
        );
    }

    #[test]
    fn resource_dpi_slot_coalesces_rapid_updates_to_latest() {
        let mut slot = ResourceDpiSlot::default();
        slot.queue(0, 96);
        slot.queue(0, 144);
        slot.queue(0, 192);
        assert_eq!(slot.take(), Some((0, 192)));
        assert_eq!(slot.take(), None);
    }

    #[test]
    fn x11_property_filter_ignores_unexposed_atoms() {
        assert!(x11_property_affects_scene(WmWindowProperty::Title));
        assert!(x11_property_affects_scene(WmWindowProperty::Class));
        assert!(x11_property_affects_scene(WmWindowProperty::Hints));
        assert!(x11_property_affects_scene(WmWindowProperty::NormalHints));
        assert!(x11_property_affects_scene(WmWindowProperty::TransientFor));
        assert!(x11_property_affects_scene(WmWindowProperty::WindowType));
        assert!(x11_property_affects_scene(WmWindowProperty::MotifHints));
        assert!(x11_property_affects_scene(WmWindowProperty::Opacity));
        assert!(!x11_property_affects_scene(WmWindowProperty::Protocols));
        assert!(!x11_property_affects_scene(WmWindowProperty::StartupId));
        assert!(!x11_property_affects_scene(WmWindowProperty::Pid));
        assert!(!x11_property_affects_scene(WmWindowProperty::FrameExtents));
        assert!(!x11_property_affects_scene(WmWindowProperty::Other(42)));
    }

    #[test]
    fn override_redirect_mapping_does_not_take_activation() {
        assert!(initial_map_activates(false));
        assert!(!initial_map_activates(true));
    }
}
