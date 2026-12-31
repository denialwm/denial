use std::collections::VecDeque;
use std::error::Error;
use std::ffi::{CStr, OsStr, OsString};
use std::fmt;
use std::io;
use std::mem::MaybeUninit;
use std::num::NonZeroU64;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use crate::DEFAULT_QT_QPA_PLATFORMTHEME;
use crate::settings::{
    ApplicationEnvironment, DEFAULT_CURSOR_SIZE, load_application_environment, load_cursor_size,
    validate_desktop_file_id,
};
use crate::x11_input_method::discover_xim_modifier;

pub const CHANNEL: &CStr = c"denial/system_command";
/// To the shell: [`LaunchEnd::packet`].
pub(super) const LAUNCH_END_CHANNEL: &CStr = c"denial/launch_end";

const HEADER_SIZE: usize = 1 + size_of::<u64>() + size_of::<u32>();
const MAX_PACKET_SIZE: usize = 64 * 1024;
const MAX_ARGUMENTS: usize = 64;
const MAX_ARGUMENT_SIZE: usize = 4096;
const MAX_TRACKED_APPLICATIONS: usize = 64;
const MAX_PENDING_APPLICATION_LAUNCHES: usize = 64;
/// How often the reaper checks a child it could not open a pidfd for.
const REAPER_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// How long the shell waits for a launched application's window at most
/// (`_launchRequestTimeout`). A program that ends later tells it nothing.
const LAUNCH_WINDOW_WAIT: Duration = Duration::from_secs(15);
/// Programs that ask a service for an application and end while it still
/// starts.
const SERVICE_CLIENTS: &[&str] = &[
    "busctl",
    "dbus-send",
    "droidloomctl",
    "gapplication",
    "gdbus",
    "gtk-launch",
    "systemd-run",
    "waydroid",
];
const LAUNCH_APPLICATION: u8 = 0;
const LAUNCH_DESKTOP_APPLICATION: u8 = 1;
const TAKE_SCREENSHOT: u8 = 2;
const LOGOUT: u8 = 3;
const SCREENSHOT_PREPARED: u8 = 4;
const CANCEL_SCREENSHOT: u8 = 5;
const RESTART: u8 = 6;

// Never pass connection selectors inherited from a parent/nested compositor
// to applications. WAYLAND_DISPLAY is installed explicitly below; all other
// compositor/GPU bootstrap choices belong only to deniald.
const APPLICATION_ENVIRONMENT_REMOVALS: &[&str] = &[
    "DENIAL_CPU_PLACEMENT",
    "DENIAL_BIG_CPUS",
    "DENIAL_LITTLE_CPUS",
    denial_core::cpu_affinity::APPLICATION_CPUS_ENV,
    "AQ_DRM_DEVICES",
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    "WLR_DRM_DEVICES",
    "WLR_RENDERER",
    "GBM_BACKEND",
    "LIBSEAT_BACKEND",
    "WAYLAND_SOCKET",
    "DISPLAY",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "SWAYSOCK",
    "I3SOCK",
    "NIRI_SOCKET",
    "RIVER_SOCKET",
    "WAYFIRE_SOCKET",
    "XDG_ACTIVATION_TOKEN",
    "DESKTOP_STARTUP_ID",
    "NOTIFY_SOCKET",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "LISTEN_PID",
    "SYSTEMD_EXEC_PID",
    "DENIAL_NO_RT",
    "DENIAL_NO_VULKAN",
    "DENIAL_GPU_CACHE_DIR",
    "DENIAL_INTERNAL_MESA_SHADER_CACHE",
    "DENIAL_LAUNCH_REQUEST_ID",
    "DENIA_LAUNCH_REQUEST_ID",
    "DENIAL_SOCKET",
    // This is useful for keeping compositor diagnostics machine-readable, but
    // it must not silently disable color in applications launched by Denial.
    "NO_COLOR",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenshotRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenshotRequest {
    pub request_id: Option<NonZeroU64>,
    pub region: Option<ScreenshotRegion>,
}

#[derive(Debug, PartialEq)]
enum Request {
    LaunchApplication {
        arguments: Vec<String>,
        desktop_file_id: Option<String>,
        launch_request_id: Option<NonZeroU64>,
    },
    Screenshot(ScreenshotRequest),
    ScreenshotPrepared(NonZeroU64),
    CancelScreenshot(NonZeroU64),
    Logout,
    Restart,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct PendingApplicationLaunch {
    arguments: Vec<String>,
    desktop_file_id: Option<String>,
    launch_request_id: Option<NonZeroU64>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum DecodeError {
    InvalidPacketSize(usize),
    TooManyArguments(u32),
    TruncatedArgumentLength(usize),
    InvalidArgumentSize { index: usize, size: u32 },
    TruncatedArgument { index: usize },
    ArgumentContainsNul(usize),
    ArgumentIsNotUtf8(usize),
    TrailingBytes,
    LaunchHasNoArguments,
    DesktopLaunchHasNoIdentity,
    InvalidDesktopFileId,
    ScreenshotArgumentCount(usize),
    InvalidScreenshotRegion,
    InvalidScreenshotRequestId,
    UnexpectedLaunchMetadata,
    UnsupportedCommand(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPacketSize(size) => write!(formatter, "invalid packet size {size}"),
            Self::TooManyArguments(count) => write!(formatter, "too many arguments: {count}"),
            Self::TruncatedArgumentLength(index) => {
                write!(formatter, "argument {index} has a truncated length")
            }
            Self::InvalidArgumentSize { index, size } => {
                write!(formatter, "argument {index} has invalid size {size}")
            }
            Self::TruncatedArgument { index } => {
                write!(formatter, "argument {index} is truncated")
            }
            Self::ArgumentContainsNul(index) => {
                write!(formatter, "argument {index} contains NUL")
            }
            Self::ArgumentIsNotUtf8(index) => {
                write!(formatter, "argument {index} is not UTF-8")
            }
            Self::TrailingBytes => formatter.write_str("packet has trailing bytes"),
            Self::LaunchHasNoArguments => formatter.write_str("launch command has no arguments"),
            Self::DesktopLaunchHasNoIdentity => {
                formatter.write_str("desktop launch has no desktop-file ID")
            }
            Self::InvalidDesktopFileId => {
                formatter.write_str("desktop launch has an invalid desktop-file ID")
            }
            Self::ScreenshotArgumentCount(count) => {
                write!(
                    formatter,
                    "screenshot command has {count} arguments; expected 0 or 4"
                )
            }
            Self::InvalidScreenshotRegion => {
                formatter.write_str("screenshot region is not finite and positive")
            }
            Self::InvalidScreenshotRequestId => {
                formatter.write_str("screenshot workflow requires a non-zero request id")
            }
            Self::UnexpectedLaunchMetadata => {
                formatter.write_str("non-launch command carries launch metadata")
            }
            Self::UnsupportedCommand(command) => {
                write!(formatter, "unsupported system command {command}")
            }
        }
    }
}

impl Error for DecodeError {}

#[derive(Debug)]
pub enum DispatchError {
    Decode(DecodeError),
    WaylandUnavailable,
    ApplicationQueueFull,
    ApplicationLimitReached,
    Reaper(io::Error),
    Spawn(io::Error),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => write!(formatter, "invalid system-command packet: {error}"),
            Self::WaylandUnavailable => {
                formatter.write_str("cannot launch an application without a Wayland display")
            }
            Self::ApplicationQueueFull => write!(
                formatter,
                "cannot queue more than {MAX_PENDING_APPLICATION_LAUNCHES} application launches"
            ),
            Self::ApplicationLimitReached => write!(
                formatter,
                "cannot track more than {MAX_TRACKED_APPLICATIONS} launched applications"
            ),
            Self::Reaper(error) => write!(formatter, "could not start child reaper: {error}"),
            Self::Spawn(error) => write!(formatter, "could not launch application: {error}"),
        }
    }
}

impl Error for DispatchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Decode(error) => Some(error),
            Self::Reaper(error) | Self::Spawn(error) => Some(error),
            Self::WaylandUnavailable
            | Self::ApplicationQueueFull
            | Self::ApplicationLimitReached => None,
        }
    }
}

impl From<DecodeError> for DispatchError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

struct LaunchLimiter {
    active: AtomicUsize,
    limit: usize,
}

impl LaunchLimiter {
    const fn new(limit: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            limit,
        }
    }

    fn try_acquire(&self) -> Option<LaunchPermit<'_>> {
        self.active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < self.limit).then_some(active + 1)
            })
            .ok()?;
        Some(LaunchPermit { limiter: self })
    }
}

struct LaunchPermit<'a> {
    limiter: &'a LaunchLimiter,
}

impl Drop for LaunchPermit<'_> {
    fn drop(&mut self) {
        self.limiter.active.fetch_sub(1, Ordering::AcqRel);
    }
}

static LAUNCH_LIMITER: LaunchLimiter = LaunchLimiter::new(MAX_TRACKED_APPLICATIONS);

/// A launch the shell asked for ended before its window came. `failed` says
/// that none will; otherwise only an application that ran before can still
/// open one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LaunchEnd {
    request_id: NonZeroU64,
    failed: bool,
}

impl LaunchEnd {
    pub(super) fn packet(self) -> [u8; 9] {
        let mut packet = [0; 9];
        packet[..8].copy_from_slice(&self.request_id.get().to_le_bytes());
        packet[8] = u8::from(self.failed);
        packet
    }

    /// Hands it to the event loop. A shell that is gone waits for nothing.
    fn report(self, ends: &Sender<Self>) {
        if ends.send(self).is_ok() {
            crate::loop_wake::wake();
        }
    }
}

pub struct SystemCommandHandler {
    wayland_display: Option<OsString>,
    x11_display: Option<OsString>,
    output_control_socket: Option<OsString>,
    launch_end_sender: Sender<LaunchEnd>,
    launch_ends: Receiver<LaunchEnd>,
    pending_application_launches: VecDeque<PendingApplicationLaunch>,
    logout_requested: bool,
    restart_requested: bool,
    screenshot_requested: Option<ScreenshotRequest>,
    screenshot_cancelled: Option<NonZeroU64>,
}

impl SystemCommandHandler {
    pub fn new(
        wayland_display: Option<OsString>,
        x11_display: Option<OsString>,
        output_control_socket: Option<OsString>,
    ) -> Self {
        let (launch_end_sender, launch_ends) = mpsc::channel();
        Self {
            wayland_display,
            x11_display,
            output_control_socket,
            launch_end_sender,
            launch_ends,
            pending_application_launches: VecDeque::new(),
            logout_requested: false,
            restart_requested: false,
            screenshot_requested: None,
            screenshot_cancelled: None,
        }
    }

    pub fn handle(&mut self, packet: &[u8]) -> Result<(), DispatchError> {
        match decode(packet)? {
            Request::LaunchApplication {
                arguments,
                desktop_file_id,
                launch_request_id,
            } => {
                if self.pending_application_launches.len() >= MAX_PENDING_APPLICATION_LAUNCHES {
                    return Err(DispatchError::ApplicationQueueFull);
                }
                self.pending_application_launches
                    .push_back(PendingApplicationLaunch {
                        arguments,
                        desktop_file_id,
                        launch_request_id,
                    });
            }
            Request::Logout => {
                self.logout_requested = true;
                info!("Flutter shell requested session logout");
            }
            Request::Restart => {
                self.restart_requested = true;
                info!("Flutter shell requested a Denial restart");
            }
            Request::Screenshot(request) => {
                self.screenshot_requested = Some(request);
                debug!(?request, "Flutter shell requested an atlas screenshot");
            }
            Request::ScreenshotPrepared(request_id) => {
                // Shells and plugins built before the compositor kept the
                // cursor out of screenshots itself still send this.
                debug!(
                    request_id = request_id.get(),
                    "ignored a screenshot preparation; the compositor holds the cursor back"
                );
            }
            Request::CancelScreenshot(request_id) => {
                self.screenshot_cancelled = Some(request_id);
                debug!(
                    request_id = request_id.get(),
                    "Flutter cancelled screenshot selection"
                );
            }
        }
        Ok(())
    }

    pub fn take_logout_requested(&mut self) -> bool {
        std::mem::take(&mut self.logout_requested)
    }

    pub fn take_restart_requested(&mut self) -> bool {
        std::mem::take(&mut self.restart_requested)
    }

    pub(super) fn take_application_launch(&mut self) -> Option<PendingApplicationLaunch> {
        self.pending_application_launches.pop_front()
    }

    pub(super) fn take_launch_end(&self) -> Option<LaunchEnd> {
        self.launch_ends.try_recv().ok()
    }

    pub(super) fn start_application(
        &self,
        launch: PendingApplicationLaunch,
        activation_token: Option<&str>,
    ) -> Result<(), DispatchError> {
        self.dispatch_launch(launch, false, activation_token, "Flutter shell")
    }

    pub(super) fn start_startup_application(
        &self,
        arguments: Vec<String>,
        desktop_file_id: &'static str,
    ) -> io::Result<()> {
        // Only copy launch context. The worker must not borrow Flutter or its
        // event loop while Xwayland is waiting for that loop to dispatch.
        let launcher = self.clone_launch_context();
        let launch = PendingApplicationLaunch {
            arguments,
            desktop_file_id: Some(desktop_file_id.to_owned()),
            launch_request_id: None,
        };
        dispatch_startup_launch(move || {
            if let Err(error) = launcher.run_launch(launch, true, None, "startup") {
                warn!(%error, desktop_file_id, "could not launch startup application");
            }
        })
    }

    pub(super) fn start_shortcut_application(
        &self,
        arguments: Vec<String>,
        shell: bool,
        desktop_file_id: Option<&str>,
        activation_token: Option<&str>,
    ) -> Result<(), DispatchError> {
        let launch = PendingApplicationLaunch {
            arguments,
            desktop_file_id: desktop_file_id.map(str::to_owned),
            launch_request_id: None,
        };
        self.dispatch_launch(launch, !shell, activation_token, "shortcut")
    }

    /// Starts the camera that shows over the lock screen, from the system's
    /// own desktop entry for `app` and no other. A refusal is reported too.
    pub(super) fn start_lock_camera(
        &self,
        app: String,
        report: crate::lock_camera::StartReport,
    ) -> Result<(), DispatchError> {
        let launcher = self.clone_launch_context();
        dispatch_application_launch(move || {
            let started = crate::lock_camera::command(&app).and_then(|arguments| {
                let launch = PendingApplicationLaunch {
                    arguments,
                    desktop_file_id: Some(format!("{app}.desktop")),
                    launch_request_id: None,
                };
                launcher
                    .run_launch(launch, false, None, "lock screen camera")
                    .map_err(|error| error.to_string())
            });
            match started {
                Ok(pid) => report.started(pid),
                Err(error) => {
                    warn!(app, error, "the camera cannot show over the lock screen");
                    report.failed();
                }
            }
            crate::loop_wake::wake();
        })
    }

    fn dispatch_launch(
        &self,
        launch: PendingApplicationLaunch,
        expand_home: bool,
        activation_token: Option<&str>,
        source: &'static str,
    ) -> Result<(), DispatchError> {
        if self.wayland_display.is_none() {
            return Err(DispatchError::WaylandUnavailable);
        }
        let launcher = self.clone_launch_context();
        let activation_token = activation_token.map(str::to_owned);
        let launch_request_id = launch.launch_request_id;
        dispatch_application_launch(move || {
            if let Err(error) =
                launcher.run_launch(launch, expand_home, activation_token.as_deref(), source)
            {
                warn!(%error, source, "could not launch application");
                if let Some(request_id) = launch_request_id {
                    LaunchEnd {
                        request_id,
                        failed: true,
                    }
                    .report(&launcher.launch_end_sender);
                }
            }
        })
    }

    fn run_launch(
        &self,
        mut launch: PendingApplicationLaunch,
        expand_home: bool,
        activation_token: Option<&str>,
        source: &'static str,
    ) -> Result<u32, DispatchError> {
        let session = self.session_environment()?;
        if expand_home {
            expand_shortcut_program_home(&mut launch.arguments[0]);
        }
        let pid = launch_application(
            ApplicationLaunch {
                arguments: &launch.arguments,
                desktop_file_id: launch.desktop_file_id.as_deref(),
                launch_request_id: launch.launch_request_id,
                activation_token,
            },
            &session,
            launch.launch_request_id.map(|request_id| AwaitedLaunch {
                request_id,
                started: Instant::now(),
                asks_service: asks_service(&launch.arguments),
                ends: self.launch_end_sender.clone(),
            }),
        )?;
        info!(
            pid,
            executable = launch.arguments[0].as_str(),
            desktop_file_id = launch.desktop_file_id.as_deref(),
            source,
            "launched application"
        );
        Ok(pid)
    }

    fn clone_launch_context(&self) -> Self {
        Self {
            launch_end_sender: self.launch_end_sender.clone(),
            ..Self::new(
                self.wayland_display.clone(),
                self.x11_display.clone(),
                self.output_control_socket.clone(),
            )
        }
    }

    fn session_environment(&self) -> Result<SessionEnvironment<'_>, DispatchError> {
        Ok(SessionEnvironment {
            wayland_display: self
                .wayland_display
                .as_deref()
                .ok_or(DispatchError::WaylandUnavailable)?,
            x11_display: self.x11_display.as_deref(),
            output_control_socket: self.output_control_socket.as_deref(),
            cursor_size: self.cursor_size(),
            application: self.application_environment(),
        })
    }

    fn application_environment(&self) -> ApplicationEnvironment {
        match load_application_environment() {
            Ok(environment) => environment,
            Err(error) => {
                warn!(%error, "ignoring invalid application environment overrides");
                ApplicationEnvironment::default()
            }
        }
    }

    fn cursor_size(&self) -> u32 {
        match load_cursor_size() {
            Ok(cursor_size) => cursor_size,
            Err(error) => {
                warn!(%error, "using the default cursor size for application launch");
                DEFAULT_CURSOR_SIZE
            }
        }
    }

    pub fn take_screenshot_requested(&mut self) -> Option<ScreenshotRequest> {
        self.screenshot_requested.take()
    }

    pub fn take_screenshot_cancelled(&mut self) -> Option<NonZeroU64> {
        self.screenshot_cancelled.take()
    }
}

fn expand_shortcut_program_home(program: &mut String) {
    let suffix = if program == "~" {
        Some("")
    } else {
        program.strip_prefix("~/")
    };
    let Some(suffix) = suffix else {
        return;
    };
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    if home.is_empty() {
        return;
    }
    *program = if suffix.is_empty() {
        home
    } else {
        format!("{home}/{suffix}")
    };
}

fn decode(packet: &[u8]) -> Result<Request, DecodeError> {
    if !(HEADER_SIZE..=MAX_PACKET_SIZE).contains(&packet.len()) {
        return Err(DecodeError::InvalidPacketSize(packet.len()));
    }

    let command = packet[0];
    let request_id = u64::from_le_bytes(
        packet[1..1 + size_of::<u64>()]
            .try_into()
            .expect("fixed-size header was checked"),
    );
    let argument_count = u32::from_le_bytes(
        packet[1 + size_of::<u64>()..HEADER_SIZE]
            .try_into()
            .expect("fixed-size header was checked"),
    );
    if argument_count > MAX_ARGUMENTS as u32 {
        return Err(DecodeError::TooManyArguments(argument_count));
    }

    let mut offset = HEADER_SIZE;
    let mut arguments = Vec::with_capacity(argument_count as usize);
    for index in 0..argument_count as usize {
        let length_end = offset
            .checked_add(size_of::<u32>())
            .filter(|end| *end <= packet.len())
            .ok_or(DecodeError::TruncatedArgumentLength(index))?;
        let length = u32::from_le_bytes(
            packet[offset..length_end]
                .try_into()
                .expect("argument length boundary was checked"),
        );
        offset = length_end;
        if length == 0 || length > MAX_ARGUMENT_SIZE as u32 {
            return Err(DecodeError::InvalidArgumentSize {
                index,
                size: length,
            });
        }
        let end = offset
            .checked_add(length as usize)
            .filter(|end| *end <= packet.len())
            .ok_or(DecodeError::TruncatedArgument { index })?;
        let bytes = &packet[offset..end];
        if bytes.contains(&0) {
            return Err(DecodeError::ArgumentContainsNul(index));
        }
        let argument = std::str::from_utf8(bytes)
            .map_err(|_| DecodeError::ArgumentIsNotUtf8(index))?
            .to_owned();
        arguments.push(argument);
        offset = end;
    }
    if offset != packet.len() {
        return Err(DecodeError::TrailingBytes);
    }

    match command {
        LAUNCH_APPLICATION => {
            if arguments.is_empty() {
                return Err(DecodeError::LaunchHasNoArguments);
            }
            Ok(Request::LaunchApplication {
                arguments,
                desktop_file_id: None,
                launch_request_id: NonZeroU64::new(request_id),
            })
        }
        LAUNCH_DESKTOP_APPLICATION => {
            let mut arguments = arguments.into_iter();
            let desktop_file_id = arguments
                .next()
                .ok_or(DecodeError::DesktopLaunchHasNoIdentity)?;
            if validate_desktop_file_id(&desktop_file_id).is_err() {
                return Err(DecodeError::InvalidDesktopFileId);
            }
            let arguments = arguments.collect::<Vec<_>>();
            if arguments.is_empty() {
                return Err(DecodeError::LaunchHasNoArguments);
            }
            Ok(Request::LaunchApplication {
                arguments,
                desktop_file_id: Some(desktop_file_id),
                launch_request_id: NonZeroU64::new(request_id),
            })
        }
        TAKE_SCREENSHOT => {
            let region = match arguments.as_slice() {
                [] => None,
                [x, y, width, height] => {
                    let values = [x, y, width, height]
                        .map(|value| value.parse::<f64>().ok())
                        .map(|value| value.filter(|value| value.is_finite()));
                    let [Some(x), Some(y), Some(width), Some(height)] = values else {
                        return Err(DecodeError::InvalidScreenshotRegion);
                    };
                    if x < 0.0 || y < 0.0 || width <= 0.0 || height <= 0.0 {
                        return Err(DecodeError::InvalidScreenshotRegion);
                    }
                    Some(ScreenshotRegion {
                        x,
                        y,
                        width,
                        height,
                    })
                }
                arguments => {
                    return Err(DecodeError::ScreenshotArgumentCount(arguments.len()));
                }
            };
            let request_id = NonZeroU64::new(request_id);
            if request_id.is_some() != region.is_some() {
                return Err(DecodeError::InvalidScreenshotRequestId);
            }
            Ok(Request::Screenshot(ScreenshotRequest {
                request_id,
                region,
            }))
        }
        LOGOUT => {
            if request_id != 0 || !arguments.is_empty() {
                return Err(DecodeError::UnexpectedLaunchMetadata);
            }
            Ok(Request::Logout)
        }
        RESTART => {
            if request_id != 0 || !arguments.is_empty() {
                return Err(DecodeError::UnexpectedLaunchMetadata);
            }
            Ok(Request::Restart)
        }
        SCREENSHOT_PREPARED | CANCEL_SCREENSHOT => {
            if !arguments.is_empty() {
                return Err(DecodeError::ScreenshotArgumentCount(arguments.len()));
            }
            let request_id =
                NonZeroU64::new(request_id).ok_or(DecodeError::InvalidScreenshotRequestId)?;
            Ok(if command == SCREENSHOT_PREPARED {
                Request::ScreenshotPrepared(request_id)
            } else {
                Request::CancelScreenshot(request_id)
            })
        }
        command => Err(DecodeError::UnsupportedCommand(command)),
    }
}

/// Offloads interactive app launches (settings I/O, Xwayland XIM query, and
/// `fork`/`exec`) off the realtime compositor thread so launching an app never
/// stalls the first frames of its open animation.
fn dispatch_application_launch(
    launch: impl FnOnce() + Send + 'static,
) -> Result<(), DispatchError> {
    static LAUNCHER: OnceLock<SyncSender<Box<dyn FnOnce() + Send + 'static>>> = OnceLock::new();
    let sender = if let Some(sender) = LAUNCHER.get() {
        sender
    } else {
        let (tx, rx) = mpsc::sync_channel::<Box<dyn FnOnce() + Send + 'static>>(
            MAX_PENDING_APPLICATION_LAUNCHES,
        );
        thread::Builder::new()
            .name("denial-app-launcher".into())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("application launcher");
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .map_err(DispatchError::Spawn)?;
        LAUNCHER.get_or_init(|| tx)
    };
    match sender.try_send(Box::new(launch)) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => Err(DispatchError::ApplicationQueueFull),
        Err(TrySendError::Disconnected(_)) => Err(DispatchError::Spawn(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "application launcher thread exited unexpectedly",
        ))),
    }
}

/// Startup must reach calloop even if application preparation waits for X11.
/// In particular, XIM discovery cannot finish until Xwayland's Wayland
/// requests are dispatched. Do not join this worker on the compositor thread.
fn dispatch_startup_launch(launch: impl FnOnce() + Send + 'static) -> io::Result<()> {
    thread::Builder::new()
        .name("denial-startup-launch".into())
        .spawn(move || {
            crate::cpu_scheduling::normalize_current_worker("startup application launch");
            launch();
        })
        .map(|_| ())
}

/// One application to start, and how the shell asked for it.
struct ApplicationLaunch<'a> {
    arguments: &'a [String],
    desktop_file_id: Option<&'a str>,
    launch_request_id: Option<NonZeroU64>,
    activation_token: Option<&'a str>,
}

/// What every application started from this session inherits.
struct SessionEnvironment<'a> {
    wayland_display: &'a OsStr,
    x11_display: Option<&'a OsStr>,
    output_control_socket: Option<&'a OsStr>,
    cursor_size: u32,
    application: ApplicationEnvironment,
}

fn launch_application(
    launch: ApplicationLaunch<'_>,
    session: &SessionEnvironment<'_>,
    awaited: Option<AwaitedLaunch>,
) -> Result<u32, DispatchError> {
    // Start the reaper first. If the system cannot create that one persistent
    // thread, no process is launched that Denial would be unable to reap.
    let reaper = reaper_sender().map_err(DispatchError::Reaper)?;
    // Reserve capacity before fork/exec. The permit follows the Child into the
    // reaper and is released only after wait(2), bounding both processes and
    // the otherwise-unbounded std mpsc queue.
    let permit = LAUNCH_LIMITER
        .try_acquire()
        .ok_or(DispatchError::ApplicationLimitReached)?;
    let discovered_xmodifiers = session
        .x11_display
        .filter(|_| {
            session
                .application
                .allows_discovered_xmodifiers(launch.desktop_file_id)
        })
        .and_then(|display| match discover_xim_modifier(display) {
            Ok(modifier) => modifier,
            Err(error) => {
                debug!(%error, "could not discover Xwayland's active XIM server");
                None
            }
        });
    let name = launch
        .desktop_file_id
        .unwrap_or(&launch.arguments[0])
        .to_owned();
    let strip_internal_mesa_shader_cache = std::env::var_os("DENIAL_INTERNAL_MESA_SHADER_CACHE")
        .is_some_and(|value| !value.is_empty() && value != "0");
    let mut command = application_command(
        launch,
        session,
        std::env::var_os("QT_QPA_PLATFORMTHEME").as_deref(),
        discovered_xmodifiers.as_deref().map(OsStr::new),
        strip_internal_mesa_shader_cache,
    );
    let child = command.spawn().map_err(DispatchError::Spawn)?;
    let pid = child.id();
    let mut tracked = TrackedChild {
        child,
        name,
        _permit: permit,
        reaped: false,
        exited: None,
        awaited,
    };
    match reaper.send(tracked) {
        Ok(()) => return Ok(pid),
        Err(error) => {
            invalidate_reaper_sender(reaper.generation);
            tracked = error.0;
        }
    }

    // A dead reaper disconnects its sender. Restart it once and preserve the
    // already-running child instead of turning a recoverable monitor failure
    // into an application launch failure.
    match reaper_sender() {
        Ok(replacement) => match replacement.send(tracked) {
            Ok(()) => {
                warn!(pid, "restarted child reaper after an unexpected disconnect");
                return Ok(pid);
            }
            Err(error) => {
                invalidate_reaper_sender(replacement.generation);
                tracked = error.0;
            }
        },
        Err(error) => {
            let _ = terminate_and_reap(&mut tracked.child);
            return Err(DispatchError::Reaper(error));
        }
    }
    let _ = terminate_and_reap(&mut tracked.child);
    Err(DispatchError::Reaper(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "child reaper stopped unexpectedly after restart",
    )))
}

#[cfg(test)]
mod startup_launch_tests {
    use super::*;

    #[test]
    fn startup_continues_while_launch_waits_for_compositor_dispatch() {
        let (dispatch_tx, dispatch_rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let (returned_tx, returned_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let startup = thread::spawn(move || {
            let result = dispatch_startup_launch(move || {
                started_tx.send(()).unwrap();
                // Model an X11 handshake waiting for compositor dispatch.
                let _ = dispatch_rx.recv();
                finished_tx.send(()).unwrap();
            });
            returned_tx.send(result).unwrap();
        });
        let timeout = Duration::from_secs(5);
        started_rx.recv_timeout(timeout).unwrap();
        let returned = returned_rx.recv_timeout(timeout);
        let waiting_for_dispatch = matches!(finished_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        // Release the worker even if a regression blocked the startup caller.
        dispatch_tx.send(()).unwrap();
        finished_rx.recv_timeout(timeout).unwrap();
        startup.join().unwrap();
        assert!(waiting_for_dispatch);
        returned
            .expect("startup blocked on its application launch")
            .unwrap();
    }

    #[test]
    fn launched_application_starts_with_an_empty_signal_mask() {
        // Block what calloop's signalfd blocks in the compositor threads.
        let mut blocked = MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: the set is initialized by sigemptyset before any use, and
        // the mask change applies to this test thread only.
        let previous = unsafe {
            libc::sigemptyset(blocked.as_mut_ptr());
            let mut blocked = blocked.assume_init();
            for signal in [libc::SIGUSR1, libc::SIGUSR2, libc::SIGTTOU] {
                libc::sigaddset(&mut blocked, signal);
            }
            let mut previous = MaybeUninit::<libc::sigset_t>::uninit();
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, previous.as_mut_ptr()),
                0
            );
            previous.assume_init()
        };
        let cat = std::env::var("DENIAL_TEST_CAT").unwrap_or_else(|_| "cat".to_owned());
        let arguments = [cat, "/proc/self/status".to_owned()];
        let session = SessionEnvironment {
            wayland_display: OsStr::new("wayland-test"),
            x11_display: None,
            output_control_socket: None,
            cursor_size: 24,
            application: Default::default(),
        };
        let mut command = application_command(
            ApplicationLaunch {
                arguments: &arguments,
                desktop_file_id: None,
                launch_request_id: None,
                activation_token: None,
            },
            &session,
            None,
            None,
            false,
        );
        let output = command.stdout(Stdio::piped()).output();
        // SAFETY: restores this thread's own mask saved above.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
        }
        let output = match output {
            Ok(output) => output,
            // Nix's build sandbox blocks the scheduling reset in the hook.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return,
            Err(error) => panic!("could not execute the signal-mask test child: {error}"),
        };
        assert!(output.status.success());
        let status = String::from_utf8(output.stdout).unwrap();
        let blocked = status
            .lines()
            .find_map(|line| line.strip_prefix("SigBlk:"))
            .unwrap()
            .trim();
        assert_eq!(u64::from_str_radix(blocked, 16).unwrap(), 0);
    }

    #[test]
    fn launched_application_leads_a_session_without_a_terminal() {
        let cat = std::env::var("DENIAL_TEST_CAT").unwrap_or_else(|_| "cat".to_owned());
        let arguments = [cat, "/proc/self/stat".to_owned()];
        let session = SessionEnvironment {
            wayland_display: OsStr::new("wayland-test"),
            x11_display: None,
            output_control_socket: None,
            cursor_size: 24,
            application: Default::default(),
        };
        let mut command = application_command(
            ApplicationLaunch {
                arguments: &arguments,
                desktop_file_id: None,
                launch_request_id: None,
                activation_token: None,
            },
            &session,
            None,
            None,
            false,
        );
        let child = match command.stdout(Stdio::piped()).spawn() {
            Ok(child) => child,
            // Nix's build sandbox blocks the scheduling reset in the hook.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return,
            Err(error) => panic!("could not execute the session test child: {error}"),
        };
        let pid = child.id().to_string();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let stat = String::from_utf8(output.stdout).unwrap();
        // After the command name: state, ppid, pgrp, session, tty_nr.
        let fields = stat
            .rsplit_once(") ")
            .unwrap()
            .1
            .split_whitespace()
            .collect::<Vec<_>>();
        assert_eq!(fields[2], pid, "process group");
        assert_eq!(fields[3], pid, "session");
        assert_eq!(fields[4], "0", "controlling terminal");
    }

    #[test]
    fn application_command_strips_denial_gpu_cache_and_internal_mesa_cache_only() {
        let arguments = [String::from("true")];
        let session = SessionEnvironment {
            wayland_display: OsStr::new("wayland-test"),
            x11_display: None,
            output_control_socket: None,
            cursor_size: 24,
            application: Default::default(),
        };
        let launch = ApplicationLaunch {
            arguments: &arguments,
            desktop_file_id: None,
            launch_request_id: None,
            activation_token: None,
        };

        let internal =
            application_command(ApplicationLaunch { ..launch }, &session, None, None, true);
        let internal_envs = internal
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(OsStr::to_owned)))
            .collect::<Vec<_>>();
        assert!(internal_envs.contains(&(OsString::from("DENIAL_GPU_CACHE_DIR"), None)));
        assert!(
            internal_envs.contains(&(OsString::from("DENIAL_INTERNAL_MESA_SHADER_CACHE"), None))
        );
        assert!(internal_envs.contains(&(OsString::from("MESA_SHADER_CACHE_DIR"), None)));

        let explicit = application_command(launch, &session, None, None, false);
        let explicit_envs = explicit
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(OsStr::to_owned)))
            .collect::<Vec<_>>();
        assert!(explicit_envs.contains(&(OsString::from("DENIAL_GPU_CACHE_DIR"), None)));
        assert!(
            explicit_envs.contains(&(OsString::from("DENIAL_INTERNAL_MESA_SHADER_CACHE"), None))
        );
        assert!(
            !explicit_envs
                .iter()
                .any(|(key, _)| key == "MESA_SHADER_CACHE_DIR")
        );
    }
}

fn application_command(
    launch: ApplicationLaunch<'_>,
    session: &SessionEnvironment<'_>,
    qt_platform_theme: Option<&OsStr>,
    discovered_xmodifiers: Option<&OsStr>,
    strip_internal_mesa_shader_cache: bool,
) -> Command {
    let ApplicationLaunch {
        arguments,
        desktop_file_id,
        launch_request_id,
        activation_token,
    } = launch;
    let SessionEnvironment {
        wayland_display,
        x11_display,
        output_control_socket,
        cursor_size,
        application: application_environment,
    } = session;
    let mut command = Command::new(&arguments[0]);
    // Command inherits the user session environment intentionally: PATH,
    // locale, TERM/COLORTERM, HOME, XDG data/config roots and toolkit settings
    // are application state, not compositor state. Override only Denial's
    // identity/Wayland endpoint and Denial's portal-backed Qt platform-theme
    // default, then remove the bootstrap variables below. An explicit session
    // platform-theme value is preserved by the caller.
    command
        .args(&arguments[1..])
        .env("WAYLAND_DISPLAY", wayland_display)
        .env("XDG_CURRENT_DESKTOP", "Denial")
        .env("XDG_SESSION_DESKTOP", "Denial")
        .env("XDG_SESSION_TYPE", "wayland")
        .env("DESKTOP_SESSION", "Denial")
        .env("XCURSOR_SIZE", cursor_size.to_string())
        .env(
            "QT_QPA_PLATFORMTHEME",
            qt_platform_theme.unwrap_or_else(|| OsStr::new(DEFAULT_QT_QPA_PLATFORMTHEME)),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for variable in APPLICATION_ENVIRONMENT_REMOVALS {
        command.env_remove(variable);
    }
    if strip_internal_mesa_shader_cache {
        // denial-session redirected Mesa's shader cache to an unencrypted
        // compositor cache directory for deniald. Keep launched user apps on
        // their own encrypted $HOME/.cache after unlock.
        command.env_remove("MESA_SHADER_CACHE_DIR");
    }
    if let Some(display) = x11_display {
        command.env("DISPLAY", display);
    }
    if let Some(socket) = output_control_socket {
        command.env("DENIAL_SOCKET", socket);
    }
    // Settings runs `deniald --lock-pin` and `--fingerprint-settings`; they
    // must speak this compositor's protocol, not whatever is first on PATH.
    if let Ok(compositor) = std::env::current_exe() {
        command.env("DENIAL_COMPOSITOR_BINARY", compositor);
    }
    crate::xcursor_sentinel::apply_to_command(&mut command);
    // These overrides affect only processes spawned by the compositor. Apply
    // them after Denial's inherited-session cleanup and endpoint defaults so
    // an explicit null can remove DISPLAY or another default deliberately.
    // Per-launch activation metadata below remains compositor-owned.
    application_environment.apply(&mut command, desktop_file_id, discovered_xmodifiers);
    // Internal tool metadata must never replace an application's restored mask.
    command.env_remove(denial_core::cpu_affinity::APPLICATION_CPUS_ENV);
    // Each application leads a session of its own, as setsid(1) would start
    // it. In deniald's session it would keep the terminal Denial was started
    // from (tty1) as its controlling terminal, in a background process group:
    // an interactive shell it runs, such as `bash -ilc` reading the login
    // PATH, sets terminal attributes and stops on SIGTTOU before any window
    // opens. A new session has no controlling terminal. Its process group ID
    // is the child's PID, so the application stays out of the compositor's
    // signal group and terminate_application_group still reaches it all; the
    // login-session owner remains responsible for terminating it. setsid
    // replaces Command::process_group(0), which would run first and make the
    // child a group leader, which setsid refuses.
    //
    // calloop's signalfd blocks the signals it watches (SIGINT, SIGTERM,
    // SIGUSR1, SIGUSR2, SIGTTOU) and the launching thread may block more. A
    // fork inherits that mask and exec keeps it, so the child starts from an
    // empty mask between fork and exec, as it would from a terminal: scripts
    // such as xvfb-run wait for SIGUSR1 and would otherwise hang. Also
    // enforce ordinary CPU scheduling even if the compositor's kernel
    // reset-on-fork guard or normal-scheduler fallback changes in the future.
    // SAFETY: the closure uses only libc session, signal-mask and scheduling
    // syscalls which are valid in the post-fork child, touches no shared Rust
    // state, and returns before exec on every error.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut signals = MaybeUninit::<libc::sigset_t>::uninit();
            if libc::sigemptyset(signals.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let signals = signals.assume_init();
            let result = libc::pthread_sigmask(libc::SIG_SETMASK, &signals, std::ptr::null_mut());
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            crate::cpu_scheduling::reset_application_scheduling()?;
            crate::open_file_limit::restore_in_child()?;
            crate::memory_protection::drop_in_child();
            Ok(())
        });
    }
    if let Some(request_id) = launch_request_id {
        let request_id = request_id.get().to_string();
        command
            .env("DENIAL_LAUNCH_REQUEST_ID", &request_id)
            .env("DENIA_LAUNCH_REQUEST_ID", request_id);
    }
    if let Some(token) = activation_token {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    command
}

struct TrackedChild {
    child: Child,
    /// Its desktop file, or the program it was launched as.
    name: String,
    _permit: LaunchPermit<'static>,
    reaped: bool,
    /// Readable once the child exits; the reaper opens it on arrival.
    exited: Option<OwnedFd>,
    awaited: Option<AwaitedLaunch>,
}

/// A launch whose window the shell waits for.
struct AwaitedLaunch {
    request_id: NonZeroU64,
    started: Instant,
    asks_service: bool,
    ends: Sender<LaunchEnd>,
}

impl AwaitedLaunch {
    /// The launched process ended. The shell is not told while a window may
    /// still take its time: what the program left running, or the service it
    /// asked, can open one much later.
    fn ended(self, status: ExitStatus) {
        if self.started.elapsed() > LAUNCH_WINDOW_WAIT {
            return;
        }
        let failed = !status.success();
        if failed || !(self.asks_service || launch_still_runs(self.request_id)) {
            LaunchEnd {
                request_id: self.request_id,
                failed,
            }
            .report(&self.ends);
        }
    }
}

/// Every argument counts: `env` and other wrappers come before the program.
fn asks_service(arguments: &[String]) -> bool {
    arguments.iter().any(|argument| {
        Path::new(argument)
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| SERVICE_CLIENTS.contains(&name))
    })
}

/// Whether a process of launch `request_id` runs, detached or not: all of them
/// inherit its environment.
fn launch_still_runs(request_id: NonZeroU64) -> bool {
    let mark = format!("DENIAL_LAUNCH_REQUEST_ID={request_id}");
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return false;
    };
    processes.flatten().any(|process| {
        std::fs::read(process.path().join("environ")).is_ok_and(|environment| {
            environment
                .split(|byte| *byte == 0)
                .any(|variable| variable == mark.as_bytes())
        })
    })
}

struct ReaperChildren(Vec<TrackedChild>);

impl Drop for ReaperChildren {
    fn drop(&mut self) {
        // This path is primarily an unwind guard for an unexpected reaper
        // panic. Avoid logging or allocation: kill and wait every still-owned
        // child before their permits can be released.
        for tracked in &mut self.0 {
            if tracked.reaped {
                continue;
            }
            let _ = terminate_application_group(&mut tracked.child);
            loop {
                match tracked.child.wait() {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    _ => break,
                }
            }
        }
    }
}

#[derive(Clone)]
struct ReaperSender {
    generation: u64,
    sender: Sender<TrackedChild>,
    /// An eventfd that wakes the reaper for each new child.
    arrivals: Arc<OwnedFd>,
}

impl ReaperSender {
    fn send(&self, tracked: TrackedChild) -> Result<(), mpsc::SendError<TrackedChild>> {
        self.sender.send(tracked)?;
        let one = 1_u64;
        // SAFETY: `arrivals` is a live eventfd and `one` is the 8-byte counter
        // value eventfd writes take. A saturated counter already wakes.
        let _ = unsafe {
            libc::write(
                self.arrivals.as_raw_fd(),
                (&raw const one).cast(),
                size_of::<u64>(),
            )
        };
        Ok(())
    }
}

struct ReaperSlot {
    next_generation: u64,
    active: Option<ReaperSender>,
}

impl ReaperSlot {
    fn invalidate(&mut self, generation: u64) {
        if self
            .active
            .as_ref()
            .is_some_and(|sender| sender.generation == generation)
        {
            self.active = None;
        }
    }
}

static REAPER_SLOT: Mutex<ReaperSlot> = Mutex::new(ReaperSlot {
    next_generation: 0,
    active: None,
});

fn reaper_sender() -> io::Result<ReaperSender> {
    let mut slot = REAPER_SLOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(sender) = slot.active.as_ref() {
        return Ok(sender.clone());
    }

    // SAFETY: eventfd takes no pointers; a nonnegative result is a new
    // descriptor owned by nothing else.
    let arrivals = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if arrivals < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `arrivals` was just created above and is owned only here.
    let arrivals = Arc::new(unsafe { OwnedFd::from_raw_fd(arrivals) });
    let (sender, receiver) = mpsc::channel();
    let reaper_arrivals = Arc::clone(&arrivals);
    thread::Builder::new()
        .name("denial-child-reaper".into())
        .spawn(move || {
            crate::cpu_scheduling::normalize_current_worker("child-reaper");
            reap_children(receiver, &reaper_arrivals);
        })?;
    slot.next_generation = slot.next_generation.wrapping_add(1);
    let sender = ReaperSender {
        generation: slot.next_generation,
        sender,
        arrivals,
    };
    slot.active = Some(sender.clone());
    Ok(sender)
}

fn invalidate_reaper_sender(generation: u64) {
    let mut slot = REAPER_SLOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.invalidate(generation);
}

fn terminate_and_reap(child: &mut Child) -> bool {
    if let Err(error) = terminate_application_group(child)
        && error.kind() != io::ErrorKind::InvalidInput
        && error.raw_os_error() != Some(libc::ESRCH)
    {
        warn!(pid = child.id(), %error, "failed to terminate untracked application process");
    }
    loop {
        match child.wait() {
            Ok(_) => return true,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // Another SIGCHLD consumer may already have collected it. ECHILD
            // proves there is no zombie left for this process to reap.
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => return true,
            Err(error) => {
                warn!(pid = child.id(), %error, "failed to wait for application process");
                return false;
            }
        }
    }
}

fn terminate_application_group(child: &mut Child) -> io::Result<()> {
    if let Ok(process_group) = i32::try_from(child.id())
        && process_group > 0
    {
        // SAFETY: application_command started a new session whose process
        // group ID is the child PID. A negative kill target addresses that
        // group only.
        if unsafe { libc::kill(-process_group, libc::SIGKILL) } == 0 {
            return Ok(());
        }
    }
    // The application may have changed groups immediately after exec. Still
    // terminate the owned leader as a conservative fallback.
    child.kill()
}

fn reap_children(receiver: Receiver<TrackedChild>, arrivals: &OwnedFd) {
    let mut children = ReaperChildren(Vec::with_capacity(MAX_TRACKED_APPLICATIONS));
    let mut disconnected = false;
    let scopes = crate::memory_protection::ApplicationScopes::connect();
    loop {
        loop {
            match receiver.try_recv() {
                Ok(mut tracked) => {
                    scopes.place(tracked.child.id(), &tracked.name);
                    tracked.exited = open_pidfd(tracked.child.id());
                    children.0.push(tracked);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        children
            .0
            .retain_mut(|tracked| match tracked.child.try_wait() {
                Ok(Some(status)) => {
                    tracked.reaped = true;
                    debug!(pid = tracked.child.id(), %status, "application process exited");
                    if let Some(awaited) = tracked.awaited.take() {
                        awaited.ended(status);
                    }
                    false
                }
                Ok(None) => true,
                Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {
                    // A foreign SIGCHLD consumer already reaped it. Do not signal
                    // the stale PID: it may have been reused for another group.
                    tracked.reaped = true;
                    false
                }
                Err(error) => {
                    warn!(pid = tracked.child.id(), %error, "failed to poll application process");
                    // Never discard a Child merely because non-blocking wait
                    // failed. Kill+wait keeps the permit held until the kernel no
                    // longer owns a reapable child and prevents zombie leakage.
                    tracked.reaped = terminate_and_reap(&mut tracked.child);
                    !tracked.reaped
                }
            });
        if disconnected && children.0.is_empty() {
            return;
        }
        wait_for_exit_or_arrival(arrivals, &children.0);
    }
}

/// Turns readable when the child `pid`, not reaped yet, ends.
pub(crate) fn open_pidfd(pid: u32) -> Option<OwnedFd> {
    // SAFETY: pidfd_open takes a PID and flags and returns a new descriptor
    // or -1. The child is not reaped yet, so its PID cannot have been reused.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    match RawFd::try_from(fd) {
        // SAFETY: a nonnegative result is a new descriptor owned only here.
        Ok(fd) if fd >= 0 => Some(unsafe { OwnedFd::from_raw_fd(fd) }),
        _ => {
            warn!(pid, error = %io::Error::last_os_error(), "could not watch a process exit");
            None
        }
    }
}

/// Sleeps until a tracked child exits or another one arrives. A child without
/// a pidfd is checked again after `REAPER_POLL_INTERVAL`.
fn wait_for_exit_or_arrival(arrivals: &OwnedFd, children: &[TrackedChild]) {
    let mut poll_fds = std::iter::once(arrivals.as_raw_fd())
        .chain(
            children
                .iter()
                .filter_map(|tracked| tracked.exited.as_ref().map(AsRawFd::as_raw_fd)),
        )
        .map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect::<Vec<_>>();
    let timeout = if children.iter().any(|tracked| tracked.exited.is_none()) {
        REAPER_POLL_INTERVAL.as_millis() as libc::c_int
    } else {
        -1
    };
    // SAFETY: `poll_fds` holds initialized pollfd values for descriptors that
    // the caller keeps open for the duration of this call.
    let ready = unsafe {
        libc::poll(
            poll_fds.as_mut_ptr(),
            poll_fds.len() as libc::nfds_t,
            timeout,
        )
    };
    if ready < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            warn!(%error, "child reaper poll failed");
            thread::sleep(REAPER_POLL_INTERVAL);
        }
        return;
    }
    let mut count = 0_u64;
    // SAFETY: `arrivals` is a live nonblocking eventfd and `count` is the
    // 8-byte buffer an eventfd read fills. An empty counter returns EAGAIN.
    let _ = unsafe {
        libc::read(
            arrivals.as_raw_fd(),
            (&raw mut count).cast(),
            size_of::<u64>(),
        )
    };
}

#[cfg(test)]
mod launch_end_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::process::ExitStatusExt;

    fn end_of(request_id: u64, arguments: &[&str], status: i32) -> Option<LaunchEnd> {
        let arguments = arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect::<Vec<_>>();
        let (ends, reported) = mpsc::channel();
        AwaitedLaunch {
            request_id: NonZeroU64::new(request_id).unwrap(),
            started: Instant::now(),
            asks_service: asks_service(&arguments),
            ends,
        }
        .ended(ExitStatus::from_raw(status));
        reported.try_recv().ok()
    }

    #[test]
    fn the_shell_hears_of_an_end_only_when_no_slow_window_can_follow() {
        const REQUEST: u64 = u64::MAX - 516;
        const FAILURE: i32 = 1 << 8;
        let request_id = NonZeroU64::new(REQUEST).unwrap();
        let end = |failed| Some(LaunchEnd { request_id, failed });

        assert_eq!(end_of(REQUEST, &["program"], 0), end(false));
        assert_eq!(end_of(REQUEST, &["program"], FAILURE), end(true));
        assert_eq!(end_of(REQUEST, &["program"], libc::SIGSEGV), end(true));

        let client = ["env", "A=1", "/usr/bin/droidloomctl", "launch", "app"];
        assert_eq!(end_of(REQUEST, &client, 0), None);
        assert_eq!(end_of(REQUEST, &client, FAILURE), end(true));

        // What the program left behind may still open the window.
        let cat = std::env::var("DENIAL_TEST_CAT").unwrap_or_else(|_| "cat".to_owned());
        let mut left = Command::new(cat)
            .env("DENIAL_LAUNCH_REQUEST_ID", REQUEST.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Its environment reads as empty until it runs: wait for an answer.
        left.stdin.as_mut().unwrap().write_all(b"x").unwrap();
        left.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
        let while_running = end_of(REQUEST, &["program"], 0);
        drop(left.stdin.take());
        left.wait().unwrap();
        assert_eq!(while_running, None);
        assert_eq!(end_of(REQUEST, &["program"], 0), end(false));
    }

    #[test]
    fn a_launch_end_packs_the_request_and_the_failure() {
        let end = LaunchEnd {
            request_id: NonZeroU64::new(0x0102).unwrap(),
            failed: true,
        };
        assert_eq!(end.packet(), [2, 1, 0, 0, 0, 0, 0, 0, 1]);
    }
}
