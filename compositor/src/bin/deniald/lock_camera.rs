//! The camera over the phone's lock screen (`lockScreen.cameraApp`).
//!
//! The lock screen's camera button asks for it; Denial decides. The camera
//! shows without the PIN only when all of this holds:
//!
//! - the phone is locked and logind says so to every program, its screen is
//!   on, the person's home is readable and neither a call nor a ringing
//!   alarm shows over the lock screen;
//! - the app's desktop entry in one of [`ENTRY_FOLDERS`], a file only root
//!   can write, says `X-Denial-LockScreen=camera`: the app promises to keep
//!   to what was made since the lock while logind says the session is
//!   locked, and to run each start as a process of its own;
//! - the window belongs to the process Denial started for this lock from
//!   that entry, is not sandboxed, and calls itself by the app's id.
//!
//! The last point is what keeps every other program out: a name can be
//! claimed, a process cannot. It also means that a camera already open when
//! the phone locked stays under the lock screen with whatever it showed.
//!
//! The grant ends when the window closes or minimizes, when the person goes
//! home or back, when the screen turns off, when a call or alarm comes, and
//! when the phone unlocks. Without a window that has drawn within
//! [`WINDOW_LIMIT`] there is no grant. Every refusal leaves the phone locked:
//! the shell then asks for the PIN and opens the app as any other.

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The shell's requests: one byte, [`OPEN`] or [`LEAVE`].
pub(super) const REQUEST_CHANNEL: &str = "denial/lock_camera";
/// The grant, for the shell: [`LockCamera::packet`].
pub(super) const STATE_CHANNEL: &std::ffi::CStr = c"denial/lock_camera_state";
const OPEN: u8 = 1;
const LEAVE: u8 = 2;

/// How long the app has to show its window.
const WINDOW_LIMIT: Duration = Duration::from_secs(8);

/// Where the app's desktop entry may be. The folders of `XDG_DATA_DIRS` do
/// not count: some of them belong to the user, and so to any of the user's
/// programs.
const ENTRY_FOLDERS: [&str; 2] = ["/usr/local/share/applications", "/usr/share/applications"];
/// Where a program the entry names without a path may be.
const PROGRAM_FOLDERS: [&str; 2] = ["/usr/local/bin", "/usr/bin"];
const ENTRY_KEY: &str = "X-Denial-LockScreen";
const ENTRY_VALUE: &str = "camera";
const MAX_ENTRY_SIZE: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Request {
    Open,
    Leave,
}

impl Request {
    pub(super) fn decode(packet: &[u8]) -> Option<Self> {
        match packet {
            [OPEN] => Some(Self::Open),
            [LEAVE] => Some(Self::Leave),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Started {
    #[default]
    Waiting,
    /// The process Denial started, which leads a session of its own: its
    /// children carry its id as their session.
    Process(i32),
    Failed,
}

/// Tells the compositor what became of the start, from the launcher's thread.
#[derive(Clone, Debug, Default)]
pub(super) struct StartReport(Arc<Mutex<Started>>);

impl StartReport {
    pub(super) fn started(&self, pid: u32) {
        self.set(i32::try_from(pid).map_or(Started::Failed, Started::Process));
    }

    pub(super) fn failed(&self) {
        self.set(Started::Failed);
    }

    fn set(&self, started: Started) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = started;
    }

    fn get(&self) -> Started {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A window of the process Denial started, as the compositor has it now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CameraWindow {
    pub(super) id: u64,
    pub(super) minimized: bool,
    pub(super) drawn: bool,
}

/// What the grant depends on, read once per turn of the event loop.
#[derive(Clone, Copy, Debug)]
pub(super) struct Surroundings {
    pub(super) locked: bool,
    pub(super) screen_on: bool,
    /// A call or a ringing alarm has the lock screen.
    pub(super) outranked: bool,
    pub(super) window: Option<CameraWindow>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Phase {
    #[default]
    Closed,
    /// The app starts. Its window, once open, runs so that it can draw.
    Starting { until: Instant, window: Option<u64> },
    /// The window shows over the lock screen.
    Showing { window: u64 },
    /// The phone unlocked under the window, which stays in front.
    Kept { window: u64 },
    /// The camera needs the PIN.
    Refused,
}

/// What the compositor does with the camera's window after a turn.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Turn {
    /// The window that shows, or prepares to show, over the lock screen.
    pub(super) over_lock: Option<u64>,
    /// The grant ended: this window goes back under the lock screen,
    /// minimized, so that the app stays paused after the unlock too.
    pub(super) put_away: Option<u64>,
    /// The phone unlocked: this window is the app in front.
    pub(super) bring_forward: Option<u64>,
}

#[derive(Debug, Default)]
pub(super) struct LockCamera {
    phase: Phase,
    /// The process started for this lock. Forgotten with the unlock: from
    /// then on it may show anything.
    process: Option<StartReport>,
    /// Tells two refusals apart in [`Self::packet`].
    serial: u8,
}

impl LockCamera {
    /// The shell asks for the camera. `allowed` is what the compositor knows
    /// at once: see the module. Returns where to report the start when the
    /// app has to be started; a window still open from earlier in this lock
    /// is used again.
    pub(super) fn open(
        &mut self,
        now: Instant,
        allowed: bool,
        window_open: bool,
    ) -> Option<StartReport> {
        if matches!(self.phase, Phase::Starting { .. } | Phase::Showing { .. }) {
            return None;
        }
        self.serial = self.serial.wrapping_add(1);
        if !allowed {
            self.phase = Phase::Refused;
            return None;
        }
        self.phase = Phase::Starting {
            until: now + WINDOW_LIMIT,
            window: None,
        };
        if self.process.is_some() && window_open {
            return None;
        }
        let report = StartReport::default();
        self.process = Some(report.clone());
        Some(report)
    }

    /// The start could not even be asked for.
    pub(super) fn refuse(&mut self) {
        self.phase = Phase::Refused;
        self.process = None;
    }

    /// The person went home or back from the camera.
    pub(super) fn leave(&mut self) -> Option<u64> {
        let window = self.window();
        if matches!(self.phase, Phase::Starting { .. } | Phase::Showing { .. }) {
            self.phase = Phase::Closed;
        }
        window
    }

    /// The process whose windows count, once it runs.
    pub(super) fn process(&self) -> Option<i32> {
        match self.process.as_ref()?.get() {
            Started::Process(pid) => Some(pid),
            Started::Waiting | Started::Failed => None,
        }
    }

    /// Whether the grant needs its [`Surroundings`] at all this turn.
    pub(super) fn active(&self) -> bool {
        self.process.is_some() || matches!(self.phase, Phase::Kept { .. })
    }

    /// Whether the camera has the lock screen, or is about to.
    pub(super) fn granted(&self) -> bool {
        matches!(self.phase, Phase::Starting { .. } | Phase::Showing { .. })
    }

    fn window(&self) -> Option<u64> {
        match self.phase {
            Phase::Starting { window, .. } => window,
            Phase::Showing { window } => Some(window),
            Phase::Closed | Phase::Kept { .. } | Phase::Refused => None,
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Starting { until, .. } => Some(until),
            _ => None,
        }
    }

    /// Follows the phone, the app and the clock.
    pub(super) fn turn(&mut self, now: Instant, around: Surroundings) -> Turn {
        let held = self.window();
        if !around.locked {
            self.process = None;
            if let Some(window) = held {
                self.phase = Phase::Kept { window };
                return Turn {
                    bring_forward: Some(window),
                    ..Turn::default()
                };
            }
            if matches!(self.phase, Phase::Starting { .. }) {
                self.phase = Phase::Closed;
            }
            return Turn::default();
        }
        if matches!(self.phase, Phase::Kept { .. }) {
            self.phase = Phase::Closed;
        }
        if !self.granted() {
            return Turn::default();
        }
        let started = self
            .process
            .as_ref()
            .map_or(Started::Failed, StartReport::get);
        self.phase = if around.outranked || !around.screen_on {
            Phase::Closed
        } else {
            match (self.phase, around.window) {
                _ if started == Started::Failed => Phase::Refused,
                (Phase::Showing { window }, Some(seen)) if seen.id == window && !seen.minimized => {
                    self.phase
                }
                (Phase::Starting { .. }, Some(seen)) if seen.drawn && !seen.minimized => {
                    Phase::Showing { window: seen.id }
                }
                (Phase::Starting { until, .. }, _) if now >= until => Phase::Refused,
                // It opened a window and closed it again: it does not run.
                (Phase::Starting { window, .. }, None) if window.is_some() => Phase::Refused,
                (Phase::Starting { until, .. }, seen) => Phase::Starting {
                    until,
                    window: seen.map(|seen| seen.id),
                },
                _ => Phase::Closed,
            }
        };
        if started == Started::Failed {
            self.process = None;
        }
        let over_lock = self.window();
        Turn {
            over_lock,
            put_away: held.filter(|_| over_lock.is_none()),
            bring_forward: None,
        }
    }

    /// The state for the shell: a phase byte (0 closed, 1 starting,
    /// 2 showing, 3 refused, 4 unlocked with the window in front), the
    /// number of the request, and the window's id.
    pub(super) fn packet(&self) -> [u8; 10] {
        let (phase, window) = match self.phase {
            Phase::Closed => (0, 0),
            Phase::Starting { .. } => (1, 0),
            Phase::Showing { window } => (2, window),
            Phase::Refused => (3, 0),
            Phase::Kept { window } => (4, window),
        };
        let mut packet = [0; 10];
        packet[0] = phase;
        packet[1] = self.serial;
        packet[2..].copy_from_slice(&window.to_le_bytes());
        packet
    }
}

/// What an engine that was told nothing knows: the camera is closed.
pub(super) const CLOSED_PACKET: [u8; 10] = [0; 10];

/// The command line of `app`'s desktop entry when it may show over the lock
/// screen. Reads files: not for the compositor's thread.
pub(super) fn command(app: &str) -> Result<Vec<String>, String> {
    let name = format!("{app}.desktop");
    crate::settings::validate_desktop_file_id(&name).map_err(|error| error.to_string())?;
    // The first folder with the entry decides, as for every other reader.
    let path = ENTRY_FOLDERS
        .iter()
        .map(|folder| Path::new(folder).join(&name))
        .find(|path| path.exists())
        .ok_or_else(|| format!("{name} is not installed for the whole system"))?;
    let text = read_root_file(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut arguments = camera_command(&text)?;
    arguments[0] = program(&arguments[0])
        .ok_or_else(|| format!("{} is not a program of the system", arguments[0]))?;
    Ok(arguments)
}

/// A regular file of root's that nobody else can write.
fn root_only(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0
}

fn read_root_file(path: &Path) -> std::io::Result<String> {
    let file = fs::File::open(path)?;
    if !root_only(&file.metadata()?) {
        return Err(std::io::Error::other("is not a file only root can write"));
    }
    let mut text = String::new();
    file.take(MAX_ENTRY_SIZE).read_to_string(&mut text)?;
    Ok(text)
}

fn program(name: &str) -> Option<String> {
    let candidates = if name.starts_with('/') {
        vec![PathBuf::from(name)]
    } else if name.contains('/') {
        return None;
    } else {
        PROGRAM_FOLDERS
            .iter()
            .map(|folder| Path::new(folder).join(name))
            .collect()
    };
    candidates
        .into_iter()
        .find(|path| fs::metadata(path).is_ok_and(|metadata| root_only(&metadata)))
        .and_then(|path| path.into_os_string().into_string().ok())
}

/// The `Exec` line of a desktop entry that says it is a camera for the lock
/// screen, split into arguments without its field codes.
fn camera_command(entry: &str) -> Result<Vec<String>, String> {
    let mut in_entry = false;
    let mut exec = None;
    let mut camera = false;
    for line in entry.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (key.trim_end(), value.trim_start()) {
            ("Exec", value) => exec = Some(value),
            (ENTRY_KEY, value) => camera = value == ENTRY_VALUE,
            _ => {}
        }
    }
    if !camera {
        return Err(format!(
            "its desktop entry has no {ENTRY_KEY}={ENTRY_VALUE}"
        ));
    }
    let arguments = split_exec(exec.unwrap_or_default())
        .ok_or_else(|| "its desktop entry has a broken Exec line".to_owned())?;
    if arguments.is_empty() {
        return Err("its desktop entry starts nothing".to_owned());
    }
    Ok(arguments)
}

/// Splits an `Exec` value as the Desktop Entry Specification quotes it.
/// Arguments with a field code are left out: nothing is opened with the app.
fn split_exec(exec: &str) -> Option<Vec<String>> {
    // The value is a string first: `\\` in the file is one backslash.
    let exec = exec.replace("\\\\", "\\");
    let mut arguments = Vec::new();
    let mut characters = exec.chars().peekable();
    loop {
        while characters.next_if(|c| c.is_ascii_whitespace()).is_some() {}
        if characters.peek().is_none() {
            return Some(arguments);
        }
        let mut argument = String::new();
        let mut field_code = false;
        let mut quoted = false;
        loop {
            match characters.next() {
                None if quoted => return None,
                None => break,
                Some('"') => quoted = !quoted,
                Some('\\') if quoted => argument.push(characters.next()?),
                Some('%') => match characters.next()? {
                    '%' => argument.push('%'),
                    _ => field_code = true,
                },
                Some(c) if c.is_ascii_whitespace() && !quoted => break,
                Some(c) => argument.push(c),
            }
        }
        if !field_code {
            arguments.push(argument);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKED: Surroundings = Surroundings {
        locked: true,
        screen_on: true,
        outranked: false,
        window: None,
    };
    const DRAWN: CameraWindow = CameraWindow {
        id: 7,
        minimized: false,
        drawn: true,
    };

    fn with(window: CameraWindow) -> Surroundings {
        Surroundings {
            window: Some(window),
            ..LOCKED
        }
    }

    /// A camera shown over the lock screen, and the time it is shown at.
    fn showing() -> (LockCamera, Instant) {
        let now = Instant::now();
        let mut camera = LockCamera::default();
        camera
            .open(now, true, false)
            .expect("the app is started")
            .started(42);
        assert_eq!(camera.turn(now, with(DRAWN)).over_lock, Some(7));
        assert_eq!(camera.packet()[0], 2);
        (camera, now)
    }

    #[test]
    fn a_window_shows_once_it_has_drawn() {
        let now = Instant::now();
        let mut camera = LockCamera::default();
        let report = camera.open(now, true, false).unwrap();
        assert_eq!(camera.process(), None);
        assert_eq!(camera.turn(now, LOCKED), Turn::default());
        report.started(42);
        assert_eq!(camera.process(), Some(42));

        // It runs before the shell shows it, or it could never draw.
        let empty = CameraWindow {
            drawn: false,
            ..DRAWN
        };
        assert_eq!(camera.turn(now, with(empty)).over_lock, Some(7));
        assert_eq!(camera.packet()[0], 1);
        assert_eq!(camera.turn(now, with(DRAWN)).over_lock, Some(7));
        assert_eq!(camera.packet(), [2, 1, 7, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(camera.deadline(), None);
    }

    #[test]
    fn a_request_that_is_not_allowed_starts_nothing() {
        let mut camera = LockCamera::default();
        assert!(camera.open(Instant::now(), false, false).is_none());
        assert_eq!(camera.packet()[..2], [3, 1]);
        assert_eq!(camera.turn(Instant::now(), with(DRAWN)), Turn::default());
        // The shell hears of the second refusal too.
        assert!(camera.open(Instant::now(), false, false).is_none());
        assert_eq!(camera.packet()[..2], [3, 2]);
    }

    #[test]
    fn no_window_in_time_or_a_failed_start_asks_for_the_pin() {
        let now = Instant::now();
        let mut camera = LockCamera::default();
        camera.open(now, true, false).unwrap().started(42);
        let until = camera.deadline().unwrap();
        camera.turn(until - Duration::from_millis(1), LOCKED);
        assert_eq!(camera.packet()[0], 1);
        // A window that never drew counts as none, and goes away.
        let empty = CameraWindow {
            drawn: false,
            ..DRAWN
        };
        camera.turn(until - Duration::from_millis(1), with(empty));
        let turn = camera.turn(until, with(empty));
        assert_eq!((turn.over_lock, turn.put_away), (None, Some(7)));
        assert_eq!(camera.packet()[0], 3);

        let mut camera = LockCamera::default();
        camera.open(now, true, false).unwrap().failed();
        assert_eq!(camera.turn(now, LOCKED), Turn::default());
        assert_eq!(camera.packet()[0], 3);
        assert!(!camera.active());

        // An app that opens its window and quits.
        let mut camera = LockCamera::default();
        camera.open(now, true, false).unwrap().started(42);
        camera.turn(now, with(empty));
        camera.turn(now, LOCKED);
        assert_eq!(camera.packet()[0], 3);
    }

    #[test]
    fn every_end_puts_the_window_away() {
        let ends = [
            LOCKED,
            Surroundings {
                screen_on: false,
                ..with(DRAWN)
            },
            Surroundings {
                outranked: true,
                ..with(DRAWN)
            },
            with(CameraWindow {
                minimized: true,
                ..DRAWN
            }),
            // Another window of the app is not the one that was let over.
            with(CameraWindow { id: 8, ..DRAWN }),
        ];
        for around in ends {
            let (mut camera, now) = showing();
            let turn = camera.turn(now, around);
            assert_eq!((turn.over_lock, turn.put_away), (None, Some(7)));
            assert_eq!(camera.packet()[0], 0);
            // Nothing brings it back but another request.
            assert_eq!(camera.turn(now, with(DRAWN)), Turn::default());
        }
        let (mut camera, now) = showing();
        assert_eq!(camera.leave(), Some(7));
        assert_eq!(camera.packet()[0], 0);
        assert_eq!(camera.turn(now, with(DRAWN)), Turn::default());
        assert_eq!(camera.leave(), None);
    }

    #[test]
    fn the_same_lock_uses_an_open_camera_again() {
        let (mut camera, now) = showing();
        camera.leave();
        assert!(camera.open(now, true, true).is_none());
        // Still minimized from when it was left; the compositor restores it.
        let minimized = CameraWindow {
            minimized: true,
            ..DRAWN
        };
        assert_eq!(camera.turn(now, with(minimized)).over_lock, Some(7));
        assert_eq!(camera.turn(now, with(DRAWN)).over_lock, Some(7));
        assert_eq!(camera.packet()[0], 2);

        // Closed meanwhile, it is started again.
        camera.leave();
        assert!(camera.open(now, true, false).is_some());
    }

    #[test]
    fn an_unlock_keeps_the_window_and_forgets_the_process() {
        let (mut camera, now) = showing();
        let unlocked = Surroundings {
            locked: false,
            ..with(DRAWN)
        };
        let turn = camera.turn(now, unlocked);
        assert_eq!((turn.over_lock, turn.bring_forward), (None, Some(7)));
        assert_eq!(camera.packet()[0], 4);
        assert_eq!(camera.process(), None);
        assert_eq!(camera.turn(now, unlocked), Turn::default());

        // The next lock covers it, and its camera is another process.
        assert_eq!(camera.turn(now, with(DRAWN)), Turn::default());
        assert_eq!(camera.packet()[0], 0);
        assert!(camera.open(now, true, true).is_some());
    }

    #[test]
    fn an_unlock_before_the_window_leaves_an_ordinary_start() {
        let now = Instant::now();
        let mut camera = LockCamera::default();
        camera.open(now, true, false).unwrap().started(42);
        let unlocked = Surroundings {
            locked: false,
            ..LOCKED
        };
        assert_eq!(camera.turn(now, unlocked), Turn::default());
        assert_eq!(camera.packet()[0], 0);
        assert!(!camera.active());
    }

    #[test]
    fn a_second_press_changes_nothing() {
        let (mut camera, now) = showing();
        assert!(camera.open(now, true, true).is_none());
        assert!(camera.open(now, false, true).is_none());
        assert_eq!(camera.packet()[..2], [2, 1]);
    }

    #[test]
    fn only_an_entry_that_says_so_is_a_camera() {
        let entry = "[Desktop Entry]\nName=Camera\nExec=camera %U --lens \"a b\" 50%%\n";
        assert!(camera_command(entry).is_err());
        assert!(camera_command(&format!("{entry}X-Denial-LockScreen=notes\n")).is_err());
        // The key of an action is not the entry's.
        assert!(
            camera_command(&format!(
                "{entry}[Desktop Action x]\nX-Denial-LockScreen=camera\n"
            ))
            .is_err()
        );
        assert_eq!(
            camera_command(&format!(
                "{entry}X-Denial-LockScreen=camera\n[Desktop Action x]\nExec=other\n"
            ))
            .unwrap(),
            ["camera", "--lens", "a b", "50%"]
        );
        assert!(camera_command("[Desktop Entry]\nX-Denial-LockScreen=camera\n").is_err());
        assert!(split_exec("camera \"unfinished").is_none());
    }

    #[test]
    fn files_of_the_user_do_not_count() {
        let path = std::env::temp_dir().join(format!("lock-camera-{}.desktop", std::process::id()));
        fs::write(&path, "[Desktop Entry]\n").unwrap();
        let own = read_root_file(&path);
        fs::remove_file(&path).unwrap();
        // Tests run as root see their own files as root's.
        if fs::metadata("/proc/self").unwrap().uid() != 0 {
            assert!(own.is_err());
        }
        assert!(program("./camera").is_none());
        assert!(command("../camera").is_err());
        assert!(command("org.denialwm.NoSuchCamera").is_err());
    }

    #[test]
    fn requests_are_one_known_byte() {
        assert_eq!(Request::decode(&[1]), Some(Request::Open));
        assert_eq!(Request::decode(&[2]), Some(Request::Leave));
        assert_eq!(Request::decode(&[]), None);
        assert_eq!(Request::decode(&[1, 0]), None);
        assert_eq!(Request::decode(&[9]), None);
    }
}
