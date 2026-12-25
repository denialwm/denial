//! The mixed-refresh frame pipeline.
//!
//! App buffers and Flutter only set pending state. They never create a frame.
//! Every powered output owns one timeline for Wayland callbacks, raster
//! deadlines, and presentation targets. The one Dart scene is clocked by the
//! outputs the shell moves on: each of them starts Dart frames on its own
//! edges, timed for its own presentation, so every output shows a scene built
//! for it. An output that ticks while such a frame is being built waits for
//! that scene in the engine. With nothing moving, or with an engine that does
//! not report where the scene changed, the fastest powered output clocks Dart
//! alone and slower outputs show its latest scene. Physical presentations never authorize rendering;
//! monotonic KMS timestamps only apply a bounded phase correction to a future
//! edge of the same output timeline. All due outputs are coalesced into one
//! linear decision:
//!
//! `output timelines -> client callbacks`
//! `due dirty outputs -> Skip | Render`
//!
//! A timeline with nothing to deliver does not wake the event loop. Its
//! phase is kept while idle, and the edges that passed during the sleep are
//! skipped on wake, so work arriving then meets the same edge a continuously
//! ticking timeline would have given it.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use denial_core::topology::OutputId;
use tracing::info;

use super::kms_state::Scanout;
use super::presentation_clock::PresentationBudget;

const FRAME_SCHEDULER_AUDIT_INTERVAL: Duration = Duration::from_secs(1);
const PHASE_LOCK_DEADBAND: Duration = Duration::from_micros(50);
const PHASE_LOCK_MAX_ADJUSTMENT: Duration = Duration::from_micros(500);
const PHASE_LOCK_GAIN_DIVISOR: i128 = 4;
/// Reject measured hardware intervals outside +/-5% of the mode's nominal
/// period (e.g., VRR halving or DPMS pauses) while tracking real crystal and
/// panel-PLL offsets (such as DSI panels running at 123 Hz on a 120 Hz mode).
const PERIOD_TRACK_MAX_DEV_PER_MILLE: u128 = 50;
const PERIOD_TRACK_MAX_SPAN_PERIODS: u128 = 64;
const PERIOD_TRACK_FAST_SAMPLES: u32 = 8;
const PERIOD_TRACK_FAST_EMA_DENOM: i128 = 4;
const PERIOD_TRACK_EMA_DENOM: i128 = 32;
/// How long an output keeps clocking Dart after the shell last changed on it.
const SHELL_MOTION_HOLD: Duration = Duration::from_millis(100);
/// How long an input or shell-action hint keeps clocking Dart on its target
/// output while waiting for that output's first changed draw.
const SHELL_HINT_HOLD: Duration = Duration::from_millis(250);
/// Consecutive unchanged Dart draws after which an output yields the shell
/// clock early while another output is moving or hinted.
const SHELL_STILL_DRAWS_TO_RETIRE: u8 = 2;
const SHELL_CLOCK_REPORT_INTERVAL: Duration = Duration::from_secs(60);
/// Adaptive late-phase tick scheduling limits for fixed-refresh outputs.
///
/// Delays the render wakeup inside `[vblank_edge, next_vblank_edge]` so pointer,
/// touch, and Wayland client commits are sampled closer to scanout while
/// preserving full-period fallback headroom on GPU congestion or vblank misses.
const LATE_PHASE_MAX_FRACTION_NUM: u32 = 45;
const LATE_PHASE_MAX_FRACTION_DEN: u32 = 100;
const LATE_PHASE_SAFETY_CAP: Duration = Duration::from_micros(1_500);
const LATE_PHASE_GPU_HEADROOM_FLOOR: Duration = Duration::from_micros(2_000);
const LATE_PHASE_GPU_HEADROOM_START: Duration = Duration::from_micros(2_500);
const LATE_PHASE_RAMP_STEP: Duration = Duration::from_micros(150);
const LATE_PHASE_ECN_CUT: Duration = Duration::from_micros(1_000);
const LATE_PHASE_ECN_BUMP: Duration = Duration::from_micros(500);
const LATE_PHASE_MISS_BUMP: Duration = Duration::from_micros(1_000);
const LATE_PHASE_HEADROOM_DECAY: Duration = Duration::from_micros(50);
const LATE_PHASE_CLEAN_STREAK_RAMP: u32 = 6;
const LATE_PHASE_CLEAN_STREAK_DECAY: u32 = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FrameTick {
    pub(super) output: OutputId,
    pub(super) sequence: u64,
    /// Stable period derived from the configured output mode. Phase locking
    /// moves presentation targets but never changes this cadence identity.
    pub(super) nominal_interval: Duration,
    /// Learned physical refresh period for this output, initialized to
    /// `nominal_interval` and refined from consecutive fixed-refresh KMS
    /// presentation edges.
    pub(super) effective_interval: Duration,
    /// Phase-corrected duration from this render deadline to its target.
    pub(super) interval: Duration,
    pub(super) render_deadline: Instant,
    pub(super) presentation_target: Instant,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct PendingFrame {
    pub(super) flutter_requested: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FrameAction {
    Skip,
    Render { flutter_output: Option<OutputId> },
}

/// Where an output frame shows the cursor. Every capture of the frame on
/// screen, Denial's own screenshots and Wayland clients alike, asks this one
/// question before it takes the pixels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FrameCursor {
    /// The cursor is not on this output, or nothing shows one.
    #[default]
    Absent,
    /// The scene drew the cursor into the image.
    Image,
    /// The cursor plane shows it, outside the image.
    Plane,
    /// A capture that wants no cursor held it back for this frame.
    Withheld,
}

impl FrameCursor {
    /// Whether a capture that does or does not want the cursor can take this
    /// frame as it is.
    pub(crate) fn serves(self, wants_cursor: bool) -> bool {
        match self {
            Self::Absent => true,
            Self::Image => wants_cursor,
            Self::Plane | Self::Withheld => !wants_cursor,
        }
    }
}

/// What the captures waiting on each output need from the cursor.
#[derive(Debug, Default)]
pub(crate) struct CaptureCursorDemand {
    with_cursor: Vec<OutputId>,
    without_cursor: Vec<OutputId>,
}

impl CaptureCursorDemand {
    pub(crate) fn want(&mut self, output: OutputId, wants_cursor: bool) {
        let outputs = if wants_cursor {
            &mut self.with_cursor
        } else {
            &mut self.without_cursor
        };
        if !outputs.contains(&output) {
            outputs.push(output);
        }
    }

    pub(crate) fn wants_cursor(&self, output: OutputId) -> bool {
        self.with_cursor.contains(&output)
    }

    pub(crate) fn wants_none(&self, output: OutputId) -> bool {
        self.without_cursor.contains(&output)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct OutputFrameRequest {
    pub(super) tick: FrameTick,
    pub(super) dirty_serial: u64,
    pub(super) lock_frame_token: u64,
    pub(super) fingerprint_epoch: u64,
    pub(super) cursor: FrameCursor,
    /// When true, this output must submit to the GPU and KMS even if its
    /// composed scene reports empty frame damage.
    pub(super) must_present: bool,
}

impl OutputFrameRequest {
    pub(super) fn hardware_cursor(&self) -> bool {
        self.cursor == FrameCursor::Plane
    }
}

#[derive(Debug, Default)]
struct DirtyOutput {
    serial: u64,
    /// Highest dirty serial that requires a real GPU/KMS present even if the
    /// shell scene reports empty damage (0 when only a Dart frame dirtied this
    /// output).
    force_present_serial: u64,
    // A newer buffer can arrive while an older render is in flight. Track
    // which update last dirtied each texture so completing that older render
    // retires only the texture generations it actually covered.
    texture_ids: BTreeMap<i64, u64>,
}

#[derive(Clone, Copy, Debug)]
struct ShellHint {
    output: OutputId,
    at: Instant,
    /// Earliest draw timestamp after the hinted output clocked a Dart frame.
    dispatched_at: Option<Instant>,
}

#[derive(Debug)]
pub(super) struct FrameScheduler {
    outputs: OutputTimelines,
    configured_outputs: BTreeSet<OutputId>,
    dirty_outputs: BTreeMap<OutputId, DirtyOutput>,
    render_requests: Vec<OutputFrameRequest>,
    render_texture_ids: BTreeSet<i64>,
    available_outputs: Vec<OutputId>,
    next_dirty_serial: u64,
    flutter_request_latched: bool,
    flutter_outputs_dirty: bool,
    flutter_tick: Option<FrameTick>,
    last_flutter_target_by_output: BTreeMap<OutputId, Instant>,
    /// Dart frame times are render deadlines; they must only advance.
    last_flutter_deadline: Option<Instant>,
    /// Render deadline of the most recently dispatched Dart frame.
    last_flutter_dispatch_at: Option<Instant>,
    /// The engine reports where the shell scene changed, so the outputs it
    /// moves on can clock Dart.
    clock_by_motion: bool,
    /// When the shell scene last changed on each output.
    shell_motion: BTreeMap<OutputId, Instant>,
    /// Consecutive unchanged Dart draws per output while still in `shell_motion`.
    still_dart_draws: BTreeMap<OutputId, (Instant, u8)>,
    /// Output targeted by recent shell input or a monitor-scoped shell action.
    shell_hint: Option<ShellHint>,
    /// Output currently under the compositor pointer; used as the cold clock
    /// before motion or hints arrive.
    pointer_output: Option<OutputId>,
    clock_report: ShellClockReport,
    onset: Option<ShellOnset>,
    onsets_traced: u32,
    ticks_idle: bool,
    audit: Option<FrameSchedulerAudit>,
}

/// Dart resting this long before a frame request starts a traced animation.
const SHELL_ONSET_REST: Duration = Duration::from_millis(150);
/// How long, and how many Dart frames, one start is traced.
const SHELL_ONSET_SPAN: Duration = Duration::from_millis(400);
const SHELL_ONSET_DART_FRAMES: usize = 10;
const SHELL_ONSET_PRESENTS: usize = 6;
/// Traced starts per session.
const SHELL_ONSET_LIMIT: u32 = 30;

/// The first Dart frames of an animation after the shell rested: which output
/// clocked each, when the shell first moved where, and when each output
/// presented. Times are milliseconds after Dart asked for the first frame.
#[derive(Debug)]
struct ShellOnset {
    requested: Instant,
    rest: Option<Duration>,
    dart: Vec<(OutputId, Instant, Instant)>,
    moved: BTreeMap<OutputId, Instant>,
    presented: BTreeMap<OutputId, Vec<(Instant, Instant)>>,
    waits: u32,
}

impl ShellOnset {
    fn ms(&self, at: Instant) -> String {
        let delta = if at >= self.requested {
            at.duration_since(self.requested).as_secs_f64()
        } else {
            -self.requested.duration_since(at).as_secs_f64()
        };
        format!("{:.1}", delta * 1000.)
    }

    fn report(&self, report: &ShellClockReport) {
        let dart = self
            .dart
            .iter()
            .map(|(output, deadline, target)| {
                format!(
                    "{}@{}>{}",
                    report.name(*output),
                    self.ms(*deadline),
                    self.ms(*target)
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let moved = self
            .moved
            .iter()
            .map(|(output, at)| format!("{}@{}", report.name(*output), self.ms(*at)))
            .collect::<Vec<_>>()
            .join(" ");
        let presented = self
            .presented
            .iter()
            .map(|(output, presents)| {
                let presents = presents
                    .iter()
                    .map(|(target, at)| format!("{}/{}", self.ms(*target), self.ms(*at)))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("{}[{presents}]", report.name(*output))
            })
            .collect::<Vec<_>>()
            .join(" ");
        info!(
            rest_ms = self.rest.map(|rest| rest.as_millis() as u64),
            waits = self.waits,
            %dart,
            %moved,
            %presented,
            "shell animation start"
        );
    }
}

/// Which outputs clocked Dart and where the shell moved, logged once a minute.
#[derive(Debug)]
struct ShellClockReport {
    started: Instant,
    names: BTreeMap<OutputId, String>,
    dart_frames: BTreeMap<OutputId, u64>,
    motion_draws: BTreeMap<OutputId, u64>,
}

impl ShellClockReport {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            names: BTreeMap::new(),
            dart_frames: BTreeMap::new(),
            motion_draws: BTreeMap::new(),
        }
    }

    fn name(&self, output: OutputId) -> String {
        self.names
            .get(&output)
            .cloned()
            .unwrap_or_else(|| format!("{}", output.0))
    }

    fn counts(&self, counts: &BTreeMap<OutputId, u64>) -> String {
        counts
            .iter()
            .map(|(output, count)| format!("{}={count}", self.name(*output)))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn maybe_report(&mut self, now: Instant, clock_by_motion: bool) {
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed < SHELL_CLOCK_REPORT_INTERVAL {
            return;
        }
        if !self.dart_frames.is_empty() {
            info!(
                interval_s = elapsed.as_secs(),
                clock_by_motion,
                dart_frames = %self.counts(&self.dart_frames),
                shell_moved_draws = %self.counts(&self.motion_draws),
                "shell frame clock"
            );
        }
        self.started = now;
        self.dart_frames.clear();
        self.motion_draws.clear();
    }
}

#[derive(Debug)]
struct FrameSchedulerAudit {
    interval_started: Instant,
    dirty_updates: u64,
    output_ticks: u64,
    dirty_output_ticks: u64,
    unavailable_output_ticks: u64,
    scheduler_unavailable_ticks: u64,
    target_unavailable_ticks: u64,
    render_requests: u64,
}

impl FrameSchedulerAudit {
    fn new() -> Self {
        Self {
            interval_started: Instant::now(),
            dirty_updates: 0,
            output_ticks: 0,
            dirty_output_ticks: 0,
            unavailable_output_ticks: 0,
            scheduler_unavailable_ticks: 0,
            target_unavailable_ticks: 0,
            render_requests: 0,
        }
    }

    fn record_step(&mut self, output_ticks: usize, dirty_ticks: usize, unavailable_ticks: usize) {
        self.output_ticks = self.output_ticks.saturating_add(output_ticks as u64);
        self.dirty_output_ticks = self.dirty_output_ticks.saturating_add(dirty_ticks as u64);
        self.unavailable_output_ticks = self
            .unavailable_output_ticks
            .saturating_add(unavailable_ticks as u64);
    }

    fn maybe_report(&mut self) {
        let elapsed = self.interval_started.elapsed();
        if elapsed < FRAME_SCHEDULER_AUDIT_INTERVAL {
            return;
        }
        info!(
            target: "deniald::render_audit",
            source = "frame_scheduler",
            interval_ms = elapsed.as_secs_f64() * 1_000.0,
            dirty_updates = self.dirty_updates,
            output_ticks = self.output_ticks,
            dirty_output_ticks = self.dirty_output_ticks,
            unavailable_output_ticks = self.unavailable_output_ticks,
            scheduler_unavailable_ticks = self.scheduler_unavailable_ticks,
            target_unavailable_ticks = self.target_unavailable_ticks,
            render_requests = self.render_requests,
            "Denial output-timeline decision audit"
        );
        self.interval_started = Instant::now();
        self.dirty_updates = 0;
        self.output_ticks = 0;
        self.dirty_output_ticks = 0;
        self.unavailable_output_ticks = 0;
        self.scheduler_unavailable_ticks = 0;
        self.target_unavailable_ticks = 0;
        self.render_requests = 0;
    }
}

impl FrameScheduler {
    pub(super) fn new(scanouts: &[Scanout], now: Instant) -> Self {
        Self {
            outputs: OutputTimelines::new(scanouts, now),
            configured_outputs: scanouts.iter().map(|scanout| scanout.output.id).collect(),
            dirty_outputs: BTreeMap::new(),
            render_requests: Vec::with_capacity(scanouts.len()),
            render_texture_ids: BTreeSet::new(),
            available_outputs: Vec::with_capacity(scanouts.len()),
            next_dirty_serial: 0,
            flutter_request_latched: false,
            flutter_outputs_dirty: false,
            flutter_tick: None,
            last_flutter_target_by_output: BTreeMap::new(),
            last_flutter_deadline: None,
            last_flutter_dispatch_at: None,
            clock_by_motion: false,
            shell_motion: BTreeMap::new(),
            still_dart_draws: BTreeMap::new(),
            shell_hint: None,
            pointer_output: None,
            clock_report: ShellClockReport {
                names: output_names(scanouts),
                ..ShellClockReport::new(now)
            },
            onset: None,
            onsets_traced: 0,
            ticks_idle: false,
            audit: super::render_audit_enabled().then(FrameSchedulerAudit::new),
        }
    }

    /// Lets the outputs the shell moves on clock Dart. Without it the fastest
    /// output clocks Dart alone.
    pub(super) fn set_clock_by_motion(&mut self, enabled: bool) {
        self.clock_by_motion = enabled;
    }

    /// Records which output currently contains the compositor pointer.
    pub(super) fn set_pointer_output(&mut self, output: Option<OutputId>) {
        self.pointer_output = output.filter(|id| self.configured_outputs.contains(id));
    }

    /// Hints that shell interaction targeted `output` at `at`, so cold starts
    /// clock Dart directly on `output` before its first changed draw completes.
    pub(super) fn hint_shell_output(&mut self, output: OutputId, at: Instant) {
        if !self.configured_outputs.contains(&output) {
            return;
        }
        self.shell_hint = Some(ShellHint {
            output,
            at,
            dispatched_at: None,
        });
    }

    /// The shell scene changed on `output` in a draw at `at`.
    pub(super) fn record_shell_motion(&mut self, output: OutputId, at: Instant) {
        if !self.configured_outputs.contains(&output) {
            return;
        }
        let last = self.shell_motion.entry(output).or_insert(at);
        *last = (*last).max(at);
        if let Some(onset) = self.onset.as_mut() {
            onset.moved.entry(output).or_insert(at);
        }
        *self.clock_report.motion_draws.entry(output).or_default() += 1;
    }

    /// Records one output view draw from the rasterizer: `changed` is true
    /// when the shell scene itself changed on `output` (not only client
    /// textures).
    pub(super) fn record_shell_scene_draw(&mut self, output: OutputId, changed: bool, at: Instant) {
        if !self.configured_outputs.contains(&output) {
            return;
        }
        if changed {
            self.record_shell_motion(output, at);
            self.still_dart_draws.remove(&output);
            if self.shell_hint.is_some_and(|hint| hint.output == output) {
                self.shell_hint = None;
            }
            return;
        }
        if self.shell_hint.is_some_and(|hint| {
            hint.output == output
                && hint
                    .dispatched_at
                    .is_some_and(|dispatched| at >= dispatched)
        }) {
            self.shell_hint = None;
        }
        let Some(dispatched) = self.last_flutter_dispatch_at else {
            return;
        };
        if at < dispatched || !self.shell_motion.contains_key(&output) {
            return;
        }
        let entry = self
            .still_dart_draws
            .entry(output)
            .or_insert((dispatched, 0));
        if entry.0 != dispatched || entry.1 == 0 {
            entry.0 = dispatched;
            entry.1 = entry.1.saturating_add(1);
        }
        if entry.1 >= SHELL_STILL_DRAWS_TO_RETIRE && self.other_shell_output_active(output, at) {
            self.shell_motion.remove(&output);
            self.still_dart_draws.remove(&output);
        }
    }

    fn shell_moving(&self, output: OutputId, now: Instant) -> bool {
        self.shell_motion
            .get(&output)
            .is_some_and(|at| now.saturating_duration_since(*at) <= SHELL_MOTION_HOLD)
    }

    fn shell_hint_active(&self, output: OutputId, now: Instant) -> bool {
        self.shell_hint.is_some_and(|hint| {
            hint.output == output && now.saturating_duration_since(hint.at) <= SHELL_HINT_HOLD
        })
    }

    fn other_shell_output_active(&self, excluding: OutputId, now: Instant) -> bool {
        self.outputs.timelines.iter().any(|timeline| {
            let candidate = timeline.source.output;
            candidate != excluding
                && (self.shell_moving(candidate, now) || self.shell_hint_active(candidate, now))
        })
    }

    /// The due tick that starts the next Dart frame: the most urgent one of an
    /// output the shell moves on or was just interacted on; when cold, the
    /// pointer's output (falling back to the fastest output) so secondary
    /// monitors clock frame 1 on their own cadence instead of stalling on the
    /// fastest monitor.
    fn choose_flutter_tick(&self, now: Instant) -> Option<FrameTick> {
        let advances = |tick: &FrameTick| {
            self.available_outputs.contains(&tick.output)
                && self
                    .last_flutter_deadline
                    .is_none_or(|deadline| tick.render_deadline > deadline)
                && self
                    .last_flutter_target_by_output
                    .get(&tick.output)
                    .is_none_or(|target| tick.presentation_target > *target)
        };
        if !self.clock_by_motion {
            return self.outputs.flutter_tick().filter(advances);
        }
        let any_active = self.outputs.timelines.iter().any(|timeline| {
            let output = timeline.source.output;
            self.shell_moving(output, now) || self.shell_hint_active(output, now)
        });
        if any_active {
            return self
                .outputs
                .ticks()
                .iter()
                .copied()
                .filter(|tick| {
                    (self.shell_moving(tick.output, now)
                        || self.shell_hint_active(tick.output, now))
                        && advances(tick)
                })
                .min_by_key(|tick| tick.presentation_target);
        }
        let preferred = self
            .pointer_output
            .filter(|output| self.outputs.contains(*output))
            .or(self.outputs.flutter_output)?;
        let preferred_tick = self
            .outputs
            .ticks()
            .iter()
            .copied()
            .find(|tick| tick.output == preferred);
        if let Some(tick) = preferred_tick {
            if advances(&tick) {
                return Some(tick);
            }
            if !self.available_outputs.contains(&preferred) {
                return self
                    .outputs
                    .ticks()
                    .iter()
                    .copied()
                    .filter(advances)
                    .min_by_key(|tick| tick.presentation_target);
            }
        }
        None
    }

    pub(super) fn reconfigure(&mut self, scanouts: &[Scanout], now: Instant) {
        let configured_outputs = scanouts.iter().map(|scanout| scanout.output.id).collect();
        self.clock_report.names = output_names(scanouts);
        let powered_sources = scanouts
            .iter()
            .filter(|scanout| scanout.powered)
            .map(timeline_source)
            .collect();
        self.reconfigure_sources(configured_outputs, powered_sources, now);
    }

    fn reconfigure_sources(
        &mut self,
        configured_outputs: BTreeSet<OutputId>,
        powered_sources: Vec<TimelineSource>,
        now: Instant,
    ) {
        let activated_outputs = powered_sources
            .iter()
            .filter(|source| !self.outputs.contains(source.output))
            .map(|source| source.output)
            .collect::<Vec<_>>();
        self.configured_outputs = configured_outputs;
        // Preserve per-output last target only for outputs whose timeline is
        // untouched; a refresh-rate change or power cycle resets its timeline.
        self.last_flutter_target_by_output.retain(|output, _| {
            powered_sources.iter().any(|source| {
                source.output == *output
                    && self
                        .outputs
                        .timelines
                        .iter()
                        .any(|timeline| timeline.source == *source)
            })
        });
        self.outputs.reconfigure(&powered_sources, now);
        self.dirty_outputs
            .retain(|output, _| self.configured_outputs.contains(output));
        self.shell_motion
            .retain(|output, _| self.configured_outputs.contains(output));
        self.still_dart_draws
            .retain(|output, _| self.configured_outputs.contains(output));
        if self
            .shell_hint
            .is_some_and(|hint| !self.configured_outputs.contains(&hint.output))
        {
            self.shell_hint = None;
        }
        if self
            .pointer_output
            .is_some_and(|output| !self.configured_outputs.contains(&output))
        {
            self.pointer_output = None;
        }
        for output in activated_outputs {
            // The stable framebuffer restored by DPMS may predate a source
            // already queued while this output was parked. Force one fresh
            // projection even when no client submits another buffer after
            // wake; any retained texture damage remains attached below.
            self.mark_output_dirty(output);
        }
        if self.outputs.is_parked() {
            self.flutter_request_latched = false;
            self.flutter_outputs_dirty = false;
            self.flutter_tick = None;
        }
    }

    pub(super) fn mark_app_dirty(
        &mut self,
        output: OutputId,
        texture_ids: impl IntoIterator<Item = i64>,
    ) {
        if !self.configured_outputs.contains(&output) {
            return;
        }
        let serial = self.allocate_dirty_serial();
        let dirty = self.dirty_outputs.entry(output).or_default();
        dirty.serial = serial;
        dirty.force_present_serial = serial;
        for texture_id in texture_ids {
            dirty.texture_ids.insert(texture_id, serial);
        }
        if let Some(audit) = self.audit.as_mut() {
            audit.dirty_updates = audit.dirty_updates.saturating_add(1);
        }
    }

    pub(super) fn mark_output_dirty(&mut self, output: OutputId) {
        self.mark_app_dirty(output, std::iter::empty());
    }

    /// Output `output` presents again even if its scene is unchanged: its
    /// next flip carries something of the CRTC's own (a gamma LUT).
    pub(super) fn force_output_present(&mut self, output: OutputId) {
        let serial = self.allocate_dirty_serial();
        let dirty = self.dirty_outputs.entry(output).or_default();
        dirty.serial = serial;
        dirty.force_present_serial = serial;
    }

    pub(super) fn mark_all_dirty(&mut self) {
        for index in 0..self.outputs.timelines.len() {
            let output = self.outputs.timelines[index].source.output;
            let serial = self.allocate_dirty_serial();
            let dirty = self.dirty_outputs.entry(output).or_default();
            dirty.serial = serial;
            dirty.force_present_serial = serial;
        }
    }

    /// Marks every powered output dirty for a new Dart frame without forcing a
    /// GPU/KMS present on outputs whose composed scene ends up unchanged.
    fn mark_all_dirty_for_flutter(&mut self) {
        for index in 0..self.outputs.timelines.len() {
            let output = self.outputs.timelines[index].source.output;
            let serial = self.allocate_dirty_serial();
            self.dirty_outputs.entry(output).or_default().serial = serial;
        }
    }

    pub(super) fn complete_render(&mut self, output: OutputId, dirty_serial: u64) {
        let remove_output = self.dirty_outputs.get_mut(&output).is_some_and(|dirty| {
            if dirty_serial == 0 || !serial_at_or_before(dirty_serial, dirty.serial) {
                return false;
            }
            if dirty.force_present_serial != 0
                && serial_at_or_before(dirty.force_present_serial, dirty_serial)
            {
                dirty.force_present_serial = 0;
            }
            dirty
                .texture_ids
                .retain(|_, texture_serial| !serial_at_or_before(*texture_serial, dirty_serial));
            dirty.serial == dirty_serial
        });
        if remove_output {
            self.dirty_outputs.remove(&output);
        }
    }

    pub(super) fn observe_presentation_budget(
        &mut self,
        output: OutputId,
        budget: PresentationBudget,
    ) {
        self.outputs.observe_presentation_budget(output, budget);
    }

    pub(super) fn observe_presentation(
        &mut self,
        output: OutputId,
        presentation_target: Instant,
        presented_at: Instant,
        sequence: Option<u64>,
        track_period: bool,
        wake_from_idle: bool,
    ) {
        self.outputs.observe_presentation(
            output,
            presentation_target,
            presented_at,
            sequence,
            track_period,
            wake_from_idle,
        );
        if let Some(onset) = self.onset.as_mut()
            && presented_at >= onset.requested
        {
            let presents = onset.presented.entry(output).or_default();
            if presents.len() < SHELL_ONSET_PRESENTS {
                presents.push((presentation_target, presented_at));
            }
        }
    }

    /// Starts tracing when Dart asks for a frame after resting.
    fn begin_onset(&mut self, now: Instant) {
        let rest = self
            .last_flutter_deadline
            .map(|deadline| now.saturating_duration_since(deadline));
        if self.onset.is_some()
            || self.onsets_traced >= SHELL_ONSET_LIMIT
            || rest.is_some_and(|rest| rest < SHELL_ONSET_REST)
        {
            return;
        }
        self.onsets_traced += 1;
        self.onset = Some(ShellOnset {
            requested: now,
            rest,
            dart: Vec::with_capacity(SHELL_ONSET_DART_FRAMES),
            moved: BTreeMap::new(),
            presented: BTreeMap::new(),
            waits: 0,
        });
    }

    fn finish_onset(&mut self, now: Instant) {
        if self.onset.as_ref().is_some_and(|onset| {
            onset.dart.len() >= SHELL_ONSET_DART_FRAMES
                || now.saturating_duration_since(onset.requested) >= SHELL_ONSET_SPAN
        }) && let Some(onset) = self.onset.take()
        {
            onset.report(&self.clock_report);
        }
    }

    pub(super) fn flutter_frame_dispatched(&mut self) {
        let tick = self
            .flutter_tick
            .take()
            .expect("a dispatched Flutter frame must retain its clock tick");
        debug_assert!(
            self.last_flutter_deadline
                .is_none_or(|deadline| tick.render_deadline > deadline)
        );
        // Track each output's last presentation target independently so an
        // output never double-targets its own physical refresh, while a slower
        // output's further-out target cannot starve a faster output's edges.
        self.last_flutter_target_by_output
            .insert(tick.output, tick.presentation_target);
        self.last_flutter_deadline = Some(tick.render_deadline);
        self.last_flutter_dispatch_at = Some(tick.render_deadline);
        if let Some(hint) = self.shell_hint.as_mut()
            && hint.output == tick.output
        {
            hint.dispatched_at = Some(tick.render_deadline.max(hint.at));
        }
        self.flutter_request_latched = false;
        if let Some(onset) = self.onset.as_mut() {
            onset
                .dart
                .push((tick.output, tick.render_deadline, tick.presentation_target));
        }
        self.finish_onset(tick.render_deadline);
        self.flutter_outputs_dirty = false;
        *self
            .clock_report
            .dart_frames
            .entry(tick.output)
            .or_default() += 1;
        self.clock_report
            .maybe_report(tick.render_deadline, self.clock_by_motion);
    }

    fn allocate_dirty_serial(&mut self) -> u64 {
        self.next_dirty_serial = self.next_dirty_serial.wrapping_add(1).max(1);
        self.next_dirty_serial
    }

    pub(super) fn step_with_output_readiness(
        &mut self,
        now: Instant,
        pending: PendingFrame,
        mut output_available: impl FnMut(OutputId) -> (bool, bool),
    ) -> FrameAction {
        if pending.flutter_requested && !self.flutter_request_latched {
            self.flutter_request_latched = true;
            self.begin_onset(now);
        }
        self.finish_onset(now);

        self.outputs.advance(now);
        self.render_requests.clear();
        self.render_texture_ids.clear();
        self.available_outputs.clear();
        self.available_outputs
            .extend(
                self.outputs
                    .ticks()
                    .iter()
                    .map(|tick| tick.output)
                    .filter(|output| {
                        let (scheduler, target) = output_available(*output);
                        if let Some(audit) = self.audit.as_mut() {
                            audit.scheduler_unavailable_ticks += u64::from(!scheduler);
                            audit.target_unavailable_ticks += u64::from(!target);
                        }
                        scheduler && target
                    }),
            );
        self.flutter_tick = None;
        let flutter_tick = self
            .flutter_request_latched
            .then(|| self.choose_flutter_tick(now))
            .flatten();
        if self.flutter_request_latched
            && flutter_tick.is_none()
            && let Some(onset) = self.onset.as_mut()
        {
            onset.waits += 1;
        }
        if flutter_tick.is_some() && !self.flutter_outputs_dirty {
            self.mark_all_dirty_for_flutter();
            self.flutter_outputs_dirty = true;
        }
        let dirty_ticks = self
            .outputs
            .ticks()
            .iter()
            .filter(|tick| self.dirty_outputs.contains_key(&tick.output))
            .count();
        let unavailable_ticks = self
            .outputs
            .ticks()
            .iter()
            .filter(|tick| {
                self.dirty_outputs.contains_key(&tick.output)
                    && !self.available_outputs.contains(&tick.output)
            })
            .count();

        for tick in self.outputs.ticks().iter().copied() {
            if !self.available_outputs.contains(&tick.output) {
                continue;
            }
            let Some(dirty) = self.dirty_outputs.get(&tick.output) else {
                continue;
            };
            self.render_requests.push(OutputFrameRequest {
                tick,
                dirty_serial: dirty.serial,
                lock_frame_token: 0,
                fingerprint_epoch: 0,
                cursor: Default::default(),
                must_present: dirty.force_present_serial != 0,
            });
            self.render_texture_ids
                .extend(dirty.texture_ids.keys().copied());
        }
        if let Some(audit) = self.audit.as_mut() {
            audit.record_step(self.outputs.ticks().len(), dirty_ticks, unavailable_ticks);
            audit.render_requests = audit
                .render_requests
                .saturating_add(self.render_requests.len() as u64);
            audit.maybe_report();
        }

        if self.render_requests.is_empty() {
            FrameAction::Skip
        } else {
            self.flutter_tick = flutter_tick.filter(|tick| {
                self.render_requests
                    .iter()
                    .any(|request| request.tick.output == tick.output)
            });
            FrameAction::Render {
                flutter_output: self.flutter_tick.map(|tick| tick.output),
            }
        }
    }

    pub(super) fn output_ticks(&self) -> &[FrameTick] {
        self.outputs.ticks()
    }

    pub(super) fn output_tick_due(&self, now: Instant) -> bool {
        self.outputs
            .timelines
            .iter()
            .any(|timeline| now >= timeline.wakeup_at())
    }

    pub(super) fn next_tick(&self, output: OutputId) -> Option<Instant> {
        self.outputs
            .timelines
            .iter()
            .find(|timeline| timeline.source.output == output)
            .map(|timeline| timeline.next_tick)
    }

    pub(super) fn output_dirty(&self, output: OutputId) -> bool {
        self.dirty_outputs.contains_key(&output)
    }

    /// A client-only render for the same output generation. It never advances
    /// the clock or consumes a Dart vsync baton.
    pub(super) fn direct_slot_request(
        &self,
        tick: FrameTick,
        texture: i64,
        start: Instant,
    ) -> Option<OutputFrameRequest> {
        let dirty = self.dirty_outputs.get(&tick.output)?;
        // Leave mixed damage and a newer output-wide change to the regular tick.
        if dirty.texture_ids.len() != 1 || dirty.texture_ids.get(&texture) != Some(&dirty.serial) {
            return None;
        }
        Some(OutputFrameRequest {
            tick: FrameTick {
                render_deadline: start,
                interval: tick.presentation_target.checked_duration_since(start)?,
                ..tick
            },
            dirty_serial: dirty.serial,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: true,
        })
    }

    pub(super) fn render_requests(&self) -> &[OutputFrameRequest] {
        &self.render_requests
    }

    pub(super) fn render_requests_and_textures_mut(
        &mut self,
    ) -> (&mut [OutputFrameRequest], impl Iterator<Item = i64> + '_) {
        (
            &mut self.render_requests,
            self.render_texture_ids.iter().copied(),
        )
    }

    #[cfg(test)]
    pub(super) fn render_texture_ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.render_texture_ids.iter().copied()
    }

    pub(super) fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        if self.ticks_idle {
            return timeout;
        }
        self.outputs.limit_dispatch_timeout(now, timeout)
    }

    /// Whether the scheduler itself has work for the next output tick.
    pub(super) fn wants_ticks(&self) -> bool {
        self.flutter_request_latched || !self.dirty_outputs.is_empty()
    }

    /// Marks the coming event-loop sleep as idle when no tick consumer is
    /// pending, so the output edges no longer bound its timeout.
    pub(super) fn idle_ticks(&mut self, idle: bool) {
        self.ticks_idle = idle;
    }

    /// Ends an idle sleep by skipping the edges that passed during it.
    pub(super) fn resume_ticks(&mut self, now: Instant) {
        if std::mem::take(&mut self.ticks_idle) {
            self.outputs.skip_elapsed_edges(now);
        }
    }
}

// Serial zero is reserved. Outstanding renders are bounded, so the usual
// half-range wrapping comparison also handles the practically unreachable
// u64 rollover without treating a newer texture as already presented.
fn serial_at_or_before(candidate: u64, reference: u64) -> bool {
    reference.wrapping_sub(candidate) < (1_u64 << 63)
}

#[derive(Debug)]
struct OutputTimelines {
    timelines: Vec<OutputTimeline>,
    ticks: Vec<FrameTick>,
    flutter_output: Option<OutputId>,
}

impl OutputTimelines {
    fn new(scanouts: &[Scanout], now: Instant) -> Self {
        let mut timelines = Self {
            timelines: Vec::with_capacity(scanouts.len()),
            ticks: Vec::with_capacity(scanouts.len()),
            flutter_output: None,
        };
        let powered_sources = scanouts
            .iter()
            .filter(|scanout| scanout.powered)
            .map(timeline_source)
            .collect::<Vec<_>>();
        timelines.replace(&powered_sources, now);
        timelines
    }

    fn reconfigure(&mut self, sources: &[TimelineSource], now: Instant) {
        let sources_match = self.timelines.len() == sources.len()
            && sources.iter().all(|source| {
                self.timelines
                    .iter()
                    .any(|timeline| timeline.source == *source)
            });
        if sources_match {
            return;
        }
        // Preserve trained phase-lock and crystal-drift state for every output
        // whose nominal interval did not change; only reset added or
        // interval-changed outputs.
        let mut previous = std::mem::take(&mut self.timelines);
        self.timelines.reserve(sources.len());
        for &source in sources {
            if let Some(index) = previous
                .iter()
                .position(|timeline| timeline.source == source)
            {
                self.timelines.push(previous.swap_remove(index));
            } else {
                self.timelines.push(OutputTimeline::new(source, now));
            }
        }
        self.flutter_output = self
            .timelines
            .iter()
            .map(|timeline| timeline.source)
            .min_by_key(|source| (source.interval, source.output))
            .map(|source| source.output);
        self.ticks.clear();
    }

    fn replace(&mut self, sources: &[TimelineSource], now: Instant) {
        self.timelines.clear();
        self.timelines.extend(
            sources
                .iter()
                .copied()
                .map(|source| OutputTimeline::new(source, now)),
        );
        self.flutter_output = self
            .timelines
            .iter()
            .map(|timeline| timeline.source)
            .min_by_key(|source| (source.interval, source.output))
            .map(|source| source.output);
        self.ticks.clear();
    }

    fn advance(&mut self, now: Instant) {
        self.ticks.clear();
        for timeline in &mut self.timelines {
            if let Some(tick) = timeline.take_tick(now) {
                self.ticks.push(tick);
            }
        }
    }

    fn ticks(&self) -> &[FrameTick] {
        &self.ticks
    }

    fn flutter_tick(&self) -> Option<FrameTick> {
        let output = self.flutter_output?;
        self.ticks
            .iter()
            .copied()
            .find(|tick| tick.output == output)
    }

    fn is_parked(&self) -> bool {
        self.timelines.is_empty()
    }

    fn contains(&self, output: OutputId) -> bool {
        self.timelines
            .iter()
            .any(|timeline| timeline.source.output == output)
    }

    fn observe_presentation(
        &mut self,
        output: OutputId,
        presentation_target: Instant,
        presented_at: Instant,
        sequence: Option<u64>,
        track_period: bool,
        wake_from_idle: bool,
    ) {
        if let Some(timeline) = self
            .timelines
            .iter_mut()
            .find(|timeline| timeline.source.output == output)
        {
            timeline.observe_presentation(
                presentation_target,
                presented_at,
                sequence,
                track_period,
                wake_from_idle,
            );
        }
    }

    fn observe_presentation_budget(&mut self, output: OutputId, budget: PresentationBudget) {
        if let Some(timeline) = self
            .timelines
            .iter_mut()
            .find(|timeline| timeline.source.output == output)
        {
            timeline.observe_presentation_budget(budget);
        }
    }

    fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        self.timelines.iter().fold(timeout, |timeout, timeline| {
            timeout.min(timeline.wakeup_at().saturating_duration_since(now))
        })
    }

    fn skip_elapsed_edges(&mut self, now: Instant) {
        for timeline in &mut self.timelines {
            timeline.skip_elapsed_edges(now);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TimelineSource {
    output: OutputId,
    interval: Duration,
}

/// Closed-loop late-phase tick controller for one fixed-refresh output.
///
/// Tracks CPU work, GPU congestion (`!in_fences_ready` Early Congestion
/// Notification), and vblank misses to shift `wakeup_at = next_tick + tick_delay`
/// later in the refresh interval when headroom is plentiful, snapping back to
/// zero immediately on misses and cutting promptly on GPU congestion.
#[derive(Clone, Copy, Debug)]
struct AdaptiveTickPhase {
    tick_delay: Duration,
    cpu_work_envelope: Duration,
    gpu_work_envelope: Duration,
    gpu_headroom: Duration,
    clean_streak: u32,
}

impl AdaptiveTickPhase {
    fn new(period: Duration) -> Self {
        Self {
            tick_delay: Duration::ZERO,
            cpu_work_envelope: Duration::ZERO,
            gpu_work_envelope: Duration::ZERO,
            gpu_headroom: Self::initial_gpu_headroom(period),
            clean_streak: 0,
        }
    }

    fn initial_gpu_headroom(period: Duration) -> Duration {
        ((period * 30) / 100).min(LATE_PHASE_GPU_HEADROOM_START)
    }

    fn floor_gpu_headroom(period: Duration) -> Duration {
        ((period * 24) / 100).min(LATE_PHASE_GPU_HEADROOM_FLOOR)
    }

    fn max_gpu_headroom(period: Duration) -> Duration {
        (period * 65) / 100
    }

    fn reset(&mut self, period: Duration) {
        self.tick_delay = Duration::ZERO;
        self.cpu_work_envelope = Duration::ZERO;
        self.gpu_work_envelope = Duration::ZERO;
        self.gpu_headroom = Self::initial_gpu_headroom(period);
        self.clean_streak = 0;
    }

    fn decay_envelope(envelope: &mut Duration, sample: Duration) {
        if sample >= *envelope {
            *envelope = sample;
        } else {
            let excess = envelope.saturating_sub(sample);
            *envelope = envelope.saturating_sub(excess / 16);
        }
    }

    fn observe(&mut self, period: Duration, budget: PresentationBudget) {
        if period.is_zero() {
            return;
        }
        if !budget.on_time {
            self.tick_delay = Duration::ZERO;
            self.clean_streak = 0;
            self.gpu_headroom = (self.gpu_headroom + LATE_PHASE_MISS_BUMP)
                .min(Self::max_gpu_headroom(period));
            Self::decay_envelope(&mut self.cpu_work_envelope, budget.cpu_work);
            if let Some(gpu_work) = budget.gpu_work {
                Self::decay_envelope(&mut self.gpu_work_envelope, gpu_work);
            }
            return;
        }
        if !budget.in_fences_ready {
            self.clean_streak = 0;
            self.tick_delay = self.tick_delay.saturating_sub(LATE_PHASE_ECN_CUT);
            self.gpu_headroom = (self.gpu_headroom + LATE_PHASE_ECN_BUMP)
                .min(Self::max_gpu_headroom(period));
            Self::decay_envelope(&mut self.cpu_work_envelope, budget.cpu_work);
            if let Some(gpu_work) = budget.gpu_work {
                Self::decay_envelope(&mut self.gpu_work_envelope, gpu_work);
            }
            return;
        }

        Self::decay_envelope(&mut self.cpu_work_envelope, budget.cpu_work);
        if let Some(gpu_work) = budget.gpu_work {
            Self::decay_envelope(&mut self.gpu_work_envelope, gpu_work);
        }
        self.clean_streak = self.clean_streak.saturating_add(1);
        if self.clean_streak >= LATE_PHASE_CLEAN_STREAK_DECAY {
            let floor = Self::floor_gpu_headroom(period);
            if self.gpu_headroom > floor {
                self.gpu_headroom = self
                    .gpu_headroom
                    .saturating_sub(LATE_PHASE_HEADROOM_DECAY)
                    .max(floor);
            }
        }

        let safety = (period / 6).min(LATE_PHASE_SAFETY_CAP);
        let work_need = match budget.gpu_work {
            Some(_) => self.gpu_work_envelope.max(self.cpu_work_envelope),
            None => self.cpu_work_envelope + self.gpu_headroom,
        };
        let total_budget = work_need + budget.submit_lead + safety;
        let max_delay = (period * LATE_PHASE_MAX_FRACTION_NUM) / LATE_PHASE_MAX_FRACTION_DEN;
        let desired = period.saturating_sub(total_budget).min(max_delay);

        if desired < self.tick_delay {
            self.tick_delay = desired;
        } else if self.clean_streak >= LATE_PHASE_CLEAN_STREAK_RAMP {
            self.tick_delay = (self.tick_delay + LATE_PHASE_RAMP_STEP).min(desired);
        }
    }
}

#[derive(Debug)]
struct OutputTimeline {
    source: TimelineSource,
    /// Learned physical refresh period, initialized to `source.interval` and
    /// tracked within +/-5% from consecutive fixed-refresh KMS timestamps so
    /// timelines stay phase-locked to panels whose true crystal or PLL differs
    /// from the rounded DRM mode rate (e.g. 90.025 Hz vs 90 Hz, or 123.18 Hz
    /// vs 120 Hz).
    effective_interval: Duration,
    last_presented: Option<(Instant, Option<u64>)>,
    period_samples: u32,
    /// Allow a large phase step on the first physical presentation after
    /// startup, mode change, or an idle sleep so phase locks within 1-2 frames
    /// instead of slewing over 20+ frames.
    snap_phase_on_next_presentation: bool,
    next_tick: Instant,
    last_tick_deadline: Option<Instant>,
    next_sequence: u64,
    pending_phase_adjustment_nanos: i64,
    phase: AdaptiveTickPhase,
}

impl OutputTimeline {
    fn new(source: TimelineSource, now: Instant) -> Self {
        Self {
            source,
            effective_interval: source.interval,
            last_presented: None,
            period_samples: 0,
            snap_phase_on_next_presentation: true,
            next_tick: now,
            last_tick_deadline: None,
            next_sequence: 1,
            pending_phase_adjustment_nanos: 0,
            phase: AdaptiveTickPhase::new(source.interval),
        }
    }

    fn wakeup_at(&self) -> Instant {
        self.next_tick + self.phase.tick_delay
    }

    fn observe_presentation_budget(&mut self, budget: PresentationBudget) {
        self.phase.observe(self.effective_interval, budget);
    }

    fn update_effective_interval(
        &mut self,
        presented_at: Instant,
        sequence: Option<u64>,
        track_period: bool,
        wake_from_idle: bool,
    ) {
        if !track_period {
            self.last_presented = None;
            return;
        }
        let Some((previous_at, previous_sequence)) =
            self.last_presented.replace((presented_at, sequence))
        else {
            return;
        };
        if wake_from_idle {
            // Across an idle pause a PSR/DRRS panel can shift its vblank phase
            // or drop its refresh rate; re-anchor `last_presented` to this flip
            // without letting the idle gap skew the learned physical period.
            return;
        }
        let Some(dt) = presented_at.checked_duration_since(previous_at) else {
            return;
        };
        let current_ns = self.effective_interval.as_nanos().max(1);
        let nominal_ns = self.source.interval.as_nanos().max(1);
        let dt_ns = dt.as_nanos();
        let periods = match (previous_sequence, sequence) {
            (Some(prev_seq), Some(seq)) => {
                let seq_delta = u128::from((seq as u32).wrapping_sub(prev_seq as u32));
                if seq_delta == 0 || seq_delta > PERIOD_TRACK_MAX_SPAN_PERIODS {
                    return;
                }
                seq_delta
            }
            _ => {
                let est = (dt_ns + current_ns / 2) / current_ns;
                if est == 0 || est > PERIOD_TRACK_MAX_SPAN_PERIODS {
                    return;
                }
                // Without hardware vblank sequence deltas, require the
                // timestamp delta to sit cleanly near an integer multiple of
                // the current period so pauses or glitches cannot corrupt it.
                if dt_ns.abs_diff(est * current_ns) > current_ns / 4 {
                    return;
                }
                est
            }
        };
        let measured_ns = (dt_ns + periods / 2) / periods;
        let max_dev = (nominal_ns * PERIOD_TRACK_MAX_DEV_PER_MILLE) / 1000;
        if measured_ns.abs_diff(nominal_ns) > max_dev {
            return;
        }
        let denom = if self.period_samples < PERIOD_TRACK_FAST_SAMPLES {
            PERIOD_TRACK_FAST_EMA_DENOM
        } else {
            PERIOD_TRACK_EMA_DENOM
        };
        let weight = (periods as i128).min(if denom == PERIOD_TRACK_FAST_EMA_DENOM {
            denom
        } else {
            8
        });
        let delta = measured_ns as i128 - current_ns as i128;
        let step = (delta * weight) / denom;
        self.effective_interval = Duration::from_nanos((current_ns as i128 + step) as u64);
        self.period_samples = self.period_samples.saturating_add(1);
    }

    fn observe_presentation(
        &mut self,
        presentation_target: Instant,
        presented_at: Instant,
        sequence: Option<u64>,
        track_period: bool,
        wake_from_idle: bool,
    ) {
        self.update_effective_interval(presented_at, sequence, track_period, wake_from_idle);
        if wake_from_idle {
            self.phase.reset(self.effective_interval);
            // When no subsequent tick has been emitted yet, re-anchor directly
            // onto the wake flip's physical edge so frame 2 targets the very
            // next hardware vblank with zero phase error and no skipped refresh,
            // while preserving strict deadline and target monotonicity.
            if self.next_tick == presentation_target
                && self
                    .last_tick_deadline
                    .is_none_or(|deadline| presented_at > deadline)
                && presented_at + self.effective_interval > self.next_tick
            {
                self.next_tick = presented_at;
                self.pending_phase_adjustment_nanos = 0;
                self.snap_phase_on_next_presentation = false;
                return;
            }
            // If a newer tick was already emitted (or the wake timestamp could
            // not safely move `next_tick` directly), arm the fast bounded snap
            // even if the loop never ran `skip_elapsed_edges`.
            self.snap_phase_on_next_presentation = true;
        }
        let phase_error = nearest_phase_error(
            signed_instant_delta(presented_at, presentation_target),
            self.effective_interval,
        );
        if phase_error.unsigned_abs() <= PHASE_LOCK_DEADBAND.as_nanos() {
            self.snap_phase_on_next_presentation = false;
            return;
        }

        if self.snap_phase_on_next_presentation {
            // Keep each frame's presentation target strictly monotonic (at
            // least 2/3 of an interval after its render deadline) while
            // collapsing even a worst-case half-period error in 2 frames.
            let snap_limit = (self.effective_interval.as_nanos() / 3) as i128;
            let correction = phase_error.clamp(-snap_limit, snap_limit);
            self.pending_phase_adjustment_nanos = correction as i64;
            if phase_error.unsigned_abs() <= snap_limit as u128 {
                self.snap_phase_on_next_presentation = false;
            }
            return;
        }

        let limit = PHASE_LOCK_MAX_ADJUSTMENT.as_nanos() as i128;
        let correction = (phase_error / PHASE_LOCK_GAIN_DIVISOR).clamp(-limit, limit);
        let pending = i128::from(self.pending_phase_adjustment_nanos) + correction;
        self.pending_phase_adjustment_nanos = pending.clamp(-limit, limit) as i64;
    }

    /// Moves the next tick to the first edge at or after `now`, keeping the
    /// phase and counting the skipped edges in the sequence.
    fn skip_elapsed_edges(&mut self, now: Instant) {
        self.phase.reset(self.effective_interval);
        if now <= self.next_tick {
            return;
        }
        let interval = self.effective_interval;
        let interval_nanos = interval.as_nanos().max(1);
        let skipped = now
            .duration_since(self.next_tick)
            .as_nanos()
            .div_ceil(interval_nanos);
        self.next_tick = advance_deadline(self.next_tick, interval, skipped);
        self.next_sequence = self.next_sequence.wrapping_add(skipped as u64);
        if skipped >= 4 {
            self.snap_phase_on_next_presentation = true;
        }
    }

    fn take_tick(&mut self, now: Instant) -> Option<FrameTick> {
        let wakeup = self.wakeup_at();
        if now < wakeup {
            return None;
        }

        let interval = self.effective_interval;
        let interval_nanos = interval.as_nanos().max(1);
        let delay = self.phase.tick_delay;
        let missed_periods = now.saturating_duration_since(wakeup).as_nanos() / interval_nanos;
        let edge = advance_deadline(self.next_tick, interval, missed_periods);
        let render_deadline = edge + delay;
        self.last_tick_deadline = Some(render_deadline);
        let sequence = self.next_sequence.wrapping_add(missed_periods as u64);
        let nominal_next_tick = edge + interval;
        self.next_tick = shift_instant(
            nominal_next_tick,
            std::mem::take(&mut self.pending_phase_adjustment_nanos),
        );
        self.next_sequence = sequence.wrapping_add(1);
        let presentation_target = self.next_tick;
        Some(FrameTick {
            output: self.source.output,
            sequence,
            nominal_interval: self.source.interval,
            effective_interval: interval,
            interval: presentation_target.saturating_duration_since(render_deadline),
            render_deadline,
            presentation_target,
        })
    }
}

fn signed_instant_delta(lhs: Instant, rhs: Instant) -> i128 {
    if lhs >= rhs {
        lhs.duration_since(rhs).as_nanos() as i128
    } else {
        -(rhs.duration_since(lhs).as_nanos() as i128)
    }
}

fn nearest_phase_error(delta_nanos: i128, interval: Duration) -> i128 {
    let period = interval.as_nanos().max(1) as i128;
    let mut error = delta_nanos % period;
    let half_period = period / 2;
    if error > half_period {
        error -= period;
    } else if error < -half_period {
        error += period;
    }
    error
}

fn shift_instant(instant: Instant, adjustment_nanos: i64) -> Instant {
    if adjustment_nanos >= 0 {
        instant + Duration::from_nanos(adjustment_nanos as u64)
    } else {
        instant - Duration::from_nanos(adjustment_nanos.unsigned_abs())
    }
}

fn advance_deadline(mut deadline: Instant, interval: Duration, mut periods: u128) -> Instant {
    while periods > 0 {
        let chunk = periods.min(u128::from(u32::MAX)) as u32;
        deadline += interval * chunk;
        periods -= u128::from(chunk);
    }
    deadline
}

fn output_names(scanouts: &[Scanout]) -> BTreeMap<OutputId, String> {
    scanouts
        .iter()
        .map(|scanout| (scanout.output.id, scanout.output.name.clone()))
        .collect()
}

fn timeline_source(scanout: &Scanout) -> TimelineSource {
    TimelineSource {
        output: scanout.output.id,
        interval: refresh_interval(scanout),
    }
}

fn refresh_interval(scanout: &Scanout) -> Duration {
    let refresh_millihz =
        u64::try_from(denial_kms::mode_refresh::output_mode(scanout.shown_mode()).refresh)
            .ok()
            .filter(|refresh| *refresh > 0)
            .unwrap_or(60_000);
    Duration::from_nanos(1_000_000_000_000 / refresh_millihz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_client_damage_keeps_the_tick_identity_and_atomic_target() {
        let now = Instant::now();
        let output = OutputId(7);
        let interval = Duration::from_millis(16);
        let tick = FrameTick {
            output,
            sequence: 43,
            render_deadline: now,
            presentation_target: now + interval,
            interval,
            nominal_interval: interval,
            effective_interval: interval,
        };
        let mut scheduler = FrameScheduler::new(&[], now);
        scheduler.configured_outputs.insert(output);
        scheduler.mark_app_dirty(output, [10]);
        let start = now + Duration::from_millis(5);
        assert!(scheduler.direct_slot_request(tick, 11, start).is_none());
        scheduler.mark_app_dirty(output, [11]);
        assert!(scheduler.direct_slot_request(tick, 11, start).is_none());
        let serial = scheduler.dirty_outputs[&output].serial;
        scheduler.complete_render(output, serial);
        scheduler.mark_app_dirty(output, [11]);
        let req = scheduler.direct_slot_request(tick, 11, start).unwrap();
        assert_eq!(req.tick.sequence, tick.sequence);
        assert_eq!(req.tick.render_deadline, start);
        assert_eq!(
            req.tick.render_deadline + req.tick.interval,
            tick.presentation_target
        );
        assert_eq!(req.tick.presentation_target, tick.presentation_target);
        scheduler.mark_app_dirty(output, [11]);
        scheduler.complete_render(output, req.dirty_serial);
        assert!(
            scheduler.output_dirty(output),
            "successor damage survives publication"
        );
    }

    #[test]
    fn completing_an_older_render_retires_only_its_texture_updates() {
        let output = OutputId(7);
        let mut scheduler = FrameScheduler::new(&[], Instant::now());
        scheduler.configured_outputs.insert(output);
        scheduler.mark_app_dirty(output, [4, 10]);
        let first_serial = scheduler.dirty_outputs[&output].serial;

        // The active window commits again while the frame including both
        // windows is still in flight. Its new buffer must survive completion,
        // but the idle window must not stay dirty for every later frame.
        scheduler.mark_app_dirty(output, [10]);
        let second_serial = scheduler.dirty_outputs[&output].serial;
        scheduler.complete_render(output, first_serial);

        let dirty = &scheduler.dirty_outputs[&output];
        assert_eq!(dirty.serial, second_serial);
        assert_eq!(dirty.texture_ids.keys().copied().collect::<Vec<_>>(), [10]);
        assert_eq!(dirty.texture_ids[&10], second_serial);

        scheduler.complete_render(output, second_serial);
        assert!(!scheduler.dirty_outputs.contains_key(&output));
    }

    #[test]
    fn completing_an_older_render_keeps_newer_non_texture_damage() {
        let output = OutputId(7);
        let mut scheduler = FrameScheduler::new(&[], Instant::now());
        scheduler.configured_outputs.insert(output);
        scheduler.mark_app_dirty(output, [4]);
        let first_serial = scheduler.dirty_outputs[&output].serial;
        scheduler.mark_output_dirty(output);
        let second_serial = scheduler.dirty_outputs[&output].serial;

        scheduler.complete_render(output, first_serial);
        let dirty = &scheduler.dirty_outputs[&output];
        assert_eq!(dirty.serial, second_serial);
        assert!(dirty.texture_ids.is_empty());
        scheduler.complete_render(output, second_serial);
        assert!(!scheduler.dirty_outputs.contains_key(&output));
    }

    #[test]
    fn texture_retirement_handles_serial_wraparound() {
        let output = OutputId(7);
        let mut scheduler = FrameScheduler::new(&[], Instant::now());
        scheduler.configured_outputs.insert(output);
        scheduler.next_dirty_serial = u64::MAX - 1;
        scheduler.mark_app_dirty(output, [4]);
        scheduler.mark_app_dirty(output, [10]);
        assert_eq!(scheduler.dirty_outputs[&output].serial, 1);

        scheduler.complete_render(output, u64::MAX);
        assert_eq!(
            scheduler.dirty_outputs[&output]
                .texture_ids
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [10]
        );
        scheduler.complete_render(output, 1);
        assert!(!scheduler.dirty_outputs.contains_key(&output));
    }

    #[test]
    fn phase_correction_does_not_change_cadence_identity() {
        let now = Instant::now();
        let nominal = Duration::from_micros(8_333);
        let mut timeline = OutputTimeline::new(
            TimelineSource {
                output: OutputId(7),
                interval: nominal,
            },
            now,
        );

        let first = timeline.take_tick(now).expect("initial tick");
        assert_eq!(first.nominal_interval, nominal);
        assert_eq!(first.interval, nominal);

        timeline.pending_phase_adjustment_nanos = 100_000;
        let second_deadline = timeline.next_tick;
        let second = timeline
            .take_tick(second_deadline)
            .expect("phase-corrected tick");
        assert_eq!(second.nominal_interval, nominal);
        assert_eq!(second.interval, nominal + Duration::from_micros(100));
        assert_eq!(
            second.presentation_target,
            second.render_deadline + second.interval
        );
    }

    #[test]
    fn unrelated_wakes_do_not_duplicate_ticks_or_delay_new_client_damage() {
        let now = Instant::now();
        let output = OutputId(7);
        let mut scheduler = FrameScheduler::new(&[], now);
        scheduler.configured_outputs.insert(output);
        scheduler.outputs.replace(
            &[TimelineSource {
                output,
                interval: Duration::from_millis(16),
            }],
            now,
        );

        let mut dispatched_ticks = 0;
        if scheduler.output_tick_due(now) {
            assert_eq!(
                scheduler
                    .step_with_output_readiness(now, PendingFrame::default(), |_| { (true, true) }),
                FrameAction::Skip
            );
            dispatched_ticks += scheduler.output_ticks().len();
        }
        let next_tick = scheduler.outputs.timelines[0].next_tick;
        for wake in [
            now + Duration::from_millis(2),
            now + Duration::from_millis(9),
        ] {
            assert!(!scheduler.output_tick_due(wake));
        }

        // A client becomes ready just before the deadline. The event loop
        // collects its damage, and the next due tick must render it once.
        scheduler.mark_app_dirty(output, [42]);
        assert!(!scheduler.output_tick_due(next_tick - Duration::from_micros(1)));
        assert_eq!(dispatched_ticks, 1);
        assert!(scheduler.output_tick_due(next_tick));
        assert_eq!(
            scheduler.step_with_output_readiness(next_tick, PendingFrame::default(), |_| {
                (true, true)
            }),
            FrameAction::Render {
                flutter_output: None
            }
        );
        dispatched_ticks += scheduler.output_ticks().len();
        assert_eq!(dispatched_ticks, 2);
        assert_eq!(scheduler.render_requests().len(), 1);
        assert_eq!(scheduler.render_requests()[0].tick.output, output);
        assert_eq!(scheduler.render_texture_ids().collect::<Vec<_>>(), [42]);
    }

    const FAST: OutputId = OutputId(4);
    const SLOW: OutputId = OutputId(5);

    fn mixed_refresh_scheduler(now: Instant, clock_by_motion: bool) -> FrameScheduler {
        let mut scheduler = FrameScheduler::new(&[], now);
        scheduler.configured_outputs.extend([FAST, SLOW]);
        scheduler.outputs.replace(
            &[
                TimelineSource {
                    output: FAST,
                    interval: Duration::from_nanos(4_166_667),
                },
                TimelineSource {
                    output: SLOW,
                    interval: Duration::from_nanos(6_058_528),
                },
            ],
            now,
        );
        scheduler.set_clock_by_motion(clock_by_motion);
        scheduler
    }

    /// Dart asks for a frame continuously for 100 ms while the shell moves on
    /// `moving`; returns the ticks that started Dart frames.
    fn run_shell_clock(
        scheduler: &mut FrameScheduler,
        start: Instant,
        moving: &[OutputId],
    ) -> Vec<FrameTick> {
        let mut clock = Vec::new();
        let mut now = start;
        while now < start + Duration::from_millis(100) {
            for output in moving {
                scheduler.record_shell_motion(*output, now);
            }
            if scheduler.output_tick_due(now) {
                let action = scheduler.step_with_output_readiness(
                    now,
                    PendingFrame {
                        flutter_requested: true,
                    },
                    |_| (true, true),
                );
                if let FrameAction::Render {
                    flutter_output: Some(_),
                } = action
                {
                    clock.push(scheduler.flutter_tick.expect("a Dart frame keeps its tick"));
                    scheduler.flutter_frame_dispatched();
                }
                for request in scheduler.render_requests().to_vec() {
                    scheduler.complete_render(request.tick.output, request.dirty_serial);
                }
            }
            now += Duration::from_micros(50);
        }
        clock
    }

    #[test]
    fn without_motion_reports_the_fastest_output_clocks_dart() {
        let now = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(now, false);
        let clock = run_shell_clock(&mut scheduler, now, &[SLOW]);
        assert!(clock.len() >= 23);
        assert!(clock.iter().all(|tick| tick.output == FAST));
    }

    #[test]
    fn the_output_the_shell_moves_on_clocks_dart_at_its_own_rate() {
        let now = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(now, true);
        let clock = run_shell_clock(&mut scheduler, now, &[SLOW]);
        assert!(clock.len() >= 15);
        assert!(clock.iter().all(|tick| tick.output == SLOW));
        // Every Dart frame is timed for the slow output's own edges.
        for pair in clock.windows(2) {
            assert_eq!(
                pair[1].render_deadline - pair[0].render_deadline,
                Duration::from_nanos(6_058_528)
            );
        }
    }

    #[test]
    fn motion_on_both_outputs_clocks_dart_on_both_with_advancing_frame_times() {
        let now = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(now, true);
        let clock = run_shell_clock(&mut scheduler, now, &[FAST, SLOW]);
        let fast = clock.iter().filter(|tick| tick.output == FAST).count();
        let slow = clock.iter().filter(|tick| tick.output == SLOW).count();
        assert!(fast >= 22, "fast output clocked {fast} frames");
        assert!(slow >= 13, "slow output clocked {slow} frames");
        // Render deadlines strictly advance globally; each output's
        // presentation targets strictly advance on its own timeline.
        for pair in clock.windows(2) {
            assert!(pair[1].render_deadline > pair[0].render_deadline);
        }
        for output in [FAST, SLOW] {
            let output_ticks: Vec<_> = clock
                .iter()
                .filter(|tick| tick.output == output)
                .collect();
            for pair in output_ticks.windows(2) {
                assert!(pair[1].presentation_target > pair[0].presentation_target);
            }
        }
    }

    #[test]
    fn mixed_240hz_and_60hz_motion_does_not_starve_240hz() {
        let now = Instant::now();
        let mut scheduler = FrameScheduler::new(&[], now);
        scheduler.configured_outputs.extend([FAST, SLOW]);
        scheduler.outputs.replace(
            &[
                TimelineSource {
                    output: FAST,
                    interval: Duration::from_nanos(4_166_667),
                },
                TimelineSource {
                    output: SLOW,
                    interval: Duration::from_nanos(16_666_667),
                },
            ],
            now,
        );
        // Offset SLOW by 1 ms so its 60 Hz edges land between 240 Hz edges and
        // clock Dart on their own deadline.
        scheduler.outputs.timelines[1].next_tick = now + Duration::from_millis(1);
        scheduler.set_clock_by_motion(true);

        let clock = run_shell_clock(&mut scheduler, now, &[FAST, SLOW]);
        let fast = clock.iter().filter(|tick| tick.output == FAST).count();
        let slow = clock.iter().filter(|tick| tick.output == SLOW).count();
        assert!(fast >= 22, "240 Hz output was starved: only {fast} frames");
        assert!(slow >= 5, "60 Hz output clocked only {slow} frames");
        for pair in clock.windows(2) {
            assert!(pair[1].render_deadline > pair[0].render_deadline);
        }
        for output in [FAST, SLOW] {
            let output_ticks: Vec<_> = clock
                .iter()
                .filter(|tick| tick.output == output)
                .collect();
            for pair in output_ticks.windows(2) {
                assert!(pair[1].presentation_target > pair[0].presentation_target);
            }
        }
    }

    #[test]
    fn reconfigure_preserves_phase_lock_on_untouched_outputs() {
        let now = Instant::now();
        let fast_120 = Duration::from_nanos(8_333_333);
        let fast_60 = Duration::from_nanos(16_666_667);
        let slow_nominal = Duration::from_nanos(11_111_111);
        let slow_physical = Duration::from_nanos(11_108_000);
        let mut scheduler = FrameScheduler::new(&[], now);
        scheduler.configured_outputs.extend([FAST, SLOW]);
        scheduler.outputs.replace(
            &[
                TimelineSource {
                    output: FAST,
                    interval: fast_120,
                },
                TimelineSource {
                    output: SLOW,
                    interval: slow_nominal,
                },
            ],
            now,
        );

        // Train SLOW's effective interval and phase lock.
        let mut phys_edge = now;
        for _ in 0..60 {
            let slow = scheduler
                .outputs
                .timelines
                .iter_mut()
                .find(|t| t.source.output == SLOW)
                .unwrap();
            let tick = slow.take_tick(slow.next_tick).expect("slow tick");
            phys_edge += slow_physical;
            slow.observe_presentation(tick.presentation_target, phys_edge, None, true, false);
        }
        let slow_before = scheduler
            .outputs
            .timelines
            .iter()
            .find(|t| t.source.output == SLOW)
            .unwrap();
        let saved_effective = slow_before.effective_interval;
        let saved_last_presented = slow_before.last_presented;
        let saved_next_tick = slow_before.next_tick;
        let saved_sequence = slow_before.next_sequence;
        let saved_snap = slow_before.snap_phase_on_next_presentation;
        assert_ne!(saved_effective, slow_nominal);
        assert!(!saved_snap);

        // Switch FAST from 120 Hz to 60 Hz while SLOW stays at 90 Hz.
        let switch_at = phys_edge + Duration::from_millis(1);
        scheduler.reconfigure_sources(
            BTreeSet::from([FAST, SLOW]),
            vec![
                TimelineSource {
                    output: FAST,
                    interval: fast_60,
                },
                TimelineSource {
                    output: SLOW,
                    interval: slow_nominal,
                },
            ],
            switch_at,
        );

        let slow_after = scheduler
            .outputs
            .timelines
            .iter()
            .find(|t| t.source.output == SLOW)
            .unwrap();
        assert_eq!(slow_after.effective_interval, saved_effective);
        assert_eq!(slow_after.last_presented, saved_last_presented);
        assert_eq!(slow_after.next_tick, saved_next_tick);
        assert_eq!(slow_after.next_sequence, saved_sequence);
        assert_eq!(slow_after.snap_phase_on_next_presentation, saved_snap);

        let fast_after = scheduler
            .outputs
            .timelines
            .iter()
            .find(|t| t.source.output == FAST)
            .unwrap();
        assert_eq!(fast_after.source.interval, fast_60);
        assert_eq!(fast_after.effective_interval, fast_60);
        assert_eq!(fast_after.next_tick, switch_at);
        assert_eq!(fast_after.next_sequence, 1);
        assert!(fast_after.snap_phase_on_next_presentation);
    }

    #[test]
    fn an_output_stops_clocking_dart_once_the_shell_rests_there() {
        let now = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(now, true);
        scheduler.record_shell_motion(SLOW, now);
        let later = now + SHELL_MOTION_HOLD + Duration::from_millis(1);
        let clock = run_shell_clock(&mut scheduler, later, &[]);
        assert!(!clock.is_empty());
        assert!(clock.iter().all(|tick| tick.output == FAST));
    }

    fn idle_scheduler(now: Instant, output: OutputId, interval: Duration) -> FrameScheduler {
        let mut scheduler = FrameScheduler::new(&[], now);
        scheduler.configured_outputs.insert(output);
        scheduler
            .outputs
            .replace(&[TimelineSource { output, interval }], now);
        assert!(scheduler.output_tick_due(now));
        scheduler.step_with_output_readiness(now, PendingFrame::default(), |_| (true, true));
        scheduler
    }

    #[test]
    fn an_idle_timeline_does_not_bound_the_event_loop_sleep() {
        let now = Instant::now();
        let output = OutputId(7);
        let mut scheduler = idle_scheduler(now, output, Duration::from_millis(16));
        let timeout = Duration::from_secs(1);

        assert!(!scheduler.wants_ticks());
        assert_eq!(
            scheduler.limit_dispatch_timeout(now, timeout),
            Duration::from_millis(16)
        );
        scheduler.idle_ticks(true);
        assert_eq!(scheduler.limit_dispatch_timeout(now, timeout), timeout);

        scheduler.mark_output_dirty(output);
        assert!(scheduler.wants_ticks());
    }

    #[test]
    fn work_after_an_idle_sleep_meets_the_next_edge_of_the_same_phase() {
        let now = Instant::now();
        let output = OutputId(7);
        let interval = Duration::from_millis(16);
        let mut scheduler = idle_scheduler(now, output, interval);
        let first_sequence = scheduler.output_ticks()[0].sequence;

        // The loop sleeps through 62 edges and wakes 5 ms after the last one
        // because a client commits.
        scheduler.idle_ticks(true);
        let wake = now + interval * 62 + Duration::from_millis(5);
        scheduler.resume_ticks(wake);
        scheduler.mark_app_dirty(output, [42]);

        let edge = now + interval * 63;
        assert!(!scheduler.output_tick_due(wake));
        assert_eq!(
            scheduler.limit_dispatch_timeout(wake, Duration::from_secs(1)),
            edge - wake
        );
        assert!(scheduler.output_tick_due(edge));
        assert_eq!(
            scheduler.step_with_output_readiness(edge, PendingFrame::default(), |_| (true, true)),
            FrameAction::Render {
                flutter_output: None
            }
        );
        let tick = scheduler.render_requests()[0].tick;
        assert_eq!(tick.render_deadline, edge);
        assert_eq!(tick.presentation_target, edge + interval);
        assert_eq!(tick.sequence, first_sequence + 63);
    }

    #[test]
    fn a_late_wake_without_an_idle_sleep_still_takes_the_missed_edge() {
        let now = Instant::now();
        let output = OutputId(7);
        let interval = Duration::from_millis(16);
        let mut scheduler = idle_scheduler(now, output, interval);

        let late = now + interval * 2 + Duration::from_millis(5);
        scheduler.resume_ticks(late);
        scheduler.mark_output_dirty(output);
        assert!(scheduler.output_tick_due(late));
        scheduler.step_with_output_readiness(late, PendingFrame::default(), |_| (true, true));
        assert_eq!(
            scheduler.render_requests()[0].tick.render_deadline,
            now + interval * 2
        );
    }

    #[test]
    fn a_capture_takes_only_frames_that_show_the_cursor_as_it_asked() {
        use FrameCursor::*;
        for (cursor, with, without) in [
            (Absent, true, true),
            (Image, true, false),
            (Plane, false, true),
            (Withheld, false, true),
        ] {
            assert_eq!(cursor.serves(true), with, "{cursor:?} with cursor");
            assert_eq!(cursor.serves(false), without, "{cursor:?} without cursor");
        }
    }

    #[test]
    fn capture_demand_keeps_each_output_once_per_wish() {
        let mut demand = CaptureCursorDemand::default();
        demand.want(OutputId(1), false);
        demand.want(OutputId(1), false);
        demand.want(OutputId(2), true);
        assert!(demand.wants_none(OutputId(1)));
        assert!(!demand.wants_cursor(OutputId(1)));
        assert!(demand.wants_cursor(OutputId(2)));
        assert!(!demand.wants_none(OutputId(3)));
        assert_eq!(demand.without_cursor.len(), 1);
    }

    #[test]
    fn tracks_physical_refresh_period_to_prevent_idle_phase_drift() {
        let now = Instant::now();
        // DRM reports nominal 90.000 Hz (11,111.111 us), while the physical
        // panel runs at 90.025 Hz (11,108.000 us).
        let nominal = Duration::from_nanos(11_111_111);
        let physical = Duration::from_nanos(11_108_000);
        let mut timeline = OutputTimeline::new(
            TimelineSource {
                output: OutputId(7),
                interval: nominal,
            },
            now,
        );

        let mut phys_edge = now;
        for _ in 0..180 {
            let tick = timeline.take_tick(timeline.next_tick).expect("tick");
            assert_eq!(tick.nominal_interval, nominal);
            phys_edge += physical;
            timeline.observe_presentation(tick.presentation_target, phys_edge, None, true, false);
        }

        // After 2 seconds of active frames, effective_interval has locked
        // tightly onto the physical crystal.
        assert!(
            timeline
                .effective_interval
                .as_nanos()
                .abs_diff(physical.as_nanos())
                < 500,
            "expected effective_interval near {physical:?}, got {:?}",
            timeline.effective_interval
        );

        // Simulate a 10-second idle sleep (900 physical refreshes): phase drift
        // must stay well under 250 us instead of drifting ~2.8 ms.
        let idle_refreshes = 900u32;
        let phys_after_idle = phys_edge + physical * idle_refreshes;
        let wake = phys_after_idle - Duration::from_millis(4);
        timeline.skip_elapsed_edges(wake);
        let next_tick = timeline.take_tick(timeline.next_tick).expect("wake tick");
        let error = nearest_phase_error(
            signed_instant_delta(phys_after_idle, next_tick.presentation_target),
            physical,
        );
        assert!(
            error.unsigned_abs() < 250_000,
            "idle phase drift was {} us (expected < 250 us)",
            error / 1000
        );
    }

    #[test]
    fn post_idle_phase_error_snaps_within_two_frames_monotonically() {
        let now = Instant::now();
        let interval = Duration::from_nanos(11_111_111);
        let mut timeline = OutputTimeline::new(
            TimelineSource {
                output: OutputId(7),
                interval,
            },
            now,
        );
        // Simulate an initial 4.5 ms phase offset against the physical panel.
        let offset = Duration::from_micros(4_500);
        let t1 = timeline.take_tick(now).expect("tick 1");
        timeline.observe_presentation(
            t1.presentation_target,
            t1.presentation_target - offset,
            None,
            true,
            false,
        );

        let t2 = timeline.take_tick(timeline.next_tick).expect("tick 2");
        assert!(t2.presentation_target > t1.presentation_target);
        assert!(t2.interval >= interval * 2 / 3);
        let phys2 = t1.presentation_target - offset + interval;
        timeline.observe_presentation(t2.presentation_target, phys2, None, true, false);

        let t3 = timeline.take_tick(timeline.next_tick).expect("tick 3");
        assert!(t3.presentation_target > t2.presentation_target);
        let phys3 = phys2 + interval;
        let remaining = nearest_phase_error(
            signed_instant_delta(phys3, t3.presentation_target),
            interval,
        );
        assert!(
            remaining.unsigned_abs() <= PHASE_LOCK_DEADBAND.as_nanos(),
            "expected phase locked within 2 frames, remaining error = {} us",
            remaining / 1000
        );
    }

    #[test]
    fn cold_start_on_hinted_secondary_output_clocks_secondary_on_frame_one() {
        let t0 = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(t0, true);
        // Drain the initial aligned edge at t0 so FAST (4.17ms) ticks before SLOW (6.06ms).
        assert_eq!(
            scheduler.step_with_output_readiness(t0, PendingFrame::default(), |_| (true, true)),
            FrameAction::Skip
        );

        // Cold start: hint SLOW just after t0.
        let hint_at = t0 + Duration::from_millis(1);
        scheduler.hint_shell_output(SLOW, hint_at);

        // FAST ticks first at ~4.17ms: must NOT hijack Dart's frame 1.
        let fast_edge = scheduler.next_tick(FAST).unwrap();
        let slow_edge = scheduler.next_tick(SLOW).unwrap();
        assert!(fast_edge < slow_edge);
        assert_eq!(
            scheduler.step_with_output_readiness(
                fast_edge,
                PendingFrame {
                    flutter_requested: true,
                },
                |_| (true, true),
            ),
            FrameAction::Skip
        );

        // SLOW ticks at ~6.06ms: clocks Dart immediately on frame 1 at SLOW's target.
        let action = scheduler.step_with_output_readiness(
            slow_edge,
            PendingFrame {
                flutter_requested: false,
            },
            |_| (true, true),
        );
        assert_eq!(
            action,
            FrameAction::Render {
                flutter_output: Some(SLOW)
            }
        );
        let dart_tick = scheduler.flutter_tick.unwrap();
        assert_eq!(dart_tick.output, SLOW);
        scheduler.flutter_frame_dispatched();
        for request in scheduler.render_requests().to_vec() {
            assert!(!request.must_present, "flutter-only dirty does not force present");
            scheduler.complete_render(request.tick.output, request.dirty_serial);
        }

        // An unchanged draw after dispatch clears a stale hint immediately.
        scheduler.record_shell_scene_draw(SLOW, false, slow_edge + Duration::from_millis(1));
        assert!(scheduler.shell_hint.is_none());

        // A changed draw promotes a fresh hint into sustained shell_motion.
        let second_hint = slow_edge + Duration::from_millis(2);
        scheduler.hint_shell_output(SLOW, second_hint);
        scheduler.record_shell_scene_draw(SLOW, true, second_hint + Duration::from_millis(1));
        assert!(scheduler.shell_hint.is_none());
        assert!(scheduler.shell_moving(SLOW, second_hint + Duration::from_millis(5)));
    }

    #[test]
    fn cold_start_prefers_pointer_output_and_falls_back_when_unavailable() {
        let t0 = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(t0, true);
        scheduler.set_pointer_output(Some(SLOW));
        assert_eq!(
            scheduler.step_with_output_readiness(t0, PendingFrame::default(), |_| (true, true)),
            FrameAction::Skip
        );

        // Pointer is on SLOW: FAST ticking earlier does not take the cold frame.
        let fast_edge = scheduler.next_tick(FAST).unwrap();
        let slow_edge = scheduler.next_tick(SLOW).unwrap();
        assert_eq!(
            scheduler.step_with_output_readiness(
                fast_edge,
                PendingFrame {
                    flutter_requested: true,
                },
                |_| (true, true),
            ),
            FrameAction::Skip
        );
        assert_eq!(
            scheduler.step_with_output_readiness(
                slow_edge,
                PendingFrame {
                    flutter_requested: false,
                },
                |_| (true, true),
            ),
            FrameAction::Render {
                flutter_output: Some(SLOW)
            }
        );
        scheduler.flutter_frame_dispatched();
        for request in scheduler.render_requests().to_vec() {
            scheduler.complete_render(request.tick.output, request.dirty_serial);
        }

        // If the preferred pointer output ticks while unavailable and another
        // output is due and available, fall back instead of stalling Dart.
        let later = slow_edge + Duration::from_millis(200);
        let action = scheduler.step_with_output_readiness(
            later,
            PendingFrame {
                flutter_requested: true,
            },
            |output| (output != SLOW, true),
        );
        assert_eq!(
            action,
            FrameAction::Render {
                flutter_output: Some(FAST)
            }
        );
    }

    #[test]
    fn quiet_output_yields_shell_clock_early_when_another_output_is_active() {
        let t0 = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(t0, true);
        scheduler.record_shell_scene_draw(FAST, true, t0);
        scheduler.record_shell_scene_draw(SLOW, true, t0);
        assert!(scheduler.shell_moving(FAST, t0));
        assert!(scheduler.shell_moving(SLOW, t0));

        // Dispatch Dart frame 1 -> FAST draws unchanged (count = 1).
        let t1 = t0 + Duration::from_millis(5);
        let action = scheduler.step_with_output_readiness(
            t1,
            PendingFrame {
                flutter_requested: true,
            },
            |_| (true, true),
        );
        assert!(matches!(
            action,
            FrameAction::Render {
                flutter_output: Some(_)
            }
        ));
        scheduler.flutter_frame_dispatched();
        for request in scheduler.render_requests().to_vec() {
            scheduler.complete_render(request.tick.output, request.dirty_serial);
        }
        // Duplicate unchanged draws from the same Dart frame count only once.
        scheduler.record_shell_scene_draw(FAST, false, t1 + Duration::from_millis(1));
        scheduler.record_shell_scene_draw(FAST, false, t1 + Duration::from_millis(2));
        assert!(scheduler.shell_moving(FAST, t1 + Duration::from_millis(2)));

        // Dispatch Dart frame 2 -> FAST draws unchanged again (count = 2) while
        // SLOW is still moving: FAST retires well before SHELL_MOTION_HOLD.
        let t2 = t1 + Duration::from_millis(10);
        let action = scheduler.step_with_output_readiness(
            t2,
            PendingFrame {
                flutter_requested: true,
            },
            |_| (true, true),
        );
        assert!(matches!(
            action,
            FrameAction::Render {
                flutter_output: Some(_)
            }
        ));
        scheduler.flutter_frame_dispatched();
        scheduler.record_shell_scene_draw(SLOW, true, t2 + Duration::from_millis(1));
        scheduler.record_shell_scene_draw(FAST, false, t2 + Duration::from_millis(1));
        assert!(
            !scheduler.shell_moving(FAST, t2 + Duration::from_millis(1)),
            "quiet output must yield early while another output is active"
        );
        assert!(scheduler.shell_moving(SLOW, t2 + Duration::from_millis(1)));
    }

    #[test]
    fn flutter_only_dirty_does_not_force_present_while_app_dirty_does() {
        let t0 = Instant::now();
        let mut scheduler = mixed_refresh_scheduler(t0, true);

        // App update sets must_present = true; newer Flutter-only dirty clears
        // force_present once the older app-dirty serial completes.
        scheduler.mark_app_dirty(FAST, [10]);
        let app_serial = scheduler.dirty_outputs[&FAST].serial;
        assert_eq!(scheduler.dirty_outputs[&FAST].force_present_serial, app_serial);
        scheduler.mark_all_dirty_for_flutter();
        let flutter_serial = scheduler.dirty_outputs[&FAST].serial;
        assert_ne!(flutter_serial, app_serial);
        assert_eq!(scheduler.dirty_outputs[&FAST].force_present_serial, app_serial);

        scheduler.complete_render(FAST, app_serial);
        assert_eq!(scheduler.dirty_outputs[&FAST].serial, flutter_serial);
        assert_eq!(scheduler.dirty_outputs[&FAST].force_present_serial, 0);

        // Reverse order: completing an older flutter-only serial preserves a
        // newer app-dirty force_present_serial.
        scheduler.mark_app_dirty(FAST, [11]);
        let newer_app_serial = scheduler.dirty_outputs[&FAST].serial;
        scheduler.complete_render(FAST, flutter_serial);
        assert_eq!(
            scheduler.dirty_outputs[&FAST].force_present_serial,
            newer_app_serial
        );
    }

    #[test]
    fn tracks_panel_pll_offset_up_to_five_percent_using_vblank_sequence() {
        let now = Instant::now();
        // Nominal 120.000 Hz (8,333.333 us) vs actual 123.18 Hz (8,118.400 us,
        // -2.58% offset), presenting every 2 vblanks initially.
        let nominal = Duration::from_nanos(8_333_333);
        let physical = Duration::from_nanos(8_118_400);
        let mut timeline = OutputTimeline::new(
            TimelineSource {
                output: OutputId(9),
                interval: nominal,
            },
            now,
        );

        let mut phys_edge = now;
        let mut seq = 1000_u64;
        for _ in 0..12 {
            let tick = timeline.take_tick(timeline.next_tick).expect("tick");
            assert_eq!(tick.nominal_interval, nominal);
            phys_edge += physical * 2;
            seq += 2;
            timeline.observe_presentation(
                tick.presentation_target,
                phys_edge,
                Some(seq),
                true,
                false,
            );
        }

        // Fast initial convergence brings effective_interval within 5 us of physical.
        assert!(
            timeline
                .effective_interval
                .as_nanos()
                .abs_diff(physical.as_nanos())
                < 5_000,
            "expected effective_interval near {physical:?}, got {:?}",
            timeline.effective_interval
        );
        let tick = timeline.take_tick(timeline.next_tick).expect("tick");
        assert_eq!(tick.effective_interval, timeline.effective_interval);

        // VRR presentations never alter effective_interval.
        let before_vrr = timeline.effective_interval;
        phys_edge += Duration::from_millis(12);
        seq += 1;
        timeline.observe_presentation(
            tick.presentation_target,
            phys_edge,
            Some(seq),
            false,
            false,
        );
        assert_eq!(timeline.effective_interval, before_vrr);
    }

    #[test]
    fn adaptive_late_phase_ramps_backs_off_on_ecn_and_stays_monotonic_on_miss() {
        let period = Duration::from_nanos(8_333_333);
        let now = Instant::now();
        let mut timeline = OutputTimeline::new(
            TimelineSource {
                output: OutputId(12),
                interval: period,
            },
            now,
        );
        let clean = PresentationBudget {
            cpu_work: Duration::from_micros(900),
            gpu_work: None,
            submit_lead: Duration::from_micros(1_100),
            in_fences_ready: true,
            on_time: true,
        };
        let mut prev_deadline = now;
        let mut prev_target = now;
        for i in 0..30 {
            let wake = timeline.wakeup_at();
            assert!(timeline.take_tick(wake - Duration::from_nanos(1)).is_none() || i == 0);
            let tick = timeline.take_tick(wake).expect("due tick");
            if i > 0 {
                assert!(tick.render_deadline > prev_deadline);
                assert_eq!(tick.presentation_target, prev_target + period);
            }
            prev_deadline = tick.render_deadline;
            prev_target = tick.presentation_target;
            timeline.observe_presentation_budget(clean);
        }
        // Delay ramped meaningfully into the refresh interval, cutting render-to-present time.
        let ramped_delay = timeline.phase.tick_delay;
        assert!(
            ramped_delay >= Duration::from_millis(2) && ramped_delay <= Duration::from_millis(4),
            "unexpected ramped delay {ramped_delay:?}"
        );
        let tick_late = timeline.take_tick(timeline.wakeup_at()).expect("late tick");
        assert!(tick_late.interval < period - Duration::from_millis(2));
        assert!(tick_late.render_deadline > prev_deadline);
        prev_deadline = tick_late.render_deadline;

        // Early Congestion Notification (!in_fences_ready) cuts delay promptly before a miss.
        timeline.observe_presentation_budget(PresentationBudget {
            in_fences_ready: false,
            ..clean
        });
        assert!(timeline.phase.tick_delay < ramped_delay);

        // An actual vblank miss snaps delay immediately to zero while keeping
        // render_deadline strictly monotonic.
        timeline.observe_presentation_budget(PresentationBudget {
            on_time: false,
            ..clean
        });
        assert_eq!(timeline.phase.tick_delay, Duration::ZERO);
        let tick_recovered = timeline
            .take_tick(timeline.wakeup_at())
            .expect("recovered tick");
        assert!(tick_recovered.render_deadline > prev_deadline);
        assert_eq!(tick_recovered.interval, period);
    }

    #[test]
    fn wake_from_idle_reanchors_phase_immediately_without_skewing_effective_interval() {
        let now = Instant::now();
        // 60.033 Hz laptop eDP panel with PSR/DRRS.
        let period = Duration::from_micros(16_658);
        let mut timeline = OutputTimeline::new(
            TimelineSource {
                output: OutputId(1),
                interval: period,
            },
            now,
        );

        // Train steady-state phase and ramp adaptive late-phase delay.
        let mut phys_edge = now;
        let mut seq = 100u64;
        let clean = PresentationBudget {
            cpu_work: Duration::from_micros(900),
            gpu_work: None,
            submit_lead: Duration::from_micros(1_500),
            in_fences_ready: true,
            on_time: true,
        };
        for _ in 0..20 {
            let tick = timeline.take_tick(timeline.wakeup_at()).expect("tick");
            phys_edge += period;
            seq += 1;
            timeline.observe_presentation(
                tick.presentation_target,
                phys_edge,
                Some(seq),
                true,
                false,
            );
            timeline.observe_presentation_budget(clean);
        }
        let trained_interval = timeline.effective_interval;
        assert!(timeline.phase.tick_delay > Duration::ZERO);

        // Simulate a 10-refresh idle pause (within PERIOD_TRACK_MAX_SPAN_PERIODS)
        // where PSR/DRRS shifts the panel's physical vblank phase by -10.6 ms
        // (equivalently +6.058 ms relative to the stale pre-idle grid).
        let idle_wake = phys_edge + period * 10 - Duration::from_millis(2);
        timeline.skip_elapsed_edges(idle_wake);
        let wake_tick = timeline.take_tick(timeline.wakeup_at()).expect("wake tick");

        // Immediate KMS submission latches on the real hardware edge 6.0 ms
        // after wake_tick.render_deadline (10.658 ms before the stale target).
        let post_idle_edge = wake_tick.render_deadline + Duration::from_millis(6);
        let post_idle_seq = seq + 10;
        timeline.observe_presentation(
            wake_tick.presentation_target,
            post_idle_edge,
            Some(post_idle_seq),
            true,
            true,
        );

        // The PSR/DRRS phase shift must not skew effective_interval, late-phase
        // delay resets cleanly, and frame 2 targets the exact next hardware edge.
        assert_eq!(timeline.effective_interval, trained_interval);
        assert_eq!(timeline.phase.tick_delay, Duration::ZERO);
        assert_eq!(timeline.next_tick, post_idle_edge);
        assert!(!timeline.snap_phase_on_next_presentation);

        let frame2 = timeline
            .take_tick(post_idle_edge + Duration::from_micros(100))
            .expect("frame 2 immediately due after re-anchored edge");
        assert!(frame2.render_deadline > wake_tick.render_deadline);
        assert!(frame2.presentation_target > wake_tick.presentation_target);
        assert_eq!(frame2.render_deadline, post_idle_edge);
        assert_eq!(
            frame2.presentation_target,
            post_idle_edge + trained_interval
        );
        assert_eq!(frame2.interval, trained_interval);

        // Frame 2 presentation resumes steady-state period tracking cleanly.
        let edge2 = post_idle_edge + period;
        timeline.observe_presentation(
            frame2.presentation_target,
            edge2,
            Some(post_idle_seq + 1),
            true,
            false,
        );
        let frame3 = timeline
            .take_tick(timeline.wakeup_at())
            .expect("frame 3 tick");
        let remaining = nearest_phase_error(
            signed_instant_delta(edge2 + period, frame3.presentation_target),
            period,
        );
        assert!(
            remaining.unsigned_abs() <= PHASE_LOCK_DEADBAND.as_nanos(),
            "expected steady lock after wake re-anchor, got {} us",
            remaining / 1000
        );
    }

    #[test]
    fn wake_from_idle_after_successor_tick_snaps_monotonically_without_backtracking() {
        let now = Instant::now();
        let period = Duration::from_micros(16_658);
        let mut timeline = OutputTimeline::new(
            TimelineSource {
                output: OutputId(2),
                interval: period,
            },
            now,
        );

        // Clear initial snap flag via one steady presentation.
        let t0 = timeline.take_tick(now).expect("initial tick");
        timeline.observe_presentation(
            t0.presentation_target,
            t0.presentation_target,
            Some(1),
            true,
            false,
        );
        assert!(!timeline.snap_phase_on_next_presentation);

        // Multi-output partial idle: another output kept the loop awake, so
        // skip_elapsed_edges never ran, yet this output woke from idle.
        let wake_tick = timeline.take_tick(timeline.next_tick).expect("wake tick");
        // Frame 2 already ticked before Frame 1's completion arrived (e.g. slow
        // DRRS wake landed +4 ms after wake_tick.presentation_target).
        let frame2 = timeline.take_tick(timeline.next_tick).expect("frame 2");
        let next_before = timeline.next_tick;

        let wake_edge = wake_tick.presentation_target + Duration::from_millis(4);
        timeline.observe_presentation(
            wake_tick.presentation_target,
            wake_edge,
            Some(120),
            true,
            true,
        );

        // Must never backtrack next_tick past frame 2; instead arms fast snap.
        assert_eq!(timeline.next_tick, next_before);
        let frame3 = timeline.take_tick(timeline.next_tick).expect("frame 3");
        assert!(frame3.render_deadline > frame2.render_deadline);
        assert!(frame3.presentation_target > frame2.presentation_target);
        let remaining = nearest_phase_error(
            signed_instant_delta(wake_edge + period * 2, frame3.presentation_target),
            period,
        );
        assert!(
            remaining.unsigned_abs() <= PHASE_LOCK_DEADBAND.as_nanos(),
            "expected frame 3 snapped to post-idle hardware phase, got {} us",
            remaining / 1000
        );
    }
}
