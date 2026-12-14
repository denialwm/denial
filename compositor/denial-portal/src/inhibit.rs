//! Inhibitors: what apps call to keep the screen on or the system awake.
//!
//! Two standard interfaces lead here. `org.freedesktop.ScreenSaver` is what
//! browsers, SDL games, Steam and video players call directly; the Inhibit
//! portal is what sandboxed apps call through xdg-desktop-portal. Each
//! inhibitor belongs to the bus name that asked for it and ends when it is
//! released or that name leaves the bus. deniald hears what they ask for
//! together, each time that changes; when this process goes, deniald drops
//! them all.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::thread;

use denial_core::portal_protocol::{
    ClientMessage, INHIBIT_IDLE, INHIBIT_SUSPEND, encode_client_message,
};
use tracing::{info, warn};
use zbus::blocking::Connection;
use zbus::message::Header;
use zbus::names::{OwnedUniqueName, UniqueName};
use zbus::object_server::ObjectServer;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

pub(crate) const SCREEN_SAVER_NAME: &str = "org.freedesktop.ScreenSaver";
/// Where apps look for `org.freedesktop.ScreenSaver`: the freedesktop path,
/// and the older one KDE also serves it at.
pub(crate) const SCREEN_SAVER_PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];

/// The Inhibit portal's flags that Denial acts on; logout and user switch
/// have nothing to hold off here.
const PORTAL_SUSPEND: u32 = 4;
const PORTAL_IDLE: u32 = 8;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Key {
    Cookie(u32),
    Request(OwnedObjectPath),
}

struct Holder {
    owner: OwnedUniqueName,
    inhibits: u32,
}

struct State {
    next_cookie: u32,
    held: HashMap<Key, Holder>,
    /// What deniald last heard.
    sent: u32,
}

pub(crate) struct Inhibitors {
    socket: Arc<OwnedFd>,
    state: Mutex<State>,
}

impl Inhibitors {
    pub(crate) fn new(socket: Arc<OwnedFd>) -> Self {
        Self {
            socket,
            state: Mutex::new(State {
                next_cookie: 1,
                held: HashMap::new(),
                sent: 0,
            }),
        }
    }

    fn hold(&self, owner: OwnedUniqueName, inhibits: u32) -> u32 {
        let mut state = self.state();
        let cookie = state.next_cookie;
        // Zero is no cookie to the apps that check.
        state.next_cookie = state.next_cookie.checked_add(1).unwrap_or(1);
        state
            .held
            .insert(Key::Cookie(cookie), Holder { owner, inhibits });
        self.publish(&mut state);
        cookie
    }

    fn hold_request(&self, handle: OwnedObjectPath, owner: OwnedUniqueName, inhibits: u32) {
        let mut state = self.state();
        state
            .held
            .insert(Key::Request(handle), Holder { owner, inhibits });
        self.publish(&mut state);
    }

    /// Release `key` for `caller`. Another name's inhibitor stays.
    fn release(&self, key: &Key, caller: Option<&UniqueName<'_>>) -> bool {
        let mut state = self.state();
        match state.held.get(key) {
            Some(holder) if caller.is_none_or(|caller| holder.owner == *caller) => {}
            _ => return false,
        }
        state.held.remove(key);
        self.publish(&mut state);
        true
    }

    /// `name` left the bus: its inhibitors end. Returns the portal requests
    /// that ended, whose objects go too.
    fn owner_gone(&self, name: &UniqueName<'_>) -> Vec<OwnedObjectPath> {
        let mut state = self.state();
        let mut requests = Vec::new();
        let before = state.held.len();
        state.held.retain(|key, holder| {
            if holder.owner != *name {
                return true;
            }
            if let Key::Request(handle) = key {
                requests.push(handle.clone());
            }
            false
        });
        if state.held.len() != before {
            info!(owner = %name, ended = before - state.held.len(), "inhibitors ended with their app");
            self.publish(&mut state);
        }
        requests
    }

    fn publish(&self, state: &mut State) {
        let inhibits = state
            .held
            .values()
            .fold(0, |inhibits, holder| inhibits | holder.inhibits);
        if inhibits == state.sent {
            return;
        }
        let message = encode_client_message(ClientMessage::Inhibit { inhibits });
        match crate::send_record(self.socket.as_raw_fd(), &message) {
            Ok(()) => state.sent = inhibits,
            Err(error) => warn!(%error, inhibits, "could not tell Denial about inhibitors"),
        }
    }

    fn user_activity(&self) {
        let message = encode_client_message(ClientMessage::UserActivity);
        if let Err(error) = crate::send_record(self.socket.as_raw_fd(), &message) {
            warn!(%error, "could not tell Denial about user activity");
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn caller(header: &Header<'_>) -> zbus::fdo::Result<OwnedUniqueName> {
    header
        .sender()
        .map(|sender| sender.to_owned().into())
        .ok_or_else(|| zbus::fdo::Error::Failed("the call has no sender".to_owned()))
}

/// `org.freedesktop.ScreenSaver`, the part apps use.
pub(crate) struct ScreenSaverInterface {
    pub(crate) inhibitors: Arc<Inhibitors>,
}

#[zbus::interface(
    name = "org.freedesktop.ScreenSaver",
    spawn = false,
    introspection_docs = false
)]
impl ScreenSaverInterface {
    #[zbus(name = "Inhibit", out_args("cookie"))]
    fn inhibit(
        &self,
        #[zbus(header)] header: Header<'_>,
        application_name: &str,
        reason_for_inhibit: &str,
    ) -> zbus::fdo::Result<u32> {
        let owner = caller(&header)?;
        let cookie = self.inhibitors.hold(owner.clone(), INHIBIT_IDLE);
        info!(
            app = application_name,
            reason = reason_for_inhibit,
            %owner,
            cookie,
            "app holds the screen on"
        );
        Ok(cookie)
    }

    #[zbus(name = "UnInhibit")]
    fn un_inhibit(&self, #[zbus(header)] header: Header<'_>, cookie: u32) {
        if self
            .inhibitors
            .release(&Key::Cookie(cookie), header.sender())
        {
            info!(cookie, "app released the screen");
        } else {
            warn!(cookie, sender = ?header.sender(), "released an inhibitor it does not hold");
        }
    }

    #[zbus(name = "SimulateUserActivity")]
    fn simulate_user_activity(&self) {
        self.inhibitors.user_activity();
    }

    /// Whether the screensaver runs. Denial has none; its screen only goes
    /// dark.
    #[zbus(name = "GetActive", out_args("active"))]
    fn get_active(&self) -> bool {
        false
    }
}

/// `org.freedesktop.impl.portal.Inhibit`, behind xdg-desktop-portal.
pub(crate) struct InhibitInterface {
    pub(crate) inhibitors: Arc<Inhibitors>,
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.Inhibit",
    introspection_docs = false
)]
impl InhibitInterface {
    #[zbus(name = "Inhibit")]
    async fn inhibit(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        app_id: String,
        _window: String,
        flags: u32,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        // The caller is xdg-desktop-portal, which closes the request when
        // the app does or leaves.
        let owner = caller(&header)?;
        let request = InhibitRequest {
            handle: handle.clone(),
            inhibitors: Arc::clone(&self.inhibitors),
        };
        server.at(&handle, request).await?;
        let inhibits = portal_inhibits(flags);
        self.inhibitors
            .hold_request(handle.clone(), owner, inhibits);
        let reason = options
            .get("reason")
            .and_then(|reason| String::try_from(reason.clone()).ok())
            .unwrap_or_default();
        info!(app_id, reason, flags, inhibits, request = %handle, "app holds off idling through the portal");
        Ok(())
    }

    /// Session state monitoring needs a session manager, which Denial does
    /// not have; the caller hears that it failed.
    #[zbus(name = "CreateMonitor", out_args("response"))]
    fn create_monitor(
        &self,
        _handle: OwnedObjectPath,
        _session_handle: OwnedObjectPath,
        _app_id: String,
        _window: String,
    ) -> u32 {
        2
    }

    #[zbus(name = "QueryEndResponse")]
    fn query_end_response(&self, _session_handle: OwnedObjectPath) {}

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        3
    }
}

fn portal_inhibits(flags: u32) -> u32 {
    let mut inhibits = 0;
    if flags & PORTAL_IDLE != 0 {
        inhibits |= INHIBIT_IDLE;
    }
    if flags & PORTAL_SUSPEND != 0 {
        inhibits |= INHIBIT_SUSPEND;
    }
    inhibits
}

/// `org.freedesktop.impl.portal.Request` at the inhibitor's handle: closing
/// it releases the inhibitor.
struct InhibitRequest {
    handle: OwnedObjectPath,
    inhibitors: Arc<Inhibitors>,
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.Request",
    introspection_docs = false
)]
impl InhibitRequest {
    #[zbus(name = "Close")]
    async fn close(&self, #[zbus(object_server)] server: &ObjectServer) {
        if self
            .inhibitors
            .release(&Key::Request(self.handle.clone()), None)
        {
            info!(request = %self.handle, "app released its portal inhibitor");
        }
        let _ = server.remove::<InhibitRequest, _>(&self.handle).await;
    }
}

/// End the inhibitors of every name that leaves the bus.
pub(crate) fn watch_owners(
    connection: &Connection,
    inhibitors: Arc<Inhibitors>,
) -> zbus::Result<()> {
    let proxy = zbus::blocking::fdo::DBusProxy::new(connection)?;
    // Only names that went away: the new owner is empty.
    let changes = proxy.receive_name_owner_changed_with_args(&[(2, "")])?;
    let connection = connection.clone();
    thread::Builder::new()
        .name("inhibit-owners".to_owned())
        .spawn(move || {
            for change in changes {
                let Ok(arguments) = change.args() else {
                    continue;
                };
                let zbus::names::BusName::Unique(name) = arguments.name() else {
                    continue;
                };
                for handle in inhibitors.owner_gone(name) {
                    let _ = connection
                        .object_server()
                        .remove::<InhibitRequest, _>(&handle);
                }
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::fd::FromRawFd;

    use denial_core::portal_protocol::decode_client_message;
    use zbus::blocking::connection::Builder as ConnectionBuilder;

    use super::*;

    #[zbus::proxy(
        interface = "org.freedesktop.ScreenSaver",
        default_service = "org.freedesktop.ScreenSaver",
        default_path = "/org/freedesktop/ScreenSaver",
        gen_async = false
    )]
    trait ScreenSaverTest {
        fn inhibit(&self, application_name: &str, reason_for_inhibit: &str) -> zbus::Result<u32>;
        fn un_inhibit(&self, cookie: u32) -> zbus::Result<()>;
        fn simulate_user_activity(&self) -> zbus::Result<()>;
    }

    #[zbus::proxy(
        interface = "org.freedesktop.impl.portal.Inhibit",
        default_service = "org.freedesktop.ScreenSaver",
        default_path = "/org/freedesktop/portal/desktop",
        gen_async = false
    )]
    trait PortalInhibitTest {
        fn inhibit(
            &self,
            handle: &zbus::zvariant::ObjectPath<'_>,
            app_id: &str,
            window: &str,
            flags: u32,
            options: HashMap<&str, zbus::zvariant::Value<'_>>,
        ) -> zbus::Result<()>;
    }

    #[zbus::proxy(
        interface = "org.freedesktop.impl.portal.Request",
        default_service = "org.freedesktop.ScreenSaver",
        gen_async = false
    )]
    trait RequestTest {
        fn close(&self) -> zbus::Result<()>;
    }

    fn socket_pair() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: fds has room for the two descriptors socketpair writes.
        let result = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        assert_eq!(result, 0, "socketpair");
        // SAFETY: socketpair succeeded and handed over both descriptors.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    /// The next record deniald would read, or none within a second.
    fn next_message(fd: &OwnedFd) -> Option<ClientMessage> {
        let mut poll_fd = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll_fd is one valid pollfd.
        if unsafe { libc::poll(&mut poll_fd, 1, 1000) } <= 0 {
            return None;
        }
        let mut bytes = [0u8; 64];
        // SAFETY: bytes is writable for its length and fd is connected.
        let received = unsafe { libc::recv(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), 64, 0) };
        assert!(received > 0, "recv");
        Some(decode_client_message(&bytes[..received as usize]).expect("decode"))
    }

    #[test]
    fn inhibitors_follow_their_apps_on_a_private_bus() {
        if std::env::var_os("DENIAL_PORTAL_TEST_BUS").is_none() {
            return;
        }
        let (ours, deniald) = socket_pair();
        let inhibitors = Arc::new(Inhibitors::new(Arc::new(ours)));
        let server = ConnectionBuilder::session()
            .and_then(|builder| builder.name(SCREEN_SAVER_NAME))
            .and_then(|builder| {
                builder.serve_at(
                    SCREEN_SAVER_PATHS[0],
                    ScreenSaverInterface {
                        inhibitors: Arc::clone(&inhibitors),
                    },
                )
            })
            .and_then(|builder| {
                builder.serve_at(
                    "/org/freedesktop/portal/desktop",
                    InhibitInterface {
                        inhibitors: Arc::clone(&inhibitors),
                    },
                )
            })
            .and_then(ConnectionBuilder::build)
            .expect("serve inhibitors on the private bus");
        watch_owners(&server, Arc::clone(&inhibitors)).expect("watch owners");

        let first = Connection::session().expect("first app");
        let second = Connection::session().expect("second app");
        let first_saver = ScreenSaverTestProxy::new(&first).expect("proxy");
        let second_saver = ScreenSaverTestProxy::new(&second).expect("proxy");

        let cookie = first_saver.inhibit("game", "playing").expect("inhibit");
        assert_ne!(cookie, 0);
        assert_eq!(
            next_message(&deniald),
            Some(ClientMessage::Inhibit {
                inhibits: INHIBIT_IDLE
            })
        );
        let second_cookie = second_saver.inhibit("video", "playing").expect("inhibit");
        // Nothing changed together, so deniald hears nothing.
        assert_eq!(next_message(&deniald), None);

        // Another app's cookie is not the second app's to release.
        second_saver.un_inhibit(cookie).expect("uninhibit");
        second_saver.un_inhibit(second_cookie).expect("uninhibit");
        assert_eq!(next_message(&deniald), None);

        second_saver.simulate_user_activity().expect("activity");
        assert_eq!(next_message(&deniald), Some(ClientMessage::UserActivity));

        // The first app leaves without releasing: its inhibitor ends.
        drop(first_saver);
        drop(first);
        assert_eq!(
            next_message(&deniald),
            Some(ClientMessage::Inhibit { inhibits: 0 })
        );

        // Through the portal, the request's handle holds it until closed.
        let portal = PortalInhibitTestProxy::new(&second).expect("proxy");
        let handle = zbus::zvariant::ObjectPath::try_from(
            "/org/freedesktop/portal/desktop/request/1_2/inhibit",
        )
        .expect("handle");
        portal
            .inhibit(&handle, "org.example.Player", "", 4 | 8, HashMap::new())
            .expect("portal inhibit");
        assert_eq!(
            next_message(&deniald),
            Some(ClientMessage::Inhibit {
                inhibits: INHIBIT_IDLE | INHIBIT_SUSPEND
            })
        );
        RequestTestProxy::builder(&second)
            .path(&handle)
            .expect("path")
            .build()
            .expect("request proxy")
            .close()
            .expect("close");
        assert_eq!(
            next_message(&deniald),
            Some(ClientMessage::Inhibit { inhibits: 0 })
        );
        drop(server);
    }

    #[test]
    fn only_idle_and_suspend_flags_reach_denial() {
        assert_eq!(portal_inhibits(1 | 2), 0);
        assert_eq!(portal_inhibits(4), INHIBIT_SUSPEND);
        assert_eq!(portal_inhibits(8), INHIBIT_IDLE);
        assert_eq!(portal_inhibits(15), INHIBIT_IDLE | INHIBIT_SUSPEND);
    }
}
