//! The CPU clock a game's frames demand.
//!
//! A frame's CPU work is a number of cycles, and a clock of f delivers them
//! in cycles / f. This crate learns the clock a game's frames need from the
//! cycles each of its threads spends between two frames, and turns it into
//! a Linux utilization floor (`sched_util_min`) for those threads, under
//! which their clock does not fall. Above it the kernel's own governor
//! raises the clock for a heavier frame within the frame:
//!
//! - For each frame and each thread, the clock that would have finished the
//!   thread's cycles inside the frame's budget: the frame period times a
//!   budget share, less the time the thread waited for a CPU. The frame's
//!   demand is its busiest thread's.
//! - The target is the clock that covers three frames in four of the last
//!   [`WINDOW`]: the floor holds the game's usual frame, and the governor
//!   adds the clock a heavier one asks while it runs. A floor that covered
//!   the heaviest frames as well would hold the cores well above what the
//!   usual frame needs: on Endfield a floor at the 98th percentile kept the
//!   RedMagic's six-core cluster at 2.4 GHz where 1.6 GHz on average kept
//!   the same frames. The clock follows the target steadily: it rises by at most
//!   [`RISE`] and falls by at most [`FALL`] of itself a second, all the way
//!   to the target, and starts only once the target is more than
//!   [`DEADBAND`] away. A frame the CPU
//!   missed takes it to the target at once. A game's scenes change over
//!   seconds; a clock that chased every few heavy frames would swing the
//!   cores up and down for no frame it saves.
//! - There is no ceiling: one held the governor from the heavier frames, and
//!   the floor had to cover them all. Each clamp's `sched_util_max` stays
//!   [`UTIL_MAX`].
//! - Start with the widest CPU budget. When an active game's ready frames
//!   repeatedly come late, try a tighter budget. Compare miss rates after
//!   the old demands have left the window. A late refresh can accumulate
//!   over several short overruns, so measure throughput over the whole
//!   sample. Keep extra clock only for a clear gain and retest wider budgets.
//!   This can discover a chain of short serial jobs without
//!   treating their summed CPU time as the frame's critical path.
//! - Every busy thread takes the clock: workers sit on the critical path of
//!   the thread that waits for them, and the CPUs of a tier share a clock
//!   anyway. A clock beyond the tier below the top one moves only the
//!   busiest threads, as many as the top tier has CPUs, to the top tier; the
//!   rest stay below it rather than crowd it.
//!
//! - The rate the content is made at is the one it names, or else the
//!   fastest cadence, a whole number of refreshes, that it held for a
//!   second during the last [`CADENCE_MEMORY`]: a game capped at 60 on a
//!   120 Hz output aims for 60, and one that drops to 30 in a menu does not
//!   lower the clock its play needs.
//!
//! The crate does no I/O: its host counts the cycles (a per-thread hardware
//! counter), reads the time each thread ran and waited (`schedstat`), and
//! applies the floors.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

/// Largest utilization the kernel accepts.
pub const UTIL_MAX: u32 = 1024;
/// Frames whose demand the clock covers.
pub const WINDOW: Duration = Duration::from_secs(10);
/// The most the clock rises, and falls, in a second, as a share of itself.
pub const RISE: f64 = 0.1;
pub const FALL: f64 = 0.05;
/// A target this close to the clock leaves it where it is: about one clock
/// step.
pub const DEADBAND: f64 = 0.04;
/// Of the window's frames, one in this many may demand more than the clock:
/// the governor raises the clock for those.
const UNCOVERED: usize = 4;
/// Frames the window needs before the clock follows it.
const MIN_FRAMES: usize = 30;
/// The share of the frame period a thread's work may take, at most and at
/// least. Short of the whole period: a frame also waits for its
/// threads to wake, and for the compositor to latch it.
const BUDGET_MAX: f64 = 0.95;
const BUDGET_MIN: f64 = 0.6;
/// Eligible frames at each budget. At 60 fps and a 0.7% miss rate, about
/// 50 seconds give 21 misses per sample.
const TRIAL_FRAMES: u32 = 3000;
/// Ready-frame miss rate above which an active workload may try more CPU.
pub const MISS_TARGET: f64 = 0.004;
/// Allow one frame of sustained throughput loss per 600 requested frames.
/// At 60 fps that is 59.90 fps, about 255 vacant refreshes in ten minutes
/// on the measured 60.325 Hz panel. A tighter floor must still prove a gain.
const CADENCE_SHORTFALL_TARGET: f64 = 1.0 / 600.0;
// A trial should span at least a typical OPP around the operating clock.
const TIGHTEN: f64 = 0.90;
const RETRY_AFTER: Duration = Duration::from_secs(60);
const RETRY_SLOWER_BUDGET: Duration = Duration::from_secs(360);
/// Threads running less than this share of the time take no floor.
const BUSY_MIN: f64 = 0.05;
/// Time constant of each thread's busy share and demand.
const THREAD_SPAN: Duration = Duration::from_secs(1);
/// A thread not sampled for this long is forgotten.
const THREAD_GONE: Duration = Duration::from_secs(2);
/// Minimum CPU time across the thread group, as a share of one period,
/// for a long interval to count as activity even on a chain of short jobs.
const IDLE_BUSY: f64 = 0.5;
/// How long the fastest cadence held for a second counts as the content's.
pub const CADENCE_MEMORY: Duration = Duration::from_secs(30);
const CADENCE_SPAN: Duration = Duration::from_secs(1);
/// A gap of this many periods or more is a stall, counted as one miss.
const STALL_PERIODS: u128 = 4;
/// Floors round up to this, so that small changes need no syscall.
const QUANTUM: u32 = 16;
/// A tier counts as little below this share of the largest capacity.
const LITTLE_SHARE: u32 = 2;

/// CPUs of one capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tier {
    /// `cpu_capacity`, 0..=1024.
    pub capacity: u32,
    /// Highest clock, in kHz.
    pub max_khz: u32,
    pub cpus: usize,
}

/// The CPU tiers frame threads may run on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    /// Ascending capacity, little tiers left out.
    tiers: Vec<Tier>,
    /// The largest capacity of a little tier.
    little: Option<u32>,
}

impl Topology {
    /// From each CPU's capacity and highest clock (kHz). A tier under half
    /// the largest capacity is little: frame threads are kept off it, since
    /// its cycles do less than the cycles they were measured in.
    pub fn new(cpus: impl IntoIterator<Item = (u32, u32)>) -> Self {
        let mut tiers: Vec<Tier> = Vec::new();
        for (capacity, max_khz) in cpus {
            if capacity == 0 || max_khz == 0 {
                continue;
            }
            let capacity = capacity.min(UTIL_MAX);
            match tiers.iter_mut().find(|tier| tier.capacity == capacity) {
                Some(tier) => {
                    tier.cpus += 1;
                    tier.max_khz = tier.max_khz.max(max_khz);
                }
                None => tiers.push(Tier {
                    capacity,
                    max_khz,
                    cpus: 1,
                }),
            }
        }
        tiers.sort_unstable_by_key(|tier| tier.capacity);
        let largest = tiers.last().map_or(UTIL_MAX, |tier| tier.capacity);
        let little = tiers
            .iter()
            .filter(|tier| tier.capacity * LITTLE_SHARE < largest)
            .map(|tier| tier.capacity)
            .max();
        tiers.retain(|tier| tier.capacity * LITTLE_SHARE >= largest);
        Self { tiers, little }
    }

    pub fn tiers(&self) -> &[Tier] {
        &self.tiers
    }

    /// The highest clock of the top tier, in kHz.
    pub fn top_khz(&self) -> u32 {
        self.tiers.last().map_or(0, |tier| tier.max_khz)
    }

    /// CPUs of the top tier when there is more than one tier.
    fn top_cpus(&self) -> Option<usize> {
        (self.tiers.len() > 1).then(|| self.tiers.last().map_or(0, |tier| tier.cpus))
    }

    /// The utilization floor that runs a thread at `khz` at least: on the
    /// lowest tier whose clock reaches it, the top tier only when `top`
    /// allows it. Above the little tier whenever it is not zero.
    pub fn floor(&self, khz: u32, top: bool) -> u32 {
        if khz == 0 || self.tiers.is_empty() {
            return 0;
        }
        let usable = if top {
            &self.tiers[..]
        } else {
            &self.tiers[..self.tiers.len().saturating_sub(1).max(1)]
        };
        let (floor, capacity) = usable
            .iter()
            .find(|tier| tier.max_khz >= khz)
            .map(|tier| {
                let floor = (u64::from(khz) * u64::from(tier.capacity))
                    .div_ceil(u64::from(tier.max_khz)) as u32;
                (floor, tier.capacity)
            })
            .unwrap_or_else(|| {
                let capacity = usable.last().map_or(UTIL_MAX, |tier| tier.capacity);
                (capacity, capacity)
            });
        let floor = match self.little {
            Some(little) => floor.max(little + QUANTUM),
            None => floor,
        };
        // Rounding never takes a floor past its tier: one above a CPU's
        // capacity moves the thread to a larger tier.
        floor.next_multiple_of(QUANTUM).min(capacity)
    }
}

/// One busy thread's clamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Clamp {
    pub thread: u32,
    /// `sched_util_min`.
    pub floor: u32,
    /// `sched_util_max`, never below the floor.
    pub ceiling: u32,
}

/// What one thread did between two frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub thread: u32,
    /// CPU cycles it spent.
    pub cycles: u64,
    /// Time it ran.
    pub ran: Duration,
    /// Time it waited, runnable, for a CPU.
    pub waited: Duration,
}

#[derive(Clone, Copy, Debug, Default)]
struct ThreadState {
    /// Share of the time it runs.
    busy: f64,
    /// Clock its frames demand (kHz).
    demand: f64,
    seen: Duration,
}

/// The refreshes a frame missed: the periods between it and the frame before,
/// rounded, less the one it was due in. A stall, which no clock would have
/// saved, counts once.
pub fn missed_refreshes(gap: Duration, period: Duration) -> u32 {
    let period = period.as_nanos();
    if period == 0 {
        return 0;
    }
    let gap = gap.as_nanos();
    if gap * 2 < period * 3 {
        return 0;
    }
    match ((gap * 2 + period) / (2 * period)).max(2) {
        periods if periods >= STALL_PERIODS => 1,
        periods => (periods - 1) as u32,
    }
}

/// The cadence content keeps when it names no rate: the gaps of the current
/// second, and the refreshes per frame each past second held.
#[derive(Debug, Default)]
struct Cadence {
    start: Option<Duration>,
    gaps: Vec<Duration>,
    seconds: VecDeque<(Duration, u32)>,
}

impl Cadence {
    /// Notes a gap; returns the period the content is made at, once a
    /// second of gaps tells.
    fn period(&mut self, at: Duration, gap: Duration, refresh: Duration) -> Option<Duration> {
        let start = *self.start.get_or_insert(at);
        self.gaps.push(gap);
        if at.saturating_sub(start) >= CADENCE_SPAN {
            let middle = self.gaps.len() / 2;
            let median = *self.gaps.select_nth_unstable(middle).1;
            let refreshes = ((median.as_nanos() * 2 + refresh.as_nanos())
                / (2 * refresh.as_nanos().max(1)))
            .max(1) as u32;
            self.seconds.push_back((at, refreshes));
            self.gaps.clear();
            self.start = Some(at);
        }
        while self
            .seconds
            .front()
            .is_some_and(|(held, _)| at.saturating_sub(*held) > CADENCE_MEMORY)
        {
            self.seconds.pop_front();
        }
        self.seconds
            .iter()
            .map(|(_, n)| *n)
            .min()
            .map(|refreshes| refresh * refreshes)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct BudgetSample {
    frames: u32,
    active_frames: u32,
    active_misses: u32,
    misses: u32,
    cycles: u128,
    /// Elapsed content periods minus frames, including early catch-up.
    lost_periods: f64,
}

impl BudgetSample {
    fn below_cadence(&self) -> bool {
        self.lost_periods > CADENCE_SHORTFALL_TARGET * f64::from(self.frames)
    }

    fn pressure(&self) -> bool {
        f64::from(self.active_misses) > MISS_TARGET * f64::from(self.frames)
            || (self.below_cadence() && self.active_frames * 2 >= self.frames)
    }

    fn clearly_fewer_misses(&self, other: &Self) -> bool {
        // Compare both budgets on the same outcome. If both deliver the
        // requested rate, individual long ready gaps can still hurt pacing.
        let (here, there) = if self.below_cadence() || other.below_cadence() {
            (self.lost_periods.max(0.0), other.lost_periods.max(0.0))
        } else {
            (f64::from(self.misses), f64::from(other.misses))
        };
        // Equal frame counts. Use the same two-standard-error noise margin
        // for the estimated lost periods as for sparse counted misses.
        there - here > 2.0 * (here + there).sqrt()
    }
}

#[derive(Clone, Copy, Debug)]
struct BudgetTrial {
    previous_budget: f64,
    baseline: BudgetSample,
}

/// Evidence for the next wider budget at the currently accepted floor.
#[derive(Clone, Copy, Debug)]
struct SlowerBudget {
    retry_at: Duration,
    period: Duration,
    winner: BudgetSample,
}

/// Misses since the controller started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Misses {
    /// In potentially recoverable frames with a thread over its CPU budget.
    pub cpu: u32,
    /// Other missed intervals, including work spread over serial jobs.
    pub other: u32,
}

/// The controller for one game.
#[derive(Debug)]
pub struct FrameDemand {
    topology: Topology,
    /// The window's frames: when each came and the clock it demanded (kHz).
    frames: VecDeque<(Duration, u32)>,
    /// The clock that covers the window's frames (kHz).
    target: u32,
    /// The clock the floors give (kHz), following the target.
    clock: u32,
    /// Whether the clock is on its way to the target.
    moving: bool,
    budget: f64,
    last: Option<Duration>,
    cadence: Cadence,
    period: Duration,
    sample: BudgetSample,
    try_wider: bool,
    trial: Option<BudgetTrial>,
    slower_wider: Option<SlowerBudget>,
    calibrate_after: Duration,
    misses: Misses,
    frames_seen: u64,
    threads: HashMap<u32, ThreadState>,
    /// Each busy thread's clamps, by thread.
    clamps: Vec<Clamp>,
    /// Reusable scratch buffer for percentile selection in `frame`.
    demands_scratch: Vec<u32>,
    /// Reusable scratch buffer for sorting busy threads in `place`.
    busy_scratch: Vec<(u32, f64)>,
    /// Reusable scratch buffer for building the next clamp set in `place`.
    clamps_scratch: Vec<Clamp>,
}

impl FrameDemand {
    pub fn new(topology: Topology) -> Self {
        Self {
            topology,
            frames: VecDeque::new(),
            target: 0,
            clock: 0,
            moving: false,
            budget: BUDGET_MAX,
            last: None,
            cadence: Cadence::default(),
            period: Duration::ZERO,
            sample: BudgetSample::default(),
            try_wider: false,
            trial: None,
            slower_wider: None,
            calibrate_after: Duration::ZERO,
            misses: Misses::default(),
            frames_seen: 0,
            threads: HashMap::new(),
            clamps: Vec::new(),
            demands_scratch: Vec::new(),
            busy_scratch: Vec::new(),
            clamps_scratch: Vec::new(),
        }
    }

    /// The clock the floors give, in kHz.
    pub fn clock_khz(&self) -> u32 {
        self.clock
    }

    /// The clock the window's frames demand, which the clock follows, in kHz.
    pub fn target_khz(&self) -> u32 {
        self.target
    }

    /// The share of the frame period a thread's work may take.
    pub fn budget(&self) -> f64 {
        self.budget
    }

    pub fn misses(&self) -> Misses {
        self.misses
    }

    /// Frames seen since the controller started.
    pub fn frames(&self) -> u64 {
        self.frames_seen
    }

    /// The period the content is made at, named or learned.
    pub fn period(&self) -> Duration {
        self.period
    }

    /// Each busy thread's clamps, by thread. Threads not listed take none.
    pub fn clamps(&self) -> &[Clamp] {
        &self.clamps
    }

    /// A frame came at `at`, on any monotonic clock, on an output that
    /// refreshes every `refresh`, for content that names its frame `rate`
    /// period or none. `threads` say what each thread did since the frame
    /// before. Returns whether the floors changed.
    pub fn frame(
        &mut self,
        at: Duration,
        refresh: Duration,
        rate: Option<Duration>,
        threads: &[Sample],
    ) -> bool {
        self.frames_seen += 1;
        let Some(last) = self.last.replace(at) else {
            return false;
        };
        let interval = at.saturating_sub(last);
        if interval.is_zero() || refresh.is_zero() {
            return false;
        }
        let learned = self.cadence.period(at, interval, refresh);
        let Some(period) = rate.filter(|rate| !rate.is_zero()).or(learned) else {
            return false;
        };
        self.period = period;
        let missed = missed_refreshes(interval, period);
        let budget = period.as_nanos() as f64 * self.budget;
        let weight = 1.0 - (-interval.as_secs_f64() / THREAD_SPAN.as_secs_f64()).exp();
        let top_khz = self.topology.top_khz();
        let mut demand = 0u32;
        let mut ran_ns = 0u128;
        let mut most_cycles = 0u64;
        // Not the time since the frame before: a frame late by a refresh
        // spans two periods, and a thread that then waits for a free buffer
        // fills neither. On Endfield, misses of a game whose threads each
        // needed a little more than a period went uncounted that way, and
        // the floor never rose to them.
        let mut over_budget = false;
        for sample in threads {
            over_budget |= (sample.ran + sample.waited).as_nanos() as f64 >= budget;
            let busy = (sample.ran.as_nanos() as f64 / interval.as_nanos() as f64).min(1.0);
            ran_ns += sample.ran.as_nanos();
            most_cycles = most_cycles.max(sample.cycles);
            let room = (budget - sample.waited.as_nanos() as f64).max(budget / 4.0);
            let khz = (sample.cycles as f64 * 1e6 / room).min(f64::from(u32::MAX));
            demand = demand.max(khz as u32);
            let state = self.threads.entry(sample.thread).or_insert(ThreadState {
                busy,
                demand: khz,
                seen: at,
            });
            state.busy += (busy - state.busy) * weight;
            state.demand += (khz - state.demand) * weight;
            state.seen = at;
        }
        self.threads
            .retain(|_, state| at.saturating_sub(state.seen) < THREAD_GONE);
        // A stall, or a frame no clock reaches, says nothing of the budget.
        let savable = interval.as_nanos() < period.as_nanos() * STALL_PERIODS && demand <= top_khz;
        let cpu_missed = missed > 0 && over_budget && savable;
        if missed > 0 {
            if cpu_missed {
                self.misses.cpu += missed;
            } else {
                self.misses.other += missed;
            }
        }
        // CPU time across workers identifies an active frame. It can overlap.
        // Only a trial at a different floor can tell if CPU speed helped.
        let active = ran_ns as f64 >= period.as_nanos() as f64 * IDLE_BUSY;
        // Judge both clocks on the same outcome, including intervals that
        // move between the single-thread, group and idle classifications.
        if at >= self.calibrate_after
            && most_cycles != 0
            && interval.as_nanos() < period.as_nanos() * STALL_PERIODS
            && u128::from(most_cycles) * 1_000_000 <= u128::from(top_khz) * period.as_nanos()
        {
            self.sample.frames += 1;
            self.sample.cycles += u128::from(most_cycles);
            self.sample.active_frames += u32::from(active || over_budget);
            self.sample.lost_periods += interval.as_nanos() as f64 / period.as_nanos() as f64 - 1.0;
            if missed > 0 {
                self.sample.misses += 1;
                self.sample.active_misses += u32::from(active || over_budget);
            }
            if self.sample.frames == TRIAL_FRAMES {
                self.calibrate(at);
            }
        }
        if missed == 0 || active || over_budget {
            self.frames.push_back((at, demand.min(top_khz)));
        }
        while self
            .frames
            .front()
            .is_some_and(|(came, _)| at.saturating_sub(*came) >= WINDOW)
        {
            self.frames.pop_front();
        }
        if self.frames.len() >= MIN_FRAMES {
            self.demands_scratch.clear();
            self.demands_scratch
                .extend(self.frames.iter().map(|(_, khz)| *khz));
            let rank = self.demands_scratch.len() - 1 - self.demands_scratch.len() / UNCOVERED;
            self.target = *self.demands_scratch.select_nth_unstable(rank).1;
            self.follow(interval, cpu_missed);
        }
        self.place()
    }

    /// Moves the clock one frame `interval` toward the target.
    fn follow(&mut self, interval: Duration, cpu_missed: bool) {
        let (clock, target) = (self.clock, self.target);
        if clock == 0 || (cpu_missed && target > clock) {
            self.clock = target;
            self.moving = false;
            return;
        }
        let (now, aim) = (f64::from(clock), f64::from(target));
        self.moving |= (aim - now).abs() > now * DEADBAND;
        if !self.moving {
            return;
        }
        // A long gap does not license a long step.
        let seconds = interval.as_secs_f64().min(0.1);
        let next = if aim > now {
            aim.min(now * (1.0 + RISE * seconds)).ceil()
        } else {
            aim.max(now * (1.0 - FALL * seconds)).floor()
        };
        self.clock = next as u32;
        self.moving = self.clock != target;
    }

    /// Compare equal samples at adjacent budgets, after the clock settles.
    fn calibrate(&mut self, at: Duration) {
        let sample = std::mem::take(&mut self.sample);
        if let Some(trial) = self.trial.take() {
            let widening = self.budget > trial.previous_budget;
            let baseline = trial.baseline;
            let comparable = sample.cycles.abs_diff(baseline.cycles) <= baseline.cycles / 10;
            let (tighter, wider) = if widening {
                (baseline, sample)
            } else {
                (sample, baseline)
            };
            let tighter_won = comparable && tighter.clearly_fewer_misses(&wider);
            let keep = if widening {
                comparable && !tighter_won
            } else {
                tighter_won
            };
            if tighter_won {
                self.slower_wider = Some(SlowerBudget {
                    retry_at: at + RETRY_SLOWER_BUDGET,
                    period: self.period,
                    winner: tighter,
                });
            } else if keep {
                self.slower_wider = None;
            }
            if !keep {
                self.budget = trial.previous_budget;
                self.calibrate_after = at + RETRY_AFTER;
            }
            // Follow a proven improvement while production is still slow.
            // At the first plateau, search back toward the cheaper floor.
            self.try_wider = if widening {
                keep
            } else {
                !keep || !sample.below_cadence()
            };
            // A successful tighter trial already supplied 3000 settled
            // baseline frames for its neighbor. If it is still too slow,
            // waiting for another baseline just repeats the same holds.
            if widening || self.try_wider {
                return;
            }
        }

        let pressure = sample.pressure();
        let previous_budget = self.budget;
        let wider_loss = self.slower_wider.filter(|loss| {
            at < loss.retry_at
                && loss.period.abs_diff(self.period) <= self.period / 100
                && loss.winner.cycles.abs_diff(sample.cycles) <= loss.winner.cycles / 10
                && !sample.clearly_fewer_misses(&loss.winner)
        });
        let want_wider =
            self.budget < BUDGET_MAX && (self.try_wider || !pressure || self.budget == BUDGET_MIN);
        if want_wider && wider_loss.is_none() {
            self.budget = (self.budget / TIGHTEN).min(BUDGET_MAX);
        } else if want_wider
            && wider_loss.is_some_and(|loss| !loss.winner.clearly_fewer_misses(&sample))
        {
            // Both the last trial and its outcome still apply. Wait here
            // instead of substituting another trial in the wrong direction.
            return;
        } else if pressure && self.budget > BUDGET_MIN {
            self.budget = (self.budget * TIGHTEN).max(BUDGET_MIN);
        } else {
            return;
        }
        self.trial = Some(BudgetTrial {
            previous_budget,
            baseline: sample,
        });
        self.calibrate_after = at + WINDOW;
    }

    /// Gives every busy thread the clock; returns whether a clamp changed.
    fn place(&mut self) -> bool {
        self.busy_scratch.clear();
        self.busy_scratch.extend(
            self.threads
                .iter()
                .filter(|(_, state)| state.busy >= BUSY_MIN)
                .map(|(thread, state)| (*thread, state.demand)),
        );
        self.busy_scratch
            .sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let top = self.topology.top_cpus().unwrap_or(usize::MAX);
        self.clamps_scratch.clear();
        self.clamps_scratch.extend(
            self.busy_scratch
                .iter()
                .enumerate()
                .map(|(rank, (thread, _))| {
                    let floor = self.topology.floor(self.clock, rank < top);
                    Clamp {
                        thread: *thread,
                        floor,
                        ceiling: UTIL_MAX,
                    }
                })
                .filter(|clamp| clamp.floor > 0),
        );
        self.clamps_scratch.sort_unstable();
        let changed = self.clamps_scratch != self.clamps;
        if changed {
            std::mem::swap(&mut self.clamps, &mut self.clamps_scratch);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_nanos(16_666_667);
    /// The RedMagic 11 Pro: six cores at 3.63 GHz, two at 4.40 GHz.
    const REDMAGIC: [(u32, u32); 8] = [
        (762, 3_628_800),
        (762, 3_628_800),
        (762, 3_628_800),
        (762, 3_628_800),
        (762, 3_628_800),
        (762, 3_628_800),
        (1024, 4_396_800),
        (1024, 4_396_800),
    ];
    /// The Motorola Edge 70: three little, four middle, one prime.
    const MOTO: [(u32, u32); 8] = [
        (364, 2_000_000),
        (364, 2_000_000),
        (364, 2_000_000),
        (829, 2_800_000),
        (829, 2_800_000),
        (829, 2_800_000),
        (829, 2_800_000),
        (1024, 3_000_000),
    ];

    /// A game whose main thread spends `main` cycles a frame and whose
    /// render thread and one worker spend half and a fifth of that.
    struct Game {
        demand: FrameDemand,
        at: Duration,
    }

    impl Game {
        fn new(cpus: &[(u32, u32)]) -> Self {
            Self {
                demand: FrameDemand::new(Topology::new(cpus.iter().copied())),
                at: Duration::ZERO,
            }
        }

        fn frame_after(&mut self, gap: Duration, main: u64) -> bool {
            self.at += gap;
            let ran = |cycles: u64| Duration::from_nanos(cycles * 1_000_000 / 2_500_000);
            self.demand.frame(
                self.at,
                PERIOD,
                Some(PERIOD),
                &[
                    Sample {
                        thread: 1,
                        cycles: main,
                        ran: ran(main),
                        waited: Duration::ZERO,
                    },
                    Sample {
                        thread: 2,
                        cycles: main / 2,
                        ran: ran(main / 2),
                        waited: Duration::ZERO,
                    },
                    Sample {
                        thread: 3,
                        cycles: main / 5,
                        ran: ran(main / 5),
                        waited: Duration::ZERO,
                    },
                    Sample {
                        thread: 4,
                        cycles: 1_000,
                        ran: Duration::from_micros(1),
                        waited: Duration::ZERO,
                    },
                ],
            )
        }

        fn frames(&mut self, count: usize, main: u64) {
            for _ in 0..count {
                self.frame_after(PERIOD, main);
            }
        }

        fn clamp(&self, thread: u32) -> Option<Clamp> {
            self.demand
                .clamps()
                .iter()
                .find(|clamp| clamp.thread == thread)
                .copied()
        }

        fn floor(&self, thread: u32) -> u32 {
            self.clamp(thread).map_or(0, |clamp| clamp.floor)
        }

        fn accepted_budget(&self) -> f64 {
            self.demand
                .trial
                .map_or(self.demand.budget(), |trial| trial.previous_budget)
        }
    }

    /// Cycles that take `ms` at `ghz`.
    fn cycles(ms: f64, ghz: f64) -> u64 {
        (ms * ghz * 1e6) as u64
    }

    #[test]
    fn the_redmagic_has_two_tiers_and_no_little_one() {
        let topology = Topology::new(REDMAGIC);
        assert_eq!(topology.tiers().len(), 2);
        assert_eq!(topology.little, None);
        // 1.8 GHz on the middle tier: 762 × 1.8 / 3.63.
        assert_eq!(topology.floor(1_800_000, true), 384);
        // Past the middle tier's clock only the top tier serves.
        assert!(topology.floor(4_000_000, true) > 762);
        assert_eq!(topology.floor(4_000_000, false), 762);
    }

    #[test]
    fn floors_stay_off_the_little_tier() {
        let topology = Topology::new(MOTO);
        assert_eq!(topology.little, Some(364));
        assert_eq!(topology.floor(100_000, true), 384);
        assert_eq!(topology.floor(0, true), 0);
    }

    #[test]
    fn a_steady_game_settles_on_its_demand_and_stays_there() {
        let mut game = Game::new(&REDMAGIC);
        // 26.5 M cycles in 95 % of a period need about 1.67 GHz.
        game.frames(120, cycles(10.6, 2.5));
        let floor = game.floor(1);
        assert!((352..=368).contains(&floor), "floor {floor}");
        let mut changes = 0;
        for _ in 0..600 {
            changes += usize::from(game.frame_after(PERIOD, cycles(10.6, 2.5)));
        }
        assert_eq!(changes, 0);
        // Every busy thread takes the clock; the idle one none.
        assert_eq!(game.floor(2), floor);
        assert_eq!(game.floor(3), floor);
        assert_eq!(game.floor(4), 0);
    }

    #[test]
    fn heavy_frames_raise_the_clock_steadily_before_any_misses() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(8.0, 2.5));
        let light = game.floor(1);
        let mut heavy = Game::new(&REDMAGIC);
        heavy.frames(240, cycles(12.0, 2.5));
        let goal = heavy.floor(1);
        // A heavier scene: the target moves once a quarter of the window's
        // frames are heavy, some 80 frames on, and the clock climbs to it at
        // 10 % a second, some four seconds for half as much again.
        let mut raised_after = None;
        let mut reached_after = None;
        for frame in 1..=500 {
            game.frame_after(PERIOD, cycles(12.0, 2.5));
            if raised_after.is_none() && game.floor(1) > light {
                raised_after = Some(frame);
            }
            if reached_after.is_none() && game.floor(1) >= goal {
                reached_after = Some(frame);
            }
        }
        let raised = raised_after.unwrap();
        let reached = reached_after.unwrap();
        assert!((80..=110).contains(&raised), "raised after {raised}");
        assert!((300..=400).contains(&reached), "reached after {reached}");
        assert_eq!(game.demand.misses(), Misses::default());
    }

    #[test]
    fn the_clock_falls_slowly_once_the_heavy_frames_leave_the_window() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(600, cycles(12.0, 2.5));
        let heavy = game.floor(1);
        let mut light = Game::new(&REDMAGIC);
        light.frames(240, cycles(6.0, 2.5));
        let goal = light.floor(1);
        let mut fell_after = None;
        let mut reached_after = None;
        for frame in 1..=2400 {
            game.frame_after(PERIOD, cycles(6.0, 2.5));
            if fell_after.is_none() && game.floor(1) < heavy {
                fell_after = Some(frame);
            }
            if reached_after.is_none() && game.floor(1) <= goal {
                reached_after = Some(frame);
            }
        }
        // The window holds ten seconds, 600 frames; a quarter may be heavier.
        let fell = fell_after.unwrap();
        assert!((450..=510).contains(&fell), "fell after {fell}");
        // Halving at 5 % a second takes some 14 s.
        let reached = reached_after.unwrap();
        assert!((1200..=1400).contains(&reached), "reached after {reached}");
    }

    #[test]
    fn small_swings_of_the_target_leave_the_clock_alone() {
        let mut game = Game::new(&REDMAGIC);
        // A steady scene keeps the widest budget.
        game.frames(6000, cycles(8.0, 2.5));
        assert_eq!(game.demand.clock_khz(), game.demand.target_khz());
        assert_eq!(game.demand.budget(), BUDGET_MAX);
        let clock = game.demand.clock_khz();
        let mut changes = 0;
        // A stretch 1.5 % heavier, then one 1.5 % lighter: 3 % apart.
        for main in [cycles(8.12, 2.5), cycles(7.88, 2.5)] {
            for _ in 0..1200 {
                changes += usize::from(game.frame_after(PERIOD, main));
            }
        }
        assert_eq!(changes, 0);
        assert_eq!(game.demand.clock_khz(), clock);
    }

    #[test]
    fn a_frame_the_cpu_missed_takes_the_clock_to_the_target_at_once() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(600, cycles(8.0, 2.5));
        // The scene got heavier: the target moves once more than a quarter
        // of a window of 600 frames are heavy.
        game.frames(160, cycles(12.0, 2.5));
        assert!(game.demand.clock_khz() < game.demand.target_khz());
        // The next misses its refresh, busy all along.
        game.frame_after(Duration::from_millis(26), cycles(24.0, 2.5));
        assert_eq!(game.demand.misses().cpu, 1);
        assert_eq!(game.demand.clock_khz(), game.demand.target_khz());
    }

    #[test]
    fn the_governor_keeps_the_room_above_the_floor() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(10.6, 2.5));
        let clamp = game.clamp(1).unwrap();
        assert!(clamp.floor > 0);
        assert_eq!(clamp.ceiling, UTIL_MAX);
    }

    #[test]
    fn one_outlier_moves_nothing() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(8.0, 2.5));
        let floor = game.floor(1);
        game.frame_after(PERIOD * 6, cycles(100.0, 2.5));
        game.frames(60, cycles(8.0, 2.5));
        assert_eq!(game.floor(1), floor);
    }

    #[test]
    fn misses_the_clock_covered_are_not_the_cpus() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(8.0, 2.5));
        let budget = game.demand.budget();
        // A GPU-bound stretch: frames late, CPU work as before.
        for _ in 0..7200 {
            game.frame_after(PERIOD * 2, cycles(8.0, 2.5));
        }
        assert_eq!(game.demand.misses().cpu, 0);
        assert!(game.demand.misses().other > 1000);
        assert!(game.demand.budget() >= budget);
    }

    #[test]
    fn a_frame_late_by_its_own_work_is_the_cpus_though_its_thread_then_waits() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(8.0, 2.5));
        // 17 ms of work in a frame late by one refresh: the thread then
        // waits for a buffer, busy half the 33 ms since the frame before.
        game.frame_after(PERIOD * 2, cycles(17.0, 2.5));
        assert_eq!(game.demand.misses().cpu, 1);
        assert_eq!(game.demand.misses().other, 0);
    }

    #[test]
    fn cpu_misses_tighten_the_budget_and_clean_runs_loosen_it() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(8.0, 2.5));
        let start = game.demand.budget();
        // One frame in 150 is heavier than the clock covers and misses:
        // fewer than the window leaves uncovered, more than the target.
        for frame in 0..3200 {
            if frame % 150 == 0 {
                // Late by one refresh, busy all along, within the top clock.
                game.frame_after(Duration::from_millis(26), cycles(24.0, 2.5));
            } else {
                game.frame_after(PERIOD, cycles(8.0, 2.5));
            }
        }
        assert!(game.demand.misses().cpu > 0);
        let tightened = game.demand.budget();
        assert!(tightened < start, "{tightened} < {start}");
        // Continue through the periodic retest of the previously slower budget.
        game.frames(30000, cycles(8.0, 2.5));
        assert!(game.demand.budget() > tightened);
        assert!(game.demand.budget() <= BUDGET_MAX);
    }

    #[test]
    fn a_still_slow_winner_is_the_baseline_for_the_next_step() {
        let mut d = Game::new(&REDMAGIC).demand;
        let sample = BudgetSample {
            frames: TRIAL_FRAMES,
            active_frames: TRIAL_FRAMES,
            cycles: 300_000,
            lost_periods: 40.0,
            ..BudgetSample::default()
        };
        let first = BUDGET_MAX * TIGHTEN;
        d.budget = first;
        d.trial = Some(BudgetTrial {
            previous_budget: BUDGET_MAX,
            baseline: BudgetSample {
                lost_periods: 80.0,
                ..sample
            },
        });
        d.sample = sample;
        d.calibrate(Duration::ZERO);
        assert_eq!(d.budget, first * TIGHTEN);
        assert_eq!(d.trial.unwrap().baseline.lost_periods, 40.0);
        assert_eq!(d.calibrate_after, WINDOW);
        d.sample = sample;
        d.calibrate(Duration::from_secs(60));
        assert_eq!(d.budget, first);
        assert!(d.trial.is_none());
    }

    #[test]
    fn a_slower_neighbor_is_retested_after_work_changes_or_evidence_expires() {
        let settled = BudgetSample {
            frames: TRIAL_FRAMES,
            cycles: 300_000,
            lost_periods: 5.0,
            ..BudgetSample::default()
        };
        for changed_work in [false, true] {
            let mut d = Game::new(&REDMAGIC).demand;
            d.period = PERIOD;
            d.budget = BUDGET_MAX * TIGHTEN;
            d.trial = Some(BudgetTrial {
                previous_budget: BUDGET_MAX,
                baseline: BudgetSample {
                    lost_periods: 40.0,
                    ..settled
                },
            });
            d.sample = settled;
            d.calibrate(Duration::ZERO);
            d.sample = settled;
            d.calibrate(RETRY_AFTER);
            assert!(d.trial.is_none());
            d.sample = settled;
            if changed_work {
                d.sample.cycles /= 2;
                d.calibrate(RETRY_AFTER * 2);
            } else {
                d.calibrate(RETRY_SLOWER_BUDGET);
            }
            assert_eq!(d.budget, BUDGET_MAX);
            assert!(d.trial.is_some());
        }
    }

    #[test]
    fn ten_minutes_of_clock_independent_misses_do_not_ratchet_the_budget_down() {
        let mut game = Game::new(&REDMAGIC);
        let mut random = 17u32;
        let mut tried = false;
        while game.at < Duration::from_secs(600) {
            // Fixed seed, about 0.7% late. Short samples vary by chance.
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            let late = random % 1000 < 7;
            game.frame_after(if late { PERIOD * 2 } else { PERIOD }, cycles(6.0, 2.5));
            tried |= game.demand.trial.is_some();
        }
        assert!(tried);
        assert_eq!(game.demand.misses().cpu, 0);
        assert!((200..300).contains(&game.demand.misses().other));
        assert!(game.demand.budget() >= BUDGET_MAX * TIGHTEN);
        assert_eq!(game.accepted_budget(), BUDGET_MAX);
    }

    #[test]
    fn small_ready_overruns_keep_only_the_floor_that_recovers_throughput() {
        let mut game = Game::new(&REDMAGIC);
        let first_step = BUDGET_MAX * TIGHTEN;
        while game.at < Duration::from_secs(600) {
            // The first two rates match the RedMagic log. No individual
            // interval is long enough to count as a missed ready frame.
            let fps = if game.demand.budget() > first_step {
                58.74
            } else if game.demand.budget() == first_step {
                59.29
            } else {
                59.80
            };
            game.frame_after(Duration::from_secs_f64(1.0 / fps), cycles(6.0, 2.5));
        }
        assert_eq!(game.demand.misses(), Misses::default());
        assert_eq!(game.accepted_budget(), first_step * TIGHTEN);
    }

    #[test]
    fn a_clock_independent_throughput_deficit_gives_the_floor_back() {
        let mut game = Game::new(&REDMAGIC);
        let gap = Duration::from_secs_f64(1.0 / 58.74);
        let mut tried = false;
        while game.at < Duration::from_secs(600) {
            game.frame_after(gap, cycles(6.0, 2.5));
            tried |= game.demand.trial.is_some();
        }
        assert!(tried);
        assert_eq!(game.accepted_budget(), BUDGET_MAX);
        assert!(game.demand.budget() >= BUDGET_MAX * TIGHTEN);
    }

    #[test]
    fn ready_jitter_that_catches_up_creates_no_throughput_deficit() {
        let mut game = Game::new(&REDMAGIC);
        let jitter = Duration::from_millis(4);
        for _ in 0..TRIAL_FRAMES {
            game.frame_after(PERIOD + jitter, cycles(6.0, 2.5));
            game.frame_after(PERIOD - jitter, cycles(6.0, 2.5));
            assert_eq!(game.demand.budget(), BUDGET_MAX);
        }
    }

    #[test]
    fn a_worker_chain_keeps_extra_clock_only_while_it_saves_frames() {
        let mut game = Game::new(&REDMAGIC);
        let mut frame = 0;
        let mut rejected_wider = false;
        while game.at < Duration::from_secs(600) {
            // A 6 ms main thread and its workers miss 2% at the widest
            // budget. The remaining 0.7% persist even after tightening.
            let late = frame % 143 == 0 || (game.demand.budget() == BUDGET_MAX && frame % 75 == 0);
            let was_widening = game
                .demand
                .trial
                .is_some_and(|trial| trial.previous_budget < game.demand.budget());
            game.frame_after(if late { PERIOD * 2 } else { PERIOD }, cycles(6.0, 2.5));
            if was_widening && game.demand.trial.is_none() {
                assert!(game.demand.budget() < BUDGET_MAX);
                rejected_wider = true;
            }
            frame += 1;
        }
        assert!(rejected_wider);
        assert_eq!(game.demand.misses().cpu, 0);
        assert_eq!(game.accepted_budget(), BUDGET_MAX * TIGHTEN);

        // The extra clock stops saving frames in the next scene. The
        // irreducible misses still exceed MISS_TARGET at both budgets.
        while game.at < Duration::from_secs(1200) {
            let late = frame % 143 == 0;
            game.frame_after(if late { PERIOD * 2 } else { PERIOD }, cycles(6.0, 2.5));
            if game.accepted_budget() == BUDGET_MAX {
                break;
            }
            frame += 1;
        }
        assert_eq!(game.accepted_budget(), BUDGET_MAX);
    }

    #[test]
    fn a_menu_at_half_rate_is_the_apps_choice() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(8.0, 2.5));
        let floor = game.floor(1);
        for _ in 0..600 {
            game.frame_after(PERIOD * 2, cycles(2.0, 2.5));
        }
        assert_eq!(game.demand.misses().cpu, 0);
        assert_eq!(game.floor(1), floor);
    }

    #[test]
    fn past_the_middle_tier_only_the_busiest_threads_go_to_the_top() {
        let mut game = Game::new(&REDMAGIC);
        // 58 M cycles in 95 % of a period demand more than 3.63 GHz.
        game.frames(240, cycles(14.5, 4.0));
        assert!(game.floor(1) > 762);
        assert!(game.floor(2) > 762);
        assert_eq!(game.floor(3), 762);
        let mut moto = Game::new(&MOTO);
        moto.frames(240, cycles(14.5, 3.3));
        assert!(moto.floor(1) > 829);
        assert_eq!(moto.floor(2), 829);
    }

    #[test]
    fn waiting_for_a_cpu_leaves_less_time_to_run() {
        let topology = Topology::new(REDMAGIC);
        let mut waits = FrameDemand::new(topology.clone());
        let mut runs = FrameDemand::new(topology);
        let mut at = Duration::ZERO;
        for _ in 0..120 {
            at += PERIOD;
            let sample = |waited| Sample {
                thread: 1,
                cycles: cycles(6.0, 2.5),
                ran: Duration::from_millis(6),
                waited,
            };
            waits.frame(
                at,
                PERIOD,
                Some(PERIOD),
                &[sample(Duration::from_millis(5))],
            );
            runs.frame(at, PERIOD, Some(PERIOD), &[sample(Duration::ZERO)]);
        }
        assert!(waits.clock_khz() > runs.clock_khz());
    }

    #[test]
    fn missed_refreshes_count_whole_periods_and_stalls_once() {
        let period = PERIOD;
        assert_eq!(missed_refreshes(period, period), 0);
        assert_eq!(missed_refreshes(period * 2, period), 1);
        assert_eq!(missed_refreshes(period * 3, period), 2);
        assert_eq!(missed_refreshes(period * 10, period), 1);
    }

    #[test]
    fn content_without_a_rate_keeps_the_fastest_cadence_it_held() {
        let refresh = PERIOD / 2;
        let mut demand = FrameDemand::new(Topology::new(REDMAGIC));
        let mut at = Duration::ZERO;
        let mut frame = |demand: &mut FrameDemand, gap: Duration| {
            at += gap;
            demand.frame(at, refresh, None, &[]);
        };
        // 60 on a 120 Hz output.
        for _ in 0..240 {
            frame(&mut demand, PERIOD);
        }
        assert_eq!(demand.period(), refresh * 2);
        assert_eq!(demand.misses(), Misses::default());
        // A menu at 30 is late for 60, and not the CPU's.
        for _ in 0..120 {
            frame(&mut demand, PERIOD * 2);
        }
        assert_eq!(demand.period(), refresh * 2);
        assert_eq!(demand.misses().cpu, 0);
        assert!(demand.misses().other > 0);
        // Thirty seconds later, 30 is what the content is made at.
        for _ in 0..1000 {
            frame(&mut demand, PERIOD * 2);
        }
        assert_eq!(demand.period(), refresh * 4);
    }

    #[test]
    fn a_loading_screen_does_not_tighten_the_budget() {
        let mut game = Game::new(&REDMAGIC);
        game.frames(240, cycles(8.0, 2.5));
        let budget = game.demand.budget();
        // Thirty seconds of loading: saturated threads, frames that need
        // more than the top clock, and stalls of several periods.
        for frame in 0..900 {
            let gap = if frame % 10 == 0 {
                PERIOD * 6
            } else {
                PERIOD * 2
            };
            game.frame_after(gap, cycles(40.0, 4.4));
        }
        assert_eq!(game.demand.misses().cpu, 0);
        assert!(game.demand.budget() >= budget);
    }

    #[test]
    fn steady_state_frames_reuse_scratch_buffers_without_reallocating() {
        let mut game = Game::new(&REDMAGIC);
        // Fill the full 10-second window so capacities reach steady state.
        game.frames(700, cycles(8.0, 2.5));
        let demands_ptr = game.demand.demands_scratch.as_ptr();
        let demands_cap = game.demand.demands_scratch.capacity();
        let busy_ptr = game.demand.busy_scratch.as_ptr();
        let busy_cap = game.demand.busy_scratch.capacity();
        let clamps_ptr = game.demand.clamps.as_ptr();
        let clamps_scratch_ptr = game.demand.clamps_scratch.as_ptr();
        assert!(demands_cap >= MIN_FRAMES);
        assert!(busy_cap >= 3);

        // Steady-state frames should reuse all three scratch buffers in place.
        game.frames(120, cycles(8.0, 2.5));
        assert_eq!(game.demand.demands_scratch.as_ptr(), demands_ptr);
        assert_eq!(game.demand.demands_scratch.capacity(), demands_cap);
        assert_eq!(game.demand.busy_scratch.as_ptr(), busy_ptr);
        assert_eq!(game.demand.busy_scratch.capacity(), busy_cap);
        assert!(
            game.demand.clamps.as_ptr() == clamps_ptr
                || game.demand.clamps.as_ptr() == clamps_scratch_ptr
        );
    }
}
