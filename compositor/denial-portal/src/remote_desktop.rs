//! `org.freedesktop.impl.portal.RemoteDesktop`, input only: an app the user
//! allows gets an EIS connection (libei) for a keyboard, a pointer or both.
//!
//! Start asks the user through the Access dialog every time; nothing is
//! remembered. ConnectToEIS then asks deniald for a connection limited to the
//! devices the user allowed, and closing the session ends it. Screen sharing
//! inside a remote-desktop session and the older `Notify*` methods are not
//! offered; they would need a ScreenCast backend of Denial's own.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use denial_core::portal_protocol::{
    ClientMessage, EIS_DEVICE_KEYBOARD, EIS_DEVICE_POINTER, encode_client_message,
};
use serde_json::json;
use tracing::{info, warn};
use zbus::object_server::{ObjectServer, SignalEmitter};
use zbus::zvariant::{self, OwnedObjectPath, OwnedValue};

use crate::access::{self, Outcome, RESPONSE_DENIED, RESPONSE_ENDED, RESPONSE_GRANTED};

/// The devices this backend offers: a keyboard and a pointer, no touch.
const AVAILABLE_DEVICES: u32 = EIS_DEVICE_KEYBOARD | EIS_DEVICE_POINTER;

type Results = HashMap<String, OwnedValue>;

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error", impl_display = true)]
pub(crate) enum PortalError {
    NotAllowed(String),
    Failed(String),
}

/// EIS requests to deniald over the portal socket. Answers arrive on the
/// thread that reads the socket, which passes them on through `answer`.
pub(crate) struct EisBroker {
    socket: Arc<OwnedFd>,
    next_request: AtomicU32,
    pending: Mutex<HashMap<u32, async_channel::Sender<Option<OwnedFd>>>>,
}

impl EisBroker {
    pub(crate) fn new(socket: Arc<OwnedFd>) -> Self {
        Self {
            socket,
            next_request: AtomicU32::new(1),
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// A new connection for `devices`, and the request that names it.
    async fn connect(&self, devices: u32) -> Option<(u32, OwnedFd)> {
        let request = self.next_request.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = async_channel::bounded(1);
        self.pending().insert(request, sender);
        let message = encode_client_message(ClientMessage::ConnectEis { request, devices });
        if let Err(error) = crate::send_record(self.socket.as_raw_fd(), &message) {
            warn!(%error, "could not ask Denial for an EIS connection");
            self.pending().remove(&request);
            return None;
        }
        // deniald answers every request; if it goes, so does this process.
        let socket = receiver.recv().await.ok().flatten()?;
        Some((request, socket))
    }

    fn close(&self, request: u32) {
        let message = encode_client_message(ClientMessage::CloseEis { request });
        if let Err(error) = crate::send_record(self.socket.as_raw_fd(), &message) {
            warn!(%error, request, "could not end an EIS connection");
        }
    }

    /// deniald's answer to `request`: the app's end, or none when refused.
    pub(crate) fn answer(&self, request: u32, socket: Option<OwnedFd>) {
        match self.pending().remove(&request) {
            Some(sender) => {
                let _ = sender.try_send(socket);
            }
            None => warn!(request, "Denial answered an EIS request nobody made"),
        }
    }

    fn pending(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<u32, async_channel::Sender<Option<OwnedFd>>>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Default)]
struct Session {
    /// What SelectDevices asked for.
    selected: u32,
    /// What the user allowed in Start; nothing before.
    granted: u32,
    /// The request that made its EIS connection, once there is one.
    eis: Option<u32>,
}

type Sessions = Arc<Mutex<HashMap<OwnedObjectPath, Session>>>;

pub(crate) struct RemoteDesktopInterface {
    dialog: PathBuf,
    broker: Arc<EisBroker>,
    sessions: Sessions,
}

impl RemoteDesktopInterface {
    pub(crate) fn new(dialog: PathBuf, broker: Arc<EisBroker>) -> Self {
        Self {
            dialog,
            broker,
            sessions: Sessions::default(),
        }
    }
}

fn lock(sessions: &Sessions) -> std::sync::MutexGuard<'_, HashMap<OwnedObjectPath, Session>> {
    sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.RemoteDesktop",
    introspection_docs = false
)]
impl RemoteDesktopInterface {
    #[zbus(name = "CreateSession", out_args("response", "results"))]
    async fn create_session(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Results,
    ) -> (u32, Results) {
        let session = SessionInterface {
            path: session_handle.clone(),
            broker: Arc::clone(&self.broker),
            sessions: Arc::clone(&self.sessions),
        };
        if let Err(error) = server.at(&session_handle, session).await {
            warn!(%error, session = %session_handle, "could not export a remote-desktop session");
            return (RESPONSE_ENDED, Results::new());
        }
        lock(&self.sessions).insert(session_handle, Session::default());
        (RESPONSE_GRANTED, Results::new())
    }

    #[zbus(name = "SelectDevices", out_args("response", "results"))]
    async fn select_devices(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        options: Results,
    ) -> (u32, Results) {
        let types = options
            .get("types")
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(AVAILABLE_DEVICES);
        match lock(&self.sessions).get_mut(&session_handle) {
            Some(session) if session.granted == 0 => {
                session.selected = types & AVAILABLE_DEVICES;
                (RESPONSE_GRANTED, Results::new())
            }
            _ => (RESPONSE_ENDED, Results::new()),
        }
    }

    #[zbus(name = "Start", out_args("response", "results"))]
    async fn start(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: Results,
    ) -> (u32, Results) {
        let selected = match lock(&self.sessions).get(&session_handle) {
            Some(session) if session.granted == 0 && session.selected != 0 => session.selected,
            _ => return (RESPONSE_ENDED, Results::new()),
        };
        let outcome =
            access::ask_user(server, &handle, &self.dialog, request(&app_id, selected)).await;
        let granted = match outcome {
            Outcome::Answered { granted: true, .. } => selected,
            Outcome::Answered { granted: false, .. } => {
                info!(app_id = %app_id, "remote control denied");
                return (RESPONSE_DENIED, Results::new());
            }
            Outcome::Ended => return (RESPONSE_ENDED, Results::new()),
        };
        // The session may have closed while the dialog was up.
        match lock(&self.sessions).get_mut(&session_handle) {
            Some(session) => session.granted = granted,
            None => return (RESPONSE_ENDED, Results::new()),
        }
        info!(app_id = %app_id, devices = granted, "remote control allowed");
        let mut results = Results::new();
        results.insert("devices".to_owned(), OwnedValue::from(granted));
        results.insert("clipboard_enabled".to_owned(), OwnedValue::from(false));
        (RESPONSE_GRANTED, results)
    }

    #[zbus(name = "ConnectToEIS", out_args("fd"))]
    async fn connect_to_eis(
        &self,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Results,
    ) -> Result<zvariant::OwnedFd, PortalError> {
        let granted = match lock(&self.sessions).get(&session_handle) {
            Some(session) if session.granted != 0 && session.eis.is_none() => session.granted,
            Some(session) if session.eis.is_some() => {
                return Err(PortalError::NotAllowed(
                    "the session is already connected".to_owned(),
                ));
            }
            _ => {
                return Err(PortalError::NotAllowed(
                    "the session was not started".to_owned(),
                ));
            }
        };
        let Some((request, socket)) = self.broker.connect(granted).await else {
            return Err(PortalError::Failed(
                "Denial refused the connection".to_owned(),
            ));
        };
        match lock(&self.sessions).get_mut(&session_handle) {
            Some(session) => session.eis = Some(request),
            None => {
                // Closed while deniald answered.
                self.broker.close(request);
                return Err(PortalError::NotAllowed("the session was closed".to_owned()));
            }
        }
        Ok(zvariant::OwnedFd::from(socket))
    }

    #[zbus(property, name = "AvailableDeviceTypes")]
    fn available_device_types(&self) -> u32 {
        AVAILABLE_DEVICES
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

/// The Access dialog's question for `devices`.
fn request(app_id: &str, devices: u32) -> serde_json::Value {
    let what = match devices {
        EIS_DEVICE_KEYBOARD => "your keyboard",
        EIS_DEVICE_POINTER => "your mouse",
        _ => "your keyboard and mouse",
    };
    let who = if app_id.is_empty() {
        "An app".to_owned()
    } else {
        app_id.to_owned()
    };
    json!({
        "type": "request",
        "schema": access::SCHEMA,
        "appId": app_id,
        "title": "Allow remote control?",
        "subtitle": format!("{who} wants to use {what}."),
        "body": "It can type and click in every app until it stops.",
        "grantLabel": "Allow",
        "denyLabel": "Deny",
        "choices": [],
    })
}

/// `org.freedesktop.impl.portal.Session` for one remote-desktop session.
struct SessionInterface {
    path: OwnedObjectPath,
    broker: Arc<EisBroker>,
    sessions: Sessions,
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.Session",
    introspection_docs = false
)]
impl SessionInterface {
    #[zbus(name = "Close")]
    async fn close(&self, #[zbus(object_server)] server: &ObjectServer) {
        let session = lock(&self.sessions).remove(&self.path);
        if let Some(request) = session.and_then(|session| session.eis) {
            self.broker.close(request);
        }
        let _ = server.remove::<SessionInterface, _>(&self.path).await;
    }

    #[zbus(signal, name = "Closed")]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_names_what_the_app_gets() {
        let both = request("org.example.Remote", AVAILABLE_DEVICES);
        assert_eq!(
            both["subtitle"],
            "org.example.Remote wants to use your keyboard and mouse."
        );
        assert_eq!(
            request("", EIS_DEVICE_POINTER)["subtitle"],
            "An app wants to use your mouse."
        );
        assert_eq!(both["schema"], access::SCHEMA);
    }
}
