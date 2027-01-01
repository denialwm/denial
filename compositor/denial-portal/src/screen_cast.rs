//! `org.freedesktop.impl.portal.ScreenCast`: the screens and windows an app
//! records.
//!
//! xdg-desktop-portal-wlr makes the PipeWire streams, one per session. It
//! knows no session with several sources and cannot ask whether an app may
//! come back. This stands between it and the xdg-desktop-portal frontend and
//! adds both: Start asks the user once and then opens one session of the
//! wlroots backend for each source. What that backend itself says about
//! persistence is not passed on: up to 0.8.4 it lets every app back in, by
//! connector name and without a word to the user.
//!
//! That backend has a source chosen by a program, its `chooser_cmd`: it
//! writes a line for each source and reads the chosen one. Denial makes that
//! `denial-portal --choose-source`, which passes the lines to this process
//! (`dev.denial.ScreenShare`), where the request is known. The answer is
//! what the user let the app record earlier, when all of it is still there,
//! or else comes from the picker. The wlroots backend stands still while it
//! waits for that answer, so nothing here may call it meanwhile.
//!
//! The picker is Denial's Polkit agent program (denial-apps `apps/polkit`)
//! started as `PROGRAM --screen-share`, with lines on stdin and stdout:
//!
//! | Direction | Line | Meaning |
//! | --- | --- | --- |
//! | → picker | `Option: multiple` | several sources may be picked |
//! | → picker | `Option: remember` | offer to let the app record the same again without asking |
//! | → picker | `Option: remember-while-running` | the same, until the app ends |
//! | → picker | `Monitor: NAME DESCRIPTION`, `Window: TITLE (IDENTIFIER)` | a source |
//! | picker → | a source's line as it came | picked, one line per source |
//! | picker → | `Option: remember` | the user lets the app record them again |
//!
//! Options come first. A picker leaves out the lines it does not know, and
//! one that ends without a source declines.
//!
//! What an app may record again is an entry in the portal permission store,
//! the frontend's. When Settings takes one back, the share that goes on
//! because of it ends too: the frontend stores the entry of a running share
//! again when that share ends, whether or not it was deleted meanwhile. So
//! Settings has the shares ended first (`End`), waits until the frontend has
//! stored their entries, and deletes them then.

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{Value as Json, json};
use tracing::{info, warn};
use zbus::object_server::{ObjectServer, SignalEmitter};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::access::{Dialog, POLL_INTERVAL, RESPONSE_ENDED, RESPONSE_GRANTED, RequestInterface};
use crate::persistence::{self, Persist};

const WLR_SERVICE: &str = "org.freedesktop.impl.portal.desktop.wlr";
const SESSION_INTERFACE: &str = "org.freedesktop.impl.portal.Session";
const CHOOSER_INTERFACE: &str = "dev.denial.ScreenShare";
const PERMISSION_STORE: &str = "org.freedesktop.impl.portal.PermissionStore";
const PERMISSION_STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
/// The frontend's table of what apps may record again, by token.
const PERMISSION_TABLE: &str = "screencast";
/// Where the wlroots backend keeps the sessions opened here.
const STREAMS_PATH: &str = "/dev/denial/ScreenShare";
/// The longest list of sources, and the longest answer.
const LONGEST: u64 = 1 << 20;
/// deniald answers at once; the bound only keeps a picker from waiting on it.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const REMEMBER: &str = "Option: remember";

type Results = HashMap<String, OwnedValue>;
/// A PipeWire node and its properties.
type Stream = (u32, Results);
/// A source as `restore_data` keeps it: kind, name and, for a screen,
/// identity.
type Saved = (String, String, String);

#[zbus::proxy(
    interface = "org.freedesktop.impl.portal.ScreenCast",
    default_service = "org.freedesktop.impl.portal.desktop.wlr",
    default_path = "/org/freedesktop/portal/desktop",
    gen_blocking = false
)]
trait Backend {
    fn create_session(
        &self,
        handle: &ObjectPath<'_>,
        session_handle: &ObjectPath<'_>,
        app_id: &str,
        options: &Results,
    ) -> zbus::Result<(u32, Results)>;

    fn select_sources(
        &self,
        handle: &ObjectPath<'_>,
        session_handle: &ObjectPath<'_>,
        app_id: &str,
        options: &Results,
    ) -> zbus::Result<(u32, Results)>;

    fn start(
        &self,
        handle: &ObjectPath<'_>,
        session_handle: &ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        options: &Results,
    ) -> zbus::Result<(u32, Results)>;

    #[zbus(property)]
    fn available_source_types(&self) -> zbus::fdo::Result<u32>;

    #[zbus(property)]
    fn available_cursor_modes(&self) -> zbus::fdo::Result<u32>;

    #[zbus(property, name = "version")]
    fn version(&self) -> zbus::fdo::Result<u32>;
}

/// The wlroots backend, started by the bus when it does not run yet.
async fn backend(connection: &zbus::Connection) -> zbus::Result<BackendProxy<'static>> {
    BackendProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

/// What the backend returned, or its response when that is not success.
fn granted(reply: zbus::Result<(u32, Results)>) -> Result<Results, u32> {
    match reply {
        Ok((RESPONSE_GRANTED, results)) => Ok(results),
        Ok((response, _)) => Err(response),
        Err(error) => {
            warn!(%error, "xdg-desktop-portal-wlr did not share a source");
            Err(RESPONSE_ENDED)
        }
    }
}

/// `denial-portal --choose-source`: asks the running portal which of the
/// sources on stdin to share, and writes it to stdout.
pub(crate) fn choose_source() -> Result<(), Box<dyn Error>> {
    let mut offered = Vec::new();
    io::stdin().take(LONGEST).read_to_end(&mut offered)?;
    let chosen: String = zbus::blocking::Connection::session()?
        .call_method(
            Some(crate::SERVICE_NAME),
            crate::OBJECT_PATH,
            Some(CHOOSER_INTERFACE),
            "Choose",
            &String::from_utf8_lossy(&offered),
        )?
        .body()
        .deserialize()?;
    if !chosen.is_empty() {
        println!("{chosen}");
    }
    Ok(())
}

/// A display Denial shows, and who it is: its EDID's maker, model and, when
/// it has one, serial number, as `color.icc.get` reports them.
#[derive(Clone, Debug, PartialEq)]
struct Display {
    connector: String,
    identity: Option<String>,
}

/// Something shared, by what finds the same thing again and nothing else.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    Screen(Display),
    /// The compositor's identifier, which no other window ever gets.
    Window(String),
}

impl Source {
    /// What finds `line`'s source again; none for a screen that could be
    /// mistaken for another.
    fn of(line: &str, displays: &[Display]) -> Option<Self> {
        if let Some(window) = window(line) {
            return Some(Self::Window(window.to_owned()));
        }
        let connector = screen(line)?;
        let display = displays
            .iter()
            .find(|display| display.connector == connector)?;
        display.find(displays)?;
        Some(Self::Screen(display.clone()))
    }

    /// The line offered for this source now.
    fn find<'a>(&self, offered: &[&'a str], displays: &[Display]) -> Option<&'a str> {
        let mut offered = offered.iter().copied();
        match self {
            Self::Screen(display) => {
                let connector = display.find(displays)?;
                offered.find(|line| screen(line) == Some(connector))
            }
            Self::Window(identifier) => offered.find(|line| window(line) == Some(identifier)),
        }
    }

    fn saved(&self) -> Saved {
        match self {
            Self::Screen(display) => (
                "screen".to_owned(),
                display.connector.clone(),
                display.identity.clone().unwrap_or_default(),
            ),
            Self::Window(identifier) => ("window".to_owned(), identifier.clone(), String::new()),
        }
    }

    fn read((kind, name, identity): Saved) -> Option<Self> {
        match kind.as_str() {
            "screen" => Some(Self::Screen(Display {
                connector: name,
                identity: Some(identity).filter(|identity| !identity.is_empty()),
            })),
            "window" => Some(Self::Window(name)),
            _ => None,
        }
    }
}

impl Display {
    /// The connector this display is on now. A display with a serial number
    /// is followed to another connector; one without must be where it was,
    /// and one without an EDID must be a built-in panel. Twins, which say
    /// they are the same display, are not told apart.
    fn find<'a>(&self, displays: &'a [Display]) -> Option<&'a str> {
        let mut same = displays.iter().filter(|display| match &self.identity {
            Some(_) => display.identity == self.identity,
            None => *display == self,
        });
        let found = same.next().filter(|_| same.next().is_none())?;
        let known = match &self.identity {
            Some(identity) => identity.split('/').count() > 2 || found.connector == self.connector,
            None => ["eDP-", "DSI-", "LVDS-"]
                .iter()
                .any(|panel| self.connector.starts_with(panel)),
        };
        known.then_some(found.connector.as_str())
    }
}

/// The connector of a screen's line.
fn screen(line: &str) -> Option<&str> {
    line.strip_prefix("Monitor: ")?.split(' ').next()
}

/// The identifier of a window's line.
fn window(line: &str) -> Option<&str> {
    let (_, identifier) = line
        .strip_prefix("Window: ")?
        .strip_suffix(')')?
        .rsplit_once(" (")?;
    Some(identifier)
}

/// What an app asks to record, from SelectSources.
#[derive(Clone, Default)]
struct Request {
    multiple: bool,
    persist: Persist,
    /// What it was let back in for; empty when it is to be asked.
    restore: Vec<Source>,
}

impl Request {
    fn read(options: &Results) -> Self {
        Self {
            multiple: options
                .get("multiple")
                .and_then(|value| bool::try_from(value).ok())
                .unwrap_or(false),
            persist: Persist::asked(options),
            restore: persistence::restored::<Vec<Saved>>(options)
                .and_then(|saved| saved.into_iter().map(Source::read).collect())
                .unwrap_or_default(),
        }
    }
}

#[derive(Default)]
struct Answer {
    /// The chosen lines the wlroots backend has not asked for yet.
    lines: VecDeque<String>,
    /// What the app may record again; empty when it is to be asked.
    lasting: Vec<Source>,
}

/// The Start that is being answered.
struct Share {
    request: Request,
    /// The app withdrew its request.
    closed: async_channel::Receiver<()>,
    answer: Option<Answer>,
}

/// Answers the wlroots backend's question which source to share.
pub(crate) struct Chooser {
    picker: PathBuf,
    /// deniald's control socket, which knows the displays.
    control: PathBuf,
    share: Mutex<Option<Share>>,
}

impl Chooser {
    pub(crate) fn new(picker: PathBuf, control: PathBuf) -> Self {
        Self {
            picker,
            control,
            share: Mutex::new(None),
        }
    }

    /// The one of the `offered` lines to share, none when the user declines.
    /// Blocks while the picker is up; called on a worker thread.
    fn choose(&self, offered: &str) -> io::Result<Option<String>> {
        let offered: Vec<&str> = offered
            .lines()
            .filter(|line| screen(line).is_some() || window(line).is_some())
            .collect();
        let (request, closed) = match &mut *lock(&self.share) {
            Some(Share {
                answer: Some(answer),
                ..
            }) => {
                let next = answer.lines.pop_front();
                return Ok(next.filter(|line| offered.contains(&line.as_str())));
            }
            Some(share) => (share.request.clone(), Some(share.closed.clone())),
            // Not for a Start of ours: someone asked that backend directly.
            None => (Request::default(), None),
        };
        let mut answer = match self.restore(&request, &offered) {
            Some(answer) => answer,
            None => self.ask(&request, &offered, closed.as_ref())?,
        };
        let first = answer.lines.pop_front();
        if let Some(share) = &mut *lock(&self.share) {
            share.answer = Some(answer);
        }
        Ok(first)
    }

    /// What the app was let back in for, when every part of it is offered.
    fn restore(&self, request: &Request, offered: &[&str]) -> Option<Answer> {
        let sources = &request.restore;
        if sources.is_empty() || (sources.len() > 1 && !request.multiple) {
            return None;
        }
        let displays = self.displays();
        let lines = sources
            .iter()
            .map(|source| source.find(offered, &displays).map(str::to_owned))
            .collect::<Option<VecDeque<_>>>();
        info!(
            sources = sources.len(),
            found = lines.is_some(),
            "an app asks to record again what it was let back in for"
        );
        Some(Answer {
            lines: lines?,
            lasting: sources.clone(),
        })
    }

    /// Has the user pick.
    fn ask(
        &self,
        request: &Request,
        offered: &[&str],
        closed: Option<&async_channel::Receiver<()>>,
    ) -> io::Result<Answer> {
        let mut question = String::new();
        if request.multiple {
            question.push_str("Option: multiple\n");
        }
        match request.persist {
            Persist::No => {}
            Persist::WhileRunning => question.push_str("Option: remember-while-running\n"),
            Persist::Always => question.push_str("Option: remember\n"),
        }
        for line in offered {
            question.push_str(line);
            question.push('\n');
        }
        let picked = pick(&self.picker, &question, closed)?;
        let mut answer = Answer::default();
        for line in picked.lines().filter(|line| offered.contains(line)) {
            let again = answer.lines.iter().any(|picked| picked == line);
            if !again && (request.multiple || answer.lines.is_empty()) {
                answer.lines.push_back(line.to_owned());
            }
        }
        if request.persist != Persist::No && picked.lines().any(|line| line == REMEMBER) {
            let displays = self.displays();
            let sources = answer.lines.iter().map(|line| Source::of(line, &displays));
            answer.lasting = sources.collect::<Option<_>>().unwrap_or_else(|| {
                info!("a shared screen cannot be told from others; the app will ask again");
                Vec::new()
            });
        }
        Ok(answer)
    }

    /// The displays Denial shows. Without them no screen is found again, and
    /// the user is asked.
    fn displays(&self) -> Vec<Display> {
        displays(&self.control).unwrap_or_else(|error| {
            warn!(%error, "could not ask Denial for its displays");
            Vec::new()
        })
    }

    /// Whether the user picked more than the wlroots backend was told.
    fn has_more(&self) -> bool {
        lock(&self.share)
            .as_ref()
            .and_then(|share| share.answer.as_ref())
            .is_some_and(|answer| !answer.lines.is_empty())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn displays(control: &Path) -> io::Result<Vec<Display>> {
    let mut socket = UnixStream::connect(control)?;
    socket.set_read_timeout(Some(CONTROL_TIMEOUT))?;
    socket.set_write_timeout(Some(CONTROL_TIMEOUT))?;
    let request = json!({"version": 1, "id": 1, "method": "color.icc.get"});
    writeln!(socket, "{request}")?;
    let mut reply = String::new();
    BufReader::new(socket.take(LONGEST)).read_line(&mut reply)?;
    let reply: Json = serde_json::from_str(&reply)?;
    let outputs = reply["result"]["outputs"]
        .as_array()
        .ok_or_else(|| io::Error::other("Denial named no displays"))?;
    Ok(outputs
        .iter()
        .filter_map(|output| {
            Some(Display {
                connector: output["output"].as_str()?.to_owned(),
                identity: output["display"].as_str().map(str::to_owned),
            })
        })
        .collect())
}

/// Runs the picker to its answer, which is empty when the request is
/// withdrawn meanwhile.
fn pick(
    picker: &Path,
    question: &str,
    closed: Option<&async_channel::Receiver<()>>,
) -> io::Result<String> {
    // A file, not a pipe: a picker that does not read holds nothing up.
    let mut input = tempfile::tempfile()?;
    input.write_all(question.as_bytes())?;
    input.rewind()?;
    let (ours, theirs) = UnixStream::pair()?;
    let child = Command::new(picker)
        .arg("--screen-share")
        .stdin(input)
        .stdout(OwnedFd::from(theirs))
        .spawn()
        .map_err(|error| io::Error::other(format!("could not start the picker: {error}")))?;
    let _picker = Dialog(child);
    ours.set_read_timeout(Some(POLL_INTERVAL))?;
    let mut ours = ours.take(LONGEST);
    let mut answer = Vec::new();
    loop {
        if closed.is_some_and(|closed| closed.try_recv().is_ok()) {
            return Ok(String::new());
        }
        match ours.read_to_end(&mut answer) {
            Ok(_) => return Ok(String::from_utf8_lossy(&answer).into_owned()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error),
        }
    }
}

/// What Denial's own programs call: `denial-portal --choose-source` and
/// Settings.
pub(crate) struct ChooserInterface {
    pub(crate) chooser: Arc<Chooser>,
    pub(crate) sessions: Sessions,
}

#[zbus::interface(name = "dev.denial.ScreenShare", introspection_docs = false)]
impl ChooserInterface {
    /// Which of the `offered` lines to share; empty when none is.
    #[zbus(name = "Choose")]
    async fn choose(&self, offered: String) -> String {
        let (chosen, choice) = async_channel::bounded(1);
        let chooser = Arc::clone(&self.chooser);
        let worker = thread::Builder::new()
            .name("screen-share".to_owned())
            .spawn(move || {
                let line = chooser.choose(&offered).unwrap_or_else(|error| {
                    warn!(%error, "the screen-share picker failed");
                    None
                });
                let _ = chosen.send_blocking(line);
            });
        if let Err(error) = worker {
            warn!(%error, "could not start the screen-share picker");
        }
        choice.recv().await.ok().flatten().unwrap_or_default()
    }

    /// Ends the shares that go on because of these entries of the frontend's
    /// and says how many there were. The frontend stores the entry of each
    /// again after this.
    #[zbus(name = "End")]
    async fn end(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
        tokens: Vec<String>,
    ) -> u32 {
        let mut ended = Vec::new();
        for token in tokens {
            if let Some(lasting) = Lasting::stored(connection, &token).await {
                ended.extend(
                    lock(&self.sessions)
                        .extract_if(|_, session| session.lasting.as_ref() == Some(&lasting)),
                );
            }
        }
        let count = ended.len() as u32;
        let mut streams = Vec::new();
        for (path, session) in ended {
            let _ = connection
                .emit_signal(None::<&str>, &path, SESSION_INTERFACE, "Closed", &())
                .await;
            let _ = server.remove::<SessionInterface, _>(&path).await;
            streams.extend(session.streams);
        }
        if count > 0 {
            info!(count, "screen sharing ended with its permission");
        }
        // The wlroots backend answers late while it waits for a picker.
        let bus = connection.clone();
        connection
            .executor()
            .spawn(
                async move { close_streams(&bus, streams).await },
                "close streams",
            )
            .detach();
        count
    }
}

/// What an app may record again, until the user takes it back.
#[derive(Debug, PartialEq)]
struct Lasting {
    app_id: String,
    sources: Vec<Saved>,
}

impl Lasting {
    /// What the frontend's entry `token` says, if it is there and ours.
    async fn stored(connection: &zbus::Connection, token: &str) -> Option<Self> {
        let reply = connection
            .call_method(
                Some(PERMISSION_STORE),
                PERMISSION_STORE_PATH,
                Some(PERMISSION_STORE),
                "Lookup",
                &(PERMISSION_TABLE, token),
            )
            .await
            .ok()?;
        let (apps, data): (HashMap<String, Vec<String>>, OwnedValue) =
            reply.body().deserialize().ok()?;
        Some(Self {
            app_id: apps.into_keys().next()?,
            sources: persistence::allowed(data)?,
        })
    }
}

#[derive(Default)]
pub(crate) struct Session {
    /// What SelectSources asked for, until Start: the options that are the
    /// wlroots backend's, and the rest.
    selected: Option<(Results, Request)>,
    /// The wlroots backend's sessions, one for each source.
    streams: Vec<OwnedObjectPath>,
    /// What the frontend stores about it, once it started.
    lasting: Option<Lasting>,
}

pub(crate) type Sessions = Arc<Mutex<HashMap<OwnedObjectPath, Session>>>;

pub(crate) struct ScreenCastInterface {
    chooser: Arc<Chooser>,
    pub(crate) sessions: Sessions,
    /// Held through a Start: the wlroots backend's question does not say
    /// which session it is about, and it asks one at a time.
    turn: async_lock::Mutex<()>,
    next_stream: AtomicU32,
}

impl ScreenCastInterface {
    pub(crate) fn new(chooser: Arc<Chooser>) -> Self {
        Self {
            chooser,
            sessions: Sessions::default(),
            turn: async_lock::Mutex::new(()),
            next_stream: AtomicU32::new(1),
        }
    }

    /// Opens a session of the wlroots backend for one source, which that
    /// backend has the chooser choose, and starts it. `opened` gains the
    /// session even when it does not start.
    async fn open(
        &self,
        backend: &BackendProxy<'_>,
        app_id: &str,
        options: &Results,
        opened: &mut Vec<OwnedObjectPath>,
    ) -> Result<Vec<Stream>, u32> {
        // The backend outlives this process, and a path it knows is refused.
        let owner = backend
            .inner()
            .connection()
            .unique_name()
            .map(|name| name.trim_start_matches(':').replace('.', "_"))
            .unwrap_or_default();
        let number = self.next_stream.fetch_add(1, Ordering::Relaxed);
        let path = |name: String| OwnedObjectPath::try_from(name).map_err(|_| RESPONSE_ENDED);
        let session = path(format!("{STREAMS_PATH}/stream_{owner}_{number}"))?;
        let handle = path(format!("{STREAMS_PATH}/request_{owner}_{number}"))?;
        let none = Results::new();
        let created = backend.create_session(&handle, &session, app_id, &none);
        granted(created.await)?;
        opened.push(session.clone());
        // The backend has the source chosen in here.
        let selected = backend.select_sources(&handle, &session, app_id, options);
        granted(selected.await)?;
        let started = backend.start(&handle, &session, app_id, "", &none);
        granted(started.await)?
            .remove("streams")
            .and_then(|streams| Vec::try_from(streams).ok())
            .ok_or(RESPONSE_ENDED)
    }

    /// The streams of everything the user picks, or the response that ends
    /// the request.
    async fn open_all(
        &self,
        backend: &BackendProxy<'_>,
        app_id: &str,
        options: &Results,
        opened: &mut Vec<OwnedObjectPath>,
    ) -> Result<Vec<Stream>, u32> {
        let mut streams = self.open(backend, app_id, options, opened).await?;
        while self.chooser.has_more() {
            // Picked, but gone before its stream started.
            let more = self.open(backend, app_id, options, opened).await;
            streams.extend(more.map_err(|_| RESPONSE_ENDED)?);
        }
        Ok(streams)
    }
}

async fn close_streams(connection: &zbus::Connection, streams: Vec<OwnedObjectPath>) {
    for stream in streams {
        // It is gone already when its source is.
        let _ = connection
            .call_method(
                Some(WLR_SERVICE),
                &stream,
                Some(SESSION_INTERFACE),
                "Close",
                &(),
            )
            .await;
    }
}

/// Ends a session when the wlroots backend has ended the last of its
/// streams, as it does when a shared display is unplugged.
pub(crate) fn watch_streams(
    connection: &zbus::blocking::Connection,
    sessions: Sessions,
) -> zbus::Result<()> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(WLR_SERVICE)?
        .interface(SESSION_INTERFACE)?
        .member("Closed")?
        .path_namespace(STREAMS_PATH)?
        .build();
    let ended = zbus::blocking::MessageIterator::for_match_rule(rule, connection, None)?;
    let connection = connection.clone();
    thread::Builder::new()
        .name("screen-share-end".to_owned())
        .spawn(move || {
            for message in ended.flatten() {
                let header = message.header();
                let Some(session) = header.path().and_then(|path| end_stream(&sessions, path))
                else {
                    continue;
                };
                let _ = connection.emit_signal(
                    None::<&str>,
                    &session,
                    SESSION_INTERFACE,
                    "Closed",
                    &(),
                );
                let _ = connection
                    .object_server()
                    .remove::<SessionInterface, _>(&session);
            }
        })?;
    Ok(())
}

/// Forgets a stream that ended; the session it was the last of, if so.
fn end_stream(sessions: &Sessions, stream: &ObjectPath<'_>) -> Option<OwnedObjectPath> {
    let mut sessions = lock(sessions);
    let (path, session) = sessions
        .iter_mut()
        .find(|(_, session)| session.streams.iter().any(|open| **open == *stream))?;
    session.streams.retain(|open| **open != *stream);
    let ended = session.streams.is_empty().then(|| path.clone())?;
    sessions.remove(&ended);
    Some(ended)
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.ScreenCast",
    introspection_docs = false
)]
impl ScreenCastInterface {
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
            sessions: Arc::clone(&self.sessions),
        };
        if let Err(error) = server.at(&session_handle, session).await {
            warn!(%error, session = %session_handle, "could not export a screen-cast session");
            return (RESPONSE_ENDED, Results::new());
        }
        lock(&self.sessions).insert(session_handle, Session::default());
        (RESPONSE_GRANTED, Results::new())
    }

    #[zbus(name = "SelectSources", out_args("response", "results"))]
    async fn select_sources(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        mut options: Results,
    ) -> (u32, Results) {
        let request = Request::read(&options);
        options.retain(|name, _| matches!(name.as_str(), "types" | "cursor_mode"));
        match lock(&self.sessions).get_mut(&session_handle) {
            Some(session) if session.streams.is_empty() => {
                session.selected = Some((options, request));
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
        let selected = lock(&self.sessions)
            .get_mut(&session_handle)
            .and_then(|session| session.selected.take());
        let Some((options, request)) = selected else {
            return (RESPONSE_ENDED, Results::new());
        };
        let persist = request.persist;
        let (close, closed) = async_channel::bounded(1);
        if let Err(error) = server.at(&handle, RequestInterface { closed: close }).await {
            warn!(%error, handle = %handle, "could not export the screen-share request");
            return (RESPONSE_ENDED, Results::new());
        }

        let turn = self.turn.lock().await;
        *lock(&self.chooser.share) = Some(Share {
            request,
            closed,
            answer: None,
        });
        let mut opened = Vec::new();
        let streams = match backend(connection).await {
            Ok(backend) => {
                self.open_all(&backend, &app_id, &options, &mut opened)
                    .await
            }
            Err(error) => {
                warn!(%error, "could not reach xdg-desktop-portal-wlr");
                Err(RESPONSE_ENDED)
            }
        };
        let answer = lock(&self.chooser.share)
            .take()
            .and_then(|share| share.answer)
            .unwrap_or_default();
        drop(turn);
        let _ = server.remove::<RequestInterface, _>(&handle).await;

        let streams = match streams {
            Ok(streams) => streams,
            Err(response) => {
                close_streams(connection, opened).await;
                return (response, Results::new());
            }
        };
        let sources: Vec<_> = answer.lasting.iter().map(Source::saved).collect();
        // The session may have closed while the picker was up.
        let left = match lock(&self.sessions).get_mut(&session_handle) {
            Some(session) => {
                session.streams = opened;
                if persist == Persist::Always && !sources.is_empty() {
                    session.lasting = Some(Lasting {
                        app_id: app_id.clone(),
                        sources: sources.clone(),
                    });
                }
                Vec::new()
            }
            None => opened,
        };
        if !left.is_empty() {
            close_streams(connection, left).await;
            return (RESPONSE_ENDED, Results::new());
        }
        info!(
            app_id = %app_id,
            streams = streams.len(),
            lasting = !sources.is_empty(),
            "screen sharing started"
        );
        let mut results = Results::new();
        if let Ok(streams) = OwnedValue::try_from(Value::from(streams)) {
            results.insert("streams".to_owned(), streams);
        }
        if !sources.is_empty() {
            persistence::keep(&mut results, persist, Value::from(sources));
        }
        (RESPONSE_GRANTED, results)
    }

    #[zbus(property, name = "AvailableSourceTypes")]
    async fn available_source_types(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> zbus::fdo::Result<u32> {
        backend(connection).await?.available_source_types().await
    }

    #[zbus(property, name = "AvailableCursorModes")]
    async fn available_cursor_modes(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> zbus::fdo::Result<u32> {
        backend(connection).await?.available_cursor_modes().await
    }

    /// The wlroots backend's: its streams have the properties it says.
    #[zbus(property, name = "version")]
    async fn version(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> zbus::fdo::Result<u32> {
        backend(connection).await?.version().await
    }
}

/// `org.freedesktop.impl.portal.Session` for one screen-cast session.
struct SessionInterface {
    path: OwnedObjectPath,
    sessions: Sessions,
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.Session",
    introspection_docs = false
)]
impl SessionInterface {
    #[zbus(name = "Close")]
    async fn close(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
    ) {
        let session = lock(&self.sessions).remove(&self.path);
        close_streams(
            connection,
            session.map(|session| session.streams).unwrap_or_default(),
        )
        .await;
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
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    use zbus::blocking::Connection;
    use zbus::blocking::connection::Builder as ConnectionBuilder;

    use super::*;

    const DESK: &str = "Monitor: DP-1 AOC - Q27G3XMN - DP-1";
    const WALL: &str = "Monitor: HDMI-A-1 GSM - LG TV - HDMI-A-1";
    const EDITOR: &str = "Window: notes (draft) - Editor (a1b2c3)";

    fn display(connector: &str, identity: &str) -> Display {
        Display {
            connector: connector.to_owned(),
            identity: Some(identity.to_owned()).filter(|identity| !identity.is_empty()),
        }
    }

    /// Whether what `line` was shared as finds `now`'s line again.
    fn finds(before: &[Display], line: &str, now: &[Display], offered: &[&str]) -> Option<String> {
        Source::of(line, before)?
            .find(offered, now)
            .map(str::to_owned)
    }

    #[test]
    fn a_display_with_a_serial_number_is_followed() {
        let desk = display("DP-1", "AOC/Q27G3XMN/123");
        let wall = display("HDMI-A-1", "GSM/LG TV/9");
        let before = [desk.clone(), wall.clone()];
        let found = finds(&before, DESK, &before, &[WALL, DESK]);
        assert_eq!(found.as_deref(), Some(DESK));
        // The cables changed places: the same display, not the same name.
        let moved = [
            display("HDMI-A-1", "AOC/Q27G3XMN/123"),
            display("DP-1", "GSM/LG TV/9"),
        ];
        let found = finds(&before, DESK, &moved, &[WALL, DESK]);
        assert_eq!(found.as_deref(), Some(WALL));
        // Another display, even one of the same model, took its place.
        let other = [display("DP-1", "AOC/Q27G3XMN/124")];
        assert_eq!(finds(&before, DESK, &other, &[DESK]), None);
        // It is connected but not offered, as when only windows are.
        assert_eq!(finds(&before, DESK, &before, &[EDITOR]), None);
        // Denial did not answer.
        assert_eq!(finds(&before, DESK, &[], &[DESK]), None);
        assert_eq!(Source::of(DESK, &[]), None);
    }

    #[test]
    fn a_display_that_could_be_another_is_not_found() {
        // Without a serial number it has to be where it was.
        let plain = [display("DP-1", "AOC/Q27G3XMN")];
        let found = finds(&plain, DESK, &plain, &[DESK]);
        assert_eq!(found.as_deref(), Some(DESK));
        let moved = [display("HDMI-A-1", "AOC/Q27G3XMN")];
        assert_eq!(finds(&plain, DESK, &moved, &[WALL]), None);
        // Twins, whether they were there when it was shared or came later.
        let one = [display("DP-1", "AOC/Q27G3XMN/1")];
        let twins = [one[0].clone(), display("DP-2", "AOC/Q27G3XMN/1")];
        assert_eq!(Source::of(DESK, &twins), None);
        assert_eq!(finds(&one, DESK, &twins, &[DESK]), None);
    }

    #[test]
    fn without_an_edid_only_a_built_in_panel_is_known() {
        let panel = [display("DSI-1", "")];
        let line = "Monitor: DSI-1 Unknown - DSI-1 - DSI-1";
        let found = finds(&panel, line, &panel, &[line]);
        assert_eq!(found.as_deref(), Some(line));
        // An external display that does not say who it is could be any.
        assert_eq!(Source::of(DESK, &[display("DP-1", "")]), None);
        // A connector alone is not enough once the display has a name.
        let named = [display("DSI-1", "AOC/Q27G3XMN/123")];
        assert_eq!(finds(&panel, line, &named, &[line]), None);
    }

    #[test]
    fn a_window_is_found_by_its_identifier() {
        let renamed = "Window: letter - Editor (a1b2c3)";
        let namesake = "Window: notes (draft) - Editor (d4e5f6)";
        let found = finds(&[], EDITOR, &[], &[namesake, renamed]);
        assert_eq!(found.as_deref(), Some(renamed));
        assert_eq!(finds(&[], EDITOR, &[], &[namesake]), None);
    }

    /// A picker that writes `answer`, and deniald's control socket. The
    /// picker keeps what it was asked in `question`.
    struct Desk {
        folder: tempfile::TempDir,
        chooser: Arc<Chooser>,
        displays: Arc<Mutex<Vec<Display>>>,
    }

    impl Desk {
        fn new(displays: &[Display]) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let picker = folder.path().join("picker");
            let script = "#!/bin/sh\n[ \"$1\" = --screen-share ] || exit 2\n\
                          cd \"${0%/*}\" && cat > question && cat answer\n";
            fs::write(&picker, script).unwrap();
            fs::set_permissions(&picker, fs::Permissions::from_mode(0o755)).unwrap();
            let control = folder.path().join("control.sock");
            let listener = UnixListener::bind(&control).unwrap();
            let displays = Arc::new(Mutex::new(displays.to_vec()));
            let shown = Arc::clone(&displays);
            thread::spawn(move || {
                for socket in listener.incoming() {
                    let mut socket = socket.unwrap();
                    let mut request = String::new();
                    BufReader::new(socket.try_clone().unwrap())
                        .read_line(&mut request)
                        .unwrap();
                    let request: Json = serde_json::from_str(&request).unwrap();
                    assert_eq!(request["method"], "color.icc.get");
                    let outputs: Vec<_> = lock(&shown)
                        .iter()
                        .map(|display| {
                            json!({
                                "output": display.connector,
                                "display": display.identity,
                                "profile": null,
                            })
                        })
                        .collect();
                    let result = json!({"outputs": outputs});
                    let reply = json!({"version": 1, "id": 1, "ok": true, "result": result});
                    writeln!(socket, "{reply}").unwrap();
                }
            });
            Self {
                chooser: Arc::new(Chooser::new(picker, control)),
                displays,
                folder,
            }
        }

        fn answers(&self, lines: &[&str]) {
            let answer: String = lines.iter().map(|line| format!("{line}\n")).collect();
            fs::write(self.folder.path().join("answer"), answer).unwrap();
        }

        /// What the picker was asked since the last call, if it came up.
        fn question(&self) -> Option<String> {
            let path = self.folder.path().join("question");
            let question = fs::read_to_string(&path).ok()?;
            fs::remove_file(path).unwrap();
            Some(question)
        }

        fn share(&self, request: Request) -> async_channel::Sender<()> {
            let (close, closed) = async_channel::bounded(1);
            *lock(&self.chooser.share) = Some(Share {
                request,
                closed,
                answer: None,
            });
            close
        }

        fn lasting(&self) -> Vec<Source> {
            let share = lock(&self.chooser.share).take();
            share.unwrap().answer.unwrap().lasting
        }
    }

    fn desk_and_wall() -> [Display; 2] {
        [
            display("DP-1", "AOC/Q27G3XMN/123"),
            display("HDMI-A-1", "GSM/LG TV/9"),
        ]
    }

    #[test]
    fn the_picker_learns_what_the_app_asks_and_only_offers_count() {
        let desk = Desk::new(&desk_and_wall());
        let offered = format!("{DESK}\n{WALL}\n{EDITOR}\nOption: remember\n");
        // One source, nothing remembered, whatever the picker says.
        desk.answers(&["Monitor: DP-9 Not offered", WALL, DESK, REMEMBER]);
        desk.share(Request::default());
        let chosen = desk.chooser.choose(&offered).unwrap();
        assert_eq!(chosen.as_deref(), Some(WALL));
        assert!(!desk.chooser.has_more());
        assert_eq!(desk.lasting(), []);
        // A window's title does not pass for an option.
        let sources = format!("{DESK}\n{WALL}\n{EDITOR}\n");
        assert_eq!(desk.question().unwrap(), sources);

        let request = Request {
            multiple: true,
            persist: Persist::WhileRunning,
            restore: Vec::new(),
        };
        // Today's picker: one line, and no word about the next time.
        desk.answers(&[DESK]);
        desk.share(request.clone());
        let chosen = desk.chooser.choose(&offered).unwrap();
        assert_eq!(chosen.as_deref(), Some(DESK));
        assert_eq!(desk.lasting(), []);
        let options = "Option: multiple\nOption: remember-while-running\n";
        assert_eq!(desk.question().unwrap(), format!("{options}{sources}"));

        desk.answers(&[]);
        desk.share(request);
        assert_eq!(desk.chooser.choose(&offered).unwrap(), None);
        assert_eq!(desk.lasting(), []);
        // Asked by someone else than us: the picker still answers.
        desk.answers(&[EDITOR]);
        let chosen = desk.chooser.choose(&offered).unwrap();
        assert_eq!(chosen.as_deref(), Some(EDITOR));
    }

    #[test]
    fn a_withdrawn_request_ends_the_picker() {
        let desk = Desk::new(&[]);
        fs::write(&desk.chooser.picker, "#!/bin/sh\nexec sleep 60\n").unwrap();
        let close = desk.share(Request::default());
        close.try_send(()).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(desk.chooser.choose(DESK).unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// Stands in for xdg-desktop-portal-wlr: one source and one stream per
    /// session, chosen by asking the portal as `--choose-source` does.
    #[derive(Default)]
    struct Wlr {
        portal: String,
        offered: Arc<Mutex<String>>,
        chosen: Mutex<HashMap<OwnedObjectPath, String>>,
        sessions: Arc<Mutex<Vec<OwnedObjectPath>>>,
    }

    struct WlrSession(OwnedObjectPath, Arc<Mutex<Vec<OwnedObjectPath>>>);

    #[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
    impl WlrSession {
        fn close(&self) {
            lock(&self.1).retain(|session| *session != self.0);
        }
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.ScreenCast")]
    impl Wlr {
        async fn create_session(
            &self,
            #[zbus(object_server)] server: &ObjectServer,
            _handle: OwnedObjectPath,
            session: OwnedObjectPath,
            _app_id: String,
            _options: Results,
        ) -> (u32, Results) {
            let object = WlrSession(session.clone(), Arc::clone(&self.sessions));
            assert!(server.at(&session, object).await.unwrap());
            lock(&self.sessions).push(session);
            (0, Results::new())
        }

        async fn select_sources(
            &self,
            #[zbus(connection)] connection: &zbus::Connection,
            _handle: OwnedObjectPath,
            session: OwnedObjectPath,
            _app_id: String,
            options: Results,
        ) -> (u32, Results) {
            // It would skip the picker for data of its own.
            assert!(options.keys().all(|name| name == "types"));
            let offered = lock(&self.offered).clone();
            let reply = connection
                .call_method(
                    Some(self.portal.as_str()),
                    crate::OBJECT_PATH,
                    Some(CHOOSER_INTERFACE),
                    "Choose",
                    &offered,
                )
                .await
                .unwrap();
            let line: String = reply.body().deserialize().unwrap();
            let declined = !offered.lines().any(|offer| offer == line);
            lock(&self.chosen).insert(session, line);
            (u32::from(declined), Results::new())
        }

        fn start(
            &self,
            _handle: OwnedObjectPath,
            session: OwnedObjectPath,
            _app_id: String,
            _parent_window: String,
            _options: Results,
        ) -> (u32, Results) {
            let line = lock(&self.chosen)[&session].clone();
            let node = lock(&self.offered)
                .lines()
                .position(|offer| offer == line)
                .unwrap();
            let properties = HashMap::from([
                ("position", Value::from((node as i32 * 2560, 0i32))),
                ("source_type", Value::from(1u32)),
            ]);
            let streams = Value::from(vec![(node as u32, properties)]);
            let results = HashMap::from([
                ("streams".to_owned(), OwnedValue::try_from(streams).unwrap()),
                ("persist_mode".to_owned(), OwnedValue::from(0u32)),
            ]);
            (0, results)
        }

        #[zbus(property)]
        fn available_source_types(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn available_cursor_modes(&self) -> u32 {
            3
        }

        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            4
        }
    }

    /// An app's side of the portal, through the backend interface.
    struct App {
        client: Connection,
        portal: String,
        next: u32,
    }

    impl App {
        fn call(
            &self,
            method: &str,
            body: &(impl zbus::export::serde::Serialize + zbus::zvariant::DynamicType),
        ) -> (u32, Results) {
            self.client
                .call_method(
                    Some(self.portal.as_str()),
                    crate::OBJECT_PATH,
                    Some("org.freedesktop.impl.portal.ScreenCast"),
                    method,
                    body,
                )
                .unwrap()
                .body()
                .deserialize()
                .unwrap()
        }

        fn share(&mut self, options: Results) -> (ObjectPath<'static>, u32, Results) {
            self.next += 1;
            let path = |kind| {
                let path = format!("/org/freedesktop/portal/desktop/{kind}/{}", self.next);
                ObjectPath::try_from(path).unwrap()
            };
            let (handle, session) = (path("request"), path("session"));
            let none = Results::new();
            let created = self.call("CreateSession", &(&handle, &session, "", &none));
            assert_eq!(created.0, 0);
            let selected = self.call("SelectSources", &(&handle, &session, "", &options));
            assert_eq!(selected.0, 0);
            let (response, results) = self.call("Start", &(&handle, &session, "", "", &none));
            (session, response, results)
        }
    }

    fn nodes(results: &Results) -> Vec<u32> {
        let streams = Vec::<Stream>::try_from(results["streams"].clone()).unwrap();
        for (node, properties) in &streams {
            // The wlroots backend's own properties come through.
            let position = <(i32, i32)>::try_from(properties["position"].clone()).unwrap();
            assert_eq!(position, (*node as i32 * 2560, 0));
        }
        streams.into_iter().map(|(node, _)| node).collect()
    }

    #[test]
    fn several_sources_are_shared_and_shared_again() {
        if std::env::var_os("DENIAL_PORTAL_TEST_BUS").is_none() {
            return;
        }
        let desk = Desk::new(&desk_and_wall());
        let screen_cast = ScreenCastInterface::new(Arc::clone(&desk.chooser));
        let sessions = Arc::clone(&screen_cast.sessions);
        let chooser = ChooserInterface {
            chooser: Arc::clone(&desk.chooser),
            sessions: Arc::clone(&sessions),
        };
        let portal = ConnectionBuilder::session()
            .and_then(|builder| builder.serve_at(crate::OBJECT_PATH, screen_cast))
            .and_then(|builder| builder.serve_at(crate::OBJECT_PATH, chooser))
            .and_then(ConnectionBuilder::build)
            .expect("serve ScreenCast on the private bus");
        watch_streams(&portal, Arc::clone(&sessions)).unwrap();
        let name = portal.unique_name().unwrap().to_string();
        let offered = Arc::new(Mutex::new(format!("{DESK}\n{WALL}\n{EDITOR}\n")));
        let open = Arc::new(Mutex::new(Vec::new()));
        let wlr = Wlr {
            portal: name.clone(),
            offered: Arc::clone(&offered),
            sessions: Arc::clone(&open),
            ..Wlr::default()
        };
        let wlr = ConnectionBuilder::session()
            .and_then(|builder| builder.name(WLR_SERVICE))
            .and_then(|builder| builder.serve_at(crate::OBJECT_PATH, wlr))
            .and_then(ConnectionBuilder::build)
            .expect("stand in for the wlroots backend");
        let mut app = App {
            client: Connection::session().unwrap(),
            portal: name.clone(),
            next: 0,
        };
        let types = zbus::blocking::Proxy::new(
            &app.client,
            name.clone(),
            crate::OBJECT_PATH,
            "org.freedesktop.impl.portal.ScreenCast",
        )
        .unwrap()
        .get_property::<u32>("AvailableSourceTypes");
        assert_eq!(types.unwrap(), 3);

        let options = |restore: Option<&OwnedValue>| {
            let mut options = HashMap::from([
                ("types".to_owned(), OwnedValue::from(3u32)),
                ("multiple".to_owned(), OwnedValue::from(true)),
                ("persist_mode".to_owned(), OwnedValue::from(2u32)),
            ]);
            if let Some(data) = restore {
                options.insert("restore_data".to_owned(), data.clone());
            }
            options
        };
        // Two screens, and the user lets the app record them again.
        desk.answers(&[DESK, WALL, REMEMBER]);
        let (first, response, results) = app.share(options(None));
        assert_eq!((response, nodes(&results)), (0, vec![0, 1]));
        assert_eq!(u32::try_from(&results["persist_mode"]).unwrap(), 2);
        assert!(desk.question().unwrap().starts_with("Option: multiple\n"));
        assert_eq!(lock(&open).len(), 2);
        let data = results["restore_data"].clone();
        assert_eq!(data.value_signature(), "(suv)");

        // The next time nobody is asked, and the time after that neither.
        let (second, response, results) = app.share(options(Some(&data)));
        assert_eq!((response, nodes(&results)), (0, vec![0, 1]));
        assert_eq!(desk.question(), None);
        assert_eq!(results["restore_data"], data);

        // One of the two is another display now: asked again, and what the
        // user picks without a word about the next time is not kept.
        lock(&desk.displays)[1] = display("HDMI-A-1", "GSM/LG TV/10");
        desk.answers(&[EDITOR]);
        let (third, response, results) = app.share(options(Some(&data)));
        assert_eq!((response, nodes(&results)), (0, vec![2]));
        assert!(desk.question().is_some());
        assert!(!results.contains_key("restore_data"));

        // Declined.
        desk.answers(&[]);
        let (_, response, results) = app.share(options(None));
        assert_eq!((response, results.len()), (1, 0));
        assert_eq!(lock(&open).len(), 5);

        // The app ends a session: its streams end.
        let close = |session: &ObjectPath<'_>| {
            app.client
                .call_method(
                    Some(name.as_str()),
                    session,
                    Some(SESSION_INTERFACE),
                    "Close",
                    &(),
                )
                .unwrap();
        };
        close(&first);
        close(&third);
        let left = lock(&open).clone();
        assert_eq!(left.len(), 2);

        // The streams end: once the last has, so does the session.
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .path(&second)
            .unwrap()
            .member("Closed")
            .unwrap()
            .build();
        let mut ended =
            zbus::blocking::MessageIterator::for_match_rule(rule, &app.client, None).unwrap();
        for stream in &left {
            assert!(lock(&sessions).contains_key(&OwnedObjectPath::from(second.clone())));
            wlr.emit_signal(None::<&str>, stream, SESSION_INTERFACE, "Closed", &())
                .unwrap();
        }
        ended.next().unwrap().unwrap();
        assert!(!lock(&sessions).contains_key(&OwnedObjectPath::from(second)));
    }

    /// An app's side of the real frontend.
    struct FrontendApp {
        client: Connection,
        responses: zbus::blocking::MessageIterator,
        next: u32,
    }

    impl FrontendApp {
        fn new() -> Self {
            let client = Connection::session().unwrap();
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.portal.Request")
                .unwrap()
                .member("Response")
                .unwrap()
                .build();
            let responses =
                zbus::blocking::MessageIterator::for_match_rule(rule, &client, None).unwrap();
            Self {
                client,
                responses,
                next: 0,
            }
        }

        fn call(
            &mut self,
            method: &str,
            body: &(impl zbus::export::serde::Serialize + zbus::zvariant::DynamicType),
        ) -> Results {
            self.client
                .call_method(
                    Some("org.freedesktop.portal.Desktop"),
                    crate::OBJECT_PATH,
                    Some("org.freedesktop.portal.ScreenCast"),
                    method,
                    body,
                )
                .unwrap();
            let response = self.responses.next().unwrap().unwrap();
            let (response, results): (u32, Results) = response.body().deserialize().unwrap();
            assert_eq!(response, 0, "{method}");
            results
        }

        /// Shares one source; the session, and the token to share it again.
        fn share(&mut self, token: Option<&str>) -> (OwnedObjectPath, Option<String>) {
            self.next += 1;
            let name = format!("test{}", self.next);
            let options = HashMap::from([("session_handle_token", Value::from(&name))]);
            let results = self.call("CreateSession", &(options,));
            let session = String::try_from(results["session_handle"].clone()).unwrap();
            let session = OwnedObjectPath::try_from(session).unwrap();
            let mut options = HashMap::from([
                ("types", Value::from(3u32)),
                ("persist_mode", Value::from(2u32)),
            ]);
            if let Some(token) = token {
                options.insert("restore_token", Value::from(token));
            }
            self.call("SelectSources", &(&session, options));
            let none = HashMap::<&str, Value<'_>>::new();
            let results = self.call("Start", &(&session, "", none));
            let token = results.get("restore_token").cloned();
            (session, token.map(|token| String::try_from(token).unwrap()))
        }

        fn store(&self, method: &str, token: Option<&str>) -> zbus::Message {
            let (service, path) = (Some(PERMISSION_STORE), PERMISSION_STORE_PATH);
            let table = PERMISSION_TABLE;
            match token {
                Some(token) => {
                    self.client
                        .call_method(service, path, service, method, &(table, token))
                }
                None => self
                    .client
                    .call_method(service, path, service, method, &table),
            }
            .unwrap()
        }

        fn stored(&self) -> Vec<String> {
            self.store("List", None).body().deserialize().unwrap()
        }
    }

    #[test]
    fn a_permission_taken_back_ends_its_share_and_stays_away() {
        let Some(frontend) = std::env::var_os("DENIAL_PORTAL_FRONTEND_TEST") else {
            return;
        };
        let desk = Desk::new(&desk_and_wall());
        let screen_cast = ScreenCastInterface::new(Arc::clone(&desk.chooser));
        let chooser = ChooserInterface {
            chooser: Arc::clone(&desk.chooser),
            sessions: Arc::clone(&screen_cast.sessions),
        };
        let open = Arc::new(Mutex::new(Vec::new()));
        let wlr = Wlr {
            portal: crate::SERVICE_NAME.to_owned(),
            offered: Arc::new(Mutex::new(format!("{DESK}\n{WALL}\n"))),
            sessions: Arc::clone(&open),
            ..Wlr::default()
        };
        let _wlr = ConnectionBuilder::session()
            .and_then(|builder| builder.name(WLR_SERVICE))
            .and_then(|builder| builder.serve_at(crate::OBJECT_PATH, wlr))
            .and_then(ConnectionBuilder::build)
            .expect("stand in for the wlroots backend");
        let _portal = ConnectionBuilder::session()
            .and_then(|builder| builder.name(crate::SERVICE_NAME))
            .and_then(|builder| builder.serve_at(crate::OBJECT_PATH, screen_cast))
            .and_then(|builder| builder.serve_at(crate::OBJECT_PATH, chooser))
            .and_then(ConnectionBuilder::build)
            .expect("serve ScreenCast on the private bus");
        let mut app = FrontendApp::new();
        let _frontend = crate::tests::start_frontend(&frontend, &app.client);

        desk.answers(&[DESK, REMEMBER]);
        let (shared, token) = app.share(None);
        let token = token.expect("a token to share again");
        desk.answers(&[WALL]);
        let (_, other) = app.share(None);
        assert_eq!(other, None);
        assert_eq!(app.stored(), [token.as_str()]);
        assert_eq!(lock(&open).len(), 2);
        while desk.question().is_some() {}

        // As Settings takes it back.
        let rule = |interface: &str, member: &str| {
            zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(interface.to_owned())
                .unwrap()
                .member(member.to_owned())
                .unwrap()
                .build()
        };
        let signals = |rule: zbus::MatchRule<'_>| {
            zbus::blocking::MessageIterator::for_match_rule(rule.to_owned(), &app.client, None)
                .unwrap()
        };
        let mut closed = signals(rule("org.freedesktop.portal.Session", "Closed"));
        let mut changes = signals(rule(PERMISSION_STORE, "Changed"));
        let end = |tokens: &[&str]| -> u32 {
            app.client
                .call_method(
                    Some(crate::SERVICE_NAME),
                    crate::OBJECT_PATH,
                    Some(CHOOSER_INTERFACE),
                    "End",
                    &tokens,
                )
                .unwrap()
                .body()
                .deserialize()
                .unwrap()
        };
        assert_eq!(end(&["unknown"]), 0);
        assert_eq!(end(&[&token]), 1);
        let change = changes.next().unwrap().unwrap();
        let (table, id, deleted, _, _): (
            String,
            String,
            bool,
            OwnedValue,
            HashMap<String, Vec<String>>,
        ) = change.body().deserialize().unwrap();
        assert_eq!(
            (table.as_str(), id, deleted),
            (PERMISSION_TABLE, token.clone(), false)
        );
        app.store("Delete", Some(&token));

        // The app learns of it, and the other share goes on.
        let message = closed.next().unwrap().unwrap();
        assert_eq!(message.header().path(), Some(&*shared));
        let started = std::time::Instant::now();
        while lock(&open).len() > 1 && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(lock(&open).len(), 1);
        assert_eq!(app.stored(), [""; 0]);

        // With its token, the app is asked about.
        desk.answers(&[DESK]);
        let (_, again) = app.share(Some(&token));
        assert!(desk.question().is_some());
        assert_eq!(again, None);
        assert_eq!(app.stored(), [""; 0]);
    }
}
