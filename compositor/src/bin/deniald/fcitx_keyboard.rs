//! fcitx5's candidates in the shell keyboard's suggestion strip.
//!
//! fcitx5's `virtualkeyboard` addon hands its input panel (preedit and
//! candidates) to whoever owns `org.fcitx.Fcitx5.VirtualKeyboard` on the
//! session bus, while fcitx is in on-screen keyboard mode. deniald owns that
//! name, asks fcitx for that mode while the shell keyboard is up over an
//! editor fcitx serves, and types the shell keyboard's keys through fcitx's
//! `VirtualKeyboardBackend1`: any other key event sends fcitx back to its own
//! popup. The panel goes to the shell on `denial/input_method_panel_state` as
//! JSON; the shell picks a candidate or turns a page on
//! `denial/input_method_panel`.
//!
//! The panel also names the input methods of fcitx's current group and the
//! active one, with the XKB layout each types in, so the keyboard's language
//! key cycles fcitx's input methods and its letters show the layout fcitx
//! types. An input method with a layout of its own (`keyboard-ru`, or one
//! given a layout in fcitx's group) makes fcitx read keys by keycode in that
//! layout, as it does a physical keyboard's: the shell keyboard then sends
//! that layout's keycodes, with Shift and AltGr pressed around a key.
//!
//! These are fcitx5's own interfaces; no other desktop's are involved.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use futures_lite::{FutureExt, StreamExt};
use serde::Serialize;
use smithay::input::keyboard::xkb::keysyms;
use tracing::debug;
use zbus::fdo::DBusProxy;
use zbus::message::Header;
use zbus::names::BusName;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, MatchRule, MessageStream, connection::Builder as ConnectionBuilder};

pub(super) const STATE_CHANNEL: &CStr = c"denial/input_method_panel_state";
pub(super) const CONTROL_CHANNEL: &str = "denial/input_method_panel";

const PANEL_NAME: &str = "org.fcitx.Fcitx5.VirtualKeyboard";
const PANEL_PATH: &str = "/org/fcitx/virtualkeyboard/impanel";
const FCITX_NAME: &str = "org.fcitx.Fcitx5";
const FCITX_PATH: &str = "/virtualkeyboard";
const FCITX_INTERFACE: &str = "org.fcitx.Fcitx.VirtualKeyboard1";
const BACKEND_NAME: &str = "org.fcitx.Fcitx5.VirtualKeyboardBackend";
const BACKEND_INTERFACE: &str = "org.fcitx.Fcitx5.VirtualKeyboardBackend1";
const CONTROLLER_PATH: &str = "/controller";
const CONTROLLER_INTERFACE: &str = "org.fcitx.Fcitx.Controller1";

const MAX_CANDIDATES: usize = 512;
const MAX_TEXT_BYTES: usize = 512;
const MAX_METHODS: usize = 64;
const MAX_METHOD_NAME_BYTES: usize = 256;
const CALL_TIMEOUT: Duration = Duration::from_millis(500);
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const MAX_QUEUED_COMMANDS: usize = 256;
/// fcitx hands an unused key back within milliseconds; a key it has not
/// handed back by then it kept.
const HAND_BACK_WINDOW: Duration = Duration::from_secs(1);
const MAX_SENT_KEYS: usize = 64;

/// X11 modifier masks fcitx reads in a key's state.
pub(super) const SHIFT_MASK: u32 = 1 << 0;
pub(super) const CONTROL_MASK: u32 = 1 << 2;
pub(super) const MOD5_MASK: u32 = 1 << 7;

/// What the strip shows: fcitx's candidates for the word being composed and
/// the text it composes from; and fcitx's input methods for the language key.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(super) struct PanelSnapshot {
    candidates: Vec<String>,
    previous: bool,
    next: bool,
    cursor: i32,
    preedit: String,
    methods: Vec<InputMethod>,
    current: String,
}

/// One input method of fcitx's current group.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct InputMethod {
    /// fcitx's unique name, such as `pinyin` or `keyboard-ru`.
    name: String,
    /// For the space bar: `拼音`, `English (US)`.
    label: String,
    /// fcitx's short label: `拼`, `en`.
    short: String,
    /// The XKB layout and variant it types in.
    layout: String,
    variant: String,
    /// fcitx reads keys in this layout by keycode, not by keysym.
    #[serde(skip)]
    own_layout: bool,
}

/// An XKB layout and variant.
pub(super) type KeyLayout = (String, String);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Key {
    pub(super) keysym: u32,
    /// The XKB keycode, evdev plus 8: fcitx hands an unused key back to the
    /// editor with it.
    pub(super) keycode: u32,
    pub(super) state: u32,
}

#[derive(Debug)]
enum Command {
    Shown(bool),
    Key {
        key: Key,
        release: Option<bool>,
        time: u32,
    },
    Select(i32),
    PreviousPage,
    NextPage,
    Switch(String),
    Refresh,
}

struct Shared {
    snapshot: Mutex<(u64, PanelSnapshot)>,
    dirty: AtomicBool,
    /// fcitx runs with its on-screen keyboard interface.
    routes: AtomicBool,
    /// fcitx's unique name, the only sender whose panel is shown.
    fcitx: Mutex<Option<String>>,
}

impl Shared {
    fn update(&self, change: impl FnOnce(&mut PanelSnapshot)) {
        let mut guard = self.snapshot.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = guard.1.clone();
        change(&mut next);
        if next == guard.1 {
            return;
        }
        guard.0 = guard.0.wrapping_add(1);
        guard.1 = next;
        self.dirty.store(true, Ordering::Release);
        crate::loop_wake::wake();
    }

    /// No word is being composed.
    fn clear(&self) {
        self.update(|snapshot| {
            snapshot.candidates.clear();
            snapshot.previous = false;
            snapshot.next = false;
            snapshot.cursor = 0;
            snapshot.preedit.clear();
        });
    }

    /// fcitx is gone.
    fn forget(&self) {
        self.update(|snapshot| *snapshot = PanelSnapshot::default());
    }

    fn from_fcitx(&self, header: &Header<'_>) -> bool {
        let fcitx = self.fcitx.lock().unwrap_or_else(PoisonError::into_inner);
        header
            .sender()
            .is_some_and(|sender| fcitx.as_deref() == Some(sender.as_str()))
    }
}

static COMMANDS: OnceLock<Sender<Command>> = OnceLock::new();

/// A shell keyboard key sent to fcitx, as fcitx may hand it back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SentKey {
    /// X11 modifier mask the key went with.
    pub(super) state: u32,
    /// Shift or AltGr held around a key: its state carries it.
    pub(super) modifier: bool,
}

#[derive(Default)]
pub(super) struct FcitxKeyboard {
    shared: Option<Arc<Shared>>,
    _task: Option<denial_platform::services::Task<()>>,
    shown: bool,
    /// Presses sent, oldest first, by evdev keycode.
    sent: RefCell<VecDeque<(u32, SentKey, Instant)>>,
}

impl FcitxKeyboard {
    pub(super) fn start(&mut self) {
        if self.shared.is_some() {
            return;
        }
        let (tx, rx) = async_channel::bounded(MAX_QUEUED_COMMANDS);
        let shared = Arc::new(Shared {
            snapshot: Mutex::new((0, PanelSnapshot::default())),
            dirty: AtomicBool::new(false),
            routes: AtomicBool::new(false),
            fcitx: Mutex::new(None),
        });
        match denial_platform::services::spawn(run_worker(rx, Arc::clone(&shared))) {
            Ok(task) => {
                let _ = COMMANDS.set(tx);
                self.shared = Some(shared);
                self._task = Some(task);
            }
            Err(error) => debug!(%error, "could not start the fcitx keyboard panel"),
        }
    }

    /// Whether the shell keyboard's keys go through fcitx: fcitx runs with
    /// its on-screen keyboard interface. The caller checks that fcitx serves
    /// the focused editor.
    pub(super) fn routes_keys(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|shared| shared.routes.load(Ordering::Acquire))
    }

    /// The layout fcitx reads the shell keyboard's keys in by keycode, or
    /// none when it takes their keysyms.
    pub(super) fn key_layout(&self) -> Option<KeyLayout> {
        let shared = self.shared.as_ref()?;
        let snapshot = shared
            .snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (_, snapshot) = &*snapshot;
        snapshot
            .methods
            .iter()
            .find(|method| method.name == snapshot.current && method.own_layout)
            .map(|method| (method.layout.clone(), method.variant.clone()))
    }

    /// The shell keyboard is up over an editor an input method serves, or
    /// not. fcitx shows its panel through us only while it is.
    pub(super) fn set_shown(&mut self, shown: bool) {
        if shown != self.shown {
            self.shown = shown;
            send(Command::Shown(shown));
        }
    }

    /// The shell keyboard key fcitx hands back as `evdev`, if it sent one
    /// lately. Keys sent before it fcitx kept.
    pub(super) fn handed_back(&self, evdev: u32) -> Option<SentKey> {
        let mut sent = self.sent.borrow_mut();
        let now = Instant::now();
        while sent
            .front()
            .is_some_and(|&(_, _, at)| now.duration_since(at) > HAND_BACK_WINDOW)
        {
            sent.pop_front();
        }
        let at = sent.iter().position(|&(keycode, _, _)| keycode == evdev)?;
        sent.drain(..=at).last().map(|(_, key, _)| key)
    }

    fn remember(&self, key: Key) {
        if self.shared.is_none() {
            return;
        }
        let mut sent = self.sent.borrow_mut();
        if sent.len() == MAX_SENT_KEYS {
            sent.pop_front();
        }
        let modifier = matches!(
            key.keysym,
            keysyms::KEY_Shift_L..=keysyms::KEY_Hyper_R | keysyms::KEY_ISO_Level3_Shift
        );
        sent.push_back((
            key.keycode.saturating_sub(8),
            SentKey {
                state: key.state,
                modifier,
            },
            Instant::now(),
        ));
    }

    /// One key, pressed and released.
    pub(super) fn tap(&self, key: Key, time: u32) {
        self.remember(key);
        send(Command::Key {
            key,
            release: None,
            time,
        });
    }

    pub(super) fn transition(&self, key: Key, release: bool, time: u32) {
        if !release {
            self.remember(key);
        }
        send(Command::Key {
            key,
            release: Some(release),
            time,
        });
    }

    pub(super) fn has_pending_update(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|shared| shared.dirty.load(Ordering::Acquire))
    }

    pub(super) fn publish(
        &self,
        runtime: &mut crate::flutter_runtime::FlutterRuntime,
    ) -> Result<(), Box<dyn Error>> {
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        if !shared.dirty.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        let snapshot = shared
            .snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .clone();
        runtime.send_input_method_panel(&serde_json::to_vec(&snapshot)?)
    }
}

/// A packet from the shell: `0` and a little-endian `i32` picks that
/// candidate, `1` turns to the previous page and `2` to the next, `3` and
/// an input method's UTF-8 name switches to it.
pub(super) fn handle_shell_packet(data: &[u8]) -> Result<(), &'static str> {
    let command = match data {
        [0, index @ ..] => {
            let index: [u8; 4] = index.try_into().map_err(|_| "bad candidate index")?;
            let index = i32::from_le_bytes(index);
            if index < 0 {
                return Err("negative candidate index");
            }
            Command::Select(index)
        }
        [1] => Command::PreviousPage,
        [2] => Command::NextPage,
        [3, name @ ..] => {
            let name = std::str::from_utf8(name).map_err(|_| "input method name is not UTF-8")?;
            if name.is_empty() || name.len() > MAX_METHOD_NAME_BYTES {
                return Err("bad input method name");
            }
            Command::Switch(name.to_owned())
        }
        _ => return Err("unknown input method panel packet"),
    };
    send(command);
    Ok(())
}

fn send(command: Command) {
    if let Some(commands) = COMMANDS.get()
        && let Err(error) = commands.try_send(command)
    {
        debug!(%error, "dropped an fcitx keyboard command");
    }
}

struct Panel {
    shared: Arc<Shared>,
}

/// What fcitx calls on its on-screen keyboard. Only the panel matters here:
/// the shell keyboard shows and hides with the editor's text input, not on
/// fcitx's say.
#[zbus::interface(
    name = "org.fcitx.Fcitx5.VirtualKeyboard1",
    spawn = false,
    introspection_docs = false
)]
impl Panel {
    /// fcitx shows its keyboard when an editor takes focus, whose input
    /// method may differ from the last one's.
    #[zbus(name = "ShowVirtualKeyboard")]
    fn show_virtual_keyboard(&self, #[zbus(header)] header: Header<'_>) {
        if self.shared.from_fcitx(&header) {
            send(Command::Refresh);
        }
    }

    #[zbus(name = "HideVirtualKeyboard")]
    fn hide_virtual_keyboard(&self, #[zbus(header)] header: Header<'_>) {
        if self.shared.from_fcitx(&header) {
            self.shared.clear();
        }
    }

    #[zbus(name = "UpdatePreeditCaret")]
    fn update_preedit_caret(&self, _caret: i32) {}

    #[zbus(name = "UpdatePreeditArea")]
    fn update_preedit_area(&self, preedit: String, #[zbus(header)] header: Header<'_>) {
        if self.shared.from_fcitx(&header) {
            let preedit = bounded(preedit);
            self.shared.update(|snapshot| snapshot.preedit = preedit);
        }
    }

    #[zbus(name = "UpdateCandidateArea")]
    fn update_candidate_area(
        &self,
        mut candidates: Vec<String>,
        has_previous: bool,
        has_next: bool,
        _page_index: i32,
        cursor: i32,
        #[zbus(header)] header: Header<'_>,
    ) {
        if !self.shared.from_fcitx(&header) {
            return;
        }
        // The shell picks by index, so only the tail may go.
        candidates.truncate(MAX_CANDIDATES);
        let candidates = candidates.into_iter().map(bounded).collect();
        self.shared.update(|snapshot| {
            snapshot.candidates = candidates;
            snapshot.previous = has_previous;
            snapshot.next = has_next;
            snapshot.cursor = cursor;
        });
    }

    #[zbus(name = "NotifyIMActivated")]
    fn notify_im_activated(&self, _name: String, #[zbus(header)] header: Header<'_>) {
        if self.shared.from_fcitx(&header) {
            send(Command::Refresh);
        }
    }

    #[zbus(name = "NotifyIMDeactivated")]
    fn notify_im_deactivated(&self, _name: String) {}

    #[zbus(name = "NotifyIMListChanged")]
    fn notify_im_list_changed(&self, #[zbus(header)] header: Header<'_>) {
        if self.shared.from_fcitx(&header) {
            send(Command::Refresh);
        }
    }
}

fn bounded(mut text: String) -> String {
    if text.len() > MAX_TEXT_BYTES {
        let mut end = MAX_TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

async fn run_worker(commands: Receiver<Command>, shared: Arc<Shared>) {
    let mut shown = false;
    loop {
        let error = match serve(&commands, &shared, &mut shown).await {
            Ok(()) => return,
            Err(error) => error,
        };
        debug!(%error, "fcitx keyboard panel lost the session bus");
        shared.routes.store(false, Ordering::Release);
        shared.forget();
        // Keep the latest visibility; drop keys meant for a gone fcitx.
        let retry = async {
            async_io::Timer::after(RECONNECT_DELAY).await;
            true
        };
        let mut waiting = std::pin::pin!(retry);
        loop {
            let next = async { Some(commands.recv().await) }
                .or(async {
                    (&mut waiting).await;
                    None
                })
                .await;
            match next {
                None => break,
                Some(Err(_)) => return,
                Some(Ok(Command::Shown(next))) => shown = next,
                Some(Ok(_)) => {}
            }
        }
    }
}

/// fcitx as the worker sees it.
#[derive(Default)]
struct Fcitx {
    /// fcitx has the on-screen keyboard interface.
    supported: bool,
    /// fcitx is in on-screen keyboard mode: its backend name is owned.
    on_screen: bool,
}

async fn serve(
    commands: &Receiver<Command>,
    shared: &Arc<Shared>,
    shown: &mut bool,
) -> zbus::Result<()> {
    let connection = ConnectionBuilder::session()?
        .method_timeout(CALL_TIMEOUT)
        .name(PANEL_NAME)?
        .serve_at(
            PANEL_PATH,
            Panel {
                shared: Arc::clone(shared),
            },
        )?
        .build()
        .await?;
    let dbus = DBusProxy::new(&connection).await?;
    let mut fcitx_owners = dbus
        .receive_name_owner_changed_with_args(&[(0, FCITX_NAME)])
        .await?;
    let mut backend_owners = dbus
        .receive_name_owner_changed_with_args(&[(0, BACKEND_NAME)])
        .await?;
    let groups = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(FCITX_NAME)?
        .path(CONTROLLER_PATH)?
        .interface(CONTROLLER_INTERFACE)?
        .member("InputMethodGroupsChanged")?
        .build();
    let mut groups = MessageStream::for_match_rule(groups, &connection, Some(8)).await?;

    let mut fcitx = Fcitx::default();
    let owner = dbus
        .get_name_owner(BusName::try_from(FCITX_NAME)?)
        .await
        .ok()
        .map(|owner| owner.to_string());
    fcitx_appeared(&connection, shared, &mut fcitx, owner).await;
    fcitx.on_screen = dbus
        .name_has_owner(BusName::try_from(BACKEND_NAME)?)
        .await
        .unwrap_or(false);
    if *shown {
        show(&connection, &mut fcitx, true).await;
    }

    loop {
        enum Wake {
            Command(Option<Command>),
            Fcitx(Option<Option<String>>),
            Backend(Option<bool>),
            Groups(bool),
        }
        let wake = async { Wake::Command(commands.recv().await.ok()) }
            .or(async {
                Wake::Fcitx(fcitx_owners.next().await.map(|signal| {
                    signal
                        .args()
                        .ok()
                        .and_then(|args| args.new_owner().as_ref().map(ToString::to_string))
                }))
            })
            .or(async {
                Wake::Backend(
                    backend_owners
                        .next()
                        .await
                        .map(|signal| signal.args().is_ok_and(|args| args.new_owner().is_some())),
                )
            })
            .or(async { Wake::Groups(groups.next().await.is_some()) })
            .await;
        match wake {
            Wake::Command(None) => return Ok(()),
            Wake::Command(Some(command)) => {
                run_command(&connection, shared, &mut fcitx, shown, command).await;
            }
            Wake::Fcitx(None) | Wake::Backend(None) | Wake::Groups(false) => {
                return Err(zbus::Error::Failure(
                    "the bus closed a signal stream".into(),
                ));
            }
            Wake::Fcitx(Some(owner)) => {
                fcitx = Fcitx::default();
                fcitx_appeared(&connection, shared, &mut fcitx, owner).await;
                if *shown {
                    show(&connection, &mut fcitx, true).await;
                }
            }
            Wake::Groups(true) => {
                if fcitx.supported {
                    refresh_methods(&connection, shared).await;
                }
            }
            Wake::Backend(Some(on_screen)) => {
                fcitx.on_screen = on_screen;
                if !on_screen {
                    // Back to fcitx's own popup: a physical key, or fcitx
                    // left on-screen mode on its own.
                    shared.clear();
                }
            }
        }
    }
}

async fn fcitx_appeared(
    connection: &Connection,
    shared: &Shared,
    fcitx: &mut Fcitx,
    owner: Option<String>,
) {
    let present = owner.is_some();
    *shared.fcitx.lock().unwrap_or_else(PoisonError::into_inner) = owner;
    fcitx.supported = present && has_virtual_keyboard(connection).await;
    shared.routes.store(fcitx.supported, Ordering::Release);
    shared.forget();
    if fcitx.supported {
        refresh_methods(connection, shared).await;
    }
    if present {
        debug!(supported = fcitx.supported, "fcitx is on the session bus");
    }
}

/// fcitx 5.1 and newer with the `virtualkeyboard` addon serve its interface;
/// without it, keys keep going the usual way.
async fn has_virtual_keyboard(connection: &Connection) -> bool {
    const INTROSPECTABLE: (&str, &str) = (FCITX_PATH, "org.freedesktop.DBus.Introspectable");
    call(connection, INTROSPECTABLE, "Introspect", &())
        .await
        .ok()
        .and_then(|reply| reply.body().deserialize::<String>().ok())
        .is_some_and(|xml| xml.contains(&format!("\"{FCITX_INTERFACE}\"")))
}

async fn run_command(
    connection: &Connection,
    shared: &Shared,
    fcitx: &mut Fcitx,
    shown: &mut bool,
    command: Command,
) {
    match command {
        Command::Shown(next) => {
            *shown = next;
            show(connection, fcitx, next).await;
        }
        Command::Key { key, release, time } => {
            if !fcitx.supported {
                return;
            }
            if !fcitx.on_screen {
                // A physical key sent fcitx back to its popup while the
                // shell keyboard stayed up: this key takes it back.
                show(connection, fcitx, true).await;
            }
            let transitions: &[bool] = match release {
                None => &[false, true],
                Some(false) => &[false],
                Some(true) => &[true],
            };
            for &release in transitions {
                backend_call(
                    connection,
                    "ProcessKeyEvent",
                    &(key.keysym, key.keycode, key.state, release, time),
                )
                .await;
            }
        }
        Command::Select(index) => backend_call(connection, "SelectCandidate", &(index,)).await,
        Command::PreviousPage => backend_call(connection, "PrevPage", &()).await,
        Command::NextPage => backend_call(connection, "NextPage", &()).await,
        Command::Switch(name) => {
            if !fcitx.supported {
                return;
            }
            if let Err(error) =
                call(connection, CONTROLLER, "SetCurrentIM", &(name.as_str(),)).await
            {
                debug!(%error, %name, "fcitx did not switch input methods");
            }
            refresh_methods(connection, shared).await;
        }
        Command::Refresh => {
            if fcitx.supported {
                refresh_methods(connection, shared).await;
            }
        }
    }
}

const CONTROLLER: (&str, &str) = (CONTROLLER_PATH, CONTROLLER_INTERFACE);
const KEYBOARD: (&str, &str) = (FCITX_PATH, FCITX_INTERFACE);
const BACKEND: (&str, &str) = (FCITX_PATH, BACKEND_INTERFACE);

/// A method of fcitx's object at `path`.
async fn call<B>(
    connection: &Connection,
    (path, interface): (&str, &str),
    method: &'static str,
    body: &B,
) -> zbus::Result<zbus::Message>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    connection
        .call_method(Some(FCITX_NAME), path, Some(interface), method, body)
        .await
}

/// An item of `FullInputMethodGroupInfo`: unique name, name, native name,
/// icon, label, language code, addon, configurable, layout, properties.
type GroupItem = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    bool,
    String,
    HashMap<String, OwnedValue>,
);

async fn refresh_methods(connection: &Connection, shared: &Shared) {
    match read_methods(connection).await {
        Ok((methods, current)) => shared.update(|snapshot| {
            snapshot.methods = methods;
            snapshot.current = current;
        }),
        Err(error) => debug!(%error, "could not read fcitx's input methods"),
    }
}

async fn read_methods(connection: &Connection) -> zbus::Result<(Vec<InputMethod>, String)> {
    let group: String = call(connection, CONTROLLER, "CurrentInputMethodGroup", &())
        .await?
        .body()
        .deserialize()?;
    let info = call(
        connection,
        CONTROLLER,
        "FullInputMethodGroupInfo",
        &(group.as_str(),),
    )
    .await?;
    let (_name, _default_method, default_layout, _properties, items): (
        String,
        String,
        String,
        HashMap<String, OwnedValue>,
        Vec<GroupItem>,
    ) = info.body().deserialize()?;
    let current: String = call(connection, CONTROLLER, "CurrentInputMethod", &())
        .await?
        .body()
        .deserialize()?;
    Ok((group_methods(&default_layout, items), bounded(current)))
}

/// fcitx's group as the keyboard shows it. The layout an input method types
/// in follows fcitx: its own in the group, else a `keyboard-` method's, else
/// the group's.
fn group_methods(default_layout: &str, items: Vec<GroupItem>) -> Vec<InputMethod> {
    items
        .into_iter()
        .take(MAX_METHODS)
        .map(
            |(
                name,
                long_name,
                native,
                _icon,
                short,
                _language,
                _addon,
                _configurable,
                layout,
                _,
            )| {
                let own = if layout.is_empty() {
                    name.strip_prefix("keyboard-")
                        .unwrap_or_default()
                        .to_owned()
                } else {
                    layout
                };
                let own_layout = !own.is_empty() && own != default_layout;
                let effective = if own.is_empty() {
                    default_layout
                } else {
                    own.as_str()
                };
                let (layout, variant) = effective.split_once('-').unwrap_or((effective, ""));
                let label = if native.is_empty() {
                    long_name
                        .strip_prefix("Keyboard - ")
                        .unwrap_or(&long_name)
                        .to_owned()
                } else {
                    native
                };
                InputMethod {
                    name: bounded(name),
                    label: bounded(label),
                    short: bounded(short),
                    layout: bounded(layout.to_owned()),
                    variant: bounded(variant.to_owned()),
                    own_layout,
                }
            },
        )
        .collect()
}

async fn show(connection: &Connection, fcitx: &mut Fcitx, shown: bool) {
    if !fcitx.supported || shown == fcitx.on_screen {
        return;
    }
    let method = if shown {
        "ShowVirtualKeyboard"
    } else {
        "HideVirtualKeyboard"
    };
    match call(connection, KEYBOARD, method, &()).await {
        // fcitx switches its interface before it answers, so the backend is
        // there for the next key; its name follows as a signal.
        Ok(_) => fcitx.on_screen = shown,
        Err(error) => debug!(%error, method, "fcitx refused its keyboard mode"),
    }
}

async fn backend_call<B>(connection: &Connection, method: &'static str, body: &B)
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    if let Err(error) = call(connection, BACKEND, method, body).await {
        debug!(%error, method, "fcitx keyboard backend call failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_packets_decode() {
        assert!(handle_shell_packet(&[0, 3, 0, 0, 0]).is_ok());
        assert!(handle_shell_packet(&[1]).is_ok());
        assert!(handle_shell_packet(&[2]).is_ok());
        assert!(handle_shell_packet(&[0, 1, 0]).is_err());
        assert!(handle_shell_packet(&[0, 0xff, 0xff, 0xff, 0xff]).is_err());
        assert!(handle_shell_packet(&[3]).is_err());
        assert!(handle_shell_packet(b"\x03pinyin").is_ok());
        assert!(handle_shell_packet(&[3, 0xff]).is_err());
        assert!(handle_shell_packet(&[4]).is_err());
        assert!(handle_shell_packet(&[]).is_err());
    }

    #[test]
    fn long_text_is_cut_on_a_character() {
        let text = "汉".repeat(MAX_TEXT_BYTES);
        let cut = bounded(text);
        assert!(cut.len() <= MAX_TEXT_BYTES);
        assert!(cut.chars().all(|character| character == '汉'));
    }

    #[test]
    fn snapshot_serializes_for_the_shell() {
        let snapshot = PanelSnapshot {
            candidates: vec!["你好".into(), "拟好".into()],
            previous: false,
            next: true,
            cursor: 0,
            preedit: "ni hao".into(),
            methods: group_methods("us", vec![item("pinyin", "Pinyin", "拼音", "拼", "")]),
            current: "pinyin".into(),
        };
        assert_eq!(
            serde_json::to_string(&snapshot).unwrap(),
            concat!(
                r#"{"candidates":["你好","拟好"],"previous":false,"next":true,"cursor":0,"#,
                r#""preedit":"ni hao","methods":[{"name":"pinyin","label":"拼音","short":"拼","#,
                r#""layout":"us","variant":""}],"current":"pinyin"}"#
            )
        );
    }

    fn item(name: &str, long_name: &str, native: &str, short: &str, layout: &str) -> GroupItem {
        (
            name.into(),
            long_name.into(),
            native.into(),
            String::new(),
            short.into(),
            String::new(),
            String::new(),
            true,
            layout.into(),
            HashMap::new(),
        )
    }

    #[test]
    fn methods_type_in_fcitx_layouts() {
        let methods = group_methods(
            "us",
            vec![
                item("keyboard-us", "Keyboard - English (US)", "", "en", ""),
                item("pinyin", "Pinyin", "拼音", "拼", ""),
                item("keyboard-de-nodeadkeys", "Keyboard - German", "", "de", ""),
                item("mozc", "Mozc", "", "あ", "jp"),
            ],
        );
        let summary: Vec<_> = methods
            .iter()
            .map(|method| {
                (
                    method.label.as_str(),
                    method.layout.as_str(),
                    method.variant.as_str(),
                    method.own_layout,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("English (US)", "us", "", false),
                ("拼音", "us", "", false),
                ("German", "de", "nodeadkeys", true),
                ("Mozc", "jp", "", true),
            ]
        );
    }
}
