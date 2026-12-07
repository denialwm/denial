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
use smithay::output::Mode as OutputMode;
use tracing::info;

use super::kms_state::Scanout;

const FRAME_SCHEDULER_AUDIT_INTERVAL: Duration = Duration::from_secs(1);
const PHASE_LOCK_DEADBAND: Duration = Duration::from_micros(50);
const PHASE_LOCK_MAX_ADJUSTMENT: Duration = Duration::from_micros(500);
const PHASE_LOCK_GAIN_DIVISOR: i128 = 4;
/// Reject measured hardware intervals outside +/-0.5% of the mode's nominal
/// period (e.g., VRR frames or DPMS pauses) while tracking real crystal drift.
const PERIOD_TRACK_MAX_DEV_PER_MILLE: u128 = 5;
const PERIOD_TRACK_MAX_SPAN_PERIODS: u128 = 64;
const PERIOD_TRACK_EMA_DENOM: i128 = 32;
/// How long an output keeps clocking Dart after the shell last changed on it.
const SHELL_MOTION_HOLD: Duration = Duration::from_millis(100);
const SHELL_CLOCK_REPORT_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FrameTick {
    pub(super) output: OutputId,
    pub(super) sequence: u64,
    /// Stable period derived from the configured output mode. Phase locking
    /// moves presentation targets but never changes this cadence identity.
    pub(super) nominal_interval: Duration,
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
}

impl OutputFrameRequest {
    pub(super) fn hardware_cursor(&self) -> bool {
        self.cursor == FrameCursor::Plane
    }
}

#[derive(Debug, Default)]
struct DirtyOutput {
    serial: u64,
    // A newer buffer can arrive while an older render is in flight. Track
    // which update last dirtied each texture so completing that older render
    // retires only the texture generations it actually covered.
    texture_ids: BTreeMap<i64, u64>,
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
    last_flutter_target: Option<Instant>,
    /// Dart frame times are render deadlines; they must only advance.
    last_flutter_deadline: Option<Instant>,
    /// The engine reports where the shell scene changed, so the outputs it
    /// moves on can clock Dart.
    clock_by_motion: bool,
    /// When the shell scene last changed on each output.
    shell_motion: BTreeMap<OutputId, Instant>,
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
            last_flutter_target: None,
            last_flutter_deadline: None,
            clock_by_motion: false,
            shell_motion: BTreeMap::new(),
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

    fn shell_moving(&self, output: OutputId, now: Instant) -> bool {
        self.shell_motion
            .get(&output)
            .is_some_and(|at| now.saturating_duration_since(*at) <= SHELL_MOTION_HOLD)
    }

    /// The due tick that starts the next Dart frame: the most urgent one of an
    /// output the shell moves on, else the fastest output's.
    fn choose_flutter_tick(&self, now: Instant) -> Option<FrameTick> {
        let advances = |tick: &FrameTick| {
            self.available_outputs.contains(&tick.output)
                && self
                    .last_flutter_deadline
                    .is_none_or(|deadline| tick.render_deadline > deadline)
                && self
                    .last_flutter_target
                    .is_none_or(|target| tick.presentation_target > target)
        };
        let any_moving = self.clock_by_motion
            && self
                .outputs
                .timelines
                .iter()
                .any(|timeline| self.shell_moving(timeline.source.output, now));
        if !any_moving {
            return self.outputs.flutter_tick().filter(advances);
        }
        self.outputs
            .ticks()
            .iter()
            .copied()
            .filter(|tick| self.shell_moving(tick.output, now) && advances(tick))
            .min_by_key(|tick| tick.presentation_target)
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
        self.outputs.reconfigure(&powered_sources, now);
        self.dirty_outputs
            .retain(|output, _| self.configured_outputs.contains(output));
        self.shell_motion
            .retain(|output, _| self.configured_outputs.contains(output));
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

    pub(super) fn mark_all_dirty(&mut self) {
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
            dirty
                .texture_ids
                .retain(|_, texture_serial| !serial_at_or_before(*texture_serial, dirty_serial));
            dirty.serial == dirty_serial
        });
        if remove_output {
            self.dirty_outputs.remove(&output);
        }
    }

    pub(super) fn observe_presentation(
        &mut self,
        output: OutputId,
        presentation_target: Instant,
        presented_at: Instant,
    ) {
        self.outputs
            .observe_presentation(output, presentation_target, presented_at);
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
        // Dart's frame time is the tick's presentation target. Ticks of outputs
        // with different intervals can reach a later deadline with an earlier
        // target, which would run animation time backwards.
        self.last_flutter_target = Some(tick.presentation_target);
        self.last_flutter_deadline = Some(tick.render_deadline);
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

    #[cfg(test)]
    pub(super) fn step_with_output_availability(
        &mut self,
        now: Instant,
        pending: PendingFrame,
        mut output_available: impl FnMut(OutputId) -> bool,
    ) -> FrameAction {
        self.step_with_output_readiness(now, pending, |output| (output_available(output), true))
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
            self.mark_all_dirty();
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
            .any(|timeline| now >= timeline.next_tick)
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
        })
    }

    pub(super) fn render_requests(&self) -> &[OutputFrameRequest] {
        &self.render_requests
    }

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
        self.replace(sources, now);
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
    ) {
        if let Some(timeline) = self
            .timelines
            .iter_mut()
            .find(|timeline| timeline.source.output == output)
        {
            timeline.observe_presentation(presentation_target, presented_at);
        }
    }

    fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        self.timelines.iter().fold(timeout, |timeout, timeline| {
            timeout.min(timeline.next_tick.saturating_duration_since(now))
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

#[derive(Debug)]
struct OutputTimeline {
    source: TimelineSource,
    /// Learned physical refresh period, initialized to `source.interval` and
    /// nudged within +/-0.5% by consecutive physical KMS timestamps so idle
    /// sleeps stay phase-locked to panels whose true crystal differs slightly
    /// from the rounded DRM mode rate (e.g. 90.025 Hz vs 90.000 Hz).
    effective_interval: Duration,
    last_presented_at: Option<Instant>,
    /// Allow a large phase step on the first physical presentation after
    /// startup, mode change, or an idle sleep so phase locks within 1-2 frames
    /// instead of slewing over 20+ frames.
    snap_phase_on_next_presentation: bool,
    next_tick: Instant,
    next_sequence: u64,
    pending_phase_adjustment_nanos: i64,
}

impl OutputTimeline {
    fn new(source: TimelineSource, now: Instant) -> Self {
        Self {
            source,
            effective_interval: source.interval,
            last_presented_at: None,
            snap_phase_on_next_presentation: true,
            next_tick: now,
            next_sequence: 1,
            pending_phase_adjustment_nanos: 0,
        }
    }

    fn update_effective_interval(&mut self, presented_at: Instant) {
        let Some(previous) = self.last_presented_at.replace(presented_at) else {
            return;
        };
        let Some(dt) = presented_at.checked_duration_since(previous) else {
            return;
        };
        let current_ns = self.effective_interval.as_nanos().max(1);
        let nominal_ns = self.source.interval.as_nanos().max(1);
        let dt_ns = dt.as_nanos();
        let periods = (dt_ns + current_ns / 2) / current_ns;
        if periods == 0 || periods > PERIOD_TRACK_MAX_SPAN_PERIODS {
            return;
        }
        // Require the timestamp delta to sit cleanly near an integer multiple
        // of the current period so VRR pauses or glitches cannot corrupt it.
        if dt_ns.abs_diff(periods * current_ns) > current_ns / 4 {
            return;
        }
        let measured_ns = (dt_ns + periods / 2) / periods;
        let max_dev = (nominal_ns * PERIOD_TRACK_MAX_DEV_PER_MILLE) / 1000;
        if measured_ns.abs_diff(nominal_ns) > max_dev {
            return;
        }
        let weight = (periods as i128).min(8);
        let delta = measured_ns as i128 - current_ns as i128;
        let step = (delta * weight) / PERIOD_TRACK_EMA_DENOM;
        let updated = (current_ns as i128 + step).clamp(
            (nominal_ns - max_dev) as i128,
            (nominal_ns + max_dev) as i128,
        );
        self.effective_interval = Duration::from_nanos(updated as u64);
    }

    fn observe_presentation(&mut self, presentation_target: Instant, presented_at: Instant) {
        self.update_effective_interval(presented_at);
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
        if now < self.next_tick {
            return None;
        }

        let interval = self.effective_interval;
        let interval_nanos = interval.as_nanos().max(1);
        let missed_periods =
            now.saturating_duration_since(self.next_tick).as_nanos() / interval_nanos;
        let render_deadline = advance_deadline(self.next_tick, interval, missed_periods);
        let sequence = self.next_sequence.wrapping_add(missed_periods as u64);
        let nominal_next_tick = render_deadline + interval;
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
    let refresh_millihz = u64::try_from(OutputMode::from(scanout.shown_mode()).refresh)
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
        // A fast tick that would present before the last slow frame skips;
        // the fast output shows that newer tree instead.
        assert!(fast >= 16, "fast output clocked {fast} frames");
        assert!(slow >= 13, "slow output clocked {slow} frames");
        // Dart's frame time is the presentation target: it never runs back.
        for pair in clock.windows(2) {
            assert!(pair[1].render_deadline > pair[0].render_deadline);
            assert!(pair[1].presentation_target > pair[0].presentation_target);
        }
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
            timeline.observe_presentation(tick.presentation_target, phys_edge);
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
        timeline.observe_presentation(t1.presentation_target, t1.presentation_target - offset);

        let t2 = timeline.take_tick(timeline.next_tick).expect("tick 2");
        assert!(t2.presentation_target > t1.presentation_target);
        assert!(t2.interval >= interval * 2 / 3);
        let phys2 = t1.presentation_target - offset + interval;
        timeline.observe_presentation(t2.presentation_target, phys2);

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
}
