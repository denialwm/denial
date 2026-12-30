//! `org.freedesktop.impl.portal.RemoteDesktop`, input only: an app the user
//! allows gets an EIS connection (libei) for a keyboard, a pointer or both.
//!
//! Start asks the user through the Access dialog. An app with an ID can be
//! answered for good: the portal permission store keeps the answer in table
//! `denial`, entry `remote-desktop`, by app ID: `yes` for "Always allow",
//! `no` for "Never allow", `ask` once it was asked, as for Denial's other
//! permissions, and Settings lists and changes them. A remembered answer
//! covers whatever devices the app asks for. An answer stored for an app
//! without an ID would hold for every other app without one, so such an app
//! is asked every time, unless it asks to persist (`persist_mode`): then the
//! user may let it back in without a question, for the devices they allowed,
//! and only the app that has the frontend's token is. For an app with an ID
//! the stored answer alone decides, so changing it in Settings always holds.
//! ConnectToEIS then asks deniald for a connection limited to the devices
//! the user allowed, and closing the session ends it. Screen sharing
//! inside a remote-desktop session and the older `Notify*` methods are not
//! offered.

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
use zbus::zvariant::{self, OwnedObjectPath, OwnedValue, Value};

use crate::access::{self, Outcome, RESPONSE_DENIED, RESPONSE_ENDED, RESPONSE_GRANTED};
use crate::persistence::{self, Persist};

/// The devices this backend offers: a keyboard and a pointer, no touch.
const AVAILABLE_DEVICES: u32 = EIS_DEVICE_KEYBOARD | EIS_DEVICE_POINTER;

const PERMISSION_STORE_SERVICE: &str = "org.freedesktop.impl.portal.PermissionStore";
const PERMISSION_STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
const PERMISSION_STORE_INTERFACE: &str = "org.freedesktop.impl.portal.PermissionStore";
const PERMISSION_TABLE: &str = "denial";
const PERMISSION_ID: &str = "remote-desktop";
/// The Access choice that makes an answer "always" or "never".
const REMEMBER_CHOICE: &str = "remember";
/// The Access choice, a switch, that lets an app without an ID back in.
const RESTORE_CHOICE: &str = "restore";
/// Stored answers. Any other value asks, like `ask`.
const ALLOWED: &str = "yes";
const DENIED: &str = "no";
const ASKED: &str = "ask";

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
    persist: Persist,
    /// The devices an earlier session was let back in for.
    restored: Option<u32>,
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
                session.persist = Persist::asked(&options);
                session.restored = persistence::restored(&options);
                (RESPONSE_GRANTED, Results::new())
            }
            _ => (RESPONSE_ENDED, Results::new()),
        }
    }

    #[zbus(name = "Start", out_args("response", "results"))]
    async fn start(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: Results,
    ) -> (u32, Results) {
        let (selected, persist, restored) = match lock(&self.sessions).get(&session_handle) {
            Some(session) if session.granted == 0 && session.selected != 0 => {
                (session.selected, session.persist, session.restored)
            }
            _ => return (RESPONSE_ENDED, Results::new()),
        };
        let stored = stored_answer(connection, &app_id).await;
        // Whether it is allowed, and whether that also holds the next time.
        let (allowed, lasting) = match remembered(&app_id, &stored, selected, restored) {
            Some(allowed) => {
                info!(app_id = %app_id, allowed, "remote control answered as remembered");
                (allowed, true)
            }
            None => {
                let question = request(&app_id, selected, persist);
                let outcome = access::ask_user(server, &handle, &self.dialog, question).await;
                let Outcome::Answered {
                    granted, selected, ..
                } = outcome
                else {
                    return (RESPONSE_ENDED, Results::new());
                };
                let remember = selected
                    .get(remember_choice(&app_id))
                    .is_some_and(|value| value == "true");
                if let Some(value) = answer_to_store(&app_id, granted, remember, &stored)
                    && let Err(error) = store_answer(connection, &app_id, value).await
                {
                    warn!(%error, app_id = %app_id, "could not store an app's remote-control answer");
                }
                (granted, remember)
            }
        };
        if !allowed {
            info!(app_id = %app_id, "remote control denied");
            return (RESPONSE_DENIED, Results::new());
        }
        let granted = selected;
        // The session may have closed while the dialog was up.
        match lock(&self.sessions).get_mut(&session_handle) {
            Some(session) => session.granted = granted,
            None => return (RESPONSE_ENDED, Results::new()),
        }
        info!(app_id = %app_id, devices = granted, "remote control allowed");
        let mut results = Results::new();
        results.insert("devices".to_owned(), OwnedValue::from(granted));
        results.insert("clipboard_enabled".to_owned(), OwnedValue::from(false));
        if lasting {
            persistence::keep(&mut results, persist, Value::from(granted));
        }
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

/// An app's answer in the permission store.
#[derive(Debug, PartialEq)]
enum Stored {
    /// The store could not be read.
    Unknown,
    /// The app was never asked.
    Never,
    Value(String),
}

async fn stored_answer(connection: &zbus::Connection, app_id: &str) -> Stored {
    if app_id.is_empty() {
        return Stored::Never;
    }
    let reply = connection
        .call_method(
            Some(PERMISSION_STORE_SERVICE),
            PERMISSION_STORE_PATH,
            Some(PERMISSION_STORE_INTERFACE),
            "Lookup",
            &(PERMISSION_TABLE, PERMISSION_ID),
        )
        .await;
    let reply = match reply {
        Ok(reply) => reply,
        // The entry exists once something was stored in it.
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.portal.Error.NotFound" =>
        {
            return Stored::Never;
        }
        Err(error) => {
            warn!(%error, "could not read stored remote-control answers");
            return Stored::Unknown;
        }
    };
    match reply
        .body()
        .deserialize::<(HashMap<String, Vec<String>>, OwnedValue)>()
    {
        Ok((permissions, _)) => match permissions.get(app_id).and_then(|values| values.first()) {
            Some(value) => Stored::Value(value.clone()),
            None => Stored::Never,
        },
        Err(error) => {
            warn!(%error, "could not read stored remote-control answers");
            Stored::Unknown
        }
    }
}

async fn store_answer(
    connection: &zbus::Connection,
    app_id: &str,
    value: &str,
) -> zbus::Result<()> {
    connection
        .call_method(
            Some(PERMISSION_STORE_SERVICE),
            PERMISSION_STORE_PATH,
            Some(PERMISSION_STORE_INTERFACE),
            "SetPermission",
            &(PERMISSION_TABLE, true, PERMISSION_ID, app_id, vec![value]),
        )
        .await
        .map(drop)
}

/// The answer an app already has for the devices it asks for: the stored one,
/// or for an app without an ID what its last session was let back in for.
fn remembered(app_id: &str, stored: &Stored, devices: u32, restored: Option<u32>) -> Option<bool> {
    match stored {
        _ if app_id.is_empty() => {
            restored.and_then(|allowed| (devices & !allowed == 0).then_some(true))
        }
        Stored::Value(value) if value == ALLOWED => Some(true),
        Stored::Value(value) if value == DENIED => Some(false),
        _ => None,
    }
}

/// What to store after the user answered: the answer when they asked to
/// remember it, else `ask` for an app never asked before, so Settings lists
/// it. Nothing for an app without an ID.
fn answer_to_store(
    app_id: &str,
    granted: bool,
    remember: bool,
    stored: &Stored,
) -> Option<&'static str> {
    if app_id.is_empty() {
        None
    } else if remember {
        Some(if granted { ALLOWED } else { DENIED })
    } else if *stored == Stored::Never {
        Some(ASKED)
    } else {
        None
    }
}

/// The choice that makes an app's answer hold the next time too.
fn remember_choice(app_id: &str) -> &'static str {
    if app_id.is_empty() {
        RESTORE_CHOICE
    } else {
        REMEMBER_CHOICE
    }
}

/// The Access dialog's question for `devices`. An app with an ID can be
/// answered for good: Denial's dialog shows the remember choice as "Always
/// allow" and "Never allow". One without can only be let back in, when it
/// asks for that: a switch, off until the user turns it on.
fn request(app_id: &str, devices: u32, persist: Persist) -> serde_json::Value {
    let label = match persist {
        _ if !app_id.is_empty() => Some("Remember this answer"),
        Persist::No => None,
        Persist::WhileRunning => Some("Allow without asking while it runs"),
        Persist::Always => Some("Always allow without asking"),
    };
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
        "choices": label.map_or_else(
            || json!([]),
            |label| json!([{
                "id": remember_choice(app_id),
                "label": label,
                "options": [],
                "initial": "false",
            }]),
        ),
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
        let both = request("org.example.Remote", AVAILABLE_DEVICES, Persist::No);
        assert_eq!(
            both["subtitle"],
            "org.example.Remote wants to use your keyboard and mouse."
        );
        assert_eq!(
            request("", EIS_DEVICE_POINTER, Persist::No)["subtitle"],
            "An app wants to use your mouse."
        );
        assert_eq!(both["schema"], access::SCHEMA);
    }

    #[test]
    fn only_an_app_with_an_id_can_be_answered_for_good() {
        for persist in [Persist::No, Persist::WhileRunning, Persist::Always] {
            let choices = &request("org.example.Remote", AVAILABLE_DEVICES, persist)["choices"];
            assert_eq!(choices[0]["id"], REMEMBER_CHOICE);
            assert_eq!(choices[0]["initial"], "false");
        }
        let none = request("", AVAILABLE_DEVICES, Persist::No);
        assert_eq!(none["choices"], json!([]));
    }

    #[test]
    fn an_app_without_an_id_can_be_let_back_in_when_it_asks() {
        let choices = |persist| request("", AVAILABLE_DEVICES, persist)["choices"].clone();
        for persist in [Persist::WhileRunning, Persist::Always] {
            // Not "remember", which would also offer "Never allow".
            assert_eq!(choices(persist)[0]["id"], RESTORE_CHOICE);
            assert_eq!(choices(persist)[0]["initial"], "false");
        }
        assert_ne!(
            choices(Persist::WhileRunning)[0]["label"],
            choices(Persist::Always)[0]["label"]
        );
        let restores = |devices, allowed| remembered("", &Stored::Never, devices, allowed);
        let both = AVAILABLE_DEVICES;
        assert_eq!(restores(both, Some(both)), Some(true));
        assert_eq!(restores(EIS_DEVICE_POINTER, Some(both)), Some(true));
        // It asks for more than it was allowed.
        assert_eq!(restores(both, Some(EIS_DEVICE_POINTER)), None);
        assert_eq!(restores(both, None), None);
    }

    #[test]
    fn a_stored_answer_holds_against_an_earlier_session() {
        let app = "org.example.Remote";
        let devices = AVAILABLE_DEVICES;
        let restores = |stored: &Stored| remembered(app, stored, devices, Some(devices));
        // The user set the app back to "ask", or to "never", in Settings.
        assert_eq!(restores(&Stored::Value(ASKED.to_owned())), None);
        assert_eq!(restores(&Stored::Value(DENIED.to_owned())), Some(false));
        assert_eq!(restores(&Stored::Unknown), None);
    }

    #[test]
    fn a_remembered_answer_decides_without_asking() {
        let value = |value: &str| Stored::Value(value.to_owned());
        let remembered =
            |app: &str, stored: &Stored| remembered(app, stored, AVAILABLE_DEVICES, None);
        let app = "org.example.Remote";
        assert_eq!(remembered(app, &value(ALLOWED)), Some(true));
        assert_eq!(remembered(app, &value(DENIED)), Some(false));
        assert_eq!(remembered(app, &value(ASKED)), None);
        assert_eq!(remembered(app, &value("other")), None);
        assert_eq!(remembered(app, &Stored::Never), None);
        assert_eq!(remembered(app, &Stored::Unknown), None);
        // An answer stored for no ID would hold for every app without one.
        assert_eq!(remembered("", &value(ALLOWED)), None);
    }

    #[test]
    fn the_store_keeps_remembered_answers_and_lists_asked_apps() {
        let app = "org.example.Remote";
        let asked = Stored::Value(ASKED.to_owned());
        assert_eq!(answer_to_store(app, true, true, &asked), Some(ALLOWED));
        assert_eq!(
            answer_to_store(app, false, true, &Stored::Never),
            Some(DENIED)
        );
        assert_eq!(
            answer_to_store(app, true, false, &Stored::Never),
            Some(ASKED)
        );
        assert_eq!(answer_to_store(app, false, false, &asked), None);
        assert_eq!(answer_to_store(app, true, false, &Stored::Unknown), None);
        assert_eq!(answer_to_store("", true, true, &Stored::Never), None);
    }
}
