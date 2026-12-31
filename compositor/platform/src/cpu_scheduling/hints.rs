//! Semantic CPU hints from compositor state.
//!
//! Denial knows which application the user is working with, and that the user
//! is interacting, before any frame work starts. Utilization tracking learns
//! this only after threads have already run slowly, so these hints place
//! threads directly:
//!
//! - While input arrives, and for a hold time after it, the ordinary-policy
//!   frame threads of the compositor and of the focused application request a
//!   utilization floor just above the little tier's capacity. EAS and misfit
//!   migration then place them on the big CPUs, and schedutil runs those CPUs
//!   fast. A floor acts only while its thread is runnable, so idle threads cost
//!   nothing.
//! - An application that stays unfocused is capped to the little tier's
//!   capacity. Its threads that still use the whole application CPU domain
//!   are pinned to the little CPUs. Regaining focus restores both. The
//!   application is its process and its descendants, minus the focused
//!   application: a game its launcher started keeps the domain while the
//!   game is in front. Each demotion remembers the processes it moved, so
//!   a job that left the tree, such as a build a terminal detached, comes
//!   back with its application, or when that application exits.
//! - For the same interaction hold, and while the shell itself moves (a finger
//!   dragging it, or an animation such as an arriving banner plus a short hold
//!   after), a GPU that its platform lets Denial raise runs at no less than
//!   half its highest frequency, unless something caps it. See `gpu_floor`.
//!
//! Configuration is read once:
//! - DENIAL_CPU_HINTS=0 disables the CPU hints, DENIAL_GPU_HINTS=0 the GPU
//!   floor.
//! - DENIAL_CPU_HINTS_BOOST, _FOCUS and _BACKGROUND_MAX take utilization
//!   values in 0..=1024.
//! - _HOLD_MS and _DEMOTE_MS take milliseconds.
//! - _PIN=0 keeps the caps but never changes affinity.
//! - _THREADS adds comma-separated frame thread names.
use super::GameReport;
use super::ShellMotion;
use super::capacity::SchedAttr;
use super::game::{Game, Source};
use super::gpu_floor::GpuFloor;
use denial_core::cpu_affinity::{self, CpuSet, Groups, Pid, sched_getaffinity, sched_setaffinity};
use denial_frame_demand::Clamp;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_HOLD: Duration = Duration::from_millis(1500);
const DEFAULT_DEMOTE_DELAY: Duration = Duration::from_millis(2000);
const DEFAULT_FOCUS_MINIMUM: u32 = 256;
const HOMOGENEOUS_BOOST: u32 = 512;
/// Readings of a thread listing before [`thread_ids`] takes what it has.
const THREAD_LISTING_READS: usize = 8;
const MAX_TREE_PROCESSES: usize = 512;
/// How long a process's frame threads are reused without rescanning
/// `/proc/PID/task`. Focus that briefly visits the shell, such as an overview
/// toggle or workspace switch, reapplies floors to the same few threads;
/// reading the name of every thread of a browser each time costs more than the
/// hint itself. The cache is keyed by PID + start time and rescans immediately
/// if a cached thread exits (`ESRCH`).
const FRAME_THREAD_REFRESH: Duration = Duration::from_secs(5);
const UTIL_MAX: u32 = 1024;
/// How long the GPU's shell floor outlasts the shell's motion, so
/// back-to-back animations, the frame that completes one, and the start of the
/// animation after a drag keep the clock.
const ANIMATION_HOLD: Duration = Duration::from_millis(100);
/// A shell animation that runs this long without input is a looping
/// indicator rather than a transition, and no longer holds the GPU floor. A
/// drag has no such limit: it holds the floor for as long as input arrives.
const ANIMATION_LIMIT: Duration = Duration::from_secs(3);

static SENDER: OnceLock<Sender<Event>> = OnceLock::new();
static EPOCH: OnceLock<Instant> = OnceLock::new();
// Input threads and the worker hand the interaction over through these two
// values without a lock, so both use sequentially consistent ordering. See
// Worker::expire for the race that this ordering closes.
static LAST_INPUT_MS: AtomicU64 = AtomicU64::new(0);
static INTERACTING: AtomicBool = AtomicBool::new(false);
/// Set once a GPU floor exists, so animation reports cost nothing elsewhere.
static GPU_FLOOR: AtomicBool = AtomicBool::new(false);
static SHELL_MOTION: AtomicU8 = AtomicU8::new(ShellMotion::Still as u8);
/// Whether the CPU hints run, and the floor the focused application's frame
/// threads have while the user interacts, for clients that pass it on to the
/// threads that make their content (`focused_floor`). Between interactions it
/// is 0: the idle focus floor keeps a UI thread off a little core's lowest
/// clock, but on every thread of a game it holds clocks high for nothing, and
/// a fullscreen window's frame rate has a floor of its own.
static CPU_HINTS: AtomicBool = AtomicBool::new(false);
static FOCUSED_FLOOR: AtomicU32 = AtomicU32::new(0);
/// A focused fullscreen window paces its frames to a rate it named. Its
/// frames have a floor of their own (`deadline`), and the input that drives
/// a game never stops, so an interaction raises its GPU nothing: the GPU's
/// governor and the deadline boosts of its kernel driver follow the game's
/// load instead of holding the top clock for as long as it is played.
static PACED: AtomicBool = AtomicBool::new(false);

/// The floors of a game's handed-over threads not yet passed to its client,
/// by game; `REMOTE_PENDING` says whether there are any.
static REMOTE_FLOORS: Mutex<Option<(u64, BTreeMap<u32, Clamp>)>> = Mutex::new(None);
static REMOTE_PENDING: AtomicBool = AtomicBool::new(false);

enum Event {
    Focus(Option<libc::pid_t>),
    Interaction,
    ShellMotion(ShellMotion),
    GameStart {
        key: u64,
        pid: Option<libc::pid_t>,
    },
    GameStop(u64),
    GameThread {
        key: u64,
        tid: u32,
        counter: Option<OwnedFd>,
    },
    GameFrame {
        key: u64,
        at: Instant,
        refresh: Duration,
        rate: Option<Duration>,
    },
    /// Someone asks which game the worker floors now, and how.
    GameReport(mpsc::SyncSender<Option<GameReport>>),
}

fn send(event: Event) {
    if let Some(sender) = SENDER.get() {
        let _ = sender.send(event);
    }
}

pub(super) fn game_started(key: u64, pid: Option<libc::pid_t>) {
    send(Event::GameStart { key, pid });
}

pub(super) fn game_stopped(key: u64) {
    send(Event::GameStop(key));
}

pub(super) fn game_thread(key: u64, tid: u32, counter: Option<OwnedFd>) {
    send(Event::GameThread { key, tid, counter });
}

pub(super) fn game_frame(key: u64, at: Instant, refresh: Duration, rate: Option<Duration>) {
    send(Event::GameFrame {
        key,
        at,
        refresh,
        rate,
    });
}

/// The game the worker floors now, asked from outside the frame loop: the
/// worker answers between its own events, within `timeout`.
pub(super) fn game_report(timeout: Duration) -> Option<GameReport> {
    let sender = SENDER.get()?;
    let (reply, answer) = mpsc::sync_channel(1);
    sender.send(Event::GameReport(reply)).ok()?;
    answer.recv_timeout(timeout).ok().flatten()
}

pub(super) fn game_floors(key: u64) -> Option<Vec<Clamp>> {
    if !REMOTE_PENDING.load(Ordering::Acquire) {
        return None;
    }
    let mut slot = REMOTE_FLOORS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if slot.as_ref().is_none_or(|(pending, _)| *pending != key) {
        return None;
    }
    REMOTE_PENDING.store(false, Ordering::Release);
    slot.take()
        .map(|(_, clamps)| clamps.into_values().collect())
}

fn publish_remote(key: u64, clamps: Vec<Clamp>) {
    let mut slot = REMOTE_FLOORS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let by_thread = clamps.into_iter().map(|clamp| (clamp.thread, clamp));
    match slot.as_mut() {
        Some((pending, map)) if *pending == key => map.extend(by_thread),
        _ => *slot = Some((key, by_thread.collect())),
    }
    REMOTE_PENDING.store(true, Ordering::Release);
}

/// Starts the hint worker. This runs on the startup thread before
/// elevation, so the worker begins life with ordinary scheduling.
pub(super) fn start() {
    let config = Config::from_env();
    if !config.cpu {
        tracing::info!("semantic CPU hints disabled by DENIAL_CPU_HINTS");
    }
    if !config.cpu && !config.gpu {
        return;
    }
    let (sender, receiver) = mpsc::channel();
    let spawn = std::thread::Builder::new()
        .name("denial-cpu-hint".into())
        .spawn(move || {
            super::normalize_current_worker("cpu-hints");
            Worker::new(config).run(receiver);
        });
    match spawn {
        Ok(_) => {
            let _ = SENDER.set(sender);
        }
        Err(error) => tracing::warn!(%error, "could not start the semantic CPU hint worker"),
    }
}

pub(super) fn paced_content(paced: bool) {
    PACED.store(paced, Ordering::Relaxed);
}

pub(super) fn focused_floor() -> Option<u32> {
    CPU_HINTS
        .load(Ordering::Relaxed)
        .then(|| FOCUSED_FLOOR.load(Ordering::Relaxed))
}

/// Called on every keyboard focus change. It receives the focused client's
/// PID, or `None` when the shell or nothing holds focus.
pub(super) fn focus_changed(pid: Option<libc::pid_t>) {
    if let Some(sender) = SENDER.get() {
        let _ = sender.send(Event::Focus(pid));
    }
}

/// Minimum spacing between timestamp updates while an interaction boost is
/// already active, keeping high-rate input off `SeqCst` atomics.
const INTERACTION_THROTTLE_MS: u64 = 50;

/// Called for every user input event. Only the start of an interaction
/// reaches the worker; later events just extend its hold time.
pub(super) fn note_interaction() {
    let Some(sender) = SENDER.get() else {
        return;
    };
    let now = now_ms();
    if INTERACTING.load(Ordering::Relaxed)
        && now.saturating_sub(LAST_INPUT_MS.load(Ordering::Relaxed)) < INTERACTION_THROTTLE_MS
    {
        return;
    }
    LAST_INPUT_MS.store(now, Ordering::SeqCst);
    if !INTERACTING.load(Ordering::SeqCst) && !INTERACTING.swap(true, Ordering::SeqCst) {
        let _ = sender.send(Event::Interaction);
    }
}

/// Called when the shell's own motion changes. Only a GPU floor uses it; CPU
/// placement follows input alone.
pub(super) fn note_shell_motion(motion: ShellMotion) {
    if !GPU_FLOOR.load(Ordering::Relaxed) {
        return;
    }
    let Some(sender) = SENDER.get() else {
        return;
    };
    if SHELL_MOTION.swap(motion as u8, Ordering::Relaxed) != motion as u8 {
        let _ = sender.send(Event::ShellMotion(motion));
    }
}

fn epoch() -> Instant {
    *EPOCH.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64
}

#[derive(Clone, Debug, PartialEq)]
struct Config {
    cpu: bool,
    gpu: bool,
    boost: Option<u32>,
    focus: u32,
    background_max: Option<u32>,
    hold: Duration,
    demote_delay: Duration,
    pin: bool,
    extra_names: Vec<String>,
}

impl Config {
    fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let utilization = |key: &str| {
            let value = lookup(key)?;
            let parsed = value.trim().parse::<u32>().ok().filter(|v| *v <= UTIL_MAX);
            if parsed.is_none() {
                tracing::warn!(%value, "{key} must be 0..=1024; using the default");
            }
            parsed
        };
        let millis = |key: &str, default: Duration| {
            lookup(key)
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map_or(default, Duration::from_millis)
        };
        Self {
            cpu: lookup("DENIAL_CPU_HINTS").as_deref() != Some("0"),
            gpu: lookup("DENIAL_GPU_HINTS").as_deref() != Some("0"),
            boost: utilization("DENIAL_CPU_HINTS_BOOST"),
            focus: utilization("DENIAL_CPU_HINTS_FOCUS").unwrap_or(DEFAULT_FOCUS_MINIMUM),
            background_max: utilization("DENIAL_CPU_HINTS_BACKGROUND_MAX"),
            hold: millis("DENIAL_CPU_HINTS_HOLD_MS", DEFAULT_HOLD),
            demote_delay: millis("DENIAL_CPU_HINTS_DEMOTE_MS", DEFAULT_DEMOTE_DELAY),
            pin: lookup("DENIAL_CPU_HINTS_PIN").as_deref() != Some("0"),
            extra_names: lookup("DENIAL_CPU_HINTS_THREADS")
                .map(|names| {
                    names
                        .split(',')
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// The application CPU domain, plus the little CPUs and their capacity when
/// the kernel reports more than one tier.
#[derive(Clone, Copy, Debug)]
struct Topology {
    domain: CpuSet,
    little: Option<(CpuSet, u32)>,
}

impl Topology {
    fn detect() -> Self {
        let explicit = super::placement::groups();
        let domain = match explicit {
            Some(groups) => groups.applications,
            None => sched_getaffinity(Pid::from_raw(std::process::id() as i32))
                .unwrap_or_else(|_| CpuSet::new()),
        };
        let capacities = (0..CpuSet::MAX_CPU)
            .filter(|&cpu| domain.is_set(cpu))
            .filter_map(|cpu| {
                fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity"))
                    .ok()?
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .map(|capacity| (cpu, capacity))
            })
            .collect::<Vec<_>>();
        Self::from_capacities(domain, &capacities, explicit)
    }

    fn from_capacities(
        domain: CpuSet,
        capacities: &[(usize, u32)],
        explicit: Option<Groups>,
    ) -> Self {
        let minimum = capacities.iter().map(|(_, c)| *c).min();
        let maximum = capacities.iter().map(|(_, c)| *c).max();
        let little = match (explicit, minimum, maximum) {
            // An explicit platform map wins. Its capacity is that of the
            // largest little CPU, so a floor above it always leaves the tier.
            (Some(groups), _, _) => capacities
                .iter()
                .filter(|(cpu, _)| groups.little.is_set(*cpu))
                .map(|(_, c)| *c)
                .max()
                .filter(|capacity| *capacity < UTIL_MAX)
                .map(|capacity| (groups.little, capacity)),
            (None, Some(minimum), Some(maximum)) if minimum < maximum => {
                let mut little = CpuSet::new();
                for &(cpu, capacity) in capacities {
                    if capacity == minimum {
                        little.set(cpu);
                    }
                }
                Some((little, minimum))
            }
            _ => None,
        };
        Self { domain, little }
    }

    /// The smallest floor that the little tier cannot satisfy.
    fn big_floor(&self) -> u32 {
        self.little.map_or(HOMOGENEOUS_BOOST, |(_, capacity)| {
            (capacity + 1).min(UTIL_MAX)
        })
    }

    /// The little CPUs that unfocused applications may be pinned to.
    fn pin_mask(&self) -> Option<CpuSet> {
        let (little, _) = self.little?;
        let mut mask = CpuSet::new();
        for cpu in 0..CpuSet::MAX_CPU {
            if little.is_set(cpu) && self.domain.is_set(cpu) {
                mask.set(cpu);
            }
        }
        (mask.count() > 0 && mask != self.domain).then_some(mask)
    }
}

/// A process identified by PID and start time, so that a reused PID never
/// inherits another application's hints.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct Process {
    pid: libc::pid_t,
    start: u64,
}

impl Process {
    fn identify(pid: libc::pid_t) -> Option<Self> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, fields) = parse_stat(&stat)?;
        Some(Self {
            pid,
            start: fields.start,
        })
    }

    fn alive(&self) -> bool {
        Self::identify(self.pid) == Some(*self)
    }
}

struct StatFields {
    ppid: libc::pid_t,
    threads: usize,
    start: u64,
}

/// Parses the fields of `/proc/PID/stat` that follow the parenthesized
/// command name. The name may itself contain spaces and parentheses.
fn parse_stat(stat: &str) -> Option<(&str, StatFields)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?;
    let mut fields = stat.get(close + 1..)?.split_whitespace();
    let ppid = fields.nth(1)?.parse().ok()?;
    let threads = fields.nth(15)?.parse().ok()?;
    let start = fields.nth(1)?.parse().ok()?;
    let fields = StatFields {
        ppid,
        threads,
        start,
    };
    Some((comm, fields))
}

/// Recognizes threads whose work feeds every frame of a focused application,
/// using the names toolkits give them. The list never needs to be complete,
/// only correct.
fn frame_thread_name(name: &str, extra: &[String]) -> bool {
    flutter_frame_thread(name)
        // Mesa's gallium driver submit queue: "<process>:gdrvN".
        || name.contains(":gdrv")
        // Gecko WebRender render backend ("WRRenderBackend#N" -> "WRRende~ckend#N")
        // and high-priority scene builder ("WRSceneBuilder#N" -> "WRScene~ilder#N"),
        // excluding low-priority "WRScene~derLP#N" background builders.
        || name.starts_with("WRRende")
        || name.starts_with("WRScene~ilder")
        || matches!(
            name,
            "Renderer"
                | "RenderThread"
                | "QSGRenderThread"
                | "VizCompositorTh"
                | "Compositor"
                | "wayland-proxy"
        )
        || extra.iter().any(|extra| extra == name)
}

/// Recognizes child processes whose main thread paints or handles input for a
/// focused browser while WebRender or GPU work lives in a sibling process.
fn content_main_thread(name: &str) -> bool {
    matches!(name, "Isolated Web Co" | "Web Content")
}

/// Picks the threads of one process in a focused application's tree that should
/// receive the frame CPU floor: always the root process's main thread, any
/// recognized frame thread, and a child process's main thread when that child
/// itself owns a frame thread or is a browser content process.
fn select_frame_tids(
    pid: libc::pid_t,
    is_root: bool,
    tasks: &[(libc::pid_t, String)],
    extra: &[String],
) -> Vec<libc::pid_t> {
    let mut matched = Vec::new();
    let mut main_is_content = false;
    let mut has_main = false;
    for (tid, name) in tasks {
        if *tid == pid {
            has_main = true;
            main_is_content = content_main_thread(name);
        }
        if frame_thread_name(name, extra) {
            matched.push(*tid);
        }
    }
    let include_main = is_root || !matched.is_empty() || main_is_content;
    if include_main && has_main && !matched.contains(&pid) {
        matched.push(pid);
    }
    matched
}

/// Flutter engine threads are named "io.flutter[.N].ui" and
/// "io.flutter[.N].raster". Linux keeps only the first 15 bytes, so a raster
/// thread's name may be truncated.
fn flutter_frame_thread(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("io.flutter.") else {
        return false;
    };
    let rest = match rest.split_once('.') {
        Some((index, tail)) if !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()) => {
            tail
        }
        _ => rest,
    };
    rest == "ui" || (rest.len() >= 2 && "raster".starts_with(rest))
}

struct Worker {
    config: Config,
    topology: Option<Topology>,
    focused: Option<Process>,
    pending: Vec<(Process, Instant)>,
    /// Each demoted application and the processes its demotion moved.
    demoted: HashMap<Process, Vec<Process>>,
    frame_threads: HashMap<Process, (Instant, Vec<libc::pid_t>)>,
    boosting: bool,
    gpu: Option<GpuFloor>,
    /// When the current shell animation started, while one runs.
    animation: Option<Instant>,
    /// Whether a finger drags the shell.
    dragging: bool,
    /// Until when the GPU's shell floor outlasts the shell's last motion.
    animation_hold: Option<Instant>,
    uid: u32,
    own_pid: libc::pid_t,
    warned: bool,
    game: Option<Game>,
    last_exit_check: Option<Instant>,
}

impl Worker {
    fn new(config: Config) -> Self {
        Self {
            config,
            topology: None,
            focused: None,
            pending: Vec::new(),
            demoted: HashMap::new(),
            frame_threads: HashMap::new(),
            boosting: false,
            gpu: None,
            animation: None,
            dragging: false,
            animation_hold: None,
            // SAFETY: getuid has no arguments and cannot fail.
            uid: unsafe { libc::getuid() },
            own_pid: std::process::id() as libc::pid_t,
            warned: false,
            game: None,
            last_exit_check: None,
        }
    }

    fn run(mut self, receiver: Receiver<Event>) {
        if self.config.gpu {
            self.gpu = GpuFloor::discover();
            GPU_FLOOR.store(self.gpu.is_some(), Ordering::Relaxed);
        }
        if !self.config.cpu && self.gpu.is_none() {
            return;
        }
        CPU_HINTS.store(self.config.cpu, Ordering::Relaxed);
        loop {
            let event = match self.next_deadline() {
                Some(deadline) => {
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                }
                None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match event {
                Ok(event) => self.step(event),
                Err(RecvTimeoutError::Timeout) => {
                    self.expire();
                    self.update_gpu();
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn step(&mut self, event: Event) {
        let throttle_exit_check = match event {
            Event::Focus(pid) => {
                self.focus(pid);
                false
            }
            Event::Interaction => {
                self.interaction_started();
                false
            }
            Event::ShellMotion(motion) => {
                self.shell_motion(motion);
                false
            }
            Event::GameStart { key, pid } => {
                self.game_start(key, pid);
                false
            }
            Event::GameStop(key) => {
                self.game_stop(key);
                false
            }
            Event::GameThread { key, tid, counter } => {
                if let Some(game) = self.game.as_mut().filter(|game| game.key() == key) {
                    game.remote_thread(tid, counter);
                }
                true
            }
            Event::GameFrame {
                key,
                at,
                refresh,
                rate,
            } => {
                self.game_frame(key, at, refresh, rate);
                true
            }
            Event::GameReport(reply) => {
                // A question changes nothing: no expiry, no GPU step.
                let _ = reply.try_send(self.game.as_ref().map(Game::report));
                return;
            }
        };
        if throttle_exit_check {
            self.expire_at(Instant::now(), true);
        } else {
            self.expire();
        }
        self.update_gpu();
    }

    fn topology(&mut self) -> Topology {
        if let Some(topology) = self.topology {
            return topology;
        }
        let topology = Topology::detect();
        tracing::info!(
            little = %topology.little.map_or_else(|| "none".into(), |(mask, _)| cpu_affinity::cpu_list(&mask)),
            little_capacity = topology.little.map(|(_, capacity)| capacity),
            boost = self.boost_for(&topology),
            focus = self.config.focus,
            background_max = self.background_max_for(&topology),
            hold_ms = self.config.hold.as_millis() as u64,
            pin = self.config.pin && topology.pin_mask().is_some(),
            "semantic CPU hints active"
        );
        self.topology = Some(topology);
        topology
    }

    fn boost_for(&self, topology: &Topology) -> u32 {
        self.config.boost.unwrap_or_else(|| topology.big_floor())
    }

    fn background_max_for(&self, topology: &Topology) -> u32 {
        self.config
            .background_max
            .or(topology.little.map(|(_, capacity)| capacity))
            .unwrap_or(UTIL_MAX)
    }

    fn pin_mask(&self, topology: &Topology) -> Option<CpuSet> {
        self.config.pin.then(|| topology.pin_mask()).flatten()
    }

    /// The focused application's floor between interactions. The UI floor
    /// (`DENIAL_UI_CPU_MIN`, full capacity on the mobile shell) is for frames
    /// in flight and stays with the compositor's frame threads.
    fn idle_floor(&self) -> u32 {
        self.config.focus
    }

    fn interaction_deadline(&self) -> Instant {
        epoch() + Duration::from_millis(LAST_INPUT_MS.load(Ordering::SeqCst)) + self.config.hold
    }

    fn next_deadline(&self) -> Option<Instant> {
        let interaction = self.boosting.then(|| self.interaction_deadline());
        let demotion = self.pending.iter().map(|(_, due)| *due).min();
        // A looping animation past its limit no longer holds the floor and
        // needs no wakeup until it stops; an elapsed deadline would spin.
        let animation = self
            .animation
            .map(|start| start + ANIMATION_LIMIT)
            .filter(|limit| *limit > Instant::now());
        interaction
            .into_iter()
            .chain(demotion)
            .chain(animation)
            .chain(self.animation_hold)
            .min()
    }

    fn current_floor(&self, topology: &Topology) -> u32 {
        if self.boosting {
            self.boost_for(topology)
        } else {
            self.idle_floor()
        }
    }

    fn focus(&mut self, pid: Option<libc::pid_t>) {
        if !self.config.cpu {
            return;
        }
        let topology = self.topology();
        let next = pid
            .filter(|pid| *pid > 0 && *pid != self.own_pid && self.owned(*pid))
            .and_then(Process::identify);
        if next == self.focused {
            return;
        }
        if let Some(previous) = self.focused.take() {
            // Promote at once but demote lazily: a brief trip through the
            // shell or a dialog must not churn every thread of the app.
            self.apply_frame_floor(previous, 0);
            self.pending.retain(|(process, _)| *process != previous);
            self.pending
                .push((previous, Instant::now() + self.config.demote_delay));
        }
        let mut focused_floor = 0;
        if let Some(process) = next {
            self.pending.retain(|(pending, _)| *pending != process);
            // Restore background caps before raising the floor: the kernel
            // rejects sched_util_min > sched_util_max with EINVAL.
            self.restore_focused(process, &topology);
            let floor = self.current_floor(&topology);
            self.apply_frame_floor(process, floor);
            if self.boosting {
                focused_floor = floor;
            }
        }
        FOCUSED_FLOOR.store(focused_floor, Ordering::Relaxed);
        self.focused = next;
    }

    fn interaction_started(&mut self) {
        if self.boosting {
            return;
        }
        self.boosting = true;
        // The GPU first: a frame's GPU work starts later than its CPU work,
        // but a frequency change takes longer than a clamp.
        self.update_gpu();
        if self.config.cpu {
            let topology = self.topology();
            self.apply_floors(self.boost_for(&topology));
        }
    }

    fn game_start(&mut self, key: u64, pid: Option<libc::pid_t>) {
        if !self.config.cpu {
            return;
        }
        if self.game.as_ref().is_some_and(|game| game.key() == key) {
            return;
        }
        if let Some(previous) = self.game.as_ref().map(Game::key) {
            self.game_stop(previous);
        }
        let source = match pid {
            Some(pid) if pid > 0 && pid != self.own_pid && self.owned(pid) => Source::Native(pid),
            Some(_) => return,
            None => Source::Remote,
        };
        self.game = Some(Game::new(key, source));
    }

    fn game_stop(&mut self, key: u64) {
        let Some(mut game) = self.game.take_if(|game| game.key() == key) else {
            return;
        };
        let floors = game.release();
        match game.source() {
            Source::Native(pid) => {
                game.apply_native(&floors);
                // The application's own floor comes back.
                if let Some(process) = self.focused.filter(|process| process.pid == pid) {
                    let topology = self.topology();
                    let floor = self.current_floor(&topology);
                    self.apply_frame_floor(process, floor);
                }
            }
            Source::Remote => publish_remote(key, floors),
        }
    }

    fn game_frame(&mut self, key: u64, at: Instant, refresh: Duration, rate: Option<Duration>) {
        let Some(game) = self.game.as_mut().filter(|game| game.key() == key) else {
            return;
        };
        let Some(floors) = game.frame(at, refresh, rate) else {
            return;
        };
        match game.source() {
            Source::Native(_) => game.apply_native(&floors),
            Source::Remote => publish_remote(key, floors),
        }
    }

    fn shell_motion(&mut self, motion: ShellMotion) {
        let moved = self.animation.is_some() || self.dragging;
        self.dragging = motion == ShellMotion::Dragged;
        self.animation = (motion == ShellMotion::Animated).then(Instant::now);
        self.animation_hold =
            (moved && motion == ShellMotion::Still).then(|| Instant::now() + ANIMATION_HOLD);
    }

    /// Holds the GPU floor while the shell moves (a drag for as long as input
    /// arrives, an animation up to [`ANIMATION_LIMIT`], and [`ANIMATION_HOLD`]
    /// after either) or during other unpaced input and its hold.
    fn update_gpu(&mut self) {
        let Some(gpu) = &mut self.gpu else {
            return;
        };
        let now = Instant::now();
        self.animation_hold = self.animation_hold.filter(|until| *until > now);
        let shell = self
            .animation
            .is_some_and(|start| now < start + ANIMATION_LIMIT)
            || (self.dragging && self.boosting)
            || self.animation_hold.is_some();
        if shell || (self.boosting && !PACED.load(Ordering::Relaxed)) {
            gpu.raise();
        } else {
            gpu.lower();
        }
    }

    fn apply_floors(&mut self, floor: u32) {
        self.apply_compositor_floor(floor);
        if let Some(process) = self.focused {
            self.apply_frame_floor(process, floor);
            FOCUSED_FLOOR.store(if self.boosting { floor } else { 0 }, Ordering::Relaxed);
        }
    }

    fn expire(&mut self) {
        self.expire_at(Instant::now(), false);
    }

    fn expire_at(&mut self, now: Instant, throttle_exit_check: bool) {
        if self.boosting && self.interaction_deadline() <= now {
            // Input can race with this transition. An input thread stores its
            // timestamp before it swaps INTERACTING. If the swap comes first
            // and still reads true, the re-check below sees the new timestamp
            // and keeps the boost. Otherwise the swap reads false and queues a
            // fresh Interaction event.
            INTERACTING.store(false, Ordering::SeqCst);
            if self.interaction_deadline() > now {
                INTERACTING.store(true, Ordering::SeqCst);
            } else {
                self.boosting = false;
                if self.config.cpu {
                    self.apply_floors(self.idle_floor());
                }
            }
        }
        if self.pending.iter().any(|(_, due)| *due <= now) {
            let topology = self.topology();
            let (due, waiting) = std::mem::take(&mut self.pending)
                .into_iter()
                .partition::<Vec<_>, _>(|(_, due)| *due <= now);
            self.pending = waiting;
            for (process, _) in due {
                if Some(process) != self.focused && process.alive() {
                    self.demote(process, &topology);
                }
            }
        }
        let check_exited = !throttle_exit_check
            || self
                .last_exit_check
                .is_none_or(|last| now.saturating_duration_since(last) >= self.config.demote_delay);
        if check_exited {
            self.last_exit_check = Some(now);
            self.release_exited();
        }
    }

    fn owned(&self, pid: libc::pid_t) -> bool {
        fs::metadata(format!("/proc/{pid}")).is_ok_and(|meta| meta.uid() == self.uid)
    }

    fn apply_compositor_floor(&mut self, floor: u32) {
        let registered = super::PRIORITY_THREAD_IDS
            .iter()
            .map(|slot| slot.load(Ordering::Acquire))
            .filter(|tid| *tid > 0);
        // The driver's submit queue is unregistered but submits every frame.
        let drivers = threads(self.own_pid)
            .into_iter()
            .filter(|(_, name)| name.contains(":gdrv"))
            .map(|(tid, _)| tid);
        for tid in registered.chain(drivers).collect::<Vec<_>>() {
            // A realtime compositor thread already fits only the CPUs that
            // its realtime clamp default allows. An explicit floor would
            // replace that default, so leave it to the platform policy.
            if let Some(current) = get_attr(tid)
                && current.sched_policy as libc::c_int == libc::SCHED_OTHER
            {
                let result = set_clamp_with_attr(tid, &current, Some(floor), None, true);
                self.report(result, tid, "compositor frame thread");
            }
        }
    }

    fn scan_frame_tids(&self, process: Process) -> Vec<libc::pid_t> {
        let mut procs = ProcessTree::new();
        let mut tids = Vec::new();
        for pid in self.subtree(&mut procs, process.pid) {
            if self.game.as_ref().is_some_and(|game| game.owns(pid)) {
                continue;
            }
            let tasks = threads(pid);
            tids.extend(select_frame_tids(
                pid,
                pid == process.pid,
                &tasks,
                &self.config.extra_names,
            ));
        }
        tids
    }

    fn apply_tids_floor(&mut self, tids: &[libc::pid_t], floor: u32) -> bool {
        let mut exited = false;
        for &tid in tids {
            // Leave realtime, deadline, batch and idle threads to the policy
            // their owner chose.
            let Some(current) = get_attr(tid) else {
                exited = true;
                continue;
            };
            if current.sched_policy as libc::c_int != libc::SCHED_OTHER {
                continue;
            }
            let result = set_clamp_with_attr(tid, &current, Some(floor), None, true);
            exited |= result
                .as_ref()
                .is_err_and(|error| error.raw_os_error() == Some(libc::ESRCH));
            self.report(result, tid, "application frame thread");
        }
        exited
    }

    fn apply_frame_floor(&mut self, process: Process, floor: u32) {
        // A game's threads have the floors its frames demand.
        if self
            .game
            .as_ref()
            .is_some_and(|game| game.owns(process.pid))
        {
            return;
        }
        let now = Instant::now();
        self.frame_threads
            .retain(|_, (scanned, _)| now.duration_since(*scanned) < FRAME_THREAD_REFRESH);
        if !process.alive() {
            self.frame_threads.remove(&process);
            return;
        }
        let (from_cache, scanned, tids) = match self.frame_threads.remove(&process) {
            Some((scanned, tids)) => (true, scanned, tids),
            None => (false, now, self.scan_frame_tids(process)),
        };
        let exited = self.apply_tids_floor(&tids, floor);
        if !exited {
            self.frame_threads.insert(process, (scanned, tids));
        } else if from_cache && process.alive() {
            // A cached thread exited (ESRCH): rescan once immediately so newly
            // spawned replacement frame threads receive the floor right away.
            let fresh_tids = self.scan_frame_tids(process);
            let fresh_exited = self.apply_tids_floor(&fresh_tids, floor);
            if !fresh_exited {
                self.frame_threads.insert(process, (now, fresh_tids));
            }
        }
        tracing::debug!(pid = process.pid, floor, "applied frame-thread CPU floor");
    }

    fn demote(&mut self, process: Process, topology: &Topology) {
        let maximum = self.background_max_for(topology);
        let pin = self.pin_mask(topology);
        if maximum >= UTIL_MAX && pin.is_none() {
            return;
        }
        let mut procs = ProcessTree::new();
        // The focused application keeps its domain even when it descends
        // from the one leaving focus, as a game its launcher started does.
        let focused = self
            .focused
            .map(|focused| self.subtree(&mut procs, focused.pid))
            .unwrap_or_default()
            .into_iter()
            .collect::<HashSet<_>>();
        let mut members = Vec::new();
        let mut capped = 0usize;
        let mut pinned = 0usize;
        for pid in self.subtree(&mut procs, process.pid) {
            if focused.contains(&pid) {
                continue;
            }
            let moved = capped + pinned;
            for tid in thread_ids(pid) {
                let Some(attr) = get_attr(tid) else { continue };
                let policy = attr.sched_policy as libc::c_int;
                if !matches!(
                    policy,
                    libc::SCHED_OTHER | libc::SCHED_BATCH | libc::SCHED_IDLE
                ) {
                    continue;
                }
                if maximum < UTIL_MAX {
                    // The kernel rejects a maximum below the current minimum.
                    let minimum = (attr.sched_util_min > maximum).then_some(0);
                    // No reset-on-fork here: threads created while the
                    // application is in the background inherit the cap.
                    let result = set_clamp(tid, minimum, Some(maximum), false);
                    capped += usize::from(result.is_ok());
                    self.report(result, tid, "background thread");
                }
                if let (Some(little), Some(task)) = (pin, Pid::from_raw(tid))
                    // Only threads still using the whole domain: never
                    // override an affinity the application chose itself.
                    && sched_getaffinity(Some(task)).is_ok_and(|mask| mask == topology.domain)
                    && sched_setaffinity(Some(task), &little).is_ok()
                {
                    pinned += 1;
                }
            }
            if capped + pinned > moved
                && let Some(member) = Process::identify(pid)
            {
                members.push(member);
            }
        }
        self.demoted.insert(process, members);
        tracing::debug!(
            pid = process.pid,
            capped,
            pinned,
            maximum,
            "moved unfocused application to the little CPUs"
        );
    }

    /// Gives the focused application the whole domain back: itself and its
    /// descendants, wherever their demotion came from. An application
    /// demoted on its own also gets back the processes that have since left
    /// its tree.
    fn restore_focused(&mut self, process: Process, topology: &Topology) {
        if self.demoted.is_empty() {
            return;
        }
        let mut procs = ProcessTree::new();
        // Only processes a demotion moved, or that they started since, which
        // inherited its affinity; the rest of the tree has nothing to undo.
        let demoted_seeds = self
            .demoted
            .iter()
            .flat_map(|(root, members)| {
                std::iter::once(root.pid).chain(members.iter().map(|member| member.pid))
            })
            .collect::<Vec<_>>();
        let mut moved = HashSet::new();
        for pid in demoted_seeds {
            moved.extend(self.subtree(&mut procs, pid));
        }
        let mut pids = self
            .subtree(&mut procs, process.pid)
            .into_iter()
            .filter(|pid| moved.contains(pid))
            .collect::<HashSet<_>>();
        let roots = self
            .demoted
            .keys()
            .filter(|root| pids.contains(&root.pid))
            .copied()
            .collect::<Vec<_>>();
        for root in roots {
            let members = self.demoted.remove(&root).unwrap_or_default();
            for member in members.into_iter().filter(Process::alive) {
                pids.extend(self.subtree(&mut procs, member.pid));
            }
        }
        // What the focused application took over from another one's
        // demotion is no longer that one's to restore.
        for members in self.demoted.values_mut() {
            members.retain(|member| !pids.contains(&member.pid));
        }
        self.restore(&pids, topology);
        tracing::debug!(pid = process.pid, "restored focused application CPU domain");
    }

    /// A demoted application that exits leaves the processes it moved
    /// behind, such as a build its terminal detached. Nothing would restore
    /// them any more, so they get the whole domain back now.
    fn release_exited(&mut self) {
        if self.demoted.is_empty() {
            return;
        }
        let exited = self
            .demoted
            .keys()
            .filter(|root| !root.alive())
            .copied()
            .collect::<Vec<_>>();
        if exited.is_empty() {
            return;
        }
        let mut procs = ProcessTree::new();
        let mut pids = HashSet::new();
        for root in exited {
            let members = self.demoted.remove(&root).unwrap_or_default();
            for member in members.into_iter().filter(Process::alive) {
                pids.extend(self.subtree(&mut procs, member.pid));
            }
        }
        if !pids.is_empty() {
            let topology = self.topology();
            self.restore(&pids, &topology);
        }
    }

    /// Undoes a demotion on these processes' threads: only the values a
    /// demotion sets, never a cap or an affinity the application chose.
    fn restore(&mut self, pids: &HashSet<libc::pid_t>, topology: &Topology) {
        let maximum = self.background_max_for(topology);
        let pin = self.pin_mask(topology);
        for &pid in pids {
            for tid in thread_ids(pid) {
                if maximum < UTIL_MAX
                    && get_attr(tid).is_some_and(|attr| attr.sched_util_max == maximum)
                {
                    let result = set_clamp(tid, None, Some(UTIL_MAX), false);
                    self.report(result, tid, "restored thread");
                }
                if let (Some(little), Some(task)) = (pin, Pid::from_raw(tid))
                    && sched_getaffinity(Some(task)).is_ok_and(|mask| mask == little)
                {
                    let _ = sched_setaffinity(Some(task), &topology.domain);
                }
            }
        }
    }

    /// Returns the process and its same-user descendants, such as browser
    /// content processes or a terminal's jobs. The walk is bounded and cycle-safe
    /// so a fork storm or PID reuse race cannot stall the worker.
    fn subtree(&self, procs: &mut ProcessTree<'_>, root: libc::pid_t) -> Vec<libc::pid_t> {
        walk_subtree(
            root,
            MAX_TREE_PROCESSES,
            |pid| pid != self.own_pid && self.owned(pid),
            |pid| procs.children_of(pid),
        )
    }

    fn report(&mut self, result: io::Result<()>, tid: libc::pid_t, role: &'static str) {
        match result {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {}
            Err(error) if !self.warned => {
                self.warned = true;
                tracing::warn!(
                    %error,
                    tid,
                    role,
                    "could not apply a semantic CPU hint; further failures are logged at debug level"
                );
            }
            Err(error) => tracing::debug!(%error, tid, role, "could not apply a semantic CPU hint"),
        }
    }
}

/// Lazily discovers direct child processes via `/proc/<pid>/task/*/children`,
/// falling back to a single full `/proc` scan only when procfs lacks
/// `CONFIG_PROC_CHILDREN` (`ENOENT` on an existing task) or denies access
/// (`EACCES`).
struct ProcessTree<'a> {
    proc_root: &'a Path,
    cache: HashMap<libc::pid_t, Vec<libc::pid_t>>,
    fallback: Option<HashMap<libc::pid_t, Vec<libc::pid_t>>>,
}

impl ProcessTree<'static> {
    fn new() -> Self {
        Self::with_proc_root(Path::new("/proc"))
    }
}

impl<'a> ProcessTree<'a> {
    fn with_proc_root(proc_root: &'a Path) -> Self {
        Self {
            proc_root,
            cache: HashMap::new(),
            fallback: None,
        }
    }

    #[cfg(test)]
    fn used_fallback(&self) -> bool {
        self.fallback.is_some()
    }

    fn children_of(&mut self, pid: libc::pid_t) -> Vec<libc::pid_t> {
        if let Some(fallback) = self.fallback.as_ref() {
            return fallback.get(&pid).cloned().unwrap_or_default();
        }
        if let Some(cached) = self.cache.get(&pid) {
            return cached.clone();
        }
        match read_direct_children_from(self.proc_root, pid) {
            Ok(children) => {
                self.cache.insert(pid, children.clone());
                children
            }
            Err(ChildrenLookupError::FallbackRequired) => {
                let full = scan_all_process_children_from(self.proc_root);
                let result = full.get(&pid).cloned().unwrap_or_default();
                self.fallback = Some(full);
                result
            }
        }
    }
}

fn walk_subtree(
    root: libc::pid_t,
    max_processes: usize,
    mut include: impl FnMut(libc::pid_t) -> bool,
    mut children_of: impl FnMut(libc::pid_t) -> Vec<libc::pid_t>,
) -> Vec<libc::pid_t> {
    let mut tree = Vec::new();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    if root > 0 && visited.insert(root) {
        queue.push_back(root);
    }
    while let Some(pid) = queue.pop_front() {
        if tree.len() >= max_processes {
            break;
        }
        if !include(pid) {
            continue;
        }
        tree.push(pid);
        if tree.len() >= max_processes {
            break;
        }
        for child in children_of(pid) {
            if child > 0 && visited.insert(child) {
                queue.push_back(child);
            }
        }
    }
    tree
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChildrenReadDisposition {
    SkipExited,
    Fallback,
}

fn classify_children_read_error(
    error: &io::Error,
    task_dir_exists: impl FnOnce() -> bool,
) -> ChildrenReadDisposition {
    if error.raw_os_error() == Some(libc::ESRCH) {
        return ChildrenReadDisposition::SkipExited;
    }
    if error.kind() == io::ErrorKind::NotFound && !task_dir_exists() {
        return ChildrenReadDisposition::SkipExited;
    }
    ChildrenReadDisposition::Fallback
}

fn parse_children(contents: &str) -> Vec<libc::pid_t> {
    contents
        .split_whitespace()
        .filter_map(|token| token.parse::<libc::pid_t>().ok())
        .filter(|&pid| pid > 0)
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChildrenLookupError {
    FallbackRequired,
}

/// Reads direct child PIDs across every thread's `/proc/<pid>/task/<tid>/children`.
/// Exited processes or threads (`ESRCH`, or `ENOENT` after the task directory
/// vanishes) are skipped without triggering a full `/proc` scan.
fn read_direct_children_from(
    proc_root: &Path,
    pid: libc::pid_t,
) -> Result<Vec<libc::pid_t>, ChildrenLookupError> {
    let task_dir = proc_root.join(pid.to_string()).join("task");
    let tasks = match fs::read_dir(&task_dir) {
        Ok(tasks) => tasks,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            return Ok(Vec::new());
        }
        Err(_) => return Err(ChildrenLookupError::FallbackRequired),
    };

    let mut children = Vec::new();
    for entry in tasks {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) =>
            {
                continue;
            }
            Err(_) => return Err(ChildrenLookupError::FallbackRequired),
        };
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<libc::pid_t>().ok())
            .is_none()
        {
            continue;
        }
        let task_path = entry.path();
        match fs::read_to_string(task_path.join("children")) {
            Ok(contents) => children.extend(parse_children(&contents)),
            Err(error) => match classify_children_read_error(&error, || {
                fs::metadata(&task_path).is_ok()
            }) {
                ChildrenReadDisposition::SkipExited => continue,
                ChildrenReadDisposition::Fallback => {
                    return Err(ChildrenLookupError::FallbackRequired);
                }
            },
        }
    }
    Ok(children)
}

/// Fallback full `/proc` scan used only when `/proc/<pid>/task/<tid>/children`
/// is unavailable (kernels without `CONFIG_PROC_CHILDREN`) or restricted.
fn scan_all_process_children_from(proc_root: &Path) -> HashMap<libc::pid_t, Vec<libc::pid_t>> {
    let mut children: HashMap<libc::pid_t, Vec<libc::pid_t>> = HashMap::new();
    let Ok(entries) = fs::read_dir(proc_root) else {
        return children;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<libc::pid_t>().ok())
            .filter(|&pid| pid > 0)
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some((_, fields)) = parse_stat(&stat) {
            children.entry(fields.ppid).or_default().push(pid);
        }
    }
    children
}

/// The live threads of `pid`.
///
/// The kernel cuts a listing of `/proc/PID/task` short when a thread exits
/// while it is read, and leaves out live threads that come after it. So the
/// process's own count follows each reading: the threads found that still
/// exist after it were all in that count, and when they make it up none is
/// missing. Until then the next reading adds what it finds.
pub(super) fn thread_ids(pid: libc::pid_t) -> Vec<libc::pid_t> {
    let mut found = Vec::new();
    for _ in 0..THREAD_LISTING_READS {
        found.append(&mut listed_thread_ids(pid));
        found.sort_unstable();
        found.dedup();
        let count = thread_count(pid);
        found.retain(|&tid| thread_exists(pid, tid));
        if count.is_none_or(|count| found.len() >= count) {
            break;
        }
    }
    found
}

fn thread_count(pid: libc::pid_t) -> Option<usize> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(parse_stat(&stat)?.1.threads)
}

/// One reading of `/proc/PID/task`, which may lack live threads.
fn listed_thread_ids(pid: libc::pid_t) -> Vec<libc::pid_t> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter_map(|task| task.file_name().to_str()?.parse().ok())
        .collect()
}

fn thread_exists(pid: libc::pid_t, tid: libc::pid_t) -> bool {
    // SAFETY: signal 0 is never delivered; tgkill only looks the thread up.
    let result = unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, 0) };
    result == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn threads(pid: libc::pid_t) -> Vec<(libc::pid_t, String)> {
    thread_ids(pid)
        .into_iter()
        .filter_map(|tid| {
            let name = fs::read_to_string(format!("/proc/{pid}/task/{tid}/comm")).ok()?;
            Some((tid, name.trim_end().to_owned()))
        })
        .collect()
}

pub(super) fn policy(tid: libc::pid_t) -> Option<libc::c_int> {
    get_attr(tid).map(|attr| attr.sched_policy as libc::c_int)
}

fn get_attr(tid: libc::pid_t) -> Option<SchedAttr> {
    let mut attr = SchedAttr::default();
    let size = std::mem::size_of::<SchedAttr>() as u32;
    // SAFETY: attr is a writable sched_attr of the advertised size.
    let result = unsafe { libc::syscall(libc::SYS_sched_getattr, tid, &mut attr, size, 0) };
    (result == 0).then_some(attr)
}

/// Updates a thread's utilization clamps without touching its policy, nice
/// value or priority. With `reset_on_fork`, an ordinary thread also gains
/// SCHED_RESET_ON_FORK, so threads it creates later start without the floor.
/// Other threads keep the reset state they already have.
pub(super) fn set_clamp(
    tid: libc::pid_t,
    minimum: Option<u32>,
    maximum: Option<u32>,
    reset_on_fork: bool,
) -> io::Result<()> {
    if reset_on_fork {
        let current = get_attr(tid).ok_or_else(io::Error::last_os_error)?;
        set_clamp_with_attr(tid, &current, minimum, maximum, true)
    } else {
        apply_clamp(tid, minimum, maximum, None)
    }
}

fn set_clamp_with_attr(
    tid: libc::pid_t,
    current: &SchedAttr,
    minimum: Option<u32>,
    maximum: Option<u32>,
    reset_on_fork: bool,
) -> io::Result<()> {
    let policy = current.sched_policy as libc::c_int;
    let already_reset = current.sched_flags & libc::SCHED_FLAG_RESET_ON_FORK as u64 != 0;
    let reset_policy = (reset_on_fork && !already_reset && policy == libc::SCHED_OTHER)
        .then_some(current.sched_policy);
    apply_clamp(tid, minimum, maximum, reset_policy)
}

fn apply_clamp(
    tid: libc::pid_t,
    minimum: Option<u32>,
    maximum: Option<u32>,
    reset_policy: Option<u32>,
) -> io::Result<()> {
    let mut attr = SchedAttr {
        size: std::mem::size_of::<SchedAttr>() as u32,
        ..SchedAttr::default()
    };
    let mut flags = libc::SCHED_FLAG_KEEP_PARAMS as u64;
    if let Some(policy) = reset_policy {
        // Setting RESET_ON_FORK needs an explicit policy. KEEP_PARAMS still
        // keeps the thread's nice value, read at the time of the call.
        attr.sched_policy = policy;
        flags |= libc::SCHED_FLAG_RESET_ON_FORK as u64;
    } else {
        // KEEP_POLICY also keeps the current reset-on-fork state.
        flags |= libc::SCHED_FLAG_KEEP_POLICY as u64;
    }
    if let Some(minimum) = minimum {
        flags |= libc::SCHED_FLAG_UTIL_CLAMP_MIN as u64;
        attr.sched_util_min = minimum.min(UTIL_MAX);
    }
    if let Some(maximum) = maximum {
        flags |= libc::SCHED_FLAG_UTIL_CLAMP_MAX as u64;
        attr.sched_util_max = maximum.min(UTIL_MAX);
    }
    attr.sched_flags = flags;
    // SAFETY: attr is initialized and outlives the syscall. tid selects one
    // task, which the kernel checks against this process's credentials.
    if unsafe { libc::syscall(libc::SYS_sched_setattr, tid, &attr, 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_toolkit_frame_threads_including_truncated_names() {
        let extra = vec!["MyRender".to_owned()];
        for name in [
            "io.flutter.ui",
            "io.flutter.rast",
            "io.flutter.1.ui",
            "io.flutter.1.ra",
            "firefox:gdrv0",
            "browser :gdrv0",
            "deniald:gdrv0",
            "Renderer",
            "Compositor",
            "WRRende~ckend#0",
            "WRScene~ilder#0",
            "wayland-proxy",
            "QSGRenderThread",
            "MyRender",
        ] {
            assert!(frame_thread_name(name, &extra), "{name}");
        }
        for name in [
            "io.flutter.io",
            "io.flutter.plat",
            "io.flutter.1.io",
            "io.flutter.r",
            "io.worker.1",
            "gdrv0",
            "DartWorker",
            "WRScene~derLP#0",
            "WRWorkerLP#0",
            "page",
            "firefox",
        ] {
            assert!(!frame_thread_name(name, &extra), "{name}");
        }
    }

    #[test]
    fn selects_frame_and_content_threads_without_boosting_unrelated_children() {
        let extra = Vec::new();
        // Root process always gets its main thread plus recognized frame threads.
        let root_tasks = vec![
            (100, "browser".to_owned()),
            (101, "wayland-proxy".to_owned()),
            (102, "worker".to_owned()),
        ];
        assert_eq!(
            select_frame_tids(100, true, &root_tasks, &extra),
            [101, 100]
        );

        // A child process owning frame threads (such as embedded firefox-bin)
        // gets those frame threads and its own main thread, not background pools.
        let gecko_tasks = vec![
            (200, "firefox-bin".to_owned()),
            (201, "Renderer".to_owned()),
            (202, "WRRende~ckend#0".to_owned()),
            (203, "WRScene~ilder#0".to_owned()),
            (204, "WRScene~derLP#0".to_owned()),
            (205, "Compositor".to_owned()),
            (206, "firefox:gdrv0".to_owned()),
            (207, "Timer".to_owned()),
        ];
        assert_eq!(
            select_frame_tids(200, false, &gecko_tasks, &extra),
            [201, 202, 203, 205, 206, 200]
        );

        // A browser content child gets only its main thread.
        let content_tasks = vec![
            (300, "Isolated Web Co".to_owned()),
            (301, "Timer".to_owned()),
            (302, "TaskCon~ller #0".to_owned()),
        ];
        assert_eq!(select_frame_tids(300, false, &content_tasks, &extra), [300]);

        // Unrelated child processes (such as a terminal's job) get nothing.
        let job_tasks = vec![(400, "rustc".to_owned()), (401, "rayon-0".to_owned())];
        assert!(select_frame_tids(400, false, &job_tasks, &extra).is_empty());
    }

    #[test]
    fn a_looping_animation_past_its_limit_schedules_no_wakeup() {
        let mut worker = Worker::new(Config::from_lookup(|_| None));
        worker.shell_motion(ShellMotion::Animated);
        assert!(worker.next_deadline().is_some());
        worker.animation = Some(Instant::now() - ANIMATION_LIMIT);
        assert_eq!(worker.next_deadline(), None);
        worker.shell_motion(ShellMotion::Still);
        assert!(
            worker
                .next_deadline()
                .is_some_and(|hold| hold > Instant::now())
        );
    }

    #[test]
    fn parses_stat_with_spaces_and_parentheses_in_the_name() {
        let stat = "4242 (Web (Content) x) S 17 4242 4242 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 9 0 123456 0 0";
        let (comm, fields) = parse_stat(stat).unwrap();
        assert_eq!(comm, "Web (Content) x");
        assert_eq!(fields.ppid, 17);
        assert_eq!(fields.threads, 9);
        assert_eq!(fields.start, 123456);
    }

    #[test]
    fn parse_stat_handles_boundaries_and_malformed_input() {
        // Exactly 20 fields after ')': index 1 (ppid) and index 19 (start).
        let exact = "7 (a) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 99999";
        let (comm, fields) = parse_stat(exact).unwrap();
        assert_eq!(comm, "a");
        assert_eq!(fields.ppid, 1);
        assert_eq!(fields.start, 99999);

        let empty_comm = "7 () R 42 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 555";
        let (comm, fields) = parse_stat(empty_comm).unwrap();
        assert_eq!(comm, "");
        assert_eq!(fields.ppid, 42);
        assert_eq!(fields.start, 555);

        for invalid in [
            // Truncated to 19 fields after ')': missing start time (index 19).
            "7 (a) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18",
            // Missing or inverted parentheses.
            "7 a R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 99999",
            "7 )a( R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 99999",
            // Non-numeric ppid or start time.
            "7 (a) R nope 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 99999",
            "7 (a) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 nope",
        ] {
            assert!(parse_stat(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn thread_ids_lists_this_process_threads() {
        let pid = std::process::id() as libc::pid_t;
        // SAFETY: gettid has no arguments and cannot fail.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;
        assert!(thread_ids(pid).contains(&tid));
    }

    /// Threads list themselves while older ones exit, where the kernel leaves
    /// a newer one out of some readings.
    #[test]
    fn thread_ids_keeps_live_threads_while_older_ones_exit() {
        fn round(pid: libc::pid_t) -> bool {
            std::thread::scope(|scope| {
                for step in 0..6 {
                    scope.spawn(move || {
                        let started = Instant::now();
                        while started.elapsed() < Duration::from_micros(60 + 15 * step) {
                            std::hint::spin_loop();
                        }
                    });
                }
                let asking = scope.spawn(|| {
                    // SAFETY: gettid has no arguments and cannot fail.
                    let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;
                    (0..12).all(|_| thread_ids(pid).contains(&tid))
                });
                asking.join().unwrap()
            })
        }

        let pid = std::process::id() as libc::pid_t;
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| assert!((0..60).all(|_| round(pid))));
            }
        });
    }

    #[test]
    fn a_report_names_the_game_and_changes_nothing() {
        let _ = epoch();
        let mut worker = Worker::new(Config::from_lookup(|key| match key {
            "DENIAL_GPU_HINTS" => Some("0".to_owned()),
            _ => None,
        }));
        let report = |worker: &mut Worker| {
            let (reply, answer) = mpsc::sync_channel(1);
            worker.step(Event::GameReport(reply));
            answer.try_recv().expect("the worker answers at once")
        };
        assert_eq!(report(&mut worker), None);
        worker.step(Event::GameStart {
            key: 9_001,
            pid: None,
        });
        let checked = worker.last_exit_check;
        assert_eq!(
            report(&mut worker),
            Some(GameReport {
                key: 9_001,
                pid: None,
                clamps: Vec::new(),
            })
        );
        assert_eq!(worker.last_exit_check, checked);
        worker.step(Event::GameStop(9_001));
        assert_eq!(report(&mut worker), None);
    }

    #[test]
    fn exit_check_is_throttled_on_game_events_by_configured_demote_delay() {
        let _ = epoch();
        let current = Process::identify(std::process::id() as libc::pid_t).unwrap();
        let exited = Process {
            pid: current.pid,
            start: current.start.wrapping_add(1),
        };
        assert!(!exited.alive());

        // Configured demote delay longer than DEFAULT_DEMOTE_DELAY (5000 ms vs 2000 ms).
        let mut worker = Worker::new(Config::from_lookup(|key| match key {
            "DENIAL_CPU_HINTS" => Some("0".to_owned()),
            "DENIAL_GPU_HINTS" => Some("0".to_owned()),
            "DENIAL_CPU_HINTS_HOLD_MS" => Some("0".to_owned()),
            "DENIAL_CPU_HINTS_DEMOTE_MS" => Some("5000".to_owned()),
            _ => None,
        }));
        assert_eq!(worker.config.demote_delay, Duration::from_millis(5000));

        worker.expire();
        let t0 = worker.last_exit_check.unwrap();
        worker.demoted.insert(exited, Vec::new());
        worker.pending.push((exited, t0));
        worker.boosting = true;

        // High-frequency GameFrame throttles release_exited() while still
        // expiring interaction boost and pending demotions.
        worker.step(Event::GameFrame {
            key: 1,
            at: Instant::now(),
            refresh: Duration::from_millis(16),
            rate: None,
        });
        assert!(!worker.boosting);
        assert!(worker.pending.is_empty());
        assert!(worker.demoted.contains_key(&exited));

        // GameThread is likewise throttled.
        worker.step(Event::GameThread {
            key: 1,
            tid: 1,
            counter: None,
        });
        assert!(worker.demoted.contains_key(&exited));

        // Past DEFAULT_DEMOTE_DELAY (2000 ms) but still below configured 5000 ms.
        worker.expire_at(t0 + Duration::from_millis(2500), true);
        assert!(worker.demoted.contains_key(&exited));

        // Reaching configured demote_delay triggers release_exited().
        worker.expire_at(t0 + Duration::from_millis(5000), true);
        assert!(worker.demoted.is_empty());

        // Non-game events such as GameStop release exited processes immediately.
        worker.demoted.insert(exited, Vec::new());
        worker.last_exit_check = Some(Instant::now());
        worker.step(Event::GameStop(1));
        assert!(worker.demoted.is_empty());

        // Configured demote delay shorter than DEFAULT_DEMOTE_DELAY (50 ms vs 2000 ms).
        let mut short_worker = Worker::new(Config::from_lookup(|key| match key {
            "DENIAL_CPU_HINTS" => Some("0".to_owned()),
            "DENIAL_GPU_HINTS" => Some("0".to_owned()),
            "DENIAL_CPU_HINTS_DEMOTE_MS" => Some("50".to_owned()),
            _ => None,
        }));
        assert_eq!(short_worker.config.demote_delay, Duration::from_millis(50));
        short_worker.expire();
        let t1 = short_worker.last_exit_check.unwrap();
        short_worker.demoted.insert(exited, Vec::new());
        short_worker.expire_at(t1 + Duration::from_millis(49), true);
        assert!(short_worker.demoted.contains_key(&exited));
        short_worker.expire_at(t1 + Duration::from_millis(50), true);
        assert!(short_worker.demoted.is_empty());
    }

    #[test]
    fn configuration_defaults_and_validation() {
        let config = Config::from_lookup(|_| None);
        assert!(config.cpu && config.gpu);
        assert_eq!(config.boost, None);
        assert_eq!(config.focus, DEFAULT_FOCUS_MINIMUM);
        assert_eq!(config.background_max, None);
        assert_eq!(config.hold, DEFAULT_HOLD);
        assert_eq!(config.demote_delay, DEFAULT_DEMOTE_DELAY);
        assert!(config.pin);
        let config = Config::from_lookup(|key| {
            Some(
                match key {
                    "DENIAL_GPU_HINTS" => "0",
                    "DENIAL_CPU_HINTS_BOOST" => "900",
                    "DENIAL_CPU_HINTS_FOCUS" => "2048",
                    "DENIAL_CPU_HINTS_BACKGROUND_MAX" => "400",
                    "DENIAL_CPU_HINTS_HOLD_MS" => "250",
                    "DENIAL_CPU_HINTS_PIN" => "0",
                    "DENIAL_CPU_HINTS_THREADS" => " Paint , ,Compositor",
                    _ => return None,
                }
                .to_owned(),
            )
        });
        assert!(config.cpu && !config.gpu);
        assert_eq!(config.boost, Some(900));
        assert_eq!(
            config.focus, DEFAULT_FOCUS_MINIMUM,
            "out-of-range value falls back"
        );
        assert_eq!(config.background_max, Some(400));
        assert_eq!(config.hold, Duration::from_millis(250));
        assert!(!config.pin);
        assert_eq!(config.extra_names, ["Paint", "Compositor"]);
    }

    #[test]
    fn floors_and_pinning_follow_the_little_tier() {
        let domain = cpu_affinity::parse_list("0-7").unwrap();
        let little_cpus = cpu_affinity::parse_list("0-5").unwrap();
        let capacities = (0..8)
            .map(|cpu| (cpu, if cpu < 6 { 762 } else { 1024 }))
            .collect::<Vec<_>>();
        let topology = Topology::from_capacities(domain, &capacities, None);
        assert_eq!(topology.little, Some((little_cpus, 762)));
        assert_eq!(topology.big_floor(), 763);
        assert_eq!(topology.pin_mask(), Some(little_cpus));

        // A domain that already excludes the big CPUs has nothing to pin.
        let narrow = Topology::from_capacities(little_cpus, &capacities[..6], None);
        assert!(narrow.little.is_none());
        assert_eq!(narrow.pin_mask(), None);

        let uniform = (0..8).map(|cpu| (cpu, 1024)).collect::<Vec<_>>();
        let topology = Topology::from_capacities(domain, &uniform, None);
        assert!(topology.little.is_none());
        assert_eq!(topology.big_floor(), HOMOGENEOUS_BOOST);
        assert_eq!(topology.pin_mask(), None);

        // An explicit map supplies the tiers when capacities are uniform, but
        // a floor cannot leave a tier the kernel rates at full capacity.
        let groups = Groups::new(
            domain,
            cpu_affinity::parse_list("6-7").unwrap(),
            little_cpus,
        )
        .unwrap();
        let topology = Topology::from_capacities(domain, &uniform, Some(groups));
        assert!(topology.little.is_none());
        let topology = Topology::from_capacities(domain, &capacities, Some(groups));
        assert_eq!(topology.little, Some((little_cpus, 762)));
    }

    /// A shell running `sleep` as its child, as an application with a job.
    struct App {
        shell: std::process::Child,
        root: Process,
        job: Process,
    }

    impl App {
        fn start() -> Self {
            let shell = std::process::Command::new("sh")
                .args(["-c", "sleep 30 & wait"])
                .spawn()
                .expect("sh starts");
            let pid = shell.id() as libc::pid_t;
            let deadline = Instant::now() + Duration::from_secs(5);
            // Where /proc hides other users' processes (hidepid, as on the
            // builder), a live process reads as missing for some microseconds
            // while it starts a program. Once the job is `sleep`, both the
            // shell and the job have done that.
            let started = |name: &str, pid| {
                let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                let (comm, fields) = parse_stat(&stat)?;
                (comm == name).then_some(Process {
                    pid,
                    start: fields.start,
                })
            };
            let (root, job) = loop {
                let job = ProcessTree::new().children_of(pid).into_iter().next();
                if let Some(job) = job.and_then(|job| started("sleep", job)) {
                    break (started("sh", pid).expect("the shell runs its job"), job);
                }
                assert!(Instant::now() < deadline, "the job never started");
                std::thread::sleep(Duration::from_millis(10));
            };
            Self { shell, root, job }
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            // SAFETY: kill only signals; the job may already be gone.
            unsafe { libc::kill(self.job.pid, libc::SIGKILL) };
            let _ = self.shell.kill();
            let _ = self.shell.wait();
        }
    }

    /// A worker that pins without capping, with the first CPU of this test's
    /// own domain as the little tier. None where only one CPU is allowed.
    fn pinning_worker() -> Option<(Worker, CpuSet, CpuSet)> {
        let domain = sched_getaffinity(Pid::from_raw(std::process::id() as i32)).ok()?;
        let first = (0..CpuSet::MAX_CPU).find(|&cpu| domain.is_set(cpu))?;
        let mut little = CpuSet::new();
        little.set(first);
        if domain.count() < 2 {
            return None;
        }
        let mut worker = Worker::new(Config::from_lookup(|key| {
            (key == "DENIAL_CPU_HINTS_BACKGROUND_MAX").then(|| "1024".to_owned())
        }));
        worker.topology = Some(Topology {
            domain,
            little: Some((little, 222)),
        });
        Some((worker, domain, little))
    }

    fn affinity(process: Process) -> CpuSet {
        sched_getaffinity(Pid::from_raw(process.pid)).unwrap()
    }

    /// Lets every pending demotion fall due and runs it.
    fn demote_pending(worker: &mut Worker) {
        for (_, due) in &mut worker.pending {
            *due = Instant::now();
        }
        worker.expire();
    }

    #[test]
    fn a_game_its_launcher_started_keeps_the_domain_while_in_front() {
        let Some((mut worker, domain, little)) = pinning_worker() else {
            return;
        };
        let launcher = App::start();
        worker.focus(Some(launcher.root.pid));
        // The game's window takes focus; the launcher leaves it.
        worker.focus(Some(launcher.job.pid));
        demote_pending(&mut worker);
        assert_eq!(affinity(launcher.root), little);
        assert_eq!(affinity(launcher.job), domain);

        // Back to the launcher: it gets the whole domain again.
        worker.focus(Some(launcher.root.pid));
        assert_eq!(affinity(launcher.root), domain);
    }

    #[test]
    fn focusing_a_process_of_a_demoted_application_restores_it() {
        let Some((mut worker, domain, little)) = pinning_worker() else {
            return;
        };
        let launcher = App::start();
        worker.focus(Some(launcher.root.pid));
        worker.focus(None);
        demote_pending(&mut worker);
        assert_eq!(affinity(launcher.root), little);
        assert_eq!(affinity(launcher.job), little);

        worker.focus(Some(launcher.job.pid));
        assert_eq!(affinity(launcher.job), domain);
        assert_eq!(affinity(launcher.root), little);
        // The launcher no longer answers for the job it handed over.
        assert!(
            worker.demoted[&launcher.root]
                .iter()
                .all(|member| *member != launcher.job)
        );
    }

    #[test]
    fn a_job_left_behind_by_an_exited_application_gets_the_domain_back() {
        let Some((mut worker, domain, little)) = pinning_worker() else {
            return;
        };
        let mut terminal = App::start();
        worker.focus(Some(terminal.root.pid));
        worker.focus(None);
        demote_pending(&mut worker);
        assert_eq!(affinity(terminal.job), little);

        // The terminal exits; its job runs on without a parent in the tree.
        terminal.shell.kill().unwrap();
        terminal.shell.wait().unwrap();
        worker.expire();
        assert!(worker.demoted.is_empty());
        assert_eq!(affinity(terminal.job), domain);
    }

    #[test]
    fn clamps_another_thread_without_changing_its_policy() {
        use std::sync::mpsc::channel;
        let (tid_sender, tid_receiver) = channel();
        let (spawn_sender, spawn_receiver) = channel::<bool>();
        let (child_sender, child_receiver) = channel();
        let worker = std::thread::spawn(move || {
            // SAFETY: gettid has no arguments.
            let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;
            tid_sender.send(tid).unwrap();
            while spawn_receiver.recv().unwrap() {
                let child = std::thread::spawn(|| get_attr(0).unwrap().sched_util_min);
                child_sender.send(child.join().unwrap()).unwrap();
            }
        });
        let finish = || {
            spawn_sender.send(false).unwrap();
        };
        let tid = tid_receiver.recv().unwrap();
        let before = get_attr(tid).unwrap();
        match set_clamp(tid, Some(600), None, true) {
            Ok(()) => {}
            // Nix's build sandbox blocks scheduling-attribute syscalls.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                finish();
                worker.join().unwrap();
                return;
            }
            Err(error) => panic!("kernel must accept a utilization floor: {error}"),
        }
        let after = get_attr(tid).unwrap();
        assert_eq!(after.sched_util_min, 600);
        assert_eq!(after.sched_policy, before.sched_policy);
        assert_eq!(after.sched_nice, before.sched_nice);
        let reset_on_fork = libc::SCHED_FLAG_RESET_ON_FORK as u64;
        if before.sched_policy == libc::SCHED_OTHER as u32 {
            assert_ne!(after.sched_flags & reset_on_fork, 0);
            // A thread created by the floored thread starts without the floor.
            spawn_sender.send(true).unwrap();
            assert_eq!(child_receiver.recv().unwrap(), 0);
        } else {
            // Tests can inherit another policy, such as the SCHED_IDLE of a
            // build host's Nix daemon. set_clamp keeps that policy and so its
            // reset-on-fork state.
            assert_eq!(
                after.sched_flags & reset_on_fork,
                before.sched_flags & reset_on_fork
            );
        }

        set_clamp(tid, Some(0), Some(500), false).unwrap();
        let capped = get_attr(tid).unwrap();
        assert_eq!((capped.sched_util_min, capped.sched_util_max), (0, 500));
        assert_eq!(capped.sched_policy, before.sched_policy);
        set_clamp(tid, None, Some(UTIL_MAX), false).unwrap();
        let restored = get_attr(tid).unwrap();
        assert_eq!(restored.sched_util_max, UTIL_MAX);
        set_clamp_with_attr(tid, &restored, Some(400), None, true).unwrap();
        let reused = get_attr(tid).unwrap();
        assert_eq!(reused.sched_util_min, 400);
        assert_eq!(reused.sched_policy, before.sched_policy);
        finish();
        worker.join().unwrap();
    }

    #[test]
    fn refocusing_a_demoted_app_while_boosting_raises_its_floor_above_the_old_cap() {
        let app = App::start();
        let before = get_attr(app.root.pid).unwrap();
        if before.sched_policy != libc::SCHED_OTHER as u32 {
            return;
        }
        match set_clamp(app.root.pid, Some(0), Some(364), false) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return,
            Err(error) => panic!("kernel must accept a utilization cap: {error}"),
        }
        set_clamp(app.root.pid, Some(0), Some(UTIL_MAX), false).unwrap();

        let domain = sched_getaffinity(Pid::from_raw(std::process::id() as i32)).unwrap();
        let mut worker = Worker::new(Config::from_lookup(|key| match key {
            "DENIAL_CPU_HINTS_BOOST" => Some("365".to_owned()),
            "DENIAL_CPU_HINTS_BACKGROUND_MAX" => Some("364".to_owned()),
            "DENIAL_CPU_HINTS_PIN" => Some("0".to_owned()),
            "DENIAL_GPU_HINTS" => Some("0".to_owned()),
            _ => None,
        }));
        worker.topology = Some(Topology {
            domain,
            little: None,
        });

        worker.focus(Some(app.root.pid));
        worker.focus(None);
        demote_pending(&mut worker);
        let demoted = get_attr(app.root.pid).unwrap();
        assert_eq!((demoted.sched_util_min, demoted.sched_util_max), (0, 364));

        // Refocus while interaction boost (365) exceeds the background cap (364).
        worker.boosting = true;
        worker.focus(Some(app.root.pid));
        let refocused = get_attr(app.root.pid).unwrap();
        assert_eq!(
            (refocused.sched_util_min, refocused.sched_util_max),
            (365, UTIL_MAX)
        );
        assert!(!worker.warned);
    }

    struct TempProcDir {
        root: std::path::PathBuf,
        restore_modes: Vec<std::path::PathBuf>,
    }

    impl TempProcDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "denial-hints-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("create temp proc root");
            Self {
                root,
                restore_modes: Vec::new(),
            }
        }

        fn add_task_children(&self, pid: libc::pid_t, tid: libc::pid_t, children: &str) {
            let task_dir = self.root.join(pid.to_string()).join("task").join(tid.to_string());
            fs::create_dir_all(&task_dir).expect("create task dir");
            fs::write(task_dir.join("children"), children).expect("write children file");
        }

        fn add_task_without_children(&self, pid: libc::pid_t, tid: libc::pid_t) {
            let task_dir = self.root.join(pid.to_string()).join("task").join(tid.to_string());
            fs::create_dir_all(&task_dir).expect("create task dir");
        }

        fn add_stat(&self, pid: libc::pid_t, ppid: libc::pid_t) {
            let pid_dir = self.root.join(pid.to_string());
            fs::create_dir_all(&pid_dir).expect("create pid dir");
            let stat = format!(
                "{pid} (proc) S {ppid} {pid} {pid} 0 -1 0 0 0 0 0 0 0 0 20 0 1 0 100 0 0"
            );
            fs::write(pid_dir.join("stat"), stat).expect("write stat file");
        }
    }

    impl Drop for TempProcDir {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            for path in &self.restore_modes {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn parses_space_separated_children_files() {
        assert!(parse_children("").is_empty());
        assert!(parse_children("   \n\t ").is_empty());
        assert_eq!(parse_children("123 456 "), vec![123, 456]);
        assert_eq!(parse_children("10  20\n30\t40"), vec![10, 20, 30, 40]);
        assert_eq!(parse_children("0 -5 nope 42 99"), vec![42, 99]);
    }

    #[test]
    fn classifies_children_read_errors_without_fallback_on_exited_tasks() {
        let esrch = io::Error::from_raw_os_error(libc::ESRCH);
        assert_eq!(
            classify_children_read_error(&esrch, || panic!("ESRCH must not stat task dir")),
            ChildrenReadDisposition::SkipExited
        );

        let enoent = io::Error::from_raw_os_error(libc::ENOENT);
        assert_eq!(
            classify_children_read_error(&enoent, || false),
            ChildrenReadDisposition::SkipExited
        );
        assert_eq!(
            classify_children_read_error(&enoent, || true),
            ChildrenReadDisposition::Fallback
        );

        for code in [libc::EACCES, libc::EPERM] {
            let err = io::Error::from_raw_os_error(code);
            assert_eq!(
                classify_children_read_error(&err, || true),
                ChildrenReadDisposition::Fallback
            );
        }
    }

    #[test]
    fn walks_multilevel_children_across_threads_with_cycle_and_bound_protection() {
        let procfs = TempProcDir::new("fast-walk");
        // Root 100 has children split across two threads (including a duplicate).
        procfs.add_task_children(100, 100, "200 201 ");
        procfs.add_task_children(100, 101, "202 200 ");
        // Multi-level descendants plus cycles back to root, self, and ancestor.
        procfs.add_task_children(200, 200, "300 ");
        procfs.add_task_children(201, 201, "100 201 ");
        procfs.add_task_children(202, 202, "");
        procfs.add_task_children(300, 300, "400 ");
        procfs.add_task_children(400, 400, "200 ");
        // Unrelated process with only /stat to verify no full scan occurred.
        procfs.add_stat(999, 100);

        let mut procs = ProcessTree::with_proc_root(&procfs.root);
        let mut found = walk_subtree(100, MAX_TREE_PROCESSES, |_| true, |pid| {
            procs.children_of(pid)
        });
        assert!(!procs.used_fallback());
        found.sort_unstable();
        assert_eq!(found, vec![100, 200, 201, 202, 300, 400]);

        // Enforcing the process limit bounds traversal cleanly.
        let capped = walk_subtree(100, 3, |_| true, |pid| procs.children_of(pid));
        assert_eq!(capped.len(), 3);
        assert_eq!(capped[0], 100);

        // Excluding a branch skips it and all its descendants.
        let mut filtered = walk_subtree(
            100,
            MAX_TREE_PROCESSES,
            |pid| pid != 200,
            |pid| procs.children_of(pid),
        );
        filtered.sort_unstable();
        assert_eq!(filtered, vec![100, 201, 202]);

        // An exited process (no task directory) returns empty without fallback.
        assert!(procs.children_of(555).is_empty());
        assert!(!procs.used_fallback());
    }

    #[test]
    fn falls_back_to_full_proc_scan_when_children_file_is_missing_or_unreadable() {
        // Missing `children` on an existing task directory (!CONFIG_PROC_CHILDREN).
        let missing = TempProcDir::new("fallback-enoent");
        missing.add_task_without_children(100, 100);
        missing.add_stat(100, 1);
        missing.add_stat(200, 100);
        missing.add_stat(300, 200);
        missing.add_stat(999, 1);

        let mut procs = ProcessTree::with_proc_root(&missing.root);
        let mut found = walk_subtree(100, MAX_TREE_PROCESSES, |_| true, |pid| {
            procs.children_of(pid)
        });
        assert!(procs.used_fallback());
        found.sort_unstable();
        assert_eq!(found, vec![100, 200, 300]);

        // Unreadable `children` file (EACCES) also falls back cleanly (skip if root).
        // SAFETY: geteuid has no arguments and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let mut denied = TempProcDir::new("fallback-eacces");
            denied.add_task_children(100, 100, "200 ");
            denied.add_stat(100, 1);
            denied.add_stat(200, 100);
            let children_file = denied.root.join("100/task/100/children");
            fs::set_permissions(&children_file, fs::Permissions::from_mode(0o000))
                .expect("chmod 000 children");
            denied.restore_modes.push(children_file);

            let mut procs = ProcessTree::with_proc_root(&denied.root);
            let mut found = walk_subtree(100, MAX_TREE_PROCESSES, |_| true, |pid| {
                procs.children_of(pid)
            });
            assert!(procs.used_fallback());
            found.sort_unstable();
            assert_eq!(found, vec![100, 200]);
        }
    }

    #[test]
    fn live_proc_children_walk_finds_spawned_child_without_fallback() {
        let app = App::start();
        let mut procs = ProcessTree::new();
        let children = procs.children_of(app.root.pid);
        assert!(children.contains(&app.job.pid));
        let self_children = format!(
            "/proc/{}/task/{}/children",
            app.root.pid, app.root.pid
        );
        if Path::new(&self_children).exists() {
            assert!(
                !procs.used_fallback(),
                "expected fast /proc/<pid>/task/*/children traversal without full /proc scan"
            );
        }
    }

    #[test]
    fn frame_thread_cache_refreshes_immediately_on_esrch_and_pid_change() {
        let app = App::start();
        let mut worker = Worker::new(Config::from_lookup(|key| match key {
            "DENIAL_GPU_HINTS" => Some("0".to_owned()),
            _ => None,
        }));
        // Seed the cache with a non-existent TID (triggers ESRCH in get_attr).
        let stale_tid = libc::pid_t::MAX;
        worker
            .frame_threads
            .insert(app.root, (Instant::now(), vec![stale_tid]));

        worker.apply_frame_floor(app.root, 0);

        // Cache was invalidated by ESRCH and immediately refreshed with live TIDs.
        let (_, cached_tids) = worker
            .frame_threads
            .get(&app.root)
            .expect("refreshed live frame threads must be cached");
        assert!(!cached_tids.contains(&stale_tid));
        assert!(cached_tids.contains(&app.root.pid));

        // Switching to a different process immediately populates its own entry.
        worker.apply_frame_floor(app.job, 0);
        let (_, job_tids) = worker
            .frame_threads
            .get(&app.job)
            .expect("new process must populate cache immediately");
        assert!(job_tids.contains(&app.job.pid));
    }
}
