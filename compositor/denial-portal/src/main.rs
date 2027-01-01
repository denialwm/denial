#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

mod access;
mod app_chooser;
mod file_chooser;
mod inhibit;
mod location;
mod persistence;
mod remote_desktop;
mod screen_cast;

use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use denial_core::portal_protocol::{
    ClientMessage, DesktopThemeSnapshot, MAX_MESSAGE_BYTES, PORTAL_SOCKET_FILE, ServerMessage,
    decode_server_message, encode_client_message,
};
use tracing::{info, warn};
use zbus::blocking::Connection;
use zbus::blocking::connection::Builder as ConnectionBuilder;
use zbus::zvariant::{OwnedValue, Structure};

const SERVICE_NAME: &str = "org.freedesktop.impl.portal.desktop.denial";
#[cfg(test)]
const FRONTEND_SERVICE_NAME: &str = "org.freedesktop.portal.Desktop";
const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
/// deniald's public control socket, beside the portal's own.
const CONTROL_SOCKET_FILE: &str = "control.sock";
const INTERFACE_NAME: &str = "org.freedesktop.impl.portal.Settings";
const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";
const COLOR_SCHEME_KEY: &str = "color-scheme";
const ACCENT_COLOR_KEY: &str = "accent-color";
/// Denial's Polkit agent, which also draws Access requests.
const DEFAULT_DIALOG_PROGRAM: &str = "/usr/lib/denial-apps/polkit";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_INTERVAL: Duration = Duration::from_millis(40);

type SettingsValues = HashMap<String, HashMap<String, OwnedValue>>;

#[derive(Clone, Copy)]
struct Cache {
    snapshot: DesktopThemeSnapshot,
}

struct SettingsInterface {
    cache: Arc<RwLock<Cache>>,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error", impl_display = true)]
enum SettingsError {
    NotFound(String),
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.Settings",
    spawn = false,
    introspection_docs = false
)]
impl SettingsInterface {
    #[zbus(name = "Read", out_args("value"))]
    fn read(&self, namespace: &str, key: &str) -> Result<OwnedValue, SettingsError> {
        if namespace == APPEARANCE_NAMESPACE {
            let snapshot = self.snapshot();
            match key {
                COLOR_SCHEME_KEY => return Ok(OwnedValue::from(snapshot.portal_color_scheme)),
                ACCENT_COLOR_KEY => return Ok(accent_color_value(snapshot.accent_color)),
                _ => {}
            }
        }
        Err(SettingsError::NotFound(format!(
            "unknown setting {namespace}/{key}"
        )))
    }

    #[zbus(name = "ReadAll", out_args("value"))]
    fn read_all(&self, namespaces: Vec<String>) -> SettingsValues {
        if !namespace_matches(&namespaces, APPEARANCE_NAMESPACE) {
            return HashMap::new();
        }
        let snapshot = self.snapshot();
        HashMap::from([(
            APPEARANCE_NAMESPACE.to_owned(),
            HashMap::from([
                (
                    COLOR_SCHEME_KEY.to_owned(),
                    OwnedValue::from(snapshot.portal_color_scheme),
                ),
                (
                    ACCENT_COLOR_KEY.to_owned(),
                    accent_color_value(snapshot.accent_color),
                ),
            ]),
        )])
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }

    #[zbus(signal, name = "SettingChanged")]
    async fn setting_changed(
        signal_emitter: &zbus::object_server::SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: OwnedValue,
    ) -> zbus::Result<()>;
}

impl SettingsInterface {
    fn snapshot(&self) -> DesktopThemeSnapshot {
        self.cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot
    }
}

fn accent_color_value(accent: denial_core::portal_protocol::DesktopAccentColor) -> OwnedValue {
    OwnedValue::try_from(Structure::from(accent.portal_value()))
        .expect("an owned f64 accent structure is always representable")
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn configure_allocator() {
    use std::ffi::c_int;

    const M_TRIM_THRESHOLD: c_int = -1;
    const M_MMAP_THRESHOLD: c_int = -3;
    const M_ARENA_MAX: c_int = -8;
    const ALLOCATOR_ARENA_MAX: c_int = 2;
    const ALLOCATOR_MMAP_THRESHOLD: c_int = 128 * 1024;
    const ALLOCATOR_TRIM_THRESHOLD: c_int = 256 * 1024;

    // SAFETY: glibc on Linux exports `mallopt(int, int) -> int` from libc.
    unsafe extern "C" {
        fn mallopt(param: c_int, value: c_int) -> c_int;
    }

    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: Called on the sole startup thread before spawning workers;
        // limiting glibc per-thread arenas prevents 64 MiB arena growth.
        unsafe {
            let _ = mallopt(M_ARENA_MAX, ALLOCATOR_ARENA_MAX);
        }
    }
    if std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_none() {
        // SAFETY: Called on the sole startup thread before spawning workers;
        // routing >128 KiB transient buffers through mmap/munmap returns pages
        // immediately on drop.
        unsafe {
            let _ = mallopt(M_MMAP_THRESHOLD, ALLOCATOR_MMAP_THRESHOLD);
        }
    }
    if std::env::var_os("MALLOC_TRIM_THRESHOLD_").is_none() {
        // SAFETY: Called on the sole startup thread before spawning workers;
        // lowering M_TRIM_THRESHOLD returns freed heap pages promptly.
        unsafe {
            let _ = mallopt(M_TRIM_THRESHOLD, ALLOCATOR_TRIM_THRESHOLD);
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn configure_allocator() {}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_allocator_heap() {
    use std::ffi::c_int;

    // SAFETY: glibc on Linux exports `malloc_trim(size_t) -> int` from libc.
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> c_int;
    }

    // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases unused
    // arena pages back to the kernel without invalidating live allocations.
    unsafe {
        let _ = malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_allocator_heap() {}

fn main() -> Result<(), Box<dyn Error>> {
    configure_allocator();
    {
        use tracing_subscriber::prelude::*;

        // zbus wraps every method call in an info span holding the whole
        // message header, which would prefix each line an interface logs.
        let filter = denial_core::log_filter::LogFilter::from_default_env_or("info,zbus=warn");
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .with_target(false)
                    .with_filter(filter),
            )
            .init();
    }

    let Some(dialog) = dialog_argument()? else {
        return screen_cast::choose_source();
    };
    let (socket, initial) = connect_to_compositor(CONNECT_TIMEOUT)?;
    let socket = Arc::new(socket);
    let broker = Arc::new(remote_desktop::EisBroker::new(Arc::clone(&socket)));
    let inhibitors = Arc::new(inhibit::Inhibitors::new(Arc::clone(&socket)));
    let cache = Arc::new(RwLock::new(Cache { snapshot: initial }));
    let chooser = Arc::new(screen_cast::Chooser::new(
        dialog.clone(),
        default_socket_path()?.with_file_name(CONTROL_SOCKET_FILE),
    ));
    let screen_cast = screen_cast::ScreenCastInterface::new(Arc::clone(&chooser));
    let screen_casts = Arc::clone(&screen_cast.sessions);
    let connection = ConnectionBuilder::session()?
        .name(SERVICE_NAME)?
        .serve_at(
            OBJECT_PATH,
            SettingsInterface {
                cache: Arc::clone(&cache),
            },
        )?
        .serve_at(
            OBJECT_PATH,
            access::AccessInterface {
                dialog: dialog.clone(),
            },
        )?
        .serve_at(
            OBJECT_PATH,
            app_chooser::AppChooserInterface::new(dialog.clone()),
        )?
        .serve_at(
            OBJECT_PATH,
            file_chooser::FileChooserInterface::new(dialog.clone()),
        )?
        .serve_at(
            OBJECT_PATH,
            remote_desktop::RemoteDesktopInterface::new(dialog, Arc::clone(&broker)),
        )?
        .serve_at(OBJECT_PATH, screen_cast)?
        .serve_at(
            OBJECT_PATH,
            screen_cast::ChooserInterface {
                chooser,
                sessions: Arc::clone(&screen_casts),
            },
        )?
        .serve_at(
            OBJECT_PATH,
            inhibit::InhibitInterface {
                inhibitors: Arc::clone(&inhibitors),
            },
        )?
        .serve_at(
            inhibit::SCREEN_SAVER_PATHS[0],
            inhibit::ScreenSaverInterface {
                inhibitors: Arc::clone(&inhibitors),
            },
        )?
        .serve_at(
            inhibit::SCREEN_SAVER_PATHS[1],
            inhibit::ScreenSaverInterface {
                inhibitors: Arc::clone(&inhibitors),
            },
        )?
        .build()?;
    inhibit::watch_owners(&connection, Arc::clone(&inhibitors))?;
    screen_cast::watch_streams(&connection, screen_casts)?;
    // Another desktop's screensaver may hold the name; it keeps it.
    match connection.request_name_with_flags(
        inhibit::SCREEN_SAVER_NAME,
        zbus::fdo::RequestNameFlags::DoNotQueue.into(),
    ) {
        Ok(
            zbus::fdo::RequestNameReply::PrimaryOwner | zbus::fdo::RequestNameReply::AlreadyOwner,
        ) => {
            info!(
                name = inhibit::SCREEN_SAVER_NAME,
                "serving screensaver inhibitors"
            );
        }
        Ok(reply) => warn!(
            name = inhibit::SCREEN_SAVER_NAME,
            ?reply,
            "another program owns the name"
        ),
        Err(error) => warn!(%error, name = inhibit::SCREEN_SAVER_NAME, "could not own the name"),
    }
    info!(
        service = SERVICE_NAME,
        revision = initial.revision,
        color_scheme = initial.portal_color_scheme,
        accent = format_args!("#{:06x}", initial.accent_color.srgb24()),
        "Denial Settings portal backend ready"
    );

    location::spawn();
    trim_allocator_heap();
    receive_updates(&socket, &connection, &cache, &broker)
}

/// `--dialog PROGRAM`: the program Access requests start as
/// `PROGRAM --access`, app choices as `PROGRAM --app-chooser`, file choices
/// as `PROGRAM --file-chooser` and the screen-share picker as
/// `PROGRAM --screen-share`. None with `--choose-source`, which only asks
/// the portal that runs.
fn dialog_argument() -> Result<Option<PathBuf>, Box<dyn Error>> {
    let mut dialog = PathBuf::from(DEFAULT_DIALOG_PROGRAM);
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--dialog") => {
                dialog = arguments.next().ok_or("--dialog needs a program")?.into();
            }
            // The Flutter dialog's bundle, named by units written before the
            // dialog became the Polkit agent's own program.
            Some("--dialog-bundle") => {
                let bundle = arguments
                    .next()
                    .ok_or("--dialog-bundle needs a directory")?;
                warn!(
                    bundle = %bundle.to_string_lossy(),
                    "--dialog-bundle is gone; using {DEFAULT_DIALOG_PROGRAM}"
                );
            }
            Some("--choose-source") => return Ok(None),
            Some("--help") => {
                println!("denial-portal [--dialog PROGRAM | --choose-source]");
                std::process::exit(0);
            }
            _ => return Err(format!("unknown argument {}", argument.to_string_lossy()).into()),
        }
    }
    Ok(Some(dialog))
}

fn receive_updates(
    socket: &OwnedFd,
    connection: &Connection,
    cache: &RwLock<Cache>,
    broker: &remote_desktop::EisBroker,
) -> Result<(), Box<dyn Error>> {
    loop {
        // The compositor going away ends the session: exit cleanly, so a
        // service manager does not count it as a failure. D-Bus activation
        // starts the backend again for the next session.
        let (message, descriptor) = match receive_message(socket.as_raw_fd()) {
            Ok(Some(received)) => received,
            Ok(None) => {
                info!("Denial compositor disconnected; portal backend stopping");
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {
                info!("Denial compositor disconnected; portal backend stopping");
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        let snapshot = match message {
            ServerMessage::ThemeSnapshot(snapshot) => snapshot,
            ServerMessage::EisContext { request, granted } => {
                broker.answer(request, descriptor.filter(|_| granted));
                continue;
            }
        };
        let changed = apply_snapshot(cache, snapshot);
        if changed.color_scheme {
            connection.emit_signal(
                None::<&str>,
                OBJECT_PATH,
                INTERFACE_NAME,
                "SettingChanged",
                &(
                    APPEARANCE_NAMESPACE,
                    COLOR_SCHEME_KEY,
                    OwnedValue::from(snapshot.portal_color_scheme),
                ),
            )?;
        }
        if changed.accent_color {
            connection.emit_signal(
                None::<&str>,
                OBJECT_PATH,
                INTERFACE_NAME,
                "SettingChanged",
                &(
                    APPEARANCE_NAMESPACE,
                    ACCENT_COLOR_KEY,
                    accent_color_value(snapshot.accent_color),
                ),
            )?;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ChangedSettings {
    color_scheme: bool,
    accent_color: bool,
}

fn apply_snapshot(cache: &RwLock<Cache>, snapshot: DesktopThemeSnapshot) -> ChangedSettings {
    let mut cached = cache
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if snapshot.revision < cached.snapshot.revision {
        return ChangedSettings::default();
    }
    let changed = ChangedSettings {
        color_scheme: snapshot.portal_color_scheme != cached.snapshot.portal_color_scheme,
        accent_color: snapshot.accent_color != cached.snapshot.accent_color,
    };
    cached.snapshot = snapshot;
    changed
}

fn namespace_matches(patterns: &[String], namespace: &str) -> bool {
    patterns.is_empty()
        || patterns.iter().any(|pattern| {
            pattern.is_empty()
                || pattern == namespace
                || pattern
                    .strip_suffix('*')
                    .is_some_and(|prefix| namespace.starts_with(prefix))
        })
}

fn connect_to_compositor(
    timeout: Duration,
) -> Result<(OwnedFd, DesktopThemeSnapshot), Box<dyn Error>> {
    let path = default_socket_path()?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or("portal connection timeout overflow")?;
    loop {
        match connect_once(&path, deadline) {
            Ok(connection) => return Ok(connection),
            Err(error)
                if Instant::now() < deadline
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                    ) =>
            {
                thread::sleep(RETRY_INTERVAL);
            }
            Err(error) => {
                return Err(format!(
                    "could not connect to Denial portal IPC at {}: {error}",
                    path.display()
                )
                .into());
            }
        }
    }
}

fn connect_once(path: &Path, deadline: Instant) -> io::Result<(OwnedFd, DesktopThemeSnapshot)> {
    let socket = create_seqpacket_socket()?;
    let (address, length) = unix_address(path)?;
    // SAFETY: address is initialized by unix_address and socket remains owned
    // for the duration of the local connect call.
    if unsafe {
        libc::connect(
            socket.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            length,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    verify_same_user(socket.as_raw_fd())?;
    let hello = encode_client_message(ClientMessage::Hello);
    send_record(socket.as_raw_fd(), &hello)?;
    wait_readable(socket.as_raw_fd(), deadline)?;
    let snapshot = match receive_message(socket.as_raw_fd())? {
        Some((ServerMessage::ThemeSnapshot(snapshot), _)) => snapshot,
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Denial sent no theme during the portal handshake",
            ));
        }
        None => {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "Denial closed portal IPC during handshake",
            ));
        }
    };
    Ok((socket, snapshot))
}

/// One record from deniald and the descriptor it carries, if any. `None`
/// when deniald closed the socket.
fn receive_message(fd: RawFd) -> io::Result<Option<(ServerMessage, Option<OwnedFd>)>> {
    let mut bytes = [0u8; MAX_MESSAGE_BYTES + 1];
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: CMSG_SPACE only computes a size.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    // SAFETY: zero is a valid msghdr; the fields used are set below.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    let received = loop {
        // SAFETY: every pointer in `message` stays valid for the call and fd
        // is a connected seqpacket descriptor owned by this process.
        let received = unsafe { libc::recvmsg(fd, &mut message, libc::MSG_CMSG_CLOEXEC) };
        if received < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break received;
    };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    // Adopt every descriptor first, so none leaks whatever the record says.
    let mut descriptors = Vec::new();
    // SAFETY: the kernel filled `control` up to msg_controllen; the CMSG
    // macros walk only within it.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<RawFd>();
                let count = ((*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize)
                    / std::mem::size_of::<RawFd>();
                for index in 0..count {
                    let raw = std::ptr::read_unaligned(data.add(index));
                    descriptors.push(OwnedFd::from_raw_fd(raw));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if received == 0 {
        return Ok(None);
    }
    if message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 || descriptors.len() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized portal IPC record",
        ));
    }
    let decoded = decode_server_message(&bytes[..received as usize])
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(Some((decoded, descriptors.pop())))
}

pub(crate) fn send_record(fd: RawFd, bytes: &[u8]) -> io::Result<()> {
    // SAFETY: bytes is readable for the supplied length and fd is connected.
    let sent = unsafe { libc::send(fd, bytes.as_ptr().cast(), bytes.len(), libc::MSG_NOSIGNAL) };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    if sent as usize != bytes.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "partial seqpacket write",
        ));
    }
    Ok(())
}

fn wait_readable(fd: RawFd, deadline: Instant) -> io::Result<()> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Denial portal handshake timed out",
            ));
        }
        let milliseconds = remaining.as_millis().min(i32::MAX as u128) as i32;
        let mut poll_fd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll_fd is initialized and fd remains owned by the caller.
        let result = unsafe { libc::poll(&mut poll_fd, 1, milliseconds) };
        if result > 0 && poll_fd.revents & libc::POLLIN != 0 {
            return Ok(());
        }
        if result == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Denial portal handshake timed out",
            ));
        }
        if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(io::Error::last_os_error());
    }
}

fn verify_same_user(fd: RawFd) -> io::Result<()> {
    // SAFETY: zero is a valid initial representation for ucred before the
    // kernel fills it through getsockopt.
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: both pointers reference writable storage of the advertised size.
    if unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: getuid has no memory or pointer preconditions.
    if credentials.uid != unsafe { libc::getuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Denial portal IPC peer belongs to a different user",
        ));
    }
    Ok(())
}

fn create_seqpacket_socket() -> io::Result<OwnedFd> {
    // SAFETY: socket has no pointer arguments and returns unique ownership.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful socket call returned a unique descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn unix_address(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zero initialization is the required base representation.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "portal IPC socket path is too long",
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // SAFETY: the checked destination has enough space and remains NUL-ended.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            address.sun_path.as_mut_ptr().cast(),
            bytes.len(),
        );
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    Ok((address, length as libc::socklen_t))
}

fn default_socket_path() -> Result<PathBuf, Box<dyn Error>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or("XDG_RUNTIME_DIR is required for Denial portal IPC")?;
    let runtime = PathBuf::from(runtime);
    if !runtime.is_absolute() {
        return Err("XDG_RUNTIME_DIR must be an absolute path".into());
    }
    Ok(runtime.join("denial").join(PORTAL_SOCKET_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use denial_core::portal_protocol::{DesktopAccentColor, DesktopColorSchemePreference};
    use std::fs;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    #[zbus::proxy(
        interface = "org.freedesktop.impl.portal.Settings",
        default_service = "org.freedesktop.impl.portal.desktop.denial",
        default_path = "/org/freedesktop/portal/desktop"
    )]
    trait SettingsTest {
        #[zbus(name = "Read")]
        fn read(&self, namespace: &str, key: &str) -> zbus::Result<OwnedValue>;

        #[zbus(name = "ReadAll")]
        fn read_all(&self, namespaces: Vec<String>) -> zbus::Result<SettingsValues>;

        #[zbus(signal, name = "SettingChanged")]
        fn setting_changed(
            &self,
            namespace: &str,
            key: &str,
            value: OwnedValue,
        ) -> zbus::Result<()>;
    }

    #[zbus::proxy(
        interface = "org.freedesktop.portal.Settings",
        default_service = "org.freedesktop.portal.Desktop",
        default_path = "/org/freedesktop/portal/desktop"
    )]
    trait SettingsFrontendTest {
        #[zbus(name = "ReadOne")]
        fn read_one(&self, namespace: &str, key: &str) -> zbus::Result<OwnedValue>;
    }

    #[test]
    fn stale_snapshots_are_ignored_and_unchanged_values_do_not_signal() {
        let cache = RwLock::new(Cache {
            snapshot: DesktopThemeSnapshot::new(10, DesktopColorSchemePreference::PreferDark),
        });

        assert_eq!(
            apply_snapshot(
                &cache,
                DesktopThemeSnapshot::new(9, DesktopColorSchemePreference::PreferLight)
            ),
            ChangedSettings::default()
        );
        assert_eq!(
            apply_snapshot(
                &cache,
                DesktopThemeSnapshot::new(11, DesktopColorSchemePreference::PreferDark)
            ),
            ChangedSettings::default()
        );
        assert_eq!(
            apply_snapshot(
                &cache,
                DesktopThemeSnapshot::new(12, DesktopColorSchemePreference::NoPreference)
            ),
            ChangedSettings {
                color_scheme: true,
                accent_color: false,
            }
        );
        assert_eq!(
            apply_snapshot(
                &cache,
                DesktopThemeSnapshot::new(12, DesktopColorSchemePreference::NoPreference)
                    .with_accent(DesktopAccentColor::new(0x12, 0x34, 0x56))
            ),
            ChangedSettings {
                color_scheme: false,
                accent_color: true,
            }
        );
        assert_eq!(
            cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot
                .portal_color_scheme,
            0
        );
    }

    #[test]
    fn serves_the_exact_settings_contract_on_a_private_bus() {
        if std::env::var_os("DENIAL_PORTAL_TEST_BUS").is_none() {
            return;
        }
        let cache = Arc::new(RwLock::new(Cache {
            snapshot: DesktopThemeSnapshot::new(17, DesktopColorSchemePreference::NoPreference),
        }));
        let server = ConnectionBuilder::session()
            .and_then(|builder| builder.name(SERVICE_NAME))
            .and_then(|builder| {
                builder.serve_at(
                    OBJECT_PATH,
                    SettingsInterface {
                        cache: Arc::clone(&cache),
                    },
                )
            })
            .and_then(ConnectionBuilder::build)
            .expect("serve Settings on private bus");
        let client = Connection::session().expect("connect Settings client");
        let proxy = SettingsTestProxyBlocking::new(&client).expect("build Settings proxy");
        let mut changes = proxy
            .receive_setting_changed()
            .expect("subscribe to setting changes");

        let value = proxy
            .read(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY)
            .expect("read known setting");
        assert_eq!(u32::try_from(value).expect("unsigned variant"), 0);
        let all = proxy
            .read_all(vec!["org.freedesktop.*".to_owned()])
            .expect("read matching namespace");
        assert_eq!(
            u32::try_from(
                all[APPEARANCE_NAMESPACE][COLOR_SCHEME_KEY]
                    .try_clone()
                    .expect("clone D-Bus value")
            )
            .expect("unsigned variant"),
            0
        );
        let error = proxy
            .read("org.example", "missing")
            .expect_err("unknown setting must return a portal error");
        match error {
            zbus::Error::MethodError(name, _, _) => {
                assert_eq!(name.as_str(), "org.freedesktop.portal.Error.NotFound");
            }
            other => panic!("unexpected unknown-setting error: {other}"),
        }
        assert_eq!(
            proxy
                .inner()
                .get_property::<u32>("version")
                .expect("read interface version"),
            1
        );

        server
            .emit_signal(
                None::<&str>,
                OBJECT_PATH,
                INTERFACE_NAME,
                "SettingChanged",
                &(
                    APPEARANCE_NAMESPACE,
                    COLOR_SCHEME_KEY,
                    OwnedValue::from(2u32),
                ),
            )
            .expect("emit setting change");
        let change = changes.next().expect("receive setting change");
        let arguments = change.args().expect("decode setting change arguments");
        assert_eq!(*arguments.namespace(), APPEARANCE_NAMESPACE);
        assert_eq!(*arguments.key(), COLOR_SCHEME_KEY);
        assert_eq!(
            u32::try_from(
                arguments
                    .value()
                    .try_clone()
                    .expect("clone setting change value")
            )
            .expect("unsigned setting change value"),
            2
        );

        verify_real_frontend_contract(&server, &client, &cache);
    }

    fn verify_real_frontend_contract(
        backend: &Connection,
        client: &Connection,
        cache: &Arc<RwLock<Cache>>,
    ) {
        let Some(frontend_binary) = std::env::var_os("DENIAL_PORTAL_FRONTEND_TEST") else {
            return;
        };
        let _frontend = start_frontend(&frontend_binary, client);
        let proxy = SettingsFrontendTestProxyBlocking::new(client)
            .expect("build real Settings frontend proxy");

        let initial = wait_for_frontend_value(&proxy, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, 0);
        assert_eq!(initial, 0);
        assert_eq!(busctl_read_one(), "v u 0");
        for (preference, expected) in [
            (DesktopColorSchemePreference::PreferDark, 1),
            (DesktopColorSchemePreference::PreferLight, 2),
            (DesktopColorSchemePreference::NoPreference, 0),
        ] {
            publish_frontend_test_value(backend, cache, preference, expected);
            assert_eq!(
                wait_for_frontend_value(&proxy, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, expected,),
                expected
            );
            assert_eq!(busctl_read_one(), format!("v u {expected}"));
        }
    }

    /// The real xdg-desktop-portal, routed to Denial, until it is dropped.
    pub(crate) struct Frontend {
        _children: [ChildGuard; 2],
        _directory: TestDirectory,
    }

    pub(crate) fn start_frontend(binary: &std::ffi::OsStr, client: &Connection) -> Frontend {
        let directory = TestDirectory::new();
        let config_root = directory.path.join("config");
        let data_root = directory.path.join("data");
        fs::create_dir_all(config_root.join("xdg-desktop-portal"))
            .expect("create private portal config directory");
        fs::create_dir_all(data_root.join("xdg-desktop-portal/portals"))
            .expect("create private portal descriptor directory");
        fs::write(
            config_root.join("xdg-desktop-portal/denial-portals.conf"),
            include_str!("../../../packaging/arch/denial-portals.conf"),
        )
        .expect("write private portal routing");
        fs::write(
            data_root.join("xdg-desktop-portal/portals/denial.portal"),
            include_str!("../../../packaging/arch/denial.portal"),
        )
        .expect("write private portal descriptor");

        let start = |binary: &Path, name: &str| {
            let child = Command::new(binary)
                .arg("--replace")
                .env("XDG_CURRENT_DESKTOP", "Denial")
                .env("XDG_CONFIG_HOME", &config_root)
                .env("XDG_CONFIG_DIRS", &config_root)
                .env("XDG_DATA_HOME", &data_root)
                .env(
                    "XDG_DATA_DIRS",
                    format!("{}:/usr/share", data_root.display()),
                )
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("start {}: {error}", binary.display()));
            let child = ChildGuard(child);
            wait_for_owner(client, name, &child.0);
            child
        };
        // The store that keeps the apps' permissions, with a folder of its
        // own: the one the bus would start writes the user's.
        let binary = Path::new(binary);
        let store = start(
            &binary.with_file_name("xdg-permission-store"),
            "org.freedesktop.impl.portal.PermissionStore",
        );
        let frontend = start(binary, FRONTEND_SERVICE_NAME);
        Frontend {
            _children: [frontend, store],
            _directory: directory,
        }
    }

    fn publish_frontend_test_value(
        backend: &Connection,
        cache: &Arc<RwLock<Cache>>,
        preference: DesktopColorSchemePreference,
        portal_value: u32,
    ) {
        {
            let mut cached = cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cached.snapshot = DesktopThemeSnapshot::new(cached.snapshot.revision + 1, preference);
        }
        backend
            .emit_signal(
                None::<&str>,
                OBJECT_PATH,
                INTERFACE_NAME,
                "SettingChanged",
                &(
                    APPEARANCE_NAMESPACE,
                    COLOR_SCHEME_KEY,
                    OwnedValue::from(portal_value),
                ),
            )
            .expect("send live update through real frontend");
    }

    fn busctl_read_one() -> String {
        let output = Command::new("busctl")
            .args([
                "--user",
                "call",
                FRONTEND_SERVICE_NAME,
                OBJECT_PATH,
                "org.freedesktop.portal.Settings",
                "ReadOne",
                "ss",
                APPEARANCE_NAMESPACE,
                COLOR_SCHEME_KEY,
            ])
            .output()
            .expect("run busctl against private Settings frontend");
        assert!(
            output.status.success(),
            "busctl ReadOne failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("busctl output is UTF-8")
            .trim()
            .to_owned()
    }

    fn wait_for_frontend_value(
        proxy: &SettingsFrontendTestProxyBlocking<'_>,
        namespace: &str,
        key: &str,
        expected: u32,
    ) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let detail = match proxy.read_one(namespace, key) {
                Ok(value) => {
                    let value = u32::try_from(value).expect("unsigned frontend variant");
                    if value == expected {
                        return value;
                    }
                    format!("last value was {value}")
                }
                Err(error) => error.to_string(),
            };
            assert!(
                Instant::now() < deadline,
                "real Settings frontend did not report {expected}: {detail}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// Until `child` itself has `name`: the bus may have started another.
    fn wait_for_owner(client: &Connection, name: &str, child: &Child) {
        let bus = zbus::blocking::fdo::DBusProxy::new(client).expect("build D-Bus daemon proxy");
        let owner: zbus::names::BusName<'_> = name.try_into().expect("valid bus name");
        let deadline = Instant::now() + Duration::from_secs(5);
        while bus.get_connection_unix_process_id(owner.clone()).ok() != Some(child.id()) {
            assert!(Instant::now() < deadline, "nobody took the bus name {name}");
            thread::sleep(Duration::from_millis(25));
        }
    }

    struct ChildGuard(Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct TestDirectory {
        path: PathBuf,
    }

    impl TestDirectory {
        fn new() -> Self {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "denial-portal-frontend-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create private portal test directory");
            Self { path }
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
