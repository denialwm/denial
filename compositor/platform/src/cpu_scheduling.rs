//! CPU scheduling policy for the compositor's latency-critical threads.
//!
//! Denial uses Linux's lowest `SCHED_RR` priority for its compositor, Volition
//! submission, Flutter display, and raster threads. This prevents ordinary
//! application load from starving presentation without outranking audio and
//! other deliberately higher-priority realtime work.
//!
//! Realtime is enabled only when `RLIMIT_RTTIME` can retain an infinite hard
//! limit. A finite soft limit still detects a runaway and drops the elevated
//! policy, but no scheduling fault may let the kernel kill the graphical
//! session. Hosts without a safe realtime envelope use a negative nice value
//! through RTKit instead. All other Denial threads are explicitly normalized,
//! and launched applications never inherit either policy.

#[path = "cpu_scheduling/capacity.rs"]
mod capacity;
#[path = "cpu_scheduling/game.rs"]
mod game;
#[path = "cpu_scheduling/gpu_floor.rs"]
mod gpu_floor;
#[path = "cpu_scheduling/hints.rs"]
mod hints;
#[path = "cpu_scheduling/placement.rs"]
mod placement;

pub use denial_frame_demand::Clamp;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use denial_flutter_engine::sys;
use tracing::{debug, info, warn};
use zbus::blocking::{Connection, Proxy};

const RTKIT_SERVICE: &str = "org.freedesktop.RealtimeKit1";
const RTKIT_OBJECT: &str = "/org/freedesktop/RealtimeKit1";
const RTKIT_INTERFACE: &str = "org.freedesktop.RealtimeKit1";
const DEFAULT_RT_TIME_SOFT_US: libc::rlim_t = 200_000;
const PREFERRED_NICE_LEVEL: libc::c_int = -10;
const MAX_REGISTERED_PRIORITY_THREADS: usize = 8;
/// Cooldown after a `SIGXCPU` realtime overrun before `denial-priority-guard`
/// re-arms `RLIMIT_RTTIME` and re-promotes registered threads to `SCHED_RR`.
const RT_RECOVERY_COOLDOWN: Duration = Duration::from_secs(15);
/// Maximum `SCHED_RR` recoveries per session. Exceeding this cap keeps
/// registered threads on `HIGH_PRIORITY_NICE` for the remainder of the session.
const MAX_RT_RECOVERIES: u32 = 3;
/// How long the UI floor outlasts the last wanted frame, so content that
/// updates at a steady pace below the refresh rate keeps it between frames.
const UI_FLOOR_HOLD: Duration = Duration::from_millis(250);
/// Adaptive scan intervals for `denial-priority-guard`. Clean scans step up to
/// 60 s steady state; any corrected drift, unsettled thread, or output wake
/// resets back to 2 s.
const PRIORITY_GUARD_INTERVALS: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];
/// Libraries name, place and lower a worker right after creating it, so the
/// guard checks a thread until it is this old and never again after.
const THREAD_SETTLE_AGE: Duration = Duration::from_secs(1);

struct OutputsVisibilityState {
    visible: bool,
    wake_epoch: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PriorityGuardBackoff {
    step: usize,
}

impl PriorityGuardBackoff {
    const fn new() -> Self {
        Self { step: 0 }
    }

    const fn interval(self) -> Duration {
        PRIORITY_GUARD_INTERVALS[self.step]
    }

    fn reset(&mut self) {
        self.step = 0;
    }

    fn record_scan(&mut self, drift_detected: bool) {
        if drift_detected {
            self.step = 0;
        } else if self.step + 1 < PRIORITY_GUARD_INTERVALS.len() {
            self.step += 1;
        }
    }
}

static INITIALIZE: Once = Once::new();

static PRIORITY_GUARD_START: Once = Once::new();
/// Whether any output is powered. The guard sleeps while none is, and checks
/// the threads created meanwhile once one is powered on again.
static OUTPUTS_VISIBLE: (Mutex<OutputsVisibilityState>, Condvar) = (
    Mutex::new(OutputsVisibilityState {
        visible: true,
        wake_epoch: 0,
    }),
    Condvar::new(),
);
/// Live threads the guard checked once they were settled.
static SETTLED_THREADS: Mutex<BTreeSet<libc::pid_t>> = Mutex::new(BTreeSet::new());
static RTKIT: OnceLock<RtKitClient> = OnceLock::new();
static SCHEDULING_ENABLED: AtomicBool = AtomicBool::new(false);
static RT_PRIORITY: AtomicI32 = AtomicI32::new(0);
static SAVED_RT_PRIORITY: AtomicI32 = AtomicI32::new(0);
static HIGH_PRIORITY_NICE: AtomicI32 = AtomicI32::new(0);
static RT_LIMIT_ARMED: AtomicBool = AtomicBool::new(false);
static RT_BUDGET_EXCEEDED: AtomicBool = AtomicBool::new(false);
static RT_OVERRUN_EVENTS: AtomicU32 = AtomicU32::new(0);
static PRIORITY_THREAD_IDS: [AtomicI32; MAX_REGISTERED_PRIORITY_THREADS] =
    [const { AtomicI32::new(0) }; MAX_REGISTERED_PRIORITY_THREADS];
static PRIORITY_THREAD_ROLES: [AtomicU8; MAX_REGISTERED_PRIORITY_THREADS] =
    [const { AtomicU8::new(PriorityRole::Unknown as u8) }; MAX_REGISTERED_PRIORITY_THREADS];
static UI_FLOOR_RAISED: AtomicBool = AtomicBool::new(true);

pub fn initialize_placement() -> Option<String> {
    placement::initialize()
}

#[cfg(feature = "xwayland")]
pub fn with_application_affinity<T>(launch: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    placement::with_application_affinity(launch)
}

thread_local! {
    static CURRENT_PRIORITY_REGISTRATION: RefCell<Option<ThreadRegistration>> =
        const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PromotionSource {
    DirectRealtime,
    DirectHighPriority,
    RtKitHighPriority,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum PriorityRole {
    Unknown = 0,
    Compositor = 1,
    FlutterDisplay = 2,
    FlutterRaster = 3,
    Volition = 4,
}

impl PriorityRole {
    const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Compositor => "compositor",
            Self::FlutterDisplay => "flutter-display",
            Self::FlutterRaster => "flutter-raster",
            Self::Volition => "volition",
        }
    }

    /// Threads that request DENIAL_UI_CPU_MIN.
    const fn has_ui_floor(self) -> bool {
        matches!(
            self,
            Self::Compositor | Self::FlutterDisplay | Self::FlutterRaster
        )
    }

    const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Compositor,
            2 => Self::FlutterDisplay,
            3 => Self::FlutterRaster,
            4 => Self::Volition,
            _ => Self::Unknown,
        }
    }
}

impl PromotionSource {
    const fn label(self) -> &'static str {
        match self {
            Self::DirectRealtime | Self::DirectHighPriority => "direct",
            Self::RtKitHighPriority => "rtkit",
        }
    }

    const fn policy(self) -> &'static str {
        match self {
            Self::DirectRealtime => "SCHED_RR",
            Self::DirectHighPriority | Self::RtKitHighPriority => "SCHED_OTHER",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Promotion {
    source: PromotionSource,
    scheduler_value: libc::c_int,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RealtimeLimit {
    soft: libc::rlim_t,
    hard: libc::rlim_t,
}

struct RtKitClient {
    connection: Connection,
}

impl RtKitClient {
    fn connect() -> zbus::Result<Self> {
        Ok(Self {
            connection: crate::bus::blocking_system()?,
        })
    }

    fn minimum_nice_level(&self) -> zbus::Result<libc::c_int> {
        let proxy = Proxy::new(
            &self.connection,
            RTKIT_SERVICE,
            RTKIT_OBJECT,
            RTKIT_INTERFACE,
        )?;
        proxy.get_property("MinNiceLevel")
    }

    fn make_thread_high_priority(
        &self,
        tid: libc::pid_t,
        nice_level: libc::c_int,
    ) -> zbus::Result<()> {
        let proxy = Proxy::new(
            &self.connection,
            RTKIT_SERVICE,
            RTKIT_OBJECT,
            RTKIT_INTERFACE,
        )?;
        proxy.call(
            "MakeThreadHighPriority",
            &(u64::try_from(tid).unwrap_or_default(), nice_level),
        )
    }
}

struct ThreadRegistration {
    slot: usize,
    tid: libc::pid_t,
}

impl Drop for ThreadRegistration {
    fn drop(&mut self) {
        if PRIORITY_THREAD_IDS[self.slot]
            .compare_exchange(self.tid, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            PRIORITY_THREAD_ROLES[self.slot].store(PriorityRole::Unknown as u8, Ordering::Release);
        }
    }
}

/// Prepares Denial's process-wide scheduling policy. Calling this more than
/// once is harmless.
///
/// This intentionally runs while the compositor thread is still ordinary:
/// RTKit, graphics drivers, Flutter, and Denial's persistent workers must be
/// allowed to create their helper threads before the compositor is elevated.
pub fn initialize() {
    INITIALIZE.call_once(|| {
        initialize_once();
        hints::start();
    });
}

/// Keyboard focus moved to the Wayland client with this PID, or to no client.
pub fn focus_changed(pid: Option<libc::pid_t>) {
    hints::focus_changed(pid);
}

/// The focused fullscreen window, `key`, is a game from now on: Denial
/// floors the threads of process `pid` itself, or, with `None`, the threads
/// its client hands over (`game_thread`), whose floors `game_floors` gives.
pub fn game_started(key: u64, pid: Option<libc::pid_t>) {
    hints::game_started(key, pid);
}

/// The game `key` ended: its window lost focus or left fullscreen.
pub fn game_stopped(key: u64) {
    hints::game_stopped(key);
}

/// The client of game `key` handed over a cycle counter of its thread
/// `tid`, or, with `None`, took the thread back.
pub fn game_thread(key: u64, tid: u32, counter: Option<std::os::fd::OwnedFd>) {
    hints::game_thread(key, tid, counter);
}

/// Game `key` showed a frame at `at`, on an output that refreshes every
/// `refresh`, for content that names its frame `rate` period or none.
pub fn game_frame(
    key: u64,
    at: std::time::Instant,
    refresh: std::time::Duration,
    rate: Option<std::time::Duration>,
) {
    hints::game_frame(key, at, refresh, rate);
}

/// The clamps of game `key`'s handed-over threads that changed since the
/// last call; a released thread has floor 0 and ceiling 1024.
pub fn game_floors(key: u64) -> Option<Vec<Clamp>> {
    hints::game_floors(key)
}

/// The game the CPU hints floor now: its key from `game_started`, the
/// process Denial floors itself (none when its client hands its threads
/// over), and the clamp each of its threads has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameReport {
    pub key: u64,
    pub pid: Option<libc::pid_t>,
    pub clamps: Vec<Clamp>,
}

/// The game the CPU hints floor now, or none. Asks the hint worker and waits
/// up to `timeout`: call it off the frame loop, on a request.
pub fn game_report(timeout: std::time::Duration) -> Option<GameReport> {
    hints::game_report(timeout)
}

/// Whether the focused window is fullscreen content paced to a frame rate it
/// named, whose frames have a floor of their own: input then raises neither
/// its threads' floor nor the GPU's.
pub fn paced_content(paced: bool) {
    hints::paced_content(paced);
}

/// The utilization floor the semantic hints give the focused application's
/// frame threads now, for a client that passes it on to the process that
/// makes its content. None when the CPU hints are off.
pub fn focused_floor() -> Option<u32> {
    hints::focused_floor()
}

/// The user produced an input event.
pub fn note_interaction() {
    hints::note_interaction();
}

/// Some output was powered on, or every output was powered off.
pub fn outputs_visible(visible: bool) {
    let (state, changed) = &OUTPUTS_VISIBLE;
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    let woke = visible && !guard.visible;
    guard.visible = visible;
    if woke {
        guard.wake_epoch = guard.wake_epoch.wrapping_add(1);
    }
    drop(guard);
    changed.notify_all();
}

/// What moves the shell's own surfaces, as it reports on `denial/animation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ShellMotion {
    Still = 0,
    Animated = 1,
    /// A pointer that is down drags them.
    Dragged = 2,
}

impl ShellMotion {
    pub fn from_wire(message: &[u8]) -> Self {
        match message.first() {
            Some(1) => Self::Animated,
            Some(2) => Self::Dragged,
            _ => Self::Still,
        }
    }
}

/// The shell started moving, stopped, or moves for another reason.
pub fn note_shell_motion(motion: ShellMotion) {
    hints::note_shell_motion(motion);
}

/// Requests DENIAL_UI_CPU_MIN for the realtime frame threads only while the
/// compositor produces frames. A floor acts whenever its thread runs, so each
/// wake of an idle compositor, for a service or a timer, would otherwise raise
/// its CPU cluster's clock and memory-bandwidth votes and drop them again a
/// moment later.
pub struct UiFloor {
    enabled: bool,
    hold_until: Option<Instant>,
}

impl UiFloor {
    /// Frame threads start with the floor; an idle compositor lowers it once
    /// the hold expires.
    pub fn new(now: Instant) -> Self {
        let enabled = capacity::configured().is_some_and(|minimum| minimum > 0);
        if enabled {
            info!(
                hold_ms = UI_FLOOR_HOLD.as_millis() as u64,
                "the UI CPU floor follows frame activity"
            );
        }
        Self::with_state(enabled, now)
    }

    fn with_state(enabled: bool, now: Instant) -> Self {
        Self {
            enabled,
            hold_until: enabled.then(|| hold_deadline(now)),
        }
    }

    /// Called once per event-loop iteration, with whether any output wants
    /// frames.
    pub fn update(&mut self, frames_wanted: bool, now: Instant) {
        if let Some(raised) = self.transition(frames_wanted, now) {
            set_ui_floor(raised);
        }
    }

    fn transition(&mut self, frames_wanted: bool, now: Instant) -> Option<bool> {
        if !self.enabled {
            return None;
        }
        if frames_wanted {
            return self
                .hold_until
                .replace(hold_deadline(now))
                .is_none()
                .then_some(true);
        }
        if self.hold_until.is_some_and(|until| now >= until) {
            self.hold_until = None;
            return Some(false);
        }
        None
    }

    /// A raised floor wakes the loop when its hold expires, so it never
    /// outlives the frames into a long idle period.
    pub fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        self.hold_until.map_or(timeout, |until| {
            timeout.min(until.saturating_duration_since(now))
        })
    }
}

fn hold_deadline(now: Instant) -> Instant {
    now.checked_add(UI_FLOOR_HOLD).unwrap_or(now)
}

fn set_ui_floor(raised: bool) {
    let Some(minimum) = capacity::configured() else {
        return;
    };
    UI_FLOOR_RAISED.store(raised, Ordering::Release);
    let minimum = if raised { minimum } else { 0 };
    for (thread, role) in PRIORITY_THREAD_IDS.iter().zip(&PRIORITY_THREAD_ROLES) {
        let tid = thread.load(Ordering::Acquire);
        if tid <= 0
            || !PriorityRole::from_code(role.load(Ordering::Acquire)).has_ui_floor()
            || !scheduler_policy(tid).is_ok_and(is_realtime_policy)
        {
            continue;
        }
        if let Err(error) = capacity::request_minimum(tid, minimum) {
            debug!(tid, minimum, %error, "could not update the UI CPU capacity request");
        }
    }
}

fn initialize_once() {
    clear_ambient_capabilities();
    lift_inherited_deprioritization();

    if std::env::var("DENIAL_NO_RT")
        .ok()
        .as_deref()
        .is_some_and(flag_value_enabled)
    {
        info!("realtime CPU scheduling disabled by DENIAL_NO_RT");
        if placement::enabled() {
            start_priority_guard();
        }
        return;
    }
    SCHEDULING_ENABLED.store(true, Ordering::Release);
    HIGH_PRIORITY_NICE.store(PREFERRED_NICE_LEVEL, Ordering::Release);

    // Own the policy from a known ordinary baseline. A service manager or
    // host tuning daemon may have elevated the process before Denial starts;
    // retaining that value here would leak it into every driver and D-Bus
    // helper created during bootstrap.
    if let Err(error) = normalize_current_thread() {
        warn!(
            %error,
            "could not normalize inherited CPU scheduling before compositor startup"
        );
    }

    // Connect before elevating anything. zbus owns ordinary helper threads,
    // and background workers must not begin life as realtime tasks.
    match RtKitClient::connect() {
        Ok(client) => {
            match client.minimum_nice_level() {
                Ok(minimum) if minimum < 0 => {
                    // RTKit's minimum is the most negative value it permits.
                    // Stay at the preferred value unless the host is stricter.
                    HIGH_PRIORITY_NICE.store(PREFERRED_NICE_LEVEL.max(minimum), Ordering::Release);
                }
                Ok(minimum) => {
                    debug!(minimum, "rtkit reported no useful high-priority nice level");
                    HIGH_PRIORITY_NICE.store(0, Ordering::Release);
                }
                Err(error) => debug!(%error, "could not read rtkit minimum nice level"),
            }
            let _ = RTKIT.set(client);
        }
        Err(error) => {
            debug!(
                %error,
                "rtkit is unavailable; trying direct CPU-priority grants"
            );
        }
    }
    start_priority_guard();

    let current_limit = match current_rt_time_limit() {
        Ok(limit) => limit,
        Err(error) => {
            warn!(
                %error,
                "could not inspect RLIMIT_RTTIME; realtime disabled, high-priority fallback remains available"
            );
            return;
        }
    };
    let Some(limit) = safe_realtime_limit(current_limit) else {
        info!(
            rt_soft_limit_us = current_limit.rlim_cur,
            rt_hard_limit_us = current_limit.rlim_max,
            "realtime CPU scheduling is not safely containable; using high-priority normal scheduling"
        );
        return;
    };
    if let Err(error) = set_rt_time_limit(limit) {
        warn!(
            %error,
            "could not arm non-fatal RLIMIT_RTTIME guard; using high-priority normal scheduling"
        );
        return;
    }
    RT_LIMIT_ARMED.store(true, Ordering::Release);
    if let Err(error) = install_sigxcpu_handler() {
        let _ = restore_rt_time_soft_limit();
        RT_LIMIT_ARMED.store(false, Ordering::Release);
        warn!(
            %error,
            "could not install realtime overrun guard; using high-priority normal scheduling"
        );
        return;
    }

    // Linux reports 1 as the minimum SCHED_RR priority. Keep it dynamic for
    // correctness on any future supported architecture.
    // SAFETY: sched_get_priority_min has no pointer arguments or side effects.
    let priority = unsafe { libc::sched_get_priority_min(libc::SCHED_RR) };
    if priority <= 0 {
        warn!(
            priority,
            "kernel reported no usable SCHED_RR priority; using high-priority normal scheduling"
        );
        return;
    }
    RT_PRIORITY.store(priority, Ordering::Release);
    SAVED_RT_PRIORITY.store(priority, Ordering::Release);
    info!(
        priority,
        rt_soft_limit_us = limit.soft,
        rt_hard_limit = "infinity",
        "armed non-fatal realtime CPU scheduling"
    );
}

/// A session launcher may start Denial at a positive nice value or in the idle
/// I/O class: CachyOS's ananicy-cpp gives SDDM's session helper nice 16 and
/// idle I/O, and the session inherits both. Every Denial thread that is not
/// elevated, the GPU driver's submission threads among them, would then lose
/// the CPU to ordinary programs. Bring the threads that exist now to the
/// ordinary baseline; threads started later inherit it.
fn lift_inherited_deprioritization() {
    let Ok(tasks) = fs::read_dir("/proc/self/task") else {
        return;
    };
    let mut inherited_nice = None;
    let mut nice_failures = 0_u32;
    let mut idle_io = false;
    let mut io_failures = 0_u32;
    for tid in tasks
        .flatten()
        .filter_map(|task| task.file_name().to_str()?.parse::<libc::pid_t>().ok())
    {
        if let Ok(nice) = nice_for_tid(tid)
            && nice > 0
        {
            inherited_nice.get_or_insert(nice);
            nice_failures += u32::from(set_nice(tid, 0).is_err());
        }
        if io_priority_class(tid) == Some(IOPRIO_CLASS_IDLE) {
            idle_io = true;
            io_failures += u32::from(set_io_priority(tid, 0).is_err());
        }
    }
    if inherited_nice.is_some() || idle_io {
        let lifted = nice_failures == 0 && io_failures == 0;
        if lifted {
            info!(
                inherited_nice,
                idle_io, "lifted inherited low CPU and I/O priority to the ordinary baseline"
            );
        } else {
            warn!(
                inherited_nice,
                idle_io,
                nice_failures,
                io_failures,
                "could not lift inherited low CPU or I/O priority; RLIMIT_NICE may forbid it"
            );
        }
    }
}

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_SHIFT: libc::c_int = 13;
const IOPRIO_CLASS_IDLE: libc::c_int = 3;

fn io_priority_class(tid: libc::pid_t) -> Option<libc::c_int> {
    // SAFETY: ioprio_get receives integral selectors and reads only the
    // selected task's I/O priority.
    let priority = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, tid) };
    (priority >= 0).then_some(priority as libc::c_int >> IOPRIO_CLASS_SHIFT)
}

/// Zero is IOPRIO_CLASS_NONE: the task's I/O priority follows its nice value.
fn set_io_priority(tid: libc::pid_t, priority: libc::c_int) -> io::Result<()> {
    // SAFETY: ioprio_set receives integral selectors and touches only the
    // selected task's I/O priority.
    if unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, tid, priority) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn start_priority_guard() {
    PRIORITY_GUARD_START.call_once(|| {
        let spawn = std::thread::Builder::new()
            .name("denial-priority-guard".into())
            .spawn(|| {
                normalize_current_worker("priority-guard");
                let mut backoff = PriorityGuardBackoff::new();
                let mut rt_recovery = RtRecoveryState::new();
                let mut observed_epoch = {
                    let (state, _) = &OUTPUTS_VISIBLE;
                    state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .wake_epoch
                };
                loop {
                    let (state, changed) = &OUTPUTS_VISIBLE;
                    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut deadline = Instant::now() + backoff.interval();
                    if let Some(recover_at) = rt_recovery.recover_at() {
                        deadline = deadline.min(recover_at);
                    }
                    loop {
                        if !guard.visible {
                            guard = changed
                                .wait_while(guard, |state| !state.visible)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                        if guard.wake_epoch != observed_epoch {
                            observed_epoch = guard.wake_epoch;
                            backoff.reset();
                            break;
                        }
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let (next_guard, wait_result) = changed
                            .wait_timeout(guard, remaining)
                            .unwrap_or_else(PoisonError::into_inner);
                        guard = next_guard;
                        if wait_result.timed_out() && guard.visible {
                            if guard.wake_epoch != observed_epoch {
                                observed_epoch = guard.wake_epoch;
                                backoff.reset();
                            }
                            break;
                        }
                    }
                    drop(guard);
                    let overrun_seen = rt_recovery.poll(Instant::now());
                    if overrun_seen {
                        backoff.reset();
                    }
                    let drift_detected = contain_unregistered_priority_threads_inner();
                    backoff.record_scan(drift_detected || overrun_seen);
                }
            });
        if let Err(error) = spawn {
            warn!(%error, "could not start the CPU-priority inheritance guard");
        }
    });
}

/// Elevates the compositor event-loop thread after startup workers and native
/// libraries have initialized.
pub fn promote_compositor_thread() {
    promote_and_log(PriorityRole::Compositor);
}

/// Elevates a Volition atomic-commit lane. It normally sleeps in the kernel and
/// only runs long enough to advance the next already-rendered scanout at the
/// preceding commit's hardware-completion boundary.
pub fn promote_volition_thread() {
    promote_and_log(PriorityRole::Volition);
}

fn promote_and_log(role: PriorityRole) {
    placement::current(false);
    if !SCHEDULING_ENABLED.load(Ordering::Acquire) {
        return;
    }
    match promote_current_thread(role) {
        Ok(promotion) => info!(
            thread = role.label(),
            tid = current_tid(),
            policy = promotion.source.policy(),
            scheduler_value = promotion.scheduler_value,
            source = promotion.source.label(),
            "elevated latency-critical CPU scheduling"
        ),
        Err(error) => warn!(
            thread = role.label(),
            tid = current_tid(),
            %error,
            "could not elevate a latency-critical thread"
        ),
    }
    // Apply at thread creation, including replacement Flutter engines after
    // output changes. A startup PID scan cannot follow that lifecycle. Only a
    // realtime thread follows an idle compositor's lowered floor; the hint
    // worker owns the floors of ordinary-policy frame threads.
    if role.has_ui_floor() {
        let raised = UI_FLOOR_RAISED.load(Ordering::Acquire)
            || !scheduler_policy(0).is_ok_and(is_realtime_policy);
        match capacity::apply_configured(raised) {
            Ok(Some(minimum)) => info!(
                thread = role.label(),
                tid = current_tid(),
                minimum,
                "applied UI CPU capacity request"
            ),
            Ok(None) => {}
            Err(error) => {
                warn!(thread = role.label(), %error, "could not apply UI CPU capacity request")
            }
        }
    }
}

/// Flutter calls this on each engine-managed thread after assigning its role.
/// Display and raster work participates in presentation latency; background
/// and normal engine workers explicitly discard any policy inherited from
/// their creator.
pub unsafe extern "C" fn set_flutter_thread_priority(priority: sys::FlutterThreadPriority) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(role) = flutter_realtime_role(priority) else {
            if matches!(
                priority,
                sys::FlutterThreadPriority_kBackground | sys::FlutterThreadPriority_kNormal
            ) {
                normalize_current_worker("flutter-worker");
            } else {
                debug!(
                    unknown = priority,
                    "ignored unknown Flutter thread priority"
                );
            }
            return;
        };
        promote_and_log(role);
    }));
    if result.is_err() {
        // Never unwind through Flutter's C ABI.
        warn!("panic while setting Flutter thread priority");
    }
}

/// Drops inherited compositor priority before an ordinary worker begins any
/// native or blocking work.
pub fn normalize_current_worker(role: &'static str) {
    // These are explicitly owned service/housekeeping lanes. Flutter's IO and
    // generic workers retain the big default because their work can feed frames.
    placement::current(matches!(
        role,
        "priority-guard"
            | "portal-ipc"
            | "output-control"
            | "control-client"
            | "authentication"
            | "audio"
            | "brightness"
            | "session power"
            | "notifications"
            | "orientation"
            | "sensors"
            | "placement-io"
            | "screenshot-writer"
            | "xembed tray"
            | "child-reaper"
            | "clipboard-dnd"
            | "cpu-hints"
    ));
    if let Err(error) = normalize_current_thread() {
        warn!(
            thread = role,
            tid = current_tid(),
            %error,
            "could not restore ordinary worker CPU scheduling"
        );
    }
}

fn normalize_current_thread() -> io::Result<()> {
    let policy = scheduler_policy(0)?;
    if is_realtime_policy(policy) {
        // Linux lets an unprivileged owner lower realtime policy but not clear
        // an inherited RESET_ON_FORK flag.
        set_scheduler(0, normal_policy_preserving_reset(policy), 0)?;
    }
    if current_nice()? < 0 {
        set_nice(0, 0)?;
    }
    release_current_registration();
    Ok(())
}

/// Demotes any elevated helper thread that was created outside Denial's
/// registered compositor/Flutter thread set. This is a defense for native
/// libraries whose internal pthreads inherit Linux scheduling attributes.
pub fn contain_unregistered_priority_threads() {
    let _ = contain_unregistered_priority_threads_inner();
}

/// Scans unsettled process threads and returns true when priority drift was
/// detected or when any newly created thread has not yet reached
/// [`THREAD_SETTLE_AGE`].
fn contain_unregistered_priority_threads_inner() -> bool {
    let Ok(tasks) = fs::read_dir("/proc/self/task") else {
        return false;
    };
    let present = tasks
        .flatten()
        .filter_map(|task| task.file_name().to_str()?.parse::<libc::pid_t>().ok())
        .collect::<BTreeSet<_>>();
    let mut settled = SETTLED_THREADS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    settled.retain(|tid| present.contains(tid));
    let due = present.difference(&settled).copied().collect::<Vec<_>>();
    // Read the ages before the checks, so a thread counts as settled only if
    // it already was when it was checked.
    let mut newly_settled = 0usize;
    for &tid in &due {
        if thread_age(tid).is_some_and(|age| age >= THREAD_SETTLE_AGE) {
            settled.insert(tid);
            newly_settled += 1;
        }
    }
    drop(settled);
    placement::reconcile(&due);
    let mut drift_detected = newly_settled < due.len();
    if SCHEDULING_ENABLED.load(Ordering::Acquire) {
        for tid in due {
            if contain_thread_priority(tid) {
                drift_detected = true;
            }
        }
    }
    drift_detected
}

fn thread_age(tid: libc::pid_t) -> Option<Duration> {
    let stat = fs::read_to_string(format!("/proc/self/task/{tid}/stat")).ok()?;
    // Field 22, start time in clock ticks since boot, counted after the
    // parenthesized name, which may itself contain spaces.
    let started: u64 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    // SAFETY: sysconf has no pointer arguments.
    let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: now is a valid timespec for the kernel to fill.
    if ticks == 0 || unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 {
        return None;
    }
    let now = Duration::new(now.tv_sec as u64, now.tv_nsec as u32);
    Some(now.saturating_sub(Duration::from_secs_f64(started as f64 / ticks as f64)))
}

fn contain_thread_priority(tid: libc::pid_t) -> bool {
    if is_registered_priority_thread(tid) {
        return false;
    }
    let policy = scheduler_policy(tid).ok();
    let realtime = policy.is_some_and(is_realtime_policy);
    let elevated_nice = nice_for_tid(tid).is_ok_and(|nice| nice < 0);
    if !realtime && !elevated_nice {
        return false;
    }
    let scheduler_demoted = !realtime
        || set_scheduler(
            tid,
            normal_policy_preserving_reset(policy.unwrap_or(libc::SCHED_OTHER)),
            0,
        )
        .is_ok();
    let nice_demoted = !elevated_nice || set_nice(tid, 0).is_ok();
    if scheduler_demoted && nice_demoted {
        warn!(
            tid,
            realtime,
            elevated_nice,
            "removed inherited CPU priority from an unregistered helper thread"
        );
    } else {
        warn!(
            tid,
            realtime,
            elevated_nice,
            "could not remove inherited CPU priority from an unregistered helper thread"
        );
    }
    true
}

fn is_registered_priority_thread(tid: libc::pid_t) -> bool {
    PRIORITY_THREAD_IDS
        .iter()
        .any(|slot| slot.load(Ordering::Acquire) == tid)
}

fn is_realtime_policy(policy: libc::c_int) -> bool {
    matches!(
        policy & !libc::SCHED_RESET_ON_FORK,
        libc::SCHED_RR | libc::SCHED_FIFO
    )
}

fn normal_policy_preserving_reset(policy: libc::c_int) -> libc::c_int {
    libc::SCHED_OTHER | (policy & libc::SCHED_RESET_ON_FORK)
}

fn flutter_realtime_role(priority: sys::FlutterThreadPriority) -> Option<PriorityRole> {
    match priority {
        sys::FlutterThreadPriority_kDisplay => Some(PriorityRole::FlutterDisplay),
        sys::FlutterThreadPriority_kRaster => Some(PriorityRole::FlutterRaster),
        sys::FlutterThreadPriority_kBackground | sys::FlutterThreadPriority_kNormal => None,
        _ => None,
    }
}

/// Restores a post-fork application child to ordinary scheduling before exec.
///
/// `SCHED_RESET_ON_FORK` already performs this in the kernel. This explicit
/// check is defense in depth and also covers the normal-scheduler fallback
/// when deniald itself inherited a negative nice level.
pub fn reset_application_scheduling() -> io::Result<()> {
    placement::restore_application()?;
    set_scheduler(0, libc::SCHED_OTHER, 0)?;
    let policy = scheduler_policy(0)?;
    if policy & !libc::SCHED_RESET_ON_FORK != libc::SCHED_OTHER {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }

    let nice = current_nice()?;
    if nice < 0 {
        // SAFETY: this lowers the child from an elevated negative nice value
        // to the ordinary value zero and touches no shared post-fork state.
        if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if current_nice()? < 0 {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    if RT_LIMIT_ARMED.load(Ordering::Acquire) {
        restore_rt_time_soft_limit()?;
    }
    Ok(())
}

fn promote_current_thread(role: PriorityRole) -> Result<Promotion, String> {
    let tid = register_current_thread(role)?;

    let realtime_error = if !RT_BUDGET_EXCEEDED.load(Ordering::Acquire) {
        let priority = RT_PRIORITY.load(Ordering::Acquire);
        if priority > 0 {
            match set_scheduler(tid, libc::SCHED_RR | libc::SCHED_RESET_ON_FORK, priority) {
                Ok(())
                    if !RT_BUDGET_EXCEEDED.load(Ordering::Acquire)
                        && scheduler_policy(tid).is_ok_and(is_realtime_policy) =>
                {
                    return Ok(Promotion {
                        source: PromotionSource::DirectRealtime,
                        scheduler_value: priority,
                    });
                }
                Ok(()) => {
                    let _ = set_scheduler(tid, libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK, 0);
                    Some("the realtime overrun guard raced with promotion".to_owned())
                }
                Err(error) => Some(error.to_string()),
            }
        } else {
            Some("safe realtime scheduling is unavailable".to_owned())
        }
    } else {
        Some("the process realtime budget was already exceeded".to_owned())
    };

    match promote_current_thread_high_priority(tid) {
        Ok(promotion) => Ok(promotion),
        Err(high_priority_error) => {
            release_current_registration();
            Err(format!(
                "realtime grant failed ({}); high-priority fallback failed ({high_priority_error})",
                realtime_error.as_deref().unwrap_or("unknown error")
            ))
        }
    }
}

fn promote_current_thread_high_priority(tid: libc::pid_t) -> Result<Promotion, String> {
    let nice_level = HIGH_PRIORITY_NICE.load(Ordering::Acquire);
    if nice_level >= 0 {
        return Err("no useful high-priority nice level is available".to_owned());
    }

    let direct_error = match set_nice(tid, nice_level) {
        Ok(()) if nice_for_tid(tid).is_ok_and(|nice| nice <= nice_level) => {
            return Ok(Promotion {
                source: PromotionSource::DirectHighPriority,
                scheduler_value: nice_level,
            });
        }
        Ok(()) => "kernel did not apply the requested nice level".to_owned(),
        Err(error) => error.to_string(),
    };
    let rtkit_error = match RTKIT.get() {
        Some(rtkit) => match rtkit.make_thread_high_priority(tid, nice_level) {
            Ok(()) if nice_for_tid(tid).is_ok_and(|nice| nice <= nice_level) => {
                return Ok(Promotion {
                    source: PromotionSource::RtKitHighPriority,
                    scheduler_value: nice_level,
                });
            }
            Ok(()) => Some("kernel did not expose the RTKit nice grant".to_owned()),
            Err(error) => Some(error.to_string()),
        },
        None => None,
    };

    // A timed-out D-Bus reply is ambiguous. Retain the grant when the kernel
    // confirms that RTKit applied it.
    if nice_for_tid(tid).is_ok_and(|nice| nice < 0) {
        return Ok(Promotion {
            source: PromotionSource::RtKitHighPriority,
            scheduler_value: nice_for_tid(tid).unwrap_or(nice_level),
        });
    }

    Err(match rtkit_error {
        Some(rtkit_error) => {
            format!("direct nice grant failed ({direct_error}); rtkit failed ({rtkit_error})")
        }
        None => format!("direct nice grant failed ({direct_error}); rtkit is unavailable"),
    })
}

fn register_current_thread(role: PriorityRole) -> Result<libc::pid_t, String> {
    let tid = current_tid();
    CURRENT_PRIORITY_REGISTRATION.with(|registration| {
        if let Some(registration) = registration.borrow().as_ref() {
            PRIORITY_THREAD_ROLES[registration.slot].store(role as u8, Ordering::Release);
            return Ok(tid);
        }
        for (slot_index, slot) in PRIORITY_THREAD_IDS.iter().enumerate() {
            let existing = slot.load(Ordering::Acquire);
            if existing == tid
                || slot
                    .compare_exchange(0, tid, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                PRIORITY_THREAD_ROLES[slot_index].store(role as u8, Ordering::Release);
                *registration.borrow_mut() = Some(ThreadRegistration {
                    slot: slot_index,
                    tid,
                });
                return Ok(tid);
            }
        }
        Err(format!(
            "all {MAX_REGISTERED_PRIORITY_THREADS} guarded priority thread slots are occupied"
        ))
    })
}

fn registered_priority_role(tid: libc::pid_t) -> PriorityRole {
    PRIORITY_THREAD_IDS
        .iter()
        .zip(&PRIORITY_THREAD_ROLES)
        .find_map(|(thread, role)| {
            (thread.load(Ordering::Acquire) == tid)
                .then(|| PriorityRole::from_code(role.load(Ordering::Acquire)))
        })
        .unwrap_or(PriorityRole::Unknown)
}

fn release_current_registration() {
    CURRENT_PRIORITY_REGISTRATION.with(|registration| {
        registration.borrow_mut().take();
    });
}

fn current_tid() -> libc::pid_t {
    // SAFETY: gettid has no arguments and cannot access caller-owned memory.
    unsafe { libc::syscall(libc::SYS_gettid) as libc::pid_t }
}

fn set_scheduler(tid: libc::pid_t, policy: libc::c_int, priority: libc::c_int) -> io::Result<()> {
    if set_scheduler_raw(tid, policy, priority) {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn scheduler_parameters(priority: libc::c_int) -> libc::sched_param {
    // SAFETY: sched_param is plain old data. An all-zero value is a valid
    // schedule specification on every supported libc, including musl's
    // extended SCHED_SPORADIC layout.
    let mut parameters: libc::sched_param = unsafe { std::mem::zeroed() };
    parameters.sched_priority = priority;
    parameters
}

fn set_scheduler_raw(tid: libc::pid_t, policy: libc::c_int, priority: libc::c_int) -> bool {
    let parameters = scheduler_parameters(priority);
    // SAFETY: the kernel reads a valid sched_param for the duration of this
    // syscall. Linux addresses a specific thread by TID here.
    unsafe {
        libc::syscall(
            libc::SYS_sched_setscheduler,
            tid,
            policy,
            &parameters as *const libc::sched_param,
        ) == 0
    }
}

fn scheduler_policy(tid: libc::pid_t) -> io::Result<libc::c_int> {
    // SAFETY: sched_getscheduler has no pointer arguments.
    let policy = unsafe { libc::syscall(libc::SYS_sched_getscheduler, tid) };
    if policy < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(policy as libc::c_int)
    }
}

fn scheduler_policy_raw(tid: libc::pid_t) -> Option<libc::c_int> {
    // SAFETY: sched_getscheduler has no pointer arguments and the raw syscall
    // is safe to use from the SIGXCPU handler.
    let policy = unsafe { libc::syscall(libc::SYS_sched_getscheduler, tid) };
    (policy >= 0).then_some(policy as libc::c_int)
}

fn demote_scheduler_raw(tid: libc::pid_t) -> bool {
    let Some(policy) = scheduler_policy_raw(tid) else {
        return false;
    };
    !is_realtime_policy(policy) || set_scheduler_raw(tid, normal_policy_preserving_reset(policy), 0)
}

/// Drops realtime policy on `tid` while retaining `fallback_nice` (negative
/// nice) when permitted so Denial stays ahead of ordinary app and browser
/// threads even after a realtime budget overrun.
fn demote_to_high_priority_raw(tid: libc::pid_t, fallback_nice: libc::c_int) -> bool {
    let scheduler_ok = demote_scheduler_raw(tid);
    let nice_ok = if fallback_nice < 0 {
        set_nice_raw(tid, fallback_nice) || set_nice_raw(tid, 0)
    } else {
        set_nice_raw(tid, 0)
    };
    scheduler_ok && nice_ok
}

/// Coordinates high-priority fallback verification and bounded `SCHED_RR`
/// recovery after `SIGXCPU` on `denial-priority-guard`.
struct RtRecoveryState {
    seen_overruns: u32,
    recoveries: u32,
    recover_at: Option<Instant>,
    capped_logged: bool,
}

impl RtRecoveryState {
    const fn new() -> Self {
        Self {
            seen_overruns: 0,
            recoveries: 0,
            recover_at: None,
            capped_logged: false,
        }
    }

    const fn recover_at(&self) -> Option<Instant> {
        self.recover_at
    }

    fn note_overrun(&mut self, current_events: u32, now: Instant) -> bool {
        if current_events == self.seen_overruns {
            return false;
        }
        self.seen_overruns = current_events;
        if self.recoveries < MAX_RT_RECOVERIES {
            self.recover_at = Some(now + RT_RECOVERY_COOLDOWN);
        } else {
            self.recover_at = None;
        }
        true
    }

    fn take_due_recovery(&mut self, now: Instant) -> bool {
        if self.recover_at.is_some_and(|at| now >= at) {
            self.recover_at = None;
            self.recoveries = self.recoveries.saturating_add(1);
            true
        } else {
            false
        }
    }

    fn poll(&mut self, now: Instant) -> bool {
        let current_events = RT_OVERRUN_EVENTS.load(Ordering::Acquire);
        let saw_new = self.note_overrun(current_events, now);
        if saw_new {
            // Ensure registered threads have high-priority nice even on hosts
            // where only RTKit (not direct setpriority inside SIGXCPU) can
            // grant negative nice levels.
            for slot in &PRIORITY_THREAD_IDS {
                let tid = slot.load(Ordering::Acquire);
                if tid > 0 {
                    let _ = promote_current_thread_high_priority(tid);
                }
            }
            if self.recover_at.is_none() && !self.capped_logged {
                self.capped_logged = true;
                warn!(
                    recoveries = self.recoveries,
                    max_recoveries = MAX_RT_RECOVERIES,
                    "realtime CPU scheduling exceeded its overrun recovery cap; staying on high-priority normal scheduling"
                );
            }
            return true;
        }
        if self.take_due_recovery(now) {
            let saved_priority = SAVED_RT_PRIORITY.load(Ordering::Acquire);
            if saved_priority > 0 && RT_LIMIT_ARMED.load(Ordering::Acquire) {
                match current_rt_time_limit()
                    .ok()
                    .and_then(safe_realtime_limit)
                    .map(set_rt_time_limit)
                {
                    Some(Ok(())) => {
                        RT_PRIORITY.store(saved_priority, Ordering::SeqCst);
                        RT_BUDGET_EXCEEDED.store(false, Ordering::SeqCst);
                        let mut restored = 0usize;
                        for slot in &PRIORITY_THREAD_IDS {
                            let tid = slot.load(Ordering::Acquire);
                            if tid <= 0 {
                                continue;
                            }
                            if set_scheduler(
                                tid,
                                libc::SCHED_RR | libc::SCHED_RESET_ON_FORK,
                                saved_priority,
                            )
                            .is_ok()
                            {
                                restored += 1;
                            }
                        }
                        info!(
                            restored,
                            recoveries = self.recoveries,
                            max_recoveries = MAX_RT_RECOVERIES,
                            "restored realtime CPU scheduling after overrun cooldown"
                        );
                    }
                    _ => {
                        warn!(
                            "could not re-arm RLIMIT_RTTIME after overrun cooldown; staying on high-priority normal scheduling"
                        );
                    }
                }
            }
        }
        false
    }
}

fn current_nice() -> io::Result<libc::c_int> {
    nice_for_tid(0)
}

fn nice_for_tid(tid: libc::pid_t) -> io::Result<libc::c_int> {
    // getpriority may legitimately return -1, so errno must distinguish that
    // value from an error.
    // SAFETY: errno is thread-local and `tid` selects a Linux task owned by
    // this process (or the current thread when zero).
    unsafe {
        *libc::__errno_location() = 0;
        let nice = libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t);
        let error = *libc::__errno_location();
        if nice == -1 && error != 0 {
            Err(io::Error::from_raw_os_error(error))
        } else {
            Ok(nice)
        }
    }
}

fn set_nice(tid: libc::pid_t, nice: libc::c_int) -> io::Result<()> {
    // SAFETY: setpriority receives integral selectors and touches only the
    // selected task's scheduler state.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, nice) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn set_nice_raw(tid: libc::pid_t, nice: libc::c_int) -> bool {
    // SAFETY: the raw syscall is async-signal-safe and receives only integral
    // arguments.
    unsafe {
        libc::syscall(
            libc::SYS_setpriority,
            libc::PRIO_PROCESS,
            tid as libc::id_t,
            nice,
        ) == 0
    }
}

fn current_rt_time_limit() -> io::Result<libc::rlimit> {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: getrlimit initializes the complete output structure on success.
    if unsafe { libc::getrlimit(libc::RLIMIT_RTTIME, limit.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful getrlimit call initialized `limit`.
    Ok(unsafe { limit.assume_init() })
}

fn safe_realtime_limit(current: libc::rlimit) -> Option<RealtimeLimit> {
    // A finite RLIMIT_RTTIME hard limit eventually becomes SIGKILL by kernel
    // contract. Denial is the user's whole graphical session, so realtime is
    // not worth enabling unless that terminal state is impossible.
    if current.rlim_max != libc::RLIM_INFINITY || current.rlim_cur == 0 {
        return None;
    }
    let soft = current.rlim_cur.min(DEFAULT_RT_TIME_SOFT_US);
    (soft > 0).then_some(RealtimeLimit {
        soft,
        hard: libc::RLIM_INFINITY,
    })
}

fn set_rt_time_limit(limit: RealtimeLimit) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: limit.soft,
        rlim_max: limit.hard,
    };
    // SAFETY: `limit` is a valid immutable rlimit structure.
    if unsafe { libc::setrlimit(libc::RLIMIT_RTTIME, &limit) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn restore_rt_time_soft_limit() -> io::Result<()> {
    let current = current_rt_time_limit()?;
    set_rt_time_limit(RealtimeLimit {
        soft: current.rlim_max,
        hard: current.rlim_max,
    })
}

fn install_sigxcpu_handler() -> io::Result<()> {
    // SAFETY: zero is the documented baseline for sigaction before its mask,
    // handler, and flags are populated below.
    let mut action = unsafe { std::mem::zeroed::<libc::sigaction>() };
    // SAFETY: `action.sa_mask` is writable and properly aligned.
    if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0 {
        return Err(io::Error::last_os_error());
    }
    action.sa_flags = libc::SA_RESTART;
    action.sa_sigaction = handle_sigxcpu as *const () as usize;
    // SAFETY: `action` remains live for the complete sigaction call and the
    // installed function has the required C signal-handler ABI.
    if unsafe { libc::sigaction(libc::SIGXCPU, &action, std::ptr::null_mut()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

unsafe extern "C" fn handle_sigxcpu(_signal: libc::c_int) {
    // SAFETY: errno storage is thread-local and valid in a signal handler.
    let saved_errno = unsafe { *libc::__errno_location() };
    RT_BUDGET_EXCEEDED.store(true, Ordering::SeqCst);
    RT_PRIORITY.store(0, Ordering::SeqCst);
    RT_OVERRUN_EVENTS.fetch_add(1, Ordering::SeqCst);
    let fallback_nice = HIGH_PRIORITY_NICE.load(Ordering::Relaxed);

    // The kernel sends SIGXCPU to the process, not to the thread that ran
    // out of budget, and the main thread (the compositor's) gets it first.
    // The thread that ran past its budget is still runnable: name the
    // registered threads that are, before demoting them.
    let current = current_tid();
    let mut message = SignalMessage::new();
    message.push(b"deniald: realtime budget exceeded by ");
    let mut named = 0usize;
    for (slot, role) in PRIORITY_THREAD_IDS.iter().zip(&PRIORITY_THREAD_ROLES) {
        let tid = slot.load(Ordering::Acquire);
        if tid <= 0 || tid == current || !thread_is_runnable(tid) {
            continue;
        }
        if named > 0 {
            message.push(b", ");
        }
        message.push(
            PriorityRole::from_code(role.load(Ordering::Acquire))
                .label()
                .as_bytes(),
        );
        message.push(b" thread");
        named += 1;
    }
    if named == 0 {
        // No other thread was running: the recipient ran out of budget. A
        // native helper that inherited realtime policy may not yet be in
        // Denial's registry.
        message.push(registered_priority_role(current).label().as_bytes());
        message.push(b" thread");
    }

    // Demote the signal recipient and every registered priority thread to
    // SCHED_OTHER while keeping negative nice when permitted so the compositor
    // does not fall behind ordinary application and browser threads.
    let mut all_demoted = demote_to_high_priority_raw(current, fallback_nice);
    for slot in &PRIORITY_THREAD_IDS {
        let tid = slot.load(Ordering::Acquire);
        if tid <= 0 || tid == current {
            continue;
        }
        // Retain RESET_ON_FORK while demoting: an unprivileged thread may not
        // clear that flag after it has been set.
        all_demoted &= demote_to_high_priority_raw(tid, fallback_nice);
    }
    message.push(if all_demoted {
        b"; dropped realtime CPU scheduling to high-priority fallback\n".as_slice()
    } else {
        b"; failed to drop all realtime CPU scheduling\n".as_slice()
    });
    // SAFETY: write is async-signal-safe and the buffer outlives the call.
    let _ = unsafe {
        libc::write(
            libc::STDERR_FILENO,
            message.bytes().as_ptr().cast(),
            message.len,
        )
    };
    // SAFETY: restore the interrupted thread's errno before returning.
    unsafe {
        *libc::__errno_location() = saved_errno;
    }
}

/// A fixed buffer the SIGXCPU handler writes its message into without
/// allocating; what does not fit is cut.
struct SignalMessage {
    buffer: [u8; 256],
    len: usize,
}

impl SignalMessage {
    const fn new() -> Self {
        Self {
            buffer: [0; 256],
            len: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let room = self.buffer.len() - self.len;
        let take = bytes.len().min(room);
        self.buffer[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;
    }

    fn bytes(&self) -> &[u8] {
        &self.buffer[..self.len]
    }
}

/// Whether `tid` of this process is running or waiting for a CPU, read from
/// /proc with async-signal-safe calls only.
fn thread_is_runnable(tid: libc::pid_t) -> bool {
    let mut path = SignalMessage::new();
    path.push(b"/proc/self/task/");
    let mut digits = [0u8; 10];
    let mut value = tid as u32;
    let mut count = 0;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for digit in digits[..count].iter().rev() {
        path.push(&[*digit]);
    }
    path.push(b"/stat\0");
    // SAFETY: `path` is NUL-terminated; open, read and close are
    // async-signal-safe and touch only the stack buffer below.
    let fd = unsafe {
        libc::open(
            path.bytes().as_ptr().cast(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return false;
    }
    let mut stat = [0u8; 512];
    // SAFETY: `stat` is writable for its whole length.
    let read = unsafe { libc::read(fd, stat.as_mut_ptr().cast(), stat.len()) };
    // SAFETY: `fd` was opened above and is closed once.
    unsafe { libc::close(fd) };
    let Ok(read) = usize::try_from(read) else {
        return false;
    };
    // "tid (comm) S ...": the state follows the last ')' of the name.
    let stat = &stat[..read];
    stat.iter()
        .rposition(|byte| *byte == b')')
        .and_then(|close| stat.get(close + 2))
        .is_some_and(|state| *state == b'R')
}

fn clear_ambient_capabilities() {
    // Prevent a capability-based compositor wrapper from passing ambient
    // privileges through exec to arbitrary applications. This does not remove
    // deniald's current effective capabilities.
    // SAFETY: prctl receives only integral PR_CAP_AMBIENT_CLEAR_ALL arguments.
    let result = unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL,
            0,
            0,
            0,
        )
    };
    if result != 0 {
        warn!(
            error = %io::Error::last_os_error(),
            "could not clear ambient process capabilities"
        );
    }
}

fn flag_value_enabled(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overrun_report_tells_a_running_thread_from_a_sleeping_one() {
        assert!(thread_is_runnable(current_tid()));
        let (sender, receiver) = std::sync::mpsc::channel();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let sleeper = std::thread::spawn(move || {
            sender.send(current_tid()).unwrap();
            stopped.recv().unwrap();
        });
        let tid = receiver.recv().unwrap();
        // Give it time to block in recv.
        std::thread::sleep(Duration::from_millis(50));
        assert!(!thread_is_runnable(tid));
        stop.send(()).unwrap();
        sleeper.join().unwrap();
        assert!(!thread_is_runnable(-1));
    }

    #[test]
    fn the_overrun_message_is_cut_at_its_buffer() {
        let mut message = SignalMessage::new();
        message.push(&[b'x'; 300]);
        assert_eq!(message.bytes().len(), 256);
    }

    #[test]
    fn a_new_thread_is_not_settled() {
        let age = std::thread::spawn(|| thread_age(current_tid()))
            .join()
            .unwrap();
        assert!(age.is_some_and(|age| age < THREAD_SETTLE_AGE));
    }

    #[test]
    fn ui_floor_follows_frames_with_a_hold() {
        let start = Instant::now();
        let mut floor = UiFloor::with_state(true, start);
        // Threads start raised; an idle compositor lowers them after the hold.
        assert_eq!(floor.transition(false, start), None);
        assert_eq!(
            floor.limit_dispatch_timeout(start, Duration::from_secs(1)),
            UI_FLOOR_HOLD
        );
        let expired = start + UI_FLOOR_HOLD;
        assert_eq!(floor.transition(false, expired), Some(false));
        assert_eq!(floor.transition(false, expired), None);
        // Lowered, the floor never shortens an idle sleep.
        let idle = Duration::from_secs(5);
        assert_eq!(floor.limit_dispatch_timeout(expired, idle), idle);

        let frame = expired + Duration::from_secs(1);
        assert_eq!(floor.transition(true, frame), Some(true));
        assert_eq!(floor.transition(true, frame), None);
        // A gap shorter than the hold between frames keeps it.
        let gap = frame + UI_FLOOR_HOLD / 2;
        assert_eq!(floor.transition(false, gap), None);
        assert_eq!(floor.transition(true, gap), None);
        assert_eq!(floor.transition(false, gap + UI_FLOOR_HOLD), Some(false));
    }

    #[test]
    fn unconfigured_ui_floor_changes_nothing() {
        let start = Instant::now();
        let mut floor = UiFloor::with_state(false, start);
        assert_eq!(floor.transition(true, start), None);
        assert_eq!(floor.transition(false, start + UI_FLOOR_HOLD), None);
        let idle = Duration::from_secs(5);
        assert_eq!(floor.limit_dispatch_timeout(start, idle), idle);
    }

    #[test]
    fn priority_guard_backoff_steps_up_and_resets_on_drift() {
        let mut backoff = PriorityGuardBackoff::new();
        assert_eq!(backoff.interval(), Duration::from_secs(2));
        backoff.record_scan(false);
        assert_eq!(backoff.interval(), Duration::from_secs(5));
        backoff.record_scan(false);
        assert_eq!(backoff.interval(), Duration::from_secs(15));
        backoff.record_scan(false);
        assert_eq!(backoff.interval(), Duration::from_secs(60));
        // Steady state remains capped at 60 s across subsequent clean scans.
        backoff.record_scan(false);
        assert_eq!(backoff.interval(), Duration::from_secs(60));
        // Correcting a drift immediately resets back to 2 s.
        backoff.record_scan(true);
        assert_eq!(backoff.interval(), Duration::from_secs(2));
        // Wake reset also returns to 2 s from any higher step.
        backoff.record_scan(false);
        backoff.record_scan(false);
        assert_eq!(backoff.interval(), Duration::from_secs(15));
        backoff.reset();
        assert_eq!(backoff.interval(), Duration::from_secs(2));
    }

    #[test]
    fn rt_recovery_state_respects_cooldown_and_session_cap() {
        let mut recovery = RtRecoveryState::new();
        let t0 = Instant::now();
        assert_eq!(recovery.recover_at(), None);
        assert!(!recovery.note_overrun(0, t0));

        for attempt in 1..=MAX_RT_RECOVERIES {
            let start = t0 + Duration::from_secs(u64::from(attempt) * 30);
            assert!(recovery.note_overrun(attempt, start));
            assert_eq!(recovery.recover_at(), Some(start + RT_RECOVERY_COOLDOWN));
            assert!(!recovery.take_due_recovery(start + RT_RECOVERY_COOLDOWN - Duration::from_secs(1)));
            assert!(recovery.take_due_recovery(start + RT_RECOVERY_COOLDOWN));
            assert_eq!(recovery.recover_at(), None);
        }

        // Once the session recovery cap is reached, further overruns stay on
        // high-priority normal scheduling instead of arming another recovery.
        let capped = t0 + Duration::from_secs(200);
        assert!(recovery.note_overrun(MAX_RT_RECOVERIES + 1, capped));
        assert_eq!(recovery.recover_at(), None);
        assert!(!recovery.take_due_recovery(capped + RT_RECOVERY_COOLDOWN));
    }
}
