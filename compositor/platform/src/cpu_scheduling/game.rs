//! A fullscreen game's CPU clamps, from the cycles its threads spend on each
//! frame.
//!
//! The focused fullscreen window is the game. Each frame it shows, the hint
//! worker reads what its busy threads did since the frame before: the CPU
//! cycles they spent (a per-thread hardware counter), the time they ran and
//! the time they waited for a CPU (`schedstat`). `denial_frame_demand` turns
//! that into the clock the frames need and a utilization floor for each
//! thread, with no ceiling. See that crate for the algorithm.
//!
//! A native game runs as the user, so Denial finds its busy threads, counts
//! their cycles and clamps them itself. A client that draws for another
//! process, such as Droidloom for an Android game, hands Denial counters of
//! the threads that make its content (frame timeline v4), and passes the
//! clamps Denial sends back on to them.

use super::hints::{policy, set_clamp};
use denial_frame_demand::{Clamp, FrameDemand, Sample, Topology, UTIL_MAX};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

/// How often a native game's threads are looked over for busy ones.
const SCAN: Duration = Duration::from_secs(1);
/// A thread busy for this share of the time is counted; one under the
/// second share is dropped.
const TRACK_BUSY: f64 = 0.03;
const DROP_BUSY: f64 = 0.01;
/// Threads counted at most.
const MAX_THREADS: usize = 16;
/// Clamps that fall wait this long after the last change; rises go at once.
const LOWER_EVERY: Duration = Duration::from_millis(100);
/// How often the floors are logged.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// Where a game's threads are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    /// The process Denial floors itself.
    Native(libc::pid_t),
    /// Threads a client hands over, floored through that client.
    Remote,
}

#[derive(Clone, Copy, Debug, Default)]
struct Reading {
    cycles: u64,
    ran: u64,
    waited: u64,
}

struct Tracked {
    /// One cycle counter for each kind of CPU core; their sum is the count.
    counters: Vec<File>,
    schedstat: Option<File>,
    last: Option<Reading>,
}

impl Tracked {
    fn new(tid: u32) -> Self {
        Self {
            counters: Vec::new(),
            schedstat: File::open(format!("/proc/{tid}/schedstat")).ok(),
            last: None,
        }
    }

    fn read(&self) -> Option<Reading> {
        let mut cycles = 0u64;
        for mut counter in &self.counters {
            // A counter has no offset: every read gives its current count.
            let mut value = [0u8; 8];
            if counter.read(&mut value).ok()? != value.len() {
                return None;
            }
            cycles += u64::from_ne_bytes(value);
        }
        let mut text = [0u8; 96];
        let read = self.schedstat.as_ref()?.read_at(&mut text, 0).ok()?;
        let mut fields = std::str::from_utf8(&text[..read])
            .ok()?
            .split_ascii_whitespace()
            .map(|field| field.parse::<u64>().ok());
        Some(Reading {
            cycles,
            ran: fields.next()??,
            waited: fields.next()??,
        })
    }
}

pub(super) struct Game {
    key: u64,
    source: Source,
    demand: FrameDemand,
    threads: HashMap<u32, Tracked>,
    epoch: Instant,
    /// A native game's thread runtimes at the last scan.
    scanned: Option<(Instant, HashMap<u32, u64>)>,
    /// The floor each thread has now.
    applied: HashMap<u32, Clamp>,
    changed_at: Option<Instant>,
    logged_at: Instant,
    pmus: Vec<u32>,
    counter_error: Option<i32>,
}

impl Game {
    pub(super) fn new(key: u64, source: Source) -> Self {
        let now = Instant::now();
        let game = Self {
            key,
            source,
            demand: FrameDemand::new(topology()),
            threads: HashMap::new(),
            epoch: now,
            scanned: None,
            applied: HashMap::new(),
            changed_at: None,
            logged_at: now,
            pmus: core_pmus(),
            counter_error: None,
        };
        tracing::info!(
            key,
            source = ?source,
            tiers = ?game.demand_tiers(),
            "game CPU floors: started"
        );
        game
    }

    fn demand_tiers(&self) -> Vec<(u32, u32, usize)> {
        topology()
            .tiers()
            .iter()
            .map(|tier| (tier.capacity, tier.max_khz / 1000, tier.cpus))
            .collect()
    }

    pub(super) fn key(&self) -> u64 {
        self.key
    }

    pub(super) fn source(&self) -> Source {
        self.source
    }

    /// Whether Denial floors this process's threads for the game.
    pub(super) fn owns(&self, pid: libc::pid_t) -> bool {
        self.source == Source::Native(pid)
    }

    /// A client handed over a counter of thread `tid`, or, with `None`,
    /// took the thread back.
    pub(super) fn remote_thread(&mut self, tid: u32, counter: Option<OwnedFd>) {
        match counter {
            Some(counter) => {
                if !is_perf_event(&counter) {
                    tracing::warn!(
                        key = self.key,
                        tid,
                        "game CPU floors: not a counter, ignored"
                    );
                    return;
                }
                let tracked = self.threads.entry(tid).or_insert_with(|| Tracked::new(tid));
                tracked.counters.push(File::from(counter));
                tracked.last = None;
            }
            None => {
                self.threads.remove(&tid);
            }
        }
    }

    /// A frame of the game was shown at `at`. Returns the clamps to give
    /// now, of every thread that has them or had them, when they changed.
    pub(super) fn frame(
        &mut self,
        at: Instant,
        refresh: Duration,
        rate: Option<Duration>,
    ) -> Option<Vec<Clamp>> {
        if let Source::Native(pid) = self.source {
            self.scan(pid, at);
        }
        let mut samples = Vec::with_capacity(self.threads.len());
        let mut gone = Vec::new();
        for (&tid, tracked) in &mut self.threads {
            let Some(reading) = tracked.read() else {
                gone.push(tid);
                continue;
            };
            if let Some(last) = tracked.last {
                samples.push(Sample {
                    thread: tid,
                    cycles: reading.cycles.saturating_sub(last.cycles),
                    ran: Duration::from_nanos(reading.ran.saturating_sub(last.ran)),
                    waited: Duration::from_nanos(reading.waited.saturating_sub(last.waited)),
                });
            }
            tracked.last = Some(reading);
        }
        for tid in gone {
            self.threads.remove(&tid);
        }
        self.demand
            .frame(at.duration_since(self.epoch), refresh, rate, &samples);
        if at.duration_since(self.logged_at) >= LOG_EVERY {
            self.logged_at = at;
            self.log();
        }
        self.changes(at)
    }

    fn log(&self) {
        let misses = self.demand.misses();
        let mut clamps: Vec<(u32, u32)> = self
            .demand
            .clamps()
            .iter()
            .map(|clamp| (clamp.floor, clamp.ceiling))
            .collect();
        clamps.sort_unstable_by(|a, b| b.cmp(a));
        tracing::info!(
            key = self.key,
            clock_mhz = self.demand.clock_khz() / 1000,
            target_mhz = self.demand.target_khz() / 1000,
            budget = format!("{:.2}", self.demand.budget()),
            period_us = self.demand.period().as_micros() as u64,
            frames = self.demand.frames(),
            cpu_misses = misses.cpu,
            other_misses = misses.other,
            threads = self.threads.len(),
            clamps = ?clamps,
            "game CPU floors"
        );
    }

    /// The clamps that differ from the applied ones, once it is time to
    /// give them: at once for a rise, after `LOWER_EVERY` for a fall.
    fn changes(&mut self, at: Instant) -> Option<Vec<Clamp>> {
        let wanted: HashMap<u32, Clamp> = self
            .demand
            .clamps()
            .iter()
            .map(|clamp| (clamp.thread, *clamp))
            .collect();
        let mut changes: Vec<Clamp> = wanted
            .values()
            .filter(|clamp| self.applied.get(&clamp.thread) != Some(clamp))
            .copied()
            .chain(
                self.applied
                    .keys()
                    .filter(|tid| !wanted.contains_key(tid))
                    .map(|tid| released(*tid)),
            )
            .collect();
        if changes.is_empty() {
            return None;
        }
        let rises = changes.iter().any(|clamp| {
            self.applied.get(&clamp.thread).is_none_or(|applied| {
                clamp.floor > applied.floor || clamp.ceiling > applied.ceiling
            })
        });
        if !rises
            && self
                .changed_at
                .is_some_and(|changed| at.duration_since(changed) < LOWER_EVERY)
        {
            return None;
        }
        self.changed_at = Some(at);
        for clamp in &changes {
            if *clamp == released(clamp.thread) {
                self.applied.remove(&clamp.thread);
            } else {
                self.applied.insert(clamp.thread, *clamp);
            }
        }
        changes.sort_unstable();
        Some(changes)
    }

    /// Every clamp back to none, for a game that ends.
    pub(super) fn release(&mut self) -> Vec<Clamp> {
        self.log();
        tracing::info!(key = self.key, "game CPU floors: stopped");
        self.applied.drain().map(|(tid, _)| released(tid)).collect()
    }

    /// Gives a native game's threads their clamps.
    pub(super) fn apply_native(&self, clamps: &[Clamp]) {
        for clamp in clamps {
            let tid = clamp.thread as libc::pid_t;
            if policy(tid) != Some(libc::SCHED_OTHER) {
                continue;
            }
            if let Err(error) = set_clamp(tid, Some(clamp.floor), Some(clamp.ceiling), false)
                && error.raw_os_error() != Some(libc::ESRCH)
            {
                tracing::debug!(tid, ?clamp, %error, "game CPU clamps not applied");
            }
        }
    }

    /// Counts the threads of a native game that are busy, and stops
    /// counting those that no longer are.
    fn scan(&mut self, pid: libc::pid_t, now: Instant) {
        if self
            .scanned
            .as_ref()
            .is_some_and(|(at, _)| now.duration_since(*at) < SCAN)
        {
            return;
        }
        let runtimes = thread_runtimes(pid);
        if let Some((at, previous)) = self.scanned.take() {
            let span = now.duration_since(at).as_nanos().max(1) as f64;
            let mut busy: Vec<(u32, f64)> = runtimes
                .iter()
                .map(|(tid, ran)| {
                    let before = previous.get(tid).copied().unwrap_or(*ran);
                    (*tid, ran.saturating_sub(before) as f64 / span)
                })
                .collect();
            busy.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
            for (rank, (tid, share)) in busy.iter().enumerate() {
                let tracked = self.threads.contains_key(tid);
                if tracked && (*share < DROP_BUSY || rank >= MAX_THREADS) {
                    self.threads.remove(tid);
                } else if !tracked && *share >= TRACK_BUSY && rank < MAX_THREADS {
                    let counters = self.open_counters(*tid);
                    if !counters.is_empty() {
                        let mut tracked = Tracked::new(*tid);
                        tracked.counters = counters;
                        self.threads.insert(*tid, tracked);
                    }
                }
            }
            self.threads.retain(|tid, _| runtimes.contains_key(tid));
        }
        self.scanned = Some((now, runtimes));
    }

    fn open_counters(&mut self, tid: u32) -> Vec<File> {
        let mut counters = cycle_counters(tid as libc::pid_t, &self.pmus);
        if counters.is_err() && !self.pmus.is_empty() {
            // A kernel that binds no generic event to a given PMU.
            self.pmus.clear();
            counters = cycle_counters(tid as libc::pid_t, &self.pmus);
        }
        match counters {
            Ok(counters) => counters,
            Err(error) => {
                let code = error.raw_os_error().unwrap_or(0);
                if self.counter_error != Some(code) {
                    self.counter_error = Some(code);
                    tracing::warn!(tid, %error, "game CPU floors: no cycle counter for a thread");
                }
                Vec::new()
            }
        }
    }
}

/// No floor and no ceiling.
fn released(thread: u32) -> Clamp {
    Clamp {
        thread,
        floor: 0,
        ceiling: UTIL_MAX,
    }
}

fn topology() -> Topology {
    let mut cpus = Vec::new();
    for cpu in 0.. {
        let base = format!("/sys/devices/system/cpu/cpu{cpu}");
        if fs::metadata(&base).is_err() {
            break;
        }
        let read = |path: &str| {
            fs::read_to_string(format!("{base}/{path}"))
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
        };
        // A CPU without a capacity is as large as any: a homogeneous one.
        let capacity = read("cpu_capacity").unwrap_or(denial_frame_demand::UTIL_MAX);
        if let Some(max_khz) = read("cpufreq/cpuinfo_max_freq") {
            cpus.push((capacity, max_khz));
        }
    }
    Topology::new(cpus)
}

/// Each thread's time on a CPU so far (ns).
fn thread_runtimes(pid: libc::pid_t) -> HashMap<u32, u64> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return HashMap::new();
    };
    tasks
        .flatten()
        .filter_map(|task| {
            let tid = task.file_name().to_str()?.parse::<u32>().ok()?;
            let stat = fs::read_to_string(task.path().join("schedstat")).ok()?;
            let ran = stat.split_ascii_whitespace().next()?.parse().ok()?;
            Some((tid, ran))
        })
        .collect()
}

/// The perf types of the CPU cores' PMUs, when there are several kinds:
/// a counter of the generic type counts only on one of them.
fn core_pmus() -> Vec<u32> {
    let Ok(devices) = fs::read_dir("/sys/bus/event_source/devices") else {
        return Vec::new();
    };
    let mut types: Vec<u32> = devices
        .flatten()
        .filter(|device| device.path().join("cpus").exists())
        .filter_map(|device| {
            fs::read_to_string(device.path().join("type"))
                .ok()?
                .trim()
                .parse()
                .ok()
        })
        .collect();
    types.sort_unstable();
    if types.len() < 2 {
        types.clear();
    }
    types
}

/// `perf_event_attr` as of its first version, which every kernel takes.
#[repr(C)]
#[derive(Default)]
struct PerfEventAttr {
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
}

const PERF_TYPE_HARDWARE: u32 = 0;
const PERF_COUNT_HW_CPU_CYCLES: u64 = 0;
const EXCLUDE_KERNEL: u64 = 1 << 5;
const EXCLUDE_HV: u64 = 1 << 6;
const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 1 << 3;

/// Counters of the user-space cycles `tid` spends, one for each kind of
/// core: the generic hardware event, bound to each core PMU in turn.
pub(super) fn cycle_counters(tid: libc::pid_t, pmus: &[u32]) -> io::Result<Vec<File>> {
    let configs: Vec<u64> = if pmus.is_empty() {
        vec![PERF_COUNT_HW_CPU_CYCLES]
    } else {
        pmus.iter()
            .map(|pmu| (u64::from(*pmu) << 32) | PERF_COUNT_HW_CPU_CYCLES)
            .collect()
    };
    configs
        .into_iter()
        .map(|config| {
            let attr = PerfEventAttr {
                kind: PERF_TYPE_HARDWARE,
                size: std::mem::size_of::<PerfEventAttr>() as u32,
                config,
                flags: EXCLUDE_KERNEL | EXCLUDE_HV,
                ..PerfEventAttr::default()
            };
            // SAFETY: attr is initialized and outlives the call; the
            // returned descriptor is owned by the File.
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_perf_event_open,
                    &attr,
                    tid,
                    -1,
                    -1,
                    PERF_FLAG_FD_CLOEXEC,
                )
            };
            if fd < 0 {
                Err(io::Error::last_os_error())
            } else {
                // SAFETY: the kernel just returned this descriptor.
                Ok(unsafe { File::from_raw_fd(fd as libc::c_int) })
            }
        })
        .collect()
}

fn is_perf_event(fd: &OwnedFd) -> bool {
    fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .is_ok_and(|target| target.as_os_str() == "anon_inode:[perf_event]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_thread_counts_its_cycles() {
        // SAFETY: gettid has no arguments and cannot fail.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;
        let Ok(counters) = cycle_counters(tid, &core_pmus()) else {
            // No PMU here (a VM, or perf events refused).
            return;
        };
        let mut tracked = Tracked::new(tid as u32);
        tracked.counters = counters;
        let before = tracked.read().expect("a reading");
        let mut x = 0u64;
        for i in 0..5_000_000u64 {
            x = x.wrapping_mul(31).wrapping_add(i);
        }
        std::hint::black_box(x);
        let after = tracked.read().expect("a reading");
        assert!(after.cycles > before.cycles);
        assert!(after.ran > before.ran);
        assert!(
            tracked
                .counters
                .iter()
                .all(|counter| { is_perf_event(&OwnedFd::from(counter.try_clone().unwrap())) })
        );
    }
}
