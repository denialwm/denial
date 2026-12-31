//! Always-on display on the mobile shell.
//!
//! A root-owned `/etc/denial/ambient-display.json` names the output whose
//! panel can keep showing its last frame while the output is off, and the
//! panel driver's switch for that:
//!
//! ```json
//! {
//!   "output": "DSI-1",
//!   "switch": "/sys/module/panel_xiaomi_pudding_p3/parameters/ambient",
//!   "brightness": 35,
//!   "brightness_range": [15, 412]
//! }
//! ```
//!
//! `brightness` is the raw backlight code used when entering always-on mode.
//! Panels whose driver retains normal `0x51` brightness while self-refreshing
//! may also declare `"brightness_range": [min, max]` (`min < max`) to enable
//! user-adjustable always-on brightness (`lockScreen.alwaysOnBrightness`,
//! `0.0..=1.0`, perceptually mapped across `[min, max]` with a cube-root
//! lightness curve). When `brightness_range` is omitted or invalid, the panel
//! uses fixed `brightness` and Denial advertises adjustable always-on
//! brightness as unsupported so Settings hides the option.
//!
//! Turning that output off while the session locks goes through the lock
//! screen first: the shell fades everything but the always-on picture to
//! black and says when it has drawn it, the backlight fades to the
//! `brightness` code beside it, and the output turns off with the switch set
//! once the frame the shell spoke of is on screen: the panel keeps whatever
//! frame came last.
//! The panel driver then keeps the picture lit its own way. A panel that
//! refreshes as slowly as 1 Hz stays in normal mode at that rate, showing the
//! picture at that code unchanged; one that cannot uses its always-on mode,
//! and the code is the one whose picture looks like that mode's. The output
//! turns off as soon as the picture is up.
//!
//! Each minute the output lights for one frame, the clock's next minute, and
//! goes off again with the switch still set, so the panel keeps its
//! always-on state. A wake clears the switch, and the shell fades the rest
//! back in beside the backlight.
//!
//! Two settings choose the picture, read at each blank:
//! `lockScreen.alwaysOnDisplay` keeps the clock (on by default). Turned off,
//! `lockScreen.fingerprintWhileDark` (on by default) keeps only the
//! fingerprint sensor's mark, where the lock screen marks an under-display
//! sensor; that picture never changes, so it has no minute refresh. With
//! neither, the output turns off as usual. Beside the clock,
//! `lockScreen.alwaysOnContent` picks the wallpaper with its subject, nothing,
//! or the picture of the app `lockScreen.alwaysOnApp` names; without it the
//! shell chooses: the newest app's picture, the clock alone over a moving
//! wallpaper, or the wallpaper. The shell draws the choice, and the frontend's
//! `ambient` keeps the pictures of other apps away from it. The choice is the
//! one at the blank: a change made while the picture is up waits for the
//! next.
//!
//! The shell may also ask for a frame sooner than the next minute when its
//! always-on picture changed (REDRAW): the output lights the same way, at
//! once, or right after a refresh already under way. The shell only draws
//! while the output is lit, so that refresh waits for a READY for each
//! REDRAW, sent once the frame with the new picture is on its way, before
//! it turns off.
//!
//! An app may keep a picture there too (denial-ambient-v1, the frontend's
//! `ambient`): while the clock shows, it is asked for one at once and then
//! on its interval's grid in wall time, `REFRESH_LAG` after each tick as the
//! clock's minute is. The shell shows the answer with a REDRAW like any new
//! picture; the minute's own refresh waits a moment for it, so the clock
//! and the app share one wake.
//!
//! The session must be able to write the switch. An edited profile applies
//! from the next blank.

use std::collections::BTreeSet;
use std::ffi::CStr;
use std::fmt;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use denial_core::topology::OutputId;
use serde::Deserialize;
use tracing::{info, warn};

use super::RuntimeState;
use super::flutter_runtime::FlutterRuntime;
use super::kms_state::Scanout;
use super::output_scheduler::OutputScheduler;
use super::system_controls::BrightnessFade;

pub(super) const CHANNEL: &CStr = c"denial/ambient_display";
pub(super) const PROFILE_PATH: &str = "/etc/denial/ambient-display.json";
const ENTER: u8 = 1;
const LEAVE: u8 = 2;
const ENTER_FINGERPRINT: u8 = 3;
const READY: u8 = 1;
const REDRAW: u8 = 2;

/// The shell's fade, which the backlight's follows.
const SHELL_FADE: Duration = Duration::from_millis(420);

/// Past this the output turns off anyway.
const FADE_LIMIT: Duration = Duration::from_millis(1200);

/// How long the output stays lit after the shell's READY for the frames it
/// drew by then to reach the screen.
const SHOW_LIMIT: Duration = Duration::from_millis(250);

/// Past this the output turns off even if the off-thread panel switch write
/// has not completed yet.
const SWITCH_LIMIT: Duration = Duration::from_millis(250);

/// The shell's clock turns over on the minute; its frame follows.
const REFRESH_LAG: Duration = Duration::from_millis(250);

/// Past this a refresh's output turns off without its frame.
const REFRESH_LIMIT: Duration = Duration::from_secs(2);

/// How long the minute's refresh waits for an app asked for its picture
/// to answer (its REDRAW), so both go out in one wake.
const APP_ANSWER: Duration = Duration::from_millis(300);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    output: String,
    switch: PathBuf,
    brightness: u32,
    /// Optional `[min, max]` raw backlight code range (`min < max`) for panels
    /// that keep variable `0x51` brightness in ambient mode. When omitted or
    /// invalid, adjustable always-on brightness is reported as unsupported and
    /// `brightness` is always used directly.
    #[serde(default)]
    brightness_range: Option<[u32; 2]>,
    /// The refresh rate the output takes while it shows the always-on
    /// picture, in Hz: a panel that scans its always-on picture at a rate of
    /// its own (such as the RM692H5's idle mode at 60 Hz) and tears or
    /// flickers when the host's mode runs another. A rate the output cannot
    /// switch to without a modeset is not taken. Unset: the user's rate.
    #[serde(default)]
    refresh: Option<u32>,
    /// Older profiles held the finished picture this long before the output
    /// turned off; it is read and no longer waited for.
    #[serde(default, rename = "settle_ms")]
    _settle_ms: u64,
}

impl Profile {
    fn load(path: &Path) -> Result<Self, String> {
        let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if !metadata.is_file()
            || metadata.uid() != 0
            || metadata.mode() & 0o022 != 0
            || metadata.len() > 4096
        {
            return Err("profile must be a root-owned, protected regular file".into());
        }
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let profile: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if let Some([min, max]) = profile.brightness_range
            && min >= max
        {
            warn!(
                min,
                max,
                "ignoring invalid ambient-display brightness_range (requires min < max)"
            );
        }
        Ok(profile)
    }

    /// The declared `[min, max]` raw backlight code bounds when present and
    /// valid (`min < max`).
    fn valid_brightness_range(&self) -> Option<(u32, u32)> {
        let [min, max] = self.brightness_range?;
        (min < max).then_some((min, max))
    }

    /// Normalized `0.0..=1.0` slider default corresponding to `self.brightness`
    /// within the declared range; `None` when adjustable always-on brightness
    /// is not declared or invalid.
    fn default_brightness_level(&self) -> Option<f64> {
        let (min, max) = self.valid_brightness_range()?;
        Some(level_for_raw(self.brightness, min, max))
    }

    /// Resolves the target raw backlight code for an always-on blank from the
    /// user's normalized `lockScreen.alwaysOnBrightness` setting (if any),
    /// falling back to `self.brightness` when unset or unsupported and always
    /// clamping strictly within `[min, max]` when a valid range is declared.
    fn resolve_brightness(&self, level: Option<f64>) -> u32 {
        let Some((min, max)) = self.valid_brightness_range() else {
            return self.brightness;
        };
        match level {
            Some(level) if level.is_finite() => raw_for_level(level, min, max),
            _ => self.brightness.clamp(min, max),
        }
    }
}

/// Maps a normalized `0.0..=1.0` brightness level onto `[min, max]` evenly to
/// the eye (lightness scales roughly as the cube root of luminance, matching
/// `system_controls::brightness::perceptual_mix`).
fn raw_for_level(level: f64, min: u32, max: u32) -> u32 {
    if min >= max {
        return min;
    }
    if !level.is_finite() {
        return min;
    }
    let t = level.clamp(0.0, 1.0);
    if t <= 0.0 {
        return min;
    }
    if t >= 1.0 {
        return max;
    }
    let lo = f64::from(min).cbrt();
    let hi = f64::from(max).cbrt();
    let raw = (lo + (hi - lo) * t).powi(3).round();
    (raw as u32).clamp(min, max)
}

/// Inverse of [`raw_for_level`]: where `raw` sits on `0.0..=1.0` within
/// `[min, max]`, rounded to four decimals for clean settings serialization.
fn level_for_raw(raw: u32, min: u32, max: u32) -> f64 {
    if raw <= min || min >= max {
        return 0.0;
    }
    if raw >= max {
        return 1.0;
    }
    let lo = f64::from(min).cbrt();
    let hi = f64::from(max).cbrt();
    let level = ((f64::from(raw).cbrt() - lo) / (hi - lo)).clamp(0.0, 1.0);
    (level * 10_000.0).round() / 10_000.0
}

/// Reads the profile from disk once (for startup settings initialization) and
/// returns the normalized default brightness level if the display declares a
/// valid adjustable range.
pub(super) fn default_brightness_level() -> Option<f64> {
    Profile::load(Path::new(PROFILE_PATH))
        .ok()
        .and_then(|profile| profile.default_brightness_level())
}

/// Reloads `/etc/denial/ambient-display.json` if its modification time changed
/// and propagates any change in adjustable always-on brightness capability to
/// the live settings metadata.
pub(super) fn sync_capability(events: &mut RuntimeState) {
    let default_level = events
        .ambient_display
        .profile()
        .and_then(Profile::default_brightness_level);
    apply_brightness_capability(events, default_level);
}

fn apply_brightness_capability(events: &mut RuntimeState, default_level: Option<f64>) {
    if let Some(frontend) = events.wayland.as_mut()
        && frontend.settings.always_on_brightness_default != default_level
    {
        frontend.settings.always_on_brightness_default = default_level;
        events.published_settings_document_revision = None;
    }
}

pub(super) fn decode_ready(packet: &[u8]) -> bool {
    packet == [READY]
}

pub(super) fn decode_redraw(packet: &[u8]) -> bool {
    packet == [REDRAW]
}

/// What the always-on picture keeps.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Look {
    /// The lock screen's clock, refreshed each minute.
    #[default]
    Clock,
    /// Only the fingerprint sensor's mark: a still picture.
    Fingerprint,
}

impl Look {
    /// What `lockScreen.alwaysOnDisplay` and `lockScreen.fingerprintWhileDark`
    /// ask for; None when the output should just turn off. Beside a desk the
    /// phone stays unlocked and offers no fingerprint.
    fn chosen(events: &RuntimeState, beside_desk: bool) -> Option<Self> {
        let settings = &events.wayland.as_ref()?.settings;
        if settings.always_on_display() {
            return Some(Self::Clock);
        }
        let marked = events
            .authentication
            .as_ref()
            .is_some_and(|authentication| authentication.fingerprint_marked());
        (!beside_desk && settings.fingerprint_while_dark() && marked).then_some(Self::Fingerprint)
    }

    fn command(self) -> u8 {
        match self {
            Self::Clock => ENTER,
            Self::Fingerprint => ENTER_FINGERPRINT,
        }
    }
}

/// A power-off held while the shell fades to the always-on picture.
#[derive(Clone, Copy, Debug)]
struct Held {
    output: OutputId,
    /// Past this the output turns off without the shell's READY.
    deadline: Instant,
    /// The shell's READY came: past this the output turns off even if its
    /// last frame is not on screen yet.
    ready: Option<Instant>,
}

impl Held {
    fn until(self) -> Instant {
        self.ready.unwrap_or(self.deadline)
    }
}

/// An output lit only to draw the next minute.
#[derive(Clone, Copy, Debug)]
struct Refresh {
    output: OutputId,
    started: Instant,
    /// The frame is out, or a sleep did not wait for it, and the output's
    /// power-off queued.
    shown: bool,
    /// Asked for by the shell: it ends with the shell's READY.
    redraw: bool,
}

struct SwitchJob {
    path: PathBuf,
    on: bool,
    done: Arc<AtomicBool>,
}

#[derive(Default)]
struct SwitchWriterState {
    pending: Option<SwitchJob>,
    closing: bool,
}

/// Lazily-started `SCHED_OTHER` worker that writes the panel's ambient sysfs
/// switch off the `SCHED_RR` main thread, preserving strict ordering between
/// enter (`"Y"`) and leave (`"N"`) transitions.
struct SwitchWriter {
    shared: Arc<(Mutex<SwitchWriterState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl fmt::Debug for SwitchWriter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SwitchWriter")
    }
}

impl SwitchWriter {
    fn start() -> std::io::Result<Self> {
        let shared = Arc::new((Mutex::new(SwitchWriterState::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("denial-ambient-io".into())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("ambient-io");
                run_switch_writer(&worker_shared);
            })?;
        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    fn submit(&self, path: PathBuf, on: bool) -> Arc<AtomicBool> {
        let done = Arc::new(AtomicBool::new(false));
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(previous) = guard.pending.replace(SwitchJob {
                path,
                on,
                done: Arc::clone(&done),
            }) {
                // Superseded before it ran; unblock any waiter on the stale job.
                previous.done.store(true, Ordering::Release);
            }
        }
        changed.notify_all();
        done
    }
}

impl Drop for SwitchWriter {
    fn drop(&mut self) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.closing = true;
        }
        changed.notify_all();
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
        {
            warn!("ambient display sysfs worker panicked during shutdown");
        }
    }
}

fn run_switch_writer(shared: &(Mutex<SwitchWriterState>, Condvar)) {
    let (state, changed) = shared;
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let Some(job) = guard.pending.take() else {
            if guard.closing {
                return;
            }
            guard = changed.wait(guard).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        drop(guard);
        if let Err(error) = fs::write(&job.path, if job.on { "Y" } else { "N" }) {
            warn!(
                %error,
                path = %job.path.display(),
                "could not set the always-on display switch"
            );
        }
        job.done.store(true, Ordering::Release);
        denial_platform::loop_wake::wake();
        guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    }
}

#[derive(Debug)]
struct PendingSwitch {
    output: OutputId,
    /// True when turning the panel switch on before DPMS off; false when
    /// clearing it before waking for fingerprint acquisition.
    on: bool,
    deadline: Instant,
    done: Arc<AtomicBool>,
}

#[derive(Debug, Default)]
pub(super) struct AmbientDisplay {
    /// Loaded on use and again whenever the file changes, keyed by its
    /// modification time; None inside when there is no usable profile.
    profile: Option<(Option<SystemTime>, Option<Profile>)>,
    /// What the switch was last set to.
    switched: Option<bool>,
    /// Lazily started off-thread writer for the panel's ambient sysfs switch.
    switch_writer: Option<SwitchWriter>,
    /// A power-off held while the shell fades.
    held: Option<Held>,
    /// A power transition waiting for an off-thread panel switch write to
    /// complete before DRM DPMS runs.
    switching: Option<PendingSwitch>,
    /// A held power-off the shell let through, until the output is off.
    released: Option<OutputId>,
    /// Outputs whose shell shows the always-on picture.
    entered: BTreeSet<OutputId>,
    /// What the picture keeps, chosen at the blank.
    look: Look,
    /// Entered outputs seen off: lit again by anything but a refresh, they
    /// ask for the rest back.
    dark: BTreeSet<OutputId>,
    /// When the next minute's frame is due (monotonic).
    refresh_due: Option<Instant>,
    /// Wall-clock time of the next minute's frame, so resume after s2idle
    /// (where `Instant` pauses) knows whether a minute boundary passed.
    refresh_wall_due: Option<SystemTime>,
    refresh: Option<Refresh>,
    /// The shell asked for a frame while a refresh was under way: the next
    /// one starts as soon as that one is over.
    redraw_after: bool,
    /// The refresh due next is the shell's.
    redraw_due: bool,
    /// Pictures the shell asked to show (REDRAW) and has not yet said are
    /// drawn (READY, one for each).
    undrawn: u32,
    /// The profile's refresh rate in mHz, read at the blank.
    rate: Option<u32>,
    /// When the always-on app's next picture is due (denial-ambient-v1).
    app_due: Option<Instant>,
    /// When the app was asked for a picture whose REDRAW has not come yet.
    app_asked: Option<Instant>,
}

impl AmbientDisplay {
    fn profile(&mut self) -> Option<&Profile> {
        let path = Path::new(PROFILE_PATH);
        let modified = fs::symlink_metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok();
        if self
            .profile
            .as_ref()
            .is_none_or(|(key, _)| *key != modified)
        {
            let profile = modified.and_then(|_| match Profile::load(path) {
                Ok(profile) => {
                    info!(output = %profile.output, "always-on display profile loaded");
                    Some(profile)
                }
                Err(error) => {
                    warn!(%error, "always-on display profile rejected");
                    None
                }
            });
            self.profile = Some((modified, profile));
            if self.entered.is_empty() {
                // A switch left set would keep an unlocked blank lit.
                self.switched = None;
                let _ = self.set_switch(false);
            }
        }
        self.profile.as_ref()?.1.as_ref()
    }

    /// Requests an off-thread write to the panel's ambient switch. Returns a
    /// completion flag when submitted asynchronously, or `None` if already set,
    /// unconfigured, or completed synchronously as a fallback.
    fn set_switch(&mut self, on: bool) -> Option<Arc<AtomicBool>> {
        if self.switched == Some(on) {
            return None;
        }
        let path = self
            .profile
            .as_ref()
            .and_then(|(_, profile)| profile.as_ref())
            .map(|profile| profile.switch.clone())?;
        self.switched = Some(on);
        if self.switch_writer.is_none() {
            match SwitchWriter::start() {
                Ok(writer) => self.switch_writer = Some(writer),
                Err(error) => {
                    warn!(%error, "could not start ambient switch writer; writing synchronously");
                }
            }
        }
        if let Some(writer) = &self.switch_writer {
            return Some(writer.submit(path, on));
        }
        if let Err(error) = fs::write(&path, if on { "Y" } else { "N" }) {
            warn!(%error, path = %path.display(), "could not set the always-on display switch");
            self.switched = None;
        }
        None
    }

    /// Lit only to draw the next minute: still dark to everything else.
    pub(super) fn refreshing(&self, output: OutputId) -> bool {
        self.refresh.is_some_and(|refresh| refresh.output == output)
    }

    /// The always-on picture is on the output, or on its way there.
    pub(super) fn covers(&self, output: OutputId) -> bool {
        self.entered.contains(&output)
    }

    /// The output is still lit only to finish turning off into the always-on
    /// picture (fading, setting the panel switch, or waiting for DPMS off).
    pub(super) fn turning_off(&self, output: OutputId) -> bool {
        self.held.is_some_and(|held| held.output == output)
            || self
                .switching
                .as_ref()
                .is_some_and(|pending| pending.output == output && pending.on)
            || self.released == Some(output)
    }

    /// The refresh rate `output` holds while it shows the always-on picture,
    /// in mHz (`refresh.hold` in `output_scheduler::refresh_switch`).
    pub(super) fn refresh_hold(&self, output: OutputId) -> Option<u32> {
        self.rate.filter(|_| self.entered.contains(&output))
    }

    pub(super) fn refresh_under_way(&self) -> bool {
        self.refresh.is_some()
    }

    fn schedule_next_minute(&mut self, now: Instant, wall_now: SystemTime) {
        let delay = next_minute_delay(wall_now);
        self.refresh_due = Some(now + delay);
        self.refresh_wall_due = Some(wall_now + delay);
    }

    /// Refreshes at once if the picture's minute is over, or when it will be.
    fn follow_minute(&mut self, now: Instant, wall_now: SystemTime) {
        if self.refresh_wall_due.is_some_and(|due| wall_now >= due) {
            self.refresh_due = Some(now);
            self.refresh_wall_due = Some(wall_now);
        } else {
            self.schedule_next_minute(now, wall_now);
        }
    }

    /// The output a refresh lit is off again. Before a sleep nothing is due:
    /// the resume knows how late it is.
    fn refresh_over(&mut self, now: Instant, wall_now: SystemTime, preparing: bool) {
        self.refresh = None;
        // Pictures asked for during this refresh that the shell has already
        // drawn went out with it.
        self.redraw_due = std::mem::take(&mut self.redraw_after) && self.undrawn > 0;
        if self.redraw_due {
            self.refresh_wall_due = Some(wall_now);
        }
        if !preparing {
            self.follow_minute(now, wall_now);
        }
    }

    /// Cuts an in-flight minute refresh short and pauses monotonic refresh
    /// deadlines while the system prepares for sleep so a refresh never races
    /// `PrepareForSleep(true)` and powers the panel back on.
    ///
    /// The refresh lasts until its output is off: forgotten sooner, the output
    /// still lit would look woken, and the panel would lose its picture. Its
    /// minute stays due, as the frame may not have come.
    pub(super) fn on_sleep_prepare(
        &mut self,
        output_power_requests: &mut std::collections::BTreeMap<OutputId, bool>,
    ) {
        if let Some(refresh) = self.refresh.as_mut() {
            refresh.shown = true;
            self.undrawn = 0;
            self.redraw_after = false;
            self.redraw_due = false;
            output_power_requests.insert(refresh.output, false);
        }
        self.refresh_due = None;
    }

    /// Reconciles the minute refresh deadline against wall time after resume:
    /// `Instant` pauses during `s2idle`, so a stale pre-sleep deadline would
    /// otherwise fire 10-20 s after wake and collide with the next suspend.
    pub(super) fn on_sleep_resume(&mut self, now: Instant, wall_now: SystemTime) {
        if self.look != Look::Clock || self.dark.is_empty() || self.refresh.is_some() {
            return;
        }
        self.follow_minute(now, wall_now);
    }

    /// The shell's always-on picture changed: show it now rather than at
    /// the next minute. Only a dark clock picture has frames to refresh.
    fn redraw(&mut self, now: Instant) {
        // Whoever's picture this is, the app's answer or not, it goes out
        // now: the minute waits no longer.
        self.app_asked = None;
        if self.look != Look::Clock || self.dark.is_empty() {
            return;
        }
        if self.refresh.is_some() {
            self.redraw_after = true;
        } else {
            self.refresh_due = Some(now);
            self.redraw_due = true;
        }
        self.undrawn += 1;
    }

    pub(super) fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        [
            self.held.map(Held::until),
            self.switching.as_ref().map(|pending| pending.deadline),
            self.refresh_due,
            self.refresh.map(|refresh| refresh.started + REFRESH_LIMIT),
            self.app_due,
            self.app_asked.map(|asked| asked + APP_ANSWER),
        ]
        .into_iter()
        .flatten()
        .fold(timeout, |timeout, deadline| {
            timeout.min(deadline.saturating_duration_since(now))
        })
    }
}

/// Whether every frame drawn for `output` so far has gone to the display:
/// none is being drawn or waits to be shown. READY only says the shell built
/// its last one, and turning the output off drops a frame still waiting, so
/// the panel would keep the one before it. (A flip under way is waited for
/// by the power-off itself.)
fn frames_shown(runtime: &FlutterRuntime, scheduler: &OutputScheduler, output: OutputId) -> bool {
    runtime.output_target_available(output) && scheduler.ready_handoff_available(output)
}

/// Holds the always-on output's power-off until the shell shows the picture,
/// lets a wake during the fade cancel it, and runs each minute's refresh.
/// Runs before power requests are applied.
pub(super) fn hold_power_off(
    runtime: &mut FlutterRuntime,
    scheduler: &OutputScheduler,
    scanouts: &[Scanout],
    events: &mut RuntimeState,
    now: Instant,
) {
    let ready = runtime.take_ambient_display_ready();
    if ready && events.ambient_display.held.is_none() {
        let state = &mut events.ambient_display;
        state.undrawn = state.undrawn.saturating_sub(1);
    }
    if runtime.take_ambient_display_redraw() {
        events.ambient_display.redraw(now);
    }
    if events.ambient_display.entered.is_empty()
        && events
            .wayland
            .as_mut()
            .is_some_and(|frontend| frontend.follow_ambient_choice())
    {
        // The shell learns whose picture it has.
        events.scene_sync.mark_dirty();
    }
    app_frames(events, now);

    // A covered output woken or kept lit for fingerprint acquisition keeps
    // its always-on shell picture and backlight, but clears the panel's
    // hardware ambient switch so normal refresh and HBM illumination work.
    let fingerprint_output = events
        .ambient_display
        .entered
        .iter()
        .copied()
        .find(|&output| events.fingerprint.wants_lit(output, now));
    if let Some(output) = fingerprint_output {
        if events
            .ambient_display
            .refresh
            .is_some_and(|refresh| refresh.output == output)
        {
            events.ambient_display.refresh = None;
        }
        if events
            .ambient_display
            .held
            .is_some_and(|held| held.output == output)
        {
            events.ambient_display.held = None;
            events.ambient_display.dark.insert(output);
        }
        if events.ambient_display.released == Some(output) {
            events.ambient_display.released = None;
            events.ambient_display.dark.insert(output);
        }
        if events
            .ambient_display
            .switching
            .as_ref()
            .is_some_and(|pending| pending.output == output && pending.on)
        {
            events.ambient_display.switching = None;
            events.ambient_display.dark.insert(output);
        }
        if events.output_power_requests.get(&output) == Some(&false) {
            events.output_power_requests.remove(&output);
        }
        if events.ambient_display.switched != Some(false)
            && let Some(done) = events.ambient_display.set_switch(false)
            && events.output_power_requests.get(&output) == Some(&true)
        {
            events.ambient_display.switching = Some(PendingSwitch {
                output,
                on: false,
                deadline: now + SWITCH_LIMIT,
                done,
            });
            events.output_power_requests.remove(&output);
            return;
        }
    }

    if refresh(runtime, scheduler, scanouts, events, now) {
        return;
    }
    if let Some(pending) = events.ambient_display.switching.as_ref() {
        let output = pending.output;
        let on = pending.on;
        let deadline = pending.deadline;
        let finished = pending.done.load(Ordering::Acquire);
        if !on {
            if !events.fingerprint.exclusive_for(output) {
                events.ambient_display.switching = None;
                events.ambient_display.entered.remove(&output);
                events.ambient_display.dark.remove(&output);
                leave(runtime, events);
                events.output_power_requests.insert(output, true);
                info!("always-on display cancelled by a wake");
            } else if finished || now >= deadline {
                if !finished {
                    warn!("ambient display switch clear did not finish in time");
                }
                events.ambient_display.switching = None;
                events.output_power_requests.insert(output, true);
            } else {
                events.output_power_requests.remove(&output);
            }
            return;
        }
        match events.output_power_requests.get(&output) {
            Some(true) => {
                events.ambient_display.switching = None;
                events.ambient_display.entered.remove(&output);
                events.ambient_display.dark.remove(&output);
                leave(runtime, events);
                info!("always-on display cancelled by a wake");
            }
            _ if finished || now >= deadline => {
                if !finished {
                    warn!("ambient display switch write did not finish in time");
                }
                events.ambient_display.switching = None;
                events.ambient_display.released = Some(output);
                events.output_power_requests.insert(output, false);
            }
            _ => {
                events.output_power_requests.remove(&output);
            }
        }
        return;
    }
    if let Some(mut held) = events.ambient_display.held {
        let output = held.output;
        if ready && held.ready.is_none() {
            held.ready = Some(now + SHOW_LIMIT);
            events.ambient_display.held = Some(held);
        }
        let shown = held.ready.is_some() && frames_shown(runtime, scheduler, output);
        match events.output_power_requests.get(&output) {
            Some(true) => {
                // Woken while fading: the output stays lit.
                events.ambient_display.held = None;
                events.ambient_display.entered.remove(&output);
                events.ambient_display.dark.remove(&output);
                leave(runtime, events);
                info!("always-on display cancelled by a wake");
            }
            _ if shown || now >= held.until() => {
                if !shown {
                    warn!(
                        ready = held.ready.is_some(),
                        "the always-on picture did not reach the screen in time"
                    );
                }
                events.ambient_display.held = None;
                if let Some(done) = events.ambient_display.set_switch(true) {
                    events.ambient_display.switching = Some(PendingSwitch {
                        output,
                        on: true,
                        deadline: now + SWITCH_LIMIT,
                        done,
                    });
                    events.output_power_requests.remove(&output);
                } else {
                    events.ambient_display.released = Some(output);
                    events.output_power_requests.insert(output, false);
                }
            }
            _ => {
                events.output_power_requests.remove(&output);
            }
        }
        return;
    }

    if let Some(output) = events
        .ambient_display
        .released
        .filter(|output| events.output_power_requests.get(output) == Some(&true))
    {
        // Woken before the output went off: it stays lit.
        events.ambient_display.released = None;
        events.ambient_display.entered.remove(&output);
        events.ambient_display.dark.remove(&output);
        leave(runtime, events);
        return;
    }

    // An output already showing the always-on picture (for instance returning
    // after a screen-off fingerprint attempt) only needs its panel switch set.
    let reenter_output = events
        .ambient_display
        .entered
        .iter()
        .copied()
        .find(|&output| {
            events.ambient_display.released != Some(output)
                && events.output_power_requests.get(&output) == Some(&false)
                && scanouts
                    .iter()
                    .any(|scanout| scanout.output.id == output && scanout.powered)
        });
    if let Some(output) = reenter_output {
        if events.call_proximity.keeps_dark(output) {
            events.ambient_display.entered.remove(&output);
            events.ambient_display.dark.remove(&output);
            leave(runtime, events);
            return;
        }
        if let Some(done) = events.ambient_display.set_switch(true) {
            events.ambient_display.switching = Some(PendingSwitch {
                output,
                on: true,
                deadline: now + SWITCH_LIMIT,
                done,
            });
            events.output_power_requests.remove(&output);
        } else {
            events.ambient_display.released = Some(output);
        }
        return;
    }

    let Some((output, beside_desk)) = power_off_to_hold(scanouts, events) else {
        return;
    };
    if events.ambient_display.released == Some(output) {
        return;
    }
    let Some(look) = Look::chosen(events, beside_desk) else {
        return;
    };
    // Beside a desk the session stays unlocked while the phone is dark, and
    // the shell shows the lock screen's clock without the lock.
    if !beside_desk {
        let locked = events
            .authentication
            .as_ref()
            .is_some_and(|authentication| authentication.lock_automatically());
        if !locked {
            // The always-on picture is the lock screen's; without one the
            // output turns off as usual.
            return;
        }
        super::synchronize_authentication_boundary(events);
    }
    events.output_power_requests.remove(&output);
    events.ambient_display.held = Some(Held {
        output,
        deadline: now + FADE_LIMIT,
        ready: None,
    });
    events.ambient_display.entered.insert(output);
    events.ambient_display.look = look;
    events.ambient_display.rate = events
        .ambient_display
        .profile()
        .and_then(|profile| profile.refresh)
        .map(|hz| hz.saturating_mul(1_000));
    send(runtime, look.command());
    fade_backlight(events, true);
    info!(?look, "always-on display: waiting for the shell's picture");
}

/// Lights a dark always-on output for each minute's frame, and turns it off
/// again once the frame is out. True while one is under way.
fn refresh(
    runtime: &mut FlutterRuntime,
    scheduler: &OutputScheduler,
    scanouts: &[Scanout],
    events: &mut RuntimeState,
    now: Instant,
) -> bool {
    let state = &mut events.ambient_display;
    if let Some(mut refresh) = state.refresh {
        let output = refresh.output;
        let Some(scanout) = scanouts.iter().find(|scanout| scanout.output.id == output) else {
            state.refresh = None;
            return false;
        };
        if events.output_power_requests.get(&output) == Some(&true) {
            // Woken meanwhile: the panel leaves its always-on state lit.
            state.refresh = None;
            state.dark.remove(&output);
            state.entered.remove(&output);
            leave(runtime, events);
            info!("always-on display woken during a refresh");
            return false;
        }
        if refresh.shown {
            if !scanout.powered {
                state.refresh_over(now, SystemTime::now(), events.sleep_transition.preparing());
            }
        } else if scanout.powered
            && !scheduler.power_on_pending(output)
            && (!refresh.redraw || state.undrawn == 0 && frames_shown(runtime, scheduler, output))
            || now >= refresh.started + REFRESH_LIMIT
        {
            if now >= refresh.started + REFRESH_LIMIT {
                warn!(
                    undrawn = state.undrawn,
                    "always-on refresh frame did not come in time"
                );
                state.undrawn = 0;
            }
            refresh.shown = true;
            state.refresh = Some(refresh);
            let wall_now = SystemTime::now();
            state.refresh_wall_due = Some(wall_now + next_minute_delay(wall_now));
            events.output_power_requests.insert(output, false);
        }
        return true;
    }

    if state.held.is_some()
        || state.switching.is_some()
        || events.fingerprint.active()
        || events.sleep_transition.preparing()
        || state.refresh_due.is_none_or(|due| now < due)
        || state
            .app_asked
            .is_some_and(|asked| now < asked + APP_ANSWER)
    {
        return false;
    }
    state.refresh_due = None;
    let redraw = std::mem::take(&mut state.redraw_due);
    let Some(output) = state.dark.first().copied() else {
        return false;
    };
    let dark = scanouts
        .iter()
        .any(|scanout| scanout.output.id == output && !scanout.powered);
    if !dark || events.output_power_requests.contains_key(&output) {
        return false;
    }
    state.refresh = Some(Refresh {
        output,
        started: now,
        shown: false,
        redraw,
    });
    events.output_power_requests.insert(output, true);
    true
}

/// Asks the always-on app (denial-ambient-v1) for its picture while the
/// clock shows: at once, then on its interval's grid in wall time,
/// `REFRESH_LAG` after each tick.
fn app_frames(events: &mut RuntimeState, now: Instant) {
    let showing =
        !events.ambient_display.entered.is_empty() && events.ambient_display.look == Look::Clock;
    let interval = events
        .wayland
        .as_ref()
        .filter(|_| showing)
        .and_then(|frontend| frontend.ambient_interval())
        .filter(|interval| !interval.is_zero());
    let state = &mut events.ambient_display;
    let Some(interval) = interval else {
        state.app_due = None;
        state.app_asked = None;
        return;
    };
    if state.app_due.is_some_and(|due| now < due) {
        return;
    }
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(REFRESH_LAG);
    let into = wall.as_nanos() % interval.as_nanos();
    let next = interval.saturating_sub(Duration::from_nanos(into as u64));
    let boot = boot_time();
    let asked = events
        .wayland
        .as_mut()
        .is_some_and(|frontend| frontend.ambient_frame(boot, boot + next));
    let state = &mut events.ambient_display;
    state.app_due = Some(now + next);
    state.app_asked = asked.then_some(now);
}

/// CLOCK_BOOTTIME, which counts suspend: the clock of denial-ambient-v1.
fn boot_time() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: CLOCK_BOOTTIME with a valid out pointer has no other contract.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// Delay until the shell's clock shows the next minute.
fn next_minute_delay(wall_now: SystemTime) -> Duration {
    let into = wall_now
        .duration_since(UNIX_EPOCH)
        .map_or(Duration::ZERO, |since| {
            Duration::from_millis((since.as_millis() % 60_000) as u64)
        });
    (Duration::from_secs(60) - into) + REFRESH_LAG
}

/// The instant the shell's clock shows the next minute.
#[cfg(test)]
fn next_minute(now: Instant) -> Instant {
    now + next_minute_delay(SystemTime::now())
}

/// The lit output whose power-off the always-on display takes over, and
/// whether a desk shares the session with it.
fn power_off_to_hold(scanouts: &[Scanout], events: &mut RuntimeState) -> Option<(OutputId, bool)> {
    // Load the profile once at startup so a panel switch left set by a
    // previous session (such as a restart during AOD) is cleared immediately.
    if events.ambient_display.profile.is_none() {
        sync_capability(events);
    }
    if !events
        .output_power_requests
        .values()
        .any(|&powered| !powered)
    {
        return None;
    }
    let frontend = events.wayland.as_ref()?;
    if !frontend.mobile_shell() {
        return None;
    }
    let beside_desk = frontend.phone_with_desk();
    let output = {
        let name = events.ambient_display.profile()?.output.as_str();
        scanouts
            .iter()
            .find(|scanout| scanout.output.name == name && scanout.powered)?
            .output
            .id
    };
    if events.call_proximity.keeps_dark(output) || events.fingerprint.exclusive_for(output) {
        return None;
    }
    (events.output_power_requests.get(&output) == Some(&false)).then_some((output, beside_desk))
}

/// Asks the shell for the rest of the lock screen once the output is lit
/// again, and keeps touches out of a refresh. Runs after power requests are
/// applied.
pub(super) fn synchronize_wake(
    runtime: &mut FlutterRuntime,
    scanouts: &[Scanout],
    events: &mut RuntimeState,
    now: Instant,
) {
    let state = &mut events.ambient_display;
    let mut woke = false;
    for scanout in scanouts {
        let output = scanout.output.id;
        if !state.entered.contains(&output) || state.refreshing(output) {
            continue;
        }
        if !scanout.powered {
            // Only the clock changes: the fingerprint's mark stays as it is.
            let newly_dark = state.dark.insert(output);
            let returned = state.released == Some(output);
            if returned {
                state.released = None;
            }
            if (newly_dark || returned) && state.look == Look::Clock {
                state.schedule_next_minute(now, SystemTime::now());
            }
        } else if !events.fingerprint.exclusive_for(output) && state.dark.remove(&output) {
            state.entered.remove(&output);
            woke = true;
        }
    }
    if woke {
        leave(runtime, events);
    }
    let refreshing = events.ambient_display.refresh.is_some();
    events.screen_off_touch.set_dark(refreshing);
}

/// Asks the shell for the rest of the lock screen, the panel for its usual
/// state and the backlight for its level.
fn leave(runtime: &mut FlutterRuntime, events: &mut RuntimeState) {
    let state = &mut events.ambient_display;
    state.refresh_due = None;
    state.refresh_wall_due = None;
    state.refresh = None;
    state.redraw_after = false;
    state.redraw_due = false;
    state.undrawn = 0;
    state.app_due = None;
    state.app_asked = None;
    let _ = state.set_switch(false);
    send(runtime, LEAVE);
    fade_backlight(events, false);
}

/// Fades the always-on output's backlight to the picture's code, or back.
fn fade_backlight(events: &mut RuntimeState, dim: bool) {
    let brightness_level = events
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.settings.always_on_brightness());
    let (raw, output, default_level) = {
        let Some(profile) = events.ambient_display.profile() else {
            apply_brightness_capability(events, None);
            return;
        };
        (
            profile.resolve_brightness(brightness_level),
            profile.output.clone(),
            profile.default_brightness_level(),
        )
    };
    apply_brightness_capability(events, default_level);
    let toward = if dim {
        BrightnessFade::Dim {
            raw,
            duration: SHELL_FADE,
        }
    } else {
        BrightnessFade::Restore {
            duration: SHELL_FADE,
        }
    };
    if let Some(controls) = &events.system_controls {
        controls.fade_brightness(output, toward);
    }
}

fn send(runtime: &mut FlutterRuntime, command: u8) {
    if let Err(error) = runtime.send_ambient_display(command) {
        warn!(%error, "could not tell the shell about the always-on display");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_minute_lands_just_after_the_minute() {
        let now = Instant::now();
        let wait = next_minute(now) - now;
        assert!(wait > REFRESH_LAG && wait <= Duration::from_secs(60) + REFRESH_LAG);
    }

    /// A clock on `output` whose refresh for the minute at `wall` has begun.
    fn refreshing_clock(output: OutputId, now: Instant, wall: SystemTime) -> AmbientDisplay {
        AmbientDisplay {
            entered: BTreeSet::from([output]),
            dark: BTreeSet::from([output]),
            refresh_wall_due: Some(wall),
            refresh: Some(Refresh {
                output,
                started: now,
                shown: false,
                redraw: false,
            }),
            ..AmbientDisplay::default()
        }
    }

    #[test]
    fn a_sleep_during_a_refresh_keeps_it_until_the_output_is_off() {
        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let output = OutputId(1);
        let mut state = refreshing_clock(output, now, wall);

        let mut power = std::collections::BTreeMap::from([(output, true)]);
        state.on_sleep_prepare(&mut power);
        assert_eq!(power.get(&output), Some(&false));
        // Still lit, and not woken: the panel keeps its picture.
        assert!(state.refreshing(output));

        // Nothing comes due on the way to sleep.
        state.refresh_over(now, wall, true);
        assert!(!state.refreshing(output));
        assert_eq!(state.refresh_due, None);
        assert!(state.covers(output));

        // Three minutes later, though `Instant` stood still.
        state.on_sleep_resume(now, wall + Duration::from_secs(180));
        assert_eq!(state.refresh_due, Some(now));
    }

    #[test]
    fn a_resume_before_the_output_is_off_repeats_the_cut_refresh() {
        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let output = OutputId(1);
        let mut state = refreshing_clock(output, now, wall);

        state.on_sleep_prepare(&mut std::collections::BTreeMap::new());
        state.on_sleep_resume(now, wall);
        assert!(state.refreshing(output));

        state.refresh_over(now, wall, false);
        assert_eq!(state.refresh_due, Some(now));
    }

    #[test]
    fn a_resume_refreshes_only_a_minute_that_is_over() {
        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let output = OutputId(1);
        let mut state = refreshing_clock(output, now, wall);
        // Its frame came before the sleep did.
        state.refresh.as_mut().unwrap().shown = true;
        state.refresh_wall_due = Some(wall + next_minute_delay(wall));

        let mut power = std::collections::BTreeMap::new();
        state.on_sleep_prepare(&mut power);
        state.refresh_over(now, wall, true);
        state.on_sleep_resume(now, wall + Duration::from_secs(5));
        assert!(state.refresh_due.is_some_and(|due| due > now));

        // Asleep before anyone saw the output go off.
        let mut state = refreshing_clock(output, now, wall);
        state.refresh.as_mut().unwrap().shown = true;
        state.refresh_wall_due = Some(wall + next_minute_delay(wall));
        state.on_sleep_prepare(&mut power);
        state.on_sleep_resume(now, wall + Duration::from_secs(180));
        state.refresh_over(now, wall + Duration::from_secs(180), false);
        assert_eq!(state.refresh_due, Some(now));
    }

    #[test]
    fn a_ready_picture_waits_only_a_moment_to_reach_the_screen() {
        let now = Instant::now();
        let mut held = Held {
            output: OutputId(1),
            deadline: now + FADE_LIMIT,
            ready: None,
        };
        assert_eq!(held.until(), now + FADE_LIMIT);
        held.ready = Some(now + SHOW_LIMIT);
        assert_eq!(held.until(), now + SHOW_LIMIT);

        let state = AmbientDisplay {
            held: Some(held),
            ..AmbientDisplay::default()
        };
        assert_eq!(state.limit_dispatch_timeout(now, FADE_LIMIT), SHOW_LIMIT);
    }

    #[test]
    fn turning_off_tracks_only_power_off_transitions() {
        let now = Instant::now();
        let output = OutputId(1);
        let mut state = AmbientDisplay::default();
        assert!(!state.turning_off(output));

        state.held = Some(Held {
            output,
            deadline: now + FADE_LIMIT,
            ready: None,
        });
        assert!(state.turning_off(output));
        state.held = None;

        state.switching = Some(PendingSwitch {
            output,
            on: false,
            deadline: now + SWITCH_LIMIT,
            done: Arc::new(AtomicBool::new(false)),
        });
        assert!(!state.turning_off(output));

        state.switching = Some(PendingSwitch {
            output,
            on: true,
            deadline: now + SWITCH_LIMIT,
            done: Arc::new(AtomicBool::new(false)),
        });
        assert!(state.turning_off(output));
        state.switching = None;

        state.released = Some(output);
        assert!(state.turning_off(output));
    }

    #[test]
    fn profile_without_brightness_range_is_unsupported_and_uses_fixed_brightness() {
        let profile = Profile::parse(
            br#"{
                "output": "DSI-1",
                "switch": "/sys/module/panel_raydium_rm692h5/parameters/ambient",
                "brightness": 400
            }"#,
        )
        .unwrap();
        assert_eq!(profile.valid_brightness_range(), None);
        assert_eq!(profile.default_brightness_level(), None);
        for level in [None, Some(0.0), Some(0.25), Some(0.5), Some(1.0)] {
            assert_eq!(profile.resolve_brightness(level), 400);
        }
    }

    #[test]
    fn profile_with_valid_brightness_range_resolves_perceptually_and_clamps() {
        // Pudding: stock mi,doze-lbm-dbv-level=35, mi,doze-hbm-dbv-level=412.
        let pudding = Profile::parse(
            br#"{
                "output": "DSI-1",
                "switch": "/sys/module/panel_xiaomi_pudding_p3/parameters/ambient",
                "brightness": 35,
                "brightness_range": [15, 412]
            }"#,
        )
        .unwrap();
        assert_eq!(pudding.valid_brightness_range(), Some((15, 412)));
        let default_level = pudding.default_brightness_level().unwrap();
        assert!(
            default_level > 0.10 && default_level < 0.25,
            "default level {default_level} should sit comfortably above min"
        );
        assert_eq!(pudding.resolve_brightness(None), 35);
        assert_eq!(pudding.resolve_brightness(Some(default_level)), 35);
        assert_eq!(pudding.resolve_brightness(Some(0.0)), 15);
        assert_eq!(pudding.resolve_brightness(Some(1.0)), 412);
        assert_eq!(pudding.resolve_brightness(Some(-0.5)), 15);
        assert_eq!(pudding.resolve_brightness(Some(2.0)), 412);
        assert_eq!(pudding.resolve_brightness(Some(f64::NAN)), 35);
        assert_eq!(pudding.resolve_brightness(Some(f64::INFINITY)), 35);

        // Cube-root perceptual mapping gives finer control at low brightness
        // than linear interpolation (linear midpoint of [15, 412] is 214).
        let mid = pudding.resolve_brightness(Some(0.5));
        assert!(mid > 80 && mid < 160, "perceptual midpoint was {mid}");

        // Monotonic across 0..=100%.
        let mut previous = 0;
        for percent in 0..=100 {
            let raw = pudding.resolve_brightness(Some(f64::from(percent) / 100.0));
            assert!((15..=412).contains(&raw));
            assert!(raw >= previous);
            previous = raw;
        }

        // Aston: 1 Hz normal mode, default 60 in [15, 300].
        let aston = Profile::parse(
            br#"{
                "output": "DSI-1",
                "switch": "/sys/module/panel_oneplus_aston_aa551/parameters/ambient",
                "brightness": 60,
                "brightness_range": [15, 300]
            }"#,
        )
        .unwrap();
        assert_eq!(aston.valid_brightness_range(), Some((15, 300)));
        let aston_default = aston.default_brightness_level().unwrap();
        assert_eq!(aston.resolve_brightness(None), 60);
        assert_eq!(aston.resolve_brightness(Some(aston_default)), 60);
        assert_eq!(aston.resolve_brightness(Some(0.0)), 15);
        assert_eq!(aston.resolve_brightness(Some(1.0)), 300);
    }

    #[test]
    fn profile_with_out_of_range_default_clamps_strictly_within_range() {
        let low = Profile::parse(
            br#"{
                "output": "DSI-1",
                "switch": "/sys/module/panel_example/parameters/ambient",
                "brightness": 5,
                "brightness_range": [15, 412]
            }"#,
        )
        .unwrap();
        assert_eq!(low.default_brightness_level(), Some(0.0));
        assert_eq!(low.resolve_brightness(None), 15);

        let high = Profile::parse(
            br#"{
                "output": "DSI-1",
                "switch": "/sys/module/panel_example/parameters/ambient",
                "brightness": 900,
                "brightness_range": [15, 412]
            }"#,
        )
        .unwrap();
        assert_eq!(high.default_brightness_level(), Some(1.0));
        assert_eq!(high.resolve_brightness(None), 412);
    }

    #[test]
    fn invalid_brightness_range_is_treated_as_unsupported() {
        for range in ["[100, 100]", "[412, 15]", "[0, 0]"] {
            let json = format!(
                r#"{{
                    "output": "DSI-1",
                    "switch": "/sys/module/panel_example/parameters/ambient",
                    "brightness": 60,
                    "brightness_range": {range}
                }}"#
            );
            let profile = Profile::parse(json.as_bytes()).unwrap();
            assert_eq!(profile.valid_brightness_range(), None, "{range}");
            assert_eq!(profile.default_brightness_level(), None, "{range}");
            assert_eq!(profile.resolve_brightness(Some(0.0)), 60, "{range}");
            assert_eq!(profile.resolve_brightness(Some(1.0)), 60, "{range}");
        }
    }

    #[test]
    fn profile_rejects_unknown_fields_and_keeps_legacy_optional_fields() {
        let legacy = Profile::parse(
            br#"{
                "output": "DSI-1",
                "switch": "/sys/module/panel_example/parameters/ambient",
                "brightness": 400,
                "refresh": 60,
                "settle_ms": 1000
            }"#,
        )
        .unwrap();
        assert_eq!(legacy.brightness, 400);
        assert_eq!(legacy.refresh, Some(60));
        assert_eq!(legacy.valid_brightness_range(), None);

        assert!(
            Profile::parse(
                br#"{
                    "output": "DSI-1",
                    "switch": "/sys/module/panel_example/parameters/ambient",
                    "brightness": 400,
                    "unexpected": true
                }"#,
            )
            .is_err()
        );
    }
}
