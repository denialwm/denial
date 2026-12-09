#[cfg(any(test, feature = "xwayland"))]
use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsStr;
#[cfg(feature = "xwayland")]
use std::io;
#[cfg(feature = "xwayland")]
use std::os::fd::AsRawFd;
#[cfg(any(test, feature = "xwayland"))]
use std::sync::{Mutex, PoisonError};
#[cfg(any(test, feature = "xwayland"))]
use std::time::{Duration, Instant};

#[cfg(feature = "xwayland")]
use x11rb::NONE;
#[cfg(feature = "xwayland")]
use x11rb::connection::Connection;
#[cfg(feature = "xwayland")]
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
#[cfg(feature = "xwayland")]
use x11rb::rust_connection::{DefaultStream, PollMode, RustConnection, Stream};
#[cfg(feature = "xwayland")]
use x11rb::utils::RawFdContainer;

#[cfg(feature = "xwayland")]
const XIM_SERVERS_PROPERTY: &[u8] = b"XIM_SERVERS";
#[cfg(any(test, feature = "xwayland"))]
const XIM_SERVER_PREFIX: &[u8] = b"@server=";
#[cfg(feature = "xwayland")]
const MAX_XIM_SERVERS: u32 = 64;
#[cfg(any(test, feature = "xwayland"))]
const MAX_XIM_SERVER_NAME_BYTES: usize = 256;
#[cfg(any(test, feature = "xwayland"))]
const XIM_CACHE_TTL: Duration = Duration::from_secs(5);
#[cfg(feature = "xwayland")]
const XIM_QUERY_TIMEOUT: Duration = Duration::from_millis(250);

#[cfg(any(test, feature = "xwayland"))]
struct CachedXimModifier {
    display_name: String,
    modifier: Option<String>,
    observed_at: Instant,
}

#[cfg(any(test, feature = "xwayland"))]
struct XimModifierCache {
    entry: Mutex<Option<CachedXimModifier>>,
    ttl: Duration,
}

#[cfg(any(test, feature = "xwayland"))]
impl XimModifierCache {
    const fn new(ttl: Duration) -> Self {
        Self {
            entry: Mutex::new(None),
            ttl,
        }
    }

    fn get_or_query(
        &self,
        display_name: &str,
        now: Instant,
        query: impl FnOnce(&str) -> Result<Option<String>, Box<dyn Error>>,
    ) -> Result<Option<String>, Box<dyn Error>> {
        {
            let guard = self.entry.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(cached) = guard.as_ref()
                && cached.display_name == display_name
                && now.saturating_duration_since(cached.observed_at) < self.ttl
            {
                return Ok(cached.modifier.clone());
            }
        }
        let modifier = query(display_name)?;
        let mut guard = self.entry.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(CachedXimModifier {
            display_name: display_name.to_owned(),
            modifier: modifier.clone(),
            observed_at: now,
        });
        Ok(modifier)
    }
}

#[cfg(feature = "xwayland")]
static XIM_CACHE: XimModifierCache = XimModifierCache::new(XIM_CACHE_TTL);

#[cfg(feature = "xwayland")]
struct TimeoutStream {
    inner: DefaultStream,
    deadline: Instant,
}

#[cfg(feature = "xwayland")]
impl TimeoutStream {
    fn new(inner: DefaultStream, deadline: Instant) -> Self {
        Self { inner, deadline }
    }
}

#[cfg(feature = "xwayland")]
impl Stream for TimeoutStream {
    fn poll(&self, mode: PollMode) -> io::Result<()> {
        let mut events = 0;
        if mode.readable() {
            events |= libc::POLLIN;
        }
        if mode.writable() {
            events |= libc::POLLOUT;
        }
        let mut poll_fd = libc::pollfd {
            fd: self.inner.as_raw_fd(),
            events,
            revents: 0,
        };
        loop {
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for Xwayland XIM query",
                ));
            }
            let timeout_ms =
                remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
            // SAFETY: `poll_fd` is a valid, properly aligned single `pollfd`
            // pointing to the live socket descriptor owned by `self.inner`.
            let ready = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
            if ready > 0 {
                return Ok(());
            }
            if ready == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for Xwayland XIM query",
                ));
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn read(&self, buf: &mut [u8], fd_storage: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.inner.read(buf, fd_storage)
    }

    fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.inner.write(buf, fds)
    }

    fn write_vectored(
        &self,
        bufs: &[io::IoSlice<'_>],
        fds: &mut Vec<RawFdContainer>,
    ) -> io::Result<usize> {
        self.inner.write_vectored(bufs, fds)
    }
}

#[cfg(feature = "xwayland")]
fn connect_with_timeout(
    display_name: &str,
    timeout: Duration,
) -> Result<(RustConnection<TimeoutStream>, usize), Box<dyn Error>> {
    use x11rb::reexports::x11rb_protocol::parse_display::parse_display;
    use x11rb::reexports::x11rb_protocol::xauth::get_auth;

    let parsed = parse_display(Some(display_name))?;
    let screen = usize::from(parsed.screen);
    let deadline = Instant::now() + timeout;
    let mut last_error = None;
    for addr in parsed.connect_instruction() {
        match DefaultStream::connect(&addr) {
            Ok((stream, (family, address))) => {
                let (auth_name, auth_data) = get_auth(family, &address, parsed.display)
                    .unwrap_or(None)
                    .unwrap_or_else(|| (Vec::new(), Vec::new()));
                let connection = RustConnection::connect_to_stream_with_auth_info(
                    TimeoutStream::new(stream, deadline),
                    screen,
                    auth_name,
                    auth_data,
                )?;
                return Ok((connection, screen));
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
    }
    Err(match last_error {
        Some(error) => error.into(),
        None => io::Error::other("could not resolve an Xwayland address").into(),
    })
}

/// Discover the unambiguous live XIM server registered with Xwayland.
///
/// XIM servers append a selection atom named `@server=NAME` to the root
/// `XIM_SERVERS` property. The property may retain stale entries, so ownership
/// of every advertised selection is checked before deriving `@im=NAME`.
/// Results are cached for a short TTL so repeated app launches avoid extra
/// X11 connections and round-trips, and every X11 query is bounded by a tight
/// socket deadline so a wedged Xwayland cannot stall app launches.
#[cfg(feature = "xwayland")]
pub(crate) fn discover_xim_modifier(
    display_name: &OsStr,
) -> Result<Option<String>, Box<dyn Error>> {
    let display_name = display_name
        .to_str()
        .ok_or_else(|| io::Error::other("Xwayland display name is not UTF-8"))?;
    XIM_CACHE.get_or_query(display_name, Instant::now(), query_xim_modifier)
}

#[cfg(feature = "xwayland")]
fn query_xim_modifier(display_name: &str) -> Result<Option<String>, Box<dyn Error>> {
    let (connection, screen_index) = connect_with_timeout(display_name, XIM_QUERY_TIMEOUT)?;
    let root = connection
        .setup()
        .roots
        .get(screen_index)
        .ok_or_else(|| io::Error::other("Xwayland did not expose its requested screen"))?
        .root;
    let property = connection
        .intern_atom(true, XIM_SERVERS_PROPERTY)?
        .reply()?
        .atom;
    if property == NONE {
        return Ok(None);
    }
    let reply = connection
        .get_property(false, root, property, AtomEnum::ATOM, 0, MAX_XIM_SERVERS)?
        .reply()?;
    if reply.bytes_after != 0 {
        return Ok(None);
    }
    let atoms = reply
        .value32()
        .ok_or_else(|| io::Error::other("XIM_SERVERS is not an ATOM list"))?
        .collect::<Vec<_>>();
    let mut pending = Vec::with_capacity(atoms.len());
    for atom in atoms {
        let owner = connection.get_selection_owner(atom)?;
        let name = connection.get_atom_name(atom)?;
        pending.push((owner, name));
    }
    let mut registrations = Vec::with_capacity(pending.len());
    for (owner, name) in pending {
        let active = owner.reply()?.owner != NONE;
        let name = name.reply()?.name;
        registrations.push((name, active));
    }
    Ok(select_xim_modifier(
        registrations
            .iter()
            .map(|(name, active)| (name.as_slice(), *active)),
    ))
}

#[cfg(not(feature = "xwayland"))]
pub(crate) fn discover_xim_modifier(
    _display_name: &OsStr,
) -> Result<Option<String>, Box<dyn Error>> {
    Ok(None)
}

#[cfg(any(test, feature = "xwayland"))]
fn select_xim_modifier<'a>(
    registrations: impl IntoIterator<Item = (&'a [u8], bool)>,
) -> Option<String> {
    let active = registrations
        .into_iter()
        .filter_map(|(name, owned)| owned.then(|| modifier_from_server_atom(name)).flatten())
        .collect::<BTreeSet<_>>();
    (active.len() == 1)
        .then(|| active.into_iter().next())
        .flatten()
}

#[cfg(any(test, feature = "xwayland"))]
fn modifier_from_server_atom(atom_name: &[u8]) -> Option<String> {
    let server = atom_name.strip_prefix(XIM_SERVER_PREFIX)?;
    if server.is_empty()
        || server.len() > MAX_XIM_SERVER_NAME_BYTES
        || server.iter().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    let server = std::str::from_utf8(server).ok()?;
    Some(format!("@im={server}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_only_one_live_well_formed_xim_server() {
        assert_eq!(
            select_xim_modifier([(b"@server=fcitx".as_slice(), true)]),
            Some("@im=fcitx".to_owned())
        );
        assert_eq!(
            select_xim_modifier([
                (b"@server=stale".as_slice(), false),
                (b"@server=ibus".as_slice(), true),
            ]),
            Some("@im=ibus".to_owned())
        );
        assert_eq!(
            select_xim_modifier([
                (b"@server=fcitx".as_slice(), true),
                (b"@server=ibus".as_slice(), true),
            ]),
            None
        );
        assert_eq!(
            select_xim_modifier([
                (b"not-a-server".as_slice(), true),
                (b"@server=".as_slice(), true),
                (b"@server=bad\0name".as_slice(), true),
            ]),
            None
        );
    }

    #[test]
    fn xim_cache_reuses_within_ttl_and_refreshes_on_expiry_or_display_change() {
        let cache = XimModifierCache::new(XIM_CACHE_TTL);
        let start = Instant::now();
        let mut calls = 0usize;

        let first = cache
            .get_or_query(":0", start, |_| {
                calls += 1;
                Ok(Some("@im=fcitx".to_owned()))
            })
            .unwrap();
        assert_eq!(first.as_deref(), Some("@im=fcitx"));
        assert_eq!(calls, 1);

        // Within TTL on the same display: zero X11 queries.
        let cached = cache
            .get_or_query(":0", start + Duration::from_secs(4), |_| {
                calls += 1;
                Ok(Some("@im=ibus".to_owned()))
            })
            .unwrap();
        assert_eq!(cached.as_deref(), Some("@im=fcitx"));
        assert_eq!(calls, 1);

        // At TTL boundary: refreshes.
        let refreshed = cache
            .get_or_query(":0", start + XIM_CACHE_TTL, |_| {
                calls += 1;
                Ok(None)
            })
            .unwrap();
        assert_eq!(refreshed, None);
        assert_eq!(calls, 2);

        // Cached None also avoids repeated queries within TTL.
        let cached_none = cache
            .get_or_query(":0", start + XIM_CACHE_TTL + Duration::from_secs(1), |_| {
                calls += 1;
                Ok(Some("@im=ibus".to_owned()))
            })
            .unwrap();
        assert_eq!(cached_none, None);
        assert_eq!(calls, 2);

        // Different display name bypasses the cached entry.
        let other = cache
            .get_or_query(":1", start + XIM_CACHE_TTL + Duration::from_secs(1), |_| {
                calls += 1;
                Ok(Some("@im=ibus".to_owned()))
            })
            .unwrap();
        assert_eq!(other.as_deref(), Some("@im=ibus"));
        assert_eq!(calls, 3);

        // Transient query errors are not cached.
        let err = cache.get_or_query(":2", start + XIM_CACHE_TTL, |_| {
            calls += 1;
            Err(std::io::Error::other("xwayland busy").into())
        });
        assert!(err.is_err());
        assert_eq!(calls, 4);
        let recovered = cache
            .get_or_query(":2", start + XIM_CACHE_TTL, |_| {
                calls += 1;
                Ok(Some("@im=fcitx".to_owned()))
            })
            .unwrap();
        assert_eq!(recovered.as_deref(), Some("@im=fcitx"));
        assert_eq!(calls, 5);
    }

    #[cfg(feature = "xwayland")]
    #[test]
    fn timeout_stream_fails_promptly_when_peer_stalls() {
        use std::os::unix::net::UnixStream;

        let (_peer, client) = UnixStream::pair().unwrap();
        let (default_stream, _) = DefaultStream::from_unix_stream(client).unwrap();
        let started = Instant::now();
        let stream = TimeoutStream::new(default_stream, started + Duration::from_millis(30));
        let error = stream.poll(PollMode::Readable).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
